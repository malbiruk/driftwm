import pytest
from conftest import alacritty, foot, merge
from pixels import near, rgb, to_screen

pytestmark = pytest.mark.hw

# app_id and background of a client that draws with GL, and of one that
# draws into shared memory: two paths to the GPU's composite.
GL = ("rig-gl", "c02060")
SHM = ("rig-shm", "20a040")
FRACTIONAL = 1.5


def place_side_by_side(rig, windows):
    """Each window a quarter of the view wide, one left and one right of
    the view's centre, the camera on the origin; the settled state."""
    width, height = rig.output_info()["size"]
    for window, x in zip(windows, (-width / 4, width / 4)):
        rig.msg("resize", "--id", window["id"], round(width / 4), round(height / 3))
        rig.msg("move", "--id", window["id"], "--", round(x), 0)
    rig.msg("camera", "--", 0, 0)
    rig.msg("zoom", 1)
    return rig.settle(rig.state)


def read_composite(rig, windows, label):
    """(scale, [(app_id, background, pixel at its centre)], pixel on the
    canvas between the two) from one grim shot."""
    state = place_side_by_side(rig, windows)
    image = rig.grab(label)
    output = rig.output_info(state)
    scale = image.width / output["size"][0]
    placed = [next(w for w in state["windows"] if w["id"] == window["id"]) for window in windows]
    centres = [(w["app_id"], background, image.pixel(*to_screen(output, w["position"], scale)))
               for w, (_, background) in zip(placed, (GL, SHM))]
    left, right = placed
    left_edge = right["position"][0] - right["size"][0] / 2
    right_edge = left["position"][0] + left["size"][0] / 2
    assert right_edge < left_edge, f"the windows overlap: {placed}"
    between = image.pixel(*to_screen(output, ((left_edge + right_edge) / 2, 0), scale))
    return scale, centres, between


def test_a_gl_and_a_shm_client_composite_in_their_colours_at_scale_1_and_fractional(rig):
    rig.spawn(alacritty(*GL))
    rig.spawn(foot(*SHM))
    windows = [rig.wait_window(app_id=GL[0]), rig.wait_window(app_id=SHM[0])]

    whole = read_composite(rig, windows, "composite-scale-1")
    rig.reload(merge(rig.config, {"outputs": [{"name": rig.output, "scale": FRACTIONAL}]}))
    fractional = read_composite(rig, windows, "composite-fractional")

    rig.assert_log_clean(rig.log_start)
    assert whole[0] == pytest.approx(1, abs=0.01)
    assert fractional[0] == pytest.approx(FRACTIONAL, abs=0.01), "the scale did not apply"
    for scale, centres, between in (whole, fractional):
        for app_id, background, seen in centres:
            assert near(seen, rgb(background)), (
                f"at scale {scale:.2f} the centre of {app_id} is {seen}, not #{background}")
        assert not any(near(between, rgb(background)) for _, background, _ in centres), (
            f"at scale {scale:.2f} the canvas between the windows is {between}")
