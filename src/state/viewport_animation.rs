//! Per-output camera motion: scroll momentum, edge pan, and the camera and
//! zoom animations, plus the [`DriftWm::tick_all_animations`] turn that drives
//! them from the event loop.
//!
//! Carries a second, unrelated subject that belongs in `src/input/`:
//! `apply_key_repeat`, the pointer group (`focus_under`,
//! `pointer_constraint_active`, `pointer_constraint_locked`, `locked_to`,
//! `cursor_over_surface`, `warp_pointer`), and
//! `check_exec_cursor_timeout`. They are here because they were already in
//! `animation.rs` when its window half was split off, and are pending
//! relocation — the module name does not describe them.

use std::time::{Duration, Instant};

use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::{Logical, Point};

use driftwm::canvas::{self, CanvasPos};
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;

use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use super::{DriftWm, FocusTarget, output_state};
use crate::input::actions::ZoomStepKind;
use crate::input::constraint::{ConstraintKind, deactivate_constraint, find_constraint};

/// How long after the last pan event momentum auto-launches, covering touchpads
/// that don't send AxisStop on finger lift.
///
/// Also what the client half of the scroll damping takes as "the fingers
/// stopped" (`src/input/pointer.rs`): past this much silence the canvas has
/// already launched its fling and cleared its tracker, so a client that is
/// still holding the gesture's speed would fling out of step with the canvas.
pub(crate) const MOMENTUM_LAUNCH_DELAY: Duration = Duration::from_millis(50);

/// Screen px per second that one unit of edge-pan speed covers.
const EDGE_PAN_PX_PER_SEC_PER_UNIT: f64 = 180.0;

impl DriftWm {
    /// Stop `output`'s camera flight where it stands: both targets, the zoom
    /// anchor they lerp around, and any momentum still feeding them.
    /// `overview_return` deliberately survives — it is a place to go back to,
    /// not a motion.
    pub(crate) fn cancel_animations_on(&mut self, output: &Output) {
        {
            let mut os = output_state(output);
            os.camera_target = None;
            os.zoom_target = None;
            os.zoom_animation_anchor = None;
            os.momentum.stop();
        }
        self.disarm_momentum_launch_on(&output.name());
    }

    /// Drop a pending momentum auto-launch, but only the one stored for
    /// `output_name`. The deadline is per-output, so an unconditional clear
    /// would let a cancel or a finger lift on one screen swallow a launch still
    /// pending on another.
    fn disarm_momentum_launch_on(&mut self, output_name: &str) {
        if self
            .momentum_deadline
            .as_ref()
            .is_some_and(|(_, name)| name == output_name)
        {
            self.momentum_deadline = None;
        }
    }

    /// [`Self::cancel_animations_on`] for every output. What a grab install
    /// needs: the cancel runs once, but `focused_output` keeps moving after it,
    /// so a flight left running on another output becomes the active one mid-grab.
    pub(crate) fn cancel_animations_everywhere(&mut self) {
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            self.cancel_animations_on(&output);
        }
    }

    /// Frame-rate independent lerp factor for smooth animations.
    /// Returns how much of the remaining distance to cover this frame.
    fn animation_factor(&self, dt: Duration) -> f64 {
        let base = self.config.camera_speed;
        let dt_secs = dt.as_secs_f64();
        1.0 - (1.0 - base).powf(dt_secs * 60.0)
    }

    /// Fire held compositor action if repeat delay/rate has elapsed.
    pub fn apply_key_repeat(&mut self) {
        let Some((_, ref action, next_fire)) = self.held_action else {
            return;
        };
        let now = std::time::Instant::now();
        if now < next_fire {
            return;
        }
        let action = action.clone();
        let rate_interval = Duration::from_millis(1000 / self.config.repeat_rate.max(1) as u64);
        self.held_action.as_mut().unwrap().2 = now + rate_interval;
        self.execute_action_as(&action, ZoomStepKind::Repeat);
    }

    /// Compute focus target at the given canvas position, respecting whether
    /// the pointer is currently over a layer surface or a canvas window.
    fn focus_under(
        &self,
        canvas_pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        if self.pointer_over.is_layer() {
            let screen_pos =
                canvas::canvas_to_screen(CanvasPos(canvas_pos), self.camera(), self.zoom()).0;
            self.layer_surface_under(
                screen_pos,
                canvas_pos,
                &[
                    WlrLayer::Overlay,
                    WlrLayer::Top,
                    WlrLayer::Bottom,
                    WlrLayer::Background,
                ],
            )
        } else {
            // A resync landing on a stand-in must yield no focus, matching
            // pointer_focus_under — otherwise the hidden client gets a stray enter.
            if self.suspended_occludes(canvas_pos) {
                return None;
            }
            let window_hit = self.surface_under(canvas_pos, Some(false));
            // Pick mode: a canvas window under the pointer holds no pointer
            // focus, mirroring focus_cascade's pick guard, so every per-frame
            // resync agrees and can't hand the client its enter back. Widgets /
            // canvas layers / Bottom layers keep focus.
            if window_hit.is_some() && self.pick_mode() {
                return None;
            }
            window_hit
                .or_else(|| self.canvas_layer_under(canvas_pos))
                .or_else(|| self.surface_under(canvas_pos, Some(true)))
        }
    }

    /// Whether the focused surface holds an active pointer constraint. Motion
    /// to a locked surface reads as a phantom absolute move (snap-back).
    pub(crate) fn pointer_constraint_active(&self) -> bool {
        let pointer = self.seat.get_pointer().unwrap();
        pointer
            .current_focus()
            .is_some_and(|focus| find_constraint(&focus.0, &pointer).is_some_and(|(_, s)| s.active))
    }

    /// Whether `surface` is the focused surface (or its ancestor) and holds an active lock.
    pub(crate) fn locked_to(&self, surface: &WlSurface) -> bool {
        let pointer = self.seat.get_pointer().unwrap();
        pointer.current_focus().is_some_and(|focus| {
            find_constraint(&focus.0, &pointer).is_some_and(|(c_surf, s)| {
                s.active && s.kind == ConstraintKind::Locked && c_surf == *surface
            })
        })
    }

    /// Whether the focused surface holds an active *lock*, as opposed to a
    /// confine. Only a lock freezes the cursor, so only a lock makes an
    /// absolute motion a position the client never moved to.
    pub(crate) fn pointer_constraint_locked(&self) -> bool {
        let pointer = self.seat.get_pointer().unwrap();
        pointer.current_focus().is_some_and(|focus| {
            find_constraint(&focus.0, &pointer)
                .is_some_and(|(_, s)| s.active && s.kind == ConstraintKind::Locked)
        })
    }

    /// Whether the cursor currently sits over `surface`. Pointer focus alone
    /// can't answer that: [`Self::warp_pointer`] deactivates a constraint
    /// without re-seating focus (the pull does that later), so between the
    /// two the focused surface is one the cursor has already left.
    pub(crate) fn cursor_over_surface(&self, surface: &WlSurface) -> bool {
        let pointer = self.seat.get_pointer().unwrap();
        self.focus_under(pointer.current_location())
            .is_some_and(|(under, _)| {
                if under.0 == *surface {
                    return true;
                }
                let mut curr = under.0.clone();
                while let Some(parent) = smithay::wayland::compositor::get_parent(&curr) {
                    if parent == *surface {
                        return true;
                    }
                    curr = parent;
                }
                false
            })
    }

    /// Keep the cursor at the same screen position after a camera or zoom
    /// change. When a constraint is active, silently update the internal
    /// location (see [`Self::pointer_constraint_active`]).
    ///
    /// A pointer grab (window move/resize, edge-pan) drives its repositioning
    /// off this motion and needs every event, so send synchronously. Otherwise
    /// the cursor is free over a sliding canvas: update the internal location
    /// now (hit-testing stays correct) and leave the client-facing motion to the
    /// pull, which coalesces a pan's stream to one motion per frame.
    pub(crate) fn warp_pointer(&mut self, new_pos: Point<f64, Logical>) {
        // `new_pos` is canvas-space, but a locked session keeps screen coords in
        // `current_location` (the invariant `SessionLockHandler::lock` sets up),
        // so writing one here would strand the pointer at unlock. An output
        // hotplug is the reachable caller — the input and animation ones are all
        // gated already — and it has nothing to hold still: the lock surface is
        // screen-fixed, which is what a warp exists to preserve.
        if self.session_lock.is_locked() {
            return;
        }
        let pointer = self.seat.get_pointer().unwrap();

        if self.pointer_constraint_active() {
            // A camera warp can slide another surface under a screen-fixed
            // cursor, stranding input on a stale lock. Reactivates itself once
            // the cursor returns. Judged by the pull's own pick, the one that
            // sees a pinned window; the cursor lands on `new_pos` either way,
            // so the `pointer_over` the pick writes stands.
            let screen_pos =
                canvas::canvas_to_screen(CanvasPos(new_pos), self.camera(), self.zoom()).0;
            let under = self.pointer_focus_under_pick(screen_pos, new_pos);
            let same_surface_under_cursor = pointer.current_focus().is_some_and(|current| {
                under.as_ref().is_some_and(|(under, _)| {
                    if *under == current {
                        return true;
                    }
                    let current_c = find_constraint(&current.0, &pointer).map(|(s, _)| s);
                    let under_c = find_constraint(&under.0, &pointer).map(|(s, _)| s);
                    current_c.is_some() && current_c == under_c
                })
            });
            if same_surface_under_cursor {
                pointer.set_location(new_pos);
                return;
            }
            if let Some(focus) = pointer.current_focus() {
                if let Some((c_surf, _)) = find_constraint(&focus.0, &pointer) {
                    deactivate_constraint(&c_surf, &pointer);
                } else {
                    deactivate_constraint(&focus.0, &pointer);
                }
            }
        }

        if pointer.is_grabbed() {
            let under = self.focus_under(new_pos);
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            let time = crate::input::monotonic_time();
            self.dispatch_compositor_pointer_motion(under, new_pos, serial, time);
            pointer.frame(self);
            return;
        }

        pointer.set_location(new_pos);
    }

    /// During a touch window-move that has reached a screen edge, re-drive the
    /// move grab from the finger's fixed screen position after the camera has
    /// edge-panned, so the window keeps following the finger. Returns true if a
    /// touch move consumed the edge-pan for `output`.
    fn redrive_touch_edge_pan(&mut self, output: &Output) -> bool {
        let Some(tep) = self.touch_state.edge_pan.clone() else {
            return false;
        };
        if &tep.output != output {
            return false;
        }
        let (camera, zoom) = {
            let os = output_state(output);
            (os.camera, os.zoom)
        };
        let location = canvas::screen_to_canvas(canvas::ScreenPos(tep.screen_pos), camera, zoom).0;
        let Some(touch) = self.seat.get_touch() else {
            return false;
        };
        let time = crate::input::monotonic_time();
        touch.motion(
            self,
            None,
            &smithay::input::touch::MotionEvent {
                slot: tep.slot,
                location,
                time,
            },
        );
        touch.frame(self);
        true
    }

    /// Pan `output`'s camera by one edge-pan step. A zoom in flight rebuilds the
    /// camera from its anchor every tick, and a camera flight lerps it toward
    /// its target; either would pull the step straight back, so the anchor's
    /// canvas point and the target travel with the camera.
    fn edge_pan_camera_on(&mut self, output: &Output, canvas_delta: Point<f64, Logical>) {
        let (camera, zoom, anchor, target) = {
            let os = output_state(output);
            (
                os.camera,
                os.zoom,
                os.zoom_animation_anchor,
                os.camera_target,
            )
        };
        // A step that overflows f64 moves none of them, rather than some without
        // the others.
        if !canvas::is_finite_point(camera + canvas_delta)
            || anchor.is_some_and(|a| !canvas::is_finite_point(a.canvas + canvas_delta))
            || target.is_some_and(|t| !canvas::is_finite_point(t + canvas_delta))
        {
            return;
        }
        let step = if self.canvas_bounds().is_some() {
            let in_flight = anchor.is_some() || target.is_some();
            self.edge_pan_step_on(output, (camera, zoom), canvas_delta, in_flight)
        } else {
            canvas_delta
        };
        self.user_moved_camera();
        {
            let mut os = output_state(output);
            if let Some(anchor) = anchor {
                let mut moved = anchor;
                moved.canvas += step;
                // The wheel flight's copy of the anchor moves with it, so the
                // two still match.
                if let Some((wheel, wheel_zoom)) = os.wheel_zoom_flight
                    && wheel == anchor
                {
                    os.wheel_zoom_flight = Some((moved, wheel_zoom));
                }
                os.zoom_animation_anchor = Some(moved);
            }
            if let Some(target) = target {
                os.camera_target = Some(target + step);
            }
        }
        self.set_camera_on(output, camera + step);
    }

    /// The part of an edge-pan `delta` the camera rule lets `output`'s view
    /// take from `view`. While a flight is under way its anchor or target
    /// carries the step to the landing too, so the step must keep both on the
    /// canvas: the smaller one on each axis wins.
    fn edge_pan_step_on(
        &self,
        output: &Output,
        view: (Point<f64, Logical>, f64),
        delta: Point<f64, Logical>,
        in_flight: bool,
    ) -> Point<f64, Logical> {
        let allowed = |(camera, zoom): (Point<f64, Logical>, f64)| {
            self.hand_camera_on(output, (camera, zoom), camera + delta, zoom) - camera
        };
        let live = allowed(view);
        if !in_flight {
            return live;
        }
        let landing = allowed(self.landing_view_on(output));
        let smaller = |a: f64, b: f64| if a.abs() <= b.abs() { a } else { b };
        Point::from((smaller(live.x, landing.x), smaller(live.y, landing.y)))
    }

    /// Apply a viewport pan delta with momentum accumulation.
    /// Call this from any input path that should drift (scroll, click-drag, future gestures).
    /// Targets the active output (where the pointer is).
    /// `time_ms` is the libinput event timestamp (see [`canvas::VelocityTracker`]).
    ///
    /// Returns the delta the camera actually took, as [`Self::drift_pan_on`] does
    /// — zero when there is no output to pan.
    pub fn drift_pan(&mut self, delta: Point<f64, Logical>, time_ms: u32) -> Point<f64, Logical> {
        match self.active_output() {
            Some(output) => self.drift_pan_on(delta, time_ms, &output),
            None => Point::from((0.0, 0.0)),
        }
    }

    /// Apply a viewport pan delta on a specific output (for grabs pinned to an output).
    /// `time_ms` is the libinput event timestamp (see [`canvas::VelocityTracker`]).
    ///
    /// Returns the delta the camera actually took — zero on a fullscreen
    /// output, which refuses the pan. Callers that warp the pointer to hold
    /// the cursor against the camera must compensate by the returned delta,
    /// not the requested one, or the cursor drifts off the parked window.
    pub fn drift_pan_on(
        &mut self,
        delta: Point<f64, Logical>,
        time_ms: u32,
        output: &smithay::output::Output,
    ) -> Point<f64, Logical> {
        // Bypasses `set_camera_on`'s guard (this writes output_state directly),
        // so it needs its own: a pan in flight when fullscreen lands goes inert
        // rather than race that lock. `enter_fullscreen` already cleared the
        // velocity tracker, so release banks no fling either.
        if self.is_output_fullscreen(output) {
            return Point::from((0.0, 0.0));
        }
        let (camera, zoom) = {
            let os = output_state(output);
            (os.camera, os.zoom)
        };
        // A pan that overflows f64 is refused whole, kept out of the fling too.
        if !canvas::is_finite_point(camera + delta) {
            return Point::from((0.0, 0.0));
        }
        let to = self.hand_camera_on(output, (camera, zoom), camera + delta, zoom);
        let bounded = self.canvas_bounds().is_some();
        self.user_moved_camera();
        // Far out the camera's float grid swallows part of the delta, so the
        // step taken is read back rather than assumed.
        let moved = {
            let mut os = super::output_state(output);
            os.camera_target = None;
            os.zoom_target = None;
            os.zoom_animation_anchor = None;
            os.overview_return = None;
            let before = os.camera;
            os.camera = to;
            let moved = os.camera - before;
            // Against a wall the fling banks only what the camera took, so a
            // pan held there launches nothing. With no wall the delta asked is
            // banked, rounding and all.
            os.momentum
                .accumulate(if bounded { moved } else { delta }, time_ms);
            moved
        };
        self.update_output_from_camera();
        self.schedule_momentum_timer(output);
        moved
    }

    /// Push the momentum auto-launch out to [`MOMENTUM_LAUNCH_DELAY`] from now,
    /// arming the timer that serves it if the burst hasn't already.
    ///
    /// Pan events arrive at touchpad rates, so re-registering the timer per
    /// event would pay a source-list scan and a timer-wheel rebuild each time.
    /// Instead one timer per burst reschedules itself onto whatever deadline it
    /// finds, and drops once that deadline is met or taken away — an idle
    /// compositor keeps no armed timer waking the loop.
    fn schedule_momentum_timer(&mut self, output: &Output) {
        self.momentum_deadline = Some((Instant::now() + MOMENTUM_LAUNCH_DELAY, output.name()));
        if self.momentum_timer.is_some() {
            return;
        }
        self.momentum_timer = self
            .loop_handle
            .insert_source(
                Timer::from_duration(MOMENTUM_LAUNCH_DELAY),
                |_, _, data: &mut DriftWm| {
                    let Some((deadline, name)) = data.momentum_deadline.clone() else {
                        // Clearing before the drop is what lets the next pan
                        // re-arm; leaving the token set wedges `is_some()` true
                        // against a source the loop has already unregistered.
                        data.momentum_timer = None;
                        return TimeoutAction::Drop;
                    };
                    if Instant::now() < deadline {
                        return TimeoutAction::ToInstant(deadline);
                    }
                    data.momentum_timer = None;
                    // Resolved by name at fire time, so a burst on a
                    // non-active output launches there, and one whose output
                    // has since disconnected launches nowhere.
                    match data.output_by_name(&name) {
                        Some(output) => data.launch_momentum_on(&output),
                        None => data.momentum_deadline = None,
                    }
                    TimeoutAction::Drop
                },
            )
            .ok();
    }

    /// Launch momentum on the active output — called when input ends (finger lift, gesture end).
    pub fn launch_momentum(&mut self) {
        if let Some(output) = self.active_output() {
            self.launch_momentum_on(&output);
        }
    }

    /// Launch momentum on a specific output.
    pub fn launch_momentum_on(&mut self, output: &smithay::output::Output) {
        self.disarm_momentum_launch_on(&output.name());
        let coasting = {
            let mut os = super::output_state(output);
            os.momentum.launch();
            os.momentum.velocity != Point::from((0.0, 0.0))
        };
        // A fling is a pan the user started; if a navigation parked the hover
        // pull in the meantime, this coasting move is still theirs to follow.
        // A navigation also clears the tracker, so a lift after one launches
        // nothing and leaves its flight alone.
        if coasting {
            self.user_moved_camera();
        }
    }

    /// Manage the loading cursor: activate after grace period, clear after deadline.
    pub fn check_exec_cursor_timeout(&mut self) {
        let Some(deadline) = self.cursor.exec_cursor_deadline else {
            return;
        };
        let now = Instant::now();
        if now >= deadline {
            self.cursor.exec_cursor_show_at = None;
            self.cursor.exec_cursor_deadline = None;
            self.cursor.cursor_status = CursorImageStatus::default_named();
            // The Wait cursor was what kept the loop spinning; without a dirty mark
            // the last animated frame would stay on screen until another wake.
            self.mark_all_dirty();
        } else if let Some(show_at) = self.cursor.exec_cursor_show_at
            && now >= show_at
        {
            self.cursor.exec_cursor_show_at = None;
            self.cursor.cursor_status =
                CursorImageStatus::Named(smithay::input::pointer::CursorIcon::Wait);
        }
    }

    /// Drop `output`'s pending camera/zoom flight while it is fullscreen.
    /// `set_camera_on` and `set_zoom_on` keep the view parked regardless, but a
    /// refused write never reaches the target, so the arrival check never
    /// clears it and the lerp would run for the whole fullscreen session.
    pub(crate) fn disarm_view_flight_on_fullscreen(&mut self, output: &Output) {
        if !self.is_output_fullscreen(output) {
            return;
        }
        let mut os = output_state(output);
        os.camera_target = None;
        os.zoom_target = None;
        os.zoom_animation_anchor = None;
    }

    /// Run one frame's timed work, with `dt` the wall-clock time since the last
    /// call, capped at 33 ms. Call once per frame, before composing any output.
    pub fn tick_all_animations(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_animation_tick).min(Duration::from_millis(33));
        self.last_animation_tick = now;

        self.apply_key_repeat();
        self.check_exec_cursor_timeout();
        // Before the viewports: a view move a window animation was holding
        // (a fit's pan) is released here and takes its first step this frame.
        self.tick_window_animations(dt);
        // Re-arm cursor edge-pan from the current cursor position before the
        // per-output velocities are applied below (disarms outputs the cursor
        // has left; keeps the active output's speed stable frame-to-frame).
        self.refresh_cursor_edge_pan();

        self.tick_viewports(dt);
    }

    /// Advance every output's viewport by `dt`, marking each output whose view
    /// moved for a redraw. Only the active output carries the pointer. The zoom
    /// step runs before the camera step: an anchored zoom derives the camera
    /// itself and drops `camera_target`, which a camera step run first would
    /// already have lerped toward, stepping the frame twice.
    pub(crate) fn tick_viewports(&mut self, dt: Duration) {
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        let active = self.active_output();
        let view_of = |output: &Output| {
            let os = output_state(output);
            (os.camera, os.zoom)
        };

        for output in &outputs {
            let is_active = active.as_ref().is_some_and(|a| a == output);
            let view_before = view_of(output);

            self.tick_scroll_momentum_on(output, is_active, dt);
            self.tick_edge_pan_on(output, is_active, dt);
            self.disarm_view_flight_on_fullscreen(output);
            self.tick_zoom_animation_on(output, is_active, dt);
            self.tick_camera_animation_on(output, is_active, dt);

            // The tick that lands a flight also clears it, so udev's
            // still-animating check would leave that final snap undrawn.
            if view_of(output) != view_before {
                self.redraws_needed.insert(output.clone());
            }
        }

        // Single camera sync after all outputs are ticked (avoids N×M redundancy)
        self.update_output_from_camera();
    }

    /// Coast `output`'s camera on its scroll momentum. Suppressed during an
    /// active PanGrab to avoid interfering with grab tracking.
    fn tick_scroll_momentum_on(&mut self, output: &Output, is_active: bool, dt: Duration) {
        {
            let os = output_state(output);
            if os.panning {
                return;
            }
        }

        let delta = {
            let mut os = output_state(output);
            os.momentum.tick(dt)
        };
        let Some(delta) = delta else { return };

        let (cam, zoom) = {
            let os = output_state(output);
            (os.camera, os.zoom)
        };
        let want = Point::from((cam.x + delta.x, cam.y + delta.y));
        let to = self.hand_camera_on(output, (cam, zoom), want, zoom);
        // A coast that reaches a wall stops on that axis, rather than push at
        // it until it decays.
        if to != want {
            let mut os = output_state(output);
            if to.x != want.x {
                os.momentum.velocity.x = 0.0;
            }
            if to.y != want.y {
                os.momentum.velocity.y = 0.0;
            }
        }
        self.set_camera_on(output, to);

        // Warps by the step the camera took, which far out is the delta
        // rounded onto the float grid.
        if is_active {
            let moved = output_state(output).camera - cam;
            let pos = self.seat.get_pointer().unwrap().current_location();
            self.warp_pointer(pos + moved);
        }
    }

    /// Edge auto-pan `output` during a window drag near its edges. The
    /// synthetic pointer motion keeps the cursor at the same screen position
    /// and lets the active MoveGrab reposition the window. The armed velocity
    /// is in units of `EDGE_PAN_PX_PER_SEC_PER_UNIT`, so the step follows
    /// real time, not the number of calls.
    fn tick_edge_pan_on(&mut self, output: &Output, is_active: bool, dt: Duration) {
        let Some(velocity) = self.effective_edge_pan_velocity(output, Instant::now()) else {
            return;
        };
        let (canvas_delta, camera_before) = {
            let os = output_state(output);
            let step = dt.as_secs_f64() * EDGE_PAN_PX_PER_SEC_PER_UNIT;
            (
                Point::from((velocity.x * step / os.zoom, velocity.y * step / os.zoom)),
                os.camera,
            )
        };

        self.edge_pan_camera_on(output, canvas_delta);

        // Touch move: re-drive the grab instead of warping the (hidden) pointer.
        if self.redrive_touch_edge_pan(output) {
            return;
        }

        if is_active {
            let moved = output_state(output).camera - camera_before;
            let pos = self.seat.get_pointer().unwrap().current_location();
            self.warp_pointer(pos + moved);
        }
    }

    /// Advance `output`'s camera toward `camera_target` using frame-rate
    /// independent lerp. On the active output, shifts the pointer by the camera
    /// delta so the cursor stays at the same screen position.
    fn tick_camera_animation_on(&mut self, output: &Output, is_active: bool, dt: Duration) {
        let (target, old_camera) = {
            let os = output_state(output);
            let Some(target) = os.camera_target else {
                return;
            };
            (target, os.camera)
        };

        let factor = self.animation_factor(dt);

        let dx = target.x - old_camera.x;
        let dy = target.y - old_camera.y;
        let stepped = Point::from((old_camera.x + dx * factor, old_camera.y + dy * factor));
        // A gap wider than f64 holds gives a step that is no point at all; the
        // camera would refuse it every tick, so the flight ends where it is.
        if !canvas::is_finite_point(stepped) {
            output_state(output).camera_target = None;
            return;
        }

        // Far out a step shorter than the float grid rounds back onto the
        // camera, and the flight would never arrive. Each step lands between
        // the camera and the target, so one that moved nothing is as close as
        // the flight gets.
        // Above 1 the landing is judged in screen px: half a canvas px is a
        // visible jump there.
        let z = output_state(output).zoom.max(1.0);
        let new_camera =
            if (dx * dx + dy * dy) * z * z < 0.25 || (factor > 0.0 && stepped == old_camera) {
                output_state(output).camera_target = None;
                target
            } else {
                stepped
            };
        self.set_camera_on(output, new_camera);

        if is_active {
            let new_camera = output_state(output).camera;
            let delta = new_camera - old_camera;
            let pos = self.seat.get_pointer().unwrap().current_location();
            self.warp_pointer(pos + delta);
        }
    }

    /// Advance `output`'s zoom toward `zoom_target` using frame-rate independent
    /// lerp. When `zoom_animation_anchor` is set (combined zoom+camera
    /// animation), keeps its screen-space anchor stable while deriving camera,
    /// preventing drift. Either way, on the active output, moves the pointer so
    /// the cursor stays at the same screen position.
    fn tick_zoom_animation_on(&mut self, output: &Output, is_active: bool, dt: Duration) {
        let (target, old_zoom, old_camera, anim_anchor) = {
            let os = output_state(output);
            let Some(target) = os.zoom_target else { return };
            (target, os.zoom, os.camera, os.zoom_animation_anchor)
        };

        let factor = self.animation_factor(dt);

        let dz = target - old_zoom;
        let zoom_close = dz.abs() < 0.001;
        if zoom_close {
            self.set_zoom_on(output, target);
            if anim_anchor.is_none() {
                output_state(output).zoom_target = None;
            }
        } else {
            self.set_zoom_on(output, old_zoom + dz * factor);
        }

        if let Some(anchor) = anim_anchor {
            // Lerp the canvas point at the fixed screen anchor, then derive
            // camera. The anchor can be the viewport center (keyboard/fit) or
            // the pointer position (wheel zoom).
            let current_anchor: Point<f64, Logical> = Point::from((
                old_camera.x + anchor.screen.x / old_zoom,
                old_camera.y + anchor.screen.y / old_zoom,
            ));
            let cx = current_anchor.x + (anchor.canvas.x - current_anchor.x) * factor;
            let cy = current_anchor.y + (anchor.canvas.y - current_anchor.y) * factor;

            let cur_zoom = output_state(output).zoom;
            self.set_camera_on(
                output,
                Point::from((
                    cx - anchor.screen.x / cur_zoom,
                    cy - anchor.screen.y / cur_zoom,
                )),
            );
            {
                let mut os = output_state(output);
                // Suppress camera_animation — we set camera directly
                os.camera_target = None;

                let center_dx = anchor.canvas.x - current_anchor.x;
                let center_dy = anchor.canvas.y - current_anchor.y;
                let center_d2 = center_dx * center_dx + center_dy * center_dy;
                // Far out the camera's round trip through the anchor can undo
                // the step, so the gap stalls or cycles above half a pixel.
                // Every tick that shrinks it brings the landing closer; one
                // that does not is as close as it gets.
                let next_dx = anchor.canvas.x - (os.camera.x + anchor.screen.x / cur_zoom);
                let next_dy = anchor.canvas.y - (os.camera.y + anchor.screen.y / cur_zoom);
                let stalled = factor > 0.0 && next_dx * next_dx + next_dy * next_dy >= center_d2;
                if zoom_close && (center_d2 * cur_zoom.max(1.0).powi(2) < 0.25 || stalled) {
                    // Finish both coordinates together to avoid a camera-only tail.
                    let final_camera = Point::from((
                        anchor.canvas.x - anchor.screen.x / cur_zoom,
                        anchor.canvas.y - anchor.screen.y / cur_zoom,
                    ));
                    os.zoom_target = None;
                    os.zoom_animation_anchor = None;
                    drop(os);
                    self.set_camera_on(output, final_camera);
                }
            }

            if is_active {
                let (cur_zoom, cur_camera) = {
                    let os = output_state(output);
                    (os.zoom, os.camera)
                };
                let pos = self.seat.get_pointer().unwrap().current_location();
                let screen_x = (pos.x - old_camera.x) * old_zoom;
                let screen_y = (pos.y - old_camera.y) * old_zoom;
                let new_pos = Point::from((
                    screen_x / cur_zoom + cur_camera.x,
                    screen_y / cur_zoom + cur_camera.y,
                ));
                self.warp_pointer(new_pos);
            }
        } else {
            let cur_zoom = output_state(output).zoom;
            if cur_zoom != old_zoom && is_active {
                let cur_camera = output_state(output).camera;
                let pos = self.seat.get_pointer().unwrap().current_location();
                let screen_x = (pos.x - cur_camera.x) * old_zoom;
                let screen_y = (pos.y - cur_camera.y) * old_zoom;
                let new_pos = Point::from((
                    screen_x / cur_zoom + cur_camera.x,
                    screen_y / cur_zoom + cur_camera.y,
                ));
                self.warp_pointer(new_pos);
            }
        }
    }
}
