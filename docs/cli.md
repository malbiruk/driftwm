# CLI reference

<!-- Generated from the clap command tree — do not edit by hand.
     Regenerate with: UPDATE_CLI_DOCS=1 cargo test docs_cli_md_is_up_to_date -->

driftwm's command-line interface: the root command that starts the compositor,
and every `driftwm msg` subcommand for controlling a running one. For the raw
JSON wire protocol behind `msg`, see [ipc.md](ipc.md).

## `driftwm`

```
driftwm [OPTIONS] [COMMAND]
```

A trackpad-first infinite canvas Wayland compositor.

With no subcommand, starts the compositor, auto-detecting the backend (udev on a TTY, winit when nested). The `msg` subcommand instead talks to an already-running instance over its IPC socket.

- `--backend <udev|winit>` — Backend to use (default: udev on a TTY, winit if nested)
- `--config <PATH>` — Use an alternate config file
- `--check-config` — Validate the config and exit
- `--session-file <PATH>` — Durable session file path. Overrides the default; lets a nested winit dev session opt into session restore (it skips it otherwise)
- `-V, --version` — Print version

```bash
driftwm --backend winit --config ~/dev.toml
```

### `driftwm msg`

```
driftwm msg [OPTIONS] <COMMAND>
```

Send a command to the running compositor over its IPC socket.

Auto-targets the instance named by `WAYLAND_DISPLAY` (override with `DRIFTWM_SOCKET`).

Most window commands select their target by `app_id` substring (case-insensitive) or by `--id <n>`, the stable id `state` prints; `move`, `resize`, `opacity` and `pin` take `--id` only. With neither, a command acts on the focused window, except `relaunch-command`. Widgets match no `app_id` search — reach one by `--id`.

Add `--json` for the JSON reply, pretty-printed. A command that fails prints an error and exits non-zero, so scripts can branch on it. Without `--json` the error goes to stderr; with `--json` the `{"Err":...}` reply goes to stdout.

- `--json` — Print the JSON reply (pretty-printed)

```bash
driftwm msg state
driftwm msg --json focus --id 5
```

| Command | Description |
| --- | --- |
| [`state`](#driftwm-msg-state) | Dump camera, zoom, the canvas, and the window inventory |
| [`bindings`](#driftwm-msg-bindings) | List the effective bindings: built-in defaults merged with the config |
| [`subscribe`](#driftwm-msg-subscribe) | Stream state snapshots as they change (one JSON line per event with --json) |
| [`focus`](#driftwm-msg-focus) | Print the focused window, or focus one by `app_id` substring or `--id` |
| [`move`](#driftwm-msg-move) | Get a window's position, or move it to `<x> <y>` (visible-frame center, Y-up) |
| [`resize`](#driftwm-msg-resize) | Get a window's size, or resize it to `<width> <height>` |
| [`close`](#driftwm-msg-close) | Close the focused window, or one by `app_id` substring or `--id` |
| [`opacity`](#driftwm-msg-opacity) | Get a window's opacity, or set it with `<value>` — `0` transparent, `1` opaque |
| [`pin`](#driftwm-msg-pin) | Get whether a window is pinned to the screen, or set it with `on`/`off` |
| [`suspend`](#driftwm-msg-suspend) | Suspend the focused window, or one by `app_id` substring or `--id` |
| [`relaunch`](#driftwm-msg-relaunch) | Relaunch a suspended window: the focused stand-in, or one by `app_id` substring or `--id` |
| [`relaunch-command`](#driftwm-msg-relaunch-command) | Get, set, or clear the command a window relaunches with |
| [`camera`](#driftwm-msg-camera) | Get the camera position, or pan the viewport to `<x> <y>` (canvas point, Y-up) |
| [`zoom`](#driftwm-msg-zoom) | Get the zoom level, or set it with `<level>` |
| [`bookmark`](#driftwm-msg-bookmark) | List bookmarks, get or set one by `<name>`, or delete with `--delete` |
| [`layout`](#driftwm-msg-layout) | Print the active keyboard layout (full XKB name, e.g. `English (US)`) |
| [`cursor`](#driftwm-msg-cursor) | Print the pointer position in the global output layout (logical pixels, Y-down, the space slurp prints) and the output it is on |
| [`action`](#driftwm-msg-action) | Run a config action, e.g. `action close-window`, `action switch-layout next` |
| [`screenshot`](#driftwm-msg-screenshot) | Capture a canvas PNG. With no subcommand, captures the active output's current view of the canvas |
| [`debug-counters`](#driftwm-msg-debug-counters) | Print internal collection sizes for leak diagnosis (unstable keys) |

#### `driftwm msg state`

```
driftwm msg state
```

Dump camera, zoom, the canvas, and the window inventory.

The canvas line names the `[canvas] size` mode and, when the canvas has a border, its center (Y-up) and size. Also prints the keyboard layout and its Caps Lock and Num Lock state, the fullscreen and pinned screen-space inventories, layer-shell namespaces, canvas layers, and each output's viewport. Every window entry carries the stable `id` other commands take as a selector.

`--json` reply: `{"Ok":{"State":{"camera":[..],"zoom":1.0,"canvas":{"mode":"Fixed","position":[0,0],"size":[4000,3000]},"windows":[..],"outputs":[..]}}}`.

```bash
driftwm msg --json state | jq '.Ok.State.windows'
```

#### `driftwm msg bindings`

```
driftwm msg bindings
```

List the effective bindings: built-in defaults merged with the config.

Prints keyboard, tap, mouse, gesture and touch bindings in config syntax; mouse, gesture and touch bindings limited to one context are tagged `[on-window]` or `[on-canvas]`. Reflects the config as currently loaded, including hot reloads.

`--json` reply: `{"Ok":{"Bindings":{"mod_key":"super","keys":[{"trigger":"super+Return","action":"exec-terminal"}],"taps":[..],"mouse":[..],"gestures":[..],"touch":[..]}}}`.

```bash
driftwm msg --json bindings | jq -r '.Ok.Bindings.keys[] | "\(.trigger)\t\(.action)"'
```

#### `driftwm msg subscribe`

```
driftwm msg subscribe
```

Stream state snapshots as they change (one JSON line per event with --json).

The server acks, pushes the current state immediately, then pushes a fresh snapshot on any change to it. While something animates that is one event per rendered frame (not throttled like the state file), so a pan or drag streams at the compositor's frame rate. Runs until interrupted.

Each event is `{"State":{..}}` — the whole snapshot, same shape as the `state` reply, and not wrapped in `Ok`/`Err`. A slow subscriber never blocks the compositor: it drops snapshots and catches up in full on the next change.

```bash
driftwm msg --json subscribe | jq --unbuffered -r '.State.zoom'
```

#### `driftwm msg focus`

```
driftwm msg focus [OPTIONS] [APP_ID]
```

Print the focused window, or focus one by `app_id` substring or `--id`.

Focusing pans the camera to the window unless it is already fully visible, and with `[zoom] reset_on_activation` on (the default) the pan also zooms to 1.0. Widgets cannot be focused.

`--json` reply: `{"Ok":{"Focused":{"id":5,"app_id":"alacritty"}}}` (or `{"Ok":{"Focused":null}}`).

- `--id <ID>` — Target this window id

```bash
driftwm msg focus firefox
driftwm msg focus --id 5
```

#### `driftwm msg move`

```
driftwm msg move [OPTIONS] [X] [Y]
```

Get a window's position, or move it to `<x> <y>` (visible-frame center, Y-up).

Pinned and fullscreen windows live in screen space, not on the canvas, so `move` refuses to reposition them. A widget has a canvas position and can be moved this way — a `widget = true` one only this way, since it ignores drags and nudges — but the new position lasts only until the compositor exits. On a canvas with a fixed size the window's frame stops at the border (a `widget = true` one goes exactly where asked), and the reply gives the position applied.

`--json` reply: `{"Ok":{"Position":{"x":100,"y":200}}}`.

- `--id <ID>` — Target this window id

```bash
driftwm msg move
driftwm msg move -400 200 --id 5
```

#### `driftwm msg resize`

```
driftwm msg resize [OPTIONS] [WIDTH] [HEIGHT]
```

Get a window's size, or resize it to `<width> <height>`.

Dimensions are the visible frame, including any compositor-drawn title bar and border. A request is clamped to the client's declared limits — which describe the content inside that frame — and the reply echoes what was configured, not what the client went on to commit. On a canvas with a fixed size each edge stops at the border. A pinned window keeps its top-left corner on screen. Refused for fullscreen and `widget = true` windows (`widget = "movable"` takes it), and while the window is under an interactive move or resize.

`--json` reply: `{"Ok":{"Size":{"width":800,"height":600}}}`.

- `--id <ID>` — Target this window id

```bash
driftwm msg resize
driftwm msg resize 800 600 --id 5
```

#### `driftwm msg close`

```
driftwm msg close [OPTIONS] [APP_ID]
```

Close the focused window, or one by `app_id` substring or `--id`.

Errors when nothing matches.

`--json` reply: `{"Ok":"Ok"}`.

- `--id <ID>` — Target this window id

```bash
driftwm msg close firefox
```

#### `driftwm msg opacity`

```
driftwm msg opacity [OPTIONS] [VALUE]
```

Get a window's opacity, or set it with `<value>` — `0` transparent, `1` opaque.

A get returns the value the window draws at right now — the `[decorations]` focus-dependent default unless a window rule or an earlier set pinned the window. A set pins the window at `<value>` in both focus states. Runtime-only: the pin is lost when the window or the compositor restarts. Out-of-range values are rejected.

`--json` reply: `{"Ok":{"Opacity":0.85}}`.

- `--id <ID>` — Target this window id

```bash
driftwm msg opacity 0.85 --id 5
```

#### `driftwm msg pin`

```
driftwm msg pin [OPTIONS] [on|off]
```

Get whether a window is pinned to the screen, or set it with `on`/`off`.

The pin `toggle-pin-to-screen` sets: neither direction moves the window visually, and setting the state it already has changes nothing. A fullscreen window reads `false` and refuses a set; a stand-in is refused outright.

`--json` reply: `{"Ok":{"Pin":true}}`.

- `--id <ID>` — Target this window id

```bash
driftwm msg pin
driftwm msg pin on --id 5
```

#### `driftwm msg suspend`

```
driftwm msg suspend [OPTIONS] [APP_ID]
```

Suspend the focused window, or one by `app_id` substring or `--id`.

The same conversion as the `suspend-window` action: the client goes away and a compositor-drawn stand-in holds its place, to be brought back with `relaunch`, `Enter`, or a click. A window driftwm cannot relaunch is closed instead.

`--json` reply: `{"Ok":"Ok"}`.

- `--id <ID>` — Target this window id

```bash
driftwm msg suspend firefox
```

#### `driftwm msg relaunch`

```
driftwm msg relaunch [OPTIONS] [APP_ID]
```

Relaunch a suspended window: the focused stand-in, or one by `app_id` substring or `--id`.

Spawns the app from its relaunch command, else its `.desktop` entry, and adopts the new window into the stand-in's slot on its first sized commit. Acts only on stand-ins, so an `app_id` substring never resolves to a live client. Errors when nothing matches.

`--json` reply: `{"Ok":"Ok"}`.

- `--id <ID>` — Target this window id

```bash
driftwm msg relaunch firefox
```

#### `driftwm msg relaunch-command`

```
driftwm msg relaunch-command [OPTIONS] [APP_ID] [COMMAND]...
```

Get, set, or clear the command a window relaunches with.

A suspended window normally relaunches from its `.desktop` entry, which reopens the bare app. With a relaunch command set, the stand-in (and the saved session) relaunch with that argv instead — e.g. a terminal running a specific program. Give the command after `--`; with none, prints the current one (empty when unset). `--label` names the command; setting a command again without one drops the old label.

With neither `--id` nor `APP_ID`, the target is the window whose client process is an ancestor of this command, so a script running inside the window can set its own. Where that process owns several windows, or none that can be suspended, the request is refused: pick one with `--id`. X11 windows all report xwayland-satellite as their client, so run from inside an X11 app the command can land on the window the app was started from: pass `--id` there. The command is stored in the session file and run as you.

`--json` reply: `{"Ok":{"RelaunchCommand":{"command":["kitty","claude"],"label":"notes"}}}` (get; `label` is `null` when unset), `{"Ok":{"RelaunchCommand":null}}` (no command set), or `{"Ok":"Ok"}` (set/clear).

- `--id <ID>` — Target this window id
- `--clear` — Remove the relaunch command and its label
- `--label <LABEL>` — Name the command; kept and reported with it
- `[COMMAND]...` — The relaunch command and its arguments

```bash
driftwm msg relaunch-command -- kitty --directory ~/src claude --resume abc123
driftwm msg relaunch-command --label notes -- kitty nvim notes.md
driftwm msg relaunch-command --clear
```

#### `driftwm msg camera`

```
driftwm msg camera [X] [Y]
```

Get the camera position, or pan the viewport to `<x> <y>` (canvas point, Y-up).

Panning is animated, and takes both coordinates or neither.

A fullscreen window parks the viewport, so setting a position exits fullscreen first rather than refusing as `move` does — a script that writes the camera in a loop will drop the user out of a fullscreen video. Reading never disturbs it.

`--json` reply: `{"Ok":{"Camera":{"x":500.0,"y":300.0}}}`.

```bash
driftwm msg camera
driftwm msg camera 500 300
```

#### `driftwm msg zoom`

```
driftwm msg zoom [LEVEL]
```

Get the zoom level, or set it with `<level>`.

Setting is animated and clamped to the `[zoom]` range. As with `camera`, setting a level on a fullscreen output exits fullscreen first rather than refusing; reading is safe.

`--json` reply: `{"Ok":{"Zoom":0.5}}`.

```bash
driftwm msg zoom 0.5
```

#### `driftwm msg bookmark`

```
driftwm msg bookmark [OPTIONS] [NAME] [X] [Y]
```

List bookmarks, get or set one by `<name>`, or delete with `--delete`.

Coordinates are canvas points, Y-up, as `camera` takes them: `go-to-bookmark` centers the view on the point. Setting an existing name overwrites it. A bookmark stores a position only, never zoom — jump to one with the `go-to-bookmark` action or a `mod+<n>` keybinding.

`--json` reply: `{"Ok":{"Bookmark":{"x":500.0,"y":300.0}}}` (get/set), or `{"Ok":{"Bookmarks":{"home":[0.0,0.0]}}}` (list), or `{"Ok":"Ok"}` (delete).

- `[NAME]` — Bookmark name. Omit to list every bookmark
- `[X]` — X coordinate (Y-up). Requires `<y>`
- `[Y]` — Y coordinate (Y-up)
- `--delete` — Delete the named bookmark

```bash
driftwm msg bookmark
driftwm msg bookmark inbox 500 300
driftwm msg bookmark inbox --delete
```

#### `driftwm msg layout`

```
driftwm msg layout [OPTIONS]
```

Print the active keyboard layout (full XKB name, e.g. `English (US)`).

`--json` reply: `{"Ok":{"Layout":"English (US)"}}` (or `"us"` with `--short`).

- `--short` — Print the configured code for the active group instead (e.g. `us`, `ru`)

```bash
driftwm msg layout --short
```

#### `driftwm msg cursor`

```
driftwm msg cursor
```

Print the pointer position in the global output layout (logical pixels, Y-down, the space slurp prints) and the output it is on.

`--json` also carries `canvas`, the pointer's point on the canvas in the Y-up convention `move` and `camera` take (`move` wants whole numbers). It is left out while the session is locked.

`--json` reply: `{"Ok":{"Cursor":{"x":2600.5,"y":12.0,"output":"DP-1","canvas":{"x":-40.5,"y":310.0}}}}`.

```bash
driftwm msg --json cursor
```

#### `driftwm msg action`

```
driftwm msg action <SPEC>...
```

Run a config action, e.g. `action close-window`, `action switch-layout next`.

Takes the same string you would write in a config keybinding, parsed with the config parser, so every keybindable action is reachable here. Replies `Ok` whenever the spec parses — even when it had no effect (e.g. `close-window` with nothing focused); only an unparseable spec errors.

Window actions act on the focused window, so `focus` the target first, or pass `--id` to a command that takes it.

The socket is a full control surface: `action` can `exec`/`spawn`, `quit`, and `reload-config`. It is safe only because the socket is `0600`.

`--json` reply: `{"Ok":"Ok"}`.

- `<SPEC>...` — Action and arguments, exactly as written in config (e.g. `nudge-window up`)

```bash
driftwm msg action switch-layout next
driftwm msg action toggle-fullscreen
```

#### `driftwm msg screenshot`

```
driftwm msg screenshot [OPTIONS] [COMMAND]
```

Capture a canvas PNG. With no subcommand, captures the active output's current view of the canvas.

A canvas capture, not a screen grab: it re-renders a virtual viewport onto the canvas, reaching off-screen content at any resolution. Windows get full chrome (title bar, border, shadow); panels/layer-shells and blur are not drawn (use `grim` for a literal grab). Beyond a sized canvas a scene capture (viewport/`all`/`region`) shows black when `[canvas] void` is on, and never the line along the border. `-o -` streams the PNG to stdout.

Blur caveat: a scene capture (viewport/`all`/`region`) shows a translucent window over a sharp backdrop, never a blurred one; a `window` capture keeps an opacity set by a rule or `msg opacity` (not the `[decorations]` default) over transparent pixels. A gigapixel TIFF wallpaper uses a coarse pyramid level, softening at extreme `--scale`. Captures tile internally but cap at 16384 px/side.

`--json` reply: `{"Ok":{"Screenshot":{"path":"/abs/shot.png","width":1920,"height":1080}}}`.

- `--scale <SCALE>` — Pixels per canvas unit — higher captures more detail than the screen shows, independent of zoom (default: `1`)
- `-o, --output <OUTPUT>` — Output PNG path, or `-` for stdout (default: `./driftwm-screenshot-<time>.png`)

```bash
driftwm msg screenshot --scale 2 -o ~/canvas.png
```

##### `driftwm msg screenshot window`

```
driftwm msg screenshot window [OPTIONS] [APP_ID]
```

The focused window, or one by `app_id` substring or `--id`.

Composed alone on transparency, so overlapping windows never appear; pinned and fullscreen windows capture like any other (a fullscreen window has no chrome). `--json` reply shape is the shared `Screenshot` reply above.

- `--id <ID>` — Target this window id

```bash
driftwm msg screenshot window -o - | wl-copy
```

##### `driftwm msg screenshot all`

```
driftwm msg screenshot all
```

The bounding box of all canvas windows and stand-ins (not widgets, pinned or fullscreen windows).

A scene with the canvas background plus every window's chrome, framed with a `[zoom] fit_padding` margin. `--json` reply shape is the shared `Screenshot` reply above.

```bash
driftwm msg screenshot all --scale 0.5
```

##### `driftwm msg screenshot region`

```
driftwm msg screenshot region [OPTIONS] <COORDS>...
```

A rectangle — `X Y W H` (canvas coords, center/Y-up) or slurp's native `X,Y WxH`. Commas and the `x` separator are tolerated, so `$(slurp)` drops in directly. With `--from-screen` it is in output-layout pixels (top-left, Y-down, as slurp prints).

Captures a scene (canvas background plus window chrome) over the rectangle. `--json` reply shape is the shared `Screenshot` reply above.

- `<COORDS>...` — Four ints `X Y W H`, or slurp's `X,Y WxH` (quoted or not)
- `--from-screen` — Treat the rectangle as output-layout pixels (top-left, Y-down, as slurp prints), mapped through the view of the output under that corner

```bash
driftwm msg screenshot region -1000 -500 2000 1000
driftwm msg screenshot region "$(slurp)" --from-screen
```

#### `driftwm msg debug-counters`

```
driftwm msg debug-counters
```

Print internal collection sizes for leak diagnosis (unstable keys).

Keys are internal field names and change between releases; don't script against them. A window/surface/client-keyed count should return to its idle baseline once the windows and clients that raised it are gone (output-keyed counters follow output lifetimes instead and can persist across hotplug; `direct_scanout_outputs` counts the outputs showing a client buffer directly).

`--json` reply: `{"Ok":{"DebugCounters":{"decorations":2,"stage_entries":2}}}`.

```bash
driftwm msg debug-counters
```
