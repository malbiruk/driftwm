//! `fill-window` measures against the cursor's display whenever any part of the
//! window is in view there, and otherwise against the display that shows the
//! window. Views overlap by default, so registration order must not decide it.

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::utils::{Logical, Point, Rectangle, Size};

use driftwm::config::Action;

use crate::state::{StageWindow, output_state};

use super::{
    Fixture, PositionOfI32, TICK, adopt_last_configure, config, map_window, window_by_app_id,
};

const GAP: f64 = 10.0;

/// Two outputs of different sizes (`HEADLESS-1` 1920x1080, `HEADLESS-2`
/// 1280x720), both parked at the canvas origin at zoom 1.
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
    for output in [&first, &second] {
        let mut os = output_state(output);
        os.camera = Point::from((0.0, 0.0));
        os.camera_target = None;
        os.zoom = 1.0;
        os.zoom_target = None;
        os.zoom_animation_anchor = None;
    }
    (f, first, second)
}

fn pointer_on(f: &mut Fixture, output: &Output) {
    f.state().focused_output = Some(output.clone());
}

fn window_at(
    f: &mut Fixture,
    id: super::client::ClientId,
    loc: (i32, i32),
    size: (u16, u16),
) -> (Window, wayland_client::protocol::wl_surface::WlSurface) {
    let surface = map_window(f, id, "a", size);
    let window = window_by_app_id(f, "a").unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), loc, true);
    (window, surface)
}

/// Run the key binding's action and let the client adopt the size it was asked
/// for.
fn press_fill(
    f: &mut Fixture,
    id: super::client::ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
) {
    f.state().execute_action(&Action::FillWindow);
    f.double_roundtrip(id);
    adopt_last_configure(f, id, surface);
    f.double_roundtrip(id);
    f.state().tick_window_animations(TICK);
}

fn content_rect(f: &mut Fixture, window: &Window) -> Rectangle<i32, Logical> {
    let loc = f.state().stage.position_of_i32(window).unwrap();
    Rectangle::new(loc, window.geometry().size)
}

/// The content rect a fill reaching `output`'s outer gap on every side lands on.
fn fills(f: &mut Fixture, output: &Output) -> Rectangle<i32, Logical> {
    let usable = f.state().usable_area_on(output).to_f64();
    let camera = output_state(output).camera;
    Rectangle::new(
        Point::from((
            (camera.x + usable.loc.x + GAP) as i32,
            (camera.y + usable.loc.y + GAP) as i32,
        )),
        Size::from((
            (usable.size.w - 2.0 * GAP) as i32,
            (usable.size.h - 2.0 * GAP) as i32,
        )),
    )
}

#[test]
fn fill_uses_the_second_display_when_the_pointer_is_on_it() {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (window, surface) = window_at(&mut f, id, (300, 300), (400, 300));
    assert_eq!(
        f.state().output_for_window(&window).map(|o| o.name()),
        Some(first.name()),
        "precondition: both views show the window and the first one wins by order"
    );
    pointer_on(&mut f, &second);
    let before = content_rect(&mut f, &window);

    press_fill(&mut f, id, &surface);

    let expected = fills(&mut f, &second);
    assert_eq!(content_rect(&mut f, &window), expected);

    f.state().execute_action(&Action::FillWindow);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    f.double_roundtrip(id);
    f.state().tick_window_animations(TICK);
    assert_eq!(content_rect(&mut f, &window), before);
}

#[test]
fn fill_uses_the_first_display_when_the_pointer_is_on_it() {
    let (mut f, first, _second) = two_overlapping_outputs();
    let id = f.add_client();
    let (window, surface) = window_at(&mut f, id, (300, 300), (400, 300));
    pointer_on(&mut f, &first);

    press_fill(&mut f, id, &surface);

    let expected = fills(&mut f, &first);
    assert_eq!(content_rect(&mut f, &window), expected);
}

#[test]
fn fill_uses_the_display_showing_the_window_when_the_pointer_display_does_not() {
    let (mut f, first, second) = two_overlapping_outputs();
    output_state(&second).camera = Point::from((50_000.0, 50_000.0));
    let id = f.add_client();
    let (window, surface) = window_at(&mut f, id, (300, 300), (400, 300));
    pointer_on(&mut f, &second);

    press_fill(&mut f, id, &surface);

    let expected = fills(&mut f, &first);
    assert_eq!(content_rect(&mut f, &window), expected);
}

#[test]
fn fill_uses_the_pointer_display_that_shows_only_part_of_the_window() {
    let (mut f, first, second) = two_overlapping_outputs();
    output_state(&second).camera = Point::from((-1000.0, 0.0));
    let id = f.add_client();
    let (window, surface) = window_at(&mut f, id, (200, 300), (400, 300));
    assert_eq!(
        f.state().output_for_window(&window).map(|o| o.name()),
        Some(first.name()),
        "precondition: the centre is in view on the first display alone"
    );
    pointer_on(&mut f, &second);

    press_fill(&mut f, id, &surface);

    let expected = fills(&mut f, &second);
    assert_eq!(content_rect(&mut f, &window), expected);
}

#[test]
fn a_fill_that_changes_nothing_on_the_pointer_display_does_not_move_to_another() {
    let (mut f, _first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (window, surface) = window_at(&mut f, id, (300, 300), (400, 300));
    pointer_on(&mut f, &second);
    press_fill(&mut f, id, &surface);
    let expected = fills(&mut f, &second);
    assert_eq!(
        content_rect(&mut f, &window),
        expected,
        "precondition: the window fills the second display's area"
    );

    f.state().fill_window(&window);
    f.double_roundtrip(id);
    f.state().tick_window_animations(TICK);

    assert_eq!(content_rect(&mut f, &window), expected);
}
