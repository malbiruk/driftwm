pub(crate) mod actions;
pub(crate) mod constraint;
pub(crate) mod gestures;
mod hit_test;
pub(crate) mod keyboard;
mod pointer;
pub(crate) mod tablet;
pub(crate) mod touch;

pub(crate) use hit_test::{DecoTarget, HitKind, PinnedChrome};

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, ButtonState, Event, InputBackend, InputEvent, KeyState,
        KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    },
    desktop::{WindowSurfaceType, layer_map_for_output},
    input::pointer::{MotionEvent, RelativeMotionEvent},
    utils::{Point, Rectangle, SERIAL_COUNTER, Serial, Transform},
    wayland::shell::wlr_layer::Layer as WlrLayer,
};

use smithay::desktop::{PopupPointerGrab, Window};
use smithay::input::dnd::DnDGrab;
use smithay::input::pointer::{ClickGrab, PointerHandle};
use smithay::input::tablet::TabletSeatTrait;
use smithay::input::tablet::tool::TabletToolHandle;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::{
    wl_data_source::WlDataSource, wl_surface::WlSurface,
};
use smithay::wayland::seat::WaylandFocus;

use smithay::utils::Logical;
use smithay::wayland::compositor::RegionAttributes;

use self::constraint::{
    ConstraintKind, activate_constraint, deactivate_constraint, find_constraint,
};
use crate::decorations::{DecorationHit, DecorationKey};
use crate::state::{DriftWm, FocusTarget, StageWindow};
use driftwm::canvas::{ScreenPos, clamp_to_output, screen_to_canvas};
use driftwm::config::HotCorner;
use driftwm::protocols::output_power::OutputPowerHandler;

/// What holds the pointer grab, as far as focus delivery is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PointerGrabKind {
    /// No grab: `under` reaches the client as is.
    Free,
    /// smithay's popup grab, live in driftwm's bookkeeping too: it forwards
    /// `under` to the popup's client and `None` to anyone else.
    Popup,
    /// smithay's implicit click grab: it keeps delivering to the surface the
    /// press landed on, at `under`'s origin while the cursor is still over it.
    Click,
    /// A grab that supplies its own focus and location.
    Other,
}

/// Whether a drag-and-drop holds the pointer. Its source is a client's data
/// source, or the origin surface for a drag that carries none.
fn pointer_drags(pointer: &PointerHandle<DriftWm>) -> bool {
    pointer
        .with_grab(|_, grab| {
            grab.is::<DnDGrab<DriftWm, WlDataSource, FocusTarget>>()
                || grab.is::<DnDGrab<DriftWm, WlSurface, FocusTarget>>()
        })
        .unwrap_or(false)
}

/// Milliseconds on the clock libinput stamps its events with, for the motions
/// the compositor synthesises: a client that differences motion times must
/// not see the compositor's own uptime interleaved with the kernel's.
pub(crate) fn monotonic_msec() -> u32 {
    smithay::utils::Clock::<smithay::utils::Monotonic>::new()
        .now()
        .as_millis()
}

/// Constant-speed edge-pan velocity for the bare cursor: a steady glide
/// whenever the cursor sits within `zone` px of an edge of the *usable* area
/// (output minus layer-shell exclusive zones), directed away from the edge(s)
/// it's near. Measuring from the usable area rather than the raw output keeps
/// the pan zone reachable below a bar that reserves an exclusive zone — against
/// the raw output, a bar taller than `zone` swallows that edge's zone entirely
/// and panning toward it becomes impossible. Unlike the window-drag joystick
/// curve, the magnitude does not ramp with depth — so the speed stays the same
/// no matter how hard the cursor is pushed into the edge. Diagonals are
/// normalized so a corner doesn't pan √2 faster. Returns `None` outside the
/// zone.
fn cursor_edge_pan_velocity(
    screen_pos: Point<f64, Logical>,
    usable: smithay::utils::Rectangle<i32, Logical>,
    zone: f64,
    speed: f64,
) -> Option<Point<f64, Logical>> {
    let usable_x = usable.loc.x as f64;
    let usable_y = usable.loc.y as f64;
    let usable_right = usable_x + usable.size.w as f64;
    let usable_bottom = usable_y + usable.size.h as f64;

    // Outside the usable area (e.g. over a bar's reserved space) the distances
    // below go negative, which would read as "even deeper in the zone" and pan.
    if screen_pos.x < usable_x
        || screen_pos.x > usable_right
        || screen_pos.y < usable_y
        || screen_pos.y > usable_bottom
    {
        return None;
    }

    let dist_left = screen_pos.x - usable_x;
    let dist_right = usable_right - screen_pos.x;
    let dist_top = screen_pos.y - usable_y;
    let dist_bottom = usable_bottom - screen_pos.y;

    let mut vx: f64 = 0.0;
    let mut vy: f64 = 0.0;
    if dist_left < zone {
        vx -= 1.0;
    }
    if dist_right < zone {
        vx += 1.0;
    }
    if dist_top < zone {
        vy -= 1.0;
    }
    if dist_bottom < zone {
        vy += 1.0;
    }

    let len = (vx * vx + vy * vy).sqrt();
    if len == 0.0 {
        return None;
    }
    Some(Point::from((vx / len * speed, vy / len * speed)))
}

/// Map an absolute-position event into `output`-local screen space, honouring
/// the output's rotation.
///
/// `Space::output_geometry` reports the size *after* the transform, while the
/// event scales its own coordinates against the panel-native size — so the
/// inverse transform recovers that size to sample against, and
/// `transform_point_in` maps the sampled point back into the rotated frame.
/// A render-only transform (the nested backend's) is skipped, since it isn't
/// a rotation of the panel.
pub(crate) fn event_screen_pos<I, E>(
    output: &smithay::output::Output,
    output_geo_size: smithay::utils::Size<i32, smithay::utils::Logical>,
    event: &E,
) -> Point<f64, smithay::utils::Logical>
where
    I: InputBackend,
    E: AbsolutePositionEvent<I>,
{
    let render_only = crate::state::output_state(output).render_only_transform;
    let transform = if render_only {
        Transform::Normal
    } else {
        output.current_transform()
    };
    let size = transform.invert().transform_size(output_geo_size);
    transform.transform_point_in(event.position_transformed(size), &size.to_f64())
}

/// Canvas-space surface origin of the window whose *root* surface is `surface` —
/// the point surface-local coordinates are measured from. `None` for a
/// subsurface or popup, which the identity match never finds.
///
/// The stage positions a window by its geometry origin, which sits
/// `geometry().loc` inside the surface of a client drawing its own shadows, so
/// surface-local values (constraint regions, cursor hints) need that subtracted
/// back out.
///
/// Reads the surface's user data through `Window::geometry`, so it must never
/// be called from inside a `with_states` closure on the same surface — that
/// mutex is not re-entrant.
pub(crate) fn window_origin_for_surface(
    state: &DriftWm,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> Option<Point<f64, smithay::utils::Logical>> {
    let window = state.window_for_surface_root(surface)?;
    let position = state
        .stage
        .position_of(&StageWindow::Client(window.clone()))?;
    let toplevel_origin = (position - window.geometry().loc).to_f64();
    if window.wl_surface().as_deref() == Some(surface) {
        return Some(toplevel_origin);
    }
    let mut offset = Point::<i32, smithay::utils::Logical>::default();
    let mut curr = surface.clone();
    let root = window.wl_surface()?;
    while curr != *root {
        if let Some(parent) = smithay::wayland::compositor::get_parent(&curr) {
            let loc = smithay::wayland::compositor::with_states(&curr, |states| {
                states
                    .cached_state
                    .get::<smithay::wayland::compositor::SubsurfaceCachedState>()
                    .current()
                    .location
            });
            offset += loc;
            curr = parent;
        } else {
            break;
        }
    }
    Some(toplevel_origin + offset.to_f64())
}

/// Advance the per-output hot-corner latch and return a newly entered corner.
///
/// Entering is recorded even when dispatch is later suppressed. This makes the
/// latch describe pointer location, rather than whether an action happened:
/// fullscreen/dragging ending while the pointer remains in a corner must not
/// turn ordinary motion inside that corner into a fresh entry.
fn advance_hot_corner_latch(
    latched: &mut Option<HotCorner>,
    active: Option<HotCorner>,
) -> Option<HotCorner> {
    if *latched == active {
        return None;
    }
    *latched = active;
    active
}

/// The tail of an interaction the compositor has already acted on: a key or
/// button coming back up, a finger lifting, and the frame that closes the touch
/// batch.
///
/// Lighting a DPMS-off panel on one of these would undo whatever the press just
/// did, so a binding that turns the screen off could never outlive its own
/// key-up. Idle tracking is deliberately unaffected — a release is still user
/// activity, it just isn't a reason to wake the panel.
pub(crate) fn is_interaction_tail<I: InputBackend>(event: &InputEvent<I>) -> bool {
    match event {
        InputEvent::Keyboard { event } => KeyboardKeyEvent::state(event) == KeyState::Released,
        InputEvent::PointerButton { event } => {
            PointerButtonEvent::state(event) == ButtonState::Released
        }
        // A frame carries no input of its own — it groups the touch events just
        // delivered, and libinput always emits one right behind the up it
        // terminates, which would light the panel straight back up.
        InputEvent::TouchUp { .. }
        | InputEvent::TouchCancel { .. }
        | InputEvent::TouchFrame { .. } => true,
        _ => false,
    }
}

impl DriftWm {
    /// Fire any hot-corner action the cursor is currently inside.
    /// `screen_pos` is output-local screen-space. `output` is the output the
    /// cursor is on (the caller knows — for absolute motion it's `active_output()`,
    /// for relative motion it's the one we computed from `output_at_layout_pos`).
    pub(crate) fn check_hot_corners(
        &mut self,
        output: &smithay::output::Output,
        screen_pos: Point<f64, smithay::utils::Logical>,
    ) {
        let output_name = output.name();
        let Some(cfg) = self.config.output_config(&output_name) else {
            self.hot_corner_latch = None;
            return;
        };
        if cfg.hot_corners.bindings.is_empty() {
            self.hot_corner_latch = None;
            return;
        }

        let size = crate::state::output_logical_size(output);
        let out_w = size.w as f64;
        let out_h = size.h as f64;
        let threshold = cfg.hot_corners.threshold;

        let active_corner = [
            HotCorner::TopLeft,
            HotCorner::TopRight,
            HotCorner::BottomLeft,
            HotCorner::BottomRight,
        ]
        .into_iter()
        .find(|c| c.contains(screen_pos.x, screen_pos.y, out_w, out_h, threshold));

        // A latch on another output is inherently stale here — the pointer has
        // left that output's corners — so this output's previous view is the
        // stored corner only when the slot names this output.
        let (previous_view, slot_is_other_output) = match &self.hot_corner_latch {
            Some((o, corner)) if o == output => (Some(*corner), false),
            Some(_) => (None, true),
            None => (None, false),
        };
        let mut latched = previous_view;
        let entered = advance_hot_corner_latch(&mut latched, active_corner);
        // Skip the store (and its Output clone) while the pointer idles inside or
        // outside a corner on the same output; still overwrite a stale slot.
        if latched != previous_view || slot_is_other_output {
            self.hot_corner_latch = latched.map(|c| (output.clone(), c));
        }

        let Some(entered) = entered else {
            return;
        };

        // Record the entry above before applying either suppression rule. Once
        // suppression ends, the pointer must leave this corner and enter again.
        let fullscreen_suppressed =
            cfg.hot_corners.disable_when_fullscreen && self.is_output_fullscreen(output);
        // A compositor grab covers move/resize/pan/navigate. Held mouse buttons
        // also cover client-side drags. Keyboard modifiers are intentionally not
        // considered: holding Shift/Ctrl/Super during cursor travel is normal.
        let dragging_suppressed = cfg.hot_corners.disable_while_dragging
            && (self.seat.get_pointer().is_some_and(|p| p.is_grabbed())
                || !self.held_buttons.is_empty());
        if fullscreen_suppressed || dragging_suppressed {
            return;
        }

        let Some(action) = cfg.hot_corners.bindings.get(&entered).cloned() else {
            return;
        };
        tracing::info!("hot-corner fired: {:?} on {}", entered, output_name);
        self.execute_action(&action);
    }
    pub(crate) fn wake_dpms_off_outputs(&mut self) {
        if self.dpms_off_outputs.is_empty() {
            return;
        }
        let outputs: Vec<_> = self.dpms_off_outputs.iter().cloned().collect();
        for output in outputs {
            OutputPowerHandler::set_dpms(self, &output, true);
        }
    }

    /// True when the event is relative motion under a locked pointer (typically a
    /// fullscreen game). The pointer position is frozen (and the cursor usually
    /// hidden) and the client redraws via its own surface commits, so a blanket
    /// mark would only compete with its frames at mouse-poll rate.
    fn is_relative_motion_to_locked_pointer<I: InputBackend>(&self, event: &InputEvent<I>) -> bool {
        matches!(event, InputEvent::PointerMotion { .. }) && self.pointer_constraint_locked()
    }

    /// Process a single input event from any backend (winit, libinput, etc).
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>)
    where
        I::Device: 'static,
    {
        if !self.is_relative_motion_to_locked_pointer(&event) {
            self.mark_all_dirty();
        }

        // Notify idle tracker of user activity (skip device add/remove metadata events).
        // Also wake any DPMS-off outputs — without this, recovering from
        // `wlopm --off` requires a daemon round-trip (swayidle resume command)
        // and the user perceives a dead-screen frame. Releases are excluded so
        // the panel survives the key-up of the binding that turned it off.
        if !matches!(
            &event,
            InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
        ) {
            self.idle_notifier_state.notify_activity(&self.seat);
            if !is_interaction_tail(&event) && !self.session_lock.confirmation_pending() {
                self.wake_dpms_off_outputs();
            }
        }

        // When locked, forward keyboard (VT switch + lock surface input) and
        // pointer events directly to smithay — no compositor grabs or gestures.
        // Device add/remove is bookkeeping, not input delivery: a tablet plugged
        // in behind the lock screen has to reach the seat, or it stays
        // unregistered until it is physically replugged after unlocking.
        match &event {
            InputEvent::DeviceAdded { device } => {
                self.on_device_added::<I>(device);
            }
            InputEvent::DeviceRemoved { device } => {
                self.on_device_removed::<I>(device);
            }
            _ => {}
        }

        if self.session_lock.is_locked() {
            match event {
                InputEvent::Keyboard { event } => self.on_keyboard::<I>(event),
                InputEvent::PointerMotion { event } => self.on_pointer_motion_relative::<I>(event),
                InputEvent::PointerMotionAbsolute { event } => {
                    self.on_pointer_motion_absolute::<I>(event)
                }
                InputEvent::PointerButton { event } => {
                    self.track_held_button(
                        PointerButtonEvent::button_code(&event),
                        PointerButtonEvent::state(&event),
                    );
                    let pointer = self.seat.get_pointer().unwrap();
                    pointer.button(
                        self,
                        &smithay::input::pointer::ButtonEvent {
                            button: PointerButtonEvent::button_code(&event),
                            state: PointerButtonEvent::state(&event),
                            serial: SERIAL_COUNTER.next_serial(),
                            time: Event::time_msec(&event),
                        },
                    );
                    pointer.frame(self);
                }
                InputEvent::PointerAxis { event } => {
                    let pointer = self.seat.get_pointer().unwrap();
                    let mut frame =
                        smithay::input::pointer::AxisFrame::new(Event::time_msec(&event))
                            .source(event.source());
                    for axis in [Axis::Horizontal, Axis::Vertical] {
                        if let Some(amount) = event.amount(axis) {
                            frame = frame
                                .value(axis, amount)
                                .relative_direction(axis, event.relative_direction(axis));
                        }
                        if let Some(v120) = event.amount_v120(axis) {
                            frame = frame.v120(axis, v120 as i32);
                        }
                    }
                    pointer.axis(self, frame);
                    pointer.frame(self);
                }
                InputEvent::TouchDown { event } => self.on_touch_down::<I>(event),
                InputEvent::TouchMotion { event } => self.on_touch_motion::<I>(event),
                InputEvent::TouchUp { event } => self.on_touch_up::<I>(event),
                InputEvent::TouchCancel { event } => self.on_touch_cancel::<I>(event),
                InputEvent::TouchFrame { event } => self.on_touch_frame::<I>(event),
                _ => {}
            }
            return;
        }

        // Active pointer/gesture input on top of a held modifier chord makes it
        // a binding prefix, not a tap — cancel any pending tap binding. Motion is
        // passive (the cursor can drift mid-chord), so it's deliberately excluded.
        if matches!(
            event,
            InputEvent::PointerButton { .. }
                | InputEvent::PointerAxis { .. }
                | InputEvent::GestureSwipeBegin { .. }
                | InputEvent::GesturePinchBegin { .. }
                | InputEvent::GestureHoldBegin { .. }
                | InputEvent::TouchDown { .. }
                | InputEvent::TouchMotion { .. }
                | InputEvent::TabletToolTip { .. }
        ) {
            self.tap.taint();
        }

        match event {
            InputEvent::Keyboard { event } => self.on_keyboard::<I>(event),
            InputEvent::PointerMotion { event } => self.on_pointer_motion_relative::<I>(event),
            InputEvent::PointerMotionAbsolute { event } => {
                self.on_pointer_motion_absolute::<I>(event)
            }
            InputEvent::PointerButton { event } => self.on_pointer_button::<I, _>(event, None),
            InputEvent::PointerAxis { event } => self.on_pointer_axis::<I>(event),
            InputEvent::GestureSwipeBegin { event } => self.on_gesture_swipe_begin::<I>(event),
            InputEvent::GestureSwipeUpdate { event } => self.on_gesture_swipe_update::<I>(event),
            InputEvent::GestureSwipeEnd { event } => self.on_gesture_swipe_end::<I>(event),
            InputEvent::GesturePinchBegin { event } => self.on_gesture_pinch_begin::<I>(event),
            InputEvent::GesturePinchUpdate { event } => self.on_gesture_pinch_update::<I>(event),
            InputEvent::GesturePinchEnd { event } => self.on_gesture_pinch_end::<I>(event),
            InputEvent::GestureHoldBegin { event } => self.on_gesture_hold_begin::<I>(event),
            InputEvent::GestureHoldEnd { event } => self.on_gesture_hold_end::<I>(event),
            InputEvent::TouchDown { event } => self.on_touch_down::<I>(event),
            InputEvent::TouchMotion { event } => self.on_touch_motion::<I>(event),
            InputEvent::TouchUp { event } => self.on_touch_up::<I>(event),
            InputEvent::TouchCancel { event } => self.on_touch_cancel::<I>(event),
            InputEvent::TouchFrame { event } => self.on_touch_frame::<I>(event),
            InputEvent::TabletToolAxis { event } => self.on_tablet_tool_axis::<I>(event),
            InputEvent::TabletToolProximity { event } => self.on_tablet_tool_proximity::<I>(event),
            InputEvent::TabletToolTip { event } => self.on_tablet_tool_tip::<I>(event),
            InputEvent::TabletToolButton { event } => self.on_tablet_tool_button::<I>(event),
            _ => {}
        }
    }

    /// Hit-test the pointer against all surface layers in z-order. Sets
    /// `self.pointer_over_layer` and `self.pointer_over_screen_space` as side
    /// effects. The caller is responsible for issuing `pointer.motion()` /
    /// `pointer.relative_motion()` / `pointer.frame()` and calling
    /// `update_decoration_cursor()` so that absolute and relative motion events
    /// agree on the same target surface.
    pub(crate) fn pointer_focus_under(
        &mut self,
        screen_pos: Point<f64, smithay::utils::Logical>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        self.focus_cascade(screen_pos, canvas_pos, false)
    }

    /// As `pointer_focus_under`, but suppresses pointer focus on a canvas window
    /// under the pointer while in pick mode: its clicks pick/move it rather than
    /// reaching the client. Route every real-input pointer path through this so
    /// a per-frame resync can't hand the client its enter back. Touch stays on
    /// `pointer_focus_under` (out of scope).
    pub(crate) fn pointer_focus_under_pick(
        &mut self,
        screen_pos: Point<f64, smithay::utils::Logical>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        // Evaluated before the cascade so no output_state guard is live inside it.
        let pick_guard = self.pick_mode();
        self.focus_cascade(screen_pos, canvas_pos, pick_guard)
    }

    fn focus_cascade(
        &mut self,
        screen_pos: Point<f64, smithay::utils::Logical>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
        pick_guard: bool,
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        // A fullscreen window occludes the Top/Bottom/Background layers on its
        // output — only Overlay renders above it (mirror compose_frame's layer
        // culling). Hit-testing the hidden layers here would route clicks to a
        // bar covered by the fullscreen window instead of the window itself.
        let output_fullscreen = self
            .active_output()
            .is_some_and(|o| self.is_output_fullscreen(&o));

        // Overlay and Top layers
        let above: &[WlrLayer] = if output_fullscreen {
            &[WlrLayer::Overlay]
        } else {
            &[WlrLayer::Overlay, WlrLayer::Top]
        };
        if let Some(hit) = self.layer_surface_under(screen_pos, canvas_pos, above) {
            self.pointer_over_layer = true;
            self.pointer_over_screen_space = true;
            return Some(hit);
        }

        // Screen-pinned windows: above normal canvas windows, below Top/Overlay.
        if let Some(hit) = self.pinned_window_under(screen_pos, canvas_pos) {
            self.pointer_over_layer = false;
            self.pointer_over_screen_space = true;
            return Some(hit);
        }
        if !matches!(self.pinned_decoration_under(screen_pos), PinnedChrome::Miss)
            || self.pinned_resize_margin_under(screen_pos).is_some()
        {
            self.pointer_over_layer = false;
            self.pointer_over_screen_space = true;
            return None;
        }

        // A suspended window is an opaque canvas element that sits with normal
        // windows. When one is the topmost element here it terminates the
        // cascade: it owns no surface (no pointer focus), and nothing beneath —
        // wallpaper, canvas layer, widget, or window — is reachable. Its clicks
        // are routed through the decoration channel, not surface focus.
        if self.suspended_occludes(canvas_pos) {
            self.pointer_over_layer = false;
            self.pointer_over_screen_space = false;
            return None;
        }

        // Non-widget canvas windows (visually above canvas layers)
        if let Some(hit) = self.surface_under(canvas_pos, Some(false)) {
            self.pointer_over_layer = false;
            self.pointer_over_screen_space = false;
            // Pick mode: this window receives no pointer input — clicks pick or
            // move it. Return None rather than skipping the branch so the click
            // can't fall through to the canvas layers / widgets / Bottom layers
            // beneath, which must not receive it either. The side-effect flags
            // are still set once, here. (Stand-ins are handled above.)
            if pick_guard {
                return None;
            }
            return Some(hit);
        }
        // Compositor chrome on canvas windows (SSD title bar, close button, resize borders)
        // occludes lower layers (canvas layers, widgets, bottom layers) while yielding no
        // client pointer focus.
        if self.decoration_under(canvas_pos).is_some() || self.resize_margin_under(canvas_pos) {
            self.pointer_over_layer = false;
            self.pointer_over_screen_space = false;
            return None;
        }

        // Canvas-positioned layer surfaces
        if let Some(hit) = self.canvas_layer_under(canvas_pos) {
            self.pointer_over_layer = false;
            self.pointer_over_screen_space = false;
            return Some(hit);
        }

        // Widget canvas windows (visually below canvas layers)
        if let Some(hit) = self.surface_under(canvas_pos, Some(true)) {
            self.pointer_over_layer = false;
            self.pointer_over_screen_space = false;
            return Some(hit);
        }

        // Bottom and Background layers (also occluded by a fullscreen window)
        if !output_fullscreen
            && let Some(hit) = self.layer_surface_under(
                screen_pos,
                canvas_pos,
                &[WlrLayer::Bottom, WlrLayer::Background],
            )
        {
            self.pointer_over_layer = true;
            self.pointer_over_screen_space = true;
            return Some(hit);
        }

        self.pointer_over_layer = false;
        self.pointer_over_screen_space = false;
        None
    }

    /// A camera move the user drove: a pan, its fling, a zoom, an edge-pan, a
    /// bookmark or an IPC jump. Brings the sloppy-focus pull back after a
    /// navigation suspended it ([`Self::hover_follows_camera`]), since a
    /// viewport the user is looking around in owes hover the window it lands
    /// on.
    pub(crate) fn user_moved_camera(&mut self) {
        self.hover_follows_camera = true;
    }

    /// Sloppy focus: when enabled, focus the non-widget window under the pointer
    /// without raising it. Skips layers, widgets, and empty canvas.
    ///
    /// Stamps the viewport it answered for, on every path through it — a
    /// decline is an answer too — so [`Self::refresh_pointer_focus`] can tell a
    /// viewport that moved under a resting cursor, which this never sees, from
    /// a scene change that left the camera where it was, which needs no second
    /// pass.
    pub(crate) fn maybe_hover_focus(&mut self, canvas_pos: Point<f64, smithay::utils::Logical>) {
        self.hover_viewport = Some((self.camera(), self.zoom()));
        if !self.config.focus_follows_mouse || self.pointer_over_layer {
            return;
        }
        // A pointer grab (popup menu, window move/resize) owns input. Letting
        // hover change focus under it would tear down a live popup grab.
        if self.seat.get_pointer().unwrap().is_grabbed() {
            return;
        }
        // On a fullscreen output the window owns focus; re-assert it rather than
        // hit-testing for a hover target. This reclaims focus that hover moved to
        // another output's window, which nothing else here would restore.
        if let Some(window) = self.active_fullscreen_window() {
            let focus_surface = window.wl_surface().map(|s| FocusTarget(s.into_owned()));
            let already_focused = focus_surface
                .as_ref()
                .is_some_and(|t| self.window_focus_surface().is_some_and(|f| f.0 == t.0));
            if !already_focused {
                let serial = SERIAL_COUNTER.next_serial();
                self.set_window_focus(focus_surface, serial);
                // Reclaim the Activated hint too: hover may have handed it to
                // another output's window while pulling keyboard focus away.
                self.set_activated_exclusive(&window);
            }
            return;
        }
        // Pinned windows render above the canvas and hit-test in screen space,
        // so they take focus priority — mirror the pointer-focus ordering
        // (pinned_window_under sits above the canvas in pointer_focus_under).
        let screen_pos = driftwm::canvas::canvas_to_screen(
            driftwm::canvas::CanvasPos(canvas_pos),
            self.camera(),
            self.zoom(),
        )
        .0;
        // Resize bands are rejected for the same reason as the canvas walk's
        // below, so a pin drawn under another pin's band takes focus there.
        if let Some(window) = self.pinned_topmost_under(screen_pos, |hit| {
            !matches!(hit, HitKind::Decoration(DecorationHit::ResizeBorder(_)))
        }) {
            self.hover_focus_window(window);
            return;
        }

        let hit = self.topmost_under(canvas_pos, |elem, hit| {
            // A client's resize band is the invisible margin around *every* CSD
            // window, so accepting it would arm hover slightly outside every
            // window on screen. Reject so the walk continues underneath, where
            // an overhanging margin lets the window below take focus. Written
            // as a rejection because Body and Label must still be accepted;
            // and client-only, because a stand-in's margin belongs to an
            // opaque frame with nothing behind it to fall through to.
            !(matches!(elem, StageWindow::Client(_))
                && matches!(hit, HitKind::Decoration(DecorationHit::ResizeBorder(_))))
        });
        match hit {
            Some((StageWindow::Client(window), _)) => self.hover_focus_window(window),
            // A suspended window holds no seat keyboard focus, so hovering one
            // sets the focus intent instead.
            Some((StageWindow::Suspended(s), _)) => {
                let id = s.id;
                let already = matches!(
                    self.window_focus,
                    Some(crate::state::FocusIntent::Suspended(sid)) if sid == id
                );
                if !already {
                    let serial = SERIAL_COUNTER.next_serial();
                    self.set_suspended_focus(id, serial);
                    // The stand-in has no toplevel to activate, but this still
                    // clears the Activated hint off the previously-focused window.
                    self.set_activated_exclusive(&StageWindow::Suspended(s));
                }
            }
            None => {}
        }
    }

    /// Sloppy-focus a client window under the pointer (skipping widgets),
    /// redirecting to its innermost modal child, without re-running when the
    /// intent already points there.
    fn hover_focus_window(&mut self, window: Window) {
        let is_widget = window
            .wl_surface()
            .and_then(|s| driftwm::config::applied_rule(&s))
            .is_some_and(|r| r.widget);
        if is_widget {
            return;
        }

        let target = self.topmost_modal_child(&window).unwrap_or(window);
        let focus_surface = target.wl_surface().map(|s| FocusTarget(s.into_owned()));

        // Compare against the window-focus intent, not the live keyboard focus:
        // while a layer surface owns focus the latter never matches, which would
        // re-run the focus recompute on every motion event.
        let already_focused = focus_surface
            .as_ref()
            .is_some_and(|target| self.window_focus_surface().is_some_and(|f| f.0 == target.0));
        if already_focused {
            return;
        }

        let serial = SERIAL_COUNTER.next_serial();
        self.set_window_focus(focus_surface, serial);
        // Keep the client's Activated hint in step with keyboard focus without raising it.
        self.set_activated_exclusive(&target);
    }

    /// Deactivate the constraint on the previous focus if focus changed away from
    /// the constraining surface, then try to activate one on the new focus.
    fn update_pointer_constraint(&mut self, old_focus: Option<FocusTarget>) {
        let pointer = self.seat.get_pointer().unwrap();
        let new_focus = pointer.current_focus();

        let old_c = old_focus
            .as_ref()
            .and_then(|f| find_constraint(&f.0, &pointer));
        let new_c = new_focus
            .as_ref()
            .and_then(|f| find_constraint(&f.0, &pointer));

        let same_constraint = match (&old_c, &new_c) {
            (Some((old_s, _)), Some((new_s, _))) => old_s == new_s,
            _ => false,
        };

        if !same_constraint {
            if let Some((old_s, _)) = old_c {
                deactivate_constraint(self, &old_s, &pointer);
            } else if let Some(old) = &old_focus {
                deactivate_constraint(self, &old.0, &pointer);
            }
        }

        self.maybe_activate_pointer_constraint();
    }

    /// Activate a pointer constraint if the pointer is over the constraining surface
    /// and within the constraint region.
    pub(crate) fn maybe_activate_pointer_constraint(&mut self) {
        // Nothing behind the lock screen may capture the pointer, and the region
        // test below reads `current_location` as canvas coords, which a locked
        // session doesn't hold. The pull after `unlock` re-runs this.
        if self.session_lock.is_locked() {
            return;
        }
        let pointer = self.seat.get_pointer().unwrap();
        let Some(focus) = pointer.current_focus() else {
            return;
        };

        // Reading the constraint and `window_origin_for_surface` both lock the
        // surface's mutex, so the region check runs against a snapshot taken
        // first rather than against the live constraint.
        let Some((constraining_surface, snapshot)) = find_constraint(&focus.0, &pointer) else {
            return;
        };
        if snapshot.active {
            return;
        }

        if let Some(region) = snapshot.region {
            let pointer_canvas = pointer.current_location();
            let Some(surface_origin) = window_origin_for_surface(self, &constraining_surface)
            else {
                return;
            };
            let local = pointer_canvas - surface_origin;
            if !region.contains(local.to_i32_round()) {
                return;
            }
        }

        // Nothing between the two calls dispatches or runs client code, so this
        // is still the same, inactive constraint — and `activate` is idempotent
        // regardless.
        activate_constraint(&constraining_surface, &pointer);
        // A window may constrain its toplevel and a subsurface both; only the
        // one nearest the focus applies.
        if let Some(previous) = self.armed_constraint.replace(constraining_surface.clone())
            && previous != constraining_surface
        {
            deactivate_constraint(self, &previous, &pointer);
        }
    }

    /// Whether pointer focus still lies in the surface tree of the constraint on
    /// `surface`. A held button pins focus to its press target, and a dead focus
    /// waits for the re-pick that replaces it; both count as inside until the
    /// pull after them decides.
    pub(crate) fn focus_within_constraint(&self, surface: &WlSurface) -> bool {
        if self.session_lock.is_locked() {
            return false;
        }
        let pointer = self.seat.get_pointer().unwrap();
        if self.pointer_grab_kind(&pointer) == PointerGrabKind::Click {
            return true;
        }
        pointer.current_focus().is_some_and(|focus| {
            !focus.0.is_alive()
                || find_constraint(&focus.0, &pointer)
                    .is_some_and(|(constraining, _)| constraining == *surface)
        })
    }

    /// smithay's leave releases only a constraint on the exact surface the
    /// pointer left, but one set on a window holds over its subsurfaces too.
    /// Checked once focus has settled rather than on leave, which can't tell
    /// whether focus stays in the window.
    fn release_stranded_constraint(&mut self) {
        let Some(armed) = self.armed_constraint.clone() else {
            return;
        };
        if !self.focus_within_constraint(&armed) {
            self.armed_constraint = None;
            let pointer = self.seat.get_pointer().unwrap();
            deactivate_constraint(self, &armed, &pointer);
        }
    }

    /// Send a `wl_pointer.motion` and record what the client was told, so
    /// [`Self::refresh_pointer_focus`] can recognise a re-seat that would put
    /// nothing new on the wire. Every compositor-initiated dispatch goes through
    /// here — a record kept by only some of them goes stale the moment another
    /// site delivers a different coordinate, and the guard would then skip
    /// forever.
    ///
    /// Not every client-visible motion, though: `unset_grab` with
    /// `restore_focus` re-sends one from inside smithay against its own cached
    /// focus, which this never sees. That direction is safe — the record is left
    /// describing an older delivery, so the guard errs toward sending again —
    /// but it is why the record is a shadow copy and not ground truth.
    ///
    /// A grabbed pointer routes through the grab. Most grabs supply their own
    /// focus and location, so what `under` says was delivered is a guess and
    /// the record is cleared instead of writing a lie into it. A popup grab
    /// and smithay's click grab are the exceptions: what they hand the client
    /// is knowable here, and a cleared record would cost a redundant motion
    /// every iteration a menu is open and one more at every click's release.
    /// The record is written before the dispatch,
    /// which is only safe while no grab sends a motion from its own `motion`
    /// handler — one that did would leave the record describing the inner
    /// delivery while the outer one is what reached the wire.
    ///
    /// Frame handling deliberately stays with the caller. Two sites group this
    /// motion with a later `axis` or `relative_motion` under one frame, and a
    /// frame emitted here would split those groups.
    ///
    /// Callers pass the unfiltered pick: the pen's withholding applies here
    /// ([`Self::wl_pointer_under`]), so the record holds what it left.
    pub(crate) fn dispatch_pointer_motion(
        &mut self,
        under: Option<(FocusTarget, Point<f64, Logical>)>,
        location: Point<f64, Logical>,
        serial: Serial,
        time: u32,
    ) {
        let under = self.wl_pointer_under(under);
        let pointer = self.seat.get_pointer().unwrap();
        let grab = self.pointer_grab_kind(&pointer);
        let delivered = self.delivered_focus(&pointer, grab, under.clone());
        self.last_pointer_delivery = delivered
            .as_ref()
            .map(|(focus, origin)| (focus.clone(), *origin, location - *origin));
        self.last_pointer_under = under.clone();
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location,
                serial,
                time,
            },
        );
    }

    pub(crate) fn pointer_grab_kind(&self, pointer: &PointerHandle<DriftWm>) -> PointerGrabKind {
        let kinds = pointer.with_grab(|_, grab| {
            (
                grab.is::<PopupPointerGrab<DriftWm>>(),
                grab.is::<ClickGrab<DriftWm>>(),
            )
        });
        match kinds {
            None => PointerGrabKind::Free,
            Some((true, _)) if self.popup_grab.is_some() => PointerGrabKind::Popup,
            // The pointer grab outlives driftwm's own teardown by one idle
            // (`tear_down_popup_grab` defers the ungrab). Dispatched into, the
            // dead grab unsets itself and restores focus from the `under` it
            // is handed, so it delivers as no grab does.
            Some((true, _)) => PointerGrabKind::Free,
            Some((_, true)) => PointerGrabKind::Click,
            Some(_) => PointerGrabKind::Other,
        }
    }

    /// The tool of the pen that owns the seat pointer, if one does.
    pub(crate) fn pointer_pen_tool(&self) -> Option<TabletToolHandle<DriftWm>> {
        self.seat.tablet_seat().get_tool(self.pointer_pen.as_ref()?)
    }

    /// `under` as `wl_pointer` may see it: a client with the pen's tool bound
    /// takes the pen on tablet-v2 alone, since fed the emulated pointer as well
    /// a drawing app reads the tip as a second press and restarts the stroke.
    /// Cursor, hover, hot corners, click-to-focus and the grabs keep running
    /// off the unfiltered pick; only the delivery is withheld.
    pub(crate) fn wl_pointer_under(
        &self,
        under: Option<(FocusTarget, Point<f64, Logical>)>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        let Some(tool) = self.pointer_pen_tool() else {
            return under;
        };
        // A drag hands `under` to `wl_data_device` as the drop target, a
        // stream the pen has no tablet-v2 counterpart for.
        if pointer_drags(&self.seat.get_pointer().unwrap()) {
            return under;
        }
        under.filter(|(focus, _)| !focus.takes_tool(&tool))
    }

    /// `under` as the live grab, if any, will hand it to the client; see
    /// [`PointerGrabKind`].
    fn delivered_focus(
        &self,
        pointer: &PointerHandle<DriftWm>,
        grab: PointerGrabKind,
        under: Option<(FocusTarget, Point<f64, Logical>)>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        match grab {
            PointerGrabKind::Free => under,
            PointerGrabKind::Popup => {
                let popup = self.popup_grab.as_ref()?.grab.current_grab()?;
                let popup_id = popup.wl_surface()?.id();
                under.filter(|(focus, _)| focus.0.id().same_client_as(&popup_id))
            }
            PointerGrabKind::Click => {
                let start = pointer.grab_start_data()?.focus?.0;
                under.filter(|(focus, _)| *focus == start)
            }
            PointerGrabKind::Other => None,
        }
    }

    /// Whether `focus` belongs to a window whose committed rect is transient —
    /// a fullscreen entry the client has not answered, or an owed recenter —
    /// with `canvas_pos` inside the rect it is heading for. Resolved through
    /// the surface's toplevel: pointer focus is often a subsurface.
    fn focus_holds_through_transition(
        &self,
        focus: &FocusTarget,
        canvas_pos: Point<f64, Logical>,
    ) -> bool {
        let Some(window) = self.window_for_surface_root(&focus.0) else {
            return false;
        };
        let Some(root) = window.wl_surface() else {
            return false;
        };
        let element = StageWindow::Client(window.clone());
        let Some(position) = self.stage.position_of(&element) else {
            return false;
        };
        let destination = if let Some(output) = self.find_fullscreen_output_for_surface(&root) {
            let awaiting = self
                .stage
                .fullscreen_on(&output.name())
                .and_then(|entry| entry.awaiting_size);
            if awaiting != Some(window.geometry().size) {
                return false;
            }
            Rectangle::new(position, crate::state::output_logical_size(&output))
        } else if let Some(owed) = self.pending_recenter.get(&root.id()) {
            let size = crate::state::configured_window_size(&window);
            let bar = self.window_ssd_bar(&window);
            Rectangle::new(
                crate::state::frame_loc_for_center(owed.target_center, size, bar),
                size,
            )
        } else {
            return false;
        };
        destination.to_f64().contains(canvas_pos)
    }

    /// Re-pick pointer focus at the cursor's current location and deliver what
    /// changed — the pull. Runs once per event-loop iteration and once per
    /// rendered frame after the animation tick, so no scene change has to
    /// remember to call it. A handler about to act on pointer focus may call
    /// it to make focus current at that boundary; nothing calls it *because*
    /// it changed the scene.
    pub(crate) fn refresh_pointer_focus(&mut self) {
        self.repick_pointer_focus();
        self.release_stranded_constraint();
    }

    fn repick_pointer_focus(&mut self) {
        if self.session_lock.is_locked() {
            return;
        }
        let pointer = self.seat.get_pointer().unwrap();
        // Never through a grab that supplies its own focus and does work in
        // `motion` (a move grab's `apply_move` and edge pan): real input and the
        // carried motion in `warp_pointer` drive those, and the first pull after
        // the release repicks. A popup grab forwards what it is handed and does
        // nothing else while live, so a menu keeps its hover state as things
        // move under a stationary cursor. Once ended, driftwm's own teardown
        // runs first — smithay's would unset the keyboard grab and rewrite
        // keyboard focus from inside the pointer dispatch — and the pick then
        // goes through the dead grab, so the focus it restores is this pick,
        // not the one before the scene changed.
        let mut grab = self.pointer_grab_kind(&pointer);
        if grab == PointerGrabKind::Popup
            && self.popup_grab.as_ref().is_some_and(|g| g.grab.has_ended())
        {
            let serial = SERIAL_COUNTER.next_serial();
            self.tear_down_popup_grab();
            // The grab held keyboard focus on the popup, and unsetting it
            // restores nothing; re-derive so keys reach the toplevel again.
            self.update_keyboard_focus(serial);
            grab = self.pointer_grab_kind(&pointer);
        }
        if matches!(grab, PointerGrabKind::Other | PointerGrabKind::Click) {
            return;
        }
        let canvas_pos = pointer.current_location();
        let screen_pos = driftwm::canvas::canvas_to_screen(
            driftwm::canvas::CanvasPos(canvas_pos),
            self.camera(),
            self.zoom(),
        )
        .0;
        let old_focus = pointer.current_focus();
        // A fullscreen entry, or an exit from fullscreen, fit or fill, moves a
        // window before the client commits at the new size, so for a few
        // frames its committed rect is the old size at the new position.
        // Delivering against that would un-seat the surface the move put under
        // the cursor — dropping a game's lock — only to re-seat it a frame
        // later. The pick runs regardless: it writes `pointer_over_layer`,
        // which the press and axis paths read before focus. A screen-space
        // target over the destination rect is real and owes its enter, so it
        // releases the hold. That flag also covers Bottom/Background layers,
        // which sit beneath windows — safe only because the fullscreen cull
        // keeps them out of the pick on entry, and on exit the still-committed
        // fullscreen rect wins first. The constraint pass needs no fresh
        // delivery.
        let under = self.pointer_focus_under_pick(screen_pos, canvas_pos);
        let holds = !self.pointer_over_screen_space
            && old_focus
                .as_ref()
                .is_some_and(|focus| self.focus_holds_through_transition(focus, canvas_pos));
        if holds {
            self.update_pointer_constraint(old_focus);
            return;
        }
        // Withheld before the compare, which has to weigh what the dispatch
        // below would deliver, or every pull over the pen's client re-sends.
        let under = self.wl_pointer_under(under);
        let delivered = self.delivered_focus(&pointer, grab, under.clone());
        let focus_unchanged = delivered.as_ref().map(|(focus, _)| focus) == old_focus.as_ref();
        let lock_held = self.pointer_constraint_locked()
            && (focus_unchanged || {
                let constraining = |focus: Option<&FocusTarget>| {
                    focus
                        .and_then(|f| find_constraint(&f.0, &pointer))
                        .map(|(s, _)| s)
                };
                let old_constraining = constraining(old_focus.as_ref());
                old_constraining.is_some()
                    && old_constraining == constraining(delivered.as_ref().map(|(f, _)| f))
            });
        // A lock still holding the surface under the cursor has nothing to
        // re-seat, and the motion below would read as a jump the client never
        // made: the lock freezes the cursor while `cursor_position_hint` keeps
        // moving it silently. A scene change that slid something *else* under
        // the cursor strands the lock, so that falls through to clear it.
        // Confines are excluded — that cursor really moves, and suppressing the
        // re-seat would leave it measured against a stale surface origin.
        if lock_held {
            return;
        }
        // Compare the whole basis of the delivery — target, surface origin and
        // the surface-local point all three. The local point alone is not
        // enough: `set_location` advances the cursor with no event, so an
        // unchanged origin does not mean an unchanged delivery, and conversely a
        // window carrying the cursor with it (a fullscreen re-centre) preserves
        // the local point while moving the origin. That case still owes a motion
        // — smithay caches the origin next to the focus and `DefaultGrab` copies
        // it into the grab it installs on the next press, so skipping would let
        // a whole drag arrive measured against a dead origin.
        //
        // Exact float equality on purpose: when both sides shift by the same
        // delta the difference is an ulp, and erring toward a redundant motion
        // is the safe direction, so an epsilon would only buy suppressed sends
        // the client is owed.
        let delivery = delivered
            .as_ref()
            .map(|(focus, origin)| (focus.clone(), *origin, canvas_pos - *origin));
        // `focus_unchanged` is load-bearing, not belt-and-braces. `None` in the
        // record is overloaded — nothing under the cursor, nothing recorded yet,
        // *and* "the last dispatch went through a grab" — so the delivery
        // comparison alone reads as redundant in a case that is anything but: a
        // press-drag-release over a window blanks the record, and if that window
        // then closes with the cursor over bare canvas, both sides are `None`
        // while smithay still holds focus on the dead surface. Skipping there
        // routes the next press into a destroyed surface, which is the whole
        // reason this function exists. Do not drop the conjunct.
        //
        // `under` too: the popup grab filters a foreign surface to `None`, so
        // the delivery stays `None` while that surface moves away, but
        // smithay's `unset_grab` restores focus from `pending_focus` — the raw
        // `under` last given to `pointer.motion` — and would re-enter it for
        // one flush. A `None`-for-`None` dispatch through the grab puts
        // nothing on the wire.
        let redundant = focus_unchanged
            && delivery == self.last_pointer_delivery
            && under == self.last_pointer_under;
        if !redundant {
            let serial = SERIAL_COUNTER.next_serial();
            let time = crate::input::monotonic_msec();
            self.dispatch_pointer_motion(under, canvas_pos, serial, time);
            pointer.frame(self);
        }
        // Cheap, and load-bearing on the skip path: a persistent confine whose
        // region is re-set around the parked cursor becomes armable with no
        // delivery change, and nothing else re-evaluates it.
        self.update_pointer_constraint(old_focus);
        // Sloppy focus has its own pull, for the case the delivery dedup above
        // cannot see: a pan or a zoom slides a different window under a cursor
        // that never moves, so nothing dispatches, yet under
        // `focus_follows_mouse` the keyboard focus owes a move to it. Gated on
        // the viewport, so only a camera that actually moved pays the walk — the
        // pick above has already refreshed `pointer_over_layer`, which this
        // reads. Reached from here rather than from the camera-move sites for
        // the reason this function exists at all: there is no chokepoint a pan
        // has to pass through.
        //
        // The second conjunct keeps a navigation that focused the window it
        // pans to from losing the keyboard on the way there: the camera move
        // that `center-nearest`, `focus-center`, Alt-Tab, an activation or
        // `msg focus` makes is in service of the focus they just set, not a
        // viewport the user is looking around in. A pull it holds back still
        // stamps the view, so a later restore re-checks only what moves after
        // it, never the navigation's own move.
        let view = Some((self.camera(), self.zoom()));
        if self.hover_viewport != view {
            if self.hover_follows_camera {
                self.maybe_hover_focus(canvas_pos);
            } else {
                self.hover_viewport = view;
            }
        }
        // A second z-order walk that can re-rasterise a title bar, so only when
        // something changed or an affordance is in play: pick mode flips with
        // the zoom and no pointer motion, and a latched affordance has to clear
        // on the frame that steps back above the threshold, which already reads
        // `pick_mode() == false` — hence the bare bool as the second disjunct.
        if !redundant || self.pick_mode() || self.cursor.decoration_cursor {
            self.update_decoration_cursor(canvas_pos);
        }
    }

    /// Pointer focus while locked: `output`'s lock surface at a zero origin,
    /// since the locked handlers hand it screen coords it can use as-is.
    /// `None` on an output the lock client has not put a surface on yet.
    fn lock_surface_focus(
        &self,
        output: &smithay::output::Output,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.lock_surfaces.get(output).map(|ls| {
            (
                FocusTarget(ls.wl_surface().clone()),
                Point::from((0.0, 0.0)),
            )
        })
    }

    fn on_pointer_motion_absolute<I: InputBackend>(
        &mut self,
        event: I::PointerMotionAbsoluteEvent,
    ) {
        // Real pointer motion restores the cursor that touch input hid.
        self.cursor.hidden_by_touch = false;
        self.pointer_pen = None;
        let output = match self.active_output() {
            Some(o) => o,
            None => return,
        };
        let Some(output_geo) = self.space.output_geometry(&output) else {
            return;
        };

        let screen_pos = event_screen_pos::<I, _>(&output, output_geo.size, &event);

        // When locked, pointer only targets the lock surface
        if self.session_lock.is_locked() {
            let serial = SERIAL_COUNTER.next_serial();
            let time = Event::time_msec(&event);
            let focus = self.lock_surface_focus(&output);
            let pointer = self.seat.get_pointer().unwrap();
            self.dispatch_pointer_motion(focus, screen_pos, serial, time);
            pointer.frame(self);
            return;
        }

        let canvas_pos = screen_to_canvas(ScreenPos(screen_pos), self.camera(), self.zoom()).0;
        let serial = SERIAL_COUNTER.next_serial();
        let time = Event::time_msec(&event);
        self.dispatch_absolute_motion(&output, screen_pos, canvas_pos, serial, time);
    }

    /// The shared tail of every absolute motion that moves the seat pointer:
    /// focus cascade, pick promotion, dispatch, and the per-motion side
    /// effects, in the order they have to run. Returns the pick, which the
    /// tablet path forwards on tablet-v2; it is not what `wl_pointer` saw,
    /// since a pen withholds that from a client that takes the tool.
    ///
    /// Both callers route through here on purpose: a second copy of this
    /// sequence silently falls behind it.
    pub(crate) fn dispatch_absolute_motion(
        &mut self,
        output: &smithay::output::Output,
        screen_pos: Point<f64, smithay::utils::Logical>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
        serial: Serial,
        time: u32,
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        let pointer = self.seat.get_pointer().unwrap();
        let old_focus = pointer.current_focus();
        let under = self.pointer_focus_under_pick(screen_pos, canvas_pos);
        // Promote an armed pick to a move once the drag clears the slop. Before
        // pointer.motion so the freshly installed grab receives this event.
        self.maybe_promote_pick(canvas_pos);
        self.dispatch_pointer_motion(under.clone(), canvas_pos, serial, time);
        pointer.frame(self);
        self.update_decoration_cursor(canvas_pos);
        self.update_pointer_constraint(old_focus);
        self.check_hot_corners(output, screen_pos);
        self.maybe_hover_focus(canvas_pos);
        self.refresh_cursor_edge_pan();
        under
    }

    /// Handle relative pointer motion (libinput mice/trackpads).
    /// Multi-monitor aware: converts to layout space for output crossing,
    /// then to target output's canvas coords.
    fn on_pointer_motion_relative<I: InputBackend>(&mut self, event: I::PointerMotionEvent) {
        // Real pointer motion restores the cursor that touch input hid.
        self.cursor.hidden_by_touch = false;
        self.pointer_pen = None;
        // When locked, pointer only targets the lock surface
        if self.session_lock.is_locked() {
            let Some(output) = self.active_output() else {
                return;
            };
            let output_size = crate::state::output_logical_size(&output);
            let pointer = self.seat.get_pointer().unwrap();
            let old_pos = pointer.current_location();
            let delta = event.delta();
            // Screen-space while locked, and nothing else bounds it. The
            // unlocked path clamps via the output it lands on; here there is no
            // such lookup, so a mouse would walk the cursor off the output with
            // no absolute event ever coming to put it back.
            let new_pos = clamp_to_output(
                ScreenPos((old_pos.x + delta.x, old_pos.y + delta.y).into()),
                output_size,
            )
            .0;
            let serial = SERIAL_COUNTER.next_serial();
            let time = Event::time_msec(&event);
            let focus = self.lock_surface_focus(&output);
            self.dispatch_pointer_motion(focus, new_pos, serial, time);
            pointer.frame(self);
            return;
        }

        let pointer = self.seat.get_pointer().unwrap();
        let old_canvas = pointer.current_location();
        let serial = SERIAL_COUNTER.next_serial();
        let time = Event::time_msec(&event);
        let delta = event.delta();

        // Pointer lock: freeze position, only send relative motion
        if let Some(focus) = pointer.current_focus() {
            let locked = find_constraint(&focus.0, &pointer)
                .is_some_and(|(_, s)| s.active && s.kind == ConstraintKind::Locked);
            if locked {
                let origin = window_origin_for_surface(self, &focus.0).unwrap_or(old_canvas);
                pointer.relative_motion(
                    self,
                    Some((focus, origin)),
                    &RelativeMotionEvent {
                        delta,
                        delta_unaccel: event.delta_unaccel(),
                        utime: Event::time(&event),
                    },
                );
                pointer.frame(self);
                return;
            }
        }

        // A confined pointer (e.g. a fullscreen game in its menu/inventory) must
        // not leave its surface or region. Capture the active confine now; the
        // prevent check after the new position is computed rejects an offending
        // move rather than clamping it — clamping to a region's bounding box
        // would let the cursor slip onto another output, after which the
        // constraint can never re-establish.
        let confined: Option<(FocusTarget, Option<RegionAttributes>)> =
            pointer.current_focus().and_then(|focus| {
                let (constraining_surface, snapshot) = find_constraint(&focus.0, &pointer)?;
                if !snapshot.active || snapshot.kind != ConstraintKind::Confined {
                    return None;
                }
                let region = snapshot.region;
                // A confine only restricts motion while the pointer is inside its
                // region; if it's currently outside, leave this motion free so it
                // can move back in — the same gate activation uses.
                if let Some(region) = &region
                    && let Some(origin) = window_origin_for_surface(self, &constraining_surface)
                    && !region.contains((old_canvas - origin).to_i32_round())
                {
                    return None;
                }
                Some((focus, region))
            });

        let cur_output = match self.active_output() {
            Some(o) => o,
            None => return,
        };

        // Read current output's state
        let (cur_camera, cur_zoom, cur_layout_pos) = {
            let os = crate::state::output_state(&cur_output);
            (os.camera, os.zoom, os.layout_position)
        };

        let output_size = crate::state::output_logical_size(&cur_output);

        // Convert old canvas pos to screen pos, add layout_position → old layout pos
        let old_screen = driftwm::canvas::canvas_to_screen(
            driftwm::canvas::CanvasPos(old_canvas),
            cur_camera,
            cur_zoom,
        )
        .0;
        let old_layout: Point<f64, smithay::utils::Logical> = Point::from((
            old_screen.x + cur_layout_pos.x as f64,
            old_screen.y + cur_layout_pos.y as f64,
        ));

        // Add delta to get new layout pos (libinput deltas are logical pixels = layout space)
        let new_layout: Point<f64, smithay::utils::Logical> =
            (old_layout.x + delta.x, old_layout.y + delta.y).into();

        // Find target output at new layout pos. A confined pointer is pinned to
        // its current output — it must never cross to one whose camera views a
        // different canvas region, after which the confine could never
        // re-establish. The reject below keeps it inside its surface in this
        // output's coordinate space.
        let (target_output, screen_pos) = if confined.is_none()
            && let Some(target) = self.output_at_layout_pos(new_layout)
        {
            if target != cur_output {
                // Cross to target output
                let target_lp = crate::state::output_state(&target).layout_position;
                let target_screen: Point<f64, smithay::utils::Logical> = (
                    new_layout.x - target_lp.x as f64,
                    new_layout.y - target_lp.y as f64,
                )
                    .into();
                (target, target_screen)
            } else {
                // Same output — compute screen pos within it
                let screen: Point<f64, smithay::utils::Logical> = (
                    new_layout.x - cur_layout_pos.x as f64,
                    new_layout.y - cur_layout_pos.y as f64,
                )
                    .into();
                (cur_output.clone(), screen)
            }
        } else {
            // No output at new pos, or a confined pointer staying put →
            // clamp to the current output.
            let clamped = clamp_to_output(
                ScreenPos((old_screen.x + delta.x, old_screen.y + delta.y).into()),
                output_size,
            )
            .0;
            (cur_output.clone(), clamped)
        };

        // Convert target-output-local screen pos to canvas via target's camera/zoom
        let (target_camera, target_zoom) = {
            let os = crate::state::output_state(&target_output);
            (os.camera, os.zoom)
        };
        let canvas_pos =
            driftwm::canvas::screen_to_canvas(ScreenPos(screen_pos), target_camera, target_zoom).0;

        let prev_focused_output = self.focused_output.clone();
        let prev_pointer_over_layer = self.pointer_over_layer;
        self.focused_output = Some(target_output.clone());

        let old_focus = pointer.current_focus();
        // Compute the focus once and use it for both motion and relative_motion,
        // so zwp_relative_pointer clients agree with wl_pointer about the target
        // surface — otherwise relative motion lands on a window underneath a
        // layer surface while wl_pointer.motion lands on the layer.
        let under = self.pointer_focus_under_pick(screen_pos, canvas_pos);

        // Reject a confined move that would leave the surface or its region:
        // forward only the relative delta (the app still tracks motion) and hold
        // the absolute cursor in place, so it can't cross to another output and
        // strand the constraint.
        if let Some((focus, region)) = &confined {
            let constraining_origin = find_constraint(&focus.0, &pointer)
                .and_then(|(c_surf, _)| window_origin_for_surface(self, &c_surf));
            let origin = constraining_origin.or_else(|| window_origin_for_surface(self, &focus.0));
            let leaves_surface = match under.as_ref() {
                Some((f, _)) => {
                    let old_c = find_constraint(&focus.0, &pointer).map(|(s, _)| s);
                    let new_c = find_constraint(&f.0, &pointer).map(|(s, _)| s);
                    match (old_c, new_c) {
                        (Some(o), Some(n)) => o != n,
                        _ => f.0 != focus.0,
                    }
                }
                None => true,
            };
            let leaves_region = match (region, origin) {
                (Some(region), Some(origin)) => {
                    !region.contains((canvas_pos - origin).to_i32_round())
                }
                // No region, or the confined surface's origin can't be located
                // (a confine not owned by a space window) — fall back to the
                // surface check rather than freeze the cursor.
                _ => false,
            };
            if leaves_surface || leaves_region {
                self.focused_output = prev_focused_output;
                self.pointer_over_layer = prev_pointer_over_layer;
                pointer.relative_motion(
                    self,
                    Some((focus.clone(), origin.unwrap_or(old_canvas))),
                    &RelativeMotionEvent {
                        delta,
                        delta_unaccel: event.delta_unaccel(),
                        utime: Event::time(&event),
                    },
                );
                pointer.frame(self);
                return;
            }
        }

        // Promote an armed pick to a move once the drag clears the slop. Before
        // pointer.motion so the freshly installed grab receives this event.
        self.maybe_promote_pick(canvas_pos);
        self.dispatch_pointer_motion(under.clone(), canvas_pos, serial, time);
        pointer.relative_motion(
            self,
            under,
            &RelativeMotionEvent {
                delta,
                delta_unaccel: event.delta_unaccel(),
                utime: Event::time(&event),
            },
        );
        pointer.frame(self);
        self.update_decoration_cursor(canvas_pos);
        self.update_pointer_constraint(old_focus);
        self.check_hot_corners(&target_output, screen_pos);
        self.maybe_hover_focus(canvas_pos);
        self.refresh_cursor_edge_pan();
    }

    /// Cursor edge-pan: recompute the velocity from the cursor's *current*
    /// position every frame, rather than latching it on pointer-motion events.
    ///
    /// Re-evaluating from position each frame makes the pan speed stable — the
    /// same whether the cursor rests against the edge or is actively shoved into
    /// it. (A per-motion latch goes stale the instant the cursor stops, so a
    /// resting cursor would keep whatever speed the last motion event sampled,
    /// while a continuously-pushed one stays at full speed: pushing felt
    /// faster.) The speed is constant within the zone, not ramped by depth, so
    /// pushing deeper never speeds it up either — a steady glide, like a game's
    /// screen-edge scroll.
    ///
    /// Only the output the cursor is on is ever armed; every other output is
    /// disarmed, so a monitor the cursor leaves stops panning immediately
    /// instead of drifting on its own.
    pub(super) fn refresh_cursor_edge_pan(&mut self) {
        // A cursor left resting in an edge zone would otherwise re-arm the pan
        // every frame and slide the camera around under the lock surface,
        // warping the pointer as it goes. `lock` clears the velocity once; this
        // is what keeps it cleared.
        if self.session_lock.is_locked() {
            return;
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        // During a grab (e.g. window move) the grab owns edge_pan_velocity.
        if pointer.is_grabbed() {
            return;
        }
        // A touch window-move owns edge_pan_velocity too; don't let the resting
        // (hidden) cursor's position overwrite it.
        if self.seat.get_touch().is_some_and(|t| t.is_grabbed()) {
            return;
        }
        if !self.cursor_edge_pan {
            return;
        }

        let active = self.active_output();
        let outputs: Vec<_> = self.space.outputs().cloned().collect();
        for o in &outputs {
            if active.as_ref() != Some(o) {
                self.clear_edge_pan(o);
            }
        }

        let Some(output) = active else {
            return;
        };
        // A fullscreen window owns the whole viewport — edge-panning the camera
        // out from under it just breaks the fullscreen surface.
        if self.is_output_fullscreen(&output) {
            self.clear_edge_pan(&output);
            return;
        }

        let (camera, zoom) = {
            let os = crate::state::output_state(&output);
            (os.camera, os.zoom)
        };
        let canvas_pos = pointer.current_location();
        let screen_pos =
            driftwm::canvas::canvas_to_screen(driftwm::canvas::CanvasPos(canvas_pos), camera, zoom)
                .0;

        // Floating bars/docks may reserve no exclusive zone, so there's nothing
        // to measure against -- hit-test directly instead, or hovering the bar
        // to click it also pans and fights the click with pointer warps.
        // Only Top/Overlay: Background/Bottom usually hold a full-output
        // wallpaper surface, which would match everywhere and kill cursor-pan.
        //
        // surface_under() on every surface rather than a bare layer_under():
        // a bar often spans the full width while only drawing a few clusters,
        // and a pass-through overlay's bbox may cover a bar beneath it — the
        // input regions make this exactly "would a click here hit a bar?".
        let over_layer_surface = [WlrLayer::Top, WlrLayer::Overlay].iter().any(|&layer| {
            self.layers_on_sorted(&output, layer)
                .iter()
                .any(|(surface, geo)| {
                    let surface_local = screen_pos - geo.loc.to_f64();
                    surface
                        .surface_under(surface_local, WindowSurfaceType::ALL)
                        .is_some()
                })
        });
        if over_layer_surface {
            self.clear_edge_pan(&output);
            return;
        }
        let usable = layer_map_for_output(&output).non_exclusive_zone();
        let velocity = cursor_edge_pan_velocity(
            screen_pos,
            usable,
            self.config.edge_pan_cursor_zone,
            self.config.edge_pan_max,
        );
        self.update_edge_pan_request(&output, velocity, screen_pos);
    }

    /// Update cursor icon based on what decoration area the pointer is over.
    /// Called after pointer motion to set resize/pointer cursors for SSD areas.
    /// `pub(crate)` so the pull can refresh the pick affordance on
    /// zoom-driven frames that no pointer motion covers.
    pub(crate) fn update_decoration_cursor(
        &mut self,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) {
        use smithay::input::pointer::{CursorIcon, CursorImageStatus};
        // An active grab (incl. a promoted pick move showing Grabbing) owns the
        // cursor icon.
        if self.cursor.grab_cursor {
            return;
        }
        // Pick mode: the whole body of a canvas window / stand-in is a click
        // target, so advertise it with a Pointer cursor and suppress the
        // chrome hit-test below, which would otherwise show a resize/close
        // cursor over a target that only picks or moves — a visible lie. Placed
        // before the pointer_over_layer return so the clear arm still runs over
        // empty canvas backed by a Background layer, killing the affordance latch
        // (the early return would skip the only code that clears it). Falls
        // through — not returns — with no pick target, so layer-surface and
        // pinned-window cursors served past the returns below keep working.
        if self.pick_mode() {
            let over_pick_target = self.pick_target_under(canvas_pos).is_some();
            if over_pick_target {
                self.cursor.decoration_cursor = true;
                self.cursor.cursor_status = CursorImageStatus::Named(CursorIcon::Pointer);
                self.clear_all_close_hovered();
                return;
            }
            if self.cursor.decoration_cursor {
                self.cursor.decoration_cursor = false;
                self.cursor.cursor_status = CursorImageStatus::default_named();
                self.clear_all_close_hovered();
            }
        }
        if self.pointer_over_layer {
            return;
        }
        // Pinned windows are screen-space; check them first (they're above
        // normal windows), then fall back to the canvas decoration hit-test.
        let screen_pos = driftwm::canvas::canvas_to_screen(
            driftwm::canvas::CanvasPos(canvas_pos),
            self.camera(),
            self.zoom(),
        )
        .0;
        // Resolve the decoration key + region from a pinned window (screen
        // space, always a client) or the canvas hit-test (client or suspended).
        let hit: Option<(DecorationKey, DecorationHit)> =
            match self.pinned_decoration_under(screen_pos) {
                PinnedChrome::Hit(window, h) => window
                    .wl_surface()
                    .map(|s| (DecorationKey::Surface(s.id()), h)),
                // The pin owns this point but its chrome doesn't. Answer nothing
                // rather than falling through: the canvas walk skips pins, so it
                // would hand back the chrome of a window drawn *behind* this one.
                PinnedChrome::Covered => None,
                PinnedChrome::Miss => {
                    self.decoration_under(canvas_pos)
                        .and_then(|(target, h)| match target {
                            DecoTarget::Client(w) => {
                                w.wl_surface().map(|s| (DecorationKey::Surface(s.id()), h))
                            }
                            DecoTarget::Suspended(s) => Some((DecorationKey::Suspended(s.id), h)),
                        })
                }
            };
        match hit {
            Some((key, DecorationHit::CloseButton)) => {
                self.cursor.decoration_cursor = true;
                self.cursor.cursor_status = CursorImageStatus::Named(CursorIcon::Pointer);
                self.set_close_hovered_key(&key, true);
            }
            Some((key, DecorationHit::ResizeBorder(edge))) => {
                self.cursor.decoration_cursor = true;
                self.cursor.cursor_status =
                    CursorImageStatus::Named(crate::input::pointer::resize_cursor(edge));
                self.set_close_hovered_key(&key, false);
            }
            // The label relaunches on click — a pointer cursor advertises it.
            Some((key, DecorationHit::Label)) => {
                self.cursor.decoration_cursor = true;
                self.cursor.cursor_status = CursorImageStatus::Named(CursorIcon::Pointer);
                self.set_close_hovered_key(&key, false);
            }
            Some((key, DecorationHit::TitleBar | DecorationHit::Body)) => {
                self.cursor.decoration_cursor = true;
                self.cursor.cursor_status = CursorImageStatus::default_named();
                self.set_close_hovered_key(&key, false);
            }
            None => {
                if self.cursor.decoration_cursor {
                    self.cursor.decoration_cursor = false;
                    self.cursor.cursor_status = CursorImageStatus::default_named();
                    self.clear_all_close_hovered();
                }
            }
        }
    }

    /// Set the close button hover state for a decoration entry (client surface
    /// or suspended window), re-rendering the title bar if it changed.
    fn set_close_hovered_key(&mut self, key: &DecorationKey, hovered: bool) {
        if let Some(deco) = self.decorations.get_mut(key)
            && deco.close_hovered != hovered
        {
            deco.close_hovered = hovered;
            deco.title_bar = crate::decorations::render_title_bar(
                deco.width,
                deco.focused,
                hovered,
                deco.scale,
                &deco.title,
                deco.pinned,
                deco.corner_radius,
                &self.config.decorations,
            );
        }
    }

    /// Clear close button hover on all decorations (when leaving decoration areas).
    fn clear_all_close_hovered(&mut self) {
        for deco in self.decorations.values_mut() {
            if deco.close_hovered {
                deco.close_hovered = false;
                deco.title_bar = crate::decorations::render_title_bar(
                    deco.width,
                    deco.focused,
                    false,
                    deco.scale,
                    &deco.title,
                    deco.pinned,
                    deco.corner_radius,
                    &self.config.decorations,
                );
            }
        }
    }
}

#[cfg(test)]
mod hot_corner_tests {
    use super::{HotCorner, advance_hot_corner_latch};

    #[test]
    fn suppressed_entry_stays_latched_until_pointer_leaves() {
        let mut latched = None;

        // The caller may suppress this returned entry, but the location latch
        // has already advanced and motion within the corner is not a new entry.
        assert_eq!(
            advance_hot_corner_latch(&mut latched, Some(HotCorner::TopLeft)),
            Some(HotCorner::TopLeft)
        );
        assert_eq!(latched, Some(HotCorner::TopLeft));
        assert_eq!(
            advance_hot_corner_latch(&mut latched, Some(HotCorner::TopLeft)),
            None
        );

        assert_eq!(advance_hot_corner_latch(&mut latched, None), None);
        assert_eq!(latched, None);
        assert_eq!(
            advance_hot_corner_latch(&mut latched, Some(HotCorner::TopLeft)),
            Some(HotCorner::TopLeft)
        );
    }

    #[test]
    fn moving_directly_to_another_corner_is_a_new_entry() {
        let mut latched = Some(HotCorner::TopLeft);

        assert_eq!(
            advance_hot_corner_latch(&mut latched, Some(HotCorner::TopRight)),
            Some(HotCorner::TopRight)
        );
        assert_eq!(latched, Some(HotCorner::TopRight));
    }
}
