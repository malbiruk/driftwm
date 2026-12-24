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
use driftwm::config::BTN_LEFT;
use driftwm::desktop_entry::DesktopEntryCache;
use serde_json::Value;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::{Element, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::gles::GlesTexture;
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Bind, Color32F, ExportMem, Frame, Offscreen, Renderer};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Physical, Point, Rectangle, Scale, Size, Transform};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing::span::{self, Attributes};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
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
use super::input_backend::{
    FakeDevice, pen_proximity_in, pen_to, pointer_to, pointer_to_screen, press, release,
    tablet_added,
};
use super::real::TempDir;
use super::{Fixture, gl, window_by_app_id};
use crate::ipc::protocol::{ScreenshotTarget, WindowSelector};
use crate::render::OutputRenderElements;
use crate::state::SuspendedId;

const OUTPUT: (i32, i32) = (640, 400);
/// The part of the output a region capture takes, over the hidden window.
const REGION: (i32, i32, i32, i32) = (150, 90, 200, 150);

/// What the hidden client paints, as a single-pixel buffer and in shm.
const GREEN: [u32; 4] = [0, u32::MAX, 0, u32::MAX];
/// Where [`Scene::drag`] takes its icon, on the screen.
const ICON: (i32, i32, i32, i32) = (210, 40, 40, 30);
pub(super) const GREEN_BGRA: [u8; 4] = [0, 255, 0, 255];
/// What a `glass*` window paints: see-through, and no colour of its own.
const GLASS_BGRA: [u8; 4] = [0, 0, 0, 90];

/// `secret*` is hidden unless `capture`, with driftwm's own green chrome.
/// `glass*` blurs what is behind it.
pub(super) fn toml(capture: bool, more: &str) -> String {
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
pub(super) struct Picture {
    pub(super) way: &'static str,
    width: i32,
    pub(super) px: Vec<[u8; 3]>,
}

/// Bounds of a set of pixels: x and y of the first and the last.
type Bounds = (i32, i32, i32, i32);

impl Picture {
    fn new(way: &'static str, width: i32, px: Vec<[u8; 3]>) -> Self {
        assert!(!px.is_empty(), "{way}: an empty picture shows nothing");
        Self { way, width, px }
    }

    pub(super) fn green(&self) -> usize {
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

pub(super) fn is_green([r, g, b]: [u8; 3]) -> bool {
    g > r.max(b).saturating_add(8)
}

fn is_black(p: [u8; 3]) -> bool {
    p == [0; 3]
}

pub(super) struct Scene {
    pub(super) f: Fixture,
    pub(super) output: Output,
    pub(super) size: (i32, i32),
    /// Scale and tile size of the tiled screenshot.
    tiles: (f64, i32),
    scale: f64,
    /// Paints green, under the names `secret*`.
    pub(super) client: ClientId,
    pub(super) recorder: ClientId,
    pub(super) globals: Globals,
    /// The screen's own damage tracking and buffer, one frame old after the
    /// first.
    tracker: OutputDamageTracker,
    texture: GlesTexture,
    age: usize,
}

impl Scene {
    /// `None` when this machine has no EGL.
    fn new(test: &str, toml: &str, scale: f64) -> Option<Self> {
        Self::sized(test, toml, scale, OUTPUT, (2.0, 97))
    }

    pub(super) fn sized(
        test: &str,
        toml: &str,
        scale: f64,
        size: (i32, i32),
        tiles: (f64, i32),
    ) -> Option<Self> {
        let mut renderer = gl::surfaceless_renderer(test)?;
        let mut f = Fixture::with_config(super::config(toml));
        let output = f.add_output_scaled(1, (size.0 as u16, size.1 as u16), scale);
        let texture = Offscreen::<GlesTexture>::create_buffer(
            &mut renderer,
            Fourcc::Abgr8888,
            Size::from(size),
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
            size,
            tiles,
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
    pub(super) fn glass(&mut self, app_id: &str, at: (i32, i32), size: (u16, u16)) -> WlSurface {
        let surface = self.open_glass(app_id, size);
        self.place(app_id, at);
        surface
    }

    pub(super) fn open_glass(&mut self, app_id: &str, size: (u16, u16)) -> WlSurface {
        let texels = (i32::from(size.0), i32::from(size.1));
        let pixels = GLASS_BGRA.repeat((texels.0 * texels.1) as usize);
        super::map_window_shm(&mut self.f, self.client, app_id, size, texels, &pixels)
    }

    pub(super) fn close(&mut self, surface: &WlSurface) {
        self.f.client(self.client).window(surface).destroy();
        self.f.roundtrip(self.client);
    }

    fn tick(&mut self, ticks: usize) {
        for _ in 0..ticks {
            self.f.state().tick_window_animations(super::TICK);
        }
    }

    /// Answers the last configure with a green picture of the size it asks for.
    pub(super) fn answer(&mut self, surface: &WlSurface) {
        self.f.double_roundtrip(self.client);
        let window = self.f.client(self.client).window(surface);
        let (w, h) = window.configures_received.last().unwrap().1.size;
        window.set_size(w as u16, h as u16);
        window.attach_shm_buffer((w, h), &GREEN_BGRA.repeat((w * h) as usize));
        window.ack_last_and_commit();
        self.f.double_roundtrip(self.client);
    }

    /// The green client is the X bridge from here on.
    pub(super) fn x_bridge(&mut self) {
        self.client = self.f.add_x_bridge_client();
        self.f.client(self.client).state.paint = GREEN;
    }

    /// Moves the mouse to canvas `at`, and gives it a green image there, of the
    /// size of [`ICON`].
    pub(super) fn pointer_image(&mut self, at: (f64, f64)) -> WlSurface {
        pointer_to(&mut self.f, &FakeDevice::mouse(), Point::from(at));
        self.f.roundtrip(self.client);
        let client = self.f.client(self.client);
        let image = client.create_icon_surface();
        client.set_pointer_image(Some(&image));
        client
            .state
            .paint_surface(&image, (ICON.2 as u16, ICON.3 as u16));
        self.f.double_roundtrip(self.client);
        image
    }

    /// Whether the pictures show the green image that the screen has at `(x, y)`.
    fn image_is_shown(&mut self, (x, y): (i32, i32)) -> bool {
        let (screen, pictures) = self.pictures_of_output();
        let in_sight = |p: &Picture| p.part((x, y, ICON.2, ICON.3)).into_iter().all(is_green);
        assert!(in_sight(&screen), "the screen shows it at {x}, {y}");
        let shown = pictures.iter().any(in_sight);
        let green = pictures.iter().any(|p| p.green() > 0);
        assert_eq!(green, shown, "a part of it at {x}, {y}");
        shown
    }

    /// Presses the mouse at canvas `at`, drags a green icon out of `from` and
    /// moves it to [`ICON`].
    pub(super) fn drag(&mut self, from: &WlSurface, at: (f64, f64)) {
        self.press(at);
        self.carry(from);
    }

    fn press(&mut self, at: (f64, f64)) {
        let mouse = FakeDevice::mouse();
        self.f.client(self.client).get_data_device();
        self.f.double_roundtrip(self.client);
        pointer_to(&mut self.f, &mouse, Point::from(at));
        press(&mut self.f, &mouse, BTN_LEFT);
        self.f.roundtrip(self.client);
    }

    fn carry(&mut self, from: &WlSurface) {
        let client = self.f.client(self.client);
        let serial = client
            .state
            .pointer_button_serial
            .expect("it has the press");
        let icon = client.create_icon_surface();
        client.start_drag_with_icon(from, Some(&icon), serial);
        client
            .state
            .paint_surface(&icon, (ICON.2 as u16, ICON.3 as u16));
        self.f.double_roundtrip(self.client);
        let to = Point::from((f64::from(ICON.0), f64::from(ICON.1)));
        pointer_to_screen(&mut self.f, &FakeDevice::mouse(), to);
    }

    /// Makes `app_ids` apps that can be started again, so that their windows
    /// can be suspended.
    pub(super) fn apps(&mut self, dir: &TempDir, app_ids: &[&str]) {
        inject_apps(&mut self.f, dir, app_ids);
    }

    pub(super) fn stand_ins(&mut self) -> Vec<SuspendedId> {
        let windows = self.f.state().stage.windows();
        windows
            .filter_map(|w| w.suspended().map(|s| s.id))
            .collect()
    }

    /// `frames` on the screen, with nothing captured.
    pub(super) fn idle(&mut self, frames: usize) {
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

    pub(super) fn view(&mut self, camera: (f64, f64), zoom: f64) {
        super::park_view(&mut self.f, Point::from(camera), zoom);
    }

    /// A popup beside its parent's top left corner, outside of it.
    pub(super) fn popup(&mut self, parent: &WlSurface, layer: bool) -> WlSurface {
        self.popup_by(parent, layer, (-10, 0))
    }

    /// A popup whose bottom right corner is `offset` from its parent's top left.
    pub(super) fn popup_by(
        &mut self,
        parent: &WlSurface,
        layer: bool,
        offset: (i32, i32),
    ) -> WlSurface {
        let props = PopupProps {
            size: (40, 30),
            anchor_rect: (0, 0, 1, 1),
            anchor: Anchor::TopLeft,
            gravity: Gravity::TopLeft,
            offset,
            ..Default::default()
        };
        let popup = if layer {
            super::map_layer_popup_with(&mut self.f, self.client, parent, props)
        } else {
            super::map_popup_with(&mut self.f, self.client, parent, props)
        };
        let surface = popup;
        let popup = self.f.client(self.client).popup(&surface);
        popup.set_size(40, 30);
        popup.commit();
        self.f.roundtrip(self.client);
        surface
    }

    /// Fills memory with green and gives it back, for the textures made after.
    /// They hold what is in there until something is drawn.
    pub(super) fn leave_green_in_memory(&mut self) {
        let mut backend = self.f.state().backend.take().expect("a renderer");
        let renderer = backend.renderer();
        let size = Size::from(self.size);
        let mut old: Vec<GlesTexture> = (0..4)
            .map(|_| Offscreen::create_buffer(renderer, Fourcc::Abgr8888, size).expect("a texture"))
            .collect();
        for texture in &mut old {
            let mut target = renderer.bind(texture).expect("bind the texture");
            let mut frame = renderer
                .render(&mut target, Size::from(self.size), Transform::Normal)
                .expect("draw into the texture");
            let all = [Rectangle::from_size(Size::from(self.size))];
            frame
                .clear(Color32F::new(0.0, 1.0, 0.0, 1.0), &all)
                .expect("fill it");
            let _ = frame.finish().expect("finish it");
        }
        drop(old);
        renderer.cleanup_texture_cache().expect("free them");
        self.f.state().backend = Some(backend);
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
        if matches!(state.cursor.cursor_status, CursorImageStatus::Named(_)) {
            state.cursor.cursor_status = CursorImageStatus::Hidden;
        }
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
                Rectangle::from_size(Size::from(self.size)),
                Fourcc::Abgr8888,
            )
            .expect("read the screen");
        let bytes = renderer.map_texture(&mapping).expect("map the screen");
        let px = rgba_to_rgb(bytes);
        drop(target);
        self.f.state().backend = Some(backend);
        (Picture::new("the screen", self.size.0, px), damaged)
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
    pub(super) fn pictures(&mut self, apps: &[&str]) -> (Picture, Vec<Picture>) {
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
            out.retain(|picture| picture.width == self.size.0);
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
        let (scale, tile) = self.tiles;
        out.push(self.screenshot("a tiled screenshot", &target, scale, tile));
        for app in apps {
            let target = ScreenshotTarget::Window {
                window: Some(WindowSelector::AppId((*app).to_owned())),
            };
            out.push(self.screenshot("a screenshot of the window", &target, 1.0, 4096));
        }
        (screen, out)
    }

    pub(super) fn screenshot(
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
        // The clients leave after this.
        self.f.state().config.session.suspend_on_close = false;
        for id in self.stand_ins() {
            self.f.state().dismiss_suspended(id);
        }
        // What fades holds on to the caches of what it shows.
        self.tick(super::MAX_TICKS);
    }
}

fn inject_apps(f: &mut Fixture, dir: &TempDir, app_ids: &[&str]) {
    for app in app_ids {
        let entry = format!("[Desktop Entry]\nType=Application\nName={app}\nExec={app}\n");
        std::fs::write(dir.path().join(format!("{app}.desktop")), entry).unwrap();
    }
    let dirs = vec![dir.path().to_path_buf()];
    f.state().desktop_entry_cache = Some(DesktopEntryCache::new(dirs));
}

fn rgba_to_rgb(bytes: &[u8]) -> Vec<[u8; 3]> {
    let pixels = bytes.as_chunks::<4>().0;
    pixels.iter().map(|p| [p[0], p[1], p[2]]).collect()
}

pub(super) fn shm_picture(
    way: &'static str,
    buffer: &CaptureBuffer,
    (w, h): (i32, i32),
) -> Picture {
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
    assert_hidden(open.pictures(apps), hidden.pictures(apps))
}

/// [`assert_hidden_everywhere`] for what a picture of the canvas leaves out
/// anyway.
fn assert_hidden_on_output([open, hidden]: &mut [Scene; 2]) -> Vec<Picture> {
    assert_hidden(open.pictures_of_output(), hidden.pictures_of_output())
}

fn assert_hidden(
    (open_screen, open): (Picture, Vec<Picture>),
    (screen, hidden): (Picture, Vec<Picture>),
) -> Vec<Picture> {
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

/// The damage is what is new since `seen`, each element's commit in an earlier
/// frame, or all of it.
fn looks(
    s: &mut Scene,
    elements: &[OutputRenderElements],
    seen: Option<&[CommitCounter]>,
) -> Vec<Look> {
    let mut backend = s.f.state().backend.take().expect("a renderer");
    let renderer = backend.renderer();
    let scale = Scale::from(s.scale);
    let looks = elements
        .iter()
        .enumerate()
        .map(|(i, e)| Look {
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
            damage: e.damage_since(scale, seen.map(|seen| seen[i])).to_vec(),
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
        let window = s.f.client(s.client).state.windows[0].surface.clone();
        s.drag(&window, (280.0, 170.0));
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
        let look = looks(s, &elements, None);
        let (first, damaged) = s.screen(&elements);
        assert!(damaged, "the first frame is drawn");
        let elements = s.compose();
        let (_, idle) = s.screen(&elements);

        let seen: Vec<_> = elements.iter().map(|e| e.current_commit()).collect();
        let client = s.f.client(s.client);
        client.state.windows[0].repaint_part((10, 20, 30, 40));
        s.f.roundtrip(s.client);
        let elements = s.compose();
        let part = looks(s, &elements, Some(&seen));
        let damaged = |l: &&Look| !l.damage.is_empty();
        let damaged: Vec<_> = part.iter().filter(damaged).collect();
        assert_eq!(damaged.len(), 1, "test setup bug");
        assert!(damaged[0].damage[0].size.w < damaged[0].geometry.size.w / 2);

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
        frames.push((marked, [look, part], first.px, repainted.px));
        release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
        s.f.double_roundtrip(s.client);
    }
    let (hidden, open) = (frames.pop().unwrap(), frames.pop().unwrap());
    assert_eq!(open.0, 0, "without the rule nothing is marked");
    assert!(hidden.0 > 6, "test setup bug: only {} marked", hidden.0);
    let looks = |is: fn(&Look) -> bool| hidden.1[0].iter().any(is);
    assert!(
        looks(|l| l.alpha < 1.0)
            && looks(|l| l.transform != Transform::Normal)
            && looks(|l| l.kind == Kind::Cursor),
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

/// A panel below the windows, in the bottom left corner.
fn low_panel(s: &mut Scene) -> WlSurface {
    let left = zwlr_layer_surface_v1::Anchor::Bottom | zwlr_layer_surface_v1::Anchor::Left;
    let bar = super::map_top_layer(&mut s.f, s.client, "secret-low", (200, 60), Some(left));
    let layer = s.f.client(s.client).layer(&bar);
    layer.set_configure_props(LayerConfigureProps {
        layer: Some(zwlr_layer_shell_v1::Layer::Bottom),
        ..Default::default()
    });
    layer.commit();
    bar
}

/// The whole texture with the frost of `window`, and whether it was made for
/// that window alone.
#[allow(clippy::disallowed_methods)] // read back here, and goes nowhere
fn frost_texture(s: &mut Scene, window: &str) -> (Vec<[u8; 3]>, bool) {
    let window = window_by_app_id(&mut s.f, window).expect("it is open");
    let key = (s.output.name(), super::server_surface(&window).id());
    let mut backend = s.f.state().backend.take().expect("a renderer");
    let renderer = backend.renderer();
    let cache = s.f.state().render.blur_cache.get_mut(&key);
    let cache = cache.expect("it has frost");
    let all = Rectangle::from_size((cache.alloc.w, cache.alloc.h).into());
    let target = renderer.bind(&mut cache.texture).expect("bind the frost");
    let mapping = renderer
        .copy_framebuffer(&target, all, Fourcc::Abgr8888)
        .expect("read the frost");
    let px = rgba_to_rgb(renderer.map_texture(&mapping).expect("map the frost"));
    drop(target);
    let alone = cache.pads.is_some();
    s.f.state().backend = Some(backend);
    (px, alone)
}

/// How many passes `run` draws on this thread.
fn passes(run: impl FnOnce()) -> usize {
    struct Count(Arc<AtomicUsize>);
    impl<S: tracing::Subscriber> Layer<S> for Count {
        fn on_new_span(&self, span: &Attributes<'_>, _: &span::Id, _: Context<'_, S>) {
            if span.metadata().name() == "renderer_gles2_frame" {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    let count = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(Count(count.clone()));
    tracing::subscriber::with_default(subscriber, run);
    count.load(Ordering::Relaxed)
}

/// The textures are cleared in passes that draw anyway. One more would be a
/// flush and a fence on each frame of a pan or a zoom, with or without the rule.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn frost_is_rebuilt_in_no_more_passes_than_it_needs() {
    let _gl = gl::lock();
    // One window over another makes its frost for itself, in textures that are
    // new for each new size.
    for (alone, pan, zoom, resize) in [(false, 11, 13, 3), (true, 20, 21, 11)] {
        let Some(mut s) = Scene::new("capture rule, passes", &toml(true, ""), 1.0) else {
            return;
        };
        if alone {
            s.glass("under", (100, 60), (60, 60));
        }
        let glass = s.glass("glass-left", (10, 20), (300, 360));
        s.glass("glass-right", (330, 20), (300, 360));
        s.idle(8);
        let made_alone = frost_texture(&mut s, "glass-left").1;
        assert_eq!(made_alone, alone, "test setup bug: the other kind of frost");
        let frame = |s: &mut Scene| passes(|| drop(s.compose()));
        assert_eq!(frame(&mut s), 0, "nothing changed");
        s.view((2.0, 0.0), 1.0);
        assert_eq!(frame(&mut s), pan, "a pan, alone: {alone}");
        s.view((2.0, 0.0), 0.99);
        assert_eq!(frame(&mut s), zoom, "a zoom, alone: {alone}");

        let window = s.f.client(s.client).window(&glass);
        window.set_size(300, 350);
        window.attach_shm_buffer((300, 350), &GLASS_BGRA.repeat(300 * 350));
        window.commit();
        s.f.double_roundtrip(s.client);
        assert_eq!(frame(&mut s), resize, "a new size, alone: {alone}");
    }
}

/// The texture is bigger than its window, and a filter can read one texel past
/// the window's part of it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn frost_keeps_nothing_beside_a_window_that_shrank() {
    let _gl = gl::lock();
    for alone in [false, true] {
        let Some(mut s) = Scene::new("capture rule, shrunk frost", &toml(true, ""), 1.0) else {
            return;
        };
        let bar = low_panel(&mut s);
        if alone {
            s.glass("under", (100, 60), (60, 60));
        }
        let glass = s.glass("glass-left", (10, 20), (300, 360));
        s.glass("glass-right", (330, 20), (300, 360));
        s.idle(2);
        let (before, made_alone) = frost_texture(&mut s, "glass-left");
        assert_eq!(made_alone, alone, "test setup bug: the other kind of frost");
        assert!(before.iter().any(|p| is_green(*p)), "test setup bug");

        let window = s.f.client(s.client).window(&glass);
        window.set_size(300, 350);
        window.attach_shm_buffer((300, 350), &GLASS_BGRA.repeat(300 * 350));
        window.commit();
        let layer = s.f.client(s.client).layer(&bar);
        layer.attach_null();
        layer.commit();
        s.f.double_roundtrip(s.client);
        s.idle(2);
        let (after, _) = frost_texture(&mut s, "glass-left");
        assert_eq!(before.len(), after.len(), "test setup bug: a new texture");
        assert!(!after.iter().any(|p| is_green(*p)), "alone: {alone}");
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn frost_cut_from_a_backdrop_with_a_hidden_panel_is_in_no_picture() {
    let _gl = gl::lock();
    let Some(mut scenes) = open_and_hidden("capture rule, shared frost", "", 1.0, |s| {
        low_panel(s);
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

    // The backdrop keeps its picture while the panel is only moved. So does the
    // frost of a window that stays, and one that moves takes the panel's old
    // place anew.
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
    for glass in [(10, 20), (12, 20)] {
        if glass != (left.0, left.1) {
            hidden.place("glass-left", glass);
        }
        let (screen, pictures) = hidden.pictures_of_output();
        assert!(is_shown(&screen, left), "test setup bug: a new backdrop");
        for picture in &pictures {
            assert_eq!(picture.green(), 0, "glass at {glass:?}: {}", picture.way);
        }
    }
    let left = (12, 20, 300, 360);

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

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_hidden_window_that_closes_fades_out_in_no_picture() {
    let _gl = gl::lock();
    let Some(mut scenes) = open_and_hidden("capture rule, closing", "", 1.0, |s| {
        let window = s.window("secret-app", (200, 120), (160, 100));
        s.idle(1);
        s.close(&window);
        s.tick(2);
        let fading = s.f.state().closing_snapshots.len();
        assert_eq!(fading, 1, "test setup bug: it closes without a fade");
    }) else {
        return;
    };
    let pictures = assert_hidden_on_output(&mut scenes);
    assert_eq!(pictures[0].black_box(), None, "nor a fading box");
}

/// The old picture of a window lies over the new one while its size changes.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_old_picture_of_a_hidden_window_that_grows_is_in_no_picture() {
    let _gl = gl::lock();
    let Some(mut scenes) = open_and_hidden("capture rule, resize", "", 1.0, |s| {
        let surface = s.window("secret-app", (200, 120), (160, 100));
        s.idle(1);
        let window = window_by_app_id(&mut s.f, "secret-app").unwrap().into();
        let state = s.f.state();
        let loc = CanvasLoc::from((200, 120));
        state.resize_element_to(&window, Size::from((240, 150)), loc, false, None);
        s.answer(&surface);
        s.tick(2);
        let fades = s.f.state().resize_crossfades.len();
        assert_eq!(fades, 1, "test setup bug: it has no old picture");
    }) else {
        return;
    };
    assert_hidden_on_output(&mut scenes);
}

/// The stand-in shows the app's name, and the command that starts it again.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_stand_in_of_a_hidden_window_is_a_black_box_too() {
    let _gl = gl::lock();
    let desktop = TempDir::new();
    let session = "\n[session]\nsuspend_on_close = true\n";
    let Some(mut scenes) = open_and_hidden("capture rule, stand-in", session, 1.5, |s| {
        s.apps(&desktop, &["secret-app"]);
        let window = s.window("secret-app", (120, 60), (160, 100));
        let used = window_by_app_id(&mut s.f, "secret-app").unwrap();
        s.f.state().touch_young_window(&used);
        s.close(&window);
        // The window's own picture fades out over it first.
        s.tick(super::MAX_TICKS);
        s.view((3.4, 2.4), 1.3);
    }) else {
        return;
    };
    let shown = scenes[0].pictures(&[]).0.bounds(is_green);
    let pictures = assert_hidden_everywhere(&mut scenes, &[]);
    assert_eq!(pictures[0].black_box(), shown, "with its frame");

    // The app is back, and the stand-in fades out over its window.
    for s in &mut scenes {
        let id = s.stand_ins()[0];
        assert!(s.f.state().relaunch_suspended(id));
        let texels = (160, 100);
        let green = GREEN_BGRA.repeat(160 * 100);
        super::map_window_shm(&mut s.f, s.client, "secret-app", (160, 100), texels, &green);
        s.tick(2);
        let fades = s.f.state().standin_fades.len();
        assert_eq!(fades, 1, "test setup bug: the stand-in is not taken over");
    }
    assert_hidden_on_output(&mut scenes);
}

/// What a drag carries is a picture of what it was taken from.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_icon_of_a_drag_out_of_something_hidden_is_in_no_picture() {
    let _gl = gl::lock();
    type Origin = (&'static str, fn(&mut Scene) -> (WlSurface, (f64, f64)));
    fn tip(s: &mut Scene) -> WlSurface {
        let corner = zwlr_layer_surface_v1::Anchor::Bottom | zwlr_layer_surface_v1::Anchor::Right;
        super::map_top_layer(&mut s.f, s.client, "secret-tip", (90, 50), Some(corner))
    }
    let origins: [Origin; 7] = [
        ("a window", |s| {
            let window = s.window("secret-app", (200, 120), (160, 100));
            (window, (250.0, 170.0))
        }),
        ("a popup", |s| {
            let window = s.window("secret-app", (200, 120), (160, 100));
            (s.popup(&window, false), (170.0, 105.0))
        }),
        ("a subsurface", |s| {
            window_with_popup_and_subsurface(s);
            let window = s.f.client(s.client).state.windows[0].surface.clone();
            (window, (390.0, 160.0))
        }),
        ("a panel", |s| (tip(s), (600.0, 380.0))),
        ("a panel's popup", |s| {
            let panel = tip(s);
            (s.popup(&panel, true), (520.0, 335.0))
        }),
        ("a panel on the canvas", |s| {
            let note = super::map_top_layer(&mut s.f, s.client, "secret-note", (80, 60), None);
            s.view((0.0, -200.0), 1.0);
            (note, (100.0, -100.0))
        }),
        ("a window without the rule", |s| {
            let window = s.glass("plain", (200, 120), (160, 100));
            (window, (250.0, 170.0))
        }),
    ];
    for (what, origin) in origins {
        let Some(scenes) = open_and_hidden("capture rule, drag", "", 1.0, |s| {
            let (from, at) = origin(s);
            s.drag(&from, at);
        }) else {
            return;
        };
        let [open, hidden] = scenes.map(|mut s| {
            let (screen, pictures) = s.pictures_of_output();
            let in_sight = |p: &Picture| p.part(ICON).into_iter().all(is_green);
            assert!(in_sight(&screen), "{what}: the screen shows the icon");
            release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
            s.f.double_roundtrip(s.client);
            // A wlr copy never has the pointer or what it carries.
            pictures.iter().any(in_sight)
        });
        assert!(open, "{what}: without the rule");
        assert_eq!(hidden, what == "a window without the rule", "{what}");
    }
}

/// A rule counts for the windows that open after it, also once it is gone from
/// the file.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_reload_changes_nothing_for_an_open_window() {
    let _gl = gl::lock();
    let Some(mut s) = Scene::new("capture rule, reloads", &toml(true, ""), 1.0) else {
        return;
    };
    let reload = |s: &mut Scene, capture| {
        s.f.state().reload_config_from_contents(&toml(capture, ""));
        s.f.state().pending_mode_changes.clear();
    };
    s.window("secret-old", (40, 60), (100, 80));
    reload(&mut s, false);
    s.window("secret-new", (300, 200), (100, 80));
    for capture in [false, true] {
        reload(&mut s, capture);
        let (_, pictures) = s.pictures_of_output();
        for picture in pictures {
            let green = |rect| picture.part(rect).into_iter().any(is_green);
            assert!(green((40, 60, 100, 80)), "{}: the old one", picture.way);
            assert!(!green((300, 200, 100, 80)), "{}: the new one", picture.way);
        }
    }
}

/// Pressed in a window that is closed by the time the drag starts, so nothing
/// says whether a rule hid it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_icon_of_a_drag_out_of_nothing_is_hidden_once_there_is_a_rule() {
    let _gl = gl::lock();
    let Some(scenes) = open_and_hidden("capture rule, drag out of nothing", "", 1.0, |s| {
        let window = s.window("plain", (200, 120), (160, 100));
        s.press((250.0, 170.0));
        let closing = s.f.client(s.client).window(&window);
        closing.xdg_toplevel.destroy();
        closing.xdg_surface.destroy();
        s.f.double_roundtrip(s.client);
        s.carry(&window);
        assert!(s.f.state().dnd_icon.is_some(), "test setup bug: no drag");
    }) else {
        return;
    };
    let shown = scenes.map(|mut s| {
        let (_, pictures) = s.pictures_of_output();
        release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
        s.f.double_roundtrip(s.client);
        pictures
            .iter()
            .any(|p| p.part(ICON).into_iter().all(is_green))
    });
    assert_eq!(shown, [true, false]);
}

/// A client's own image for the pointer can show what its window shows.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_pointer_image_of_a_client_that_hides_something_is_in_no_picture() {
    let _gl = gl::lock();
    type Case = (&'static str, bool, fn(&mut Scene));
    let cases: [Case; 5] = [
        ("a window", true, |s| {
            s.window("secret-app", (200, 120), (160, 100));
        }),
        ("a panel", true, |s| {
            super::map_top_layer(&mut s.f, s.client, "secret-tip", (90, 50), None);
        }),
        ("a panel on the canvas", true, |s| {
            super::map_top_layer(&mut s.f, s.client, "secret-note", (80, 60), None);
        }),
        ("nothing", false, |_| ()),
        ("nothing, beside a client that does", false, |s| {
            let client = s.client;
            s.client = s.f.add_client();
            s.window("secret-app", (200, 120), (160, 100));
            s.client = client;
        }),
    ];
    for (what, hides, open) in cases {
        let Some(scenes) = open_and_hidden("capture rule, pointer", "", 1.0, |s| {
            open(s);
            s.glass("plain", (20, 300), (100, 80));
            s.pointer_image((30.0, 310.0));
        }) else {
            return;
        };
        let [open, hidden] = scenes.map(|mut s| {
            let (screen, pictures) = s.pictures_of_output();
            let image = (30, 310, ICON.2, ICON.3);
            let in_sight = |p: &Picture| p.part(image).into_iter().all(is_green);
            assert!(in_sight(&screen), "{what}: the screen shows it");
            // A wlr copy never has the pointer.
            pictures.iter().any(in_sight)
        });
        assert!(open, "{what}: without the rule");
        assert_eq!(hidden, !hides, "{what}");
    }
}

/// While a button is held, a client's pointer image outlives the window it was
/// set for, and the client can set it again.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_pointer_image_stays_hidden_when_its_window_closes_until_the_pointer_enters_another() {
    let _gl = gl::lock();
    for capture in [true, false] {
        let Some(mut s) = Scene::new("capture rule, held button", &toml(capture, ""), 1.0) else {
            return;
        };
        s.glass("plain", (20, 200), (100, 80));
        let secret = s.window("secret-app", (200, 120), (160, 100));
        s.press((250.0, 170.0));
        let image = s.pointer_image((250.0, 170.0));
        s.close(&secret);
        s.tick(super::MAX_TICKS);
        assert_eq!(s.image_is_shown((250, 170)), capture, "still held");
        s.f.client(s.client).hide_pointer_cursor();
        s.f.client(s.client).set_pointer_image(Some(&image));
        s.f.double_roundtrip(s.client);
        assert_eq!(s.image_is_shown((250, 170)), capture, "set again");

        let mouse = FakeDevice::mouse();
        release(&mut s.f, &mouse, BTN_LEFT);
        pointer_to(&mut s.f, &mouse, Point::from((30.0, 210.0)));
        s.f.double_roundtrip(s.client);
        // The same surface, as a client can use one for all its images.
        s.f.client(s.client).set_pointer_image(Some(&image));
        s.f.double_roundtrip(s.client);
        assert!(s.image_is_shown((30, 210)), "over a window that shows");
    }
}

/// The app that something is dragged out of sets the pointer image until the
/// drop. The window dropped on gets a plain pointer, not that image.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_pointer_image_of_a_drag_ends_with_the_drop() {
    let _gl = gl::lock();
    for capture in [true, false] {
        let Some(mut s) = Scene::new("capture rule, drop", &toml(capture, ""), 1.0) else {
            return;
        };
        s.glass("plain", (20, 200), (100, 80));
        let secret = s.window("secret-app", (200, 120), (160, 100));
        s.press((250.0, 170.0));
        let image = s.pointer_image((250.0, 170.0));
        let client = s.f.client(s.client);
        let serial = client.state.pointer_button_serial.unwrap();
        client.start_drag(&secret, serial);
        s.f.double_roundtrip(s.client);
        let mouse = FakeDevice::mouse();
        // The first move of a drag takes the pointer off its surface.
        pointer_to(&mut s.f, &mouse, Point::from((260.0, 180.0)));
        s.f.client(s.client).set_pointer_image(Some(&image));
        s.f.double_roundtrip(s.client);
        s.close(&secret);
        s.tick(super::MAX_TICKS);
        s.f.client(s.client).set_pointer_image(Some(&image));
        s.f.double_roundtrip(s.client);
        assert_eq!(s.image_is_shown((260, 180)), capture, "dragged");

        pointer_to(&mut s.f, &mouse, Point::from((30.0, 210.0)));
        release(&mut s.f, &mouse, BTN_LEFT);
        s.f.double_roundtrip(s.client);
        let (screen, pictures) = s.pictures_of_output();
        for picture in pictures.iter().chain([&screen]) {
            assert_eq!(picture.green(), 0, "{}: dropped", picture.way);
        }
    }
}

/// With no button held the pointer isn't on the window that closed, so the next
/// image is for one that shows.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_next_pointer_image_shows_after_the_hidden_window_closed() {
    let _gl = gl::lock();
    for capture in [true, false] {
        let Some(mut s) = Scene::new("capture rule, next image", &toml(capture, ""), 1.0) else {
            return;
        };
        s.glass("plain", (20, 200), (100, 80));
        let secret = s.window("secret-app", (200, 120), (160, 100));
        let image = s.pointer_image((30.0, 210.0));
        s.close(&secret);
        s.tick(super::MAX_TICKS);
        assert_eq!(s.image_is_shown((30, 210)), capture, "set before");
        s.f.client(s.client).set_pointer_image(Some(&image));
        s.f.double_roundtrip(s.client);
        assert!(s.image_is_shown((30, 210)), "set after, capture {capture}");
    }
}

/// A resting pen stays with the client of a closed window, while the pointer it
/// takes along is on the next window already.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_image_of_a_pen_stays_hidden_when_its_window_closes_until_the_pen_enters_another() {
    let _gl = gl::lock();
    for capture in [true, false] {
        let Some(mut s) = Scene::new("capture rule, pen", &toml(capture, ""), 1.0) else {
            return;
        };
        s.f.client(s.client).get_tablet_seat();
        let pen = FakeDevice::tablet();
        tablet_added(&mut s.f, &pen);
        s.glass("plain", (180, 100), (200, 140));
        let secret = s.window("secret-app", (200, 120), (160, 100));
        pen_proximity_in(&mut s.f, &pen, Point::from((250.0, 170.0)));
        pen_to(&mut s.f, &pen, Point::from((250.0, 170.0)));
        s.f.double_roundtrip(s.client);
        let client = s.f.client(s.client);
        let image = client.create_icon_surface();
        let size = (ICON.2 as u16, ICON.3 as u16);
        client.state.paint_surface(&image, size);
        client.set_pen_image(&image);
        s.f.double_roundtrip(s.client);

        s.close(&secret);
        s.tick(super::MAX_TICKS);
        s.f.client(s.client).set_pen_image(&image);
        s.f.double_roundtrip(s.client);
        assert_eq!(s.image_is_shown((250, 170)), capture, "the pen rests");

        pen_to(&mut s.f, &pen, Point::from((260.0, 180.0)));
        s.f.double_roundtrip(s.client);
        s.f.client(s.client).set_pen_image(&image);
        s.f.double_roundtrip(s.client);
        assert!(s.image_is_shown((260, 180)), "over a window that shows");
    }
}

/// The X bridge puts a popup on the window that the pointer entered last,
/// which can be another app's. A client that speaks Wayland names its own.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_x_popup_on_another_apps_window_is_in_no_picture_beside_a_hidden_one() {
    let _gl = gl::lock();
    for x in [true, false] {
        let Some(mut scenes) = open_and_hidden("capture rule, x popup", "", 1.0, |s| {
            if x {
                s.x_bridge();
            }
            s.window("secret-app", (400, 200), (160, 100));
            let plain = s.glass("plain", (200, 120), (160, 100));
            s.popup_by(&plain, false, (60, 40));
        }) else {
            return;
        };
        if x {
            assert_hidden_everywhere(&mut scenes, &["plain"]);
            // The menu can outlive the window it was hidden for.
            let s = &mut scenes[1];
            let secret = s.f.client(s.client).state.windows[0].surface.clone();
            s.close(&secret);
            s.tick(super::MAX_TICKS);
        }
        let (screen, pictures) = scenes[1].pictures(&["plain"]);
        let popup = (220, 130, 40, 30);
        assert!(screen.part(popup).into_iter().all(is_green), "x: {x}");
        for picture in pictures {
            assert_eq!(picture.green() == 0, x, "x: {x}: {}", picture.way);
        }
    }
}

/// With no window to put a popup on, the X bridge sends it as a window without
/// an app_id.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_x_window_that_no_rule_can_name_is_hidden_beside_a_hidden_one() {
    let _gl = gl::lock();
    let Some(mut scenes) = open_and_hidden("capture rule, x window", "", 1.0, |s| {
        s.x_bridge();
        s.window("secret-app", (200, 120), (160, 100));
        s.window("", (400, 200), (80, 60));
    }) else {
        return;
    };
    let pictures = assert_hidden_everywhere(&mut scenes, &["secret-app", ""]);
    let box_px = pictures[0].part((400, 200, 80, 60));
    assert!(box_px.into_iter().all(is_black), "it has its box");
    let state = serde_json::to_value(crate::ipc::state_info(scenes[1].f.state())).unwrap();
    for window in state["windows"].as_array().unwrap() {
        assert_eq!(window["capture"], Value::from(false), "{window}");
    }

    // It can outlive the window it was hidden for, and then close with a fade.
    for s in &mut scenes {
        let windows = &s.f.client(s.client).state.windows;
        let [secret, menu] = [0, 1].map(|i| windows[i].surface.clone());
        s.close(&secret);
        s.tick(super::MAX_TICKS);
        s.close(&menu);
        s.tick(2);
        let fading = s.f.state().closing_snapshots.len();
        assert_eq!(fading, 1, "test setup bug: it closes without a fade");
    }
    assert_hidden_on_output(&mut scenes);
}

/// What the X bridge opens where nobody looks isn't drawn before the hidden
/// window closes.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn what_an_x_app_opens_unseen_stays_hidden_when_the_hidden_window_closes() {
    let _gl = gl::lock();
    for popup in [true, false] {
        let Some(mut scenes) = open_and_hidden("capture rule, unseen", "", 1.0, |s| {
            s.x_bridge();
            let secret = s.window("secret-app", (400, 200), (160, 100));
            let plain = s.glass("plain", (200, 120), (160, 100));
            if popup {
                s.popup_by(&plain, false, (60, 40));
            } else {
                s.window("", (220, 130), (40, 30));
            }
            s.close(&secret);
            s.tick(super::MAX_TICKS);
        }) else {
            return;
        };
        assert_hidden_everywhere(&mut scenes, &[]);
    }
}

/// An X11 app can name its window after the first picture. From then on the
/// rules for that name count, whatever the title, also for its stand-in.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_x_window_that_gets_its_name_late_is_hidden_only_if_a_rule_hides_that_name() {
    let _gl = gl::lock();
    let desktop = TempDir::new();
    let more = "\n[session]\nsuspend_on_close = true\n\n\
                [[window_rules]]\napp_id = \"titled\"\ntitle = \"Private*\"\ncapture = false\n";
    for (name, hidden) in [("plain", false), ("secret-late", true), ("titled", true)] {
        let Some(mut s) = Scene::new("capture rule, late name", &toml(false, more), 1.0) else {
            return;
        };
        s.apps(&desktop, &[name]);
        s.x_bridge();
        s.window("secret-app", (400, 200), (160, 100));
        let late = s.window("", (200, 120), (100, 80));
        let is_shown = |s: &mut Scene| {
            let (_, pictures) = s.pictures_of_output();
            pictures.iter().any(|p| p.green() > 0)
        };
        assert!(!is_shown(&mut s), "without a name");
        let window = s.f.client(s.client).window(&late);
        window.xdg_toplevel.set_app_id(name.to_owned());
        for title in ["Private notes", "Notes"] {
            let window = s.f.client(s.client).window(&late);
            window.xdg_toplevel.set_title(title.to_owned());
            s.f.double_roundtrip(s.client);
            assert_eq!(is_shown(&mut s), !hidden, "{name}, {title}");
        }

        let used = window_by_app_id(&mut s.f, name).unwrap();
        s.f.state().touch_young_window(&used);
        s.close(&late);
        s.tick(super::MAX_TICKS);
        assert_eq!(s.stand_ins().len(), 1, "test setup bug: no stand-in");
        assert_eq!(is_shown(&mut s), !hidden, "the stand-in of {name}");
    }
}

/// The popup of an input method goes from app to app, so an X11 window beside a
/// hidden one must not hide it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_popup_of_an_input_method_is_in_the_picture_beside_a_hidden_x_window() {
    let _gl = gl::lock();
    let Some(mut s) = Scene::new("capture rule, input method", &toml(false, ""), 1.0) else {
        return;
    };
    s.x_bridge();
    s.window("secret-app", (400, 200), (160, 100));
    s.glass("plain", (200, 120), (160, 100));
    let input_method = s.f.add_client();
    s.f.client(input_method).state.paint = GREEN;
    s.f.client(input_method).input_method_popup((40, 30));
    s.f.double_roundtrip(input_method);
    let popup = (200, 120, 40, 30);
    let (screen, pictures) = s.pictures_of_output();
    assert!(screen.part(popup).into_iter().all(is_green), "it is open");
    for picture in pictures {
        let shown = picture.part(popup).into_iter().all(is_green);
        assert!(shown, "{}", picture.way);
    }
}

/// `driftwm msg --json state` says of what the rule holds for that it is
/// hidden, and nothing of the rest.
#[test]
fn the_state_names_what_is_hidden() {
    let desktop = TempDir::new();
    let other = "\n[[window_rules]]\napp_id = \"plain*\"\nopacity = 0.9\n";
    let mut f = Fixture::with_config(super::config(&toml(false, other)));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    inject_apps(&mut f, &desktop, &["secret-gone", "plain-gone"]);
    for kind in ["secret", "plain"] {
        let app = |what: &str| format!("{kind}-{what}");
        super::map_window(&mut f, id, &app("open"), (100, 80));
        super::map_window(&mut f, id, &app("pinned"), (100, 80));
        let pinned = window_by_app_id(&mut f, &app("pinned")).unwrap();
        f.state().pin_window(&pinned).unwrap();
        let gone = super::map_window(&mut f, id, &app("gone"), (100, 80));
        let window = window_by_app_id(&mut f, &app("gone")).unwrap();
        f.state().suspend_window(&window, None);
        f.double_roundtrip(id);
        f.client(id).window(&gone).destroy();
        f.roundtrip(id);
        super::map_top_layer(&mut f, id, &app("panel"), (90, 50), None);
        let full = super::map_window(&mut f, id, &app("full"), (100, 80));
        if kind == "secret" {
            super::map_top_layer(&mut f, id, "secret-note", (80, 60), None);
            f.client(id).window(&full).set_fullscreen(None);
            f.double_roundtrip(id);
            super::adopt_last_configure(&mut f, id, &full);
        }
    }
    let state = serde_json::to_value(crate::ipc::state_info(f.state())).unwrap();
    let mut said = Vec::new();
    for list in ["windows", "pinned", "fullscreen", "canvas_layers"] {
        for entry in state[list].as_array().unwrap() {
            let app = entry["app_id"].as_str().unwrap().to_owned();
            let hidden = app.starts_with("secret").then_some(false);
            assert_eq!(
                entry.get("capture"),
                hidden.map(Value::from).as_ref(),
                "{app}"
            );
            said.push(app);
        }
    }
    said.sort();
    assert_eq!(
        said,
        [
            "plain-full",
            "plain-gone",
            "plain-open",
            "plain-pinned",
            "secret-full",
            "secret-gone",
            "secret-note",
            "secret-open",
            "secret-pinned",
        ]
    );
    assert_eq!(
        state["uncaptured_layers"],
        serde_json::json!(["secret-panel"])
    );
    f.state().reload_config_from_contents("");
    let state = serde_json::to_value(crate::ipc::state_info(f.state())).unwrap();
    assert_eq!(state.get("uncaptured_layers"), None);
    f.state().pending_mode_changes.clear();
    let gone: Vec<_> = f
        .state()
        .stage
        .windows()
        .filter_map(|w| w.suspended().map(|s| s.id))
        .collect();
    for id in gone {
        f.state().dismiss_suspended(id);
    }
}
