//! Lookup, focus, centring and dismissal of suspended windows (the
//! compositor-drawn stand-ins left behind when a window is suspended).
//! Rendering lives in the render module; turning a window into a stand-in in
//! `suspend_conversion.rs`, relaunching its app in `relaunch.rs`, and the
//! returning window taking its slot in `adoption.rs`.

use std::rc::Rc;

use smithay::utils::{IsAlive, Point, SERIAL_COUNTER};

use crate::decorations::DecorationKey;
use crate::state::{DriftWm, NavZoom, StageWindow, SuspendedId, SuspendedWindow};

impl DriftWm {
    /// The suspended element with `id`, if it's on the stage.
    pub fn find_suspended(&self, id: SuspendedId) -> Option<Rc<SuspendedWindow>> {
        self.stage
            .windows()
            .filter_map(|w| w.suspended())
            .find(|s| s.id == id)
            .cloned()
    }

    /// Focus + raise a suspended window (its body was clicked/tapped). Focus is
    /// intent-only: a suspended window holds no seat keyboard focus.
    pub fn focus_and_raise_suspended(&mut self, id: SuspendedId) {
        let Some(s) = self.find_suspended(id) else {
            return;
        };
        let element = StageWindow::Suspended(s);
        // Go through the `DriftWm` wrapper (not `stage` directly) so the previous
        // client's xdg `activated` hint clears when focus moves to the stand-in.
        self.raise_with_children(&element);
        self.raise_covered_front_windows();
        self.enforce_below_windows();
        let serial = SERIAL_COUNTER.next_serial();
        self.set_suspended_focus(id, serial);
    }

    /// Focus + raise a suspended window and pan the active output's camera to
    /// bring it to the `focus_placement` point unconditionally — the stand-in
    /// counterpart of `navigate_to_window`; `reset_zoom` is that call's
    /// [`NavZoom::Reset`] vs [`NavZoom::Keep`].
    pub fn center_on_suspended(&mut self, id: SuspendedId, reset_zoom: bool) {
        self.focus_and_raise_suspended(id);
        let Some(s) = self.find_suspended(id) else {
            return;
        };
        // As in `navigate_to_window_on`.
        self.hover_follows_camera = false;
        let Some(output) = self.active_output() else {
            return;
        };
        let zoom = self.navigation_target_zoom(&output, reset_zoom);
        self.center_camera_on_suspended(&s, &output, zoom);
    }

    fn center_camera_on_suspended(
        &mut self,
        s: &Rc<SuspendedWindow>,
        output: &smithay::output::Output,
        target_zoom: f64,
    ) {
        let element = StageWindow::Suspended(s.clone());
        let center = self.nav_center(&element);
        let align = self.align_point_on(output, self.suspended_chrome(), s.size.get(), target_zoom);
        self.set_camera_anchor(output, center, align, target_zoom);
    }

    /// Dismiss (close) a suspended window: drop it from the stage and its chrome
    /// caches, then run the same focus-follow a real window close does.
    pub fn dismiss_suspended(&mut self, id: SuspendedId) {
        let Some(s) = self.find_suspended(id) else {
            return;
        };
        // Read before the cancel below clears it, so the fade freezes the label
        // the user was looking at when they dismissed.
        let launching = self.is_suspended_launching(id);
        // A dismiss mid-relaunch cancels it: a late token then finds no live
        // pending and falls through to normal placement.
        self.cancel_pending_relaunch(id);
        let was_focused = matches!(
            self.window_focus,
            Some(crate::state::FocusIntent::Suspended(sid)) if sid == id
        );

        self.leave_relaunch_command(id);

        // Fade the stand-in out like a real window close. The chrome textures
        // live on the Rc, so retaining it here — before the cache evictions
        // below — keeps them renderable after the stage entry is gone. Skipped
        // when it would never be seen (headless, or off every drawable output),
        // and with a splash in front, which the fade would be drawn over.
        let element = StageWindow::Suspended(s.clone());
        // Resolved while the stand-in is still on the stage — its rect is what
        // the cluster/overlap and nearest-visible queries below are relative to.
        let (follow, home, center) = if was_focused {
            let follow = self
                .first_spatially_related_in_history(&element)
                // An off-screen follow is only worth panning to when the user
                // asked for that; otherwise focus must stay somewhere visible.
                .filter(|t| {
                    self.config.auto_navigate_on_close
                        || self.window_fully_in_viewport(t)
                        || self.whole_on_another_output(t)
                });
            let home = self
                .output_for_window(&element)
                .or_else(|| self.active_output());
            let center = self
                .visual_frame_rect(&element)
                .map(|r| Point::from(((r.x_low + r.x_high) / 2.0, (r.y_low + r.y_high) / 2.0)));
            (follow, home, center)
        } else {
            (None, None, None)
        };

        // Only the location is taken from the animation's in-flight visual: the
        // fade draws the chrome at the stand-in's own size, so asking about any
        // other size would answer a question the frame composer never poses.
        let loc = self
            .departing_standin_rect(&element)
            .map(|r| driftwm::canvas::CanvasLoc::rounded(r.loc));
        if self.backend.is_some()
            && !self.has_front_window(id)
            && let Some(loc) = loc
            && self
                .canvas_rect_drawable(driftwm::canvas::CanvasRect::new(loc, s.size.get()).to_f64())
        {
            let focused = self.gated_suspended_focus() == Some(id);
            self.standin_fades.push(crate::render::StandInFade {
                suspended: s.clone(),
                loc,
                launching,
                focused,
                shrink: self.config.effects.animation_scale,
                progress: 0.0,
            });
        }

        // The tick reaps an entry whose id no longer resolves, but only on the
        // next tick — one stale frame of a slide that has nothing left to slide.
        if let Some(eid) = self.stage.id_of(&element) {
            self.window_animations.remove(eid);
            self.drop_resize_crossfade(eid);
        }

        self.stage.remove(&element);
        self.decorations.remove(&DecorationKey::Suspended(id));
        self.render
            .border_cache
            .remove(&DecorationKey::Suspended(id));
        self.render
            .shadow_cache
            .remove(&DecorationKey::Suspended(id));

        if was_focused {
            // Mirrors a real close's follow tiers, minus the parent tier (a
            // stand-in is an app-level slot, so no xdg parent link exists): a
            // spatially related history entry first, else a visible MRU window
            // on the stand-in's home output, else the nearest visible one to
            // where it sat, else nothing. That fallback arm never pans.
            let serial = SERIAL_COUNTER.next_serial();
            match follow {
                Some(target)
                    if self.window_fully_in_viewport(&target)
                        || self.whole_on_another_output(&target) =>
                {
                    self.raise_and_focus(&target, serial);
                    // As a real close's follow does.
                    self.hover_follows_camera = false;
                }
                Some(target) => self.navigate_to_window(&target, NavZoom::Keep),
                None => {
                    let mru = self
                        .stage
                        .focus_history()
                        .iter()
                        .filter_map(|w| w.client())
                        .find(|w| w.alive())
                        .cloned();
                    let target = match (home.as_ref(), mru) {
                        (Some(out), Some(m)) if self.window_intersects_viewport_on(&m, out) => {
                            Some(m)
                        }
                        (Some(out), _) => {
                            center.and_then(|c| self.nearest_visible_window_on(c, out, None))
                        }
                        (None, _) => None,
                    };
                    match target {
                        Some(target) => {
                            self.raise_and_focus(&target, serial);
                            self.hover_follows_camera = false;
                        }
                        None => self.set_window_focus(None, serial),
                    }
                }
            }
            self.hover_takes_uncovered(None);
        }
        // Arm the debounce rather than writing through: a dismiss is reachable
        // over IPC and from a stand-in's own close, either of which can share a
        // teardown batch (see `session_store_mark_dirty`).
        self.session_store_mark_dirty();
    }
}

#[cfg(test)]
impl DriftWm {
    /// Materialize a suspended window at `pos` (content top-left) sized `size`,
    /// raised to the top of the z-order. Production builds stand-ins only by
    /// converting a window (`convert_to_suspended`) or restoring a session
    /// (`materialize_entry`); this seeds one directly, with no client to
    /// destroy or session file to load.
    pub fn insert_suspended_for_test(
        &mut self,
        id: u64,
        pos: impl Into<driftwm::canvas::CanvasLoc>,
        size: smithay::utils::Size<i32, smithay::utils::Logical>,
        app_id: &str,
        display_name: &str,
    ) -> SuspendedId {
        let sid = SuspendedId(id);
        let identity = driftwm::desktop_entry::AppIdentity {
            app_id: app_id.to_string(),
            desktop_id: app_id.to_string(),
            display_name: display_name.to_string(),
        };
        let s = Rc::new(SuspendedWindow::new(
            sid,
            size,
            identity,
            driftwm::session::Origin::Explicit,
            false,
        ));
        self.map_window(StageWindow::Suspended(s), pos, true);
        sid
    }

    /// As [`Self::insert_suspended_for_test`], but a CSD-origin stand-in
    /// (`csd = true`): still barred chrome, but the origin flag drives adopt to
    /// hand the app back a full window (body height + bar) above `pos`.
    pub fn insert_suspended_csd_for_test(
        &mut self,
        id: u64,
        pos: impl Into<driftwm::canvas::CanvasLoc>,
        size: smithay::utils::Size<i32, smithay::utils::Logical>,
        app_id: &str,
        display_name: &str,
    ) -> SuspendedId {
        let sid = SuspendedId(id);
        let identity = driftwm::desktop_entry::AppIdentity {
            app_id: app_id.to_string(),
            desktop_id: app_id.to_string(),
            display_name: display_name.to_string(),
        };
        let s = Rc::new(SuspendedWindow::new(
            sid,
            size,
            identity,
            driftwm::session::Origin::Explicit,
            true,
        ));
        self.map_window(StageWindow::Suspended(s), pos, true);
        sid
    }

    /// Build a stand-in's label the way the render pass does, but with an
    /// explicit `fonts_ready` (the render thread reads the global font state).
    /// Returns the label's cache key, so a test can assert the label re-rasters
    /// once fonts arrive. The buffer needs no GL renderer.
    pub fn build_suspended_chrome_for_test(
        &self,
        id: SuspendedId,
        launching: bool,
        fonts_ready: bool,
    ) -> Option<(i32, i32, i32, bool, bool)> {
        let s = self.find_suspended(id)?;
        let size = s.size.get();
        crate::render::ensure_label(
            &s,
            size,
            self.canvas_decoration_scale,
            self.decoration_scale,
            self.texture_limit,
            launching,
            fonts_ready,
            &self.config.decorations,
        );
        s.chrome.borrow().label_key
    }
}
