//! Turning a closing window into a suspended stand-in: the `suspend-window`
//! action and its marks, the unmap snapshot a markless close relies on, the
//! `suspend_on_close` decision and identity lookup, and the conversion itself.

use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Point, SERIAL_COUNTER, Size};
use smithay::wayland::compositor::{BufferAssignment, SurfaceAttributes, with_states};
use smithay::wayland::seat::WaylandFocus;

use driftwm::canvas::{CanvasLoc, CanvasRect};
use driftwm::desktop_entry::{AppIdentity, DesktopEntryCache};
use driftwm::window_ext::WindowExt;

use crate::decorations::DecorationKey;
use crate::state::{DriftWm, RelaunchCommand, StageWindow, SuspendedId, SuspendedWindow};
use crate::surface_tree::focus_belongs_to_toplevel;

/// A close whose `toplevel_destroyed` should convert into a suspended window,
/// recorded when `suspend-window` fires. The window is asked to close; the mark
/// carries what the stand-in needs, and lapses if the client refuses to close.
pub struct SuspendMark {
    pub identity: AppIdentity,
    /// Trigger-time body rect: content top-left (stage position) + geometry size.
    pub rect: CanvasRect,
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
    pub rect: CanvasRect,
    pub csd: bool,
}

/// How long a suspend / real-close mark stays live. A client that refuses to
/// close (unsaved-changes dialog) within this window is treated as a normal
/// survivor: the mark lapses and a later close behaves per `suspend_on_close`.
pub(crate) const MARK_TTL: Duration = Duration::from_secs(10);

/// What the commit in flight does to a surface's buffer.
pub(crate) enum BufferChange {
    Unmap,
    Remap,
    Other,
}

/// Read from a pre-commit hook, where the pending state is still the commit's own.
pub(crate) fn pending_buffer_change(surface: &WlSurface) -> BufferChange {
    with_states(surface, |states| {
        match states
            .cached_state
            .get::<SurfaceAttributes>()
            .pending()
            .buffer
        {
            Some(BufferAssignment::Removed) => BufferChange::Unmap,
            Some(BufferAssignment::NewBuffer(_)) => BufferChange::Remap,
            None => BufferChange::Other,
        }
    })
}

impl DriftWm {
    /// The pre-fullscreen restore rect (saved location + size) of the focused
    /// window, if it is fullscreen. Captured by the action dispatcher *before*
    /// the fullscreen-exit prelude, because the client keeps reporting the
    /// fullscreen buffer size until it acks the exit configure — reading its
    /// geometry afterwards would size the stand-in to the whole screen.
    pub fn focused_fullscreen_restore_rect(&self) -> Option<CanvasRect> {
        self.fullscreen_restore_rect(&self.focused_window()?)
    }

    /// The pre-fullscreen restore rect of `window`, if it is fullscreen.
    pub fn fullscreen_restore_rect(&self, window: &Window) -> Option<CanvasRect> {
        let output = window
            .wl_surface()
            .and_then(|s| self.find_fullscreen_output_for_surface(&s))?;
        let entry = self.stage.fullscreen_on(&output.name())?;
        Some(CanvasRect::new(entry.saved_location, entry.saved_size))
    }

    /// The `suspend-window` action: close the focused window but arrange for a
    /// suspended stand-in to take its place. `restore_rect` is the pre-fullscreen
    /// rect captured before the prelude's fullscreen exit; identity is
    /// pre-resolved so a window with neither a `.desktop` entry nor a relaunch
    /// command closes honestly instead of vanishing forever.
    pub fn suspend_focused_window(&mut self, restore_rect: Option<CanvasRect>) {
        let Some(window) = self.focused_window() else {
            return;
        };
        self.suspend_window(&window, restore_rect);
    }

    /// [`Self::suspend_focused_window`] for a caller that already holds the
    /// window. The IPC verb needs it: its selector can name a window the
    /// keyboard is not allowed to reach (one still hidden for a deferred adopt,
    /// or any while a lock or an exclusive layer holds the keyboard), and
    /// resolving the target through focus would suspend somebody else's.
    pub fn suspend_window(&mut self, window: &Window, restore_rect: Option<CanvasRect>) {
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
        let Some(identity) = self.standin_identity(&app_id, window) else {
            tracing::info!(
                "suspend-window: '{app_id}' resolves to no .desktop entry and has no relaunch \
                 command (or no app_id); closing normally"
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
            CanvasRect::new(loc, window.geometry().size)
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
        let canvas = CanvasLoc::rounded(
            driftwm::canvas::screen_to_canvas(
                driftwm::canvas::ScreenPos(site.screen_pos.to_f64()),
                camera,
                zoom,
            )
            .0,
        );
        // No activation: `msg suspend` reaches a window without the keyboard,
        // and activating it would take the active look off the one that has it.
        self.map_window(window.clone(), canvas, false);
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
        match pending_buffer_change(surface) {
            BufferChange::Unmap => {}
            BufferChange::Remap => {
                // An app that unmaps to hide and shows itself again must never
                // leave a stand-in behind on a later close.
                self.unmap_snapshots.remove(&surface.id());
                return;
            }
            BufferChange::Other => return,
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

    /// The desktop-entry cache, refreshed when a directory changed (cheap to
    /// check). Uses the warmed cache, building it synchronously on the first
    /// miss if the warm hasn't landed.
    pub(crate) fn desktop_entries(&mut self) -> &mut DesktopEntryCache {
        let cache = self.desktop_entry_cache.get_or_insert_with(|| {
            tracing::info!(
                "desktop-entry cache used before warm completed; building synchronously"
            );
            DesktopEntryCache::from_env()
        });
        cache.refresh();
        cache
    }

    /// Resolve a surface `app_id` to a launchable identity.
    pub fn resolve_identity(&mut self, app_id: &str) -> Option<AppIdentity> {
        self.desktop_entries().resolve(app_id)
    }

    /// The identity `window` can come back as from a stand-in: its `.desktop`
    /// entry's, else, when it carries a relaunch command, one named by its
    /// `app_id`. `app_id` is passed in because an unmap before the destroy has
    /// already wiped the window's own. An empty `app_id` gets none even with a
    /// command: adoption never matches a window without one, so its stand-in
    /// would be nameless and a token-ignoring app could never land in it.
    pub(crate) fn standin_identity(
        &mut self,
        app_id: &str,
        window: &Window,
    ) -> Option<AppIdentity> {
        self.resolve_identity(app_id).or_else(|| {
            (!app_id.is_empty() && RelaunchCommand::get(window).is_some()).then(|| AppIdentity {
                app_id: app_id.to_string(),
                desktop_id: app_id.to_string(),
                display_name: app_id.to_string(),
            })
        })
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
    /// dead or alive — and not modal), has an identity to come back as
    /// ([`Self::standin_identity`]), and the resolved flag is on.
    pub fn resolve_suspend_conversion(
        &mut self,
        surface: &WlSurface,
        window: &Window,
        fullscreen_restore_rect: Option<CanvasRect>,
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
        // written. A window still waiting for its placement has no settled
        // rect to leave a stand-in at.
        if self.queues_geometry_request(surface) {
            return None;
        }
        // Nobody touched it since it appeared: likely a splash screen, which
        // would leave a stand-in at every launch of its app.
        if self.is_young(window) {
            return None;
        }
        // A splash or a sign-in window, however much it was used: its app is
        // kept by the stand-in behind it, or the window that took its place.
        if self.place_behind(window).is_some() {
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
        let identity = self.standin_identity(&app_id, window)?;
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
    fn markless_suspend_rect(&self, window: &Window, surface: &WlSurface) -> CanvasRect {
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
        CanvasRect::new(loc, size)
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
    pub(crate) fn standin_body_rect(&self, rect: CanvasRect, csd: bool) -> CanvasRect {
        let body = if csd {
            let bar = self.config.decorations.title_bar_height;
            CanvasRect::new(
                rect.loc + Point::from((0, bar)),
                Size::from((rect.size.w, (rect.size.h - bar).max(1))),
            )
        } else {
            rect
        };
        let max = crate::grabs::SizeConstraints::for_suspended(self.suspended_chrome()).max;
        CanvasRect::new(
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
        let mut suspended = SuspendedWindow::new(
            sid,
            body.size,
            conv.identity,
            driftwm::session::Origin::Explicit,
            conv.csd,
        )
        .with_rule(driftwm::config::applied_rule(surface));
        if self.window_hidden(surface).window.yes() {
            suspended = suspended.hidden_from_captures();
        }
        let suspended = Rc::new(suspended);
        *suspended.relaunch_command.borrow_mut() = RelaunchCommand::get(window);
        let new_element = StageWindow::Suspended(suspended);

        // The surface-keyed decoration / border / shadow / stable-rect /
        // pending entries are purged by the following `cleanup_surface_state`;
        // suspended chrome renders lazily under the `Suspended` key.
        self.stage.convert(window, new_element, body.loc);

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
    pub rect: CanvasRect,
    /// Whether the closing window was client-decorated. Every stand-in is
    /// barred, but a CSD origin shrinks the body under the bar (preserving the
    /// footprint) and reassembles the full geometry on adopt.
    pub csd: bool,
}
