"""Resizing by the frame: driftwm's invisible border around a server-decorated
window at zoom 1 and zoomed out, a client-decorated window's own edge, and a
pinned window."""

import pytest
from apps import screen_rect

pytestmark = pytest.mark.vm_only("every case drags the frame with injected input")

SERVER_WEV = {"window_rules": [
    {"title": "wev", "decoration": "server"},
    {"app_id": "rig-pinned", "pinned_to_screen": True, "decoration": "server",
     "position": [0, 0], "size": [600, 400]},
]}
# The resize band reaches 8 px past the frame on the canvas, so fewer on
# the screen zoomed out: a press at its middle stays inside it whatever the
# pointer position's rounding.
BAND = 8


def edges(window):
    (x, y), (w, h) = window["position"], window["size"]
    return {"left": x - w / 2, "right": x + w / 2, "top": y + h / 2, "bottom": y - h / 2}


def drag_border(rig, window, side, dx, dy):
    left, top, right, bottom = screen_rect(rig, window)
    x, y = (left + right) // 2, (top + bottom) // 2
    out = BAND * rig.state()["outputs"][0]["zoom"] / 2
    x = {"left": round(left - out), "right": round(right + out)}.get(side, x)
    y = {"top": round(top - out), "bottom": round(bottom + out)}.get(side, y)
    rig.inp(f"goto {x} {y} , down left , move {dx} {dy} --steps 10 --ms 200 , sleep 0.1 , "
            "up left")


@pytest.mark.config(SERVER_WEV)
def test_at_zoom_one_the_right_and_bottom_borders_resize_by_exactly_the_drag(rig):
    wev = rig.wev()
    before = rig.window(wev.id)

    drag_border(rig, before, "right", 60, 0)
    wider = rig.settle(lambda: rig.window(wev.id))
    drag_border(rig, wider, "bottom", 0, 40)
    after = rig.settle(lambda: rig.window(wev.id))

    assert after["size"] == [before["size"][0] + 60, before["size"][1] + 40]
    assert edges(after)["left"] == pytest.approx(edges(before)["left"], abs=1)
    assert edges(after)["top"] == pytest.approx(edges(before)["top"], abs=1)


@pytest.mark.config(SERVER_WEV)
def test_zoomed_out_to_half_the_left_and_top_borders_resize_by_twice_the_drag(rig):
    wev = rig.wev()
    rig.msg("zoom", 0.5)
    rig.settle(rig.zoom)
    before = rig.window(wev.id)

    drag_border(rig, before, "left", -40, 0)
    wider = rig.settle(lambda: rig.window(wev.id))
    drag_border(rig, wider, "top", 0, -20)
    after = rig.settle(lambda: rig.window(wev.id))

    assert after["size"] == [before["size"][0] + 80, before["size"][1] + 40]
    assert edges(after)["right"] == pytest.approx(edges(before)["right"], abs=1)
    assert edges(after)["bottom"] == pytest.approx(edges(before)["bottom"], abs=1)


def test_a_client_decorated_window_resizes_from_its_own_edge(rig):
    rig.sh("setsid -f gtk4-demo >/dev/null 2>&1")
    before = rig.wait_window(app_id="org.gtk.Demo4")

    drag_border(rig, before, "right", 60, 0)
    after = rig.settle(lambda: rig.window(before["id"]))

    assert after["size"][0] - before["size"][0] == pytest.approx(60, abs=2)
    assert edges(after)["left"] == pytest.approx(edges(before)["left"], abs=1)


@pytest.mark.config(SERVER_WEV)
def test_a_pinned_window_resizes_from_its_border(rig):
    rig.sh("setsid -f foot --app-id rig-pinned >/dev/null 2>&1")
    (before,) = rig.wait_for(lambda: rig.state()["pinned"], "the pin")

    drag_border(rig, before, "right", 40, 0)
    (after,) = rig.settle(lambda: rig.state()["pinned"])

    # foot rounds an interactive resize to whole cells.
    assert 30 <= after["size"][0] - before["size"][0] <= 48
    assert edges(after)["left"] == pytest.approx(edges(before)["left"], abs=1)
