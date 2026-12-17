"""A taskbar that lists windows per output shows a window on an output that was
turned off and on or plugged again. Quickshell keeps one foreign-toplevel
manager for the whole process and filters on each window's screens, so the
window has to enter the new wl_output after its bind; waybar makes a new
taskbar per output, so it does not depend on that."""

import json
import time

import pytest
import realapps
from pixels import near, rgb
from test_output_off import screen, turn_off, turn_on

pytestmark = pytest.mark.vm_only("virtual heads, and wlr-randr drive the guest's displays")

BAR_COLOUR = rgb("0000ff")
BUTTON_COLOUR = rgb("ff0000")
BAR_HEIGHT = 40
BAR_MIDDLE = BAR_HEIGHT // 2
BUTTON_WIDTH = 100
BAR_CONFIG = "/tmp/rig-taskbar.json"
BAR_STYLE = "/tmp/rig-taskbar.css"
STYLE = f"""
* {{ all: unset; }}
window#waybar {{ background: #{bytes(BAR_COLOUR).hex()}; }}
#taskbar button, #taskbar button.active, #taskbar button:hover {{
    background: #{bytes(BUTTON_COLOUR).hex()};
    min-width: {BUTTON_WIDTH}px;
    min-height: 30px;
    margin: 5px 10px 5px 0;
}}
"""


def bar_is_up(image):
    """The bar's colour at its far right, where no button reaches."""
    return near(image.pixel(image.width - 10, BAR_MIDDLE), BAR_COLOUR)


def button_runs(image):
    """The (first, last) x of each run of button colour along the bar's middle."""
    runs, first = [], None
    for x in range(image.width):
        if near(image.pixel(x, BAR_MIDDLE), BUTTON_COLOUR):
            first = x if first is None else first
        elif first is not None:
            runs.append((first, x - 1))
            first = None
    if first is not None:
        runs.append((first, image.width - 1))
    return runs


def button_pixels(image):
    """How many pixels of the bar are button colour."""
    total = 0
    for y in range(BAR_HEIGHT):
        row = image.row(y)
        total += sum(near(row[i:i + 3], BUTTON_COLOUR) for i in range(0, len(row), 3))
    return total


def buttons_on(rig, head):
    image = screen(rig, head)
    return len(button_runs(image)) if bar_is_up(image) else None


def wait_buttons(rig, head, count, timeout=8):
    """`count` buttons on head `head`, the bar itself up, and still `count`
    after a moment: a bar that is missing cannot pass for a missing button, and
    a button that is shown twice does not pass for one."""
    rig.wait_for(lambda: bar_is_up(screen(rig, head)), f"the bar on head {head}", timeout)
    rig.wait_for(lambda: buttons_on(rig, head) == count, f"{count} buttons on head {head}",
                 timeout)
    end = time.monotonic() + 1.5
    while time.monotonic() < end:
        assert buttons_on(rig, head) == count, f"head {head} did not keep {count} buttons"
    return screen(rig, head)


SHELL = """
import Quickshell
import Quickshell.Wayland
import QtQuick

ShellRoot {
    Variants {
        model: Quickshell.screens
        PanelWindow {
            id: panel
            required property var modelData
            screen: modelData
            anchors { top: true; left: true; right: true }
            implicitHeight: %(height)d
            exclusiveZone: %(height)d
            color: "#%(bar)s"
            function onThisScreen(toplevel) {
                for (let i = 0; i < toplevel.screens.length; i++)
                    if (toplevel.screens[i] === panel.screen) return true
                return false
            }
            Row {
                Repeater {
                    model: ToplevelManager.toplevels
                    Item {
                        required property var modelData
                        visible: panel.onThisScreen(modelData)
                        width: %(width)d + 10
                        height: %(height)d
                        Rectangle { y: 5; width: %(width)d; height: 30; color: "#%(button)s" }
                    }
                }
            }
        }
    }
}
""" % {"height": BAR_HEIGHT, "width": BUTTON_WIDTH, "bar": bytes(BAR_COLOUR).hex(),
       "button": bytes(BUTTON_COLOUR).hex()}


@pytest.fixture
def quickshell(rig):
    rig.need("wlr-randr")
    app = realapps.App(rig, "taskbar", {"shell.qml": SHELL})

    def start():
        app.start("quickshell", "-p", f"{app.home}/shell.qml")

    yield start
    rig.sh("pkill -x quickshell; true", check=False)


@pytest.fixture
def taskbar(rig):
    rig.need("wlr-randr", "waybar")
    bar = {"layer": "top", "position": "top", "height": BAR_HEIGHT, "exclusive": True,
           "modules-left": ["wlr/taskbar"],
           "wlr/taskbar": {"all-outputs": False, "format": " "}}
    rig.sh(f"cat > {BAR_CONFIG}", stdin=json.dumps(bar))
    rig.sh(f"cat > {BAR_STYLE}", stdin=STYLE)

    def start():
        rig.sh(f"setsid -f waybar -c {BAR_CONFIG} -s {BAR_STYLE} >/dev/null 2>&1")

    yield start
    rig.sh("pkill -x waybar; true", check=False)


def off_and_on(rig):
    turn_off(rig)
    rig.wait_outputs(1)
    turn_on(rig)
    rig.wait_outputs(2)


def replug(rig):
    rig.head(1, "off")
    rig.wait_outputs(1)
    rig.head(1, "1920x1080")
    rig.wait_outputs(2)


def listed_again(rig, start, windows, change):
    for i in range(windows):
        rig.client(f"taskbar-{i}")
    start()
    wait_buttons(rig, 0, windows, 20)
    size = button_pixels(wait_buttons(rig, 1, windows, 20))
    assert size > 0

    change(rig)

    assert button_pixels(wait_buttons(rig, 1, windows)) == size
    assert buttons_on(rig, 0) == windows


@pytest.mark.usefixtures("apps_disk")
@pytest.mark.heads(2)
def test_quickshell_lists_a_window_on_a_display_turned_off_and_on(rig, quickshell):
    listed_again(rig, quickshell, 1, off_and_on)


@pytest.mark.usefixtures("apps_disk")
@pytest.mark.heads(2)
def test_quickshell_lists_a_window_on_a_display_plugged_again(rig, quickshell):
    listed_again(rig, quickshell, 1, replug)


@pytest.mark.usefixtures("apps_disk")
@pytest.mark.heads(2)
def test_quickshell_lists_two_windows_once_each_on_a_display_turned_off_and_on(rig, quickshell):
    listed_again(rig, quickshell, 2, off_and_on)


@pytest.mark.heads(2)
def test_waybar_lists_a_window_on_a_display_turned_off_and_on(rig, taskbar):
    """waybar makes a new taskbar per output, so it never relies on the enter for a rebound wl_output."""
    listed_again(rig, taskbar, 1, off_and_on)
