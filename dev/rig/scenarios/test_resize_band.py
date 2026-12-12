"""The resize band with a real mouse: 8 screen px outside a window's frame
at a zoom where windows take input, split across the gap between two
snapped windows, and inside the frame in pick mode, where a click on it
picks the window and only a drag resizes. wev, not foot: foot rounds an
interactive resize to whole cells."""

import pytest

pytestmark = pytest.mark.vm_only("every case injects input in the guest")

GAP = 12
PICK_ZOOM = 0.3
PICK = {"zoom": {"min": 0.1, "interact_min": 0.5}}


def edges_on_screen(rig, wid):
    """left and right x of a window's frame, and its middle y, in screen px
    of the first display: the camera is the canvas point at its centre, and
    canvas Y points up."""
    state = rig.state()
    output = state["outputs"][0]
    (cx, cy), zoom, (w, h) = output["camera"], output["zoom"], output["size"]
    window = next(win for win in state["windows"] if win["id"] == wid)
    (x, y), (fw, _) = window["position"], window["size"]
    return (w / 2 + (x - fw / 2 - cx) * zoom, w / 2 + (x + fw / 2 - cx) * zoom,
            h / 2 - (y - cy) * zoom)


def drag(rig, x, y, dx):
    rig.inp(f"goto {round(x)} {round(y)} , down left , move {dx} 0 --steps 20 --ms 250 , "
            "up left")


def width(rig, wid):
    return rig.settle(lambda: rig.window(wid))["size"][0]


def test_a_drag_from_six_px_outside_the_edge_resizes_the_window(rig):
    wev = rig.wev()
    rig.msg("camera", "--", *rig.window(wev.id)["position"])
    rig.settle(rig.camera)
    width0 = width(rig, wev.id)
    left0, right, y = edges_on_screen(rig, wev.id)

    drag(rig, right + 6, y, 80)

    assert width(rig, wev.id) - width0 == pytest.approx(80, abs=2)
    assert edges_on_screen(rig, wev.id)[0] == pytest.approx(left0, abs=1)


def test_in_the_gap_between_snapped_windows_each_half_resizes_the_nearer_window(rig):
    first, second = rig.wev(), rig.wev()
    rig.msg("move", "--id", first.id, "--", -400, 0)
    first_w = rig.settle(lambda: rig.window(first.id))
    second_x = first_w["position"][0] + first_w["size"][0] / 2 + GAP + \
        rig.window(second.id)["size"][0] / 2
    rig.msg("move", "--id", second.id, "--", round(second_x), 0)
    rig.settle(lambda: rig.window(second.id))
    rig.msg("camera", "--", round(first_w["position"][0] + first_w["size"][0] / 2 + GAP / 2), 0)
    rig.settle(rig.camera)
    widths = (width(rig, first.id), width(rig, second.id))

    # Shrinking, so neither drag pushes the neighbour.
    _, first_right, y = edges_on_screen(rig, first.id)
    drag(rig, first_right + 3, y, -40)
    after_first = (width(rig, first.id), width(rig, second.id))
    second_left, _, y = edges_on_screen(rig, second.id)
    drag(rig, second_left - 3, y, 40)
    after_second = (width(rig, first.id), width(rig, second.id))

    assert after_first[0] - widths[0] == pytest.approx(-40, abs=2)
    assert after_first[1] == widths[1]
    assert after_second[0] == after_first[0]
    assert after_second[1] - after_first[1] == pytest.approx(-40, abs=2)


@pytest.mark.config(PICK)
def test_in_pick_mode_a_click_on_the_band_picks_and_a_drag_from_it_resizes(rig):
    wev = rig.wev()
    wid = wev.id

    def zoom_out():
        rig.msg("camera", "--", *rig.window(wid)["position"])
        rig.msg("zoom", PICK_ZOOM)
        rig.settle(rig.state)

    zoom_out()
    width0 = width(rig, wid)
    _, right, y = edges_on_screen(rig, wid)
    # Below interact_min the band lies inside the frame.
    rig.inp(f"goto {round(right - 4)} {round(y)} , click left")
    picked = rig.settle(rig.zoom)
    clicked = width(rig, wid)

    zoom_out()
    _, right, y = edges_on_screen(rig, wid)
    drag(rig, right - 4, y, 30)

    assert picked == pytest.approx(1.0), "the click did not pick"
    assert clicked == width0, "the click resized"
    assert width(rig, wid) - width0 == pytest.approx(30 / PICK_ZOOM, abs=4)
