# Writing shaders

<!-- description: Write a GLSL shader for the background of driftwm: inputs, output, examples and pitfalls. -->

A shader is a small program that runs on the GPU and returns a color for every pixel of the
screen. This page is about writing one for the background.
[Background](background.md#a-shader) has the ones that come with driftwm, and the
[gallery](https://github.com/malbiruk/driftwm/discussions/143) has more.

## The smallest shader

It paints one color:

```glsl
precision mediump float;

const vec3 BG = vec3(0.07, 0.07, 0.09);

void main() {
    gl_FragColor = vec4(BG, 1.0);
}
```

Save it as `~/shaders/my_bg.glsl` and set it in the config:

```toml
[background]
type = "shader"
path = "~/shaders/my_bg.glsl"
```

The language is GLSL ES 1.0. driftwm adds the `#version` line itself, so leave it out. Start
with `precision mediump float;`, or `highp` for noise.

## Reloading after an edit

driftwm reads the shader again each time it reloads the config. Saving the config does that,
and so does a key:

```toml
[keybindings]
"mod+shift+c" = "reload-config"
```

Or, after an edit of the `.glsl` file only:

```bash
touch ~/.config/driftwm/config.toml
```

If the shader has a mistake or its image can't be loaded, the dot grid shows instead, and the
message at the bottom of the screen gives the reason, such as
`background shader: compile error: …`.

## Inputs

Declare only the ones that the shader uses.

| Name | Type | What it is |
| --- | --- | --- |
| `v_coords` | `varying vec2` | place on the screen, from 0.0 to 1.0 |
| `size` | `uniform vec2` | size of the view in canvas pixels: the screen divided by the zoom |
| `u_camera` | `uniform vec2` | top left corner of the view, in canvas pixels with y down |
| `u_zoom` | `uniform float` | zoom. 1.0 is 100% |
| `u_time` | `uniform float` | seconds since driftwm started |
| `u_camera_velocity` | `uniform vec2` | how fast `u_camera` moves, in canvas pixels per second |
| `u_zoom_velocity` | `uniform float` | how fast `u_zoom` changes, per second |
| `u_canvas_rect` | `uniform vec4` | the [canvas with a size](canvas.md#a-canvas-with-a-border): left, top, width, height |

### Moving with the canvas

`v_coords * size + u_camera` is the point of the canvas below the pixel. A shader that uses it
moves and zooms with the windows. Without `u_camera` it stands still on the screen. To keep
something the same size on the screen at every zoom, divide its size by `u_zoom`.

### Speed of the view

The two velocities are the average over the last 50 ms, measured on each monitor. So they are the
same at every refresh rate. They start with the first frame of a move, and they fall to exactly
zero within 50 ms after it ends. A jump, such as a bookmark with `camera_speed = 1`, is a short
burst.

`u_camera_velocity.x` is positive when the view goes to the right, `.y` when it goes down, and
`u_zoom_velocity` when it zooms in. `u_camera` is the corner of the view, so it moves during a
zoom too.

### Canvas with a size

`u_canvas_rect` has the same pixels as `u_camera`, with y down: `.xy` is the top left corner and
`.zw` the size. This goes from 0 at the left and top border to 1 at the right and bottom one:

`(u_camera + size * 0.5 - u_canvas_rect.xy) / u_canvas_rect.zw`

It uses the middle of the view, because that is what stays on the canvas. At the border, half of
the view is outside. Beside a panel, the middle of the rest of the screen stays on the canvas,
so the value goes a little over 0 or 1 on the side of the panel and stops a little before it on
the other.

On an endless canvas all four values are zero. With `size = "windows"` it is the box around the
windows, so it changes when they move, also while the view stands still.

## Output

Set `gl_FragColor` to a color with an alpha of 1.0:

```glsl
gl_FragColor = vec4(color, 1.0);
```

### Transparency

Lower values of alpha count only with `transparent_shader = true`. Then a wallpaper program such
as `swaybg` shows through:

```toml
[background]
type = "shader"
path = "~/shaders/dot_grid.glsl"
transparent_shader = true
```

```glsl
const vec4 BG_COLOR  = vec4(0.0, 0.0, 0.0, 0.0);  // transparent
const vec4 DOT_COLOR = vec4(1.0, 1.0, 1.0, 1.0);  // solid
```

The alpha is premultiplied: write `vec4(rgb * a, a)`. With a plain `vec4(rgb, 0.5)` the color is
too bright. Transparency costs the GPU more, so leave it off when nothing is below.

## Example: hue shift across the canvas

The colors move with the windows, because it uses `u_camera`:

```glsl
precision mediump float;

varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;

void main() {
    vec2 canvas = (v_coords * size + u_camera) * 0.001;
    vec3 col = vec3(
        sin(canvas.x) * 0.5 + 0.5,
        sin(canvas.y) * 0.5 + 0.5,
        0.5
    );
    gl_FragColor = vec4(col, 1.0);
}
```

## Example: a glow while the view moves

The edges of the screen light up during a pan or a zoom. At rest it costs nothing:

```glsl
precision mediump float;

varying vec2 v_coords;
uniform vec2 u_camera_velocity;
uniform float u_zoom_velocity;

const vec3 BG = vec3(0.07, 0.07, 0.09);
const vec3 GLOW = vec3(0.25, 0.35, 0.6);

void main() {
    // Full strength at 3000 canvas px/s of pan or 2.0 zoom per second.
    float motion = length(u_camera_velocity / 3000.0) + abs(u_zoom_velocity) / 2.0;
    float edge = smoothstep(0.35, 0.75, length(v_coords - 0.5));
    gl_FragColor = vec4(mix(BG, GLOW, clamp(motion, 0.0, 1.0) * edge), 1.0);
}
```

## A shader with an image

With `texture` in the config, the shader can read one image through `tex`:

```toml
[background]
type = "shader"
path = "~/shaders/scroll_image.glsl"
texture = "~/Pictures/tile.png"
```

The inputs are the same, with these differences:

| Name | Type | What it is |
| --- | --- | --- |
| `tex` | `uniform sampler2D` | the image, read with `texture2D` |
| `u_texture_size` | `uniform vec2` | size of the image in pixels. GLSL ES 1.0 has no `textureSize()` |
| `u_output_size` | `uniform vec2` | what `size` is in other shaders. `size` isn't there |
| `alpha` | `uniform float` | always 1.0 for a background |

This one repeats the image over the canvas:

```glsl
precision highp float;
varying vec2 v_coords;
uniform sampler2D tex;
uniform vec2 u_camera;
uniform vec2 u_output_size;
uniform vec2 u_texture_size;

void main() {
    vec2 canvas = v_coords * u_output_size + mod(u_camera, u_texture_size);
    vec2 uv = fract(canvas / u_texture_size);  // fract() tiles it infinitely
    gl_FragColor = texture2D(tex, uv);
}
```

`extras/wallpapers/textured/ripple.glsl` does the same with water on top. A shader that declares
`tex` without a `texture` in the config is refused.

## When it is drawn

- With `u_time` it is drawn in every frame, or as often as `animate_fps` says. The declaration
  `uniform float u_time;` is enough, even in a comment.
- With `u_camera_velocity` or `u_zoom_velocity` and no `u_time` it is drawn while the view moves
  and for a moment after.
- Any other shader is drawn when the view changes, and one with `u_canvas_rect` also when the
  canvas does.

### Drawing only once

With `cache_shader = true` driftwm draws the shader once into a picture and then only moves the
picture. A heavy shader costs about as much as an image then. This is right only for a shader
that moves exactly with the canvas and uses `u_camera` once, without a factor:

```glsl
vec2 canvas = v_coords * size + u_camera;
```

A parallax, `u_camera * 0.5`, comes out wrong. Shaders that declare `u_time`, `u_zoom`, a
velocity or `u_canvas_rect`, that don't declare `u_camera`, or that read an image are always
drawn live. driftwm looks only at the declarations, also those in comments.

## Pitfalls

- **Large numbers:** `u_camera` can be thousands of pixels from the middle. Shorten it before
  `mod()` or `fract()`: `mod(u_camera, period)`, not `mod(canvas, period)`, as in
  `extras/wallpapers/dot_grid.glsl`. Noise that uses `floor()` and `fract()` inside is fine.
- **Very far out:** `u_camera` is a 32-bit float, exact up to 16,777,216 pixels from the middle.
  Beyond that it goes in larger and larger steps, and the pattern jumps against the windows. The
  built-in dot grid, copies of it with other values for `BG_COLOR` and `DOT_COLOR`, and `tile`
  images stay right at any distance, because driftwm knows how often they repeat.
- **Velocities with `mediump`:** some GPUs use 16 bits for it, and the square inside `length()`
  or `dot()` is too large from about 250. Divide first: `length(u_camera_velocity / 3000.0)`,
  not `length(u_camera_velocity) / 3000.0`.
- **Screenshots:** `driftwm msg screenshot` draws the background for the region it takes, with
  `u_zoom` 1.0 and velocities 0. Over 4096 pixels it does so in tiles. A shader that depends only
  on the place on the canvas has no seams, but one that depends on the view, such as a parallax,
  has.
- **Colors and sizes** are easiest to change as `const` values at the top.

The shaders in [`extras/wallpapers/`](../extras/wallpapers/) are good to start from.
