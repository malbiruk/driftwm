//! A window held in the edge zone while the view pans stays under the pointer
//! or finger instead of snapping to each window that slides past. Snapping
//! comes back with the first motion out of the zone.

use smithay::backend::input::{ButtonState, InputTime};
use smithay::input::pointer::{ButtonEvent, Focus, GrabStartData, MotionEvent};
use smithay::input::touch::{
    GrabStartData as TouchStart, MotionEvent as TouchMotion, UpEvent as TouchUp,
};
use smithay::output::Output;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};

use driftwm::config::BTN_LEFT;

use crate::grabs::MoveGrab;
use crate::state::{StageWindow, SuspendedId};

use super::input_backend::{FakeDevice, key_press, key_release, pointer_to_screen, press, release};
use super::{Fixture, TICK, canvas_loc, config, map_window, park_view, window_by_app_id};

const KEY_LEFTALT: u32 = 56;

/// Screen row of every pointer and finger position in this file.
const ROW: f64 = 450.0;
/// The held stand-in's size, and the gap a snap leaves between two windows.
const WIDTH: f64 = 401.0;
const GAP: f64 = 12.0;

/// The values the snap tests depend on, written out so a changed default cannot
/// empty them. The latency is long enough that a slow runner never ends the wait
/// at an edge shared with a monitor.
const PINNED: &str = "[snap]\ngap = 12.0\ndistance = 24.0\nbreak_force = 32.0\n\n[navigation.edge_pan]\nzone = 100.0\nlatency_ms = 3600000\n";

fn pt(x: f64, y: f64) -> Point<f64, Logical> {
    Point::from((x, y))
}

/// Canvas point under screen point (`x`, [`ROW`]).
fn canvas_at(f: &mut Fixture, x: f64) -> Point<f64, Logical> {
    f.state().camera() + pt(x, ROW)
}

fn place_at_origin(f: &mut Fixture) {
    park_view(f, pt(0.0, 0.0), 1.0);
}

/// Three windows whose tops and edges pass within snap distance of a window
/// held at (1700, 300) while the view pans right under it.
fn windows_to_slide_past(f: &mut Fixture) {
    for (app_id, at) in [
        ("p1", (2400, 310)),
        ("p2", (3000, 290)),
        ("p3", (3700, 300)),
    ] {
        let id = f.add_client();
        map_window(f, id, app_id, (300, 300));
        let window = window_by_app_id(f, app_id).unwrap();
        f.state().map_window(StageWindow::Client(window), at, true);
    }
}

/// Where `held` sits relative to a pointer at screen (`pointer_x`, [`ROW`]).
fn offset_from_pointer(f: &mut Fixture, held: &StageWindow, pointer_x: f64) -> (f64, f64) {
    let loc = f.state().stage.position_of(held).unwrap();
    let camera = f.state().camera();
    (loc.x() - camera.x - pointer_x, loc.y() - camera.y - ROW)
}

fn assert_offset(actual: (f64, f64), expected: (f64, f64), when: &str) {
    assert!(
        (actual.0 - expected.0).abs() <= 1.0 && (actual.1 - expected.1).abs() <= 1.0,
        "{when}: the window sits {actual:?} from the pointer, was {expected:?}"
    );
}

/// Hold `held` in the right edge zone for 90 ticks with periodic motions inside
/// it. `move_to` puts the pointer or finger at a screen x on [`ROW`]. Returns
/// the window's offset from the pointer and the pointer's last x.
fn hold_in_the_zone(
    f: &mut Fixture,
    held: &StageWindow,
    mut move_to: impl FnMut(&mut Fixture, f64),
) -> ((f64, f64), f64) {
    let mut x = 1900.0;
    move_to(f, x);
    let before = offset_from_pointer(f, held, x);
    let start = f.state().camera().x;
    for tick in 0..90 {
        f.state().tick_viewports(TICK);
        if tick % 7 == 3 {
            x = 1900.0 + f64::from(tick % 3) * 4.0;
            move_to(f, x);
        }
        assert_offset(
            offset_from_pointer(f, held, x),
            before,
            &format!("tick {tick}"),
        );
    }
    assert!(
        f.state().camera().x - start > 1000.0,
        "precondition: the view panned past the other windows"
    );
    (before, x)
}

/// A stand-in at `at` grabbed at screen (1100, [`ROW`]) on `output`; the pointer
/// at screen x puts it at canvas x - 100.
fn drag_stand_in(f: &mut Fixture, at: (i32, i32), output: Output) -> (SuspendedId, StageWindow) {
    let sid = f
        .state()
        .insert_suspended_for_test(1, at, Size::from((WIDTH as i32, 301)), "s", "S");
    let stand_in = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    let pointer = f.state().seat.get_pointer().unwrap();
    let start = GrabStartData {
        focus: None,
        button: BTN_LEFT,
        location: pt(1100.0, ROW),
    };
    let grab = MoveGrab::new(start, sid, canvas_loc(at.into()), output, Vec::new());
    pointer.set_grab(f.state(), grab, SERIAL_COUNTER.next_serial(), Focus::Clear);
    (sid, stand_in)
}

/// A stand-in for the drag to snap to.
fn add_target(f: &mut Fixture, at: (i32, i32)) -> SuspendedId {
    f.state()
        .insert_suspended_for_test(2, at, Size::from((301, 301)), "t", "T")
}

fn stand_in_pointer_to(f: &mut Fixture, x: f64) {
    let location = canvas_at(f, x);
    let pointer = f.state().seat.get_pointer().unwrap();
    pointer.motion(
        f.state(),
        None,
        &MotionEvent {
            location,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::from_millis(0),
        },
    );
}

fn release_stand_in(f: &mut Fixture) {
    let pointer = f.state().seat.get_pointer().unwrap();
    pointer.button(
        f.state(),
        &ButtonEvent {
            button: BTN_LEFT,
            state: ButtonState::Released,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::from_millis(0),
        },
    );
}

fn canvas_x(f: &mut Fixture, window: &StageWindow) -> f64 {
    f.state().stage.position_of(window).unwrap().x()
}

#[test]
fn a_window_held_in_the_edge_zone_stays_under_the_pointer_while_windows_slide_past() {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let a = window_by_app_id(&mut f, "a").unwrap();
    f.state()
        .map_window(StageWindow::Client(a.clone()), (300, 300), true);
    windows_to_slide_past(&mut f);
    place_at_origin(&mut f);
    let held = StageWindow::Client(a);
    let mouse = FakeDevice::mouse();
    key_press(&mut f, KEY_LEFTALT);
    pointer_to_screen(&mut f, &mouse, pt(500.0, ROW));
    press(&mut f, &mouse, BTN_LEFT);

    let (before, x) = hold_in_the_zone(&mut f, &held, |f, x| {
        pointer_to_screen(f, &mouse, pt(x, ROW));
    });

    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTALT);
    assert_offset(
        offset_from_pointer(&mut f, &held, x),
        before,
        "after the release",
    );
}

#[test]
fn a_stand_in_held_in_the_edge_zone_stays_under_the_pointer_while_windows_slide_past() {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let out = f.add_output(1, (1920, 1080));
    windows_to_slide_past(&mut f);
    place_at_origin(&mut f);
    let (sid, held) = drag_stand_in(&mut f, (1000, 300), out);

    let (before, x) = hold_in_the_zone(&mut f, &held, stand_in_pointer_to);

    release_stand_in(&mut f);
    assert_offset(
        offset_from_pointer(&mut f, &held, x),
        before,
        "after the release",
    );
    f.state().dismiss_suspended(sid);
}

#[test]
fn a_window_held_in_the_edge_zone_by_a_finger_stays_under_it_while_windows_slide_past() {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let out = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let a = window_by_app_id(&mut f, "a").unwrap();
    f.state()
        .map_window(StageWindow::Client(a.clone()), (300, 300), true);
    windows_to_slide_past(&mut f);
    place_at_origin(&mut f);
    let held = StageWindow::Client(a);
    let slot = smithay::backend::input::TouchSlot::from(Some(0));
    let at = pt(500.0, ROW);
    let start = TouchStart {
        focus: None,
        slot,
        location: at,
    };
    let grab = f
        .state()
        .build_touch_move_grab(at, start, out, 1, false)
        .expect("a window under the finger");
    let touch = f.state().seat.get_touch().unwrap();
    touch.set_grab(f.state(), grab, SERIAL_COUNTER.next_serial());

    let (before, x) = hold_in_the_zone(&mut f, &held, |f, x| {
        let location = canvas_at(f, x);
        let touch = f.state().seat.get_touch().unwrap();
        touch.motion(
            f.state(),
            None,
            &TouchMotion {
                slot,
                location,
                time: InputTime::from_millis(0),
            },
        );
    });

    touch.up(
        f.state(),
        &TouchUp {
            slot,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::from_millis(0),
        },
    );
    assert_offset(
        offset_from_pointer(&mut f, &held, x),
        before,
        "after the finger lifts",
    );
}

#[test]
fn a_snap_is_let_go_by_the_motion_that_enters_the_edge_zone() {
    let mut f = Fixture::with_config(config(PINNED));
    let out = f.add_output(1, (1920, 1080));
    place_at_origin(&mut f);
    let snapped_x = 1708.0;
    let target = add_target(&mut f, ((snapped_x + WIDTH + GAP) as i32, 300));
    let (sid, held) = drag_stand_in(&mut f, (1000, 300), out);

    stand_in_pointer_to(&mut f, 1810.0);
    assert_eq!(
        canvas_x(&mut f, &held),
        snapped_x,
        "precondition: snapped to the target outside the zone"
    );

    // 12 px, inside the break force: only the zone lets the snap go.
    stand_in_pointer_to(&mut f, 1822.0);
    assert_eq!(canvas_x(&mut f, &held), 1722.0);

    release_stand_in(&mut f);
    f.state().dismiss_suspended(sid);
    f.state().dismiss_suspended(target);
}

#[test]
fn the_first_motion_out_of_the_edge_zone_snaps_at_once() {
    let mut f = Fixture::with_config(config(PINNED));
    f.skip_baseline_check();
    let out = f.add_output(1, (1920, 1080));
    place_at_origin(&mut f);
    let (sid, held) = drag_stand_in(&mut f, (1000, 300), out);
    stand_in_pointer_to(&mut f, 1822.0);
    for _ in 0..10 {
        f.state().tick_viewports(TICK);
    }
    let camera = f.state().camera().x.floor() as i32;
    assert!(camera > 0, "precondition: the view panned");
    let target_x = camera + 1600 + (WIDTH + GAP) as i32 + 10;
    let target = add_target(&mut f, (target_x, 300));

    stand_in_pointer_to(&mut f, 1700.0);

    assert_eq!(
        canvas_x(&mut f, &held),
        f64::from(target_x) - WIDTH - GAP,
        "the window snaps beside the target, GAP px away"
    );
    release_stand_in(&mut f);
    f.state().dismiss_suspended(sid);
    f.state().dismiss_suspended(target);
}

#[test]
fn a_snap_held_before_the_edge_zone_does_not_block_the_snap_after_it() {
    let mut f = Fixture::with_config(config(PINNED));
    let out = f.add_output(1, (1920, 1080));
    place_at_origin(&mut f);
    let first_x = 1708.0;
    let first = add_target(&mut f, ((first_x + WIDTH + GAP) as i32, 300));
    let (sid, held) = drag_stand_in(&mut f, (1000, 300), out);
    stand_in_pointer_to(&mut f, 1810.0);
    assert_eq!(
        canvas_x(&mut f, &held),
        first_x,
        "precondition: snapped to the first target outside the zone"
    );
    stand_in_pointer_to(&mut f, 1900.0);
    for _ in 0..30 {
        f.state().tick_viewports(TICK);
    }
    let camera = f.state().camera().x.floor() as i32;
    assert!(camera > 200, "precondition: the view panned away from it");
    let target_x = camera + 1600 + (WIDTH + GAP) as i32 + 10;
    let second = add_target(&mut f, (target_x, 300));

    stand_in_pointer_to(&mut f, 1700.0);

    assert_eq!(
        canvas_x(&mut f, &held),
        f64::from(target_x) - WIDTH - GAP,
        "the window snaps beside the new target, GAP px away"
    );
    release_stand_in(&mut f);
    f.state().dismiss_suspended(sid);
    f.state().dismiss_suspended(first);
    f.state().dismiss_suspended(second);
}

#[test]
fn a_drag_with_the_edge_pan_turned_off_snaps_in_the_zone() {
    let mut f = Fixture::with_config(config(
        "[navigation.edge_pan]\nspeed_min = 0.0\nspeed_max = 0.0\n",
    ));
    let out = f.add_output(1, (1920, 1080));
    place_at_origin(&mut f);
    let snapped_x = 1740.0;
    let target = add_target(&mut f, ((snapped_x + WIDTH + GAP) as i32, 300));
    let (sid, held) = drag_stand_in(&mut f, (1000, 300), out);

    stand_in_pointer_to(&mut f, 1830.0);
    for _ in 0..10 {
        f.state().tick_viewports(TICK);
    }

    assert_eq!(f.state().camera().x, 0.0, "precondition: the view stays");
    assert_eq!(canvas_x(&mut f, &held), snapped_x);
    release_stand_in(&mut f);
    f.state().dismiss_suspended(sid);
    f.state().dismiss_suspended(target);
}

#[test]
fn a_drag_held_at_an_edge_shared_with_a_monitor_does_not_snap_while_the_pan_waits() {
    let mut f = Fixture::with_config(config(PINNED));
    let out = f.add_output(1, (1920, 1080));
    f.add_output(2, (1920, 1080));
    place_at_origin(&mut f);
    let target = add_target(&mut f, (1740 + (WIDTH + GAP) as i32, 300));
    let (sid, held) = drag_stand_in(&mut f, (1000, 300), out);

    stand_in_pointer_to(&mut f, 1830.0);
    for _ in 0..3 {
        f.state().tick_viewports(TICK);
    }

    assert_eq!(
        f.state().camera().x,
        0.0,
        "precondition: the pan still waits"
    );
    assert_eq!(canvas_x(&mut f, &held), 1730.0);
    release_stand_in(&mut f);
    f.state().dismiss_suspended(sid);
    f.state().dismiss_suspended(target);
}
