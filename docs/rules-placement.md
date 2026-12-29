# Placement and widgets

<!-- description: Window rules for position, size, monitor, pinning to the screen and widgets on the canvas. -->

Window rules that say where a window opens, how it stays there, and whether it comes back.
[How they work](window-rules.md) explains rules in general.

## Position and size

```toml
[[window_rules]]
app_id   = "org.gnome.Calculator"
position = [960, 0]
size     = [400, 600]
```

`position` is the middle of the window in canvas pixels, with y up, and `[0, 0]` is the
middle of the canvas. To find the numbers, put the window where it should be and read them
from `driftwm msg state`.

`size` is the whole window, with the title bar and border if driftwm draws them. The app gets
the rest: with a title bar of 25 pixels, a border of 2 and `size = [800, 600]` it has 796 by 571.
So two windows of this size that are 800 apart always touch.

A rule's position is used as it is. The window doesn't move away from other windows, and it can
be outside a [canvas with a border](canvas.md#a-canvas-with-a-border).

<!-- settings: window_rules.position, window_rules.size, window_rules.preserve_aspect_ratio -->

In each `[[window_rules]]` entry:

### `position`

[x, y], the middle of the window in canvas pixels, with y up. For a window pinned to the screen, `pinned_to_screen` says where it counts from.

### `size`

[width, height] when it opens, with driftwm's title bar and border.

### `preserve_aspect_ratio`

`true` keeps the proportions when it is resized by hand.

<!-- /settings -->

`preserve_aspect_ratio` counts for an edge drag, a resize gesture and a resize on the
touchscreen. It doesn't count for `size`, maximize, fullscreen, `driftwm msg resize`, the keys
`grow-window` and `shrink-window`, and sizes that the app chooses.

## Focus and fullscreen

<!-- settings: window_rules.fullscreen, window_rules.focus_on_open, window_rules.focus_on_request -->

In each `[[window_rules]]` entry:

### `fullscreen`

`true` opens the window fullscreen.

### `focus_on_open`

`false` opens it without the focus, and the view stays. A dialog takes the focus only when its parent window has it (default: true).

### `focus_on_request`

`false` refuses the focus when the app itself asks for it. A window list, `driftwm msg focus`, `Alt+Tab` and requests of other programs still work (default: true).

<!-- /settings -->

This stops an app that keeps calling the focus and the view to its window:

```toml
[[window_rules]]
app_id           = "my-browser"
focus_on_request = false
```

New windows of the app still take the focus. `focus_on_open = false` keeps them from it. A window
that the app itself maximizes or makes fullscreen takes the focus even with both rules.

driftwm doesn't see why an app asks, so with this rule it also refuses some requests that began
with a click or a key of yours:

- one window of the app should bring up another one that is already open, such as its settings
- the app is started again from a key, and should only show the window it has
- a click on a notification or a tray icon, if the app doesn't use the token that comes with the
  click and asks by itself. X11 apps always ask by themselves, and for their windows a request of
  another X11 program is refused too.

## Choosing the monitor

`output` opens a fullscreen or pinned window on a certain monitor. It doesn't move an
ordinary window: those are on the canvas, not on a monitor.

```toml
[[window_rules]]
app_id     = "steam_app_*"
fullscreen = true
output     = "DP-1"
```

Without it, a fullscreen window goes to the monitor the app asks for, then to the one it is
pinned to, then to the one with the pointer. A pinned window goes to the one with the pointer. A
name that isn't connected is skipped. A drag or the action `send-to-output` moves a pinned window
to another monitor later.

<!-- settings: window_rules.output -->

In each `[[window_rules]]` entry:

### `output`

Monitor for fullscreen, and the first one it is pinned to, by connector name.

<!-- /settings -->

## Pinning to the screen

```toml
[[window_rules]]
title            = "Picture-in-Picture"
pinned_to_screen = "bottom-right"
position         = [20, 20]
size             = [570, 320]
```

A pinned window stays at its place on the monitor while the canvas moves and zooms below it.
It is above the other windows and below the panels. Good for a video, a call or a small
tool.

- At an edge or a corner `position` is the gap between the window and the edge: here 20 pixels on
  the right and 20 below. The gap stays the same when the window or the monitor changes its size.
  With `true` the top left corner of the window stays where it is.
- Without `position` the window is in the middle, or touches its edge or corner. A window that is
  wholly or partly off the monitor is moved inside when it opens and when the monitor changes its
  size, and goes back when the monitor gets larger again, as far as there is room.
- The edges are those of the whole monitor, with the panels: at `"bottom"` without a gap the window
  is behind a panel there.
- A rule that changes the `pinned_to_screen` of an earlier rule needs its own `position` too,
  because the old numbers then count from another place.
- To find the numbers, drag the pinned window to its place, and read them from the list `pinned` of
  `driftwm msg state`. `Mod+T` pins a window without a rule, and its numbers are for `true`.
- `Alt+Tab`, snapping, maximizing, centering and `Mod` + arrow leave it out. Of the
  [screenshots of the canvas](screenshots.md#screenshots-of-the-canvas) only `window` has it. It
  can still be focused and closed. In a title bar that driftwm draws, a small dot shows that it is
  pinned.
- With `widget = true` it can't be moved, with `widget = "movable"` it can.

<!-- settings: window_rules.pinned_to_screen -->

In each `[[window_rules]]` entry:

### `pinned_to_screen`

Pins the window to the screen: to the middle, an edge or a corner of the monitor. `position` counts from there. `toggle-pin-to-screen` unpins it.

- `true`: the middle, x to the right and y up.
- `"top-left"`: x to the right and y down.
- `"top"`: x from the middle to the right, y down.
- `"top-right"`: x to the left and y down.
- `"left"`: x to the right, y from the middle up.
- `"right"`: x to the left, y from the middle up.
- `"bottom-left"`: x to the right and y up.
- `"bottom"`: x from the middle to the right, y up.
- `"bottom-right"`: x to the left and y up.
- `false`: not pinned, the default.

<!-- /settings -->

## Widgets

```toml
[[window_rules]]
app_id     = "my-clock"
position   = [0, 600]
widget     = true
decoration = "none"
```

A widget is a window that belongs to the canvas, like a note on a wall: a clock, a picture, a
list. It is below all other windows, and `Alt+Tab` and `Mod` + arrow leave it out. It can't be
fullscreen, it is never suspended, and it isn't saved with the session.

With `widget = true` it can't be moved by hand. `driftwm msg move <X> <Y> --id <ID>` still
moves it, for example from a script that places icons.

**`widget = "movable"`** can be dragged and resized. It snaps to other widgets, unless
`snap = false`, and `Alt+Shift` + drag moves the ones that touch it along, as with a
[group of windows](snapping.md). A widget and an ordinary window never snap together, and a widget
that can't be moved never comes along.

```toml
[[window_rules]]
app_id     = "my-notes"
position   = [0, 0]
widget     = "movable"
decoration = "minimal"
```

A widget without a title bar moves with `Alt` + drag, and it is resized at its edges. A new place lasts until the widget
closes or driftwm quits. `driftwm msg move --id <ID>` prints the place, to copy it into the
rule.

A panel such as waybar isn't a window. It goes on the canvas with
[`position` in a layer rule](layer-rules.md#a-place-on-the-canvas).

<!-- settings: window_rules.widget -->

In each `[[window_rules]]` entry:

### `widget`

A window below all others that `Alt+Tab` and the navigation leave out.

- `true`: can't be moved or resized by hand. `driftwm msg move` still moves it.
- `"movable"`: can be moved and resized, and snaps to other widgets.
- `false`: an ordinary window, the default.

<!-- /settings -->

## Snapping and edges

A picture that can be put anywhere among the other widgets, without an edge that resizes it:

```toml
[[window_rules]]
app_id           = "my-picture"
position         = [600, 0]
widget           = "movable"
snap             = false
resize_on_border = false
```

<!-- settings: window_rules.snap, window_rules.resize_on_border -->

In each `[[window_rules]]` entry:

### `snap`

`false` keeps it out of snapping: it snaps to nothing while it is dragged or resized, nothing snaps to it, and no group moves it along. `move-to-snap` and `resize-to-snap` work as usual (default: true).

### `resize_on_border`

`resize_on_border` of `[mouse]` for these windows. A binding such as `resize-window` works either way.

<!-- /settings -->

A group that grows covers a window with `snap = false` instead of pushing it away. A window whose app
draws its own edges can still be resized by them with `resize_on_border = false`.

The [stand-in](suspend.md) of a suspended window keeps both. After a restart of driftwm only `app_id`
counts for it, because a saved window has no title. So with a rule that needs a title, the stand-in is
an ordinary one until the app is back, and a neighbor that is maximized pushes it away.

## Suspend and restore

<!-- settings: window_rules.suspend_on_close, window_rules.restore_windows -->

In each `[[window_rules]]` entry:

### `suspend_on_close`

`suspend_on_close` of `[session]` for these windows.

### `restore_windows`

`restore_windows` of `[session]` for these windows. Only `app_id` counts for the restore, because saved windows have no title.

- `true`: they come back as stand-ins.
- `"relaunch"`: they come back, and the apps start by themselves.
- `false`: they are not saved.

<!-- /settings -->
