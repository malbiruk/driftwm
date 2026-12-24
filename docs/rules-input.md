# Keys and mouse in one app

<!-- description: Window rules that give keys and mouse buttons to a game or another app instead of driftwm, keep the pointer in its window, or change how far it scrolls. -->

driftwm takes its own [keys and mouse bindings](keys.md) first, and the app gets the rest.
Two window rules give some of them to the app, for games, remote desktops and programs
that use `Alt` + drag themselves. A third one keeps the pointer in the window, and a fourth one
changes how far the window scrolls.

## Keys

```toml
[[window_rules]]
app_id    = "factorio"
pass_keys = ["mod+return", "mod+f"]     # or true, for all keys
```

The keys are written as in `[keybindings]`. They go to the app while its window has the
focus.

<!-- settings: window_rules.pass_keys -->

In each `[[window_rules]]` entry:

### `pass_keys`

Key bindings that go to the app instead of driftwm.

- `true`: all of them.
- `["mod+return", "mod+f"]`: only these.
- `false`: none, the default.

<!-- /settings -->

Two things stay with driftwm, also with `true`: `Ctrl+Alt+F1` to `F12`, which switch to a text
console, and bindings of modifiers alone, such as `alt+shift`.

## Mouse buttons

```toml
[[window_rules]]
app_id     = "blender"
pass_mouse = ["alt+left", "alt+middle", "alt+right"]
```

`Alt` + drag moves and resizes windows by default. Blender, Krita, GIMP and CAD programs need
it for themselves. This rule gives it back while the pointer is over the window, with or
without the focus.

The buttons are written as in the [mouse tables](bindings.md#mouse-buttons). `wheel-up` and
`wheel-down` are separate from `wheel-scroll`, so `"mod+wheel-up"` doesn't pass the zoom with
`mod+wheel-scroll`.

<!-- settings: window_rules.pass_mouse -->

In each `[[window_rules]]` entry:

### `pass_mouse`

Mouse bindings that go to the app instead of driftwm.

- `true`: all of them, over this window.
- `["alt+left", "alt+right"]`: only these.
- `false`: none, the default.

<!-- /settings -->

- The title bar, close button and edges that driftwm draws keep working. `Alt` + drag on such
  a title bar still moves the window.
- A click that goes to the app still focuses the window and brings it to the front. With
  [`auto_navigate_on_click`](navigation.md#auto_navigate_on_click) it also moves the window into
  view.
- Below [`interact_min`](canvas.md#interact_min), 50% zoom by default, the mouse acts on whole
  windows, so the rule doesn't count there. Over a fullscreen window it always counts, and
  over a pinned one it counts for the buttons.

## Pointer

With several monitors, the pointer can slip out of a game that scrolls at the edge of the screen.
This rule keeps it in.

```toml
[[window_rules]]
app_id          = "factorio"
confine_pointer = "fullscreen"
```

<!-- settings: window_rules.confine_pointer -->

In each `[[window_rules]]` entry:

### `confine_pointer`

Keeps the pointer of a mouse or trackpad inside the window while it has the focus, from the moment the pointer is in it.

- `true`: also when the window is not fullscreen.
- `"fullscreen"`: only while it is fullscreen.
- `false`: never, the default.

<!-- /settings -->

- A borderless window as big as the monitor is not fullscreen. It needs `true`.
- A title bar that driftwm draws is outside, so the pointer doesn't reach it. `Alt` + drag moves
  the window.
- Below [`interact_min`](canvas.md#interact_min) the pointer is free, also over a pinned window.
- When the app itself locks or confines the pointer, that counts first.

### Getting out

`Alt+Tab` and every other key that goes to another window free the pointer, but they also end
fullscreen. To reach another monitor with the game still fullscreen, bind
`send-cursor-to-output`, which has no key by default:

```toml
[keybindings]
"mod+period" = "send-cursor-to-output right"
"mod+comma"  = "send-cursor-to-output left"
```

With `true` and no other window to go to, move the view away, zoom out below `interact_min`, or
close the window with `Mod+Q`.

`pass_keys = true` gives all these keys to the app. List the keys that the app needs instead, or
bind the way out to modifiers alone.

## Scrolling

Some apps scroll too far or not far enough. The first rule here is for all apps, and the second
one makes an exception:

```toml
[[window_rules]]
app_id        = "*"
scroll_factor = 1.5

[[window_rules]]
app_id        = "firefox"
scroll_factor = 0.5     # half, not half of 1.5
```

<!-- settings: window_rules.scroll_factor -->

In each `[[window_rules]]` entry:

### `scroll_factor`

How far the window scrolls with a wheel or trackpad, from 0.1 to 100. 0.5 is half as far, 2.0 twice (default: 1.0).

<!-- /settings -->

- A scroll that moves the view or zooms is not multiplied. How fast a trackpad moves the view is
  [`trackpad_speed`](navigation.md#trackpad_speed).
- Some apps count only whole notches of a wheel. At 0.5 they move at every second one.
