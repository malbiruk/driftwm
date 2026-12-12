//! How a canvas screenshot reaches its target path: a band of rows at a time
//! into a fresh file beside it, renamed into place, so a symlink at the target
//! is replaced rather than written through, a failed write leaves the target
//! as it was, and no temp file outlives the capture.
//!
//! The GL scenarios are `#[ignore]`d like the others; each takes [`gl::lock`]
//! first.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use smithay::utils::Size;

use driftwm::canvas::CanvasRect;

use crate::render::PngStream;

use super::real::TempDir;
use super::{Fixture, gl, map_window_shm, tick_until_settled, window_by_app_id};

fn capture_to(f: &mut Fixture, path: &Path) -> Result<(), String> {
    let mut backend = f
        .state()
        .backend
        .take()
        .expect("the fixture has a renderer");
    let region = CanvasRect::new((0, 0).into(), (32, 16).into());
    let result = crate::render::capture_region_to_png(
        f.state(),
        backend.renderer(),
        region,
        1.0,
        true,
        None,
        path,
    );
    f.state().backend = Some(backend);
    result.map(|_| ())
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn setup(test: &str) -> Option<Fixture> {
    let renderer = gl::surfaceless_renderer(test)?;
    let mut f = Fixture::with_config(super::config("[background]\ntype = \"none\"\n"));
    f.add_output(1, (640, 400));
    gl::install(&mut f, renderer);
    Some(f)
}

/// Side of the square the band scenarios capture, at one px per canvas unit.
const SIDE: i32 = 48;
/// Bytes in one row of it.
const ROW: usize = SIDE as usize * 4;

/// Opaque pixels that never repeat, so no stretch of a capture compresses to
/// next to nothing.
fn noise_bgra(w: i32, h: i32) -> Vec<u8> {
    let mut x = 0x9e37_79b9_u32;
    (0..w * h)
        .flat_map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let [b, g, r, _] = x.to_le_bytes();
            [b, g, r, 255]
        })
        .collect()
}

/// [`setup`] with a 64 px window of noise at the canvas origin.
fn noise_setup(test: &str) -> Option<Fixture> {
    let mut f = setup(test)?;
    let client = f.add_client();
    let pixels = noise_bgra(64, 64);
    map_window_shm(&mut f, client, "noise", (64, 64), (64, 64), &pixels);
    let window = window_by_app_id(&mut f, "noise").expect("the window maps");
    f.state().map_window(window, (0, 0), false);
    tick_until_settled(&mut f);
    Some(f)
}

/// The square inside the noise window, clear of its rounded corners.
fn noise_region() -> CanvasRect {
    CanvasRect::new((8, 8).into(), (SIDE, SIDE).into())
}

/// [`noise_region`] rendered in one tile.
fn render_noise_whole(f: &mut Fixture) -> image::RgbaImage {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let img = crate::render::render_region(
        f.state(),
        backend.renderer(),
        noise_region(),
        1.0,
        true,
        None,
        4096,
    );
    f.state().backend = Some(backend);
    let img = img.expect("render the region");
    assert!(
        img.pixels().all(|p| p[3] == 255),
        "test setup: noise across the region"
    );
    img
}

/// [`noise_region`] in tiles of at most `max_tile` px and bands of at most
/// `max_band_bytes`, each band handed to `sink`.
fn render_noise_bands(
    f: &mut Fixture,
    max_tile: i32,
    max_band_bytes: usize,
    sink: impl FnMut(Vec<u8>) -> Result<(), String>,
) -> Result<(), String> {
    let mut backend = f.state().backend.take().expect("renderer installed");
    let rendered = crate::render::render_bands(
        f.state(),
        backend.renderer(),
        noise_region(),
        1.0,
        Size::from((SIDE, SIDE)),
        true,
        None,
        max_tile,
        max_band_bytes,
        sink,
    );
    f.state().backend = Some(backend);
    rendered
}

/// A file on a disk with `room` bytes left.
struct DiskWithRoom {
    file: std::fs::File,
    room: usize,
}

impl Write for DiskWithRoom {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() > self.room {
            return Err(std::io::Error::from_raw_os_error(libc::ENOSPC));
        }
        self.room -= buf.len();
        self.file.write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_symlink_at_the_target_is_replaced_not_written_through() {
    let _gl = gl::lock();
    let Some(mut f) = setup("screenshot over a symlink") else {
        return;
    };
    let temp = TempDir::new();
    let elsewhere = temp.path().join("elsewhere.txt");
    std::fs::write(&elsewhere, "not a screenshot").unwrap();
    let target = temp.path().join("shot.png");
    std::os::unix::fs::symlink(&elsewhere, &target).unwrap();

    capture_to(&mut f, &target).expect("capture");

    assert_eq!(
        std::fs::read_to_string(&elsewhere).unwrap(),
        "not a screenshot"
    );
    assert!(std::fs::symlink_metadata(&target).unwrap().is_file());
    image::open(&target).expect("the target is the PNG");
    assert_eq!(
        entries(temp.path()),
        ["elsewhere.txt", "shot.png"],
        "no temp file left"
    );

    gl::uninstall(&mut f);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_capture_that_cannot_be_written_leaves_the_target_as_it_was() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipping read-only dir: root writes through directory permissions");
        return;
    }
    let _gl = gl::lock();
    let Some(mut f) = setup("screenshot into a read-only dir") else {
        return;
    };
    let temp = TempDir::new();
    let dir = temp.path().join("locked");
    std::fs::create_dir(&dir).unwrap();
    let target = dir.join("shot.png");
    std::fs::write(&target, "the previous shot").unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();

    let result = capture_to(&mut f, &target);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(result.is_err(), "the capture reports it could not write");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "the previous shot"
    );
    assert_eq!(entries(&dir), ["shot.png"], "no temp file left");

    gl::uninstall(&mut f);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_capture_that_cannot_take_the_targets_place_leaves_no_temp_file() {
    let _gl = gl::lock();
    let Some(mut f) = setup("screenshot onto a directory") else {
        return;
    };
    let temp = TempDir::new();
    // The write succeeds; the rename over a directory doesn't.
    let target = temp.path().join("shot.png");
    std::fs::create_dir(&target).unwrap();

    assert!(capture_to(&mut f, &target).is_err());
    assert_eq!(entries(temp.path()), ["shot.png"], "no temp file left");

    gl::uninstall(&mut f);
}

/// Bands of five rows put ten through the stream, the last one short: the file
/// decodes to the picture rendered in one piece.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_capture_streamed_in_bands_decodes_to_the_picture_rendered_whole() {
    let _gl = gl::lock();
    let Some(mut f) = noise_setup("screenshot streamed in bands") else {
        return;
    };
    let temp = TempDir::new();
    let target = temp.path().join("shot.png");

    let whole = render_noise_whole(&mut f);
    let mut png = PngStream::start(&target, Size::from((SIDE, SIDE)), std::io::BufWriter::new)
        .expect("start the file");
    let mut bands = 0;
    render_noise_bands(&mut f, 4096, 5 * ROW, |band| {
        bands += 1;
        png.send(band)
    })
    .expect("render the bands");
    png.finish().expect("finish the file");

    assert_eq!(bands, 10, "test setup: several bands");
    let streamed = image::open(&target)
        .expect("the target is the PNG")
        .to_rgba8();
    assert!(
        streamed == whole,
        "the file holds the picture rendered whole"
    );
    assert_eq!(entries(temp.path()), ["shot.png"], "no temp file left");

    gl::uninstall(&mut f);
}

/// The disk fills once the header is in, with bands still to come: the render
/// stops there with the disk's error, the target keeps the previous shot, and
/// no temp file is left.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_capture_whose_disk_fills_midway_stops_and_leaves_the_target_as_it_was() {
    let _gl = gl::lock();
    let Some(mut f) = noise_setup("screenshot onto a full disk") else {
        return;
    };
    let temp = TempDir::new();
    let target = temp.path().join("shot.png");
    std::fs::write(&target, "the previous shot").unwrap();

    let mut png = PngStream::start(&target, Size::from((SIDE, SIDE)), |file| DiskWithRoom {
        file,
        room: 64,
    })
    .expect("start the file");
    let mut bands = 0;
    let rendered = render_noise_bands(&mut f, 4096, 2 * ROW, |band| {
        bands += 1;
        png.send(band)
    });
    drop(png);

    let full = std::io::Error::from_raw_os_error(libc::ENOSPC).to_string();
    assert!(
        rendered.as_ref().is_err_and(|e| e.contains(&full)),
        "{rendered:?}"
    );
    assert!(
        bands < SIDE / 2,
        "the render stops at the error, not after {bands} of {} bands",
        SIDE / 2
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "the previous shot"
    );
    assert_eq!(entries(temp.path()), ["shot.png"], "no temp file left");

    gl::uninstall(&mut f);
}

/// Under a bound of three and a half rows, a region three tiles wide comes in
/// bands three rows tall: whole rows, none past the bound, and together the
/// picture rendered in one piece.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_capture_too_wide_for_full_tiles_in_a_band_comes_in_shorter_bands_of_the_same_picture() {
    let _gl = gl::lock();
    let Some(mut f) = noise_setup("screenshot under a band bound") else {
        return;
    };
    let bound = 3 * ROW + ROW / 2;

    let whole = render_noise_whole(&mut f);
    let mut bands = Vec::new();
    render_noise_bands(&mut f, 16, bound, |band| {
        bands.push(band);
        Ok(())
    })
    .expect("render the bands");

    let lens: Vec<usize> = bands.iter().map(Vec::len).collect();
    assert!(lens.len() > 1, "test setup: several bands");
    assert!(
        lens.iter().all(|&len| len <= bound && len % ROW == 0),
        "{lens:?}"
    );
    assert!(bands.concat() == whole.into_raw(), "the same picture");

    gl::uninstall(&mut f);
}

/// A stream dropped after its first band, as a render error midway drops it:
/// the drop returns, no temp file is left, and the target is as it was, there
/// or not.
#[test]
fn a_stream_dropped_midway_returns_and_leaves_the_target_as_it_was() {
    for previous in [None, Some("the previous shot")] {
        let temp = TempDir::new();
        let target = temp.path().join("shot.png");
        if let Some(previous) = previous {
            std::fs::write(&target, previous).unwrap();
        }

        let mut png = PngStream::start(&target, Size::from((SIDE, SIDE)), std::io::BufWriter::new)
            .expect("start the file");
        png.send(vec![0; 5 * ROW]).expect("the first band");
        // On a thread of its own, so a drop that never returns fails the test
        // instead of hanging it.
        let (dropped, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(png);
            let _ = dropped.send(());
        });
        assert!(
            done.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the drop returns"
        );

        assert_eq!(std::fs::read_to_string(&target).ok().as_deref(), previous);
        let want: Vec<&str> = previous.map(|_| "shot.png").into_iter().collect();
        assert_eq!(entries(temp.path()), want, "no temp file left");
    }
}
