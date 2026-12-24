//! Graphics-tablet (`wp_tablet_manager_v2`) input. A pen drives the seat
//! pointer — cursor, hover focus, hot corners, click-to-focus and the grabs
//! all run off it, so server-side decorations and legacy apps keep working —
//! but the client under the pen gets one stream of input: tablet-v2 plus
//! `wl_pointer` enter and leave when it has the tool bound, the emulated
//! `wl_pointer` otherwise. Most of what follows asserts on pointer-side
//! bookkeeping rather than tablet-v2 wire traffic.
//!
//! The per-device output resolver is shared with touch
//! (`DriftWm::touch_output_for_device`); the fake reports no libinput device,
//! so resolution falls through to the config override or the first output.

use smithay::input::pointer::CursorImageStatus;
use smithay::input::tablet::{TabletSeatHandler, TabletSeatTrait};
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::xdg_toplevel::ResizeEdge;
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use driftwm::canvas::CanvasLoc;
use driftwm::config::{Action, BTN_LEFT, BTN_RIGHT, Direction};

use crate::input::PointerGrabKind;
use crate::state::StageWindow;

use super::client::{
    ClientId, DataDeviceEvent, LayerConfigureProps, PointerLog, PointerLogEvent, TabletEvent,
    TabletToolEvent,
};
use super::input_backend::{
    FakeDevice, FakeTabletAxes, fake_tool, key_press, key_release, pen_proximity_in,
    pen_proximity_in_screen, pen_proximity_out, pen_tip_down, pen_tip_up, pen_to,
    pen_to_screen_with, pen_to_with, pointer_relative_motion, pointer_to, press, release,
    tablet_added, tablet_removed, touch_down, trackpad_scroll,
};
use super::popups::grow_popup;
use super::{
    Fixture, PositionOfI32, config, first_popup_surface, keyboard_focus, map_popup, map_top_layer,
    map_window, pointer_focus, server_surface, to_canvas, window_by_app_id,
};

/// evdev code of the left Super key, the default `mod_key`.
const KEY_LEFTMETA: u32 = 125;

/// A registered pen in proximity — the state every scenario below starts from.
fn pen_in_proximity(f: &mut Fixture, at: Point<f64, Logical>) -> FakeDevice {
    let device = FakeDevice::tablet();
    tablet_added(f, &device);
    pen_proximity_in(f, &device, at);
    device
}

#[test]
fn pen_motion_moves_the_pointer() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    // Pinned so the expected canvas point is hand-computed rather than run back
    // through the inverse of the mapping under test: at zoom 1 a screen point
    // lands on `screen + camera`.
    f.state().set_camera(Point::from((-100.0, -50.0)));
    let device = FakeDevice::tablet();
    tablet_added(&mut f, &device);

    let screen = Point::from((500.0, 400.0));
    pen_proximity_in_screen(&mut f, &device, screen);
    pen_to_screen_with(&mut f, &device, screen, FakeTabletAxes::default());

    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        Point::from((400.0, 350.0)),
        "a pen in proximity drives the same seat pointer legacy apps read"
    );
}

#[test]
fn pen_motion_still_drives_the_pointer_before_the_tablet_registers() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let device = FakeDevice::tablet();
    let at = Point::from((40.0, -20.0));

    // No `tablet_added`, so the tablet-v2 half of the handler finds no tablet
    // to forward to.
    pen_to(&mut f, &device, at);

    // The pointer half runs first and unconditionally, so a missed registration
    // degrades to pointer-only input rather than to a dead pen.
    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        at,
        "the pointer half of a pen motion must not depend on tablet registration"
    );
}

#[test]
fn pen_tip_down_focuses_the_window_under_it() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pen-target", (400, 300));
    let window = window_by_app_id(&mut f, "pen-target").expect("mapped");
    let pos = f.state().stage.position_of_i32(&window).expect("staged");
    let at = Point::from((f64::from(pos.x) + 200.0, f64::from(pos.y) + 150.0));

    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    pen_tip_down(&mut f, &device);

    assert_eq!(
        keyboard_focus(&mut f).as_ref(),
        Some(&server_surface(&window)),
        "a tip-down is routed through the pointer button path, so it focuses \
         the window under the pen like a click would"
    );
}

#[test]
fn pen_motion_records_what_it_delivered() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pen-target", (400, 300));
    let window = window_by_app_id(&mut f, "pen-target").expect("mapped");
    let pos = f.state().stage.position_of_i32(&window).expect("staged");
    let at = Point::from((f64::from(pos.x) + 200.0, f64::from(pos.y) + 150.0));

    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    f.roundtrip(id);

    let screen = {
        let camera = f.state().camera();
        let zoom = f.state().zoom();
        driftwm::canvas::canvas_to_screen(driftwm::canvas::CanvasPos(at), camera, zoom).0
    };
    let (focus, origin) = f
        .state()
        .pointer_focus_under_pick(screen, at)
        .expect("the window must be under the pen, or this scenario tests nothing");

    // `refresh_pointer_focus` skips a resync when the delivery it would make
    // matches this record, so a pen that moves the pointer without writing it
    // leaves a later resync comparing against a delivery that never happened.
    assert_eq!(
        f.state().last_pointer_delivery,
        Some((focus, origin, at - origin)),
        "pen motion must record what it delivered, like every other path that \
         moves the pointer"
    );
}

#[test]
fn pen_motion_takes_over_the_output_it_maps_to() {
    let mut f = Fixture::with_config(config(
        r#"
        [input.tablet]
        map_to_output = "HEADLESS-2"
        "#,
    ));
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));
    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out1),
        "the first output must start active, or this scenario tests nothing"
    );

    let at = Point::from((0.0, 0.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);

    // A device pinned to one output makes that output active, or everything
    // reading `active_output()` afterwards acts on the wrong monitor.
    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out2),
        "a pen pinned to an output must make that output active"
    );
}

#[test]
fn pen_motion_checks_hot_corners() {
    let mut f = Fixture::with_config(config(
        r#"
        [[outputs]]
        name = "*"
        [outputs.hot_corners]
        top_left = "zoom-out"
        "#,
    ));
    f.add_output(1, (1920, 1080));

    let device = FakeDevice::tablet();
    tablet_added(&mut f, &device);
    let output = f.state().active_output().expect("an output");

    // Raw screen space: a corner is a screen-space zone, and which canvas point
    // lands on it depends on the camera.
    let corner = Point::from((2.0, 2.0));
    pen_proximity_in_screen(&mut f, &device, corner);
    pen_to_screen_with(&mut f, &device, corner, FakeTabletAxes::default());

    assert!(
        crate::state::output_state(&output).zoom_target.is_some(),
        "a pen entering a hot corner must arm it, like pointer motion does"
    );
}

#[test]
fn pen_motion_respects_pick_mode() {
    let mut f = Fixture::with_config(config(
        r#"
        [zoom]
        interact_min = 0.5
        "#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pen-target", (400, 300));
    let window = window_by_app_id(&mut f, "pen-target").expect("mapped");
    f.state().map_window(
        crate::state::StageWindow::Client(window.clone()),
        (500, 400),
        true,
    );
    f.state().set_camera(Point::from((0.0, 0.0)));
    f.state().set_zoom(0.3);

    let at = Point::from((700.0, 550.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    f.roundtrip(id);

    // Below `interact_min` a canvas window takes no pointer input — clicks pick
    // or move it instead — and a pen drives the seat pointer like any mouse.
    assert!(
        super::pointer_focus(&mut f).is_none(),
        "in pick mode a pen must not hand the window pointer focus, or its \
         clicks reach the client while a mouse's would pick the window"
    );

    // Positive control: the same pen over the same window above the threshold
    // must reach it, or the assertion above would also pass on a pen that
    // simply never found the window.
    f.state().set_zoom(0.8);
    pen_to(&mut f, &device, at);
    f.roundtrip(id);
    assert!(
        super::pointer_focus(&mut f).is_some(),
        "above the threshold the pen reaches the window normally"
    );
}

#[test]
fn pen_proximity_takes_over_the_output_it_maps_to() {
    let mut f = Fixture::with_config(config(
        r#"
        [input.tablet]
        map_to_output = "HEADLESS-2"
        "#,
    ));
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));
    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out1),
        "the first output must start active, or this scenario tests nothing"
    );

    let device = FakeDevice::tablet();
    tablet_added(&mut f, &device);
    pen_proximity_in(&mut f, &device, Point::from((0.0, 0.0)));

    // Proximity resolves focus through the same cascade as motion, and that
    // cascade reads `active_output()` — so entering proximity has to claim the
    // output too, or the pen hit-tests its coordinates against another
    // monitor's layers and pins before it has moved once.
    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out2),
        "entering proximity claims the pen's output, like motion does"
    );
}

#[test]
fn a_tip_without_a_registered_tool_still_clicks() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let device = FakeDevice::tablet();

    // No `tablet_added`, so the seat has no tool to send `tip_down` to.
    pen_tip_down(&mut f, &device);

    assert!(
        f.state().held_buttons.contains(&BTN_LEFT),
        "an absent tool must not swallow the emulated button, or a pen whose \
         registration was missed moves the cursor but can never click"
    );
}

#[test]
fn pen_motion_restores_a_cursor_touch_hid() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let at = Point::from((40.0, -20.0));

    touch_down(&mut f, at, 0);
    assert!(
        f.state().cursor.hidden_by_touch,
        "touch hides the cursor, or this scenario tests nothing"
    );

    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);

    assert!(
        !f.state().cursor.hidden_by_touch,
        "a pen is real pointer input, so it brings the cursor back"
    );
}

#[test]
fn a_tip_cycle_presses_and_releases_the_left_button() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let at = Point::from((40.0, -20.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);

    pen_tip_down(&mut f, &device);
    assert!(
        f.state().held_buttons.contains(&BTN_LEFT),
        "a tip-down is emulated as a left press for clients that speak no tablet protocol"
    );

    pen_tip_up(&mut f, &device);
    assert!(
        !f.state().held_buttons.contains(&BTN_LEFT),
        "a tip-up must release it again, or the next click lands on a stuck button"
    );
}

#[test]
fn removing_a_tablet_takes_it_off_the_seat() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let device = FakeDevice::tablet();

    tablet_added(&mut f, &device);
    assert_eq!(
        f.state().seat.tablet_seat().count_tablets(),
        1,
        "a device advertising TabletTool registers on the seat"
    );

    tablet_removed(&mut f, &device);
    assert_eq!(
        f.state().seat.tablet_seat().count_tablets(),
        0,
        "unplugging it takes it back off"
    );
}

#[test]
fn a_tablet_plugged_in_while_locked_still_registers() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    f.client(id).lock_session();
    f.roundtrip(id);
    assert!(
        f.state().session_lock.is_locked(),
        "the lock handler ran, or this scenario tests nothing"
    );

    let device = FakeDevice::tablet();
    tablet_added(&mut f, &device);

    // Registration is bookkeeping, not input delivery. Dropping it with the
    // rest of the locked event stream would leave the tablet dead after unlock
    // until it was physically replugged.
    assert_eq!(
        f.state().seat.tablet_seat().count_tablets(),
        1,
        "a hotplug behind the lock screen still reaches the seat"
    );
}

/// A stroke as a client that speaks no tablet protocol sees it: the tip goes
/// down, the pen moves, the tip lifts. Every motion in between has to reach
/// the client's `wl_pointer`, or a drawing app draws a dot where a line was.
#[test]
fn a_pen_stroke_delivers_every_motion_to_a_pointer_only_client() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "canvas", (800, 600));
    let window = window_by_app_id(&mut f, "canvas").unwrap();
    let origin = f.state().stage.position_of_i32(&window).unwrap().to_f64();

    let start = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, start);
    pen_to(&mut f, &device, start);
    f.double_roundtrip(id);
    f.client(id).state.pointer_positions.clear();
    f.client(id).state.pointer_buttons.clear();

    pen_tip_down(&mut f, &device);
    let stroke = stroke_from(start);
    for at in &stroke {
        pen_to(&mut f, &device, *at);
    }
    pen_tip_up(&mut f, &device);
    f.double_roundtrip(id);

    let buttons = &f.client(id).state.pointer_buttons;
    assert_eq!(
        buttons.len(),
        2,
        "the tip cycle must reach the client as one press and one release: {buttons:?}"
    );
    let positions = &f.client(id).state.pointer_positions;
    assert_eq!(
        positions.len(),
        stroke.len(),
        "every pen motion between tip-down and tip-up must reach the client as \
         a pointer motion; fewer means the stroke collapses to dots: {positions:?}"
    );
    let expected: Vec<(f64, f64)> = stroke
        .iter()
        .map(|at| ((at.x - origin.x), (at.y - origin.y)))
        .collect();
    assert_eq!(
        *positions, expected,
        "the motions must arrive in order at the pen's surface-local positions"
    );
}

/// A mapped window on a client that also speaks tablet-v2, with the window's
/// canvas origin for turning pen positions into the surface-local ones the
/// client should see. Round-trips so the compositor has processed the tablet
/// seat request before any pen event runs.
///
/// The window maps under the fixture's parked pointer and is seated on
/// `wl_pointer` as by a mouse; that delivery is cleared so what remains is
/// the pen's alone.
fn tablet_client_with_window(
    f: &mut Fixture,
) -> (
    ClientId,
    wayland_client::protocol::wl_surface::WlSurface,
    Point<f64, Logical>,
) {
    let id = f.add_client();
    let surface = map_window(f, id, "canvas", (800, 600));
    f.client(id).get_tablet_seat();
    f.double_roundtrip(id);
    f.client(id).state.pointer_positions.clear();
    let window = window_by_app_id(f, "canvas").unwrap();
    let origin = f.state().stage.position_of_i32(&window).unwrap().to_f64();
    (id, surface, origin)
}

/// [`tablet_client_with_window`] with a [`PointerLog`] on its client, cleared
/// of the enter the log's own pointer got on creation, so it holds only what
/// the scenario sends the client on `wl_pointer`.
fn tablet_client_with_window_and_log(
    f: &mut Fixture,
) -> (ClientId, WlSurface, Point<f64, Logical>, PointerLog) {
    let (id, surface, origin) = tablet_client_with_window(f);
    let log = f.client(id).relative_pointer_log();
    f.double_roundtrip(id);
    log.clear();
    (id, surface, origin, log)
}

/// Every event the log holds, frames aside.
fn logged_events(log: &PointerLog) -> Vec<PointerLogEvent> {
    log.frames().into_iter().flatten().collect()
}

/// A repeat `DeviceAdded` for a known tablet (a session resume, a libinput
/// re-enumeration) must not read to clients as an unplug and a replug.
#[test]
fn a_repeated_device_add_does_not_replace_a_known_tablet() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    f.client(id).get_tablet_seat();
    f.roundtrip(id);

    let device = FakeDevice::tablet();
    tablet_added(&mut f, &device);
    f.roundtrip(id);
    assert_eq!(
        f.client(id).state.tablet_events,
        vec![TabletEvent::Added],
        "precondition: the first add announces the tablet once"
    );

    tablet_added(&mut f, &device);
    f.roundtrip(id);
    assert_eq!(
        f.client(id).state.tablet_events,
        vec![TabletEvent::Added],
        "a repeat add of the same tablet must announce nothing"
    );
}

/// Eight pen positions along a diagonal from `start`.
fn stroke_from(start: Point<f64, Logical>) -> Vec<Point<f64, Logical>> {
    (1..=8)
        .map(|i| start + Point::from((i as f64 * 20.0, i as f64 * 10.0)))
        .collect()
}

/// The motion a tablet client should see for a pen at canvas `at` over a
/// window whose origin is `origin`.
fn motion_at(at: Point<f64, Logical>, origin: Point<f64, Logical>) -> TabletToolEvent {
    TabletToolEvent::Motion {
        x: at.x - origin.x,
        y: at.y - origin.y,
    }
}

/// Everything the tool sent after its `done`: type and capabilities have to
/// finish before a client may act on the tool, so its stream starts there.
fn after_done(events: Vec<TabletToolEvent>) -> Vec<TabletToolEvent> {
    let done = events
        .iter()
        .position(|e| *e == TabletToolEvent::Done)
        .unwrap_or_else(|| {
            panic!("the tool must finish its announce with `done` before anything else: {events:?}")
        });
    events[done + 1..].to_vec()
}

/// The stream cut into frames: the protocol makes everything before a `frame`
/// one hardware event, so a stroke reads as one group per pen event. Panics
/// on a trailing group no frame closed — a client never acts on one.
fn frames(events: &[TabletToolEvent]) -> Vec<Vec<TabletToolEvent>> {
    let mut groups: Vec<Vec<TabletToolEvent>> = events
        .split(|e| *e == TabletToolEvent::Frame)
        .map(<[TabletToolEvent]>::to_vec)
        .collect();
    let open = groups.pop().unwrap_or_default();
    assert!(
        open.is_empty(),
        "events after the last frame never reach the app: {open:?}"
    );
    groups
}

/// [`frames`] with the final frame — the tip lifting — returned separately.
/// The grab that held the stroke to one surface re-checks focus as it lifts,
/// which can put a motion at the pen's resting position beside the `up`, so
/// the lift is checked for its `up` and the stroke frames exactly.
fn stroke_and_lift(
    events: &[TabletToolEvent],
) -> (Vec<Vec<TabletToolEvent>>, Vec<TabletToolEvent>) {
    let mut frames = frames(events);
    let lift = frames.pop().unwrap_or_default();
    (frames, lift)
}

/// The same stroke as a tablet-aware client sees it over `wp_tablet_v2`,
/// which is what a browser-engine drawing app consumes. Every pen event has to
/// arrive as its own frame at the pen's surface-local position: a motion that
/// never comes, or two sharing a frame, is a stroke reduced to dots.
#[test]
fn a_pen_stroke_reaches_a_tablet_client_as_a_continuous_sequence() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin) = tablet_client_with_window(&mut f);

    let start = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, start);
    pen_to(&mut f, &device, start);
    pen_tip_down(&mut f, &device);
    let stroke = stroke_from(start);
    for at in &stroke {
        pen_to(&mut f, &device, *at);
    }
    pen_tip_up(&mut f, &device);
    f.double_roundtrip(id);

    let events = after_done(f.client(id).drain_tablet_tool_events());
    let mut expected = vec![
        vec![
            TabletToolEvent::ProximityIn { surface },
            motion_at(start, origin),
        ],
        vec![motion_at(start, origin)],
        vec![TabletToolEvent::Down],
    ];
    expected.extend(stroke.iter().map(|at| vec![motion_at(*at, origin)]));
    let (frames, lift) = stroke_and_lift(&events);
    assert!(
        lift.contains(&TabletToolEvent::Up),
        "the stroke must close with the tip lifting in its final frame: {lift:?}"
    );
    assert_eq!(
        frames, expected,
        "a stroke must reach a tablet client as proximity, the hover, tip down, \
         then one motion frame per pen event; a frame short is a motion the app \
         never draws"
    );
}

/// A client with the tool bound takes the pen on tablet-v2, and `wl_pointer`
/// carries only its enter and leave. Fed the emulated pointer as well, a
/// drawing app reads the tip as a second press at the same spot and restarts
/// the stroke, so every stroke is a dot.
#[test]
fn a_tablet_client_gets_the_stroke_on_tablet_v2_and_no_wl_pointer_motion_or_buttons() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);

    let start = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, start);
    pen_to(&mut f, &device, start);
    pen_tip_down(&mut f, &device);
    let stroke = stroke_from(start);
    for at in &stroke {
        pen_to(&mut f, &device, *at);
    }
    pen_tip_up(&mut f, &device);
    f.double_roundtrip(id);

    // The stroke is what lies between the tip going down and lifting.
    let events = f.client(id).drain_tablet_tool_events();
    let tablet_motions: Vec<(f64, f64)> = events
        .iter()
        .skip_while(|e| **e != TabletToolEvent::Down)
        .take_while(|e| **e != TabletToolEvent::Up)
        .filter_map(|e| match e {
            TabletToolEvent::Motion { x, y } => Some((*x, *y)),
            _ => None,
        })
        .collect();
    let expected: Vec<(f64, f64)> = stroke
        .iter()
        .map(|at| (at.x - origin.x, at.y - origin.y))
        .collect();
    assert_eq!(
        tablet_motions, expected,
        "the tablet stream must carry the whole stroke, or the silence asserted \
         below is a dead pen rather than a muted one: {events:?}"
    );

    assert_eq!(
        log.frames(),
        Vec::<Vec<PointerLogEvent>>::new(),
        "the client already holds wl_pointer focus, so no motion, button, axis \
         or leave may reach it across the hover and the stroke"
    );
}

/// The pull re-picks focus at the cursor every iteration and every frame. The
/// client under the pen holds `wl_pointer` focus, and a re-pick of the same
/// focus must not send it a motion the pen's mute dropped from the stroke.
#[test]
fn the_pull_sends_a_tablet_client_under_the_pen_nothing_on_wl_pointer() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);
    let window = window_by_app_id(&mut f, "canvas").unwrap();

    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    assert_eq!(
        pointer_focus(&mut f),
        Some(server_surface(&window)),
        "precondition: the client under the pen holds wl_pointer focus"
    );

    f.pump(3);
    f.double_roundtrip(id);

    assert_eq!(
        pointer_focus(&mut f),
        Some(server_surface(&window)),
        "the pull keeps the client seated"
    );
    assert_eq!(
        log.frames(),
        Vec::<Vec<PointerLogEvent>>::new(),
        "nothing, not even a frame, may reach the client across the pulls"
    );
}

/// A pen and a mouse share the seat pointer; whichever moved it last owns it.
/// A mouse motion after a pen hover reaches the client as a plain motion, with
/// no new enter, and the pen's next motion takes the pointer back with no
/// leave: the client stays seated throughout.
#[test]
fn mouse_motion_after_a_pen_hover_hands_wl_pointer_back() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);
    let window = window_by_app_id(&mut f, "canvas").unwrap();

    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);
    assert_eq!(
        log.frames(),
        Vec::<Vec<PointerLogEvent>>::new(),
        "precondition: the pen hover reached the client on tablet-v2 only"
    );

    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, at + Point::from((10.0, 0.0)));
    f.double_roundtrip(id);
    assert_eq!(
        log.frames(),
        vec![vec![PointerLogEvent::Motion { x: 110.0, y: 100.0 }]],
        "a mouse reclaims the pointer with a motion at its position, no enter"
    );

    log.clear();
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);
    assert_eq!(
        pointer_focus(&mut f),
        Some(server_surface(&window)),
        "the pen's next motion takes the pointer back with the client still seated"
    );
    assert_eq!(
        log.frames(),
        Vec::<Vec<PointerLogEvent>>::new(),
        "and sends it no leave or motion"
    );
}

/// Muting `wl_pointer` changes what the client receives, not what the
/// compositor does with the tip: it still runs through the button path, so a
/// tap on an unfocused window raises and focuses it like a click would.
#[test]
fn a_pen_tip_on_a_tablet_client_still_raises_and_focuses_it() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (_id, _surface, origin) = tablet_client_with_window(&mut f);
    let window = window_by_app_id(&mut f, "canvas").unwrap();
    let other = f.add_client();
    map_window(&mut f, other, "other", (300, 300));
    let other_window = window_by_app_id(&mut f, "other").unwrap();
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&other_window)),
        "precondition: the window mapped last holds focus"
    );
    assert_eq!(
        f.state().stage.windows().next_back(),
        Some(&StageWindow::Client(other_window.clone())),
        "precondition: and sits on top"
    );

    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    pen_tip_down(&mut f, &device);
    pen_tip_up(&mut f, &device);

    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&window)),
        "the tip focuses the window under the pen"
    );
    assert_eq!(
        f.state().stage.windows().next_back(),
        Some(&StageWindow::Client(window)),
        "and raises it"
    );
}

/// A grabbed popup on the tablet client's window, covering the pen's spot:
/// tapped once for a serial, then the popup opened, grabbed and grown past
/// its single-pixel input region. The default positioner centres it on the
/// parent's origin.
fn tablet_client_popup_under_pen(
    f: &mut Fixture,
    id: ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
    device: &FakeDevice,
) -> wayland_client::protocol::wl_surface::WlSurface {
    pen_tip_down(f, device);
    pen_tip_up(f, device);
    f.double_roundtrip(id);

    let popup = f.client(id).create_popup(surface);
    let popup_surface = popup.surface.clone();
    popup.commit();
    f.roundtrip(id);
    let popup = f.client(id).popup(&popup_surface);
    popup.grab(1);
    popup.attach_new_buffer();
    popup.ack_last_and_commit();
    f.double_roundtrip(id);
    grow_popup(f, id, &popup_surface, (200, 100));
    assert!(
        f.state().popup_grab.is_some(),
        "precondition: the popup holds a grab, or this scenario tests nothing"
    );
    popup_surface
}

/// A pen tap on a tablet client's own menu must leave it standing, whatever
/// `wl_pointer` delivery the pen mutes: the popup grab's click-outside check
/// reads focus, and a menu a pen cannot tap is no menu.
#[test]
fn a_pen_tap_on_a_tablet_clients_own_popup_leaves_it_standing() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin) = tablet_client_with_window(&mut f);

    let at = origin + Point::from((10.0, 10.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    let popup_surface = tablet_client_popup_under_pen(&mut f, id, &surface, &device);
    f.client(id).drain_tablet_tool_events();

    pen_to(&mut f, &device, origin + Point::from((12.0, 12.0)));
    pen_tip_down(&mut f, &device);
    pen_tip_up(&mut f, &device);
    f.double_roundtrip(id);
    f.pump(3);

    assert!(
        !f.client(id).popup(&popup_surface).popup_done,
        "a tap on the menu must not dismiss it"
    );
    assert!(
        f.state().popup_grab.is_some(),
        "and the grab that routes its input stays"
    );
    let events = f.client(id).drain_tablet_tool_events();
    assert!(
        events.contains(&TabletToolEvent::Down),
        "the tap reaches the client on tablet-v2, which is why the emulated \
         button has nothing left to do: {events:?}"
    );
}

/// The counterpart: a pen tap beside the menu is a click outside, and the
/// menu goes.
#[test]
fn a_pen_tap_outside_a_tablet_clients_popup_dismisses_it() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin) = tablet_client_with_window(&mut f);

    let at = origin + Point::from((10.0, 10.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    let popup_surface = tablet_client_popup_under_pen(&mut f, id, &surface, &device);

    // Right of the 800-wide window: bare canvas.
    pen_to(&mut f, &device, origin + Point::from((900.0, 100.0)));
    pen_tip_down(&mut f, &device);
    pen_tip_up(&mut f, &device);
    f.double_roundtrip(id);
    f.pump(3);

    assert!(
        f.client(id).popup(&popup_surface).popup_done,
        "a tap outside the menu dismisses it, as a click does"
    );
}

/// Hover the pen over the tablet client and have that client hide the tool
/// cursor, as a drawing canvas does — what its `set_cursor` on the tool
/// arrives as.
fn pen_over_tablet_client_hiding_the_cursor(
    f: &mut Fixture,
    id: ClientId,
    origin: Point<f64, Logical>,
) -> FakeDevice {
    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(f, at);
    pen_to(f, &device, at);
    f.double_roundtrip(id);
    f.state()
        .tablet_tool_image(&fake_tool(), CursorImageStatus::Hidden);
    assert_eq!(
        f.state().cursor.cursor_status,
        CursorImageStatus::Hidden,
        "precondition: the client's tool cursor is in effect"
    );
    device
}

/// smithay drops a client's cursor on the `wl_pointer` leave, which the pen's
/// client may not get (the re-seat after proximity-out is skipped under a
/// grab). The image its tool set has to go when the tool leaves it, or the
/// cursor stays hidden over the bare canvas.
#[test]
fn the_tool_cursor_is_dropped_when_the_pen_moves_off_a_tablet_client() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin) = tablet_client_with_window(&mut f);
    let device = pen_over_tablet_client_hiding_the_cursor(&mut f, id, origin);

    // Right of the 800-wide window: bare canvas.
    pen_to(&mut f, &device, origin + Point::from((900.0, 100.0)));
    f.double_roundtrip(id);

    assert_eq!(
        f.state().cursor.cursor_status,
        CursorImageStatus::default_named(),
        "the tool leaving the client restores the default cursor"
    );
}

#[test]
fn the_tool_cursor_is_dropped_when_the_pen_leaves_proximity() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin) = tablet_client_with_window(&mut f);
    let device = pen_over_tablet_client_hiding_the_cursor(&mut f, id, origin);

    pen_proximity_out(&mut f, &device);

    assert_eq!(
        f.state().cursor.cursor_status,
        CursorImageStatus::default_named(),
        "lifting the pen away restores the default cursor"
    );
}

/// A pen resting over a window keeps the tool on it through the lock, so the
/// window can still ask for a tool cursor; the lock screen keeps its own.
#[test]
fn a_tool_cursor_set_while_locked_is_ignored() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin) = tablet_client_with_window(&mut f);
    pen_over_tablet_client_hiding_the_cursor(&mut f, id, origin);

    let locker = f.add_client();
    f.client(locker).lock_session();
    f.roundtrip(locker);
    let before = f.state().cursor.cursor_status.clone();
    f.state()
        .tablet_tool_image(&fake_tool(), CursorImageStatus::Hidden);

    assert_eq!(
        f.state().cursor.cursor_status,
        before,
        "no tool cursor may replace the lock screen's while locked"
    );
}

/// A press over a layer grants an on-demand layer keyboard focus. A pen tap
/// on a bar whose client has the tool bound must grant it too, or a pen can
/// never type into a bar's search box.
#[test]
fn a_pen_tap_still_grants_an_on_demand_layer_keyboard_focus() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    f.client(id).get_tablet_seat();
    let created = f
        .client(id)
        .create_layer(None, zwlr_layer_shell_v1::Layer::Top, "bar");
    let layer_surface = created.surface.clone();
    created.set_configure_props(LayerConfigureProps {
        size: Some((200, 150)),
        kb_interactivity: Some(zwlr_layer_surface_v1::KeyboardInteractivity::OnDemand),
        ..Default::default()
    });
    created.commit();
    f.roundtrip(id);
    let layer = f.client(id).layer(&layer_surface);
    layer.set_size(200, 150);
    layer.attach_new_buffer();
    layer.ack_last_and_commit();
    f.double_roundtrip(id);
    // Drop the claim the layer took as it mapped, so the tap is what grants it.
    f.state()
        .set_window_focus(None, SERIAL_COUNTER.next_serial());
    assert!(
        keyboard_focus(&mut f).is_none(),
        "precondition: the layer holds no focus until pressed"
    );

    // Unanchored, so the layer centres on the output.
    let device = FakeDevice::tablet();
    tablet_added(&mut f, &device);
    let on_bar = Point::from((960.0, 540.0));
    pen_proximity_in_screen(&mut f, &device, on_bar);
    pen_to_screen_with(&mut f, &device, on_bar, FakeTabletAxes::default());
    f.double_roundtrip(id);
    assert!(
        pointer_focus(&mut f).is_some(),
        "precondition: the pen is over the bar"
    );

    pen_tip_down(&mut f, &device);
    pen_tip_up(&mut f, &device);

    let output = f.state().space.outputs().next().cloned().unwrap();
    let layer_root = smithay::desktop::layer_map_for_output(&output)
        .layers()
        .next()
        .unwrap()
        .wl_surface()
        .clone();
    assert_eq!(
        keyboard_focus(&mut f),
        Some(layer_root),
        "the tap grants the bar keyboard focus"
    );
}

/// A drawing app reads pressure per motion, so a motion whose pressure change
/// went missing draws at the previous width — or at none. Each pen event with
/// a pressure change has to reach the client as one frame carrying both.
#[test]
fn a_pen_stroke_with_pressure_reports_pressure_per_motion() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin) = tablet_client_with_window(&mut f);

    let start = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, start);
    pen_to(&mut f, &device, start);
    f.double_roundtrip(id);
    f.client(id).drain_tablet_tool_events();

    pen_tip_down(&mut f, &device);
    let stroke = stroke_from(start);
    // Eighths are exact in binary, so the wire value below is not a rounding
    // question.
    let pressures: Vec<f64> = (1..=8).map(|i| f64::from(i) / 8.0).collect();
    for (at, pressure) in stroke.iter().zip(&pressures) {
        pen_to_with(
            &mut f,
            &device,
            *at,
            FakeTabletAxes {
                pressure: Some(*pressure),
                ..FakeTabletAxes::default()
            },
        );
    }
    pen_tip_up(&mut f, &device);
    f.double_roundtrip(id);

    let events = f.client(id).drain_tablet_tool_events();
    let mut expected = vec![vec![TabletToolEvent::Down]];
    expected.extend(stroke.iter().zip(&pressures).map(|(at, pressure)| {
        vec![
            // The protocol normalises pressure to 0..=65535.
            TabletToolEvent::Pressure((pressure * 65535.0) as u32),
            motion_at(*at, origin),
        ]
    }));
    let (frames, lift) = stroke_and_lift(&events);
    assert!(
        lift.contains(&TabletToolEvent::Up),
        "the stroke must close with the tip lifting in its final frame: {lift:?}"
    );
    assert_eq!(
        frames, expected,
        "every motion frame of a pressured stroke must carry that motion's \
         pressure"
    );
}

/// Some drawing apps only end a stroke on a zero pressure, and the tip's `up`
/// carries none, so the lift has to say it before the `up`.
#[test]
fn a_pen_lift_reaches_a_tablet_client_as_zero_pressure_and_then_up() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin) = tablet_client_with_window(&mut f);

    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    pen_tip_down(&mut f, &device);
    f.double_roundtrip(id);
    f.client(id).drain_tablet_tool_events();

    pen_tip_up(&mut f, &device);
    f.double_roundtrip(id);

    let events = f.client(id).drain_tablet_tool_events();
    let pressure = events
        .iter()
        .position(|e| *e == TabletToolEvent::Pressure(0));
    let up = events.iter().position(|e| *e == TabletToolEvent::Up);
    assert!(
        matches!((pressure, up), (Some(pressure), Some(up)) if pressure < up),
        "the lift must send pressure 0 and then up: {events:?}"
    );
}

/// A client owning both surfaces the pen crosses sees the two moves in one
/// stream, so the old surface's `frame` has to close its `proximity_out` before
/// the new surface's `proximity_in` opens: sharing one frame, the two read as
/// a single hardware event.
#[test]
fn a_pen_crossing_between_two_windows_of_a_client_closes_the_first_frame_before_proximity_in() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "left", (300, 300));
    let right = map_window(&mut f, id, "right", (300, 300));
    f.client(id).get_tablet_seat();
    f.double_roundtrip(id);
    let left_window = window_by_app_id(&mut f, "left").unwrap();
    let right_window = window_by_app_id(&mut f, "right").unwrap();
    f.state().stage.set_position(&left_window, (-400, -150));
    f.state().stage.set_position(&right_window, (100, -150));
    let left_origin = f
        .state()
        .stage
        .position_of_i32(&left_window)
        .unwrap()
        .to_f64();
    let right_origin = f
        .state()
        .stage
        .position_of_i32(&right_window)
        .unwrap()
        .to_f64();

    let on_left = left_origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, on_left);
    pen_to(&mut f, &device, on_left);
    f.double_roundtrip(id);
    f.client(id).drain_tablet_tool_events();

    pen_to(&mut f, &device, right_origin + Point::from((100.0, 100.0)));
    f.double_roundtrip(id);

    let frames = frames(&f.client(id).drain_tablet_tool_events());
    let leaving = frames
        .iter()
        .position(|frame| frame.contains(&TabletToolEvent::ProximityOut));
    let arriving = frames.iter().position(|frame| {
        frame.contains(&TabletToolEvent::ProximityIn {
            surface: right.clone(),
        })
    });
    assert!(
        matches!((leaving, arriving), (Some(leaving), Some(arriving)) if leaving < arriving),
        "proximity_out and proximity_in must fall in different frames, out first: {frames:?}"
    );
}

/// A client that asks for the tablet seat while the pen is already over its
/// window must be told so, or it waits for a proximity_in that only comes
/// after the pen leaves and returns — every event until then lands on a tool
/// it believes is out of proximity.
#[test]
fn a_tablet_client_binding_late_still_gets_proximity() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "canvas", (800, 600));
    let window = window_by_app_id(&mut f, "canvas").unwrap();
    let origin = f.state().stage.position_of_i32(&window).unwrap().to_f64();

    let at = origin + Point::from((100.0, 100.0));
    pen_in_proximity(&mut f, at);
    f.double_roundtrip(id);
    assert!(
        f.client(id).drain_tablet_tool_events().is_empty(),
        "no tool exists before the seat is requested, or this scenario tests nothing"
    );

    f.client(id).get_tablet_seat();
    f.double_roundtrip(id);

    let events = after_done(f.client(id).drain_tablet_tool_events());
    let frames = frames(&events);
    assert!(
        frames
            .first()
            .is_some_and(|frame| frame.contains(&TabletToolEvent::ProximityIn { surface })),
        "a tool already over the window when the client binds must open with \
         proximity_in: {frames:?}"
    );
}

/// A second tablet-aware client with a window clear of `pen_at`, for scenarios
/// where the pen's client and the one acting on the seat differ. The window
/// maps centred over the first client's, which a tip there raises above it, so
/// it is moved out to the right.
fn another_tablet_client_with_window(
    f: &mut Fixture,
    app_id: &str,
    pen_at: Point<f64, Logical>,
) -> (
    ClientId,
    wayland_client::protocol::wl_surface::WlSurface,
    Point<f64, Logical>,
) {
    let id = f.add_client();
    let surface = map_window(f, id, app_id, (300, 300));
    f.client(id).get_tablet_seat();
    f.double_roundtrip(id);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state().stage.set_position(&window, (450, -150));
    let origin = f.state().stage.position_of_i32(&window).unwrap().to_f64();
    let covers = pen_at.x >= origin.x
        && pen_at.x < origin.x + 300.0
        && pen_at.y >= origin.y
        && pen_at.y < origin.y + 300.0;
    assert!(
        !covers,
        "the second window must sit clear of the pen, or this scenario tests nothing"
    );
    (id, surface, origin)
}

/// A pen with its tip down on the tablet client's window, and the serial its
/// `down` carried.
fn pen_tip_down_on_tablet_client(
    f: &mut Fixture,
    id: ClientId,
    at: Point<f64, Logical>,
) -> (FakeDevice, u32) {
    let device = pen_in_proximity(f, at);
    pen_to(f, &device, at);
    pen_tip_down(f, &device);
    f.double_roundtrip(id);
    let serial =
        f.client(id).state.tablet_down_serial.expect(
            "the tip must reach the client as a tablet down, or there is no serial to cite",
        );
    (device, serial)
}

/// A tablet client gets no `wl_pointer` button for the tip, so its move
/// request has no pointer press to match. Its pen `down` serial has to be
/// proof enough, or a CSD title bar cannot be dragged with a pen.
#[test]
fn a_tablet_client_can_start_a_move_from_its_pen_tip() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin) = tablet_client_with_window(&mut f);
    let window = window_by_app_id(&mut f, "canvas").unwrap();
    let at = origin + Point::from((100.0, 100.0));
    let (device, serial) = pen_tip_down_on_tablet_client(&mut f, id, at);

    f.client(id).window(&surface).move_(serial);
    f.roundtrip(id);
    let before = f.state().stage.position_of_i32(&window).unwrap();
    pen_to(&mut f, &device, at + Point::from((60.0, 40.0)));

    assert_eq!(
        f.state().stage.position_of_i32(&window).unwrap(),
        before + Point::from((60, 40)),
        "the window must follow the pen while its tip is down"
    );

    // The move belongs to the stroke: once the tip lifts the pen is just
    // hovering, and a window that kept following it would be unplaceable.
    pen_tip_up(&mut f, &device);
    let released = f.state().stage.position_of_i32(&window).unwrap();
    pen_to(&mut f, &device, at + Point::from((200.0, 120.0)));

    assert_eq!(
        f.state().stage.position_of_i32(&window).unwrap(),
        released,
        "a hovering pen must not keep dragging the window"
    );
}

/// Same gap as the move, for a resize.
#[test]
fn a_tablet_client_can_start_a_resize_from_its_pen_tip() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin) = tablet_client_with_window(&mut f);
    let at = origin + Point::from((790.0, 590.0));
    let (device, serial) = pen_tip_down_on_tablet_client(&mut f, id, at);

    f.client(id)
        .window(&surface)
        .resize(ResizeEdge::BottomRight, serial);
    f.roundtrip(id);
    pen_to(&mut f, &device, at + Point::from((100.0, 80.0)));
    f.double_roundtrip(id);

    let size = f
        .client(id)
        .window(&surface)
        .configures_received
        .last()
        .unwrap()
        .1
        .size;
    assert!(
        size.0 > 800 && size.1 > 600,
        "the pen dragging the corner must configure the window larger than 800x600, got {size:?}"
    );
}

/// A serial is proof of a press only for the client it was sent to, or any
/// client could move its own window off someone else's pen stroke.
#[test]
fn another_client_cannot_start_a_move_from_the_pens_serial() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin) = tablet_client_with_window(&mut f);
    let at = origin + Point::from((100.0, 100.0));
    let (other, other_surface, _) = another_tablet_client_with_window(&mut f, "other", at);
    let (device, serial) = pen_tip_down_on_tablet_client(&mut f, id, at);
    let other_window = window_by_app_id(&mut f, "other").unwrap();
    let before = f.state().stage.position_of_i32(&other_window).unwrap();

    f.client(other).window(&other_surface).move_(serial);
    f.roundtrip(other);
    pen_to(&mut f, &device, at + Point::from((60.0, 40.0)));

    assert_eq!(
        f.state().stage.position_of_i32(&other_window).unwrap(),
        before,
        "a window not under the pen must not follow it"
    );
}

/// smithay accepts a drag only when the seat pointer's grab carries the cited
/// serial, and a tablet client has only its tip's to cite. The drop target is
/// what lies under the pen, which muting tablet clients on `wl_pointer` must
/// not hide, or nothing can be dropped onto one.
#[test]
fn a_pen_can_drag_and_drop_between_tablet_clients() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (a, a_surface, a_origin) = tablet_client_with_window(&mut f);
    let at = a_origin + Point::from((100.0, 100.0));
    let (b, b_surface, b_origin) = another_tablet_client_with_window(&mut f, "other", at);
    f.client(a).get_data_device();
    f.client(b).get_data_device();
    f.double_roundtrip(a);
    f.double_roundtrip(b);
    let (device, serial) = pen_tip_down_on_tablet_client(&mut f, a, at);
    f.client(b).state.pointer_positions.clear();

    f.client(a).start_drag(&a_surface, serial);
    f.roundtrip(a);
    pen_to(&mut f, &device, b_origin + Point::from((100.0, 100.0)));
    f.double_roundtrip(b);

    assert!(
        f.client(b)
            .state
            .data_device_events
            .contains(&DataDeviceEvent::Enter { surface: b_surface }),
        "dragging the pen onto another window must offer the drop to it: {:?}",
        f.client(b).state.data_device_events
    );
    let positions = &f.client(b).state.pointer_positions;
    assert!(
        positions.is_empty(),
        "the drag reaches it on wl_data_device alone, not on wl_pointer: {positions:?}"
    );
}

/// The tool stays on its window through a drag that ends there, so the client
/// hears of nothing that would make it set its image again.
#[test]
fn a_tablet_client_keeps_its_tool_cursor_after_a_drag_inside_its_window() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin) = tablet_client_with_window(&mut f);
    f.client(id).get_data_device();
    f.double_roundtrip(id);
    let at = origin + Point::from((100.0, 100.0));
    let (device, serial) = pen_tip_down_on_tablet_client(&mut f, id, at);
    f.client(id).start_drag(&surface, serial);
    f.double_roundtrip(id);
    let pointer = f.state().seat.get_pointer().unwrap();
    let grab = f.state().pointer_grab_kind(&pointer);
    assert_eq!(grab, PointerGrabKind::Other, "the drag is under way");
    pen_to(&mut f, &device, at + Point::from((60.0, 40.0)));
    f.state()
        .tablet_tool_image(&fake_tool(), CursorImageStatus::Hidden);

    pen_tip_up(&mut f, &device);

    assert_eq!(f.state().cursor.cursor_status, CursorImageStatus::Hidden);
}

/// An app that takes the pen for a mouse sets or hides the pointer for its drag.
/// The pen stays on no surface after a drop on the bare canvas, so nothing else
/// would take that back.
#[test]
fn the_pointer_is_a_plain_one_after_a_pen_drops_on_the_canvas_for_a_pointer_only_client() {
    for hides in [false, true] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        let surface = map_window(&mut f, id, "app", (800, 600));
        f.client(id).get_data_device();
        f.double_roundtrip(id);
        let window = window_by_app_id(&mut f, "app").unwrap();
        let origin = f.state().stage.position_of_i32(&window).unwrap().to_f64();
        let at = origin + Point::from((100.0, 100.0));
        let device = pen_in_proximity(&mut f, at);
        pen_to(&mut f, &device, at);
        pen_tip_down(&mut f, &device);
        f.double_roundtrip(id);
        let serial = f.client(id).state.pointer_button_serial.unwrap();
        f.client(id).start_drag(&surface, serial);
        f.double_roundtrip(id);
        // The first move of a drag takes the pointer off its surface.
        pen_to(&mut f, &device, at + Point::from((10.0, 10.0)));
        let client = f.client(id);
        let image = client.create_icon_surface();
        client.set_pointer_image((!hides).then_some(&image));
        f.double_roundtrip(id);
        let plain = CursorImageStatus::default_named();
        assert_ne!(f.state().cursor.cursor_status, plain, "the source's own");

        // Right of the 800-wide window: bare canvas.
        pen_to(&mut f, &device, origin + Point::from((900.0, 100.0)));
        pen_tip_up(&mut f, &device);

        assert_eq!(f.state().cursor.cursor_status, plain, "hides: {hides}");
    }
}

/// A scroll-pan slides windows under a cursor the pen still owns. The tablet
/// client found there may be entered, but every scroll event after it must
/// stay off `wl_pointer`, or each one reads as a mouse move and scroll.
#[test]
fn a_scroll_pan_sends_the_tablet_client_under_the_pen_no_motion_or_axis() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);

    let above = origin + Point::from((100.0, -30.0));
    let device = pen_in_proximity(&mut f, above);
    pen_to(&mut f, &device, above);
    key_press(&mut f, KEY_LEFTMETA);
    let touchpad = FakeDevice::touchpad();
    for _ in 0..20 {
        trackpad_scroll(&mut f, &touchpad);
    }
    let cursor = f.state().seat.get_pointer().unwrap().current_location();
    assert!(
        cursor.y > origin.y,
        "precondition: the pan must have slid the window under the cursor, now at {cursor:?}"
    );

    f.pump(3);
    f.double_roundtrip(id);

    let reached: Vec<PointerLogEvent> = logged_events(&log)
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                PointerLogEvent::Motion { .. }
                    | PointerLogEvent::RelativeMotion { .. }
                    | PointerLogEvent::Scroll { .. }
                    | PointerLogEvent::ScrollUnits { .. }
                    | PointerLogEvent::ScrollNotches { .. }
            )
        })
        .collect();
    assert_eq!(
        reached,
        Vec::new(),
        "no motion or axis may reach a client the pen mutes: {:?}",
        log.frames()
    );
}

/// A client with no tablet seat gets the pen as a pointer and sets its cursor
/// on `wl_pointer`. The pen leaving proximity is not the pointer leaving that
/// client, so resetting the cursor there would override what the app asked for.
#[test]
fn proximity_out_keeps_a_pointer_only_clients_cursor() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "canvas", (800, 600));
    let window = window_by_app_id(&mut f, "canvas").unwrap();
    let origin = f.state().stage.position_of_i32(&window).unwrap().to_f64();
    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);

    f.client(id).hide_pointer_cursor();
    f.double_roundtrip(id);
    assert_eq!(
        f.state().cursor.cursor_status,
        CursorImageStatus::Hidden,
        "precondition: the client's own cursor is in effect"
    );

    pen_proximity_out(&mut f, &device);

    assert_eq!(
        f.state().cursor.cursor_status,
        CursorImageStatus::Hidden,
        "the pointer-only client's cursor must survive the pen leaving proximity"
    );
}

/// A mouse motion puts the client back on `wl_pointer`, but the pen's next tip
/// still belongs to tablet-v2 alone, or the emulated left button reaches the
/// client beside the tablet `down` and a drawing app restarts its stroke.
#[test]
fn a_tip_after_a_mouse_motion_stays_off_wl_pointer() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin) = tablet_client_with_window(&mut f);
    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    pointer_to(&mut f, &FakeDevice::mouse(), at + Point::from((10.0, 0.0)));
    f.double_roundtrip(id);
    assert!(
        pointer_focus(&mut f).is_some(),
        "precondition: the mouse put the client back on wl_pointer"
    );
    f.client(id).state.pointer_buttons.clear();
    f.client(id).drain_tablet_tool_events();

    pen_tip_down(&mut f, &device);
    pen_tip_up(&mut f, &device);
    f.double_roundtrip(id);

    let tablet = f.client(id).drain_tablet_tool_events();
    assert!(
        tablet.contains(&TabletToolEvent::Down),
        "the tip must still reach the client on tablet-v2: {tablet:?}"
    );
    let buttons = &f.client(id).state.pointer_buttons;
    assert!(
        buttons.is_empty(),
        "the tip must not also arrive as an emulated wl_pointer button: {buttons:?}"
    );
}

/// A press a compositor binding consumes still reaches a tablet client as the
/// tool's `down`. That serial must not let the client swap the binding's grab
/// for a move of its own: Super and a pen drag on a window pan the canvas, as
/// they do with a mouse, whatever the client asks for under the tip.
#[test]
fn a_tablet_client_cannot_turn_a_bound_pen_drag_into_a_move() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin) = tablet_client_with_window(&mut f);
    let window = window_by_app_id(&mut f, "canvas").unwrap();
    let at = origin + Point::from((100.0, 100.0));
    key_press(&mut f, KEY_LEFTMETA);
    let (device, serial) = pen_tip_down_on_tablet_client(&mut f, id, at);
    let before = f.state().stage.position_of_i32(&window).unwrap();
    let camera = f.state().camera();

    f.client(id).window(&surface).move_(serial);
    f.roundtrip(id);
    pen_to(&mut f, &device, at + Point::from((60.0, 40.0)));

    assert_eq!(
        f.state().stage.position_of_i32(&window).unwrap(),
        before,
        "the client must not take the binding's drag for a window move"
    );
    assert_ne!(
        f.state().camera(),
        camera,
        "the pan the binding started carries on"
    );
}

/// The drag counterpart: smithay starts a drag for any pointer grab holding
/// the cited serial, so a binding's grab must not hold the tip's.
#[test]
fn a_tablet_client_cannot_turn_a_bound_pen_drag_into_a_drag_and_drop() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin) = tablet_client_with_window(&mut f);
    f.client(id).get_data_device();
    f.double_roundtrip(id);
    let at = origin + Point::from((100.0, 100.0));
    key_press(&mut f, KEY_LEFTMETA);
    let (device, serial) = pen_tip_down_on_tablet_client(&mut f, id, at);
    let camera = f.state().camera();

    f.client(id).start_drag(&surface, serial);
    f.roundtrip(id);
    pen_to(&mut f, &device, at + Point::from((60.0, 40.0)));

    assert_ne!(
        f.state().camera(),
        camera,
        "the pan the binding started carries on instead of a drag"
    );
}

/// Super and a pen drag on a bar pan the canvas while the bar stays put on
/// screen. The bar's client must get the pen's spot on the bar, not one shifted
/// by the camera move the same motion made.
#[test]
fn a_pen_pan_over_a_tablet_clients_bar_reports_the_pens_spot_on_the_bar() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let bar = f.add_client();
    f.client(bar).get_tablet_seat();
    // Unanchored, so it centres on the output.
    map_top_layer(&mut f, bar, "bar", (400, 300), None);
    let bar_origin: Point<f64, Logical> = Point::from((760.0, 390.0));
    let device = FakeDevice::tablet();
    tablet_added(&mut f, &device);
    let at = Point::from((860.0, 440.0));
    pen_proximity_in_screen(&mut f, &device, at);
    pen_to_screen_with(&mut f, &device, at, FakeTabletAxes::default());
    key_press(&mut f, KEY_LEFTMETA);
    pen_tip_down(&mut f, &device);
    f.double_roundtrip(bar);
    f.client(bar).drain_tablet_tool_events();
    let camera = f.state().camera();

    let to = at + Point::from((60.0, 40.0));
    pen_to_screen_with(&mut f, &device, to, FakeTabletAxes::default());
    f.double_roundtrip(bar);

    assert_ne!(f.state().camera(), camera, "precondition: the drag pans");
    let motions: Vec<TabletToolEvent> = f
        .client(bar)
        .drain_tablet_tool_events()
        .into_iter()
        .filter(|e| matches!(e, TabletToolEvent::Motion { .. }))
        .collect();
    assert_eq!(
        motions,
        vec![TabletToolEvent::Motion {
            x: to.x - bar_origin.x,
            y: to.y - bar_origin.y,
        }]
    );
}

/// A tip with no pen motion since the mouse moved presses where the mouse
/// left the pointer, on whatever client is there, while the tool's `down`
/// goes to the client under the pen. That press must not carry the tip's
/// serial, or the pen's client could cite it to turn the other client's click
/// into a drag of its own.
#[test]
fn a_tip_pressing_on_another_client_does_not_lend_it_the_tips_serial() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin) = tablet_client_with_window(&mut f);
    f.client(id).get_data_device();
    f.double_roundtrip(id);
    let at = origin + Point::from((100.0, 100.0));
    let plain = f.add_client();
    map_window(&mut f, plain, "plain", (300, 300));
    let plain_window = window_by_app_id(&mut f, "plain").unwrap();
    f.state().stage.set_position(&plain_window, (450, -150));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    pointer_to(&mut f, &FakeDevice::mouse(), Point::from((600.0, 0.0)));
    f.client(plain).state.pointer_buttons.clear();

    pen_tip_down(&mut f, &device);
    f.double_roundtrip(id);
    f.double_roundtrip(plain);
    assert_eq!(
        f.client(plain).state.pointer_buttons,
        vec![(BTN_LEFT, 1)],
        "precondition: the press lands on the client under the mouse"
    );
    let serial = f
        .client(id)
        .state
        .tablet_down_serial
        .expect("precondition: the tool's down reaches the pen's client");

    f.client(id).start_drag(&surface, serial);
    f.roundtrip(id);
    pen_to(&mut f, &device, at + Point::from((10.0, 0.0)));
    f.double_roundtrip(id);

    assert!(
        f.client(id).state.data_device_events.is_empty(),
        "no drag may start off another client's press: {:?}",
        f.client(id).state.data_device_events
    );
}

/// A tip pressed with a bare drag binding under it is held back. Once the
/// mouse has moved the pointer off the pen onto another client, another
/// button's press drops the tip rather than click there, so no press of that
/// client carries the tip's serial.
#[test]
fn a_held_tip_the_mouse_moves_onto_another_client_lends_it_no_serial() {
    let mut f = Fixture::with_config(config("[mouse.on-window]\n\"left\" = \"move-window\"\n"));
    f.add_output(1, (1920, 1080));
    let (id, surface, _) = tablet_client_with_window(&mut f);
    f.client(id).get_data_device();
    f.double_roundtrip(id);
    // A layer centred on the output, so its left edge sits at screen x 760,
    // with no resize band around it, and the pen three pixels left of it on
    // the tablet client's window: a nudge inside the click slop takes the
    // mouse onto the layer.
    let bar = f.add_client();
    map_top_layer(&mut f, bar, "bar", (400, 300), None);
    let at = to_canvas(&mut f, Point::from((757.0, 540.0)));
    let window = window_by_app_id(&mut f, "canvas").unwrap();
    f.state().stage.set_position(
        &window,
        CanvasLoc::rounded(at - Point::from((100.0, 100.0))),
    );
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);

    pen_tip_down(&mut f, &device);
    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((4.0, 0.0)));
    press(&mut f, &FakeDevice::mouse(), BTN_RIGHT);
    f.double_roundtrip(bar);
    assert_eq!(
        f.client(bar).state.pointer_buttons,
        vec![(BTN_RIGHT, 1)],
        "precondition: the held tip is dropped, not given to the client under the mouse"
    );
    let serial = f
        .client(id)
        .state
        .tablet_down_serial
        .expect("precondition: the tool's down reaches the pen's client");

    f.client(id).start_drag(&surface, serial);
    f.roundtrip(id);
    pen_to(&mut f, &device, at - Point::from((50.0, 0.0)));
    f.double_roundtrip(id);

    assert!(
        f.client(id).state.data_device_events.is_empty(),
        "no drag may start off another client's press: {:?}",
        f.client(id).state.data_device_events
    );
}

/// A pen arriving over a client the mouse already seated must not take it off
/// `wl_pointer`: a leave there is what makes some drawing apps lose the
/// pointer until they get an enter again, and their strokes with it.
#[test]
fn a_pen_arriving_over_the_client_the_mouse_seated_sends_it_no_leave() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);
    let window = window_by_app_id(&mut f, "canvas").unwrap();

    let start = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, start);
    f.double_roundtrip(id);
    assert!(
        !logged_events(&log).contains(&PointerLogEvent::Leave),
        "proximity-in over the seated client must not send a leave: {:?}",
        log.frames()
    );

    pen_to(&mut f, &device, start);
    pen_tip_down(&mut f, &device);
    for at in &stroke_from(start) {
        pen_to(&mut f, &device, *at);
    }
    pen_tip_up(&mut f, &device);
    f.double_roundtrip(id);

    assert!(
        !logged_events(&log).contains(&PointerLogEvent::Leave),
        "nor may a stroke: {:?}",
        log.frames()
    );
    assert_eq!(
        pointer_focus(&mut f),
        Some(server_surface(&window)),
        "the client keeps wl_pointer focus throughout"
    );
}

/// Some clients drop their pointer focus when the pen leaves proximity, and
/// only an enter restores it. The re-seat sends one at the pointer's spot, the
/// pen's last, and in a frame of its own: a leave and an enter sharing a frame
/// read as one event. A motion at the same spot follows, which some toolkits
/// need to re-enter the widget under the pointer.
#[test]
fn proximity_out_re_seats_the_tablet_client_in_separate_frames() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);

    let at = origin + Point::from((100.0, 120.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);
    log.clear();

    pen_proximity_out(&mut f, &device);
    f.double_roundtrip(id);

    assert_eq!(
        log.frames(),
        vec![
            vec![PointerLogEvent::Leave],
            vec![PointerLogEvent::Enter { x: 100.0, y: 120.0 }],
            vec![PointerLogEvent::Motion { x: 100.0, y: 120.0 }],
        ],
        "a leave, an enter and a motion at the pen's last spot, one frame each"
    );
    assert_eq!(
        log.unframed(),
        Vec::new(),
        "both events are closed by a frame, or the client never acts on them"
    );
}

/// A pen lying still near the tablet drops out of proximity and back in
/// without moving. Whatever the client did on the proximity-out, it has to end
/// the cycle seated on `wl_pointer`.
#[test]
fn a_still_pen_cycle_leaves_the_tablet_client_entered() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);
    let window = window_by_app_id(&mut f, "canvas").unwrap();

    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    pen_proximity_out(&mut f, &device);
    pen_proximity_in(&mut f, &device, at);
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);

    let last_seating = logged_events(&log)
        .into_iter()
        .rfind(|e| matches!(e, PointerLogEvent::Enter { .. } | PointerLogEvent::Leave));
    assert!(
        matches!(last_seating, Some(PointerLogEvent::Enter { .. })),
        "the last thing the client was told about its seat is an enter: {:?}",
        log.frames()
    );
    assert_eq!(
        pointer_focus(&mut f),
        Some(server_surface(&window)),
        "and the compositor agrees the client holds wl_pointer focus"
    );
}

/// The mute follows the pen, not the button: a press made while the mouse
/// owned the pointer reached the client, so its release must too, or the
/// client is left with a button it believes is held.
#[test]
fn a_mouse_release_after_the_pen_took_the_pointer_still_reaches_the_client() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);

    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, at + Point::from((10.0, 0.0)));
    f.double_roundtrip(id);
    log.clear();

    press(&mut f, &mouse, BTN_LEFT);
    pen_to(&mut f, &device, at);
    release(&mut f, &mouse, BTN_LEFT);
    f.double_roundtrip(id);

    assert_eq!(
        log.frames(),
        vec![
            vec![PointerLogEvent::Button {
                button: BTN_LEFT,
                state: 1
            }],
            vec![PointerLogEvent::Button {
                button: BTN_LEFT,
                state: 0
            }],
        ],
        "the press and the release each reach the client, in a frame of their own"
    );
    assert_eq!(log.unframed(), Vec::new(), "and neither is left unframed");
}

/// A click grab holds the re-seat off at proximity-out, and the client's last
/// position is the stale one the mouse left. The pull after the grab ends must
/// still send the pen's last spot.
#[test]
fn a_re_seat_a_click_grab_held_off_still_sends_the_pens_last_spot_afterwards() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin) = tablet_client_with_window(&mut f);
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, origin + Point::from((300.0, 300.0)));

    let p0 = origin + Point::from((100.0, 100.0));
    let p1 = origin + Point::from((100.0, 150.0));
    let device = pen_in_proximity(&mut f, p0);
    pen_to(&mut f, &device, p0);
    pen_to(&mut f, &device, p1);
    press(&mut f, &mouse, BTN_LEFT);
    let pointer = f.state().seat.get_pointer().unwrap();
    assert!(
        pointer.is_grabbed(),
        "precondition: the muted press installed a click grab"
    );
    pen_proximity_out(&mut f, &device);
    release(&mut f, &mouse, BTN_LEFT);
    f.state().refresh_pointer_focus();
    f.double_roundtrip(id);

    assert_eq!(
        f.client(id).state.pointer_positions.last(),
        Some(&(100.0, 150.0)),
        "the client ends on the pen's last spot, not the one the mouse left"
    );
}

/// A Super and tip pan under a hovering pen takes the pointer off the client
/// that takes the tool; once it ends the client is entered again.
#[test]
fn a_pen_pan_ends_with_the_tablet_client_entered_on_wl_pointer() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);
    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);

    key_press(&mut f, KEY_LEFTMETA);
    pen_tip_down(&mut f, &device);
    pen_to(&mut f, &device, at + Point::from((20.0, 20.0)));
    pen_tip_up(&mut f, &device);
    key_release(&mut f, KEY_LEFTMETA);
    f.double_roundtrip(id);

    let seating: Vec<_> = logged_events(&log)
        .into_iter()
        .filter(|e| matches!(e, PointerLogEvent::Enter { .. } | PointerLogEvent::Leave))
        .collect();
    assert!(
        matches!(
            seating.as_slice(),
            [.., PointerLogEvent::Leave, PointerLogEvent::Enter { .. }]
        ),
        "the pan takes the pointer off the client and its end enters it again: {:?}",
        log.frames()
    );
}

/// A frame closes what the client was sent since the last one. One sent for
/// nothing is a spurious input event to a toolkit that treats every frame as
/// an input event of its own.
#[test]
fn a_tablet_client_never_gets_an_empty_wl_pointer_frame() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);

    let start = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, start);
    pen_to(&mut f, &device, start);
    pen_tip_down(&mut f, &device);
    for at in &stroke_from(start) {
        pen_to(&mut f, &device, *at);
    }
    pen_tip_up(&mut f, &device);
    pen_proximity_out(&mut f, &device);
    f.double_roundtrip(id);

    let frames = log.frames();
    assert!(
        frames.iter().all(|frame| !frame.is_empty()),
        "across the hover, the stroke and the proximity-out every frame must \
         carry an event: {frames:?}"
    );
    assert!(
        !frames.is_empty(),
        "the proximity-out's re-seat must reach the client, or this scenario tests nothing"
    );
}

/// The pen's arrival enters the client with a fresh serial, and the client may
/// answer it with `set_cursor` (a drawing canvas hides the cursor). That
/// answer is accepted only for the latest enter, so the serial has to be the
/// one the pen's enter carried.
#[test]
fn set_cursor_on_the_enter_the_pens_arrival_sent_is_accepted() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin) = tablet_client_with_window(&mut f);
    // Bare canvas right of the 800-wide window, so the pen's arrival is an enter.
    pointer_to(
        &mut f,
        &FakeDevice::mouse(),
        origin + Point::from((900.0, 100.0)),
    );
    f.double_roundtrip(id);
    f.client(id).state.pointer_positions.clear();
    assert_ne!(
        f.state().cursor.cursor_status,
        CursorImageStatus::Hidden,
        "precondition: the cursor is not hidden yet"
    );

    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.pointer_positions,
        vec![(100.0, 100.0)],
        "precondition: the pen's arrival entered the client"
    );

    f.client(id).hide_pointer_cursor();
    f.double_roundtrip(id);

    assert_eq!(
        f.state().cursor.cursor_status,
        CursorImageStatus::Hidden,
        "set_cursor citing the pen's enter serial must take effect"
    );
}

/// The enter a pen brings to a tablet client is the one `wl_pointer` event it
/// gets while the pen owns the pointer, and a client acts on nothing until a
/// frame closes it.
#[test]
fn the_enter_the_pens_arrival_sends_is_framed() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);
    // Bare canvas right of the 800-wide window, so the pen's arrival is an enter.
    pointer_to(
        &mut f,
        &FakeDevice::mouse(),
        origin + Point::from((900.0, 100.0)),
    );
    f.double_roundtrip(id);
    log.clear();

    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);

    assert_eq!(
        log.frames(),
        vec![vec![PointerLogEvent::Enter { x: 100.0, y: 100.0 }]],
        "the pen's arrival enters the client in a frame of its own"
    );
    assert_eq!(
        log.unframed(),
        Vec::new(),
        "the enter is closed by a frame, or the client never acts on it"
    );
}

/// A stroke that starts on the toplevel and crosses a popup of the same client
/// stays on the surface it started on: the click grab pins `wl_pointer` focus
/// for the whole stroke, so the client sees no leave or enter mid-line.
#[test]
fn a_stroke_across_an_ungrabbed_popup_of_the_tablet_client_changes_no_focus() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin, log) = tablet_client_with_window_and_log(&mut f);
    let window = window_by_app_id(&mut f, "canvas").unwrap();
    let popup_surface = map_popup(&mut f, id, &surface);
    grow_popup(&mut f, id, &popup_surface, (200, 100));
    let popup_root = first_popup_surface(&server_surface(&window))
        .expect("precondition: the popup is tracked on the toplevel");
    assert!(
        f.state().popup_grab.is_none(),
        "precondition: the popup holds no grab, or this scenario tests nothing"
    );

    // The default positioner centres the popup on the parent's origin.
    let on_toplevel = origin + Point::from((300.0, 300.0));
    let on_popup = origin + Point::from((10.0, 10.0));
    let device = pen_in_proximity(&mut f, on_toplevel);
    pen_to(&mut f, &device, on_toplevel);
    pen_tip_down(&mut f, &device);
    f.double_roundtrip(id);
    log.clear();

    pen_to(&mut f, &device, on_popup);
    pen_to(&mut f, &device, on_popup + Point::from((10.0, 10.0)));
    f.double_roundtrip(id);

    assert_eq!(
        log.frames(),
        Vec::<Vec<PointerLogEvent>>::new(),
        "no enter or leave may reach the client while the tip is down"
    );

    pen_tip_up(&mut f, &device);
    f.double_roundtrip(id);
    assert_eq!(
        pointer_focus(&mut f),
        Some(popup_root),
        "positive control: the pen did end up over the popup, or the stroke never crossed it"
    );
}

/// A menu the tablet client opened is under the pen when the pen leaves
/// proximity. The re-seat must run through the live popup grab, or the client
/// that dropped its pointer focus on proximity-out never gets it back inside
/// its own menu.
#[test]
fn proximity_out_over_the_tablet_clients_own_menu_re_seats_it() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin) = tablet_client_with_window(&mut f);
    let window = window_by_app_id(&mut f, "canvas").unwrap();

    let at = origin + Point::from((10.0, 10.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    let popup_surface = tablet_client_popup_under_pen(&mut f, id, &surface, &device);
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);
    let popup_root = first_popup_surface(&server_surface(&window))
        .expect("precondition: the popup is tracked on the toplevel");
    assert_eq!(
        pointer_focus(&mut f),
        Some(popup_root),
        "precondition: the pen is over the menu, which holds wl_pointer focus"
    );
    let log = f.client(id).relative_pointer_log();
    f.double_roundtrip(id);
    log.clear();

    pen_proximity_out(&mut f, &device);
    f.double_roundtrip(id);

    assert_eq!(
        log.frames(),
        vec![
            vec![PointerLogEvent::Leave],
            // The default positioner centres the popup on the parent's origin.
            vec![PointerLogEvent::Enter { x: 110.0, y: 60.0 }],
            vec![PointerLogEvent::Motion { x: 110.0, y: 60.0 }],
        ],
        "the menu is left, re-entered and moved on in separate frames"
    );
    assert!(
        !f.client(id).popup(&popup_surface).popup_done,
        "the re-seat must not dismiss the menu"
    );
}

/// A scroll over a tablet client the pen owns is not the pen's: it must not
/// reach `wl_pointer` as an axis, or a drawing app that reads the wheel as a
/// zoom gets one for every touchpad swipe near the tablet.
#[test]
fn an_unbound_scroll_over_a_tablet_client_under_the_pen_reaches_it_as_nothing() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);

    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);
    log.clear();

    trackpad_scroll(&mut f, &FakeDevice::touchpad());
    f.double_roundtrip(id);

    assert_eq!(
        log.frames(),
        Vec::<Vec<PointerLogEvent>>::new(),
        "neither an axis nor a frame may reach the client"
    );
}

/// A window nudged under a resting pen gets a pull that re-sends the pointer.
/// With the zero relative motion armed by an earlier mouse, that pull would
/// carry a relative motion too, which is as unwelcome to the pen's client as
/// the motion it rides on.
#[test]
fn a_nudge_under_a_resting_pen_sends_the_tablet_client_no_motion_with_the_zero_armed() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((1.0, 1.0)));
    let (id, _surface, origin, log) = tablet_client_with_window_and_log(&mut f);
    let window = window_by_app_id(&mut f, "canvas").unwrap();

    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);
    assert_eq!(
        pointer_focus(&mut f),
        Some(server_surface(&window)),
        "precondition: the client under the pen holds wl_pointer focus"
    );
    log.clear();

    f.state()
        .execute_action(&Action::NudgeWindow(Direction::Right));
    f.double_roundtrip(id);

    assert_eq!(
        f.state().stage.position_of(&window).unwrap().to_f64(),
        origin + Point::from((20.0, 0.0)),
        "precondition: the nudge moved the window under the pen"
    );
    assert_eq!(
        log.frames(),
        Vec::<Vec<PointerLogEvent>>::new(),
        "no motion, relative motion or empty frame may reach the client"
    );
}

/// A bar whose client has the tool bound takes the pen's stroke on tablet-v2.
/// The same stroke must stay off its `wl_pointer`, as on a window.
#[test]
fn a_pen_stroke_on_a_tablet_clients_bar_sends_it_no_wl_pointer_motion_or_button() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let bar = f.add_client();
    f.client(bar).get_tablet_seat();
    // Unanchored, so it centres on the output.
    map_top_layer(&mut f, bar, "bar", (400, 300), None);
    let log = f.client(bar).relative_pointer_log();
    let device = FakeDevice::tablet();
    tablet_added(&mut f, &device);
    let at = Point::from((860.0, 440.0));
    pen_proximity_in_screen(&mut f, &device, at);
    pen_to_screen_with(&mut f, &device, at, FakeTabletAxes::default());
    f.double_roundtrip(bar);
    assert!(
        pointer_focus(&mut f).is_some(),
        "precondition: the pen is over the bar"
    );
    log.clear();

    pen_tip_down(&mut f, &device);
    for i in 1..=8 {
        let to = at + Point::from((f64::from(i) * 10.0, f64::from(i) * 5.0));
        pen_to_screen_with(&mut f, &device, to, FakeTabletAxes::default());
    }
    pen_tip_up(&mut f, &device);
    f.double_roundtrip(bar);

    assert_eq!(
        log.frames(),
        Vec::<Vec<PointerLogEvent>>::new(),
        "the stroke reaches the bar on tablet-v2 only"
    );
}

/// A client asking to lock or confine the pointer while the pen hovers it has
/// no pointer motion to constrain: the pen's absolute path ignores a
/// constraint, so one armed there would only strand the pen's pulls.
#[test]
fn a_lock_requested_under_a_hovering_pen_does_not_activate() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin, log) = tablet_client_with_window_and_log(&mut f);
    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);

    let _lock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);

    assert!(
        !f.state().pointer_constraint_active(),
        "a lock must not arm on a client the pen mutes"
    );

    log.clear();
    pen_proximity_out(&mut f, &device);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_active(),
        "and the lock activates once the pen has left"
    );
    assert!(
        !logged_events(&log)
            .iter()
            .any(|e| matches!(e, PointerLogEvent::Motion { .. })),
        "a locked pointer gets no motion from the re-seat: {:?}",
        log.frames()
    );
}

#[test]
fn a_confine_requested_under_a_hovering_pen_does_not_activate() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin) = tablet_client_with_window(&mut f);
    let at = origin + Point::from((100.0, 100.0));
    let device = pen_in_proximity(&mut f, at);
    pen_to(&mut f, &device, at);
    f.double_roundtrip(id);

    let _confine = f.client(id).confine_pointer(&surface);
    f.double_roundtrip(id);

    assert!(
        !f.state().pointer_constraint_active(),
        "a confine must not arm on a client the pen mutes"
    );

    pen_proximity_out(&mut f, &device);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_active(),
        "and the confine activates once the pen has left"
    );
}

/// A game holding a mouse-armed lock must not lose it to a pen lying near the
/// tablet: the re-seat's leave would drop the lock, so a pen coming and going
/// without a stroke leaves the lock and the client alone.
#[test]
fn a_pen_coming_and_going_leaves_a_mouse_armed_lock_alone() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let (id, surface, origin, log) = tablet_client_with_window_and_log(&mut f);
    let centre = origin + Point::from((400.0, 300.0));
    pointer_to(&mut f, &FakeDevice::mouse(), centre);
    let _lock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_active(),
        "precondition: the mouse armed the lock"
    );
    log.clear();

    let device = pen_in_proximity(&mut f, centre);
    pen_proximity_out(&mut f, &device);
    f.double_roundtrip(id);

    assert!(
        !logged_events(&log).contains(&PointerLogEvent::Leave),
        "the pen leaving proximity must not send the locked client a leave: {:?}",
        log.frames()
    );
    assert!(
        f.state().pointer_constraint_active(),
        "and the lock stays active"
    );
}
