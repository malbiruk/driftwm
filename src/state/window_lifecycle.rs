//! The window mutation chokepoint: `map_window`, `raise_window`,
//! `unmap_window` and the stacking rules around them. Everything that changes
//! which windows exist or how they stack routes through here so stage
//! membership, the activation hint, and per-output leaves stay in step — the
//! `Space` clippy lint and `verify_stage_invariants` exist to catch anything
//! that goes around it.
//!
//! Also the per-surface teardown sweep, shared by the normal and crash
//! shutdown paths so the two cannot drift apart and leak. The per-iteration
//! housekeeping the main loop and the test pump share,
//! `refresh_and_flush_clients`, lives here too: it is where a window whose
//! client died without an `unmap_window` leaves the stage.

use driftwm::canvas::CanvasLoc;
use driftwm::config::AppliedWindowRule;
use driftwm::window_ext::WindowExt;
use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::seat::WaylandFocus;

use super::{DriftWm, RevealCause, StageWindow};

impl DriftWm {
    /// Push any `below` windows to the bottom of the z-order.
    /// Called after every raise to maintain stacking.
    pub fn enforce_below_windows(&mut self) {
        self.render.blur_geometry_generation += 1;
        self.stage.enforce_stacking();
    }

    /// Raise `window`, then its child windows, so a child/modal dialog stays
    /// directly above its own parent without jumping over unrelated windows
    /// that sit higher in the stack.
    pub fn raise_with_children(&mut self, window: &StageWindow) {
        // The stage does the raising and returns the raise order; activation is
        // exclusive to the topmost of it (the order's last element). Toggling it
        // per raised window instead would ping-pong the hint and flush a burst
        // of configures between a parent and its modal child. A stand-in target
        // no-ops its own `set_activated`, but exclusivity still clears the
        // previously-active client's hint — so focusing a stand-in deactivates
        // the client that had focus.
        if let Some(top) = self.stage.raise_with_children(window).last().cloned() {
            self.set_activated_exclusive(&top);
        }
    }

    /// Map (or move) `window` at `pos`, exclusively activating it if
    /// `activate` is set.
    pub fn map_window(
        &mut self,
        window: impl Into<StageWindow>,
        pos: impl Into<CanvasLoc>,
        activate: bool,
    ) {
        let window = window.into();
        self.stage.map(window.clone(), pos);
        if window.suspended().is_some() {
            self.raise_covered_front_windows();
        }
        if activate {
            self.set_activated_exclusive(&window);
        }
    }

    /// The one z-raise with no deferred-adopt gate of its own. Its callers each
    /// establish that separately — one runs before a window can be stashed at
    /// all, the other only on a path a queued geometry request has already
    /// intercepted — so this offers a new caller no protection to inherit.
    pub fn raise_window(&mut self, window: &Window, activate: bool) {
        self.stage.raise(window);
        if activate {
            self.set_activated_exclusive(window);
        }
    }

    /// Remove `window` from the stage and send its per-output leaves. The stage
    /// side also purges it from the focus history (clamping any active cycle)
    /// and from the stage's fullscreen membership. The `fullscreen` viewport
    /// half (camera restore) is NOT handled here — a caller unmapping a
    /// fullscreen window must tear that down first, as `toplevel_destroyed` does.
    pub fn unmap_window(&mut self, window: &Window) {
        // Belt and braces: the dead-id sweep in `refresh_and_flush_clients` also
        // covers this, but drop eagerly so a re-map can't briefly resolve a
        // stale animation entry.
        if let Some(id) = self.stage.id_of(window) {
            self.window_animations.remove(id);
            self.drop_resize_crossfade(id);
        }
        self.stage.remove(window);
        super::membership::send_output_leaves(window);
    }

    /// Drop every per-surface map/cache entry keyed by `surface`. Shared by the
    /// normal and crash shutdown paths so the two can't drift apart and leak.
    /// Removal only, apart from the deferred-adopt reveal below — focus /
    /// fullscreen recovery stays at the call sites. Safe on non-toplevel
    /// surfaces: the extra lookups just miss.
    pub fn cleanup_surface_state(&mut self, surface: &WlSurface) {
        let id = surface.id();
        self.decorations
            .remove(&crate::decorations::DecorationKey::Surface(id.clone()));
        self.pending_ssd.remove(&id);
        self.pending_recenter.remove(&id);
        self.stable_snap_rects.remove(&id);
        self.pending_adopt_settle.remove(&id);
        self.pending_resizes.remove(&id);
        // `resolve_suspend_conversion` consumes the unmap snapshot on the normal
        // destroy path; drop it here too so a surface torn down through a path
        // that never reached that consume (the wl_surface-level cleanup safety
        // net) can't strand a snapshot past its surface.
        self.unmap_snapshots.remove(&id);
        // Captured close pixels are consumed at teardown; drop any that outlive
        // their surface (never-closed hide-to-tray captures, skipped animations).
        self.close_pixels.remove(&id);
        self.map_pending.remove(surface);
        self.pending_fit.remove(surface);
        self.pending_fullscreen.remove(surface);
        // blur_cache is keyed per output, so drop every output's entry for this surface.
        self.render.blur_cache.retain(|(_, sid), _| sid != &id);
        self.render
            .shadow_cache
            .remove(&crate::decorations::DecorationKey::Surface(id.clone()));
        self.render
            .border_cache
            .remove(&crate::decorations::DecorationKey::Surface(id.clone()));
        // capture_state keys this surface's texture/damage tracker under "cap-tl:".
        self.render
            .capture_state
            .remove(&format!("cap-tl:{:?}", id));
        self.image_copy_capture_state.remove_toplevel(surface);
        // A relaunched surface that died while a grab held its adopt back must
        // not leave that stash behind (the pending relaunch itself is keyed by
        // suspended id and GC'd on its own deadline). Drained through the reveal
        // like every other exit from the stash, so no path can leave a window
        // hidden for an adopt that will never come. It runs *after* the removals
        // above and would write some of them back — the reveal's own `alive()`
        // guard is what stops that, not the call order: the crash route gets
        // here with the window still on the stage, and only its dead surface
        // turns the reveal into a plain drain.
        if let Some(idx) = self
            .deferred_adoptions
            .iter()
            .position(|d| d.root == *surface)
        {
            let entry = self.deferred_adoptions.remove(idx);
            self.reveal_deferred_adopt(&entry.root, entry.origin, RevealCause::Abandoned);
        }
        // Read, not dropped: the young record goes at the end of
        // `toplevel_destroyed`, which on a client disconnect runs after this.
        let left_behind = self.anchor_left_behind(surface);
        for pending in self.map_pending.values_mut() {
            if pending
                .anchor
                .as_ref()
                .is_some_and(|w| w.wl_surface().is_some_and(|s| &*s == surface))
            {
                pending.anchor = left_behind.clone();
            }
        }
    }

    /// Drop dead windows and popups, and bring the outputs each window is entered
    /// on up to date. Runs every loop turn and again after each rendered output.
    pub(crate) fn sweep_dead_and_refresh_outputs(&mut self) {
        self.stage.retain_alive();
        self.refresh_window_outputs();
        self.popups.cleanup();
    }

    /// The per-iteration duties shared by the main loop and the test server
    /// pump, so the two can't drift apart; runs even on idle (no-render) turns.
    /// The adoption sweep sits behind the dead-window sweep on purpose — it
    /// adopts by stage lookup, and a window whose client died in this
    /// iteration's dispatch must be gone first — and ahead of the pull, so a
    /// reveal is re-seated in the iteration that made it.
    pub fn refresh_and_flush_clients(&mut self) {
        self.sweep_dead_and_refresh_outputs();
        // Prune animation entries whose window left the stage — covers crash
        // paths (no `unmap_window`) and lets the fixture baseline drain without
        // a tick source.
        let stage = &self.stage;
        self.window_animations
            .retain_ids(|id| stage.window_by_id(id).is_some());
        // Same sweep for the crossfade halves. It covers teardown only: the id
        // survives `Stage::replace`, so conversion and adoption drop theirs at
        // the replace itself.
        self.resize_captures
            .retain_ids(|id| stage.window_by_id(id).is_some());
        self.resize_crossfades
            .retain(|id, _| stage.window_by_id(*id).is_some());
        self.sweep_deferred_adoptions();
        self.refresh_pointer_focus();
        self.release_replaced_buffers();
        self.display_handle.flush_clients().ok();
    }

    pub fn window_for_surface(&self, surface: &WlSurface) -> Option<Window> {
        self.stage
            .windows()
            .find(|w| w.wl_surface().as_deref() == Some(surface))
            .and_then(|w| w.client())
            .cloned()
    }

    /// The window rules matching `window` right now, resolved against the live
    /// config rather than read off the map-time copy `config::applied_rule`
    /// holds. The placement pass resolves that copy through here; after mapping,
    /// its only use is the `pass_keys` / `pass_mouse` exception, so a reload
    /// applies immediately.
    pub(crate) fn live_rule_for(&self, window: &Window) -> Option<AppliedWindowRule> {
        let app_id = window.app_id_or_class().unwrap_or_default();
        let title = window.window_title().unwrap_or_default();
        self.config.resolve_window_rules(&app_id, &title)
    }

    /// The stage window owning `surface`, following subsurface parents and then
    /// the xdg-popup parent chain. `window_for_surface` matches only a
    /// toplevel's own surface, so it can't resolve a popup or subsurface — this
    /// does.
    ///
    /// Two `None`s here are answers, not gaps: a popup whose parent isn't set yet
    /// (a layer-shell popup before `get_popup`, or a dead one) has no root to
    /// climb to, and a layer-parented popup climbs to the layer surface, which is
    /// no stage window.
    pub(crate) fn window_for_surface_root(&self, surface: &WlSurface) -> Option<Window> {
        self.window_for_surface(&self.surface_root(surface)?)
    }

    /// Whether a rule hides the window or panel that `surface` belongs to from
    /// captures, popups and subsurfaces included. A surface that belongs to
    /// neither counts as hidden.
    pub(crate) fn hidden_from_captures(&self, surface: &WlSurface) -> bool {
        let Some(root) = self.surface_root(surface) else {
            return true;
        };
        if self.window_for_surface(&root).is_some() {
            return driftwm::config::applied_rule(&root)
                .is_some_and(|rule| rule.hidden_from_captures());
        }
        let on_canvas = self
            .canvas_layers
            .iter()
            .position(|layer| layer.surface.wl_surface() == &root);
        let rule = match on_canvas {
            Some(idx) => self.canvas_layer_applied_rule(idx),
            None => match self.find_layer(&root) {
                Some(layer) => self.config.resolve_layer_rules(layer.namespace()),
                None => return true,
            },
        };
        rule.hidden_from_captures()
    }

    fn surface_root(&self, surface: &WlSurface) -> Option<WlSurface> {
        let mut root = surface.clone();
        // Subsurface parents only — this stops at a popup rather than crossing
        // into its parent.
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        if let Some(kind) = self.popups.find_popup(&root) {
            // Climbs the whole popup chain internally, so a nested popup
            // resolves in this one call.
            root = smithay::desktop::find_popup_root_surface(&kind).ok()?;
        }
        Some(root)
    }

    /// `window`'s parent, that one's parent and so on, nearest first; capped at
    /// ten against circular parents.
    pub(crate) fn ancestors(&self, window: &Window) -> Vec<Window> {
        let mut chain = Vec::new();
        let mut next = window.parent_surface();
        while let Some(surface) = next.take()
            && chain.len() < 10
            && let Some(parent) = self.window_for_surface(&surface)
        {
            next = parent.parent_surface();
            chain.push(parent);
        }
        chain
    }
}
