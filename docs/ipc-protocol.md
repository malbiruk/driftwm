# IPC protocol

<!-- description: The JSON requests, replies and events on the socket of driftwm, and its state file for panels. -->

The socket behind [`driftwm msg`](ipc.md), for programs that talk to driftwm without it, and the
state file for panels.

## The socket

It is `$XDG_RUNTIME_DIR/driftwm/ipc-<WAYLAND_DISPLAY>.sock`. Every running driftwm has its own, and
a program inside a session finds that session's. `DRIFTWM_SOCKET` names another socket for
`driftwm msg` to connect to. driftwm itself always listens on the path above.

> [!WARNING]
> Whoever can write to the socket controls the session: `action` starts any command with `exec`
> and `spawn`, or quits, and `relaunch-command` with `relaunch` starts one too. Only the user can open it (mode `0600`). Don't change that, and don't
> pass it over a network.

Send one JSON request per line. Each gets one line back: `{"Ok": <response>}`, or
`{"Err": "message"}`, also for a line that isn't a request. The connection stays open for more until the client closes it.

```bash
SOCK="$XDG_RUNTIME_DIR/driftwm/ipc-$WAYLAND_DISPLAY.sock"

echo '"State"'            | socat -t1 - UNIX-CONNECT:"$SOCK"
echo '{"Camera":[500,300]}' | socat -t1 - UNIX-CONNECT:"$SOCK"
```

## Requests

A window is its `id` as a number, or a part of its `app_id` as a string, see
[Choosing the window](ipc.md#choosing-the-window).

| Request           | JSON to send                                                                        |
| ----------------- | ----------------------------------------------------------------------------------- |
| get / set camera  | `{"Camera":null}` / `{"Camera":[500,300]}`                                          |
| get / set zoom    | `{"Zoom":null}` / `{"Zoom":0.5}`                                                    |
| get / set focus   | `{"Focus":null}` / `{"Focus":"alacritty"}` / `{"Focus":5}`                          |
| get / set move    | `{"Move":{}}` / `{"Move":{"window":5,"to":[100,200]}}` (both optional)              |
| get / set resize  | `{"Resize":{}}` / `{"Resize":{"window":5,"to":[800,600]}}` (both optional)          |
| get / set opacity | `{"Opacity":{}}` / `{"Opacity":{"window":5,"value":0.5}}` (both optional)           |
| get / set pin     | `{"Pin":{}}` / `{"Pin":{"window":5,"value":true}}` (both optional)                  |
| get / set click-through | `{"ClickThrough":{}}` / `{"ClickThrough":{"window":5,"value":true}}` (both optional) |
| close             | `{"Close":null}` / `{"Close":5}` / `{"Close":"alacritty"}`                          |
| suspend           | `{"Suspend":null}` / `{"Suspend":5}` / `{"Suspend":"alacritty"}`                    |
| relaunch          | `{"Relaunch":null}` / `{"Relaunch":5}` / `{"Relaunch":"alacritty"}`                 |
| relaunch-command  | `{"RelaunchCommand":{"pids":[4242,4200]}}` (get) / `{"RelaunchCommand":{"window":5,"command":["kitty","claude"],"label":"notes"}}` (set) / `{"RelaunchCommand":{"window":5,"clear":true}}` (clear); all fields optional, `label` needs `command`, and `pids` (the caller's ancestors, nearest first) pick the target when `window` is absent. With no `window`, send `pids`; without either the request fails |
| layout            | `{"Layout":{"short":false}}`                                                        |
| cursor            | `"Cursor"`                                                                          |
| run action        | `{"Action":"switch-layout next"}`                                                   |
| bookmark          | `{"Bookmark":{}}` (list) / `{"Bookmark":{"name":"mail"}}` (get) / `{"Bookmark":{"name":"mail","to":[500,300]}}` (set) / `{"Bookmark":{"name":"mail","delete":true}}` (delete) |
| screenshot        | `{"Screenshot":{"target":"Viewport","scale":1.0,"path":"/abs/shot.png"}}` (all three fields required; `path` must be absolute) |
| screenshot target | `"Viewport"` / `"All"` / `{"Window":{}}` / `{"Window":{"window":5}}` (selector optional) / `{"Region":{"x":0,"y":0,"w":640,"h":480,"from_screen":false}}` (all five required) |
| state             | `"State"`                                                                           |
| bindings          | `"Bindings"`                                                                        |
| subscribe         | `"Subscribe"`                                                                       |
| debug counters    | `"DebugCounters"` (reply keys are unstable; see [Debug counters](ipc.md#debug-counters))  |

Limits, beyond which the reply is an `Err`:

- Coordinates in `Move`, `Region`, `Camera` and `Bookmark`: about ±9e15. In `Region` with
  `from_screen` they are screen coordinates, within ±2147483647, and the canvas point they land
  on has to be within the limit above too.
- Sizes in `Resize` and `Region`: 1 to 32767.
- `Move.to`, `Resize.to` and the numbers of `Region`: whole numbers.
- `Zoom`: above 0.
- `Screenshot`: a `scale` above 0, and a picture of up to 16384 pixels on each side. A view that is
  zoomed far out can be larger.
- Bookmarks: 256, with names of up to 256 bytes.
- `Layout`: needs `short`, so `{"Layout":{}}` is wrong.

driftwm closes a connection that sends a line of over 1 MiB. It also closes one when it can't send
more of a waiting reply within a second, because the client reads too slowly or not at all. It takes
up to 1024 connections.

## Responses

```json
{"Ok":{"Camera":{"x":500.0,"y":300.0}}}
{"Ok":{"Zoom":0.5}}
{"Ok":{"Layout":"English (US)"}}    // or "us" for {"Layout":{"short":true}}
{"Ok":{"Cursor":{"x":2600.5,"y":12.0,"output":"DP-1","canvas":{"x":-40.5,"y":310.0}}}}   // x, y: global output layout, Y-down; canvas: Y-up, absent while locked
{"Ok":{"Focused":{"id":5,"app_id":"alacritty"}}}   // or {"Ok":{"Focused":null}}; app_id is null when the window has none
{"Ok":{"Position":{"x":100,"y":200}}}
{"Ok":{"Size":{"width":800,"height":600}}}
{"Ok":{"Opacity":0.85}}
{"Ok":{"Pin":true}}
{"Ok":{"ClickThrough":true}}
{"Ok":{"RelaunchCommand":{"command":["kitty","claude"],"label":"notes"}}}   // relaunch-command get; label null when unset, {"RelaunchCommand":null} with no command
{"Ok":{"Bookmark":{"x":500.0,"y":300.0}}}   // bookmark get / set (Y-up)
{"Ok":{"Bookmarks":{"mail":[500.0,300.0]}}}     // bookmark list (sorted by name)
{"Ok":{"Screenshot":{"path":"/abs/shot.png","width":1920,"height":1080}}}
{"Ok":"Ok"}                          // action / close / suspend / relaunch / relaunch-command set, clear / bookmark delete / subscribe (the ack)
{"Ok":{"DebugCounters":{"decorations":2,"stage_entries":2}}}   // abridged
{"Ok":{"State":{"camera":[-960.0,-600.0],"zoom":1.0,
  "canvas":{"mode":"Fixed","position":[0,0],"size":[4000,3000]},
  "layout":"English (US)","layout_short":"us","caps_lock":false,"num_lock":true,"windows":[
  {"id":3,"app_id":"foot","title":"~","position":[0,0],"size":[800,480],
   "is_focused":true,"is_widget":false,"suspended":false,"mode":"Normal",
   "click_through":false,"pid":4242}
]}}}   // abridged
{"Ok":{"Bindings":{"mod_key":"super",
  "keys":[{"trigger":"super+Return","action":"exec-terminal"}],"taps":[],
  "mouse":[{"trigger":"alt+left","context":"on-window","action":"move-window"}],
  "gestures":[{"trigger":"3-finger-swipe","action":"pan-viewport"}],
  "touch":[{"trigger":"1-finger-swipe","context":"on-canvas","action":"pan-viewport"}]}}}   // abridged
{"Err":"no focused window"}
```

In `Bindings`, `taps` are the bindings of a modifier alone, such as a tap on `Mod`. An entry
without `context` counts everywhere.

Three replies are a target and not what is there already:

- `Size` after a change is the size that the app was asked for. The app can take another one, and
  `{"Resize":{}}` reads what it has.
- `Zoom` and `Camera` are where the view flies to.

### The state

`windows` has the windows on the canvas, from the lowest to the topmost, but the focused one
first. Without a focused window none is moved to the front, so look at `is_focused`. Pinned and
fullscreen windows are in `pinned` and `fullscreen` only. While one of them has the focus, no entry
in `windows` has it, and the `Focus` request tells which one does.

| In `windows` | What it is |
| --- | --- |
| `id` | number of the window. It stays the same when the window is suspended and started again |
| `app_id` | empty if the app sets none. Such a window can only be chosen by `id` |
| `title`, `position`, `size` | the middle and the size of the whole window |
| `is_focused`, `is_widget` | true or false |
| `suspended` | true for a [stand-in](suspend.md) |
| `mode` | `"Normal"`, `"Fit"` for a maximized window, `"Fill"` for a filled one. If it is missing, `"Normal"` |
| `click_through` | true for a window that [lets clicks through](windows.md#letting-clicks-through) |
| `capture` | false for a window that a rule [hides from captures](screenshots.md#hiding-a-window), otherwise missing |
| `pid` | process that opened the window's connection, to find the windows of a program. See below |

| Beside `windows` | What it is |
| --- | --- |
| `camera`, `zoom` | the view of the monitor with the pointer. `camera` is its middle, with y up |
| `canvas` | the [canvas size](canvas.md#size): `mode` is `"Infinite"`, `"Fixed"` or `"Windows"`, and the last two have the middle as `position` and the `size`. If it is missing, `"Infinite"` |
| `layout`, `layout_short` | keyboard layout, such as "English (US)" and "us" |
| `caps_lock`, `num_lock` | true when on |
| `fullscreen`, `pinned` | each with `id`, `output`, `app_id`, `title`, `capture` and `pid`. A pinned one also has `click_through`, and `position` and `size` as a [window rule](rules-placement.md#pinning-to-the-screen) takes them. `position` counts from `edge`, the part of the monitor it is pinned to: `"top-left"`, `"top"`, `"top-right"`, `"left"`, `"right"`, `"bottom-left"`, `"bottom"` or `"bottom-right"`. If it is missing, from the middle |
| `layers` | namespaces of panels and other layer surfaces on the screen |
| `uncaptured_layers` | those of `layers` that a rule hides from captures. If it is missing, none |
| `canvas_layers` | layer surfaces on the canvas, with their namespace as `app_id`, `position`, `size` and `capture` |
| `outputs` | for each monitor `name`, `camera`, `zoom`, `size` in pixels after the scale, `active` for the one with the pointer, and `active_bookmark` |
| `active_bookmark` | of the bookmarks in view, the one nearest to the middle, or `null`. `ext-workspace-v1` marks the same one |

`pid` belongs to the connection, not to the window:

- All windows of one process, such as a terminal server, have the same.
- X11 windows have the one of `xwayland-satellite`.
- An app behind a proxy such as waypipe has the one of the proxy.
- A Flatpak app has its own, as it is seen from outside the sandbox.
- A stand-in has none, and neither has a window whose app has just ended.

## Events

After `"Subscribe"` and its `{"Ok":"Ok"}`, the connection gets a line with the current state, then
one when it changes, at most one per drawn frame:

```json
{"State":{"camera":[-960.0,-600.0],"zoom":1.0,"canvas":{"mode":"Infinite"},"layout":"English (US)","layout_short":"us","caps_lock":false,"num_lock":true,"windows":[...],"outputs":[...]}}   // abridged
```

It is the same as the reply to `"State"`. A client that reads too slowly misses some states and then
gets the newest one. More requests can go over the same connection. Their replies come between the
events and start with `Ok` or `Err`, the events with `State`.

## State file

For panels that only read, driftwm also writes `$XDG_RUNTIME_DIR/driftwm/state`, with one
`key=value` per line, up to about 10 times per second. A driftwm in a window on another desktop
doesn't write it.

| Key | Value |
| --- | --- |
| `x`, `y`, `zoom` | view of the monitor with the pointer |
| `layout`, `layout_short` | keyboard layout, such as "English (US)" and "us" |
| `caps_lock`, `num_lock` | `on` or `off` |
| `saved_x`, `saved_y`, `saved_zoom` | the view that `home-toggle` goes back to, if there is one |
| `windows` | JSON list, as in the state |
| `layers` | namespaces of layer surfaces, with commas. They are the `namespace` for a [layer rule](layer-rules.md) |
| `canvas_layers` | JSON list of the layer surfaces on the canvas, as in the state |
| `outputs.<name>.camera_x`, `.camera_y`, `.zoom` | view of that monitor, rounded |
| `outputs.<name>.fullscreen` | JSON with `id`, `app_id`, `title`, `capture`, `pid` |
| `outputs.<name>.pinned` | JSON list with `id`, `app_id`, `title`, `edge`, `position`, `size`, `click_through`, `capture`, `pid`, as in the state |

Positions are the middle, with y up, except beside `edge`. A key without a value is left out, so
without windows there is no line `windows=`. Always there are `x`, `y`, `zoom`, the layout, the
locks and the view of each monitor. The canvas size is only in the state, not in the file.

A new title alone doesn't write the file. For titles, use `subscribe`.

The `position` of an entry in `canvas_layers` comes from its size at that moment, so it can differ
from the window rule if the surface has changed its size.
