"""A background shader that reads `u_canvas_rect` compiles and draws on the
guest's GL driver, on a canvas with a size and on an infinite one, and the
rect it is given is the `[canvas]` one: the shader paints its width and
height as colour."""

import pytest
from conftest import merge
from pixels import error_bar, share

pytestmark = pytest.mark.vm_only("the hw shader suite covers real drivers")

SHADER = "~/rig-canvas-rect.glsl"
# Red and green carry the rect's width and height over 4096 px; blue at full
# marks that the shader drew, which the dot grid it falls back to never is.
SOURCE = """precision mediump float;
varying vec2 v_coords;
uniform vec4 u_canvas_rect;

void main() {
    gl_FragColor = vec4(u_canvas_rect.z / 4096.0, u_canvas_rect.w / 4096.0, 1.0, 1.0);
}
"""


@pytest.mark.parametrize("size", [[2400, 1300], None], ids=["sized", "infinite"])
def test_a_shader_reading_the_canvas_rect_draws_the_rect_it_is_given(rig, size):
    rig.put(SHADER, SOURCE)
    config = merge(rig.config, {"background": {"type": "shader", "path": SHADER}})
    if size:
        config = merge(config, {"canvas": {"size": size}})
    mark = rig.log_mark()
    rig.reload(config)

    image = rig.grab(f"canvas-rect-{'sized' if size else 'infinite'}")

    rig.assert_log_clean(mark)
    # The shot is of the first head, at scale 1.
    found, why = error_bar(image, image.width / rig.state()["outputs"][0]["size"][0])
    assert not found, f"the shader fell back: {why}"
    width, height = size or (0, 0)
    want = (round(width / 4096 * 255), round(height / 4096 * 255), 255)
    painted = share(image, want, tolerance=3, step=64)
    # The pointer covers a few samples.
    assert painted > 0.98, f"{painted:.1%} of the screen is {want}"
