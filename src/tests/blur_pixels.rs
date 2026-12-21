//! Pixel-level conformance for the frost, rendered by a real GL context.
//!
//! The chrome scenarios in [`super::render_pixels`] go through the screenshot
//! path, which deliberately draws no blur. These drive `compose_frame` and read
//! the live frame back instead.
//!
//! `#[ignore]`d out of the default lane (needs Mesa's surfaceless EGL,
//! self-skipping when that is missing); each scenario takes [`gl::lock`] first.

use std::time::{Duration, Instant};

use image::RgbaImage;
use smithay::backend::renderer::element::Element;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::output::Output;
use smithay::utils::{Physical, Point, Rectangle, Scale, Size};
use wayland_client::protocol::wl_surface::WlSurface;

use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use super::client::{ClientId, LayerConfigureProps};
use super::real::TempDir;
use super::{Fixture, gl};

/// The output every scenario runs on, in physical pixels, and its scale. At 2x,
/// anything sized from the unscaled strength is short by half.
const OUTPUT: (u32, u32) = (1600, 1200);
const SCALE: f64 = 2.0;

/// The frosted window, logical and physical.
const WINDOW_LOGICAL: (u16, u16) = (300, 200);
const WINDOW_PHYSICAL: (i32, i32) = (600, 400);

/// What the frosted window paints: alpha 1/255 is above the mask shader's
/// `step(0.001, a)` threshold, so the whole window is frosted, and close enough
/// to invisible that the composite over the frost reads as the frost itself.
const GHOST_BGRA: [u8; 4] = [0, 0, 0, 1];

/// Hard black/white stripes inside a rectangle centred on the output, flat
/// white outside it. The stripes blur to one mid-grey, so the frost holds one
/// number wherever the blur sees only them, and the white beyond shows as a
/// deviation from it wherever the reach gets to it.
///
/// `margin` is how far the stripes extend past the window on every side, in
/// physical pixels.
fn framed_stripes_shader(margin: f32) -> String {
    let half_x = (WINDOW_PHYSICAL.0 as f32 / 2.0 + margin) / OUTPUT.0 as f32;
    let half_y = (WINDOW_PHYSICAL.1 as f32 / 2.0 + margin) / OUTPUT.1 as f32;
    format!(
        "precision highp float;\n\
         varying vec2 v_coords;\n\
         void main() {{\n\
         \x20   vec2 d = abs(v_coords - vec2(0.5));\n\
         \x20   float inner = step(d.x, {half_x}) * step(d.y, {half_y});\n\
         \x20   float s = step(0.5, fract(v_coords.x * 100.0));\n\
         \x20   gl_FragColor = mix(vec4(1.0), vec4(s, s, s, 1.0), inner);\n\
         }}\n"
    )
}

fn config_toml(shader_path: &str, radius: u32, strength: f64) -> String {
    format!(
        "[background]\n\
         type = \"shader\"\n\
         path = \"{shader_path}\"\n\
         \n\
         [effects]\n\
         blur_radius = {radius}\n\
         blur_strength = {strength}\n\
         animate_blur_fps = 0\n\
         \n\
         [decorations]\n\
         default_mode = \"client\"\n\
         border_width = 0\n\
         corner_radius = 0\n\
         shadow = false\n\
         \n\
         [[window_rules]]\n\
         app_id = \"frosted\"\n\
         blur = true\n"
    )
}

/// [`gl::install`] plus the blur trio it leaves alone.
pub(super) fn install_with_blur(f: &mut Fixture, mut renderer: GlesRenderer) {
    let (down, up, mask) = crate::render::compile_blur_shaders(&mut renderer);
    let refract = crate::render::compile_refract_shader(&mut renderer);
    gl::install(f, renderer);
    f.state().render.blur_down_shader = down;
    f.state().render.blur_up_shader = up;
    f.state().render.blur_mask_shader = mask;
    f.state().render.blur_refract_shader = refract;
    f.state().render.blur_wrap_mode = None;
}

/// Undo [`install_with_blur`] and drop every per-output GPU cache a live frame
/// created, so the fixture's teardown baseline holds.
pub(super) fn uninstall_with_blur(f: &mut Fixture, output: &Output) {
    f.state().render.remove_output(&output.name());
    f.state().render.blur_down_shader = None;
    f.state().render.blur_up_shader = None;
    f.state().render.blur_mask_shader = None;
    f.state().render.blur_refract_shader = None;
    f.state().render.blur_wrap_mode = None;
    gl::uninstall(f);
}

/// Compose one live frame for `output` and read it back.
fn live_frame(f: &mut Fixture, output: &Output) -> RgbaImage {
    let mut backend = f
        .state()
        .backend
        .take()
        .expect("the fixture has a renderer");
    let bytes = {
        let renderer = backend.renderer();
        let elements = crate::render::compose_frame(f.state(), renderer, output, Vec::new());
        let refs: Vec<&crate::render::OutputRenderElements> = elements.iter().collect();
        crate::render::render_elements_to_rgba(
            renderer,
            Size::<i32, Physical>::from((OUTPUT.0 as i32, OUTPUT.1 as i32)),
            Scale::from(SCALE),
            &refs,
        )
    };
    f.state().backend = Some(backend);
    RgbaImage::from_raw(OUTPUT.0, OUTPUT.1, bytes.expect("render the live frame"))
        .expect("the readback is the frame's own size")
}

/// Where the frost is. The backdrop is pure black or pure white everywhere, so
/// anything in between has been through the blur.
fn frost_bounds(img: &RgbaImage) -> (u32, u32, u32, u32) {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for (x, y, p) in img.enumerate_pixels() {
        if p[3] == 255 && (24..=231).contains(&p[0]) {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    assert!(x0 <= x1 && y0 <= y1, "no frosted pixels in the frame");
    (x0, y0, x1, y1)
}

fn luma(img: &RgbaImage, x: u32, y: u32) -> i32 {
    let p = img.get_pixel(x, y);
    (p[0] as i32 + p[1] as i32 + p[2] as i32) / 3
}

/// The pad the capture is grown by carries the output scale, as the Kawase
/// offset the shader is handed does. Sized from the unscaled strength, the
/// capture around a window on a 2x output is half as wide as the blur reaches.
///
/// The stripes stop 110 physical pixels past the window: outside a pad sized
/// from the strength alone (5 passes x 1.5 = 96), inside one that carries the
/// scale (192), and well inside the reach either way.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_frost_sees_backdrop_a_pad_without_the_output_scale_would_miss() {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("scaled blur pad") else {
        return;
    };
    let temp = TempDir::new();
    let shader = temp.path().join("framed_stripes.glsl");
    std::fs::write(&shader, framed_stripes_shader(110.0)).unwrap();

    let mut f = Fixture::with_config(super::config(&config_toml(
        shader.to_str().unwrap(),
        5,
        1.5,
    )));
    let output = f.add_output_scaled(1, (OUTPUT.0 as u16, OUTPUT.1 as u16), SCALE);
    install_with_blur(&mut f, renderer);

    let client = f.add_client();
    let pixels =
        super::render_pixels::solid_bgra(WINDOW_PHYSICAL.0, WINDOW_PHYSICAL.1, GHOST_BGRA, false);
    super::map_window_shm(
        &mut f,
        client,
        "frosted",
        WINDOW_LOGICAL,
        WINDOW_PHYSICAL,
        &pixels,
    );
    super::tick_until_settled(&mut f);

    let img = live_frame(&mut f, &output);
    let (x0, y0, x1, y1) = frost_bounds(&img);

    // The stripes are laid out around a centred window, so a placement change
    // has to fail here rather than quietly slide them out from under the frost.
    assert_eq!(
        (x1 - x0 + 1, y1 - y0 + 1),
        (WINDOW_PHYSICAL.0 as u32, WINDOW_PHYSICAL.1 as u32),
        "the frost covers the window"
    );
    assert_eq!(
        (x0 + x1 + 1, y0 + y1 + 1),
        (OUTPUT.0, OUTPUT.1),
        "the window is centred on the output"
    );

    let (mx, my) = ((x0 + x1) / 2, (y0 + y1) / 2);
    let centre = luma(&img, mx, my);
    // Half black, half white: the stripes are all the centre's blur can reach
    // whatever the pad, which makes it the baseline the edges are read against.
    assert!(
        (126..=128).contains(&centre),
        "the frost's centre is the stripes' own average, got {centre}"
    );

    for (name, x, y) in [
        ("left", x0 + 4, my),
        ("right", x1 - 4, my),
        ("top", mx, y0 + 4),
        ("bottom", mx, y1 - 4),
    ] {
        let edge = luma(&img, x, y);
        assert!(
            edge - centre >= 5,
            "the {name} edge of the frost carries the white beyond the stripes: \
             {edge} against a centre of {centre}"
        );
    }

    uninstall_with_blur(&mut f, &output);
}

/// Red and green stripes, for [`frost_bounds`] to find the frost by, and a blue
/// that glows with the camera's speed: full from 100 canvas px/s up.
fn velocity_glow_shader() -> String {
    "precision highp float;\n\
     varying vec2 v_coords;\n\
     uniform vec2 u_camera_velocity;\n\
     void main() {\n\
     \x20   float s = step(0.5, fract(v_coords.x * 100.0));\n\
     \x20   float glow = clamp(length(u_camera_velocity) / 100.0, 0.0, 1.0);\n\
     \x20   gl_FragColor = vec4(s, s, glow, 1.0);\n\
     }\n"
    .to_string()
}

/// One frame the way a backend draws it at `now`: the view velocity sampled
/// before composing, and the view it drew recorded after.
fn drawn_frame(f: &mut Fixture, output: &Output, now: Instant) -> RgbaImage {
    crate::render::prepare_background_frame(f.state(), output, now);
    let img = live_frame(f, output);
    let (camera, zoom) = f.state().world_view(output);
    let mut os = crate::state::output_state(output);
    os.last_rendered_camera = camera;
    os.last_rendered_zoom = zoom;
    img
}

fn frost_glow(img: &RgbaImage) -> u8 {
    let (x0, y0, x1, y1) = frost_bounds(img);
    img.get_pixel((x0 + x1) / 2, (y0 + y1) / 2)[2]
}

/// The frost follows a velocity background's settle to zero: at
/// `animate_blur_fps = 0` nothing else redraws it, so it would keep the last
/// pan's glow.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_frost_over_a_velocity_background_settles_with_the_view() {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("frost over a settling velocity") else {
        return;
    };
    let temp = TempDir::new();
    let shader = temp.path().join("velocity_glow.glsl");
    std::fs::write(&shader, velocity_glow_shader()).unwrap();

    let mut f = Fixture::with_config(super::config(&config_toml(
        shader.to_str().unwrap(),
        5,
        1.5,
    )));
    let output = f.add_output_scaled(1, (OUTPUT.0 as u16, OUTPUT.1 as u16), SCALE);
    install_with_blur(&mut f, renderer);

    let client = f.add_client();
    let pixels =
        super::render_pixels::solid_bgra(WINDOW_PHYSICAL.0, WINDOW_PHYSICAL.1, GHOST_BGRA, false);
    super::map_window_shm(
        &mut f,
        client,
        "frosted",
        WINDOW_LOGICAL,
        WINDOW_PHYSICAL,
        &pixels,
    );
    super::tick_until_settled(&mut f);

    let frame = Duration::from_millis(16);
    let mut now = Instant::now();
    let still = frost_glow(&drawn_frame(&mut f, &output, now));

    for step in 1..=3 {
        let camera = f.state().camera();
        f.state()
            .set_camera_on(&output, camera + Point::from((10.0, 0.0)));
        now += frame;
        let glow = frost_glow(&drawn_frame(&mut f, &output, now));
        assert!(
            glow >= 250,
            "the frost glows on moving frame {step}, got {glow} against {still} at rest"
        );
    }

    let mut settled = None;
    for _ in 0..20 {
        now += frame;
        let img = drawn_frame(&mut f, &output, now);
        if !crate::state::output_state(&output)
            .view_velocity
            .is_moving()
        {
            settled = Some(img);
            break;
        }
    }
    let img = settled.expect("the view velocity settles once the view stops");
    assert_eq!(img.get_pixel(4, 4)[2], 0, "the background no longer glows");
    let glow = frost_glow(&img);
    assert!(
        glow.abs_diff(still) <= 2,
        "the frost settles with the background: {glow} against {still} at rest"
    );

    uninstall_with_blur(&mut f, &output);
}

/// Map a layer surface painting a [`GHOST_BGRA`] buffer at `logical` size, and
/// return its `wl_surface`. `anchor` of `None` centres it on the output.
fn map_layer(
    f: &mut Fixture,
    id: ClientId,
    namespace: &str,
    layer: zwlr_layer_shell_v1::Layer,
    logical: (u32, u32),
    anchor: Option<zwlr_layer_surface_v1::Anchor>,
) -> wayland_client::protocol::wl_surface::WlSurface {
    map_layer_filled(f, id, namespace, layer, logical, anchor, GHOST_BGRA)
}

/// [`map_layer`] with the texel the first buffer is filled with.
fn map_layer_filled(
    f: &mut Fixture,
    id: ClientId,
    namespace: &str,
    layer: zwlr_layer_shell_v1::Layer,
    logical: (u32, u32),
    anchor: Option<zwlr_layer_surface_v1::Anchor>,
    bgra: [u8; 4],
) -> wayland_client::protocol::wl_surface::WlSurface {
    let texels = layer_texels(logical);
    let pixels = super::render_pixels::solid_bgra(texels.0, texels.1, bgra, false);

    let created = f.client(id).create_layer(None, layer, namespace);
    let surface = created.surface.clone();
    created.set_configure_props(LayerConfigureProps {
        size: Some(logical),
        anchor,
        exclusive_zone: Some(0),
        ..Default::default()
    });
    created.commit();
    f.roundtrip(id);

    let l = f.client(id).layer(&surface);
    l.set_size(logical.0 as u16, logical.1 as u16);
    l.attach_shm_buffer(texels, &pixels);
    l.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}

/// A layer surface's buffer size in texels at the scenario scale.
fn layer_texels(logical: (u32, u32)) -> (i32, i32) {
    (
        (logical.0 as f64 * SCALE) as i32,
        (logical.1 as f64 * SCALE) as i32,
    )
}

/// The mid-grey a blurred stripe field settles at, and how far from it a
/// frosted pixel may sit. The tolerance is generous because a surface at an
/// output edge blurs over the mirror wrap, whose stripe phase does not match
/// the backdrop's; it only has to tell frost from bare black or white.
const STRIPE_GREY: i32 = 127;
const FROST_TOLERANCE: i32 = 12;

fn frosted(img: &RgbaImage, x: u32, y: u32) -> bool {
    (luma(img, x, y) - STRIPE_GREY).abs() <= FROST_TOLERANCE
}

/// Stripes everywhere: the layer scenarios only ask whether the frost is there
/// at all, and the blurred stripe field is a number the bare backdrop never is.
fn stripes_shader() -> String {
    "precision highp float;\n\
     varying vec2 v_coords;\n\
     void main() {\n\
     \x20   float s = step(0.5, fract(v_coords.x * 100.0));\n\
     \x20   gl_FragColor = vec4(s, s, s, 1.0);\n\
     }\n"
    .to_string()
}

/// A fixture over [`stripes_shader`] with the blur programs installed, or
/// `None` where there is no EGL to run them on. The `TempDir` is returned
/// because the background shader is read off disk on the first frame.
fn stripe_scene(name: &str) -> Option<(Fixture, Output, TempDir)> {
    stripe_scene_under(name, "")
}

/// [`stripe_scene`] with `extra` appended to its config, right after the
/// frosted window's rule.
fn stripe_scene_under(name: &str, extra: &str) -> Option<(Fixture, Output, TempDir)> {
    stripe_scene_scaled(name, extra, SCALE)
}

/// [`stripe_scene_under`] on an output at `scale`.
fn stripe_scene_scaled(name: &str, extra: &str, scale: f64) -> Option<(Fixture, Output, TempDir)> {
    let renderer = gl::surfaceless_renderer(name)?;
    let temp = TempDir::new();
    let shader = temp.path().join("stripes.glsl");
    std::fs::write(&shader, stripes_shader()).unwrap();

    let toml = config_toml(shader.to_str().unwrap(), 5, 1.5) + extra;
    let mut f = Fixture::with_config(super::config(&toml));
    let output = f.add_output_scaled(1, (OUTPUT.0 as u16, OUTPUT.1 as u16), scale);
    install_with_blur(&mut f, renderer);
    Some((f, output, temp))
}

/// A layer surface's frost is built and spliced in the same pass that first
/// sees it, so the frame it maps on already carries it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_layer_surface_is_frosted_on_the_frame_it_maps() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene("layer first frame") else {
        return;
    };

    let client = f.add_client();
    map_layer(
        &mut f,
        client,
        "frosted",
        zwlr_layer_shell_v1::Layer::Top,
        (300, 200),
        None,
    );

    let img = live_frame(&mut f, &output);
    let (x0, y0, x1, y1) = frost_bounds(&img);
    assert_eq!(
        (x1 - x0 + 1, y1 - y0 + 1),
        (600, 400),
        "the frost covers the layer surface"
    );
    assert!(
        frosted(&img, (x0 + x1) / 2, (y0 + y1) / 2),
        "the layer surface's first frame is frosted"
    );

    uninstall_with_blur(&mut f, &output);
}

/// A fully transparent first buffer (GTK4 maps before its first paint)
/// captures an all-zero mask, and on a busy output the frame countdown that
/// retries it runs out before the client paints. The client's own commit has
/// to re-capture the mask, so the frame after it paints is frosted.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_layer_surface_that_paints_after_a_transparent_first_buffer_is_frosted() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene("layer transparent first buffer") else {
        return;
    };

    let client = f.add_client();
    let logical = (300, 200);
    let surface = map_layer_filled(
        &mut f,
        client,
        "frosted",
        zwlr_layer_shell_v1::Layer::Top,
        logical,
        None,
        [0, 0, 0, 0],
    );
    let (cx, cy) = (OUTPUT.0 / 2, OUTPUT.1 / 2);

    // More composed frames than the frame countdown, all on the transparent
    // buffer: nothing to frost yet, and the countdown is gone.
    for _ in 0..4 {
        let img = live_frame(&mut f, &output);
        assert!(
            !frosted(&img, cx, cy),
            "a fully transparent surface shows the bare backdrop"
        );
    }

    let texels = layer_texels(logical);
    let pixels = super::render_pixels::solid_bgra(texels.0, texels.1, GHOST_BGRA, false);
    let l = f.client(client).layer(&surface);
    l.attach_shm_buffer(texels, &pixels);
    l.commit();
    f.double_roundtrip(client);

    let img = live_frame(&mut f, &output);
    assert!(
        frosted(&img, cx, cy),
        "the frame after the client paints is frosted"
    );

    uninstall_with_blur(&mut f, &output);
}

/// A launcher that opens and closes inside a couple of frames is frosted while
/// it is up, and takes the frost with it when it goes.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_layer_surface_that_unmaps_two_frames_later_was_frosted_the_whole_time() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene("layer short life") else {
        return;
    };

    let client = f.add_client();
    let surface = map_layer(
        &mut f,
        client,
        "frosted",
        zwlr_layer_shell_v1::Layer::Top,
        (300, 200),
        None,
    );

    for frame in 1..=2 {
        let img = live_frame(&mut f, &output);
        let (x0, y0, x1, y1) = frost_bounds(&img);
        assert!(
            frosted(&img, (x0 + x1) / 2, (y0 + y1) / 2),
            "frame {frame} of the surface's life is frosted"
        );
    }

    let l = f.client(client).layer(&surface);
    l.attach_null();
    l.commit();
    f.double_roundtrip(client);

    let img = live_frame(&mut f, &output);
    assert!(
        !frosted(&img, OUTPUT.0 / 2 + 8, OUTPUT.1 / 2),
        "the frost goes with the surface it belonged to"
    );

    uninstall_with_blur(&mut f, &output);
}

/// A surface anchored to the output edge has a padded capture that hangs off
/// the output, so it goes through the clipped-scratch path with the mirror on
/// the output boundary rather than straight into the pad. It is frosted all the
/// same.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_edge_anchored_layer_surface_is_frosted_where_its_capture_clips() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene("layer at the edge") else {
        return;
    };

    let client = f.add_client();
    map_layer(
        &mut f,
        client,
        "frosted",
        zwlr_layer_shell_v1::Layer::Top,
        (800, 40),
        Some(
            zwlr_layer_surface_v1::Anchor::Top
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
        ),
    );

    let img = live_frame(&mut f, &output);
    let (x0, y0, x1, y1) = frost_bounds(&img);
    assert_eq!(
        (x0, y0, x1, y1),
        (0, 0, OUTPUT.0 - 1, 79),
        "the bar spans the top edge of the output"
    );
    for x in [2u32, 8, 16, 32, 64, 128, 800, 1500, 1590, 1597] {
        assert!(frosted(&img, x, 40), "the bar is frosted at x={x}");
    }
    for y in [2u32, 8, 20, 40, 60, 77] {
        assert!(frosted(&img, 800, y), "the bar is frosted at y={y}");
    }

    uninstall_with_blur(&mut f, &output);
}

/// By design, and asserted rather than fixed: a fullscreen window conceals the
/// canvas, so an overlay layer above it frosts the fullscreen picture rather
/// than the canvas.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_overlay_layer_over_a_fullscreen_window_frosts_the_fullscreen_picture() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene("layer over fullscreen") else {
        return;
    };

    // Mid-grey and opaque, so the frost over it is a number neither the stripes
    // nor an unrendered frost can produce.
    const FS_LUMA: i32 = 0x60;
    let client = f.add_client();
    let fs_logical = (
        (OUTPUT.0 as f64 / SCALE) as u16,
        (OUTPUT.1 as f64 / SCALE) as u16,
    );
    let fs_texels = (OUTPUT.0 as i32, OUTPUT.1 as i32);
    let opaque = super::render_pixels::solid_bgra(
        fs_texels.0,
        fs_texels.1,
        [FS_LUMA as u8, FS_LUMA as u8, FS_LUMA as u8, 0xff],
        false,
    );
    let window = super::map_window_shm(&mut f, client, "fs", fs_logical, fs_texels, &opaque);
    f.client(client).window(&window).set_fullscreen(None);
    f.double_roundtrip(client);
    // Not `adopt_last_configure`: that attaches a transparent single-pixel
    // buffer, and a fullscreen window that paints nothing conceals no canvas.
    let w = f.client(client).window(&window);
    w.set_size(fs_logical.0, fs_logical.1);
    w.attach_shm_buffer(fs_texels, &opaque);
    w.ack_last_and_commit();
    f.double_roundtrip(client);
    super::tick_until_settled(&mut f);

    map_layer(
        &mut f,
        client,
        "frosted",
        zwlr_layer_shell_v1::Layer::Overlay,
        (300, 200),
        None,
    );

    let img = live_frame(&mut f, &output);
    let centre = luma(&img, OUTPUT.0 / 2, OUTPUT.1 / 2);
    assert_eq!(
        luma(&img, 100, 100),
        FS_LUMA,
        "the fullscreen window covers the output"
    );
    assert!(
        (centre - FS_LUMA).abs() <= 4,
        "the overlay's frost is the fullscreen picture, got {centre}"
    );

    uninstall_with_blur(&mut f, &output);
}

/// Two bars that between them cover most of the output claim the shared
/// backdrop: the background is blurred once and each slices its own rect out
/// of it. The other layer scenarios all take the per-window path.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn two_bars_that_pay_for_the_shared_backdrop_slice_their_frost_out_of_it() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene("shared backdrop slice") else {
        return;
    };

    let client = f.add_client();
    for anchor in [
        zwlr_layer_surface_v1::Anchor::Top,
        zwlr_layer_surface_v1::Anchor::Bottom,
    ] {
        map_layer(
            &mut f,
            client,
            "frosted",
            zwlr_layer_shell_v1::Layer::Top,
            (800, 220),
            Some(
                anchor | zwlr_layer_surface_v1::Anchor::Left | zwlr_layer_surface_v1::Anchor::Right,
            ),
        );
    }

    let img = live_frame(&mut f, &output);
    assert!(
        f.state()
            .render
            .shared_blur
            .get(&output.name())
            .is_some_and(|s| s.textures.is_some() && !s.stale),
        "the two bars paid for the shared backdrop"
    );
    for y in [80, OUTPUT.1 - 80] {
        for x in [64, OUTPUT.0 / 2, OUTPUT.0 - 64] {
            assert!(
                frosted(&img, x, y),
                "the bar at y={y} is frosted at x={x}, got {}",
                luma(&img, x, y)
            );
        }
    }

    uninstall_with_blur(&mut f, &output);
}

/// Both backends' init compile their programs through `compile_shaders`, and
/// init itself can't run headless, so this is the only thing that exercises it.
/// A wrap mode cached from an earlier GL context must not carry into the new one.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn compiling_shaders_fills_every_program_and_forgets_the_old_wrap_mode() {
    let _gl = gl::lock();
    let Some(mut renderer) = gl::surfaceless_renderer("compile shaders") else {
        return;
    };
    let mut cache = crate::state::RenderCache::new();
    cache.blur_wrap_mode = Some(0);

    cache.compile_shaders(&mut renderer);

    let compiled = [
        cache.shadow_shader.is_some(),
        cache.border_shader.is_some(),
        cache.fill_shader.is_some(),
        cache.corner_clip_shader.is_some(),
        cache.blur_down_shader.is_some(),
        cache.blur_up_shader.is_some(),
        cache.blur_mask_shader.is_some(),
    ];
    assert_eq!(
        compiled, [true; 7],
        "shadow, border, fill, corner-clip, blur down/up/mask"
    );
    assert_eq!(cache.blur_wrap_mode, None);
}

const ZOOM_UP_TO_8: &str = "\n[zoom]\nmax = 8\n";

/// Map the frosted window at canvas `(0, 0)`, every texel of it frosted.
fn map_frosted(f: &mut Fixture) -> (ClientId, WlSurface) {
    let client = f.add_client();
    let pixels =
        super::render_pixels::solid_bgra(WINDOW_PHYSICAL.0, WINDOW_PHYSICAL.1, GHOST_BGRA, false);
    let surface = super::map_window_shm(
        f,
        client,
        "frosted",
        WINDOW_LOGICAL,
        WINDOW_PHYSICAL,
        &pixels,
    );
    let window = super::window_by_app_id(f, "frosted").unwrap();
    view(f, (0.0, 0.0), 1.0);
    f.state().map_window(window, (0, 0), false);
    super::tick_until_settled(f);
    (client, surface)
}

fn view(f: &mut Fixture, camera: (f64, f64), zoom: f64) {
    super::park_view(f, Point::from(camera), zoom);
    f.state().update_output_from_camera();
}

/// [`live_frame`], and where the frost elements it was composed with sit, in
/// output pixels.
fn live_frame_and_frost(
    f: &mut Fixture,
    output: &Output,
) -> (RgbaImage, Vec<Rectangle<i32, Physical>>) {
    let mut backend = f
        .state()
        .backend
        .take()
        .expect("the fixture has a renderer");
    let (bytes, frost) = {
        let renderer = backend.renderer();
        let elements = crate::render::compose_frame(f.state(), renderer, output, Vec::new());
        let frost = elements
            .iter()
            .filter_map(|e| match e {
                crate::render::OutputRenderElements::Blur(frost) => {
                    Some(frost.geometry(Scale::from(SCALE)))
                }
                _ => None,
            })
            .collect();
        let refs: Vec<&crate::render::OutputRenderElements> = elements.iter().collect();
        let bytes = crate::render::render_elements_to_rgba(
            renderer,
            Size::<i32, Physical>::from((OUTPUT.0 as i32, OUTPUT.1 as i32)),
            Scale::from(SCALE),
            &refs,
        );
        (bytes, frost)
    };
    f.state().backend = Some(backend);
    let img = RgbaImage::from_raw(OUTPUT.0, OUTPUT.1, bytes.expect("render the live frame"))
        .expect("the readback is the frame's own size");
    (img, frost)
}

/// The sizes of the one frosted window's cache, and the GL names of its pads.
struct FrostCache {
    alloc: Size<i32, Physical>,
    pad_alloc: Size<i32, Physical>,
    pads: Option<(u32, u32)>,
}

fn frost_cache(f: &mut Fixture) -> FrostCache {
    let caches = &f.state().render.blur_cache;
    assert_eq!(caches.len(), 1, "one frosted window");
    let cache = caches.values().next().unwrap();
    FrostCache {
        alloc: cache.alloc,
        pad_alloc: cache.pad_alloc,
        pads: cache.pads.as_ref().map(|(a, b)| (a.tex_id(), b.tex_id())),
    }
}

/// The most a magnified window's frost may hold: the output and a 64 px
/// margin a side, then the 64 px allocation step for the texture and the mask,
/// and the blur's reach on both sides for the pads. 256 px is the most that
/// reach can be.
fn assert_frost_fits_the_output(cache: &FrostCache, when: &str) {
    let step = |side: u32| side.next_multiple_of(64) as i32;
    let (w, h) = (OUTPUT.0 as i32 + 128, OUTPUT.1 as i32 + 128);
    assert!(
        cache.alloc.w <= step(OUTPUT.0 + 128) && cache.alloc.h <= step(OUTPUT.1 + 128),
        "{when}: the frost texture and mask are {:?}",
        cache.alloc
    );
    assert!(
        cache.pad_alloc.w <= w + 2 * 256 && cache.pad_alloc.h <= h + 2 * 256,
        "{when}: the pads are {:?}",
        cache.pad_alloc
    );
}

/// At zoom 8 the window is 16 times its size on screen, many outputs wide.
/// Its frost is sized to the output, not to the window, and is still there.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_window_frosts_no_more_than_the_output() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene_under("magnified frost", ZOOM_UP_TO_8) else {
        return;
    };
    map_frosted(&mut f);
    view(&mut f, (100.0, 80.0), 8.0);

    let (img, frost) = live_frame_and_frost(&mut f, &output);
    assert_eq!(frost.len(), 1, "the window is frosted");
    assert!(
        frosted(&img, OUTPUT.0 / 2, OUTPUT.1 / 2),
        "the frost shows, got {}",
        luma(&img, OUTPUT.0 / 2, OUTPUT.1 / 2)
    );
    assert_frost_fits_the_output(&frost_cache(&mut f), "zoom 8");

    uninstall_with_blur(&mut f, &output);
}

/// Panning a magnified window several hundred px keeps its frost one size, so
/// nothing is reallocated on the way.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn panning_a_magnified_window_reallocates_no_frost() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene_under("magnified frost pan", ZOOM_UP_TO_8)
    else {
        return;
    };
    map_frosted(&mut f);
    view(&mut f, (100.0, 80.0), 8.0);
    live_frame_and_frost(&mut f, &output);
    let first = frost_cache(&mut f);
    assert!(
        first.pads.is_some(),
        "test setup bug: a lone window frosts through its own pads"
    );

    // 3 canvas px a frame is 48 output px at zoom 8 and scale 2.
    for step in 1..=10 {
        view(&mut f, (100.0 + 3.0 * step as f64, 80.0), 8.0);
        let (img, _) = live_frame_and_frost(&mut f, &output);
        let now = frost_cache(&mut f);
        let when = format!("{} px into the pan", 48 * step);
        assert!(frosted(&img, OUTPUT.0 / 2, OUTPUT.1 / 2), "{when}: frosted");
        assert_eq!(
            (now.alloc, now.pad_alloc, now.pads),
            (first.alloc, first.pad_alloc, first.pads),
            "{when}: the same textures"
        );
        assert_frost_fits_the_output(&now, &when);
    }

    uninstall_with_blur(&mut f, &output);
}

/// The frost of a magnified window is masked to the part of it near the
/// output. Panning brings its rounded top-left corner into view without
/// changing that part's size, and the frost is clipped to the corner exactly
/// as it is drawn from scratch there.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_rounded_corner_panning_into_a_magnified_view_clips_its_frost() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene_under(
        "magnified frost corner",
        &format!("corner_radius = 30\n{ZOOM_UP_TO_8}"),
    ) else {
        return;
    };
    map_frosted(&mut f);
    // At zoom 4 and scale 2 a canvas px is 8 output px: the window's left edge
    // lands at x = -200, past where its frost is clipped, then at x = -104,
    // where the clip starts on the edge itself. Its top edge is at y = 48.
    view(&mut f, (25.0, -6.0), 4.0);
    // A new frost re-captures its mask for its first few frames whatever the
    // view; past them, only a stale mask is.
    let mut before = Vec::new();
    for _ in 0..3 {
        before = live_frame_and_frost(&mut f, &output).1;
    }
    view(&mut f, (13.0, -6.0), 4.0);
    let (panned, after) = live_frame_and_frost(&mut f, &output);
    assert_eq!(
        (before.len(), after.len()),
        (1, 1),
        "test setup bug: the window is frosted"
    );
    assert_eq!(
        before[0].size, after[0].size,
        "test setup bug: the frost keeps its size through the pan"
    );
    assert_ne!(
        before[0].loc, after[0].loc,
        "test setup bug: the frost's clip moves"
    );

    f.state().render.blur_cache.clear();
    let (fresh, _) = live_frame_and_frost(&mut f, &output);
    // Inside the corner's cut-out, and inside the window body.
    assert!(
        !frosted(&fresh, 2, 52),
        "the corner is cut out of the frost"
    );
    assert!(frosted(&fresh, 400, 400), "the window is frosted");
    let differing = panned
        .pixels()
        .zip(fresh.pixels())
        .filter(|(p, q)| p != q)
        .count();
    assert_eq!(
        differing, 0,
        "the panned frame is the one drawn from scratch"
    );

    uninstall_with_blur(&mut f, &output);
}

/// A client asking for frost under one part of a magnified window gets none
/// while that part is well off the output, not frost over the rest of it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_client_blur_region_off_the_output_is_not_frosted() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene_under("magnified blur region", ZOOM_UP_TO_8)
    else {
        return;
    };
    let (client, surface) = map_frosted(&mut f);
    f.client(client)
        .set_blur_region(&surface, &[(0, 0, 100, 100)]);
    f.client(client).window(&surface).commit();
    f.double_roundtrip(client);

    view(&mut f, (0.0, 0.0), 4.0);
    let (_, frost) = live_frame_and_frost(&mut f, &output);
    assert_eq!(
        frost.len(),
        1,
        "with the region on the output it is frosted"
    );

    // The region's right edge is 800 output px left of the output.
    view(&mut f, (200.0, 0.0), 4.0);
    let (img, frost) = live_frame_and_frost(&mut f, &output);
    assert_eq!(frost, vec![], "no frost element");
    assert!(
        !frosted(&img, OUTPUT.0 / 4, OUTPUT.1 / 4),
        "the window shows no frost"
    );

    uninstall_with_blur(&mut f, &output);
}

/// Unmagnified, a window over the output's edge is frosted whole: a frost cut
/// to the output would sample the blur at another phase.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_unmagnified_window_over_the_edge_keeps_its_whole_frost() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene_under("unmagnified frost", "") else {
        return;
    };
    map_frosted(&mut f);
    // The window's right half is past the output's right edge.
    view(&mut f, (-650.0, -300.0), 1.0);

    let (_, frost) = live_frame_and_frost(&mut f, &output);
    assert_eq!(
        frost,
        vec![Rectangle::new(
            Point::from((1300, 600)),
            Size::from(WINDOW_PHYSICAL)
        )]
    );

    uninstall_with_blur(&mut f, &output);
}

/// Where a frosted window's frost, content and title bar are in a live frame.
struct FrostedParts {
    frost: Rectangle<i32, Physical>,
    content: Rectangle<i32, Physical>,
    bar: Option<Rectangle<i32, Physical>>,
}

/// The one frosted window's [`FrostedParts`] in `output`'s live frame at
/// `scale`.
fn frosted_parts(f: &mut Fixture, output: &Output, scale: f64) -> FrostedParts {
    use crate::render::OutputRenderElements as E;
    let mut backend = f
        .state()
        .backend
        .take()
        .expect("the fixture has a renderer");
    let elements = crate::render::compose_frame(f.state(), backend.renderer(), output, Vec::new());
    f.state().backend = Some(backend);
    let scale = Scale::from(scale);
    let (mut frost, mut content, mut bar) = (Vec::new(), Vec::new(), Vec::new());
    for element in &elements {
        match element {
            E::Blur(e) => frost.push(e.geometry(scale)),
            E::Window(e) => content.push(e.geometry(scale)),
            E::CsdWindow(e) => content.push(e.geometry(scale)),
            E::TrimmedDecoration(e) => bar.push(e.geometry(scale)),
            _ => {}
        }
    }
    assert!(
        frost.len() == 1 && content.len() == 1 && bar.len() <= 1,
        "test setup bug: one frosted window, {} frosts, {} surfaces, {} bars",
        frost.len(),
        content.len(),
        bar.len()
    );
    FrostedParts {
        frost: frost[0],
        content: content[0],
        bar: bar.first().copied(),
    }
}

/// Magnified with the camera off the whole canvas px, the frost lands where its
/// window is drawn: both come from the window's pre-zoom rect and one device-px
/// offset.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_window_off_the_grid_is_frosted_from_its_own_left_edge() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene_under("magnified frost edge", ZOOM_UP_TO_8)
    else {
        return;
    };
    map_frosted(&mut f);
    for camera_x in [0.6, 0.3] {
        view(&mut f, (camera_x, -10.0), 4.0);
        let parts = frosted_parts(&mut f, &output, SCALE);
        assert_eq!(
            parts.frost.loc.x, parts.content.loc.x,
            "camera {camera_x}: the frost and the window's left edges"
        );
    }

    uninstall_with_blur(&mut f, &output);
}

/// A camera a fraction off the whole canvas px on both axes, with the whole
/// frosted window in view at zoom 2.
const OFF_THE_GRID: (f64, f64) = (-50.3, -60.7);

/// At a fractional scale the frost covers the window edge for edge as it is
/// drawn, magnified off the grid.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_window_at_a_fractional_scale_is_frosted_edge_to_edge() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) =
        stripe_scene_scaled("fractional magnified frost", ZOOM_UP_TO_8, 1.5)
    else {
        return;
    };
    map_frosted(&mut f);
    view(&mut f, OFF_THE_GRID, 2.0);
    let parts = frosted_parts(&mut f, &output, 1.5);
    assert_eq!(parts.frost, parts.content);

    uninstall_with_blur(&mut f, &output);
}

/// Under a title bar the frost covers the bar band and the body together, as
/// they are drawn.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_titled_window_off_the_grid_is_frosted_from_its_bar_to_its_body() {
    let _gl = gl::lock();
    for scale in [2.0, 1.5] {
        let Some((mut f, output, _temp)) = stripe_scene_scaled(
            "magnified titled frost",
            &format!("decoration = \"server\"\n{ZOOM_UP_TO_8}"),
            scale,
        ) else {
            return;
        };
        map_frosted(&mut f);
        view(&mut f, OFF_THE_GRID, 2.0);
        let parts = frosted_parts(&mut f, &output, scale);
        let bar = parts
            .bar
            .expect("test setup bug: the window wears a title bar");
        let (frost, content) = (parts.frost, parts.content);
        assert_eq!(
            frost.loc,
            Point::from((content.loc.x, bar.loc.y)),
            "scale {scale}: the frost starts at the bar's top and the body's left"
        );
        // The frost element takes its size through the logical grid, a px off
        // at a fractional scale.
        let far = |r: Rectangle<i32, Physical>| r.loc + Point::from((r.size.w, r.size.h));
        let (frost_far, body_far) = (far(frost), far(content));
        assert!(
            (frost_far.x - body_far.x).abs() <= 1 && (frost_far.y - body_far.y).abs() <= 1,
            "scale {scale}: the frost ends at {frost_far:?}, the body at {body_far:?}"
        );

        uninstall_with_blur(&mut f, &output);
    }
}

/// Map the frosted window, its geometry `inner` logical px inset `margin` into
/// its surface as a client drawing its own shadow does, at canvas `at`.
fn map_frosted_with_margin(f: &mut Fixture, inner: (i32, i32), margin: i32, at: (i32, i32)) {
    let client = f.add_client();
    let logical = (inner.0 + 2 * margin, inner.1 + 2 * margin);
    let texels = (logical.0 * 2, logical.1 * 2);
    let pixels = super::render_pixels::solid_bgra(texels.0, texels.1, GHOST_BGRA, false);
    let window = f.client(client).create_window();
    let surface = window.surface.clone();
    window.set_app_id("frosted");
    window.commit();
    f.roundtrip(client);
    let window = f.client(client).window(&surface);
    window.set_size(logical.0 as u16, logical.1 as u16);
    window.set_geometry(margin, margin, inner.0, inner.1);
    window.attach_shm_buffer(texels, &pixels);
    window.ack_last_and_commit();
    f.double_roundtrip(client);
    let window = super::window_by_app_id(f, "frosted").unwrap();
    view(f, (0.0, 0.0), 1.0);
    f.state().map_window(window, at, false);
    super::tick_until_settled(f);
}

/// Undecorated, a window's surface is drawn unclipped from the whole pre-zoom
/// px it is placed on, and at 1.5 its geometry sits a half px past that inside
/// it. Magnified, the frost covers the geometry where the surface puts it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_magnified_undecorated_window_is_frosted_where_its_surface_puts_its_geometry() {
    const INNER: (i32, i32) = (40, 30);
    const MARGIN: i32 = 23;
    const SCALE_1_5: f64 = 1.5;
    const ZOOM: f64 = 8.0;
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene_scaled(
        "magnified undecorated frost",
        &format!("decoration = \"none\"\n{ZOOM_UP_TO_8}"),
        SCALE_1_5,
    ) else {
        return;
    };
    map_frosted_with_margin(&mut f, INNER, MARGIN, (60, 40));
    view(&mut f, (0.0, 0.0), ZOOM);
    let parts = frosted_parts(&mut f, &output, SCALE_1_5);
    let device = |logical: i32| (f64::from(logical) * SCALE_1_5 * ZOOM) as i32;
    assert_eq!(
        parts.frost,
        Rectangle::new(
            parts.content.loc + Point::from((device(MARGIN), device(MARGIN))),
            Size::from((device(INNER.0), device(INNER.1)))
        )
    );

    uninstall_with_blur(&mut f, &output);
}

/// A zoom anchored on a magnified window's rounded corner keeps that corner in
/// the same place and its frost clipped to the same output-sized slice, while
/// the corner itself grows with the zoom. The frost must be cut to the corner
/// the window has at the new zoom, as it is drawn from scratch there.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_zoom_on_a_magnified_rounded_corner_recuts_its_frost() {
    let _gl = gl::lock();
    let Some((mut f, output, _temp)) = stripe_scene_under(
        "magnified frost corner zoom",
        &format!("corner_radius = 30\n{ZOOM_UP_TO_8}"),
    ) else {
        return;
    };
    map_frosted(&mut f);
    // At scale 2 the window's top-left corner lands at (40, 40) both times:
    // 5 canvas px in at zoom 4, 10/3 at zoom 6.
    view(&mut f, (-5.0, -5.0), 4.0);
    // A new frost re-captures its mask for its first few frames whatever the
    // view; past them, only a stale mask is.
    let mut before = Vec::new();
    for _ in 0..3 {
        before = live_frame_and_frost(&mut f, &output).1;
    }
    view(&mut f, (-10.0 / 3.0, -10.0 / 3.0), 6.0);
    let (zoomed, after) = live_frame_and_frost(&mut f, &output);
    assert_eq!(
        (before.len(), after.len()),
        (1, 1),
        "test setup bug: the window is frosted"
    );
    assert_eq!(
        before[0], after[0],
        "test setup bug: the frost keeps its slice through the zoom"
    );

    f.state().render.blur_cache.clear();
    let (fresh, _) = live_frame_and_frost(&mut f, &output);
    // On the corner's diagonal, past zoom 6's arc (360 px) and inside zoom 4's
    // (240 px).
    assert!(
        !frosted(&fresh, 125, 125),
        "the corner is cut out of the frost"
    );
    assert!(frosted(&fresh, 400, 400), "the window is frosted");
    let differing = zoomed
        .pixels()
        .zip(fresh.pixels())
        .filter(|(p, q)| p != q)
        .count();
    assert_eq!(
        differing, 0,
        "the zoomed frame is the one drawn from scratch"
    );

    uninstall_with_blur(&mut f, &output);
}

/// Centre of the frost over a flat dusty red, with the given `blur_vibrancy`.
fn frost_over_dusty_red(vibrancy: f64) -> Option<[u8; 4]> {
    let _gl = gl::lock();
    let renderer = gl::surfaceless_renderer("blur vibrancy")?;
    let temp = TempDir::new();
    let shader = temp.path().join("dusty_red.glsl");
    std::fs::write(
        &shader,
        "precision highp float;\nvarying vec2 v_coords;\n\
         void main() { gl_FragColor = vec4(0.6, 0.4, 0.4, 1.0); }\n",
    )
    .unwrap();

    let toml = config_toml(shader.to_str().unwrap(), 4, 1.5).replace(
        "animate_blur_fps = 0\n",
        &format!("animate_blur_fps = 0\nblur_vibrancy = {vibrancy:.1}\n"),
    );
    let mut f = Fixture::with_config(super::config(&toml));
    let output = f.add_output_scaled(1, (OUTPUT.0 as u16, OUTPUT.1 as u16), SCALE);
    install_with_blur(&mut f, renderer);

    let client = f.add_client();
    let pixels =
        super::render_pixels::solid_bgra(WINDOW_PHYSICAL.0, WINDOW_PHYSICAL.1, GHOST_BGRA, false);
    super::map_window_shm(
        &mut f,
        client,
        "frosted",
        WINDOW_LOGICAL,
        WINDOW_PHYSICAL,
        &pixels,
    );
    super::tick_until_settled(&mut f);

    let img = live_frame(&mut f, &output);
    let centre = img.get_pixel(OUTPUT.0 / 2, OUTPUT.1 / 2).0;
    uninstall_with_blur(&mut f, &output);
    Some(centre)
}

fn saturation(p: [u8; 4]) -> i32 {
    let (r, g, b) = (p[0] as i32, p[1] as i32, p[2] as i32);
    r.max(g).max(b) - r.min(g).min(b)
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn vibrancy_deepens_the_colour_behind_the_frost() {
    let Some(neutral) = frost_over_dusty_red(1.0) else {
        return;
    };
    let vivid = frost_over_dusty_red(2.0).expect("the renderer came up once");

    assert!(
        (48..=54).contains(&saturation(neutral)),
        "vibrancy 1 leaves the colour as it is: {neutral:?}"
    );
    assert!(
        saturation(vivid) >= 2 * saturation(neutral) - 6,
        "vibrancy 2 doubles the saturation: {vivid:?} against {neutral:?}"
    );
}

/// One live frame of the frosted window over a backdrop that brightens from
/// black to white across the 160 px ending 140 px into the window, with the
/// given `blur_refraction`.
fn frost_over_a_ramp(refraction: f64) -> Option<RgbaImage> {
    let _gl = gl::lock();
    let renderer = gl::surfaceless_renderer("blur refraction")?;
    let temp = TempDir::new();
    let shader = temp.path().join("ramp.glsl");
    let left = (OUTPUT.0 as i32 - WINDOW_PHYSICAL.0) / 2;
    std::fs::write(
        &shader,
        format!(
            "precision highp float;\nvarying vec2 v_coords;\n\
             void main() {{ float v = clamp((v_coords.x * {w}.0 - {start}.0) / 160.0, 0.0, 1.0); \
             gl_FragColor = vec4(v, v, v, 1.0); }}\n",
            w = OUTPUT.0,
            start = left - 20,
        ),
    )
    .unwrap();

    let toml = config_toml(shader.to_str().unwrap(), 4, 1.5).replace(
        "animate_blur_fps = 0\n",
        &format!("animate_blur_fps = 0\nblur_refraction = {refraction:.1}\n"),
    );
    let mut f = Fixture::with_config(super::config(&toml));
    let output = f.add_output_scaled(1, (OUTPUT.0 as u16, OUTPUT.1 as u16), SCALE);
    install_with_blur(&mut f, renderer);

    let client = f.add_client();
    let pixels =
        super::render_pixels::solid_bgra(WINDOW_PHYSICAL.0, WINDOW_PHYSICAL.1, GHOST_BGRA, false);
    super::map_window_shm(
        &mut f,
        client,
        "frosted",
        WINDOW_LOGICAL,
        WINDOW_PHYSICAL,
        &pixels,
    );
    super::tick_until_settled(&mut f);

    let img = live_frame(&mut f, &output);
    uninstall_with_blur(&mut f, &output);
    Some(img)
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn refraction_bends_the_backdrop_inward_at_the_edge() {
    let Some(flat) = frost_over_a_ramp(0.0) else {
        return;
    };
    let bent = frost_over_a_ramp(10.0).expect("the renderer came up once");

    let edge_x = (OUTPUT.0 - WINDOW_PHYSICAL.0 as u32) / 2 + 2;
    let (cx, y) = (OUTPUT.0 / 2, OUTPUT.1 / 2);
    let (flat_edge, bent_edge) = (luma(&flat, edge_x, y), luma(&bent, edge_x, y));

    assert!(
        bent_edge - flat_edge >= 8,
        "the edge shows the brighter backdrop from further in: {bent_edge} against {flat_edge}"
    );
    assert_eq!(
        luma(&bent, cx, y),
        luma(&flat, cx, y),
        "the middle of the frost is left as it is"
    );
}
