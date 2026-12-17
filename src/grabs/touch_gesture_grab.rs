use std::collections::HashMap;
use std::time::Duration;

use smithay::{
    backend::input::{InputTime, TouchSlot},
    input::{
        SeatHandler,
        touch::{
            DownEvent, GrabStartData as TouchGrabStartData, MotionEvent, OrientationEvent,
            ShapeEvent, TouchGrab, TouchInnerHandle, UpEvent,
        },
    },
    output::Output,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{Logical, Point, SERIAL_COUNTER, Size},
};

use driftwm::canvas::{self, CanvasPos, ScreenPos, canvas_to_screen, screen_to_canvas};
use driftwm::config::{BindingContext, ContinuousAction};

use driftwm::window_ext::WindowExt;

use crate::decorations::DecorationHit;
use crate::input::DecoTarget;
use crate::input::touch::HeldTouchEvent;
use crate::state::{DriftWm, FocusTarget, StageWindow, output_state};

use super::touch_recognizer::{Decision, TapOutcome, TouchInput, TouchKind, TouchRecognizer};

/// Every claim discards first. Claimed fingers belong to the gesture and may
/// not start a drag.
fn discard_claimed(data: &mut DriftWm) {
    data.discard_touch_holdback();
    data.touch_state.forget_down_serials();
}

/// Logical pixels per millimetre for `output`, used to convert physical gesture
/// thresholds (dead zone, nav swipe) into the panel's pixel space. Touch points
/// already arrive in logical px, so only the panel's physical size is needed.
///
/// Prefers the touch digitizer's own physical size (`device_mm`) over the output's
/// EDID: the finger travels across the digitizer, so its mm size is the right
/// denominator, and cheap USB touch monitors often report a bogus EDID size (e.g. a
/// cloned ~2× value) while the digitizer reports the truth. Falls back to EDID, then
/// to ~96 dpi (nested backend, or no usable size anywhere).
fn output_px_per_mm(output: &Output, device_mm: Option<(f64, f64)>) -> f64 {
    const FALLBACK: f64 = 4.0;
    let Some(mode) = output.current_mode() else {
        return FALLBACK;
    };
    if mode.size.w <= 0 || mode.size.h <= 0 {
        return FALLBACK;
    }
    let scale = output.current_scale().fractional_scale();
    let mode_area = mode.size.w as f64 * mode.size.h as f64;

    // Density via area (geometric mean of both axes) so axis orientation doesn't
    // matter — EDID axes align with the panel's native orientation, a digitizer's
    // may not. `None` on a missing size or an out-of-range (bogus) density.
    let density = |phys_w: f64, phys_h: f64| {
        (phys_w > 0.0 && phys_h > 0.0)
            .then(|| (mode_area / (phys_w * phys_h)).sqrt() / scale)
            .filter(|ppm| ppm.is_finite() && (1.5..20.0).contains(ppm))
    };

    let edid = output.physical_properties().size;
    device_mm
        .and_then(|(w, h)| density(w, h))
        .or_else(|| density(edid.w as f64, edid.h as f64))
        .unwrap_or(FALLBACK)
}

/// Map where the fingers landed within a window to a resize edge via a 3×3 grid
/// (`origin` is canvas-space, `loc`/`size` are the window's canvas rect). The
/// center cell — and any window too small for the fingers to land off-center —
/// falls back to the bottom-right corner.
pub(crate) fn edge_from_origin(
    origin: Point<f64, Logical>,
    loc: Point<f64, Logical>,
    size: Size<i32, Logical>,
) -> xdg_toplevel::ResizeEdge {
    use xdg_toplevel::ResizeEdge;
    let fx = if size.w > 0 {
        (origin.x - loc.x) / size.w as f64
    } else {
        0.5
    };
    let fy = if size.h > 0 {
        (origin.y - loc.y) / size.h as f64
    } else {
        0.5
    };
    let left = fx < 1.0 / 3.0;
    let right = fx > 2.0 / 3.0;
    let top = fy < 1.0 / 3.0;
    let bottom = fy > 2.0 / 3.0;
    match (left, right, top, bottom) {
        (true, _, true, _) => ResizeEdge::TopLeft,
        (_, true, true, _) => ResizeEdge::TopRight,
        (true, _, _, true) => ResizeEdge::BottomLeft,
        (_, true, _, true) => ResizeEdge::BottomRight,
        (_, _, true, _) => ResizeEdge::Top,
        (_, _, _, true) => ResizeEdge::Bottom,
        (true, _, _, _) => ResizeEdge::Left,
        (_, true, _, _) => ResizeEdge::Right,
        _ => ResizeEdge::BottomRight,
    }
}

/// Surface focus captured at a slot's touch-down (canvas-origin), for app
/// forwarding and the escalation replay.
type SlotFocus = Option<(FocusTarget, Point<f64, Logical>)>;

/// Per-slot state captured at touch-down.
struct SlotDown {
    focus: SlotFocus,
    /// (canvas - screen) at down, `Some` only for screen-space targets whose
    /// frozen focus offset makes smithay expect screen-basis locations.
    screen_delta: Option<Point<f64, Logical>>,
}

/// Touch grab that owns the whole multi-finger canvas-gesture lifecycle. The
/// classification — which action each recognized gesture drives — lives in the
/// clock-free, compositor-free [`TouchRecognizer`]; this adapter converts
/// canvas↔screen, applies the recognizer's [`Decision`]s against compositor state
/// (camera, actions, window-grab handoff, holdback delivery), and manages the
/// per-slot app focus for forwarding. The default bindings reproduce the classic
/// behavior: app forwarding (1–2 fingers on a window), simultaneous pan + pinch-zoom
/// (1–2 fingers on empty canvas or 3 fingers anywhere), one-shot 4-finger
/// navigation, and 3-finger tap / double-tap / double-tap-drag / hold-drag. Set on
/// the first touch-down; tracks all slots and unsets itself when the last finger
/// lifts. Parallel to `PanGrab`.
pub struct TouchGestureGrab {
    start_data: TouchGrabStartData<DriftWm>,
    output: Output,
    /// Keyed by slot; the recognizer owns geometry (screen positions), so this
    /// holds only the per-slot [`SlotDown`] state for app forwarding and the
    /// escalation replay.
    focus: HashMap<TouchSlot, SlotDown>,
    core: TouchRecognizer,
    /// Stops the pinch at native zoom on its way through. Built at the first
    /// zoomed frame, and again when a pinch starts after a lift left one
    /// finger.
    zoom_detent: Option<canvas::ZoomDetent>,
    /// The zoom the view was heading to as the first finger landed, and the
    /// zoom it was at. The first zoomed frame builds from that heading only if
    /// the zoom has not moved since and nothing is in flight: whatever moved
    /// the zoom or armed a flight set a heading of its own.
    first_down_heading: Option<(f64, f64)>,
}

impl TouchGestureGrab {
    /// `heading_zoom`: the zoom `output`'s view was heading to as the first
    /// finger landed, read before a touch on empty canvas cancels a flight.
    pub fn new(
        start_data: TouchGrabStartData<DriftWm>,
        output: Output,
        device_mm: Option<(f64, f64)>,
        heading_zoom: f64,
    ) -> Self {
        let px_per_mm = output_px_per_mm(&output, device_mm);
        let zoom = output_state(&output).zoom;
        Self {
            start_data,
            output,
            focus: HashMap::new(),
            core: TouchRecognizer::new(px_per_mm),
            zoom_detent: None,
            first_down_heading: Some((heading_zoom, zoom)),
        }
    }

    /// Whether two fingers are zooming the view: from the pinch's first
    /// zoomed frame until fewer than two are down.
    pub fn pinches(&self) -> bool {
        self.zoom_detent.is_some()
    }

    fn camera_zoom(&self) -> (Point<f64, Logical>, f64) {
        let os = output_state(&self.output);
        (os.camera, os.zoom)
    }

    /// Camera and zoom of the output `slot`'s touchscreen maps to: its canvas
    /// location was produced through that output's camera, which can differ
    /// from this grab's.
    fn slot_camera_zoom(&self, data: &DriftWm, slot: TouchSlot) -> (Point<f64, Logical>, f64) {
        let output = data
            .touch_state
            .output_of_seat_slot(slot)
            .unwrap_or(&self.output);
        let os = output_state(output);
        (os.camera, os.zoom)
    }

    /// Hand a translation drag to a window move/resize grab per the resolved
    /// continuous action. Returns false (keep panning) if it isn't a window-grab
    /// action or there's no canvas window under the finger.
    fn start_window_grab(
        &mut self,
        action: ContinuousAction,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        event: &MotionEvent,
    ) -> bool {
        match action {
            ContinuousAction::MoveWindow => self.try_start_move(data, handle, event, false),
            ContinuousAction::MoveSnappedWindows => self.try_start_move(data, handle, event, true),
            ContinuousAction::ResizeWindow => self.try_start_resize(data, handle, event, false),
            ContinuousAction::ResizeWindowSnapped => {
                self.try_start_resize(data, handle, event, true)
            }
            _ => false,
        }
    }

    /// Double-tap-drag: hand off to a touch move grab on the window under the
    /// dragging finger. `cluster` extends the move to the window's snap-cluster
    /// (the hold variant). Returns false (and keeps panning) if there's no window.
    fn try_start_move(
        &mut self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        event: &MotionEvent,
        cluster: bool,
    ) -> bool {
        // Pinned windows sit above canvas content and drag in screen space;
        // cluster doesn't apply (they don't participate in snap), and an
        // immovable widget stays grab-proof like on the canvas.
        let (camera, zoom) = self.camera_zoom();
        let finger_screen = canvas_to_screen(CanvasPos(event.location), camera, zoom).0;
        if let Some(window) = data.pinned_owner_under(finger_screen) {
            if window.widget_is_immovable() {
                return false;
            }
            let start = TouchGrabStartData {
                focus: None,
                slot: event.slot,
                location: event.location,
            };
            let element = StageWindow::Client(window);
            let slots = self.core.finger_count();
            let Some(grab) = data.build_touch_move_grab_for(&element, start, None, slots, false)
            else {
                return false;
            };
            handle.set_grab(self, data, SERIAL_COUNTER.next_serial(), grab);
            return true;
        }

        let start = TouchGrabStartData {
            focus: None,
            slot: event.slot,
            location: event.location,
        };
        // All current fingers are already down; seed the count so the move grab
        // stays alive until every one of them lifts.
        let slots = self.core.finger_count();
        let Some(grab) =
            data.build_touch_move_grab(event.location, start, self.output.clone(), slots, cluster)
        else {
            return false;
        };
        handle.set_grab(self, data, SERIAL_COUNTER.next_serial(), grab);
        true
    }

    /// Hold-then-drag resize: pick the edge from where the fingers landed (a 3×3
    /// grid over the element) and hand off to a touch resize grab. A suspended
    /// stand-in resizes like a live window — the picker and the grab are both
    /// element-generic. `snapped` extends the resize to the element's
    /// snap-cluster. Returns false (and keeps panning) if there's nothing
    /// resizable under the landing point.
    fn try_start_resize(
        &mut self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        event: &MotionEvent,
        snapped: bool,
    ) -> bool {
        // Use the live finger centroid with the live camera (not the landing
        // `start_centroid`, which is screen-space and goes stale if a momentum
        // coast moves the camera during the hold). It's within the dead zone of
        // the landing point, so the 3×3 cell is unchanged.
        let (camera, zoom) = self.camera_zoom();
        let screen_centroid = self.core.centroid();

        // Pinned windows resize in screen space; `build_touch_resize_grab`
        // resolves the pinned anchor itself (snapped is moot — no cluster).
        if let Some(window) = data.pinned_owner_under(screen_centroid) {
            if window.widget_is_immovable() {
                return false;
            }
            let Some(site) = data.stage.pin_of(&window).cloned() else {
                return false;
            };
            let edges = edge_from_origin(
                screen_centroid,
                site.screen_pos.to_f64(),
                window.geometry().size,
            );
            let start = TouchGrabStartData {
                focus: None,
                slot: event.slot,
                location: event.location,
            };
            let slots = self.core.finger_count();
            let Some(grab) = data.build_touch_resize_grab(
                &StageWindow::Client(window.clone()),
                edges,
                start,
                self.output.clone(),
                slots,
                false,
            ) else {
                return false;
            };
            let serial = SERIAL_COUNTER.next_serial();
            data.raise_and_focus(&window, serial);
            handle.set_grab(self, data, SERIAL_COUNTER.next_serial(), grab);
            return true;
        }

        let origin = screen_to_canvas(ScreenPos(screen_centroid), camera, zoom).0;
        let start = TouchGrabStartData {
            focus: None,
            slot: event.slot,
            location: event.location,
        };
        let slots = self.core.finger_count();
        // The builder raises only after it commits to a grab, so a fall-through
        // to pan leaves no stray focus change.
        let Some(grab) = data.build_touch_gesture_resize_grab(
            origin,
            start,
            self.output.clone(),
            slots,
            snapped,
        ) else {
            return false;
        };
        handle.set_grab(self, data, SERIAL_COUNTER.next_serial(), grab);
        true
    }

    /// Deliver the withheld events in order through the inner handle — inside
    /// grab dispatch the public `TouchHandle` would re-enter the grab and
    /// panic, and the inner handle forwards without re-processing.
    fn flush_holdback_inner(&self, data: &mut DriftWm, handle: &mut TouchInnerHandle<'_, DriftWm>) {
        let Some(buffer) = data.touch_state.holdback.take() else {
            return;
        };
        if let Some(token) = buffer.timer {
            data.loop_handle.remove(token);
        }
        tracing::debug!(
            "touch holdback: flushing {} events (lift)",
            buffer.events.len()
        );
        for ev in buffer.events {
            match ev {
                HeldTouchEvent::Down {
                    slot,
                    focus,
                    location,
                    serial,
                    time,
                } => handle.down(
                    data,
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
                } => handle.motion(
                    data,
                    None,
                    &MotionEvent {
                        slot,
                        location,
                        time,
                    },
                ),
                HeldTouchEvent::Up { slot, time } => handle.up(
                    data,
                    &UpEvent {
                        slot,
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                    },
                ),
            }
        }
        if std::mem::take(&mut data.touch_state.frame_owed) {
            handle.frame(data);
        }
    }

    /// Escalation from app-forwarding to a system gesture: revoke the app's
    /// in-flight touch sequence so it sees no dangling points. smithay's touch
    /// cancel skips any slot already framed (current >= pending) — i.e. every
    /// finger that landed in an earlier frame, the common case for a 3-finger
    /// gesture. Replay a motion where each finger is on those slots first to
    /// bump pending past current, so the cancel that follows actually revokes
    /// them. `landing` is the finger claimed as it lands, which the app never
    /// got.
    fn cancel_app_sequence(
        &self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        landing: Option<TouchSlot>,
        time: InputTime,
    ) {
        let replays: Vec<(TouchSlot, Point<f64, Logical>)> = self
            .focus
            .iter()
            .filter(|(slot, state)| Some(**slot) != landing && state.focus.is_some())
            .filter_map(|(slot, state)| {
                self.core.screen_pos(*slot).map(|sp| {
                    let location = match state.screen_delta {
                        Some(delta) => sp + delta,
                        None => {
                            let (camera, zoom) = self.slot_camera_zoom(data, *slot);
                            screen_to_canvas(ScreenPos(sp), camera, zoom).0
                        }
                    };
                    (*slot, location)
                })
            })
            .collect();
        for (slot, location) in replays {
            handle.motion(
                data,
                None,
                &MotionEvent {
                    slot,
                    location,
                    time,
                },
            );
        }
        handle.cancel(data);
    }

    /// Apply the recognizer's continuous-pan decision: scale the raw screen
    /// centroid delta by `touch_speed` and the live zoom (inverted, like the
    /// trackpad swipe), then drive the camera.
    fn apply_pan(&self, data: &mut DriftWm, delta: Point<f64, Logical>, time: u32) {
        let zoom = output_state(&self.output).zoom;
        let pan = Point::from((
            -delta.x * data.config.touch_speed / zoom,
            -delta.y * data.config.touch_speed / zoom,
        ));
        data.drift_pan_on(pan, time, &self.output);
    }

    /// Apply the recognizer's zoom decision: turn the spread ratio into a new zoom
    /// via `zoom_touch_speed`, clamp it, and re-anchor the camera at the screen
    /// anchor so the point under the fingers stays put.
    fn apply_zoom(&mut self, data: &mut DriftWm, scale: f64, anchor: Point<f64, Logical>) {
        // Fullscreen locks the camera and zoom (see `set_camera_on`); a pinch
        // that started before the fullscreen just goes inert.
        if data.is_output_fullscreen(&self.output) {
            return;
        }
        let zoom = output_state(&self.output).zoom;
        let clamped = (zoom * (1.0 + (scale - 1.0) * data.config.zoom_touch_speed))
            .clamp(data.min_zoom(), data.config.zoom_max);
        let new_zoom = self
            .zoom_detent
            .get_or_insert_with(|| {
                let landing = data.landing_view_on(&self.output).1;
                let heading = match self.first_down_heading.take() {
                    Some((heading, zoom_then)) if zoom_then == zoom && landing == zoom => heading,
                    _ => landing,
                };
                canvas::ZoomDetent::starting_at(heading)
            })
            .apply(zoom, clamped);
        if new_zoom != zoom {
            data.user_moved_camera();
        }
        let camera_after = output_state(&self.output).camera;
        let anchor_canvas = screen_to_canvas(ScreenPos(anchor), camera_after, zoom).0;
        let new_camera = data.hand_camera_on(
            &self.output,
            (camera_after, zoom),
            canvas::zoom_anchor_camera(anchor_canvas, anchor, new_zoom),
            new_zoom,
        );
        {
            let mut os = output_state(&self.output);
            os.camera = new_camera;
            os.zoom = new_zoom;
        }
        data.update_output_from_camera();
    }

    /// Apply a clean-tap decision: raise+focus the window under the tap, record the
    /// last 3-finger tap, then fire (or defer) the resolved action.
    fn apply_tap(
        &self,
        data: &mut DriftWm,
        focus_at: Point<f64, Logical>,
        set_last_tap: Option<u32>,
        outcome: TapOutcome,
    ) {
        let (camera, zoom) = self.camera_zoom();
        let canvas = screen_to_canvas(ScreenPos(focus_at), camera, zoom).0;
        let serial = SERIAL_COUNTER.next_serial();
        // Pinned windows hit-test in screen space and the canvas walk skips
        // them, so check them first. Unlike the move and resize siblings a
        // pinned widget is not excluded: a tap only raises and focuses, and
        // every other widget this function reaches gets the same treatment.
        //
        // `focus_at` is screen space against `self.output`, captured at grab
        // start, while `pinned_owner_under` filters pins by the *active*
        // output. They agree because touch-down sets the active output to the
        // one under the finger; a pointer motion to another output, or a finger
        // landing on another touchscreen, between the finger's down and up
        // would break that.
        //
        // A canvas window's drawn border is its window's whatever lies under
        // it, so it comes before the content beneath; its invisible band does
        // not.
        //
        // A layer surface at the tap's centre covers what lies beneath,
        // whatever the first finger landed on: nothing there is raised.
        let over_layer = data.pointer_pick(focus_at, canvas).over.is_layer();
        let under = if over_layer {
            None
        } else {
            data.pinned_owner_under(focus_at)
                .or_else(|| match data.decoration_under(canvas) {
                    Some((DecoTarget::Client(window), DecorationHit::Border(_))) => Some(window),
                    _ => None,
                })
                .or_else(|| data.element_under_raw(canvas).map(|(w, _)| w.clone()))
        };
        if let Some(window) = &under {
            data.raise_and_focus(window, serial);
        }
        data.touch_state.last_three_finger_tap = set_last_tap;
        match outcome {
            TapOutcome::Fire(action) => data.execute_action(&action),
            TapOutcome::DeferCenter { delay_ms } => {
                let target = under
                    .filter(|w| data.is_canvas_window(w))
                    .or_else(|| data.focused_window().filter(|w| data.is_canvas_window(w)));
                if let Some(window) = target {
                    data.schedule_pending_center(window, Duration::from_millis(delay_ms as u64));
                }
            }
            TapOutcome::None => {}
        }
    }
}

impl TouchGrab<DriftWm> for TouchGestureGrab {
    fn down(
        &mut self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        focus: Option<(<DriftWm as SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        event: &DownEvent,
    ) {
        if data.touch_state.replaying_holdback {
            handle.down(data, focus, event);
            return;
        }
        let (slot_camera, slot_zoom) = self.slot_camera_zoom(data, event.slot);
        let screen = canvas_to_screen(CanvasPos(event.location), slot_camera, slot_zoom).0;
        // The hit-test that produced `focus` ran in this same dispatch, so
        // `pointer_over` still reflects this touch's target. Capture
        // (canvas - screen) now to rewrite later motion into the screen basis
        // smithay freezes at down.
        let screen_delta = (focus.is_some() && data.pointer_over.is_screen_space())
            .then(|| event.location - screen);
        let context = match focus {
            None => BindingContext::OnCanvas,
            Some(_) => data
                .pointer_over
                .layer_context()
                .unwrap_or(BindingContext::OnWindow),
        };
        self.focus.insert(
            event.slot,
            SlotDown {
                focus: focus.clone(),
                screen_delta,
            },
        );

        let input = TouchInput {
            time_ms: event.time.millis(),
            slot: event.slot,
            kind: TouchKind::Down {
                location: screen,
                app_owns_hit: focus.is_some(),
                context,
            },
        };
        let decisions = self.core.process(
            &data.config,
            &data.config.touch_thresholds,
            &input,
            data.touch_state.last_three_finger_tap,
            data.touch_state.holdback.is_some(),
        );
        if self.core.finger_count() >= 2 {
            output_state(&self.output).touch_hand_on = true;
        }

        for decision in decisions {
            match decision {
                Decision::Forward => handle.down(data, focus.clone(), event),
                Decision::Consume => handle.down(data, None, event),
                Decision::Hold => data.hold_touch_event(HeldTouchEvent::Down {
                    slot: event.slot,
                    focus: focus.clone(),
                    location: event.location,
                    serial: event.serial,
                    time: event.time,
                }),
                Decision::Discard => discard_claimed(data),
                Decision::CancelAppSequence => {
                    self.cancel_app_sequence(data, handle, Some(event.slot), event.time);
                }
                // Stash the exiting window so a nav firing right after can still
                // anchor to it. Uses the touch output, which may differ from the
                // active/pointer output.
                Decision::PreExitFullscreen => {
                    if let Some(window) = data.fullscreen_window_on(&self.output) {
                        data.pre_exited_fullscreen = Some(window);
                        data.exit_fullscreen_on(&self.output);
                    }
                }
                other => unreachable!("unexpected decision from down: {other:?}"),
            }
        }
    }

    fn up(
        &mut self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        event: &UpEvent,
    ) {
        if data.touch_state.replaying_holdback {
            handle.up(data, event);
            return;
        }

        let input = TouchInput {
            time_ms: event.time.millis(),
            slot: event.slot,
            kind: TouchKind::Up,
        };
        let decisions = self.core.process(
            &data.config,
            &data.config.touch_thresholds,
            &input,
            data.touch_state.last_three_finger_tap,
            data.touch_state.holdback.is_some(),
        );
        // One finger left cannot pinch: a finger put back starts a new pinch,
        // free to go past native zoom.
        if self.core.finger_count() < 2 {
            self.zoom_detent = None;
            output_state(&self.output).touch_hand_on = false;
        }

        for decision in decisions {
            match decision {
                Decision::FocusApp => {
                    let app = self.focus.get(&event.slot).and_then(|s| s.focus.as_ref());
                    if let Some((target, _)) = app {
                        data.focus_layer_if_on_demand(Some(target.0.clone()), event.serial);
                    }
                }
                Decision::Forward => handle.up(data, event),
                Decision::Hold => data.hold_touch_event(HeldTouchEvent::Up {
                    slot: event.slot,
                    time: event.time,
                }),
                Decision::Flush => self.flush_holdback_inner(data, handle),
                Decision::Momentum => data.launch_momentum_on(&self.output),
                Decision::Tap {
                    focus_at,
                    set_last_tap,
                    outcome,
                } => self.apply_tap(data, focus_at, set_last_tap, outcome),
                Decision::AdaptiveQuickLift(step) => {
                    // The last motion re-armed the auto-launch, which would
                    // fling the pan after the lift.
                    output_state(&self.output).momentum.stop();
                    if let Some(step) = step {
                        data.step_adaptive_pan_on(&self.output, &step);
                    }
                }
                Decision::UnsetGrab => handle.unset_grab(self, data),
                other => unreachable!("unexpected decision from up: {other:?}"),
            }
        }

        self.focus.remove(&event.slot);
    }

    fn motion(
        &mut self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        _focus: Option<(<DriftWm as SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        if data.touch_state.replaying_holdback {
            handle.motion(data, None, event);
            return;
        }
        let (camera, zoom) = self.slot_camera_zoom(data, event.slot);
        let screen = canvas_to_screen(CanvasPos(event.location), camera, zoom).0;
        let slot_down = self.focus.get(&event.slot);
        let stored_focus = slot_down.and_then(|s| s.focus.clone());
        let screen_delta = slot_down.and_then(|s| s.screen_delta);

        let input = TouchInput {
            time_ms: event.time.millis(),
            slot: event.slot,
            kind: TouchKind::Motion { location: screen },
        };
        let decisions = self.core.process(
            &data.config,
            &data.config.touch_thresholds,
            &input,
            data.touch_state.last_three_finger_tap,
            data.touch_state.holdback.is_some(),
        );

        // smithay froze this slot's focus offset at down, and the inner
        // handle's motion ignores the focus it is passed, so a screen-space
        // target only gets correct coords if the delivered location is shifted
        // into that same screen basis.
        let forward_location = match screen_delta {
            Some(delta) => screen + delta,
            None => event.location,
        };

        for decision in decisions {
            match decision {
                Decision::Forward => {
                    let ev = MotionEvent {
                        slot: event.slot,
                        location: forward_location,
                        time: event.time,
                    };
                    handle.motion(data, stored_focus.clone(), &ev);
                }
                Decision::Consume => handle.motion(data, None, event),
                Decision::Discard => discard_claimed(data),
                Decision::CancelAppSequence => {
                    self.cancel_app_sequence(data, handle, None, event.time);
                }
                Decision::Hold => data.hold_touch_event(HeldTouchEvent::Motion {
                    slot: event.slot,
                    location: forward_location,
                    time: event.time,
                }),
                Decision::Pan(delta) => self.apply_pan(data, delta, event.time.millis()),
                Decision::Zoom { scale, anchor } => self.apply_zoom(data, scale, anchor),
                Decision::FireThreshold(action) => data.execute_action(&action),
                Decision::StartWindowGrab { action } => {
                    self.start_window_grab(action, data, handle, event);
                }
                other => unreachable!("unexpected decision from motion: {other:?}"),
            }
        }
    }

    fn frame(&mut self, data: &mut DriftWm, handle: &mut TouchInnerHandle<'_, DriftWm>) {
        handle.frame(data);
    }

    fn cancel(&mut self, data: &mut DriftWm, handle: &mut TouchInnerHandle<'_, DriftWm>) {
        handle.cancel(data);
        handle.unset_grab(self, data);
    }

    fn shape(
        &mut self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        event: &ShapeEvent,
    ) {
        handle.shape(data, event);
    }

    fn orientation(
        &mut self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        event: &OrientationEvent,
    ) {
        handle.orientation(data, event);
    }

    fn start_data(&self) -> &TouchGrabStartData<DriftWm> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut DriftWm) {
        // Normally the buffer is already flushed (lift) or discarded (claim)
        // by now; this catches a grab torn down mid-hold, e.g. on a dead
        // start-data surface, so a stale timer can't replay into the next
        // sequence.
        if let Some(buffer) = data.touch_state.holdback.take()
            && let Some(token) = buffer.timer
        {
            data.loop_handle.remove(token);
        }
        // unset runs on every teardown, including replacement by a move/resize
        // grab, and after any tap fired — so an unconsumed tier-crossing stash
        // can't leak into a later unrelated action.
        data.pre_exited_fullscreen = None;
        output_state(&self.output).touch_hand_on = false;
    }
}
