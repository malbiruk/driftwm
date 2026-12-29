# Snapping and groups

<!-- description: Snap windows together into a group, and move, resize or maximize the whole group. -->

When the edge of a window comes close to another window, it snaps to it. Windows that are
snapped together form a group, called a **cluster** in the config. A window joins when it is
snapped on and leaves when it is dragged off.

## Using a group

| Action                         | The window and its group | The window alone                |
| ------------------------------ | ------------------------ | ------------------------------- |
| Move                           | `Alt+Shift` + drag       | `Alt` + drag                    |
| Resize, the neighbors give way | `Alt` + right button drag | `Alt+Shift` + right button drag |
| Maximize                       | `Mod+M`                  | `Mod+Shift+M`                   |
| Show the whole group           | `Mod+Shift+W`            |                                 |

With the keyboard, `Mod+Shift` + arrow moves a window to the next place where it snaps,
and `Mod+Ctrl` + arrow resizes it to the next one.

The window rule [`snap = false`](rules-placement.md#snapping-and-edges) keeps a window out of
snapping. `move-to-snap` and `resize-to-snap`, the actions of these keys, still stop beside it.

Resizing one window of a group moves its neighbors, so that they stay attached.
A maximized window pushes them aside, and they come back when it is restored.

## Distance and strength

<!-- settings: snap -->

In `[snap]`:

### `enabled`

Default: `true`

Windows snap together while they are dragged or resized.

### `gap`

Default: `12.0`

Space between snapped windows, in canvas pixels. Windows with this space between them are a cluster. New windows, `fill-window` and a canvas with the size "windows" use it too.

### `outer_gap`

Default: `12.0`

Space to the edge of the screen or to a panel, in canvas pixels, for `fill-window`, `focus_placement`, `focus-nearest` and `resize-to-snap`. `maximize-window` leaves none. An `[[outputs]]` entry can set another one for one monitor.

### `distance`

Default: `24.0`

How close an edge has to come to snap, in screen pixels. New windows use it too.

### `break_force`

Default: `32.0`

How far to drag a snapped window until it comes loose, in screen pixels.

### `corners`

Default: `true`

Parallel edges line up too, such as top and top.

### `centers`

Default: `false`

The middles line up too.

<!-- /settings -->

## Edges and buttons

With `false`, these act on the window alone:

<!-- settings: mouse.decoration_resize_snapped, mouse.decoration_maximize_snapped -->

In `[mouse]`:

### `decoration_resize_snapped`

Default: `true`

A drag of an edge moves the neighbors in the cluster along with it, as `resize-window-snapped` does. Bindings do what their own action says.

### `decoration_maximize_snapped`

Default: `true`

The maximize button, a double click on the title bar, a taskbar and the app itself move the cluster along, as `maximize-window-snapped` does. Bindings do what their own action says. `decoration_fit_snapped` is another name for it.

<!-- /settings -->
