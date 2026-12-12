use smithay::{
    input::{
        SeatHandler,
        pointer::{ButtonEvent, GrabStartData, MotionEvent, PointerGrab, PointerInnerHandle},
    },
    output::Output,
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::state::{DriftWm, output_logical_size, output_state};
use driftwm::canvas::{CanvasPos, ScreenPos, canvas_to_screen, grid_step, screen_to_canvas};

/// Max squared screen-pixel distance for a press-release to count as a
/// "click" (deselect) rather than a "drag" (pan). 5px → 25.
const CLICK_THRESHOLD_SQ: f64 = 25.0;

/// Screen px of float noise a warp's canvas round trip leaves on a cursor that
/// held still — far below any motion a device reports.
const WARP_NOISE: f64 = 1e-6;

/// Pointer grab that pans the viewport camera with momentum. Triggered by
/// Super+left-click or left-click on empty canvas; accumulates momentum so
/// the viewport coasts on release.
pub struct PanGrab {
    pub start_data: GrabStartData<DriftWm>,
    pub(crate) pan: PanGrabState,
}

pub(crate) struct PanGrabState {
    pub(crate) last_screen_pos: Point<f64, Logical>,
    /// Position at grab start — compared on release to decide click vs drag.
    pub(crate) start_screen_pos: Point<f64, Logical>,
    pub(crate) from_empty_canvas: bool,
    /// True once pointer has moved past CLICK_THRESHOLD from start.
    pub(crate) dragged: bool,
    /// Output this grab is pinned to; uses its camera/zoom throughout.
    pub(crate) output: Output,
    /// Last cursor canvas position clamped to `output`'s bounds. Re-dispatched
    /// when input routing momentarily crosses to another output mid-pan.
    pub(crate) last_clamped_location: Point<f64, Logical>,
}

impl PanGrabState {
    pub(super) fn update_motion(
        &mut self,
        data: &mut DriftWm,
        handle: &mut PointerInnerHandle<'_, DriftWm>,
        event: &MotionEvent,
    ) -> Point<f64, Logical> {
        // If input routing crossed to another output mid-pan, event.location is
        // expressed in that output's canvas frame; running it through this
        // output's camera yields a bogus delta that runs the camera away. Snap
        // the pointer back to the last in-bounds position and drop the event.
        if data
            .focused_output
            .as_ref()
            .is_some_and(|fo| *fo != self.output)
        {
            data.focused_output = Some(self.output.clone());
            let clamped_event = MotionEvent {
                location: self.last_clamped_location,
                serial: event.serial,
                time: event.time,
            };
            handle.motion(data, None, &clamped_event);
            return Point::from((0.0, 0.0));
        }

        let (camera, zoom) = {
            let os = output_state(&self.output);
            (os.camera, os.zoom)
        };

        // Clamp the cursor to this output's bounds so a drag-pan stays anchored
        // to the output it began on and can't wander onto a neighbour.
        let output_size = output_logical_size(&self.output);
        let screen = canvas_to_screen(CanvasPos(event.location), camera, zoom).0;
        let current_screen_pos: Point<f64, Logical> = (
            screen.x.clamp(0.0, output_size.w as f64 - 1.0),
            screen.y.clamp(0.0, output_size.h as f64 - 1.0),
        )
            .into();
        let screen_delta = current_screen_pos - self.last_screen_pos;

        let mouse_speed = data.config.mouse_speed;
        // A cursor that kept its screen spot (a camera or zoom tick's own warp,
        // or a push against the clamp) is no drag, and even a zero pan would end
        // whatever animation is running.
        // Far out the cursor's canvas position rounds twice between two reads
        // (this grab's re-place and the warp), half a grid step each, so at a
        // zoom of at most 1 up to one step in screen px (above 1 it is `zoom`
        // times that); in range that stays below WARP_NOISE.
        let noise = |now: f64, before: f64| {
            WARP_NOISE.max(grid_step(now.abs().max(before.abs())) * zoom.max(1.0))
        };
        let held_still = screen_delta.x.abs()
            < noise(event.location.x, self.last_clamped_location.x)
            && screen_delta.y.abs() < noise(event.location.y, self.last_clamped_location.y);
        // drift_pan_on returns zero while fullscreen locks the camera; the grab
        // stays live regardless, so a fullscreen exit mid-drag resumes without a jump.
        let camera_delta = if held_still {
            Point::from((0.0, 0.0))
        } else {
            data.drift_pan_on(
                Point::from((
                    -screen_delta.x * mouse_speed / zoom,
                    -screen_delta.y * mouse_speed / zoom,
                )),
                event.time.millis(),
                &self.output,
            )
        };
        self.last_screen_pos = current_screen_pos;

        if !self.dragged {
            let dx = current_screen_pos.x - self.start_screen_pos.x;
            let dy = current_screen_pos.y - self.start_screen_pos.y;
            if dx * dx + dy * dy >= CLICK_THRESHOLD_SQ {
                self.dragged = true;
            }
        }

        // Shift pointer canvas position so the cursor stays at the same screen spot.
        let location =
            screen_to_canvas(ScreenPos(current_screen_pos), camera, zoom).0 + camera_delta;
        self.last_clamped_location = location;
        let adjusted = MotionEvent {
            location,
            serial: event.serial,
            time: event.time,
        };
        handle.motion(data, None, &adjusted);
        if held_still {
            Point::from((0.0, 0.0))
        } else {
            Point::from((-screen_delta.x, -screen_delta.y))
        }
    }

    pub(super) fn clear_focus_if_click(&self, data: &mut DriftWm) {
        // Click-without-drag on empty canvas → unfocus. Must run BEFORE
        // unset_grab — unset() holds the pointer mutex and the seat
        // access would deadlock there.
        if self.from_empty_canvas && !self.dragged {
            let serial = SERIAL_COUNTER.next_serial();
            data.clear_focus_to_empty_canvas(serial);
        }
    }

    /// For the grab's `unset`. A release that flings has already cleared the
    /// flag and launched its fling. Any other end (another grab taking over,
    /// an unplug, an adaptive pan's quick release) finds it set, which would
    /// hold every later fling on this output back, so the pan stops where it
    /// is.
    pub(super) fn stop_if_held(&self) {
        let mut os = output_state(&self.output);
        if os.panning {
            os.panning = false;
            os.momentum.stop();
        }
    }
}

impl PointerGrab<DriftWm> for PanGrab {
    fn motion(
        &mut self,
        data: &mut DriftWm,
        handle: &mut PointerInnerHandle<'_, DriftWm>,
        _focus: Option<(<DriftWm as SeatHandler>::PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        self.pan.update_motion(data, handle, event);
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
            // The grab's own output, not the active one: a pen or a touch can
            // make another output active mid-drag with no motion to pull it back.
            output_state(&self.pan.output).panning = false;
            data.launch_momentum_on(&self.pan.output);
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn unset(&mut self, _data: &mut DriftWm) {
        self.pan.stop_if_held();
    }

    crate::grabs::forward_pointer_grab_methods!();
}
