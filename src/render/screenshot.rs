//! Off-screen capture of canvas regions to PNG, for `driftwm msg screenshot`.
//!
//! A capture is a virtual viewport — a canvas rectangle rendered at a chosen
//! DPI, independent of any output's current zoom. Captures larger than the GPU's
//! max texture size are rendered tile-by-tile, which is what lets a capture
//! exceed what's on screen; each row of tiles goes to a worker thread that
//! encodes it into the file, so memory holds a band of rows, never the image.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;

use smithay::backend::renderer::gles::GlesRenderer;
use smithay::utils::{Logical, Physical, Scale, Size};

use driftwm::canvas::CanvasRect;

use super::canvas_edge::capture_void_elements;
use super::capture::render_elements_to_rgba;
use super::capture_background::CaptureBackground;
use super::{OutputRenderElements, compose_capture_elements};

/// Largest single offscreen tile dimension. Every real GPU supports ≥4096;
/// staying at/under it avoids querying `GL_MAX_TEXTURE_SIZE` while still tiling
/// arbitrarily large captures.
pub(crate) const MAX_TILE: i32 = 4096;

/// Hard ceiling per side on a capture, whose render holds the event loop until
/// it is done.
pub(crate) const MAX_DIM: i32 = 16384;

/// Most bytes of finished rows in one band, so a capture's memory stays flat
/// whatever its size: 1024 rows at [`MAX_DIM`] wide.
const MAX_BAND_BYTES: usize = 64 << 20;

/// Dimensions of a written capture.
pub struct Capture {
    pub width: u32,
    pub height: u32,
}

/// Render `region` (internal canvas coords: top-left, Y-down) at `dpi_scale`
/// pixels per canvas unit, tiling to honor the texture-size limit, and write a
/// PNG to `path`. Windows are drawn with their full chrome (title bar, border,
/// rounded corners, shadow); `include_background` adds the canvas background
/// (off for an isolated `window` capture, which stays transparent). When
/// `isolate` is `Some`, only that element (client or suspended stand-in) is
/// composed — see [`compose_capture_elements`].
pub fn capture_region_to_png(
    state: &mut crate::state::DriftWm,
    renderer: &mut GlesRenderer,
    region: CanvasRect,
    dpi_scale: f64,
    include_background: bool,
    isolate: Option<&crate::state::StageWindow>,
    path: &Path,
) -> Result<Capture, String> {
    let size = capture_size(region, dpi_scale)?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let mut png = PngStream::start(path, size, std::io::BufWriter::new)?;
    render_bands(
        state,
        renderer,
        region,
        dpi_scale,
        size,
        include_background,
        isolate,
        MAX_TILE,
        MAX_BAND_BYTES,
        |band| png.send(band),
    )?;
    png.finish()?;

    Ok(Capture {
        width: size.w as u32,
        height: size.h as u32,
    })
}

/// The picture [`capture_region_to_png`] writes, rendered in tiles of at most
/// `max_tile` px a side.
#[cfg(test)]
pub(crate) fn render_region(
    state: &mut crate::state::DriftWm,
    renderer: &mut GlesRenderer,
    region: CanvasRect,
    dpi_scale: f64,
    include_background: bool,
    isolate: Option<&crate::state::StageWindow>,
    max_tile: i32,
) -> Result<image::RgbaImage, String> {
    let size = capture_size(region, dpi_scale)?;
    let mut buf = Vec::with_capacity(size.w as usize * size.h as usize * 4);
    render_bands(
        state,
        renderer,
        region,
        dpi_scale,
        size,
        include_background,
        isolate,
        max_tile,
        MAX_BAND_BYTES,
        |band| {
            buf.extend_from_slice(&band);
            Ok(())
        },
    )?;
    image::RgbaImage::from_raw(size.w as u32, size.h as u32, buf)
        .ok_or_else(|| "internal error: capture buffer size mismatch".into())
}

/// The pixel size of `region` at `dpi_scale`.
fn capture_size(region: CanvasRect, dpi_scale: f64) -> Result<Size<i32, Physical>, String> {
    if !(dpi_scale.is_finite() && dpi_scale > 0.0) {
        return Err("scale must be a positive number".into());
    }
    if region.size.w <= 0 || region.size.h <= 0 {
        return Err("capture region is empty".into());
    }

    let total_w = (region.size.w as f64 * dpi_scale).round() as i32;
    let total_h = (region.size.h as f64 * dpi_scale).round() as i32;
    if total_w <= 0 || total_h <= 0 {
        return Err("capture resolves to zero pixels".into());
    }
    if total_w > MAX_DIM || total_h > MAX_DIM {
        return Err(format!(
            "capture {total_w}x{total_h}px exceeds the {MAX_DIM}px per-side limit — \
             lower --scale or shrink the region"
        ));
    }
    Ok(Size::from((total_w, total_h)))
}

/// Rows per band of a capture `width` px wide: as many as `max_band_bytes`
/// holds, at least one, at most a tile's height. A wide capture renders shorter
/// tiles rather than a band past the bound.
fn band_rows(width: i32, max_tile: i32, max_band_bytes: usize) -> i32 {
    (max_band_bytes / (width as usize * 4)).clamp(1, max_tile as usize) as i32
}

/// Render `size` px of `region` at `dpi_scale` in tiles of at most `max_tile`
/// px a side, handing `sink` each band of finished rows, top to bottom:
/// full-width RGBA, [`band_rows`] tall. An error from `sink` stops the render.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_bands(
    state: &mut crate::state::DriftWm,
    renderer: &mut GlesRenderer,
    region: CanvasRect,
    dpi_scale: f64,
    size: Size<i32, Physical>,
    include_background: bool,
    isolate: Option<&crate::state::StageWindow>,
    max_tile: i32,
    max_band_bytes: usize,
    mut sink: impl FnMut(Vec<u8>) -> Result<(), String>,
) -> Result<(), String> {
    let dst_stride = size.w as usize * 4;
    let tile_h = band_rows(size.w, max_tile, max_band_bytes);

    // Built once (decodes textures / coarse LODs up front), emitted per tile.
    let capture_bg = CaptureBackground::prepare(state, renderer, region, include_background);
    // One moment for every tile, or an animated background shows seams in time.
    let time = state.start_time.elapsed().as_secs_f32();

    let mut ty = 0;
    while ty < size.h {
        let th = (size.h - ty).min(tile_h);
        let mut band = vec![0u8; th as usize * dst_stride];
        let mut tx = 0;
        while tx < size.w {
            let tw = (size.w - tx).min(max_tile);

            // Virtual camera = region origin + this tile's pixel offset back in
            // canvas units, so the tile's top-left maps to (0,0) of its buffer.
            let tile_camera = smithay::utils::Point::<f64, Logical>::from((
                region.loc.x() + tx as f64 / dpi_scale,
                region.loc.y() + ty as f64 / dpi_scale,
            ));
            let tile_logical = Size::<i32, Logical>::from((
                (tw as f64 / dpi_scale).ceil() as i32,
                (th as f64 / dpi_scale).ceil() as i32,
            ));

            let mut elements = compose_capture_elements(
                state,
                renderer,
                tile_camera,
                dpi_scale,
                tile_logical,
                isolate,
            );
            // Between the widgets and the background, as on screen.
            if include_background && isolate.is_none() {
                elements.extend(capture_void_elements(
                    state,
                    tile_camera,
                    dpi_scale,
                    Size::from((tw, th)),
                ));
            }
            elements.extend(capture_bg.tile_elements(tile_camera, tile_logical, time));
            let refs: Vec<&OutputRenderElements> = elements.iter().collect();
            let bytes = render_elements_to_rgba(
                renderer,
                Size::<i32, Physical>::from((tw, th)),
                Scale::from(dpi_scale),
                &refs,
            )?;

            let src_stride = tw as usize * 4;
            for row in 0..th as usize {
                let s = row * src_stride;
                let d = row * dst_stride + tx as usize * 4;
                if s + src_stride > bytes.len() {
                    break;
                }
                band[d..d + src_stride].copy_from_slice(&bytes[s..s + src_stride]);
            }

            tx += tw;
        }
        sink(band)?;
        ty += th;
    }
    Ok(())
}

/// A PNG encoded and written by a worker thread from bands of rows, into a new
/// file beside its target that takes the target's place only once complete: a
/// failure never truncates or half-writes what the target held, and a symlink
/// at the target is replaced instead of written through. Dropped unfinished,
/// it stops the worker and removes the file.
pub(crate) struct PngStream {
    target: PathBuf,
    tmp: Option<PathBuf>,
    bands: Option<mpsc::SyncSender<Vec<u8>>>,
    worker: Option<JoinHandle<Result<(), png::EncodingError>>>,
}

impl PngStream {
    /// Create the file and start the worker that encodes a `size` px image
    /// into it through `wrap`.
    pub(crate) fn start<W: Write + Send + 'static>(
        target: &Path,
        size: Size<i32, Physical>,
        wrap: impl FnOnce(File) -> W,
    ) -> Result<Self, String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);

        let mut stream = Self {
            target: target.to_owned(),
            tmp: None,
            bands: None,
            worker: None,
        };
        let name = target
            .file_name()
            .ok_or_else(|| stream.error("the path names no file"))?;
        let mut tmp_name = std::ffi::OsString::from(".");
        tmp_name.push(name);
        tmp_name.push(format!(
            ".{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let tmp = target.with_file_name(tmp_name);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| stream.error(e))?;
        stream.tmp = Some(tmp);

        // No slack in the channel: the worker encodes one band while the next
        // renders, so at most two are ever held.
        let (bands, received) = mpsc::sync_channel(0);
        stream.bands = Some(bands);
        let out = wrap(file);
        let (width, height) = (size.w as u32, size.h as u32);
        let worker = std::thread::Builder::new()
            .name("driftwm-screenshot".into())
            .spawn(move || encode(out, width, height, received))
            .map_err(|e| stream.error(e))?;
        stream.worker = Some(worker);
        Ok(stream)
    }

    /// Hand the worker the next band, once it is done with the one before.
    pub(crate) fn send(&mut self, band: Vec<u8>) -> Result<(), String> {
        if self
            .bands
            .as_ref()
            .is_some_and(|bands| bands.send(band).is_ok())
        {
            return Ok(());
        }
        // The worker hangs up only by returning, which before the last band
        // means an error of its own: that is the one to report.
        self.join()?;
        Err(self.error("the PNG encoder stopped early"))
    }

    /// Wait for the worker to write the last band, then move the file into
    /// place.
    pub(crate) fn finish(mut self) -> Result<(), String> {
        self.bands = None;
        self.join()?;
        if let Some(tmp) = &self.tmp {
            std::fs::rename(tmp, &self.target).map_err(|e| self.error(e))?;
        }
        self.tmp = None;
        Ok(())
    }

    fn join(&mut self) -> Result<(), String> {
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        match worker.join() {
            Ok(encoded) => encoded.map_err(|e| self.error(e)),
            Err(_) => Err(self.error("the PNG encoder panicked")),
        }
    }

    fn error(&self, e: impl std::fmt::Display) -> String {
        format!("cannot write {}: {e}", self.target.display())
    }
}

impl Drop for PngStream {
    fn drop(&mut self) {
        // Hung up first, or a worker waiting for the next band never returns.
        self.bands = None;
        let _ = self.join();
        if let Some(tmp) = &self.tmp {
            let _ = std::fs::remove_file(tmp);
        }
    }
}

/// The worker: a PNG of `width` x `height` RGBA pixels from the rows received,
/// until the sender hangs up.
fn encode(
    out: impl Write,
    width: u32,
    height: u32,
    bands: mpsc::Receiver<Vec<u8>>,
) -> Result<(), png::EncodingError> {
    let mut encoder = png::Encoder::new(out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    // What `image`'s writer used by default, its fastest level that still
    // picks a filter per row: a capture can run to hundreds of megapixels.
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    let mut stream = writer.stream_writer()?;
    for band in bands {
        stream.write_all(&band)?;
    }
    stream.finish()?;
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_band_stays_within_its_bound_at_every_capture_width() {
        for width in [1, MAX_TILE, MAX_TILE + 1, MAX_DIM - 1, MAX_DIM] {
            let rows = band_rows(width, MAX_TILE, MAX_BAND_BYTES);
            assert!(
                (1..=MAX_TILE).contains(&rows),
                "{width} px wide: {rows} rows"
            );
            assert!(
                rows as usize * width as usize * 4 <= MAX_BAND_BYTES,
                "{width} px wide: {rows} rows"
            );
        }
        assert_eq!(band_rows(MAX_DIM, MAX_TILE, MAX_BAND_BYTES), 1024);
    }
}
