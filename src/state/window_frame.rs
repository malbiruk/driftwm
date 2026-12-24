//! Window frame geometry: resolving the [`Chrome`] an element wears, and the
//! conversions between a content top-left and the visual center of the frame
//! that chrome surrounds.
//!
//! [`visual_frame_center`] and [`frame_loc_for_center`] are inverses, shared by
//! navigation, fit, fill, and the fullscreen-exit settle so the formula cannot
//! drift between them.

use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Size};
use smithay::wayland::seat::WaylandFocus;

use driftwm::canvas::{CanvasLoc, CanvasRect, Chrome};
use driftwm::config::{AppliedWindowRule, DecorationMode, OpenedDecoration};
use driftwm::layout::snap::SnapRect;
use driftwm::window_ext::{WindowExt, decoration_mode_to_wire};

use crate::grabs::ResizeState;

use super::{DriftWm, StageWindow};

/// See [`DriftWm::decoration_undo_plan`].
pub(crate) struct DecorationUndo {
    pub worn: SnapRect,
    pub opened: SnapRect,
    /// Whether the window opened without our bar.
    pub csd: bool,
}

/// Mutate the window's stored rule in place, creating it if the window has none.
fn update_applied_rule(
    surface: &WlSurface,
    f: impl FnOnce(&mut driftwm::config::AppliedWindowRule),
) {
    smithay::wayland::compositor::with_states(surface, |states| {
        states.data_map.insert_if_missing_threadsafe(|| {
            std::sync::Mutex::new(driftwm::config::AppliedWindowRule::default())
        });
        let rule = states
            .data_map
            .get::<std::sync::Mutex<driftwm::config::AppliedWindowRule>>()
            .unwrap();
        f(&mut rule.lock().unwrap());
    });
}

impl DriftWm {
    pub fn window_ssd_bar<W: WaylandFocus + WindowExt>(&self, window: &W) -> i32 {
        // Every stand-in draws the same textless bar (a CSD-origin one shrinks
        // its body under it), so a suspended element always carries the bar
        // height regardless of origin.
        if window.is_suspended() {
            return self.config.decorations.title_bar_height;
        }
        window
            .wl_surface()
            .filter(|s| {
                self.decorations
                    .contains_key(&crate::decorations::DecorationKey::Surface(s.id()))
            })
            .map_or(0, |_| self.config.decorations.title_bar_height)
    }

    /// Switch `window` to `mode`, or back to the mode it opened with when it is
    /// already shown in `mode`. All three modes are `ServerSide` on the wire, so
    /// the client is not told. Content keeps its canvas position and size, so a
    /// snapped cluster follows the frame. The switch lives in the stored rule
    /// until the window closes. What outlives the window records it switched
    /// back, or as worn where [`Self::decoration_undo_plan`] refuses the way
    /// back.
    pub fn toggle_window_decoration(&mut self, window: &Window, mode: DecorationMode) {
        use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;

        let Some(surface) = window.wl_surface().map(|s| s.into_owned()) else {
            return;
        };
        let current = self.shown_decoration_mode(window, &surface);
        if current == DecorationMode::Client || mode == DecorationMode::Client {
            return;
        }
        let applied = driftwm::config::applied_rule(&surface);
        let opened = applied
            .as_ref()
            .and_then(|r| r.opened_decoration.clone())
            .unwrap_or_else(|| OpenedDecoration {
                mode: current.clone(),
                rule: applied.as_ref().and_then(|r| r.decoration.clone()),
            });
        let new = if current == mode {
            opened.mode.clone()
        } else {
            mode
        };
        if new == current {
            return;
        }
        let back_to_opened = new == opened.mode;
        let shows_bar = if back_to_opened {
            self.opened_shows_bar(window, &opened)
        } else {
            new == DecorationMode::Server
        };
        // Our bar over the app's own would show two.
        if shows_bar
            && !back_to_opened
            && window.toplevel().is_some_and(|t| {
                t.with_pending_state(|s| s.decoration_mode) == Some(Mode::ClientSide)
            })
        {
            return;
        }
        // A bar needs a sized window; bail before the rule write so the rule
        // and the decorations map cannot disagree.
        let width = window.geometry().size.w;
        if shows_bar && width <= 0 {
            return;
        }

        let rule = if back_to_opened {
            opened.rule.clone()
        } else {
            Some(new)
        };
        let element = StageWindow::Client(window.clone());
        let frames = self
            .snap_rect_for(&element)
            .zip(self.stage.position_of(window))
            .map(|(old_rect, loc)| {
                let content = CanvasRect::new(loc, window.geometry().size);
                let new_rect = self.frame_with(content, shows_bar, applied.as_ref(), rule.as_ref());
                (old_rect, new_rect)
            });
        update_applied_rule(&surface, |r| {
            r.decoration = rule;
            r.opened_decoration = if back_to_opened { None } else { Some(opened) };
        });

        let key = crate::decorations::DecorationKey::Surface(surface.id());
        if shows_bar {
            self.decorations.insert(
                key.clone(),
                crate::decorations::WindowDecoration::new(width, true, &self.config.decorations),
            );
        } else {
            self.decorations.remove(&key);
        }
        self.render.border_cache.remove(&key);
        self.render.shadow_cache.remove(&key);

        // With no room for the whole cluster at the fence, the frame grows over
        // its neighbours; the window itself stays put whatever its frame does.
        if let Some((old_rect, new_rect)) = frames
            && self.cluster_push_fits(window, old_rect, new_rect)
        {
            self.shift_fit_cluster(window, old_rect, new_rect, None);
        }
        self.refresh_stable_snap_rect(&element);
        self.session_store_mark_dirty();
        self.mark_all_dirty();
    }

    /// Whether a move or resize grab is live. One re-places its cluster from
    /// where it started on every motion, so a frame change made under it has
    /// its neighbours' follow undone by the next motion.
    ///
    /// Read from the grabs' own records, never a seat handle: touch bindings
    /// run inside smithay's touch grab callbacks, which hold the handle's lock.
    /// A client resize counts only while `Resizing`: after the release its
    /// settle moves the window alone, and can wait on the client indefinitely.
    pub(crate) fn move_or_resize_grab_is_live(&self) -> bool {
        !self.interactive_move.is_empty()
            || self.stage.windows().any(|w| {
                w.wl_surface().is_some_and(|s| {
                    smithay::wayland::compositor::with_states(&s, |states| {
                        states
                            .data_map
                            .get::<std::cell::RefCell<ResizeState>>()
                            .is_some_and(|r| matches!(*r.borrow(), ResizeState::Resizing { .. }))
                    })
                })
            })
    }

    /// Whether going back to the mode `window` opened with shows our bar: the
    /// bar it opened with, unless the app has since asked to draw its own and
    /// the decoration handler would take ours away for that, as it does for a
    /// window with no `decoration` rule. A wire mode the app never set, or one
    /// an unmap has wiped, keeps the bar.
    fn opened_shows_bar(&self, window: &Window, opened: &OpenedDecoration) -> bool {
        use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;

        let bar_given_up = opened.rule.is_none()
            && self.config.decorations.default_mode != DecorationMode::Server
            && window.toplevel().is_some_and(|t| {
                t.with_pending_state(|s| s.decoration_mode) == Some(Mode::ClientSide)
            });
        opened.mode == DecorationMode::Server && !bar_given_up
    }

    /// How to capture `window`, content at `content`, for something that
    /// outlives it (a stand-in, the session file) as if its decoration toggle
    /// had been undone first: the frame it wears, the frame it opened with, and
    /// whether that one has our bar. Its neighbours follow from the one frame to
    /// the other, through [`Self::shift_fit_cluster`] or, with nothing moved,
    /// [`Self::cluster_shift_plan`]. `None` captures it as worn: it carries no
    /// toggle, or the way back would be refused: it is fit or filled.
    ///
    /// The worn frame is read from the stored rule, never the decorations map,
    /// which a client tearing down may already have changed.
    pub(crate) fn decoration_undo_plan(
        &self,
        window: &Window,
        content: CanvasRect,
    ) -> Option<DecorationUndo> {
        let surface = window.wl_surface()?;
        let applied = driftwm::config::applied_rule(&surface)?;
        let opened = applied.opened_decoration.as_ref()?;
        if self.stage.is_fit(window) || self.stage.is_fill(window) {
            return None;
        }
        let worn = self.frame_with(
            content,
            applied.decoration == Some(DecorationMode::Server),
            Some(&applied),
            applied.decoration.as_ref(),
        );
        let opened_bar = self.opened_shows_bar(window, opened);
        let opened_frame =
            self.frame_with(content, opened_bar, Some(&applied), opened.rule.as_ref());
        Some(DecorationUndo {
            worn,
            opened: opened_frame,
            csd: !opened_bar,
        })
    }

    /// The frame around `content`: our bar if `shows_bar`, and the border the
    /// window's rule `applied` gives with its `decoration` set to `decoration`.
    fn frame_with(
        &self,
        content: CanvasRect,
        shows_bar: bool,
        applied: Option<&AppliedWindowRule>,
        decoration: Option<&DecorationMode>,
    ) -> SnapRect {
        let bar = if shows_bar {
            self.config.decorations.title_bar_height
        } else {
            0
        };
        let mode = driftwm::config::effective_decoration_mode(
            decoration,
            &self.config.decorations.default_mode,
        );
        let border =
            driftwm::config::effective_border_width(applied, mode, &self.config.decorations);
        super::fit::snap_rect_at(content.loc, content.size, bar, border)
    }

    /// The decoration mode `window` is shown in. The bar on screen decides
    /// `server` (see [`Self::element_chrome`]): a `server`-rule window whose app
    /// later asks for client-side decoration keeps our bar, so the wire mode
    /// would wrongly say `client`.
    fn shown_decoration_mode(&self, window: &Window, surface: &WlSurface) -> DecorationMode {
        if self
            .decorations
            .contains_key(&crate::decorations::DecorationKey::Surface(surface.id()))
        {
            return DecorationMode::Server;
        }
        match self.mapping_decoration_mode(window, driftwm::config::applied_rule(surface).as_ref())
        {
            // No bar on screen: the frame is a minimal one, whatever it is called.
            DecorationMode::Server => DecorationMode::Minimal,
            m => m,
        }
    }

    /// Border width for an element with no surface to resolve a per-rule
    /// override against — a suspended window. Uses the global default mode's
    /// width, matching what a relaunched client would get before its rule
    /// re-applies.
    pub fn default_border_width(&self) -> i32 {
        let mode =
            driftwm::config::effective_decoration_mode(None, &self.config.decorations.default_mode);
        driftwm::config::effective_border_width(None, mode, &self.config.decorations)
    }

    /// The chrome an element wears. Every user-facing size and position is
    /// expressed against this frame, not the content rect the compositor stores —
    /// see [`driftwm::canvas::Chrome`].
    ///
    /// The bar's authority is the decorations map rather than the decoration mode
    /// a rule or a negotiation *implies*, because a client that calls `set_mode`
    /// after its first sized commit moves the map without moving that. The border
    /// has no such split — rule and config resolve it, as they do for the render
    /// path.
    ///
    /// Fullscreen is deliberately **not** suppressed here even though the render
    /// path suppresses it: most callers want the chrome the window wears on the
    /// canvas, and the fit path has to size against the frame it comes back to.
    /// The reads that can be asked about a fullscreen window use
    /// [`Self::reported_chrome`].
    pub fn element_chrome<W: WaylandFocus + WindowExt>(&self, w: &W) -> Chrome {
        if w.is_suspended() {
            return self.suspended_chrome();
        }
        Chrome {
            bar: self.window_ssd_bar(w),
            border: w.wl_surface().map_or(0, |s| self.window_border_width(&s)),
        }
    }

    /// [`Self::element_chrome`] as a user-facing surface reports it: nothing at
    /// all while fullscreen, where the compositor suppresses bar, border and
    /// shadow alike, so the window's frame is exactly its content.
    ///
    /// The `move` and `resize` read arms need this: they answer before their
    /// `is_canvas_window` guards, so a fullscreen window reaches them. Every
    /// other boundary either rejects one or never sees one.
    pub fn reported_chrome<W: WaylandFocus + WindowExt>(&self, w: &W) -> Chrome
    where
        StageWindow: PartialEq<W>,
    {
        if self.is_window_fullscreen(w) {
            return Chrome::NONE;
        }
        self.element_chrome(w)
    }

    /// The mode a window resolves to: its rule, else its xdg-decoration
    /// negotiation, else `[decorations] default_mode`. The wire mode is read
    /// live, so after mapping it follows any renegotiation.
    pub(crate) fn mapping_decoration_mode(
        &self,
        window: &Window,
        rule: Option<&AppliedWindowRule>,
    ) -> DecorationMode {
        if let Some(m) = rule.and_then(|r| r.decoration.as_ref()) {
            m.clone()
        } else if let Some(toplevel) = window.toplevel() {
            use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
            let negotiated = toplevel.with_pending_state(|s| s.decoration_mode);
            let default = &self.config.decorations.default_mode;
            let default_wire = decoration_mode_to_wire(default);
            // Client accepted what we advertised: keep full
            // DecorationMode (Minimal / None both map to
            // ServerSide on the wire and would otherwise be
            // lost in a round-trip).
            match negotiated {
                None => default.clone(),
                Some(w) if w == default_wire => default.clone(),
                Some(Mode::ServerSide) => DecorationMode::Server,
                Some(Mode::ClientSide) => DecorationMode::Client,
                _ => default.clone(),
            }
        } else {
            self.config.decorations.default_mode.clone()
        }
    }

    /// The chrome a window is about to wear, for the commit that maps it: its
    /// decoration entry does not exist yet, so the bar is predicted from the
    /// decoration mode this same commit resolved. `effective == Server` is the
    /// exact condition under which `place_if_pending` creates the entry, so the
    /// prediction and the entry agree by construction.
    ///
    /// A client that changes its decoration mode in a *later* request moves the
    /// entry without moving this, and reflows visibly when it does. The border
    /// needs no prediction: it resolves from the applied rule and config alone,
    /// which is what every later frame reads.
    pub(crate) fn mapping_chrome(
        &self,
        surface: &WlSurface,
        effective: &driftwm::config::DecorationMode,
    ) -> Chrome {
        Chrome {
            bar: if matches!(effective, driftwm::config::DecorationMode::Server) {
                self.config.decorations.title_bar_height
            } else {
                0
            },
            border: self.window_border_width(surface),
        }
    }

    /// [`Self::element_chrome`]'s stand-in arm, for the callers that hold no
    /// element to resolve against: every stand-in draws the same bar and has no
    /// surface to carry a per-rule border override, so the answer is uniform.
    pub fn suspended_chrome(&self) -> Chrome {
        Chrome {
            bar: self.config.decorations.title_bar_height,
            border: self.default_border_width(),
        }
    }

    /// Border width for any stage element: the per-rule width for a client, the
    /// global default for a surfaceless stand-in.
    pub fn element_border_width(&self, w: &StageWindow) -> i32 {
        match w {
            StageWindow::Client(c) => c.wl_surface().map_or(0, |s| self.window_border_width(&s)),
            StageWindow::Suspended(_) => self.default_border_width(),
        }
    }

    /// Per-window border width, resolving rule override against
    /// `[decorations] border_width`. Returns 0 when the effective decoration
    /// mode is `None` (hard veto — per-window overrides ignored).
    pub fn window_border_width(&self, surface: &WlSurface) -> i32 {
        let applied = driftwm::config::applied_rule(surface);
        let mode = driftwm::config::effective_decoration_mode(
            applied.as_ref().and_then(|r| r.decoration.as_ref()),
            &self.config.decorations.default_mode,
        );
        driftwm::config::effective_border_width(applied.as_ref(), mode, &self.config.decorations)
    }

    /// Visual center accounting for SSD title bar above content. Sized from
    /// [`configured_window_size`], so a center taken right after a fullscreen
    /// exit describes the restored window rather than the viewport the client is
    /// still reporting.
    pub fn window_visual_center(&self, window: &Window) -> Option<Point<f64, Logical>> {
        let loc = self.stage.position_of(window)?;
        let size = configured_window_size(window);
        let bar = self.window_ssd_bar(window) as f64;
        Some(visual_frame_center(loc, size, bar))
    }
}

/// Center of the visual frame (content plus the SSD title-bar strip above it)
/// from a content top-left, content size, and bar height. Inverse of
/// [`frame_loc_for_center`]. Shared by `window_visual_center`, `nav_center`, and
/// the fit/fill/fullscreen exit settles so the formula can't drift.
pub(crate) fn visual_frame_center(
    loc: CanvasLoc,
    size: Size<i32, Logical>,
    bar: f64,
) -> Point<f64, Logical> {
    Point::from((
        loc.x() + size.w as f64 / 2.0,
        loc.y() - bar + (size.h as f64 + bar) / 2.0,
    ))
}

/// The size a window will have once it acks everything already configured: the
/// last size we sent, else its committed geometry.
///
/// `Window::geometry()` reports the last *committed* buffer, which lags a
/// configure round-trip. That lag is invisible most of the time but not after a
/// fullscreen exit: the exit only sends the smaller configure, so a geometry
/// action dispatched right behind it (the `execute_action` guard exits first)
/// would size and center against the still-reported viewport. The server's
/// pending state is what the window is becoming, so prefer it.
pub(crate) fn configured_window_size(window: &Window) -> Size<i32, Logical> {
    window
        .toplevel()
        .and_then(|toplevel| toplevel.with_pending_state(|state| state.size))
        .filter(|size| size.w > 0 && size.h > 0)
        .unwrap_or_else(|| window.geometry().size)
}

/// Whether the client has committed since acking the last size it was sent.
pub(crate) fn answered_configured_size(window: &Window) -> bool {
    let answered = window
        .toplevel()
        .and_then(|t| t.with_committed_state(|state| state.and_then(|s| s.size)));
    answered == Some(configured_window_size(window))
}

/// Whether the client still has to ack the last size it was sent and commit
/// after that. One that has done so and draws an old frame once more counts as
/// having answered. Unlike the opposite of [`answered_configured_size`], `false`
/// for one that was never sent any size.
pub(crate) fn owes_last_size(window: &Window) -> bool {
    window.toplevel().is_some_and(|toplevel| {
        toplevel.with_pending_state(|state| state.size)
            != toplevel.with_committed_state(|state| state.and_then(|s| s.size))
    })
}

/// Content top-left that places a frame of `size` (plus its `bar` strip) so its
/// visual center lands on `center`. Inverse of [`visual_frame_center`]; used by
/// the fit exit and the pending-recenter completion to re-place a window around
/// a preserved center.
pub(crate) fn frame_loc_for_center(
    center: Point<f64, Logical>,
    size: Size<i32, Logical>,
    bar: i32,
) -> CanvasLoc {
    let total_h = size.h + bar;
    CanvasLoc::truncated(Point::from((
        center.x - size.w as f64 / 2.0,
        center.y - total_h as f64 / 2.0,
    ))) + Point::from((0, bar))
}
