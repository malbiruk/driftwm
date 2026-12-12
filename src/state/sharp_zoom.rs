//! The settle of sharp zoom-in: each loop turn looks at every output's zoom,
//! and once one rests, sets the factor the membership pass tells windows by.
//! The decisions themselves are `driftwm::sharp_zoom`'s.

use std::time::Instant;

use smithay::output::Output;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

use crate::input::gestures::GestureState;

use super::{DriftWm, OutputState, output_state};

impl OutputState {
    /// A flight lands by assigning its target, and every camera flight sets a
    /// target equal to the zoom, which is no zoom moving.
    fn zoom_flying(&self) -> bool {
        self.zoom_target.is_some_and(|target| target != self.zoom)
    }

    /// Whether the scales this output tells are held. An output holding a
    /// fullscreen return view counts: its parked rect at zoom 1 shows more
    /// canvas than its view did, and the windows newly inside it must not be
    /// told sharp.
    pub(super) fn sharp_moving(&self) -> bool {
        self.fullscreen_return.is_some() || self.sharp_rest.moving(self.zoom, self.zoom_flying())
    }
}

impl DriftWm {
    /// Look at each output's zoom at `now`, and arm a timer for the nearest
    /// rest still pending: an idle output draws no frame and an idle loop
    /// wakes only on input, a frame or a timer. Runs before the turn's
    /// membership pass, and on the udev loop before its render, so a rest
    /// reaches clients and the screen in the same turn (the nested backend
    /// redraws on its own timer). A rest that changes a factor can also
    /// change the density title bars are drawn at.
    pub fn settle_sharp_zoom(&mut self, now: Instant) {
        let mut nearest: Option<Instant> = None;
        let mut factor_changed = false;
        for output in self.space.outputs() {
            if !self.disconnected_outputs.is_empty()
                && self.disconnected_outputs.contains(&output.name())
            {
                continue;
            }
            let trackpad_hand_on = self.trackpad_pinch_on(output);
            let mut os = output_state(output);
            // Its view is parked at zoom 1 behind the window and comes back
            // when the fullscreen ends, which seeds it.
            if os.fullscreen_return.is_some() {
                continue;
            }
            let (zoom, flying) = (os.zoom, os.zoom_flying());
            let hand_on = trackpad_hand_on || os.touch_hand_on;
            let factor = os.sharp_rest.factor();
            if let Some(due) = os.sharp_rest.look(zoom, flying, hand_on, now) {
                nearest = Some(nearest.map_or(due, |n| n.min(due)));
            }
            factor_changed |= os.sharp_rest.factor() != factor;
        }
        if let Some(due) = nearest {
            self.arm_sharp_timer(due);
        }
        if factor_changed {
            self.recompute_canvas_density();
        }
    }

    /// Recompute the densities after an output's sharp factor changed, and
    /// redraw every output when the canvas one moved: an output showing only
    /// stand-ins, or apps that ignore the scale, draws no frame of its own.
    pub(super) fn recompute_canvas_density(&mut self) {
        let density = self.canvas_decoration_scale;
        self.recompute_decoration_scale();
        if self.canvas_decoration_scale != density {
            self.mark_all_dirty();
        }
    }

    fn trackpad_pinch_on(&self, output: &Output) -> bool {
        matches!(self.gesture_state, Some(GestureState::PinchZoom { .. }))
            && self.gesture_output.as_ref() == Some(output)
    }

    /// Replaced only by an earlier deadline. A later one waits for the armed
    /// timer to fire: its callback clears the record, and the settle that
    /// follows in the same turn arms the next.
    fn arm_sharp_timer(&mut self, due: Instant) {
        if let Some((token, armed)) = self.sharp_timer {
            if armed <= due {
                return;
            }
            self.loop_handle.remove(token);
        }
        self.sharp_timer = self
            .loop_handle
            .insert_source(Timer::from_deadline(due), |_, _, data: &mut DriftWm| {
                data.sharp_timer = None;
                TimeoutAction::Drop
            })
            .ok()
            .map(|token| (token, due));
    }

    /// Keep the texture limit a backend's renderer reports; a backend whose
    /// query failed reports nothing and the safe default stays.
    pub fn set_texture_limit(&mut self, renderer_limit: i32) {
        self.texture_limit = renderer_limit.min(crate::decorations::MAX_BUFFER_EXTENT);
    }
}
