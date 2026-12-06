"""Session restore across a compositor restart with `restore_windows =
"relaunch"`: three foot windows and a GTK app back in their slots with the
view and focus as they were, a toggled pair still docked under the window
above it, and that window, whose relaunch command sleeps ten seconds
first, back in its slot after them, once, also after a second restart.
The real hardware has no login to cycle, so the restart stands in for it:
the run stops, the screen goes back to the VT the run started from, and a
new compositor starts on the state the first one saved."""

import json
import time

import pytest
from conftest import merge
from test_session_restore import GAP, RELAUNCH, all_running, bottom, open_foot_at, slots, top, wait_saved

pytestmark = pytest.mark.hw

DECORATED = {"window_rules": [{"app_id": "foot", "decoration": "server"}]}
# The rig user's login shell is nologin, and a window the compositor
# relaunches gets no SHELL, so foot would start nologin and close at once.
FOOT_INI = "~/.config/foot/foot.ini"
SLOW = "unset XDG_ACTIVATION_TOKEN DESKTOP_STARTUP_ID; sleep 10; exec foot"
GTK = "gtk4-demo"
# Its app_id: the second where no session bus runs, as in a run on hardware.
# No .desktop file has that name, so a relaunch command makes it one the
# session saves.
GTK_IDS = ("org.gtk.Demo4", "gtk4-demo")
# Past restart's own worst case (see test_hw_restart), and the slow
# relaunch's ten seconds on top of every window's start.
RESTART_SECONDS = 240
BACK_SECONDS = 60
# After the second restart, long enough for a doubled slow window to show.
DOUBLE_SECONDS = 12


def views(rig):
    return {o["name"]: (tuple(o["camera"]), o["zoom"]) for o in rig.state()["outputs"]}


def restart(rig, count, linger=3):
    """Restart on the saved state; the windows `linger` seconds after all
    `count` are back, and how long the last of them took from the new
    compositor's start."""
    rig.run("restart", "--keep-state", timeout=RESTART_SECONDS)
    rig.wait_outputs(rig.output_count)
    started = time.monotonic()
    try:
        rig.wait_for(lambda: all_running(rig, count), f"{count} windows running", timeout=BACK_SECONDS)
    except AssertionError as error:
        raise AssertionError(f"{error}: {rig.windows()}") from None
    waited = time.monotonic() - started
    rig.sh(f"sleep {linger}")
    return rig.settle(rig.windows), waited


def docked(windows):
    """The gaps from the topmost foot down to each other foot."""
    feet = sorted((w for w in windows if w["app_id"] == "foot"), key=lambda w: w["position"][1])
    *pair, above = feet
    return [round(bottom(above) - top(w), 1) for w in pair]


@pytest.mark.seconds(3 * RESTART_SECONDS)
def test_after_a_restart_every_window_is_back_in_its_slot_with_the_view_focus_and_docking(rig):
    rig.need(GTK)
    rig.sh(f"test ! -e {FOOT_INI} && mkdir -p ~/.config/foot && printf '[main]\\nshell=/usr/bin/bash\\n' > {FOOT_INI}")
    try:
        restore(rig)
    finally:
        rig.sh(f"rm -f {FOOT_INI}")


def restore(rig):
    rig.reload(merge(merge(rig.config, RELAUNCH), DECORATED))
    c = open_foot_at(rig, -356, 0)
    d = open_foot_at(rig, 356, 0)
    x = open_foot_at(rig, 0, round(top(c) + GAP + c["size"][1] / 2))
    for w in (c, d):
        rig.msg("focus", "--id", w["id"])
        rig.msg("action", "toggle-decoration", "minimal")
        rig.settle(lambda: rig.window(w["id"]))
    toggled = rig.settle(rig.windows)
    pair_gaps = docked(toggled)
    rig.spawn([GTK])
    gtk = rig.wait_for(lambda: next((w for w in rig.windows() if w["app_id"] in GTK_IDS
                                     and w["size"][0] > 20), None), "a GTK window", timeout=30)
    rig.msg("move", "--id", gtk["id"], "--", -1100, -700)
    if gtk["app_id"] == GTK:
        rig.msg("relaunch-command", "--id", gtk["id"], "--", GTK)
    rig.msg("relaunch-command", "--id", x["id"], "--", "sh", "-c", SLOW)
    rig.msg("focus", "--id", c["id"])
    rig.msg("camera", "--", 150, -120)
    rig.settle(lambda: views(rig))
    view_before = views(rig)
    # A stand-in undoes the toggle, so the pair is saved with its bars.
    stored = wait_saved(rig, exact=False)
    focused_before = [e["position"] for e in stored if e.get("focused")]
    c_slot = next(e for e in stored if e["app_id"] == "foot" and e["position"][0] == c["position"][0])

    first, first_wait = restart(rig, 4)
    view_after = views(rig)
    focused_after = [w for w in first if w["is_focused"]]
    first_gaps = docked(first)
    wait_saved(rig, exact=False)
    second, second_wait = restart(rig, 4, linger=DOUBLE_SECONDS)
    record = {
        "stored": slots(stored), "before_gaps": pair_gaps,
        "first": {"slots": slots(first), "waited_s": round(first_wait, 1), "gaps": first_gaps,
                  "view": [view_before, view_after],
                  "focus": [focused_before, [w["position"] for w in focused_after]]},
        "second": {"slots": slots(second), "waited_s": round(second_wait, 1),
                   "windows": len(second)},
    }
    (rig.artifacts / "hw-restore.json").write_text(json.dumps(record, indent=1, default=list))
    why = json.dumps(record, default=list)

    assert pair_gaps == pytest.approx([GAP, GAP], abs=1), f"the pair was not docked to begin with: {why}"
    assert slots(first) == slots(stored), f"a window is not back in its slot: {why}"
    for name, (camera, zoom) in view_before.items():
        assert view_after[name][0] == pytest.approx(camera, abs=1), f"{name}'s view moved: {why}"
        assert view_after[name][1] == pytest.approx(zoom, abs=1e-3), f"{name}'s zoom changed: {why}"
    assert focused_before == [c_slot["position"]], f"the save has another focus: {why}"
    assert [w["position"] for w in focused_after] == focused_before, f"focus moved: {why}"
    assert first_gaps == pytest.approx([GAP, GAP], abs=1), f"the pair is not docked after: {why}"
    assert first_wait > 7, f"back after {first_wait:.0f} s: the slow command did not run: {why}"
    assert slots(second) == slots(stored), f"after a second restart: {why}"
    assert second_wait > 7, f"back after {second_wait:.0f} s the second time: {why}"
