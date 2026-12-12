"""The default keys on a real keyboard, with no binding in the config:
mod+ctrl+arrow resizes the focused window to the next snap stop, and
mod+ctrl+shift+arrow pans the view."""

import pytest

pytestmark = pytest.mark.vm_only("the keys are injected in the guest")


def chord(*keys):
    *mods, key = keys
    return " , ".join([*(f"key-down {m}" for m in mods), f"key {key}",
                       *(f"key-up {m}" for m in reversed(mods))])


def left_edge(window):
    return window["position"][0] - window["size"][0] / 2


def test_mod_ctrl_right_resizes_the_focused_window_to_the_next_snap_stop(rig):
    # wev, not foot: foot rounds a resize to whole cells.
    wev = rig.wev()
    rig.msg("camera", "--", *rig.window(wev.id)["position"])
    rig.settle(rig.camera)
    before = rig.settle(lambda: rig.window(wev.id))

    rig.inp(chord("leftmeta", "leftctrl", "right"))

    after = rig.settle(lambda: rig.window(wev.id))
    assert after["size"][0] > before["size"][0] + 50, (before, after)
    assert after["size"][1] == before["size"][1]
    assert left_edge(after) == pytest.approx(left_edge(before), abs=1)


def test_mod_ctrl_shift_arrows_pan_the_view(rig):
    window = rig.client("rig-a")
    camera0 = rig.settle(rig.camera)

    rig.inp(chord("leftmeta", "leftctrl", "leftshift", "right"))
    camera1 = rig.settle(rig.camera)
    rig.inp(chord("leftmeta", "leftctrl", "leftshift", "up"))
    camera2 = rig.settle(rig.camera)

    assert camera1[0] > camera0[0] + 50 and camera1[1] == pytest.approx(camera0[1], abs=0.5)
    assert camera2[1] > camera1[1] + 50 and camera2[0] == pytest.approx(camera1[0], abs=0.5)
    after = rig.window(window["id"])
    assert (after["position"], after["size"]) == (window["position"], window["size"])
