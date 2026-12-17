"""REAPER, an X11 app that shows a splash before its main window: reopened
from its stand-in, the main window belongs in the stand-in's place and the
splash only in front of it. REAPER is proprietary, so its archive is the
tester's own download."""

import os
from pathlib import Path

import pytest
import realapps
from apps import screen_rect, x_display
from conftest import WaitTimeout
from pixels import read_ppm

pytestmark = [realapps.VM_ONLY, pytest.mark.config({"xwayland": {"enabled": True}})]

ARCHIVE_HELP = ("set RIG_REAPER_TARBALL to reaper786_linux_x86_64.tar.xz (the version tested) "
                "from www.reaper.fm/files/7.x/")
UNPACKED = "/tmp/rig-reaper-program"
PROGRAM = f"{UNPACKED}/reaper_linux_x86_64/REAPER/reaper"
# The dummy sound device: without a real one, any other choice opens an error window.
SETTINGS = "[REAPER]\nlinux_audio_mode=3\n"
MAIN, SPLASH = "REAPER v", "REAPER (initializing)"


@pytest.fixture
def reaper(rig):
    realapps.need_disk(rig)
    archive = os.environ.get("RIG_REAPER_TARBALL")
    if not archive or not Path(archive).is_file():
        pytest.skip(f"no REAPER archive: {ARCHIVE_HELP}")
    if rig.sh(f"test -x {PROGRAM} && echo yes || echo no").strip() != "yes":
        rig.run("sh", f"mkdir -p {UNPACKED} && tar -xJf - -C {UNPACKED}",
                stdin=Path(archive).read_bytes(), text=False)
    app = realapps.App(rig, "reaper", {"reaper.ini": SETTINGS})
    app.command = [PROGRAM, "-cfgfile", f"{app.home}/reaper.ini"]
    app.start(*app.command, DISPLAY=x_display(rig))
    return app


def titled(windows, prefix):
    return next((w for w in windows if w["title"].startswith(prefix)), None)


def wait_main(rig):
    """REAPER's main window, once its reminder to buy is closed."""
    reminder = rig.wait_for(lambda: titled(rig.windows(), "About REAPER"), "the reminder", 40,
                            error=WaitTimeout)

    def closed():
        # It ignores a close for its first seconds.
        rig.run("msg", "close", "--id", str(reminder["id"]), check=False)
        return len(rig.windows()) == 1

    rig.wait_for(closed, "the main window alone", 20, interval=0.5, error=WaitTimeout)
    return rig.settle(lambda: titled(rig.windows(), MAIN))


def test_reopened_from_its_stand_in_the_splash_is_in_front_and_the_main_window_in_its_place(
        rig, reaper):
    wid = wait_main(rig)["id"]
    rig.msg("move", "--id", wid, "--", 900, 300)
    slot = rig.settle(lambda: rig.window(wid))
    rig.msg("relaunch-command", "--id", wid, "--", "env", f"HOME={reaper.home}", "rig-app",
            *reaper.command)
    rig.msg("suspend", "--id", wid)
    rig.wait_for(lambda: rig.window(wid)["suspended"], "the stand-in")

    waiting = rig.grab("stand-in")
    trace = rig.trace(15, launch=f"driftwm msg relaunch --id {wid}", after=1,
                      grab=("Virtual-1", f"{reaper.home}/shots"))

    both = [(t, state["windows"]) for t, state in trace.states()
            if titled(state["windows"], SPLASH)]
    if not both:
        pytest.fail("setup: REAPER showed no splash, only "
                    f"{sorted({w['title'] for _, s in trace.states() for w in s['windows']})}")
    for _, windows in both:
        splash = titled(windows, SPLASH)
        assert splash["id"] != wid, "the splash took the stand-in's place"
        assert splash["position"] == pytest.approx(slot["position"], abs=1)
    waited = [t for t, windows in both
              if any(w["id"] == wid and w["suspended"] for w in windows)]
    assert waited, "the stand-in did not wait for the main window"
    # The state has no stacking order, so the last shot of the two together says.
    until = min(t for t, _ in trace.states() if t > waited[-1])
    shots = [path for t0, t1, path in trace.grabs() if waited[0] < t0 and t1 < until]
    if not shots:
        pytest.fail("setup: no shot fell between the splash and the main window")
    over = read_ppm(rig.sh_bytes(f"cat {shots[-1]}"))
    left, top, right, bottom = screen_rect(rig, splash, inset=20)
    points = [(x, y) for x in range(left, right, 10) for y in range(top, bottom, 10)]
    covered = sum(over.pixel(*p) != waiting.pixel(*p) for p in points)
    assert covered > len(points) / 2, f"the splash covers {covered} of {len(points)} points of " \
        "the stand-in"

    main = rig.settle(lambda: titled(rig.windows(), MAIN))
    assert (main["id"], main["position"], main["size"]) == (wid, slot["position"], slot["size"])
    reaper.assert_no_protocol_error()


def test_the_smoke_round(rig, reaper):
    wid = wait_main(rig)["id"]

    def typed(_text):
        # Alt+Enter opens a window of REAPER's, which typing into the project would not.
        rig.inp(f"goto-window {wid} 0.6 0.3 , click left , key-down leftalt , key enter , "
                "key-up leftalt")
        settings = rig.wait_for(lambda: titled(rig.windows(), "Project Settings"),
                                "the project settings")
        rig.inp("key esc")
        rig.wait_for(lambda: rig.window(settings["id"]) is None, "the project settings closed")

    realapps.smoke(rig, wid, typed)
    reaper.assert_no_protocol_error()
