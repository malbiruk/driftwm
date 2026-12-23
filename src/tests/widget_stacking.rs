//! A widget paints beneath the windows, and the input hit-tests walk raw stage
//! order, so it has to stay beneath them there too. Every path that re-maps a
//! widget — its own open, a hand resize settling, a snapped group's resize —
//! leaves it below the window it overlaps.

use driftwm::config::BTN_RIGHT;
use driftwm::window_ext::WindowExt;
use smithay::desktop::Window;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;

use crate::state::StageWindow;

use super::client::ClientId;
use super::input_backend::{FakeDevice, key_press, key_release, pointer_to, press, release};
use super::{
    Fixture, PositionOfI32, adopt_last_configure, assert_widget_below, config, is_activated,
    keyboard_focus, map_window, server_surface, window_by_app_id,
};

/// The evdev code `key_press` reports Alt as; `alt+right` is the default
/// `resize-window-snapped` binding.
const KEY_LEFTALT: u32 = 56;

fn pt(x: f64, y: f64) -> Point<f64, Logical> {
    Point::from((x, y))
}

/// Camera at the canvas origin, zoom 1, with no flight a map left behind:
/// canvas == screen.
fn origin_view(f: &mut Fixture) {
    f.state().with_output_state(|os| {
        os.zoom = 1.0;
        os.camera = Point::from((0.0, 0.0));
        os.camera_target = None;
        os.zoom_target = None;
    });
}

/// Press `alt+right` at canvas-space `at` and drag to `to`, still held. A
/// press in the right third of a body, at mid-height, resizes its right edge.
fn alt_right_drag(f: &mut Fixture, at: Point<f64, Logical>, to: Point<f64, Logical>) {
    key_press(f, KEY_LEFTALT);
    pointer_to(f, &FakeDevice::mouse(), at);
    press(f, &FakeDevice::mouse(), BTN_RIGHT);
    pointer_to(f, &FakeDevice::mouse(), to);
}

fn let_go(f: &mut Fixture) {
    release(f, &FakeDevice::mouse(), BTN_RIGHT);
    key_release(f, KEY_LEFTALT);
}

/// The open re-maps a widget at its sized commit, after its rule has run.
#[test]
fn a_widget_opens_beneath_the_window_it_overlaps() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "widget"
widget = true
position = [400, -300]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "normal", (400, 300));
    let normal = window_by_app_id(&mut f, "normal").unwrap();
    f.state()
        .map_window(StageWindow::Client(normal.clone()), (0, 0), false);

    map_window(&mut f, id, "widget", (400, 300));
    let widget = window_by_app_id(&mut f, "widget").unwrap();

    assert_widget_below(&mut f, &widget, &normal, "after the open");
}

/// The wildcard matches every window from its first commit on, the widget rule
/// only one that has named itself.
const LATE_WIDGET_RULES: &str = r#"
[[window_rules]]
app_id = "*"
opacity = 0.9

[[window_rules]]
app_id = "widget"
widget = true
position = [400, -300]
"#;

fn open_unnamed(f: &mut Fixture, id: ClientId) -> ClientSurface {
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);
    surface
}

fn name_and_finish(f: &mut Fixture, id: ClientId, surface: &ClientSurface) -> Window {
    let window = f.client(id).window(surface);
    window.set_app_id("widget");
    window.set_size(400, 300);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let widget = window_by_app_id(f, "widget").unwrap();
    assert!(widget.is_widget(), "test setup bug: the rule must match");
    widget
}

#[test]
fn a_widget_named_after_another_rule_matched_opens_beneath_the_window_it_overlaps() {
    let mut f = Fixture::with_config(config(LATE_WIDGET_RULES));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "normal", (400, 300));
    let normal = window_by_app_id(&mut f, "normal").unwrap();
    f.state()
        .map_window(StageWindow::Client(normal.clone()), (0, 0), false);

    let surface = open_unnamed(&mut f, id);
    let widget = name_and_finish(&mut f, id, &surface);

    assert_widget_below(&mut f, &widget, &normal, "after the open");
}

/// An activation can focus the window before it is known to be a widget.
#[test]
fn a_window_focused_before_it_became_a_widget_hands_the_keyboard_back() {
    let mut f = Fixture::with_config(config(LATE_WIDGET_RULES));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "normal", (400, 300));
    let normal = window_by_app_id(&mut f, "normal").unwrap();

    let surface = open_unnamed(&mut f, id);
    let unnamed = f
        .state()
        .stage
        .windows()
        .filter_map(|w| w.client())
        .find(|w| **w != normal)
        .cloned()
        .expect("staged");
    f.state()
        .raise_and_focus(&unnamed, SERIAL_COUNTER.next_serial());
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&unnamed)),
        "test setup bug: the window must hold the keyboard"
    );

    let widget = name_and_finish(&mut f, id, &surface);

    assert!(
        !f.state().stage.focus_history().iter().any(|w| *w == widget),
        "a widget is not in the focus history"
    );
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&normal)));
    assert_eq!(
        (is_activated(&normal), is_activated(&widget)),
        (true, false),
        "(normal, widget) drawn active"
    );
}

/// The settle re-maps the window once the client commits the new size.
#[test]
fn a_hand_resized_widget_stays_beneath_the_window_it_overlaps() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "widget"
widget = "movable"
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let wsurface = map_window(&mut f, id, "widget", (400, 300));
    let widget = window_by_app_id(&mut f, "widget").unwrap();
    f.state()
        .map_window(StageWindow::Client(widget.clone()), (0, 0), false);
    map_window(&mut f, id, "normal", (400, 300));
    let normal = window_by_app_id(&mut f, "normal").unwrap();
    f.state()
        .map_window(StageWindow::Client(normal.clone()), (300, 200), false);
    origin_view(&mut f);

    alt_right_drag(&mut f, pt(350.0, 150.0), pt(450.0, 150.0));
    let_go(&mut f);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &wsurface);
    assert_eq!(
        widget.geometry().size,
        Size::from((500, 300)),
        "test setup bug: the resize must settle"
    );

    assert_widget_below(&mut f, &widget, &normal, "after the resize settled");
}

/// A snapped group's resize re-maps the widget it pushes along and the one
/// being resized.
#[test]
fn a_snapped_widget_group_resize_keeps_both_widgets_beneath_the_window() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "dock"
widget = "movable"

[[window_rules]]
app_id = "panel"
widget = "movable"
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "dock", (300, 300));
    let dock = window_by_app_id(&mut f, "dock").unwrap();
    map_window(&mut f, id, "panel", (300, 300));
    let panel = window_by_app_id(&mut f, "panel").unwrap();
    let gap = f.state().config.snap_gap as i32;
    f.state()
        .map_window(StageWindow::Client(dock.clone()), (0, 0), false);
    f.state()
        .map_window(StageWindow::Client(panel.clone()), (300 + gap, 0), false);
    map_window(&mut f, id, "normal", (600, 300));
    let normal = window_by_app_id(&mut f, "normal").unwrap();
    f.state()
        .map_window(StageWindow::Client(normal.clone()), (200, 200), false);
    origin_view(&mut f);

    alt_right_drag(&mut f, pt(250.0, 150.0), pt(350.0, 150.0));
    assert_eq!(
        f.state().stage.position_of_i32(&panel),
        Some(Point::from((400 + gap, 0))),
        "test setup bug: the resize must push the snapped widget along"
    );

    assert_widget_below(&mut f, &dock, &normal, "the resized widget");
    assert_widget_below(&mut f, &panel, &normal, "the widget it pushed");
    let_go(&mut f);
}
