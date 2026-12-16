use smithay::{
    backend::renderer::{
        Texture,
        element::{
            Element, Id, Kind, RenderElement, UnderlyingStorage, Wrap,
            memory::MemoryRenderBufferRenderElement,
            solid::SolidColorRenderElement,
            surface::{WaylandSurfaceRenderElement, WaylandSurfaceTexture},
            texture::TextureRenderElement,
            utils::RescaleRenderElement,
        },
        gles::{
            GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformValue,
            element::PixelShaderElement,
        },
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    utils::{Logical, Physical, Point, Rectangle, Scale, Size, Transform},
};

use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::renderer::Frame;
use smithay::backend::renderer::multigpu::gbm::GbmGlesBackend;

use crate::backend::udev::{MultiGpuFrame, MultiGpuRenderer, MultiGpuRendererError};
use crate::render::bridge::GlesBridge;
use crate::render::renderer::{AsGlesFrame, DriftRenderer};

/// Render element that tiles a texture across an area using a custom GLSL shader.
/// Behaves like `PixelShaderElement` for element tracking (stable ID, area-based
/// geometry, resize/update_uniforms) but renders via `render_texture_from_to`
/// so the shader can sample the tile texture.
#[derive(Debug, Clone)]
pub struct TileShaderElement {
    shader: GlesTexProgram,
    texture: GlesTexture,
    pub tex_w: i32,
    pub tex_h: i32,
    id: Id,
    commit_counter: CommitCounter,
    area: Rectangle<i32, Logical>,
    /// Sampled sub-rect of the texture, in buffer (texel) coords; full texture
    /// unless cropped via [`set_src`](Self::set_src).
    src: Rectangle<f64, smithay::utils::Buffer>,
    opaque_regions: Vec<Rectangle<i32, Logical>>,
    alpha: f32,
    additional_uniforms: Vec<Uniform<'static>>,
    kind: Kind,
}

impl TileShaderElement {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        shader: GlesTexProgram,
        texture: GlesTexture,
        tex_w: i32,
        tex_h: i32,
        area: Rectangle<i32, Logical>,
        opaque_regions: Option<Vec<Rectangle<i32, Logical>>>,
        alpha: f32,
        additional_uniforms: Vec<Uniform<'_>>,
        kind: Kind,
    ) -> Self {
        Self {
            shader,
            texture,
            tex_w,
            tex_h,
            id: Id::new(),
            commit_counter: CommitCounter::default(),
            area,
            src: Rectangle::from_size((tex_w as f64, tex_h as f64).into()),
            opaque_regions: opaque_regions.unwrap_or_default(),
            alpha,
            additional_uniforms: additional_uniforms
                .into_iter()
                .map(|u| u.into_owned())
                .collect(),
            kind,
        }
    }

    /// Returns whether the area's size changed.
    pub fn resize(
        &mut self,
        area: Rectangle<i32, Logical>,
        opaque_regions: Option<Vec<Rectangle<i32, Logical>>>,
    ) -> bool {
        let opaque_regions = opaque_regions.unwrap_or_default();
        let size_changed = self.area.size != area.size;
        if self.area != area || self.opaque_regions != opaque_regions {
            self.area = area;
            self.opaque_regions = opaque_regions;
            self.commit_counter.increment();
        }
        size_changed
    }

    /// Crop the sampled region to a texture sub-rect (buffer/texel coords).
    /// Used to display only the interior of an apron-padded bake so edge
    /// bilinear sampling reads neighbor-continuation texels instead of clamping.
    /// No-op (no commit bump) when unchanged, so it's safe to call every frame.
    pub fn set_src(&mut self, src: Rectangle<f64, smithay::utils::Buffer>) {
        if self.src != src {
            self.src = src;
            self.commit_counter.increment();
        }
    }

    pub fn update_uniforms(&mut self, additional_uniforms: Vec<Uniform<'_>>) {
        self.additional_uniforms = additional_uniforms
            .into_iter()
            .map(|u| u.into_owned())
            .collect();
        self.commit_counter.increment();
    }
}

fn tile_corner_round(area: Rectangle<i32, Logical>, scale: Scale<f64>) -> Rectangle<i32, Physical> {
    let x0 = (area.loc.x as f64 * scale.x).round() as i32;
    let y0 = (area.loc.y as f64 * scale.y).round() as i32;
    let x1 = ((area.loc.x + area.size.w) as f64 * scale.x).round() as i32;
    let y1 = ((area.loc.y + area.size.h) as f64 * scale.y).round() as i32;
    Rectangle::new(
        Point::from((x0, y0)),
        Size::from(((x1 - x0).max(0), (y1 - y0).max(0))),
    )
}

impl Element for TileShaderElement {
    fn id(&self) -> &Id {
        &self.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.commit_counter
    }

    fn src(&self) -> Rectangle<f64, smithay::utils::Buffer> {
        self.src
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        // Corner-round so adjacent chunks sharing a pre-scale edge land on
        // the same post-scale pixel — independent loc/size rounding leaves
        // 1px seams between neighbors at fractional output_scale.
        tile_corner_round(self.area, scale)
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // OutputDamageTracker treats opaque regions as element-local and
        // translates them by `geometry().loc`. `self.opaque_regions` live in the
        // same absolute pre-scale space as `self.area`, so subtract the scaled
        // area origin or chunks at non-zero offsets get translated twice.
        let origin = tile_corner_round(self.area, scale).loc;
        self.opaque_regions
            .iter()
            .map(|region| {
                let mut r = tile_corner_round(*region, scale);
                r.loc -= origin;
                r
            })
            .collect()
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }
    fn kind(&self) -> Kind {
        self.kind
    }
}

impl RenderElement<GlesRenderer> for TileShaderElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        _user_data: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        frame.render_texture_from_to(
            &self.texture,
            src,
            dst,
            damage,
            opaque_regions,
            Transform::Normal,
            self.alpha,
            Some(&self.shader),
            &self.additional_uniforms,
        )
    }

    #[inline]
    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

// Gles-only effect: rendered on the primary GPU, then PRIME-copied to scanout by
// the MultiRenderer. Bridges to the underlying GlesFrame.
impl<'render> RenderElement<MultiGpuRenderer<'render>> for TileShaderElement {
    fn draw(
        &self,
        frame: &mut MultiGpuFrame<'render, '_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        _user_data: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), MultiGpuRendererError<'render>> {
        crate::render::bridge::record_bridged_damage(frame, dst, damage)?;
        let frame = frame.as_gles_frame();
        frame.render_texture_from_to(
            &self.texture,
            src,
            dst,
            damage,
            opaque_regions,
            Transform::Normal,
            self.alpha,
            Some(&self.shader),
            &self.additional_uniforms,
        )?;
        Ok(())
    }

    #[inline]
    fn underlying_storage(
        &self,
        _renderer: &mut MultiGpuRenderer<'render>,
    ) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// Corner-rounding helper: scales a pre-zoom physical rect into a post-zoom
/// physical rect by rounding the TWO CORNERS independently (not loc+size).
///
/// Smithay's `Rectangle::to_i32_round()` rounds `loc` and `size` independently,
/// so for non-integer `scale` the resulting `right = round(loc*s) + round(size*s)`
/// can differ from `round((loc+size)*s)` by ±1 physical pixel. That off-by-one
/// is the source of black seams on window bodies at fractional zoom levels.
/// Corner rounding is pixel-consistent: adjacent elements sharing a pre-zoom
/// coordinate always meet at the same post-zoom pixel. That invariant is for
/// elements sharing an edge; [`painted_rect`] is the deliberate exception,
/// pulling chrome one pixel inside a surface's rounded-up extent at the far edges.
pub fn corner_round_rect(
    rect: Rectangle<f64, Physical>,
    scale: Scale<f64>,
) -> Rectangle<i32, Physical> {
    let x0 = (rect.loc.x * scale.x).round() as i32;
    let y0 = (rect.loc.y * scale.y).round() as i32;
    let x1 = ((rect.loc.x + rect.size.w) * scale.x).round() as i32;
    let y1 = ((rect.loc.y + rect.size.h) * scale.y).round() as i32;
    Rectangle::new(
        Point::from((x0, y0)),
        Size::from(((x1 - x0).max(0), (y1 - y0).max(0))),
    )
}

/// The physical extent a surface of this logical size actually paints: the
/// pixel-centre rule with ties rounding DOWN. See [`painted_rect`] for why.
pub fn painted_size(size: Size<f64, Logical>, scale: Scale<f64>) -> Size<i32, Physical> {
    // The fractional scale is exact (`scale_120 / 120`) but the product is not,
    // so a true tie can land a hair above .5 — `215.0 * 1.1` is
    // `236.50000000000003` — and would round up without the slack. The smallest
    // genuine non-tie fraction the fractional-scale protocol can produce is
    // 1/120, well outside this slack.
    const EPS: f64 = 1e-3;
    let extent = |size: f64, s: f64| ((size * s) - 0.5 - EPS).ceil().max(0.0) as i32;
    Size::from((extent(size.w, scale.x), extent(size.h, scale.y)))
}

/// The physical rect a surface actually paints: origin rounds the way smithay
/// places the surface, far edges follow the pixel-centre rule with ties
/// rounding DOWN (see [`painted_size`]).
///
/// `wp_fractional_scale_v1` rounds a buffer's size half away from zero, so a
/// client whose logical size lands on a half physical pixel (an odd width at
/// 1.5x) gets a buffer one texel wider than it paints, leaving that column
/// blank — chrome hugging the rounded-up extent then shows background between
/// content and border, on the right and bottom only. Integral physical extents
/// are unchanged from `to_physical_precise_round`.
pub fn painted_rect(rect: Rectangle<f64, Logical>, scale: Scale<f64>) -> Rectangle<i32, Physical> {
    Rectangle::new(
        Point::from((
            (rect.loc.x * scale.x).round() as i32,
            (rect.loc.y * scale.y).round() as i32,
        )),
        painted_size(rect.size, scale),
    )
}

/// Whole device px that carry an element placed at `placed` pre-zoom physical
/// px, once [`corner_round_rect`] has scaled it by `zoom`, to within a px of
/// where its exact pre-zoom position `exact` lands. Magnified, the pre-zoom
/// grid alone moves the element in steps of `zoom` px while the camera moves
/// smoothly. Zero at or below zoom 1 by the check, not by the arithmetic,
/// which gives +-1 on a tie at exactly 1.
pub fn zoom_offset_from(
    exact: Point<f64, Physical>,
    placed: Point<i32, Physical>,
    zoom: f64,
) -> Point<i32, Physical> {
    if zoom <= 1.0 {
        return Point::default();
    }
    let axis = |exact: f64, placed: i32| ((exact - f64::from(placed)) * zoom).round() as i32;
    Point::from((axis(exact.x, placed.x), axis(exact.y, placed.y)))
}

/// [`zoom_offset_from`] for a placement at the pre-zoom logical `render_loc`,
/// rounded onto the physical grid as smithay places a surface tree.
pub fn zoom_pixel_offset(
    render_loc: Point<f64, Logical>,
    scale: Scale<f64>,
    zoom: f64,
) -> Point<i32, Physical> {
    let exact = render_loc.to_physical(scale);
    zoom_offset_from(exact, exact.to_i32_round(), zoom)
}

/// [`zoom_offset_from`] for each corner of a background chunk at canvas
/// `origin`, drawn at the whole-px camera-relative `area`. Per corner, not per
/// chunk: where a chunk's span is a fraction of a physical px, neighbours fall
/// into different rounding classes, and one offset each would open a seam of
/// up to `zoom` px between them. A corner's exact place is taken from its
/// canvas position, so the chunks on either side of it compute the same one.
pub fn chunk_zoom_offsets(
    area: Rectangle<i32, Logical>,
    origin: Point<f64, Logical>,
    camera: Point<f64, Logical>,
    scale: Scale<f64>,
    zoom: f64,
) -> (Point<i32, Physical>, Point<i32, Physical>) {
    let corner = |placed: Point<i32, Logical>, canvas: Point<f64, Logical>| {
        zoom_offset_from(
            (canvas - camera).to_physical(scale),
            placed.to_f64().to_physical(scale).to_i32_round(),
            zoom,
        )
    };
    let span = Point::<i32, Logical>::from((area.size.w, area.size.h));
    (
        corner(area.loc, origin),
        corner(area.loc + span, origin + span.to_f64()),
    )
}

/// Drop-in replacement for `smithay::backend::renderer::element::utils::RescaleRenderElement`
/// that uses pixel-snapped corner rounding (see [`corner_round_rect`]).
///
/// Used wherever a hard edge must land on the same pixel as its neighbors
/// (window surfaces, decorations, suspended chrome); shadows keep smithay's
/// default wrapper because their rasterized edges are soft.
///
/// `offset` and `far_offset` move the rounded result's near and far corners by
/// whole device px, so a placement's elements all land on the device grid
/// together (see [`OutputRenderElements::nudge`]).
#[derive(Debug)]
pub struct PixelSnapRescaleElement<E> {
    element: E,
    origin: Point<i32, Physical>,
    scale: Scale<f64>,
    offset: Point<i32, Physical>,
    far_offset: Point<i32, Physical>,
}

impl<E: Element> PixelSnapRescaleElement<E> {
    pub fn from_element(
        element: E,
        origin: Point<i32, Physical>,
        scale: impl Into<Scale<f64>>,
    ) -> Self {
        Self {
            element,
            origin,
            scale: scale.into(),
            offset: Point::default(),
            far_offset: Point::default(),
        }
    }
}

impl<E> PixelSnapRescaleElement<E> {
    pub fn nudge(&mut self, by: Point<i32, Physical>) {
        self.nudge_corners(by, by);
    }

    /// Move the near and far corners apart, for a background chunk whose edges
    /// it shares with its neighbours (see [`chunk_zoom_offsets`]).
    pub fn nudge_corners(&mut self, near: Point<i32, Physical>, far: Point<i32, Physical>) {
        self.offset += near;
        self.far_offset += far;
    }
}

impl<E: Element> Element for PixelSnapRescaleElement<E> {
    fn id(&self) -> &smithay::backend::renderer::element::Id {
        self.element.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.element.current_commit()
    }

    fn src(&self) -> Rectangle<f64, smithay::utils::Buffer> {
        self.element.src()
    }

    fn transform(&self) -> Transform {
        self.element.transform()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        let mut geo = self.element.geometry(scale);
        geo.loc -= self.origin;
        let mut out = corner_round_rect(geo.to_f64(), self.scale);
        out.loc += self.origin + self.offset;
        let stretch = self.far_offset - self.offset;
        out.size.w = (out.size.w + stretch.x).max(0);
        out.size.h = (out.size.h + stretch.y).max(0);
        out
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        // Conservative damage: over-expand rather than under-expand so repaints
        // never miss pixels. Matches smithay's RescaleRenderElement behavior.
        self.element
            .damage_since(scale, commit)
            .into_iter()
            .map(|rect| rect.to_f64().upscale(self.scale).to_i32_up())
            .collect()
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // Opaque regions must be conservative in the OTHER direction: never
        // claim a pixel is opaque unless it fully is. Shrink inward so the
        // fringe isn't mistakenly marked opaque.
        self.element
            .opaque_regions(scale)
            .into_iter()
            .map(|rect| {
                let x0 = ((rect.loc.x as f64) * self.scale.x).ceil() as i32;
                let y0 = ((rect.loc.y as f64) * self.scale.y).ceil() as i32;
                let x1 = (((rect.loc.x + rect.size.w) as f64) * self.scale.x).floor() as i32;
                let y1 = (((rect.loc.y + rect.size.h) as f64) * self.scale.y).floor() as i32;
                Rectangle::new(
                    Point::from((x0, y0)),
                    Size::from(((x1 - x0).max(0), (y1 - y0).max(0))),
                )
            })
            // smithay's damage tracker doesn't clip them to the element, so one
            // whose corners close in clips them to what it draws.
            .filter_map(|rect| {
                if self.far_offset == self.offset {
                    Some(rect)
                } else {
                    rect.intersection(Rectangle::from_size(self.geometry(scale).size))
                }
            })
            // An empty rect doesn't overlap itself, so smithay's damage tracker
            // never sees it as still covered and re-adds it as damage every frame.
            // As a plane damage clip it then fails the whole atomic commit.
            .filter(|rect| !rect.is_empty())
            .collect()
    }

    fn alpha(&self) -> f32 {
        self.element.alpha()
    }

    fn kind(&self) -> Kind {
        self.element.kind()
    }

    fn is_framebuffer_effect(&self) -> bool {
        self.element.is_framebuffer_effect()
    }
}

impl<E: RenderElement<GlesRenderer>> RenderElement<GlesRenderer> for PixelSnapRescaleElement<E> {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        self.element
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }

    #[inline]
    fn underlying_storage(&self, renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        self.element.underlying_storage(renderer)
    }

    fn capture_framebuffer(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        cache: &smithay::utils::user_data::UserDataMap,
    ) -> Result<(), GlesError> {
        self.element.capture_framebuffer(frame, src, dst, cache)
    }
}

/// Stretches an element into `dst` instead of the rect its own rounding would
/// produce — normally [`painted_rect`] of the same logical rect the window's
/// border uses, so a title bar or body fill ends where the content does rather
/// than on top of the border's inner stroke.
///
/// Stretches rather than crops so the element's own rounded corners stay
/// centred on the border's arc; decoration buffers are supersampled, so the
/// resampling isn't visible, and a shader fill draws at whatever it is
/// stretched to.
///
/// Damage and opaque regions are the wrapped element's, rebased by its own
/// offset from `dst`: right for an element placed at `dst` (give or take its
/// rounding), and only harmless for one placed elsewhere if it never reports
/// either — as the stand-in body fill, which sits at the origin and is rebuilt
/// rather than changed.
#[derive(Debug)]
pub struct TrimmedElement<E> {
    element: E,
    dst: Rectangle<i32, Physical>,
}

impl<E: Element> TrimmedElement<E> {
    pub fn from_element(element: E, dst: Rectangle<i32, Physical>) -> Self {
        Self { element, dst }
    }
}

impl<E: Element> Element for TrimmedElement<E> {
    fn id(&self) -> &Id {
        self.element.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.element.current_commit()
    }

    fn src(&self) -> Rectangle<f64, smithay::utils::Buffer> {
        self.element.src()
    }

    fn transform(&self) -> Transform {
        self.element.transform()
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.dst
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        // Rebased onto `dst`, not clipped to it: over-damaging by the trimmed
        // sliver only costs a repaint.
        let offset = self.element.geometry(scale).loc - self.dst.loc;
        self.element
            .damage_since(scale, commit)
            .into_iter()
            .map(|mut rect| {
                rect.loc += offset;
                rect
            })
            .collect()
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // The damage tracker translates opaque regions by `geometry().loc` but
        // never clips them to it, so an untrimmed region would keep claiming
        // the pixels this element no longer covers.
        let inner = self.element.geometry(scale);
        self.element
            .opaque_regions(scale)
            .into_iter()
            .filter_map(|mut rect| {
                rect.loc += inner.loc;
                let mut clipped = rect.intersection(self.dst)?;
                clipped.loc -= self.dst.loc;
                Some(clipped)
            })
            .collect()
    }

    fn alpha(&self) -> f32 {
        self.element.alpha()
    }

    fn kind(&self) -> Kind {
        self.element.kind()
    }

    fn is_framebuffer_effect(&self) -> bool {
        self.element.is_framebuffer_effect()
    }
}

impl<E: RenderElement<GlesRenderer>> RenderElement<GlesRenderer> for TrimmedElement<E> {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        self.element
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }

    #[inline]
    fn underlying_storage(&self, renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        self.element.underlying_storage(renderer)
    }

    fn capture_framebuffer(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        cache: &smithay::utils::user_data::UserDataMap,
    ) -> Result<(), GlesError> {
        self.element.capture_framebuffer(frame, src, dst, cache)
    }
}

impl<'render, E> RenderElement<MultiGpuRenderer<'render>> for PixelSnapRescaleElement<E>
where
    E: RenderElement<MultiGpuRenderer<'render>>,
{
    fn draw(
        &self,
        frame: &mut MultiGpuFrame<'render, '_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), MultiGpuRendererError<'render>> {
        self.element
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }

    #[inline]
    fn underlying_storage(
        &self,
        renderer: &mut MultiGpuRenderer<'render>,
    ) -> Option<UnderlyingStorage<'_>> {
        self.element.underlying_storage(renderer)
    }

    fn capture_framebuffer(
        &self,
        frame: &mut MultiGpuFrame<'render, '_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        cache: &smithay::utils::user_data::UserDataMap,
    ) -> Result<(), MultiGpuRendererError<'render>> {
        self.element.capture_framebuffer(frame, src, dst, cache)
    }
}

impl<'render, E> RenderElement<MultiGpuRenderer<'render>> for TrimmedElement<E>
where
    E: RenderElement<MultiGpuRenderer<'render>>,
{
    fn draw(
        &self,
        frame: &mut MultiGpuFrame<'render, '_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), MultiGpuRendererError<'render>> {
        self.element
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }

    #[inline]
    fn underlying_storage(
        &self,
        renderer: &mut MultiGpuRenderer<'render>,
    ) -> Option<UnderlyingStorage<'_>> {
        self.element.underlying_storage(renderer)
    }

    fn capture_framebuffer(
        &self,
        frame: &mut MultiGpuFrame<'render, '_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        cache: &smithay::utils::user_data::UserDataMap,
    ) -> Result<(), MultiGpuRendererError<'render>> {
        self.element.capture_framebuffer(frame, src, dst, cache)
    }
}

/// Moves an element by whole device px and passes everything else through,
/// for the elements of a placement that are not pixel-snapped (the border and
/// the shadow). Damage and opaque regions are element-local, so they follow
/// without change.
#[derive(Debug)]
pub struct Nudged<E> {
    element: E,
    offset: Point<i32, Physical>,
}

impl<E> Nudged<E> {
    pub fn new(element: E) -> Self {
        Self {
            element,
            offset: Point::default(),
        }
    }

    pub fn nudge(&mut self, by: Point<i32, Physical>) {
        self.offset += by;
    }
}

impl<E: Element> Element for Nudged<E> {
    fn id(&self) -> &Id {
        self.element.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.element.current_commit()
    }

    fn src(&self) -> Rectangle<f64, smithay::utils::Buffer> {
        self.element.src()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        let mut geo = self.element.geometry(scale);
        geo.loc += self.offset;
        geo
    }

    fn transform(&self) -> Transform {
        self.element.transform()
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.element.damage_since(scale, commit)
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        self.element.opaque_regions(scale)
    }

    fn alpha(&self) -> f32 {
        self.element.alpha()
    }

    fn kind(&self) -> Kind {
        self.element.kind()
    }

    fn is_framebuffer_effect(&self) -> bool {
        self.element.is_framebuffer_effect()
    }
}

impl<E: RenderElement<GlesRenderer>> RenderElement<GlesRenderer> for Nudged<E> {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        self.element
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }

    #[inline]
    fn underlying_storage(&self, renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        self.element.underlying_storage(renderer)
    }

    fn capture_framebuffer(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        cache: &smithay::utils::user_data::UserDataMap,
    ) -> Result<(), GlesError> {
        self.element.capture_framebuffer(frame, src, dst, cache)
    }
}

impl<'render, E> RenderElement<MultiGpuRenderer<'render>> for Nudged<E>
where
    E: RenderElement<MultiGpuRenderer<'render>>,
{
    fn draw(
        &self,
        frame: &mut MultiGpuFrame<'render, '_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), MultiGpuRendererError<'render>> {
        self.element
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }

    #[inline]
    fn underlying_storage(
        &self,
        renderer: &mut MultiGpuRenderer<'render>,
    ) -> Option<UnderlyingStorage<'_>> {
        self.element.underlying_storage(renderer)
    }

    fn capture_framebuffer(
        &self,
        frame: &mut MultiGpuFrame<'render, '_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        cache: &smithay::utils::user_data::UserDataMap,
    ) -> Result<(), MultiGpuRendererError<'render>> {
        self.element.capture_framebuffer(frame, src, dst, cache)
    }
}

/// Per-window affine transform applied on top of the camera zoom, so the
/// canvas transform and the window-local lifecycle/geometry animation stay
/// independent. `origin` and `offset` are physical; `scale` is the visual
/// stretch. Wraps the already-zoomed element.
#[derive(Debug)]
pub struct WindowTransformElement<E> {
    element: E,
    origin: Point<f64, Physical>,
    offset: Point<f64, Physical>,
    scale: Scale<f64>,
}

impl<E> WindowTransformElement<E> {
    pub fn new(
        element: E,
        origin: Point<f64, Physical>,
        offset: Point<f64, Physical>,
        scale: Scale<f64>,
    ) -> Self {
        Self {
            element,
            origin,
            offset,
            scale,
        }
    }

    pub fn element_mut(&mut self) -> &mut E {
        &mut self.element
    }

    fn transform_rect(&self, rect: Rectangle<i32, Physical>) -> Rectangle<i32, Physical> {
        let x0 = self.origin.x + (rect.loc.x as f64 - self.origin.x) * self.scale.x + self.offset.x;
        let y0 = self.origin.y + (rect.loc.y as f64 - self.origin.y) * self.scale.y + self.offset.y;
        let x1 = self.origin.x
            + ((rect.loc.x + rect.size.w) as f64 - self.origin.x) * self.scale.x
            + self.offset.x;
        let y1 = self.origin.y
            + ((rect.loc.y + rect.size.h) as f64 - self.origin.y) * self.scale.y
            + self.offset.y;
        Rectangle::new(
            Point::from((x0.round() as i32, y0.round() as i32)),
            Size::from((
                (x1.round() as i32 - x0.round() as i32).max(0),
                (y1.round() as i32 - y0.round() as i32).max(0),
            )),
        )
    }
}

impl<E: Element> Element for WindowTransformElement<E> {
    fn id(&self) -> &Id {
        self.element.id()
    }
    fn current_commit(&self) -> CommitCounter {
        self.element.current_commit()
    }
    fn src(&self) -> Rectangle<f64, smithay::utils::Buffer> {
        self.element.src()
    }
    fn transform(&self) -> Transform {
        self.element.transform()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.transform_rect(self.element.geometry(scale))
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        // Element-relative damage upscaled by the local stretch; the damage
        // tracker's geometry/alpha diffing supplies the per-frame motion damage.
        self.element
            .damage_since(scale, commit)
            .into_iter()
            .map(|rect| rect.to_f64().upscale(self.scale).to_i32_up())
            .collect()
    }
    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // Animated alpha and fractional transforms make conservative opaque
        // tracking safer than a small occlusion optimization.
        OpaqueRegions::default()
    }
    fn alpha(&self) -> f32 {
        self.element.alpha()
    }
    fn kind(&self) -> Kind {
        self.element.kind()
    }
}

impl<E: RenderElement<GlesRenderer>> RenderElement<GlesRenderer> for WindowTransformElement<E> {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        self.element
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }

    fn underlying_storage(&self, renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        self.element.underlying_storage(renderer)
    }
}

impl<'render, E> RenderElement<MultiGpuRenderer<'render>> for WindowTransformElement<E>
where
    E: RenderElement<MultiGpuRenderer<'render>>,
{
    fn draw(
        &self,
        frame: &mut MultiGpuFrame<'render, '_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), MultiGpuRendererError<'render>> {
        self.element
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }

    fn underlying_storage(
        &self,
        renderer: &mut MultiGpuRenderer<'render>,
    ) -> Option<UnderlyingStorage<'_>> {
        self.element.underlying_storage(renderer)
    }
}

drift_render_elements! {
    OutputRenderElements<R> => {
        Background = GlesBridge<RescaleRenderElement<PixelShaderElement>>,
        TileBg = RescaleRenderElement<TileShaderElement>,
        // PixelSnap (not Rescale): chunks need a shared rounding anchor to meet
        // at pixel-consistent edges at fractional zoom.
        TileBgChunk = PixelSnapRescaleElement<TileShaderElement>,
        WallpaperBg = TileShaderElement,
        Decoration = PixelSnapRescaleElement<MemoryRenderBufferRenderElement<R>>,
        // Chrome bordering window content (title bar, stand-in body) is trimmed to
        // the painted rect; the error bar and viewport outlines border nothing and
        // stay untrimmed.
        TrimmedDecoration = PixelSnapRescaleElement<TrimmedElement<MemoryRenderBufferRenderElement<R>>>,
        TrimmedFill = PixelSnapRescaleElement<TrimmedElement<GlesBridge<PixelShaderElement>>>,
        Window = PixelSnapRescaleElement<WaylandSurfaceRenderElement<R>>,
        CsdWindow = PixelSnapRescaleElement<RoundedCornerElement<R>>,
        AnimatedDecoration = WindowTransformElement<PixelSnapRescaleElement<MemoryRenderBufferRenderElement<R>>>,
        AnimatedTrimmedDecoration = WindowTransformElement<PixelSnapRescaleElement<TrimmedElement<MemoryRenderBufferRenderElement<R>>>>,
        AnimatedTrimmedFill = WindowTransformElement<PixelSnapRescaleElement<TrimmedElement<GlesBridge<PixelShaderElement>>>>,
        AnimatedWindow = WindowTransformElement<PixelSnapRescaleElement<WaylandSurfaceRenderElement<R>>>,
        AnimatedCsdWindow = WindowTransformElement<PixelSnapRescaleElement<RoundedCornerElement<R>>>,
        // Border and shadow.
        Chrome = Nudged<GlesBridge<RescaleRenderElement<PixelShaderElement>>>,
        AnimatedChrome = WindowTransformElement<Nudged<GlesBridge<RescaleRenderElement<PixelShaderElement>>>>,
        ClosingWindow = WindowTransformElement<GlesBridge<TextureRenderElement<GlesTexture>>>,
        ClosingSnapshot = WindowTransformElement<TrimmedElement<GlesBridge<TextureRenderElement<GlesTexture>>>>,
        Layer = WaylandSurfaceRenderElement<R>,
        Cursor = MemoryRenderBufferRenderElement<R>,
        CursorSurface = Wrap<WaylandSurfaceRenderElement<R>>,
        Blur = GlesBridge<TextureRenderElement<GlesTexture>>,
        // The canvas line and the void beyond it.
        Solid = SolidColorRenderElement,
    }
}

impl<R: DriftRenderer> OutputRenderElements<R> {
    /// Moves one element of a placement's run by `by` whole device px after
    /// the zoom, so every part of the placement keeps its relation to the
    /// others. An animated element moves under its transform, whose origin is
    /// exact already. What no placement pushes, or what is placed exactly
    /// already (closing snapshots, resize overlays), stays put.
    pub fn nudge(&mut self, by: Point<i32, Physical>) {
        match self {
            Self::TileBgChunk(e) => e.nudge(by),
            Self::Decoration(e) => e.nudge(by),
            Self::TrimmedDecoration(e) => e.nudge(by),
            Self::TrimmedFill(e) => e.nudge(by),
            Self::Window(e) => e.nudge(by),
            Self::CsdWindow(e) => e.nudge(by),
            Self::Chrome(e) => e.nudge(by),
            Self::AnimatedDecoration(e) => e.element_mut().nudge(by),
            Self::AnimatedTrimmedDecoration(e) => e.element_mut().nudge(by),
            Self::AnimatedTrimmedFill(e) => e.element_mut().nudge(by),
            Self::AnimatedWindow(e) => e.element_mut().nudge(by),
            Self::AnimatedCsdWindow(e) => e.element_mut().nudge(by),
            Self::AnimatedChrome(e) => e.element_mut().nudge(by),
            Self::Background(_)
            | Self::TileBg(_)
            | Self::WallpaperBg(_)
            | Self::ClosingWindow(_)
            | Self::ClosingSnapshot(_)
            | Self::Layer(_)
            | Self::Cursor(_)
            | Self::CursorSurface(_)
            | Self::Blur(_)
            | Self::Solid(_) => {}
        }
    }
}

/// What the corner-clip shader needs to clip one element, besides its radii.
pub(super) struct ClipUniforms {
    /// Buffer UV to the clip rect's normalized `[0, 1]`, column-major.
    pub input_to_geo: [f32; 9],
    /// `(min_u, min_v, max_u, max_v)` of the buffer UV the shader samples.
    pub sample_bounds: [f32; 4],
    /// The clip rect as drawn, post-zoom physical.
    pub clip: Rectangle<i32, Physical>,
}

/// The texels a surface `size` logical px big paints of its buffer, `texels`
/// big. A client told a fractional scale, a whole 120th, gets `size × scale`
/// texels rounded half up and leaves the far one blank when that lands on half
/// a texel. Its scale is the 120th nearest `texels / size`, which is exact past
/// 120 px; under that a tie can't be told apart, and the buffer counts whole.
fn painted_texels(
    size: Size<i32, Logical>,
    texels: Size<i32, smithay::utils::Buffer>,
) -> Size<i32, smithay::utils::Buffer> {
    let axis = |size: i32, texels: i32| {
        let (size, texels) = (i64::from(size.max(1)), i64::from(texels));
        let scale_120 = (240 * texels + size) / (2 * size);
        texels - i64::from(size * scale_120 == 120 * texels - 60)
    };
    Size::from((axis(size.w, texels.w) as i32, axis(size.h, texels.h) as i32))
}

/// The [`ClipUniforms`] of an element whose pre-zoom physical rect is `elem`,
/// clipped to the pre-zoom `painted` rect, drawn at `zoom`, and sampling `src`
/// of a buffer `texels` big, of which the client paints the first `drawn`.
///
/// The mapping is built from both rects as drawn, each rounded corner by
/// corner as [`PixelSnapRescaleElement`] rounds the element and the border
/// rounds its inner edge, so the content's edge on screen is the ring's.
pub(super) fn clip_uniforms(
    elem: Rectangle<i32, Physical>,
    painted: Rectangle<i32, Physical>,
    zoom: f64,
    src: Rectangle<f64, smithay::utils::Buffer>,
    texels: Size<i32, smithay::utils::Buffer>,
    drawn: Size<i32, smithay::utils::Buffer>,
    y_inverted: bool,
) -> ClipUniforms {
    let elem_geo = corner_round_rect(elem.to_f64(), Scale::from(zoom));
    let geo = corner_round_rect(painted.to_f64(), Scale::from(zoom));

    // The element's offset inside the geometry, taken before narrowing:
    // both positions can lie past 2^24 px from the view, where f32 no
    // longer holds every whole pixel and the offset would round away.
    let elem_off_x = (i64::from(elem_geo.loc.x) - i64::from(geo.loc.x)) as f32;
    let elem_off_y = (i64::from(elem_geo.loc.y) - i64::from(geo.loc.y)) as f32;
    let elem_w = elem_geo.size.w.max(1) as f32;
    let elem_h = elem_geo.size.h.max(1) as f32;

    let geo_w = geo.size.w.max(1) as f32;
    let geo_h = geo.size.h.max(1) as f32;

    let buf_w = (texels.w.max(1)) as f32;
    let buf_h = (texels.h.max(1)) as f32;

    let src_x = src.loc.x as f32;
    let src_y = src.loc.y as f32;
    let src_w = (src.size.w.max(1.0)) as f32;
    let src_h = (src.size.h.max(1.0)) as f32;

    // Combined matrix: buffer_uv → geometry-normalized [0,1]².
    //   uv → (uv * buf - src_loc) / src           (undo viewporter)
    //      → src_uv * elem / geo + (elem_loc - geo_loc) / geo
    let sx = (buf_w / src_w) * (elem_w / geo_w);
    let sy = (buf_h / src_h) * (elem_h / geo_h);
    let tx = -(src_x / src_w) * (elem_w / geo_w) + elem_off_x / geo_w;
    let ty = -(src_y / src_h) * (elem_h / geo_h) + elem_off_y / geo_h;

    // smithay hands the shader `1 - v` for a y-inverted texture, so the
    // mapping takes `v` back out of it before scaling.
    // Column-major 3x3: cols stored back-to-back.
    let input_to_geo: [f32; 9] = if y_inverted {
        [sx, 0.0, 0.0, 0.0, -sy, 0.0, tx, sy + ty, 1.0]
    } else {
        [sx, 0.0, 0.0, 0.0, sy, 0.0, tx, ty, 1.0]
    };

    // The painted rect's span of the buffer, in UV. Linear filtering past it
    // would blend in what lies beyond: the client's own shadow, or the blank
    // texel a client leaves past an edge on half a px. The bounds stop half a
    // texel in, or, for a buffer coarser than the output, at the last sample
    // an unzoomed frame takes, so nothing at 100% moves. Where the painted
    // rect ends inside the element, the far bound stops at the last texel
    // drawn too: a buffer drawn to another scale than the output's, or placed
    // off the whole px, can have its blank texel inside the painted rect.
    let span = |src_loc: f64,
                src_len: f64,
                elem: (i32, i32),
                painted: (i32, i32),
                buf: i32,
                drawn: i32| {
        let per_px = src_len / f64::from(elem.1.max(1));
        let inset = 0.5 * per_px.min(1.0);
        let at = |px: i64| src_loc + (px - i64::from(elem.0)) as f64 * per_px;
        let painted_end = i64::from(painted.0) + i64::from(painted.1);
        let lo = at(i64::from(painted.0)) + inset;
        let mut hi = at(painted_end) - inset;
        if drawn < buf && painted_end <= i64::from(elem.0) + i64::from(elem.1) {
            hi = hi.min(f64::from(drawn) - 0.5);
        }
        let hi = hi.max(lo);
        let buf = f64::from(buf.max(1));
        (lo / buf, hi / buf)
    };
    let (u0, u1) = span(
        src.loc.x,
        src.size.w,
        (elem.loc.x, elem.size.w),
        (painted.loc.x, painted.size.w),
        texels.w,
        drawn.w,
    );
    let (v0, v1) = span(
        src.loc.y,
        src.size.h,
        (elem.loc.y, elem.size.h),
        (painted.loc.y, painted.size.h),
        texels.h,
        drawn.h,
    );
    let (v0, v1) = if y_inverted {
        (1.0 - v1, 1.0 - v0)
    } else {
        (v0, v1)
    };

    ClipUniforms {
        input_to_geo,
        sample_bounds: [u0 as f32, v0 as f32, u1 as f32, v1 as f32],
        clip: geo,
    }
}

/// Wraps a `WaylandSurfaceRenderElement` and clips it to a rounded-rectangle
/// geometry shared by all elements of the same window. Every surface of a
/// window (toplevel + subsurfaces) is wrapped, so the clip applies uniformly
/// even when the client renders content into a subsurface (Firefox, apps
/// with HW-accelerated video/GL).
///
/// Storage:
/// - `geometry` is in screen-logical pre-zoom coords (output-relative),
///   same coord space as the element location passed at build time.
/// - `corner_radius` is `(top_left, top_right, bottom_right, bottom_left)`
///   in logical pixels (matches the `geo_size` uniform units; the shader
///   multiplies both against `aa_scale` for the AA band).
/// - `output_scale` feeds `inner.geometry(scale)` at draw time to get the
///   element's pre-zoom physical rect in the same space as [`painted_rect`]
///   of `geometry`.
/// - `zoom` rounds both rects onto the screen as they are drawn, which is
///   what the clip boundary follows (see `clip_uniforms`), and with
///   `output_scale` gives the shader's `aa_scale`, keeping the AA band ~1
///   output pixel wide at any canvas zoom.
pub struct RoundedCornerElement<R: DriftRenderer> {
    inner: WaylandSurfaceRenderElement<R>,
    shader: GlesTexProgram,
    geometry: Rectangle<f64, Logical>,
    corner_radius: [f32; 4],
    output_scale: f64,
    zoom: f64,
}

impl<R: DriftRenderer> RoundedCornerElement<R> {
    pub fn new(
        inner: WaylandSurfaceRenderElement<R>,
        shader: GlesTexProgram,
        geometry: Rectangle<f64, Logical>,
        corner_radius: [f32; 4],
        output_scale: f64,
        zoom: f64,
    ) -> Self {
        Self {
            inner,
            shader,
            geometry,
            corner_radius,
            output_scale,
            zoom,
        }
    }

    fn has_rounding(&self) -> bool {
        self.corner_radius.iter().any(|r| *r > 0.0)
    }

    /// Per-corner square cut-out rects in geometry-local physical pixels at
    /// the given scale. Used for `opaque_regions`; +1 pixel covers the
    /// smoothstep fringe so we never claim a fading pixel as opaque.
    /// Zero-radius corners produce zero-sized rects (no cut).
    fn corner_cutouts(&self, scale: Scale<f64>) -> [Rectangle<i32, Physical>; 4] {
        let geo = painted_rect(self.geometry, scale);
        let r_px = |r: f32| {
            if r <= 0.0 {
                0
            } else {
                (r as f64 * scale.x).ceil() as i32 + 1
            }
        };
        let (w, h) = (geo.size.w, geo.size.h);
        let rtl = r_px(self.corner_radius[0]);
        let rtr = r_px(self.corner_radius[1]);
        let rbr = r_px(self.corner_radius[2]);
        let rbl = r_px(self.corner_radius[3]);
        [
            Rectangle::new((0, 0).into(), (rtl, rtl).into()),
            Rectangle::new((w - rtr, 0).into(), (rtr, rtr).into()),
            Rectangle::new((w - rbr, h - rbr).into(), (rbr, rbr).into()),
            Rectangle::new((0, h - rbl).into(), (rbl, rbl).into()),
        ]
    }

    /// `y_inverted` is the drawn texture's, which only the frame's own
    /// renderer can read.
    fn compute_uniforms(&self, y_inverted: bool) -> Vec<Uniform<'static>> {
        // geo_size/corner_radius uniforms must be in logical pixels to pair
        // with `aa_scale = output_scale * zoom`, so the shader's AA band lands
        // at one output pixel.
        let scale = Scale::from(self.output_scale);
        let aa_scale = (self.output_scale * self.zoom) as f32;
        let texels = match self.inner.texture() {
            WaylandSurfaceTexture::Texture(texture) => texture.size(),
            WaylandSurfaceTexture::SolidColor(_) => Size::from((1, 1)),
        };
        let src = self.inner.src();
        // A client cropping its buffer drew it to no scale of the surface.
        let drawn = if src == Rectangle::from_size(texels.to_f64()) {
            painted_texels(self.inner.view().dst, texels)
        } else {
            texels
        };
        let clip = clip_uniforms(
            self.inner.geometry(scale),
            painted_rect(self.geometry, scale),
            self.zoom,
            src,
            texels,
            drawn,
            y_inverted,
        );

        // Logical size of the painted rect, not of `self.geometry`, so the clip
        // arc and the border's arc share a centre.
        let geo_size_logical = (
            clip.clip.size.w as f32 / aa_scale,
            clip.clip.size.h as f32 / aa_scale,
        );

        vec![
            Uniform::new("aa_scale", aa_scale),
            Uniform::new("geo_size", geo_size_logical),
            Uniform::new(
                "corner_radius",
                (
                    self.corner_radius[0],
                    self.corner_radius[1],
                    self.corner_radius[2],
                    self.corner_radius[3],
                ),
            ),
            Uniform::new(
                "input_to_geo",
                UniformValue::Matrix3x3 {
                    matrices: vec![clip.input_to_geo],
                    transpose: false,
                },
            ),
            Uniform::new("sample_bounds", clip.sample_bounds),
        ]
    }
}

impl<R: DriftRenderer> Element for RoundedCornerElement<R> {
    fn id(&self) -> &Id {
        self.inner.id()
    }
    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }
    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }
    fn src(&self) -> Rectangle<f64, smithay::utils::Buffer> {
        self.inner.src()
    }
    fn transform(&self) -> Transform {
        self.inner.transform()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        // Damage intersected with the clipped region: pixels outside geometry
        // are zeroed by the shader, so damage there can never change output.
        let damage = self.inner.damage_since(scale, commit);
        let mut geo = painted_rect(self.geometry, scale);
        geo.loc -= self.geometry(scale).loc;
        damage
            .into_iter()
            .filter_map(|rect| rect.intersection(geo))
            .collect()
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        let regions = self.inner.opaque_regions(scale);
        if regions.is_empty() {
            return regions;
        }
        // Translate geometry rect to be relative to the element's origin
        // (opaque_regions are element-local in smithay's convention).
        let mut geo = painted_rect(self.geometry, scale);
        geo.loc -= self.geometry(scale).loc;
        // GTK4 mis-reports the full surface as opaque even though the rim
        // column has partial alpha from anti-aliased GSK rasterization;
        // smithay's no-blend path then writes those PMA values to the
        // framebuffer raw, producing a 1-px dark line at the right/bottom
        // edge. Shrink the opaque region by 1 physical pixel on every side
        // so the rim always alpha-blends.
        if geo.size.w > 2 && geo.size.h > 2 {
            geo.loc.x += 1;
            geo.loc.y += 1;
            geo.size.w -= 2;
            geo.size.h -= 2;
        } else {
            return OpaqueRegions::default();
        }
        let clipped: Vec<_> = regions
            .into_iter()
            .filter_map(|rect| rect.intersection(geo))
            .collect();
        if clipped.is_empty() || !self.has_rounding() {
            return clipped.into_iter().collect();
        }
        // Subtract the rounded-corner square cutouts (in geometry-local
        // coords) offset into element-local coords.
        let offset = geo.loc;
        let corners: Vec<Rectangle<i32, Physical>> = self
            .corner_cutouts(scale)
            .into_iter()
            .map(|mut r| {
                r.loc += offset;
                r
            })
            .collect();
        Rectangle::subtract_rects_many(clipped, corners)
            .into_iter()
            .collect()
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl RenderElement<GlesRenderer> for RoundedCornerElement<GlesRenderer> {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        user_data: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), GlesError> {
        // The input_to_geo math doesn't compensate for non-identity buffer
        // transforms. For rotated/flipped surfaces we'd clip against the
        // wrong edges — fall back to the default tex program so at least
        // the content is visible. No driftwm-supported client sets this
        // today; if one starts to, extend `compute_uniforms` with a
        // transform-aware UV→geo matrix.
        if self.inner.transform() != Transform::Normal {
            return self
                .inner
                .draw(frame, src, dst, damage, opaque_regions, user_data);
        }
        let y_inverted = matches!(
            self.inner.texture(),
            WaylandSurfaceTexture::Texture(texture) if texture.is_y_inverted()
        );
        frame.override_default_tex_program(self.shader.clone(), self.compute_uniforms(y_inverted));
        let result = self
            .inner
            .draw(frame, src, dst, damage, opaque_regions, user_data);
        frame.clear_tex_program_override();
        result
    }

    fn underlying_storage(&self, renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        self.inner.underlying_storage(renderer)
    }
}

// Multi-GPU path: the corner-clip shader override lives on the underlying
// GlesFrame; the surface itself draws through the MultiFrame (which renders on
// the primary GPU and PRIME-copies to scanout). Set the override on the bridged
// GlesFrame, then draw the inner element on the MultiFrame so the override
// applies, and clear it afterwards.
impl<'render> RenderElement<MultiGpuRenderer<'render>>
    for RoundedCornerElement<MultiGpuRenderer<'render>>
{
    fn draw(
        &self,
        frame: &mut MultiGpuFrame<'render, '_, '_>,
        src: Rectangle<f64, smithay::utils::Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        user_data: Option<&smithay::utils::user_data::UserDataMap>,
    ) -> Result<(), MultiGpuRendererError<'render>> {
        if self.inner.transform() != Transform::Normal {
            return self
                .inner
                .draw(frame, src, dst, damage, opaque_regions, user_data);
        }
        // The render GPU's texture of the buffer, the one this frame samples.
        let y_inverted = match self.inner.texture() {
            WaylandSurfaceTexture::Texture(texture) => texture
                .get::<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>(
                    &frame.as_gles_frame().context_id(),
                )
                .is_some_and(|texture| texture.is_y_inverted()),
            WaylandSurfaceTexture::SolidColor(_) => false,
        };
        frame
            .as_gles_frame()
            .override_default_tex_program(self.shader.clone(), self.compute_uniforms(y_inverted));
        let result = self
            .inner
            .draw(frame, src, dst, damage, opaque_regions, user_data);
        frame.as_gles_frame().clear_tex_program_override();
        result
    }

    fn underlying_storage(
        &self,
        renderer: &mut MultiGpuRenderer<'render>,
    ) -> Option<UnderlyingStorage<'_>> {
        self.inner.underlying_storage(renderer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::backend::renderer::damage::OutputDamageTracker;

    fn logical(x: f64, y: f64, w: f64, h: f64) -> Rectangle<f64, Logical> {
        Rectangle::new(Point::from((x, y)), Size::from((w, h)))
    }

    #[test]
    fn painted_rect_matches_rounding_off_a_tie() {
        for (rect, scale) in [
            (logical(10.0, 20.0, 100.0, 50.0), 2.0),
            (logical(10.0, 20.0, 1692.0, 1052.0), 1.5),
            (logical(0.0, 0.0, 203.0, 203.0), 1.25),
        ] {
            let scale = Scale::from(scale);
            let rounded: Rectangle<i32, Physical> = rect.to_physical_precise_round(scale);
            assert_eq!(painted_rect(rect, scale), rounded, "{rect:?} at {scale:?}");
        }
    }

    #[test]
    fn painted_rect_rounds_a_tie_down_and_the_origin_normally() {
        let rect = logical(10.6, 10.4, 1693.0, 1053.0);
        let scale = Scale::from(1.5);
        let rounded: Rectangle<i32, Physical> = rect.to_physical_precise_round(scale);

        let painted = painted_rect(rect, scale);
        assert_eq!(painted.loc, rounded.loc);
        assert_eq!(painted.size, Size::from((2539, 1579)));
        assert_eq!(rounded.size, Size::from((2540, 1580)));

        assert_eq!(
            painted_rect(rect, Scale::from(1.0)).loc,
            Point::from((11, 10))
        );
    }

    #[test]
    fn painted_rect_epsilon_survives_float_noise() {
        // The mathematical tie 215 * 1.1 = 236.5 is not what f64 computes, so
        // the naive form rounds it up.
        assert_eq!((215.0f64 * 1.1 - 0.5).ceil() as i32, 237);
        assert_eq!(
            painted_rect(logical(0.0, 0.0, 215.0, 215.0), Scale::from(1.1))
                .size
                .w,
            236
        );
    }

    #[test]
    fn painted_rect_of_an_ssd_body_keeps_the_bar_band_whole() {
        let scale = Scale::from(1.5);
        let bar = 60.0 / 1.5;
        let painted = painted_rect(logical(10.6, 10.4 - bar, 1693.0, 1053.0 + bar), scale);
        let content_top = (10.4f64 * 1.5).round() as i32;
        assert_eq!(painted.loc.y, content_top - 60);
        assert_eq!(painted.loc.y + painted.size.h, content_top + 1579);
    }

    /// The pre-zoom physical rect smithay gives a surface `size` big placed at
    /// `loc`: its origin rounded, its far edge rounded from the exact extent.
    fn surface_rect(
        loc: Point<f64, Logical>,
        size: Size<f64, Logical>,
        scale: Scale<f64>,
    ) -> Rectangle<i32, Physical> {
        let origin: Point<i32, Physical> = loc.to_physical_precise_round(scale);
        let far = (size.to_physical(scale).to_point() + origin.to_f64()).to_i32_round();
        Rectangle::new(origin, (far - origin).to_size())
    }

    /// A window whose geometry sits `margin` inside its surface at `loc`, its
    /// client drawing `density` texels per logical px: the surface's pre-zoom
    /// rect, its geometry, and its buffer's size.
    fn clipped_window(
        loc: Point<f64, Logical>,
        margin: i32,
        size: (i32, i32),
        scale: Scale<f64>,
        density: f64,
    ) -> (
        Rectangle<i32, Physical>,
        Rectangle<f64, Logical>,
        Size<i32, smithay::utils::Buffer>,
    ) {
        let margin = f64::from(margin);
        let surface = Size::from((
            f64::from(size.0) + 2.0 * margin,
            f64::from(size.1) + 2.0 * margin,
        ));
        let geometry = Rectangle::new(
            loc + Point::from((margin, margin)),
            Size::from((f64::from(size.0), f64::from(size.1))),
        );
        let texels = Size::from((
            (surface.w * density).round() as i32,
            (surface.h * density).round() as i32,
        ));
        (surface_rect(loc, surface, scale), geometry, texels)
    }

    /// Where the clip's edges land on screen, `[x0, y0, x1, y1]`, read back
    /// from the matrix the shader gets for an element drawing its whole
    /// buffer over `elem`, clipped to `geometry`.
    fn clip_edges_on_screen(
        elem: Rectangle<i32, Physical>,
        geometry: Rectangle<f64, Logical>,
        texels: Size<i32, smithay::utils::Buffer>,
        scale: Scale<f64>,
        zoom: f64,
    ) -> [f64; 4] {
        let src = Rectangle::from_size(texels.to_f64());
        let painted = painted_rect(geometry, scale);
        let m = clip_uniforms(elem, painted, zoom, src, texels, texels, false).input_to_geo;
        let drawn = PixelSnapRescaleElement::from_element(
            StubElement {
                id: Id::new(),
                geometry: elem,
                opaque: Vec::new(),
            },
            Point::from((0, 0)),
            zoom,
        )
        .geometry(scale);
        // The whole buffer spans the drawn rect, so its UV is the fraction of
        // the way across it.
        let on_screen = |geo: f64, scale_uv: f32, offset: f32, at: i32, len: i32| {
            f64::from(at) + (geo - f64::from(offset)) / f64::from(scale_uv) * f64::from(len)
        };
        let (x, y) = ((m[0], m[6]), (m[4], m[7]));
        [
            on_screen(0.0, x.0, x.1, drawn.loc.x, drawn.size.w),
            on_screen(0.0, y.0, y.1, drawn.loc.y, drawn.size.h),
            on_screen(1.0, x.0, x.1, drawn.loc.x, drawn.size.w),
            on_screen(1.0, y.0, y.1, drawn.loc.y, drawn.size.h),
        ]
    }

    /// f32 over the widest rect the sweep draws strays a few thousandths of a
    /// px, far under the half px a mis-rounded edge is off by.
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

    proptest::proptest! {
        /// The shader's clip puts the content's edges on screen where the
        /// border puts its inner edges, at any origin, size, scale and zoom.
        #[test]
        fn the_clip_edges_are_the_rings_inner_edges(
            x in position(),
            y in position(),
            margin in 0..40i32,
            size in (1..1200i32, 1..1200i32),
            scale_120 in 120..=360u32,
            zoom in 0.1..4.0f64,
        ) {
            let scale = Scale::from(f64::from(scale_120) / 120.0);
            let (elem, geometry, texels) =
                clipped_window(Point::from((x, y)), margin, size, scale, scale.x);
            let clip = clip_edges_on_screen(elem, geometry, texels, scale, zoom);
            let ring = super::super::shaders::ring_inner_rect(geometry, scale, zoom);
            proptest::prop_assume!(ring.size.w > 0 && ring.size.h > 0);

            for (edge, clip_edge, ring_edge) in [
                ("left", clip[0], ring.loc.x),
                ("top", clip[1], ring.loc.y),
                ("right", clip[2], ring.loc.x + ring.size.w),
                ("bottom", clip[3], ring.loc.y + ring.size.h),
            ] {
                proptest::prop_assert!(
                    (clip_edge - f64::from(ring_edge)).abs() < EDGE_SLACK,
                    "{edge}: the clip edge is at {clip_edge}, the ring's at {ring_edge}"
                );
            }
        }

        /// Under a title bar, the bar's rows and the content's tile the ring's
        /// inner rect, at any origin, size, scale, zoom and bar height.
        #[test]
        fn the_bar_and_the_clip_tile_the_rings_inner_rect(
            x in position(),
            y in position(),
            size in (1..1200i32, 1..1200i32),
            scale_120 in 120..=360u32,
            zoom in 0.1..4.0f64,
            bar_height in 1..60i32,
        ) {
            let scale = Scale::from(f64::from(scale_120) / 120.0);
            let loc = Point::from((x, y));
            let (elem, geometry, texels) = clipped_window(loc, 0, size, scale, scale.x);
            let clip = clip_edges_on_screen(elem, geometry, texels, scale, zoom);
            let inner = super::super::chrome::barred_inner(loc, Size::from(size), bar_height, scale);
            let ring = super::super::shaders::ring_inner_rect(inner, scale, zoom);
            let bar = corner_round_rect(
                super::super::chrome::title_bar_dst(
                    loc.to_physical_precise_round(scale),
                    size.0,
                    bar_height,
                    scale,
                )
                .to_f64(),
                Scale::from(zoom),
            );
            proptest::prop_assume!(ring.size.w > 0 && bar.size.w > 0);

            let (ring_right, bar_right) = (ring.loc.x + ring.size.w, bar.loc.x + bar.size.w);
            for (edge, at, meets) in [
                ("bar top on the ring's", f64::from(bar.loc.y), ring.loc.y),
                ("bar left on the ring's", f64::from(bar.loc.x), ring.loc.x),
                ("bar right on the ring's", f64::from(bar_right), ring_right),
                ("content top on the bar's bottom", clip[1], bar.loc.y + bar.size.h),
                ("content left on the ring's", clip[0], ring.loc.x),
                ("content right on the ring's", clip[2], ring_right),
                ("content bottom on the ring's", clip[3], ring.loc.y + ring.size.h),
            ] {
                proptest::prop_assert!(
                    (at - f64::from(meets)).abs() < EDGE_SLACK,
                    "{edge}: {at} against {meets}"
                );
            }
        }

        /// Unzoomed, every px inside the clip samples inside the sample bounds,
        /// whatever density a client painting its whole buffer draws at: the
        /// bounds change no picture at 100%.
        #[test]
        fn the_sample_bounds_hold_every_sample_an_unzoomed_frame_takes(
            x in -2000.0..2000.0f64,
            y in -2000.0..2000.0f64,
            margin in 0..40i32,
            size in (1..1200i32, 1..1200i32),
            scale_120 in 120..=360u32,
            density_120 in 120..=480u32,
        ) {
            let scale = Scale::from(f64::from(scale_120) / 120.0);
            let density = f64::from(density_120) / 120.0;
            let (elem, geometry, texels) =
                clipped_window(Point::from((x, y)), margin, size, scale, density);
            let painted = painted_rect(geometry, scale);
            assert_bounds_hold_unzoomed_samples(elem, painted, texels, texels)?;
        }

        /// As above for a client drawing at the output's own scale that leaves
        /// its far texel blank on half a px, in a window reaching onto the
        /// output: wholly left of or above it, a far edge rounds down, a px
        /// short of the buffer, as an odd-offset subsurface's does.
        #[test]
        fn the_sample_bounds_hold_every_sample_an_unzoomed_frame_takes_at_the_outputs_scale(
            x in -100.0..2000.0f64,
            y in -100.0..2000.0f64,
            margin in 0..40i32,
            size in (1..1200i32, 1..1200i32),
            scale_120 in 120..=360u32,
        ) {
            let scale = Scale::from(f64::from(scale_120) / 120.0);
            let (elem, geometry, texels) =
                clipped_window(Point::from((x, y)), margin, size, scale, scale.x);
            proptest::prop_assume!(elem.loc.x + elem.size.w > 0 && elem.loc.y + elem.size.h > 0);
            let surface = Size::from((size.0 + 2 * margin, size.1 + 2 * margin));
            let drawn = painted_texels(surface, texels);
            let painted = painted_rect(geometry, scale);
            assert_bounds_hold_unzoomed_samples(elem, painted, texels, drawn)?;
        }

        /// A buffer drawn at a scale of whole 120ths, rounded half up, is read
        /// back as one texel short when it was rounded up from half a texel,
        /// for a surface past 120 px; anything smaller counts whole.
        #[test]
        fn painted_texels_leave_out_only_the_blank_far_texel(
            size in 1..4000i32,
            scale_120 in 120..=1440i32,
        ) {
            let (size, scale_120) = (i64::from(size), i64::from(scale_120));
            let texels = (2 * size * scale_120 + 120) / 240;
            let tie = 2 * size * scale_120 % 240 == 120;
            let read = painted_texels(
                Size::from((size as i32, 1)),
                Size::from((texels as i32, 1)),
            );
            proptest::prop_assert_eq!(
                i64::from(read.w),
                texels - i64::from(tie && size > 120)
            );
        }
    }

    /// Every px of `painted` an unzoomed frame draws of `elem` samples inside
    /// its sample bounds.
    fn assert_bounds_hold_unzoomed_samples(
        elem: Rectangle<i32, Physical>,
        painted: Rectangle<i32, Physical>,
        texels: Size<i32, smithay::utils::Buffer>,
        drawn: Size<i32, smithay::utils::Buffer>,
    ) -> Result<(), proptest::test_runner::TestCaseError> {
        let src = Rectangle::from_size(texels.to_f64());
        let bounds = clip_uniforms(elem, painted, 1.0, src, texels, drawn, false).sample_bounds;
        for (axis, at, len, first, last, lo, hi) in [
            (
                "x",
                elem.loc.x,
                elem.size.w,
                painted.loc.x,
                painted.loc.x + painted.size.w - 1,
                bounds[0],
                bounds[2],
            ),
            (
                "y",
                elem.loc.y,
                elem.size.h,
                painted.loc.y,
                painted.loc.y + painted.size.h - 1,
                bounds[1],
                bounds[3],
            ),
        ] {
            proptest::prop_assume!(last >= first);
            let uv = |px: i32| (f64::from(px) + 0.5 - f64::from(at)) / f64::from(len);
            proptest::prop_assert!(
                uv(first) >= f64::from(lo) - 1e-6 && uv(last) <= f64::from(hi) + 1e-6,
                "{axis}: px {first}..={last} sample {}..={}, the bounds are {lo}..={hi}",
                uv(first),
                uv(last)
            );
        }
        Ok(())
    }

    #[derive(Debug)]
    struct StubElement {
        id: Id,
        geometry: Rectangle<i32, Physical>,
        opaque: Vec<Rectangle<i32, Physical>>,
    }

    impl Element for StubElement {
        fn id(&self) -> &Id {
            &self.id
        }
        fn current_commit(&self) -> CommitCounter {
            CommitCounter::default()
        }
        fn src(&self) -> Rectangle<f64, smithay::utils::Buffer> {
            Rectangle::from_size(Size::from((1.0, 1.0)))
        }
        fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
            self.geometry
        }
        fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
            OpaqueRegions::from_slice(&self.opaque)
        }
    }

    /// The close-fade bake trims its SSD bar to the painted width but keeps the
    /// element's own height, because the bar's bottom is the content's top edge
    /// rather than a ring edge. A tie-height bar (25 logical at 1.5x) would
    /// otherwise leave a transparent row across the window for the whole fade.
    #[test]
    fn a_baked_bar_meets_the_content_it_sits_on() {
        let scale = Scale::from(1.5);
        let loc = Point::<f64, Logical>::from((0.0, 12.0));
        let size = Size::<f64, Logical>::from((101.0, 25.0));

        // What smithay's memory element reports: `round(size*s + loc) - round(loc)`.
        let top = (loc.y * scale.y).round() as i32;
        let element_height = ((size.h * scale.y + loc.y * scale.y).round() as i32) - top;
        let inner = Rectangle::new(
            Point::<i32, Physical>::from(((loc.x * scale.x).round() as i32, top)),
            Size::from((
                ((size.w * scale.x + loc.x * scale.x).round() as i32)
                    - (loc.x * scale.x).round() as i32,
                element_height,
            )),
        );

        let mut dst = painted_rect(Rectangle::new(loc, size), scale);
        dst.size.h = inner.size.h;

        let bar = TrimmedElement::from_element(
            StubElement {
                id: Id::new(),
                geometry: inner,
                opaque: Vec::new(),
            },
            dst,
        );
        let bar_bottom = bar.geometry(scale).loc.y + bar.geometry(scale).size.h;
        assert_eq!(bar_bottom, ((loc.y + size.h) * scale.y).round() as i32);
        // The far x edge is a ring edge, so it does pull in.
        assert_eq!(bar.geometry(scale).size.w, inner.size.w - 1);
    }

    #[test]
    fn trimmed_element_reports_and_clips_to_its_dst() {
        let scale = Scale::from(1.5);
        let inner = Rectangle::new(
            Point::<i32, Physical>::from((16, 16)),
            Size::from((2540, 1580)),
        );
        let dst = Rectangle::new(inner.loc, Size::from((2539, 1579)));
        let element = TrimmedElement::from_element(
            StubElement {
                id: Id::new(),
                geometry: inner,
                opaque: vec![Rectangle::from_size(inner.size)],
            },
            dst,
        );

        assert_eq!(element.geometry(scale), dst);

        let regions: Vec<_> = element.opaque_regions(scale).into_iter().collect();
        assert_eq!(regions, vec![Rectangle::from_size(dst.size)]);
    }

    /// The band must be the element's only opaque rect, since a larger one would
    /// swallow it, and the second frame must be age 1, since age 2 with one
    /// history entry damages the whole output and hides the band.
    #[test]
    fn an_opaque_band_collapsed_by_zoom_leaves_an_idle_frame_undamaged() {
        let elements = [PixelSnapRescaleElement::from_element(
            StubElement {
                id: Id::new(),
                geometry: Rectangle::new(Point::from((100, 100)), Size::from((400, 400))),
                opaque: vec![Rectangle::new(Point::from((0, 1)), Size::from((400, 1)))],
            },
            Point::from((0, 0)),
            0.5,
        )];
        let mut tracker = OutputDamageTracker::new((1920, 1080), 1.0, Transform::Normal);

        tracker.damage_output(0, &elements).unwrap();
        let (damage, _) = tracker.damage_output(1, &elements).unwrap();

        assert_eq!(damage, None);
    }

    #[test]
    fn zoom_pixel_offset_is_zero_at_or_below_zoom_1() {
        for zoom in [0.1, 0.5, 0.61, 0.999, 1.0] {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                // Ties included: at zoom 1 exactly, `round(-0.5)` would be -1.
                for at in [0.0, 0.25, 0.5, -0.5, 99.5, -99.5, 99.75, 1.0 / 3.0] {
                    let loc = Point::<f64, Logical>::from((at, -at));
                    assert_eq!(
                        zoom_pixel_offset(loc, Scale::from(scale), zoom),
                        Point::from((0, 0)),
                        "zoom {zoom}, scale {scale}, at {at}"
                    );
                }
            }
        }
    }

    /// A window at canvas 100, the camera a fraction past 0: the offset carries
    /// what the pre-zoom grid rounded away through the zoom.
    #[test]
    fn zoom_pixel_offset_carries_the_rounded_fraction_through_the_zoom() {
        for (render_loc, scale, offset) in [
            (99.75, 1.0, -2),
            (99.5, 1.0, -4),
            (99.25, 1.0, 2),
            (100.0, 1.0, 0),
            (99.7, 1.5, -4),
        ] {
            let loc = Point::<f64, Logical>::from((render_loc, render_loc));
            assert_eq!(
                zoom_pixel_offset(loc, Scale::from(scale), 8.0),
                Point::from((offset, offset)),
                "{render_loc} at scale {scale}"
            );
        }
    }

    #[test]
    fn a_nudge_moves_the_geometry_and_leaves_what_is_element_local() {
        let stub = || StubElement {
            id: Id::new(),
            geometry: Rectangle::new(Point::from((100, 100)), Size::from((40, 30))),
            opaque: vec![Rectangle::from_size(Size::from((40, 30)))],
        };
        let by = Point::<i32, Physical>::from((3, -2));
        let scale = Scale::from(1.0);
        fn opaque(e: &impl Element, scale: Scale<f64>) -> Vec<Rectangle<i32, Physical>> {
            e.opaque_regions(scale).into_iter().collect()
        }

        let mut snapped = PixelSnapRescaleElement::from_element(stub(), Point::from((0, 0)), 4.0);
        let before = (snapped.geometry(scale), opaque(&snapped, scale));
        snapped.nudge(by);
        assert_eq!(
            snapped.geometry(scale),
            Rectangle::new(before.0.loc + by, before.0.size)
        );
        assert_eq!(opaque(&snapped, scale), before.1);

        let mut nudged = Nudged::new(stub());
        let before = (nudged.geometry(scale), opaque(&nudged, scale));
        nudged.nudge(by);
        assert_eq!(
            nudged.geometry(scale),
            Rectangle::new(before.0.loc + by, before.0.size)
        );
        assert_eq!(opaque(&nudged, scale), before.1);
    }

    /// At scale 1.2 a 1024 px chunk spans 1228.8 physical px, so neighbours fall
    /// into different rounding classes: the corner they share takes one offset.
    #[test]
    fn neighbouring_chunks_meet_at_the_corner_they_share() {
        let scale = Scale::from(1.2);
        for fraction in [0.1, 0.3, 0.5, 0.7, 0.9] {
            let camera: f64 = -10.0 - fraction;
            let camera_whole = camera.round();
            let chunk = |origin: f64| {
                let area = Rectangle::<i32, Logical>::new(
                    Point::from(((origin - camera_whole) as i32, 0)),
                    Size::from((1024, 1024)),
                );
                let (near, far) = chunk_zoom_offsets(
                    area,
                    Point::from((origin, 0.0)),
                    Point::from((camera, 0.0)),
                    scale,
                    4.0,
                );
                let mut elem = PixelSnapRescaleElement::from_element(
                    StubElement {
                        id: Id::new(),
                        geometry: tile_corner_round(area, scale),
                        opaque: Vec::new(),
                    },
                    Point::from((0, 0)),
                    4.0,
                );
                elem.nudge_corners(near, far);
                elem.geometry(scale)
            };
            let (left, right) = (chunk(-1024.0), chunk(0.0));
            assert_eq!(
                left.loc.x + left.size.w,
                right.loc.x,
                "camera {camera}: the chunks meet"
            );
            let exact = (0.0 - camera) * 1.2 * 4.0;
            assert!(
                (f64::from(right.loc.x) - exact).abs() <= 1.0,
                "camera {camera}: edge {} against {exact}",
                right.loc.x
            );
        }
    }

    #[test]
    fn a_chunk_whose_corners_close_in_claims_no_opaque_px_past_its_edge() {
        let mut elem = PixelSnapRescaleElement::from_element(
            StubElement {
                id: Id::new(),
                geometry: Rectangle::from_size(Size::from((100, 100))),
                opaque: vec![Rectangle::from_size(Size::from((100, 100)))],
            },
            Point::from((0, 0)),
            4.0,
        );
        elem.nudge_corners(Point::from((1, 1)), Point::from((-1, -1)));
        let scale = Scale::from(1.0);
        let geometry = elem.geometry(scale);
        assert_eq!(
            geometry,
            Rectangle::new(Point::from((1, 1)), Size::from((398, 398)))
        );
        let regions: Vec<_> = elem.opaque_regions(scale).into_iter().collect();
        assert_eq!(regions, vec![Rectangle::from_size(geometry.size)]);
    }

    #[test]
    fn opaque_regions_drop_rects_that_collapse_and_keep_the_rest() {
        let rect =
            |x, y, w, h| Rectangle::<i32, Physical>::new(Point::from((x, y)), Size::from((w, h)));
        let element = PixelSnapRescaleElement::from_element(
            StubElement {
                id: Id::new(),
                geometry: rect(100, 100, 400, 400),
                opaque: vec![
                    rect(0, 1, 400, 1),
                    rect(1, 0, 1, 400),
                    rect(10, 10, 0, 50),
                    rect(0, 2, 400, 396),
                    rect(1, 3, 400, 396),
                ],
            },
            Point::from((0, 0)),
            0.5,
        );

        let regions: Vec<_> = element
            .opaque_regions(Scale::from(1.0))
            .into_iter()
            .collect();

        assert_eq!(regions, vec![rect(0, 1, 200, 198), rect(1, 2, 199, 197)]);
    }
}
