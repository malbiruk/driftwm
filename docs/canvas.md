# Canvas and zoom

<!-- description: Set how far the view zooms in and out, and give the canvas a border or leave it endless. -->

The canvas has no end by default, and the view zooms between 100% and half the zoom that
shows every window.

## Zoom

<!-- settings: zoom -->

In `[zoom]`:

### `min`

Default: `"fit"`

How far out the view zooms. "fit" stops at half the zoom that shows every window. A number is a fixed limit, up to 1: 0.25 is 25%. `zoom-to-fit` stops there too, so it may not show every window. 0 is the lowest there is, 0.1%.

### `max`

Default: `1.0`

How far in, from 1 to 8. 1.0 is 100%, windows at their own size. Above that, zooming still stops at 100% on the way: one pinch, turn of the wheel or held key ends there, and the next one goes on.

### `step`

Default: `1.1`

Zoom of one key press. 1.1 is 10%.

### `trackpad_speed`

Default: `1.0`

How fast a pinch on the trackpad zooms. 1.0 is the plain speed of the pinch, 0 is off.

### `mouse_speed`

Default: `1.0`

How fast the wheel zooms. 2.0 is twice as fast, 0 is off.

### `touch_speed`

Default: `1.0`

How fast a pinch on the touchscreen zooms. With 1.0 the canvas stays under the fingers, 0 is off.

### `fit_padding`

Default: `80.0`

Space that `zoom-to-fit` leaves around the windows, in screen pixels.

### `reset_on_new_window`

Default: `false`

A new window sets the zoom to 100%.

### `reset_on_activation`

Default: `true`

A window that asks for the focus and isn't fully on the screen sets the zoom to 100%. Below `interact_min` so does one that is fully on it.

### `interact_min`

Default: `0.5`

Below this zoom the mouse acts on a window as a whole. A left click goes to it, a left drag moves it, or resizes it at an edge, and a middle click closes it. A window that asks for the focus counts as out of view, see `reset_on_activation`. 0 turns this off. With few windows and min = "fit", the view may never zoom out this far.

<!-- /settings -->

## Closer than 100%

```toml
[zoom]
max = 4.0      # 400%
```

Up to 200%, apps that can draw at any scale stay sharp: when the view comes to rest, they
draw a denser picture. A terminal may wrap its lines anew, and a window takes two to six
times the memory meanwhile. Above that, and in apps that can't do it, such as X11 apps, the
picture is stretched.

## A canvas with a border

```toml
[canvas]
size = [8000, 4000]      # or "windows", the box around all windows
```

<!-- settings: canvas -->

With a size, the canvas has a border. Panning and zooming keep the middle of the view inside it. An action that goes somewhere, such as `go-to-bookmark`, `home-toggle`, `focus-nearest`, `zoom-to-fit` or `msg camera`, can land outside. From there the view moves back in freely, but not farther out.

In `[canvas]`:

### `size`

Default: `"infinite"`

- `"infinite"`: no border.
- `[width, height]`: canvas pixels, with (0, 0) in the middle. A window stays inside with its title bar and border when it is dragged, moved, resized, maximized or filled, sent to a bookmark or into the view of a monitor, or opens. The position in a window rule is used as it is, and an app can make its window reach over the border. A window that is outside isn't pulled in: it moves and grows inward, not farther out. One larger than the canvas keeps its top left corner inside.
- `"windows"`: the box around all windows, without the widgets. Each window counts with `[snap] gap` around it, the points in `[navigation] anchors` count too, and so does home while there is no window. The box is never smaller than the screen of the largest monitor without its panels. It holds no window back, it grows with them. If it shrinks away from the view, the view flies back after the drag or pinch ends. A view that an action took outside stays there.

### `void`

Default: `true`

Everything outside the border is black. With `false`, the background goes on there.

<!-- /settings -->

<!-- settings: canvas.outline -->

The line around a canvas that has a size, just outside its border.

In `[canvas.outline]`:

### `color`

Default: `"#77767b"`

### `thickness`

Default: `1`

In screen pixels at every zoom. 0 is no line.

### `opacity`

Default: `1.0`

From 0.0 to 1.0.

<!-- /settings -->
