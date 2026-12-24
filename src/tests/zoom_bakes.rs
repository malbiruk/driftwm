//! The offscreen pictures a close fade and a resize crossfade are baked into:
//! sized for the detail the window has, not for a magnified view, and never
//! past what the renderer can allocate.
//!
//! The renderer scenarios are `#[ignore]`d like the other GL scenarios; each
//! takes [`gl::lock`] first.

use smithay::utils::{Point, Rectangle, Size};
use wayland_client::protocol::wl_surface::WlSurface;

use driftwm::canvas::CanvasRect;

use crate::state::StageWindow;
use crate::state::window_animation::{AnimSpace, ContentPolicy, GeometryRole};

use super::client::ClientId;
use super::render_pixels::solid_bgra;
use super::sharp_zoom;
use super::{
    Fixture, canvas_loc, config, gl, map_window, map_window_shm, park_view, tick_until_settled,
    window_by_app_id,
};

const PAINT: [u8; 4] = [0x30, 0x60, 0xC0, 0xFF];
const SCALE: f64 = 2.0;

/// A fixture under `toml` with a renderer and one output at [`SCALE`], 800 x
/// 600 logical. `None` when this machine has no EGL.
fn scaled_scene(toml: &str, what: &str) -> Option<Fixture> {
    let renderer = gl::surfaceless_renderer(what)?;
    let mut f = Fixture::with_config(config(toml));
    f.skip_baseline_check();
    f.add_output_scaled(1, (1600, 1200), SCALE);
    gl::install(&mut f, renderer);
    Some(f)
}

/// One texel per logical px: what the window holds is the same at every
/// output scale, so a bake is measured against the output scale alone.
fn map_painted(f: &mut Fixture, id: ClientId, app_id: &str, size: (u16, u16)) -> WlSurface {
    let texels = (i32::from(size.0), i32::from(size.1));
    let pixels = solid_bgra(texels.0, texels.1, PAINT, false);
    map_window_shm(f, id, app_id, size, texels, &pixels)
}

/// [`map_painted`], then moved to `(20, 20)` under a view parked at `zoom`
/// that shows it.
fn map_painted_in_view(
    f: &mut Fixture,
    app_id: &str,
    size: (u16, u16),
    zoom: f64,
) -> (ClientId, WlSurface, StageWindow) {
    let id = f.add_client();
    let surface = map_painted(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    park_view(f, Point::from((0.0, 0.0)), zoom);
    f.state().update_output_from_camera();
    f.state().map_window(window.clone(), (20, 20), false);
    tick_until_settled(f);
    (id, surface, StageWindow::Client(window))
}

/// Ack the last configure and commit a painted buffer at the size it asked
/// for.
fn adopt_painted(f: &mut Fixture, id: ClientId, surface: &WlSurface) {
    f.double_roundtrip(id);
    let (w, h) = f
        .client(id)
        .window(surface)
        .configures_received
        .last()
        .unwrap()
        .1
        .size;
    let pixels = solid_bgra(w, h, PAINT, false);
    let window = f.client(id).window(surface);
    window.set_size(w as u16, h as u16);
    window.attach_shm_buffer((w, h), &pixels);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
}

/// The texel size of the crossfade `window`'s last commit started.
fn crossfade_texels(f: &mut Fixture, window: &StageWindow) -> Size<i32, smithay::utils::Physical> {
    let id = f.state().stage.id_of(window).unwrap();
    f.state()
        .resize_crossfades
        .get(&id)
        .expect("the resize crossfades from the old picture")
        .texels()
}

fn texture_limit(f: &mut Fixture) -> i32 {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let limit = crate::render::max_texture_size(backend.renderer()).unwrap_or(i32::MAX);
    f.state().backend = Some(backend);
    limit
}

/// Close `surface`'s window and say whether it fades out.
fn closes_with_a_fade(f: &mut Fixture, id: ClientId, surface: &WlSurface) -> bool {
    f.client(id).window(surface).destroy();
    f.roundtrip(id);
    for _ in 0..2 {
        f.state().tick_window_animations(super::TICK);
    }
    f.state().closing_snapshots.len() == 1
}

/// A window entering fullscreen from zoom 4 grows out of its on-screen size at
/// that zoom, four times its own. The old picture is the client's buffer
/// stretched by the zoom, so its crossfade is baked at the output scale: one
/// texel per output px of the window's own size, not sixteen.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_fullscreen_entered_from_a_magnified_view_bakes_its_crossfade_at_the_output_scale() {
    let _gl = gl::lock();
    let Some(mut f) = scaled_scene("[zoom]\nmax = 4\n", "magnified fullscreen entry bake") else {
        return;
    };
    let (id, surface, window) = map_painted_in_view(&mut f, "fs", (150, 100), 4.0);
    let eid = f.state().stage.id_of(&window).unwrap();

    f.client(id).window(&surface).set_fullscreen(None);
    f.double_roundtrip(id);
    assert!(
        f.state().window_animations.start_held(eid),
        "test setup bug: the entry holds the old picture"
    );
    let seed = f
        .state()
        .window_animations
        .geometry_visual_rect(eid)
        .unwrap();
    assert_eq!(
        (seed.size.w, seed.size.h),
        (600.0, 400.0),
        "test setup bug: the entry grows from the window's size at zoom 4"
    );
    adopt_painted(&mut f, id, &surface);

    assert_eq!(crossfade_texels(&mut f, &window), Size::from((300, 200)));
    gl::uninstall(&mut f);
}

/// A compositor resize at zoom 4 bakes the old picture at the output scale:
/// magnified, more texels would only repeat the client's own.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_resize_in_a_magnified_view_bakes_its_crossfade_at_the_output_scale() {
    let _gl = gl::lock();
    let Some(mut f) = scaled_scene("[zoom]\nmax = 4\n", "magnified resize bake") else {
        return;
    };
    let (id, surface, window) = map_painted_in_view(&mut f, "r", (150, 100), 4.0);
    let eid = f.state().stage.id_of(&window).unwrap();

    f.state().resize_element_to(
        &window,
        Size::from((200, 150)),
        canvas_loc(Point::from((20, 20))),
        false,
        None,
    );
    assert!(
        f.state().window_animations.start_held(eid),
        "test setup bug: the resize holds the old picture"
    );
    adopt_painted(&mut f, id, &surface);

    assert_eq!(crossfade_texels(&mut f, &window), Size::from((300, 200)));
    gl::uninstall(&mut f);
}

/// A window closed at zoom 8 still fades out. Baked for the zoom, its picture
/// would be wider than any texture the renderer allocates.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_wide_window_closed_at_zoom_8_still_fades_out() {
    let _gl = gl::lock();
    let Some(mut f) = scaled_scene("[zoom]\nmax = 8\n", "magnified close bake") else {
        return;
    };
    let limit = f64::from(texture_limit(&mut f));
    let width: u16 = 2100;
    assert!(
        f64::from(width) * SCALE * 8.0 > limit && f64::from(width) * SCALE * 2.0 < limit,
        "test setup bug: baked for zoom 8 the window is wider than the limit {limit}"
    );
    let (id, surface, _) = map_painted_in_view(&mut f, "c", (width, 100), 8.0);

    assert!(closes_with_a_fade(&mut f, id, &surface));
    gl::uninstall(&mut f);
}

/// A window wider than the renderer's texture limit at the output scale still
/// fades out when it closes: the bake drops to a scale that fits.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_too_wide_to_bake_at_the_output_scale_still_fades_out() {
    let _gl = gl::lock();
    let Some(mut f) = scaled_scene("", "oversized close bake") else {
        return;
    };
    let limit = texture_limit(&mut f);
    let width = u16::try_from(limit / 2 + 64).expect("the limit fits a window");
    let (id, surface, _) = map_painted_in_view(&mut f, "c", (width, 50), 1.0);

    assert!(closes_with_a_fade(&mut f, id, &surface));
    gl::uninstall(&mut f);
}

/// A fullscreen exit into a magnified view draws the old picture shrunk by
/// the zoom before the zoom magnifies it, so its bake stays at one texel per
/// drawn pixel. Capping the zoom alone would shrink it once more.
#[test]
fn a_fullscreen_exit_into_a_magnified_view_bakes_one_texel_per_drawn_pixel() {
    for scale in [1.0, 1.5, 2.0] {
        for zoom in [2.0, 4.0, 8.0] {
            let mut f = Fixture::with_config(config("[zoom]\nmax = 8\n"));
            let output = f.add_output(1, (1920, 1080));
            output.change_current_state(
                None,
                None,
                Some(smithay::output::Scale::Fractional(scale)),
                None,
            );
            let id = f.add_client();
            map_window(&mut f, id, "a", (800, 600));
            let window = window_by_app_id(&mut f, "a").unwrap();
            park_view(&mut f, Point::from((0.0, 0.0)), zoom);
            f.state().update_output_from_camera();
            f.state().map_window(window.clone(), (20, 20), false);
            tick_until_settled(&mut f);
            let eid = f.state().stage.id_of(&window).unwrap();

            // The captured picture is the fullscreen buffer (one viewport),
            // frozen on a canvas rect of `viewport / zoom`.
            let captured = crate::state::output_logical_size(&output);
            let seed = Rectangle::new(
                Point::from((20.0, 20.0)),
                Size::from((captured.w as f64 / zoom, captured.h as f64 / zoom)),
            );
            f.state().begin_geometry_animation_seeded(
                &window,
                seed,
                AnimSpace::Canvas,
                Some(Size::from((800, 600))),
                GeometryRole::FullscreenExit {
                    output: output.name(),
                },
                ContentPolicy::Cap,
                None,
            );

            let visual = f
                .state()
                .window_animations
                .geometry_visual_rect(eid)
                .expect("the exit seeded a frozen entry");
            let texels = captured.w as f64 * f.state().resize_bake_scale(&window, eid, captured);
            let drawn = visual.size.w * zoom * scale;
            assert!(
                (texels / drawn - 1.0).abs() < 1e-6,
                "scale {scale}, zoom {zoom}: baked {texels:.0} texels for {drawn:.0} \
                 drawn px"
            );
        }
    }
}

/// A close above zoom 1 bakes at the output scale for a window told no sharp
/// scale: at scale 2 and zoom 4 that is 2, and at scale 1 it is 1.
#[test]
fn a_magnified_close_bakes_at_the_output_scale() {
    for (scale, expected) in [(2.0, 2.0), (1.0, 1.0)] {
        let mut f = Fixture::with_config(config("[zoom]\nmax = 4\n"));
        let output = f.add_output(1, (1920, 1080));
        output.change_current_state(
            None,
            None,
            Some(smithay::output::Scale::Fractional(scale)),
            None,
        );
        let id = f.add_client();
        map_window(&mut f, id, "a", (400, 300));
        let window = window_by_app_id(&mut f, "a").unwrap();
        park_view(&mut f, Point::from((0.0, 0.0)), 4.0);
        f.state().update_output_from_camera();
        let rect = Rectangle::new(Point::from((20, 20)), Size::from((400, 300))).to_f64();
        assert_eq!(
            f.state().flatten_scale_for_canvas_rect(&window, rect),
            expected,
            "scale {scale}"
        );
    }
}

/// A window wider than the renderer's texture limit at the output scale still
/// crossfades its resize, corner-clipped or bare: the bake drops to a scale
/// that fits.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_too_wide_to_bake_at_the_output_scale_still_crossfades_its_resize() {
    let _gl = gl::lock();
    for toml in [
        "",
        "[[window_rules]]\napp_id = \"r\"\ndecoration = \"none\"\n",
    ] {
        let Some(mut f) = scaled_scene(toml, "oversized resize bake") else {
            return;
        };
        let limit = texture_limit(&mut f);
        let width = u16::try_from(limit / 2 + 64).expect("the limit fits a window");
        let (id, surface, window) = map_painted_in_view(&mut f, "r", (width, 50), 1.0);
        let eid = f.state().stage.id_of(&window).unwrap();

        f.state().resize_element_to(
            &window,
            Size::from((i32::from(width) - 100, 80)),
            canvas_loc(Point::from((20, 20))),
            false,
            None,
        );
        assert!(
            f.state().window_animations.start_held(eid),
            "test setup bug: the resize holds the old picture"
        );
        adopt_painted(&mut f, id, &surface);

        let texels = crossfade_texels(&mut f, &window);
        assert!(
            texels.w <= limit,
            "{toml:?}: baked {texels:?} past the limit {limit}"
        );
        gl::uninstall(&mut f);
    }
}

/// A bordered window just too wide to bake at the output scale still fades
/// out. The border reaches further in logical px as the bake scale drops: at
/// scale 2 a 3 px border reaches 4 px out, at about 1.2 it reaches 5, so the
/// scale that fits the picture at the first reach leaves it a few texels over
/// the limit at the second.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_bordered_window_too_wide_to_bake_at_the_output_scale_still_fades_out() {
    let _gl = gl::lock();
    let toml = "[decorations]\n\
        default_mode = \"client\"\n\
        border_width = 3\n\
        shadow = false\n";
    let Some(mut f) = scaled_scene(toml, "oversized bordered close bake") else {
        return;
    };
    let limit = texture_limit(&mut f);
    // The picture is the window and 4 px a side at scale 2; fitting it scales
    // the bake down to about 1.2.
    let width = (f64::from(limit) / 1.2).round() as i32 - 8;
    let width = u16::try_from(width).expect("the limit fits a window");
    let (id, surface, _) = map_painted_in_view(&mut f, "c", (width, 50), 1.0);

    assert!(closes_with_a_fade(&mut f, id, &surface));
    gl::uninstall(&mut f);
}

/// A fixture whose one output is 1920 x 1080 at `scale`, and a 400 x 300
/// window mapped at `(20, 20)`. The output's view is left to the caller.
fn window_on_a_scaled_output(scale: f64) -> (Fixture, smithay::output::Output, StageWindow) {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 8\n"));
    let output = f.add_output(1, (1920, 1080));
    output.change_current_state(
        None,
        None,
        Some(smithay::output::Scale::Fractional(scale)),
        None,
    );
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    f.state().map_window(window.clone(), (20, 20), false);
    tick_until_settled(&mut f);
    (f, output, StageWindow::Client(window))
}

/// Set `output`'s view directly, past any flight a map armed.
fn set_view(output: &smithay::output::Output, zoom: f64) {
    let mut os = crate::state::output_state(output);
    os.camera = Point::from((0.0, 0.0));
    os.zoom = zoom;
}

/// A compositor resize bakes the old picture of a window told no sharp scale at
/// the output scale at every zoom above 1, not at the scale the zoom draws it at.
#[test]
fn a_magnified_resize_bakes_at_the_output_scale_across_the_range() {
    for scale in [1.0, 1.5, 2.0] {
        for zoom in [2.0, 4.0, 8.0] {
            let (mut f, output, window) = window_on_a_scaled_output(scale);
            set_view(&output, zoom);
            let eid = f.state().stage.id_of(&window).unwrap();
            let captured = window.geometry().size;

            f.state().resize_element_to(
                &window,
                Size::from((500, 350)),
                canvas_loc(Point::from((20, 20))),
                false,
                None,
            );
            assert!(
                f.state().window_animations.start_held(eid),
                "test setup bug: the resize holds the old picture"
            );
            let StageWindow::Client(client) = &window else {
                unreachable!("mapped as a client window");
            };
            assert_eq!(
                f.state().resize_bake_scale(client, eid, captured),
                scale,
                "scale {scale}, zoom {zoom}"
            );
        }
    }
}

/// A window on two outputs bakes as finely as the finer of them draws it, but
/// no finer than the larger output scale: magnified 4 times on a scale-1 output
/// and shrunk to half on a scale-2 one, that is 2.
#[test]
fn a_window_on_two_outputs_bakes_at_the_finest_output_scale_it_is_drawn_at() {
    let (mut f, magnified, window) = window_on_a_scaled_output(1.0);
    let shrunk = f.add_output(2, (1920, 1080));
    shrunk.change_current_state(
        None,
        None,
        Some(smithay::output::Scale::Fractional(2.0)),
        None,
    );
    set_view(&magnified, 4.0);
    set_view(&shrunk, 0.5);
    let eid = f.state().stage.id_of(&window).unwrap();
    let rect = Rectangle::new(Point::from((20, 20)), window.geometry().size).to_f64();

    let StageWindow::Client(client) = &window else {
        unreachable!("mapped as a client window");
    };
    assert_eq!(
        f.state().flatten_scale_for_canvas_rect(client, rect),
        2.0,
        "close"
    );
    assert_eq!(
        f.state()
            .resize_bake_scale(client, eid, window.geometry().size),
        2.0,
        "resize"
    );
}

/// A pinned window draws at zoom 1 on its output, so it bakes at the output
/// scale whatever the zoom: not finer when magnified, not coarser when not.
#[test]
fn a_pinned_window_bakes_at_its_output_scale_at_any_zoom() {
    for zoom in [4.0, 0.5] {
        let (mut f, output, window) = window_on_a_scaled_output(2.0);
        set_view(&output, zoom);
        let site = driftwm::stage::PinnedSite {
            output: output.name(),
            screen_pos: Point::from((100, 100)),
            edge: None,
            limited: None,
        };
        f.state().stage.set_pin(&window, site);
        f.state().update_output_from_camera();
        let eid = f.state().stage.id_of(&window).unwrap();

        let StageWindow::Client(client) = &window else {
            unreachable!("mapped as a client window");
        };
        assert_eq!(
            f.state()
                .resize_bake_scale(client, eid, window.geometry().size),
            2.0,
            "zoom {zoom}"
        );
    }
}

/// What a close and a compositor resize of `app_id`'s window bake at, with
/// nothing in flight: `(close, resize)`.
pub(super) fn bake_scales(f: &mut Fixture, app_id: &str) -> (f64, f64) {
    let window = window_by_app_id(f, app_id).unwrap();
    let eid = f.state().stage.id_of(&window).unwrap();
    let size = window.geometry().size;
    let loc = f.state().stage.position_of(&window).unwrap();
    let rect = CanvasRect::new(loc, size).to_f64();
    (
        f.state().flatten_scale_for_canvas_rect(&window, rect),
        f.state().resize_bake_scale(&window, eid, size),
    )
}

/// A window told a sharp scale was asked for a buffer that fine, so it bakes
/// as finely as it is drawn up to that scale: on a scale-1 output it holds 2
/// at a 150% rest and bakes at 1.5, and at a 200% rest bakes at 2.
#[test]
fn a_sharp_window_bakes_as_finely_as_it_is_drawn_up_to_its_sharp_scale() {
    let (mut f, output, id) = sharp_zoom::fixture(1.0);
    let surface = sharp_zoom::centred(&mut f, id, "app");

    let bakes = [1.5, 2.0].map(|zoom| {
        sharp_zoom::rest_at(&mut f, &output, id, zoom);
        bake_scales(&mut f, "app")
    });

    assert_eq!(
        sharp_zoom::scales(&mut f, id, &surface),
        [120, 240],
        "test setup bug: the window is told 2"
    );
    assert_eq!(bakes, [(1.5, 1.5), (2.0, 2.0)]);
}

/// A client drawing at 2x on a 1.5x output that was never told a sharp scale
/// bakes at the output scale, its buffer's density notwithstanding: here the
/// view is zoomed to 200% and has not come to rest.
#[test]
fn a_2x_client_never_told_a_sharp_scale_bakes_at_the_output_scale() {
    let (mut f, output, id) = sharp_zoom::fixture(1.5);
    let pixels = solid_bgra(800, 600, PAINT, false);
    let surface = map_window_shm(&mut f, id, "app", (400, 300), (800, 600), &pixels);
    sharp_zoom::place(&mut f, "app", (-200, -150));
    f.client(id).get_fractional_scale(&surface);
    f.double_roundtrip(id);

    sharp_zoom::zoom_to(&mut f, &output, 2.0);
    f.double_roundtrip(id);

    assert_eq!(
        sharp_zoom::scales(&mut f, id, &surface),
        [180],
        "test setup bug: the window is told plain"
    );
    assert_eq!(bake_scales(&mut f, "app"), (1.5, 1.5));
}

/// A pinned window is drawn at zoom 1, so it bakes at its output scale even
/// while it still holds the sharp scale it was told before the pin.
#[test]
fn a_sharp_window_pinned_bakes_at_its_output_scale() {
    let (mut f, output, id) = sharp_zoom::fixture(1.0);
    let surface = sharp_zoom::centred(&mut f, id, "app");
    sharp_zoom::rest_at(&mut f, &output, id, 2.0);
    let window = window_by_app_id(&mut f, "app").unwrap();
    let site = driftwm::stage::PinnedSite {
        output: output.name(),
        screen_pos: Point::from((100, 100)),
        edge: None,
        limited: None,
    };
    f.state().stage.set_pin(&window, site);
    let eid = f.state().stage.id_of(&window).unwrap();

    assert_eq!(
        sharp_zoom::scales(&mut f, id, &surface),
        [120, 240],
        "test setup bug: the window holds 2"
    );
    assert_eq!(
        f.state()
            .resize_bake_scale(&window, eid, window.geometry().size),
        1.0
    );
}

/// The texture guard bounds the sharp scale a window holds, and so its bake:
/// a 1000 px window resting at 200% on a scale-2 output under a 3000 px limit
/// holds 3, not 4, and bakes at 3 although it is drawn at 4.
#[test]
fn a_sharp_windows_bake_stays_within_the_texture_limit() {
    let (mut f, output, id) = sharp_zoom::fixture(2.0);
    let surface = sharp_zoom::window_sized(&mut f, id, "wide", (-500, -150), (1000, 300));
    f.state().set_texture_limit(3000);
    sharp_zoom::rest_at(&mut f, &output, id, 2.0);

    assert_eq!(
        sharp_zoom::scales(&mut f, id, &surface),
        [240, 360],
        "test setup bug: the guard lowers the window to 3"
    );
    assert_eq!(bake_scales(&mut f, "wide"), (3.0, 3.0));
}
