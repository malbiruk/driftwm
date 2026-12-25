//! `[canvas] size = "windows"`: the canvas is the box round the canvas
//! windows' frames, each widened by `[snap] gap` on every side, and the
//! `[navigation]` anchors, grown to the largest monitor's usable area. Motion
//! reads it from the stage when it needs it; once per event-loop pass it is
//! compared with the box last drawn and with the box views were last kept on.

use std::cell::RefCell;

use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::with_states;

use driftwm::canvas::{CanvasBounds, CanvasLoc};
use driftwm::config::CanvasSize;
use driftwm::stage::StageElement;
use driftwm::window_ext::WindowExt;

use super::fence::frame_of;
use super::{DriftWm, StageWindow, output_state};
use crate::grabs::{ResizeState, TouchGestureGrab};
use crate::input::gestures::GestureState;

/// What the event loop remembers of the windows' box between passes.
#[derive(Debug, Default)]
pub struct CanvasBoxes {
    drawn: Option<CanvasBounds>,
    /// The box a view outside of is left alone. While a move or resize grab or
    /// a pinch is live it only grows, so at the release it holds the box from
    /// before and everywhere the hand took it.
    settled: Option<CanvasBounds>,
    /// The minimum the connected monitors last gave, kept while none is.
    last_min: Option<Size<i32, Logical>>,
}

impl DriftWm {
    /// The box round the canvas windows, each with `[snap] gap` beyond its
    /// frame as if the border were a neighbour, and the anchors, which get no
    /// margin. `connecting` is a monitor not in the registry yet, counted at
    /// its full logical size: at boot no minimum exists without it.
    pub(crate) fn windows_box(&self, connecting: Option<Size<i32, Logical>>) -> CanvasBounds {
        // Whole, so the box keeps a frame's whole edges.
        let margin = f64::from(self.config.snap_gap.round() as i32);
        // `is_canvas_window` with the pin read off the entry, so no window
        // costs a scan of the stage. A window still awaiting its first
        // placement sits on a seed at the view's centre, and would grow the box
        // to wherever the view is.
        let mut frames = self
            .stage
            .entries()
            .filter(|e| {
                !e.pinned
                    && !e.window.is_widget()
                    && !self.is_window_fullscreen(e.window)
                    && !self.hidden_by_deferred_adopt(e.window)
                    && !self.awaiting_placement(e.window)
            })
            .map(|e| {
                let frame = frame_of(self.element_chrome(e.window), self.placed_size(e.window));
                Rectangle::new(
                    e.position.to_f64() + frame.loc - Point::from((margin, margin)),
                    frame.size + Size::from((2.0 * margin, 2.0 * margin)),
                )
            })
            .peekable();
        let min = self
            .box_minimum(connecting)
            .or(self.canvas_boxes.last_min)
            .unwrap_or_default();
        // Whole edges, as a box round frames has: a fractional home would give
        // half pixels.
        let home = CanvasLoc::rounded(self.config.home).to_f64();
        // `around` falls back to home only for an empty list, so with anchors
        // present home has to be added by hand while no window counts: a new
        // monitor starts on the box's point nearest home.
        let home_rect = frames
            .peek()
            .is_none()
            .then(|| Rectangle::new(home, Size::default()));
        let anchors = self
            .config
            .nav_anchors
            .iter()
            .map(|&anchor| CanvasBounds::whole_pixel_rect(anchor));
        CanvasBounds::around(frames.chain(home_rect).chain(anchors), min.to_f64(), home)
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
    /// a view flies the view back onto it, but not while a hand still drags
    /// or pinches, and never a view that was outside before.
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
        if self.move_or_resize_grab_is_live() || self.pinch_is_live() {
            self.canvas_boxes.settled = Some(old.union(new));
            return;
        }
        self.canvas_boxes.settled = Some(new);
        self.fly_onto_box(old, new);
    }

    /// A pinch writes the camera and the zoom on every event and leaves a
    /// flight in the air, which would pull against it and, once the fingers
    /// lift, land at the zoom the box changed at. A pan clears the flight.
    fn pinch_is_live(&self) -> bool {
        matches!(self.gesture_state, Some(GestureState::PinchZoom { .. }))
            || self.seat.get_touch().is_some_and(|touch| {
                touch.with_grab(|_, grab| {
                    grab.downcast_ref::<TouchGestureGrab>()
                        .is_some_and(TouchGestureGrab::pinches)
                }) == Some(true)
            })
    }

    /// Every view whose landing centre `old` held and `new` does not flies to
    /// `new`'s nearest point at the zoom it lands at. A fullscreen output shows
    /// no canvas, and a placeholder is shown nowhere. A centre within half a
    /// screen pixel of a box counts as held: read back off a camera at a wall,
    /// it comes out a hair either side of the edge. A view parked to land when
    /// a window's freeze lets go is judged where it lands, while it still
    /// would: a flight armed now would cancel it then.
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
            let parked = self
                .window_animations
                .pending_view_on(&output.name())
                .filter(|view| view.would_land(&output_state(&output)))
                .map(|view| (view.camera, view.zoom));
            let (camera, zoom) = parked.unwrap_or_else(|| self.landing_view_on(&output));
            let u = self.usable_center_screen_on(&output);
            let centre = camera + u.downscale(zoom);
            let held = |rect: CanvasBounds| {
                let nearest = rect.nearest_inside(centre);
                let reach = 0.5 / zoom;
                (nearest.x - centre.x).abs() <= reach && (nearest.y - centre.y).abs() <= reach
            };
            if held(old) && !held(new) {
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

    /// The size `element`'s stage position was written for. A fit, a step
    /// resize or an exit writes the position at once and asks the client for
    /// the size, so until the client has answered, the size asked for; then
    /// what it committed, which a terminal rounds down to whole cells. An ack is
    /// no answer: a toolkit acks on receipt and can draw its old size once more.
    /// Only an exit and a resize keep that size on record; after any other
    /// request the first commit that follows the ack counts.
    pub(super) fn placed_size(&self, element: &StageWindow) -> Size<i32, Logical> {
        let Some((window, toplevel)) = element.client().and_then(|w| Some((w, w.toplevel()?)))
        else {
            return element.size();
        };
        // A resize grab moves the window only as each size is committed, unless
        // a placement owns the size, as at its commit.
        let resize_grab = with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<RefCell<ResizeState>>()
                .is_some_and(|state| !matches!(*state.borrow(), ResizeState::Idle))
        });
        if resize_grab && !self.placement_owns_size(window) {
            return window.geometry().size;
        }
        let drawn = window.geometry().size;
        let asked = super::configured_window_size(window);
        let id = toplevel.wl_surface().id();
        let draws_old_size = self
            .pending_recenter
            .get(&id)
            .is_some_and(|owed| owed.pre_exit_size == drawn)
            || self
                .pending_resizes
                .get(&id)
                .is_some_and(|resize| resize.requested == asked && !resize.redrawn);
        if super::answered_configured_size(window) && !draws_old_size {
            drawn
        } else {
            asked
        }
    }
}
