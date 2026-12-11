//! `[navigation] home`: the canvas point home-toggle goes to and a new
//! output's view starts centred on.

use std::collections::HashMap;

use smithay::utils::{Logical, Point, SERIAL_COUNTER};

use driftwm::config::{Action, Config};

use super::{
    Fixture, PositionOfI32, adopt_last_configure, config, map_top_panel, map_window, park_view,
    settle, tick_until_settled, window_by_app_id,
};
use crate::state::{CameraSeed, output_state};

/// Written Y-up; (3000, 2000) on the internal canvas.
const HOME: &str = "[navigation]\nhome = [3000, -2000]\n";

fn home() -> Point<f64, Logical> {
    Point::from((3000.0, 2000.0))
}

/// A view that shows neither home nor the origin.
fn away() -> Point<f64, Logical> {
    Point::from((-5000.0, 7000.0))
}

fn fixture(toml: &str) -> Fixture {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    f
}

fn toggle(f: &mut Fixture) {
    f.state().execute_action(&Action::HomeToggle);
}

/// The usable centre's canvas point and the zoom once the view lands.
fn landed(f: &mut Fixture) -> (Point<f64, Logical>, f64) {
    settle(f);
    (f.state().viewport_center_canvas(), f.state().zoom())
}

fn assert_near(got: Point<f64, Logical>, want: Point<f64, Logical>, why: &str) {
    assert!(
        (got.x - want.x).abs() < 1e-6 && (got.y - want.y).abs() < 1e-6,
        "{why}: {got:?}, wanted {want:?}"
    );
}

#[test]
fn by_default_home_is_the_origin() {
    let mut f = fixture("");
    assert_eq!(f.state().camera(), Point::from((-960.0, -540.0)));

    park_view(&mut f, away(), 1.0);
    toggle(&mut f);

    assert_near(landed(&mut f).0, Point::from((0.0, 0.0)), "home");
}

#[test]
fn a_new_output_starts_centred_on_home() {
    let mut f = fixture(HOME);
    let second = f.add_output(2, (1280, 720));

    assert_eq!(f.state().camera(), Point::from((2040.0, 1460.0)));
    assert_eq!(output_state(&second).camera, Point::from((2360.0, 1640.0)));
}

/// The canvas reaches x ±2000 and y ±1500, so home lies past its
/// bottom-right corner. The config says so once and loads.
fn home_outside_the_canvas() -> Config {
    let toml = format!("{HOME}[canvas]\nsize = [4000, 3000]\n");
    let (config, warnings) = Config::from_toml_collect(&toml).unwrap();
    assert!(
        warnings.len() == 1 && warnings[0].contains("home"),
        "got {warnings:?}"
    );
    config
}

#[test]
fn a_new_output_starts_centred_on_the_canvas_point_nearest_a_home_outside_it() {
    let mut f = Fixture::with_config(home_outside_the_canvas());
    f.add_output(1, (1920, 1080));
    let second = f.add_output(2, (1280, 720));

    assert_eq!(f.state().camera(), Point::from((1040.0, 960.0)));
    assert_eq!(output_state(&second).camera, Point::from((1360.0, 1140.0)));
}

#[test]
fn a_new_output_starts_centred_on_a_home_inside_the_canvas() {
    let mut f = fixture(&format!("{HOME}[canvas]\nsize = [8000, 6000]\n"));

    assert_eq!(f.state().camera(), Point::from((2040.0, 1460.0)));
}

#[test]
fn home_toggle_goes_to_a_home_outside_the_canvas() {
    let mut f = Fixture::with_config(home_outside_the_canvas());
    f.add_output(1, (1920, 1080));
    park_view(&mut f, away(), 1.0);

    toggle(&mut f);

    assert_near(landed(&mut f).0, home(), "home");
}

#[test]
fn an_output_with_a_saved_view_starts_on_it() {
    let mut f = Fixture::with_config(config(HOME));
    let saved = HashMap::from([(
        "HEADLESS-1".to_string(),
        (CameraSeed::Camera(Point::from((-500.0, 700.0))), 1.0),
    )]);
    let (output, _global) =
        super::headless::add_output_with_saved(f.state(), 1, (1920, 1080), &saved);

    assert_eq!(output_state(&output).camera, Point::from((-500.0, 700.0)));
}

#[test]
fn home_toggle_goes_home_and_back() {
    let mut f = fixture(HOME);
    park_view(&mut f, away(), 1.0);

    toggle(&mut f);
    let (centre, zoom) = landed(&mut f);
    assert_near(centre, home(), "there");
    assert_eq!(zoom, 1.0);

    toggle(&mut f);
    settle(&mut f);
    assert_near(f.state().camera(), away(), "back");
}

#[test]
fn a_home_toggle_from_a_zoomed_view_lands_on_home() {
    let mut f = fixture(HOME);
    park_view(&mut f, away(), 0.5);

    toggle(&mut f);

    let (centre, zoom) = landed(&mut f);
    assert_near(centre, home(), "centre");
    assert_eq!(zoom, 1.0);
}

#[test]
fn a_view_showing_the_origin_but_not_home_is_not_at_home() {
    let mut f = fixture(HOME);
    park_view(&mut f, Point::from((-960.0, -540.0)), 1.0);

    toggle(&mut f);

    assert_near(landed(&mut f).0, home(), "the toggle went home");
}

#[test]
fn a_view_showing_home_but_not_the_origin_is_at_home() {
    let mut f = fixture(HOME);
    park_view(&mut f, away(), 1.0);
    toggle(&mut f);
    settle(&mut f);
    park_view(&mut f, home() - Point::from((100.0, 100.0)), 1.0);

    toggle(&mut f);
    settle(&mut f);

    assert_near(f.state().camera(), away(), "the toggle came back");
}

#[test]
fn with_a_bar_home_lands_at_the_centre_of_the_usable_area() {
    let mut f = fixture(HOME);
    let id = f.add_client();
    map_top_panel(&mut f, id, 40);
    park_view(&mut f, away(), 1.0);

    toggle(&mut f);

    let (centre, _) = landed(&mut f);
    assert_near(centre, home(), "usable centre");
    assert_near(
        f.state().camera(),
        Point::from((3000.0 - 960.0, 2000.0 - 560.0)),
        "the camera clears the bar",
    );
}

#[test]
fn home_toggle_out_of_fullscreen_snaps_home_and_puts_the_pointer_there() {
    let mut f = fixture(HOME);
    let output = f.state().active_output().unwrap();
    let id = f.add_client();
    let surface = map_window(&mut f, id, "fs", (800, 600));
    let window = window_by_app_id(&mut f, "fs").unwrap();
    park_view(&mut f, away(), 1.0);
    f.state().update_output_from_camera();
    f.state().enter_fullscreen(&window, Some(output));
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    tick_until_settled(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&window, serial);

    toggle(&mut f);

    assert!(!f.state().stage.is_fullscreen(&window));
    assert_eq!(f.state().camera(), Point::from((2040.0, 1460.0)));
    assert_eq!(f.state().zoom(), 1.0);
    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        home()
    );
}

#[test]
fn a_reload_changing_home_moves_no_camera_and_the_next_toggle_goes_to_the_new_one() {
    let mut f = fixture(HOME);
    let start = f.state().camera();

    f.state()
        .reload_config_from_contents("[navigation]\nhome = [-4000, 1000]\n");

    assert_eq!(f.state().camera(), start);
    assert_eq!(f.state().camera_target(), None);
    assert_eq!(f.state().zoom_target(), None);

    toggle(&mut f);
    assert_near(
        landed(&mut f).0,
        Point::from((-4000.0, -1000.0)),
        "new home",
    );

    // Reload queues a headless-output mode intent the fixture never drains.
    f.state().pending_mode_changes.clear();
}

/// With no output there is no view to place against: the window waits for
/// its first buffer on home and is placed there.
#[test]
fn a_window_opened_with_no_output_lands_on_home() {
    let mut f = Fixture::with_config(config(HOME));
    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("w");
    window.commit();
    f.roundtrip(id);
    let staged = window_by_app_id(&mut f, "w").unwrap();
    assert_eq!(
        f.state().stage.position_of_i32(&staged),
        Some(Point::from((3000, 2000))),
        "parked before its first buffer"
    );

    let window = f.client(id).window(&surface);
    window.set_size(400, 300);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    assert_eq!(
        f.state().stage.position_of_i32(&staged),
        Some(Point::from((3000, 2000))),
        "placed"
    );
}
