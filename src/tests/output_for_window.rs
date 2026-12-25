//! With several displays showing the same canvas area, the display a window
//! "is on" is the pointer's, not whichever registered first: actions that work
//! from that display (resize-to-snap, send-to-output) follow the pointer. A
//! pinned window keeps its pin's display and a fullscreen one the display it is
//! fullscreen on.
//!
//! A window that is asked for comes up on the display with the shortest way to
//! show it whole. The pointer's is only the one that goes when the others are
//! too far off, and between equals.

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::utils::{Point, SERIAL_COUNTER};

use driftwm::config::{Action, BTN_LEFT, Direction};
use driftwm::protocols::foreign_toplevel::ForeignToplevelHandler;

use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, WindowSelector};
use crate::state::{StageWindow, output_state};

use super::gesture_move::start_touch_gesture_move;
use super::input_backend::{FakeDevice, pointer_to_screen, press, screen_of};
use super::resize_ipc::client_resizes_itself;
use super::{
    Fixture, adopt_last_configure, canvas_loc, config, last_configured, map_window, server_surface,
    settle, tick_until_settled, window_by_app_id, window_position,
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
    look_at(first, (0.0, 0.0), 1.0);
    look_at(second, (0.0, 0.0), 1.0);
}

/// Put `output`'s view at rest, its top left corner at `camera`.
fn look_at(output: &Output, camera: (f64, f64), zoom: f64) {
    let mut os = output_state(output);
    os.camera = Point::from(camera);
    os.camera_target = None;
    os.zoom = zoom;
    os.zoom_target = None;
    os.zoom_animation_anchor = None;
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

const FIRST: &str = "HEADLESS-1";
const SECOND: &str = "HEADLESS-2";
const THIRD: &str = "HEADLESS-3";

/// A window of `size` at `loc` that has lost the focus to another one, with the
/// pointer on `HEADLESS-1`, which looks at the canvas origin, and `HEADLESS-2`
/// looking at x 3000.
fn asked_for_later(loc: (i32, i32), size: (u16, u16)) -> (Fixture, Output, Output, Window) {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (window, _surface) = focused_window_at(&mut f, id, "messenger", loc, size);
    let id = f.add_client();
    focused_window_at(&mut f, id, "editor", (0, 0), (400, 300));
    look_at(&first, (0.0, 0.0), 1.0);
    look_at(&second, (3000.0, 0.0), 1.0);
    pointer_on(&mut f, &first);
    (f, first, second, window)
}

/// The displays whose view goes somewhere when `ask` asks for the focus for
/// `window`. The window gets it, and the pointer's display stays the same one.
fn views_moved_by(f: &mut Fixture, window: &Window, ask: impl FnOnce(&mut Fixture)) -> Vec<String> {
    let outputs: Vec<Output> = f.state().space.outputs().cloned().collect();
    let landings = |f: &mut Fixture| -> Vec<_> {
        let state = f.state();
        outputs.iter().map(|o| state.landing_view_on(o)).collect()
    };
    let (before, active) = (landings(f), f.state().active_output());

    ask(f);

    assert_eq!(f.state().focused_window().as_ref(), Some(window));
    assert_eq!(f.state().active_output(), active);
    outputs
        .iter()
        .zip(before.into_iter().zip(landings(f)))
        .filter(|(_, (before, after))| before != after)
        .map(|(output, _)| output.name())
        .collect()
}

fn views_moved(f: &mut Fixture, window: &Window) -> Vec<String> {
    views_moved_by(f, window, |f| {
        f.state().activate_window_output_local(window)
    })
}

fn msg_focus(f: &mut Fixture, element: &StageWindow) {
    let id = f.state().stage.id_of(element).unwrap().0;
    dispatch(Request::Focus(Some(WindowSelector::Id(id))), f.state()).unwrap();
}

/// A messenger on the second display, more than half of it out of view there.
const CLIPPED_ON_SECOND: ((i32, i32), (u16, u16)) = ((4000, 100), (600, 500));

#[test]
fn a_click_on_a_notification_moves_the_view_the_window_is_in_and_not_the_pointers() {
    let (loc, size) = CLIPPED_ON_SECOND;
    let (mut f, first, second) = two_overlapping_outputs();
    let app = f.add_client();
    let (messenger, surface) = focused_window_at(&mut f, app, "messenger", loc, size);
    let id = f.add_client();
    focused_window_at(&mut f, id, "editor", (0, 0), (400, 300));
    look_at(&first, (0.0, 0.0), 1.0);
    look_at(&second, (3000.0, 0.0), 1.0);
    pointer_on(&mut f, &first);

    let daemon = f.add_client();
    f.client(daemon)
        .request_activation_token_with_serial(None, 1);
    f.roundtrip(daemon);
    let token = f.client(daemon).state.activation_token.clone();
    f.client(app).state.activation_token = token;
    let moved = views_moved_by(&mut f, &messenger, |f| {
        f.client(app).activate(&surface);
        f.double_roundtrip(app);
    });

    assert_eq!(moved, [SECOND]);
}

#[test]
fn a_window_list_and_msg_focus_move_the_view_the_window_is_in() {
    let (loc, size) = CLIPPED_ON_SECOND;
    let (mut f, _first, _second, window) = asked_for_later(loc, size);
    let moved = views_moved_by(&mut f, &window, |f| {
        ForeignToplevelHandler::activate(f.state(), server_surface(&window));
    });
    assert_eq!(moved, [SECOND], "a window list");

    let (mut f, _first, _second, window) = asked_for_later(loc, size);
    let moved = views_moved_by(&mut f, &window, |f| {
        msg_focus(f, &StageWindow::Client(window.clone()));
    });
    assert_eq!(moved, [SECOND], "msg focus");
}

/// The second display is the only one within reach of a stand-in and of the
/// next window to the right, and still the pointer's view goes.
#[test]
fn a_stand_in_and_a_step_to_the_next_window_move_the_pointers_view() {
    let (loc, size) = CLIPPED_ON_SECOND;
    let (mut f, first, _second, window) = asked_for_later(loc, size);
    let moved = views_moved_by(&mut f, &window, |f| {
        f.state()
            .execute_action(&Action::FocusNearest(Direction::Right));
    });
    assert_eq!(moved, [FIRST], "focus-nearest");

    look_at(&first, (0.0, 0.0), 1.0);
    let sid = f.state().insert_suspended_for_test(
        1,
        canvas_loc((4000, 700).into()),
        (600, 500).into(),
        "suspended",
        "suspended",
    );
    let stand_in = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    msg_focus(&mut f, &stand_in);
    let landing = f.state().landing_view_on(&first);
    assert_ne!(
        landing.0,
        Point::from((0.0, 0.0)),
        "msg focus of a stand-in"
    );
}

#[test]
fn a_window_far_from_every_view_moves_the_pointers() {
    for on_second in [false, true] {
        let (mut f, first, second, window) = asked_for_later((20_000, 0), (600, 500));
        pointer_on(&mut f, if on_second { &second } else { &first });
        let expected = if on_second { SECOND } else { FIRST };
        assert_eq!(views_moved(&mut f, &window), [expected]);
    }
}

/// The nearer view stays if it would have to leave all that it shows.
#[test]
fn a_view_without_the_pointer_goes_less_than_one_screen() {
    // Centered at 4920 and 4919 it is one screen of 1280 from the middle of
    // the second view, at 3640, and 1 less.
    for (x, moves) in [(4620, FIRST), (4619, SECOND)] {
        let (mut f, _first, _second, window) = asked_for_later((x, 210), (600, 300));
        assert_eq!(views_moved(&mut f, &window), [moves], "x {x}");
    }
}

#[test]
fn between_two_views_equally_near_the_pointers_goes() {
    for on_second in [false, true] {
        let mut f = Fixture::new();
        let first = f.add_output(1, (1920, 1080));
        let second = f.add_output(2, (1920, 1080));
        f.skip_baseline_check();
        let id = f.add_client();
        let (window, _surface) = focused_window_at(&mut f, id, "between", (2120, 300), (600, 300));
        look_at(&first, (0.0, 0.0), 1.0);
        look_at(&second, (2920.0, 0.0), 1.0);
        pointer_on(&mut f, if on_second { &second } else { &first });
        let expected = if on_second { SECOND } else { FIRST };
        assert_eq!(views_moved(&mut f, &window), [expected]);
    }
}

#[test]
fn a_window_whole_on_one_display_and_clipped_on_the_other_moves_no_view() {
    for on_second in [false, true] {
        let (mut f, first, second, window) = asked_for_later((800, 300), (600, 300));
        park_both(&first, &second);
        pointer_on(&mut f, if on_second { &second } else { &first });
        assert!(views_moved(&mut f, &window).is_empty());
    }
}

/// 880 px of 1920 are less of a way than 720 px of 1080.
#[test]
fn the_way_counts_in_screens_and_not_in_pixels() {
    let mut f = Fixture::new();
    let landscape = f.add_output(1, (1920, 1080));
    let portrait = f.add_output(2, (1080, 1920));
    f.skip_baseline_check();
    let id = f.add_client();
    let (window, _surface) = focused_window_at(&mut f, id, "between", (2200, 300), (600, 300));
    look_at(&landscape, (0.0, 0.0), 1.0);
    look_at(&portrait, (2920.0, 0.0), 1.0);
    pointer_on(&mut f, &portrait);

    assert_eq!(views_moved(&mut f, &window), [FIRST]);
}

#[test]
fn of_three_displays_the_nearest_view_goes() {
    let (mut f, _first, _second, window) = asked_for_later((5500, 300), (400, 300));
    let third = f.add_output(3, (1280, 720));
    look_at(&third, (6000.0, 0.0), 1.0);

    assert_eq!(views_moved(&mut f, &window), [THIRD]);
}

#[test]
fn a_view_counts_where_it_is_going() {
    let (mut f, _first, second, window) = asked_for_later((3300, 200), (600, 300));
    look_at(&second, (9000.0, 0.0), 1.0);
    output_state(&second).camera_target = Some(Point::from((3000.0, 0.0)));
    assert!(views_moved(&mut f, &window).is_empty(), "about to show it");

    let (mut f, _first, second, window) = asked_for_later((3300, 200), (600, 300));
    output_state(&second).camera_target = Some(Point::from((9000.0, 0.0)));
    assert_eq!(views_moved(&mut f, &window), [FIRST], "about to leave it");
}

#[test]
fn a_video_on_the_other_display_stays_over_the_window_that_is_asked_for() {
    let (mut f, first, second, _window) = asked_for_later((0, 0), (400, 300));
    let (video, _surface) = fullscreen_on(&mut f, &second, "video");
    let id = f.add_client();
    let (behind, _surface) = focused_window_at(&mut f, id, "behind", (3300, 200), (400, 300));
    look_at(&first, (0.0, 0.0), 1.0);

    assert_eq!(views_moved(&mut f, &behind), [FIRST]);
    assert_eq!(f.state().fullscreen_window_on(&second), Some(video));
}

/// A game has the pointer.
#[test]
fn a_game_ends_only_for_a_window_out_of_reach_of_the_other_view() {
    for (x, stays) in [(4400, true), (20_000, false)] {
        let (mut f, first, _second, _window) = asked_for_later((0, 0), (400, 300));
        let (game, _surface) = fullscreen_on(&mut f, &first, "game");
        let id = f.add_client();
        let (window, _surface) = focused_window_at(&mut f, id, "w", (x, 200), (400, 300));

        let moved = views_moved(&mut f, &window);

        assert_eq!(moved, [if stays { SECOND } else { FIRST }]);
        assert_eq!(
            f.state().fullscreen_window_on(&first) == Some(game),
            stays,
            "x {x}"
        );
    }
}

/// The pointer's view is the one near the place that the pinned window has on
/// the canvas.
#[test]
fn a_pinned_window_moves_no_view_and_ends_the_video_over_it() {
    let (mut f, first, second, window) = asked_for_later((3300, 200), (600, 300));
    f.state()
        .raise_and_focus(&window, SERIAL_COUNTER.next_serial());
    pointer_on(&mut f, &second);
    f.state().execute_action(&Action::TogglePinToScreen);
    assert!(f.state().stage.is_pinned(&window), "precondition");
    look_at(&first, (3000.0, 0.0), 1.0);
    pointer_on(&mut f, &first);
    assert!(views_moved(&mut f, &window).is_empty());

    fullscreen_on(&mut f, &second, "video");
    look_at(&first, (3000.0, 0.0), 1.0);
    let landing = f.state().landing_view_on(&first);
    f.state().activate_window_output_local(&window);
    assert_eq!(f.state().focused_window(), Some(window));
    assert_eq!(f.state().fullscreen_window_on(&second), None);
    assert_eq!(f.state().landing_view_on(&first), landing);
}

/// A game takes another resolution without being asked, and a window asked for
/// another size takes it later.
#[test]
fn a_window_is_judged_at_the_size_it_has_or_is_about_to_take() {
    let loc = (3700, 300);
    let grown = ((400, 300), Some((900, 600)), vec![SECOND], vec![FIRST]);
    let shrunk = ((900, 600), Some((400, 300)), vec![], vec![]);
    let still_growing = ((900, 600), None, vec![SECOND], vec![FIRST]);
    for (asked, own, by_msg_focus, by_alt_tab) in [grown, shrunk, still_growing] {
        let start = || {
            let (mut f, first, second) = two_overlapping_outputs();
            let id = f.add_client();
            let (game, surface) = focused_window_at(&mut f, id, "game", loc, (300, 200));
            let to = Some(asked);
            dispatch(Request::Resize { window: None, to }, f.state()).unwrap();
            f.double_roundtrip(id);
            if let Some(own) = own {
                adopt_last_configure(&mut f, id, &surface);
                client_resizes_itself(&mut f, id, &surface, own);
            }
            f.state()
                .map_window(StageWindow::Client(game.clone()), loc, true);
            let id = f.add_client();
            focused_window_at(&mut f, id, "editor", (0, 0), (400, 300));
            look_at(&first, (0.0, 0.0), 1.0);
            look_at(&second, (3000.0, 0.0), 1.0);
            pointer_on(&mut f, &first);
            (f, game)
        };

        let (mut f, game) = start();
        let moved = views_moved(&mut f, &game);
        assert_eq!(moved, by_msg_focus, "asked {asked:?}, own {own:?}");

        let (mut f, game) = start();
        let moved = views_moved_by(&mut f, &game, |f| {
            f.state()
                .execute_action(&Action::CycleWindows { backward: false });
        });
        assert_eq!(moved, by_alt_tab, "Alt+Tab, asked {asked:?}, own {own:?}");
    }
}

/// Both views show a part of the game, the pointer's the larger one.
#[test]
fn asking_again_for_a_window_that_resized_itself_moves_no_other_view() {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let loc = (700, 50);
    let (game, surface) = focused_window_at(&mut f, id, "game", loc, (400, 300));
    let to = Some((300, 200));
    dispatch(Request::Resize { window: None, to }, f.state()).unwrap();
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    client_resizes_itself(&mut f, id, &surface, (1270, 600));
    f.state()
        .map_window(StageWindow::Client(game.clone()), loc, true);
    let id = f.add_client();
    let (editor, _) = focused_window_at(&mut f, id, "editor", (0, 0), (400, 300));
    look_at(&first, (0.0, 0.0), 1.0);
    look_at(&second, (626.0, 0.0), 1.0);
    pointer_on(&mut f, &first);
    let element = StageWindow::Client(game.clone());

    let moved = views_moved_by(&mut f, &game, |f| msg_focus(f, &element));
    assert_eq!(moved, [FIRST]);

    f.state()
        .raise_and_focus(&editor, SERIAL_COUNTER.next_serial());
    let moved = views_moved_by(&mut f, &game, |f| msg_focus(f, &element));
    assert!(moved.is_empty(), "the second request moved {moved:?}");
}

/// Fitted to the first display: its border hangs past the screen there, and
/// the second display is too small for it but has its middle in view.
#[test]
fn a_maximized_window_comes_up_on_the_display_it_fits() {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (window, surface) = focused_window_at(&mut f, id, "a", (100, 100), (400, 300));
    look_at(&first, (0.0, 0.0), 1.0);
    f.state().fit_window(&window);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    tick_until_settled(&mut f);
    settle(&mut f);
    let camera = output_state(&first).camera;
    look_at(&second, (camera.x + 320.0, camera.y + 180.0), 1.0);
    pointer_on(&mut f, &second);
    assert!(views_moved(&mut f, &window).is_empty(), "in view");

    look_at(&first, (camera.x + 200.0, camera.y), 1.0);
    assert_eq!(views_moved(&mut f, &window), [FIRST], "panned");
    assert_eq!(f.state().landing_view_on(&first), (camera, 1.0));
}

/// The second display shows the window whole but tiny.
#[test]
fn a_view_zoomed_far_out_goes_to_the_window_if_no_other_shows_a_part_of_it() {
    for (first_at, moves) in [(-5000.0, SECOND), (1000.0, FIRST)] {
        let (mut f, first, second, window) = asked_for_later((2800, 200), (600, 300));
        look_at(&first, (first_at, 0.0), 1.0);
        look_at(&second, (0.0, -1000.0), 0.25);
        assert_eq!(views_moved(&mut f, &window), [moves]);
        if moves == SECOND {
            assert_eq!(f.state().landing_view_on(&second).1, 1.0);
        }
    }
}

/// What goes on in another window while one is asked for.
enum Meanwhile {
    Nothing,
    MouseDrag,
    TouchDrag,
    OpenMenu,
}

/// One display that shows the window whole at `zoom`: whether the view goes to
/// it.
fn goes_from_zoom(zoom_config: &str, zoom: f64, meanwhile: Meanwhile) -> bool {
    let mut f = Fixture::with_config(config(&format!("[zoom]\n{zoom_config}\n")));
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (window, _surface) = focused_window_at(&mut f, id, "a", (300, 200), (400, 300));
    let id = f.add_client();
    let (_other, other) = focused_window_at(&mut f, id, "b", (1200, 600), (400, 300));
    look_at(&output, (-500.0, -500.0), zoom);
    let on_other = Point::from((1400.0, 750.0));
    match meanwhile {
        Meanwhile::Nothing => {}
        Meanwhile::MouseDrag => {
            let mouse = FakeDevice::mouse();
            let at = screen_of(&mut f, on_other);
            pointer_to_screen(&mut f, &mouse, at);
            press(&mut f, &mouse, BTN_LEFT);
            pointer_to_screen(&mut f, &mouse, at + Point::from((60.0, 0.0)));
        }
        Meanwhile::TouchDrag => {
            assert!(start_touch_gesture_move(&mut f, on_other, output.clone()));
        }
        Meanwhile::OpenMenu => {
            let popup = f.client(id).create_popup(&other);
            let menu = popup.surface.clone();
            popup.commit();
            f.roundtrip(id);
            let popup = f.client(id).popup(&menu);
            popup.grab(1);
            popup.attach_new_buffer();
            popup.ack_last_and_commit();
            f.double_roundtrip(id);
            assert!(f.state().popup_grab.is_some(), "precondition");
        }
    }
    let dragging = matches!(meanwhile, Meanwhile::MouseDrag | Meanwhile::TouchDrag);
    assert_eq!(f.state().move_or_resize_grab_is_live(), dragging);
    let moved = views_moved(&mut f, &window);
    if !moved.is_empty() {
        assert_eq!(f.state().landing_view_on(&output).1, 1.0);
    }
    !moved.is_empty()
}

#[test]
fn a_view_below_interact_min_does_not_count_as_showing_the_window() {
    use Meanwhile::*;
    assert!(goes_from_zoom("", 0.49, Nothing));
    assert!(!goes_from_zoom("", 0.5, Nothing), "clicks reach the app");
    assert!(!goes_from_zoom("interact_min = 0.0", 0.1, Nothing));
    assert!(!goes_from_zoom("reset_on_activation = false", 0.1, Nothing));
}

/// A view that goes carries along what is dragged.
#[test]
fn a_drag_holds_a_view_below_interact_min_and_an_open_menu_does_not() {
    assert!(!goes_from_zoom("", 0.49, Meanwhile::MouseDrag));
    assert!(!goes_from_zoom("", 0.49, Meanwhile::TouchDrag), "touch");
    assert!(goes_from_zoom("", 0.49, Meanwhile::OpenMenu), "menu");
}

/// An app that asks for the focus for the window that has it, as some do when
/// the pointer only passes over it.
#[test]
fn an_app_asking_for_its_focused_window_moves_no_view_that_shows_a_part_of_it() {
    let clipped = ((4000, 100), (600, 500), 1.0);
    let too_big = ((2900, -100), (2000, 1000), 1.0);
    let tiny = ((3300, 200), (600, 300), 0.25);
    for (loc, size, zoom) in [clipped, too_big, tiny] {
        let (mut f, first, second) = two_overlapping_outputs();
        let id = f.add_client();
        let (window, surface) = focused_window_at(&mut f, id, "browser", loc, size);
        f.age_arrivals();
        look_at(&first, (0.0, 5000.0), 1.0);
        look_at(&second, (3000.0, 0.0), zoom);
        pointer_on(&mut f, &first);

        let moved = views_moved_by(&mut f, &window, |f| {
            f.client(id).request_activation_token(&surface, true);
            f.roundtrip(id);
            f.client(id).activate(&surface);
            f.double_roundtrip(id);
        });
        assert!(moved.is_empty(), "{loc:?}: {moved:?}");
    }
}

/// The displays whose view goes somewhere when the focus passes to the
/// messenger at `loc`: with Alt+Tab, and with the end of a window and of a
/// stand-in that reach from the pointer's view to it. `prepare` comes before.
fn views_moved_by_passing_on(
    loc: (i32, i32),
    prepare: impl Fn(&mut Fixture, &Output),
) -> [Vec<String>; 3] {
    let start = || {
        let (mut f, _first, second, messenger) = asked_for_later(loc, (400, 300));
        prepare(&mut f, &second);
        (f, messenger)
    };
    let (long_loc, long_size) = ((100, 380), (loc.0, 300));

    let (mut f, messenger) = start();
    let by_alt_tab = views_moved_by(&mut f, &messenger, |f| {
        f.state()
            .execute_action(&Action::CycleWindows { backward: false });
    });

    let (mut f, messenger) = start();
    let id = f.add_client();
    let size = (long_size.0 as u16, long_size.1 as u16);
    let (window, surface) = focused_window_at(&mut f, id, "long", long_loc, size);
    f.state()
        .refresh_stable_snap_rect(&StageWindow::Client(window));
    let by_a_close = views_moved_by(&mut f, &messenger, |f| {
        f.client(id).window(&surface).destroy();
        f.double_roundtrip(id);
    });

    let (mut f, messenger) = start();
    let long = f.state().insert_suspended_for_test(
        1,
        canvas_loc(long_loc.into()),
        long_size.into(),
        "long",
        "long",
    );
    f.state().focus_and_raise_suspended(long);
    let by_a_stand_in = views_moved_by(&mut f, &messenger, |f| f.state().dismiss_suspended(long));

    [by_alt_tab, by_a_close, by_a_stand_in]
}

#[test]
fn the_focus_passes_to_a_window_whole_on_the_other_display_and_no_view_moves() {
    let none: [Vec<String>; 3] = Default::default();
    let moved = views_moved_by_passing_on((3100, 100), |_, _| ());
    assert_eq!(moved, none);
    let moved = views_moved_by_passing_on((3100, 100), |f, _| {
        f.state().config.auto_navigate_on_close = false;
    });
    assert_eq!(moved, none, "without auto_navigate_on_close");
    let moved = views_moved_by_passing_on((3100, 100), |_, second| {
        look_at(second, (2000.0, -1000.0), 0.5);
    });
    assert_eq!(moved, none, "at interact_min");
}

#[test]
fn the_focus_passes_to_a_window_not_whole_on_the_other_display_and_the_pointers_view_goes() {
    let clipped = views_moved_by_passing_on((4000, 100), |_, _| ());
    assert_eq!(clipped, [[FIRST]; 3]);
    let covered = views_moved_by_passing_on((3100, 100), |f, second| {
        fullscreen_on(f, second, "video");
        let editor = window_by_app_id(f, "editor").unwrap();
        f.state()
            .raise_and_focus(&editor, SERIAL_COUNTER.next_serial());
    });
    assert_eq!(covered, [[FIRST]; 3], "under a video");
    for resets in [true, false] {
        let tiny = views_moved_by_passing_on((3100, 100), |f, second| {
            look_at(second, (0.0, -1000.0), 0.25);
            f.state().config.zoom_reset_on_activation = resets;
        });
        assert_eq!(tiny, [[FIRST]; 3], "in an overview, resets {resets}");
    }
}
