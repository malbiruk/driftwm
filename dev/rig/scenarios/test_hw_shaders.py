"""Every shipped shader on the real driver. They are read from a checkout:
the one these scenarios are in, or RIG_SOURCES where they run from a copy
without extras/ and docs/ (the VM guest's share)."""

import os
import re
import time
from pathlib import Path

import pytest
from conftest import REPO, merge
from pixels import changed, error_bar, mismatch, png

pytestmark = pytest.mark.hw

SOURCES = Path(os.environ.get("RIG_SOURCES") or REPO)
WALLPAPERS = SOURCES / "extras" / "wallpapers"
DOCS = SOURCES / "docs" / "shaders.md"
HOME_DIR = "~/rig-shaders"
TEXTURE = png(64, 64, lambda x, y: (x * 4, y * 4, 200 if (x // 8 + y // 8) % 2 else 40))
BROKEN = "precision mediump float;\n\nvoid main() {\n    gl_FragColor = vec4(no_such_value, 1.0);\n}\n"
# How much of a drawing a second shot of it may fail to repeat
# (pixels.mismatch, 8 levels a channel) and still be the same picture. A bake
# is the live shader drawn 1:1 into textures and read back through a bilinear
# filter, so it rounds a few levels apart in places, which the 8 levels
# absorb; 5% leaves room for a driver that filters at a fractional scale. At
# the origin a 1080p view shows four 1024 px chunks, so one missing chunk
# misses about a quarter, and a blank bake all of it.
SAME = 0.05
# The least of the screen a static shader must repaint away from the dot grid
# (pixels.changed, 8 levels a channel). Every shipped one repaints nearly all
# of it; a shader that drew nothing leaves the grid, which changes none.
DRAWN = 0.5


def declares(source, kind, name):
    """`uniform [precision] KIND NAME`, as the compositor itself decides
    what a shader reads (`references_uniform` in src/render/background.rs)."""
    return re.search(rf"uniform (?:(?:lowp|mediump|highp) )?{kind} {name}(?![A-Za-z0-9_])",
                     source) is not None


def bakes(source):
    """Whether cache_shader bakes it: camera-only, no texture, no time, zoom
    or velocity."""
    return (declares(source, "vec2", "u_camera") and not declares(source, "sampler2D", "tex")
            and not any(declares(source, kind, name) for kind, name in (
                ("float", "u_time"), ("float", "u_zoom"), ("vec2", "u_camera_velocity"),
                ("float", "u_zoom_velocity"))))


def doc_shaders():
    """(id, source) for each complete shader in docs/shaders.md: a glsl
    block with a main, named after the heading above it."""
    found, heading, fence, block = [], "top", None, []
    for line in DOCS.read_text().splitlines():
        # A TOML block's comments start with "#" too: only lines outside a
        # fence are headings.
        if fence is None and line.strip().startswith("```"):
            fence, block = line.strip()[3:], []
        elif fence is None and line.startswith("#"):
            heading = re.sub(r"[^a-z0-9]+", "-", line.lstrip("#").strip().lower()).strip("-")
        elif fence is not None and line.strip() == "```":
            if fence == "glsl" and any("void main" in b for b in block):
                found.append((f"shaders.md#{heading}", "\n".join(block) + "\n"))
            fence = None
        elif fence is not None:
            block.append(line)
    return found


def shipped():
    shaders = [(str(p.relative_to(WALLPAPERS)), p.read_text())
               for p in sorted(WALLPAPERS.rglob("*.glsl"))] if WALLPAPERS.is_dir() else []
    return shaders + (doc_shaders() if DOCS.is_file() else [])


def cases():
    params = []
    for name, source in shipped():
        params.append(pytest.param(name, source, False, id=f"{name}-live"))
        if bakes(source):
            params.append(pytest.param(name, source, True, id=f"{name}-cached"))
    return params or [pytest.param(None, None, False, id="no-shader-sources")]


def load(rig, name, source, cached=False):
    """Copy the shader into the test user's home and reload onto it."""
    path = f"{HOME_DIR}/{re.sub(r'[^A-Za-z0-9._-]+', '-', name)}"
    rig.put(path, source)
    background = {"type": "shader", "path": path, "cache_shader": cached}
    if declares(source, "sampler2D", "tex"):
        rig.put(f"{HOME_DIR}/texture.png", TEXTURE)
        background["texture"] = f"{HOME_DIR}/texture.png"
    rig.reload(merge(rig.config, {"background": background}))


def test_the_error_bar_check_sees_a_broken_shader_and_not_the_dot_grid(rig):
    """The black dot grid has the black rows of the bar, but not its text."""
    black_grid = WALLPAPERS / "dot_grid.glsl"
    assert black_grid.is_file(), (
        f"no {black_grid}: run from a checkout, or set RIG_SOURCES to one")
    grid = rig.grab("bar-proof-grid")
    load(rig, "dot_grid.glsl", black_grid.read_text())
    black = rig.grab("bar-proof-black-grid")
    found, why = error_bar(black, rig.scale(black))
    assert not found, f"error bar seen on the black dot grid: {why}"
    load(rig, "broken.glsl", BROKEN)
    # The shot draws the frame that compiles the shader: its error is logged
    # only then.
    broken = rig.grab("bar-proof-broken")
    logged = rig.deny_lines(rig.log_start)
    rig.accept_log()
    rig.reload(rig.config)
    cleared = rig.grab("bar-proof-cleared")

    assert [line for line in logged if "Failed to compile shader" in line], (
        "no 'Failed to compile shader' line for the broken shader")
    # The driver reports the failed compile too, as "[GL]" errors.
    assert [line for line in logged
            if "Failed to compile shader" not in line and "[GL]" not in line] == []
    for image, want in ((grid, False), (broken, True), (cleared, False)):
        found, why = error_bar(image, rig.scale(image))
        assert found == want, f"error bar {'missing' if want else 'seen'}: {why}"


def still_shot(rig, label, timeout=3):
    """A shot the next one, 0.2 s later, repeats: a bake may show its coarse
    cover for a frame before the sharp chunks land."""
    shot = rig.grab(label)
    deadline = time.monotonic() + timeout
    while True:
        time.sleep(0.2)
        again = rig.grab(label)
        if again.data == shot.data or time.monotonic() > deadline:
            return again
        shot = again


@pytest.mark.parametrize("name, source, cached", cases())
def test_a_shipped_shader_renders_on_the_gpu_without_an_error(rig, name, source, cached):
    """Live, then for a bakeable shader cached too: no error, and proof it
    drew. An animated shader moves; any static one clearly differs from the
    default background, the black dot grid included; a bake repeats
    the live shader."""
    assert source is not None, (
        f"no shaders under {WALLPAPERS}: run from a checkout, or set RIG_SOURCES to one")
    animated = declares(source, "float", "u_time")
    grid = rig.grab(f"shader-{name}-grid")
    mark = rig.log_mark()
    load(rig, name, source)
    live = rig.grab(f"shader-{name}")
    later = baked = None
    if animated:
        time.sleep(0.5)
        later = rig.grab(f"shader-{name}-later")
    if cached:
        load(rig, name, source, cached=True)
        baked = still_shot(rig, f"shader-{name}-baked")

    rig.assert_log_clean(mark)
    for image in (live, baked):
        if image is not None:
            found, why = error_bar(image, rig.scale(image))
            assert not found, f"the shader fell back: {why}"
    if animated:
        assert changed(live, later) > 0.005, "two shots of an animated shader 0.5 s apart match"
    else:
        moved = changed(grid, live, tolerance=8)
        assert moved >= DRAWN, f"only {moved:.1%} of the screen moved off the dot grid"
    if baked is not None:
        missed = mismatch(live, baked)
        assert missed <= SAME, f"the bake misses {missed:.1%} of the live shader's drawing"
