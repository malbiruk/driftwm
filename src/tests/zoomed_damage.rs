//! Idle-frame damage of a real window drawn through the compositor's own
//! element path and smithay's damage tracker, on a surfaceless GL context.
//!
//! The tracker skips what an element declares opaque, so an opaque region
//! larger than the pixels really covered leaves stale ones behind. The
//! scenarios at the end draw a window moving or resizing over another through
//! one tracker and one buffer, as a backend does, and compare each frame with a
//! full redraw of the same elements.
//!
//! `#[ignore]`d out of the default lane (needs Mesa's surfaceless EGL,
//! self-skipping when that is missing); each scenario takes [`gl::lock`] first.

use image::RgbaImage;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
use smithay::output::Output;
use smithay::utils::{Logical, Physical, Point, Rectangle, Size, Transform};
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::ClientId;
use super::{Fixture, PositionOfI32, gl, map_window, window_by_app_id};

const OUTPUT: (i32, i32) = (1920, 1080);
const WINDOW: (u16, u16) = (400, 300);

/// Nothing opaque sits beneath the window, so its own opaque regions, rounded
/// corner bands included, are the only ones the tracker sees. The radius is pinned
/// because the band height follows it: a changed default could stop the bands
/// collapsing at the zoom under test and leave nothing to catch. The shadow is off
/// so it can't add damage of its own.
const CONFIG: &str = r#"
[background]
type = "none"

[decorations]
corner_radius = 10
shadow = false
"#;

fn compose(f: &mut Fixture, output: &Output) -> Vec<crate::render::OutputRenderElements> {
    let mut backend = f
        .state()
        .backend
        .take()
        .expect("the fixture has a renderer");
    let elements = crate::render::compose_frame(f.state(), backend.renderer(), output, Vec::new());
    f.state().backend = Some(backend);
    elements
}

/// A fixture with `renderer` installed and an opaque window mapped, the view
/// parked at `zoom` with the window centred, then moved by `camera_shift`
/// canvas px.
fn opaque_window_in_view(
    renderer: GlesRenderer,
    zoom: f64,
    camera_shift: f64,
) -> (Fixture, Output) {
    let mut f = Fixture::with_config(super::config(CONFIG));
    let output = f.add_output(1, (OUTPUT.0 as u16, OUTPUT.1 as u16));
    gl::install(&mut f, renderer);

    let client = f.add_client();
    let surface = map_window(&mut f, client, "opaque", WINDOW);
    f.client(client)
        .set_opaque_region(&surface, &[(0, 0, WINDOW.0 as i32, WINDOW.1 as i32)]);
    // smithay rebuilds a surface's opaque regions only when a new buffer arrives.
    let window = f.client(client).window(&surface);
    window.attach_new_buffer();
    window.commit();
    f.roundtrip(client);
    super::tick_until_settled(&mut f);

    let window = window_by_app_id(&mut f, "opaque").expect("the window mapped");
    let loc = f
        .state()
        .stage
        .position_of_i32(&window)
        .expect("on the stage");
    let centre = Point::<f64, Logical>::from((
        f64::from(loc.x) + f64::from(WINDOW.0) / 2.0,
        f64::from(loc.y) + f64::from(WINDOW.1) / 2.0,
    ));
    f.state().with_output_state(|os| {
        os.zoom = zoom;
        os.zoom_target = None;
        os.camera = Point::from((
            centre.x - f64::from(OUTPUT.0) / 2.0 / zoom + camera_shift,
            centre.y - f64::from(OUTPUT.1) / 2.0 / zoom + camera_shift,
        ));
        os.camera_target = None;
    });
    (f, output)
}

fn teardown(mut f: Fixture, output: &Output) {
    let name = output.name();
    f.state().render.remove_output(&name);
    gl::uninstall(&mut f);
}

fn has_csd_window(elements: &[crate::render::OutputRenderElements]) -> bool {
    elements
        .iter()
        .any(|element| matches!(element, crate::render::OutputRenderElements::CsdWindow(_)))
}

/// Map an opaque window, park the view at `zoom` with the window centred, and
/// draw an age-0 frame followed by an idle age-1 frame. Returns the idle frame's
/// damage rects and whether the window's content was composed as a plain
/// `CsdWindow`: an animated one reports no opaque regions, so there would be no
/// band to re-damage and an empty result would prove nothing.
fn damage_of_two_frames(
    renderer: GlesRenderer,
    zoom: f64,
) -> (Vec<Rectangle<i32, Physical>>, bool) {
    let (mut f, output) = opaque_window_in_view(renderer, zoom, 0.0);

    let elements = compose(&mut f, &output);
    let mut tracker = OutputDamageTracker::new(OUTPUT, 1.0, Transform::Normal);
    let mut rects = Vec::new();
    tracker.damage_output(0, &elements).unwrap();
    if let (Some(idle), _) = tracker.damage_output(1, &elements).unwrap() {
        rects.extend(idle.iter().copied());
    }
    let has_csd_window = has_csd_window(&elements);

    drop(elements);
    teardown(f, &output);
    (rects, has_csd_window)
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_idle_frame_has_no_damage_at_full_zoom() {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("zoomed damage") else {
        return;
    };

    let (idle_damage, has_csd_window) = damage_of_two_frames(renderer, 1.0);

    assert!(has_csd_window, "no unanimated CsdWindow was composed");
    assert_eq!(idle_damage, vec![]);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_idle_frame_has_no_damage_when_zoom_collapses_the_corner_bands() {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("zoomed damage") else {
        return;
    };

    let (idle_damage, has_csd_window) = damage_of_two_frames(renderer, 0.1);

    assert!(has_csd_window, "no unanimated CsdWindow was composed");
    assert_eq!(idle_damage, vec![]);
}

/// Magnified with the camera off the whole canvas px, each frame moves the
/// window by a device-px offset. Two frames composed apart over an idle view
/// carry the same one, so the second damages nothing.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_idle_magnified_frame_off_the_grid_has_no_damage() {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("zoomed damage") else {
        return;
    };
    let (mut f, output) = opaque_window_in_view(renderer, 4.0, 0.3);

    let first = compose(&mut f, &output);
    let idle = compose(&mut f, &output);
    let mut tracker = OutputDamageTracker::new(OUTPUT, 1.0, Transform::Normal);
    tracker.damage_output(0, &first).unwrap();
    let (damage, _) = tracker.damage_output(1, &idle).unwrap();
    let has_csd_window = has_csd_window(&idle);

    drop((first, idle));
    teardown(f, &output);
    assert!(has_csd_window, "no unanimated CsdWindow was composed");
    assert_eq!(damage, None);
}

/// Opaque, non-uniform content, so a pixel left behind or drawn twice differs
/// from the one that belongs there. `seed` tells two windows' contents apart.
fn pattern(w: i32, h: i32, seed: u8) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let (x, y) = (x as u8, y as u8);
            buf[i..i + 4].copy_from_slice(&[
                x.wrapping_mul(3).wrapping_add(seed),
                y.wrapping_mul(5),
                seed.wrapping_mul(7),
                255,
            ]);
        }
    }
    buf
}

/// [`pattern`] with the corners cut away to transparency, as a client that
/// draws its own rounded window does.
fn client_rounded(w: i32, h: i32, seed: u8) -> Vec<u8> {
    let mut buf = pattern(w, h, seed);
    let r = CLIENT_RADIUS;
    for y in 0..h {
        for x in 0..w {
            let dx = (r - 1 - x).max(x - (w - r)).max(0);
            let dy = (r - 1 - y).max(y - (h - r)).max(0);
            if dx * dx + dy * dy >= r * r {
                let i = ((y * w + x) * 4) as usize;
                buf[i..i + 4].fill(0);
            }
        }
    }
    buf
}

/// Alpha 1/255 is enough for the window to be frosted and close enough to
/// invisible that the frost is what shows.
fn ghost(w: i32, h: i32) -> Vec<u8> {
    super::render_pixels::solid_bgra(w, h, [0, 0, 0, 1], false)
}

/// Commit `size` worth of `pixels` on `surface`, declaring all of it opaque
/// when `opaque`. The buffer arrives with the commit, which is what makes
/// smithay rebuild the surface's opaque regions.
fn commit_content(
    f: &mut Fixture,
    id: ClientId,
    surface: &WlSurface,
    size: (u16, u16),
    pixels: &[u8],
    opaque: &[(i32, i32, i32, i32)],
) {
    if !opaque.is_empty() {
        f.client(id).set_opaque_region(surface, opaque);
    }
    let window = f.client(id).window(surface);
    window.set_size(size.0, size.1);
    window.attach_shm_buffer((i32::from(size.0), i32::from(size.1)), pixels);
    window.commit();
    f.double_roundtrip(id);
}

/// The opaque region the client declares for `content`.
fn declared_opaque(content: Content, size: (u16, u16)) -> Vec<(i32, i32, i32, i32)> {
    let (w, h) = (i32::from(size.0), i32::from(size.1));
    match content {
        Content::Opaque | Content::ClientRounded => vec![(0, 0, w, h)],
        Content::OverlappingOpaque => {
            vec![
                (0, 0, w * 2 / 3, h),
                (w / 3, 0, w - w / 3, h),
                (0, h / 3, w, h - h / 3),
            ]
        }
        Content::Ghost => Vec::new(),
    }
}

fn top_pixels(content: Content, size: (u16, u16)) -> Vec<u8> {
    let (w, h) = (i32::from(size.0), i32::from(size.1));
    match content {
        Content::Opaque | Content::OverlappingOpaque => pattern(w, h, 9),
        Content::ClientRounded => client_rounded(w, h, 9),
        Content::Ghost => ghost(w, h),
    }
}

fn map_content(
    f: &mut Fixture,
    id: ClientId,
    app_id: &str,
    size: (u16, u16),
    pixels: &[u8],
    opaque: &[(i32, i32, i32, i32)],
) -> WlSurface {
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id(app_id);
    window.set_title(app_id);
    window.commit();
    f.roundtrip(id);
    f.client(id).window(&surface).ack_last();
    commit_content(f, id, &surface, size, pixels, opaque);
    surface
}

/// What a backend draws with: one tracker over one buffer that is one frame old
/// from the second frame on.
struct TrackedOutput {
    tracker: OutputDamageTracker,
    texture: GlesTexture,
    age: usize,
}

fn buffer_size() -> Size<i32, smithay::utils::Buffer> {
    Size::<i32, Physical>::from(OUTPUT)
        .to_logical(1)
        .to_buffer(1, Transform::Normal)
}

fn new_texture(renderer: &mut GlesRenderer) -> GlesTexture {
    Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, buffer_size())
        .expect("an offscreen texture")
}

fn draw(
    renderer: &mut GlesRenderer,
    tracker: &mut OutputDamageTracker,
    texture: &mut GlesTexture,
    age: usize,
    elements: &[crate::render::OutputRenderElements],
) -> RgbaImage {
    {
        let mut target = renderer.bind(texture).expect("bind the texture");
        tracker
            .render_output(renderer, &mut target, age, elements, [0.0; 4])
            .expect("render the frame");
    }
    let target = renderer.bind(texture).expect("bind the texture");
    let mapping = renderer
        .copy_framebuffer(
            &target,
            Rectangle::from_size(buffer_size()),
            Fourcc::Abgr8888,
        )
        .expect("copy the frame out");
    let bytes = renderer.map_texture(&mapping).expect("map the frame");
    RgbaImage::from_raw(OUTPUT.0 as u32, OUTPUT.1 as u32, bytes.to_vec()).unwrap()
}

/// A window `top` over an opaque window `under`, the view parked at `zoom`
/// with the canvas origin at the centre of the output.
struct Scene {
    f: Fixture,
    output: Output,
    client: ClientId,
    top_surface: WlSurface,
    tracked: TrackedOutput,
    blur: bool,
    content: Content,
    app_id: &'static str,
}

const UNDER_AT: (i32, i32) = (-300, -200);
const UNDER: (u16, u16) = (500, 350);
const TOP: (u16, u16) = (240, 180);
const CLIENT_RADIUS: i32 = 10;

/// Per-channel slack for a magnified view. A pixel pair on the anti-aliased rim
/// of a rounded window, in the last column of a damage rect, has been seen one
/// level apart at zoom 1.5; the cause is not established. The tests at zoom 1
/// and 0.75 compare exactly. The content is smooth between its wrap lines (a few
/// levels per device pixel), so a level cannot by itself expose a shift of under
/// a pixel; what exposes stale or misplaced content is everything else the
/// scenes draw: the windows' edges, the pattern's wrap lines (jumps of about 250
/// levels), the title bar, the frost and the corner check.
const MAGNIFIED_ROUNDING: u8 = 1;

/// What the top window paints.
#[derive(Clone, Copy, PartialEq)]
enum Content {
    Opaque,
    /// Opaque with transparent corners, and a declared opaque region that
    /// covers all of it.
    ClientRounded,
    /// Opaque, with the opaque region declared as three rects that overlap each
    /// other and between them cover all of it; the compositor rounds the
    /// corners.
    OverlappingOpaque,
    /// Almost invisible, in a window the config frosts.
    Ghost,
}

impl Scene {
    /// `None` when this machine has no EGL.
    fn new(toml: &str, zoom: f64, content: Content) -> Option<Self> {
        Self::on_output(toml, None, zoom, content)
    }

    /// [`Scene::new`] on an output at fractional `scale`, or with no scale of
    /// its own at `None`.
    fn on_output(toml: &str, scale: Option<f64>, zoom: f64, content: Content) -> Option<Self> {
        let blur = content == Content::Ghost;
        let app_id = if blur { "frosted" } else { "top" };
        let mut renderer = gl::surfaceless_renderer("damage-tracked frames")?;
        let tracked = TrackedOutput {
            tracker: OutputDamageTracker::new(OUTPUT, scale.unwrap_or(1.0), Transform::Normal),
            texture: new_texture(&mut renderer),
            age: 0,
        };
        let mut f = Fixture::with_config(super::config(toml));
        let size = (OUTPUT.0 as u16, OUTPUT.1 as u16);
        let output = match scale {
            Some(scale) => f.add_output_scaled(1, size, scale),
            None => f.add_output(1, size),
        };
        let logical = (
            f64::from(OUTPUT.0) / scale.unwrap_or(1.0),
            f64::from(OUTPUT.1) / scale.unwrap_or(1.0),
        );
        if blur {
            super::blur_pixels::install_with_blur(&mut f, renderer);
        } else {
            gl::install(&mut f, renderer);
        }

        let client = f.add_client();
        map_content(
            &mut f,
            client,
            "under",
            UNDER,
            &pattern(i32::from(UNDER.0), i32::from(UNDER.1), 1),
            &[(0, 0, i32::from(UNDER.0), i32::from(UNDER.1))],
        );
        let pixels = top_pixels(content, TOP);
        let top_surface = map_content(
            &mut f,
            client,
            app_id,
            TOP,
            &pixels,
            &declared_opaque(content, TOP),
        );
        super::tick_until_settled(&mut f);

        let under = window_by_app_id(&mut f, "under").expect("the window mapped");
        f.state().stage.set_position(&under, UNDER_AT);
        f.state().with_output_state(|os| {
            os.zoom = zoom;
            os.zoom_target = None;
            os.camera = Point::from((-logical.0 / 2.0 / zoom, -logical.1 / 2.0 / zoom));
            os.camera_target = None;
        });
        Some(Self {
            f,
            output,
            client,
            top_surface,
            tracked,
            blur,
            content,
            app_id,
        })
    }

    fn top(&mut self) -> smithay::desktop::Window {
        window_by_app_id(&mut self.f, self.app_id).expect("the top window is mapped")
    }

    fn move_top_to(&mut self, at: (i32, i32)) {
        let top = self.top();
        self.f.state().stage.set_position(&top, at);
    }

    /// Draw the frame through the tracker and again from nothing, and assert
    /// they are the same picture. Returns the frame.
    fn assert_frame_matches_a_full_redraw(&mut self, what: &str) -> RgbaImage {
        let mut backend = self.f.state().backend.take().expect("a renderer");
        let renderer = backend.renderer();
        let elements =
            crate::render::compose_frame(self.f.state(), renderer, &self.output, Vec::new());
        let tracked = draw(
            renderer,
            &mut self.tracked.tracker,
            &mut self.tracked.texture,
            self.tracked.age,
            &elements,
        );
        self.tracked.age = 1;
        let scale = self.output.current_scale().fractional_scale();
        let mut tracker = OutputDamageTracker::new(OUTPUT, scale, Transform::Normal);
        let mut texture = new_texture(renderer);
        let fresh = draw(renderer, &mut tracker, &mut texture, 0, &elements);
        drop(elements);
        self.f.state().backend = Some(backend);

        let tolerance = if crate::state::output_state(&self.output).zoom > 1.0 {
            MAGNIFIED_ROUNDING
        } else {
            0
        };
        let mut differing = 0;
        let mut first = None;
        for (x, y, t) in tracked.enumerate_pixels() {
            let r = fresh.get_pixel(x, y);
            if t.0
                .iter()
                .zip(&r.0)
                .any(|(a, b)| a.abs_diff(*b) > tolerance)
            {
                differing += 1;
                first.get_or_insert((x, y, *t, *r));
            }
        }
        assert!(
            differing == 0,
            "{what}: {differing} pixels differ between the damage-tracked frame and a full \
             redraw; first at (x, y, tracked, redraw) = {first:?}"
        );
        tracked
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let name = self.output.name();
        self.f.state().render.remove_output(&name);
        if self.blur {
            super::blur_pixels::uninstall_with_blur(&mut self.f, &self.output);
        } else {
            gl::uninstall(&mut self.f);
        }
    }
}

/// Where the top window goes frame by frame: across the under window's corner
/// and edges, by steps that land between device pixels at the zooms below,
/// ending in nudges that leave the window's new corners on pixels its old body
/// covered.
const MOVES: [(i32, i32); 8] = [
    (-350, -230),
    (-301, -171),
    (-247, -103),
    (-120, -60),
    (60, 40),
    (62, 41),
    (63, 43),
    (61, 42),
];

/// The device pixel `inset` px in from where canvas point `at` lands.
fn device_pixel(scene: &Scene, at: (f64, f64), inset: u32) -> (u32, u32) {
    let os = crate::state::output_state(&scene.output);
    let x = ((at.0 - os.camera.x) * os.zoom).ceil() as u32 + inset;
    let y = ((at.1 - os.camera.y) * os.zoom).ceil() as u32 + inset;
    (x, y)
}

/// A tracker and a redraw can agree on a corner both got wrong, so the corner
/// of a window with rounded ones is also checked against what the same frame
/// shows once the window is gone: the window beneath. The sample lies within a
/// device pixel of the corner's anti-aliased rim, where another GL
/// implementation may round a level or two apart; a corner left stale, or
/// culled by an over-claimed opaque region, is transparent black or tens of
/// levels off.
fn assert_corner_shows_the_window_beneath(
    scene: &Scene,
    with_window: &RgbaImage,
    without_window: &RgbaImage,
) {
    let at = MOVES[MOVES.len() - 1];
    let zoom = crate::state::output_state(&scene.output).zoom;
    // Inside the cut-away and inside what an over-claimed opaque region covers,
    // which starts a logical pixel in from the window's edge: 1.5 logical px
    // in, as device pixels.
    let inset = (1.5 * zoom).floor().max(1.0) as u32;
    let (x, y) = device_pixel(scene, (f64::from(at.0), f64::from(at.1)), inset);

    let beneath = without_window.get_pixel(x, y);
    assert_eq!(
        beneath.0[3], 255,
        "the corner must lie over the window beneath, or this tests nothing"
    );
    let shown = with_window.get_pixel(x, y);
    assert!(
        shown
            .0
            .iter()
            .zip(&beneath.0)
            .all(|(a, b)| a.abs_diff(*b) <= 2),
        "the rounded corner must show what is beneath it: {shown:?} against {beneath:?}"
    );
}

/// The window really draws what the scene is about: at canvas point `at`,
/// inside the window and over the window beneath, the frame differs clearly
/// from the frame without the window.
fn assert_window_shows_at(
    scene: &Scene,
    with_window: &RgbaImage,
    without_window: &RgbaImage,
    at: (f64, f64),
    what: &str,
) {
    let (x, y) = device_pixel(scene, at, 0);
    let (with, without) = (with_window.get_pixel(x, y), without_window.get_pixel(x, y));
    assert!(
        with.0
            .iter()
            .zip(&without.0)
            .any(|(a, b)| a.abs_diff(*b) > 8),
        "{what} must change the pixel at canvas {at:?}: {with:?} against {without:?}"
    );
}

fn assert_moving_window_matches_full_redraws(scene: &mut Scene) {
    let first = scene.assert_frame_matches_a_full_redraw("before the first move");
    let mut last = first.clone();
    for at in MOVES {
        scene.move_top_to(at);
        last = scene.assert_frame_matches_a_full_redraw(&format!("after moving to {at:?}"));
    }
    assert!(
        first != last,
        "the window must have moved, or this tests nothing"
    );

    scene.move_top_to((3000, 3000));
    let without = scene.assert_frame_matches_a_full_redraw("with the window gone");
    match scene.content {
        Content::ClientRounded | Content::OverlappingOpaque => {
            assert_corner_shows_the_window_beneath(scene, &last, &without);
        }
        Content::Ghost => {
            assert_window_shows_at(scene, &last, &without, (130.0, 100.0), "the frost");
        }
        Content::Opaque => {
            assert_window_shows_at(scene, &last, &without, (100.0, 30.0), "the title bar");
        }
    }
}

const ROUNDED: &str = r#"
[background]
type = "none"

[zoom]
max = 2.0

[decorations]
corner_radius = 10
shadow = false
"#;

const TITLED: &str = r#"
[background]
type = "none"

[zoom]
max = 2.0

[decorations]
corner_radius = 10
shadow = false

[[window_rules]]
app_id = "top"
decoration = "server"
"#;

const FROSTED: &str = r#"
[background]
type = "none"

[zoom]
max = 2.0

[effects]
blur_radius = 5
blur_strength = 1.5
animate_blur_fps = 0

[decorations]
corner_radius = 10
shadow = false

[[window_rules]]
app_id = "frosted"
blur = true
"#;

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_rounded_window_moving_over_another_leaves_no_stale_pixels_at_full_zoom() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(ROUNDED, 1.0, Content::ClientRounded) else {
        return;
    };
    assert_moving_window_matches_full_redraws(&mut scene);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_rounded_window_moving_over_another_leaves_no_stale_pixels_zoomed_out() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(ROUNDED, 0.75, Content::ClientRounded) else {
        return;
    };
    assert_moving_window_matches_full_redraws(&mut scene);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_rounded_window_moving_over_another_leaves_no_stale_pixels_zoomed_in() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(ROUNDED, 1.5, Content::ClientRounded) else {
        return;
    };
    assert_moving_window_matches_full_redraws(&mut scene);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_moving_over_another_leaves_no_stale_pixels_at_full_zoom() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(TITLED, 1.0, Content::Opaque) else {
        return;
    };
    assert_moving_window_matches_full_redraws(&mut scene);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_moving_over_another_leaves_no_stale_pixels_zoomed_out() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(TITLED, 0.75, Content::Opaque) else {
        return;
    };
    assert_moving_window_matches_full_redraws(&mut scene);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_titled_window_moving_over_another_leaves_no_stale_pixels_zoomed_in() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(TITLED, 1.5, Content::Opaque) else {
        return;
    };
    assert_moving_window_matches_full_redraws(&mut scene);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_frosted_window_moving_over_another_leaves_no_stale_pixels_at_full_zoom() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(FROSTED, 1.0, Content::Ghost) else {
        return;
    };
    assert_moving_window_matches_full_redraws(&mut scene);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_frosted_window_moving_over_another_leaves_no_stale_pixels_zoomed_out() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(FROSTED, 0.75, Content::Ghost) else {
        return;
    };
    assert_moving_window_matches_full_redraws(&mut scene);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_frosted_window_moving_over_another_leaves_no_stale_pixels_zoomed_in() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(FROSTED, 1.5, Content::Ghost) else {
        return;
    };
    assert_moving_window_matches_full_redraws(&mut scene);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_rounded_window_resizing_over_another_leaves_no_stale_pixels() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(ROUNDED, 1.0, Content::ClientRounded) else {
        return;
    };
    scene.move_top_to((-247, -103));
    scene.assert_frame_matches_a_full_redraw("before the resize");

    for size in [(300u16, 220u16), (200, 140), (330, 260)] {
        let (client, surface) = (scene.client, scene.top_surface.clone());
        let pixels = top_pixels(Content::ClientRounded, size);
        let opaque = declared_opaque(Content::ClientRounded, size);
        commit_content(&mut scene.f, client, &surface, size, &pixels, &opaque);
        super::tick_until_settled(&mut scene.f);
        scene.assert_frame_matches_a_full_redraw(&format!("after resizing to {size:?}"));
    }
}

/// The compositor cuts the rounded corners out of what the client declares
/// opaque, and a client may declare it as several overlapping rects.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_rounded_window_with_overlapping_opaque_rects_moving_over_another_leaves_no_stale_pixels() {
    let _gl = gl::lock();
    let Some(mut scene) = Scene::new(ROUNDED, 1.0, Content::OverlappingOpaque) else {
        return;
    };
    assert_moving_window_matches_full_redraws(&mut scene);
}

/// [`ROUNDED`] with a canvas of `size` and a line of `color`.
fn bordered(size: &str, color: &str) -> String {
    format!("{ROUNDED}\n[canvas]\nsize = {size}\n\n[canvas.outline]\ncolor = \"{color}\"\n")
}

fn reload(scene: &mut Scene, toml: &str) {
    scene.f.state().reload_config_from_contents(toml);
    // The headless fixture has no backend to drain a queued mode intent.
    scene.f.state().pending_mode_changes.clear();
}

/// The void and the line move with the camera and with the rect, and a
/// recoloured line repaints, with no stale pixels left behind. Every config
/// carries the output's `scale`, so a reload keeps it.
fn assert_the_edge_leaves_no_stale_pixels(scale: Option<f64>, zoom: f64) {
    let outputs = scale
        .map(|s| format!("\n[[outputs]]\nname = \"HEADLESS-1\"\nscale = {s}\n"))
        .unwrap_or_default();
    let toml = |size: &str, color: &str| format!("{}{outputs}", bordered(size, color));
    let what = format!("scale {scale:?}, zoom {zoom}");
    let Some(mut scene) = Scene::on_output(
        &toml("[1000, 600]", "#ffffff"),
        scale,
        zoom,
        Content::Opaque,
    ) else {
        return;
    };
    let first = scene.assert_frame_matches_a_full_redraw(&format!("{what}: the first frame"));
    assert_eq!(
        first.get_pixel(5, 5).0,
        [0, 0, 0, 255],
        "{what}: the void shows"
    );

    for (dx, dy) in [(37.0, 11.0), (-90.5, 23.25), (5.0, -61.0)] {
        scene.f.state().with_output_state(|os| {
            os.camera.x += dx;
            os.camera.y += dy;
        });
        scene.assert_frame_matches_a_full_redraw(&format!(
            "{what}: the camera moved by ({dx}, {dy})"
        ));
    }
    reload(&mut scene, &toml("[1200, 500]", "#ffffff"));
    scene.assert_frame_matches_a_full_redraw(&format!("{what}: a reload moved the rect"));
    reload(&mut scene, &toml("[1200, 500]", "#ff0000"));
    scene.assert_frame_matches_a_full_redraw(&format!("{what}: a reload recoloured the line"));
    let output_scale = scene.output.current_scale().fractional_scale();
    assert_eq!(output_scale, scale.unwrap_or(1.0), "{what}: the scale held");
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_void_and_the_line_leave_no_stale_pixels_as_the_camera_and_the_rect_move() {
    let _gl = gl::lock();
    assert_the_edge_leaves_no_stale_pixels(None, 1.0);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_void_and_the_line_leave_no_stale_pixels_at_a_fractional_scale_and_zoomed_in() {
    let _gl = gl::lock();
    assert_the_edge_leaves_no_stale_pixels(Some(1.5), 1.0);
    assert_the_edge_leaves_no_stale_pixels(None, 1.5);
}

/// Reloads that each change one thing about the edge, the line's thickness,
/// then its opacity, then `void`, repaint it with no stale pixels.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_reload_of_the_lines_thickness_or_opacity_or_of_the_void_leaves_no_stale_pixels() {
    let _gl = gl::lock();
    let edge = |outline: &str, void: bool| {
        format!(
            "{ROUNDED}\n[canvas]\nsize = [1000, 600]\nvoid = {void}\n\n\
             [canvas.outline]\ncolor = \"#ffffff\"\n{outline}"
        )
    };
    let Some(mut scene) = Scene::new(&edge("", true), 1.0, Content::Opaque) else {
        return;
    };
    let mut before = scene.assert_frame_matches_a_full_redraw("the first frame");

    for (what, outline, void) in [
        ("the thickness", "thickness = 4\n", true),
        ("the opacity", "thickness = 4\nopacity = 0.2\n", true),
        ("the void", "thickness = 4\nopacity = 0.2\n", false),
    ] {
        reload(&mut scene, &edge(outline, void));
        let now = scene.assert_frame_matches_a_full_redraw(&format!("a reload changed {what}"));
        assert!(
            now != before,
            "test setup: a reload of {what} changes the frame"
        );
        before = now;
    }
}

/// The box round the windows moves under a still camera when a window off the
/// view moves: its void and line leave no stale pixels.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_void_leaves_no_stale_pixels_as_the_windows_box_moves_under_a_still_camera() {
    let _gl = gl::lock();
    let toml = format!("{ROUNDED}\n[canvas]\nsize = \"windows\"\n");
    let Some(mut scene) = Scene::new(&toml, 1.0, Content::Opaque) else {
        return;
    };
    scene.assert_frame_matches_a_full_redraw("the first frame");

    let top = scene.top();
    let id = scene.f.state().stage.id_of(&top).unwrap().0;
    for (x, void_at) in [(3000, (5, 540)), (-3000, (1915, 540)), (3000, (5, 540))] {
        crate::ipc::dispatch(
            crate::ipc::protocol::Request::Move {
                window: Some(crate::ipc::protocol::WindowSelector::Id(id)),
                to: Some((x, 0)),
            },
            scene.f.state(),
        )
        .unwrap();
        let img = scene.assert_frame_matches_a_full_redraw(&format!("the top window at {x}"));
        assert_eq!(
            img.get_pixel(void_at.0, void_at.1).0,
            [0, 0, 0, 255],
            "the void shows at {void_at:?} with the top window at {x}"
        );
    }
}
