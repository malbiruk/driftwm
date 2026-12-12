"""A GTK 4 menu is told the scale its window is told: at a sharp zoom on one
display, and on the display that shows it when two displays have different
scales. The scales come from the client's own protocol log."""

import re
import time

import pytest

pytestmark = pytest.mark.vm_only("the menu is opened by a click injected in the guest")

FACTORY = "org.gtk.WidgetFactory4"
# The menu button at the right end of the factory's header bar, as fractions
# of its frame from the top-left.
MENU_BUTTON = (0.957, 0.025)
XDG_SURFACE = re.compile(r"-> xdg_wm_base#\d+\.get_xdg_surface\(new id xdg_surface#(\d+), "
                         r"wl_surface#(\d+)\)")
ROLE = re.compile(r"-> xdg_surface#(\d+)\.get_(toplevel|popup)\(")
FRACTIONAL = re.compile(r"-> wp_fractional_scale_manager_v1#\d+\.get_fractional_scale\("
                        r"new id wp_fractional_scale_v1#(\d+), wl_surface#(\d+)\)")
PREFERRED = re.compile(r"\bwp_fractional_scale_v1#(\d+)\.preferred_scale\((\d+)\)")


class Factory:
    """gtk4-widget-factory writing its Wayland protocol log in the guest."""

    def __init__(self, rig):
        rig.need("gtk4-widget-factory")
        self.rig = rig
        self.log = f"/tmp/rig-factory-{time.monotonic_ns()}.log"
        rig.spawn(["sh", "-c", f"WAYLAND_DEBUG=1 exec gtk4-widget-factory 2>{self.log}"])
        self.window = rig.wait_window(app_id=FACTORY, timeout=30)

    def told(self):
        """(role, scales told in 120ths) per surface with a role, in the
        order the client gave the roles. Object ids are reused, so the log is
        read in order, each id meaning what it last named."""
        xdg_surface, fractional, surfaces, by_surface = {}, {}, [], {}
        for line in self.rig.sh(f"cat {self.log}").splitlines():
            if m := XDG_SURFACE.search(line):
                xdg_surface[m[1]] = m[2]
            elif m := ROLE.search(line):
                entry = (m[2], [])
                surfaces.append(entry)
                by_surface[xdg_surface[m[1]]] = entry
            elif m := FRACTIONAL.search(line):
                fractional[m[1]] = m[2]
            elif (m := PREFERRED.search(line)) and fractional.get(m[1]) in by_surface:
                by_surface[fractional[m[1]]][1].append(int(m[2]))
        return surfaces

    def last_told(self, role):
        told = [scales for r, scales in self.told() if r == role and scales]
        return told[-1][-1] if told else None

    def open_menu(self):
        """Centre the view on the menu button and click it."""
        (x, y), (w, h) = self.window["position"], self.window["size"]
        self.rig.msg("camera", "--", x - w / 2 + MENU_BUTTON[0] * w, y + h / 2 - MENU_BUTTON[1] * h)
        self.rig.settle(self.rig.camera)
        self.rig.inp(f"goto-window {self.window['id']} {MENU_BUTTON[0]} {MENU_BUTTON[1]} , "
                     "click left")
        return self.rig.wait_for(lambda: self.last_told("popup"), "a scale told to the menu",
                                 timeout=10)


@pytest.mark.config({"zoom": {"max": 4}})
def test_a_menu_at_a_sharp_zoom_is_told_its_windows_scale(rig):
    factory = Factory(rig)
    rig.msg("zoom", 1.5)
    rig.settle(rig.zoom)
    sharp = rig.wait_for(lambda: (s := factory.last_told("toplevel")) and s > 120 and s,
                         "the window's sharp scale", timeout=5)

    menu = factory.open_menu()

    assert menu == sharp == factory.last_told("toplevel")


@pytest.mark.heads(2)
@pytest.mark.config({"outputs": [{"name": "Virtual-1", "scale": 1.5}]})
def test_a_menu_on_the_display_of_one_scale_is_told_that_scale_beside_one_of_another(rig):
    # Virtual-1 is 1280 logical px wide at 1.5, and Virtual-2 sits right of
    # it: give Virtual-2 a view of its own, away from the window.
    rig.inp("goto 2240 540")
    if rig.cursor()["output"] != "Virtual-2":
        pytest.fail(f"the pointer is not on Virtual-2: {rig.cursor()}")
    rig.msg("camera", "--", 8000, 0)
    rig.inp("goto 640 360")
    factory = Factory(rig)
    window_scale = rig.wait_for(lambda: factory.last_told("toplevel"), "the window's scale")

    menu = factory.open_menu()

    assert rig.cursor()["output"] == "Virtual-1"
    assert window_scale == 180
    assert menu == 180
