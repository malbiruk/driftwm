//! Screen capture through the wire protocols, rendered by a real GL context:
//! a wlr-screencopy region shows that region of the output, and both capture
//! protocols write a client's shm buffer where the buffer says, at its offset
//! and stride, failing the frame when the buffer doesn't fit, and stamp it on
//! the monotonic clock. An ext-image-copy-capture session's frames after the
//! first wait for what that session captures to change, and so do a client's
//! wlr copies with damage.
//!
//! `#[ignore]`d out of the default lane like the other pixel scenarios (needs
//! Mesa's surfaceless EGL, self-skipping when that is missing); each scenario
//! takes [`gl::lock`] first.

use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::output::Output;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size, Transform};
use wayland_client::protocol::wl_shm::Format;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_frame_v1::FailureReason;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1;
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1;

use super::capture_client::{CaptureBuffer, Globals, Record};
use super::client::ClientId;
use super::{Fixture, PositionOfI32, gl, map_window_shm, window_by_app_id};

const OUTPUT: (u16, u16) = (640, 400);
/// Inside the window, away from the output's origin.
const REGION: (i32, i32, i32, i32) = (100, 80, 200, 120);
/// Filled into every pool byte before a capture, to tell what it wrote.
const FILL: u8 = 0xAB;

const CONFIG: &str = "[background]\n\
                      type = \"none\"\n\
                      \n\
                      [decorations]\n\
                      default_mode = \"client\"\n\
                      shadow = false\n";

const GRADIENT: (i32, i32) = (600, 360);

/// A window whose every texel differs from its neighbours, so two captures of
/// different parts of it can't agree by accident.
fn map_gradient_window(f: &mut Fixture, client: ClientId) -> WlSurface {
    let (w, h) = GRADIENT;
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            pixels.extend_from_slice(&[x as u8, y as u8, ((x >> 8) | ((y >> 8) << 4)) as u8, 255]);
        }
    }
    map_window_shm(f, client, "gradient", (w as u16, h as u16), (w, h), &pixels)
}

fn setup(test: &str) -> Option<(Fixture, Output, ClientId)> {
    setup_with(test, CONFIG)
}

fn setup_with(test: &str, toml: &str) -> Option<(Fixture, Output, ClientId)> {
    let (f, output, client, _) = gradient_scene(test, toml, OUTPUT)?;
    Some((f, output, client))
}

/// A fixture on `toml` with a `size` output and the gradient window mapped,
/// and the client's surface of that window.
fn gradient_scene(
    test: &str,
    toml: &str,
    size: (u16, u16),
) -> Option<(Fixture, Output, ClientId, WlSurface)> {
    let renderer = gl::surfaceless_renderer(test)?;
    let mut f = Fixture::with_config(super::config(toml));
    let output = f.add_output(1, size);
    gl::install(&mut f, renderer);
    let client = f.add_client();
    let gradient = map_gradient_window(&mut f, client);
    super::tick_until_settled(&mut f);
    Some((f, output, client, gradient))
}

fn teardown(mut f: Fixture, output: &Output) {
    // A rendered frame leaves per-output GPU state the teardown baseline knows
    // nothing about; drop it the way an output disconnect does.
    f.state().render.remove_output(&output.name());
    gl::uninstall(&mut f);
}

/// Render one frame of `output` and fulfil the captures queued on it, as both
/// backends do right after drawing.
fn render_captures(f: &mut Fixture, output: &Output) {
    render_pass(f, output, None);
}

/// [`render_captures`], judging on `screen`, when there is one, whether the
/// frame shows anything new, as a backend's own damage tracking does. Returns
/// whether the pass filled a wlr copy with damage.
fn render_pass(f: &mut Fixture, output: &Output, screen: Option<&mut OutputDamageTracker>) -> bool {
    let mut backend = f
        .state()
        .backend
        .take()
        .expect("the fixture has a renderer");
    let renderer = backend.renderer();
    let elements = crate::render::compose_frame(f.state(), renderer, output, Vec::new());
    if let Some(screen) = screen
        && !matches!(screen.damage_output(1, &elements), Ok((None, _)))
    {
        f.state().screencopy_state.output_changed(output);
    }
    let filled_change = crate::render::render_screencopy(f.state(), renderer, output, &elements);
    crate::render::promote_output_captures(f.state(), output, &elements);
    crate::render::render_capture_frames(f.state(), renderer, output, &elements);
    crate::render::render_toplevel_captures(f.state(), renderer, output);
    f.state().backend = Some(backend);
    filled_change
}

/// The buffer size and stride a wlr frame asked for.
pub(super) fn wlr_params(record: &Record) -> (i32, i32, i32) {
    record
        .lock()
        .unwrap()
        .shm
        .expect("the frame announced its shm buffer")
}

/// Copy a wlr frame into the buffer it asked for, placed `offset` bytes into a
/// pool with `tail` spare bytes after it.
pub(super) fn wlr_copy(
    f: &mut Fixture,
    client: ClientId,
    frame: &ZwlrScreencopyFrameV1,
    record: &Record,
    offset: i32,
    tail: usize,
) -> CaptureBuffer {
    let (w, h, stride) = wlr_params(record);
    let pool_len = offset as usize + (stride * h) as usize + tail;
    let buffer =
        f.client(client)
            .capture_buffer(Format::Xrgb8888, (w, h), stride, offset, pool_len, FILL);
    frame.copy(&buffer.buffer);
    buffer
}

/// [`wlr_copy`] through `copy_with_damage`, into a buffer of exactly the size
/// the frame asked for.
fn wlr_copy_with_damage(
    f: &mut Fixture,
    client: ClientId,
    frame: &ZwlrScreencopyFrameV1,
    record: &Record,
) -> CaptureBuffer {
    let (w, h, stride) = wlr_params(record);
    let buffer = f.client(client).capture_buffer(
        Format::Xrgb8888,
        (w, h),
        stride,
        0,
        (stride * h) as usize,
        FILL,
    );
    frame.copy_with_damage(&buffer.buffer);
    buffer
}

/// RGB of each pixel of a `w`x`h` little-endian xRGB/ARGB image inside `bytes`,
/// row by row from `offset`, rows `stride` apart.
pub(super) fn rgb_pixels(
    bytes: &[u8],
    offset: usize,
    stride: usize,
    (w, h): (i32, i32),
) -> Vec<[u8; 3]> {
    let mut px = Vec::with_capacity((w * h) as usize);
    for row in 0..h as usize {
        let start = offset + row * stride;
        for p in bytes[start..start + w as usize * 4].as_chunks::<4>().0 {
            px.push([p[2], p[1], p[0]]);
        }
    }
    px
}

/// The `(x, y, w, h)` rectangle of a tightly packed `full_w`-wide image.
pub(super) fn crop(
    full: &[[u8; 3]],
    full_w: i32,
    (x, y, w, h): (i32, i32, i32, i32),
) -> Vec<[u8; 3]> {
    let mut px = Vec::with_capacity((w * h) as usize);
    for row in y..y + h {
        let start = (row * full_w + x) as usize;
        px.extend_from_slice(&full[start..start + w as usize]);
    }
    px
}

/// Whether every byte outside the `w`x`h` image at `offset`/`stride` still
/// holds [`FILL`].
fn slack_untouched(bytes: &[u8], offset: usize, stride: usize, (w, h): (i32, i32)) -> bool {
    let row_bytes = w as usize * 4;
    bytes.iter().enumerate().all(|(i, &b)| {
        let inside = i >= offset && {
            let (row, col) = ((i - offset) / stride, (i - offset) % stride);
            row < h as usize && col < row_bytes
        };
        inside || b == FILL
    })
}

/// Capture [`REGION`] and the whole output over wlr-screencopy, on an output
/// at `scale` turned by `transform`, and check the region's buffer is the
/// stretch of the whole output's buffer the region covers. Both buffers are
/// in scanout orientation, so the stretch is the region turned back.
fn region_capture_matches_the_output(test: &str, scale: f64, transform: Transform) {
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer(test) else {
        return;
    };
    let mut f = Fixture::with_config(super::config(CONFIG));
    let output = f.add_output_scaled(1, OUTPUT, scale);
    output.change_current_state(None, Some(transform), None, None);
    gl::install(&mut f, renderer);
    let client = f.add_client();
    map_gradient_window(&mut f, client);
    super::tick_until_settled(&mut f);
    let name = output.name();

    let mode = Size::<i32, Physical>::from((i32::from(OUTPUT.0), i32::from(OUTPUT.1)));
    let turned = transform.transform_size(mode);
    let (x, y, w, h) = REGION;
    let in_output = Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into())
        .to_physical_precise_round(scale)
        .intersection(Rectangle::from_size(turned))
        .expect("the region is on the output");
    let scanout = transform.invert().transform_rect_in(in_output, &turned);

    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (full, full_record) = f.client(client).wlr_capture(&globals, &name, None);
    let (region, region_record) = f.client(client).wlr_capture(&globals, &name, Some(REGION));
    f.roundtrip(client);
    let size = (scanout.size.w, scanout.size.h);
    assert_eq!(
        wlr_params(&region_record),
        (size.0, size.1, size.0 * 4),
        "the region asks for a buffer of its own size"
    );
    let full_buffer = wlr_copy(&mut f, client, &full, &full_record, 0, 0);
    let region_buffer = wlr_copy(&mut f, client, &region, &region_record, 0, 0);
    f.roundtrip(client);
    render_captures(&mut f, &output);
    f.roundtrip(client);
    assert!(
        full_record.lock().unwrap().ready,
        "the full capture completed"
    );
    assert!(
        region_record.lock().unwrap().ready,
        "the region capture completed"
    );

    let full_px = rgb_pixels(
        &full_buffer.pool_bytes(),
        0,
        mode.w as usize * 4,
        (mode.w, mode.h),
    );
    let region_px = rgb_pixels(&region_buffer.pool_bytes(), 0, size.0 as usize * 4, size);
    let stretch = crop(
        &full_px,
        mode.w,
        (scanout.loc.x, scanout.loc.y, size.0, size.1),
    );
    assert_ne!(
        stretch,
        crop(&full_px, mode.w, (0, 0, size.0, size.1)),
        "the scenario needs the region to look different from the buffer's origin"
    );
    assert!(
        region_px == stretch,
        "the region capture holds the output's pixels at the region"
    );

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_wlr_region_capture_shows_that_region_of_the_output() {
    region_capture_matches_the_output("wlr region capture", 1.0, Transform::Normal);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_wlr_region_capture_at_a_fractional_scale_shows_that_region() {
    region_capture_matches_the_output("wlr region at 1.5x", 1.5, Transform::Normal);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_wlr_region_capture_on_a_rotated_output_shows_that_region() {
    region_capture_matches_the_output("wlr region rotated", 1.0, Transform::_90);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_wlr_capture_lands_at_its_buffer_offset_in_a_larger_pool() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("wlr pool offset") else {
        return;
    };
    let name = output.name();

    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (tight, tight_record) = f.client(client).wlr_capture(&globals, &name, Some(REGION));
    let (placed, placed_record) = f.client(client).wlr_capture(&globals, &name, Some(REGION));
    f.roundtrip(client);
    let tight_buffer = wlr_copy(&mut f, client, &tight, &tight_record, 0, 0);
    let placed_buffer = wlr_copy(&mut f, client, &placed, &placed_record, 256, 64);
    f.roundtrip(client);
    render_captures(&mut f, &output);
    f.roundtrip(client);
    assert!(
        placed_record.lock().unwrap().ready,
        "the offset capture completed"
    );

    let size = (REGION.2, REGION.3);
    let stride = REGION.2 as usize * 4;
    let bytes = placed_buffer.pool_bytes();
    assert_eq!(
        rgb_pixels(&bytes, 256, stride, size),
        rgb_pixels(&tight_buffer.pool_bytes(), 0, stride, size),
        "the capture starts at the buffer's offset"
    );
    assert!(
        slack_untouched(&bytes, 256, stride, size),
        "nothing outside the buffer was written"
    );

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_ext_capture_follows_the_buffers_offset_and_stride() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("ext offset and stride") else {
        return;
    };
    let name = output.name();

    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (reference, reference_record) = f.client(client).wlr_capture(&globals, &name, None);
    let (session, session_record) = f.client(client).ext_capture_session(&globals, &name);
    f.roundtrip(client);
    let (w, h, _) = session_record
        .lock()
        .unwrap()
        .shm
        .expect("the session announced its buffer size");
    let reference_buffer = wlr_copy(&mut f, client, &reference, &reference_record, 0, 0);

    // A padded layout in a pool with slack on both sides, in Argb8888: the
    // other format the session advertises.
    let (offset, stride) = (128, w * 4 + 64);
    let pool_len = (offset + stride * h) as usize + 32;
    let buffer =
        f.client(client)
            .capture_buffer(Format::Argb8888, (w, h), stride, offset, pool_len, FILL);
    let (_frame, frame_record) = f.client(client).ext_capture(&session, &buffer.buffer);
    f.roundtrip(client);
    render_captures(&mut f, &output);
    f.roundtrip(client);
    assert!(
        frame_record.lock().unwrap().ready,
        "the ext capture completed"
    );

    let bytes = buffer.pool_bytes();
    let (offset, stride) = (offset as usize, stride as usize);
    assert!(
        rgb_pixels(&bytes, offset, stride, (w, h))
            == rgb_pixels(&reference_buffer.pool_bytes(), 0, w as usize * 4, (w, h)),
        "each row lands at offset + row * stride"
    );
    assert!(
        slack_untouched(&bytes, offset, stride, (w, h)),
        "row padding and pool slack stay untouched"
    );

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_wlr_frame_reports_damage_only_when_copied_with_damage() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("wlr damage") else {
        return;
    };
    let name = output.name();

    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (plain, plain_record) = f.client(client).wlr_capture(&globals, &name, None);
    let (damaged, damaged_record) = f.client(client).wlr_capture(&globals, &name, None);
    f.roundtrip(client);
    let _plain_buffer = wlr_copy(&mut f, client, &plain, &plain_record, 0, 0);
    let _damaged_buffer = wlr_copy_with_damage(&mut f, client, &damaged, &damaged_record);
    f.roundtrip(client);
    render_captures(&mut f, &output);
    f.roundtrip(client);

    let plain_seen = plain_record.lock().unwrap();
    assert!(plain_seen.ready, "the plain copy completed");
    assert_eq!(plain_seen.damage, None, "a plain copy gets no damage event");
    let damaged_seen = damaged_record.lock().unwrap();
    assert!(damaged_seen.ready, "the copy with damage completed");
    assert_eq!(
        damaged_seen.damage,
        Some((0, 0, u32::from(OUTPUT.0), u32::from(OUTPUT.1))),
        "a copy with damage is told the whole frame changed"
    );
    drop((plain_seen, damaged_seen));

    teardown(f, &output);
}

/// A recorder lines its audio up against the frame's stamp, so both protocols
/// stamp on `CLOCK_MONOTONIC`, the clock driftwm advertises.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_captured_frame_is_stamped_on_the_monotonic_clock() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("capture timestamp") else {
        return;
    };
    let name = output.name();

    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (wlr, wlr_record) = f.client(client).wlr_capture(&globals, &name, None);
    let (session, session_record) = f.client(client).ext_capture_session(&globals, &name);
    f.roundtrip(client);
    let (w, h, _) = session_record
        .lock()
        .unwrap()
        .shm
        .expect("the session announced its buffer size");
    let _wlr_buffer = wlr_copy(&mut f, client, &wlr, &wlr_record, 0, 0);
    let ext_buffer = f.client(client).capture_buffer(
        Format::Argb8888,
        (w, h),
        w * 4,
        0,
        (w * 4 * h) as usize,
        FILL,
    );
    let (_frame, ext_record) = f.client(client).ext_capture(&session, &ext_buffer.buffer);
    f.roundtrip(client);
    render_captures(&mut f, &output);
    f.roundtrip(client);

    let now = crate::state::monotonic_now();
    for (protocol, record) in [("wlr", &wlr_record), ("ext", &ext_record)] {
        let stamp = record
            .lock()
            .unwrap()
            .presented
            .unwrap_or_else(|| panic!("the {protocol} frame was stamped"));
        assert!(
            now.abs_diff(stamp) < std::time::Duration::from_secs(2),
            "{protocol} stamped {stamp:?}, monotonic now is {now:?}"
        );
    }

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_ext_capture_into_a_buffer_that_does_not_fit_fails_on_constraints() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("ext buffer constraints") else {
        return;
    };
    let name = output.name();

    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    // A session each, so neither frame waits on damage behind the other.
    let (narrow_session, session_record) = f.client(client).ext_capture_session(&globals, &name);
    let (foreign_session, _) = f.client(client).ext_capture_session(&globals, &name);
    f.roundtrip(client);
    let (w, h, _) = session_record.lock().unwrap().shm.unwrap();

    // One texel too narrow, and a format wl_shm takes but the session never
    // advertised.
    let pool_len = (w * 4 * h) as usize;
    let narrow =
        f.client(client)
            .capture_buffer(Format::Xrgb8888, (w - 1, h), w * 4, 0, pool_len, FILL);
    let foreign =
        f.client(client)
            .capture_buffer(Format::Abgr8888, (w, h), w * 4, 0, pool_len, FILL);
    let (_narrow_frame, narrow_record) = f
        .client(client)
        .ext_capture(&narrow_session, &narrow.buffer);
    let (_foreign_frame, foreign_record) = f
        .client(client)
        .ext_capture(&foreign_session, &foreign.buffer);
    f.roundtrip(client);
    render_captures(&mut f, &output);
    f.roundtrip(client);

    for (what, record, buffer) in [
        ("too narrow", &narrow_record, &narrow),
        ("unadvertised format", &foreign_record, &foreign),
    ] {
        let record = record.lock().unwrap();
        assert!(!record.ready, "a {what} buffer is not reported ready");
        assert_eq!(
            record.failure_reason,
            Some(FailureReason::BufferConstraints),
            "a {what} buffer fails on its constraints"
        );
        assert!(
            buffer.pool_bytes().iter().all(|&b| b == FILL),
            "nothing is written into a {what} buffer"
        );
    }

    teardown(f, &output);
}

const DOT: u16 = 40;
const DOT_BGRA: [u8; 4] = [250, 20, 200, 255];

/// A fresh one-shot render of the scene as RGB, row by row: no damage history
/// to get wrong, so it is what any capture of the same frame must equal.
fn reference_rgb(f: &mut Fixture, output: &Output) -> Vec<[u8; 3]> {
    let mut backend = f
        .state()
        .backend
        .take()
        .expect("the fixture has a renderer");
    let renderer = backend.renderer();
    let elements = crate::render::compose_frame(f.state(), renderer, output, Vec::new());
    let refs: Vec<_> = elements.iter().collect();
    let mode = output.current_mode().unwrap().size;
    let rgba = crate::render::render_elements_to_rgba(renderer, mode, Scale::from(1.0), &refs)
        .expect("the reference renders");
    f.state().backend = Some(backend);
    rgba.as_chunks::<4>()
        .0
        .iter()
        .map(|p| [p[0], p[1], p[2]])
        .collect()
}

/// Full-output shm captures in a row, with a small window moving between them,
/// each equal a fresh render of the same frame: the texture a recording reuses
/// stays whole across incremental frames.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn persistent_shm_captures_stay_whole_across_incremental_frames() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("persistent shm captures") else {
        return;
    };
    let name = output.name();
    let (w, h) = (i32::from(OUTPUT.0), i32::from(OUTPUT.1));

    let gradient = window_by_app_id(&mut f, "gradient").expect("the gradient window is mapped");
    let origin = f.state().stage.position_of_i32(&gradient).unwrap();
    let dot_pixels = DOT_BGRA.repeat(usize::from(DOT) * usize::from(DOT));
    map_window_shm(
        &mut f,
        client,
        "dot",
        (DOT, DOT),
        (i32::from(DOT), i32::from(DOT)),
        &dot_pixels,
    );
    let dot = window_by_app_id(&mut f, "dot").expect("the dot window is mapped");

    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (session, session_record) = f.client(client).ext_capture_session(&globals, &name);
    f.roundtrip(client);
    let (ext_w, ext_h, _) = session_record
        .lock()
        .unwrap()
        .shm
        .expect("the session announced its buffer size");
    assert_eq!(
        (ext_w, ext_h),
        (w, h),
        "the session captures the whole output"
    );

    let mut references = Vec::new();
    let (mut wlr_off, mut ext_off) = (Vec::new(), Vec::new());
    for round in 0..3 {
        let at = (origin.x + 100 + 3 * round, origin.y + 100 + 2 * round);
        f.state().stage.set_position(&dot, at);
        super::tick_until_settled(&mut f);

        let (wlr, wlr_record) = f.client(client).wlr_capture(&globals, &name, None);
        f.roundtrip(client);
        let wlr_buffer = wlr_copy(&mut f, client, &wlr, &wlr_record, 0, 0);
        let ext_buffer = f.client(client).capture_buffer(
            Format::Xrgb8888,
            (w, h),
            w * 4,
            0,
            (w * 4 * h) as usize,
            FILL,
        );
        let (_frame, ext_record) = f.client(client).ext_capture(&session, &ext_buffer.buffer);
        f.roundtrip(client);
        render_captures(&mut f, &output);
        f.roundtrip(client);
        assert!(
            wlr_record.lock().unwrap().ready,
            "round {round}: wlr is ready"
        );
        assert!(
            ext_record.lock().unwrap().ready,
            "round {round}: ext is ready"
        );

        let reference = reference_rgb(&mut f, &output);
        let wlr_px = rgb_pixels(&wlr_buffer.pool_bytes(), 0, w as usize * 4, (w, h));
        let ext_px = rgb_pixels(&ext_buffer.pool_bytes(), 0, w as usize * 4, (w, h));
        if wlr_px != reference {
            wlr_off.push(round);
        }
        if ext_px != reference {
            ext_off.push(round);
        }
        references.push(reference);
    }

    // Collected, not asserted per round, so one protocol failing can't hide
    // the other.
    assert!(
        wlr_off.is_empty() && ext_off.is_empty(),
        "captures differing from a fresh render, by round: wlr {wlr_off:?}, ext {ext_off:?}"
    );
    assert!(
        references.windows(2).all(|pair| pair[0] != pair[1]),
        "the window's move is visible between rounds"
    );
    let changed = references[0]
        .iter()
        .zip(&references[1])
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        changed < (w * h) as usize / 20,
        "the move changes only a small part of the output ({changed} px)"
    );

    teardown(f, &output);
}

/// Map a [`DOT`]-sized window over the gradient, where repainting it changes
/// what a capture of the output shows.
fn map_dot(f: &mut Fixture, client: ClientId) -> WlSurface {
    let gradient = window_by_app_id(f, "gradient").expect("the gradient window is mapped");
    let origin = f.state().stage.position_of_i32(&gradient).unwrap();
    let surface = map_window_shm(
        f,
        client,
        "dot",
        (DOT, DOT),
        (i32::from(DOT), i32::from(DOT)),
        &DOT_BGRA.repeat(usize::from(DOT) * usize::from(DOT)),
    );
    let dot = window_by_app_id(f, "dot").expect("the dot window is mapped");
    f.state()
        .stage
        .set_position(&dot, (origin.x + 100, origin.y + 100));
    super::tick_until_settled(f);
    surface
}

/// The client commits new pixels to the dot window.
fn repaint_dot(f: &mut Fixture, client: ClientId, dot: &WlSurface, bgra: [u8; 4]) {
    repaint(f, client, dot, (i32::from(DOT), i32::from(DOT)), bgra);
}

/// The client commits a `size` buffer of one colour to `surface`.
fn repaint(
    f: &mut Fixture,
    client: ClientId,
    surface: &WlSurface,
    size: (i32, i32),
    bgra: [u8; 4],
) {
    let window = f.client(client).window(surface);
    window.attach_shm_buffer(size, &bgra.repeat((size.0 * size.1) as usize));
    window.commit();
    f.roundtrip(client);
}

/// An ext session on `output`, and an shm buffer of the size it asks for that
/// each of its frames can land in.
fn ext_session(
    f: &mut Fixture,
    client: ClientId,
    globals: &Globals,
    output: &str,
) -> (ExtImageCopyCaptureSessionV1, CaptureBuffer) {
    let (session, record) = f.client(client).ext_capture_session(globals, output);
    let buffer = session_buffer(f, client, &record);
    (session, buffer)
}

/// An shm buffer of the size a new ext session asks for.
pub(super) fn session_buffer(f: &mut Fixture, client: ClientId, record: &Record) -> CaptureBuffer {
    f.roundtrip(client);
    let (w, h, _) = record
        .lock()
        .unwrap()
        .shm
        .expect("the session announced its buffer size");
    f.client(client).capture_buffer(
        Format::Xrgb8888,
        (w, h),
        w * 4,
        0,
        (w * 4 * h) as usize,
        FILL,
    )
}

/// The client asks `session` for its next frame.
pub(super) fn ext_frame(
    f: &mut Fixture,
    client: ClientId,
    session: &ExtImageCopyCaptureSessionV1,
    buffer: &CaptureBuffer,
) -> Record {
    let (_frame, record) = f.client(client).ext_capture(session, &buffer.buffer);
    f.roundtrip(client);
    record
}

/// `passes` render passes of `output`, the client reading what each sent.
fn render_passes(f: &mut Fixture, client: ClientId, output: &Output, passes: usize) {
    for _ in 0..passes {
        render_captures(f, output);
        f.roundtrip(client);
    }
}

/// Whether the frame completed; a failed one fails the test.
pub(super) fn delivered(record: &Record) -> bool {
    let record = record.lock().unwrap();
    assert!(
        !record.failed,
        "the frame failed: {:?}",
        record.failure_reason
    );
    record.ready
}

/// An ext session's first frame is delivered at once, the next one only once
/// something changed: render passes over an unchanged output leave it pending.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_second_ext_frame_of_an_unchanged_output_stays_pending() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("ext frame of an unchanged output") else {
        return;
    };
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (session, buffer) = ext_session(&mut f, client, &globals, &output.name());

    let first = ext_frame(&mut f, client, &session, &buffer);
    render_passes(&mut f, client, &output, 1);
    assert!(delivered(&first), "the first frame is delivered at once");

    let second = ext_frame(&mut f, client, &session, &buffer);
    render_passes(&mut f, client, &output, 4);
    assert!(
        !delivered(&second),
        "nothing changed, so the second frame waits"
    );

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_parked_ext_frame_completes_once_the_output_changes() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("ext frame after a change") else {
        return;
    };
    let dot = map_dot(&mut f, client);
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (session, buffer) = ext_session(&mut f, client, &globals, &output.name());
    let first = ext_frame(&mut f, client, &session, &buffer);
    render_passes(&mut f, client, &output, 1);
    assert!(delivered(&first), "the first frame is delivered at once");

    let second = ext_frame(&mut f, client, &session, &buffer);
    render_passes(&mut f, client, &output, 2);
    assert!(!delivered(&second), "the frame waits while nothing changes");

    repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
    render_passes(&mut f, client, &output, 1);
    assert!(
        delivered(&second),
        "the pass after the window repaints delivers the frame"
    );

    teardown(f, &output);
}

/// A change that renders while the session has no frame parked still counts
/// against the frame it was last delivered: its next request completes on the
/// following pass instead of waiting for another change.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_change_rendered_between_ext_frames_reaches_the_next_one() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("ext change between frames") else {
        return;
    };
    let dot = map_dot(&mut f, client);
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (session, buffer) = ext_session(&mut f, client, &globals, &output.name());
    let first = ext_frame(&mut f, client, &session, &buffer);
    render_passes(&mut f, client, &output, 1);
    assert!(delivered(&first), "the first frame is delivered at once");

    repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
    render_passes(&mut f, client, &output, 3);

    let second = ext_frame(&mut f, client, &session, &buffer);
    render_passes(&mut f, client, &output, 1);
    assert!(
        delivered(&second),
        "the change rendered before the request is the next frame's to show"
    );

    teardown(f, &output);
}

/// Each session waits for a change since its own last frame: serving one
/// neither uses up the other's change nor completes the other's frame.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn two_ext_sessions_on_one_output_wait_for_changes_apart() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("two ext sessions") else {
        return;
    };
    let dot = map_dot(&mut f, client);
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (a, a_buffer) = ext_session(&mut f, client, &globals, &output.name());
    let (b, b_buffer) = ext_session(&mut f, client, &globals, &output.name());
    let a_first = ext_frame(&mut f, client, &a, &a_buffer);
    let b_first = ext_frame(&mut f, client, &b, &b_buffer);
    render_passes(&mut f, client, &output, 1);
    assert!(
        delivered(&a_first) && delivered(&b_first),
        "both first frames are delivered at once"
    );

    repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
    let a_second = ext_frame(&mut f, client, &a, &a_buffer);
    render_passes(&mut f, client, &output, 1);
    assert!(delivered(&a_second), "A is delivered the change");

    let b_second = ext_frame(&mut f, client, &b, &b_buffer);
    let a_third = ext_frame(&mut f, client, &a, &a_buffer);
    render_passes(&mut f, client, &output, 3);
    assert!(
        delivered(&b_second),
        "B is still owed the change A was delivered"
    );
    assert!(
        !delivered(&a_third),
        "A has seen the change, so serving B leaves A's frame waiting"
    );

    teardown(f, &output);
}

/// A render pass of `output` only if something asked for one, as the backend's
/// loop runs them, the client reading what it sent.
fn render_if_asked(f: &mut Fixture, client: ClientId, output: &Output) {
    if f.state().redraws_needed.remove(output) {
        render_captures(f, output);
    }
    f.roundtrip(client);
}

/// A window shown on no output asks no output to redraw when it repaints, yet
/// a capture of it waiting for that repaint completes.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_capture_completes_when_the_window_repaints_on_no_output() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("window capture off every output") else {
        return;
    };
    let dot = map_dot(&mut f, client);
    let window = window_by_app_id(&mut f, "dot").expect("the dot window is mapped");
    f.state().stage.set_position(&window, (100_000, 100_000));
    super::tick_until_settled(&mut f);
    crate::render::refresh_foreign_toplevels(f.state());
    let globals = f.client(client).bind_capture_globals();
    f.double_roundtrip(client);
    let (session, record) = f
        .client(client)
        .ext_toplevel_capture_session(&globals, "dot");
    let buffer = session_buffer(&mut f, client, &record);
    f.state().redraws_needed.clear();

    let first = ext_frame(&mut f, client, &session, &buffer);
    render_if_asked(&mut f, client, &output);
    assert!(delivered(&first), "the first frame is delivered at once");

    let second = ext_frame(&mut f, client, &session, &buffer);
    for _ in 0..3 {
        render_if_asked(&mut f, client, &output);
    }
    assert!(!delivered(&second), "the window has not changed");

    repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
    render_if_asked(&mut f, client, &output);
    assert!(
        delivered(&second),
        "the repaint gets the frame a pass that delivers it"
    );

    teardown(f, &output);
}

/// [`CONFIG`] at one capture a second: a pass run right after a delivery is
/// held back with time to spare, however slow the machine.
fn capped_config() -> String {
    format!("{CONFIG}\n[backend]\nmax_capture_fps = 1\n")
}

/// Block until the process-wide font scan has landed, so the fixture's
/// font-ready ping, which marks every output dirty, fires in the next dispatch
/// rather than at some later point of the scenario.
pub(super) fn settle_fonts() {
    let (fonts_loaded, loaded) = std::sync::mpsc::channel();
    driftwm::text::warm_fonts(move || {
        let _ = fonts_loaded.send(());
    });
    loaded
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the font scan finishes");
}

/// Run the compositor's loop, its timers included, and the passes of `output`
/// it asks for, until `record`'s frame completes or `limit` runs out; whether
/// it completed.
fn passes_until_delivered(
    f: &mut Fixture,
    client: ClientId,
    output: &Output,
    record: &Record,
    limit: std::time::Duration,
) -> bool {
    let deadline = std::time::Instant::now() + limit;
    while !delivered(record) {
        let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) else {
            return false;
        };
        let server = &mut f.state.server;
        server
            .event_loop
            .dispatch(Some(left), &mut server.state)
            .unwrap();
        render_if_asked(f, client, output);
    }
    true
}

/// A window capture the rate cap holds back is delivered once it comes due,
/// though the window does not change again to ask for a pass.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_capture_held_back_by_the_rate_cap_is_delivered_when_it_comes_due() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup_with("rate-capped window capture", &capped_config())
    else {
        return;
    };
    // A late font-ready ping would clear the redraw the retry asks for.
    settle_fonts();
    let dot = map_dot(&mut f, client);
    crate::render::refresh_foreign_toplevels(f.state());
    let globals = f.client(client).bind_capture_globals();
    f.double_roundtrip(client);
    let (session, record) = f
        .client(client)
        .ext_toplevel_capture_session(&globals, "dot");
    let buffer = session_buffer(&mut f, client, &record);
    f.state().redraws_needed.clear();

    let first = ext_frame(&mut f, client, &session, &buffer);
    render_if_asked(&mut f, client, &output);
    assert!(delivered(&first), "the first frame is delivered at once");

    // The first frame starts no interval; the first one judged does.
    let second = ext_frame(&mut f, client, &session, &buffer);
    repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
    render_if_asked(&mut f, client, &output);
    assert!(delivered(&second), "the repaint is delivered");

    let third = ext_frame(&mut f, client, &session, &buffer);
    repaint_dot(&mut f, client, &dot, [200, 40, 20, 255]);
    render_if_asked(&mut f, client, &output);
    assert!(!delivered(&third), "the cap holds the next repaint back");

    assert!(
        passes_until_delivered(
            &mut f,
            client,
            &output,
            &third,
            std::time::Duration::from_secs(3)
        ),
        "the held-back frame gets a pass of its own once it is due"
    );

    teardown(f, &output);
}

/// The default config with driftwm's own chrome on every window: its title
/// bar, which only a rule gives, and a border marking the focused window. The
/// background, shadow and corners stay the defaults.
const DEFAULT_SCENE: &str = "[decorations]\n\
                             border_width = 2\n\
                             border_color_focused = \"#ee8833\"\n\
                             \n\
                             [[window_rules]]\n\
                             app_id = \"*\"\n\
                             decoration = \"server\"\n";

/// Room for the gradient window with its bar, border and shadow.
const SCENE_OUTPUT: (u16, u16) = (1024, 640);

/// The scene a session runs in: [`DEFAULT_SCENE`] around the gradient window,
/// its title text rasterized.
fn default_scene(test: &str) -> Option<(Fixture, Output, ClientId, WlSurface)> {
    let scene = gradient_scene(test, DEFAULT_SCENE, SCENE_OUTPUT)?;
    // Text rasterizes empty until the font scan lands, which would repaint the
    // bar between two passes.
    settle_fonts();
    Some(scene)
}

/// Land the camera, then rest the pointer on the gradient window's content,
/// `at` from its top-left corner.
fn rest_pointer(f: &mut Fixture, at: (f64, f64)) {
    super::settle(f);
    let window = window_by_app_id(f, "gradient").expect("the gradient window is mapped");
    let origin = f.state().stage.position_of(&window).unwrap();
    super::motion(f, Point::from((origin.x() + at.0, origin.y() + at.1)));
}

/// One pass of `output` the way a backend draws it: the background brought to
/// the view, the cursor composed in, the screen drawn and the captures
/// fulfilled, and the view it drew kept for the next pass to compare against.
fn backend_pass(f: &mut Fixture, output: &Output) {
    crate::render::prepare_background_frame(f.state(), output, std::time::Instant::now());
    let mut backend = f
        .state()
        .backend
        .take()
        .expect("the fixture has a renderer");
    let renderer = backend.renderer();
    let (camera, zoom) = {
        let os = crate::state::output_state(output);
        (os.camera, os.zoom)
    };
    let scale = output.current_scale().fractional_scale();
    let cursor =
        crate::render::build_cursor_elements(f.state(), renderer, output, camera, zoom, scale, 1.0);
    let elements = crate::render::compose_frame(f.state(), renderer, output, cursor);
    let refs: Vec<_> = elements.iter().collect();
    let mode = output.current_mode().unwrap().size;
    crate::render::render_elements_to_rgba(renderer, mode, Scale::from(scale), &refs)
        .expect("the screen renders");
    drop(refs);
    crate::render::render_screencopy(f.state(), renderer, output, &elements);
    crate::render::promote_output_captures(f.state(), output, &elements);
    crate::render::render_capture_frames(f.state(), renderer, output, &elements);
    crate::render::render_toplevel_captures(f.state(), renderer, output);
    drop(elements);
    f.state().backend = Some(backend);

    let (camera, zoom) = f.state().world_view(output);
    {
        let mut os = crate::state::output_state(output);
        os.last_rendered_camera = camera;
        os.last_rendered_zoom = zoom;
    }
    crate::render::post_render(f.state(), output);
}

/// `passes` [`backend_pass`]es of `output`, the client reading what each sent.
fn backend_passes(f: &mut Fixture, client: ClientId, output: &Output, passes: usize) {
    for _ in 0..passes {
        backend_pass(f, output);
        f.roundtrip(client);
    }
}

/// What a capture of the default scene at zoom 1 shows besides the windows, so
/// an idle scenario cannot pass on a scene that lost its chrome: the dot grid
/// in a corner clear of the window, a title bar's white, and the focused
/// window's border.
fn assert_default_chrome(buffer: &CaptureBuffer) {
    let (w, h) = (i32::from(SCENE_OUTPUT.0), i32::from(SCENE_OUTPUT.1));
    let px = rgb_pixels(&buffer.pool_bytes(), 0, w as usize * 4, (w, h));
    let corner = crop(&px, w, (0, 0, 160, 100));
    assert!(
        corner.iter().any(|p| *p != corner[0]),
        "the dot grid shows around the window"
    );
    // More white than the cursor could paint.
    assert!(
        px.iter().filter(|p| **p == [0xff; 3]).count() > 5000,
        "a title bar shows"
    );
    assert!(px.contains(&[0xee, 0x88, 0x33]), "the focused border shows");
}

/// A session's second frame waits over several passes of a scene nothing
/// changes in, and `change` then gets it delivered.
fn parked_until(
    f: &mut Fixture,
    client: ClientId,
    output: &Output,
    session: &ExtImageCopyCaptureSessionV1,
    buffer: &CaptureBuffer,
    change: impl FnOnce(&mut Fixture),
) {
    let first = ext_frame(f, client, session, buffer);
    backend_passes(f, client, output, 1);
    assert!(delivered(&first), "the first frame is delivered at once");

    let second = ext_frame(f, client, session, buffer);
    backend_passes(f, client, output, 4);
    assert!(
        !delivered(&second),
        "nothing changed, so the second frame waits"
    );

    change(f);
    backend_passes(f, client, output, 1);
    assert!(delivered(&second), "the change delivers the frame");
}

/// An output session painting cursors, of the default scene: shader
/// background, a window with title bar, border, shadow and corners, the cursor
/// resting on it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_idle_default_scene_leaves_an_output_capture_parked() {
    let _gl = gl::lock();
    let Some((mut f, output, client, gradient)) = default_scene("idle default scene") else {
        return;
    };
    rest_pointer(&mut f, (200.0, 150.0));
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (session, record) = f
        .client(client)
        .ext_cursor_capture_session(&globals, &output.name());
    let buffer = session_buffer(&mut f, client, &record);

    parked_until(&mut f, client, &output, &session, &buffer, |f| {
        repaint(f, client, &gradient, GRADIENT, [20, 200, 40, 255]);
    });
    assert_default_chrome(&buffer);

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_idle_default_scene_with_overlapping_windows_leaves_an_output_capture_parked() {
    let _gl = gl::lock();
    let Some((mut f, output, client, _)) = default_scene("idle overlapping windows") else {
        return;
    };
    super::settle(&mut f);
    let camera = f.state().camera();
    let dot = map_dot(&mut f, client);
    // Mapping flies the camera to where the dot opened, not where it was put.
    super::park_view(&mut f, camera, 1.0);
    rest_pointer(&mut f, (200.0, 150.0));
    let focused = f.state().focus_root_window();
    assert!(
        focused.is_some() && focused == window_by_app_id(&mut f, "dot"),
        "the window on top has the focus"
    );
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (session, record) = f
        .client(client)
        .ext_cursor_capture_session(&globals, &output.name());
    let buffer = session_buffer(&mut f, client, &record);

    parked_until(&mut f, client, &output, &session, &buffer, |f| {
        repaint_dot(f, client, &dot, [20, 200, 40, 255]);
    });
    assert_default_chrome(&buffer);

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_idle_zoomed_default_scene_leaves_an_output_capture_parked() {
    let _gl = gl::lock();
    let Some((mut f, output, client, gradient)) = default_scene("idle zoomed scene") else {
        return;
    };
    super::settle(&mut f);
    let window = window_by_app_id(&mut f, "gradient").expect("the gradient window is mapped");
    let origin = f.state().stage.position_of(&window).unwrap();
    super::park_view(
        &mut f,
        Point::from((origin.x() - 61.5, origin.y() - 47.25)),
        0.8,
    );
    rest_pointer(&mut f, (200.0, 150.0));
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (session, record) = f
        .client(client)
        .ext_cursor_capture_session(&globals, &output.name());
    let buffer = session_buffer(&mut f, client, &record);

    parked_until(&mut f, client, &output, &session, &buffer, |f| {
        repaint(f, client, &gradient, GRADIENT, [20, 200, 40, 255]);
    });

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn an_idle_window_of_the_default_scene_leaves_its_capture_parked() {
    let _gl = gl::lock();
    let Some((mut f, output, client, gradient)) = default_scene("idle window in default scene")
    else {
        return;
    };
    rest_pointer(&mut f, (200.0, 150.0));
    crate::render::refresh_foreign_toplevels(f.state());
    let globals = f.client(client).bind_capture_globals();
    f.double_roundtrip(client);
    let (session, record) = f
        .client(client)
        .ext_toplevel_capture_session(&globals, "gradient");
    let buffer = session_buffer(&mut f, client, &record);

    parked_until(&mut f, client, &output, &session, &buffer, |f| {
        repaint(f, client, &gradient, GRADIENT, [20, 200, 40, 255]);
    });

    teardown(f, &output);
}

/// A cursor moving over an otherwise idle scene is a change for a session
/// that paints cursors, and none for one that does not.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_cursor_move_completes_only_the_frames_that_paint_cursors() {
    let _gl = gl::lock();
    let Some((mut f, output, client, _)) = default_scene("cursor move") else {
        return;
    };
    rest_pointer(&mut f, (200.0, 150.0));
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (painted, record) = f
        .client(client)
        .ext_cursor_capture_session(&globals, &output.name());
    let painted_buffer = session_buffer(&mut f, client, &record);
    let (bare, bare_buffer) = ext_session(&mut f, client, &globals, &output.name());

    let painted_first = ext_frame(&mut f, client, &painted, &painted_buffer);
    let bare_first = ext_frame(&mut f, client, &bare, &bare_buffer);
    backend_passes(&mut f, client, &output, 1);
    assert!(
        delivered(&painted_first) && delivered(&bare_first),
        "both first frames are delivered at once"
    );

    let painted_second = ext_frame(&mut f, client, &painted, &painted_buffer);
    let bare_second = ext_frame(&mut f, client, &bare, &bare_buffer);
    backend_passes(&mut f, client, &output, 2);
    assert!(
        !delivered(&painted_second) && !delivered(&bare_second),
        "both wait while nothing moves"
    );

    rest_pointer(&mut f, (260.0, 190.0));
    backend_passes(&mut f, client, &output, 2);
    assert!(
        delivered(&painted_second),
        "the session painting cursors is shown the move"
    );
    assert!(
        !delivered(&bare_second),
        "the session without cursors has nothing new to show"
    );

    teardown(f, &output);
}

/// A change that renders while the rate cap holds a frame back is still that
/// frame's to show once it comes due: the pass that held it back did not use
/// the change up.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_change_held_back_by_the_rate_cap_is_delivered_when_the_frame_comes_due() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup_with("rate-capped output capture", &capped_config())
    else {
        return;
    };
    // A late font-ready ping would clear the redraw the retry asks for.
    settle_fonts();
    let dot = map_dot(&mut f, client);
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (session, buffer) = ext_session(&mut f, client, &globals, &output.name());
    f.state().redraws_needed.clear();

    let first = ext_frame(&mut f, client, &session, &buffer);
    render_if_asked(&mut f, client, &output);
    assert!(delivered(&first), "the first frame is delivered at once");

    // The first frame starts no interval; the first one judged does.
    let second = ext_frame(&mut f, client, &session, &buffer);
    repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
    render_if_asked(&mut f, client, &output);
    assert!(delivered(&second), "the repaint is delivered");

    let third = ext_frame(&mut f, client, &session, &buffer);
    repaint_dot(&mut f, client, &dot, [200, 40, 20, 255]);
    render_if_asked(&mut f, client, &output);
    assert!(!delivered(&third), "the cap holds the next repaint back");

    assert!(
        passes_until_delivered(
            &mut f,
            client,
            &output,
            &third,
            std::time::Duration::from_secs(3)
        ),
        "the repaint the cap held back is delivered once the frame is due"
    );

    teardown(f, &output);
}

/// The scale change below moves every element; only a judgement at the new
/// scale still sees the window hanging off the output's left edge.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn after_a_scale_change_a_change_is_judged_where_it_shows() {
    let _gl = gl::lock();
    let Some((mut f, output, client, gradient)) =
        gradient_scene("ext frame after a scale change", CONFIG, OUTPUT)
    else {
        return;
    };
    let window = window_by_app_id(&mut f, "gradient").expect("the gradient window is mapped");
    let origin = f.state().stage.position_of(&window).unwrap();
    // Two thirds of the window off the left edge: at 2x, a judgement at the
    // old scale would put all of it there.
    super::park_view(
        &mut f,
        Point::from((origin.x() + 400.0, origin.y() - 20.0)),
        1.0,
    );
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let (session, buffer) = ext_session(&mut f, client, &globals, &output.name());
    let first = ext_frame(&mut f, client, &session, &buffer);
    render_passes(&mut f, client, &output, 1);
    assert!(delivered(&first), "the first frame is delivered at once");

    f.state().reload_config_from_contents(&format!(
        "{CONFIG}\n[[outputs]]\nname = \"{}\"\nscale = 2.0\n",
        output.name()
    ));
    // The fixture has no backend to drain the mode intent a reload queues.
    f.state().pending_mode_changes.clear();
    assert_eq!(output.current_scale().fractional_scale(), 2.0);
    let second = ext_frame(&mut f, client, &session, &buffer);
    render_passes(&mut f, client, &output, 1);
    assert!(delivered(&second), "the output at 2x is a new picture");

    let third = ext_frame(&mut f, client, &session, &buffer);
    render_passes(&mut f, client, &output, 2);
    assert!(!delivered(&third), "nothing changed since");

    repaint(&mut f, client, &gradient, GRADIENT, [20, 200, 40, 255]);
    render_passes(&mut f, client, &output, 1);
    assert!(
        delivered(&third),
        "the repaint of the window's visible part is delivered"
    );

    teardown(f, &output);
}

/// An output drawn the way a backend draws it: only when something asked for a
/// pass, and knowing whether the pass put anything new on the screen.
struct Screen {
    output: Output,
    shown: OutputDamageTracker,
}

impl Screen {
    /// `output`, with its settled scene on the screen and no pass asked for.
    fn new(f: &mut Fixture, output: &Output) -> Self {
        // A late font-ready ping would ask for a pass of its own.
        settle_fonts();
        super::tick_until_settled(f);
        let mut screen = Screen {
            output: output.clone(),
            shown: OutputDamageTracker::from_output(output),
        };
        f.state().redraws_needed.insert(output.clone());
        screen.draw(f);
        screen
    }

    fn pass_asked(&self, f: &mut Fixture) -> bool {
        f.state().redraws_needed.contains(&self.output)
    }

    /// Every pass asked for, each of which may ask for the next.
    fn draw(&mut self, f: &mut Fixture) {
        for _ in 0..10 {
            if !f.state().redraws_needed.remove(&self.output) {
                return;
            }
            render_pass(f, &self.output, Some(&mut self.shown));
        }
        panic!("the output is drawn over and over");
    }
}

/// The client asks for a wlr copy with damage of `region` of the output, or of
/// all of it.
fn next_wlr_copy(
    f: &mut Fixture,
    client: ClientId,
    globals: &Globals,
    output: &Output,
    region: Option<(i32, i32, i32, i32)>,
) -> (Record, CaptureBuffer) {
    let (frame, record) = f
        .client(client)
        .wlr_capture(globals, &output.name(), region);
    f.roundtrip(client);
    let buffer = wlr_copy_with_damage(f, client, &frame, &record);
    f.roundtrip(client);
    (record, buffer)
}

/// A recorder that asks for changes only gets the last frame of a change, also
/// when that frame is drawn before the recorder asks for it. Once it has it,
/// asking again costs no pass and waits.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_change_drawn_between_wlr_copies_reaches_the_next_one() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("wlr change between copies") else {
        return;
    };
    let dot = map_dot(&mut f, client);
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let mut screen = Screen::new(&mut f, &output);

    let (first, _) = next_wlr_copy(&mut f, client, &globals, &output, None);
    repaint_dot(&mut f, client, &dot, [120, 20, 40, 255]);
    screen.draw(&mut f);
    f.roundtrip(client);
    assert!(delivered(&first), "the first copy is delivered");

    repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
    screen.draw(&mut f);
    let (second, buffer) = next_wlr_copy(&mut f, client, &globals, &output, None);
    screen.draw(&mut f);
    f.roundtrip(client);
    assert!(
        delivered(&second),
        "the repaint is the second copy's to show"
    );
    let (w, h) = (i32::from(OUTPUT.0), i32::from(OUTPUT.1));
    assert!(
        rgb_pixels(&buffer.pool_bytes(), 0, w as usize * 4, (w, h))
            == reference_rgb(&mut f, &output),
        "the copy is what the screen shows"
    );

    let (third, _) = next_wlr_copy(&mut f, client, &globals, &output, None);
    assert!(
        !screen.pass_asked(&mut f),
        "nothing is new, so nothing is drawn"
    );
    // Another reason to draw doesn't make the picture new.
    f.state().redraws_needed.insert(output.clone());
    screen.draw(&mut f);
    f.roundtrip(client);
    assert!(!delivered(&third), "the third copy waits for a change");

    repaint_dot(&mut f, client, &dot, [200, 40, 20, 255]);
    screen.draw(&mut f);
    f.roundtrip(client);
    assert!(delivered(&third), "the change completes the waiting copy");

    teardown(f, &output);
}

/// All of the output is new to a client that has no copy of it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_first_wlr_copy_with_damage_of_an_idle_output_is_delivered_at_once() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("first wlr copy with damage") else {
        return;
    };
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let mut screen = Screen::new(&mut f, &output);

    let (first, _) = next_wlr_copy(&mut f, client, &globals, &output, None);
    screen.draw(&mut f);
    f.roundtrip(client);
    assert!(delivered(&first));

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_wlr_copy_held_back_by_the_rate_cap_is_delivered_when_it_comes_due() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup_with("rate-capped wlr copy", &capped_config()) else {
        return;
    };
    let dot = map_dot(&mut f, client);
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let mut screen = Screen::new(&mut f, &output);

    let (first, _) = next_wlr_copy(&mut f, client, &globals, &output, None);
    repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
    screen.draw(&mut f);
    f.roundtrip(client);
    assert!(delivered(&first), "the first copy is delivered");

    let (second, _) = next_wlr_copy(&mut f, client, &globals, &output, None);
    repaint_dot(&mut f, client, &dot, [200, 40, 20, 255]);
    screen.draw(&mut f);
    f.roundtrip(client);
    assert!(!delivered(&second), "the cap holds the next change back");

    assert!(
        passes_until_delivered(
            &mut f,
            client,
            &output,
            &second,
            std::time::Duration::from_secs(3)
        ),
        "the held-back copy gets a pass of its own once it is due"
    );

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_held_back_wlr_copy_asks_for_no_pass_of_an_output_unplugged_meanwhile() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup_with("held-back copy, unplugged", &capped_config())
    else {
        return;
    };
    let dot = map_dot(&mut f, client);
    let unplugged = f.add_output(2, OUTPUT);
    let globals = f.client(client).bind_capture_globals();
    f.double_roundtrip(client);
    // The unplugged output's copy comes due first.
    let outputs = [&unplugged, &output];
    let mut screens = outputs.map(|output| Screen::new(&mut f, output));

    for (change, expected) in [(false, true), (true, false)] {
        if change {
            repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
        }
        let got = screens.each_mut().map(|screen| {
            let output = screen.output.clone();
            let (record, _) = next_wlr_copy(&mut f, client, &globals, &output, None);
            screen.draw(&mut f);
            f.roundtrip(client);
            delivered(&record)
        });
        assert_eq!(got, [expected; 2], "the cap holds back the second copies");
    }

    f.remove_output(&unplugged);
    f.state().redraws_needed.clear();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !f.state().redraws_needed.contains(&output) {
        let left = deadline
            .checked_duration_since(std::time::Instant::now())
            .expect("the output still there is asked for its pass");
        let server = &mut f.state.server;
        server
            .event_loop
            .dispatch(Some(left), &mut server.state)
            .unwrap();
    }
    assert!(!f.state().redraws_needed.contains(&unplugged));

    f.state().render.remove_output(&unplugged.name());
    teardown(f, &output);
}

/// Any output's pass delivers a window capture, so the ones left do it for the
/// unplugged or dark one that held it back.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_window_capture_held_back_on_an_output_gone_or_dark_meanwhile_is_delivered() {
    let _gl = gl::lock();
    for dark in [false, true] {
        held_back_window_capture_is_delivered_elsewhere(dark);
    }
}

/// `dark`: the output that holds the capture back goes dark, else unplugged.
fn held_back_window_capture_is_delivered_elsewhere(dark: bool) {
    let Some((mut f, output, client)) =
        setup_with("held-back window capture, gone or dark", &capped_config())
    else {
        return;
    };
    settle_fonts();
    let dot = map_dot(&mut f, client);
    let gone = f.add_output(2, OUTPUT);
    f.state().active_outputs.insert(output.clone());
    crate::render::refresh_foreign_toplevels(f.state());
    let globals = f.client(client).bind_capture_globals();
    f.double_roundtrip(client);
    let (session, record) = f
        .client(client)
        .ext_toplevel_capture_session(&globals, "dot");
    let buffer = session_buffer(&mut f, client, &record);

    // The first frame starts no interval; the first one judged does.
    let [first, second, held_back] = [60, 120, 180].map(|green| {
        let frame = ext_frame(&mut f, client, &session, &buffer);
        repaint_dot(&mut f, client, &dot, [20, green, 40, 255]);
        render_captures(&mut f, &gone);
        f.roundtrip(client);
        frame
    });
    assert!(delivered(&first) && delivered(&second));
    assert!(!delivered(&held_back), "the cap holds the third back");

    if dark {
        f.state().dpms_off_outputs.insert(gone.clone());
    } else {
        f.remove_output(&gone);
    }
    f.state().redraws_needed.clear();
    assert!(
        passes_until_delivered(
            &mut f,
            client,
            &output,
            &held_back,
            std::time::Duration::from_secs(3)
        ),
        "dark: {dark}: the held-back frame gets a pass of the output that is left"
    );

    f.state().render.remove_output(&gone.name());
    teardown(f, &output);
}

/// After a pass that changed nothing on screen the udev backend draws no other
/// for a refresh period, unless the pass filled a wlr copy with damage. A copy
/// still queued must not count: it would have the backend draw in a loop.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_pass_reports_a_wlr_copy_with_damage_only_once_it_is_filled() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup_with("wlr copy reported", &capped_config()) else {
        return;
    };
    let dot = map_dot(&mut f, client);
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let mut screen = Screen::new(&mut f, &output);

    let (first, _) = next_wlr_copy(&mut f, client, &globals, &output, None);
    let filled = render_pass(&mut f, &output, Some(&mut screen.shown));
    f.roundtrip(client);
    assert!(delivered(&first) && filled, "a copy due is filled");

    let (second, _) = next_wlr_copy(&mut f, client, &globals, &output, None);
    let filled = render_pass(&mut f, &output, Some(&mut screen.shown));
    assert!(!filled, "nothing changed, so the copy stays queued");

    repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
    let filled = render_pass(&mut f, &output, Some(&mut screen.shown));
    f.roundtrip(client);
    assert!(!delivered(&second), "the cap holds the change back");
    assert!(!filled, "a copy held back stays queued");

    let (frame, plain) = f.client(client).wlr_capture(&globals, &output.name(), None);
    f.roundtrip(client);
    let _buffer = wlr_copy(&mut f, client, &frame, &plain, 0, 0);
    f.roundtrip(client);
    let filled = render_pass(&mut f, &output, Some(&mut screen.shown));
    f.roundtrip(client);
    assert!(delivered(&plain), "a plain copy is made at once");
    assert!(!filled, "its client can ask for the next one right away");

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn two_wlr_recorders_on_one_output_wait_for_changes_apart() {
    let _gl = gl::lock();
    let Some((mut f, output, a)) = setup("two wlr recorders") else {
        return;
    };
    let dot = map_dot(&mut f, a);
    let b = f.add_client();
    let a_globals = f.client(a).bind_capture_globals();
    let b_globals = f.client(b).bind_capture_globals();
    f.roundtrip(a);
    f.roundtrip(b);
    let mut screen = Screen::new(&mut f, &output);

    let (a_first, _) = next_wlr_copy(&mut f, a, &a_globals, &output, None);
    let (b_first, _) = next_wlr_copy(&mut f, b, &b_globals, &output, None);
    screen.draw(&mut f);
    f.roundtrip(a);
    f.roundtrip(b);
    assert!(delivered(&a_first) && delivered(&b_first));

    let (a_second, _) = next_wlr_copy(&mut f, a, &a_globals, &output, None);
    repaint_dot(&mut f, a, &dot, [20, 200, 40, 255]);
    screen.draw(&mut f);
    f.roundtrip(a);
    assert!(delivered(&a_second), "A is delivered the change");

    let (a_third, _) = next_wlr_copy(&mut f, a, &a_globals, &output, None);
    let (b_second, _) = next_wlr_copy(&mut f, b, &b_globals, &output, None);
    screen.draw(&mut f);
    f.roundtrip(a);
    f.roundtrip(b);
    assert!(delivered(&b_second), "B is still owed the change");
    assert!(
        !delivered(&a_third),
        "A has it, so serving B completes nothing of A's"
    );

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_copy_of_one_region_leaves_the_change_owed_to_the_other() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("wlr copies of two regions") else {
        return;
    };
    let dot = map_dot(&mut f, client);
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let mut screen = Screen::new(&mut f, &output);
    let mut copy = |f: &mut Fixture, region| {
        let (record, _) = next_wlr_copy(f, client, &globals, &output, region);
        screen.draw(f);
        f.roundtrip(client);
        delivered(&record)
    };
    let regions = [Some(REGION), None];

    for region in regions {
        assert!(copy(&mut f, region), "the first copy of {region:?}");
    }
    repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
    for region in regions {
        assert!(copy(&mut f, region), "the change in {region:?}");
    }
    for region in regions {
        assert!(!copy(&mut f, region), "nothing new in {region:?}");
    }

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_change_a_cancelled_wlr_copy_waited_for_reaches_the_next_one() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("cancelled wlr copy") else {
        return;
    };
    let dot = map_dot(&mut f, client);
    let globals = f.client(client).bind_capture_globals();
    f.roundtrip(client);
    let mut screen = Screen::new(&mut f, &output);
    let (first, _) = next_wlr_copy(&mut f, client, &globals, &output, None);
    screen.draw(&mut f);
    f.roundtrip(client);
    assert!(delivered(&first), "the first copy is delivered");

    let (cancelled, record) = f.client(client).wlr_capture(&globals, &output.name(), None);
    f.roundtrip(client);
    let _buffer = wlr_copy_with_damage(&mut f, client, &cancelled, &record);
    cancelled.destroy();
    f.roundtrip(client);
    repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
    screen.draw(&mut f);

    let (next, _) = next_wlr_copy(&mut f, client, &globals, &output, None);
    screen.draw(&mut f);
    f.roundtrip(client);
    assert!(delivered(&next), "the client never got the change");

    teardown(f, &output);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_change_on_one_output_leaves_a_wlr_copy_of_the_other_waiting() {
    let _gl = gl::lock();
    let Some((mut f, output, client)) = setup("wlr copies of two outputs") else {
        return;
    };
    let dot = map_dot(&mut f, client);
    let other = f.add_output(2, OUTPUT);
    crate::state::output_state(&other).camera = Point::from((50_000.0, 50_000.0));
    let globals = f.client(client).bind_capture_globals();
    f.double_roundtrip(client);
    let mut screens = [&output, &other].map(|output| Screen::new(&mut f, output));

    for (change, expected) in [(false, [true, true]), (true, [true, false])] {
        if change {
            repaint_dot(&mut f, client, &dot, [20, 200, 40, 255]);
            for screen in &mut screens {
                screen.draw(&mut f);
            }
        }
        let got = screens.each_mut().map(|screen| {
            let output = screen.output.clone();
            let (record, _) = next_wlr_copy(&mut f, client, &globals, &output, None);
            screen.draw(&mut f);
            f.roundtrip(client);
            delivered(&record)
        });
        assert_eq!(got, expected, "change: {change}");
    }

    f.state().render.remove_output(&other.name());
    teardown(f, &output);
}
