# Moving around

<!-- description: Pan, zoom and go from window to window on the canvas with a trackpad, mouse, keyboard or touchscreen. -->

https://github.com/user-attachments/assets/97c2ff83-acfa-40ec-ae02-b16ad9a47318

The screen is a camera over the canvas. It has a position and a zoom, and the keys and
gestures on this page move it. The windows stay where they are.

## Pan

- **Trackpad:** swipe with 3 fingers anywhere, or scroll with 2 fingers over the empty
  canvas.
- **Mouse:** drag the empty canvas, or `Mod` + drag anywhere.
- **Touchscreen:** swipe with 1 finger over the empty canvas, or with 3 fingers anywhere.
- **Keyboard:** `Mod+Ctrl+Shift` + arrow.

After a quick flick the view glides on until it comes to rest.

## Zoom

- **Trackpad and touchscreen:** pinch with 3 fingers anywhere, or with 2 fingers over the
  empty canvas.
- **Mouse:** the wheel over the empty canvas, or `Mod` + wheel anywhere.
- **Keyboard:** `Mod+-` and `Mod+=`. `Mod+0` goes back to 100%.

The wheel and the trackpad zoom at the pointer, a touchscreen at the fingers, and the keys at the
middle of the screen. 100% is the closest, until [`max`](canvas.md#max) allows more.

## Going to a window

https://github.com/user-attachments/assets/ab80b545-817d-4d9f-beea-d332b3bb3dfa

- **The next window in a direction:** `Mod` + arrow, a swipe with 4 fingers, or
  `Mod+Ctrl` + drag.
- **The last used window:** `Alt+Tab`. `Alt+Shift+Tab` goes the other way.
- **The window under the pointer:** `Mod+X`, or rest 4 fingers on the trackpad.
- **The focused window,** when it is out of sight: `Mod+C`.

`Mod` + arrow leaves the view alone when the window is fully on the screen already. For a
window in the same [group](snapping.md) the view moves just far enough to show it, and any
other window comes to the middle.

<!-- settings: focus_placement -->

At the top of the file, before any section:

### `focus_placement`

Default: `"center"`

Where on the screen the view puts a window that it goes to: "center", "top", "bottom", "left", "right", "top-left", "top-right", "bottom-left" or "bottom-right". Panels are left out of the screen here. At an edge the window keeps the distance `[snap] outer_gap`, and a window that is too wide or too tall is centered that way.

`center-window`, `focus-center` and `center-nearest` always put the window there. The first two return a filled window to the view it was filled in. `Alt+Tab`, an app that asks for the focus, `msg focus` and the focus that moves on after a close do it only when no monitor shows the whole window. A view zoomed out below `[zoom] interact_min` doesn't always count as showing it. `focus-nearest` does it when the window isn't fully on the screen, but for a window that belongs to the focused window's cluster, or overlaps it, the view moves just far enough to show it. An `[[outputs]]` entry can set another place for one monitor.

<!-- /settings -->

<!-- settings: navigation.auto_navigate_on_close, navigation.auto_navigate_on_click -->

In `[navigation]`:

### `auto_navigate_on_close`

Default: `true`

After a window closes, go to its parent window, or to the last used one of its cluster or one it overlapped, if that one is out of view. With `false`, only a window in view gets the focus.

### `auto_navigate_on_click`

Default: `false`

A click on a window that is partly off the screen moves it just into view.

<!-- /settings -->

## Viewing all windows

`Mod+W`, or a pinch in with 4 fingers, zooms out until every window is in view.
`Mod+Shift+W` does the same for the focused window and its group. The same key again goes
back, if the view hasn't moved since. `Mod+A` goes [home](bookmarks.md) instead.

With many windows the view gets so small that apps are hard to use. Below 50% zoom the mouse
therefore acts on a whole window:

- **Click:** goes to the window.
- **Drag:** moves it, or resizes it at an edge.
- **Middle click:** closes it.

From 50% on, a click goes to the app as usual. [`interact_min`](canvas.md#interact_min) sets this
limit. On a touchscreen, apps can be used at any zoom.

## Taking a window along

The keys also work during a drag. Press `Mod+2` or `Mod+A` while dragging a window, and it
comes along to the bookmark or home.

## Edge panning

Drag a window to the edge of the screen, and the view moves on in that direction with the window.
The closer to the edge, the faster. This works with a trackpad, a mouse and a touchscreen.
While the view pans, the window doesn't snap.
A [pinned window](windows.md#pinning-to-the-screen) doesn't move the view.

The pointer alone can move the view like this too, without a window. Turn it on with
`cursor_pan = true`, or switch it on and off with the action `toggle-cursor-pan`. The view stands
still while a window rule [holds the pointer](rules-input.md#pointer).

<!-- settings: navigation.edge_pan.zone, navigation.edge_pan.speed_min, navigation.edge_pan.speed_max, navigation.edge_pan.cursor_pan, navigation.edge_pan.cursor_zone, navigation.edge_pan.latency_ms -->

In `[navigation.edge_pan]`:

### `zone`

Default: `100.0`

How close to the edge it starts, in screen pixels.

### `speed_min`

Default: `4.0`

Raises the speed inside the zone. 1 is 180 screen pixels per second. At the inner border of the zone the view still starts from 0.

### `speed_max`

Default: `10.0`

Speed at the edge, in the same unit.

### `cursor_pan`

Default: `false`

The pointer alone moves the view too.

### `cursor_zone`

Default: `20.0`

The zone for the pointer alone, in screen pixels. Beside a panel all of it has the speed `speed_max`.

### `latency_ms`

Default: `120`

Wait this long at an edge that leads to another monitor, in ms. 0 doesn't wait.

<!-- /settings -->

## Speed

The speed of the zoom is on [Canvas and zoom](canvas.md#zoom). How far a window scrolls is a
[window rule](rules-input.md#scrolling).

<!-- settings: navigation.trackpad_speed, navigation.mouse_speed, navigation.touch_speed, navigation.drift, navigation.camera_speed, navigation.pan_step -->

In `[navigation]`:

### `trackpad_speed`

Default: `1.5`

How fast a trackpad moves the view. 1.0 is the plain speed of the trackpad, 0 is off.

### `mouse_speed`

Default: `1.0`

How fast a mouse drag moves the view. With 1.0 the canvas stays under the pointer, 0 is off.

### `touch_speed`

Default: `1.0`

How fast a touchscreen moves the view. With 1.0 the canvas stays under the finger, 0 is off.

### `drift`

Default: `0.5`

How far the view goes on after a flick, up to 1. 0 is off.

### `camera_speed`

Default: `0.3`

How fast the view flies to its target, above 0 and up to 1, which jumps there at once.

### `pan_step`

Default: `100.0`

How far `pan-viewport` moves the view, in screen pixels.

<!-- /settings -->

## Touchscreen

https://github.com/user-attachments/assets/35316541-ad39-4c36-95ab-4093bd48c172

Swipes and pinches with 3 and 4 fingers are the same as on a trackpad. Taps and holds are
different, and one and two fingers over a window belong to the app. [Default keys](keys.md#touchscreen) has the list.
