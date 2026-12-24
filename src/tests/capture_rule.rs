//! `capture = false` in a window or layer rule: on the screen everything looks
//! as without the rule, and no picture that leaves holds any of it.
//!
//! The hidden client paints pure green, and driftwm's own title bar and border
//! are green too. Nothing else in a scene is, so a pixel greener than it is red
//! or blue has leaked, however much a frost or a fade mixed it. Every scene
//! also runs with `capture = true`, where each picture has to show that green.
//!
//! `#[ignore]`d out of the default lane like the other pixel scenarios (needs
//! Mesa's surfaceless EGL, self-skipping when that is missing); each scenario
//! takes [`gl::lock`] first.

use driftwm::canvas::CanvasLoc;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::{Element, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::gles::GlesTexture;
use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::utils::{Physical, Point, Rectangle, Scale, Size, Transform};
use wayland_client::protocol::wl_output;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor, Gravity};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use super::blur_pixels::{install_with_blur, uninstall_with_blur};
use super::capture_client::{CaptureBuffer, Globals};
use super::capture_pixels::{
    crop, delivered, ext_frame, rgb_pixels, session_buffer, settle_fonts, wlr_copy, wlr_params,
};
use super::client::{ClientId, LayerConfigureProps, PopupProps};
use super::{Fixture, gl, window_by_app_id};
use crate::ipc::protocol::{ScreenshotTarget, WindowSelector};
use crate::render::OutputRenderElements;

const OUTPUT: (i32, i32) = (640, 400);
/// The part of the output a region capture takes, over the hidden window.
const REGION: (i32, i32, i32, i32) = (150, 90, 200, 150);

/// What the hidden client paints, as a single-pixel buffer and in shm.
const GREEN: [u32; 4] = [0, u32::MAX, 0, u32::MAX];
const GREEN_BGRA: [u8; 4] = [0, 255, 0, 255];
/// What a `glass*` window paints: see-through, and no colour of its own.
const GLASS_BGRA: [u8; 4] = [0, 0, 0, 90];

/// `secret*` is hidden unless `capture`, with driftwm's own green chrome.
/// `glass*` blurs what is behind it.
fn toml(capture: bool, more: &str) -> String {
    format!(
        "[backend]\n\
         max_capture_fps = 0\n\
         \n\
         [decorations]\n\
         bg_color = \"#00ff00\"\n\
         fg_color = \"#009000\"\n\
         border_color = \"#00ff00\"\n\
         border_color_focused = \"#00ff00\"\n\
         corner_radius = 0\n\
         shadow = false\n\
         \n\
         [effects]\n\
         blur_radius = 3\n\
         blur_strength = 1.0\n\
         animate_blur_fps = 0\n\
         \n\
         [[window_rules]]\n\
         app_id = \"glass*\"\n\
         blur = true\n\
         \n\
         [[window_rules]]\n\
         app_id = \"secret*\"\n\
         capture = {capture}\n\
         decoration = \"server\"\n\
         border_width = 5\n\
         \n\
         [[layer_rules]]\n\
         namespace = \"secret*\"\n\
         capture = {capture}\n\
         \n\
         [[layer_rules]]\n\
         namespace = \"secret-note\"\n\
         position = [100, 100]\n\
         {more}"
    )
}

/// One picture, on the screen or on its way out.
struct Picture {
    way: &'static str,
    width: i32,
    px: Vec<[u8; 3]>,
}

/// Bounds of a set of pixels: x and y of the first and the last.
type Bounds = (i32, i32, i32, i32);

impl Picture {
    fn new(way: &'static str, width: i32, px: Vec<[u8; 3]>) -> Self {
        assert!(!px.is_empty(), "{way}: an empty picture shows nothing");
        Self { way, width, px }
    }

    fn green(&self) -> usize {
        self.px.iter().filter(|p| is_green(**p)).count()
    }

    fn part(&self, rect: (i32, i32, i32, i32)) -> Vec<[u8; 3]> {
        crop(&self.px, self.width, rect)
    }

    fn bounds(&self, is: impl Fn([u8; 3]) -> bool) -> Option<Bounds> {
        let mut found: Option<Bounds> = None;
        for (i, p) in self.px.iter().enumerate() {
            if is(*p) {
                let (x, y) = (i as i32 % self.width, i as i32 / self.width);
                let (x0, y0, x1, y1) = found.unwrap_or((x, y, x, y));
                found = Some((x0.min(x), y0.min(y), x1.max(x), y1.max(y)));
            }
        }
        found
    }

    /// Bounds of what is black, which has to fill them.
    fn black_box(&self) -> Option<Bounds> {
        let bounds = self.bounds(is_black)?;
        let (x0, y0, x1, y1) = bounds;
        let black = self.px.iter().filter(|p| is_black(**p)).count() as i32;
        assert_eq!(
            black,
            (x1 - x0 + 1) * (y1 - y0 + 1),
            "{}: the black in {bounds:?} has holes",
            self.way
        );
        Some(bounds)
    }
}

fn is_green([r, g, b]: [u8; 3]) -> bool {
    g > r.max(b).saturating_add(8)
}

fn is_black(p: [u8; 3]) -> bool {
    p == [0; 3]
}

struct Scene {
    f: Fixture,
    output: Output,
    scale: f64,
    /// Paints green, under the names `secret*`.
    client: ClientId,
    recorder: ClientId,
    globals: Globals,
    /// The screen's own damage tracking and buffer, one frame old after the
    /// first.
    tracker: OutputDamageTracker,
    texture: GlesTexture,
    age: usize,
}

impl Scene {
    /// `None` when this machine has no EGL.
    fn new(test: &str, toml: &str, scale: f64) -> Option<Self> {
        let mut renderer = gl::surfaceless_renderer(test)?;
        let mut f = Fixture::with_config(super::config(toml));
        let output = f.add_output_scaled(1, (OUTPUT.0 as u16, OUTPUT.1 as u16), scale);
        let texture = Offscreen::<GlesTexture>::create_buffer(
            &mut renderer,
            Fourcc::Abgr8888,
            Size::from(OUTPUT),
        )
        .expect("a texture for the screen");
        install_with_blur(&mut f, renderer);
        // Text rasterizes empty until the font scan lands.
        settle_fonts();
        let client = f.add_client();
        f.client(client).state.paint = GREEN;
        let recorder = f.add_client();
        let globals = f.client(recorder).bind_capture_globals();
        f.double_roundtrip(recorder);
        super::park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
        Some(Self {
            tracker: OutputDamageTracker::from_output(&output),
            f,
            output,
            scale,
            client,
            recorder,
            globals,
            texture,
            age: 0,
        })
    }

    /// Opens a green window at canvas `at` and settles it there.
    fn window(&mut self, app_id: &str, at: (i32, i32), size: (u16, u16)) -> WlSurface {
        let texels = (i32::from(size.0), i32::from(size.1));
        let green = GREEN_BGRA.repeat((texels.0 * texels.1) as usize);
        let surface = super::map_window_shm(&mut self.f, self.client, app_id, size, texels, &green);
        self.place(app_id, at);
        surface
    }

    /// Opens a window of frosted glass at canvas `at`, over what is there.
    fn glass(&mut self, app_id: &str, at: (i32, i32), size: (u16, u16)) {
        let texels = (i32::from(size.0), i32::from(size.1));
        let pixels = GLASS_BGRA.repeat((texels.0 * texels.1) as usize);
        super::map_window_shm(&mut self.f, self.client, app_id, size, texels, &pixels);
        self.place(app_id, at);
    }

    /// `frames` on the screen, with nothing captured.
    fn idle(&mut self, frames: usize) {
        for _ in 0..frames {
            let elements = self.compose();
            self.screen(&elements);
        }
    }

    fn place(&mut self, app_id: &str, at: (i32, i32)) {
        let window = window_by_app_id(&mut self.f, app_id).expect("the window is mapped");
        self.f.state().map_window(window, at, false);
        super::tick_until_settled(&mut self.f);
        self.view((0.0, 0.0), 1.0);
    }

    fn view(&mut self, camera: (f64, f64), zoom: f64) {
        super::park_view(&mut self.f, Point::from(camera), zoom);
    }

    /// A popup beside its parent's top left corner, outside of it.
    fn popup(&mut self, parent: &WlSurface, layer: bool) {
        let props = PopupProps {
            size: (40, 30),
            anchor_rect: (0, 0, 1, 1),
            anchor: Anchor::TopLeft,
            gravity: Gravity::TopLeft,
            offset: (-10, 0),
            ..Default::default()
        };
        let popup = if layer {
            super::map_layer_popup_with(&mut self.f, self.client, parent, props)
        } else {
            super::map_popup_with(&mut self.f, self.client, parent, props)
        };
        let popup = self.f.client(self.client).popup(&popup);
        popup.set_size(40, 30);
        popup.commit();
        self.f.roundtrip(self.client);
    }

    fn compose(&mut self) -> Vec<OutputRenderElements> {
        let mut backend = self.f.state().backend.take().expect("a renderer");
        let renderer = backend.renderer();
        let (camera, zoom) = {
            let os = crate::state::output_state(&self.output);
            (os.camera, os.zoom)
        };
        let state = self.f.state();
        // The theme's pointer has black of its own.
        state.cursor.cursor_status = CursorImageStatus::Hidden;
        let cursor = crate::render::build_cursor_elements(
            state,
            renderer,
            &self.output,
            camera,
            zoom,
            self.scale,
            1.0,
        );
        let elements = crate::render::compose_frame(state, renderer, &self.output, cursor);
        self.f.state().backend = Some(backend);
        elements
    }

    /// Draws `elements` the way a backend does, on what the last frame left.
    /// The other half is whether anything had to be drawn.
    #[allow(clippy::disallowed_methods)] // the screen itself, which goes nowhere
    fn screen(&mut self, elements: &[OutputRenderElements]) -> (Picture, bool) {
        let mut backend = self.f.state().backend.take().expect("a renderer");
        let renderer = backend.renderer();
        let mut target = renderer.bind(&mut self.texture).expect("bind the screen");
        let damaged = self
            .tracker
            .render_output(renderer, &mut target, self.age, elements, [0.0; 4])
            .expect("the screen renders")
            .damage
            .is_some();
        self.age = 1;
        let mapping = renderer
            .copy_framebuffer(
                &target,
                Rectangle::from_size(Size::from(OUTPUT)),
                Fourcc::Abgr8888,
            )
            .expect("read the screen");
        let bytes = renderer.map_texture(&mapping).expect("map the screen");
        let px = rgba_to_rgb(bytes);
        drop(target);
        self.f.state().backend = Some(backend);
        (Picture::new("the screen", OUTPUT.0, px), damaged)
    }

    /// Fulfils the captures that wait, from the frame just drawn.
    fn fulfil(&mut self, elements: &[OutputRenderElements]) {
        let mut backend = self.f.state().backend.take().expect("a renderer");
        let renderer = backend.renderer();
        let state = self.f.state();
        crate::render::render_screencopy(state, renderer, &self.output, elements);
        crate::render::promote_output_captures(state, &self.output, elements);
        crate::render::render_capture_frames(state, renderer, &self.output, elements);
        crate::render::render_toplevel_captures(state, renderer, &self.output);
        self.f.state().backend = Some(backend);
        self.f.roundtrip(self.recorder);
    }

    /// One frame on the screen, and the same frame through every way out. Of
    /// the windows `apps`, each is captured by itself as well.
    fn pictures(&mut self, apps: &[&str]) -> (Picture, Vec<Picture>) {
        self.picture_ways(Some(apps))
    }

    /// [`Self::pictures`] of the whole output alone, for what `msg screenshot`, a
    /// picture of the canvas, leaves out anyway: panels and frost.
    fn pictures_of_output(&mut self) -> (Picture, Vec<Picture>) {
        self.picture_ways(None)
    }

    fn picture_ways(&mut self, apps: Option<&[&str]>) -> (Picture, Vec<Picture>) {
        crate::render::refresh_foreign_toplevels(self.f.state());
        self.f.double_roundtrip(self.recorder);
        let name = self.output.name();
        let mut wlr = Vec::new();
        for (way, region) in [("a wlr copy", None), ("a wlr region", Some(REGION))] {
            let (frame, record) =
                self.f
                    .client(self.recorder)
                    .wlr_capture(&self.globals, &name, region);
            self.f.roundtrip(self.recorder);
            let buffer = wlr_copy(&mut self.f, self.recorder, &frame, &record, 0, 0);
            wlr.push((way, record, buffer));
        }
        let mut ext = Vec::new();
        let recorder = self.f.client(self.recorder);
        // With the pointer, so that a drag's icon is in the picture as well.
        let session = recorder.ext_cursor_capture_session(&self.globals, &name);
        ext.push(("an ext capture of the output", session));
        for app in apps.unwrap_or_default() {
            let recorder = self.f.client(self.recorder);
            let session = recorder.ext_toplevel_capture_session(&self.globals, app);
            ext.push(("an ext capture of the window", session));
        }
        let ext: Vec<_> = ext
            .into_iter()
            .map(|(way, (session, record))| {
                let buffer = session_buffer(&mut self.f, self.recorder, &record);
                let frame = ext_frame(&mut self.f, self.recorder, &session, &buffer);
                let (w, h, _) = record.lock().unwrap().shm.unwrap();
                (way, session, (w, h), buffer, frame)
            })
            .collect();

        let elements = self.compose();
        let (screen, _) = self.screen(&elements);
        self.fulfil(&elements);

        let mut out = Vec::new();
        for (way, record, buffer) in &wlr {
            assert!(delivered(record), "{way} completes");
            let (w, h, _) = wlr_params(record);
            out.push(shm_picture(way, buffer, (w, h)));
        }
        for (way, session, size, buffer, frame) in &ext {
            assert!(delivered(frame), "{way} completes");
            out.push(shm_picture(way, buffer, *size));
            session.destroy();
        }
        self.f.roundtrip(self.recorder);
        let Some(apps) = apps else {
            out.retain(|picture| picture.width == OUTPUT.0);
            return (screen, out);
        };

        out.push(self.screenshot("a screenshot", &ScreenshotTarget::Viewport, 1.0, 4096));
        // A fullscreen window is not on the canvas, and may be the only one.
        let all = ScreenshotTarget::All;
        let framed = crate::ipc::resolve_screenshot_region(&all, self.f.state()).is_ok();
        let target = if framed {
            all
        } else {
            ScreenshotTarget::Viewport
        };
        out.push(self.screenshot("a tiled screenshot", &target, 2.0, 97));
        for app in apps {
            let target = ScreenshotTarget::Window {
                window: Some(WindowSelector::AppId((*app).to_owned())),
            };
            out.push(self.screenshot("a screenshot of the window", &target, 1.0, 4096));
        }
        (screen, out)
    }

    fn screenshot(
        &mut self,
        way: &'static str,
        target: &ScreenshotTarget,
        scale: f64,
        tile: i32,
    ) -> Picture {
        let state = self.f.state();
        let (region, isolate) =
            crate::ipc::resolve_screenshot_region(target, state).expect("the target is there");
        let mut backend = state.backend.take().expect("a renderer");
        let image = crate::render::render_region(
            state,
            backend.renderer(),
            region,
            scale,
            isolate.is_none(),
            isolate.as_ref(),
            tile,
        );
        self.f.state().backend = Some(backend);
        let image = image.expect("the screenshot renders");
        Picture::new(way, image.width() as i32, rgba_to_rgb(&image))
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        // As `Fixture`'s own drop: a failing test is already reporting.
        if std::thread::panicking() {
            return;
        }
        uninstall_with_blur(&mut self.f, &self.output);
    }
}

fn rgba_to_rgb(bytes: &[u8]) -> Vec<[u8; 3]> {
    let pixels = bytes.as_chunks::<4>().0;
    pixels.iter().map(|p| [p[0], p[1], p[2]]).collect()
}

fn shm_picture(way: &'static str, buffer: &CaptureBuffer, (w, h): (i32, i32)) -> Picture {
    let bytes = buffer.pool_bytes();
    Picture::new(way, w, rgb_pixels(&bytes, 0, w as usize * 4, (w, h)))
}

/// `scene` without and with the rule. `None` when this machine has no EGL.
fn open_and_hidden(
    test: &str,
    more: &str,
    scale: f64,
    scene: impl Fn(&mut Scene),
) -> Option<[Scene; 2]> {
    let one = |capture| {
        let mut s = Scene::new(test, &toml(capture, more), scale)?;
        scene(&mut s);
        Some(s)
    };
    Some([one(true)?, one(false)?])
}

/// Every way out shows the scene's green without the rule and none of it with
/// the rule, in pictures of the same size, while the screen shows it in both.
/// Returns the hidden scene's pictures.
fn assert_hidden_everywhere([open, hidden]: &mut [Scene; 2], apps: &[&str]) -> Vec<Picture> {
    let (open_screen, open) = open.pictures(apps);
    let (screen, hidden) = hidden.pictures(apps);
    assert!(screen.green() > 0, "the screen shows it");
    assert!(
        screen.px == open_screen.px,
        "the screen looks as without the rule"
    );
    assert_eq!(open.len(), hidden.len());
    for (open, hidden) in open.iter().zip(&hidden) {
        let way = hidden.way;
        assert!(open.green() > 0, "{way} shows it without the rule");
        assert_eq!(hidden.green(), 0, "{way} holds none of it with the rule");
        assert_eq!(
            (open.width, open.px.len()),
            (hidden.width, hidden.px.len()),
            "{way} keeps its size"
        );
    }
    hidden
}

fn window_with_popup_and_subsurface(s: &mut Scene) {
    let window = s.window("secret-app", (200, 120), (160, 100));
    s.popup(&window, false);
    let client = s.f.client(s.client);
    // Sticks out of the window's own size.
    client.window(&window).set_geometry(0, 0, 160, 100);
    client.create_subsurface(&window, (150, 20), (60, 40));
    s.f.double_roundtrip(s.client);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_hidden_window_is_a_black_box_in_every_picture() {
    let _gl = gl::lock();
    let Some(mut scenes) = open_and_hidden(
        "capture rule, window",
        "",
        1.0,
        window_with_popup_and_subsurface,
    ) else {
        return;
    };
    let pictures = assert_hidden_everywhere(&mut scenes, &["secret-app"]);
    let elements = scenes[1].compose();
    let marked = |e: &&OutputRenderElements| matches!(e, OutputRenderElements::Uncaptured(_));
    // Under the box they show in no picture, so the pixels can't tell.
    assert_eq!(
        elements.iter().filter(marked).count() + 1,
        elements.len(),
        "all but the background is marked, the title bar and the border too"
    );
    for picture in pictures {
        match picture.way {
            // The window with its title bar and border, nothing for the popup
            // and the subsurface.
            "a wlr copy" | "an ext capture of the output" | "a screenshot" => {
                assert_eq!(
                    picture.black_box(),
                    Some((195, 90, 364, 224)),
                    "{}",
                    picture.way
                );
            }
            "an ext capture of the window" => {
                assert!(picture.px.iter().all(|p| is_black(*p)), "{}", picture.way);
            }
            _ => (),
        }
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_hidden_fullscreen_window_blacks_out_the_whole_picture() {
    let _gl = gl::lock();
    let Some(mut scenes) = open_and_hidden("capture rule, fullscreen", "", 1.0, |s| {
        let window = s.window("secret-app", (200, 120), (160, 100));
        s.f.client(s.client).window(&window).set_fullscreen(None);
        s.f.double_roundtrip(s.client);
        super::adopt_last_configure(&mut s.f, s.client, &window);
        super::tick_until_settled(&mut s.f);
    }) else {
        return;
    };
    let [open, hidden] = &mut scenes;
    let (_, open) = open.pictures(&["secret-app"]);
    let (screen, hidden) = hidden.pictures(&["secret-app"]);
    assert!(
        screen.px.iter().all(|p| is_green(*p)),
        "it fills the screen"
    );
    let shown = open.iter().filter(|p| p.green() > 0).count();
    assert!(shown >= 4, "only {shown} pictures show it without the rule");
    for (open, hidden) in open.iter().zip(&hidden) {
        assert_eq!(hidden.green(), 0, "{}", hidden.way);
        // A screenshot of the canvas leaves a fullscreen window out anyway.
        if open.green() > 0 {
            assert!(hidden.px.iter().all(|p| is_black(*p)), "{}", hidden.way);
        }
    }
}

/// A panel, a canvas layer and a notification with a popup.
fn panels(s: &mut Scene) {
    let id = s.client;
    let bottom = zwlr_layer_surface_v1::Anchor::Bottom;
    let corner = zwlr_layer_surface_v1::Anchor::Bottom | zwlr_layer_surface_v1::Anchor::Right;
    super::map_top_layer(&mut s.f, id, "secret-bar", (300, 30), Some(bottom));
    super::map_top_layer(&mut s.f, id, "secret-note", (80, 60), None);
    let notification = super::map_top_layer(&mut s.f, id, "secret-tip", (90, 50), Some(corner));
    s.popup(&notification, true);
    // A window that stays in the picture, for `msg screenshot` to frame.
    s.f.client(id).state.paint = [u32::MAX / 2, 0, 0, u32::MAX];
    super::map_window(&mut s.f, id, "plain", (100, 80));
    s.place("plain", (60, 60));
    super::tick_until_settled(&mut s.f);
    s.view((0.0, -200.0), 1.0);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn hidden_panels_are_in_no_picture() {
    let _gl = gl::lock();
    let Some([mut open, mut hidden]) = open_and_hidden("capture rule, panels", "", 1.0, panels)
    else {
        return;
    };
    let (screen, without) = open.pictures(&[]);
    let (hidden_screen, with) = hidden.pictures(&[]);
    assert!(
        screen.px == hidden_screen.px,
        "the screen looks as without the rule"
    );
    for (open, hidden) in without.iter().zip(&with) {
        assert_eq!(hidden.green(), 0, "{}", hidden.way);
        // The three boxes are black, and only the popup, 40x30, leaves nothing.
        if ["a wlr copy", "an ext capture of the output"].contains(&open.way) {
            let black = hidden.px.iter().filter(|p| is_black(**p)).count();
            assert_eq!(black, 300 * 30 + 80 * 60 + 90 * 50, "{}", hidden.way);
            assert_eq!(open.green(), black + 40 * 30, "{}", open.way);
        }
    }
}

/// The box stands exactly where the window shows without the rule, so nothing
/// sticks out of it and it covers nothing else.
fn assert_box_fits([open, hidden]: &mut [Scene; 2], when: &str) {
    let (screen, open) = open.pictures(&["secret-app"]);
    let (_, hidden) = hidden.pictures(&["secret-app"]);
    for (open, hidden) in open.iter().zip(&hidden) {
        let way = hidden.way;
        assert_eq!(hidden.green(), 0, "{when}: {way}");
        // Alone on transparency, which reads as black here.
        if !way.contains("of the window") {
            assert_eq!(hidden.black_box(), open.bounds(is_green), "{when}: {way}");
        }
    }
    assert_eq!(
        hidden[0].black_box(),
        screen.bounds(is_green),
        "{when}: the screen"
    );
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_box_is_as_big_as_the_window_with_its_border_at_any_zoom_and_scale() {
    let _gl = gl::lock();
    // The second view starts between two pixels, which moves the drawn window.
    for (scale, zoom, camera) in [
        (1.0, 1.3, (3.0, 2.0)),
        (1.0, 1.3, (3.4, 2.4)),
        (1.5, 1.0, (3.0, 2.0)),
        (1.5, 0.7, (3.0, 2.0)),
    ] {
        let Some(mut scenes) = open_and_hidden("capture rule, box", "", scale, |s| {
            s.window("secret-app", (90, 70), (161, 101));
            s.view(camera, zoom);
        }) else {
            return;
        };
        assert_box_fits(
            &mut scenes,
            &format!("scale {scale}, zoom {zoom}, camera {camera:?}"),
        );
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_box_moves_with_an_opening_and_a_moving_window() {
    let _gl = gl::lock();
    let Some(mut scenes) = open_and_hidden("capture rule, animated", "", 1.0, |s| {
        s.window("secret-app", (200, 120), (160, 100));
    }) else {
        return;
    };
    for s in &mut scenes {
        let window = window_by_app_id(&mut s.f, "secret-app").unwrap();
        let state = s.f.state();
        state.map_window(window.clone(), (320, 180), false);
        state.animate_window_move_from(&window, CanvasLoc::from((200, 120)), None);
        s.f.state().tick_window_animations(super::TICK);
        s.f.state().tick_window_animations(super::TICK);
        assert!(s.f.state().window_animations.is_active(), "mid-move");
        s.view((0.0, 0.0), 1.0);
    }
    assert_box_fits(&mut scenes, "mid-move");

    let Some(mut scenes) = open_and_hidden("capture rule, opening", "", 1.0, |s| {
        let green = GREEN_BGRA.repeat(160 * 100);
        super::map_window_shm(
            &mut s.f,
            s.client,
            "secret-app",
            (160, 100),
            (160, 100),
            &green,
        );
        for _ in 0..4 {
            s.f.state().tick_window_animations(super::TICK);
        }
        assert!(s.f.state().window_animations.is_active(), "half open");
        s.view((-300.0, -200.0), 1.0);
    }) else {
        return;
    };
    assert_box_fits(&mut scenes, "half open");
}

/// What the screen's drawing and direct scan-out read of an element, its id by
/// the first element that has the same.
#[derive(Debug, PartialEq)]
struct Look {
    same_id_as: usize,
    commit: usize,
    location: Point<i32, Physical>,
    geometry: Rectangle<i32, Physical>,
    src: Rectangle<f64, smithay::utils::Buffer>,
    transform: Transform,
    alpha: f32,
    kind: Kind,
    opaque: Vec<Rectangle<i32, Physical>>,
    damage: Vec<Rectangle<i32, Physical>>,
    framebuffer_effect: bool,
    storage: Option<&'static str>,
}

fn looks(s: &mut Scene, elements: &[OutputRenderElements]) -> Vec<Look> {
    let mut backend = s.f.state().backend.take().expect("a renderer");
    let renderer = backend.renderer();
    let scale = Scale::from(s.scale);
    let looks = elements
        .iter()
        .map(|e| Look {
            same_id_as: elements.iter().position(|o| o.id() == e.id()).unwrap(),
            commit: e
                .current_commit()
                .distance(Some(Default::default()))
                .unwrap_or(usize::MAX),
            location: e.location(scale),
            geometry: e.geometry(scale),
            src: e.src(),
            transform: e.transform(),
            alpha: e.alpha(),
            kind: e.kind(),
            opaque: e.opaque_regions(scale).iter().copied().collect(),
            damage: e.damage_since(scale, None).to_vec(),
            framebuffer_effect: e.is_framebuffer_effect(),
            storage: e.underlying_storage(renderer).map(|storage| match storage {
                UnderlyingStorage::Wayland(_) => "a client's buffer",
                UnderlyingStorage::Memory(_) => "memory",
                UnderlyingStorage::SolidColor(_) => "a colour",
            }),
        })
        .collect();
    s.f.state().backend = Some(backend);
    looks
}

/// To the screen, its damage and direct scan-out an element is the same with
/// the rule: every trait method has a default, so one not passed on would
/// compile.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_screen_draws_the_same_elements_with_the_rule() {
    let _gl = gl::lock();
    let translucent = "\n[[window_rules]]\napp_id = \"secret-app\"\nopacity = 0.8\n";
    let Some(mut scenes) = open_and_hidden("capture rule, screen", translucent, 1.5, |s| {
        window_with_popup_and_subsurface(s);
        let window = &mut s.f.client(s.client).state.windows[0];
        window
            .surface
            .set_buffer_transform(wl_output::Transform::_90);
        window.attach_shm_buffer((100, 160), &GREEN_BGRA.repeat(100 * 160));
        window.commit();
        panels(s);
        let green = &mut s.f.client(s.client).state;
        green.paint = GREEN;
        s.view((10.0, 7.0), 0.9);
    }) else {
        return;
    };
    let mut frames = Vec::new();
    for s in &mut scenes {
        let elements = s.compose();
        let marked = elements
            .iter()
            .filter(|e| matches!(e, OutputRenderElements::Uncaptured(_)))
            .count();
        let look = looks(s, &elements);
        let (first, damaged) = s.screen(&elements);
        assert!(damaged, "the first frame is drawn");
        let elements = s.compose();
        let (_, idle) = s.screen(&elements);

        let bar = s.f.client(s.client).state.layers[0].surface.clone();
        let layer = s.f.client(s.client).layer(&bar);
        layer.attach_shm_buffer((300, 30), &[200, 40, 90, 255].repeat(300 * 30));
        layer.commit();
        s.f.roundtrip(s.client);
        let elements = s.compose();
        let (repainted, changed) = s.screen(&elements);
        assert!(!idle, "an idle frame draws nothing");
        assert!(
            changed && repainted.px != first.px,
            "a new picture is drawn"
        );
        frames.push((marked, look, first.px, repainted.px));
    }
    let (hidden, open) = (frames.pop().unwrap(), frames.pop().unwrap());
    assert_eq!(open.0, 0, "without the rule nothing is marked");
    assert!(hidden.0 > 6, "test setup bug: only {} marked", hidden.0);
    let looks = |is: fn(&Look) -> bool| hidden.1.iter().any(is);
    assert!(
        looks(|l| l.alpha < 1.0) && looks(|l| l.transform != Transform::Normal),
        "test setup bug: every element has the defaults"
    );
    assert_eq!(open.1, hidden.1);
    assert!(open.2 == hidden.2 && open.3 == hidden.3, "the same pixels");
}

/// A recorder waiting for a change learns nothing of what goes on inside a
/// hidden window, and is not stuck when something else changes.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_waiting_recorder_sleeps_while_a_hidden_window_repaints() {
    let _gl = gl::lock();
    let Some(mut s) = Scene::new("capture rule, parked", &toml(false, ""), 1.0) else {
        return;
    };
    let secret = s.window("secret-app", (200, 120), (160, 100));
    let other = s.window("other", (20, 20), (60, 60));
    let recorder = s.recorder;
    crate::render::refresh_foreign_toplevels(s.f.state());
    s.f.double_roundtrip(recorder);
    let name = s.output.name();
    let client = s.f.client(recorder);
    let sessions = [
        client.ext_capture_session(&s.globals, &name),
        client.ext_toplevel_capture_session(&s.globals, "secret-app"),
    ]
    .map(|(session, record)| (session_buffer(&mut s.f, recorder, &record), session));
    let frames = |s: &mut Scene| {
        sessions
            .each_ref()
            .map(|(buffer, session)| ext_frame(&mut s.f, recorder, session, buffer))
    };
    let pass = |s: &mut Scene| {
        let elements = s.compose();
        s.fulfil(&elements);
    };
    let repaint = |s: &mut Scene, surface: &WlSurface, bgra: [u8; 4], size: (i32, i32)| {
        let window = s.f.client(s.client).window(surface);
        window.attach_shm_buffer(size, &bgra.repeat((size.0 * size.1) as usize));
        window.commit();
        s.f.roundtrip(s.client);
    };

    let [output, window] = frames(&mut s);
    pass(&mut s);
    assert!(delivered(&output) && delivered(&window), "the first frames");

    let [output, window] = frames(&mut s);
    for shade in [100, 150, 200] {
        repaint(&mut s, &secret, [0, shade, 0, 255], (160, 100));
        pass(&mut s);
    }
    assert!(!delivered(&output), "the output's recorder sleeps");
    assert!(!delivered(&window), "the window's recorder sleeps");

    repaint(&mut s, &other, [90, 0, 90, 255], (60, 60));
    pass(&mut s);
    assert!(delivered(&output), "another window's repaint wakes it");
}

/// A hidden window with glass over it, and glass beside it that its blur
/// reaches.
fn window_under_and_beside_glass(s: &mut Scene) {
    s.window("secret-app", (200, 120), (160, 100));
    s.glass("glass-over", GLASS_OVER.0, GLASS_OVER.1);
    s.glass("glass-beside", (90, 100), (100, 90));
}

const GLASS_OVER: ((i32, i32), (u16, u16)) = ((300, 150), (200, 120));
const GLASS_OVER_RECT: (i32, i32, i32, i32) = (300, 150, 200, 120);

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn frost_that_took_in_a_hidden_window_is_in_no_picture() {
    let _gl = gl::lock();
    // The frost made for the picture's own frame, and one kept from before.
    for kept in [0, 3] {
        let Some(mut scenes) = open_and_hidden(
            "capture rule, frost",
            "",
            1.0,
            window_under_and_beside_glass,
        ) else {
            return;
        };
        for s in &mut scenes {
            s.idle(kept);
        }
        let pictures = assert_hidden_everywhere(&mut scenes, &[]);
        assert_eq!(pictures[0].black_box(), Some((195, 90, 364, 224)));

        let hidden = &mut scenes[1];
        let (screen, _) = hidden.pictures(&[]);
        let (x0, _, x1, _) = screen.bounds(is_green).unwrap();
        assert!(x0 < 190 && x1 > 370, "test setup bug: no green frost");

        hidden.place("secret-app", (-160, 0));
        let (screen, pictures) = hidden.pictures(&[]);
        assert!(
            pictures[0].part(GLASS_OVER_RECT) == screen.part(GLASS_OVER_RECT),
            "with the hidden window gone the frost is in the picture again"
        );
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn frost_cut_from_a_backdrop_with_a_hidden_panel_is_in_no_picture() {
    let _gl = gl::lock();
    let Some(mut scenes) = open_and_hidden("capture rule, shared frost", "", 1.0, |s| {
        let left = zwlr_layer_surface_v1::Anchor::Bottom | zwlr_layer_surface_v1::Anchor::Left;
        let bar = super::map_top_layer(&mut s.f, s.client, "secret-low", (200, 60), Some(left));
        let layer = s.f.client(s.client).layer(&bar);
        layer.set_configure_props(LayerConfigureProps {
            layer: Some(zwlr_layer_shell_v1::Layer::Bottom),
            ..Default::default()
        });
        layer.commit();
        s.glass("glass-left", (10, 20), (300, 360));
        s.glass("glass-right", (330, 20), (300, 360));
        s.idle(2);
        let shared = &s.f.state().render.shared_blur[&s.output.name()];
        assert!(
            shared.textures.is_some() && !shared.stale,
            "test setup bug: every window renders its own backdrop"
        );
    }) else {
        return;
    };
    let (left, right) = ((10, 20, 300, 360), (330, 20, 300, 360));
    let is_shown = |screen: &Picture, rect| screen.part(rect).into_iter().any(is_green);
    let [open, hidden] = &mut scenes;
    let (_, shown) = open.pictures_of_output();
    let (screen, pictures) = hidden.pictures_of_output();
    assert!(is_shown(&screen, left), "test setup bug: no green frost");
    for (open, hidden) in shown.iter().zip(&pictures) {
        assert!(open.green() > 0, "{}", open.way);
        assert_eq!(hidden.green(), 0, "{}", hidden.way);
    }

    // The backdrop keeps its picture while the panel is only moved, so a window
    // that takes its frost anew still gets the panel's old place.
    let bar = hidden.f.client(hidden.client).state.layers[0]
        .surface
        .clone();
    let layer = hidden.f.client(hidden.client).layer(&bar);
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(zwlr_layer_surface_v1::Anchor::Bottom | zwlr_layer_surface_v1::Anchor::Right),
        ..Default::default()
    });
    layer.commit();
    hidden.f.double_roundtrip(hidden.client);
    hidden.place("glass-left", (12, 20));
    let left = (12, 20, 300, 360);
    let (screen, pictures) = hidden.pictures_of_output();
    assert!(is_shown(&screen, left), "test setup bug: a new backdrop");
    for picture in &pictures {
        assert_eq!(picture.green(), 0, "moved: {}", picture.way);
    }

    hidden.f.client(hidden.client).layer(&bar).attach_null();
    hidden.f.client(hidden.client).layer(&bar).commit();
    hidden.f.double_roundtrip(hidden.client);
    let (screen, pictures) = hidden.pictures_of_output();
    for rect in [left, right] {
        assert!(!is_shown(&screen, rect), "test setup bug: the panel stays");
        assert!(
            pictures[0].part(rect) == screen.part(rect),
            "with the hidden panel gone the frost is in the picture again"
        );
    }
}

/// A rule for a panel counts at once, for the frost a window above it keeps as
/// well.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_reload_that_hides_a_panel_takes_the_kept_frost_over_it_out() {
    let _gl = gl::lock();
    let Some(mut s) = Scene::new("capture rule, reload", &toml(true, ""), 1.0) else {
        return;
    };
    super::map_top_layer(&mut s.f, s.client, "secret-note", (80, 60), None);
    s.glass("glass", (80, -120), (120, 90));
    s.view((0.0, -200.0), 1.0);
    let glass = (80, 80, 120, 90);
    s.idle(3);
    for capture in [false, true, false] {
        s.f.state().reload_config_from_contents(&toml(capture, ""));
        s.f.state().pending_mode_changes.clear();
        let (screen, pictures) = s.pictures_of_output();
        assert!(
            screen.part(glass).into_iter().any(is_green),
            "test setup bug: no green frost"
        );
        for picture in &pictures {
            if capture {
                assert!(picture.px == screen.px, "{} shows it again", picture.way);
            } else {
                assert_eq!(picture.green(), 0, "{}", picture.way);
            }
        }
    }
}

/// The blur behind a hidden window has the window's shape.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_hidden_windows_own_frost_is_hidden_with_it() {
    let _gl = gl::lock();
    let blurred = "\n[[window_rules]]\napp_id = \"secret-app\"\nblur = true\nopacity = 0.5\n";
    let Some(scenes) = open_and_hidden("capture rule, own frost", blurred, 1.0, |s| {
        s.window("secret-app", (200, 120), (160, 100));
    }) else {
        return;
    };
    let bare_frosts = scenes.map(|mut s| {
        let elements = s.compose();
        let frosts = elements
            .iter()
            .filter(|e| matches!(e, OutputRenderElements::Blur(_)));
        frosts.count()
    });
    assert_eq!(bare_frosts, [1, 0]);
}
