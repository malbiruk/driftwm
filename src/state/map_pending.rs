//! A toplevel between `new_toplevel` and the commit that places it: what it
//! gathers meanwhile ([`MapPending`]) and the placement pass that spends it.
//! One entry per surface, so the "not placed yet" flag and the state it guards
//! can't drift apart.

use std::sync::Mutex;

use smithay::desktop::Window;
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};
use smithay::wayland::compositor::with_states;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::xdg::ToplevelSurface;

use driftwm::canvas::{Chrome, rule_to_screen_top_left};
use driftwm::config::{AppliedWindowRule, DecorationMode, PinnedToScreen, WindowPlacement};
use driftwm::stage::{HeldEdge, PinnedSite};
use driftwm::window_ext::{
    WindowExt, decoration_mode_to_wire, set_tiled_states, unset_tiled_states,
};

use crate::decorations::{DecorationKey, WindowDecoration};
use crate::grabs::SizeConstraints;
use crate::state::{
    AdoptOrigin, DriftWm, FocusIntent, FocusTarget, NavZoom, StageWindow, SuspendedId,
    clamp_pin_frame, frame_loc_for_center, output_logical_size, output_state,
};
use crate::surface_tree::focus_belongs_to_toplevel;

use super::fence::frame_of;
use super::pinned::place_at_edge;
use super::relaunch::RelaunchMatch;
use super::young_windows::note_arrival;

/// What a toplevel gathers before its placement pass. `pending_fit` /
/// `pending_fullscreen` stay outside it: they keep queueing while a deferred
/// adopt hides the window, after the entry is gone.
#[derive(Debug, Default)]
pub struct MapPending {
    /// The focus at `new_toplevel` time — the live window or stand-in the user
    /// was working with — which auto placement docks beside. `None` when nothing
    /// was focused (e.g. empty canvas was clicked) or once the anchor's surface
    /// has died, unless it was a young window leading its app, which leaves its
    /// own anchor here instead.
    pub anchor: Option<StageWindow>,
    /// A `size` rule has configured its size, so the follow-up pass doesn't
    /// force it again.
    size_forced: bool,
    /// The suspended window this surface's relaunch token named, presented
    /// before placement; consumed by the first sized pass. A pass that finds
    /// the window opens in front of one names it here again for the next.
    pub adoption: Option<SuspendedId>,
    /// Its minimum size was its maximum at some commit so far. Checked on every
    /// commit: an X11 splash may say so at the first and take it back before
    /// its first buffer.
    fixed: bool,
}

impl MapPending {
    pub fn new(anchor: Option<StageWindow>) -> Self {
        Self {
            anchor,
            ..Default::default()
        }
    }
}

/// Which arm of a placement pass handled the window.
enum Placement {
    Adopted,
    /// A `size` rule configured its size; the rest waits for the follow-up
    /// commit.
    SizeForced,
    Pinned,
    Canvas(CanvasSpawn),
    /// Left where it was: zero size, already fullscreen or fit, or no toplevel.
    Unmoved,
}

/// Where the canvas arm spawns a window, and how it got there.
struct CanvasSpawn {
    /// Content top-left.
    pos: driftwm::canvas::CanvasLoc,
    /// The cursor picked the spot.
    at_cursor: bool,
    /// Tucked beside a fullscreen window's saved home, off its viewport.
    behind_fullscreen: bool,
}

impl DriftWm {
    /// Place a toplevel awaiting placement: adopt a relaunched stand-in's slot
    /// or pick its spawn position, and send the configure carrying its resolved
    /// rules. The [`MapPending`] entry goes back when this pass can't finish.
    pub(crate) fn place_if_pending(&mut self, window: &Window, root: &WlSurface) {
        let Some(mut pending) = self.map_pending.remove(root) else {
            return;
        };
        let geo = window.geometry();
        let has_size = geo.size.w > 0 && geo.size.h > 0;
        let is_fullscreen = self.stage.is_fullscreen(window);
        let is_fit = self.stage.is_fit(window);

        let limits = SizeConstraints::for_window(window);
        pending.fixed |= limits.min == limits.max && limits.min.w > 0 && limits.min.h > 0;

        // Asymmetric on purpose: a deferred adopt's `None` lets the arm chain
        // place the window, while `hidden_for_adopt` below keeps the arms that
        // establish a *membership* off — pinning it or sending it fullscreen for
        // the duration is exactly what the flush's carve-outs would then dismiss
        // the stand-in for.
        let relaunch = if has_size {
            let fixed_at = pending.fixed.then_some(geo.size);
            self.claim_adoption_target(window, root, pending.adoption.take(), fixed_at)
        } else {
            None
        };
        let (adopted_sid, in_front_of) = match relaunch {
            Some(RelaunchMatch::Adopt(sid)) => (Some(sid), None),
            Some(RelaunchMatch::InFront(sid)) => (None, Some(sid)),
            None => (None, None),
        };
        if in_front_of.is_some() {
            pending.adoption = in_front_of;
        }
        // Read off the deferral stash (`deferred_adoptions`) rather
        // than off the adoption above: a rule that forces a size
        // configures and runs this whole pass again on the follow-up
        // commit, and by then the token stash is spent and the
        // identity fallback may have lapsed. A pass that re-derived
        // the deferral from the match would miss it and run the whole
        // non-adopted tail: the membership arms, and
        // `navigate_to_window`'s camera flight — the exact flight the
        // deferral exists to avoid, warping the pointer into the grab
        // that is still live, and the focus and activation a window
        // nobody can see must not hold. The rest of that route runs
        // on every pass either way, since it keys off
        // `Placement::Adopted` alone: the snap-rect refresh at the
        // normal placement (which finds no rect to write while the
        // window is hidden, and which the adopt clears in any case)
        // and a second open animation, replayed at the reveal.
        let hidden_for_adopt = self.root_hidden_by_deferred_adopt(root);
        if hidden_for_adopt {
            // The client's own startup fullscreen/fit goes too, on
            // every pass: `map_pending` holds it again between
            // passes, so a request arriving there queues rather than
            // applying. Unlike the immediate adopt's drop
            // (which trades the request for the slot the window does
            // end up in), a deferred adopt may never land — a client
            // that asked before its first buffer then keeps the plain
            // window it was given. The suppressed
            // `pinned_to_screen`/`fullscreen` *rules* share that
            // fate: this is the last placement pass they get, so a
            // deferral the flush discards (relaunch TTL swept under
            // the grab) leaves the window plain with nothing left to
            // re-apply them. What survives is a request the client
            // makes *after* the last pass, once it is a running app
            // rather than a starting one: nothing here can reach that
            // one, and the reveal hands it over.
            self.pending_fullscreen.remove(root);
            self.pending_fit.remove(root);
        }

        let (applied, already_widget) = self.resolve_and_store_rule(window, root);
        self.mark_beside_hidden(root);
        let forced_size = applied
            .as_ref()
            .and_then(|a| a.size)
            .filter(|_| !pending.size_forced);

        // Capture preferred size once; later updated only by
        // resizes and fills. Adoption sets its own
        // restore size (the body rect). A size the rule forces this
        // pass replaces the one committed here, so the follow-up
        // commit at the rule size is the one captured.
        if has_size && !is_fit && !is_fullscreen && adopted_sid.is_none() && forced_size.is_none() {
            self.stage.set_restore_size_if_missing(window, geo.size);
        }

        // Resolved before positioning so centering math accounts
        // for the SSD title bar (decorations map gets populated
        // later in the same commit).
        let effective = self.mapping_decoration_mode(window, applied.as_ref());
        let chrome = self.mapping_chrome(root, &effective);

        // In front of a stand-in it takes the keyboard only if the stand-in has
        // it, as an adopting window does, whatever the rules say.
        let mut may_focus = match in_front_of {
            Some(sid) => self.window_focus == Some(FocusIntent::Suspended(sid)),
            None => self.may_focus_on_map(window, applied.as_ref()),
        };
        let mut ended_fullscreen: Option<Output> = None;
        // Read before an adopt, which gives the window the keyboard its
        // stand-in held.
        let held_focus = self
            .window_focus_surface()
            .is_some_and(|t| focus_belongs_to_toplevel(&t.0, root));

        let placement = if let Some(sid) = adopted_sid {
            // An adopted window keeps the stand-in's canvas rect;
            // drop any fullscreen/fit intent the client queued
            // before its first commit so it can't apply against the
            // adopted slot later (the rule-driven insert below is
            // skipped for the adopted case too).
            self.pending_fullscreen.remove(root);
            self.pending_fit.remove(root);
            // Its youth starts here, for the adopt to keep the slot in.
            self.record_young_window(window, root, None, true);
            // The body-size configure rides `send_map_configure` below.
            self.adopt_relaunched(window, root, sid);
            Placement::Adopted
        } else if let Some((w, h)) = forced_size {
            // One-shot: when a rule forces a size, first commit
            // arrives at the client's preferred size; configure with
            // the rule size and defer positioning/decoration/nav to
            // the follow-up commit.
            if let Some(toplevel) = window.toplevel() {
                // The rule names a visual frame; configure the content
                // inside it. The 1px floor matters: xdg-shell reads a
                // zero dimension as "client picks its own", so a frame
                // smaller than its own chrome would drop the rule.
                let content = chrome.content_size(Size::from((w, h)));
                toplevel.with_pending_state(|state| {
                    state.size = Some(content);
                });
                toplevel.send_configure();
                pending.size_forced = true;
                Placement::SizeForced
            } else {
                Placement::Unmoved
            }
        } else if !hidden_for_adopt
            && let Some(rule) = applied
                .as_ref()
                .filter(|a| a.pinned_to_screen != PinnedToScreen::Off)
            && has_size
            && !is_fullscreen
            && let Some(output) = rule
                .output
                .as_deref()
                .and_then(|name| self.output_by_name(name))
                .or_else(|| self.active_output())
        {
            self.pin_new_window(window, &output, rule, geo.size, chrome, may_focus);
            Placement::Pinned
        } else if has_size && !is_fullscreen && !is_fit {
            // Fullscreen / fit windows already sit at their final
            // location — skip positioning so bar-shifted
            // centering doesn't override that.

            // Ended before the map: the exit maps its window, which would
            // stack it over the dialog.
            if !hidden_for_adopt
                && applied
                    .as_ref()
                    .is_none_or(|a| a.position.is_none() && !a.is_widget())
                && let Some((output, on_chain)) = self.fullscreen_hiding_dialog(window)
            {
                // A dialog of a hidden dialog: the keyboard on the app counts
                // as on its parent.
                may_focus |= on_chain && Self::rule_allows_focus_on_map(applied.as_ref());
                self.end_fullscreen_for_dialog(&output, may_focus);
                ended_fullscreen = Some(output);
            }
            let redirect = self.redirected_anchor(window, pending.anchor.as_ref());
            let spawn = self.canvas_spawn(
                window,
                applied.as_ref(),
                in_front_of,
                pending.anchor.as_ref(),
                redirect.as_ref(),
                geo.size,
                chrome,
            );
            // Its youth records the anchor it was redirected to: if it leads
            // too, its app's next windows land the same way.
            if let Some((anchor, _)) = redirect {
                pending.anchor = Some(anchor);
            }
            // Background-placed windows never activate: keep the
            // fullscreen window focused and on top. Activation rides
            // the batched configure below instead of a standalone hint.
            // A deferred adopt is not on screen yet, so it takes the
            // hint at its reveal instead — same shape as
            // `focus_on_open = false`.
            let activate = may_focus && !spawn.behind_fullscreen && !hidden_for_adopt;
            self.map_window(window.clone(), spawn.pos, false);
            if activate {
                self.activate_riding_batch(window);
            }
            Placement::Canvas(spawn)
        } else {
            Placement::Unmoved
        };

        if let Some(toplevel) = window.toplevel() {
            send_map_configure(toplevel, applied.as_ref(), &effective, geo.size);
        }
        if effective != DecorationMode::Client {
            self.pending_ssd.insert(root.id());
        }

        // Once, on the pass that makes the window a widget: another rule may
        // have been stored by an earlier one.
        if let Some(ref applied) = applied
            && !already_widget
            && applied.is_widget()
        {
            self.enforce_below_windows();
            self.stage.drop_from_focus_history(window);
            // A widget's own map never focuses it, so the keyboard is its to
            // hand on only if something focused it before this rule matched.
            // Otherwise it stays put: the history's head is the last normal
            // window, not the pinned window, modal dialog or on-demand layer
            // that may hold the keyboard now.
            if held_focus && let Some(prev) = self.stage.focus_history().first().cloned() {
                let serial = SERIAL_COUNTER.next_serial();
                let focus = prev.wl_surface().map(|s| FocusTarget(s.into_owned()));
                self.set_window_focus(focus, serial);
                self.set_activated_exclusive(&prev);
            }
        }

        // Keyed on this pass's `Placement::SizeForced`, not on
        // `pending.size_forced`, which stays set through the follow-up pass
        // that does finish.
        let finished = has_size && !matches!(placement, Placement::SizeForced);
        if finished {
            note_arrival(window);
            // Create the title bar widget BEFORE navigate_to_window
            // so window_ssd_bar() returns the right height;
            // otherwise camera target drifts by bar/2.
            // Minimal gets shadow + corner clip in the render path;
            // None gets nothing; Client never has a widget.
            if effective == DecorationMode::Server
                && !self
                    .decorations
                    .contains_key(&DecorationKey::Surface(root.id()))
            {
                let deco = WindowDecoration::new(geo.size.w, true, &self.config.decorations);
                self.decorations
                    .insert(DecorationKey::Surface(root.id()), deco);
            }
            if in_front_of.is_some() && !may_focus {
                self.pending_fullscreen.remove(root);
                self.pending_fit.remove(root);
            } else if !matches!(placement, Placement::Adopted)
                && !hidden_for_adopt
                && applied.as_ref().is_some_and(|a| a.fullscreen == Some(true))
            {
                self.pending_fullscreen.entry(root.clone()).or_insert(None);
            }

            let (at_cursor, behind_fullscreen) = match &placement {
                Placement::Canvas(spawn) => (spawn.at_cursor, spawn.behind_fullscreen),
                _ => (false, false),
            };
            // Deferred fit/fullscreen will override camera/zoom/raise
            // /focus — skip navigate_to_window then.
            let deferred_fit_or_fs =
                self.pending_fit.contains(root) || self.pending_fullscreen.contains_key(root);
            let reset = self.config.zoom_reset_on_new_window;
            // Cursor mode is "stay put" by default; only
            // override in the overview-rescue case (user is
            // zoomed out and asked for reset).
            let cursor_overview_rescue = at_cursor && reset && self.zoom() < 1.0 - 1e-9;
            // Pinned windows have no canvas position to navigate the
            // camera to; one in front of a stand-in leaves it alone, as an
            // adoption does.
            let navigates = may_focus
                && !self.stage.is_pinned(window)
                && in_front_of.is_none()
                && (!at_cursor || cursor_overview_rescue);
            // Adopted windows keep the suspended rect and z-slot —
            // never navigate the camera or raise on adopt. A window
            // still waiting on a deferred adopt needs no term of its
            // own: the primitives below refuse to pan, raise or
            // focus one whatever route reaches them.
            if may_focus
                && !is_fullscreen
                && !behind_fullscreen
                && !deferred_fit_or_fs
                && !matches!(placement, Placement::Adopted)
            {
                if !navigates {
                    let serial = SERIAL_COUNTER.next_serial();
                    self.raise_and_focus(window, serial);
                } else if let Some(output) = &ended_fullscreen {
                    // Not always the active output.
                    self.navigate_to_window_on(window, output, NavZoom::from_reset(reset));
                } else {
                    self.navigate_to_window(window, NavZoom::from_reset(reset));
                }
            }

            // Clear loading cursor on new window arrival.
            if self.cursor.exec_cursor_deadline.take().is_some() {
                self.cursor.exec_cursor_show_at = None;
                self.cursor.cursor_status = CursorImageStatus::default_named();
            }
            if !matches!(placement, Placement::Adopted) {
                // Cache the auto-placed (pre-fit/-fullscreen) rect.
                // `fit_window_snapped` overwrites with the post-fit
                // rect; non-snapped fit and fullscreen keep this.
                // Skipped for an adopted window: its settled rect is
                // the body size the client hasn't acked yet, so it
                // establishes a stable rect on its next settle.
                self.refresh_stable_snap_rect(&StageWindow::Client(window.clone()));
                // The window's size and position are settled and durable,
                // so persist them on the session-store debounce.
                self.session_store_mark_dirty();
                // Scale+fade the window in. A window opening straight
                // into fullscreen/fit runs both in this same commit,
                // so this entry is never drawn: the geometry entry
                // below takes its fade over and plays it at the
                // destination rect instead.
                self.start_window_open_animation(window);

                self.apply_queued_geometry_request(root, navigates);
            }
            if matches!(placement, Placement::Canvas(_)) {
                self.record_young_window(window, root, pending.anchor.take(), false);
            }
            if let Some(sid) = in_front_of {
                if !may_focus {
                    self.stack_on_standin(window, sid);
                }
                self.open_front_window(window, sid);
            } else if !matches!(placement, Placement::Adopted) && !hidden_for_adopt {
                // One hidden for a deferred adopt may yet take a slot; its
                // reveal tells.
                self.window_placed_fresh(window);
            }
        } else {
            self.map_pending.insert(root.clone(), pending);
        }
    }

    /// The stand-in a relaunched app's first sized commit adopts now, taking its
    /// slot instead of being placed fresh, or opens in front of. `stashed` is
    /// the token stash, which the caller spends on that pass; `fixed_at` the
    /// size of a window that can't be resized.
    ///
    /// When a live grab drives the window or the stand-in, it queues a deferral
    /// instead and returns `None`: taking a stand-in the user is dragging would
    /// destroy it under the grab driving it, so the window is placed normally —
    /// a coherent state it can sit in indefinitely — and moves into the slot
    /// once the grab lets go.
    fn claim_adoption_target(
        &mut self,
        window: &Window,
        root: &WlSurface,
        stashed: Option<SuspendedId>,
        fixed_at: Option<Size<i32, Logical>>,
    ) -> Option<RelaunchMatch> {
        let found = self.adoption_target(stashed, window, fixed_at)?;
        if let RelaunchMatch::Adopt(sid) = found
            && self.adopt_fights_a_grab(window, sid)
        {
            self.defer_adoption(root, sid, AdoptOrigin::FirstCommit);
            return None;
        }
        Some(found)
    }

    /// Resolve `window`'s rules and store a match on its `root` surface. Also
    /// reports whether an earlier pass stored a rule that made it a widget.
    fn resolve_and_store_rule(
        &self,
        window: &Window,
        root: &WlSurface,
    ) -> (Option<AppliedWindowRule>, bool) {
        let applied = self.live_rule_for(window);
        let already_widget = with_states(root, |states| {
            states
                .data_map
                .get::<Mutex<AppliedWindowRule>>()
                .is_some_and(|rule| rule.lock().unwrap().is_widget())
        });

        if let Some(ref a) = applied {
            let stored = a.clone();
            with_states(root, |states| {
                states
                    .data_map
                    .insert_if_missing_threadsafe(|| Mutex::new(stored.clone()));
                *states
                    .data_map
                    .get::<Mutex<AppliedWindowRule>>()
                    .unwrap()
                    .lock()
                    .unwrap() = stored;
            });
        }
        (applied, already_widget)
    }

    /// Map `window` pinned to `output`'s screen space, its frame at the
    /// `position` of `rule` (`[0, 0]` when it has none) from the output's
    /// center or the edge it names.
    fn pin_new_window(
        &mut self,
        window: &Window,
        output: &Output,
        rule: &AppliedWindowRule,
        size: Size<i32, Logical>,
        chrome: Chrome,
        activate: bool,
    ) {
        let (rx, ry) = rule.position.unwrap_or((0, 0));
        let out_size = output_logical_size(output);
        let edge = rule.pinned_to_screen.edge().map(|edge| HeldEdge {
            edge,
            distance: (rx, ry),
            partly_off: false,
        });
        // Clamp the top-left into the output so an off-screen rule
        // `position` (e.g. [1000, 1000] on a 1080p monitor) still
        // lands fully visible. The rule's rect is the visual
        // frame, so that is what gets clamped — clamping the
        // content instead pushes an SSD title bar off the top.
        let screen_pos = if let Some(held) = edge {
            place_at_edge(held, size, out_size, chrome)
        } else {
            let frame_top_left =
                rule_to_screen_top_left(rx, ry, chrome.frame_size(size), out_size, None);
            clamp_pin_frame(chrome.content_loc(frame_top_left), size, out_size, chrome)
        };
        // Seed the Space loc to the canvas point this screen
        // position currently maps to; the per-frame loc-sync
        // keeps it correct as the camera moves.
        let (camera, zoom) = {
            let os = output_state(output);
            (os.camera, os.zoom)
        };
        let canvas = driftwm::canvas::CanvasLoc::rounded(
            driftwm::canvas::screen_to_canvas(
                driftwm::canvas::ScreenPos(screen_pos.to_f64()),
                camera,
                zoom,
            )
            .0,
        );
        self.map_window(window.clone(), canvas, false);
        if activate {
            self.activate_riding_batch(window);
        }
        self.stage.set_pin(
            window,
            PinnedSite {
                output: output.name(),
                screen_pos,
                edge,
                limited: None,
            },
        );
    }

    /// Where the canvas arm spawns a window: its rule `position`, else centered
    /// on its parent or on the stand-in it opens `in_front_of`, else beside a
    /// fullscreen window it would land on, else at the cursor, auto-placed, or
    /// the center seed (per `window_placement`) — only these last three cascaded
    /// off any window already there. Auto placement tries the `redirect` anchor
    /// first, past the young windows it carries, and falls back to `anchor`.
    /// With no element to go beside, it takes the free place nearest to the
    /// center seed.
    #[allow(clippy::too_many_arguments)]
    fn canvas_spawn(
        &self,
        window: &Window,
        rule: Option<&AppliedWindowRule>,
        in_front_of: Option<SuspendedId>,
        anchor: Option<&StageWindow>,
        redirect: Option<&(StageWindow, Vec<Window>)>,
        size: Size<i32, Logical>,
        chrome: Chrome,
    ) -> CanvasSpawn {
        let mut at_cursor = false;
        let mut behind_fullscreen = false;
        let frame = frame_of(chrome, size);
        let pos = if let Some(rule) = rule
            && let Some((x, y)) = rule.position
        {
            driftwm::canvas::rule_to_content(x, y, size, chrome)
        } else if let Some(parent_surface) = window.parent_surface()
            && let Some(parent_win) = self.window_for_surface(&parent_surface)
            && let Some(parent_loc) = self.stage.position_of(&parent_win)
        {
            // A parent leaving fullscreen still commits the fullscreen size;
            // the size it was sent is where it is going.
            let parent_size = if self.pending_recenter.contains_key(&parent_surface.id())
                || super::owes_a_configured_size(&parent_win)
            {
                super::configured_window_size(&parent_win)
            } else {
                parent_win.geometry().size
            };
            let pos = parent_loc
                + Point::from((
                    parent_size.w / 2 - size.w / 2,
                    parent_size.h / 2 - size.h / 2,
                ));
            // A dialog opens on its window, even one left outside the canvas.
            let parent_frame = frame_of(self.element_chrome(&parent_win), parent_size);
            if self.frame_fits(parent_loc, parent_frame) {
                self.fenced_new(pos, frame)
            } else {
                pos
            }
        } else if let Some(s) = in_front_of.and_then(|sid| self.find_suspended(sid)) {
            let standin = StageWindow::Suspended(s);
            let pos = frame_loc_for_center(self.nav_center(&standin), size, chrome.bar);
            // Like a dialog, it follows a stand-in left outside the canvas.
            let standin_loc = self.stage.position_of(&standin).unwrap_or_default();
            let standin_frame = self.element_frame(&standin, standin.geometry().size);
            if self.frame_fits(standin_loc, standin_frame) {
                self.fenced_new(pos, frame)
            } else {
                pos
            }
        } else {
            // Fullscreen takes precedence over the auto/cursor/
            // center placement handled here: a new window must
            // never land on top of a fullscreen window on its own
            // output.
            let bg_pos = self.fullscreen_background_pos(window, size, chrome);
            behind_fullscreen = bg_pos.is_some();
            let cursor_pos = if bg_pos.is_none()
                && matches!(self.config.window_placement, WindowPlacement::Cursor)
            {
                self.cursor_placement_pos(size, chrome)
            } else {
                None
            };
            at_cursor = cursor_pos.is_some();
            let auto_pos = if bg_pos.is_none()
                && cursor_pos.is_none()
                && matches!(self.config.window_placement, WindowPlacement::Auto)
            {
                redirect
                    .and_then(|(to, young)| {
                        self.place_adjacent_past(to, window, size, chrome, young)
                    })
                    .or_else(|| self.auto_placement_pos(window, anchor, size, chrome))
            } else {
                None
            };
            let placed = bg_pos
                .or(cursor_pos)
                .or(auto_pos)
                .unwrap_or_else(|| self.center_placement_pos(size, chrome));
            // Inside before the cascade, which walks only through spots inside:
            // fenced after it instead, a seed far out would land on the window
            // the last one like it was pulled in onto.
            let placed = self.fenced_new(placed, frame);
            if behind_fullscreen {
                // Already anchored to the fullscreen window's
                // saved home; cascade would only fight that.
                placed
            } else if matches!(self.config.window_placement, WindowPlacement::Auto)
                // Beside a group with no slot left it opens on top instead, so
                // that a close goes back to that group.
                && redirect.is_none()
                && self.auto_anchor(window, anchor).is_none()
                // Widgets are in nobody's way, so only the cascade keeps two
                // of them apart.
                && rule.is_none_or(|r| !r.is_widget())
                && let Some(free) = self.free_place_near(placed, window, frame)
            {
                free
            } else {
                self.cascade_position(placed, window, frame)
            }
        };
        CanvasSpawn {
            pos,
            at_cursor,
            behind_fullscreen,
        }
    }
}

/// The configure a placement pass ends on, carrying everything it resolved
/// for the client in one batch.
fn send_map_configure(
    toplevel: &ToplevelSurface,
    rule: Option<&AppliedWindowRule>,
    effective: &DecorationMode,
    size: Size<i32, Logical>,
) {
    // Only overwrite wire mode when a rule forces it;
    // otherwise the client's negotiated choice stands.
    if rule.and_then(|r| r.decoration.as_ref()).is_some() {
        let wire = decoration_mode_to_wire(effective);
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(wire);
        });
    }

    // Tiled makes clients drop their own corners and shadow for
    // our chrome, and stop rounding an interactive resize to
    // their own steps (foot's cell steps). `decoration = "none"`
    // stays bare: nothing is drawn around it.
    let skip_tiled = matches!(effective, DecorationMode::None);
    if skip_tiled {
        unset_tiled_states(toplevel);
    } else {
        set_tiled_states(toplevel);
        // Send size alongside Tiled. SCTK (Alacritty)
        // reads "Tiled + size=None" as "stay at current
        // tile size" rather than "pick preferred";
        // libadwaita can desync geometry from buffer size
        // across the flip. Skip if already sized to
        // avoid clobbering a rule-forced size or an
        // ack'd configure.
        let already_sized = toplevel.with_pending_state(|s| s.size.is_some());
        if !already_sized {
            toplevel.with_pending_state(|state| {
                state.size = Some(size);
            });
        }
    }

    toplevel.send_configure();
}

impl DriftWm {
    /// Whether a window's map hands it the focus (its activation, the raise or
    /// camera flight onto it, the reveal of a deferred adopt); callers add
    /// vetoes of their own. Unfocused are: a widget, a `focus_on_open = false`
    /// window, and a dialog whose parent is not the window the focus intent
    /// names, so a dialog opened from a window nobody is working in doesn't pull
    /// the keyboard away.
    /// A queued fullscreen or maximize, and an adopt into a focused stand-in's
    /// slot, take the focus regardless.
    pub(super) fn may_focus_on_map(
        &self,
        window: &Window,
        rule: Option<&AppliedWindowRule>,
    ) -> bool {
        Self::rule_allows_focus_on_map(rule) && !self.opens_beside_unfocused_parent(window)
    }

    /// The window rule's part of `may_focus_on_map`: a relaunch adoption is not
    /// a dialog opening, so its reveal asks only this.
    pub(super) fn rule_allows_focus_on_map(rule: Option<&AppliedWindowRule>) -> bool {
        rule.is_none_or(|r| !r.is_widget() && r.focus_on_open != Some(false))
    }

    /// Only the direct parent counts, and one that no longer resolves to a
    /// window leaves an ordinary window behind. Reads the focus intent so a
    /// launcher holding the keyboard doesn't make the parent look unfocused.
    /// A window the intent already names (a modal dialog raised through its
    /// parent before it mapped) is not beside an unfocused parent.
    fn opens_beside_unfocused_parent(&self, window: &Window) -> bool {
        let Some(parent) = window
            .parent_surface()
            .filter(|p| self.window_for_surface(p).is_some())
        else {
            return false;
        };
        let intent = self.window_focus_surface();
        if let Some(own) = window.toplevel().map(|t| t.wl_surface())
            && intent.is_some_and(|t| focus_belongs_to_toplevel(&t.0, own))
        {
            return false;
        }
        !self
            .window_focus_surface()
            .is_some_and(|t| focus_belongs_to_toplevel(&t.0, &parent))
    }
}
