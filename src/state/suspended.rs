//! Interaction and lifecycle for suspended windows (the compositor-drawn
//! stand-ins left behind when a window is suspended). Rendering lives in the
//! render module; this is focus, relaunch, and dismissal.
//!
//! Relaunch mints an activation token to spawn the app, then adopts the
//! returning window into the stand-in's slot; the pending-launch state (which
//! [`DriftWm::is_suspended_launching`] reads for the "launching…" label) is the
//! single owner, on `DriftWm`.

use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER, Size};
use smithay::wayland::compositor::{BufferAssignment, SurfaceAttributes, with_states};
use smithay::wayland::seat::WaylandFocus;

use driftwm::desktop_entry::{AppIdentity, DesktopEntryCache};
use driftwm::window_ext::WindowExt;

use crate::decorations::DecorationKey;
use crate::grabs::ResizeState;
use crate::state::{DriftWm, NavZoom, StageWindow, SuspendedId, SuspendedWindow};
use crate::surface_tree::focus_belongs_to_toplevel;

/// A close whose `toplevel_destroyed` should convert into a suspended window,
/// recorded when `suspend-window` fires. The window is asked to close; the mark
/// carries what the stand-in needs, and lapses if the client refuses to close.
pub struct SuspendMark {
    pub identity: AppIdentity,
    /// Trigger-time body rect: content top-left (stage position) + geometry size.
    pub rect: Rectangle<i32, Logical>,
    pub deadline: Instant,
}

/// The markless-conversion inputs captured the instant a mapped toplevel
/// unmaps (a null-buffer commit). smithay resets the xdg role on unmap, so by
/// the time `toplevel_destroyed` runs on a client that unmaps before destroying,
/// the app_id / title / parent / geometry are all gone — an eligible close then
/// resolves to an empty identity and vanishes instead of leaving a stand-in.
/// The snapshot is consumed by the destroy that follows and dropped if the
/// surface remaps (an app that unmaps to hide must never leave a stand-in).
pub struct UnmapSnapshot {
    pub app_id: String,
    pub title: String,
    pub is_widget: bool,
    pub has_parent: bool,
    pub is_modal: bool,
    pub rect: Rectangle<i32, Logical>,
    pub csd: bool,
}

/// How long a suspend / real-close mark stays live. A client that refuses to
/// close (unsaved-changes dialog) within this window is treated as a normal
/// survivor: the mark lapses and a later close behaves per `suspend_on_close`.
const MARK_TTL: Duration = Duration::from_secs(10);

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

    /// An element mid-interactive-move or -resize is being driven by a live
    /// grab, so nothing may reposition it out from under that grab: adopting a
    /// window into a stand-in slot would be fought by the next motion (which
    /// snaps it back, with button-up reseeding the snap rect), and an animation
    /// entry would re-seed its leg on every motion and rubber-band behind the
    /// cursor. Unlike the durable fullscreen/pinned/widget/dialog carve-outs
    /// this is transient, so the relaunch caller stashes the adopt for the
    /// grab's release rather than dismissing.
    pub(crate) fn element_under_interactive_grab(&self, element: &StageWindow) -> bool {
        if self.element_under_interactive_move(element) {
            return true;
        }
        // The resize half is a client-side protocol state, so it answers for
        // clients only; a stand-in's resize grab is compositor-side.
        element.wl_surface().is_some_and(|surface| {
            with_states(&surface, |states| {
                !matches!(
                    *states
                        .data_map
                        .get_or_insert(|| std::cell::RefCell::new(ResizeState::Idle))
                        .borrow(),
                    ResizeState::Idle
                )
            })
        })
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

        // Fade the stand-in out like a real window close. The chrome textures
        // live on the Rc, so retaining it here — before the cache evictions
        // below — keeps them renderable after the stage entry is gone. Skipped
        // when it would never be seen (headless, or off every drawable output).
        let element = StageWindow::Suspended(s.clone());
        // Resolved while the stand-in is still on the stage — its rect is what
        // the cluster/overlap and nearest-visible queries below are relative to.
        let (follow, home, center) = if was_focused {
            let follow = self
                .first_spatially_related_in_history(&element)
                // An off-screen follow is only worth panning to when the user
                // asked for that; otherwise focus must stay somewhere visible.
                .filter(|t| self.config.auto_navigate_on_close || self.window_fully_in_viewport(t));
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
            .map(|r| r.loc.to_i32_round());
        if self.backend.is_some()
            && let Some(loc) = loc
            && self.canvas_rect_drawable(Rectangle::new(loc, s.size.get()))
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
                Some(target) if self.window_fully_in_viewport(&target) => {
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
        }
        // Arm the debounce rather than writing through: a dismiss is reachable
        // over IPC and from a stand-in's own close, either of which can share a
        // teardown batch (see `session_store_mark_dirty`).
        self.session_store_mark_dirty();
    }

    /// The pre-fullscreen restore rect (saved location + size) of the focused
    /// window, if it is fullscreen. Captured by the action dispatcher *before*
    /// the fullscreen-exit prelude, because the client keeps reporting the
    /// fullscreen buffer size until it acks the exit configure — reading its
    /// geometry afterwards would size the stand-in to the whole screen.
    pub fn focused_fullscreen_restore_rect(&self) -> Option<Rectangle<i32, Logical>> {
        let window = self.focused_window()?;
        let output = window
            .wl_surface()
            .and_then(|s| self.find_fullscreen_output_for_surface(&s))?;
        let entry = self.stage.fullscreen_on(&output.name())?;
        Some(Rectangle::new(entry.saved_location, entry.saved_size))
    }

    /// The `suspend-window` action: close the focused window but arrange for a
    /// suspended stand-in to take its place. `restore_rect` is the pre-fullscreen
    /// rect captured before the prelude's fullscreen exit; identity is
    /// pre-resolved so a no-`.desktop` window closes honestly instead of
    /// vanishing forever.
    pub fn suspend_focused_window(&mut self, restore_rect: Option<Rectangle<i32, Logical>>) {
        let Some(window) = self.focused_window() else {
            return;
        };
        self.suspend_window(&window, restore_rect);
    }

    /// [`Self::suspend_focused_window`] for a caller that already holds the
    /// window. The IPC verb needs it: its selector can name a window the
    /// keyboard is not allowed to reach (one still hidden for a deferred adopt),
    /// and resolving the target through focus would suspend somebody else's.
    pub fn suspend_window(
        &mut self,
        window: &Window,
        restore_rect: Option<Rectangle<i32, Logical>>,
    ) {
        // Dialogs and modals are ineligible — same exclusion the
        // `suspend_on_close` path applies. Suspending one would relaunch a
        // whole fresh app instance, which is nonsense for a child dialog.
        if window.is_widget() || window.parent_surface().is_some() || window.is_modal() {
            return;
        }
        // The prelude only exits fullscreen on the active output; cover a
        // window fullscreen elsewhere.
        if let Some(output) = window
            .wl_surface()
            .and_then(|s| self.find_fullscreen_output_for_surface(&s))
        {
            self.exit_fullscreen_on(&output);
        }
        // Land a pinned window back on the canvas first, so the stand-in is a
        // normal canvas window at the spot the user sees it.
        if self.is_pinned(window) {
            self.unpin_to_canvas(window);
        }
        let Some(surface) = window.wl_surface().map(|s| s.into_owned()) else {
            return;
        };
        let app_id = window.app_id_or_class().unwrap_or_default();
        let Some(identity) = self.resolve_identity(&app_id) else {
            tracing::info!(
                "suspend-window: '{app_id}' resolves to no .desktop entry; closing normally"
            );
            self.mark_real_close(window);
            window.send_close();
            return;
        };

        // The stand-in's body rect: the pre-fullscreen restore rect if the
        // window was fullscreen, else the current windowed geometry — the fit
        // / current visual size wins, restore size dropped.
        let rect = restore_rect.unwrap_or_else(|| {
            let loc = self.stage.position_of(window).unwrap_or_default();
            Rectangle::new(loc, window.geometry().size)
        });
        self.suspend_marks.insert(
            surface.id(),
            SuspendMark {
                identity,
                rect,
                deadline: Instant::now() + MARK_TTL,
            },
        );
        window.send_close();
    }

    /// Unpin `window` back to a canvas position at the current camera/zoom (no
    /// visual jump), mirroring the `toggle-pin-to-screen` landing.
    fn unpin_to_canvas(&mut self, window: &Window) {
        let Some(site) = self.stage.take_pin(window) else {
            return;
        };
        let Some(output) = self.output_by_name(&site.output) else {
            return;
        };
        let (camera, zoom) = {
            let os = crate::state::output_state(&output);
            (os.camera, os.zoom)
        };
        let canvas = driftwm::canvas::screen_to_canvas(
            driftwm::canvas::ScreenPos(site.screen_pos.to_f64()),
            camera,
            zoom,
        )
        .0
        .to_i32_round();
        self.map_window(window.clone(), canvas, true);
    }

    /// Mark a window's next destroy as a real close so `suspend_on_close`
    /// doesn't convert it. Same TTL + sweep as suspend marks, so a refused
    /// close can't real-close an unrelated crash days later.
    pub fn mark_real_close(&mut self, window: &Window) {
        if let Some(surface) = window.wl_surface() {
            self.mark_real_close_surface(&surface);
        }
    }

    pub fn mark_real_close_surface(&mut self, surface: &WlSurface) {
        self.real_close_marks
            .insert(surface.id(), Instant::now() + MARK_TTL);
    }

    /// Runs as a pre-commit hook: snapshot the markless-conversion inputs the
    /// instant a mapped toplevel unmaps, before the xdg role reset on the null
    /// buffer wipes them. Registered ahead of the role-reset hook, so the reads
    /// here still see the pre-unmap identity, geometry, and decoration state.
    /// A remap (a fresh buffer) drops any stale snapshot; every other commit is
    /// a no-op.
    pub fn capture_unmap_snapshot(&mut self, surface: &WlSurface) {
        enum Change {
            Unmap,
            Remap,
            Other,
        }
        let change = with_states(surface, |states| {
            match states
                .cached_state
                .get::<SurfaceAttributes>()
                .pending()
                .buffer
            {
                Some(BufferAssignment::Removed) => Change::Unmap,
                Some(BufferAssignment::NewBuffer(_)) => Change::Remap,
                None => Change::Other,
            }
        });
        match change {
            Change::Unmap => {}
            Change::Remap => {
                // An app that unmaps to hide and shows itself again must never
                // leave a stand-in behind on a later close.
                self.unmap_snapshots.remove(&surface.id());
                return;
            }
            Change::Other => return,
        }

        let Some(window) = self.window_for_surface(surface) else {
            return;
        };
        // The initial commit can also carry a null buffer; only a currently
        // mapped window (non-zero geometry, still intact this side of the role
        // reset) is genuinely unmapping.
        let live = window.geometry().size;
        if live.w <= 0 || live.h <= 0 {
            return;
        }
        // A CSD window has no decoration entry; the stand-in records that origin
        // so adopt can hand back the full geometry (the bar it grows shrinks the
        // body, not the footprint).
        let csd = self.surface_is_csd(surface);
        let rect = self.markless_suspend_rect(&window, surface);
        self.unmap_snapshots.insert(
            surface.id(),
            UnmapSnapshot {
                app_id: window.app_id_or_class().unwrap_or_default(),
                title: window.window_title().unwrap_or_default(),
                is_widget: window.is_widget(),
                has_parent: window.parent_surface().is_some(),
                is_modal: window.is_modal(),
                rect,
                csd,
            },
        );
    }

    /// One entry point for the close-animation capture: on buffer removal the
    /// OLD buffer's textures are still what surface state returns, so clone them
    /// for the eventual flatten. Renderer-gated (the flatten needs one anyway),
    /// and invalidated on remap — the unmap hook fires on every hide, not just
    /// closes, so a hide-to-tray app must not pin stale textures.
    pub fn capture_close_pixels_on_unmap(&mut self, surface: &WlSurface) {
        enum Change {
            Unmap,
            Remap,
            Other,
        }
        let change = with_states(surface, |states| {
            match states
                .cached_state
                .get::<SurfaceAttributes>()
                .pending()
                .buffer
            {
                Some(BufferAssignment::Removed) => Change::Unmap,
                Some(BufferAssignment::NewBuffer(_)) => Change::Remap,
                None => Change::Other,
            }
        });
        let id = surface.id();
        match change {
            Change::Remap => {
                self.close_pixels.remove(&id);
                return;
            }
            Change::Other => return,
            Change::Unmap => {}
        }
        // First capture wins for this surface.
        if self.close_pixels.contains_key(&id) {
            return;
        }
        // Record the geometry alongside the pixels: this is the last moment it is
        // readable, since the null-buffer commit this hook precedes collapses it.
        let Some(geometry) = self.window_for_surface(surface).map(|w| w.geometry()) else {
            return;
        };
        let Some(mut backend) = self.backend.take() else {
            return;
        };
        if let Some(pixels) = crate::render::capture_close_pixels(
            backend.renderer(),
            surface,
            geometry,
            Instant::now(),
        ) {
            self.close_pixels.insert(id, pixels);
        }
        self.backend = Some(backend);
    }

    /// Resolve a surface `app_id` to a launchable identity, using the warmed
    /// desktop-entry cache (built synchronously on the first miss if the warm
    /// hasn't landed). Refreshes on directory-mtime change (cheap).
    pub fn resolve_identity(&mut self, app_id: &str) -> Option<AppIdentity> {
        let cache = self.desktop_entry_cache.get_or_insert_with(|| {
            tracing::info!(
                "desktop-entry cache used before warm completed; building synchronously"
            );
            DesktopEntryCache::from_env()
        });
        cache.refresh();
        cache.resolve(app_id)
    }

    /// The effective `suspend_on_close` for `(app_id, title)`: a matching window
    /// rule's override wins, else the global default. Resolved live (not the
    /// stamped applied rule) so hot-reload takes effect immediately.
    fn resolve_suspend_on_close(&self, app_id: &str, title: &str) -> bool {
        self.config
            .resolve_window_rules(app_id, title)
            .and_then(|r| r.suspend_on_close)
            .unwrap_or(self.config.session.suspend_on_close)
    }

    /// Decide whether a destroying `window` converts into a suspended window,
    /// returning the stand-in's identity + geometry if so. Marks decide
    /// first: with both a suspend and a real-close mark live (two conflicting
    /// commands on a close-refusing window), the later one wins — deadlines are
    /// set-time plus a shared TTL, so comparing them compares set order. With
    /// no live mark, an eligible client-initiated close converts when
    /// `suspend_on_close` resolves true.
    ///
    /// `suspend_on_close` eligibility: not a widget, not a dialog (no parent —
    /// dead or alive — and not modal), resolves to a `.desktop` entry, and the
    /// resolved flag is on.
    pub fn resolve_suspend_conversion(
        &mut self,
        surface: &WlSurface,
        window: &Window,
        fullscreen_restore_rect: Option<Rectangle<i32, Logical>>,
    ) -> Option<SuspendConversion> {
        // Consume both marks up front so neither leaks past this destroy, but
        // honor them only while unexpired — an idle event loop may dispatch this
        // destroy before the per-frame sweep culls a lapsed mark.
        let now = Instant::now();
        let real_close_deadline = self
            .real_close_marks
            .remove(&surface.id())
            .filter(|deadline| *deadline > now);
        let suspend_mark = self
            .suspend_marks
            .remove(&surface.id())
            .filter(|mark| mark.deadline > now);
        // A client that unmaps before destroying loses its role state on the
        // unmap commit; the snapshot taken then carries the eligibility inputs
        // and pre-unmap footprint that the live reads below can no longer see.
        // Consumed here whichever branch wins, so it never outlives the destroy.
        let snapshot = self.unmap_snapshots.remove(&surface.id());
        if let Some(real) = real_close_deadline
            && suspend_mark
                .as_ref()
                .is_none_or(|mark| mark.deadline < real)
        {
            return None;
        }
        // An SSD window has a decoration entry, a CSD one doesn't. Every stand-in
        // keeps the original footprint, but the origin decides how the geometry
        // is reassembled on adopt. The decoration map can flip during an
        // unmap-before-destroy teardown, so the snapshot's pre-unmap truth wins
        // where present; otherwise the live read (still valid this side of
        // `cleanup_surface_state`).
        let csd = snapshot
            .as_ref()
            .map(|s| s.csd)
            .unwrap_or_else(|| self.surface_is_csd(surface));
        if let Some(mark) = suspend_mark {
            return Some(SuspendConversion {
                identity: mark.identity,
                rect: mark.rect,
                csd,
            });
        }
        // Below the mark, which carries its own rect and an explicit "suspend
        // this": a window still hidden for a deferred adopt has never been on
        // screen and the stand-in it was bound for is still standing, so
        // converting it *on its own* would leave the user two stand-ins for one
        // app — the second at a holding placement, faded in from nothing, and
        // sized by guesswork since the hiding is why no stable snap rect was
        // written.
        if self.root_hidden_by_deferred_adopt(surface) {
            return None;
        }

        // Eligibility + identity read from the snapshot when the surface unmapped
        // before destroying (the live reads are wiped by then), else live.
        let (is_widget, has_parent, is_modal, app_id, title) = match &snapshot {
            Some(s) => (
                s.is_widget,
                s.has_parent,
                s.is_modal,
                s.app_id.clone(),
                s.title.clone(),
            ),
            None => (
                window.is_widget(),
                window.parent_surface().is_some(),
                window.is_modal(),
                window.app_id_or_class().unwrap_or_default(),
                window.window_title().unwrap_or_default(),
            ),
        };
        if is_widget || has_parent || is_modal {
            return None;
        }
        if !self.resolve_suspend_on_close(&app_id, &title) {
            return None;
        }
        let identity = self.resolve_identity(&app_id)?;
        // A fullscreen self-close reports the fullscreen buffer size at its
        // camera park, not the windowed rect — the pre-fullscreen saved rect
        // (same source the explicit action and the durable session write use)
        // seats the stand-in where the window actually was. Failing that, the
        // pre-unmap snapshot rect, then the live markless rect.
        let rect = fullscreen_restore_rect
            .or_else(|| snapshot.as_ref().map(|s| s.rect))
            .unwrap_or_else(|| self.markless_suspend_rect(window, surface));
        Some(SuspendConversion {
            identity,
            rect,
            csd,
        })
    }

    /// Body rect for a `suspend_on_close` conversion. Destroy-time
    /// `window.geometry()` can't be trusted (foot shrinks its buffer while
    /// tearing down), so a `stable_snap_rects` entry — deflated back to a body
    /// size — wins, but only when the live geometry actually shrank; otherwise
    /// live is authoritative (the cached rect can be stale). With no cached
    /// rect, fall back to the stage's restore size.
    fn markless_suspend_rect(
        &self,
        window: &Window,
        surface: &WlSurface,
    ) -> Rectangle<i32, Logical> {
        let loc = self.stage.position_of(window).unwrap_or_default();
        let live = window.geometry().size;

        let stable = self.stable_snap_rects.get(&surface.id()).map(|r| {
            let bar = self.window_ssd_bar(window);
            let bw = self.window_border_width(surface);
            Size::from((
                (r.x_high - r.x_low) as i32 - 2 * bw,
                (r.y_high - r.y_low) as i32 - bar - 2 * bw,
            ))
        });

        let size = match stable {
            Some(stable) if live.w < stable.w || live.h < stable.h => stable,
            Some(_) => live,
            None => self
                .stage
                .restore_size(window)
                .filter(|s| s.w > 0 && s.h > 0)
                .unwrap_or(live),
        };
        Rectangle::new(loc, size)
    }

    /// Whether the window behind `surface` is client-decorated — the single
    /// source of truth for the stand-in `csd` flag, shared by conversion and
    /// quit-save so they can't drift. An SSD window owns a `decorations` entry
    /// keyed by its surface; a CSD one never does. (Reading the entry, not
    /// `window_ssd_bar == 0`, keeps it correct even at a zero title-bar height.)
    pub(crate) fn surface_is_csd(&self, surface: &WlSurface) -> bool {
        !self
            .decorations
            .contains_key(&DecorationKey::Surface(surface.id()))
    }

    /// The stand-in's stage rect (its body) for a conversion. An SSD origin
    /// keeps the content rect — the compositor bar sits above it. A CSD origin
    /// shrinks the body under a bar of the current height so the outer footprint
    /// (bar + body) still equals the original window rect. A window shorter than
    /// the bar clamps to a 1px body: preserving the footprint would give a
    /// zero/negative body, so the footprint grows by the shortfall instead. A
    /// body past the stand-in ceiling is cut to it, keeping its top-left.
    pub(crate) fn standin_body_rect(
        &self,
        rect: Rectangle<i32, Logical>,
        csd: bool,
    ) -> Rectangle<i32, Logical> {
        let body = if csd {
            let bar = self.config.decorations.title_bar_height;
            Rectangle::new(
                Point::from((rect.loc.x, rect.loc.y + bar)),
                Size::from((rect.size.w, (rect.size.h - bar).max(1))),
            )
        } else {
            rect
        };
        let max = crate::grabs::SizeConstraints::for_suspended(self.suspended_chrome()).max;
        Rectangle::new(
            body.loc,
            Size::from((body.size.w.min(max.w), body.size.h.min(max.h))),
        )
    }

    /// Replace a destroying client window with a suspended stand-in in place:
    /// same z-slot and `ElementId`, at the recorded rect. Runs the conversion
    /// cleanup checklist before `cleanup_surface_state` wipes the surface state.
    pub fn convert_to_suspended(
        &mut self,
        window: &Window,
        surface: &WlSurface,
        conv: SuspendConversion,
    ) {
        // The suspended window inherits the keyboard focus intent only if the
        // dying client held it — a background close must not steal focus.
        let was_focused = self
            .window_focus_surface()
            .is_some_and(|t| focus_belongs_to_toplevel(&t.0, surface));

        // Drop any window animation entry: `stage.replace` preserves the id, so
        // the stand-in would otherwise inherit a stale client chase — or wear the
        // dead client's crossfade.
        if let Some(id) = self.stage.id_of(window) {
            self.window_animations.remove(id);
            self.drop_resize_crossfade(id);
        }

        let sid = SuspendedId(self.next_suspended_id);
        self.next_suspended_id += 1;
        // A CSD origin shrinks its body under the bar so the outer footprint is
        // unchanged; an SSD one already had a bar above its content rect.
        let body = self.standin_body_rect(conv.rect, conv.csd);
        // A live suspend (explicit action or suspend_on_close) is an explicit,
        // user-visible artifact, so it always returns on restore.
        let suspended = Rc::new(SuspendedWindow::new(
            sid,
            body.size,
            conv.identity,
            driftwm::session::Origin::Explicit,
            conv.csd,
        ));
        let new_element = StageWindow::Suspended(suspended);

        // Cleanup checklist: drop the dead client from focus history, clear the
        // per-entry fit / restore / pin state (a stand-in has none), and seat
        // the stand-in at the recorded position. The surface-keyed decoration /
        // border / shadow / stable-rect / pending entries are purged by the
        // following `cleanup_surface_state`; suspended chrome renders lazily
        // under the `Suspended` key.
        self.stage.drop_from_focus_history(window);
        self.stage.clear_fit(window);
        self.stage.clear_restore_size(window);
        self.stage.clear_fill(window);
        self.stage.take_pin(window);
        self.stage.set_position(window, body.loc);
        self.stage.replace(window, new_element);

        if was_focused {
            let serial = SERIAL_COUNTER.next_serial();
            self.set_suspended_focus(sid, serial);
        }

        // Arm the debounce rather than writing through. This is the site that
        // makes it load-bearing: the conversion runs from `toplevel_destroyed`
        // and cannot tell a user's close from a logout killing the client, so
        // under `suspend_on_close` a synchronous rebuild here would serialize
        // the stage mid-drain (see `session_store_mark_dirty`).
        self.session_store_mark_dirty();
    }

    /// Drop suspend / real-close marks whose deadline has passed. Takes `now`
    /// explicitly so tests drive expiry deterministically; production passes the
    /// wall clock from the per-frame tick.
    pub fn sweep_marks(&mut self, now: Instant) {
        self.suspend_marks.retain(|_, mark| mark.deadline > now);
        self.real_close_marks.retain(|_, deadline| *deadline > now);
    }

    /// Kick off the desktop-entry scan on a background thread so the first
    /// suspend never cold-parses hundreds of `.desktop` files on the input
    /// thread. A ping delivers the finished cache on completion (the
    /// `warm_fonts` pattern). Production-only — tests inject their own cache;
    /// a suspend before the warm lands builds one synchronously.
    pub fn warm_desktop_entry_cache(&mut self) {
        use smithay::reexports::calloop::ping::make_ping;
        use std::sync::{Arc, Mutex};

        let slot: Arc<Mutex<Option<DesktopEntryCache>>> = Arc::new(Mutex::new(None));
        let (ready_ping, ready_source) = match make_ping() {
            Ok(pair) => pair,
            Err(err) => {
                tracing::warn!("failed to create desktop-entry warm ping: {err}");
                return;
            }
        };
        let slot_for_handler = slot.clone();
        let inserted =
            self.loop_handle
                .insert_source(ready_source, move |_, _, data: &mut DriftWm| {
                    // Keep a synchronously-built cache if a suspend already forced
                    // one before the warm landed.
                    if let Some(cache) = slot_for_handler.lock().unwrap().take()
                        && data.desktop_entry_cache.is_none()
                    {
                        data.desktop_entry_cache = Some(cache);
                    }
                });
        if let Err(err) = inserted {
            tracing::warn!("failed to insert desktop-entry warm ping source: {err}");
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("driftwm-desktop-entry-warm".into())
            .spawn(move || {
                *slot.lock().unwrap() = Some(DesktopEntryCache::from_env());
                ready_ping.ping();
            });
        if let Err(err) = spawned {
            tracing::warn!("failed to spawn desktop-entry warm thread: {err}");
        }
    }
}

/// The identity + geometry a conversion hands to the new stand-in.
pub struct SuspendConversion {
    pub identity: AppIdentity,
    pub rect: Rectangle<i32, Logical>,
    /// Whether the closing window was client-decorated. Every stand-in is
    /// barred, but a CSD origin shrinks the body under the bar (preserving the
    /// footprint) and reassembles the full geometry on adopt.
    pub csd: bool,
}

#[cfg(test)]
impl DriftWm {
    /// Materialize a suspended window at `pos` (content top-left) sized `size`,
    /// raised to the top of the z-order. Production never constructs a suspended
    /// element this way — chunk 4 owns conversion — so this exists only to
    /// exercise rendering, hit-testing, and focus in isolation.
    pub fn insert_suspended_for_test(
        &mut self,
        id: u64,
        pos: smithay::utils::Point<i32, smithay::utils::Logical>,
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
        pos: smithay::utils::Point<i32, smithay::utils::Logical>,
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

    /// Build a stand-in's body + label chrome the way the render pass does, but
    /// with an explicit `fonts_ready` (the render thread reads the global font
    /// state). Returns the label's cache key, so a test can assert the label
    /// re-rasters once fonts arrive. The buffers need no GL renderer.
    pub fn build_suspended_chrome_for_test(
        &self,
        id: SuspendedId,
        launching: bool,
        fonts_ready: bool,
    ) -> Option<(i32, i32, i32, bool, bool)> {
        let s = self.find_suspended(id)?;
        let size = s.size.get();
        crate::render::ensure_body(&s, size, self.decoration_scale, &self.config.decorations);
        crate::render::ensure_label(
            &s,
            size,
            self.decoration_scale,
            launching,
            fonts_ready,
            &self.config.decorations,
        );
        s.chrome.borrow().label_key
    }
}
