"""The bare cursor's edge pan at the default speeds across a 200 px zone: it
ramps up towards a bare edge, reaches full speed on every edge's last pixel,
and beside a bar pans flat at full speed but never over the bar itself."""

import json
import time

import pytest
from conftest import fit_speed

pytestmark = pytest.mark.vm_only("every case moves the cursor with injected input")

ZONE = 200
# The defaults, left out of the config so that a changed default fails here.
SPEED_MIN, SPEED_MAX = 4.0, 10.0
# Screen px/s that one unit of speed covers, whatever the refresh.
UNIT = 180
EDGE_RAMP = {"navigation": {"edge_pan": {"cursor_pan": True, "cursor_zone": ZONE}}}
BAR_WIDTH = 53
BAR_CONFIG = "/tmp/rig-waybar.json"


def ramp(depth):
    """px per second at `depth` px from a bare edge: the speeds in UNITs,
    eased in as the square of how far into the zone the cursor is."""
    t = (ZONE - depth) / ZONE
    return (SPEED_MIN + (SPEED_MAX - SPEED_MIN) * t * t) * t * UNIT


def pan_at(rig, x, y):
    """Camera speed (vx, vy) in px/s, Y-up, while the cursor rests near x, y,
    from a guest-side trace taken once it has arrived: on its way out it
    crosses the shallower part of the zone. Also returns where the cursor
    rested: `goto` stops within a pixel, which near the zone's start is about
    a tenth of the pan speed."""
    rig.inp(f"goto 960 540 , goto {x} {y} , sleep 0.3")
    cameras = rig.trace(1.5).cameras()
    rested = rig.cursor()
    rig.inp("goto 960 540")
    if len({tuple(c[1:]) for c in cameras}) <= 1:
        return (0.0, 0.0), rested
    return fit_speed(cameras), rested


def pan_speed(rig, x, y):
    return pan_at(rig, x, y)[0]


@pytest.mark.config(EDGE_RAMP)
@pytest.mark.parametrize("depth", [190, 100, 0])
def test_towards_a_bare_edge_the_pan_ramps_up_to_full_speed(rig, depth):
    (vx, vy), rested = pan_at(rig, depth, 540)

    assert -vx == pytest.approx(ramp(rested["x"]), rel=0.05, abs=1)
    assert abs(vy) < 1


@pytest.mark.config(EDGE_RAMP)
@pytest.mark.parametrize("x, y, vx, vy", [(1919, 540, 1, 0), (960, 0, 0, 1), (960, 1079, 0, -1)],
                         ids=["right", "top", "bottom"])
def test_every_edges_last_pixel_pans_at_full_speed(rig, x, y, vx, vy):
    speed = pan_speed(rig, x, y)

    assert speed == pytest.approx((vx * SPEED_MAX * UNIT, vy * SPEED_MAX * UNIT), rel=0.05, abs=1)


@pytest.mark.config(EDGE_RAMP)
def test_a_corner_pans_diagonally_no_faster_than_an_edge(rig):
    vx, vy = pan_speed(rig, 0, 0)

    assert (vx * vx + vy * vy) ** 0.5 == pytest.approx(SPEED_MAX * UNIT, rel=0.05)
    assert -vx == pytest.approx(vy, rel=0.05)


@pytest.fixture
def left_bar(rig):
    # No modules, so only `width` sizes the bar: a clock's text, in the
    # guest's fallback font, widens it past BAR_WIDTH at some minutes.
    bar = {"layer": "top", "position": "left", "width": BAR_WIDTH, "exclusive": True,
           "modules-left": []}
    rig.sh(f"cat > {BAR_CONFIG} && setsid -f waybar -c {BAR_CONFIG} >/dev/null 2>&1",
           stdin=json.dumps(bar))
    rig.wait_for(lambda: rig.state()["layers"], "the bar")
    time.sleep(0.5)


@pytest.mark.config(EDGE_RAMP)
@pytest.mark.parametrize("beside", [2, 100, 195])
def test_beside_a_bar_the_zone_pans_flat_at_full_speed(rig, left_bar, beside):
    vx, vy = pan_speed(rig, BAR_WIDTH + beside, 540)

    assert -vx == pytest.approx(SPEED_MAX * UNIT, rel=0.05)
    assert abs(vy) < 1


@pytest.mark.config(EDGE_RAMP)
@pytest.mark.parametrize("x", [BAR_WIDTH // 2, BAR_WIDTH + 208])
def test_over_the_bar_and_past_its_zone_nothing_pans(rig, left_bar, x):
    assert pan_speed(rig, x, 540) == (0.0, 0.0)


@pytest.mark.config(EDGE_RAMP)
def test_with_a_bar_on_the_left_the_bare_right_edge_still_ramps(rig, left_bar):
    (vx, vy), rested = pan_at(rig, 1919 - 100, 540)

    assert vx == pytest.approx(ramp(1919 - rested["x"]), rel=0.05)
    assert abs(vy) < 1
