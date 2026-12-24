//! A relaunched window taking its stand-in's slot: the adopt itself, and the
//! stash that defers it while a live grab drives either side, keeping a
//! first-commit window hidden until the stash lands or is reclaimed.

use std::rc::Rc;

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER, Size};
use smithay::wayland::seat::WaylandFocus;

use driftwm::canvas::CanvasLoc;
use driftwm::window_ext::WindowExt;

use crate::decorations::DecorationKey;
use crate::state::{DriftWm, RelaunchCommand, StageWindow, SuspendedId, SuspendedWindow};
use crate::surface_tree::focus_belongs_to_toplevel;

use super::young_windows::note_arrival;

/// Which path stashed a deferred adopt, which decides how much of the carve-out
/// list still applies when it lands. The activation path meets an already-placed
/// window, so every carve-out is a live question about where that window ended
/// up. The first-commit path picks its adopt before window rules apply (by
/// token over any rule, by app id over a pin or fullscreen rule), so an adopt
/// stashed there has already beaten them and only a membership acquired
/// during the deferral can still call it off — the placement block keeps the
/// membership arms off for as long as the stash holds the surface, so that
/// membership can only come from the client or the user.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AdoptOrigin {
    FirstCommit,
    Activation,
}

/// Why a hidden window is being put back on screen, which decides how much of
/// the placement tail the hiding withheld it still gets.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RevealCause {
    /// The grab let go and the adopt lands in this same dispatch: it teleports
    /// the window, draws its own arrival, and re-seats focus itself.
    Adopt,
    /// The grab let go but the adopt can no longer land, so the window stays
    /// where it was placed — the release is still the moment the user is
    /// waiting for it to arrive.
    Released,
    /// Nothing released: the stash was reclaimed under a user who has been
    /// working elsewhere, for as long as the relaunch deadline.
    Abandoned,
}

/// One adopt a live grab held back. Four things drain it — the grab-release
/// flush, the per-frame liveness sweep, `cleanup_surface_state`, and a second
/// deferral superseding it — and every one of the first three goes through
/// [`DriftWm::reveal_deferred_adopt`], because a first-commit entry is also
/// what keeps its window off the screen.
pub struct DeferredAdopt {
    /// The relaunched window's root surface.
    pub root: WlSurface,
    pub sid: SuspendedId,
    pub origin: AdoptOrigin,
}

impl DriftWm {
    /// Whether adopting into `sid` would fight a live grab — on the window being
    /// adopted, or on the stand-in whose slot it takes. Either side is destroyed
    /// or teleported by the adopt, which leaves the grab that was driving it
    /// pushing air until the button comes back up.
    pub(crate) fn adopt_fights_a_grab(&self, window: &Window, sid: SuspendedId) -> bool {
        self.element_under_interactive_grab(&StageWindow::Client(window.clone()))
            || self
                .find_suspended(sid)
                .is_some_and(|s| self.element_under_interactive_grab(&StageWindow::Suspended(s)))
    }

    /// Resolve an adopt of already-placed `window` into stand-in `sid` into one
    /// of three outcomes: adopt it, defer it to
    /// [`Self::flush_deferred_adoptions`] while a grab is live, or dismiss the
    /// stand-in because the window has landed somewhere the adopt would rip it
    /// out of.
    pub(crate) fn resolve_placed_adopt(
        &mut self,
        window: &Window,
        root: &WlSurface,
        sid: SuspendedId,
        origin: AdoptOrigin,
    ) {
        // Transient, unlike the carve-outs below: the pending relaunch keeps
        // running so the grab's release can still land the adopt. Answered
        // first because the flush re-runs this for *every* stashed entry and
        // any grab release anywhere schedules it — a carve-out decided ahead of
        // this check would dismiss a stand-in the user is still dragging, over
        // a membership the relaunched window took meanwhile. The flush asks the
        // same question one step earlier, so that it can leave the entry in
        // place and hold its window hidden across the renewed deferral; the two
        // must keep one answer.
        if self.adopt_fights_a_grab(window, sid) {
            self.defer_adoption(root, sid, origin);
            return;
        }
        // A window already fullscreen or pinned is where policy put it; adopting
        // would rip it out of that membership, so drop the stand-in instead and
        // leave the window alone. A rule-placed widget, and a dialog/modal owned
        // by another window, are the same call, except for an adopt stashed at
        // first commit: its token outranks both and its app-id match already
        // passed over both, so it must not lose to them at the flush.
        let beats_rules = origin == AdoptOrigin::FirstCommit;
        if self.is_window_fullscreen(window)
            || self.is_pinned(window)
            || (!beats_rules
                && (window.is_widget() || window.parent_surface().is_some() || window.is_modal()))
        {
            tracing::debug!(
                "relaunch adopt of {sid:?} skipped: window is fullscreen/pinned/widget/dialog; dismissing stand-in"
            );
            // The window still answers this stand-in's relaunch, so it inherits
            // the command as an adopting window would.
            if let Some(s) = self.find_suspended(sid)
                && RelaunchCommand::get(window).is_none()
            {
                RelaunchCommand::set(window, s.relaunch_command.borrow().clone());
            }
            self.dismiss_suspended(sid);
            return;
        }
        self.adopt_relaunched(window, root, sid);
        if let Some(toplevel) = window.toplevel() {
            toplevel.send_configure();
        }
    }

    /// Stash an adopt a live grab held back. One window can only ever adopt one
    /// stand-in, so a second match on the same surface supersedes the first and
    /// the superseded relaunch falls back to its TTL. Order is insertion order,
    /// so two windows of one app racing for the same stand-in resolve by which
    /// deferred first rather than by hash order.
    ///
    /// Keyed on the surface alone, so a later placement pass — where the token
    /// stash is spent and only the identity fallback can still match — may
    /// supersede the entry with a *different* stand-in of the same app (FIFO
    /// over the pending relaunches), retargeting the adopt away from the one the
    /// token named.
    pub(crate) fn defer_adoption(
        &mut self,
        root: &WlSurface,
        sid: SuspendedId,
        origin: AdoptOrigin,
    ) {
        match self.deferred_adoptions.iter_mut().find(|d| d.root == *root) {
            // The target is superseded, the origin is not — in either
            // direction. It decides whether the entry hides its window, so
            // swapping a first-commit entry for an activation pops the window
            // into view mid-drag and then skips the reveal the drain owes it,
            // and swapping the other way hides a window the user has been
            // looking at all along. The first verdict also already beat the
            // window rules, and that stands.
            Some(slot) => slot.sid = sid,
            None => self.deferred_adoptions.push(DeferredAdopt {
                root: root.clone(),
                sid,
                origin,
            }),
        }
    }

    /// Whether a stashed adopt still has both ends — the pending relaunch it
    /// was minted for, and the stand-in whose slot it would take. Either gone
    /// and it can never land, whatever the grab does.
    pub(crate) fn relaunch_target_live(&self, sid: SuspendedId) -> bool {
        self.pending_relaunches.contains_key(&sid) && self.find_suspended(sid).is_some()
    }

    /// Whether a relaunched window rooted at `surface` is waiting on a deferred
    /// adopt that has not landed yet. Such a window is staged and placed, but
    /// the placement is a holding pattern the flush will teleport it out of, so
    /// it is kept off the screen and out of every canvas relation until then —
    /// drawing it would show the user a window at a site it is about to leave,
    /// on top of whatever is really there.
    ///
    /// Only the first-commit origin hides: the activation origin defers an
    /// *already placed* window (the flush's own re-check aside, the handler
    /// stashes only when the surface has left `map_pending`), which the user
    /// has been looking at — and possibly dragging — all along.
    ///
    /// The stash itself is the flag, so nothing can desync from the reveal.
    pub(crate) fn root_hidden_by_deferred_adopt(&self, surface: &WlSurface) -> bool {
        self.deferred_adoptions
            .iter()
            .any(|d| d.root == *surface && d.origin == AdoptOrigin::FirstCommit)
    }

    /// [`Self::root_hidden_by_deferred_adopt`] for callers holding an element
    /// rather than a surface. Guarded on the (near-always empty) stash first, so
    /// the surface lookup never runs on the per-motion hit-test walks.
    pub(crate) fn hidden_by_deferred_adopt<Q: WaylandFocus>(&self, element: &Q) -> bool {
        !self.deferred_adoptions.is_empty()
            && element
                .wl_surface()
                .is_some_and(|s| self.root_hidden_by_deferred_adopt(&s))
    }

    /// Whether a client's fullscreen / maximize request has to be queued for
    /// someone else to apply rather than taken now. Before the first sized
    /// commit the geometry is still (0,0), which poisons the saved size and
    /// lets the placement clobber the result. While a deferred adopt hides the
    /// window there is nothing drawn to fullscreen: the render skip and the
    /// fullscreen cull would between them empty the output — a black screen
    /// until the button comes up — and a fit would pan the camera onto a rect
    /// nothing is drawn at. Both queues are applied by whoever clears the
    /// condition, the placement or the reveal.
    pub(crate) fn queues_geometry_request(&self, surface: &WlSurface) -> bool {
        self.map_pending.contains_key(surface) || self.root_hidden_by_deferred_adopt(surface)
    }

    pub(crate) fn request_fullscreen(
        &mut self,
        surface: &WlSurface,
        client_output: Option<Output>,
    ) {
        if self.queues_geometry_request(surface) {
            self.pending_fullscreen
                .insert(surface.clone(), client_output);
            return;
        }
        if let Some(window) = self.window_for_surface(surface) {
            let target = self.resolve_fullscreen_output(surface, client_output);
            self.enter_fullscreen(&window, target);
        }
    }

    pub(crate) fn request_unfullscreen(&mut self, surface: &WlSurface) {
        self.pending_fullscreen.remove(surface);
        if let Some(output) = self.find_fullscreen_output_for_surface(surface) {
            self.exit_fullscreen_on(&output);
        }
    }

    pub(crate) fn request_maximize(&mut self, surface: &WlSurface) {
        if self.queues_geometry_request(surface) {
            self.pending_fit.insert(surface.clone());
            return;
        }
        if let Some(window) = self.window_for_surface(surface) {
            self.decoration_fit(&window);
        }
    }

    pub(crate) fn request_unmaximize(&mut self, surface: &WlSurface) {
        self.pending_fit.remove(surface);
        if let Some(window) = self.window_for_surface(surface) {
            self.decoration_unfit(&window);
        }
    }

    /// Put a window the stash was hiding back on screen at the placement it has
    /// been holding. Everything the suppression withheld has to be handed over
    /// here, because the placement pass that would have done it is long past.
    pub(crate) fn reveal_deferred_adopt(
        &mut self,
        root: &WlSurface,
        origin: AdoptOrigin,
        cause: RevealCause,
    ) {
        if origin != AdoptOrigin::FirstCommit {
            return;
        }
        // Nothing to show for a surface whose window has already left the stage,
        // or one being torn down — the drain is the whole of the reveal there.
        // Load-bearing for `cleanup_surface_state`, which reveals *after*
        // removing the per-surface entries this writes back: the crash route
        // reaches it with the window still staged, and only the dead surface
        // stops the reveal from re-seeding what was just cleared.
        let Some(window) = self.window_for_surface(root).filter(|_| root.alive()) else {
            return;
        };
        // Not on the adopt path: `Stage::replace` hands the window the stand-in's
        // `ElementId`, and the adopt drops the animation entries for both ids on
        // the way, so an open armed here on the pre-replace id is never read. The
        // stand-in crossfading into the slot is that path's arrival.
        if cause != RevealCause::Adopt {
            self.start_window_open_animation(&window);
        }
        // The placement's own refresh found no rect to write (a hidden window
        // has no snap rect at all), and on every path but the adopt nothing else
        // ever writes one — leaving the window outside the reflow's grow test
        // and without the shrink protection its close reads.
        let client = StageWindow::Client(window.clone());
        self.refresh_stable_snap_rect(&client);
        // The placement's raise/focus was suppressed with the rest, so the
        // window is absent from the focus history entirely: Alt-Tab skips it,
        // and an adopt that follows finds no history slot to restore. Widgets
        // and `focus_on_open = false` keep their exemption.
        let may_focus =
            Self::rule_allows_focus_on_map(driftwm::config::applied_rule(root).as_ref());
        // The background arm of the placement never focuses or raises a window
        // it tucked behind a fullscreen one, and the reveal stands in for that
        // placement. Asked against the membership as it is now, since the
        // fullscreen may well have exited during the deferral.
        let behind_fullscreen = self
            .output_for_window(&window)
            .is_some_and(|o| self.is_output_fullscreen(&o));
        if may_focus {
            if cause == RevealCause::Abandoned || behind_fullscreen {
                // An abandoned reveal has let the keyboard move on for a whole
                // relaunch deadline, and a window tucked behind a fullscreen one
                // was never promised the focus in the first place. Both still owe
                // it the cycle, joined at the far end rather than the front.
                self.join_focus_history_last(&client);
            } else {
                let serial = SERIAL_COUNTER.next_serial();
                self.raise_and_focus(&window, serial);
            }
        }
        // A fullscreen or maximize the client asked for while it was hidden was
        // queued instead of applied. An abandoned reveal is the one cause that
        // must not hand it over: nothing was released, so the drag that forced
        // the deferral may still be running, and entering fullscreen would flip
        // the screen to an app the user never saw arrive, take the keyboard off
        // what they were typing into, and park a camera the drag is still
        // pushing. There is no later pass to hold the request for, so it goes
        // with the entry that was abandoned.
        if cause == RevealCause::Abandoned {
            self.pending_fullscreen.remove(root);
            self.pending_fit.remove(root);
        }
        // An adopt lands in this same dispatch and teleports the window into the
        // stand-in's slot, so the request waits for that: a fit measured here
        // frames the holding placement and parks the camera on a rect the
        // teleport then moves the window out of, and a fullscreen entered here
        // saves the holding placement as the rect its exit restores — losing the
        // slot the user dragged the stand-in to. The flush hands it over once
        // the window has the slot.
        if cause != RevealCause::Adopt {
            self.apply_queued_geometry_request(root, false);
            self.window_placed_fresh(&window);
        }
    }

    /// Hand over a fullscreen / maximize the client asked for while its window
    /// was hidden and [`Self::queues_geometry_request`] queued instead of
    /// applying. Fullscreen wins when a client asked for both. `navigates` as in
    /// [`Self::enter_fullscreen_as`].
    pub(crate) fn apply_queued_geometry_request(&mut self, root: &WlSurface, navigates: bool) {
        let Some(window) = self.window_for_surface(root) else {
            return;
        };
        let fullscreen = self.pending_fullscreen.remove(root);
        let fit = fullscreen.is_none() && self.pending_fit.remove(root);
        if let Some(client_output) = fullscreen {
            let target = self.resolve_fullscreen_output(root, client_output);
            self.enter_fullscreen_as(&window, target, navigates);
        } else if fit {
            // The fit configures its own size, so a stable rect the adopt is
            // still owed — payable only on a commit at the adopted size — would
            // never come due, and a plain fit writes none of its own: the window
            // would end up with no settled footprint at all. Pay it here against
            // the slot the adopt put it in, which is exactly the pre-fit rect a
            // plain fit means to keep as the window's cluster identity (a
            // snapped fit then caches its fitted rect over it).
            // A fullscreen needs no such payment — its exit configures the
            // adopted size back and the debt settles then, at a rect that exists
            // again.
            self.settle_owed_adopt_rect(&window, root);
            self.decoration_fit(&window);
        }
    }

    /// Pay off the stable snap rect an adopt is owing, at the rect the adopt put
    /// the window in rather than the size the client has committed — for a
    /// caller about to move the window somewhere the debt's own settle can never
    /// be reached from.
    fn settle_owed_adopt_rect(&mut self, window: &Window, root: &WlSurface) {
        let Some(adopt_size) = self.pending_adopt_settle.remove(&root.id()) else {
            return;
        };
        let Some(loc) = self.stage.position_of(window) else {
            return;
        };
        self.cache_stable_snap_rect(window, loc, adopt_size);
    }

    /// Take `root` out of the stash and hand back what the hiding withheld,
    /// immediately before the adopt that ends it. Revealed under the adopt's own
    /// cause, so the reveal leaves the crossfade and the queued geometry request
    /// to the adopt that follows.
    fn end_hiding_for_adopt(&mut self, root: &WlSurface) {
        let Some(idx) = self.deferred_adoptions.iter().position(|d| d.root == *root) else {
            return;
        };
        let entry = self.deferred_adoptions.remove(idx);
        self.reveal_deferred_adopt(&entry.root, entry.origin, RevealCause::Adopt);
    }

    /// Drop the stashed adopts that can never land — their pending relaunch was
    /// swept past its deadline, their stand-in was dismissed, or an adopt of the
    /// same stand-in cancelled the relaunch out from under a second entry — and
    /// reveal the windows they were hiding.
    ///
    /// Runs on the per-frame tick because nothing else revisits a stashed entry:
    /// the flush fires only off a grab release, and a deferral can outlive every
    /// grab there is (a client resize whose client never commits again holds one
    /// with no grab live at all). Without this a window could stay invisible for
    /// the rest of the session; with it the relaunch TTL bounds the wait.
    pub fn sweep_deferred_adoptions(&mut self) {
        if self.deferred_adoptions.is_empty() {
            return;
        }
        let abandoned: Vec<WlSurface> = self
            .deferred_adoptions
            .iter()
            .filter(|d| !self.relaunch_target_live(d.sid))
            .map(|d| d.root.clone())
            .collect();
        for root in abandoned {
            let Some(idx) = self.deferred_adoptions.iter().position(|d| d.root == root) else {
                continue;
            };
            // Taken out one at a time, each immediately before its own reveal: a
            // reveal walks every window (pointer focus, snap rects), and a second
            // entry waiting its turn has to still read as hidden there.
            let entry = self.deferred_adoptions.remove(idx);
            self.reveal_deferred_adopt(&entry.root, entry.origin, RevealCause::Abandoned);
        }
    }

    /// Queue the adoptions a grab held back for the moment the current dispatch
    /// unwinds. An adopt moves windows and focus, and a grab's teardown runs
    /// inside the pointer mutex, so it can't run inline from there. Called from
    /// every point a grab this stash can wait on releases: a move grab's disarm,
    /// and the commit that settles a client resize back to `ResizeState::Idle`.
    pub(crate) fn schedule_deferred_adoptions(&mut self) {
        if self.deferred_adoptions.is_empty() {
            return;
        }
        self.loop_handle
            .insert_idle(|data| data.flush_deferred_adoptions());
    }

    /// Land the deferred adoptions whose grab has let go. Each entry re-runs the
    /// full decision, so one still held by a second grab simply stays stashed
    /// rather than blocking the rest; it rides that second grab's own scheduling
    /// point, and deliberately does not re-arm an idle here — an always-pending
    /// idle makes the event loop spin.
    ///
    /// A relaunch the TTL swept while the grab was held is not revived: the
    /// window keeps the placement it already has and the stand-in stays behind
    /// as a stale duplicate — the end state of any relaunch that outlives its
    /// deadline.
    pub(crate) fn flush_deferred_adoptions(&mut self) {
        // Walked over the live stash by root rather than over a drained copy: a
        // reveal walks every window (pointer focus, snap rects), and an entry
        // still waiting its turn has to read as hidden while that runs. Each
        // root is taken at most once, so an entry re-deferred below rides the
        // next flush instead of looping here.
        let roots: Vec<WlSurface> = self
            .deferred_adoptions
            .iter()
            .map(|d| d.root.clone())
            .collect();
        for root in roots {
            let Some(idx) = self.deferred_adoptions.iter().position(|d| d.root == root) else {
                continue;
            };
            let (sid, origin) = (
                self.deferred_adoptions[idx].sid,
                self.deferred_adoptions[idx].origin,
            );
            // No stage window behind the surface — destroyed, or unmapped to
            // hide — so the entry leaves with the drain rather than waiting for
            // a remap: the stand-in stays as a stale duplicate, and a window
            // that does come back is placed fresh.
            let Some(window) = self.window_for_surface(&root) else {
                self.deferred_adoptions.remove(idx);
                continue;
            };
            let target_live = self.relaunch_target_live(sid);
            // Asked here rather than left to `resolve_placed_adopt`, which
            // answers it the same way: a second grab holding either side keeps
            // the entry where it is, and the window has to stay hidden across
            // that instead of being revealed and hidden again in one dispatch.
            if target_live && self.adopt_fights_a_grab(&window, sid) {
                continue;
            }
            self.deferred_adoptions.remove(idx);
            // With no token to answer, a front window was stashed for its size:
            // drop it if it left that size during the grab, or if the window and
            // the stand-in were dragged apart. Not one stashed at its first
            // commit, which is hidden and owed the reveal below.
            if origin == AdoptOrigin::Activation
                && self
                    .pending_relaunches
                    .get(&sid)
                    .is_some_and(|p| p.token.is_none())
                && self.standin_behind(&window) == Some(sid)
                && !self.came_to_the_slots_size(&window, sid)
            {
                continue;
            }
            // Ahead of the adopt, and in the same dispatch as it: the window is
            // visible from here on, and no frame may be composed showing it at
            // the placement it is about to be teleported out of.
            let cause = if target_live {
                RevealCause::Adopt
            } else {
                RevealCause::Released
            };
            self.reveal_deferred_adopt(&root, origin, cause);
            // A relaunch the TTL swept, or a stand-in dismissed, while the grab
            // was held leaves the window where the reveal just put it.
            if !target_live {
                continue;
            }
            self.resolve_placed_adopt(&window, &root, sid, origin);
            // The reveal held this back so the adopt could take the slot first;
            // it applies against the rect the window actually ended up with,
            // whether the adopt landed or a carve-out dropped the stand-in. Only
            // a first-commit entry ever hides its window, so only that origin
            // can have a queued request to hand over.
            if origin == AdoptOrigin::FirstCommit {
                self.apply_queued_geometry_request(&root, false);
            }
        }
    }

    /// The content position and size stand-in `s` hands the window that adopts
    /// it.
    ///
    /// A CSD-origin stand-in shrank its body under the bar at conversion, so
    /// the app gets the full window back: above the body by the current bar
    /// height, sized to include it. If the bar height changed while suspended
    /// the outer rect drifts by the difference, as a live SSD window's does on
    /// reload. An SSD-origin adopt keeps the body rect; the bar re-attaches via
    /// the normal decoration path.
    pub(super) fn adopt_rect(&self, s: &Rc<SuspendedWindow>) -> (CanvasLoc, Size<i32, Logical>) {
        let suspended = StageWindow::Suspended(s.clone());
        let pos = self.stage.position_of(&suspended).unwrap_or_default();
        let body_size = s.size.get();
        if !s.csd {
            return (pos, body_size);
        }
        let bar = self.window_ssd_bar(&suspended);
        (
            pos - Point::from((0, bar)),
            Size::from((body_size.w, body_size.h + bar)),
        )
    }

    /// Adopt `window` (a relaunched client's freshly-mapped toplevel) into
    /// suspended window `sid`: a compound stage op — remove the window's own
    /// fresh entry (its `ElementId` discarded), then `Stage::replace` the
    /// suspended entry so the window inherits its z-slot, `ElementId`, and
    /// canvas position, sized to the body rect. Purges the suspended chrome
    /// caches, moves focus intent onto the adopted window if the suspended held
    /// it, ends the pending relaunch, and writes the session through. Camera is
    /// untouched; the caller sends the body-size configure.
    pub(crate) fn adopt_relaunched(&mut self, window: &Window, root: &WlSurface, sid: SuspendedId) {
        let Some(s) = self.find_suspended(sid) else {
            return;
        };
        // The adopt is the end of the hiding: from here the window holds the
        // stand-in's slot on screen, and the raise and focus below are the ones
        // it keeps. Left stashed, the primitives would refuse the adopt's own
        // refocus and leave the keyboard aimed at a stand-in the `replace` is
        // about to consume. The flush drains its entry a step earlier, but a
        // later placement pass and a re-presented relaunch token both arrive
        // here with the entry still in — so the invariant is asserted where the
        // adopt is, not at each route into it.
        self.end_hiding_for_adopt(root);
        let suspended = StageWindow::Suspended(s.clone());
        let was_in_front = self.place_behind(window).as_ref() == Some(&suspended);
        let covered = self.has_front_window(sid);
        self.forget_front_window(root);
        let pos = self.stage.position_of(&suspended).unwrap_or_default();
        // Ahead of the relaunch's cancel below, which takes its place with it.
        self.young_window_adopted(window, &s, pos);
        note_arrival(window);

        let (adopt_pos, adopt_size) = self.adopt_rect(&s);

        // Inherit the suspended window's focus if it held it (a relaunch the
        // user is waiting on ends up focused), or the splash in front of it
        // does; focus that already moved on is left where it is.
        let refocus = matches!(
            self.window_focus,
            Some(crate::state::FocusIntent::Suspended(held)) if held == sid
        ) || self.front_window_yields_focus(sid)
            || self
                .window_focus_surface()
                .is_some_and(|t| focus_belongs_to_toplevel(&t.0, root));

        // `remove` below drops the adopted window from the focus history; the
        // refocus path re-seats it at the front, but a non-refocus adopt (an
        // already-open window forwarding the token while a newer window holds
        // focus) must keep its prior MRU slot or the window silently vanishes
        // from the Alt-Tab cycle until it is next focused. Capture the slot now.
        let client = StageWindow::Client(window.clone());
        let history_slot = self.stage.focus_history().iter().position(|w| *w == client);

        // Crossfade the departing stand-in over the window that takes its slot
        // (backend-gated — headless never accumulates render transients), unless
        // a splash is in front: a fade draws above every window. Drop animation
        // entries for both involved ids: the discarded fresh entry and the
        // suspended entry the window inherits.
        if self.backend.is_some() && !covered {
            // Read before the relaunch is cancelled and focus moves below, so the
            // fade keeps the chrome the user was actually looking at.
            let launching = self.is_suspended_launching(sid);
            let focused = self.gated_suspended_focus() == Some(sid);
            self.standin_fades.push(crate::render::StandInFade {
                suspended: s.clone(),
                loc: pos,
                launching,
                focused,
                // A representation exchange, not a close: alpha only.
                shrink: 1.0,
                progress: 0.0,
            });
        }
        if let Some(id) = self.stage.id_of(&client) {
            self.window_animations.remove(id);
            self.drop_resize_crossfade(id);
        }
        if let Some(id) = self.stage.id_of(&suspended) {
            self.window_animations.remove(id);
            self.drop_resize_crossfade(id);
        }

        // The adopt places the window in the stand-in's slot; the adopt
        // configure's own resize is exactly the commit an owed recenter would
        // complete on.
        self.drop_owed_recenter(window);

        // Compound replace: the fresh entry must leave before the suspended
        // entry is replaced, or the same window would sit in two z-slots and
        // trip the duplicate-window invariant.
        self.stage.remove(&StageWindow::Client(window.clone()));
        self.stage
            .replace(&suspended, StageWindow::Client(window.clone()));
        self.stage.set_position(window, adopt_pos);
        // A widget is painted beneath every window and the hit tests walk the
        // stage, so it cannot keep a stand-in's slot among the windows.
        if window.is_widget() {
            self.enforce_below_windows();
        }
        // The adopted window restores (fit/fullscreen round-trips) to its
        // reassembled size.
        self.stage.set_restore_size_if_missing(window, adopt_size);
        // Owe the stable snap rect rather than assert one now: the client is
        // still committing whatever size it mapped with, so any rect written
        // here is a footprint it has not drawn. An entry left over from the
        // window's pre-adopt slot is just as stale, so it goes too — the commit
        // handler seeds off the first frame that actually carries `adopt_size`.
        self.stable_snap_rects.remove(&root.id());
        self.pending_adopt_settle.insert(root.id(), adopt_size);

        // Fill the reassembled window rect. The caller decides when the
        // configure is sent (first-commit path folds it into the initial
        // configure).
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.size = Some(adopt_size);
                // The window's own entry left with the `remove` above, taking any
                // fit state with it, and the inherited one never had any — so a
                // Maximized left set here is one the client can never shed: its
                // restore button would dispatch an unmaximize_request that
                // `unfit_window` silently drops.
                state.states.unset(xdg_toplevel::State::Maximized);
            });
        }

        // Drop the suspended chrome caches; the adopted client renders its own.
        self.decorations.remove(&DecorationKey::Suspended(sid));
        self.render
            .border_cache
            .remove(&DecorationKey::Suspended(sid));
        self.render
            .shadow_cache
            .remove(&DecorationKey::Suspended(sid));

        self.cancel_pending_relaunch(sid);

        if RelaunchCommand::get(window).is_none() {
            RelaunchCommand::set(window, s.relaunch_command.borrow().clone());
        }

        if refocus {
            let serial = SERIAL_COUNTER.next_serial();
            self.set_window_focus(Some(crate::state::FocusTarget(root.clone())), serial);
            // The `remove` above dropped the window from MRU history; if it was
            // already the seat focus (post-map path) the `set_focus` is a no-op
            // and `focus_changed` won't re-add it, so push it back explicitly.
            self.update_focus_history(root);
            // Activation is no longer granted at birth, and adoption skips the
            // normal placement's activation, so stage the adopted window's
            // Activated hint here — it rides the decoration-tail configure the
            // caller sends, and any displaced peer is deactivated on the wire.
            self.activate_riding_batch(window);
            // The slot may lie under windows the front window, which the user
            // was in, stood above.
            if was_in_front {
                self.stage.raise_with_children(&client);
                self.enforce_below_windows();
            }
        } else if let Some(idx) = history_slot {
            self.stage.restore_focus_history_at(&client, idx);
        } else {
            self.join_focus_history_last(&client);
        }

        // Hold the adopted rect from the first frame: the client is still
        // committing buffers at whatever size it mapped with until it acks the
        // configure the caller is about to send, so without this it draws
        // undersized beneath the fading stand-in chrome — a flicker instead of a
        // crossfade. Seeding the chase with from == target holds the slot until
        // the ack lands, then it bends to the real geometry.
        self.begin_geometry_animation_seeded(
            window,
            Rectangle::new(adopt_pos.to_f64(), adopt_size.to_f64()),
            crate::state::window_animation::AnimSpace::Canvas,
            Some(adopt_size),
            crate::state::window_animation::GeometryRole::Normal,
            // The window has inherited this slot, so fill it: capping here would
            // render it undersized in the corner of the slot under the crossfade.
            crate::state::window_animation::ContentPolicy::Stretch,
            None,
        );

        // Arm the debounce rather than writing through: an adoption can be
        // reached from an idle callback in a teardown batch, and no handler may
        // rebuild the envelope synchronously (see `session_store_mark_dirty`).
        self.session_store_mark_dirty();
    }
}
