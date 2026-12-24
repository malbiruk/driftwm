//! A synthetic [`InputBackend`] so scenarios can drive input through the real
//! [`DriftWm::process_input_event`](crate::state::DriftWm::process_input_event)
//! rather than the sub-handlers it dispatches to. Every sub-handler is generic
//! over the backend, so reaching one from a test needs an `InputBackend` impl
//! either way; entering at the top costs nothing extra and lets what runs ahead
//! of the dispatch match — idle-notify, DPMS wake, lock routing, tap taint —
//! run as well. Nothing asserts on those paths; they are exercised, not covered.
//!
//! Only the event types a scenario actually drives are real here; the rest are
//! smithay's uninhabited `UnusedEvent`, which implements every event trait, so
//! an unbuilt event type costs nothing. Add one when a scenario needs it.

use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use driftwm::canvas::{CanvasPos, canvas_to_screen};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisRelativeDirection, AxisSource, ButtonState, Device,
    DeviceCapability, Event, GestureBeginEvent, GestureEndEvent, GestureHoldBeginEvent,
    GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
    GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, InputBackend,
    InputEvent, InputTime, KeyState, KeyboardKeyEvent, Keycode, PointerAxisEvent,
    PointerButtonEvent, PointerMotionAbsoluteEvent, PointerMotionEvent, ProximityState,
    TabletToolAxisEvent, TabletToolButtonEvent, TabletToolCapabilities, TabletToolDescriptor,
    TabletToolEvent, TabletToolProximityEvent, TabletToolTipEvent, TabletToolTipState,
    TabletToolType, TouchCancelEvent, TouchDownEvent, TouchEvent, TouchMotionEvent, TouchSlot,
    TouchUpEvent, UnusedEvent,
};
use smithay::utils::{Logical, Point};

use super::Fixture;

pub struct FakeInput;

/// Timestamps in milliseconds. Real backends hand out increasing times and the
/// middle-click buffer stores a press/release pair, so give every event its own
/// tick rather than a constant.
///
/// The counter is process-wide and never reset, so the gap between two events a
/// scenario issues back to back is not bounded — other tests running in parallel
/// advance it in between. Anything reading a *difference* that has a threshold
/// on it, the velocity tracker's `VELOCITY_WINDOW_MS` above all, must pin its
/// own timestamps instead (see [`pointer_relative_motion_at`]).
fn next_time() -> u32 {
    static CLOCK: AtomicU32 = AtomicU32::new(1);
    CLOCK.fetch_add(1, Ordering::Relaxed)
}

/// A synthetic input device. The capability set is per-device because paths like
/// the 3-finger-tap middle-click buffer branch on
/// [`DeviceCapability::Gesture`], and only a fake can hold both answers.
#[derive(Clone, PartialEq, Eq)]
pub struct FakeDevice {
    name: String,
    capabilities: Vec<DeviceCapability>,
}

impl FakeDevice {
    fn new(name: &str, capabilities: &[DeviceCapability]) -> Self {
        Self {
            name: name.to_string(),
            capabilities: capabilities.to_vec(),
        }
    }

    /// A plain mouse — no gesture capability, so nothing may delay its clicks.
    pub fn mouse() -> Self {
        Self::new("fake-mouse", &[DeviceCapability::Pointer])
    }

    /// A touchpad — libinput reports `Gesture` alongside `Pointer` on one, which
    /// is what gates the buffering of a 3-finger tap's middle click.
    pub fn touchpad() -> Self {
        Self::new(
            "fake-touchpad",
            &[DeviceCapability::Pointer, DeviceCapability::Gesture],
        )
    }

    pub fn touchscreen() -> Self {
        Self::touchscreen_named("fake-touchscreen")
    }

    /// A touchscreen under a chosen name: device-name routing
    /// (`[[input.touch.devices]]`) needs touchscreens that differ by name.
    pub fn touchscreen_named(name: &str) -> Self {
        Self::new(name, &[DeviceCapability::Touch])
    }

    pub fn keyboard() -> Self {
        Self::new("fake-keyboard", &[DeviceCapability::Keyboard])
    }

    /// A graphics tablet. `TabletTool` is the capability `on_device_added`
    /// gates registration on, so a device without it never reaches the seat.
    pub fn tablet() -> Self {
        Self::new("fake-tablet", &[DeviceCapability::TabletTool])
    }
}

// `Device` requires `Hash`; the id is a device's identity, and here that is the
// name, which each constructor pairs with one fixed capability set.
impl Hash for FakeDevice {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl Device for FakeDevice {
    fn id(&self) -> String {
        self.name.clone()
    }

    fn name(&self) -> String {
        self.name.clone()
    }

    fn has_capability(&self, capability: DeviceCapability) -> bool {
        self.capabilities.contains(&capability)
    }

    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }

    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

/// The `Event` half is the same two fields on every fake event, so it is
/// written once — above all the conversion of the fakes' milliseconds into
/// smithay's `InputTime`.
macro_rules! impl_event {
    ($($ty:ty),+ $(,)?) => {$(
        impl Event<FakeInput> for $ty {
            fn time(&self) -> InputTime {
                InputTime::from_millis(self.time)
            }

            fn device(&self) -> FakeDevice {
                self.device.clone()
            }
        }
    )+};
}

/// smithay documents `x`/`y` as raw device space and the `_transformed` pair as
/// that range mapped into an output of the given size; its libinput backend
/// scales the device range onto it, its winit backend multiplies out a 0..1
/// fraction. The fake's raw space *is* the output's logical space, so all four
/// answer the same and the size argument is redundant — `assert_on_viewport`
/// holds scenarios to positions where that identity is honest. Only
/// `position_transformed` is read today (`input/mod.rs`, `input/touch.rs`).
macro_rules! impl_absolute_position {
    ($($ty:ty),+ $(,)?) => {$(
        impl AbsolutePositionEvent<FakeInput> for $ty {
            fn x(&self) -> f64 {
                self.screen.x
            }

            fn y(&self) -> f64 {
                self.screen.y
            }

            fn x_transformed(&self, _width: i32) -> f64 {
                self.screen.x
            }

            fn y_transformed(&self, _height: i32) -> f64 {
                self.screen.y
            }
        }
    )+};
}

/// A key changing state. `keycode` is the evdev `KEY_*` code, the space real
/// backends report in.
pub struct FakeKeyEvent {
    device: FakeDevice,
    keycode: u32,
    state: KeyState,
    time: u32,
}

impl KeyboardKeyEvent<FakeInput> for FakeKeyEvent {
    fn key_code(&self) -> Keycode {
        // The evdev→xkb offset both real backends apply.
        (self.keycode + 8).into()
    }

    fn state(&self) -> KeyState {
        self.state
    }

    // Seat-wide count of held keys; nothing on the keyboard path reads it.
    fn count(&self) -> u32 {
        1
    }
}

pub struct FakeButtonEvent {
    device: FakeDevice,
    button: u32,
    state: ButtonState,
    time: u32,
}

impl PointerButtonEvent<FakeInput> for FakeButtonEvent {
    fn button_code(&self) -> u32 {
        self.button
    }

    fn state(&self) -> ButtonState {
        self.state
    }
}

/// Absolute pointer motion. `screen` is already in the output's logical space.
pub struct FakeAbsoluteEvent {
    device: FakeDevice,
    screen: Point<f64, Logical>,
    time: u32,
}

impl PointerMotionAbsoluteEvent<FakeInput> for FakeAbsoluteEvent {}

/// Relative pointer motion, e.g. from a mouse. `delta` is screen-pixel
/// movement; accelerated and unaccelerated are the same value here, since
/// nothing under test reads the unaccelerated pair.
pub struct FakeRelativeEvent {
    device: FakeDevice,
    delta: Point<f64, Logical>,
    time: u32,
}

impl PointerMotionEvent<FakeInput> for FakeRelativeEvent {
    fn delta_x(&self) -> f64 {
        self.delta.x
    }

    fn delta_y(&self) -> f64 {
        self.delta.y
    }

    fn delta_x_unaccel(&self) -> f64 {
        self.delta.x
    }

    fn delta_y_unaccel(&self) -> f64 {
        self.delta.y
    }
}

/// A scroll. `amount` is the pixel distance libinput reports; `v120` is the
/// discrete fraction a wheel reports alongside it, and is `None` for a trackpad,
/// which has no notches.
pub struct FakeAxisEvent {
    device: FakeDevice,
    source: AxisSource,
    /// Per axis, horizontal first. `None` is an axis the event did not carry
    /// at all, which libinput distinguishes from a delta of zero — and so does
    /// the liftoff cap, which counts each axis's samples separately.
    amount: (Option<f64>, Option<f64>),
    v120: (Option<f64>, Option<f64>),
    time: u32,
}

impl PointerAxisEvent<FakeInput> for FakeAxisEvent {
    fn amount(&self, axis: Axis) -> Option<f64> {
        match axis {
            Axis::Horizontal => self.amount.0,
            _ => self.amount.1,
        }
    }

    fn amount_v120(&self, axis: Axis) -> Option<f64> {
        match axis {
            Axis::Horizontal => self.v120.0,
            _ => self.v120.1,
        }
    }

    fn source(&self) -> AxisSource {
        self.source
    }

    fn relative_direction(&self, _axis: Axis) -> AxisRelativeDirection {
        AxisRelativeDirection::Identical
    }
}

/// A finger landing, in the same screen-space convention as
/// [`FakeAbsoluteEvent`].
pub struct FakeTouchDownEvent {
    device: FakeDevice,
    screen: Point<f64, Logical>,
    slot: TouchSlot,
    time: u32,
}

impl TouchEvent<FakeInput> for FakeTouchDownEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl TouchDownEvent<FakeInput> for FakeTouchDownEvent {}

/// A finger already down moving, in the same screen-space convention as
/// [`FakeAbsoluteEvent`].
pub struct FakeTouchMotionEvent {
    device: FakeDevice,
    screen: Point<f64, Logical>,
    slot: TouchSlot,
    time: u32,
}

impl TouchEvent<FakeInput> for FakeTouchMotionEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl TouchMotionEvent<FakeInput> for FakeTouchMotionEvent {}

/// A finger lifting. A real touch-up reports only its slot — where the finger
/// was is the sequence's business, not the event's.
pub struct FakeTouchUpEvent {
    device: FakeDevice,
    slot: TouchSlot,
    time: u32,
}

impl TouchEvent<FakeInput> for FakeTouchUpEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl TouchUpEvent<FakeInput> for FakeTouchUpEvent {}

/// A hardware-level touch cancel for one finger, e.g. a palm libinput stops
/// tracking. `on_touch_cancel` releases the seat slot of the finger it names,
/// then still ends the whole sequence through
/// [`DriftWm::cancel_touch_sequence`](crate::state::DriftWm::cancel_touch_sequence).
pub struct FakeTouchCancelEvent {
    device: FakeDevice,
    slot: TouchSlot,
    time: u32,
}

impl TouchEvent<FakeInput> for FakeTouchCancelEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl TouchCancelEvent<FakeInput> for FakeTouchCancelEvent {}

pub struct FakeSwipeBeginEvent {
    device: FakeDevice,
    fingers: u32,
    time: u32,
}

impl GestureBeginEvent<FakeInput> for FakeSwipeBeginEvent {
    fn fingers(&self) -> u32 {
        self.fingers
    }
}

impl GestureSwipeBeginEvent<FakeInput> for FakeSwipeBeginEvent {}

/// The fingers' travel since the last update, in the physical direction they
/// moved — libinput applies no natural-scroll inversion to gestures.
pub struct FakeSwipeUpdateEvent {
    device: FakeDevice,
    delta: Point<f64, Logical>,
    time: u32,
}

impl GestureSwipeUpdateEvent<FakeInput> for FakeSwipeUpdateEvent {
    fn delta_x(&self) -> f64 {
        self.delta.x
    }

    fn delta_y(&self) -> f64 {
        self.delta.y
    }
}

pub struct FakeSwipeEndEvent {
    device: FakeDevice,
    cancelled: bool,
    time: u32,
}

impl GestureEndEvent<FakeInput> for FakeSwipeEndEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
}

impl GestureSwipeEndEvent<FakeInput> for FakeSwipeEndEvent {}

pub struct FakePinchBeginEvent {
    device: FakeDevice,
    fingers: u32,
    time: u32,
}

impl GestureBeginEvent<FakeInput> for FakePinchBeginEvent {
    fn fingers(&self) -> u32 {
        self.fingers
    }
}

impl GesturePinchBeginEvent<FakeInput> for FakePinchBeginEvent {}

/// `scale` is the fingers' spread against the begin, as libinput reports it:
/// absolute over the gesture, not a step from the last update.
pub struct FakePinchUpdateEvent {
    device: FakeDevice,
    scale: f64,
    time: u32,
}

impl GesturePinchUpdateEvent<FakeInput> for FakePinchUpdateEvent {
    fn delta_x(&self) -> f64 {
        0.0
    }

    fn delta_y(&self) -> f64 {
        0.0
    }

    fn scale(&self) -> f64 {
        self.scale
    }

    fn rotation(&self) -> f64 {
        0.0
    }
}

pub struct FakePinchEndEvent {
    device: FakeDevice,
    time: u32,
}

impl GestureEndEvent<FakeInput> for FakePinchEndEvent {
    fn cancelled(&self) -> bool {
        false
    }
}

impl GesturePinchEndEvent<FakeInput> for FakePinchEndEvent {}

pub struct FakeHoldBeginEvent {
    device: FakeDevice,
    fingers: u32,
    time: u32,
}

impl GestureBeginEvent<FakeInput> for FakeHoldBeginEvent {
    fn fingers(&self) -> u32 {
        self.fingers
    }
}

impl GestureHoldBeginEvent<FakeInput> for FakeHoldBeginEvent {}

pub struct FakeHoldEndEvent {
    device: FakeDevice,
    cancelled: bool,
    time: u32,
}

impl GestureEndEvent<FakeInput> for FakeHoldEndEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
}

impl GestureHoldEndEvent<FakeInput> for FakeHoldEndEvent {}

/// The tablet-tool axes a scenario chose to report. `None` means "unchanged"
/// and drives the `*_has_changed` half of [`TabletToolEvent`], so an unset axis
/// stays silent instead of reaching the client as a zero.
#[derive(Clone, Default)]
pub struct FakeTabletAxes {
    pub pressure: Option<f64>,
    pub distance: Option<f64>,
    pub tilt: Option<(f64, f64)>,
    pub rotation: Option<f64>,
    pub slider: Option<f64>,
    pub wheel: Option<(f64, i32)>,
}

/// The pen every scenario uses. Capabilities are advertised to the client at
/// `add_tool` time, so a tool omitting one here cannot legally send that axis.
pub fn fake_tool() -> TabletToolDescriptor {
    TabletToolDescriptor {
        tool_type: TabletToolType::Pen,
        hardware_serial: 1,
        hardware_id_wacom: 1,
        capabilities: TabletToolCapabilities::PRESSURE
            | TabletToolCapabilities::DISTANCE
            | TabletToolCapabilities::TILT
            | TabletToolCapabilities::ROTATION
            | TabletToolCapabilities::SLIDER
            | TabletToolCapabilities::WHEEL,
    }
}

/// [`TabletToolEvent`]'s 18 methods are the same projection of
/// [`FakeTabletAxes`] on all four event types, so they are written once.
/// `delta_x`/`delta_y` stay zero: position comes from the
/// `AbsolutePositionEvent` half, and nothing on the compositor path reads them.
macro_rules! impl_tablet_tool_event {
    ($($ty:ty),+ $(,)?) => {$(
        impl TabletToolEvent<FakeInput> for $ty {
            fn tool(&self) -> TabletToolDescriptor {
                self.tool.clone()
            }

            fn delta_x(&self) -> f64 {
                0.0
            }

            fn delta_y(&self) -> f64 {
                0.0
            }

            fn distance(&self) -> f64 {
                self.axes.distance.unwrap_or(0.0)
            }

            fn distance_has_changed(&self) -> bool {
                self.axes.distance.is_some()
            }

            fn pressure(&self) -> f64 {
                self.axes.pressure.unwrap_or(0.0)
            }

            fn pressure_has_changed(&self) -> bool {
                self.axes.pressure.is_some()
            }

            fn slider_position(&self) -> f64 {
                self.axes.slider.unwrap_or(0.0)
            }

            fn slider_has_changed(&self) -> bool {
                self.axes.slider.is_some()
            }

            fn tilt_x(&self) -> f64 {
                self.axes.tilt.map_or(0.0, |(x, _)| x)
            }

            fn tilt_x_has_changed(&self) -> bool {
                self.axes.tilt.is_some()
            }

            fn tilt_y(&self) -> f64 {
                self.axes.tilt.map_or(0.0, |(_, y)| y)
            }

            fn tilt_y_has_changed(&self) -> bool {
                self.axes.tilt.is_some()
            }

            fn rotation(&self) -> f64 {
                self.axes.rotation.unwrap_or(0.0)
            }

            fn rotation_has_changed(&self) -> bool {
                self.axes.rotation.is_some()
            }

            fn wheel_delta(&self) -> f64 {
                self.axes.wheel.map_or(0.0, |(d, _)| d)
            }

            fn wheel_delta_discrete(&self) -> i32 {
                self.axes.wheel.map_or(0, |(_, d)| d)
            }

            fn wheel_has_changed(&self) -> bool {
                self.axes.wheel.is_some()
            }
        }
    )+};
}

/// A pen moving while in proximity, in the same screen-space convention as
/// [`FakeAbsoluteEvent`].
pub struct FakeTabletAxisEvent {
    device: FakeDevice,
    screen: Point<f64, Logical>,
    tool: TabletToolDescriptor,
    axes: FakeTabletAxes,
    time: u32,
}

impl TabletToolAxisEvent<FakeInput> for FakeTabletAxisEvent {}

pub struct FakeTabletProximityEvent {
    device: FakeDevice,
    screen: Point<f64, Logical>,
    tool: TabletToolDescriptor,
    axes: FakeTabletAxes,
    state: ProximityState,
    time: u32,
}

impl TabletToolProximityEvent<FakeInput> for FakeTabletProximityEvent {
    fn state(&self) -> ProximityState {
        self.state
    }
}

/// The tablet's analogue of a button press: `on_tablet_tool_tip` routes a tip
/// through the pointer as well.
pub struct FakeTabletTipEvent {
    device: FakeDevice,
    screen: Point<f64, Logical>,
    tool: TabletToolDescriptor,
    axes: FakeTabletAxes,
    tip_state: TabletToolTipState,
    time: u32,
}

impl TabletToolTipEvent<FakeInput> for FakeTabletTipEvent {
    fn tip_state(&self) -> TabletToolTipState {
        self.tip_state
    }
}

pub struct FakeTabletButtonEvent {
    device: FakeDevice,
    screen: Point<f64, Logical>,
    tool: TabletToolDescriptor,
    axes: FakeTabletAxes,
    button: u32,
    button_state: ButtonState,
    time: u32,
}

impl TabletToolButtonEvent<FakeInput> for FakeTabletButtonEvent {
    fn button(&self) -> u32 {
        self.button
    }

    // Seat-wide count of held tool buttons; nothing on the tablet path reads it.
    fn seat_button_count(&self) -> u32 {
        1
    }

    fn button_state(&self) -> ButtonState {
        self.button_state
    }
}

impl_tablet_tool_event!(
    FakeTabletAxisEvent,
    FakeTabletProximityEvent,
    FakeTabletTipEvent,
    FakeTabletButtonEvent,
);

impl_event!(
    FakeKeyEvent,
    FakeButtonEvent,
    FakeAbsoluteEvent,
    FakeRelativeEvent,
    FakeAxisEvent,
    FakeTouchDownEvent,
    FakeTouchMotionEvent,
    FakeTouchUpEvent,
    FakeTouchCancelEvent,
    FakeSwipeBeginEvent,
    FakeSwipeUpdateEvent,
    FakeSwipeEndEvent,
    FakePinchBeginEvent,
    FakePinchUpdateEvent,
    FakePinchEndEvent,
    FakeHoldBeginEvent,
    FakeHoldEndEvent,
    FakeTabletAxisEvent,
    FakeTabletProximityEvent,
    FakeTabletTipEvent,
    FakeTabletButtonEvent,
);
impl_absolute_position!(
    FakeAbsoluteEvent,
    FakeTouchDownEvent,
    FakeTouchMotionEvent,
    FakeTabletAxisEvent,
    FakeTabletProximityEvent,
    FakeTabletTipEvent,
    FakeTabletButtonEvent,
);

impl InputBackend for FakeInput {
    type Device = FakeDevice;
    type KeyboardKeyEvent = FakeKeyEvent;
    type PointerButtonEvent = FakeButtonEvent;
    type PointerMotionAbsoluteEvent = FakeAbsoluteEvent;
    type PointerMotionEvent = FakeRelativeEvent;
    type TouchDownEvent = FakeTouchDownEvent;
    type TouchUpEvent = FakeTouchUpEvent;
    type TouchCancelEvent = FakeTouchCancelEvent;
    type TouchMotionEvent = FakeTouchMotionEvent;
    type PointerAxisEvent = FakeAxisEvent;

    type GestureSwipeBeginEvent = FakeSwipeBeginEvent;
    type GestureSwipeUpdateEvent = FakeSwipeUpdateEvent;
    type GestureSwipeEndEvent = FakeSwipeEndEvent;
    type GesturePinchBeginEvent = FakePinchBeginEvent;
    type GesturePinchUpdateEvent = FakePinchUpdateEvent;
    type GesturePinchEndEvent = FakePinchEndEvent;
    type GestureHoldBeginEvent = FakeHoldBeginEvent;
    type GestureHoldEndEvent = FakeHoldEndEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = FakeTabletAxisEvent;
    type TabletToolProximityEvent = FakeTabletProximityEvent;
    type TabletToolTipEvent = FakeTabletTipEvent;
    type TabletToolButtonEvent = FakeTabletButtonEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}

/// smithay's libinput and winit backends both fold their device range into the
/// output's, so a position outside it is one no hardware could have reported and
/// the compositor is under no obligation to handle.
fn assert_on_viewport(f: &mut Fixture, screen: Point<f64, Logical>) {
    let size = f.state().get_viewport_size();
    debug_assert!(
        (0.0..=f64::from(size.w)).contains(&screen.x)
            && (0.0..=f64::from(size.h)).contains(&screen.y),
        "{screen:?} is off the {size:?} viewport — no device could report it"
    );
}

/// Where a physical device would have to report to land on canvas-space
/// `canvas`, given the active output's camera and zoom.
///
/// Touch resolves its output from the *device* instead
/// (`DriftWm::touch_output_for_device`), so with more than one output this can
/// answer for the wrong viewport: a multi-output touch scenario either keeps
/// the outputs' cameras and sizes identical or reports screen positions
/// directly ([`touch_down_screen_at`]). This is also the inverse of the mapping
/// under test, so it can only aim a scenario, never confirm the mapping —
/// `input_dispatch` has a scenario that checks that from hand-computed numbers.
pub fn screen_of(f: &mut Fixture, canvas: Point<f64, Logical>) -> Point<f64, Logical> {
    let camera = f.state().camera();
    let zoom = f.state().zoom();
    let screen = canvas_to_screen(CanvasPos(canvas), camera, zoom).0;
    assert_on_viewport(f, screen);
    screen
}

/// Report absolute motion at raw screen position `screen` — what a device
/// hands over, before any camera/zoom mapping.
pub fn pointer_to_screen(f: &mut Fixture, device: &FakeDevice, screen: Point<f64, Logical>) {
    assert_on_viewport(f, screen);
    f.state()
        .process_input_event::<FakeInput>(InputEvent::PointerMotionAbsolute {
            event: FakeAbsoluteEvent {
                device: device.clone(),
                screen,
                time: next_time(),
            },
        });
}

/// Move the pointer onto canvas-space `at`.
pub fn pointer_to(f: &mut Fixture, device: &FakeDevice, at: Point<f64, Logical>) {
    let screen = screen_of(f, at);
    pointer_to_screen(f, device, screen);
}

/// Report relative motion of `delta` — what a mouse hands over between the
/// last position and this one, unclamped and unmapped to any output.
pub fn pointer_relative_motion(f: &mut Fixture, device: &FakeDevice, delta: Point<f64, Logical>) {
    pointer_relative_motion_at(f, device, delta, next_time());
}

/// [`pointer_relative_motion`] with the timestamp pinned. `next_time` is a
/// process-global counter, so two "consecutive" motions can land arbitrarily far
/// apart once other tests run in parallel. Past the velocity tracker's window
/// that evicts the earlier sample and zeroes the launch velocity, which quietly
/// satisfies any assertion about momentum not being banked — so a test making
/// one has to control the spacing itself.
pub fn pointer_relative_motion_at(
    f: &mut Fixture,
    device: &FakeDevice,
    delta: Point<f64, Logical>,
    time_ms: u32,
) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::PointerMotion {
            event: FakeRelativeEvent {
                device: device.clone(),
                delta,
                time: time_ms,
            },
        });
}

fn key(f: &mut Fixture, keycode: u32, state: KeyState) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::Keyboard {
            event: FakeKeyEvent {
                device: FakeDevice::keyboard(),
                keycode,
                state,
                time: next_time(),
            },
        });
}

/// Press the key with evdev code `keycode` and hold it down.
pub fn key_press(f: &mut Fixture, keycode: u32) {
    key(f, keycode, KeyState::Pressed);
}

pub fn key_release(f: &mut Fixture, keycode: u32) {
    key(f, keycode, KeyState::Released);
}

/// evdev codes, the space [`key_press`] reports in.
pub const KEY_1: u32 = 2;
pub const KEY_2: u32 = 3;
pub const KEY_3: u32 = 4;
pub const KEY_4: u32 = 5;
pub const KEY_MINUS: u32 = 12;
pub const KEY_EQUAL: u32 = 13;
pub const KEY_TAB: u32 = 15;
pub const KEY_Q: u32 = 16;
pub const KEY_W: u32 = 17;
pub const KEY_ENTER: u32 = 28;
pub const KEY_LEFTCTRL: u32 = 29;
pub const KEY_A: u32 = 30;
pub const KEY_D: u32 = 32;
pub const KEY_L: u32 = 38;
pub const KEY_LEFTSHIFT: u32 = 42;
pub const KEY_X: u32 = 45;
pub const KEY_C: u32 = 46;
pub const KEY_M: u32 = 50;
pub const KEY_LEFTALT: u32 = 56;
pub const KEY_UP: u32 = 103;
pub const KEY_LEFT: u32 = 105;
pub const KEY_RIGHT: u32 = 106;
pub const KEY_DOWN: u32 = 108;
pub const KEY_LEFTMETA: u32 = 125;

/// Press `keys` in order and release them in reverse, as a hand plays a combo.
pub fn combo(f: &mut Fixture, keys: &[u32]) {
    for &key in keys {
        key_press(f, key);
    }
    for &key in keys.iter().rev() {
        key_release(f, key);
    }
}

/// The event a button change arrives as, for scenarios that classify an event
/// rather than dispatch one.
pub fn button_event(device: &FakeDevice, button: u32, state: ButtonState) -> InputEvent<FakeInput> {
    InputEvent::PointerButton {
        event: FakeButtonEvent {
            device: device.clone(),
            button,
            state,
            time: next_time(),
        },
    }
}

pub fn relative_motion_event(
    device: &FakeDevice,
    delta: Point<f64, Logical>,
) -> InputEvent<FakeInput> {
    InputEvent::PointerMotion {
        event: FakeRelativeEvent {
            device: device.clone(),
            delta,
            time: next_time(),
        },
    }
}

fn button(f: &mut Fixture, device: &FakeDevice, button: u32, state: ButtonState) {
    let event = button_event(device, button, state);
    f.state().process_input_event::<FakeInput>(event);
}

/// Press `button` wherever the pointer already is — a real button event carries
/// no position of its own.
pub fn press(f: &mut Fixture, device: &FakeDevice, button_code: u32) {
    button(f, device, button_code, ButtonState::Pressed);
}

pub fn release(f: &mut Fixture, device: &FakeDevice, button_code: u32) {
    button(f, device, button_code, ButtonState::Released);
}

/// A whole click on canvas-space `at`: move there, press, release. The motion
/// comes from the same device as the buttons, as it would on hardware.
pub fn click(f: &mut Fixture, device: &FakeDevice, at: Point<f64, Logical>, button_code: u32) {
    pointer_to(f, device, at);
    press(f, device, button_code);
    release(f, device, button_code);
}

fn axis(f: &mut Fixture, device: &FakeDevice, source: AxisSource, amount: f64, v120: Option<f64>) {
    axis_at(f, device, source, (None, Some(amount)), v120, next_time());
}

pub fn axis_at(
    f: &mut Fixture,
    device: &FakeDevice,
    source: AxisSource,
    amount: (Option<f64>, Option<f64>),
    v120: Option<f64>,
    time: u32,
) {
    axis_both_at(f, device, source, amount, (None, v120), time);
}

/// [`axis_at`] with the v120 fraction of each axis, horizontal first.
pub fn axis_both_at(
    f: &mut Fixture,
    device: &FakeDevice,
    source: AxisSource,
    amount: (Option<f64>, Option<f64>),
    v120: (Option<f64>, Option<f64>),
    time: u32,
) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::PointerAxis {
            event: FakeAxisEvent {
                device: device.clone(),
                source,
                amount,
                v120,
                time,
            },
        });
}

/// Turn the mouse wheel one notch toward the user, wherever the pointer already
/// is. libinput pairs the 15 px step with the v120 fraction that says how much
/// of a notch it was, and both are read on the scroll path.
pub fn wheel_notch_down(f: &mut Fixture, device: &FakeDevice) {
    axis(f, device, AxisSource::Wheel, 15.0, Some(120.0));
}

/// Drag two fingers down the trackpad, wherever the pointer already is. A finger
/// scroll is a pixel distance with no v120 alongside it — a trackpad has no
/// notches — and reaches a different trigger than the wheel above.
pub fn trackpad_scroll(f: &mut Fixture, device: &FakeDevice) {
    axis(f, device, AxisSource::Finger, 15.0, None);
}

/// A finger-scroll frame with each axis and the timestamp spelled out.
///
/// `None` for an axis is an event that did not carry it, the case the liftoff
/// cap counts separately — a sideways spike must not be measured against
/// frames that were purely vertical. The time is pinned because `next_time` is
/// a process-global counter: two "consecutive" frames can land arbitrarily far
/// apart once other tests run in parallel, and past the cap's idle threshold
/// that reads as the fingers having stopped.
pub fn trackpad_scroll_axes_at(
    f: &mut Fixture,
    device: &FakeDevice,
    amount: (Option<f64>, Option<f64>),
    time: u32,
) {
    axis_at(f, device, AxisSource::Finger, amount, None, time);
}

/// Lift both fingers off the trackpad at a pinned time, the counterpart of
/// [`trackpad_scroll_axes_at`] — libinput marks the end of a finger scroll
/// with an event carrying no distance.
pub fn trackpad_scroll_lift_at(f: &mut Fixture, device: &FakeDevice, time: u32) {
    axis_at(f, device, AxisSource::Finger, (None, Some(0.0)), None, time);
}

/// Put one finger down on canvas-space `at`.
pub fn touch_down(f: &mut Fixture, at: Point<f64, Logical>, slot: u32) {
    let screen = screen_of(f, at);
    touch_down_screen_at(f, screen, slot, next_time());
}

/// Move the finger holding `slot` to canvas-space `at`.
pub fn touch_motion(f: &mut Fixture, at: Point<f64, Logical>, slot: u32) {
    let screen = screen_of(f, at);
    touch_motion_screen_at(f, screen, slot, next_time());
}

/// Put one finger down at the raw screen position `at`, with the timestamp
/// pinned. Screen positions, not canvas ones: the canvas-space pair above
/// re-derives screen points from the live camera, which a pan in progress
/// invalidates between events — a scenario driving a drag across its own
/// camera moves reports screen positions directly, as a touchscreen does.
/// The timestamp is an argument for the same reason as
/// [`pointer_relative_motion_at`]'s: the fake clock's 1 ms step reads a
/// multi-event drag at many times real speed, and the velocity the drag
/// banks comes back as a coast of thousands of pixels.
pub fn touch_down_screen_at(f: &mut Fixture, at: Point<f64, Logical>, slot: u32, time_ms: u32) {
    touch_down_screen_from(f, &FakeDevice::touchscreen(), at, slot, time_ms);
}

/// [`touch_down_screen_at`] from a chosen touchscreen.
pub fn touch_down_screen_from(
    f: &mut Fixture,
    device: &FakeDevice,
    at: Point<f64, Logical>,
    slot: u32,
    time_ms: u32,
) {
    assert_on_viewport(f, at);
    f.state()
        .process_input_event::<FakeInput>(InputEvent::TouchDown {
            event: FakeTouchDownEvent {
                device: device.clone(),
                screen: at,
                slot: TouchSlot::from(Some(slot)),
                time: time_ms,
            },
        });
}

/// Move the finger holding `slot` to the raw screen position `at`, with the
/// timestamp pinned (see [`touch_down_screen_at`]).
pub fn touch_motion_screen_at(f: &mut Fixture, at: Point<f64, Logical>, slot: u32, time_ms: u32) {
    touch_motion_screen_from(f, &FakeDevice::touchscreen(), at, slot, time_ms);
}

/// [`touch_motion_screen_at`] from a chosen touchscreen.
pub fn touch_motion_screen_from(
    f: &mut Fixture,
    device: &FakeDevice,
    at: Point<f64, Logical>,
    slot: u32,
    time_ms: u32,
) {
    assert_on_viewport(f, at);
    f.state()
        .process_input_event::<FakeInput>(InputEvent::TouchMotion {
            event: FakeTouchMotionEvent {
                device: device.clone(),
                screen: at,
                slot: TouchSlot::from(Some(slot)),
                time: time_ms,
            },
        });
}

/// The event a finger lifting arrives as, for scenarios that classify an event
/// rather than dispatch one.
pub fn touch_up_event(slot: u32) -> InputEvent<FakeInput> {
    InputEvent::TouchUp {
        event: FakeTouchUpEvent {
            device: FakeDevice::touchscreen(),
            slot: TouchSlot::from(Some(slot)),
            time: next_time(),
        },
    }
}

/// Lift the finger holding `slot`. No frame event follows: `TouchFrameEvent` is
/// `UnusedEvent` here, so the fake structurally cannot send one.
pub fn touch_up(f: &mut Fixture, slot: u32) {
    let event = touch_up_event(slot);
    f.state().process_input_event::<FakeInput>(event);
}

/// [`touch_up`] with the timestamp pinned, for a tap whose duration the
/// recognizer measures against the pinned time of its downs.
pub fn touch_up_at(f: &mut Fixture, slot: u32, time_ms: u32) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::TouchUp {
            event: FakeTouchUpEvent {
                device: FakeDevice::touchscreen(),
                slot: TouchSlot::from(Some(slot)),
                time: time_ms,
            },
        });
}

/// [`touch_up`] from a chosen touchscreen.
pub fn touch_up_from(f: &mut Fixture, device: &FakeDevice, slot: u32) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::TouchUp {
            event: FakeTouchUpEvent {
                device: device.clone(),
                slot: TouchSlot::from(Some(slot)),
                time: next_time(),
            },
        });
}

/// A hardware touch cancel naming slot 0 of the default touchscreen. Whatever
/// finger it names, the handler ends the whole sequence.
pub fn touch_cancel(f: &mut Fixture) {
    touch_cancel_from(f, &FakeDevice::touchscreen(), 0);
}

/// A hardware touch cancel naming `slot` of a chosen touchscreen.
pub fn touch_cancel_from(f: &mut Fixture, device: &FakeDevice, slot: u32) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::TouchCancel {
            event: FakeTouchCancelEvent {
                device: device.clone(),
                slot: TouchSlot::from(Some(slot)),
                time: next_time(),
            },
        });
}

/// Register a tablet with the seat, the way a hotplug would. Nothing
/// tablet-related reaches a client until this runs: `on_tablet_tool_axis` looks
/// the tablet up by descriptor and silently drops the event when it is absent.
pub fn tablet_added(f: &mut Fixture, device: &FakeDevice) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::DeviceAdded {
            device: device.clone(),
        });
}

pub fn tablet_removed(f: &mut Fixture, device: &FakeDevice) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::DeviceRemoved {
            device: device.clone(),
        });
}

/// Bring the pen into proximity over raw screen position `screen`.
pub fn pen_proximity_in_screen(f: &mut Fixture, device: &FakeDevice, screen: Point<f64, Logical>) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::TabletToolProximity {
            event: FakeTabletProximityEvent {
                device: device.clone(),
                screen,
                tool: fake_tool(),
                axes: FakeTabletAxes::default(),
                state: ProximityState::In,
                time: next_time(),
            },
        });
}

/// Bring the pen into proximity over canvas-space `at`.
pub fn pen_proximity_in(f: &mut Fixture, device: &FakeDevice, at: Point<f64, Logical>) {
    let screen = screen_of(f, at);
    pen_proximity_in_screen(f, device, screen);
}

/// Lift the pen out of proximity, wherever it is. Like a tip, the event
/// carries no position the compositor reads.
pub fn pen_proximity_out(f: &mut Fixture, device: &FakeDevice) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::TabletToolProximity {
            event: FakeTabletProximityEvent {
                device: device.clone(),
                screen: Point::default(),
                tool: fake_tool(),
                axes: FakeTabletAxes::default(),
                state: ProximityState::Out,
                time: next_time(),
            },
        });
}

/// Move the pen to raw screen position `screen`, reporting `axes`.
pub fn pen_to_screen_with(
    f: &mut Fixture,
    device: &FakeDevice,
    screen: Point<f64, Logical>,
    axes: FakeTabletAxes,
) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::TabletToolAxis {
            event: FakeTabletAxisEvent {
                device: device.clone(),
                screen,
                tool: fake_tool(),
                axes,
                time: next_time(),
            },
        });
}

/// Move the pen to canvas-space `at`, reporting `axes`.
pub fn pen_to_with(
    f: &mut Fixture,
    device: &FakeDevice,
    at: Point<f64, Logical>,
    axes: FakeTabletAxes,
) {
    let screen = screen_of(f, at);
    pen_to_screen_with(f, device, screen, axes);
}

/// Move the pen to canvas-space `at` with no axis changes — the hover case.
pub fn pen_to(f: &mut Fixture, device: &FakeDevice, at: Point<f64, Logical>) {
    pen_to_with(f, device, at, FakeTabletAxes::default());
}

/// A tip event carries no position the compositor reads: the tip acts wherever
/// the pen last moved to, so the button it emulates uses the pointer's current
/// location. The fake reports the origin rather than take a position argument
/// that could silently disagree with the preceding motion.
fn tip(f: &mut Fixture, device: &FakeDevice, tip_state: TabletToolTipState) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::TabletToolTip {
            event: FakeTabletTipEvent {
                device: device.clone(),
                screen: Point::default(),
                tool: fake_tool(),
                axes: FakeTabletAxes::default(),
                tip_state,
                time: next_time(),
            },
        });
}

/// A whole trackpad swipe: `fingers` land, travel `delta` in `steps` equal
/// updates, and lift.
pub fn trackpad_swipe(f: &mut Fixture, fingers: u32, delta: Point<f64, Logical>, steps: u32) {
    swipe(f, fingers, delta, steps, false);
}

/// [`trackpad_swipe`] that libinput ends as cancelled, as when another finger
/// lands mid-swipe.
pub fn trackpad_swipe_cancelled(
    f: &mut Fixture,
    fingers: u32,
    delta: Point<f64, Logical>,
    steps: u32,
) {
    swipe(f, fingers, delta, steps, true);
}

fn swipe(f: &mut Fixture, fingers: u32, delta: Point<f64, Logical>, steps: u32, cancelled: bool) {
    let device = FakeDevice::touchpad();
    f.state()
        .process_input_event::<FakeInput>(InputEvent::GestureSwipeBegin {
            event: FakeSwipeBeginEvent {
                device: device.clone(),
                fingers,
                time: next_time(),
            },
        });
    for _ in 0..steps {
        f.state()
            .process_input_event::<FakeInput>(InputEvent::GestureSwipeUpdate {
                event: FakeSwipeUpdateEvent {
                    device: device.clone(),
                    delta: delta.downscale(f64::from(steps)),
                    time: next_time(),
                },
            });
    }
    f.state()
        .process_input_event::<FakeInput>(InputEvent::GestureSwipeEnd {
            event: FakeSwipeEndEvent {
                device,
                cancelled,
                time: next_time(),
            },
        });
}

/// `fingers` land on the trackpad and start a pinch, wherever the pointer
/// already is.
pub fn trackpad_pinch_begin(f: &mut Fixture, fingers: u32) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::GesturePinchBegin {
            event: FakePinchBeginEvent {
                device: FakeDevice::touchpad(),
                fingers,
                time: next_time(),
            },
        });
}

/// The pinching fingers' spread is now `scale` times what it was at the begin.
pub fn trackpad_pinch_update(f: &mut Fixture, scale: f64) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::GesturePinchUpdate {
            event: FakePinchUpdateEvent {
                device: FakeDevice::touchpad(),
                scale,
                time: next_time(),
            },
        });
}

pub fn trackpad_pinch_end(f: &mut Fixture) {
    f.state()
        .process_input_event::<FakeInput>(InputEvent::GesturePinchEnd {
            event: FakePinchEndEvent {
                device: FakeDevice::touchpad(),
                time: next_time(),
            },
        });
}

/// `fingers` rest on the trackpad without moving and lift: a hold that ends
/// uncancelled, wherever the pointer already is.
pub fn trackpad_hold(f: &mut Fixture, fingers: u32) {
    let device = FakeDevice::touchpad();
    f.state()
        .process_input_event::<FakeInput>(InputEvent::GestureHoldBegin {
            event: FakeHoldBeginEvent {
                device: device.clone(),
                fingers,
                time: next_time(),
            },
        });
    f.state()
        .process_input_event::<FakeInput>(InputEvent::GestureHoldEnd {
            event: FakeHoldEndEvent {
                device,
                cancelled: false,
                time: next_time(),
            },
        });
}

/// Press the pen tip to the surface, wherever the pen already is.
pub fn pen_tip_down(f: &mut Fixture, device: &FakeDevice) {
    tip(f, device, TabletToolTipState::Down);
}

pub fn pen_tip_up(f: &mut Fixture, device: &FakeDevice) {
    tip(f, device, TabletToolTipState::Up);
}
