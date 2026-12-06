"""toggle-decoration on a server-decorated foot: the bar goes and comes back
without the content moving, docked neighbours follow, a stand-in undoes the
toggle, and the windows it must leave alone are left alone."""

import time

import pytest
from apps import crop, ppm, screen_rect

BAR = 25
GAP = 12
DECORATION = {
    "keybindings": {"mod+shift+t": "toggle-decoration minimal",
                    "mod+shift+b": "toggle-decoration none"},
    "window_rules": [{"app_id": "foot", "decoration": "server"}],
    "touch": {"on-window": {"3-finger-tap": "toggle-decoration none"}},
}
TOGGLE_MINIMAL = "key-down leftmeta , key-down leftshift , key t , key-up leftshift , key-up leftmeta"


def foot(rig):
    rig.sh("setsid -f foot >/dev/null 2>&1")
    return rig.wait_window(app_id="foot")


def toggled(rig, window, ops=TOGGLE_MINIMAL):
    rig.inp(ops)
    return rig.settle(lambda: rig.window(window["id"]))


def top(window):
    return window["position"][1] + window["size"][1] / 2


def bottom(window):
    return window["position"][1] - window["size"][1] / 2


def dock_above(rig, window, below):
    """Move `window` to sit `GAP` above `below`, centred on it."""
    y = top(below) + GAP + window["size"][1] / 2
    rig.msg("move", "--id", window["id"], "--", below["position"][0], round(y))
    return rig.settle(lambda: rig.window(window["id"]))


@pytest.mark.config(DECORATION)
def test_the_minimal_toggle_drops_the_bar_without_moving_the_content_and_brings_it_back(rig):
    window = foot(rig)
    # The content area below the bar, clear of the rounded corners, which
    # clip the content's top corners once the bar is gone.
    left, top_px, right, bottom_px = screen_rect(rig, window, inset=10)
    content = (left, top_px + BAR, right, bottom_px)
    time.sleep(0.3)
    before = crop(ppm(rig.shot("dec-before.ppm")), *content)

    bare = toggled(rig, window)
    time.sleep(0.3)
    during = crop(ppm(rig.shot("dec-bare.ppm")), *content)
    back = toggled(rig, window)
    time.sleep(0.3)
    after = crop(ppm(rig.shot("dec-back.ppm")), *content)

    assert bare["size"] == [window["size"][0], window["size"][1] - BAR]
    assert top(bare) == pytest.approx(top(window) - BAR, abs=1)
    assert bottom(bare) == pytest.approx(bottom(window), abs=1)
    assert during == before, "the content moved when the bar went"
    assert (back["position"], back["size"]) == (window["position"], window["size"])
    assert after == before


@pytest.mark.config(DECORATION)
def test_a_window_docked_above_follows_the_toggle_and_the_stand_in_undoes_it(rig):
    window = foot(rig)
    wev = rig.wev()
    above = dock_above(rig, rig.window(wev.id), window)
    rig.msg("focus", "--id", window["id"])

    bare = toggled(rig, window)
    above_bare = rig.settle(lambda: rig.window(wev.id))
    assert bare["size"][1] == window["size"][1] - BAR
    assert bottom(above_bare) - top(bare) == pytest.approx(GAP, abs=1)

    rig.msg("suspend", "--id", window["id"])
    stand_in = rig.wait_for(lambda: (w := rig.window(window["id"])) and w["suspended"] and w,
                            "the stand-in")
    stand_in = rig.settle(lambda: rig.window(window["id"]))
    above_back = rig.settle(lambda: rig.window(wev.id))
    assert stand_in["size"] == window["size"], "the stand-in did not get its bar back"
    assert above_back["position"] == above["position"]

    rig.msg("relaunch", "--id", window["id"])
    rig.wait_for(lambda: (w := rig.window(window["id"])) and not w["suspended"] and "pid" in w,
                 "the relaunched foot")
    relaunched = rig.settle(lambda: rig.window(window["id"]))
    above_after = rig.settle(lambda: rig.window(wev.id))
    assert (relaunched["position"], relaunched["size"]) == (window["position"], window["size"])
    assert above_after["position"] == above["position"]
    assert bottom(above_after) - top(relaunched) == pytest.approx(GAP, abs=1)


@pytest.mark.config(DECORATION)
def test_a_three_finger_tap_toggles_and_the_compositor_keeps_answering(rig):
    window = foot(rig)
    rig.inp(f"goto-window {window['id']}")
    x, y = rig.cursor()["x"], rig.cursor()["y"]
    tap = f"touch-tap 3 {x:.0f} {y:.0f}"

    bare = toggled(rig, window, tap)
    started = time.monotonic()
    rig.msg("state")
    answered = time.monotonic() - started
    back = toggled(rig, window, tap)

    assert bare["size"] == [window["size"][0], window["size"][1] - BAR]
    assert (back["position"], back["size"]) == (window["position"], window["size"])
    assert answered < 2, f"msg took {answered:.1f} s after the toggle"


@pytest.mark.config(DECORATION)
def test_a_fullscreen_window_stays_fullscreen_and_keeps_its_bar(rig):
    window = foot(rig)
    rig.msg("action", "toggle-fullscreen")
    rig.wait_for(lambda: rig.state()["fullscreen"], "fullscreen")

    rig.inp(TOGGLE_MINIMAL)
    time.sleep(0.5)
    assert [f["id"] for f in rig.state()["fullscreen"]] == [window["id"]]
    rig.msg("action", "toggle-fullscreen")
    rig.wait_for(lambda: rig.window(window["id"]), "fullscreen left")
    after = rig.settle(lambda: rig.window(window["id"]))

    assert after["size"] == window["size"]


@pytest.mark.config(DECORATION)
def test_through_msg_none_toggles_the_focused_window_and_client_is_refused(rig):
    window = foot(rig)

    rig.msg("action", "toggle-decoration none")
    bare = rig.settle(lambda: rig.window(window["id"]))
    refused = rig.run("msg", "action", "toggle-decoration client", check=False)

    assert bare["size"] == [window["size"][0], window["size"][1] - BAR]
    assert refused.returncode != 0


@pytest.mark.config(DECORATION)
def test_a_pinned_window_and_a_client_decorated_one_are_left_alone(rig):
    rig.need("gtk4-demo")
    window = foot(rig)
    rig.msg("pin", "--id", window["id"], "on")
    pinned = rig.settle(lambda: rig.state()["pinned"])
    rig.inp(TOGGLE_MINIMAL)
    time.sleep(0.5)
    assert rig.state()["pinned"] == pinned

    rig.sh("setsid -f gtk4-demo >/dev/null 2>&1")
    gtk = rig.wait_window(app_id="org.gtk.Demo4")
    rig.msg("focus", "--id", gtk["id"])
    rig.inp(TOGGLE_MINIMAL)
    time.sleep(0.5)
    assert rig.window(gtk["id"])["size"] == gtk["size"]
