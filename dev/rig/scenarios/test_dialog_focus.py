"""Which window gets the keyboard when a window opens on its own: another
app's ordinary window takes it, a dialog of the focused app takes it (a GTK 4
About dialog, and an X11 transient through xwayland-satellite), and a dialog
of an app the user is not in leaves the typing where it is."""

import pytest
from test_x11_relative_mouse import x_display

pytestmark = pytest.mark.vm_only("the keys are injected in the guest")

TYPED = "/tmp/rig-dialog-typed"
X_GO = "/tmp/rig-x-dialog-go"
X_SCRIPT = "/tmp/rig-x-dialog.py"
# A main window, and once the go file appears a dialog transient for it.
X_DIALOG = f"""
import os, time
from Xlib import X, Xatom, display
d = display.Display()
s = d.screen()
def window(title, parent=None):
    w = s.root.create_window(0, 0, 400, 300, 0, s.root_depth, X.InputOutput, X.CopyFromParent,
                             background_pixel=s.white_pixel)
    w.set_wm_name(title)
    w.set_wm_class("rig-x", "rig-x")
    if parent is not None:
        w.set_wm_transient_for(parent)
        w.change_property(d.intern_atom("_NET_WM_WINDOW_TYPE"), Xatom.ATOM, 32,
                          [d.intern_atom("_NET_WM_WINDOW_TYPE_DIALOG")])
    w.map()
    d.flush()
    return w
main = window("rig-x-main")
while not os.path.exists("{X_GO}"):
    time.sleep(0.05)
window("rig-x-dialog", main)
while True:
    d.next_event()
"""
X11 = {"xwayland": {"enabled": True}}
# xwayland-satellite asks to activate each window it maps, with a token from
# the serial its last focused window had, and any token with a serial is
# honoured: an X app never focused has none to give, so only the map decides.
X11_MAIN_NEVER_FOCUSED = {**X11,
                          "window_rules": [{"title": "rig-x-main", "focus_on_open": False}]}


def typing_target(rig):
    """A foot window whose shell writes every line typed at it to a log."""
    rig.sh(f"rm -f {TYPED}; setsid -f foot --app-id rig-typing "
           f"sh -c 'stty -echo; exec cat >> {TYPED}' >/dev/null 2>&1")
    return rig.wait_window(app_id="rig-typing")


def type_line(rig, word):
    rig.inp(" , ".join(f"key {c}" for c in word) + " , key enter")


def typed(rig):
    return rig.sh(f"cat {TYPED} 2>/dev/null || true").split()


def focused(rig):
    return [w["id"] for w in rig.windows() if w["is_focused"]]


def titled(rig, title):
    return rig.wait_for(lambda: next((w for w in rig.windows() if w["title"] == title
                                      and w["size"][0] > 20), None), title, timeout=20)


def x_main(rig):
    rig.need("xwayland-satellite")
    rig.sh(f"rm -f {X_GO}")
    rig.put(X_SCRIPT, X_DIALOG)
    rig.spawn(["env", f"DISPLAY={x_display(rig)}", "python3", X_SCRIPT])
    return titled(rig, "rig-x-main")


def test_another_apps_ordinary_window_takes_the_keyboard(rig):
    target = typing_target(rig)
    type_line(rig, "one")
    rig.wait_for(lambda: typed(rig) == ["one"], "typing at foot")

    other = rig.client("rig-other")

    assert rig.wait_for(lambda: focused(rig) == [other["id"]], "the new window focused")
    rig.inp("key t , key w , key o , key enter")
    rig.inp(f"goto-window {target['id']} , click left")
    type_line(rig, "three")
    rig.wait_for(lambda: "three" in typed(rig), "typing back at foot")
    assert typed(rig) == ["one", "three"]


def test_a_gtk_dialog_of_the_focused_window_takes_the_keyboard(rig):
    rig.need("gtk4-widget-factory")
    rig.spawn(["gtk4-widget-factory"])
    factory = rig.wait_window(app_id="org.gtk.WidgetFactory4", timeout=30)
    rig.wait_for(lambda: focused(rig) == [factory["id"]], "the factory focused")

    # F1 is the factory's About.
    rig.inp("key f1")

    about = titled(rig, "About GTK Widget Factory")
    assert rig.wait_for(lambda: focused(rig) == [about["id"]], "the dialog focused")


@pytest.mark.config(X11)
def test_an_x11_dialog_of_the_focused_window_takes_the_keyboard(rig):
    main = x_main(rig)
    rig.inp(f"goto-window {main['id']} , click left")
    rig.wait_for(lambda: focused(rig) == [main["id"]], "the X window focused")

    rig.sh(f"touch {X_GO}")

    dialog = titled(rig, "rig-x-dialog")
    assert rig.wait_for(lambda: focused(rig) == [dialog["id"]], "the dialog focused")


@pytest.mark.config(X11_MAIN_NEVER_FOCUSED)
def test_a_dialog_of_an_unfocused_app_leaves_the_typing_where_it_is(rig):
    target = typing_target(rig)
    main = x_main(rig)
    if focused(rig) != [target["id"]]:
        pytest.fail(f"foot lost the focus to the X main window: {focused(rig)}")
    type_line(rig, "one")
    rig.wait_for(lambda: typed(rig) == ["one"], "typing at foot")

    rig.sh(f"touch {X_GO}")
    dialog = titled(rig, "rig-x-dialog")
    type_line(rig, "two")

    rig.wait_for(lambda: "two" in typed(rig), "the typing after the dialog at foot")
    assert typed(rig) == ["one", "two"]
    assert focused(rig) == [target["id"]]
    # Centred on its parent: placed as a dialog, not as an ordinary window.
    assert dialog["position"] == rig.window(main["id"])["position"]
