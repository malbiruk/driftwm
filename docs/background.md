# Background

<!-- description: Use a wallpaper, a repeated image, a shader or another wallpaper program as the background of the canvas. -->

https://github.com/user-attachments/assets/b1581182-5e21-45c8-8559-99ab54bb5093

The background is a part of the canvas: it moves and zooms with the windows. Only a classic
wallpaper stays still. The `type` says what it is, and the `path` which file. Saving the
config changes it at once.

## One image for the whole screen

A classic wallpaper: one PNG or JPG that covers the screen and does not move. Its middle is in the
middle of the screen, and what doesn't fit the shape is cut off. This type needs the least work from the GPU.

```toml
[background]
type = "wallpaper"
path = "~/Pictures/wallpaper.jpg"
```

## An image repeated over the canvas

The image repeats in every direction and moves with the canvas.

```toml
[background]
type = "tile"
path = "~/Pictures/tile.png"
mirror_tile = true   # hides the seams of an image that isn't made to repeat
```

An image with more than about 8000 to 16000 pixels on a side is too large for the GPU. As a
tiled TIFF it works, see [Huge wallpapers](gigapixel-wallpapers.md).

## A shader

https://github.com/user-attachments/assets/fb1cd5a1-242c-45d7-b302-952a15aaa24d

A small program draws the background, still or animated. driftwm comes with ten besides
the dot grid:

```toml
[background]
type = "shader"
path = "/usr/local/share/driftwm/wallpapers/static/dark_sea.glsl"
```

| Folder     | Shaders                                               |
| ---------- | ----------------------------------------------------- |
| `static`   | `blue_drift`, `compass_grid`, `dark_sea`, `pink_cloud` |
| `animated` | `acid_lava`, `dense_clouds`, `fast_smoke`              |
| `textured` | `mirrored_parallax`, `parallax`, `ripple`              |

With a package from the distro the path starts with `/usr/share`. On NixOS the shaders are
in `share/driftwm/wallpapers` of the driftwm package. They are also in
[`extras/wallpapers/`](../extras/wallpapers/) to download. A textured shader needs an image
too:

```toml
[background]
type = "shader"
path = "/usr/local/share/driftwm/wallpapers/textured/ripple.glsl"
texture = "~/Pictures/photo.jpg"
```

An animated shader keeps the GPU busy. `animate_fps = 30` limits it. A shader
that isn't animated and moves exactly with the canvas costs less with
[`cache_shader = true`](shaders.md#drawing-only-once).

More are in the [gallery](https://github.com/malbiruk/driftwm/discussions/143).
[Writing shaders](shaders.md) explains how to make one.

## Another program's wallpaper

With `type = "none"` driftwm draws no background, and a wallpaper program does it: `swaybg`
for an image, `swww` or `wpaperd` for changing images, `mpvpaper` for a video.

```toml
autostart = ["swaybg -i ~/Pictures/wallpaper.jpg"]

[background]
type = "none"
```

Without such a program the background is black. A video is drawn again for every frame, so it
costs as much as an animated shader.

A wallpaper that takes clicks, such as the desktop of a shell with a menu, counts as empty
canvas. A drag, the wheel and the gestures move the view there. A tap goes to the program, and a
left click when the button is released. Icons or sliders in it get the drag of the mouse with
this line, and the view moves with `Mod` + drag then:

```toml
[mouse.on-canvas]
"left" = "none"
```

## See-through backgrounds

A background with transparent parts shows the wallpaper program below it, for example dots
over a video. A PNG with transparent pixels does this by itself, as `tile` and as
`wallpaper`. A shader needs `transparent_shader = true`, see
[Writing shaders](shaders.md#transparency). It costs the GPU more, so use it only with
something below.

## The dot grid

Without any setting the background is the dot grid, `type = "default"`: gray dots on light
gray. The shader `dot_grid.glsl` is the same with white dots on black.

```toml
[background]
type = "shader"
path = "/usr/local/share/driftwm/wallpapers/dot_grid.glsl"
```

## Settings

<!-- settings: background.type, background.path, background.texture, background.mirror_tile, background.animate_fps, background.cache_shader, background.transparent_shader, background.cache_budget_mb -->

In `[background]`:

### `type`

Default: `"default"`

- `"default"`: the dot grid.
- `"shader"`: a small program for the GPU draws it. It moves with the canvas.
- `"tile"`: an image, repeated over the canvas.
- `"wallpaper"`: an image that covers the screen and doesn't move.
- `"none"`: nothing, so that a wallpaper program such as swaybg, swww or mpvpaper can draw it.

### `path`

The file for "shader", "tile" and "wallpaper": a .glsl shader, or a PNG or JPG image. For "tile" also a tiled TIFF.

### `texture`

An image for a shader that reads one.

### `mirror_tile`

Default: `false`

With "tile", mirror every second image, so that an image that isn't made to repeat shows no seams. A tiled TIFF isn't mirrored.

### `animate_fps`

Default: `0`

How many times per second an animated shader is drawn, up to 1000. 0 is every frame. A lower number saves work for the GPU.

### `cache_shader`

Default: `false`

Draw a shader that doesn't change once, and then only move the picture. That saves work for the GPU. It is right for a shader that moves exactly with the canvas. One that uses the time, the zoom, the speed of the view, the size of the canvas or an image, or that doesn't use the position of the view, is always drawn live.

### `transparent_shader`

Default: `false`

Use the transparency of a shader, so that a wallpaper program shows through. It turns `cache_shader` off.

### `cache_budget_mb`

Default: `128`

Memory per monitor in MB, for `cache_shader` and for tiled TIFF images. Too little only makes the background blurry.

<!-- /settings -->
