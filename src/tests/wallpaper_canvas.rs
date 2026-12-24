//! A wallpaper program's surface (a `Background` layer surface that takes
//! input) counts as empty canvas: `on-canvas` bindings run over it, and what
//! no binding takes still reaches the program. The left button is held back
//! until it drags or clicks, so a drag pans and a click reaches the program at
//! the release. The program's own menus, an `Overlay` surface and a `Bottom`
//! surface keep the layer rule: only `anywhere` bindings run there.

use std::time::Duration;

use driftwm::config::{BTN_LEFT, BTN_RIGHT};
use smithay::desktop::{Window, layer_map_for_output};
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerSurface;
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor, Gravity};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::KeyboardInteractivity;

use crate::state::StageWindow;

use super::client::{ClientId, GestureEvent, LayerConfigureProps, PopupProps, TouchEvent};
use super::input_backend::{
    FakeDevice, FakeTabletAxes, key_press, key_release, pen_proximity_in_screen, pen_tip_down,
    pen_tip_up, pen_to_screen_with, pointer_relative_motion, pointer_to_screen, press, release,
    tablet_added, touch_down_screen_at, touch_motion_screen_at, touch_up_at, trackpad_hold,
    trackpad_pinch_begin, trackpad_pinch_end, trackpad_pinch_update, trackpad_scroll,
    wheel_notch_down,
};
use super::popups::{grow_popup, open_grabbed_popup};
use super::{
    Fixture, config, keyboard_focus, map_window, park_view, server_surface, window_by_app_id,
};

const PRESSED: u32 = 1;
const RELEASED: u32 = 0;

/// evdev code of the left Super key, the default `mod_key`.
const KEY_LEFTMETA: u32 = 125;

/// The wallpaper covers the whole 1920 x 1080 output. The app window spans
/// screen x 100..500 and y 100..400 under a camera on the canvas origin, so a
/// point can be on the window or on the wallpaper alone.
const APP_AT: (i32, i32) = (100, 100);
const ON_APP: Point<f64, Logical> = Point::new(300.0, 250.0);
const ON_PAPER: Point<f64, Logical> = Point::new(1200.0, 700.0);

/// Where the program's menu opens on the wallpaper, 200 x 100.
const MENU_AT: (i32, i32) = (800, 400);
const ON_MENU: Point<f64, Logical> = Point::new(850.0, 450.0);

const PINCH_2: &[GestureEvent] = &[
    GestureEvent::PinchBegin { fingers: 2 },
    GestureEvent::PinchUpdate,
    GestureEvent::PinchEnd { cancelled: false },
];

/// A layer surface of `size` for `id`, centred on the output, mapped.
fn map_layer(
    f: &mut Fixture,
    id: ClientId,
    layer: Layer,
    namespace: &str,
    size: (u32, u32),
    keyboard: KeyboardInteractivity,
) -> WlSurface {
    let created = f.client(id).create_layer(None, layer, namespace);
    let surface = created.surface.clone();
    created.set_configure_props(LayerConfigureProps {
        size: Some(size),
        exclusive_zone: Some(0),
        kb_interactivity: Some(keyboard),
        ..Default::default()
    });
    created.commit();
    f.roundtrip(id);

    let mapped = f.client(id).layer(&surface);
    mapped.set_size(size.0 as u16, size.1 as u16);
    mapped.attach_new_buffer();
    mapped.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}

/// A wallpaper program over the whole output that takes input and has bound
/// the pointer gestures, and an app window with the keyboard. The view sits on
/// the canvas origin at zoom 1, so canvas and screen agree, and the pointer
/// rests on the wallpaper beside the window.
struct Scene {
    f: Fixture,
    apps: ClientId,
    paper: ClientId,
    paper_surface: WlSurface,
    app: Window,
}

fn scene() -> Scene {
    scene_with("", KeyboardInteractivity::None)
}

fn scene_with(toml: &str, keyboard: KeyboardInteractivity) -> Scene {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    let apps = f.add_client();
    let paper = f.add_client();
    map_window(&mut f, apps, "app", (400, 300));
    let app = window_by_app_id(&mut f, "app").unwrap();
    f.state()
        .map_window(StageWindow::Client(app.clone()), APP_AT, true);
    let paper_surface = map_layer(
        &mut f,
        paper,
        Layer::Background,
        "wallpaper",
        (1920, 1080),
        keyboard,
    );
    f.client(paper).get_pointer_gestures();
    f.double_roundtrip(paper);
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    pointer_to_screen(&mut f, &FakeDevice::mouse(), ON_PAPER);
    assert!(
        f.state().pointer_over.is_layer(),
        "the pointer must rest on the wallpaper"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&app)),
        "the app window must hold the keyboard"
    );
    f.double_roundtrip(paper);
    f.client(paper).state.pointer_buttons.clear();
    Scene {
        f,
        apps,
        paper,
        paper_surface,
        app,
    }
}

fn paper_root(f: &mut Fixture) -> ServerSurface {
    let output = f.state().space.outputs().next().cloned().unwrap();
    layer_map_for_output(&output)
        .layers()
        .find(|l| l.namespace() == "wallpaper")
        .map(|l| l.wl_surface().clone())
        .expect("the wallpaper is mapped")
}

fn buttons(f: &mut Fixture, id: ClientId) -> Vec<(u32, u32)> {
    f.double_roundtrip(id);
    f.client(id).state.pointer_buttons.clone()
}

/// What the client's `wl_touch` got, frames aside.
fn touches(f: &mut Fixture, id: ClientId) -> Vec<TouchEvent> {
    f.double_roundtrip(id);
    f.client(id)
        .state
        .touch_events
        .iter()
        .copied()
        .filter(|e| *e != TouchEvent::Frame)
        .collect()
}

fn click(f: &mut Fixture, button: u32) {
    press(f, &FakeDevice::mouse(), button);
    release(f, &FakeDevice::mouse(), button);
}

fn drag_left_by(f: &mut Fixture, dx: f64) {
    press(f, &FakeDevice::mouse(), BTN_LEFT);
    pointer_relative_motion(f, &FakeDevice::mouse(), Point::from((dx, 0.0)));
    release(f, &FakeDevice::mouse(), BTN_LEFT);
}

fn pinch(f: &mut Fixture, fingers: u32, scale: f64) {
    trackpad_pinch_begin(f, fingers);
    trackpad_pinch_update(f, scale);
    trackpad_pinch_end(f);
}

/// Send the camera and the zoom on a flight that has not landed.
fn start_flight(f: &mut Fixture) {
    f.state().with_output_state(|os| {
        os.camera_target = Some(Point::from((2000.0, 0.0)));
        os.zoom_target = Some(2.0);
    });
}

fn in_flight(f: &mut Fixture) -> bool {
    f.state().camera_target().is_some()
}

/// Past the touch holdback, so a down forwarded to a client has reached it.
fn wait_out_the_holdback(f: &mut Fixture) {
    std::thread::sleep(Duration::from_millis(80));
    f.pump(5);
}

#[test]
fn a_bare_left_drag_on_a_wallpaper_pans_by_the_drags_distance() {
    let mut s = scene();

    drag_left_by(&mut s.f, -40.0);

    assert_eq!(s.f.state().camera(), Point::from((40.0, 0.0)));
}

#[test]
fn a_bare_left_drag_on_a_wallpaper_gives_the_program_no_button_at_all() {
    let mut s = scene();

    drag_left_by(&mut s.f, -40.0);

    assert_eq!(buttons(&mut s.f, s.paper), Vec::new());
}

#[test]
fn a_left_click_on_a_wallpaper_reaches_the_program_only_at_the_release() {
    let mut s = scene();

    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
    assert_eq!(
        buttons(&mut s.f, s.paper),
        Vec::new(),
        "the press is held back"
    );
    release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(
        buttons(&mut s.f, s.paper),
        vec![(BTN_LEFT, PRESSED), (BTN_LEFT, RELEASED)]
    );
}

#[test]
fn a_left_click_on_a_wallpaper_clears_window_focus_and_leaves_the_camera() {
    let mut s = scene();
    let camera = s.f.state().camera();

    click(&mut s.f, BTN_LEFT);

    assert_eq!(keyboard_focus(&mut s.f), None, "as on bare canvas");
    assert_eq!(s.f.state().camera(), camera);
}

#[test]
fn a_left_press_held_long_on_a_wallpaper_still_clicks_at_the_release() {
    let mut s = scene();

    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
    std::thread::sleep(Duration::from_millis(150));
    s.f.pump(5);
    assert_eq!(
        buttons(&mut s.f, s.paper),
        Vec::new(),
        "no timer lets the press out"
    );
    release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(
        buttons(&mut s.f, s.paper),
        vec![(BTN_LEFT, PRESSED), (BTN_LEFT, RELEASED)]
    );
    assert_eq!(keyboard_focus(&mut s.f), None);
}

#[test]
fn two_left_clicks_on_a_wallpaper_arrive_as_two_whole_clicks() {
    let mut s = scene();
    let pair = [(BTN_LEFT, PRESSED), (BTN_LEFT, RELEASED)];

    click(&mut s.f, BTN_LEFT);
    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
    assert_eq!(
        buttons(&mut s.f, s.paper),
        pair,
        "the second press waits for its release too"
    );
    release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(buttons(&mut s.f, s.paper), [pair, pair].concat());
}

#[test]
fn a_click_on_an_on_demand_wallpaper_gives_it_the_keyboard_at_the_release() {
    let mut s = scene_with("", KeyboardInteractivity::OnDemand);
    let root = paper_root(&mut s.f);
    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
    assert_eq!(buttons(&mut s.f, s.paper), Vec::new(), "held back");

    release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(
        buttons(&mut s.f, s.paper),
        vec![(BTN_LEFT, PRESSED), (BTN_LEFT, RELEASED)]
    );
    assert_eq!(keyboard_focus(&mut s.f), Some(root));
}

/// The window focus clears while the on-demand claim stays, so the keyboard
/// never leaves the wallpaper between two clicks, and with the wallpaper gone
/// no window gets it back.
#[test]
fn a_second_click_on_an_on_demand_wallpaper_sends_no_leave_and_no_window_gets_the_keyboard_after() {
    let mut s = scene_with("", KeyboardInteractivity::OnDemand);
    let root = paper_root(&mut s.f);
    click(&mut s.f, BTN_LEFT);
    s.f.double_roundtrip(s.paper);
    let entered = s.f.client(s.paper).state.keyboard_enter_serial;
    assert_eq!(
        keyboard_focus(&mut s.f),
        Some(root.clone()),
        "precondition: the first click gave the wallpaper the keyboard"
    );

    click(&mut s.f, BTN_LEFT);

    s.f.double_roundtrip(s.paper);
    assert_eq!(s.f.client(s.paper).state.keyboard_enter_serial, entered);
    assert_eq!(keyboard_focus(&mut s.f), Some(root));
    let surface = s.paper_surface.clone();
    s.f.client(s.paper).layer(&surface).layer_surface.destroy();
    s.f.double_roundtrip(s.paper);
    assert_eq!(keyboard_focus(&mut s.f), None);
}

#[test]
fn a_press_held_while_the_wallpaper_unmaps_reaches_no_one() {
    let mut s = scene();
    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    let surface = s.paper_surface.clone();
    let paper = s.f.client(s.paper).layer(&surface);
    paper.attach_null();
    paper.commit();
    s.f.double_roundtrip(s.paper);
    release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(buttons(&mut s.f, s.paper), Vec::new(), "the wallpaper");
    assert_eq!(buttons(&mut s.f, s.apps), Vec::new(), "the app");
}

#[test]
fn a_press_held_while_the_wallpaper_unmaps_and_a_window_maps_under_the_pointer_reaches_no_one() {
    let mut s = scene();
    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    let surface = s.paper_surface.clone();
    let paper = s.f.client(s.paper).layer(&surface);
    paper.attach_null();
    paper.commit();
    s.f.double_roundtrip(s.paper);
    let dialog = map_dialog_under_the_pointer(&mut s);
    release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(buttons(&mut s.f, dialog), Vec::new(), "the dialog");
    assert_eq!(buttons(&mut s.f, s.paper), Vec::new(), "the wallpaper");
}

#[test]
fn a_press_held_while_a_window_maps_over_the_wallpaper_reaches_no_one() {
    let mut s = scene();
    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    let dialog = map_dialog_under_the_pointer(&mut s);
    release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(buttons(&mut s.f, dialog), Vec::new(), "the dialog");
    assert_eq!(buttons(&mut s.f, s.paper), Vec::new(), "the wallpaper");
}

/// A window of a client of its own on the spot the pointer rests on, the view
/// held where it was.
fn map_dialog_under_the_pointer(s: &mut Scene) -> ClientId {
    let dialog = s.f.add_client();
    map_window(&mut s.f, dialog, "dialog", (400, 300));
    let window = window_by_app_id(&mut s.f, "dialog").unwrap();
    s.f.state()
        .map_window(StageWindow::Client(window), (1100, 600), true);
    park_view(&mut s.f, Point::from((0.0, 0.0)), 1.0);
    s.f.double_roundtrip(dialog);
    s.f.client(dialog).state.pointer_buttons.clear();
    dialog
}

#[test]
fn a_second_button_during_the_hold_follows_the_left_click() {
    let mut s = scene();

    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
    assert_eq!(buttons(&mut s.f, s.paper), Vec::new(), "held back");
    press(&mut s.f, &FakeDevice::mouse(), BTN_RIGHT);
    release(&mut s.f, &FakeDevice::mouse(), BTN_RIGHT);
    release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(
        buttons(&mut s.f, s.paper),
        vec![
            (BTN_LEFT, PRESSED),
            (BTN_RIGHT, PRESSED),
            (BTN_RIGHT, RELEASED),
            (BTN_LEFT, RELEASED),
        ]
    );
}

#[test]
fn a_mod_left_click_on_a_wallpaper_clears_window_focus() {
    let mut s = scene();

    key_press(&mut s.f, KEY_LEFTMETA);
    click(&mut s.f, BTN_LEFT);
    key_release(&mut s.f, KEY_LEFTMETA);

    assert_eq!(keyboard_focus(&mut s.f), None, "as on bare canvas");
}

#[test]
fn a_right_click_on_a_wallpaper_reaches_the_program_at_the_press_and_keeps_window_focus() {
    let mut s = scene();

    press(&mut s.f, &FakeDevice::mouse(), BTN_RIGHT);
    assert_eq!(
        buttons(&mut s.f, s.paper),
        vec![(BTN_RIGHT, PRESSED)],
        "at the press"
    );
    release(&mut s.f, &FakeDevice::mouse(), BTN_RIGHT);

    assert_eq!(
        buttons(&mut s.f, s.paper),
        vec![(BTN_RIGHT, PRESSED), (BTN_RIGHT, RELEASED)]
    );
    assert_eq!(
        keyboard_focus(&mut s.f),
        Some(server_surface(&s.app)),
        "the window keeps the keyboard"
    );
}

#[test]
fn a_bare_wheel_notch_over_a_wallpaper_zooms_the_canvas() {
    let mut s = scene();
    let resting = s.f.state().zoom_target();

    wheel_notch_down(&mut s.f, &FakeDevice::mouse());

    assert_ne!(s.f.state().zoom_target(), resting);
}

#[test]
fn a_bare_wheel_notch_over_a_wallpaper_gives_the_program_no_axis() {
    let mut s = scene();

    wheel_notch_down(&mut s.f, &FakeDevice::mouse());

    s.f.double_roundtrip(s.paper);
    assert_eq!(s.f.client(s.paper).state.pointer_axes, Vec::<f64>::new());
}

#[test]
fn a_bare_trackpad_scroll_over_a_wallpaper_pans_the_canvas() {
    let mut s = scene();
    let camera = s.f.state().camera();

    trackpad_scroll(&mut s.f, &FakeDevice::touchpad());

    assert_ne!(s.f.state().camera(), camera);
}

#[test]
fn a_bare_trackpad_scroll_over_a_wallpaper_gives_the_program_no_axis() {
    let mut s = scene();

    trackpad_scroll(&mut s.f, &FakeDevice::touchpad());

    s.f.double_roundtrip(s.paper);
    assert_eq!(s.f.client(s.paper).state.pointer_axes, Vec::<f64>::new());
}

#[test]
fn a_two_finger_pinch_over_a_wallpaper_zooms_the_canvas_and_the_program_hears_nothing() {
    let mut s = scene();
    let zoom = s.f.state().zoom();

    pinch(&mut s.f, 2, 0.7);

    assert_ne!(s.f.state().zoom(), zoom);
    s.f.double_roundtrip(s.paper);
    assert_eq!(s.f.client(s.paper).state.gesture_events, Vec::new());
}

#[test]
fn an_unbound_two_finger_hold_over_a_wallpaper_reaches_the_program() {
    let mut s = scene();

    trackpad_hold(&mut s.f, 2);

    s.f.double_roundtrip(s.paper);
    assert_eq!(
        s.f.client(s.paper).state.gesture_events,
        [
            GestureEvent::HoldBegin { fingers: 2 },
            GestureEvent::HoldEnd { cancelled: false }
        ]
    );
}

/// The program's menu with a pointer grab on its wallpaper, as it opens from a
/// right click. Returns the popup's client surface.
fn open_menu_on_the_wallpaper(s: &mut Scene) -> WlSurface {
    click(&mut s.f, BTN_RIGHT);
    let popup = s.f.client(s.paper).create_layer_popup_with(
        &s.paper_surface,
        PopupProps {
            anchor_rect: (MENU_AT.0, MENU_AT.1, 1, 1),
            anchor: Anchor::TopLeft,
            gravity: Gravity::BottomRight,
            ..Default::default()
        },
    );
    let surface = popup.surface.clone();
    popup.commit();
    s.f.roundtrip(s.paper);
    let popup = s.f.client(s.paper).popup(&surface);
    popup.grab(1);
    popup.attach_new_buffer();
    popup.ack_last_and_commit();
    s.f.double_roundtrip(s.paper);
    grow_popup(&mut s.f, s.paper, &surface, (200, 100));
    assert!(
        s.f.state().popup_grab.is_some(),
        "the menu must hold the grab"
    );
    pointer_to_screen(&mut s.f, &FakeDevice::mouse(), ON_MENU);
    s.f.double_roundtrip(s.paper);
    s.f.client(s.paper).state.pointer_buttons.clear();
    surface
}

#[test]
fn a_click_in_the_programs_grabbed_menu_reaches_it() {
    let mut s = scene();
    open_menu_on_the_wallpaper(&mut s);

    click(&mut s.f, BTN_LEFT);

    assert_eq!(
        buttons(&mut s.f, s.paper),
        vec![(BTN_LEFT, PRESSED), (BTN_LEFT, RELEASED)]
    );
}

#[test]
fn a_scroll_over_the_programs_grabbed_menu_reaches_it() {
    let mut s = scene();
    open_menu_on_the_wallpaper(&mut s);
    let zoom = s.f.state().zoom_target();

    wheel_notch_down(&mut s.f, &FakeDevice::mouse());

    s.f.double_roundtrip(s.paper);
    assert!(!s.f.client(s.paper).state.pointer_axes.is_empty());
    assert_eq!(s.f.state().zoom_target(), zoom);
}

#[test]
fn a_left_press_on_the_wallpaper_under_its_own_menu_reaches_the_program_at_the_press() {
    let mut s = scene();
    open_menu_on_the_wallpaper(&mut s);
    pointer_to_screen(&mut s.f, &FakeDevice::mouse(), ON_PAPER);
    s.f.double_roundtrip(s.paper);
    s.f.client(s.paper).state.pointer_buttons.clear();

    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(buttons(&mut s.f, s.paper), vec![(BTN_LEFT, PRESSED)]);
}

#[test]
fn a_tap_in_the_programs_grabbed_menu_and_a_tap_on_its_wallpaper_reach_it() {
    let mut s = scene();
    open_menu_on_the_wallpaper(&mut s);

    touch_down_screen_at(&mut s.f, ON_MENU, 0, 1000);
    touch_up_at(&mut s.f, 0, 1050);
    touch_down_screen_at(&mut s.f, ON_PAPER, 0, 2000);
    touch_up_at(&mut s.f, 0, 2050);

    assert_eq!(
        touches(&mut s.f, s.paper),
        [
            TouchEvent::Down,
            TouchEvent::Up,
            TouchEvent::Down,
            TouchEvent::Up
        ]
    );
}

#[test]
fn a_left_drag_pans_once_the_programs_menu_is_closed() {
    let mut s = scene();
    let menu = open_menu_on_the_wallpaper(&mut s);
    s.f.client(s.paper).popup(&menu).destroy();
    s.f.double_roundtrip(s.paper);
    assert!(
        s.f.state().popup_grab.is_none(),
        "precondition: the menu is closed"
    );
    pointer_to_screen(&mut s.f, &FakeDevice::mouse(), ON_PAPER);

    drag_left_by(&mut s.f, -40.0);

    assert_eq!(s.f.state().camera(), Point::from((40.0, 0.0)));
}

#[test]
fn a_press_in_the_programs_popup_without_a_grab_arrives_at_the_press() {
    let mut s = scene();
    open_menu_without_a_grab(&mut s);

    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(buttons(&mut s.f, s.paper), vec![(BTN_LEFT, PRESSED)]);
}

#[test]
fn a_left_drag_in_the_programs_popup_without_a_grab_does_not_pan() {
    let mut s = scene();
    open_menu_without_a_grab(&mut s);
    let camera = s.f.state().camera();

    drag_left_by(&mut s.f, -40.0);

    assert_eq!(s.f.state().camera(), camera);
}

fn open_menu_without_a_grab(s: &mut Scene) {
    let popup = s.f.client(s.paper).create_layer_popup_with(
        &s.paper_surface,
        PopupProps {
            anchor_rect: (MENU_AT.0, MENU_AT.1, 1, 1),
            anchor: Anchor::TopLeft,
            gravity: Gravity::BottomRight,
            ..Default::default()
        },
    );
    let surface = popup.surface.clone();
    popup.commit();
    s.f.roundtrip(s.paper);
    let popup = s.f.client(s.paper).popup(&surface);
    popup.attach_new_buffer();
    popup.ack_last_and_commit();
    s.f.double_roundtrip(s.paper);
    grow_popup(&mut s.f, s.paper, &surface, (200, 100));
    assert!(
        s.f.state().popup_grab.is_none(),
        "the popup must hold no grab"
    );
    pointer_to_screen(&mut s.f, &FakeDevice::mouse(), ON_MENU);
    s.f.double_roundtrip(s.paper);
    s.f.client(s.paper).state.pointer_buttons.clear();
}

#[test]
fn a_wheel_notch_on_the_wallpaper_beside_its_own_menu_zooms() {
    let mut s = scene();
    open_menu_on_the_wallpaper(&mut s);
    pointer_to_screen(&mut s.f, &FakeDevice::mouse(), ON_PAPER);
    let resting = s.f.state().zoom_target();

    wheel_notch_down(&mut s.f, &FakeDevice::mouse());

    assert_ne!(s.f.state().zoom_target(), resting);
}

#[test]
fn a_one_finger_drag_on_the_wallpaper_beside_its_own_menu_pans() {
    let mut s = scene();
    open_menu_on_the_wallpaper(&mut s);
    let camera = s.f.state().camera();

    drag_one_finger(&mut s.f, ON_PAPER, 1000);

    assert_ne!(s.f.state().camera(), camera);
}

/// A menu of the app window, grabbed, with the pointer resting on the
/// wallpaper away from it: the wallpaper stays empty canvas.
fn open_the_apps_menu(s: &mut Scene) -> WlSurface {
    let parent = s.f.client(s.apps).state.windows[0].surface.clone();
    let menu = open_grabbed_popup(&mut s.f, s.apps, &parent, 1);
    assert!(
        s.f.state().popup_grab.is_some(),
        "the menu must hold the grab"
    );
    pointer_to_screen(&mut s.f, &FakeDevice::mouse(), ON_PAPER);
    menu
}

#[test]
fn a_wheel_notch_on_the_wallpaper_under_a_windows_menu_zooms() {
    let mut s = scene();
    open_the_apps_menu(&mut s);
    let resting = s.f.state().zoom_target();

    wheel_notch_down(&mut s.f, &FakeDevice::mouse());

    assert_ne!(s.f.state().zoom_target(), resting);
}

#[test]
fn a_two_finger_pinch_on_the_wallpaper_under_a_windows_menu_zooms() {
    let mut s = scene();
    open_the_apps_menu(&mut s);
    let zoom = s.f.state().zoom();

    pinch(&mut s.f, 2, 0.7);

    assert_ne!(s.f.state().zoom(), zoom);
}

#[test]
fn a_one_finger_drag_on_the_wallpaper_under_a_windows_menu_pans() {
    let mut s = scene();
    open_the_apps_menu(&mut s);
    let camera = s.f.state().camera();

    drag_one_finger(&mut s.f, ON_PAPER, 1000);

    assert_ne!(s.f.state().camera(), camera);
}

#[test]
fn a_left_press_on_the_wallpaper_closes_a_windows_menu() {
    let mut s = scene();
    let menu = open_the_apps_menu(&mut s);

    click(&mut s.f, BTN_LEFT);

    s.f.double_roundtrip(s.apps);
    assert!(s.f.client(s.apps).popup(&menu).popup_done);
}

#[test]
fn a_click_on_an_overlay_with_the_keyboard_over_a_wallpaper_goes_to_the_overlay() {
    let mut s = scene();
    let overlay = s.f.add_client();
    map_layer(
        &mut s.f,
        overlay,
        Layer::Overlay,
        "launcher",
        (1920, 1080),
        KeyboardInteractivity::Exclusive,
    );
    pointer_to_screen(&mut s.f, &FakeDevice::mouse(), ON_PAPER);
    s.f.client(overlay).state.pointer_buttons.clear();

    click(&mut s.f, BTN_LEFT);

    assert_eq!(
        buttons(&mut s.f, overlay),
        vec![(BTN_LEFT, PRESSED), (BTN_LEFT, RELEASED)]
    );
    assert_eq!(buttons(&mut s.f, s.paper), Vec::new());
}

#[test]
fn a_left_press_on_a_wallpaper_stops_a_camera_flight() {
    let mut s = scene();
    start_flight(&mut s.f);

    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert!(!in_flight(&mut s.f), "the press catches the flight");
}

/// A `Bottom` surface over the wallpaper in the middle of the output keeps the
/// layer rule: neither a bare drag nor a pinch on it leaves the canvas.
fn bottom_over_the_wallpaper(s: &mut Scene) -> ClientId {
    let bottom = s.f.add_client();
    map_layer(
        &mut s.f,
        bottom,
        Layer::Bottom,
        "widget",
        (400, 300),
        KeyboardInteractivity::None,
    );
    s.f.client(bottom).get_pointer_gestures();
    s.f.double_roundtrip(bottom);
    pointer_to_screen(&mut s.f, &FakeDevice::mouse(), Point::from((960.0, 540.0)));
    bottom
}

#[test]
fn a_bare_left_drag_on_a_bottom_surface_over_the_wallpaper_leaves_the_canvas() {
    let mut s = scene();
    let bottom = bottom_over_the_wallpaper(&mut s);
    let camera = s.f.state().camera();

    drag_left_by(&mut s.f, -40.0);

    assert_eq!(s.f.state().camera(), camera);
    assert_eq!(
        buttons(&mut s.f, bottom),
        vec![(BTN_LEFT, PRESSED), (BTN_LEFT, RELEASED)]
    );
}

#[test]
fn a_two_finger_pinch_on_a_bottom_surface_over_the_wallpaper_goes_to_it() {
    let mut s = scene();
    let bottom = bottom_over_the_wallpaper(&mut s);
    let zoom = s.f.state().zoom();

    pinch(&mut s.f, 2, 0.7);

    assert_eq!(s.f.state().zoom(), zoom);
    s.f.double_roundtrip(bottom);
    assert_eq!(s.f.client(bottom).state.gesture_events, PINCH_2);
}

#[test]
fn an_unbound_left_button_on_the_canvas_gives_the_wallpaper_the_press_at_once() {
    let mut s = scene_with(
        "[mouse.on-canvas]\n\"left\" = \"none\"\n",
        KeyboardInteractivity::None,
    );

    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(buttons(&mut s.f, s.paper), vec![(BTN_LEFT, PRESSED)]);
}

#[test]
fn a_click_on_a_window_above_the_wallpaper_reaches_the_window_alone() {
    let mut s = scene();
    pointer_to_screen(&mut s.f, &FakeDevice::mouse(), ON_APP);
    s.f.double_roundtrip(s.apps);
    s.f.client(s.apps).state.pointer_buttons.clear();

    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
    assert_eq!(buttons(&mut s.f, s.apps), vec![(BTN_LEFT, PRESSED)]);
    release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(
        buttons(&mut s.f, s.apps),
        vec![(BTN_LEFT, PRESSED), (BTN_LEFT, RELEASED)]
    );
    assert_eq!(buttons(&mut s.f, s.paper), Vec::new());
}

#[test]
fn a_left_drag_on_a_window_above_the_wallpaper_leaves_the_canvas() {
    let mut s = scene();
    pointer_to_screen(&mut s.f, &FakeDevice::mouse(), ON_APP);
    let camera = s.f.state().camera();

    drag_left_by(&mut s.f, -40.0);

    assert_eq!(s.f.state().camera(), camera);
}

#[test]
fn a_two_finger_pinch_on_a_window_above_the_wallpaper_goes_to_the_window() {
    let mut s = scene();
    s.f.client(s.apps).get_pointer_gestures();
    s.f.double_roundtrip(s.apps);
    pointer_to_screen(&mut s.f, &FakeDevice::mouse(), ON_APP);
    let zoom = s.f.state().zoom();

    pinch(&mut s.f, 2, 0.7);

    assert_eq!(s.f.state().zoom(), zoom);
    s.f.double_roundtrip(s.apps);
    assert_eq!(s.f.client(s.apps).state.gesture_events, PINCH_2);
}

#[test]
fn a_pen_tip_on_a_wallpaper_that_binds_the_tablet_reaches_its_tool_and_does_not_pan() {
    let mut s = scene();
    s.f.client(s.paper).get_tablet_seat();
    s.f.double_roundtrip(s.paper);
    let pen = FakeDevice::tablet();
    tablet_added(&mut s.f, &pen);
    pen_proximity_in_screen(&mut s.f, &pen, ON_PAPER);
    pen_to_screen_with(&mut s.f, &pen, ON_PAPER, FakeTabletAxes::default());
    s.f.double_roundtrip(s.paper);
    s.f.client(s.paper).drain_tablet_tool_events();
    let camera = s.f.state().camera();

    pen_tip_down(&mut s.f, &pen);
    pen_to_screen_with(
        &mut s.f,
        &pen,
        ON_PAPER - Point::from((40.0, 0.0)),
        FakeTabletAxes::default(),
    );
    pen_tip_up(&mut s.f, &pen);

    s.f.double_roundtrip(s.paper);
    let events = s.f.client(s.paper).drain_tablet_tool_events();
    assert!(
        events.contains(&super::client::TabletToolEvent::Down)
            && events.contains(&super::client::TabletToolEvent::Up),
        "the tool gets its tip: {events:?}"
    );
    assert_eq!(s.f.state().camera(), camera);
}

#[test]
fn a_one_finger_tap_on_a_wallpaper_reaches_the_program() {
    let mut s = scene();

    touch_down_screen_at(&mut s.f, ON_PAPER, 0, 1000);
    touch_up_at(&mut s.f, 0, 1050);

    assert_eq!(
        touches(&mut s.f, s.paper),
        [TouchEvent::Down, TouchEvent::Up]
    );
}

#[test]
fn a_finger_held_long_on_a_wallpaper_reaches_the_program_at_once_and_lifts_with_it() {
    let mut s = scene();

    touch_down_screen_at(&mut s.f, ON_PAPER, 0, 1000);
    wait_out_the_holdback(&mut s.f);
    assert_eq!(
        touches(&mut s.f, s.paper),
        [TouchEvent::Down],
        "down before the lift"
    );
    touch_up_at(&mut s.f, 0, 2000);

    assert_eq!(
        touches(&mut s.f, s.paper),
        [TouchEvent::Down, TouchEvent::Up]
    );
}

/// One finger down at `from` at `time`, past the holdback, then 200 px to the
/// left in ten steps, and up.
fn drag_one_finger(f: &mut Fixture, from: Point<f64, Logical>, time: u32) {
    touch_down_screen_at(f, from, 0, time);
    f.state().frame_touch_if_owed();
    wait_out_the_holdback(f);
    for step in 1..=10u32 {
        let to = from - Point::from((20.0 * f64::from(step), 0.0));
        touch_motion_screen_at(f, to, 0, time + 100 + step * 10);
        f.state().frame_touch_if_owed();
    }
    touch_up_at(f, 0, time + 300);
}

#[test]
fn a_one_finger_drag_on_a_wallpaper_pans_the_canvas() {
    let mut s = scene();
    let camera = s.f.state().camera();

    drag_one_finger(&mut s.f, ON_PAPER, 1000);

    assert_ne!(s.f.state().camera(), camera);
}

#[test]
fn a_finger_landing_on_a_wallpaper_stops_a_camera_flight() {
    let mut s = scene();
    start_flight(&mut s.f);

    touch_down_screen_at(&mut s.f, ON_PAPER, 0, 1000);

    assert!(!in_flight(&mut s.f), "the finger catches the flight");
}

/// The cancel rides on one more motion: without it, a finger whose down is
/// already framed would hear no cancel.
const TAKEN_AWAY: &[TouchEvent] = &[TouchEvent::Down, TouchEvent::Motion, TouchEvent::Cancel];

#[test]
fn a_one_finger_drag_on_a_wallpaper_shows_the_program_a_down_then_a_cancel() {
    let mut s = scene();

    drag_one_finger(&mut s.f, ON_PAPER, 1000);

    assert_eq!(touches(&mut s.f, s.paper), TAKEN_AWAY);
}

#[test]
fn a_second_finger_on_a_wallpaper_cancels_the_programs_touch_and_the_two_zoom() {
    let mut s = scene();
    let zoom = s.f.state().zoom();
    let row = |x: f64| Point::from((x, 500.0));

    touch_down_screen_at(&mut s.f, row(810.0), 0, 1000);
    s.f.state().frame_touch_if_owed();
    wait_out_the_holdback(&mut s.f);
    touch_down_screen_at(&mut s.f, row(1110.0), 1, 1100);
    s.f.state().frame_touch_if_owed();
    assert_eq!(
        touches(&mut s.f, s.paper),
        TAKEN_AWAY,
        "the second finger cancels the first"
    );
    for step in 1..=13u32 {
        let d = f64::from(step) * 8.0;
        let t = 1100 + step * 10;
        touch_motion_screen_at(&mut s.f, row(810.0 + d), 0, t);
        touch_motion_screen_at(&mut s.f, row(1110.0 - d), 1, t);
        s.f.state().frame_touch_if_owed();
    }
    touch_up_at(&mut s.f, 0, 1400);
    touch_up_at(&mut s.f, 1, 1400);

    assert!(s.f.state().zoom() < zoom, "got {}", s.f.state().zoom());
}

#[test]
fn a_tap_on_an_on_demand_wallpaper_gives_it_the_keyboard_and_a_drag_does_not() {
    let mut s = scene_with("", KeyboardInteractivity::OnDemand);
    let root = paper_root(&mut s.f);

    drag_one_finger(&mut s.f, ON_PAPER, 1000);
    assert_eq!(
        keyboard_focus(&mut s.f),
        Some(server_surface(&s.app)),
        "a pan leaves the keyboard with the window"
    );

    touch_down_screen_at(&mut s.f, ON_PAPER, 0, 3000);
    touch_up_at(&mut s.f, 0, 3050);
    assert_eq!(keyboard_focus(&mut s.f), Some(root));
}

/// Zoomed out so far that a whole window is a click target, a window above the
/// wallpaper has the cursor for that. The wallpaper has the program's own.
#[test]
fn zoomed_far_out_only_the_windows_over_a_wallpaper_have_the_click_cursor() {
    let mut s = scene_with("[zoom]\ninteract_min = 0.5\n", KeyboardInteractivity::None);
    park_view(&mut s.f, Point::from((0.0, 0.0)), 0.4);
    let cursor_at = |s: &mut Scene, screen| {
        pointer_to_screen(&mut s.f, &FakeDevice::mouse(), screen);
        s.f.state().cursor.cursor_status.clone()
    };
    // The app window spans screen x 40..200 and y 40..160.
    let on_app = Point::from((120.0, 100.0));
    let click = CursorImageStatus::Named(CursorIcon::Pointer);

    assert_eq!(cursor_at(&mut s, on_app), click);
    assert_eq!(
        cursor_at(&mut s, ON_PAPER),
        CursorImageStatus::default_named(),
        "off the window"
    );

    s.f.double_roundtrip(s.paper);
    s.f.client(s.paper).hide_pointer_cursor();
    s.f.double_roundtrip(s.paper);
    assert_eq!(
        cursor_at(&mut s, ON_PAPER),
        CursorImageStatus::Hidden,
        "the program's own"
    );
    assert_eq!(cursor_at(&mut s, on_app), click, "back on the window");
}
