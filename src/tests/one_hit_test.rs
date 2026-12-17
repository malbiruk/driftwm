//! What lies under the pointer is one answer wherever it is asked: while a
//! grab owns the pointer and the camera moves under it, the grab is told what a
//! real motion would tell it. A pinned window and a screen-fixed layer surface
//! keep the cursor as the canvas slides beneath them, and a window that slides
//! over a layer surface takes the cursor from it.

use driftwm::config::{BTN_LEFT, BTN_RIGHT};
use smithay::desktop::Window;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

use crate::grabs::MoveGrab;
use crate::state::StageWindow;

use super::client::{ClientId, DataDeviceEvent, LayerConfigureProps};
use super::input_backend::{
    FakeDevice, key_press, key_release, pointer_to_screen, press, release, trackpad_swipe,
};
use super::popups::{grow_popup, open_grabbed_popup};
use super::{
    Fixture, canvas_loc, config, first_popup_surface, map_top_layer, map_window, park_view,
    pointer_focus, server_surface, to_canvas, window_by_app_id,
};

const KEY_LEFTALT: u32 = 56;

const PIN_RULE: &str = r#"
[[window_rules]]
app_id = "pin"
pinned_to_screen = true
size = [400, 300]
"#;

/// Three fingers drag left, so the canvas slides left under a screen-fixed
/// cursor.
fn pan_canvas_left(f: &mut Fixture) {
    let camera = f.state().camera();
    trackpad_swipe(f, 3, Point::from((-300.0, 0.0)), 3);
    assert_ne!(f.state().camera(), camera, "the canvas must slide");
}

/// A canvas window large enough to lie under `screen` before and after the
/// pan above.
fn big_window_under(f: &mut Fixture, id: ClientId, screen: Point<f64, Logical>) -> WlSurface {
    let surface = map_window(f, id, "beneath", (1600, 900));
    let window = window_by_app_id(f, "beneath").unwrap();
    let centre = to_canvas(f, screen);
    f.state().map_window(
        StageWindow::Client(window),
        canvas_loc(((centre.x as i32) - 800, (centre.y as i32) - 450).into()),
        false,
    );
    surface
}

/// A pinned window `pin` and the canvas window `beneath` of the same client,
/// the view parked at the origin. Returns the pin, its surface and the screen
/// point 20 px inside its top-left corner.
fn pin_over_a_window(f: &mut Fixture, id: ClientId) -> (Window, WlSurface, Point<f64, Logical>) {
    let pin_surface = map_window(f, id, "pin", (400, 300));
    let pin = window_by_app_id(f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;
    let inside = Point::from((f64::from(site.x) + 20.0, f64::from(site.y) + 20.0));
    park_view(f, Point::from((0.0, 0.0)), 1.0);
    big_window_under(f, id, inside);
    // A popup grab is refused to a parent without the keyboard focus.
    f.state()
        .raise_and_focus(&pin, SERIAL_COUNTER.next_serial());
    (pin, pin_surface, inside)
}

/// A menu on a pinned window grabs the pointer. The canvas panning under it
/// slides another window under the cursor, but the cursor is still on the
/// menu, so its client hears neither a leave nor a second enter.
#[test]
fn a_menu_on_a_pinned_window_hears_no_leave_or_enter_while_the_canvas_pans() {
    let mut f = Fixture::with_config(config(PIN_RULE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (pin, pin_surface, inside) = pin_over_a_window(&mut f, id);
    let menu = open_grabbed_popup(&mut f, id, &pin_surface, 1);
    grow_popup(&mut f, id, &menu, (200, 100));
    pointer_to_screen(&mut f, &FakeDevice::mouse(), inside);
    f.double_roundtrip(id);
    let server_menu = first_popup_surface(&server_surface(&pin)).unwrap();
    assert_eq!(
        pointer_focus(&mut f),
        Some(server_menu.clone()),
        "precondition: the pointer is on the menu"
    );
    let (enters, leaves) = {
        let state = &f.client(id).state;
        (state.pointer_enters, state.pointer_leaves)
    };

    pan_canvas_left(&mut f);
    f.double_roundtrip(id);

    let state = &f.client(id).state;
    assert_eq!(
        (state.pointer_enters, state.pointer_leaves),
        (enters, leaves),
        "the menu's client must hear no leave and no enter"
    );
    assert_eq!(pointer_focus(&mut f), Some(server_menu));
}

/// A new client presses on its window and starts a drag out of it, citing the
/// press. The pointer is left over that window with the drag in flight.
fn drag_from_a_window(f: &mut Fixture) -> ClientId {
    let a = f.add_client();
    let a_surface = map_window(f, a, "a", (400, 300));
    let window = window_by_app_id(f, "a").unwrap();
    f.state().map_window(
        StageWindow::Client(window),
        canvas_loc((100, 100).into()),
        false,
    );
    park_view(f, Point::from((0.0, 0.0)), 1.0);
    f.client(a).get_data_device();
    f.double_roundtrip(a);
    pointer_to_screen(f, &FakeDevice::mouse(), Point::from((300.0, 250.0)));
    press(f, &FakeDevice::mouse(), BTN_LEFT);
    f.roundtrip(a);
    let serial = f
        .client(a)
        .state
        .pointer_button_serial
        .expect("precondition: the press reached the dragging client");
    f.client(a).start_drag(&a_surface, serial);
    f.roundtrip(a);
    a
}

/// A drag held over a pinned window keeps it as the drop target while the
/// canvas pans another window under the cursor.
#[test]
fn a_drag_held_over_a_pinned_window_stays_on_it_while_the_canvas_pans() {
    let mut f = Fixture::with_config(config(PIN_RULE));
    f.add_output(1, (1920, 1080));
    let pin_owner = f.add_client();
    let beneath_owner = f.add_client();
    for id in [pin_owner, beneath_owner] {
        f.client(id).get_data_device();
        f.double_roundtrip(id);
    }
    let pin_surface = map_window(&mut f, pin_owner, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;
    let inside = Point::from((f64::from(site.x) + 100.0, f64::from(site.y) + 100.0));
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    big_window_under(&mut f, beneath_owner, inside);
    drag_from_a_window(&mut f);

    pointer_to_screen(&mut f, &FakeDevice::mouse(), inside);
    f.double_roundtrip(pin_owner);
    f.double_roundtrip(beneath_owner);
    assert_eq!(
        f.client(pin_owner).state.data_device_events,
        [DataDeviceEvent::Enter {
            surface: pin_surface
        }],
        "precondition: the drag is over the pin"
    );

    pan_canvas_left(&mut f);
    f.double_roundtrip(pin_owner);
    f.double_roundtrip(beneath_owner);

    assert_eq!(
        f.client(pin_owner).state.data_device_events.len(),
        1,
        "the pin's client must hear no leave"
    );
    assert_eq!(
        f.client(beneath_owner).state.data_device_events,
        [],
        "the window the canvas slid under the pin is not the target"
    );
}

/// A drag held over a screen-fixed surface on the Bottom layer: a window the
/// canvas pans over it takes the drop target from it.
#[test]
fn a_drag_held_over_a_bottom_surface_goes_to_the_window_that_slides_over_it() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let shell = f.add_client();
    let window_owner = f.add_client();
    for id in [shell, window_owner] {
        f.client(id).get_data_device();
        f.double_roundtrip(id);
    }
    let created = f.client(shell).create_layer(None, Layer::Bottom, "widget");
    let layer_surface = created.surface.clone();
    created.set_configure_props(LayerConfigureProps {
        size: Some((400, 300)),
        exclusive_zone: Some(0),
        ..Default::default()
    });
    created.commit();
    f.roundtrip(shell);
    let mapped = f.client(shell).layer(&layer_surface);
    mapped.set_size(400, 300);
    mapped.attach_new_buffer();
    mapped.ack_last_and_commit();
    f.double_roundtrip(shell);
    let window_surface = map_window(&mut f, window_owner, "slider", (400, 300));
    let slider = window_by_app_id(&mut f, "slider").unwrap();
    // Right of the surface, which spans screen x 760..1160, until the pan.
    f.state().map_window(
        StageWindow::Client(slider),
        canvas_loc((1500, 390).into()),
        false,
    );
    drag_from_a_window(&mut f);
    let on_layer = Point::from((1100.0, 540.0));

    pointer_to_screen(&mut f, &FakeDevice::mouse(), on_layer);
    f.double_roundtrip(shell);
    assert_eq!(
        f.client(shell).state.data_device_events,
        [DataDeviceEvent::Enter {
            surface: layer_surface
        }],
        "precondition: the drag is over the surface"
    );

    pan_canvas_left(&mut f);
    f.double_roundtrip(shell);
    f.double_roundtrip(window_owner);

    assert_eq!(
        f.client(window_owner).state.data_device_events,
        [DataDeviceEvent::Enter {
            surface: window_surface
        }],
        "the window now under the cursor is the target"
    );
    assert_eq!(
        f.client(shell).state.data_device_events.last(),
        Some(&DataDeviceEvent::Leave),
        "the surface it slid over lost the drag"
    );
}

/// Exiting fullscreen under a held button warps the pointer under a grab,
/// which hit-tests again with the bar now uncovered. The press that began the
/// exit belongs to what it landed on, the fullscreen window.
#[test]
fn alt_left_over_a_fullscreen_window_with_a_button_held_acts_on_the_window_not_the_bar_beneath() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let app = f.add_client();
    let bar = f.add_client();
    let surface = map_window(&mut f, app, "app", (400, 300));
    let window = window_by_app_id(&mut f, "app").unwrap();
    let output = f.state().active_output().unwrap();
    f.state().enter_fullscreen(&window, Some(output));
    f.double_roundtrip(app);
    super::adopt_last_configure(&mut f, app, &surface);
    map_top_layer(
        &mut f,
        bar,
        "bar",
        (1920, 40),
        Some(Anchor::Bottom | Anchor::Left),
    );
    pointer_to_screen(&mut f, &FakeDevice::mouse(), Point::from((1200.0, 1060.0)));
    assert!(f.state().is_fullscreen(), "precondition: fullscreen holds");
    press(&mut f, &FakeDevice::mouse(), BTN_RIGHT);
    assert!(
        f.state().seat.get_pointer().unwrap().is_grabbed(),
        "precondition: the held button's grab owns the pointer"
    );

    key_press(&mut f, KEY_LEFTALT);
    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    let moving = f
        .state()
        .seat
        .get_pointer()
        .unwrap()
        .with_grab(|_, g| g.is::<MoveGrab>())
        .unwrap_or(false);
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    release(&mut f, &FakeDevice::mouse(), BTN_RIGHT);
    key_release(&mut f, KEY_LEFTALT);

    assert!(!f.state().is_fullscreen(), "alt+left leaves fullscreen");
    assert!(moving, "the press acts on the window: a move starts");
    f.double_roundtrip(bar);
    assert_eq!(
        f.client(bar).state.pointer_buttons,
        Vec::new(),
        "the bar uncovered by the exit must not get the press"
    );
}
