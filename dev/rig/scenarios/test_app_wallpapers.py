"""Desktops whose wallpaper is a layer surface that covers the whole display
and takes input, with driftwm's own background off: DankMaterialShell, with
its bar and popups, and hyprpaper. The canvas still moves under them with the
modifier held."""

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
HYPRPAPER = """ipc = off
splash = false
wallpaper {{
    monitor =
    path = {}
    fit_mode = cover
}}
"""


def test_dank_material_shell_opens_its_popups_and_the_canvas_pans_under_it(rig):
    # With these two it does not greet a new user.
    app = realapps.App(rig, "dms", {".config/dms/.firstlaunch": "",
                                    ".config/dms/.changelog-2.1": ""})
    app.start("/opt/dms/bin/dms", "run", "-c", "/opt/dms/dms")
    realapps.wait_layer(rig, BAR, timeout=40)
    rig.settle(lambda: len(app.lines(r"\.attach\(")), error=WaitTimeout)
    x, y = 1200, 800

    for name, show in (
        (DASH, lambda: rig.inp("goto {} {} , click left".format(*CLOCK))),
        (DESKTOP_MENU, lambda: rig.inp(f"goto {x} {y} , click right")),
        (SPOTLIGHT, lambda: app.run("/opt/dms/bin/dms", "ipc", "call", "spotlight", "toggle")),
    ):
        realapps.assert_escape_closes(rig, app, name, show)

    realapps.assert_mod_drag_pans(rig, x, y)
    realapps.assert_mod_scroll_zooms(rig, x, y)
    app.assert_no_protocol_error()


@pytest.mark.usefixtures("virtual_gpu")
@pytest.mark.config(VIRTUAL_GPU)
def test_hyprpaper_covers_the_display_and_the_canvas_pans_under_it(rig):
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
    realapps.assert_mod_drag_pans(rig, width // 2, height // 2)
    realapps.assert_mod_scroll_zooms(rig, width // 2, height // 2)
    app.assert_no_protocol_error()
