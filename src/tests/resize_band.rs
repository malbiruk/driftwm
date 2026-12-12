//! The resize band: `RESIZE_BORDER_WIDTH` screen px wide at every zoom,
//! outside a window's frame, and split with a neighbour across a shared gap
//! so it never covers that neighbour's frame.

use driftwm::config::{BTN_LEFT, BindingContext};
use smithay::desktop::Window;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};

use crate::state::StageWindow;

use super::input_backend::{
    FakeDevice, pointer_relative_motion, pointer_to, pointer_to_screen, press, release, touch_down,
    touch_up,
};
use super::{Fixture, config, is_activated, map_window, resizing_edge, window_by_app_id};

fn pt(x: f64, y: f64) -> Point<f64, Logical> {
    Point::from((x, y))
}

/// Hold the active output's view at `camera` and `zoom`.
fn view(f: &mut Fixture, camera: (f64, f64), zoom: f64) {
    f.state().with_output_state(|os| {
        os.camera = Point::from(camera);
        os.camera_target = None;
        os.zoom = zoom;
        os.zoom_target = None;
    });
}

/// A 400x300 client window parked at canvas `pos`.
fn window_at(f: &mut Fixture, app_id: &str, pos: (i32, i32)) -> Window {
    let id = f.add_client();
    map_window(f, id, app_id, (400, 300));
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), pos, false);
    window
}

/// The resize cursor the pointer shows once moved onto canvas `at`, or `None`
/// off every band.
fn band_cursor_at(f: &mut Fixture, at: Point<f64, Logical>) -> Option<CursorIcon> {
    pointer_to(f, &FakeDevice::mouse(), at);
    shown_resize_cursor(f)
}

fn shown_resize_cursor(f: &mut Fixture) -> Option<CursorIcon> {
    match f.state().cursor.cursor_status {
        CursorImageStatus::Named(
            icon @ (CursorIcon::NResize
            | CursorIcon::SResize
            | CursorIcon::WResize
            | CursorIcon::EResize
            | CursorIcon::NwResize
            | CursorIcon::NeResize
            | CursorIcon::SwResize
            | CursorIcon::SeResize),
        ) => Some(icon),
        _ => None,
    }
}

/// A lone window at (500, 400); its right edge is at x = 900.
fn lone_window() -> Fixture {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "w", (500, 400));
    f
}

#[test]
fn zoomed_out_the_band_reaches_eight_screen_px_out() {
    let mut f = lone_window();
    let twelve_out = pt(912.0, 550.0);

    view(&mut f, (0.0, 0.0), 0.5);
    assert_eq!(
        band_cursor_at(&mut f, twelve_out),
        Some(CursorIcon::EResize),
        "12 canvas px is 6 screen px at zoom 0.5"
    );

    view(&mut f, (0.0, 0.0), 1.0);
    assert_eq!(band_cursor_at(&mut f, twelve_out), None, "12 px at zoom 1");
}

#[test]
fn zoomed_in_the_band_shrinks_on_the_canvas() {
    let mut f = lone_window();

    view(&mut f, (700.0, 300.0), 2.0);
    assert_eq!(
        band_cursor_at(&mut f, pt(903.0, 550.0)),
        Some(CursorIcon::EResize),
        "3 canvas px is 6 screen px at zoom 2"
    );
    assert_eq!(
        band_cursor_at(&mut f, pt(906.0, 550.0)),
        None,
        "6 canvas px is 12 screen px at zoom 2"
    );

    view(&mut f, (880.0, 500.0), 8.0);
    assert_eq!(
        band_cursor_at(&mut f, pt(900.5, 550.0)),
        Some(CursorIcon::EResize),
        "half a canvas px is 4 screen px at zoom 8"
    );
    assert_eq!(band_cursor_at(&mut f, pt(902.0, 550.0)), None);
}

/// Two windows a snap gap apart at zoom 0.5, where each band crosses the
/// whole gap: which band shows at `x` on the gap's mid-height, with the left
/// window on top or the right one.
fn gap_band_at(x: f64, left_on_top: bool) -> Option<CursorIcon> {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let left = window_at(&mut f, "left", (0, 0));
    let right = window_at(&mut f, "right", (412, 0));
    f.state()
        .raise_window(if left_on_top { &left } else { &right }, false);
    view(&mut f, (-100.0, -100.0), 0.5);
    band_cursor_at(&mut f, pt(x, 150.0))
}

#[test]
fn in_a_shared_gap_each_window_owns_the_half_nearest_it() {
    for left_on_top in [true, false] {
        assert_eq!(
            gap_band_at(405.0, left_on_top),
            Some(CursorIcon::EResize),
            "nearer the left window: its right edge (left on top: {left_on_top})"
        );
        assert_eq!(
            gap_band_at(407.0, left_on_top),
            Some(CursorIcon::WResize),
            "nearer the right window: its left edge (left on top: {left_on_top})"
        );
    }
}

/// Two windows beside each other with a 4 px gap, the right one on top: its
/// band at zoom 1 reaches 4 px into the left one's frame, at x in [396, 400).
fn band_over_a_neighbour(toml: &str) -> (Fixture, Window, Window) {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    let below = window_at(&mut f, "below", (0, 0));
    let above = window_at(&mut f, "above", (404, 0));
    f.state().raise_window(&above, false);
    view(&mut f, (-100.0, -100.0), 1.0);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&above, serial);
    (f, below, above)
}

#[test]
fn a_band_reaching_over_a_neighbours_frame_leaves_the_point_to_the_neighbour() {
    let (mut f, below, above) = band_over_a_neighbour("");
    let over_below = pt(398.0, 150.0);

    assert_eq!(band_cursor_at(&mut f, over_below), None, "no resize cursor");
    assert_eq!(
        f.state().pointer_context(over_below),
        BindingContext::OnWindow
    );
    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    assert_eq!(resizing_edge(&above), None, "the press resizes nothing");
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    assert!(is_activated(&below), "the click focuses the neighbour");

    let (mut f, below, _above) = band_over_a_neighbour("focus_follows_mouse = true\n");
    pointer_to(&mut f, &FakeDevice::mouse(), over_below);
    assert!(is_activated(&below), "hover focuses the neighbour");
}

#[test]
fn a_window_with_a_neighbour_on_one_side_keeps_its_full_band_on_the_others() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "left", (0, 0));
    window_at(&mut f, "right", (412, 0));
    view(&mut f, (-200.0, -200.0), 0.5);

    assert_eq!(
        band_cursor_at(&mut f, pt(-14.0, 150.0)),
        Some(CursorIcon::WResize)
    );
    assert_eq!(
        band_cursor_at(&mut f, pt(200.0, -14.0)),
        Some(CursorIcon::NResize)
    );
    assert_eq!(
        band_cursor_at(&mut f, pt(200.0, 314.0)),
        Some(CursorIcon::SResize)
    );
}

/// A window stacked on another keeps the z-order answer: its band over the
/// lower window's content is still its own.
#[test]
fn a_band_over_a_window_it_is_stacked_on_still_resizes() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let _below = window_at(&mut f, "below", (0, 0));
    let above = window_at(&mut f, "above", (200, 100));
    f.state().raise_window(&above, false);
    view(&mut f, (-100.0, -100.0), 1.0);

    pointer_to(&mut f, &FakeDevice::mouse(), pt(196.0, 200.0));
    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    assert_eq!(resizing_edge(&above), Some(ResizeEdge::Left));
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);
}

#[test]
fn a_neighbour_with_no_band_takes_only_its_own_frame() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "nailed"
widget = true
"#,
    ));
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "w", (0, 0));
    window_at(&mut f, "nailed", (412, 0));
    view(&mut f, (-100.0, -100.0), 0.5);

    assert_eq!(
        band_cursor_at(&mut f, pt(410.0, 150.0)),
        Some(CursorIcon::EResize),
        "the band crosses the whole gap"
    );
    assert_eq!(
        band_cursor_at(&mut f, pt(414.0, 150.0)),
        None,
        "but not into the neighbour's frame"
    );
}

#[test]
fn a_stand_in_neighbour_owns_the_half_of_the_gap_nearest_it() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "w", (0, 0));
    let sid = f
        .state()
        .insert_suspended_for_test(1, (412, 0), Size::from((400, 300)), "s", "S");
    view(&mut f, (-100.0, -100.0), 0.5);

    let near_window = band_cursor_at(&mut f, pt(405.0, 150.0));
    let near_stand_in = band_cursor_at(&mut f, pt(407.0, 150.0));

    f.state().dismiss_suspended(sid);
    assert_eq!(near_window, Some(CursorIcon::EResize));
    assert_eq!(near_stand_in, Some(CursorIcon::WResize));
}

#[test]
fn windows_whose_frames_touch_have_no_band_on_the_shared_edge() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "left", (0, 0));
    window_at(&mut f, "right", (400, 0));
    view(&mut f, (-200.0, -100.0), 0.5);

    assert_eq!(band_cursor_at(&mut f, pt(398.0, 150.0)), None);
    assert_eq!(band_cursor_at(&mut f, pt(402.0, 150.0)), None);
    assert_eq!(
        band_cursor_at(&mut f, pt(-10.0, 150.0)),
        Some(CursorIcon::WResize),
        "the left window's free edge"
    );
    assert_eq!(
        band_cursor_at(&mut f, pt(810.0, 150.0)),
        Some(CursorIcon::EResize),
        "the right window's free edge"
    );
}

#[test]
fn on_two_outputs_at_different_zooms_the_band_is_eight_screen_px_on_each() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let second = f.add_output(2, (1920, 1080));
    window_at(&mut f, "first", (500, 400));
    window_at(&mut f, "second", (3100, 100));
    view(&mut f, (0.0, 0.0), 0.5);
    {
        let mut os = crate::state::output_state(&second);
        os.camera = Point::from((3000.0, 0.0));
        os.camera_target = None;
        os.zoom = 2.0;
        os.zoom_target = None;
    }

    assert_eq!(
        band_cursor_at(&mut f, pt(912.0, 550.0)),
        Some(CursorIcon::EResize),
        "12 canvas px at zoom 0.5"
    );

    pointer_relative_motion(&mut f, &FakeDevice::mouse(), pt(1700.0, 0.0));
    assert_eq!(
        f.state().active_output(),
        Some(second),
        "setup: the pointer crossed"
    );
    assert_eq!(
        band_cursor_at(&mut f, pt(3503.0, 250.0)),
        Some(CursorIcon::EResize),
        "3 canvas px at zoom 2"
    );
    assert_eq!(
        band_cursor_at(&mut f, pt(3506.0, 250.0)),
        None,
        "6 canvas px at zoom 2"
    );
}

/// A pin lives in screen space, so its band is 8 screen px whatever the zoom.
#[test]
fn a_pinned_windows_band_ignores_the_zoom() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "pin"
pinned_to_screen = true
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    view(&mut f, (0.0, 0.0), 0.5);
    let site = f.state().stage.pin_of(&pin).expect("pinned").screen_pos;
    let right = f64::from(site.x) + 400.0;
    let y = f64::from(site.y) + 150.0;

    pointer_to_screen(&mut f, &FakeDevice::mouse(), pt(right + 6.0, y));
    assert_eq!(shown_resize_cursor(&mut f), Some(CursorIcon::EResize));
    pointer_to_screen(&mut f, &FakeDevice::mouse(), pt(right + 12.0, y));
    assert_eq!(shown_resize_cursor(&mut f), None);
}

#[test]
fn a_tap_where_a_band_reaches_over_a_neighbour_focuses_the_neighbour() {
    let (mut f, below, above) = band_over_a_neighbour("");

    touch_down(&mut f, pt(398.0, 150.0), 0);
    touch_up(&mut f, 0);

    assert!(is_activated(&below));
    assert!(!is_activated(&above));
}

#[test]
fn with_pick_mode_off_the_band_stays_outside_however_far_out() {
    let mut f = Fixture::with_config(config("[zoom]\ninteract_min = 0.0\n"));
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "w", (500, 400));
    view(&mut f, (0.0, 0.0), 0.2);

    assert_eq!(
        band_cursor_at(&mut f, pt(920.0, 550.0)),
        Some(CursorIcon::EResize),
        "20 canvas px is 4 screen px at zoom 0.2"
    );
    assert_eq!(band_cursor_at(&mut f, pt(880.0, 550.0)), None);
}

/// A zoom moves the band under a cursor that never moved, and the pull that
/// follows the zoom must show it.
#[test]
fn the_cursor_follows_the_band_when_a_zoom_moves_it_under_a_resting_pointer() {
    let mut f = lone_window();
    view(&mut f, (0.0, 0.0), 1.0);
    let twelve_out = pt(912.0, 550.0);
    assert_eq!(band_cursor_at(&mut f, twelve_out), None, "setup");

    view(&mut f, (0.0, 0.0), 0.5);
    f.state().refresh_pointer_focus();

    assert_eq!(shown_resize_cursor(&mut f), Some(CursorIcon::EResize));
}
