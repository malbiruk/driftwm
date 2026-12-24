//! State file persistence under `$XDG_RUNTIME_DIR/driftwm/state`.
//!
//! External tools (launcher, status bars, scripts) read this file to learn
//! the current camera/zoom and window/layer inventory. Writes are throttled
//! to ~10/sec and only fire when the text changed, a title alone aside.
//!
//! The `windows=` line is a JSON array of objects with fields `id` (stable
//! per-session window handle), `app_id`, `title`, `position` ([x, y]), `size`
//! ([w, h]), booleans `is_focused`/`is_widget`, and the client `pid` when there
//! is one; a window whose client set no app_id is listed with an empty
//! `app_id`. Position/size match the window-rules format in config.toml: both
//! describe the **visual frame** (content plus SSD title bar and border — see
//! [`driftwm::canvas::Chrome`]), with position its **center** in the **Y-up**
//! convention.
//!
//! `windows=` is canvas-space only. Screen-space windows are reported under
//! their owning output instead: `outputs.{name}.fullscreen` is a JSON
//! `{id, app_id, title, pid}` object, and `outputs.{name}.pinned` a JSON array of
//! `{id, app_id, title, edge, position, size, pid}`. `edge` and `position` paste
//! straight into the `pinned_to_screen` and `position` of a rule: the frame's
//! distance from that edge inwards, or without an `edge` its **center** relative
//! to the **output center** (Y-up).
//!
//! `outputs.{name}.camera_x`/`camera_y` are that output's viewport **center**
//! in canvas coordinates (Y-up), like the top-level `x=`/`y=` — not the
//! internal camera.

use serde::Serialize;
use smithay::utils::{Logical, Size};
use smithay::wayland::seat::WaylandFocus;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use driftwm::canvas::PinEdge;
use driftwm::window_ext::WindowExt;

use crate::ipc::protocol::{
    CanvasLayerInfo, Event, OutputFullscreen, OutputPinned, StateInfo, WindowInfo, WindowMode,
};

use super::{
    CameraSeed, DriftWm, StageWindow, is_click_through, output_logical_size, output_state,
};

/// The file the state is written to, in the state folder.
pub(crate) const STATE_FILE_NAME: &str = "state";

/// The write is a temporary file and a rename, the costly part of a frame.
pub(crate) const STATE_FILE_WRITE_INTERVAL: Duration = Duration::from_millis(100);

/// The state file's own bookkeeping: what it needs to know whether to write,
/// and where.
pub struct StateFile {
    /// The state changed since the file was last brought up to date.
    pub stale: bool,
    /// The text last written, with every title blanked: apps retitle on every
    /// keystroke, and a title alone is no reason to rewrite the file.
    pub written: String,
    pub last_write: Instant,
    /// Where the file lives; `None` writes and removes nothing, as in a nested
    /// instance that must leave its host session's file alone.
    pub dir: Option<std::path::PathBuf>,
}

impl StateFile {
    pub fn new() -> Self {
        Self {
            stale: false,
            written: String::new(),
            last_write: Instant::now(),
            dir: None,
        }
    }
}

/// A fullscreen window in the state file's per-output section: the event's
/// entry without the output, which the line's key names. Built by
/// destructuring, so a field added to the entry does not compile until it has
/// an answer here.
#[derive(Serialize)]
struct FullscreenInfo<'a> {
    id: u64,
    app_id: &'a str,
    title: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    capture: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
}

impl<'a> From<&'a OutputFullscreen> for FullscreenInfo<'a> {
    fn from(fullscreen: &'a OutputFullscreen) -> Self {
        let OutputFullscreen {
            id,
            output: _,
            app_id,
            title,
            capture,
            pid,
        } = fullscreen;
        Self {
            id: *id,
            app_id,
            title,
            capture: *capture,
            pid: *pid,
        }
    }
}

/// A screen-pinned window in the state file's per-output section, as
/// [`FullscreenInfo`] is. `edge` and `position` are what a rule's
/// `pinned_to_screen` and `position` take, `size` is the visual frame in pixels.
#[derive(Serialize)]
struct PinnedInfo<'a> {
    id: u64,
    app_id: &'a str,
    title: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    edge: Option<PinEdge>,
    position: [i32; 2],
    size: [i32; 2],
    click_through: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    capture: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
}

impl<'a> From<&'a OutputPinned> for PinnedInfo<'a> {
    fn from(pinned: &'a OutputPinned) -> Self {
        let OutputPinned {
            id,
            output: _,
            app_id,
            title,
            edge,
            position,
            size,
            click_through,
            capture,
            pid,
        } = pinned;
        Self {
            id: *id,
            app_id,
            title,
            edge: *edge,
            position: *position,
            size: *size,
            click_through: *click_through,
            capture: *capture,
            pid: *pid,
        }
    }
}

/// `(app_id, title)` for a toplevel surface; empty strings when unavailable.
pub(super) fn window_app_id_title(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> (String, String) {
    smithay::wayland::compositor::with_states(surface, |states| {
        states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            .and_then(|d| d.lock().ok())
            .map(|g| {
                (
                    g.app_id.clone().unwrap_or_default(),
                    g.title.clone().unwrap_or_default(),
                )
            })
            .unwrap_or_default()
    })
}

impl DriftWm {
    fn window_mode(&self, window: &StageWindow) -> WindowMode {
        let fit = self.stage.is_fit(window);
        let fill = self.stage.is_fill(window);
        if fit {
            WindowMode::Fit
        } else if fill {
            WindowMode::Fill
        } else {
            WindowMode::Normal
        }
    }

    /// The PID of the process that opened `surface`'s Wayland connection. Every
    /// X11 window reports xwayland-satellite's, its client.
    pub(crate) fn client_pid(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> Option<u32> {
        use smithay::reexports::wayland_server::Resource;
        let credentials = surface
            .client()?
            .get_credentials(&self.display_handle)
            .ok()?;
        u32::try_from(credentials.pid).ok()
    }

    /// The canvas window inventory in the shared [`WindowInfo`] shape (the
    /// visual frame: position = its center, Y-up), focused window first. Single
    /// source of truth for both the state file and the IPC `state` response, so
    /// the two can't drift.
    pub fn window_inventory(&self) -> Vec<WindowInfo> {
        let focused = self.focused_window();
        let focused_suspended = self.gated_suspended_focus();
        let mut windows: Vec<WindowInfo> = Vec::new();
        for window in self.stage.windows() {
            // Suspended stand-ins have no surface; report them explicitly (they
            // live on the canvas like any window, are `msg`-selectable by id,
            // and a focused one is reported like a focused client).
            if let Some(s) = window.suspended() {
                let loc = self.stage.position_of(window).unwrap_or_default();
                let chrome = self.element_chrome(window);
                let (rx, ry) = driftwm::canvas::content_to_rule(loc, s.size.get(), chrome);
                let size = chrome.frame_size(s.size.get());
                windows.push(WindowInfo {
                    id: self
                        .stage
                        .id_of(window)
                        .expect("window from stage.windows() has an id")
                        .0,
                    app_id: s.identity.app_id.clone(),
                    // A stand-in is an app-level placeholder, not the window it
                    // replaced — relaunch starts the app fresh, so there's no
                    // title left to report.
                    title: String::new(),
                    position: [rx, ry],
                    size: [size.w, size.h],
                    is_focused: focused_suspended == Some(s.id),
                    is_widget: false,
                    suspended: true,
                    mode: self.window_mode(window),
                    click_through: false,
                    capture: s.capture_box().map(|_| false),
                    pid: None,
                });
                continue;
            }
            let Some(surface) = window.wl_surface() else {
                continue;
            };
            // Pinned and fullscreen windows live in screen space, not on the
            // canvas — they're reported under `outputs.{name}.{pinned,fullscreen}`
            // instead. Omit them from this inventory, whose `position` is a
            // canvas coord (a fullscreen window's is the transient camera-origin).
            if self.is_pinned(window) || self.is_window_fullscreen(window) {
                continue;
            }
            // A window still held back for a deferred adopt is drawn nowhere,
            // and the stand-in it is bound for is already in this list at the
            // placement it is holding: reported here it doubles the app, and
            // hands a bar an entry whose focus request is refused. One whose
            // first placement is still to come has only a provisional position
            // and size; it is listed once it is on screen.
            if self.queues_geometry_request(&surface) {
                continue;
            }
            let (app_id, title) = window_app_id_title(&surface);
            let loc = self.stage.position_of(window).unwrap_or_default();
            // window.geometry().size can flicker for some Chromium-class clients
            // (see fit.rs), causing the occasional spurious event and write.
            let chrome = self.element_chrome(window);
            let (rx, ry) = driftwm::canvas::content_to_rule(loc, window.geometry().size, chrome);
            let size = chrome.frame_size(window.geometry().size);
            windows.push(WindowInfo {
                id: self
                    .stage
                    .id_of(window)
                    .expect("window from stage.windows() has an id")
                    .0,
                app_id,
                title,
                position: [rx, ry],
                size: [size.w, size.h],
                is_focused: focused.as_ref().is_some_and(|f| window == f),
                is_widget: window.is_widget(),
                suspended: false,
                mode: self.window_mode(window),
                click_through: window.client().is_some_and(is_click_through),
                capture: self.window_capture(&surface),
                pid: self.client_pid(&surface),
            });
        }
        // Focused window first, so consumers can read windows[0] as the focused one.
        if let Some(idx) = windows.iter().position(|w| w.is_focused) {
            let w = windows.remove(idx);
            windows.insert(0, w);
        }
        windows
    }

    /// What a window's `capture` says in the state: only `false`, or nothing.
    fn window_capture(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> Option<bool> {
        self.window_hidden(surface).window.yes().then_some(false)
    }

    /// Layer-shell inventory, shared by the IPC `state` reply and the state
    /// file: namespaces of screen-space layer surfaces, plus canvas-positioned
    /// layers (which bypass the layer map) with their canvas rect in rule
    /// coordinates like `windows=`, sorted for deterministic output.
    ///
    /// A canvas layer's rect is a visual frame like `windows=`, so one snapshot
    /// never mixes conventions. Its only chrome is the opt-in border
    /// [`Self::canvas_layer_chrome`] resolves, which cancels out of `position`
    /// and adds `2 * border_width` to `size`.
    pub fn layer_inventory(&self) -> (Vec<String>, Vec<CanvasLayerInfo>) {
        let mut layers: Vec<String> = Vec::new();
        for output in self.space.outputs() {
            let layer_map = smithay::desktop::layer_map_for_output(output);
            for layer in layer_map.layers() {
                let ns = layer.namespace().to_string();
                if !ns.is_empty() && !layers.contains(&ns) {
                    layers.push(ns);
                }
            }
        }

        let mut canvas_layers: Vec<CanvasLayerInfo> = self
            .canvas_layers
            .iter()
            .enumerate()
            .filter_map(|(idx, cl)| {
                let pos = cl.position?;
                let chrome = self.canvas_layer_chrome(idx);
                let (rx, ry) =
                    driftwm::canvas::content_to_rule(pos, cl.surface.bbox().size, chrome);
                let size = chrome.frame_size(cl.surface.bbox().size);
                Some(CanvasLayerInfo {
                    app_id: cl.namespace.clone(),
                    position: [rx, ry],
                    size: [size.w, size.h],
                    capture: self
                        .canvas_layer_applied_rule(idx)
                        .hidden_from_captures()
                        .then_some(false),
                })
            })
            .collect();
        canvas_layers.sort_by(|a, b| (&a.app_id, a.position).cmp(&(&b.app_id, b.position)));
        (layers, canvas_layers)
    }

    /// Those of the namespaces `layers` that a rule hides from captures.
    pub fn uncaptured_layers(&self, layers: &[String]) -> Vec<String> {
        let hidden = |ns: &&String| self.config.resolve_layer_rules(ns).hidden_from_captures();
        layers.iter().filter(hidden).cloned().collect()
    }

    /// Screen-space windows (fullscreen + pinned), each tagged with its output:
    /// the IPC `state` reply's lists, and through them the state file's
    /// per-output `outputs.{name}.{fullscreen,pinned}` sections. Sorted for
    /// deterministic output (the underlying maps are unordered).
    pub fn screen_space_inventory(&self) -> (Vec<OutputFullscreen>, Vec<OutputPinned>) {
        let mut fullscreen: Vec<OutputFullscreen> = Vec::new();
        for (output, fs) in self.stage.fullscreen_entries() {
            // A dead fullscreen window may already be gone from the window list
            // (and thus have no id) until the reap pass runs — skip it.
            let Some(id) = self.stage.id_of(&fs.window) else {
                continue;
            };
            if let Some(surface) = fs.window.wl_surface() {
                let (app_id, title) = window_app_id_title(&surface);
                fullscreen.push(OutputFullscreen {
                    id: id.0,
                    output: output.clone(),
                    app_id,
                    title,
                    capture: self.window_capture(&surface),
                    pid: self.client_pid(&surface),
                });
            }
        }
        fullscreen.sort_by(|a, b| (&a.output, &a.app_id).cmp(&(&b.output, &b.app_id)));

        let mut pinned: Vec<OutputPinned> = Vec::new();
        for window in self.stage.windows() {
            let Some(surface) = window.wl_surface() else {
                continue;
            };
            let Some(p) = self.stage.pin_of(window) else {
                continue;
            };
            let (app_id, title) = window_app_id_title(&surface);
            let chrome = self.element_chrome(window);
            let Some((rx, ry)) = self.pinned_rule_coords(p, window.geometry().size, chrome) else {
                continue;
            };
            let size = chrome.frame_size(window.geometry().size);
            pinned.push(OutputPinned {
                id: self
                    .stage
                    .id_of(window)
                    .expect("window from stage.windows() has an id")
                    .0,
                output: p.output.clone(),
                app_id,
                title,
                edge: p.edge.map(|held| held.edge),
                position: [rx, ry],
                size: [size.w, size.h],
                click_through: window.client().is_some_and(is_click_through),
                capture: self.window_capture(&surface),
                pid: self.client_pid(&surface),
            });
        }
        pinned.sort_by(|a, b| (&a.output, a.position).cmp(&(&b.output, b.position)));

        (fullscreen, pinned)
    }

    /// A pin's rule coordinates — the numbers a rule's `position` takes for the
    /// visual frame beside the same `pinned_to_screen`. `None` when the pin's
    /// output is disconnected: it can't be expressed relative to a monitor
    /// that's gone (and pins get reassigned off dead outputs anyway).
    fn pinned_rule_coords(
        &self,
        pin: &driftwm::stage::PinnedSite,
        size: Size<i32, Logical>,
        chrome: driftwm::canvas::Chrome,
    ) -> Option<(i32, i32)> {
        let output = self.output_by_name(&pin.output)?;
        let out_size = output_logical_size(&output);
        Some(driftwm::canvas::screen_top_left_to_rule(
            chrome.frame_loc(pin.screen_pos),
            chrome.frame_size(size),
            out_size,
            pin.edge.map(|held| held.edge),
        ))
    }

    /// `(caps_lock, num_lock)` of the seat's keyboard. Read from the keyboard
    /// rather than a LED callback, which a start-up lock or a reload that sets
    /// one never reaches.
    pub(crate) fn lock_state(&self) -> (bool, bool) {
        let mods = self.seat.get_keyboard().unwrap().modifier_state();
        (mods.caps_lock, mods.num_lock)
    }

    /// Send subscribers the state if it changed, and bring the file in
    /// `state_file.dir` up to date with it, at most once per
    /// [`STATE_FILE_WRITE_INTERVAL`].
    pub fn write_state_file_if_dirty(&mut self) {
        // Subscribers get an event per rendered frame while something changes:
        // a client animating from snapshots (a minimap) can't work from the
        // file's rate. Only the file write waits for the throttle.
        let may_write = self.state_file.dir.is_some()
            && self.state_file.last_write.elapsed() >= STATE_FILE_WRITE_INTERVAL;
        if !may_write && self.ipc_subscribers.is_empty() {
            return;
        }

        crate::ipc::broadcast_state_event(self);
        if may_write && self.state_file.stale {
            self.write_state_file();
        }
    }

    /// Write the last event's state to `state`, atomically: a `.tmp`, then a
    /// rename. Skipped when the text, titles aside, is the one last written.
    fn write_state_file(&mut self) {
        let (Some(dir), Some(Event::State(info))) = (&self.state_file.dir, &self.ipc_last_event)
        else {
            return;
        };
        let viewport = self.get_viewport_size();
        let saved = self.active_output().and_then(|output| {
            output_state(&output).home_return.as_ref().map(|ret| {
                let (x, y) = driftwm::canvas::viewport_center(ret.camera, ret.zoom, viewport);
                (x, y, ret.zoom)
            })
        });
        let mut blanked = info.clone();
        blanked.windows.iter_mut().for_each(|w| w.title.clear());
        blanked.fullscreen.iter_mut().for_each(|f| f.title.clear());
        blanked.pinned.iter_mut().for_each(|p| p.title.clear());
        let untitled = state_file_text(&blanked, saved);
        if untitled == self.state_file.written {
            self.state_file.stale = false;
            return;
        }

        self.state_file.last_write = Instant::now();
        let text = state_file_text(info, saved);
        // Recorded only once the rename is done, so a failed write is retried at
        // the next pass past the throttle.
        if std::fs::create_dir_all(dir).is_ok()
            && driftwm::session::write_private(
                &state_tmp_path(dir),
                &dir.join(STATE_FILE_NAME),
                text.as_bytes(),
                false,
            )
            .is_ok()
        {
            self.state_file.written = untitled;
            self.state_file.stale = false;
        }
    }
}

/// The state file's text for `info`. `saved` is the active output's home
/// return as `(x, y, zoom)`, its centre Y-up: the file carries it, the event
/// does not.
fn state_file_text(info: &StateInfo, saved: Option<(f64, f64, f64)>) -> String {
    let (cx, cy) = info.camera;
    let z = info.zoom;
    let on_off = |on: bool| if on { "on" } else { "off" };
    let mut content = format!(
        "x={cx:.0}\ny={cy:.0}\nzoom={z:.3}\nlayout={}\nlayout_short={}\ncaps_lock={}\nnum_lock={}\n",
        info.layout,
        info.layout_short,
        on_off(info.caps_lock),
        on_off(info.num_lock),
    );

    if let Some((sx, sy, sz)) = saved {
        content += &format!("saved_x={sx:.0}\nsaved_y={sy:.0}\nsaved_zoom={sz:.3}\n");
    }

    if !info.windows.is_empty()
        && let Ok(json) = serde_json::to_string(&info.windows)
    {
        content += "windows=";
        content += &json;
        content.push('\n');
    }

    let layers_line = state_file_layers(&info.layers);
    if !layers_line.is_empty() {
        content += &format!("layers={layers_line}\n");
    }

    if !info.canvas_layers.is_empty()
        && let Ok(json) = serde_json::to_string(&info.canvas_layers)
    {
        content += &format!("canvas_layers={json}\n");
    }

    for output in &info.outputs {
        let name = &output.name;
        content += &per_output_camera_lines(name, output.camera, output.zoom);

        if let Some(fullscreen) = info.fullscreen.iter().find(|f| &f.output == name)
            && let Ok(json) = serde_json::to_string(&FullscreenInfo::from(fullscreen))
        {
            content += &format!("outputs.{name}.fullscreen={json}\n");
        }

        let pins: Vec<PinnedInfo> = info
            .pinned
            .iter()
            .filter(|p| &p.output == name)
            .map(PinnedInfo::from)
            .collect();
        if !pins.is_empty()
            && let Ok(json) = serde_json::to_string(&pins)
        {
            content += &format!("outputs.{name}.pinned={json}\n");
        }
    }
    content
}

/// Layer namespaces as the state file's comma-separated `layers=` value. A
/// namespace is whatever its client chose, so a newline in one could forge
/// lines of its own and a comma split it in two: both, and every other control
/// character, are dropped.
fn state_file_layers(layers: &[String]) -> String {
    layers
        .iter()
        .map(|ns| {
            ns.chars()
                .filter(|c| !c.is_control() && *c != ',')
                .collect::<String>()
        })
        .filter(|ns| !ns.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

/// The `outputs.{name}.camera_x/camera_y/zoom` lines for one output.
/// `(cx, cy)` is IPC's per-output `camera`: the viewport centre in canvas
/// coordinates (Y-up), the same convention as the top-level `x=`/`y=`, not the
/// internal top-left camera.
fn per_output_camera_lines(name: &str, (cx, cy): (f64, f64), zoom: f64) -> String {
    format!(
        "outputs.{name}.camera_x={cx:.1}\noutputs.{name}.camera_y={cy:.1}\noutputs.{name}.zoom={zoom:.3}\n"
    )
}

/// Where an instance on `backend` keeps its state file, under `runtime_dir`.
/// Only the udev backend runs a session; a nested instance gets no directory,
/// or it would overwrite the host session's file and delete it at exit.
pub fn state_file_dir_for(
    backend: &str,
    runtime_dir: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    if backend != "udev" {
        return None;
    }
    runtime_dir.map(|dir| dir.join("driftwm"))
}

/// Per process, so two sessions of one user never rename each other's
/// half-written file into place.
fn state_tmp_path(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join(format!("{STATE_FILE_NAME}.{}.tmp", std::process::id()))
}

fn state_file_dir() -> Option<std::path::PathBuf> {
    std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .map(|d| std::path::PathBuf::from(d).join("driftwm"))
}

impl DriftWm {
    /// Remove the state file on compositor exit.
    pub fn remove_state_file(&self) {
        if let Some(dir) = &self.state_file.dir {
            let _ = std::fs::remove_file(dir.join(STATE_FILE_NAME));
            let _ = std::fs::remove_file(state_tmp_path(dir));
        }
    }
}

/// Read all per-output viewport entries from the state file. Returns a map from
/// output name to `(centre, zoom)`, unresolved because the conversion back to an
/// internal camera needs the output's logical size (see [`CameraSeed`]).
pub fn read_all_per_output_state() -> HashMap<String, (CameraSeed, f64)> {
    let Some(dir) = state_file_dir() else {
        return HashMap::new();
    };
    let Ok(content) = std::fs::read_to_string(dir.join(STATE_FILE_NAME)) else {
        return HashMap::new();
    };
    parse_per_output_state(&content)
}

fn parse_per_output_state(content: &str) -> HashMap<String, (CameraSeed, f64)> {
    let mut result = HashMap::new();
    // Parse lines like "outputs.eDP-1.camera_x=123.4"
    type Partial = (Option<f64>, Option<f64>, Option<f64>);
    let mut entries: HashMap<String, Partial> = HashMap::new();
    for line in content.lines() {
        let Some(rest) = line.strip_prefix("outputs.") else {
            continue;
        };
        // rest = "eDP-1.camera_x=123.4"
        let Some((name_and_key, val_str)) = rest.split_once('=') else {
            continue;
        };
        let Ok(val) = val_str.parse::<f64>() else {
            continue;
        };
        if let Some(name) = name_and_key.strip_suffix(".camera_x") {
            entries.entry(name.to_string()).or_default().0 = Some(val);
        } else if let Some(name) = name_and_key.strip_suffix(".camera_y") {
            entries.entry(name.to_string()).or_default().1 = Some(val);
        } else if let Some(name) = name_and_key.strip_suffix(".zoom") {
            entries.entry(name.to_string()).or_default().2 = Some(val);
        }
    }
    for (name, (cx, cy, z)) in entries {
        if let (Some(x), Some(y), Some(zoom)) = (cx, cy, z) {
            result.insert(name, (CameraSeed::Center { x, y }, zoom));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_udev_backend_keeps_a_state_file() {
        let runtime = || Some(std::path::PathBuf::from("/run/user/1000"));
        assert_eq!(
            state_file_dir_for("udev", runtime()),
            Some(std::path::PathBuf::from("/run/user/1000/driftwm"))
        );
        // The binary runs winit for any backend name but exactly "udev".
        for nested in ["winit", "x11", "Udev"] {
            assert_eq!(
                state_file_dir_for(nested, runtime()),
                None,
                "a nested instance ({nested}) must leave the session's file alone"
            );
        }
        assert_eq!(state_file_dir_for("udev", None), None);
    }

    #[test]
    fn layer_namespaces_cannot_forge_or_split_state_file_lines() {
        let layers = [
            "waybar".to_string(),
            "evil\nx=1e9".to_string(),
            "a,b".to_string(),
            "\u{7}\r".to_string(),
        ];
        assert_eq!(state_file_layers(&layers), "waybar,evilx=1e9,ab");
    }

    #[test]
    fn per_output_camera_publishes_the_viewport_center() {
        let logical = Size::from((1920, 1080));
        let camera = smithay::utils::Point::from((-1234.0, -5678.0));
        let zoom = 0.75;

        let center = driftwm::canvas::viewport_center(camera, zoom, logical);
        let content = per_output_camera_lines("eDP-1", center, zoom);
        assert!(
            content.contains("outputs.eDP-1.camera_x=46.0\n")
                && content.contains("outputs.eDP-1.camera_y=4958.0\n"),
            "camera is published as the Y-up viewport centre, not the internal \
             top-left camera: {content}"
        );
        assert!(content.contains("outputs.eDP-1.zoom=0.750\n"));

        // A reader converts back with the output's size and zoom.
        let (seed, parsed_zoom) = parse_per_output_state(&content)["eDP-1"];
        assert_eq!(parsed_zoom, zoom);
        let resolved = seed.resolve(parsed_zoom, logical);
        assert!(
            (resolved.x - camera.x).abs() < 0.1 && (resolved.y - camera.y).abs() < 0.1,
            "round trip landed at {resolved:?}"
        );
    }
}
