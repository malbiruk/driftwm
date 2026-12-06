"""A wallpaper shader that reads the camera's velocity (the glow example in
docs/shaders.md): it glows while the view moves, is back to its rest colour
soon after the view stops, and then the compositor idles."""

import time

import pytest
from apps import ppm

SHADER = "/tmp/rig-glow.glsl"
GLOW = """precision mediump float;

varying vec2 v_coords;
uniform vec2 u_camera_velocity;
uniform float u_zoom_velocity;

const vec3 BG = vec3(0.07, 0.07, 0.09);
const vec3 GLOW = vec3(0.25, 0.35, 0.6);

void main() {
    float motion = length(u_camera_velocity / 3000.0) + abs(u_zoom_velocity) / 2.0;
    float edge = smoothstep(0.35, 0.75, length(v_coords - 0.5));
    gl_FragColor = vec4(mix(BG, GLOW, clamp(motion, 0.0, 1.0) * edge), 1.0);
}
"""
GLOW_CONFIG = {
    "background": {"type": "shader", "path": SHADER},
    "navigation": {"edge_pan": {"cursor_pan": True}},
}
# Deep in the vignette, where the glow is near full strength.
CORNER = (40, 40)


@pytest.fixture
def glow(rig_vm):
    rig_vm.sh(f"cat > {SHADER}", stdin=GLOW)


def corner(rig, name):
    _, _, rows = ppm(rig.shot(name))
    x, y = CORNER
    return tuple(rows[y][x * 3:x * 3 + 3])


def cpu_seconds(rig, pid):
    fields = rig.sh(f"cat /proc/{pid}/stat").rsplit(")", 1)[1].split()
    ticks = int(rig.sh("getconf CLK_TCK"))
    return (int(fields[11]) + int(fields[12])) / ticks


def busy_share(rig, pid, seconds=3.0):
    before = cpu_seconds(rig, pid)
    started = time.monotonic()
    time.sleep(seconds)
    return (cpu_seconds(rig, pid) - before) / (time.monotonic() - started)


@pytest.mark.config(GLOW_CONFIG)
def test_the_wallpaper_glows_while_the_view_pans_and_is_back_to_rest_soon_after(glow, rig):
    rig.inp("goto 960 540")
    time.sleep(0.5)
    rest = corner(rig, "glow-rest.ppm")

    # A cursor resting on the right edge pans at a steady 1800 px/s.
    rig.inp("goto 1919 540 , sleep 0.5")
    moving = corner(rig, "glow-moving.ppm")
    rig.inp("goto 960 540 , sleep 0.3")
    after = corner(rig, "glow-after.ppm")

    assert rest == pytest.approx((18, 18, 23), abs=2)
    assert moving[2] > rest[2] + 10, f"no glow while panning: {rest} -> {moving}"
    assert after == rest


@pytest.mark.config(GLOW_CONFIG)
def test_with_a_motion_shader_the_compositor_idles_once_the_view_stops(glow, rig):
    # `driftwm msg` clients are named driftwm too: the compositor is the oldest.
    pid = int(rig.sh("pgrep -xo driftwm"))
    rig.inp("goto 1919 540")
    panning = busy_share(rig, pid, 2.0)
    rig.inp("goto 960 540 , sleep 0.5")

    resting = busy_share(rig, pid)

    assert panning > 0.05, f"the pan cost only {panning:.0%} of a CPU: is it measured?"
    assert resting < 0.02, f"{resting:.1%} of a CPU at rest"
