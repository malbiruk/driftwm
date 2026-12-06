import re

import pytest
from apps import title_bar
from conftest import WaitTimeout

XY = re.compile(r"x, y: (-?[\d.]+), (-?[\d.]+)")
SSD = {"window_rules": [{"app_id": "rig-ssd", "decoration": "server"}]}
DRAG = (160, 100)


def last_xy(events, iface, kinds):
    found = [XY.search(text) for i, e, text in events if i == iface and e in kinds]
    assert found and found[-1], f"no {iface} {'/'.join(kinds)} event"
    return float(found[-1][1]), float(found[-1][2])


def tap_where_the_pointer_is(rig, wev, output=None, output_left=0):
    """Touch the screen point the pointer sits on: the client must get the
    touch at the surface point it got the pointer at. The cursor is in
    layout pixels, a touchscreen in its own output's, which starts at
    `output_left` in the layout."""
    cursor = rig.cursor()
    pointer = last_xy(wev.events(), "wl_pointer", ("enter", "motion"))
    flag = f" --output {output}" if output else ""
    mark = wev.mark()
    rig.inp(f"touch-tap 1 {cursor['x'] - output_left} {cursor['y']}{flag}")
    touch = rig.wait_for(lambda: [e for e in wev.events(mark) if e[0] == "wl_touch"], "the tap")
    return pointer, last_xy(touch, "wl_touch", ("down",))


def test_a_tap_lands_on_the_surface_point_under_it(rig):
    wev = rig.wev()
    rig.inp(f"goto-window {wev.id} 0.3 0.4")

    pointer, touch = tap_where_the_pointer_is(rig, wev)

    assert touch == pytest.approx(pointer, abs=1)


@pytest.mark.heads(2)
def test_a_tap_on_the_second_display_lands_on_the_surface_point_under_it(rig):
    rig.inp("goto 2880 540")
    rig.msg("camera", 3000, 0)
    rig.settle(lambda: rig.state()["outputs"])
    wev = rig.wev()
    rig.inp(f"goto-window {wev.id} 0.6 0.5")
    assert rig.cursor()["output"] == "Virtual-2"

    # Plugged second, Virtual-2 sits right of Virtual-1.
    pointer, touch = tap_where_the_pointer_is(rig, wev, output="Virtual-2", output_left=1920)

    assert touch == pytest.approx(pointer, abs=1)


@pytest.mark.config({"touch": {"anywhere": {"3-finger-tap": "zoom-out"}}})
def test_a_three_finger_tap_bound_to_an_action_runs_it(rig):
    rig.inp("goto 1700 900")

    rig.inp("touch-tap 3 960 540")

    assert rig.settle(rig.zoom) == pytest.approx(1 / 1.1)


def title_bar_on_the_first_display(rig):
    """A server-decorated window on Virtual-1 and a point on its title bar,
    with Virtual-2 looking at empty canvas."""
    rig.inp("goto 2880 540")
    rig.msg("camera", 3000, 0)
    rig.inp("goto 960 540")
    window = rig.client("rig-ssd")
    rig.settle(lambda: rig.state()["outputs"], error=WaitTimeout)
    return window, title_bar(rig, window)


def position(rig, window):
    return rig.settle(lambda: rig.window(window["id"])["position"], error=WaitTimeout)


def moved(window, now):
    return now[0] - window["position"][0], now[1] - window["position"][1]


@pytest.mark.heads(2)
@pytest.mark.config(SSD)
def test_a_finger_on_a_title_bar_drags_the_window_with_it(rig):
    window, (x, y) = title_bar_on_the_first_display(rig)

    rig.inp(f"touch-drag {x} {y} {x + DRAG[0]} {y + DRAG[1]} --output Virtual-1")

    assert moved(window, position(rig, window)) == pytest.approx((DRAG[0], -DRAG[1]), abs=2)


@pytest.mark.heads(2)
@pytest.mark.config(SSD)
def test_a_finger_on_the_other_display_neither_drags_nor_drops_a_window_in_a_touch_move(rig):
    window, (x, y) = title_bar_on_the_first_display(rig)
    half = (DRAG[0] // 2, DRAG[1] // 2)

    try:
        rig.inp(f"touch-down a {x} {y} --output Virtual-1 , sleep 0.15 , "
                f"touch-move a {x + half[0]} {y + half[1]}")
        halfway = position(rig, window)
        rig.inp("touch-down b 960 540 --output Virtual-2 , sleep 0.15 , touch-move b 1160 740")
        # One read, not a settle: each touchscreen numbers its fingers from
        # slot 0, and a window the other finger carries off the display
        # edge-pans until that finger lifts, so it would never settle.
        with_b = rig.window(window["id"])["position"]
        rig.inp(f"touch-up b , touch-move a {x + DRAG[0]} {y + DRAG[1]} , sleep 0.1 , touch-up a")
    finally:
        # A finger left down would outlive the scenario into the next one.
        rig.inp("release")
    dragged = moved(window, position(rig, window))

    if moved(window, halfway) != pytest.approx((half[0], -half[1]), abs=2):
        pytest.fail(f"finger a alone did not drag the window: {halfway}")
    assert with_b == halfway, "the other display's finger dragged the window"
    assert dragged == pytest.approx((DRAG[0], -DRAG[1]), abs=2), "the drag ended early"
