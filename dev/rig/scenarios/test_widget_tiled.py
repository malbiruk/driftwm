"""Widgets are told they are tiled, as every window is: a movable foot widget
resized by its border follows the pointer to the pixel instead of rounding
to whole cells, and a GTK widget with a size rule maps at the rule's size and
position and stays there."""

import statistics
import time

import pytest
from apps import screen_rect

pytestmark = pytest.mark.vm_only("the cases drag with injected input, or need the guest's "
                                 "session bus for gtk4-demo's app_id")

RULES = {"window_rules": [
    {"app_id": "tiledwidget", "widget": "movable", "decoration": "server"},
    {"app_id": "rig-plain", "decoration": "server"},
    {"app_id": "org.gtk.Demo4", "widget": True, "size": [900, 640], "position": [300, -200]},
]}
# 26.5 cells of foot's 6 px wide font in the guest: a resize rounded down to
# whole cells ends 3 px short, more than the 1 px a `goto` may stop short.
TRAVEL = 159
# Under a cell's width: the drag moves the pointer 1 px a frame.
PIXEL_STEPS = 3


def widths(trace, wid):
    """The window's width each time it changed in the trace."""
    seen = []
    for _, state in trace.states():
        window = next((w for w in state["windows"] if w["id"] == wid), None)
        if window and (not seen or seen[-1] != window["size"][0]):
            seen.append(window["size"][0])
    return seen


def drag_right_border(rig, window):
    """Hold the right resize border and drag it TRAVEL px right, the first
    120 px a pixel at a time. Returns the pointer's travel, the widths seen
    meanwhile, and the window once released."""
    left, top, right, bottom = screen_rect(rig, window)
    # The middle of the resize band, which reaches 8 px past the frame.
    x, y = right + 4, (top + bottom) // 2
    rig.inp(f"goto {x} {y}")
    start = rig.cursor()["x"]
    trace = rig.trace_start(7)
    time.sleep(1.3)
    rig.inp(f"down left , move 120 0 --steps 120 --ms 2400 , goto {x + TRAVEL} {y} , sleep 0.3")
    travel = rig.cursor()["x"] - start
    rig.inp("up left")
    after = rig.settle(lambda: rig.window(window["id"]))
    return travel, widths(trace.result(), window["id"]), after


def assert_follows_the_pointer(rig, app_id):
    rig.sh(f"setsid -f foot --app-id {app_id} >/dev/null 2>&1")
    window = rig.wait_window(app_id=app_id)

    travel, seen, after = drag_right_border(rig, window)

    steps = [b - a for a, b in zip(seen, seen[1:]) if b > a]
    assert after["size"][0] - window["size"][0] == pytest.approx(travel, abs=1), \
        f"travel {travel:.1f}, widths {window['size'][0]} -> {after['size'][0]}, seen {seen}"
    assert statistics.median(steps) <= PIXEL_STEPS, f"steps {steps}, seen {seen}"


@pytest.mark.config(RULES)
def test_a_movable_foot_widget_resized_by_its_border_follows_the_pointer_to_the_pixel(rig):
    assert_follows_the_pointer(rig, "tiledwidget")


@pytest.mark.config(RULES)
def test_a_plain_foot_window_resized_by_its_border_follows_the_pointer_to_the_pixel(rig):
    assert_follows_the_pointer(rig, "rig-plain")


@pytest.mark.config(RULES)
def test_a_gtk_widget_with_a_size_rule_maps_at_its_size_and_position_and_stays(rig):
    rig.need("gtk4-demo")
    trace = rig.trace(6, launch="gtk4-demo")

    mapped = [w for _, state in trace.states() for w in state["windows"]
              if w["app_id"] == "org.gtk.Demo4"]
    assert mapped, "gtk4-demo did not map"
    assert {(tuple(w["position"]), tuple(w["size"])) for w in mapped} == {((300, -200), (900, 640))}
    final = rig.settle(lambda: rig.window(mapped[0]["id"]))
    assert (final["position"], final["size"]) == ([300, -200], [900, 640])
