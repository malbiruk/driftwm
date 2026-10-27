mod defaults;

mod parse;
mod parse_helpers;
mod toml;
mod types;

pub use parse::{
    ACTION_NAMES, parse_action, parse_direction, parse_gesture_binding, parse_gesture_config_entry,
    parse_gesture_trigger, parse_key_combo, parse_mouse_action, parse_mouse_binding,
    parse_tap_combo, parse_touch_config_entry, parse_touch_trigger,
};
pub use toml::{config_path, set_config_path};
pub use types::*;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;

use smithay::backend::input::AxisSource;
use smithay::input::keyboard::{Keysym, ModifiersState};
#[cfg(test)]
use smithay::utils::Transform;
use smithay::utils::{Logical, Point};

use defaults::{
    default_bindings, default_gesture_bindings, default_mouse_bindings, default_touch_bindings,
};
use parse_helpers::{
    Warnings, clamp_warn, collect_warn, non_negative, parse_backend_config,
    parse_decoration_config, parse_effects_config, parse_focus_placement, parse_output_outline,
    parse_output_rule, parse_window_rule, positive_or_default,
};
use toml::{ConfigFile, expand_tilde};

/// Env vars the compositor sets as toolkit fallbacks.
/// `[env]` config entries take precedence over these.
const TOOLKIT_DEFAULTS: &[(&str, &str)] = &[
    ("MOZ_ENABLE_WAYLAND", "1"),
    ("QT_QPA_PLATFORM", "wayland;xcb"),
    ("SDL_VIDEODRIVER", "wayland,x11"),
    ("GDK_BACKEND", "wayland,x11"),
    ("ELECTRON_OZONE_PLATFORM_HINT", "wayland"),
];

/// Seed bookmarks when `[navigation.bookmarks]` is absent: the four canvas
/// corners, matching the default `go-to-bookmark 1..4` keybindings. Y-up.
const DEFAULT_BOOKMARKS: &[(&str, [f64; 2])] = &[
    ("1", [-1750.0, 1750.0]),
    ("2", [1750.0, 1750.0]),
    ("3", [1750.0, -1750.0]),
    ("4", [-1750.0, -1750.0]),
];

/// The finger count of a per-direction swipe trigger
/// (`swipe-up/down/left/right`), or `None` for any other trigger.
fn swipe_direction_fingers(trigger: &GestureTrigger) -> Option<u32> {
    match trigger {
        GestureTrigger::SwipeUp { fingers }
        | GestureTrigger::SwipeDown { fingers }
        | GestureTrigger::SwipeLeft { fingers }
        | GestureTrigger::SwipeRight { fingers } => Some(*fingers),
        _ => None,
    }
}

/// The base `…-swipe` combo string of a per-direction combo, e.g.
/// `"mod+3-finger-swipe-right"` → `"mod+3-finger-swipe"`.
fn base_swipe_str(combo: &str) -> String {
    let lower = combo.to_lowercase();
    for suffix in ["-up", "-down", "-left", "-right"] {
        if lower.ends_with(suffix) {
            return combo[..combo.len() - suffix.len()].to_string();
        }
    }
    combo.to_string()
}

/// Per-direction bindings that can never fire: their base `Swipe` (same key,
/// resolved with the anywhere fallback) is a continuous action in every context
/// the binding is reachable in, so the continuous pan/zoom always claims the
/// swipe before the one-shot direction engine runs. Returns
/// `(context, combo, base_combo)` triples (context included so the message can
/// scope the claim — the same combo may fire in another context). `base_key`
/// maps a per-direction key to its base `Swipe` key.
fn shadowed_direction_bindings<K: Eq + Hash + Clone>(
    bindings: &ContextBindings<K, GestureConfigEntry>,
    candidates: &[(BindingContext, K, String)],
    base_key: impl Fn(&K) -> Option<K>,
) -> Vec<(BindingContext, String, String)> {
    let mut warned: HashSet<(BindingContext, String)> = HashSet::new();
    let mut out = Vec::new();
    for (ctx, key, combo) in candidates {
        let Some(base) = base_key(key) else {
            continue;
        };
        // Skip a candidate a later `none` / rebind removed from the final map.
        let present = match ctx {
            BindingContext::OnWindow => bindings.on_window.contains_key(key),
            BindingContext::OnCanvas => bindings.on_canvas.contains_key(key),
            BindingContext::Anywhere => bindings.anywhere.contains_key(key),
        };
        if !present {
            continue;
        }
        // An anywhere binding is active over both concrete contexts; a
        // context-specific one only over its own.
        let reachable = match ctx {
            BindingContext::Anywhere => vec![BindingContext::OnWindow, BindingContext::OnCanvas],
            other => vec![*other],
        };
        let shadowed = reachable.iter().all(|cc| {
            matches!(
                bindings.lookup(&base, *cc),
                Some(GestureConfigEntry::Continuous(_))
            )
        });
        if shadowed && warned.insert((*ctx, combo.clone())) {
            out.push((*ctx, combo.clone(), base_swipe_str(combo)));
        }
    }
    out
}

/// The `[section]` sub-table name of a binding context (`on-window`, etc.).
fn context_table(context: BindingContext) -> &'static str {
    match context {
        BindingContext::OnWindow => "on-window",
        BindingContext::OnCanvas => "on-canvas",
        BindingContext::Anywhere => "anywhere",
    }
}

/// Session-persistence settings (`[session]`).
#[derive(Debug, PartialEq)]
pub struct SessionConfig {
    /// When true, a client-initiated close (titlebar X, in-app quit, shell exit)
    /// leaves a suspended window behind instead of destroying the window.
    /// Overridable per window rule. Read at close time, so hot-reload applies.
    pub suspend_on_close: bool,
    /// When true, eligible windows are serialized into the rolling durable save
    /// and materialized as suspended windows on the next launch. Read at use, so
    /// hot-reload applies.
    pub restore_windows: bool,
    /// When true, each output's camera and zoom are seeded from the durable
    /// session on the next launch. Read at load time, so a mid-session flip
    /// takes effect on the next launch, not immediately.
    pub restore_camera: bool,
    /// When true, the saved bookmark registry is overlaid on top of the config
    /// seeds at launch, so runtime bookmark edits survive across restarts.
    /// Read at load time.
    pub restore_bookmarks: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TabletSettings {
    pub map_to_output: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Config {
    pub mod_key: ModKey,
    pub focus_follows_mouse: bool,
    /// Session persistence: close-to-suspend, window restore, and camera restore.
    pub session: SessionConfig,
    /// Multiplier for trackpad scroll and gesture pan deltas. 1.0 = raw trackpad.
    pub trackpad_speed: f64,
    /// Multiplier for mouse drag pan (Mod+LMB or LMB on canvas). 1.0 = direct.
    pub mouse_speed: f64,
    /// Multiplier for touchscreen pan gestures.
    pub touch_speed: f64,
    /// Scroll momentum on a 0–1 scale: 0 = off, 0.5 = default, 1 = floatiest.
    pub drift: f64,
    /// Pixels per nudge-window step, and per move-to-snap step
    /// (Mod+Shift+Arrow) with no stop that way.
    pub nudge_step: i32,
    /// Pixels per grow-window / shrink-window step (no default binding), and
    /// per resize-to-snap shrink with no stop inside the window.
    pub resize_step: i32,
    /// Pixels per keyboard pan (Mod+Ctrl+Arrow).
    pub pan_step: f64,
    /// Keyboard repeat delay (ms) and rate (keys/sec).
    pub repeat_delay: i32,
    pub repeat_rate: i32,
    /// Edge auto-pan: activation zone width in pixels from viewport edge.
    pub edge_zone: f64,
    /// Edge auto-pan: speed range (px/frame). Quadratic ramp from min to max.
    pub edge_pan_min: f64,
    pub edge_pan_max: f64,
    /// Cursor edge-pan: pan the viewport when the bare cursor touches a screen
    /// edge (toggle with `toggle-cursor-pan`). This is the startup default.
    pub edge_pan_cursor: bool,
    /// Cursor edge-pan activation zone, px from the edge.
    pub edge_pan_cursor_zone: f64,
    /// Edge auto-pan: delay at an edge bordering another output (ms). Gives a
    /// brief grace period for crossing monitors without changing the feel of
    /// outer edges. Applies to window-drag and bare-cursor edge-pan.
    pub edge_pan_latency_ms: u64,
    /// Base lerp factor for camera animation (frame-rate independent), in (0, 1].
    /// Lower = smoother; 1 = instant; 0 would freeze the camera.
    pub camera_speed: f64,
    /// On close, pan the camera to the newly focused window (true). When false,
    /// focus only moves to an already-visible window — never off-screen.
    pub auto_navigate_on_close: bool,
    /// On a completed click on a partially off-screen window, pan the camera to
    /// bring it fully into view (true). A fully visible window keeps focus-only.
    pub auto_navigate_on_click: bool,
    /// Modifiers held during Alt-Tab window cycling, derived from the
    /// `cycle-windows forward` binding. Releasing them commits the selection.
    pub cycle_hold: Modifiers,
    /// Zoom step multiplier per keypress. 1.1 = 10% per press.
    pub zoom_step: f64,
    /// Touchscreen gesture zoom speed multiplier.
    pub zoom_touch_speed: f64,
    /// Trackpad pinch-zoom speed multiplier.
    pub zoom_trackpad_speed: f64,
    /// Mouse-wheel zoom speed multiplier.
    pub zoom_mouse_speed: f64,
    /// Padding (viewport/screen pixels) around the bounding box for ZoomToFit.
    /// Screen-space so the gutter is consistent regardless of the resulting zoom.
    pub zoom_fit_padding: f64,
    /// Animate zoom back to 1.0 when a new window is mapped
    /// (true) or preserve current zoom (false).
    pub zoom_reset_on_new_window: bool,
    /// Animate zoom back to 1.0 when an off-screen window requests activation
    /// (xdg-activation or foreign-toplevel click) (true) or just pan to it at current zoom (false).
    pub zoom_reset_on_activation: bool,
    /// Zoom threshold (1.0 = 100%) below which canvas windows stop receiving
    /// pointer input: a left click centers the window under the cursor, a drag
    /// anywhere on it moves it. `0.0` disables the feature (strict `<`
    /// comparison, so the sentinel needs no special case).
    pub zoom_interact_min: f64,
    pub snap_enabled: bool,
    pub snap_gap: f64,
    /// Inset from the usable area's edge to a window's title bar / content edge
    /// under fill, parking, focus-nearest's reveal and resize-to-snap's stop.
    pub snap_outer_gap: f64,
    pub snap_distance: f64,
    pub snap_break_force: f64,
    pub snap_corners: bool,
    pub snap_centers: bool,
    pub background: BackgroundConfig,
    pub trackpad: TrackpadSettings,
    pub mouse_device: MouseDeviceSettings,
    pub touch: TouchSettings,
    pub tablet: TabletSettings,
    pub gesture_thresholds: GestureThresholds,
    pub touch_thresholds: TouchThresholds,
    pub layout_independent: bool,
    pub keyboard_layout: KeyboardLayout,
    /// Restore each window's last-used keyboard layout when it regains focus.
    pub remember_layout_per_window: bool,
    pub autostart: Vec<String>,
    pub cursor_theme: Option<String>,
    pub cursor_size: Option<u32>,
    /// Cursor opacity on non-active outputs (0.0 = hidden, 1.0 = full).
    pub inactive_cursor_opacity: f64,
    pub decorations: DecorationConfig,
    pub output_outline: OutputOutlineSettings,
    pub nav_anchors: Vec<Point<f64, Logical>>,
    /// The bookmark registry seed: named canvas points (Y-up, window-center
    /// convention) that populate `DriftWm::bookmarks` at startup. This is a
    /// seed only — the live registry is the source of truth once running.
    pub navigation_bookmarks: BTreeMap<String, [f64; 2]>,
    pub backend: BackendConfig,
    pub effects: EffectsConfig,
    pub window_rules: Vec<WindowRule>,
    pub xwayland_enabled: bool,
    pub xwayland_path: String,
    pub window_placement: WindowPlacement,
    pub focus_placement: FocusPlacement,
    pub env: HashMap<String, String>,
    /// Pre-merged env passed to spawned child processes via `Command::envs()`.
    /// Layers (later wins): toolkit defaults → XCURSOR_* → user `[env]`. Built
    /// once in `from_raw` so we never touch process env at runtime.
    pub child_env: HashMap<String, String>,
    pub output_configs: Vec<OutputConfig>,
    bindings: HashMap<KeyCombo, Action>,
    /// Tap-modifier bindings: a bare modifier chord (e.g. `alt+shift`) that
    /// fires its action when the chord is pressed and released with no other
    /// key on top. Keyed by the exact modifier set.
    tap_bindings: HashMap<Modifiers, Action>,
    pub mouse: ContextBindings<MouseBinding, MouseAction>,
    /// When `true` (default), dragging a window's edge or corner resizes it
    /// via the invisible resize border (SSD frame or CSD margin). When `false`,
    /// that border is inert — resize only through explicit bindings (e.g.
    /// `alt+RMB`) or gestures.
    pub resize_on_border: bool,
    /// When `true`, resizing a window by dragging its edge (SSD or CSD
    /// border) propagates to every window connected to it via snap
    /// adjacency. Keybinding and gesture resize are unaffected — their bound
    /// action decides.
    pub decoration_resize_snapped: bool,
    /// When `true`, maximize/unmaximize initiated via window decoration
    /// (CSD maximize button, SSD title-bar double-click, xdg/foreign-toplevel
    /// set_maximized) propagates to every window connected via snap adjacency.
    /// Keybinding and gesture fit are unaffected — their bound action decides.
    pub decoration_fit_snapped: bool,
    pub gestures: ContextBindings<GestureBinding, GestureConfigEntry>,
    /// Touch gesture bindings (`[touch]`), keyed by bare trigger (no modifiers).
    /// Named `touch_gestures` because `touch` is the `[input.touch]` device settings.
    pub touch_gestures: ContextBindings<GestureTrigger, GestureConfigEntry>,
    pub num_lock: bool,
    pub caps_lock: bool,
}

impl Config {
    /// Inset from the usable area to a window's visual frame, in canvas px.
    /// `outer_gap` measures to the title bar / content edge and the border lies
    /// outside it, so the frame sits one border closer — outside the usable
    /// area at 0.
    pub fn outer_frame_inset(&self, border_width: i32) -> f64 {
        self.snap_outer_gap - border_width as f64
    }

    pub fn lookup(&self, modifiers: &ModifiersState, sym: Keysym) -> Option<&Action> {
        let mut combo = KeyCombo {
            modifiers: Modifiers::from_state(modifiers),
            sym,
        };
        combo.normalize();
        self.bindings.get(&combo)
    }

    /// Look up a tap-modifier binding by the completed chord's modifier set.
    pub fn tap_lookup(&self, mods: &Modifiers) -> Option<&Action> {
        self.tap_bindings.get(mods)
    }

    /// Look up a mouse button action by modifier state, button code, and context.
    pub fn mouse_button_lookup_ctx(
        &self,
        modifiers: &ModifiersState,
        button: u32,
        context: BindingContext,
    ) -> Option<&MouseAction> {
        let binding = MouseBinding {
            modifiers: Modifiers::from_state(modifiers),
            trigger: MouseTrigger::Button(button),
        };
        self.mouse.lookup(&binding, context)
    }

    /// Look up a discrete wheel-notch action (wheel-up / wheel-down).
    pub fn mouse_wheel_step_lookup_ctx(
        &self,
        modifiers: &ModifiersState,
        up: bool,
        context: BindingContext,
    ) -> Option<&MouseAction> {
        let binding = MouseBinding {
            modifiers: Modifiers::from_state(modifiers),
            trigger: MouseTrigger::for_wheel_step(up),
        };
        self.mouse.lookup(&binding, context)
    }

    /// Look up a mouse scroll action by modifier state, axis source, and context.
    pub fn mouse_scroll_lookup_ctx(
        &self,
        modifiers: &ModifiersState,
        source: AxisSource,
        context: BindingContext,
    ) -> Option<&MouseAction> {
        let binding = MouseBinding {
            modifiers: Modifiers::from_state(modifiers),
            trigger: MouseTrigger::for_axis_source(source),
        };
        self.mouse.lookup(&binding, context)
    }

    /// Look up a gesture action by modifier state, trigger, and context.
    pub fn gesture_lookup(
        &self,
        modifiers: &ModifiersState,
        trigger: &GestureTrigger,
        context: BindingContext,
    ) -> Option<&GestureConfigEntry> {
        let binding = GestureBinding {
            modifiers: Modifiers::from_state(modifiers),
            trigger: trigger.clone(),
        };
        self.gestures.lookup(&binding, context)
    }

    /// Look up a touch gesture action by trigger and context. Touch has no
    /// modifiers, so the trigger is the key directly.
    pub fn touch_lookup(
        &self,
        trigger: &GestureTrigger,
        context: BindingContext,
    ) -> Option<&GestureConfigEntry> {
        self.touch_gestures.lookup(trigger, context)
    }

    /// Find the output config for a given connector name (e.g. "eDP-1"). An
    /// exact-name entry always wins; a `name = "*"` entry is the fallback for
    /// any output without one.
    pub fn output_config(&self, connector_name: &str) -> Option<&OutputConfig> {
        self.output_configs
            .iter()
            .find(|c| c.name == connector_name)
            .or_else(|| self.output_configs.iter().find(|c| c.name == "*"))
    }

    /// Parse a TOML string into a Config. Useful for testing and config reload.
    /// Does NOT set env vars (unlike `load()`).
    pub fn from_toml(toml_str: &str) -> Result<Self, ::toml::de::Error> {
        Self::from_toml_collect(toml_str).map(|(c, _)| c)
    }

    /// Parse a TOML string into a Config, collecting validation warnings
    /// (out-of-bounds values, deprecated fields, etc.) alongside.
    pub fn from_toml_collect(toml_str: &str) -> Result<(Self, Vec<String>), ::toml::de::Error> {
        let raw: ConfigFile = ::toml::from_str(toml_str)?;
        Ok(Self::from_raw_collect(raw))
    }

    /// Load config from `$XDG_CONFIG_HOME/driftwm/config.toml` (or `~/.config/driftwm/config.toml`).
    /// Missing file → all defaults. Parse failure → error log + all defaults.
    pub fn load() -> Self {
        Self::load_from(&config_path())
    }

    /// Like `load()` but returns config file warnings (out-of-bounds values, etc.)
    /// alongside the config so callers can surface them in the on-screen error bar.
    pub fn load_collect() -> (Self, Vec<String>) {
        Self::load_from_collect(&config_path())
    }

    /// Load config from an explicit path. Used by `--config <path>` CLI arg.
    /// Missing file → all defaults. Parse failure → error log + all defaults.
    pub fn load_from(config_path: &std::path::Path) -> Self {
        Self::load_from_collect(config_path).0
    }

    /// Like `load_from` but returns config file warnings alongside the config.
    pub fn load_from_collect(config_path: &std::path::Path) -> (Self, Vec<String>) {
        let (raw, mut warnings) = match std::fs::read_to_string(config_path) {
            Ok(contents) => {
                tracing::info!("Loaded config from {}", config_path.display());
                match ::toml::from_str::<ConfigFile>(&contents) {
                    Ok(cf) => (cf, vec![]),
                    Err(e) => {
                        let msg = format!("config error: {e}");
                        tracing::error!("{msg}");
                        (ConfigFile::default(), vec![msg])
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!("No config file found, using defaults");
                (ConfigFile::default(), vec![])
            }
            Err(e) => {
                let msg = format!("config: failed to read {}: {e}", config_path.display());
                tracing::error!("{msg}");
                (ConfigFile::default(), vec![msg])
            }
        };
        let (cfg, extra) = Self::from_raw_collect(raw);
        warnings.extend(extra);
        (cfg, warnings)
    }

    /// Validate the config file at `path` without applying it. `Err` is a hard
    /// read or parse failure; `Ok` carries the non-fatal value warnings. A missing
    /// file is not a failure: the compositor runs on built-in defaults.
    pub fn check_from(path: &std::path::Path) -> Result<Vec<String>, String> {
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(format!("config: failed to read {}: {e}", path.display())),
        };
        Self::from_toml_collect(&contents)
            .map(|(_, warnings)| warnings)
            .map_err(|e| format!("config error: {e}"))
    }

    /// Build a Config from a parsed (but unvalidated) ConfigFile.
    /// Never touches process env — child env is built into `child_env` and
    /// applied via `Command::envs()` per spawn.
    fn from_raw(raw: ConfigFile) -> Self {
        Self::from_raw_collect(raw).0
    }

    /// Like `from_raw` but returns config file warnings (out-of-bounds values,
    /// deprecated fields, etc.) alongside the config so callers can surface
    /// them in the on-screen error bar.
    fn from_raw_collect(raw: ConfigFile) -> (Self, Vec<String>) {
        let mut errors: Warnings = Vec::new();

        /// Collect a validation warning: log it and also push to the errors vec.
        macro_rules! warn_and_collect {
            ($fmt:literal $(, $arg:expr)* $(,)?) => {
                collect_warn(&mut errors, format!($fmt $(, $arg)*))
            };
        }

        let mod_key = match raw.mod_key.as_deref() {
            Some("alt") => ModKey::Alt,
            Some("super") | None => ModKey::Super,
            Some("mod3") => ModKey::Mod3,
            Some(other) => {
                warn_and_collect!("config: unknown mod_key '{other}', using super");
                ModKey::Super
            }
        };

        let window_placement = match raw.window_placement.as_deref() {
            Some("cursor") => WindowPlacement::Cursor,
            Some("center") => WindowPlacement::Center,
            Some("auto") | None => WindowPlacement::Auto,
            Some(other) => {
                warn_and_collect!("config: unknown window_placement '{other}', using auto");
                WindowPlacement::Auto
            }
        };

        let focus_placement = match raw.focus_placement.as_deref() {
            None => FocusPlacement::Center,
            Some(s) => match parse_focus_placement(s) {
                Some(p) => p,
                None => {
                    warn_and_collect!("config: unknown focus_placement '{s}', using center");
                    FocusPlacement::Center
                }
            },
        };

        let mut disable_keys = false;
        let mut disable_mouse = false;
        let mut disable_gestures = false;
        let mut disable_touch = false;
        for cat in raw.bindings.disable_defaults.into_iter().flatten() {
            match cat.as_str() {
                "keys" => disable_keys = true,
                "mouse" => disable_mouse = true,
                "gestures" => disable_gestures = true,
                "touch" => disable_touch = true,
                other => warn_and_collect!(
                    "config: unknown bindings.disable_defaults category '{other}' \
                     (expected \"keys\", \"mouse\", \"gestures\", or \"touch\")"
                ),
            }
        }

        let mut bindings: HashMap<KeyCombo, Action> = if disable_keys {
            HashMap::new()
        } else {
            default_bindings(mod_key)
                .into_iter()
                .map(|(mut k, v)| {
                    k.normalize();
                    (k, v)
                })
                .collect()
        };

        let mut tap_bindings: HashMap<Modifiers, Action> = HashMap::new();
        if let Some(user_bindings) = raw.keybindings {
            for (key_str, action_str) in &user_bindings {
                // A bare modifier chord (no keysym) is a tap-modifier binding.
                if let Some(tap_result) = parse::parse_tap_combo(key_str, mod_key) {
                    match tap_result {
                        Ok(mods) => {
                            if action_str == "none" {
                                tap_bindings.remove(&mods);
                            } else {
                                match parse_action(action_str) {
                                    Ok(action) => {
                                        tap_bindings.insert(mods, action);
                                    }
                                    Err(e) => warn_and_collect!(
                                        "config: invalid action '{action_str}': {e}"
                                    ),
                                }
                            }
                        }
                        Err(e) => warn_and_collect!("config: invalid tap binding '{key_str}': {e}"),
                    }
                    continue;
                }
                match parse_key_combo(key_str, mod_key) {
                    Ok(mut combo) => {
                        combo.normalize();
                        if action_str == "none" {
                            bindings.remove(&combo);
                        } else {
                            match parse_action(action_str) {
                                Ok(action) => {
                                    bindings.insert(combo, action);
                                }
                                Err(e) => {
                                    warn_and_collect!("config: invalid action '{action_str}': {e}");
                                }
                            }
                        }
                    }
                    Err(e) => warn_and_collect!("config: invalid key combo '{key_str}': {e}"),
                }
            }
        }

        // The cycle "hold" modifier — released to commit an Alt-Tab cycle — is
        // whatever `cycle-windows forward` is bound to, so rebinding the cycle
        // key moves the hold modifier with it. Reading the forward binding (not
        // backward) keeps the backward binding's extra shift out of the set.
        let cycle_hold = bindings
            .iter()
            .find(|(_, action)| matches!(action, Action::CycleWindows { backward: false }))
            .map(|(combo, _)| combo.modifiers.clone())
            .filter(|m| !m.is_empty())
            .unwrap_or(Modifiers {
                alt: true,
                ..Modifiers::EMPTY
            });

        let resize_on_border = raw.mouse.resize_on_border.unwrap_or(true);
        let decoration_resize_snapped = raw.mouse.decoration_resize_snapped.unwrap_or(true);
        let decoration_fit_snapped = raw.mouse.decoration_fit_snapped.unwrap_or(true);
        let mut mouse_bindings = if disable_mouse {
            ContextBindings::empty()
        } else {
            default_mouse_bindings(mod_key)
        };
        for (ctx, section) in [
            (BindingContext::OnWindow, raw.mouse.on_window),
            (BindingContext::OnCanvas, raw.mouse.on_canvas),
            (BindingContext::Anywhere, raw.mouse.anywhere),
        ] {
            if let Some(entries) = section {
                for (key_str, action_str) in &entries {
                    match parse_mouse_binding(key_str, mod_key) {
                        Ok(binding) => {
                            if action_str == "none" {
                                mouse_bindings.remove(ctx, &binding);
                            } else {
                                match parse_mouse_action(action_str) {
                                    Ok(action) => {
                                        mouse_bindings.insert(ctx, binding, action);
                                    }
                                    Err(e) => {
                                        warn_and_collect!(
                                            "config: invalid mouse action '{action_str}': {e}"
                                        );
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            warn_and_collect!("config: invalid mouse binding '{key_str}': {e}")
                        }
                    }
                }
            }
        }

        let mut gesture_bindings = if disable_gestures {
            ContextBindings::empty()
        } else {
            default_gesture_bindings(mod_key)
        };
        // (context, per-direction binding, original combo string) recorded here and
        // checked for base-swipe shadowing once all bindings are built.
        let mut gesture_dir_candidates: Vec<(BindingContext, GestureBinding, String)> = Vec::new();
        for (ctx, section) in [
            (BindingContext::OnWindow, raw.gestures.on_window),
            (BindingContext::OnCanvas, raw.gestures.on_canvas),
            (BindingContext::Anywhere, raw.gestures.anywhere),
        ] {
            if let Some(entries) = section {
                for (key_str, action_str) in &entries {
                    match parse_gesture_binding(key_str, mod_key) {
                        Ok(binding) => {
                            if action_str == "none" {
                                gesture_bindings.remove(ctx, &binding);
                            } else {
                                match parse_gesture_config_entry(&binding.trigger, action_str) {
                                    Ok(entry) => {
                                        if swipe_direction_fingers(&binding.trigger).is_some() {
                                            gesture_dir_candidates.push((
                                                ctx,
                                                binding.clone(),
                                                key_str.clone(),
                                            ));
                                        }
                                        gesture_bindings.insert(ctx, binding, entry);
                                    }
                                    Err(e) => {
                                        warn_and_collect!(
                                            "config: invalid gesture binding '{key_str}' = '{action_str}': {e}"
                                        );
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            warn_and_collect!("config: invalid gesture binding '{key_str}': {e}")
                        }
                    }
                }
            }
        }

        let mut touch_bindings = if disable_touch {
            ContextBindings::empty()
        } else {
            default_touch_bindings()
        };
        let mut touch_dir_candidates: Vec<(BindingContext, GestureTrigger, String)> = Vec::new();
        for (ctx, section) in [
            (BindingContext::OnWindow, raw.touch.on_window),
            (BindingContext::OnCanvas, raw.touch.on_canvas),
            (BindingContext::Anywhere, raw.touch.anywhere),
        ] {
            if let Some(entries) = section {
                for (key_str, action_str) in &entries {
                    match parse_touch_trigger(key_str) {
                        Ok(trigger) => {
                            if action_str == "none" {
                                touch_bindings.remove(ctx, &trigger);
                            } else {
                                match parse_touch_config_entry(&trigger, action_str) {
                                    Ok(entry) => {
                                        if swipe_direction_fingers(&trigger).is_some() {
                                            touch_dir_candidates.push((
                                                ctx,
                                                trigger.clone(),
                                                key_str.clone(),
                                            ));
                                        }
                                        touch_bindings.insert(ctx, trigger, entry);
                                    }
                                    Err(e) => {
                                        warn_and_collect!(
                                            "config: invalid touch binding '{key_str}' = '{action_str}': {e}"
                                        );
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            warn_and_collect!("config: invalid touch binding '{key_str}': {e}")
                        }
                    }
                }
            }
        }

        let gesture_shadows =
            shadowed_direction_bindings(&gesture_bindings, &gesture_dir_candidates, |b| {
                swipe_direction_fingers(&b.trigger).map(|fingers| GestureBinding {
                    modifiers: b.modifiers.clone(),
                    trigger: GestureTrigger::Swipe { fingers },
                })
            });
        let touch_shadows =
            shadowed_direction_bindings(&touch_bindings, &touch_dir_candidates, |t| {
                swipe_direction_fingers(t).map(|fingers| GestureTrigger::Swipe { fingers })
            });
        for (section, (ctx, combo, base)) in gesture_shadows
            .into_iter()
            .map(|s| ("gestures", s))
            .chain(touch_shadows.into_iter().map(|s| ("touch", s)))
        {
            let table = context_table(ctx);
            warn_and_collect!(
                "config: [{section}.{table}] \"{combo}\" will never fire: \
                 \"{base}\" is bound to a continuous action"
            );
        }

        let background = BackgroundConfig {
            mirror_tile: raw.background.mirror_tile.unwrap_or(false),
            cache_shader: raw.background.cache_shader.unwrap_or(false),
            transparent_shader: raw.background.transparent_shader.unwrap_or(false),
            cache_budget_mb: raw.background.cache_budget_mb.unwrap_or(128),
            animate_fps: raw.background.animate_fps.unwrap_or(0).min(1000),
            kind: resolve_background_kind(raw.background, &mut errors),
        };

        let trackpad = {
            let t = &raw.input.trackpad;
            let accel_profile = match t.accel_profile.as_deref() {
                Some("flat") => AccelProfile::Flat,
                Some("adaptive") | None => AccelProfile::Adaptive,
                Some(other) => {
                    warn_and_collect!(
                        "config: unknown trackpad accel_profile '{other}', using adaptive"
                    );
                    AccelProfile::Adaptive
                }
            };
            TrackpadSettings {
                tap_to_click: t.tap_to_click.unwrap_or(true),
                natural_scroll: t.natural_scroll.unwrap_or(true),
                tap_and_drag: t.tap_and_drag.unwrap_or(true),
                accel_speed: clamp_warn(
                    t.accel_speed.unwrap_or(0.0),
                    -1.0,
                    1.0,
                    "trackpad.accel_speed",
                    &mut errors,
                ),
                accel_profile,
                // `"none"` means "use the libinput device default", same as unset.
                click_method: t.click_method.clone().filter(|m| m.as_str() != "none"),
                disable_while_typing: t.disable_while_typing.unwrap_or(true),
                // `enable = false` wins: a trackpad the user turned off outright
                // shouldn't come back the moment the mouse is unplugged.
                send_events: match (
                    t.enable.unwrap_or(true),
                    t.disable_on_external_mouse.unwrap_or(false),
                ) {
                    (false, _) => SendEvents::Disabled,
                    (true, true) => SendEvents::DisabledOnExternalMouse,
                    (true, false) => SendEvents::Enabled,
                },
            }
        };

        let mouse_device = {
            let m = &raw.input.mouse;
            let accel_profile = match m.accel_profile.as_deref() {
                Some("adaptive") => AccelProfile::Adaptive,
                Some("flat") | None => AccelProfile::Flat,
                Some(other) => {
                    warn_and_collect!("config: unknown mouse accel_profile '{other}', using flat");
                    AccelProfile::Flat
                }
            };
            MouseDeviceSettings {
                accel_speed: clamp_warn(
                    m.accel_speed.unwrap_or(0.0),
                    -1.0,
                    1.0,
                    "mouse.accel_speed",
                    &mut errors,
                ),
                accel_profile,
                natural_scroll: m.natural_scroll.unwrap_or(false),
                left_handed: m.left_handed.unwrap_or(false),
            }
        };

        let touch = {
            let t = &raw.input.touch;
            TouchSettings {
                enable: t.enable.unwrap_or(true),
                // `"none"` means auto-detect the touchscreen's output, same as unset.
                map_to_output: t.map_to_output.clone().filter(|o| o.as_str() != "none"),
            }
        };

        let tablet = {
            let t = &raw.input.tablet;
            TabletSettings {
                map_to_output: t.map_to_output.clone().filter(|o| o.as_str() != "none"),
            }
        };

        let gesture_thresholds = GestureThresholds {
            swipe_distance: non_negative(
                raw.gestures.swipe_threshold.unwrap_or(12.0),
                "gestures.swipe_threshold",
                &mut errors,
            ),
            pinch_in_scale: non_negative(
                raw.gestures.pinch_in_threshold.unwrap_or(0.85),
                "gestures.pinch_in_threshold",
                &mut errors,
            ),
            pinch_out_scale: non_negative(
                raw.gestures.pinch_out_threshold.unwrap_or(1.15),
                "gestures.pinch_out_threshold",
                &mut errors,
            ),
        };

        // Read the defaults back off the `Default` impl so the seven literals live
        // in exactly one place; two copies would drift with nothing guarding them.
        let fallback = TouchThresholds::default();
        let touch_thresholds = TouchThresholds {
            // The 4+ finger tier rates swipe travel as a fraction of this and
            // compares it against the pinch scales, so a zero budget isn't a hair
            // trigger — it makes swipe progress infinite and the pinch unreachable.
            swipe_distance_mm: positive_or_default(
                raw.touch.swipe_threshold,
                "touch.swipe_threshold",
                fallback.swipe_distance_mm,
                &mut errors,
            ),
            pinch_in_scale: non_negative(
                raw.touch
                    .pinch_in_threshold
                    .unwrap_or(fallback.pinch_in_scale),
                "touch.pinch_in_threshold",
                &mut errors,
            ),
            pinch_out_scale: non_negative(
                raw.touch
                    .pinch_out_threshold
                    .unwrap_or(fallback.pinch_out_scale),
                "touch.pinch_out_threshold",
                &mut errors,
            ),
            tap_max_ms: non_negative(
                raw.touch.tap_time.unwrap_or(fallback.tap_max_ms as i32),
                "touch.tap_time",
                &mut errors,
            ) as u32,
            double_tap_ms: non_negative(
                raw.touch
                    .double_tap_time
                    .unwrap_or(fallback.double_tap_ms as i32),
                "touch.double_tap_time",
                &mut errors,
            ) as u32,
            hold_ms: non_negative(
                raw.touch.hold_time.unwrap_or(fallback.hold_ms as i32),
                "touch.hold_time",
                &mut errors,
            ) as u32,
            dead_zone_mm: non_negative(
                raw.touch.tap_travel.unwrap_or(fallback.dead_zone_mm),
                "touch.tap_travel",
                &mut errors,
            ),
        };

        let keyboard_layout = {
            let k = &raw.input.keyboard;
            KeyboardLayout {
                layout: k.layout.clone().unwrap_or_else(|| "us".into()),
                variant: k.variant.clone().unwrap_or_default(),
                options: k.options.clone().unwrap_or_default(),
                model: k.model.clone().unwrap_or_default(),
            }
        };

        // A group-switch xkb option bound to a modifier pair (alt+shift,
        // ctrl+shift) rewrites the second key into a layout switch, so that
        // exact chord never registers — a tap binding on it would silently
        // never fire. Flag it instead of letting the user debug the silence.
        for mods in tap_bindings.keys() {
            if let Some(opt) = tap_option_conflict(mods, &keyboard_layout.options) {
                warn_and_collect!(
                    "config: tap binding '{}' will never fire while [input.keyboard] options has \
                     {} (it consumes those modifiers for layout switching) — remove the option \
                     and use this tap binding for layout switching instead",
                    tap_combo_label(mods),
                    opt,
                );
            }
        }

        let decorations = parse_decoration_config(raw.decorations, &mut errors);

        let window_rules: Vec<WindowRule> = raw
            .window_rules
            .unwrap_or_default()
            .into_iter()
            .filter_map(|r| parse_window_rule(r, mod_key, &mut errors))
            .collect();

        let output_configs = {
            let mut configs: Vec<OutputConfig> = Vec::new();
            for rule in raw.outputs.unwrap_or_default() {
                match parse_output_rule(rule, &mut errors) {
                    Ok(config) => {
                        if configs.iter().any(|c| c.name == config.name) {
                            warn_and_collect!(
                                "config: duplicate [[outputs]] name '{}', keeping first",
                                config.name
                            );
                        } else {
                            configs.push(config);
                        }
                    }
                    Err(e) => warn_and_collect!("config: bad [[outputs]] entry: {e}"),
                }
            }
            configs
        };

        let effects = parse_effects_config(raw.effects, &mut errors);
        let backend = parse_backend_config(raw.backend);

        let trackpad_speed = non_negative(
            raw.navigation.trackpad_speed.unwrap_or(1.5),
            "navigation.trackpad_speed",
            &mut errors,
        );
        let mouse_speed = non_negative(
            raw.navigation.mouse_speed.unwrap_or(1.0),
            "navigation.mouse_speed",
            &mut errors,
        );
        let touch_speed = non_negative(
            raw.navigation.touch_speed.unwrap_or(1.0),
            "navigation.touch_speed",
            &mut errors,
        );
        let drift = clamp_warn(
            raw.navigation.drift.unwrap_or(0.5),
            0.0,
            1.0,
            "navigation.drift",
            &mut errors,
        );
        // Valid range is (0, 1]: at 0 the lerp factor stays 0 and the camera
        // never reaches its target, so reject it (and negatives/NaN) back to the
        // default rather than freezing. Above 1 just clamps to instant.
        let camera_speed = match raw.navigation.camera_speed {
            Some(v) if v <= 0.0 || v.is_nan() => {
                warn_and_collect!(
                    "config: navigation.camera_speed {v} must be in (0, 1] (0 freezes the camera), using 0.3"
                );
                0.3
            }
            other => clamp_warn(
                other.unwrap_or(0.3),
                0.0,
                1.0,
                "navigation.camera_speed",
                &mut errors,
            ),
        };
        if raw.navigation.animation_speed.is_some() {
            warn_and_collect!(
                "config: [navigation] animation_speed was renamed to camera_speed — window effects are tuned separately via [effects] animation_speed"
            );
        }
        if raw.navigation.friction.is_some() {
            warn_and_collect!(
                "config: [navigation] friction was renamed to drift — use 0 (off) to 1 (floatiest), default 0.5"
            );
        }
        if raw.snap.same_edge.is_some() {
            warn_and_collect!("config: [snap] same_edge was renamed to corners");
        }
        if raw.snap.edge_center.is_some() {
            warn_and_collect!("config: [snap] edge_center was renamed to centers");
        }

        // `"none"` (theme) and `0` (size) are explicit "inherit from the
        // environment" sentinels — normalize them to unset so a config that
        // spells out the default still round-trips to omitting the field.
        let cursor_theme = raw.cursor.theme.filter(|t| t.as_str() != "none");
        let cursor_size = raw.cursor.size.filter(|s| *s != 0);

        let mut child_env: HashMap<String, String> = TOOLKIT_DEFAULTS
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        if let Some(theme) = &cursor_theme {
            child_env.insert("XCURSOR_THEME".into(), theme.clone());
        }
        if let Some(size) = cursor_size {
            child_env.insert("XCURSOR_SIZE".into(), size.to_string());
        }
        for (k, v) in &raw.env {
            child_env.insert(k.clone(), v.clone());
        }

        // Y-up values kept as-is (unlike anchors); conversion happens at use
        // sites. Absent section → corner defaults; explicit-empty → no seeds. A
        // non-finite coordinate (TOML accepts nan/inf) would serialize to JSON
        // null and quarantine the whole session file, so drop it here.
        let navigation_bookmarks: BTreeMap<String, [f64; 2]> = match raw.navigation.bookmarks {
            Some(map) => map
                .into_iter()
                .filter(|(name, [x, y])| {
                    let ok = x.is_finite() && y.is_finite();
                    if !ok {
                        warn_and_collect!(
                            "config: [navigation.bookmarks] \"{name}\" has a non-finite \
                             coordinate, ignoring"
                        );
                    }
                    ok
                })
                .collect(),
            None => DEFAULT_BOOKMARKS
                .iter()
                .map(|(k, v)| (k.to_string(), *v))
                .collect(),
        };

        let config = Self {
            mod_key,
            focus_follows_mouse: raw.focus_follows_mouse.unwrap_or(false),
            session: SessionConfig {
                suspend_on_close: raw.session.suspend_on_close.unwrap_or(false),
                restore_windows: raw.session.restore_windows.unwrap_or(true),
                restore_camera: raw.session.restore_camera.unwrap_or(true),
                restore_bookmarks: raw.session.restore_bookmarks.unwrap_or(true),
            },
            trackpad_speed,
            mouse_speed,
            touch_speed,
            drift,
            nudge_step: non_negative(
                raw.navigation.nudge_step.unwrap_or(20),
                "navigation.nudge_step",
                &mut errors,
            ),
            resize_step: non_negative(
                raw.navigation.resize_step.unwrap_or(20),
                "navigation.resize_step",
                &mut errors,
            ),
            pan_step: non_negative(
                raw.navigation.pan_step.unwrap_or(100.0),
                "navigation.pan_step",
                &mut errors,
            ),
            repeat_delay: non_negative(
                raw.input.keyboard.repeat_delay.unwrap_or(200),
                "input.keyboard.repeat_delay",
                &mut errors,
            ),
            repeat_rate: non_negative(
                raw.input.keyboard.repeat_rate.unwrap_or(25),
                "input.keyboard.repeat_rate",
                &mut errors,
            ),
            edge_zone: non_negative(
                raw.navigation.edge_pan.zone.unwrap_or(100.0),
                "navigation.edge_pan.zone",
                &mut errors,
            ),
            edge_pan_min: non_negative(
                raw.navigation.edge_pan.speed_min.unwrap_or(4.0),
                "navigation.edge_pan.speed_min",
                &mut errors,
            ),
            edge_pan_max: non_negative(
                raw.navigation.edge_pan.speed_max.unwrap_or(10.0),
                "navigation.edge_pan.speed_max",
                &mut errors,
            ),
            edge_pan_cursor: raw.navigation.edge_pan.cursor_pan.unwrap_or(false),
            edge_pan_cursor_zone: non_negative(
                raw.navigation.edge_pan.cursor_zone.unwrap_or(20.0),
                "navigation.edge_pan.cursor_zone",
                &mut errors,
            ),
            edge_pan_latency_ms: raw.navigation.edge_pan.latency_ms.unwrap_or(120),
            camera_speed,
            auto_navigate_on_close: raw.navigation.auto_navigate_on_close.unwrap_or(true),
            auto_navigate_on_click: raw.navigation.auto_navigate_on_click.unwrap_or(false),
            cycle_hold,
            zoom_step: non_negative(raw.zoom.step.unwrap_or(1.1), "zoom.step", &mut errors),
            zoom_touch_speed: non_negative(
                raw.zoom.touch_speed.unwrap_or(1.0),
                "zoom.touch_speed",
                &mut errors,
            ),
            zoom_trackpad_speed: non_negative(
                raw.zoom.trackpad_speed.unwrap_or(1.0),
                "zoom.trackpad_speed",
                &mut errors,
            ),
            zoom_mouse_speed: non_negative(
                raw.zoom.mouse_speed.unwrap_or(1.0),
                "zoom.mouse_speed",
                &mut errors,
            ),
            zoom_fit_padding: non_negative(
                raw.zoom.fit_padding.unwrap_or(80.0),
                "zoom.fit_padding",
                &mut errors,
            ),
            zoom_reset_on_new_window: raw.zoom.reset_on_new_window.unwrap_or(false),
            zoom_reset_on_activation: raw.zoom.reset_on_activation.unwrap_or(true),
            // clamp_warn (not non_negative): folds NaN into the below-min branch
            // → 0.0 → off, and rejects values above MAX_ZOOM rather than
            // silently accepting a threshold no zoom can ever fall below.
            zoom_interact_min: clamp_warn(
                raw.zoom.interact_min.unwrap_or(0.5),
                0.0,
                crate::canvas::MAX_ZOOM,
                "zoom.interact_min",
                &mut errors,
            ),
            snap_enabled: raw.snap.enabled.unwrap_or(true),
            snap_gap: non_negative(raw.snap.gap.unwrap_or(12.0), "snap.gap", &mut errors),
            snap_outer_gap: non_negative(
                raw.snap.outer_gap.unwrap_or(12.0),
                "snap.outer_gap",
                &mut errors,
            ),
            snap_distance: non_negative(
                raw.snap.distance.unwrap_or(24.0),
                "snap.distance",
                &mut errors,
            ),
            snap_break_force: non_negative(
                raw.snap.break_force.unwrap_or(32.0),
                "snap.break_force",
                &mut errors,
            ),
            snap_corners: raw.snap.corners.unwrap_or(true),
            snap_centers: raw.snap.centers.unwrap_or(false),
            background,
            decorations,
            effects,
            backend,
            trackpad,
            mouse_device,
            touch,
            tablet,
            gesture_thresholds,
            touch_thresholds,
            layout_independent: raw.input.keyboard.layout_independent.unwrap_or(true),
            keyboard_layout,
            remember_layout_per_window: raw
                .input
                .keyboard
                .remember_layout_per_window
                .unwrap_or(false),
            cursor_theme,
            cursor_size,
            inactive_cursor_opacity: clamp_warn(
                raw.cursor.inactive_opacity.unwrap_or(0.5),
                0.0,
                1.0,
                "cursor.inactive_opacity",
                &mut errors,
            ),
            output_outline: parse_output_outline(
                raw.output.outline.unwrap_or_default(),
                &mut errors,
            ),
            nav_anchors: raw
                .navigation
                .anchors
                .unwrap_or_default()
                .into_iter()
                .map(|[x, y]| Point::from((x, -y)))
                .collect(),
            navigation_bookmarks,
            autostart: raw.autostart.unwrap_or_default(),
            env: raw.env,
            child_env,
            window_rules,
            xwayland_enabled: raw.xwayland.enabled,
            xwayland_path: expand_tilde(&raw.xwayland.path),
            window_placement,
            focus_placement,
            output_configs,
            bindings,
            tap_bindings,
            mouse: mouse_bindings,
            resize_on_border,
            decoration_resize_snapped,
            decoration_fit_snapped,
            gestures: gesture_bindings,
            touch_gestures: touch_bindings,
            num_lock: raw.input.keyboard.num_lock.unwrap_or(true),
            caps_lock: raw.input.keyboard.caps_lock.unwrap_or(false),
        };
        // Stable sort by severity so the error bar's single slot shows the most
        // actionable warning first (rejected values before auto-clamped ones),
        // preserving parse order within each severity.
        errors.sort_by_key(|(severity, _)| *severity);
        let errors = errors.into_iter().map(|(_, msg)| msg).collect();
        (config, errors)
    }

    /// Find the first matching window rule for `app_id` and `title`.
    /// Kept for backward-compat callers that need a `&WindowRule` reference
    /// (layer shell position, render blur check).
    /// For building `AppliedWindowRule` use `resolve_window_rules` instead.
    pub fn match_window_rule(&self, app_id: &str, title: &str) -> Option<&WindowRule> {
        self.window_rules
            .iter()
            .find(|rule| rule.matches(app_id, title))
    }

    /// Find the Nth matching window rule (with position) for the given `app_id` and `title`.
    /// Used by layer shell to assign different rules to successive surfaces with
    /// the same namespace (e.g. two waybar instances at different positions).
    pub fn match_window_rule_nth(
        &self,
        app_id: &str,
        title: &str,
        n: usize,
    ) -> Option<&WindowRule> {
        self.window_rules
            .iter()
            .filter(|rule| rule.position.is_some() && rule.matches(app_id, title))
            .nth(n)
    }

    /// Merge ALL matching window rules and return the combined `AppliedWindowRule`.
    ///
    /// Rules are applied in config order; later rules override earlier ones for
    /// scalar fields (decoration, opacity, position, size). Boolean flags
    /// (widget, blur, pass_keys, pass_mouse) are sticky-on.
    pub fn resolve_window_rules(&self, app_id: &str, title: &str) -> Option<AppliedWindowRule> {
        let mut result: Option<AppliedWindowRule> = None;
        for rule in &self.window_rules {
            if rule.matches(app_id, title) {
                match &mut result {
                    None => result = Some(AppliedWindowRule::from(rule)),
                    Some(r) => r.merge_from(rule),
                }
            }
        }
        result
    }

    /// Variant of `resolve_window_rules` for canvas-layer instances. Pairs with
    /// `match_window_rule_nth`: the Nth positioned rule (matching `app_id`/`title`)
    /// is treated as *this* instance's positioned rule; other positioned rules
    /// matching the same app are ignored, so multi-instance layer-shells like
    /// `waybar` get per-instance chrome. Non-positioned matching rules (e.g. an
    /// `app_id = "*"` wildcard) are still merged in, so shared chrome still
    /// applies across instances.
    pub fn resolve_window_rules_for_layer_instance(
        &self,
        app_id: &str,
        title: &str,
        instance_idx: usize,
    ) -> Option<AppliedWindowRule> {
        let nth_positioned_index: Option<usize> = self
            .window_rules
            .iter()
            .enumerate()
            .filter(|(_, r)| r.position.is_some() && r.matches(app_id, title))
            .map(|(i, _)| i)
            .nth(instance_idx);

        let mut result: Option<AppliedWindowRule> = None;
        for (i, rule) in self.window_rules.iter().enumerate() {
            if !rule.matches(app_id, title) {
                continue;
            }
            if rule.position.is_some() && Some(i) != nth_positioned_index {
                continue;
            }
            match &mut result {
                None => result = Some(AppliedWindowRule::from(rule)),
                Some(r) => r.merge_from(rule),
            }
        }
        result
    }
}

/// Render a modifier set as a binding string (e.g. `alt+shift`) for messages.
fn tap_combo_label(m: &Modifiers) -> String {
    let mut parts = Vec::new();
    if m.ctrl {
        parts.push("ctrl");
    }
    if m.alt {
        parts.push("alt");
    }
    if m.shift {
        parts.push("shift");
    }
    if m.logo {
        parts.push("super");
    }
    if m.mod3 {
        parts.push("mod3");
    }
    parts.join("+")
}

/// If a tap chord would be made unreachable by an xkb group-switch option in
/// `options` (comma-separated), return the offending option token. Only
/// modifier-*pair* toggles conflict: they turn the second modifier into a group
/// switch, so the pair never forms a held chord. Single-key toggles
/// (`grp:caps_toggle`, etc.) consume no modifier and so never conflict.
fn tap_option_conflict<'a>(mods: &Modifiers, options: &'a str) -> Option<&'a str> {
    options.split(',').map(str::trim).find(|opt| {
        (mods.alt && mods.shift && opt.contains("alt") && opt.contains("shift"))
            || (mods.ctrl
                && mods.shift
                && (opt.contains("ctrl") || opt.contains("control"))
                && opt.contains("shift"))
    })
}

fn resolve_background_kind(
    raw: toml::BackgroundFileConfig,
    errors: &mut Warnings,
) -> BackgroundKind {
    let toml::BackgroundFileConfig {
        kind,
        path,
        texture,
        mirror_tile: _,
        cache_shader: _,
        transparent_shader: _,
        cache_budget_mb: _,
        animate_fps: _,
    } = raw;
    let texture = texture.as_deref().map(expand_tilde);
    if let Some(t) = kind.as_deref() {
        return match (t, path) {
            ("shader", Some(p)) => BackgroundKind::Shader {
                path: expand_tilde(&p),
                texture,
            },
            ("tile", Some(p)) => BackgroundKind::Tile(expand_tilde(&p)),
            ("wallpaper", Some(p)) => BackgroundKind::Wallpaper(expand_tilde(&p)),
            ("default", _) => BackgroundKind::Default,
            // `path` is inapplicable here and silently ignored — like `texture`
            // on the tile/wallpaper types. Not worth a persistent error-bar
            // warning, since the background renders exactly as asked (nothing).
            ("none", _) => BackgroundKind::None,
            (_, None) => {
                collect_warn(
                    errors,
                    format!("config: [background] type=\"{t}\" requires `path`, using default"),
                );
                BackgroundKind::Default
            }
            (other, _) => {
                collect_warn(
                    errors,
                    format!("config: [background] unknown type \"{other}\", using default"),
                );
                BackgroundKind::Default
            }
        };
    }
    BackgroundKind::Default
}

impl Default for Config {
    fn default() -> Self {
        Self::from_raw(ConfigFile::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1 of the reference-config contract (#2/#3 live in
    /// `tests/config_reference_test.rs`): every config field the code defines is
    /// documented in `config.reference.toml`. Serializing a defaulted
    /// `ConfigFile` to JSON honors serde renames (`type`, `on-window`), and each
    /// leaf's full dotted path (`cursor.theme`, `input.keyboard.repeat_rate`) is
    /// matched under its section, so a field documented under the wrong section
    /// is still caught.
    ///
    /// Not covered: the inner fields of `[[window_rules]]` / `[[outputs]]` —
    /// those are documented in prose (`field — description`), not `key =` lines,
    /// so there is nothing to match a dotted path against.
    #[test]
    fn every_config_field_is_documented() {
        use std::collections::BTreeSet;

        const REFERENCE: &str = include_str!("../../config.reference.toml");
        // Deprecated, migration-only — intentionally undocumented.
        const ALLOWLIST: &[&str] = &[
            "navigation.animation_speed",
            "navigation.friction",
            "snap.same_edge",
            "snap.edge_center",
            "effects.animate_blur",
        ];

        // Each `[a.b]` header is itself a documented path and sets the section
        // for the `key = …` lines under it (→ `a.b.key`).
        fn documented_paths(reference: &str) -> BTreeSet<String> {
            let mut paths = BTreeSet::new();
            let mut section = String::new();
            for raw in reference.lines() {
                let line = raw.trim_start();
                let line = line.strip_prefix("# ").unwrap_or(line);
                let line = line.strip_prefix("# ").unwrap_or(line).trim();
                // A real header is a bracketed token with nothing trailing, so
                // prose that merely opens with `[` isn't mistaken for a section
                // (mirrors the single-token key guard below).
                if line.starts_with('[') && line.ends_with(']') {
                    section = line
                        .trim_matches(|c: char| c == '[' || c == ']')
                        .trim()
                        .to_string();
                    paths.insert(section.clone());
                } else if let Some((key, _)) = line.split_once('=') {
                    // A real config key is a single token; skip illustrative prose
                    // with `=` (shell `export FOO=1`, GLSL `vec2 c = ...`).
                    let key = key.trim().trim_matches('"');
                    if !key.is_empty() && !key.contains(char::is_whitespace) {
                        paths.insert(if section.is_empty() {
                            key.to_string()
                        } else {
                            format!("{section}.{key}")
                        });
                    }
                }
            }
            paths
        }

        // Dotted path of every leaf; an empty object counts as a leaf, not a
        // section to recurse into.
        fn collect_paths(value: &serde_json::Value, prefix: &str, out: &mut BTreeSet<String>) {
            if let serde_json::Value::Object(map) = value {
                for (key, child) in map {
                    let path = if prefix.is_empty() {
                        key.clone()
                    } else {
                        format!("{prefix}.{key}")
                    };
                    match child {
                        serde_json::Value::Object(inner) if !inner.is_empty() => {
                            collect_paths(child, &path, out)
                        }
                        _ => {
                            out.insert(path);
                        }
                    }
                }
            }
        }

        // The one Option<table> that defaults to None — populate it so its
        // fields are walked individually, not hidden behind a null.
        let mut raw = ConfigFile::default();
        raw.output.outline = Some(Default::default());
        let default_json = serde_json::to_value(&raw).expect("ConfigFile should serialize");
        let mut code_paths = BTreeSet::new();
        collect_paths(&default_json, "", &mut code_paths);

        let documented = documented_paths(REFERENCE);
        let undocumented: Vec<&str> = code_paths
            .iter()
            .map(String::as_str)
            .filter(|p| !documented.contains(*p) && !ALLOWLIST.contains(p))
            .collect();

        assert!(
            undocumented.is_empty(),
            "config fields defined in code but undocumented in config.reference.toml: {undocumented:?}"
        );
    }

    #[test]
    fn rejections_sort_before_clamps_for_error_bar() {
        // accel_speed is parsed before [decorations], so without severity
        // ordering the auto-clamped value would occupy the bar's first slot.
        let toml_str = r#"
            [input.trackpad]
            accel_speed = 5.0

            [decorations]
            font_weight = "bogus"
        "#;
        let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert!(warnings[0].contains("font_weight"), "got: {warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("accel_speed")));
    }

    #[test]
    fn out_of_range_navigation_values_warn_and_clamp() {
        let toml_str = r#"
            [navigation]
            drift = 5.0
            trackpad_speed = -2.0
        "#;
        let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert_eq!(config.drift, 1.0);
        assert_eq!(config.trackpad_speed, 0.0);
        assert!(warnings.iter().any(|w| w.contains("navigation.drift")));
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("navigation.trackpad_speed"))
        );
    }

    #[test]
    fn camera_speed_zero_falls_back_to_default() {
        let toml_str = r#"
            [navigation]
            camera_speed = 0.0
        "#;
        let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert_eq!(config.camera_speed, 0.3);
        assert!(warnings.iter().any(|w| w.contains("camera_speed")));
    }

    #[test]
    fn outer_frame_inset_goes_negative_at_zero_outer_gap_with_a_border() {
        let (config, _) = Config::from_toml_collect("[snap]\nouter_gap = 0.0\n").unwrap();
        assert_eq!(config.outer_frame_inset(4), -4.0);
    }

    #[test]
    fn effects_animation_speed_out_of_range_rejects_and_clamps() {
        let (zero, warnings) = Config::from_toml_collect(
            r#"
            [effects]
            animation_speed = 0.0
        "#,
        )
        .unwrap();
        assert_eq!(zero.effects.animation_speed, 0.5);
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("effects.animation_speed"))
        );

        let (high, warnings) = Config::from_toml_collect(
            r#"
            [effects]
            animation_speed = 5.0
        "#,
        )
        .unwrap();
        assert_eq!(high.effects.animation_speed, 1.0);
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("effects.animation_speed"))
        );
    }

    #[test]
    fn effects_animation_scale_out_of_range_rejects_and_clamps() {
        let (zero, warnings) = Config::from_toml_collect(
            r#"
            [effects]
            animation_scale = 0.0
        "#,
        )
        .unwrap();
        assert_eq!(zero.effects.animation_scale, 0.95);
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("effects.animation_scale"))
        );

        let (high, warnings) = Config::from_toml_collect(
            r#"
            [effects]
            animation_scale = 2.0
        "#,
        )
        .unwrap();
        assert_eq!(high.effects.animation_scale, 1.0);
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("effects.animation_scale"))
        );
    }

    #[test]
    fn bookmarks_table_parses_y_up_and_spaces_in_names() {
        let toml_str = r#"
            [navigation.bookmarks]
            "home" = [0, 0]
            "my desk" = [100, -200]
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        // Y-up values are kept verbatim (not negated like anchors).
        assert_eq!(config.navigation_bookmarks["home"], [0.0, 0.0]);
        assert_eq!(config.navigation_bookmarks["my desk"], [100.0, -200.0]);
    }

    #[test]
    fn bookmarks_absent_section_seeds_four_corners() {
        let config = Config::from_toml("").unwrap();
        assert_eq!(config.navigation_bookmarks.len(), 4);
        assert_eq!(config.navigation_bookmarks["1"], [-1750.0, 1750.0]);
        assert_eq!(config.navigation_bookmarks["2"], [1750.0, 1750.0]);
        assert_eq!(config.navigation_bookmarks["3"], [1750.0, -1750.0]);
        assert_eq!(config.navigation_bookmarks["4"], [-1750.0, -1750.0]);
    }

    #[test]
    fn bookmarks_empty_section_disables_seeds() {
        // A present-but-empty table is the explicit-empty escape hatch.
        let config = Config::from_toml("[navigation.bookmarks]\n").unwrap();
        assert!(config.navigation_bookmarks.is_empty());
    }

    #[test]
    fn anchors_default_is_empty() {
        let config = Config::from_toml("").unwrap();
        assert!(config.nav_anchors.is_empty());
    }

    /// Each binding table wraps errors differently, so check the migration
    /// message survives all of them, not just one.
    #[test]
    fn removed_go_to_errors_in_every_binding_table() {
        let removal = parse_action("go-to 100 200").unwrap_err();
        for toml_str in [
            "[keybindings]\n\"mod+5\" = \"go-to 100 200\"\n",
            "[gestures.anywhere]\n\"4-finger-swipe-up\" = \"go-to 0 0\"\n",
            "[mouse.on-canvas]\n\"middle\" = \"go-to 50 50\"\n",
            "[[outputs]]\nname = \"eDP-1\"\n[outputs.hot_corners]\ntop_left = \"go-to 0 0\"\n",
        ] {
            let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
            assert!(
                warnings.iter().any(|w| w.contains(&removal)),
                "got: {warnings:?} for {toml_str}"
            );
        }
    }

    #[test]
    fn removed_go_to_binding_is_dropped_and_bookmarks_still_bind() {
        let (config, _) = Config::from_toml_collect(
            "[keybindings]\n\"mod+5\" = \"go-to 100 200\"\n\"mod+9\" = \"go-to-bookmark home\"\n",
        )
        .unwrap();
        let combo = |s| {
            let mut c = parse::parse_key_combo(s, ModKey::Super).unwrap();
            c.normalize();
            c
        };
        assert!(!config.bindings.contains_key(&combo("mod+5")));
        assert_eq!(
            config.bindings.get(&combo("mod+9")),
            Some(&Action::GoToBookmark("home".into()))
        );
    }

    #[test]
    fn a_bad_hot_corner_action_drops_only_that_corner() {
        let toml_str = r#"
            [[outputs]]
            name = "eDP-1"
            scale = 2.0
            [outputs.hot_corners]
            top_left = "go-to 0 0"
            top_right = "center-window"
        "#;
        let (config, _) = Config::from_toml_collect(toml_str).unwrap();
        let output = &config.output_configs[0];
        // The monitor keeps its scale/mode/position and its working corners.
        assert_eq!(output.scale, Some(2.0));
        assert_eq!(
            output.hot_corners.bindings.get(&HotCorner::TopRight),
            Some(&Action::CenterWindow)
        );
        assert!(
            !output
                .hot_corners
                .bindings
                .contains_key(&HotCorner::TopLeft)
        );
    }

    #[test]
    fn non_finite_bookmark_seed_is_dropped_with_warning() {
        let toml_str = r#"
            [navigation.bookmarks]
            "good" = [1.0, 2.0]
            "bad" = [nan, 0.0]
        "#;
        let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert!(config.navigation_bookmarks.contains_key("good"));
        assert!(
            !config.navigation_bookmarks.contains_key("bad"),
            "a non-finite seed must be dropped, not stored"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("non-finite") && w.contains("bad")),
            "got: {warnings:?}"
        );
    }

    #[test]
    fn deprecated_animate_blur_warns() {
        let toml_str = r#"
            [effects]
            animate_blur = true
        "#;
        let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("animate_blur is deprecated")),
            "got: {warnings:?}"
        );
    }

    #[test]
    fn animate_blur_fps_zero_is_preserved() {
        let toml_str = r#"
            [effects]
            animate_blur_fps = 0
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert_eq!(config.effects.animate_blur_fps, 0);
    }

    #[test]
    fn parse_output_rule_negative_scale() {
        let toml_str = r#"
            [[outputs]]
            name = "eDP-1"
            scale = -1.0
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert!(config.output_configs.is_empty());
    }

    #[test]
    fn parse_output_rule_zero_scale() {
        let toml_str = r#"
            [[outputs]]
            name = "eDP-1"
            scale = 0.0
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert!(config.output_configs.is_empty());
    }

    #[test]
    fn parse_output_rule_valid() {
        let toml_str = r#"
            [[outputs]]
            name = "eDP-1"
            scale = 1.5
            transform = "90"
            mode = "2560x1440@144"
            position = [1920, 0]
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert_eq!(config.output_configs.len(), 1);
        let oc = &config.output_configs[0];
        assert_eq!(oc.name, "eDP-1");
        assert_eq!(oc.scale, Some(1.5));
        assert_eq!(oc.transform, Some(Transform::_90));
        assert_eq!(oc.mode, OutputMode::SizeRefresh(2560, 1440, 144));
        assert_eq!(oc.position, OutputPosition::Fixed(1920, 0));
    }

    #[test]
    fn parse_output_rule_defaults() {
        let toml_str = r#"
            [[outputs]]
            name = "HDMI-A-1"
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert_eq!(config.output_configs.len(), 1);
        let oc = &config.output_configs[0];
        assert_eq!(oc.scale, None);
        assert_eq!(oc.transform, None);
        assert_eq!(oc.mode, OutputMode::Preferred);
        assert_eq!(oc.position, OutputPosition::Auto);
    }

    #[test]
    fn duplicate_output_names_keeps_first() {
        let toml_str = r#"
            [[outputs]]
            name = "eDP-1"
            scale = 1.5

            [[outputs]]
            name = "eDP-1"
            scale = 2.0
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert_eq!(config.output_configs.len(), 1);
        assert_eq!(config.output_configs[0].scale, Some(1.5));
    }

    #[test]
    fn output_config_lookup() {
        let toml_str = r#"
            [[outputs]]
            name = "eDP-1"
            scale = 1.5

            [[outputs]]
            name = "HDMI-A-1"
            scale = 1.0
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert!(config.output_config("eDP-1").is_some());
        assert!(config.output_config("HDMI-A-1").is_some());
        assert!(config.output_config("DP-2").is_none());
    }

    #[test]
    fn output_config_wildcard_is_fallback_exact_wins() {
        let toml_str = r#"
            [[outputs]]
            name = "eDP-1"
            scale = 1.5

            [[outputs]]
            name = "*"
            scale = 2.0
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert_eq!(config.output_config("eDP-1").unwrap().scale, Some(1.5));
        assert_eq!(config.output_config("HDMI-A-1").unwrap().scale, Some(2.0));
        assert_eq!(config.output_config("DP-3").unwrap().scale, Some(2.0));
    }

    #[test]
    fn wildcard_fixed_position_warns_and_falls_back_to_auto() {
        let toml_str = r#"
            [[outputs]]
            name = "*"
            position = [100, 200]
        "#;
        let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert_eq!(config.output_configs[0].position, OutputPosition::Auto);
        assert!(warnings.iter().any(|w| w.contains("wildcard")));
    }

    #[test]
    fn no_outputs_section_produces_empty_vec() {
        let config = Config::from_toml("").unwrap();
        assert!(config.output_configs.is_empty());
    }

    #[test]
    fn focus_placement_absent_defaults_to_center() {
        let config = Config::from_toml("").unwrap();
        assert_eq!(config.focus_placement, FocusPlacement::Center);
    }

    #[test]
    fn focus_placement_top_level_all_variants_parse() {
        let cases = [
            ("center", FocusPlacement::Center),
            ("top", FocusPlacement::Top),
            ("bottom", FocusPlacement::Bottom),
            ("left", FocusPlacement::Left),
            ("right", FocusPlacement::Right),
            ("top-left", FocusPlacement::TopLeft),
            ("top-right", FocusPlacement::TopRight),
            ("bottom-left", FocusPlacement::BottomLeft),
            ("bottom-right", FocusPlacement::BottomRight),
        ];
        for (input, expected) in cases {
            let toml_str = format!(r#"focus_placement = "{input}""#);
            let config = Config::from_toml(&toml_str).unwrap();
            assert_eq!(config.focus_placement, expected, "input: {input}");
        }
    }

    #[test]
    fn unknown_top_level_focus_placement_warns_and_falls_back_to_center() {
        let toml_str = r#"focus_placement = "diagonal""#;
        let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert_eq!(config.focus_placement, FocusPlacement::Center);
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("focus_placement") && w.contains("diagonal")),
            "got: {warnings:?}"
        );
    }

    #[test]
    fn output_focus_placement_center_overrides_non_center_top_level() {
        let toml_str = r#"
            focus_placement = "top"

            [[outputs]]
            name = "eDP-1"
            focus_placement = "center"
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert_eq!(config.focus_placement, FocusPlacement::Top);
        assert_eq!(
            config.output_configs[0].focus_placement,
            Some(FocusPlacement::Center)
        );
    }

    #[test]
    fn output_focus_placement_absent_inherits_top_level() {
        let toml_str = r#"
            [[outputs]]
            name = "eDP-1"
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert_eq!(config.output_configs[0].focus_placement, None);
    }

    #[test]
    fn invalid_output_focus_placement_keeps_other_fields_and_warns() {
        let toml_str = r#"
            [[outputs]]
            name = "eDP-1"
            scale = 2.0
            mode = "1920x1080"
            focus_placement = "diagonal"
        "#;
        let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert_eq!(config.output_configs.len(), 1);
        let oc = &config.output_configs[0];
        assert_eq!(oc.scale, Some(2.0));
        assert_eq!(oc.mode, OutputMode::Size(1920, 1080));
        assert_eq!(oc.focus_placement, None);
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("focus_placement") && w.contains("diagonal")),
            "got: {warnings:?}"
        );
    }

    #[test]
    fn remember_layout_per_window_parses_from_toml() {
        let toml_str = r#"
            [input.keyboard]
            remember_layout_per_window = true
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert!(config.remember_layout_per_window);
    }

    #[test]
    fn remember_layout_per_window_omitted_in_toml_defaults_false() {
        let config = Config::from_toml("").unwrap();
        assert!(!config.remember_layout_per_window);
    }

    #[test]
    fn modifier_only_keybinding_parses_as_tap() {
        let toml_str = r#"
            [keybindings]
            "alt+shift" = "switch-layout next"
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        let mods = Modifiers {
            alt: true,
            shift: true,
            ..Modifiers::EMPTY
        };
        assert!(matches!(
            config.tap_lookup(&mods),
            Some(Action::SwitchLayout(LayoutSwitch::Next))
        ));
    }

    #[test]
    fn normal_keybinding_is_not_a_tap() {
        let toml_str = r#"
            [keybindings]
            "mod+q" = "close-window"
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert!(config.tap_bindings.is_empty());
    }

    #[test]
    fn bare_mod3_shift_keybinding_parses_as_tap() {
        let toml_str = r#"
            [keybindings]
            "mod3+shift" = "switch-layout next"
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        let mods = Modifiers {
            mod3: true,
            shift: true,
            ..Modifiers::EMPTY
        };
        assert!(matches!(
            config.tap_lookup(&mods),
            Some(Action::SwitchLayout(LayoutSwitch::Next))
        ));
    }

    #[test]
    fn mod_key_mod3_resolves_mod_bindings_without_setting_logo_or_alt() {
        let toml_str = r#"
            mod_key = "mod3"
            [keybindings]
            "mod+q" = "close-window"
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        let sym = parse::parse_key_combo("q", ModKey::Super).unwrap().sym;

        assert_eq!(
            config.lookup(
                &ModifiersState {
                    iso_level5_shift: true,
                    ..Default::default()
                },
                sym
            ),
            Some(&Action::CloseWindow)
        );
        assert_eq!(
            config.lookup(
                &ModifiersState {
                    logo: true,
                    ..Default::default()
                },
                sym
            ),
            None,
            "mod_key = mod3 must not also satisfy super/logo bindings"
        );
        assert_eq!(
            config.lookup(
                &ModifiersState {
                    alt: true,
                    ..Default::default()
                },
                sym
            ),
            None,
            "mod_key = mod3 must not also satisfy alt bindings"
        );
    }

    #[test]
    fn send_to_output_defaults_present_for_mod3_and_super_but_not_alt() {
        for (mod_key_str, mod_key) in [("mod3", ModKey::Mod3), ("super", ModKey::Super)] {
            let toml_str = format!("mod_key = \"{mod_key_str}\"");
            let config = Config::from_toml(&toml_str).unwrap();
            let mut combo = parse::parse_key_combo("mod+alt+up", mod_key).unwrap();
            combo.normalize();
            assert!(
                config.bindings.contains_key(&combo),
                "mod_key = {mod_key_str} should keep the send-to-output defaults"
            );
        }

        let config = Config::from_toml("mod_key = \"alt\"").unwrap();
        assert!(
            !config
                .bindings
                .values()
                .any(|a| matches!(a, Action::SendToOutput(_))),
            "mod_key = alt should drop the send-to-output defaults, \
             which would collapse into the plain alt bindings"
        );
    }

    #[test]
    fn mod3_keybinding_does_not_fire_when_mod3_is_not_held() {
        let toml_str = r#"
            [keybindings]
            "mod3+q" = "close-window"
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        let sym = parse::parse_key_combo("q", ModKey::Super).unwrap().sym;

        assert_eq!(config.lookup(&ModifiersState::default(), sym), None);
        assert_eq!(
            config.lookup(
                &ModifiersState {
                    iso_level5_shift: true,
                    ..Default::default()
                },
                sym
            ),
            Some(&Action::CloseWindow)
        );
    }

    #[test]
    fn plain_keybinding_does_not_fire_when_mod3_is_also_held() {
        let toml_str = r#"
            [keybindings]
            "shift+q" = "close-window"
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        let sym = parse::parse_key_combo("q", ModKey::Super).unwrap().sym;

        assert_eq!(
            config.lookup(
                &ModifiersState {
                    shift: true,
                    ..Default::default()
                },
                sym
            ),
            Some(&Action::CloseWindow)
        );
        assert_eq!(
            config.lookup(
                &ModifiersState {
                    shift: true,
                    iso_level5_shift: true,
                    ..Default::default()
                },
                sym
            ),
            None,
            "an extra held modifier (mod3) must break the exact-match lookup"
        );
    }

    #[test]
    fn tap_binding_conflicting_with_xkb_option_warns() {
        let toml_str = r#"
            [keybindings]
            "alt+shift" = "switch-layout next"

            [input.keyboard]
            options = "grp:alt_shift_toggle"
        "#;
        let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("grp:alt_shift_toggle") && w.contains("tap binding")),
            "got: {warnings:?}"
        );
    }

    #[test]
    fn tap_binding_conflict_warns_for_side_specific_toggle() {
        // grp:lalt_lshift_toggle still consumes alt+shift — the warning names the
        // actual option token, not a hard-coded one.
        let toml_str = r#"
            [keybindings]
            "alt+shift" = "switch-layout next"

            [input.keyboard]
            options = "grp:lalt_lshift_toggle,compose:ralt"
        "#;
        let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("grp:lalt_lshift_toggle")),
            "got: {warnings:?}"
        );
    }

    #[test]
    fn tap_binding_with_nonconflicting_xkb_option_does_not_warn() {
        let toml_str = r#"
            [keybindings]
            "alt+shift" = "switch-layout next"

            [input.keyboard]
            options = "grp:caps_toggle"
        "#;
        let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert!(
            !warnings.iter().any(|w| w.contains("tap binding")),
            "got: {warnings:?}"
        );
    }

    #[test]
    fn touch_trigger_allows_one_finger() {
        assert_eq!(
            parse_touch_trigger("1-finger-swipe"),
            Ok(GestureTrigger::Swipe { fingers: 1 })
        );
    }

    #[test]
    fn touch_trigger_allows_five_fingers() {
        assert!(parse_touch_trigger("5-finger-swipe").is_ok());
    }

    #[test]
    fn touch_trigger_rejects_zero_fingers() {
        assert!(parse_touch_trigger("0-finger-swipe").is_err());
    }

    #[test]
    fn touch_trigger_rejects_six_fingers() {
        assert!(parse_touch_trigger("6-finger-swipe").is_err());
    }

    #[test]
    fn touch_trigger_parses_tap() {
        assert_eq!(
            parse_touch_trigger("3-finger-tap"),
            Ok(GestureTrigger::Tap { fingers: 3 })
        );
    }

    #[test]
    fn touch_trigger_parses_doubletap() {
        assert_eq!(
            parse_touch_trigger("3-finger-doubletap"),
            Ok(GestureTrigger::Doubletap { fingers: 3 })
        );
    }

    #[test]
    fn touch_trigger_parses_doubletap_swipe() {
        assert_eq!(
            parse_touch_trigger("3-finger-doubletap-swipe"),
            Ok(GestureTrigger::DoubletapSwipe { fingers: 3 })
        );
    }

    #[test]
    fn touch_trigger_parses_hold_swipe() {
        assert_eq!(
            parse_touch_trigger("3-finger-hold-swipe"),
            Ok(GestureTrigger::HoldSwipe { fingers: 3 })
        );
    }

    #[test]
    fn touch_trigger_rejects_plain_hold() {
        assert!(parse_touch_trigger("3-finger-hold").is_err());
    }

    #[test]
    fn touch_trigger_rejects_unknown_type() {
        assert!(parse_touch_trigger("3-finger-bogus").is_err());
    }

    #[test]
    fn touch_tap_accepts_center_window() {
        let trigger = GestureTrigger::Tap { fingers: 3 };
        assert_eq!(
            parse_touch_config_entry(&trigger, "center-window"),
            Ok(GestureConfigEntry::Threshold(ThresholdAction::Fixed(
                Action::CenterWindow
            )))
        );
    }

    #[test]
    fn touch_doubletap_accepts_fit_window() {
        let trigger = GestureTrigger::Doubletap { fingers: 3 };
        assert_eq!(
            parse_touch_config_entry(&trigger, "fit-window"),
            Ok(GestureConfigEntry::Threshold(ThresholdAction::Fixed(
                Action::FitWindow
            )))
        );
    }

    #[test]
    fn touch_tap_rejects_continuous_action() {
        let trigger = GestureTrigger::Tap { fingers: 3 };
        assert!(parse_touch_config_entry(&trigger, "pan-viewport").is_err());
    }

    #[test]
    fn touch_tap_rejects_center_nearest() {
        // center-nearest needs a swipe direction, which a tap doesn't carry.
        let trigger = GestureTrigger::Tap { fingers: 3 };
        assert!(parse_touch_config_entry(&trigger, "center-nearest").is_err());
    }

    #[test]
    fn touch_swipe_accepts_pan_viewport() {
        let trigger = GestureTrigger::Swipe { fingers: 3 };
        assert_eq!(
            parse_touch_config_entry(&trigger, "pan-viewport"),
            Ok(GestureConfigEntry::Continuous(
                ContinuousAction::PanViewport
            ))
        );
    }

    #[test]
    fn touch_swipe_accepts_threshold_action() {
        let trigger = GestureTrigger::Swipe { fingers: 3 };
        assert_eq!(
            parse_touch_config_entry(&trigger, "center-nearest"),
            Ok(GestureConfigEntry::Threshold(
                ThresholdAction::CenterNearest
            ))
        );
    }

    #[test]
    fn touch_swipe_accepts_move_window() {
        let trigger = GestureTrigger::Swipe { fingers: 3 };
        assert_eq!(
            parse_touch_config_entry(&trigger, "move-window"),
            Ok(GestureConfigEntry::Continuous(ContinuousAction::MoveWindow))
        );
    }

    #[test]
    fn touch_swipe_rejects_zoom() {
        let trigger = GestureTrigger::Swipe { fingers: 3 };
        assert!(parse_touch_config_entry(&trigger, "zoom").is_err());
    }

    #[test]
    fn touch_hold_swipe_accepts_resize_window() {
        let trigger = GestureTrigger::HoldSwipe { fingers: 3 };
        assert_eq!(
            parse_touch_config_entry(&trigger, "resize-window"),
            Ok(GestureConfigEntry::Continuous(
                ContinuousAction::ResizeWindow
            ))
        );
    }

    #[test]
    fn touch_hold_swipe_accepts_move_window() {
        let trigger = GestureTrigger::HoldSwipe { fingers: 3 };
        assert_eq!(
            parse_touch_config_entry(&trigger, "move-window"),
            Ok(GestureConfigEntry::Continuous(ContinuousAction::MoveWindow))
        );
    }

    #[test]
    fn touch_hold_swipe_accepts_snapped_window_grabs() {
        // Touch shares the trackpad's window-grab action set, snapped included.
        let trigger = GestureTrigger::HoldSwipe { fingers: 3 };
        assert_eq!(
            parse_touch_config_entry(&trigger, "resize-window-snapped"),
            Ok(GestureConfigEntry::Continuous(
                ContinuousAction::ResizeWindowSnapped
            ))
        );
        assert_eq!(
            parse_touch_config_entry(&trigger, "move-snapped-windows"),
            Ok(GestureConfigEntry::Continuous(
                ContinuousAction::MoveSnappedWindows
            ))
        );
    }

    #[test]
    fn touch_doubletap_swipe_accepts_snapped_window_grabs() {
        let trigger = GestureTrigger::DoubletapSwipe { fingers: 3 };
        assert_eq!(
            parse_touch_config_entry(&trigger, "move-snapped-windows"),
            Ok(GestureConfigEntry::Continuous(
                ContinuousAction::MoveSnappedWindows
            ))
        );
        assert_eq!(
            parse_touch_config_entry(&trigger, "resize-window-snapped"),
            Ok(GestureConfigEntry::Continuous(
                ContinuousAction::ResizeWindowSnapped
            ))
        );
    }

    #[test]
    fn gesture_doubletap_swipe_accepts_move_snapped_windows() {
        // The trackpad path shares the same window-grab action set.
        let trigger = GestureTrigger::DoubletapSwipe { fingers: 3 };
        assert_eq!(
            parse_gesture_config_entry(&trigger, "move-snapped-windows"),
            Ok(GestureConfigEntry::Continuous(
                ContinuousAction::MoveSnappedWindows
            ))
        );
    }

    #[test]
    fn touch_hold_swipe_rejects_pan_viewport() {
        let trigger = GestureTrigger::HoldSwipe { fingers: 3 };
        assert!(parse_touch_config_entry(&trigger, "pan-viewport").is_err());
    }

    #[test]
    fn default_touch_bindings_on_canvas_one_finger_swipe_pans() {
        let bindings = default_touch_bindings();
        assert_eq!(
            bindings
                .on_canvas
                .get(&GestureTrigger::Swipe { fingers: 1 }),
            Some(&GestureConfigEntry::Continuous(
                ContinuousAction::PanViewport
            ))
        );
    }

    #[test]
    fn default_touch_bindings_anywhere_three_finger_tap_centers_window() {
        let bindings = default_touch_bindings();
        assert_eq!(
            bindings.anywhere.get(&GestureTrigger::Tap { fingers: 3 }),
            Some(&GestureConfigEntry::Threshold(ThresholdAction::Fixed(
                Action::CenterWindow
            )))
        );
    }

    #[test]
    fn default_touch_bindings_window_targeted_gestures_bind_on_window() {
        let bindings = default_touch_bindings();
        assert_eq!(
            bindings
                .on_window
                .get(&GestureTrigger::Doubletap { fingers: 3 }),
            Some(&GestureConfigEntry::Threshold(ThresholdAction::Fixed(
                Action::FitWindowSnapped
            )))
        );
        assert_eq!(
            bindings
                .on_window
                .get(&GestureTrigger::DoubletapSwipe { fingers: 3 }),
            Some(&GestureConfigEntry::Continuous(
                ContinuousAction::MoveWindow
            ))
        );
        assert_eq!(
            bindings
                .on_window
                .get(&GestureTrigger::HoldSwipe { fingers: 3 }),
            Some(&GestureConfigEntry::Continuous(
                ContinuousAction::ResizeWindowSnapped
            ))
        );
        // Forwarding tiers (1-2 fingers on a window) stay unbound.
        assert!(
            !bindings
                .on_window
                .contains_key(&GestureTrigger::Swipe { fingers: 2 })
        );
    }

    #[test]
    fn touch_anywhere_override_replaces_default_action() {
        let toml_str = r#"
            [touch.anywhere]
            "3-finger-swipe" = "center-nearest"
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert_eq!(
            config.touch_lookup(
                &GestureTrigger::Swipe { fingers: 3 },
                BindingContext::Anywhere
            ),
            Some(&GestureConfigEntry::Threshold(
                ThresholdAction::CenterNearest
            ))
        );
    }

    #[test]
    fn touch_none_removes_default_binding() {
        let toml_str = r#"
            [touch.on-canvas]
            "2-finger-pinch" = "none"
        "#;
        let config = Config::from_toml(toml_str).unwrap();
        assert_eq!(
            config.touch_lookup(
                &GestureTrigger::Pinch { fingers: 2 },
                BindingContext::OnCanvas
            ),
            None
        );
    }

    #[test]
    fn touch_lookup_on_window_falls_back_to_anywhere_default() {
        let config = Config::from_toml("").unwrap();
        assert_eq!(
            config.touch_lookup(
                &GestureTrigger::Swipe { fingers: 3 },
                BindingContext::OnWindow
            ),
            Some(&GestureConfigEntry::Continuous(
                ContinuousAction::PanViewport
            ))
        );
    }

    #[test]
    fn touch_lookup_on_canvas_falls_back_to_anywhere_default() {
        let config = Config::from_toml("").unwrap();
        assert_eq!(
            config.touch_lookup(
                &GestureTrigger::Swipe { fingers: 3 },
                BindingContext::OnCanvas
            ),
            Some(&GestureConfigEntry::Continuous(
                ContinuousAction::PanViewport
            ))
        );
    }

    #[test]
    fn invalid_touch_binding_is_skipped_and_default_remains() {
        let toml_str = r#"
            [touch.anywhere]
            "3-finger-tap" = "pan-viewport"
        "#;
        let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert_eq!(
            config.touch_lookup(
                &GestureTrigger::Tap { fingers: 3 },
                BindingContext::Anywhere
            ),
            Some(&GestureConfigEntry::Threshold(ThresholdAction::Fixed(
                Action::CenterWindow
            )))
        );
        assert!(
            warnings.iter().any(|w| w.contains("invalid touch binding")),
            "got: {warnings:?}"
        );
    }

    fn has_shadow_warning(warnings: &[String], section_table: &str, combo: &str) -> bool {
        warnings.iter().any(|w| {
            w.contains("will never fire") && w.contains(section_table) && w.contains(combo)
        })
    }

    #[test]
    fn shadowed_direction_binding_same_context_warns() {
        let toml_str = r#"
            [gestures.on-canvas]
            "3-finger-swipe" = "pan-viewport"
            "3-finger-swipe-up" = "home-toggle"
        "#;
        let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert!(
            has_shadow_warning(&warnings, "[gestures.on-canvas]", "3-finger-swipe-up"),
            "got: {warnings:?}"
        );
    }

    #[test]
    fn shadowed_direction_binding_cross_context_fallback_warns() {
        // Direction on-window, continuous base in anywhere: the on-window
        // resolution falls back to the anywhere continuous swipe.
        let toml_str = r#"
            [gestures.anywhere]
            "mod+3-finger-swipe" = "pan-viewport"
            [gestures.on-window]
            "mod+3-finger-swipe-right" = "home-toggle"
        "#;
        let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert!(
            has_shadow_warning(&warnings, "[gestures.on-window]", "3-finger-swipe-right"),
            "got: {warnings:?}"
        );
    }

    #[test]
    fn direction_binding_over_non_continuous_base_does_not_warn() {
        // Base 4-finger swipe is the default focus-nearest (threshold); an
        // unbound base (5-finger, unbound here) never shadows — neither warns.
        let toml_str = r#"
            [gestures.anywhere]
            "4-finger-swipe-up" = "home-toggle"
            "5-finger-swipe" = "none"
            "5-finger-swipe-down" = "home-toggle"
        "#;
        let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert!(
            !warnings.iter().any(|w| w.contains("will never fire")),
            "got: {warnings:?}"
        );
    }

    #[test]
    fn shadowed_touch_direction_binding_warns() {
        let toml_str = r#"
            [touch.anywhere]
            "3-finger-swipe" = "pan-viewport"
            "3-finger-swipe-up" = "home-toggle"
        "#;
        let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert!(
            has_shadow_warning(&warnings, "[touch.anywhere]", "3-finger-swipe-up"),
            "got: {warnings:?}"
        );
    }

    #[test]
    fn default_config_has_no_shadow_warnings() {
        let (_, warnings) = Config::from_toml_collect("").unwrap();
        assert!(
            !warnings.iter().any(|w| w.contains("will never fire")),
            "got: {warnings:?}"
        );
    }

    fn mouse_key(s: &str) -> MouseBinding {
        parse_mouse_binding(s, ModKey::Super).unwrap()
    }

    fn gesture_key(s: &str) -> GestureBinding {
        parse_gesture_binding(s, ModKey::Super).unwrap()
    }

    #[test]
    fn mouse_user_binding_lands_only_in_its_context() {
        let toml_str = r#"
            [mouse.on-window]
            "ctrl+left" = "move-window"
        "#;
        let (config, _) = Config::from_toml_collect(toml_str).unwrap();
        let key = mouse_key("ctrl+left");
        assert_eq!(
            config.mouse.on_window.get(&key),
            Some(&MouseAction::MoveWindow)
        );
        assert_eq!(config.mouse.on_canvas.get(&key), None);
        assert_eq!(config.mouse.anywhere.get(&key), None);
    }

    #[test]
    fn mouse_none_unbinds_default_in_its_context() {
        let toml_str = r#"
            [mouse.on-canvas]
            "left" = "none"
        "#;
        let (config, _) = Config::from_toml_collect(toml_str).unwrap();
        assert_eq!(config.mouse.on_canvas.get(&mouse_key("left")), None);
    }

    #[test]
    fn mouse_none_leaves_the_same_key_in_other_contexts() {
        // "mod+left" is an anywhere default; unbinding it in on-window is a no-op there.
        let toml_str = r#"
            [mouse.on-window]
            "mod+left" = "none"
        "#;
        let (config, _) = Config::from_toml_collect(toml_str).unwrap();
        assert_eq!(
            config.mouse.anywhere.get(&mouse_key("mod+left")),
            Some(&MouseAction::PanViewport)
        );
    }

    #[test]
    fn mouse_unparsable_key_warns_with_exact_text() {
        let toml_str = r#"
            [mouse.on-window]
            "bogus" = "move-window"
        "#;
        let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
        let e = parse_mouse_binding("bogus", ModKey::Super).unwrap_err();
        assert_eq!(
            warnings,
            [format!("config: invalid mouse binding 'bogus': {e}")]
        );
    }

    #[test]
    fn mouse_unparsable_action_warns_with_exact_text() {
        let toml_str = r#"
            [mouse.on-window]
            "ctrl+left" = "bogus"
        "#;
        let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        let e = parse_mouse_action("bogus").unwrap_err();
        assert_eq!(
            warnings,
            [format!("config: invalid mouse action 'bogus': {e}")]
        );
        assert_eq!(config.mouse.on_window.get(&mouse_key("ctrl+left")), None);
    }

    #[test]
    fn mouse_none_on_unparsable_key_still_warns() {
        let toml_str = r#"
            [mouse.on-window]
            "bogus" = "none"
        "#;
        let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
        let e = parse_mouse_binding("bogus", ModKey::Super).unwrap_err();
        assert_eq!(
            warnings,
            [format!("config: invalid mouse binding 'bogus': {e}")]
        );
    }

    #[test]
    fn gesture_user_binding_lands_only_in_its_context() {
        let toml_str = r#"
            [gestures.on-window]
            "mod+4-finger-hold" = "home-toggle"
        "#;
        let (config, _) = Config::from_toml_collect(toml_str).unwrap();
        let key = gesture_key("mod+4-finger-hold");
        let expected = Some(&GestureConfigEntry::Threshold(ThresholdAction::Fixed(
            Action::HomeToggle,
        )));
        assert_eq!(config.gestures.on_window.get(&key), expected);
        assert_eq!(config.gestures.on_canvas.get(&key), None);
        assert_eq!(config.gestures.anywhere.get(&key), None);
    }

    #[test]
    fn gesture_none_unbinds_default_in_its_context() {
        let toml_str = r#"
            [gestures.on-canvas]
            "2-finger-pinch" = "none"
        "#;
        let (config, _) = Config::from_toml_collect(toml_str).unwrap();
        assert_eq!(
            config
                .gestures
                .on_canvas
                .get(&gesture_key("2-finger-pinch")),
            None
        );
    }

    #[test]
    fn gesture_none_leaves_the_same_key_in_other_contexts() {
        // "3-finger-swipe" is an anywhere default; unbinding it in on-window is a no-op there.
        let toml_str = r#"
            [gestures.on-window]
            "3-finger-swipe" = "none"
        "#;
        let (config, _) = Config::from_toml_collect(toml_str).unwrap();
        assert_eq!(
            config.gestures.anywhere.get(&gesture_key("3-finger-swipe")),
            Some(&GestureConfigEntry::Continuous(
                ContinuousAction::PanViewport
            ))
        );
    }

    #[test]
    fn gesture_unparsable_key_warns_with_exact_text() {
        let toml_str = r#"
            [gestures.anywhere]
            "bogus" = "home-toggle"
        "#;
        let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
        let e = parse_gesture_binding("bogus", ModKey::Super).unwrap_err();
        assert_eq!(
            warnings,
            [format!("config: invalid gesture binding 'bogus': {e}")]
        );
    }

    #[test]
    fn gesture_unparsable_action_warns_with_exact_text() {
        let toml_str = r#"
            [gestures.anywhere]
            "mod+4-finger-hold" = "bogus"
        "#;
        let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        let key = gesture_key("mod+4-finger-hold");
        let e = parse_gesture_config_entry(&key.trigger, "bogus").unwrap_err();
        assert_eq!(
            warnings,
            [format!(
                "config: invalid gesture binding 'mod+4-finger-hold' = 'bogus': {e}"
            )]
        );
        assert_eq!(config.gestures.anywhere.get(&key), None);
    }

    #[test]
    fn gesture_none_on_unparsable_key_still_warns() {
        let toml_str = r#"
            [gestures.anywhere]
            "bogus" = "none"
        "#;
        let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
        let e = parse_gesture_binding("bogus", ModKey::Super).unwrap_err();
        assert_eq!(
            warnings,
            [format!("config: invalid gesture binding 'bogus': {e}")]
        );
    }

    #[test]
    fn gesture_direction_over_default_pan_warns_until_base_swipe_is_none() {
        let shadowed = r#"
            [gestures.anywhere]
            "3-finger-swipe-up" = "home-toggle"
        "#;
        let (_, warnings) = Config::from_toml_collect(shadowed).unwrap();
        assert!(
            has_shadow_warning(&warnings, "[gestures.anywhere]", "3-finger-swipe-up"),
            "got: {warnings:?}"
        );

        let unshadowed = r#"
            [gestures.anywhere]
            "3-finger-swipe" = "none"
            "3-finger-swipe-up" = "home-toggle"
        "#;
        let (_, warnings) = Config::from_toml_collect(unshadowed).unwrap();
        assert!(warnings.is_empty(), "got: {warnings:?}");
    }

    #[test]
    fn touch_user_binding_lands_only_in_its_context() {
        let toml_str = r#"
            [touch.on-canvas]
            "2-finger-tap" = "home-toggle"
        "#;
        let (config, _) = Config::from_toml_collect(toml_str).unwrap();
        let key = GestureTrigger::Tap { fingers: 2 };
        let expected = Some(&GestureConfigEntry::Threshold(ThresholdAction::Fixed(
            Action::HomeToggle,
        )));
        assert_eq!(config.touch_gestures.on_canvas.get(&key), expected);
        assert_eq!(config.touch_gestures.on_window.get(&key), None);
        assert_eq!(config.touch_gestures.anywhere.get(&key), None);
    }

    #[test]
    fn touch_none_unbinds_default_in_its_context() {
        let toml_str = r#"
            [touch.anywhere]
            "3-finger-swipe" = "none"
        "#;
        let (config, _) = Config::from_toml_collect(toml_str).unwrap();
        assert_eq!(
            config
                .touch_gestures
                .anywhere
                .get(&GestureTrigger::Swipe { fingers: 3 }),
            None
        );
    }

    #[test]
    fn touch_none_leaves_the_same_key_in_other_contexts() {
        // "3-finger-swipe" is an anywhere default; unbinding it in on-window is a no-op there.
        let toml_str = r#"
            [touch.on-window]
            "3-finger-swipe" = "none"
        "#;
        let (config, _) = Config::from_toml_collect(toml_str).unwrap();
        assert_eq!(
            config
                .touch_gestures
                .anywhere
                .get(&GestureTrigger::Swipe { fingers: 3 }),
            Some(&GestureConfigEntry::Continuous(
                ContinuousAction::PanViewport
            ))
        );
    }

    #[test]
    fn touch_unparsable_key_warns_with_exact_text() {
        let toml_str = r#"
            [touch.anywhere]
            "bogus" = "home-toggle"
        "#;
        let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
        let e = parse_touch_trigger("bogus").unwrap_err();
        assert_eq!(
            warnings,
            [format!("config: invalid touch binding 'bogus': {e}")]
        );
    }

    #[test]
    fn touch_unparsable_action_warns_with_exact_text() {
        let toml_str = r#"
            [touch.anywhere]
            "3-finger-tap" = "bogus"
        "#;
        let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
        let trigger = GestureTrigger::Tap { fingers: 3 };
        let e = parse_touch_config_entry(&trigger, "bogus").unwrap_err();
        assert_eq!(
            warnings,
            [format!(
                "config: invalid touch binding '3-finger-tap' = 'bogus': {e}"
            )]
        );
    }

    #[test]
    fn touch_none_on_unparsable_key_still_warns() {
        let toml_str = r#"
            [touch.anywhere]
            "bogus" = "none"
        "#;
        let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
        let e = parse_touch_trigger("bogus").unwrap_err();
        assert_eq!(
            warnings,
            [format!("config: invalid touch binding 'bogus': {e}")]
        );
    }

    #[test]
    fn touch_direction_over_default_pan_warns_until_base_swipe_is_none() {
        let shadowed = r#"
            [touch.anywhere]
            "3-finger-swipe-up" = "home-toggle"
        "#;
        let (_, warnings) = Config::from_toml_collect(shadowed).unwrap();
        assert!(
            has_shadow_warning(&warnings, "[touch.anywhere]", "3-finger-swipe-up"),
            "got: {warnings:?}"
        );

        let unshadowed = r#"
            [touch.anywhere]
            "3-finger-swipe" = "none"
            "3-finger-swipe-up" = "home-toggle"
        "#;
        let (_, warnings) = Config::from_toml_collect(unshadowed).unwrap();
        assert!(warnings.is_empty(), "got: {warnings:?}");
    }

    /// Self-cleaning unique temp directory (mirrors the helpers in
    /// `desktop_entry` and `session`, which this module can't reach).
    struct TempDir {
        path: std::path::PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "driftwm-config-check-test-{}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn check_from_missing_file_is_ok_with_no_warnings() {
        let tmp = TempDir::new();
        let path = tmp.path.join("does-not-exist.toml");
        let warnings = Config::check_from(&path).unwrap();
        assert!(warnings.is_empty());
    }

    #[test]
    fn check_from_malformed_toml_is_err() {
        let tmp = TempDir::new();
        let path = tmp.path.join("config.toml");
        std::fs::write(&path, "this is not [ valid toml").unwrap();
        assert!(Config::check_from(&path).is_err());
    }

    #[test]
    fn check_from_unknown_top_level_key_is_err() {
        let tmp = TempDir::new();
        let path = tmp.path.join("config.toml");
        // There is no `[general]` table; `deny_unknown_fields` rejects it.
        std::fs::write(&path, "[general]\n").unwrap();
        assert!(Config::check_from(&path).is_err());
    }

    #[test]
    fn check_from_valid_config_is_ok_with_no_warnings() {
        let tmp = TempDir::new();
        let path = tmp.path.join("config.toml");
        std::fs::write(&path, "mod_key = \"alt\"\nfocus_follows_mouse = true\n").unwrap();
        let warnings = Config::check_from(&path).unwrap();
        assert!(warnings.is_empty());
    }

    #[test]
    fn check_from_unreadable_path_is_err() {
        let tmp = TempDir::new();
        // A directory reads as EISDIR, not NotFound — that is a hard failure.
        assert!(Config::check_from(&tmp.path).is_err());
    }

    #[test]
    fn check_from_bad_value_is_ok_with_warnings() {
        let tmp = TempDir::new();
        let path = tmp.path.join("config.toml");
        std::fs::write(&path, "mod_key = \"bogus\"\n").unwrap();
        let warnings = Config::check_from(&path).unwrap();
        assert!(!warnings.is_empty());
    }
}
