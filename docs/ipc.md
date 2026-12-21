# IPC

driftwm exposes a small IPC over a Unix domain socket so external tools and
scripts can query and control the running compositor. The `driftwm msg`
subcommand is the built-in client; the wire protocol is plain line-delimited
JSON, so any language can speak it directly.

## `driftwm msg`

Run `driftwm msg <command>` from inside a driftwm session. The commands —
`camera`, `zoom`, `focus`, `move`, `resize`, `opacity`, `pin`, `close`,
`suspend`, `relaunch`, `relaunch-command`, `layout`, `cursor`, `action`,
`bookmark`, `screenshot`, `state`, `bindings`, `subscribe`, and
`debug-counters` — with their arguments, flags, and JSON reply shapes are
documented in the generated [CLI reference](cli.md);
`driftwm msg <command> --help` prints the same for one command. The conventions
they share follow below.

`camera`, `zoom`, `focus`, `move`, `resize`, `opacity`, `pin`, `bookmark`, and
`relaunch-command` read when given no arguments and write when given arguments.
The others don't follow that rule: `action` requires its arguments,
`close`/`suspend`/`relaunch` act on the focused window when given no selector,
and `layout`, `cursor`, `screenshot`, `state`, `bindings`, `subscribe`, and
`debug-counters` need no arguments at all. Given no selector, `relaunch-command`
targets not the focused window but the window it is run from, the one whose
client process is an ancestor of the caller (see
[Relaunch commands](session.md#relaunch-commands)). A command that fails (bad
value, no focused window, no match) prints an error to stderr and exits
non-zero, so scripts can branch on it.
`focus`, `suspend`, `pin on`, a `move` (read or write), a `resize` that reads,
and an `opacity` that writes also fail on a window that is not on screen yet,
and `state` lists a window only once it is on screen, so a script that launches
an app and then acts on its window should retry until the window appears.

Add `--json` to print the raw JSON reply. The default output is a human-readable
rendering for a terminal, not a stable format — parse `--json`, or the
[state file](#state-file), in scripts. The canvas is in `msg state` and its
events, not in the state file.

### Coordinates

Window and camera positions use the same convention as
[window rules](window-rules.md) and the [state file](#state-file): a **center**
point, with **Y pointing up**. `move 0 0` centers the focused window on the
origin, `camera 0 0` centers the viewport there, and positive `y` is above.
Pinned and fullscreen windows live in screen space, not on the canvas, so `move`
refuses to reposition them. `resize` refuses a fullscreen window and resizes a
pinned one from its top-left corner, which stays put on screen. Reading either
still works.

On a canvas with a fixed [`[canvas] size`](config.md#canvas), `move` keeps the
window's frame inside the border and `resize` stops each edge there; both reply
with what was applied, which can differ from what was asked for. A window
already outside moves inward, never farther out, and a `widget = true` widget
goes exactly where `move` says. `camera` is navigation: it lands where asked,
inside the canvas or not.

`pin` moves a window between the two spaces without moving it visually. Like
`move`, it refuses a fullscreen window, whose pin reads `false` until fullscreen
ends; the `toggle-pin-to-screen` action leaves fullscreen first instead.

Widgets are the mirror image: they hold a canvas position, so `move`
repositions any widget. A `widget = true` one ignores drags, gestures and
nudges, so `move` is the only way to reposition it, and `resize` still refuses
it. A `widget = "movable"` one takes `resize` and hand drags as well. Either
way the move lasts only for the session — widgets never enter the session store.

`camera` and `zoom` take the opposite policy. A fullscreen window parks the
viewport, so **setting** either one exits fullscreen first and then applies,
rather than refusing. The practical consequence: a script that polls `camera` and
writes the value back — a follow-the-focus panner, say — will drop a user out of
a fullscreen video the first time it writes. Reading is always safe; `camera` and
`zoom` with no argument never disturb fullscreen.

`cursor` and `screenshot region --from-screen` use a third space, the global
output layout: the one outputs advertise their positions in and slurp prints, in
logical pixels from the layout's origin with Y pointing down. `cursor` also
names the output the pointer is on, and its position and output read the same
on the lock screen. Its `--json` reply adds `canvas`, the pointer's point on the
canvas, Y-up like the positions above: `camera` takes it as is, `move` once
rounded to whole numbers. The lock screen covers the canvas, so `canvas` is
left out while the session is locked.

### Sizes and the visual frame

Every size and position here describes the window's **visual frame**: the
client's content plus the compositor-drawn title bar and border, if it has them.
So a grid laid out from `state` sizes tiles exactly, whether the windows are
server-decorated, client-decorated or bare — no script has to know which, and
none could find out anyway.

Two consequences worth knowing:

- A client's own minimum and maximum sizes describe its *content*, so a `resize`
  clamped by them comes back as that clamped content plus the chrome. Ask a
  server-decorated window for a frame smaller than its title bar and you get the
  smallest frame it can have.
- `screenshot --window` still captures the drop shadow as well, so its pixel
  dimensions stay larger than the `resize` reply by the shadow radius.

A fullscreen window has no chrome — the compositor suppresses it — so its frame
is exactly its content.

A request is clamped to the client's declared minimum and maximum, and the reply
echoes what was configured — not what the client went on to commit, which is why
the reply is a request rather than a fact (see [Responses](#responses)). Read it
back with a bare `resize` once the window has settled to see what it actually
has. The window keeps its visual center, computed from the size being requested:
a client that only accepts whole character cells therefore lands up to half its
rounding off center. That error stays bounded — repeating a request changes
nothing, and the next one re-derives from the size last asked for.
`preserve_aspect_ratio` does not apply — it governs interactive resizes only.

`resize` is refused while a window is under an interactive move or resize, since
the live grab recomputes its rect on every motion tick and would erase the
result — and for the frame after a drag ends, until the client commits the size
it was dragged to.

One case discards the centering: if a client commits a size *larger* than the one
it was asked for and that footprint collides with a snapped neighbour, the
compositor relocates **the grown window itself** (not the neighbour) beside its
cluster, and pans the camera after it when it is focused and no longer fully
visible.

Stand-ins have no client to declare limits, so `resize` clamps them to a fixed
120x120 floor instead — a floor on the visible stand-in, which is what the
`120x120` reply describes. Every stand-in wears a title bar, so `resize --id
<stand-in> 800 600` leaves a stand-in exactly 800x600 on screen and brings the
app back at that footprint on `relaunch`.

### Suspended windows

A [suspended window](session.md) — the compositor-drawn stand-in left behind by
`suspend-window` or `suspend_on_close` — appears in the `windows` inventory with
its own `id` and `suspended: true`. `focus`, `move`, `resize`,
`relaunch-command`, and `close` (which dismisses the stand-in rather than asking
a nonexistent client to close) take that id like any window's;
`suspend <selector>` turns a live window into a stand-in without focusing it
first (a window driftwm cannot relaunch is closed instead), and
`relaunch <selector>` starts its app again.

When a live client and a stand-in share an `app_id`, an app_id selector resolves
to the **live client** — target the stand-in by its `id`. `relaunch` is the
exception: it only ever acts on stand-ins, so an app_id selector there resolves
straight to the matching one.

Between a `relaunch` and the new window's first *sized* commit (when it takes
over the stand-in's slot), a snapshot lists both entries — count windows by
`id`, not `app_id`.

### Screenshots

`screenshot` re-renders the canvas rather than copying the framebuffer, so it
reaches off-screen content; its four targets, flags, and caveats are in the
[CLI reference](cli.md#driftwm-msg-screenshot) and their wire forms in
[Requests](#requests). Beyond a sized canvas every target but `window` is
black, as on screen, while `[canvas] void` is on; the line along the border is
never captured.

### Subscribing to changes

`subscribe` turns the connection into a live feed instead of polling: one event
per change (per rendered frame while something animates), each a whole-state
snapshot rather than a granular event type (window-opened, focus-changed, …) —
diff consecutive snapshots if you need the delta. Nothing is pushed while
nothing changes. Mechanics are in the
[CLI reference](cli.md#driftwm-msg-subscribe); the wire-level event shape is
under [Events](#events) below.

A one-liner that prints the focused window's `app_id` whenever anything changes:

```bash
driftwm msg --json subscribe \
  | jq --unbuffered -r '.State.windows[] | select(.is_focused) | .app_id'
```

### Debug counters

`debug-counters` reports the sizes of the compositor's internal per-window,
per-surface, per-client, and per-output collections, plus the number of outputs
showing a client buffer directly; its keys are **unstable** internal field
names. See the [CLI reference](cli.md#driftwm-msg-debug-counters).

## Wire protocol

The socket path is `$XDG_RUNTIME_DIR/driftwm/ipc-<WAYLAND_DISPLAY>.sock`
(permissions `0600`). The name is derived from the compositor's `WAYLAND_DISPLAY`,
so each instance owns a distinct socket and a client launched inside a session
automatically targets that session. Set `DRIFTWM_SOCKET` to point a client at an
explicit path.

> [!WARNING]
> The socket is a full control surface, not a read-only one: `action` can run
> `exec`/`spawn`, `quit`, and `reload-config`, `relaunch` launches a suspended
> window's app, and `relaunch-command` chooses the command it launches. It is
> `0600` for that reason — don't loosen the permissions or bridge it over a
> network.

The protocol is one JSON **request** per line, answered by one JSON **reply**
per line. A single connection may carry several requests; the connection stays
open until the client closes it.

A reply is `{"Ok": <response>}` on success or `{"Err": "message"}` on failure.

A window can be targeted by a **selector**: a JSON number is its stable `id`
(from `state`), a JSON string is a case-insensitive `app_id` substring.

### Requests

| Request           | JSON to send                                                                        |
| ----------------- | ----------------------------------------------------------------------------------- |
| get / set camera  | `{"Camera":null}` / `{"Camera":[500,300]}`                                          |
| get / set zoom    | `{"Zoom":null}` / `{"Zoom":0.5}`                                                    |
| get / set focus   | `{"Focus":null}` / `{"Focus":"alacritty"}` / `{"Focus":5}`                          |
| get / set move    | `{"Move":{}}` / `{"Move":{"window":5,"to":[100,200]}}` (both optional)              |
| get / set resize  | `{"Resize":{}}` / `{"Resize":{"window":5,"to":[800,600]}}` (both optional)          |
| get / set opacity | `{"Opacity":{}}` / `{"Opacity":{"window":5,"value":0.5}}` (both optional)           |
| get / set pin     | `{"Pin":{}}` / `{"Pin":{"window":5,"value":true}}` (both optional)                  |
| close             | `{"Close":null}` / `{"Close":5}` / `{"Close":"alacritty"}`                          |
| suspend           | `{"Suspend":null}` / `{"Suspend":5}` / `{"Suspend":"alacritty"}`                    |
| relaunch          | `{"Relaunch":null}` / `{"Relaunch":5}` / `{"Relaunch":"alacritty"}`                 |
| relaunch-command  | `{"RelaunchCommand":{"pids":[4242,4200]}}` (get) / `{"RelaunchCommand":{"window":5,"command":["kitty","claude"],"label":"notes"}}` (set) / `{"RelaunchCommand":{"window":5,"clear":true}}` (clear); all fields optional, `label` needs `command`, and `pids` (the caller's ancestors, nearest first) pick the target when `window` is absent |
| layout            | `{"Layout":{"short":false}}`                                                        |
| cursor            | `"Cursor"`                                                                          |
| run action        | `{"Action":"switch-layout next"}`                                                   |
| bookmark          | `{"Bookmark":{}}` (list) / `{"Bookmark":{"name":"home"}}` (get) / `{"Bookmark":{"name":"home","to":[0,0]}}` (set) / `{"Bookmark":{"name":"home","delete":true}}` (delete) |
| screenshot        | `{"Screenshot":{"target":"Viewport","scale":1.0,"path":"/abs/shot.png"}}` (all three fields required; `path` must be absolute) |
| screenshot target | `"Viewport"` / `"All"` / `{"Window":{}}` / `{"Window":{"window":5}}` (selector optional) / `{"Region":{"x":0,"y":0,"w":640,"h":480,"from_screen":false}}` (all five required) |
| state             | `"State"`                                                                           |
| bindings          | `"Bindings"`                                                                        |
| subscribe         | `"Subscribe"`                                                                       |
| debug counters    | `"DebugCounters"` (reply keys are unstable — see [Debug counters](#debug-counters)) |

### Responses

```json
{"Ok":{"Camera":{"x":500.0,"y":300.0}}}
{"Ok":{"Zoom":0.5}}
{"Ok":{"Layout":"English (US)"}}    // or "us" for {"Layout":{"short":true}}
{"Ok":{"Cursor":{"x":2600.5,"y":12.0,"output":"DP-1","canvas":{"x":-40.5,"y":310.0}}}}   // x, y: global output layout, Y-down; canvas: Y-up, absent while locked
{"Ok":{"Focused":{"id":5,"app_id":"alacritty"}}}   // or {"Ok":{"Focused":null}}
{"Ok":{"Position":{"x":100,"y":200}}}
{"Ok":{"Size":{"width":800,"height":600}}}
{"Ok":{"Opacity":0.85}}
{"Ok":{"Pin":true}}
{"Ok":{"RelaunchCommand":{"command":["kitty","claude"],"label":"notes"}}}   // relaunch-command get; label null when unset, {"RelaunchCommand":null} with no command
{"Ok":{"Bookmark":{"x":500.0,"y":300.0}}}   // bookmark get / set (Y-up)
{"Ok":{"Bookmarks":{"home":[0.0,0.0]}}}     // bookmark list (sorted by name)
{"Ok":{"Screenshot":{"path":"/abs/shot.png","width":1920,"height":1080}}}
{"Ok":"Ok"}                          // action / close / suspend / relaunch / relaunch-command set, clear / bookmark delete
{"Ok":{"DebugCounters":{"decorations":2,"stage_entries":2}}}   // abridged
{"Ok":{"State":{"camera":[-960.0,-600.0],"zoom":1.0,
  "canvas":{"mode":"Fixed","position":[0,0],"size":[4000,3000]},
  "layout":"English (US)","layout_short":"us","caps_lock":false,"num_lock":true,"windows":[
  {"id":3,"app_id":"foot","title":"~","position":[0,0],"size":[800,480],
   "is_focused":true,"is_widget":false,"suspended":false,"mode":"Normal","pid":4242}
]}}}
{"Ok":{"Bindings":{"mod_key":"super",
  "keys":[{"trigger":"super+Return","action":"exec-terminal"}],"taps":[],
  "mouse":[{"trigger":"alt+left","context":"on-window","action":"move-window"}],
  "gestures":[{"trigger":"3-finger-swipe","action":"pan-viewport"}],
  "touch":[{"trigger":"1-finger-swipe","context":"on-canvas","action":"pan-viewport"}]}}}   // abridged
{"Err":"no focused window"}
```

`Size` is the one reply here that echoes a *request* rather than compositor
state: on a set it reports the clamped size the client was asked for, which the
client is free not to commit. Read it back with a bare `{"Resize":{}}` to see
what the window actually has. `Zoom` likewise echoes the clamped target the view
animates to, not the zoom it has reached. Every other setter (`Camera`,
`Position`, `Opacity`, `Pin`) echoes state the compositor owns outright. On a
canvas with a fixed size, `Position` and `Size` can differ from the request:
the window's frame stops at the border.

`canvas` is the configured [`[canvas] size`](config.md#canvas): `mode` is
`"Infinite"`, `"Fixed"` or `"Windows"`. A fixed canvas, and the box round the
windows and the anchors, also carry `position` (the center, Y-up) and `size`,
in the same convention as a window's; an infinite canvas has neither. A
compositor older than this key omits it — treat missing as `"Infinite"`.

The `windows` array is the same shape driftwm writes to its [state file](#state-file),
focused window first — but only while something is focused; with nothing focused
no entry is promoted, so filter on `is_focused` instead of indexing `windows[0]`.
Each entry's `id` is a stable per-session window handle — pass it back as a
selector to `focus`, `move`, `resize`, `opacity`, `pin`, `close`, `suspend`,
`relaunch`, `relaunch-command`, or `screenshot window`. A window whose client
sets no `app_id` is listed with an empty `app_id` and is selectable by `id`
only. `suspended` marks a
compositor-drawn stand-in rather than a live client — see
[Suspended windows](#suspended-windows).
`mode` is `"Normal"`, `"Fit"` (`maximize-window` or `maximize-window-snapped`), or
`"Fill"` (`fill-window`); it's the compositor's own record, so it tells fit from
a fill that grew to the same rect and doesn't flicker during a configure
round-trip the way a geometric guess does. A compositor older than this field
omits it — treat missing as `"Normal"`.
`pid` is the ID of the process that opened the window's Wayland connection, read
from the socket's credentials, so a tool can find the windows a process owns and
raise one by `id`. It belongs to the connection, not the window: every window of
a single-process app (a terminal server, say) shares one, every X11 window
reports xwayland-satellite's, and a client reached through a proxy such as
waypipe reports the proxy's. A sandboxed app connecting through a security
context (Flatpak) reports its own process, numbered as seen from outside the
sandbox. A stand-in, which has no client, has no `pid`, and neither has a window
whose client has just exited; a compositor older than this field omits it too.
The reply also carries `layout` (full XKB name) and `layout_short` (the
configured code for the active group); `caps_lock` and `num_lock` (whether each
lock is on); `fullscreen` and `pinned` (screen-space
windows, each carrying an `id` and `pid` too — a `pinned` entry's
`position`/`size` are in rule coordinates, output-relative, so they paste
straight into a `pinned_to_screen` rule); `layers` (namespaces of screen-space
layer-shell surfaces); `canvas_layers` (canvas-positioned layers with
rule-coordinate position and size); and `outputs` (per-output `name`, viewport
`camera` (center, Y-up), `zoom`, logical `size`, `active` flag, and
`active_bookmark`).

`active_bookmark` (top-level) is the focused output's active bookmark — the
bookmark nearest the viewport's usable center among those currently visible, or
`null` when none is in view. Each `outputs` entry carries its own
`active_bookmark` for that output's viewport. This is the same value the
`ext-workspace-v1` protocol marks `active`, so a bar can highlight the current
bookmark.

### Events

A `subscribe` connection doesn't get `Ok`/`Err` replies after the initial ack;
it gets one-way **event** lines:

```json
{"State":{"camera":[-960.0,-600.0],"zoom":1.0,"canvas":{"mode":"Infinite"},"layout":"English (US)","layout_short":"us","caps_lock":false,"num_lock":true,"windows":[...],"outputs":[...]}}
```

The `State` payload is identical to the `state` reply's, `canvas` included, so
anything that reads one reads the other.

### Talking to the socket directly

```bash
SOCK="$XDG_RUNTIME_DIR/driftwm/ipc-$WAYLAND_DISPLAY.sock"

echo '"State"'            | socat -t1 - UNIX-CONNECT:"$SOCK"
echo '{"Camera":[500,300]}' | socat -t1 - UNIX-CONNECT:"$SOCK"
```

## State file

For read-only polling (status bars, scripts), driftwm also writes a throttled
(~10 Hz) snapshot to `$XDG_RUNTIME_DIR/driftwm/state` — one `key=value` per
line. Reading that file avoids a socket round-trip when you only need to
observe; when you'd rather be pushed than poll, use
[`subscribe`](#subscribing-to-changes) instead. A nested instance does not
write the file; tools inside it use `msg state` or `msg subscribe`.

| Key                                             | Value                                                          |
| ----------------------------------------------- | -------------------------------------------------------------- |
| `x`, `y`, `zoom`                                | The focused output's viewport                                  |
| `layout`, `layout_short`                        | Full XKB name, and the configured code for the active group    |
| `caps_lock`, `num_lock`                         | `on` or `off`                                                  |
| `saved_x`, `saved_y`, `saved_zoom`              | The stored home-return viewport, when there is one             |
| `windows`                                       | JSON array, entries shaped like `state`'s                      |
| `layers`                                        | Comma-separated layer-shell namespaces                         |
| `canvas_layers`                                 | JSON array of canvas-positioned layers                         |
| `outputs.<name>.camera_x`, `.camera_y`, `.zoom` | That output's viewport                                         |
| `outputs.<name>.fullscreen`                     | JSON object: `id`, `app_id`, `title`, `pid`                    |
| `outputs.<name>.pinned`                         | JSON array: `id`, `app_id`, `title`, `position`, `size`, `pid` |

A key with nothing to report is omitted, not written empty: no windows means no
`windows=` line at all, no layer surfaces no `layers=` line, and an output with
nothing fullscreen or pinned gets neither of its screen-space lines. Only `x`,
`y`, `zoom`, `layout`, `layout_short`, `caps_lock`, `num_lock`, and the
per-output camera lines are always present.

Every published coordinate is a **center** with **Y-up**, matching `state` and
window rules. `x=`/`y=`/`zoom=` are the focused output's viewport, and each
output also reports its own under `outputs.<name>.camera_x`,
`outputs.<name>.camera_y`, and `outputs.<name>.zoom` — the same convention as
the `state` reply's per-output `camera` and `zoom`, rounded for the file.

`layers=` namespaces are the `app_id` a window rule matches a layer surface by.
A `canvas_layers` entry's `position` is derived from the surface's current size,
so it can drift from the rule that placed it if the surface resized after
mapping. Its `size` is a visual frame like every other, but a layer never wears a
title bar and its border is opt-in per rule, so unless a rule sets `border_width`
it is just the surface's own extent.
