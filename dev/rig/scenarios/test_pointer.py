import pytest
from conftest import WaitTimeout

MIDDLE_PANS = {"mouse": {"anywhere": {"middle": "pan-viewport"}}}


@pytest.mark.config(MIDDLE_PANS)
def test_a_middle_drag_pans_by_exactly_the_drag_and_the_client_sees_no_button(rig):
    wev = rig.wev()
    rig.inp(f"goto-window {wev.id}")
    cursor0, camera0 = rig.cursor(), rig.camera()
    mark = wev.mark()

    # The hand stops before letting go, as in a careful drag: a release in
    # mid-motion coasts even with momentum off (the xfail below).
    rig.inp("down middle , move 120 60 --steps 30 --ms 300 , sleep 0.15 , up middle")

    camera1 = rig.settle(rig.camera)
    cursor1 = rig.cursor()
    dx, dy = cursor1["x"] - cursor0["x"], cursor1["y"] - cursor0["y"]
    assert abs(dx) > 60 and abs(dy) > 30, "the pointer barely moved"
    # The canvas follows the hand: the camera moves against the drag, and
    # canvas Y points up.
    assert camera1[0] - camera0[0] == pytest.approx(-dx, abs=1)
    assert camera1[1] - camera0[1] == pytest.approx(dy, abs=1)
    assert cursor1["canvas"]["x"] == pytest.approx(cursor0["canvas"]["x"], abs=1)
    assert cursor1["canvas"]["y"] == pytest.approx(cursor0["canvas"]["y"], abs=1)
    wev.click()
    assert wev.buttons(since=mark) == [("left", True), ("left", False)]


@pytest.mark.config(MIDDLE_PANS)
def test_a_still_middle_click_reaches_the_client(rig):
    wev = rig.wev()
    rig.inp(f"goto-window {wev.id}")
    camera0 = rig.camera()
    mark = wev.mark()

    rig.inp("click middle")

    assert rig.wait_for(lambda: len(b := wev.buttons(since=mark)) >= 2 and b,
                        "the click at wev") == [("middle", True), ("middle", False)]
    assert rig.camera() == camera0


@pytest.mark.xfail(strict=True, raises=AssertionError,
                   reason="drift = 0 still coasts one frame after a release in mid-motion: "
                   "MomentumState::tick moves by velocity * dt before the decay")
@pytest.mark.config(MIDDLE_PANS)
def test_with_momentum_off_a_release_in_mid_motion_does_not_coast(rig):
    rig.inp("goto 900 500")
    cursor0, camera0 = rig.cursor(), rig.camera()

    rig.inp("down middle , move 120 60 --steps 10 --ms 300 , up middle")

    camera1 = rig.settle(rig.camera, error=WaitTimeout)
    cursor1 = rig.cursor()
    assert camera1[0] - camera0[0] == pytest.approx(-(cursor1["x"] - cursor0["x"]), abs=1)
    assert camera1[1] - camera0[1] == pytest.approx(cursor1["y"] - cursor0["y"], abs=1)
