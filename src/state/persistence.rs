//! State file persistence under `$XDG_RUNTIME_DIR/driftwm/state`.
//!
//! External tools (launcher, status bars, scripts) read this file to learn
//! the current camera/zoom and window/layer inventory. Writes are throttled
//! to ~10/sec and only fire when something actually changed.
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
//! `{id, app_id, title, position, size, pid}`. Like `windows=`, a pinned entry's
//! `position` is the frame **center** in the rule convention (Y-up), but
//! relative to the **output center** rather than the canvas origin, so the
//! numbers paste straight into a `pinned_to_screen` rule's `position`.
//!
//! `outputs.{name}.camera_x`/`camera_y` are that output's viewport **center**
//! in canvas coordinates (Y-up), like the top-level `x=`/`y=` — not the
//! internal camera.

use serde::Serialize;
use smithay::utils::{Logical, Point, Size};
use smithay::wayland::seat::WaylandFocus;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use driftwm::window_ext::WindowExt;

use crate::ipc::protocol::{
    CanvasInfo, CanvasLayerInfo, OutputFullscreen, OutputPinned, WindowInfo, WindowMode,
};

use super::{CameraSeed, DriftWm, StageWindow, output_logical_size, output_state};

/// The file the state is written to, in the state folder.
pub(crate) const STATE_FILE_NAME: &str = "state";

/// The write is a temporary file and a rename, the costly part of a frame.
pub(crate) const STATE_FILE_WRITE_INTERVAL: Duration = Duration::from_millis(100);

/// Change-detection baseline for the state file, and when the throttle last
/// let a write through.
pub struct StateFileBaseline {
    pub cameras: HashMap<String, (Point<f64, Logical>, f64)>,
    pub last_write: Instant,
    pub layout: String,
    /// `(caps_lock, num_lock)` as of the last write.
    pub locks: (bool, bool),
    pub windows: Vec<WindowInfo>,
    pub layer_count: usize,
    /// Sorted `(id, output, position, size)` of screen-pinned windows, as the
    /// state file reports them: `position` is the frame center in rule
    /// coordinates. Excluded from the canvas window list, like fullscreen
    /// windows, so they need their own change detection to keep the state
    /// file's per-output sections from going stale.
    pub pinned: Vec<(u64, String, [i32; 2], [i32; 2])>,
    /// Sorted `(output, id, app_id)` of fullscreen windows, kept for the same
    /// reason as `pinned`.
    pub fullscreen: Vec<(String, u64, String)>,
    /// Sorted `(namespace, position, size)` of canvas-positioned layers, for
    /// the same staleness detection as the pinned/fullscreen signatures.
    pub canvas_layers: Vec<(String, [i64; 2], [i32; 2])>,
    /// Name of the active output at the last state-file write. The file's
    /// top-level camera and `StateInfo`'s per-output `active` flags follow the
    /// active output, so switching outputs must dirty them even when no camera
    /// moved.
    pub active_output: Option<String>,
    /// The canvas the last event carried. The file does not carry it, so a
    /// change is broadcast only.
    pub canvas: CanvasInfo,
    /// Where the file lives; `None` writes and removes nothing, as in a nested
    /// instance that must leave its host session's file alone.
    pub dir: Option<std::path::PathBuf>,
}

impl StateFileBaseline {
    pub fn new() -> Self {
        Self {
            cameras: HashMap::new(),
            last_write: Instant::now(),
            layout: String::new(),
            locks: (false, false),
            windows: Vec::new(),
            layer_count: 0,
            pinned: Vec::new(),
            fullscreen: Vec::new(),
            canvas_layers: Vec::new(),
            active_output: None,
            canvas: CanvasInfo::default(),
            dir: None,
        }
    }
}

/// Whether an output's viewport moved far enough to count as motion rather than
/// float jitter. The thresholds live here, inside the one predicate both change
/// detectors call — this one for the runtime state file, and the durable session
/// store's [`DriftWm::session_store_watch_cameras`]. A tighter threshold in
/// either would have its file rewritten on an idle desktop at whatever cadence
/// that caller runs, so neither gets to re-type them.
///
/// A non-finite camera or zoom compares false throughout and so reads as
/// unmoved. Deliberate: it can't be persisted usefully (`valid_camera_seed`
/// refuses it on load), and calling it motion would re-arm on every iteration
/// forever, since it never equals the baseline it was stored as either.
pub(crate) fn viewport_moved(
    (was_camera, was_zoom): (Point<f64, Logical>, f64),
    (camera, zoom): (Point<f64, Logical>, f64),
) -> bool {
    const CAMERA_EPSILON: f64 = 0.5;
    const ZOOM_EPSILON: f64 = 0.001;
    (camera.x - was_camera.x).abs() >= CAMERA_EPSILON
        || (camera.y - was_camera.y).abs() >= CAMERA_EPSILON
        || (zoom - was_zoom).abs() >= ZOOM_EPSILON
}

/// A fullscreen window in the state file's per-output section.
#[derive(Serialize)]
struct FullscreenInfo {
    id: u64,
    app_id: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
}

/// A screen-pinned window in the state file's per-output section. `position` is
/// the visual frame's center in rule coordinates (output-center origin, Y-up) —
/// the numbers a `pinned_to_screen` rule's `position` takes; `size` is that
/// frame, in pixels.
#[derive(Serialize)]
struct PinnedInfo {
    id: u64,
    app_id: String,
    title: String,
    position: [i32; 2],
    size: [i32; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
}

/// `(app_id, title)` for a toplevel surface; empty strings when unavailable.
fn window_app_id_title(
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

// Title is intentionally excluded from change detection: apps update their title
// on every keystroke / tab switch, and a write per title change would spam
// consumers. Title is still serialized when some other change triggers a write.
fn window_list_changed(a: &[WindowInfo], b: &[WindowInfo]) -> bool {
    a.len() != b.len()
        || a.iter().zip(b).any(|(x, y)| {
            x.id != y.id
                || x.app_id != y.app_id
                || x.position != y.position
                || x.size != y.size
                || x.is_focused != y.is_focused
                || x.is_widget != y.is_widget
                || x.suspended != y.suspended
                || x.mode != y.mode
                || x.pid != y.pid
        })
}

// Titles are excluded from file dirtiness (see above), but IPC subscribers want
// them, so a title-only change still pushes an event without rewriting the file.
// A length change is already covered by `window_list_changed`.
fn window_titles_changed(a: &[WindowInfo], b: &[WindowInfo]) -> bool {
    a.iter().zip(b).any(|(x, y)| x.title != y.title)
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
            // (see fit.rs), causing the occasional spurious write.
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
                })
            })
            .collect();
        canvas_layers.sort_by(|a, b| (&a.app_id, a.position).cmp(&(&b.app_id, b.position)));
        (layers, canvas_layers)
    }

    /// Screen-space windows (fullscreen + pinned) for the IPC `state` reply,
    /// each tagged with its output. Mirrors the state file's per-output
    /// `outputs.{name}.{fullscreen,pinned}` sections (same source fields), so a
    /// consumer reading either representation sees the same windows. Sorted for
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
                position: [rx, ry],
                size: [size.w, size.h],
                pid: self.client_pid(&surface),
            });
        }
        pinned.sort_by(|a, b| (&a.output, a.position).cmp(&(&b.output, b.position)));

        (fullscreen, pinned)
    }

    /// A pin's rule coordinates (visual-frame center, output-center origin,
    /// Y-up) — the numbers a `pinned_to_screen` rule's `position` takes. `None`
    /// when the pin's output is disconnected: it can't be expressed relative to a
    /// monitor that's gone (and pins get reassigned off dead outputs anyway).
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
        ))
    }

    /// `(caps_lock, num_lock)` of the seat's keyboard.
    pub(crate) fn lock_state(&self) -> (bool, bool) {
        let mods = self.seat.get_keyboard().unwrap().modifier_state();
        (mods.caps_lock, mods.num_lock)
    }

    /// Broadcast a changed state to subscribers and write it to `state` in
    /// `state_file.dir`, atomically: a `.tmp`, then a rename. With no directory
    /// nothing is written, and the change is recorded as if it had been.
    pub fn write_state_file_if_dirty(&mut self) {
        // Subscribers get an event per rendered frame while something changes —
        // a client animating from snapshots (a minimap) can't work from the
        // file's rate. Only the file write stays on the
        // `STATE_FILE_WRITE_INTERVAL` throttle. With no subscribers, keep the
        // cheap early-out before the allocating window_inventory() +
        // with_states locks.
        let throttle_elapsed = self.state_file.last_write.elapsed() >= STATE_FILE_WRITE_INTERVAL;
        if !throttle_elapsed && self.ipc_subscribers.is_empty() {
            return;
        }

        // Retry any event bytes a stalled subscriber couldn't take, so it
        // converges after draining even if nothing else changes.
        crate::ipc::flush_subscriber_outboxes(self);

        let window_fps = self.window_inventory();

        let (layers, canvas_layer_infos) = self.layer_inventory();
        let canvas_sig: Vec<(String, [i64; 2], [i32; 2])> = canvas_layer_infos
            .iter()
            .map(|c| (c.app_id.clone(), c.position, c.size))
            .collect();

        // Screen-space windows (pinned + fullscreen) live outside `windows=`, so
        // they need their own change detection or the per-output sections go
        // stale — e.g. dragging a pinned window, or a window opening straight
        // into fullscreen on an untouched monitor (no camera move, never in the
        // canvas list).
        let mut pinned_by_output: HashMap<String, Vec<PinnedInfo>> = HashMap::new();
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
            let id = self
                .stage
                .id_of(window)
                .expect("window from stage.windows() has an id")
                .0;
            pinned_by_output
                .entry(p.output.clone())
                .or_default()
                .push(PinnedInfo {
                    id,
                    app_id,
                    title,
                    position: [rx, ry],
                    size: [size.w, size.h],
                    pid: self.client_pid(&surface),
                });
        }

        let mut fullscreen_by_output: HashMap<String, FullscreenInfo> = HashMap::new();
        for (output, fs) in self.stage.fullscreen_entries() {
            // Dead fullscreen windows may lack an id until the reap pass runs —
            // skip them here too (see `screen_space_inventory`).
            let Some(id) = self.stage.id_of(&fs.window) else {
                continue;
            };
            if let Some(surface) = fs.window.wl_surface() {
                let (app_id, title) = window_app_id_title(&surface);
                fullscreen_by_output.insert(
                    output.clone(),
                    FullscreenInfo {
                        id: id.0,
                        app_id,
                        title,
                        pid: self.client_pid(&surface),
                    },
                );
            }
        }

        // Sorted signatures for change detection (HashMap order is
        // nondeterministic; title excluded, matching the windows= title policy).
        let mut pinned_sig: Vec<(u64, String, [i32; 2], [i32; 2])> = Vec::new();
        for (name, pins) in &pinned_by_output {
            for p in pins {
                pinned_sig.push((p.id, name.clone(), p.position, p.size));
            }
        }
        pinned_sig.sort();
        let mut fullscreen_sig: Vec<(String, u64, String)> = fullscreen_by_output
            .iter()
            .map(|(name, f)| (name.clone(), f.id, f.app_id.clone()))
            .collect();
        fullscreen_sig.sort();

        // Read from the keyboard rather than a LED callback, which a start-up
        // lock or a reload that sets one never reaches.
        let keyboard_dirty = self.state_file.layout != self.active_layout
            || self.state_file.locks != self.lock_state();
        let mut any_output_dirty = false;
        for output in self.space.outputs() {
            let os = output_state(output);
            let name = output.name();
            let (cam, z) = (os.camera, os.zoom);
            drop(os);
            if let Some(&cached) = self.state_file.cameras.get(&name) {
                if viewport_moved(cached, (cam, z)) {
                    any_output_dirty = true;
                    break;
                }
            } else {
                any_output_dirty = true;
                break;
            }
        }
        let windows_dirty = window_list_changed(&window_fps, &self.state_file.windows)
            || layers.len() != self.state_file.layer_count
            || canvas_sig != self.state_file.canvas_layers;
        let screen_space_dirty =
            pinned_sig != self.state_file.pinned || fullscreen_sig != self.state_file.fullscreen;

        let titles_dirty = window_titles_changed(&window_fps, &self.state_file.windows);
        let active_name = self.active_output().map(|o| o.name());
        let active_dirty = active_name != self.state_file.active_output;
        // Broadcast-only, like a title change (see `active_bookmark_dirty`).
        let incumbent_dirty = std::mem::take(&mut self.active_bookmark_dirty);
        // A reload, a bar or a monitor can change it with nothing else moving.
        let canvas = crate::ipc::canvas_info(self);
        let canvas_dirty = canvas != self.state_file.canvas;
        self.state_file.canvas = canvas;

        if !keyboard_dirty
            && !any_output_dirty
            && !windows_dirty
            && !screen_space_dirty
            && !active_dirty
        {
            if titles_dirty || incumbent_dirty || canvas_dirty {
                crate::ipc::broadcast_state_event(self);
                // Cache the new titles or this re-fires every tick; the file
                // itself deliberately stays stale on title-only changes.
                if titles_dirty {
                    self.state_file.windows = window_fps;
                }
            }
            return;
        }
        crate::ipc::broadcast_state_event(self);

        // The file and the caches that gate the dirty flags wait for the
        // throttle. Sub-throttle frames where the `StateInfo` didn't actually
        // change are deduped by the event-bytes hash in the broadcast.
        if !throttle_elapsed {
            return;
        }
        self.state_file.last_write = Instant::now();

        let z = self.zoom();
        let vp = self.get_viewport_size();
        let (cx, cy) = driftwm::canvas::viewport_center(self.camera(), z, vp);

        // no separate dirty field: layout_short follows the active XKB group, so the
        // layout compare covers it (except two layouts sharing a display name).
        let layout_short = crate::ipc::active_layout_short(self);
        let on_off = |on: bool| if on { "on" } else { "off" };
        let (caps_lock, num_lock) = self.lock_state();
        let mut content = format!(
            "x={cx:.0}\ny={cy:.0}\nzoom={z:.3}\nlayout={}\nlayout_short={layout_short}\ncaps_lock={}\nnum_lock={}\n",
            self.active_layout,
            on_off(caps_lock),
            on_off(num_lock),
        );

        if let Some(output) = self.active_output() {
            let home_return = output_state(&output).home_return.clone();
            if let Some(ref ret) = home_return {
                let sz = ret.zoom;
                let (sx, sy) = driftwm::canvas::viewport_center(ret.camera, sz, vp);
                content += &format!("saved_x={sx:.0}\nsaved_y={sy:.0}\nsaved_zoom={sz:.3}\n");
            }
        }

        if !window_fps.is_empty()
            && let Ok(json) = serde_json::to_string(&window_fps)
        {
            content += "windows=";
            content += &json;
            content.push('\n');
        }

        let layers_line = state_file_layers(&layers);
        if !layers_line.is_empty() {
            content += &format!("layers={layers_line}\n");
        }

        if !canvas_layer_infos.is_empty()
            && let Ok(json) = serde_json::to_string(&canvas_layer_infos)
        {
            content += &format!("canvas_layers={json}\n");
        }

        // Per-output camera/zoom + screen-space (fullscreen, pinned) inventory.
        for output in self.space.outputs() {
            let name = output.name();
            let (cam, z) = {
                let os = output_state(output);
                (os.camera, os.zoom)
            };
            content += &per_output_camera_lines(&name, cam, z, output_logical_size(output));

            if let Some(info) = fullscreen_by_output.get(&name)
                && let Ok(json) = serde_json::to_string(info)
            {
                content += &format!("outputs.{name}.fullscreen={json}\n");
            }

            if let Some(pins) = pinned_by_output.get(&name)
                && let Ok(json) = serde_json::to_string(pins)
            {
                content += &format!("outputs.{name}.pinned={json}\n");
            }
        }

        // Update content caches only after a successful atomic rename, so a
        // transient FS error gets retried on the next call instead of being
        // silently swallowed. With no directory there is nothing to retry:
        // the caches advance so the dirty flags settle.
        let written = match &self.state_file.dir {
            Some(dir) => {
                std::fs::create_dir_all(dir).is_ok()
                    && driftwm::session::write_private(
                        &state_tmp_path(dir),
                        &dir.join(STATE_FILE_NAME),
                        content.as_bytes(),
                        false,
                    )
                    .is_ok()
            }
            None => true,
        };
        if written {
            self.state_file.layer_count = layers.len();
            for output in self.space.outputs() {
                let os = output_state(output);
                self.state_file
                    .cameras
                    .insert(output.name(), (os.camera, os.zoom));
            }
            self.state_file.layout = self.active_layout.clone();
            self.state_file.locks = self.lock_state();
            self.state_file.windows = window_fps;
            self.state_file.pinned = pinned_sig;
            self.state_file.fullscreen = fullscreen_sig;
            self.state_file.canvas_layers = canvas_sig;
            self.state_file.active_output = active_name;
        }
    }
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

/// The `outputs.{name}.camera_x/camera_y/zoom` lines for one output. The camera
/// is published as the viewport centre in canvas coordinates (Y-up), the same
/// convention as the top-level `x=`/`y=` and IPC's per-output `camera`, not the
/// internal top-left camera.
fn per_output_camera_lines(
    name: &str,
    camera: Point<f64, Logical>,
    zoom: f64,
    logical: Size<i32, Logical>,
) -> String {
    let (cx, cy) = driftwm::canvas::viewport_center(camera, zoom, logical);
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

    fn win(id: u64, title: &str) -> WindowInfo {
        WindowInfo {
            id,
            app_id: "app".into(),
            title: title.into(),
            position: [0, 0],
            size: [100, 100],
            is_focused: false,
            is_widget: false,
            suspended: false,
            mode: WindowMode::Normal,
            pid: None,
        }
    }

    #[test]
    fn viewport_motion_thresholds_hold_for_both_detectors() {
        let at = |x: f64, y: f64, zoom: f64| (Point::from((x, y)), zoom);
        let origin = at(0.0, 0.0, 1.0);

        assert!(viewport_moved(origin, at(0.5, 0.0, 1.0)));
        assert!(viewport_moved(origin, at(0.0, -0.5, 1.0)));
        assert!(!viewport_moved(origin, at(0.49, 0.49, 1.0)));
        assert!(viewport_moved(origin, at(0.0, 0.0, 0.999)));
        assert!(!viewport_moved(origin, at(0.0, 0.0, 0.9995)));

        // Non-finite reads as unmoved either way — see viewport_moved's doc.
        let nan = at(f64::NAN, 0.0, 1.0);
        assert!(!viewport_moved(origin, nan));
        assert!(!viewport_moved(nan, nan));
    }

    #[test]
    fn titles_changed_detects_title_only_diff() {
        let a = vec![win(1, "one"), win(2, "two")];
        let b = vec![win(1, "one"), win(2, "TWO")];
        assert!(window_titles_changed(&a, &b));
    }

    #[test]
    fn titles_changed_ignores_equal_titles() {
        let a = vec![win(1, "one"), win(2, "two")];
        let b = vec![win(1, "one"), win(2, "two")];
        assert!(!window_titles_changed(&a, &b));
    }

    #[test]
    fn per_output_camera_publishes_the_viewport_center() {
        let logical = Size::from((1920, 1080));
        let camera = Point::from((-1234.0, -5678.0));
        let zoom = 0.75;

        let content = per_output_camera_lines("eDP-1", camera, zoom, logical);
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

    #[test]
    fn list_changed_detects_suspend_transition() {
        // A suspend conversion is in-place: same id/app_id/rect/focus — only
        // `suspended` flips. Without it in the closure, subscribers and the
        // state file never see the transition.
        let a = vec![win(1, "one")];
        let mut b = a.clone();
        b[0].suspended = true;
        assert!(window_list_changed(&a, &b));
    }

    #[test]
    fn list_changed_detects_mode_only_diff() {
        // fit_window and fill_window can change a window's mode without
        // touching its geometry, so mode needs its own place in the closure.
        let a = vec![win(1, "one")];
        let mut b = a.clone();
        b[0].mode = WindowMode::Fill;
        assert!(window_list_changed(&a, &b));
    }

    #[test]
    fn list_changed_detects_pid_only_diff() {
        // A live client's pid never changes, but a dead client's unreaped
        // window loses it.
        let mut a = vec![win(1, "one")];
        a[0].pid = Some(4242);
        let mut b = a.clone();
        b[0].pid = None;
        assert!(window_list_changed(&a, &b));
    }
}
