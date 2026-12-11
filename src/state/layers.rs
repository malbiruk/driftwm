//! Layer-surface ordering. The wlr-layer protocol defines no z-order within a
//! layer, so map order decides unless `layer_order` window rules rank surfaces
//! explicitly. Render, hit-testing, and focus scans all take the order from
//! here, so visual z, input z, and focus priority cannot disagree.
//!
//! Also home to [`CanvasLayer`] — a layer surface pinned to a canvas position
//! by rule instead of anchored through a LayerMap.

use std::sync::atomic::{AtomicBool, Ordering};

use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::shell::wlr_layer::Anchor;

use super::DriftWm;

/// Where `layer` is drawn, given `geo`, its map rect: the attached buffer's
/// size at the location arranged for its configured size. Until the client
/// acks a configure that changes that size, the old buffer would sit at the
/// new location (a bottom-anchored bar that grows would flash it at the top of
/// the grown rect), so it stays against the edges the surface is anchored to
/// instead, centred on an axis anchored to both edges or neither.
fn drawn_layer_rect(
    layer: &smithay::desktop::LayerSurface,
    geo: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let shell = layer.layer_surface();
    let configured = shell.with_pending_state(|state| state.size);
    let acked = shell.with_committed_state(|state| state.and_then(|s| s.size));
    let Some(configured) = configured.filter(|&size| Some(size) != acked) else {
        return geo;
    };
    let anchor = layer.cached_state().anchor;
    let dx = anchored_shift(
        configured.w - geo.size.w,
        anchor.contains(Anchor::LEFT),
        anchor.contains(Anchor::RIGHT),
    );
    let dy = anchored_shift(
        configured.h - geo.size.h,
        anchor.contains(Anchor::TOP),
        anchor.contains(Anchor::BOTTOM),
    );
    Rectangle::new(geo.loc + Point::from((dx, dy)), geo.size)
}

/// How far a buffer `slack` px short of its configured span moves along an
/// axis, by which of the axis's two edges the surface is anchored to.
fn anchored_shift(slack: i32, near: bool, far: bool) -> i32 {
    match (near, far) {
        (true, false) => 0,
        (false, true) => slack,
        _ => slack / 2,
    }
}

/// Whether `layer` has a buffer. smithay sets the committed `last_acked` on
/// every commit that leaves the surface with a buffer and clears it on every
/// commit that leaves it without one, so it tracks the buffer exactly.
pub(crate) fn layer_is_mapped(layer: &smithay::desktop::LayerSurface) -> bool {
    layer.cached_state().last_acked.is_some()
}

/// [`layer_is_mapped`] as [`layer_just_mapped`] saw it: smithay merges a commit
/// into the layer's state before the commit handler runs, and a hide resets the
/// role to look like one that never mapped.
#[derive(Default)]
struct LayerWasMapped {
    at_last_commit: AtomicBool,
    since_role_created: AtomicBool,
}

/// Whether the commit being handled mapped `layer`: its first buffer, or the
/// first after a hide. Each call records the state the next one compares
/// against and [`layer_counts_for_exclusive_focus`] reads, so it has to see every
/// commit of the layer. A child surface's commit leaves the layer's state alone and
/// never reads as a map.
pub(crate) fn layer_just_mapped(layer: &smithay::desktop::LayerSurface) -> bool {
    let mapped = layer_is_mapped(layer);
    let was_mapped = smithay::wayland::compositor::with_states(layer.wl_surface(), |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(LayerWasMapped::default);
        let record = states.data_map.get::<LayerWasMapped>().unwrap();
        record
            .since_role_created
            .fetch_or(mapped, Ordering::Relaxed);
        record.at_last_commit.swap(mapped, Ordering::Relaxed)
    });
    mapped && !was_mapped
}

/// Whether `layer` can hold the keyboard exclusively: it has a buffer, or its
/// role has never had one. A launcher takes the keyboard from its first commit,
/// before its first frame, while a layer hidden after mapping waits for its next
/// map; smithay leaves the two looking the same, so the record tells them apart.
pub(crate) fn layer_counts_for_exclusive_focus(layer: &smithay::desktop::LayerSurface) -> bool {
    layer_is_mapped(layer) || layer_never_mapped(layer)
}

fn layer_never_mapped(layer: &smithay::desktop::LayerSurface) -> bool {
    smithay::wayland::compositor::with_states(layer.wl_surface(), |states| {
        !states
            .data_map
            .get::<LayerWasMapped>()
            .is_some_and(|record| record.since_role_created.load(Ordering::Relaxed))
    })
}

/// Forget what earlier roles on `surface` mapped, so a new role counts as never
/// mapped even if the last one only hid.
pub(crate) fn reset_layer_map_record(surface: &WlSurface) {
    smithay::wayland::compositor::with_states(surface, |states| {
        if let Some(record) = states.data_map.get::<LayerWasMapped>() {
            record.at_last_commit.store(false, Ordering::Relaxed);
            record.since_role_created.store(false, Ordering::Relaxed);
        }
    });
}

/// Whether `surface`'s layer role has yet to be sent its initial configure. A
/// surface with no layer role, such as a layer's popup, owes none.
pub(crate) fn layer_owes_initial_configure(surface: &WlSurface) -> bool {
    smithay::wayland::compositor::with_states(surface, |states| {
        states
            .data_map
            .get::<smithay::wayland::shell::wlr_layer::LayerSurfaceData>()
            .is_some_and(|data| !data.lock().unwrap().initial_configure_sent)
    })
}

/// Whether `layer` has yet to make the initial commit a configure answers. Its
/// committed state is then smithay's default, zero size and no anchors, which
/// no client commit can produce (a zero size needs both anchors of its axis,
/// and smithay rejects the rest). That holds before a role's first commit,
/// after a role is destroyed and re-created, and after a commit that removes
/// the buffer, which smithay answers by resetting the role. No commit seen in
/// that state, the unmapping one or a child surface's, is owed a configure.
pub(crate) fn layer_awaits_initial_commit(layer: &smithay::desktop::LayerSurface) -> bool {
    let state = layer.cached_state();
    state.size.w == 0 && state.size.h == 0 && state.anchor.is_empty()
}

/// A layer surface pinned to a canvas position instead of being anchored
/// via LayerMap. Created when a layer's namespace matches a rule with `position`.
pub struct CanvasLayer {
    pub surface: smithay::desktop::LayerSurface,
    /// Rule position (Y-up, window-centered) — converted to canvas coords after first commit.
    pub rule_position: (i64, i64),
    /// Internal canvas position (Y-down, top-left). None until first commit reveals size.
    pub position: Option<driftwm::canvas::CanvasLoc>,
    pub namespace: String,
    /// The output it was created for, entered then unless it is a placeholder
    /// (no monitor attached), which is never entered. Until the layer has a
    /// position it is told this output's scale. Its logical size fills a
    /// dimension the client requests as 0.
    pub output: Output,
    /// Last size sent in a configure; a changed request re-configures.
    pub configured_size: Option<smithay::utils::Size<i32, Logical>>,
}

impl DriftWm {
    /// Layer-shell surfaces of `layer` on `output` with their mapped
    /// geometries, topmost first. The protocol has no z-order within a
    /// wlr-layer, so map order decides (newest on top) unless `layer_order`
    /// window rules rank surfaces explicitly (higher on top; ties keep map
    /// order). Render, hit-testing, and focus scans all use this, so visual
    /// z, input z, and focus priority can't disagree.
    pub fn layers_on_sorted(
        &self,
        output: &Output,
        layer: smithay::wayland::shell::wlr_layer::Layer,
    ) -> Vec<(
        smithay::desktop::LayerSurface,
        smithay::utils::Rectangle<i32, smithay::utils::Logical>,
    )> {
        let map = smithay::desktop::layer_map_for_output(output);
        // Rule resolution globs per surface; skip it when no rule ranks layers.
        let has_orders = self
            .config
            .window_rules
            .iter()
            .any(|r| r.layer_order.is_some());
        let mut surfaces: Vec<_> = map
            .layers_on(layer)
            .enumerate()
            .map(|(map_idx, s)| {
                let order = if has_orders {
                    self.config
                        .resolve_window_rules(s.namespace(), "")
                        .and_then(|r| r.layer_order)
                        .unwrap_or(0)
                } else {
                    0
                };
                (
                    order,
                    map_idx,
                    s.clone(),
                    drawn_layer_rect(s, map.layer_geometry(s).unwrap_or_default()),
                )
            })
            .collect();
        surfaces.sort_by_key(|&(order, map_idx, ..)| (order, map_idx));
        surfaces.reverse();
        surfaces
            .into_iter()
            .map(|(_, _, s, geo)| (s, geo))
            .collect()
    }

    /// The window rule applying to the canvas layer at `idx`. Rules resolve per
    /// *instance* — the count of same-namespace canvas layers ahead of this one
    /// in the Vec, the same `existing_count` `new_layer_surface` computed — so
    /// creation-time, render-time and inventory lookups all land on the same
    /// positioned rule.
    pub fn canvas_layer_applied_rule(
        &self,
        idx: usize,
    ) -> Option<driftwm::config::AppliedWindowRule> {
        let cl = self.canvas_layers.get(idx)?;
        let instance_idx = self.canvas_layers[..idx]
            .iter()
            .filter(|other| other.namespace == cl.namespace)
            .count();
        self.config
            .resolve_window_rules_for_layer_instance(&cl.namespace, "", instance_idx)
    }

    /// The chrome a canvas layer wears. A layer never gets a title bar and does
    /// not inherit `[decorations]`, so this is the per-rule opt-in border alone.
    pub fn canvas_layer_chrome(&self, idx: usize) -> driftwm::canvas::Chrome {
        driftwm::canvas::Chrome {
            bar: 0,
            border: self
                .canvas_layer_applied_rule(idx)
                .and_then(|r| r.border_width)
                .unwrap_or(0),
        }
    }

    /// Indices into `canvas_layers`, topmost first: higher `layer_order`
    /// rules stack above; ties keep the existing first-mapped-on-top order.
    /// Shared by canvas-layer rendering and hit-testing, like
    /// [`Self::layers_on_sorted`] for the screen-space layers. Rules resolve
    /// per instance (same prefix-count as the render path), so two positioned
    /// rules for the same namespace can order their instances independently.
    pub fn canvas_layer_indices_sorted(&self) -> Vec<usize> {
        if self.canvas_layers.len() < 2 {
            return (0..self.canvas_layers.len()).collect();
        }
        let has_orders = self
            .config
            .window_rules
            .iter()
            .any(|r| r.layer_order.is_some());
        let mut indices: Vec<(i32, usize)> = self
            .canvas_layers
            .iter()
            .enumerate()
            .map(|(idx, _)| {
                let order = if has_orders {
                    self.canvas_layer_applied_rule(idx)
                        .and_then(|r| r.layer_order)
                        .unwrap_or(0)
                } else {
                    0
                };
                (order, idx)
            })
            .collect();
        indices.sort_by_key(|&(order, idx)| (std::cmp::Reverse(order), idx));
        indices.into_iter().map(|(_, idx)| idx).collect()
    }

    /// The layer surface, canvas or screen-space, whose own `wl_surface` is
    /// `surface`; a subsurface or popup of a layer finds nothing.
    pub(crate) fn find_layer(&self, surface: &WlSurface) -> Option<smithay::desktop::LayerSurface> {
        if let Some(cl) = self
            .canvas_layers
            .iter()
            .find(|cl| cl.surface.wl_surface() == surface)
        {
            return Some(cl.surface.clone());
        }
        self.space.outputs().find_map(|output| {
            smithay::desktop::layer_map_for_output(output)
                .layers()
                .find(|l| l.wl_surface() == surface)
                .cloned()
        })
    }

    /// The keyboard interactivity `surface` asks for, `None` if it is no
    /// layer. An unmapped layer asks for no keyboard.
    pub(crate) fn layer_interactivity(
        &self,
        surface: &WlSurface,
    ) -> Option<smithay::wayland::shell::wlr_layer::KeyboardInteractivity> {
        let layer = self.find_layer(surface)?;
        Some(if layer_is_mapped(&layer) {
            layer.cached_state().keyboard_interactivity
        } else {
            smithay::wayland::shell::wlr_layer::KeyboardInteractivity::None
        })
    }

    /// Whether `surface` is a screen-space layer that a fullscreen window
    /// on its own output hides from the pointer: hit-testing there reaches
    /// no layer but `Overlay`.
    pub(crate) fn layer_hidden_by_fullscreen(&self, surface: &WlSurface) -> bool {
        self.space.outputs().any(|output| {
            self.is_output_fullscreen(output)
                && smithay::desktop::layer_map_for_output(output)
                    .layers()
                    .any(|l| {
                        l.wl_surface() == surface
                            && l.layer() != smithay::wayland::shell::wlr_layer::Layer::Overlay
                    })
        })
    }
}
