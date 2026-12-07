"""Where windows map: beside the focused one by default, and per rule at a
position, as a widget, fullscreen, or pinned to the screen."""

import time

import pytest
from apps import ppm

GAP = 12
RED = bytes([255, 0, 0])
RULES = {"window_rules": [
    {"app_id": "rig-placed", "position": [500, 300]},
    {"app_id": "rig-widget", "widget": True, "size": [900, 300]},
    {"app_id": "rig-full", "fullscreen": True},
    {"app_id": "rig-pin", "pinned_to_screen": True, "position": [400, 200], "size": [300, 200]},
]}


def red_foot(rig, app_id):
    rig.sh(f"setsid -f foot --app-id {app_id} -o {rig.foot_background('ff0000')} >/dev/null 2>&1")


def pixel(image, x, y):
    _, _, rows = image
    return rows[y][x * 3:x * 3 + 3]


def test_a_new_window_lands_beside_the_focused_one_takes_focus_and_the_camera_follows(rig):
    first = rig.client("rig-first")
    second = rig.client("rig-second")

    (x1, y1), (w1, h1) = first["position"], first["size"]
    (x2, y2), (w2, h2) = second["position"], second["size"]
    beside = (abs(abs(x2 - x1) - ((w1 + w2) / 2 + GAP)) <= 1 and y1 == y2) or \
             (abs(abs(y2 - y1) - ((h1 + h2) / 2 + GAP)) <= 1 and x1 == x2)
    assert beside, f"{second['position']} is not {GAP} px beside {first['position']}"
    assert second["is_focused"] and not rig.window(first["id"])["is_focused"]
    camera = rig.settle(rig.camera)
    assert camera == pytest.approx(tuple(second["position"]), abs=max(w2, h2) / 2)


@pytest.mark.config(RULES)
def test_a_position_rule_maps_exactly_there_focused_with_the_camera_on_it(rig):
    rig.client("rig-first")
    placed = rig.client("rig-placed")

    assert placed["position"] == [500, 300] and placed["is_focused"]
    assert rig.settle(rig.camera) == pytest.approx((500, 300), abs=1)


@pytest.mark.config(RULES)
def test_a_widget_maps_unfocused_and_stays_below_a_window_moved_over_it(rig):
    window = rig.client("rig-first")
    red_foot(rig, "rig-widget")
    widget = rig.wait_window(app_id="rig-widget")
    assert widget["is_widget"] and not widget["is_focused"]
    assert rig.window(window["id"])["is_focused"]

    # The widget's middle under the window's middle; both centred on screen.
    rig.msg("move", "--id", widget["id"], "--", *window["position"])
    rig.settle(lambda: rig.window(widget["id"]))
    rig.msg("camera", "--", *window["position"])
    rig.settle(rig.camera)
    rig.inp("goto 5 5")
    time.sleep(0.3)

    # Wider than the window: it shows at the sides and not in the middle.
    shot = ppm(rig.shot("widget-below.ppm"))
    assert pixel(shot, 960 + 420, 540) == RED
    assert pixel(shot, 960, 540) != RED


@pytest.mark.config(RULES)
def test_a_fullscreen_rule_maps_fullscreen_and_closing_it_returns_focus(rig):
    first = rig.client("rig-first")
    rig.sh("setsid -f foot --app-id rig-full >/dev/null 2>&1")
    (full,) = rig.wait_for(lambda: rig.state()["fullscreen"], "the fullscreen window")
    assert full["app_id"] == "rig-full"
    assert all(w["app_id"] != "rig-full" for w in rig.windows()), "it was also a normal window"

    rig.msg("close", "--id", full["id"])

    rig.wait_for(lambda: rig.state()["fullscreen"] == [], "the close")
    assert rig.wait_for(lambda: rig.window(first["id"])["is_focused"], "focus back")
    assert rig.settle(rig.camera) == pytest.approx(tuple(first["position"]), abs=1)


@pytest.mark.config(RULES)
def test_a_pinned_rule_maps_at_its_screen_place_and_size_and_ignores_a_pan(rig):
    rig.client("rig-first")
    red_foot(rig, "rig-pin")
    (pin,) = rig.wait_for(lambda: rig.state()["pinned"], "the pinned window")
    assert (pin["position"], pin["size"]) == ([400, 200], [300, 200])
    rig.inp("goto 5 5")
    time.sleep(0.3)
    # Output-relative and Y-up: centred 400 right of and 200 above the
    # middle; the size takes in the title bar at the top.
    inside = [(1360, 340), (1360 - 140, 340 - 60), (1360 + 140, 340 + 90)]
    before = ppm(rig.shot("pin-before.ppm"))

    camera = rig.camera()
    rig.msg("camera", "--", round(camera[0] + 200), round(camera[1]))
    rig.settle(rig.camera)
    time.sleep(0.3)
    after = ppm(rig.shot("pin-after.ppm"))

    for x, y in inside:
        assert pixel(before, x, y) == RED and pixel(after, x, y) == RED
    assert rig.state()["pinned"] == [pin]
