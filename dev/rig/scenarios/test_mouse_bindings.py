import pytest


def edges(window):
    """left, right, top, bottom of a window frame on the canvas (Y up)."""
    (x, y), (w, h) = window["position"], window["size"]
    return x - w / 2, x + w / 2, y + h / 2, y - h / 2


def test_the_default_move_drag_moves_the_window_by_exactly_the_drag(rig):
    wev = rig.wev()
    window0 = rig.window(wev.id)
    rig.inp(f"goto-window {wev.id}")
    cursor0 = rig.cursor()
    mark = wev.mark()

    rig.inp("key-down leftalt , down left , move 80 50 --steps 20 --ms 250 , up left , "
            "key-up leftalt")

    window1 = rig.settle(lambda: rig.window(wev.id))
    cursor1 = rig.cursor()
    dx, dy = cursor1["x"] - cursor0["x"], cursor1["y"] - cursor0["y"]
    assert abs(dx) > 40 and abs(dy) > 25, "the pointer barely moved"
    assert window1["position"][0] - window0["position"][0] == pytest.approx(dx, abs=1)
    assert window1["position"][1] - window0["position"][1] == pytest.approx(-dy, abs=1)
    assert window1["size"] == window0["size"]
    wev.click()
    assert wev.buttons(since=mark) == [("left", True), ("left", False)]


def test_the_default_resize_drag_grows_the_window_by_exactly_the_drag(rig):
    # wev, not foot: foot rounds an interactive resize to whole cells.
    wev = rig.wev()
    window0 = rig.window(wev.id)
    # The bottom-right quarter takes the right and bottom edges.
    rig.inp(f"goto-window {wev.id} 0.8 0.8")
    cursor0 = rig.cursor()
    mark = wev.mark()

    rig.inp("key-down leftalt , down right , move 60 40 --steps 20 --ms 250 , up right , "
            "key-up leftalt")

    window1 = rig.settle(lambda: rig.window(wev.id))
    cursor1 = rig.cursor()
    dx, dy = cursor1["x"] - cursor0["x"], cursor1["y"] - cursor0["y"]
    assert abs(dx) > 30 and abs(dy) > 20, "the pointer barely moved"
    assert window1["size"][0] - window0["size"][0] == pytest.approx(dx, abs=1)
    assert window1["size"][1] - window0["size"][1] == pytest.approx(dy, abs=1)
    left0, _, top0, _ = edges(window0)
    left1, _, top1, _ = edges(window1)
    assert (left1, top1) == pytest.approx((left0, top0), abs=1)
    wev.click()
    assert wev.buttons(since=mark) == [("left", True), ("left", False)]
