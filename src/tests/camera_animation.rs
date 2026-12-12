//! Camera and zoom animations. `pan-viewport` extends where the view is
//! heading (`camera_target`, or a zoom flight's anchor) and lets the viewport
//! tick move the camera there, warping the pointer by each camera delta so the
//! cursor keeps its screen position.
//! Combined zoom+camera animations pin the anchor's canvas point at a fixed
//! screen point while zoom lerps to target, and finish both coordinates in the
//! same tick — zoom snaps to target but keeps animating while the anchor is
//! still off its screen point, and there is never a camera-only handoff tail.
//!
//! The tests at the end cover the other side of that warp: a compositor grab
//! measures against a frozen canvas anchor, so camera motion it did not cause
//! reads to it as user input. Installing one takes the viewport out of flight —
//! except for edge-pan, the one camera motion a grab does cause.

use std::time::{Duration, Instant};

use smithay::backend::input::{AxisSource, InputTime};
use smithay::input::keyboard::ModifiersState;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};

use driftwm::config::{Action, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Direction};

use crate::grabs::{MoveGrab, NavigateGrab, PanGrab};
use crate::state::{StageWindow, ZoomAnimationAnchor, output_state};

use super::client::ClientId;
use super::input_backend::{
    FakeDevice, axis_at, key_press, key_release, pen_proximity_in_screen, pointer_relative_motion,
    pointer_relative_motion_at, pointer_to, pointer_to_screen, press, release, tablet_added,
    touch_down, touch_motion, touch_up, trackpad_scroll_axes_at, trackpad_scroll_lift_at,
    wheel_notch_down,
};
use super::{
    Fixture, PositionOfI32, adopt_last_configure, config, end_grab, map_top_panel, map_window,
    motion, park_view, settle, tick_until_settled, window_by_app_id, window_position,
};

const TICK: Duration = Duration::from_millis(16);
const MAX_TICKS: usize = 600;
/// Screen px one unit of edge-pan speed covers in one `TICK`.
const PX_PER_UNIT_PER_TICK: f64 = TICK.as_secs_f64() * 180.0;

/// evdev code for Super, the default `mod_key`.
const KEY_LEFTMETA: u32 = 125;

fn approx(a: Point<f64, Logical>, b: Point<f64, Logical>, tol: f64) -> bool {
    (a.x - b.x).abs() <= tol && (a.y - b.y).abs() <= tol
}

fn dist_sq(a: Point<f64, Logical>, b: Point<f64, Logical>) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy
}

/// Canvas point currently shown at screen point `s`: `camera + s / zoom`.
fn point_at_screen(f: &mut Fixture, s: Point<f64, Logical>) -> Point<f64, Logical> {
    let camera = f.state().camera();
    let zoom = f.state().zoom();
    Point::from((camera.x + s.x / zoom, camera.y + s.y / zoom))
}

fn zoom_anchor(f: &mut Fixture) -> Option<ZoomAnimationAnchor> {
    f.state()
        .with_output_state(|os| os.zoom_animation_anchor)
        .flatten()
}

fn run_camera_animation(f: &mut Fixture) {
    for _ in 0..MAX_TICKS {
        if f.state().camera_target().is_none() {
            return;
        }
        f.state().tick_viewports(TICK);
    }
    panic!("camera animation did not converge within {MAX_TICKS} ticks");
}

fn run_zoom_animation(f: &mut Fixture) {
    for _ in 0..MAX_TICKS {
        if f.state().zoom_target().is_none() {
            return;
        }
        f.state().tick_viewports(TICK);
    }
    panic!("zoom animation did not converge within {MAX_TICKS} ticks");
}

/// A pan action leaves the camera put and sets a target one step away; a second
/// pan extends the target from the target, not from the unmoved camera.
#[test]
fn pan_viewport_sets_target_instead_of_jumping() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let camera = f.state().camera();
    let step = f.state().config.pan_step / f.state().zoom();
    let (ux, uy) = Direction::Right.to_unit_vec();
    let delta = Point::from((ux * step, uy * step));

    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));

    assert!(
        approx(f.state().camera(), camera, 1e-9),
        "a pan must not move the camera directly"
    );
    assert!(
        approx(f.state().camera_target().unwrap(), camera + delta, 1e-9),
        "a pan sets the target one step from the camera"
    );

    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));

    assert!(approx(f.state().camera(), camera, 1e-9));
    assert!(
        approx(
            f.state().camera_target().unwrap(),
            camera + delta + delta,
            1e-9
        ),
        "a repeated pan extends the target from the target, not the camera"
    );
}

/// The camera lerps onto the target and clears it on arrival.
#[test]
fn pan_viewport_converges_and_clears_target() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));
    let target = f
        .state()
        .camera_target()
        .expect("a pan sets a camera target");

    run_camera_animation(&mut f);

    assert!(
        f.state().camera_target().is_none(),
        "the target clears when the camera arrives"
    );
    assert!(
        approx(f.state().camera(), target, 1e-6),
        "the camera settles exactly on the target"
    );
}

/// Every camera tick warps the pointer by the camera delta, so the cursor's
/// screen position is unchanged across the whole pan.
#[test]
fn pan_keeps_pointer_screen_position() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let camera_before = f.state().camera();
    let pointer_before = f.state().seat.get_pointer().unwrap().current_location();

    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));
    for _ in 0..MAX_TICKS {
        if f.state().camera_target().is_none() {
            break;
        }
        f.state().tick_viewports(TICK);
        let camera_delta = f.state().camera() - camera_before;
        let pointer_delta =
            f.state().seat.get_pointer().unwrap().current_location() - pointer_before;
        assert!(
            approx(pointer_delta, camera_delta, 1e-6),
            "the pointer shifts by the camera delta on every tick, not just overall"
        );
    }
    assert!(
        f.state().camera_target().is_none(),
        "camera animation did not converge within {MAX_TICKS} ticks"
    );
}

/// A 1920x1080 output parked at the origin at zoom 1, nothing in flight.
fn parked(toml: &str) -> Fixture {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    f
}

/// A zoom out armed and flown `frames` frames: the usable centre it holds and
/// the zoom it lands at.
fn zoom_out_flying(f: &mut Fixture, frames: usize) -> (Point<f64, Logical>, f64) {
    let centre = f.state().viewport_center_canvas();
    f.state().execute_action(&Action::ZoomOut);
    let target = f.state().zoom_target().expect("precondition: a zoom flies");
    for _ in 0..frames {
        f.state().tick_viewports(TICK);
    }
    (centre, target)
}

/// How far the usable centre lands from `centre`.
fn landed_shift(f: &mut Fixture, centre: Point<f64, Logical>) -> Point<f64, Logical> {
    settle(f);
    f.state().viewport_center_canvas() - centre
}

#[test]
fn a_pan_key_during_a_zoom_flight_lands_at_its_zoom_with_the_centre_one_step_over() {
    let mut f = parked("");
    let (centre, target) = zoom_out_flying(&mut f, 3);

    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));

    let step = f.state().config.pan_step / target;
    let shift = landed_shift(&mut f, centre);
    assert_eq!(f.state().zoom(), target, "the zoom lands at its target");
    assert!(
        approx(shift, Point::from((step, 0.0)), 1e-6),
        "the centre lands one step over: {shift:?}, wanted {step}"
    );
}

/// The step is screen px at the zoom the view lands at, not at the frame the
/// key arrives on.
#[test]
fn a_pan_keys_step_is_sized_for_the_zoom_the_flight_lands_at() {
    let mut f = parked("[zoom]\nstep = 2.0\n");
    let (centre, target) = zoom_out_flying(&mut f, 1);
    assert_eq!(target, 0.5, "precondition: the flight lands at 0.5");
    let live = f.state().zoom();
    assert!(live > 0.8, "precondition: the live zoom {live} is near 1");

    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));

    let step = f.state().config.pan_step / 0.5;
    let shift = landed_shift(&mut f, centre);
    assert!(
        approx(shift, Point::from((step, 0.0)), 1e-6),
        "{shift:?}, wanted {step}"
    );
}

#[test]
fn two_quick_pan_keys_during_a_zoom_flight_add_up_to_two_steps() {
    let mut f = parked("");
    let (centre, target) = zoom_out_flying(&mut f, 2);

    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));
    f.state().tick_viewports(TICK);
    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));

    let step = f.state().config.pan_step / target;
    let shift = landed_shift(&mut f, centre);
    assert!(
        approx(shift, Point::from((2.0 * step, 0.0)), 1e-6),
        "{shift:?}, wanted {}",
        2.0 * step
    );
}

/// A wheel notch zooming out at event time `time`.
fn wheel_notch_out_at(f: &mut Fixture, time: u32) {
    axis_at(
        f,
        &FakeDevice::mouse(),
        AxisSource::Wheel,
        (None, Some(15.0)),
        Some(120.0),
        time,
    );
}

/// Wheel notch, pan key, wheel notch, with no frame between the last two: the
/// view lands where the two notches alone land, one step over at the zoom the
/// first notch was flying to.
#[test]
fn a_pan_key_between_two_wheel_notches_keeps_its_whole_step() {
    let run = |pan: bool| {
        let mut f = parked("");
        pointer_to(&mut f, &FakeDevice::mouse(), Point::from((500.0, 300.0)));
        wheel_notch_out_at(&mut f, 1_000);
        let heading = f.state().zoom_target().expect("precondition: a zoom flies");
        f.state().tick_viewports(TICK);
        f.state().tick_viewports(TICK);
        if pan {
            f.state()
                .execute_action(&Action::PanViewport(Direction::Right));
        }
        wheel_notch_out_at(&mut f, 1_040);
        let step = f.state().config.pan_step / heading;
        settle(&mut f);
        (f.state().camera(), f.state().zoom(), heading, step)
    };
    let (alone, zoom, first, step) = run(false);
    let (panned, panned_zoom, _, _) = run(true);

    assert!(
        zoom < first,
        "precondition: the second notch zooms on from {first}: {zoom}"
    );
    assert_eq!(panned_zoom, zoom, "the pan key leaves the zoom alone");
    assert!(
        approx(panned, alone + Point::from((step, 0.0)), 1e-6),
        "{panned:?}, wanted {alone:?} one step of {step} to the right"
    );
}

/// As above with a resting cursor's edge-pan moving the flight between the pan
/// key and the second notch: the flight stays the wheel's own, so the second
/// notch still carries the rest of the step. The edge-pan travels the same with
/// and without the key.
#[test]
fn a_pan_keys_step_between_two_wheel_notches_survives_an_edge_pan_in_between() {
    let run = |pan: bool| {
        let mut f = parked(CURSOR_PAN_ON);
        let mouse = FakeDevice::mouse();
        pointer_to_screen(&mut f, &mouse, Point::from((500.0, 300.0)));
        wheel_notch_out_at(&mut f, 1_000);
        let heading = f.state().zoom_target().expect("precondition: a zoom flies");
        f.state().tick_viewports(TICK);
        if pan {
            f.state()
                .execute_action(&Action::PanViewport(Direction::Right));
        }
        pointer_to_screen(&mut f, &mouse, Point::from((50.0, 300.0)));
        assert!(
            { output_state(&f.state().active_output().unwrap()).edge_pan_velocity }.is_some(),
            "precondition: the cursor rests in the zone"
        );
        for _ in 0..3 {
            resting_cursor_frame(&mut f);
        }
        wheel_notch_out_at(&mut f, 1_040);
        pointer_to_screen(&mut f, &mouse, Point::from((500.0, 300.0)));
        let step = f.state().config.pan_step / heading;
        settle(&mut f);
        (f.state().camera(), step)
    };
    let (alone, step) = run(false);
    let (panned, _) = run(true);

    assert!(
        approx(panned, alone + Point::from((step, 0.0)), 1e-6),
        "{panned:?}, wanted {alone:?} one step of {step} to the right"
    );
}

/// A zoom animation with the anchor's canvas point already at its screen point
/// keeps that point pinned every tick while zoom lerps to target, then clears
/// cleanly with no camera-only tail.
#[test]
fn zoom_anchor_holds_screen_point() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let s = Point::from((960.0, 540.0));
    let camera = Point::from((100.0, 50.0));
    // The canvas point shown at S right now, so only zoom animates.
    let c = Point::from((camera.x + s.x, camera.y + s.y));
    f.state().with_output_state(|os| {
        os.camera = camera;
        os.zoom = 1.0;
        os.zoom_target = Some(0.5);
        os.zoom_animation_anchor = Some(ZoomAnimationAnchor {
            canvas: c,
            screen: s,
        });
        os.camera_target = None;
        os.overview_return = None;
    });

    let mut prev = dist_sq(point_at_screen(&mut f, s), c);
    let mut converged = false;
    for _ in 0..MAX_TICKS {
        f.state().tick_viewports(TICK);
        let d = dist_sq(point_at_screen(&mut f, s), c);
        assert!(
            d <= prev + 1e-6,
            "the screen anchor drifted off its canvas point"
        );
        prev = d;
        if f.state().zoom_target().is_none() {
            converged = true;
            break;
        }
    }
    assert!(
        converged,
        "zoom animation did not converge within {MAX_TICKS} ticks"
    );

    assert_eq!(f.state().zoom(), 0.5, "zoom lands exactly on target");
    assert!(
        approx(point_at_screen(&mut f, s), c, 1e-9),
        "the anchor's canvas point ends at its screen point"
    );
    assert!(zoom_anchor(&mut f).is_none());
    assert!(
        f.state().camera_target().is_none(),
        "there is no camera-only handoff tail"
    );
}

/// The coupled-finish invariant: when zoom reaches its close band it snaps to
/// target, but the animation stays alive while the anchor is still off its
/// screen point — and it drives the camera directly, never handing off through
/// `camera_target`. Both coordinates then clear in the same tick.
#[test]
fn zoom_finish_is_coupled() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let s = Point::from((960.0, 540.0));
    let camera = Point::from((100.0, 50.0));
    let zoom = 0.4995;
    // Displace the anchor's canvas point ~100px from the point now shown at S.
    let at_screen: Point<f64, Logical> =
        Point::from((camera.x + s.x / zoom, camera.y + s.y / zoom));
    let c = Point::from((at_screen.x + 100.0, at_screen.y));
    f.state().with_output_state(|os| {
        os.camera = camera;
        os.zoom = zoom;
        os.zoom_target = Some(0.5);
        os.zoom_animation_anchor = Some(ZoomAnimationAnchor {
            canvas: c,
            screen: s,
        });
        os.camera_target = None;
        os.overview_return = None;
    });

    f.state().tick_viewports(TICK);

    assert_eq!(
        f.state().zoom(),
        0.5,
        "zoom snaps to target inside the close band"
    );
    assert!(
        f.state().zoom_target().is_some(),
        "the animation keeps running while the anchor converges"
    );
    assert!(
        f.state().camera_target().is_none(),
        "the anchor drives the camera directly, no handoff"
    );

    run_zoom_animation(&mut f);

    assert!(zoom_anchor(&mut f).is_none());
    assert!(f.state().camera_target().is_none());
    let expected_camera = Point::from((c.x - s.x / 0.5, c.y - s.y / 0.5));
    assert!(
        approx(f.state().camera(), expected_camera, 1e-9),
        "the camera lands exactly where the finish places it, not one lerp short"
    );
}

/// A keyboard zoom action anchors on the viewport center: the anchor's screen
/// point is the usable center and its canvas point is what that center shows,
/// which ends back under the center at the new zoom.
#[test]
fn zoom_action_anchors_at_viewport_center() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let camera = f.state().camera();
    let zoom = f.state().zoom();
    let center = f.state().usable_center_screen();

    f.state().execute_action(&Action::ZoomOut);

    let anchor = zoom_anchor(&mut f).expect("a zoom action arms the anchor");
    assert!(
        approx(anchor.screen, center, 1e-9),
        "the anchor screen point is the viewport center"
    );
    let expected_canvas = Point::from((camera.x + center.x / zoom, camera.y + center.y / zoom));
    assert!(
        approx(anchor.canvas, expected_canvas, 1e-9),
        "the anchor canvas point is what the viewport center shows"
    );

    run_zoom_animation(&mut f);

    assert!(
        approx(point_at_screen(&mut f, center), anchor.canvas, 1e-9),
        "the anchor's canvas point ends back under the viewport center"
    );
}

/// A `[zoom] step` below 1 makes zoom-out magnify, and the action still stops
/// at the default `max` of `NATIVE_ZOOM`.
#[test]
fn zoom_out_with_a_step_below_1_stops_at_the_max_zoom() {
    let mut f = Fixture::with_config(config("[zoom]\nstep = 0.5\n"));
    f.add_output(1, (1920, 1080));
    super::park_view(&mut f, Point::from((0.0, 0.0)), 0.5);

    for press in 1..=4 {
        f.state().execute_action(&Action::ZoomOut);
        let target = f
            .state()
            .zoom_target()
            .expect("the action arms a zoom target");
        assert!(
            target <= driftwm::canvas::NATIVE_ZOOM,
            "press {press}: zoom target {target} is past the max zoom"
        );
        super::settle(&mut f);
    }
}

/// With the same step, zoom-in shrinks, and the action still stops at the
/// state's minimum zoom.
#[test]
fn zoom_in_with_a_step_below_1_stops_at_the_min_zoom() {
    let mut f = Fixture::with_config(config("[zoom]\nstep = 0.5\n"));
    f.add_output(1, (1920, 1080));
    super::park_view(&mut f, Point::from((0.0, 0.0)), 1.0);

    for press in 1..=8 {
        f.state().execute_action(&Action::ZoomIn);
        let target = f
            .state()
            .zoom_target()
            .expect("the action arms a zoom target");
        let min = f.state().min_zoom();
        assert!(
            target >= min,
            "press {press}: zoom target {target} is below the min zoom {min}"
        );
        super::settle(&mut f);
    }
}

/// Tick `output`'s viewport until its camera and zoom flights are over, asserting
/// that every tick which moved the view left the output either marked for a
/// redraw or still animating, which udev marks on its own after the tick.
fn tick_flight_asserting_each_move_redraws(f: &mut Fixture, output: &smithay::output::Output) {
    let view = || {
        let os = output_state(output);
        (os.camera, os.zoom)
    };
    for _ in 0..MAX_TICKS {
        let in_flight = {
            let os = output_state(output);
            os.camera_target.is_some() || os.zoom_target.is_some()
        };
        if !in_flight {
            return;
        }
        f.state().redraws_needed.clear();
        let before = view();
        f.state().tick_viewports(TICK);
        if view() != before {
            assert!(
                f.state().redraws_needed.contains(output)
                    || f.state().output_has_active_animations(output),
                "a tick moved the view and left nothing to compose it: {before:?} -> {:?}",
                view()
            );
        }
    }
    panic!("the flight did not land within {MAX_TICKS} ticks");
}

/// `zoom-reset` snaps the last sliver of zoom and clears the flight in one tick;
/// that snap must still be drawn, or the output rests a hair short of zoom 1.
#[test]
fn the_tick_that_lands_a_zoom_reset_still_redraws_the_output() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    f.state().with_output_state(|os| os.zoom = 0.5);

    f.state().execute_action(&Action::ZoomReset);
    tick_flight_asserting_each_move_redraws(&mut f, &output);

    assert_eq!(f.state().zoom(), 1.0, "the reset lands on zoom 1");
}

/// A camera-only flight ends the same way: the last half pixel is snapped and
/// the target cleared in one tick, and that frame has to be composed too.
#[test]
fn the_tick_that_lands_a_pan_still_redraws_the_output() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));

    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));
    let target = f
        .state()
        .camera_target()
        .expect("a pan sets a camera target");
    tick_flight_asserting_each_move_redraws(&mut f, &output);

    assert_eq!(f.state().camera(), target, "the pan lands on its target");
}

/// Camera at the canvas origin, zoom 1, so canvas and screen coincide.
fn origin_view(f: &mut Fixture) {
    f.state().with_output_state(|os| {
        os.camera = Point::from((0.0, 0.0));
        os.zoom = 1.0;
    });
}

/// Put a camera and a zoom flight in progress, aimed far enough away that a
/// handful of ticks move the camera by hundreds of canvas pixels.
fn arm_distant_flight(f: &mut Fixture) {
    arm_distant_pan(f);
    f.state().with_output_state(|os| os.zoom_target = Some(2.0));
}

/// The camera half of `arm_distant_flight` alone. The tick runs the zoom step
/// too, and a zoom moves the pointer's canvas position off the camera delta,
/// so a test about what the pan does to a grab arms only the pan.
fn arm_distant_pan(f: &mut Fixture) {
    f.state().with_output_state(|os| {
        os.camera_target = Some(Point::from((2000.0, 0.0)));
    });
}

/// How many configures the client has seen and the size the last one carried. A
/// resize nobody asked for shows up as another configure with a bigger size, so
/// pinning both catches it whichever way the fixture's baseline sits.
fn configure_trace(
    f: &mut Fixture,
    id: ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
) -> (usize, (i32, i32)) {
    let configures = &f.client(id).window(surface).configures_received;
    (
        configures.len(),
        configures
            .last()
            .expect("the client has been configured at least once")
            .1
            .size,
    )
}

/// Map one 400x300 client at canvas (400, 300) on a single output, viewport at
/// the origin — the shared fixture for the grab-versus-camera scenarios.
fn one_window(f: &mut Fixture) -> (ClientId, wayland_client::protocol::wl_surface::WlSurface) {
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(f, id, "a", (400, 300));
    let window = window_by_app_id(f, "a").unwrap();
    origin_view(f);
    f.state()
        .map_window(StageWindow::Client(window), (400, 300), true);
    (id, surface)
}

/// A resize grab measures every delta from the canvas point it was pressed at,
/// and a camera tick warps the pointer synchronously into whatever grab is live.
/// A flight still running when the grab installs would therefore resize the
/// window from a mouse that never moved.
#[test]
fn a_camera_flight_does_not_resize_the_window_a_resize_grab_just_took() {
    let mut f = Fixture::new();
    let (id, surface) = one_window(&mut f);
    let window = window_by_app_id(&mut f, "a").unwrap();

    arm_distant_flight(&mut f);
    assert!(
        f.state().camera_target().is_some(),
        "precondition: a camera flight is in progress when the grab installs"
    );

    let grab_at = Point::from((790.0, 450.0));
    let pointer = f.state().seat.get_pointer().unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    assert!(
        f.state().start_compositor_resize_with_edge(
            &pointer,
            &window,
            grab_at,
            BTN_LEFT,
            serial,
            Some(xdg_toplevel::ResizeEdge::Right),
            false,
        ),
        "precondition: the resize grab installed"
    );
    // Park the cursor on the grab origin, so anything the size does from here is
    // the camera's doing and not the pointer's.
    motion(&mut f, grab_at);
    f.double_roundtrip(id);
    let before = configure_trace(&mut f, id, &surface);
    assert!(
        f.state().seat.get_pointer().unwrap().is_grabbed(),
        "precondition: the pointer is grabbed, so a warp reaches the grab \
         synchronously instead of taking the deferred branch"
    );

    for _ in 0..5 {
        f.state().tick_viewports(TICK);
    }
    f.double_roundtrip(id);

    assert_eq!(
        configure_trace(&mut f, id, &surface),
        before,
        "a motionless mouse resized nothing"
    );
    end_grab(&mut f);
}

/// The move half of the same rule. Driven through `try_start_gesture_move`
/// rather than the pinned path, whose screen-space math shifts cursor and
/// camera by the same delta and so cannot show the defect either way.
#[test]
fn a_camera_flight_does_not_move_the_window_a_move_grab_just_took() {
    let mut f = Fixture::new();
    let (_id, _surface) = one_window(&mut f);
    let element = StageWindow::Client(window_by_app_id(&mut f, "a").unwrap());

    arm_distant_flight(&mut f);
    assert!(
        f.state().camera_target().is_some(),
        "precondition: a camera flight is in progress when the grab installs"
    );

    let grab_at = Point::from((600.0, 450.0));
    assert!(
        f.state().try_start_gesture_move(grab_at, false),
        "precondition: the move grab installed"
    );
    motion(&mut f, grab_at);
    assert!(
        f.state().seat.get_pointer().unwrap().is_grabbed(),
        "precondition: the pointer is grabbed, so a warp reaches the grab \
         synchronously instead of taking the deferred branch"
    );

    for _ in 0..5 {
        f.state().tick_viewports(TICK);
    }

    assert_eq!(
        f.state().stage.position_of_i32(&element),
        Some(Point::from((400, 300))),
        "a motionless mouse dragged nothing"
    );
    end_grab(&mut f);
}

/// `begin_client_resize` is the chokepoint every client-resize entry point runs
/// through, so stopping the flight there covers all of them at once.
#[test]
fn starting_a_client_resize_ends_the_camera_flight() {
    let mut f = Fixture::new();
    let (_id, _surface) = one_window(&mut f);
    let window = window_by_app_id(&mut f, "a").unwrap();

    arm_distant_flight(&mut f);
    let pointer = f.state().seat.get_pointer().unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    assert!(f.state().start_compositor_resize_with_edge(
        &pointer,
        &window,
        Point::from((790.0, 450.0)),
        BTN_LEFT,
        serial,
        Some(xdg_toplevel::ResizeEdge::Right),
        false,
    ));

    assert!(f.state().camera_target().is_none(), "the pan is called off");
    assert!(f.state().zoom_target().is_none(), "and so is the zoom");
    end_grab(&mut f);
}

/// `arm_interactive_move` is the other chokepoint: every move-grab install and
/// the stand-in resize arms run through it.
#[test]
fn starting_a_move_grab_ends_the_camera_flight() {
    let mut f = Fixture::new();
    let (_id, _surface) = one_window(&mut f);

    arm_distant_flight(&mut f);
    assert!(
        f.state()
            .try_start_gesture_move(Point::from((600.0, 450.0)), false)
    );

    assert!(f.state().camera_target().is_none(), "the pan is called off");
    assert!(f.state().zoom_target().is_none(), "and so is the zoom");
    end_grab(&mut f);
}

/// A stand-in resize reaches neither `begin_client_resize` (there is no client
/// to configure) nor any move grab, and still has to stop the flight — it runs
/// the same `ResizeGrab` against the same frozen anchor.
#[test]
fn starting_a_stand_in_resize_ends_the_camera_flight() {
    let config = config(
        r#"
        [mouse.anywhere]
        "super+left" = "resize-window"
    "#,
    );
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);
    let sid = f
        .state()
        .insert_suspended_for_test(1, (400, 300), Size::from((400, 300)), "s", "S");

    arm_distant_flight(&mut f);
    let pointer = f.state().seat.get_pointer().unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    let held = ModifiersState {
        logo: true,
        ..Default::default()
    };
    assert!(
        f.state().try_suspended_button(
            &pointer,
            Point::from((790.0, 450.0)),
            BTN_LEFT,
            serial,
            held
        ),
        "precondition: the stand-in resize grab installed"
    );

    assert!(f.state().camera_target().is_none(), "the pan is called off");
    assert!(f.state().zoom_target().is_none(), "and so is the zoom");
    end_grab(&mut f);
    f.state().dismiss_suspended(sid);
}

/// Scoping the cancel to the active output leaves a real hole: the cancel runs
/// once at install, but `focused_output` keeps moving — a `ResizeGrab` forces it
/// onto its own output on the first motion that crosses — so a flight left
/// running elsewhere becomes the active one mid-grab and warps the pointer then.
#[test]
fn a_grab_install_ends_the_camera_flight_on_every_output() {
    let mut f = Fixture::new();
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1280, 720));
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(window.clone()), (400, 300), true);
    assert_eq!(
        f.state().active_output(),
        Some(out1),
        "precondition: the grab installs while the other output is inactive"
    );

    {
        let mut os = output_state(&out2);
        os.camera_target = Some(Point::from((2000.0, 0.0)));
        os.zoom_target = Some(2.0);
    }

    let pointer = f.state().seat.get_pointer().unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    assert!(f.state().start_compositor_resize_with_edge(
        &pointer,
        &window,
        Point::from((790.0, 450.0)),
        BTN_LEFT,
        serial,
        Some(xdg_toplevel::ResizeEdge::Right),
        false,
    ));

    let os = output_state(&out2);
    assert!(
        os.camera_target.is_none() && os.zoom_target.is_none(),
        "the inactive output's flight is called off too"
    );
    drop(os);
    end_grab(&mut f);
}

/// Edge-pan is the one camera motion a grab does cause, and it drives the camera
/// directly rather than through `camera_target` — so the install cancel must
/// leave it alone.
#[test]
fn edge_pan_still_drives_the_camera_under_a_live_move_grab() {
    let mut f = Fixture::new();
    let out = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(window), (400, 300), true);

    assert!(
        f.state()
            .try_start_gesture_move(Point::from((600.0, 450.0)), false)
    );
    // Drag into the left edge zone; the grab arms edge-pan itself.
    motion(&mut f, Point::from((50.0, 500.0)));
    assert!(
        { output_state(&out).edge_pan_velocity }.is_some(),
        "precondition: the drag armed edge-pan"
    );

    // Every tick re-drives the grab through `warp_pointer`, which re-arms the
    // request — so a suppression anywhere in that loop shows up as a camera that
    // stalls, not only as a missing first step.
    let mut previous = f.state().camera().x;
    for _ in 0..3 {
        f.state().tick_viewports(TICK);
        let now = f.state().camera().x;
        assert!(
            now < previous,
            "the grab's own camera motion still runs, tick after tick"
        );
        previous = now;
    }
    end_grab(&mut f);
}

/// A wheel zoom anchors the canvas point under the cursor, and every zoom tick
/// rebuilds the camera from that anchor. Edge-pan moving the camera underneath
/// it would get pulled straight back, stalling a drag in the edge zone — and the
/// zoom would never finish either, the pan keeping it off its anchor.
#[test]
fn a_wheel_zoom_during_an_edge_pan_drag_lets_both_carry_on() {
    let mut f = Fixture::with_config(config(
        r#"
        [mouse.on-window]
        "mod+middle" = "move-window"
    "#,
    ));
    let out = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(window.clone()), (400, 300), true);

    let mouse = FakeDevice::mouse();
    key_press(&mut f, KEY_LEFTMETA);
    pointer_to(&mut f, &mouse, Point::from((600.0, 450.0)));
    press(&mut f, &mouse, BTN_MIDDLE);
    pointer_to(&mut f, &mouse, Point::from((50.0, 500.0)));
    assert!(
        { output_state(&out).edge_pan_velocity }.is_some(),
        "precondition: the drag armed edge-pan"
    );

    let resting = f.state().zoom_target();
    wheel_notch_down(&mut f, &mouse);
    assert_ne!(
        f.state().zoom_target(),
        resting,
        "precondition: the notch armed a zoom-out"
    );

    let mut trace = Vec::new();
    for _ in 0..60 {
        // The frame tick measures its own dt off the wall clock.
        f.state().last_animation_tick = Instant::now() - TICK;
        f.state().tick_all_animations();
        trace.push((f.state().camera().x, window_position(&mut f, &window).x));
    }

    // A whole pixel per tick: the stall is an asymptotic approach, so a bare
    // "still decreasing" passes on the vanishing steps it ends in.
    for pair in trace[trace.len() - 10..].windows(2) {
        let ((camera_before, window_before), (camera_after, window_after)) = (pair[0], pair[1]);
        assert!(
            camera_before - camera_after >= 1.0,
            "the edge-pan keeps moving the camera: {camera_before} -> {camera_after}"
        );
        assert!(
            window_before - window_after >= 1,
            "and the dragged window with it: {window_before} -> {window_after}"
        );
    }
    assert_eq!(f.state().zoom_target(), None, "the zoom lands");

    release(&mut f, &mouse, BTN_MIDDLE);
    key_release(&mut f, KEY_LEFTMETA);
}

/// A press on the canvas catches a flight in progress, as every grab install
/// does — even though the pan grab, held still, ignores the warps the flight
/// sends it.
#[test]
fn a_press_on_the_canvas_catches_a_camera_flight() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);
    arm_distant_flight(&mut f);

    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, Point::from((600.0, 450.0)));
    press(&mut f, &mouse, BTN_LEFT);
    assert!(
        f.state()
            .seat
            .get_pointer()
            .unwrap()
            .with_grab(|_, g| g.is::<PanGrab>())
            .unwrap_or(false),
        "precondition: a press on empty canvas starts a PanGrab"
    );

    for _ in 0..10 {
        f.state().tick_viewports(TICK);
    }
    assert!(f.state().camera_target().is_none(), "the pan is called off");
    assert!(f.state().zoom_target().is_none(), "and so is the zoom");

    release(&mut f, &mouse, BTN_LEFT);
}

/// The zoom tick warps the pointer to hold its screen spot, and under a pan
/// grab that warp arrives as a motion. A cursor that has not moved on screen is
/// no pan, so it must not end the wheel zoom that caused it.
#[test]
fn a_wheel_zoom_under_a_held_still_pan_grab_lands() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    // Far from the origin, so the warp's canvas-to-screen round trip leaves
    // float noise instead of the exact zero it happens to give at the origin.
    let camera = Point::from((12345.678, -9876.543));
    f.state().with_output_state(|os| {
        os.camera = camera;
        os.zoom = 1.0;
    });

    let mouse = FakeDevice::mouse();
    key_press(&mut f, KEY_LEFTMETA);
    pointer_to(&mut f, &mouse, camera + Point::from((600.37, 450.71)));
    press(&mut f, &mouse, BTN_LEFT);
    assert!(
        f.state()
            .seat
            .get_pointer()
            .unwrap()
            .with_grab(|_, g| g.is::<PanGrab>())
            .unwrap_or(false),
        "precondition: mod+left started a PanGrab"
    );

    wheel_notch_down(&mut f, &mouse);
    let target = f
        .state()
        .zoom_target()
        .expect("precondition: the notch armed a zoom");
    assert!(target < 1.0, "precondition: the notch zooms out");

    run_zoom_animation(&mut f);
    assert_eq!(
        f.state().zoom(),
        target,
        "the zoom lands where the notch aimed it"
    );

    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTMETA);
}

/// Drag the right edge out by a fractional amount, so the grab is carrying a
/// real displacement rather than sitting on its origin where every delta reads
/// as zero regardless. Fractional because the delta feeds an `as i32`
/// truncation and the screen round-trip is only exact to within an ulp.
const DRAG_OUT: Point<f64, Logical> = Point::new(60.5, 0.0);

/// Cancelling the flight at grab install only covers the flights already
/// running. Sixteen producers can arm one mid-drag — a keyboard pan, a bookmark
/// jump, a window mapping — and the warp that follows is not the user's hand.
#[test]
fn a_camera_flight_armed_after_a_resize_grab_does_not_resize_the_window() {
    let mut f = Fixture::new();
    let (id, surface) = one_window(&mut f);
    let window = window_by_app_id(&mut f, "a").unwrap();

    let grab_at = Point::from((790.0, 450.0));
    let pointer = f.state().seat.get_pointer().unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    assert!(
        f.state().start_compositor_resize_with_edge(
            &pointer,
            &window,
            grab_at,
            BTN_LEFT,
            serial,
            Some(xdg_toplevel::ResizeEdge::Right),
            false,
        ),
        "precondition: the resize grab installed"
    );
    motion(&mut f, grab_at + DRAG_OUT);
    f.double_roundtrip(id);
    let before = configure_trace(&mut f, id, &surface);

    arm_distant_pan(&mut f);
    assert!(
        f.state().seat.get_pointer().unwrap().is_grabbed(),
        "precondition: the pointer is grabbed, so a warp reaches the grab \
         synchronously instead of taking the deferred branch"
    );
    for _ in 0..5 {
        f.state().tick_viewports(TICK);
    }
    f.double_roundtrip(id);

    assert!(
        f.state().camera().x > 100.0,
        "precondition: the flight moved the camera a long way — an unchanged \
         trace means nothing if nothing happened"
    );
    assert_eq!(
        configure_trace(&mut f, id, &surface),
        before,
        "the canvas slid under a held edge without resizing it"
    );
    end_grab(&mut f);
}

/// The zoom half. The cursor has to be off the grab origin first: parked on it
/// the screen delta is zero at any zoom, and an anchor that divided by the
/// *live* zoom would sail through.
#[test]
fn a_zoom_flight_armed_after_a_resize_grab_does_not_rescale_the_window() {
    let mut f = Fixture::new();
    let (id, surface) = one_window(&mut f);
    let window = window_by_app_id(&mut f, "a").unwrap();

    let grab_at = Point::from((790.0, 450.0));
    let pointer = f.state().seat.get_pointer().unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    assert!(
        f.state().start_compositor_resize_with_edge(
            &pointer,
            &window,
            grab_at,
            BTN_LEFT,
            serial,
            Some(xdg_toplevel::ResizeEdge::Right),
            false,
        ),
        "precondition: the resize grab installed"
    );
    motion(&mut f, grab_at + DRAG_OUT);
    f.double_roundtrip(id);
    let before = configure_trace(&mut f, id, &surface);
    assert_eq!(
        before.1,
        (460, 300),
        "precondition: the drag is displaced from the grab origin, so a zoom \
         change has something to rescale"
    );

    f.state().with_output_state(|os| os.zoom_target = Some(0.5));
    run_zoom_animation(&mut f);
    f.double_roundtrip(id);

    assert_eq!(
        f.state().zoom(),
        0.5,
        "precondition: the zoom flight actually ran"
    );
    assert_eq!(
        configure_trace(&mut f, id, &surface),
        before,
        "the drag stayed the size the hand made it, at the new zoom"
    );
    end_grab(&mut f);
}

/// The pinned arm freezes its anchor too. It already measured in screen space,
/// but re-projecting a canvas anchor through the live camera every motion drifts
/// it by the camera delta scaled by zoom.
#[test]
fn a_camera_flight_armed_after_a_pinned_resize_grab_does_not_resize_the_window() {
    let config = config(
        r#"
        [[window_rules]]
        app_id = "a"
        pinned_to_screen = true
        size = [400, 300]
    "#,
    );
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));
    origin_view(&mut f);
    let window = window_by_app_id(&mut f, "a").unwrap();
    let site = f
        .state()
        .stage
        .pin_of(&window)
        .expect("precondition: the rule pinned the window to the screen")
        .screen_pos;

    // Camera and zoom are the identity here, so the pin's screen rect and its
    // canvas rect coincide and the grab point can be written in either.
    let grab_at = Point::from((site.x as f64 + 390.0, site.y as f64 + 150.0));
    let pointer = f.state().seat.get_pointer().unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    assert!(
        f.state().start_compositor_resize_with_edge(
            &pointer,
            &window,
            grab_at,
            BTN_LEFT,
            serial,
            Some(xdg_toplevel::ResizeEdge::Right),
            false,
        ),
        "precondition: the pinned resize grab installed"
    );
    motion(&mut f, grab_at + DRAG_OUT);
    f.double_roundtrip(id);
    let before = configure_trace(&mut f, id, &surface);

    arm_distant_pan(&mut f);
    for _ in 0..5 {
        f.state().tick_viewports(TICK);
    }
    f.double_roundtrip(id);

    assert!(
        f.state().camera().x > 100.0,
        "precondition: the flight moved the camera a long way — an unchanged \
         trace means nothing if nothing happened"
    );
    assert_eq!(
        configure_trace(&mut f, id, &surface),
        before,
        "a pinned window ignores the camera it is pinned away from"
    );
    end_grab(&mut f);
}

/// The move grab is the deliberate opposite, and the ordering that breaks the
/// resize grab is the one that makes this work: hold a window, jump somewhere
/// else, and the window comes along.
#[test]
fn a_camera_flight_armed_after_a_move_grab_still_carries_the_window() {
    let mut f = Fixture::new();
    let (_id, _surface) = one_window(&mut f);
    let element = StageWindow::Client(window_by_app_id(&mut f, "a").unwrap());

    let grab_at = Point::from((600.0, 450.0));
    assert!(
        f.state().try_start_gesture_move(grab_at, false),
        "precondition: the move grab installed"
    );
    motion(&mut f, grab_at);
    assert_eq!(
        f.state().stage.position_of_i32(&element),
        Some(Point::from((400, 300))),
        "precondition: the grab itself moved nothing"
    );

    arm_distant_pan(&mut f);
    for _ in 0..5 {
        f.state().tick_viewports(TICK);
    }

    let travelled = f.state().camera().x;
    assert!(
        travelled > 100.0,
        "precondition: the flight moved the camera a long way, not a hair"
    );
    let position = f.state().stage.position_of_i32(&element).unwrap();
    assert!(
        (position.x as f64 - (400.0 + travelled)).abs() <= 1.0,
        "the held window rode the camera to {travelled}, landing at {position:?}"
    );
    end_grab(&mut f);
}

/// Long enough for the 50 ms auto-launch deadline to be safely in the past.
const PAST_MOMENTUM_DEADLINE: Duration = Duration::from_millis(80);

/// Two pans a few ms apart on `output`, which is what the velocity tracker needs
/// to produce a non-zero launch velocity — one sample launches at zero.
fn pan_burst(f: &mut Fixture, output: &smithay::output::Output, first_time_ms: u32) {
    f.state()
        .drift_pan_on(Point::from((10.0, 0.0)), first_time_ms, output);
    f.state()
        .drift_pan_on(Point::from((10.0, 0.0)), first_time_ms + 10, output);
}

fn coasting(output: &smithay::output::Output) -> bool {
    output_state(output).momentum.coasting
}

/// A pan burst arrives at touchpad rates, so the auto-launch timer is inserted
/// once and left alone; only its deadline moves.
#[test]
fn a_pan_burst_arms_the_momentum_timer_once() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);

    f.state().drift_pan(Point::from((10.0, 0.0)), 0);
    let armed = f.state().momentum_timer;
    assert!(
        armed.is_some(),
        "the first pan of the burst armed the timer"
    );
    let first_deadline = f.state().momentum_deadline.clone().unwrap().0;

    for n in 1..8 {
        f.state().drift_pan(Point::from((10.0, 0.0)), n * 5);
        assert_eq!(
            f.state().momentum_timer,
            armed,
            "pan {n} rode the timer already armed instead of re-registering one"
        );
    }

    assert!(
        f.state().momentum_deadline.clone().unwrap().0 > first_deadline,
        "the deadline is what the burst moves"
    );
}

/// The timer fires once, launches, and drops itself — and clears its own token
/// on the way out, so the next burst arms a fresh one. Leaving the token set
/// would wedge the lazy re-arm and silently kill auto-launch for the session.
#[test]
fn the_momentum_timer_fires_once_and_a_later_pan_re_arms_it() {
    let mut f = Fixture::new();
    let out = f.add_output(1, (1920, 1080));
    origin_view(&mut f);

    pan_burst(&mut f, &out, 0);
    std::thread::sleep(PAST_MOMENTUM_DEADLINE);
    f.pump(1);

    assert!(
        f.state().momentum_timer.is_none(),
        "the fired timer dropped itself"
    );
    assert!(
        f.state().momentum_deadline.is_none(),
        "and took its deadline with it"
    );
    assert!(
        coasting(&out),
        "the finger lift the touchpad never reported auto-launched momentum"
    );

    pan_burst(&mut f, &out, 100);
    assert!(
        !coasting(&out),
        "precondition: the new burst is live input again"
    );
    assert!(
        f.state().momentum_timer.is_some(),
        "the next burst arms a fresh timer"
    );

    std::thread::sleep(PAST_MOMENTUM_DEADLINE);
    f.pump(1);
    assert!(
        coasting(&out),
        "and it fires, so auto-launch survives the first burst"
    );
}

/// A pan driven onto a non-active output launches momentum *there*. The deadline
/// carries the output it was armed for, rather than the callback asking which
/// output happens to be active when it fires.
#[test]
fn a_pan_on_an_inactive_output_auto_launches_momentum_there() {
    let mut f = Fixture::new();
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1280, 720));
    assert_eq!(
        f.state().active_output(),
        Some(out1.clone()),
        "precondition: the panned output is not the active one"
    );

    pan_burst(&mut f, &out2, 0);
    std::thread::sleep(PAST_MOMENTUM_DEADLINE);
    f.pump(1);

    assert!(coasting(&out2), "the output the hand panned coasts");
    assert!(
        !coasting(&out1),
        "and the active output, which was never panned, does not"
    );
}

/// A real finger lift launches immediately and disarms the deadline; the timer
/// it leaves behind fires once, finds nothing pending, and collects itself
/// without launching a second time.
#[test]
fn an_explicit_launch_leaves_the_armed_timer_to_collect_itself() {
    let mut f = Fixture::new();
    let out = f.add_output(1, (1920, 1080));
    origin_view(&mut f);

    pan_burst(&mut f, &out, 0);
    f.state().launch_momentum();
    assert!(
        f.state().momentum_deadline.is_none(),
        "the lift took the pending auto-launch with it"
    );
    assert!(coasting(&out), "and launched momentum itself");

    output_state(&out).momentum.stop();
    std::thread::sleep(PAST_MOMENTUM_DEADLINE);
    f.pump(1);

    assert!(
        f.state().momentum_timer.is_none(),
        "the orphaned timer collected itself"
    );
    assert!(
        !coasting(&out),
        "and did not launch a second time behind the lift"
    );
}

/// `cancel_animations_on` is per-output — fit, navigation and every grab install
/// route through it — so it must disarm only a launch pending on its own output.
#[test]
fn cancelling_one_output_leaves_anothers_pending_launch_armed() {
    let mut f = Fixture::new();
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1280, 720));

    pan_burst(&mut f, &out2, 0);
    assert!(
        f.state().momentum_deadline.is_some(),
        "precondition: a launch is pending on the second output"
    );

    f.state().cancel_animations_on(&out1);
    assert!(
        f.state().momentum_deadline.is_some(),
        "a cancel on the other output leaves it armed"
    );

    f.state().cancel_animations_on(&out2);
    assert!(
        f.state().momentum_deadline.is_none(),
        "its own output's cancel disarms it"
    );

    std::thread::sleep(PAST_MOMENTUM_DEADLINE);
    f.pump(1);
    assert!(
        !coasting(&out2),
        "so the cancelled burst never coasts after the fact"
    );
}

/// An explicit launch disarms per-output for the same reason: a finger lift
/// reported on one screen must not swallow the auto-launch another screen's
/// burst is still waiting on.
#[test]
fn launching_one_output_leaves_anothers_pending_launch_armed() {
    let mut f = Fixture::new();
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1280, 720));
    assert_eq!(
        f.state().active_output(),
        Some(out1.clone()),
        "precondition: the lift below lands on the output that was never panned"
    );

    pan_burst(&mut f, &out2, 0);
    assert!(
        f.state().momentum_deadline.is_some(),
        "precondition: a launch is pending on the second output"
    );

    // The finger-lift path, which targets the active output.
    f.state().launch_momentum();
    assert!(
        f.state().momentum_deadline.is_some(),
        "a lift on the other output leaves it armed"
    );

    std::thread::sleep(PAST_MOMENTUM_DEADLINE);
    f.pump(1);
    assert!(
        coasting(&out2),
        "so the burst still gets the auto-launch it was waiting for"
    );
}

const RIGHT_DRAG_FOCUSES_NEAREST: &str = r#"
[mouse.on-canvas]
"right" = "focus-nearest"
"#;

const MIDDLE_DRAG_PANS: &str = r#"
[mouse.on-canvas]
"middle" = "pan-viewport"
"#;

const TABLET_ON_SECOND_OUTPUT: &str = r#"
[input.tablet]
map_to_output = "HEADLESS-2"
"#;

/// A two-finger scroll over empty canvas, lifted while still moving.
fn trackpad_fling(f: &mut Fixture) {
    let touchpad = FakeDevice::touchpad();
    for time in [20_000, 20_004, 20_008] {
        trackpad_scroll_axes_at(f, &touchpad, (None, Some(30.0)), time);
    }
    trackpad_scroll_lift_at(f, &touchpad, 20_012);
}

/// Tick until nothing on `output` animates any more; false if it never stops.
fn comes_to_rest(f: &mut Fixture, output: &smithay::output::Output) -> bool {
    for _ in 0..MAX_TICKS {
        if !f.state().output_has_active_animations(output) {
            return true;
        }
        f.state().tick_viewports(TICK);
    }
    false
}

/// A pan whose grab another button's drag takes over never sees its own
/// release. That must not leave its output holding momentum back as though the
/// pan were still live: the next fling there coasts and comes to rest, rather
/// than hanging as an animation that never ticks.
#[test]
fn a_fling_after_a_pan_another_drag_took_over_coasts_and_comes_to_rest() {
    let mut f = Fixture::with_config(config(RIGHT_DRAG_FOCUSES_NEAREST));
    let output = f.add_output(1, (1920, 1080));
    origin_view(&mut f);

    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, Point::from((600.0, 450.0)));
    press(&mut f, &mouse, BTN_LEFT);
    pointer_relative_motion(&mut f, &mouse, Point::from((40.0, 0.0)));
    press(&mut f, &mouse, BTN_RIGHT);
    assert!(
        f.state()
            .seat
            .get_pointer()
            .unwrap()
            .with_grab(|_, g| g.is::<NavigateGrab>())
            .unwrap_or(false),
        "precondition: the right press took the grab over from the pan"
    );
    release(&mut f, &mouse, BTN_RIGHT);
    release(&mut f, &mouse, BTN_LEFT);

    trackpad_fling(&mut f);
    let lifted_at = f.state().camera();
    assert!(comes_to_rest(&mut f, &output), "the fling comes to rest");
    assert_ne!(
        f.state().camera(),
        lifted_at,
        "after coasting the camera on"
    );
}

/// A pen coming into range on another output makes that output the active one
/// while a mouse pan is still held. The release lifts the hold on the output
/// the pan ran on, which is where its fling goes.
#[test]
fn a_pan_released_after_a_pen_made_another_output_active_flings_where_it_panned() {
    let mut f = Fixture::with_config(config(TABLET_ON_SECOND_OUTPUT));
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1280, 720));
    origin_view(&mut f);
    let pen = FakeDevice::tablet();
    tablet_added(&mut f, &pen);

    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, Point::from((600.0, 450.0)));
    press(&mut f, &mouse, BTN_LEFT);
    // Pinned 10 ms apart, so the release has a fling to launch.
    pointer_relative_motion_at(&mut f, &mouse, Point::from((40.0, 0.0)), 1_000);
    pointer_relative_motion_at(&mut f, &mouse, Point::from((40.0, 0.0)), 1_010);
    pen_proximity_in_screen(&mut f, &pen, Point::from((640.0, 360.0)));
    assert_eq!(
        f.state().active_output(),
        Some(out2),
        "precondition: the pen made its own output the active one"
    );
    release(&mut f, &mouse, BTN_LEFT);

    let released_at = output_state(&out1).camera;
    assert!(comes_to_rest(&mut f, &out1), "the fling comes to rest");
    assert_ne!(
        output_state(&out1).camera,
        released_at,
        "after coasting the panned camera on"
    );
}

/// A pan whose grab a second pan takes over hands the hold straight on, so
/// momentum that auto-launches under the still hand leaves the camera where
/// the hand holds it.
#[test]
fn a_pan_taking_over_from_another_pan_still_holds_the_camera() {
    let mut f = Fixture::with_config(config(MIDDLE_DRAG_PANS));
    let output = f.add_output(1, (1920, 1080));
    origin_view(&mut f);

    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, Point::from((600.0, 450.0)));
    press(&mut f, &mouse, BTN_LEFT);
    press(&mut f, &mouse, BTN_MIDDLE);
    assert_eq!(
        f.state()
            .seat
            .get_pointer()
            .unwrap()
            .with_grab(|_, g| g.is::<PanGrab>().then(|| g.start_data().button))
            .flatten(),
        Some(BTN_MIDDLE),
        "precondition: the middle press started a pan of its own"
    );
    pointer_relative_motion_at(&mut f, &mouse, Point::from((40.0, 0.0)), 1_000);
    pointer_relative_motion_at(&mut f, &mouse, Point::from((40.0, 0.0)), 1_010);
    std::thread::sleep(PAST_MOMENTUM_DEADLINE);
    f.pump(1);
    assert!(
        coasting(&output),
        "precondition: the still hand auto-launched momentum"
    );

    let held_at = f.state().camera();
    for _ in 0..10 {
        f.state().tick_viewports(TICK);
    }
    assert_eq!(
        f.state().camera(),
        held_at,
        "the camera stays under the hand"
    );

    release(&mut f, &mouse, BTN_MIDDLE);
    release(&mut f, &mouse, BTN_LEFT);
}

/// Momentum that auto-launches under a pan held still cannot tick, since the
/// hand holds the camera, so it is no animation: counted as one, it would keep
/// the output rendering every frame for as long as the button stays down. A
/// hand that moves on and lets go still flings.
#[test]
fn momentum_under_a_pan_held_still_is_no_animation() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    origin_view(&mut f);

    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, Point::from((600.0, 450.0)));
    press(&mut f, &mouse, BTN_LEFT);
    assert!(
        f.state()
            .seat
            .get_pointer()
            .unwrap()
            .with_grab(|_, g| g.is::<PanGrab>())
            .unwrap_or(false),
        "precondition: a press on empty canvas starts a PanGrab"
    );
    pointer_relative_motion_at(&mut f, &mouse, Point::from((40.0, 0.0)), 1_000);
    pointer_relative_motion_at(&mut f, &mouse, Point::from((40.0, 0.0)), 1_010);
    std::thread::sleep(PAST_MOMENTUM_DEADLINE);
    f.pump(1);
    assert_ne!(
        output_state(&output).momentum.velocity,
        Point::from((0.0, 0.0)),
        "precondition: momentum auto-launched under the still hand"
    );

    assert!(
        !f.state().output_has_active_animations(&output),
        "momentum the hand holds back is no animation"
    );

    // The auto-launch spent the tracked samples, so only motion after it flings.
    pointer_relative_motion_at(&mut f, &mouse, Point::from((40.0, 0.0)), 2_000);
    pointer_relative_motion_at(&mut f, &mouse, Point::from((40.0, 0.0)), 2_010);
    release(&mut f, &mouse, BTN_LEFT);
    let released_at = f.state().camera();
    assert!(comes_to_rest(&mut f, &output), "the fling comes to rest");
    assert_ne!(
        f.state().camera(),
        released_at,
        "after coasting the camera on"
    );
}

/// A new burst stops a coast but leaves its velocity behind, and nothing ticks
/// that velocity until the burst's own launch replaces it: no animation in
/// between. Asserted before the auto-launch, which only fires from a pump.
#[test]
fn a_coast_a_new_burst_stopped_is_no_animation_before_the_burst_launches() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));

    pan_burst(&mut f, &output, 0);
    f.state().launch_momentum_on(&output);
    assert!(coasting(&output), "precondition: the output coasts");

    pan_burst(&mut f, &output, 100);
    assert!(
        !coasting(&output),
        "precondition: the new burst stopped the coast"
    );
    assert_ne!(
        output_state(&output).momentum.velocity,
        Point::from((0.0, 0.0)),
        "precondition: and left its velocity behind"
    );
    assert!(
        f.state().momentum_deadline.is_some(),
        "precondition: the burst's auto-launch is still pending"
    );

    assert!(
        !f.state().output_has_active_animations(&output),
        "a velocity nothing ticks is no animation"
    );
}

/// A fullscreen window is parked at its output's camera; a drag that outlives
/// the entry must not slide it off. Motion after the park leaves both the
/// camera and the window exactly where the park put them, a release banks no
/// fling from the frozen portion of the drag, and a later exit restores the
/// camera the drag interrupted rather than the rounded park value.
#[test]
fn fullscreen_mid_pan_grab_freezes_the_camera_and_release_banks_no_fling() {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "fs", (800, 600));
    let window = window_by_app_id(&mut f, "fs").unwrap();
    // Non-integer, so the park (which rounds) is a different value than the
    // camera the exit must restore — an integer start would make the two
    // indistinguishable and the exit assertion below trivially true either way.
    f.state().with_output_state(|os| {
        os.camera = Point::from((120.3, 45.7));
        os.zoom = 1.0;
    });
    f.state()
        .map_window(StageWindow::Client(window.clone()), (3000, 3000), true);
    let pre_fullscreen_camera = f.state().camera();

    let device = FakeDevice::mouse();
    pointer_to(&mut f, &device, Point::from((200.0, 100.0)));
    press(&mut f, &device, BTN_LEFT);
    assert!(
        f.state()
            .seat
            .get_pointer()
            .unwrap()
            .with_grab(|_, g| g.is::<PanGrab>())
            .unwrap_or(false),
        "precondition: a press on empty canvas starts a PanGrab"
    );

    f.state().enter_fullscreen(&window, Some(output.clone()));
    let parked_camera = f.state().camera();
    assert_ne!(
        parked_camera, pre_fullscreen_camera,
        "precondition: the park rounded the camera to a different value"
    );
    assert_eq!(
        window_position(&mut f, &window),
        parked_camera.to_i32_round(),
        "precondition: the fullscreen park mapped the window at the camera origin"
    );

    // Pinned timestamps 10 ms apart: the fling assertion below only bites while
    // both motions stay inside the velocity window, and the shared clock cannot
    // promise that under parallel threads.
    pointer_relative_motion_at(&mut f, &device, Point::from((80.0, -40.0)), 1_000);
    pointer_relative_motion_at(&mut f, &device, Point::from((-30.0, 90.0)), 1_010);
    assert_eq!(
        f.state().camera(),
        parked_camera,
        "further drag motion after fullscreen lands must not move the locked camera"
    );
    assert_eq!(
        window_position(&mut f, &window),
        parked_camera.to_i32_round(),
        "and the window must stay exactly where the park put it"
    );

    release(&mut f, &device, BTN_LEFT);
    // `launch()` always flips `coasting` true and lets the next tick judge the
    // velocity — with the tracker never accumulated, that tick finds zero and
    // clears it right back.
    f.state().tick_all_animations();
    assert!(
        !coasting(&output),
        "the release must bank no momentum for a drag that only ran while frozen"
    );
    assert_eq!(
        f.state().camera(),
        parked_camera,
        "no fling appeared on release"
    );

    f.state().exit_fullscreen_on(&output);
    assert_eq!(
        f.state().camera(),
        pre_fullscreen_camera,
        "exiting restores the camera the drag was interrupted at, not the rounded park value"
    );
}

/// The compensating pointer warp only makes sense because the pan it offsets
/// moves the camera. Once fullscreen locks the camera, the warp must go
/// inert too, or the cursor slides opposite the drag while the camera sits
/// still.
#[test]
fn a_live_pan_grabs_pointer_does_not_drift_once_fullscreen_locks_the_camera() {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "fs", (800, 600));
    let window = window_by_app_id(&mut f, "fs").unwrap();
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(window.clone()), (3000, 3000), true);

    let device = FakeDevice::mouse();
    pointer_to(&mut f, &device, Point::from((500.0, 500.0)));
    press(&mut f, &device, BTN_LEFT);
    f.state().enter_fullscreen(&window, Some(output.clone()));

    let delta = Point::from((30.0, -15.0));
    let before1 = f.state().seat.get_pointer().unwrap().current_location();
    pointer_relative_motion(&mut f, &device, delta);
    let after1 = f.state().seat.get_pointer().unwrap().current_location();
    assert!(
        approx(after1 - before1, delta, 1e-6),
        "the cursor must track the hand exactly while the camera is locked"
    );

    let before2 = after1;
    pointer_relative_motion(&mut f, &device, delta);
    let after2 = f.state().seat.get_pointer().unwrap().current_location();
    assert!(
        approx(after2 - before2, delta, 1e-6),
        "a second motion must not compound an extra offset carried over from the first"
    );

    release(&mut f, &device, BTN_LEFT);
    f.state().exit_fullscreen_on(&output);
}

/// The multi-output regression guard: the fullscreen lock is
/// `is_output_fullscreen(output)` on the grab's own output, never global. A
/// second monitor must keep panning normally while the first is fullscreen —
/// a lock that read the active output (or any output) instead of the grab's
/// own would freeze every viewport, not just the fullscreen one.
#[test]
fn panning_output_b_still_works_while_output_a_is_fullscreen() {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1280, 720));

    let id = f.add_client();
    map_window(&mut f, id, "fs", (800, 600));
    let window = window_by_app_id(&mut f, "fs").unwrap();
    f.state().enter_fullscreen(&window, Some(out1.clone()));
    let out1_parked = { output_state(&out1).camera };

    // Route the next press to output B, far from anything on the shared canvas.
    {
        let mut os = output_state(&out2);
        os.camera = Point::from((50_000.0, 50_000.0));
        os.zoom = 1.0;
    }
    f.state().focused_output = Some(out2.clone());

    let device = FakeDevice::mouse();
    pointer_to(&mut f, &device, Point::from((50_100.0, 50_100.0)));
    press(&mut f, &device, BTN_LEFT);
    let grab_output = f
        .state()
        .seat
        .get_pointer()
        .unwrap()
        .with_grab(|_, g| g.downcast_ref::<PanGrab>().map(|p| p.pan.output.clone()))
        .flatten();
    assert_eq!(
        grab_output,
        Some(out2.clone()),
        "precondition: the press pinned the grab to output B"
    );

    let out2_before = { output_state(&out2).camera };
    pointer_relative_motion(&mut f, &device, Point::from((60.0, 40.0)));

    assert_ne!(
        { output_state(&out2).camera },
        out2_before,
        "output B's camera must still move — the fullscreen lock is per-output"
    );
    assert_eq!(
        { output_state(&out1).camera },
        out1_parked,
        "output A's parked camera must stay put; a global guard would be the real regression"
    );

    release(&mut f, &device, BTN_LEFT);
    f.state().exit_fullscreen_on(&out1);
}

/// Touch reaches the same inertness as the mouse grab: `apply_pan` funnels
/// through `drift_pan_on` exactly like `PanGrab` does, so a one-finger pan
/// already running when fullscreen lands goes inert too.
#[test]
fn a_touch_pan_in_flight_goes_inert_once_fullscreen_locks_the_camera() {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "fs", (800, 600));
    let window = window_by_app_id(&mut f, "fs").unwrap();
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(window.clone()), (3000, 3000), true);

    touch_down(&mut f, Point::from((500.0, 500.0)), 0);
    // Clears the dead zone; the recognizer only baselines here, no pan yet.
    touch_motion(&mut f, Point::from((500.0, 480.0)), 0);
    // A real pan, still pre-fullscreen — proves the rig actually drives the camera.
    touch_motion(&mut f, Point::from((500.0, 440.0)), 0);
    assert_ne!(
        f.state().camera(),
        Point::from((0.0, 0.0)),
        "precondition: the touch drag is really panning before fullscreen lands"
    );

    f.state().enter_fullscreen(&window, Some(output.clone()));
    let parked_camera = f.state().camera();

    touch_motion(&mut f, Point::from((500.0, 400.0)), 0);
    touch_motion(&mut f, Point::from((500.0, 350.0)), 0);
    assert_eq!(
        f.state().camera(),
        parked_camera,
        "touch motion after fullscreen lands must not move the locked camera"
    );
    assert_eq!(
        window_position(&mut f, &window),
        parked_camera.to_i32_round(),
        "the window must stay exactly where the park put it"
    );

    touch_up(&mut f, 0);
    f.state().exit_fullscreen_on(&output);
}

/// The pinch-zoom counterpart: `apply_zoom` has its own fullscreen guard (it
/// can't funnel through `drift_pan_on` like a pan does — a pinch also
/// re-anchors the camera), so a two-finger pinch already spreading when
/// fullscreen lands must leave both the camera and the zoom exactly where the
/// park put them.
#[test]
fn a_touch_pinch_in_flight_goes_inert_once_fullscreen_locks_the_zoom() {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "fs", (800, 600));
    let window = window_by_app_id(&mut f, "fs").unwrap();
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(window.clone()), (3000, 3000), true);

    // A pinch-IN (fingers converging): the default `max` is 1.0 (the canvas's
    // "actual pixels"), so a spreading pinch from zoom 1.0 clamps away to
    // nothing — only a contraction can show a real, observable zoom change here.
    touch_down(&mut f, Point::from((300.0, 500.0)), 0);
    touch_down(&mut f, Point::from((900.0, 500.0)), 1);
    // A real pinch, still pre-fullscreen — proves the rig actually drives the
    // zoom (same step shape as `two_finger_spread_on_canvas_zooms` in the
    // recognizer's own unit tests, mirrored to contract instead of spread).
    touch_motion(&mut f, Point::from((360.0, 500.0)), 0);
    touch_motion(&mut f, Point::from((840.0, 500.0)), 1);
    touch_motion(&mut f, Point::from((420.0, 500.0)), 0);
    touch_motion(&mut f, Point::from((780.0, 500.0)), 1);
    touch_motion(&mut f, Point::from((480.0, 500.0)), 0);
    touch_motion(&mut f, Point::from((720.0, 500.0)), 1);
    assert_ne!(
        f.state().zoom(),
        1.0,
        "precondition: the touch pinch is really zooming before fullscreen lands"
    );

    f.state().enter_fullscreen(&window, Some(output.clone()));
    let parked_camera = f.state().camera();
    let parked_zoom = f.state().zoom();

    touch_motion(&mut f, Point::from((540.0, 500.0)), 0);
    touch_motion(&mut f, Point::from((660.0, 500.0)), 1);
    touch_motion(&mut f, Point::from((570.0, 500.0)), 0);
    touch_motion(&mut f, Point::from((630.0, 500.0)), 1);
    assert_eq!(
        f.state().zoom(),
        parked_zoom,
        "pinch motion after fullscreen lands must not move the locked zoom"
    );
    assert_eq!(
        f.state().camera(),
        parked_camera,
        "nor the locked camera — apply_zoom re-anchors it on every engaged frame"
    );
    assert_eq!(
        window_position(&mut f, &window),
        parked_camera.to_i32_round(),
        "the window must stay exactly where the park put it"
    );

    touch_up(&mut f, 0);
    touch_up(&mut f, 1);
    f.state().exit_fullscreen_on(&output);
}

/// Edge-pan drives the camera directly, not through `camera_target`, so it
/// needs its own fullscreen check in `effective_edge_pan_velocity` — a
/// velocity the camera cannot act on must not walk the cursor either.
#[test]
fn edge_pan_goes_inert_on_a_fullscreen_output() {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "fs", (800, 600));
    let window = window_by_app_id(&mut f, "fs").unwrap();
    f.state().enter_fullscreen(&window, Some(output.clone()));

    {
        let mut os = output_state(&output);
        os.edge_pan_velocity = Some(Point::from((-400.0, 0.0)));
        os.edge_pan_screen_pos = Some(Point::from((0.0, 500.0)));
    }

    let camera_before = f.state().camera();
    let pointer_before = f.state().seat.get_pointer().unwrap().current_location();

    f.state().tick_viewports(TICK);

    assert_eq!(
        f.state().camera(),
        camera_before,
        "edge-pan must not move a fullscreen output's locked camera"
    );
    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        pointer_before,
        "with nothing to compensate for, the warp must not run either"
    );

    f.state().exit_fullscreen_on(&output);
}

/// Arming a zoom/camera flight on a fullscreen output must clear it, not
/// merely leave it stuck — `set_zoom_target(None)` is only reached once zoom
/// *arrives*, so an ignored target would spin the lerp for the whole
/// fullscreen session. The frame tick answers it by calling
/// `disarm_view_flight_on_fullscreen` once per output.
#[test]
fn arming_a_zoom_target_on_a_fullscreen_output_gets_cleared_not_ignored() {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "fs", (800, 600));
    let window = window_by_app_id(&mut f, "fs").unwrap();
    f.state().enter_fullscreen(&window, Some(output.clone()));

    // `zoom_to_anchored` arms targets without consulting fullscreen; only the
    // eventual camera/zoom write is guarded. Zooming out since the default `max` is 1.0.
    f.state().zoom_to_anchored(0.5);
    assert!(
        f.state().zoom_target().is_some(),
        "precondition: arming a target is not itself guarded"
    );

    f.state().disarm_view_flight_on_fullscreen(&output);
    assert!(
        f.state().zoom_target().is_none(),
        "the per-tick disarm cleared the target rather than leaving it stuck"
    );
    assert!(f.state().camera_target().is_none());
    assert_eq!(f.state().zoom(), 1.0, "zoom itself never left the park");

    f.state().zoom_to_anchored(0.5);
    f.state().tick_all_animations();
    assert!(
        f.state().zoom_target().is_none(),
        "udev's per-output tick disarms it the same way"
    );
    assert_eq!(f.state().zoom(), 1.0);

    f.state().exit_fullscreen_on(&output);
}

/// A fit parks its camera move on the window's frozen geometry animation until
/// the window tick releases it. That tick runs before the viewport step, so the
/// released move takes its first step in the same frame.
#[test]
fn a_fit_released_by_the_window_tick_moves_the_camera_in_that_same_tick() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(window.clone()), (1500, 800), false);
    tick_until_settled(&mut f);
    origin_view(&mut f);

    f.state().fit_window(&window);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    let (staged_camera, staged_zoom) = f
        .state()
        .with_output_state(|os| (os.camera, os.zoom))
        .unwrap();
    f.state().with_output_state(|os| {
        assert!(
            os.camera_target.is_none() && os.zoom_target.is_none(),
            "the fit's move is still parked on the window, not armed"
        );
    });

    f.state().last_animation_tick = Instant::now() - TICK;
    f.state().tick_all_animations();

    let (camera, zoom) = f
        .state()
        .with_output_state(|os| (os.camera, os.zoom))
        .unwrap();
    assert!(
        camera != staged_camera || zoom != staged_zoom,
        "the tick that released the fit's view also moved it"
    );
}

/// The frame tick runs every output's flight, but only the output under the
/// cursor carries the pointer along.
#[test]
fn a_camera_flight_on_an_inactive_output_advances_without_moving_the_pointer() {
    let mut f = Fixture::new();
    let a = f.add_output(1, (1920, 1080));
    let b = f.add_output(2, (1920, 1080));
    f.state().focused_output = Some(a.clone());
    assert_eq!(
        f.state().active_output(),
        Some(a.clone()),
        "precondition: the flight below is on the output the pointer is not on"
    );

    for (output, camera) in [(&a, (0.0, 0.0)), (&b, (5000.0, 0.0))] {
        let mut os = output_state(output);
        os.camera = Point::from(camera);
        os.zoom = 1.0;
        os.camera_target = None;
        os.zoom_target = None;
        os.zoom_animation_anchor = None;
        os.momentum.stop();
    }
    let target = Point::from((9000.0, 0.0));
    output_state(&b).camera_target = Some(target);

    let camera_a = { output_state(&a).camera };
    let camera_b = { output_state(&b).camera };
    let pointer = f.state().seat.get_pointer().unwrap().current_location();

    f.state().last_animation_tick = Instant::now() - TICK;
    f.state().tick_all_animations();

    let moved = { output_state(&b).camera }.x - camera_b.x;
    assert!(
        moved >= 1.0,
        "the inactive output's camera flew toward its target, moved {moved}"
    );
    assert_eq!(
        { output_state(&a).camera },
        camera_a,
        "the active output, which was never aimed anywhere, stayed put"
    );
    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        pointer,
        "only the active output's steps warp the pointer"
    );
}

/// Camera x travelled over one `TICK` of edge pan after the bare cursor (no grab)
/// moves to `(x, 500)`, with a 200 px cursor zone.
fn cursor_edge_pan_tick_at(x: f64) -> f64 {
    let mut f = Fixture::with_config(config(
        r#"
        [navigation.edge_pan]
        cursor_pan = true
        cursor_zone = 200.0
    "#,
    ));
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);
    motion(&mut f, Point::from((x, 500.0)));
    f.state().refresh_cursor_edge_pan();
    let before = f.state().camera().x;
    f.state().tick_viewports(TICK);
    f.state().camera().x - before
}

#[test]
fn bare_cursor_edge_pan_is_slower_just_inside_the_zone_than_at_the_edge() {
    let shallow = cursor_edge_pan_tick_at(190.0).abs();
    let at_edge = cursor_edge_pan_tick_at(0.0).abs();
    assert!(shallow > 0.0, "precondition: the cursor zone pans");
    assert!(shallow < at_edge, "{shallow} should be below {at_edge}");
    // Depth 0.05 of the zone at the default min 4 / max 10: 0.05 * (4 + 6 * 0.05^2).
    assert!(
        (shallow - 0.20075 * PX_PER_UNIT_PER_TICK).abs() < 1e-9,
        "shallow tick moved {shallow}"
    );
}

/// Camera travel over one `TICK` of edge pan after the bare cursor (no grab) moves
/// to `pos` on a 1920x1080 output under a 100 px top panel, with a 200 px
/// cursor zone.
fn cursor_edge_pan_tick_below_a_panel(pos: (f64, f64)) -> Point<f64, Logical> {
    let mut f = Fixture::with_config(config(
        r#"
        [navigation.edge_pan]
        cursor_pan = true
        cursor_zone = 200.0
    "#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_top_panel(&mut f, id, 100);
    origin_view(&mut f);
    motion(&mut f, Point::from(pos));
    f.state().refresh_cursor_edge_pan();
    let before = f.state().camera();
    f.state().tick_viewports(TICK);
    let after = f.state().camera();
    Point::from((after.x - before.x, after.y - before.y))
}

/// The cursor cannot push against a panel, so the whole band below it pans at
/// `speed_max` (10 units, 1800 px/s) wherever the cursor rests in it.
#[test]
fn bare_cursor_below_a_top_panel_pans_at_speed_max_across_the_band() {
    for y in [100.0, 101.0, 200.0, 299.0] {
        let moved = cursor_edge_pan_tick_below_a_panel((960.0, y));
        assert!(
            approx(
                moved,
                Point::from((0.0, -10.0 * PX_PER_UNIT_PER_TICK)),
                1e-9
            ),
            "at y {y} the camera moved {moved:?}"
        );
    }
    for (y, place) in [(50.0, "over the panel"), (300.5, "past the band")] {
        let moved = cursor_edge_pan_tick_below_a_panel((960.0, y));
        assert_eq!(
            moved,
            Point::from((0.0, 0.0)),
            "{place} the camera moved {moved:?}"
        );
    }
}

#[test]
fn bare_cursor_below_a_top_panel_still_ramps_at_the_bare_bottom_edge() {
    let shallow = cursor_edge_pan_tick_below_a_panel((960.0, 1079.0 - 190.0));
    let at_edge = cursor_edge_pan_tick_below_a_panel((960.0, 1079.0));
    assert!(
        approx(
            shallow,
            Point::from((0.0, 0.20075 * PX_PER_UNIT_PER_TICK)),
            1e-9
        ),
        "shallow tick moved {shallow:?}"
    );
    assert!(
        approx(
            at_edge,
            Point::from((0.0, 10.0 * PX_PER_UNIT_PER_TICK)),
            1e-9
        ),
        "edge tick moved {at_edge:?}"
    );
}

/// At scale 1.75 a 1920 px mode is 1097.14 logical px wide: the layer map
/// rounds that to 1097 where the output's own size rounds up to 1098, and the
/// bare right edge must not read as a bar from the difference.
#[test]
fn bare_cursor_at_a_fractional_scale_ramps_at_the_bare_right_edge() {
    let mut f = Fixture::with_config(config(
        r#"
        [navigation.edge_pan]
        cursor_pan = true
        cursor_zone = 200.0
    "#,
    ));
    f.add_output_scaled(1, (1920, 1080), 1.75);
    origin_view(&mut f);
    // 190 px short of the last pixel, x = 1096.
    motion(&mut f, Point::from((906.0, 300.0)));
    f.state().refresh_cursor_edge_pan();
    let before = f.state().camera().x;
    f.state().tick_viewports(TICK);
    let moved = f.state().camera().x - before;
    assert!(
        (moved - 0.20075 * PX_PER_UNIT_PER_TICK).abs() < 1e-9,
        "shallow tick moved {moved}"
    );
}

/// A window drag held at x = 50 in the default 100 px zone pans at the drag's
/// ramp: halfway in, 0.375 * 4 + 0.125 * 10 = 2.75 units (180 px/s each), leftwards.
#[test]
fn window_drag_edge_pan_moves_the_camera_by_the_ramp_value_in_speed_units() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(window), (400, 300), true);
    assert!(
        f.state()
            .try_start_gesture_move(Point::from((600.0, 450.0)), false)
    );
    motion(&mut f, Point::from((50.0, 500.0)));

    let before = f.state().camera();
    f.state().tick_viewports(TICK);
    let after = f.state().camera();
    end_grab(&mut f);

    assert!(
        approx(
            Point::from((after.x - before.x, after.y - before.y)),
            Point::from((-2.75 * PX_PER_UNIT_PER_TICK, 0.0)),
            1e-9
        ),
        "camera moved by ({}, {})",
        after.x - before.x,
        after.y - before.y
    );
}

/// A fixture with a window drag held at x = 50 on a 1920x1080 output, inside
/// the default edge zone, so the camera pans left every tick.
fn window_drag_held_in_the_left_edge_zone() -> Fixture {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(window), (400, 300), true);
    assert!(
        f.state()
            .try_start_gesture_move(Point::from((600.0, 450.0)), false)
    );
    motion(&mut f, Point::from((50.0, 500.0)));
    f
}

/// A fixture with a touch window-move whose finger rests at x = 50, inside the
/// default edge zone.
fn touch_drag_held_in_the_left_edge_zone() -> Fixture {
    let mut f = Fixture::new();
    let out = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(window), (400, 300), true);

    let slot = smithay::backend::input::TouchSlot::from(Some(0));
    let at = Point::from((600.0, 450.0));
    let start = smithay::input::touch::GrabStartData {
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
    touch.motion(
        f.state(),
        None,
        &smithay::input::touch::MotionEvent {
            slot,
            location: Point::from((50.0, 500.0)),
            time: InputTime::from_millis(0),
        },
    );
    f
}

/// Camera x travelled by `ticks`, each of the given length, from `f`'s present
/// camera.
fn camera_x_travel(f: &mut Fixture, ticks: &[Duration]) -> f64 {
    let before = f.state().camera().x;
    for &dt in ticks {
        f.state().tick_viewports(dt);
    }
    f.state().camera().x - before
}

/// The same 16 ms of real time as one tick or four: the pan follows elapsed
/// time, not how many ticks it was delivered in.
#[test]
fn window_drag_edge_pan_travels_the_same_over_split_ticks() {
    let mut whole = window_drag_held_in_the_left_edge_zone();
    let mut split = window_drag_held_in_the_left_edge_zone();
    let one = camera_x_travel(&mut whole, &[Duration::from_millis(16)]);
    let four = camera_x_travel(&mut split, &[Duration::from_millis(4); 4]);
    assert!(one < 0.0, "precondition: the drag pans left");
    assert!(
        (one - four).abs() < 1e-9,
        "one tick {one}, four ticks {four}"
    );
}

#[test]
fn bare_cursor_edge_pan_travels_the_same_over_split_ticks() {
    let travel = |ticks: &[Duration]| {
        let mut f = Fixture::with_config(config(
            r#"
            [navigation.edge_pan]
            cursor_pan = true
            cursor_zone = 200.0
        "#,
        ));
        f.add_output(1, (1920, 1080));
        origin_view(&mut f);
        motion(&mut f, Point::from((50.0, 500.0)));
        f.state().refresh_cursor_edge_pan();
        camera_x_travel(&mut f, ticks)
    };
    let one = travel(&[Duration::from_millis(16)]);
    let four = travel(&[Duration::from_millis(4); 4]);
    assert!(one < 0.0, "precondition: the cursor pans left");
    assert!(
        (one - four).abs() < 1e-9,
        "one tick {one}, four ticks {four}"
    );
}

#[test]
fn touch_drag_edge_pan_travels_the_same_over_split_ticks() {
    let mut whole = touch_drag_held_in_the_left_edge_zone();
    let mut split = touch_drag_held_in_the_left_edge_zone();
    let one = camera_x_travel(&mut whole, &[Duration::from_millis(16)]);
    let four = camera_x_travel(&mut split, &[Duration::from_millis(4); 4]);
    assert!(one < 0.0, "precondition: the touch drag pans left");
    assert!(
        (one - four).abs() < 1e-9,
        "one tick {one}, four ticks {four}"
    );
}

/// One second of ticks moves the camera as far at 60 Hz as at 144 Hz. The
/// tolerance covers `Duration`'s nanosecond rounding of 1/60 s and 1/144 s
/// (about 6e-8 of a second over 60 and 144 ticks).
#[test]
fn edge_pan_travels_the_same_in_a_second_at_60_and_144_ticks_per_second() {
    let mut at_60 = window_drag_held_in_the_left_edge_zone();
    let mut at_144 = window_drag_held_in_the_left_edge_zone();
    let slow = camera_x_travel(&mut at_60, &[Duration::from_secs_f64(1.0 / 60.0); 60]);
    let fast = camera_x_travel(&mut at_144, &[Duration::from_secs_f64(1.0 / 144.0); 144]);
    assert!(slow < 0.0, "precondition: the drag pans left");
    assert!(
        (slow - fast).abs() < slow.abs() * 1e-6,
        "60 Hz travelled {slow}, 144 Hz travelled {fast}"
    );
}

#[test]
fn a_zero_length_tick_does_not_edge_pan() {
    let mut f = window_drag_held_in_the_left_edge_zone();
    assert_eq!(camera_x_travel(&mut f, &[Duration::ZERO]), 0.0);
}

#[test]
fn window_drag_pointer_keeps_its_screen_position_across_uneven_ticks() {
    let mut f = window_drag_held_in_the_left_edge_zone();
    let screen_pos = |f: &mut Fixture| {
        let location = f.state().seat.get_pointer().unwrap().current_location();
        let camera = f.state().camera();
        let zoom = f.state().zoom();
        Point::<f64, Logical>::from((
            (location.x - camera.x) * zoom,
            (location.y - camera.y) * zoom,
        ))
    };
    let before = screen_pos(&mut f);
    for ms in [3, 16, 7, 33] {
        f.state().tick_viewports(Duration::from_millis(ms));
        let now = screen_pos(&mut f);
        assert!(
            approx(now, before, 1e-6),
            "after a {ms} ms tick the pointer sits at {now:?}, not {before:?}"
        );
    }
}

const CURSOR_PAN_ON: &str = "[navigation.edge_pan]\ncursor_pan = true\ncursor_zone = 200.0\n";
const CURSOR_PAN_OFF: &str = "[navigation.edge_pan]\ncursor_pan = false\ncursor_zone = 200.0\n";

/// A fixture from `toml` with the bare cursor resting at x = 50, inside the
/// 200 px zone, and the pan re-armed from where it rests.
fn bare_cursor_resting_at_the_left_edge(toml: &str) -> Fixture {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);
    motion(&mut f, Point::from((50.0, 500.0)));
    f.state().refresh_cursor_edge_pan();
    f
}

/// Reloads `toml`, then drops the mode-change bookkeeping a reload leaves
/// behind (no client is connected to receive it).
fn reload(f: &mut Fixture, toml: &str) {
    f.state().reload_config_from_contents(toml);
    f.state().pending_mode_changes.clear();
}

/// Camera x travel over one production frame tick, so the per-frame cursor pan
/// re-arm is part of what is under test.
fn refreshed_tick_travel(f: &mut Fixture) -> f64 {
    let before = f.state().camera().x;
    f.state().last_animation_tick = Instant::now() - TICK;
    f.state().tick_all_animations();
    f.state().camera().x - before
}

#[test]
fn a_reload_turning_cursor_pan_on_pans_a_resting_cursor() {
    let mut f = bare_cursor_resting_at_the_left_edge(CURSOR_PAN_OFF);
    reload(&mut f, CURSOR_PAN_ON);
    assert!(refreshed_tick_travel(&mut f) < 0.0);
}

#[test]
fn a_reload_turning_cursor_pan_off_stops_an_armed_cursor_pan() {
    let mut f = bare_cursor_resting_at_the_left_edge(CURSOR_PAN_ON);
    reload(&mut f, CURSOR_PAN_OFF);
    assert_eq!(refreshed_tick_travel(&mut f), 0.0, "armed pan stopped");
    assert_eq!(refreshed_tick_travel(&mut f), 0.0, "and stays off");
}

#[test]
fn a_reload_of_another_key_keeps_a_cursor_pan_toggled_off() {
    let mut f = bare_cursor_resting_at_the_left_edge(CURSOR_PAN_ON);
    f.state().execute_action(&Action::ToggleCursorPan);
    reload(
        &mut f,
        "[navigation.edge_pan]\ncursor_pan = true\ncursor_zone = 150.0\n",
    );
    assert_eq!(refreshed_tick_travel(&mut f), 0.0);
}

#[test]
fn a_reload_of_another_key_keeps_a_cursor_pan_toggled_on() {
    let mut f = bare_cursor_resting_at_the_left_edge(CURSOR_PAN_OFF);
    f.state().execute_action(&Action::ToggleCursorPan);
    reload(
        &mut f,
        "[navigation.edge_pan]\ncursor_pan = false\ncursor_zone = 150.0\n",
    );
    assert!(refreshed_tick_travel(&mut f) < 0.0);
}

#[test]
fn a_broken_reload_leaves_the_cursor_pan_switch_alone() {
    let mut f = bare_cursor_resting_at_the_left_edge(CURSOR_PAN_ON);
    f.state().execute_action(&Action::ToggleCursorPan);
    reload(&mut f, "not [valid toml");
    assert_eq!(refreshed_tick_travel(&mut f), 0.0);
}

#[test]
fn toggle_cursor_pan_on_pans_a_resting_cursor() {
    let mut f = bare_cursor_resting_at_the_left_edge(CURSOR_PAN_OFF);
    f.state().execute_action(&Action::ToggleCursorPan);
    assert!(refreshed_tick_travel(&mut f) < 0.0);
}

#[test]
fn toggle_cursor_pan_off_stops_an_armed_cursor_pan() {
    let mut f = bare_cursor_resting_at_the_left_edge(CURSOR_PAN_ON);
    f.state().execute_action(&Action::ToggleCursorPan);
    assert_eq!(refreshed_tick_travel(&mut f), 0.0);
}

/// The drag's own pan is armed by the grab, not by the cursor switch, so the
/// switch going off mid-drag must not cut it.
#[test]
fn toggle_cursor_pan_off_leaves_a_window_drags_pan_running() {
    let mut f = window_drag_held_in_the_left_edge_zone();
    f.state().execute_action(&Action::ToggleCursorPan);
    f.state().execute_action(&Action::ToggleCursorPan);
    assert!(camera_x_travel(&mut f, &[TICK]) < 0.0);
}

#[test]
fn a_reload_turning_cursor_pan_off_leaves_a_window_drags_pan_running() {
    let mut f = window_drag_held_in_the_left_edge_zone();
    reload(&mut f, CURSOR_PAN_ON);
    reload(&mut f, CURSOR_PAN_OFF);
    assert!(camera_x_travel(&mut f, &[TICK]) < 0.0);
}

/// Camera x travel over one frame of the shared tick at a fixed `TICK`, the
/// cursor pan re-armed first from where the cursor rests.
fn resting_cursor_frame(f: &mut Fixture) -> f64 {
    let before = f.state().camera().x;
    f.state().refresh_cursor_edge_pan();
    f.state().tick_viewports(TICK);
    f.state().camera().x - before
}

/// A pan key's flight under a bare cursor resting in the edge zone: the two
/// add up. A target the edge-pan left behind would pull each step back, and
/// the view would stall a few px past it.
#[test]
fn a_pan_key_flight_under_a_resting_cursor_pans_on_and_lands_shifted() {
    const FRAMES: usize = 60;
    let mut alone = bare_cursor_resting_at_the_left_edge(CURSOR_PAN_ON);
    let edge_pan: f64 = (0..FRAMES).map(|_| resting_cursor_frame(&mut alone)).sum();

    let mut f = bare_cursor_resting_at_the_left_edge(CURSOR_PAN_ON);
    f.state()
        .execute_action(&Action::PanViewport(Direction::Left));
    let target = f
        .state()
        .camera_target()
        .expect("precondition: the pan key flies");
    assert!(
        zoom_anchor(&mut f).is_none(),
        "precondition: a flight with a target and no anchor"
    );

    for frame in 0..FRAMES {
        let travel = resting_cursor_frame(&mut f);
        assert!(
            travel <= -1.0,
            "frame {frame}: the camera moves a whole px: {travel}"
        );
    }
    pointer_to_screen(&mut f, &FakeDevice::mouse(), Point::from((960.0, 500.0)));
    assert!(
        { output_state(&f.state().active_output().unwrap()).edge_pan_velocity }.is_none(),
        "precondition: the cursor left the zone"
    );
    settle(&mut f);

    assert!(
        approx(
            f.state().camera(),
            target + Point::from((edge_pan, 0.0)),
            1e-6
        ),
        "the flight lands shifted by the edge-pan: {:?}, wanted {:?} moved by {edge_pan}",
        f.state().camera(),
        target
    );
}

fn bare_cursor_at_the_edge_with_a_button_held() -> Fixture {
    let mut f = bare_cursor_resting_at_the_left_edge(CURSOR_PAN_ON);
    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    assert!(
        f.state().seat.get_pointer().unwrap().is_grabbed(),
        "the held button installed a click grab"
    );
    f
}

#[test]
fn toggle_cursor_pan_off_under_a_held_button_stops_the_pan_after_release() {
    let mut f = bare_cursor_at_the_edge_with_a_button_held();
    f.state().execute_action(&Action::ToggleCursorPan);
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    assert_eq!(refreshed_tick_travel(&mut f), 0.0);
}

#[test]
fn a_reload_turning_cursor_pan_off_under_a_held_button_stops_the_pan_after_release() {
    let mut f = bare_cursor_at_the_edge_with_a_button_held();
    reload(&mut f, CURSOR_PAN_OFF);
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    assert_eq!(refreshed_tick_travel(&mut f), 0.0);
}

const TAP_TOGGLES_CURSOR_PAN: &str = "[touch.anywhere]\n\"1-finger-tap\" = \"toggle-cursor-pan\"\n";

/// A one-finger tap in mid-screen, far from the cursor resting in the zone.
fn tap_away_from_the_cursor(f: &mut Fixture) {
    touch_down(f, Point::from((1000.0, 500.0)), 0);
    touch_up(f, 0);
}

/// The binding runs inside the touch grab's callback, which holds the touch
/// handle's lock. A setter that refreshed the pan there would re-take it and
/// hang this test rather than fail it. The pan is proven by the camera, not the
/// switch: the tap leaves the bare cursor where it rested.
#[test]
fn a_touch_tap_bound_to_toggle_cursor_pan_turns_it_on() {
    let mut f =
        bare_cursor_resting_at_the_left_edge(&format!("{CURSOR_PAN_OFF}{TAP_TOGGLES_CURSOR_PAN}"));
    tap_away_from_the_cursor(&mut f);
    assert!(refreshed_tick_travel(&mut f) < 0.0);
}

#[test]
fn a_touch_tap_bound_to_toggle_cursor_pan_stops_an_armed_cursor_pan() {
    let mut f =
        bare_cursor_resting_at_the_left_edge(&format!("{CURSOR_PAN_ON}{TAP_TOGGLES_CURSOR_PAN}"));
    tap_away_from_the_cursor(&mut f);
    assert_eq!(refreshed_tick_travel(&mut f), 0.0);
}

/// Control for the stop-on-tap test: the same tap without the binding leaves the
/// pan running, so the toggle is what stopped it.
#[test]
fn an_unbound_touch_tap_leaves_an_armed_cursor_pan_running() {
    let mut f = bare_cursor_resting_at_the_left_edge(CURSOR_PAN_ON);
    tap_away_from_the_cursor(&mut f);
    assert!(refreshed_tick_travel(&mut f) < 0.0);
}

/// Camera x travel over one frame, through the frame's own entry, which
/// refreshes the cursor pan before it ticks the viewports.
fn frame_x_travel(f: &mut Fixture) -> f64 {
    let before = f.state().camera().x;
    f.state().last_animation_tick = Instant::now() - TICK;
    f.state().tick_all_animations();
    f.state().camera().x - before
}

/// A press stops the pan the resting cursor armed for as long as its grab is
/// held, rather than sliding the canvas on under it; the release hands the
/// pan back.
#[test]
fn a_held_click_stops_a_bare_cursor_pan_until_release() {
    let mut f = bare_cursor_resting_at_the_left_edge(CURSOR_PAN_ON);
    assert!(
        frame_x_travel(&mut f) < 0.0,
        "precondition: the resting cursor pans"
    );

    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    let pointer = f.state().seat.get_pointer().unwrap();
    assert_eq!(
        pointer.with_grab(|_, grab| grab.is::<MoveGrab>()),
        Some(false),
        "test setup bug: the press must hold a grab that is not a window move"
    );
    for frame in 0..3 {
        assert_eq!(
            frame_x_travel(&mut f),
            0.0,
            "frame {frame} under the held click moved the camera"
        );
    }

    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    assert!(
        frame_x_travel(&mut f) < 0.0,
        "the pan resumes once the button is up"
    );
}

/// A window move owns the pan it arms, with the cursor switch off or on.
#[test]
fn a_pointer_window_move_in_the_zone_keeps_edge_panning_through_the_refresh() {
    for cursor_pan in [false, true] {
        let mut f = window_drag_held_in_the_left_edge_zone();
        if cursor_pan {
            reload(&mut f, CURSOR_PAN_ON);
        }
        for frame in 0..3 {
            assert!(
                frame_x_travel(&mut f) < 0.0,
                "cursor_pan {cursor_pan}: frame {frame} of the move left the camera still"
            );
        }
        end_grab(&mut f);
    }
}

/// A pinned window ignores the camera, so its move owns no pan: the pan the
/// resting cursor armed stops under it as under any other grab.
#[test]
fn a_pinned_window_move_in_the_zone_stops_a_bare_cursor_pan() {
    const KEY_LEFTALT: u32 = 56;
    let mut f = Fixture::with_config(config(CURSOR_PAN_ON));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let window = window_by_app_id(&mut f, "pin").unwrap();
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(window.clone()), (0, 300), true);
    f.state().pin_window(&window).unwrap();
    motion(&mut f, Point::from((50.0, 450.0)));
    assert!(
        frame_x_travel(&mut f) < 0.0,
        "precondition: the resting cursor pans"
    );

    // The default `alt+left` moves the window under the cursor.
    key_press(&mut f, KEY_LEFTALT);
    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    let pointer = f.state().seat.get_pointer().unwrap();
    assert_eq!(
        pointer.with_grab(|_, grab| grab
            .downcast_ref::<MoveGrab>()
            .is_some_and(|m| !m.edge_pans())),
        Some(true),
        "test setup bug: the press must move the pinned window"
    );
    for frame in 0..3 {
        assert_eq!(
            frame_x_travel(&mut f),
            0.0,
            "frame {frame} of the pinned move moved the camera"
        );
    }

    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    key_release(&mut f, KEY_LEFTALT);
}

#[test]
fn a_touch_window_move_in_the_zone_keeps_edge_panning_through_the_refresh() {
    let mut f = touch_drag_held_in_the_left_edge_zone();
    for frame in 0..3 {
        assert!(
            frame_x_travel(&mut f) < 0.0,
            "frame {frame} of the touch move left the camera still"
        );
    }
}
