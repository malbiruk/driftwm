# Several monitors

<!-- description: Use several monitors as cameras on one canvas, each with its own position and zoom. -->

https://github.com/user-attachments/assets/3f6cc3a8-a4ed-4d78-80fc-d5a92478c48f

Every monitor is a camera of its own on the same canvas, with its own position and zoom.
Two monitors can look at different places, or at the same one.

- The pointer crosses from one monitor to the next, and a window that is dragged across
  comes along. A [window rule](rules-input.md#pointer) can keep the pointer in a game.
- `Mod+Alt` + arrow sends the focused window into the view of the monitor in that direction.
  A fullscreen or pinned window stays fullscreen or pinned there. One pinned to an edge or a corner
  has the same gap to it as before.
- The other keys move the view of the monitor that has the pointer. `Alt+Tab` moves no view if
  another monitor shows the whole window at 50% zoom or more, the limit
  [`interact_min`](canvas.md#interact_min), and neither does the focus that moves on after a
  window closes.

A window on the canvas shows on every monitor that looks at its place. Fullscreen and pinned
windows [belong to one monitor](windows.md#on-the-canvas-or-on-the-screen).

On the first start every monitor looks at home. After that each one
[keeps its view](session.md#view-and-bookmarks), also when it is unplugged.

Resolution, scale and position are on [Monitors](monitors.md). A
[window rule](rules-placement.md#choosing-the-monitor) opens an app fullscreen or pinned on one
of them.

## When an app asks for the focus

A click on a notification or in the window list of a panel, and `driftwm msg focus`, go to a
window. The pointer stays where it is, and the view that moves can be that of another monitor:

- **A monitor shows the whole window:** no view moves, the window only gets the focus. A
  [border](appearance.md#borders) in a color of its own shows which window has it.
- **It is partly in view, or not far away:** the view that has to move the least goes to it. A
  messenger half out of view on the left monitor comes into view there, while the right one,
  with the pointer, stays as it is.
- **It is more than about a screen away from every view:** the view of the monitor with the
  pointer goes. The other ones never move so far that nothing of what they show is left.

Fullscreen on another monitor goes on. On the monitor with the pointer it ends only if no other
view is near enough.

With [`reset_on_activation`](canvas.md#reset_on_activation) on, the default, a view zoomed out
below 50% goes to the window at 100%, even if all of it is in view. It does so only if no monitor
at 50% or more shows a part of the window.

## Outline of the other monitors

<!-- settings: output.outline -->

The outline on the canvas around what another monitor shows.

In `[output.outline]`:

### `color`

Default: `"#77767b"`

### `thickness`

Default: `1`

In pixels. 0 is no line.

### `opacity`

Default: `1.0`

From 0.0 to 1.0.

<!-- /settings -->

A pointer on another monitor also shows here when both look at the same place, see
[`inactive_opacity`](input.md#inactive_opacity).

## Edges between monitors

A window dragged across the edge to another monitor goes there. If the pointer stops just before
that edge, the [view moves](navigation.md#edge-panning) instead.
[`latency_ms`](navigation.md#latency_ms) is the time until it does.
