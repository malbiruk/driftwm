use smithay::{
    desktop::Window,
    output::Output,
    reexports::wayland_server::Resource,
    utils::{Logical, Point, Size},
    wayland::seat::WaylandFocus,
};

use super::{DriftWm, StageWindow, output_state};
use crate::grabs::SizeConstraints;
use driftwm::canvas::{CanvasLoc, NATIVE_ZOOM, NATIVE_ZOOM_NOISE, ScreenPos, screen_to_canvas};
use driftwm::config;
use driftwm::layout::snap::SnapRect;
use driftwm::stage::FillSaved;

/// The window's target content size + map location after filling the free space
/// around it, or `None` when filling is a no-op (a fit window or one its own
/// maximum holds back that already fills the space, or the window sits entirely
/// outside the usable area).
struct FillGeometry {
    new_loc: CanvasLoc,
    new_size: Size<i32, Logical>,
    /// The window already has this rect: the fill only records the view.
    in_place: bool,
    /// The filled window's own rect.
    frame: SnapRect,
    /// The usable area in canvas coords the fill grew inside — *not* `frame`.
    /// Recorded so `fill_restore_view` can invert it back to a camera+zoom.
    viewport_bounds: SnapRect,
    /// Name of the output `viewport_bounds` was measured against.
    viewport_output: String,
}

impl DriftWm {
    /// `output`'s usable area as a canvas rect, through its own camera and zoom.
    pub(super) fn usable_canvas_bounds(&self, output: &Output) -> SnapRect {
        let usable = self.usable_area_on(output);
        let (camera, zoom) = {
            let os = output_state(output);
            (os.camera, os.zoom)
        };
        let top_left = screen_to_canvas(
            ScreenPos(Point::from((usable.loc.x as f64, usable.loc.y as f64))),
            camera,
            zoom,
        )
        .0;
        let bottom_right = screen_to_canvas(
            ScreenPos(Point::from((
                (usable.loc.x + usable.size.w) as f64,
                (usable.loc.y + usable.size.h) as f64,
            ))),
            camera,
            zoom,
        )
        .0;
        SnapRect {
            x_low: top_left.x,
            x_high: bottom_right.x,
            y_low: top_left.y,
            y_high: bottom_right.y,
        }
    }

    fn compute_fill_geometry(&self, window: &Window) -> Option<FillGeometry> {
        let surface = window.wl_surface()?;
        let output = self.output_for_window(window)?;
        let bounds = self.usable_canvas_bounds(&output);

        #[allow(clippy::mutable_key_type)]
        let obstacles: Vec<SnapRect> = self
            .all_windows_with_snap_rects()
            .into_iter()
            .filter(|(w, _)| w != window)
            .map(|(_, r)| r)
            .collect();

        // `window_snap_rect` inflates content by the SSD bar (top) and border
        // (all sides); mirror that inflation onto the client's content-space
        // size hints so the constraints live in the same frame space as the
        // rects, preserving the 0 = unconstrained sentinel.
        let bar = self.window_ssd_bar(window);
        let bw = self.window_border_width(&surface);

        // Grow from the last configured size, not the last committed one: a fill
        // dispatched while fullscreen runs right after the exit guard, and the
        // exit only *sends* the smaller configure, so committed geometry still
        // reports the viewport — a seed already spanning the whole usable area
        // with nothing to grow into.
        let cur_size = super::configured_window_size(window);
        let cur_loc = self.stage.position_of(window)?;
        let current = super::fit::snap_rect_at(cur_loc, cur_size, bar, bw);
        // Views overlap by default, so the display showing the window's centre
        // is registration order, not the one the user is looking at. Wherever
        // `fill_rect` can fill on the cursor's display, fill there.
        let (output, bounds) = self
            .active_output()
            .map(|o| {
                let bounds = self.usable_canvas_bounds(&o);
                (o, bounds)
            })
            .filter(|(o, bounds)| {
                let inset = self.config.outer_frame_inset(&o.name(), bw);
                current.overlaps(&bounds.inset(inset))
            })
            .unwrap_or((output, bounds));
        let inflate = |v: i32, extra: i32| -> f64 { if v > 0 { (v + extra) as f64 } else { 0.0 } };
        let constraints = SizeConstraints::for_window(window);
        let min_size = (
            inflate(constraints.min.w, 2 * bw),
            inflate(constraints.min.h, 2 * bw + bar),
        );
        let max_size = (
            inflate(constraints.max.w, 2 * bw),
            inflate(constraints.max.h, 2 * bw + bar),
        );

        let inset = self.config.outer_frame_inset(&output.name(), bw);
        // A window inside the canvas grows up to its border, flush with it: the
        // free rect is cut to the canvas after the inset that keeps it off the
        // view's edges.
        let room = match self.fence_bounds() {
            Some(rect)
                if self.frame_fits(
                    cur_loc,
                    super::fence::frame_of(self.element_chrome(window), cur_size),
                ) =>
            {
                SnapRect {
                    x_low: bounds.x_low.max(rect.left - inset),
                    x_high: bounds.x_high.min(rect.right + inset),
                    y_low: bounds.y_low.max(rect.top - inset),
                    y_high: bounds.y_high.min(rect.bottom + inset),
                }
            }
            _ => bounds,
        };
        let place = |max_size| {
            let filled = driftwm::layout::fill::fill_rect(
                current,
                &obstacles,
                room,
                inset,
                self.config.snap_gap,
                min_size,
                max_size,
            )?;

            // Invert `window_snap_rect` back to a content size + top-left location.
            let bw = bw as f64;
            let bar = bar as f64;
            // Deflating a sliver free-region by borders/bar can go non-positive; a
            // client size must stay at least 1px on each axis.
            let new_size = Size::from((
                ((filled.x_high - filled.x_low - 2.0 * bw).round() as i32).max(1),
                ((filled.y_high - filled.y_low - 2.0 * bw - bar).round() as i32).max(1),
            ));
            let new_loc =
                CanvasLoc::rounded(Point::from((filled.x_low + bw, filled.y_low + bar + bw)));
            Some((filled, new_loc, new_size))
        };
        let (filled, new_loc, new_size) = place(max_size)?;

        // Compared against the same restore-authoritative size the seed used.
        let in_place = new_size == cur_size && new_loc == cur_loc;
        // A fit window that already fills stays fit. One its own maximum holds
        // back does not fill its space, and marked filled it would be sent to an
        // old view.
        let held_back =
            || place((0.0, 0.0)).is_none_or(|(_, loc, size)| (loc, size) != (new_loc, new_size));
        if in_place && (self.stage.is_fit(window) || held_back()) {
            return None;
        }
        Some(FillGeometry {
            new_loc,
            new_size,
            in_place,
            frame: filled,
            viewport_bounds: bounds,
            viewport_output: output.name(),
        })
    }

    pub fn fill_window(&mut self, window: &Window) {
        let Some(wl_surface) = window.wl_surface() else {
            return;
        };
        // A widget or pinned window has no free canvas space to grow into.
        if self.is_pinned(window)
            || config::applied_rule(&wl_surface).is_some_and(|r| r.is_widget())
        {
            return;
        }

        let Some(FillGeometry {
            new_loc,
            new_size,
            in_place,
            frame,
            viewport_bounds,
            viewport_output,
        }) = self.compute_fill_geometry(window)
        else {
            return;
        };

        let Some(saved_pos) = self.stage.position_of(window) else {
            return;
        };
        // The rect to come back to is the one the window has. A filled window
        // gets here only with nothing to undo (`toggle_fill_window`): its
        // restore size and record can predate that rect (an unpin moves a window
        // and keeps its fill).
        let (saved_pos, saved_size) = if in_place || self.stage.is_fill(window) {
            (saved_pos, super::configured_window_size(window))
        } else {
            // Use the tracked restore size rather than window.geometry().size — for
            // Chromium the latter shrinks on each round-trip (see fit_window). On a
            // window this fill is taking out of fit, the pre-fit size is the only one
            // worth coming back to, and it has to be read before the clear below —
            // a fit window that never carried a restore size would otherwise record
            // the fit size as the rect an unfill restores.
            let pre_fit = self.stage.fit_saved(window);
            let saved_size = pre_fit
                .map(|saved| saved.size)
                .or_else(|| self.stage.restore_size(window))
                .unwrap_or_else(|| window.geometry().size);
            // The pre-fit size against the fit rect's top-left describes no rect the
            // window ever had, and an unfill would drop it in the viewport's corner.
            // Re-derive the position around the fit rect's visual center, exactly as
            // `unfit_window` restores, so the two halves come from one epoch again.
            let saved_pos = if let Some(pre_fit) = pre_fit {
                let bar = self.window_ssd_bar(window);
                let center = super::visual_frame_center(
                    saved_pos,
                    super::configured_window_size(window),
                    bar as f64,
                ) - pre_fit.shift;
                super::frame_loc_for_center(center, saved_size, bar)
            } else {
                saved_pos
            };
            (saved_pos, saved_size)
        };

        self.record_drawn_size(window);
        let settling = self.pending_recenter.contains_key(&wl_surface.id());
        // A fill places the window absolutely.
        self.drop_owed_recenter(window);

        if !in_place {
            self.animate_window_geometry(window, new_size, None);
            self.send_size_configure(window, new_size);
            self.map_window(window.clone(), new_loc, false);
        }
        self.stage.set_fill(
            window,
            FillSaved {
                pre_fill_position: saved_pos,
                pre_fill_size: saved_size,
                viewport_bounds,
                viewport_output,
                filled_at: new_loc,
            },
        );
        // Whatever ends the fill without undoing it (a move) leaves the window
        // this size; an unfill or a fit puts the pre-fill one back.
        self.stage.set_restore_size(window, new_size);
        // The fill above inherited the pre-fit size as its own restore point and
        // the window no longer occupies the fit rect, so fit membership would
        // only claim a rect nothing holds — and hand the same size back twice.
        self.stage.clear_fit(window);
        // Cache the filled rect directly: `geometry().size` is still pre-ack, so
        // `refresh_stable_snap_rect` would cache stale dimensions. Unlike plain
        // fit, the filled rect is the window's new in-place identity — leaving
        // the pre-fill rect cached makes every later commit read as "grew past
        // settled" (a perpetual reflow scan once something clears the fill
        // state, and a reflow translation if the fill kept an unresolvable
        // overlap), and skews the spatial-focus queries built on this cache.
        // In place nothing moved, so the cached rect stays right, unless the
        // settle dropped above would have refreshed it (after an unfill it
        // still holds the larger rect).
        if !in_place || settling {
            self.stable_snap_rects.insert(wl_surface.id(), frame);
        }
    }

    pub fn unfill_window(&mut self, window: &Window) {
        if window.wl_surface().is_none() {
            return;
        }
        let Some(FillSaved {
            pre_fill_position,
            pre_fill_size,
            ..
        }) = self.stage.take_fill_saved(window)
        else {
            return;
        };

        self.stage.set_restore_size(window, pre_fill_size);
        self.animate_window_geometry(window, pre_fill_size, None);
        self.send_size_configure(window, pre_fill_size);

        // The restore below maps before the client acks, so the animation has a
        // single target and travels the filled rect → restored rect as one leg.
        // Deferring it left the chase shrinking the window anchored at the filled
        // rect's top-left, then jumping when the settle fired. The filled rect
        // `fill_window` cached is stale, so refresh.
        self.establish_exit_placement(
            &StageWindow::Client(window.clone()),
            pre_fill_position,
            pre_fill_size,
            None,
            true,
        );
    }

    pub fn toggle_fill_window(&mut self, window: &Window) {
        if self.fill_changed_rect(window) {
            self.unfill_window(window);
        } else {
            self.fill_window(window);
        }
    }

    /// Whether the fill gave `window` another rect than it had, so that there is
    /// something to undo. The configured size, not the drawn one: a second press
    /// before the client answers the fill must still unfill, and a terminal's
    /// drawn size never equals it.
    fn fill_changed_rect(&self, window: &Window) -> bool {
        self.stage.fill_saved(window).is_some_and(|saved| {
            saved.pre_fill_position != saved.filled_at
                || saved.pre_fill_size != super::configured_window_size(window)
        })
    }

    /// The camera and zoom `window`'s fill was computed in, for `output`, or
    /// `None` when the stored view no longer applies and the caller should fall
    /// back to plain centering.
    ///
    /// Inverts the stored usable-area-in-canvas-coords rect through the same
    /// `screen_to_canvas` (`canvas = screen / zoom + camera`) that built it.
    /// Everything here is internal y-down — the y-up helpers in `canvas.rs`
    /// (`viewport_center` / `camera_for_center`) are the user-facing IPC and
    /// state-file convention, not this one.
    pub(super) fn fill_restore_view(
        &self,
        window: &Window,
        output: &Output,
    ) -> Option<(Point<f64, Logical>, f64)> {
        let saved = self.stage.fill_saved(window)?;

        // The stored rect is `output`'s usable area only if it was measured
        // against `output`. Elsewhere it inverts to a camera for a viewport
        // nobody ever looked through, and the aspect check below cannot catch it
        // — two identically-shaped monitors agree by construction. The fill
        // records the output `output_for_window` resolved, so a restore from
        // another output is a genuine disagreement this rejects.
        if saved.viewport_output != output.name() {
            return None;
        }

        // The stored framing describes the window where the fill left it. Every
        // ordinary move clears fill outright and a neighbour's push carries
        // `filled_at` along, but a couple of paths (the fullscreen restore
        // floor, an unpin) relocate a still-filled window — restoring that
        // camera would then aim at canvas the window has vacated. Position
        // only: a client that resizes itself keeps its fill view, since the
        // restored camera still frames the same canvas region.
        if self.stage.position_of(window) != Some(saved.filled_at) {
            return None;
        }

        let bounds_w = saved.viewport_bounds.x_high - saved.viewport_bounds.x_low;
        let bounds_h = saved.viewport_bounds.y_high - saved.viewport_bounds.y_low;
        // Non-finite is rejected explicitly, not implied by the sign test. A NaN
        // rect fails every comparison below, so it would reach `.min(max_zoom)`
        // — which launders the NaN zoom into `max_zoom` while the camera comes out
        // `(NaN, NaN)` and is written to `camera_target` and the zoom anchor. An
        // infinite one instead *passes* `> 0.0` and divides to `zoom == 0.0`,
        // which clears the aspect and `max_zoom` checks and then inverts to the
        // same `±inf`/`NaN` camera the zero-size usable area below guards
        // against.
        if !(bounds_w > 0.0 && bounds_h > 0.0 && bounds_w.is_finite() && bounds_h.is_finite()) {
            return None;
        }

        let usable = self.usable_area_on(output);
        // Exclusive zones can consume both axes (smithay floors a zone's size at
        // 0), and `0 x 0` divides to `zoom_x == zoom_y == 0.0`: the aspect check
        // compares 0.0 with itself and passes, so does the `max_zoom` reject, and
        // out comes a `±inf` — `NaN` where `usable.loc` is 0 — camera beside a
        // `zoom_target` of 0.0 that `set_zoom` does not clamp, wedging the
        // output's transform. Plain centering survives that state. Only the total
        // collapse slips through; one flattened axis fails the aspect check.
        if usable.size.w <= 0 || usable.size.h <= 0 {
            return None;
        }
        let max_zoom = self.config.zoom_max;
        let zoom_x = usable.size.w as f64 / bounds_w;
        let zoom_y = usable.size.h as f64 / bounds_h;
        // Only says the usable area's *aspect ratio* is unchanged, not the area
        // itself: an output scale change, a proportional mode change, or a top
        // panel swapped for an equal-height bottom one all pass, and the camera
        // below absorbs the new `usable.loc`.
        if (zoom_x - zoom_y).abs() > 1e-6 * zoom_x.max(zoom_y) {
            return None;
        }
        // `viewport_bounds` came out of two `screen_to_canvas` calls, so
        // `bounds_w` is `(loc.x + w)/zoom + cam.x - (loc.x/zoom + cam.x)` — off
        // by ~1 ulp from `w/zoom` when the terms straddle a binade boundary. At
        // the overwhelmingly common zoom 1.0 that lands `zoom_x` at
        // `1.0 ± ~1e-15`, so a strict `> max_zoom` reject would restore for some
        // camera positions and center for others. Reject past the epsilon, then
        // clamp below, so the camera uses the zoom the animation lands on.
        if zoom_x > max_zoom + 1e-9 {
            return None;
        }
        // A fill made at native zoom never comes back a float step above it,
        // whatever `max` allows: the zoom worked out of the rect can land there.
        let zoom = if zoom_x <= NATIVE_ZOOM + NATIVE_ZOOM_NOISE {
            zoom_x.min(NATIVE_ZOOM)
        } else {
            zoom_x.min(max_zoom)
        };

        Some((
            Point::from((
                saved.viewport_bounds.x_low - usable.loc.x as f64 / zoom,
                saved.viewport_bounds.y_low - usable.loc.y as f64 / zoom,
            )),
            zoom,
        ))
    }
}
