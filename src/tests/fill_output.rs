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

/// A top bar claiming an exclusive zone on the display the pointer is on (a
/// layer surface with no output binds to it).
fn map_top_panel_on_pointer_display(f: &mut Fixture, width: u32, height: u32) {
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1, zwlr_layer_surface_v1,
    };

    let id = f.add_client();
    let created = f
        .client(id)
        .create_layer(None, zwlr_layer_shell_v1::Layer::Top, "panel");
    let surface = created.surface.clone();
    created.set_configure_props(super::client::LayerConfigureProps {
        size: Some((width, height)),
        anchor: Some(
            zwlr_layer_surface_v1::Anchor::Top
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
        ),
        exclusive_zone: Some(height as i32),
        ..Default::default()
    });
    created.commit();
    f.roundtrip(id);
    let layer = f.client(id).layer(&surface);
    layer.set_size(width as u16, height as u16);
    layer.attach_new_buffer();
    layer.ack_last_and_commit();
    f.double_roundtrip(id);
}

#[test]
fn fill_stops_below_a_bar_on_the_pointer_display_only() {
    let (mut f, first, second) = two_overlapping_outputs();
    pointer_on(&mut f, &second);
    map_top_panel_on_pointer_display(&mut f, 1280, 40);
    assert_eq!(f.state().usable_area_on(&second).loc.y, 40, "precondition");
    assert_eq!(f.state().usable_area_on(&first).loc.y, 0, "precondition");
    let id = f.add_client();
    let (window, surface) = window_at(&mut f, id, (300, 300), (400, 300));

    press_fill(&mut f, id, &surface);

    let expected = fills(&mut f, &second);
    assert_eq!(content_rect(&mut f, &window), expected);
    assert_eq!(expected.loc.y, 40 + GAP as i32);
}

#[test]
fn fill_measures_at_the_pointer_displays_zoom() {
    let (mut f, first, second) = two_overlapping_outputs();
    {
        let mut os = output_state(&second);
        os.zoom = 0.5;
        os.zoom_target = None;
    }
    let id = f.add_client();
    let (window, surface) = window_at(&mut f, id, (300, 300), (400, 300));
    assert_eq!(
        f.state().output_for_window(&window).map(|o| o.name()),
        Some(first.name()),
        "precondition: the first display wins by order"
    );
    pointer_on(&mut f, &second);

    press_fill(&mut f, id, &surface);

    let zoom = 0.5;
    let usable = f.state().usable_area_on(&second).to_f64();
    let content = content_rect(&mut f, &window);
    let camera = output_state(&second).camera;
    let screen = (
        (f64::from(content.loc.x) - camera.x) * zoom,
        (f64::from(content.loc.y) - camera.y) * zoom,
        f64::from(content.size.w) * zoom,
        f64::from(content.size.h) * zoom,
    );
    // The outer gap is canvas px, so it covers half as many screen px here.
    let gap = GAP * zoom;
    let wanted = (
        usable.loc.x + gap,
        usable.loc.y + gap,
        usable.size.w - 2.0 * gap,
        usable.size.h - 2.0 * gap,
    );
    for (got, want) in [
        (screen.0, wanted.0),
        (screen.1, wanted.1),
        (screen.2, wanted.2),
        (screen.3, wanted.3),
    ] {
        assert!((got - want).abs() <= 1.0, "{screen:?} vs {wanted:?}");
    }
}

#[test]
fn centering_a_filled_window_restores_the_fills_view_on_the_pointer_display() {
    let (mut f, first, second) = two_overlapping_outputs();
    let id = f.add_client();
    let (window, surface) = window_at(&mut f, id, (300, 300), (400, 300));
    pointer_on(&mut f, &second);
    press_fill(&mut f, id, &surface);
    super::settle(&mut f);
    let (fill_camera, fill_zoom) = {
        let os = output_state(&second);
        (os.camera, os.zoom)
    };
    {
        let mut os = output_state(&second);
        os.camera = Point::from((4000.0, -3000.0));
        os.camera_target = None;
        os.zoom = 1.0;
        os.zoom_target = None;
        os.zoom_animation_anchor = None;
    }
    f.state()
        .raise_and_focus(&window, smithay::utils::SERIAL_COUNTER.next_serial());

    f.state().execute_action(&Action::CenterWindow);
    super::settle(&mut f);

    let os = output_state(&second);
    assert!(
        (os.camera.x - fill_camera.x).abs() < 1e-6 && (os.camera.y - fill_camera.y).abs() < 1e-6,
        "{:?} vs {fill_camera:?}",
        os.camera
    );
    assert!((os.zoom - fill_zoom).abs() < 1e-9);
    drop(os);
    assert_eq!(output_state(&first).camera, Point::from((0.0, 0.0)));
}
