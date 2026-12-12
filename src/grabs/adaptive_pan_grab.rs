use smithay::{
    input::{
        SeatHandler,
        pointer::{ButtonEvent, GrabStartData, MotionEvent, PointerGrab, PointerInnerHandle},
    },
    utils::{Logical, Point},
};

use crate::grabs::PanGrabState;
use crate::input::gestures::direction_from_vector;
use crate::state::{DriftWm, output_state};
use driftwm::config::{Action, AdaptivePanAction, AdaptivePanType};

/// Pointer grab that pans the viewport and can navigate to the nearest window
/// depending on gesture duration. If the gesture is short (< threshold_ms),
/// it navigates to the nearest window in the drag direction. If the gesture
/// is long, it behaves like a normal pan with momentum.
pub struct AdaptivePanGrab {
    pub start_data: GrabStartData<DriftWm>,
    pub(crate) pan: PanGrabState,
    pub start_time: std::time::Instant,
    /// Cumulative delta during the gesture (for direction calculation).
    pub cumulative: Point<f64, Logical>,
    /// The adaptive pan action configuration.
    pub action: AdaptivePanAction,
}

impl PointerGrab<DriftWm> for AdaptivePanGrab {
    fn motion(
        &mut self,
        data: &mut DriftWm,
        handle: &mut PointerInnerHandle<'_, DriftWm>,
        _focus: Option<(<DriftWm as SeatHandler>::PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        self.cumulative += self.pan.update_motion(data, handle, event);
    }

    fn button(
        &mut self,
        data: &mut DriftWm,
        handle: &mut PointerInnerHandle<'_, DriftWm>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if handle.current_pressed().is_empty() {
            self.pan.clear_focus_if_click(data);

            // Decide based on gesture duration
            let duration = self.start_time.elapsed();
            if duration < std::time::Duration::from_millis(self.action.threshold_ms as u64) {
                // Short gesture: navigate to nearest window
                if self.pan.dragged {
                    let dir = direction_from_vector(self.cumulative);
                    let action = match self.action.pan_type {
                        AdaptivePanType::Center => Action::CenterNearest(dir),
                        AdaptivePanType::Focus => Action::FocusNearest(dir),
                    };
                    // Deferred: the action can exit fullscreen, which warps the
                    // pointer — outer pointer calls from inside this grab callback
                    // would deadlock on the pointer mutex.
                    data.loop_handle.insert_idle(move |data| {
                        data.execute_action(&action);
                    });
                }
                // No fling, step or not: `unset` finds the flag still set and
                // stops the pan before its auto-launch can coast.
            } else {
                // Long gesture: normal pan with momentum
                // The grab's own output, not the active one: a pen or a touch
                // can make another output active mid-drag.
                output_state(&self.pan.output).panning = false;
                data.launch_momentum_on(&self.pan.output);
            }

            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn unset(&mut self, _data: &mut DriftWm) {
        self.pan.stop_if_held();
    }

    crate::grabs::forward_pointer_grab_methods!();
}
