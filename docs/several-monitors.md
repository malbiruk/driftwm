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
- The other keys move the view of the monitor that has the pointer.

A window on the canvas shows on every monitor that looks at its place. Fullscreen and pinned
windows [belong to one monitor](windows.md#on-the-canvas-or-on-the-screen).

On the first start every monitor looks at home. After that each one
[keeps its view](session.md#view-and-bookmarks), also when it is unplugged.

Resolution, scale and position are on [Monitors](monitors.md). A
[window rule](rules-placement.md#choosing-the-monitor) opens an app fullscreen or pinned on one
of them.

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
