//! A bare drag binding over a window, its chrome or a layer surface holds its
//! press back: a drag past the slop starts the binding from the press point,
//! and a click reaches the app as though nothing were bound. Modifier
//! bindings, empty canvas, and presses no drag could serve act at once.
use super::client::{ClientId, LayerConfigureProps, TabletToolEvent};
use super::input_backend::{
    FakeDevice, FakeInput, FakeTabletAxes, button_event, key_press, key_release,
    pen_proximity_in_screen, pen_tip_down, pen_tip_up, pen_to_screen_with, pointer_relative_motion,
    pointer_to, pointer_to_screen, press, relative_motion_event, release, tablet_added,
};
use super::{
    Fixture, PositionOfI32, adopt_last_configure, canvas_loc, config, end_grab, give_ssd,
    keyboard_focus, map_top_layer, map_window, pointer_focus, server_surface, window_by_app_id,
};
use crate::decorations::DecorationHit;
use crate::grabs::{AdaptivePanGrab, MoveGrab, NavigateGrab, PanGrab, ResizeGrab};
use crate::input::DecoTarget;
use crate::state::{DriftWm, FocusTarget, StageWindow};
use driftwm::config::{
    BTN_BACK, BTN_EXTRA, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE,
};
use smithay::backend::input::{ButtonState, InputEvent};
use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};
use smithay::wayland::session_lock::SessionLockHandler;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::KeyboardInteractivity;

/// `wl_pointer.button_state` on the wire, as the client records it.
const PRESSED: u32 = 1;
const RELEASED: u32 = 0;

/// evdev codes, the space `key_press` reports in. Super is the default
/// `mod_key`.
const KEY_LEFTCTRL: u32 = 29;
const KEY_LEFTALT: u32 = 56;
const KEY_F1: u32 = 59;
const KEY_LEFTMETA: u32 = 125;

const BACK_PANS: &str = r#"
[mouse.anywhere]
"back" = "pan-viewport"
"#;

const BACK_ADAPTIVE_PANS: &str = r#"
[mouse.anywhere]
"back" = "adaptive-pan center 0"
"#;

const MIDDLE_MOVES: &str = r#"
[mouse.on-window]
"middle" = "move-window"
"#;

/// Where the pointer rests on the "browser" window, in canvas coordinates.
const ON_BROWSER: (f64, f64) = (100.0, 70.0);

fn fixture(enabled: bool, zoom: f64) -> (Fixture, ClientId) {
    let (f, id, _) = browser(if enabled { BACK_PANS } else { "" }, zoom);
    (f, id)
}

/// Map a 400x300 window for a client of its own with its geometry origin at
/// canvas `at`, raised and focused.
fn window_at(f: &mut Fixture, app_id: &str, at: (i32, i32)) -> (ClientId, Window) {
    let id = f.add_client();
    map_window(f, id, app_id, (400, 300));
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), at, true);
    (id, window)
}

/// Camera on the canvas origin at `zoom`, with no flight left to move it.
fn hold_view(f: &mut Fixture, zoom: f64) {
    f.state().with_output_state(|os| {
        os.camera = Point::from((0.0, 0.0));
        os.camera_target = None;
        os.zoom = zoom;
        os.zoom_target = None;
    });
}

/// One output, a 400x300 "browser" window at the canvas origin under a still
/// camera at `zoom`, and the pointer resting on it with the button log empty.
fn browser(toml: &str, zoom: f64) -> (Fixture, ClientId, Window) {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    let (id, window) = window_at(&mut f, "browser", (0, 0));
    hold_view(&mut f, zoom);
    pointer_to(&mut f, &FakeDevice::mouse(), ON_BROWSER.into());
    f.double_roundtrip(id);
    f.client(id).state.pointer_buttons.clear();
    (f, id, window)
}

fn client_buttons(f: &mut Fixture, id: ClientId) -> Vec<(u32, u32)> {
    f.double_roundtrip(id);
    f.client(id).state.pointer_buttons.clone()
}

fn grab_is<G: smithay::input::pointer::PointerGrab<DriftWm>>(f: &mut Fixture) -> bool {
    f.state()
        .seat
        .get_pointer()
        .unwrap()
        .with_grab(|_, g| g.is::<G>())
        .unwrap_or(false)
}

fn grabbed(f: &mut Fixture) -> bool {
    f.state().seat.get_pointer().unwrap().is_grabbed()
}

fn nudge(f: &mut Fixture, dx: f64) {
    pointer_relative_motion(f, &FakeDevice::mouse(), Point::from((dx, 0.0)));
}

fn click(f: &mut Fixture, button: u32) {
    press(f, &FakeDevice::mouse(), button);
    release(f, &FakeDevice::mouse(), button);
}

fn window_pos(f: &mut Fixture, window: &Window) -> Point<i32, Logical> {
    f.state().stage.position_of_i32(window).expect("staged")
}

#[test]
fn back_click_is_buffered_and_small_wobble_still_clicks() {
    for button in [275, 278] {
        let (mut f, id) = fixture(true, 1.0);
        let mouse = FakeDevice::mouse();
        let camera = f.state().camera();
        press(&mut f, &mouse, button);
        f.double_roundtrip(id);
        assert!(f.client(id).state.pointer_buttons.is_empty());
        pointer_relative_motion(&mut f, &mouse, Point::from((3.0, 0.0)));
        assert_eq!(f.state().camera(), camera);
        release(&mut f, &mouse, button);
        f.double_roundtrip(id);
        assert_eq!(
            f.client(id).state.pointer_buttons,
            vec![(button, 1), (button, 0)]
        );
        assert!(f.state().with_output_state(|os| os.panning) != Some(true));
    }
}

#[test]
fn back_drag_pans_at_any_zoom_and_never_sends_back() {
    for zoom in [1.0, 0.5] {
        let (mut f, id) = fixture(true, zoom);
        let mouse = FakeDevice::mouse();
        press(&mut f, &mouse, 275);
        pointer_relative_motion(&mut f, &mouse, Point::from((20.0, 0.0)));
        assert!(f.state().with_output_state(|os| os.panning) == Some(true));
        assert!((f.state().camera().x + 20.0 / zoom).abs() < 1e-6);
        release(&mut f, &mouse, 275);
        f.double_roundtrip(id);
        assert!(f.client(id).state.pointer_buttons.is_empty());
        assert!(f.state().with_output_state(|os| os.panning) != Some(true));
    }
}

#[test]
fn disabled_back_pan_forwards_press_immediately() {
    let (mut f, id) = fixture(false, 1.0);
    let mouse = FakeDevice::mouse();
    press(&mut f, &mouse, 275);
    f.double_roundtrip(id);
    assert_eq!(f.client(id).state.pointer_buttons, vec![(275, 1)]);
    release(&mut f, &mouse, 275);
    f.double_roundtrip(id);
    assert_eq!(f.client(id).state.pointer_buttons, vec![(275, 1), (275, 0)]);
}

#[test]
fn another_button_preserves_back_click_pair() {
    let (mut f, id) = fixture(true, 1.0);
    let mouse = FakeDevice::mouse();
    press(&mut f, &mouse, 275);
    press(&mut f, &mouse, 272);
    release(&mut f, &mouse, 272);
    release(&mut f, &mouse, 275);
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.pointer_buttons,
        vec![(275, 1), (272, 1), (272, 0), (275, 0)]
    );
}

#[test]
fn releasing_back_before_another_button_does_not_send_orphan_releases() {
    let (mut f, id) = fixture(true, 1.0);
    let mouse = FakeDevice::mouse();
    press(&mut f, &mouse, 275);
    pointer_relative_motion(&mut f, &mouse, Point::from((20.0, 0.0)));
    press(&mut f, &mouse, 272);
    release(&mut f, &mouse, 275);
    release(&mut f, &mouse, 272);
    f.double_roundtrip(id);
    assert!(f.client(id).state.pointer_buttons.is_empty());
    assert!(f.state().with_output_state(|os| os.panning) != Some(true));
    assert!(!f.state().seat.get_pointer().unwrap().is_grabbed());
}

/// The pan's grab ends once smithay sees no button down, and Back never
/// reached it, so lifting another button can end the pan while Back is still
/// held. Back's release then finds no grab, and the window never saw its press.
#[test]
fn a_back_drag_ended_by_another_buttons_release_sends_no_back_release() {
    let (mut f, id) = fixture(true, 1.0);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    nudge(&mut f, 20.0);
    click(&mut f, BTN_LEFT);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(client_buttons(&mut f, id), Vec::new());
    assert!(f.state().with_output_state(|os| os.panning) != Some(true));
    assert!(!grabbed(&mut f));
}

/// A bare-left pan on empty canvas replaces the Back pan; with the pointer
/// back on the window by the time Back lifts, the client still sees no release.
#[test]
fn a_left_pan_replacing_a_back_pan_leaves_no_back_release_for_the_client() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    pointer_to(&mut f, &FakeDevice::mouse(), Point::from((1000.0, 700.0)));

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    assert!(
        grab_is::<PanGrab>(&mut f),
        "precondition: the pan starts at once"
    );
    click(&mut f, BTN_LEFT);
    pointer_to(&mut f, &FakeDevice::mouse(), ON_BROWSER.into());
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(client_buttons(&mut f, id), Vec::new());
    assert!(!grabbed(&mut f));
}

#[test]
fn modified_back_click_keeps_normal_client_handling() {
    let (mut f, id) = fixture(true, 1.0);
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, Point::from((200., 150.)));
    key_press(&mut f, 56); // Alt
    press(&mut f, &mouse, 275);
    f.double_roundtrip(id);
    assert_eq!(f.client(id).state.pointer_buttons, vec![(275, 1)]);
    pointer_relative_motion(&mut f, &mouse, Point::from((20., 0.)));
    assert_eq!(f.state().camera(), Point::from((0., 0.)));
    release(&mut f, &mouse, 275);
    key_release(&mut f, 56);
    f.double_roundtrip(id);
    assert_eq!(f.client(id).state.pointer_buttons, vec![(275, 1), (275, 0)]);
}

/// `forward` names both codes a mouse may report its forward button under.
#[test]
fn forward_drag_pans_with_either_code() {
    for button in [BTN_EXTRA, BTN_FORWARD] {
        let (mut f, id, _) = browser("[mouse.anywhere]\n\"forward\" = \"pan-viewport\"\n", 1.0);

        press(&mut f, &FakeDevice::mouse(), button);
        nudge(&mut f, 20.0);
        release(&mut f, &FakeDevice::mouse(), button);

        assert_eq!(f.state().camera(), Point::from((-20.0, 0.0)), "{button:#x}");
        assert_eq!(client_buttons(&mut f, id), Vec::new(), "{button:#x}");
    }
}

#[test]
fn forward_click_reaches_the_client_with_either_code() {
    for button in [BTN_EXTRA, BTN_FORWARD] {
        let (mut f, id, _) = browser("[mouse.anywhere]\n\"forward\" = \"pan-viewport\"\n", 1.0);

        click(&mut f, button);

        assert_eq!(
            client_buttons(&mut f, id),
            vec![(button, PRESSED), (button, RELEASED)],
            "{button:#x}"
        );
    }
}

/// The replayed click runs the unbound path, so a window behind another one
/// comes up and takes the keyboard, as it does under a plain click.
#[test]
fn a_held_back_click_raises_and_focuses_a_background_window() {
    let (mut f, id, browser) = browser(BACK_PANS, 1.0);
    let (cover_id, _) = window_at(&mut f, "cover", (200, 150));
    hold_view(&mut f, 1.0);
    assert_ne!(
        keyboard_focus(&mut f),
        Some(server_surface(&browser)),
        "precondition: the window on top holds the keyboard"
    );

    click(&mut f, BTN_SIDE);

    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_SIDE, PRESSED), (BTN_SIDE, RELEASED)]
    );
    assert_eq!(client_buttons(&mut f, cover_id), Vec::new());
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&browser)));
    assert_eq!(
        f.state().stage.windows().last().and_then(|w| w.client()),
        Some(&browser),
        "the click raised the window it landed on"
    );
}

/// The grab starts from the press point, so the slop the pointer crossed
/// before it started still moves the window.
#[test]
fn a_bare_move_drag_moves_the_window_the_whole_distance() {
    let (mut f, id, window) = browser(MIDDLE_MOVES, 1.0);

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    nudge(&mut f, 3.0);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert_eq!(window_pos(&mut f, &window), Point::from((23, 0)));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

#[test]
fn a_held_resize_drags_the_edge_it_was_pressed_on_after_the_camera_moves() {
    let (mut f, id, window) = browser("[mouse.on-window]\n\"middle\" = \"resize-window\"\n", 1.0);
    let surface = f.client(id).state.windows[0].surface.clone();
    pointer_to(&mut f, &FakeDevice::mouse(), Point::from((10.0, 10.0)));

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    // Through this camera the press point lands in the window's middle cell.
    f.state()
        .with_output_state(|os| os.camera = Point::from((150.0, 120.0)));
    pointer_to_screen(&mut f, &FakeDevice::mouse(), Point::from((30.0, 10.0)));
    assert!(
        grab_is::<ResizeGrab>(&mut f),
        "precondition: the drag resizes"
    );
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert_eq!(
        (window_pos(&mut f, &window), window.geometry().size),
        (Point::from((20, 0)), Size::from((380, 300))),
        "the left edge followed the pointer; the right one stayed"
    );
}

/// The point four pixels outside `window`'s right edge, mid-height: inside the invisible
/// resize margin, where the pointer would show a resize cursor.
fn right_margin(f: &mut Fixture, window: &Window) -> Point<f64, Logical> {
    let at = window_pos(f, window);
    let size = window.geometry().size;
    Point::from((
        f64::from(at.x + size.w) + 4.0,
        f64::from(at.y) + f64::from(size.h) / 2.0,
    ))
}

/// `resize_on_border = false` in a window's rule takes away its invisible resize margin
/// (so no edge cursors, which is the point for a picture used as a sticker), but a mouse
/// binding still resizes it: the margin is one way to start a resize, not the only way.
#[test]
fn a_window_without_a_resize_margin_still_resizes_by_binding() {
    const BIND: &str = "[mouse.on-window]\n\"middle\" = \"resize-window\"\n";

    // The same window with no rule has the margin.
    let (mut f, _id, window) = browser(BIND, 1.0);
    let margin = right_margin(&mut f, &window);
    assert!(
        matches!(
            f.state().decoration_under(margin),
            Some((DecoTarget::Client(w), DecorationHit::ResizeBorder(_))) if w == window
        ),
        "precondition: a window has a resize margin by default"
    );

    let (mut f, _id, window) = browser(
        &format!("{BIND}\n[[window_rules]]\napp_id = \"browser\"\nresize_on_border = false\n"),
        1.0,
    );
    let margin = right_margin(&mut f, &window);
    assert!(
        !matches!(
            f.state().decoration_under(margin),
            Some((_, DecorationHit::ResizeBorder(_)))
        ),
        "with the rule, its edges are not a resize handle"
    );

    pointer_to(&mut f, &FakeDevice::mouse(), ON_BROWSER.into());
    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    nudge(&mut f, 20.0);
    assert!(
        grab_is::<ResizeGrab>(&mut f),
        "the middle-button binding still starts a resize"
    );
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
}

#[test]
fn a_bare_drag_bindings_click_reaches_the_client() {
    for action in [
        "move-window",
        "move-snapped-windows",
        "resize-window",
        "resize-window-snapped",
        "pan-viewport",
        "center-nearest",
        "focus-nearest",
        "adaptive-pan center 400",
    ] {
        let toml = format!("[mouse.on-window]\n\"middle\" = \"{action}\"\n");
        let (mut f, id, _) = browser(&toml, 1.0);

        click(&mut f, BTN_MIDDLE);

        assert_eq!(
            client_buttons(&mut f, id),
            vec![(BTN_MIDDLE, PRESSED), (BTN_MIDDLE, RELEASED)],
            "{action}"
        );
        assert!(!grabbed(&mut f), "{action}: the click left no grab behind");
    }
}

/// Past the slop each drag action installs the grab it would have on the
/// press, and the client never hears the button.
#[test]
fn a_bare_drag_binding_starts_its_grab_past_the_slop() {
    type GrabIs = fn(&mut Fixture) -> bool;
    let cases: [(&str, GrabIs); 5] = [
        ("move-snapped-windows", grab_is::<MoveGrab>),
        ("resize-window", grab_is::<ResizeGrab>),
        ("center-nearest", grab_is::<NavigateGrab>),
        ("focus-nearest", grab_is::<NavigateGrab>),
        ("adaptive-pan center 400", grab_is::<AdaptivePanGrab>),
    ];
    for (action, grab_is_expected) in cases {
        let toml = format!("[mouse.on-window]\n\"middle\" = \"{action}\"\n");
        let (mut f, id, _) = browser(&toml, 1.0);

        press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
        assert!(!grabbed(&mut f), "{action}: nothing starts on the press");
        nudge(&mut f, 20.0);

        assert!(grab_is_expected(&mut f), "{action}");
        assert_eq!(client_buttons(&mut f, id), Vec::new(), "{action}");
        release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    }
}

/// Over empty canvas a bare drag binding has no click to leave to anyone.
#[test]
fn a_back_press_on_empty_canvas_pans_at_once() {
    let (mut f, _, _) = browser(BACK_PANS, 1.0);
    pointer_to(&mut f, &FakeDevice::mouse(), Point::from((1000.0, 700.0)));

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert!(grab_is::<PanGrab>(&mut f));
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);
}

/// Another button already down makes a bare drag binding over a window count
/// as unbound, but not over empty canvas, where it still pans on the press.
#[test]
fn a_back_press_on_empty_canvas_pans_at_once_with_another_button_down() {
    let (mut f, _, _) = browser(BACK_PANS, 1.0);
    pointer_to(&mut f, &FakeDevice::mouse(), Point::from((1000.0, 700.0)));
    press(&mut f, &FakeDevice::mouse(), BTN_RIGHT);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert!(grab_is::<PanGrab>(&mut f));
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    release(&mut f, &FakeDevice::mouse(), BTN_RIGHT);
}

/// The default `alt+left` move is not held back: its grab is up before the
/// pointer moves.
#[test]
fn a_modifier_drag_binding_grabs_on_the_press() {
    let (mut f, _, _) = browser("", 1.0);
    key_press(&mut f, KEY_LEFTALT);

    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);

    assert!(grab_is::<MoveGrab>(&mut f));
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    key_release(&mut f, KEY_LEFTALT);
}

/// A 400x300 layer centred on the output, owned by a client of its own, with
/// the pointer resting on it.
fn layer_under_pointer(f: &mut Fixture) -> ClientId {
    let id = f.add_client();
    map_top_layer(f, id, "widget", (400, 300), None);
    pointer_to_screen(f, &FakeDevice::mouse(), Point::from((960.0, 540.0)));
    assert!(
        f.state().pointer_over.is_layer(),
        "precondition: the pointer rests on the layer"
    );
    id
}

/// The replay takes the layer branch, so a Back click lands on the layer.
#[test]
fn a_back_click_over_a_layer_reaches_it() {
    let (mut f, _, _) = browser(BACK_PANS, 1.0);
    let layer = layer_under_pointer(&mut f);

    click(&mut f, BTN_SIDE);

    assert_eq!(
        client_buttons(&mut f, layer),
        vec![(BTN_SIDE, PRESSED), (BTN_SIDE, RELEASED)]
    );
}

#[test]
fn a_back_drag_over_a_layer_pans_and_the_layer_never_hears_it() {
    let (mut f, _, _) = browser(BACK_PANS, 1.0);
    let layer = layer_under_pointer(&mut f);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    nudge(&mut f, -20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(f.state().camera(), Point::from((20.0, 0.0)));
    assert_eq!(client_buttons(&mut f, layer), Vec::new());
}

#[test]
fn a_back_click_on_a_fullscreen_window_reaches_it_and_keeps_it_fullscreen() {
    let (mut f, id, window) = browser(BACK_PANS, 1.0);
    let output = f.state().active_output().unwrap();
    f.state().enter_fullscreen(&window, Some(output));
    f.double_roundtrip(id);
    // The client never commits the fullscreen size, so aim at the window
    // where it still is.
    let centre = window_pos(&mut f, &window).to_f64() + Point::from((200.0, 150.0));
    pointer_to(&mut f, &FakeDevice::mouse(), centre);
    f.client(id).state.pointer_buttons.clear();
    let camera = f.state().camera();

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    assert_eq!(client_buttons(&mut f, id), Vec::new(), "the press is held");
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_SIDE, PRESSED), (BTN_SIDE, RELEASED)]
    );
    assert_eq!(f.state().camera(), camera);
    assert!(f.state().is_fullscreen());
}

const BROWSER_CLAIMS_BACK: &str = r#"
[mouse.anywhere]
"back" = "pan-viewport"

[[window_rules]]
app_id = "browser"
pass_mouse = ["back"]
"#;

#[test]
fn a_window_claiming_back_gets_the_press_at_once() {
    for button in [BTN_SIDE, BTN_BACK] {
        let (mut f, id, _) = browser(BROWSER_CLAIMS_BACK, 1.0);

        press(&mut f, &FakeDevice::mouse(), button);

        assert_eq!(
            client_buttons(&mut f, id),
            vec![(button, PRESSED)],
            "{button:#x}"
        );
        release(&mut f, &FakeDevice::mouse(), button);
    }
}

/// A locked pointer cannot drag, and a late press would break hold-to-act.
#[test]
fn a_back_press_under_a_pointer_lock_reaches_the_client_at_once() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    let surface = f.client(id).state.windows[0].surface.clone();
    let _lock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_locked(),
        "precondition: the lock is active"
    );

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(client_buttons(&mut f, id), vec![(BTN_SIDE, PRESSED)]);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);
}

/// A menu holding the pointer routes the press itself, so it is never held.
#[test]
fn a_back_press_into_an_open_menu_reaches_it_at_once() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    let parent = f.client(id).state.windows[0].surface.clone();
    let popup = f.client(id).create_popup(&parent);
    let popup_surface = popup.surface.clone();
    popup.commit();
    f.roundtrip(id);
    let popup = f.client(id).popup(&popup_surface);
    popup.grab(1);
    popup.attach_new_buffer();
    popup.ack_last_and_commit();
    f.double_roundtrip(id);
    assert!(grabbed(&mut f), "precondition: the menu holds the pointer");

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(client_buttons(&mut f, id), vec![(BTN_SIDE, PRESSED)]);
}

/// A button that ran an action is still down and owns no grab; a bare drag
/// binding pressed beside it counts as unbound all the same.
#[test]
fn a_back_press_beside_a_held_action_button_reaches_the_client_at_once() {
    const ACTION_ON_RIGHT: &str = r#"
[mouse.anywhere]
"back" = "pan-viewport"

[mouse.on-window]
"mod+right" = "zoom-out"
"#;
    let (mut f, id, _) = browser(ACTION_ON_RIGHT, 1.0);
    key_press(&mut f, KEY_LEFTMETA);
    press(&mut f, &FakeDevice::mouse(), BTN_RIGHT);
    key_release(&mut f, KEY_LEFTMETA);
    assert!(!grabbed(&mut f), "precondition: the action left no grab");

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(client_buttons(&mut f, id), vec![(BTN_SIDE, PRESSED)]);
}

/// Pick mode: zoomed out past `interact_min` (default 0.5), with a second
/// window holding the keyboard so a click's focus change shows.
fn pick_mode(toml: &str) -> (Fixture, ClientId, Window) {
    let (mut f, id, browser) = browser(toml, 0.3);
    window_at(&mut f, "other", (1000, 0));
    hold_view(&mut f, 0.3);
    pointer_to(&mut f, &FakeDevice::mouse(), ON_BROWSER.into());
    assert!(f.state().pick_mode(), "precondition: pick mode");
    (f, id, browser)
}

/// Panning while zoomed out is what a Back drag is for.
#[test]
fn a_back_drag_over_a_window_pans_in_pick_mode() {
    for toml in [BACK_PANS, BACK_ADAPTIVE_PANS] {
        let (mut f, _, window) = pick_mode(toml);

        press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
        nudge(&mut f, 20.0);
        release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

        assert!((f.state().camera().x + 20.0 / 0.3).abs() < 1e-6, "{toml}");
        assert_eq!(window_pos(&mut f, &window), Point::from((0, 0)), "{toml}");
    }
}

/// A pick target takes no pointer input, so the click is the compositor's:
/// it focuses the window and neither half of it goes anywhere.
#[test]
fn a_back_click_over_a_window_in_pick_mode_focuses_it_and_sends_nothing() {
    let (mut f, id, window) = pick_mode(BACK_PANS);

    click(&mut f, BTN_SIDE);

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&window)));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
    assert!(
        !f.state().swallowed_buttons.contains(&BTN_SIDE),
        "the release drained the swallow its replayed press left"
    );
}

/// Left keeps its pick meaning in pick mode even with a bare viewport drag
/// bound to it.
const LEFT_AND_BACK_PAN: &str = r#"
[mouse.anywhere]
"left" = "pan-viewport"
"back" = "pan-viewport"
"#;

/// A left click on a pick target still centres it at full zoom.
#[test]
fn a_left_click_still_picks_in_pick_mode() {
    let (mut f, _, _) = pick_mode(LEFT_AND_BACK_PAN);

    click(&mut f, BTN_LEFT);

    assert_eq!(f.state().zoom_target(), Some(1.0), "the pick zooms in");
}

#[test]
fn a_left_drag_still_moves_the_window_in_pick_mode() {
    let (mut f, _, window) = pick_mode(LEFT_AND_BACK_PAN);

    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    // A pick's move starts where the drag left the slop, so only the second
    // motion moves the window.
    nudge(&mut f, 20.0);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);

    assert_ne!(window_pos(&mut f, &window), Point::from((0, 0)));
    assert_eq!(f.state().camera(), Point::from((0.0, 0.0)));
}

/// A 400x300 stand-in at canvas (600, 400), with the pointer resting on `at`.
fn stand_in(toml: &str, at: (f64, f64)) -> (Fixture, crate::state::SuspendedId) {
    let (mut f, _, _) = browser(toml, 1.0);
    let sid = f
        .state()
        .insert_suspended_for_test(1, (600, 400), Size::from((400, 300)), "s", "S");
    hold_view(&mut f, 1.0);
    pointer_to(&mut f, &FakeDevice::mouse(), at.into());
    (f, sid)
}

/// A stand-in swallows a bare non-left press, save a viewport drag, which
/// pans over it.
#[test]
fn a_back_drag_over_a_stand_in_pans() {
    for toml in [BACK_PANS, BACK_ADAPTIVE_PANS] {
        let (mut f, sid) = stand_in(toml, (800.0, 550.0));

        press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
        nudge(&mut f, 20.0);
        release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

        assert_eq!(f.state().camera(), Point::from((-20.0, 0.0)), "{toml}");
        f.state().dismiss_suspended(sid);
    }
}

#[test]
fn a_left_press_on_a_stand_ins_bar_still_grabs_it_at_once() {
    let (mut f, sid) = stand_in(LEFT_AND_BACK_PAN, (650.0, 388.0));

    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);

    assert!(grab_is::<MoveGrab>(&mut f));
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    f.state().dismiss_suspended(sid);
}

/// A stand-in's close button takes the press, and the window the dismissal
/// uncovers under the pointer must not get the release of it.
#[test]
fn closing_a_stand_in_over_a_window_sends_that_window_no_release() {
    let (mut f, id, _) = browser("", 1.0);
    // 400x200 over the browser's lower part: the bar's close button covers
    // x in [367, 392), y in [75, 100), on the browser's content.
    let sid = f
        .state()
        .insert_suspended_for_test(1, (0, 100), Size::from((400, 200)), "s", "S");
    hold_view(&mut f, 1.0);
    let close = Point::from((380.0, 88.0));
    assert!(
        matches!(
            f.state().decoration_under(close),
            Some((DecoTarget::Suspended(_), DecorationHit::CloseButton))
        ),
        "test setup bug: the pointer must rest on the stand-in's close button"
    );
    pointer_to(&mut f, &FakeDevice::mouse(), close);
    f.double_roundtrip(id);
    f.client(id).state.pointer_buttons.clear();

    click(&mut f, BTN_LEFT);

    assert!(
        f.state().find_suspended(sid).is_none(),
        "the close button must dismiss the stand-in"
    );
    assert_eq!(
        client_buttons(&mut f, id),
        Vec::new(),
        "the window never saw the press, so it must not get the release"
    );
}

#[test]
fn a_release_carried_off_a_server_close_button_reaches_no_window() {
    let mut f = Fixture::with_config(config(""));
    f.add_output(1, (1920, 1080));
    let (_, app) = window_at(&mut f, "app", (100, 200));
    give_ssd(&mut f, &app);
    let (other_id, _) = window_at(&mut f, "other", (700, 200));
    hold_view(&mut f, 1.0);
    let bar = f.state().config.decorations.title_bar_height as f64;
    // The close button sits 8 px in from the right edge of the bar.
    let close = Point::from((100.0 + 400.0 - 20.0, 200.0 - bar / 2.0));
    assert!(
        matches!(
            f.state().decoration_under(close),
            Some((DecoTarget::Client(_), DecorationHit::CloseButton))
        ),
        "test setup bug: the pointer must rest on the app's close button"
    );
    pointer_to(&mut f, &FakeDevice::mouse(), close);
    f.double_roundtrip(other_id);
    f.client(other_id).state.pointer_buttons.clear();

    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    pointer_to(&mut f, &FakeDevice::mouse(), Point::from((900.0, 350.0)));
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(
        client_buttons(&mut f, other_id),
        Vec::new(),
        "the other window never saw the press, so it must not get the release"
    );
}

/// A press held back when the session locks is dropped, so the release lost
/// to the lock screen leaves nothing to deliver or drag afterwards.
#[test]
fn a_back_release_lost_to_the_session_lock_delivers_nothing_later() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    let locker = f.add_client();

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    f.client(locker).lock_session();
    f.roundtrip(locker);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    f.state().unlock();
    f.pump(1);
    nudge(&mut f, 20.0);

    assert_eq!(client_buttons(&mut f, id), Vec::new());
    assert!(!grabbed(&mut f));
    assert_eq!(f.state().camera(), Point::from((0.0, 0.0)));
}

/// The client never saw the press, so a Back still held through a lock and
/// an unlock neither drags afterwards nor sends its release.
#[test]
fn a_back_press_held_through_a_session_lock_is_dropped() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    let locker = f.add_client();

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    f.client(locker).lock_session();
    f.roundtrip(locker);
    f.state().unlock();
    f.pump(1);
    nudge(&mut f, 20.0);
    assert!(!grabbed(&mut f), "no drag starts from the dropped press");
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(client_buttons(&mut f, id), Vec::new());
    assert_eq!(f.state().camera(), Point::from((0.0, 0.0)));
}

/// A release lost on some path leaves its button's entry behind. A fresh press
/// of the button means the entry is stale, so it must not take the release of
/// an ordinary click and leave that click's grab stuck.
#[test]
fn a_stale_unsent_entry_leaves_the_next_click_whole() {
    let (mut f, id, _) = browser("", 1.0);
    f.state().unsent_buttons.insert(BTN_LEFT);

    click(&mut f, BTN_LEFT);

    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_LEFT, PRESSED), (BTN_LEFT, RELEASED)]
    );
    assert!(!grabbed(&mut f), "the click's grab ended with its release");
}

/// Likewise a stale swallow, which would keep a click's release out of the
/// grab another button's click holds.
#[test]
fn a_stale_swallow_leaves_a_click_under_another_buttons_click_whole() {
    let (mut f, id, _) = browser("", 1.0);
    f.state().swallowed_buttons.insert(BTN_LEFT);

    press(&mut f, &FakeDevice::mouse(), BTN_RIGHT);
    click(&mut f, BTN_LEFT);
    release(&mut f, &FakeDevice::mouse(), BTN_RIGHT);

    assert_eq!(
        client_buttons(&mut f, id),
        vec![
            (BTN_RIGHT, PRESSED),
            (BTN_LEFT, PRESSED),
            (BTN_LEFT, RELEASED),
            (BTN_RIGHT, RELEASED),
        ]
    );
    assert!(!grabbed(&mut f));
}

/// The title bar is the compositor's: a bare left move binding does not hold
/// its press back.
#[test]
fn the_title_bar_moves_on_the_press_under_a_bare_left_move_binding() {
    let (mut f, id, window) = browser("[mouse.on-window]\n\"left\" = \"move-window\"\n", 1.0);
    f.state()
        .map_window(StageWindow::Client(window.clone()), (100, 100), true);
    hold_view(&mut f, 1.0);
    give_ssd(&mut f, &window);
    let bar = f.state().config.decorations.title_bar_height as f64;
    pointer_to(
        &mut f,
        &FakeDevice::mouse(),
        Point::from((300.0, 100.0 - bar / 2.0)),
    );

    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);

    assert!(grab_is::<MoveGrab>(&mut f));
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// What the press resolved to is kept: a modifier going down during the
/// hold neither turns the click into the modifier's binding nor stops the
/// drag.
const ALT_BACK_ZOOMS: &str = r#"
[mouse.anywhere]
"back" = "pan-viewport"
"alt+back" = "zoom-out"
"#;

#[test]
fn a_modifier_pressed_during_the_hold_leaves_the_click_alone() {
    let (mut f, id, _) = browser(ALT_BACK_ZOOMS, 1.0);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    key_press(&mut f, KEY_LEFTALT);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    key_release(&mut f, KEY_LEFTALT);

    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_SIDE, PRESSED), (BTN_SIDE, RELEASED)]
    );
    assert_eq!(f.state().zoom_target(), None, "alt+back did not run");
}

#[test]
fn a_modifier_pressed_during_the_hold_leaves_the_drag_alone() {
    let (mut f, id, _) = browser(ALT_BACK_ZOOMS, 1.0);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    key_press(&mut f, KEY_LEFTALT);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    key_release(&mut f, KEY_LEFTALT);

    assert_eq!(f.state().camera(), Point::from((-20.0, 0.0)));
    assert_eq!(f.state().zoom_target(), None, "alt+back did not run");
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// `widget` as a rule writes it: nailed to the canvas, or movable by hand.
const FIXED: &str = "true";
const MOVABLE: &str = "\"movable\"";

const MIDDLE_PANS: &str = r#"
[mouse.on-window]
"middle" = "pan-viewport"
"#;

/// `toml` with the "browser" window a widget of `kind`.
fn as_widget(toml: &str, kind: &str) -> String {
    format!("{toml}\n[[window_rules]]\napp_id = \"browser\"\nwidget = {kind}\n")
}

/// A rule pinning `app_id`'s 400x300 window to the screen as a widget of
/// `kind`.
fn pinned_widget_rule(app_id: &str, kind: &str) -> String {
    format!(
        "[[window_rules]]\napp_id = \"{app_id}\"\npinned_to_screen = true\nsize = [400, 300]\nwidget = {kind}\n"
    )
}

/// A move or resize binding has nothing to drag over a fixed widget, so its
/// press takes the unbound path at once, and the drag leaves the widget put.
#[test]
fn a_bare_move_or_resize_press_on_a_fixed_widget_reaches_it_at_once() {
    for action in ["move-window", "resize-window"] {
        let toml = format!("[mouse.on-window]\n\"middle\" = \"{action}\"\n");
        let (mut f, id, window) = browser(&as_widget(&toml, FIXED), 1.0);

        press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
        assert_eq!(
            client_buttons(&mut f, id),
            vec![(BTN_MIDDLE, PRESSED)],
            "{action}"
        );
        nudge(&mut f, 20.0);
        release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

        assert_eq!(window_pos(&mut f, &window), Point::from((0, 0)), "{action}");
        assert_eq!(
            client_buttons(&mut f, id),
            vec![(BTN_MIDDLE, PRESSED), (BTN_MIDDLE, RELEASED)],
            "{action}"
        );
    }
}

#[test]
fn a_bare_move_or_resize_click_on_a_movable_widget_reaches_it() {
    for action in ["move-window", "resize-window"] {
        let toml = format!("[mouse.on-window]\n\"middle\" = \"{action}\"\n");
        let (mut f, id, _) = browser(&as_widget(&toml, MOVABLE), 1.0);

        press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
        assert_eq!(
            client_buttons(&mut f, id),
            Vec::new(),
            "{action}: the press is held"
        );
        release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

        assert_eq!(
            client_buttons(&mut f, id),
            vec![(BTN_MIDDLE, PRESSED), (BTN_MIDDLE, RELEASED)],
            "{action}"
        );
    }
}

/// A movable widget's drag moves it from the press point, as a window's does.
#[test]
fn a_bare_move_drag_on_a_movable_widget_moves_it_the_whole_distance() {
    let (mut f, id, window) = browser(&as_widget(MIDDLE_MOVES, MOVABLE), 1.0);

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    nudge(&mut f, 3.0);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert_eq!(window_pos(&mut f, &window), Point::from((23, 0)));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
    assert!(!grabbed(&mut f));
}

/// A pan needs no window to move, so over a widget of either kind it holds
/// its press, and a click reaches the widget whole.
#[test]
fn a_bare_pan_click_on_a_widget_reaches_it() {
    for kind in [FIXED, MOVABLE] {
        let (mut f, id, _) = browser(&as_widget(MIDDLE_PANS, kind), 1.0);

        press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
        assert_eq!(
            client_buttons(&mut f, id),
            Vec::new(),
            "{kind}: the press is held"
        );
        release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

        assert_eq!(
            client_buttons(&mut f, id),
            vec![(BTN_MIDDLE, PRESSED), (BTN_MIDDLE, RELEASED)],
            "{kind}"
        );
    }
}

#[test]
fn a_bare_pan_drag_on_a_widget_pans_and_leaves_it_put() {
    for kind in [FIXED, MOVABLE] {
        let (mut f, id, window) = browser(&as_widget(MIDDLE_PANS, kind), 1.0);

        press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
        nudge(&mut f, 20.0);
        release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

        assert_eq!(f.state().camera(), Point::from((-20.0, 0.0)), "{kind}");
        assert_eq!(window_pos(&mut f, &window), Point::from((0, 0)), "{kind}");
        assert_eq!(client_buttons(&mut f, id), Vec::new(), "{kind}");
    }
}

#[test]
fn a_bare_move_click_on_a_movable_pinned_widget_reaches_it() {
    let (mut f, id, _) = pinned_by("move-window", &pinned_widget_rule("browser", MOVABLE));

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    assert_eq!(client_buttons(&mut f, id), Vec::new(), "the press is held");
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_MIDDLE, PRESSED), (BTN_MIDDLE, RELEASED)]
    );
}

#[test]
fn a_bare_move_drag_on_a_movable_pinned_widget_moves_the_pin_the_whole_distance() {
    let (mut f, id, window) = pinned_by("move-window", &pinned_widget_rule("browser", MOVABLE));
    let before = f.state().stage.pin_of(&window).unwrap().screen_pos;

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    nudge(&mut f, 3.0);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert_eq!(
        f.state().stage.pin_of(&window).unwrap().screen_pos,
        before + Point::from((23, 0))
    );
    assert_eq!(client_buttons(&mut f, id), Vec::new());
    assert!(!grabbed(&mut f));
}

#[test]
fn a_bare_move_press_on_a_fixed_pinned_widget_reaches_it_and_leaves_the_pin_put() {
    let (mut f, id, window) = pinned_by("move-window", &pinned_widget_rule("browser", FIXED));
    let before = f.state().stage.pin_of(&window).unwrap().screen_pos;

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    assert_eq!(client_buttons(&mut f, id), vec![(BTN_MIDDLE, PRESSED)]);
    nudge(&mut f, 3.0);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert_eq!(f.state().stage.pin_of(&window).unwrap().screen_pos, before);
}

/// A pan needs no pin to move, so over a pinned widget of either kind a click
/// reaches the widget whole.
#[test]
fn a_bare_pan_click_on_a_pinned_widget_reaches_it() {
    for kind in [FIXED, MOVABLE] {
        let (mut f, id, _) = pinned_by("pan-viewport", &pinned_widget_rule("browser", kind));

        press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
        assert_eq!(
            client_buttons(&mut f, id),
            Vec::new(),
            "{kind}: the press is held"
        );
        release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

        assert_eq!(
            client_buttons(&mut f, id),
            vec![(BTN_MIDDLE, PRESSED), (BTN_MIDDLE, RELEASED)],
            "{kind}"
        );
    }
}

#[test]
fn a_bare_pan_drag_on_a_pinned_widget_pans_and_leaves_the_pin_put() {
    for kind in [FIXED, MOVABLE] {
        let (mut f, id, window) = pinned_by("pan-viewport", &pinned_widget_rule("browser", kind));
        let before = f.state().stage.pin_of(&window).unwrap().screen_pos;

        press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
        nudge(&mut f, 20.0);
        release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

        assert_eq!(f.state().camera(), Point::from((-20.0, 0.0)), "{kind}");
        assert_eq!(
            f.state().stage.pin_of(&window).unwrap().screen_pos,
            before,
            "{kind}"
        );
        assert_eq!(client_buttons(&mut f, id), Vec::new(), "{kind}");
    }
}

#[test]
fn a_modifier_pan_on_a_fixed_pinned_widget_pans_at_once() {
    let bindings = "[mouse.on-window]\n\"alt+middle\" = \"pan-viewport\"\n";
    let (mut f, id, _) = pinned_with(bindings, &pinned_widget_rule("browser", FIXED));

    key_press(&mut f, KEY_LEFTALT);
    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    assert!(grab_is::<PanGrab>(&mut f), "the pan starts on the press");
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    key_release(&mut f, KEY_LEFTALT);

    assert_eq!(f.state().camera(), Point::from((-20.0, 0.0)));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// A bare left pan on a pin drawn over a canvas window's title bar is the
/// pin's: the bar behind it neither drags that window nor takes the click.
#[test]
fn a_bare_left_pan_on_a_pin_over_a_title_bar_stays_with_the_pin() {
    let bindings = "[mouse.on-window]\n\"left\" = \"pan-viewport\"\n";
    let rules = [
        pinned_widget_rule("browser", FIXED),
        pinned_widget_rule("browser", MOVABLE),
        PIN_BROWSER.to_owned(),
    ];
    for rule in rules {
        for drag in [false, true] {
            let (mut f, id, pin) = pinned_with(bindings, &rule);
            let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;
            let under_id = f.add_client();
            map_window(&mut f, under_id, "under", (400, 300));
            let under = window_by_app_id(&mut f, "under").unwrap();
            give_ssd(&mut f, &under);
            let bar = f.state().config.decorations.title_bar_height;
            let origin = site + Point::from((0, 150 + bar / 2));
            f.state().map_window(
                StageWindow::Client(under.clone()),
                canvas_loc(origin),
                false,
            );
            hold_view(&mut f, 1.0);
            let at = f.state().seat.get_pointer().unwrap().current_location();
            assert!(
                matches!(
                    f.state().decoration_under(at),
                    Some((DecoTarget::Client(w), DecorationHit::TitleBar)) if w == under
                ),
                "precondition: the title bar lies behind the pin, under the pointer"
            );
            f.client(under_id).state.pointer_buttons.clear();
            let case = format!("{rule} drag={drag}");

            press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
            if drag {
                nudge(&mut f, 20.0);
            }
            release(&mut f, &FakeDevice::mouse(), BTN_LEFT);

            assert_eq!(window_pos(&mut f, &under), origin, "{case}");
            assert_eq!(client_buttons(&mut f, under_id), Vec::new(), "{case}");
            if drag {
                assert_eq!(f.state().camera(), Point::from((-20.0, 0.0)), "{case}");
                assert_eq!(client_buttons(&mut f, id), Vec::new(), "{case}");
            } else {
                assert_eq!(
                    client_buttons(&mut f, id),
                    vec![(BTN_LEFT, PRESSED), (BTN_LEFT, RELEASED)],
                    "{case}"
                );
            }
        }
    }
}

/// The "browser" fullscreen under a bare middle move, with a "pin" window of
/// another client pinned as a widget of `kind` where fullscreen ends. The
/// pointer rests on the pin's drawn site, over the browser's restored rect.
/// Returns both clients, then the browser and the pin.
fn fullscreen_over_a_pinned_widget(kind: &str) -> (Fixture, [ClientId; 2], Window, Window) {
    let toml = format!("{MIDDLE_MOVES}\n{}", pinned_widget_rule("pin", kind));
    let (mut f, id, browser) = browser(&toml, 1.0);
    let pin_id = f.add_client();
    map_window(&mut f, pin_id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    hold_view(&mut f, 1.0);
    let site = f
        .state()
        .stage
        .pin_of(&pin)
        .expect("precondition: the rule pinned the widget")
        .screen_pos;
    f.state()
        .map_window(StageWindow::Client(browser.clone()), canvas_loc(site), true);
    let output = f.state().active_output().unwrap();
    f.state().enter_fullscreen(&browser, Some(output));
    f.double_roundtrip(id);
    assert!(
        f.state().is_fullscreen(),
        "precondition: the browser is fullscreen"
    );
    pointer_to_screen(
        &mut f,
        &FakeDevice::mouse(),
        site.to_f64() + Point::from((200.0, 150.0)),
    );
    f.client(id).state.pointer_buttons.clear();
    f.client(pin_id).state.pointer_buttons.clear();
    (f, [id, pin_id], browser, pin)
}

/// A drag leaving fullscreen resolves its move on the restored view, where a
/// movable pinned widget is drawn at the press point: the pin moves the
/// whole distance, not the window under it.
#[test]
fn a_move_drag_leaving_fullscreen_over_a_movable_pinned_widget_moves_the_pin() {
    let (mut f, clients, browser, pin) = fullscreen_over_a_pinned_widget(MOVABLE);
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    nudge(&mut f, 3.0);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert!(!f.state().is_fullscreen());
    assert_eq!(
        f.state().camera(),
        Point::from((0.0, 0.0)),
        "precondition: the restored view draws the pin over the browser"
    );
    assert_eq!(
        f.state().stage.pin_of(&pin).map(|p| p.screen_pos),
        Some(site + Point::from((23, 0)))
    );
    assert_eq!(window_pos(&mut f, &browser), site);
    for id in clients {
        assert_eq!(client_buttons(&mut f, id), Vec::new());
    }
}

/// A fixed one leaves that drag nothing to move.
#[test]
fn a_move_drag_leaving_fullscreen_over_a_fixed_pinned_widget_moves_nothing() {
    let (mut f, clients, browser, pin) = fullscreen_over_a_pinned_widget(FIXED);
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    nudge(&mut f, 3.0);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert!(!f.state().is_fullscreen(), "the drag left fullscreen");
    assert_eq!(
        f.state().camera(),
        Point::from((0.0, 0.0)),
        "precondition: the restored view draws the pin over the browser"
    );
    assert_eq!(
        f.state().stage.pin_of(&pin).map(|p| p.screen_pos),
        Some(site)
    );
    assert_eq!(window_pos(&mut f, &browser), site);
    for id in clients {
        assert_eq!(client_buttons(&mut f, id), Vec::new());
    }
}

/// Below `interact_min` a widget is no pick target, so a bare pan's click
/// reaches it as at full zoom.
#[test]
fn a_bare_pan_click_on_a_widget_reaches_it_in_pick_mode() {
    const MIDDLE_PANS_ANYWHERE: &str = "[mouse.anywhere]\n\"middle\" = \"pan-viewport\"\n";
    for kind in [FIXED, MOVABLE] {
        let (mut f, id, _) = pick_mode(&as_widget(MIDDLE_PANS_ANYWHERE, kind));

        press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
        assert_eq!(
            client_buttons(&mut f, id),
            Vec::new(),
            "{kind}: the press is held"
        );
        release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

        assert_eq!(
            client_buttons(&mut f, id),
            vec![(BTN_MIDDLE, PRESSED), (BTN_MIDDLE, RELEASED)],
            "{kind}"
        );
    }
}

/// Map and click a 200x150 layer centred on the output that takes the keyboard
/// on demand, and return the keyboard's holder: the layer.
fn focus_an_on_demand_layer(f: &mut Fixture) -> Option<WlSurface> {
    let id = f.add_client();
    let created = f.client(id).create_layer(None, Layer::Top, "widget");
    let surface = created.surface.clone();
    created.set_configure_props(LayerConfigureProps {
        size: Some((200, 150)),
        kb_interactivity: Some(KeyboardInteractivity::OnDemand),
        ..Default::default()
    });
    created.commit();
    f.roundtrip(id);
    let layer = f.client(id).layer(&surface);
    layer.set_size(200, 150);
    layer.attach_new_buffer();
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    pointer_to_screen(f, &FakeDevice::mouse(), Point::from((960.0, 540.0)));
    click(f, BTN_LEFT);
    let layer = f.state().space.outputs().find_map(|output| {
        smithay::desktop::layer_map_for_output(output)
            .layers()
            .find(|l| l.namespace() == "widget")
            .map(|l| l.wl_surface().clone())
    });
    let focus = keyboard_focus(f);
    assert!(
        layer.is_some() && focus == layer,
        "precondition: the layer holds the keyboard"
    );
    focus
}

/// The window a held move binding resolved to closes during the hold: the
/// drag has nothing to start and focuses nothing in the dead window's name,
/// and the window now under the pointer gets no release for a press it never
/// saw.
#[test]
fn a_window_closed_during_the_hold_starts_no_drag_and_gets_no_release() {
    let mut f = Fixture::with_config(config(MIDDLE_MOVES));
    f.add_output(1, (1920, 1080));
    let (under_id, under) = window_at(&mut f, "under", (0, 0));
    let (doomed_id, _) = window_at(&mut f, "doomed", (0, 0));
    hold_view(&mut f, 1.0);
    // Window focus off the doomed window, whose close hands it on by itself.
    let serial = SERIAL_COUNTER.next_serial();
    f.state()
        .set_window_focus(Some(FocusTarget(server_surface(&under))), serial);
    let keyboard = focus_an_on_demand_layer(&mut f);
    pointer_to(&mut f, &FakeDevice::mouse(), ON_BROWSER.into());
    f.double_roundtrip(under_id);
    f.client(under_id).state.pointer_buttons.clear();

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    let doomed = f.client(doomed_id).state.windows[0].surface.clone();
    f.client(doomed_id).window(&doomed).destroy();
    f.double_roundtrip(doomed_id);
    nudge(&mut f, 20.0);
    assert!(!grabbed(&mut f), "no drag starts for a closed window");
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert_eq!(client_buttons(&mut f, under_id), Vec::new());
    assert_eq!(window_pos(&mut f, &under), Point::from((0, 0)));
    assert_eq!(keyboard_focus(&mut f), keyboard);
}

/// The click belongs to the window the press landed on: a window that maps
/// under the resting pointer meanwhile never saw the press and takes no click,
/// as it cannot on bare canvas.
#[test]
fn a_window_mapping_under_the_resting_pointer_during_the_hold_gets_no_click() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    let (dialog_id, _) = window_at(&mut f, "dialog", (0, 0));
    hold_view(&mut f, 1.0);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(client_buttons(&mut f, dialog_id), Vec::new(), "the dialog");
    assert_eq!(client_buttons(&mut f, id), Vec::new(), "the browser");
}

/// Likewise when the window pressed closes and another lies beneath it.
#[test]
fn a_window_closing_during_the_hold_leaves_the_window_beneath_no_click() {
    let mut f = Fixture::with_config(config(BACK_PANS));
    f.add_output(1, (1920, 1080));
    let (under_id, _) = window_at(&mut f, "under", (0, 0));
    let (doomed_id, _) = window_at(&mut f, "doomed", (0, 0));
    hold_view(&mut f, 1.0);
    pointer_to(&mut f, &FakeDevice::mouse(), ON_BROWSER.into());
    f.double_roundtrip(under_id);
    f.client(under_id).state.pointer_buttons.clear();

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    let doomed = f.client(doomed_id).state.windows[0].surface.clone();
    f.client(doomed_id).window(&doomed).destroy();
    f.double_roundtrip(doomed_id);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(client_buttons(&mut f, under_id), Vec::new());
}

/// A pointer that moves onto another surface of the same window, inside the
/// slop, still clicks that window.
#[test]
fn a_click_whose_pointer_crosses_to_a_subsurface_of_the_window_inside_the_slop_arrives() {
    let (mut f, id, window) = browser(BACK_PANS, 1.0);
    let parent = f.client(id).state.windows[0].surface.clone();
    f.client(id)
        .create_subsurface(&parent, (102, 0), (200, 150));
    f.double_roundtrip(id);
    f.client(id).state.pointer_buttons.clear();

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    nudge(&mut f, 4.0);
    assert_ne!(
        pointer_focus(&mut f),
        Some(server_surface(&window)),
        "precondition: the pointer is on the subsurface"
    );
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_SIDE, PRESSED), (BTN_SIDE, RELEASED)]
    );
}

/// A second button bound bare goes down while Back is held: Back's click is
/// delivered first, and the second press counts as unbound beside it.
#[test]
fn a_second_bare_drag_press_keeps_both_click_pairs_in_order() {
    const BOTH_BOUND: &str = r#"
[mouse.anywhere]
"back" = "pan-viewport"

[mouse.on-window]
"middle" = "move-window"
"#;
    let (mut f, id, window) = browser(BOTH_BOUND, 1.0);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(
        client_buttons(&mut f, id),
        vec![
            (BTN_SIDE, PRESSED),
            (BTN_MIDDLE, PRESSED),
            (BTN_MIDDLE, RELEASED),
            (BTN_SIDE, RELEASED),
        ]
    );
    assert_eq!(window_pos(&mut f, &window), Point::from((0, 0)));
}

/// Two outputs side by side, the "browser" window under the pointer on the
/// first and a "neighbour" window covering the top-left of the second's view.
fn two_outputs() -> (Fixture, ClientId, ClientId) {
    let mut f = Fixture::with_config(config(BACK_PANS));
    f.add_output(1, (1920, 1080));
    let second = f.add_output(2, (1920, 1080));
    let camera = crate::state::output_state(&second).camera;
    let (neighbour_id, _) = window_at(
        &mut f,
        "neighbour",
        (camera.x.round() as i32, camera.y.round() as i32),
    );
    let (id, _) = window_at(&mut f, "browser", (0, 0));
    hold_view(&mut f, 1.0);
    pointer_to(&mut f, &FakeDevice::mouse(), ON_BROWSER.into());
    f.double_roundtrip(id);
    f.client(id).state.pointer_buttons.clear();
    (f, id, neighbour_id)
}

fn cross_to_neighbour(f: &mut Fixture, neighbour_id: ClientId) {
    nudge(f, 1900.0);
    f.double_roundtrip(neighbour_id);
    assert!(
        f.client(neighbour_id).state.pointer_enter_serial.is_some(),
        "precondition: the pointer rests on the neighbour"
    );
    f.client(neighbour_id).state.pointer_buttons.clear();
}

/// A held press does not follow the pointer to another output: its drag does
/// not start there, and its click reaches neither window.
#[test]
fn a_back_click_ending_on_another_output_reaches_no_window() {
    let (mut f, id, neighbour_id) = two_outputs();

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    cross_to_neighbour(&mut f, neighbour_id);
    assert!(!grabbed(&mut f), "no drag starts across outputs");
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(client_buttons(&mut f, id), Vec::new());
    assert_eq!(client_buttons(&mut f, neighbour_id), Vec::new());
}

/// The dropped press's release must go nowhere even though the neighbour's
/// own click holds the pointer by then and would forward it.
#[test]
fn a_dropped_back_press_sends_no_release_through_another_buttons_click() {
    let (mut f, id, neighbour_id) = two_outputs();

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    cross_to_neighbour(&mut f, neighbour_id);
    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(
        client_buttons(&mut f, neighbour_id),
        vec![(BTN_LEFT, PRESSED), (BTN_LEFT, RELEASED)]
    );
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// Ctrl+Alt+F1, which xkb turns into XF86Switch_VT_1. No release follows for
/// any of the three.
fn switch_vt(f: &mut Fixture) {
    key_press(f, KEY_LEFTCTRL);
    key_press(f, KEY_LEFTALT);
    key_press(f, KEY_F1);
}

/// The releases of buttons still down at a VT switch arrive after the switch
/// reset held input, and a held-back press's release still has to go nowhere.
#[test]
fn a_back_press_held_across_a_vt_switch_sends_no_release() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    switch_vt(&mut f);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// Likewise for a held-back press already dropped before the switch.
#[test]
fn a_dropped_back_press_sends_no_release_after_a_vt_switch() {
    let (mut f, id, neighbour_id) = two_outputs();

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    cross_to_neighbour(&mut f, neighbour_id);
    click(&mut f, BTN_LEFT);
    switch_vt(&mut f);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(
        client_buttons(&mut f, neighbour_id),
        vec![(BTN_LEFT, PRESSED), (BTN_LEFT, RELEASED)]
    );
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

fn drain(f: &mut Fixture, batch: Vec<InputEvent<FakeInput>>) {
    f.state().process_input_batch::<FakeInput>(batch, |_, _| {});
}

fn removed(device: &FakeDevice) -> InputEvent<FakeInput> {
    InputEvent::DeviceRemoved {
        device: device.clone(),
    }
}

/// A VT switch the compositor did not start revokes the mouse: libinput posts
/// the release of the button still down ahead of the mouse's removal. No one
/// lifted it, so nothing goes out, and nothing is left to spoil the next click.
#[test]
fn a_back_release_drained_with_its_mouses_removal_sends_nothing_and_the_next_click_is_whole() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    let mouse = FakeDevice::mouse();

    press(&mut f, &mouse, BTN_SIDE);
    drain(
        &mut f,
        vec![
            button_event(&mouse, BTN_SIDE, ButtonState::Released),
            removed(&mouse),
        ],
    );
    assert_eq!(
        client_buttons(&mut f, id),
        Vec::new(),
        "the revoked press goes nowhere"
    );
    click(&mut f, BTN_SIDE);

    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_SIDE, PRESSED), (BTN_SIDE, RELEASED)]
    );
}

#[test]
fn a_back_release_with_motion_before_its_mouses_removal_neither_clicks_nor_drags() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    let mouse = FakeDevice::mouse();

    press(&mut f, &mouse, BTN_SIDE);
    drain(
        &mut f,
        vec![
            button_event(&mouse, BTN_SIDE, ButtonState::Released),
            relative_motion_event(&mouse, Point::from((20.0, 0.0))),
            removed(&mouse),
        ],
    );

    assert_eq!(client_buttons(&mut f, id), Vec::new());
    assert!(!grabbed(&mut f));
    assert_eq!(f.state().camera(), Point::from((0.0, 0.0)));
}

/// The press is held only partway through the drain, so the release is
/// judged when it is reached.
#[test]
fn a_whole_back_click_drained_with_its_mouses_removal_sends_nothing() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    let mouse = FakeDevice::mouse();

    drain(
        &mut f,
        vec![
            button_event(&mouse, BTN_SIDE, ButtonState::Pressed),
            button_event(&mouse, BTN_SIDE, ButtonState::Released),
            removed(&mouse),
        ],
    );

    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

#[test]
fn a_back_release_drained_with_another_devices_removal_still_clicks() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    let mouse = FakeDevice::mouse();

    press(&mut f, &mouse, BTN_SIDE);
    drain(
        &mut f,
        vec![
            button_event(&mouse, BTN_SIDE, ButtonState::Released),
            removed(&FakeDevice::touchpad()),
        ],
    );

    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_SIDE, PRESSED), (BTN_SIDE, RELEASED)]
    );
}

#[test]
fn a_back_release_drained_alone_still_clicks() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    let mouse = FakeDevice::mouse();

    press(&mut f, &mouse, BTN_SIDE);
    drain(
        &mut f,
        vec![button_event(&mouse, BTN_SIDE, ButtonState::Released)],
    );

    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_SIDE, PRESSED), (BTN_SIDE, RELEASED)]
    );
}

#[test]
fn a_back_drag_released_with_its_mouses_removal_ends_and_sends_nothing() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    let mouse = FakeDevice::mouse();

    press(&mut f, &mouse, BTN_SIDE);
    nudge(&mut f, 20.0);
    assert!(grab_is::<PanGrab>(&mut f), "precondition: the drag started");
    drain(
        &mut f,
        vec![
            button_event(&mouse, BTN_SIDE, ButtonState::Released),
            removed(&mouse),
        ],
    );

    assert!(!grabbed(&mut f));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// Only a removal still to come counts: a mouse replugged and then clicked
/// within one drain clicks whole.
#[test]
fn a_back_click_after_its_mouses_replug_in_the_same_drain_reaches_the_client() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    let mouse = FakeDevice::mouse();

    drain(
        &mut f,
        vec![
            removed(&mouse),
            InputEvent::DeviceAdded {
                device: mouse.clone(),
            },
            button_event(&mouse, BTN_SIDE, ButtonState::Pressed),
            button_event(&mouse, BTN_SIDE, ButtonState::Released),
        ],
    );

    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_SIDE, PRESSED), (BTN_SIDE, RELEASED)]
    );
}

/// Only the held button's own release counts: another button lifting as its
/// device goes leaves Back held, to click when it lifts.
#[test]
fn another_buttons_release_drained_with_its_devices_removal_leaves_the_back_click_whole() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);
    let touchpad = FakeDevice::touchpad();

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    drain(
        &mut f,
        vec![
            button_event(&touchpad, BTN_LEFT, ButtonState::Released),
            removed(&touchpad),
        ],
    );
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    let back: Vec<_> = client_buttons(&mut f, id)
        .into_iter()
        .filter(|&(button, _)| button == BTN_SIDE)
        .collect();
    assert_eq!(back, vec![(BTN_SIDE, PRESSED), (BTN_SIDE, RELEASED)]);
}

/// Middle pastes. A plain mouse's middle click waits for no swipe, so flushing
/// that buffer must find nothing either.
#[test]
fn a_middle_release_drained_with_its_mouses_removal_pastes_nothing() {
    let (mut f, id, _) = browser(MIDDLE_PANS, 1.0);
    let mouse = FakeDevice::mouse();

    press(&mut f, &mouse, BTN_MIDDLE);
    drain(
        &mut f,
        vec![
            button_event(&mouse, BTN_MIDDLE, ButtonState::Released),
            removed(&mouse),
        ],
    );
    f.state().flush_pending_middle_click();

    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// A client going fullscreen during the hold leaves it again on the drag,
/// which then pans from the restored camera.
#[test]
fn a_window_going_fullscreen_during_the_hold_leaves_it_on_the_drag() {
    let (mut f, id, window) = browser(BACK_PANS, 1.0);
    let camera = f.state().camera();

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    let output = f.state().active_output().unwrap();
    f.state().enter_fullscreen(&window, Some(output));
    f.double_roundtrip(id);
    nudge(&mut f, 20.0);
    assert!(!f.state().is_fullscreen());
    assert!(grab_is::<PanGrab>(&mut f));
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(f.state().camera(), camera - Point::from((20.0, 0.0)));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// A pointer lock taken during the hold turns the drag off, as it would have
/// at the press; the release still delivers the click. Reached by absolute
/// motion, which a lock does not stop at the door.
#[test]
fn a_pointer_lock_taken_during_the_hold_stops_the_drag() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    let surface = f.client(id).state.windows[0].surface.clone();
    let _lock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_locked(),
        "precondition: the lock is active"
    );
    pointer_to_screen(&mut f, &FakeDevice::mouse(), Point::from((130.0, 70.0)));
    assert!(!grabbed(&mut f), "no drag starts under a lock");
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(f.state().camera(), Point::from((0.0, 0.0)));
    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_SIDE, PRESSED), (BTN_SIDE, RELEASED)]
    );
}

/// A trackpad move takes the pointer during the hold: the mouse drag does not
/// replace it, and the Back release neither delivers a click under it nor
/// ends it.
#[test]
fn a_gesture_move_taking_the_pointer_during_the_hold_keeps_it() {
    let (mut f, id, _) = browser(BACK_PANS, 1.0);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    assert!(
        f.state().try_start_gesture_move(ON_BROWSER.into(), false),
        "precondition: the gesture took the window"
    );
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert!(grab_is::<MoveGrab>(&mut f), "the gesture still holds it");
    assert_eq!(f.state().camera(), Point::from((0.0, 0.0)));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
    end_grab(&mut f);
}

/// A trackpad's middle click may be the tap before a three-finger swipe. With
/// a bare middle drag binding it is still held back, and its click replays
/// into that buffer, so it ends as a paste once the buffer gives up waiting.
#[test]
fn a_touchpad_middle_tap_on_a_bare_middle_binding_still_pastes() {
    let (mut f, id, _) = browser(MIDDLE_MOVES, 1.0);
    let touchpad = FakeDevice::touchpad();

    press(&mut f, &touchpad, BTN_MIDDLE);
    release(&mut f, &touchpad, BTN_MIDDLE);
    assert_eq!(
        client_buttons(&mut f, id),
        Vec::new(),
        "the tap waits for a swipe"
    );
    // What the buffer's timer runs once no swipe came.
    f.state().flush_pending_middle_click();

    assert_eq!(
        client_buttons(&mut f, id),
        vec![(BTN_MIDDLE, PRESSED), (BTN_MIDDLE, RELEASED)]
    );
}

const PIN_BROWSER: &str = r#"
[[window_rules]]
app_id = "browser"
pinned_to_screen = true
size = [400, 300]
"#;

/// The "browser" window pinned to the screen, with the pointer resting on it.
fn pinned(binding: &str) -> (Fixture, ClientId, Window) {
    pinned_by(binding, PIN_BROWSER)
}

/// [`pinned`], with `rule` pinning the window.
fn pinned_by(binding: &str, rule: &str) -> (Fixture, ClientId, Window) {
    pinned_with(
        &format!("[mouse.on-window]\n\"middle\" = \"{binding}\"\n"),
        rule,
    )
}

/// [`pinned_by`], with `bindings` as the whole binding TOML.
fn pinned_with(bindings: &str, rule: &str) -> (Fixture, ClientId, Window) {
    let toml = format!("{bindings}{rule}");
    let mut f = Fixture::with_config(config(&toml));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "browser", (400, 300));
    let window = window_by_app_id(&mut f, "browser").unwrap();
    hold_view(&mut f, 1.0);
    let site = f.state().stage.pin_of(&window).expect("pinned").screen_pos;
    pointer_to_screen(
        &mut f,
        &FakeDevice::mouse(),
        Point::from((site.x as f64 + 200.0, site.y as f64 + 150.0)),
    );
    f.double_roundtrip(id);
    f.client(id).state.pointer_buttons.clear();
    (f, id, window)
}

/// A pinned window's own move and resize arms hold the press back too.
#[test]
fn a_bare_drag_bindings_click_on_a_pinned_window_reaches_it() {
    for action in ["move-window", "resize-window"] {
        let (mut f, id, _) = pinned(action);

        click(&mut f, BTN_MIDDLE);

        assert_eq!(
            client_buttons(&mut f, id),
            vec![(BTN_MIDDLE, PRESSED), (BTN_MIDDLE, RELEASED)],
            "{action}"
        );
    }
}

/// The pinned move starts from the press point as the canvas one does.
#[test]
fn a_bare_move_drag_on_a_pinned_window_moves_the_pin_the_whole_distance() {
    let (mut f, id, window) = pinned("move-window");
    let before = f.state().stage.pin_of(&window).unwrap().screen_pos;

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    nudge(&mut f, 3.0);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert_eq!(
        f.state().stage.pin_of(&window).unwrap().screen_pos,
        before + Point::from((23, 0))
    );
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// A pin dropped during the hold leaves the screen-space move nothing to
/// move: no grab starts, the window is neither raised nor focused for a drag
/// that never happens, and its release goes nowhere.
#[test]
fn a_window_unpinned_during_the_hold_starts_no_drag_and_takes_no_focus() {
    let (mut f, id, window) = pinned("move-window");
    let (_, other) = window_at(&mut f, "other", (-2000, -2000));
    hold_view(&mut f, 1.0);
    let focus = Some(server_surface(&other));
    assert_eq!(keyboard_focus(&mut f), focus, "precondition");

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    f.state().unpin_window(&window, false);
    nudge(&mut f, 20.0);
    assert!(!grabbed(&mut f), "no drag starts for a pin that is gone");
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert_eq!(keyboard_focus(&mut f), focus);
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// A pin taken during the hold puts the window in screen space, where a
/// canvas move would fight the pin.
#[test]
fn a_window_pinned_during_the_hold_starts_no_canvas_drag() {
    let (mut f, id, window) = browser(MIDDLE_MOVES, 1.0);

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    f.state().pin_window(&window).unwrap();
    nudge(&mut f, 20.0);
    assert!(
        !grabbed(&mut f),
        "no canvas drag starts for a pinned window"
    );
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// Where the pointer rests on the fullscreen "browser" window, in screen
/// coordinates. The client never commits the fullscreen size, so the window
/// keeps its 400x300 at the camera origin.
const ON_FULLSCREEN: (f64, f64) = (100.0, 75.0);

/// `browser` with the window fullscreen and the pointer resting on it.
/// Fullscreen parks the view at zoom 1; its exit restores `zoom`.
fn fullscreen_browser(toml: &str, zoom: f64) -> (Fixture, ClientId, Window) {
    let (mut f, id, window) = browser(toml, zoom);
    let output = f.state().active_output().unwrap();
    f.state().enter_fullscreen(&window, Some(output));
    f.double_roundtrip(id);
    pointer_to_screen(&mut f, &FakeDevice::mouse(), ON_FULLSCREEN.into());
    f.client(id).state.pointer_buttons.clear();
    (f, id, window)
}

/// The pan runs from the view the drag restored, zoomed out to 0.5, where
/// the 20 px travelled are 40 canvas units, not from the parked one at zoom 1.
#[test]
fn a_back_drag_on_a_fullscreen_window_leaves_it_and_pans_the_restored_view() {
    let (mut f, id, _) = fullscreen_browser(BACK_PANS, 0.5);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert!(!f.state().is_fullscreen());
    assert_eq!(f.state().camera(), Point::from((-40.0, 0.0)));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// Likewise when the drag arrives as absolute motion, which has a handler of
/// its own.
#[test]
fn a_back_drag_by_absolute_motion_on_a_fullscreen_window_pans_the_restored_view() {
    let (mut f, id, _) = fullscreen_browser(BACK_PANS, 0.5);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    pointer_to_screen(&mut f, &FakeDevice::mouse(), Point::from((120.0, 75.0)));
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert!(!f.state().is_fullscreen());
    assert_eq!(f.state().camera(), Point::from((-40.0, 0.0)));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// A pen drags a fullscreen window's view like a mouse, and the tablet stream
/// reads the pen through the restored zoom-0.5 view, not the parked one, as
/// it stood before this motion's own pan.
#[test]
fn a_pen_drag_on_a_fullscreen_window_reports_the_pen_in_the_restored_view() {
    let (mut f, id, _) = fullscreen_browser("[mouse.anywhere]\n\"left\" = \"pan-viewport\"\n", 0.5);
    f.client(id).get_tablet_seat();
    f.double_roundtrip(id);
    let pen = FakeDevice::tablet();
    tablet_added(&mut f, &pen);
    let at = Point::from(ON_FULLSCREEN);
    pen_proximity_in_screen(&mut f, &pen, at);
    pen_to_screen_with(&mut f, &pen, at, FakeTabletAxes::default());

    pen_tip_down(&mut f, &pen);
    let dragged_to = at + Point::from((20.0, 0.0));
    pen_to_screen_with(&mut f, &pen, dragged_to, FakeTabletAxes::default());
    pen_tip_up(&mut f, &pen);

    assert!(!f.state().is_fullscreen());
    assert_eq!(f.state().camera(), Point::from((-40.0, 0.0)));
    f.double_roundtrip(id);
    let last_motion = f
        .client(id)
        .drain_tablet_tool_events()
        .into_iter()
        .rev()
        .find(|e| matches!(e, TabletToolEvent::Motion { .. }));
    assert_eq!(
        last_motion,
        Some(TabletToolEvent::Motion { x: 240.0, y: 150.0 })
    );
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

#[test]
fn a_bare_move_drag_on_a_fullscreen_window_leaves_it_and_moves_the_window() {
    let (mut f, id, window) = fullscreen_browser(MIDDLE_MOVES, 1.0);

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    nudge(&mut f, 3.0);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert!(!f.state().is_fullscreen());
    assert_eq!(window_pos(&mut f, &window), Point::from((23, 0)));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// A modifier binding is no click of the app's, so over a fullscreen window
/// it leaves fullscreen on the press and its drag starts at once.
#[test]
fn a_mod_back_press_on_a_fullscreen_window_leaves_it_and_pans_at_once() {
    let (mut f, id, _) =
        fullscreen_browser("[mouse.anywhere]\n\"mod+back\" = \"pan-viewport\"\n", 1.0);
    key_press(&mut f, KEY_LEFTMETA);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    assert!(!f.state().is_fullscreen(), "the press left fullscreen");
    assert!(grab_is::<PanGrab>(&mut f), "the pan started on the press");
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    key_release(&mut f, KEY_LEFTMETA);

    assert_eq!(f.state().camera(), Point::from((-20.0, 0.0)));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

#[test]
fn a_fullscreen_window_claiming_back_gets_the_press_at_once() {
    let (mut f, id, _) = fullscreen_browser(BROWSER_CLAIMS_BACK, 1.0);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(client_buttons(&mut f, id), vec![(BTN_SIDE, PRESSED)]);
    assert!(f.state().is_fullscreen());
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);
}

/// A game locks the pointer in fullscreen, where a late press would break its
/// hold-to-act as anywhere else.
#[test]
fn a_back_press_on_a_locked_fullscreen_window_reaches_it_at_once() {
    let (mut f, id, _) = fullscreen_browser(BACK_PANS, 1.0);
    let surface = f.client(id).state.windows[0].surface.clone();
    let _lock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_locked(),
        "precondition: the lock is active"
    );

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(client_buttons(&mut f, id), vec![(BTN_SIDE, PRESSED)]);
    assert!(f.state().is_fullscreen());
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);
}

/// A 400x300 Overlay layer, the one layer drawn over a fullscreen window,
/// centred on the output and owned by a client of its own, with the pointer
/// resting on it.
fn overlay_under_pointer(f: &mut Fixture) -> ClientId {
    let id = f.add_client();
    let created = f.client(id).create_layer(None, Layer::Overlay, "osd");
    let surface = created.surface.clone();
    created.set_configure_props(LayerConfigureProps {
        size: Some((400, 300)),
        ..Default::default()
    });
    created.commit();
    f.roundtrip(id);
    let layer = f.client(id).layer(&surface);
    layer.set_size(400, 300);
    layer.attach_new_buffer();
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    pointer_to_screen(f, &FakeDevice::mouse(), Point::from((960.0, 540.0)));
    assert!(
        f.state().pointer_over.is_layer(),
        "precondition: the pointer rests on the overlay"
    );
    id
}

#[test]
fn a_back_click_on_an_overlay_over_a_fullscreen_window_reaches_the_overlay() {
    let (mut f, id, _) = fullscreen_browser(BACK_PANS, 1.0);
    let overlay = overlay_under_pointer(&mut f);

    click(&mut f, BTN_SIDE);

    assert_eq!(
        client_buttons(&mut f, overlay),
        vec![(BTN_SIDE, PRESSED), (BTN_SIDE, RELEASED)]
    );
    assert_eq!(client_buttons(&mut f, id), Vec::new());
    assert!(f.state().is_fullscreen());
}

#[test]
fn a_back_drag_on_an_overlay_over_a_fullscreen_window_leaves_it_and_pans() {
    let (mut f, _, _) = fullscreen_browser(BACK_PANS, 1.0);
    let overlay = overlay_under_pointer(&mut f);

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert!(!f.state().is_fullscreen());
    assert_eq!(f.state().camera(), Point::from((-20.0, 0.0)));
    assert_eq!(client_buttons(&mut f, overlay), Vec::new());
}

/// The exit pins a window pinned before it went fullscreen again, so the
/// drag moves the pin, not the canvas window drawn under it.
#[test]
fn a_move_drag_on_a_fullscreen_window_pinned_before_moves_the_pin() {
    let (mut f, id, window) = browser(MIDDLE_MOVES, 1.0);
    let (under_id, under) = window_at(&mut f, "under", (0, 0));
    hold_view(&mut f, 1.0);
    f.state().pin_window(&window).unwrap();
    let site = f.state().stage.pin_of(&window).unwrap().screen_pos;
    let output = f.state().active_output().unwrap();
    f.state().enter_fullscreen(&window, Some(output));
    f.double_roundtrip(id);
    pointer_to_screen(&mut f, &FakeDevice::mouse(), ON_FULLSCREEN.into());
    f.client(id).state.pointer_buttons.clear();

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    nudge(&mut f, 3.0);
    nudge(&mut f, 20.0);
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert!(!f.state().is_fullscreen());
    assert_eq!(
        f.state().stage.pin_of(&window).map(|pin| pin.screen_pos),
        Some(site + Point::from((23, 0)))
    );
    assert_eq!(window_pos(&mut f, &under), Point::from((0, 0)));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
    assert_eq!(client_buttons(&mut f, under_id), Vec::new());
}

/// The fullscreen window a bare move pressed on closes during the hold, which
/// restores the view. The drag must not take the window the restored canvas
/// shows under the press point, which was never pressed on.
#[test]
fn a_fullscreen_window_closed_during_the_hold_starts_no_drag() {
    let (mut f, id, window) = browser(MIDDLE_MOVES, 1.0);
    let (under_id, under) = window_at(&mut f, "under", (0, 0));
    hold_view(&mut f, 1.0);
    let output = f.state().active_output().unwrap();
    f.state().enter_fullscreen(&window, Some(output));
    f.double_roundtrip(id);
    pointer_to_screen(&mut f, &FakeDevice::mouse(), ON_FULLSCREEN.into());
    f.client(id).state.pointer_buttons.clear();

    press(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);
    let surface = f.client(id).state.windows[0].surface.clone();
    f.client(id).window(&surface).destroy();
    f.double_roundtrip(id);
    assert!(
        !f.state().is_fullscreen(),
        "precondition: the close restored the view"
    );
    nudge(&mut f, 20.0);
    assert!(!grabbed(&mut f), "no drag starts for a closed window");
    release(&mut f, &FakeDevice::mouse(), BTN_MIDDLE);

    assert_eq!(window_pos(&mut f, &under), Point::from((0, 0)));
    assert_eq!(client_buttons(&mut f, under_id), Vec::new());
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}

/// A pan held from a fullscreen window is no press on empty canvas, so it
/// never clears the keyboard focus. The output's edge can stop a drag past
/// the slop inside the pan's own click distance, where such a press would.
#[test]
fn a_back_drag_off_a_fullscreen_window_stopped_by_the_output_edge_keeps_its_focus() {
    let (mut f, id, window) = fullscreen_browser(BACK_PANS, 1.0);
    let surface = f.client(id).state.windows[0].surface.clone();
    adopt_last_configure(&mut f, id, &surface);
    pointer_to_screen(&mut f, &FakeDevice::mouse(), Point::from((1914.5, 75.0)));
    f.client(id).state.pointer_buttons.clear();
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&window)),
        "precondition: the fullscreen window holds the keyboard"
    );

    press(&mut f, &FakeDevice::mouse(), BTN_SIDE);
    // 5.1 px out, past the slop; the pan stops at the last pixel column,
    // 4.5 px out.
    pointer_to_screen(&mut f, &FakeDevice::mouse(), Point::from((1919.6, 75.0)));
    assert!(grab_is::<PanGrab>(&mut f), "precondition: the drag started");
    release(&mut f, &FakeDevice::mouse(), BTN_SIDE);

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&window)));
    assert_eq!(client_buttons(&mut f, id), Vec::new());
}
