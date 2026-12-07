//! A button bound to a single action runs it on the press, and the click is
//! the compositor's: the client under the pointer sees neither the press nor
//! the release.

use driftwm::config::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE};
use smithay::desktop::Window;
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::ClientId;
use super::input_backend::{FakeDevice, key_press, key_release, pointer_to, press, release};
use super::{
    Fixture, PositionOfI32, adopt_last_configure, config, map_window, pointer_focus, settle,
    tick_until_settled, window_by_app_id,
};

/// evdev codes, the space `key_press` reports in. Super is the default
/// `mod_key`.
const KEY_LEFTALT: u32 = 56;
const KEY_LEFTMETA: u32 = 125;

/// `zoom-out` rather than `zoom-in`: the fixture already rests at the maximum
/// zoom, so only a zoom out moves the target and proves the binding ran.
const ZOOM_OUT: &str = r#"
[mouse.on-window]
"mod+back" = "zoom-out"
"#;

const PINNED_ZOOM_OUT: &str = r#"
[mouse.on-window]
"mod+back" = "zoom-out"

[[window_rules]]
app_id = "app"
pinned_to_screen = true
size = [400, 300]
"#;

fn center_of(f: &mut Fixture, window: &Window) -> Point<f64, Logical> {
    let pos = f.state().stage.position_of_i32(window).expect("staged");
    let size = window.geometry().size;
    Point::from((
        pos.x as f64 + size.w as f64 / 2.0,
        pos.y as f64 + size.h as f64 / 2.0,
    ))
}

/// A 400x300 window on one output with the pointer resting on its center and
/// the viewport at rest, so a zoom target can only come from the binding.
fn window_under_pointer(f: &mut Fixture) -> (ClientId, WlSurface, Window) {
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(f, id, "app", (400, 300));
    let window = window_by_app_id(f, "app").unwrap();
    f.state().with_output_state(|os| {
        os.camera_target = None;
        os.zoom_target = None;
    });
    let center = center_of(f, &window);
    pointer_to(f, &FakeDevice::mouse(), center);
    f.double_roundtrip(id);
    f.client(id).state.pointer_buttons.clear();
    (id, surface, window)
}

/// Hold `modifier`, click `button`, let go of `modifier`; returns the zoom
/// target as the press left it.
fn modified_click(f: &mut Fixture, modifier: u32, button: u32) -> Option<f64> {
    let mouse = FakeDevice::mouse();
    key_press(f, modifier);
    press(f, &mouse, button);
    let after_press = f.state().zoom_target();
    release(f, &mouse, button);
    key_release(f, modifier);
    after_press
}

fn client_buttons(f: &mut Fixture, id: ClientId) -> Vec<(u32, u32)> {
    f.double_roundtrip(id);
    f.client(id).state.pointer_buttons.clone()
}

#[test]
fn a_bound_action_runs_on_the_press_and_keeps_the_click_off_the_wire() {
    let mut f = Fixture::with_config(config(ZOOM_OUT));
    let (id, _, _) = window_under_pointer(&mut f);
    let resting = f.state().zoom_target();

    let after_press = modified_click(&mut f, KEY_LEFTMETA, BTN_SIDE);

    assert_ne!(after_press, resting, "the action runs on the press");
    assert_eq!(
        client_buttons(&mut f, id),
        Vec::new(),
        "the client saw no press, so it must not see the release either"
    );
}

/// The fit moves the window, so the client commits the fitted size before the
/// release: the window is back under the pointer, where a forwarded release
/// would reach it.
#[test]
fn the_default_alt_middle_fit_keeps_the_click_off_the_wire() {
    let mut f = Fixture::new();
    let (id, surface, window) = window_under_pointer(&mut f);
    let mouse = FakeDevice::mouse();

    key_press(&mut f, KEY_LEFTALT);
    press(&mut f, &mouse, BTN_MIDDLE);
    assert!(
        f.state().stage.is_fit(&window),
        "alt+middle fits the window under the pointer"
    );
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    settle(&mut f);
    tick_until_settled(&mut f);
    f.state().refresh_pointer_focus();
    assert!(
        pointer_focus(&mut f).is_some(),
        "precondition: the fitted window is under the pointer at the release"
    );
    release(&mut f, &mouse, BTN_MIDDLE);
    key_release(&mut f, KEY_LEFTALT);

    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// Another button's click holds the pointer and forwards what it is handed, so
/// it must not be handed the release of a press its client never saw.
#[test]
fn a_bound_action_beside_another_buttons_click_keeps_its_release_off_the_wire() {
    let mut f = Fixture::with_config(config(ZOOM_OUT));
    let (id, _, _) = window_under_pointer(&mut f);
    let resting = f.state().zoom_target();
    let mouse = FakeDevice::mouse();

    press(&mut f, &mouse, BTN_LEFT);
    let after_press = modified_click(&mut f, KEY_LEFTMETA, BTN_SIDE);
    release(&mut f, &mouse, BTN_LEFT);

    assert_ne!(after_press, resting, "the action runs on the press");
    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_LEFT, 1), (BTN_LEFT, 0)]
    );
}

#[test]
fn a_bound_action_over_a_pinned_window_keeps_the_click_off_the_wire() {
    let mut f = Fixture::with_config(config(PINNED_ZOOM_OUT));
    let (id, _, window) = window_under_pointer(&mut f);
    assert!(f.state().stage.pin_of(&window).is_some(), "precondition");
    let resting = f.state().zoom_target();

    let after_press = modified_click(&mut f, KEY_LEFTMETA, BTN_SIDE);

    assert_ne!(after_press, resting, "the action runs on the press");
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// A click grab from an earlier forwarded press can still be up when a later
/// press of the same button is swallowed. That grab forwards to the client, so
/// the swallowed press's release must not ride it out as a lone release.
#[test]
fn a_swallowed_press_does_not_send_its_release_through_an_earlier_click_grab() {
    let mut f = Fixture::new();
    let (id, _, window) = window_under_pointer(&mut f);
    let mouse = FakeDevice::mouse();

    press(&mut f, &mouse, BTN_MIDDLE);
    press(&mut f, &mouse, BTN_RIGHT);
    release(&mut f, &mouse, BTN_MIDDLE);
    key_press(&mut f, KEY_LEFTALT);
    press(&mut f, &mouse, BTN_MIDDLE);
    assert!(
        f.state().stage.is_fit(&window),
        "alt+middle fits the window under the pointer"
    );
    release(&mut f, &mouse, BTN_MIDDLE);
    key_release(&mut f, KEY_LEFTALT);
    release(&mut f, &mouse, BTN_RIGHT);

    assert_eq!(
        client_buttons(&mut f, id),
        vec![
            (BTN_MIDDLE, 1),
            (BTN_RIGHT, 1),
            (BTN_MIDDLE, 0),
            (BTN_RIGHT, 0)
        ]
    );
}
