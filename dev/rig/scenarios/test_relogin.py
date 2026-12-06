import json

import pytest

SESSION_FILE = "~/.local/state/driftwm/session.json"


def saved_foot(rig):
    """The session file's foot entries, as (position, size)."""
    text = rig.sh(f"cat {SESSION_FILE} 2>/dev/null || true")
    found = []

    def walk(node):
        if isinstance(node, dict):
            if node.get("app_id") == "foot" and "position" in node:
                found.append((node["position"], node["size"]))
            for value in node.values():
                walk(value)
        elif isinstance(node, list):
            for value in node:
                walk(value)

    walk(json.loads(text) if text.strip() else None)
    return found


def open_foot_off_centre(rig):
    """A foot window moved and resized away from where a new one lands, so a
    restore that drops the saved geometry shows; returned once the session
    store has written that geometry. The store writes a second after the last
    change and never at logout."""
    # foot's own app_id, so it resolves to foot.desktop: a window without an
    # entry is never saved.
    rig.sh("setsid -f foot >/dev/null 2>&1")
    window = rig.wait_window(app_id="foot")
    first = rig.wait_for(lambda: saved_foot(rig), "foot saved")
    rig.msg("move", "--id", window["id"], "--", 640, -310)
    rig.msg("resize", "--id", window["id"], 560, 380)
    window = rig.settle(lambda: rig.window(window["id"]))
    assert window["position"] != [0, 0] and window["size"] != first[0][1]
    rig.wait_for(lambda: saved_foot(rig) not in ([], first), "the new geometry saved")
    rig.settle(lambda: saved_foot(rig), interval=1.5)
    return window


def foot_windows(rig):
    return [w for w in rig.windows() if w["app_id"] == "foot"]


@pytest.mark.session_mode("login")
def test_a_window_open_at_logout_comes_back_as_a_stand_in(rig):
    before = open_foot_off_centre(rig)

    rig.relogin()
    (after,) = rig.wait_for(lambda: foot_windows(rig), "foot back after the relogin")

    assert after["suspended"] and "pid" not in after
    assert (after["position"], after["size"]) == (before["position"], before["size"])


@pytest.mark.session_mode("login")
@pytest.mark.config({"session": {"restore_windows": "relaunch"}})
def test_with_relaunch_a_window_open_at_logout_comes_back_running(rig):
    before = open_foot_off_centre(rig)

    rig.relogin()
    rig.wait_for(lambda: any("pid" in w for w in foot_windows(rig)),
                 "foot relaunched after the relogin")

    # The relaunched window takes the stand-in's place, not a second one.
    (after,) = rig.settle(lambda: foot_windows(rig))
    assert not after["suspended"] and after["pid"] != before["pid"]
    assert (after["position"], after["size"]) == (before["position"], before["size"])
