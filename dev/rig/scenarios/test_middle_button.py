"""A held button is kept back until driftwm knows whether it is a click or a
drag. These follow the bare middle button bound to pan-viewport through the
cases where that decision meets something else: a real paste, a second
button, fullscreen, a binding, a window behind, a zoomed-out view."""

import pytest
from apps import paste_once_more, paste_target, wait_pastes
from conftest import WaitTimeout

MIDDLE_PANS = {"mouse": {"anywhere": {"middle": "pan-viewport"}}}
# The default [zoom] interact_min.
INTERACT_MIN = 0.5


def buttons_at_least(rig, wev, mark, count):
    return rig.wait_for(lambda: len(b := wev.buttons(since=mark)) >= count and b,
                        f"{count} button events at wev")


@pytest.mark.config(MIDDLE_PANS)
def test_a_middle_click_pastes_into_a_terminal_and_a_middle_drag_pastes_nothing(rig):
    window = paste_target(rig)
    rig.inp(f"goto-window {window['id']}")
    camera0 = rig.camera()

    rig.inp("click middle")
    wait_pastes(rig, 1)
    assert rig.camera() == camera0

    rig.inp("down middle , move 120 60 --steps 30 --ms 300 , sleep 0.15 , up middle")
    assert rig.settle(rig.camera) != camera0
    assert paste_once_more(rig, window) == 2


@pytest.mark.config(MIDDLE_PANS)
def test_a_middle_click_on_a_window_behind_focuses_it_and_pastes(rig):
    behind = paste_target(rig)
    front = rig.client("rig-front")
    assert not rig.window(behind["id"])["is_focused"]

    rig.inp(f"goto-window {behind['id']} , click middle")

    wait_pastes(rig, 1)
    assert rig.wait_for(lambda: rig.window(behind["id"])["is_focused"], "focus behind")
    assert not rig.window(front["id"])["is_focused"]


@pytest.mark.config(MIDDLE_PANS)
def test_middle_held_while_left_clicks_reaches_the_app_in_order_and_nothing_sticks(rig):
    wev = rig.wev()
    rig.inp(f"goto-window {wev.id}")
    camera0 = rig.camera()
    mark = wev.mark()

    rig.inp("down middle , sleep 0.1 , click left , sleep 0.1 , up middle")

    assert buttons_at_least(rig, wev, mark, 4) == [
        ("middle", True), ("left", True), ("left", False), ("middle", False)]
    assert rig.camera() == camera0
    # Nothing held: plain motion afterwards neither pans nor drags.
    rig.inp("move 80 40 --steps 10 --ms 150")
    assert rig.settle(rig.camera) == camera0
    wev.click()
    assert wev.buttons(since=mark) == [
        ("middle", True), ("left", True), ("left", False), ("middle", False),
        ("left", True), ("left", False)]


@pytest.mark.config(MIDDLE_PANS)
def test_a_left_click_during_a_middle_drag_ends_cleanly_with_no_paste(rig):
    window = paste_target(rig)
    rig.inp(f"goto-window {window['id']}")
    camera0 = rig.camera()

    rig.inp("down middle , move 60 30 --steps 10 --ms 150 , click left , up middle")
    camera1 = rig.settle(rig.camera)
    rig.inp("move 80 40 --steps 10 --ms 150")

    assert camera1 != camera0
    assert rig.settle(rig.camera) == camera1, "the pan went on after the release"
    assert paste_once_more(rig, window) == 1


def test_left_held_while_right_clicks_reaches_the_app_in_order_and_nothing_sticks(rig):
    wev = rig.wev()
    rig.inp(f"goto-window {wev.id}")
    mark = wev.mark()

    rig.inp("down left , sleep 0.1 , click right , sleep 0.1 , up left")

    assert buttons_at_least(rig, wev, mark, 4) == [
        ("left", True), ("right", True), ("right", False), ("left", False)]


@pytest.mark.config(MIDDLE_PANS)
def test_over_a_fullscreen_app_a_middle_click_reaches_it_and_a_drag_leaves_and_pans(rig):
    wev = rig.wev()
    rig.msg("focus", "--id", wev.id)
    rig.msg("action", "toggle-fullscreen")
    rig.wait_for(lambda: [f["id"] for f in rig.state()["fullscreen"]] == [wev.id], "fullscreen")
    rig.inp("goto 960 540")
    camera0 = rig.camera()
    mark = wev.mark()

    rig.inp("click middle")
    assert buttons_at_least(rig, wev, mark, 2) == [("middle", True), ("middle", False)]
    assert [f["id"] for f in rig.state()["fullscreen"]] == [wev.id]

    mark = wev.mark()
    rig.inp("down middle , move 120 60 --steps 30 --ms 300 , sleep 0.15 , up middle")
    assert rig.wait_for(lambda: rig.state()["fullscreen"] == [], "fullscreen left")
    assert rig.settle(rig.camera) != camera0
    wev.click()
    assert wev.buttons(since=mark) == [("left", True), ("left", False)]


@pytest.mark.config(MIDDLE_PANS)
def test_alt_middle_fits_the_window_and_again_restores_it_and_the_app_sees_no_button(rig):
    wev = rig.wev()
    rig.inp(f"goto-window {wev.id}")
    window0 = rig.window(wev.id)
    mark = wev.mark()

    rig.inp("key-down leftalt , click middle , key-up leftalt")
    fitted = rig.settle(lambda: rig.window(wev.id))
    rig.inp(f"goto-window {wev.id} , key-down leftalt , click middle , key-up leftalt")
    restored = rig.settle(lambda: rig.window(wev.id))

    assert fitted["size"][0] > window0["size"][0] and fitted["size"][1] > window0["size"][1]
    assert (restored["position"], restored["size"]) == (window0["position"], window0["size"])
    wev.click()
    assert wev.buttons(since=mark) == [("left", True), ("left", False)]


@pytest.mark.config(MIDDLE_PANS)
def test_zoomed_out_a_middle_drag_over_a_window_pans_and_neither_closes_nor_pastes(rig):
    window = paste_target(rig)
    other = rig.client("rig-other")
    rig.msg("zoom", 0.4)
    if rig.settle(rig.zoom) >= INTERACT_MIN:
        pytest.fail(f"the zoom stopped at {rig.zoom()}, not below interact_min")

    # Below interact_min a middle click closes the window under it
    # (test_pick_mode.py); held into a drag it is the pan.
    camera0 = rig.settle(rig.camera)
    rig.inp(f"goto-window {window['id']} , down middle , move 120 60 --steps 30 --ms 300 , "
            "sleep 0.15 , up middle")
    assert rig.settle(rig.camera) != camera0
    assert {w["id"] for w in rig.windows()} == {window["id"], other["id"]}
    rig.msg("zoom", 1)
    rig.settle(rig.zoom, error=WaitTimeout)
    rig.msg("camera", "--", *rig.window(window["id"])["position"])
    rig.settle(rig.camera, error=WaitTimeout)
    assert paste_once_more(rig, window) == 1


@pytest.mark.config(MIDDLE_PANS)
def test_a_middle_click_on_empty_canvas_unfocuses(rig):
    window = rig.client("rig-alone")
    assert window["is_focused"]
    left = window["position"][0] - window["size"][0] / 2
    camera = rig.camera()
    # Well left of the window, on the screen: x is the window's left edge
    # minus 200 px, in screen coordinates.
    x = 960 + (left - camera[0]) - 200

    rig.inp(f"goto {x:.0f} 540 , click middle")

    assert rig.wait_for(lambda: not rig.window(window["id"])["is_focused"], "unfocus")
