# IPC

<!-- description: Read and control a running driftwm from scripts with driftwm msg. -->

Scripts and other programs can read and control a running driftwm, with `driftwm msg` on
the command line or with [JSON over a socket](ipc-protocol.md) from any language.

```bash
driftwm msg state                        # windows, views, layouts
driftwm msg focus firefox                # go to a window
driftwm msg move 0 0                     # the focused window to the middle of the canvas
driftwm msg action zoom-to-fit           # any action that a key can have
```

[CLI](cli.md) has every command with its arguments and replies, and so does
`driftwm msg <command> --help`.

## In a script

Use `--json` and read that. The plain output is for people and can change. This prints the
`app_id` of the focused window each time something changes:

```bash
driftwm msg --json subscribe \
  | jq --unbuffered -r '.State.windows[] | select(.is_focused) | .app_id'
```

A command that fails ends with an exit code other than 0, for example for a wrong value or when
no window matches. The message goes to stderr, and with `--json` it is
`{"Err": "..."}` on stdout. Only errors from before a reply, such as no socket, still go to
stderr.

A window that isn't on the screen yet can't be used: `focus`, `suspend`, `pin on`,
`click-through on` and `move` fail, and so do `resize` when it reads and `opacity` when it writes.
`state` lists a window as soon as it is on the screen. So a script that starts an app tries again
until the window is in the list.

## Choosing the window

`--id <n>` takes the `id` from `state`, which stays the same while driftwm runs. Most commands
also take a part of the `app_id`, in upper or lower case. That skips widgets and prefers a
window to a [stand-in](suspend.md). With several matches it takes the lowest one in the
stacking order, so use the `id` to be sure.

- `move`, `resize`, `opacity`, `pin` and `click-through` take only `--id`.
- Without a choice, a command is for the focused window.
- `relaunch-command` without a choice is for the window it runs in, see
  [Relaunch commands](suspend.md#relaunch-commands).

## Reading and writing

`camera`, `zoom`, `focus`, `move`, `resize`, `opacity`, `pin`, `click-through`, `bookmark` and
`relaunch-command` read without a value and write with one. So `driftwm msg move --id 5` prints
the place of a window, and `driftwm msg move --id 5 100 200` changes it.

## Coordinates

Places are in canvas pixels with y up, and a window's place is its middle, as in
[window rules](rules-placement.md#position-and-size). `move 0 0` puts the window in the middle
of the canvas, and `camera 0 0` moves the view there.

`cursor` and `screenshot region --from-screen` use the layout of the monitors instead: pixels
after the scale, with y down, as `slurp` prints them. `cursor` also
names the monitor, and with `--json` it adds `canvas`, the point of the canvas below the pointer.
`camera` takes that as it is, and `move` after rounding to whole numbers. While the screen is
locked, `canvas` is missing.

## Sizes

A size is the whole window, with the title bar and border if driftwm draws them. So windows laid
out with these numbers fit together exactly, whoever draws the title bar. A fullscreen window has
neither.

- An app has a smallest and largest size for its content. `resize` stays inside these, and
  replies with the size it asked the app for, title bar and border included. The app can still
  take another one: read it with `resize` without a size, after the window has changed.
- The middle of the window stays where it is. An app that only takes whole letters, such as a
  terminal, can be off by half a letter. That doesn't grow when the command runs again.
- A window [pinned to an edge or a corner](rules-placement.md#pinning-to-the-screen) keeps its gap to
  it instead, and any other pinned window its top left corner.
- If the app makes the window larger than asked, and it would cover a neighbor it is snapped to,
  the window moves beside its group. If it has the focus and goes partly off the screen, the view
  follows.
- `resize` fails during a drag of that window, and after it until the app has the new size.
- `preserve_aspect_ratio` from a window rule doesn't count.
- A stand-in can be as small as 120 by 120. The app comes back with the size of the stand-in.
- `screenshot window` includes the shadow, so the picture is larger than the window.

## What some windows refuse

| Window | What happens |
| --- | --- |
| Pinned | `move` only reads. `pin off` puts it back on the canvas where it is on the screen |
| Fullscreen | `move`, `resize` and `pin` only read, and the pin is `false`. The action `toggle-pin-to-screen` ends fullscreen first. `click-through on` fails |
| Widget with `true` | `move` works, also past the border of the canvas. `resize` and `suspend` fail, `resize` also when it is pinned |
| Widget with `"movable"` | `move` and `resize` work. `suspend` fails |
| Dialog, or a window with a dialog that blocks it | `suspend` fails |

The place that a widget got from `move` isn't saved with the session.

**Setting `camera` or `zoom` ends fullscreen.** A script that reads the view and writes it back
throws people out of a fullscreen video. Reading never does.

On a canvas with a fixed size, such as [`size = [6000, 4000]`](canvas.md#a-canvas-with-a-border),
`move` and `resize` keep the window inside and reply with what they did. A window that is outside
only moves inward. `camera` goes where it is told, also outside.

## Stand-ins

A [stand-in](suspend.md) is in the list `windows` with `suspended: true` and an `id` of its
own.

- `focus`, `move`, `resize`, `relaunch-command` and `screenshot window` work as for a window. With
  several monitors, `focus` moves the view of the one with the pointer.
- `close` removes it.
- `pin`, `click-through`, `opacity` and `suspend` fail.
- `relaunch` starts its app again. Its `app_id` finds only stand-ins.
- `suspend` turns a window into a stand-in. The window doesn't need the focus. One that driftwm
  can't start again is closed.

The window that comes back has the `id` of the stand-in. A splash screen that opens first is in
the list beside it, so count windows by `id` and not by `app_id`.

## Screenshots

`screenshot` takes the view, a window, all windows or a region, also what is off the screen. See
[Screenshots of the canvas](screenshots.md#screenshots-of-the-canvas) and
[CLI](cli.md#driftwm-msg-screenshot).

## Subscribing to changes

`driftwm msg --json subscribe` prints a line with the current state, then one when it changes, at most
one per drawn frame. Each line is the whole state, not "this window opened". Compare two lines to see
what changed. The [JSON of a line](ipc-protocol.md#events) is the same as that of `state`.

## Debug counters

`debug-counters` prints the sizes of driftwm's internal lists, and how many monitors show an app's
picture directly. It is for finding leaks. The names can change at any time.
