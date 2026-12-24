//! Chunked shader-bake background. Bakes a static `u_camera`-only GLSL shader
//! into canvas-aligned GPU-texture chunks on demand, so panning samples cached
//! textures instead of re-running the fragment shader every frame.
//!
//! Mirrors the pyramidal-TIFF chunked path ([`super::tile_chunks`]) — same LOD
//! pyramid, same `PixelSnapRescaleElement` display, same LRU eviction — but the
//! per-chunk source is a *synchronous GPU bake* of the shader, not a decoded
//! TIFF tile. The shader is an infinite function of canvas position, so there's
//! no worker pool, no wrap instances, and no finite-image clipping.

use std::collections::{HashMap, HashSet};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::utils::RescaleRenderElement;
use smithay::backend::renderer::gles::element::PixelShaderElement;
use smithay::backend::renderer::gles::{
    GlesPixelProgram, GlesRenderer, GlesTexProgram, GlesTexture, Uniform,
};
use smithay::backend::renderer::{Bind, Offscreen, Texture};
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform};

use driftwm::canvas::rel_i32;

use super::background::shader_camera;
use super::bridge::GlesBridge;
use super::elements::{
    OutputRenderElements, PixelSnapRescaleElement, TileShaderElement, chunk_zoom_offsets,
};
use super::renderer::DriftRenderer;
use super::tile_chunks::{ChunkMeta, evict_lru_to_budget, exact_chunk_span, pick_lod};

/// LOD-0 chunk span in canvas units (= LOD-0 image pixels). Matches the TIFF
/// path's LOD-0 target so visible-chunk counts per viewport stay comparable.
const BASE_CHUNK_CANVAS: i32 = 1024;

/// Number of LOD levels. LOD k spans `BASE << k` canvas units, so LOD 7 reaches
/// zoom ≈ 1/128 — past driftwm's practical zoom-out.
const N_LODS: u32 = 8;

/// Fine-refinement bakes per frame. The resident coarse cover (see
/// [`ShaderChunkCache::render_elements`]) is baked unbudgeted, but it's the
/// coarsest LOD so it's baked once and reused across pans; this caps only the
/// sharp target-LOD bakes so a fast pan can't stall a frame. Tuned via Tracy.
const BAKE_BUDGET: usize = 2;

/// One-shot bake cap on the frame the target LOD changes. Baking only
/// `BAKE_BUDGET` of the freshly-unbaked LOD leaves the viewport blur-popping
/// through the coarse cover for several frames; this sharpens a normal new LOD
/// in one frame. Still bounded so a pathologically large visible set (8K /
/// fractional scale) degrades to a 2-frame fill, not a synchronous GPU stall.
const LOD_SWITCH_BAKE_BUDGET: usize = 16;

/// Apron width, in baked texels, added on every side of a chunk. Display-time
/// bilinear sampling reaches at most one texel past the sampled point, so a
/// 1-texel apron of true neighbor-continuation pixels is enough to stop edge
/// clamping — the source of visible inter-chunk seams.
const APRON_TEXELS: i32 = 1;

fn bake_px_for(output_scale: f64) -> i32 {
    ((BASE_CHUNK_CANVAS as f64) * output_scale).round().max(1.0) as i32
}

/// Padded-bake dimensions for a chunk: `(area_canvas, fbo_texels, apron_canvas)`
/// — the padded canvas span the shader renders into, the square texture it lands
/// in, and the per-side border width. `apron_canvas` rounds up so the apron is
/// always ≥ one full texel even when `scale < 1` at coarse LODs.
fn apron_dims(chunk_size: i32, bake_px: i32) -> (i32, i32, i32) {
    let scale = bake_px as f64 / chunk_size as f64;
    let apron_canvas = ((APRON_TEXELS as f64 / scale).ceil() as i32).max(1);
    let area_canvas = chunk_size + 2 * apron_canvas;
    let fbo_texels = ((area_canvas as f64) * scale).round().max(1.0) as i32;
    (area_canvas, fbo_texels, apron_canvas)
}

/// Interior crop (the `chunk_size` region) of an apron-padded bake, in buffer
/// (texel) coords — the sub-rect the displayed chunk actually samples. Returned
/// as fractional texels so the interior maps to `[origin, origin + chunk_size]`
/// exactly regardless of `fbo_texels` rounding, and identically for every chunk
/// at a LOD (so the only residual is a shared sub-texel offset, never a seam).
fn interior_src(chunk_size: i32, bake_px: i32) -> Rectangle<f64, Buffer> {
    let (area_canvas, fbo_texels, apron_canvas) = apron_dims(chunk_size, bake_px);
    let texels_per_canvas = fbo_texels as f64 / area_canvas as f64;
    Rectangle::new(
        Point::from((
            apron_canvas as f64 * texels_per_canvas,
            apron_canvas as f64 * texels_per_canvas,
        )),
        Size::from((
            chunk_size as f64 * texels_per_canvas,
            chunk_size as f64 * texels_per_canvas,
        )),
    )
}

pub struct ShaderChunkCache {
    shader: GlesPixelProgram,
    /// The shader's camera period, where it is known; see [`shader_camera`].
    period: Option<Size<f64, Logical>>,
    chunk_bg_shader: GlesTexProgram,
    /// Per-LOD chunk span in canvas units: `BASE << lod`.
    chunk_canvas_sizes: Vec<i32>,
    /// Baked-texture resolution per chunk = `BASE * output_scale` (1:1 device
    /// pixels at each LOD's native zoom). Constant across LODs.
    bake_px: i32,
    chunks: HashMap<(u32, i64, i64), GlesTexture>,
    chunk_elements: HashMap<(u32, i64, i64), TileShaderElement>,
    chunk_meta: HashMap<(u32, i64, i64), ChunkMeta>,
    /// The shader drawn live, with the `u_camera` it last pushed, for a view
    /// whose chunks could not be placed exactly (see [`Self::render_elements`]).
    live: Option<(PixelShaderElement, (f32, f32))>,
    vram_bytes: u64,
    /// LRU ceiling in bytes (`[background] cache_budget_mb`). Each chunk is
    /// `bake_px² * 4` bytes (~4 MB at scale 1.0).
    vram_budget_bytes: u64,
    frame_counter: u64,
    /// True while any visible target-LOD chunk is still unbaked. Drives the
    /// udev loop to re-fire so refinement completes without external damage
    /// (mirrors the TIFF path's `has_pending_loads`).
    pending: bool,
    /// True when the visible working set alone exceeds the budget: fine refine
    /// is skipped (coarse cover only) so the cache stays blurry but stable
    /// instead of thrash-evicting visible chunks every frame. Tracked so the
    /// transition logs once, not per frame.
    degraded: bool,
    /// `target_lod` from the previous frame, to detect LOD switches. The
    /// `BAKE_BUDGET` throttle paces *pan* (new chunks revealed continuously); a
    /// LOD switch reveals a small viewport-bounded set once, so it gets the
    /// larger one-shot `LOD_SWITCH_BAKE_BUDGET` instead.
    last_target_lod: Option<u32>,
    /// [`Self::shrink`] already ran for the current fullscreen session. The
    /// caller fires it per frame, not once on entry.
    shrunk: bool,
}

impl ShaderChunkCache {
    pub fn new(
        shader: GlesPixelProgram,
        period: Option<Size<f64, Logical>>,
        chunk_bg_shader: GlesTexProgram,
        output_scale: f64,
        vram_budget_bytes: u64,
    ) -> Self {
        let chunk_canvas_sizes = (0..N_LODS).map(|k| BASE_CHUNK_CANVAS << k).collect();
        Self {
            shader,
            period,
            chunk_bg_shader,
            chunk_canvas_sizes,
            bake_px: bake_px_for(output_scale),
            chunks: HashMap::new(),
            chunk_elements: HashMap::new(),
            chunk_meta: HashMap::new(),
            live: None,
            vram_bytes: 0,
            vram_budget_bytes,
            frame_counter: 0,
            pending: false,
            degraded: false,
            last_target_lod: None,
            shrunk: false,
        }
    }

    pub fn baked_for_scale(&self, output_scale: f64) -> bool {
        self.bake_px == bake_px_for(output_scale)
    }

    /// Free the sharp per-LOD bakes while a fullscreen window occludes the
    /// canvas, keeping the coarsest-LOD cover — that cover is the never-blank
    /// floor (the role `fallback_texture` plays on the TIFF path), so the exit
    /// frame draws a resident background and refines from it at `BAKE_BUDGET`
    /// instead of baking a cold cache.
    ///
    /// Retaining bakes across fullscreen is only safe because `bake_px` is fixed
    /// at construction from the output scale, and every output change goes
    /// through `RenderCache::output_geometry_changed`, which drops the cache
    /// when the scale it was baked for is gone.
    pub fn shrink(&mut self) {
        if self.shrunk {
            return;
        }
        self.shrunk = true;
        let coarsest = self.n_lods() - 1;
        self.chunks.retain(|(lod, _, _), _| *lod == coarsest);
        self.chunk_elements
            .retain(|(lod, _, _), _| *lod == coarsest);
        self.vram_bytes = retain_lod_meta(&mut self.chunk_meta, coarsest);
        // Left true, this marks the output dirty every vblank for the whole
        // fullscreen session — and nothing runs to clear it, since the bake
        // loop that owns the flag is skipped while fullscreen.
        self.pending = false;
        // `last_target_lod` survives so the exit frame claims BAKE_BUDGET rather
        // than the one-shot LOD_SWITCH_BAKE_BUDGET a cold cache would.
    }

    fn n_lods(&self) -> u32 {
        self.chunk_canvas_sizes.len() as u32
    }

    fn chunk_canvas_size_at(&self, lod: u32) -> i32 {
        self.chunk_canvas_sizes[lod as usize]
    }

    pub fn has_pending_bakes(&self) -> bool {
        self.pending
    }

    /// Bake chunk `(lod, cx, cy)` into a texture by rendering the shader once
    /// with the `size` uniform = the chunk's (apron-padded, see [`apron_dims`])
    /// canvas span and `u_camera` = its top-left canvas position, through
    /// [`shader_camera`] as the live shader's is. Goes through the same
    /// `PixelShaderElement` draw path as the live shader, so baked pixels match
    /// live output exactly. On GPU failure the chunk is left uncached, so the
    /// coarse-to-fine resolve falls back to a coarser LOD.
    #[allow(clippy::disallowed_methods)] // bakes the background, which shows no window
    fn bake_chunk(&mut self, renderer: &mut GlesRenderer, lod: u32, cx: i64, cy: i64, frame: u64) {
        let chunk_size = self.chunk_canvas_size_at(lod);
        let origin = chunk_origin(cx, cy, chunk_size);
        let bake_px = self.bake_px;
        // bake_px interior texels cover chunk_size canvas units (scale < 1 at
        // coarse LODs). The PixelShaderElement area is the apron-padded span in
        // canvas (logical) units, so geometry(scale) = area_canvas * scale ≈
        // fbo_px, covering the FBO (exactly at integer output_scale; up to ~0.5
        // texel short at the far edge otherwise — that slack lands in the
        // discarded apron, not the interior crop).
        let scale = bake_px as f64 / chunk_size as f64;
        let (area_canvas, fbo_px, apron_canvas) = apron_dims(chunk_size, bake_px);

        let buf_size = Size::<i32, Buffer>::from((fbo_px, fbo_px));
        #[cfg(feature = "profile-with-tracy")]
        let _alloc_span = tracy_client::span!("bake::alloc");
        let mut tex =
            match Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, buf_size) {
                Ok(t) => t,
                Err(e) => {
                    tracing::warn!("shader-bake (LOD {lod}, {cx},{cy}) create_buffer: {e}");
                    return;
                }
            };
        #[cfg(feature = "profile-with-tracy")]
        drop(_alloc_span);

        // Render over [origin - apron, origin + chunk_size + apron]; u_camera
        // shifts by the apron so the shader still sees the chunk's own canvas
        // positions.
        let area = Rectangle::<i32, Logical>::from_size((area_canvas, area_canvas).into());
        let apron = f64::from(apron_canvas);
        let corner = origin - Point::from((apron, apron));
        // u_time/u_zoom, the velocities and the rect are pushed because the
        // program declares all of BG_UNIFORMS; eligible shaders don't read them
        // (the eligibility gate rejects shaders that do), so the constants are
        // inert.
        let elem = PixelShaderElement::new(
            self.shader.clone(),
            area,
            Some(vec![area]),
            1.0,
            vec![
                Uniform::new("u_camera", shader_camera(corner, self.period)),
                Uniform::new("u_time", 0.0f32),
                Uniform::new("u_zoom", 1.0f32),
                Uniform::new("u_camera_velocity", (0.0f32, 0.0f32)),
                Uniform::new("u_zoom_velocity", 0.0f32),
                Uniform::new("u_canvas_rect", [0.0f32; 4]),
            ],
            Kind::Unspecified,
        );

        let ok = {
            #[cfg(feature = "profile-with-tracy")]
            let _render_span = tracy_client::span!("bake::render");
            let mut target = match renderer.bind(&mut tex) {
                Ok(t) => t,
                Err(e) => {
                    tracing::warn!("shader-bake (LOD {lod}, {cx},{cy}) bind: {e}");
                    return;
                }
            };
            let mut dt = OutputDamageTracker::new(
                Size::<i32, Physical>::from((fbo_px, fbo_px)),
                Scale::from(scale),
                Transform::Normal,
            );
            let elements = [elem];
            dt.render_output(renderer, &mut target, 0, &elements, [0.0, 0.0, 0.0, 1.0])
                .is_ok()
        };
        if !ok {
            tracing::warn!("shader-bake (LOD {lod}, {cx},{cy}) render_output failed");
            return;
        }

        let bytes = (fbo_px as u64) * (fbo_px as u64) * 4;
        self.chunks.insert((lod, cx, cy), tex);
        self.chunk_meta.insert(
            (lod, cx, cy),
            ChunkMeta {
                bytes,
                last_touched_frame: frame,
            },
        );
        self.vram_bytes = self.vram_bytes.saturating_add(bytes);
    }

    fn evict_over_budget(&mut self) {
        if self.vram_bytes <= self.vram_budget_bytes {
            return;
        }
        let evicted = evict_lru_to_budget(
            &mut self.chunk_meta,
            &mut self.vram_bytes,
            self.vram_budget_bytes,
        );
        if evicted.is_empty() {
            return;
        }
        let evicted_set: HashSet<(u32, i64, i64)> = evicted.iter().copied().collect();
        for key in &evicted_set {
            self.chunks.remove(key);
        }
        self.chunk_elements
            .retain(|key, _| !evicted_set.contains(key));
        tracing::debug!(
            "shader-bake: evicted {} chunk(s), vram_bytes now {} / {}",
            evicted.len(),
            self.vram_bytes,
            self.vram_budget_bytes
        );
    }

    /// The shader drawn live over `viewport`, as the uncached background draws
    /// it.
    fn live_element<R: DriftRenderer>(
        &mut self,
        viewport: Rectangle<f64, Logical>,
        camera: Point<f64, Logical>,
        zoom: f64,
    ) -> OutputRenderElements<R> {
        let area =
            Rectangle::from_size(Size::from((viewport.size.w as i32, viewport.size.h as i32)));
        let u_camera = shader_camera(camera, self.period);
        let uniforms = || {
            vec![
                Uniform::new("u_camera", u_camera),
                Uniform::new("u_time", 0.0f32),
                Uniform::new("u_zoom", 1.0f32),
                Uniform::new("u_camera_velocity", (0.0f32, 0.0f32)),
                Uniform::new("u_zoom_velocity", 0.0f32),
                Uniform::new("u_canvas_rect", [0.0f32; 4]),
            ]
        };
        let (elem, pushed) = self.live.get_or_insert_with(|| {
            let elem = PixelShaderElement::new(
                self.shader.clone(),
                area,
                Some(vec![area]),
                1.0,
                uniforms(),
                Kind::Unspecified,
            );
            (elem, u_camera)
        });
        // Both no-ops while the view holds still, so a static frame is undamaged.
        elem.resize(area, Some(vec![area]));
        if *pushed != u_camera {
            elem.update_uniforms(uniforms());
            *pushed = u_camera;
        }
        OutputRenderElements::Background(GlesBridge(RescaleRenderElement::from_element(
            elem.clone(),
            Point::<i32, Physical>::from((0, 0)),
            zoom,
        )))
    }

    /// Per-frame entry point. Bakes the resident coarsest-LOD cover (baked once,
    /// reused across pans) and a budgeted slice of sharp target-LOD chunks, then
    /// emits one `PixelSnapRescaleElement` per visible cell — the finest cached
    /// chunk covering it. Never blank: the coarsest cover always covers the
    /// viewport. Evicts over budget last, so chunks chosen for display this
    /// frame survive.
    ///
    /// Where a chunk index or origin over `viewport` would not be exact, the
    /// shader draws live instead.
    pub fn render_elements<R: DriftRenderer>(
        &mut self,
        viewport: Rectangle<f64, Logical>,
        renderer: &mut GlesRenderer,
        camera: Point<f64, Logical>,
        zoom: f64,
        scale: Scale<f64>,
    ) -> Vec<OutputRenderElements<R>> {
        #[cfg(feature = "profile-with-tracy")]
        let _span = tracy_client::span!("ShaderChunkCache::render_elements");

        // Only reached on a frame that draws the canvas, so the next shrink has
        // fresh work to do.
        self.shrunk = false;
        self.frame_counter = self.frame_counter.wrapping_add(1);
        let frame = self.frame_counter;

        let target_lod = pick_lod(zoom, self.n_lods());
        let coarsest = self.n_lods() - 1;

        // A chunk origin, or its bake's apron corner, sits at most one coarsest
        // chunk outside the viewport.
        let coarsest_span = f64::from(self.chunk_canvas_size_at(coarsest));
        if !exact_chunk_span(viewport, 2.0 * coarsest_span) {
            self.pending = false;
            return vec![self.live_element(viewport, camera, zoom)];
        }

        #[cfg(feature = "profile-with-tracy")]
        {
            static VRAM_PLOT: std::sync::OnceLock<tracy_client::PlotName> =
                std::sync::OnceLock::new();
            static TARGET_LOD_PLOT: std::sync::OnceLock<tracy_client::PlotName> =
                std::sync::OnceLock::new();
            let vram = VRAM_PLOT.get_or_init(|| {
                tracy_client::PlotName::new_leak("shader_chunks.vram_mb".to_string())
            });
            let target = TARGET_LOD_PLOT.get_or_init(|| {
                tracy_client::PlotName::new_leak("shader_chunks.target_lod".to_string())
            });
            if let Some(client) = tracy_client::Client::running() {
                client.plot(*vram, (self.vram_bytes as f64) / (1024.0 * 1024.0));
                client.plot(*target, target_lod as f64);
            }
        }

        // Resident coarse cover: the coarsest LOD spans a huge canvas area per
        // chunk, so the few cover cells are baked once and reused across pans —
        // the never-blank floor under the sharp layer. Stamp each frame so the
        // LRU keeps them resident.
        let coarsest_size = self.chunk_canvas_size_at(coarsest);
        let cover = visible_chunks(viewport, coarsest_size);
        for (cx, cy) in &cover {
            let key = (coarsest, *cx, *cy);
            if let Some(m) = self.chunk_meta.get_mut(&key) {
                m.last_touched_frame = frame;
            } else {
                self.bake_chunk(renderer, coarsest, *cx, *cy, frame);
            }
        }

        let target_size = self.chunk_canvas_size_at(target_lod);
        let visible_target = visible_chunks(viewport, target_size);

        // Graceful degrade: if cover + sharp working set can't both fit the
        // budget, baking sharp chunks would just evict still-visible ones every
        // frame (thrash + a busy-loop via `pending`). Skip fine refine and show
        // the coarse cover — blurrier, but stable.
        let chunk_bytes = |canvas_size: i32| {
            let (_, fbo_px, _) = apron_dims(canvas_size, self.bake_px);
            (fbo_px as u64).pow(2) * 4
        };
        let working_set = cover.len() as u64 * chunk_bytes(coarsest_size)
            + visible_target.len() as u64 * chunk_bytes(target_size);
        let degraded = working_set > self.vram_budget_bytes;
        if degraded != self.degraded {
            self.degraded = degraded;
            if degraded {
                tracing::info!(
                    "shader-bake: cache_budget_mb too low for this view ({} MB working set > {} MB budget); \
                     showing coarse cover only. Raise cache_budget_mb for sharp detail.",
                    working_set / (1024 * 1024),
                    self.vram_budget_bytes / (1024 * 1024),
                );
            }
        }

        // Budgeted fine refine at the target LOD. Unbaked cells show the coarse
        // cover (or a finer intermediate from a prior zoom) until a later frame
        // sharpens them; `pending` keeps the udev loop firing meanwhile. Skipped
        // when target == coarsest (deep zoom-out) or degraded.
        // Larger one-shot budget the frame the LOD changes; see
        // [`LOD_SWITCH_BAKE_BUDGET`].
        let lod_changed = self.last_target_lod != Some(target_lod);
        let budget = if lod_changed {
            LOD_SWITCH_BAKE_BUDGET
        } else {
            BAKE_BUDGET
        };
        let mut baked = 0usize;
        self.pending = false;
        if target_lod != coarsest && !degraded {
            for (cx, cy) in &visible_target {
                let key = (target_lod, *cx, *cy);
                if let Some(m) = self.chunk_meta.get_mut(&key) {
                    m.last_touched_frame = frame;
                    continue;
                }
                if baked < budget {
                    self.bake_chunk(renderer, target_lod, *cx, *cy, frame);
                    baked += 1;
                } else {
                    self.pending = true;
                }
            }
        }

        // Don't record on a degraded frame: it skips baking, so claiming the LOD
        // would rob the next healthy frame of its one-shot fill. The coarsest LOD
        // does count as serviced (its cover is always resident), so zooming back
        // in from deep zoom-out still triggers a fresh fill.
        if !degraded {
            self.last_target_lod = Some(target_lod);
        }

        // Resolve coarse-to-fine: for each visible target cell, display the
        // finest cached chunk covering it. The coarsest is always present, so
        // this never comes up empty. Stamp the chosen chunk so an intermediate
        // cover still on screen survives eviction.
        let mut to_render: HashSet<(u32, i64, i64)> = HashSet::with_capacity(visible_target.len());
        for (cx, cy) in &visible_target {
            let canvas_x = cx * i64::from(target_size);
            let canvas_y = cy * i64::from(target_size);
            for lod in target_lod..=coarsest {
                let size = i64::from(self.chunk_canvas_size_at(lod));
                let lx = canvas_x.div_euclid(size);
                let ly = canvas_y.div_euclid(size);
                let key = (lod, lx, ly);
                if self.chunks.contains_key(&key) {
                    if let Some(m) = self.chunk_meta.get_mut(&key) {
                        m.last_touched_frame = frame;
                    }
                    to_render.insert(key);
                    break;
                }
            }
        }

        self.chunk_elements.retain(|key, _| to_render.contains(key));

        let camera_whole = Point::<f64, Logical>::from((camera.x.round(), camera.y.round()));

        // Deterministic order: smaller LOD (sharp) first = topmost in smithay's
        // z-order, so the sharp target layer draws over the coarse cover.
        let mut ordered: Vec<_> = to_render.into_iter().collect();
        ordered.sort_unstable();

        let mut out = Vec::with_capacity(ordered.len());
        for key in ordered {
            let (lod, cx, cy) = key;
            let chunk_size = self.chunk_canvas_size_at(lod);
            // Camera-relative before it narrows.
            let origin = chunk_origin(cx, cy, chunk_size);
            let area = Rectangle::new(
                Point::from((
                    rel_i32(origin.x - camera_whole.x),
                    rel_i32(origin.y - camera_whole.y),
                )),
                Size::from((chunk_size, chunk_size)),
            );
            let opaque = vec![area];

            let tex = self.chunks.get(&key).unwrap().clone();
            let tex_w = tex.width() as i32;
            let tex_h = tex.height() as i32;
            let shader = self.chunk_bg_shader.clone();
            let elem = self.chunk_elements.entry(key).or_insert_with(|| {
                TileShaderElement::new(
                    shader,
                    tex,
                    tex_w,
                    tex_h,
                    area,
                    Some(opaque.clone()),
                    1.0,
                    vec![],
                    Kind::Unspecified,
                )
            });
            // Crop to the apron interior (see [`set_src`]). Both calls are
            // no-ops when unchanged, so a static frame produces no damage.
            elem.set_src(interior_src(chunk_size, self.bake_px));
            elem.resize(area, Some(opaque));
            let mut elem = PixelSnapRescaleElement::from_element(
                elem.clone(),
                Point::<i32, Physical>::from((0, 0)),
                zoom,
            );
            let (near, far) = chunk_zoom_offsets(area, origin, camera, scale, zoom);
            elem.nudge_corners(near, far);
            out.push(OutputRenderElements::TileBgChunk(elem));
        }

        // Evict last so chunks chosen for display this frame (stamped above) are
        // protected. Their textures are already cloned into `out`, so even if a
        // chunk were dropped from the map the current frame still renders.
        self.evict_over_budget();
        out
    }
}

/// Drop every chunk finer than `keep_lod` from `meta` and return the byte total
/// of what stayed. Split out as a pure function so the recount is unit-testable
/// without GLES. Recounting rather than zeroing is load-bearing: entries survive
/// this, and a counter that under-reports them lets `evict_lru_to_budget`
/// `saturating_sub` its way to a permanent floor of 0, after which the budget
/// stops being enforced at all.
pub(crate) fn retain_lod_meta(
    meta: &mut HashMap<(u32, i64, i64), ChunkMeta>,
    keep_lod: u32,
) -> u64 {
    meta.retain(|(lod, _, _), _| *lod == keep_lod);
    meta.values().map(|m| m.bytes).sum()
}

/// Top-left canvas position of chunk `(cx, cy)` at a given chunk span.
pub(crate) fn chunk_origin(cx: i64, cy: i64, chunk_canvas_size: i32) -> Point<f64, Logical> {
    let size = f64::from(chunk_canvas_size);
    Point::from((cx as f64 * size, cy as f64 * size))
}

/// Chunk indices `(cx, cy)` whose canvas rect intersects `viewport`, a whole
/// rect inside the exact range (see [`exact_chunk_span`]). Infinite grid — no
/// image bounds, no wrap. `div_euclid` handles negative canvas coords.
pub(crate) fn visible_chunks(
    viewport: Rectangle<f64, Logical>,
    chunk_canvas_size: i32,
) -> Vec<(i64, i64)> {
    if chunk_canvas_size <= 0 || viewport.size.w <= 0.0 || viewport.size.h <= 0.0 {
        return Vec::new();
    }
    let index = |v: f64| v.div_euclid(f64::from(chunk_canvas_size)) as i64;
    let cx_min = index(viewport.loc.x);
    let cx_max = index(viewport.loc.x + viewport.size.w - 1.0);
    let cy_min = index(viewport.loc.y);
    let cy_max = index(viewport.loc.y + viewport.size.h - 1.0);
    let mut out =
        Vec::with_capacity(((cx_max - cx_min + 1) * (cy_max - cy_min + 1)).max(0) as usize);
    for cy in cy_min..=cy_max {
        for cx in cx_min..=cx_max {
            out.push((cx, cy));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<f64, Logical> {
        Rectangle::new(Point::from((x, y)), (w, h).into()).to_f64()
    }

    #[test]
    fn chunk_origin_basic() {
        assert_eq!(chunk_origin(0, 0, 1024), Point::from((0.0, 0.0)));
        assert_eq!(chunk_origin(1, 0, 1024), Point::from((1024.0, 0.0)));
        assert_eq!(chunk_origin(0, 1, 1024), Point::from((0.0, 1024.0)));
        assert_eq!(chunk_origin(-1, -2, 1024), Point::from((-1024.0, -2048.0)));
    }

    #[test]
    fn visible_single_chunk() {
        assert_eq!(visible_chunks(rect(100, 100, 100, 100), 1024), vec![(0, 0)]);
    }

    #[test]
    fn visible_spans_horizontal_pair() {
        assert_eq!(
            visible_chunks(rect(1000, 100, 100, 100), 1024),
            vec![(0, 0), (1, 0)]
        );
    }

    #[test]
    fn visible_spans_2x2() {
        assert_eq!(
            visible_chunks(rect(1000, 1000, 100, 100), 1024),
            vec![(0, 0), (1, 0), (0, 1), (1, 1)]
        );
    }

    #[test]
    fn visible_negative_canvas() {
        // Viewport straddling the origin: covers chunks (-1,-1)..(0,0).
        assert_eq!(
            visible_chunks(rect(-100, -100, 200, 200), 1024),
            vec![(-1, -1), (0, -1), (-1, 0), (0, 0)]
        );
    }

    #[test]
    fn visible_exact_boundary() {
        // Viewport exactly one chunk wide starting at a boundary → one chunk.
        assert_eq!(visible_chunks(rect(1024, 0, 1024, 1), 1024), vec![(1, 0)]);
    }

    #[test]
    fn visible_empty_viewport() {
        assert!(visible_chunks(rect(0, 0, 0, 100), 1024).is_empty());
        assert!(visible_chunks(rect(0, 0, 100, 0), 1024).is_empty());
    }

    #[test]
    fn visible_zero_chunk_size() {
        assert!(visible_chunks(rect(0, 0, 100, 100), 0).is_empty());
    }

    /// 2^53 - 2^21: a whole number of chunks at every LOD, as near the edge of
    /// the exact range as a viewport and two coarsest chunks of margin allow.
    const NEAR_LIMIT: f64 = 9_007_199_252_643_840.0;

    /// Far out, past where an i32 index overflows and up to the edge of the
    /// exact range, the visible chunks are the base chunks moved by whole
    /// chunks, and each sits where its base chunk does against the viewport.
    #[test]
    fn far_chunks_are_the_base_chunks_translated() {
        let base = rect(-300, 500, 802, 602);
        let coarsest = BASE_CHUNK_CANVAS << (N_LODS - 1);
        for size in [BASE_CHUNK_CANVAS, coarsest] {
            let want = visible_chunks(base, size);
            for shift in [3e12, -3e12, NEAR_LIMIT, -NEAR_LIMIT] {
                let shift_chunks = (shift / f64::from(size)).round() as i64;
                let d = shift_chunks as f64 * f64::from(size);
                let far = Rectangle::new(base.loc + Point::from((d, -d)), base.size);
                assert!(
                    exact_chunk_span(far, 2.0 * f64::from(coarsest)),
                    "test setup: {shift} is inside the exact range"
                );
                let got = visible_chunks(far, size);
                let moved: Vec<_> = want
                    .iter()
                    .map(|&(cx, cy)| (cx + shift_chunks, cy - shift_chunks))
                    .collect();
                assert_eq!(got, moved, "size {size}, shift {shift}");
                for (&(cx, cy), &(bx, by)) in got.iter().zip(&want) {
                    assert_eq!(
                        chunk_origin(cx, cy, size) - far.loc,
                        chunk_origin(bx, by, size) - base.loc,
                        "size {size}, shift {shift}"
                    );
                }
            }
        }
    }

    fn meta(bytes: u64) -> ChunkMeta {
        ChunkMeta {
            bytes,
            last_touched_frame: 0,
        }
    }

    #[test]
    fn retain_lod_meta_keeps_only_the_given_lod() {
        let mut m: HashMap<(u32, i64, i64), ChunkMeta> = [
            ((0, 0, 0), meta(100)),
            ((1, 0, 0), meta(200)),
            ((2, 0, 0), meta(300)),
        ]
        .into_iter()
        .collect();
        retain_lod_meta(&mut m, 2);
        assert_eq!(m.keys().collect::<Vec<_>>(), vec![&(2, 0, 0)]);
    }

    #[test]
    fn retain_lod_meta_returns_the_sum_of_what_survives() {
        let mut m: HashMap<(u32, i64, i64), ChunkMeta> = [
            ((0, 0, 0), meta(100)),
            ((2, 0, 0), meta(300)),
            ((2, 1, 0), meta(50)),
        ]
        .into_iter()
        .collect();
        let total = retain_lod_meta(&mut m, 2);
        assert_eq!(
            total, 350,
            "must be the sum of the surviving entries' bytes"
        );
        // The whole point: entries survive, so a zeroed counter would
        // permanently under-report the cache and break budget enforcement.
        assert_ne!(total, 0);
    }

    #[test]
    fn retain_lod_meta_all_finer_than_keep_empties_the_map_and_returns_zero() {
        let mut m: HashMap<(u32, i64, i64), ChunkMeta> =
            [((0, 0, 0), meta(100)), ((1, 0, 0), meta(200))]
                .into_iter()
                .collect();
        let total = retain_lod_meta(&mut m, 5);
        assert_eq!(total, 0);
        assert!(m.is_empty());
    }

    #[test]
    fn retain_lod_meta_empty_map_returns_zero() {
        let mut m: HashMap<(u32, i64, i64), ChunkMeta> = HashMap::new();
        assert_eq!(retain_lod_meta(&mut m, 0), 0);
    }
}
