//! Pinch gesture handlers — continuous zoom, threshold pinch-in/out, and
//! client forwarding when unbound.

use smithay::{
    backend::input::{
        Event, GestureBeginEvent, GestureEndEvent, GesturePinchUpdateEvent, InputBackend, InputTime,
    },
    input::pointer::{
        GesturePinchBeginEvent as WlPinchBegin, GesturePinchEndEvent as WlPinchEnd,
        GesturePinchUpdateEvent as WlPinchUpdate,
    },
    utils::{Logical, Point, SERIAL_COUNTER},
};

use driftwm::canvas::{self, CanvasPos, ScreenPos, canvas_to_screen, screen_to_canvas};
use driftwm::config::{
    BindingContext, ContinuousAction, GestureConfigEntry, GestureTrigger, ThresholdAction,
};

use crate::state::DriftWm;

use super::GestureState;

impl DriftWm {
    pub fn on_gesture_pinch_begin<I: InputBackend>(&mut self, event: I::GesturePinchBeginEvent) {
        let fingers = event.fingers();
        let time = Event::time(&event);

        let keyboard = self.seat.get_keyboard().unwrap();
        let mods = keyboard.modifier_state();
        let pointer = self.seat.get_pointer().unwrap();
        let pos = pointer.current_location();
        // The fullscreen window fills the screen; a continuous zoom exits it
        // eagerly below (the gesture baselines against post-exit camera/zoom).
        let context = if self.is_fullscreen() {
            BindingContext::OnWindow
        } else {
            self.pointer_context(pos)
        };
        self.touch_young_window_by_gesture(
            context,
            &mods,
            &[
                GestureTrigger::Pinch { fingers },
                GestureTrigger::PinchIn { fingers },
                GestureTrigger::PinchOut { fingers },
            ],
        );

        // Check continuous Pinch trigger first
        let pinch_trigger = GestureTrigger::Pinch { fingers };
        if let Some(entry) = self.config.gesture_lookup(&mods, &pinch_trigger, context)
            && matches!(
                entry,
                GestureConfigEntry::Continuous(ContinuousAction::Zoom)
            )
        {
            // Exit before baselining: the gesture zooms from the restored
            // camera/zoom, not the locked fullscreen viewport.
            if self.is_fullscreen() {
                self.exit_fullscreen();
            }
            // Read before the cancel freezes the flight: a pinch begun while a
            // key flight to native zoom is just short of it starts "at 1".
            let heading_zoom = self.landing_view().1;
            self.cancel_animations();
            self.gesture_output = self.active_output();
            self.gesture_state = Some(GestureState::PinchZoom {
                initial_zoom: self.zoom(),
                min_zoom: self.min_zoom(),
                detent: canvas::ZoomDetent::starting_at(heading_zoom),
            });
            return;
        }

        // Check threshold PinchIn/PinchOut triggers
        let pin_in =
            self.config
                .gesture_lookup(&mods, &GestureTrigger::PinchIn { fingers }, context);
        let pin_out =
            self.config
                .gesture_lookup(&mods, &GestureTrigger::PinchOut { fingers }, context);

        let action_in = pin_in.and_then(|e| match e {
            GestureConfigEntry::Threshold(ThresholdAction::Fixed(a)) => Some(a.clone()),
            _ => None,
        });
        let action_out = pin_out.and_then(|e| match e {
            GestureConfigEntry::Threshold(ThresholdAction::Fixed(a)) => Some(a.clone()),
            _ => None,
        });

        if action_in.is_some() || action_out.is_some() {
            self.cancel_animations();
            self.gesture_state = Some(GestureState::PinchThreshold {
                fired_in: false,
                fired_out: false,
                action_in,
                action_out,
            });
            return;
        }

        // No binding — forward to client
        self.forward_pinch_begin(fingers, time);
        self.gesture_state = Some(GestureState::PinchForward);
    }

    pub fn on_gesture_pinch_update<I: InputBackend>(&mut self, event: I::GesturePinchUpdateEvent) {
        let scale = event.scale();
        let delta = event.delta();
        let rotation = event.rotation();
        let time = Event::time(&event);

        let Some(ref mut state) = self.gesture_state else {
            self.forward_pinch_update(delta, scale, rotation, time);
            return;
        };

        match state {
            GestureState::PinchZoom {
                initial_zoom,
                min_zoom,
                detent,
            } => {
                let (initial_zoom, min_zoom, mut detent) = (*initial_zoom, *min_zoom, *detent);
                // Fullscreen locks the camera and zoom (see `set_camera_on`); the
                // pinch just goes inert for the rest of the gesture.
                if self.gesture_output_fullscreen() {
                    return;
                }

                let scaled = 1.0 + (scale - 1.0) * self.config.zoom_trackpad_speed;
                let clamped = (initial_zoom * scaled).clamp(min_zoom, self.config.zoom_max);

                let (cur_zoom, cur_camera) = self.gesture_camera_zoom();
                // Each update steps from the zoom the last one left, not from
                // `initial_zoom`: a pinch begun just short of native zoom
                // would otherwise read the side it crossed to as stale.
                let new_zoom = detent.apply(cur_zoom, clamped);
                if let Some(GestureState::PinchZoom { detent: held, .. }) = &mut self.gesture_state
                {
                    *held = detent;
                }
                if new_zoom != cur_zoom {
                    self.user_moved_camera();
                    let pointer = self.seat.get_pointer().unwrap();
                    let pos = pointer.current_location();
                    let screen_pos = canvas_to_screen(CanvasPos(pos), cur_camera, cur_zoom).0;
                    let (camera, pointer_to) =
                        self.pinch_view(pos, screen_pos, (cur_camera, cur_zoom), new_zoom);

                    if let Some(ref output) = self.gesture_output {
                        let mut os = crate::state::output_state(output);
                        os.overview_return = None;
                        os.camera = camera;
                        os.zoom = new_zoom;
                        drop(os);
                    } else {
                        self.set_overview_return(None);
                        self.set_camera(camera);
                        self.set_zoom(new_zoom);
                    }
                    self.update_output_from_camera();

                    self.warp_pointer(pointer_to);
                }
            }
            GestureState::PinchForward => {
                self.forward_pinch_update(delta, scale, rotation, time);
            }
            GestureState::PinchThreshold {
                fired_in,
                fired_out,
                action_in,
                action_out,
            } => {
                let to_exec = if !*fired_in && scale < self.config.gesture_thresholds.pinch_in_scale
                {
                    *fired_in = true;
                    action_in.clone()
                } else if !*fired_out && scale > self.config.gesture_thresholds.pinch_out_scale {
                    *fired_out = true;
                    action_out.clone()
                } else {
                    None
                };
                if let Some(action) = to_exec {
                    self.execute_action(&action);
                }
            }
            _ => {
                self.forward_pinch_update(delta, scale, rotation, time);
            }
        }
    }

    pub fn on_gesture_pinch_end<I: InputBackend>(&mut self, event: I::GesturePinchEndEvent) {
        let cancelled = event.cancelled();
        let time = Event::time(&event);

        let Some(state) = self.gesture_state.take() else {
            self.gesture_output = None;
            self.forward_pinch_end(cancelled, time);
            return;
        };

        match state {
            GestureState::PinchZoom { .. } => {
                // The park pins zoom at exactly 1.0, so there is no drift left to
                // snap — whatever this gesture zoomed to before fullscreen landed
                // was overwritten by the park, not preserved. Skipping the write
                // keeps the snap from reaching for a pointer position and camera
                // that belong to the locked viewport.
                let inert = self.gesture_output_fullscreen();
                let (cur_zoom, cur_camera) = self.gesture_camera_zoom();
                let snapped = canvas::snap_zoom(cur_zoom);
                if !inert && snapped != cur_zoom {
                    self.user_moved_camera();
                    let pointer = self.seat.get_pointer().unwrap();
                    let pos = pointer.current_location();
                    let screen_pos = canvas_to_screen(CanvasPos(pos), cur_camera, cur_zoom).0;
                    let (camera, pointer_to) =
                        self.pinch_view(pos, screen_pos, (cur_camera, cur_zoom), snapped);
                    if let Some(ref output) = self.gesture_output {
                        let mut os = crate::state::output_state(output);
                        os.camera = camera;
                        os.zoom = snapped;
                        drop(os);
                    } else {
                        self.set_camera(camera);
                        self.set_zoom(snapped);
                    }
                    self.update_output_from_camera();
                    self.warp_pointer(pointer_to);
                }
            }
            GestureState::PinchForward => {
                self.forward_pinch_end(cancelled, time);
            }
            GestureState::PinchThreshold {
                fired_in: false,
                fired_out: false,
                ..
            } if !cancelled => {
                // Pinch that didn't reach threshold — no action
            }
            _ => {}
        }
        self.gesture_output = None;
    }

    /// The camera a pinch to `zoom` takes from the view `from`, holding the
    /// canvas point `pos` under the cursor's `screen_pos` as far as the camera
    /// rule lets it, and the canvas point the cursor goes to.
    fn pinch_view(
        &self,
        pos: Point<f64, Logical>,
        screen_pos: Point<f64, Logical>,
        from: (Point<f64, Logical>, f64),
        zoom: f64,
    ) -> (Point<f64, Logical>, Point<f64, Logical>) {
        let want = canvas::zoom_anchor_camera(pos, screen_pos, zoom);
        let camera = self.gesture_output_or_active().map_or(want, |output| {
            self.hand_camera_on(&output, from, want, zoom)
        });
        // A camera the rule moved does not hold `pos` under the cursor.
        // Following `pos` the cursor would creep across the screen, and the
        // next update would anchor on the crept cursor.
        let pointer = if camera == want {
            pos
        } else {
            screen_to_canvas(ScreenPos(screen_pos), camera, zoom).0
        };
        (camera, pointer)
    }

    fn forward_pinch_begin(&mut self, fingers: u32, time: InputTime) {
        let pointer = self.seat.get_pointer().unwrap();
        let serial = SERIAL_COUNTER.next_serial();
        pointer.gesture_pinch_begin(
            self,
            &WlPinchBegin {
                serial,
                time,
                fingers,
            },
        );
    }

    fn forward_pinch_update(
        &mut self,
        delta: Point<f64, Logical>,
        scale: f64,
        rotation: f64,
        time: InputTime,
    ) {
        let pointer = self.seat.get_pointer().unwrap();
        pointer.gesture_pinch_update(
            self,
            &WlPinchUpdate {
                time,
                delta,
                scale,
                rotation,
            },
        );
    }

    fn forward_pinch_end(&mut self, cancelled: bool, time: InputTime) {
        let pointer = self.seat.get_pointer().unwrap();
        let serial = SERIAL_COUNTER.next_serial();
        pointer.gesture_pinch_end(
            self,
            &WlPinchEnd {
                serial,
                time,
                cancelled,
            },
        );
    }
}
