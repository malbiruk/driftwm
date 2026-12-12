"""The adaptive pan on a real mouse: a drag held past its threshold pans and
coasts, a quick flick steps to the nearest window in the pan sense, and a
flick over a fullscreen window leaves fullscreen with the session alive."""

import time

import pytest
from conftest import merge

pytestmark = pytest.mark.vm_only("every case injects input in the guest")

THRESHOLD_MS = 400
ADAPTIVE = {"navigation": {"drift": None},
            "mouse": {"anywhere": {"mod+right": f"adaptive-pan center {THRESHOLD_MS}"}}}
APP = ("--window-size-pixels=400x300",)
# Empty canvas under the row of windows, in screen px of a view centred on b.
ON_CANVAS = (960, 950)


def flick(dx, ms=40, steps=4):
    # The key and the button come from two devices: written back to back, a
    # press over a fullscreen window was now and then taken without the
    # modifier, which no hand is quick enough to do.
    return (f"key-down leftmeta , sleep 0.05 , down right , "
            f"move {dx} 0 --steps {steps} --ms {ms} , up right , key-up leftmeta")


def row_of_three(rig):
    """a, b and c 700 px apart on one row, b focused and in the middle of the
    view."""
    windows = [rig.client(f"rig-{name}", *APP) for name in "abc"]
    for window, x in zip(windows, (-700, 0, 700)):
        rig.msg("move", "--id", window["id"], "--", x, 0)
    rig.msg("focus", "--id", windows[1]["id"])
    rig.msg("camera", "--", 0, 0)
    rig.settle(rig.camera)
    return [rig.settle(lambda w=w: rig.window(w["id"])) for w in windows]


def focused(rig):
    return [w["id"] for w in rig.windows() if w["is_focused"]]


@pytest.mark.config(ADAPTIVE)
def test_a_drag_held_past_the_threshold_pans_and_coasts(rig):
    rig.inp("goto 760 540")
    camera0 = rig.camera()
    cursor0 = rig.cursor()

    rig.inp("key-down leftmeta , down right , move 100 0 --steps 10 --ms 300 , "
            "move 200 0 --steps 10 --ms 200 , up right , key-up leftmeta")

    camera1 = rig.settle(rig.camera, interval=0.3)
    dragged = rig.cursor()["x"] - cursor0["x"]
    if dragged < 250:
        pytest.fail(f"the pointer moved {dragged} px")
    # The view goes against the pointer, and on past it once released.
    assert camera1[0] - camera0[0] < -1.3 * dragged, (camera0, camera1, dragged)
    assert camera1[1] == pytest.approx(camera0[1], abs=1)


@pytest.mark.config(ADAPTIVE)
def test_a_quick_flick_centres_the_nearest_window_in_the_pan_sense(rig):
    a, b, c = row_of_three(rig)
    rig.inp(f"goto {ON_CANVAS[0]} {ON_CANVAS[1]}")

    rig.inp(flick(40))
    assert rig.settle(rig.camera) == pytest.approx(tuple(a["position"]), abs=1)
    assert focused(rig) == [a["id"]]

    rig.inp(flick(-40))
    assert rig.settle(rig.camera) == pytest.approx(tuple(b["position"]), abs=1)
    assert focused(rig) == [b["id"]]


@pytest.mark.config(ADAPTIVE)
def test_a_quick_flick_that_barely_moved_neither_steps_nor_coasts(rig):
    a, b, c = row_of_three(rig)
    rig.inp(f"goto {ON_CANVAS[0]} {ON_CANVAS[1]}")
    camera0 = rig.camera()

    rig.inp(flick(3, ms=30, steps=3))
    camera1 = rig.camera()
    time.sleep(0.2)
    camera2 = rig.camera()

    assert camera2 == camera1, "the view moved after the release"
    # The drag itself panned: the binding was live.
    assert camera1[0] == pytest.approx(camera0[0] - 3, abs=0.5), (camera0, camera1)
    # Short enough to count as a click on the canvas, which may unfocus, but
    # a step would have focused a neighbour.
    assert not {a["id"], c["id"]} & set(focused(rig))


@pytest.mark.config(ADAPTIVE)
def test_a_quick_flick_over_a_fullscreen_window_leaves_it_and_the_session_answers(rig):
    a, b, c = row_of_three(rig)
    rig.msg("action", "toggle-fullscreen")
    rig.wait_for(lambda: [f["id"] for f in rig.state()["fullscreen"]] == [b["id"]], "fullscreen")
    rig.inp("goto 960 540")

    rig.inp(flick(40))

    answered = rig.sh("timeout 1 driftwm msg --json state >/dev/null; echo $?").split()[-1]
    assert answered == "0", "msg state did not answer within a second of the flick"
    assert rig.wait_for(lambda: rig.state()["fullscreen"] == [], "fullscreen left")
    assert rig.settle(rig.camera) == pytest.approx(tuple(a["position"]), abs=1)
    assert focused(rig) == [a["id"]]


FENCED = merge(ADAPTIVE, {"canvas": {"size": [2400, 1300]}})


@pytest.mark.config(FENCED)
def test_a_long_drag_stops_at_the_canvas_wall_with_the_view_centre_on_it(rig):
    state = rig.state()
    (x, y), (w, h) = state["canvas"]["position"], state["canvas"]["size"]
    left = x - w / 2
    rig.inp("goto 300 540")
    for _ in range(3):
        rig.inp("key-down leftmeta , down right , move 1200 0 --steps 40 --ms 800 , "
                "up right , key-up leftmeta , goto 300 540")
        rig.settle(rig.camera, interval=0.3)

    camera = rig.settle(rig.camera, interval=0.3)
    assert camera[0] == pytest.approx(left, abs=1), (camera, state["canvas"])
