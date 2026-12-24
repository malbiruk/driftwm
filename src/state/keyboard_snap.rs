//! `move-to-snap` / `resize-to-snap`: the keyboard walks between the stops
//! drag snapping offers, every family at any distance. A move also walks to the
//! side docks a gap off an adjacent neighbour's sides, a resize to half a gap
//! before its middle.

use smithay::utils::Point;

use super::{DriftWm, MinimalPan, NavZoom, StageWindow};
use driftwm::canvas::CanvasLoc;
use driftwm::config::Direction;
use driftwm::layout::snap::{self, SnapRect, StopQuery};

impl DriftWm {
    /// Move the focused canvas element along `dir` to the nearest stop past
    /// where it sits, and bring the camera along if that leaves the viewport.
    /// With no stop that way it nudges by `nudge_step` instead, the camera
    /// scrolling along with it once its leading edge reaches `outer_gap` from
    /// the usable edge.
    pub(crate) fn move_to_snap_focused(&mut self, dir: &Direction) {
        let Some((horizontal, forward)) = axis_of(dir) else {
            return;
        };
        let Some(element) = self.focused_element().filter(|e| self.is_movable_window(e)) else {
            return;
        };
        let Some(loc) = self.stage.position_of(&element) else {
            return;
        };

        let (others, bar, bw) = self.keyboard_targets(&element);
        // The size the placement assumes, not committed geometry: the action
        // prelude may have just exited fullscreen, and the client goes on
        // reporting the output's size until it acks the restore.
        let size = self.placed_element_size(&element);
        let frame = super::fit::snap_rect_at(loc, size, bar, bw);
        let q = StopQuery {
            side_docks: true,
            ..self.stop_query(&frame, horizontal)
        };
        let (from, extent) = if horizontal {
            (frame.x_low, frame.x_high - frame.x_low)
        } else {
            (frame.y_low, frame.y_high - frame.y_low)
        };
        let stop = snap::next_origin(from, forward, extent, &others, &q);
        let new_loc = match stop {
            // The stop places the visual frame; the stage holds the content
            // top-left, one border in and the bar down from it.
            Some(origin) if horizontal => {
                CanvasLoc::truncated(Point::from((origin, loc.y()))) + Point::from((bw, 0))
            }
            Some(origin) => {
                CanvasLoc::truncated(Point::from((loc.x(), origin))) + Point::from((0, bar + bw))
            }
            // No clear stop means no window ahead in the perpendicular span:
            // the one reaching furthest that way would offer a clear far dock.
            // So the nudge can't land on a window either.
            None => {
                let step = self.canvas_step(&element, self.config.nudge_step);
                if step == 0 {
                    return;
                }
                let step = if forward { step } else { -step };
                if horizontal {
                    loc + Point::from((step, 0))
                } else {
                    loc + Point::from((0, step))
                }
            }
        };
        let new_loc = self.keyboard_move_element(&element, loc, new_loc);

        // Judged where a flight still under way lands, not at its current
        // frame: a pan heading for the previous stop would leave this one.
        let (camera, zoom) = self.landing_view();
        let landed = super::fit::snap_rect_at(new_loc, size, bar, bw);
        if stop.is_some() {
            if !Self::frame_fully_in_view_at(&landed, self.get_usable_area(), camera, zoom) {
                self.navigate_to_element(&element, NavZoom::Keep);
            }
            return;
        }
        // As an edge pan carries a dragged window: it rides the `outer_gap`
        // line while the canvas scrolls under it, only the way the window
        // went, where parking every step would throw the view around. Shown
        // at the size just judged, which a client that declined a resize is
        // still drawn at.
        let pan = MinimalPan::LeadingEdge {
            horizontal,
            forward,
        };
        if self.minimal_pan_moves(&element, &landed, camera, zoom, pan) {
            self.pan_minimally_to_element(&element, &landed, camera, zoom, pan);
        }
    }

    /// Move `element` from `from` toward `to`, as far as the fence lets it, and
    /// return where it went. The user moved it, so a recenter it owes keeps the
    /// corner it went to.
    pub(crate) fn keyboard_move_element(
        &mut self,
        element: &StageWindow,
        from: CanvasLoc,
        to: CanvasLoc,
    ) -> CanvasLoc {
        let frame = self.element_frame(element, self.placed_element_size(element));
        let to = self.fenced(from, to, frame);
        self.map_window(element.clone(), to, false);
        self.animate_element_move_from(element, from, None);
        self.user_moved(element, super::Settle::Corner);
        to
    }

    /// The canvas px that `step` screen px cover for `element`, keeping the
    /// sign and never rounding a nonzero step down to nothing. Measured at the
    /// landing zoom of the active output if that view shows the element's
    /// centre (the view move-to-snap scrolls), else of `output_for_window`.
    pub(crate) fn canvas_step(&self, element: &StageWindow, step: i32) -> i32 {
        if step == 0 {
            return 0;
        }
        let center = self.stage.position_of(element).map(|loc| {
            let size = self.placed_element_size(element);
            loc + Point::from((size.w / 2, size.h / 2))
        });
        let active = self.active_output().filter(|output| {
            let (camera, zoom) = self.landing_view_on(output);
            let view = driftwm::canvas::visible_canvas_rect(
                camera,
                super::output_logical_size(output),
                zoom,
            );
            center.is_some_and(|c| view.contains(c.to_f64()))
        });
        let zoom = active
            .or_else(|| self.output_for_window(element))
            .map_or(1.0, |output| self.landing_view_on(&output).1);
        step.signum() * ((f64::from(step.unsigned_abs()) / zoom).round() as i32).max(1)
    }

    /// Resize the focused canvas element by walking its right or bottom edge:
    /// `right` / `down` grow it out to the next stop, never past the usable
    /// area or over another window; `left` / `up` pull it back to the previous
    /// one, or by `resize_step` with none inside the window.
    pub(crate) fn resize_to_snap_focused(&mut self, dir: &Direction) {
        let Some((horizontal, grow)) = axis_of(dir) else {
            return;
        };
        let Some((element, start)) = self.step_target() else {
            return;
        };
        let (others, bar, bw) = self.keyboard_targets(&element);
        let frame = super::fit::snap_rect_at(start.loc, start.size, bar, bw);
        let Some(output) = self.output_for_window(&element) else {
            return;
        };
        // The fence `fill-window` grows inside, refused the same way for a
        // window lying entirely outside it: `output_for_window` falls back to
        // the active output for a window no viewport shows, and that
        // viewport's far edge is no bound for a window screens away.
        let fence = self
            .usable_canvas_bounds(&output)
            .inset(self.config.outer_frame_inset(&output.name(), bw));
        if !frame.overlaps(&fence) {
            return;
        }
        let q = self.stop_query(&frame, horizontal);
        // A cell-rounding client answers short of, or past, the stop it was
        // asked for. Walking on from that answer would re-ask for the same
        // stop on every press, so the walk starts from whichever of the
        // answered and requested edges is further along.
        let requested =
            super::fit::snap_rect_at(start.loc, self.requested_element_size(&element), bar, bw);
        let (edge, requested_edge, anchor, bound) = if horizontal {
            (frame.x_high, requested.x_high, frame.x_low, fence.x_high)
        } else {
            (frame.y_high, requested.y_high, frame.y_low, fence.y_high)
        };
        let target = if grow {
            snap::next_grow_line(edge, edge.max(requested_edge), bound, &others, &q)
        } else {
            let from = edge.min(requested_edge);
            // A zero step isn't a reliable no-op: from a declined request it
            // would ask for that request again.
            let step = self.canvas_step(&element, self.config.resize_step);
            snap::next_shrink_line(from, anchor, bound, &others, &q)
                .or_else(|| (step > 0).then_some(from - step as f64))
        };
        let Some(target) = target else {
            return;
        };
        let axis = if horizontal {
            Direction::Right
        } else {
            Direction::Down
        };
        self.step_resize(&element, start, &axis, (target - edge).round() as i32);
    }

    /// The rects `element` can stop at, and its own bar and border. Unlike a
    /// drag's `snap_targets`, `snap = false` elements count: a key asks for the
    /// next place, and a place on top of another window is none.
    fn keyboard_targets(&self, element: &StageWindow) -> (Vec<SnapRect>, i32, i32) {
        let others = self
            .rects_in_layer(element)
            .into_iter()
            .filter(|(w, _)| w != element)
            .map(|(_, rect)| rect)
            .collect();
        (
            others,
            self.window_ssd_bar(element),
            self.element_border_width(element),
        )
    }

    /// The query for `frame`'s stops along one axis, with the alignment band a
    /// drag at zoom 1 would use.
    fn stop_query(&self, frame: &SnapRect, horizontal: bool) -> StopQuery {
        let (perp_low, perp_high) = if horizontal {
            (frame.y_low, frame.y_high)
        } else {
            (frame.x_low, frame.x_high)
        };
        StopQuery {
            horizontal,
            perp_low,
            perp_high,
            gap: self.config.snap_gap,
            align_band: self.config.snap_gap + self.config.snap_distance,
            // The magnetism knobs tune a drag, not what the keyboard can reach.
            same_edge: true,
            edge_center: true,
            side_docks: false,
        }
    }
}

/// `(horizontal, toward higher coordinates)` for a cardinal direction. The
/// diagonals never parse for these actions.
fn axis_of(dir: &Direction) -> Option<(bool, bool)> {
    match dir {
        Direction::Left => Some((true, false)),
        Direction::Right => Some((true, true)),
        Direction::Up => Some((false, false)),
        Direction::Down => Some((false, true)),
        _ => None,
    }
}
