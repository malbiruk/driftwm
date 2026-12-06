"""Touch drag-and-drop with a real toolkit app: gtk4-demo's drag-and-drop
demo under WAYLAND_DEBUG, one finger on the emulated touchscreen, on the
default bindings, whose three- to five-finger touch gestures make driftwm
hold a lone finger's down back for a moment before the app gets it."""

import re

import pytest
from apps import crop, ppm, screen_rect
from conftest import WaitTimeout
from pixels import Image, changed

pytestmark = pytest.mark.vm_only("the finger is the rig's emulated touchscreen, and no injected "
                                 "input reaches real hardware")

LOG = "/tmp/rig-gtk-touch-dnd.log"
# A message in the client's WAYLAND_DEBUG log: an event it received, or a
# request it sent ("->"). Mesa's own queues only read the registry.
LINE = re.compile(r"^\[[\d:.]+\](?: \{([^}]*)\})? +(-> )?(\w+)#\d+\.(\w+)\((.*)\)$")
# Points of the demo's window from its frame's top-left: three of its items,
# and empty canvas to drop on.
ITEM_2, ITEM_3, ITEM_4 = (228, 204), (378, 304), (528, 404)
EMPTY_1, EMPTY_2 = (500, 130), (500, 380)
# GTK arms a touch drag at the first motion past its 8 px threshold, but no
# sooner than about 0.1 s after the down.
REST, SLIDE_MS = 0.2, 400
ENDS = ("dnd_drop_performed", "dnd_finished", "cancelled")
# GTK's drag icon is a copy of the item, about 66 x 40 px, held where the
# finger pressed it; pressed at its middle, it covers this box around the
# finger whole.
ICON_BOX = (32, 20)


def messages(rig, since=0):
    """(sent, interface, message, args) per message in the client's log
    after line `since`."""
    out = []
    for line in rig.sh(f"tail -n +{since + 1} {LOG}").splitlines():
        m = LINE.match(line)
        if m and not (m[1] or "").startswith("mesa"):
            out.append((bool(m[2]), m[3], m[4], m[5]))
    return out


def summary(log):
    """The touch, data device and data source messages, a run of motions as
    one entry."""
    out = []
    for sent, iface, name, args in log:
        if iface not in ("wl_touch", "wl_data_device", "wl_data_source") or name == "frame":
            continue
        entry = f"{'-> ' if sent else ''}{iface}.{name}"
        if name == "motion":
            if out and out[-1][0] == entry:
                out[-1][1] += 1
                continue
            out.append([entry, 1])
        else:
            out.append([f"{entry}({args})", 0])
    return " | ".join(f"{n} x {e}" if n else e for e, n in out)


def gtk_dnd(rig):
    """The demo's window, and a function from a point of it to the screen."""
    rig.sh(f"WAYLAND_DEBUG=1 setsid -f gtk4-demo --run=dnd > {LOG} 2>&1")
    window = rig.wait_window(app_id="gtk4-demo")
    left, top, _, _ = screen_rect(rig, window)
    return window, lambda p: (left + p[0], top + p[1])


def log_length(rig):
    return int(rig.sh(f"wc -l < {LOG}"))


def press_and_slide(rig, start, end):
    """One finger presses `start`, rests and slides to `end`, where it stays
    down; returns the client's log length before the press."""
    since = log_length(rig)
    rig.inp(f"touch-down a {start[0]} {start[1]} , sleep {REST} , "
            f"touch-move a {end[0]} {end[1]} --ms {SLIDE_MS} , sleep 0.3")
    return since


def lift(rig, since):
    """The finger lifts; returns the client's messages after line `since`,
    once its drag source heard how the drag ended, or 5 s after the lift."""
    rig.inp("touch-up a")
    try:
        rig.wait_for(lambda: any(not sent and iface == "wl_data_source" and name in ENDS
                                 for sent, iface, name, _ in messages(rig, since)),
                     "the drag's end at its source", timeout=5, error=WaitTimeout)
    except WaitTimeout:
        pass
    return messages(rig, since)


def touch_drag(rig, start, end):
    return lift(rig, press_and_slide(rig, start, end))


def around(rig, point, name):
    """The box of a screenshot around `point`."""
    x, y = point
    width, height = ICON_BOX
    rows = crop(ppm(rig.shot(name)), x - width // 2, y - height // 2,
                x + width // 2, y + height // 2)
    return Image(width, height, b"".join(rows))


def assert_dropped(log):
    """The client cited its own touch down to start the drag, the drag
    entered a surface, and it ended in a drop."""
    got = summary(log)
    downs = [args for sent, iface, name, args in log
             if not sent and iface == "wl_touch" and name == "down"]
    starts = [i for i, (sent, iface, name, _) in enumerate(log)
              if sent and iface == "wl_data_device" and name == "start_drag"]
    assert len(downs) == 1 and len(starts) == 1, f"one down and one start_drag: {got}"
    assert log[starts[0]][3].split(", ")[-1] == downs[0].split(", ")[0], \
        f"start_drag cites another serial than the down's: {got}"
    after = [(iface, name) for sent, iface, name, _ in log[starts[0]:]
             if not sent and iface.startswith("wl_data_")]
    assert ("wl_data_device", "enter") in after, f"the drag entered no surface: {got}"
    ends = [name for iface, name in after if iface == "wl_data_source" and name in ENDS]
    assert ends and ends[0] != "cancelled", f"the drag ended in no drop: {got}"


def test_a_finger_drags_an_item_by_drag_and_drop(rig):
    _, at = gtk_dnd(rig)
    finger = at(EMPTY_1)
    bare = around(rig, finger, "touch-dnd-before.ppm")
    mark = rig.log_mark()

    since = press_and_slide(rig, at(ITEM_2), finger)
    held = around(rig, finger, "touch-dnd-mid-drag.ppm")
    log = lift(rig, since)

    assert_dropped(log)
    assert changed(bare, held, tolerance=8) > 0.5, "no drag icon under the finger"
    rig.assert_log_clean(mark)


def test_after_a_touch_drag_a_second_one_and_a_tap_still_reach_the_app(rig):
    window, at = gtk_dnd(rig)
    touch_drag(rig, at(ITEM_2), at(EMPTY_1))
    mark = rig.log_mark()

    assert_dropped(touch_drag(rig, at(ITEM_3), at(EMPTY_2)))

    height = rig.settle(lambda: rig.window(window["id"])["size"][1], error=WaitTimeout)
    since = log_length(rig)
    x, y = at(ITEM_4)
    rig.inp(f"touch-tap 1 {x} {y}")
    touch = rig.wait_for(lambda: (t := [name for sent, iface, name, _ in messages(rig, since)
                                        if iface == "wl_touch" and name in ("down", "up")])
                         and "up" in t and t, "the tap at the app", error=WaitTimeout)
    assert touch == ["down", "up"]
    # A tap on an item opens its editor, which makes the window taller.
    rig.wait_for(lambda: rig.window(window["id"])["size"][1] > height,
                 "the item's editor", error=WaitTimeout)
    rig.assert_log_clean(mark)
