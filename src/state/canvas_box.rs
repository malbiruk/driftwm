//! `[canvas] size = "windows"`: the canvas is the box round the canvas
//! windows' frames, grown to the largest monitor's usable area. Motion reads it
//! from the stage when it needs it; once per event-loop pass it is compared
//! with the box last drawn and with the box views were last kept on.

use smithay::output::Output;
use smithay::utils::{Logical, Rectangle, Size};

use driftwm::canvas::{CanvasBounds, CanvasLoc};
use driftwm::config::CanvasSize;
use driftwm::stage::StageElement;

use super::DriftWm;
use super::fence::frame_of;

/// What the event loop remembers of the windows' box between passes.
#[derive(Debug, Default)]
pub struct CanvasBoxes {
    drawn: Option<CanvasBounds>,
    /// The box a view outside of is left alone. While a move or resize grab is
    /// live it only grows, so at the release it holds the box from before the
    /// drag and everywhere the drag took it.
    settled: Option<CanvasBounds>,
    /// The minimum the connected monitors last gave, kept while none is.
    last_min: Option<Size<i32, Logical>>,
}

impl DriftWm {
    /// The box round the canvas windows. `connecting` is a monitor not in the
    /// registry yet, counted at its full logical size: at boot no minimum
    /// exists without it.
    pub(crate) fn windows_box(&self, connecting: Option<Size<i32, Logical>>) -> CanvasBounds {
        // A window still awaiting its first placement sits on a seed at the
        // view's centre, and would grow the box to wherever the view is.
        let frames = self
            .stage
            .windows()
            .filter(|w| self.is_canvas_window(*w) && !self.awaiting_placement(w))
            .filter_map(|w| {
                let loc = self.stage.position_of(w)?;
                let frame = frame_of(self.element_chrome(w), w.size());
                Some(Rectangle::new(loc.to_f64() + frame.loc, frame.size))
            });
        let min = self
            .box_minimum(connecting)
            .or(self.canvas_boxes.last_min)
            .unwrap_or_default();
        // Whole edges, as a box round frames has: a fractional home would give
        // half pixels.
        let home = CanvasLoc::rounded(self.config.home).to_f64();
        CanvasBounds::around(frames, min.to_f64(), home)
    }

    /// The largest usable area at zoom 1 among the connected monitors and
    /// `connecting`. The placeholder kept for an unplugged monitor is no
    /// monitor.
    fn box_minimum(&self, connecting: Option<Size<i32, Logical>>) -> Option<Size<i32, Logical>> {
        self.space
            .outputs()
            .filter(|o| !self.disconnected_outputs.contains(&o.name()))
            .map(|o| self.usable_area_on(o).size)
            .chain(connecting)
            .max_by_key(|s| i64::from(s.w) * i64::from(s.h))
    }

    /// Run after every event-loop dispatch, before the render. A changed box
    /// redraws every output: a commit dirties only the outputs showing its
    /// window, and the border may show anywhere. A box that shrank from under
    /// a view flies the view back onto it, but not while a hand is still
    /// dragging, and never a view that was outside before.
    pub fn keep_up_canvas_box(&mut self) {
        if !matches!(self.config.canvas_size, CanvasSize::Windows) {
            return;
        }
        if let Some(min) = self.box_minimum(None) {
            self.canvas_boxes.last_min = Some(min);
        }
        let new = self.windows_box(None);
        if self.canvas_boxes.drawn != Some(new) {
            self.canvas_boxes.drawn = Some(new);
            self.mark_all_dirty();
        }
        let old = match self.canvas_boxes.settled {
            Some(old) if old != new => old,
            Some(_) => return,
            None => {
                self.canvas_boxes.settled = Some(new);
                return;
            }
        };
        if self.move_or_resize_grab_is_live() {
            self.canvas_boxes.settled = Some(old.union(new));
            return;
        }
        self.canvas_boxes.settled = Some(new);
        self.fly_onto_box(old, new);
    }

    /// Every view whose landing centre `old` held and `new` does not flies to
    /// `new`'s nearest point at the zoom it lands at. A fullscreen output shows
    /// no canvas, and a placeholder is shown nowhere.
    fn fly_onto_box(&mut self, old: CanvasBounds, new: CanvasBounds) {
        let outputs: Vec<Output> = self
            .space
            .outputs()
            .filter(|o| {
                !self.disconnected_outputs.contains(&o.name()) && !self.is_output_fullscreen(o)
            })
            .cloned()
            .collect();
        for output in outputs {
            let (camera, zoom) = self.landing_view_on(&output);
            let u = self.usable_center_screen_on(&output);
            let centre = camera + u.downscale(zoom);
            if old.contains(centre) && !new.contains(centre) {
                self.set_camera_anchor(&output, new.nearest_inside(centre), u, zoom);
            }
        }
    }

    /// A reload flies nothing: both boxes start again from the box the new
    /// config gives.
    pub(crate) fn reset_canvas_boxes(&mut self) {
        let current =
            matches!(self.config.canvas_size, CanvasSize::Windows).then(|| self.windows_box(None));
        self.canvas_boxes.drawn = current;
        self.canvas_boxes.settled = current;
    }
}
