use std::collections::HashMap;
use std::f64::consts::FRAC_1_SQRT_2;
use std::hash::Hash;

use smithay::backend::input::AxisSource;
use smithay::input::keyboard::{Keysym, ModifiersState};
use smithay::utils::Transform;

use crate::canvas::PinEdge;

pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;
pub const BTN_SIDE: u32 = 0x113;
pub const BTN_EXTRA: u32 = 0x114;
pub const BTN_FORWARD: u32 = 0x115;
pub const BTN_BACK: u32 = 0x116;

/// Every mouse button a binding can name, by its config spelling. The parser
/// and the bindings listing both read it, so the two cannot disagree.
pub const MOUSE_BUTTONS: &[(&str, u32)] = &[
    ("left", BTN_LEFT),
    ("right", BTN_RIGHT),
    ("middle", BTN_MIDDLE),
    ("back", BTN_SIDE),
    ("forward", BTN_EXTRA),
];

#[derive(Clone, Debug, PartialEq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
    UpLeft,
    UpRight,
    DownLeft,
    DownRight,
}

/// Cycle relative to the active keyboard layout, or jump to a keymap index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutSwitch {
    Next,
    Prev,
    Index(usize),
}

impl Direction {
    /// Normalized direction vector for this direction.
    pub fn to_unit_vec(&self) -> (f64, f64) {
        match self {
            Direction::Up => (0.0, -1.0),
            Direction::Down => (0.0, 1.0),
            Direction::Left => (-1.0, 0.0),
            Direction::Right => (1.0, 0.0),
            Direction::UpLeft => (-FRAC_1_SQRT_2, -FRAC_1_SQRT_2),
            Direction::UpRight => (FRAC_1_SQRT_2, -FRAC_1_SQRT_2),
            Direction::DownLeft => (-FRAC_1_SQRT_2, FRAC_1_SQRT_2),
            Direction::DownRight => (FRAC_1_SQRT_2, FRAC_1_SQRT_2),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Exec(String),
    ExecTerminal,
    ExecLauncher,
    Spawn(String),
    SpawnLocked(String),
    CloseWindow,
    SuspendWindow,
    NudgeWindow(Direction),
    MoveToSnap(Direction),
    GrowWindow(Direction),
    ShrinkWindow(Direction),
    ResizeToSnap(Direction),
    PanViewport(Direction),
    CenterWindow,
    CenterNearest(Direction),
    FocusNearest(Direction),
    CycleWindows { backward: bool },
    HomeToggle,
    GoToBookmark(String),
    SetBookmark(String),
    MoveToBookmark(String),
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ZoomToFit,
    ZoomToFitSnapped,
    ToggleFullscreen,
    FitWindow,
    FitWindowSnapped,
    FillWindow,
    SendToOutput(Direction),
    SendCursorToOutput(Direction),
    FocusCenter,
    TogglePinToScreen,
    ToggleClickThrough,
    ToggleDecoration(DecorationMode),
    SwitchLayout(LayoutSwitch),
    ReloadConfig,
    ToggleCursorPan,
    SetTrackpad(TrackpadState),
    Quit,
}

/// Desired trackpad send-events state, as set by `set-trackpad`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrackpadState {
    /// Flip between enabled and disabled.
    Toggle,
    /// Force the trackpad enabled.
    On,
    /// Force the trackpad disabled.
    Off,
}

impl Action {
    /// Actions that should auto-repeat when their key is held.
    pub fn is_repeatable(&self) -> bool {
        match self {
            Action::ZoomIn
            | Action::ZoomOut
            | Action::NudgeWindow(_)
            | Action::MoveToSnap(_)
            | Action::GrowWindow(_)
            | Action::ShrinkWindow(_)
            | Action::ResizeToSnap(_)
            | Action::PanViewport(_)
            | Action::CycleWindows { .. }
            | Action::Spawn(_)
            | Action::SpawnLocked(_) => true,
            Action::Exec(_)
            | Action::ExecTerminal
            | Action::ExecLauncher
            | Action::CloseWindow
            | Action::SuspendWindow
            | Action::CenterWindow
            | Action::CenterNearest(_)
            | Action::FocusNearest(_)
            | Action::HomeToggle
            | Action::GoToBookmark(_)
            | Action::SetBookmark(_)
            | Action::MoveToBookmark(_)
            | Action::ZoomReset
            | Action::ZoomToFit
            | Action::ZoomToFitSnapped
            | Action::ToggleFullscreen
            | Action::FitWindow
            | Action::FitWindowSnapped
            | Action::FillWindow
            | Action::SendToOutput(_)
            | Action::SendCursorToOutput(_)
            | Action::FocusCenter
            | Action::TogglePinToScreen
            | Action::ToggleClickThrough
            | Action::ToggleDecoration(_)
            | Action::SwitchLayout(_)
            | Action::ReloadConfig
            | Action::ToggleCursorPan
            | Action::SetTrackpad(_)
            | Action::Quit => false,
        }
    }

    /// Actions the fullscreen guard lets run in place — everything else
    /// exits fullscreen before executing.
    pub fn runs_during_fullscreen(&self) -> bool {
        match self {
            Action::ToggleFullscreen
            | Action::Spawn(_)
            | Action::SpawnLocked(_)
            | Action::ReloadConfig
            | Action::SwitchLayout(_)
            | Action::ToggleCursorPan
            | Action::SetTrackpad(_)
            | Action::SendToOutput(_)
            // A `confine_pointer` rule can leave it as the only way to another
            // monitor.
            | Action::SendCursorToOutput(_)
            | Action::ToggleClickThrough
            | Action::ToggleDecoration(_)
            // Its session write saves the windowed rect from the fullscreen
            // record, which an exit would drop before the client resizes.
            | Action::Quit => true,
            Action::Exec(_)
            | Action::ExecTerminal
            | Action::ExecLauncher
            | Action::CloseWindow
            | Action::SuspendWindow
            | Action::NudgeWindow(_)
            | Action::MoveToSnap(_)
            | Action::GrowWindow(_)
            | Action::ShrinkWindow(_)
            | Action::ResizeToSnap(_)
            | Action::PanViewport(_)
            | Action::CenterWindow
            | Action::CenterNearest(_)
            | Action::FocusNearest(_)
            | Action::CycleWindows { .. }
            | Action::HomeToggle
            | Action::GoToBookmark(_)
            | Action::SetBookmark(_)
            | Action::MoveToBookmark(_)
            | Action::ZoomIn
            | Action::ZoomOut
            | Action::ZoomReset
            | Action::ZoomToFit
            | Action::ZoomToFitSnapped
            | Action::FitWindow
            | Action::FitWindowSnapped
            | Action::FillWindow
            | Action::FocusCenter
            | Action::TogglePinToScreen => false,
        }
    }

    /// Whether dispatching this during fullscreen ends it — either the guard
    /// exits first, or the action itself does (ToggleFullscreen).
    pub fn ends_fullscreen(&self) -> bool {
        !self.runs_during_fullscreen() || matches!(self, Action::ToggleFullscreen)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
    /// xkb's Mod3 slot. smithay surfaces it under the (misnamed)
    /// `iso_level5_shift` field of `ModifiersState`.
    pub mod3: bool,
}

impl Modifiers {
    pub const EMPTY: Self = Self {
        ctrl: false,
        alt: false,
        shift: false,
        logo: false,
        mod3: false,
    };

    pub fn from_state(state: &ModifiersState) -> Self {
        Self {
            ctrl: state.ctrl,
            alt: state.alt,
            shift: state.shift,
            logo: state.logo,
            mod3: state.iso_level5_shift,
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::EMPTY
    }

    /// Accumulates the high-water mark of a held chord for tap-modifier bindings.
    pub fn union(&self, other: &Self) -> Self {
        Self {
            ctrl: self.ctrl || other.ctrl,
            alt: self.alt || other.alt,
            shift: self.shift || other.shift,
            logo: self.logo || other.logo,
            mod3: self.mod3 || other.mod3,
        }
    }

    /// True if every modifier set in `self` is currently held in `state`. The
    /// Alt-Tab cycle commits once its hold modifier is no longer all held.
    pub fn all_held(&self, state: &ModifiersState) -> bool {
        (!self.ctrl || state.ctrl)
            && (!self.alt || state.alt)
            && (!self.shift || state.shift)
            && (!self.logo || state.logo)
            && (!self.mod3 || state.iso_level5_shift)
    }
}

/// Which physical key acts as the window-manager modifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModKey {
    Alt,
    Super,
    Mod3,
}

/// How a new window is placed on the canvas when no window rule positions it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum WindowPlacement {
    /// Center on the active output's viewport (and trigger navigate-to).
    Center,
    /// Center on the cursor, clamped to the active output's usable canvas rect.
    /// Skips the auto-navigate so the camera stays where the user pointed.
    Cursor,
    /// Snap-place adjacent to the focused window's cluster: try focused's
    /// edges (CW from viewport-nearest), then BFS to neighbors. Falls back
    /// to `Center` when no focused window or no valid placement was found.
    #[default]
    Auto,
}

impl ModKey {
    /// Base modifier pattern with only the WM mod key set.
    pub(crate) fn base(self) -> Modifiers {
        match self {
            ModKey::Alt => Modifiers {
                alt: true,
                ..Modifiers::EMPTY
            },
            ModKey::Super => Modifiers {
                logo: true,
                ..Modifiers::EMPTY
            },
            ModKey::Mod3 => Modifiers {
                mod3: true,
                ..Modifiers::EMPTY
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub modifiers: Modifiers,
    pub sym: smithay::input::keyboard::Keysym,
}

impl KeyCombo {
    /// Normalize keysym quirks so bindings match intuitively:
    /// - Uppercase letters (A-Z) → lowercase (a-z), Shift untouched
    /// - ISO_Left_Tab → Tab + Shift (XKB emits ISO_Left_Tab for Shift+Tab)
    pub fn normalize(&mut self) {
        use smithay::input::keyboard::keysyms;
        let raw = self.sym.raw();
        if (0x41..=0x5a).contains(&raw) {
            self.sym = smithay::input::keyboard::Keysym::from(raw + 0x20);
        } else if raw == keysyms::KEY_ISO_Left_Tab {
            self.sym = smithay::input::keyboard::Keysym::from(keysyms::KEY_Tab);
            self.modifiers.shift = true;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BindingContext {
    OnWindow,
    OnCanvas,
    /// As a lookup context: over a layer surface other than a wallpaper,
    /// where only `anywhere` bindings apply.
    Anywhere,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MouseTrigger {
    Button(u32),
    TrackpadScroll,
    WheelScroll,
    /// One discrete wheel notch away from the user. Unlike WheelScroll
    /// (continuous pan/zoom), notch triggers can run any Action.
    WheelUp,
    /// One discrete wheel notch toward the user.
    WheelDown,
}

impl MouseTrigger {
    /// The continuous-scroll trigger an axis source scrolls as. Shared by the
    /// binding lookup and the `pass_mouse` claim so the two can't disagree on
    /// what a trackpad reports.
    pub fn for_axis_source(source: AxisSource) -> Self {
        match source {
            AxisSource::Finger => Self::TrackpadScroll,
            _ => Self::WheelScroll,
        }
    }

    /// The discrete notch trigger for a wheel step, shared by the binding
    /// lookup and the `pass_mouse` claim for the same reason.
    pub fn for_wheel_step(up: bool) -> Self {
        if up { Self::WheelUp } else { Self::WheelDown }
    }

    /// The trigger a button code presses. Mice report back and forward under
    /// either of two codes, and `back` / `forward` each name both.
    pub fn for_button(code: u32) -> Self {
        Self::Button(match code {
            BTN_BACK => BTN_SIDE,
            BTN_FORWARD => BTN_EXTRA,
            other => other,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MouseBinding {
    pub modifiers: Modifiers,
    pub trigger: MouseTrigger,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MouseAction {
    MoveWindow,
    /// Drag every window connected to the focused one via snap adjacency
    /// (edge-flush with `snap_gap`). The cluster is computed on demand at
    /// drag start; use a separate binding from `MoveWindow` so that grabbing
    /// a window never implicitly drags neighbors.
    MoveSnappedWindows,
    ResizeWindow,
    /// Resize the focused window and propagate the delta to every snapped
    /// neighbor in its cluster. Same opt-in shape as `MoveSnappedWindows`:
    /// grabbing a window never implicitly resizes neighbors — the user
    /// must bind this action explicitly.
    ResizeWindowSnapped,
    PanViewport,
    Zoom,
    CenterNearest,
    FocusNearest,
    Action(Action),
    AdaptivePan(AdaptivePanAction),
}

impl MouseAction {
    /// Whether the button follows the pointer from press to release.
    pub fn is_drag(&self) -> bool {
        match self {
            Self::MoveWindow
            | Self::MoveSnappedWindows
            | Self::ResizeWindow
            | Self::ResizeWindowSnapped
            | Self::PanViewport
            | Self::CenterNearest
            | Self::FocusNearest
            | Self::AdaptivePan(_) => true,
            Self::Zoom | Self::Action(_) => false,
        }
    }
}

// ── Gesture types ────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum GestureTrigger {
    Swipe { fingers: u32 },
    SwipeUp { fingers: u32 },
    SwipeDown { fingers: u32 },
    SwipeLeft { fingers: u32 },
    SwipeRight { fingers: u32 },
    DoubletapSwipe { fingers: u32 },
    Pinch { fingers: u32 },
    PinchIn { fingers: u32 },
    PinchOut { fingers: u32 },
    Hold { fingers: u32 },
    // Touch-only triggers (never produced by the trackpad gesture parser).
    Tap { fingers: u32 },
    Doubletap { fingers: u32 },
    HoldSwipe { fingers: u32 },
    DoubletapHoldSwipe { fingers: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GestureBinding {
    pub modifiers: Modifiers,
    pub trigger: GestureTrigger,
}

/// Type of adaptive pan action: center the window or just focus it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdaptivePanType {
    Center,
    Focus,
}

/// Adaptive pan action with time threshold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdaptivePanAction {
    pub pan_type: AdaptivePanType,
    pub threshold_ms: u32,
}

/// Actions for continuous gesture/mouse triggers (per-frame updates).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContinuousAction {
    PanViewport,
    Zoom,
    MoveWindow,
    /// Same as `MoveWindow` plus cluster drag: every snapped neighbor moves
    /// with the grabbed window. Opt-in via explicit binding.
    MoveSnappedWindows,
    ResizeWindow,
    /// Same as `ResizeWindow` plus cluster propagation: delta applies to the
    /// focused window's snap-cluster neighbors. Opt-in via explicit binding.
    ResizeWindowSnapped,
    AdaptivePan(AdaptivePanAction),
}

impl ContinuousAction {
    /// Whether the action moves or resizes the window the gesture is on.
    pub fn acts_on_window(&self) -> bool {
        match self {
            Self::MoveWindow
            | Self::MoveSnappedWindows
            | Self::ResizeWindow
            | Self::ResizeWindowSnapped => true,
            Self::PanViewport | Self::Zoom | Self::AdaptivePan(_) => false,
        }
    }
}

/// Actions for threshold gesture triggers (fire once after accumulation).
#[derive(Clone, Debug, PartialEq)]
pub enum ThresholdAction {
    CenterNearest,
    FocusNearest,
    Fixed(Action),
}

impl ThresholdAction {
    pub fn ends_fullscreen(&self) -> bool {
        match self {
            ThresholdAction::CenterNearest => true, // fires Action::CenterNearest
            ThresholdAction::FocusNearest => true,  // fires Action::FocusNearest
            ThresholdAction::Fixed(a) => a.ends_fullscreen(),
        }
    }
}

/// Resolved at parse time from trigger + action combination.
#[derive(Clone, Debug, PartialEq)]
pub enum GestureConfigEntry {
    Continuous(ContinuousAction),
    Threshold(ThresholdAction),
}

// ── Context bindings container ───────────────────────────────────────

#[derive(Debug, PartialEq)]
pub struct ContextBindings<K: Eq + Hash, V> {
    pub on_window: HashMap<K, V>,
    pub on_canvas: HashMap<K, V>,
    pub anywhere: HashMap<K, V>,
}

impl<K: Eq + Hash, V> ContextBindings<K, V> {
    pub fn empty() -> Self {
        Self {
            on_window: HashMap::new(),
            on_canvas: HashMap::new(),
            anywhere: HashMap::new(),
        }
    }

    pub fn lookup(&self, key: &K, context: BindingContext) -> Option<&V> {
        let specific = match context {
            BindingContext::OnWindow => &self.on_window,
            BindingContext::OnCanvas => &self.on_canvas,
            BindingContext::Anywhere => return self.anywhere.get(key),
        };
        specific.get(key).or_else(|| self.anywhere.get(key))
    }

    fn context_map_mut(&mut self, context: BindingContext) -> &mut HashMap<K, V> {
        match context {
            BindingContext::OnWindow => &mut self.on_window,
            BindingContext::OnCanvas => &mut self.on_canvas,
            BindingContext::Anywhere => &mut self.anywhere,
        }
    }

    pub fn insert(&mut self, context: BindingContext, key: K, value: V) {
        self.context_map_mut(context).insert(key, value);
    }

    pub fn remove(&mut self, context: BindingContext, key: &K) {
        self.context_map_mut(context).remove(key);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccelProfile {
    Flat,
    Adaptive,
}

/// Whether the trackpad delivers events at all, resolved from the `enable` and
/// `disable_on_external_mouse` config fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendEvents {
    Enabled,
    Disabled,
    DisabledOnExternalMouse,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrackpadSettings {
    pub tap_to_click: bool,
    pub natural_scroll: bool,
    pub tap_and_drag: bool,
    pub accel_speed: f64,
    pub accel_profile: AccelProfile,
    pub click_method: Option<String>,
    pub disable_while_typing: bool,
    pub send_events: SendEvents,
    /// Damp the delta burst a trackpad emits as contact breaks. Off by
    /// default; only pads that report the burst need it.
    pub scroll_liftoff_damping: bool,
}

impl Default for TrackpadSettings {
    fn default() -> Self {
        Self {
            tap_to_click: true,
            natural_scroll: true,
            tap_and_drag: true,
            accel_speed: 0.0,
            accel_profile: AccelProfile::Adaptive,
            click_method: None,
            disable_while_typing: true,
            scroll_liftoff_damping: false,
            send_events: SendEvents::Enabled,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TouchSettings {
    pub enable: bool,
    /// Pin every touchscreen that no [`Self::devices`] entry matches to the
    /// output with this connector name. `None` = auto-detect each
    /// touchscreen's output.
    pub map_to_output: Option<String>,
    /// Per-device overrides (`[[input.touch.devices]]`), first match wins.
    /// A matched device never consults [`Self::map_to_output`].
    pub devices: Vec<TouchDeviceMapping>,
}

impl Default for TouchSettings {
    fn default() -> Self {
        Self {
            enable: true,
            map_to_output: None,
            devices: Vec::new(),
        }
    }
}

impl TouchSettings {
    pub fn device_mapping_for(&self, device_name: &str) -> Option<&TouchDeviceMapping> {
        self.devices.iter().find(|d| d.name.matches(device_name))
    }
}

/// One `[[input.touch.devices]]` entry: pin one touchscreen to an output
/// without pinning every touchscreen to it.
#[derive(Clone, Debug, PartialEq)]
pub struct TouchDeviceMapping {
    /// Input device name, window-rule pattern syntax: a glob (`*` wildcards)
    /// or a `/regex/`, case-sensitive.
    pub name: Pattern,
    /// Connector name this device pins to; `None` = auto-detect. The `"none"`
    /// config value normalizes to `None`, so an entry can opt a device out of
    /// the global `map_to_output`.
    pub map_to_output: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MouseDeviceSettings {
    pub accel_speed: f64,
    pub accel_profile: AccelProfile,
    pub natural_scroll: bool,
    pub left_handed: bool,
}

impl Default for MouseDeviceSettings {
    fn default() -> Self {
        Self {
            accel_speed: 0.0,
            accel_profile: AccelProfile::Flat,
            natural_scroll: false,
            left_handed: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GestureThresholds {
    pub swipe_distance: f64,
    pub pinch_in_scale: f64,
    pub pinch_out_scale: f64,
}

impl Default for GestureThresholds {
    fn default() -> Self {
        Self {
            swipe_distance: 12.0,
            pinch_in_scale: 0.85,
            pinch_out_scale: 1.15,
        }
    }
}

/// Every threshold the touch recognizer arbitrates on. The first three are the
/// touch equivalents of [`GestureThresholds`], kept separate because a
/// touchscreen is a display: swipe travel is measured in millimetres and scaled
/// by the panel's `px_per_mm`, so a command gesture feels the same on a phone
/// panel and a 15" tablet. A trackpad has no such physical anchor and measures
/// its swipe in px, so the two knobs cannot share a value. The rest are the
/// tap/hold timings, which a trackpad has no counterpart for at all — a
/// touchscreen tap is a whole finger landing on glass, not a pad click.
#[derive(Clone, Debug, PartialEq)]
pub struct TouchThresholds {
    pub swipe_distance_mm: f64,
    pub pinch_in_scale: f64,
    pub pinch_out_scale: f64,
    /// Max duration of a tap (center / fit trigger). A lift later than this is a
    /// slow press, not a tap, and fires nothing.
    pub tap_max_ms: u32,
    /// Window for a second tap to count as a double-tap. Also how long a single
    /// tap's action is *deferred*, since the recognizer can't know a second tap
    /// isn't coming until the window closes.
    pub double_tap_ms: u32,
    /// Dwell before a drag commits that turns it into a hold gesture: hold-swipe
    /// (no prior tap) or doubletap-hold-swipe (after a double-tap). Long enough
    /// that a normal pan, which drags promptly, never trips it.
    pub hold_ms: u32,
    /// Finger travel before a pan/zoom gesture leaves the dead zone and starts to
    /// pan, in millimetres (converted to px per panel via `px_per_mm` so the feel
    /// is the same on any touchscreen). Below this — and below the zoom slop — a
    /// contact stays a candidate tap.
    pub dead_zone_mm: f64,
}

impl Default for TouchThresholds {
    fn default() -> Self {
        Self {
            swipe_distance_mm: 15.0,
            pinch_in_scale: 0.85,
            pinch_out_scale: 1.15,
            tap_max_ms: 250,
            double_tap_ms: 300,
            hold_ms: 350,
            dead_zone_mm: 2.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyboardLayout {
    pub layout: String,
    pub variant: String,
    /// `None` leaves the options to `XKB_DEFAULT_OPTIONS`; `Some("")` is none.
    pub options: Option<String>,
    pub model: String,
}

impl KeyboardLayout {
    /// Whether a field holds a NUL, which no xkb name can: xkbcommon's wrapper
    /// panics on one in the layout, variant or model, and cuts the options short
    /// at it.
    pub fn contains_nul(&self) -> bool {
        [
            &self.layout,
            &self.variant,
            self.options.as_deref().unwrap_or_default(),
            &self.model,
        ]
        .iter()
        .any(|field| field.contains('\0'))
    }
}

/// Decoration mode for a window. Drives both the xdg-decoration hint we send
/// the client and what the compositor renders on top.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DecorationMode {
    /// CSD: client draws its own decorations. Compositor still draws shadow + corner clip.
    #[default]
    Client,
    /// SSD: compositor draws a title bar with close button, plus shadow + corner clip.
    Server,
    /// SSD: no title bar, but compositor still draws shadow + corner clip.
    Minimal,
    /// SSD: nothing at all — bare client surface, no shadow, no corner clip.
    None,
}

/// Font weight for SSD title bar text. The renderer asks fontconfig for the
/// nearest weight the chosen family actually ships.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontWeight {
    Thin,
    ExtraLight,
    Light,
    Normal,
    #[default]
    Medium,
    SemiBold,
    Bold,
    ExtraBold,
    Black,
}

/// Horizontal placement of SSD title bar text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TitleAlign {
    Left,
    #[default]
    Center,
}

/// Where a centering navigation parks the focused window in the viewport.
///
/// Deliberately not [`Direction`]'s vocabulary: `[outputs.hot_corners]` already
/// spells corners `top_left`/`top_right`/…, and every `Direction` in a binding
/// is *motion* (`nudge-window up` moves a window) where this is a resting
/// position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FocusPlacement {
    #[default]
    Center,
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl FocusPlacement {
    /// Per-axis pull in y-down screen space: -1 toward the low edge, 0 centered,
    /// 1 toward the high edge.
    pub fn pull(self) -> (i8, i8) {
        match self {
            Self::Center => (0, 0),
            Self::Top => (0, -1),
            Self::Bottom => (0, 1),
            Self::Left => (-1, 0),
            Self::Right => (1, 0),
            Self::TopLeft => (-1, -1),
            Self::TopRight => (1, -1),
            Self::BottomLeft => (-1, 1),
            Self::BottomRight => (1, 1),
        }
    }
}

// ── Window-rule pattern matching ────────────────────────────────────

/// A match pattern of a window or layer rule.
/// - `Glob`: simple wildcard matching (`*` matches any sequence of chars).
/// - `Regex`: full regular expression (wrap in `/…/` in config).
#[derive(Clone, Debug)]
pub enum Pattern {
    Glob(String),
    Regex(regex::Regex),
}

impl Pattern {
    /// Returns true if `value` matches this pattern.
    pub fn matches(&self, value: &str) -> bool {
        match self {
            Pattern::Glob(pat) => glob_matches(pat, value),
            Pattern::Regex(re) => re.is_match(value),
        }
    }

    /// The pattern as the config has it.
    pub fn written(&self) -> String {
        match self {
            Pattern::Glob(pat) => pat.clone(),
            Pattern::Regex(re) => format!("/{re}/"),
        }
    }
}

// `regex::Regex` isn't `PartialEq`; compare by source so `Pattern` (hence
// `WindowRule`/`Config`) can derive equality.
impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Pattern::Glob(a), Pattern::Glob(b)) => a == b,
            (Pattern::Regex(a), Pattern::Regex(b)) => a.as_str() == b.as_str(),
            _ => false,
        }
    }
}

/// Simple glob match — `*` matches any sequence of characters (including empty).
/// Multiple `*` wildcards are supported. Case-sensitive.
pub fn glob_matches(pat: &str, val: &str) -> bool {
    let parts: Vec<&str> = pat.split('*').collect();
    if parts.len() == 1 {
        return pat == val;
    }
    let mut remaining = val;
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 {
            // first segment must be an exact prefix
            if !remaining.starts_with(part) {
                return false;
            }
            remaining = &remaining[part.len()..];
        } else if i == parts.len() - 1 {
            // last segment must be an exact suffix
            return remaining.ends_with(part);
        } else {
            // middle segments: find anywhere in the remaining string
            if let Some(pos) = remaining.find(part) {
                remaining = &remaining[pos + part.len()..];
            } else {
                return false;
            }
        }
    }
    true
}

/// Controls which compositor bindings of one kind are forwarded to the app
/// instead of being handled by the compositor.
///
/// - `None`  — default; compositor handles everything.
/// - `All`   — every binding of that kind is forwarded (game-friendly).
/// - `Only`  — only the listed combos are forwarded; all others stay active.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum PassList<C> {
    #[default]
    None,
    All,
    Only(Vec<C>),
}

pub type PassKeys = PassList<KeyCombo>;
pub type PassMouse = PassList<MouseBinding>;

impl<C: Clone + PartialEq> PassList<C> {
    /// Merge the list `other` of a later rule into `self`: lists are unioned, and
    /// `None`, written as `false`, empties what is there.
    pub fn merge_from(&mut self, other: &PassList<C>) {
        match (&*self, other) {
            (_, PassList::None) => *self = PassList::None,
            (PassList::All, _) => {} // already maximally permissive
            (_, PassList::All) => *self = PassList::All,
            (PassList::None, PassList::Only(v)) => *self = PassList::Only(v.clone()),
            (PassList::Only(existing), PassList::Only(extra)) => {
                let mut merged = existing.clone();
                for c in extra {
                    if !merged.contains(c) {
                        merged.push(c.clone());
                    }
                }
                *self = PassList::Only(merged);
            }
        }
    }
}

impl PassList<KeyCombo> {
    /// Returns `true` if the given raw key event should be forwarded to the app.
    /// Constructs and normalises a `KeyCombo` internally — no import needed at call sites.
    pub fn allows_raw(&self, modifiers: &ModifiersState, sym: Keysym) -> bool {
        match self {
            PassList::None => false,
            PassList::All => true,
            PassList::Only(combos) => {
                let mut current = KeyCombo {
                    modifiers: Modifiers::from_state(modifiers),
                    sym,
                };
                current.normalize();
                combos.iter().any(|c| c == &current)
            }
        }
    }
}

impl PassList<MouseBinding> {
    /// Returns `true` if a mouse binding with these modifiers and trigger should
    /// be forwarded to the app. `MouseBinding` has no normalisation step, and the
    /// `Config::mouse_*_lookup_ctx` methods build the same key verbatim, so exact
    /// equality is the right test.
    pub fn allows(&self, modifiers: &ModifiersState, trigger: MouseTrigger) -> bool {
        match self {
            PassList::None => false,
            PassList::All => true,
            PassList::Only(list) => list.contains(&MouseBinding {
                modifiers: Modifiers::from_state(modifiers),
                trigger,
            }),
        }
    }
}

/// Whether and where a `pinned_to_screen` window rule pins a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PinnedToScreen {
    #[default]
    Off,
    /// `true`: `position` counts from the middle of the monitor.
    Middle,
    /// `"bottom-right"` and the like: `position` counts inwards from there, and
    /// the window keeps that distance.
    Edge(PinEdge),
}

impl PinnedToScreen {
    pub fn edge(self) -> Option<PinEdge> {
        match self {
            Self::Edge(edge) => Some(edge),
            Self::Off | Self::Middle => None,
        }
    }
}

/// What a `widget` window rule makes of a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetKind {
    /// `widget = false`: an ordinary window.
    Off,
    /// `widget = true`: no drag, gesture, resize border or nudge reaches it.
    Fixed,
    /// `widget = "movable"`: takes hand moves and resizes like a normal window.
    Movable,
}

/// When a `confine_pointer` window rule keeps the pointer inside the window that
/// has the keyboard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConfinePointer {
    /// `false`: never.
    #[default]
    Off,
    /// `"fullscreen"`: while the window is fullscreen.
    Fullscreen,
    /// `true`: also while it is not.
    Always,
}

/// What `restore_windows` does with the windows still open at the last save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreWindows {
    /// `false`: left out of the save, so they don't come back.
    Off,
    /// `true`: back as dormant stand-ins.
    StandIn,
    /// `"relaunch"`: back as stand-ins that relaunch at session start.
    Relaunch,
}

impl RestoreWindows {
    /// Whether open windows are saved and come back at all.
    pub fn restores(self) -> bool {
        self != RestoreWindows::Off
    }
}

/// How far out the view zooms: `[zoom] min`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoomMin {
    /// `"fit"`: half the zoom that shows every window.
    Fit,
    /// A number: a fixed floor; 0 is the hard floor.
    Fixed(f64),
}

impl ZoomMin {
    /// The fixed floor if one is set, held above the hard floor.
    pub fn fixed_floor(self) -> Option<f64> {
        match self {
            ZoomMin::Fit => None,
            ZoomMin::Fixed(floor) => Some(floor.max(crate::canvas::MIN_ZOOM_FLOOR)),
        }
    }
}

/// How far the canvas reaches: `[canvas] size`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CanvasSize {
    /// `"infinite"`: no edges.
    Infinite,
    /// `[w, h]`: a fixed rect around the origin.
    Fixed(crate::canvas::CanvasBounds),
    /// `"windows"`: the box around the windows and the anchors.
    Windows,
}

/// Parsed window rule from config. A field is `None` when the rule doesn't set
/// the key; a value that turns the key off is `Some`, so that it can undo an
/// earlier rule.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowRule {
    // ── Match criteria (all that are Some must match) ─────────────────
    /// Wayland `app_id`. X11 apps proxied via xwayland-satellite arrive
    /// with `app_id` set from the class in `WM_CLASS`, its second name.
    pub app_id: Option<Pattern>,
    /// Window title.
    pub title: Option<Pattern>,
    // ── One-time placement effects ────────────────────────────────────
    pub position: Option<(i64, i64)>,
    pub size: Option<(i32, i32)>,
    pub fullscreen: Option<bool>,
    /// `Some(false)` maps the window without focusing it or moving the camera
    /// to it. `None` keeps the default focus-on-map behavior.
    pub focus_on_open: Option<bool>,
    /// `Some(false)` refuses the focus when the window's own app asks for it.
    pub focus_on_request: Option<bool>,
    /// `Some(false)` takes the window out of snapping: it does not snap to its
    /// neighbours while dragged or resized, and they do not snap to it.
    pub snap: Option<bool>,
    /// Whether the window's edges resize it, whatever `[mouse] resize_on_border`
    /// says. A mouse binding such as `resize-window` resizes it either way.
    pub resize_on_border: Option<bool>,
    /// A widget is excluded from navigation/alt-tab, always stacked below normal
    /// windows, and repositioned by `driftwm msg move` whatever its kind. The
    /// kind says whether it also takes hand moves and resizes.
    pub widget: Option<WidgetKind>,
    /// Pin the window to one output's screen space (ignores pan/zoom, renders
    /// above normal windows). When on, `position` is output-relative, from the
    /// middle (Y-up) or inwards from an edge. Combine with `widget = true` to
    /// make it immovable.
    pub pinned_to_screen: Option<PinnedToScreen>,
    /// Override the global `suspend_on_close` for matched windows. `None`
    /// inherits the global setting.
    pub suspend_on_close: Option<bool>,
    /// Override the global `restore_windows` for matched windows. `None`
    /// inherits the global setting. Independent of `suspend_on_close`; an
    /// explicitly suspended stand-in always comes back, and never relaunches
    /// by itself, regardless of this.
    pub restore_windows: Option<RestoreWindows>,
    /// Preserve the window's aspect ratio during interactive resizes. The
    /// locked ratio is snapshotted from the window's size at each resize start.
    pub preserve_aspect_ratio: Option<bool>,
    /// `None` means "inherit `[decorations] default_mode`". Explicit
    /// `decoration = "client"` resolves to `Some(Client)` and overrides default.
    pub decoration: Option<DecorationMode>,
    /// `None` means inherit `[decorations] blur`.
    pub blur: Option<bool>,
    pub opacity: Option<f64>,
    pub confine_pointer: Option<ConfinePointer>,
    /// What the app gets from a wheel or trackpad scroll is multiplied by it.
    pub scroll_factor: Option<f64>,
    pub pass_keys: Option<PassKeys>,
    /// Which compositor `[mouse.*]` bindings are forwarded to the app instead
    /// of being handled by the compositor. Resolved against the window under
    /// the pointer, not the focused one.
    pub pass_mouse: Option<PassMouse>,
    /// Per-window border overrides. Ignored for `decoration = "none"` —
    /// use `minimal` mode for a titlebar-less window that still wants a
    /// border. `None` means inherit the global value.
    pub border_width: Option<i32>,
    pub border_color: Option<[u8; 4]>,
    pub border_color_focused: Option<[u8; 4]>,
    /// Per-window corner radius override. Ignored for `decoration = "none"`.
    /// `None` means inherit the global value.
    pub corner_radius: Option<i32>,
    /// Per-window shadow toggle. Ignored for `decoration = "none"`. `None`
    /// means inherit `[decorations] shadow`.
    pub shadow: Option<bool>,
    /// `Some(false)` keeps the window out of every picture the compositor hands
    /// out.
    pub capture: Option<bool>,
    /// Output name (e.g. `"DP-1"`) this window should fullscreen onto. Overrides
    /// the client-requested output; `None` defers to the client's request, then
    /// the active output.
    pub output: Option<String>,
}

impl WindowRule {
    /// Returns true if this rule matches all of the supplied window identifiers.
    /// Fields that are `None` are treated as wildcards (match anything).
    pub fn matches(&self, app_id: &str, title: &str) -> bool {
        let app_ok = self.app_id.as_ref().is_none_or(|p| p.matches(app_id));
        let ttl_ok = self.title.as_ref().is_none_or(|p| p.matches(title));
        app_ok && ttl_ok
    }

    /// True if at least one match criterion is set (rules with no criteria are rejected).
    pub fn has_criteria(&self) -> bool {
        self.app_id.is_some() || self.title.is_some()
    }
}

/// Runtime rule state stored in a surface's data_map after matching.
/// Built by merging ALL matching `WindowRule`s in config order
/// ([`AppliedWindowRule::merge_from`]).
#[derive(Clone, Debug, Default)]
pub struct AppliedWindowRule {
    pub fullscreen: Option<bool>,
    pub focus_on_open: Option<bool>,
    pub focus_on_request: Option<bool>,
    pub snap: Option<bool>,
    pub resize_on_border: Option<bool>,
    pub widget: Option<WidgetKind>,
    pub pinned_to_screen: PinnedToScreen,
    pub suspend_on_close: Option<bool>,
    pub restore_windows: Option<RestoreWindows>,
    pub preserve_aspect_ratio: bool,
    pub decoration: Option<DecorationMode>,
    /// `None` leaves it to `[decorations] blur`, also in the default rule that
    /// `msg opacity` and `toggle-decoration` store on a window without one.
    pub blur: Option<bool>,
    pub opacity: Option<f64>,
    pub confine_pointer: ConfinePointer,
    pub scroll_factor: Option<f64>,
    pub pass_keys: PassKeys,
    pub pass_mouse: PassMouse,
    /// Explicit window position requested by the matching rule(s).
    pub position: Option<(i64, i64)>,
    /// Explicit window size requested by the matching rule(s).
    pub size: Option<(i32, i32)>,
    pub border_width: Option<i32>,
    pub border_color: Option<[u8; 4]>,
    pub border_color_focused: Option<[u8; 4]>,
    pub corner_radius: Option<i32>,
    pub shadow: Option<bool>,
    pub capture: Option<bool>,
    pub output: Option<String>,
    /// Runtime only: set while `toggle-decoration` has the window away from the
    /// mode it opened with.
    pub opened_decoration: Option<OpenedDecoration>,
}

/// What a window had before `toggle-decoration` first switched it, so
/// switching back can restore it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedDecoration {
    /// The mode it was shown in.
    pub mode: DecorationMode,
    /// Its own `decoration` value; `None` when no rule set one.
    pub rule: Option<DecorationMode>,
}

impl AppliedWindowRule {
    /// Overlay `rule`'s effects on top of `self`: every key it sets wins, but the
    /// lists of `pass_keys` / `pass_mouse` are added (see `PassList::merge_from`).
    pub fn merge_from(&mut self, rule: &WindowRule) {
        let WindowRule {
            app_id: _,
            title: _,
            position,
            size,
            fullscreen,
            focus_on_open,
            focus_on_request,
            snap,
            resize_on_border,
            widget,
            pinned_to_screen,
            suspend_on_close,
            restore_windows,
            preserve_aspect_ratio,
            decoration,
            blur,
            opacity,
            confine_pointer,
            scroll_factor,
            pass_keys,
            pass_mouse,
            border_width,
            border_color,
            border_color_focused,
            corner_radius,
            shadow,
            capture,
            output,
        } = rule;
        if let Some(w) = widget {
            self.widget = Some(*w);
        }
        if let Some(pin) = pinned_to_screen {
            self.pinned_to_screen = *pin;
        }
        if let Some(soc) = suspend_on_close {
            self.suspend_on_close = Some(*soc);
        }
        if let Some(rw) = restore_windows {
            self.restore_windows = Some(*rw);
        }
        if let Some(par) = preserve_aspect_ratio {
            self.preserve_aspect_ratio = *par;
        }
        if let Some(f) = focus_on_open {
            self.focus_on_open = Some(*f);
        }
        if let Some(f) = focus_on_request {
            self.focus_on_request = Some(*f);
        }
        if let Some(s) = snap {
            self.snap = Some(*s);
        }
        if let Some(r) = resize_on_border {
            self.resize_on_border = Some(*r);
        }
        if let Some(b) = blur {
            self.blur = Some(*b);
        }
        if let Some(confine) = confine_pointer {
            self.confine_pointer = *confine;
        }
        if let Some(factor) = scroll_factor {
            self.scroll_factor = Some(*factor);
        }
        if let Some(pk) = pass_keys {
            self.pass_keys.merge_from(pk);
        }
        if let Some(pm) = pass_mouse {
            self.pass_mouse.merge_from(pm);
        }
        if decoration.is_some() {
            self.decoration = decoration.clone();
        }
        if let Some(op) = opacity {
            self.opacity = Some(*op);
        }
        if let Some(pos) = position {
            self.position = Some(*pos);
        }
        if let Some(sz) = size {
            self.size = Some(*sz);
        }
        if let Some(fs) = fullscreen {
            self.fullscreen = Some(*fs);
        }
        if let Some(bw) = border_width {
            self.border_width = Some(*bw);
        }
        if let Some(bc) = border_color {
            self.border_color = Some(*bc);
        }
        if let Some(bcf) = border_color_focused {
            self.border_color_focused = Some(*bcf);
        }
        if let Some(cr) = corner_radius {
            self.corner_radius = Some(*cr);
        }
        if let Some(sh) = shadow {
            self.shadow = Some(*sh);
        }
        if let Some(c) = capture {
            self.capture = Some(*c);
        }
        if output.is_some() {
            self.output = output.clone();
        }
    }

    pub fn is_widget(&self) -> bool {
        matches!(self.widget, Some(WidgetKind::Fixed | WidgetKind::Movable))
    }

    /// True for a widget the user may not reposition or resize by hand — drags,
    /// gestures, resize borders and keyboard nudges all decline it.
    pub fn widget_is_immovable(&self) -> bool {
        self.widget == Some(WidgetKind::Fixed)
    }

    pub fn takes_part_in_snapping(&self) -> bool {
        self.snap != Some(false)
    }

    pub fn hidden_from_captures(&self) -> bool {
        self.capture == Some(false)
    }
}

impl From<&WindowRule> for AppliedWindowRule {
    fn from(rule: &WindowRule) -> Self {
        let mut applied = Self::default();
        applied.merge_from(rule);
        applied
    }
}

/// Parsed layer rule from config.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerRule {
    pub namespace: Pattern,
    /// Puts the surface at a canvas point (its middle, Y-up). Apart from
    /// `applied`, because each surface of a namespace takes its own.
    pub position: Option<(i64, i64)>,
    pub applied: AppliedLayerRule,
}

impl LayerRule {
    pub fn matches(&self, namespace: &str) -> bool {
        self.namespace.matches(namespace)
    }
}

/// What the layer rules set for one surface; `None` is not set. Nothing here
/// falls back to `[decorations]` but the color of a border.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppliedLayerRule {
    /// Stacking order among the surfaces of one wlr-layer, 0 if not set: the
    /// protocol has no z-index within a layer. Higher stacks on top.
    pub layer_order: Option<i32>,
    pub opacity: Option<f64>,
    pub blur: Option<bool>,
    pub border_width: Option<i32>,
    pub border_color: Option<[u8; 4]>,
    pub corner_radius: Option<i32>,
    pub shadow: Option<bool>,
    pub capture: Option<bool>,
    /// `Some(true)` is `"transparent"`: input goes through where nothing is drawn.
    pub click_through: Option<bool>,
}

impl AppliedLayerRule {
    /// Overlay a later rule: every key it sets wins.
    pub fn merge_from(&mut self, later: &AppliedLayerRule) {
        *self = AppliedLayerRule {
            layer_order: later.layer_order.or(self.layer_order),
            opacity: later.opacity.or(self.opacity),
            blur: later.blur.or(self.blur),
            border_width: later.border_width.or(self.border_width),
            border_color: later.border_color.or(self.border_color),
            corner_radius: later.corner_radius.or(self.corner_radius),
            shadow: later.shadow.or(self.shadow),
            capture: later.capture.or(self.capture),
            click_through: later.click_through.or(self.click_through),
        };
    }

    pub fn hidden_from_captures(&self) -> bool {
        self.capture == Some(false)
    }
}

/// Resolve the effective decoration mode for a window: rule-specified mode wins;
/// otherwise fall back to the global `default_mode` from `[decorations]`.
/// Accepts the decoration field directly (works with both `WindowRule` and
/// `AppliedWindowRule`).
pub fn effective_decoration_mode<'a>(
    rule_decoration: Option<&'a DecorationMode>,
    default_mode: &'a DecorationMode,
) -> &'a DecorationMode {
    rule_decoration.unwrap_or(default_mode)
}

/// Which GPU composites frames on the udev backend.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RenderGpu {
    /// The first GPU with a connected display, the system's boot GPU first.
    #[default]
    Auto,
    Integrated,
    Discrete,
    /// A DRM node path such as `/dev/dri/card1`.
    Path(String),
}

/// Which GPUs' monitors the udev backend drives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuScope {
    /// Every GPU with a connected monitor; secondary GPUs scan out frames
    /// composited on the render GPU.
    #[default]
    All,
    /// Only the render GPU. Other GPUs are never opened, so an idle discrete
    /// GPU stays fully powered down (its monitors stay dark).
    RenderOnly,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct BackendConfig {
    pub render_gpu: RenderGpu,
    pub gpus: GpuScope,
    pub wait_for_frame_completion: bool,
    pub disable_direct_scanout: bool,
    pub disable_explicit_sync: bool,
    pub disable_hardware_cursor: bool,
    /// Max frames per second delivered to continuous screen-capture clients
    /// (screen recorders / casts). 0 = unlimited. Caps the extra full-scene
    /// re-composite a capture forces, which otherwise rides the compositor's
    /// render rate and competes with a fullscreen client behind it.
    pub max_capture_fps: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EffectsConfig {
    pub blur_radius: u32,
    pub blur_strength: f64,
    /// Refresh rate of the shared animated-background blur; `0` disables the
    /// live refresh (the frost freezes over an animated wallpaper). Animated
    /// wallpapers evolve slowly; re-blurring at a fraction of the output
    /// rate looks continuous through frosted glass at a fraction of the cost.
    pub animate_blur_fps: u32,
    /// Base lerp factor for window open/close/move/resize animations
    /// (frame-rate independent), in (0, 1]. Lower = smoother; 1 = instant.
    pub animation_speed: f64,
    /// Open/close scale amplitude: windows grow in from this scale and shrink
    /// out to it, in (0, 1]. 1 = pure fade, no scaling.
    pub animation_scale: f64,
}

impl Default for EffectsConfig {
    fn default() -> Self {
        Self {
            blur_radius: 5,
            blur_strength: 1.5,
            animate_blur_fps: 20,
            animation_speed: 0.5,
            animation_scale: 0.95,
        }
    }
}

/// Read the applied window rule from a surface's data_map (if any).
pub fn applied_rule(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> Option<AppliedWindowRule> {
    smithay::wayland::compositor::with_states(surface, |states| {
        states
            .data_map
            .get::<std::sync::Mutex<AppliedWindowRule>>()
            .and_then(|m| m.lock().ok())
            .map(|guard| guard.clone())
    })
}

/// Server-side decoration configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct DecorationConfig {
    pub bg_color: [u8; 4],
    pub fg_color: [u8; 4],
    pub corner_radius: i32,
    /// Default decoration mode for windows without a matching rule.
    pub default_mode: DecorationMode,
    /// Border width in pixels. `0` disables the border. Applies to `client`,
    /// `server`, and `minimal` modes; `none` always renders without a border.
    pub border_width: i32,
    pub border_color: [u8; 4],
    pub border_color_focused: [u8; 4],
    /// Opacity for unfocused windows that carry no `opacity` of their own.
    pub opacity: f64,
    /// Opacity for the focused window when it carries no `opacity` of its own.
    pub opacity_focused: f64,
    /// Global backdrop-frost toggle for windows whose rules never set `blur`.
    pub blur: bool,
    /// Global drop-shadow toggle. Per-window `shadow` rules override this.
    pub shadow: bool,
    /// SSD title bar height in logical pixels.
    pub title_bar_height: i32,
    /// Font family for the SSD title text (resolved via fontconfig).
    pub font: String,
    /// Title text size in points (96 dpi reference, like GTK/pango).
    pub font_size: u32,
    pub font_weight: FontWeight,
    pub title_align: TitleAlign,
}

impl Default for DecorationConfig {
    fn default() -> Self {
        Self {
            bg_color: [0xFF, 0xFF, 0xFF, 0xFF],
            fg_color: [0x33, 0x33, 0x33, 0xFF],
            corner_radius: 10,
            default_mode: DecorationMode::Client,
            border_width: 0,
            border_color: [0x33, 0x33, 0x33, 0xFF],
            border_color_focused: [0x33, 0x33, 0x33, 0xFF],
            opacity: 1.0,
            opacity_focused: 1.0,
            blur: false,
            shadow: true,
            title_bar_height: 25,
            font: "Adwaita Sans".to_string(),
            font_size: 11,
            font_weight: FontWeight::Medium,
            title_align: TitleAlign::Center,
        }
    }
}

/// Effective border width for a window. `decoration = "none"` hard-vetoes the
/// border — use `minimal` if you want a borderless titlebar but still want to
/// opt into a per-window border. Otherwise per-window rule wins, then global.
pub fn effective_border_width(
    applied: Option<&AppliedWindowRule>,
    mode: &DecorationMode,
    decorations: &DecorationConfig,
) -> i32 {
    if matches!(mode, DecorationMode::None) {
        return 0;
    }
    if let Some(bw) = applied.and_then(|r| r.border_width) {
        return bw;
    }
    decorations.border_width
}

/// Effective border color: per-window rule wins, else fall back to global.
/// Mode-independent because color is only consulted when `border_width > 0`.
pub fn effective_border_color(
    applied: Option<&AppliedWindowRule>,
    decorations: &DecorationConfig,
) -> [u8; 4] {
    applied
        .and_then(|r| r.border_color)
        .unwrap_or(decorations.border_color)
}

/// Effective focused-border color: per-window rule wins, else fall back to global.
pub fn effective_border_color_focused(
    applied: Option<&AppliedWindowRule>,
    decorations: &DecorationConfig,
) -> [u8; 4] {
    applied
        .and_then(|r| r.border_color_focused)
        .unwrap_or(decorations.border_color_focused)
}

/// The opacity a window is drawn at. A rule or IPC-set `opacity` pins the
/// window at that value in both focus states; otherwise fullscreen windows and
/// widgets draw opaque and everything else takes the `[decorations]`
/// focus-dependent default.
pub fn effective_opacity(
    applied: Option<&AppliedWindowRule>,
    decorations: &DecorationConfig,
    is_focused: bool,
    is_fullscreen: bool,
) -> f64 {
    if let Some(pinned) = applied.and_then(|r| r.opacity) {
        return pinned;
    }
    if is_fullscreen || applied.is_some_and(|r| r.is_widget()) {
        return 1.0;
    }
    if is_focused {
        decorations.opacity_focused
    } else {
        decorations.opacity
    }
}

/// Whether a window's backdrop is frosted: its rules' `blur`, else the
/// `[decorations]` default — which never reaches a fullscreen window, where the
/// frost would cost the output its direct scan-out for a blur of the clear color.
pub fn effective_blur(
    applied: Option<&AppliedWindowRule>,
    decorations: &DecorationConfig,
    is_fullscreen: bool,
) -> bool {
    applied
        .and_then(|r| r.blur)
        .unwrap_or(decorations.blur && !is_fullscreen)
}

/// Effective corner radius for a window. `decoration = "none"` hard-vetoes
/// corner clipping (the client surface is passed through as-is). Otherwise
/// per-window rule wins, then global.
pub fn effective_corner_radius(
    applied: Option<&AppliedWindowRule>,
    mode: &DecorationMode,
    decorations: &DecorationConfig,
) -> i32 {
    if matches!(mode, DecorationMode::None) {
        return 0;
    }
    if let Some(cr) = applied.and_then(|r| r.corner_radius) {
        return cr;
    }
    decorations.corner_radius
}

/// Whether to render the compositor shadow for a window. `decoration = "none"`
/// hard-vetoes the shadow. Otherwise per-window rule wins, then global.
pub fn effective_shadow_enabled(
    applied: Option<&AppliedWindowRule>,
    mode: &DecorationMode,
    decorations: &DecorationConfig,
) -> bool {
    if matches!(mode, DecorationMode::None) {
        return false;
    }
    if let Some(s) = applied.and_then(|r| r.shadow) {
        return s;
    }
    decorations.shadow
}

impl DecorationConfig {
    pub const SHADOW_RADIUS: f32 = 14.0;
    pub const SHADOW_COLOR: [u8; 4] = [0x00, 0x00, 0x00, 0x66];
    pub const RESIZE_BORDER_WIDTH: i32 = 8;
}

/// Settings for a line: other monitors' viewports, or the canvas's border.
#[derive(Clone, Debug, PartialEq)]
pub struct OutputOutlineSettings {
    pub color: [u8; 4],
    pub thickness: i32,
    pub opacity: f64,
}

impl Default for OutputOutlineSettings {
    fn default() -> Self {
        Self {
            color: [0x77, 0x76, 0x7B, 0xFF],
            thickness: 1,
            opacity: 1.0,
        }
    }
}

/// Per-output configuration from `[[outputs]]` config sections.
#[derive(Clone, Debug, PartialEq)]
pub struct OutputConfig {
    pub name: String,
    pub scale: Option<f64>,
    pub transform: Option<Transform>,
    pub position: OutputPosition,
    pub mode: OutputMode,
    pub hot_corners: HotCorners,
    /// `None` inherits the top-level `focus_placement`; `Some(Center)` means
    /// this monitor centers despite a non-center global.
    pub focus_placement: Option<FocusPlacement>,
    /// `None` inherits `[snap] outer_gap`.
    pub outer_gap: Option<f64>,
}

/// Which corner of the screen to bind a hot-corner action to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HotCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl HotCorner {
    /// True when `(x, y)` in output-local screen coords is within `threshold`
    /// pixels of this corner.
    pub fn contains(&self, x: f64, y: f64, out_w: f64, out_h: f64, threshold: f64) -> bool {
        let on_left = x < threshold;
        let on_right = x > out_w - threshold;
        let on_top = y < threshold;
        let on_bottom = y > out_h - threshold;
        match self {
            Self::TopLeft => on_left && on_top,
            Self::TopRight => on_right && on_top,
            Self::BottomLeft => on_left && on_bottom,
            Self::BottomRight => on_right && on_bottom,
        }
    }
}

/// Per-output hot-corner bindings. Empty map = no corners configured.
#[derive(Clone, Debug, PartialEq)]
pub struct HotCorners {
    /// Action to fire when the cursor enters this corner. `None` disables the corner.
    pub bindings: HashMap<HotCorner, Action>,
    /// Activation zone size in logical pixels. Defaults to 4.
    pub threshold: f64,
    pub disable_when_fullscreen: bool,
    pub disable_while_dragging: bool,
}

impl Default for HotCorners {
    fn default() -> Self {
        Self {
            bindings: HashMap::new(),
            threshold: Self::DEFAULT_THRESHOLD,
            disable_when_fullscreen: true,
            disable_while_dragging: true,
        }
    }
}

impl HotCorners {
    /// Default activation zone size in logical pixels. Tuned for trackpad
    /// precision: small enough not to eat normal cursor travel, large enough
    /// to catch a deliberate flick to a corner.
    pub const DEFAULT_THRESHOLD: f64 = 4.0;
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum OutputPosition {
    #[default]
    Auto,
    Fixed(i32, i32),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum OutputMode {
    #[default]
    Preferred,
    /// WxH — pick highest refresh rate.
    Size(i32, i32),
    /// WxH@Hz — approximate match (DRM reports millihertz).
    SizeRefresh(i32, i32, u32),
    /// Highest resolution (w*h), then highest refresh.
    Max,
}

/// Built-in dot grid shader — used when no background source is configured.
pub const DEFAULT_SHADER: &str = include_str!("../shaders/dot_grid.glsl");

/// Background source. The three image-bearing variants are intentionally
/// orthogonal to "animated vs not" — animation is detected from the shader
/// source (`u_time`) or, in future, from file extensions for tile/wallpaper.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum BackgroundKind {
    /// Procedural GLSL fullscreen shader. `texture` is an optional image the
    /// shader samples via the built-in `tex` sampler (single-texture support).
    Shader {
        path: String,
        texture: Option<String>,
    },
    /// Texture tiled across canvas via `tile_bg.glsl` (scrolls with camera).
    Tile(String),
    /// Single image filling the viewport (fixed; does not scroll/zoom).
    Wallpaper(String),
    /// No built-in background — render nothing so a wlr-layer-shell Background
    /// surface (swaybg, mpvpaper, …) or the clear color is the wallpaper.
    None,
    /// Built-in dot grid shader.
    #[default]
    Default,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackgroundConfig {
    pub kind: BackgroundKind,
    /// Mirror-fold a `Tile` image so non-seamless edges meet a reflection,
    /// hiding tile seams. No-op for non-tile backgrounds.
    pub mirror_tile: bool,
    /// Bake a static `u_camera`-only shader to chunked GPU textures and pan
    /// those, instead of recomputing the fragment shader every frame. No-op for
    /// non-shader backgrounds and for shaders using `u_time`/`u_zoom`.
    pub cache_shader: bool,
    /// Honor a shader background's output alpha so transparent pixels reveal
    /// whatever sits below (e.g. a wlr-layer-shell Background surface). Drops
    /// the fullscreen-opaque fast path and forces shaders onto the live render
    /// path, so `cache_shader` has no effect while this is on. No-op for image
    /// backgrounds, which detect transparency from the image's own alpha.
    pub transparent_shader: bool,
    /// Memory ceiling (MB) for the background chunk cache — covers both the
    /// shader-bake cache (`cache_shader`) and gigapixel-TIFF wallpapers. The
    /// cache LRU-evicts to stay under this; lower it on low-memory machines.
    pub cache_budget_mb: u32,
    /// Frame-rate cap for animated (`u_time`) background shaders. 0 = every
    /// output frame (default). Slow-moving shaders look identical well below
    /// the refresh rate, and between animation ticks the compositor reuses the
    /// composited result instead of re-evaluating the shader.
    pub animate_fps: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_during_fullscreen_allowlist() {
        assert!(Action::ToggleFullscreen.runs_during_fullscreen());
        assert!(Action::Spawn("foo".into()).runs_during_fullscreen());
        assert!(Action::ReloadConfig.runs_during_fullscreen());
        assert!(Action::SwitchLayout(LayoutSwitch::Next).runs_during_fullscreen());
        assert!(Action::ToggleCursorPan.runs_during_fullscreen());
        assert!(Action::SetTrackpad(TrackpadState::Toggle).runs_during_fullscreen());
        assert!(Action::SendToOutput(Direction::Right).runs_during_fullscreen());
        assert!(Action::SendCursorToOutput(Direction::Right).runs_during_fullscreen());
        assert!(Action::ToggleDecoration(DecorationMode::None).runs_during_fullscreen());
        assert!(!Action::CloseWindow.runs_during_fullscreen());
        assert!(!Action::ZoomIn.runs_during_fullscreen());
        assert!(!Action::CenterNearest(Direction::Up).runs_during_fullscreen());
        assert!(!Action::FocusNearest(Direction::Up).runs_during_fullscreen());
    }

    #[test]
    fn action_ends_fullscreen() {
        // ends it via its own handler despite being allowlisted
        assert!(Action::ToggleFullscreen.ends_fullscreen());
        assert!(!Action::Spawn("foo".into()).ends_fullscreen());
        assert!(!Action::ToggleDecoration(DecorationMode::Minimal).ends_fullscreen());
        assert!(Action::CloseWindow.ends_fullscreen());
    }

    #[test]
    fn threshold_action_ends_fullscreen() {
        assert!(ThresholdAction::CenterNearest.ends_fullscreen());
        assert!(ThresholdAction::FocusNearest.ends_fullscreen());
        assert!(!ThresholdAction::Fixed(Action::Spawn("foo".into())).ends_fullscreen());
        assert!(ThresholdAction::Fixed(Action::CloseWindow).ends_fullscreen());
    }

    #[test]
    fn all_held_requires_mod3_bit_too() {
        let mod3 = Modifiers {
            mod3: true,
            ..Modifiers::EMPTY
        };
        assert!(!mod3.all_held(&ModifiersState::default()));
        assert!(mod3.all_held(&ModifiersState {
            iso_level5_shift: true,
            ..Default::default()
        }));
    }

    #[test]
    fn focus_placement_default_is_center() {
        assert_eq!(FocusPlacement::default(), FocusPlacement::Center);
    }

    #[test]
    fn focus_placement_pull_all_variants() {
        let cases = [
            (FocusPlacement::Center, (0, 0)),
            (FocusPlacement::Top, (0, -1)),
            (FocusPlacement::Bottom, (0, 1)),
            (FocusPlacement::Left, (-1, 0)),
            (FocusPlacement::Right, (1, 0)),
            (FocusPlacement::TopLeft, (-1, -1)),
            (FocusPlacement::TopRight, (1, -1)),
            (FocusPlacement::BottomLeft, (-1, 1)),
            (FocusPlacement::BottomRight, (1, 1)),
        ];
        for (placement, expected) in cases {
            assert_eq!(placement.pull(), expected, "placement: {placement:?}");
        }
    }

    #[test]
    fn union_combines_mod3_bit() {
        let a = Modifiers {
            mod3: true,
            ..Modifiers::EMPTY
        };
        let b = Modifiers {
            shift: true,
            ..Modifiers::EMPTY
        };
        assert_eq!(
            a.union(&b),
            Modifiers {
                mod3: true,
                shift: true,
                ..Modifiers::EMPTY
            }
        );
    }
}
