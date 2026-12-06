"""Animations the shared viewport tick drives: a window drag held at a screen
edge pans with the window, and a flight on one display keeps going after the
cursor leaves for the other."""

import pytest
from conftest import fit_speed

# navigation.edge_pan.speed_max's default: the scenario sets none.
SPEED_MAX = 10.0
# Screen px/s that one unit of speed covers.
UNIT = 180


def test_a_window_drag_held_at_an_edge_pans_with_the_window_and_stops_on_release(rig):
    window = rig.client("rig-held")
    rig.inp(f"goto-window {window['id']} , key-down leftalt , down left , goto 0 540 --ms 400")
    cameras = rig.trace(2.0).cameras()
    rig.inp("up left , key-up leftalt")
    released = rig.settle(rig.camera)
    moved = rig.settle(lambda: rig.window(window["id"]))
    cursor = rig.cursor()

    vx, vy = fit_speed(cameras)
    assert vx == pytest.approx(-SPEED_MAX * UNIT, rel=0.05) and abs(vy) < 1
    # The window stays under the cursor, which rests on the edge.
    assert moved["position"][0] - moved["size"][0] / 2 < cursor["canvas"]["x"]
    assert cursor["canvas"]["x"] < moved["position"][0] + moved["size"][0] / 2
    assert rig.settle(rig.camera, interval=0.5) == released


@pytest.mark.heads(2)
def test_a_flight_on_the_second_display_runs_on_after_the_cursor_leaves_it(rig):
    rig.inp("goto 2880 540")
    trace = rig.trace_start(2.5)
    rig.sh("sleep 0.4")
    rig.msg("camera", 8000, 0)
    rig.inp("goto 960 540")
    assert rig.cursor()["output"] == "Virtual-1"

    second = [tuple(o["camera"]) for _, s in trace.result().states()
              for o in s["outputs"] if o["name"] == "Virtual-2"]
    steps = [c for c, p in zip(second[1:], second) if c != p]
    assert len(steps) > 10, "the flight jumped instead of animating"
    assert second[-1] == pytest.approx((8000, 0), abs=0.5)
    first = next(tuple(o["camera"]) for o in rig.state()["outputs"] if o["name"] == "Virtual-1")
    assert first == pytest.approx((0, 0), abs=0.5)
