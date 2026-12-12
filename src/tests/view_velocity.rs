//! `u_camera_velocity` and `u_zoom_velocity`: each output's view speed, sampled
//! once per composed frame and handed to its background shader.
//!
//! Frames are driven the way a backend draws them, at synthetic instants so
//! every time step is exact; udev's loop (viewport tick, then a frame only if
//! marked for redraw or still animating) is modelled where that matters.
//!
//! The pixel scenarios are `#[ignore]`d (they need Mesa's surfaceless EGL) and
//! take [`gl::lock`] first.

use std::time::{Duration, Instant};

use image::RgbaImage;
use smithay::output::{Mode, Output};
use smithay::utils::{Logical, Physical, Point, Scale, Size};
use wayland_client::protocol::wl_shm::Format;

use driftwm::config::{Action, Direction};

use crate::render::OutputRenderElements;
use crate::state::output_state;

use super::real::TempDir;
use super::{Fixture, config, gl};

const OUTPUT: (u16, u16) = (320, 200);
const FRAME: Duration = Duration::from_millis(16);
const MAX_FRAMES: usize = 600;

/// Red with the camera's speed, full from 100 canvas px/s up, and green with
/// the zoom's, full from 1.0 per second up: black only while both read zero.
const GLOW_SHADER: &str = r#"
precision highp float;
uniform vec2 u_camera_velocity;
uniform float u_zoom_velocity;
void main() {
    float pan = clamp(length(u_camera_velocity) / 100.0, 0.0, 1.0);
    float zoom = clamp(abs(u_zoom_velocity), 0.0, 1.0);
    gl_FragColor = vec4(pan, zoom, 0.0, 1.0);
}
"#;

/// Stripes fixed to the canvas, and nothing else: the rigid camera-only shader
/// `cache_shader` bakes.
const CAMERA_SHADER: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;
void main() {
    vec2 canvas = v_coords * size + u_camera;
    gl_FragColor = vec4(step(0.5, fract(canvas.x / 64.0)), 0.0, 0.0, 1.0);
}
"#;

/// [`CAMERA_SHADER`] with the camera's speed in green.
const CAMERA_AND_VELOCITY_SHADER: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;
uniform vec2 u_camera_velocity;
void main() {
    vec2 canvas = v_coords * size + u_camera;
    float pan = clamp(length(u_camera_velocity) / 100.0, 0.0, 1.0);
    gl_FragColor = vec4(step(0.5, fract(canvas.x / 64.0)), pan, 0.0, 1.0);
}
"#;

/// A texture shader: the camera's speed in red, the image's green in green.
const TEXTURED_GLOW_SHADER: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform sampler2D tex;
uniform vec2 u_camera_velocity;
void main() {
    float pan = clamp(length(u_camera_velocity) / 100.0, 0.0, 1.0);
    gl_FragColor = vec4(pan, texture2D(tex, v_coords).g, 0.0, 1.0);
}
"#;

/// A fixture whose background is `shader`, written into `temp`, with `extra`
/// lines added to the `[background]` table.
fn shader_fixture(temp: &TempDir, shader: &str, extra: &str) -> Fixture {
    let path = temp.path().join("background.glsl");
    std::fs::write(&path, shader).unwrap();
    Fixture::with_config(config(&format!(
        "[background]\ntype = \"shader\"\npath = \"{}\"\n{extra}",
        path.display()
    )))
}

fn teardown(mut f: Fixture, outputs: &[&Output]) {
    for output in outputs {
        f.state().render.remove_output(&output.name());
    }
    gl::uninstall(&mut f);
}

/// The background half of a frame drawn at `now`. Returns whether the frame
/// pushed new background content.
fn prepare(f: &mut Fixture, output: &Output, now: Instant) -> bool {
    let (_, _, pushed) = crate::render::prepare_background_frame(f.state(), output, now);
    pushed
}

/// What a backend records once a frame is on screen.
fn record_drawn_view(f: &mut Fixture, output: &Output) {
    let (camera, zoom) = f.state().world_view(output);
    let mut os = output_state(output);
    os.last_rendered_camera = camera;
    os.last_rendered_zoom = zoom;
}

/// One composed frame of `output` at `now`. Returns whether it pushed new
/// background content, and its elements.
fn compose(f: &mut Fixture, output: &Output, now: Instant) -> (bool, Vec<OutputRenderElements>) {
    let pushed = prepare(f, output, now);
    let mut backend = f.state().backend.take().expect("renderer installed");
    let elements = crate::render::compose_frame(f.state(), backend.renderer(), output, Vec::new());
    f.state().backend = Some(backend);
    record_drawn_view(f, output);
    (pushed, elements)
}

/// [`compose`] and read the frame back.
fn draw(f: &mut Fixture, output: &Output, now: Instant) -> RgbaImage {
    let (_, elements) = compose(f, output, now);
    let refs: Vec<&OutputRenderElements> = elements.iter().collect();
    let mut backend = f.state().backend.take().expect("renderer installed");
    let bytes = crate::render::render_elements_to_rgba(
        backend.renderer(),
        Size::<i32, Physical>::from((i32::from(OUTPUT.0), i32::from(OUTPUT.1))),
        Scale::from(1.0),
        &refs,
    );
    f.state().backend = Some(backend);
    RgbaImage::from_raw(
        u32::from(OUTPUT.0),
        u32::from(OUTPUT.1),
        bytes.expect("render the frame"),
    )
    .unwrap()
}

/// One pass of udev's loop: tick the viewports by `dt`, then compose `output`
/// at the new instant if it asked for a frame. `None` when it did not, else
/// whether the frame pushed new background content.
fn udev_step(f: &mut Fixture, output: &Output, now: &mut Instant, dt: Duration) -> Option<bool> {
    f.state().tick_viewports(dt);
    *now += dt;
    let marked = f.state().redraws_needed.remove(output);
    if !marked && !f.state().output_has_active_animations(output) {
        return None;
    }
    Some(compose(f, output, *now).0)
}

fn velocity(output: &Output) -> (Point<f64, Logical>, f64) {
    let os = output_state(output);
    (
        os.view_velocity.camera_velocity(),
        os.view_velocity.zoom_velocity(),
    )
}

fn reads_zero(output: &Output) -> bool {
    velocity(output) == (Point::default(), 0.0)
}

/// Red and green at the centre of a frame: the camera's and the zoom's glow.
fn glow(img: &RgbaImage) -> (u8, u8) {
    let p = img.get_pixel(img.width() / 2, img.height() / 2);
    (p[0], p[1])
}

fn pan_camera(f: &mut Fixture, output: &Output, dx: f64) {
    let camera = output_state(output).camera;
    f.state()
        .set_camera_on(output, camera + Point::from((dx, 0.0)));
}

/// Run udev's loop until `output`'s camera and zoom flights land, the landing
/// frame included, and return the velocity each composed frame read.
fn fly(f: &mut Fixture, output: &Output, now: &mut Instant) -> Vec<(Point<f64, Logical>, f64)> {
    let mut readings = Vec::new();
    for _ in 0..MAX_FRAMES {
        let in_flight = {
            let os = output_state(output);
            os.camera_target.is_some() || os.zoom_target.is_some()
        };
        if !in_flight {
            return readings;
        }
        if udev_step(f, output, now, FRAME).is_some() {
            readings.push(velocity(output));
        }
    }
    panic!("the flight did not land within {MAX_FRAMES} frames");
}

/// After a flight has landed: each frame the output still asks for pushes its
/// reading, which never grows; the last pushes exactly zero, then no more frames.
fn assert_one_zero_frame_after_landing(f: &mut Fixture, output: &Output, now: &mut Instant) {
    let mut previous = velocity(output);
    let mut frames = 0;
    while let Some(pushed) = udev_step(f, output, now, FRAME) {
        frames += 1;
        assert!(frames < MAX_FRAMES, "the output keeps asking for frames");
        let reading = velocity(output);
        assert!(pushed, "frame {frames} pushes its reading {reading:?}");
        let ((camera, zoom), (was, was_zoom)) = (reading, previous);
        assert!(
            camera.x.abs() <= was.x.abs()
                && camera.y.abs() <= was.y.abs()
                && zoom.abs() <= was_zoom.abs(),
            "frame {frames}: the reading never grows, {reading:?} after {previous:?}"
        );
        previous = reading;
    }
    assert!(
        frames > 1,
        "the reading eases off over more than one frame, got {frames}"
    );
    assert!(
        reads_zero(output),
        "the last frame pushes exactly zero: {:?}",
        velocity(output)
    );
    for _ in 0..10 {
        assert_eq!(
            udev_step(f, output, now, FRAME),
            None,
            "nothing asks for a frame once the reading is zero"
        );
    }
}

/// A still view reads exactly zero, and a velocity shader drawing it shows no
/// motion anywhere, frame after frame.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_still_view_reads_zero() {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("still view velocity") else {
        return;
    };
    let temp = TempDir::new();
    let mut f = shader_fixture(&temp, GLOW_SHADER, "");
    let output = f.add_output(1, OUTPUT);
    gl::install(&mut f, renderer);

    let mut now = Instant::now();
    for frame in 0..5 {
        let img = draw(&mut f, &output, now);
        assert!(
            reads_zero(&output),
            "frame {frame}: {:?}",
            velocity(&output)
        );
        assert!(
            img.pixels().all(|p| p[0] == 0 && p[1] == 0),
            "frame {frame} shows no motion"
        );
        now += FRAME;
    }

    teardown(f, &[&output]);
}

/// A shader that fails to compile falls back to the dot grid, which scrolls
/// with the canvas and stands still with it, whatever uniforms the broken
/// source declared.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_shader_that_fails_to_compile_falls_back_to_a_grid_that_reads_the_camera() {
    const BROKEN_TIME_SHADER: &str = r#"
precision highp float;
uniform float u_time;
void main() {
    gl_FragColor = vec4(u_time) +;
}
"#;
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("fallback dot grid") else {
        return;
    };
    let temp = TempDir::new();
    let mut f = shader_fixture(&temp, BROKEN_TIME_SHADER, "");
    let output = f.add_output(1, OUTPUT);
    gl::install(&mut f, renderer);

    compose(&mut f, &output, Instant::now());

    assert!(
        f.state().render.background_uses_camera,
        "the fallback grid must follow the camera"
    );
    assert!(
        !f.state().render.background_is_animated,
        "the fallback grid must not redraw every frame"
    );

    teardown(f, &[&output]);
}

fn set_refresh_hz(output: &Output, hz: u32) {
    let size = output.current_mode().expect("the output has a mode").size;
    let refresh = i32::try_from(hz * 1000).unwrap();
    output.change_current_state(Some(Mode { size, refresh }), None, None, None);
}

/// The camera velocity and the camera's step over the last frame, `frames`
/// frames into a one-step pan to the right drawn at `hz`.
fn pan_flight_at(hz: u32, frames: u32) -> (Point<f64, Logical>, Point<f64, Logical>) {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    set_refresh_hz(&output, hz);
    let dt = Duration::from_secs(1) / hz;
    let mut now = Instant::now();
    prepare(&mut f, &output, now);
    record_drawn_view(&mut f, &output);

    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));
    let mut step = Point::default();
    for _ in 0..frames {
        let before = output_state(&output).camera;
        f.state().tick_viewports(dt);
        now += dt;
        prepare(&mut f, &output, now);
        record_drawn_view(&mut f, &output);
        step = output_state(&output).camera - before;
    }
    assert!(
        f.state().camera_target().is_some(),
        "the reading is taken mid-flight"
    );
    (velocity(&output).0, step)
}

/// A speed, not a per-frame delta: one twelfth of a second into the same pan,
/// a 60 Hz and a 144 Hz output read the same speed although the camera steps
/// well over twice as far per frame on the first.
///
/// "The same" within 5%: both average the same 50 ms of the eased flight, so
/// only how each rate steps the flight sets them apart — about 0.3% at the
/// default `camera_speed`.
#[test]
fn a_pan_flight_reads_the_same_speed_at_60_and_144_hz() {
    let (v60, step60) = pan_flight_at(60, 5);
    let (v144, step144) = pan_flight_at(144, 12);

    for (hz, v) in [(60, v60), (144, v144)] {
        assert!(
            v.x > 0.0 && v.y == 0.0,
            "a pan to the right reads rightward at {hz} Hz: {v:?}"
        );
    }
    let ratio = v60.x / v144.x;
    assert!(
        (ratio - 1.0).abs() < 0.05,
        "60 Hz reads {} px/s, 144 Hz {} px/s",
        v60.x,
        v144.x
    );
    assert!(
        step60.x / step144.x > 2.0,
        "the per-frame step differs by more than twice: {} against {}",
        step60.x,
        step144.x
    );
}

/// The camera speed each frame of an output drawn at `panel_hz` reads while
/// input pans it one step per event at `input_hz`, as a share of the true
/// speed, once the move fills the window. `phase` shifts the first event
/// against the frames, in eighths of an event interval.
fn input_pan_ratios(panel_hz: u32, input_hz: u32, phase: u32) -> Vec<f64> {
    const STEP: f64 = 8.0;
    // Past the 50 ms window.
    const FILLED: Duration = Duration::from_millis(100);
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    set_refresh_hz(&output, panel_hz);
    let refresh = Duration::from_secs(1) / panel_hz;
    let event = Duration::from_secs(1) / input_hz;
    let speed = STEP / event.as_secs_f64();

    let start = Instant::now();
    let first_event = start + refresh * 10 + event * phase / 8;
    let mut next_event = first_event;
    let mut ratios = Vec::new();
    for frame in 0..60 {
        let now = start + refresh * frame;
        while next_event <= now {
            pan_camera(&mut f, &output, STEP);
            next_event += event;
        }
        prepare(&mut f, &output, now);
        record_drawn_view(&mut f, &output);
        if now >= first_event + FILLED {
            ratios.push(velocity(&output).0.x / speed);
        }
    }
    ratios
}

/// Each frame catches a different number of input events, yet a 90 or 125 Hz
/// device panning a 60 or 144 Hz output reads within 20% of its true speed on
/// every frame, whatever the events' phase against the frames.
#[test]
fn a_pan_by_input_reads_its_speed_at_any_input_and_refresh_rate() {
    for panel_hz in [60, 144] {
        for input_hz in [90, 125] {
            for phase in 0..8 {
                let ratios = input_pan_ratios(panel_hz, input_hz, phase);
                assert!(!ratios.is_empty(), "frames are read once the window fills");
                for (frame, ratio) in ratios.iter().enumerate() {
                    assert!(
                        (ratio - 1.0).abs() < 0.2,
                        "{input_hz} Hz input on a {panel_hz} Hz output, phase {phase}/8: \
                         frame {frame} reads {ratio} of the speed"
                    );
                }
            }
        }
    }
}

/// After a camera flight lands, the background keeps drawing while the reading
/// eases off, once more with the reading at exactly zero, and then the output
/// goes idle.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_landed_pan_draws_one_frame_at_zero_then_idles() {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("pan settles velocity") else {
        return;
    };
    let temp = TempDir::new();
    let mut f = shader_fixture(&temp, GLOW_SHADER, "");
    let output = f.add_output(1, OUTPUT);
    gl::install(&mut f, renderer);

    let mut now = Instant::now();
    compose(&mut f, &output, now);
    f.state().redraws_needed.clear();

    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));
    let readings = fly(&mut f, &output, &mut now);
    assert!(
        readings.iter().any(|(camera, _)| camera.x > 0.0),
        "the flight reads a rightward speed: {readings:?}"
    );
    assert_one_zero_frame_after_landing(&mut f, &output, &mut now);

    teardown(f, &[&output]);
}

/// The same for a zoom flight, whose zoom reading rises with the zoom.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_landed_zoom_draws_one_frame_at_zero_then_idles() {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("zoom settles velocity") else {
        return;
    };
    let temp = TempDir::new();
    let mut f = shader_fixture(&temp, GLOW_SHADER, "");
    let output = f.add_output(1, OUTPUT);
    gl::install(&mut f, renderer);
    f.state().with_output_state(|os| os.zoom = 0.5);

    let mut now = Instant::now();
    compose(&mut f, &output, now);
    f.state().redraws_needed.clear();

    f.state().execute_action(&Action::ZoomReset);
    let zooms: Vec<f64> = fly(&mut f, &output, &mut now)
        .into_iter()
        .map(|(_, zoom)| zoom)
        .collect();
    let first = zooms.first().expect("the flight draws frames");
    assert!(*first > 0.0, "a zoom in reads a rising zoom: {zooms:?}");
    assert!(
        zooms.iter().all(|zoom| *zoom >= 0.0),
        "and never a falling one: {zooms:?}"
    );
    assert_one_zero_frame_after_landing(&mut f, &output, &mut now);
    assert_eq!(f.state().zoom(), 1.0);

    teardown(f, &[&output]);
}

/// A background that reads neither velocity owes nothing once the view stops:
/// no frame is asked for past the one that lands the flight.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_background_without_the_velocities_idles_on_landing() {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("no velocity no settle") else {
        return;
    };
    let temp = TempDir::new();
    let mut f = shader_fixture(&temp, CAMERA_SHADER, "");
    let output = f.add_output(1, OUTPUT);
    gl::install(&mut f, renderer);

    let mut now = Instant::now();
    compose(&mut f, &output, now);
    f.state().redraws_needed.clear();

    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));
    fly(&mut f, &output, &mut now);
    for _ in 0..10 {
        assert_eq!(
            udev_step(&mut f, &output, &mut now, FRAME),
            None,
            "nothing asks for a frame after the landing"
        );
    }

    teardown(f, &[&output]);
}

/// Whether `shader` under `cache_shader = true` is baked, `None` where there is
/// no EGL. A shader that is not baked must render live instead.
pub(super) fn baked(test: &str, shader: &str) -> Option<bool> {
    let renderer = gl::surfaceless_renderer(test)?;
    let temp = TempDir::new();
    let mut f = shader_fixture(&temp, shader, "cache_shader = true\n");
    let output = f.add_output(1, OUTPUT);
    gl::install(&mut f, renderer);

    compose(&mut f, &output, Instant::now());
    let name = output.name();
    let baked = f.state().render.cached_shader_chunks.contains_key(&name);
    let live = f.state().render.cached_bg.contains_key(&name);
    assert_ne!(baked, live, "the background is either baked or live");

    teardown(f, &[&output]);
    Some(baked)
}

/// A bake freezes the shader's output into canvas chunks, which a speed that
/// changes every frame cannot live in, so a velocity shader renders live. The
/// same shader without the velocity is baked.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_velocity_shader_is_never_baked() {
    let _gl = gl::lock();
    let Some(velocity_baked) = baked("velocity bake", CAMERA_AND_VELOCITY_SHADER) else {
        return;
    };
    let Some(control_baked) = baked("camera-only bake", CAMERA_SHADER) else {
        return;
    };
    assert!(!velocity_baked, "a velocity shader renders live");
    assert!(control_baked, "the camera-only shader is baked");
}

/// A shader that samples a `texture` gets the velocity as well: it shows while
/// the view moves and is gone once the view has settled.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_textured_shader_reads_the_velocity() {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("textured velocity") else {
        return;
    };
    let temp = TempDir::new();
    let texture = temp.path().join("green.png");
    RgbaImage::from_pixel(4, 4, image::Rgba([0, 255, 0, 255]))
        .save(&texture)
        .unwrap();
    let mut f = shader_fixture(
        &temp,
        TEXTURED_GLOW_SHADER,
        &format!("texture = \"{}\"\n", texture.display()),
    );
    let output = f.add_output(1, OUTPUT);
    gl::install(&mut f, renderer);

    let mut now = Instant::now();
    let at_rest = draw(&mut f, &output, now);
    assert_eq!(
        glow(&at_rest),
        (0, 255),
        "the image is bound, nothing moves"
    );

    for step in 1..=3 {
        pan_camera(&mut f, &output, 10.0);
        now += FRAME;
        let (pan, _) = glow(&draw(&mut f, &output, now));
        assert!(pan >= 250, "moving frame {step} shows the speed, got {pan}");
    }

    let mut settled = None;
    for _ in 0..MAX_FRAMES {
        now += FRAME;
        let img = draw(&mut f, &output, now);
        if reads_zero(&output) {
            settled = Some(img);
            break;
        }
    }
    let settled = settled.expect("the reading settles once the view stops");
    assert_eq!(
        glow(&settled),
        (0, 255),
        "the settled frame shows no motion"
    );

    teardown(f, &[&output]);
}

/// Each output measures its own view: panning one leaves the other reading
/// zero, and each draws what it reads.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn two_outputs_keep_separate_samples() {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("two output velocities") else {
        return;
    };
    let temp = TempDir::new();
    let mut f = shader_fixture(&temp, GLOW_SHADER, "");
    let moving = f.add_output(1, OUTPUT);
    let still = f.add_output(2, OUTPUT);
    gl::install(&mut f, renderer);

    let mut now = Instant::now();
    draw(&mut f, &moving, now);
    draw(&mut f, &still, now);
    let (mut moving_img, mut still_img) = (None, None);
    for _ in 0..2 {
        pan_camera(&mut f, &moving, 10.0);
        now += FRAME;
        moving_img = Some(draw(&mut f, &moving, now));
        still_img = Some(draw(&mut f, &still, now));
    }

    assert!(!reads_zero(&moving), "the panned output reads its speed");
    assert!(reads_zero(&still), "the still one reads zero");
    let (pan, _) = glow(&moving_img.unwrap());
    assert!(pan >= 250, "the panned output shows its speed, got {pan}");
    assert_eq!(
        glow(&still_img.unwrap()),
        (0, 0),
        "the still output shows none"
    );

    teardown(f, &[&moving, &still]);
}

/// Fulfil the captures queued on `output` with a frame composed for them, as
/// the capture scenarios do — no background prepared, no view recorded.
fn render_captures(f: &mut Fixture, output: &Output) {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let renderer = backend.renderer();
    let elements = crate::render::compose_frame(f.state(), renderer, output, Vec::new());
    crate::render::render_screencopy(f.state(), renderer, output, &elements);
    crate::render::render_capture_frames(f.state(), renderer, output, &elements);
    f.state().backend = Some(backend);
}

/// A capture between two moving frames leaves the output's sample alone, so
/// the next frame reads what it would have without it. The output capture
/// shows the output's own reading; an off-screen canvas screenshot has no view
/// in motion and draws zero, though it shares the output's shader program.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_capture_leaves_the_sample_alone() {
    let _gl = gl::lock();
    // Well behind the real clock: a capture that sampled the view at its own
    // instant would find a long pause since the last frame and settle the
    // reading.
    let Some(mut now) = Instant::now().checked_sub(Duration::from_secs(5)) else {
        eprintln!("skipping capture and velocity: the clock started under 5 s ago");
        return;
    };
    let Some(renderer) = gl::surfaceless_renderer("capture and velocity") else {
        return;
    };
    let temp = TempDir::new();
    let mut f = shader_fixture(&temp, GLOW_SHADER, "");
    let output = f.add_output(1, OUTPUT);
    gl::install(&mut f, renderer);
    let client = f.add_client();
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);

    draw(&mut f, &output, now);
    pan_camera(&mut f, &output, 10.0);
    now += FRAME;
    draw(&mut f, &output, now);
    let before = velocity(&output);
    assert!(!reads_zero(&output), "the output is mid-pan");

    let (frame, record) = f.client(client).wlr_capture(&globals, &output.name(), None);
    f.roundtrip(client);
    let (w, h, stride) = record
        .lock()
        .unwrap()
        .shm
        .expect("the frame announced its buffer");
    let buffer = f.client(client).capture_buffer(
        Format::Xrgb8888,
        (w, h),
        stride,
        0,
        (stride * h) as usize,
        0,
    );
    frame.copy(&buffer.buffer);
    f.roundtrip(client);
    render_captures(&mut f, &output);
    f.roundtrip(client);
    assert!(record.lock().unwrap().ready, "the output capture completed");
    let centre = ((h / 2) * stride + (w / 2) * 4) as usize;
    assert!(
        buffer.pool_bytes()[centre + 2] >= 250,
        "the output capture shows the output's speed"
    );

    let camera = driftwm::canvas::CanvasLoc::rounded(output_state(&output).camera);
    let shot = temp.path().join("canvas.png");
    let mut backend = f.state().backend.take().expect("renderer installed");
    let captured = crate::render::capture_region_to_png(
        f.state(),
        backend.renderer(),
        driftwm::canvas::CanvasRect::new(camera, (64, 64).into()),
        1.0,
        true,
        None,
        &shot,
    );
    f.state().backend = Some(backend);
    captured.expect("capture the canvas");
    let shot = image::open(&shot).expect("open the capture").to_rgba8();
    assert!(
        shot.pixels().all(|p| p[0] == 0 && p[1] == 0),
        "the canvas screenshot shows no motion"
    );

    assert_eq!(
        velocity(&output),
        before,
        "the captures left the sample alone"
    );
    pan_camera(&mut f, &output, 10.0);
    now += FRAME;
    draw(&mut f, &output, now);
    let expected = 10.0 / FRAME.as_secs_f64();
    let (camera_velocity, _) = velocity(&output);
    assert!(
        (camera_velocity.x - expected).abs() < 1e-6 && camera_velocity.y == 0.0,
        "the next frame measures from the frame before the captures: {camera_velocity:?}"
    );

    teardown(f, &[&output]);
}
