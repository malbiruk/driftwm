//! The `[zoom]` range: `max` lets the view magnify, `min` replaces the dynamic
//! floor, and every limit the view is held to (wheel, `msg zoom`, zoom-to-fit,
//! restore, the fullscreen and fill returns) follows them.

use std::collections::HashMap;

use smithay::backend::input::AxisSource;
use smithay::utils::{Point, SERIAL_COUNTER};

use driftwm::canvas::{MIN_ZOOM_FLOOR, viewport_center};
use driftwm::config::Action;

use super::input_backend::{FakeDevice, axis_at, pointer_to};
use super::{
    Fixture, adopt_last_configure, config, map_window, park_view, settle, window_by_app_id,
};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response};
use crate::state::{CameraSeed, StageWindow, output_state};

fn map_at(f: &mut Fixture, app_id: &str, size: (u16, u16), at: (i32, i32)) {
    let id = f.add_client();
    map_window(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state().map_window(StageWindow::Client(window), at, false);
}

/// Wheel notches over bare canvas with no pause worth the name, upward
/// (`up`: zoom in) or downward.
fn wheel_run(f: &mut Fixture, up: bool, notches: u32) {
    let mouse = FakeDevice::mouse();
    pointer_to(f, &mouse, Point::from((1000.0, 700.0)));
    let sign = if up { -1.0 } else { 1.0 };
    for n in 0..notches {
        axis_at(
            f,
            &mouse,
            AxisSource::Wheel,
            (None, Some(15.0 * sign)),
            Some(120.0 * sign),
            1000 + n * 4,
        );
    }
}

/// Two 400 x 300 windows 1800 px apart: the dynamic floor is 0.4.
fn floor_scene(toml: &str) -> Fixture {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    map_at(&mut f, "left", (400, 300), (0, 0));
    map_at(&mut f, "right", (400, 300), (1800, 0));
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    f
}

#[test]
fn a_wheel_run_in_ends_at_the_configured_max() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 4\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);

    wheel_run(&mut f, true, 60);

    assert_eq!(f.state().zoom_target(), Some(4.0));
}

#[test]
fn without_a_max_the_wheel_cannot_zoom_in_past_native() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);

    wheel_run(&mut f, true, 10);

    assert_eq!(f.state().zoom_target(), None, "nothing to zoom into");
}

#[test]
fn msg_zoom_replies_with_the_clamped_target() {
    for (toml, want) in [("[zoom]\nmax = 4\n", 4.0), ("", 1.0)] {
        let mut f = Fixture::with_config(config(toml));
        f.add_output(1, (1920, 1080));
        f.skip_baseline_check();

        let reply = dispatch(Request::Zoom(Some(10.0)), f.state());

        assert_eq!(reply, Ok(Response::Zoom(want)), "config {toml:?}");
    }
}

#[test]
fn a_fixed_min_replaces_the_dynamic_floor() {
    let mut f = floor_scene("");
    let dynamic = f.state().min_zoom();
    assert!(
        (0.3..0.5).contains(&dynamic),
        "precondition: the layout's own floor is about 0.4, got {dynamic}"
    );
    wheel_run(&mut f, false, 400);
    assert_eq!(f.state().zoom_target(), Some(dynamic));

    let mut f = floor_scene("[zoom]\nmin = 0.25\n");
    wheel_run(&mut f, false, 400);
    assert_eq!(f.state().zoom_target(), Some(0.25));
}

#[test]
fn a_min_of_zero_zooms_out_to_the_hard_floor() {
    let mut f = floor_scene("[zoom]\nmin = 0\n");

    wheel_run(&mut f, false, 400);

    assert_eq!(f.state().zoom_target(), Some(MIN_ZOOM_FLOOR));
}

#[test]
fn zoom_to_fit_never_magnifies_even_when_max_allows_it() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 4\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    map_at(&mut f, "small", (200, 200), (0, 0));
    settle(&mut f);

    f.state().execute_action(&Action::ZoomToFit);
    settle(&mut f);

    assert_eq!(f.state().zoom(), 1.0);
}

/// Windows spread so that showing both takes zoom 0.3.
fn spread_fit(toml: &str) -> (f64, Point<f64, smithay::utils::Logical>) {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    map_at(&mut f, "left", (400, 300), (0, 0));
    map_at(&mut f, "right", (400, 300), (5467, 0));
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);

    f.state().execute_action(&Action::ZoomToFit);
    settle(&mut f);

    (f.state().zoom(), f.state().viewport_center_canvas())
}

#[test]
fn zoom_to_fit_stops_at_a_fixed_min_with_the_windows_centred() {
    let (zoom, _) = spread_fit("");
    assert!(
        (zoom - 0.3).abs() < 0.01,
        "precondition: without a floor the fit is about 0.3, got {zoom}"
    );

    let (zoom, centre) = spread_fit("[zoom]\nmin = 0.5\n");

    assert!((zoom - 0.5).abs() < 1e-9, "the floor wins, got {zoom}");
    assert!(
        (centre.x - 2933.5).abs() < 1.0 && (centre.y - 150.0).abs() < 1.0,
        "the windows' box stays centred, got {centre:?}"
    );
}

fn restored(toml: &str, seed: CameraSeed, zoom: f64) -> (f64, (f64, f64)) {
    let mut f = Fixture::with_config(config(toml));
    let saved = HashMap::from([("HEADLESS-1".to_string(), (seed, zoom))]);
    let (output, _global) =
        super::headless::add_output_with_saved(f.state(), 1, (1920, 1080), &saved);
    let os = output_state(&output);
    (
        os.zoom,
        viewport_center(os.camera, os.zoom, (1920, 1080).into()),
    )
}

/// The same view as a runtime-file seed (centre, Y-up) and a session-file seed
/// (top-left camera, Y-down), both centred on (500, -300) at zoom 3.
fn seeds_centred_on_500_300_at_3() -> [CameraSeed; 2] {
    let (x, y) = (500.0, -300.0);
    [
        CameraSeed::Center { x, y },
        CameraSeed::Camera(Point::from((x - 960.0 / 3.0, -y - 540.0 / 3.0))),
    ]
}

fn assert_centre(got: (f64, f64), want: (f64, f64), why: &str) {
    assert!(
        (got.0 - want.0).abs() < 1e-6 && (got.1 - want.1).abs() < 1e-6,
        "{why}: centre {got:?}, wanted {want:?}"
    );
}

#[test]
fn a_saved_zoom_inside_max_comes_back_as_saved() {
    for seed in seeds_centred_on_500_300_at_3() {
        let (zoom, centre) = restored("[zoom]\nmax = 4\n", seed, 3.0);

        assert_eq!(zoom, 3.0);
        assert_centre(centre, (500.0, -300.0), "kept");
    }
}

#[test]
fn a_saved_zoom_above_max_is_clamped_on_the_saved_centre() {
    for seed in seeds_centred_on_500_300_at_3() {
        let (zoom, centre) = restored("", seed, 3.0);

        assert_eq!(zoom, 1.0);
        assert_centre(centre, (500.0, -300.0), "clamped, not discarded");
    }
}

#[test]
fn a_saved_zoom_below_a_fixed_min_is_raised_on_the_saved_centre() {
    let (x, y) = (500.0, -300.0);
    for seed in [
        CameraSeed::Center { x, y },
        CameraSeed::Camera(Point::from((x - 960.0 / 0.2, -y - 540.0 / 0.2))),
    ] {
        let (zoom, centre) = restored("[zoom]\nmin = 0.5\n", seed, 0.2);

        assert_eq!(zoom, 0.5);
        assert_centre(centre, (x, y), "raised");
    }
}

#[test]
fn a_saved_zoom_no_config_allows_is_rejected() {
    let seed = CameraSeed::Center {
        x: 500.0,
        y: -300.0,
    };

    let (zoom, centre) = restored("[zoom]\nmax = 8\n", seed, 100.0);

    assert_eq!(zoom, 1.0, "the output keeps its default view");
    assert_centre(centre, (0.0, 0.0), "default centre");
}

#[test]
fn fullscreen_entered_while_magnified_returns_to_that_zoom() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 4\n"));
    let output = f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    map_at(&mut f, "term", (400, 300), (0, 0));
    let window = window_by_app_id(&mut f, "term").unwrap();
    park_view(&mut f, Point::from((0.0, 0.0)), 3.0);

    f.state().enter_fullscreen(&window, Some(output));
    settle(&mut f);
    f.state().exit_fullscreen();
    settle(&mut f);

    assert!(
        (f.state().zoom() - 3.0).abs() < 1e-9,
        "got {}",
        f.state().zoom()
    );
}

#[test]
fn a_wheel_run_in_ends_at_the_top_of_the_range() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 8\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);

    wheel_run(&mut f, true, 300);

    assert_eq!(
        f.state().zoom_target(),
        Some(driftwm::canvas::ZOOM_MAX_LIMIT)
    );
}

#[test]
fn msg_zoom_replies_with_the_top_of_the_range() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 8\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();

    let reply = dispatch(Request::Zoom(Some(1000.0)), f.state());

    assert_eq!(reply, Ok(Response::Zoom(driftwm::canvas::ZOOM_MAX_LIMIT)));
}

#[test]
fn zoom_to_fit_stays_at_native_when_min_is_native() {
    let (zoom, _) = spread_fit("[zoom]\nmin = 1\n");

    assert_eq!(zoom, 1.0);
}

/// The fit lands on the floor, above the zoom that shows both windows; the
/// toggle back must still return to the view it left.
#[test]
fn the_fit_toggle_returns_from_a_fixed_min_above_the_fit_level() {
    let mut f = Fixture::with_config(config("[zoom]\nmin = 0.5\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    map_at(&mut f, "left", (400, 300), (0, 0));
    map_at(&mut f, "right", (400, 300), (5467, 0));
    park_view(&mut f, Point::from((120.0, 80.0)), 1.0);

    f.state().execute_action(&Action::ZoomToFit);
    settle(&mut f);
    assert_eq!(
        f.state().zoom(),
        0.5,
        "precondition: the fit stopped at min"
    );
    f.state().execute_action(&Action::ZoomToFit);
    settle(&mut f);

    assert_eq!(f.state().zoom(), 1.0);
    let camera = f.state().camera();
    assert!(
        (camera.x - 120.0).abs() < 1e-6 && (camera.y - 80.0).abs() < 1e-6,
        "got {camera:?}"
    );
}

/// The toggle back is a saved view, not a gesture: from a fit below 1 it goes
/// past 1 to the magnified zoom it left, in one go.
#[test]
fn the_fit_toggle_returns_to_a_magnified_view_in_one_go() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 4\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    map_at(&mut f, "left", (400, 300), (0, 0));
    map_at(&mut f, "right", (400, 300), (5467, 0));
    park_view(&mut f, Point::from((120.0, 80.0)), 3.0);

    f.state().execute_action(&Action::ZoomToFit);
    settle(&mut f);
    assert!(f.state().zoom() < 1.0, "precondition: the fit is below 1");
    f.state().execute_action(&Action::ZoomToFit);
    settle(&mut f);

    assert_eq!(f.state().zoom(), 3.0);
}

#[test]
fn zoom_reset_from_a_magnified_view_lands_on_native_with_the_centre_kept() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 4\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_view(&mut f, Point::from((300.0, -200.0)), 3.0);
    let centre = f.state().viewport_center_canvas();

    f.state().execute_action(&Action::ZoomReset);
    settle(&mut f);

    assert_eq!(f.state().zoom(), 1.0);
    let after = f.state().viewport_center_canvas();
    assert!(
        (after.x - centre.x).abs() < 1e-6 && (after.y - centre.y).abs() < 1e-6,
        "centre {after:?}, wanted {centre:?}"
    );
}

#[test]
fn a_window_mapped_into_a_magnified_view_resets_it_to_native() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 4\nreset_on_new_window = true\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_view(&mut f, Point::from((0.0, 0.0)), 3.0);
    let id = f.add_client();

    map_window(&mut f, id, "a", (400, 300));
    settle(&mut f);

    assert_eq!(f.state().zoom(), 1.0);
}

/// "Centre window" on a filled window replays the view the fill ran in, which
/// at a magnified zoom needs the restore to accept a zoom above native.
#[test]
fn centre_window_on_a_window_filled_while_magnified_restores_the_magnified_view() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 4\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (200, 150));
    let window = window_by_app_id(&mut f, "a").unwrap();
    park_view(&mut f, Point::from((700.0, 250.0)), 3.0);
    f.state()
        .map_window(StageWindow::Client(window.clone()), (800, 300), false);
    park_view(&mut f, Point::from((700.0, 250.0)), 3.0);

    f.state().toggle_fill_window(&window);
    assert!(
        f.state().stage.is_fill(&window),
        "precondition: the fill ran"
    );
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    let (fill_camera, fill_zoom) = (f.state().camera(), f.state().zoom());
    assert_eq!(fill_zoom, 3.0, "precondition: the fill keeps the zoom");

    park_view(&mut f, Point::from((4000.0, -3000.0)), 1.0);
    f.state()
        .raise_and_focus(&window, SERIAL_COUNTER.next_serial());
    f.state().execute_action(&Action::CenterWindow);
    settle(&mut f);

    assert_eq!(f.state().zoom(), 3.0);
    let camera = f.state().camera();
    assert!(
        (camera.x - fill_camera.x).abs() < 1e-6 && (camera.y - fill_camera.y).abs() < 1e-6,
        "got {camera:?}, the fill view was {fill_camera:?}"
    );
}
