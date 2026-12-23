//! Pixel-level tests of window chrome: SSD title bar, border ring, drop shadow,
//! corner clip, opacity and stand-in bodies.
//!
//! Parity: `compose_frame` and `capture_region_to_png` each build chrome through
//! their own compose pass. For a scene on the canvas, a frame at zoom 1 and a
//! capture of the same viewport rectangle at the same scale must come out
//! byte-identical, so those scenarios render both and compare RGBA. Each also
//! checks the frame actually shows the chrome it is about, so a scene that
//! silently draws nothing cannot pass by both paths agreeing on emptiness.
//!
//! The stand-in body scenarios render only a live frame and check the body
//! itself.
//!
//! `#[ignore]`d out of the default lane (needs Mesa's surfaceless EGL,
//! self-skipping when that is missing); each scenario takes [`gl::lock`] first.

use std::os::fd::AsFd as _;

use image::{Rgba, RgbaImage};
use smithay::backend::renderer::element::{Element, Id};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::output::Output;
use smithay::utils::{Logical, Physical, Point, Rectangle, SERIAL_COUNTER, Scale, Size};

use wayland_client::protocol::wl_shm;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1;

use super::client::{ClientId, LayerConfigureProps};
use super::{Fixture, config, gl, tick_until_settled, window_by_app_id, window_position};
use crate::state::FocusTarget;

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
fn map_with_margin(
    f: &mut Fixture,
    id: ClientId,
    app_id: &str,
    inner: (u16, u16),
    scale: f64,
) -> WlSurface {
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
    surface
}

/// `output`'s live frame, as the elements `compose_frame` builds for it.
fn compose(f: &mut Fixture, output: &Output) -> Vec<crate::render::OutputRenderElements> {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let elements = crate::render::compose_frame(f.state(), backend.renderer(), output, Vec::new());
    f.state().backend = Some(backend);
    elements
}

fn render_frame(f: &mut Fixture, output: &Output, size: (i32, i32), scale: f64) -> RgbaImage {
    let elements = compose(f, output);
    let refs: Vec<&crate::render::OutputRenderElements> = elements.iter().collect();
    let mut backend = f.state().backend.take().expect("renderer installed");
    let bytes = crate::render::render_elements_to_rgba(
        backend.renderer(),
        Size::<i32, Physical>::from(size),
        Scale::from(scale),
        &refs,
    );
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
        driftwm::canvas::CanvasRect::new((region.loc.x, region.loc.y).into(), region.size),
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

/// A fixture with a renderer installed. Dropping it tears the scene down —
/// renderer out, stand-ins dismissed, fades drained — so the fixture's leak
/// check holds.
struct Scene {
    f: Fixture,
    output: Output,
    physical: (i32, i32),
    scale: f64,
}

impl Scene {
    /// Sets up an output of `logical` size at `scale`, runs `setup` to add
    /// windows, and settles. `None` when this machine has no EGL.
    fn new(
        toml: &str,
        logical: (u16, u16),
        scale: f64,
        setup: impl FnOnce(&mut Fixture),
    ) -> Option<Self> {
        let renderer = gl::surfaceless_renderer("chrome_pixels")?;
        let mut f = Fixture::with_config(config(toml));
        let physical = (
            (f64::from(logical.0) * scale).round() as i32,
            (f64::from(logical.1) * scale).round() as i32,
        );
        let output = f.add_output_scaled(1, (physical.0 as u16, physical.1 as u16), scale);
        gl::install(&mut f, renderer);

        setup(&mut f);
        tick_until_settled(&mut f);
        // Text rasterizes empty until the background font scan lands, which could
        // otherwise happen between two renders.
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

    fn capture(&mut self, dir: &std::path::Path) -> RgbaImage {
        render_capture(&mut self.f, viewport_region(&self.output), self.scale, dir)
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

impl Drop for Scene {
    fn drop(&mut self) {
        // As `Fixture`'s own drop: a failing test is already reporting, and
        // tearing down mid-unwind could only add a double-panic abort.
        if std::thread::panicking() {
            return;
        }
        let outputs: Vec<_> = self.f.state().space.outputs().cloned().collect();
        for output in outputs {
            self.f.state().render.remove_output(&output.name());
        }
        gl::uninstall(&mut self.f);
        // With the renderer gone no fade is armed, so dismissal drops the stage,
        // decoration, border and shadow-cache entries outright.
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
        // caches, or a closed window's picture, until it runs out.
        for _ in 0..super::MAX_TICKS {
            let state = self.f.state();
            if state.standin_fades.is_empty() && state.closing_snapshots.is_empty() {
                break;
            }
            self.f.state().tick_window_animations(super::TICK);
        }
    }
}

/// Map a scene at `scale`, render the live frame and a capture of the viewport,
/// assert they match, and hand the frame back for the scene's own checks.
/// `None` when this machine has no EGL.
fn frame_and_capture_agree(
    scale: f64,
    toml: &str,
    setup: impl FnOnce(&mut Fixture, f64),
) -> Option<RgbaImage> {
    let mut scene = Scene::new(toml, OUTPUT_LOGICAL, scale, |f| setup(f, scale))?;
    let frame = scene.frame();
    // Both passes would otherwise draw from the border and shadow caches, which
    // key on geometry and focus but not colour, and from each stand-in's cached
    // body. Emptying them makes the capture build its own chrome rather than
    // reuse the frame's.
    scene.f.state().render.border_cache.clear();
    scene.f.state().render.shadow_cache.clear();
    scene.drop_cached_bodies();
    let dir = super::real::TempDir::new();
    let capture = scene.capture(dir.path());
    assert_same_pixels(&frame, &capture);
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
    let toml = styled_toml();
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
                (camera.x + 80, camera.y + 120),
                Size::from((220, 160)),
                "sa",
                "Stand In A",
            );
            let focused = f.state().insert_suspended_for_test(
                2,
                (camera.x + 420, camera.y + 90),
                Size::from((181, 141)),
                "sb",
                "Stand In B",
            );
            f.state().focus_and_raise_suspended(focused);
        };
        let Some(frame) = frame_and_capture_agree(scale, &toml, setup) else {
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
const STYLED_RADIUS: i32 = 14;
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

/// Adds one stand-in for [`Scene::new`].
fn stand_in_at(loc: (i32, i32), size: (i32, i32)) -> impl FnOnce(&mut Fixture) {
    move |f| {
        f.state()
            .insert_suspended_for_test(1, loc, Size::from(size), "fill", "Fill");
    }
}

/// One stand-in at [`BODY_LOC`], camera at the origin, zoom 1.
fn look_scene(toml: &str) -> Option<Scene> {
    let mut scene = Scene::new(toml, OUTPUT_LOGICAL, 1.0, stand_in_at(BODY_LOC, BODY_SIZE))?;
    scene.view((0.0, 0.0), 1.0);
    Some(scene)
}

/// The body's pixels `(x0, y0, x1, y1)`, inclusive, in a [`look_scene`] frame.
fn body_bounds() -> (u32, u32, u32, u32) {
    (
        BODY_LOC.0 as u32,
        BODY_LOC.1 as u32,
        (BODY_LOC.0 + BODY_SIZE.0 - 1) as u32,
        (BODY_LOC.1 + BODY_SIZE.1 - 1) as u32,
    )
}

fn styled_toml() -> String {
    stand_in_toml(NO_BACKGROUND, "#2a3f5f", STYLED_RADIUS, true)
}

/// A body pixel clear of the bar (the same colour), the label and the corners.
fn body_interior() -> (u32, u32) {
    let (x0, _, _, y1) = body_bounds();
    (x0 + 20, y1 - 20)
}

fn px(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
    img.get_pixel(x, y).0
}

fn opaque(rgb: [u8; 3]) -> [u8; 4] {
    [rgb[0], rgb[1], rgb[2], 255]
}

/// Bounding box `(x0, y0, x1, y1)`, inclusive, of the pixels of exactly `rgb`.
fn solid_bounds(img: &RgbaImage, rgb: [u8; 3]) -> (u32, u32, u32, u32) {
    let mut hits = img
        .enumerate_pixels()
        .filter(|(_, _, p)| is_solid(p, rgb))
        .map(|(x, y, _)| (x, y));
    let (x, y) = hits.next().expect("the frame has pixels of the colour");
    hits.fold((x, y, x, y), |(x0, y0, x1, y1), (x, y)| {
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
    let (x, y) = body_interior();
    assert_eq!(px(&frame, x, y), opaque(BAR_RGB));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_bodys_bottom_corners_are_cut() {
    let _gl = gl::lock();
    let Some(mut scene) = look_scene(&styled_toml()) else {
        return;
    };
    let frame = scene.frame();
    let (x0, _, x1, y1) = body_bounds();
    assert_ne!(px(&frame, x0, y1), opaque(BAR_RGB), "bottom-left");
    assert_ne!(px(&frame, x1, y1), opaque(BAR_RGB), "bottom-right");
    // The arcs' centres, a radius in from each corner, are body.
    assert_eq!(
        px(&frame, x0 + STYLED_RADIUS as u32, y1 - STYLED_RADIUS as u32),
        opaque(BAR_RGB),
        "bottom-left arc"
    );
    assert_eq!(
        px(&frame, x1 - STYLED_RADIUS as u32, y1 - STYLED_RADIUS as u32),
        opaque(BAR_RGB),
        "bottom-right arc"
    );
}

/// `default_mode = "none"` draws a square bar and no ring, so the body's
/// bottom corners must be square too or the canvas shows through them.
fn square_mode_toml(default_mode: &str) -> String {
    stand_in_toml(NO_BACKGROUND, "#2a3f5f", STYLED_RADIUS, false).replace(
        "default_mode = \"client\"",
        &format!("default_mode = \"{default_mode}\""),
    )
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_bodys_bottom_corners_are_square_under_default_mode_none() {
    let _gl = gl::lock();
    let Some(mut scene) = look_scene(&square_mode_toml("none")) else {
        return;
    };
    let frame = scene.frame();
    let (x0, _, x1, y1) = body_bounds();
    assert_eq!(px(&frame, x0, y1), opaque(BAR_RGB), "bottom-left");
    assert_eq!(px(&frame, x1, y1), opaque(BAR_RGB), "bottom-right");
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_bodys_bottom_corners_stay_rounded_under_the_default_mode() {
    let _gl = gl::lock();
    let Some(mut scene) = look_scene(&square_mode_toml("client")) else {
        return;
    };
    let frame = scene.frame();
    let (x0, _, x1, y1) = body_bounds();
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
    let (x0, _, x1, y1) = body_bounds();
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
    let (x0, top_row, x1, _) = body_bounds();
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
    camera: (f64, f64),
    loc: (i32, i32),
    size: (i32, i32),
) {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(&styled_toml(), SEAM_OUTPUT, scale, stand_in_at(loc, size))
    else {
        return;
    };
    scene.view(camera, zoom);
    assert_seamless_through_the_body(&scene.frame());
}

/// [`assert_seamless`] along a row and a column through the bar-coloured bar
/// and body, a quarter in, clear of the centred label.
fn assert_seamless_through_the_body(frame: &RgbaImage) {
    let (x0, y0, x1, y1) = solid_bounds(frame, BAR_RGB);
    let row_y = y1 - (y1 - y0) / 4;
    let col_x = x0 + (x1 - x0) / 4;
    let row: Vec<_> = (0..frame.width()).map(|x| px(frame, x, row_y)).collect();
    let col: Vec<_> = (0..frame.height()).map(|y| px(frame, col_x, y)).collect();
    assert_seamless(&row, "row");
    assert_seamless(&col, "column");
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_meets_its_ring_and_bar_without_seams_at_scale_1_5() {
    assert_no_seams_at(1.5, 1.0, (0.0, 0.0), BODY_LOC, BODY_SIZE);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_meets_its_ring_and_bar_without_seams_at_zoom_0_61() {
    assert_no_seams_at(1.0, 0.61, (0.0, 0.0), BODY_LOC, BODY_SIZE);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_meets_its_ring_and_bar_without_seams_at_a_fractional_origin() {
    // A pre-zoom output-relative origin fractional in both axes, so the body's
    // edges fall between pixels.
    let loc = (1300, 100);
    let camera = (
        f64::from(loc.0) - 1200.5878816949112,
        f64::from(loc.1) + 25.51331795275462,
    );
    assert_no_seams_at(1.5, 0.75, camera, loc, (489, 504));
}

/// A magnified view on the body's top-left, where its ring, bar and body
/// meet.
const MAGNIFIED_CAMERA: (f64, f64) = (90.0, 95.0);

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_meets_its_ring_and_bar_without_seams_at_zoom_8() {
    assert_no_seams_at(1.0, 8.0, MAGNIFIED_CAMERA, BODY_LOC, BODY_SIZE);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_meets_its_ring_and_bar_without_seams_at_scale_2_zoom_8() {
    assert_no_seams_at(2.0, 8.0, MAGNIFIED_CAMERA, BODY_LOC, BODY_SIZE);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_meets_its_ring_and_bar_without_seams_at_scale_1_5_zoom_8() {
    assert_no_seams_at(1.5, 8.0, MAGNIFIED_CAMERA, BODY_LOC, BODY_SIZE);
}

/// A camera a fraction of a canvas px off the grid: each part of the stand-in
/// takes the same device-px offset, so one that missed it shows as a seam.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_meets_its_ring_and_bar_without_seams_at_zoom_4_off_the_grid() {
    assert_no_seams_at(1.0, 4.0, (90.25, 95.75), BODY_LOC, BODY_SIZE);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_meets_its_ring_and_bar_without_seams_at_scale_1_5_zoom_4_off_the_grid() {
    assert_no_seams_at(1.5, 4.0, (90.3, 95.7), BODY_LOC, BODY_SIZE);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_meets_its_ring_and_bar_without_seams_at_scale_2_zoom_8_off_the_grid() {
    assert_no_seams_at(2.0, 8.0, (90.1, 95.45), BODY_LOC, BODY_SIZE);
}

/// Mid-slide the stand-in's ring and shadow ride the transform its bar and
/// body ride, and take the same device-px offset under it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_sliding_stand_in_body_meets_its_ring_and_bar_without_seams_off_the_grid() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(
        &styled_toml(),
        SEAM_OUTPUT,
        1.0,
        stand_in_at(BODY_LOC, BODY_SIZE),
    ) else {
        return;
    };
    let stand_in = scene
        .f
        .state()
        .stage
        .windows()
        .find(|w| w.suspended().is_some())
        .cloned()
        .unwrap();
    let from = scene.f.state().stage.position_of(&stand_in).unwrap();
    scene
        .f
        .state()
        .map_window(stand_in.clone(), (BODY_LOC.0 + 37, BODY_LOC.1 + 23), false);
    scene
        .f
        .state()
        .animate_element_move_from(&stand_in, from, None);
    scene.f.state().tick_window_animations_at(
        std::time::Duration::from_millis(16),
        std::time::Instant::now(),
    );
    let id = scene.f.state().stage.id_of(&stand_in).unwrap();
    assert!(
        scene
            .f
            .state()
            .window_animations
            .geometry_visual_rect(id)
            .is_some(),
        "test setup bug: the stand-in is mid-slide"
    );

    scene.view((80.25, 60.75), 4.0);
    assert_seamless_through_the_body(&scene.frame());
}

/// A client window under a title bar, its content painted the bar's colour, at
/// [`BODY_LOC`].
fn titled_window(f: &mut Fixture) {
    titled_window_at(f, BODY_LOC);
}

/// [`titled_window`] with its content's top-left at canvas `at`.
fn titled_window_at(f: &mut Fixture, at: (i32, i32)) {
    let id = f.add_client();
    let size = (BODY_SIZE.0 as u16, BODY_SIZE.1 as u16);
    let bgra = [BAR_RGB[2], BAR_RGB[1], BAR_RGB[0], 0xFF];
    let pixels = super::render_pixels::solid_bgra(BODY_SIZE.0, BODY_SIZE.1, bgra, false);
    super::map_window_shm(f, id, "titled", size, BODY_SIZE, &pixels);
    let window = window_by_app_id(f, "titled").unwrap();
    f.state().map_window(window, at, false);
}

/// [`styled_toml`] with [`titled_window`] under a title bar.
fn titled_toml() -> String {
    format!(
        "{}\n\
         [[window_rules]]\n\
         app_id = \"titled\"\n\
         decoration = \"server\"\n",
        styled_toml()
    )
}

/// A client's own surface, corner-clipped under a title bar, takes the
/// device-px offset its bar and ring take, magnified off the grid.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_titled_window_meets_its_bar_and_ring_without_seams_off_the_grid() {
    let _gl = gl::lock();
    let toml = titled_toml();
    for (scale, camera) in [(1.0, (90.25, 95.75)), (1.5, (90.3, 95.7))] {
        let Some(mut scene) = Scene::new(&toml, SEAM_OUTPUT, scale, titled_window) else {
            return;
        };
        scene.view(camera, 4.0);
        let frame = scene.frame();
        assert!(
            count(&frame, |p| is_solid(p, FOCUSED_RGB)
                || is_solid(p, UNFOCUSED_RGB))
                > 0,
            "test setup bug: the ring is drawn at {scale}x"
        );
        assert_seamless_through_the_body(&frame);
    }
}

/// How many px of ring colour sit right outside the bar-coloured span of
/// `line`, before it and after it.
fn ring_either_side(line: &[[u8; 4]]) -> (usize, usize) {
    let ring = |p: &&[u8; 4]| **p == opaque(FOCUSED_RGB) || **p == opaque(UNFOCUSED_RGB);
    let body = |p: &[u8; 4]| *p == opaque(BAR_RGB);
    let first = line.iter().position(body).expect("a bar or body pixel");
    let last = line.iter().rposition(body).unwrap();
    let before = line[..first].iter().rev().take_while(ring).count();
    let after = line[last + 1..].iter().take_while(ring).count();
    (before, after)
}

/// Mid-move a client window's content, bar and ring ride one transform and
/// take one device-px offset under it: nothing of the background shows between
/// them, and the ring is as thick on either side of the content.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_moving_titled_window_meets_its_bar_and_ring_without_seams_off_the_grid() {
    let _gl = gl::lock();
    let toml = titled_toml();
    for (scale, camera) in [(1.0, (80.25, 60.75)), (1.5, (80.3, 60.7))] {
        let Some(mut scene) = Scene::new(&toml, SEAM_OUTPUT, scale, titled_window) else {
            return;
        };
        let window =
            crate::state::StageWindow::Client(window_by_app_id(&mut scene.f, "titled").unwrap());
        let state = scene.f.state();
        let from = state.stage.position_of(&window).unwrap();
        state.map_window(window.clone(), (BODY_LOC.0 + 37, BODY_LOC.1 + 23), false);
        state.animate_element_move_from(&window, from, None);
        // Two ticks of a fixed length: the slide's progress depends on them
        // alone.
        let tick = std::time::Duration::from_millis(16);
        let start = std::time::Instant::now();
        for n in 1..=2 {
            state.tick_window_animations_at(tick, start + tick * n);
        }
        let id = state.stage.id_of(&window).unwrap();
        assert!(
            state.window_animations.geometry_visual_rect(id).is_some(),
            "test setup bug: the window is mid-move at {scale}x"
        );

        scene.view(camera, 4.0);
        let frame = scene.frame();
        assert_seamless_through_the_body(&frame);
        let (x0, y0, x1, y1) = solid_bounds(&frame, BAR_RGB);
        let row: Vec<_> = (0..frame.width())
            .map(|x| px(&frame, x, y1 - (y1 - y0) / 4))
            .collect();
        let col: Vec<_> = (0..frame.height())
            .map(|y| px(&frame, x0 + (x1 - x0) / 4, y))
            .collect();
        for (what, line) in [("row", row), ("column", col)] {
            let (before, after) = ring_either_side(&line);
            assert!(
                before > 0 && before.abs_diff(after) <= 1,
                "{scale}x {what}: the ring is {before} px before the content and {after} after"
            );
        }
    }
}

/// Content tops, pre-zoom logical px below the output's top edge, where the
/// bar's top rounded on its own parts by a px from the content's top rounded
/// less the bar: on a 1.5x output f64 lands `(-7 - 38 / 1.5) * 1.5` a hair
/// short of its tie, and between 0 and the bar's height the two ties round
/// away from zero to opposite sides.
const TOP_BELOW_ZERO: i32 = -7;
const TOP_ABOVE_ZERO: i32 = 7;

/// A barred frame whose content top sits at pre-zoom `top`, set up by `setup`
/// at canvas `(100, top)` and seen from the canvas origin at `zoom` on a
/// `scale` output: nothing shows between the body and the ring, and the ring
/// below the body is as thick as at its sides. The top runs off the output, so
/// only the bottom edge is judged.
fn assert_barred_frame_meets_its_ring_below(
    toml: &str,
    setup: impl FnOnce(&mut Fixture),
    scale: f64,
    zoom: f64,
) {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(toml, SEAM_OUTPUT, scale, setup) else {
        return;
    };
    scene.view((0.0, 0.0), zoom);
    let frame = scene.frame();
    assert_seamless_through_the_body(&frame);
    let (x0, y0, x1, y1) = solid_bounds(&frame, BAR_RGB);
    let row: Vec<_> = (0..frame.width())
        .map(|x| px(&frame, x, y1 - (y1 - y0) / 4))
        .collect();
    let col: Vec<_> = (0..frame.height())
        .map(|y| px(&frame, x0 + (x1 - x0) / 4, y))
        .collect();
    let (left, right) = ring_either_side(&row);
    let (_, below) = ring_either_side(&col);
    assert!(
        left > 0 && right == left && below == left,
        "the ring is {left} px left of the body, {right} right and {below} below"
    );
}

fn assert_titled_window_meets_its_ring_below(top: i32, scale: f64, zoom: f64) {
    assert_barred_frame_meets_its_ring_below(
        &titled_toml(),
        |f| titled_window_at(f, (100, top)),
        scale,
        zoom,
    );
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_topped_below_zero_meets_its_ring_at_100_percent_on_a_1_5x_output() {
    assert_titled_window_meets_its_ring_below(TOP_BELOW_ZERO, 1.5, 1.0);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_topped_below_zero_meets_its_ring_at_80_percent_on_a_1_5x_output() {
    assert_titled_window_meets_its_ring_below(TOP_BELOW_ZERO, 1.5, 0.8);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_topped_below_zero_meets_its_ring_at_150_percent_on_a_1_5x_output() {
    assert_titled_window_meets_its_ring_below(TOP_BELOW_ZERO, 1.5, 1.5);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_topped_below_zero_meets_its_ring_at_200_percent_on_a_1_5x_output() {
    assert_titled_window_meets_its_ring_below(TOP_BELOW_ZERO, 1.5, 2.0);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_topped_above_zero_meets_its_ring_at_100_percent_on_a_1_5x_output() {
    assert_titled_window_meets_its_ring_below(TOP_ABOVE_ZERO, 1.5, 1.0);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_topped_above_zero_meets_its_ring_at_80_percent_on_a_1_5x_output() {
    assert_titled_window_meets_its_ring_below(TOP_ABOVE_ZERO, 1.5, 0.8);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_topped_above_zero_meets_its_ring_at_150_percent_on_a_1_5x_output() {
    assert_titled_window_meets_its_ring_below(TOP_ABOVE_ZERO, 1.5, 1.5);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_topped_above_zero_meets_its_ring_at_200_percent_on_a_1_5x_output() {
    assert_titled_window_meets_its_ring_below(TOP_ABOVE_ZERO, 1.5, 2.0);
}

/// At 1.75x the bar is 44 px and the f64 miss falls at -10.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_topped_below_zero_meets_its_ring_at_100_percent_on_a_1_75x_output() {
    assert_titled_window_meets_its_ring_below(-10, 1.75, 1.0);
}

/// A stand-in wears the same barred frame.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_topped_below_zero_meets_its_ring_at_100_percent_on_a_1_5x_output() {
    assert_barred_frame_meets_its_ring_below(
        &styled_toml(),
        stand_in_at((100, TOP_BELOW_ZERO), BODY_SIZE),
        1.5,
        1.0,
    );
}

/// Away from those tops the two roundings agree, so this holds before and after.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_topped_on_a_whole_px_meets_its_ring_at_100_percent_on_a_1_5x_output() {
    assert_titled_window_meets_its_ring_below(-8, 1.5, 1.0);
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
    let toml = stand_in_toml(&background, "#80808080", STYLED_RADIUS, false);
    let Some(mut scene) = look_scene(&toml) else {
        return;
    };
    let frame = scene.frame();

    let a = 128.0 / 255.0;
    let (x, y) = body_interior();
    let got = px(&frame, x, y);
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
    scene.reload(&stand_in_toml(
        NO_BACKGROUND,
        "#a03020",
        STYLED_RADIUS,
        true,
    ));
    let frame = scene.frame();

    let (x, y) = body_interior();
    assert_eq!(px(&frame, x, y), opaque([0xa0, 0x30, 0x20]));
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

    let (x0, _, _, y1) = body_bounds();
    let bottom_left = px(&frame, x0, y1);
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

/// A camera landing a fraction of a pixel away squares the corners of a window
/// it leaves exactly flush with the output, without moving the ring by a whole
/// pixel: the cached ring must pick up the new radius all the same.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_border_cached_round_squares_when_the_camera_lands_its_window_flush() {
    let _gl = gl::lock();
    // BASE's 2 px ring around this content fills the output exactly.
    let content = (OUTPUT_LOGICAL.0 - 4, OUTPUT_LOGICAL.1 - 4);
    let Some(mut scene) = Scene::new(BASE, OUTPUT_LOGICAL, 1.0, |f| {
        let id = f.add_client();
        map(f, id, "a", content, 1.0);
    }) else {
        return;
    };
    let window = window_by_app_id(&mut scene.f, "a").unwrap();
    let loc = window_position(&mut scene.f, &window);
    let flush = (f64::from(loc.x - 2), f64::from(loc.y - 2));

    scene.view((flush.0 + 0.3, flush.1), 1.0);
    let off_flush = scene.frame();
    scene.view(flush, 1.0);
    let landed = scene.frame();
    scene.f.state().render.border_cache.clear();
    let fresh = scene.frame();

    let ring = opaque(FOCUSED_RGB);
    assert_ne!(px(&off_flush, 0, 0), ring, "off flush, the corner is round");
    assert_eq!(px(&fresh, 0, 0), ring, "flush, the corner is square");
    assert_same_pixels(&landed, &fresh);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_huge_stand_in_still_cuts_its_bottom_right_corner() {
    let _gl = gl::lock();
    let (scale, radius) = (2.0, STYLED_RADIUS);
    let toml = stand_in_toml(NO_BACKGROUND, "#2a3f5f", radius, false);
    // Its bottom-right corner lands at the output's logical centre.
    let size = (30_000, 20_000);
    let centre = (
        i32::from(OUTPUT_LOGICAL.0) / 2,
        i32::from(OUTPUT_LOGICAL.1) / 2,
    );
    let loc = (centre.0 - size.0, centre.1 - size.1);
    let Some(mut scene) = Scene::new(&toml, OUTPUT_LOGICAL, scale, stand_in_at(loc, size)) else {
        return;
    };
    scene.view((0.0, 0.0), 1.0);
    let frame = scene.frame();

    let (cx, cy) = (
        (f64::from(centre.0) * scale) as u32 - 1,
        (f64::from(centre.1) * scale) as u32 - 1,
    );
    let reach = (f64::from(radius) * scale) as u32;
    assert_ne!(px(&frame, cx, cy), opaque(BAR_RGB), "corner pixel");
    let anti_aliased = (cx - reach..=cx)
        .flat_map(|x| (cy - reach..=cy).map(move |y| (x, y)))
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
    let (x, y) = body_interior();
    let interior = px(&cached, x, y);
    let expected = (255.0 * fade_alpha).round();
    assert!(
        (f64::from(interior[3]) - f64::from(expected)).abs() <= 2.0,
        "interior alpha {} vs fade alpha {fade_alpha}",
        interior[3]
    );
}

/// The body element's id and commit, as `output`'s live frame draws it.
fn body_element(scene: &mut Scene, output: &Output) -> (Id, CommitCounter) {
    compose(&mut scene.f, output)
        .iter()
        .find_map(|e| match e {
            crate::render::OutputRenderElements::TrimmedFill(fill) => {
                Some((fill.id().clone(), fill.current_commit()))
            }
            _ => None,
        })
        .expect("the body is drawn")
}

/// Another output at the same scale and zoom drawing the stand-in from its own
/// camera in between must not touch the element: a changed id or commit has
/// both outputs repaint the whole body every frame.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_body_stays_the_same_element_across_outputs() {
    let _gl = gl::lock();
    let Some(mut scene) = look_scene(&styled_toml()) else {
        return;
    };
    let physical = (scene.physical.0 as u16, scene.physical.1 as u16);
    let other = scene.f.add_output_scaled(2, physical, scene.scale);
    {
        let camera = crate::state::output_state(&scene.output).camera;
        let mut os = crate::state::output_state(&other);
        os.camera = Point::from((camera.x - 37.0, camera.y - 21.0));
        os.zoom = 1.0;
    }

    let output = scene.output.clone();
    let first = body_element(&mut scene, &output);
    body_element(&mut scene, &other);
    let again = body_element(&mut scene, &output);

    assert_eq!(first, again);
}

const LAYER_BORDER_RGB: [u8; 3] = [0x33, 0xCC, 0x66];

/// A layer surface's border and shadow frame what it draws, so a layer with no
/// buffer yet draws none of them.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_layer_gets_its_border_and_shadow_only_once_it_has_a_buffer() {
    let _gl = gl::lock();
    let toml = "[background]\n\
        type = \"none\"\n\
        \n\
        [[layer_rules]]\n\
        namespace = \"bar\"\n\
        border_width = 3\n\
        border_color = \"#33cc66\"\n\
        shadow = true\n";
    let Some(mut scene) = Scene::new(toml, OUTPUT_LOGICAL, 1.0, |_| {}) else {
        return;
    };
    let id = scene.f.add_client();
    // Unanchored, so it centers with every side of its frame on screen.
    let created = scene
        .f
        .client(id)
        .create_layer(None, zwlr_layer_shell_v1::Layer::Top, "bar");
    let surface = created.surface.clone();
    created.set_configure_props(LayerConfigureProps {
        size: Some((300, 40)),
        ..Default::default()
    });
    created.commit();
    scene.f.roundtrip(id);

    let bare = scene.frame();
    assert_eq!(
        count(&bare, |p| is_solid(p, LAYER_BORDER_RGB)),
        0,
        "a layer with no buffer gets no border"
    );
    assert_eq!(
        count(&bare, is_shadow),
        0,
        "a layer with no buffer gets no shadow"
    );

    let layer = scene.f.client(id).layer(&surface);
    layer.set_size(300, 40);
    layer.attach_shm_buffer(
        (300, 40),
        &super::render_pixels::solid_bgra(300, 40, [0, 0, 200, 255], false),
    );
    layer.ack_last_and_commit();
    scene.f.double_roundtrip(id);

    let drawn = scene.frame();
    assert!(count(&drawn, is_content) > 0, "the layer's buffer is drawn");
    assert!(
        count(&drawn, |p| is_solid(p, LAYER_BORDER_RGB)) > 0,
        "the layer's border is drawn once it has a buffer"
    );
    assert!(
        count(&drawn, is_shadow) > 0,
        "the layer's shadow is drawn once it has a buffer"
    );
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_reload_draws_a_new_border_around_an_open_panel() {
    let _gl = gl::lock();
    let bare = "[background]\ntype = \"none\"\n";
    let Some(mut scene) = Scene::new(bare, OUTPUT_LOGICAL, 1.0, |_| {}) else {
        return;
    };
    let id = scene.f.add_client();
    super::map_top_layer(&mut scene.f, id, "bar", (300, 40), None);
    let border = |p: &Rgba<u8>| is_solid(p, LAYER_BORDER_RGB);
    assert_eq!(count(&scene.frame(), border), 0);

    let state = scene.f.state();
    state.reload_config_from_contents(&format!(
        "{bare}[[layer_rules]]\nnamespace = \"bar\"\nborder_width = 3\n\
         border_color = \"#33cc66\"\n"
    ));
    // Only a real backend drains these.
    state.pending_mode_changes.clear();
    assert!(count(&scene.frame(), border) > 0);
}

/// A canvas layer is placed like a window: its border takes the device-px
/// offset its content takes, or one side shows the background between them.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_canvas_layer_meets_its_border_without_seams_off_the_grid() {
    let _gl = gl::lock();
    let toml = "[background]\n\
        type = \"none\"\n\
        \n\
        [zoom]\n\
        max = 4\n\
        \n\
        [[layer_rules]]\n\
        namespace = \"widget\"\n\
        position = [0, 0]\n\
        border_width = 3\n\
        border_color = \"#33cc66\"\n";
    let Some(mut scene) = Scene::new(toml, OUTPUT_LOGICAL, 1.0, |_| {}) else {
        return;
    };
    let id = scene.f.add_client();
    let created = scene
        .f
        .client(id)
        .create_layer(None, zwlr_layer_shell_v1::Layer::Top, "widget");
    let surface = created.surface.clone();
    created.set_configure_props(LayerConfigureProps {
        size: Some((300, 40)),
        ..Default::default()
    });
    created.commit();
    scene.f.roundtrip(id);
    let layer = scene.f.client(id).layer(&surface);
    layer.set_size(300, 40);
    layer.attach_shm_buffer(
        (300, 40),
        &super::render_pixels::solid_bgra(300, 40, [0, 0, 200, 255], false),
    );
    layer.ack_last_and_commit();
    scene.f.double_roundtrip(id);

    // The layer's content spans (-150, -20) to (150, 20) on the canvas.
    scene.view((-160.25, -30.75), 4.0);
    let frame = scene.frame();
    let known = |p: &[u8; 4]| is_content(&Rgba(*p)) || *p == opaque(LAYER_BORDER_RGB);
    let mut content = frame
        .enumerate_pixels()
        .filter(|(_, _, p)| is_content(p))
        .map(|(x, y, _)| (x, y));
    let (x, y) = content.next().expect("the layer is drawn");
    let (x0, y0, _, y1) = content.fold((x, y, x, y), |(x0, y0, x1, y1), (x, y)| {
        (x0.min(x), y0.min(y), x1.max(x), y1.max(y))
    });
    for (what, line) in [
        (
            "row",
            (0..frame.width())
                .map(|x| px(&frame, x, (y0 + y1) / 2))
                .collect::<Vec<_>>(),
        ),
        (
            "column",
            (0..frame.height())
                .map(|y| px(&frame, x0 + 50, y))
                .collect::<Vec<_>>(),
        ),
    ] {
        let first = line.iter().position(known).unwrap();
        let last = line.iter().rposition(known).unwrap();
        let seams: Vec<_> = (first..=last).filter(|&i| !known(&line[i])).collect();
        assert!(seams.is_empty(), "{what}: seam pixels at {seams:?}");
        assert!(
            line[first] == opaque(LAYER_BORDER_RGB),
            "{what}: the border is drawn"
        );
    }
}

const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];

/// [`styled_toml`] under a title bar with zooming in allowed, for a window
/// whose app id is `titled`.
fn sharp_titled_toml() -> String {
    format!("[zoom]\nmax = 4\n\n{}", titled_toml())
}

/// A window `size` big at canvas `at`, its client told its scale, and the
/// scene's one output rested at `zoom`. The window's buffer is up to the
/// caller to [`draw_buffer`].
fn sharp_scene(
    toml: &str,
    scale: f64,
    zoom: f64,
    at: (i32, i32),
    size: (u16, u16),
) -> Option<(Scene, ClientId, WlSurface)> {
    let mut mapped = None;
    let mut scene = Scene::new(toml, SEAM_OUTPUT, scale, |f| {
        let id = f.add_client();
        let surface = super::sharp_zoom::window_sized(f, id, "titled", at, size);
        mapped = Some((id, surface));
    })?;
    let (id, surface) = mapped.unwrap();
    let output = scene.output.clone();
    super::sharp_zoom::rest_at(&mut scene.f, &output, id, zoom);
    Some((scene, id, surface))
}

/// The scale the window's client was last told, in whole device px per
/// logical px.
fn told_scale(scene: &mut Scene, id: ClientId, surface: &WlSurface) -> f64 {
    let told = super::sharp_zoom::scales(&mut scene.f, id, surface);
    f64::from(*told.last().expect("the client was told a scale")) / 120.0
}

/// The client commits a buffer of `density` texels per logical px of `size`,
/// filled by `paint(width, height)`.
fn draw_buffer(
    scene: &mut Scene,
    id: ClientId,
    surface: &WlSurface,
    size: (u16, u16),
    density: i32,
    paint: fn(i32, i32) -> Vec<u8>,
) {
    let texels = (i32::from(size.0) * density, i32::from(size.1) * density);
    let window = scene.f.client(id).window(surface);
    window.attach_shm_buffer(texels, &paint(texels.0, texels.1));
    window.commit();
    scene.f.double_roundtrip(id);
}

fn bar_coloured(w: i32, h: i32) -> Vec<u8> {
    let bgra = [BAR_RGB[2], BAR_RGB[1], BAR_RGB[0], 0xFF];
    super::render_pixels::solid_bgra(w, h, bgra, false)
}

/// Columns alternating red and blue, starting with red.
fn alternating_columns(w: i32, h: i32) -> Vec<u8> {
    let mut buf = Vec::new();
    for _ in 0..h {
        for x in 0..w {
            let [r, g, b] = if x % 2 == 0 { RED } else { BLUE };
            buf.extend_from_slice(&[b, g, r, 0xFF]);
        }
    }
    buf
}

/// An odd-sized, server-decorated window whose client draws `density` texels
/// per logical px, at a `zoom` rest on a `scale` output, meets its ring and
/// bar with no gap on any side.
fn assert_sharp_window_has_no_gap(scale: f64, zoom: f64, density: i32, at: (i32, i32)) {
    let _gl = gl::lock();
    let size = (215, 161);
    let Some((mut scene, id, surface)) = sharp_scene(&sharp_titled_toml(), scale, zoom, at, size)
    else {
        return;
    };
    assert_eq!(
        told_scale(&mut scene, id, &surface),
        f64::from(density),
        "test setup bug: the window is told {density}"
    );
    draw_buffer(&mut scene, id, &surface, size, density, bar_coloured);

    assert_ring_and_bar_meet_the_body(&scene.frame());
}

/// Nothing of the background shows between the bar-coloured bar and body and
/// the ring, and the ring shows on both sides of them across and down.
fn assert_ring_and_bar_meet_the_body(frame: &RgbaImage) {
    assert_seamless_through_the_body(frame);
    let (x0, y0, x1, y1) = solid_bounds(frame, BAR_RGB);
    let row: Vec<_> = (0..frame.width())
        .map(|x| px(frame, x, y1 - (y1 - y0) / 4))
        .collect();
    let col: Vec<_> = (0..frame.height())
        .map(|y| px(frame, x0 + (x1 - x0) / 4, y))
        .collect();
    for (what, line) in [("row", row), ("column", col)] {
        let (before, after) = ring_either_side(&line);
        assert!(
            before > 0 && after > 0,
            "{what}: the ring is {before} px before the content and {after} after"
        );
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_2x_buffer_meets_its_ring_and_bar_at_a_150_percent_rest_at_an_even_position() {
    assert_sharp_window_has_no_gap(1.0, 1.5, 2, (-100, -80));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_2x_buffer_meets_its_ring_and_bar_at_a_150_percent_rest_at_an_odd_position() {
    assert_sharp_window_has_no_gap(1.0, 1.5, 2, (-101, -81));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_3x_buffer_meets_its_ring_and_bar_at_a_150_percent_rest_on_a_1_5x_output() {
    assert_sharp_window_has_no_gap(1.5, 1.5, 3, (-100, -80));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_3x_buffer_meets_its_ring_and_bar_at_a_150_percent_rest_on_a_1_5x_output_at_an_odd_position() {
    assert_sharp_window_has_no_gap(1.5, 1.5, 3, (-101, -81));
}

/// The buffer a client drawing at `scale` gets for `size`, rounded half up as
/// the fractional-scale protocol rounds it, whatever scale it was told, and its
/// size in texels. Bar-coloured, but for the far column and row past a half-px
/// size, which it leaves blank as a real client does.
fn plain_buffer(size: (u16, u16), scale: f64) -> ((i32, i32), Vec<u8>) {
    let extent = |n: u16| f64::from(n) * scale;
    let texels = (extent(size.0).round() as i32, extent(size.1).round() as i32);
    let painted = |n: u16| (extent(n) - 0.5 - 1e-3).ceil() as i32;
    let (painted_w, painted_h) = (painted(size.0), painted(size.1));
    let mut pixels = bar_coloured(texels.0, texels.1);
    for y in 0..texels.1 {
        for x in 0..texels.0 {
            if x >= painted_w || y >= painted_h {
                let i = ((y * texels.0 + x) * 4) as usize;
                pixels[i..i + 4].fill(0);
            }
        }
    }
    (texels, pixels)
}

/// The client commits the window's [`plain_buffer`].
fn draw_plain_buffer(
    scene: &mut Scene,
    id: ClientId,
    surface: &WlSurface,
    size: (u16, u16),
    scale: f64,
) {
    let (texels, pixels) = plain_buffer(size, scale);
    let window = scene.f.client(id).window(surface);
    window.attach_shm_buffer(texels, &pixels);
    window.commit();
    scene.f.double_roundtrip(id);
}

/// As [`assert_sharp_window_has_no_gap`], for a client that draws at the
/// output's own scale.
fn assert_plain_window_has_no_gap(scale: f64, zoom: f64, at: (i32, i32)) {
    assert_plain_window_of_size_has_no_gap(scale, zoom, at, (215, 161));
}

/// [`assert_plain_window_has_no_gap`] for a window `size` big.
fn assert_plain_window_of_size_has_no_gap(scale: f64, zoom: f64, at: (i32, i32), size: (u16, u16)) {
    assert_window_drawn_at_has_no_gap(scale, scale, zoom, at, size);
}

/// [`assert_plain_window_of_size_has_no_gap`] for a client that draws at
/// `density` on a `scale` output: the scale another output told it.
fn assert_window_drawn_at_has_no_gap(
    density: f64,
    scale: f64,
    zoom: f64,
    at: (i32, i32),
    size: (u16, u16),
) {
    let _gl = gl::lock();
    let Some((mut scene, id, surface)) = sharp_scene(&sharp_titled_toml(), scale, zoom, at, size)
    else {
        return;
    };
    draw_plain_buffer(&mut scene, id, &surface, size, density);

    assert_ring_and_bar_meet_the_body(&scene.frame());
}

/// At 100% the clip cuts the blank texels away, so whatever the zoomed scenes
/// below show of them is the zoom's doing.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_plain_buffer_meets_its_ring_and_bar_at_100_percent_on_a_1_5x_output() {
    assert_plain_window_has_no_gap(1.5, 1.0, (-100, -80));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_plain_buffer_meets_its_ring_and_bar_at_a_150_percent_rest_on_a_1_5x_output() {
    assert_plain_window_has_no_gap(1.5, 1.5, (-100, -80));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_plain_buffer_meets_its_ring_and_bar_at_a_150_percent_rest_on_a_1_5x_output_at_an_odd_position()
{
    assert_plain_window_has_no_gap(1.5, 1.5, (-101, -81));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_plain_buffer_meets_its_ring_and_bar_at_an_80_percent_rest_on_a_1_5x_output() {
    assert_plain_window_has_no_gap(1.5, 0.8, (-100, -80));
}

/// 214 x 162 lands on half a px at 1.25x, as 215 x 161 does at 1.5x.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_plain_buffer_meets_its_ring_and_bar_at_an_80_percent_rest_on_a_1_25x_output() {
    assert_plain_window_of_size_has_no_gap(1.25, 0.8, (-100, -80), (214, 162));
}

/// A window drawn for a 1.25x output, as one that decides its scale has it,
/// shown on a 1x output: its buffer is wider than the window by more than its
/// blank far column.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_drawn_at_1_25x_meets_its_ring_and_bar_at_100_percent_on_a_1x_output() {
    assert_window_drawn_at_has_no_gap(1.25, 1.0, 1.0, (-100, -80), (214, 162));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_drawn_at_1_25x_meets_its_ring_and_bar_at_an_80_percent_rest_on_a_1x_output() {
    assert_window_drawn_at_has_no_gap(1.25, 1.0, 0.8, (-100, -80), (214, 162));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_drawn_at_1_25x_meets_its_ring_and_bar_at_a_150_percent_rest_on_a_1x_output() {
    assert_window_drawn_at_has_no_gap(1.25, 1.0, 1.5, (-100, -80), (214, 162));
}

/// Drawn coarser than the output, the window's far px reach past its last
/// texel's centre.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_drawn_at_1_25x_meets_its_ring_and_bar_at_100_percent_on_a_1_5x_output() {
    assert_window_drawn_at_has_no_gap(1.25, 1.5, 1.0, (-100, -80), (214, 162));
}

/// A server-decorated window `size` big whose client commits `pixels`, a buffer
/// `texels` big, at a 100% rest on a `scale` output.
fn window_with_buffer(
    scale: f64,
    size: (u16, u16),
    texels: (i32, i32),
    pixels: &[u8],
) -> Option<(Scene, ClientId, WlSurface)> {
    let (mut scene, id, surface) =
        sharp_scene(&sharp_titled_toml(), scale, 1.0, (-100, -80), size)?;
    let window = scene.f.client(id).window(&surface);
    window.attach_shm_buffer(texels, pixels);
    window.commit();
    scene.f.double_roundtrip(id);
    Some((scene, id, surface))
}

/// The client gives `parent` a subsurface at `at`, `size` big, and commits to
/// it the [`plain_buffer`] a client drawing at `scale` gets, recoloured `rgb`.
fn add_plain_subsurface(
    scene: &mut Scene,
    id: ClientId,
    parent: &WlSurface,
    at: (i32, i32),
    size: (u16, u16),
    scale: f64,
    rgb: [u8; 3],
) {
    let sub = scene.f.client(id).create_subsurface(parent, at, size);
    let ((w, h), mut pixels) = plain_buffer(size, scale);
    for texel in pixels.as_chunks_mut::<4>().0 {
        if texel[3] > 0 {
            *texel = [rgb[2], rgb[1], rgb[0], 0xFF];
        }
    }
    let client = scene.f.client(id);
    let file = super::client::shm_file(&pixels);
    let pool = client.state.shm.as_ref().unwrap().create_pool(
        file.as_fd(),
        pixels.len() as i32,
        &client.qh,
        (),
    );
    let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &client.qh, ());
    sub.attach(Some(&buffer), 0, 0);
    sub.damage_buffer(0, 0, w, h);
    sub.commit();
    parent.commit();
    scene.f.double_roundtrip(id);
}

/// A client that draws its window into a subsurface one logical px in, over a
/// toplevel clear under it, on a 1.5x output. The subsurface's 215 x 161 lands
/// on half a px, so its buffer's far column and row are blank, and from the
/// half-px offset it is drawn a px narrower and shorter than its buffer.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_subsurface_at_an_odd_offset_meets_its_ring_and_bar_at_100_percent_on_a_1_5x_output() {
    let _gl = gl::lock();
    let texels = (324, 243);
    let mut pixels = bar_coloured(texels.0, texels.1);
    for y in 2..texels.1 {
        for x in 2..texels.0 {
            let i = ((y * texels.0 + x) * 4) as usize;
            pixels[i..i + 4].fill(0);
        }
    }
    let Some((mut scene, id, surface)) = window_with_buffer(1.5, (216, 162), texels, &pixels)
    else {
        return;
    };
    add_plain_subsurface(&mut scene, id, &surface, (1, 1), (215, 161), 1.5, BAR_RGB);

    assert_ring_and_bar_meet_the_body(&scene.frame());
}

/// A red subsurface inside its window, on half a px at 1.5x: its blank far
/// column shows the toplevel under it, as the client means it to.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_subsurface_inside_its_window_shows_the_toplevel_through_its_blank_far_column() {
    let _gl = gl::lock();
    let texels = (324, 243);
    let Some((mut scene, id, surface)) =
        window_with_buffer(1.5, (216, 162), texels, &bar_coloured(texels.0, texels.1))
    else {
        return;
    };
    add_plain_subsurface(&mut scene, id, &surface, (40, 40), (121, 81), 1.5, RED);

    let frame = scene.frame();
    let (x0, y0, x1, y1) = solid_bounds(&frame, RED);
    let past = px(&frame, x1 + 1, (y0 + y1) / 2);
    assert_eq!(
        (x1 + 1 - x0, past),
        (181, opaque(BAR_RGB)),
        "the subsurface's painted texels, then the toplevel"
    );
}

/// The focused window `app_id` at [`BODY_LOC`] on a `scale` output under
/// [`titled_toml`], closed: the close fade's first frame, before the fade has
/// moved, is the window's last live frame, content, ring, shadow and bar. Under
/// a camera at the origin and one a px off it, so at 1.5x each edge's half px
/// rounds both ways.
fn assert_close_fade_starts_from_the_live_frame(app_id: &str, scale: f64) {
    let _gl = gl::lock();
    for camera in [(0.0, 0.0), (1.0, 1.0)] {
        let mut mapped = None;
        let Some(mut scene) = Scene::new(&titled_toml(), SEAM_OUTPUT, scale, |f| {
            let id = f.add_client();
            let size = (BODY_SIZE.0 as u16, BODY_SIZE.1 as u16);
            let t = texels(size, scale);
            let surface = super::map_window_shm(f, id, app_id, size, t, &pattern(t.0, t.1));
            let window = window_by_app_id(f, app_id).unwrap();
            f.state().map_window(window, BODY_LOC, false);
            mapped = Some((id, surface));
        }) else {
            return;
        };
        let (id, surface) = mapped.unwrap();
        scene.view(camera, 1.0);
        let live = scene.frame();
        assert!(
            count(&live, is_shadow) > 0 && count(&live, |p| is_solid(p, FOCUSED_RGB)) > 0,
            "test setup bug: the window wears a focused ring and a shadow"
        );

        scene.f.client(id).window(&surface).destroy();
        scene.f.roundtrip(id);
        assert_eq!(
            scene.f.state().closing_snapshots.len(),
            1,
            "test setup bug: the window closes with a fade"
        );

        // The bake runs the ring's and shadow's shaders on its own target, where
        // a fragment's coords can differ in the last float bit and tip an edge
        // px's rounding by one.
        let fade = scene.frame();
        let off: Vec<_> = live
            .enumerate_pixels()
            .filter(|&(x, y, p)| {
                let q = fade.get_pixel(x, y);
                p.0.iter().zip(q.0).any(|(a, b)| a.abs_diff(b) > 1)
            })
            .map(|(x, y, p)| (x, y, *p, *fade.get_pixel(x, y)))
            .collect();
        assert!(
            off.is_empty(),
            "under camera {camera:?}, {} px differ; first (x, y, live, fade) = {:?}",
            off.len(),
            off.first()
        );
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_client_decorated_window_starts_its_close_fade_from_its_live_frame_on_a_1x_output() {
    assert_close_fade_starts_from_the_live_frame("csd", 1.0);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_client_decorated_window_starts_its_close_fade_from_its_live_frame_on_a_1_5x_output() {
    assert_close_fade_starts_from_the_live_frame("csd", 1.5);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_starts_its_close_fade_from_its_live_frame_on_a_1x_output() {
    assert_close_fade_starts_from_the_live_frame("titled", 1.0);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_starts_its_close_fade_from_its_live_frame_on_a_1_5x_output() {
    assert_close_fade_starts_from_the_live_frame("titled", 1.5);
}

/// Closes the window on `surface` and asserts the fade's first frame is
/// `live`, to within the bake's last-bit rounding.
fn assert_close_fade_is(scene: &mut Scene, id: ClientId, surface: &WlSurface, live: &RgbaImage) {
    scene.f.client(id).window(surface).destroy();
    scene.f.roundtrip(id);
    assert_eq!(
        scene.f.state().closing_snapshots.len(),
        1,
        "test setup bug: the window closes with a fade"
    );
    let fade = scene.frame();
    let off: Vec<_> = live
        .enumerate_pixels()
        .filter(|&(x, y, p)| {
            let q = fade.get_pixel(x, y);
            p.0.iter().zip(q.0).any(|(a, b)| a.abs_diff(b) > 1)
        })
        .map(|(x, y, p)| (x, y, *p, *fade.get_pixel(x, y)))
        .collect();
    assert!(
        off.is_empty(),
        "{} px differ; first (x, y, live, fade) = {:?}",
        off.len(),
        off.first()
    );
}

/// A fit window's ring hangs past the output, so live it draws square with no
/// ring or shadow on screen, and its close fade starts from that frame, also
/// when the client unmaps its toplevel before destroying it.
fn assert_fit_window_starts_its_close_fade_from_its_live_frame(scale: f64, unmap_first: bool) {
    let _gl = gl::lock();
    let mut mapped = None;
    let Some(mut scene) = Scene::new(BASE, OUTPUT_LOGICAL, scale, |f| {
        let id = f.add_client();
        let t = texels((300, 200), scale);
        let surface = super::map_window_shm(f, id, "a", (300, 200), t, &pattern(t.0, t.1));
        let window = window_by_app_id(f, "a").unwrap();
        f.state().fit_window(&window);
        let (w, h) = super::last_configured(f, id, &surface);
        let t = texels((w as u16, h as u16), scale);
        let client = f.client(id).window(&surface);
        client.set_size(w as u16, h as u16);
        client.attach_shm_buffer(t, &pattern(t.0, t.1));
        client.ack_last_and_commit();
        f.double_roundtrip(id);
        mapped = Some((id, surface));
    }) else {
        return;
    };
    let (id, surface) = mapped.unwrap();
    let live = scene.frame();
    let (w, h) = live.dimensions();
    assert!(
        [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)]
            .iter()
            .all(|&(x, y)| is_content(live.get_pixel(x, y))),
        "test setup bug: the fit window fills the output, corners and all"
    );
    if unmap_first {
        scene.f.client(id).window(&surface).attach_null();
        scene.f.client(id).window(&surface).commit();
        scene.f.roundtrip(id);
    }
    assert_close_fade_is(&mut scene, id, &surface, &live);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_fit_window_starts_its_close_fade_from_its_live_frame_on_a_1x_output() {
    assert_fit_window_starts_its_close_fade_from_its_live_frame(1.0, false);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_fit_window_starts_its_close_fade_from_its_live_frame_on_a_1_5x_output() {
    assert_fit_window_starts_its_close_fade_from_its_live_frame(1.5, false);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_fit_window_unmapped_before_its_destroy_starts_its_close_fade_from_its_live_frame() {
    assert_fit_window_starts_its_close_fade_from_its_live_frame(1.0, true);
}

/// A window whose ring lands flush with the output keeps the ring but squares
/// its corners and drops its shadow, and its close fade starts from that frame.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_ringed_flush_with_the_output_starts_its_close_fade_from_its_live_frame() {
    let _gl = gl::lock();
    // BASE's 2 px ring around this content fills the output exactly.
    let content = (OUTPUT_LOGICAL.0 - 4, OUTPUT_LOGICAL.1 - 4);
    let mut mapped = None;
    let Some(mut scene) = Scene::new(BASE, OUTPUT_LOGICAL, 1.0, |f| {
        let id = f.add_client();
        let t = texels(content, 1.0);
        mapped = Some((
            id,
            super::map_window_shm(f, id, "a", content, t, &pattern(t.0, t.1)),
        ));
    }) else {
        return;
    };
    let (id, surface) = mapped.unwrap();
    let window = window_by_app_id(&mut scene.f, "a").unwrap();
    let loc = window_position(&mut scene.f, &window);
    scene.view((f64::from(loc.x - 2), f64::from(loc.y - 2)), 1.0);
    let live = scene.frame();
    assert_eq!(
        px(&live, 0, 0),
        opaque(FOCUSED_RGB),
        "test setup bug: the flush ring's corner is square"
    );
    assert_close_fade_is(&mut scene, id, &surface, &live);
}

/// Walking out from `centre` along its row and its column, past the frame's
/// content and its ring: the first px past the ring is shadow, not blank.
fn assert_ring_meets_its_shadow(frame: &RgbaImage, centre: (u32, u32), what: &str) {
    let is_ring = |p: &Rgba<u8>| is_solid(p, FOCUSED_RGB) || is_solid(p, UNFOCUSED_RGB);
    let (cx, cy) = (i64::from(centre.0), i64::from(centre.1));
    for (side, step) in [
        ("left", (-1, 0)),
        ("right", (1, 0)),
        ("top", (0, -1)),
        ("bottom", (0, 1)),
    ] {
        let at = |i: i64| frame.get_pixel((cx + step.0 * i) as u32, (cy + step.1 * i) as u32);
        let ring = (0..).find(|&i| is_ring(at(i))).unwrap();
        let past = (ring..).find(|&i| !is_ring(at(i))).unwrap();
        assert!(
            is_shadow(at(past)),
            "{what}, {side}: past the ring at {:?} is {:?}",
            (cx + step.0 * past, cy + step.1 * past),
            at(past)
        );
    }
}

/// Four windows with a 1 px ring at whole positions, their tops one px apart,
/// on a `scale` output, under cameras a tenth of a px apart, at 100% and
/// zoomed: on every side the ring meets its shadow. Then all four close, and
/// the fades' first frame holds the same.
fn assert_rings_meet_their_shadows(scale: f64) {
    let _gl = gl::lock();
    let toml = BASE.replace("border_width = 2", "border_width = 1");
    let size = (BODY_SIZE.0 as u16, BODY_SIZE.1 as u16);
    let at = |i: i32| (60 + 261 * i, 100 + i);
    let mut mapped = None;
    let Some(mut scene) = Scene::new(&toml, SEAM_OUTPUT, scale, |f| {
        let id = f.add_client();
        let surfaces: Vec<_> = (0..4)
            .map(|i| {
                let app_id = format!("w{i}");
                let t = texels(size, scale);
                let surface = super::map_window_shm(f, id, &app_id, size, t, &pattern(t.0, t.1));
                let window = window_by_app_id(f, &app_id).unwrap();
                f.state().map_window(window, at(i), false);
                surface
            })
            .collect();
        mapped = Some((id, surfaces));
    }) else {
        return;
    };
    let (id, surfaces) = mapped.unwrap();
    let centres = |camera: f64, zoom: f64| -> Vec<(u32, u32)> {
        (0..4)
            .map(|i| {
                let (x, y) = at(i);
                let on_screen =
                    |v: i32, half: i32| ((f64::from(v + half) - camera) * zoom * scale) as u32;
                (on_screen(x, BODY_SIZE.0 / 2), on_screen(y, BODY_SIZE.1 / 2))
            })
            .collect()
    };
    for zoom in [1.4, 1.0] {
        for k in 0..10 {
            let camera = f64::from(k) / 10.0;
            scene.view((camera, camera), zoom);
            let frame = scene.frame();
            for (i, centre) in centres(camera, zoom).into_iter().enumerate() {
                assert_ring_meets_its_shadow(
                    &frame,
                    centre,
                    &format!("window {i} under camera {camera} at zoom {zoom}"),
                );
            }
        }
    }

    scene.view((0.0, 0.0), 1.0);
    scene.frame();
    for surface in &surfaces {
        scene.f.client(id).window(surface).destroy();
        scene.f.roundtrip(id);
    }
    assert_eq!(
        scene.f.state().closing_snapshots.len(),
        4,
        "test setup bug: every window closes with a fade"
    );
    let frame = scene.frame();
    for (i, centre) in centres(0.0, 1.0).into_iter().enumerate() {
        assert_ring_meets_its_shadow(&frame, centre, &format!("window {i}'s close fade"));
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_thin_ring_meets_its_shadow_on_every_side_on_a_1_25x_output() {
    assert_rings_meet_their_shadows(1.25);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_thin_ring_meets_its_shadow_on_every_side_on_a_1_5x_output() {
    assert_rings_meet_their_shadows(1.5);
}

/// What 8-bit rounding can stray a channel from its colour times the px's
/// coverage.
const ROUNDING_SLACK: f64 = 2.0;

/// How far a bare fringe px's alpha may stray above its coverage (rounding
/// gives under 2) before it counts as having a shadow under it (which adds 20
/// or more).
const SHADOW_MARGIN: f64 = 8.0;

/// The px of `rgb` at a coverage under one half, the anti-aliased px of an
/// edge whose centre lies outside it, each with whether anything is drawn
/// under it: over the clear background, that makes it more opaque than its
/// coverage.
fn outer_fringe(frame: &RgbaImage, rgb: [u8; 3]) -> Vec<((u32, u32), bool)> {
    let lit = (0..3).max_by_key(|&c| rgb[c]).unwrap();
    frame
        .enumerate_pixels()
        .filter_map(|(x, y, p)| {
            if p[lit] == 0 || 2 * u32::from(p[lit]) >= u32::from(rgb[lit]) {
                return None;
            }
            let coverage = f64::from(p[lit]) / f64::from(rgb[lit]);
            let of_the_edge = (0..3)
                .all(|c| (f64::from(p[c]) - f64::from(rgb[c]) * coverage).abs() <= ROUNDING_SLACK);
            of_the_edge.then(|| {
                let covered = f64::from(p[3]) > coverage * 255.0 + SHADOW_MARGIN;
                ((x, y), covered)
            })
        })
        .collect()
}

/// Four client-decorated windows with rounded corners and a `border` px ring
/// (none at 0), at whole positions on a `scale` output, seen at each of
/// `zooms`: every px of the ring's edge, or of the content's without a ring,
/// at under half coverage has the shadow under it, so no px between the frame
/// and its shadow shows the background.
fn assert_shadow_under_every_corner_fringe(scale: f64, border: i32, zooms: &[f64]) {
    let _gl = gl::lock();
    let toml = BASE.replace("border_width = 2", &format!("border_width = {border}"));
    let size = (120, 90);
    let at = |i: i32| (40 + 173 * i, 60 + 7 * i);
    let Some(mut scene) = Scene::new(&toml, SEAM_OUTPUT, scale, |f| {
        let id = f.add_client();
        let t = texels(size, scale);
        let pixels = bar_coloured(t.0, t.1);
        for i in 0..4 {
            let app_id = format!("w{i}");
            super::map_window_shm(f, id, &app_id, size, t, &pixels);
            let window = window_by_app_id(f, &app_id).unwrap();
            f.state().map_window(window, at(i), false);
        }
    }) else {
        return;
    };
    let edges: &[[u8; 3]] = if border > 0 {
        &[FOCUSED_RGB, UNFOCUSED_RGB]
    } else {
        &[BAR_RGB]
    };
    for &zoom in zooms {
        scene.view((0.0, 0.0), zoom);
        let frame = scene.frame();
        let fringe: Vec<_> = edges
            .iter()
            .flat_map(|&rgb| outer_fringe(&frame, rgb))
            .collect();
        let what = format!("{border} px of ring at zoom {zoom} on a {scale}x output");
        assert!(
            fringe.len() >= 16,
            "test setup bug: fewer fringe px than corners (16) with {what}"
        );
        let bare: Vec<_> = fringe
            .iter()
            .filter(|(_, covered)| !covered)
            .map(|&(position, _)| position)
            .collect();
        assert!(
            bare.is_empty(),
            "{what}: {} of {} fringe px have no shadow under them, at {bare:?}",
            bare.len(),
            fringe.len()
        );
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_rounded_window_without_a_ring_meets_its_shadow_round_its_corners_when_zoomed_on_a_1x_output() {
    assert_shadow_under_every_corner_fringe(1.0, 0, &[0.75, 0.9, 1.1, 1.3, 1.5, 2.0]);
}

/// At 100%, so only the output's scale is fractional.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_rounded_window_without_a_ring_meets_its_shadow_round_its_corners_on_fractional_outputs() {
    for scale in [1.25, 1.5, 1.75] {
        assert_shadow_under_every_corner_fringe(scale, 0, &[1.0]);
    }
}

/// Not at zoom 1.1: there a px of a 2 px ring lies about 0.002 px from changing
/// sides, close enough for another GL build's rounding to judge it the other way.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_rounded_ring_meets_its_shadow_round_its_corners_when_zoomed_on_a_1x_output() {
    for border in [1, 2] {
        assert_shadow_under_every_corner_fringe(1.0, border, &[0.75, 0.9, 1.3, 1.5, 2.0]);
    }
}

/// At 100%, so only the output's scale is fractional.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_rounded_ring_meets_its_shadow_round_its_corners_on_fractional_outputs() {
    for scale in [1.25, 1.5, 1.75] {
        for border in [1, 2] {
            assert_shadow_under_every_corner_fringe(scale, border, &[1.0]);
        }
    }
}

/// Walking out from `centre` of bar-coloured content along its row and its
/// column: on every side the content ends on the ring, and the ring is
/// `stroke` px.
fn assert_content_meets_a_whole_ring(
    frame: &RgbaImage,
    centre: (u32, u32),
    stroke: i64,
    what: &str,
) {
    let is_ring = |p: &Rgba<u8>| is_solid(p, FOCUSED_RGB) || is_solid(p, UNFOCUSED_RGB);
    let (cx, cy) = (i64::from(centre.0), i64::from(centre.1));
    for (side, step) in [
        ("left", (-1, 0)),
        ("right", (1, 0)),
        ("top", (0, -1)),
        ("bottom", (0, 1)),
    ] {
        let at = |i: i64| frame.get_pixel((cx + step.0 * i) as u32, (cy + step.1 * i) as u32);
        let past = (0..).find(|&i| !is_solid(at(i), BAR_RGB)).unwrap();
        let ring = (past..).find(|&i| !is_ring(at(i))).unwrap() - past;
        assert_eq!(
            ring,
            stroke,
            "{what}, {side}: past the content at {:?} is {:?}",
            (cx + step.0 * past, cy + step.1 * past),
            at(past)
        );
    }
}

/// Four client-decorated windows `size` big with a 1 px ring, their clients
/// drawing at the output's scale, at whole positions whose corners land on
/// different fractions of a px under a camera off the grid, on a `scale`
/// output. In the live frame, and in the fades' first frame once all four
/// close, each content meets its ring and the ring's stroke is whole on every
/// side.
fn assert_close_fades_meet_their_rings(size: (u16, u16), scale: f64) {
    let _gl = gl::lock();
    let toml = BASE.replace("border_width = 2", "border_width = 1");
    let camera = (0.7, 0.25);
    let at = |i: i32| (60 + 251 * i, 100 + i);
    let mut mapped = None;
    let Some(mut scene) = Scene::new(&toml, SEAM_OUTPUT, scale, |f| {
        let id = f.add_client();
        let (texels, pixels) = plain_buffer(size, scale);
        let surfaces: Vec<_> = (0..4)
            .map(|i| {
                let app_id = format!("w{i}");
                let surface = super::map_window_shm(f, id, &app_id, size, texels, &pixels);
                let window = window_by_app_id(f, &app_id).unwrap();
                f.state().map_window(window, at(i), false);
                surface
            })
            .collect();
        mapped = Some((id, surfaces));
    }) else {
        return;
    };
    let (id, surfaces) = mapped.unwrap();
    let stroke = scale.round().max(1.0) as i64;
    let centres: Vec<_> = (0..4)
        .map(|i| {
            let (x, y) = at(i);
            let on_screen = |v: i32, len: u16, camera: f64| {
                ((f64::from(v) + f64::from(len) / 2.0 - camera) * scale) as u32
            };
            (
                on_screen(x, size.0, camera.0),
                on_screen(y, size.1, camera.1),
            )
        })
        .collect();

    scene.view(camera, 1.0);
    let live = scene.frame();
    for (i, &centre) in centres.iter().enumerate() {
        assert_content_meets_a_whole_ring(&live, centre, stroke, &format!("window {i}, live"));
    }

    for surface in &surfaces {
        scene.f.client(id).window(surface).destroy();
        scene.f.roundtrip(id);
    }
    assert_eq!(
        scene.f.state().closing_snapshots.len(),
        4,
        "test setup bug: every window closes with a fade"
    );
    let fade = scene.frame();
    for (i, &centre) in centres.iter().enumerate() {
        assert_content_meets_a_whole_ring(&fade, centre, stroke, &format!("window {i}'s fade"));
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_101_wide_window_starts_its_close_fade_meeting_a_whole_ring_on_a_1_25x_output() {
    assert_close_fades_meet_their_rings((101, 101), 1.25);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_101_wide_window_starts_its_close_fade_meeting_a_whole_ring_on_a_1_5x_output() {
    assert_close_fades_meet_their_rings((101, 101), 1.5);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_215_wide_window_starts_its_close_fade_meeting_a_whole_ring_on_a_1_25x_output() {
    assert_close_fades_meet_their_rings((215, 161), 1.25);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_215_wide_window_starts_its_close_fade_meeting_a_whole_ring_on_a_1_5x_output() {
    assert_close_fades_meet_their_rings((215, 161), 1.5);
}

/// As [`assert_close_fades_meet_their_rings`], for a window pinned to the
/// screen, whose fade is drawn in screen space: pinned at (100, 101) on a
/// 1.25x output, its top lands a quarter px past a whole one, and its baked
/// picture's width 0.6 of a logical px past a whole one.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_pinned_window_starts_its_close_fade_meeting_a_whole_ring_on_a_1_25x_output() {
    let _gl = gl::lock();
    let (size, scale, at) = ((215u16, 161u16), 1.25, (100, 101));
    let toml = BASE.replace("border_width = 2", "border_width = 1");
    let mut mapped = None;
    let Some(mut scene) = Scene::new(&toml, SEAM_OUTPUT, scale, |f| {
        let id = f.add_client();
        let (texels, pixels) = plain_buffer(size, scale);
        let surface = super::map_window_shm(f, id, "pinned", size, texels, &pixels);
        let window = window_by_app_id(f, "pinned").unwrap();
        f.state().map_window(window.clone(), at, false);
        mapped = Some((id, surface, window));
    }) else {
        return;
    };
    let (id, surface, window) = mapped.unwrap();
    scene.view((0.0, 0.0), 1.0);
    scene.f.state().pin_window(&window).unwrap();
    tick_until_settled(&mut scene.f);
    assert_eq!(
        scene.f.state().stage.pin_of(&window).unwrap().screen_pos,
        Point::from(at),
        "test setup bug: the window is pinned where it was mapped"
    );
    let centre = (
        ((f64::from(at.0) + f64::from(size.0) / 2.0) * scale) as u32,
        ((f64::from(at.1) + f64::from(size.1) / 2.0) * scale) as u32,
    );
    assert_content_meets_a_whole_ring(&scene.frame(), centre, 1, "live");

    scene.f.client(id).window(&surface).destroy();
    scene.f.roundtrip(id);
    assert_eq!(
        scene.f.state().closing_snapshots.len(),
        1,
        "test setup bug: the window closes with a fade"
    );
    assert_content_meets_a_whole_ring(&scene.frame(), centre, 1, "fade");
}

/// A client-decorated window with a 1 px ring and its shadow, at canvas x 129
/// under a camera at x 0.7 on a 1.5x output: the left edge of what the fade
/// draws is 169.5 px, a tie, wherever it is worked out from logical values.
/// The fade's first frame draws the ring on the live frame's px.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_close_fade_draws_its_ring_on_the_live_px_where_its_edge_rounds_off_a_tie() {
    let _gl = gl::lock();
    let scale = 1.5;
    let toml = BASE.replace("border_width = 2", "border_width = 1");
    let mut mapped = None;
    let Some(mut scene) = Scene::new(&toml, SEAM_OUTPUT, scale, |f| {
        let id = f.add_client();
        let size = (BODY_SIZE.0 as u16, BODY_SIZE.1 as u16);
        let t = texels(size, scale);
        let surface = super::map_window_shm(f, id, "tie", size, t, &pattern(t.0, t.1));
        let window = window_by_app_id(f, "tie").unwrap();
        f.state().map_window(window, (129, 100), false);
        mapped = Some((id, surface));
    }) else {
        return;
    };
    let (id, surface) = mapped.unwrap();
    scene.view((0.7, 0.0), 1.0);
    let live = scene.frame();

    scene.f.client(id).window(&surface).destroy();
    scene.f.roundtrip(id);
    assert_eq!(
        scene.f.state().closing_snapshots.len(),
        1,
        "test setup bug: the window closes with a fade"
    );
    let fade = scene.frame();
    assert_eq!(
        solid_bounds(&fade, FOCUSED_RGB),
        solid_bounds(&live, FOCUSED_RGB),
        "the fade's ring (left) against the live ring (right)"
    );
}

/// A popup holding the keyboard keeps its window's ring focused in the live
/// frame, and so in the close fade's first frame.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_close_fade_keeps_the_focused_ring_while_a_popup_holds_the_keyboard() {
    let _gl = gl::lock();
    let mut mapped = None;
    let Some(mut scene) = Scene::new(BASE, SEAM_OUTPUT, 1.0, |f| {
        let id = f.add_client();
        let size = (BODY_SIZE.0 as u16, BODY_SIZE.1 as u16);
        let t = texels(size, 1.0);
        let surface = super::map_window_shm(f, id, "parent", size, t, &pattern(t.0, t.1));
        let window = window_by_app_id(f, "parent").unwrap();
        f.state().map_window(window, BODY_LOC, false);
        super::map_popup(f, id, &surface);
        mapped = Some((id, surface));
    }) else {
        return;
    };
    let (id, surface) = mapped.unwrap();
    let window = window_by_app_id(&mut scene.f, "parent").unwrap();
    let popup = super::first_popup_surface(&super::server_surface(&window)).expect("popup tracked");
    let keyboard = scene.f.state().seat.get_keyboard().unwrap();
    keyboard.set_focus(
        scene.f.state(),
        Some(FocusTarget(popup)),
        SERIAL_COUNTER.next_serial(),
    );
    let focused_ring = |frame: &RgbaImage| {
        count(frame, |p| is_solid(p, FOCUSED_RGB)) > 0
            && count(frame, |p| is_solid(p, UNFOCUSED_RGB)) == 0
    };
    assert!(
        focused_ring(&scene.frame()),
        "test setup bug: the live ring is focused while the popup holds the keyboard"
    );

    scene.f.client(id).window(&surface).destroy();
    scene.f.roundtrip(id);
    assert_eq!(
        scene.f.state().closing_snapshots.len(),
        1,
        "test setup bug: the window closes with a fade"
    );
    assert!(focused_ring(&scene.frame()), "the fade's ring is focused");
}

/// A client-decorated window whose 215 x 161 geometry sits 20 px inside its
/// surface, as a client drawing its own shadow places it, at a 150% rest on a
/// 1.5x output. Its client draws at the output's scale: the geometry
/// bar-coloured where it paints whole texels, its shadow everywhere else.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_inside_its_own_shadow_meets_its_ring_at_a_150_percent_rest_on_a_1_5x_output() {
    let _gl = gl::lock();
    const MARGIN: u16 = 20;
    let (scale, size) = (1.5, (215u16, 161u16));
    let toml = format!("[zoom]\nmax = 4\n\n{}", styled_toml());
    let mut mapped = None;
    let Some(mut scene) = Scene::new(&toml, SEAM_OUTPUT, scale, |f| {
        let id = f.add_client();
        let surface = map_with_margin(f, id, "shadowed", size, scale);
        super::sharp_zoom::place(f, "shadowed", (-100, -80));
        f.client(id).get_fractional_scale(&surface);
        f.double_roundtrip(id);
        mapped = Some((id, surface));
    }) else {
        return;
    };
    let (id, surface) = mapped.unwrap();
    let output = scene.output.clone();
    super::sharp_zoom::rest_at(&mut scene.f, &output, id, 1.5);

    let surface_size = (size.0 + 2 * MARGIN, size.1 + 2 * MARGIN);
    let extent = |n: u16| f64::from(n) * scale;
    let texels = (
        extent(surface_size.0).round() as i32,
        extent(surface_size.1).round() as i32,
    );
    let inset = extent(MARGIN) as i32;
    let painted = |n: u16| (extent(n) - 0.5 - 1e-3).ceil() as i32;
    let (end_x, end_y) = (inset + painted(size.0), inset + painted(size.1));
    let mut pixels = bar_coloured(texels.0, texels.1);
    for y in 0..texels.1 {
        for x in 0..texels.0 {
            if x < inset || y < inset || x >= end_x || y >= end_y {
                let i = ((y * texels.0 + x) * 4) as usize;
                pixels[i..i + 4].copy_from_slice(&[0, 0, 0, 0x40]);
            }
        }
    }
    let window = scene.f.client(id).window(&surface);
    window.attach_shm_buffer(texels, &pixels);
    window.commit();
    scene.f.double_roundtrip(id);

    assert_ring_and_bar_meet_the_body(&scene.frame());
}

/// The pixels of the content span on the frame's middle row: every pixel from
/// the first to the last that is not clear.
fn middle_row_span(frame: &RgbaImage) -> Vec<[u8; 4]> {
    let y = frame.height() / 2;
    let row: Vec<_> = (0..frame.width()).map(|x| px(frame, x, y)).collect();
    let first = row.iter().position(|p| p[3] > 0).expect("content drawn");
    let last = row.iter().rposition(|p| p[3] > 0).unwrap();
    row[first..=last].to_vec()
}

/// A 200 x 100 window at a 200% rest on a scale-1 output, whose client draws
/// alternating red and blue columns at the density it was told, is drawn
/// texel for pixel: its middle row is red and blue columns, unblurred.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_2x_buffer_at_a_200_percent_rest_is_drawn_texel_for_pixel() {
    let _gl = gl::lock();
    let toml = format!(
        "[zoom]\nmax = 4\n\n{}",
        stand_in_toml(NO_BACKGROUND, "#2a3f5f", 0, false)
    );
    let size = (200, 100);
    let Some((mut scene, id, surface)) = sharp_scene(&toml, 1.0, 2.0, (-100, -50), size) else {
        return;
    };
    let density = told_scale(&mut scene, id, &surface) as i32;
    draw_buffer(&mut scene, id, &surface, size, density, alternating_columns);

    let span = middle_row_span(&scene.frame());

    let alternating: Vec<_> = (0..400)
        .map(|x| opaque(if x % 2 == 0 { RED } else { BLUE }))
        .collect();
    assert!(
        span == alternating,
        "the window's row is not red and blue columns pixel for pixel: {} px wide, \
         {} of them not red or blue",
        span.len(),
        span.iter()
            .filter(|p| **p != opaque(RED) && **p != opaque(BLUE))
            .count()
    );
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn with_the_default_max_a_zoom_out_and_back_redraws_the_same_frame() {
    let _gl = gl::lock();
    let size = (215, 161);
    let Some((mut scene, id, surface)) = sharp_scene(&titled_toml(), 1.0, 1.0, (-100, -80), size)
    else {
        return;
    };
    draw_buffer(&mut scene, id, &surface, size, 1, bar_coloured);
    let output = scene.output.clone();
    let before = scene.frame();
    assert!(
        count(&before, |p| is_solid(p, FOCUSED_RGB)
            || is_solid(p, UNFOCUSED_RGB))
            > 0,
        "test setup bug: the ring is drawn"
    );

    for zoom in [0.5, 1.0] {
        super::sharp_zoom::rest_at(&mut scene.f, &output, id, zoom);
        scene.frame();
    }

    assert_same_pixels(&before, &scene.frame());
}
