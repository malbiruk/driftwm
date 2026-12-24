# Input devices

<!-- description: Settings for keyboard, trackpad, mouse, touchscreen, drawing tablet and pointer in driftwm. -->

For what keys and gestures do, see [Default keys](keys.md).

```toml
# ~/.config/driftwm/config.toml
[input.keyboard]
layout = "us,de"                    # two layouts
options = "grp:win_space_toggle"    # Super+Space switches between them

[input.trackpad]
accel_speed = 0.3                   # a bit faster
```

Changes apply when the file is saved, with two exceptions: `num_lock` and `caps_lock` are
read when driftwm starts, and an open app keeps its pointer theme until it is restarted.

## Keyboard

`man xkeyboard-config` lists the names for `layout`, `variant`, `options` and `model`.

<!-- settings: input.keyboard -->

With none of `layout`, `variant`, `options` and `model` set, driftwm uses the keyboard settings of the system, the ones `localectl status` shows, and a US layout if there are none. They are read once, when driftwm starts. With any of the four set, only the config counts: `options = "caps:escape"` alone means a US layout.

A layout switch on Alt+Shift, Ctrl+Shift, Ctrl+Alt or Ctrl+Super that comes from the system works as a tap of those keys: it switches when the keys are let go and nothing else was pressed, also on the lock screen. Several layouts from the system with no switch get such a tap of Alt+Shift, unless the config binds `switch-layout` itself. A tap binding of the same keys in `[keybindings]`, "none" included, takes its place.

A layout in the config brings no switch along, so the config needs its own: a `grp:` option, or a binding to `switch-layout`.

**Example:**

```toml
layout = "us,ru"
options = "grp:win_space_toggle"
```

In `[input.keyboard]`:

### `layout`

Keyboard layout, or several with commas: "us,de".

### `variant`

Variant of the layout, e.g. "dvorak". With several layouts, one for each: ",dvorak".

### `options`

XKB options with commas, e.g. "grp:win_space_toggle,caps:escape". `grp:alt_shift_toggle` and `grp:ctrl_shift_toggle` stop the bindings with those keys; bind `alt+shift` to `switch-layout next` instead.

### `model`

Keyboard model, e.g. "pc105".

### `remember_layout_per_window`

Default: `false`

Every window keeps the layout last used in it.

### `repeat_rate`

Default: `25`

How often a held key repeats, per second.

### `repeat_delay`

Default: `200`

How long to hold a key before it repeats, in ms.

### `layout_independent`

Default: `true`

Bindings such as `mod+w` also work in a layout with other letters, such as Russian, if `layout` has a Latin one too, and `mod+1` in one that types digits with Shift, such as French.

### `num_lock`

Default: `true`

Num Lock is on at the start.

### `caps_lock`

Default: `false`

Caps Lock is on at the start.

<!-- /settings -->

## Several layouts

List them in `layout`, with commas between them. To switch, take one of the `grp:`
options, or bind the action `switch-layout` to a key:

```toml
[input.keyboard]
layout = "us,de"

[keybindings]
"alt+shift" = "switch-layout next"
"mod+f1" = "switch-layout 0"        # the first one
```

These bindings also work on the lock screen.

For `Alt+Shift` use the binding. The option `grp:alt_shift_toggle` stops every other
binding that has `Alt+Shift` in it, such as `Alt+Shift` + drag.

`driftwm msg layout` prints the layout in use.

## Trackpad

These settings apply to every trackpad. How fast the canvas moves under the fingers is
`trackpad_speed` in [`[navigation]`](navigation.md#speed), and in
[`[zoom]`](canvas.md#zoom) for pinches.

<!-- settings: input.trackpad -->

In `[input.trackpad]`:

### `tap_to_click`

Default: `true`

A tap clicks: one finger left, two right, three middle.

### `natural_scroll`

Default: `true`

The content follows the fingers.

### `tap_and_drag`

Default: `true`

Tap, touch again and move to drag.

### `accel_speed`

Default: `0.0`

Pointer speed, from -1.0 to 1.0.

### `accel_profile`

Default: `"adaptive"`

With "adaptive", a fast movement goes further than a slow one. With "flat", it doesn't.

### `click_method`

Default: `"none"`

How a press picks its button. "clickfinger": one finger left, two right, three middle. "button_areas": by where on the trackpad the press is. "none": the trackpad's own default.

### `disable_while_typing`

Default: `true`

Ignore the trackpad while typing.

### `scroll_liftoff_damping`

Default: `false`

Stop a page or the canvas from flying on after a slow scroll, on trackpads that send a jump when the fingers are lifted.

### `enable`

Default: `true`

Whether the trackpad is on. The action `set-trackpad` overrides this until a restart or a change here.

### `disable_on_external_mouse`

Default: `false`

Turn the trackpad off while a mouse is connected.

<!-- /settings -->

### Switching the trackpad off with a key

```toml
[keybindings]
"mod+f10" = "set-trackpad toggle"
```

## Mouse

These settings apply to every mouse. On the canvas, `mouse_speed` in
[`[navigation]`](navigation.md#speed) is for dragging, and `mouse_speed` in
[`[zoom]`](canvas.md#zoom) is for the wheel.

<!-- settings: input.mouse -->

In `[input.mouse]`:

### `accel_speed`

Default: `0.0`

Pointer speed, from -1.0 to 1.0.

### `accel_profile`

Default: `"flat"`

With "adaptive", a fast movement goes further than a slow one. With "flat", it doesn't.

### `natural_scroll`

Default: `false`

Scroll the other way.

### `left_handed`

Default: `false`

Swap the left and right buttons.

<!-- /settings -->

## Touchscreen

<!-- settings: input.touch -->

The touchscreen itself. What its gestures do is in `[touch]`.

In `[input.touch]`:

### `enable`

Default: `true`

Whether the touchscreen is on.

### `map_to_output`

Default: `"none"`

The monitor a touch goes to, by connector name. With "none", or if it isn't connected, driftwm picks one. An entry in `[[input.touch.devices]]` wins over this.

**Example:**

```toml
map_to_output = "DP-2"
```

<!-- /settings -->

### Several touchscreens

<!-- settings: input.touch.devices -->

Give each touchscreen its own monitor. The first entry that matches a touchscreen applies. `map_to_output` in `[input.touch]` applies to those without an entry.

**Example: two touchscreens, two outputs**

```toml
[[input.touch.devices]]
name = "ELAN*Touchscreen"
map_to_output = "DP-2"

[[input.touch.devices]]
name = "Wacom*"
map_to_output = "HDMI-A-1"
```

In each `[[input.touch.devices]]` entry:

### `name`

Name of the device, as `libinput list-devices` prints it. `*` stands for any text, `/regex/` is a regular expression, upper and lower case matter.

### `map_to_output`

Connector name of its monitor. With "none", driftwm picks one, whatever `[input.touch]` says.

<!-- /settings -->

## Drawing tablet

<!-- settings: input.tablet -->

In `[input.tablet]`:

### `map_to_output`

Default: `"none"`

The monitor that drawing tablets go to, by connector name. With "none", or if it isn't connected, driftwm picks one: the monitor libinput names for the tablet, one of the same size, or the built-in screen.

<!-- /settings -->

## Pointer

```toml
[cursor]
theme = "Adwaita"
size = 32
```

<!-- settings: cursor -->

In `[cursor]`:

### `theme`

Default: `"none"`

Pointer theme, e.g. "Adwaita". With "none", driftwm uses the theme named "default" and apps use `XCURSOR_THEME`.

### `size`

Default: `0`

Pointer size, e.g. 32. With 0, driftwm uses 24 and apps use `XCURSOR_SIZE`.

### `inactive_opacity`

Default: `0.5`

The pointer also shows on other monitors that look at the same part of the canvas. How visible it is there, from 0.0 to 1.0. It is hidden there while a window is fullscreen.

<!-- /settings -->
