//! Per-touchscreen output routing (`[[input.touch.devices]]`). A touchscreen
//! is a display, so its touches must land on the output it overlays — and two
//! touchscreens on two outputs must route independently, which the global
//! `[input.touch] map_to_output` cannot express. The fake touchscreen's device
//! name is what the entries match against; the real libinput tag and
//! physical-size heuristics need no coverage here because a matched entry
//! claims the device before any of them run.
//!
//! Per-finger identity: libinput numbers slots per device, so two panels'
//! first fingers both arrive as slot 0. Each finger holds a seat-wide slot from
//! its down to its up, so neither panel's finger can steer, end, or merge with
//! the other's; a cancel naming a finger whose slot is already released still
//! ends the sequence.
//!
//! `[input.touch] enable = false` refuses new fingers only: one already down
//! when a reload disables touch still moves and lifts.

use std::time::Duration;

use smithay::output::Output;
use smithay::utils::{Logical, Point, Size};

use super::client::{ClientId, TouchEvent};
use super::input_backend::{
    FakeDevice, pointer_relative_motion, touch_cancel, touch_down, touch_down_screen_at,
    touch_down_screen_from, touch_motion_screen_at, touch_motion_screen_from, touch_up,
    touch_up_from,
};
use super::{Fixture, config, give_ssd, map_window, window_by_app_id};
use crate::state::{StageWindow, SuspendedId};

const STAND_IN_AT: Point<i32, Logical> = Point::new(400, 300);

/// Two touchscreens: [`left_panel`] routed to the first output, [`right_panel`]
/// to the second.
pub(super) fn two_panels() -> (Fixture, Output, Output) {
    let mut f = Fixture::with_config(config(
        r#"
            [[input.touch.devices]]
            name = "left-panel"
            map_to_output = "HEADLESS-1"

            [[input.touch.devices]]
            name = "right-panel"
            map_to_output = "HEADLESS-2"
            "#,
    ));
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));
    (f, out1, out2)
}

pub(super) fn left_panel() -> FakeDevice {
    FakeDevice::touchscreen_named("left-panel")
}

pub(super) fn right_panel() -> FakeDevice {
    FakeDevice::touchscreen_named("right-panel")
}

/// Park `output`'s view at `camera`/`zoom` with nothing in flight.
fn park(output: &Output, camera: (f64, f64), zoom: f64) {
    let mut os = crate::state::output_state(output);
    os.camera = Point::from(camera);
    os.camera_target = None;
    os.zoom = zoom;
    os.zoom_target = None;
}

fn pt(x: f64, y: f64) -> Point<f64, Logical> {
    Point::from((x, y))
}

fn touch_grabbed(f: &mut Fixture) -> bool {
    f.state().seat.get_touch().unwrap().is_grabbed()
}

/// A stand-in on the first output, with the second looking at canvas far
/// away: a finger mapped through the wrong output lands nowhere near it.
fn stand_in_between_panels() -> (Fixture, SuspendedId) {
    let (mut f, out1, out2) = two_panels();
    let sid = f
        .state()
        .insert_suspended_for_test(1, STAND_IN_AT, Size::from((400, 300)), "s", "S");
    // After the insert, so nothing re-centres out1 before the first touch.
    park(&out1, (0.0, 0.0), 1.0);
    park(&out2, (10000.0, 10000.0), 1.0);
    (f, sid)
}

fn stand_in_position(f: &mut Fixture, sid: SuspendedId) -> Option<Point<i32, Logical>> {
    let s = f.state().find_suspended(sid).unwrap();
    f.state().stage.position_of_i32(&StageWindow::Suspended(s))
}

#[test]
fn a_device_entry_pins_touch_to_its_output() {
    let mut f = Fixture::with_config(config(
        r#"
            [[input.touch.devices]]
            name = "fake-touchscreen"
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

    touch_down(&mut f, Point::<f64, Logical>::from((0.0, 0.0)), 0);

    // A device pinned to one output makes that output active, or every
    // camera and layer read afterwards acts on the wrong monitor.
    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out2),
        "a touchscreen with a matching entry must touch the entry's output"
    );
}

/// An entry with `map_to_output = "none"` opts its device out of the global
/// pin: the matched device runs the auto-detect chain (here: first output),
/// while an unmatched device would still get the global. This is what lets a
/// multi-touchscreen setup keep auto-detection for one panel and a manual
/// route for the other.
#[test]
fn a_matched_device_with_none_ignores_the_global_pin() {
    let mut f = Fixture::with_config(config(
        r#"
            [input.touch]
            map_to_output = "HEADLESS-2"

            [[input.touch.devices]]
            name = "fake-touchscreen"
            map_to_output = "none"
            "#,
    ));
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));
    // A dropped touch must not pass as landing on the first output.
    f.state().focused_output = Some(out2.clone());

    touch_down(&mut f, Point::<f64, Logical>::from((0.0, 0.0)), 0);

    assert!(
        f.state().seat.get_touch().unwrap().is_grabbed(),
        "the touch must be delivered, not dropped"
    );
    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out1),
        "a matched entry with \"none\" must skip the global pin, not land on it"
    );
    assert_ne!(*out1.name(), *out2.name(), "or this scenario tests nothing");
}

#[test]
fn an_unmatched_device_still_gets_the_global_pin() {
    let mut f = Fixture::with_config(config(
        r#"
            [input.touch]
            map_to_output = "HEADLESS-2"

            [[input.touch.devices]]
            name = "some other panel"
            map_to_output = "HEADLESS-1"
            "#,
    ));
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));

    touch_down(&mut f, Point::<f64, Logical>::from((0.0, 0.0)), 0);

    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out2),
        "a touchscreen no entry matches must fall through to the global pin"
    );
    assert_ne!(*out1.name(), *out2.name(), "or this scenario tests nothing");
}

/// A finger's motion keeps mapping through its own touchscreen's output after
/// a finger lands on another touchscreen. A cache shared by every device would
/// map the drag through the other screen's camera, so the stand-in would land
/// wherever that camera looks. Starting on the title bar drives the real
/// `on_touch_down` decoration walk.
#[test]
fn a_touch_down_on_another_touchscreen_does_not_reroute_a_drag() {
    let mut f = Fixture::with_config(config(
        r#"
            [[input.touch.devices]]
            name = "left-panel"
            map_to_output = "HEADLESS-1"

            [[input.touch.devices]]
            name = "right-panel"
            map_to_output = "HEADLESS-2"
            "#,
    ));
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));
    let sid = f
        .state()
        .insert_suspended_for_test(1, STAND_IN_AT, Size::from((400, 300)), "s", "S");
    // After the insert, so nothing re-centres out1 before the first touch.
    for (out, camera) in [(&out1, (0.0, 0.0)), (&out2, (10000.0, 10000.0))] {
        let mut os = crate::state::output_state(out);
        os.camera = Point::from(camera);
        os.zoom = 1.0;
    }
    let left = FakeDevice::touchscreen_named("left-panel");
    let right = FakeDevice::touchscreen_named("right-panel");
    let pt = |x, y| Point::<f64, Logical>::from((x, y));

    // The bar band sits directly above the stand-in's content rect.
    touch_down_screen_from(&mut f, &left, pt(450.0, 296.0), 0, 1000);
    assert!(
        f.state().seat.get_touch().unwrap().is_grabbed(),
        "the bar touch must start a grab, or this scenario tests nothing"
    );
    touch_down_screen_from(&mut f, &right, pt(500.0, 500.0), 0, 1010);
    touch_motion_screen_from(&mut f, &left, pt(570.0, 356.0), 0, 1020);

    let s = f.state().find_suspended(sid).unwrap();
    assert_eq!(
        f.state().stage.position_of_i32(&StageWindow::Suspended(s)),
        Some(STAND_IN_AT + Point::from((120, 60))),
        "a finger landing on the other touchscreen must not re-route this \
         drag through that screen's output"
    );

    touch_up_from(&mut f, &left, 0);
    touch_up_from(&mut f, &right, 0);
    f.state().dismiss_suspended(sid);
}

/// The other panel's first finger arrives on the same device slot as the one
/// dragging. It lands, moves and lifts there without the drag ever following
/// it, and the drag's own finger is still the one that ends it.
#[test]
fn a_drag_follows_only_its_own_finger_through_a_touch_on_the_other_touchscreen() {
    let (mut f, sid) = stand_in_between_panels();
    let (left, right) = (left_panel(), right_panel());

    // The bar band sits directly above the stand-in's content rect.
    touch_down_screen_from(&mut f, &left, pt(450.0, 296.0), 0, 1000);
    assert!(
        touch_grabbed(&mut f),
        "precondition: the bar touch started a drag"
    );

    touch_down_screen_from(&mut f, &right, pt(500.0, 500.0), 0, 1010);
    touch_motion_screen_from(&mut f, &right, pt(900.0, 800.0), 0, 1020);
    assert_eq!(
        stand_in_position(&mut f, sid),
        Some(STAND_IN_AT),
        "a finger moving on the other touchscreen must not drag this window"
    );

    touch_up_from(&mut f, &right, 0);
    touch_motion_screen_from(&mut f, &left, pt(570.0, 356.0), 0, 1030);
    assert_eq!(
        stand_in_position(&mut f, sid),
        Some(STAND_IN_AT + Point::from((120, 60))),
        "a lift on the other touchscreen must not end the drag"
    );

    touch_up_from(&mut f, &left, 0);
    assert!(
        !touch_grabbed(&mut f),
        "the drag's own finger lifting must end it"
    );
    f.state().dismiss_suspended(sid);
}

/// A close armed on one panel fires on its own finger's lift only, though the
/// other panel's first finger lifts from the same device slot.
#[test]
fn a_lift_on_the_other_touchscreen_does_not_fire_an_armed_close() {
    let (mut f, out1, out2) = two_panels();
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    // y = 30 leaves room above the window for its title bar to land on-screen.
    f.state().map_window(
        StageWindow::Client(window.clone()),
        Point::from((0, 30)),
        false,
    );
    give_ssd(&mut f, &window);
    park(&out1, (0.0, 0.0), 1.0);
    park(&out2, (10000.0, 10000.0), 1.0);
    let (left, right) = (left_panel(), right_panel());

    // Close button, bar 25px tall: x in [400-25-8, 400-8), y in [30-25, 30).
    touch_down_screen_from(&mut f, &left, pt(380.0, 18.0), 0, 1000);
    assert!(
        f.state().touch_state.pending_close.is_some(),
        "precondition: the finger landed on the close button and armed a close"
    );

    touch_down_screen_from(&mut f, &right, pt(500.0, 500.0), 0, 1010);
    touch_up_from(&mut f, &right, 0);
    f.roundtrip(id);
    assert!(
        !f.client(id).window(&surface).close_requested,
        "a finger lifting on the other touchscreen must not close the window"
    );

    touch_up_from(&mut f, &left, 0);
    f.roundtrip(id);
    assert!(
        f.client(id).window(&surface).close_requested,
        "the close must still fire on its own finger's lift"
    );
}

/// A close armed on a pinned window fires on its lift even when the mouse has
/// moved the active output to the other panel since the press.
#[test]
fn a_close_armed_on_a_pinned_window_fires_after_the_mouse_moves_to_the_other_output() {
    let (mut f, out1, out2) = two_panels();
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    // y = 30 leaves room above the window for its title bar to land on-screen.
    f.state().map_window(
        StageWindow::Client(window.clone()),
        Point::from((0, 30)),
        false,
    );
    give_ssd(&mut f, &window);
    park(&out1, (0.0, 0.0), 1.0);
    park(&out2, (10000.0, 10000.0), 1.0);
    f.state().pin_window(&window).unwrap();

    // Close button, bar 25px tall: x in [400-25-8, 400-8), y in [30-25, 30).
    touch_down_screen_from(&mut f, &left_panel(), pt(380.0, 18.0), 0, 1000);
    assert!(
        f.state().touch_state.pending_close.is_some(),
        "precondition: the finger landed on the pinned close button and armed a close"
    );
    pointer_relative_motion(&mut f, &FakeDevice::mouse(), pt(1920.0, 0.0));
    assert_eq!(
        f.state().active_output(),
        Some(out2),
        "precondition: the mouse moved the active output to the other panel"
    );

    touch_up_from(&mut f, &left_panel(), 0);
    f.roundtrip(id);

    assert!(
        f.client(id).window(&surface).close_requested,
        "the close must fire on its lift"
    );
}

/// A bar drag by the left panel's first finger, started after the right panel
/// touched down and lifted once: the right panel's output is cached from then,
/// so a stray event from it has an output to be mapped through.
fn drag_after_the_other_panel_touched_once() -> (Fixture, SuspendedId) {
    let (mut f, sid) = stand_in_between_panels();
    touch_down_screen_from(&mut f, &right_panel(), pt(500.0, 500.0), 0, 1000);
    touch_up_from(&mut f, &right_panel(), 0);
    touch_down_screen_from(&mut f, &left_panel(), pt(450.0, 296.0), 0, 1010);
    assert!(
        touch_grabbed(&mut f),
        "precondition: the bar touch started a drag"
    );
    (f, sid)
}

#[test]
fn a_motion_from_a_finger_that_never_landed_does_not_steer_a_drag() {
    let (mut f, sid) = drag_after_the_other_panel_touched_once();

    touch_motion_screen_from(&mut f, &right_panel(), pt(900.0, 800.0), 0, 1020);

    assert_eq!(
        stand_in_position(&mut f, sid),
        Some(STAND_IN_AT),
        "a motion for a finger its device never put down must not drag the window"
    );
    touch_up_from(&mut f, &left_panel(), 0);
    f.state().dismiss_suspended(sid);
}

#[test]
fn an_up_from_a_finger_that_never_landed_does_not_end_a_drag() {
    let (mut f, sid) = drag_after_the_other_panel_touched_once();

    touch_up_from(&mut f, &right_panel(), 0);
    touch_motion_screen_from(&mut f, &left_panel(), pt(570.0, 356.0), 0, 1020);

    assert_eq!(
        stand_in_position(&mut f, sid),
        Some(STAND_IN_AT + Point::from((120, 60))),
        "an up for a finger its device never put down must not end the drag"
    );
    touch_up_from(&mut f, &left_panel(), 0);
    f.state().dismiss_suspended(sid);
}

/// A client under a finger from each touchscreen sees two touch points, though
/// both fingers arrive on device slot 0.
#[test]
fn a_client_under_both_touchscreens_fingers_sees_each_with_its_own_id() {
    let (mut f, out1, out2) = two_panels();
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    f.state()
        .map_window(StageWindow::Client(window), Point::from((0, 0)), false);
    // The window spans screen x 0..400 on the first output, 500..900 on the
    // second.
    park(&out1, (0.0, 0.0), 1.0);
    park(&out2, (-500.0, 0.0), 1.0);
    let (left, right) = (left_panel(), right_panel());

    touch_down_screen_from(&mut f, &left, pt(200.0, 150.0), 0, 1000);
    touch_down_screen_from(&mut f, &right, pt(700.0, 100.0), 0, 1010);
    // Past the holdback: the downs are replayed to the app.
    std::thread::sleep(Duration::from_millis(80));
    f.pump(5);
    touch_motion_screen_from(&mut f, &right, pt(710.0, 110.0), 0, 1020);
    touch_motion_screen_from(&mut f, &left, pt(210.0, 160.0), 0, 1030);
    touch_up_from(&mut f, &left, 0);
    touch_up_from(&mut f, &right, 0);
    f.roundtrip(id);

    let ids = f.client(id).state.touch_ids.clone();
    let downs: Vec<i32> = ids
        .iter()
        .filter(|(event, _)| *event == TouchEvent::Down)
        .map(|&(_, id)| id)
        .collect();
    let [a, b] = downs[..] else {
        panic!("both fingers must land on the client: {ids:?}");
    };
    assert_ne!(
        a, b,
        "the two fingers must reach the client as two touch points"
    );
    assert_eq!(
        ids,
        [
            (TouchEvent::Down, a),
            (TouchEvent::Down, b),
            (TouchEvent::Motion, b),
            (TouchEvent::Motion, a),
            (TouchEvent::Up, a),
            (TouchEvent::Up, b),
        ],
        "each finger's motion and up must carry its own touch id"
    );
}

/// A finger from another touchscreen carrying a canvas pan is mapped back to
/// screen through its own output's camera. Through the pan's, its point would
/// shift whenever that camera moves, so a resting finger would keep panning,
/// and the two zooms' ratio would scale its stroke.
#[test]
fn a_finger_from_another_touchscreen_pans_by_its_own_travel_only() {
    let (mut f, out1, out2) = two_panels();
    park(&out1, (0.0, 0.0), 1.0);
    park(&out2, (10000.0, 10000.0), 0.5);
    let (left, right) = (left_panel(), right_panel());
    let camera = || crate::state::output_state(&out1).camera;

    // The left finger on empty canvas starts a pan of the first output; the
    // right one joins and carries it alone. Its first motion only breaks the
    // dead zone.
    touch_down_screen_from(&mut f, &left, pt(500.0, 500.0), 0, 1000);
    touch_down_screen_from(&mut f, &right, pt(800.0, 400.0), 0, 1010);
    touch_up_from(&mut f, &left, 0);
    touch_motion_screen_from(&mut f, &right, pt(820.0, 400.0), 0, 1020);
    let before = camera();
    touch_motion_screen_from(&mut f, &right, pt(920.0, 400.0), 0, 1030);
    let after_stroke = camera();
    for time in [1040, 1050, 1060] {
        touch_motion_screen_from(&mut f, &right, pt(920.0, 400.0), 0, time);
    }
    let after_rest = camera();

    assert_ne!(
        after_stroke, before,
        "precondition: the stroke panned the first output"
    );
    let speed = f.state().config.touch_speed;
    assert_eq!(
        after_stroke - before,
        Point::from((-100.0 * speed, 0.0)),
        "a 100 px stroke must pan the first output, at zoom 1, by 100 px"
    );
    assert_eq!(
        after_rest, after_stroke,
        "a finger resting on the other touchscreen must not keep panning"
    );
    touch_up_from(&mut f, &right, 0);
}

/// The nested backend posts a cancel behind every lift, naming the finger
/// whose up already released its seat slot. That cancel still ends the
/// sequence the other finger keeps alive, as one naming a live finger does.
#[test]
fn a_cancel_naming_a_lifted_finger_still_ends_the_live_sequence() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    touch_down_screen_at(&mut f, pt(100.0, 100.0), 0, 1000);
    touch_down_screen_at(&mut f, pt(300.0, 300.0), 1, 1010);
    touch_up(&mut f, 0);
    assert!(
        touch_grabbed(&mut f),
        "precondition: the finger still down keeps the gesture alive"
    );

    touch_cancel(&mut f);

    assert!(
        !touch_grabbed(&mut f),
        "a cancel naming a finger that already lifted must still end the sequence"
    );
}

const TOUCH_OFF: &str = "[input.touch]\nenable = false\n";

/// A drag whose finger is down when a reload disables touch still follows that
/// finger and ends on its lift, so the next touch after re-enabling starts a
/// sequence of its own instead of steering the old drag from the same slot.
#[test]
fn a_drag_ends_on_its_lift_after_a_reload_disables_touch() {
    let mut f = Fixture::new();
    let out = f.add_output(1, (1920, 1080));
    let sid = f
        .state()
        .insert_suspended_for_test(1, STAND_IN_AT, Size::from((400, 300)), "s", "S");
    park(&out, (0.0, 0.0), 1.0);

    // The bar band sits directly above the stand-in's content rect.
    touch_down_screen_at(&mut f, pt(450.0, 296.0), 0, 1000);
    assert!(
        touch_grabbed(&mut f),
        "precondition: the bar touch started a drag"
    );

    f.state().reload_config_from_contents(TOUCH_OFF);
    touch_motion_screen_at(&mut f, pt(570.0, 356.0), 0, 1010);
    let dragged = STAND_IN_AT + Point::from((120, 60));
    assert_eq!(
        stand_in_position(&mut f, sid),
        Some(dragged),
        "the drag must still follow its finger after a reload disabled touch"
    );
    touch_up(&mut f, 0);
    assert!(
        !touch_grabbed(&mut f),
        "a lift after a reload disabled touch must still end the drag"
    );

    f.state().reload_config_from_contents("");
    touch_down_screen_at(&mut f, pt(1500.0, 800.0), 0, 2000);
    touch_motion_screen_at(&mut f, pt(1600.0, 900.0), 0, 2010);
    assert_eq!(
        stand_in_position(&mut f, sid),
        Some(dragged),
        "a touch after re-enabling must not drag the old window"
    );
    touch_up(&mut f, 0);
    f.state().dismiss_suspended(sid);
    // Reload queues a headless-output mode intent the fixture never drains.
    f.state().pending_mode_changes.clear();
}

/// A finger the app already holds still reaches it with its up after a reload
/// disables touch, so the app is not left with a touch point that never ends.
#[test]
fn a_forwarded_finger_still_lifts_on_its_client_after_a_reload_disables_touch() {
    let mut f = Fixture::new();
    let out = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    f.state()
        .map_window(StageWindow::Client(window), Point::from((0, 0)), false);
    park(&out, (0.0, 0.0), 1.0);

    touch_down_screen_at(&mut f, pt(200.0, 150.0), 0, 1000);
    // Past the holdback: the down is replayed to the app.
    std::thread::sleep(Duration::from_millis(80));
    f.pump(5);
    f.roundtrip(id);
    assert!(
        f.client(id).state.touch_events.contains(&TouchEvent::Down),
        "precondition: the client saw the finger land"
    );

    f.state().reload_config_from_contents(TOUCH_OFF);
    touch_up(&mut f, 0);
    f.roundtrip(id);

    assert!(
        f.client(id).state.touch_events.contains(&TouchEvent::Up),
        "the client must see its finger lift after a reload disabled touch"
    );
    f.state().pending_mode_changes.clear();
}

/// A close button pressed before a reload disables touch closes the window on
/// its lift, as it would with touch on, and leaves nothing armed for the next
/// finger on the same slot.
#[test]
fn a_close_pressed_before_a_reload_disables_touch_still_fires_on_its_lift() {
    let mut f = Fixture::new();
    let out = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    // y = 30 leaves room above the window for its title bar to land on-screen.
    f.state().map_window(
        StageWindow::Client(window.clone()),
        Point::from((0, 30)),
        false,
    );
    give_ssd(&mut f, &window);
    park(&out, (0.0, 0.0), 1.0);

    // Close button, bar 25px tall: x in [400-25-8, 400-8), y in [30-25, 30).
    touch_down_screen_at(&mut f, pt(380.0, 18.0), 0, 1000);
    assert!(
        f.state().touch_state.pending_close.is_some(),
        "precondition: the finger landed on the close button and armed a close"
    );

    f.state().reload_config_from_contents(TOUCH_OFF);
    touch_up(&mut f, 0);
    f.roundtrip(id);
    assert!(
        f.client(id).window(&surface).close_requested,
        "the lift must close the window after a reload disabled touch"
    );
    assert!(
        f.state().touch_state.pending_close.is_none(),
        "the lift must leave no close armed"
    );

    f.state().reload_config_from_contents("");
    touch_down_screen_at(&mut f, pt(200.0, 18.0), 0, 2000);
    touch_motion_screen_at(&mut f, pt(300.0, 78.0), 0, 2010);
    touch_up(&mut f, 0);
    assert_eq!(
        f.state()
            .stage
            .position_of_i32(&StageWindow::Client(window)),
        Some(Point::from((100, 90))),
        "a title-bar drag after re-enabling must move the window"
    );
    assert!(
        !touch_grabbed(&mut f),
        "a title-bar drag after re-enabling must end on its lift"
    );
    f.state().pending_mode_changes.clear();
}

/// Asserts the escalation cancelled the client's touches and that each of
/// `touches` got a replayed motion, every one at that touch's down position.
fn assert_replay_stays_at_the_down(f: &mut Fixture, client: ClientId, touches: &[i32]) {
    let state = &f.client(client).state;
    assert!(
        state.touch_events.contains(&TouchEvent::Cancel),
        "precondition: the escalation cancelled the client's touches: {:?}",
        state.touch_events
    );
    for &touch in touches {
        let told: Vec<(TouchEvent, (f64, f64))> = state
            .touch_positions
            .iter()
            .filter(|(_, id, _)| *id == touch)
            .map(|&(event, _, pos)| (event, pos))
            .collect();
        let [(TouchEvent::Down, down), ref replays @ ..] = told[..] else {
            panic!("touch {touch} must start with its down: {told:?}");
        };
        assert!(
            !replays.is_empty(),
            "precondition: touch {touch} got a replayed motion: {told:?}"
        );
        for &(event, pos) in replays {
            assert_eq!(
                pos, down,
                "touch {touch}: {event:?} at {pos:?} must equal its down at {down:?}"
            );
        }
    }
}

fn downs_forwarded(f: &mut Fixture, client: ClientId) -> Vec<i32> {
    f.client(client)
        .state
        .touch_ids
        .iter()
        .filter(|(event, _)| *event == TouchEvent::Down)
        .map(|&(_, id)| id)
        .collect()
}

/// When a third finger escalates the sequence from the app to a system
/// gesture, the position replayed for a finger from the touchscreen that did
/// not start it is still where that finger landed: it is mapped through its
/// own output's camera and zoom.
#[test]
fn an_escalation_replays_a_finger_from_the_other_touchscreen_at_its_down() {
    let (mut f, out1, out2) = two_panels();
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    f.state()
        .map_window(StageWindow::Client(window), Point::from((0, 0)), false);
    // The window spans screen x 600..800 on the second output. A finger there
    // mapped through the first output's camera or zoom lands hundreds of px off.
    park(&out1, (0.0, 0.0), 1.0);
    park(&out2, (-1200.0, 0.0), 0.5);
    let (left, right) = (left_panel(), right_panel());

    touch_down_screen_from(&mut f, &left, pt(200.0, 150.0), 0, 1000);
    touch_down_screen_from(&mut f, &right, pt(700.0, 100.0), 0, 1010);
    std::thread::sleep(Duration::from_millis(80));
    f.pump(5);
    f.roundtrip(id);
    let forwarded = downs_forwarded(&mut f, id);
    // Three fingers cross into the tier the default config binds.
    touch_down_screen_from(&mut f, &left, pt(100.0, 250.0), 1, 1100);
    f.roundtrip(id);

    let [a, b] = forwarded[..] else {
        panic!("precondition: both downs must reach the client: {forwarded:?}");
    };
    assert_replay_stays_at_the_down(&mut f, id, &[a, b]);
    touch_up_from(&mut f, &left, 0);
    touch_up_from(&mut f, &left, 1);
    touch_up_from(&mut f, &right, 0);
}

/// The same escalation on a single touchscreen replays each forwarded finger
/// at its down position.
#[test]
fn an_escalation_replays_each_finger_of_one_touchscreen_at_its_down() {
    let (mut f, out1, _out2) = two_panels();
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    f.state()
        .map_window(StageWindow::Client(window), Point::from((0, 0)), false);
    park(&out1, (0.0, 0.0), 1.0);
    let left = left_panel();

    touch_down_screen_from(&mut f, &left, pt(200.0, 150.0), 0, 1000);
    touch_down_screen_from(&mut f, &left, pt(300.0, 100.0), 1, 1010);
    std::thread::sleep(Duration::from_millis(80));
    f.pump(5);
    f.roundtrip(id);
    let forwarded = downs_forwarded(&mut f, id);
    touch_down_screen_from(&mut f, &left, pt(100.0, 250.0), 2, 1100);
    f.roundtrip(id);

    let [a, b] = forwarded[..] else {
        panic!("precondition: both downs must reach the client: {forwarded:?}");
    };
    assert_replay_stays_at_the_down(&mut f, id, &[a, b]);
    for slot in 0..3 {
        touch_up_from(&mut f, &left, slot);
    }
}

/// A client asking to move its window off a finger gets a move on that
/// finger's panel, even when the mouse has since taken the focused output to
/// the other one. On the other output's camera the finger would read as far
/// off screen, arming an edge pan there that drags the window with it.
#[test]
fn a_clients_touch_move_runs_on_the_fingers_output() {
    let (mut f, out1, out2) = two_panels();
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    f.state().map_window(
        StageWindow::Client(window.clone()),
        Point::from((0, 0)),
        false,
    );
    park(&out1, (0.0, 0.0), 1.0);
    park(&out2, (10000.0, 10000.0), 1.0);
    let left = left_panel();

    touch_down_screen_from(&mut f, &left, pt(200.0, 150.0), 0, 1000);
    // Past the holdback: the down is replayed to the app.
    std::thread::sleep(Duration::from_millis(80));
    f.pump(5);
    pointer_relative_motion(&mut f, &FakeDevice::mouse(), pt(2500.0, 0.0));
    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out2),
        "test setup bug: the mouse must have taken the focused output to the second panel"
    );

    f.client(id).window(&surface).move_(1);
    f.double_roundtrip(id);
    assert!(
        f.state()
            .seat
            .get_touch()
            .unwrap()
            .with_grab(|_, g| g.is::<crate::grabs::MoveGrab>())
            .unwrap_or(false),
        "test setup bug: the request must start a touch move"
    );
    touch_motion_screen_from(&mut f, &left, pt(320.0, 210.0), 0, 1100);
    for _ in 0..5 {
        f.state().tick_viewports(super::TICK);
    }

    assert_eq!(
        f.state()
            .stage
            .position_of_i32(&StageWindow::Client(window)),
        Some(Point::from((120, 60))),
        "the window must follow the finger's travel"
    );
    assert_eq!(
        crate::state::output_state(&out2).camera,
        Point::from((10000.0, 10000.0)),
        "the other output's camera must not move"
    );
    assert!(
        f.state().touch_state.edge_pan.is_none(),
        "a finger mid-screen must arm no edge pan"
    );
    touch_up_from(&mut f, &left, 0);
}

/// A second move request for the finger already moving the window leaves that
/// move running: restarted from the window's moved position, it would carry
/// the window the finger's travel so far twice.
#[test]
fn a_repeated_touch_move_request_moves_the_window_by_the_finger_once() {
    let (mut f, out1, _out2) = two_panels();
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    f.state().map_window(
        StageWindow::Client(window.clone()),
        Point::from((0, 0)),
        false,
    );
    park(&out1, (0.0, 0.0), 1.0);
    let left = left_panel();
    let touch_moving = |f: &mut Fixture| {
        f.state()
            .seat
            .get_touch()
            .unwrap()
            .with_grab(|_, g| g.is::<crate::grabs::MoveGrab>())
            .unwrap_or(false)
    };

    touch_down_screen_from(&mut f, &left, pt(200.0, 150.0), 0, 1000);
    // Past the holdback: the down is replayed to the app.
    std::thread::sleep(Duration::from_millis(80));
    f.pump(5);
    f.client(id).window(&surface).move_(1);
    f.double_roundtrip(id);
    assert!(
        touch_moving(&mut f),
        "test setup bug: the request must start a touch move"
    );
    touch_motion_screen_from(&mut f, &left, pt(260.0, 180.0), 0, 1050);

    f.client(id).window(&surface).move_(1);
    f.double_roundtrip(id);
    assert!(
        touch_moving(&mut f),
        "the repeated request must leave the move running"
    );
    touch_motion_screen_from(&mut f, &left, pt(320.0, 210.0), 0, 1100);
    for _ in 0..5 {
        f.state().tick_viewports(super::TICK);
    }

    assert_eq!(
        f.state()
            .stage
            .position_of_i32(&StageWindow::Client(window)),
        Some(Point::from((120, 60))),
        "the window moves by the finger's travel, once"
    );
    touch_up_from(&mut f, &left, 0);
}
