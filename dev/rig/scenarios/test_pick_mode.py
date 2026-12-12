"""Pick mode, below `interact_min`: a mouse middle click closes the window
under it or dismisses a stand-in, and a touchpad three-finger tap does the
same once its wait for a swipe is over, unless by then the zoom has left
pick mode or the pointer has moved onto another window."""

import time

import pytest

pytestmark = pytest.mark.vm_only("every case injects input in the guest")

PICK = {"zoom": {"min": 0.1, "interact_min": 0.5},
        "input": {"trackpad": {"tap_to_click": True}}}
PICK_ZOOM = 0.3
TAP = "pad-hold 3 0.08"
# The tap's middle click waits this long for a swipe before it acts.
HOLD_BACK = 0.3


def two_windows(rig):
    """a and b well apart on one row, both on screen in pick mode."""
    a, b = rig.client("rig-a"), rig.client("rig-b")
    rig.msg("move", "--id", a["id"], "--", -1000, 0)
    rig.msg("move", "--id", b["id"], "--", 1000, 0)
    rig.msg("camera", "--", 0, 0)
    rig.msg("zoom", PICK_ZOOM)
    rig.settle(rig.state)
    return a["id"], b["id"]


def gone(rig, wid):
    return rig.wait_for(lambda: rig.window(wid) is None, f"window {wid} gone", timeout=5)


def still_there_after_the_hold_back(rig, *wids):
    time.sleep(HOLD_BACK + 0.7)
    return [wid for wid in wids if rig.window(wid) is not None]


@pytest.mark.config(PICK)
def test_a_middle_click_closes_the_window_under_it_and_only_that_one(rig):
    a, b = two_windows(rig)

    rig.inp(f"goto-window {a} , click middle")

    gone(rig, a)
    assert rig.window(b) is not None


@pytest.mark.config(PICK)
def test_a_middle_click_on_a_stand_in_dismisses_it(rig):
    # foot's own app_id, so it resolves to foot.desktop: a stand-in needs one.
    rig.spawn(["foot"])
    wid = rig.wait_window(app_id="foot")["id"]
    other = rig.client("rig-other")
    rig.msg("move", "--id", wid, "--", -1000, 0)
    rig.msg("move", "--id", other["id"], "--", 1000, 0)
    rig.msg("suspend", "--id", wid)
    rig.wait_for(lambda: rig.window(wid)["suspended"], "the stand-in")
    rig.msg("camera", "--", 0, 0)
    rig.msg("zoom", PICK_ZOOM)
    rig.settle(rig.state)

    rig.inp(f"goto-window {wid} , click middle")

    gone(rig, wid)
    assert rig.window(other["id"]) is not None


@pytest.mark.config(PICK)
def test_a_three_finger_tap_closes_the_window_under_the_pointer(rig):
    a, b = two_windows(rig)

    rig.inp(f"goto-window {a} , {TAP}")

    gone(rig, a)
    assert rig.window(b) is not None


@pytest.mark.config(PICK)
def test_a_three_finger_tap_closes_nothing_once_the_zoom_leaves_pick_mode(rig):
    a, b = two_windows(rig)
    rig.msg("camera", "--", *rig.window(a)["position"])
    rig.settle(rig.camera)

    # mod+0 resets the zoom to 1, about the view's centre, where a stays.
    rig.inp(f"goto 960 540 , {TAP} , key-down leftmeta , key 0 , key-up leftmeta")
    left = still_there_after_the_hold_back(rig, a, b)
    zoom = rig.settle(rig.zoom)
    rig.msg("zoom", PICK_ZOOM)
    rig.settle(rig.zoom)
    rig.inp(f"goto-window {a} , {TAP}")

    assert zoom == pytest.approx(1.0)
    assert left == [a, b]
    gone(rig, a)


@pytest.mark.config(PICK)
def test_a_three_finger_tap_closes_nothing_once_the_pointer_moves_to_another_window(rig):
    a, b = two_windows(rig)

    rig.inp(f"goto-window {a} , {TAP} , goto-window {b} --ms 60")
    left = still_there_after_the_hold_back(rig, a, b)
    rig.inp(f"goto-window {b} , {TAP}")

    assert left == [a, b]
    gone(rig, b)
