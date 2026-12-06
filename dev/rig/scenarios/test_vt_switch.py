"""A button held across a switch to another VT: the session pauses with the
press still held back by a bare drag binding, and nothing of it may reach
the app."""

import time

import pytest
from apps import paste_once_more, paste_target

pytestmark = pytest.mark.vm_only("holds buttons with injected input and switches the VT as root")


def pans(button):
    return {"mouse": {"anywhere": {button: "pan-viewport"}}}


def session_vt(rig):
    return rig.run("sh", "--root", "fgconsole").stdout.strip()


def chvt(rig, vt):
    rig.run("sh", "--root", f"chvt {vt}")
    time.sleep(1.5)


def chord(rig, vt):
    """Ctrl+Alt+F<vt> on the rig's keyboard: the compositor makes this switch."""
    rig.inp(f"key-down leftctrl , key-down leftalt , key f{vt} , key-up leftalt , "
            "key-up leftctrl")
    rig.wait_for(lambda: session_vt(rig) == vt, f"VT {vt} in front", timeout=10, interval=0.3)
    time.sleep(1.5)


def hold_across_a_switch(rig, button, switch_away):
    vt = session_vt(rig)
    away = "2" if vt != "2" else "3"
    rig.inp(f"down {button} , sleep 0.3")
    switch_away(rig, away)
    rig.inp(f"up {button}")
    chvt(rig, vt)
    rig.inp("move 5 0 , sleep 0.3")


@pytest.mark.parametrize("button", [
    pytest.param(b, marks=pytest.mark.config(pans(b)), id=b) for b in ("middle", "back")
])
@pytest.mark.parametrize("switch_away", [
    pytest.param(chvt, id="chvt"),
    pytest.param(chord, id="ctrl-alt-fn"),
])
def test_a_held_press_does_not_reach_the_app_when_the_vt_switches_away(rig, switch_away,
                                                                       button):
    wev = rig.wev()
    rig.inp(f"goto-window {wev.id}")
    mark = wev.mark()

    hold_across_a_switch(rig, button, switch_away)

    wev.click()
    assert wev.buttons(since=mark) == [("left", True), ("left", False)]


@pytest.mark.parametrize("switch_away", [
    pytest.param(chvt, id="chvt"),
    pytest.param(chord, id="ctrl-alt-fn"),
])
@pytest.mark.config(pans("middle"))
def test_a_held_middle_press_does_not_paste_when_the_vt_switches_away(rig, switch_away):
    window = paste_target(rig)
    rig.inp(f"goto-window {window['id']}")

    hold_across_a_switch(rig, "middle", switch_away)

    assert paste_once_more(rig, window) == 1
