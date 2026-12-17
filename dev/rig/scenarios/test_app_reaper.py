"""REAPER, an X11 app that shows a splash before its main window: reopened
from its stand-in, the main window belongs in the stand-in's place and the
splash only in front of it. REAPER is proprietary, so its archive is the
tester's own download."""

import math
import os
from pathlib import Path

import pytest
import realapps
from apps import screen_rect, x_display
from conftest import WaitTimeout
from pixels import near, read_ppm

ARCHIVE = Path(os.environ.get("RIG_REAPER_TARBALL", ""))
ARCHIVE_HELP = ("no REAPER archive: set RIG_REAPER_TARBALL to reaper786_linux_x86_64.tar.xz (the version tested) "
                "from www.reaper.fm/files/7.x/")
pytestmark = [*realapps.MARKS, pytest.mark.skipif(not ARCHIVE.is_file(), reason=ARCHIVE_HELP),
              pytest.mark.config({"xwayland": {"enabled": True}})]

UNPACKED = "/tmp/rig-reaper-program"
PROGRAM = f"{UNPACKED}/reaper_linux_x86_64/REAPER/reaper"
# The dummy sound device: without a real one, any other choice opens an error window.
SETTINGS = "[REAPER]\nlinux_audio_mode=3\n"
MAIN, SPLASH = "REAPER v", "REAPER (initializing)"


@pytest.fixture
def reaper(rig):
    if rig.sh(f"test -d {UNPACKED} && echo yes || echo no").strip() != "yes":
        part = f"{UNPACKED}.part"
        rig.run("sh", f"mkdir -p {part} && tar -xJf - -C {part} && mv {part} {UNPACKED}",
                stdin=ARCHIVE.read_bytes(), text=False)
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


def differing(a, b, box):
    """The share of points in `box` where two shots differ."""
    left, top, right, bottom = box
    points = [(x, y) for x in range(left, right, 10) for y in range(top, bottom, 10)]
    return sum(not near(a.pixel(*p), b.pixel(*p)) for p in points) / len(points)


def test_reopened_from_its_stand_in_the_splash_is_in_front_and_the_main_window_in_its_place(
        rig, reaper):
    wid = wait_main(rig)["id"]
    rig.msg("move", "--id", wid, "--", 200, -60)
    slot = rig.settle(lambda: rig.window(wid))
    rig.msg("relaunch-command", "--id", wid, "--", "env", f"HOME={reaper.home}", "rig-app",
            *reaper.command)
    rig.msg("suspend", "--id", wid)
    rig.wait_for(lambda: rig.window(wid)["suspended"], "the stand-in")

    trace = rig.trace(20, launch=f"driftwm msg relaunch --id {wid}", after=2,
                      grab=("Virtual-1", f"{reaper.home}/shots"))

    states = trace.states()
    both = [(t, state) for t, state in states if titled(state["windows"], SPLASH)]
    if not both:
        pytest.fail("setup: REAPER showed no splash, only "
                    f"{sorted({w['title'] for _, s in states for w in s['windows']})}")
    for _, state in both:
        splash = titled(state["windows"], SPLASH)
        assert splash["id"] != wid, "the splash took the stand-in's place"
        assert splash["position"] == pytest.approx(slot["position"], abs=1)
    waited = [(t, state) for t, state in both
              if any(w["id"] == wid and w["suspended"] for w in state["windows"])]
    assert waited, "the stand-in did not wait for the main window"

    # The state has no stacking order, so shots of the stand-in say: the last
    # ones without the splash, and the last one with it.
    until = min((t for t, _ in states if t > waited[-1][0]), default=math.inf)
    alone = [path for _, t1, path in trace.grabs() if t1 < both[0][0]][-2:]
    together = [path for t0, t1, path in trace.grabs() if waited[0][0] < t0 and t1 < until]
    if len(alone) < 2 or not together:
        pytest.fail(f"setup: {len(alone)} shots before the splash and {len(together)} with it")
    if len({tuple(state["outputs"][0]["camera"]) for _, state in states}) > 1:
        pytest.fail("setup: the view moved, so the shots do not compare")
    earlier, before, after = (read_ppm(rig.sh_bytes(f"cat {path}"))
                              for path in (*alone, together[-1]))
    box = screen_rect(rig, splash, inset=20, state=waited[-1][1])
    if min(box) < 0 or box[2] > after.width or box[3] > after.height:
        pytest.fail(f"setup: the splash at {box} is partly off the screen")
    if differing(earlier, before, box):
        pytest.fail("setup: the stand-in was still changing when the splash came")
    covered = differing(before, after, box)
    assert covered > 0.5, f"the splash covers {covered:.0%} of its place over the stand-in"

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
