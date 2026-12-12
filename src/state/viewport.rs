use std::time::Instant;

use smithay::output::Output;
use smithay::utils::{Logical, Point, Rectangle, Size};

use driftwm::canvas::{CanvasBounds, Chrome, inward, is_finite_point};
use driftwm::config::{CanvasSize, FocusPlacement};
use driftwm::stage::StageElement;

use super::{DriftWm, OutputState, StageWindow, output_logical_size, output_state};

impl DriftWm {
    // Per-output field accessors. Getters fall back to a sensible default
    // when no output exists; setters silently no-op. Hotplug/lid-close races
    // briefly leave the compositor with zero outputs — must not panic then.
    pub fn camera(&self) -> Point<f64, Logical> {
        self.active_output()
            .map(|o| output_state(&o).camera)
            .unwrap_or_default()
    }
    pub fn set_camera(&mut self, val: Point<f64, Logical>) {
        if let Some(o) = self.active_output() {
            self.set_camera_on(&o, val);
        }
    }

    /// Move `output`'s camera, honoring the fullscreen lock. Every per-output
    /// animation tick (momentum, edge-pan, zoom, camera) routes through here, so
    /// none can move a fullscreen output's camera.
    ///
    /// Interactive pan/zoom writers do not rely on this lock. `drift_pan_on`,
    /// the touch grab's zoom and the pinch both guard themselves, up front and
    /// per gesture — the pinch bails for its whole arm before either of its
    /// branches runs, so the `set_camera` / `set_zoom` its no-pinned-output
    /// fallback would reach are a dead backstop rather than the check doing the
    /// work. A gesture that *begins* while the output is already fullscreen exits
    /// it first, so the common case reaches no guard at all — but fullscreen
    /// landing mid-gesture inverts that ordering, which is what those local
    /// guards exist for. Do not read this lock as covering them.
    ///
    /// Invariant: a fullscreen window is parked at its output's camera-origin at
    /// zoom 1, so the camera must not move or it slides off (0,0) and re-exposes
    /// black to that output (and other cameras). (`enter_fullscreen` seeds the
    /// origin by writing output_state directly, bypassing this guard.)
    ///
    /// A non-finite camera, from a step that overflowed f64, is refused too:
    /// the camera stays where it was.
    pub fn set_camera_on(&mut self, output: &Output, val: Point<f64, Logical>) {
        if self.is_output_fullscreen(output) || !is_finite_point(val) {
            return;
        }
        output_state(output).camera = val;
    }
    pub fn zoom(&self) -> f64 {
        // 1.0 default (not 0.0) avoids divide-by-zero in `step / zoom` callers.
        self.active_output()
            .map(|o| output_state(&o).zoom)
            .unwrap_or(1.0)
    }
    pub fn set_zoom(&mut self, val: f64) {
        if let Some(o) = self.active_output() {
            self.set_zoom_on(&o, val);
        }
    }

    /// Zoom `output`, honoring the same fullscreen lock as
    /// [`Self::set_camera_on`]: the parked window fills its output at zoom 1,
    /// so any other zoom shrinks or crops it while the cull still hides
    /// everything behind. `enter_fullscreen` and the exit write output_state
    /// directly to seed and restore the park.
    pub fn set_zoom_on(&mut self, output: &Output, val: f64) {
        if self.is_output_fullscreen(output) {
            return;
        }
        output_state(output).zoom = val;
    }
    pub fn zoom_target(&self) -> Option<f64> {
        self.active_output()
            .and_then(|o| output_state(&o).zoom_target)
    }
    pub fn set_zoom_target(&mut self, val: Option<f64>) {
        if let Some(o) = self.active_output() {
            output_state(&o).zoom_target = val;
        }
    }
    /// Refuses a non-finite anchor, as [`Self::set_camera_target`] does.
    pub fn set_zoom_animation_anchor(
        &mut self,
        canvas: Point<f64, Logical>,
        screen: Point<f64, Logical>,
    ) {
        if !is_finite_point(canvas) || !is_finite_point(screen) {
            return;
        }
        if let Some(o) = self.active_output() {
            output_state(&o).zoom_animation_anchor =
                Some(super::ZoomAnimationAnchor { canvas, screen });
        }
    }
    pub fn overview_return(&self) -> Option<(Point<f64, Logical>, f64)> {
        self.active_output()
            .and_then(|o| output_state(&o).overview_return)
    }
    pub fn set_overview_return(&mut self, val: Option<(Point<f64, Logical>, f64)>) {
        if let Some(o) = self.active_output() {
            output_state(&o).overview_return = val;
        }
    }
    #[cfg(test)]
    pub fn camera_target(&self) -> Option<Point<f64, Logical>> {
        self.active_output()
            .and_then(|o| output_state(&o).camera_target)
    }
    /// A non-finite target is refused, so no flight starts toward it: one that
    /// never arrives would keep the view animating for good.
    pub fn set_camera_target(&mut self, val: Option<Point<f64, Logical>>) {
        if val.is_some_and(|target| !is_finite_point(target)) {
            return;
        }
        if let Some(o) = self.active_output() {
            output_state(&o).camera_target = val;
        }
    }
    pub fn last_scroll_pan(&self) -> Option<Instant> {
        self.active_output()
            .and_then(|o| output_state(&o).last_scroll_pan)
    }
    pub fn set_last_scroll_pan(&mut self, val: Option<Instant>) {
        if let Some(o) = self.active_output() {
            output_state(&o).last_scroll_pan = val;
        }
    }
    pub fn set_panning(&mut self, val: bool) {
        if let Some(o) = self.active_output() {
            output_state(&o).panning = val;
        }
    }

    /// Batch-access per-output state under a single mutex lock. Returns
    /// `None` (skipping `f`) when there's no active output — per-output state
    /// has no meaning then. Value-returning callers should provide a fallback
    /// (e.g. `unwrap_or(1.0)` for zoom).
    pub fn with_output_state<R>(&mut self, f: impl FnOnce(&mut OutputState) -> R) -> Option<R> {
        let output = self.active_output()?;
        let mut guard = output_state(&output);
        Some(f(&mut guard))
    }

    pub fn get_viewport_size(&self) -> Size<i32, Logical> {
        self.active_output()
            .map(|o| output_logical_size(&o))
            .unwrap_or((1, 1).into())
    }

    /// Viewport area minus layer-shell exclusive zones (panels, bars).
    pub fn get_usable_area(&self) -> Rectangle<i32, Logical> {
        self.active_output()
            .map(|o| self.usable_area_on(&o))
            .unwrap_or_else(|| Rectangle::new((0, 0).into(), (1, 1).into()))
    }

    /// `output`'s usable area (viewport minus layer-shell exclusive zones).
    pub fn usable_area_on(&self, output: &Output) -> Rectangle<i32, Logical> {
        smithay::desktop::layer_map_for_output(output).non_exclusive_zone()
    }

    /// Screen-space center of the usable area (= viewport center when no panels exist).
    pub fn usable_center_screen(&self) -> Point<f64, Logical> {
        self.active_output()
            .map(|o| self.usable_center_screen_on(&o))
            .unwrap_or_else(|| Point::from((0.5, 0.5)))
    }

    /// Screen-space center of `output`'s usable area (viewport minus panels).
    pub fn usable_center_screen_on(&self, output: &Output) -> Point<f64, Logical> {
        let usable = smithay::desktop::layer_map_for_output(output).non_exclusive_zone();
        Point::from((
            usable.loc.x as f64 + usable.size.w as f64 / 2.0,
            usable.loc.y as f64 + usable.size.h as f64 / 2.0,
        ))
    }

    /// The `focus_placement` in effect on `output`: its `[[outputs]]` override
    /// when it carries one, else the top-level key. An output with no entry at
    /// all inherits the global rather than forcing center.
    pub fn focus_placement_on(&self, output: &Output) -> FocusPlacement {
        self.config
            .output_config(&output.name())
            .and_then(|c| c.focus_placement)
            .unwrap_or(self.config.focus_placement)
    }

    /// Screen-space point on `output` where a centering navigation parks a
    /// window's visual frame center, per [`Self::focus_placement_on`]. `content`
    /// is the window's canvas-space content size and `zoom` the zoom the
    /// navigation lands at, so this is not a fixed screen point — it moves with
    /// both.
    pub fn align_point_on(
        &self,
        output: &Output,
        chrome: Chrome,
        content: Size<i32, Logical>,
        zoom: f64,
    ) -> Point<f64, Logical> {
        let frame = chrome.frame_size(content);
        let usable = self.usable_area_on(output);
        let center = Point::from((
            usable.loc.x as f64 + usable.size.w as f64 / 2.0,
            usable.loc.y as f64 + usable.size.h as f64 / 2.0,
        ));
        let (pull_x, pull_y) = self.focus_placement_on(output).pull();
        if (pull_x, pull_y) == (0, 0) {
            return center;
        }
        // The same canvas-px inset `fill_rect` applies to its bounds, scaled to
        // this zoom, so a placed window and a filled one share an edge at every
        // zoom. `frame` carries both borders and the inset subtracts one, so the
        // frame's outer edge lands at `outer_gap - border` from the usable edge
        // and the bar/content edge at `outer_gap` — the edge fill produces.
        let inset = self.config.outer_frame_inset(&output.name(), chrome.border) * zoom;
        let placed = [
            (pull_x, usable.loc.x, usable.size.w, frame.w, center.x),
            (pull_y, usable.loc.y, usable.size.h, frame.h, center.y),
        ]
        .map(|(pull, low, span, frame_extent, axis_center)| {
            let (low, span) = (low as f64, span as f64);
            let extent = frame_extent as f64 * zoom;
            // Edge-placing a frame that can't fit its two gutters only shoves one
            // side off screen; centering at least shows the middle.
            if extent + 2.0 * inset > span {
                return axis_center;
            }
            match pull {
                -1 => low + inset + extent / 2.0,
                1 => low + span - inset - extent / 2.0,
                _ => axis_center,
            }
        });
        Point::from((placed[0], placed[1]))
    }

    /// Arm a camera + zoom animation that holds `anchor_canvas` at
    /// `anchor_screen` on screen.
    ///
    /// `camera_target` is *derived* from the anchor pair rather than passed in.
    /// The zoom tick nulls `camera_target` every frame and lands the camera at
    /// `anchor.canvas - anchor.screen / zoom` (`viewport_animation.rs`), so the
    /// anchor is what actually arrives — a separately computed target that
    /// disagreed would be discarded without failing anything. Deriving it states
    /// the destination once.
    ///
    /// A flight toward a non-finite view never starts, and nothing is touched.
    pub(crate) fn set_camera_anchor(
        &mut self,
        output: &Output,
        anchor_canvas: Point<f64, Logical>,
        anchor_screen: Point<f64, Logical>,
        zoom: f64,
    ) {
        let target = Point::from((
            anchor_canvas.x - anchor_screen.x / zoom,
            anchor_canvas.y - anchor_screen.y / zoom,
        ));
        if ![anchor_canvas, anchor_screen, target]
            .into_iter()
            .all(is_finite_point)
        {
            return;
        }
        let mut os = crate::state::output_state(output);
        // Disarms a pending zoom-to-fit return, same as a pan: the fit view is
        // a camera position, not a mode that navigation exits.
        os.overview_return = None;
        os.momentum.stop();
        os.camera_target = Some(target);
        os.zoom_animation_anchor = Some(crate::state::ZoomAnimationAnchor {
            canvas: anchor_canvas,
            screen: anchor_screen,
        });
        os.zoom_target = Some(zoom);
    }

    /// The canvas's rect, if it has one: what hand-driven camera motion keeps
    /// the view's centre on, where the line and the void are drawn, and what
    /// `msg state` reports.
    pub(crate) fn canvas_bounds(&self) -> Option<CanvasBounds> {
        self.canvas_bounds_connecting(None)
    }

    /// [`Self::canvas_bounds`] with `connecting`, a monitor not in the registry
    /// yet, counted at that full logical size by the box round the windows.
    pub(crate) fn canvas_bounds_connecting(
        &self,
        connecting: Option<Size<i32, Logical>>,
    ) -> Option<CanvasBounds> {
        match self.config.canvas_size {
            CanvasSize::Fixed(rect) => Some(rect),
            CanvasSize::Windows => Some(self.windows_box(connecting)),
            CanvasSize::Infinite => None,
        }
    }

    /// [`Self::hand_camera_on`] for the active output; `want` with none.
    pub(crate) fn hand_camera(
        &self,
        from: (Point<f64, Logical>, f64),
        want: Point<f64, Logical>,
        zoom: f64,
    ) -> Point<f64, Logical> {
        match self.active_output() {
            Some(output) => self.hand_camera_on(&output, from, want, zoom),
            None => want,
        }
    }

    /// The camera at `zoom` a hand may move `output`'s view to, asked for as
    /// `want` from the view `from` (camera, zoom): the usable area's centre held
    /// on the canvas rect by the inward rule. `want` itself with no rect.
    pub(crate) fn hand_camera_on(
        &self,
        output: &Output,
        from: (Point<f64, Logical>, f64),
        want: Point<f64, Logical>,
        zoom: f64,
    ) -> Point<f64, Logical> {
        let Some(rect) = self.canvas_bounds() else {
            return want;
        };
        let u = self.usable_center_screen_on(output);
        let (cur, from_zoom) = from;
        let axis = |lo: f64, hi: f64, u: f64, cur: f64, want: f64| {
            let shift = u / zoom;
            // Re-expressed as the camera that keeps `from`'s centre at `zoom`:
            // compared as it is, a camera at another zoom reads as outside
            // whenever the view zooms out at a wall, and the rule lets each
            // event walk the centre out. Exactly `cur` when the zoom holds.
            let cur = cur + (u / from_zoom - shift);
            inward(lo - shift, hi - shift, cur, want)
        };
        Point::from((
            axis(rect.left, rect.right, u.x, cur.x, want.x),
            axis(rect.top, rect.bottom, u.y, cur.y, want.y),
        ))
    }

    /// The active output's camera and zoom once its camera/zoom flight lands
    /// — the live view when nothing is in flight. Momentum isn't a flight: it
    /// has no destination.
    pub(crate) fn landing_view(&self) -> (Point<f64, Logical>, f64) {
        match self.active_output() {
            Some(output) => self.landing_view_on(&output),
            None => (self.camera(), self.zoom()),
        }
    }

    /// As `landing_view`, for `output`.
    pub(crate) fn landing_view_on(&self, output: &Output) -> (Point<f64, Logical>, f64) {
        let os = output_state(output);
        let zoom = os.zoom_target.unwrap_or(os.zoom);
        // The zoom tick steers by the anchor and clears `camera_target`, so
        // while one is armed it alone says where the camera lands.
        let camera = match os.zoom_animation_anchor {
            Some(anchor) => driftwm::canvas::zoom_anchor_camera(anchor.canvas, anchor.screen, zoom),
            None => os.camera_target.unwrap_or(os.camera),
        };
        (camera, zoom)
    }

    pub fn viewport_center_canvas(&self) -> Point<f64, Logical> {
        let vc = self.usable_center_screen();
        let camera = self.camera();
        let zoom = self.zoom();
        Point::from((camera.x + vc.x / zoom, camera.y + vc.y / zoom))
    }

    /// True if at least `threshold` of the window's area is inside the active
    /// output's viewport.
    pub fn window_visible_at_least<W>(&self, window: &W, threshold: f64) -> bool
    where
        W: StageElement,
        StageWindow: PartialEq<W>,
    {
        self.active_output()
            .is_some_and(|o| self.window_visible_at_least_on(window, &o, threshold))
    }

    /// As `window_visible_at_least`, at `camera` and `zoom` instead of the
    /// active output's live view.
    pub fn window_visible_at_least_at<W>(
        &self,
        window: &W,
        camera: Point<f64, Logical>,
        zoom: f64,
        threshold: f64,
    ) -> bool
    where
        W: StageElement,
        StageWindow: PartialEq<W>,
    {
        let Some(loc) = self.stage.position_of(window) else {
            return false;
        };
        driftwm::canvas::visible_fraction(
            loc,
            StageElement::size(window),
            camera,
            self.get_viewport_size(),
            zoom,
        ) >= threshold
    }

    /// As `window_visible_at_least`, but against `output`'s viewport instead
    /// of the active one.
    pub fn window_visible_at_least_on<W>(&self, window: &W, output: &Output, threshold: f64) -> bool
    where
        W: StageElement,
        StageWindow: PartialEq<W>,
    {
        let Some(loc) = self.stage.position_of(window) else {
            return false;
        };
        let os = output_state(output);
        driftwm::canvas::visible_fraction(
            loc,
            StageElement::size(window),
            os.camera,
            output_logical_size(output),
            os.zoom,
        ) >= threshold
    }
}
