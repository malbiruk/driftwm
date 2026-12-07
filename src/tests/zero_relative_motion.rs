//! A pointer motion the compositor makes itself (the pull re-seating a resting
//! cursor, a camera warp under a grab, the fullscreen entry's re-seat, a scroll
//! pan) carries a zero `relative_motion` in its frame while the last device
//! motion was relative, and stays motion-only with only absolute devices.
//! Before any device motion the pointer devices present decide. Why:
//! `dev/docs/caveats.md`.
//!
//! Scenarios that expect the zero event mostly start with one relative mouse
//! motion, which arms it. The ones before any device motion rest the cursor
//! with no device event and set the pointer devices on the state, which the
//! fixture has no libinput to count.

use smithay::desktop::Window;
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_surface::WlSurface;

use driftwm::config::{Action, BTN_LEFT, Direction};

use crate::grabs::PanGrab;
use crate::input::{PointerDevices, PointerGrabKind, PointerMotionKind};
use crate::state::StageWindow;

use super::client::{ClientId, PointerLog, PointerLogEvent};
use super::input_backend::{
    FakeDevice, key_press, key_release, pen_proximity_in, pen_tip_down, pen_tip_up, pen_to,
    pointer_relative_motion, pointer_to, press, release, tablet_added, trackpad_scroll,
};
use super::{
    Fixture, MAX_TICKS, TICK, config, map_window, park_view, pointer_focus, server_surface, settle,
    window_by_app_id,
};

const ZERO: PointerLogEvent = PointerLogEvent::RelativeMotion {
    dx: 0.0,
    dy: 0.0,
    dx_unaccel: 0.0,
    dy_unaccel: 0.0,
};

/// evdev code of the left Super key, the default `mod_key`.
const KEY_LEFTMETA: u32 = 125;

/// What [`cursor_on_a_window`] sets up.
struct Scene {
    id: ClientId,
    surface: WlSurface,
    window: Window,
    log: PointerLog,
}

/// A window with the cursor resting on it, put there by absolute motion, and a
/// relative pointer log on its client with the setup cleared out of it.
fn cursor_on_a_window(f: &mut Fixture) -> Scene {
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(f, id, "w", (400, 300));
    settle(f);
    let window = window_by_app_id(f, "w").unwrap();
    let origin = f.state().stage.position_of_i32(&window).unwrap().to_f64();
    pointer_to(f, &FakeDevice::mouse(), origin + Point::from((100.0, 80.0)));
    let log = f.client(id).relative_pointer_log();
    f.roundtrip(id);
    assert_eq!(
        pointer_focus(f),
        Some(server_surface(&window)),
        "test setup bug: the cursor must rest on the window"
    );
    log.clear();
    Scene {
        id,
        surface,
        window,
        log,
    }
}

/// [`cursor_on_a_window`] without a device event, so the pointer devices
/// decide the zero event.
fn cursor_on_a_window_before_any_device_motion(f: &mut Fixture) -> Scene {
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(f, id, "w", (400, 300));
    settle(f);
    let window = window_by_app_id(f, "w").unwrap();
    let origin = f.state().stage.position_of_i32(&window).unwrap().to_f64();
    let pointer = f.state().seat.get_pointer().unwrap();
    pointer.set_location(origin + Point::from((100.0, 80.0)));
    let log = f.client(id).relative_pointer_log();
    f.roundtrip(id);
    assert_eq!(
        pointer_focus(f),
        Some(server_surface(&window)),
        "test setup bug: the pull must enter the window under the cursor"
    );
    log.clear();
    Scene {
        id,
        surface,
        window,
        log,
    }
}

fn assert_no_device_motion_yet(f: &mut Fixture) {
    assert_eq!(
        f.state().last_device_motion,
        None,
        "test setup bug: no pointer device may have moved, or the last device \
         motion decides instead of the pointer devices"
    );
}

/// One relative motion from a mouse, which arms the zero event, cleared out of
/// the log.
fn move_the_mouse(f: &mut Fixture, id: ClientId, log: &PointerLog) {
    pointer_relative_motion(f, &FakeDevice::mouse(), Point::from((1.0, 1.0)));
    f.roundtrip(id);
    log.clear();
}

fn pan_the_camera(f: &mut Fixture, id: ClientId) {
    pan_the_camera_towards(f, id, Direction::Right);
}

/// Pan one step and tick the flight home, with a loop iteration after every
/// tick, so each step of the camera reaches the client.
fn pan_the_camera_towards(f: &mut Fixture, id: ClientId, direction: Direction) {
    f.state().execute_action(&Action::PanViewport(direction));
    tick_the_flight_home(f, id);
}

fn tick_the_flight_home(f: &mut Fixture, id: ClientId) {
    for _ in 0..MAX_TICKS {
        if f.state().camera_target().is_none() && f.state().zoom_target().is_none() {
            return;
        }
        f.state().tick_viewports(TICK);
        f.roundtrip(id);
    }
    panic!("the camera did not land within {MAX_TICKS} ticks");
}

/// Frames that tell the client where the pointer is: an `enter` or a `motion`.
fn position_frames(log: &PointerLog) -> Vec<Vec<PointerLogEvent>> {
    log.frames()
        .into_iter()
        .filter(|frame| {
            frame.iter().any(|e| {
                matches!(
                    e,
                    PointerLogEvent::Enter { .. } | PointerLogEvent::Motion { .. }
                )
            })
        })
        .collect()
}

fn relative_motions(frame: &[PointerLogEvent]) -> Vec<PointerLogEvent> {
    frame
        .iter()
        .filter(|e| matches!(e, PointerLogEvent::RelativeMotion { .. }))
        .copied()
        .collect()
}

fn assert_each_position_carries_a_zero_relative_motion(log: &PointerLog, what: &str) {
    let frames = position_frames(log);
    assert!(
        !frames.is_empty(),
        "test setup bug: {what} must reach the client, or this scenario tests \
         nothing: {:?}",
        log.frames()
    );
    for frame in &frames {
        assert_eq!(
            relative_motions(frame),
            vec![ZERO],
            "{what}: every frame with an enter or a motion carries exactly one zero \
             relative motion: {frame:?}"
        );
    }
}

fn assert_no_relative_motion(log: &PointerLog, what: &str) {
    let frames = position_frames(log);
    assert!(
        !frames.is_empty(),
        "test setup bug: {what} must reach the client, or this scenario tests \
         nothing: {:?}",
        log.frames()
    );
    assert!(
        frames
            .iter()
            .all(|frame| relative_motions(frame).is_empty()),
        "{what} carries no relative motion: {frames:?}"
    );
}

/// The pull re-seats a cursor the camera slides a window under.
#[test]
fn a_camera_pan_under_a_resting_cursor_frames_each_motion_with_a_zero_relative_motion() {
    let mut f = Fixture::new();
    let s = cursor_on_a_window(&mut f);
    move_the_mouse(&mut f, s.id, &s.log);

    pan_the_camera(&mut f, s.id);

    assert_each_position_carries_a_zero_relative_motion(&s.log, "a camera pan");
}

/// A held button keeps smithay's click grab forwarding to the window, so the
/// camera's warps reach the client from the warp itself rather than the pull.
#[test]
fn a_camera_flight_under_a_held_click_frames_each_warp_with_a_zero_relative_motion() {
    let mut f = Fixture::new();
    let s = cursor_on_a_window(&mut f);
    move_the_mouse(&mut f, s.id, &s.log);
    let mouse = FakeDevice::mouse();
    press(&mut f, &mouse, BTN_LEFT);
    let pointer = f.state().seat.get_pointer().unwrap();
    assert_eq!(
        f.state().pointer_grab_kind(&pointer),
        PointerGrabKind::Click,
        "test setup bug: a plain press on window content must install the click grab"
    );
    f.roundtrip(s.id);
    s.log.clear();

    pan_the_camera(&mut f, s.id);

    assert_each_position_carries_a_zero_relative_motion(
        &s.log,
        "a camera flight under a held click",
    );
    release(&mut f, &mouse, BTN_LEFT);
}

/// The entry re-seats the window it fullscreens under the cursor; the cursor
/// already holds focus there, so the re-seat is a motion, not an enter.
#[test]
fn a_fullscreen_entry_under_a_resting_cursor_frames_its_re_seat_with_a_zero_relative_motion() {
    let mut f = Fixture::new();
    let s = cursor_on_a_window(&mut f);
    move_the_mouse(&mut f, s.id, &s.log);
    let output = f.state().active_output().unwrap();

    f.state().enter_fullscreen(&s.window, Some(output));
    f.roundtrip(s.id);

    assert_each_position_carries_a_zero_relative_motion(&s.log, "a fullscreen entry");
}

#[test]
fn a_scroll_pan_under_a_resting_cursor_frames_its_motion_with_a_zero_relative_motion() {
    let mut f = Fixture::with_config(config(
        "[mouse.on-window]\n\"trackpad-scroll\" = \"pan-viewport\"\n",
    ));
    let s = cursor_on_a_window(&mut f);
    move_the_mouse(&mut f, s.id, &s.log);

    trackpad_scroll(&mut f, &FakeDevice::touchpad());
    f.roundtrip(s.id);

    assert_each_position_carries_a_zero_relative_motion(&s.log, "a scroll pan");
}

/// The map seats the new window under the cursor with an enter, and an odd
/// size leaves the camera flight that centres it a half-pixel move, which
/// reaches the client as motion.
#[test]
fn a_window_mapped_under_a_resting_cursor_gets_its_enter_and_motion_with_a_zero_relative_motion() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let log = f.client(id).relative_pointer_log();
    f.roundtrip(id);
    let viewport_centre = f.state().camera() + Point::from((960.0, 540.0));
    pointer_to(&mut f, &FakeDevice::mouse(), viewport_centre);
    move_the_mouse(&mut f, id, &log);

    map_window(&mut f, id, "w", (401, 301));
    tick_the_flight_home(&mut f, id);

    let frames = log.frames();
    let has = |kind: fn(&PointerLogEvent) -> bool| frames.iter().flatten().any(kind);
    assert!(
        has(|e| matches!(e, PointerLogEvent::Enter { .. }))
            && has(|e| matches!(e, PointerLogEvent::Motion { .. })),
        "test setup bug: the map must enter the window under the cursor and its \
         flight must move it there: {frames:?}"
    );
    assert_each_position_carries_a_zero_relative_motion(&log, "a window mapping");
}

/// smithay sends relative motion to the surface that has focus once the motion
/// is through, so the window the cursor left gets its leave alone and the one
/// it entered gets the zero event, each in its own client's frame.
#[test]
fn the_zero_relative_motion_goes_to_the_window_that_slides_under_a_resting_cursor() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let a = f.add_client();
    let b = f.add_client();
    map_window(&mut f, a, "a", (400, 300));
    map_window(&mut f, b, "b", (400, 300));
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    let a_window = window_by_app_id(&mut f, "a").unwrap();
    let b_window = window_by_app_id(&mut f, "b").unwrap();
    f.state().map_window(
        StageWindow::Client(a_window.clone()),
        Point::from((100, 100)),
        false,
    );
    f.state().map_window(
        StageWindow::Client(b_window.clone()),
        Point::from((900, 100)),
        false,
    );
    pointer_to(&mut f, &FakeDevice::mouse(), Point::from((200.0, 200.0)));
    let a_log = f.client(a).relative_pointer_log();
    let b_log = f.client(b).relative_pointer_log();
    move_the_mouse(&mut f, a, &a_log);
    f.roundtrip(b);
    b_log.clear();
    assert_eq!(
        pointer_focus(&mut f),
        Some(server_surface(&a_window)),
        "test setup bug: the cursor must rest on a"
    );

    let b_origin = Point::<f64, Logical>::from((150.0, 150.0));
    f.state().map_window(
        StageWindow::Client(b_window.clone()),
        b_origin.to_i32_round(),
        false,
    );
    f.roundtrip(a);
    f.roundtrip(b);

    let cursor = f.state().seat.get_pointer().unwrap().current_location();
    let local = cursor - b_origin;
    assert_eq!(
        (a_log.frames(), b_log.frames()),
        (
            vec![vec![PointerLogEvent::Leave]],
            vec![vec![
                PointerLogEvent::Enter {
                    x: local.x,
                    y: local.y
                },
                ZERO
            ]],
        ),
        "the window left behind gets a bare leave, the one now under the cursor \
         its enter with the zero relative motion"
    );
}

/// A pen mutes `wl_pointer` motion for a client that took its tool, relative
/// motion included. A camera warp under a grab hands smithay's relative motion
/// a focus as well, which becomes the focus the grab's release restores, so
/// the warps and the release must not reach the client as motion.
#[test]
fn a_pan_grab_under_a_pen_sends_the_client_that_takes_its_tool_no_motion() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "canvas", (800, 600));
    f.client(id).get_tablet_seat();
    f.double_roundtrip(id);
    settle(&mut f);
    let window = window_by_app_id(&mut f, "canvas").unwrap();
    let at =
        f.state().stage.position_of_i32(&window).unwrap().to_f64() + Point::from((100.0, 100.0));
    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((1.0, 1.0)));
    let pen = FakeDevice::tablet();
    tablet_added(&mut f, &pen);
    pen_proximity_in(&mut f, &pen, at);
    pen_to(&mut f, &pen, at);
    let log = f.client(id).relative_pointer_log();
    f.roundtrip(id);
    assert_eq!(
        pointer_focus(&mut f),
        Some(server_surface(&window)),
        "test setup bug: the client under the pen must hold wl_pointer focus"
    );
    log.clear();

    // Super and the tip pan the canvas, as with a mouse; the pan grab's
    // release restores focus.
    key_press(&mut f, KEY_LEFTMETA);
    pen_tip_down(&mut f, &pen);
    assert!(
        f.state()
            .seat
            .get_pointer()
            .unwrap()
            .with_grab(|_, g| g.is::<PanGrab>())
            .unwrap_or(false),
        "test setup bug: Super and the tip must start a pan grab"
    );
    assert_eq!(
        f.state().last_device_motion,
        Some(PointerMotionKind::Relative),
        "test setup bug: the mouse's relative motion must leave the zero event \
         armed under the pen, or the warps hand smithay no focus to restore"
    );
    pan_the_camera(&mut f, id);
    let cursor = f.state().seat.get_pointer().unwrap().current_location();
    assert_eq!(
        f.state().surface_under(cursor, None).map(|(t, _)| t.0),
        Some(server_surface(&window)),
        "test setup bug: the window must stay under the pen through the warps"
    );
    pen_tip_up(&mut f, &pen);
    key_release(&mut f, KEY_LEFTMETA);
    f.roundtrip(id);

    let moved = log.frames().into_iter().flatten().any(|e| {
        matches!(
            e,
            PointerLogEvent::Motion { .. } | PointerLogEvent::RelativeMotion { .. }
        )
    });
    assert!(
        !moved,
        "no motion or relative motion may reach the client the pen mutes \
         across the pan and the release: {:?}",
        log.frames()
    );
}

/// A menu's grab keeps another client's window under the cursor from pointer
/// focus, but smithay remembers the pick and restores focus to it when a click
/// outside the menu ends the grab. The zero relative motion hands smithay a
/// focus as well, which replaces the remembered one, so it has to be the same
/// pick or the click that dismisses the menu goes nowhere.
#[test]
fn a_click_that_dismisses_a_menu_reaches_the_window_a_camera_pan_slid_under_the_cursor() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let menu_owner = f.add_client();
    let a = f.add_client();
    let parent = map_window(&mut f, menu_owner, "parent", (400, 300));
    map_window(&mut f, a, "a", (400, 300));
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    let parent_window = window_by_app_id(&mut f, "parent").unwrap();
    let a_window = window_by_app_id(&mut f, "a").unwrap();
    f.state().map_window(
        StageWindow::Client(parent_window),
        Point::from((100, 100)),
        false,
    );
    f.state().map_window(
        StageWindow::Client(a_window.clone()),
        Point::from((900, 100)),
        false,
    );

    // A click focuses the parent, which a menu's grab requires.
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, Point::from((200.0, 200.0)));
    press(&mut f, &mouse, BTN_LEFT);
    release(&mut f, &mouse, BTN_LEFT);
    f.double_roundtrip(menu_owner);
    let popup = f.client(menu_owner).create_popup(&parent);
    let popup_surface = popup.surface.clone();
    popup.commit();
    f.roundtrip(menu_owner);
    let popup = f.client(menu_owner).popup(&popup_surface);
    popup.grab(1);
    popup.attach_new_buffer();
    popup.ack_last_and_commit();
    f.double_roundtrip(menu_owner);

    // Bare canvas beside a, one pan step short of it: nothing but the pan's
    // dispatch can hand smithay a's pick.
    pointer_to(&mut f, &mouse, Point::from((850.0, 200.0)));
    pointer_relative_motion(&mut f, &mouse, Point::from((1.0, 1.0)));
    f.roundtrip(a);
    let pointer = f.state().seat.get_pointer().unwrap();
    let cursor = pointer.current_location();
    assert_eq!(
        (
            f.state().pointer_grab_kind(&pointer),
            f.state().surface_under(cursor, None).map(|(t, _)| t.0),
        ),
        (PointerGrabKind::Popup, None),
        "test setup bug: the menu's grab must be live and the cursor on bare canvas"
    );

    pan_the_camera(&mut f, a);
    assert_eq!(
        (
            f.state().pointer_grab_kind(&pointer),
            f.state()
                .last_pointer_under
                .as_ref()
                .map(|(t, _)| t.0.clone()),
            pointer_focus(&mut f),
        ),
        (
            PointerGrabKind::Popup,
            Some(server_surface(&a_window)),
            None
        ),
        "test setup bug: the pan must dispatch a's pick through the menu's grab, \
         which keeps a out of focus"
    );

    press(&mut f, &mouse, BTN_LEFT);
    f.roundtrip(a);
    assert_eq!(
        f.client(a).state.pointer_buttons,
        vec![(BTN_LEFT, 1)],
        "the click that dismisses the menu must reach the window under the cursor"
    );
}

/// With only absolute devices the client sees absolute raw motion either way,
/// and a relative event first would teach it the wrong mode. The pans go back
/// and forth so the cursor stays on the window.
#[test]
fn the_zero_relative_motion_follows_whether_the_last_device_motion_was_relative() {
    let mut f = Fixture::new();
    let s = cursor_on_a_window(&mut f);

    pan_the_camera_towards(&mut f, s.id, Direction::Right);
    assert_no_relative_motion(&s.log, "a pan after only absolute motion");

    move_the_mouse(&mut f, s.id, &s.log);
    pan_the_camera_towards(&mut f, s.id, Direction::Left);
    assert_each_position_carries_a_zero_relative_motion(&s.log, "a pan after a relative motion");

    let cursor = f.state().seat.get_pointer().unwrap().current_location();
    pointer_to(
        &mut f,
        &FakeDevice::mouse(),
        cursor + Point::from((1.0, 1.0)),
    );
    f.roundtrip(s.id);
    s.log.clear();
    pan_the_camera_towards(&mut f, s.id, Direction::Right);
    assert_no_relative_motion(&s.log, "a pan after an absolute motion");
}

/// A game started before any input on a machine with only relative pointers
/// still gets the zero event.
#[test]
fn before_any_device_motion_relative_pointers_alone_arm_the_zero_relative_motion() {
    let mut f = Fixture::new();
    let s = cursor_on_a_window_before_any_device_motion(&mut f);
    f.state().pointer_devices = PointerDevices {
        relative: 1,
        absolute: 0,
    };
    assert_no_device_motion_yet(&mut f);

    pan_the_camera(&mut f, s.id);

    assert_each_position_carries_a_zero_relative_motion(
        &s.log,
        "a pan before any device motion with only relative pointers",
    );
}

/// Either device may be the one the client reads first, so the zero event
/// waits for a motion to say which.
#[test]
fn before_any_device_motion_an_absolute_pointer_beside_a_relative_one_leaves_it_unarmed() {
    let mut f = Fixture::new();
    let s = cursor_on_a_window_before_any_device_motion(&mut f);
    f.state().pointer_devices = PointerDevices {
        relative: 1,
        absolute: 1,
    };
    assert_no_device_motion_yet(&mut f);

    pan_the_camera(&mut f, s.id);

    assert_no_relative_motion(
        &s.log,
        "a pan before any device motion with a relative and an absolute pointer",
    );
}

/// The start state counts no pointer device, which is all the nested backend
/// ever knows.
#[test]
fn before_any_device_motion_no_pointer_device_leaves_it_unarmed() {
    let mut f = Fixture::new();
    let s = cursor_on_a_window_before_any_device_motion(&mut f);
    assert_no_device_motion_yet(&mut f);

    pan_the_camera(&mut f, s.id);

    assert_no_relative_motion(&s.log, "a pan before any device motion with no pointer");
}

#[test]
fn after_an_absolute_device_motion_relative_pointers_alone_leave_it_unarmed() {
    let mut f = Fixture::new();
    let s = cursor_on_a_window(&mut f);
    f.state().pointer_devices = PointerDevices {
        relative: 1,
        absolute: 0,
    };

    pan_the_camera(&mut f, s.id);

    assert_no_relative_motion(
        &s.log,
        "a pan after an absolute motion with only relative pointers",
    );
}

#[test]
fn after_a_relative_device_motion_an_absolute_pointer_present_leaves_it_armed() {
    let mut f = Fixture::new();
    let s = cursor_on_a_window(&mut f);
    f.state().pointer_devices = PointerDevices {
        relative: 1,
        absolute: 1,
    };
    move_the_mouse(&mut f, s.id, &s.log);

    pan_the_camera(&mut f, s.id);

    assert_each_position_carries_a_zero_relative_motion(
        &s.log,
        "a pan after a relative motion with an absolute pointer present",
    );
}

/// The devices are read at each motion, so an unplug or a plug-in before any
/// device motion decides the next pan. The pans go back and forth so the
/// cursor stays on the window.
#[test]
fn before_any_device_motion_losing_the_last_relative_pointer_disarms_it_and_a_new_one_rearms_it() {
    let mut f = Fixture::new();
    let s = cursor_on_a_window_before_any_device_motion(&mut f);
    let relative_only = PointerDevices {
        relative: 1,
        absolute: 0,
    };

    f.state().pointer_devices = relative_only;
    assert_no_device_motion_yet(&mut f);
    pan_the_camera_towards(&mut f, s.id, Direction::Right);
    assert_each_position_carries_a_zero_relative_motion(&s.log, "a pan with a relative pointer");
    s.log.clear();

    f.state().pointer_devices = PointerDevices::default();
    assert_no_device_motion_yet(&mut f);
    pan_the_camera_towards(&mut f, s.id, Direction::Left);
    assert_no_relative_motion(&s.log, "a pan once the last relative pointer is gone");
    s.log.clear();

    f.state().pointer_devices = relative_only;
    assert_no_device_motion_yet(&mut f);
    pan_the_camera_towards(&mut f, s.id, Direction::Right);
    assert_each_position_carries_a_zero_relative_motion(
        &s.log,
        "a pan once a relative pointer is back",
    );
}

/// The device path sends its own relative motion, so a zero one beside it
/// would put two in one frame.
#[test]
fn a_relative_device_motion_carries_its_own_delta_and_no_zero_relative_motion() {
    let mut f = Fixture::new();
    let s = cursor_on_a_window(&mut f);

    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((5.0, 3.0)));
    f.roundtrip(s.id);

    let frames = position_frames(&s.log);
    assert_eq!(
        frames
            .iter()
            .map(|frame| relative_motions(frame))
            .collect::<Vec<_>>(),
        vec![vec![PointerLogEvent::RelativeMotion {
            dx: 5.0,
            dy: 3.0,
            dx_unaccel: 5.0,
            dy_unaccel: 3.0,
        }]],
        "one motion frame, carrying the device's delta and nothing else: {frames:?}"
    );
}

/// A lock that still holds the surface under the cursor is never re-seated, so
/// a camera pan sends its client nothing at all.
#[test]
fn a_locked_pointer_gets_nothing_from_a_camera_pan() {
    let mut f = Fixture::new();
    let s = cursor_on_a_window(&mut f);
    let _lock = f.client(s.id).lock_pointer(&s.surface);
    f.double_roundtrip(s.id);
    assert!(
        f.state().pointer_constraint_locked(),
        "test setup bug: the lock must arm with the cursor on its surface"
    );
    move_the_mouse(&mut f, s.id, &s.log);

    pan_the_camera(&mut f, s.id);

    let cursor = f.state().seat.get_pointer().unwrap().current_location();
    assert_eq!(
        f.state().surface_under(cursor, None).map(|(t, _)| t.0),
        Some(server_surface(&s.window)),
        "test setup bug: the pan must leave the window under the cursor"
    );
    assert_eq!(
        s.log.frames(),
        Vec::<Vec<PointerLogEvent>>::new(),
        "a locked pointer gets neither motion nor relative motion from a pan"
    );
}
