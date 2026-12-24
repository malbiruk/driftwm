# Keys and gestures

<!-- description: Change the keys, mouse buttons, trackpad gestures and touchscreen gestures of driftwm. -->

Every key, mouse button and gesture can be changed, and a
[corner of the screen](monitors.md#hot-corners) can run an action too. [Default keys](keys.md) lists the ones
that are set, and [Actions](actions.md) what they can do. `driftwm msg bindings` prints the
bindings in effect.

```toml
[keybindings]
"mod+return" = "exec kitty"     # start a program
"mod+e" = "exec nautilus"
"mod+l" = "none"                # remove a default

[gestures.anywhere]
"4-finger-swipe-up" = "zoom-to-fit"
```

New lines are added to the defaults. A line for a key that has a default replaces it, and
`"none"` removes it.

## The Mod key

`Mod` in these pages and `mod` in the config is the Super key. `mod_key` changes it for all
bindings.

<!-- settings: mod_key -->

At the top of the file, before any section:

### `mod_key`

Default: `"super"`

The key that "mod" stands for in bindings: "super", "alt" or "mod3" (which some key has to be in the keymap first). Without this line it is Super, or Alt when driftwm runs in a window on another desktop, because that desktop keeps most Super keys for itself. When it is Alt, a binding that names both "mod" and "alt" is skipped.

<!-- /settings -->

`mod+x` and `alt+x` are the same key when Mod is Alt. If one table has both, the line with `alt`
counts.

## Keys

A key is written with its modifiers in front: `mod`, `alt`, `super`, `ctrl`, `shift`, `mod3`.
The rest is the name of the key in XKB, such as `return`, `left`, `equal` or
`XF86AudioPlay`. Upper and lower case are the same.

```toml
[keybindings]
"mod+g" = "fill-window"
"mod+ctrl+alt+right" = "grow-window right"              # moves an edge by a fixed step
"mod+f10" = "set-trackpad toggle"
"alt+shift" = "switch-layout next"                      # modifiers alone
```

- `exec` is for apps: the pointer shows that something loads, and fullscreen ends. `spawn` is
  for commands without a window.
- `spawn-locked` also works while the screen is locked. Anyone at the keyboard can use such a
  key then, so keep it to things like the volume.
- Modifiers alone run their action when they are released.

With a keyboard layout such as Russian, bindings work by the key's place in the Latin layout,
see [`layout_independent`](input.md#layout_independent).

On a layout that types its digits with Shift, `mod+1` is the key with the 1. A binding on the
character that the key types, such as `mod+ampersand`, comes first. So on a French keyboard `mod+6`
zooms out, because that key types `-`.

## Mouse buttons

Mouse bindings are in three tables, by what is under the pointer:

- `[mouse.on-window]`: over a window,
- `[mouse.on-canvas]`: over the empty canvas,
- `[mouse.anywhere]`: everywhere, if the other two have no binding for it.

Over a panel, an on-screen keyboard or another
[layer surface](layer-rules.md) on the screen only
`[mouse.anywhere]` counts. The four actions that move or resize a window with a drag don't run
there, and the click goes to the panel. The
[wallpaper of another program](background.md#another-programs-wallpaper) counts as empty canvas.

The triggers are `left`, `right`, `middle`, `back`, `forward`, `wheel-scroll`,
`trackpad-scroll`, and `wheel-up` and `wheel-down` for one notch of the wheel.

```toml
[mouse.anywhere]
"mod+right" = "adaptive-pan center 400"   # a short drag goes to the next window,
                                          # one over 400 ms moves the view
"back" = "pan-viewport"
```

A drag without a modifier over a window starts after a few pixels. A click without a drag
still goes to the app, so a click of `back` goes back, and a drag with it moves the view.

`wheel-scroll` and `trackpad-scroll` take only `pan-viewport` and `zoom`. Buttons take the
[mouse actions](actions.md#mouse) except `zoom`, and every action for keys. Single notches
take only the actions for keys. A binding that doesn't fit its trigger is a mistake in the
config, with a message at the bottom of the screen.

An app that needs `Alt` + drag for itself gets it with a
[window rule](rules-input.md#mouse-buttons).

## Trackpad gestures

The tables are `[gestures.on-window]`, `[gestures.on-canvas]` and `[gestures.anywhere]`. A
gesture without a binding goes to the app. Over a panel only `[gestures.anywhere]` counts, as
for the mouse.

`N` is the number of fingers, from 2 to 5.

<!-- settings: gestures.gesture-types -->

| Gesture type | Meaning |
| --- | --- |
| `N-finger-swipe` | A swipe. It follows the fingers, or runs its action once. |
| `N-finger-swipe-up` | A swipe up, or with -down, -left or -right at the end in that direction. Runs its action once. |
| `3-finger-doubletap-swipe` | A tap with 3 fingers, then a swipe with 3. It follows the fingers. |
| `N-finger-pinch` | A pinch. It follows the fingers. |
| `N-finger-pinch-in` | A pinch in, or with -out at the end a pinch out. Runs its action once. |
| `N-finger-hold` | Fingers that rest on the trackpad. Runs its action when they are lifted. |

<!-- /settings -->

```toml
[gestures.on-window]
"alt+3-finger-pinch-out" = "toggle-fullscreen"

[gestures.anywhere]
"4-finger-swipe-up" = "exec brightnessctl set +5%"
"4-finger-swipe-down" = "exec brightnessctl set 5%-"
"mod+shift+3-finger-swipe" = "adaptive-pan center 500"
```

A gesture that runs its action once takes every action for keys. The ones that follow the
fingers take the [gesture actions](actions.md#gestures): a pinch only `zoom`, and a swipe that
begins with a tap or a hold only the four that move or resize a window.

A direction does nothing while the gesture without one follows the fingers. For
`3-finger-swipe-up`, set `3-finger-swipe` to `"none"` first, and for `3-finger-pinch-in`,
set `3-finger-pinch` to `"none"`.

<!-- settings: gestures.swipe_threshold, gestures.pinch_in_threshold, gestures.pinch_out_threshold -->

In `[gestures]`:

### `swipe_threshold`

Default: `12.0`

How far the fingers go before a swipe in a direction counts, in pixels.

### `pinch_in_threshold`

Default: `0.85`

How close the fingers come before a pinch in counts. 0.85 is 85% of the distance at the start.

### `pinch_out_threshold`

Default: `1.15`

How far they spread before a pinch out counts. 1.15 is 115%.

<!-- /settings -->

## Touchscreen gestures

The tables are `[touch.on-window]`, `[touch.on-canvas]` and `[touch.anywhere]`. There are no
modifiers. The actions are the same as for the trackpad, and over a panel only
`[touch.anywhere]` counts. A swipe that begins with a tap works only with a number of fingers that
also has a binding for a tap or a double tap, as 3 fingers have by default.

Some of the defaults are in the way of other gestures. Set those to `"none"`:

| Gesture | Defaults in the way |
| --- | --- |
| Swipe in a direction, 3 fingers | `3-finger-swipe`. A pinch with 3 fingers doesn't zoom then |
| Pinch in or out, 3 fingers | `3-finger-swipe` and `3-finger-pinch` |
| These two over a window | also the three in `[touch.on-window]` that end in `-swipe` |
| Swipe in a direction over the empty canvas, 1 or 2 fingers | the 1-finger swipe and the 2-finger swipe in `[touch.on-canvas]` |
| Pinch in or out over the empty canvas, 2 fingers | `2-finger-swipe` and `2-finger-pinch` in `[touch.on-canvas]` |
| Tap or double tap, 4 fingers | the 4-finger swipe, the 4-finger pinch in and the 4-finger pinch out |
| Tap or double tap, 5 fingers | the same three, and the 5-finger swipe, the 5-finger pinch in and the 5-finger pinch out |

Where a swipe in a direction or a pinch in or out has a binding, a tap with as many fingers counts
only if no finger moves at all.

`N` is the number of fingers, from 1 to 5.

<!-- settings: touch.gesture-types -->

| Gesture type | Meaning |
| --- | --- |
| `N-finger-swipe` | A swipe. It follows the fingers, or runs its action once. |
| `N-finger-swipe-up` | A swipe up, or with -down, -left or -right at the end in that direction. Runs its action once. |
| `N-finger-pinch` | A pinch. It follows the fingers. |
| `N-finger-pinch-in` | A pinch in, or with -out at the end a pinch out. Runs its action once. |
| `N-finger-tap` | A short touch without movement. Runs its action once. |
| `N-finger-doubletap` | Two short taps. Runs its action once. |
| `N-finger-doubletap-swipe` | A tap, then a drag. It follows the fingers. |
| `N-finger-doubletap-hold-swipe` | A tap, then a hold, then a drag. It follows the fingers. |
| `N-finger-hold-swipe` | A hold, then a drag. It follows the fingers. |

<!-- /settings -->

```toml
[touch.anywhere]
"1-finger-swipe" = "adaptive-pan center 800"   # apps get no touch of one finger then
```

Higher times suit slower hands, lower ones make the gestures quicker.

<!-- settings: touch.swipe_threshold, touch.pinch_in_threshold, touch.pinch_out_threshold, touch.tap_time, touch.double_tap_time, touch.hold_time, touch.tap_travel -->

In `[touch]`:

### `swipe_threshold`

Default: `15.0`

How far the fingers go before a swipe in a direction counts, in mm. 0 or less is the default.

### `pinch_in_threshold`

Default: `0.85`

How close the fingers come before a pinch in counts. 0.85 is 85% of the distance at the start.

### `pinch_out_threshold`

Default: `1.15`

How far they spread before a pinch out counts. 1.15 is 115%.

### `tap_time`

Default: `250`

How long a tap may last, in ms.

### `double_tap_time`

Default: `300`

How soon the second tap has to follow, in ms. A tap that runs `center-window`, as 3 fingers do by default, waits this long.

### `hold_time`

Default: `350`

How long the fingers rest before a drag counts as hold and swipe, in ms.

### `tap_travel`

Default: `2.0`

How far a finger may slip during a tap, in mm.

<!-- /settings -->

## Removing all defaults

<!-- settings: bindings -->

In `[bindings]`:

### `disable_defaults`

Default: `[]`

Remove all default bindings of a kind: "keys", "mouse", "gestures" or "touch". Only the ones set in the config are left then. To remove a single one, set it to "none" in the table that has it: "none" in `[mouse.on-window]` doesn't remove a binding in `[mouse.anywhere]`.

**Example: own keys, with the default mouse buttons and gestures**

```toml
disable_defaults = ["keys"]
```

<!-- /settings -->
