//! The `driftwm msg` client: connect to the running compositor's IPC socket,
//! send one request, print the reply. Runs in the same binary but never starts
//! a compositor.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use super::protocol::{
    BindingInfo, BindingsInfo, CanvasMode, Event, Reply, Request, Response, ScreenshotTarget,
    StateInfo, WindowSelector, socket_path,
};

/// `driftwm msg <...>` subcommands. Variants with optional positionals read when
/// omitted and write when given.
#[derive(clap::Subcommand, Debug)]
pub enum Msg {
    /// Dump camera, zoom, the canvas, and the window inventory.
    ///
    /// The canvas line names the `[canvas] size` mode and, when the canvas has
    /// a border, its center (Y-up) and size. Also prints the keyboard layout
    /// and its Caps Lock and Num Lock state, the fullscreen and pinned screen-space inventories, layer-shell
    /// namespaces, canvas layers, and each output's viewport. Every window entry
    /// carries the stable `id` other commands take as a selector.
    ///
    /// `--json` reply: `{"Ok":{"State":{"camera":[..],"zoom":1.0,"canvas":{"mode":"Fixed","position":[0,0],"size":[4000,3000]},"windows":[..],"outputs":[..]}}}`.
    State,
    /// List the effective bindings: built-in defaults merged with the config.
    ///
    /// Prints keyboard, tap, mouse, gesture and touch bindings in config syntax;
    /// mouse, gesture and touch bindings limited to one context are tagged
    /// `[on-window]` or `[on-canvas]`. Reflects the config as currently loaded,
    /// including hot reloads.
    ///
    /// `--json` reply: `{"Ok":{"Bindings":{"mod_key":"super","keys":[{"trigger":"super+Return","action":"exec-terminal"}],"taps":[..],"mouse":[..],"gestures":[..],"touch":[..]}}}`.
    Bindings,
    /// Stream state snapshots as they change (one JSON line per event with --json).
    ///
    /// The server acks, pushes the current state immediately, then pushes a
    /// fresh snapshot on any change to it. While something animates that is one
    /// event per rendered frame (not throttled like the state file), so a pan or
    /// drag streams at the compositor's frame rate. Runs until interrupted.
    ///
    /// Each event is `{"State":{..}}` — the whole snapshot, same shape as the
    /// `state` reply, and not wrapped in `Ok`/`Err`. A slow subscriber never
    /// blocks the compositor: it drops snapshots and catches up in full on the
    /// next change.
    Subscribe,
    /// Print the focused window, or focus one by `app_id` substring or `--id`.
    ///
    /// Focusing pans the camera to the window unless it is already fully
    /// visible, and with `[zoom] reset_on_activation` on (the default) the pan
    /// also zooms to 1.0. Widgets cannot be focused.
    ///
    /// `--json` reply: `{"Ok":{"Focused":{"id":5,"app_id":"alacritty"}}}` (or `{"Ok":{"Focused":null}}`).
    Focus {
        app_id: Option<String>,
        /// Target this window id.
        #[arg(long, conflicts_with = "app_id")]
        id: Option<u64>,
    },
    /// Get a window's position, or move it to `<x> <y>` (visible-frame center, Y-up).
    ///
    /// Pinned and fullscreen windows live in screen space, not on the canvas, so
    /// `move` refuses to reposition them. A widget has a canvas position and can
    /// be moved this way — a `widget = true` one only this way, since it ignores
    /// drags and nudges — but the new position lasts only until the compositor
    /// exits. On a canvas with a fixed size the window's frame stops at the
    /// border (a `widget = true` one goes exactly where asked), and the reply
    /// gives the position applied.
    ///
    /// `--json` reply: `{"Ok":{"Position":{"x":100,"y":200}}}`.
    #[command(allow_negative_numbers = true)]
    Move {
        x: Option<i64>,
        y: Option<i64>,
        /// Target this window id.
        #[arg(long)]
        id: Option<u64>,
    },
    /// Get a window's size, or resize it to `<width> <height>`.
    ///
    /// Dimensions are the visible frame, including any compositor-drawn title
    /// bar and border. A request is clamped to the client's declared limits —
    /// which describe the content inside that frame — and the reply echoes what
    /// was configured, not what the client went on to commit. On a canvas with
    /// a fixed size each edge stops at the border. A pinned window keeps its
    /// top-left corner on screen. Refused for fullscreen and `widget = true`
    /// windows (`widget = "movable"` takes it), and while the window is under
    /// an interactive move or resize.
    ///
    /// `--json` reply: `{"Ok":{"Size":{"width":800,"height":600}}}`.
    Resize {
        width: Option<i32>,
        height: Option<i32>,
        /// Target this window id.
        #[arg(long)]
        id: Option<u64>,
    },
    /// Close the focused window, or one by `app_id` substring or `--id`.
    ///
    /// Errors when nothing matches.
    ///
    /// `--json` reply: `{"Ok":"Ok"}`.
    Close {
        app_id: Option<String>,
        /// Target this window id.
        #[arg(long, conflicts_with = "app_id")]
        id: Option<u64>,
    },
    /// Get a window's opacity, or set it with `<value>` — `0` transparent, `1` opaque.
    ///
    /// A get returns the value the window draws at right now — the
    /// `[decorations]` focus-dependent default unless a window rule or an
    /// earlier set pinned the window. A set pins the window at `<value>` in
    /// both focus states. Runtime-only: the pin is lost when the window or the
    /// compositor restarts. Out-of-range values are rejected.
    ///
    /// `--json` reply: `{"Ok":{"Opacity":0.85}}`.
    Opacity {
        value: Option<f64>,
        /// Target this window id.
        #[arg(long)]
        id: Option<u64>,
    },
    /// Get whether a window is pinned to the screen, or set it with `on`/`off`.
    ///
    /// The pin `toggle-pin-to-screen` sets: neither direction moves the window
    /// visually, and setting the state it already has changes nothing. A
    /// fullscreen window reads `false` and refuses a set; a stand-in is refused
    /// outright.
    ///
    /// `--json` reply: `{"Ok":{"Pin":true}}`.
    Pin {
        #[arg(value_name = "on|off", value_parser = clap::builder::BoolishValueParser::new())]
        value: Option<bool>,
        /// Target this window id.
        #[arg(long)]
        id: Option<u64>,
    },
    /// Suspend the focused window, or one by `app_id` substring or `--id`.
    ///
    /// The same conversion as the `suspend-window` action: the client goes away
    /// and a compositor-drawn stand-in holds its place, to be brought back with
    /// `relaunch`, `Enter`, or a click. A window driftwm cannot relaunch is
    /// closed instead.
    ///
    /// `--json` reply: `{"Ok":"Ok"}`.
    Suspend {
        app_id: Option<String>,
        /// Target this window id.
        #[arg(long, conflicts_with = "app_id")]
        id: Option<u64>,
    },
    /// Relaunch a suspended window: the focused stand-in, or one by `app_id`
    /// substring or `--id`.
    ///
    /// Spawns the app from its relaunch command, else its `.desktop` entry, and
    /// adopts the new window into the stand-in's slot on its first sized
    /// commit. Acts only on stand-ins, so an `app_id` substring never resolves
    /// to a live client. Errors when nothing matches.
    ///
    /// `--json` reply: `{"Ok":"Ok"}`.
    Relaunch {
        app_id: Option<String>,
        /// Target this window id.
        #[arg(long, conflicts_with = "app_id")]
        id: Option<u64>,
    },
    /// Get, set, or clear the command a window relaunches with.
    ///
    /// A suspended window normally relaunches from its `.desktop` entry, which
    /// reopens the bare app. With a relaunch command set, the stand-in (and the
    /// saved session) relaunch with that argv instead — e.g. a terminal running
    /// a specific program. Give the command after `--`; with none, prints the
    /// current one (empty when unset). `--label` names the command; setting a
    /// command again without one drops the old label.
    ///
    /// With neither `--id` nor `APP_ID`, the target is the window whose client
    /// process is an ancestor of this command, so a script running inside the
    /// window can set its own. Where that process owns several windows, or
    /// none that can be suspended, the request is refused: pick one with
    /// `--id`. X11 windows all report xwayland-satellite as their client, so
    /// run from inside an X11 app the command can land on the window the app
    /// was started from: pass `--id` there. The command is stored in the
    /// session file and run as you.
    ///
    /// `--json` reply:
    /// `{"Ok":{"RelaunchCommand":{"command":["kitty","claude"],"label":"notes"}}}`
    /// (get; `label` is `null` when unset), `{"Ok":{"RelaunchCommand":null}}`
    /// (no command set), or `{"Ok":"Ok"}` (set/clear).
    RelaunchCommand {
        app_id: Option<String>,
        /// Target this window id.
        #[arg(long, conflicts_with = "app_id")]
        id: Option<u64>,
        /// Remove the relaunch command and its label.
        #[arg(long, conflicts_with = "command")]
        clear: bool,
        /// Name the command; kept and reported with it.
        #[arg(long, requires = "command", conflicts_with = "clear")]
        label: Option<String>,
        /// The relaunch command and its arguments.
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Get the camera position, or pan the viewport to `<x> <y>` (canvas point, Y-up).
    ///
    /// Panning is animated, and takes both coordinates or neither.
    ///
    /// A fullscreen window parks the viewport, so setting a position exits
    /// fullscreen first rather than refusing as `move` does — a script that
    /// writes the camera in a loop will drop the user out of a fullscreen video.
    /// Reading never disturbs it.
    ///
    /// `--json` reply: `{"Ok":{"Camera":{"x":500.0,"y":300.0}}}`.
    #[command(allow_negative_numbers = true)]
    Camera { x: Option<f64>, y: Option<f64> },
    /// Get the zoom level, or set it with `<level>`.
    ///
    /// Setting is animated and clamped to the `[zoom]` range. As with `camera`,
    /// setting a level on a fullscreen output exits fullscreen first rather
    /// than refusing; reading is safe.
    ///
    /// `--json` reply: `{"Ok":{"Zoom":0.5}}`.
    Zoom { level: Option<f64> },
    /// List bookmarks, get or set one by `<name>`, or delete with `--delete`.
    ///
    /// Coordinates are canvas points, Y-up, as `camera` takes them:
    /// `go-to-bookmark` centers the view on the point. Setting an existing name
    /// overwrites it. A bookmark stores a position only, never zoom — jump to
    /// one with the `go-to-bookmark` action or a `mod+<n>` keybinding.
    ///
    /// `--json` reply: `{"Ok":{"Bookmark":{"x":500.0,"y":300.0}}}` (get/set), or
    /// `{"Ok":{"Bookmarks":{"home":[0.0,0.0]}}}` (list), or `{"Ok":"Ok"}` (delete).
    #[command(allow_negative_numbers = true)]
    Bookmark {
        /// Bookmark name. Omit to list every bookmark.
        name: Option<String>,
        /// X coordinate (Y-up). Requires `<y>`.
        #[arg(requires = "y")]
        x: Option<f64>,
        /// Y coordinate (Y-up).
        y: Option<f64>,
        /// Delete the named bookmark.
        #[arg(long, requires = "name", conflicts_with_all = ["x", "y"])]
        delete: bool,
    },
    /// Print the active keyboard layout (full XKB name, e.g. `English (US)`).
    ///
    /// `--json` reply: `{"Ok":{"Layout":"English (US)"}}` (or `"us"` with `--short`).
    Layout {
        /// Print the configured code for the active group instead (e.g. `us`, `ru`).
        #[arg(long)]
        short: bool,
    },
    /// Print the pointer position in the global output layout (logical pixels,
    /// Y-down, the space slurp prints) and the output it is on.
    ///
    /// `--json` also carries `canvas`, the pointer's point on the canvas in the
    /// Y-up convention `move` and `camera` take (`move` wants whole numbers).
    /// It is left out while the session is locked.
    ///
    /// `--json` reply: `{"Ok":{"Cursor":{"x":2600.5,"y":12.0,"output":"DP-1","canvas":{"x":-40.5,"y":310.0}}}}`.
    Cursor,
    /// Run a config action, e.g. `action close-window`, `action switch-layout next`.
    ///
    /// Takes the same string you would write in a config keybinding, parsed with
    /// the config parser, so every keybindable action is reachable here. Replies
    /// `Ok` whenever the spec parses — even when it had no effect (e.g.
    /// `close-window` with nothing focused); only an unparseable spec errors.
    ///
    /// Window actions act on the focused window, so `focus` the target first, or
    /// pass `--id` to a command that takes it.
    ///
    /// The socket is a full control surface: `action` can `exec`/`spawn`, `quit`,
    /// and `reload-config`. It is safe only because the socket is `0600`.
    ///
    /// `--json` reply: `{"Ok":"Ok"}`.
    #[command(allow_negative_numbers = true)]
    Action {
        /// Action and arguments, exactly as written in config (e.g. `nudge-window up`).
        #[arg(required = true, trailing_var_arg = true, num_args = 1..)]
        spec: Vec<String>,
    },
    /// Capture a canvas PNG. With no subcommand, captures the active output's
    /// current view of the canvas.
    ///
    /// A canvas capture, not a screen grab: it re-renders a virtual viewport onto
    /// the canvas, reaching off-screen content at any resolution. Windows get
    /// full chrome (title bar, border, shadow); panels/layer-shells and blur are
    /// not drawn (use `grim` for a literal grab). Beyond a sized canvas a scene
    /// capture (viewport/`all`/`region`) shows black when `[canvas] void` is
    /// on, and never the line along the border. `-o -` streams the PNG to
    /// stdout.
    ///
    /// Blur caveat: a scene capture (viewport/`all`/`region`) shows a translucent
    /// window over a sharp backdrop, never a blurred one; a `window` capture keeps
    /// an opacity set by a rule or `msg opacity` (not the `[decorations]`
    /// default) over transparent pixels. A gigapixel TIFF wallpaper uses
    /// a coarse pyramid level, softening at extreme `--scale`. Captures tile
    /// internally but cap at 16384 px/side.
    ///
    /// `--json` reply: `{"Ok":{"Screenshot":{"path":"/abs/shot.png","width":1920,"height":1080}}}`.
    Screenshot {
        #[command(subcommand)]
        target: Option<ShotTarget>,
        /// Pixels per canvas unit — higher captures more detail than the screen shows, independent of zoom.
        #[arg(long, default_value_t = 1.0, global = true)]
        scale: f64,
        /// Output PNG path, or `-` for stdout (default: `./driftwm-screenshot-<time>.png`).
        #[arg(short, long, global = true)]
        output: Option<String>,
    },
    /// Print internal collection sizes for leak diagnosis (unstable keys).
    ///
    /// Keys are internal field names and change between releases; don't script
    /// against them. A window/surface/client-keyed count should return to its
    /// idle baseline once the windows and clients that raised it are gone
    /// (output-keyed counters follow output lifetimes instead and can persist
    /// across hotplug; `direct_scanout_outputs` counts the outputs showing a
    /// client buffer directly).
    ///
    /// `--json` reply: `{"Ok":{"DebugCounters":{"decorations":2,"stage_entries":2}}}`.
    DebugCounters,
}

/// What `driftwm msg screenshot` captures.
#[derive(clap::Subcommand, Debug)]
pub enum ShotTarget {
    /// The focused window, or one by `app_id` substring or `--id`.
    ///
    /// Composed alone on transparency, so overlapping windows never appear;
    /// pinned and fullscreen windows capture like any other (a fullscreen window
    /// has no chrome). `--json` reply shape is the shared `Screenshot` reply above.
    Window {
        app_id: Option<String>,
        /// Target this window id.
        #[arg(long, conflicts_with = "app_id")]
        id: Option<u64>,
    },
    /// The bounding box of all canvas windows and stand-ins (not widgets,
    /// pinned or fullscreen windows).
    ///
    /// A scene with the canvas background plus every window's chrome, framed with
    /// a `[zoom] fit_padding` margin. `--json` reply shape is the shared `Screenshot`
    /// reply above.
    All,
    /// A rectangle — `X Y W H` (canvas coords, center/Y-up) or slurp's native
    /// `X,Y WxH`. Commas and the `x` separator are tolerated, so `$(slurp)`
    /// drops in directly. With `--from-screen` it is in output-layout pixels
    /// (top-left, Y-down, as slurp prints).
    ///
    /// Captures a scene (canvas background plus window chrome) over the rectangle.
    /// `--json` reply shape is the shared `Screenshot` reply above.
    #[command(allow_negative_numbers = true)]
    Region {
        /// Four ints `X Y W H`, or slurp's `X,Y WxH` (quoted or not).
        #[arg(required = true, num_args = 1..=4)]
        coords: Vec<String>,
        /// Treat the rectangle as output-layout pixels (top-left, Y-down, as
        /// slurp prints), mapped through the view of the output under that corner.
        #[arg(long)]
        from_screen: bool,
    },
}

pub fn run(msg: &Msg, json: bool) -> Result<(), Box<dyn std::error::Error>> {
    let mut request = to_request(msg)?;

    // `screenshot -o -`: the compositor writes a file (it can't stream over the
    // JSON socket), which we then relay to stdout. The file is one this client
    // reserved, never a path read off the reply.
    let stdout_capture = match (msg, &mut request) {
        (
            Msg::Screenshot {
                output: Some(o), ..
            },
            Request::Screenshot { path, .. },
        ) if o == "-" => {
            let capture = StdoutCapture::reserve()?;
            *path = capture.path.to_string_lossy().into_owned();
            Some(capture)
        }
        _ => None,
    };

    // A client launched inside a driftwm session inherits its WAYLAND_DISPLAY, so
    // the derived path targets that instance. DRIFTWM_SOCKET is an explicit
    // override (the server never reads it, so there's no nested-bind footgun).
    let path = match std::env::var_os("DRIFTWM_SOCKET") {
        Some(p) => PathBuf::from(p),
        None => {
            let display = std::env::var("WAYLAND_DISPLAY")
                .map_err(|_| "WAYLAND_DISPLAY is not set — are you in a driftwm session?")?;
            socket_path(&display)?
        }
    };

    let mut stream = UnixStream::connect(&path)
        .map_err(|e| format!("cannot connect to {}: {e}", path.display()))?;

    let mut payload = serde_json::to_vec(&request)?;
    payload.push(b'\n');
    stream.write_all(&payload)?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    if line.trim().is_empty() {
        return Err("no response from compositor".into());
    }
    let reply: Reply = serde_json::from_str(line.trim_end())?;

    // `-o -` claims stdout for the PNG bytes, so it takes precedence over --json.
    if let Some(capture) = &stdout_capture
        && let Ok(Response::Screenshot { .. }) = &reply
    {
        let bytes = std::fs::read(&capture.path)
            .map_err(|e| format!("cannot read capture {}: {e}", capture.path.display()))?;
        std::io::stdout().write_all(&bytes)?;
        return Ok(());
    }

    // Subscribe switches to push mode: the first reply is just the ack, then the
    // server streams `Event` lines on the same connection until it closes.
    if matches!(msg, Msg::Subscribe) {
        if json && reply.is_err() {
            // Same error surface as every other --json command.
            print_json(&mut std::io::stdout(), &reply)?;
            std::process::exit(1);
        }
        reply?;
        return stream_events(reader, &mut std::io::stdout(), json);
    }

    if json {
        print_json(&mut std::io::stdout(), &reply)?;
        // Exit non-zero on a command error too, so scripts can branch on it.
        if reply.is_err() {
            // `exit` runs no destructors, so the reserved capture file would stay behind.
            drop(stdout_capture);
            std::process::exit(1);
        }
        return Ok(());
    }

    match reply {
        Ok(response) => Ok(print_response(&mut std::io::stdout(), response)?),
        Err(e) => Err(e.into()),
    }
}

/// Build a window selector from a subcommand's `app_id`/`--id` pair; clap's
/// `conflicts_with` guarantees at most one is set (id wins if both are).
fn window_selector(app_id: &Option<String>, id: Option<u64>) -> Option<WindowSelector> {
    match (id, app_id) {
        (Some(n), _) => Some(WindowSelector::Id(n)),
        (None, Some(s)) => Some(WindowSelector::AppId(s.clone())),
        (None, None) => None,
    }
}

/// This process's ancestors, nearest first, read from `/proc`. Stops at the
/// first unreadable link, so a partial chain still identifies the window.
fn ancestor_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    let mut pid = std::process::id();
    while pid > 1 {
        let Some(parent) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                // The comm field may contain spaces and parens; ppid follows the last `)`.
                let after = stat.rsplit_once(')')?.1;
                after.split_whitespace().nth(1)?.parse::<u32>().ok()
            })
        else {
            break;
        };
        if parent <= 1 {
            break;
        }
        pids.push(parent);
        pid = parent;
    }
    pids
}

fn to_request(msg: &Msg) -> Result<Request, String> {
    Ok(match msg {
        Msg::Camera { x, y } => match (x, y) {
            (None, None) => Request::Camera(None),
            (Some(x), Some(y)) => Request::Camera(Some((*x, *y))),
            _ => return Err("camera needs both <x> and <y>".to_string()),
        },
        Msg::Zoom { level } => Request::Zoom(*level),
        Msg::Layout { short } => Request::Layout { short: *short },
        Msg::Cursor => Request::Cursor,
        Msg::State => Request::State,
        Msg::Bindings => Request::Bindings,
        Msg::DebugCounters => Request::DebugCounters,
        Msg::Subscribe => Request::Subscribe,
        Msg::Focus { app_id, id } => Request::Focus(window_selector(app_id, *id)),
        Msg::Move { x, y, id } => {
            let to = match (x, y) {
                (None, None) => None,
                (Some(x), Some(y)) => Some((*x, *y)),
                _ => return Err("move needs both <x> and <y>".to_string()),
            };
            Request::Move {
                window: id.map(WindowSelector::Id),
                to,
            }
        }
        Msg::Resize { width, height, id } => {
            let to = match (width, height) {
                (None, None) => None,
                (Some(w), Some(h)) => {
                    if *w <= 0 || *h <= 0 {
                        return Err("resize needs a positive <width> and <height>".to_string());
                    }
                    Some((*w, *h))
                }
                _ => return Err("resize needs both <width> and <height>".to_string()),
            };
            Request::Resize {
                window: id.map(WindowSelector::Id),
                to,
            }
        }
        Msg::Opacity { value, id } => {
            // serde_json serializes non-finite floats as null, which the server
            // would read back as a get instead of rejecting — refuse them here.
            if value.is_some_and(|v| !v.is_finite()) {
                return Err("opacity must be between 0.0 and 1.0".to_string());
            }
            Request::Opacity {
                window: id.map(WindowSelector::Id),
                value: *value,
            }
        }
        Msg::Pin { value, id } => Request::Pin {
            window: id.map(WindowSelector::Id),
            value: *value,
        },
        Msg::Close { app_id, id } => Request::Close(window_selector(app_id, *id)),
        Msg::Suspend { app_id, id } => Request::Suspend(window_selector(app_id, *id)),
        Msg::Relaunch { app_id, id } => Request::Relaunch(window_selector(app_id, *id)),
        Msg::Action { spec } => Request::Action(spec.join(" ")),
        Msg::RelaunchCommand {
            app_id,
            id,
            clear,
            label,
            command,
        } => {
            let window = window_selector(app_id, *id);
            Request::RelaunchCommand {
                pids: if window.is_none() {
                    ancestor_pids()
                } else {
                    Vec::new()
                },
                window,
                command: (!command.is_empty()).then(|| command.clone()),
                label: label.clone(),
                clear: *clear,
            }
        }
        Msg::Bookmark { name, x, y, delete } => {
            // serde_json serializes non-finite floats as null, which the server
            // would read back as a get instead of a set — refuse them here.
            if x.is_some_and(|v| !v.is_finite()) || y.is_some_and(|v| !v.is_finite()) {
                return Err("bookmark coordinates must be finite".to_string());
            }
            let to = match (x, y) {
                (Some(x), Some(y)) => Some((*x, *y)),
                _ => None,
            };
            Request::Bookmark {
                name: name.clone(),
                to,
                delete: *delete,
            }
        }
        Msg::Screenshot {
            target,
            scale,
            output,
        } => {
            let target = match target {
                None => ScreenshotTarget::Viewport,
                Some(ShotTarget::Window { app_id, id }) => ScreenshotTarget::Window {
                    window: window_selector(app_id, *id),
                },
                Some(ShotTarget::All) => ScreenshotTarget::All,
                Some(ShotTarget::Region {
                    coords,
                    from_screen,
                }) => {
                    let (x, y, w, h) = parse_region(coords)?;
                    ScreenshotTarget::Region {
                        x,
                        y,
                        w,
                        h,
                        from_screen: *from_screen,
                    }
                }
            };
            Request::Screenshot {
                target,
                scale: *scale,
                path: resolve_output_path(output)?,
            }
        }
    })
}

/// Parse a region rectangle, accepting both `X Y W H` and slurp's native
/// `X,Y WxH`. The comma and `x` separators are normalized to spaces, so
/// `$(slurp)` drops in whether shell-quoted (one token) or not (two tokens).
fn parse_region(tokens: &[String]) -> Result<(i64, i64, i32, i32), String> {
    let normalized = tokens.join(" ").replace([',', 'x'], " ");
    let nums = normalized
        .split_whitespace()
        .enumerate()
        .map(|(i, t)| {
            // X and Y are canvas coordinates, W and H sizes.
            let parsed = if (2..4).contains(&i) {
                t.parse::<i32>().map(i64::from)
            } else {
                t.parse::<i64>()
            };
            parsed.map_err(|_| t.to_string())
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|bad| {
            format!("region: '{bad}' is not an integer (expected X Y W H, or slurp's X,Y WxH)")
        })?;
    match nums.as_slice() {
        // W and H parsed as i32 above.
        [x, y, w, h] => Ok((*x, *y, *w as i32, *h as i32)),
        _ => Err(format!(
            "region needs 4 values (X Y W H, or slurp's X,Y WxH), got {}",
            nums.len()
        )),
    }
}

/// Resolve the output path the compositor will write to. It must be absolute —
/// the compositor's working directory differs from the client's. `-` is left
/// empty for `run` to fill with a [`StdoutCapture`].
fn resolve_output_path(output: &Option<String>) -> Result<String, String> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let raw = match output.as_deref() {
        Some("-") => return Ok(String::new()),
        Some(p) => PathBuf::from(p),
        None => PathBuf::from(format!("driftwm-screenshot-{secs}.png")),
    };
    let abs = if raw.is_absolute() {
        raw
    } else {
        std::env::current_dir()
            .map_err(|e| format!("cannot resolve current directory: {e}"))?
            .join(raw)
    };
    Ok(abs.to_string_lossy().into_owned())
}

/// The file `screenshot -o -` has the compositor write before it is relayed to
/// stdout: created new under `$XDG_RUNTIME_DIR/driftwm/`, a directory only this
/// user can enter, so no one else can plant or read it, and removed when this
/// drops.
struct StdoutCapture {
    path: PathBuf,
}

impl StdoutCapture {
    fn reserve() -> Result<Self, String> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|dir| !dir.is_empty())
            .ok_or("XDG_RUNTIME_DIR is not set, so there is nowhere private to capture to")?;
        let dir = Path::new(&runtime).join("driftwm");
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        Self::reserve_in(&dir).map_err(|e| format!("cannot reserve a capture file: {e}"))
    }

    fn reserve_in(dir: &Path) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("screenshot-{}-{nanos}.png", std::process::id()));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        Ok(Self { path })
    }
}

impl Drop for StdoutCapture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Read pushed `Event` lines until the server closes the connection, printing
/// each one (raw JSON with `--json`, else the human-readable block). Flushes
/// per event so a downstream pipe (jq, a script) sees each snapshot promptly.
fn stream_events(
    mut reader: impl BufRead,
    out: &mut impl Write,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(()); // server closed the connection
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            continue;
        }
        if json {
            writeln!(out, "{trimmed}")?;
        } else {
            let Event::State(info) = serde_json::from_str::<Event>(trimmed)?;
            print_state(out, &info)?;
            writeln!(out)?;
        }
        out.flush()?;
    }
}

fn print_json(out: &mut impl Write, reply: &Reply) -> std::io::Result<()> {
    writeln!(out, "{}", serde_json::to_string_pretty(reply)?)
}

fn print_response(out: &mut impl Write, response: Response) -> std::io::Result<()> {
    match response {
        Response::Camera { x, y } => writeln!(out, "{x} {y}"),
        Response::Zoom(zoom) => writeln!(out, "{zoom}"),
        Response::Layout(layout) => writeln!(out, "{layout}"),
        // Scripts split this line on spaces; the canvas point is `--json` only.
        Response::Cursor { x, y, output, .. } => writeln!(out, "{x} {y} {output}"),
        Response::Focused(Some(w)) => {
            writeln!(
                out,
                "#{} {}",
                w.id,
                w.app_id.as_deref().unwrap_or("(no app_id)")
            )
        }
        Response::Focused(None) => writeln!(out, "(none)"),
        Response::Position { x, y } => writeln!(out, "{x} {y}"),
        Response::Size { width, height } => writeln!(out, "{width} {height}"),
        Response::Opacity(value) => writeln!(out, "{value}"),
        Response::Pin(value) => writeln!(out, "{value}"),
        Response::RelaunchCommand(Some(info)) => writeln!(out, "{}", info.command.join(" ")),
        Response::RelaunchCommand(None) => writeln!(out),
        Response::Bookmark { x, y } => writeln!(out, "{x} {y}"),
        Response::Bookmarks(bookmarks) => {
            for (name, [x, y]) in bookmarks {
                writeln!(out, "{name}: [{x}, {y}]")?;
            }
            Ok(())
        }
        Response::Screenshot { path, .. } => writeln!(out, "{path}"),
        Response::Ok => writeln!(out, "ok"),
        Response::State(info) => print_state(out, &info),
        Response::Bindings(info) => print_bindings(out, &info),
        Response::DebugCounters(counters) => {
            for (key, value) in counters {
                writeln!(out, "{key}: {value}")?;
            }
            Ok(())
        }
    }
}

fn print_bindings(out: &mut impl Write, info: &BindingsInfo) -> std::io::Result<()> {
    writeln!(out, "mod {}", info.mod_key)?;
    let sections = [
        ("keys", &info.keys),
        ("taps", &info.taps),
        ("mouse", &info.mouse),
        ("gestures", &info.gestures),
        ("touch", &info.touch),
    ];
    for (name, bindings) in sections {
        writeln!(out, "{name}")?;
        for BindingInfo {
            trigger,
            context,
            action,
        } in bindings
        {
            match context {
                Some(context) => writeln!(out, "  {trigger} [{context}] = {action}")?,
                None => writeln!(out, "  {trigger} = {action}")?,
            }
        }
    }
    Ok(())
}

fn print_state(out: &mut impl Write, info: &StateInfo) -> std::io::Result<()> {
    writeln!(out, "camera {} {}", info.camera.0, info.camera.1)?;
    writeln!(out, "zoom {}", info.zoom)?;
    let mode = match info.canvas.mode {
        CanvasMode::Infinite => "infinite",
        CanvasMode::Fixed => "fixed",
        CanvasMode::Windows => "windows",
    };
    write!(out, "canvas {mode}")?;
    if let (Some([x, y]), Some([w, h])) = (info.canvas.position, info.canvas.size) {
        write!(out, " [{x}, {y}] {w}x{h}")?;
    }
    writeln!(out)?;
    writeln!(out, "layout {} ({})", info.layout, info.layout_short)?;
    let on_off = |on: bool| if on { "on" } else { "off" };
    writeln!(out, "caps_lock {}", on_off(info.caps_lock))?;
    writeln!(out, "num_lock {}", on_off(info.num_lock))?;
    writeln!(out, "windows {}", info.windows.len())?;
    for w in &info.windows {
        let mark = if w.is_focused { "*" } else { " " };
        let title = if w.title.is_empty() {
            String::new()
        } else {
            format!("  \"{}\"", w.title)
        };
        writeln!(
            out,
            "  {mark} #{} {} [{}, {}] {}x{}{}",
            w.id, w.app_id, w.position[0], w.position[1], w.size[0], w.size[1], title
        )?;
    }
    writeln!(out, "fullscreen {}", info.fullscreen.len())?;
    for f in &info.fullscreen {
        let title = if f.title.is_empty() {
            String::new()
        } else {
            format!("  \"{}\"", f.title)
        };
        writeln!(out, "  {} #{} {}{}", f.output, f.id, f.app_id, title)?;
    }
    writeln!(out, "pinned {}", info.pinned.len())?;
    for p in &info.pinned {
        let title = if p.title.is_empty() {
            String::new()
        } else {
            format!("  \"{}\"", p.title)
        };
        writeln!(
            out,
            "  {} #{} {} [{}, {}] {}x{}{}",
            p.output, p.id, p.app_id, p.position[0], p.position[1], p.size[0], p.size[1], title
        )?;
    }
    writeln!(out, "layers {}", info.layers.len())?;
    for ns in &info.layers {
        writeln!(out, "    {ns}")?;
    }
    writeln!(out, "canvas-layers {}", info.canvas_layers.len())?;
    for c in &info.canvas_layers {
        writeln!(
            out,
            "    {} [{}, {}] {}x{}",
            c.app_id, c.position[0], c.position[1], c.size[0], c.size[1]
        )?;
    }
    writeln!(out, "outputs {}", info.outputs.len())?;
    for o in &info.outputs {
        let mark = if o.active { "*" } else { " " };
        writeln!(
            out,
            "  {mark} {} camera {} {} zoom {} {}x{}",
            o.name, o.camera.0, o.camera.1, o.zoom, o.size[0], o.size[1]
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::protocol::{
        BindingInfo, BindingsInfo, CanvasInfo, CanvasLayerInfo, CanvasMode, CanvasPoint,
        OutputFullscreen, OutputInfo, OutputPinned, RelaunchCommandInfo, Request, Response,
        ScreenshotTarget, StateInfo, WindowInfo, WindowMode, WindowSelector,
    };
    use super::{
        Msg, ShotTarget, StdoutCapture, parse_region, print_json, print_response, stream_events,
        to_request,
    };

    #[test]
    fn a_stdout_capture_file_is_private_and_goes_with_its_guard() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("driftwm-capture-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let capture = StdoutCapture::reserve_in(&dir).unwrap();
        let path = capture.path.clone();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "only this user can read it");
        drop(capture);
        assert!(!path.exists(), "the file goes with its guard");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn tokens(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn focus_maps_app_id_and_id() {
        assert_eq!(
            to_request(&Msg::Focus {
                app_id: None,
                id: None
            })
            .unwrap(),
            Request::Focus(None)
        );
        assert_eq!(
            to_request(&Msg::Focus {
                app_id: Some("term".into()),
                id: None
            })
            .unwrap(),
            Request::Focus(Some(WindowSelector::AppId("term".into())))
        );
        assert_eq!(
            to_request(&Msg::Focus {
                app_id: None,
                id: Some(5)
            })
            .unwrap(),
            Request::Focus(Some(WindowSelector::Id(5)))
        );
    }

    #[test]
    fn subscribe_maps_to_request() {
        assert_eq!(to_request(&Msg::Subscribe).unwrap(), Request::Subscribe);
    }

    #[test]
    fn close_maps_default_and_id() {
        assert_eq!(
            to_request(&Msg::Close {
                app_id: None,
                id: None
            })
            .unwrap(),
            Request::Close(None)
        );
        assert_eq!(
            to_request(&Msg::Close {
                app_id: None,
                id: Some(7)
            })
            .unwrap(),
            Request::Close(Some(WindowSelector::Id(7)))
        );
    }

    #[test]
    fn suspend_maps_default_and_id() {
        assert_eq!(
            to_request(&Msg::Suspend {
                app_id: None,
                id: None
            })
            .unwrap(),
            Request::Suspend(None)
        );
        assert_eq!(
            to_request(&Msg::Suspend {
                app_id: None,
                id: Some(9)
            })
            .unwrap(),
            Request::Suspend(Some(WindowSelector::Id(9)))
        );
    }

    #[test]
    fn relaunch_maps_default_and_app_id() {
        assert_eq!(
            to_request(&Msg::Relaunch {
                app_id: None,
                id: None
            })
            .unwrap(),
            Request::Relaunch(None)
        );
        assert_eq!(
            to_request(&Msg::Relaunch {
                app_id: Some("chrome".into()),
                id: None
            })
            .unwrap(),
            Request::Relaunch(Some(WindowSelector::AppId("chrome".into())))
        );
    }

    /// A `driftwm msg` command line, parsed the way `main` parses it.
    fn parse_msg(line: &str) -> Result<Msg, clap::Error> {
        use clap::Parser;
        match crate::Cli::try_parse_from(line.split_whitespace())?.command {
            Some(crate::Sub::Msg { msg, .. }) => Ok(msg),
            None => panic!("`{line}` is not a msg command"),
        }
    }

    #[test]
    fn relaunch_command_maps_the_label_with_the_command() {
        let msg =
            parse_msg("driftwm msg relaunch-command --id 5 --label notes -- kitty nvim notes.md")
                .unwrap();
        assert_eq!(
            to_request(&msg).unwrap(),
            Request::RelaunchCommand {
                window: Some(WindowSelector::Id(5)),
                pids: vec![],
                command: Some(tokens("kitty nvim notes.md")),
                label: Some("notes".into()),
                clear: false,
            }
        );
    }

    #[test]
    fn relaunch_command_refuses_a_label_without_a_command() {
        for line in [
            "driftwm msg relaunch-command --id 5 --label notes",
            "driftwm msg relaunch-command --id 5 --label notes --clear",
        ] {
            assert!(parse_msg(line).is_err(), "`{line}` is refused");
        }
    }

    #[test]
    fn move_maps_id_and_coords() {
        assert_eq!(
            to_request(&Msg::Move {
                x: Some(10),
                y: Some(20),
                id: Some(3)
            })
            .unwrap(),
            Request::Move {
                window: Some(WindowSelector::Id(3)),
                to: Some((10, 20))
            }
        );
        assert_eq!(
            to_request(&Msg::Move {
                x: None,
                y: None,
                id: None
            })
            .unwrap(),
            Request::Move {
                window: None,
                to: None
            }
        );
        // A lone coordinate is still an error.
        assert!(
            to_request(&Msg::Move {
                x: Some(1),
                y: None,
                id: None
            })
            .is_err()
        );
    }

    /// Canvas coordinates on the command line are read as i64, so a number
    /// past the i32 range reaches the compositor as typed, for it to judge.
    #[test]
    fn canvas_coordinates_parse_past_the_i32_range() {
        let msg = parse_msg("driftwm msg move 9000000000000001 -9000000000000001").unwrap();
        assert_eq!(
            to_request(&msg).unwrap(),
            Request::Move {
                window: None,
                to: Some((9_000_000_000_000_001, -9_000_000_000_000_001))
            }
        );
        assert_eq!(
            parse_region(&tokens("-9000000000000001 9000000000000001 300 400")).unwrap(),
            (-9_000_000_000_000_001, 9_000_000_000_000_001, 300, 400)
        );
        assert!(
            parse_region(&tokens("0 0 2147483648 400")).is_err(),
            "a size stays an i32"
        );
    }

    #[test]
    fn resize_maps_id_and_dimensions() {
        assert_eq!(
            to_request(&Msg::Resize {
                width: Some(800),
                height: Some(600),
                id: Some(3)
            })
            .unwrap(),
            Request::Resize {
                window: Some(WindowSelector::Id(3)),
                to: Some((800, 600))
            }
        );
        assert_eq!(
            to_request(&Msg::Resize {
                width: None,
                height: None,
                id: None
            })
            .unwrap(),
            Request::Resize {
                window: None,
                to: None
            }
        );
        // A lone dimension is an error, as is a non-positive one.
        assert!(
            to_request(&Msg::Resize {
                width: Some(800),
                height: None,
                id: None
            })
            .is_err()
        );
        assert!(
            to_request(&Msg::Resize {
                width: Some(800),
                height: Some(0),
                id: None
            })
            .is_err()
        );
    }

    #[test]
    fn opacity_maps_value_and_id() {
        assert_eq!(
            to_request(&Msg::Opacity {
                value: None,
                id: None
            })
            .unwrap(),
            Request::Opacity {
                window: None,
                value: None
            }
        );
        assert_eq!(
            to_request(&Msg::Opacity {
                value: Some(0.5),
                id: None
            })
            .unwrap(),
            Request::Opacity {
                window: None,
                value: Some(0.5)
            }
        );
        assert_eq!(
            to_request(&Msg::Opacity {
                value: None,
                id: Some(3)
            })
            .unwrap(),
            Request::Opacity {
                window: Some(WindowSelector::Id(3)),
                value: None
            }
        );
        assert_eq!(
            to_request(&Msg::Opacity {
                value: Some(0.25),
                id: Some(3)
            })
            .unwrap(),
            Request::Opacity {
                window: Some(WindowSelector::Id(3)),
                value: Some(0.25)
            }
        );
        assert!(
            to_request(&Msg::Opacity {
                value: Some(f64::NAN),
                id: None
            })
            .is_err()
        );
        assert!(
            to_request(&Msg::Opacity {
                value: Some(f64::INFINITY),
                id: None
            })
            .is_err()
        );
    }

    #[test]
    fn pin_maps_value_and_id() {
        assert_eq!(
            to_request(&Msg::Pin {
                value: None,
                id: None
            })
            .unwrap(),
            Request::Pin {
                window: None,
                value: None
            }
        );
        assert_eq!(
            to_request(&Msg::Pin {
                value: Some(true),
                id: Some(5)
            })
            .unwrap(),
            Request::Pin {
                window: Some(WindowSelector::Id(5)),
                value: Some(true)
            }
        );
    }

    #[test]
    fn bookmark_maps_list_get_set_delete() {
        assert_eq!(
            to_request(&Msg::Bookmark {
                name: None,
                x: None,
                y: None,
                delete: false
            })
            .unwrap(),
            Request::Bookmark {
                name: None,
                to: None,
                delete: false
            }
        );
        assert_eq!(
            to_request(&Msg::Bookmark {
                name: Some("home".into()),
                x: None,
                y: None,
                delete: false
            })
            .unwrap(),
            Request::Bookmark {
                name: Some("home".into()),
                to: None,
                delete: false
            }
        );
        assert_eq!(
            to_request(&Msg::Bookmark {
                name: Some("home".into()),
                x: Some(100.0),
                y: Some(-200.0),
                delete: false
            })
            .unwrap(),
            Request::Bookmark {
                name: Some("home".into()),
                to: Some((100.0, -200.0)),
                delete: false
            }
        );
        assert_eq!(
            to_request(&Msg::Bookmark {
                name: Some("home".into()),
                x: None,
                y: None,
                delete: true
            })
            .unwrap(),
            Request::Bookmark {
                name: Some("home".into()),
                to: None,
                delete: true
            }
        );
        assert!(
            to_request(&Msg::Bookmark {
                name: Some("home".into()),
                x: Some(f64::NAN),
                y: Some(0.0),
                delete: false
            })
            .is_err()
        );
    }

    #[test]
    fn screenshot_to_stdout_leaves_the_path_for_its_capture_file() {
        // Resolved against nothing, so it works from a deleted working directory.
        let req = to_request(&Msg::Screenshot {
            target: None,
            scale: 1.0,
            output: Some("-".into()),
        })
        .unwrap();
        let Request::Screenshot { path, .. } = req else {
            panic!("expected screenshot request");
        };
        assert_eq!(path, "");
    }

    #[test]
    fn screenshot_window_maps_selector() {
        let req = to_request(&Msg::Screenshot {
            target: Some(ShotTarget::Window {
                app_id: None,
                id: Some(2),
            }),
            scale: 1.0,
            output: Some("/tmp/x.png".into()),
        })
        .unwrap();
        let Request::Screenshot { target, .. } = req else {
            panic!("expected screenshot request");
        };
        assert_eq!(
            target,
            ScreenshotTarget::Window {
                window: Some(WindowSelector::Id(2))
            }
        );
    }

    #[test]
    fn region_four_ints() {
        assert_eq!(
            parse_region(&tokens("0 0 2000 1500")).unwrap(),
            (0, 0, 2000, 1500)
        );
    }

    #[test]
    fn region_negative_canvas_coords() {
        assert_eq!(
            parse_region(&tokens("-100 -200 300 400")).unwrap(),
            (-100, -200, 300, 400)
        );
    }

    #[test]
    fn region_slurp_unquoted() {
        // `$(slurp)` without quotes expands to two tokens.
        assert_eq!(
            parse_region(&tokens("1340,1135 768x361")).unwrap(),
            (1340, 1135, 768, 361)
        );
    }

    #[test]
    fn region_slurp_quoted() {
        // `"$(slurp)"` is a single token containing a space.
        let one = vec!["1340,1135 768x361".to_string()];
        assert_eq!(parse_region(&one).unwrap(), (1340, 1135, 768, 361));
    }

    #[test]
    fn region_wrong_count_errors() {
        assert!(parse_region(&tokens("0 0 100")).is_err());
        assert!(parse_region(&tokens("0 0 100 200 300")).is_err());
    }

    #[test]
    fn region_non_integer_errors() {
        assert!(parse_region(&tokens("a b c d")).is_err());
    }

    fn plain_text(response: Response) -> String {
        let mut out = Vec::new();
        print_response(&mut out, response).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn window(id: u64, app_id: &str, title: &str, is_focused: bool) -> WindowInfo {
        WindowInfo {
            id,
            app_id: app_id.into(),
            title: title.into(),
            position: [10, -20],
            size: [640, 480],
            is_focused,
            is_widget: false,
            suspended: false,
            mode: WindowMode::Normal,
            pid: None,
        }
    }

    #[test]
    fn state_plain_text() {
        let state = StateInfo {
            camera: (-960.5, 300.0),
            zoom: 0.5,
            canvas: CanvasInfo::default(),
            layout: "English (US)".into(),
            layout_short: "us".into(),
            caps_lock: true,
            num_lock: false,
            windows: vec![window(1, "foot", "~", true), window(4, "mpv", "", false)],
            fullscreen: vec![OutputFullscreen {
                id: 2,
                output: "DP-1".into(),
                app_id: "mpv".into(),
                title: "video".into(),
                pid: None,
            }],
            pinned: vec![OutputPinned {
                id: 3,
                output: "HDMI-A-1".into(),
                app_id: "pavucontrol".into(),
                title: String::new(),
                position: [20, 40],
                size: [320, 240],
                pid: None,
            }],
            layers: vec!["waybar".into()],
            canvas_layers: vec![CanvasLayerInfo {
                app_id: "drift-clock".into(),
                position: [0, 200],
                size: [311, 136],
            }],
            outputs: vec![
                OutputInfo {
                    name: "DP-1".into(),
                    camera: (-960.0, -600.0),
                    zoom: 1.0,
                    size: [1920, 1200],
                    active: true,
                    active_bookmark: None,
                },
                OutputInfo {
                    name: "HDMI-A-1".into(),
                    camera: (100.5, 0.0),
                    zoom: 0.25,
                    size: [1280, 720],
                    active: false,
                    active_bookmark: None,
                },
            ],
            active_bookmark: None,
        };
        assert_eq!(
            plain_text(Response::State(Box::new(state))),
            "camera -960.5 300\n\
             zoom 0.5\n\
             canvas infinite\n\
             layout English (US) (us)\n\
             caps_lock on\n\
             num_lock off\n\
             windows 2\n  \
             * #1 foot [10, -20] 640x480  \"~\"\n    \
             #4 mpv [10, -20] 640x480\n\
             fullscreen 1\n  \
             DP-1 #2 mpv  \"video\"\n\
             pinned 1\n  \
             HDMI-A-1 #3 pavucontrol [20, 40] 320x240\n\
             layers 1\n    \
             waybar\n\
             canvas-layers 1\n    \
             drift-clock [0, 200] 311x136\n\
             outputs 2\n  \
             * DP-1 camera -960 -600 zoom 1 1920x1200\n    \
             HDMI-A-1 camera 100.5 0 zoom 0.25 1280x720\n"
        );
    }

    #[test]
    fn state_plain_text_names_the_canvas_mode_and_its_rect() {
        let canvas_line = |canvas: CanvasInfo| {
            let state = StateInfo {
                camera: (0.0, 0.0),
                zoom: 1.0,
                canvas,
                layout: String::new(),
                layout_short: String::new(),
                caps_lock: false,
                num_lock: false,
                windows: vec![],
                fullscreen: vec![],
                pinned: vec![],
                layers: vec![],
                canvas_layers: vec![],
                outputs: vec![],
                active_bookmark: None,
            };
            plain_text(Response::State(Box::new(state)))
                .lines()
                .nth(2)
                .unwrap()
                .to_string()
        };
        assert_eq!(canvas_line(CanvasInfo::default()), "canvas infinite");
        assert_eq!(
            canvas_line(CanvasInfo {
                mode: CanvasMode::Fixed,
                position: Some([0, 0]),
                size: Some([4001, 3000]),
            }),
            "canvas fixed [0, 0] 4001x3000"
        );
        assert_eq!(
            canvas_line(CanvasInfo {
                mode: CanvasMode::Windows,
                ..CanvasInfo::default()
            }),
            "canvas windows"
        );
    }

    #[test]
    fn bindings_plain_text() {
        let binding = |trigger: &str, context: Option<&str>, action: &str| BindingInfo {
            trigger: trigger.into(),
            context: context.map(Into::into),
            action: action.into(),
        };
        let bindings = BindingsInfo {
            mod_key: "super".into(),
            keys: vec![binding("super+Return", None, "exec-terminal")],
            taps: vec![],
            mouse: vec![binding("super+left", Some("on-window"), "move-window")],
            gestures: vec![binding("3-finger-swipe", None, "pan-viewport")],
            touch: vec![binding("1-finger-swipe", Some("on-canvas"), "pan-viewport")],
        };
        assert_eq!(
            plain_text(Response::Bindings(bindings)),
            "mod super\n\
             keys\n  \
             super+Return = exec-terminal\n\
             taps\n\
             mouse\n  \
             super+left [on-window] = move-window\n\
             gestures\n  \
             3-finger-swipe = pan-viewport\n\
             touch\n  \
             1-finger-swipe [on-canvas] = pan-viewport\n"
        );
    }

    #[test]
    fn relaunch_command_plain_text_is_the_command_alone() {
        let labelled = RelaunchCommandInfo {
            command: tokens("kitty nvim notes.md"),
            label: Some("notes".into()),
        };
        assert_eq!(
            plain_text(Response::RelaunchCommand(Some(labelled))),
            "kitty nvim notes.md\n"
        );
        assert_eq!(plain_text(Response::RelaunchCommand(None)), "\n");
    }

    #[test]
    fn cursor_plain_text_leaves_the_canvas_point_out() {
        let cursor = Response::Cursor {
            x: 2600.5,
            y: 12.0,
            output: "DP-1".into(),
            canvas: Some(CanvasPoint { x: -40.5, y: 310.0 }),
        };
        assert_eq!(plain_text(cursor), "2600.5 12 DP-1\n");
    }

    #[test]
    fn json_reply_is_pretty_with_a_trailing_newline() {
        let mut out = Vec::new();
        print_json(&mut out, &Ok(Response::Zoom(0.5))).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\n  \"Ok\": {\n    \"Zoom\": 0.5\n  }\n}\n"
        );
    }

    struct ClosedPipe;

    impl std::io::Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_closed_pipe_is_an_error_not_a_panic() {
        let err = print_json(&mut ClosedPipe, &Ok(Response::Ok)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);

        let event = b"{\"State\":{}}\n";
        let err = stream_events(&event[..], &mut ClosedPipe, true).unwrap_err();
        let err = err.downcast::<std::io::Error>().unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
    }
}
