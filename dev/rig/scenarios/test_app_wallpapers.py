"""Desktops whose wallpaper is a layer surface that covers the whole display
and takes input, with driftwm's own background off: DankMaterialShell, with
its bar and popups, and hyprpaper. The wallpaper counts as empty canvas: what
is bound there moves the canvas, and the rest reaches the program."""

import pytest
import realapps
from conftest import VIRTUAL_GPU, WaitTimeout
from pixels import png, read_ppm

pytestmark = [*realapps.MARKS, pytest.mark.config({"background": {"type": "none"}})]

# DankMaterialShell's own layout, held still by its pinned version.
CLOCK = (960, 22)
BAR, DASH, DESKTOP_MENU, SPOTLIGHT = ("dms:bar", "dms:dash", "dms:desktop-context-menu",
                                      "dms:spotlight")
WALLPAPER = (0x30, 0x90, 0x50)
# A place on DankMaterialShell's wallpaper, away from its bar.
X, Y = 1200, 800
AXIS = r"wl_pointer#[0-9]+\.axis\("
TOUCH_DOWN, TOUCH_UP, TOUCH_CANCEL = (rf"wl_touch#[0-9]+\.{event}\("
                                      for event in ("down", "up", "cancel"))
HYPRPAPER = """ipc = off
splash = false
wallpaper {{
    monitor =
    path = {}
    fit_mode = cover
}}
"""


def count(app, event):
    return len(app.lines(event))


def start_dms(rig):
    # With these two it does not greet a new user.
    app = realapps.App(rig, "dms", {".config/dms/.firstlaunch": "",
                                    ".config/dms/.changelog-2.1": ""})
    app.start("/opt/dms/bin/dms", "run", "-c", "/opt/dms/dms")
    realapps.wait_layer(rig, BAR, timeout=40)
    settle_drawing(rig, app)
    return app


def settle_drawing(rig, app):
    rig.settle(lambda: count(app, r"\.attach\("), error=WaitTimeout)


def start_hyprpaper(rig):
    """hyprpaper on the virtual display, once its image is in every corner;
    returns it with the display's size."""
    width, height = rig.state()["outputs"][0]["size"]
    if (width, height) != (1024, 768):
        pytest.fail(f"setup: driftwm drives a display of {width}x{height}, not the virtual one")
    app = realapps.App(rig, "hyprpaper")
    rig.put(f"{app.home}/wall.png", png(64, 64, lambda x, y: WALLPAPER))
    rig.put(f"{app.home}/hyprpaper.conf", HYPRPAPER.format(f"{app.home}/wall.png"))
    app.start("hyprpaper", "-c", f"{app.home}/hyprpaper.conf")
    realapps.wait_layer(rig, "hyprpaper")
    corners = [(x, y) for x in (4, width - 5) for y in (4, height - 5)]

    def shown():
        # grim, as the VM's own screenshots show its other display.
        shot = read_ppm(rig.sh_bytes("grim -t ppm -"))
        return all(shot.pixel(*corner) == WALLPAPER for corner in corners)

    rig.wait_for(shown, "the wallpaper in every corner")
    return app, width, height


def test_dank_material_shell_opens_its_popups_and_the_canvas_pans_under_it(rig):
    app = start_dms(rig)

    for name, show in (
        (DASH, lambda: rig.inp("goto {} {} , click left".format(*CLOCK))),
        (DESKTOP_MENU, lambda: rig.inp(f"goto {X} {Y} , click right")),
        (SPOTLIGHT, lambda: app.run("/opt/dms/bin/dms", "ipc", "call", "spotlight", "toggle")),
    ):
        realapps.assert_escape_closes(rig, app, name, show)

    realapps.assert_mod_drag_pans(rig, X, Y)
    realapps.assert_mod_scroll_zooms(rig, X, Y)
    app.assert_no_protocol_error()


def test_a_plain_drag_the_wheel_and_the_trackpad_move_the_canvas_over_a_shells_wallpaper(rig):
    app = start_dms(rig)
    buttons, axes = count(app, realapps.BUTTON), count(app, AXIS)

    realapps.assert_drag_pans(rig, X, Y)
    realapps.assert_scroll_zooms(rig, X, Y)
    before = rig.settle(rig.camera)
    rig.inp("pad-scroll 15 0")
    assert rig.settle(rig.camera) != before, "a two-finger scroll left the canvas where it was"
    before = rig.settle(rig.zoom)
    rig.inp("pad-pinch 2 0.6")
    assert rig.settle(rig.zoom) < before, "a two-finger pinch did not zoom out"

    # The right click shows that the program listens, so nothing above went to it.
    rig.inp(f"goto {X} {Y} , click right")
    rig.wait_for(lambda: count(app, realapps.BUTTON) >= buttons + 2, "the click at the program")
    pressed = app.lines(realapps.BUTTON)[buttons:]
    assert len(pressed) == 2 and all(", 273, " in line for line in pressed), \
        f"the program got more than the right click: {pressed}"
    assert count(app, AXIS) == axes, "the program got a scroll"
    app.assert_no_protocol_error()


def test_a_left_click_reaches_a_shells_wallpaper_at_the_release_and_clears_window_focus(rig):
    app = start_dms(rig)
    window = rig.client("rig-focus")["id"]
    rig.msg("move", "--id", window, "--", -700, 300)
    rig.msg("focus", "--id", window)
    rig.msg("camera", "--", 0, 0)
    camera = rig.settle(rig.camera)
    if not rig.window(window)["is_focused"]:
        pytest.fail("setup: the window is not focused")
    buttons = count(app, realapps.BUTTON)

    rig.inp(f"goto {X} {Y} , down left , sleep 0.3")
    held = count(app, realapps.BUTTON) - buttons
    rig.inp("up left")
    rig.wait_for(lambda: count(app, realapps.BUTTON) == buttons + 2, "the click at the program")
    assert held == 0, "the program got the press before the release"
    assert not rig.window(window)["is_focused"], "the window kept the focus"
    assert rig.settle(rig.camera) == camera
    app.assert_no_protocol_error()


def test_a_shells_desktop_menu_opens_works_and_closes(rig):
    app = start_dms(rig)
    camera = rig.settle(rig.camera)

    def open_menu():
        rig.inp(f"goto {X} {Y} , click right")
        realapps.wait_layer(rig, DESKTOP_MENU)
        settle_drawing(rig, app)

    for close in ("goto 300 900 , click left", "key esc", "touch-tap 1 300 900"):
        open_menu()
        rig.inp(close)
        realapps.wait_layer(rig, DESKTOP_MENU, shown=False)
    assert rig.settle(rig.camera) == camera, "closing the menu moved the canvas"

    open_menu()
    windows = len(rig.windows())
    rig.inp(f"goto {X + 40} {Y + 30} , sleep 0.3 , click left")
    realapps.wait_layer(rig, DESKTOP_MENU, shown=False)
    rig.wait_for(lambda: len(rig.windows()) == windows + 1, "the window of the menu's first entry")
    app.assert_no_protocol_error()


def test_a_tap_reaches_a_shells_wallpaper_and_a_finger_that_moves_pans(rig):
    app = start_dms(rig)
    downs, ups, cancels = (count(app, e) for e in (TOUCH_DOWN, TOUCH_UP, TOUCH_CANCEL))
    camera = rig.settle(rig.camera)

    rig.inp(f"touch-drag {X} {Y} {X - 300} {Y}")
    moved = rig.settle(rig.camera)
    assert moved[0] - camera[0] > 200, f"the canvas went from {camera} to {moved}"
    rig.wait_for(lambda: count(app, TOUCH_CANCEL) == cancels + 1, "the cancel at the program")

    rig.inp(f"touch-tap 1 {X} {Y}")
    rig.wait_for(lambda: count(app, TOUCH_UP) > ups, "the tap at the program")
    seen = tuple(count(app, e) for e in (TOUCH_DOWN, TOUCH_UP, TOUCH_CANCEL))
    assert seen == (downs + 2, ups + 1, cancels + 1), \
        "the program did not get one cancelled finger, then one whole tap"
    assert rig.settle(rig.camera) == moved, "the tap moved the canvas"
    app.assert_no_protocol_error()


def test_a_shells_bar_keeps_a_pinch_and_lets_a_swipe_pan(rig):
    app = start_dms(rig)
    rig.inp("goto 500 22")

    before = rig.settle(rig.zoom)
    rig.inp("pad-pinch 2 0.6")
    assert rig.settle(rig.zoom) == before, "a pinch over the bar zoomed the canvas"
    before = rig.settle(rig.camera)
    rig.inp("pad-swipe 3 20 0")
    assert rig.settle(rig.camera) != before, "a three-finger swipe left the canvas where it was"
    app.assert_no_protocol_error()


@pytest.mark.usefixtures("virtual_gpu")
@pytest.mark.config(VIRTUAL_GPU)
def test_hyprpaper_covers_the_display_and_the_canvas_pans_under_it(rig):
    app, width, height = start_hyprpaper(rig)
    realapps.assert_mod_drag_pans(rig, width // 2, height // 2)
    realapps.assert_mod_scroll_zooms(rig, width // 2, height // 2)
    app.assert_no_protocol_error()


@pytest.mark.usefixtures("virtual_gpu")
@pytest.mark.config(VIRTUAL_GPU)
def test_a_plain_drag_and_the_wheel_move_the_canvas_over_hyprpaper(rig):
    app, width, height = start_hyprpaper(rig)
    realapps.assert_drag_pans(rig, width // 2, height // 2)
    realapps.assert_scroll_zooms(rig, width // 2, height // 2)
    app.assert_no_protocol_error()
