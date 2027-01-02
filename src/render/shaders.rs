use std::borrow::Cow;

use smithay::backend::renderer::{
    element::{Element, Kind, utils::RescaleRenderElement},
    gles::{
        GlesPixelProgram, GlesRenderer, GlesTexProgram, Uniform, UniformName, UniformType,
        element::PixelShaderElement,
    },
};
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size};

use driftwm::config::BorderType;

use super::bridge::GlesBridge;
use super::elements::{OutputRenderElements, corner_round_rect, painted_rect};
use super::renderer::DriftRenderer;

/// Uniform declarations for background shaders. All are optional: shaders
/// reference only what they need; undeclared uniforms get location -1 and
/// pushes become silent no-ops (per GL spec). `u_camera` is canvas→screen
/// offset, `u_zoom` is the canvas→screen scale, `u_time` is seconds since start,
/// the two velocities are how fast `u_camera` and `u_zoom` change per second,
/// and `u_canvas_rect` is the `[canvas]` rect as left, top, width, height.
///
/// Every element drawn with this program carries both velocities and the rect,
/// zeros where nothing moves or nothing reads the rect: GL keeps uniform values
/// per program, and every output's element and the canvas capture share one, so
/// an element without them would draw whatever another pushed last.
pub(crate) const BG_UNIFORMS: &[UniformName<'static>] = &[
    UniformName {
        name: Cow::Borrowed("u_camera"),
        type_: UniformType::_2f,
    },
    UniformName {
        name: Cow::Borrowed("u_time"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("u_zoom"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("u_camera_velocity"),
        type_: UniformType::_2f,
    },
    UniformName {
        name: Cow::Borrowed("u_zoom_velocity"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("u_canvas_rect"),
        type_: UniformType::_4f,
    },
];

/// Shadow shader source — soft box-shadow around SSD windows.
const SHADOW_SHADER_SRC: &str = include_str!("../shaders/shadow.glsl");

/// Uniform declarations for the shadow shader.
pub(super) const SHADOW_UNIFORMS: &[UniformName<'static>] = &[
    UniformName {
        name: Cow::Borrowed("u_window_rect"),
        type_: UniformType::_4f,
    },
    UniformName {
        name: Cow::Borrowed("u_radius"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("u_color"),
        type_: UniformType::_4f,
    },
    UniformName {
        name: Cow::Borrowed("u_corner_radius"),
        type_: UniformType::_1f,
    },
];

pub fn compile_shadow_shader(renderer: &mut GlesRenderer) -> Option<GlesPixelProgram> {
    match renderer.compile_custom_pixel_shader(SHADOW_SHADER_SRC, SHADOW_UNIFORMS) {
        Ok(shader) => Some(shader),
        Err(e) => {
            tracing::error!("Failed to compile shadow shader: {e}");
            None
        }
    }
}

/// Key that fully determines the precise shadow uniforms: the body and element
/// edges in post-zoom physical pixels, followed by RGBA color bytes.
pub type ShadowPhysKey = [i32; 12];

/// Outer radius of the border stroke (and the shadow that grades from it):
/// a rounded rect grows by the stroke width, a square rect stays square.
fn outer_corner_radius(inner: f32, border_width: f32) -> f32 {
    if inner > 0.0 {
        inner + border_width
    } else {
        0.0
    }
}

/// Compute both the uniforms and the phys key for a shadow element.
///
/// * `inner_logical` — the frame the ring wraps: for SSD the title-bar strip
///   and the content, for CSD the content rect.
/// * `border_width_logical` — the ring's width; the shadow grades from its
///   outer edge.
/// * `shadow_area` — logical rect of the shadow PixelShaderElement.
/// * `output_scale` — the output's fractional scale.
/// * `zoom` — current viewport zoom.
/// * `shadow_radius` — Gaussian blur extent passed through unchanged.
/// * `inner_radius_phys` — the ring's inner corner radius in post-zoom
///   physical pixels.
///
/// The hole is the ring's outer rect and corner radius as drawn
/// ([`ring_outer_rect`], [`ring_outer_radius`]), so no px is left blank
/// between the ring and the shadow; the shadow's post-zoom rect
/// comes from `upscale(zoom).to_i32_round()` (same chain as
/// `RescaleRenderElement`). Both resolve the output-scale step before the zoom
/// one, so this stays correct at fractional HiDPI — not just fractional zoom.
#[allow(clippy::too_many_arguments)]
fn shadow_uniforms_precise(
    inner_logical: Rectangle<f64, Logical>,
    border_width_logical: i32,
    shadow_area: Rectangle<i32, Logical>,
    output_scale: Scale<f64>,
    zoom: f64,
    shadow_radius: f32,
    inner_radius_phys: f32,
    shadow_color: [u8; 4],
    shadow_offset: [i32; 2],
) -> (Vec<Uniform<'static>>, ShadowPhysKey) {
    let zoom_scale = Scale::from(zoom);

    let mut body_post = ring_outer_rect(inner_logical, border_width_logical, output_scale, zoom);
    body_post.loc += Point::from((
        (f64::from(shadow_offset[0]) * output_scale.x * zoom).round() as i32,
        (f64::from(shadow_offset[1]) * output_scale.y * zoom).round() as i32,
    ));
    let corner_radius_phys = ring_outer_radius(
        inner_radius_phys,
        border_width_logical,
        output_scale.x * zoom,
    );

    // Shadow post-zoom: independent loc/size rounding (matches RescaleRenderElement
    // wrapping PixelShaderElement whose inner geometry = shadow_area.to_physical_precise_round).
    let shadow_pre: Rectangle<i32, Physical> = shadow_area.to_physical_precise_round(output_scale);
    let shadow_post: Rectangle<i32, Physical> =
        shadow_pre.to_f64().upscale(zoom_scale).to_i32_round();

    // Linear map: shader-logical pixels → post-zoom physical pixels.
    let phys_w = shadow_post.size.w.max(1) as f64;
    let phys_h = shadow_post.size.h.max(1) as f64;
    let logical_w = shadow_area.size.w.max(1) as f64;
    let logical_h = shadow_area.size.h.max(1) as f64;
    let px = phys_w / logical_w;
    let py = phys_h / logical_h;

    // Hole rect in shader-logical space — after interpolation the boundary
    // rasterizes at exactly the body's physical pixel edges.
    let hole_x = (body_post.loc.x - shadow_post.loc.x) as f64 / px;
    let hole_y = (body_post.loc.y - shadow_post.loc.y) as f64 / py;
    let hole_w = body_post.size.w as f64 / px;
    let hole_h = body_post.size.h as f64 / py;

    // Corner radius: from post-zoom physical back into shader-logical.
    let corner_logical = corner_radius_phys as f64 / px;

    let uniforms = vec![
        Uniform::new(
            "u_window_rect",
            (hole_x as f32, hole_y as f32, hole_w as f32, hole_h as f32),
        ),
        Uniform::new("u_radius", shadow_radius),
        Uniform::new(
            "u_color",
            (
                shadow_color[0] as f32 / 255.0,
                shadow_color[1] as f32 / 255.0,
                shadow_color[2] as f32 / 255.0,
                shadow_color[3] as f32 / 255.0,
            ),
        ),
        Uniform::new("u_corner_radius", corner_logical as f32),
    ];

    let key: ShadowPhysKey = [
        body_post.loc.x,
        body_post.loc.y,
        body_post.loc.x + body_post.size.w,
        body_post.loc.y + body_post.size.h,
        shadow_post.loc.x,
        shadow_post.loc.y,
        shadow_post.size.w,
        shadow_post.size.h,
        shadow_color[0] as i32,
        shadow_color[1] as i32,
        shadow_color[2] as i32,
        shadow_color[3] as i32,
    ];

    (uniforms, key)
}

/// The rect a shadow rasterizes into: the casting body, `inner_logical` grown
/// by the ring, then extended by blur radius and directional offset. Shared by
/// the live push and the close-fade bake so the two can't drift.
fn shadow_area_for(
    inner_logical: Rectangle<f64, Logical>,
    border_width_logical: i32,
    shadow_offset: [i32; 2],
) -> Rectangle<i32, Logical> {
    let bw = border_width_logical as f64;
    let body_logical: Rectangle<f64, Logical> = Rectangle::new(
        (inner_logical.loc.x - bw, inner_logical.loc.y - bw).into(),
        (
            inner_logical.size.w + 2.0 * bw,
            inner_logical.size.h + 2.0 * bw,
        )
            .into(),
    );
    let shadow_pad = driftwm::config::DecorationConfig::SHADOW_RADIUS.ceil() as i32;
    let left_pad = shadow_pad + shadow_offset[0].saturating_neg().max(0);
    let right_pad = shadow_pad + shadow_offset[0].max(0);
    let top_pad = shadow_pad + shadow_offset[1].saturating_neg().max(0);
    let bottom_pad = shadow_pad + shadow_offset[1].max(0);
    let body_x = body_logical.loc.x.round() as i32;
    let body_y = body_logical.loc.y.round() as i32;
    let body_w = body_logical.size.w.round() as i32;
    let body_h = body_logical.size.h.round() as i32;
    Rectangle::new(
        Point::<i32, Logical>::from((body_x - left_pad, body_y - top_pad)),
        Size::<i32, Logical>::from((body_w + left_pad + right_pad, body_h + top_pad + bottom_pad)),
    )
}

/// The px a ring's stroke covers, a whole number of them and at least one, so
/// every side paints the same count at any fractional scale or zoom.
fn stroke_px(border_width_logical: i32, total_scale: f64) -> f32 {
    ((border_width_logical as f64) * total_scale)
        .round()
        .max(1.0) as f32
}

/// The rect a border stroke rasterizes into: the inner rect plus one physical
/// pixel of slack around the snapped stroke width (see `push_border_element`).
/// Returns the area and the snapped stroke width in physical pixels.
fn border_area_for(
    inner_logical: Rectangle<f64, Logical>,
    border_width_logical: i32,
    total_scale: f64,
) -> (Rectangle<i32, Logical>, f32) {
    let inner_x = inner_logical.loc.x.round() as i32;
    let inner_y = inner_logical.loc.y.round() as i32;
    let inner_w = inner_logical.size.w.round() as i32;
    let inner_h = inner_logical.size.h.round() as i32;
    let border_w_phys = stroke_px(border_width_logical, total_scale);
    let pad = (((border_w_phys as f64) + 1.0) / total_scale).ceil() as i32;
    (
        Rectangle::new(
            Point::<i32, Logical>::from((inner_x - pad, inner_y - pad)),
            Size::<i32, Logical>::from((inner_w + 2 * pad, inner_h + 2 * pad)),
        ),
        border_w_phys,
    )
}

/// A fresh, uncached shadow element in bake-local logical coords for the
/// close-fade snapshot, plus the rect it covers. Zoom is 1 and alpha 1: the whole
/// baked texture is scaled and faded as one piece at render time, so pre-applying
/// either would double up.
pub(super) fn bake_shadow_element(
    shader: &GlesPixelProgram,
    inner_logical: Rectangle<f64, Logical>,
    border_width_logical: i32,
    inner_radius_logical: f32,
    output_scale: Scale<f64>,
    shadow_color: [u8; 4],
    shadow_offset: [i32; 2],
) -> (PixelShaderElement, Rectangle<i32, Logical>) {
    let shadow_radius = driftwm::config::DecorationConfig::SHADOW_RADIUS;
    let shadow_area = shadow_area_for(inner_logical, border_width_logical, shadow_offset);
    let (uniforms, _key) = shadow_uniforms_precise(
        inner_logical,
        border_width_logical,
        shadow_area,
        output_scale,
        1.0,
        shadow_radius,
        inner_radius_logical * output_scale.x as f32,
        shadow_color,
        shadow_offset,
    );
    (
        PixelShaderElement::new(
            shader.clone(),
            shadow_area,
            None,
            1.0,
            uniforms,
            Kind::Unspecified,
        ),
        shadow_area,
    )
}

/// A fresh, uncached border element in bake-local logical coords (see
/// [`bake_shadow_element`] for why zoom and alpha are pinned at 1).
#[allow(clippy::too_many_arguments)]
pub(super) fn bake_border_element(
    shader: &GlesPixelProgram,
    inner_logical: Rectangle<f64, Logical>,
    inner_radius_logical: f32,
    border_width_logical: i32,
    border_type: BorderType,
    color: [u8; 4],
    focused: bool,
    output_scale: Scale<f64>,
) -> Option<(PixelShaderElement, Rectangle<i32, Logical>)> {
    if border_width_logical <= 0 {
        return None;
    }
    let (border_area, border_w_phys) =
        border_area_for(inner_logical, border_width_logical, output_scale.x);
    let (uniforms, _key) = border_uniforms_precise(
        inner_logical,
        border_area,
        output_scale,
        1.0,
        inner_radius_logical * output_scale.x as f32,
        border_w_phys,
        border_type,
        color,
        focused,
    );
    Some((
        PixelShaderElement::new(
            shader.clone(),
            border_area,
            None,
            1.0,
            uniforms,
            Kind::Unspecified,
        ),
        border_area,
    ))
}

/// Build (or reuse) a cached shadow `PixelShaderElement` for a window body and
/// push it into `target` wrapped in a `RescaleRenderElement`.
///
/// `inner_logical` is the frame the ring wraps — the title-bar+content strip
/// for SSD windows, or the content rect for CSD — and the shadow is cast by it
/// grown by the ring's `border_width_logical`. The shadow rect includes the
/// configured blur radius and the shadow's directional offset.
///
/// Cache invalidation:
/// * post-zoom phys key change → uniforms refreshed (geometry / scale / zoom moved)
/// * opacity change → element reconstructed (alpha is fixed at construction time)
#[allow(clippy::too_many_arguments)]
pub(super) fn push_shadow_element<R: DriftRenderer>(
    target: &mut Vec<OutputRenderElements<R>>,
    cache: &mut std::collections::HashMap<
        crate::decorations::DecorationKey,
        crate::state::ShadowCacheEntry,
    >,
    surface_id: crate::decorations::DecorationKey,
    shader: &GlesPixelProgram,
    inner_logical: Rectangle<f64, Logical>,
    border_width_logical: i32,
    inner_radius_logical: f32,
    shadow_color: [u8; 4],
    shadow_offset: [i32; 2],
    opacity: f64,
    output_scale: Scale<f64>,
    zoom: f64,
    animation: Option<super::WindowRenderAnimation>,
) {
    use driftwm::config::DecorationConfig;
    let shadow_radius = DecorationConfig::SHADOW_RADIUS;
    let shadow_area = shadow_area_for(inner_logical, border_width_logical, shadow_offset);

    let inner_r_phys = inner_radius_logical * output_scale.x as f32 * zoom as f32;
    let (fresh_uniforms, fresh_key) = shadow_uniforms_precise(
        inner_logical,
        border_width_logical,
        shadow_area,
        output_scale,
        zoom,
        shadow_radius,
        inner_r_phys,
        shadow_color,
        shadow_offset,
    );

    // Alpha is baked into the element at construction; rebuild on opacity change.
    if cache
        .get(&surface_id)
        .is_some_and(|(elem, _)| (elem.alpha() - opacity as f32).abs() > f32::EPSILON)
    {
        cache.remove(&surface_id);
    }

    let (elem, cached_key) = cache.entry(surface_id).or_insert_with(|| {
        let elem = PixelShaderElement::new(
            shader.clone(),
            shadow_area,
            None,
            opacity as f32,
            fresh_uniforms.clone(),
            Kind::Unspecified,
        );
        (elem, Some(fresh_key))
    });

    if *cached_key != Some(fresh_key) {
        *cached_key = Some(fresh_key);
        elem.update_uniforms(fresh_uniforms);
    }
    elem.resize(shadow_area, None);
    let elem = super::Nudged::new(GlesBridge(RescaleRenderElement::from_element(
        elem.clone(),
        Point::<i32, Physical>::from((0, 0)),
        zoom,
    )));
    if let Some(animation) = animation {
        target.push(OutputRenderElements::AnimatedChrome(
            super::WindowTransformElement::new(
                elem,
                animation.origin,
                animation.offset,
                animation.scale,
            ),
        ));
    } else {
        target.push(OutputRenderElements::Chrome(elem));
    }
}

const BORDER_SHADER_SRC: &str = include_str!("../shaders/border.glsl");

pub(super) const BORDER_UNIFORMS: &[UniformName<'static>] = &[
    UniformName {
        name: Cow::Borrowed("u_inner_rect"),
        type_: UniformType::_4f,
    },
    UniformName {
        name: Cow::Borrowed("u_inner_radius"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("u_border_width"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("u_outer_radius"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("u_aa_scale"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("u_color"),
        type_: UniformType::_4f,
    },
    UniformName {
        name: Cow::Borrowed("u_border_type"),
        type_: UniformType::_1f,
    },
];

pub fn compile_border_shader(renderer: &mut GlesRenderer) -> Option<GlesPixelProgram> {
    match renderer.compile_custom_pixel_shader(BORDER_SHADER_SRC, BORDER_UNIFORMS) {
        Ok(shader) => Some(shader),
        Err(e) => {
            tracing::error!("Failed to compile border shader: {e}");
            None
        }
    }
}

/// Key that fully determines border element identity & geometry, in post-zoom
/// physical pixels: `[inner_x0, inner_y0, inner_x1, inner_y1, element_x, element_y,
/// element_w, element_h, border_width, focused_flag, inner_radius_bits, border_type]`.
///
/// The radius goes in as the bits of its exact physical value rather than
/// rounded: a frame landing flush with the usable area squares its corners
/// without moving the ring by a pixel, and a sub-pixel change still shifts the
/// anti-aliased arc.
pub type BorderPhysKey = [i32; 12];

/// The border's inner rect as drawn, post-zoom physical: where the ring's inner
/// edges land for an `inner_logical` frame.
pub(super) fn ring_inner_rect(
    inner_logical: Rectangle<f64, Logical>,
    output_scale: Scale<f64>,
    zoom: f64,
) -> Rectangle<i32, Physical> {
    corner_round_rect(
        painted_rect(inner_logical, output_scale).to_f64(),
        Scale::from(zoom),
    )
}

/// The ring's outer rect as drawn, post-zoom physical: [`ring_inner_rect`]
/// grown by the stroke's px on every side, or the inner rect itself without a
/// ring.
fn ring_outer_rect(
    inner_logical: Rectangle<f64, Logical>,
    border_width_logical: i32,
    output_scale: Scale<f64>,
    zoom: f64,
) -> Rectangle<i32, Physical> {
    let mut rect = ring_inner_rect(inner_logical, output_scale, zoom);
    if border_width_logical > 0 {
        let px = stroke_px(border_width_logical, output_scale.x * zoom) as i32;
        rect.loc -= Point::from((px, px));
        rect.size += Size::from((2 * px, 2 * px));
    }
    rect
}

/// The ring's outer corner radius as drawn, post-zoom physical: the inner
/// radius grown by the stroke's px (see [`outer_corner_radius`]), or the inner
/// radius itself without a ring.
fn ring_outer_radius(inner_radius_phys: f32, border_width_logical: i32, total_scale: f64) -> f32 {
    if border_width_logical > 0 {
        outer_corner_radius(
            inner_radius_phys,
            stroke_px(border_width_logical, total_scale),
        )
    } else {
        inner_radius_phys
    }
}

#[allow(clippy::too_many_arguments)]
fn border_uniforms_precise(
    inner_logical: Rectangle<f64, Logical>,
    border_area: Rectangle<i32, Logical>,
    output_scale: Scale<f64>,
    zoom: f64,
    inner_radius_phys: f32,
    border_width_phys: f32,
    border_type: BorderType,
    color: [u8; 4],
    focused: bool,
) -> (Vec<Uniform<'static>>, BorderPhysKey) {
    let zoom_scale = Scale::from(zoom);

    let inner_post = ring_inner_rect(inner_logical, output_scale, zoom);
    let border_pre: Rectangle<i32, Physical> = border_area.to_physical_precise_round(output_scale);
    let border_post: Rectangle<i32, Physical> =
        border_pre.to_f64().upscale(zoom_scale).to_i32_round();

    let phys_w = border_post.size.w.max(1) as f64;
    let phys_h = border_post.size.h.max(1) as f64;
    let logical_w = border_area.size.w.max(1) as f64;
    let logical_h = border_area.size.h.max(1) as f64;
    let px = phys_w / logical_w;
    let py = phys_h / logical_h;

    let inner_x = (inner_post.loc.x - border_post.loc.x) as f64 / px;
    let inner_y = (inner_post.loc.y - border_post.loc.y) as f64 / py;
    let inner_w = inner_post.size.w as f64 / px;
    let inner_h = inner_post.size.h as f64 / py;
    let inner_r_logical = inner_radius_phys as f64 / px;
    let border_w_logical = border_width_phys as f64 / px;

    let uniforms = vec![
        Uniform::new(
            "u_inner_rect",
            (
                inner_x as f32,
                inner_y as f32,
                inner_w as f32,
                inner_h as f32,
            ),
        ),
        Uniform::new("u_inner_radius", inner_r_logical as f32),
        Uniform::new("u_border_width", border_w_logical as f32),
        Uniform::new(
            "u_outer_radius",
            outer_corner_radius(inner_r_logical as f32, border_w_logical as f32),
        ),
        // Signed distances are shader-logical; scale them so the anti-aliasing
        // band is one output pixel rather than one logical unit.
        Uniform::new("u_aa_scale", px as f32),
        Uniform::new(
            "u_color",
            (
                color[0] as f32 / 255.0,
                color[1] as f32 / 255.0,
                color[2] as f32 / 255.0,
                color[3] as f32 / 255.0,
            ),
        ),
        Uniform::new(
            "u_border_type",
            match border_type {
                BorderType::Window => 0.0,
                BorderType::Corners => 1.0,
            },
        ),
    ];

    let key: BorderPhysKey = [
        inner_post.loc.x,
        inner_post.loc.y,
        inner_post.loc.x + inner_post.size.w,
        inner_post.loc.y + inner_post.size.h,
        border_post.loc.x,
        border_post.loc.y,
        border_post.size.w,
        border_post.size.h,
        border_width_phys.round() as i32,
        focused as i32,
        inner_radius_phys.to_bits() as i32,
        match border_type {
            BorderType::Window => 0,
            BorderType::Corners => 1,
        },
    ];

    (uniforms, key)
}

/// Build (or reuse) a cached border `PixelShaderElement` and push it into
/// `target` wrapped in a `RescaleRenderElement`. `inner_logical` is the
/// content rect the border wraps; the border element extends
/// `border_width_logical` outside it on every side.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_border_element<R: DriftRenderer>(
    target: &mut Vec<OutputRenderElements<R>>,
    cache: &mut std::collections::HashMap<
        crate::decorations::DecorationKey,
        crate::state::BorderCacheEntry,
    >,
    surface_id: crate::decorations::DecorationKey,
    shader: &GlesPixelProgram,
    inner_logical: Rectangle<f64, Logical>,
    inner_radius_logical: f32,
    border_width_logical: i32,
    border_type: BorderType,
    color: [u8; 4],
    focused: bool,
    opacity: f64,
    output_scale: Scale<f64>,
    zoom: f64,
    animation: Option<super::WindowRenderAnimation>,
) {
    if border_width_logical <= 0 {
        return;
    }
    // Snap stroke width to whole physical pixels (1px floor) so every side
    // paints the same integer count of pixels regardless of fractional scale
    // or zoom. Then size the element with one extra physical pixel of slack:
    // smithay's default loc/size rounding can shift the element's physical
    // extent by ±1 px, so without slack the stroke band falls partially
    // outside the rasterized rect on one side and gets clipped (the cause
    // of the 1-px-vs-2-px asymmetry).
    let (border_area, border_w_phys) =
        border_area_for(inner_logical, border_width_logical, output_scale.x * zoom);

    let inner_r_phys = inner_radius_logical * output_scale.x as f32 * zoom as f32;

    let (fresh_uniforms, fresh_key) = border_uniforms_precise(
        inner_logical,
        border_area,
        output_scale,
        zoom,
        inner_r_phys,
        border_w_phys,
        border_type,
        color,
        focused,
    );

    if cache
        .get(&surface_id)
        .is_some_and(|(elem, _)| (elem.alpha() - opacity as f32).abs() > f32::EPSILON)
    {
        cache.remove(&surface_id);
    }

    let (elem, cached_key) = cache.entry(surface_id).or_insert_with(|| {
        let elem = PixelShaderElement::new(
            shader.clone(),
            border_area,
            None,
            opacity as f32,
            fresh_uniforms.clone(),
            Kind::Unspecified,
        );
        (elem, Some(fresh_key))
    });

    if *cached_key != Some(fresh_key) {
        *cached_key = Some(fresh_key);
        elem.update_uniforms(fresh_uniforms);
    }
    elem.resize(border_area, None);
    let elem = super::Nudged::new(GlesBridge(RescaleRenderElement::from_element(
        elem.clone(),
        Point::<i32, Physical>::from((0, 0)),
        zoom,
    )));
    if let Some(animation) = animation {
        target.push(OutputRenderElements::AnimatedChrome(
            super::WindowTransformElement::new(
                elem,
                animation.origin,
                animation.offset,
                animation.scale,
            ),
        ));
    } else {
        target.push(OutputRenderElements::Chrome(elem));
    }
}

const FILL_SHADER_SRC: &str = include_str!("../shaders/fill.glsl");

pub(super) const FILL_UNIFORMS: &[UniformName<'static>] = &[
    UniformName {
        name: Cow::Borrowed("u_corner_radius"),
        type_: UniformType::_4f,
    },
    UniformName {
        name: Cow::Borrowed("u_aa_scale"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("u_color"),
        type_: UniformType::_4f,
    },
];

pub fn compile_fill_shader(renderer: &mut GlesRenderer) -> Option<GlesPixelProgram> {
    match renderer.compile_custom_pixel_shader(FILL_SHADER_SRC, FILL_UNIFORMS) {
        Ok(shader) => Some(shader),
        Err(e) => {
            tracing::error!("Failed to compile fill shader: {e}");
            None
        }
    }
}

/// Everything a fill element's pixels depend on: size, per-corner radii,
/// colour, anti-aliasing scale and alpha (floats as bits).
pub type FillKey = (Size<i32, Logical>, [u32; 4], [u8; 4], u32, u32);

pub type FillCacheEntry = (PixelShaderElement, FillKey);

/// The fill element cached in `slot`: a solid `color` over `size`, its corners
/// rounded by `radii` (`(top_left, top_right, bottom_right, bottom_left)`).
///
/// Never changed in place (no uniform update, no resize): its area stays at the
/// origin, so the trim would rebase an in-place change's damage onto the wrong
/// rect. Any pixel change builds a fresh element, which is damaged whole; a move
/// is damaged through the trimmed rect.
pub(super) fn fill_element(
    slot: &mut Option<FillCacheEntry>,
    shader: &GlesPixelProgram,
    size: Size<i32, Logical>,
    radii: [f32; 4],
    color: [u8; 4],
    alpha: f32,
    aa_scale: f32,
) -> PixelShaderElement {
    let max_r = (size.w.min(size.h) as f32 * 0.5).max(0.0);
    let radii = radii.map(|r| r.clamp(0.0, max_r));
    let key: FillKey = (
        size,
        radii.map(f32::to_bits),
        color,
        aa_scale.to_bits(),
        alpha.to_bits(),
    );
    if let Some((elem, cached)) = slot
        && *cached == key
    {
        return elem.clone();
    }
    let a = color[3] as f32 / 255.0;
    let channel = |c: u8| c as f32 / 255.0 * a;
    let uniforms = vec![
        Uniform::new("u_corner_radius", (radii[0], radii[1], radii[2], radii[3])),
        Uniform::new("u_aa_scale", aa_scale),
        Uniform::new(
            "u_color",
            (channel(color[0]), channel(color[1]), channel(color[2]), a),
        ),
    ];
    let elem = PixelShaderElement::new(
        shader.clone(),
        Rectangle::from_size(size),
        None,
        alpha,
        uniforms,
        Kind::Unspecified,
    );
    *slot = Some((elem.clone(), key));
    elem
}

const CORNER_CLIP_SRC: &str = include_str!("../shaders/corner_clip.glsl");

pub(super) const CORNER_CLIP_UNIFORMS: &[UniformName<'static>] = &[
    UniformName {
        name: Cow::Borrowed("aa_scale"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("geo_size"),
        type_: UniformType::_2f,
    },
    UniformName {
        name: Cow::Borrowed("corner_radius"),
        type_: UniformType::_4f,
    },
    UniformName {
        name: Cow::Borrowed("input_to_geo"),
        type_: UniformType::Matrix3x3,
    },
    UniformName {
        name: Cow::Borrowed("sample_bounds"),
        type_: UniformType::_4f,
    },
];

pub fn compile_corner_clip_shader(renderer: &mut GlesRenderer) -> Option<GlesTexProgram> {
    match renderer.compile_custom_texture_shader(CORNER_CLIP_SRC, CORNER_CLIP_UNIFORMS) {
        Ok(shader) => Some(shader),
        Err(e) => {
            tracing::error!("Failed to compile corner clip shader: {e}");
            None
        }
    }
}

const TILE_BG_SRC: &str = include_str!("../shaders/tile_bg.glsl");

pub(super) const TILE_BG_UNIFORMS: &[UniformName<'static>] = &[
    UniformName {
        name: Cow::Borrowed("u_camera"),
        type_: UniformType::_2f,
    },
    UniformName {
        name: Cow::Borrowed("u_tile_size"),
        type_: UniformType::_2f,
    },
    UniformName {
        name: Cow::Borrowed("u_output_size"),
        type_: UniformType::_2f,
    },
];

pub(super) fn compile_tile_bg_shader(renderer: &mut GlesRenderer) -> Option<GlesTexProgram> {
    match renderer.compile_custom_texture_shader(TILE_BG_SRC, TILE_BG_UNIFORMS) {
        Ok(shader) => Some(shader),
        Err(e) => {
            tracing::error!("Failed to compile tile background shader: {e}");
            None
        }
    }
}

/// Mirror-tiling variant of [`compile_tile_bg_shader`] that folds seams into
/// reflections. A separate program (not a uniform) keeps the wrap mode off the
/// plain tile program shared with the gigapixel-TIFF fallback plane.
pub(super) fn compile_tile_bg_mirror_shader(renderer: &mut GlesRenderer) -> Option<GlesTexProgram> {
    let src = format!("#define MIRROR\n{TILE_BG_SRC}");
    match renderer.compile_custom_texture_shader(&src, TILE_BG_UNIFORMS) {
        Ok(shader) => Some(shader),
        Err(e) => {
            tracing::error!("Failed to compile mirror tile background shader: {e}");
            None
        }
    }
}

const WALLPAPER_BG_SRC: &str = include_str!("../shaders/wallpaper_bg.glsl");

pub(super) fn compile_wallpaper_bg_shader(renderer: &mut GlesRenderer) -> Option<GlesTexProgram> {
    match renderer.compile_custom_texture_shader(WALLPAPER_BG_SRC, &[]) {
        Ok(shader) => Some(shader),
        Err(e) => {
            tracing::error!("Failed to compile wallpaper background shader: {e}");
            None
        }
    }
}

/// Uniforms for a user `type = "shader"` background that samples a `texture`.
/// Same set as `BG_UNIFORMS`, plus the output and image sizes:
/// texture shaders get neither smithay's built-in `size` nor `textureSize()`
/// (GLSL ES 1.0), so a shader needs both passed in to map `v_coords` → canvas
/// → texel UV. `tex`/`alpha` are provided by the texture-shader path itself.
pub(crate) const BG_TEX_UNIFORMS: &[UniformName<'static>] = &[
    UniformName {
        name: Cow::Borrowed("u_camera"),
        type_: UniformType::_2f,
    },
    UniformName {
        name: Cow::Borrowed("u_time"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("u_zoom"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("u_output_size"),
        type_: UniformType::_2f,
    },
    UniformName {
        name: Cow::Borrowed("u_texture_size"),
        type_: UniformType::_2f,
    },
    UniformName {
        name: Cow::Borrowed("u_camera_velocity"),
        type_: UniformType::_2f,
    },
    UniformName {
        name: Cow::Borrowed("u_zoom_velocity"),
        type_: UniformType::_1f,
    },
    UniformName {
        name: Cow::Borrowed("u_canvas_rect"),
        type_: UniformType::_4f,
    },
];

/// Compile a user-supplied background shader as a *texture* shader so it can
/// sample the configured image via the built-in `tex` sampler.
pub(super) fn compile_textured_bg_shader(
    renderer: &mut GlesRenderer,
    src: &str,
) -> Result<GlesTexProgram, String> {
    renderer
        .compile_custom_texture_shader(src, BG_TEX_UNIFORMS)
        .map_err(|e| format!("compile error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outer_corner_radius_only_grows_a_rounded_corner() {
        assert_eq!(outer_corner_radius(0.0, 2.0), 0.0);
        assert_eq!(outer_corner_radius(10.0, 2.0), 12.0);
        assert_eq!(outer_corner_radius(1.0, 0.0), 1.0);
        assert_eq!(outer_corner_radius(-1.0, 2.0), 0.0);
    }

    #[test]
    fn shadow_offset_expands_the_element_toward_its_cast_side() {
        let inner = Rectangle::new(Point::from((100.0, 200.0)), Size::from((300.0, 150.0)));
        assert_eq!(
            shadow_area_for(inner, 0, [7, -3]),
            Rectangle::new(Point::from((86, 183)), Size::from((335, 181)))
        );
    }

    #[test]
    fn shadow_color_is_passed_as_rgba_shader_uniforms() {
        let inner = Rectangle::new(Point::from((0.0, 0.0)), Size::from((300.0, 150.0)));
        let area = shadow_area_for(inner, 0, [0, 0]);
        let (uniforms, _) = shadow_uniforms_precise(
            inner,
            0,
            area,
            Scale::from(1.0),
            1.0,
            14.0,
            10.0,
            [0x12, 0x34, 0x56, 0x78],
            [0, 0],
        );
        let color = uniform(&uniforms, "u_color");
        for (actual, channel) in color.into_iter().zip([0x12, 0x34, 0x56, 0x78]) {
            assert!((actual - f64::from(channel) / 255.0).abs() < 1e-6);
        }
    }

    /// f32 uniforms stray a few ten-thousandths of a px, far under the px a
    /// mis-rounded edge is off by.
    const EDGE_SLACK: f64 = 0.01;

    /// Pre-zoom logical positions: whole and quarter px, which land on
    /// rounding ties at many scales, and anything between.
    fn position() -> impl proptest::strategy::Strategy<Value = f64> {
        use proptest::strategy::Strategy;
        proptest::prop_oneof![
            (-100..100i32).prop_map(f64::from),
            (-8000..8000i32).prop_map(|n| f64::from(n) / 4.0),
            -2000.0..2000.0f64,
        ]
    }

    fn uniform(uniforms: &[Uniform<'static>], name: &str) -> [f64; 4] {
        use smithay::backend::renderer::gles::UniformValue;
        match uniforms.iter().find(|u| u.name == name).map(|u| &u.value) {
            Some(UniformValue::_1f(a)) => [f64::from(*a); 4],
            Some(UniformValue::_4f(a, b, c, d)) => [a, b, c, d].map(|v| f64::from(*v)),
            other => panic!("{name}: {other:?}"),
        }
    }

    /// The screen px a pixel-shader element over `area` covers, magnified by
    /// `zoom` as `RescaleRenderElement` draws it.
    fn drawn(
        area: Rectangle<i32, Logical>,
        scale: Scale<f64>,
        zoom: f64,
    ) -> Rectangle<i32, Physical> {
        area.to_physical_precise_round::<f64, i32>(scale)
            .to_f64()
            .upscale(Scale::from(zoom))
            .to_i32_round()
    }

    /// The screen edges `[left, top, right, bottom]` of a shader-logical
    /// `(x, y, w, h)` rect in a pixel-shader element over `area`.
    fn on_screen(
        rect: [f64; 4],
        area: Rectangle<i32, Logical>,
        scale: Scale<f64>,
        zoom: f64,
    ) -> [f64; 4] {
        let drawn = drawn(area, scale, zoom);
        let px = f64::from(drawn.size.w) / f64::from(area.size.w);
        let py = f64::from(drawn.size.h) / f64::from(area.size.h);
        let (x, y) = (f64::from(drawn.loc.x), f64::from(drawn.loc.y));
        [
            x + rect[0] * px,
            y + rect[1] * py,
            x + (rect[0] + rect[2]) * px,
            y + (rect[1] + rect[3]) * py,
        ]
    }

    proptest::proptest! {
        /// The shadow's hole is the ring's outer rect on screen, on all four
        /// sides, and its outer corner radius, at any origin, size, ring width,
        /// corner radius, scale and zoom; without a ring, it is the frame's own
        /// rect and radius as the ring would wrap it.
        #[test]
        fn the_shadows_hole_is_the_rings_outer_rect_and_radius(
            x in position(),
            y in position(),
            size in (1..1200i32, 1..1200i32),
            border_width in 0..8i32,
            corner_radius in 0..24i32,
            scale_120 in 120..=360u32,
            zoom in 0.1..4.0f64,
        ) {
            let scale = Scale::from(f64::from(scale_120) / 120.0);
            let inner = Rectangle::new(
                Point::from((x, y)),
                Size::from((f64::from(size.0), f64::from(size.1))),
            );
            let inner_radius = (f64::from(corner_radius) * scale.x * zoom) as f32;
            let area = shadow_area_for(inner, border_width, [0, 0]);
            let (shadow, _) = shadow_uniforms_precise(
                inner,
                border_width,
                area,
                scale,
                zoom,
                14.0,
                inner_radius,
                [0, 0, 0, 0x66],
                [0, 0],
            );
            let hole = on_screen(uniform(&shadow, "u_window_rect"), area, scale, zoom);
            // Radii compare in the x axis's px: both shaders lay a radius out
            // in shader-logical units, which the x axis maps by these.
            let hole_radius = uniform(&shadow, "u_corner_radius")[0]
                * f64::from(drawn(area, scale, zoom).size.w)
                / f64::from(area.size.w);

            let (ring, ring_radius) = if border_width > 0 {
                let (area, stroke) = border_area_for(inner, border_width, scale.x * zoom);
                let (border, _) = border_uniforms_precise(
                    inner,
                    area,
                    scale,
                    zoom,
                    inner_radius,
                    stroke,
                    BorderType::Window,
                    [0; 4],
                    false,
                );
                let edges = on_screen(uniform(&border, "u_inner_rect"), area, scale, zoom);
                // The stroke's px, the same on every side; the shader lays it
                // out in the width's units on both axes.
                let px = uniform(&border, "u_aa_scale")[0];
                let width = uniform(&border, "u_border_width")[0] * px;
                (
                    [edges[0] - width, edges[1] - width, edges[2] + width, edges[3] + width],
                    uniform(&border, "u_outer_radius")[0] * px,
                )
            } else {
                let rect = ring_inner_rect(inner, scale, zoom);
                (
                    [rect.loc.x, rect.loc.y, rect.loc.x + rect.size.w, rect.loc.y + rect.size.h]
                        .map(f64::from),
                    f64::from(inner_radius),
                )
            };
            proptest::prop_assume!(ring[2] > ring[0] && ring[3] > ring[1]);
            proptest::prop_assert!(
                (hole_radius - ring_radius).abs() < EDGE_SLACK,
                "the hole's corner radius is {hole_radius} px, the ring's outer radius {ring_radius} px"
            );

            for (edge, hole, ring) in ["left", "top", "right", "bottom"]
                .into_iter()
                .zip(hole)
                .zip(ring)
                .map(|((e, h), r)| (e, h, r))
            {
                proptest::prop_assert!(
                    (hole - ring).abs() < EDGE_SLACK,
                    "{edge}: the hole's edge is at {hole}, the ring's outer edge at {ring}"
                );
            }
        }
    }
}
