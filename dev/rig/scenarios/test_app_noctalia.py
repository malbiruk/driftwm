"""noctalia, a desktop shell made of layer surfaces: the menu of a tray item,
whose popup takes a grab just as its bar starts to take the keyboard, and the
canvas under its desktop widgets. Screen places are noctalia's own layout,
which its pinned version holds still."""

import pytest
import realapps

pytestmark = realapps.MARKS

CONFIG = """
[shell]
setup_wizard_enabled = false
telemetry_enabled = false
offline_mode = true
[bar.main]
position = "top"
start = []
center = ["clock"]
end = ["tray"]
[desktop_widgets]
enabled = true
[desktop_widgets.widget.clock_main]
type = "clock"
cx = 400.0
cy = 300.0
"""
LAUNCHED = "/tmp/rig-noctalia-launched"
ENTRY = f"""[Desktop Entry]
Type=Application
Name=Rigentry
Exec=touch {LAUNCHED}
"""
BAR = "noctalia-bar-main"
WIDGET = "noctalia-desktop-widget-clock-clock_main"
WIDGET_AT = (400, 300)
CANVAS_AT = (960, 700)
TRAY_ICON = (1798, 17)
MENU_ENTRY_TWO = (1700, 95)
DRAG = "goto {} {} , down left , move 60 40 --steps 6 --ms 120 , up left"
GRAB_ORDER = r"set_keyboard_interactivity\(2\)|xdg_popup#[0-9]+\.grab"


@pytest.fixture
def shell(rig):
    app = realapps.App(rig, "noctalia", {
        ".config/noctalia/config.toml": CONFIG,
        ".local/share/applications/rigentry.desktop": ENTRY,
    }).start("noctalia")
    for name in (BAR, WIDGET):
        realapps.wait_layer(rig, name)
    rig.settle(lambda: len(app.lines(r"wl_surface#[0-9]+\.commit")))
    yield app


def test_a_tray_menu_stays_open_and_takes_a_click(rig, shell):
    clicks = f"{shell.home}/clicks"
    bare = rig.grab("tray").pixel(*TRAY_ICON)
    item = realapps.App(rig, "trayitem").start("python", "/mnt/rig/trayitem.py", clicks)
    rig.wait_for(lambda: rig.grab("tray").pixel(*TRAY_ICON) != bare, "the tray icon", 20)
    earlier = len(shell.lines(GRAB_ORDER))
    rig.inp("goto {} {} , click right".format(*TRAY_ICON))
    shell.wait_line(r"xdg_popup#[0-9]+\.grab", "the menu's grab")
    # The menu grows once it has its entries.
    rig.settle(lambda: shell.lines(r"xdg_popup#[0-9]+\.(configure|popup_done)"))
    if "interactivity" not in shell.lines(GRAB_ORDER)[earlier]:
        pytest.fail("setup: noctalia's bar no longer takes the keyboard before its menu's grab, "
                    "which is what this scenario is about")

    rig.inp("goto {} {} , click left".format(*MENU_ENTRY_TWO))

    rig.wait_for(lambda: "Two" in rig.sh(f"cat {clicks}").split(),
                 "the click on the menu's second entry")
    shell.assert_no_protocol_error()
    item.assert_no_protocol_error()


def test_the_canvas_pans_and_zooms_over_a_desktop_widget(rig, shell):
    camera = rig.settle(rig.camera)
    rig.inp(DRAG.format(*WIDGET_AT))
    if rig.settle(rig.camera) != camera:
        pytest.fail("setup: a plain drag on the widget pans, so the widget takes no input")

    realapps.assert_mod_drag_pans(rig, *WIDGET_AT)
    realapps.assert_mod_scroll_zooms(rig, *WIDGET_AT)


def test_its_panels_open_type_and_close_and_leave_the_canvas_free(rig, shell):
    for panel in ("control-center", "launcher"):
        before, enters = realapps.layers(rig), len(shell.lines(realapps.KEYBOARD_IN))
        shell.run("noctalia", "msg", "panel-toggle", panel)
        rig.wait_for(lambda: len(shell.lines(realapps.KEYBOARD_IN)) > enters,
                     f"{panel} open, with the keyboard")
        if panel == "launcher":
            rig.sh(f"rm -f {LAUNCHED}")
            realapps.type_text(rig, "rigentry")
            rig.settle(lambda: len(shell.lines("attach")))
            rig.inp("key enter")
            rig.wait_for(lambda: rig.sh(f"ls {LAUNCHED} 2>/dev/null || true").strip(),
                         "the launcher starting the entry typed into it")
        else:
            rig.inp("key esc")
        rig.wait_for(lambda: realapps.layers(rig) == before, f"{panel} closed")

    camera = rig.settle(rig.camera)
    rig.inp(DRAG.format(*CANVAS_AT))
    assert rig.settle(rig.camera) != camera, "a drag on bare canvas does not pan"
    shell.assert_no_protocol_error()
