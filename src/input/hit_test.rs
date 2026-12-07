//! What is under a point: the z-order walks over layer surfaces, screen-pinned
//! windows, canvas windows with their compositor chrome, and suspended
//! stand-ins. Read-only queries — callers build their own decision on top.

use smithay::desktop::space::SpaceElement;
use smithay::desktop::{Window, WindowSurfaceType};
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;

use std::rc::Rc;

use crate::decorations::{DecorationHit, DecorationKey};
use crate::state::{DriftWm, FocusTarget, PickTarget, StageWindow, SuspendedWindow};
use driftwm::canvas::{CanvasPos, ScreenPos, screen_space_focus_loc};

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
    ) -> Option<(&Window, Point<i32, Logical>)> {
        for entry in self.stage.entries().rev() {
            match entry.window {
                StageWindow::Suspended(s) => {
                    if self
                        .suspended_decoration_hit(s, entry.position.to_i32_compat(), point)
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
                    let render_location = entry.position.to_i32_compat() - w.geometry().loc;
                    let mut bbox = w.bbox_with_popups();
                    bbox.loc += render_location;
                    if bbox.to_f64().contains(point)
                        && w.is_in_input_region(&(point - render_location.to_f64()))
                    {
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
    ) -> Option<(&Window, Point<i32, Logical>)> {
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
    ) -> Option<(&Window, Point<i32, Logical>)> {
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

        for entry in self.stage.entries().rev() {
            let element = entry.window;
            match element {
                StageWindow::Suspended(s) => {
                    let Some(hit) =
                        self.suspended_decoration_hit(s, entry.position.to_i32_compat(), pos)
                    else {
                        continue;
                    };
                    let hit = HitKind::Decoration(hit);
                    if accept(element, hit) {
                        return Some((element.clone(), hit));
                    }
                    return None;
                }
                StageWindow::Client(w) => {
                    let Some(wl_surface) = w.wl_surface() else {
                        continue;
                    };
                    let loc = entry.position.to_i32_compat();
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
                    let render_location = loc - w.geometry().loc;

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
                    let mut bbox = w.bbox_with_popups();
                    bbox.loc += render_location;
                    if bbox.to_f64().contains(pos)
                        && w.is_in_input_region(&(pos - render_location.to_f64()))
                        && accept(element, HitKind::Content)
                    {
                        return Some((element.clone(), HitKind::Content));
                    }

                    if let Some(hit) = self.decoration_hit_for(w, loc, pos) {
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

    /// The pick target under a canvas position: a suspended stand-in occluding
    /// the point, or a non-widget canvas window taken as one uniform target —
    /// its content, its SSD title bar and close button, and while
    /// `resize_on_border` is on its resize borders and CSD margin all count,
    /// because `draggable_element_under` accepts every band
    /// `decoration_hit_for` reports. Shared by `try_pick_button`, the hover
    /// affordance, and the scroll fallback so the three agree on exactly what a
    /// click below the threshold hits and where the affordance appears. Pinned,
    /// fullscreen and widget windows are excluded (the walk skips pins and
    /// off-output fullscreen; `is_canvas_window` rejects the rest, including
    /// the movable widget `draggable_element_under` offers to gestures), so a
    /// widget stays interactive below the threshold.
    pub(crate) fn pick_target_under(
        &self,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<PickTarget> {
        match self
            .draggable_element_under(canvas_pos)
            .filter(|e| self.is_canvas_window(e))?
        {
            StageWindow::Suspended(s) => Some(PickTarget::Suspended(s.id)),
            StageWindow::Client(w) => Some(PickTarget::Client(w)),
        }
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
    /// its content, chrome or resize margin, live or inert. For paths that act
    /// on the window itself: a `None` over chrome would fall to the canvas
    /// walk, which skips pins and reaches the window drawn behind.
    pub(crate) fn pinned_owner_under(&self, screen_pos: Point<f64, Logical>) -> Option<Window> {
        self.pinned_topmost_under(screen_pos, |_| true)
    }

    /// `topmost_under` for screen-pinned windows, at an output-relative screen
    /// position. Per pin, content first — its whole surface tree, popups and
    /// subsurfaces included — then its chrome, the resize margin counted
    /// whether or not `resize_on_border` lets it be dragged. A band `accept`
    /// rejects falls through to the pins below.
    pub(super) fn pinned_topmost_under(
        &self,
        screen_pos: Point<f64, Logical>,
        mut accept: impl FnMut(HitKind) -> bool,
    ) -> Option<Window> {
        let output_name = self.pinned_hit_output()?;
        for window in self.stage.windows().rev().filter_map(|w| w.client()) {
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
                self.decoration_hit_for(window, p.screen_pos, screen_pos)
                    .or_else(|| self.resize_margin_hit_for(window, p.screen_pos, screen_pos))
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
        let border_width = driftwm::config::DecorationConfig::RESIZE_BORDER_WIDTH;
        let active_output = self.active_output();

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

            let loc = entry.position.to_i32_compat();

            // element_location returns the geometry origin, but surface_under
            // expects coords relative to the surface origin (which includes
            // client-side shadows/margins). The offset is geometry().loc.
            let geom_offset = window.geometry().loc;
            let surface_origin = loc - geom_offset;

            // Check window content first (higher priority than decorations)
            if let Some((surface, surface_loc)) =
                window.surface_under(pos - surface_origin.to_f64(), WindowSurfaceType::ALL)
            {
                return Some((
                    FocusTarget(surface),
                    (surface_loc + surface_origin).to_f64(),
                ));
            }

            // Then check decoration areas for this window. These are compositor chrome
            // (not client surface content), so hitting them terminates the z-order
            // walk (occluding anything beneath) while yielding no client pointer focus.
            let size = window.geometry().size;
            if self
                .decorations
                .contains_key(&DecorationKey::Surface(wl_surface.id()))
            {
                if crate::decorations::close_button_contains(pos, loc, size.w, bar_height)
                    || crate::decorations::title_bar_contains(pos, loc, size.w, bar_height)
                    || crate::decorations::resize_edge_at(pos, loc, size, bar_height, border_width)
                        .is_some()
                {
                    return None;
                }
            } else {
                // CSD: compositor-side resize margin strictly outside the client
                // rect. Catches Zed-class clients that drop their own edge handles
                // on seeing our Tiled hint. Clients that kept their handles
                // (Brave, Nautilus) own the inside; we own the outside — no overlap.
                let immovable = rule.as_ref().is_some_and(|r| r.widget_is_immovable());
                let is_fullscreen = self.is_window_fullscreen(window);
                if !immovable
                    && !is_fullscreen
                    && crate::decorations::resize_edge_at(pos, loc, size, 0, border_width).is_some()
                {
                    return None;
                }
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
        let border_width = driftwm::config::DecorationConfig::RESIZE_BORDER_WIDTH;

        for window in self.stage.windows().rev().filter_map(|w| w.client()) {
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

            let size = window.geometry().size;
            if self
                .decorations
                .contains_key(&DecorationKey::Surface(wl_surface.id()))
            {
                if crate::decorations::close_button_contains(
                    screen_pos,
                    p.screen_pos,
                    size.w,
                    bar_height,
                ) || crate::decorations::title_bar_contains(
                    screen_pos,
                    p.screen_pos,
                    size.w,
                    bar_height,
                ) || crate::decorations::resize_edge_at(
                    screen_pos,
                    p.screen_pos,
                    size,
                    bar_height,
                    border_width,
                )
                .is_some()
                {
                    return None;
                }
            } else {
                let immovable = driftwm::config::applied_rule(&wl_surface)
                    .is_some_and(|r| r.widget_is_immovable());
                if !immovable
                    && crate::decorations::resize_edge_at(
                        screen_pos,
                        p.screen_pos,
                        size,
                        0,
                        border_width,
                    )
                    .is_some()
                {
                    return None;
                }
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
        let border_width = driftwm::config::DecorationConfig::RESIZE_BORDER_WIDTH;

        for window in self.stage.windows().rev().filter_map(|w| w.client()) {
            let Some(wl_surface) = window.wl_surface() else {
                continue;
            };
            let Some(p) = self.stage.pin_of(window) else {
                continue;
            };
            if p.output != output_name {
                continue;
            }
            let loc = p.screen_pos;
            let surface_origin = loc - window.geometry().loc;
            let local = screen_pos - surface_origin.to_f64();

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

            let size = window.geometry().size;
            if self
                .decorations
                .contains_key(&DecorationKey::Surface(wl_surface.id()))
            {
                if crate::decorations::close_button_contains(screen_pos, loc, size.w, bar_height) {
                    return PinnedChrome::Hit(window.clone(), DecorationHit::CloseButton);
                }
                if crate::decorations::title_bar_contains(screen_pos, loc, size.w, bar_height) {
                    return PinnedChrome::Hit(window.clone(), DecorationHit::TitleBar);
                }
                if self.config.resize_on_border
                    && let Some(edge) = crate::decorations::resize_edge_at(
                        screen_pos,
                        loc,
                        size,
                        bar_height,
                        border_width,
                    )
                {
                    return PinnedChrome::Hit(window.clone(), DecorationHit::ResizeBorder(edge));
                }
            } else {
                let immovable = driftwm::config::applied_rule(&wl_surface)
                    .is_some_and(|r| r.widget_is_immovable());
                if self.config.resize_on_border
                    && !immovable
                    && let Some(edge) =
                        crate::decorations::resize_edge_at(screen_pos, loc, size, 0, border_width)
                {
                    return PinnedChrome::Hit(window.clone(), DecorationHit::ResizeBorder(edge));
                }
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
    /// compositor-side CSD resize margin, or a suspended window's whole frame).
    /// Scans clients and suspended windows interleaved by z-order so a higher
    /// element's opaque extent occludes a lower one's chrome.
    pub(crate) fn decoration_under(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(DecoTarget, DecorationHit)> {
        let active = self.active_output();

        // Iterate in z-order (topmost first, matching stage.entries().rev())
        for entry in self.stage.entries().rev() {
            let window = match entry.window {
                StageWindow::Suspended(s) => {
                    if let Some(hit) =
                        self.suspended_decoration_hit(s, entry.position.to_i32_compat(), pos)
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
            let loc = entry.position.to_i32_compat();
            let surface_origin = loc - window.geometry().loc;
            let local = pos - surface_origin.to_f64();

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

            if let Some(hit) = self.decoration_hit_for(window, loc, pos) {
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

    /// Which chrome band of `window` covers `pos`, given the window's canvas
    /// position — SSD title bar / close button / resize border, or the
    /// compositor-side CSD resize margin. Pure geometry: the caller owns the
    /// z-order walk, the pinned / off-output-fullscreen skips, and the occlusion
    /// stop. `loc` is passed in because `Stage::position_of` is a linear scan and
    /// both callers already hold it.
    fn decoration_hit_for(
        &self,
        window: &Window,
        loc: Point<i32, Logical>,
        pos: Point<f64, Logical>,
    ) -> Option<DecorationHit> {
        let wl_surface = window.wl_surface()?;

        if self
            .decorations
            .contains_key(&DecorationKey::Surface(wl_surface.id()))
        {
            let bar_height = self.config.decorations.title_bar_height;
            let width = window.geometry().size.w;
            if crate::decorations::close_button_contains(pos, loc, width, bar_height) {
                return Some(DecorationHit::CloseButton);
            }
            if crate::decorations::title_bar_contains(pos, loc, width, bar_height) {
                return Some(DecorationHit::TitleBar);
            }
        }
        if !self.config.resize_on_border {
            return None;
        }
        self.resize_margin_hit_for(window, loc, pos)
    }

    /// The compositor's resize margin around `window`: the band strictly outside
    /// its rect, and outside its title bar too when the frame is ours. Ungated —
    /// the margin is part of the window whether or not `resize_on_border` lets it
    /// be dragged, so membership asks here while `decoration_hit_for` reaches it
    /// only when the option is on.
    fn resize_margin_hit_for(
        &self,
        window: &Window,
        loc: Point<i32, Logical>,
        pos: Point<f64, Logical>,
    ) -> Option<DecorationHit> {
        let wl_surface = window.wl_surface()?;
        let border_width = driftwm::config::DecorationConfig::RESIZE_BORDER_WIDTH;
        let size = window.geometry().size;

        if self
            .decorations
            .contains_key(&DecorationKey::Surface(wl_surface.id()))
        {
            let bar_height = self.config.decorations.title_bar_height;
            return crate::decorations::resize_edge_at(pos, loc, size, bar_height, border_width)
                .map(DecorationHit::ResizeBorder);
        }

        // CSD: only the outer resize margin (see surface_under). The geometry
        // test leads so the rule lookup and the fullscreen scan run only for a
        // point actually in the margin — the walks that call this visit every
        // window on every pointer motion.
        let edge = crate::decorations::resize_edge_at(pos, loc, size, 0, border_width)?;
        if driftwm::config::applied_rule(&wl_surface).is_some_and(|r| r.widget_is_immovable())
            || self.is_window_fullscreen(window)
        {
            return None;
        }
        Some(DecorationHit::ResizeBorder(edge))
    }

    /// Whether `pos` lands in the resize margin of any canvas element. The
    /// channels that report that margin — `decoration_hit_for` and
    /// `suspended_decoration_hit` — are gated on `resize_on_border` because they
    /// answer what the band *does*; `pointer_context` and `focus_cascade` ask
    /// this instead so the band's membership and occlusion stay the window's either way.
    /// Pinned windows check `pinned_resize_margin_under` in screen space.
    ///
    /// No occlusion pass: anything drawn over a margin is itself on-window, so
    /// the answer is the same whichever of the two the pointer is really over.
    pub(super) fn resize_margin_under(&self, pos: Point<f64, Logical>) -> bool {
        let active = self.active_output();
        let border_width = driftwm::config::DecorationConfig::RESIZE_BORDER_WIDTH;

        self.stage.entries().any(|entry| match entry.window {
            StageWindow::Suspended(s) => crate::decorations::resize_edge_at(
                pos,
                entry.position.to_i32_compat(),
                s.size.get(),
                self.config.decorations.title_bar_height,
                border_width,
            )
            .is_some(),
            StageWindow::Client(w) => {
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
                self.resize_margin_hit_for(w, entry.position.to_i32_compat(), pos)
                    .is_some()
            }
        })
    }

    /// The screen-pinned window whose resize margin covers `screen_pos`,
    /// topmost first. Ungated on `resize_on_border` like `resize_margin_under`:
    /// the band is the pin's whether or not it can be dragged.
    pub(crate) fn pinned_resize_margin_under(
        &self,
        screen_pos: Point<f64, Logical>,
    ) -> Option<Window> {
        let output_name = self.pinned_hit_output()?;
        self.stage
            .windows()
            .rev()
            .filter_map(|w| w.client())
            .find(|&window| {
                self.stage.pin_of(window).is_some_and(|p| {
                    p.output == output_name
                        && self
                            .resize_margin_hit_for(window, p.screen_pos, screen_pos)
                            .is_some()
                })
            })
            .cloned()
    }

    /// Which region of a suspended window's frame `pos` lands in, or `None` if
    /// outside the frame entirely. The whole content+chrome is an opaque hit
    /// target (Body / Label / TitleBar / CloseButton); the outer margin is a
    /// resize border. Pure geometry — suspended windows are never pinned or
    /// fullscreen. `loc` is the stand-in's canvas position, passed in for the
    /// same reason `decoration_hit_for` takes one: every caller is a z-order
    /// walk that already holds it.
    fn suspended_decoration_hit(
        &self,
        s: &Rc<SuspendedWindow>,
        loc: Point<i32, Logical>,
        pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<DecorationHit> {
        let size = s.size.get();
        // Every stand-in draws the same bar; a CSD-origin one shrank its body
        // under it, so the bar band and close button sit at the same offsets as
        // an SSD-origin stand-in's.
        let bar = self.config.decorations.title_bar_height;
        let border_width = driftwm::config::DecorationConfig::RESIZE_BORDER_WIDTH;

        if crate::decorations::close_button_contains(pos, loc, size.w, bar) {
            return Some(DecorationHit::CloseButton);
        }
        if crate::decorations::title_bar_contains(pos, loc, size.w, bar) {
            return Some(DecorationHit::TitleBar);
        }
        // Body: the content rect below the title bar. The centered label and the
        // relaunch line under it relaunch; the rest focuses + raises.
        let in_body = pos.x >= loc.x as f64
            && pos.x < (loc.x + size.w) as f64
            && pos.y >= loc.y as f64
            && pos.y < (loc.y + size.h) as f64;
        if in_body {
            let chrome = s.chrome.borrow();
            for r in [chrome.label_rect, chrome.relaunch_line_rect]
                .into_iter()
                .flatten()
            {
                let lx = (loc.x + r.loc.x) as f64;
                let ly = (loc.y + r.loc.y) as f64;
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
        if self.config.resize_on_border
            && let Some(edge) =
                crate::decorations::resize_edge_at(pos, loc, size, bar, border_width)
        {
            return Some(DecorationHit::ResizeBorder(edge));
        }
        None
    }

    /// Find a canvas-positioned layer surface under the given canvas position.
    /// These live in canvas coords (like xdg windows), so no coordinate tricks needed.
    pub(crate) fn canvas_layer_under(
        &self,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        for idx in self.canvas_layer_indices_sorted() {
            let cl = &self.canvas_layers[idx];
            let Some(pos) = cl.position.map(driftwm::canvas::CanvasLoc::to_i32_compat) else {
                continue;
            };
            let surface_local = canvas_pos - pos.to_f64();
            if let Some((wl_surface, sub_loc)) = cl
                .surface
                .surface_under(surface_local, WindowSurfaceType::ALL)
            {
                let loc = (sub_loc + pos).to_f64();
                return Some((FocusTarget(wl_surface), loc));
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
