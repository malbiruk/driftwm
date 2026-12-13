use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use crate::decorations::DecorationHit;
use crate::grabs::{MoveGrab, ResizeGrab, TouchGestureGrab, edge_from_origin};
use crate::input::{DecoTarget, PinnedChrome};
use crate::state::{
    ClusterMember, DriftWm, FocusTarget, NavZoom, PointerOver, StageWindow, SuspendedWindow,
    output_state,
};
use driftwm::canvas::{CanvasPos, ScreenPos, canvas_to_screen, screen_to_canvas};
use driftwm::window_ext::WindowExt;
use smithay::{
    backend::input::{Device, Event, InputBackend, InputTime, TouchEvent, TouchSlot},
    desktop::Window,
    input::{
        dnd::DnDGrab,
        touch::{
            DownEvent, GrabStartData as TouchGrabStartData, MotionEvent, TouchHandle, UpEvent,
        },
    },
    output::Output,
    reexports::{
        calloop::{
            RegistrationToken,
            timer::{TimeoutAction, Timer},
        },
        input::Device as LibinputDevice,
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::protocol::{wl_data_source::WlDataSource, wl_surface::WlSurface},
    },
    utils::{IsAlive, Logical, Point, SERIAL_COUNTER, Serial},
    wayland::{compositor::get_parent, seat::WaylandFocus},
};

/// How long touch events are withheld from the app after each finger lands,
/// giving the next finger of a forming multi-finger gesture time to register
/// before the app sees — and highlights, types, scrolls — anything. Each new
/// finger re-arms the window; a gesture claim discards the buffer, a lift or
/// the deadline flushes it. Tune against the stagger deltas logged at debug
/// level.
const HOLDBACK_MS: u64 = 40;

/// A touch event withheld from the app while a higher finger-count tier may
/// still claim the sequence (see [`DriftWm::hold_touch_event`]).
pub enum HeldTouchEvent {
    Down {
        slot: TouchSlot,
        focus: Option<(FocusTarget, Point<f64, Logical>)>,
        location: Point<f64, Logical>,
        /// Minted at the hardware down and replayed as is: drag admission
        /// compares against it.
        serial: Serial,
        time: InputTime,
    },
    Motion {
        slot: TouchSlot,
        location: Point<f64, Logical>,
        time: InputTime,
    },
    Up {
        slot: TouchSlot,
        time: InputTime,
    },
}

/// Withheld events of the live touch sequence plus the deadline timer that
/// flushes them if no gesture claims the sequence in time.
#[derive(Default)]
pub struct HoldbackBuffer {
    pub(crate) events: Vec<HeldTouchEvent>,
    pub(crate) timer: Option<RegistrationToken>,
}

/// A close-button press awaiting release. Fires only if the finger lifts while
/// still inside the button — touch's analogue of the pointer close path.
/// Pinned windows hit-test their decorations in screen space, canvas windows
/// in canvas space, so both positions are tracked.
pub struct PendingClose {
    slot: TouchSlot,
    window: Window,
    last_canvas: Point<f64, Logical>,
    last_screen: Point<f64, Logical>,
    /// For a pinned window, the output the press landed on: `last_screen` is
    /// relative to it, whichever output is active by the lift.
    pinned_on: Option<String>,
}

/// Active touch window-move that is edge-panning the camera. The animation loop
/// re-drives the move from the finger's fixed screen position each frame (the
/// touch analogue of warping the pointer), so the window keeps following the
/// finger as the canvas scrolls under it.
#[derive(Clone)]
pub struct TouchEdgePan {
    pub slot: TouchSlot,
    pub screen_pos: Point<f64, Logical>,
    pub output: Output,
}

/// Coordinator-side touch state. Per-gesture state lives in `TouchGestureGrab`;
/// this only holds what must survive across grab lifetimes.
pub struct TouchState {
    /// Timestamp of the last clean 3-finger tap, for double-tap detection.
    pub last_three_finger_tap: Option<u32>,
    pub pending_close: Option<PendingClose>,
    /// Single-tap center deferred until the double-tap window elapses, so a
    /// follow-up double-tap (fit) / double-tap-drag (move) doesn't flash a
    /// center first. Cancelled when a second 3-finger gesture supersedes it.
    pub pending_center_timer: Option<RegistrationToken>,
    /// Set by an active touch move grab while the finger sits in an edge zone.
    /// Cleared when the grab ends or the finger leaves the zone.
    pub edge_pan: Option<TouchEdgePan>,
    /// Output each touchscreen's touches map to, keyed by `Device::id()` and
    /// resolved at each of that device's touch-downs. Motion reads this instead
    /// of re-resolving per event, so a hotplug or `map_to_output` reload while a
    /// finger moves can't pull it off the grab's output (and avoids per-event
    /// work). Per device so a finger landing on a second touchscreen can't
    /// re-route the first one's motion.
    pub outputs: HashMap<String, Output>,
    /// Withheld events of the live sequence; lives here rather than in the
    /// gesture grab so the deadline timer can reach it.
    pub holdback: Option<HoldbackBuffer>,
    /// A holdback flush is replaying events through the touch handle; the
    /// gesture grab passes replayed events straight through instead of
    /// re-processing them.
    pub replaying_holdback: bool,
    /// Slots whose `down` landed *after* the session locked — the only ones
    /// whose motion/up may be forwarded while locked. `TouchHandle` delivers to
    /// its own stored per-slot focus (the focus argument only picks a drag's
    /// drop target), so a finger already down when the lock arrived would keep
    /// delivering to the window it started on, and `cancel` cannot revoke it
    /// (it skips every slot whose last event was already framed, which a
    /// resting finger's always is). Empty outside a lock: the lock and unlock
    /// paths each clear it.
    ///
    /// A pre-lock finger is therefore dropped, not ended: the app never sees its
    /// touch point finish, and the slot keeps its stale focus until a later
    /// `down` reuses it. Deliberate — ending it properly needs the synthetic
    /// motion replay `CancelAppSequence` runs, which would report the finger's
    /// position to the app behind the lock screen.
    pub lock_slots: HashSet<TouchSlot>,
    /// A touch event reached a surface since the last `frame` went out — see
    /// [`DriftWm::frame_touch_if_owed`].
    pub frame_owed: bool,
    /// Seat-wide slot for each live finger, keyed by (`Device::id()`, the
    /// device's own slot). libinput numbers slots per device, so two
    /// touchscreens' first fingers would both be slot 0 and collide in every
    /// slot-keyed map here and in smithay's `TouchHandle`.
    seat_slots: HashMap<(String, TouchSlot), TouchSlot>,
    /// Each live finger by seat slot.
    fingers: HashMap<TouchSlot, Finger>,
}

struct Finger {
    output: Output,
    /// As of the finger's last down or motion. Screen, not canvas: the camera
    /// can move under a finger that holds still.
    screen: Point<f64, Logical>,
    /// The serial a client got this finger's down with, until a gesture
    /// claims the sequence: the one serial a drag from this finger may cite.
    down_serial: Option<Serial>,
}

impl TouchState {
    pub fn new() -> Self {
        Self {
            last_three_finger_tap: None,
            pending_close: None,
            pending_center_timer: None,
            edge_pan: None,
            outputs: HashMap::new(),
            holdback: None,
            replaying_holdback: false,
            lock_slots: HashSet::new(),
            frame_owed: false,
            seat_slots: HashMap::new(),
            fingers: HashMap::new(),
        }
    }

    /// Seat slot for a finger going down. A single device always gets its own
    /// slot back; a clash with another device's finger moves it to the lowest
    /// free slot.
    pub fn claim_seat_slot(&mut self, device: String, slot: TouchSlot) -> TouchSlot {
        let key = (device, slot);
        if let Some(&seat_slot) = self.seat_slots.get(&key) {
            return seat_slot;
        }
        let taken = |candidate: TouchSlot| self.seat_slots.values().any(|&s| s == candidate);
        let seat_slot = if !taken(slot) {
            slot
        } else {
            (0..)
                .map(|n| TouchSlot::from(Some(n)))
                .find(|&candidate| !taken(candidate))
                .expect("fewer live fingers than u32 slots")
        };
        self.seat_slots.insert(key, seat_slot);
        seat_slot
    }

    pub fn seat_slot(&self, device: String, slot: TouchSlot) -> Option<TouchSlot> {
        self.seat_slots.get(&(device, slot)).copied()
    }

    pub fn release_seat_slot(&mut self, device: String, slot: TouchSlot) -> Option<TouchSlot> {
        let seat_slot = self.seat_slots.remove(&(device, slot))?;
        self.fingers.remove(&seat_slot);
        Some(seat_slot)
    }

    pub fn land_finger(&mut self, slot: TouchSlot, output: &Output, screen: Point<f64, Logical>) {
        let finger = Finger {
            output: output.clone(),
            screen,
            down_serial: None,
        };
        self.fingers.insert(slot, finger);
    }

    pub fn move_finger(&mut self, slot: TouchSlot, output: &Output, screen: Point<f64, Logical>) {
        if let Some(finger) = self.fingers.get_mut(&slot) {
            finger.output = output.clone();
            finger.screen = screen;
        }
    }

    /// Where the finger in seat slot `slot` is: its output and screen point.
    pub fn finger(&self, slot: TouchSlot) -> Option<(&Output, Point<f64, Logical>)> {
        self.fingers
            .get(&slot)
            .map(|finger| (&finger.output, finger.screen))
    }

    pub fn record_down_serial(&mut self, slot: TouchSlot, serial: Serial) {
        if let Some(finger) = self.fingers.get_mut(&slot) {
            finger.down_serial = Some(serial);
        }
    }

    pub fn forget_down_serials(&mut self) {
        for finger in self.fingers.values_mut() {
            finger.down_serial = None;
        }
    }

    /// The serial a client got the down of the finger in `slot` with, unless
    /// a gesture has claimed it since.
    pub fn down_serial(&self, slot: TouchSlot) -> Option<Serial> {
        self.fingers.get(&slot)?.down_serial
    }

    /// Seat slot of the one finger down, if exactly one is.
    pub fn only_seat_slot(&self) -> Option<TouchSlot> {
        let mut live = self.seat_slots.values();
        match (live.next(), live.next()) {
            (Some(&slot), None) => Some(slot),
            _ => None,
        }
    }

    /// Output the touchscreen holding `slot` maps to, for code that only has
    /// the seat slot.
    pub fn output_of_seat_slot(&self, slot: TouchSlot) -> Option<&Output> {
        let ((device, _), _) = self.seat_slots.iter().find(|(_, v)| **v == slot)?;
        self.outputs.get(device)
    }
}

impl DriftWm {
    /// Output a touch from `device` maps to. Resolved per-device so multiple
    /// touchscreens each drive their own monitor. Resolution order: a matching
    /// `[[input.touch.devices]]` entry (glob/regex on the device name) claims
    /// the device outright, then the global `[input.touch] map_to_output`, then
    /// libinput's output tag, then a single-output shortcut, then
    /// physical-size match (a digitizer is the same physical size as the panel
    /// it overlays), then the internal panel, then the first output.
    ///
    /// A matched entry whose `map_to_output` is unset (or `"none"`, or names an
    /// output that isn't connected) skips the global override and runs the
    /// auto-detect chain, which is how an entry opts one touchscreen out of a
    /// global pin. The chain's last steps are best-effort guesses: a device
    /// that reports no output tag and no physical size on a multi-output system
    /// falls back to the internal panel even if it's an external touchscreen.
    /// Pin such a device with an entry or the global override.
    pub(crate) fn touch_output_for_device<I: InputBackend>(
        &self,
        device: &I::Device,
    ) -> Option<Output>
    where
        I::Device: 'static,
    {
        let libinput_device = as_libinput_device::<I>(device);

        if let Some(entry) = self.config.touch.device_mapping_for(&device.name()) {
            if let Some(name) = entry.map_to_output.as_deref()
                && let Some(o) = self.output_by_name(name)
            {
                return Some(o);
            }
        } else if let Some(name) = self.config.touch.map_to_output.as_deref()
            && let Some(o) = self.output_by_name(name)
        {
            return Some(o);
        }

        if let Some(name) = libinput_device.and_then(LibinputDevice::output_name)
            && let Some(o) = self.output_by_name(&name)
        {
            return Some(o);
        }

        let mut outputs = self.space.outputs();
        let first = outputs.next().cloned();
        if outputs.next().is_none() {
            return first; // zero or one output: unambiguous
        }

        if let Some((dev_w, dev_h)) = libinput_device.and_then(LibinputDevice::size)
            && let Some(o) = self.space.outputs().find(|o| {
                let size = o.physical_properties().size;
                physical_size_matches(size.w as f64, size.h as f64, dev_w, dev_h)
            })
        {
            return Some(o.clone());
        }

        if let Some(o) = self.space.outputs().find(|o| is_internal_output(&o.name())) {
            return Some(o.clone());
        }

        first
    }

    /// Schedule a deferred single-tap center for `window` after `delay`. Any
    /// prior pending center is cancelled first.
    ///
    /// The tap binding resolves to `Action::CenterWindow` and is only deferred to
    /// avoid flashing a center before a possible double-tap, so it restores a
    /// filled window's view like the keybinding does. It is not that action's
    /// whole body: `apply_tap` picks the target itself (window under the finger,
    /// else the focused client), never reaching the action's `focused_element`
    /// walk, its stand-in arm or its nearest-element fallback.
    pub(crate) fn schedule_pending_center(&mut self, window: Window, delay: Duration) {
        self.cancel_pending_center();
        let timer = Timer::from_duration(delay);
        let token = self
            .loop_handle
            .insert_source(timer, move |_, _, data: &mut DriftWm| {
                data.touch_state.pending_center_timer = None;
                if window.alive() && data.is_canvas_window(&window) {
                    data.navigate_to_window(&window, NavZoom::RestoreFillElseReset);
                }
                TimeoutAction::Drop
            })
            .ok();
        self.touch_state.pending_center_timer = token;
    }

    /// Cancel a pending deferred center, if any.
    pub(crate) fn cancel_pending_center(&mut self) {
        if let Some(token) = self.touch_state.pending_center_timer.take() {
            self.loop_handle.remove(token);
        }
    }

    /// Tear down everything the live touch sequence owns: withheld events, the
    /// grab, touch focus, and a close armed at `down`. Shared by the backend
    /// cancel and the session-lock path so the two can't drift apart.
    ///
    /// `cancel` alone does *not* end the sequence as far as the app is
    /// concerned: it skips every slot whose last event was already framed, which
    /// is every settled finger. So it revokes an unsettled slot and nothing
    /// else, and on the lock path [`TouchState::lock_slots`] is what actually
    /// stops those fingers reaching the window they landed on.
    pub(crate) fn cancel_touch_sequence(&mut self) {
        self.discard_touch_holdback();
        // Revoke first: the touch grabs self-unset from their own `cancel`, and
        // the `unset_grab` after it ends the grab when nothing was revoked.
        self.cancel_unframed_touch();
        if let Some(touch) = self.seat.get_touch() {
            touch.unset_grab(self);
        }
        // A pending close installs no grab — it's plain state set at `down` — so
        // nothing above can reach it.
        self.touch_state.pending_close = None;
    }

    /// smithay's `frame` wants at least one touch event before it in the same
    /// frame and logs a warning otherwise, so a frame that follows only
    /// swallowed events — a pan, a held-back finger — is not sent.
    pub(crate) fn frame_touch_if_owed(&mut self) {
        if std::mem::take(&mut self.touch_state.frame_owed)
            && let Some(touch) = self.seat.get_touch()
        {
            touch.frame(self);
        }
    }

    /// Revoke the touch events the app has received since the last `frame`.
    /// smithay's `cancel` reaches exactly those — a settled finger is past
    /// revoking — and warns when there are none. The revoke closes what it
    /// covers, so no `frame` is owed after it.
    pub(crate) fn cancel_unframed_touch(&mut self) {
        if std::mem::take(&mut self.touch_state.frame_owed)
            && let Some(touch) = self.seat.get_touch()
        {
            touch.cancel(self);
        }
    }

    /// Withhold a touch event from the app. A `Down` (re-)arms the flush
    /// deadline: each landing finger buys the next one `HOLDBACK_MS` to
    /// register before the sequence is handed to the app.
    pub(crate) fn hold_touch_event(&mut self, ev: HeldTouchEvent) {
        let arm = matches!(ev, HeldTouchEvent::Down { .. });
        let buffer = self.touch_state.holdback.get_or_insert_default();
        buffer.events.push(ev);
        if arm {
            if let Some(token) = buffer.timer.take() {
                self.loop_handle.remove(token);
            }
            let timer = Timer::from_duration(Duration::from_millis(HOLDBACK_MS));
            buffer.timer = self
                .loop_handle
                .insert_source(timer, |_, _, data: &mut DriftWm| {
                    data.flush_touch_holdback();
                    TimeoutAction::Drop
                })
                .ok();
            // No deadline means events could sit withheld until the finger
            // lifts; degrade to eager forwarding instead.
            if buffer.timer.is_none() {
                self.flush_touch_holdback();
            }
        }
    }

    /// Drop the withheld events unsent — the sequence was claimed (a gesture) or
    /// ended outright (session lock, hardware cancel), so the app must never see
    /// them.
    pub(crate) fn discard_touch_holdback(&mut self) {
        let Some(buffer) = self.touch_state.holdback.take() else {
            return;
        };
        if let Some(token) = buffer.timer {
            self.loop_handle.remove(token);
        }
        tracing::debug!("touch holdback: discarded {} events", buffer.events.len());
    }

    /// Deliver every withheld event to the app, in order. Runs outside grab
    /// dispatch (the deadline timer), so it replays through the public touch
    /// handle with `replaying_holdback` set; in-grab flushes (a finger lift)
    /// go through the grab's inner handle instead, which doesn't re-enter.
    pub(crate) fn flush_touch_holdback(&mut self) {
        let Some(buffer) = self.touch_state.holdback.take() else {
            return;
        };
        if let Some(token) = buffer.timer {
            self.loop_handle.remove(token);
        }
        let Some(touch) = self.seat.get_touch() else {
            return;
        };
        tracing::debug!(
            "touch holdback: flushing {} events (deadline)",
            buffer.events.len()
        );
        self.touch_state.replaying_holdback = true;
        for ev in buffer.events {
            match ev {
                HeldTouchEvent::Down {
                    slot,
                    focus,
                    location,
                    serial,
                    time,
                } => touch.down(
                    self,
                    focus,
                    &DownEvent {
                        slot,
                        location,
                        serial,
                        time,
                    },
                ),
                HeldTouchEvent::Motion {
                    slot,
                    location,
                    time,
                } => touch.motion(
                    self,
                    None,
                    &MotionEvent {
                        slot,
                        location,
                        time,
                    },
                ),
                // Unreachable from the deadline timer — a buffered Up triggers
                // an immediate in-grab flush.
                HeldTouchEvent::Up { slot, time } => touch.up(
                    self,
                    &UpEvent {
                        slot,
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                ),
            }
        }
        self.frame_touch_if_owed();
        self.touch_state.replaying_holdback = false;
    }

    /// Build a canvas resize grab over the element under `origin` — stand-in-aware,
    /// so a touch hold-drag resizes a stand-in as readily as a live window. The
    /// edge comes from where the fingers landed within it. Raises and focuses only
    /// once the grab is built, so a failed build leaves no stray focus or z-order
    /// change. `None` (keep panning) when nothing resizable is there.
    pub(crate) fn build_touch_gesture_resize_grab(
        &mut self,
        origin: Point<f64, Logical>,
        touch_start: TouchGrabStartData<DriftWm>,
        output: Output,
        slots: usize,
        snapped: bool,
    ) -> Option<ResizeGrab> {
        let element = self.draggable_element_under(origin)?;
        let loc = self.stage.position_of(&element)?;
        let edges = edge_from_origin(origin, loc.to_f64(), element.geometry().size);
        let grab =
            self.build_touch_resize_grab(&element, edges, touch_start, output, slots, snapped)?;
        let serial = SERIAL_COUNTER.next_serial();
        self.raise_and_focus_element(&element, serial);
        Some(grab)
    }

    /// Set up a touch resize grab on `element` for `edges`. A client resize is a
    /// protocol negotiation: clear fit state, then mark the surface/toplevel
    /// resizing so the commit-time top/left reposition runs. A stand-in owns its
    /// size outright — nothing to configure, nothing to ack — so it gets no
    /// surface write and carries its own chrome floor instead of client-declared
    /// constraints. `snapped` extends the resize to the element's snap-cluster; a
    /// screen-pinned window resizes in screen space instead (single-window,
    /// anchored to its pin site, client-only).
    pub(crate) fn build_touch_resize_grab(
        &mut self,
        element: &StageWindow,
        edges: xdg_toplevel::ResizeEdge,
        touch_start: TouchGrabStartData<DriftWm>,
        output: Output,
        slots: usize,
        snapped: bool,
    ) -> Option<ResizeGrab> {
        let initial_window_location = self.stage.position_of(element)?;
        let initial_window_size = element.geometry().size;

        let (window, wl_surface) = match element {
            StageWindow::Client(w) => {
                let surface = w.wl_surface().map(|s| s.into_owned())?;
                (w.clone(), surface)
            }
            StageWindow::Suspended(s) => {
                let cluster_resize = if snapped {
                    self.cluster_snapshot_for_resize(element, edges)
                } else {
                    crate::state::ClusterResizeSnapshot::empty()
                };
                self.arm_interactive_move(&s.id);
                return Some(ResizeGrab::new_touch(
                    touch_start,
                    s.id,
                    edges,
                    initial_window_location,
                    initial_window_size,
                    output,
                    crate::grabs::SizeConstraints::for_suspended(self.suspended_chrome()),
                    slots,
                    cluster_resize,
                    None,
                    None,
                ));
            }
        };

        let pinned_site = self.stage.pin_of(&window).cloned();
        let pinned_initial_screen_pos = pinned_site.as_ref().map(|s| s.screen_pos);
        let output = pinned_site
            .as_ref()
            .and_then(|s| self.output_by_name(&s.output))
            .unwrap_or(output);

        self.begin_client_resize(
            &window,
            &wl_surface,
            edges,
            initial_window_size,
            pinned_initial_screen_pos,
        );

        // Pinned resize is screen-space and single-window — no snap or cluster.
        let cluster_resize = if snapped && pinned_site.is_none() {
            self.cluster_snapshot_for_resize(element, edges)
        } else {
            crate::state::ClusterResizeSnapshot::empty()
        };
        let constraints = crate::grabs::SizeConstraints::for_window(&window);
        let locked_ratio = crate::grabs::locked_ratio_for(&window, initial_window_size);
        Some(ResizeGrab::new_touch(
            touch_start,
            window,
            edges,
            initial_window_location,
            initial_window_size,
            output,
            constraints,
            slots,
            cluster_resize,
            pinned_initial_screen_pos,
            locked_ratio,
        ))
    }

    pub fn on_touch_down<I: InputBackend>(&mut self, event: I::TouchDownEvent)
    where
        I::Device: 'static,
    {
        if !self.config.touch.enable {
            return;
        }
        let Some(output) = self.touch_output_for_device::<I>(&event.device()) else {
            return;
        };
        let Some(output_geo) = self.space.output_geometry(&output) else {
            return;
        };
        // Touch acts on its own output and hides the pointer. Cache the output
        // per device for the rest of the sequence (see `TouchState`).
        self.touch_state
            .outputs
            .insert(event.device().id(), output.clone());
        self.focused_output = Some(output.clone());
        self.cursor.hidden_by_touch = true;

        let screen_pos = super::event_screen_pos::<I, _>(&output, output_geo.size, &event);
        let (camera, zoom) = {
            let os = output_state(&output);
            (os.camera, os.zoom)
        };
        let canvas_pos = screen_to_canvas(ScreenPos(screen_pos), camera, zoom).0;
        let slot = self
            .touch_state
            .claim_seat_slot(event.device().id(), event.slot());
        self.touch_state.land_finger(slot, &output, screen_pos);
        let time = Event::time(&event);
        let serial = SERIAL_COUNTER.next_serial();

        // Locked session: forward straight to the lock surface, no gestures.
        if self.session_lock.is_locked() {
            let Some(ls) = self.lock_surfaces.get(&output) else {
                return;
            };
            let focus = FocusTarget(ls.wl_surface().clone());
            // No hit test runs on this path, so record what one would: the
            // lock surface is neither a layer nor a pin.
            self.pointer_over = PointerOver::Canvas;
            // This `down` is what re-points the slot's stored focus at the lock
            // surface, so from here its motion/up are safe to forward.
            self.touch_state.lock_slots.insert(slot);
            let touch = self.seat.get_touch().unwrap();
            touch.down(
                self,
                Some((focus, Point::from((0.0, 0.0)))),
                &DownEvent {
                    slot,
                    location: screen_pos,
                    serial,
                    time,
                },
            );
            self.frame_touch_if_owed();
            return;
        }

        // An active grab (canvas-gesture or move) owns routing — forward the
        // new finger into it and let it decide.
        let touch = self.seat.get_touch().unwrap();
        if touch.is_grabbed() {
            let under = self.pointer_focus_under(screen_pos, canvas_pos);
            self.seat.get_touch().unwrap().down(
                self,
                under,
                &DownEvent {
                    slot,
                    location: canvas_pos,
                    serial,
                    time,
                },
            );
            return;
        }

        // Any fresh touch supersedes a deferred single-tap center. A real
        // double-tap still re-resolves to fit in `detect_tap`, so this doesn't
        // break double-tap-to-fit.
        self.cancel_pending_center();

        // Fresh interaction. The first finger hit-tests SSD decorations. Pinned
        // windows render above canvas content and hit-test their SSD in screen
        // space — the canvas-space walk nested below can't see them.
        let under_layer = self
            .layer_above_windows_under(screen_pos, canvas_pos)
            .is_some();
        if !under_layer
            && self.pinned_owner_under(screen_pos).is_none()
            && let Some(window) = self.topmost_client_under(canvas_pos)
        {
            self.touch_young_window(&window);
        }
        match self.pinned_decoration_under(screen_pos) {
            // A bar or on-screen keyboard drawn over the chrome takes the touch,
            // as the pointer cascade gives it the click: the content pick below
            // forwards it there.
            _ if under_layer => {}
            // The pin's bar drags for the same price as the canvas one: a widget
            // pays it only with `widget = "movable"`.
            PinnedChrome::Hit(window, DecorationHit::TitleBar) if !window.widget_is_immovable() => {
                self.start_touch_pinned_move(&window, slot, canvas_pos, serial);
                return;
            }
            PinnedChrome::Hit(window, DecorationHit::CloseButton) => {
                self.touch_state.pending_close = Some(PendingClose {
                    slot,
                    window,
                    last_canvas: canvas_pos,
                    last_screen: screen_pos,
                    pinned_on: Some(output.name()),
                });
                return;
            }
            // A drawn border is its window's, so a finger there focuses the
            // window as on its content and starts nothing, in both
            // `resize_on_border` modes: touch resizes through its gesture
            // bindings, never by an edge.
            PinnedChrome::Hit(window, DecorationHit::Border(_)) => {
                self.touch_focus_window(&window, serial);
                return;
            }
            // The pin owns this point but offers nothing to drag here — its
            // invisible band, where a finger means the canvas it sees, its
            // content, or its popup. Skip the canvas decoration walk, which
            // would answer for a window behind the pin, and fall to the
            // canvas-gesture grab below.
            PinnedChrome::Hit(..) | PinnedChrome::Covered => {}
            PinnedChrome::Miss => match self.decoration_under(canvas_pos) {
                // `widget = "movable"` is what makes a widget draggable, here as on
                // the pointer: an immovable one falls past this arm to the focus
                // below instead of moving.
                Some((DecoTarget::Client(window), DecorationHit::TitleBar))
                    if !window.widget_is_immovable() =>
                {
                    self.start_touch_move(
                        &StageWindow::Client(window),
                        slot,
                        canvas_pos,
                        serial,
                        output,
                    );
                    return;
                }
                Some((DecoTarget::Client(window), DecorationHit::CloseButton)) => {
                    self.touch_state.pending_close = Some(PendingClose {
                        slot,
                        window,
                        last_canvas: canvas_pos,
                        last_screen: screen_pos,
                        pinned_on: None,
                    });
                    return;
                }
                // Suspended windows are opaque: a tap focuses + raises, the label
                // relaunches, the close button dismisses, the bar drags. What
                // renders above takes the tap instead, as for every chrome arm
                // here: layers are ruled out before this walk, and the guard asks
                // the pointer cascade itself (`pointer_focus_under` returns None
                // over a stand-in that wins it), matching its layers > pinned >
                // suspended ordering.
                Some((DecoTarget::Suspended(s), hit))
                    if self.pointer_focus_under(screen_pos, canvas_pos).is_none() =>
                {
                    self.touch_suspended_hit(&s, hit, slot, canvas_pos, serial, output);
                    return;
                }
                // As on a pin's border above.
                Some((DecoTarget::Client(window), DecorationHit::Border(_))) => {
                    self.touch_focus_window(&window, serial);
                    return;
                }
                // A finger on an invisible band means the canvas it sees
                // there; fall through to the canvas-gesture grab.
                _ => {}
            },
        }

        // Otherwise start the canvas-gesture grab. A content touch focuses +
        // raises (same as click-to-focus); empty canvas stops any coast.
        let under = self.pointer_focus_under(screen_pos, canvas_pos);
        // Read before the cancel below ends a flight: a pinch starts from where
        // the view was heading.
        let heading_zoom = self.landing_view_on(&output).1;
        if let Some((ref target, _)) = under {
            // The hit may be a subsurface; windows are keyed by their root.
            let mut root = target.0.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(window) = self.window_for_surface(&root) {
                self.touch_focus_window(&window, serial);
            } else {
                // Layer surface: mirror the pointer path — keyboard focus only
                // if it asks (on-demand). A `none` layer (e.g. an OSK) must not
                // steal focus from the window it types into. Popups also land
                // here (get_parent only walks subsurfaces) and keep the current
                // focus — a grabbing popup already holds the keyboard grab.
                self.focus_layer_if_on_demand(Some(target.0.clone()), serial);
            }
        } else {
            self.cancel_animations();
        }

        let start_data = TouchGrabStartData {
            focus: under.clone(),
            slot,
            location: canvas_pos,
        };
        let device_mm = touch_device_size_mm::<I>(&event.device());
        let grab = TouchGestureGrab::new(start_data, output, device_mm, heading_zoom);
        let touch = self.seat.get_touch().unwrap();
        touch.set_grab(self, grab, serial);
        self.seat.get_touch().unwrap().down(
            self,
            under,
            &DownEvent {
                slot,
                location: canvas_pos,
                serial,
                time,
            },
        );
    }

    /// Focus the window a finger landed on, its content or its drawn border.
    /// Mirrors the pointer click branch: a widget takes keyboard focus without
    /// a raise (or MRU entry).
    fn touch_focus_window(&mut self, window: &Window, serial: Serial) {
        if window.is_widget() {
            self.set_window_focus(
                window.wl_surface().map(|s| FocusTarget(s.into_owned())),
                serial,
            );
        } else {
            self.raise_and_focus(window, serial);
        }
    }

    /// Build a screen-space move grab for a pinned `window`, anchored by the
    /// finger's offset to the pin site — converted with the site output's own
    /// camera, so every pinned-touch-move entry point shares one offset
    /// convention. `None` if the window lost its pin or output.
    pub(crate) fn build_touch_pinned_move_grab(
        &self,
        window: &Window,
        touch_start: TouchGrabStartData<DriftWm>,
        slots: usize,
    ) -> Option<MoveGrab> {
        let site = self.stage.pin_of(window).cloned()?;
        let output = self.output_by_name(&site.output)?;
        let (camera, zoom) = {
            let os = output_state(&output);
            (os.camera, os.zoom)
        };
        let finger_screen = canvas_to_screen(CanvasPos(touch_start.location), camera, zoom).0;
        let grab_offset = site.screen_pos.to_f64() - finger_screen;
        Some(MoveGrab::new_pinned_touch(
            touch_start,
            window.clone(),
            output,
            grab_offset,
            slots,
        ))
    }

    /// Touch analogue of `start_pinned_move`: drag a screen-pinned window by a
    /// fixed screen-space offset from the finger.
    fn start_touch_pinned_move(
        &mut self,
        window: &Window,
        slot: TouchSlot,
        location: Point<f64, Logical>,
        serial: smithay::utils::Serial,
    ) {
        let start = TouchGrabStartData {
            focus: None,
            slot,
            location,
        };
        let Some(grab) = self.build_touch_pinned_move_grab(window, start, 1) else {
            return;
        };
        self.raise_and_focus(window, serial);
        self.arm_interactive_move(window);
        self.seat.get_touch().unwrap().set_grab(self, grab, serial);
    }

    /// Build a canvas move grab over the element under `at` — stand-in-aware,
    /// so a touch drag moves a stand-in as readily as a live window. `None`
    /// (keep panning) when nothing draggable is there.
    pub(crate) fn build_touch_move_grab(
        &mut self,
        at: Point<f64, Logical>,
        touch_start: TouchGrabStartData<DriftWm>,
        output: Output,
        slots: usize,
        cluster: bool,
    ) -> Option<MoveGrab> {
        let element = self.draggable_element_under(at)?;
        self.build_touch_move_grab_for(&element, touch_start, output, slots, cluster)
    }

    /// [`Self::build_touch_move_grab`] for an already-resolved element — the
    /// title-bar drag knows its target from the decoration hit. Takes the side
    /// effects a move implies (raise + focus, fill invalidation, the
    /// interactive-move arm); callers only install the grab.
    fn build_touch_move_grab_for(
        &mut self,
        element: &StageWindow,
        touch_start: TouchGrabStartData<DriftWm>,
        output: Output,
        slots: usize,
        cluster: bool,
    ) -> Option<MoveGrab> {
        let initial = self.stage.position_of(element)?;
        let serial = SERIAL_COUNTER.next_serial();
        self.raise_and_focus_element(element, serial);
        // Moving re-anchors the element, invalidating any fill restore point.
        self.stage.clear_fill(element);
        let members = if cluster {
            self.cluster_snapshot_for_drag(element, initial)
        } else {
            Vec::new()
        };
        // Members ride along with the primary, so their fill restore points go
        // stale too.
        for (member, _) in &members {
            self.stage.clear_fill(member);
        }
        let target = ClusterMember::from_element(element);
        self.arm_interactive_move(&target);
        Some(MoveGrab::new_touch(
            touch_start,
            target,
            initial,
            output,
            slots,
            members,
        ))
    }

    fn start_touch_move(
        &mut self,
        element: &StageWindow,
        slot: TouchSlot,
        location: Point<f64, Logical>,
        serial: smithay::utils::Serial,
        output: Output,
    ) {
        let start = TouchGrabStartData {
            focus: None,
            slot,
            location,
        };
        // One finger down (the titlebar press); the grab intercepts its motion
        // and up directly, so no `down` forward is needed.
        let Some(grab) = self.build_touch_move_grab_for(element, start, output, 1, false) else {
            return;
        };
        self.seat.get_touch().unwrap().set_grab(self, grab, serial);
    }

    /// Dispatch a first-finger tap on a stand-in's chrome: close dismisses, the
    /// label relaunches, the bar drags, and the body focuses + raises — the
    /// touch counterpart of `try_suspended_button`'s bare-press tail.
    pub(crate) fn touch_suspended_hit(
        &mut self,
        s: &Rc<SuspendedWindow>,
        hit: DecorationHit,
        slot: TouchSlot,
        canvas_pos: Point<f64, Logical>,
        serial: smithay::utils::Serial,
        output: Output,
    ) {
        let id = s.id;
        match hit {
            DecorationHit::CloseButton => self.dismiss_suspended(id),
            DecorationHit::Label => {
                self.focus_and_raise_suspended(id);
                self.relaunch_suspended(id);
            }
            DecorationHit::TitleBar => {
                self.start_touch_move(
                    &StageWindow::Suspended(s.clone()),
                    slot,
                    canvas_pos,
                    serial,
                    output,
                );
            }
            // The body, the drawn border and the band past it focus the
            // stand-in and drag nothing: touch resizes through its gesture
            // bindings, never by an edge.
            _ => self.focus_and_raise_suspended(id),
        }
    }

    pub fn on_touch_motion<I: InputBackend>(&mut self, event: I::TouchMotionEvent) {
        // Reuse the output resolved at this device's touch-down; the down always
        // precedes its motion, so this is set for any live sequence.
        let device = event.device().id();
        let Some(output) = self.touch_state.outputs.get(&device).cloned() else {
            return;
        };
        let Some(output_geo) = self.space.output_geometry(&output) else {
            return;
        };
        // No entry: this finger's down was never accepted.
        let Some(slot) = self.touch_state.seat_slot(device, event.slot()) else {
            return;
        };
        // A finger the lock disowned — still down from the gesture that locked
        // the session — must not hide the pointer on its way out: only physical
        // pointer motion clears this, so a touch-only device would be left with
        // a cursorless lock screen for the rest of the lock. A finger that goes
        // down *on* the lock screen owns its slot and still hides it.
        if !self.session_lock.is_locked() || self.touch_state.lock_slots.contains(&slot) {
            self.cursor.hidden_by_touch = true;
        }
        let screen_pos = super::event_screen_pos::<I, _>(&output, output_geo.size, &event);
        self.touch_state.move_finger(slot, &output, screen_pos);
        let (camera, zoom) = {
            let os = output_state(&output);
            (os.camera, os.zoom)
        };
        let canvas_pos = screen_to_canvas(ScreenPos(screen_pos), camera, zoom).0;
        let time = Event::time(&event);

        if self.session_lock.is_locked() {
            // A finger that was already down goes to the window it landed on,
            // not the lock surface — the focus argument below is ignored.
            if !self.touch_state.lock_slots.contains(&slot) {
                return;
            }
            let touch = self.seat.get_touch().unwrap();
            touch.motion(
                self,
                None,
                &MotionEvent {
                    slot,
                    location: screen_pos,
                    time,
                },
            );
            self.frame_touch_if_owed();
            return;
        }

        // A close-button press just tracks its finger so the up event knows
        // whether it's still inside.
        if let Some(pc) = self.touch_state.pending_close.as_mut()
            && pc.slot == slot
        {
            pc.last_canvas = canvas_pos;
            pc.last_screen = screen_pos;
            return;
        }

        let touch = self.seat.get_touch().unwrap();
        if touch.is_grabbed() {
            // Only a drag's own finger takes its drop target from the focus
            // passed here; everything else delivers to the focus its down stored.
            let focus = if touch_drag_slot(&touch) == Some(slot) {
                // The pick's layer, pin and fullscreen handling key on this.
                self.focused_output = Some(output.clone());
                self.pointer_focus_under(screen_pos, canvas_pos)
            } else {
                None
            };
            touch.motion(
                self,
                focus,
                &MotionEvent {
                    slot,
                    location: canvas_pos,
                    time,
                },
            );
        }
    }

    pub fn on_touch_up<I: InputBackend>(&mut self, event: I::TouchUpEvent) {
        // `enable = false` refuses downs only. A finger refused at its down
        // holds no slot and stops here; one already down when a reload disabled
        // touch still lifts, or a grab counting its fingers never sees it go.
        let Some(slot) = self
            .touch_state
            .release_seat_slot(event.device().id(), event.slot())
        else {
            return;
        };
        let time = Event::time(&event);
        let serial = SERIAL_COUNTER.next_serial();

        if self.session_lock.is_locked() {
            // Same as motion: an up on a pre-lock slot would be delivered to the
            // window that slot went down on, completing a tap the lock was
            // supposed to have ended.
            if !self.touch_state.lock_slots.remove(&slot) {
                return;
            }
            let touch = self.seat.get_touch().unwrap();
            touch.up(self, &UpEvent { slot, serial, time });
            self.frame_touch_if_owed();
            return;
        }

        if let Some(pc) = self.touch_state.pending_close.take() {
            if pc.slot == slot {
                let still_inside = if let Some(name) = &pc.pinned_on {
                    self.output_by_name(name).is_some_and(|output| {
                        matches!(
                            self.pinned_decoration_under_on(&output, pc.last_screen),
                            PinnedChrome::Hit(ref w, DecorationHit::CloseButton) if *w == pc.window
                        )
                    })
                } else {
                    matches!(
                        self.decoration_under(pc.last_canvas),
                        Some((DecoTarget::Client(ref w), DecorationHit::CloseButton)) if *w == pc.window
                    )
                };
                if still_inside {
                    pc.window.send_close();
                }
                return;
            }
            // Different slot — leave the pending close in place.
            self.touch_state.pending_close = Some(pc);
        }

        let touch = self.seat.get_touch().unwrap();
        if touch.is_grabbed() {
            let drag_lift = touch_drag_slot(&touch) == Some(slot);
            touch.up(self, &UpEvent { slot, serial, time });
            // The drop swallows the up, which would leave the source window's
            // touch point open; with the drag gone, this one reaches it.
            if drag_lift {
                let serial = SERIAL_COUNTER.next_serial();
                touch.up(self, &UpEvent { slot, serial, time });
            }
        }
    }

    pub fn on_touch_cancel<I: InputBackend>(&mut self, event: I::TouchCancelEvent) {
        // The wipe runs even with no entry: the nested backend posts a cancel
        // after every lift, whose up already released the entry. Release only
        // the cancelled key, never the whole device (one cancel per slot).
        self.touch_state
            .release_seat_slot(event.device().id(), event.slot());
        self.cancel_touch_sequence();
    }

    pub fn on_touch_frame<I: InputBackend>(&mut self, _event: I::TouchFrameEvent) {
        self.frame_touch_if_owed();
    }
}

/// The slot a drag-and-drop holding the touch follows, if one does. Its source
/// is a client's data source, or the origin surface for a drag that carries
/// none.
fn touch_drag_slot(touch: &TouchHandle<DriftWm>) -> Option<TouchSlot> {
    touch
        .with_grab(|_, grab| {
            (grab.is::<DnDGrab<DriftWm, WlDataSource, FocusTarget>>()
                || grab.is::<DnDGrab<DriftWm, WlSurface, FocusTarget>>())
            .then(|| grab.start_data().slot)
        })
        .flatten()
}

/// Downcast a backend input device to the libinput device behind it, if any (the
/// udev backend); `None` for the winit virtual device.
pub(crate) fn as_libinput_device<I: InputBackend>(device: &I::Device) -> Option<&LibinputDevice>
where
    I::Device: 'static,
{
    (device as &dyn Any).downcast_ref::<LibinputDevice>()
}

/// Touch digitizer's physical size in mm, if the backend device reports one
/// (libinput touchscreens do; the winit virtual device doesn't).
fn touch_device_size_mm<I: InputBackend>(device: &I::Device) -> Option<(f64, f64)>
where
    I::Device: 'static,
{
    as_libinput_device::<I>(device).and_then(LibinputDevice::size)
}

/// Whether a touch digitizer's physical size (mm) matches a panel's, within 5%
/// (mutter's `MAX_SIZE_MATCH_DIFF`). Tries both orientations so a digitizer that
/// reports its width/height swapped still matches. Zero/unknown sizes never
/// match.
pub(crate) fn physical_size_matches(out_w: f64, out_h: f64, dev_w: f64, dev_h: f64) -> bool {
    const TOLERANCE: f64 = 0.05;
    let close = |a: f64, b: f64| b > 0.0 && a > 0.0 && (a - b).abs() / b <= TOLERANCE;
    (close(dev_w, out_w) && close(dev_h, out_h)) || (close(dev_w, out_h) && close(dev_h, out_w))
}

/// Whether `name` is an internal-panel connector (laptop built-in display).
pub(crate) fn is_internal_output(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    name.starts_with("EDP") || name.starts_with("LVDS") || name.starts_with("DSI")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_match_exact_and_within_tolerance() {
        // A 13" panel and its bonded digitizer report ~the same mm.
        assert!(physical_size_matches(294.0, 165.0, 294.0, 165.0));
        // EDID rounding / digitizer slop within 5%.
        assert!(physical_size_matches(294.0, 165.0, 300.0, 168.0));
    }

    #[test]
    fn size_match_rotated_panel() {
        // Output reported portrait, digitizer landscape (or vice versa).
        assert!(physical_size_matches(165.0, 294.0, 294.0, 165.0));
    }

    #[test]
    fn size_mismatch_rejects_other_monitor_and_touchpad() {
        // A different-sized external monitor must not match.
        assert!(!physical_size_matches(531.0, 299.0, 294.0, 165.0));
        // A touchpad (~100x70mm) must never match a display.
        assert!(!physical_size_matches(294.0, 165.0, 100.0, 70.0));
    }

    #[test]
    fn size_match_rejects_unknown_dimensions() {
        // Outputs with no EDID physical size (0x0) never match.
        assert!(!physical_size_matches(0.0, 0.0, 294.0, 165.0));
        assert!(!physical_size_matches(294.0, 165.0, 0.0, 0.0));
    }

    #[test]
    fn internal_output_detection() {
        assert!(is_internal_output("eDP-1"));
        assert!(is_internal_output("LVDS-1"));
        assert!(is_internal_output("DSI-1"));
        assert!(!is_internal_output("DP-2"));
        assert!(!is_internal_output("HDMI-A-1"));
    }

    fn slot(n: u32) -> TouchSlot {
        TouchSlot::from(Some(n))
    }

    fn claim(state: &mut TouchState, device: &str, n: u32) -> TouchSlot {
        state.claim_seat_slot(device.to_string(), slot(n))
    }

    #[test]
    fn a_lone_device_keeps_its_own_slots_across_lifts() {
        let mut state = TouchState::new();
        let mut seen = vec![claim(&mut state, "panel", 0), claim(&mut state, "panel", 1)];
        state.release_seat_slot("panel".into(), slot(0));
        state.release_seat_slot("panel".into(), slot(1));
        seen.push(claim(&mut state, "panel", 1));
        seen.push(claim(&mut state, "panel", 0));

        assert_eq!(seen, [slot(0), slot(1), slot(1), slot(0)]);
    }

    /// The lowest free slot is 0 here, and must not be what the finger gets.
    #[test]
    fn a_lone_device_keeps_its_own_slot_above_a_free_lower_one() {
        let mut state = TouchState::new();
        claim(&mut state, "panel", 0);
        claim(&mut state, "panel", 1);
        state.release_seat_slot("panel".into(), slot(0));

        assert_eq!(claim(&mut state, "panel", 2), slot(2));
    }

    #[test]
    fn a_lone_device_keeps_a_large_slot_number() {
        let mut state = TouchState::new();

        assert_eq!(
            claim(&mut state, "panel", 4_000_000_000),
            slot(4_000_000_000)
        );
    }

    #[test]
    fn a_lone_device_without_slot_numbers_keeps_its_slotless_id() {
        let mut state = TouchState::new();

        assert_eq!(
            state.claim_seat_slot("panel".into(), TouchSlot::from(None)),
            TouchSlot::from(None)
        );
    }

    #[test]
    fn a_second_device_on_a_taken_slot_gets_another_one() {
        let mut state = TouchState::new();
        let first = claim(&mut state, "left", 0);
        let second = claim(&mut state, "right", 0);

        assert_ne!(second, first);
    }

    #[test]
    fn a_second_device_on_a_taken_slot_leaves_the_first_its_own() {
        let mut state = TouchState::new();
        claim(&mut state, "left", 0);
        claim(&mut state, "right", 0);

        assert_eq!(state.seat_slot("left".into(), slot(0)), Some(slot(0)));
    }

    /// The right panel's second finger can't have its own slot 1, which its
    /// first finger already moved to; the slot the left finger released is
    /// free again.
    #[test]
    fn a_released_slot_is_handed_out_again() {
        let mut state = TouchState::new();
        claim(&mut state, "left", 0);
        let moved = claim(&mut state, "right", 0);
        assert_eq!(moved, slot(1), "precondition: the clash moved to slot 1");
        state.release_seat_slot("left".into(), slot(0));

        assert_eq!(claim(&mut state, "right", 1), slot(0));
    }

    #[test]
    fn a_second_down_on_a_live_finger_keeps_its_slot() {
        let mut state = TouchState::new();
        claim(&mut state, "left", 0);
        let first = claim(&mut state, "right", 0);

        assert_eq!(claim(&mut state, "right", 0), first);
    }

    /// A cancel names one finger; its device's other fingers stay down.
    #[test]
    fn releasing_one_finger_keeps_its_devices_others() {
        let mut state = TouchState::new();
        claim(&mut state, "panel", 0);
        claim(&mut state, "panel", 1);
        state.release_seat_slot("panel".into(), slot(0));

        assert_eq!(
            (
                state.seat_slot("panel".into(), slot(0)),
                state.seat_slot("panel".into(), slot(1))
            ),
            (None, Some(slot(1)))
        );
    }
}
