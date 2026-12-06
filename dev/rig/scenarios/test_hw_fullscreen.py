import math
import time

import pytest
from conftest import alacritty
from pixels import near, rgb, share, strays, to_screen

pytestmark = pytest.mark.hw

APP_ID = "rig-fullscreen"
BACKGROUND = "3060c0"
# A new line every 20 ms: the client commits a frame of its own all along.
REDRAW = ("sh", "-c", "while :; do date +%N; sleep 0.02; done")
# Logical px around the window's geometry that its text, shadow (14 px) and
# anything the client draws outside the geometry may change.
MARGIN = 64


def fullscreen_ids(rig):
    return [f["id"] for f in rig.state()["fullscreen"]]


def window_box(rig, state, wid, scale):
    """The window's rectangle on the shot, widened by MARGIN on every side."""
    output = rig.output_info(state)
    window = next(w for w in state["windows"] if w["id"] == wid)
    x, y = to_screen(output, window["position"], scale)
    half_w = (window["size"][0] / 2 * output["zoom"] + MARGIN) * scale
    half_h = (window["size"][1] / 2 * output["zoom"] + MARGIN) * scale
    return int(x - half_w), int(y - half_h), math.ceil(x + half_w), math.ceil(y + half_h)


def back_on_canvas(rig, wid, before, box_before, colour):
    """(stray pixels, centre pixel) of the first shot after leaving whose
    canvas around the window repeats `before` and whose window shows its
    colour at the centre; else of the last shot in 5 s: the window may
    still be animating back from the fullscreen rectangle."""
    deadline = time.monotonic() + 5
    while True:
        state = rig.state()
        after = rig.grab("fullscreen-after")
        scale = rig.scale(after, state)
        window = next(w for w in state["windows"] if w["id"] == wid)
        centre = after.pixel(*to_screen(rig.output_info(state), window["position"], scale))
        stray = strays(before, after, [box_before, window_box(rig, state, wid, scale)],
                       enough=10000)
        if (stray == 0 and near(centre, colour)) or time.monotonic() > deadline:
            return stray, centre
        time.sleep(0.2)


def test_a_redrawing_gl_client_in_fullscreen_flips_cleanly_and_leaving_shows_the_canvas(rig):
    colour = rgb(BACKGROUND)
    rig.spawn(alacritty(APP_ID, BACKGROUND, *REDRAW))
    window = rig.wait_window(app_id=APP_ID)
    rig.msg("focus", "--id", window["id"])
    state = rig.settle(rig.state)
    before = rig.grab("fullscreen-before")
    box_before = window_box(rig, state, window["id"], rig.scale(before, state))

    rig.msg("action", "toggle-fullscreen")
    rig.wait_for(lambda: window["id"] in fullscreen_ids(rig), "the window in fullscreen")
    entered = rig.state()["fullscreen"]
    time.sleep(3)
    during = rig.grab("fullscreen-during")
    rig.msg("action", "toggle-fullscreen")
    rig.wait_for(lambda: not fullscreen_ids(rig) and rig.window(window["id"]),
                 "the window back on the canvas")
    rig.settle(rig.state)
    stray, centre = back_on_canvas(rig, window["id"], before, box_before, colour)

    rig.assert_log_clean(rig.log_start)
    assert [(f["id"], f["output"]) for f in entered] == [(window["id"], rig.output)]
    assert share(during, colour) > 0.6, "the fullscreen client did not cover the screen"
    assert near(centre, colour), f"after leaving, the window's centre is {centre}, not #{BACKGROUND}"
    assert stray == 0, (
        f"after leaving, {stray} pixels (counting stops at 10000) of the canvas around the "
        "window differ from before")
