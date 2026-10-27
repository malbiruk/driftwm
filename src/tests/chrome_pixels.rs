//! Pixel-level parity between the live frame and the screenshot capture.
//!
//! `compose_frame` and `capture_region_to_png` each build window chrome — SSD
//! title bar, border ring, drop shadow, corner clip, opacity, stand-in bodies —
//! through their own compose pass. For a scene on the canvas, a frame at zoom 1
//! and a capture of the same viewport rectangle at the same scale must come out
//! byte-identical, so every scenario here renders both and compares RGBA. Each
//! also checks the frame actually shows the chrome it is about, so a scene that
//! silently draws nothing cannot pass by both paths agreeing on emptiness.
//!
//! `#[ignore]`d out of the default lane (needs Mesa's surfaceless EGL,
//! self-skipping when that is missing); each scenario takes [`gl::lock`] first.

use image::{Rgba, RgbaImage};
use smithay::output::Output;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size};

use super::client::ClientId;
use super::{Fixture, config, gl, tick_until_settled};

const SCALES: [f64; 2] = [1.0, 1.5];
const OUTPUT_LOGICAL: (u16, u16) = (800, 600);

const FOCUSED_RGB: [u8; 3] = [0xEE, 0x88, 0x33];
const UNFOCUSED_RGB: [u8; 3] = [0x55, 0x77, 0x99];
const BAR_RGB: [u8; 3] = [0x2A, 0x3F, 0x5F];

const BASE: &str = "[background]\n\
    type = \"none\"\n\
    \n\
    [decorations]\n\
    default_mode = \"client\"\n\
    border_width = 2\n\
    border_color = \"#557799\"\n\
    border_color_focused = \"#ee8833\"\n\
    bg_color = \"#2a3f5f\"\n\
    corner_radius = 9\n\
    shadow = true\n";

/// Non-uniform and opaque, so a misplaced or mis-clipped texel changes bytes.
/// Red is a constant 200 (premultiplied little-endian BGRA: byte 2) to make
/// content recognisable in the frame.
fn pattern(w: i32, h: i32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            buf[i..i + 4].copy_from_slice(&[(x * 7 % 256) as u8, (y * 5 % 256) as u8, 200, 255]);
        }
    }
    buf
}

/// As [`pattern`], with a translucent fake client shadow in the outer `inset`
/// texels — outside the window geometry the client declares.
fn pattern_with_margin(w: i32, h: i32, inset: i32) -> Vec<u8> {
    let mut buf = pattern(w, h);
    for y in 0..h {
        for x in 0..w {
            if x < inset || y < inset || x >= w - inset || y >= h - inset {
                let i = ((y * w + x) * 4) as usize;
                buf[i..i + 4].copy_from_slice(&[0, 0, 0, 0x40]);
            }
        }
    }
    buf
}

fn texels(logical: (u16, u16), scale: f64) -> (i32, i32) {
    (
        (f64::from(logical.0) * scale).ceil() as i32,
        (f64::from(logical.1) * scale).ceil() as i32,
    )
}

fn map(f: &mut Fixture, id: ClientId, app_id: &str, logical: (u16, u16), scale: f64) {
    let t = texels(logical, scale);
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id(app_id);
    window.set_title(app_id);
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_size(logical.0, logical.1);
    window.attach_shm_buffer(t, &pattern(t.0, t.1));
    window.ack_last_and_commit();
    f.double_roundtrip(id);
}

/// Map a window whose geometry sits `MARGIN` inside its buffer, as a client
/// drawing its own shadow does.
fn map_with_margin(f: &mut Fixture, id: ClientId, app_id: &str, inner: (u16, u16), scale: f64) {
    const MARGIN: i32 = 20;
    let logical = (inner.0 + 2 * MARGIN as u16, inner.1 + 2 * MARGIN as u16);
    let t = texels(logical, scale);
    let px = pattern_with_margin(t.0, t.1, (f64::from(MARGIN) * scale).round() as i32);
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id(app_id);
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_size(logical.0, logical.1);
    window.set_geometry(MARGIN, MARGIN, i32::from(inner.0), i32::from(inner.1));
    window.attach_shm_buffer(t, &px);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
}

fn render_frame(f: &mut Fixture, output: &Output, size: (i32, i32), scale: f64) -> RgbaImage {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let bytes = {
        let renderer = backend.renderer();
        let elements = crate::render::compose_frame(f.state(), renderer, output, Vec::new());
        let refs: Vec<&crate::render::OutputRenderElements> = elements.iter().collect();
        crate::render::render_elements_to_rgba(
            renderer,
            Size::<i32, Physical>::from(size),
            Scale::from(scale),
            &refs,
        )
    };
    f.state().backend = Some(backend);
    RgbaImage::from_raw(size.0 as u32, size.1 as u32, bytes.unwrap()).unwrap()
}

fn render_capture(
    f: &mut Fixture,
    region: Rectangle<i32, Logical>,
    scale: f64,
    dir: &std::path::Path,
) -> RgbaImage {
    let path = dir.join("capture.png");
    let mut backend = f.state().backend.take().expect("renderer installed");
    let result = crate::render::capture_region_to_png(
        f.state(),
        backend.renderer(),
        region,
        scale,
        false,
        None,
        &path,
    );
    f.state().backend = Some(backend);
    result.unwrap();
    image::open(&path).unwrap().to_rgba8()
}

fn viewport_region(output: &Output) -> Rectangle<i32, Logical> {
    let camera = crate::state::output_state(output).camera;
    let size = crate::state::output_logical_size(output);
    Rectangle::new(camera.to_i32_round(), size)
}

/// Panics naming the differing pixel count and the first difference, rather
/// than dumping two whole frames.
fn assert_same_pixels(frame: &RgbaImage, capture: &RgbaImage) {
    assert_eq!(frame.dimensions(), capture.dimensions(), "image size");
    let mut differing = 0;
    let mut first = None;
    for (x, y, f) in frame.enumerate_pixels() {
        let c = capture.get_pixel(x, y);
        if f != c {
            differing += 1;
            first.get_or_insert((x, y, *f, *c));
        }
    }
    assert!(
        differing == 0,
        "{differing} pixels differ; first at (x, y, frame, capture) = {first:?}"
    );
}

/// Map a scene at `scale`, render the live frame and a capture of the viewport,
/// assert they match, and hand the frame back for the scene's own checks.
/// `None` when this machine has no EGL.
fn frame_and_capture_agree(
    scale: f64,
    toml: &str,
    setup: impl FnOnce(&mut Fixture, f64),
) -> Option<RgbaImage> {
    let renderer = gl::surfaceless_renderer("chrome_pixels")?;
    let mut f = Fixture::with_config(config(toml));
    let physical = (
        (f64::from(OUTPUT_LOGICAL.0) * scale).round() as i32,
        (f64::from(OUTPUT_LOGICAL.1) * scale).round() as i32,
    );
    let output = f.add_output_scaled(1, (physical.0 as u16, physical.1 as u16), scale);
    gl::install(&mut f, renderer);

    setup(&mut f, scale);
    tick_until_settled(&mut f);
    // Text rasterizes empty until the background font scan lands, which could
    // otherwise happen between the two renders.
    let (fonts_loaded, loaded) = std::sync::mpsc::channel();
    driftwm::text::warm_fonts(move || {
        let _ = fonts_loaded.send(());
    });
    loaded
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the font scan finishes");

    let frame = render_frame(&mut f, &output, physical, scale);
    // The two passes share the border and shadow caches, which key on geometry
    // and focus but not colour, and each stand-in's cached body: emptied, the
    // capture builds its own elements instead of drawing the frame's.
    f.state().render.border_cache.clear();
    f.state().render.shadow_cache.clear();
    for element in f.state().stage.windows() {
        if let Some(s) = element.suspended() {
            s.chrome.borrow_mut().body = None;
        }
    }
    let dir = super::real::TempDir::new();
    let capture = render_capture(&mut f, viewport_region(&output), scale, dir.path());
    assert_same_pixels(&frame, &capture);

    f.state().render.remove_output(&output.name());
    gl::uninstall(&mut f);
    // With the renderer gone no fade is armed, so dismissal drops the stage,
    // decoration, border and shadow-cache entries outright.
    let stand_ins: Vec<_> = f
        .state()
        .stage
        .windows()
        .filter_map(|w| w.suspended().map(|s| s.id))
        .collect();
    for id in stand_ins {
        f.state().dismiss_suspended(id);
    }
    Some(frame)
}

fn count(img: &RgbaImage, pred: impl Fn(&Rgba<u8>) -> bool) -> usize {
    img.pixels().filter(|p| pred(p)).count()
}

fn is_solid(p: &Rgba<u8>, rgb: [u8; 3]) -> bool {
    p[3] == 255 && p.0[..3] == rgb
}

/// Black at partial alpha: the drop shadow, which nothing else paints.
fn is_shadow(p: &Rgba<u8>) -> bool {
    p[3] > 0 && p[3] < 255 && p.0[..3] == [0, 0, 0]
}

/// Opaque client content, whose red channel the pattern fixes at 200.
fn is_content(p: &Rgba<u8>) -> bool {
    p[3] == 255 && p[0] == 200
}

fn map_two(f: &mut Fixture, scale: f64) {
    let a = f.add_client();
    map(f, a, "a", (300, 200), scale);
    let b = f.add_client();
    map(f, b, "b", (260, 180), scale);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn client_side_windows_are_drawn_alike_in_frame_and_capture() {
    let _gl = gl::lock();
    for scale in SCALES {
        let Some(frame) = frame_and_capture_agree(scale, BASE, map_two) else {
            return;
        };
        assert!(count(&frame, is_content) > 0, "content at {scale}x");
        assert!(count(&frame, is_shadow) > 0, "shadow at {scale}x");
        assert!(
            count(&frame, |p| is_solid(p, FOCUSED_RGB)) > 0,
            "focused border at {scale}x"
        );
        assert!(
            count(&frame, |p| is_solid(p, UNFOCUSED_RGB)) > 0,
            "unfocused border at {scale}x"
        );
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn server_side_windows_are_drawn_alike_in_frame_and_capture() {
    let _gl = gl::lock();
    let toml = format!(
        "{BASE}\n\
         [[window_rules]]\n\
         app_id = \"a\"\n\
         decoration = \"server\"\n\
         \n\
         [[window_rules]]\n\
         app_id = \"b\"\n\
         decoration = \"server\"\n\
         border_width = 4\n\
         corner_radius = 0\n"
    );
    for scale in SCALES {
        let Some(frame) = frame_and_capture_agree(scale, &toml, map_two) else {
            return;
        };
        assert!(count(&frame, is_content) > 0, "content at {scale}x");
        assert!(count(&frame, is_shadow) > 0, "shadow at {scale}x");
        assert!(
            count(&frame, |p| is_solid(p, BAR_RGB)) > 0,
            "title bar at {scale}x"
        );
        assert!(
            count(&frame, |p| is_solid(p, FOCUSED_RGB)) > 0,
            "focused border at {scale}x"
        );
        assert!(
            count(&frame, |p| is_solid(p, UNFOCUSED_RGB)) > 0,
            "unfocused border at {scale}x"
        );
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn translucent_windows_are_drawn_alike_in_frame_and_capture() {
    let _gl = gl::lock();
    let toml = format!(
        "{BASE}\n\
         [[window_rules]]\n\
         app_id = \"a\"\n\
         decoration = \"server\"\n\
         opacity = 0.5\n\
         \n\
         [[window_rules]]\n\
         app_id = \"b\"\n\
         opacity = 0.7\n"
    );
    for scale in SCALES {
        let Some(frame) = frame_and_capture_agree(scale, &toml, map_two) else {
            return;
        };
        assert!(count(&frame, is_shadow) > 0, "shadow at {scale}x");
        let translucent_content = count(&frame, |p| p[3] > 0 && p[3] < 255 && p[0] > 0);
        assert!(translucent_content > 0, "translucent content at {scale}x");
        assert_eq!(count(&frame, is_content), 0, "no content is fully opaque");
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn decoration_modes_are_drawn_alike_in_frame_and_capture() {
    let _gl = gl::lock();
    let toml = format!(
        "{BASE}\n\
         [[window_rules]]\n\
         app_id = \"bare\"\n\
         decoration = \"none\"\n\
         \n\
         [[window_rules]]\n\
         app_id = \"min\"\n\
         decoration = \"minimal\"\n\
         border_width = 3\n\
         \n\
         [[window_rules]]\n\
         app_id = \"ssd\"\n\
         decoration = \"server\"\n"
    );
    for scale in SCALES {
        let setup = |f: &mut Fixture, scale: f64| {
            let offset = f.add_client();
            map_with_margin(f, offset, "offset", (220, 140), scale);
            let bare = f.add_client();
            map_with_margin(f, bare, "bare", (200, 120), scale);
            let min = f.add_client();
            map(f, min, "min", (180, 120), scale);
            // Its bar and ring sit at the surface origin, its clip at the
            // geometry inside the margin.
            let ssd = f.add_client();
            map_with_margin(f, ssd, "ssd", (200, 130), scale);
        };
        let Some(frame) = frame_and_capture_agree(scale, &toml, setup) else {
            return;
        };
        assert!(count(&frame, is_content) > 0, "content at {scale}x");
        assert!(count(&frame, is_shadow) > 0, "shadow at {scale}x");
        assert!(
            count(&frame, |p| is_solid(p, FOCUSED_RGB)) > 0,
            "focused border at {scale}x"
        );
        assert!(
            count(&frame, |p| is_solid(p, UNFOCUSED_RGB)) > 0,
            "unfocused border at {scale}x"
        );
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn stand_ins_are_drawn_alike_in_frame_and_capture() {
    let _gl = gl::lock();
    let toml = "[background]\n\
        type = \"none\"\n\
        \n\
        [decorations]\n\
        default_mode = \"client\"\n\
        bg_color = \"#2a3f5f\"\n\
        fg_color = \"#f0e0d0\"\n\
        border_width = 3\n\
        border_color = \"#557799\"\n\
        border_color_focused = \"#ee8833\"\n\
        corner_radius = 14\n\
        shadow = true\n";
    for scale in SCALES {
        // No client window: every ring in the frame is a stand-in's, so both
        // colours showing means one stand-in is drawn focused and one not.
        let setup = |f: &mut Fixture, _scale: f64| {
            let output = f.state().active_output().unwrap();
            let camera = crate::state::output_state(&output)
                .camera
                .to_i32_round::<i32>();
            f.state().insert_suspended_for_test(
                1,
                Point::from((camera.x + 80, camera.y + 120)),
                Size::from((220, 160)),
                "sa",
                "Stand In A",
            );
            let focused = f.state().insert_suspended_for_test(
                2,
                Point::from((camera.x + 420, camera.y + 90)),
                Size::from((181, 141)),
                "sb",
                "Stand In B",
            );
            f.state().focus_and_raise_suspended(focused);
        };
        let Some(frame) = frame_and_capture_agree(scale, toml, setup) else {
            return;
        };
        assert!(count(&frame, is_shadow) > 0, "shadow at {scale}x");
        assert!(
            count(&frame, |p| is_solid(p, BAR_RGB)) > 0,
            "stand-in body at {scale}x"
        );
        assert!(
            count(&frame, |p| is_solid(p, FOCUSED_RGB)) > 0,
            "focused stand-in ring at {scale}x"
        );
        assert!(
            count(&frame, |p| is_solid(p, UNFOCUSED_RGB)) > 0,
            "unfocused stand-in ring at {scale}x"
        );
    }
}

const BODY_LOC: (i32, i32) = (100, 100);
const BODY_SIZE: (i32, i32) = (220, 160);
const SEAM_OUTPUT: (u16, u16) = (1600, 900);
const SHADER_BACKGROUND: [u8; 3] = [51, 102, 153];

/// `ring` off drops the border and shadow, leaving only the bar and body.
fn stand_in_toml(background: &str, bg_color: &str, corner_radius: i32, ring: bool) -> String {
    let (border_width, shadow) = if ring { (3, true) } else { (0, false) };
    format!(
        "[background]\n\
         {background}\n\
         \n\
         [decorations]\n\
         default_mode = \"client\"\n\
         bg_color = \"{bg_color}\"\n\
         fg_color = \"#f0e0d0\"\n\
         border_width = {border_width}\n\
         border_color = \"#557799\"\n\
         border_color_focused = \"#ee8833\"\n\
         corner_radius = {corner_radius}\n\
         shadow = {shadow}\n"
    )
}

const NO_BACKGROUND: &str = "type = \"none\"";

type StandInRect = (Point<i32, Logical>, Size<i32, Logical>);

/// A fixture with stand-ins and a renderer, torn down on drop so a failed
/// assertion cannot trip the fixture's leak check on the way out.
struct StandInScene {
    f: Fixture,
    output: Output,
    physical: (i32, i32),
    scale: f64,
}

impl StandInScene {
    /// `None` when this machine has no EGL.
    fn new(toml: &str, output: (u16, u16), scale: f64, stand_ins: &[StandInRect]) -> Option<Self> {
        let renderer = gl::surfaceless_renderer("fill_pixels")?;
        let mut f = Fixture::with_config(config(toml));
        let physical = (
            (f64::from(output.0) * scale).round() as i32,
            (f64::from(output.1) * scale).round() as i32,
        );
        let output = f.add_output_scaled(1, (physical.0 as u16, physical.1 as u16), scale);
        gl::install(&mut f, renderer);
        for (i, (loc, size)) in stand_ins.iter().enumerate() {
            f.state()
                .insert_suspended_for_test(i as u64 + 1, *loc, *size, "fill", "Fill");
        }
        tick_until_settled(&mut f);
        // Text rasterizes empty until the background font scan lands, which
        // would otherwise happen between two renders.
        let (fonts_loaded, loaded) = std::sync::mpsc::channel();
        driftwm::text::warm_fonts(move || {
            let _ = fonts_loaded.send(());
        });
        loaded
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the font scan finishes");
        Some(Self {
            f,
            output,
            physical,
            scale,
        })
    }

    fn view(&mut self, camera: (f64, f64), zoom: f64) {
        let mut os = crate::state::output_state(&self.output);
        os.camera = Point::from(camera);
        os.zoom = zoom;
    }

    fn frame(&mut self) -> RgbaImage {
        render_frame(&mut self.f, &self.output, self.physical, self.scale)
    }

    fn reload(&mut self, toml: &str) {
        self.f.state().reload_config_from_contents(toml);
        // The headless fixture has no backend to drain a queued mode intent.
        self.f.state().pending_mode_changes.clear();
    }

    fn drop_cached_bodies(&mut self) {
        for element in self.f.state().stage.windows() {
            if let Some(s) = element.suspended() {
                s.chrome.borrow_mut().body = None;
            }
        }
    }
}

impl Drop for StandInScene {
    fn drop(&mut self) {
        self.f.state().render.remove_output(&self.output.name());
        gl::uninstall(&mut self.f);
        let ids: Vec<_> = self
            .f
            .state()
            .stage
            .windows()
            .filter_map(|w| w.suspended().map(|s| s.id))
            .collect();
        for id in ids {
            self.f.state().dismiss_suspended(id);
        }
        // A fade armed while the renderer was installed holds its stand-in's
        // caches until it runs out.
        for _ in 0..super::MAX_TICKS {
            if self.f.state().standin_fades.is_empty() {
                break;
            }
            self.f.state().tick_window_animations(super::TICK);
        }
    }
}

/// A styled stand-in at [`BODY_LOC`], camera at the origin, zoom 1.
fn look_scene(toml: &str) -> Option<StandInScene> {
    let mut scene = StandInScene::new(
        toml,
        OUTPUT_LOGICAL,
        1.0,
        &[(Point::from(BODY_LOC), Size::from(BODY_SIZE))],
    )?;
    scene.view((0.0, 0.0), 1.0);
    Some(scene)
}

fn styled_toml() -> String {
    stand_in_toml(NO_BACKGROUND, "#2a3f5f", 14, true)
}

fn px(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    img.get_pixel(x, y).0
}

fn opaque(rgb: [u8; 3]) -> [u8; 4] {
    [rgb[0], rgb[1], rgb[2], 255]
}

/// Bounding box `(x0, y0, x1, y1)`, inclusive, of the pixels of exactly `rgb`.
fn solid_bounds(img: &RgbaImage, rgb: [u8; 3]) -> (u32, u32, u32, u32) {
    let hits = img
        .enumerate_pixels()
        .filter(|(_, _, p)| is_solid(p, rgb))
        .map(|(x, y, _)| (x, y));
    hits.fold((u32::MAX, u32::MAX, 0, 0), |(x0, y0, x1, y1), (x, y)| {
        (x0.min(x), y0.min(y), x1.max(x), y1.max(y))
    })
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_is_filled_with_the_configured_colour() {
    let _gl = gl::lock();
    let Some(mut scene) = look_scene(&styled_toml()) else {
        return;
    };
    let frame = scene.frame();
    let (x0, _, _, y1) = solid_bounds(&frame, BAR_RGB);
    let interior = px(&frame, x0 + 20, y1 - 20);
    assert_eq!(interior, opaque(BAR_RGB));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_bodys_bottom_corners_are_cut() {
    let _gl = gl::lock();
    let Some(mut scene) = look_scene(&styled_toml()) else {
        return;
    };
    let frame = scene.frame();
    let (x0, _, x1, y1) = solid_bounds(&frame, BAR_RGB);
    assert_ne!(px(&frame, x0, y1), opaque(BAR_RGB), "bottom-left");
    assert_ne!(px(&frame, x1, y1), opaque(BAR_RGB), "bottom-right");
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_bodys_bottom_edge_is_filled_between_its_corners() {
    let _gl = gl::lock();
    let Some(mut scene) = look_scene(&styled_toml()) else {
        return;
    };
    let frame = scene.frame();
    let (x0, _, x1, y1) = solid_bounds(&frame, BAR_RGB);
    assert_eq!(px(&frame, (x0 + x1) / 2, y1), opaque(BAR_RGB));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_bodys_top_corners_are_square_under_the_bar() {
    let _gl = gl::lock();
    let Some(mut scene) = look_scene(&styled_toml()) else {
        return;
    };
    let frame = scene.frame();
    let (x0, _, x1, y1) = solid_bounds(&frame, BAR_RGB);
    let top_row = y1 + 1 - BODY_SIZE.1 as u32;
    let gaps = (x0..=x1)
        .filter(|&x| px(&frame, x, top_row) != opaque(BAR_RGB))
        .count();
    assert_eq!(gaps, 0, "uncovered pixels on the body's top row");
}

/// Every pixel from the first to the last of body or ring colour is one of the
/// two: nothing of the background shows between body, bar and ring.
fn assert_seamless(line: &[[u8; 4]], what: &str) {
    let known = |p: &[u8; 4]| {
        [BAR_RGB, FOCUSED_RGB, UNFOCUSED_RGB]
            .iter()
            .any(|rgb| *p == opaque(*rgb))
    };
    let first = line.iter().position(known).expect("a body or ring pixel");
    let last = line.iter().rposition(known).unwrap();
    let seams: Vec<_> = (first..=last).filter(|&i| !known(&line[i])).collect();
    assert!(seams.is_empty(), "{what}: seam pixels at {seams:?}");
}

fn assert_no_seams_at(
    scale: f64,
    zoom: f64,
    loc: (i32, i32),
    camera: (f64, f64),
    size: (i32, i32),
) {
    let _gl = gl::lock();
    let Some(mut scene) = StandInScene::new(
        &styled_toml(),
        SEAM_OUTPUT,
        scale,
        &[(Point::from(loc), Size::from(size))],
    ) else {
        return;
    };
    scene.view(camera, zoom);
    let frame = scene.frame();
    let (x0, y0, x1, y1) = solid_bounds(&frame, BAR_RGB);
    // A quarter in, clear of the centred label.
    let row_y = y1 - (y1 - y0) / 4;
    let col_x = x0 + (x1 - x0) / 4;
    let row: Vec<_> = (0..frame.width()).map(|x| px(&frame, x, row_y)).collect();
    let col: Vec<_> = (0..frame.height()).map(|y| px(&frame, col_x, y)).collect();
    assert_seamless(&row, "row");
    assert_seamless(&col, "column");
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_meets_its_ring_and_bar_without_seams_at_scale_1_5() {
    assert_no_seams_at(1.5, 1.0, BODY_LOC, (0.0, 0.0), BODY_SIZE);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_meets_its_ring_and_bar_without_seams_at_zoom_0_61() {
    assert_no_seams_at(1.0, 0.61, BODY_LOC, (0.0, 0.0), BODY_SIZE);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_meets_its_ring_and_bar_without_seams_at_a_fractional_origin() {
    // Its pre-zoom output-relative origin is (1200.5878816949112,
    // -25.51331795275462), which once left a pixel gap at this scale and zoom.
    let loc = (1300, 100);
    let camera = (
        f64::from(loc.0) - 1200.5878816949112,
        f64::from(loc.1) + 25.51331795275462,
    );
    assert_no_seams_at(1.5, 0.75, loc, camera, (489, 504));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_translucent_stand_in_body_blends_over_what_is_behind_it() {
    let _gl = gl::lock();
    let temp = super::real::TempDir::new();
    let shader = temp.path().join("flat.glsl");
    let [r, g, b] = SHADER_BACKGROUND.map(|c| f64::from(c) / 255.0);
    std::fs::write(
        &shader,
        format!(
            "precision highp float;\n\
             void main() {{ gl_FragColor = vec4({r}, {g}, {b}, 1.0); }}\n"
        ),
    )
    .unwrap();
    let background = format!("type = \"shader\"\npath = \"{}\"", shader.to_str().unwrap());
    let toml = stand_in_toml(&background, "#80808080", 14, false);
    let Some(mut scene) = look_scene(&toml) else {
        return;
    };
    let frame = scene.frame();

    let a = 128.0 / 255.0;
    let got = px(&frame, BODY_LOC.0 as u32 + 20, BODY_LOC.1 as u32 + 20);
    assert_eq!(got[3], 255, "the shader background is opaque");
    for c in 0..3 {
        let expected = 128.0 * a + f64::from(SHADER_BACKGROUND[c]) * (1.0 - a);
        assert!(
            (f64::from(got[c]) - expected).abs() <= 1.0,
            "channel {c}: got {}, expected {expected:.1}",
            got[c]
        );
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn reloading_only_bg_color_repaints_the_stand_in_body() {
    let _gl = gl::lock();
    let Some(mut scene) = look_scene(&styled_toml()) else {
        return;
    };
    scene.frame();
    scene.reload(&stand_in_toml(NO_BACKGROUND, "#a03020", 14, true));
    let frame = scene.frame();

    let interior = px(&frame, BODY_LOC.0 as u32 + 20, BODY_LOC.1 as u32 + 20);
    assert_eq!(interior, opaque([0xa0, 0x30, 0x20]));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn reloading_only_corner_radius_recuts_the_stand_in_body_corners() {
    let _gl = gl::lock();
    let Some(mut scene) = look_scene(&styled_toml()) else {
        return;
    };
    scene.frame();
    scene.reload(&stand_in_toml(NO_BACKGROUND, "#2a3f5f", 0, true));
    let frame = scene.frame();

    let bottom_left = px(
        &frame,
        BODY_LOC.0 as u32,
        (BODY_LOC.1 + BODY_SIZE.1 - 1) as u32,
    );
    assert_eq!(bottom_left, opaque(BAR_RGB));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_cached_at_one_zoom_matches_a_fresh_one_at_the_next() {
    let _gl = gl::lock();
    // A wide corner, so a stale anti-aliasing band shows in many pixels.
    let toml = stand_in_toml(NO_BACKGROUND, "#2a3f5f", 40, true);
    let Some(mut scene) = look_scene(&toml) else {
        return;
    };
    scene.frame();
    scene.view((0.0, 0.0), 0.6);
    let reused = scene.frame();
    scene.drop_cached_bodies();
    let fresh = scene.frame();

    assert_same_pixels(&reused, &fresh);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_huge_stand_in_still_cuts_its_bottom_right_corner() {
    let _gl = gl::lock();
    let toml = stand_in_toml(NO_BACKGROUND, "#2a3f5f", 14, false);
    // Its bottom-right corner lands at logical (400, 300), the output's centre.
    let size = (30_000, 20_000);
    let loc = (400 - size.0, 300 - size.1);
    let Some(mut scene) = StandInScene::new(
        &toml,
        OUTPUT_LOGICAL,
        2.0,
        &[(Point::from(loc), Size::from(size))],
    ) else {
        return;
    };
    scene.view((0.0, 0.0), 1.0);
    let frame = scene.frame();

    let (cx, cy) = (799, 599);
    assert_ne!(px(&frame, cx, cy), opaque(BAR_RGB), "corner pixel");
    let anti_aliased = (cx - 28..=cx)
        .flat_map(|x| (cy - 28..=cy).map(move |y| (x, y)))
        .filter(|&(x, y)| (1..255).contains(&px(&frame, x, y)[3]))
        .count();
    assert!(anti_aliased > 0, "no anti-aliased pixel at the corner");
    assert_eq!(px(&frame, cx - 100, cy - 100), opaque(BAR_RGB), "interior");
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_fading_stand_ins_body_fades_with_it() {
    let _gl = gl::lock();
    // No shrink, so the body stays where the opaque frame drew it.
    let toml = format!("{}\n[effects]\nanimation_scale = 1.0\n", styled_toml());
    let Some(mut scene) = look_scene(&toml) else {
        return;
    };
    scene.frame();
    let id = scene
        .f
        .state()
        .stage
        .windows()
        .find_map(|w| w.suspended().map(|s| s.id))
        .unwrap();
    scene.f.state().dismiss_suspended(id);
    for _ in 0..2 {
        scene.f.state().tick_window_animations(super::TICK);
    }
    let fade_alpha = scene.f.state().standin_fades[0].alpha();
    assert!(
        fade_alpha > 0.05 && fade_alpha < 0.95,
        "mid-fade alpha {fade_alpha}"
    );
    let cached = scene.frame();
    scene.f.state().standin_fades[0]
        .suspended
        .chrome
        .borrow_mut()
        .body = None;
    let rebuilt = scene.frame();

    assert_same_pixels(&cached, &rebuilt);
    let interior = px(&cached, BODY_LOC.0 as u32 + 20, BODY_LOC.1 as u32 + 20);
    let expected = (255.0 * fade_alpha).round();
    assert!(
        (f64::from(interior[3]) - f64::from(expected)).abs() <= 2.0,
        "interior alpha {} vs fade alpha {fade_alpha}",
        interior[3]
    );
}
