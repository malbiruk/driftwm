import pytest
from conftest import BASE_CONFIG, merge

MOMENTUM = {"navigation": {"drift": None}}
# input.py's REST_SECONDS: a stroke that is not a flick rests this long
# before the fingers lift.
REST = 0.12


def stroke(rig, ops, seconds=4):
    """Run `ops` under a trace; returns the cameras and the guest time the
    fingers lifted."""
    trace = rig.trace_start(seconds)
    rig.sh("sleep 0.5")
    lines = rig.inp(ops)
    cameras = trace.result().cameras()
    lifted = float(lines[-1].split()[0]) / 1000
    return cameras, lifted


def test_a_two_finger_scroll_over_the_canvas_pans_with_the_fingers(rig):
    rig.inp("goto 960 540")
    camera0 = rig.camera()

    rig.inp("pad-scroll 0 30")
    camera1 = rig.settle(rig.camera)
    rig.inp("pad-scroll -30 0")
    camera2 = rig.settle(rig.camera)

    # Natural scrolling: the canvas follows the fingers, so the camera moves
    # against them (canvas Y points up). A 30 mm stroke is some hundreds of
    # pixels, the same on either axis.
    down = (camera1[0] - camera0[0], camera1[1] - camera0[1])
    left = (camera2[0] - camera1[0], camera2[1] - camera1[1])
    assert abs(down[0]) < 1 and 200 < down[1] < 1000, down
    assert abs(left[1]) < 1 and left[0] == pytest.approx(down[1], rel=0.1), left

    # navigation.trackpad_speed scales it: half the default, half the pan.
    rig.start(merge(BASE_CONFIG, {"navigation": {"trackpad_speed": 0.75}}))
    rig.inp("goto 960 540")
    assert travel(rig, "pad-scroll 0 30") == pytest.approx(down[1] / 2, rel=0.1)


def travel(rig, ops):
    camera0 = rig.camera()
    rig.inp(ops)
    camera1 = rig.settle(rig.camera)
    return camera1[1] - camera0[1]


FLICK = "pad-scroll 0 30 --flick --ms 150"
SLOW = "pad-scroll 0 30"


def momentum_off_then_on(rig, ops):
    """How far `ops` moves the canvas with momentum off (the base config):
    where the fingers alone put it. Then restarts with momentum on."""
    rig.inp("goto 960 540")
    off = travel(rig, ops)
    rig.start(merge(BASE_CONFIG, MOMENTUM))
    rig.inp("goto 960 540")
    return off


def test_with_momentum_a_flick_coasts_on_and_comes_to_rest(rig):
    flick_off = momentum_off_then_on(rig, FLICK)

    cameras, lifted = stroke(rig, FLICK, seconds=6)

    flick_on = cameras[-1][2] - cameras[0][2]
    assert flick_on > 2 * flick_off, (flick_on, flick_off)
    moving = [t for (t, *c), (_, *p) in zip(cameras[1:], cameras) if c != p]
    assert moving[-1] - lifted > 0.3, "the coast stopped at once"
    # The trace records changes only: the coast ended inside it if the
    # camera still sits where the trace last saw it, give or take the
    # sub-pixel tail of the decay.
    assert rig.settle(rig.camera) == pytest.approx(cameras[-1][1:], abs=1), "still coasting"


@pytest.mark.xfail(strict=True, raises=AssertionError,
                   reason="a stroke that slows to rest still moves about 40 px after the "
                   "fingers stop: momentum launches 50 ms after the last event with the speed "
                   "of the last 80 ms of events, however long the fingers then rest (with "
                   "drift = 0 that launch still moves one frame, about 15 px)")
@pytest.mark.config(MOMENTUM)
def test_with_momentum_a_stroke_that_slows_to_rest_does_not_coast(rig):
    rig.inp("goto 960 540")

    cameras, lifted = stroke(rig, SLOW)

    if cameras[-1][2] - cameras[0][2] <= 200:
        pytest.fail("the stroke did not pan")
    # Two frames after the fingers stopped, the canvas is where they put it.
    at_rest = next(c for c in reversed(cameras) if c[0] <= lifted - REST + 0.03)
    assert cameras[-1][2] - at_rest[2] == pytest.approx(0, abs=1)


def test_a_pinch_over_the_canvas_zooms_with_the_fingers(rig):
    rig.inp("goto 960 540")

    rig.inp("pad-pinch 2 0.6")
    pinched_in = rig.settle(rig.zoom)
    rig.inp("pad-pinch 2 1.4")
    pinched_out = rig.settle(rig.zoom)

    # The zoom follows the fingers' spread, a little short of it: libinput
    # measures from where it recognised the pinch.
    assert 0.55 < pinched_in < 0.75
    assert pinched_in * 1.2 < pinched_out <= 1.0


# A directional swipe never fires while the plain swipe pans.
@pytest.mark.config({"gestures": {"anywhere": {"3-finger-swipe": "none",
                                              "3-finger-swipe-left": "zoom-out"}}})
def test_a_three_finger_swipe_bound_to_an_action_runs_it(rig):
    rig.inp("goto 960 540")
    camera0 = rig.camera()

    rig.inp("pad-swipe 3 -25 0")

    assert rig.settle(rig.zoom) == pytest.approx(1 / 1.1)
    assert rig.camera() == pytest.approx(camera0, abs=1)
