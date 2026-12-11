use smithay::{
    desktop::{self, PopupKind, layer_map_for_output},
    input::pointer::CursorImageStatus,
    reexports::wayland_server::{Resource, protocol::wl_output::WlOutput},
    utils::SERIAL_COUNTER,
    wayland::{
        compositor::with_states,
        shell::{
            wlr_layer::{
                Anchor, Layer, LayerSurface, LayerSurfaceCachedState, WlrLayerShellHandler,
                WlrLayerShellState,
            },
            xdg::PopupSurface,
        },
    },
};

use std::sync::atomic::{AtomicBool, Ordering};

/// Set in the surface data_map when a layer role on a `wl_surface` is
/// destroyed, cleared when it takes a new one. While set, our pre-commit hook
/// (registered early in `new_surface`) strips this surface's buffers and forces
/// full anchors, so smithay's validation hook (which itself skips a commit
/// while the role object is destroyed) cannot post an error on a second live
/// role over the zeroed state. The surface is therefore deliberately
/// unmappable until the next `get_layer_surface`.
pub(crate) struct LayerDestroyedMarker(pub AtomicBool);

use crate::state::{CanvasLayer, DriftWm};

/// Tell a layer surface the scale of `output`.
///
/// `new_fractional_scale` fires before the surface has a layer role and can
/// only offer the active output's scale, so a bar on any other output would
/// render at the wrong density for its whole life. Membership never revisits a
/// screen-anchored layer: unlike a window, it stays on its one output. A canvas
/// layer is told the scale of the output it was created for until it has a
/// position; from then on the membership pass tells it, as it does a window.
///
/// Called from the commit handlers rather than from `get_layer_surface`,
/// because the client picks the order of `get_layer_surface` and
/// `get_fractional_scale`: correcting at role creation misses the client that
/// asks for the scale object second. A commit always follows, and
/// `set_preferred_scale` swallows repeats. Every commit re-asserts it for a
/// screen-anchored layer; a placed canvas layer's commits tell it nothing and
/// the membership pass does.
pub(crate) fn send_layer_preferred_scale(
    surface: &desktop::LayerSurface,
    output: &smithay::output::Output,
) {
    let scale = output.current_scale().fractional_scale();
    surface.with_surfaces(|_surface, states| {
        smithay::wayland::fractional_scale::with_fractional_scale(states, |fractional| {
            fractional.set_preferred_scale(scale);
        });
    });
}

impl WlrLayerShellHandler for DriftWm {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: LayerSurface,
        output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        tracing::info!("New layer surface: {namespace}");

        // New surface arrived — clear loading cursor
        if self.cursor.exec_cursor_deadline.take().is_some() {
            self.cursor.exec_cursor_show_at = None;
            self.cursor.cursor_status = CursorImageStatus::default_named();
        }

        // Clear any stale destroyed marker — the wl_surface may be reused
        // (e.g. swayosd destroys and recreates layer surfaces on the same wl_surface)
        with_states(surface.wl_surface(), |states| {
            let was_set = states
                .data_map
                .get::<LayerDestroyedMarker>()
                .is_some_and(|marker| marker.0.swap(false, Ordering::Relaxed));
            // Nothing else undoes the full anchors the hook wrote:
            // LayerSurfaceCachedState's Cacheable::commit returns *self and the
            // cache never resets pending, so they would survive into this role
            // and size it to the whole output. Reset the anchor alone —
            // get_layer_surface has already written .layer into the same state.
            // Both halves: commit is `*self` and merge_into is `*into = self`,
            // so the orphaned commit poisoned current() too, and current() is
            // the half LayerMap::arrange reads via LayerSurface::cached_state().
            if was_set {
                let mut guard = states.cached_state.get::<LayerSurfaceCachedState>();
                guard.pending().anchor = Anchor::empty();
                guard.current().anchor = Anchor::empty();
            }
        });
        // A role that only hid leaves a record that would hide the new role's
        // first commit from exclusive focus.
        crate::state::reset_layer_map_record(surface.wl_surface());

        // Resolve output: use requested output or fall back to the first available
        let resolved_output = output
            .as_ref()
            .and_then(|wl_out| {
                let client = wl_out.client()?;
                self.space
                    .outputs()
                    .find(|o| o.client_outputs(&client).any(|co| co == *wl_out))
            })
            .cloned()
            .or_else(|| self.active_output());

        let Some(resolved_output) = resolved_output else {
            // Dropping it silently would leave the client holding a live role,
            // waiting on a configure nothing will ever send. Close the contract
            // so it can retry or give up.
            tracing::warn!("No output available for layer surface, closing");
            surface.send_close();
            return;
        };

        // Check if a window rule with position matches this namespace.
        // Count existing canvas layers with the same namespace so the Nth
        // surface matches the Nth rule (supports duplicate app_id rules).
        let existing_count = self
            .canvas_layers
            .iter()
            .filter(|cl| cl.namespace == namespace)
            .count();
        let rule = self
            .config
            .match_window_rule_nth(&namespace, "", existing_count)
            .cloned();
        if let Some(ref rule) = rule
            && let Some((rx, ry)) = rule.position
        {
            // No configure here: the size request arrives with the first
            // commit, and the commit handler answers it.
            let desktop_surface = desktop::LayerSurface::new(surface, namespace.clone());

            // Output::enter (vs raw wl_surface.enter) tells the client the
            // output's scale/transform and records the surface in enter
            // tracking, so leave_all on output teardown covers canvas layers.
            // Skip a placeholder output: its wl_output global is dead, so
            // entering it would reference a NULL proxy.
            if !self.disconnected_outputs.contains(&resolved_output.name()) {
                resolved_output.enter(desktop_surface.wl_surface());
            }

            self.canvas_layers.push(CanvasLayer {
                surface: desktop_surface,
                rule_position: (rx, ry),
                position: None,
                namespace,
                output: resolved_output,
                configured_size: None,
            });
            return;
        }

        // The placeholder the last monitor left is no output to live on: mapped
        // there, a bar could take the keyboard, and the monitor that replaces
        // the placeholder would retire it with the bar still in its map.
        if self.disconnected_outputs.contains(&resolved_output.name()) {
            tracing::debug!("No monitor attached for layer surface, closing");
            surface.send_close();
            return;
        }

        // Normal layer surface — map into LayerMap as before
        let desktop_surface = desktop::LayerSurface::new(surface, namespace);

        let mut map = layer_map_for_output(&resolved_output);
        if let Err(e) = map.map_layer(&desktop_surface) {
            tracing::warn!("Failed to map layer surface: {e}");
        }
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        tracing::info!("Layer surface destroyed");

        // Unmap immediately instead of leaving it to post_render's cleanup: a
        // client that takes a fresh role on the same wl_surface before the
        // next frame would otherwise get a second map entry behind the dead
        // one, and since lookups match by wl_surface in map order, its
        // initial configure would be sent on the destroyed proxy.
        let mut unmapped_from = None;
        for output in self.space.outputs() {
            let mut map = layer_map_for_output(output);
            // By role, not by `LayerSurface` equality — that compares the
            // wl_surface alone, which is what put two entries here to begin with.
            let mapped = map
                .layers()
                .find(|l| l.layer_surface().shell_surface() == surface.shell_surface())
                .cloned();
            if let Some(layer) = mapped {
                map.unmap_layer(&layer);
                unmapped_from = Some(output.clone());
                break;
            }
        }

        // Unmapping re-arranges the surviving layers and gives back the
        // exclusive zone straight away, so the output owes a frame for it.
        if let Some(output) = unmapped_from {
            self.redraws_needed.insert(output);
        }

        // Drop any chrome cache entries this layer accumulated. No-op for
        // screen-anchored layers — they never enter these caches — and for
        // canvas layers without chrome opted in via window rule.
        let surface_id = crate::decorations::DecorationKey::Surface(surface.wl_surface().id());
        self.render.border_cache.remove(&surface_id);
        self.render.shadow_cache.remove(&surface_id);

        // The surface may outlive its role, and the enter record dies with the
        // role, so leave every output while the layer is still known.
        if let Some(cl) = self
            .canvas_layers
            .iter()
            .find(|cl| cl.surface.wl_surface() == surface.wl_surface())
        {
            crate::state::send_layer_output_leaves(&cl.surface, self.space.outputs());
        }

        // Remove from canvas layers if it was one
        self.canvas_layers
            .retain(|cl| cl.surface.wl_surface() != surface.wl_surface());

        // Mark this surface so our early pre-commit hook can neutralise the
        // orphaned commits before smithay's layer-shell validation runs. We
        // can't fix the cached state here directly because smithay resets it to
        // defaults AFTER this callback.
        with_states(surface.wl_surface(), |states| {
            states
                .data_map
                .insert_if_missing_threadsafe(|| LayerDestroyedMarker(AtomicBool::new(false)));
            states
                .data_map
                .get::<LayerDestroyedMarker>()
                .unwrap()
                .0
                .store(true, Ordering::Relaxed);
        });

        // Drop on-demand tracking if it pointed at this surface, then recompute
        // focus — it falls back to the next layer or the focused window.
        if self.on_demand_layer.as_ref() == Some(surface.wl_surface()) {
            self.on_demand_layer = None;
        }
        self.update_keyboard_focus(SERIAL_COUNTER.next_serial());
    }

    fn new_popup(&mut self, _parent: LayerSurface, popup: PopupSurface) {
        // No track_popup here: the xdg new_popup handler already queued this
        // popup (parentless at that point) into the manager's unmapped list,
        // and its first commit maps it — with the parent this request just
        // set. Tracking again would double-register it in the popup tree and
        // every layer popup would render twice.
        let popup = PopupKind::Xdg(popup);
        self.unconstrain_popup(&popup);
    }
}
