//! Magnified, everything a window or stand-in draws lands on the device-pixel
//! grid together: its edge follows a camera that moves a fraction of a canvas
//! px, and what is drawn from the exact camera (a closing snapshot, a fade)
//! starts where it was. Baked background chunks land the same way and still
//! meet edge to edge.
//!
//! `#[ignore]`d like the other GL scenarios; each takes [`gl::lock`] first.

use image::RgbaImage;
use smithay::backend::renderer::element::Element;
use smithay::output::Output;
use smithay::utils::{Physical, Point, Rectangle, Scale, Size};
use wayland_client::protocol::wl_surface::WlSurface;

use driftwm::stage::PinnedSite;

use crate::render::OutputRenderElements;

use super::client::ClientId;
use super::real::TempDir;
use super::render_pixels::solid_bgra;
use super::{
    Fixture, config, gl, map_window_shm, park_view, settle, tick_until_settled, window_by_app_id,
};

/// BGRA, as the buffers hold it, and the RGBA the readback shows.
const PAINT: [u8; 4] = [0x30, 0x60, 0xC0, 0xFF];
const PAINT_RGBA: [u8; 4] = [0xC0, 0x60, 0x30, 0xFF];
const OTHER: [u8; 4] = [0xC0, 0x60, 0x30, 0xFF];
const OTHER_RGBA: [u8; 4] = [0x30, 0x60, 0xC0, 0xFF];

/// Bare opaque windows: nothing but their content to find an edge by.
const BARE: &str = "[background]\n\
    type = \"none\"\n\
    \n\
    [decorations]\n\
    default_mode = \"none\"\n\
    \n\
    [effects]\n\
    animation_scale = 1.0\n\
    \n\
    [zoom]\n\
    max = 8\n";

/// A stand-in with nothing around its bar and body.
const BARE_STAND_IN: &str = "[background]\n\
    type = \"none\"\n\
    \n\
    [decorations]\n\
    default_mode = \"client\"\n\
    bg_color = \"#2a3f5f\"\n\
    border_width = 0\n\
    shadow = false\n\
    \n\
    [effects]\n\
    animation_scale = 1.0\n\
    \n\
    [zoom]\n\
    max = 8\n";

/// The window the scenarios place, logical, and where.
const WINDOW: (u16, u16) = (100, 60);
const WINDOW_AT: (i32, i32) = (100, 50);
/// A camera `y` that has the window's top at 40 logical px at zoom 8, and a
/// row through it.
const CAMERA_Y: f64 = 45.0;
const ROW: f64 = 100.0;

struct Scene {
    f: Fixture,
    output: Output,
    physical: (i32, i32),
    scale: f64,
}

impl Scene {
    fn new(toml: &str, logical: (u16, u16), scale: f64) -> Option<Self> {
        let renderer = gl::surfaceless_renderer("zoom placement")?;
        let mut f = Fixture::with_config(config(toml));
        // Closing snapshots and fades outlive a scenario's last frame.
        f.skip_baseline_check();
        let physical = (
            (f64::from(logical.0) * scale).round() as i32,
            (f64::from(logical.1) * scale).round() as i32,
        );
        let output = f.add_output_scaled(1, (physical.0 as u16, physical.1 as u16), scale);
        gl::install(&mut f, renderer);
        Some(Self {
            f,
            output,
            physical,
            scale,
        })
    }

    fn view(&mut self, camera: (f64, f64), zoom: f64) {
        park_view(&mut self.f, Point::from(camera), zoom);
        self.f.state().update_output_from_camera();
    }

    fn elements(&mut self) -> Vec<OutputRenderElements> {
        let mut backend = self.f.state().backend.take().expect("renderer installed");
        let elements = crate::render::compose_frame(
            self.f.state(),
            backend.renderer(),
            &self.output,
            Vec::new(),
        );
        self.f.state().backend = Some(backend);
        elements
    }

    fn frame(&mut self) -> RgbaImage {
        let elements = self.elements();
        let refs: Vec<&OutputRenderElements> = elements.iter().collect();
        let mut backend = self.f.state().backend.take().expect("renderer installed");
        let bytes = crate::render::render_elements_to_rgba(
            backend.renderer(),
            Size::<i32, Physical>::from(self.physical),
            Scale::from(self.scale),
            &refs,
        );
        self.f.state().backend = Some(backend);
        let (w, h) = (self.physical.0 as u32, self.physical.1 as u32);
        RgbaImage::from_raw(w, h, bytes.unwrap()).unwrap()
    }

    /// A [`WINDOW`]-sized window painted `bgra` throughout, at canvas `at`.
    fn map_painted(
        &mut self,
        app_id: &str,
        at: (i32, i32),
        bgra: [u8; 4],
    ) -> (ClientId, WlSurface) {
        let f = &mut self.f;
        let id = f.add_client();
        let texels = (
            (f64::from(WINDOW.0) * self.scale).ceil() as i32,
            (f64::from(WINDOW.1) * self.scale).ceil() as i32,
        );
        let pixels = solid_bgra(texels.0, texels.1, bgra, false);
        let surface = map_window_shm(f, id, app_id, WINDOW, texels, &pixels);
        let window = window_by_app_id(f, app_id).unwrap();
        // Mapping may have armed a flight toward the window.
        park_view(f, Point::from((0.0, 0.0)), 1.0);
        f.state().map_window(window, at, false);
        tick_until_settled(f);
        (id, surface)
    }

    /// The physical row `logical_y` logical px down.
    fn row(&self, logical_y: f64) -> u32 {
        (logical_y * self.scale) as u32
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        self.f.state().render.remove_output(&self.output.name());
        gl::uninstall(&mut self.f);
    }
}

/// The first x in row `y` that is drawn opaque.
fn left_edge(img: &RgbaImage, y: u32) -> Option<u32> {
    (0..img.width()).find(|&x| img.get_pixel(x, y)[3] > 127)
}

/// The first x in row `y` of exactly `rgba`.
fn first_of(img: &RgbaImage, y: u32, rgba: [u8; 4]) -> Option<u32> {
    (0..img.width()).find(|&x| img.get_pixel(x, y).0 == rgba)
}

fn assert_within_a_px(got: u32, exact: f64, what: &str) {
    assert!(
        (f64::from(got) - exact).abs() <= 1.0,
        "{what}: the edge is at {got}, exactly it is {exact}"
    );
}

/// At zoom 8 a canvas px is 8 device px. The pre-zoom grid alone holds the
/// window still for half a canvas px, then jumps it by 8; on the device grid
/// it follows the camera a quarter of a canvas px at a time.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_window_follows_a_camera_moving_a_fraction_of_a_canvas_px() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(BARE, (1000, 200), 1.0) else {
        return;
    };
    scene.map_painted("window", WINDOW_AT, PAINT);
    for camera_x in [0.0, 0.25, 0.5, 0.75] {
        scene.view((camera_x, CAMERA_Y), 8.0);
        let frame = scene.frame();
        let edge = first_of(&frame, scene.row(ROW), PAINT_RGBA).expect("the window is drawn");
        let exact = (f64::from(WINDOW_AT.0) - camera_x) * 8.0;
        assert_within_a_px(edge, exact, &format!("camera {camera_x}"));
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_window_lands_within_a_px_at_a_fractional_output_scale() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(BARE, (1000, 200), 1.5) else {
        return;
    };
    scene.map_painted("window", WINDOW_AT, PAINT);
    scene.view((0.3, CAMERA_Y), 8.0);
    let frame = scene.frame();
    let edge = first_of(&frame, scene.row(ROW), PAINT_RGBA).expect("the window is drawn");
    assert_within_a_px(edge, (100.0 - 0.3) * 1.5 * 8.0, "scale 1.5");
}

/// A closing window's snapshot is drawn at the exact camera; the window must
/// already have been there, or it jumps by up to half a canvas px as it
/// starts to fade.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_window_starts_its_close_where_it_was_drawn() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(BARE, (1000, 200), 1.0) else {
        return;
    };
    let (id, surface) = scene.map_painted("window", WINDOW_AT, PAINT);
    scene.view((0.5, CAMERA_Y), 8.0);
    let row = scene.row(ROW);
    let live = left_edge(&scene.frame(), row).expect("the window is drawn");

    scene.f.client(id).window(&surface).destroy();
    scene.f.roundtrip(id);
    assert_eq!(
        scene.f.state().closing_snapshots.len(),
        1,
        "test setup bug: the window closes with a fade"
    );
    let closing = left_edge(&scene.frame(), row).expect("the snapshot is drawn");

    assert!(
        live.abs_diff(closing) <= 1,
        "live at {live}, closing at {closing}"
    );
}

/// Of a window 100 canvas px wide, only the last 0.4 are in view: 3.2 device
/// px at zoom 8. A cull from the camera rounded to the nearest canvas px drops
/// the window, though it reaches onto the output.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_window_poking_a_fraction_of_a_canvas_px_into_view_is_drawn() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(BARE, (1000, 200), 1.0) else {
        return;
    };
    scene.map_painted("window", WINDOW_AT, PAINT);
    let right = f64::from(WINDOW_AT.0) + f64::from(WINDOW.0);
    scene.view((right - 0.4, CAMERA_Y), 8.0);
    let frame = scene.frame();
    let row = scene.row(ROW);
    for x in 0..3 {
        assert_eq!(
            frame.get_pixel(x, row).0,
            PAINT_RGBA,
            "x = {x} shows the window"
        );
    }
}

/// A dismissed stand-in fades from where it was drawn, and both sit within a
/// px of where the camera puts them.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_stand_in_fades_out_where_it_was_drawn() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(BARE_STAND_IN, (1000, 200), 1.0) else {
        return;
    };
    let id = scene.f.state().insert_suspended_for_test(
        1,
        (100, 100),
        Size::from((200, 150)),
        "fill",
        "Fill",
    );
    tick_until_settled(&mut scene.f);
    scene.view((99.5, 120.0), 8.0);
    let row = scene.row(50.0);
    let exact = (100.0 - 99.5) * 8.0;

    let live = left_edge(&scene.frame(), row).expect("the stand-in is drawn");
    scene.f.state().dismiss_suspended(id);
    assert_eq!(
        scene.f.state().standin_fades.len(),
        1,
        "test setup bug: the stand-in fades out"
    );
    let fading = left_edge(&scene.frame(), row).expect("the fade is drawn");

    assert_within_a_px(live, exact, "the stand-in");
    assert_within_a_px(fading, exact, "its fade");
    assert!(
        live.abs_diff(fading) <= 1,
        "live at {live}, fading at {fading}"
    );
}

/// Two windows docked with no gap move as one on the device grid: each takes
/// its own offset, and at a whole output scale the two are the same.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn magnified_docked_windows_show_no_background_between_them() {
    let _gl = gl::lock();
    for scale in [1.0, 2.0] {
        let Some(mut scene) = Scene::new(BARE, (400, 100), scale) else {
            return;
        };
        scene.map_painted("left", WINDOW_AT, PAINT);
        let seam_x = WINDOW_AT.0 + i32::from(WINDOW.0);
        scene.map_painted("right", (seam_x, WINDOW_AT.1), OTHER);
        for fraction in [0.0, 0.25, 0.5, 0.75] {
            let camera_x = 160.0 + fraction;
            scene.view((camera_x, CAMERA_Y), 8.0);
            let frame = scene.frame();
            let row = scene.row(60.0);
            let what = format!("scale {scale}, camera {camera_x}");

            let right = first_of(&frame, row, OTHER_RGBA).expect("the right window is drawn");
            let exact = (f64::from(seam_x) - camera_x) * scale * 8.0;
            assert_within_a_px(right, exact, &what);
            let gaps: Vec<u32> = (0..frame.width())
                .filter(|&x| frame.get_pixel(x, row)[3] == 0)
                .collect();
            assert!(gaps.is_empty(), "{what}: background at {gaps:?}");
        }
    }
}

/// A zoom anchored at the screen's top-left corner leaves the camera where it
/// is; a window pinned to the screen is still drawn at its pin afterwards, out
/// of a zoomed-out view and into a magnified one alike.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_pinned_window_is_drawn_at_its_pin_after_a_zoom_that_keeps_the_camera() {
    let _gl = gl::lock();
    for (from, to) in [(0.5, 0.9), (1.0, 4.0)] {
        let Some(mut scene) = Scene::new(BARE, (1920, 1080), 1.0) else {
            return;
        };
        scene.map_painted("pinned", WINDOW_AT, PAINT);
        let window = window_by_app_id(&mut scene.f, "pinned").unwrap();
        let pin = PinnedSite {
            output: scene.output.name(),
            screen_pos: Point::from((1500, 700)),
            edge: None,
            limited: None,
        };
        scene.f.state().stage.set_pin(&window, pin);
        scene.view((0.0, 0.0), from);

        let output = scene.output.clone();
        let corner = Point::from((0.0, 0.0));
        scene
            .f
            .state()
            .set_camera_anchor(&output, corner, corner, to);
        settle(&mut scene.f);
        assert_eq!(
            (scene.f.state().zoom(), scene.f.state().camera()),
            (to, corner),
            "test setup bug: the zoom lands and the camera stays"
        );

        let frame = scene.frame();
        let inside = (
            1500 + u32::from(WINDOW.0) / 2,
            700 + u32::from(WINDOW.1) / 2,
        );
        assert_eq!(
            frame.get_pixel(inside.0, inside.1).0,
            PAINT_RGBA,
            "{from} to {to}: the pinned window is drawn at its pin"
        );
    }
}

/// Stripes fixed to the canvas, with `u_camera` and nothing else that moves,
/// so the background bakes into chunks.
const STRIPES: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;
void main() {
    vec2 canvas = v_coords * size + u_camera;
    gl_FragColor = vec4(step(0.5, fract(canvas.x / 64.0)), 0.0, 0.0, 1.0);
}
"#;

/// A camera 0.3 past a whole canvas px on both axes, with the chunk corner at
/// the canvas origin in view.
const CHUNK_CAMERA: (f64, f64) = (-10.7, -5.7);

/// The rects of the baked chunks a frame at zoom 4 draws, once they are baked.
fn chunk_rects(dir: &TempDir, scale: f64) -> Option<Vec<Rectangle<i32, Physical>>> {
    let shader = dir.path().join("stripes.glsl");
    std::fs::write(&shader, STRIPES).unwrap();
    let toml = format!(
        "[background]\n\
         type = \"shader\"\n\
         path = \"{}\"\n\
         cache_shader = true\n\
         \n\
         [zoom]\n\
         max = 4\n",
        shader.display()
    );
    let mut scene = Scene::new(&toml, (400, 300), scale)?;
    scene.view(CHUNK_CAMERA, 4.0);
    let mut rects = Vec::new();
    // Chunks bake a few a frame.
    for _ in 0..8 {
        rects = scene
            .elements()
            .iter()
            .filter_map(|e| match e {
                OutputRenderElements::TileBgChunk(chunk) => {
                    Some(chunk.geometry(Scale::from(scale)))
                }
                _ => None,
            })
            .collect();
    }
    assert!(!rects.is_empty(), "test setup bug: the background is baked");
    Some(rects)
}

/// The chunk edges at the canvas origin, the only ones in view, sit within a
/// px of where the camera puts them.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_background_chunk_edge_lands_within_a_px() {
    let _gl = gl::lock();
    let dir = TempDir::new();
    for scale in [2.0, 1.5] {
        let Some(rects) = chunk_rects(&dir, scale) else {
            return;
        };
        let exact = (-CHUNK_CAMERA.0 * scale * 4.0, -CHUNK_CAMERA.1 * scale * 4.0);
        let left: Vec<i32> = rects.iter().map(|r| r.loc.x).filter(|&x| x > 0).collect();
        let top: Vec<i32> = rects.iter().map(|r| r.loc.y).filter(|&y| y > 0).collect();
        assert!(
            !left.is_empty() && !top.is_empty(),
            "test setup bug: chunk edges in view at scale {scale}"
        );
        for x in left {
            assert!(
                (f64::from(x) - exact.0).abs() <= 1.0,
                "scale {scale}: x {x} against {}",
                exact.0
            );
        }
        for y in top {
            assert!(
                (f64::from(y) - exact.1).abs() <= 1.0,
                "scale {scale}: y {y} against {}",
                exact.1
            );
        }
    }
}

/// At scale 1.2 a chunk is 1228.8 physical px across, so neighbours round
/// differently before the zoom. Magnified, every chunk edge in view is still
/// where the next chunk starts.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn magnified_background_chunks_meet_edge_to_edge_at_a_fractional_scale() {
    let _gl = gl::lock();
    let dir = TempDir::new();
    let Some(rects) = chunk_rects(&dir, 1.2) else {
        return;
    };
    let physical = ((400.0 * 1.2) as i32, (300.0 * 1.2) as i32);
    let mut far_edges = 0;
    for r in &rects {
        let (right, bottom) = (r.loc.x + r.size.w, r.loc.y + r.size.h);
        if (1..physical.0).contains(&right) {
            far_edges += 1;
            assert!(
                rects.iter().any(|n| n.loc.x == right),
                "no chunk starts at the right edge {right} of {r:?}"
            );
        }
        if (1..physical.1).contains(&bottom) {
            far_edges += 1;
            assert!(
                rects.iter().any(|n| n.loc.y == bottom),
                "no chunk starts at the bottom edge {bottom} of {r:?}"
            );
        }
    }
    assert!(far_edges > 0, "test setup bug: a chunk ends in view");
}

/// A tiled pyramidal RGB TIFF at `path`, one page per `(width, height)` in
/// `levels`, cut into 256 px tiles as a pyramid tool writes them.
fn write_tiled_pyramid(path: &std::path::Path, levels: &[(u32, u32)]) {
    use tiff::encoder::TiffEncoder;
    use tiff::tags::Tag;
    const TILE: u32 = 256;
    let file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let mut encoder = TiffEncoder::new(file).unwrap();
    let tile = vec![0x80u8; (TILE * TILE * 3) as usize];
    for &(w, h) in levels {
        let tiles = w.div_ceil(TILE) * h.div_ceil(TILE);
        let mut page = encoder.image_directory().unwrap();
        let offsets: Vec<u32> = (0..tiles)
            .map(|_| page.write_data(&tile[..]).unwrap() as u32)
            .collect();
        let counts = vec![tile.len() as u32; tiles as usize];
        page.write_tag(Tag::ImageWidth, w).unwrap();
        page.write_tag(Tag::ImageLength, h).unwrap();
        page.write_tag(Tag::BitsPerSample, &[8u16, 8, 8][..])
            .unwrap();
        page.write_tag(Tag::Compression, 1u16).unwrap();
        page.write_tag(Tag::PhotometricInterpretation, 2u16)
            .unwrap();
        page.write_tag(Tag::SamplesPerPixel, 3u16).unwrap();
        page.write_tag(Tag::TileWidth, TILE).unwrap();
        page.write_tag(Tag::TileLength, TILE).unwrap();
        page.write_tag(Tag::TileOffsets, &offsets[..]).unwrap();
        page.write_tag(Tag::TileByteCounts, &counts[..]).unwrap();
        page.finish().unwrap();
    }
}

/// The pyramid's finest page is wider than the coarsest one a frame decodes
/// whole, so the view draws it as 1024 px chunks of tiles. Centred on the
/// canvas origin and repeating, it has a chunk edge at x = -128 and a repeat
/// edge at y = 128.
const PYRAMID: [(u32, u32); 2] = [(4352, 256), (2176, 128)];
const PYRAMID_CORNER: (f64, f64) = (-128.0, 128.0);

/// The rects of the image chunks a frame at zoom 4 draws around
/// [`PYRAMID_CORNER`], once their tiles have decoded.
fn image_chunk_rects(dir: &TempDir, scale: f64) -> Option<Vec<Rectangle<i32, Physical>>> {
    let image = dir.path().join("pyramid.tif");
    if !image.exists() {
        write_tiled_pyramid(&image, &PYRAMID);
    }
    let toml = format!(
        "[background]\n\
         type = \"tile\"\n\
         path = \"{}\"\n\
         \n\
         [zoom]\n\
         max = 4\n",
        image.display()
    );
    let mut scene = Scene::new(&toml, (400, 300), scale)?;
    scene.view(
        (
            PYRAMID_CORNER.0 + CHUNK_CAMERA.0,
            PYRAMID_CORNER.1 + CHUNK_CAMERA.1,
        ),
        4.0,
    );
    let output = Rectangle::from_size(Size::from(scene.physical));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let rects: Vec<_> = scene
            .elements()
            .iter()
            .filter_map(|e| match e {
                OutputRenderElements::TileBgChunk(chunk) => {
                    Some(chunk.geometry(Scale::from(scale)))
                }
                _ => None,
            })
            // The plane the chunks are drawn over spans the whole output.
            .filter(|r| !r.contains_rect(output))
            .collect();
        let loading =
            scene.f.state().render.cached_tile_chunks[&scene.output.name()].has_pending_loads();
        if rects.len() == 4 && !loading {
            return Some(rects);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "test setup bug: the four chunks around the corner decode, {} so far",
            rects.len()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Image chunks place each corner on its own: at every scale the four chunks
/// around the corner meet at one column and one row of px, within a px of
/// where the camera puts them, though at 1.2 a chunk is 1228.8 physical px
/// across.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn magnified_image_chunks_meet_within_a_px_of_their_corner() {
    let _gl = gl::lock();
    let dir = TempDir::new();
    for scale in [2.0, 1.5, 1.2] {
        let Some(rects) = image_chunk_rects(&dir, scale) else {
            return;
        };
        let physical = (
            (400.0 * scale).round() as i32,
            (300.0 * scale).round() as i32,
        );
        let exact = (-CHUNK_CAMERA.0 * scale * 4.0, -CHUNK_CAMERA.1 * scale * 4.0);
        let in_view = |edges: Vec<i32>, side: i32| {
            let mut edges: Vec<i32> = edges
                .into_iter()
                .filter(|e| (1..side).contains(e))
                .collect();
            edges.sort_unstable();
            edges.dedup();
            edges
        };
        let xs = in_view(
            rects
                .iter()
                .flat_map(|r| [r.loc.x, r.loc.x + r.size.w])
                .collect(),
            physical.0,
        );
        let ys = in_view(
            rects
                .iter()
                .flat_map(|r| [r.loc.y, r.loc.y + r.size.h])
                .collect(),
            physical.1,
        );
        assert!(
            xs.len() == 1 && (f64::from(xs[0]) - exact.0).abs() <= 1.0,
            "scale {scale}: the chunks meet at x {xs:?}, exactly {}",
            exact.0
        );
        assert!(
            ys.len() == 1 && (f64::from(ys[0]) - exact.1).abs() <= 1.0,
            "scale {scale}: the chunks meet at y {ys:?}, exactly {}",
            exact.1
        );
    }
}
