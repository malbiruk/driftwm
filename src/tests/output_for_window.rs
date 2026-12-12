//! With several displays showing the same canvas area, the display a window
//! "is on" is the pointer's, not whichever registered first: actions that work
//! from that display (resize-to-snap, send-to-output, activation) follow the
//! pointer. A pinned window keeps its pin's display and a fullscreen one the
//! display it is fullscreen on.

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::utils::{Point, SERIAL_COUNTER};

use driftwm::config::{Action, Direction};

use crate::state::{StageWindow, output_state};

use super::{
    Fixture, TICK, adopt_last_configure, config, last_configured, map_window, settle,
    window_by_app_id, window_position,
};

/// `HEADLESS-1` 1920x1080 and `HEADLESS-2` 1280x720 to its right, both parked
/// at the canvas origin at zoom 1, so both views show the same canvas area.
fn two_overlapping_outputs() -> (Fixture, Output, Output) {
    let mut f = Fixture::with_config(config(
        r#"
        [snap]
        outer_gap = 10.0

        [decorations]
        border_width = 4
        "#,
    ));
    let first = f.add_output(1, (1920, 1080));
    let second = f.add_output(2, (1280, 720));
    f.skip_baseline_check();
    park_both(&first, &second);
    (f, first, second)
}

fn park_both(first: &Output, second: &Output) {
    for output in [first, second] {
        let mut os = output_state(output);
        os.camera = Point::from((0.0, 0.0));
        os.camera_target = None;
        os.zoom = 1.0;
        os.zoom_target = None;
        os.zoom_animation_anchor = None;
    }
}

fn pointer_on(f: &mut Fixture, output: &Output) {
    f.state().focused_output = Some(output.clone());
}

fn focused_window_at(
    f: &mut Fixture,
    id: super::client::ClientId,
    app_id: &str,
    loc: (i32, i32),
    size: (u16, u16),
) -> (Window, wayland_client::protocol::wl_surface::WlSurface) {
    let surface = map_window(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), loc, true);
    f.state()
        .raise_and_focus(&window, SERIAL_COUNTER.next_serial());
    (window, surface)
}

fn lookup(f: &mut Fixture, window: &Window) -> Option<String> {
    f.state().output_for_window(window).map(|o| o.name())
}

fn resize_to_snap_right_width(pointer_on_second: bool) -> i32 {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (_window, surface) = focused_window_at(&mut f, id, "a", (100, 100), (400, 300));
    park_both(&first, &second);
    pointer_on(&mut f, if pointer_on_second { &second } else { &first });

    f.state()
        .execute_action(&Action::ResizeToSnap(Direction::Right));

    last_configured(&mut f, id, &surface).0
}

#[test]
fn resize_to_snap_stops_at_the_pointer_displays_edge() {
    assert_eq!(resize_to_snap_right_width(true), 1280 - 10 - 100);
}

#[test]
fn resize_to_snap_stops_at_the_first_displays_edge_when_the_pointer_is_on_it() {
    assert_eq!(resize_to_snap_right_width(false), 1920 - 10 - 100);
}

/// A window both displays show, sent in `dir` from the display the pointer is
/// on; where it ends up, or `None` when it stayed.
fn sent(pointer_on_second: bool, dir: Direction) -> Option<Point<i32, smithay::utils::Logical>> {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (window, _surface) = focused_window_at(&mut f, id, "a", (300, 200), (400, 300));
    park_both(&first, &second);
    pointer_on(&mut f, if pointer_on_second { &second } else { &first });
    let before = window_position(&mut f, &window);

    f.state().execute_action(&Action::SendToOutput(dir));

    let after = window_position(&mut f, &window);
    (after != before).then_some(after)
}

/// The second display sits to the right of the first, so from the second one
/// the way to the first is left.
#[test]
fn send_to_output_works_out_its_direction_from_the_pointer_display() {
    assert!(sent(true, Direction::Left).is_some());
    assert!(
        sent(true, Direction::Right).is_none(),
        "nothing lies right of the second display"
    );
}

#[test]
fn send_to_output_from_the_first_display_when_the_pointer_is_on_it() {
    assert!(sent(false, Direction::Right).is_some());
    assert!(
        sent(false, Direction::Left).is_none(),
        "nothing lies left of the first display"
    );
}

/// A window the second display shows clipped at its right edge and the first
/// shows whole; returns whether each display's camera went on a flight to it
/// after an activation request.
fn activated_pans(pointer_on_second: bool) -> (bool, bool) {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (window, _surface) = focused_window_at(&mut f, id, "a", (800, 300), (600, 300));
    park_both(&first, &second);
    pointer_on(&mut f, if pointer_on_second { &second } else { &first });

    f.state().activate_window_output_local(&window);
    settle(&mut f);
    f.state().tick_viewports(TICK);

    let moved = |o: &Output| output_state(o).camera != Point::from((0.0, 0.0));
    (moved(&first), moved(&second))
}

#[test]
fn activation_pans_the_pointer_displays_camera() {
    assert_eq!(activated_pans(true), (false, true));
}

#[test]
fn activation_leaves_the_second_display_alone_when_the_pointer_is_on_the_first() {
    assert_eq!(activated_pans(false), (false, false));
}

#[test]
fn a_fullscreen_window_resolves_to_its_display_whatever_the_pointer_shows() {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (a, a_surface) = focused_window_at(&mut f, id, "a", (300, 200), (400, 300));
    f.state().enter_fullscreen(&a, Some(first.clone()));
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &a_surface);
    f.double_roundtrip(id);
    park_both(&first, &second);
    pointer_on(&mut f, &second);
    let centre = {
        let loc = f.state().stage.position_of(&a).unwrap();
        let size = a.geometry().size;
        Point::from((loc.x() + size.w as f64 / 2.0, loc.y() + size.h as f64 / 2.0))
    };
    assert!(
        f.state().output_shows_canvas_point(&first, centre)
            && f.state().output_shows_canvas_point(&second, centre),
        "precondition: both views contain the fullscreen window's centre"
    );

    assert_eq!(lookup(&mut f, &a).as_deref(), Some("HEADLESS-1"));
}

#[test]
fn activating_a_fullscreen_window_leaves_the_pointer_displays_own_fullscreen_alone() {
    let (mut f, first, second) = two_overlapping_outputs();
    let id_a = f.add_client();
    let (a, a_surface) = focused_window_at(&mut f, id_a, "a", (300, 200), (400, 300));
    f.state().enter_fullscreen(&a, Some(first.clone()));
    f.double_roundtrip(id_a);
    adopt_last_configure(&mut f, id_a, &a_surface);
    let id_b = f.add_client();
    let (b, b_surface) = focused_window_at(&mut f, id_b, "b", (300, 200), (400, 300));
    f.state().enter_fullscreen(&b, Some(second.clone()));
    f.double_roundtrip(id_b);
    adopt_last_configure(&mut f, id_b, &b_surface);
    park_both(&first, &second);
    pointer_on(&mut f, &second);

    f.state().activate_window_output_local(&a);

    assert_eq!(f.state().fullscreen_window_on(&second), Some(b));
    assert_eq!(f.state().fullscreen_window_on(&first), Some(a));
}

#[test]
fn a_pinned_window_resolves_to_its_pins_display_with_the_pointer_on_the_other() {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (window, _surface) = focused_window_at(&mut f, id, "a", (300, 200), (400, 300));
    pointer_on(&mut f, &first);
    f.state().execute_action(&Action::TogglePinToScreen);
    assert!(f.state().stage.is_pinned(&window), "precondition");
    pointer_on(&mut f, &second);

    assert_eq!(lookup(&mut f, &window).as_deref(), Some("HEADLESS-1"));
}

#[test]
fn a_window_the_pointer_display_does_not_show_resolves_to_the_display_that_does() {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (window, _surface) = focused_window_at(&mut f, id, "a", (300, 200), (400, 300));
    park_both(&first, &second);
    output_state(&second).camera = Point::from((50_000.0, 50_000.0));
    pointer_on(&mut f, &second);

    assert_eq!(lookup(&mut f, &window).as_deref(), Some("HEADLESS-1"));
}

#[test]
fn a_window_both_displays_show_resolves_to_the_pointer_display() {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (window, _surface) = focused_window_at(&mut f, id, "a", (300, 200), (400, 300));
    park_both(&first, &second);

    pointer_on(&mut f, &second);
    assert_eq!(lookup(&mut f, &window).as_deref(), Some("HEADLESS-2"));
    pointer_on(&mut f, &first);
    assert_eq!(lookup(&mut f, &window).as_deref(), Some("HEADLESS-1"));
}

fn fullscreen_on(
    f: &mut Fixture,
    output: &Output,
    app_id: &str,
) -> (Window, wayland_client::protocol::wl_surface::WlSurface) {
    let id = f.add_client();
    let (window, surface) = focused_window_at(f, id, app_id, (300, 200), (400, 300));
    f.state().enter_fullscreen(&window, Some(output.clone()));
    f.double_roundtrip(id);
    adopt_last_configure(f, id, &surface);
    f.double_roundtrip(id);
    (window, surface)
}

#[test]
fn a_window_in_plain_view_on_another_display_is_not_the_covered_pointer_displays() {
    let (mut f, first, second) = two_overlapping_outputs();
    let (cover, _cover_surface) = fullscreen_on(&mut f, &first, "cover");
    let id = f.add_client();
    let (w, _surface) = focused_window_at(&mut f, id, "w", (300, 200), (400, 300));
    park_both(&first, &second);
    pointer_on(&mut f, &first);
    let centre = Point::from((500.0, 350.0));
    assert!(
        f.state().output_shows_canvas_point(&first, centre)
            && f.state().output_shows_canvas_point(&second, centre),
        "precondition: both views contain the window's centre"
    );

    assert_eq!(lookup(&mut f, &w).as_deref(), Some("HEADLESS-2"));

    f.state().activate_window_output_local(&w);
    assert_eq!(f.state().fullscreen_window_on(&first), Some(cover));
    assert_eq!(f.state().focused_window(), Some(w));
}

#[test]
fn a_window_in_view_on_a_display_the_pointer_is_not_on_skips_the_covered_display_before_it() {
    let (mut f, first, second) = two_overlapping_outputs();
    let third = f.add_output(3, (1280, 720));
    let (_cover, _cover_surface) = fullscreen_on(&mut f, &first, "cover");
    let id = f.add_client();
    let (w, _surface) = focused_window_at(&mut f, id, "w", (300, 200), (400, 300));
    park_both(&first, &second);
    output_state(&third).camera = Point::from((50_000.0, 50_000.0));
    pointer_on(&mut f, &third);

    assert_eq!(lookup(&mut f, &w).as_deref(), Some("HEADLESS-2"));
}

#[test]
fn a_window_only_a_covered_display_shows_resolves_to_it() {
    let (mut f, first, second) = two_overlapping_outputs();
    let (_cover, _cover_surface) = fullscreen_on(&mut f, &first, "cover");
    let id = f.add_client();
    let (w, _surface) = focused_window_at(&mut f, id, "w", (300, 200), (400, 300));
    park_both(&first, &second);
    output_state(&second).camera = Point::from((50_000.0, 50_000.0));
    pointer_on(&mut f, &second);

    assert_eq!(lookup(&mut f, &w).as_deref(), Some("HEADLESS-1"));
}

#[test]
fn a_fullscreen_window_on_the_second_display_resolves_to_it_with_the_pointer_on_the_first() {
    let (mut f, first, second) = two_overlapping_outputs();
    let (a, _surface) = fullscreen_on(&mut f, &second, "a");
    park_both(&first, &second);
    pointer_on(&mut f, &first);
    let centre = {
        let loc = f.state().stage.position_of(&a).unwrap();
        let size = a.geometry().size;
        Point::from((loc.x() + size.w as f64 / 2.0, loc.y() + size.h as f64 / 2.0))
    };
    assert!(
        f.state().output_shows_canvas_point(&first, centre)
            && f.state().output_shows_canvas_point(&second, centre),
        "precondition: both views contain the fullscreen window's centre"
    );

    assert_eq!(lookup(&mut f, &a).as_deref(), Some("HEADLESS-2"));
}

#[test]
fn pinning_a_window_both_displays_show_pins_it_to_the_pointer_display() {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (window, _surface) = focused_window_at(&mut f, id, "a", (300, 200), (400, 300));
    park_both(&first, &second);
    pointer_on(&mut f, &second);

    f.state().execute_action(&Action::TogglePinToScreen);

    assert_eq!(
        f.state()
            .stage
            .pin_of(&window)
            .map(|site| site.output.clone()),
        Some("HEADLESS-2".to_string())
    );
}
