//! Shared IPC protocol types for the compositor and the `driftwm msg` client.
//!
//! The transport is line-delimited JSON over a Unix socket: one `Request` per
//! line, one `Reply` per line. Keeping it JSON means the socket is debuggable
//! with `socat` and usable from any scripting language, not just `driftwm msg`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use driftwm::canvas::PinEdge;
use serde::{Deserialize, Serialize};

/// Selects a window: by stable id (JSON number) or case-insensitive `app_id`
/// substring (JSON string). Untagged, so the wire form is just `5` or `"term"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WindowSelector {
    Id(u64),
    AppId(String),
}

/// A command from a client to the compositor. Variants carrying `Option<_>` read
/// when `None` and write when `Some`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Request {
    /// Coordinates are the viewport center, Y-up.
    Camera(Option<(f64, f64)>),
    /// Set value is clamped to the `[zoom]` range.
    Zoom(Option<f64>),
    /// `short` reports the configured `input.keyboard.layout` code for the active
    /// group (e.g. `ru`) instead of the full XKB display name (e.g. `Russian`).
    Layout {
        short: bool,
    },
    /// The pointer in the global output layout (screen space, not canvas), plus
    /// the output it is on and, unless the session is locked, its canvas point.
    Cursor,
    State,
    /// The effective keyboard, tap, mouse, gesture and touch bindings: built-in
    /// defaults merged with the user's config, as currently loaded.
    Bindings,
    /// Sizes of the compositor's leak-prone internal collections, keyed by
    /// field name. A debug/introspection endpoint — the keys are unstable
    /// implementation detail, not a compatibility surface.
    DebugCounters,
    /// Switches the connection to push mode: after the `Ok` reply the server
    /// writes one [`Event`] line immediately and another on every rendered frame
    /// while state keeps changing. The ~10 Hz throttle governs only the state
    /// file, not these events.
    Subscribe,
    /// Focus a window when `Some` (by [`WindowSelector`]); read the focused
    /// window's `app_id` when `None`.
    Focus(Option<WindowSelector>),
    /// Move or query a window. `window` `None` targets the focused window; `to`
    /// `None` reads the position instead of setting it. Coordinates are
    /// visible-frame center, Y-up (the window-rule convention).
    Move {
        #[serde(default)]
        window: Option<WindowSelector>,
        #[serde(default)]
        to: Option<(i64, i64)>,
    },
    /// Resize or query a window. `window` `None` targets the focused window;
    /// `to` `None` reads the size instead of setting it. Dimensions are the
    /// window's visible frame in canvas units — the client's content plus any
    /// compositor-drawn title bar and border — and a set is clamped to the
    /// client's declared minimum and maximum, which apply to the content inside
    /// that frame.
    Resize {
        #[serde(default)]
        window: Option<WindowSelector>,
        #[serde(default)]
        to: Option<(i32, i32)>,
    },
    /// Get or set a window's opacity. `window` `None` targets the focused
    /// window; `value` `None` reads instead of setting it. The value is `0.0`
    /// (transparent) to `1.0` (opaque); a window with no stored rule reads `1.0`.
    Opacity {
        #[serde(default)]
        window: Option<WindowSelector>,
        #[serde(default)]
        value: Option<f64>,
    },
    /// Get or set whether a window is pinned to the screen. `window` `None`
    /// targets the focused window; `value` `None` reads instead of setting it.
    Pin {
        #[serde(default)]
        window: Option<WindowSelector>,
        #[serde(default)]
        value: Option<bool>,
    },
    /// Get or set whether a window is click-through. `window` `None` targets the
    /// focused window; `value` `None` reads instead of setting it.
    ClickThrough {
        #[serde(default)]
        window: Option<WindowSelector>,
        #[serde(default)]
        value: Option<bool>,
    },
    /// Close a window (the focused one when `None`); errors when nothing matches.
    Close(Option<WindowSelector>),
    /// Suspend a window (the focused one when `None`) — routes through the same
    /// path as the `suspend-window` action, targeted at the selected window.
    Suspend(Option<WindowSelector>),
    /// Relaunch a suspended window (the focused stand-in when `None`).
    Relaunch(Option<WindowSelector>),
    /// Get, set, or clear the command a window relaunches with. With no
    /// `window`, the first of `pids` (the caller's ancestors, nearest first)
    /// that owns any window decides: its one window that can become a stand-in
    /// (no widget or dialog) is the target, and none or several is an error.
    /// `command` sets, replacing any earlier `label` with this one; `clear`
    /// removes both, and neither gets. A `label` needs a `command`. Live
    /// windows and suspended stand-ins both qualify.
    RelaunchCommand {
        #[serde(default)]
        window: Option<WindowSelector>,
        #[serde(default)]
        pids: Vec<u32>,
        #[serde(default)]
        command: Option<Vec<String>>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        clear: bool,
    },
    /// Run a config action by its config-grammar string, e.g. `"switch-layout
    /// next"`. Any keybindable action is reachable, so one-shot ops live here
    /// rather than as their own commands.
    Action(String),
    /// List, get, set, or delete bookmarks (name → canvas point, Y-up). All
    /// fields default: no `name` + `!delete` lists all; `name` alone gets; `name`
    /// + `to` sets/creates; `delete` + `name` removes. Never touches zoom.
    Bookmark {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        to: Option<(f64, f64)>,
        #[serde(default)]
        delete: bool,
    },
    /// Capture to a PNG at `path` (absolute), at `scale` pixels per canvas unit.
    /// Windows render with full chrome; `region`/`all` include the background, a
    /// `window` capture stays transparent (see [`ScreenshotTarget`]).
    Screenshot {
        target: ScreenshotTarget,
        scale: f64,
        path: String,
    },
}

/// What a [`Request::Screenshot`] captures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ScreenshotTarget {
    /// The active output's current viewport on the canvas — what's visible there
    /// (the default for a bare `screenshot`). Panels/layer-shells are excluded.
    Viewport,
    /// A single window (the focused one when `window` is `None`), isolated on
    /// transparency.
    Window {
        #[serde(default)]
        window: Option<WindowSelector>,
    },
    /// The bounding box of all non-widget windows.
    All,
    /// An explicit rectangle. Canvas coords are center/Y-up (the window-rule
    /// convention); with `from_screen`, `(x, y, w, h)` is an output-screen pixel
    /// rect (e.g. from `slurp`) mapped to the canvas via the active viewport.
    Region {
        x: i64,
        y: i64,
        w: i32,
        h: i32,
        from_screen: bool,
    },
}

/// A successful reply payload. Pairs with [`Request`] variants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Response {
    Camera {
        x: f64,
        y: f64,
    },
    Zoom(f64),
    Layout(String),
    Cursor {
        x: f64,
        y: f64,
        output: String,
        /// Absent while the session is locked: the lock screen covers the
        /// canvas, so the pointer has no place on it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        canvas: Option<CanvasPoint>,
    },
    /// Boxed so the whole-state snapshot doesn't bloat every other (tiny)
    /// reply variant. Serde-transparent, so the wire shape is unchanged.
    State(Box<StateInfo>),
    DebugCounters(BTreeMap<String, usize>),
    Bindings(BindingsInfo),
    Focused(Option<FocusedWindow>),
    /// Visible-frame center, Y-up coordinates.
    Position {
        x: i64,
        y: i64,
    },
    /// A window's visible frame size — content plus title bar and border. On a
    /// set this is what was *requested* of the client after clamping, not a size
    /// it has necessarily committed — the one reply in this protocol echoing a
    /// request rather than compositor state.
    Size {
        width: i32,
        height: i32,
    },
    /// A window's opacity in `0.0`–`1.0`.
    Opacity(f64),
    /// Whether a window is pinned to the screen.
    Pin(bool),
    /// Whether a window is click-through.
    ClickThrough(bool),
    /// A written screenshot: absolute `path` and pixel dimensions.
    Screenshot {
        path: String,
        width: u32,
        height: u32,
    },
    /// A window's relaunch command; `None` when it relaunches from its
    /// `.desktop` entry.
    RelaunchCommand(Option<RelaunchCommandInfo>),
    /// Every bookmark, name → [x, y] (Y-up), sorted by name.
    Bookmarks(BTreeMap<String, [f64; 2]>),
    /// One bookmark's canvas point (Y-up), echoed on get and set.
    Bookmark {
        x: f64,
        y: f64,
    },
    Ok,
}

/// The result of a request: `Ok(Response)` or a human-readable error string.
pub type Reply = Result<Response, String>;

/// The payload of a [`Response::RelaunchCommand`] reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelaunchCommandInfo {
    pub command: Vec<String>,
    /// Written as `null` when unset, so the reply always has both keys.
    pub label: Option<String>,
}

/// One binding in a [`Response::Bindings`] reply, in config syntax.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingInfo {
    /// The trigger as written in the config, e.g. `super+Return` or `super+left`.
    pub trigger: String,
    /// `on-window` or `on-canvas` for a mouse, gesture or touch binding limited
    /// to one; absent for keys, taps and bindings that apply everywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// The action as written in the config, e.g. `focus-nearest up`.
    pub action: String,
}

/// The payload of a [`Response::Bindings`] reply. Each list is sorted by trigger
/// so the reply is stable across runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingsInfo {
    /// The key `super`, `alt` or `mod3` that `mod` stands for in the config.
    pub mod_key: String,
    pub keys: Vec<BindingInfo>,
    /// Bare modifier chords that fire when released with no other key pressed.
    pub taps: Vec<BindingInfo>,
    pub mouse: Vec<BindingInfo>,
    /// Trackpad gestures (`[gestures]`).
    #[serde(default)]
    pub gestures: Vec<BindingInfo>,
    /// Touchscreen gestures (`[touch]`); their triggers carry no modifiers.
    #[serde(default)]
    pub touch: Vec<BindingInfo>,
}

/// A canvas point, Y-up: the convention `move`, `camera` and window rules take.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CanvasPoint {
    pub x: f64,
    pub y: f64,
}

/// The focused window in a [`Response::Focused`] reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FocusedWindow {
    pub id: u64,
    pub app_id: Option<String>,
}

/// The full compositor state snapshot: the payload of a [`Response::State`]
/// reply and of a subscription [`Event::State`]. Whole-state, so a subscriber
/// can diff or re-render from each snapshot without tracking granular events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateInfo {
    pub camera: (f64, f64),
    pub zoom: f64,
    #[serde(default)]
    pub canvas: CanvasInfo,
    /// Active keyboard layout, full XKB name (e.g. `English (US)`).
    #[serde(default)]
    pub layout: String,
    /// The configured layout code for the active group (e.g. `us`).
    #[serde(default)]
    pub layout_short: String,
    #[serde(default)]
    pub caps_lock: bool,
    #[serde(default)]
    pub num_lock: bool,
    pub windows: Vec<WindowInfo>,
    /// Fullscreen + screen-pinned windows, which live in screen space and
    /// are therefore excluded from `windows` (canvas coords). Empty when none.
    #[serde(default)]
    pub fullscreen: Vec<OutputFullscreen>,
    #[serde(default)]
    pub pinned: Vec<OutputPinned>,
    /// Namespaces of screen-space layer-shell surfaces (bars, OSKs,
    /// overlays) — the `namespace` a layer rule matches them by.
    #[serde(default)]
    pub layers: Vec<String>,
    /// Those of [`Self::layers`] that a rule hides from captures. Absent when
    /// there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncaptured_layers: Vec<String>,
    #[serde(default)]
    pub canvas_layers: Vec<CanvasLayerInfo>,
    /// Per-output camera state. `camera` is the viewport center, Y-up, like
    /// the top-level `camera`.
    #[serde(default)]
    pub outputs: Vec<OutputInfo>,
    /// The focused output's active bookmark — the bookmark nearest its usable
    /// center among those visible, or `None` when no bookmark is in view. The
    /// same value the ext-workspace-v1 protocol marks `active`.
    #[serde(default)]
    pub active_bookmark: Option<String>,
}

/// The canvas in the `state` reply: the `[canvas] size` mode and, when the
/// canvas has edges, its rect as a window's frame is given: `position` the
/// centre, Y-up, and `size`. Both are left out when it has none.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct CanvasInfo {
    pub mode: CanvasMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[i64; 2]>,
    /// i64, unlike a window's: a canvas can be wider than any window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<[i64; 2]>,
}

/// Which of `[canvas] size`'s shapes is configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CanvasMode {
    /// `"infinite"`.
    #[default]
    Infinite,
    /// `[width, height]`.
    Fixed,
    /// `"windows"`.
    Windows,
}

/// One output's viewport in the `state` reply. `camera` is the viewport
/// center, Y-up; `size` is the output's logical size.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputInfo {
    pub name: String,
    pub camera: (f64, f64),
    pub zoom: f64,
    pub size: [i32; 2],
    pub active: bool,
    /// This output's active bookmark (nearest visible to its usable center),
    /// or `None` when no bookmark is in view.
    #[serde(default)]
    pub active_bookmark: Option<String>,
}

/// A line pushed to a subscribed connection. Not wrapped in a `Reply` —
/// events are one-way and can't fail per-request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    State(StateInfo),
}

/// Which compositor-side size mode a canvas window is in. Fullscreen and
/// pinned windows are reported in their own arrays, so every `windows[]`
/// entry is exactly one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WindowMode {
    #[default]
    Normal,
    /// `maximize-window` or `maximize-window-snapped`.
    Fit,
    /// `fill-window`.
    Fill,
}

/// One window in the canvas inventory. `position` and `size` describe the
/// window's **visible frame** — content plus any compositor-drawn title bar and
/// border — with `position` its center, Y-up.
///
/// Shared by the IPC [`Response::State`] payload and the
/// `$XDG_RUNTIME_DIR/driftwm/state` file so the two representations can't drift.
/// `id` is the compositor-session-stable window handle, usable as
/// [`WindowSelector::Id`] to target this window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: u64,
    pub app_id: String,
    pub title: String,
    pub position: [i64; 2],
    pub size: [i32; 2],
    pub is_focused: bool,
    pub is_widget: bool,
    /// A compositor-drawn stand-in for a suspended window (no live client).
    /// `position`/`size` describe its canvas frame — a stand-in always wears a
    /// title bar — and the `id` selector focuses, moves, or dismisses it.
    #[serde(default)]
    pub suspended: bool,
    /// The compositor's own fit/fill record — see [`WindowMode`].
    #[serde(default)]
    pub mode: WindowMode,
    /// Pointer, touch and pen reach what is behind the window.
    #[serde(default)]
    pub click_through: bool,
    /// `false` when a rule hides the window from captures. Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<bool>,
    /// The PID of the process that opened the window's Wayland connection, from
    /// the socket's credentials. Absent with no client: a stand-in, or a window
    /// whose client is already gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// A fullscreen window in the IPC `state` reply — one per fullscreened output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputFullscreen {
    pub id: u64,
    pub output: String,
    pub app_id: String,
    pub title: String,
    /// As [`WindowInfo::capture`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<bool>,
    /// As [`WindowInfo::pid`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// A screen-pinned window in the IPC `state` reply. `position` is what a rule's
/// `position` takes for the visible frame: from `edge` inwards, or without one
/// the frame's center (output-center origin, Y-up). `size` is that frame, in
/// pixels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputPinned {
    pub id: u64,
    pub output: String,
    pub app_id: String,
    pub title: String,
    /// What a rule's `pinned_to_screen` takes. Absent for `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<PinEdge>,
    pub position: [i32; 2],
    pub size: [i32; 2],
    /// As [`WindowInfo::click_through`].
    #[serde(default)]
    pub click_through: bool,
    /// As [`WindowInfo::capture`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<bool>,
    /// As [`WindowInfo::pid`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// A canvas-positioned layer surface, shared by the IPC `state` reply and the
/// state file's `canvas_layers=` line. `app_id` is the layer-shell namespace;
/// `position` uses rule coordinates (Y-up, frame-centered), like [`WindowInfo`],
/// and `size` includes the per-rule border a layer can opt into — a layer never
/// wears a title bar. The top-left anchor is frozen at map time while the center
/// is derived from the *current* size, so for a surface that grew after
/// mapping the reported center drifts from the rule that placed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanvasLayerInfo {
    pub app_id: String,
    pub position: [i64; 2],
    pub size: [i32; 2],
    /// As [`WindowInfo::capture`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<bool>,
}

/// Path to the IPC socket for a given `WAYLAND_DISPLAY` name:
/// `$XDG_RUNTIME_DIR/driftwm/ipc-<wayland_display>.sock`. With no
/// `XDG_RUNTIME_DIR` there is no private directory to put it in, so this is an
/// error rather than a fallback into a shared one.
///
/// Deriving the name from the wayland display lets each compositor instance own
/// a distinct socket and lets `driftwm msg` auto-target the session it runs in.
pub fn socket_path(wayland_display: &str) -> Result<PathBuf, String> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .ok_or("XDG_RUNTIME_DIR is not set, so there is no IPC socket directory")?;
    Ok(socket_path_in(Path::new(&dir), wayland_display))
}

/// [`socket_path`] under an explicit runtime directory.
pub fn socket_path_in(runtime_dir: &Path, wayland_display: &str) -> PathBuf {
    runtime_dir
        .join("driftwm")
        .join(format!("ipc-{wayland_display}.sock"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip<T>(value: &T)
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        let json = serde_json::to_string(value).unwrap();
        let back: T = serde_json::from_str(&json).unwrap();
        assert_eq!(value, &back);
    }

    #[test]
    fn request_roundtrip() {
        for r in [
            Request::Camera(None),
            Request::Camera(Some((100.0, -200.0))),
            Request::Zoom(Some(2.0)),
            Request::Layout { short: false },
            Request::Layout { short: true },
            Request::Cursor,
            Request::State,
            Request::Bindings,
            Request::DebugCounters,
            Request::Subscribe,
            Request::Focus(None),
            Request::Focus(Some(WindowSelector::AppId("alacritty".into()))),
            Request::Focus(Some(WindowSelector::Id(5))),
            Request::Move {
                window: None,
                to: None,
            },
            Request::Move {
                window: None,
                to: Some((0, 0)),
            },
            Request::Move {
                window: Some(WindowSelector::Id(3)),
                to: None,
            },
            Request::Move {
                window: Some(WindowSelector::AppId("foot".into())),
                to: Some((100, 200)),
            },
            Request::Resize {
                window: None,
                to: None,
            },
            Request::Resize {
                window: None,
                to: Some((800, 600)),
            },
            Request::Resize {
                window: Some(WindowSelector::Id(3)),
                to: None,
            },
            Request::Resize {
                window: Some(WindowSelector::AppId("foot".into())),
                to: Some((800, 600)),
            },
            Request::Opacity {
                window: None,
                value: None,
            },
            Request::Opacity {
                window: None,
                value: Some(0.5),
            },
            Request::Opacity {
                window: Some(WindowSelector::Id(3)),
                value: None,
            },
            Request::Opacity {
                window: Some(WindowSelector::AppId("foot".into())),
                value: Some(0.75),
            },
            Request::Pin {
                window: None,
                value: None,
            },
            Request::Pin {
                window: Some(WindowSelector::Id(3)),
                value: Some(true),
            },
            Request::Pin {
                window: Some(WindowSelector::AppId("foot".into())),
                value: Some(false),
            },
            Request::ClickThrough {
                window: Some(WindowSelector::Id(3)),
                value: Some(true),
            },
            Request::Close(None),
            Request::Close(Some(WindowSelector::Id(7))),
            Request::Suspend(None),
            Request::Suspend(Some(WindowSelector::Id(4))),
            Request::Relaunch(None),
            Request::Relaunch(Some(WindowSelector::AppId("foot".into()))),
            Request::Action("switch-layout next".into()),
            Request::RelaunchCommand {
                window: None,
                pids: vec![42, 7],
                command: Some(vec!["kitty".into(), "claude".into()]),
                label: None,
                clear: false,
            },
            Request::RelaunchCommand {
                window: Some(WindowSelector::Id(5)),
                pids: vec![],
                command: Some(vec!["kitty".into(), "nvim".into()]),
                label: Some("notes".into()),
                clear: false,
            },
            Request::RelaunchCommand {
                window: Some(WindowSelector::Id(3)),
                pids: vec![],
                command: None,
                label: None,
                clear: true,
            },
            Request::Bookmark {
                name: None,
                to: None,
                delete: false,
            },
            Request::Bookmark {
                name: Some("home".into()),
                to: None,
                delete: false,
            },
            Request::Bookmark {
                name: Some("home".into()),
                to: Some((100.0, -200.0)),
                delete: false,
            },
            Request::Bookmark {
                name: Some("home".into()),
                to: None,
                delete: true,
            },
            Request::Screenshot {
                target: ScreenshotTarget::Viewport,
                scale: 1.0,
                path: "/tmp/view.png".into(),
            },
            Request::Screenshot {
                target: ScreenshotTarget::Window { window: None },
                scale: 2.0,
                path: "/tmp/shot.png".into(),
            },
            Request::Screenshot {
                target: ScreenshotTarget::Window {
                    window: Some(WindowSelector::Id(2)),
                },
                scale: 2.0,
                path: "/tmp/shot.png".into(),
            },
            Request::Screenshot {
                target: ScreenshotTarget::Region {
                    x: -100,
                    y: 200,
                    w: 640,
                    h: 480,
                    from_screen: true,
                },
                scale: 1.0,
                path: "/tmp/region.png".into(),
            },
        ] {
            roundtrip(&r);
        }
    }

    #[test]
    fn selector_wire_forms_parse() {
        // Untagged: a bare string is an app_id, a bare number an id, null none.
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"Focus":"term"}"#).unwrap(),
            Request::Focus(Some(WindowSelector::AppId("term".into())))
        );
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"Focus":5}"#).unwrap(),
            Request::Focus(Some(WindowSelector::Id(5)))
        );
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"Focus":null}"#).unwrap(),
            Request::Focus(None)
        );
        // Move fields both default when omitted.
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"Move":{}}"#).unwrap(),
            Request::Move {
                window: None,
                to: None
            }
        );
        // Resize likewise: bare `{}` reads the focused window's size.
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"Resize":{}}"#).unwrap(),
            Request::Resize {
                window: None,
                to: None
            }
        );
        // Opacity fields both default too: bare `{}` is the focused-window read.
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"Opacity":{}}"#).unwrap(),
            Request::Opacity {
                window: None,
                value: None
            }
        );
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"Opacity":{"window":5,"value":0.5}}"#).unwrap(),
            Request::Opacity {
                window: Some(WindowSelector::Id(5)),
                value: Some(0.5)
            }
        );
        // Pin fields both default too: bare `{}` is the focused-window read.
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"Pin":{}}"#).unwrap(),
            Request::Pin {
                window: None,
                value: None
            }
        );
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"Pin":{"window":5,"value":true}}"#).unwrap(),
            Request::Pin {
                window: Some(WindowSelector::Id(5)),
                value: Some(true)
            }
        );
        // And the ClickThrough fields.
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"ClickThrough":{}}"#).unwrap(),
            Request::ClickThrough {
                window: None,
                value: None
            }
        );
        // Screenshot window target defaults its selector too.
        assert_eq!(
            serde_json::from_str::<ScreenshotTarget>(r#"{"Window":{}}"#).unwrap(),
            ScreenshotTarget::Window { window: None }
        );
    }

    fn sample_state() -> StateInfo {
        StateInfo {
            camera: (0.0, 0.0),
            zoom: 1.0,
            canvas: CanvasInfo {
                mode: CanvasMode::Fixed,
                position: Some([0, 0]),
                size: Some([8000, 6000]),
            },
            layout: "English (US)".into(),
            layout_short: "us".into(),
            caps_lock: false,
            num_lock: true,
            windows: vec![WindowInfo {
                id: 1,
                app_id: "foo".into(),
                title: "bar".into(),
                position: [10, -20],
                size: [640, 480],
                is_focused: true,
                is_widget: false,
                suspended: false,
                mode: WindowMode::Normal,
                click_through: false,
                capture: Some(false),
                pid: Some(4242),
            }],
            fullscreen: vec![OutputFullscreen {
                id: 2,
                output: "DP-1".into(),
                app_id: "mpv".into(),
                title: "video".into(),
                capture: Some(false),
                pid: Some(4343),
            }],
            pinned: vec![OutputPinned {
                id: 3,
                output: "HDMI-A-1".into(),
                app_id: "pavucontrol".into(),
                title: "Volume".into(),
                edge: Some(PinEdge::BottomRight),
                position: [20, 40],
                size: [320, 240],
                click_through: true,
                capture: None,
                pid: Some(4444),
            }],
            layers: vec!["waybar".into()],
            uncaptured_layers: vec!["waybar".into()],
            canvas_layers: vec![CanvasLayerInfo {
                app_id: "drift-clock".into(),
                position: [0, 200],
                size: [311, 136],
                capture: Some(false),
            }],
            outputs: vec![OutputInfo {
                name: "DP-1".into(),
                camera: (-960.0, -600.0),
                zoom: 1.0,
                size: [1920, 1200],
                active: true,
                active_bookmark: Some("home".into()),
            }],
            active_bookmark: Some("home".into()),
        }
    }

    #[test]
    fn reply_roundtrip() {
        let replies: Vec<Reply> = vec![
            Ok(Response::Camera { x: 1.0, y: 2.0 }),
            Ok(Response::Zoom(1.5)),
            Ok(Response::Cursor {
                x: 2600.5,
                y: 12.0,
                output: "DP-1".into(),
                canvas: Some(CanvasPoint { x: -40.5, y: 310.0 }),
            }),
            Ok(Response::Cursor {
                x: 2600.5,
                y: 12.0,
                output: "DP-1".into(),
                canvas: None,
            }),
            Ok(Response::State(Box::new(sample_state()))),
            Ok(Response::Bindings(BindingsInfo {
                mod_key: "super".into(),
                keys: vec![BindingInfo {
                    trigger: "super+Return".into(),
                    context: None,
                    action: "exec-terminal".into(),
                }],
                taps: vec![],
                mouse: vec![BindingInfo {
                    trigger: "super+left".into(),
                    context: Some("on-window".into()),
                    action: "move-window".into(),
                }],
                gestures: vec![BindingInfo {
                    trigger: "super+3-finger-swipe".into(),
                    context: None,
                    action: "focus-nearest".into(),
                }],
                touch: vec![BindingInfo {
                    trigger: "1-finger-swipe".into(),
                    context: Some("on-canvas".into()),
                    action: "pan-viewport".into(),
                }],
            })),
            Ok(Response::DebugCounters(
                [("stage_entries".to_string(), 2usize)]
                    .into_iter()
                    .collect(),
            )),
            Ok(Response::Focused(None)),
            Ok(Response::Focused(Some(FocusedWindow {
                id: 5,
                app_id: Some("foot".into()),
            }))),
            Ok(Response::Size {
                width: 800,
                height: 600,
            }),
            Ok(Response::Opacity(0.5)),
            Ok(Response::Pin(true)),
            Ok(Response::ClickThrough(true)),
            Ok(Response::RelaunchCommand(Some(RelaunchCommandInfo {
                command: vec!["kitty".into(), "claude".into()],
                label: Some("notes".into()),
            }))),
            Ok(Response::RelaunchCommand(Some(RelaunchCommandInfo {
                command: vec!["kitty".into()],
                label: None,
            }))),
            Ok(Response::RelaunchCommand(None)),
            Ok(Response::Bookmark {
                x: 100.0,
                y: -200.0,
            }),
            Ok(Response::Bookmarks(
                [("home".to_string(), [0.0, 0.0])].into_iter().collect(),
            )),
            Ok(Response::Ok),
            Err("no focused window".into()),
        ];
        for reply in &replies {
            let json = serde_json::to_string(reply).unwrap();
            let back: Reply = serde_json::from_str(&json).unwrap();
            assert_eq!(reply, &back);
        }
    }

    #[test]
    fn event_roundtrip() {
        roundtrip(&Event::State(sample_state()));
    }

    /// The `State` reply serializes as `{"State":{...}}` with every field present.
    #[test]
    fn state_response_wire_shape() {
        let json = serde_json::to_value(Response::State(Box::new(sample_state()))).unwrap();
        let obj = json
            .get("State")
            .expect("State serializes as {\"State\":{...}}");
        for key in [
            "camera",
            "zoom",
            "canvas",
            "layout",
            "layout_short",
            "windows",
            "fullscreen",
            "pinned",
            "layers",
            "canvas_layers",
            "outputs",
        ] {
            assert!(obj.get(key).is_some(), "missing key {key}");
        }
        assert_eq!(obj["windows"][0]["mode"], "Normal");
    }

    /// The documented `canvas` shapes: the rect's keys are left out while the
    /// canvas has none, and a reply from a compositor without the key reads
    /// infinite.
    #[test]
    fn canvas_wire_contract() {
        let mut state = sample_state();
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(
            json["canvas"].to_string(),
            r#"{"mode":"Fixed","position":[0,0],"size":[8000,6000]}"#
        );

        state.canvas = CanvasInfo::default();
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["canvas"].to_string(), r#"{"mode":"Infinite"}"#);

        state.canvas.mode = CanvasMode::Windows;
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["canvas"].to_string(), r#"{"mode":"Windows"}"#);

        let older: StateInfo =
            serde_json::from_str(r#"{"camera":[0.0,0.0],"zoom":1.0,"windows":[]}"#).unwrap();
        assert_eq!(older.canvas, CanvasInfo::default());
    }

    /// `pid` is a plain number when the window has a client, left out for a
    /// stand-in, and a reply from a compositor without the field still parses.
    #[test]
    fn window_pid_wire_contract() {
        let mut state = sample_state();
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["windows"][0]["pid"], 4242);

        state.windows[0].pid = None;
        let json = serde_json::to_value(&state).unwrap();
        assert!(json["windows"][0].get("pid").is_none());

        let older: WindowInfo = serde_json::from_str(
            r#"{"id":1,"app_id":"foot","title":"~","position":[0,0],"size":[1,1],
                "is_focused":false,"is_widget":false}"#,
        )
        .unwrap();
        assert_eq!(older.pid, None);
    }

    /// The documented `cursor` reply: `canvas` nests as an `{x, y}` object, is
    /// left out entirely while locked, and a reply without it still parses.
    #[test]
    fn cursor_canvas_wire_contract() {
        let reply: Reply = Ok(Response::Cursor {
            x: 2600.5,
            y: 12.0,
            output: "DP-1".into(),
            canvas: Some(CanvasPoint { x: -40.5, y: 310.0 }),
        });
        assert_eq!(
            serde_json::to_string(&reply).unwrap(),
            r#"{"Ok":{"Cursor":{"x":2600.5,"y":12.0,"output":"DP-1","canvas":{"x":-40.5,"y":310.0}}}}"#
        );

        let locked: Reply = Ok(Response::Cursor {
            x: 2600.5,
            y: 12.0,
            output: "DP-1".into(),
            canvas: None,
        });
        let json = serde_json::to_string(&locked).unwrap();
        assert_eq!(
            json,
            r#"{"Ok":{"Cursor":{"x":2600.5,"y":12.0,"output":"DP-1"}}}"#
        );

        let parsed: Reply = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, locked);
    }

    /// Canvas positions cross the wire as i64: a number past the i32 range,
    /// and its negative, come back exactly from a request, a reply and a state
    /// snapshot, in both window and canvas-layer positions.
    #[test]
    fn canvas_positions_round_trip_far_past_i32() {
        let far = 9_000_000_000_000_001_i64;
        let request = Request::Move {
            window: None,
            to: Some((far, -far)),
        };
        let json = serde_json::to_string(&request).unwrap();
        assert!(
            json.contains("[9000000000000001,-9000000000000001]"),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), request);
        roundtrip(&Request::Screenshot {
            target: ScreenshotTarget::Region {
                x: -far,
                y: far,
                w: 640,
                h: 480,
                from_screen: false,
            },
            scale: 1.0,
            path: "/abs/shot.png".into(),
        });

        let reply: Reply = Ok(Response::Position { x: far, y: -far });
        assert_eq!(
            serde_json::to_string(&reply).unwrap(),
            r#"{"Ok":{"Position":{"x":9000000000000001,"y":-9000000000000001}}}"#
        );
        roundtrip(&reply);

        let mut state = sample_state();
        state.windows[0].position = [far, -far];
        state.canvas_layers[0].position = [-far, far];
        roundtrip(&state);
    }

    /// Small positions keep the exact text the docs show.
    #[test]
    fn small_positions_keep_their_wire_text() {
        assert_eq!(
            serde_json::to_string(&Ok::<_, String>(Response::Position { x: 100, y: 200 })).unwrap(),
            r#"{"Ok":{"Position":{"x":100,"y":200}}}"#
        );
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"Move":{"window":5,"to":[100,200]}}"#).unwrap(),
            Request::Move {
                window: Some(WindowSelector::Id(5)),
                to: Some((100, 200)),
            }
        );
        let json = serde_json::to_string(&sample_state()).unwrap();
        assert!(json.contains(r#""position":[10,-20]"#), "{json}");
        assert!(json.contains(r#""position":[0,200]"#), "{json}");
    }

    /// The documented `relaunch-command` shapes: an unset label is written as
    /// `null` rather than left out, and a request names only what it uses.
    #[test]
    fn relaunch_command_wire_contract() {
        let reply = |command: &[&str], label: Option<&str>| -> String {
            let info = RelaunchCommandInfo {
                command: command.iter().map(|w| w.to_string()).collect(),
                label: label.map(String::from),
            };
            serde_json::to_string(&Ok::<_, String>(Response::RelaunchCommand(Some(info)))).unwrap()
        };
        assert_eq!(
            reply(&["kitty", "claude"], Some("notes")),
            r#"{"Ok":{"RelaunchCommand":{"command":["kitty","claude"],"label":"notes"}}}"#
        );
        assert_eq!(
            reply(&["kitty"], None),
            r#"{"Ok":{"RelaunchCommand":{"command":["kitty"],"label":null}}}"#
        );
        assert_eq!(
            serde_json::to_string(&Ok::<_, String>(Response::RelaunchCommand(None))).unwrap(),
            r#"{"Ok":{"RelaunchCommand":null}}"#
        );
        assert_eq!(
            serde_json::from_str::<Request>(
                r#"{"RelaunchCommand":{"window":5,"command":["kitty","claude"],"label":"notes"}}"#
            )
            .unwrap(),
            Request::RelaunchCommand {
                window: Some(WindowSelector::Id(5)),
                pids: vec![],
                command: Some(vec!["kitty".into(), "claude".into()]),
                label: Some("notes".into()),
                clear: false,
            }
        );
    }

    /// The documented wire contract for `mode`: `Fit`/`Fill` serialize to those
    /// exact JSON strings, not a `rename_all`-cased or wrapped variant.
    #[test]
    fn window_mode_wire_strings() {
        assert_eq!(serde_json::to_value(WindowMode::Fit).unwrap(), "Fit");
        assert_eq!(serde_json::to_value(WindowMode::Fill).unwrap(), "Fill");
    }

    /// docs/ipc.md promises the pushed `State` event payload is identical to
    /// the `state` reply's. The inner `StateInfo` is shared by construction,
    /// but the `State` wire key comes from two independently-named enum
    /// variants — pin them together.
    #[test]
    fn event_payload_matches_state_reply() {
        let response = serde_json::to_value(Response::State(Box::new(sample_state()))).unwrap();
        let event = serde_json::to_value(Event::State(sample_state())).unwrap();
        assert_eq!(response.get("State"), event.get("State"));
        assert!(response.get("State").is_some());
    }

    /// A reply from a compositor without the `layout`/`layout_short`/`outputs`
    /// fields still parses — that's what their `#[serde(default)]`s are for
    /// (a newer `driftwm msg` against an older compositor).
    #[test]
    fn state_reply_without_new_fields_parses() {
        let old = r#"{"Ok":{"State":{"camera":[0.0,0.0],"zoom":1.0,"windows":[
            {"id":1,"app_id":"foo","title":"","position":[0,0],"size":[1,1],
             "is_focused":false,"is_widget":false}]}}}"#;
        let reply: Reply = serde_json::from_str(old).unwrap();
        let Ok(Response::State(info)) = reply else {
            panic!("expected a State reply");
        };
        assert!(info.layout.is_empty());
        assert!(info.outputs.is_empty());
        assert_eq!(info.windows.len(), 1);
        assert_eq!(info.windows[0].mode, WindowMode::Normal);
    }

    #[test]
    fn bindings_reply_without_gesture_and_touch_lists_parses() {
        let old = r#"{"Ok":{"Bindings":{"mod_key":"super","keys":[],"taps":[],"mouse":[]}}}"#;
        let reply: Reply = serde_json::from_str(old).unwrap();
        let Ok(Response::Bindings(info)) = reply else {
            panic!("expected a Bindings reply");
        };
        assert!(info.gestures.is_empty());
        assert!(info.touch.is_empty());
    }

    #[test]
    fn socket_path_uses_wayland_display() {
        assert_eq!(
            socket_path_in(Path::new("/run/user/1000"), "wayland-1"),
            PathBuf::from("/run/user/1000/driftwm/ipc-wayland-1.sock")
        );
    }
}
