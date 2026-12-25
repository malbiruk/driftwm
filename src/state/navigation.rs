use std::collections::HashSet;
use std::time::Duration;

use crate::surface_tree::focus_belongs_to_window;
use driftwm::canvas::{
    CanvasPos, ScreenPos, canvas_to_screen, closest_point_on_rect, grid_step, leading_edge_camera,
    minimal_reveal_camera, screen_to_canvas, zoom_anchor_camera,
};
use driftwm::layout::snap::SnapRect;
use driftwm::nearest_view::{View, nearest_view};
use driftwm::window_ext::WindowExt;
use smithay::{
    desktop::Window,
    output::Output,
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
        wayland_server::{Resource, protocol::wl_surface::WlSurface},
    },
    utils::{IsAlive, Logical, Point, Rectangle},
    wayland::seat::WaylandFocus,
};

use super::{
    DriftWm, PendingClickNavigate, PendingPick, PickTarget, StageWindow, ZoomAnimationAnchor,
    output_logical_size, output_state,
};

/// Max pointer travel (screen px) between press and release for a click to
/// still count as a click rather than a drag. Beyond it, no auto-navigate — a
/// text selection or slow drag inside a client never slides the canvas.
pub(crate) const CLICK_NAVIGATE_SLOP: f64 = 5.0;

/// `visible_fraction` returns exactly 0.0 with no overlap, so an epsilon
/// separates "clipped to a hair" from "off screen entirely" without a
/// size-dependent cutoff. See `window_already_active`.
const ACTIVATION_ONSCREEN_THRESHOLD: f64 = f64::EPSILON;

/// How far (screen px) a frame may sit past the usable edge, or the line a
/// minimal pan holds it on, and still count as inside it. A pan that lands a
/// frame flush on an edge carries float rounding through the camera anchor,
/// and a hair's overhang must not read as clipped.
const IN_VIEW_NOISE: f64 = 1e-6;

/// [`IN_VIEW_NOISE`] on the axis where the camera sits at `camera`. Far out
/// the reveal camera and the pan that lands on it each round at the camera's
/// grid step, a few steps all told; in range four steps stay below the floor.
fn in_view_noise(camera: f64, zoom: f64) -> f64 {
    IN_VIEW_NOISE.max(4.0 * zoom * grid_step(camera))
}

/// What a navigation does to the zoom it arrives at. The restore variant names
/// its fallback rather than leaving it implied, so a call site picking a restore
/// never inherits a centering policy it didn't choose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavZoom {
    /// Bring the window to the `focus_placement` point, animating zoom to 1.0 —
    /// an intentional navigation to a specific window.
    Reset,
    /// Bring the window to the `focus_placement` point, leaving the zoom alone:
    /// the current one, or the one a zoom animation is heading to. Directional
    /// and gesture-driven navigation rides this, where a zoom jump would break
    /// the direction correspondence.
    Keep,
    /// A window still in `fill` state returns to the camera *and* zoom its fill
    /// was computed in, rather than being placed — see `fill_restore_view`.
    /// When no stored view applies, behaves as [`NavZoom::Reset`].
    RestoreFillElseReset,
}

impl NavZoom {
    /// A configured `zoom_reset_on_*` flag as a policy. Restoring a fill view is
    /// per-action intent ("frame this window"), never a configured default.
    pub fn from_reset(reset_zoom: bool) -> Self {
        if reset_zoom { Self::Reset } else { Self::Keep }
    }

    /// Whether plain centering under this policy lands at zoom 1.0. Matched
    /// exhaustively rather than as "not `Keep`" so a variant added later has to
    /// answer here: silently defaulting to resetting would also route suspended
    /// stand-ins to `center_on_suspended(id, true)` with nothing from the
    /// compiler.
    fn resets_zoom(self) -> bool {
        match self {
            Self::Reset | Self::RestoreFillElseReset => true,
            Self::Keep => false,
        }
    }

    /// Whether a stored fill view is tried before centering at all.
    fn restores_fill(self) -> bool {
        matches!(self, Self::RestoreFillElseReset)
    }
}

/// How [`DriftWm::reveal_element`] pans to a target that isn't fully on
/// screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevealPan {
    /// Park it on the `focus_placement` point, as a jump does.
    Park(NavZoom),
    /// The least pan that shows it whole, at the current zoom — a directional
    /// walk, where parking each step would throw the view around.
    Minimal,
}

/// What a minimal pan keeps in view, `outer_gap` in from the usable edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MinimalPan {
    /// The whole frame, centred on an axis it is too big for.
    Whole,
    /// The edge leading a move, along x if `horizontal` and toward higher
    /// coordinates if `forward`, held on the line; the camera's course on the
    /// other axis is left as it was.
    LeadingEdge { horizontal: bool, forward: bool },
}

impl DriftWm {
    /// Navigate the active output's viewport to a window: raise, focus, animate
    /// the camera until the window sits on the `focus_placement` point (the
    /// usable-area center by default).
    pub fn navigate_to_window(&mut self, window: &Window, zoom: NavZoom) {
        if let Some(output) = self.active_output() {
            self.navigate_to_window_on(window, &output, zoom);
        }
    }

    /// Navigate the active output's viewport to a stage element — the
    /// element-generic form of `navigate_to_window` / `center_on_suspended`.
    pub fn navigate_to_element(&mut self, element: &StageWindow, zoom: NavZoom) {
        match element {
            StageWindow::Client(w) => self.navigate_to_window(w, zoom),
            // Fill is client-only, so a stand-in has no view to restore and a
            // restore policy is only ever its fallback here.
            StageWindow::Suspended(s) => self.center_on_suspended(s.id, zoom.resets_zoom()),
        }
    }

    /// Focus + raise a stage element, panning the camera to it only when it
    /// isn't already fully on screen, unlike the centering navigations, which
    /// always park.
    pub fn reveal_element(&mut self, element: &StageWindow, pan: RevealPan) {
        // Judged where the view will land, not at the current frame of a
        // flight still under way: a step onto a window the flight is about to
        // leave behind re-targets it, and one onto a window it will show lets
        // it land, zoom included.
        let (camera, zoom) = self.landing_view();
        if self.window_fully_in_view_at(element, camera, zoom) {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            self.raise_and_focus_element(element, serial);
            // As in `navigate_to_window_on`.
            self.hover_follows_camera = false;
            return;
        }
        match pan {
            RevealPan::Park(nav_zoom) => self.navigate_to_element(element, nav_zoom),
            RevealPan::Minimal => {
                if let Some(frame) = self.reveal_frame(element) {
                    self.pan_minimally_to_element(element, &frame, camera, zoom, MinimalPan::Whole);
                }
            }
        }
    }

    /// Whether the active output's camera at `camera` and `zoom` has to move
    /// for `pan` to keep `element`'s `frame` in view.
    pub(super) fn minimal_pan_moves(
        &self,
        element: &StageWindow,
        frame: &SnapRect,
        camera: Point<f64, Logical>,
        zoom: f64,
        pan: MinimalPan,
    ) -> bool {
        let Some(output) = self.active_output() else {
            return false;
        };
        let target = self.minimal_pan_camera(&output, element, frame, camera, zoom, pan);
        (target.x - camera.x).abs() * zoom > in_view_noise(camera.x, zoom)
            || (target.y - camera.y).abs() * zoom > in_view_noise(camera.y, zoom)
    }

    /// Where `output`'s camera goes from `camera` at `zoom` when it pans the
    /// least that keeps `element`'s `frame` in view as `pan` says.
    fn minimal_pan_camera(
        &self,
        output: &Output,
        element: &StageWindow,
        frame: &SnapRect,
        camera: Point<f64, Logical>,
        zoom: f64,
        pan: MinimalPan,
    ) -> Point<f64, Logical> {
        // A border wider than `outer_gap` puts the inset past the usable edge,
        // which would leave the revealed frame clipped.
        let border = self.element_chrome(element).border;
        let inset = self
            .config
            .outer_frame_inset(&output.name(), border)
            .max(0.0);
        let usable = self.usable_area_on(output);
        match pan {
            MinimalPan::Whole => minimal_reveal_camera(frame, camera, zoom, usable, inset),
            MinimalPan::LeadingEdge {
                horizontal,
                forward,
            } => leading_edge_camera(frame, camera, zoom, usable, inset, horizontal, forward),
        }
    }

    /// Focus + raise `element` and pan the active output's view from `camera`
    /// at `zoom`, where any flight under way lands, by the least amount that
    /// keeps the element's `frame` in view as `pan` says.
    pub(super) fn pan_minimally_to_element(
        &mut self,
        element: &StageWindow,
        frame: &SnapRect,
        camera: Point<f64, Logical>,
        zoom: f64,
        pan: MinimalPan,
    ) {
        // As in `navigate_to_window_on`: nothing is drawn for it yet.
        if self.hidden_by_deferred_adopt(element) {
            return;
        }
        let Some(output) = self.active_output() else {
            return;
        };
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        self.raise_and_focus_element(element, serial);
        // As in `navigate_to_window_on`.
        self.hover_follows_camera = false;

        let target = self.minimal_pan_camera(&output, element, frame, camera, zoom, pan);

        // Through the anchor, not a bare `camera_target`: an anchor still armed
        // by the previous pan would steer the camera back every tick.
        let (anchor, anchor_screen) = match pan {
            MinimalPan::Whole => {
                let center = Point::from((
                    (frame.x_low + frame.x_high) / 2.0,
                    (frame.y_low + frame.y_high) / 2.0,
                ));
                let center_screen =
                    Point::from(((center.x - target.x) * zoom, (center.y - target.y) * zoom));
                (center, center_screen)
            }
            MinimalPan::LeadingEdge {
                horizontal,
                forward,
            } => {
                // Steering by a point far off screen would swing the camera
                // there with whatever zoom is left to fly, so the move steers
                // by its leading edge, which lands on screen however big the
                // frame, and the held axis keeps the anchor of any flight
                // under way, and so its course. Every zoom flight arms an
                // anchor, so with none the zoom holds and the camera's own
                // origin serves.
                let held =
                    output_state(&output)
                        .zoom_animation_anchor
                        .unwrap_or(ZoomAnimationAnchor {
                            canvas: camera,
                            screen: Point::from((0.0, 0.0)),
                        });
                if horizontal {
                    let edge = if forward { frame.x_high } else { frame.x_low };
                    (
                        Point::from((edge, held.canvas.y)),
                        Point::from(((edge - target.x) * zoom, held.screen.y)),
                    )
                } else {
                    let edge = if forward { frame.y_high } else { frame.y_low };
                    (
                        Point::from((held.canvas.x, edge)),
                        Point::from((held.screen.x, (edge - target.y) * zoom)),
                    )
                }
            }
        };
        self.set_camera_anchor(&output, anchor, anchor_screen, zoom);
    }

    /// The frame a minimal reveal brings into view: sized as configured, not
    /// as committed, the way the park measures it, so a window riding an
    /// unacked configure lands where it is about to be.
    fn reveal_frame(&self, element: &StageWindow) -> Option<SnapRect> {
        let loc = self.stage.position_of(element)?;
        let chrome = self.element_chrome(element);
        let size = match element {
            StageWindow::Client(w) => super::configured_window_size(w),
            StageWindow::Suspended(s) => s.size.get(),
        };
        Some(super::fit::snap_rect_at(
            loc,
            size,
            chrome.bar,
            chrome.border,
        ))
    }

    /// As `navigate_to_window`, but pans `output`'s camera instead of the
    /// active one. Lets xdg-activation reveal a window on the monitor it
    /// already lives on rather than dragging the active monitor's camera
    /// across to it.
    pub fn navigate_to_window_on(&mut self, window: &Window, output: &Output, zoom: NavZoom) {
        // Nothing is drawn for a window held back by a deferred adopt, and the
        // placement it is holding is one the flush teleports it out of: a pan
        // there lands the viewport on empty canvas, and the raise and focus
        // below would hand an invisible window the keyboard. The reveal owes it
        // all three, so the gate lives here rather than at each caller.
        if self.hidden_by_deferred_adopt(window) {
            return;
        }

        let serial = smithay::utils::SERIAL_COUNTER.next_serial();

        // A fullscreen window lives in screen space, shown only on its own
        // output. From any other output it's invisible and parked at that
        // output's camera origin, so it isn't a navigation target there at all —
        // don't focus or pan to it (mirrors the hit-test isolation). On its own
        // output, focus it but leave the locked camera put.
        let fullscreen_output = window
            .wl_surface()
            .and_then(|s| self.find_fullscreen_output_for_surface(&s));
        if fullscreen_output.as_ref().is_some_and(|fs| fs != output) {
            return;
        }

        self.raise_and_focus(window, serial);
        // The pull must not hand the focus just set to whatever a camera move
        // slides under the resting cursor: this navigation's own pan, or a
        // flight still under way when it makes none. It stays parked until a
        // camera move the user drives puts it back (`user_moved_camera`).
        self.hover_follows_camera = false;

        // A pinned window also lives in screen space: its canvas position is
        // re-derived from the pin's screen_pos on every camera update, so panning
        // can never bring more of it into view — it would only slide the rest of
        // the canvas underneath it.
        if fullscreen_output.is_some() || self.stage.is_pinned(window) {
            return;
        }

        // Below the early returns on purpose, so a deferred-adopt, fullscreen or
        // pinned window never reaches the restore — a filled window can be
        // fullscreened (`fullscreen.rs` reads `is_fill`), and a fullscreen
        // window's camera is locked.
        let restored = zoom
            .restores_fill()
            .then(|| self.fill_restore_view(window, output))
            .flatten();

        let vc = self.usable_center_screen_on(output);
        // The anchor's screen point is per-branch: a restore replays a past
        // framing, so `focus_placement` must not re-aim it (a window filled into
        // the right half would be pushed off screen).
        let (target_zoom, anchor_canvas, anchor_screen) =
            if let Some((camera, fill_zoom)) = restored {
                // The fill rect is only meaningful at the zoom it was computed for,
                // so `target_zoom` must be `fill_zoom`, not the outgoing zoom.
                //
                // Sending the viewport center back through the restored view — the
                // same `screen_to_canvas` `fill_restore_view` inverted — makes
                // `set_camera_anchor` derive exactly the saved camera.
                //
                // No pending-view sweep here, unlike `fit_window`, which drops
                // staged and deferred views precisely because it parks its own pan:
                // `fill_window` never stages a `PendingView`, and `apply_pending_view`
                // refuses to land once a target is armed or the camera has drifted
                // from what it staged.
                (
                    fill_zoom,
                    screen_to_canvas(ScreenPos(vc), camera, fill_zoom).0,
                    vc,
                )
            } else {
                let target_zoom = self.navigation_target_zoom(output, zoom.resets_zoom());

                let Some((center, align)) = self.parking_anchor(window, output, target_zoom) else {
                    return;
                };
                (target_zoom, center, align)
            };

        self.set_camera_anchor(output, anchor_canvas, anchor_screen, target_zoom);
    }

    /// The canvas point of `window` that a centering navigation parks, and the
    /// screen point it parks it on, for a view that lands on `output` at `zoom`.
    fn parking_anchor(
        &self,
        window: &Window,
        output: &Output,
        zoom: f64,
    ) -> Option<(Point<f64, Logical>, Point<f64, Logical>)> {
        // An element off the stage has no canvas point to aim at, and the origin
        // is not a stand-in for one — the adopt's compound remove + replace
        // leaves a window there for the length of two statements.
        let window_loc = self.stage.position_of(window)?;
        // Configured, not committed: the align point is size-derived, so a
        // navigation riding an unacked configure would otherwise land
        // mis-aligned by half the size delta.
        let window_size = super::configured_window_size(window);
        let window_center = self.window_visual_center(window).unwrap_or_else(|| {
            Point::from((
                window_loc.x() + window_size.w as f64 / 2.0,
                window_loc.y() + window_size.h as f64 / 2.0,
            ))
        });
        let align = self.align_point_on(output, self.element_chrome(window), window_size, zoom);
        Some((window_center, align))
    }

    /// The zoom a navigation animates to on `output`: 1.0 when `reset_zoom`
    /// (intentional navigation), else the zoom the view is heading to. The
    /// live zoom would stop a zoom animation where this frame caught it.
    pub(crate) fn navigation_target_zoom(&self, output: &Output, reset_zoom: bool) -> f64 {
        if reset_zoom {
            1.0
        } else {
            self.landing_view_on(output).1
        }
    }

    /// Arm a completed-click auto-navigate for `window` at press time. No-op
    /// unless `auto_navigate_on_click` is enabled; the decision runs on release
    /// (see `resolve_click_navigate`). `press_pos` is in canvas coords. `defer`
    /// waits out the double-click window before panning (see
    /// `PendingClickNavigate::defer`).
    pub fn arm_click_navigate(
        &mut self,
        window: &Window,
        press_pos: Point<f64, Logical>,
        button: u32,
        defer: bool,
    ) {
        if !self.config.auto_navigate_on_click {
            return;
        }
        let Some(output) = self.active_output() else {
            return;
        };
        let press_screen_pos = canvas_to_screen(CanvasPos(press_pos), self.camera(), self.zoom()).0;
        self.pending_click_navigate = Some(PendingClickNavigate {
            window: window.clone(),
            press_screen_pos,
            button,
            output,
            defer,
        });
    }

    /// Resolve a click armed by `arm_click_navigate` at button release. When the
    /// armed button lifts within the click slop on the same output, pan to the
    /// window. A `defer` pending waits out the double-click window first (see
    /// `PendingClickNavigate::defer` and `fire_click_navigate`); otherwise the
    /// pan runs immediately. `release_pos` is in canvas coords.
    pub fn resolve_click_navigate(&mut self, button: u32, release_pos: Point<f64, Logical>) {
        let Some(pending) = self.pending_click_navigate.take() else {
            return;
        };
        // A different button lifted before the armed one — keep waiting for it.
        if pending.button != button {
            self.pending_click_navigate = Some(pending);
            return;
        }
        // A different output's screen coords aren't comparable to the press
        // (see `PendingClickNavigate::output`).
        if self.active_output().as_ref() != Some(&pending.output) {
            return;
        }
        if !pending.window.alive() {
            return;
        }
        let release_screen_pos =
            canvas_to_screen(CanvasPos(release_pos), self.camera(), self.zoom()).0;
        let dx = release_screen_pos.x - pending.press_screen_pos.x;
        let dy = release_screen_pos.y - pending.press_screen_pos.y;
        if dx * dx + dy * dy > CLICK_NAVIGATE_SLOP * CLICK_NAVIGATE_SLOP {
            return;
        }
        // Content clicks pan on release; only the SSD title bar defers, because
        // that's the sole target where the compositor owns a competing
        // double-click (fit). Deferring content clicks would slow every one to
        // protect a gesture the compositor doesn't own.
        if !pending.defer {
            self.fire_click_navigate(&pending.window);
            return;
        }
        // Defer the pan past the double-click window rather than panning now: a
        // pan on release #1 would slide the window out from under the title
        // bar's double-click-fit at click #2. Press #2 lands inside the delay
        // and cancels this. Visibility is deliberately re-checked at fire time —
        // it can change during the delay.
        if let Some(token) = self.click_navigate_timer.take() {
            self.loop_handle.remove(token);
        }
        let window = pending.window;
        let timer = Timer::from_duration(Duration::from_millis(
            crate::input::gestures::DOUBLE_TAP_WINDOW_MS,
        ));
        self.click_navigate_timer = self
            .loop_handle
            .insert_source(timer, move |_, _, data: &mut DriftWm| {
                data.click_navigate_timer = None;
                data.fire_click_navigate(&window);
                TimeoutAction::Drop
            })
            .ok();
    }

    /// Fire a deferred click-navigate scheduled by `resolve_click_navigate`. The
    /// double-click window has elapsed, so re-check the world before panning: the
    /// window must still be alive, still hold keyboard focus (a focus move during
    /// the delay — Alt-Tab, say — means the user went elsewhere; don't yank them
    /// back), and still be clipped.
    pub fn fire_click_navigate(&mut self, window: &Window) {
        if !window.alive() {
            return;
        }
        let focused = self
            .seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .is_some_and(|focus| focus_belongs_to_window(&focus.0, window));
        if !focused {
            return;
        }
        // Judged at the live view the click was made on, not the landing view, so
        // a window shown whole leaves a flight under way alone. Pinned and
        // fullscreen windows live in screen space, with no canvas frame to scroll.
        if self.window_fully_in_viewport(window)
            || self.stage.is_pinned(window)
            || self.stage.is_fullscreen(window)
        {
            return;
        }
        let element = StageWindow::Client(window.clone());
        let Some(frame) = self.reveal_frame(&element) else {
            return;
        };
        let (camera, zoom) = self.landing_view();
        self.pan_minimally_to_element(&element, &frame, camera, zoom, MinimalPan::Whole);
    }

    /// Cancel any armed or deferred click-navigate. Clearing the deferred timer
    /// here is what makes double-click work — the second press lands inside the
    /// deferral and stops the pan before it starts.
    pub fn cancel_click_navigate(&mut self) {
        self.pending_click_navigate = None;
        if let Some(token) = self.click_navigate_timer.take() {
            self.loop_handle.remove(token);
        }
    }

    /// Whether canvas content is too small to interact with directly, so clicks
    /// pick windows instead of reaching them. A pure function of the active
    /// output's current zoom — no stored flag. Strict `<`, so the `0.0` sentinel
    /// (feature off) is handled by the `t > 0.0` guard.
    pub(crate) fn pick_mode(&self) -> bool {
        self.pick_mode_at(self.zoom())
    }

    /// [`Self::pick_mode`] on an output at `zoom`.
    pub(crate) fn pick_mode_at(&self, zoom: f64) -> bool {
        let t = self.config.zoom_interact_min;
        t > 0.0 && zoom < t
    }

    /// Arm a pick-mode left or middle click for `target` at press time (canvas
    /// coords), `edge` the band it landed on if any. Fired by `resolve_pick`,
    /// cancelled by `maybe_promote_pick`.
    pub(crate) fn arm_pick(
        &mut self,
        target: PickTarget,
        press_pos: Point<f64, Logical>,
        button: u32,
        edge: Option<ResizeEdge>,
    ) {
        let Some(output) = self.active_output() else {
            return;
        };
        let press_screen_pos = canvas_to_screen(CanvasPos(press_pos), self.camera(), self.zoom()).0;
        self.pending_pick = Some(PendingPick {
            target,
            press_screen_pos,
            button,
            output,
            edge,
        });
    }

    /// Resolve a pick armed by `arm_pick` at button release: a left click
    /// centers the target (resetting zoom, carrying the viewport back above the
    /// threshold, so a pick is a one-shot navigation, not a mode), a middle
    /// click closes it. A drag already cancelled the pick via
    /// `maybe_promote_pick`, so a surviving pending means the click stayed
    /// within slop.
    ///
    /// A pick is by definition below `zoom_interact_min`, so it always re-frames
    /// from zoomed out — which is exactly when a filled window needs its own
    /// view back rather than a reset to 1.0 that leaves it off screen, provided
    /// that view itself clears the threshold.
    ///
    /// Must run *before* the release forwards at `on_pointer_button`'s tail: the
    /// `is_grabbed()` guard catches a gesture/edge-pan grab installed between
    /// press and release, and those grabs self-terminate inside `pointer.button`.
    pub(crate) fn resolve_pick(&mut self, button: u32) {
        let Some(pending) = self.pending_pick.take() else {
            return;
        };
        // A different button lifted — keep waiting for the armed one (mirrors
        // resolve_click_navigate's button-mismatch branch).
        if pending.button != button {
            self.pending_pick = Some(pending);
            return;
        }
        // A grab installed between press and release (3-finger swipe, popup,
        // edge-pan) owns the interaction; a stray center would reset zoom to 1.0.
        if self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
            return;
        }
        // A release on a different output can't be compared to the press.
        if self.active_output().as_ref() != Some(&pending.output) {
            return;
        }
        // Zoomed above the threshold while holding — respect that deliberate
        // zoom rather than stomping it back to 1.0.
        if !self.pick_mode() {
            return;
        }
        // The close button's way: a plain request, not marked as a real
        // close, so `suspend_on_close` and an app's own "save changes?" act
        // as usual.
        if pending.button == driftwm::config::BTN_MIDDLE {
            match pending.target {
                PickTarget::Client(window) => {
                    if window.alive() {
                        window.send_close();
                    }
                }
                PickTarget::Suspended(id) => self.dismiss_suspended(id),
            }
            return;
        }
        match pending.target {
            PickTarget::Client(window) => {
                if window.alive() {
                    // Nothing stops `fill-window` from running below
                    // `zoom_interact_min`, and restoring such a view would leave
                    // `pick_mode()` still true: the click never reaches the
                    // client and picking the same window again just replays the
                    // view — a mode, not the one-shot navigation above. Peeking
                    // costs a second `fill_restore_view` inside the navigate;
                    // it's a pure read of stage state.
                    let restore_clears_threshold = self
                        .active_output()
                        .and_then(|output| self.fill_restore_view(&window, &output))
                        .is_some_and(|(_, zoom)| zoom >= self.config.zoom_interact_min);
                    let policy = if restore_clears_threshold {
                        NavZoom::RestoreFillElseReset
                    } else {
                        NavZoom::Reset
                    };
                    self.navigate_to_window(&window, policy);
                }
            }
            PickTarget::Suspended(id) => {
                if self.find_suspended(id).is_some() {
                    self.center_on_suspended(id, true);
                }
            }
        }
    }

    /// Drop any armed pick — on a fresh press (a new interaction) or on
    /// promotion to a move. Mirrors `cancel_click_navigate`.
    pub(crate) fn cancel_pick(&mut self) {
        self.pending_pick = None;
    }

    /// Reveal and focus `window` because an app, a window list or `msg focus`
    /// asks for it, on the output whose view has the shortest way to show it
    /// whole. Where it is whole already, only the focus moves.
    pub fn activate_window_output_local(&mut self, window: &Window) {
        // An activation aimed at a window still hidden for a deferred adopt is a
        // no-op, not an early reveal: the window is mid-relaunch under the
        // user's own grab and arrives on its own within the relaunch deadline.
        // Answered ahead of the fullscreen exit below, which would otherwise
        // drop a fullscreen window off the screen for a window nobody can see.
        if self.hidden_by_deferred_adopt(window) {
            return;
        }
        let Some(frame) = self.frame_inside_border(window) else {
            return;
        };
        let Some(output) = self.output_to_activate_on(window, &frame) else {
            return;
        };
        // Exit fullscreen before activating a different window on that output
        // — otherwise the target gets focus while hidden behind the
        // fullscreen window, and the visibility check below runs against the
        // parked camera instead of the restored one.
        if self
            .fullscreen_window_on(&output)
            .is_some_and(|fs| &fs != window)
        {
            self.exit_fullscreen_on(&output);
        }
        // A view that moves carries along what is dragged.
        let dragging = self.move_or_resize_grab_is_live();
        if self.lands_whole_on(&frame, &output) && (dragging || !self.zoomed_out_on(&output)) {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            self.raise_and_focus(window, serial);
            // As in `navigate_to_window_on`.
            self.hover_follows_camera = false;
        } else {
            self.navigate_to_window_on(
                window,
                &output,
                NavZoom::from_reset(self.config.zoom_reset_on_activation),
            );
        }
    }

    /// The output whose view goes to `window`, with the frame `frame`, when it
    /// is asked for. A view under a fullscreen window stays, unless it is the
    /// pointer's and no other can go.
    fn output_to_activate_on(&self, window: &Window, frame: &SnapRect) -> Option<Output> {
        if self.stage.is_pinned(window) || self.stage.is_fullscreen(window) {
            return self.output_for_window(window);
        }
        let active = self.active_output()?;
        let others = self.space.outputs().filter(|o| **o != active);
        let (outputs, views): (Vec<&Output>, Vec<View>) = std::iter::once(&active)
            .chain(others)
            .filter(|o| !self.is_output_fullscreen(o))
            .filter_map(|o| Some((o, self.view_before_activation(window, o)?)))
            .unzip();
        let nearest = nearest_view(frame, &views).map(|i| outputs[i].clone());
        Some(nearest.unwrap_or(active))
    }

    fn view_before_activation(&self, window: &Window, output: &Output) -> Option<View> {
        let (camera, zoom) = self.landing_view_on(output);
        let parked_zoom = self.navigation_target_zoom(output, self.config.zoom_reset_on_activation);
        let (center, align) = self.parking_anchor(window, output, parked_zoom)?;
        Some(View {
            camera,
            zoom,
            screen: output_logical_size(output),
            usable: self.usable_area_on(output),
            parked: (zoom_anchor_camera(center, align, parked_zoom), parked_zoom),
            zoomed_out: self.zoomed_out_on(output),
        })
    }

    /// Whether `output`'s view lands so far out that a window in it doesn't
    /// count as shown to an activation, which goes to it at 100 % instead.
    fn zoomed_out_on(&self, output: &Output) -> bool {
        self.config.zoom_reset_on_activation && self.pick_mode_at(self.landing_view_on(output).1)
    }

    /// Whether `output`'s view lands with `frame` whole in its usable area.
    fn lands_whole_on(&self, frame: &SnapRect, output: &Output) -> bool {
        let (camera, zoom) = self.landing_view_on(output);
        Self::frame_fully_in_view_at(frame, self.usable_area_on(output), camera, zoom)
    }

    /// Whether the view of an output other than the active one lands with
    /// `window` whole in it, and not tiny. The focus that goes there needs no
    /// view to move.
    pub(crate) fn whole_on_another_output(&self, window: &Window) -> bool {
        let active = self.active_output();
        self.is_canvas_window(window)
            && self.frame_inside_border(window).is_some_and(|frame| {
                self.space.outputs().any(|o| {
                    Some(o) != active.as_ref()
                        && !self.is_output_fullscreen(o)
                        && !self.pick_mode_at(self.landing_view_on(o).1)
                        && self.lands_whole_on(&frame, o)
                })
            })
    }

    /// `window`'s frame without its border, which hangs past the usable area
    /// when the window is maximized.
    fn frame_inside_border(&self, window: &Window) -> Option<SnapRect> {
        let loc = self.stage.position_of(window)?;
        let size = self.placed_size(&StageWindow::Client(window.clone()));
        let bar = self.element_chrome(window).bar;
        Some(super::fit::snap_rect_at(loc, size, bar, 0))
    }

    /// True when `window` already holds keyboard focus and is at least partly on
    /// screen, i.e. an activation request for it asks for a state that already
    /// holds. A focused window panned fully off screen is *not* already active:
    /// activation still has somewhere to take the camera.
    pub fn window_already_active(&self, window: &Window) -> bool {
        let focused = self
            .seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .is_some_and(|focus| focus_belongs_to_window(&focus.0, window));
        if !focused {
            return false;
        }
        // Pinned windows render in screen space (see `navigate_to_window_on`),
        // so visibility doesn't depend on the camera — skip the check below.
        if self.stage.is_pinned(window) {
            return true;
        }
        self.space.outputs().any(|output| {
            self.fullscreen_window_on(output)
                .is_none_or(|fs| &fs == window)
                && self.window_visible_at_least_on(window, output, ACTIVATION_ONSCREEN_THRESHOLD)
        })
    }

    /// The window a fresh Alt-Tab cycle should treat as current — what
    /// `update_focus_history` would have recorded: keyboard focus (popup
    /// grabs included), with a focused modal standing in for its parent,
    /// since neither ever enters the focus history. `None` if focus isn't on
    /// a window. Capped against circular parents, like `topmost_modal_child`.
    pub fn cycle_anchor(&self) -> Option<super::StageWindow> {
        // A focused suspended window is the anchor even though it holds no seat
        // keyboard focus and never enters history: it isn't the history head, so
        // a fresh cycle returns to the head rather than stepping past it.
        if let Some(id) = self.gated_suspended_focus() {
            return self
                .stage
                .windows()
                .find(|w| w.suspended().is_some_and(|s| s.id == id))
                .cloned();
        }
        let focus = self.seat.get_keyboard()?.current_focus()?;
        let mut window = self
            .stage
            .windows()
            .find(|w| focus_belongs_to_window(&focus.0, *w))
            .and_then(|w| w.client())
            .cloned()?;
        for _ in 0..10 {
            if !window.is_modal() {
                break;
            }
            let Some(parent) = window
                .parent_surface()
                .and_then(|s| self.window_for_surface(&s))
            else {
                break;
            };
            window = parent;
        }
        Some(super::StageWindow::Client(window))
    }

    /// Lowest zoom input reaches: a fixed `[zoom] min`, or by default a dynamic
    /// floor based on the current window layout that allows zooming out far
    /// enough to see all windows.
    pub fn min_zoom(&self) -> f64 {
        if let Some(floor) = self.config.zoom_min.fixed_floor() {
            return floor;
        }
        let viewport = self.get_usable_area().size;
        driftwm::canvas::dynamic_min_zoom(
            self.stage
                .windows()
                .filter(|w| self.is_canvas_window(*w))
                .map(|w| {
                    let loc = self.stage.position_of(w).unwrap_or_default();
                    let size = w.geometry().size;
                    (loc, size)
                }),
            viewport,
            self.config.zoom_fit_padding,
        )
    }

    /// Update focus history with the given surface (push to front / move to front).
    /// Should NOT be called during Alt-Tab cycling (history is frozen).
    /// Skips windows with `skip_taskbar` rule.
    pub fn update_focus_history(&mut self, surface: &WlSurface) {
        let window = self
            .stage
            .windows()
            .find(|w| focus_belongs_to_window(surface, *w))
            .cloned();
        if let Some(window) = window
            && self.enters_focus_history(&window)
        {
            self.stage.push_focus(&window);
        }
    }

    /// Add `window` to the focus cycle at its far end, for one that is placed
    /// without being focused. Written to the history directly because that is a
    /// back insertion rather than a promotion — but on the normal writer's
    /// terms: its eligibility filter, and its freeze while a cycle is walking
    /// the list. One already in the cycle keeps its place.
    pub(super) fn join_focus_history_last(&mut self, window: &StageWindow) {
        if self.enters_focus_history(window) && self.stage.cycle_state().is_none() {
            let back = self.stage.focus_history().len();
            self.stage.restore_focus_history_at(window, back);
        }
    }

    /// Whether `window` belongs in the focus cycle at all. Widgets and pinned
    /// (PiP-style) windows stay out of Alt-Tab; a modal dialog is reached
    /// through its parent instead, with the focus redirect handling the rest.
    /// Shared with the writers that insert somewhere other than the front, so
    /// no route into the history can skip the filter.
    pub(crate) fn enters_focus_history(&self, window: &StageWindow) -> bool {
        !window
            .wl_surface()
            .and_then(|s| driftwm::config::applied_rule(&s))
            .is_some_and(|r| r.is_widget())
            && !self.is_pinned(window)
            && !window.is_modal()
    }

    /// Is the window's full snap rect (borders + title bar) inside the active
    /// output's usable area at the current camera and zoom? Returns `false`
    /// for widgets and unmapped windows — they have no meaningful viewport
    /// relation, so callers treat them as "needs movement" and skip them.
    pub fn window_fully_in_viewport<Q>(&self, w: &Q) -> bool
    where
        super::StageWindow: PartialEq<Q>,
    {
        self.window_fully_in_view_at(w, self.camera(), self.zoom())
    }

    /// As `window_fully_in_viewport`, at `camera` and `zoom` instead of the
    /// live view.
    pub fn window_fully_in_view_at<Q>(&self, w: &Q, camera: Point<f64, Logical>, zoom: f64) -> bool
    where
        super::StageWindow: PartialEq<Q>,
    {
        let Some(elem) = self.stage.windows().find(|e| **e == *w) else {
            return false;
        };
        let Some(rect) = self.visual_frame_rect(elem) else {
            return false;
        };
        Self::frame_fully_in_view_at(&rect, self.get_usable_area(), camera, zoom)
    }

    /// Is the canvas rect `rect` inside the `usable` area of an output at
    /// `camera` and `zoom`?
    pub(crate) fn frame_fully_in_view_at(
        rect: &SnapRect,
        usable: Rectangle<i32, Logical>,
        camera: Point<f64, Logical>,
        zoom: f64,
    ) -> bool {
        let screen_x_low = (rect.x_low - camera.x) * zoom;
        let screen_y_low = (rect.y_low - camera.y) * zoom;
        let screen_x_high = (rect.x_high - camera.x) * zoom;
        let screen_y_high = (rect.y_high - camera.y) * zoom;

        let (noise_x, noise_y) = (in_view_noise(camera.x, zoom), in_view_noise(camera.y, zoom));
        let u_x_low = usable.loc.x as f64 - noise_x;
        let u_y_low = usable.loc.y as f64 - noise_y;
        let u_x_high = (usable.loc.x + usable.size.w) as f64 + noise_x;
        let u_y_high = (usable.loc.y + usable.size.h) as f64 + noise_y;

        screen_x_low >= u_x_low
            && screen_y_low >= u_y_low
            && screen_x_high <= u_x_high
            && screen_y_high <= u_y_high
    }

    /// Whether the active output's view at `camera` and `zoom` shows `w` as
    /// fully as any pan could: its frame inside the usable area, or centered on
    /// an axis it is too big for, as a `focus-nearest` reveal leaves it.
    pub fn window_shown_as_fully_at(
        &self,
        w: &StageWindow,
        camera: Point<f64, Logical>,
        zoom: f64,
    ) -> bool {
        let Some(frame) = self.reveal_frame(w) else {
            return false;
        };
        let reveal = minimal_reveal_camera(&frame, camera, zoom, self.get_usable_area(), 0.0);
        (reveal.x - camera.x).abs() * zoom <= in_view_noise(camera.x, zoom)
            && (reveal.y - camera.y).abs() * zoom <= in_view_noise(camera.y, zoom)
    }

    /// Does the window's snap rect intersect `output`'s usable area at that
    /// output's camera and zoom? Partial overlap counts as visible. Returns
    /// `false` for unmapped windows and widgets (no snap rect).
    pub fn window_intersects_viewport_on<Q>(&self, w: &Q, output: &Output) -> bool
    where
        super::StageWindow: PartialEq<Q>,
    {
        let Some(elem) = self.stage.windows().find(|e| **e == *w) else {
            return false;
        };
        let Some(rect) = self.visual_frame_rect(elem) else {
            return false;
        };
        let (camera, zoom) = {
            let os = output_state(output);
            (os.camera, os.zoom)
        };
        let usable = smithay::desktop::layer_map_for_output(output).non_exclusive_zone();

        let screen_x_low = (rect.x_low - camera.x) * zoom;
        let screen_y_low = (rect.y_low - camera.y) * zoom;
        let screen_x_high = (rect.x_high - camera.x) * zoom;
        let screen_y_high = (rect.y_high - camera.y) * zoom;

        let u_x_low = usable.loc.x as f64;
        let u_y_low = usable.loc.y as f64;
        let u_x_high = (usable.loc.x + usable.size.w) as f64;
        let u_y_high = (usable.loc.y + usable.size.h) as f64;

        screen_x_low < u_x_high
            && u_x_low < screen_x_high
            && screen_y_low < u_y_high
            && u_y_low < screen_y_high
    }

    /// Representative point for the directional / nearest navigation searches:
    /// the visual-frame center (content plus the SSD bar strip above it). Works
    /// for a live window or a stand-in; equals `window_visual_center` for a
    /// client (both share `visual_frame_center`).
    pub fn nav_center(&self, w: &super::StageWindow) -> Point<f64, Logical> {
        let loc = self.stage.position_of(w).unwrap_or_default();
        let size = w.geometry().size;
        let bar = self.window_ssd_bar(w) as f64;
        super::visual_frame_center(loc, size, bar)
    }

    /// Point of `w` nearest `origin`, on the bare content rect (client geometry,
    /// stand-in body) so an SSD bar strip doesn't skew it. Shared by directional
    /// navigation and auto placement's anchor fallback so the two searches can't
    /// drift apart on the measurement.
    pub fn element_closest_point(
        &self,
        origin: Point<f64, Logical>,
        w: &super::StageWindow,
    ) -> Point<f64, Logical> {
        let loc = self.stage.position_of(w).unwrap_or_default();
        closest_point_on_rect(origin, loc, w.geometry().size)
    }

    /// Nearest window (by canvas distance from `from_center`) that is at least
    /// partially visible on `output`. Excludes `exclude`; widgets, pinned, and
    /// fullscreen windows have no canvas snap rect, so `window_intersects_viewport_on`
    /// skips them.
    pub fn nearest_visible_window_on(
        &self,
        from_center: Point<f64, Logical>,
        output: &Output,
        exclude: Option<&Window>,
    ) -> Option<Window> {
        self.stage
            .windows()
            .filter_map(|w| w.client())
            .filter(|w| {
                exclude.is_none_or(|e| *w != e) && self.window_intersects_viewport_on(*w, output)
            })
            .min_by(|a, b| {
                let dist = |w: &Window| {
                    self.window_visual_center(w)
                        .map(|c| {
                            let dx = c.x - from_center.x;
                            let dy = c.y - from_center.y;
                            dx * dx + dy * dy
                        })
                        .unwrap_or(f64::INFINITY)
                };
                dist(a)
                    .partial_cmp(&dist(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .cloned()
    }

    /// Most-recent focus-history entry that is spatially related to `destroyed`:
    /// either a snap-cluster member (auto-placement snaps transients here) or
    /// a geometric overlap. Used to pick a "follow" target when no explicit
    /// `parent_surface()` link exists.
    ///
    /// Uses `stable_snap_rects` for `destroyed`'s rect when available — some
    /// clients (foot) shrink or reposition their surface during the destroy
    /// sequence, so the live geometry at this point may not reflect what the
    /// user last saw as the cluster.
    #[allow(clippy::mutable_key_type)]
    pub fn first_spatially_related_in_history(&self, departing: &StageWindow) -> Option<Window> {
        // Only a client has a surface to key the stable-rect cache on; a
        // stand-in's live rect is already its settled one.
        let cached_destroyed_rect = departing
            .client()
            .and_then(|w| w.wl_surface())
            .and_then(|s| self.stable_snap_rects.get(&s.id()).copied());
        let destroyed_rect = cached_destroyed_rect.or_else(|| self.snap_rect_for(departing))?;
        let related = self.spatial_relatives(departing, destroyed_rect);

        self.stage
            .focus_history()
            .iter()
            .filter_map(|w| w.client())
            .filter(|w| *departing != **w)
            .find(|w| related.contains(&StageWindow::Client((*w).clone())))
            .cloned()
    }

    /// Whether `target` is spatially related to the focused element, at their
    /// live frames. Nothing focused, or a focused element with no canvas frame
    /// (pinned), relates to nothing.
    ///
    /// `left_fullscreen` is a window this action took out of fullscreen. Until
    /// its client answers the exit it still commits the fullscreen size, so
    /// while the exit's recenter is owed it is measured at the size the exit
    /// configured instead, as `map_window_to_rule_point` does.
    pub fn related_to_focus(&self, target: &StageWindow, left_fullscreen: Option<&Window>) -> bool {
        let Some(focused) = self.focused_anchor_element() else {
            return false;
        };
        let Some(live) = self.snap_rect_for(&focused) else {
            return false;
        };
        let exit_unanswered = left_fullscreen.is_some_and(|w| {
            focused == *w
                && w.wl_surface()
                    .is_some_and(|s| self.pending_recenter.contains_key(&s.id()))
        });
        let frame = if exit_unanswered {
            self.reveal_frame(&focused).unwrap_or(live)
        } else {
            live
        };
        self.spatial_relatives(&focused, frame).contains(target)
    }

    /// The elements spatially related to `of` with its frame at `frame`: the
    /// members of its snap cluster and every element overlapping `frame`, `of`
    /// itself included.
    #[allow(clippy::mutable_key_type)]
    fn spatial_relatives(&self, of: &StageWindow, frame: SnapRect) -> HashSet<StageWindow> {
        let mut rects = self.all_windows_with_snap_rects();
        for (w, r) in &mut rects {
            if w == of {
                *r = frame;
            }
        }
        // Members may traverse through a suspended stand-in, so a client on the
        // far side of a stand-in it was snapped to still resolves as related.
        let mut related = driftwm::layout::cluster::cluster_of(of, &rects, self.config.snap_gap);
        related.extend(
            rects
                .into_iter()
                .filter(|(_, r)| frame.overlaps(r))
                .map(|(w, _)| w),
        );
        related
    }

    /// One Alt-Tab step: select the next window in the cycle and reveal it,
    /// leaving the session open. `false` when there is no window to step to.
    pub fn step_cycle(&mut self, backward: bool) -> bool {
        let anchor = self.cycle_anchor();
        let Some(window) = self
            .stage
            .cycle_step(backward, anchor.as_ref())
            .as_ref()
            .and_then(|w| w.client())
            .cloned()
        else {
            return false;
        };
        // Mark the focus change this navigate causes as cycle-initiated so
        // `focus_changed` freezes the history instead of committing.
        self.cycle_navigating = true;
        if self.whole_on_another_output(&window) {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            self.raise_and_focus(&window, serial);
            // As in `navigate_to_window_on`.
            self.hover_follows_camera = false;
        } else {
            self.reveal_element(&StageWindow::Client(window), RevealPan::Park(NavZoom::Keep));
        }
        self.cycle_navigating = false;
        true
    }

    /// End Alt-Tab cycling: commit the selected window to focus history.
    pub fn end_cycle(&mut self) {
        self.stage.end_cycle();
    }

    /// True if `window` is a real canvas window — not a widget (wallpaper
    /// layer, immovable), screen-pinned, fullscreen, or held back for a
    /// deferred adopt. The eligibility test for canvas operations: navigation,
    /// centering, fitting, snapping, zoom-to-fit, etc. A fullscreen window fills
    /// its own output and is parked at that output's camera origin, so it must
    /// never join another output's snap/cluster/fit geometry; a window awaiting
    /// its adopt is not drawn at all, so nothing may aim the camera or a
    /// placement at it.
    pub fn is_canvas_window<Q>(&self, window: &Q) -> bool
    where
        Q: WindowExt + WaylandFocus,
        StageWindow: PartialEq<Q>,
    {
        !window.is_widget()
            && !self.is_pinned(window)
            && !self.is_window_fullscreen(window)
            && !self.hidden_by_deferred_adopt(window)
    }

    /// [`Self::is_canvas_window`] with the widget immunity lifted where
    /// `widget = "movable"` says so: a movable widget is still canvas furniture —
    /// below windows, out of navigation and alt-tab — but its geometry is the
    /// user's to change, so drags, gestures, nudges and `msg resize` reach it.
    pub fn is_movable_window<Q>(&self, window: &Q) -> bool
    where
        Q: WindowExt + WaylandFocus,
        StageWindow: PartialEq<Q>,
    {
        !window.widget_is_immovable()
            && !self.is_pinned(window)
            && !self.is_window_fullscreen(window)
            && !self.hidden_by_deferred_adopt(window)
    }
}

#[cfg(test)]
mod tests {
    use super::{IN_VIEW_NOISE, in_view_noise};

    #[test]
    fn in_view_noise_is_the_floor_anywhere_in_range() {
        for camera in [0.0, -12345.678, 1.05e9, -1.05e9, 2.1e9] {
            for zoom in [1.0, 0.5, 0.001] {
                assert_eq!(
                    in_view_noise(camera, zoom),
                    IN_VIEW_NOISE,
                    "{camera} at {zoom}"
                );
            }
        }
    }

    #[test]
    fn in_view_noise_far_out_is_a_few_grid_steps_on_screen() {
        // The grid is 16 canvas px between 2^56 and 2^57.
        assert_eq!(in_view_noise(1e17, 1.0), 64.0);
        assert_eq!(in_view_noise(-1e17, 0.5), 32.0);
    }
}
