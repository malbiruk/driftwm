use smithay::backend::renderer::{
    element::{
        Kind, memory::MemoryRenderBufferRenderElement, surface::WaylandSurfaceRenderElement,
    },
    gles::GlesRenderer,
};
use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::IsAlive;
use smithay::utils::{Physical, Point, Scale};
use smithay::wayland::compositor::with_states;

use driftwm::canvas::{CanvasPos, REL_I32_BOUND, canvas_to_screen};

use super::elements::OutputRenderElements;

/// Build the cursor render element(s) for the current frame on `output`.
/// `camera` and `zoom` are from that output; both go unused while the session
/// is locked. `alpha` dims the pointer cursor only, not a touch drag's icon.
/// Returns `OutputRenderElements` — either xcursor memory buffers or client surface elements.
pub fn build_cursor_elements(
    state: &mut crate::state::DriftWm,
    renderer: &mut GlesRenderer,
    output: &Output,
    camera: Point<f64, smithay::utils::Logical>,
    zoom: f64,
    scale: f64,
    alpha: f32,
) -> Vec<OutputRenderElements> {
    let mut elements = build_pointer_elements(state, renderer, camera, zoom, scale, alpha);
    if let Some(pos) = state.touch_drag_icon_at(output, scale)
        && let Some(icon) = &state.dnd_icon
    {
        elements.extend(dnd_icon_elements(renderer, &icon.surface, pos, 1.0));
    }
    elements
}

impl crate::state::DriftWm {
    /// Where a touch drag's icon goes on `output` in physical pixels; `None`
    /// off the finger's output.
    pub(crate) fn touch_drag_icon_at(
        &self,
        output: &Output,
        scale: f64,
    ) -> Option<Point<i32, Physical>> {
        let icon = self.dnd_icon.as_ref().filter(|i| i.surface.alive())?;
        let (finger_output, screen) = self.touch_state.finger(icon.touch_slot?)?;
        if finger_output != output {
            return None;
        }
        let physical: Point<f64, Physical> = screen.to_physical_precise_round(scale);
        Some(
            (
                (physical.x + icon.offset.x as f64 * scale) as i32,
                (physical.y + icon.offset.y as f64 * scale) as i32,
            )
                .into(),
        )
    }

    /// The drag icon that follows the pointer: a pointer drag's only.
    pub(crate) fn pointer_drag_icon(&self) -> Option<&crate::state::DndIcon> {
        self.dnd_icon
            .as_ref()
            .filter(|icon| icon.touch_slot.is_none() && icon.surface.alive())
    }
}

/// The pointer cursor, and a pointer drag's icon at it.
fn build_pointer_elements(
    state: &mut crate::state::DriftWm,
    renderer: &mut GlesRenderer,
    camera: Point<f64, smithay::utils::Logical>,
    zoom: f64,
    scale: f64,
    alpha: f32,
) -> Vec<OutputRenderElements> {
    if alpha <= 0.0 {
        return vec![];
    }
    // Touch hides the pointer until the next real mouse/trackpad motion. This
    // gate also takes the pointer off the KMS hardware-cursor plane on udev,
    // which is fed from these same render elements; a touch drag's icon may
    // still be on it.
    if state.cursor.hidden_by_touch {
        return vec![];
    }
    let pointer = state.seat.get_pointer().unwrap();
    let pointer_pos = pointer.current_location();
    // For the length of a lock the stored location is already screen-space —
    // see `SessionLockHandler::lock`. Transforming it again would offset the
    // cursor by the camera and scale it by the zoom.
    let screen_pos = if state.session_lock.is_locked() {
        pointer_pos
    } else {
        canvas_to_screen(CanvasPos(pointer_pos), camera, zoom).0
    };
    let physical_pos: Point<f64, Physical> = screen_pos.to_physical_precise_round(scale);

    let status = state.cursor.cursor_status.clone();
    let mut result = match status {
        CursorImageStatus::Hidden => vec![],
        CursorImageStatus::Surface(ref surface) => {
            if !surface.alive() {
                state.cursor.cursor_status = CursorImageStatus::default_named();
                return build_xcursor_elements(
                    state,
                    renderer,
                    physical_pos,
                    "default",
                    scale,
                    alpha,
                );
            }
            let hotspot = with_states(surface, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .map(|d| d.lock().unwrap().hotspot)
                    .unwrap_or_default()
            });
            match element_loc(Point::from((
                physical_pos.x - hotspot.x as f64 * scale,
                physical_pos.y - hotspot.y as f64 * scale,
            ))) {
                Some(pos) => {
                    let elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                        smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
                            renderer,
                            surface,
                            pos,
                            Scale::from(1.0),
                            alpha,
                            Kind::Cursor,
                        );
                    elems
                        .into_iter()
                        .map(|e| OutputRenderElements::CursorSurface(e.into()))
                        .collect()
                }
                None => vec![],
            }
        }
        CursorImageStatus::Named(icon) => {
            build_xcursor_elements(state, renderer, physical_pos, icon.name(), scale, alpha)
        }
    };

    // Drag-and-drop icon. `offset` is the accumulated `wl_surface.attach` delta
    // in the icon's logical pixels — apply it before scale-conversion to physical.
    if let Some(icon) = state.pointer_drag_icon()
        && let Some(pos) = element_loc(Point::from((
            physical_pos.x + icon.offset.x as f64 * scale,
            physical_pos.y + icon.offset.y as f64 * scale,
        )))
    {
        result.extend(dnd_icon_elements(renderer, &icon.surface, pos, alpha));
    }

    result
}

/// Whether a cursor element at `p` can be handed to smithay. Past
/// [`REL_I32_BOUND`] the pointer is far off this output's view, on another
/// output, so it draws nothing here, and smithay's i32 sums with the element's
/// size would overflow.
fn placeable(p: Point<f64, Physical>) -> bool {
    p.x.abs() <= REL_I32_BOUND && p.y.abs() <= REL_I32_BOUND
}

/// `p` as the whole physical point smithay places a surface element at, if
/// [`placeable`].
fn element_loc(p: Point<f64, Physical>) -> Option<Point<i32, Physical>> {
    placeable(p).then(|| Point::from((p.x as i32, p.y as i32)))
}

fn dnd_icon_elements(
    renderer: &mut GlesRenderer,
    surface: &WlSurface,
    pos: Point<i32, Physical>,
    alpha: f32,
) -> Vec<OutputRenderElements> {
    let surface_elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
            renderer,
            surface,
            pos,
            Scale::from(1.0),
            alpha,
            Kind::Cursor,
        );
    surface_elems
        .into_iter()
        .map(|e| OutputRenderElements::CursorSurface(e.into()))
        .collect()
}

/// Build xcursor memory buffer elements for a named cursor icon.
fn build_xcursor_elements(
    state: &mut crate::state::DriftWm,
    renderer: &mut GlesRenderer,
    physical_pos: Point<f64, Physical>,
    name: &'static str,
    scale: f64,
    alpha: f32,
) -> Vec<OutputRenderElements> {
    let loaded = state.load_xcursor(name).is_some();
    if !loaded && state.load_xcursor("default").is_none() {
        return vec![];
    }
    let key = if loaded { name } else { "default" };
    let cursor_frames = state.cursor.cursor_buffers.get(key).unwrap();

    let frame_idx = if cursor_frames.total_duration_ms == 0 {
        0
    } else {
        let elapsed =
            state.start_time.elapsed().as_millis() as u32 % cursor_frames.total_duration_ms;
        let mut acc = 0u32;
        let mut idx = 0;
        for (i, &(_, _, delay)) in cursor_frames.frames.iter().enumerate() {
            acc += delay;
            if elapsed < acc {
                idx = i;
                break;
            }
        }
        idx
    };

    let (buffer, hotspot, _) = &cursor_frames.frames[frame_idx];
    let hotspot = *hotspot;

    let pos = physical_pos - Point::from((hotspot.x as f64 * scale, hotspot.y as f64 * scale));
    if !placeable(pos) {
        return vec![];
    }
    match MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        pos,
        buffer,
        Some(alpha),
        None,
        None,
        Kind::Cursor,
    ) {
        Ok(elem) => vec![OutputRenderElements::Cursor(elem)],
        Err(_) => vec![],
    }
}
