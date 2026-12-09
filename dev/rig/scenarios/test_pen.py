import re

import pytest
from apps import screen_rect
from conftest import NO_INPUT, WaitTimeout

pytestmark = pytest.mark.vm_only("the pen is fake-pen's uinput device, and no injected input "
                                 "reaches real hardware")

LOG = "/tmp/rig-gtk-wayland.log"
# An event the client received, as WAYLAND_DEBUG prints it.
EVENT = re.compile(r"^\[[\d:.]+\] \{[^}]*\} (\w+)#\d+\.(\w+)\((.*)\)$")
TIP = ("proximity_in", "down", "up", "proximity_out")
TABLET = {"input": {"tablet": {"map_to_output": "Virtual-1"}}}
LEFT_MOVES = {**TABLET, "mouse": {"on-window": {"left": "move-window"}}}
DRAG = (150, 100)


def received(rig, since):
    lines = rig.sh(f"tail -n +{since + 1} {LOG}").splitlines()
    return [m.groups() for m in map(EVENT.match, lines) if m]


def xy(args):
    x, y = args.split(", ")[-2:]
    return float(x), float(y)


def gtk_demo(rig):
    rig.sh(f"WAYLAND_DEBUG=1 setsid -f gtk4-demo > {LOG} 2>&1")
    return rig.wait_window(app_id="org.gtk.Demo4")


def middle(rig, window):
    left, top, right, bottom = screen_rect(rig, window)
    return (left + right) / 2, (top + bottom) / 2


def pen(rig, command, *points):
    """fake-pen `command` through screen points of Virtual-1; returns the
    tablet tool events the app received, up to the pen leaving."""
    if rig.hw:
        pytest.skip(NO_INPUT)
    since = int(rig.sh(f"wc -l < {LOG}"))
    w, h = rig.state()["outputs"][0]["size"]
    rig.sh(f"python3 /mnt/scripts/fake-pen {command} "
           + " ".join(f"{x / w},{y / h}" for x, y in points), timeout=30)
    events = rig.wait_for(lambda: (e := received(rig, since)) and
                          any(ev == "proximity_out" for _, ev, _ in e) and e,
                          "the pen's proximity_out", error=WaitTimeout)
    return [(event, args) for iface, event, args in events if iface == "zwp_tablet_tool_v2"]


def position(rig, window):
    return rig.settle(lambda: rig.window(window["id"])["position"], error=WaitTimeout)


@pytest.mark.config(TABLET)
def test_a_pen_tap_reaches_a_gtk_app_as_tablet_events_at_the_point_under_it(rig):
    window = gtk_demo(rig)
    rig.inp(f"goto-window {window['id']}")
    cursor = rig.cursor()
    pointer = xy([args for iface, event, args in received(rig, 0)
                  if iface == "wl_pointer" and event in ("enter", "motion")][-1])
    # The pointer leaves the window, so from its leave on, every event there
    # is the pen's.
    before_leave = int(rig.sh(f"wc -l < {LOG}"))
    rig.inp("goto 1919 1079")
    rig.wait_for(lambda: any(i == "wl_pointer" and e == "leave"
                             for i, e, _ in received(rig, before_leave)), "the pointer's leave")
    since = int(rig.sh(f"wc -l < {LOG}"))

    rig.sh(f"python3 /mnt/scripts/fake-pen tap {cursor['x'] / 1920},{cursor['y'] / 1080}",
           timeout=30)

    events = rig.wait_for(lambda: (e := received(rig, since)) and
                          any(ev == "proximity_out" for _, ev, _ in e) and e, "the pen tap")
    tool = [(event, args) for iface, event, args in events if iface == "zwp_tablet_tool_v2"]
    assert [event for event, _ in tool if event in TIP] == list(TIP)
    at_down = [args for event, args in tool[:[e for e, _ in tool].index("down")]
               if event == "motion"][-1]
    assert xy(at_down) == pytest.approx(pointer, abs=2)
    # While the pen is in range the app hears the tool, and on wl_pointer only
    # the enter that the pen's arrival brings.
    names = [(iface, event) for iface, event, _ in events]
    in_range = events[names.index(("zwp_tablet_tool_v2", "proximity_in")):
                      names.index(("zwp_tablet_tool_v2", "proximity_out"))]
    assert not [e for e in in_range if e[0] == "wl_pointer" and e[1] not in ("enter", "frame")], \
        "the pen also drove the pointer"


@pytest.mark.config(LEFT_MOVES)
def test_with_a_bare_left_move_binding_a_pen_tap_still_reaches_the_app_and_moves_nothing(rig):
    window = gtk_demo(rig)

    tool = pen(rig, "tap", middle(rig, window))

    assert [event for event, _ in tool if event in TIP] == list(TIP)
    assert position(rig, window) == window["position"]


@pytest.mark.config(LEFT_MOVES)
def test_with_a_bare_left_move_binding_a_pen_tip_drag_moves_the_window(rig):
    window = gtk_demo(rig)
    x, y = middle(rig, window)

    pen(rig, "drag", (x, y), (x + DRAG[0], y + DRAG[1]))

    (x0, y0), (x1, y1) = window["position"], position(rig, window)
    assert (x1 - x0, y1 - y0) == pytest.approx((DRAG[0], -DRAG[1]), abs=2)


@pytest.mark.config(TABLET)
def test_without_a_binding_a_pen_tip_drag_reaches_the_app_as_a_stroke_and_moves_nothing(rig):
    window = gtk_demo(rig)
    x, y = middle(rig, window)

    tool = pen(rig, "drag", (x, y), (x + DRAG[0], y + DRAG[1]))

    events = [event for event, _ in tool]
    assert [event for event in events if event in TIP] == list(TIP)
    at_down, at_up = (xy([args for event, args in tool[:events.index(tip)]
                          if event == "motion"][-1]) for tip in ("down", "up"))
    stroke = (at_up[0] - at_down[0], at_up[1] - at_down[1])
    assert stroke == pytest.approx(DRAG, abs=2), "the app missed the stroke between down and up"
    assert position(rig, window) == window["position"]


@pytest.mark.config(TABLET)
def test_without_a_binding_a_pen_drags_an_item_by_drag_and_drop(rig):
    rig.sh(f"WAYLAND_DEBUG=1 setsid -f gtk4-demo --run=dnd > {LOG} 2>&1")
    window = rig.wait_window(app_id="gtk4-demo")
    left, top, _, _ = screen_rect(rig, window)

    # The demo's "Item 2" sits at this point of its window; empty canvas at
    # the other.
    pen(rig, "drag", (left + 228, top + 204), (left + 500, top + 130))

    assert re.search(r"-> wl_data_device#\d+\.start_drag\(", rig.sh(f"cat {LOG}")), \
        "the app started no drag"
    rig.wait_for(lambda: re.search(r"\} wl_data_source#\d+\.dnd_finished\(\)",
                                   rig.sh(f"cat {LOG}")), "the drop finished")
