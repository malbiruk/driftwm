//! What is under a point: the z-order walks over layer surfaces, screen-pinned
//! windows, canvas windows with their compositor chrome, and suspended
//! stand-ins. Read-only queries — callers build their own decision on top.

use smithay::desktop::space::SpaceElement;
use smithay::desktop::{Window, WindowSurfaceType};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, Size};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;

use std::rc::Rc;

use crate::decorations::{DecorationHit, DecorationKey};
use crate::state::{DriftWm, FocusTarget, PickTarget, StageWindow, SuspendedWindow};
use driftwm::canvas::{CanvasLoc, CanvasPos, ScreenPos, screen_space_focus_loc};
use driftwm::window_ext::WindowExt;

/// What a decoration hit-test landed on: a live client window, or a suspended
/// window (routed through the same decoration channel — see the suspended hit
/// contract).
#[derive(Clone)]
pub(crate) enum DecoTarget {
    Client(Window),
    Suspended(Rc<SuspendedWindow>),
}

/// Which band of an element `topmost_under` landed on: its client surface tree,
/// or the compositor-drawn chrome around it.
#[derive(Clone, Copy)]
pub(crate) enum HitKind {
    Content,
    Decoration(DecorationHit),
}

/// What the screen-space pinned chrome walk found. The answer an `Option` can't
/// give is `Covered`: a pinned window owns the point but its chrome doesn't, so
/// the caller has to stop rather than fall through to the canvas walk — that
/// walk skips pins and would answer for a window drawn *behind* this one.
#[derive(Debug)]
pub(crate) enum PinnedChrome {
    Hit(Window, DecorationHit),
    /// A pinned window's own content or popup takes the point, which is also
    /// what keeps the walk from reaching a lower pin's margin under it.
    Covered,
    /// No pin reaches here — the canvas walk owns this point.
    Miss,
}

impl DriftWm {
    /// Whether any suspended stand-in is on the stage — gates the per-motion
    /// `decoration_under` scans so a canvas with no stand-ins pays nothing.
    fn any_suspended(&self) -> bool {
        self.stage.windows().any(|w| w.suspended().is_some())
    }

    /// Whether an opaque suspended stand-in is the topmost element at `canvas_pos` —
    /// a client beneath must not receive enter/hover. Shared by the real-motion
    /// and deferred-resync paths so the two occlusion checks can't drift.
    pub(crate) fn suspended_occludes(
        &self,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> bool {
        self.any_suspended()
            && matches!(
                self.decoration_under(canvas_pos),
                Some((DecoTarget::Suspended(_), _))
            )
    }

    /// True when `surface`'s window is fullscreen on an output *other* than the
    /// active one. Cameras overlap on the canvas, so the active output's
    /// canvas-space hit-tests must ignore such a window — it is visible only on
    /// its own output (mirrors the render isolation in `window_render_transform`).
    fn fullscreen_on_other_output(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        active: &Option<smithay::output::Output>,
    ) -> bool {
        self.find_fullscreen_output_for_surface(surface)
            .is_some_and(|fs| active.as_ref() != Some(&fs))
    }

    /// Stage-side `Space::element_under` (bbox filter, render_location, input
    /// region), minus the windows `skip` rejects. Occlusion-aware: an opaque
    /// suspended stand-in above a client terminates the scan, so no client is
    /// ever reached through a stand-in's frame. Callers that want the stand-in
    /// itself (raise, center) consult `decoration_under` explicitly.
    ///
    /// Pinned windows are skipped, like every other canvas-space walk: they
    /// render at a fixed screen position at scale 1, so their stage rect is a
    /// phantom that spans `zoom` times the screen extent they really occupy and
    /// sits wherever the last camera move left it. Callers that need pinned
    /// coverage pair this with `pinned_window_under` / `pinned_element_under`.
    /// A window awaiting a deferred adopt is skipped for the same reason its
    /// render is: nothing is drawn at its rect, so nothing may be hit there.
    fn element_under_skipping(
        &self,
        point: Point<f64, Logical>,
        mut skip: impl FnMut(&Window) -> bool,
    ) -> Option<(&Window, Point<f64, Logical>)> {
        let zoom = self.zoom();
        for entry in self.stage.entries().rev() {
            match entry.window {
                StageWindow::Suspended(_) => {
                    if self
                        .suspended_decoration_hit(entry.window, entry.position, point, zoom)
                        .is_some()
                    {
                        return None;
                    }
                }
                StageWindow::Client(w) => {
                    if skip(w) {
                        continue;
                    }
                    if entry.pinned || self.hidden_by_deferred_adopt(w) {
                        continue;
                    }
                    let render_location = entry.position.to_f64() - w.geometry().loc.to_f64();
                    let mut bbox = w.bbox_with_popups().to_f64();
                    bbox.loc += render_location;
                    if bbox.contains(point) && w.is_in_input_region(&(point - render_location)) {
                        return Some((w, render_location));
                    }
                }
            }
        }
        None
    }

    /// Isolation-aware hit-test: skips a window fullscreen on an output other
    /// than the pointer's (see `fullscreen_on_other_output`). Every canvas-space
    /// pointer path must use this, or an off-output fullscreen window leaks into
    /// focus / grab / binding-context lookups on the other monitor.
    pub(crate) fn element_under(
        &self,
        point: Point<f64, Logical>,
    ) -> Option<(&Window, Point<f64, Logical>)> {
        let active = self.active_output();
        self.element_under_skipping(point, |w| {
            w.wl_surface()
                .is_some_and(|s| self.fullscreen_on_other_output(&s, &active))
        })
    }

    /// Hit-test without the off-output-fullscreen skip, for paths whose point
    /// is not anchored to the pointer's active output (touch: the finger may be
    /// on the very output the skip would key against).
    pub(crate) fn element_under_raw(
        &self,
        point: Point<f64, Logical>,
    ) -> Option<(&Window, Point<f64, Logical>)> {
        self.element_under_skipping(point, |_| false)
    }

    /// Topmost element under `pos`, counting a window's compositor-drawn chrome
    /// as part of that window. One z-order pass: per element, content first,
    /// then that element's own chrome, then descend — exhausting every
    /// window's content before checking any window's chrome would let a lower
    /// window's content win over a higher window's title bar.
    ///
    /// `accept` filters bands: a rejected offer falls through to the next one in
    /// order (this window's chrome, then the element below), which is what keeps
    /// the within-window ordering meaningful. An opaque stand-in is the one
    /// exception — a rejection there ends the walk rather than reaching a client
    /// through the stand-in's frame.
    pub(crate) fn topmost_under(
        &self,
        pos: Point<f64, Logical>,
        mut accept: impl FnMut(&StageWindow, HitKind) -> bool,
    ) -> Option<(StageWindow, HitKind)> {
        let active = self.active_output();
        let zoom = self.zoom();

        for entry in self.stage.entries().rev() {
            let element = entry.window;
            match element {
                StageWindow::Suspended(_) => {
                    let Some(hit) = self
                        .pick_band_hit(element, entry.position.to_f64(), pos, zoom)
                        .or_else(|| {
                            self.suspended_decoration_hit(element, entry.position, pos, zoom)
                                .map(HitKind::Decoration)
                        })
                    else {
                        continue;
                    };
                    if accept(element, hit) {
                        return Some((element.clone(), hit));
                    }
                    return None;
                }
                StageWindow::Client(w) => {
                    let Some(wl_surface) = w.wl_surface() else {
                        continue;
                    };
                    let loc = entry.position.to_f64();
                    // Pinned windows hit-test in screen space, an off-output
                    // fullscreen window isn't visible here, and one awaiting a
                    // deferred adopt is not drawn at all. All three are skips,
                    // not stops: whatever is genuinely rendered under `pos` on
                    // this output must stay reachable.
                    if entry.pinned
                        || self.fullscreen_on_other_output(&wl_surface, &active)
                        || self.root_hidden_by_deferred_adopt(&wl_surface)
                    {
                        continue;
                    }
                    let render_location = loc - w.geometry().loc.to_f64();

                    if let Some(hit) = self.pick_band_hit(element, loc, pos, zoom)
                        && accept(element, hit)
                    {
                        return Some((element.clone(), hit));
                    }

                    // Content before chrome, matching `surface_under`. A CSD
                    // window's shadow surface overlaps its own compositor resize
                    // margin and such clients usually declare no input region,
                    // so the shadow reads as content — chrome-first would report
                    // a resize band there and, for filters that reject one, push
                    // the hit to whatever lies underneath.
                    //
                    // Inlined rather than `window_bbox_with_popups` so the
                    // position the walk already carries serves the whole
                    // window — this walk runs on every pointer motion.
                    let mut bbox = w.bbox_with_popups().to_f64();
                    bbox.loc += render_location;
                    if bbox.contains(pos)
                        && w.is_in_input_region(&(pos - render_location))
                        && accept(element, HitKind::Content)
                    {
                        return Some((element.clone(), HitKind::Content));
                    }

                    if let Some(hit) = self.decoration_hit_for(element, loc, pos, zoom) {
                        let hit = HitKind::Decoration(hit);
                        if accept(element, hit) {
                            return Some((element.clone(), hit));
                        }
                    }
                }
            }
        }
        None
    }

    /// `topmost_under` narrowed to a client window. A stand-in on top yields
    /// `None` — it is opaque, so nothing below it is a valid target.
    pub(crate) fn topmost_client_under(&self, pos: Point<f64, Logical>) -> Option<Window> {
        match self.topmost_under(pos, |_, _| true)? {
            (StageWindow::Client(w), _) => Some(w),
            (StageWindow::Suspended(_), _) => None,
        }
    }

    /// The pick target under a canvas position, with the edge of its resize
    /// band when the point is on one: a suspended stand-in occluding the point,
    /// or a non-widget canvas window taken as one uniform target — its
    /// content, its SSD title bar and close button all count, and the band
    /// inside its frame (`resize_band_at`) is reported as its edge. Shared by
    /// `try_pick_button`, the hover affordance and the scroll fallback so they
    /// agree on what a click below the threshold hits. Pinned, fullscreen and
    /// widget windows are excluded (the walk skips pins and off-output
    /// fullscreen;
    /// `is_canvas_window` rejects the rest, including the movable widget
    /// `draggable_element_under` offers to gestures), so a widget stays
    /// interactive below the threshold.
    pub(crate) fn pick_target_under(
        &self,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(PickTarget, Option<ResizeEdge>)> {
        let (element, hit) = self.topmost_under(canvas_pos, |_, _| true)?;
        if !self.is_canvas_window(&element) {
            return None;
        }
        // Below the threshold a pick target has no outer ring, so its only
        // band is the inward one, always a `ResizeBorder`.
        let edge = match hit {
            HitKind::Decoration(DecorationHit::ResizeBorder(edge)) => Some(edge),
            _ => None,
        };
        let target = match element {
            StageWindow::Suspended(s) => PickTarget::Suspended(s.id),
            StageWindow::Client(w) => PickTarget::Client(w),
        };
        Some((target, edge))
    }

    /// The stage element a move or resize gesture at `canvas_pos` may drag — a
    /// client window, a `widget = "movable"` one included, or a suspended
    /// stand-in. Shared by the trackpad and touch paths of both. Screen-pinned
    /// windows are *not* resolved here; they hit-test in screen space and each
    /// caller checks `pinned_owner_under` first.
    ///
    /// Pinned is a *skip* inside the walk — a pinned window's stale canvas rect
    /// never masks what is really rendered beneath it. An immovable widget
    /// (`widget = true`, not `"movable"`) and fullscreen are *stops* via
    /// the movable-window gate: either one on top makes the gesture find nothing
    /// rather than reaching through to the window underneath.
    pub(crate) fn draggable_element_under(
        &self,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<StageWindow> {
        let (element, _) = self.topmost_under(canvas_pos, |_, _| true)?;
        self.is_movable_window(&element).then_some(element)
    }

    /// The screen-pinned window whose content — popups and subsurfaces
    /// included — is under an output-relative screen position. Chrome gives no
    /// pointer focus, so a pin's title bar and resize margin answer `None` here;
    /// `pinned_owner_under` covers them.
    pub(crate) fn pinned_element_under(&self, screen_pos: Point<f64, Logical>) -> Option<Window> {
        let (target, _) = self.pinned_window_under(screen_pos, screen_pos)?;
        self.window_for_surface_root(&target.0)
    }

    /// The screen-pinned window that owns an output-relative screen position:
    /// its content, chrome, drawn border or resize band. For paths that act on
    /// the window itself: a `None` over chrome would fall to the canvas walk,
    /// which skips pins and reaches the window drawn behind.
    pub(crate) fn pinned_owner_under(&self, screen_pos: Point<f64, Logical>) -> Option<Window> {
        self.pinned_topmost_under(screen_pos, |_| true)
    }

    /// `topmost_under` for screen-pinned windows, at an output-relative screen
    /// position. Per pin, content first — its whole surface tree, popups and
    /// subsurfaces included — then its chrome, drawn border and resize band. A
    /// band `accept` rejects falls through to the pins below.
    pub(super) fn pinned_topmost_under(
        &self,
        screen_pos: Point<f64, Logical>,
        mut accept: impl FnMut(HitKind) -> bool,
    ) -> Option<Window> {
        let output_name = self.pinned_hit_output()?;
        for element in self.stage.windows().rev() {
            let Some(window) = element.client() else {
                continue;
            };
            let Some(p) = self.stage.pin_of(window) else {
                continue;
            };
            if p.output != output_name {
                continue;
            }
            let surface_origin = p.screen_pos - window.geometry().loc;
            let hit = if window
                .surface_under(screen_pos - surface_origin.to_f64(), WindowSurfaceType::ALL)
                .is_some()
            {
                Some(HitKind::Content)
            } else {
                self.decoration_hit_for(element, p.screen_pos.to_f64(), screen_pos, 1.0)
                    .map(HitKind::Decoration)
            };
            if let Some(hit) = hit
                && accept(hit)
            {
                return Some(window.clone());
            }
        }
        None
    }

    /// Find the Wayland surface and local coordinates under the given canvas position.
    /// This is the foundation for all hit-testing — focus, gestures, resize grabs.
    /// Also checks SSD decoration areas (title bar, resize borders), interleaved
    /// with window content in z-order so a higher window's content takes priority
    /// over a lower window's decorations.
    pub fn surface_under(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
        widget_filter: Option<bool>,
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        let bar_height = self.config.decorations.title_bar_height;
        let active_output = self.active_output();
        let zoom = self.zoom();

        for entry in self.stage.entries().rev() {
            let Some(window) = entry.window.client() else {
                continue;
            };
            let Some(wl_surface) = window.wl_surface() else {
                continue;
            };
            // Pinned windows live in screen space — hit-tested by
            // `pinned_window_under`, never by the canvas-space path.
            if entry.pinned {
                continue;
            }
            // A window fullscreen on a different output isn't visible here; on
            // its own output the path below still hit-tests it.
            if self.fullscreen_on_other_output(&wl_surface, &active_output) {
                continue;
            }
            // Nothing is drawn for a window awaiting a deferred adopt, so the
            // pointer over its rect belongs to whatever is drawn beneath it.
            if self.root_hidden_by_deferred_adopt(&wl_surface) {
                continue;
            }
            let rule = driftwm::config::applied_rule(&wl_surface);
            if let Some(want_widget) = widget_filter {
                let is_widget = rule.as_ref().is_some_and(|r| r.is_widget());
                if is_widget != want_widget {
                    continue;
                }
            }

            let loc = entry.position.to_f64();

            // element_location returns the geometry origin, but surface_under
            // expects coords relative to the surface origin (which includes
            // client-side shadows/margins). The offset is geometry().loc.
            let geom_offset = window.geometry().loc;
            let surface_origin = loc - geom_offset.to_f64();

            // Check window content first (higher priority than decorations)
            if let Some((surface, surface_loc)) =
                window.surface_under(pos - surface_origin, WindowSurfaceType::ALL)
            {
                return Some((FocusTarget(surface), surface_loc.to_f64() + surface_origin));
            }

            // Then check decoration areas for this window. These are compositor chrome
            // (not client surface content), so hitting them terminates the z-order
            // walk (occluding anything beneath) while yielding no client pointer focus.
            let width = window.geometry().size.w;
            if self
                .decorations
                .contains_key(&DecorationKey::Surface(wl_surface.id()))
                && (crate::decorations::close_button_contains(pos, loc, width, bar_height)
                    || crate::decorations::title_bar_contains(pos, loc, width, bar_height))
            {
                return None;
            }
            if self.resize_band_at(entry.window, loc, pos, zoom).is_some() {
                return None;
            }
        }
        None
    }

    /// The output pinned-window hit-tests run against, or `None` when nothing
    /// pinned can be hit: no pin exists, no output is active, or a fullscreen
    /// window covers the pins on it (like the top layer).
    fn pinned_hit_output(&self) -> Option<String> {
        self.pinned_hit_output_on(&self.active_output()?)
    }

    fn pinned_hit_output_on(&self, output: &smithay::output::Output) -> Option<String> {
        if !self.stage.has_pinned() || self.is_output_fullscreen(output) {
            return None;
        }
        Some(output.name())
    }

    /// Find the pinned window content under a screen-space pointer position;
    /// its chrome answers `None` and stops the walk. Pinned windows render at
    /// scale 1.0 at their fixed `screen_pos`, so hit-testing is done entirely in
    /// output-relative screen coords. The returned focus location is
    /// canvas-adjusted exactly like `layer_surface_under` so smithay's
    /// `pointer_canvas − focus_loc` yields correct surface-local coordinates.
    /// Only windows on the active output are considered — the pointer is always
    /// on the active output, and `screen_pos` is relative to it.
    pub(crate) fn pinned_window_under(
        &self,
        screen_pos: Point<f64, smithay::utils::Logical>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        let output_name = self.pinned_hit_output()?;
        let bar_height = self.config.decorations.title_bar_height;

        for element in self.stage.windows().rev() {
            let Some(window) = element.client() else {
                continue;
            };
            let Some(wl_surface) = window.wl_surface() else {
                continue;
            };
            let Some(p) = self.stage.pin_of(window) else {
                continue;
            };
            if p.output != output_name {
                continue;
            }
            // Surface-tree (buffer) origin in output-relative screen coords.
            let surface_origin = p.screen_pos - window.geometry().loc;

            if let Some((surface, surface_loc)) =
                window.surface_under(screen_pos - surface_origin.to_f64(), WindowSurfaceType::ALL)
            {
                let screen_loc = (surface_loc + surface_origin).to_f64();
                let adjusted = screen_space_focus_loc(
                    ScreenPos(screen_loc),
                    CanvasPos(canvas_pos),
                    ScreenPos(screen_pos),
                );
                return Some((FocusTarget(surface), adjusted));
            }

            let width = window.geometry().size.w;
            let origin = p.screen_pos.to_f64();
            if self
                .decorations
                .contains_key(&DecorationKey::Surface(wl_surface.id()))
                && (crate::decorations::close_button_contains(
                    screen_pos, origin, width, bar_height,
                ) || crate::decorations::title_bar_contains(
                    screen_pos, origin, width, bar_height,
                ))
            {
                return None;
            }
            if self
                .resize_band_at(element, origin, screen_pos, 1.0)
                .is_some()
            {
                return None;
            }
        }
        None
    }

    /// Screen-space SSD-decoration hit-test for pinned windows (mirror of
    /// `decoration_under`). `screen_pos` is output-relative. Used by the button
    /// dispatch and the cursor update so pinned windows' title bar / close
    /// button / resize borders behave like canvas windows'. See
    /// [`PinnedChrome`] for what `Covered` vs `Miss` means to the caller.
    pub(crate) fn pinned_decoration_under(
        &self,
        screen_pos: Point<f64, smithay::utils::Logical>,
    ) -> PinnedChrome {
        match self.active_output() {
            Some(output) => self.pinned_decoration_under_on(&output, screen_pos),
            None => PinnedChrome::Miss,
        }
    }

    /// As [`Self::pinned_decoration_under`], with `screen_pos` relative to
    /// `output` rather than the active output.
    pub(crate) fn pinned_decoration_under_on(
        &self,
        output: &smithay::output::Output,
        screen_pos: Point<f64, smithay::utils::Logical>,
    ) -> PinnedChrome {
        use crate::decorations::DecorationHit;
        let Some(output_name) = self.pinned_hit_output_on(output) else {
            return PinnedChrome::Miss;
        };
        let bar_height = self.config.decorations.title_bar_height;

        for element in self.stage.windows().rev() {
            let Some(window) = element.client() else {
                continue;
            };
            let Some(wl_surface) = window.wl_surface() else {
                continue;
            };
            let Some(p) = self.stage.pin_of(window) else {
                continue;
            };
            if p.output != output_name {
                continue;
            }
            let loc = p.screen_pos.to_f64();
            let surface_origin = loc - window.geometry().loc.to_f64();
            let local = screen_pos - surface_origin;

            // Popups render above this window's own chrome — same pre-check,
            // and the same reason for skipping the toplevel tree, as
            // `decoration_under`.
            if window
                .surface_under(
                    local,
                    WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE,
                )
                .is_some()
            {
                return PinnedChrome::Covered;
            }

            let width = window.geometry().size.w;
            if self
                .decorations
                .contains_key(&DecorationKey::Surface(wl_surface.id()))
            {
                if crate::decorations::close_button_contains(screen_pos, loc, width, bar_height) {
                    return PinnedChrome::Hit(window.clone(), DecorationHit::CloseButton);
                }
                if crate::decorations::title_bar_contains(screen_pos, loc, width, bar_height) {
                    return PinnedChrome::Hit(window.clone(), DecorationHit::TitleBar);
                }
            }
            if let Some(hit) = self.resize_band_at(element, loc, screen_pos, 1.0) {
                return PinnedChrome::Hit(window.clone(), hit);
            }

            // Content occludes a lower window's decoration margin. Toplevel-only:
            // the popup trees were already walked above.
            if window
                .surface_under(
                    local,
                    WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
                )
                .is_some()
            {
                return PinnedChrome::Covered;
            }
        }
        PinnedChrome::Miss
    }

    /// Check if a canvas position hits a decoration area (SSD chrome, the
    /// drawn border and resize band round a window, or a suspended window's
    /// whole frame).
    /// Scans clients and suspended windows interleaved by z-order so a higher
    /// element's opaque extent occludes a lower one's chrome.
    pub(crate) fn decoration_under(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(DecoTarget, DecorationHit)> {
        let active = self.active_output();
        let zoom = self.zoom();

        // Iterate in z-order (topmost first, matching stage.entries().rev())
        for entry in self.stage.entries().rev() {
            let window = match entry.window {
                StageWindow::Suspended(s) => {
                    if let Some(hit) =
                        self.suspended_decoration_hit(entry.window, entry.position, pos, zoom)
                    {
                        return Some((DecoTarget::Suspended(s.clone()), hit));
                    }
                    // Outside this suspended window's frame — a lower element
                    // may still be hit.
                    continue;
                }
                StageWindow::Client(w) => w,
            };
            let Some(wl_surface) = window.wl_surface() else {
                continue;
            };
            // Pinned windows are screen-space; canvas-space decoration hit-test
            // doesn't apply (their SSD is handled via pinned_window_under).
            if entry.pinned {
                continue;
            }
            // An off-output fullscreen window isn't visible here — and skipping
            // it also prevents its surface from short-circuiting the loop below
            // (the occlusion `return None`) over a window beneath it on this output.
            if self.fullscreen_on_other_output(&wl_surface, &active) {
                continue;
            }
            // Same shape for a window awaiting a deferred adopt: its chrome is
            // not drawn, so it must neither answer for a click nor occlude the
            // window that really is under one.
            if self.root_hidden_by_deferred_adopt(&wl_surface) {
                continue;
            }
            let loc = entry.position.to_f64();
            let surface_origin = loc - window.geometry().loc.to_f64();
            let local = pos - surface_origin;

            // A popup renders above this window's own chrome (the render pass
            // pushes popup elements ahead of the title bar), so a point inside
            // one is never a chrome hit. POPUP|SUBSURFACE walks the popup trees
            // without entering the toplevel's, which has to stay *behind* the
            // bands: a CSD client's shadow overlaps its own resize margin and
            // usually declares no input region, so counting it here would
            // swallow the whole ring. Which also means a menu drawn as a plain
            // subsurface instead of a popup still reports chrome — nothing
            // tells it apart from that shadow.
            if window
                .surface_under(
                    local,
                    WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE,
                )
                .is_some()
            {
                return None;
            }

            if let Some(hit) = self.decoration_hit_for(entry.window, loc, pos, zoom) {
                return Some((DecoTarget::Client(window.clone()), hit));
            }

            // If this window's client surface covers pos, stop: a higher window's
            // content occludes any lower window's decoration margin (mirrors
            // surface_under's z-order semantics so cursor and click agree).
            // Toplevel-only — the popup trees were walked above.
            if window
                .surface_under(
                    local,
                    WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
                )
                .is_some()
            {
                return None;
            }
        }
        None
    }

    /// Which chrome band of `element` covers `pos`, given its position — SSD
    /// title bar / close button, or its drawn border or resize band. The
    /// caller owns the z-order walk, the pinned / off-output-fullscreen skips,
    /// and the occlusion stop. `loc` is passed in because
    /// `Stage::position_of` is a linear scan and every caller already holds
    /// it; `zoom` is as for `resize_band_at`.
    fn decoration_hit_for(
        &self,
        element: &StageWindow,
        loc: Point<f64, Logical>,
        pos: Point<f64, Logical>,
        zoom: f64,
    ) -> Option<DecorationHit> {
        let wl_surface = element.wl_surface()?;

        if self
            .decorations
            .contains_key(&DecorationKey::Surface(wl_surface.id()))
        {
            let bar_height = self.config.decorations.title_bar_height;
            let width = element.geometry().size.w;
            if crate::decorations::close_button_contains(pos, loc, width, bar_height) {
                return Some(DecorationHit::CloseButton);
            }
            if crate::decorations::title_bar_contains(pos, loc, width, bar_height) {
                return Some(DecorationHit::TitleBar);
            }
        }
        self.resize_band_at(element, loc, pos, zoom)
    }

    /// Below the threshold a pick target's band lies inside its frame, so the
    /// pick offers it ahead of the content and chrome it covers. Touch and the
    /// chrome walks keep the chrome first: a finger cannot drag a band.
    fn pick_band_hit(
        &self,
        element: &StageWindow,
        loc: Point<f64, Logical>,
        pos: Point<f64, Logical>,
        zoom: f64,
    ) -> Option<HitKind> {
        if !(self.config.resize_on_border && self.pick_mode_at(zoom)) || element.is_widget() {
            return None;
        }
        self.resize_band_at(element, loc, pos, zoom)
            .map(HitKind::Decoration)
    }

    /// What `pos` hits of `element`'s resize band, `element` at `loc`: the one
    /// answer hover, the cursor, the press, touch and the binding context
    /// share. Membership asks whether there is one, the decoration channels
    /// what it is.
    ///
    /// Outside the frame (the content plus the title bar we draw) the band is
    /// a ring as wide as the border drawn there (`element_border_width`), and
    /// with `resize_on_border` on at least `RESIZE_BORDER_WIDTH` screen px at
    /// every zoom, `zoom` being that of the output `pos` was resolved on; a
    /// pin's walks are in screen space already, so they pass 1. The drawn
    /// border is `Border`, the invisible rest `ResizeBorder`, so with the
    /// option off and the default `border_width = 0` a window has no ring and
    /// beside it lies whatever is drawn there. A client that drops its own
    /// edge handles on our Tiled hint still gets one outside, and one that
    /// kept them owns the inside. A neighbour may take part of it
    /// (`neighbour_takes`). Below `zoom_interact_min` a pick target's content
    /// takes no input, so its band lies inside its frame instead and nothing
    /// outside the frame is its own; that inward band exists only to resize,
    /// so the option off removes it.
    fn resize_band_at(
        &self,
        element: &StageWindow,
        loc: Point<f64, Logical>,
        pos: Point<f64, Logical>,
        zoom: f64,
    ) -> Option<DecorationHit> {
        let (size, bar) = self.band_frame(element);
        let band = f64::from(driftwm::config::DecorationConfig::RESIZE_BORDER_WIDTH) / zoom;
        let pick = self.pick_mode_at(zoom);
        // The geometry leads, against a reach no element's ring exceeds, so the
        // rule lookups and the scans run only for a point that may be in one:
        // the walks that call this visit every element on every pointer motion.
        let reach = self.ring_width(band, f64::from(self.widest_border));
        if let Some(edge) = crate::decorations::resize_edge_at(pos, loc, size, bar, reach) {
            if pick && !element.is_widget() {
                return None;
            }
            let border = self.drawn_border(element);
            let ring = self.ring_width(band, border);
            crate::decorations::resize_edge_at(pos, loc, size, bar, ring)?;
            let on_border =
                crate::decorations::resize_edge_at(pos, loc, size, bar, border).is_some();
            let hit = if on_border {
                DecorationHit::Border(self.config.resize_on_border.then_some(edge))
            } else {
                DecorationHit::ResizeBorder(edge)
            };
            return (self.has_resize_band(element, size)
                && !self.neighbour_takes(element, loc, pos, pick, band, on_border))
            .then_some(hit);
        }
        let edge = (pick && self.config.resize_on_border)
            .then(|| crate::decorations::inner_resize_edge_at(pos, loc, size, bar, band))
            .flatten()?;
        (!element.is_widget() && self.has_resize_band(element, size))
            .then_some(DecorationHit::ResizeBorder(edge))
    }

    /// How far beyond its frame a ring whose drawn border is `border` wide
    /// reaches: the border, and with `resize_on_border` on at least the
    /// invisible `band`. `resize_band_at` and `ring_holds` measure every ring
    /// with this through the same half-open `resize_edge_at`, so whether a
    /// neighbour may take a point agrees with whether its own ring holds it,
    /// edge points included.
    fn ring_width(&self, band: f64, border: f64) -> f64 {
        if self.config.resize_on_border {
            band.max(border)
        } else {
            border
        }
    }

    /// Whether `pos` lies in the ring of `element` at `loc`, as
    /// `resize_band_at` measures it.
    fn ring_holds(
        &self,
        element: &StageWindow,
        loc: Point<f64, Logical>,
        pos: Point<f64, Logical>,
        band: f64,
    ) -> bool {
        let (size, bar) = self.band_frame(element);
        let ring = self.ring_width(band, self.drawn_border(element));
        crate::decorations::resize_edge_at(pos, loc, size, bar, ring).is_some()
    }

    /// Whether `pos` lies on the border drawn round `element` at `loc` and
    /// that border is `element`'s own, as `resize_band_at` counts it. With no
    /// border in any config loaded it is false without a rule lookup.
    fn border_holds(
        &self,
        element: &StageWindow,
        loc: Point<f64, Logical>,
        pos: Point<f64, Logical>,
        pick: bool,
    ) -> bool {
        if self.widest_border == 0 {
            return false;
        }
        let (size, bar) = self.band_frame(element);
        let widest = f64::from(self.widest_border);
        crate::decorations::resize_edge_at(pos, loc, size, bar, widest).is_some()
            && crate::decorations::resize_edge_at(pos, loc, size, bar, self.drawn_border(element))
                .is_some()
            && self.has_resize_band(element, size)
            && !(pick && !element.is_widget())
    }

    /// The width of the border drawn round `element`. With no border in any
    /// config loaded it is 0 without a rule lookup.
    fn drawn_border(&self, element: &StageWindow) -> f64 {
        if self.widest_border == 0 {
            0.0
        } else {
            f64::from(self.element_border_width(element))
        }
    }

    /// `element`'s content size, and the height of the title bar we draw over
    /// it: every stand-in draws one, a client only in our frame.
    fn band_frame(&self, element: &StageWindow) -> (Size<i32, Logical>, i32) {
        let bar = self.config.decorations.title_bar_height;
        match element {
            StageWindow::Suspended(s) => (s.size.get(), bar),
            StageWindow::Client(w) => (
                w.geometry().size,
                if self.in_our_frame(w) { bar } else { 0 },
            ),
        }
    }

    fn in_our_frame(&self, window: &Window) -> bool {
        window.wl_surface().is_some_and(|s| {
            self.decorations
                .contains_key(&DecorationKey::Surface(s.id()))
        })
    }

    /// Whether `element`, its content `size`, has a resize band at all: not
    /// while its frame is empty (a window before its first buffer), nor as an
    /// immovable widget, which no hand resizes; otherwise every stand-in and
    /// every window in our frame does, a client-drawn one unless fullscreen.
    /// Without one, a border drawn round it is not its own either.
    fn has_resize_band(&self, element: &StageWindow, size: Size<i32, Logical>) -> bool {
        if size.is_empty() {
            return false;
        }
        match element {
            StageWindow::Suspended(_) => true,
            StageWindow::Client(w) => {
                !w.widget_is_immovable() && (self.in_our_frame(w) || !self.is_window_fullscreen(w))
            }
        }
    }

    /// Whether another element takes `pos` out of `owner`'s outer ring. Only
    /// one beside `owner` can, their frames not overlapping (one stacked on it
    /// keeps the z-order answer).
    ///
    /// On `owner`'s drawn border (`on_border`) what decides is what is drawn
    /// there: a neighbour takes the point only if it is painted above `owner`
    /// and its frame or its own drawn border covers `pos`, so no invisible
    /// band ever takes a border. Painted above is the renderer's order:
    /// widgets under every other element, the stage order within each class.
    ///
    /// On `owner`'s invisible band a neighbour takes the point when its frame
    /// or its own drawn border covers `pos`, or when it has an outer band of
    /// its own and its frame is nearer `pos`, an exact tie going to the higher
    /// of the two in the stage, unless a frame beside it covers `pos`: it
    /// takes only a point its own ring holds. So a band never covers a
    /// neighbour's frame or border, and a point in a shared gap goes to the
    /// border painted on top or else the nearest frame whose ring reaches it:
    /// no point has two owners. A pin lives in screen space and has no
    /// neighbours on the canvas. `band` is the invisible band's width, as in
    /// `resize_band_at`.
    fn neighbour_takes(
        &self,
        owner: &StageWindow,
        loc: Point<f64, Logical>,
        pos: Point<f64, Logical>,
        pick: bool,
        band: f64,
        on_border: bool,
    ) -> bool {
        if self.stage.is_pinned(owner) {
            return false;
        }
        let (size, bar) = self.band_frame(owner);
        let frame = crate::decorations::frame_rect(loc, size, bar);
        let distance = crate::decorations::frame_distance(frame, pos);
        // What is drawn on this canvas besides the owner, each marked whether
        // it lies above the owner (`entries` runs bottom to top).
        let mut above_owner = false;
        let mut others = Vec::new();
        for entry in self.stage.entries() {
            if entry.window == owner {
                above_owner = true;
                continue;
            }
            if entry.pinned
                || self.is_window_fullscreen(entry.window)
                || self.hidden_by_deferred_adopt(entry.window)
            {
                continue;
            }
            let (size, bar) = self.band_frame(entry.window);
            let origin = entry.position.to_f64();
            let other = crate::decorations::frame_rect(origin, size, bar);
            others.push((entry.window, size, other, above_owner, origin));
        }
        // Asked only on a border, so the default config looks up no rule here.
        let owner_is_widget = on_border && owner.is_widget();
        others.iter().any(|&(element, size, other, above, origin)| {
            if other.overlaps(frame) {
                return false;
            }
            let drawn_here = other.contains(pos) || self.border_holds(element, origin, pos, pick);
            if on_border {
                return drawn_here
                    && if element.is_widget() == owner_is_widget {
                        above
                    } else {
                        owner_is_widget
                    };
            }
            if drawn_here {
                return true;
            }
            let other_distance = crate::decorations::frame_distance(other, pos);
            (other_distance < distance || (other_distance == distance && above))
                && self.has_resize_band(element, size)
                && !(pick && !element.is_widget())
                && !others
                    .iter()
                    .any(|&(_, _, third, ..)| third.contains(pos) && !third.overlaps(other))
                && self.ring_holds(element, origin, pos, band)
        })
    }

    /// Whether `pos` lands in the resize band of any canvas element, with no
    /// occlusion pass. `focus_cascade` asks it beside `decoration_under`,
    /// whose occlusion pass stops on any higher client's content: a widget a
    /// first map left above a window in the stage is still painted below it,
    /// and the cascade's non-widget walk skips the widget, so without this the
    /// window's band over it would hand the point to the widget. Pinned
    /// windows answer through `pinned_decoration_under` in screen space.
    pub(super) fn resize_margin_under(&self, pos: Point<f64, Logical>) -> bool {
        let active = self.active_output();
        let zoom = self.zoom();

        self.stage.entries().any(|entry| {
            if let StageWindow::Client(w) = entry.window {
                let Some(wl_surface) = w.wl_surface() else {
                    return false;
                };
                // The same skips the decoration walk makes: a pinned window
                // hit-tests in screen space, an off-output fullscreen window is
                // not visible here, and one awaiting a deferred adopt is not
                // drawn at all.
                if entry.pinned
                    || self.fullscreen_on_other_output(&wl_surface, &active)
                    || self.root_hidden_by_deferred_adopt(&wl_surface)
                {
                    return false;
                }
            }
            self.resize_band_at(entry.window, entry.position.to_f64(), pos, zoom)
                .is_some()
        })
    }

    /// The screen-pinned window whose resize band covers `screen_pos`, topmost
    /// first, with no occlusion pass: what a scenario checks its probe point
    /// against. The input paths read a pin's band through
    /// `pinned_decoration_under`, which reports it in both modes.
    #[cfg(test)]
    pub(crate) fn pinned_resize_margin_under(
        &self,
        screen_pos: Point<f64, Logical>,
    ) -> Option<Window> {
        let output_name = self.pinned_hit_output()?;
        self.stage
            .windows()
            .rev()
            .find(|&element| {
                self.stage.pin_of(element).is_some_and(|p| {
                    p.output == output_name
                        && self
                            .resize_band_at(element, p.screen_pos.to_f64(), screen_pos, 1.0)
                            .is_some()
                })
            })
            .and_then(|element| element.client())
            .cloned()
    }

    /// Every canvas element whose drawn border or resize band holds `pos`,
    /// with no occlusion pass: what a scenario checks the one owner of a point
    /// against.
    #[cfg(test)]
    pub(crate) fn ring_owners_at(&self, pos: Point<f64, Logical>) -> Vec<StageWindow> {
        let zoom = self.zoom();
        self.stage
            .entries()
            .filter(|entry| {
                !entry.pinned
                    && self
                        .resize_band_at(entry.window, entry.position.to_f64(), pos, zoom)
                        .is_some()
            })
            .map(|entry| entry.window.clone())
            .collect()
    }

    /// Which region of a suspended window's frame `pos` lands in, or `None` if
    /// outside the frame entirely. The whole content+chrome is an opaque hit
    /// target (Body / Label / TitleBar / CloseButton), and outside it lie its
    /// drawn border and resize band (`resize_band_at`). Pure geometry —
    /// suspended windows are never pinned or fullscreen. `loc` is the
    /// stand-in's canvas position, passed in for the same reason
    /// `decoration_hit_for` takes one: every caller is a z-order walk that
    /// already holds it. `None` for a client element.
    fn suspended_decoration_hit(
        &self,
        element: &StageWindow,
        loc: CanvasLoc,
        pos: Point<f64, smithay::utils::Logical>,
        zoom: f64,
    ) -> Option<DecorationHit> {
        let StageWindow::Suspended(s) = element else {
            return None;
        };
        let size = s.size.get();
        // Every stand-in draws the same bar; a CSD-origin one shrank its body
        // under it, so the bar band and close button sit at the same offsets as
        // an SSD-origin stand-in's.
        let bar = self.config.decorations.title_bar_height;
        let loc = loc.to_f64();

        if crate::decorations::close_button_contains(pos, loc, size.w, bar) {
            return Some(DecorationHit::CloseButton);
        }
        if crate::decorations::title_bar_contains(pos, loc, size.w, bar) {
            return Some(DecorationHit::TitleBar);
        }
        // Body: the content rect below the title bar. The centered label and the
        // relaunch line under it relaunch; the rest focuses + raises.
        let in_body = pos.x >= loc.x
            && pos.x < loc.x + size.w as f64
            && pos.y >= loc.y
            && pos.y < loc.y + size.h as f64;
        if in_body {
            let chrome = s.chrome.borrow();
            for r in [chrome.label_rect, chrome.relaunch_line_rect]
                .into_iter()
                .flatten()
            {
                let lx = loc.x + r.loc.x as f64;
                let ly = loc.y + r.loc.y as f64;
                if pos.x >= lx
                    && pos.x < lx + r.size.w as f64
                    && pos.y >= ly
                    && pos.y < ly + r.size.h as f64
                {
                    return Some(DecorationHit::Label);
                }
            }
            return Some(DecorationHit::Body);
        }
        self.resize_band_at(element, loc, pos, zoom)
    }

    /// Find a canvas-positioned layer surface under the given canvas position.
    /// These live in canvas coords (like xdg windows), so no coordinate tricks needed.
    pub(crate) fn canvas_layer_under(
        &self,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        for idx in self.canvas_layer_indices_sorted() {
            let cl = &self.canvas_layers[idx];
            let Some(pos) = cl.position.map(CanvasLoc::to_f64) else {
                continue;
            };
            let surface_local = canvas_pos - pos;
            if let Some((wl_surface, sub_loc)) = cl
                .surface
                .surface_under(surface_local, WindowSurfaceType::ALL)
            {
                return Some((FocusTarget(wl_surface), sub_loc.to_f64() + pos));
            }
        }
        None
    }

    /// Find a layer surface under the given screen-space position.
    /// Checks the given layers in order.
    ///
    /// Returns a focus target with a *canvas-adjusted* location: smithay computes
    /// surface-local coords as `pointer_pos - focus_loc`, and the pointer is always
    /// in canvas coords, so we offset the screen-space location by `canvas_pos - screen_pos`
    /// to keep the surface-local math correct.
    pub(crate) fn layer_surface_under(
        &self,
        screen_pos: Point<f64, smithay::utils::Logical>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
        layers: &[WlrLayer],
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        let output = self.active_output()?;
        for &layer in layers {
            // Try every surface in the layer, topmost first: the top surface's
            // *input region* may exclude the point (a pass-through overlay)
            // even though its bbox contains it, and the surface beneath must
            // still receive the input.
            for (surface, geo) in self.layers_on_sorted(&output, layer) {
                let surface_local = screen_pos - geo.loc.to_f64();
                if let Some((wl_surface, sub_loc)) =
                    surface.surface_under(surface_local, WindowSurfaceType::ALL)
                {
                    let screen_loc = (sub_loc + geo.loc).to_f64();
                    let adjusted = screen_space_focus_loc(
                        ScreenPos(screen_loc),
                        CanvasPos(canvas_pos),
                        ScreenPos(screen_pos),
                    );
                    return Some((FocusTarget(wl_surface), adjusted));
                }
            }
        }
        None
    }

    /// The layer surface under the point among those drawn above windows:
    /// Overlay and Top. A fullscreen window occludes Top on its output and only
    /// Overlay renders above it (mirrors compose_frame's layer culling), so a bar
    /// covered by the fullscreen window must not take its input.
    pub(crate) fn layer_above_windows_under(
        &self,
        screen_pos: Point<f64, smithay::utils::Logical>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        let above: &[WlrLayer] = if self.is_fullscreen() {
            &[WlrLayer::Overlay]
        } else {
            &[WlrLayer::Overlay, WlrLayer::Top]
        };
        self.layer_surface_under(screen_pos, canvas_pos, above)
    }
}
