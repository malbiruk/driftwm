# Windows

<!-- description: Where new windows open in driftwm, how they get the focus, and how to move, resize, maximize or pin them and make them fullscreen. -->

Windows stay where they are put, with two exceptions between windows that are snapped
together. When one of them is resized or maximized, its neighbors move along. After a maximize
they go back when it is restored or closed. When an app makes its own window bigger, that window
moves beside its neighbors instead of covering them.

## On the canvas or on the screen

Most windows are on the canvas. They have a place there, and they move and zoom with the view.
That includes a maximized window: it is only as big as the screen.

Two kinds are on one monitor instead, and the view doesn't move them:

- **[Fullscreen](#fullscreen) windows** (`Mod+F`) cover the whole monitor.
- **[Pinned](#pinning-to-the-screen) windows** (`Mod+T`) stay at their place on the screen, above the
  other windows.

Panels and docks are on the screen too. [Widgets](rules-placement.md#widgets) are the opposite:
windows with a fixed place on the canvas, below the others.

## Where a new window opens

A new window opens next to the focused one, with a small gap, and the view moves to it.
If less than a third of the focused window is in view, it opens next to the window nearest
to the middle of the view. If there is no room, it opens in the middle of the view, or where
[`focus_placement`](navigation.md#focus_placement) says, on top of the windows there.

If no window has that much in view, or after a click on the empty canvas, it opens in the same
place if nothing is there. Else it opens in the nearest free place, where it joins no
[group](snapping.md). On a [canvas with a border](canvas.md#a-canvas-with-a-border) with no free
place left, it opens on top of a window.

A [window rule](rules-placement.md) gives one app its own place and size.

<!-- settings: window_placement -->

At the top of the file, before any section:

### `window_placement`

Default: `"auto"`

Where a new window opens if no window rule gives it a place:

- `"auto"`: beside the focused window, or beside the nearest one in view. If there is no room, at the place of "center", on top of the windows there. With no window to go beside, as after a click on the empty canvas, at that place if it is free, else in the nearest free one.
- `"center"`: at the place that `focus_placement` names, also on top of another window. The view follows it.
- `"cursor"`: at the pointer, inside the part of the screen without panels. The view stays.

<!-- /settings -->

## Focus

A click on a window focuses it, and it keeps the focus when the view moves away. A click on
the empty canvas takes the focus away.

An app can ask for the focus for one of its windows, and the view goes to a window that isn't
fully on the screen. With several monitors it is the
[view that has to move the least](several-monitors.md#when-an-app-asks-for-the-focus). For 10
seconds after a window opened or took the place of a stand-in, its own app can't do that. A
notification, a launcher or another app still can. With the window rule
[`focus_on_request = false`](rules-placement.md#focus_on_request) its own app never can.

A border can show which window has the focus, see [Look of windows](appearance.md#borders).

<!-- settings: focus_follows_mouse -->

At the top of the file, before any section:

### `focus_follows_mouse`

Default: `false`

The window under the pointer takes the focus without a click, also when the view moves a window under a pointer at rest. An action that goes to a window keeps the focus there. The empty canvas doesn't take the focus away, but a click on it does. Once the focus has gone from a window with `confine_pointer = true` to another one, it comes back when the pointer comes in from outside, when the view moves, or on a click, but not when the pointer moves inside that window.

<!-- /settings -->

## Moving and resizing

https://github.com/user-attachments/assets/6bfc3458-664f-4746-a176-18f40337d94d

- **Move:** `Alt` + drag, or drag the title bar. On a trackpad, tap with 3 fingers and then
  swipe with 3. `Mod+Shift` + arrow moves the window to the next place where it snaps.
- **Resize:** drag an edge or a corner, `Alt` + right button drag, or `Alt` + swipe with
  3 fingers. `Mod+Ctrl` + right or down grows the window to the next snap stop,
  `Mod+Ctrl` + left or up shrinks it to the one before.

A window dragged to the edge of the screen [takes the view along](navigation.md#edge-panning).
Windows that touch [snap together](snapping.md).

<!-- settings: mouse.resize_on_border -->

In `[mouse]`:

### `resize_on_border`

Default: `true`

Resize a window by its edge or corner. The place to grab reaches a bit past the edge. With `false`, it is gone, and a click there goes to what is drawn there. A border that driftwm draws belongs to its window either way. The window rule `resize_on_border` sets this for one app.

<!-- /settings -->

The steps for actions without a snap stop:

<!-- settings: navigation.nudge_step, navigation.resize_step -->

In `[navigation]`:

### `nudge_step`

Default: `20`

How far `nudge-window` moves a window, in screen pixels. Also for `move-to-snap` when there is no stop that way.

### `resize_step`

Default: `20`

How far `grow-window` and `shrink-window` move an edge, in screen pixels. Also for `resize-to-snap` when it shrinks a window and there is no stop.

<!-- /settings -->

## Maximizing and filling

- **`Mod+M`** maximizes: the zoom goes to 100% and the window takes the whole screen beside
  the panels. Its group moves out of the way and stays attached. `Alt` + middle click and the
  maximize button of the app do the same.
- **`Mod` + middle click** fills: the window grows into the free space around it and stops at
  its neighbors.

The same key again restores the window.

## Fullscreen

`Mod+F` makes the focused window fullscreen, over the panels too, and `Mod+F` again ends it.
Fullscreen belongs to the monitor: each one has at most one fullscreen window, and its view
stands still until fullscreen ends. The other monitors work as before: with the pointer on
one of them, a new window opens in its view.

- Almost every action ends it: going to another window, moving the view, zooming, opening an
  app or the launcher. Keys that only run a command, such as volume, screenshot and lock,
  don't. The full list of exceptions is at the top of [Actions](actions.md).
- The window then goes back to its place on the canvas, with its old size, and the view goes back
  to where it was.
- A second window that becomes fullscreen on the same monitor takes over, and the first one goes
  back to the canvas.
- A window that opens while the pointer is on this monitor goes to the canvas, out of sight
  behind the fullscreen window and without the focus. It is beside the place that the
  fullscreen window goes back to, and `Mod+W` shows it if it is out of view then.
- A dialog of the fullscreen app ends the fullscreen and opens on the app, with the keyboard. A
  game that holds the pointer lets it go while its dialog has the keyboard, until the dialog
  closes.

## Pinning to the screen

`Mod+T` pins the focused window, a video or a call for example, to the screen, where it stays
while the canvas moves below it. `Mod+T` again puts it on the canvas, at the place where it is
then.
A pinned window that was fullscreen is pinned again afterwards.

A [window rule](rules-placement.md#pinning-to-the-screen) pins an app every time it opens, also to
an edge or a corner of the monitor. `Mod+T` pins such a window to the same edge or corner again, with
the gap it has at that moment.

## Letting clicks through

The action [`toggle-click-through`](actions.md#windows) lets the mouse, touch and pen through the
focused window to what is behind it, for a video or notes on top of other work. It has no key by
default:

```toml
[keybindings]
"mod+shift+t" = "toggle-click-through"
```

- The window keeps the keyboard until a click goes to another window or to the empty canvas. A click
  on the window behind raises that one, so [pin](#pinning-to-the-screen) the window first: pins stay
  on top.
- All of the window lets clicks through, also its title bar and edges.
- To turn it off, press the same key with the pointer over the window. That also focuses it. From a
  script, `driftwm msg click-through off --id 5` does it, with the `id` from `driftwm msg state`.
- A fullscreen window takes clicks. A window on the canvas also does while the view is zoomed out so
  far that the mouse [acts on whole windows](navigation.md#viewing-all-windows).
- It ends when the window closes or is suspended.

## Closing

`Mod+Q` closes the focused window. `Mod+Shift+Q` [suspends](suspend.md) it: the app closes,
and a stand-in, a box with its name, keeps the place and starts it again.
When a dialog that blocks its window closes, the keyboard goes back to that window.
