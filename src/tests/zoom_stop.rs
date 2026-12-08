//! The stop at native zoom: one zoom gesture (a pinch, a wheel run, a held
//! key) stops at 1 on its way through, and the next gesture goes on.

use std::time::Instant;

use smithay::backend::input::AxisSource;
use smithay::output::Output;
use smithay::utils::{Logical, Point};

use driftwm::config::{Action, Direction};

use super::input_backend::{
    FakeDevice, axis_at, key_press, key_release, pointer_to, touch_down_screen_at,
    touch_motion_screen_at, touch_up, trackpad_pinch_begin, trackpad_pinch_end,
    trackpad_pinch_update, trackpad_scroll_lift_at,
};
use super::{Fixture, TICK, config, map_window, park_view, settle, window_by_app_id};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response};
use crate::state::output_state;

const KEY_Z: u32 = 44;
const KEY_LEFTCTRL: u32 = 29;

const MAX_4: &str = "[zoom]\nmax = 4\n";

fn fixture(toml: &str, zoom: f64) -> Fixture {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_view(&mut f, Point::from((0.0, 0.0)), zoom);
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, Point::from((900.0, 500.0)));
    f
}

/// `notches` wheel notches at `time`, `time + gap`, ..., upward (`up`: zoom
/// in) or downward. Returns the time of the last one.
fn wheel(f: &mut Fixture, up: bool, notches: u32, time: u32, gap: u32) -> u32 {
    let sign = if up { -1.0 } else { 1.0 };
    let mut t = time;
    for n in 0..notches {
        t = time + n * gap;
        axis_at(
            f,
            &FakeDevice::mouse(),
            AxisSource::Wheel,
            (None, Some(15.0 * sign)),
            Some(120.0 * sign),
            t,
        );
    }
    t
}

/// Where the active output's view is heading: its zoom target, or its zoom.
fn heading_zoom(f: &mut Fixture) -> f64 {
    f.state().landing_view().1
}

#[test]
fn a_wheel_run_stops_at_native_and_the_next_one_crosses() {
    let mut f = fixture(MAX_4, 0.6);

    let last = wheel(&mut f, true, 30, 1000, 4);
    assert_eq!(heading_zoom(&mut f), 1.0);

    wheel(&mut f, true, 1, last + 300, 0);
    assert!(heading_zoom(&mut f) > 1.0, "got {}", heading_zoom(&mut f));
}

#[test]
fn a_wheel_run_down_from_above_stops_at_native_and_the_next_one_crosses() {
    let mut f = fixture(MAX_4, 2.0);

    let last = wheel(&mut f, false, 30, 1000, 4);
    assert_eq!(heading_zoom(&mut f), 1.0);

    wheel(&mut f, false, 1, last + 300, 0);
    assert!(heading_zoom(&mut f) < 1.0, "got {}", heading_zoom(&mut f));
}

#[test]
fn a_wheel_run_from_native_stops_there_on_its_way_back() {
    let mut f = fixture(MAX_4, 1.0);

    let last = wheel(&mut f, true, 3, 1000, 4);
    assert!(heading_zoom(&mut f) > 1.0, "precondition: the run went in");
    wheel(&mut f, false, 6, last + 4, 4);

    assert_eq!(heading_zoom(&mut f), 1.0);
}

/// With `max = 1` a spin in from 1 goes nowhere, and the same run can still
/// zoom out. The spin in is one event of three notches, as a fast spin
/// arrives: its unclamped step leaves the 5 % band, so the stop would pick
/// the side above if it ran before the clamp.
#[test]
fn by_default_a_wheel_run_in_from_native_can_still_zoom_out() {
    let mut f = fixture("", 1.0);
    let mouse = FakeDevice::mouse();

    axis_at(
        &mut f,
        &mouse,
        AxisSource::Wheel,
        (None, Some(-45.0)),
        Some(-360.0),
        1000,
    );
    assert_eq!(
        heading_zoom(&mut f),
        1.0,
        "precondition: nothing to zoom into"
    );
    wheel(&mut f, false, 1, 1004, 0);

    assert!(heading_zoom(&mut f) < 1.0, "got {}", heading_zoom(&mut f));
}

#[test]
fn by_default_a_pinch_spread_from_native_can_still_zoom_out() {
    let mut f = fixture("", 1.0);

    trackpad_pinch_begin(&mut f, 2);
    trackpad_pinch_update(&mut f, 1.5);
    assert_eq!(f.state().zoom(), 1.0, "precondition: nothing to zoom into");
    trackpad_pinch_update(&mut f, 0.8);

    assert!(f.state().zoom() < 1.0, "got {}", f.state().zoom());
    trackpad_pinch_end(&mut f);
}

#[test]
fn fingers_leaving_the_pad_end_a_scroll_zoom_run() {
    let mut f = fixture(
        "[zoom]\nmax = 4\n[mouse.on-canvas]\n\"trackpad-scroll\" = \"zoom\"\n",
        0.6,
    );
    let pad = FakeDevice::touchpad();
    let scroll = |f: &mut Fixture, time| {
        axis_at(f, &pad, AxisSource::Finger, (None, Some(-15.0)), None, time);
    };

    for n in 0..30 {
        scroll(&mut f, 1000 + n * 4);
    }
    assert_eq!(heading_zoom(&mut f), 1.0);
    scroll(&mut f, 1130);
    assert_eq!(heading_zoom(&mut f), 1.0, "still the same run");

    trackpad_scroll_lift_at(&mut f, &pad, 1134);
    scroll(&mut f, 1144);

    assert!(heading_zoom(&mut f) > 1.0, "got {}", heading_zoom(&mut f));
}

fn park_output(output: &Output, zoom: f64) {
    let mut os = output_state(output);
    os.camera = Point::from((0.0, 0.0));
    os.zoom = zoom;
    os.zoom_target = None;
    os.zoom_animation_anchor = None;
    os.camera_target = None;
}

#[test]
fn each_output_keeps_its_own_wheel_run() {
    let mut f = Fixture::with_config(config(MAX_4));
    let a = f.add_output(1, (1920, 1080));
    let b = f.add_output(2, (1920, 1080));
    f.skip_baseline_check();
    park_output(&a, 0.6);
    park_output(&b, 2.0);
    f.state().focused_output = Some(a.clone());

    wheel(&mut f, true, 30, 1000, 4);
    assert_eq!(heading_zoom(&mut f), 1.0, "precondition: A stopped at 1");

    f.state()
        .execute_action(&Action::SendCursorToOutput(Direction::Right));
    assert_eq!(f.state().active_output(), Some(b));
    wheel(&mut f, false, 1, 1150, 0);
    let on_b = heading_zoom(&mut f);
    assert!(on_b > 1.0 && on_b < 2.0, "B zoomed out above 1, got {on_b}");

    f.state()
        .execute_action(&Action::SendCursorToOutput(Direction::Left));
    assert_eq!(f.state().active_output(), Some(a));
    wheel(&mut f, true, 1, 1200, 0);

    assert_eq!(heading_zoom(&mut f), 1.0, "A's run still stops at 1");
}

fn zoom_key_fixture(toml: &str, action: &str, zoom: f64) -> Fixture {
    fixture(
        &format!("{toml}\n[keybindings]\n\"z\" = \"{action}\"\n"),
        zoom,
    )
}

fn tap_key(f: &mut Fixture) {
    key_press(f, KEY_Z);
    key_release(f, KEY_Z);
}

#[test]
fn a_zoom_key_lands_on_native_and_the_next_press_crosses() {
    let mut f = zoom_key_fixture(MAX_4, "zoom-in", 0.96);

    tap_key(&mut f);
    assert_eq!(heading_zoom(&mut f), 1.0);
    tap_key(&mut f);

    assert_eq!(heading_zoom(&mut f), 1.1);
}

/// Fire the held key's next repeat now, whatever the repeat clock says.
fn repeat(f: &mut Fixture) {
    f.state().held_action.as_mut().unwrap().2 = Instant::now();
    f.state().apply_key_repeat();
}

/// Two frames between repeats: the live zoom the repeats build on lags the
/// target, as it does at the default repeat rate.
fn repeat_after_two_frames(f: &mut Fixture) {
    f.state().tick_viewports(TICK);
    f.state().tick_viewports(TICK);
    repeat(f);
}

#[test]
fn a_held_zoom_key_stops_at_native_until_released() {
    let mut f = zoom_key_fixture(MAX_4, "zoom-in", 0.5);

    key_press(&mut f, KEY_Z);
    for _ in 0..30 {
        repeat_after_two_frames(&mut f);
    }
    assert_eq!(heading_zoom(&mut f), 1.0);
    settle(&mut f);
    for _ in 0..5 {
        repeat_after_two_frames(&mut f);
    }
    assert_eq!(heading_zoom(&mut f), 1.0, "repeats at rest on 1 stay there");

    key_release(&mut f, KEY_Z);
    key_press(&mut f, KEY_Z);

    assert!(heading_zoom(&mut f) > 1.0, "got {}", heading_zoom(&mut f));
    key_release(&mut f, KEY_Z);
}

/// A press that crossed 1 while the live zoom still trails below it: the first
/// repeat builds on that live zoom, and the gesture is still the one above 1.
#[test]
fn a_held_zoom_key_that_crossed_native_keeps_its_side_while_the_view_catches_up() {
    let mut f = zoom_key_fixture(MAX_4, "zoom-in", 0.97);
    f.state().execute_action(&Action::ZoomReset);
    key_press(&mut f, KEY_Z);
    assert_eq!(heading_zoom(&mut f), 1.1, "precondition: the press crossed");
    assert!(f.state().zoom() < 1.0, "precondition: the view trails");

    repeat(&mut f);

    assert!(heading_zoom(&mut f) > 1.0, "got {}", heading_zoom(&mut f));
    key_release(&mut f, KEY_Z);
}

/// A held key's pace, pinned: repeats build on the live zoom, which trails the
/// target, not on the zoom the view is heading to.
#[test]
fn by_default_a_held_zoom_key_keeps_its_pace() {
    let mut f = zoom_key_fixture("", "zoom-out", 1.0);
    key_press(&mut f, KEY_Z);
    for _ in 0..6 {
        repeat_after_two_frames(&mut f);
    }
    assert_eq!(f.state().zoom(), 0.758259003525481);
    assert_eq!(f.state().zoom_target(), Some(0.6893263668413463));
    let camera = f.state().camera();
    assert!(
        (camera.x + 306.0581615734675).abs() < 1e-6 && (camera.y + 172.1577158850755).abs() < 1e-6,
        "got {camera:?}"
    );
    key_release(&mut f, KEY_Z);

    let mut f = zoom_key_fixture("", "zoom-in", 0.6);
    key_press(&mut f, KEY_Z);
    for _ in 0..7 {
        repeat_after_two_frames(&mut f);
    }
    assert_eq!(f.state().zoom(), 0.8419086798400427);
    assert_eq!(f.state().zoom_target(), Some(0.926099547824047));
    for _ in 0..5 {
        repeat_after_two_frames(&mut f);
    }
    assert_eq!(f.state().zoom(), 0.9924818308111788);
    assert_eq!(f.state().zoom_target(), Some(1.0));
    key_release(&mut f, KEY_Z);
}

#[test]
fn msg_action_zoom_in_lands_on_native_and_then_crosses() {
    let mut f = fixture(MAX_4, 0.96);
    let zoom_in = || Request::Action("zoom-in".into());

    dispatch(zoom_in(), f.state()).unwrap();
    assert_eq!(heading_zoom(&mut f), 1.0);
    dispatch(zoom_in(), f.state()).unwrap();

    assert_eq!(heading_zoom(&mut f), 1.1);
}

fn ctrl_wheel_fixture(zoom: f64) -> Fixture {
    let mut f = fixture(
        "[zoom]\nmax = 4\n[mouse.anywhere]\n\"ctrl+wheel-up\" = \"zoom-in\"\n",
        zoom,
    );
    key_press(&mut f, KEY_LEFTCTRL);
    f
}

#[test]
fn wheel_notches_bound_to_zoom_in_stop_at_native_until_a_pause() {
    let mut f = ctrl_wheel_fixture(0.7);

    let last = wheel(&mut f, true, 5, 1000, 20);
    assert_eq!(heading_zoom(&mut f), 1.0);
    wheel(&mut f, true, 1, last + 300, 0);

    assert_eq!(heading_zoom(&mut f), 1.1);
}

/// A high-resolution wheel turned slowly: tenth-of-a-notch events 30 ms apart
/// add up to whole notches about 300 ms apart, longer than the pause.
#[test]
fn a_slow_high_resolution_spin_bound_to_zoom_in_is_one_run() {
    let mut f = ctrl_wheel_fixture(0.7);

    for n in 0..80 {
        axis_at(
            &mut f,
            &FakeDevice::mouse(),
            AxisSource::Wheel,
            (None, Some(-1.5)),
            Some(-12.0),
            1000 + n * 30,
        );
    }

    assert_eq!(heading_zoom(&mut f), 1.0);
}

/// Eighth-of-a-notch events 30 ms apart from `time`, upward (`up`: zoom in)
/// or downward; returns the last one's time.
fn sub_notch_spin(f: &mut Fixture, up: bool, events: u32, time: u32) -> u32 {
    let sign = if up { -1.0 } else { 1.0 };
    let mut t = time;
    for n in 0..events {
        t = time + n * 30;
        axis_at(
            f,
            &FakeDevice::mouse(),
            AxisSource::Wheel,
            (None, Some(1.875 * sign)),
            Some(15.0 * sign),
            t,
        );
    }
    t
}

/// The spin after a pause starts with an event too small to fire a notch; it
/// is still a new run, free to go past 1.
#[test]
fn a_high_resolution_spin_after_a_pause_crosses_native() {
    let mut f = ctrl_wheel_fixture(0.7);

    let last = sub_notch_spin(&mut f, true, 48, 1000);
    assert_eq!(heading_zoom(&mut f), 1.0);
    sub_notch_spin(&mut f, true, 16, last + 1000);

    assert!(heading_zoom(&mut f) > 1.0, "got {}", heading_zoom(&mut f));
}

/// A run that goes in and comes back out by as much, all inside the band, ends
/// a float step under 1. That is within float noise of 1, which counts as on
/// it, so the next run is free to cross.
#[test]
fn a_wheel_run_that_comes_back_to_native_leaves_the_next_one_free() {
    let mut f = fixture(MAX_4, 1.0);

    let last = sub_notch_spin(&mut f, true, 8, 1000);
    let last = sub_notch_spin(&mut f, false, 8, last + 30);
    let back = heading_zoom(&mut f);
    assert!(
        (back - 1.0).abs() < 1e-9,
        "precondition: the run came back within float noise of 1, {back}"
    );
    wheel(&mut f, true, 3, last + 1000, 4);

    assert!(heading_zoom(&mut f) > 1.0, "got {}", heading_zoom(&mut f));
}

/// At `max = 1` a run that goes out and comes back keeps the float noise it
/// gathered on the way: the stop leaves the default config's arithmetic alone.
#[test]
fn by_default_a_wheel_run_that_comes_back_keeps_its_arithmetic() {
    let mut f = fixture("", 1.0);

    let last = sub_notch_spin(&mut f, false, 11, 1000);
    sub_notch_spin(&mut f, true, 11, last + 30);

    assert_eq!(heading_zoom(&mut f), 0.9999999999999994);
}

#[test]
fn a_pinch_from_below_stops_at_native_and_returns() {
    let mut f = fixture(MAX_4, 0.6);

    trackpad_pinch_begin(&mut f, 2);
    trackpad_pinch_update(&mut f, 3.0);
    assert_eq!(f.state().zoom(), 1.0);
    trackpad_pinch_update(&mut f, 1.0);

    assert_eq!(f.state().zoom(), 0.6);
    trackpad_pinch_end(&mut f);
}

#[test]
fn a_pinch_from_native_goes_above_and_stops_there_on_its_way_back() {
    let mut f = fixture(MAX_4, 1.0);

    trackpad_pinch_begin(&mut f, 2);
    trackpad_pinch_update(&mut f, 1.5);
    assert_eq!(f.state().zoom(), 1.5);
    trackpad_pinch_update(&mut f, 0.5);

    assert_eq!(f.state().zoom(), 1.0);
    trackpad_pinch_end(&mut f);
}

#[test]
fn a_pinch_ending_just_past_native_lands_on_it() {
    let mut f = fixture(MAX_4, 1.0);

    trackpad_pinch_begin(&mut f, 2);
    trackpad_pinch_update(&mut f, 1.04);
    assert!((f.state().zoom() - 1.04).abs() < 1e-12, "precondition");
    trackpad_pinch_end(&mut f);

    assert_eq!(f.state().zoom(), 1.0);
}

/// A key flight toward 1 that a pinch interrupts: the pinch starts where the
/// view was heading, so just short of 1 it starts "at 1" and may go either way;
/// further off it stops at 1.
#[test]
fn a_pinch_interrupting_a_flight_to_native_starts_where_the_view_was_heading() {
    let mut f = fixture(MAX_4, 0.97);
    f.state().execute_action(&Action::ZoomReset);
    assert_eq!(
        f.state().zoom(),
        0.97,
        "precondition: the flight is under way"
    );

    trackpad_pinch_begin(&mut f, 2);
    for scale in [1.2, 1.5, 1.6] {
        trackpad_pinch_update(&mut f, scale);
        assert!(
            f.state().zoom() > 1.0,
            "at scale {scale}: {}",
            f.state().zoom()
        );
    }
    trackpad_pinch_end(&mut f);

    let mut f = fixture(MAX_4, 0.7);
    f.state().execute_action(&Action::ZoomReset);
    assert_eq!(
        f.state().zoom(),
        0.7,
        "precondition: the flight is under way"
    );

    trackpad_pinch_begin(&mut f, 2);
    trackpad_pinch_update(&mut f, 2.0);

    assert_eq!(f.state().zoom(), 1.0);
    trackpad_pinch_end(&mut f);
}

/// A screen point on the row the touch scenarios use.
fn row_at(x: f64) -> Point<f64, Logical> {
    Point::from((x, 500.0))
}

/// Two fingers land 300 px apart around the screen centre and spread to most
/// of its width, 10 ms per step, starting at `time`. They stay down.
fn spread_two_fingers(f: &mut Fixture, time: u32) {
    touch_down_screen_at(f, row_at(810.0), 0, time);
    touch_down_screen_at(f, row_at(1110.0), 1, time);
    for step in 1..=13u32 {
        let d = f64::from(step) * 60.0;
        let t = time + step * 10;
        touch_motion_screen_at(f, row_at(810.0 - d), 0, t);
        touch_motion_screen_at(f, row_at(1110.0 + d), 1, t);
    }
}

/// [`spread_two_fingers`], then both lift.
fn touch_spread(f: &mut Fixture, time: u32) {
    spread_two_fingers(f, time);
    touch_up(f, 0);
    touch_up(f, 1);
}

#[test]
fn a_touch_spread_from_below_stops_at_native_and_the_next_one_crosses() {
    let mut f = fixture(MAX_4, 0.6);

    touch_spread(&mut f, 1000);
    assert_eq!(f.state().zoom(), 1.0);
    touch_spread(&mut f, 3000);

    assert!(f.state().zoom() > 1.0, "got {}", f.state().zoom());
}

/// A touch pinch that cuts into a flight to 1 from just short of it starts
/// where the view was heading, as a trackpad pinch does.
#[test]
fn a_touch_spread_interrupting_a_flight_to_native_goes_past_it() {
    let mut f = fixture(MAX_4, 0.97);
    f.state().execute_action(&Action::ZoomReset);
    assert_eq!(
        f.state().zoom(),
        0.97,
        "precondition: the flight is under way"
    );

    touch_spread(&mut f, 1000);

    assert!(f.state().zoom() > 1.0, "got {}", f.state().zoom());
}

/// One finger of two lifting ends the pinch: put back down, it starts a new
/// one.
#[test]
fn a_finger_put_back_during_a_touch_pinch_starts_a_new_pinch() {
    let mut f = fixture(MAX_4, 0.6);
    spread_two_fingers(&mut f, 1000);
    assert_eq!(
        f.state().zoom(),
        1.0,
        "precondition: the pinch stopped at 1"
    );

    touch_up(&mut f, 1);
    touch_down_screen_at(&mut f, row_at(330.0), 1, 1200);
    for step in 1..=13u32 {
        let x = 330.0 + f64::from(step) * 120.0;
        touch_motion_screen_at(&mut f, row_at(x), 1, 1200 + step * 10);
    }

    assert!(f.state().zoom() > 1.0, "got {}", f.state().zoom());
    touch_up(&mut f, 0);
    touch_up(&mut f, 1);
}

/// A finger rests on a window over a view at `zoom` while a zoom-out key sends
/// the view to 1, a flight that lands first when `settled`. Then two more
/// fingers land and the three pinch in; returns the zoom the pinch leaves.
/// `toml` is added to the config.
fn pinch_in_after_a_zoom_key_under_a_resting_finger(toml: &str, zoom: f64, settled: bool) -> f64 {
    let mut f = zoom_key_fixture(&format!("{MAX_4}{toml}"), "zoom-out", 1.0);
    let id = f.add_client();
    map_window(&mut f, id, "w", (400, 300));
    let window = window_by_app_id(&mut f, "w").unwrap();
    f.state().map_window(window, (700, 400), false);
    park_view(&mut f, Point::from((0.0, 0.0)), zoom);

    touch_down_screen_at(&mut f, row_at(960.0), 0, 1000);
    tap_key(&mut f);
    assert_eq!(
        heading_zoom(&mut f),
        1.0,
        "precondition: the key stops at 1"
    );
    if settled {
        settle(&mut f);
    }
    touch_down_screen_at(&mut f, row_at(560.0), 1, 1500);
    touch_down_screen_at(&mut f, row_at(1360.0), 2, 1500);
    for step in 1..=12u32 {
        let d = f64::from(step) * 30.0;
        let t = 1500 + step * 10;
        touch_motion_screen_at(&mut f, row_at(560.0 + d), 1, t);
        touch_motion_screen_at(&mut f, row_at(1360.0 - d), 2, t);
    }
    let pinched = f.state().zoom();
    for slot in 0..3 {
        touch_up(&mut f, slot);
    }
    pinched
}

/// The pinch starts from 1, where the key took the view, not from where the
/// view was heading when the first finger landed.
#[test]
fn a_touch_pinch_after_a_zoom_key_moved_the_view_starts_where_it_went() {
    let zoom = pinch_in_after_a_zoom_key_under_a_resting_finger("", 1.08, true);

    assert!(zoom < 1.0, "got {zoom}");
}

/// The key's flight has not run a frame when the pinch starts: the pinch
/// still starts from where the key sends the view. With the three-finger pan
/// bound, the pan ends the flight before the first zoomed frame, so only a
/// pinch on its own meets the flight still armed. From inside the band, where
/// the live zoom alone picks no side.
#[test]
fn a_touch_pinch_before_a_zoom_key_flight_runs_starts_where_it_heads() {
    let pinch_alone = "[touch.anywhere]\n\"3-finger-swipe\" = \"none\"\n";

    let zoom = pinch_in_after_a_zoom_key_under_a_resting_finger(pinch_alone, 1.04, false);

    assert!(zoom < 1.0, "got {zoom}");
}

#[test]
fn a_small_zoom_step_can_leave_native() {
    for toml in ["[zoom]\nstep = 1.05\n", "[zoom]\nstep = 1.05\nmax = 4\n"] {
        let mut f = zoom_key_fixture(toml, "zoom-out", 1.0);
        tap_key(&mut f);
        assert_eq!(heading_zoom(&mut f), 1.0 / 1.05, "{toml}");
    }
}

#[test]
fn a_zoom_step_toward_native_still_snaps_to_it() {
    let mut f = zoom_key_fixture(MAX_4, "zoom-in", 0.9);

    tap_key(&mut f);

    assert_eq!(heading_zoom(&mut f), 1.0);
}

#[test]
fn quick_zoom_presses_compound() {
    let mut f = zoom_key_fixture(MAX_4, "zoom-out", 1.0);

    tap_key(&mut f);
    tap_key(&mut f);

    let heading = heading_zoom(&mut f);
    assert!((heading - 1.0 / 1.21).abs() < 1e-12, "got {heading}");
}

/// The usable centre's canvas point once the view settles.
fn settled_centre(f: &mut Fixture) -> Point<f64, Logical> {
    settle(f);
    f.state().viewport_center_canvas()
}

fn assert_near(got: Point<f64, Logical>, want: Point<f64, Logical>, why: &str) {
    assert!(
        (got.x - want.x).abs() < 1e-6 && (got.y - want.y).abs() < 1e-6,
        "{why}: {got:?}, wanted {want:?}"
    );
}

#[test]
fn a_zoom_key_one_frame_into_a_navigation_keeps_its_destination() {
    let mut f = zoom_key_fixture(MAX_4, "zoom-out", 1.0);
    f.state().bookmarks.insert("b".into(), [3000.0, -2000.0]);

    f.state().execute_action(&Action::GoToBookmark("b".into()));
    f.state().tick_viewports(TICK);
    tap_key(&mut f);

    assert_near(
        settled_centre(&mut f),
        Point::from((3000.0, 2000.0)),
        "centre",
    );
    assert!((f.state().zoom() - 1.0 / 1.1).abs() < 1e-12);
}

#[test]
fn msg_camera_and_msg_zoom_sent_together_land_as_with_a_pause() {
    let camera = || Request::Camera(Some((3000.0, -2000.0)));
    let zoom = || Request::Zoom(Some(0.6));

    let mut together = fixture(MAX_4, 1.0);
    dispatch(camera(), together.state()).unwrap();
    assert_eq!(dispatch(zoom(), together.state()), Ok(Response::Zoom(0.6)));

    let mut paused = fixture(MAX_4, 1.0);
    dispatch(camera(), paused.state()).unwrap();
    settle(&mut paused);
    dispatch(zoom(), paused.state()).unwrap();

    let want = settled_centre(&mut paused);
    assert_near(want, Point::from((3000.0, 2000.0)), "with a pause");
    assert_near(settled_centre(&mut together), want, "together");
    assert_eq!(together.state().zoom(), paused.state().zoom());
}

/// A fling under way, one frame in.
fn fling(f: &mut Fixture) {
    f.state().with_output_state(|os| {
        os.momentum.velocity = Point::from((3000.0, 1500.0));
        os.momentum.coasting = true;
    });
    f.state().tick_viewports(TICK);
}

/// Fly the zoom to its landing, checking every frame that the usable centre
/// stays on `centre`, where the zoom holds it: a fling still running carries
/// it off until the anchor pulls it back.
fn assert_the_zoom_holds_the_centre(f: &mut Fixture, centre: Point<f64, Logical>) {
    let live = f.state().zoom();
    let target = f
        .state()
        .zoom_target()
        .filter(|&t| t != live)
        .expect("precondition: a zoom is armed");
    for _ in 0..600 {
        if f.state().camera_target().is_none() && f.state().zoom_target().is_none() {
            assert_eq!(f.state().zoom(), target, "the zoom landed");
            return;
        }
        f.state().tick_viewports(TICK);
        assert_near(
            f.state().viewport_center_canvas(),
            centre,
            "the zoom's anchor",
        );
    }
    panic!("the zoom did not land");
}

#[test]
fn msg_zoom_stops_a_fling() {
    let mut f = fixture("", 1.0);
    fling(&mut f);
    let centre = f.state().viewport_center_canvas();

    dispatch(Request::Zoom(Some(0.6)), f.state()).unwrap();

    assert_the_zoom_holds_the_centre(&mut f, centre);
}

#[test]
fn a_zoom_key_stops_a_fling() {
    let mut f = zoom_key_fixture("", "zoom-out", 1.0);
    fling(&mut f);
    let centre = f.state().viewport_center_canvas();

    tap_key(&mut f);

    assert_the_zoom_holds_the_centre(&mut f, centre);
}

#[test]
fn quick_wheel_notches_bound_to_zoom_out_compound() {
    let mut f = fixture(
        "[mouse.anywhere]\n\"ctrl+wheel-down\" = \"zoom-out\"\n",
        1.0,
    );
    key_press(&mut f, KEY_LEFTCTRL);

    wheel(&mut f, false, 2, 1000, 20);

    let heading = heading_zoom(&mut f);
    assert!((heading - 1.0 / 1.21).abs() < 1e-12, "got {heading}");
}

/// A zoom given as a number is not a gesture: it goes past 1 in one go.
#[test]
fn msg_zoom_past_native_lands_there_in_one_go() {
    let mut f = fixture(MAX_4, 0.6);

    dispatch(Request::Zoom(Some(2.0)), f.state()).unwrap();
    settle(&mut f);

    assert_eq!(f.state().zoom(), 2.0);
}

/// The pointer is placed in the view before it magnifies: a magnified view
/// does not show the canvas point `fixture` puts it on.
fn magnified(mut f: Fixture, zoom: f64) -> Fixture {
    park_view(&mut f, Point::from((0.0, 0.0)), zoom);
    f
}

/// Wheel in once on a fresh run, after `toml` replaced the config.
fn reload_then_wheel_in(f: &mut Fixture, toml: &str) {
    f.state().reload_config_from_contents(toml);
    wheel(f, true, 1, 1000, 0);
}

#[test]
fn a_reload_lowering_max_leaves_the_view_until_the_next_zoom_input() {
    let mut f = magnified(fixture(MAX_4, 1.0), 3.0);

    f.state().reload_config_from_contents("[zoom]\nmax = 2\n");

    assert_eq!(f.state().zoom(), 3.0);
    assert_eq!(f.state().zoom_target(), None);
}

#[test]
fn a_wheel_notch_after_a_reload_lowering_max_brings_the_view_down_to_it() {
    let mut f = magnified(fixture(MAX_4, 1.0), 3.0);

    reload_then_wheel_in(&mut f, "[zoom]\nmax = 2\n");

    assert_eq!(heading_zoom(&mut f), 2.0);
}

#[test]
fn a_zoom_key_after_a_reload_lowering_max_brings_the_view_down_to_it() {
    let mut f = magnified(zoom_key_fixture(MAX_4, "zoom-in", 1.0), 3.0);

    f.state()
        .reload_config_from_contents("[zoom]\nmax = 2\n[keybindings]\n\"z\" = \"zoom-in\"\n");
    tap_key(&mut f);

    assert_eq!(heading_zoom(&mut f), 2.0);
}

#[test]
fn a_pinch_follows_a_max_lowered_by_a_reload_in_the_middle_of_it() {
    let mut f = fixture(MAX_4, 1.0);

    trackpad_pinch_begin(&mut f, 2);
    trackpad_pinch_update(&mut f, 3.0);
    assert_eq!(f.state().zoom(), 3.0, "precondition: the pinch is above 1");
    f.state().reload_config_from_contents("[zoom]\nmax = 2\n");
    trackpad_pinch_update(&mut f, 3.0);
    assert_eq!(f.state().zoom(), 2.0);
    f.state().reload_config_from_contents("");
    trackpad_pinch_update(&mut f, 3.0);

    assert_eq!(f.state().zoom(), 1.0);
    trackpad_pinch_end(&mut f);
}

const MIN_NATIVE: &str = "[zoom]\nmin = 1\nmax = 4\n";

#[test]
fn with_min_at_native_a_wheel_run_cannot_zoom_out() {
    let mut f = fixture(MIN_NATIVE, 1.0);

    wheel(&mut f, false, 30, 1000, 4);

    assert_eq!(heading_zoom(&mut f), 1.0);
}

#[test]
fn with_min_at_native_a_zoom_key_cannot_zoom_out() {
    let mut f = zoom_key_fixture(MIN_NATIVE, "zoom-out", 1.0);

    tap_key(&mut f);

    assert_eq!(heading_zoom(&mut f), 1.0);
}

#[test]
fn with_min_at_native_a_pinch_cannot_zoom_out() {
    let mut f = fixture(MIN_NATIVE, 1.0);

    trackpad_pinch_begin(&mut f, 2);
    trackpad_pinch_update(&mut f, 0.5);

    assert_eq!(f.state().zoom(), 1.0);
    trackpad_pinch_end(&mut f);
}

#[test]
fn a_zoom_key_at_the_max_stays_there() {
    let mut f = magnified(zoom_key_fixture(MAX_4, "zoom-in", 1.0), 4.0);

    tap_key(&mut f);
    settle(&mut f);

    assert_eq!(f.state().zoom(), 4.0);
}

#[test]
fn a_zoom_key_at_the_floor_stays_there() {
    let mut f = zoom_key_fixture("[zoom]\nmin = 0.25\nmax = 4\n", "zoom-out", 0.25);

    tap_key(&mut f);
    settle(&mut f);

    assert_eq!(f.state().zoom(), 0.25);
}
