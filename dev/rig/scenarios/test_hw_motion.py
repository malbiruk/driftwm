import shlex

import pytest
from conftest import alacritty, foot
from pixels import off_dominant

pytestmark = pytest.mark.hw

# A dozen windows spread wide enough that the zoom floor (half of what fits
# them all) lies below 0.1 on a common screen.
GRID = [(x, y) for y in (4000, 0, -4000) for x in (-9000, -3000, 3000, 9000)]
SIZE = (800, 500)
PALETTE = ["c02060", "20a040", "3060c0", "c08020", "8030b0", "20a0a0",
           "a04020", "60a020", "2040a0", "b02080", "40c080", "c06060"]
FLIGHT_ZOOMS = (0.5, 1, 0.3, 0.8)
STOP_SECONDS = 0.4
FAR_OUT = 0.1


def open_dozen(rig, gl_only):
    """Twelve windows on GRID: alacritty (GL), and foot (shared memory)
    on every other one unless `gl_only`."""
    for i, colour in enumerate(PALETTE):
        app_id = f"rig-motion-{i}"
        rig.spawn(alacritty(app_id, colour) if gl_only or i % 2 == 0 else foot(app_id, colour))
    windows = [rig.wait_window(app_id=f"rig-motion-{i}", timeout=30) for i in range(len(PALETTE))]
    for window, (x, y) in zip(windows, GRID):
        rig.msg("resize", "--id", window["id"], *SIZE)
        rig.msg("move", "--id", window["id"], "--", x, y)
    return windows


def fly(rig, steps):
    """Run `msg` commands inside the session, STOP_SECONDS apart: no
    round trip through the rig tool between two of them."""
    script = "; ".join(f"driftwm msg {shlex.join(map(str, step))} >/dev/null; sleep {STOP_SECONDS}"
                       for step in steps)
    rig.sh(f"set -e; {script}", timeout=len(steps) * STOP_SECONDS + 60)


def test_camera_flights_and_zooms_over_a_dozen_windows_flip_cleanly(rig):
    open_dozen(rig, gl_only=False)
    steps = []
    for i, (x, y) in enumerate(GRID):
        steps += [("camera", "--", x, y), ("zoom", FLIGHT_ZOOMS[i % len(FLIGHT_ZOOMS)])]

    fly(rig, steps)
    state = rig.settle(rig.state)
    image = rig.grab("motion-landed")

    # The camera advances on timers even when flips fail, so landing on the
    # view proves nothing: the log is the assertion.
    rig.assert_log_clean(rig.log_start)
    assert len(state["outputs"]) == rig.output_count
    assert len(state["windows"]) == len(PALETTE)
    assert off_dominant(image, enough=100) >= 100, "the frame after the flights is blank"


@pytest.mark.config({"background": {"type": "none"}})
def test_far_out_with_no_background_flights_over_gl_windows_flip_cleanly(rig):
    open_dozen(rig, gl_only=True)
    floor = rig.msg("zoom", FAR_OUT)["Zoom"]
    rig.settle(rig.zoom)

    fly(rig, [("camera", "--", x, y) for x, y in GRID + GRID[::-1]])
    state = rig.settle(rig.state)
    image = rig.grab("motion-far-out")

    rig.assert_log_clean(rig.log_start)
    assert state["zoom"] == pytest.approx(floor, abs=1e-3)
    assert floor <= 0.2, f"the zoom floor is {floor}: not far out"
    assert len(state["windows"]) == len(PALETTE)
    assert off_dominant(image, enough=100) >= 100, "the frame after the flights is blank"
