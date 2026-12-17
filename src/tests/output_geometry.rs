//! An output whose mode, scale or transform changes is followed everywhere,
//! whichever way the change arrives: output management, a config reload or the
//! nested host resizing its window. A bar, a fullscreen window and a lock surface
//! are configured to the new size and told the new scale, the nested session's
//! output-management head reports it, and a background draws as it would on an
//! output that had that geometry from the start.
//!
//! The picture scenarios are `#[ignore]`d like the other GL scenarios; each
//! takes [`gl::lock`] first.

use std::path::Path;

use driftwm::protocols::output_management::{OutputManagementHandler, RequestedHeadConfig};
use image::{Rgba, RgbaImage};
use smithay::output::Output;
use smithay::utils::{Physical, Scale, Size, Transform};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::xdg_toplevel::State;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

use super::client::{ClientId, LayerConfigureProps};
use super::real::TempDir;
use super::session_lock::confirm_lock;
use super::{Fixture, adopt_last_configure, config, gl, map_window, park_view};
use crate::state::output_state;

const OUTPUT: (u16, u16) = (1920, 1080);

fn output_mode() -> Size<i32, Physical> {
    (i32::from(OUTPUT.0), i32::from(OUTPUT.1)).into()
}

#[derive(Clone, Copy, Debug)]
enum Way {
    OutputManagement,
    ConfigReload,
    HostResize,
}

const WAYS: [Way; 3] = [Way::OutputManagement, Way::ConfigReload, Way::HostResize];

impl Way {
    /// Leave `HEADLESS-1` at the same mode with scale 2: 960x540 logical.
    fn rescale_to_two(self, f: &mut Fixture, output: &Output) {
        match self {
            Way::OutputManagement => apply_head(f, Some(2.0), None),
            Way::ConfigReload => {
                f.state().reload_config_from_contents(
                    "[[outputs]]\nname = \"HEADLESS-1\"\nscale = 2.0\n",
                );
                // The reload queues the backend's mode pick, which the fixture has none for.
                f.state().pending_mode_changes.clear();
            }
            Way::HostResize => {
                crate::backend::winit::host_resized(f.state(), output, output_mode(), 2.0)
            }
        }
    }
}

fn apply_head(f: &mut Fixture, scale: Option<f64>, transform: Option<Transform>) {
    let applied = f.state().apply_output_config(vec![RequestedHeadConfig {
        output_name: "HEADLESS-1".to_owned(),
        enabled: true,
        mode_index: None,
        custom_mode: None,
        position: None,
        transform,
        scale,
    }]);
    assert!(applied, "precondition: the configuration applies");
}

struct Shell {
    f: Fixture,
    output: Output,
    id: ClientId,
    bar: WlSurface,
    window: WlSurface,
}

/// A 1920x1080 output at scale 1 with a bar across its top, holding a scale
/// object, and a fullscreen window that has answered.
fn bar_and_fullscreen() -> Shell {
    let mut f = Fixture::new();
    let output = f.add_output(1, OUTPUT);
    let id = f.add_client();

    let created = f.client(id).create_layer(None, Layer::Top, "bar");
    let bar = created.surface.clone();
    created.set_configure_props(LayerConfigureProps {
        size: Some((0, 30)),
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top),
        exclusive_zone: Some(0),
        ..Default::default()
    });
    created.commit();
    f.roundtrip(id);
    f.client(id).get_fractional_scale(&bar);
    let layer = f.client(id).layer(&bar);
    layer.set_size(1920, 30);
    layer.attach_new_buffer();
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    let window = map_window(&mut f, id, "fs", (400, 300));
    f.client(id).window(&window).set_fullscreen(None);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &window);

    Shell {
        f,
        output,
        id,
        bar,
        window,
    }
}

impl Shell {
    fn bar_sizes(&mut self) -> Vec<(u32, u32)> {
        let layer = self.f.client(self.id).layer(&self.bar);
        layer
            .configures_received
            .iter()
            .map(|(_, c)| c.size)
            .collect()
    }

    fn bar_scales(&mut self) -> Vec<u32> {
        self.f.client(self.id).preferred_scales_for(&self.bar)
    }

    /// Every size the window was configured to, and whether it was fullscreen there.
    fn window_configures(&mut self) -> Vec<((i32, i32), bool)> {
        let window = self.f.client(self.id).window(&self.window);
        window
            .configures_received
            .iter()
            .map(|(_, c)| (c.size, c.states.contains(&State::Fullscreen)))
            .collect()
    }
}

/// A 1920x1080 output at scale 1 locked by a client whose lock surface holds a
/// scale object.
fn locked() -> (Fixture, Output, ClientId, WlSurface) {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let output = f.add_output(1, OUTPUT);
    let id = f.add_client();
    f.client(id).lock_session();
    f.roundtrip(id);
    confirm_lock(&mut f, id, &output);
    let surface = f.client(id).last_lock_surface().surface.clone();
    f.client(id).get_fractional_scale(&surface);
    f.double_roundtrip(id);
    (f, output, id, surface)
}

#[derive(Debug, PartialEq)]
struct FollowUps {
    bar_sizes: Vec<(u32, u32)>,
    bar_scales: Vec<u32>,
    window_configures: Vec<((i32, i32), bool)>,
    decoration_scale: i32,
    lock_sizes: Vec<(u32, u32)>,
    lock_scales: Vec<u32>,
}

fn follow_ups(way: Way) -> FollowUps {
    let mut s = bar_and_fullscreen();
    way.rescale_to_two(&mut s.f, &s.output);
    s.f.double_roundtrip(s.id);
    let decoration_scale = s.f.state().decoration_scale;

    let (mut f, output, id, surface) = locked();
    way.rescale_to_two(&mut f, &output);
    f.double_roundtrip(id);
    let lock_sizes = f
        .client(id)
        .last_lock_surface()
        .configures_received
        .iter()
        .map(|(_, size)| *size)
        .collect();
    let lock_scales = f.client(id).preferred_scales_for(&surface);

    FollowUps {
        bar_sizes: s.bar_sizes(),
        bar_scales: s.bar_scales(),
        window_configures: s.window_configures(),
        decoration_scale,
        lock_sizes,
        lock_scales,
    }
}

#[test]
fn every_way_an_output_changes_gives_the_same_follow_ups() {
    let expected = FollowUps {
        bar_sizes: vec![(1920, 30), (960, 30)],
        bar_scales: vec![120, 240],
        window_configures: vec![
            ((0, 0), false),
            ((0, 0), false),
            ((1920, 1080), true),
            ((960, 540), true),
        ],
        decoration_scale: 2,
        lock_sizes: vec![(1920, 1080), (960, 540)],
        lock_scales: vec![120, 240],
    };
    for way in WAYS {
        assert_eq!(follow_ups(way), expected, "{way:?}");
    }
}

#[test]
fn the_nested_host_resizing_the_window_configures_a_fullscreen_window_to_the_new_size() {
    let mut s = bar_and_fullscreen();

    crate::backend::winit::host_resized(s.f.state(), &s.output, (2560, 1440).into(), 1.0);
    s.f.double_roundtrip(s.id);

    assert_eq!(
        s.window_configures(),
        [
            ((0, 0), false),
            ((0, 0), false),
            ((1920, 1080), true),
            ((2560, 1440), true)
        ]
    );
}

#[test]
fn a_host_resize_event_of_the_same_size_and_scale_sends_the_window_and_the_bar_nothing() {
    let mut s = bar_and_fullscreen();
    let before = (s.window_configures(), s.bar_sizes(), s.bar_scales());

    crate::backend::winit::host_resized(s.f.state(), &s.output, output_mode(), 1.0);
    s.f.double_roundtrip(s.id);

    assert_eq!(
        (s.window_configures(), s.bar_sizes(), s.bar_scales()),
        before
    );
}

/// The size and scale `output`'s output-management head reports.
fn head_reports(f: &mut Fixture, output: &Output) -> Option<((i32, i32), f64)> {
    let head = f
        .state()
        .output_management_state
        .current_state_for(&output.name())?;
    let mode = &head.modes[head.current_mode_index?];
    Some(((mode.width, mode.height), head.scale))
}

#[test]
fn output_management_reports_the_size_and_scale_the_host_resized_the_output_to() {
    let mut f = Fixture::new();
    let output = f.add_output(1, OUTPUT);

    crate::backend::winit::host_resized(f.state(), &output, (2560, 1440).into(), 2.0);
    crate::backend::winit::notify_output_head(f.state(), &output);

    assert_eq!(head_reports(&mut f, &output), Some(((2560, 1440), 2.0)));
}

const PICTURE: (u32, u32) = (37, 23);

/// A 37x23 image with no two texels alike, so a stretched copy differs.
fn write_picture(dir: &Path) -> String {
    let img = RgbaImage::from_fn(PICTURE.0, PICTURE.1, |x, y| {
        Rgba([(x * 6) as u8, (y * 11) as u8, ((x + y) * 3) as u8, 255])
    });
    let path = dir.join("picture.png");
    img.save(&path).unwrap();
    path.to_string_lossy().into_owned()
}

fn tile_background(dir: &Path) -> String {
    format!("type = \"tile\"\npath = \"{}\"", write_picture(dir))
}

fn wallpaper_background(dir: &Path) -> String {
    format!("type = \"wallpaper\"\npath = \"{}\"", write_picture(dir))
}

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

/// Stripes repeating every 1.5 canvas px: a bake at the wrong scale aliases them.
const FINE_STRIPES: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;
void main() {
    vec2 canvas = v_coords * size + u_camera;
    gl_FragColor = vec4(step(0.5, fract(canvas.x / 1.5)), step(0.5, fract(canvas.y / 2.5)), 0.0, 1.0);
}
"#;

fn textured_background(dir: &Path) -> String {
    let path = dir.join("textured.glsl");
    std::fs::write(&path, TEXTURED).unwrap();
    format!(
        "type = \"shader\"\npath = \"{}\"\ntexture = \"{}\"",
        path.display(),
        write_picture(dir)
    )
}

fn baked_background(dir: &Path) -> String {
    let path = dir.join("fine_stripes.glsl");
    std::fs::write(&path, FINE_STRIPES).unwrap();
    format!(
        "type = \"shader\"\npath = \"{}\"\ncache_shader = true",
        path.display()
    )
}

#[derive(Clone, Copy)]
struct Geometry {
    mode: (u16, u16),
    scale: f64,
    transform: Transform,
}

const SMALL: Geometry = Geometry {
    mode: (800, 600),
    scale: 1.0,
    transform: Transform::Normal,
};

/// A fixture with a renderer and a background, its output at a geometry from
/// the start, the camera parked off the origin.
struct Scene {
    f: Fixture,
    output: Output,
}

impl Scene {
    /// `None` when this machine has no EGL.
    fn new(background: &str, geometry: Geometry) -> Option<Self> {
        let renderer = gl::surfaceless_renderer("output geometry pixels")?;
        let mut f = Fixture::with_config(config(&format!(
            "[background]\n{background}\n\n\
             [decorations]\n\
             default_mode = \"client\"\n\
             shadow = false\n"
        )));
        f.skip_baseline_check();
        let output = f.add_output_scaled(1, geometry.mode, geometry.scale);
        output.change_current_state(None, Some(geometry.transform), None, None);
        gl::install(&mut f, renderer);
        park_view(&mut f, (13.0, 7.0).into(), 1.0);
        f.state().update_output_from_camera();
        Some(Self { f, output })
    }

    /// One frame the way a backend draws it: the background prepared, the frame
    /// composed and read back at the output's logical size, and the view it drew
    /// recorded.
    fn draw(&mut self) -> RgbaImage {
        crate::render::prepare_background_frame(
            self.f.state(),
            &self.output,
            std::time::Instant::now(),
        );
        let logical = crate::state::output_logical_size(&self.output);
        let scale = self.output.current_scale().fractional_scale();
        let size = Size::<i32, Physical>::from((
            (f64::from(logical.w) * scale).round() as i32,
            (f64::from(logical.h) * scale).round() as i32,
        ));
        let mut backend = self.f.state().backend.take().expect("renderer installed");
        let bytes = {
            let renderer = backend.renderer();
            let elements =
                crate::render::compose_frame(self.f.state(), renderer, &self.output, Vec::new());
            let refs: Vec<_> = elements.iter().collect();
            crate::render::render_elements_to_rgba(renderer, size, Scale::from(scale), &refs)
        };
        self.f.state().backend = Some(backend);
        let (camera, zoom) = self.f.state().world_view(&self.output);
        {
            let mut os = output_state(&self.output);
            os.last_rendered_camera = camera;
            os.last_rendered_zoom = zoom;
        }
        RgbaImage::from_raw(
            size.w as u32,
            size.h as u32,
            bytes.expect("render the frame"),
        )
        .unwrap()
    }

    /// [`Scene::draw`] until the shader's chunks are all baked.
    fn draw_baked(&mut self) -> RgbaImage {
        let name = self.output.name();
        for _ in 0..200 {
            let image = self.draw();
            let chunks = &self.f.state().render.cached_shader_chunks;
            let cache = chunks
                .get(&name)
                .expect("test setup bug: the shader is baked");
            if !cache.has_pending_bakes() {
                return image;
            }
        }
        panic!("the bakes did not finish");
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        self.f.state().render.remove_output(&self.output.name());
        gl::uninstall(&mut self.f);
    }
}

fn assert_same_pixels(got: &RgbaImage, fresh: &RgbaImage, what: &str) {
    assert_eq!(got.dimensions(), fresh.dimensions(), "{what}: image size");
    let differing = got
        .enumerate_pixels()
        .filter(|(x, y, p)| fresh.get_pixel(*x, *y) != *p)
        .count();
    assert_eq!(differing, 0, "{what}: pixels differ from the fresh picture");
}

type Change = fn(&mut Fixture, &Output);

/// What a scene's output is changed by, and the geometry that leaves it with.
fn output_changes() -> [(&'static str, Change, Geometry); 3] {
    [
        (
            "a host resize of the mode",
            |f, output| {
                crate::backend::winit::host_resized(f.state(), output, (1000, 700).into(), 1.0)
            },
            Geometry {
                mode: (1000, 700),
                ..SMALL
            },
        ),
        (
            "a scale change from output management",
            |f, _| apply_head(f, Some(2.0), None),
            Geometry {
                scale: 2.0,
                ..SMALL
            },
        ),
        (
            "a quarter turn from output management",
            |f, _| apply_head(f, None, Some(Transform::_90)),
            Geometry {
                transform: Transform::_90,
                ..SMALL
            },
        ),
    ]
}

/// A scene at [`SMALL`] that drew a frame, was changed and draws again looks as
/// a scene that had the new geometry from the start. `None` without EGL.
fn changed_draws_as_fresh(background: &str) -> Option<()> {
    for (what, change, geometry) in output_changes() {
        let mut changed = Scene::new(background, SMALL)?;
        changed.draw();
        let output = changed.output.clone();
        change(&mut changed.f, &output);
        let got = changed.draw();

        let fresh = Scene::new(background, geometry)?.draw();
        assert_same_pixels(&got, &fresh, what);
    }
    Some(())
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_tiled_image_after_an_output_change_draws_as_on_an_output_that_had_that_geometry() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    changed_draws_as_fresh(&tile_background(temp.path()));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_textured_shader_after_an_output_change_draws_as_on_an_output_that_had_that_geometry() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    changed_draws_as_fresh(&textured_background(temp.path()));
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn baked_shader_chunks_after_a_scale_change_draw_as_on_an_output_at_that_scale() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let background = baked_background(temp.path());
    let Some(mut changed) = Scene::new(&background, SMALL) else {
        return;
    };
    changed.draw_baked();
    apply_head(&mut changed.f, Some(2.0), None);
    let got = changed.draw_baked();

    let scaled = Geometry {
        scale: 2.0,
        ..SMALL
    };
    let fresh = Scene::new(&background, scaled).unwrap().draw_baked();

    assert_same_pixels(&got, &fresh, "a scale change");
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_image_background_survives_a_host_resize_without_its_file() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let resized = Geometry {
        mode: (1000, 700),
        ..SMALL
    };
    for background in [
        tile_background(temp.path()),
        textured_background(temp.path()),
        wallpaper_background(temp.path()),
    ] {
        let Some(fresh) = Scene::new(&background, resized).map(|mut s| s.draw()) else {
            return;
        };
        let mut changed = Scene::new(&background, SMALL).unwrap();
        changed.draw();
        std::fs::remove_file(temp.path().join("picture.png")).unwrap();
        let output = changed.output.clone();
        crate::backend::winit::host_resized(changed.f.state(), &output, (1000, 700).into(), 1.0);
        let got = changed.draw();

        assert_same_pixels(&got, &fresh, &background);
        write_picture(temp.path());
    }
}
