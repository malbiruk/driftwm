//! The line along a canvas's border and the void beyond it, drawn by a real
//! GL context through `compose_frame`.
//!
//! `#[ignore]`d like the other GL scenarios; each takes [`gl::lock`] first.

use std::path::{Path, PathBuf};

use image::{Rgba, RgbaImage};
use smithay::backend::renderer::Color32F;
use smithay::backend::renderer::element::{Element, Id};
use smithay::output::Output;
use smithay::utils::{Physical, Point, Scale, Size, Transform};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use driftwm::canvas::CanvasBounds;
use driftwm::config::CanvasSize;

use crate::render::OutputRenderElements;

use super::blur_pixels::{install_with_blur, uninstall_with_blur};
use super::client::{ClientId, LayerConfigureProps};
use super::real::TempDir;
use super::render_pixels::solid_bgra;
use super::{Fixture, config, gl, map_window_shm, park_view, tick_until_settled, window_by_app_id};

/// Nothing behind the canvas, so a pixel the void and the line leave alone
/// reads clear.
const TOML: &str = "[background]\n\
    type = \"none\"\n\
    \n\
    [decorations]\n\
    shadow = false\n\
    \n\
    [zoom]\n\
    max = 2\n";

const CORNER_CANVAS: &str = "[canvas]\nsize = [400, 300]\n";

/// The default line, opaque gray, over the void and over nothing.
const LINE_OVER_VOID: [u8; 4] = [0x77, 0x76, 0x7B, 255];
const LINE_OVER_CLEAR: [u8; 4] = [0x77, 0x76, 0x7B, 255];

/// A half-white line, which a corner drawn twice would blend lighter.
const HALF_LINE: &str = "\n[canvas.outline]\ncolor = \"#ffffff\"\nopacity = 0.5\n";
const HALF_LINE_OVER_VOID: [u8; 4] = [128, 128, 128, 255];
const HALF_LINE_OVER_CLEAR: [u8; 4] = [128, 128, 128, 128];
const VOID: [u8; 4] = [0, 0, 0, 255];
const CLEAR: [u8; 4] = [0, 0, 0, 0];
const WINDOW_RGBA: [u8; 4] = [255, 0, 0, 255];

/// A fixture with a renderer and one output of `physical` px at `scale`.
/// `None` when this machine has no EGL.
fn scene(toml: &str, physical: (u16, u16), scale: f64) -> Option<(Fixture, Output)> {
    let renderer = gl::surfaceless_renderer("canvas edge")?;
    let mut f = Fixture::with_config(config(toml));
    f.skip_baseline_check();
    let output = f.add_output_scaled(1, physical, scale);
    gl::install(&mut f, renderer);
    Some((f, output))
}

fn teardown(mut f: Fixture, output: &Output) {
    f.state().render.remove_output(&output.name());
    gl::uninstall(&mut f);
}

fn view(f: &mut Fixture, camera: (f64, f64), zoom: f64) {
    park_view(f, Point::from(camera), zoom);
    f.state().update_output_from_camera();
}

/// The camera that puts the canvas point `at` on the centre of an output
/// `logical` px wide and high.
fn centred_on(at: (f64, f64), logical: (f64, f64), zoom: f64) -> (f64, f64) {
    (at.0 - logical.0 / 2.0 / zoom, at.1 - logical.1 / 2.0 / zoom)
}

fn compose(f: &mut Fixture, output: &Output) -> Vec<OutputRenderElements> {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let elements = crate::render::compose_frame(f.state(), backend.renderer(), output, Vec::new());
    f.state().backend = Some(backend);
    elements
}

fn frame(f: &mut Fixture, output: &Output) -> RgbaImage {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let size = output
        .current_transform()
        .transform_size(output.current_mode().unwrap().size);
    let scale = output.current_scale().fractional_scale();
    let bytes = {
        let renderer = backend.renderer();
        let elements = crate::render::compose_frame(f.state(), renderer, output, Vec::new());
        let refs: Vec<&OutputRenderElements> = elements.iter().collect();
        crate::render::render_elements_to_rgba(
            renderer,
            Size::<i32, Physical>::from((size.w, size.h)),
            Scale::from(scale),
            &refs,
        )
    };
    f.state().backend = Some(backend);
    RgbaImage::from_raw(size.w as u32, size.h as u32, bytes.unwrap()).unwrap()
}

/// The ids of a frame's line elements and of its void elements, in order.
fn edge_ids(f: &mut Fixture, output: &Output) -> (Vec<Id>, Vec<Id>) {
    let (mut line, mut void) = (Vec::new(), Vec::new());
    for element in compose(f, output) {
        if let OutputRenderElements::Solid(solid) = element {
            if solid.color() == Color32F::BLACK {
                void.push(solid.id().clone());
            } else {
                line.push(solid.id().clone());
            }
        }
    }
    (line, void)
}

fn solid_count(elements: &[OutputRenderElements]) -> usize {
    elements
        .iter()
        .filter(|e| matches!(e, OutputRenderElements::Solid(_)))
        .count()
}

/// What a pixel shows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Px {
    Void,
    Line,
    Clear,
    Window,
    Other(Rgba<u8>),
}

fn near(p: Rgba<u8>, want: [u8; 4]) -> bool {
    p.0.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1)
}

fn classify(p: Rgba<u8>, line: [u8; 4]) -> Px {
    if p.0 == VOID {
        Px::Void
    } else if p.0 == CLEAR {
        Px::Clear
    } else if near(p, line) {
        Px::Line
    } else if p.0 == WINDOW_RGBA {
        Px::Window
    } else {
        Px::Other(p)
    }
}

/// Runs of one kind of pixel along `points`, with their lengths.
fn runs(
    img: &RgbaImage,
    points: impl Iterator<Item = (u32, u32)>,
    line: [u8; 4],
) -> Vec<(Px, usize)> {
    let mut runs: Vec<(Px, usize)> = Vec::new();
    for (x, y) in points {
        let px = classify(*img.get_pixel(x, y), line);
        match runs.last_mut() {
            Some((kind, n)) if *kind == px => *n += 1,
            _ => runs.push((px, 1)),
        }
    }
    runs
}

fn row(img: &RgbaImage, y: u32, line: [u8; 4]) -> Vec<(Px, usize)> {
    runs(img, (0..img.width()).map(|x| (x, y)), line)
}

fn column(img: &RgbaImage, x: u32, line: [u8; 4]) -> Vec<(Px, usize)> {
    runs(img, (0..img.height()).map(|y| (x, y)), line)
}

/// The line's width in device px at the default thickness of 1.
fn line_px(scale: f64) -> usize {
    scale.round().max(1.0) as usize
}

/// From the void into the canvas, and out again if the far edge shows: the
/// line between them, `t` px wide, and nothing else.
fn assert_void_line_canvas(scan: &[(Px, usize)], t: usize, what: &str) {
    let kinds: Vec<Px> = scan.iter().map(|r| r.0).collect();
    assert!(
        kinds == [Px::Void, Px::Line, Px::Clear]
            || kinds == [Px::Void, Px::Line, Px::Clear, Px::Line, Px::Void],
        "{what}: {scan:?}"
    );
    assert_eq!(scan[1].1, t, "{what}: the near line, {scan:?}");
    if kinds.len() == 5 {
        assert_eq!(scan[3].1, t, "{what}: the far line, {scan:?}");
    }
}

/// With the canvas's top-left corner at the output's centre: the void is
/// black, a half-white line blends over it, its corner once, and the canvas
/// is left as it was.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_line_lies_between_the_void_and_the_canvas_at_every_zoom_and_scale() {
    let _gl = gl::lock();
    for scale in [1.0, 1.5, 2.0] {
        let toml = format!("{TOML}{CORNER_CANVAS}{HALF_LINE}");
        let Some((mut f, output)) = scene(&toml, (800, 600), scale) else {
            return;
        };
        let t = line_px(scale);
        for zoom in [0.5, 1.0, 1.5] {
            let what = format!("scale {scale}, zoom {zoom}");
            let logical = (800.0 / scale, 600.0 / scale);
            view(&mut f, centred_on((-200.0, -150.0), logical, zoom), zoom);
            let img = frame(&mut f, &output);

            // The canvas reaches at least 150 device px right of and below
            // the centre.
            let across = row(&img, 320, HALF_LINE_OVER_VOID);
            assert_void_line_canvas(&across, t, &format!("{what}, row 320"));
            let down = column(&img, 420, HALF_LINE_OVER_VOID);
            assert_void_line_canvas(&down, t, &format!("{what}, column 420"));

            let left = (across[0].1 + t) as u32;
            let top = (down[0].1 + t) as u32;
            for x in left - t as u32..left {
                for y in top - t as u32..top {
                    assert_eq!(
                        classify(*img.get_pixel(x, y), HALF_LINE_OVER_VOID),
                        Px::Line,
                        "{what}: the corner at ({x}, {y}) is blended once"
                    );
                }
            }
        }
        teardown(f, &output);
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn without_the_void_the_line_blends_over_the_background_and_its_corner_once() {
    let _gl = gl::lock();
    let toml = format!("{TOML}{CORNER_CANVAS}void = false\n{HALF_LINE}");
    let Some((mut f, output)) = scene(&toml, (800, 600), 1.0) else {
        return;
    };
    view(&mut f, (-600.0, -450.0), 1.0);

    let (line, void) = edge_ids(&mut f, &output);
    assert_eq!((line.len(), void.len()), (2, 0), "the line and no void");
    let img = frame(&mut f, &output);
    let line = Px::Line;
    let clear = Px::Clear;
    assert_eq!(
        row(&img, 320, HALF_LINE_OVER_CLEAR),
        [(clear, 399), (line, 1), (clear, 400)]
    );
    assert_eq!(
        column(&img, 420, HALF_LINE_OVER_CLEAR),
        [(clear, 299), (line, 1), (clear, 300)]
    );
    assert_eq!(
        classify(*img.get_pixel(399, 299), HALF_LINE_OVER_CLEAR),
        line,
        "the corner is blended once"
    );

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn at_thickness_zero_the_void_meets_the_canvas() {
    let _gl = gl::lock();
    let toml = format!("{TOML}{CORNER_CANVAS}\n[canvas.outline]\nthickness = 0\n");
    let Some((mut f, output)) = scene(&toml, (800, 600), 1.0) else {
        return;
    };
    view(&mut f, (-600.0, -450.0), 1.0);

    let (line, void) = edge_ids(&mut f, &output);
    assert_eq!((line.len(), void.len()), (0, 2), "the void and no line");
    let img = frame(&mut f, &output);
    assert_eq!(
        row(&img, 320, LINE_OVER_VOID),
        [(Px::Void, 400), (Px::Clear, 400)]
    );
    assert_eq!(
        column(&img, 420, LINE_OVER_VOID),
        [(Px::Void, 300), (Px::Clear, 300)]
    );

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn at_opacity_zero_the_line_emits_no_elements() {
    let _gl = gl::lock();
    let toml = format!("{TOML}{CORNER_CANVAS}\n[canvas.outline]\nopacity = 0\n");
    let Some((mut f, output)) = scene(&toml, (800, 600), 1.0) else {
        return;
    };
    view(&mut f, (-600.0, -450.0), 1.0);

    let (line, void) = edge_ids(&mut f, &output);
    assert_eq!((line.len(), void.len()), (0, 2), "the void and no line");

    teardown(f, &output);
}

/// A window exactly the canvas's size, placed on it by hand: from its middle
/// outward every way, the window gives way to the line and the line to the
/// void, with no background between.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_flush_with_the_canvas_edge_meets_the_line_with_no_gap() {
    let _gl = gl::lock();
    for scale in [1.0, 2.0] {
        let physical = ((800.0 * scale) as u16, (600.0 * scale) as u16);
        let toml = format!("{TOML}[canvas]\nsize = [300, 200]\n");
        let Some((mut f, output)) = scene(&toml, physical, scale) else {
            return;
        };
        let client = f.add_client();
        let texels = ((300.0 * scale) as i32, (200.0 * scale) as i32);
        let red = solid_bgra(texels.0, texels.1, [0, 0, 255, 255], false);
        map_window_shm(&mut f, client, "flush", (300, 200), texels, &red);
        let window = window_by_app_id(&mut f, "flush").unwrap();
        f.state().map_window(window, (-150, -100), false);
        tick_until_settled(&mut f);

        let t = line_px(scale);
        let (w, h) = (u32::from(physical.0), u32::from(physical.1));
        let (cx, cy) = (w / 2, h / 2);
        for zoom in [0.5, 1.0, 1.5] {
            view(&mut f, centred_on((0.0, 0.0), (800.0, 600.0), zoom), zoom);
            let img = frame(&mut f, &output);
            for (side, scan) in [
                (
                    "left",
                    runs(&img, (0..=cx).rev().map(|x| (x, cy)), LINE_OVER_VOID),
                ),
                (
                    "right",
                    runs(&img, (cx..w).map(|x| (x, cy)), LINE_OVER_VOID),
                ),
                (
                    "top",
                    runs(&img, (0..=cy).rev().map(|y| (cx, y)), LINE_OVER_VOID),
                ),
                (
                    "bottom",
                    runs(&img, (cy..h).map(|y| (cx, y)), LINE_OVER_VOID),
                ),
            ] {
                let kinds: Vec<Px> = scan.iter().map(|r| r.0).collect();
                assert_eq!(
                    kinds,
                    [Px::Window, Px::Line, Px::Void],
                    "scale {scale}, zoom {zoom}, {side}: {scan:?}"
                );
                assert_eq!(
                    scan[1].1, t,
                    "scale {scale}, zoom {zoom}, {side}: the line, {scan:?}"
                );
            }
        }
        teardown(f, &output);
    }
}

/// At the right edge of a canvas of 9e15 the frame is the one a canvas with
/// its right edge near the origin makes, the line on the column the edge
/// lands on.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn at_the_edge_of_a_canvas_of_9e15_the_edge_is_drawn_where_it_lands() {
    let _gl = gl::lock();
    let mut frames = Vec::new();
    for (size, camera) in [
        ("[9e15, 9e15]", (4.5e15 - 400.0, -300.0)),
        ("[400, 3000]", (200.0 - 400.0, -300.0)),
    ] {
        let toml = format!("{TOML}[canvas]\nsize = {size}\n");
        let Some((mut f, output)) = scene(&toml, (800, 600), 1.0) else {
            return;
        };
        view(&mut f, camera, 1.0);
        frames.push(frame(&mut f, &output));
        teardown(f, &output);
    }
    let (far, near) = (&frames[0], &frames[1]);
    assert_eq!(
        row(far, 300, LINE_OVER_VOID),
        [(Px::Clear, 400), (Px::Line, 1), (Px::Void, 399)]
    );
    assert!(far == near, "the far frame is the near one");
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_canvas_wholly_off_the_output_draws_nothing_from_inside_and_all_void_from_outside() {
    let _gl = gl::lock();
    let toml = format!("{TOML}[canvas]\nsize = [1000, 1000]\n");
    let Some((mut f, output)) = scene(&toml, (800, 600), 1.0) else {
        return;
    };

    view(&mut f, (-400.0, -300.0), 1.0);
    assert_eq!(solid_count(&compose(&mut f, &output)), 0, "inside");
    let img = frame(&mut f, &output);
    assert!(img.pixels().all(|p| p.0 == CLEAR), "inside: nothing drawn");

    view(&mut f, (2000.0, 0.0), 1.0);
    let (line, _) = edge_ids(&mut f, &output);
    assert!(line.is_empty(), "outside: no line");
    let img = frame(&mut f, &output);
    assert!(img.pixels().all(|p| p.0 == VOID), "outside: all void");

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_fullscreen_window_that_conceals_the_canvas_has_no_line_or_void_under_it() {
    let _gl = gl::lock();
    // Small enough that the void shows from any view.
    let toml = format!("{TOML}[canvas]\nsize = [100, 100]\n");
    let Some((mut f, output)) = scene(&toml, (800, 600), 1.0) else {
        return;
    };
    assert!(
        solid_count(&compose(&mut f, &output)) > 0,
        "test setup: the void shows before the fullscreen"
    );

    let client = f.add_client();
    let opaque = solid_bgra(800, 600, [0x60, 0x60, 0x60, 0xff], false);
    let window = map_window_shm(&mut f, client, "fs", (800, 600), (800, 600), &opaque);
    f.client(client).window(&window).set_fullscreen(None);
    f.double_roundtrip(client);
    // A fullscreen window that paints nothing conceals no canvas, so it paints
    // again at its fullscreen size.
    let w = f.client(client).window(&window);
    w.set_size(800, 600);
    w.attach_shm_buffer((800, 600), &opaque);
    w.ack_last_and_commit();
    f.double_roundtrip(client);
    tick_until_settled(&mut f);
    assert!(
        f.state().fullscreen_conceals_canvas(&output),
        "test setup: the canvas is concealed"
    );

    assert_eq!(solid_count(&compose(&mut f, &output)), 0);

    teardown(f, &output);
}

/// Through a fullscreen window drawn at half opacity the canvas shows: the void
/// under it is opaque, the canvas inside the line is not.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_translucent_fullscreen_window_has_the_line_and_the_void_under_it() {
    let _gl = gl::lock();
    let toml = format!(
        "{TOML}[canvas]\nsize = [100, 100]\n\n[[window_rules]]\napp_id = \"fs\"\nopacity = 0.5\n"
    );
    let Some((mut f, output)) = scene(&toml, (800, 600), 1.0) else {
        return;
    };
    view(&mut f, (-400.0, -300.0), 1.0);

    let client = f.add_client();
    let grey = solid_bgra(800, 600, [0x60, 0x60, 0x60, 0xff], false);
    let window = map_window_shm(&mut f, client, "fs", (800, 600), (800, 600), &grey);
    f.client(client).window(&window).set_fullscreen(None);
    f.double_roundtrip(client);
    let w = f.client(client).window(&window);
    w.set_size(800, 600);
    w.attach_shm_buffer((800, 600), &grey);
    w.ack_last_and_commit();
    f.double_roundtrip(client);
    tick_until_settled(&mut f);
    assert!(
        f.state().is_output_visually_fullscreen(&output)
            && !f.state().fullscreen_conceals_canvas(&output),
        "test setup: fullscreen, and the canvas shows through"
    );

    let (line, void) = edge_ids(&mut f, &output);
    assert!(!line.is_empty() && !void.is_empty(), "both are drawn");
    let img = frame(&mut f, &output);
    let (x, y) = {
        let os = crate::state::output_state(&output);
        ((-os.camera.x) as u32, (-os.camera.y) as u32)
    };
    assert_eq!(img.get_pixel(5, 5).0[3], 255, "the void under the window");
    assert!(
        img.get_pixel(x, y).0[3] < 255,
        "the canvas under the window"
    );

    teardown(f, &output);
}

/// The canvas's top-left corner at the centre of an 800x600 output turned 90
/// degrees, 600x800: the void, the line and the canvas lie by the turned size,
/// the void below the canvas reaching the bottom row.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn on_a_turned_output_the_line_and_the_void_lie_by_its_turned_size() {
    let _gl = gl::lock();
    let Some((mut f, output)) = scene(&format!("{TOML}{CORNER_CANVAS}"), (800, 600), 1.0) else {
        return;
    };
    output.change_current_state(None, Some(Transform::_90), None, None);
    view(
        &mut f,
        centred_on((-200.0, -150.0), (600.0, 800.0), 1.0),
        1.0,
    );

    let img = frame(&mut f, &output);

    assert_eq!(
        row(&img, 420, LINE_OVER_VOID),
        [(Px::Void, 299), (Px::Line, 1), (Px::Clear, 300)]
    );
    assert_eq!(
        column(&img, 320, LINE_OVER_VOID),
        [
            (Px::Void, 399),
            (Px::Line, 1),
            (Px::Clear, 300),
            (Px::Line, 1),
            (Px::Void, 99)
        ]
    );
    teardown(f, &output);
}

/// A layer surface on `layer`, `size` px anchored top-left plus `anchor`, filled
/// with `bgra`.
fn map_filled_layer(
    f: &mut Fixture,
    id: ClientId,
    layer: zwlr_layer_shell_v1::Layer,
    size: (u32, u32),
    anchor: zwlr_layer_surface_v1::Anchor,
    bgra: [u8; 4],
) {
    let texels = (size.0 as i32, size.1 as i32);
    let pixels = solid_bgra(texels.0, texels.1, bgra, false);
    let created = f.client(id).create_layer(None, layer, "filled");
    let surface = created.surface.clone();
    created.set_configure_props(LayerConfigureProps {
        size: Some(size),
        anchor: Some(anchor),
        exclusive_zone: Some(0),
        ..Default::default()
    });
    created.commit();
    f.roundtrip(id);
    let l = f.client(id).layer(&surface);
    l.set_size(size.0 as u16, size.1 as u16);
    l.attach_shm_buffer(texels, &pixels);
    l.ack_last_and_commit();
    f.double_roundtrip(id);
}

/// The canvas's top-left corner at (400, 300): a green bottom-layer surface over
/// the top-left of the output draws over the void and both lines; a blue
/// background-layer surface at the top right is hidden under the void and shows
/// inside the canvas.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_bottom_layer_draws_over_the_void_and_the_line_and_a_background_layer_under_them() {
    use zwlr_layer_surface_v1::Anchor;
    let _gl = gl::lock();
    let Some((mut f, output)) = scene(&format!("{TOML}{CORNER_CANVAS}"), (800, 600), 1.0) else {
        return;
    };
    view(&mut f, (-600.0, -450.0), 1.0);
    let client = f.add_client();
    let (green, blue) = ([0, 255, 0, 255], [0, 0, 255, 255]);
    map_filled_layer(
        &mut f,
        client,
        zwlr_layer_shell_v1::Layer::Bottom,
        (450, 320),
        Anchor::Top | Anchor::Left,
        [0, 255, 0, 255],
    );
    map_filled_layer(
        &mut f,
        client,
        zwlr_layer_shell_v1::Layer::Background,
        (300, 400),
        Anchor::Top | Anchor::Right,
        [255, 0, 0, 255],
    );

    let img = frame(&mut f, &output);

    assert_eq!(img.get_pixel(100, 100).0, green, "over the void");
    assert_eq!(img.get_pixel(420, 299).0, green, "over the top line");
    assert_eq!(img.get_pixel(399, 310).0, green, "over the left line");
    assert_eq!(img.get_pixel(650, 100).0, VOID, "under the void");
    assert_eq!(img.get_pixel(650, 299).0, LINE_OVER_VOID, "under the line");
    assert_eq!(img.get_pixel(650, 350).0, blue, "inside the canvas");
    teardown(f, &output);
}

/// A still rect keeps its ids however the camera moves, so smithay damages
/// only what moved. A rect that changes, by any route, gets new ones, and so
/// does a reload that changes only the line's colour.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_ids_stay_with_a_still_rect_and_change_with_the_rect_or_a_reload() {
    let _gl = gl::lock();
    let toml = format!("{TOML}{CORNER_CANVAS}");
    let Some((mut f, output)) = scene(&toml, (800, 600), 1.0) else {
        return;
    };
    let disjoint = |a: &(Vec<Id>, Vec<Id>), b: &(Vec<Id>, Vec<Id>)| {
        let b: Vec<&Id> = b.0.iter().chain(&b.1).collect();
        a.0.iter().chain(&a.1).all(|id| !b.contains(&id))
    };

    view(&mut f, (-600.0, -450.0), 1.0);
    let first = edge_ids(&mut f, &output);
    assert_eq!((first.0.len(), first.1.len()), (2, 2), "test setup");
    view(&mut f, (-613.0, -457.5), 1.0);
    assert_eq!(edge_ids(&mut f, &output), first, "a panned camera");
    view(&mut f, (-613.0, -457.5), 1.25);
    assert_eq!(edge_ids(&mut f, &output), first, "a zoomed camera");

    f.state().config.canvas_size = CanvasSize::Fixed(CanvasBounds::fixed(402.0, 300.0));
    let moved = edge_ids(&mut f, &output);
    assert!(
        disjoint(&moved, &first),
        "the rect moved: {moved:?} {first:?}"
    );

    f.state()
        .reload_config_from_contents(&format!("{TOML}[canvas]\nsize = [500, 300]\n"));
    let reloaded = edge_ids(&mut f, &output);
    assert!(disjoint(&reloaded, &moved), "a reload that moved the rect");

    f.state().reload_config_from_contents(&format!(
        "{TOML}[canvas]\nsize = [500, 300]\n\n[canvas.outline]\ncolor = \"#ff0000\"\n"
    ));
    let recoloured = edge_ids(&mut f, &output);
    assert!(
        disjoint(&recoloured, &reloaded),
        "a reload that recoloured the line"
    );

    teardown(f, &output);
}

/// Front to back: the canvas line, other monitors' outlines, the void, the
/// background. The line red, the outline green, the background white.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_line_draws_over_monitor_outlines_which_draw_over_the_void_over_the_background() {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("canvas edge order") else {
        return;
    };
    let temp = TempDir::new();
    let white = white_shader(&temp);
    let mut f = Fixture::with_config(config(&format!(
        "[background]\ntype = \"shader\"\npath = \"{}\"\n\n\
         [canvas]\nsize = [400, 300]\n\n\
         [canvas.outline]\ncolor = \"#ff0000\"\nopacity = 1.0\n\n\
         [output.outline]\ncolor = \"#00ff00\"\nopacity = 1.0\n",
        white.display()
    )));
    f.skip_baseline_check();
    let output = f.add_output(1, (800, 600));
    let other = f.add_output(2, (800, 600));
    gl::install(&mut f, renderer);
    // On this output the canvas's top-left corner is at (400, 300) and its
    // top line on row 299; the other output's view is outlined from about
    // (-100, 50), its right edge near column 700.
    for (on, camera) in [(&output, (-600.0, -450.0)), (&other, (-700.0, -400.0))] {
        let mut os = crate::state::output_state(on);
        os.camera = Point::from(camera);
        os.camera_target = None;
        os.zoom = 1.0;
        os.zoom_target = None;
    }

    let img = frame(&mut f, &output);
    assert_eq!(
        img.get_pixel(100, 100).0,
        VOID,
        "the void covers the background"
    );
    assert_eq!(
        img.get_pixel(600, 450).0,
        [255, 255, 255, 255],
        "test setup: the background shows inside the canvas"
    );
    let green = [0, 255, 0, 255];
    assert_eq!(
        img.get_pixel(100, 50).0,
        green,
        "the outline draws over the void"
    );
    let outline_column = (450..800)
        .find(|&x| img.get_pixel(x, 200).0 == green)
        .expect("test setup: the outline's right edge crosses row 200");
    assert_eq!(
        img.get_pixel(outline_column, 299).0,
        [255, 0, 0, 255],
        "the line draws over the outline where they cross"
    );

    f.state().render.remove_output(&other.name());
    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn with_no_size_configured_a_frame_has_no_line_and_no_void() {
    let _gl = gl::lock();
    for toml in [
        "",
        "[canvas]\nvoid = true\n\n[canvas.outline]\nthickness = 4\nopacity = 1.0\n",
    ] {
        let Some((mut f, output)) = scene(toml, (800, 600), 1.0) else {
            return;
        };
        assert_eq!(solid_count(&compose(&mut f, &output)), 0, "{toml:?}");
        teardown(f, &output);
    }
}

/// Frost over a white canvas, with the frosted window's rule.
fn frost_toml(white: &Path, size: &str) -> String {
    format!(
        "[background]\n\
         type = \"shader\"\n\
         path = \"{}\"\n\
         \n\
         [effects]\n\
         blur_radius = 5\n\
         blur_strength = 1.5\n\
         animate_blur_fps = 0\n\
         \n\
         [decorations]\n\
         border_width = 0\n\
         corner_radius = 0\n\
         shadow = false\n\
         \n\
         [canvas]\n\
         size = {size}\n\
         \n\
         [[window_rules]]\n\
         app_id = \"frosted\"\n\
         blur = true\n",
        white.display()
    )
}

/// A white background shader in `dir`.
fn white_shader(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("white.glsl");
    std::fs::write(
        &path,
        "precision highp float;\n\
         varying vec2 v_coords;\n\
         void main() {\n\
         \x20   gl_FragColor = vec4(1.0);\n\
         }\n",
    )
    .unwrap();
    path
}

/// A frosted window spanning canvas x 0 to 300, from device column 250 to
/// 550, under a canvas `size` whose right edge crosses it.
fn frost_scene(white: &Path, size: &str) -> Option<(Fixture, Output)> {
    let renderer = gl::surfaceless_renderer("canvas edge frost")?;
    let mut f = Fixture::with_config(config(&frost_toml(white, size)));
    f.skip_baseline_check();
    let output = f.add_output(1, (800, 600));
    install_with_blur(&mut f, renderer);
    let client = f.add_client();
    let ghost = solid_bgra(300, 200, [0, 0, 0, 1], false);
    map_window_shm(&mut f, client, "frosted", (300, 200), (300, 200), &ghost);
    let window = window_by_app_id(&mut f, "frosted").unwrap();
    f.state().map_window(window, (0, -100), false);
    tick_until_settled(&mut f);
    view(&mut f, (-250.0, -300.0), 1.0);
    Some((f, output))
}

/// The rect moving under a still camera refreshes the frost behind a window
/// near the border: by a reload, and by the rect changing on its own, as a
/// rect drawn from the windows will.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_frost_near_the_border_follows_the_rect_under_a_still_camera() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let white = white_shader(&temp);
    let Some((mut wide_scene, wide_output)) = frost_scene(&white, "[400, 2000]") else {
        return;
    };
    let wide = frame(&mut wide_scene, &wide_output);
    uninstall_with_blur(&mut wide_scene, &wide_output);

    let red = |img: &RgbaImage, x: u32| i32::from(img.get_pixel(x, 300)[0]);
    // The edge is at device column 450. Just inside it the frost darkens with
    // the void it blurs in; well inside it sees only the white canvas.
    assert!(
        red(&wide, 440) + 30 < red(&wide, 260),
        "the frost blurs in the void, got {} beside the edge and {} inside",
        red(&wide, 440),
        red(&wide, 260)
    );

    let Some((mut f, output)) = frost_scene(&white, "[300, 2000]") else {
        return;
    };
    let narrow = frame(&mut f, &output);
    assert_ne!(
        narrow.get_pixel(425, 300),
        wide.get_pixel(425, 300),
        "test setup: the two edges frost column 425 differently"
    );

    f.state().config.canvas_size = CanvasSize::Fixed(CanvasBounds::fixed(400.0, 2000.0));
    assert!(
        frame(&mut f, &output) == wide,
        "the rect changed on its own"
    );

    f.state()
        .reload_config_from_contents(&frost_toml(&white, "[300, 2000]"));
    assert!(
        frame(&mut f, &output) == narrow,
        "a reload changed the rect"
    );

    uninstall_with_blur(&mut f, &output);
}

const WINDOWS: &str = "[canvas]\nsize = \"windows\"\n";

/// A red window `size` on its own client, its content top-left at `at`.
fn red_window_at(f: &mut Fixture, app_id: &str, size: (u16, u16), at: (i32, i32)) {
    let client = f.add_client();
    let texels = (i32::from(size.0), i32::from(size.1));
    let red = solid_bgra(texels.0, texels.1, [0, 0, 255, 255], false);
    map_window_shm(f, client, app_id, size, texels, &red);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state().map_window(window, at, false);
    tick_until_settled(f);
}

/// A window wider than the monitor and shorter: the line runs `[snap] gap`
/// left of its left edge, and below it the box reaches the monitor's height,
/// the void beyond.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn under_the_windows_box_the_line_sits_the_gap_beyond_a_window_and_the_void_lies_past_the_minimum()
{
    let _gl = gl::lock();
    let Some((mut f, output)) = scene(&format!("{TOML}{WINDOWS}"), (800, 600), 1.0) else {
        return;
    };
    red_window_at(&mut f, "wide", (1000, 200), (-500, -100));
    // The window starts on column 400, the box 12 columns before it on 388, the
    // line just outside on 387; the box's bottom (y 300) is on row 450.
    view(&mut f, (-900.0, -150.0), 1.0);

    let img = frame(&mut f, &output);

    let leftward = runs(&img, (0..=450).rev().map(|x| (x, 150)), LINE_OVER_VOID);
    assert_eq!(
        leftward,
        [
            (Px::Window, 51),
            (Px::Clear, 12),
            (Px::Line, 1),
            (Px::Void, 387)
        ],
        "from the window leftward"
    );
    let downward = runs(&img, (300..600).map(|y| (600, y)), LINE_OVER_VOID);
    assert_eq!(
        downward,
        [(Px::Clear, 150), (Px::Line, 1), (Px::Void, 149)],
        "from below the window downward"
    );
    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn under_the_windows_box_the_ids_stay_with_the_camera_and_change_with_the_box() {
    let _gl = gl::lock();
    let Some((mut f, output)) = scene(&format!("{TOML}{WINDOWS}"), (800, 600), 1.0) else {
        return;
    };
    red_window_at(&mut f, "w", (400, 300), (-200, -150));
    let w = window_by_app_id(&mut f, "w").unwrap();
    view(&mut f, (-600.0, -450.0), 1.0);
    let first = edge_ids(&mut f, &output);
    assert!(!first.1.is_empty(), "test setup: the void shows");
    view(&mut f, (-613.0, -457.5), 1.0);
    assert_eq!(edge_ids(&mut f, &output), first, "a panned camera");

    let mut last = first;
    for x in [-190, -170, -150] {
        f.state().map_window(w.clone(), (x, -150), false);
        let moved = edge_ids(&mut f, &output);
        let ids: Vec<&Id> = moved.0.iter().chain(&moved.1).collect();
        assert!(
            last.0.iter().chain(&last.1).all(|id| !ids.contains(&id)),
            "the box moved to {x}"
        );
        last = moved;
    }
    teardown(f, &output);
}

/// A frosted window and, far off the view, a plain one. With the plain one on
/// the right the box's left edge runs the gap past the frosted window's left;
/// with it on the left, past its right. `msg move` taking it across must leave
/// the frost as a scene that started that way draws it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_frost_beside_the_windows_box_follows_it_when_a_window_far_off_moves() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let white = white_shader(&temp);
    let scene_with_far_at = |x: i32| -> Option<(Fixture, Output)> {
        let (mut f, output) = frost_scene(&white, "\"windows\"")?;
        let client = f.add_client();
        super::map_window(&mut f, client, "far", (300, 200));
        let far = window_by_app_id(&mut f, "far").unwrap();
        f.state().map_window(far, (x, -100), false);
        tick_until_settled(&mut f);
        view(&mut f, (-250.0, -300.0), 1.0);
        Some((f, output))
    };
    let Some((mut left, left_output)) = scene_with_far_at(-3000) else {
        return;
    };
    let far_left = frame(&mut left, &left_output);
    uninstall_with_blur(&mut left, &left_output);

    let Some((mut f, output)) = scene_with_far_at(3000) else {
        return;
    };
    let far_right = frame(&mut f, &output);
    assert_ne!(
        far_right.get_pixel(545, 300),
        far_left.get_pixel(545, 300),
        "test setup: the void beside the window frosts its edge"
    );

    let far = window_by_app_id(&mut f, "far").unwrap();
    let id = f.state().stage.id_of(&far).unwrap().0;
    crate::ipc::dispatch(
        crate::ipc::protocol::Request::Move {
            window: Some(crate::ipc::protocol::WindowSelector::Id(id)),
            to: Some((-2850, 0)),
        },
        f.state(),
    )
    .unwrap();
    assert!(
        frame(&mut f, &output) == far_left,
        "the box moved under a still camera"
    );

    uninstall_with_blur(&mut f, &output);
}

/// Two frosted windows, canvas x 0 to 300 and 400 to 800, y -300 to 300, the
/// view's top-left at canvas (`left`, -300). The gap between them is wider
/// than the blur's pad and their padded rects cover more of the output than
/// the shared backdrop is claimed at. `size` is the canvas's.
fn shared_frost_scene(white: &Path, size: &str, left: f64) -> Option<(Fixture, Output)> {
    let renderer = gl::surfaceless_renderer("canvas edge shared frost")?;
    let toml = format!(
        "{}\n[[window_rules]]\napp_id = \"frosted2\"\nblur = true\n",
        frost_toml(white, size)
    );
    let mut f = Fixture::with_config(config(&toml));
    f.skip_baseline_check();
    let output = f.add_output(1, (800, 600));
    install_with_blur(&mut f, renderer);
    for (app_id, width, x) in [("frosted", 300u16, 0), ("frosted2", 400, 400)] {
        let client = f.add_client();
        let ghost = solid_bgra(i32::from(width), 600, [0, 0, 0, 1], false);
        let texels = (i32::from(width), 600);
        map_window_shm(&mut f, client, app_id, (width, 600), texels, &ghost);
        let window = window_by_app_id(&mut f, app_id).unwrap();
        f.state().map_window(window, (x, -300), false);
    }
    tick_until_settled(&mut f);
    view(&mut f, (left, -300.0), 1.0);
    Some((f, output))
}

/// The last frame sliced both windows' frost out of the shared backdrop: its
/// textures there and current, and neither window with pads of its own.
fn both_sliced_the_shared_backdrop(f: &mut Fixture, output: &Output) -> bool {
    let name = output.name();
    let render = &f.state().render;
    let shared = render
        .shared_blur
        .get(&name)
        .is_some_and(|s| s.textures.is_some() && !s.stale);
    let caches: Vec<_> = render
        .blur_cache
        .iter()
        .filter(|((on, _), _)| *on == name)
        .map(|(_, cache)| cache.pads.is_none())
        .collect();
    shared && caches == [true, true]
}

/// The canvas's right edge crosses the right window: the line and the void
/// are scene background, under every window, so neither window counts as
/// over something of its own and both slice the shared backdrop.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_line_and_the_void_across_a_frosted_window_leave_it_on_the_shared_backdrop() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let white = white_shader(&temp);
    let Some((mut f, output)) = shared_frost_scene(&white, "[1400, 2000]", 0.0) else {
        return;
    };
    let (line, void) = edge_ids(&mut f, &output);
    assert_eq!(
        (line.len(), void.len()),
        (1, 1),
        "test setup: the right edge's strip and void alone"
    );

    frame(&mut f, &output);

    assert!(both_sliced_the_shared_backdrop(&mut f, &output));
    uninstall_with_blur(&mut f, &output);
}

/// Under the windows' box, a plain window far off on the right puts the box's
/// left edge on column 88, the gap beside the left frosted window; far off on
/// the left it puts no edge in view. `msg move` taking it across must leave
/// the shared frost as a scene that started that way draws it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_shared_frost_follows_the_windows_box_when_a_window_far_off_moves() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let white = white_shader(&temp);
    let scene_with_far_at = |x: i32| -> Option<(Fixture, Output)> {
        let (mut f, output) = shared_frost_scene(&white, "\"windows\"", -100.0)?;
        let client = f.add_client();
        super::map_window(&mut f, client, "far", (300, 200));
        let far = window_by_app_id(&mut f, "far").unwrap();
        f.state().map_window(far, (x, -100), false);
        tick_until_settled(&mut f);
        view(&mut f, (-100.0, -300.0), 1.0);
        Some((f, output))
    };
    let Some((mut left, left_output)) = scene_with_far_at(-3000) else {
        return;
    };
    let far_left = frame(&mut left, &left_output);
    assert!(both_sliced_the_shared_backdrop(&mut left, &left_output));
    uninstall_with_blur(&mut left, &left_output);

    let Some((mut f, output)) = scene_with_far_at(3000) else {
        return;
    };
    let far_right = frame(&mut f, &output);
    assert!(both_sliced_the_shared_backdrop(&mut f, &output));
    assert_ne!(
        far_right.get_pixel(110, 300),
        far_left.get_pixel(110, 300),
        "test setup: the void beside the window frosts its edge"
    );

    let far = window_by_app_id(&mut f, "far").unwrap();
    let id = f.state().stage.id_of(&far).unwrap().0;
    crate::ipc::dispatch(
        crate::ipc::protocol::Request::Move {
            window: Some(crate::ipc::protocol::WindowSelector::Id(id)),
            to: Some((-2850, 0)),
        },
        f.state(),
    )
    .unwrap();
    let moved = frame(&mut f, &output);
    assert!(both_sliced_the_shared_backdrop(&mut f, &output));
    assert!(moved == far_left, "the box moved under a still camera");

    uninstall_with_blur(&mut f, &output);
}

const WHITE: [u8; 4] = [255, 255, 255, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

/// A white canvas background from `white`, no shadows, and `extra`.
fn capture_toml(white: &Path, extra: &str) -> String {
    format!(
        "[background]\n\
         type = \"shader\"\n\
         path = \"{}\"\n\
         \n\
         [decorations]\n\
         shadow = false\n\
         \n\
         [[window_rules]]\n\
         app_id = \"nailed\"\n\
         widget = true\n\
         \n\
         {extra}",
        white.display()
    )
}

/// A fixture with a renderer, one 800x600 output, and its background drawn
/// once so the capture finds it compiled.
fn capture_scene(toml: &str) -> Option<(Fixture, Output)> {
    let (mut f, output) = scene(toml, (800, 600), 1.0)?;
    frame(&mut f, &output);
    Some((f, output))
}

/// A canvas screenshot of the region at `at`, `size` canvas units large, at
/// `dpi`, in tiles of at most `tile` px a side.
fn shot(
    f: &mut Fixture,
    (at, size): ((i32, i32), (i32, i32)),
    dpi: f64,
    (background, isolate): (bool, Option<&crate::state::StageWindow>),
    tile: i32,
) -> RgbaImage {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let img = crate::render::render_region(
        f.state(),
        backend.renderer(),
        driftwm::canvas::CanvasRect::new(at.into(), size.into()),
        dpi,
        background,
        isolate,
        tile,
    );
    f.state().backend = Some(backend);
    img.expect("render the region")
}

fn colored_window_at(f: &mut Fixture, app_id: &str, bgra: [u8; 4], at: (i32, i32)) {
    let client = f.add_client();
    let pixels = solid_bgra(100, 40, bgra, false);
    map_window_shm(f, client, app_id, (100, 40), (100, 40), &pixels);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state().map_window(window, at, false);
    tick_until_settled(f);
}

/// The region x 100 to 300, y -100 to 100 of a canvas reaching x 200: the
/// void from column 100 on, a red window and a blue widget across the border
/// drawn over it, and no line anywhere.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_canvas_screenshot_across_the_border_shows_the_void_under_the_windows_and_no_line() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let white = white_shader(&temp);
    let Some((mut f, output)) = capture_scene(&capture_toml(&white, CORNER_CANVAS)) else {
        return;
    };
    colored_window_at(&mut f, "w", [0, 0, 255, 255], (150, -80));
    colored_window_at(&mut f, "nailed", [255, 0, 0, 255], (150, 20));

    let img = shot(&mut f, ((100, -100), (200, 200)), 1.0, (true, None), 4096);

    let px = |x: u32, y: u32| img.get_pixel(x, y).0;
    assert_eq!((px(99, 100), px(100, 100)), (WHITE, VOID), "the border");
    assert_eq!(px(199, 100), VOID, "the void to the far side");
    assert_eq!(px(120, 40), WINDOW_RGBA, "the window over the void");
    assert_eq!(px(120, 140), BLUE, "the widget over the void");
    assert!(
        img.pixels()
            .all(|p| !near(*p, LINE_OVER_VOID) && !near(*p, LINE_OVER_CLEAR)),
        "no line"
    );
    teardown(f, &output);
}

/// At 1.3 px per unit, tiles of 20 px put tile boundaries in the void and the
/// border across a tile, on both axes: the stitched picture is the one a
/// single tile draws.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_canvas_screenshot_in_tiles_is_the_one_drawn_in_a_single_tile() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let white = white_shader(&temp);
    let Some((mut f, output)) = capture_scene(&capture_toml(&white, CORNER_CANVAS)) else {
        return;
    };
    let region = ((150, -170), (100, 60));

    let whole = shot(&mut f, region, 1.3, (true, None), 4096);
    assert_eq!(
        (whole.get_pixel(64, 50).0, whole.get_pixel(66, 50).0),
        (WHITE, VOID),
        "test setup: the right border near column 65"
    );
    assert_eq!(
        (whole.get_pixel(30, 25).0, whole.get_pixel(30, 27).0),
        (VOID, WHITE),
        "test setup: the top border near row 26"
    );
    for tile in [20, 7] {
        let tiled = shot(&mut f, region, 1.3, (true, None), tile);
        assert!(tiled == whole, "tiles of {tile} px");
    }
    teardown(f, &output);
}

/// A background whose one colour turns over about every millisecond, captured
/// in twelve tiles: every tile draws the same moment, so the picture is one
/// colour.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_canvas_screenshot_in_tiles_draws_its_background_at_one_moment() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let clock = temp.path().join("clock.glsl");
    std::fs::write(
        &clock,
        "precision highp float;\n\
         uniform float u_time;\n\
         void main() {\n\
         \x20   gl_FragColor = vec4(fract(u_time * 997.0), 0.0, 0.0, 1.0);\n\
         }\n",
    )
    .unwrap();
    let Some((mut f, output)) = capture_scene(&capture_toml(&clock, "")) else {
        return;
    };

    let img = shot(&mut f, ((0, 0), (64, 48)), 1.0, (true, None), 16);

    let colours: std::collections::BTreeSet<[u8; 4]> = img.pixels().map(|p| p.0).collect();
    assert_eq!(colours.len(), 1, "{colours:?}");
    teardown(f, &output);
}

/// At 1.25 px per unit the second tile of 256 px starts at canvas x 204.8, which
/// a float holds a hair high: a window from x 206, 1.2 into that tile, has its
/// left edge on a half pixel that rounds down, and ends at x 306, flush with the
/// right edge of the canvas, also on a half pixel. The void starts where the
/// window ends, with no background column between, tiled or not.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_canvas_screenshot_puts_the_void_where_a_flush_window_ends_in_any_tile() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let white = white_shader(&temp);
    let Some((mut f, output)) =
        capture_scene(&capture_toml(&white, "[canvas]\nsize = [612, 400]\n"))
    else {
        return;
    };
    colored_window_at(&mut f, "w", [0, 0, 255, 255], (206, 0));

    for tile in [4096, 256] {
        let img = shot(&mut f, ((0, 0), (310, 40)), 1.25, (true, None), tile);

        let row: Vec<[u8; 4]> = (0..img.width()).map(|x| img.get_pixel(x, 25).0).collect();
        let first = row
            .iter()
            .position(|p| *p == WINDOW_RGBA)
            .expect("the window");
        assert!(
            first > 256,
            "test setup: the window lies in the second tile"
        );
        assert!(
            row[first..].iter().all(|p| *p == WINDOW_RGBA || *p == VOID),
            "tiles of {tile} px: {:?}",
            &row[first..]
        );
        assert_eq!(row.last(), Some(&VOID), "tiles of {tile} px");
    }
    teardown(f, &output);
}

/// With `void = false`, with no size, without the background and for a single
/// window, the region across where the border is shows no black.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_canvas_screenshot_has_no_void_without_one_without_a_size_without_background_or_of_one_window()
{
    let _gl = gl::lock();
    let temp = TempDir::new();
    let white = white_shader(&temp);
    let region = ((100, -100), (200, 200));
    for (extra, isolated, background, want) in [
        (
            "[canvas]\nsize = [400, 300]\nvoid = false\n",
            false,
            true,
            WHITE,
        ),
        ("", false, true, WHITE),
        (CORNER_CANVAS, false, false, CLEAR),
        (CORNER_CANVAS, true, true, WHITE),
    ] {
        let Some((mut f, output)) = capture_scene(&capture_toml(&white, extra)) else {
            return;
        };
        colored_window_at(&mut f, "w", [0, 0, 255, 255], (0, -80));
        let w = crate::state::StageWindow::Client(window_by_app_id(&mut f, "w").unwrap());
        let isolate = isolated.then_some(&w);

        let img = shot(&mut f, region, 1.0, (background, isolate), 4096);

        let what = format!("{extra:?} isolated {isolated} background {background}");
        assert_eq!(img.get_pixel(150, 150).0, want, "{what}: past the border");
        assert!(img.pixels().all(|p| p.0 != VOID), "{what}: no black");
        teardown(f, &output);
    }
}

/// The box round one window at the origin is the minimum, 800x600, round it:
/// the void starts at x 400.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn under_the_windows_box_a_canvas_screenshot_has_the_void_from_the_box() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let white = white_shader(&temp);
    let Some((mut f, output)) =
        capture_scene(&capture_toml(&white, "[canvas]\nsize = \"windows\"\n"))
    else {
        return;
    };
    colored_window_at(&mut f, "w", [0, 0, 255, 255], (-50, -20));
    assert_eq!(
        f.state().canvas_bounds().map(|r| r.right),
        Some(400.0),
        "test setup"
    );

    let img = shot(&mut f, ((300, -50), (200, 100)), 1.0, (true, None), 4096);

    assert_eq!(
        (img.get_pixel(99, 50).0, img.get_pixel(100, 50).0),
        (WHITE, VOID)
    );
    teardown(f, &output);
}
