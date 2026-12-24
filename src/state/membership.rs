//! Output membership of windows and canvas layers: sends clients
//! `wl_surface.enter`/`leave` for the outputs that show each one, and the
//! `wp_fractional_scale_v1` scale of the output that shows most of it, larger
//! while that output's zoom rests above 100%. Each popup's scale is picked on
//! its own rect.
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

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use smithay::desktop::space::SpaceElement;
use smithay::desktop::utils::{bbox_from_surface_tree, with_surfaces_surface_tree};
use smithay::desktop::{LayerSurface, PopupKind, PopupManager, Window};
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::compositor::{SurfaceData, with_states};
use smithay::wayland::fractional_scale::with_fractional_scale;
use smithay::wayland::seat::WaylandFocus;

use driftwm::canvas::rel_i32;
use driftwm::sharp_zoom::{fit_texture, sharp_scale, wanted_scale};

use super::{ClientState, DriftWm, layer_is_mapped, output_state};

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

/// The outputs a window is entered on, so a pass leaves those that stop
/// showing it.
#[derive(Default)]
struct WindowOutputs(RefCell<HashSet<Output>>);

/// The outputs a canvas layer is entered on, so a refresh walks its surface
/// tree only for outputs that show it or just stopped. Saves the walk;
/// `Output::enter` already makes a repeat silent.
struct LayerOutputs(RefCell<Vec<Output>>);

impl DriftWm {
    /// Update the output membership of every window and canvas layer, sending
    /// `wl_surface.enter`/`leave` as it changes.
    pub fn refresh_window_outputs(&self) {
        // The placeholder of the last output unplugged counts here: with every
        // monitor off, windows keep the sharp scale its view lent them.
        let mut any_sharp = false;
        let candidates: Vec<Candidate> = self
            .space
            .outputs()
            .filter_map(|o| {
                let os = output_state(o);
                any_sharp |= os.sharp_rest.factor() > 1.0;
                (!self.disconnected_outputs.contains(&o.name())).then(|| Candidate {
                    output: o.clone(),
                    camera: os.synced_camera.to_f64(),
                    zoom: os.synced_zoom,
                    factor: os.sharp_rest.factor(),
                    moving: os.sharp_moving(),
                })
            })
            .collect();
        // Per output, the canvas rect its view shows (its logical size only at
        // zoom 1) and its screen rect, where pins are drawn.
        let (views, screens): (Vec<_>, Vec<_>) = candidates
            .iter()
            .map(|c| {
                let size = self
                    .space
                    .output_geometry(&c.output)
                    .map(|g| g.size.to_f64());
                let view = size.map(|s| Rectangle::new(c.camera, s / c.zoom));
                let screen = size.map(Rectangle::from_size);
                (
                    (c.output.name(), view.unwrap_or_default()),
                    (c.output.name(), screen.unwrap_or_default()),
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
            let local = window.bbox_with_popups();
            let mut bbox = local.to_f64();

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

            // Drawn at zoom 1 on their one output: told its scale alone.
            let plain_only = allowed.is_some();
            let shown = |bbox| -> Vec<Shown> {
                desired_memberships(bbox, outputs, allowed)
                    .into_iter()
                    .map(|(i, overlap)| {
                        let candidate = &candidates[i];
                        let zoom = if pin.is_some() { 1.0 } else { candidate.zoom };
                        (candidate, overlap, zoom)
                    })
                    .collect()
            };
            let desired = shown(bbox);
            // The scale is weighed on the window's own tree: an open menu
            // reaching onto another output must not hand the window to it.
            #[allow(clippy::disallowed_methods)] // the popup-less box is the point here
            let own = Window::bbox(window);
            let weighed = (own != local).then(|| {
                let mut own = own.to_f64();
                own.loc += bbox.loc - local.loc.to_f64();
                shown(own)
            });

            let root = window.wl_surface();
            let geometry_loc = window.geometry().loc;
            let tracker = window.user_data().get_or_insert(WindowOutputs::default);
            let mut entered = tracker.0.borrow_mut();
            for (candidate, overlap, _) in &desired {
                entered.insert(candidate.output.clone());
                // Walked every pass: a popup can open inside an overlap that
                // stays the same. Not smithay's `output_enter`, which measures
                // each popup from the root surface moved by its position alone
                // and misses one that opens above or left of the window.
                if let Some(root) = root.as_deref() {
                    // From the bbox origin to the root surface's.
                    let overlap = Rectangle::new(overlap.loc + local.loc, overlap.size);
                    tree_output_update(root, geometry_loc, &candidate.output, Some(overlap));
                }
            }
            // A single retain covers every leave: window moved off an output,
            // fullscreen/pin restriction, output unplugged, or output became a
            // placeholder. A leave after teardown's `leave_all` is a no-op.
            entered.retain(|output| {
                let keep = desired.iter().any(|(c, ..)| c.output == *output);
                if !keep {
                    output_leave(window, output);
                }
                keep
            });
            drop(entered);

            let told = scale_to_tell(
                window.user_data(),
                root.as_deref(),
                weighed.as_deref().unwrap_or(&desired),
                plain_only,
                self.texture_limit,
                any_sharp,
            );
            if let Some(root) = root.as_deref() {
                if let Some(scale) = told {
                    // The root's tree alone, not `Window::with_surfaces`: each
                    // popup is told its own.
                    with_surfaces_surface_tree(root, |_, states| tell_scale(states, scale));
                }
                let anchor = pin.map_or(pos.to_f64(), |site| site.screen_pos.to_f64());
                tell_popup_scales(
                    root,
                    anchor,
                    shown,
                    plain_only,
                    told,
                    held_sharp(window.user_data()),
                    self.texture_limit,
                    any_sharp,
                );
            }
        }

        for cl in &self.canvas_layers {
            // Until its first sized commit places it, the layer keeps the enter
            // its creation sent and the commit path tells it its scale. Hidden,
            // it keeps the outputs it entered: `output_update` would leave
            // every surface that has no buffer. Its scale is judged as that of
            // a layer no output shows: a sharp one stays while any output
            // lends a factor and goes plain with the last, so the layer never
            // reappears drawn at a scale no view asks for.
            let Some(pos) = cl.position else {
                continue;
            };
            let root = cl.surface.wl_surface();
            if !layer_is_mapped(&cl.surface) {
                let told = scale_to_tell(
                    cl.surface.user_data(),
                    Some(root),
                    &[],
                    false,
                    self.texture_limit,
                    any_sharp,
                );
                if let Some(scale) = told {
                    with_surfaces_surface_tree(root, |_, states| tell_scale(states, scale));
                }
                tell_popup_scales(
                    root,
                    pos.to_f64(),
                    |_| Vec::new(),
                    false,
                    told,
                    held_sharp(cl.surface.user_data()),
                    self.texture_limit,
                    any_sharp,
                );
                continue;
            }
            // Surfaces only: a rule's border or shadow is no surface, so it is
            // neither entered nor weighed for the scale.
            let local = cl.surface.bbox_with_popups();
            let mut bbox = local.to_f64();
            bbox.loc += pos.to_f64();
            let desired: Vec<Shown> = desired_memberships(bbox, &views, None)
                .into_iter()
                .map(|(i, mut overlap)| {
                    // From the bbox origin to the root surface's, which is
                    // where `output_update` measures from.
                    overlap.loc += local.loc;
                    let candidate = &candidates[i];
                    (candidate, overlap, candidate.zoom)
                })
                .collect();

            // Seeded with the creation-time enter, so it is left like any other.
            let tracker = cl
                .surface
                .user_data()
                .get_or_insert(|| LayerOutputs(RefCell::new(vec![cl.output.clone()])));
            let mut entered = tracker.0.borrow_mut();
            for (candidate, overlap, _) in &desired {
                tree_output_update(root, Point::from((0, 0)), &candidate.output, Some(*overlap));
            }
            for output in entered.iter() {
                if !desired.iter().any(|(c, ..)| c.output == *output) {
                    tree_output_update(root, Point::from((0, 0)), output, None);
                }
            }
            *entered = desired.iter().map(|(c, ..)| c.output.clone()).collect();
            drop(entered);

            let shown = |rect| -> Vec<Shown> {
                desired_memberships(rect, &views, None)
                    .into_iter()
                    .map(|(i, overlap)| (&candidates[i], overlap, candidates[i].zoom))
                    .collect()
            };
            // Weighed on its own tree, as a window's scale is.
            let own = cl.surface.bbox();
            let weighed = (own != local).then(|| {
                let mut own = own.to_f64();
                own.loc += pos.to_f64();
                shown(own)
            });
            let told = scale_to_tell(
                cl.surface.user_data(),
                Some(root),
                weighed.as_deref().unwrap_or(&desired),
                false,
                self.texture_limit,
                any_sharp,
            );
            if let Some(scale) = told {
                with_surfaces_surface_tree(root, |_, states| tell_scale(states, scale));
            }
            tell_popup_scales(
                root,
                pos.to_f64(),
                shown,
                false,
                told,
                held_sharp(cl.surface.user_data()),
                self.texture_limit,
                any_sharp,
            );
        }

        // Prune dead surfaces from every registry output's enter tracking,
        // including placeholders (which windows never enter but layer surfaces
        // still can).
        for o in self.space.outputs() {
            o.cleanup();
        }
    }
}

/// One output as the pass judges by it, read under a single lock of its state.
struct Candidate {
    output: Output,
    /// The view's camera and zoom as last synced.
    camera: Point<f64, Logical>,
    zoom: f64,
    /// What the output's last zoom rest lends the scales it tells.
    factor: f64,
    /// Read live: on the frame a zoom starts, this pass runs before the
    /// settle has looked.
    moving: bool,
}

/// An output that shows a window or canvas layer, the overlap measured from a
/// window's bbox origin or a canvas layer's root surface, and the zoom it is
/// drawn at.
type Shown<'a> = (&'a Candidate, Rectangle<i32, Logical>, f64);

/// The sharp scale a window, canvas layer or popup holds, and the plain scale
/// of the output that told it, while it holds one: the hold keeps it, and off
/// every screen it is told that plain scale again once no output lends a
/// factor.
#[derive(Default)]
struct SharpHeld(Cell<Option<(f64, f64)>>);

/// A popup's [`SharpHeld`], in its surface's data: `None` until it is first
/// judged on its own rect, and again once its role is destroyed, since a
/// surface can be shown as a popup again.
#[derive(Default)]
struct PopupHeld(Cell<Option<Option<(f64, f64)>>>);

/// The sharp scale `window` holds, if any: its buffer was asked to be that
/// dense, so a close or resize bake of it may be as fine.
pub(crate) fn held_sharp_scale(window: &Window) -> Option<f64> {
    held_sharp(window.user_data()).map(|(scale, _)| scale)
}

fn held_sharp(user_data: &UserDataMap) -> Option<(f64, f64)> {
    user_data.get::<SharpHeld>()?.0.get()
}

fn plain_scale(candidate: &Candidate) -> f64 {
    candidate.output.current_scale().fractional_scale()
}

/// The output whose scale a window or canvas layer is told: the one that shows
/// most of it, counted in screen pixels (each overlap times the square of the
/// zoom it is drawn at). Counted on the canvas, an output zoomed out to an
/// overview would win a window from the output showing most of it at full size.
///
/// Neither is bound to one viewport — it can straddle several outputs at once,
/// and panning carries it between them with no client-visible event — so
/// membership, which already runs after every frame, is the only place the
/// scale can follow from. Equal weight resolves to the larger `scale`, so a
/// window split exactly down the middle is never the one that gets stretched.
/// `None` when it is panned entirely off every output.
fn preferred_output<'a>(
    desired: &[Shown<'a>],
    scale: impl Fn(&Candidate) -> f64,
) -> Option<&'a Candidate> {
    let weight = |r: &Rectangle<i32, Logical>, zoom: f64| {
        (i64::from(r.size.w) * i64::from(r.size.h)) as f64 * zoom * zoom
    };
    desired
        .iter()
        .max_by(|(a_out, a, a_zoom), (b_out, b, b_zoom)| {
            weight(a, *a_zoom)
                .total_cmp(&weight(b, *b_zoom))
                .then_with(|| scale(a_out).total_cmp(&scale(b_out)))
        })
        .map(|(candidate, ..)| *candidate)
}

/// The scale a window or canvas layer is to be told: that of its
/// [`preferred_output`], or, resting zoomed in, that output's sharp one
/// (`driftwm::sharp_zoom`), within `texture_limit`. `user_data` keeps what it
/// holds; `root` is its root surface. `plain_only`: a fullscreen or pinned
/// window, drawn at zoom 1. A window of the X bridge is told plain too
/// ([`from_x_bridge`]). `set_preferred_scale` swallows repeats, so telling it
/// stays inert until the scale really changes.
///
/// Off every screen it keeps the scale it has (`None`), unless `any_sharp` is
/// false (no output, placeholders included, lends a factor) and it still holds
/// a sharp one: then it is told the plain scale it had, rather than keep the
/// larger buffers and re-wrap in plain sight when it is next seen.
fn scale_to_tell(
    user_data: &UserDataMap,
    root: Option<&WlSurface>,
    desired: &[Shown],
    plain_only: bool,
    texture_limit: i32,
    any_sharp: bool,
) -> Option<f64> {
    let record = user_data.get_or_insert(SharpHeld::default);
    let (scale, held) = pick_scale(
        record.0.get(),
        root,
        desired,
        plain_only,
        texture_limit,
        any_sharp,
    );
    record.0.set(held);
    scale
}

/// [`scale_to_tell`] from the hold `held`, returning the hold after. Measures
/// `root`'s tree, so never called under its lock.
fn pick_scale(
    held: Option<(f64, f64)>,
    root: Option<&WlSurface>,
    desired: &[Shown],
    plain_only: bool,
    texture_limit: i32,
    any_sharp: bool,
) -> (Option<f64>, Option<(f64, f64)>) {
    let Some(candidate) = preferred_output(desired, |c| sharp_scale(plain_scale(c), c.factor))
    else {
        return match held {
            Some((_, plain)) if !any_sharp => (Some(plain), None),
            _ => (None, held),
        };
    };

    let plain = plain_scale(candidate);
    let wanted = if plain_only {
        plain
    } else {
        wanted_scale(
            plain,
            candidate.factor,
            candidate.moving,
            held.map(|(scale, _)| scale),
        )
    };
    let scale = if wanted > plain && !from_x_bridge(root) {
        fit_texture(wanted, plain, own_tree_side(root), texture_limit)
    } else {
        plain
    };
    (Some(scale), (scale > plain).then_some((scale, plain)))
}

/// Tell each popup of `root`, at any depth, the scale picked on its own rect,
/// as its window's is: `shown` and `plain_only` judge a rect as the window is
/// judged, `anchor` is where the popups are placed from (a window's geometry
/// origin, a canvas layer's root surface) on the canvas or, for a pin, on
/// screen. `told` and `held`: what the window is told this pass and holds.
///
/// One not yet judged starts from its window's hold: born while the view
/// moves, it keeps what the window holds until the view rests. A popup with no
/// rect ([`popup_rect`]), or of an X-bridge window, is told its window's
/// scale: the bridge sizes a menu by the scale its window is told.
#[allow(clippy::too_many_arguments)]
fn tell_popup_scales<'a>(
    root: &WlSurface,
    anchor: Point<f64, Logical>,
    shown: impl Fn(Rectangle<f64, Logical>) -> Vec<Shown<'a>>,
    plain_only: bool,
    told: Option<f64>,
    held: Option<(f64, f64)>,
    texture_limit: i32,
    any_sharp: bool,
) {
    for (popup, location) in PopupManager::popups_for_surface(root) {
        let surface = popup.wl_surface();
        let rect = if from_x_bridge(Some(surface)) {
            None
        } else {
            popup_rect(&popup, location)
        };
        let scale = match rect {
            None => told,
            Some(rect) => {
                let mut rect = rect.to_f64();
                rect.loc += anchor;
                // The hold is read and written under the surface's lock, which
                // `pick_scale` takes again to measure the tree.
                let own = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<PopupHeld>()
                        .and_then(|record| record.0.get())
                });
                let (scale, own) = pick_scale(
                    own.unwrap_or(held),
                    Some(surface),
                    &shown(rect),
                    plain_only,
                    texture_limit,
                    any_sharp,
                );
                if scale.is_some() {
                    with_states(surface, |states| {
                        let record = states.data_map.get_or_insert(PopupHeld::default);
                        record.0.set(Some(own));
                    });
                }
                scale
            }
        };
        if let Some(scale) = scale {
            with_surfaces_surface_tree(surface, |_, states| tell_scale(states, scale));
        }
    }
}

/// `popup`'s rect, from where its root places popups: its surface tree, or,
/// before its first buffer, the rect its last configure gave it, so that
/// buffer is already drawn at the right scale. `None` when neither has a size.
pub(crate) fn popup_rect(
    popup: &PopupKind,
    location: Point<i32, Logical>,
) -> Option<Rectangle<i32, Logical>> {
    let origin = location - popup.geometry().loc;
    let tree = bbox_from_surface_tree(popup.wl_surface(), origin);
    if !tree.size.is_empty() {
        return Some(tree);
    }
    let PopupKind::Xdg(xdg) = popup else {
        return None;
    };
    // `location` counts the committed offset of the popup itself, which the
    // configured rect replaces.
    let committed =
        xdg.with_committed_state(|state| state.map(|s| s.geometry.loc).unwrap_or_default());
    let configured = xdg.with_pending_state(|state| state.geometry);
    (!configured.size.is_empty())
        .then(|| Rectangle::new(location - committed + configured.loc, configured.size))
}

/// The longest side of the root's own surface tree: its subsurfaces and any
/// client shadow in, popups out, as in the weighing of the outputs: opening a
/// menu changes neither the output that decides the scale nor its bound.
fn own_tree_side(root: Option<&WlSurface>) -> i32 {
    root.map_or(0, |root| {
        let size = bbox_from_surface_tree(root, (0, 0)).size;
        size.w.max(size.h)
    })
}

/// Told more than its output's plain scale, the X bridge keeps an X window's
/// pixel size and divides its Wayland size by the scale, so the window would
/// shrink at every rest above 100%. Asked only where a sharp scale would be
/// told, and of popups: a client lookup.
pub(crate) fn from_x_bridge(root: Option<&WlSurface>) -> bool {
    root.and_then(|root| root.client()).is_some_and(|client| {
        client
            .get_data::<ClientState>()
            .is_some_and(|data| data.is_x_bridge)
    })
}

fn tell_scale(states: &SurfaceData, scale: f64) {
    with_fractional_scale(states, |fractional| {
        fractional.set_preferred_scale(scale);
    });
}

#[allow(clippy::disallowed_methods)] // this file is the one place that may
fn output_update(output: &Output, overlap: Option<Rectangle<i32, Logical>>, root: &WlSurface) {
    smithay::desktop::utils::output_update(output, overlap, root);
}

#[allow(clippy::disallowed_methods)] // this file is the one place that may
fn output_leave(window: &Window, output: &Output) {
    SpaceElement::output_leave(window, output);
}

/// `output_update` for the surface tree of `root` and for each of its popups,
/// with `overlap` measured from `root`'s origin; `None` leaves them all.
/// `geometry_loc` is where the popups are placed from, in `root`'s frame: a
/// window's geometry origin, a canvas layer's root surface origin.
fn tree_output_update(
    root: &WlSurface,
    geometry_loc: Point<i32, Logical>,
    output: &Output,
    overlap: Option<Rectangle<i32, Logical>>,
) {
    output_update(output, overlap, root);
    for (popup, location) in PopupManager::popups_for_surface(root) {
        // Where `bbox_with_popups` puts the popup's own surface origin.
        let origin = geometry_loc + location - popup.geometry().loc;
        let overlap = overlap.map(|o| Rectangle::new(o.loc - origin, o.size));
        output_update(output, overlap, popup.wl_surface());
    }
}

/// Enter `output` for a canvas layer that has no position yet.
///
/// `Output::enter` (vs raw `wl_surface.enter`) tells the client the output's
/// scale/transform and records the surface in enter tracking, so `leave_all` on
/// output teardown covers canvas layers.
#[allow(clippy::disallowed_methods)] // this file is the one place that may
pub(crate) fn enter_canvas_layer(layer: &LayerSurface, output: &Output) {
    output.enter(layer.wl_surface());
}

/// Leave every output for a canvas layer's surface tree and popups, for a role
/// destroyed under a surface that lives on: the enter record dies with the role.
/// A dead surface is skipped: its tree can no longer be walked.
pub(crate) fn send_layer_output_leaves<'a>(
    layer: &LayerSurface,
    outputs: impl IntoIterator<Item = &'a Output>,
) {
    if !layer.wl_surface().is_alive() {
        return;
    }
    for output in outputs {
        tree_output_update(layer.wl_surface(), Point::from((0, 0)), output, None);
    }
}

/// Leave every output for a popup's surface tree and forget its hold, for a
/// popup role destroyed under a surface that may live on: the pass walks only
/// live popups, and the surface shown as a popup again starts unjudged. A
/// dead surface is skipped.
pub(crate) fn end_popup_membership<'a>(
    surface: &WlSurface,
    outputs: impl IntoIterator<Item = &'a Output>,
) {
    if !surface.is_alive() {
        return;
    }
    for output in outputs {
        output_update(output, None, surface);
    }
    with_states(surface, |states| {
        if let Some(record) = states.data_map.get::<PopupHeld>() {
            record.0.set(None);
        }
    });
}

/// Send `output_leave` for every output the window is tracked on and clear the
/// tracker — the `Space::unmap_elem` contract, replicated for window unmap.
pub(crate) fn send_output_leaves(window: &Window) {
    let Some(tracker) = window.user_data().get::<WindowOutputs>() else {
        return;
    };
    let outputs: Vec<Output> = tracker.0.borrow_mut().drain().collect();
    for output in outputs {
        output_leave(window, &output);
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
