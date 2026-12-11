//! Output membership of windows and canvas layers: sends clients
//! `wl_surface.enter`/`leave` for the outputs that show each one, and the
//! `wp_fractional_scale_v1` scale of the output that shows most of it.
//! Replaces the membership half of `Space::refresh`, driven from `post_render`
//! and the idle turn via [`DriftWm::refresh_window_outputs`].
//!
//! Where it differs from `Space`'s geometric-overlap default: an output is
//! judged by the canvas its view shows (its camera, and its logical size over
//! its zoom), not by its logical size alone; "most" is counted in screen
//! pixels; a fullscreen or pinned window belongs only to its single home
//! output, and a pinned one is judged by its screen rect, as it is drawn; and
//! virtual placeholder outputs (dead `wl_output` global) are never entered.
//!
//! A canvas layer is judged like a canvas window once it is mapped and has a
//! position. Screen-anchored layers belong to their layer map's output and
//! are not judged here.

use std::cell::RefCell;
use std::collections::HashMap;

use smithay::desktop::space::SpaceElement;
use smithay::desktop::utils::output_update;
use smithay::desktop::{LayerSurface, PopupManager, Window};
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::fractional_scale::with_fractional_scale;

use driftwm::canvas::rel_i32;

use super::{DriftWm, layer_is_mapped, output_state};

/// Which outputs a window bbox belongs to: geometric overlap, restricted to a
/// single allowed output when the window is bound to one (fullscreen home /
/// pin target). Overlap rects are returned relative to the bbox origin.
fn desired_memberships(
    bbox: Rectangle<f64, Logical>,
    outputs: &[(String, Rectangle<f64, Logical>)],
    allowed: Option<&str>,
) -> Vec<(usize, Rectangle<i32, Logical>)> {
    outputs
        .iter()
        .enumerate()
        .filter(|(_, (name, _))| allowed.is_none_or(|a| a == name.as_str()))
        .filter_map(|(i, (_, geo))| {
            geo.intersection(bbox).map(|overlap| {
                let loc = overlap.loc - bbox.loc;
                let loc = Point::from((rel_i32(loc.x), rel_i32(loc.y)));
                (i, Rectangle::new(loc, overlap.size.to_i32_round()))
            })
        })
        .collect()
}

/// Per-window mirror of the overlap map smithay's `Space` keeps privately: it
/// records which outputs the window is currently entered on so a refresh only
/// re-sends enter/leave on an actual change. Distinct from the `Window`'s own
/// `WindowOutputUserData` (which holds the surface-level enter state).
#[derive(Default)]
struct WindowOutputs(RefCell<HashMap<Output, Rectangle<i32, Logical>>>);

/// The outputs a canvas layer is entered on, so a refresh walks its surface
/// tree only for the outputs that show it and the ones that just stopped.
/// `Output::enter` already makes a repeat silent; this saves the walk.
struct LayerOutputs(RefCell<Vec<Output>>);

impl DriftWm {
    /// Update the output membership of every window and canvas layer, sending
    /// `wl_surface.enter`/`leave` as it changes.
    pub fn refresh_window_outputs(&self) {
        let candidates: Vec<(Output, f64)> = self
            .space
            .outputs()
            .filter(|o| !self.disconnected_outputs.contains(&o.name()))
            .map(|o| (o.clone(), output_state(o).synced_zoom))
            .collect();
        // Per output, the canvas rect its view shows (its logical size only at
        // zoom 1) and its screen rect, where pins are drawn.
        let (views, screens): (Vec<_>, Vec<_>) = candidates
            .iter()
            .map(|(o, zoom)| {
                let camera = output_state(o).synced_camera.to_f64();
                let size = self.space.output_geometry(o).map(|g| g.size.to_f64());
                let view = size.map(|s| Rectangle::new(camera, s / *zoom));
                let screen = size.map(Rectangle::from_size);
                (
                    (o.name(), view.unwrap_or_default()),
                    (o.name(), screen.unwrap_or_default()),
                )
            })
            .unzip();

        // Suspended elements have no surface to enter/leave — clients only.
        let windows: Vec<Window> = self
            .stage
            .windows()
            .filter_map(|w| w.client())
            .cloned()
            .collect();
        for window in &windows {
            let Some(pos) = self.stage.position_of(window) else {
                continue;
            };
            // bbox_with_popups (not bbox): popup overhang past the toplevel must
            // still keep the window entered, matching Space's semantics.
            let mut bbox = window.bbox_with_popups().to_f64();

            // A pin is drawn at its screen site at zoom 1 whatever the view's
            // zoom, so it is judged on screen: through the canvas, a zoomed
            // view would cut its overlap short and leave the subsurfaces and
            // popups past the cut. A window is never both fullscreen and
            // pinned (stage invariant).
            let pin = self.stage.pin_of(window);
            let (outputs, allowed) = match pin {
                Some(site) => {
                    bbox.loc += site.screen_pos.to_f64() - window.geometry().loc.to_f64();
                    (&screens, Some(site.output.as_str()))
                }
                None => {
                    bbox.loc += (pos - window.geometry().loc).to_f64();
                    (&views, self.stage.fullscreen_output_of(window))
                }
            };

            // Each overlap with the zoom it is drawn at.
            let desired: Vec<(Output, Rectangle<i32, Logical>, f64)> =
                desired_memberships(bbox, outputs, allowed)
                    .into_iter()
                    .map(|(i, overlap)| {
                        let (output, zoom) = &candidates[i];
                        let zoom = if pin.is_some() { 1.0 } else { *zoom };
                        (output.clone(), overlap, zoom)
                    })
                    .collect();

            let tracker = window.user_data().get_or_insert(WindowOutputs::default);
            let mut map = tracker.0.borrow_mut();
            for (output, overlap, _) in &desired {
                if map.insert(output.clone(), *overlap) != Some(*overlap) {
                    SpaceElement::output_enter(window, output, *overlap);
                }
            }
            // A single retain covers every leave: window moved off an output,
            // fullscreen/pin restriction, output unplugged, or output became a
            // placeholder. A leave after teardown's `leave_all` is a no-op.
            map.retain(|output, _| {
                let keep = desired.iter().any(|(o, ..)| o == output);
                if !keep {
                    SpaceElement::output_leave(window, output);
                }
                keep
            });
            drop(map);

            send_preferred_scale(window, &desired);

            SpaceElement::refresh(window);
        }

        for cl in &self.canvas_layers {
            // Until its first sized commit places it, the layer keeps the enter
            // its creation sent and the commit path tells it its scale. Hidden,
            // it keeps what it has: `output_update` would leave every surface
            // that has no buffer.
            let Some(pos) = cl.position else {
                continue;
            };
            if !layer_is_mapped(&cl.surface) {
                continue;
            }
            // Surfaces only: a rule's border or shadow is no surface, so it is
            // neither entered nor weighed for the scale.
            let local = cl.surface.bbox_with_popups();
            let mut bbox = local.to_f64();
            bbox.loc += pos.to_f64();
            let desired: Vec<(Output, Rectangle<i32, Logical>, f64)> =
                desired_memberships(bbox, &views, None)
                    .into_iter()
                    .map(|(i, mut overlap)| {
                        // From the bbox origin to the root surface's, which is
                        // where `output_update` measures from.
                        overlap.loc += local.loc;
                        let (output, zoom) = &candidates[i];
                        (output.clone(), overlap, *zoom)
                    })
                    .collect();

            // Seeded with the creation-time enter, so it is left like any other.
            let tracker = cl
                .surface
                .user_data()
                .get_or_insert(|| LayerOutputs(RefCell::new(vec![cl.output.clone()])));
            let mut entered = tracker.0.borrow_mut();
            for (output, overlap, _) in &desired {
                layer_output_update(&cl.surface, output, Some(*overlap));
            }
            // A leave after teardown's `leave_all` is a no-op.
            for output in entered.iter() {
                if !desired.iter().any(|(o, ..)| o == output) {
                    layer_output_update(&cl.surface, output, None);
                }
            }
            *entered = desired.iter().map(|(o, ..)| o.clone()).collect();
            drop(entered);

            if let Some(output) = preferred_output(&desired) {
                crate::handlers::layer_shell::send_layer_preferred_scale(&cl.surface, output);
            }
        }

        // Prune dead surfaces from every registry output's enter tracking,
        // including placeholders (which windows never enter but layer surfaces
        // still can).
        for o in self.space.outputs() {
            o.cleanup();
        }
    }
}

/// The output whose scale a window or canvas layer is told: the one that shows
/// most of it, counted in screen pixels (each overlap times the square of the
/// zoom it is drawn at). Counted on the canvas, an output zoomed out to an
/// overview, which shows every window whole as a thumbnail, would win the
/// window from the output showing most of it at full size.
///
/// Neither is bound to one viewport — it can straddle several outputs at once,
/// and panning carries it between them with no client-visible event — so
/// membership, which already runs after every frame, is the only place the
/// scale can follow from. Equal weight resolves to the sharper output, so a
/// window split exactly down the middle is never the one that gets stretched.
/// `None` when it is panned entirely off every output: it keeps the last scale
/// it was given rather than be told one for an output that does not show it.
fn preferred_output(desired: &[(Output, Rectangle<i32, Logical>, f64)]) -> Option<&Output> {
    let weight = |r: &Rectangle<i32, Logical>, zoom: f64| {
        (i64::from(r.size.w) * i64::from(r.size.h)) as f64 * zoom * zoom
    };
    desired
        .iter()
        .max_by(|(a_out, a, a_zoom), (b_out, b, b_zoom)| {
            weight(a, *a_zoom)
                .total_cmp(&weight(b, *b_zoom))
                .then_with(|| {
                    a_out
                        .current_scale()
                        .fractional_scale()
                        .total_cmp(&b_out.current_scale().fractional_scale())
                })
        })
        .map(|(output, ..)| output)
}

/// Tell the client to render this window at the scale of its
/// [`preferred_output`]. `set_preferred_scale` swallows repeats, so this stays
/// inert until the window really changes output.
fn send_preferred_scale(window: &Window, desired: &[(Output, Rectangle<i32, Logical>, f64)]) {
    let Some(output) = preferred_output(desired) else {
        return;
    };

    let scale = output.current_scale().fractional_scale();
    window.with_surfaces(|_surface, states| {
        with_fractional_scale(states, |fractional| {
            fractional.set_preferred_scale(scale);
        });
    });
}

/// `output_update` for a canvas layer's surface tree and for each of its popups,
/// with `overlap` measured from the layer's root surface; `None` leaves them all.
fn layer_output_update(
    layer: &LayerSurface,
    output: &Output,
    overlap: Option<Rectangle<i32, Logical>>,
) {
    let root = layer.wl_surface();
    output_update(output, overlap, root);
    for (popup, location) in PopupManager::popups_for_surface(root) {
        // Where `bbox_with_popups` puts the popup's own surface origin.
        let origin = location - popup.geometry().loc;
        let overlap = overlap.map(|o| Rectangle::new(o.loc - origin, o.size));
        output_update(output, overlap, popup.wl_surface());
    }
}

/// Leave every output for a canvas layer's surface tree and popups, for a role
/// destroyed under a surface that lives on: the list of outputs it was entered
/// on dies with the role. `Output::leave` is a no-op where nothing was entered.
/// A dead surface (the client is gone) is skipped: its tree can no longer be
/// walked, and the client has nothing left to tell.
pub(crate) fn send_layer_output_leaves<'a>(
    layer: &LayerSurface,
    outputs: impl IntoIterator<Item = &'a Output>,
) {
    if !layer.wl_surface().is_alive() {
        return;
    }
    for output in outputs {
        layer_output_update(layer, output, None);
    }
}

/// Send `output_leave` for every output the window is tracked on and clear the
/// tracker — the `Space::unmap_elem` contract, replicated for window unmap.
pub(crate) fn send_output_leaves(window: &Window) {
    let Some(tracker) = window.user_data().get::<WindowOutputs>() else {
        return;
    };
    let outputs: Vec<Output> = tracker.0.borrow_mut().drain().map(|(o, _)| o).collect();
    for output in outputs {
        SpaceElement::output_leave(window, &output);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::utils::{Point, Size};

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new(Point::from((x, y)), Size::from((w, h)))
    }

    #[test]
    fn window_spanning_two_outputs_enters_both() {
        let outputs = vec![
            ("A".to_string(), rect(0, 0, 100, 100).to_f64()),
            ("B".to_string(), rect(100, 0, 100, 100).to_f64()),
        ];
        // Spans x 50..150, y 10..60 — straddles the A|B seam at x=100.
        let bbox = rect(50, 10, 100, 50).to_f64();
        let desired = desired_memberships(bbox, &outputs, None);
        assert_eq!(
            desired,
            vec![(0, rect(0, 0, 50, 50)), (1, rect(50, 0, 50, 50))]
        );
    }

    #[test]
    fn allowed_output_excludes_foreign_overlap() {
        let outputs = vec![
            ("A".to_string(), rect(0, 0, 100, 100).to_f64()),
            ("B".to_string(), rect(100, 0, 100, 100).to_f64()),
        ];
        let bbox = rect(50, 10, 100, 50).to_f64();
        let desired = desired_memberships(bbox, &outputs, Some("A"));
        assert_eq!(desired, vec![(0, rect(0, 0, 50, 50))]);
    }

    #[test]
    fn allowed_output_without_overlap_is_empty() {
        let outputs = vec![
            ("A".to_string(), rect(0, 0, 100, 100).to_f64()),
            ("B".to_string(), rect(100, 0, 100, 100).to_f64()),
        ];
        // Window sits entirely over B, but only A is allowed.
        let bbox = rect(120, 0, 50, 50).to_f64();
        assert!(desired_memberships(bbox, &outputs, Some("A")).is_empty());
    }

    #[test]
    fn zero_sized_output_is_excluded() {
        let outputs = vec![("A".to_string(), rect(0, 0, 0, 0).to_f64())];
        let bbox = rect(0, 0, 50, 50).to_f64();
        assert!(desired_memberships(bbox, &outputs, None).is_empty());
    }
}
