//! A scene a long way past where an i32 saturates is drawn, culled, faded and
//! screenshot exactly as the same scene near the origin. Each scenario builds
//! its scene twice, with the camera and everything on the canvas shifted by
//! `FAR` the second time, and compares the pixels. The `past_the_i32_range`
//! scenarios instead put a window's destination, its picture or a stand-in
//! further from the view than an i32 reaches, and compare with the frame
//! that distance would make if it were short. One does the same with a
//! destination inside that range, past where f32 holds every whole pixel.
//!
//! Every scene runs with `[background] type = "none"`, or a wallpaper fixed to
//! the output where frost needs something behind it, so nothing in a frame
//! depends on the camera except what sits on the canvas, and whole frames are
//! compared.
//!
//! `#[ignore]`d like the other GL scenarios; each takes [`gl::lock`] first.

use std::path::Path;
use std::time::{Duration, Instant};

use image::{Rgba, RgbaImage};
use smithay::backend::renderer::element::Element;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::output::Output;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size};

use driftwm::canvas::{CanvasLoc, REL_I32_BOUND};

use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response, ScreenshotTarget, WindowSelector};
use crate::render::OutputRenderElements;
use crate::state::StageWindow;

use super::blur_pixels::{install_with_blur, uninstall_with_blur};
use super::client::ClientId;
use super::real::TempDir;
use super::render_pixels::solid_bgra;
use super::{
    Fixture, config, gl, map_window_shm, park_view, settle, tick_until_settled, window_by_app_id,
};

const FAR: f64 = 1e12;
const OUTPUT: (u16, u16) = (800, 600);
const WINDOW: (u16, u16) = (300, 200);

const TOML: &str = "[background]\n\
    type = \"none\"\n\
    \n\
    [decorations]\n\
    default_mode = \"client\"\n\
    border_width = 2\n\
    border_color = \"#557799\"\n\
    border_color_focused = \"#ee8833\"\n\
    bg_color = \"#2a3f5f\"\n\
    corner_radius = 9\n\
    shadow = true\n\
    \n\
    [[window_rules]]\n\
    app_id = \"ssd\"\n\
    decoration = \"server\"\n";

/// `(x, y)` past `origin` on the x axis.
fn at(origin: f64, x: f64, y: f64) -> CanvasLoc {
    CanvasLoc::rounded(Point::from((origin + x, y)))
}

/// A fixture with a renderer, its one output's camera at `origin` on x.
/// `None` when this machine has no EGL.
fn scene(origin: f64) -> Option<(Fixture, Output)> {
    scene_under(TOML, origin)
}

/// [`scene`] under `toml`.
fn scene_under(toml: &str, origin: f64) -> Option<(Fixture, Output)> {
    scene_installed(toml, origin, gl::install)
}

/// [`scene_under`], its renderer put in place by `install`.
fn scene_installed(
    toml: &str,
    origin: f64,
    install: fn(&mut Fixture, GlesRenderer),
) -> Option<(Fixture, Output)> {
    let renderer = gl::surfaceless_renderer("far pixels")?;
    let mut f = Fixture::with_config(config(toml));
    f.skip_baseline_check();
    let output = f.add_output(1, OUTPUT);
    install(&mut f, renderer);
    park_view(&mut f, Point::from((origin, 0.0)), 1.0);
    f.state().update_output_from_camera();
    wait_for_fonts();
    Some((f, output))
}

/// Title bars and stand-in labels rasterize empty until the font scan lands.
pub(super) fn wait_for_fonts() {
    let (fonts_loaded, loaded) = std::sync::mpsc::channel();
    driftwm::text::warm_fonts(move || {
        let _ = fonts_loaded.send(());
    });
    loaded
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the font scan finishes");
}

/// A server-decorated window at `(200, 150)` past `origin`.
fn map_ssd_window(
    f: &mut Fixture,
    origin: f64,
) -> (ClientId, wayland_client::protocol::wl_surface::WlSurface) {
    map_ssd_window_painted(f, origin, [0x30, 0x60, 0xC0, 0xFF])
}

/// [`map_ssd_window`], its content filled with premultiplied BGRA `paint`.
fn map_ssd_window_painted(
    f: &mut Fixture,
    origin: f64,
    paint: [u8; 4],
) -> (ClientId, wayland_client::protocol::wl_surface::WlSurface) {
    let id = f.add_client();
    let texels = (i32::from(WINDOW.0), i32::from(WINDOW.1));
    let pixels = solid_bgra(texels.0, texels.1, paint, false);
    let surface = map_window_shm(f, id, "ssd", WINDOW, texels, &pixels);
    let window = window_by_app_id(f, "ssd").unwrap();
    // Mapping may have armed a flight toward the window.
    park_view(f, Point::from((origin, 0.0)), 1.0);
    f.state()
        .map_window(window, at(origin, 200.0, 150.0), false);
    f.roundtrip(id);
    tick_until_settled(f);
    (id, surface)
}

/// A live frame read back, and where the frost elements it was composed with
/// sit, in output pixels.
struct Frame {
    pixels: RgbaImage,
    frost: Vec<Rectangle<i32, Physical>>,
}

fn frame(f: &mut Fixture, output: &Output) -> Frame {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let elements = crate::render::compose_frame(f.state(), backend.renderer(), output, Vec::new());
    let frost = elements
        .iter()
        .filter_map(|e| match e {
            OutputRenderElements::Blur(frost) => Some(frost.geometry(Scale::from(1.0))),
            _ => None,
        })
        .collect();
    let refs: Vec<&OutputRenderElements> = elements.iter().collect();
    let size = (i32::from(OUTPUT.0), i32::from(OUTPUT.1));
    let bytes = crate::render::render_elements_to_rgba(
        backend.renderer(),
        Size::<i32, Physical>::from(size),
        Scale::from(1.0),
        &refs,
    );
    f.state().backend = Some(backend);
    Frame {
        pixels: RgbaImage::from_raw(size.0 as u32, size.1 as u32, bytes.unwrap()).unwrap(),
        frost,
    }
}

fn render_frame(f: &mut Fixture, output: &Output) -> RgbaImage {
    frame(f, output).pixels
}

/// How many elements `output`'s live frame is built from.
fn element_count(f: &mut Fixture, output: &Output) -> usize {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let count =
        crate::render::compose_frame(f.state(), backend.renderer(), output, Vec::new()).len();
    f.state().backend = Some(backend);
    count
}

fn screenshot(f: &mut Fixture, dir: &Path, name: &str, target: ScreenshotTarget) -> RgbaImage {
    let path = dir.join(name);
    let reply = dispatch(
        Request::Screenshot {
            target,
            scale: 1.0,
            path: path.to_string_lossy().into_owned(),
        },
        f.state(),
    );
    let Ok(Response::Screenshot { width, height, .. }) = reply else {
        panic!("expected a Screenshot reply, got {reply:?}");
    };
    let img = image::open(&path).expect("open the capture").to_rgba8();
    assert_eq!((img.width(), img.height()), (width, height));
    img
}

fn teardown(mut f: Fixture, output: &Output) {
    f.state().render.remove_output(&output.name());
    gl::uninstall(&mut f);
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

fn drawn_pixels(img: &RgbaImage) -> usize {
    img.pixels().filter(|p| p[3] > 0).count()
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_far_window_is_drawn_as_near_the_origin() {
    let _gl = gl::lock();
    let frame_at = |origin: f64| {
        let (mut f, output) = scene(origin)?;
        map_ssd_window(&mut f, origin);
        let frame = render_frame(&mut f, &output);
        teardown(f, &output);
        Some(frame)
    };
    let Some(near) = frame_at(0.0) else {
        return;
    };
    assert!(
        drawn_pixels(&near) > 0,
        "test setup bug: the window is drawn"
    );
    let far = frame_at(FAR).unwrap();
    assert_same_pixels(&near, &far, "frame");
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_far_screenshot_matches_one_near_the_origin() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let shots_at = |origin: f64, tag: &str| {
        let (mut f, output) = scene(origin)?;
        map_ssd_window(&mut f, origin);
        let window = screenshot(
            &mut f,
            temp.path(),
            &format!("{tag}-window.png"),
            ScreenshotTarget::Window {
                window: Some(WindowSelector::AppId("ssd".into())),
            },
        );
        let viewport = screenshot(
            &mut f,
            temp.path(),
            &format!("{tag}-viewport.png"),
            ScreenshotTarget::Viewport,
        );
        teardown(f, &output);
        Some((window, viewport))
    };
    let Some((near_window, near_viewport)) = shots_at(0.0, "near") else {
        return;
    };
    assert!(
        drawn_pixels(&near_window) > 0 && drawn_pixels(&near_viewport) > 0,
        "test setup bug: both captures show the window"
    );
    let (far_window, far_viewport) = shots_at(FAR, "far").unwrap();
    assert_same_pixels(&near_window, &far_window, "window screenshot");
    assert_same_pixels(&near_viewport, &far_viewport, "viewport screenshot");
}
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_far_stand_in_is_drawn_culled_and_faded_as_near_the_origin() {
    let _gl = gl::lock();
    let frames_at = |origin: f64| {
        let (mut f, output) = scene(origin)?;
        let shown = f.state().insert_suspended_for_test(
            1,
            at(origin, 100.0, 120.0),
            Size::from((220, 160)),
            "shown",
            "Shown",
        );
        // Two viewports to the right: culled.
        let away = f.state().insert_suspended_for_test(
            2,
            at(origin, 100.0 + 1600.0, 120.0),
            Size::from((220, 160)),
            "away",
            "Away",
        );
        let elements = element_count(&mut f, &output);
        let drawn = render_frame(&mut f, &output);
        f.state().dismiss_suspended(shown);
        for _ in 0..2 {
            f.state().tick_window_animations(super::TICK);
        }
        assert_eq!(f.state().standin_fades.len(), 1, "the dismissal fades");
        let fading = render_frame(&mut f, &output);
        f.state().dismiss_suspended(away);
        teardown(f, &output);
        Some((elements, drawn, fading))
    };
    let Some((near_elements, near_drawn, near_fading)) = frames_at(0.0) else {
        return;
    };
    assert!(
        drawn_pixels(&near_drawn) > 0 && drawn_pixels(&near_fading) > 0,
        "test setup bug: the stand-in and its fade are drawn"
    );
    let (far_elements, far_drawn, far_fading) = frames_at(FAR).unwrap();
    assert_eq!(
        far_elements, near_elements,
        "the frame is built from the same elements, the stand-in out of view culled"
    );
    assert_same_pixels(&near_drawn, &far_drawn, "stand-in");
    assert_same_pixels(&near_fading, &far_fading, "fading stand-in");
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_far_closing_window_fades_as_near_the_origin() {
    let _gl = gl::lock();
    let frame_at = |origin: f64| {
        let (mut f, output) = scene(origin)?;
        let (id, surface) = map_ssd_window(&mut f, origin);
        f.client(id).window(&surface).destroy();
        f.roundtrip(id);
        for _ in 0..2 {
            f.state().tick_window_animations(super::TICK);
        }
        assert_eq!(f.state().closing_snapshots.len(), 1, "the close fades");
        let frame = render_frame(&mut f, &output);
        teardown(f, &output);
        Some(frame)
    };
    let Some(near) = frame_at(0.0) else {
        return;
    };
    assert!(
        drawn_pixels(&near) > 0,
        "test setup bug: the close is drawn"
    );
    let far = frame_at(FAR).unwrap();
    assert_same_pixels(&near, &far, "closing window");
}

/// Everything at once over the dot grid: a decorated window, a stand-in and
/// the grid between them, the whole scene moved out by a whole number of the
/// grid's 80 px periods.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_far_frame_of_chrome_a_stand_in_and_the_dot_grid_is_drawn_as_near_the_origin() {
    let _gl = gl::lock();
    assert_eq!(FAR % 80.0, 0.0, "test setup bug: FAR is whole dot periods");
    let dot_grid = TOML.replace("type = \"none\"", "type = \"default\"");
    let frame_at = |origin: f64| {
        let (mut f, output) = scene_under(&dot_grid, origin)?;
        map_ssd_window(&mut f, origin);
        let stand_in = f.state().insert_suspended_for_test(
            1,
            at(origin, 530.0, 320.0),
            Size::from((220, 160)),
            "shown",
            "Shown",
        );
        let frame = render_frame(&mut f, &output);
        f.state().dismiss_suspended(stand_in);
        teardown(f, &output);
        Some(frame)
    };
    let Some(near) = frame_at(0.0) else {
        return;
    };
    let colours: std::collections::HashSet<_> = near.pixels().collect();
    assert!(
        drawn_pixels(&near) == near.pixels().len() && colours.len() > 3,
        "test setup bug: the grid covers the frame under the window and stand-in"
    );
    let far = frame_at(FAR).unwrap();
    assert_same_pixels(&near, &far, "frame");
}

/// Where the grid is 16 px, a fitted window's title bar can only land a few
/// px off flush with the top of the output. Its frame still counts as
/// covering the output, so it sheds its shadow and rounded corners as it does
/// near the origin, and no pixel is left half drawn.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_fitted_where_the_grid_is_coarse_sheds_its_chrome_as_near_the_origin() {
    let _gl = gl::lock();
    let frames_at = |origin: f64| {
        let (mut f, output) = scene(origin)?;
        let (id, surface) = map_ssd_window(&mut f, origin);
        let window = window_by_app_id(&mut f, "ssd").unwrap();
        // Far on both axes, so the bar's offset from the content rounds too.
        let corner: Point<f64, Logical> = Point::from((origin, origin));
        park_view(&mut f, corner, 1.0);
        f.state().update_output_from_camera();
        f.state().map_window(
            window.clone(),
            CanvasLoc::rounded(corner + Point::from((200.0, 150.0))),
            false,
        );
        f.roundtrip(id);
        tick_until_settled(&mut f);
        let unfitted = render_frame(&mut f, &output);

        f.state().fit_window(&window);
        f.roundtrip(id);
        let (w, h) = f
            .client(id)
            .window(&surface)
            .configures_received
            .last()
            .unwrap()
            .1
            .size;
        let pixels = solid_bgra(1, 1, [0x30, 0x60, 0xC0, 0xFF], false);
        let client_window = f.client(id).window(&surface);
        client_window.set_size(w as u16, h as u16);
        client_window.attach_shm_buffer((1, 1), &pixels);
        client_window.ack_last_and_commit();
        f.double_roundtrip(id);
        // The resize holds the fit's pan until it settles.
        tick_until_settled(&mut f);
        settle(&mut f);
        let fitted = render_frame(&mut f, &output);
        teardown(f, &output);
        Some((unfitted, fitted))
    };
    let half_drawn = |img: &RgbaImage| img.pixels().filter(|p| p[3] > 0 && p[3] < 255).count();
    let Some((unfitted, near)) = frames_at(0.0) else {
        return;
    };
    assert!(
        half_drawn(&unfitted) > 0,
        "test setup bug: a floating window casts a soft shadow"
    );
    assert_eq!(
        half_drawn(&near),
        0,
        "test setup bug: near the origin the fit sheds it"
    );
    let (_, far) = frames_at(1e17).unwrap();
    assert!(
        drawn_pixels(&far) > 0,
        "test setup bug: the far fit is drawn"
    );
    assert_eq!(half_drawn(&far), 0);
}

/// Each way off the view, far enough that a physical pixel's offset from it
/// no longer fits an i32.
const PAST_I32: [(f64, f64); 4] = [(3e9, 0.0), (-3e9, 0.0), (0.0, 3e9), (0.0, -3e9)];

/// What the frosted window paints: [`map_ssd_window`]'s colour at half alpha,
/// premultiplied BGRA, so the frost behind it shows in every pixel of its
/// content.
const HALF_CLEAR: [u8; 4] = [0x18, 0x30, 0x60, 0x80];

/// [`scene`] with the server-decorated window frosted, over a wallpaper. The
/// wallpaper is fixed to the output, so it is the same behind every frame
/// wherever the camera is, and it changes every few pixels, so frost moved by
/// a pixel blurs a different part of it. Without something behind the window
/// the frost would be of nothing and change no pixel.
fn frosted_scene(dir: &Path) -> Option<(Fixture, Output)> {
    let wallpaper = dir.join("wallpaper.png");
    RgbaImage::from_fn(u32::from(OUTPUT.0), u32::from(OUTPUT.1), |x, y| {
        Rgba([(x * 6) as u8, (y * 11) as u8, ((x + y) * 3) as u8, 255])
    })
    .save(&wallpaper)
    .unwrap();
    let toml =
        TOML.replace(
            "type = \"none\"",
            &format!("type = \"wallpaper\"\npath = \"{}\"", wallpaper.display()),
        )
        .replace(
            "decoration = \"server\"\n",
            "decoration = \"server\"\nblur = true\n",
        ) + "\n[effects]\nblur_radius = 5\nblur_strength = 1.5\nanimate_blur_fps = 0\n";
    scene_installed(&toml, 0.0, install_with_blur)
}

/// Where the frost of the server-decorated window goes with its picture at
/// `picture`: under its bar and body.
fn frost_under(f: &mut Fixture, picture: Point<f64, Logical>) -> Rectangle<i32, Physical> {
    let bar = f.state().config.decorations.title_bar_height;
    let at = picture - f.state().camera();
    Rectangle::new(
        (at.x.round() as i32, at.y.round() as i32 - bar).into(),
        (i32::from(WINDOW.0), i32::from(WINDOW.1) + bar).into(),
    )
}

fn on_output(r: Rectangle<i32, Physical>) -> bool {
    r.overlaps(Rectangle::from_size(
        (i32::from(OUTPUT.0), i32::from(OUTPUT.1)).into(),
    ))
}

/// The frost in `frame` that reaches onto the output.
fn frost_on_output(frame: &Frame) -> Vec<Rectangle<i32, Physical>> {
    frame
        .frost
        .iter()
        .copied()
        .filter(|&r| on_output(r))
        .collect()
}

fn moved(loc: CanvasLoc, by: (f64, f64)) -> CanvasLoc {
    CanvasLoc::rounded(loc.to_f64() + Point::from(by))
}

/// Where `element`'s picture is.
fn picture_of(f: &mut Fixture, element: &StageWindow) -> Point<f64, Logical> {
    let id = f.state().stage.id_of(element).unwrap();
    let loc = f.state().stage.position_of(element).unwrap();
    f.state()
        .geometry_seed(id, loc, element.geometry().size)
        .loc
}

/// Put `element` back where it rests, nothing in flight.
fn back_to_rest(f: &mut Fixture, element: &StageWindow, rest: CanvasLoc) {
    park_view(f, Point::from((0.0, 0.0)), 1.0);
    f.state().update_output_from_camera();
    f.state().map_window(element.clone(), rest, false);
    tick_until_settled(f);
}

/// Two frames of one picture, headed far and headed near.
struct Slide {
    far: Frame,
    near: Frame,
    picture: Point<f64, Logical>,
}

/// The frame with `element` a first tick into a slide from where it rests
/// toward `leg` away, then the frame with that same picture headed somewhere
/// a ten-millionth of the way instead.
fn far_and_near_slide(
    f: &mut Fixture,
    output: &Output,
    element: &StageWindow,
    leg: (f64, f64),
) -> Slide {
    let rest = f.state().stage.position_of(element).unwrap();
    f.state()
        .map_window(element.clone(), moved(rest, leg), false);
    f.state().animate_element_move_from(element, rest, None);
    // A nanosecond's tick per 3e9 px of the leg carries the picture a few dozen px.
    let tick = (3e9 / leg.0.abs().max(leg.1.abs())).round().max(1.0);
    f.state()
        .tick_window_animations_at(Duration::from_nanos(tick as u64), Instant::now());
    let picture = picture_of(f, element);
    let travelled = picture - rest.to_f64();
    assert!(
        (10.0..200.0).contains(&travelled.x.abs().max(travelled.y.abs())),
        "test setup bug: the picture is a little way into the slide, {travelled:?}"
    );
    let far = frame(f, output);

    f.state().map_window(
        element.clone(),
        moved(rest, (leg.0 / 1e7, leg.1 / 1e7)),
        false,
    );
    // Seeded on the picture in flight, not on `rest`.
    f.state().animate_element_move_from(element, rest, None);
    assert_eq!(
        picture_of(f, element),
        picture,
        "test setup bug: the same picture"
    );
    let near = frame(f, output);

    back_to_rest(f, element, rest);
    Slide { far, near, picture }
}

/// A half-transparent window sliding toward a destination past the i32 range
/// draws its title bar, border, shadow, clipped corners and frost where its
/// picture is, pixel for pixel as the same picture headed somewhere near. The
/// frost is under the picture in both frames, and shows through the content.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_sliding_past_the_i32_range_is_drawn_as_one_sliding_nearby() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let Some((mut f, output)) = frosted_scene(temp.path()) else {
        return;
    };
    map_ssd_window_painted(&mut f, 0.0, HALF_CLEAR);
    let window = StageWindow::Client(window_by_app_id(&mut f, "ssd").unwrap());
    for leg in PAST_I32 {
        let slide = far_and_near_slide(&mut f, &output, &window, leg);
        let under_picture = vec![frost_under(&mut f, slide.picture)];
        assert!(
            on_output(under_picture[0]),
            "test setup bug: the picture is on screen"
        );
        assert_eq!(
            slide.near.frost, under_picture,
            "sliding {leg:?} away, headed near: the frost is under the picture"
        );
        assert_eq!(
            slide.far.frost, under_picture,
            "sliding {leg:?} away: the frost is under the picture"
        );
        assert_same_pixels(
            &slide.near.pixels,
            &slide.far.pixels,
            &format!("sliding {leg:?} away"),
        );
    }
    uninstall_with_blur(&mut f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_sliding_past_the_i32_range_is_drawn_as_one_sliding_nearby() {
    let _gl = gl::lock();
    let Some((mut f, output)) = scene(0.0) else {
        return;
    };
    let sid = f.state().insert_suspended_for_test(
        1,
        at(0.0, 100.0, 120.0),
        Size::from((220, 160)),
        "shown",
        "Shown",
    );
    tick_until_settled(&mut f);
    let stand_in = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    for leg in PAST_I32 {
        let Slide { far, near, .. } = far_and_near_slide(&mut f, &output, &stand_in, leg);
        assert!(
            drawn_pixels(&near.pixels) > 0,
            "test setup bug: the picture is on screen"
        );
        assert_same_pixels(&near.pixels, &far.pixels, &format!("sliding {leg:?} away"));
    }
    f.state().dismiss_suspended(sid);
    teardown(f, &output);
}

/// How far a client drawing its own shadow reaches past its geometry at the
/// top-left. Not a multiple of 8, so 1e8 px out, where f32 steps by 8, the
/// offset between the two can't survive rounding each position to f32.
const SHADOW_MARGIN: i32 = 20;

/// A client-decorated window at `(200, 150)`, its surface reaching
/// [`SHADOW_MARGIN`] past its geometry.
fn map_window_with_margin(f: &mut Fixture) -> StageWindow {
    let id = f.add_client();
    let margin = SHADOW_MARGIN as u16;
    let logical = (WINDOW.0 + 2 * margin, WINDOW.1 + 2 * margin);
    let texels = (i32::from(logical.0), i32::from(logical.1));
    let pixels = solid_bgra(texels.0, texels.1, [0x30, 0x60, 0xC0, 0xFF], false);
    let client_window = f.client(id).create_window();
    let surface = client_window.surface.clone();
    client_window.set_app_id("csd");
    client_window.commit();
    f.roundtrip(id);
    let client_window = f.client(id).window(&surface);
    client_window.set_size(logical.0, logical.1);
    client_window.set_geometry(
        SHADOW_MARGIN,
        SHADOW_MARGIN,
        i32::from(WINDOW.0),
        i32::from(WINDOW.1),
    );
    client_window.attach_shm_buffer(texels, &pixels);
    client_window.ack_last_and_commit();
    f.double_roundtrip(id);
    let window = window_by_app_id(f, "csd").unwrap();
    park_view(f, Point::from((0.0, 0.0)), 1.0);
    f.state()
        .map_window(window.clone(), at(0.0, 200.0, 150.0), false);
    f.roundtrip(id);
    tick_until_settled(f);
    StageWindow::Client(window)
}

/// A window sliding toward a destination 1e8 or 2e9 px away, inside the i32
/// range and so drawn from there, clips its content to its rounded geometry
/// where its picture is, pixel for pixel as the same picture headed somewhere
/// near. Its surface reaches past its geometry, and that far out f32 holds
/// neither position to the pixel.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_sliding_far_inside_the_i32_range_is_clipped_as_one_sliding_nearby() {
    let _gl = gl::lock();
    let Some((mut f, output)) = scene(0.0) else {
        return;
    };
    let window = map_window_with_margin(&mut f);
    let rest = f.state().stage.position_of(&window).unwrap();
    let geom_loc = window.geometry().loc.to_f64();
    assert_eq!(
        geom_loc,
        Point::from((f64::from(SHADOW_MARGIN), f64::from(SHADOW_MARGIN))),
        "test setup bug: the surface reaches past the geometry"
    );
    let mut differing = Vec::new();
    for distance in [1e8, 2e9] {
        for (x, y) in PAST_I32 {
            let leg = (x / 3e9 * distance, y / 3e9 * distance);
            let from_view = moved(rest, leg).to_f64() - f.state().camera();
            assert!(
                [from_view, from_view - geom_loc]
                    .iter()
                    .all(|p| p.x.abs().max(p.y.abs()) <= REL_I32_BOUND),
                "test setup bug: the window is drawn from its destination {from_view:?} away"
            );
            let Slide { far, near, .. } = far_and_near_slide(&mut f, &output, &window, leg);
            assert!(
                drawn_pixels(&near.pixels) > 0,
                "test setup bug: the picture is on screen"
            );
            let count = near
                .pixels
                .pixels()
                .zip(far.pixels.pixels())
                .filter(|(n, f)| n != f)
                .count();
            if count > 0 {
                differing.push((leg, count));
            }
        }
    }
    assert!(
        differing.is_empty(),
        "pixels differ, per leg: {differing:?}"
    );
    teardown(f, &output);
}

/// The other way round: the view has jumped to the window's destination and
/// left its picture behind, past the i32 range or just off screen. Nothing of
/// it is drawn at the view, frost included, so the frame is the wallpaper
/// alone. With the view left on the picture, the same scene draws its frost.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_whose_picture_is_left_past_the_i32_range_is_drawn_as_one_left_nearby() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let Some((mut f, output)) = frosted_scene(temp.path()) else {
        return;
    };
    let wallpaper = frame(&mut f, &output);
    assert!(
        wallpaper.pixels.pixels().all(|p| p[3] == 255),
        "test setup bug: the wallpaper fills the frame"
    );
    map_ssd_window_painted(&mut f, 0.0, HALF_CLEAR);
    let window = StageWindow::Client(window_by_app_id(&mut f, "ssd").unwrap());
    let rest = f.state().stage.position_of(&window).unwrap();
    let under_rest = frost_under(&mut f, rest.to_f64());
    let mut left_behind = |leg: (f64, f64), view: (f64, f64)| {
        f.state()
            .map_window(window.clone(), moved(rest, leg), false);
        f.state().animate_element_move_from(&window, rest, None);
        park_view(&mut f, Point::from(view), 1.0);
        f.state().update_output_from_camera();
        assert_eq!(
            picture_of(&mut f, &window),
            rest.to_f64(),
            "test setup bug: the picture has not moved"
        );
        let left = frame(&mut f, &output);
        back_to_rest(&mut f, &window, rest);
        left
    };
    for leg in PAST_I32 {
        let watched = left_behind(leg, (0.0, 0.0));
        assert_eq!(
            frost_on_output(&watched),
            vec![under_rest],
            "headed {leg:?} away with the view on the picture: the frost is under it"
        );
        for (what, leg) in [
            ("just off screen", (leg.0 / 1e6, leg.1 / 1e6)),
            ("past the i32 range", leg),
        ] {
            let left = left_behind(leg, leg);
            assert_eq!(
                frost_on_output(&left),
                vec![],
                "left {what}, {leg:?} behind: no frost at the view"
            );
            assert_same_pixels(
                &wallpaper.pixels,
                &left.pixels,
                &format!("left {what}, {leg:?} behind"),
            );
        }
    }
    uninstall_with_blur(&mut f, &output);
}

/// A half-transparent window setting off toward a destination 1e12 or 1e17 px
/// away is drawn where it sets off from, frost included, as it was at rest.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_setting_off_far_past_the_i32_range_is_drawn_where_it_starts() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let Some((mut f, output)) = frosted_scene(temp.path()) else {
        return;
    };
    map_ssd_window_painted(&mut f, 0.0, HALF_CLEAR);
    let window = StageWindow::Client(window_by_app_id(&mut f, "ssd").unwrap());
    let rest = f.state().stage.position_of(&window).unwrap();
    let at_rest = frame(&mut f, &output);
    assert_eq!(
        at_rest.frost,
        vec![frost_under(&mut f, rest.to_f64())],
        "test setup bug: at rest the frost is under the window"
    );
    for distance in [1e12, 1e17] {
        for (x, y) in PAST_I32 {
            let leg = (x / 3e9 * distance, y / 3e9 * distance);
            f.state()
                .map_window(window.clone(), moved(rest, leg), false);
            f.state().animate_element_move_from(&window, rest, None);
            let setting_off = frame(&mut f, &output);
            assert_eq!(
                setting_off.frost, at_rest.frost,
                "setting off {leg:?}: the frost stays under the window"
            );
            assert_same_pixels(
                &at_rest.pixels,
                &setting_off.pixels,
                &format!("setting off {leg:?}"),
            );
            back_to_rest(&mut f, &window, rest);
        }
    }
    uninstall_with_blur(&mut f, &output);
}

const MAGNIFIED_SCALE: f64 = 2.0;
const MAGNIFIED_ZOOM: f64 = 8.0;

/// [`scene`] on an output at [`MAGNIFIED_SCALE`] that may zoom to
/// [`MAGNIFIED_ZOOM`], [`OUTPUT`] its logical size.
fn magnified_scene() -> Option<(Fixture, Output)> {
    let renderer = gl::surfaceless_renderer("far pixels, magnified")?;
    let mut f = Fixture::with_config(config(&format!("{TOML}\n[zoom]\nmax = 8\n")));
    f.skip_baseline_check();
    let physical = (OUTPUT.0 * 2, OUTPUT.1 * 2);
    let output = f.add_output_scaled(1, physical, MAGNIFIED_SCALE);
    gl::install(&mut f, renderer);
    wait_for_fonts();
    Some((f, output))
}

/// [`frame`]'s pixels on a [`magnified_scene`] output.
fn magnified_frame(f: &mut Fixture, output: &Output) -> RgbaImage {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let elements = crate::render::compose_frame(f.state(), backend.renderer(), output, Vec::new());
    let refs: Vec<&OutputRenderElements> = elements.iter().collect();
    let size = (i32::from(OUTPUT.0) * 2, i32::from(OUTPUT.1) * 2);
    let bytes = crate::render::render_elements_to_rgba(
        backend.renderer(),
        Size::<i32, Physical>::from(size),
        Scale::from(MAGNIFIED_SCALE),
        &refs,
    );
    f.state().backend = Some(backend);
    RgbaImage::from_raw(size.0 as u32, size.1 as u32, bytes.unwrap()).unwrap()
}

/// Magnified, the zoom multiplies a window's position only after it was
/// narrowed to an i32 at the output scale. A window sliding toward a
/// destination that fits that narrowing but not the zoom after it is drawn
/// where its picture is, pixel for pixel as the same picture headed somewhere
/// near.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_window_sliding_past_the_zoomed_i32_range_is_drawn_as_one_sliding_nearby() {
    let _gl = gl::lock();
    let Some((mut f, output)) = magnified_scene() else {
        return;
    };
    map_ssd_window(&mut f, 0.0);
    let window = StageWindow::Client(window_by_app_id(&mut f, "ssd").unwrap());
    let rest = f.state().stage.position_of(&window).unwrap();
    for (x, y) in PAST_I32 {
        let leg = (x / 6.0, y / 6.0);
        let distance = leg.0.abs().max(leg.1.abs());
        assert!(
            distance * MAGNIFIED_SCALE < REL_I32_BOUND
                && distance * MAGNIFIED_SCALE * MAGNIFIED_ZOOM > REL_I32_BOUND,
            "test setup bug: the destination fits an i32 only before the zoom"
        );
        f.state()
            .map_window(window.clone(), moved(rest, leg), false);
        f.state().animate_element_move_from(&window, rest, None);
        let tick = (3e9 / distance).round();
        f.state()
            .tick_window_animations_at(Duration::from_nanos(tick as u64), Instant::now());
        let picture = picture_of(&mut f, &window);
        assert_ne!(
            picture,
            rest.to_f64(),
            "test setup bug: the picture is into the slide"
        );
        // The window's top-left corner, its border, shadow and title bar.
        let view = Point::from((picture.x.round() - 20.0, picture.y.round() - 40.0));
        park_view(&mut f, view, MAGNIFIED_ZOOM);
        f.state().update_output_from_camera();
        let far = magnified_frame(&mut f, &output);

        f.state().map_window(
            window.clone(),
            moved(rest, (leg.0 / 1e7, leg.1 / 1e7)),
            false,
        );
        f.state().animate_element_move_from(&window, rest, None);
        assert_eq!(
            picture_of(&mut f, &window),
            picture,
            "test setup bug: the same picture"
        );
        let near = magnified_frame(&mut f, &output);
        assert!(
            drawn_pixels(&near) > 0,
            "test setup bug: the picture is on screen"
        );
        assert_same_pixels(&near, &far, &format!("sliding {leg:?} away"));
        back_to_rest(&mut f, &window, rest);
    }
    teardown(f, &output);
}

/// A screenshot leaves out stand-ins past the i32 range of the viewport, and
/// draws the same stand-in where it is on screen.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_screenshot_leaves_out_stand_ins_past_the_i32_range() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let Some((mut f, output)) = scene(0.0) else {
        return;
    };
    map_ssd_window(&mut f, 0.0);
    let alone = screenshot(&mut f, temp.path(), "alone.png", ScreenshotTarget::Viewport);
    let stand_ins: Vec<_> = PAST_I32
        .into_iter()
        .zip(1..)
        .map(|(leg, id)| {
            f.state().insert_suspended_for_test(
                id,
                moved(at(0.0, 100.0, 120.0), leg),
                Size::from((220, 160)),
                "away",
                "Away",
            )
        })
        .collect();
    let with_far = screenshot(&mut f, temp.path(), "far.png", ScreenshotTarget::Viewport);
    assert!(
        drawn_pixels(&alone) > 0,
        "test setup bug: the window is captured"
    );
    assert_same_pixels(&alone, &with_far, "viewport screenshot");

    let on_screen = f.state().insert_suspended_for_test(
        5,
        at(0.0, 100.0, 120.0),
        Size::from((220, 160)),
        "away",
        "Away",
    );
    let with_near = screenshot(&mut f, temp.path(), "near.png", ScreenshotTarget::Viewport);
    let changed = alone
        .pixels()
        .zip(with_near.pixels())
        .filter(|(a, n)| a != n)
        .count();
    // Its 220x160 body, less what the window drawn over it hides.
    assert!(
        changed > 220 * 160 / 2,
        "the stand-in on screen is captured: {changed} pixels changed"
    );
    f.state().dismiss_suspended(on_screen);
    for sid in stand_ins {
        f.state().dismiss_suspended(sid);
    }
    teardown(f, &output);
}
