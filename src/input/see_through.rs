//! Where a layer surface with `click_through = "transparent"` draws nothing, so
//! that the input there belongs to what is behind it.

use std::cell::Cell;

use smithay::backend::renderer::utils::{
    RendererSurfaceState, RendererSurfaceStateUserData, SurfaceView,
};
use smithay::desktop::LayerSurface;
use smithay::reexports::wayland_server::protocol::wl_shm::Format;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::{TraversalAction, with_surface_tree_downward};
use smithay::wayland::shm::with_buffer_contents;
use smithay::wayland::single_pixel_buffer::get_single_pixel_buffer;

/// How far beside something drawn a point still belongs to it, in logical px:
/// the strokes of a digit have gaps between them.
const REACH: f64 = 8.0;

/// The most pixels read for one answer: a client can show a picture of any size
/// in a few px. At buffer scale 6 the reach has 9409.
const MAX_READ: i64 = 10_000;

#[derive(Default)]
struct Asked {
    last: Cell<Option<(Point<f64, Logical>, bool)>>,
    logged: Cell<bool>,
}

/// Whether `layer` draws nothing around `point`, measured from its corner. One
/// whose pixels can't be read is solid.
///
/// The answer stands until the point moves: the pick runs at every turn of the
/// loop, and an animated panel would give the focus back and forth.
pub(super) fn is_see_through(layer: &LayerSurface, point: Point<f64, Logical>) -> bool {
    let asked = layer.user_data().get_or_insert(Asked::default);
    if let Some((at, answer)) = asked.last.get() {
        // While the view moves, the place of a resting pointer is worked out
        // anew from the canvas, and rounded.
        let moved = point - at;
        if moved.x.abs().max(moved.y.abs()) < 0.5 {
            return answer;
        }
    }
    let clear = is_clear(layer.wl_surface(), point);
    if clear.is_none() && !asked.logged.replace(true) {
        tracing::warn!(
            "click_through has no effect on the layer surface {:?}: its pixels can't be read",
            layer.namespace()
        );
    }
    let answer = clear == Some(true);
    asked.last.set(Some((point, answer)));
    answer
}

/// Whether nothing in the surface tree of `root` is drawn within [`REACH`] of
/// `point`; `None` if a surface there can't be read, or there is too much to read.
fn is_clear(root: &WlSurface, point: Point<f64, Logical>) -> Option<bool> {
    let reach = Point::from((REACH, REACH));
    let around = Rectangle::from_extremities(point - reach, point + reach);
    let clear = Cell::new(Some(true));
    let left = Cell::new(MAX_READ);
    with_surface_tree_downward(
        root,
        Point::<i32, Logical>::default(),
        |_, states, &parent| {
            let data = states.data_map.get::<RendererSurfaceStateUserData>();
            match data.and_then(|data| data.lock().unwrap().view()) {
                Some(view) => TraversalAction::DoChildren(parent + view.offset),
                None => TraversalAction::SkipChildren,
            }
        },
        |_, states, &parent| {
            // A child below its parent comes after it, with no chance to stop
            // the walk in between.
            if clear.get() != Some(true) {
                return;
            }
            let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                return;
            };
            let state = data.lock().unwrap();
            if let Some(view) = state.view() {
                let mut part = around;
                part.loc -= (parent + view.offset).to_f64();
                clear.set(is_part_clear(&state, view, part, &left));
            }
        },
        |_, _, _| true,
    );
    clear.get()
}

/// Whether every pixel of a surface in `part` has the alpha 0; `None` if they
/// can't be read, or are more than are `left` to read.
fn is_part_clear(
    state: &RendererSurfaceState,
    view: SurfaceView,
    part: Rectangle<f64, Logical>,
    left: &Cell<i64>,
) -> Option<bool> {
    let shown = view.dst.to_f64();
    let Some(part) = part.intersection(Rectangle::from_size(shown)) else {
        return Some(true);
    };
    let buffer = state.buffer()?;
    if let Ok(pixel) = get_single_pixel_buffer(buffer) {
        return Some(pixel.a == 0);
    }
    let scale = f64::from(state.buffer_scale());
    let turn = state.buffer_transform();
    // As the renderer does it: `to_buffer` places the crop, and inside the crop
    // the picture is turned the other way.
    let crop = view
        .src
        .to_buffer(scale, turn, &state.buffer_size()?.to_f64());
    let mut part = part
        .upscale((view.src.size.w / shown.w, view.src.size.h / shown.h))
        .to_buffer(scale, turn.invert(), &view.src.size);
    part.loc += crop.loc;
    let part = part.to_i32_up::<i32>();
    // A client that shrinks the memory meanwhile makes this an error, and is
    // killed for it.
    with_buffer_contents(buffer, |pool, len, data| {
        if !matches!(data.format, Format::Argb8888 | Format::Abgr8888) {
            return None;
        }
        let size = Size::from((data.width, data.height));
        let Some(part) = part.intersection(Rectangle::from_size(size)) else {
            return Some(true);
        };
        left.set(left.get() - i64::from(part.size.w) * i64::from(part.size.h));
        if left.get() < 0 {
            return None;
        }
        for y in part.loc.y..part.loc.y + part.size.h {
            for x in part.loc.x..part.loc.x + part.size.w {
                let alpha =
                    data.offset as usize + y as usize * data.stride as usize + x as usize * 4 + 3;
                if alpha >= len {
                    return None;
                }
                // SAFETY: inside the pool, which stays mapped for this closure.
                // Volatile, as the client can write to it meanwhile.
                if unsafe { pool.add(alpha).read_volatile() } != 0 {
                    return Some(false);
                }
            }
        }
        Some(true)
    })
    .ok()?
}
