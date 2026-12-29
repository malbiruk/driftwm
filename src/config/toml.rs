use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ConfigFile {
    pub mod_key: Option<String>,
    pub focus_follows_mouse: Option<bool>,
    pub session: SessionFileConfig,
    pub input: InputConfig,
    pub cursor: CursorConfig,
    pub navigation: NavigationConfig,
    pub canvas: CanvasFileConfig,
    pub zoom: ZoomConfig,
    pub snap: SnapConfig,
    pub output: OutputConfig,
    pub background: BackgroundFileConfig,
    pub decorations: DecorationFileConfig,
    pub effects: EffectsFileConfig,
    pub backend: BackendFileConfig,
    pub autostart: Option<Vec<String>>,
    pub bindings: BindingsFileConfig,
    pub keybindings: Option<HashMap<String, String>>,
    pub mouse: MouseFileConfig,
    pub gestures: GestureFileConfig,
    pub touch: TouchFileConfig,
    pub env: HashMap<String, String>,
    pub xwayland: XwaylandConfig,
    /// Placement mode for newly mapped windows: `"auto"` (default), `"center"` or
    /// `"cursor"`.
    pub window_placement: Option<String>,
    /// Where a centering navigation parks the focused window in the viewport:
    /// `"center"` (default), an edge, or a corner.
    pub focus_placement: Option<String>,
    pub window_rules: Option<Vec<WindowRuleFile>>,
    pub layer_rules: Option<Vec<LayerRuleFile>>,
    pub outputs: Option<Vec<OutputRuleFile>>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct BindingsFileConfig {
    pub disable_defaults: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct BackendFileConfig {
    pub render_gpu: Option<String>,
    pub gpus: Option<String>,
    pub wait_for_frame_completion: Option<bool>,
    pub disable_direct_scanout: Option<bool>,
    pub disable_explicit_sync: Option<bool>,
    pub disable_hardware_cursor: Option<bool>,
    pub max_capture_fps: Option<u32>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct EffectsFileConfig {
    pub blur_radius: Option<u32>,
    pub blur_strength: Option<f64>,
    pub animate_blur: Option<bool>,
    pub animate_blur_fps: Option<u32>,
    pub animation_speed: Option<f64>,
    pub animation_scale: Option<f64>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct InputConfig {
    pub keyboard: KeyboardConfig,
    pub trackpad: TrackpadConfig,
    pub mouse: MouseDeviceFileConfig,
    pub touch: TouchDeviceFileConfig,
    pub tablet: TabletDeviceFileConfig,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct TabletDeviceFileConfig {
    pub map_to_output: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct TouchDeviceFileConfig {
    pub enable: Option<bool>,
    pub map_to_output: Option<String>,
    /// `[[input.touch.devices]]` per-device output overrides, first match
    /// wins over the scalar `map_to_output` above.
    pub devices: Option<Vec<TouchDeviceMapFile>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TouchDeviceMapFile {
    /// Input device name: a glob (`*` wildcards) or a `/regex/`, matched like
    /// window rules against the name libinput reports. A missing or empty
    /// name is dropped with a warning — it could never match.
    pub name: Option<String>,
    /// Connector name to pin this device to; `"none"` auto-detects.
    pub map_to_output: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct TrackpadConfig {
    pub tap_to_click: Option<bool>,
    pub natural_scroll: Option<bool>,
    pub tap_and_drag: Option<bool>,
    pub accel_speed: Option<f64>,
    pub accel_profile: Option<String>,
    pub click_method: Option<String>,
    pub disable_while_typing: Option<bool>,
    pub enable: Option<bool>,
    pub disable_on_external_mouse: Option<bool>,
    pub scroll_liftoff_damping: Option<bool>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct MouseDeviceFileConfig {
    pub accel_speed: Option<f64>,
    pub accel_profile: Option<String>,
    pub natural_scroll: Option<bool>,
    pub left_handed: Option<bool>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct KeyboardConfig {
    pub repeat_rate: Option<i32>,
    pub repeat_delay: Option<i32>,
    pub layout: Option<String>,
    pub variant: Option<String>,
    pub options: Option<String>,
    pub model: Option<String>,
    pub layout_independent: Option<bool>,
    pub num_lock: Option<bool>,
    pub caps_lock: Option<bool>,
    pub remember_layout_per_window: Option<bool>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct CursorConfig {
    pub theme: Option<String>,
    pub size: Option<u32>,
    pub inactive_opacity: Option<f64>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct NavigationConfig {
    pub camera_speed: Option<f64>,
    /// Renamed to `camera_speed`; kept only so a stale value yields a migration
    /// error instead of failing the whole parse via `deny_unknown_fields`.
    pub animation_speed: Option<f64>,
    pub auto_navigate_on_close: Option<bool>,
    pub auto_navigate_on_click: Option<bool>,
    pub nudge_step: Option<i32>,
    pub resize_step: Option<i32>,
    pub pan_step: Option<f64>,
    pub trackpad_speed: Option<f64>,
    pub mouse_speed: Option<f64>,
    pub touch_speed: Option<f64>,
    pub drift: Option<f64>,
    /// Renamed to `drift`; kept only so a stale value yields a migration error
    /// instead of failing the whole parse via `deny_unknown_fields`.
    pub friction: Option<f64>,
    pub anchors: Option<Vec<[f64; 2]>>,
    /// The canvas point (Y-up) home-toggle goes to and a new output's view
    /// starts centered on. Absent → the origin.
    pub home: Option<[f64; 2]>,
    /// Named canvas points (Y-up, window-center convention) that seed the
    /// runtime bookmark registry. Absent → the compiled corner defaults;
    /// present-but-empty → no seeds (explicit-empty escape hatch).
    pub bookmarks: Option<HashMap<String, [f64; 2]>>,
    pub edge_pan: EdgePanConfig,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct EdgePanConfig {
    pub zone: Option<f64>,
    pub speed_min: Option<f64>,
    pub speed_max: Option<f64>,
    /// Cursor edge-pan: pan when the bare cursor touches a screen edge, not just
    /// while dragging a window. Seeds the runtime switch at start and whenever a
    /// reload changes it.
    pub cursor_pan: Option<bool>,
    /// Activation zone for cursor edge-pan, px from the edge (kept small so it
    /// doesn't trigger accidentally — distinct from the window-drag `zone`).
    pub cursor_zone: Option<f64>,
    /// Delay before edge-pan starts at an edge bordering another output (ms).
    /// Defaults to 120. Set to 0 to disable.
    pub latency_ms: Option<u64>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SessionFileConfig {
    /// Convert client-initiated closes into suspended windows instead of
    /// destroying them. Per-window overridable via a `suspend_on_close` rule.
    pub suspend_on_close: Option<bool>,
    /// Save eligible windows to the durable session and bring them back as
    /// suspended windows on the next launch; `"relaunch"` also relaunches them
    /// at session start.
    pub restore_windows: Option<RestoreWindowsFile>,
    /// Seed each output's camera and zoom from the durable session on the next
    /// launch. On by default; off starts every output at its centered camera.
    pub restore_camera: Option<bool>,
    /// Restore the bookmark registry from the durable session on the next
    /// launch, overlaying saved bookmarks on top of the config seeds. On by
    /// default; off keeps runtime bookmark edits from persisting across restarts.
    pub restore_bookmarks: Option<bool>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct CanvasFileConfig {
    pub size: Option<CanvasSizeFile>,
    pub void: Option<bool>,
    pub outline: OutputOutlineConfig,
}

/// `[canvas] size`: a width and a height, or the name of an extent.
///
/// ```toml
/// size = [8000, 6000]   # fixed, around the origin
/// size = "windows"      # the box around the windows and the anchors
/// ```
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum CanvasSizeFile {
    Fixed([f64; 2]),
    Name(String),
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ZoomConfig {
    pub step: Option<f64>,
    pub fit_padding: Option<f64>,
    pub reset_on_new_window: Option<bool>,
    pub reset_on_activation: Option<bool>,
    pub touch_speed: Option<f64>,
    pub trackpad_speed: Option<f64>,
    pub mouse_speed: Option<f64>,
    pub interact_min: Option<f64>,
    pub max: Option<f64>,
    pub min: Option<ZoomMinFile>,
}

/// `[zoom] min`: a fixed floor as a number, or the name of the dynamic one.
///
/// ```toml
/// min = 0.25    # fixed floor
/// min = "fit"   # half of zoom-to-fit
/// ```
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum ZoomMinFile {
    Number(f64),
    Name(String),
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SnapConfig {
    pub enabled: Option<bool>,
    pub gap: Option<f64>,
    pub outer_gap: Option<f64>,
    pub distance: Option<f64>,
    pub break_force: Option<f64>,
    pub corners: Option<bool>,
    pub centers: Option<bool>,
    /// Renamed to `corners`; kept only so a stale value yields a migration
    /// warning instead of failing the whole parse via `deny_unknown_fields`.
    pub same_edge: Option<bool>,
    /// Renamed to `centers`; kept only so a stale value yields a migration
    /// warning instead of failing the whole parse via `deny_unknown_fields`.
    pub edge_center: Option<bool>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct OutputConfig {
    pub outline: Option<OutputOutlineConfig>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct OutputOutlineConfig {
    pub color: Option<String>,
    pub thickness: Option<i32>,
    pub opacity: Option<f64>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct BackgroundFileConfig {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub path: Option<String>,
    /// Optional image sampled by a `type = "shader"` background via `tex`.
    pub texture: Option<String>,
    /// Mirror-fold a `type = "tile"` image so non-seamless edges tile cleanly.
    pub mirror_tile: Option<bool>,
    pub cache_shader: Option<bool>,
    pub transparent_shader: Option<bool>,
    pub cache_budget_mb: Option<u32>,
    pub animate_fps: Option<u32>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct DecorationFileConfig {
    pub bg_color: Option<String>,
    pub fg_color: Option<String>,
    pub corner_radius: Option<i32>,
    pub default_mode: Option<String>,
    pub border_width: Option<i32>,
    pub border_color: Option<String>,
    pub border_color_focused: Option<String>,
    pub opacity: Option<f64>,
    pub opacity_focused: Option<f64>,
    pub blur: Option<bool>,
    pub shadow: Option<bool>,
    pub title_bar_height: Option<i32>,
    pub font: Option<String>,
    pub font_size: Option<u32>,
    pub font_weight: Option<String>,
    pub title_align: Option<String>,
}

/// Flexible `pass_keys` / `pass_mouse` TOML value: `true`/`false` OR a list of
/// combo strings.
///
/// Examples:
/// ```toml
/// pass_keys  = true                        # forward ALL keys
/// pass_keys  = ["mod+q", "ctrl+q"]         # forward only these combos
/// pass_mouse = ["alt+left"]                # forward only this mouse combo
/// ```
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum PassListFile {
    Bool(bool),
    List(Vec<String>),
}

/// A window rule's `widget` value: a bool, or the name of a widget kind.
///
/// ```toml
/// widget = true        # a widget nothing moves by hand
/// widget = "movable"   # a widget that still takes hand moves and resizes
/// ```
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum WidgetFile {
    Bool(bool),
    Name(String),
}

/// A window rule's `pinned_to_screen` value: a bool, or the name of an edge or
/// corner of the monitor.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum PinnedToScreenFile {
    Bool(bool),
    Name(String),
}

/// A window rule's `confine_pointer` value: a bool, or `"fullscreen"`.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum ConfinePointerFile {
    Bool(bool),
    Name(String),
}

/// A layer rule's `click_through` value: `false` or `"transparent"`.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum ClickThroughFile {
    Bool(bool),
    Name(String),
}

/// A `restore_windows` value, in `[session]` or a window rule: a bool, or the
/// name of a restore mode.
///
/// ```toml
/// restore_windows = true         # back as dormant stand-ins
/// restore_windows = "relaunch"   # back as stand-ins that relaunch at start
/// ```
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum RestoreWindowsFile {
    Bool(bool),
    Name(String),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WindowRuleFile {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub position: Option<[i64; 2]>,
    pub size: Option<[i32; 2]>,
    pub fullscreen: Option<bool>,
    /// `false` — don't focus or navigate the camera to this window when it
    /// first maps. Omit to keep the default focus-on-map behavior.
    pub focus_on_open: Option<bool>,
    /// `false` — don't follow the app's own requests for the focus.
    pub focus_on_request: Option<bool>,
    /// `false` — take no part in snapping: the window does not snap to its
    /// neighbours while dragged or resized, and they do not snap to it.
    pub snap: Option<bool>,
    /// Whether this window's edges resize it, whatever `[mouse] resize_on_border`
    /// says. A mouse binding such as `resize-window` resizes it either way.
    pub resize_on_border: Option<bool>,
    pub widget: Option<WidgetFile>,
    /// Pin the window to one output's screen space: it ignores pan/zoom and
    /// renders above normal windows. `position` is then output-relative, from
    /// the middle (Y-up) or inwards from the named edge, not a canvas coordinate.
    pub pinned_to_screen: Option<PinnedToScreenFile>,
    /// Override the global `suspend_on_close` for matched windows. Escape hatch
    /// for terminals / scratchpads that should always really close (or always
    /// suspend). `None` inherits the global setting.
    pub suspend_on_close: Option<bool>,
    /// Override the global `restore_windows` for matched windows, so an app can
    /// be kept out of (or opted into) the durable save, or relaunched at
    /// session start. Independent of `suspend_on_close`, which only governs
    /// closes. `None` inherits the global setting.
    pub restore_windows: Option<RestoreWindowsFile>,
    /// Keep the window's aspect ratio during interactive resizes; the ratio is
    /// taken at the start of each resize.
    pub preserve_aspect_ratio: Option<bool>,
    pub decoration: Option<String>,
    pub blur: Option<bool>,
    pub opacity: Option<f64>,
    pub confine_pointer: Option<ConfinePointerFile>,
    pub scroll_factor: Option<f64>,
    /// `true` — forward all keys to the app (game-friendly).
    /// `["mod+q", "ctrl+q"]` — forward only those combos; all others stay active.
    /// `false` — compositor handles everything normally (default).
    pub pass_keys: Option<PassListFile>,
    /// `true` — forward all `[mouse.*]` bindings over this window to the app.
    /// `["alt+left"]` — forward only those combos; all others stay active.
    /// `false` — compositor handles everything normally (default).
    pub pass_mouse: Option<PassListFile>,
    pub border_width: Option<i32>,
    pub border_color: Option<String>,
    pub border_color_focused: Option<String>,
    pub corner_radius: Option<i32>,
    pub shadow: Option<bool>,
    pub capture: Option<bool>,
    /// Output name (e.g. `"DP-1"`) this window should fullscreen onto, overriding
    /// the client-requested output.
    pub output: Option<String>,
    /// Read only to say that it is a key of `[[layer_rules]]`.
    pub layer_order: Option<i32>,
}

/// A rule for layer-shell surfaces, such as panels and launchers.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LayerRuleFile {
    pub namespace: String,
    /// The canvas point of the surface's middle (Y-up). Without it the surface
    /// stays on the screen.
    pub position: Option<[i64; 2]>,
    /// Stacking order among layer-shell surfaces on the same wlr-layer
    /// (higher = on top; ties keep map order).
    pub layer_order: Option<i32>,
    pub opacity: Option<f64>,
    pub blur: Option<bool>,
    pub border_width: Option<i32>,
    pub border_color: Option<String>,
    pub corner_radius: Option<i32>,
    pub shadow: Option<bool>,
    pub capture: Option<bool>,
    pub click_through: Option<ClickThroughFile>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct MouseFileConfig {
    /// Enable dragging a window's edge/corner to resize it.
    /// See [`super::Config::resize_on_border`].
    pub resize_on_border: Option<bool>,
    /// Propagate edge-drag resize to snapped neighbors.
    /// See [`super::Config::decoration_resize_snapped`].
    pub decoration_resize_snapped: Option<bool>,
    /// Propagate decoration-initiated fit (maximize/unmaximize) to snapped neighbors.
    /// See [`super::Config::decoration_fit_snapped`].
    pub decoration_fit_snapped: Option<bool>,
    /// Wins over the legacy `decoration_fit_snapped` key.
    pub decoration_maximize_snapped: Option<bool>,
    #[serde(rename = "on-window")]
    pub on_window: Option<HashMap<String, String>>,
    #[serde(rename = "on-canvas")]
    pub on_canvas: Option<HashMap<String, String>>,
    pub anywhere: Option<HashMap<String, String>>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct GestureFileConfig {
    pub swipe_threshold: Option<f64>,
    pub pinch_in_threshold: Option<f64>,
    pub pinch_out_threshold: Option<f64>,
    #[serde(rename = "on-window")]
    pub on_window: Option<HashMap<String, String>>,
    #[serde(rename = "on-canvas")]
    pub on_canvas: Option<HashMap<String, String>>,
    pub anywhere: Option<HashMap<String, String>>,
}

/// Touch gesture *bindings* and thresholds (`[touch]`) — distinct from
/// `[input.touch]` device settings (`TouchDeviceFileConfig`). Touch has no
/// modifiers, so the three context maps carry no chords. The three scale and
/// distance thresholds mirror `[gestures]`' names but are its own knobs, and
/// `swipe_threshold` is in mm; the four timings have no `[gestures]` counterpart
/// at all, since libinput recognizes the trackpad's gestures for us and only
/// touch arrives as raw down/motion/up. The timings are signed so a *negative*
/// floors to 0 with a warning like every other numeric key rather than failing
/// the whole file; a fractional or out-of-range value still fails to deserialize.
#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct TouchFileConfig {
    pub swipe_threshold: Option<f64>,
    pub pinch_in_threshold: Option<f64>,
    pub pinch_out_threshold: Option<f64>,
    pub tap_time: Option<i32>,
    pub double_tap_time: Option<i32>,
    pub hold_time: Option<i32>,
    pub tap_travel: Option<f64>,
    #[serde(rename = "on-window")]
    pub on_window: Option<HashMap<String, String>>,
    #[serde(rename = "on-canvas")]
    pub on_canvas: Option<HashMap<String, String>>,
    pub anywhere: Option<HashMap<String, String>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OutputRuleFile {
    pub name: String,
    pub scale: Option<f64>,
    pub transform: Option<String>,
    pub position: Option<::toml::Value>,
    pub mode: Option<String>,
    pub hot_corners: Option<HotCornersFile>,
    pub focus_placement: Option<String>,
    pub outer_gap: Option<f64>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct HotCornersFile {
    pub threshold: Option<f64>,
    pub top_left: Option<String>,
    pub top_right: Option<String>,
    pub bottom_left: Option<String>,
    pub bottom_right: Option<String>,
    pub disable_when_fullscreen: Option<bool>,
    pub disable_while_dragging: Option<bool>,
}

#[derive(Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct XwaylandConfig {
    pub enabled: bool,
    pub path: String,
}

impl Default for XwaylandConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            path: "xwayland-satellite".to_string(),
        }
    }
}

/// Set by `--config`, held in-process so children don't inherit it the way they
/// would a `DRIFTWM_CONFIG` set on the process env.
static CONFIG_PATH_OVERRIDE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Point [`config_path`] at `path` for the rest of the process. Only the first
/// call takes effect.
pub fn set_config_path(path: &std::path::Path) {
    let _ = CONFIG_PATH_OVERRIDE.set(expand_config_path(path.as_os_str().to_owned()));
}

pub fn config_path() -> std::path::PathBuf {
    if let Some(path) = CONFIG_PATH_OVERRIDE.get() {
        return path.clone();
    }
    if let Some(p) = std::env::var_os("DRIFTWM_CONFIG") {
        return expand_config_path(p);
    }
    config_path_in(
        std::env::var("XDG_CONFIG_HOME").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    )
}

/// [`config_path`] without the overrides, from the values of `XDG_CONFIG_HOME` and `HOME`.
/// An `XDG_CONFIG_HOME` that is not an absolute path (empty included) counts as unset.
pub fn config_path_in(xdg_config_home: Option<&str>, home: Option<&str>) -> std::path::PathBuf {
    let config_dir = match xdg_config_home.filter(|dir| std::path::Path::new(dir).is_absolute()) {
        Some(dir) => dir.to_string(),
        None => format!("{}/.config", home.unwrap_or(".")),
    };
    std::path::PathBuf::from(config_dir).join("driftwm/config.toml")
}

/// `~/` expanded; a non-UTF-8 path is taken as is rather than falling through
/// to the default.
fn expand_config_path(path: std::ffi::OsString) -> std::path::PathBuf {
    match path.into_string() {
        Ok(p) => std::path::PathBuf::from(expand_tilde(&p)),
        Err(p) => std::path::PathBuf::from(p),
    }
}

pub fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return format!("{home}/{rest}");
    }
    path.to_string()
}
