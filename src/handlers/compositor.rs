use std::cell::RefCell;
use std::sync::atomic::Ordering;

use crate::decorations::DecorationKey;
use crate::grabs::{ResizeState, has_left, has_top};
use crate::handlers::LockRoleMarker;
use crate::handlers::layer_shell::LayerDestroyedMarker;
use crate::state::{ClientState, DriftWm, NavZoom, PendingRecenter, StageWindow};
use driftwm::protocols::image_copy_capture::PendingCaptureKind;
use driftwm::window_ext::WindowExt;
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::desktop::layer_map_for_output;
use smithay::utils::{Rectangle, SERIAL_COUNTER};
use smithay::wayland::session_lock::{LockSurfaceConfigure, LockSurfaceData, LockSurfaceState};
use smithay::wayland::shell::wlr_layer::{Anchor, LayerSurfaceCachedState};
use smithay::{
    reexports::{
        calloop::{EventSource, Interest},
        wayland_server::{Client, Resource, protocol::wl_buffer::WlBuffer},
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{
            Blocker, BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            RectangleKind, SurfaceAttributes, TraversalAction, add_blocker, add_pre_commit_hook,
            get_parent, is_sync_subsurface, with_states, with_surface_tree_upward,
        },
        dmabuf::get_dmabuf,
        drm_syncobj::DrmSyncobjCachedState,
        seat::WaylandFocus,
        shell::xdg::XdgToplevelSurfaceData,
        shm::{ShmHandler, ShmState},
    },
};

/// Most rects a surface's opaque region may hold before it is dropped. smithay
/// rebuilds the region from scratch on every new buffer, folding each rect
/// against the growing set of pieces, at a cost that climbs far faster than the
/// rect count — measured in release, ~13 ms worst case at this cap but ~5.6 s at
/// 256. Deliberately lower than the blur region cap: that walks a cheaper
/// in-house decomposition, this one smithay's per-rect subtraction.
const MAX_OPAQUE_REGION_RECTS: usize = 64;

impl CompositorHandler for DriftWm {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("client has no ClientState")
            .compositor_state
    }

    fn destroyed(
        &mut self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        // Safety net for crash path — toplevel_destroyed handles normal xdg
        // shutdown, but a client crash destroys wl_surface without it. If the
        // window is still mapped here (no toplevel_destroyed ran), flatten its
        // close animation before cleanup discards the captured textures. Route
        // through the fullscreen lookup so a crash-while-fullscreen fades
        // screen-space on its home output instead of at the parked camera origin
        // (`reap_dead_fullscreen` below still tears the entry down).
        if let Some(window) = self.window_for_surface(surface) {
            let fs_output = self.find_fullscreen_output_for_surface(surface);
            let fullscreen_centre = self.fullscreen_centre_of(fs_output.as_ref());
            self.snapshot_closing_window(
                &window,
                surface,
                fs_output.as_ref(),
                fullscreen_centre,
                false,
            );
        }
        self.cleanup_surface_state(surface);
        self.held_buffers.surface_destroyed(surface);
        // lock_surfaces is keyed by output — sweep values.
        self.lock_surfaces
            .retain(|_, ls| ls.wl_surface() != surface);
        self.stage
            .remove_from_history_matching(|w| w.wl_surface().as_deref() == Some(surface));
        self.reap_dead_fullscreen();
    }

    fn new_surface(
        &mut self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        // Registered before get_layer_surface installs smithay's validation
        // hook, so this fires first. smithay never unregisters that hook and
        // `destroyed` zeroes the state it validates against; the hook skips a
        // commit while the role's own object is destroyed, but not one on a
        // surface that still has a live second role. Neutralise commits after
        // a layer role is destroyed: full anchors satisfy size validation, and
        // dropping the buffer satisfies the ack-before-attach check.
        add_pre_commit_hook::<DriftWm, _>(surface, |_state, _dh, surface| {
            with_states(surface, |states| {
                if states
                    .data_map
                    .get::<LayerDestroyedMarker>()
                    .is_some_and(|m| m.0.load(std::sync::atomic::Ordering::Relaxed))
                {
                    let mut guard = states.cached_state.get::<LayerSurfaceCachedState>();
                    guard.pending().anchor =
                        Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT;
                    drop(guard);
                    // Removed rather than None: it also drives
                    // on_commit_buffer_handler through RendererSurfaceState::reset,
                    // which drops — and so releases — the buffer committed
                    // before the destroy. None would leak that one.
                    //
                    // Chained, not bound to a variable: holding this guard
                    // while we lock the renderer state below would take the
                    // two locks in the reverse order on_commit_buffer_handler
                    // uses.
                    let discarded = states
                        .cached_state
                        .get::<SurfaceAttributes>()
                        .pending()
                        .buffer
                        .replace(BufferAssignment::Removed);
                    if let Some(BufferAssignment::NewBuffer(buffer)) = discarded {
                        // Nothing else releases what we discard here:
                        // release-on-replace lives in SurfaceAttributes'
                        // merge_into, which runs on the cache merge, not on a
                        // hook write. A client recycling a one-buffer shm pool
                        // would wait forever.
                        //
                        // Skip the buffer the renderer is still holding —
                        // reset() above already releases it, so releasing it
                        // again here would double-release a buffer the client
                        // re-attached. This still misses one case, a same
                        // buffer queued behind a transaction blocker
                        // releasing it again later, but a doubled release
                        // isn't a protocol error.
                        let held_by_renderer = states
                            .data_map
                            .get::<RendererSurfaceStateUserData>()
                            .is_some_and(|data| {
                                data.lock().unwrap().buffer().is_some_and(|b| b == buffer)
                            });
                        if !held_by_renderer {
                            buffer.release();
                        }
                    }
                    discard_pending_sync_points(states);
                }

                neutralise_orphaned_lock_commit(states);
            });
        });

        // Snapshot a mapped toplevel's markless-conversion inputs the instant it
        // unmaps. Registered before smithay's xdg role-reset hook (which fires on
        // the null-buffer commit and wipes app_id / title / geometry), so a
        // client that unmaps before destroying still converts under
        // `suspend_on_close`.
        add_pre_commit_hook::<DriftWm, _>(surface, |state, _dh, surface| {
            state.capture_unmap_snapshot(surface);
            // Clone the still-imported textures on buffer removal so the close
            // animation can flatten them after teardown (renderer-gated).
            state.capture_close_pixels_on_unmap(surface);
            // The mirror case: on a *new* buffer for a window frozen by a
            // compositor resize, clone the content it is replacing so the leg can
            // crossfade out of it.
            state.stash_resize_content(surface);
        });

        // DMA-BUF readiness blocker. Must inspect the *pending* buffer here
        // (not in commit()) so the blocker delays the commit it belongs to —
        // by commit() time pending has already merged into current. A client
        // with explicit sync is waited on through its acquire point instead: a
        // driver that attaches no implicit fence (NVIDIA) passes the dmabuf poll
        // while it is still drawing.
        add_pre_commit_hook::<DriftWm, _>(surface, |state, _dh, surface| {
            let (acquire_point, maybe_dmabuf) = with_states(surface, |surface_data| {
                let acquire_point = surface_data
                    .cached_state
                    .get::<DrmSyncobjCachedState>()
                    .pending()
                    .acquire_point
                    .clone();
                let dmabuf = surface_data
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .pending()
                    .buffer
                    .as_ref()
                    .and_then(|assignment| match assignment {
                        BufferAssignment::NewBuffer(buffer) => get_dmabuf(buffer).cloned().ok(),
                        _ => None,
                    });
                (acquire_point, dmabuf)
            });
            let Some(dmabuf) = maybe_dmabuf else { return };
            let Some(client) = surface.client() else {
                return;
            };
            if let Some(acquire_point) = acquire_point
                && let Ok((blocker, source)) = acquire_point.generate_blocker()
                && block_commit_on(state, surface, client.clone(), blocker, source)
            {
                return;
            }
            if let Ok((blocker, source)) = dmabuf.generate_blocker(Interest::READ) {
                block_commit_on(state, surface, client, blocker, source);
            }
        });
    }

    fn commit(
        &mut self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        self.commits_since_render = self.commits_since_render.wrapping_add(1);

        // Per-surface damage; global dirty would force every CRTC to redraw
        // on every commit and defeat the per-output damage tracker.
        self.mark_dirty_for_surface(surface);

        // Trim corner rects from CSD toplevels' opaque regions so the
        // background can render through. Some CSD apps (LibreOffice/GTK3)
        // declare the full rect opaque while rendering transparent corners,
        // leaving black artifacts where damage tracking skips redraws.
        // ARGB only — XRGB is handled in RoundedCornerElement::opaque_regions.
        // Skipped for `decoration = "none"` (pass-through promise).
        if !self
            .decorations
            .contains_key(&DecorationKey::Surface(surface.id()))
        {
            with_states(surface, |states| {
                // Every commit of every surface lands here, and only toplevels
                // can carve — bail before the rule read so subsurfaces, popups,
                // layer surfaces and cursors pay a single data_map lookup.
                if states.data_map.get::<XdgToplevelSurfaceData>().is_none() {
                    return;
                }
                // `applied_rule` re-enters `with_states`, whose private-data
                // mutex this closure already holds — read the rule off the
                // states in hand instead.
                let applied = states
                    .data_map
                    .get::<std::sync::Mutex<driftwm::config::AppliedWindowRule>>()
                    .and_then(|m| m.lock().ok())
                    .map(|guard| guard.clone());
                let mode = driftwm::config::effective_decoration_mode(
                    applied.as_ref().and_then(|r| r.decoration.as_ref()),
                    &self.config.decorations.default_mode,
                );
                if matches!(mode, driftwm::config::DecorationMode::None) {
                    return;
                }
                let corner_radius = driftwm::config::effective_corner_radius(
                    applied.as_ref(),
                    mode,
                    &self.config.decorations,
                );
                let mut guard = states.cached_state.get::<SurfaceAttributes>();
                let attrs = guard.current();
                if let Some(ref mut region) = attrs.opaque_region {
                    let Some(bounds) = region
                        .rects
                        .iter()
                        .filter(|(k, _)| matches!(k, RectangleKind::Add))
                        .map(|(_, r)| *r)
                        .reduce(|a, b| a.merge(b))
                    else {
                        return;
                    };
                    let r = corner_radius + 2;
                    if bounds.size.w > 2 * r && bounds.size.h > 2 * r {
                        let (x, y, w, h) =
                            (bounds.loc.x, bounds.loc.y, bounds.size.w, bounds.size.h);
                        for corner in [
                            Rectangle::new((x, y).into(), (r, r).into()),
                            Rectangle::new((x + w - r, y).into(), (r, r).into()),
                            Rectangle::new((x + w - r, y + h - r).into(), (r, r).into()),
                            Rectangle::new((x, y + h - r).into(), (r, r).into()),
                        ] {
                            region.rects.push((RectangleKind::Subtract, corner));
                        }
                    }
                }
            });
        }

        // The buffer handler below rebuilds every surface in this tree, sync
        // subsurfaces included, so the whole tree is checked rather than just
        // the committed surface. An opaque region only lets the renderer skip
        // what it covers; dropping one costs culling, never correctness. Gated
        // on the same sync-subsurface bail the handler uses, so the two walk
        // the identical set: a sync subsurface is rebuilt only on its parent's
        // commit, whose walk already reaches it.
        //
        // The handler also takes the sync points, so the release points are read
        // here.
        let explicit_sync = self.syncobj_state.is_some();
        let mut held_commits = Vec::new();
        if !is_sync_subsurface(surface) {
            with_surface_tree_upward(
                surface,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |surface, states, _| {
                    let mut guard = states.cached_state.get::<SurfaceAttributes>();
                    let attrs = guard.current();
                    if attrs
                        .opaque_region
                        .as_ref()
                        .is_some_and(|region| region.rects.len() > MAX_OPAQUE_REGION_RECTS)
                    {
                        attrs.opaque_region = None;
                    }
                    if explicit_sync && attrs.buffer.is_some() {
                        let mut points = states.cached_state.get::<DrmSyncobjCachedState>();
                        let release = points.current().release_point.clone();
                        if release.is_some() || self.held_buffers.shows(surface) {
                            held_commits.push((surface.clone(), release));
                        }
                    }
                },
                |_, _, _| true,
            );
        }

        // Without this, bbox_from_surface_tree returns 0x0.
        smithay::backend::renderer::utils::on_commit_buffer_handler::<DriftWm>(surface);
        for (surface, release) in held_commits {
            self.held_buffers.committed(&surface, release);
        }

        // Accumulate `wl_surface.attach` offset onto the DnD icon so it
        // stays anchored to the client's grab point.
        if matches!(&self.dnd_icon, Some(icon) if &icon.surface == surface) {
            let dnd_icon = self.dnd_icon.as_mut().unwrap();
            with_states(&dnd_icon.surface, |states| {
                let buffer_delta = states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .buffer_delta
                    .take()
                    .unwrap_or_default();
                dnd_icon.offset += buffer_delta;
            });
        }

        // Enter `Locked` only once every output's lock surface has committed,
        // not the first — avoids a blank flash while others still show the
        // desktop. Only a lock surface returns early here: any other surface
        // still owes its initial configure, and a client that never gets one
        // hangs forever.
        if let crate::state::SessionLock::Pending {
            ref mut ready_outputs,
            ..
        } = self.session_lock
            && let Some(output) = self
                .lock_surfaces
                .iter()
                .find(|(_, ls)| ls.wl_surface() == surface)
                .map(|(o, _)| o.clone())
        {
            ready_outputs.insert(output);

            let all_ready = self.lock_surfaces.keys().all(|o| ready_outputs.contains(o));
            if all_ready {
                // Must precede the replace below — this only clears the timer
                // while `self.session_lock` still reads `Pending`.
                self.cancel_pending_deadline();
                let old =
                    std::mem::replace(&mut self.session_lock, crate::state::SessionLock::Unlocked);
                if let crate::state::SessionLock::Pending { locker, .. } = old {
                    self.enter_locked(locker);
                }
            }
            return;
        }

        // The deadline can reach `Locked` before the client has made any lock
        // surface, and the arm above no longer matches once it has — so this is
        // what hands a late one the keyboard. `is_locked`, not
        // `renders_lock_frame`: the two differ only over a `Pending`, and the
        // arm above answers every `Pending` lock-surface commit and returns, so
        // nothing reaches here to tell them apart. Stated for whoever widens
        // this next — the question it asks is who owns the keyboard, not what
        // the outputs paint.
        if self.session_lock.is_locked()
            && self
                .lock_surfaces
                .values()
                .any(|ls| ls.wl_surface() == surface)
        {
            self.focus_lock_surface();
        }

        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            let window = self.window_for_surface(&root);
            if let Some(window) = window {
                window.on_commit();
                if let Some(resize) = self.pending_resizes.get_mut(&root.id()) {
                    resize.redrawn |= window.geometry().size != resize.at_request;
                }
                // A commit that acks the requested size (or picks a different
                // one) resolves an in-flight geometry chase to the live rect.
                self.resolve_window_animation_commit(&window);

                self.place_if_pending(&window, &root);

                self.handle_resize_commit(&window, &root);

                // Settle a fit, fill or fullscreen exit once the client has
                // actually left its pre-exit size — firing earlier would
                // centre the big old size and land off-screen.
                if let Some(&PendingRecenter { pre_exit_size, .. }) =
                    self.pending_recenter.get(&root.id())
                {
                    let geo = window.geometry();
                    if geo.size.w > 0
                        && geo.size.h > 0
                        && geo.size != pre_exit_size
                        && let Some(new_loc) = self.owed_loc(&window, geo.size)
                    {
                        // A move, not a restack: the exit already raised it,
                        // and a dialog above it must stay above.
                        self.stage
                            .set_position(&StageWindow::Client(window.clone()), new_loc);
                        self.refresh_stable_snap_rect(&StageWindow::Client(window.clone()));
                        self.pending_recenter.remove(&root.id());
                        self.session_store_mark_dirty();
                        self.sync_pinned_locs();
                    }
                }

                self.pinned_window_committed(&window);

                self.recentre_fullscreen_window(&window);

                // Ahead of the two below: it may move the window into a slot,
                // which settles in this commit and must not read as a grow.
                self.front_window_committed(&window, &root);

                self.settle_adopted_stable_rect(&window, &root);

                self.reflow_grown_snapped_window(&window, &root);

                // The commit of a window on no output marks no output dirty,
                // yet a capture of it waits on a pass to judge its frame.
                if self
                    .image_copy_capture_state
                    .has_parked_toplevel_frame(&root)
                {
                    super::wake_capture_output(self, &PendingCaptureKind::Toplevel(root.clone()));
                }
            }
        }

        if self.handle_canvas_layer_commit(surface) {
            return;
        }

        if self.handle_layer_commit(surface) {
            self.popups.commit(surface);
            return;
        }

        self.popups.commit(surface);

        ensure_initial_configure(surface, self);
    }
}

/// Send the initial configure for an xdg toplevel that hasn't been
/// configured yet, so the client can start rendering.
fn ensure_initial_configure(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    state: &DriftWm,
) {
    if let Some(window) = state
        .stage
        .windows()
        .find(|w| w.wl_surface().as_deref() == Some(surface))
    {
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let initial_configure_sent =
            smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .initial_configure_sent
            });
        if !initial_configure_sent {
            toplevel.send_configure();
        }
    }
}

/// Defuse a commit that lands on a destroyed `ext_session_lock_surface_v1`.
///
/// smithay registers its lock validation hook at `get_lock_surface` and never
/// removes it, while the role's `destroyed` resets `last_acked` and leaves the
/// dead proxy in the attributes. The hook returns early while that proxy is
/// destroyed, so an ordinary unlock is safe on its own; the exposed case is a
/// `wl_surface` with two live roles whose stale one is destroyed (below), where
/// the hook's first, unconditional check fails and posts on the live role.
///
/// There is no destroy seam to mark, so the orphan is recognised from state
/// shape: for a role driftwm configured, `pending_configures` empty *and*
/// `last_acked` unset is reachable only through `destroyed` — live-and-unacked
/// still holds the configure we sent, live-and-acked holds the ack.
///
/// One residual: a client that calls `get_lock_surface` twice on one
/// `wl_surface` gets two live roles over shared attributes (`give_role` accepts
/// a repeat of the same role, and smithay's duplicate-output guard compares
/// per-client `wl_output` resources, so a second binding dodges it). Destroying
/// the *stale* proxy then runs the reset on attributes the *current* role is
/// using, and we latch this surface as orphaned while its role is live. The
/// role's proxy is unreachable from here — `LockSurfaceAttributes::surface` is
/// `pub(crate)` and `LockSurface` keeps its handle private — so liveness can't
/// be tested to rule it out. Once the latch trips, every later commit on that
/// surface — live role or not — also has its pending buffer taken below, so a
/// live lock surface freezes at its last frame (the buffer itself is still
/// released, so the client doesn't stall on it). It fails safe: the session
/// stays locked, nothing leaks, no client is killed. Getting there needs a
/// client-side protocol violation smithay declines to reject.
fn neutralise_orphaned_lock_commit(states: &smithay::wayland::compositor::SurfaceData) {
    let Some(marker) = states.data_map.get::<LockRoleMarker>() else {
        return;
    };
    if !marker.configured.load(Ordering::Relaxed) {
        return;
    }
    let Some(attributes) = states.data_map.get::<LockSurfaceData>() else {
        return;
    };

    let mut attributes = attributes.lock().unwrap();
    let orphaned = marker.role_destroyed(&attributes);
    if !orphaned {
        return;
    }
    marker.orphaned.store(true, Ordering::Relaxed);

    // Answer the fatal first check. The serial is arbitrary — a configure that
    // was never sent can never be acked, since `ack_configure` only matches
    // against `pending_configures`.
    if attributes.last_acked.is_none() {
        attributes.last_acked = Some(LockSurfaceConfigure {
            state: LockSurfaceState::default(),
            serial: SERIAL_COUNTER.next_serial(),
        });
    }
    drop(attributes);

    // Both buffer assignments can be fatal past that check: `Removed` posts
    // `NullBuffer` outright — unlike layer shell, which reads it as an unmap —
    // and a `NewBuffer` with readable dimensions fails the dimensions check
    // against the sizeless synthetic configure above. `None` is the only
    // assignment the hook lets through unconditionally, so take the buffer
    // whatever it is.
    //
    // Chained, not bound to a variable: holding this guard while we lock the
    // renderer state below would take the two locks in the reverse order
    // on_commit_buffer_handler uses.
    let discarded = states
        .cached_state
        .get::<SurfaceAttributes>()
        .pending()
        .buffer
        .take();
    if let Some(BufferAssignment::NewBuffer(buffer)) = discarded {
        // Nothing else releases what we discard here: release-on-replace lives
        // in SurfaceAttributes' merge_into, which runs on the cache merge, not
        // on a hook write.
        //
        // Skip the buffer the renderer is still holding, but for a different
        // reason than the layer branch above: `None` never drives
        // RendererSurfaceState::reset, so nothing releases it now. It goes back
        // on the `wl_surface`'s destruction or on the next role's first mapped
        // frame, both of which drop the renderer's last reference. Releasing it
        // here instead would double-release a buffer the client re-attached.
        let held_by_renderer = states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .is_some_and(|data| data.lock().unwrap().buffer().is_some_and(|b| b == buffer));
        if !held_by_renderer {
            buffer.release();
        }
    }
    discard_pending_sync_points(states);
}

/// Drop a neutralised commit's explicit-sync points along with its buffer:
/// smithay's syncobj hook runs after ours and would post `no_buffer` on an
/// acquire point left without one, and nothing would signal the release point.
/// Same as smithay's own handling of `wp_linux_drm_syncobj_surface_v1.destroy`.
fn discard_pending_sync_points(states: &smithay::wayland::compositor::SurfaceData) {
    let mut guard = states.cached_state.get::<DrmSyncobjCachedState>();
    let pending = guard.pending();
    pending.acquire_point = None;
    if let Some(release) = pending.release_point.take()
        && let Err(err) = release.signal()
    {
        tracing::warn!("failed to signal a discarded commit's release point: {err}");
    }
}

/// Hold `surface`'s commit until `source` fires. False if the source couldn't
/// be added, so the commit isn't blocked.
fn block_commit_on<S>(
    state: &DriftWm,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    client: Client,
    blocker: impl Blocker + Send + 'static,
    source: S,
) -> bool
where
    S: EventSource<Ret = std::io::Result<()>> + 'static,
{
    let inserted = state
        .loop_handle
        .insert_source(source, move |_, _, data: &mut DriftWm| {
            if let Some(client_state) = client.get_data::<ClientState>() {
                let dh = data.display_handle.clone();
                client_state.compositor_state.blocker_cleared(data, &dh);
            }
            Ok(())
        })
        .is_ok();
    if inserted {
        add_blocker(surface, blocker);
    }
    inserted
}

impl DriftWm {
    /// Returns true if the surface belonged to a canvas layer.
    fn handle_canvas_layer_commit(
        &mut self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> bool {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }

        let idx = self
            .canvas_layers
            .iter()
            .position(|cl| cl.surface.wl_surface() == &root);
        let Some(idx) = idx else {
            return false;
        };

        // Records the commit for exclusive focus; the result is unused because
        // a canvas layer claims no on-demand focus at map.
        crate::state::layer_just_mapped(&self.canvas_layers[idx].surface);

        // First commit: resolve position once surface size is known. Through the
        // same converter `layer_inventory` reports with, so a rule's position and
        // the position read back describe one rect.
        if self.canvas_layers[idx].position.is_none() {
            let geo = self.canvas_layers[idx].surface.bbox();
            if geo.size.w > 0 && geo.size.h > 0 {
                let (rx, ry) = self.canvas_layers[idx].rule_position;
                let chrome = self.canvas_layer_chrome(idx);
                self.canvas_layers[idx].position =
                    Some(driftwm::canvas::rule_to_content(rx, ry, geo.size, chrome));
            }
        }

        // A 0 in the size request means fill the output; the protocol only
        // allows it with both edges of that axis anchored. A changed request
        // gets a fresh configure, which is how a self-sizing widget grows. So
        // does the fresh initial commit after a hide, though it may ask for
        // the size it had; the hide itself is owed none.
        let requested = with_states(&root, |states| {
            let mut guard = states.cached_state.get::<LayerSurfaceCachedState>();
            guard.current().size
        });
        let output_size = crate::state::output_logical_size(&self.canvas_layers[idx].output);
        let fill = |requested: i32, output: i32| if requested > 0 { requested } else { output };
        let size = smithay::utils::Size::from((
            fill(requested.w, output_size.w),
            fill(requested.h, output_size.h),
        ));
        if !crate::state::layer_awaits_initial_commit(&self.canvas_layers[idx].surface)
            && (crate::state::layer_owes_initial_configure(&root)
                || self.canvas_layers[idx].configured_size != Some(size))
        {
            let layer = self.canvas_layers[idx].surface.layer_surface();
            layer.with_pending_state(|state| state.size = Some(size));
            layer.send_configure();
            self.canvas_layers[idx].configured_size = Some(size);
        }

        // Placed, it is shown wherever a view covers it, and the membership
        // pass tells it the scale of the output showing most of it.
        if self.canvas_layers[idx].position.is_none() {
            crate::handlers::layer_shell::send_layer_preferred_scale(
                &self.canvas_layers[idx].surface,
                &self.canvas_layers[idx].output,
            );
        }

        let layer = self.canvas_layers[idx].surface.clone();
        self.drop_unmapped_layer_claims(&layer);
        self.update_keyboard_focus(smithay::utils::SERIAL_COUNTER.next_serial());

        self.popups.commit(surface);
        true
    }

    /// Returns true if the surface belonged to a layer.
    fn handle_layer_commit(
        &mut self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> bool {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }

        let output = self.space.outputs().cloned().collect::<Vec<_>>();
        let mut found_output = None;
        for o in &output {
            let map = layer_map_for_output(o);
            if map
                .layer_for_surface(&root, smithay::desktop::WindowSurfaceType::ALL)
                .is_some()
            {
                found_output = Some(o.clone());
                break;
            }
        }

        let Some(output) = found_output else {
            return false;
        };

        let mut map = layer_map_for_output(&output);
        map.arrange();

        let desktop_layer = map
            .layer_for_surface(&root, smithay::desktop::WindowSurfaceType::ALL)
            .cloned();
        if let Some(desktop_layer) = &desktop_layer {
            crate::handlers::layer_shell::send_layer_preferred_scale(desktop_layer, &output);
        }

        // Drop the map guard before set_focus reenters SeatHandler.
        drop(map);

        if let Some(desktop_layer) = desktop_layer {
            let just_mapped = crate::state::layer_just_mapped(&desktop_layer);
            self.drop_unmapped_layer_claims(&desktop_layer);
            if just_mapped {
                self.claim_on_demand_layer_at_map(&desktop_layer);
            }
            if crate::state::layer_owes_initial_configure(&root)
                && !crate::state::layer_awaits_initial_commit(&desktop_layer)
            {
                desktop_layer.layer_surface().send_configure();
            }
            self.update_keyboard_focus(smithay::utils::SERIAL_COUNTER.next_serial());
        }

        true
    }

    /// Resizing from top/left edges shifts the window position to compensate
    /// for the size change; otherwise the opposite edge would move.
    fn handle_resize_commit(
        &mut self,
        window: &smithay::desktop::Window,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        let resize_state = with_states(surface, |states| {
            *states
                .data_map
                .get_or_insert(|| RefCell::new(ResizeState::Idle))
                .borrow()
        });

        let (edges, initial_screen_pos, last_committed_size) = match resize_state {
            ResizeState::Resizing {
                edges,
                initial_screen_pos,
                last_committed_size,
            }
            | ResizeState::WaitingForLastCommit {
                edges,
                initial_screen_pos,
                last_committed_size,
            } => (edges, initial_screen_pos, last_committed_size),
            ResizeState::Idle => {
                // A step/IPC resize (`msg resize`, grow/shrink) never arms
                // `ResizeState` — it writes a `PendingResize` and a plain sized
                // configure — so its answering commit is the only seam where the
                // durable size actually lands. Mark it like the grab path's
                // settle does, so a crash after the request restores the new
                // size, not the pre-resize one.
                if self
                    .pending_resizes
                    .get(&surface.id())
                    .is_some_and(|r| r.is_live(window))
                {
                    self.session_store_mark_dirty();
                }
                return;
            }
        };

        let current_geo = window.geometry();

        // Compensate incrementally from wherever the window is now, against the
        // size this commit replaces. The only job here is to hold the opposite
        // edge still across one size change; deriving the position absolutely
        // from the grab start would also undo anything that placed the window
        // between the release and this commit (a fill, a fit, an exit, an IPC
        // move), and the settle can be owed indefinitely.
        //
        // A placement that changed the size as well as the position owns both,
        // and the delta is then measured against a size the resize never asked
        // for — so skip the compensation and let the placement stand. Each
        // witness is exact: `begin_client_resize` clears fit and fill at entry,
        // so either membership here landed after the grab started, and an owed
        // recenter is how the three exits record having configured a different
        // size. The map itself stays unconditional — it doubles as the resize's
        // z-raise.
        let placement_owns_size = self.placement_owns_size(window);
        let size_changed = current_geo.size != last_committed_size;

        if initial_screen_pos.is_some() {
            // Pinned: top/left-edge resize moves `screen_pos` so the opposite
            // edge stays fixed. The Space loc is re-synced here directly because
            // the per-frame loc-sync only fires on camera changes.
            if let Some(site) = self.stage.pin_of(window).cloned() {
                let mut new_sp = site.screen_pos;
                if !placement_owns_size {
                    if has_top(edges) {
                        new_sp.y = site.screen_pos.y + (last_committed_size.h - current_geo.size.h);
                    }
                    if has_left(edges) {
                        new_sp.x = site.screen_pos.x + (last_committed_size.w - current_geo.size.w);
                    }
                }
                self.stage.set_pin(
                    window,
                    driftwm::stage::PinnedSite {
                        screen_pos: new_sp,
                        ..site.clone()
                    },
                );
                // A click on the border commits too, and must not take the limit of
                // the monitor for the distance.
                if size_changed && !placement_owns_size {
                    self.measure_pin(window);
                }
                // Output gone: keep the screen_pos update, skip only the
                // loc re-anchor — the tail below must still run to reset
                // ResizeState.
                if let Some(output) = self.output_by_name(&site.output) {
                    let (camera, zoom) = {
                        let os = crate::state::output_state(&output);
                        (os.camera, os.zoom)
                    };
                    let canvas = driftwm::canvas::CanvasLoc::rounded(
                        driftwm::canvas::screen_to_canvas(
                            driftwm::canvas::ScreenPos(new_sp.to_f64()),
                            camera,
                            zoom,
                        )
                        .0,
                    );
                    self.map_window(window.clone(), canvas, false);
                }
            }
        } else if let Some(current_pos) = self.stage.position_of(window) {
            // `if let`, not an early return on `None`: the tail below has to run
            // whatever happens here, or `WaitingForLastCommit` is stranded and
            // every later commit re-runs the settle. The map stays unconditional
            // inside it — it doubles as the resize's z-raise, and skipping it
            // when the delta is zero would silently drop that raise.
            let mut shift = smithay::utils::Point::<i32, smithay::utils::Logical>::default();
            if !placement_owns_size {
                if has_top(edges) {
                    shift.y = last_committed_size.h - current_geo.size.h;
                }
                if has_left(edges) {
                    shift.x = last_committed_size.w - current_geo.size.w;
                }
            }
            self.map_window(window.clone(), current_pos + shift, false);
        }

        // Bump the blur generation only when this commit actually changed the
        // committed size. handle_resize_commit runs on every commit of the
        // toplevel, so an unconditional bump would force every frosted window on
        // all outputs to re-blur at a busy client's repaint rate under a
        // held-still resize border. The top/left reposition above is derived
        // from the size delta, so an unchanged committed size means no
        // reposition either.
        if size_changed {
            self.render.blur_geometry_generation += 1;
        }

        let waiting = matches!(resize_state, ResizeState::WaitingForLastCommit { .. });
        // The size of a later commit would move a pin that holds an edge, so
        // for one the resize ends with the answer to the last size sent.
        let owes_last_size = self
            .stage
            .pin_of(window)
            .is_some_and(|site| site.edge.is_some())
            && crate::state::owes_last_size(window);
        if waiting && !owes_last_size {
            // Anchor the window's own size to what the client drew of the user's
            // final choice. Skipped under a fit, fill or fullscreen (they keep
            // the size they hand back) and for a commit answering an older
            // configure than the last; an owed recenter does not stop it, the
            // size is still the user's.
            if !self.stage.is_fit(window)
                && !self.stage.is_fill(window)
                && !self.stage.is_fullscreen(window)
                && crate::state::answered_configured_size(window)
            {
                self.stage.set_restore_size(window, current_geo.size);
            }
            with_states(surface, |states| {
                states
                    .data_map
                    .get_or_insert(|| RefCell::new(ResizeState::Idle))
                    .replace(ResizeState::Idle);
            });
            self.refresh_stable_snap_rect(&StageWindow::Client(window.clone()));
            // The grab's `unset` is too early for this: a client resize is
            // witnessed by the surface's own `ResizeState`, which only reaches
            // `Idle` on the commit above, so scheduling at release would flush
            // into a still-live grab and simply defer again. A resize that nets
            // no size change has nothing to configure, so this hook waits on
            // whatever the client commits next — up to the relaunch TTL, whose
            // end state is the documented stale duplicate.
            self.schedule_deferred_adoptions();
        } else if size_changed {
            // Still resizing: carry the new committed size forward so the next
            // commit compares against it (write-back only on change).
            let last_committed_size = current_geo.size;
            let carried = if waiting {
                ResizeState::WaitingForLastCommit {
                    edges,
                    initial_screen_pos,
                    last_committed_size,
                }
            } else {
                ResizeState::Resizing {
                    edges,
                    initial_screen_pos,
                    last_committed_size,
                }
            };
            with_states(surface, |states| {
                states
                    .data_map
                    .get_or_insert(|| RefCell::new(ResizeState::Idle))
                    .replace(carried);
            });
        }
    }

    /// Pay off the stable snap rect an adopt deferred, on the first commit whose
    /// geometry is the size the adopt configured. Until then the window has no
    /// stable rect at all, which is what keeps `reflow_grown_snapped_window`
    /// (whose whole premise is a footprint that grew past a settled one) off a
    /// client still drawing its pre-adopt size.
    fn settle_adopted_stable_rect(
        &mut self,
        window: &smithay::desktop::Window,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        let Some(&adopt_size) = self.pending_adopt_settle.get(&surface.id()) else {
            return;
        };
        // A commit within a pixel of `adopt_size` is a size the reflow's grow
        // test could never act on, so count it as settled rather than hold the
        // debt over a rounding difference.
        const EPS: i32 = 1;
        let size = window.geometry().size;
        if (size.w - adopt_size.w).abs() > EPS || (size.h - adopt_size.h).abs() > EPS {
            return;
        }
        let client = StageWindow::Client(window.clone());
        // A window with no canvas footprint (pinned / fullscreen) has no rect to
        // record, and clearing the debt against a write that never lands would
        // leave it with no stable rect at all. Keep owing until it has one.
        if self.snap_rect_for(&client).is_none() {
            return;
        }
        self.pending_adopt_settle.remove(&surface.id());
        self.refresh_stable_snap_rect(&client);
    }

    /// A snapped window that resizes *itself* larger — not via a resize grab —
    /// can grow over its neighbors. The classic case is a game that maps at a
    /// small size then jumps to its full render resolution a frame later. Move
    /// it beside its former cluster so the snap gaps survive, and recenter the
    /// camera if it's the focused window.
    ///
    /// No-ops unless the footprint actually grew into an overlap: shrinks and
    /// grows into free space keep their position. Resize-grab motion (and its
    /// cluster cascade) is owned by `handle_resize_commit`, so this fires only
    /// on `ResizeState::Idle`.
    fn reflow_grown_snapped_window(
        &mut self,
        window: &smithay::desktop::Window,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        let resize_state = with_states(surface, |states| {
            *states
                .data_map
                .get_or_insert(|| RefCell::new(ResizeState::Idle))
                .borrow()
        });
        if !matches!(resize_state, ResizeState::Idle) {
            return;
        }
        // A filled window is deliberately grown in place and may retain an
        // unresolvable overlap; reflowing it here would translate it (violating
        // fill's never-move contract) off a now-stale stable snap rect.
        if self.is_window_fullscreen(window)
            || self.stage.is_fit(window)
            || self.stage.is_fill(window)
        {
            return;
        }

        let Some(&stable) = self.stable_snap_rects.get(&surface.id()) else {
            return;
        };
        // `snap_rect_for` returns `None` for widgets / pinned / fullscreen, so
        // this also filters those out.
        let Some(current) = self.snap_rect_for(&StageWindow::Client(window.clone())) else {
            return;
        };

        // Cheap early-out: `commit` runs on every frame, so bail before any
        // cluster math unless the footprint grew past its settled size.
        const EPS: f64 = 1.0;
        let grew = (current.x_high - current.x_low) > (stable.x_high - stable.x_low) + EPS
            || (current.y_high - current.y_low) > (stable.y_high - stable.y_low) + EPS;
        if !grew {
            return;
        }
        // Snapped to nothing, so no gap to save.
        if !window.takes_part_in_snapping() {
            return;
        }

        // Clients may ack a configure before their resized frame lands, so ack
        // state can't gate this: a surface mid-settle after a fullscreen/fit/fill
        // exit keeps committing stale-sized frames until it resizes.
        if self.pending_recenter.contains_key(&surface.id()) {
            return;
        }

        // A commit that lands while the client still owes the server a resize it
        // configured carries a stale footprint — a window exiting fullscreen
        // keeps committing viewport-sized frames until it acks the restore
        // configure. Reflowing off that stale size would relocate the window, so
        // wait for the settle.
        if crate::state::owes_a_configured_size(window) {
            return;
        }

        let gap = self.config.snap_gap;
        // Every snap-rect citizen — live windows and suspended stand-ins alike —
        // counts as a neighbor; `snap_rect_for` drops widgets / pinned /
        // fullscreen. A `snap = false` window is nobody's neighbor, not even one it
        // covers. Nor is a front window over its place: the two overlap on
        // purpose. Where `window` is one of the pair, its `stable`
        // rect decides, so growing over one that was moved off is a collision.
        let own_place = self.place_behind(window);
        let others: Vec<(StageWindow, driftwm::layout::snap::SnapRect)> = self
            .stage
            .windows()
            .filter_map(|w| {
                if w == window || !w.takes_part_in_snapping() {
                    return None;
                }
                let rect = self.snap_rect_for(w)?;
                let place = w.client().and_then(|w| self.place_behind(w));
                let place_rect = match place {
                    Some(place) if place == *window => Some(stable),
                    Some(place) => self.snap_rect_for(&place),
                    None => (own_place.as_ref() == Some(w)).then_some(stable),
                };
                if place_rect.is_some_and(|place| place.overlaps(&rect)) {
                    return None;
                }
                Some((w.clone(), rect))
            })
            .collect();

        // Gate on "was snapped", measured from the pre-grow (stable) rect: the
        // grown rect may already overlap a neighbor and no longer read as
        // edge-adjacent. The first such neighbor also anchors re-placement.
        let anchor = others
            .iter()
            .find(|(_, r)| driftwm::layout::cluster::adjacent_side(&stable, r, gap).is_some())
            .map(|(w, _)| w.clone());
        let Some(anchor) = anchor else {
            return;
        };

        // Only reflow when the grow actually collided; growing into free space
        // keeps the window put.
        if !others.iter().any(|(_, r)| current.overlaps(r)) {
            return;
        }

        let content_size = window.geometry().size;
        let chrome = self.element_chrome(window);
        let Some(new_loc) = self.reflow_adjacent_to(&anchor, window, content_size, chrome) else {
            return;
        };
        if self.stage.position_of(window) == Some(new_loc) {
            return;
        }
        self.map_window(window.clone(), new_loc, false);
        self.refresh_stable_snap_rect(&StageWindow::Client(window.clone()));

        // Recenter only when the reflow pushed the focused window (partly) out
        // of view — a large jump (the game landing beside its neighbor) follows
        // the window; an in-view nudge (sidebar toggle, font bump) leaves the
        // camera alone. `0.999` absorbs subpixel rounding at the viewport edge.
        const FULLY_VISIBLE: f64 = 0.999;
        if self.focused_window().as_ref() == Some(window)
            && !self.window_visible_at_least(window, FULLY_VISIBLE)
        {
            self.navigate_to_window(window, NavZoom::Keep);
        }
    }
}

impl BufferHandler for DriftWm {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for DriftWm {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}
