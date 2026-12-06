"""Session restore across a real logout and login with
`restore_windows = "relaunch"`: every window back in its slot with the view
and focus as they were, a toggled group still docked, and a slow app neither
losing its slot nor doubling."""

import json
import time

import pytest

SESSION_FILE = "~/.local/state/driftwm/session.json"
GAP = 12
RELAUNCH = {"session": {"restore_windows": "relaunch"}}
TOGGLE = {
    "keybindings": {"mod+shift+t": "toggle-decoration minimal"},
    "window_rules": [{"app_id": "foot", "decoration": "server"}],
}
TOGGLE_MINIMAL = "key-down leftmeta , key-down leftshift , key t , key-up leftshift , key-up leftmeta"


def slots(windows):
    return sorted((w["app_id"], tuple(w["position"]), tuple(w["size"])) for w in windows)


def session_file(rig):
    text = rig.sh(f"cat {SESSION_FILE} 2>/dev/null || true")
    return json.loads(text) if text.strip() else {}


def saved(rig):
    return session_file(rig).get("entries", [])


def saved_view_matches(rig):
    """Whether the file holds the first output's live camera. The file keeps
    the top-left corner, Y down; `state` reports the centre, Y up."""
    output = rig.state()["outputs"][0]
    stored = session_file(rig).get("outputs", {}).get(output["name"])
    if not stored:
        return False
    (x, y), zoom = stored["camera"], stored["zoom"]
    w, h = (side / zoom for side in output["size"])
    return (x + w / 2, -(y + h / 2)) == pytest.approx(output["camera"], abs=1)


def wait_saved(rig, exact=True):
    """Until the session file holds every window, where it is, unless
    `exact` is off, and the view. Windows are written a second after the
    last change, a moved camera five, and nothing is written at logout."""
    want = slots(rig.windows())
    rig.wait_for(lambda: (slots(saved(rig)) == want if exact else
                          len(saved(rig)) == len(want)), "the session saved", timeout=15)
    rig.wait_for(lambda: saved_view_matches(rig), "the view saved", timeout=15)
    return rig.settle(lambda: saved(rig), interval=1.5)


def open_foot_at(rig, x, y):
    before = {w["id"] for w in rig.windows()}
    rig.sh("setsid -f foot >/dev/null 2>&1")
    window = rig.wait_for(lambda: next((w for w in rig.windows() if w["id"] not in before
                                        and w["size"][0] > 20), None), "a new foot")
    rig.msg("move", "--id", window["id"], "--", x, y)
    return rig.settle(lambda: rig.window(window["id"]))


def all_running(rig, count):
    windows = rig.windows()
    return len(windows) == count and all("pid" in w for w in windows) and windows


@pytest.mark.session_mode("login")
@pytest.mark.config(RELAUNCH)
def test_after_a_relogin_every_window_is_back_in_its_slot_with_the_view_and_focus(rig):
    rig.need("gtk4-demo")
    for x, y in ((-900, 600), (0, 600), (900, -600)):
        open_foot_at(rig, x, y)
    rig.sh("setsid -f gtk4-demo >/dev/null 2>&1")
    gtk = rig.wait_window(app_id="org.gtk.Demo4")
    rig.msg("move", "--id", gtk["id"], "--", -900, -700)
    middle = next(w for w in rig.windows() if w["position"] == [0, 600])
    rig.msg("focus", "--id", middle["id"])
    camera = rig.settle(rig.camera)
    before = rig.settle(rig.windows)
    wait_saved(rig)

    rig.relogin()
    after = rig.wait_for(lambda: all_running(rig, 4), "four windows running", timeout=60)
    after = rig.settle(rig.windows)

    assert slots(after) == slots(before)
    assert rig.camera() == pytest.approx(camera, abs=1)
    (focused,) = [w for w in after if w["is_focused"]]
    assert focused["position"] == [0, 600]


def top(w):
    return w["position"][1] + w["size"][1] / 2


def bottom(w):
    return w["position"][1] - w["size"][1] / 2


@pytest.mark.session_mode("login")
@pytest.mark.config(RELAUNCH)
@pytest.mark.config(TOGGLE)
def test_a_toggled_pair_with_a_window_docked_above_comes_back_docked(rig):
    c = open_foot_at(rig, -356, 0)
    d = open_foot_at(rig, 356, 0)
    x = open_foot_at(rig, 0, round(top(c) + GAP + c["size"][1] / 2))
    for w in (c, d):
        rig.msg("focus", "--id", w["id"])
        rig.inp(TOGGLE_MINIMAL)
        rig.settle(lambda: rig.window(w["id"]))
    toggled = rig.settle(rig.windows)
    pair = sorted((w for w in toggled if w["id"] != x["id"]), key=lambda w: w["position"][0])
    (above,) = [w for w in toggled if w["id"] == x["id"]]
    assert [bottom(above) - top(w) for w in pair] == pytest.approx([GAP, GAP], abs=1)
    # A stand-in undoes the toggle, so each comes back saved with its bar.
    stored = wait_saved(rig, exact=False)

    rig.relogin()
    rig.wait_for(lambda: all_running(rig, 3), "three windows running", timeout=60)
    after = sorted(rig.settle(rig.windows), key=lambda w: w["position"][1])

    *pair, above = after
    assert [bottom(above) - top(w) for w in pair] == pytest.approx([GAP, GAP], abs=1)
    assert slots(after) == slots(stored)
    assert all(w["size"][1] == above["size"][1] for w in pair)


@pytest.mark.session_mode("login")
@pytest.mark.config(RELAUNCH)
def test_a_slow_relaunch_command_comes_back_in_its_slot_once_and_is_not_doubled(rig):
    window = open_foot_at(rig, 400, 300)
    rig.msg("relaunch-command", "--id", window["id"], "--", "sh", "-c",
            "unset XDG_ACTIVATION_TOKEN DESKTOP_STARTUP_ID; sleep 10; exec foot")
    wait_saved(rig)

    for _ in range(2):
        rig.relogin()
        started = time.monotonic()
        back = rig.wait_for(lambda: all_running(rig, 1), "foot back", timeout=40)
        waited = time.monotonic() - started
        rig.sh("sleep 3")
        (back,) = rig.settle(rig.windows)
        assert (back["position"], back["size"]) == (window["position"], window["size"])
        assert waited > 7, f"back after {waited:.0f} s: the slow command did not run"
        wait_saved(rig)
