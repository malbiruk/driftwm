# Monitors

<!-- description: Set resolution, scale, position and hot corners of each monitor, and choose the graphics card. -->

A monitor works without any settings: it takes its preferred resolution, and its scale
follows its size and resolution, in steps of 0.25. A `[[outputs]]` entry sets these by
hand:

```toml
[[outputs]]
name = "eDP-1"
scale = 1.5

[[outputs]]
name = "HDMI-A-1"
mode = "2560x1440@144"
position = [2560, 0]
```

`driftwm msg state` lists the names of the monitors. Changes count when the file is saved.

When driftwm runs in a window on another desktop, that desktop sets the size and the scale. Of
an entry only `position`, `focus_placement`, `outer_gap` and the hot corners count.

What a monitor shows is on [Several monitors](several-monitors.md).

## Settings of a monitor

<!-- settings: outputs.name, outputs.scale, outputs.mode, outputs.position, outputs.transform, outputs.focus_placement, outputs.outer_gap, outputs.hot_corners -->

In each `[[outputs]]` entry:

### `name`

Name of the connector, such as "DP-1". `driftwm msg state` lists them. "*" is for every monitor without an entry of its own. The two are not added together.

### `scale`

Size of everything on the monitor. 1.5 is 150% (default: from the size and resolution of the monitor).

### `mode`

Resolution and refresh rate (default: "preferred").

- `"preferred"`: what the monitor asks for. The safe choice.
- `"max"`: the highest resolution, then the highest refresh rate.
- `"1920x1080"`: a resolution that the monitor lists. driftwm starts with "preferred" if it isn't listed.
- `"2560x1440@144"`: also one that the monitor doesn't list. Some monitors stay black with it.

### `position`

"auto", the first free place from left to right, or [x, y], where the monitor is in the layout of all monitors. Always "auto" in the entry "*" (default: "auto").

### `transform`

Rotate or mirror the picture: normal, 90, 180, 270, flipped, flipped-90, flipped-180 or flipped-270 (default: "normal").

### `focus_placement`

`focus_placement` for this monitor.

### `outer_gap`

`outer_gap` of `[snap]` for this monitor.

### `hot_corners`

Actions for the corners of the screen, in a table of its own: `[outputs.hot_corners]`.

<!-- /settings -->

`wlr-randr` and `wdisplays` can change mode, scale, position and rotation too, until the config is
saved or driftwm quits. When it is saved, the monitors with `position = "auto"` close up and keep
their order. The tools can also turn a monitor off. On a monitor with no `scale` in the config, the
scale follows a new mode unless one of these tools set it.

## Hot corners

A corner of the screen can run an action when the pointer enters it:

```toml
[[outputs]]
name = "eDP-1"

[outputs.hot_corners]
top_left = "zoom-to-fit"
bottom_right = "exec-launcher"
```

<!-- settings: outputs.hot_corners -->

An action for a corner of one monitor. It runs when the pointer enters the corner, and again only after the pointer has left it. The table comes right after the `[[outputs]]` entry of its monitor.

**Example:**

```toml
[outputs.hot_corners]
top_left = "zoom-to-fit"
bottom_left = "spawn grim - | wl-copy"
threshold = 8
```

In `[outputs.hot_corners]`:

### `top_left`

Any action of `[keybindings]`. "none", the default, is no action.

### `top_right`

The same for this corner.

### `bottom_left`

The same for this corner.

### `bottom_right`

The same for this corner.

### `threshold`

Size of the corner, in pixels (default: 4).

### `disable_when_fullscreen`

No action while a window is fullscreen on this monitor (default: true).

### `disable_while_dragging`

No action while a mouse button is held or something is dragged (default: true).

<!-- /settings -->

## Two graphics cards

Many laptops have two graphics cards: one in the processor and a stronger one that is often
wired to the HDMI port.

With `gpus = "render"` and `render_gpu = "integrated"`, driftwm leaves the stronger card alone.
Monitors that are wired to it stay dark then.

<!-- settings: backend.text, backend.render_gpu, backend.gpus -->

With two graphics cards, one draws everything, and the monitors on the other card show a copy. Changes of these two count at the next start.

In `[backend]`:

### `render_gpu`

Default: `"auto"`

The graphics card that draws: "auto", "integrated", "discrete", or a path such as "/dev/dri/card1". "auto" is the first one with a monitor, starting with the card the computer starts on. If the choice isn't there, it is "auto" too, and the log says so.

### `gpus`

Default: `"all"`

Which graphics cards have working monitors. "all": every one, so a monitor on the HDMI port of the other card works. "render": only the one that draws, and the others aren't used.

<!-- /settings -->

## Flicker and crashes

<!-- settings: backend.wait_for_frame_completion, backend.disable_direct_scanout, backend.disable_explicit_sync, backend.disable_hardware_cursor -->

In `[backend]`:

### `wait_for_frame_completion`

Default: `false`

Show a frame only when the GPU has finished it. Try it when the picture flickers or looks broken. Where the driver needs it, driftwm does it anyway.

### `disable_direct_scanout`

Default: `false`

Never hand the picture of a fullscreen app straight to the monitor. Try it when fullscreen apps flicker or driftwm crashes.

### `disable_explicit_sync`

Default: `false`

Never offer apps explicit sync, in which apps and driftwm tell each other when the graphics card is done with a picture. Try it when apps flicker or freeze. A change counts at the next start.

### `disable_hardware_cursor`

Default: `false`

Draw the pointer into the frame. Helps when the pointer stutters on NVIDIA.

<!-- /settings -->

With the NVIDIA driver, these environment variables can help too. They have to be set before
driftwm starts, for example in `~/.profile`, so `[env]` is too late for them:

```bash
export SMITHAY_USE_LEGACY=1      # the older way to control the monitor
export __GL_GSYNC_ALLOWED=0
export __GL_VRR_ALLOWED=0
export __GL_MaxFramesAllowed=1
export NVD_BACKEND=direct
```
