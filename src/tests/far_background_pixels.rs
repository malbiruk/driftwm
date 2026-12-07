//! A background a long way from the origin is drawn as it is near it. The dot
//! grid, a tiled image and a baked shader keep their phase against the canvas,
//! so a scene moved far out by a whole number of the background's periods
//! draws the same frame, and one moved by any other distance draws the frame
//! of the scene moved by the remainder only. Every background composes, without
//! panicking, at any distance.
//!
//! `#[ignore]`d like the other GL scenarios; each takes [`gl::lock`] first.

use std::path::Path;

use image::{Rgba, RgbaImage};
use smithay::output::Output;
use smithay::utils::{Logical, Physical, Point, Scale, Size};

use driftwm::canvas::CanvasLoc;

use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response, ScreenshotTarget};
use crate::render::OutputRenderElements;

use super::real::TempDir;
use super::render_pixels::solid_bgra;
use super::{Fixture, config, gl, map_window_shm, park_view, tick_until_settled, window_by_app_id};

const OUTPUT: (u16, u16) = (800, 600);
const WINDOW: (u16, u16) = (300, 200);
/// Where the window sits against the camera.
const WINDOW_AT: (f64, f64) = (200.0, 150.0);
/// The built-in dot grid's period.
const DOT: f64 = 80.0;
/// The tiled image's size; it repeats every twice that (the mirrored block).
const IMAGE: (u32, u32) = (37, 23);

const DEFAULT: &str = "type = \"default\"";

/// What a frame is checked against: the live frame, a viewport screenshot,
/// and how many of the frame's elements are baked chunks.
struct Views {
    frame: RgbaImage,
    screenshot: RgbaImage,
    chunks: usize,
}

/// A fixture with a renderer and `background` as its `[background]` table,
/// its one output's camera at `camera`. `None` when this machine has no EGL.
fn scene(background: &str, camera: Point<f64, Logical>) -> Option<(Fixture, Output)> {
    let renderer = gl::surfaceless_renderer("far background pixels")?;
    let mut f = Fixture::with_config(config(&format!(
        "[background]\n{background}\n\n\
         [decorations]\n\
         default_mode = \"client\"\n\
         shadow = false\n"
    )));
    f.skip_baseline_check();
    let output = f.add_output(1, OUTPUT);
    gl::install(&mut f, renderer);
    park_view(&mut f, camera, 1.0);
    f.state().update_output_from_camera();
    Some((f, output))
}

/// An opaque window at [`WINDOW_AT`] past `camera`.
fn map_window(f: &mut Fixture, camera: Point<f64, Logical>) {
    let id = f.add_client();
    let texels = (i32::from(WINDOW.0), i32::from(WINDOW.1));
    let pixels = solid_bgra(texels.0, texels.1, [0x30, 0x60, 0xC0, 0xFF], false);
    map_window_shm(f, id, "window", WINDOW, texels, &pixels);
    let window = window_by_app_id(f, "window").unwrap();
    // Mapping may have armed a flight toward the window.
    park_view(f, camera, 1.0);
    let at = CanvasLoc::rounded(camera + Point::from(WINDOW_AT));
    f.state().map_window(window, at, false);
    f.roundtrip(id);
    tick_until_settled(f);
}

fn render_frame(f: &mut Fixture, output: &Output) -> (RgbaImage, usize) {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let elements = crate::render::compose_frame(f.state(), backend.renderer(), output, Vec::new());
    let chunks = elements
        .iter()
        .filter(|e| matches!(e, OutputRenderElements::TileBgChunk(_)))
        .count();
    let refs: Vec<&OutputRenderElements> = elements.iter().collect();
    let size = (i32::from(OUTPUT.0), i32::from(OUTPUT.1));
    let bytes = crate::render::render_elements_to_rgba(
        backend.renderer(),
        Size::<i32, Physical>::from(size),
        Scale::from(1.0),
        &refs,
    );
    f.state().backend = Some(backend);
    let frame = RgbaImage::from_raw(size.0 as u32, size.1 as u32, bytes.unwrap()).unwrap();
    (frame, chunks)
}

fn viewport_screenshot(f: &mut Fixture, path: &Path) -> RgbaImage {
    let reply = dispatch(
        Request::Screenshot {
            target: ScreenshotTarget::Viewport,
            scale: 1.0,
            path: path.to_string_lossy().into_owned(),
        },
        f.state(),
    );
    let Ok(Response::Screenshot { .. }) = reply else {
        panic!("expected a Screenshot reply, got {reply:?}");
    };
    image::open(path).expect("open the capture").to_rgba8()
}

fn teardown(mut f: Fixture, output: &Output) {
    f.state().render.remove_output(&output.name());
    gl::uninstall(&mut f);
}

/// The scene with `background`, its camera at `camera`, with a window at
/// [`WINDOW_AT`] past the camera when `window`.
fn views_at(background: &str, camera: (f64, f64), window: bool, dir: &Path) -> Option<Views> {
    let camera = Point::from(camera);
    let (mut f, output) = scene(background, camera)?;
    if window {
        map_window(&mut f, camera);
    }
    let (frame, chunks) = render_frame(&mut f, &output);
    let screenshot = viewport_screenshot(&mut f, &dir.join("viewport.png"));
    teardown(f, &output);
    Some(Views {
        frame,
        screenshot,
        chunks,
    })
}

fn assert_same_pixels(near: &RgbaImage, far: &RgbaImage, what: &str) {
    assert_eq!(near.dimensions(), far.dimensions(), "{what}: image size");
    let differing: Vec<_> = near
        .enumerate_pixels()
        .filter(|(x, y, p)| far.get_pixel(*x, *y) != *p)
        .map(|(x, y, p)| (x, y, *p, *far.get_pixel(x, y)))
        .collect();
    assert!(
        differing.is_empty(),
        "{what}: {} pixels differ; first (x, y, near, far) = {:?}",
        differing.len(),
        differing.first()
    );
}

fn assert_same_views(near: &Views, far: &Views, what: &str) {
    assert_same_pixels(&near.frame, &far.frame, &format!("{what}: frame"));
    assert_same_pixels(
        &near.screenshot,
        &far.screenshot,
        &format!("{what}: screenshot"),
    );
}

/// The whole number of `period`s nearest `distance`.
fn periods_near(distance: f64, period: f64) -> f64 {
    (distance / period).round() * period
}

/// A 37x23 image with no two texels alike, so any shift shows.
fn write_image(dir: &Path) -> String {
    let img = RgbaImage::from_fn(IMAGE.0, IMAGE.1, |x, y| {
        Rgba([(x * 6) as u8, (y * 11) as u8, ((x + y) * 3) as u8, 255])
    });
    let path = dir.join("tile.png");
    img.save(&path).unwrap();
    path.to_string_lossy().into_owned()
}

fn tile_background(dir: &Path, mirror: bool) -> String {
    format!(
        "type = \"tile\"\npath = \"{}\"\nmirror_tile = {mirror}",
        write_image(dir)
    )
}

/// `source` written to `dir` as `name`, as a `type = "shader"` table baked by
/// `cache_shader` when `baked`.
fn shader_background(dir: &Path, name: &str, source: &str, baked: bool) -> String {
    let path = dir.join(name);
    std::fs::write(&path, source).unwrap();
    format!(
        "type = \"shader\"\npath = \"{}\"\ncache_shader = {baked}",
        path.display()
    )
}

/// Stripes fixed to the canvas, with no period the compositor knows.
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

/// A texture shader scrolling its image with the camera.
const TEXTURED: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform sampler2D tex;
uniform vec2 u_camera;
uniform vec2 u_output_size;
uniform vec2 u_texture_size;
void main() {
    vec2 canvas = v_coords * u_output_size + u_camera;
    gl_FragColor = vec4(texture2D(tex, fract(canvas / u_texture_size)).rgb, 1.0);
}
"#;

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_far_dot_grid_keeps_its_phase_against_a_window() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let far = periods_near(1e12, DOT);
    let views = |camera| views_at(DEFAULT, camera, true, temp.path());

    let Some(origin) = views((0.0, 0.0)) else {
        return;
    };
    let phase = views((37.0, 61.0)).unwrap();
    assert!(
        origin.frame != phase.frame,
        "test setup bug: the grid's phase shows in the frame"
    );
    assert_same_views(&origin, &views((far, -far)).unwrap(), "a whole period out");
    assert_same_views(
        &phase,
        &views((far + 37.0, -far + 61.0)).unwrap(),
        "out by the remainder",
    );
}

/// Under the f32 whole-number limit the dot grid gets the raw camera, over it
/// the reduced one; both draw the frame of the same phase near the origin.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_dot_grid_keeps_its_phase_across_the_f32_limit() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let limit = 16_777_216.0;
    let with_phase = |near: f64, phase: f64| near - near.rem_euclid(DOT) + phase;
    let views = |camera| views_at(DEFAULT, camera, true, temp.path());

    let Some(near) = views((37.0, 61.0)) else {
        return;
    };
    let under = (
        with_phase(limit - 100.0, 37.0),
        with_phase(100.0 - limit, 61.0),
    );
    let over = (
        with_phase(limit + 100.0, 37.0),
        with_phase(-100.0 - limit, 61.0),
    );
    assert!(under.0 <= limit && -under.1 <= limit);
    assert!(over.0 > limit && -over.1 > limit);
    assert_same_views(&near, &views(under).unwrap(), "just under the limit");
    assert_same_views(&near, &views(over).unwrap(), "just over the limit");
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_far_tiled_image_keeps_its_phase_against_a_window() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let far = (
        periods_near(1e12, 2.0 * f64::from(IMAGE.0)),
        periods_near(1e12, 2.0 * f64::from(IMAGE.1)),
    );
    for mirror in [false, true] {
        let background = tile_background(temp.path(), mirror);
        let views = |camera| views_at(&background, camera, true, temp.path());
        let what = |part: &str| format!("mirror_tile = {mirror}, {part}");

        let Some(origin) = views((0.0, 0.0)) else {
            return;
        };
        let phase = views((29.0, 17.0)).unwrap();
        assert!(
            origin.frame != phase.frame,
            "test setup bug: the image's phase shows in the frame"
        );
        assert_same_views(
            &origin,
            &views((far.0, -far.1)).unwrap(),
            &what("a whole period out"),
        );
        assert_same_views(
            &phase,
            &views((far.0 + 29.0, -far.1 + 17.0)).unwrap(),
            &what("out by the remainder"),
        );
    }
}

/// Past 2.2e12 a chunk index leaves i32. The baked dot grid draws there from
/// its chunks, the same frame as at the origin.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_far_baked_dot_grid_draws_the_frame_at_the_origin() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let background = shader_background(
        temp.path(),
        "dot_grid.glsl",
        driftwm::config::DEFAULT_SHADER,
        true,
    );
    // Whole dot periods and whole coarsest chunks, so the chunks also fall
    // where they do at the origin.
    let far = periods_near(3e12, 5.0 * 131_072.0);
    assert_eq!(far.rem_euclid(DOT), 0.0);
    let views = |camera| views_at(&background, camera, false, temp.path());

    let Some(origin) = views((0.0, 0.0)) else {
        return;
    };
    assert!(origin.chunks > 0, "test setup bug: the grid is baked");
    let far = views((far, -far)).unwrap();
    assert!(far.chunks > 0, "far out the grid draws from its chunks");
    assert_same_views(&origin, &far, "3e12 out");
}

/// A baked shader with no known period draws from its chunks there too:
/// coarse, but drawn.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_far_baked_shader_without_a_period_draws() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let background = shader_background(temp.path(), "stripes.glsl", STRIPES, true);
    let Some(far) = views_at(&background, (3e12, -3e12), false, temp.path()) else {
        return;
    };
    assert!(far.chunks > 0, "far out the stripes draw from their chunks");
    assert!(far.frame.pixels().all(|p| p[3] == 255), "every pixel drawn");
}

/// Every background the fixture can set up composes a whole frame at 1e17,
/// past where chunk indices are exact, and at 1e24, past where an i64 index
/// would saturate. A baked shader draws live there.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn every_background_composes_at_any_distance() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let image = write_image(temp.path());
    let backgrounds = [
        ("dot grid", DEFAULT.to_string(), false),
        (
            "baked dot grid",
            shader_background(
                temp.path(),
                "dot_grid.glsl",
                driftwm::config::DEFAULT_SHADER,
                true,
            ),
            true,
        ),
        (
            "baked stripes",
            shader_background(temp.path(), "stripes.glsl", STRIPES, true),
            true,
        ),
        (
            "live stripes",
            shader_background(temp.path(), "stripes.glsl", STRIPES, false),
            false,
        ),
        ("tile", tile_background(temp.path(), false), false),
        ("mirrored tile", tile_background(temp.path(), true), false),
        (
            "textured shader",
            format!(
                "{}\ntexture = \"{image}\"",
                shader_background(temp.path(), "textured.glsl", TEXTURED, false)
            ),
            false,
        ),
        (
            "wallpaper",
            format!("type = \"wallpaper\"\npath = \"{image}\""),
            false,
        ),
    ];
    for (what, background, baked) in &backgrounds {
        for camera in [(1e17, -1e17), (-1e24, 1e24)] {
            let Some(views) = views_at(background, camera, false, temp.path()) else {
                return;
            };
            let at = format!("{what} at {camera:?}");
            assert!(
                views.frame.pixels().all(|p| p[3] == 255),
                "{at}: every pixel drawn"
            );
            assert!(
                views.screenshot.pixels().all(|p| p[3] == 255),
                "{at}: every screenshot pixel drawn"
            );
            if *baked {
                assert_eq!(views.chunks, 0, "{at}: drawn live, not from chunks");
            }
        }
    }
}
