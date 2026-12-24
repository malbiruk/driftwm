use std::cell::RefCell;

use smithay::{
    desktop::Window,
    input::{
        SeatHandler,
        pointer::{ButtonEvent, GrabStartData, MotionEvent, PointerGrab, PointerInnerHandle},
        touch::{
            DownEvent, GrabStartData as TouchGrabStartData, MotionEvent as TouchMotionEvent,
            OrientationEvent, ShapeEvent, TouchGrab, TouchInnerHandle, UpEvent,
        },
    },
    output::Output,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{Logical, Point, Size},
    wayland::{compositor::with_states, seat::WaylandFocus, shell::xdg::SurfaceCachedState},
};

use smithay::input::pointer::CursorImageStatus;

use crate::state::{ClusterMember, ClusterResizeSnapshot, DriftWm, StageWindow, output_state};
use driftwm::canvas::{self, CanvasLoc, CanvasPos, Chrome, canvas_to_screen};
use driftwm::layout::snap::{SnapState, snap_resize_edges};

/// Smallest a suspended window's *visible frame* may be resized to — keeps the
/// chrome usable. Folded into the stand-in arm's `SizeConstraints` min so the
/// shared apply head floors it exactly like a client's declared minimum.
pub const MIN_SUSPENDED_SIZE: i32 = 120;

/// Client-declared size constraints captured once at grab start.
///
/// Both fields use smithay's convention: a value of `0` on any axis means
/// "unconstrained" on that axis. Read from `SurfaceCachedState::{min_size,
/// max_size}` on the xdg-toplevel.
#[derive(Clone, Copy, Debug, Default)]
pub struct SizeConstraints {
    pub min: Size<i32, Logical>,
    pub max: Size<i32, Logical>,
}

impl SizeConstraints {
    /// Snapshot constraints from the window's client at grab start. Cheap
    /// to clone; consumers should store this and clamp per motion tick
    /// instead of calling this in the inner loop.
    pub fn for_window(window: &Window) -> Self {
        let Some(toplevel) = window.toplevel() else {
            return Self::default();
        };
        let cached = with_states(toplevel.wl_surface(), |states| {
            *states.cached_state.get::<SurfaceCachedState>().current()
        });
        Self {
            min: cached.min_size,
            max: cached.max_size,
        }
    }

    /// Constraints for a suspended stand-in, which has no client to declare
    /// min/max. Its usable-chrome floor ([`MIN_SUSPENDED_SIZE`]) rides in as the
    /// minimum so the shared apply head clamps it exactly like a client minimum.
    ///
    /// The floor bounds the *visible* stand-in — what it keeps usable, the bar
    /// and its close button, is chrome — so `chrome` deflates it into the body
    /// space every other minimum lives in. The ceiling is the chrome buffer cap,
    /// in logical px: the stand-in's title bar is rasterized at its width and
    /// past the cap only stretches, and nothing needs a wider stand-in. It is
    /// also the largest stand-in a saved session restores
    /// (`valid_entry_geometry`).
    pub fn for_suspended(chrome: Chrome) -> Self {
        let cap = crate::decorations::MAX_BUFFER_EXTENT;
        Self {
            min: chrome.content_size(Size::from((MIN_SUSPENDED_SIZE, MIN_SUSPENDED_SIZE))),
            max: chrome.content_size(Size::from((cap, cap))),
        }
    }

    /// Clamp a requested size to `[min, max]` along each axis. Zero values
    /// on either bound are ignored (unconstrained). Also enforces a 1×1
    /// floor so clients never see nonsense geometry from a fast drag.
    pub fn clamp(&self, w: i32, h: i32) -> (i32, i32) {
        let mut cw = w.max(1);
        let mut ch = h.max(1);
        if self.min.w > 0 {
            cw = cw.max(self.min.w);
        }
        if self.min.h > 0 {
            ch = ch.max(self.min.h);
        }
        if self.max.w > 0 {
            cw = cw.min(self.max.w);
        }
        if self.max.h > 0 {
            ch = ch.min(self.max.h);
        }
        (cw, ch)
    }
}

/// Bend a freshly computed resize target back onto a locked aspect `ratio`
/// (width / height). The driving axis follows the active edges: a pure
/// horizontal edge drives width, a pure vertical edge drives height, and a
/// corner drives whichever axis moved farther from `initial` relative to the
/// ratio. The other axis is derived from the ratio. Client min/max clamping
/// happens afterwards and may bend the ratio at those bounds.
pub fn constrain_to_ratio(
    target: Size<i32, Logical>,
    initial: Size<i32, Logical>,
    ratio: f64,
    edges: xdg_toplevel::ResizeEdge,
) -> Size<i32, Logical> {
    let horizontal = has_left(edges) || has_right(edges);
    let vertical = has_top(edges) || has_bottom(edges);
    let width_drives = match (horizontal, vertical) {
        (true, false) => true,
        (false, true) => false,
        // Corner: pick the axis whose ratio-normalized delta is larger so the
        // driver stays fixed as the cursor crosses the ratio ray. Comparing raw
        // |dw| vs |dh| flips the driver off the ray and jumps the derived axis.
        _ => {
            let dw = (target.w - initial.w).abs() as i64;
            let dh = (target.h - initial.h).abs() as i64;
            dw * initial.h as i64 >= dh * initial.w as i64
        }
    };
    if width_drives {
        let h = (target.w as f64 / ratio).round() as i32;
        Size::from((target.w, h.max(1)))
    } else {
        let w = (target.h as f64 * ratio).round() as i32;
        Size::from((w.max(1), target.h))
    }
}

/// Locked aspect ratio (width / height) for a resize of `window`, or `None`.
/// `Some` when the window carries the `preserve_aspect_ratio` rule; taken from
/// its size at grab start.
pub fn locked_ratio_for(window: &Window, initial_window_size: Size<i32, Logical>) -> Option<f64> {
    let surface = window.wl_surface()?;
    if initial_window_size.w > 0
        && initial_window_size.h > 0
        && driftwm::config::applied_rule(&surface).is_some_and(|r| r.preserve_aspect_ratio)
    {
        Some(initial_window_size.w as f64 / initial_window_size.h as f64)
    } else {
        None
    }
}

/// Tracks the resize lifecycle for a window. Stored in the surface data map
/// (wrapped in `RefCell`) so that `compositor::commit()` can reposition
/// top/left-edge resizes.
#[derive(Default, Clone, Copy)]
pub enum ResizeState {
    #[default]
    Idle,
    Resizing {
        edges: xdg_toplevel::ResizeEdge,
        /// `Some` ⟹ pinned window: top/left-edge repositioning adjusts
        /// the pin site's `screen_pos` (output-relative) instead of the
        /// canvas loc.
        initial_screen_pos: Option<Point<i32, Logical>>,
        /// Size the last processed commit settled at. The settle compensates
        /// the dragged edge against this rather than against the grab-start
        /// size, so nothing here needs the grab's origin. It also gates the
        /// blur bump: `handle_resize_commit` bumps only when a commit changes
        /// this, so a continuously-repainting client under a held-still border
        /// doesn't re-blur every frosted window each repaint frame.
        last_committed_size: Size<i32, Logical>,
    },
    WaitingForLastCommit {
        edges: xdg_toplevel::ResizeEdge,
        initial_screen_pos: Option<Point<i32, Logical>>,
        last_committed_size: Size<i32, Logical>,
    },
}

pub struct ResizeGrab {
    start_data: GrabStartData<DriftWm>,
    /// The resized element as a `Send`-safe handle (a grab must be `Send`, so it
    /// can't hold a `StageWindow`/`Rc`). Re-resolved to a live `StageWindow`
    /// each motion tick; a failed resolve (client died, or a stand-in dismissed
    /// / adopted mid-resize) degrades the grab to a pass-through.
    target: ClusterMember,
    edges: xdg_toplevel::ResizeEdge,
    initial_window_location: CanvasLoc,
    initial_window_size: Size<i32, Logical>,
    last_window_size: Size<i32, Logical>,
    output: Output,
    /// Grab-start cursor position in *screen* space, paired with the zoom it was
    /// taken at. The resize applies measure the drag against these instead of a
    /// frozen canvas point, so a camera flight armed after the grab installed
    /// slides the canvas under a still anchor instead of reading as drag input.
    /// The move grab deliberately does the opposite — a held window rides the
    /// viewport.
    start_screen: Point<f64, Logical>,
    start_zoom: f64,
    last_clamped_location: Point<f64, Logical>,
    snap: SnapState,
    /// Declared min/max size, read once at grab start. Used to clamp
    /// `new_w`/`new_h` before snap + propagation — otherwise the primary
    /// visually freezes at its real minimum while cluster members keep sliding
    /// in response to `width_delta` that doesn't match reality. The stand-in
    /// arm folds its `MIN_SUSPENDED_SIZE` floor in here.
    constraints: SizeConstraints,
    /// Snapshot of the primary's cluster captured at grab start. Empty
    /// `members` + empty `exclude` for single-window resize (every cluster
    /// loop becomes a no-op, `snap_targets` behaves as pre-slice-2).
    cluster_resize: ClusterResizeSnapshot,
    /// `Some` ⟹ resizing a screen-pinned window: the size delta is taken in
    /// output-relative screen space (× zoom), there's no snap or cluster reflow,
    /// and top/left-edge repositioning targets `screen_pos`. Holds the
    /// window's `screen_pos` at grab start. Pinned resize is client-only.
    pinned_initial_screen_pos: Option<Point<i32, Logical>>,
    /// Touch grab start data, present only for touch-initiated resizes. Mirrors
    /// `MoveGrab`; [`Self::new_touch`] seeds `start_data` and the screen anchor
    /// from the touch point, so the pointer and touch paths share one resize
    /// core.
    touch_start: Option<TouchGrabStartData<DriftWm>>,
    /// Fingers down for a touch resize; the grab unsets when this reaches zero,
    /// so a stray finger doesn't leak out of grab routing.
    touch_slots: usize,
    /// `Some(w/h)` ⟹ the window carries `preserve_aspect_ratio`: the resize
    /// derives its non-driving axis from this ratio and skips edge snapping.
    /// Snapshotted from the window's size at grab start. Always `None` for a
    /// stand-in (the rule lookup needs a surface).
    locked_ratio: Option<f64>,
}

/// Project a canvas-space grab origin onto `output`'s screen space, returning it
/// with that output's zoom — the seed for [`ResizeGrab::start_screen`] and
/// [`ResizeGrab::start_zoom`].
fn resize_screen_anchor(
    output: &Output,
    location: Point<f64, Logical>,
) -> (Point<f64, Logical>, f64) {
    let (camera, zoom) = {
        let os = output_state(output);
        (os.camera, os.zoom)
    };
    (canvas_to_screen(CanvasPos(location), camera, zoom).0, zoom)
}

/// Check if `edges` includes a horizontal/vertical component via raw bit values.
/// ResizeEdge values: Top=1, Bottom=2, Left=4, Right=8, combinations are ORed.
pub fn has_top(edges: xdg_toplevel::ResizeEdge) -> bool {
    edges as u32 & 1 != 0
}
pub fn has_bottom(edges: xdg_toplevel::ResizeEdge) -> bool {
    edges as u32 & 2 != 0
}
pub fn has_left(edges: xdg_toplevel::ResizeEdge) -> bool {
    edges as u32 & 4 != 0
}
pub fn has_right(edges: xdg_toplevel::ResizeEdge) -> bool {
    edges as u32 & 8 != 0
}

impl PointerGrab<DriftWm> for ResizeGrab {
    fn motion(
        &mut self,
        data: &mut DriftWm,
        handle: &mut PointerInnerHandle<'_, DriftWm>,
        _focus: Option<(<DriftWm as SeatHandler>::PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // Resolved before the pinned branch so a dead pinned client stops
        // receiving configures. Never self-unsets on a failed resolve
        // (pointer-mutex reentrancy hazard).
        let Some(element) = self.target.resolve(&data.stage) else {
            handle.motion(data, None, event);
            return;
        };

        // Force pointer back if Phase 3 input routing crossed to another output.
        // event.location is in the wrong canvas space — use last valid position.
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
            return;
        }

        if self.pinned_initial_screen_pos.is_some() {
            if let StageWindow::Client(window) = &element {
                let (clamped, resized) = self.apply_pinned_resize(window, event.location);
                if resized {
                    data.end_element_animation(&element);
                }
                let clamped_event = MotionEvent {
                    location: clamped,
                    serial: event.serial,
                    time: event.time,
                };
                handle.motion(data, None, &clamped_event);
            } else {
                // Pinned targets are client-only at construction; keep the
                // dead arm a pass-through rather than swallowing motion.
                handle.motion(data, None, event);
            }
            return;
        }

        // Clamp pointer to the grab's output bounds.
        let (camera, zoom) = {
            let os = crate::state::output_state(&self.output);
            (os.camera, os.zoom)
        };
        let output_size = crate::state::output_logical_size(&self.output);
        let screen = canvas_to_screen(CanvasPos(event.location), camera, zoom).0;
        let clamped_screen: Point<f64, Logical> = (
            screen.x.clamp(0.0, output_size.w as f64 - 1.0),
            screen.y.clamp(0.0, output_size.h as f64 - 1.0),
        )
            .into();
        let clamped = canvas::screen_to_canvas(canvas::ScreenPos(clamped_screen), camera, zoom).0;
        self.last_clamped_location = clamped;

        self.apply_resize(data, &element, clamped);

        // Warp pointer to clamped position so it visually stops at output edge.
        let clamped_event = MotionEvent {
            location: clamped,
            serial: event.serial,
            time: event.time,
        };
        handle.motion(data, None, &clamped_event);
    }

    fn button(
        &mut self,
        data: &mut DriftWm,
        handle: &mut PointerInnerHandle<'_, DriftWm>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if handle.current_pressed().is_empty() {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn unset(&mut self, data: &mut DriftWm) {
        match &self.target {
            // A client resize arms the commit-time reposition via
            // `WaitingForLastCommit`; a stand-in has no client to configure, so
            // persist its settled size on the session-store debounce instead,
            // and balance the grab-target entry its install armed (a client's
            // resize is witnessed by the surface's own `ResizeState`).
            ClusterMember::Client(_) => {
                self.finalize(data);
                // A client resize is on no grab-target list, so nothing above
                // hands back a view move this grab held off — the stand-in arm's
                // disarm does that for itself.
                data.flush_deferred_views();
                // The settled size (and the commit-time reposition that follows
                // it) is durable — persist it on the session-store debounce.
                data.session_store_mark_dirty();
            }
            ClusterMember::Suspended(id) => {
                data.disarm_interactive_move(id);
                data.session_store_mark_dirty();
            }
        }
        // Common to both arms: refresh every resolved member's stable snap rect
        // so a later close can reconstruct the cluster. The client primary's own
        // refresh stays in `handle_resize_commit`.
        for member in &self.cluster_resize.members {
            if let Some(element) = member.window.resolve(&data.stage) {
                data.refresh_stable_snap_rect(&element);
            }
        }
        // Reset the resize-edge cursor. Plain field writes only — calling into
        // `PointerHandle` from `unset` is the pointer-mutex reentrancy hazard.
        // Direct default write (not `MoveGrab`'s deferred resync): resize always
        // sets `grab_cursor`, so the resync flush gate wouldn't fire and the
        // resize icon would stick.
        data.cursor.grab_cursor = false;
        data.cursor.cursor_status = CursorImageStatus::default_named();
    }

    crate::grabs::forward_pointer_grab_methods!();
}

impl ResizeGrab {
    /// Wind down a *client* resize: drop the Wayland `Resizing` state, keep the
    /// size the user chose as the window's own, and arm the commit-time
    /// reposition (`WaitingForLastCommit`) so a top/left-edge resize keeps its
    /// opposite edge fixed (see `handle_resize_commit`). Runs from `unset`, so
    /// the mouse button-release and the gesture-end paths finalize identically
    /// — gestures deliver no button release. No-op for a stand-in (no client
    /// surface to configure).
    fn finalize(&self, data: &mut DriftWm) {
        let ClusterMember::Client(window) = &self.target else {
            return;
        };
        // From the release, not the client's answer: a fit, fill or fullscreen
        // in between would otherwise hand back the size from before the resize.
        if self.last_window_size != self.initial_window_size && !data.placement_owns_size(window) {
            data.stage.set_restore_size(window, self.last_window_size);
        }
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Resizing);
            });
            toplevel.send_pending_configure();
        }

        // Waiting without a size to wait for, a pin that holds an edge would take
        // the next size the app gives itself for the hand's. An app can still draw
        // a size from the middle of the drag after acking the last one.
        let nothing_asked = self.last_window_size == self.initial_window_size
            && window.geometry().size == self.initial_window_size
            && data
                .stage
                .pin_of(window)
                .is_some_and(|site| site.edge.is_some())
            && !crate::state::owes_last_size(window);
        if let Some(surface) = window.wl_surface().map(|s| s.into_owned()) {
            with_states(&surface, |states| {
                let cell = states
                    .data_map
                    .get_or_insert(|| RefCell::new(ResizeState::Idle));
                if nothing_asked {
                    cell.replace(ResizeState::Idle);
                    return;
                }
                // Carry the size the resize actually last committed at into the
                // waiting state, so the settle commit still bumps blur even for
                // a drag that ended back at its exact initial size (re-seeding
                // from `initial_window_size` would miss that bump).
                let last_committed_size = match *cell.borrow() {
                    ResizeState::Resizing {
                        last_committed_size,
                        ..
                    }
                    | ResizeState::WaitingForLastCommit {
                        last_committed_size,
                        ..
                    } => last_committed_size,
                    ResizeState::Idle => self.initial_window_size,
                };
                cell.replace(ResizeState::WaitingForLastCommit {
                    edges: self.edges,
                    initial_screen_pos: self.pinned_initial_screen_pos,
                    last_committed_size,
                });
            });
        }
        if nothing_asked {
            data.schedule_deferred_adoptions();
        }
    }

    /// Pointer resize grab. The screen anchor reads `output`'s live camera and
    /// zoom, so build this after `begin_client_resize` / `arm_interactive_move`
    /// cancels any flight, and pass the output the grab works on (the pin's
    /// output for a screen-pinned window, which is not always the active one).
    /// `constraints` and `locked_ratio` come from the caller because a stand-in
    /// has no client to read them from (see [`MIN_SUSPENDED_SIZE`]).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        start_data: GrabStartData<DriftWm>,
        target: impl Into<ClusterMember>,
        edges: xdg_toplevel::ResizeEdge,
        initial_window_location: CanvasLoc,
        initial_window_size: Size<i32, Logical>,
        output: Output,
        constraints: SizeConstraints,
        cluster_resize: ClusterResizeSnapshot,
        pinned_initial_screen_pos: Option<Point<i32, Logical>>,
        locked_ratio: Option<f64>,
    ) -> Self {
        let (start_screen, start_zoom) = resize_screen_anchor(&output, start_data.location);
        Self {
            last_clamped_location: start_data.location,
            start_data,
            target: target.into(),
            edges,
            initial_window_location,
            initial_window_size,
            last_window_size: initial_window_size,
            output,
            start_screen,
            start_zoom,
            snap: SnapState::default(),
            constraints,
            cluster_resize,
            pinned_initial_screen_pos,
            touch_start: None,
            touch_slots: 0,
            locked_ratio,
        }
    }

    /// Touch-initiated resize (see [`Self::new`]): the touch point is the grab
    /// start, and `slots` is the fingers already down. The edge is fixed at grab
    /// start, chosen by where the fingers landed.
    #[allow(clippy::too_many_arguments)]
    pub fn new_touch(
        touch_start: TouchGrabStartData<DriftWm>,
        target: impl Into<ClusterMember>,
        edges: xdg_toplevel::ResizeEdge,
        initial_window_location: CanvasLoc,
        initial_window_size: Size<i32, Logical>,
        output: Output,
        constraints: SizeConstraints,
        slots: usize,
        cluster_resize: ClusterResizeSnapshot,
        pinned_initial_screen_pos: Option<Point<i32, Logical>>,
        locked_ratio: Option<f64>,
    ) -> Self {
        let start_data = GrabStartData {
            focus: None,
            button: 0,
            location: touch_start.location,
        };
        Self {
            touch_start: Some(touch_start),
            touch_slots: slots,
            ..Self::new(
                start_data,
                target,
                edges,
                initial_window_location,
                initial_window_size,
                output,
                constraints,
                cluster_resize,
                pinned_initial_screen_pos,
                locked_ratio,
            )
        }
    }

    /// Screen-pinned resize step: size delta in output-relative screen space,
    /// no snap / cluster. Top/left-edge repositioning of `screen_pos` happens
    /// at commit (handle_resize_commit), mirroring the canvas path. Returns the
    /// clamped canvas-space location the caller forwards, and whether this step
    /// actually drove the size — the caller ends a fought animation off that
    /// (see `drag_map_window`). Shared by the pointer and touch resize paths;
    /// pinned resize is client-only, so `window` is always the resolved client.
    fn apply_pinned_resize(
        &mut self,
        window: &Window,
        location: Point<f64, Logical>,
    ) -> (Point<f64, Logical>, bool) {
        let (camera, zoom) = {
            let os = crate::state::output_state(&self.output);
            (os.camera, os.zoom)
        };
        let output_size = crate::state::output_logical_size(&self.output);
        let screen = canvas_to_screen(CanvasPos(location), camera, zoom).0;
        let clamped_screen: Point<f64, Logical> = (
            screen.x.clamp(0.0, output_size.w as f64 - 1.0),
            screen.y.clamp(0.0, output_size.h as f64 - 1.0),
        )
            .into();
        self.last_clamped_location =
            canvas::screen_to_canvas(canvas::ScreenPos(clamped_screen), camera, zoom).0;

        let delta = clamped_screen - self.start_screen;

        let mut new_w = self.initial_window_size.w;
        let mut new_h = self.initial_window_size.h;
        if has_left(self.edges) {
            new_w -= delta.x as i32;
        } else if has_right(self.edges) {
            new_w += delta.x as i32;
        }
        if has_top(self.edges) {
            new_h -= delta.y as i32;
        } else if has_bottom(self.edges) {
            new_h += delta.y as i32;
        }
        (new_w, new_h) = self.bend_to_locked_ratio(new_w, new_h);
        let (new_w, new_h) = self.constraints.clamp(new_w, new_h);
        let new_size = Size::from((new_w, new_h));
        let resized = new_size != self.last_window_size;
        if resized {
            self.last_window_size = new_size;
            if let Some(toplevel) = window.toplevel() {
                toplevel.with_pending_state(|state| {
                    state.size = Some(new_size);
                    state.states.set(xdg_toplevel::State::Resizing);
                });
                toplevel.send_pending_configure();
            }
        }
        (self.last_clamped_location, resized)
    }

    /// Bend `(w, h)` onto the locked aspect ratio if the window carries one,
    /// returning the adjusted size (a no-op otherwise). Applied before clamp and
    /// snap so the ratio-derived axis stays consistent with the clamped size.
    fn bend_to_locked_ratio(&self, w: i32, h: i32) -> (i32, i32) {
        let Some(ratio) = self.locked_ratio else {
            return (w, h);
        };
        let s = constrain_to_ratio(
            Size::from((w, h)),
            self.initial_window_size,
            ratio,
            self.edges,
        );
        (s.w, s.h)
    }

    /// `w` x `h` with each edge the drag moves stopped where the fence lets it
    /// go from where the grab last asked for it. A top or left drag writes the
    /// stage position only when the client commits, so the edges come from the
    /// grab's start and its last request, never the stage. The derived axis of
    /// a locked ratio moves an edge too, so a cut is bent back onto the ratio by
    /// shrinking the other axis. A minimum size wins over the fence.
    fn fence_edges(&self, data: &DriftWm, element: &StageWindow, w: i32, h: i32) -> (i32, i32) {
        let Some(rect) = data.fence_bounds() else {
            return (w, h);
        };
        let Chrome { bar, border } = data.element_chrome(element);
        let (bar, border) = (f64::from(bar), f64::from(border));
        let loc = self.initial_window_location;
        let initial = self.initial_window_size.to_f64();
        let last = self.last_window_size.to_f64();
        let (w, h) = (f64::from(w), f64::from(h));
        let fenced_w = if has_left(self.edges) {
            let right_anchor = loc.x() + initial.w - border;
            right_anchor
                - canvas::inward(
                    rect.left,
                    rect.right,
                    right_anchor - last.w,
                    right_anchor - w,
                )
        } else {
            let left_anchor = loc.x() + border;
            canvas::inward(rect.left, rect.right, left_anchor + last.w, left_anchor + w)
                - left_anchor
        };
        let fenced_h = if has_top(self.edges) {
            let bottom_anchor = loc.y() + initial.h - bar - border;
            bottom_anchor
                - canvas::inward(
                    rect.top,
                    rect.bottom,
                    bottom_anchor - last.h,
                    bottom_anchor - h,
                )
        } else {
            let top_anchor = loc.y() + border;
            canvas::inward(rect.top, rect.bottom, top_anchor + last.h, top_anchor + h) - top_anchor
        };
        let (mut fw, mut fh) = (fenced_w as i32, fenced_h as i32);
        if (fenced_w, fenced_h) == (w, h) {
            return (fw, fh);
        }
        if let Some(ratio) = self.locked_ratio {
            if f64::from(fw) > f64::from(fh) * ratio {
                fw = (f64::from(fh) * ratio).round() as i32;
            } else {
                fh = (f64::from(fw) / ratio).round() as i32;
            }
        }
        self.constraints.clamp(fw, fh)
    }

    /// The size the primary may take with every member its cascade moves
    /// ending where the fence lets it go. The members are re-placed from their
    /// start on every tick, so a fence on them would be undone by the next one:
    /// the primary's size is what stops. Each try only resolves the shifts; the
    /// bonds the size taken forms are recorded by the apply after it.
    ///
    /// An axis that still overshoots after the tries keeps the size last given
    /// on that axis alone: the other one follows the pointer.
    fn fence_cascade(&self, data: &DriftWm, w: i32, h: i32) -> (i32, i32) {
        if data.fence_bounds().is_none() || self.cluster_resize.members.is_empty() {
            return (w, h);
        }
        let (mut w, mut h) = (w, h);
        for _ in 0..4 {
            let over = self.cascade_overshoot(data, w, h);
            if over == Point::default() {
                return (w, h);
            }
            (w, h) = self
                .constraints
                .clamp(w - over.x.ceil() as i32, h - over.y.ceil() as i32);
        }
        let over = self.cascade_overshoot(data, w, h);
        let last = self.last_window_size;
        (
            if over.x > 0.0 { last.w } else { w },
            if over.y > 0.0 { last.h } else { h },
        )
    }

    /// How far, on each axis, the members the cascade moves for a primary of
    /// `w` x `h` would end past where the fence lets them go.
    fn cascade_overshoot(&self, data: &DriftWm, w: i32, h: i32) -> Point<f64, Logical> {
        let mut over = Point::<f64, Logical>::default();
        let Some(rect) = data.fence_bounds() else {
            return over;
        };
        let (shifts, _) = self.cluster_resize.resolve_shifts(
            &data.stage,
            w - self.initial_window_size.w,
            h - self.initial_window_size.h,
            data.config.snap_gap,
        );
        for (i, (dx, dy)) in shifts {
            let m = &self.cluster_resize.members[i];
            let Some(pos) = m
                .window
                .resolve(&data.stage)
                .and_then(|e| data.stage.position_of(&e))
            else {
                continue;
            };
            let start = Point::from((m.initial_rect.x_low, m.initial_rect.y_low));
            let size = Size::from((
                m.initial_rect.x_high - m.initial_rect.x_low,
                m.initial_rect.y_high - m.initial_rect.y_low,
            ));
            let want = start + Point::from((f64::from(dx), f64::from(dy)));
            let past = want - rect.inward_frame(start + (pos - m.initial_pos), want, size);
            over.x = over.x.max(past.x.abs());
            over.y = over.y.max(past.y.abs());
        }
        over
    }

    /// Apply a resize for canvas (non-pinned) windows from a canvas-space
    /// pointer/finger `location`, cascading to cluster members. Shared by the
    /// pointer and touch resize paths and by both target arms; the caller
    /// passes the element resolved for this tick.
    fn apply_resize(
        &mut self,
        data: &mut DriftWm,
        element: &StageWindow,
        location: Point<f64, Logical>,
    ) {
        let (camera, zoom) = {
            let os = output_state(&self.output);
            (os.camera, os.zoom)
        };
        // Measured screen-to-screen against a frozen screen anchor, then scaled
        // back to canvas units by the zoom the grab started at. The live zoom
        // would rescale the whole drag whenever a zoom flight moved it, which is
        // the same defect one axis over.
        let screen_delta =
            canvas_to_screen(CanvasPos(location), camera, zoom).0 - self.start_screen;
        let delta = Point::<f64, Logical>::from((
            screen_delta.x / self.start_zoom,
            screen_delta.y / self.start_zoom,
        ));

        let mut new_w = self.initial_window_size.w;
        let mut new_h = self.initial_window_size.h;

        if has_left(self.edges) {
            new_w -= delta.x as i32;
        } else if has_right(self.edges) {
            new_w += delta.x as i32;
        }
        if has_top(self.edges) {
            new_h -= delta.y as i32;
        } else if has_bottom(self.edges) {
            new_h += delta.y as i32;
        }

        (new_w, new_h) = self.bend_to_locked_ratio(new_w, new_h);

        // Clamp to declared min/max (also enforces the per-axis floor; the
        // stand-in arm's constraints fold `MIN_SUSPENDED_SIZE` in here).
        // Applied before snap and cluster propagation so both see the same
        // clamped new_w/new_h — otherwise width_delta keeps growing past the
        // real minimum while the primary visually freezes and cluster members
        // slide off into empty space.
        let (nw, nh) = self.constraints.clamp(new_w, new_h);
        new_w = nw;
        new_h = nh;

        // Snap active resize edges to nearby windows. Skipped under a locked
        // ratio: snapping one axis would fight the ratio-derived axis.
        if data.config.snap_enabled && self.locked_ratio.is_none() {
            #[allow(clippy::mutable_key_type)]
            let excludes = self.cluster_resize.exclude_set(&data.stage);
            let (others, self_bar, self_bw) = data.snap_targets(element, &excludes);

            snap_resize_edges(
                &mut self.snap,
                self.edges as u32,
                (
                    self.initial_window_location.x(),
                    self.initial_window_location.y(),
                ),
                (self.initial_window_size.w, self.initial_window_size.h),
                self_bar,
                self_bw,
                &mut new_w,
                &mut new_h,
                &others,
                zoom,
                data.config.snap_gap,
                data.config.snap_distance,
                data.config.snap_break_force,
                data.config.snap_corners,
            );
        }

        // After the snap, which stays engaged underneath and returns its stored
        // target until the pointer breaks away.
        (new_w, new_h) = self.fence_edges(data, element, new_w, new_h);
        if self.locked_ratio.is_none() {
            (new_w, new_h) = self.fence_cascade(data, new_w, new_h);
        }

        // A locked ratio drives the non-dragged axis geometrically; the cluster
        // snapshot only classified members against the dragged edges, so
        // propagating shifts would grow that derived axis into unclassified
        // neighbors. Treat a ratio-locked resize as single-window. Shifts run
        // every tick (not gated on size change): a member dying mid-tick can
        // reflow the cascade while the primary's size holds constant.
        let moved_members = if self.locked_ratio.is_none() {
            self.cluster_resize.apply_member_shifts(
                &mut data.stage,
                &mut data.pending_recenter,
                element,
                self.initial_window_size,
                new_w,
                new_h,
                data.config.snap_gap,
            )
        } else {
            Vec::new()
        };
        // A member is not under `interactive_move` — only the grab's own target
        // is — so nothing stopped an entry from being armed on it, and the shift
        // above has just taken its geometry away from that entry.
        let members_moved = !moved_members.is_empty();
        for member in moved_members {
            data.end_element_animation(&member);
        }
        // The shifts re-map a stand-in among the members, which raises it.
        data.raise_covered_front_windows();

        let new_size = Size::from((new_w, new_h));
        // Computed before the per-arm tail, which updates `last_window_size`:
        // reading the check afterwards would always be false and the blur bump
        // below would never fire.
        let size_progressed = new_size != self.last_window_size;
        if size_progressed {
            // The drag owns the geometry from the first tick that moves it, not
            // from the first motion event — see `drag_map_window`.
            data.end_element_animation(element);
            self.last_window_size = new_size;
            match element {
                StageWindow::Client(window) => {
                    if let Some(toplevel) = window.toplevel() {
                        toplevel.with_pending_state(|state| {
                            state.size = Some(new_size);
                            state.states.set(xdg_toplevel::State::Resizing);
                        });
                        toplevel.send_pending_configure();
                    }
                }
                // A stand-in has no client to configure: write the size `Cell`
                // and reposition so a left/top drag keeps the opposite edge
                // fixed; the render pass rebuilds its chrome from the new size.
                StageWindow::Suspended(s) => {
                    let mut shift = Point::<i32, Logical>::default();
                    if has_left(self.edges) {
                        shift.x = self.initial_window_size.w - new_w;
                    }
                    if has_top(self.edges) {
                        shift.y = self.initial_window_size.h - new_h;
                    }
                    s.size.set(new_size);
                    data.map_window(element.clone(), self.initial_window_location + shift, false);
                }
            }
        }

        // Frost above a resized primary or a cascade-shifted neighbor would go
        // stale otherwise: the elements-below hash is identity-based, so
        // `blur_geometry_generation` is the only below-geometry signal for a
        // static background. The `members_moved` term covers a member reflowing
        // on a size-constant tick.
        if size_progressed || members_moved {
            data.render.blur_geometry_generation += 1;
        }
    }
}

impl TouchGrab<DriftWm> for ResizeGrab {
    fn down(
        &mut self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        _focus: Option<(<DriftWm as SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        event: &DownEvent,
    ) {
        // Extra fingers during a touch resize are ignored — single-window only.
        self.touch_slots += 1;
        handle.down(data, None, event);
    }

    fn up(
        &mut self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        event: &UpEvent,
    ) {
        handle.up(data, event);
        self.touch_slots = self.touch_slots.saturating_sub(1);
        // Keep the grab alive until every finger lifts so stray fingers don't
        // leak out of grab routing; `unset` finalizes the resize.
        if self.touch_slots == 0 {
            handle.unset_grab(self, data);
        }
    }

    fn motion(
        &mut self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        _focus: Option<(<DriftWm as SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        event: &TouchMotionEvent,
    ) {
        if event.slot != self.touch_start.as_ref().expect("touch resize grab").slot {
            handle.motion(data, None, event);
            return;
        }
        let Some(element) = self.target.resolve(&data.stage) else {
            handle.motion(data, None, event);
            return;
        };
        if self.pinned_initial_screen_pos.is_some() {
            if let StageWindow::Client(window) = &element {
                let (clamped, resized) = self.apply_pinned_resize(window, event.location);
                if resized {
                    data.end_element_animation(&element);
                }
                let clamped_event = TouchMotionEvent {
                    slot: event.slot,
                    location: clamped,
                    time: event.time,
                };
                handle.motion(data, None, &clamped_event);
            } else {
                // Pinned targets are client-only at construction; keep the
                // dead arm a pass-through rather than swallowing motion.
                handle.motion(data, None, event);
            }
            return;
        }
        self.apply_resize(data, &element, event.location);
        handle.motion(data, None, event);
    }

    fn frame(&mut self, data: &mut DriftWm, handle: &mut TouchInnerHandle<'_, DriftWm>) {
        handle.frame(data);
    }

    fn cancel(&mut self, data: &mut DriftWm, handle: &mut TouchInnerHandle<'_, DriftWm>) {
        handle.cancel(data);
        handle.unset_grab(self, data);
    }

    fn shape(
        &mut self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        event: &ShapeEvent,
    ) {
        handle.shape(data, event);
    }

    fn orientation(
        &mut self,
        data: &mut DriftWm,
        handle: &mut TouchInnerHandle<'_, DriftWm>,
        event: &OrientationEvent,
    ) {
        handle.orientation(data, event);
    }

    fn start_data(&self) -> &TouchGrabStartData<DriftWm> {
        self.touch_start.as_ref().expect("touch resize grab")
    }

    fn unset(&mut self, data: &mut DriftWm) {
        // Touch never set the grab cursor (it's hidden during touch), so don't
        // reset `cursor_status` — that field is client-owned and clobbering it
        // would lose the app's shape when the pointer next reappears.
        match &self.target {
            ClusterMember::Client(_) => {
                self.finalize(data);
                data.session_store_mark_dirty();
            }
            ClusterMember::Suspended(id) => {
                data.disarm_interactive_move(id);
                data.session_store_mark_dirty();
            }
        }
        for member in &self.cluster_resize.members {
            if let Some(element) = member.window.resolve(&data.stage) {
                data.refresh_stable_snap_rect(&element);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Initial 200×100 → locked ratio 2.0 (width / height).
    fn constrained(target: (i32, i32), edges: xdg_toplevel::ResizeEdge) -> (i32, i32) {
        let s = constrain_to_ratio(Size::from(target), Size::from((200, 100)), 2.0, edges);
        (s.w, s.h)
    }

    #[test]
    fn horizontal_edge_drives_width() {
        assert_eq!(
            constrained((300, 100), xdg_toplevel::ResizeEdge::Right),
            (300, 150)
        );
        assert_eq!(
            constrained((80, 100), xdg_toplevel::ResizeEdge::Left),
            (80, 40)
        );
    }

    #[test]
    fn vertical_edge_drives_height() {
        assert_eq!(
            constrained((200, 300), xdg_toplevel::ResizeEdge::Bottom),
            (600, 300)
        );
        assert_eq!(
            constrained((200, 40), xdg_toplevel::ResizeEdge::Top),
            (80, 40)
        );
    }

    #[test]
    fn corner_drives_axis_with_larger_delta() {
        // Height moved farther (200 vs 60) → height drives.
        assert_eq!(
            constrained((260, 300), xdg_toplevel::ResizeEdge::BottomRight),
            (600, 300)
        );
        // Width moved farther (200 vs 20) → width drives.
        assert_eq!(
            constrained((400, 120), xdg_toplevel::ResizeEdge::BottomRight),
            (400, 200)
        );
    }

    #[test]
    fn corner_drag_stays_continuous_across_the_ratio_ray() {
        // BottomRight drag on the 2:1 window: crossing the ratio ray flips the
        // driving axis, but the derived width must move a few px, not jump ~100px.
        let below = constrained((300, 199), xdg_toplevel::ResizeEdge::BottomRight);
        let above = constrained((300, 201), xdg_toplevel::ResizeEdge::BottomRight);
        assert_eq!(below, (398, 199));
        assert_eq!(above, (402, 201));
        assert!((above.0 - below.0).abs() <= 8);
    }
}
