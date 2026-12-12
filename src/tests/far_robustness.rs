//! A camera so far out that the canvas grid is coarser than a pixel. What the
//! view does there is coarse but sane: every flight and zoom lands, a cascade
//! stops, a reveal does not pan forever, a slow stroke still moves the cursor,
//! and the cursor keeps its screen spot as the camera moves under it.
//!
//! Between 2^56 and 2^57 the grid is 16 canvas px, past 2^57 it is 32, and at
//! 1e24 it is 2^27. Several scenarios sit just past -2^57, where the camera's
//! grid is twice the cursor's a viewport to its right.

use smithay::output::Output;
use smithay::utils::{Logical, Point};

use driftwm::canvas::{CanvasLoc, CanvasPos, ScreenPos, canvas_to_screen, screen_to_canvas};
use driftwm::config::{Action, BTN_LEFT, Direction};

use crate::grabs::PanGrab;
use crate::state::{NavZoom, RevealPan, StageWindow, ZoomAnimationAnchor, output_state};

use super::input_backend::{
    FakeDevice, key_press, key_release, pointer_relative_motion, pointer_to, press, release,
    trackpad_scroll_axes_at, trackpad_scroll_lift_at, wheel_notch_down,
};
use super::{
    Fixture, MAX_TICKS, TICK, config, end_grab, map_window, motion, park_view, settle,
    window_by_app_id,
};

/// evdev code for Super, the default `mod_key`.
const KEY_LEFTMETA: u32 = 125;

/// Just past -2^57 on x, where the camera's grid is 32 and the cursor's, a
/// viewport to the right, is 16.
fn past_binade() -> Point<f64, Logical> {
    Point::from((-(2f64.powi(57) + 512.0), 0.0))
}

/// A 1920x1080 output with its camera parked at `camera`, zoom 1.
fn far_view(camera: Point<f64, Logical>) -> (Fixture, Output) {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_view(&mut f, camera, 1.0);
    f.state().update_output_from_camera();
    (f, output)
}

/// Tick until the camera flight lands; false if it is still flying after
/// `MAX_TICKS`.
fn flight_lands(f: &mut Fixture) -> bool {
    for _ in 0..MAX_TICKS {
        if f.state().camera_target().is_none() {
            return true;
        }
        f.state().tick_viewports(TICK);
    }
    false
}

/// Tick until the zoom flight lands; false if it is still flying after
/// `MAX_TICKS`.
fn zoom_lands(f: &mut Fixture) -> bool {
    for _ in 0..MAX_TICKS {
        if f.state().zoom_target().is_none() {
            return true;
        }
        f.state().tick_viewports(TICK);
    }
    false
}

fn cursor(f: &mut Fixture) -> Point<f64, Logical> {
    f.state().seat.get_pointer().unwrap().current_location()
}

/// Where on screen the cursor sits.
fn cursor_screen(f: &mut Fixture) -> Point<f64, Logical> {
    let at = cursor(f);
    let (camera, zoom) = (f.state().camera(), f.state().zoom());
    canvas_to_screen(CanvasPos(at), camera, zoom).0
}

/// Each lerp step comes out shorter than the grid well before the target, and
/// rounds back onto the camera. The flight lands rather than stalling there.
#[test]
fn a_pan_far_out_lands_on_its_target() {
    let (mut f, _) = far_view(Point::from((1e17, 1e17)));
    f.state()
        .execute_action(&Action::PanViewport(Direction::Right));
    let target = f
        .state()
        .camera_target()
        .expect("precondition: the pan armed a flight");
    assert!(flight_lands(&mut f), "the flight lands");
    assert_eq!(f.state().camera(), target);
}

#[test]
fn a_flight_where_the_grid_is_wider_than_a_viewport_lands_on_its_target() {
    let camera = Point::from((1e24, -1e24));
    let (mut f, _) = far_view(camera);
    let target = camera + Point::from((1e9, 1e9));
    f.state()
        .with_output_state(|os| os.camera_target = Some(target));
    assert!(flight_lands(&mut f), "the flight lands");
    assert_eq!(f.state().camera(), target);
}

#[test]
fn a_wheel_zoom_far_out_lands() {
    let camera = Point::from((1e17, -1e17));
    let (mut f, _) = far_view(camera);
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, camera + Point::from((600.37, 450.71)));
    wheel_notch_down(&mut f, &mouse);
    let target = f
        .state()
        .zoom_target()
        .expect("precondition: the notch armed a zoom");

    assert!(zoom_lands(&mut f), "the zoom lands");
    assert_eq!(f.state().zoom(), target);
    assert!(
        f.state()
            .with_output_state(|os| os.zoom_animation_anchor)
            .flatten()
            .is_none(),
        "and its anchor is spent"
    );
}

/// A navigation that resets the zoom flies the camera by an anchor it
/// rebuilds every tick. Far out that round trip can undo the last grid step
/// for good; the flight lands all the same.
#[test]
fn a_navigation_far_out_that_resets_the_zoom_lands() {
    let camera = Point::from((1e17, 1e17));
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    map_window(&mut f, id, "w", (400, 300));
    let window = window_by_app_id(&mut f, "w").unwrap();
    park_view(&mut f, camera, 0.7);
    f.state().update_output_from_camera();
    f.state().map_window(
        window.clone(),
        CanvasLoc::rounded(camera + Point::from((5000.0, 3000.0))),
        false,
    );

    f.state().navigate_to_window(&window, NavZoom::Reset);
    assert!(
        f.state()
            .with_output_state(|os| os.zoom_animation_anchor)
            .flatten()
            .is_some(),
        "precondition: the navigation flies by an anchor"
    );
    assert!(zoom_lands(&mut f), "the flight lands");
    assert_eq!(f.state().zoom(), 1.0);
    assert_eq!(f.state().camera_target(), None);
}

/// The zoom tick's warp arrives at a held pan grab as a motion, and far out it
/// carries the rounding of the cursor's canvas position. A cursor that kept
/// its screen spot is still no drag.
#[test]
fn a_wheel_zoom_under_a_held_still_pan_grab_far_out_lands() {
    let camera = Point::from((1e12 + 0.123, -1e12 - 0.456));
    let (mut f, _) = far_view(camera);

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
    assert!(zoom_lands(&mut f), "the zoom lands");
    assert_eq!(
        f.state().zoom(),
        target,
        "the zoom lands where the notch aimed it"
    );

    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTMETA);
}

/// A window opening onto one already there steps off it diagonally, but a
/// step far finer than the grid leaves it where it was. It opens there.
#[test]
fn a_window_opened_onto_another_where_the_grid_is_coarse_opens_on_top_of_it() {
    let mut f = Fixture::with_config(config("window_placement = \"center\"\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let camera = Point::from((1e24, 1e24));
    let id = f.add_client();

    park_view(&mut f, camera, 1.0);
    map_window(&mut f, id, "first", (400, 300));
    park_view(&mut f, camera, 1.0);
    map_window(&mut f, id, "second", (400, 300));

    let first = window_by_app_id(&mut f, "first").unwrap();
    let second = window_by_app_id(&mut f, "second").unwrap();
    let first_at = f.state().stage.position_of(&first).unwrap();
    assert_eq!(f.state().stage.position_of(&second), Some(first_at));
}

/// A reveal lands the camera on the grid, a few px off where the window would
/// sit flush: here the right edge, 1920 / 0.65 = 184.6 grid steps out, rounds
/// to 185 and leaves the frame 4 px past it. That still reads as showing it,
/// so a second reveal leaves the view put instead of nudging it again.
#[test]
fn a_window_revealed_far_out_reads_as_shown() {
    let camera = Point::from((1e17, 1e17));
    let zoom = 0.65;
    // No gap, so the reveal lands the frame flush on the edge.
    let mut f = Fixture::with_config(config("[snap]\nouter_gap = 0.0\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    map_window(&mut f, id, "w", (400, 300));
    let window = window_by_app_id(&mut f, "w").unwrap();
    park_view(&mut f, camera, zoom);
    f.state().update_output_from_camera();
    // Hanging off the right edge.
    f.state().map_window(
        window.clone(),
        CanvasLoc::rounded(camera + Point::from((2800.0, 300.0))),
        false,
    );
    let element = StageWindow::Client(window);

    f.state().reveal_element(&element, RevealPan::Minimal);
    settle(&mut f);
    let landed = f.state().camera();
    assert_ne!(landed, camera, "precondition: the reveal panned");
    assert!(
        f.state().window_fully_in_view_at(&element, landed, zoom),
        "the window it revealed reads as in view"
    );

    f.state().reveal_element(&element, RevealPan::Minimal);
    assert_eq!(f.state().camera_target(), None);
    assert_eq!(f.state().zoom_target(), None);
    settle(&mut f);
    assert_eq!(f.state().camera(), landed, "a second reveal leaves it put");
}

/// Each 0.3 px motion lands the cursor back on the grid point it left; the
/// part the grid swallowed carries into the next one, so a slow stroke still
/// travels as far as it went, a grid step at a time.
#[test]
fn a_slow_stroke_where_the_grid_is_coarse_still_moves_the_cursor() {
    let camera = Point::from((1e17, 0.0));
    let (mut f, _) = far_view(camera);
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, camera + Point::from((600.0, 450.0)));
    let start = cursor_screen(&mut f);

    for _ in 0..100 {
        pointer_relative_motion(&mut f, &mouse, Point::from((0.3, 0.0)));
    }

    let travelled = cursor_screen(&mut f) - start;
    assert!(
        (travelled.x - 30.0).abs() <= 8.0,
        "the stroke travels 30 px, to the nearest 16 px grid point: {travelled:?}"
    );
    assert_eq!(travelled.y, 0.0);
}

/// Near the origin nothing is carried: every motion lands exactly where the
/// plain screen round trip puts it.
#[test]
fn relative_motion_near_the_origin_lands_bit_for_bit_on_the_screen_round_trip() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    park_view(&mut f, Point::from((12345.678, -9876.543)), 0.73);
    f.state().update_output_from_camera();
    let mouse = FakeDevice::mouse();
    pointer_to(
        &mut f,
        &mouse,
        Point::from((12345.678 + 811.3, -9876.543 + 402.9)),
    );

    let deltas = [
        (0.3, -0.7),
        (1.25, 0.4),
        (-2.6, 3.3),
        (0.01, 0.02),
        (7.77, -5.13),
    ];
    for _ in 0..10 {
        for d in deltas {
            let (camera, zoom, layout) = {
                let os = output_state(&output);
                (os.camera, os.zoom, os.layout_position)
            };
            let old = canvas_to_screen(CanvasPos(cursor(&mut f)), camera, zoom).0;
            let old_layout =
                Point::<f64, Logical>::from((old.x + layout.x as f64, old.y + layout.y as f64));
            let new_layout = Point::<f64, Logical>::from((old_layout.x + d.0, old_layout.y + d.1));
            let screen = Point::from((
                new_layout.x - layout.x as f64,
                new_layout.y - layout.y as f64,
            ));
            let expected = screen_to_canvas(ScreenPos(screen), camera, zoom).0;

            pointer_relative_motion(&mut f, &mouse, Point::from(d));
            assert_eq!(cursor(&mut f), expected, "after a motion of {d:?}");
        }
    }
}

/// A coast moves the camera by its delta rounded onto the camera's grid, and
/// the cursor goes with it by that same step, not by the delta, which its own
/// finer grid would round some other way.
#[test]
fn a_coast_far_out_keeps_the_cursor_on_its_screen_spot() {
    let camera = past_binade();
    let (mut f, _) = far_view(camera);
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, camera + Point::from((960.0, 300.0)));
    let before = cursor_screen(&mut f);

    // 20 canvas px over one tick.
    f.state().with_output_state(|os| {
        os.momentum.velocity = Point::from((1250.0, 0.0));
        os.momentum.coasting = true;
    });
    f.state().tick_viewports(TICK);

    assert_ne!(f.state().camera(), camera, "precondition: the coast moved");
    assert_eq!(cursor_screen(&mut f), before);
}

/// Edge-pan steps the camera the same way, and the cursor follows by the step
/// the camera took.
#[test]
fn an_edge_pan_far_out_keeps_the_cursor_on_its_screen_spot() {
    let camera = past_binade();
    let (mut f, _) = far_view(camera);
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, camera + Point::from((960.0, 300.0)));
    let before = cursor_screen(&mut f);

    // About 20 canvas px over one tick.
    f.state().with_output_state(|os| {
        os.edge_pan_velocity = Some(Point::from((-7.0, 0.0)));
        os.edge_pan_screen_pos = Some(before);
    });
    f.state().tick_viewports(TICK);

    assert_ne!(
        f.state().camera(),
        camera,
        "precondition: the edge-pan moved"
    );
    assert_eq!(cursor_screen(&mut f), before);
}

/// A drag pans the camera by what it moved on screen, rounded onto the
/// camera's grid, and holds the cursor where the drag left it on screen.
#[test]
fn a_drag_pan_far_out_holds_the_cursor_where_the_drag_left_it() {
    let camera = past_binade();
    let (mut f, _) = far_view(camera);
    let mouse = FakeDevice::mouse();
    key_press(&mut f, KEY_LEFTMETA);
    pointer_to(&mut f, &mouse, camera + Point::from((960.0, 300.0)));
    press(&mut f, &mouse, BTN_LEFT);

    // Lands on the cursor's 16 px grid at 944.
    pointer_relative_motion(&mut f, &mouse, Point::from((-20.0, 0.0)));
    assert_eq!(cursor_screen(&mut f), Point::from((944.0, 300.0)));

    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTMETA);
}

/// So far out that a whole viewport is a fraction of one grid step, a fling
/// either way moves nothing, and nothing turns infinite or NaN.
#[test]
fn a_fling_where_a_viewport_is_finer_than_the_grid_stays_put_and_finite() {
    let camera = Point::from((1e29, -1e29));
    let (mut f, _) = far_view(camera);
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, camera + Point::from((960.0, 540.0)));

    let touchpad = FakeDevice::touchpad();
    for amount in [30.0, -30.0] {
        for time in [20_000, 20_004, 20_008] {
            trackpad_scroll_axes_at(&mut f, &touchpad, (Some(amount), Some(amount)), time);
        }
        trackpad_scroll_lift_at(&mut f, &touchpad, 20_012);
        for _ in 0..MAX_TICKS {
            f.state().tick_viewports(TICK);
        }
    }

    assert_eq!(f.state().camera(), camera);
    let at = cursor(&mut f);
    assert!(at.x.is_finite() && at.y.is_finite(), "cursor at {at:?}");
}

/// The largest finite f64, as a config value. At the zoom floor a step of it
/// in screen px is past what f64 holds in canvas px.
const LARGEST_F64: &str = "1.7976931348623157e308";

/// A 1920x1080 output under `toml`, at the zoom floor with the canvas origin
/// in the middle of the screen.
fn zoom_floor_view(toml: &str) -> Fixture {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_at_the_zoom_floor(&mut f);
    f
}

fn park_at_the_zoom_floor(f: &mut Fixture) {
    let zoom = driftwm::canvas::MIN_ZOOM_FLOOR;
    park_view(f, Point::from((-960.0 / zoom, -540.0 / zoom)), zoom);
    f.state().update_output_from_camera();
}

/// A while of ticks later the camera is still `camera`, and nothing is left
/// animating the view: no flight, no zoom, no coast.
fn assert_view_rests_at(f: &mut Fixture, camera: Point<f64, Logical>, what: &str) {
    for _ in 0..10 {
        f.state().tick_viewports(TICK);
    }
    assert_eq!(f.state().camera(), camera, "{what}: the camera stays put");
    let resting = f.state().with_output_state(|os| {
        os.camera_target.is_none()
            && os.zoom_target.is_none()
            && os.zoom_animation_anchor.is_none()
            && !os.momentum.coasting
    });
    assert_eq!(
        resting,
        Some(true),
        "{what}: nothing is left animating the view"
    );
}

#[test]
fn a_pan_step_past_f64_starts_no_flight() {
    let mut f = zoom_floor_view(&format!("[navigation]\npan_step = {LARGEST_F64}\n"));
    let camera = f.state().camera();
    for dir in [
        Direction::Right,
        Direction::Left,
        Direction::Up,
        Direction::Down,
    ] {
        f.state().execute_action(&Action::PanViewport(dir.clone()));
        assert_eq!(f.state().camera_target(), None, "{dir:?}: no flight starts");
        assert_view_rests_at(&mut f, camera, &format!("{dir:?}"));
    }
}

/// The step rides on a zoom flight's anchor, and one past f64 is refused
/// there too: the flight goes on and lands where it was going.
#[test]
fn a_pan_step_past_f64_during_a_zoom_flight_moves_nothing() {
    let toml = format!("[navigation]\npan_step = {LARGEST_F64}\n");
    let zoom_in = |pan: bool| {
        let mut f = zoom_floor_view(&toml);
        f.state().execute_action(&Action::ZoomIn);
        let flight = f
            .state()
            .with_output_state(|os| os.zoom_animation_anchor.zip(os.zoom_target))
            .flatten()
            .expect("precondition: a zoom flies");
        if pan {
            for dir in [
                Direction::Right,
                Direction::Left,
                Direction::Up,
                Direction::Down,
            ] {
                f.state().execute_action(&Action::PanViewport(dir.clone()));
                let now = f
                    .state()
                    .with_output_state(|os| os.zoom_animation_anchor.zip(os.zoom_target))
                    .flatten();
                assert_eq!(now, Some(flight), "{dir:?}: the flight is untouched");
            }
        }
        settle(&mut f);
        (f.state().camera(), f.state().zoom())
    };

    assert_eq!(
        zoom_in(true),
        zoom_in(false),
        "the flight lands as without the keys"
    );
}

#[test]
fn a_drag_pan_past_f64_leaves_the_camera_put_and_flings_nothing() {
    let mut f = zoom_floor_view(&format!("[navigation]\nmouse_speed = {LARGEST_F64}\n"));
    let camera = f.state().camera();
    let zoom = f.state().zoom();
    let mouse = FakeDevice::mouse();
    key_press(&mut f, KEY_LEFTMETA);
    pointer_to(
        &mut f,
        &mouse,
        screen_to_canvas(ScreenPos(Point::from((960.0, 540.0))), camera, zoom).0,
    );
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

    for _ in 0..3 {
        pointer_relative_motion(&mut f, &mouse, Point::from((-20.0, 0.0)));
    }
    assert_eq!(f.state().camera(), camera, "the drag pans nothing");
    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTMETA);

    assert_view_rests_at(&mut f, camera, "after the release");
    let at = cursor(&mut f);
    assert!(at.x.is_finite() && at.y.is_finite(), "cursor at {at:?}");
}

/// A flight from near -f64::MAX to near f64::MAX spans more than f64 holds,
/// so it has no step to take. It ends where it is instead of flying forever.
#[test]
fn a_flight_wider_than_f64_ends_where_it_is() {
    let camera = Point::from((-f64::MAX / 1.5, 0.0));
    let (mut f, _) = far_view(camera);
    f.state()
        .with_output_state(|os| os.camera_target = Some(Point::from((f64::MAX / 1.5, 0.0))));
    assert!(flight_lands(&mut f), "the flight ends");
    assert_eq!(f.state().camera(), camera);
}

/// An edge-pan step past f64 moves neither the camera nor the anchor of the
/// zoom flight it would otherwise carry along.
#[test]
fn an_edge_pan_step_past_f64_moves_neither_the_camera_nor_a_zoom_anchor() {
    let mut f = zoom_floor_view("");
    let camera = f.state().camera();
    let edge = Point::from((960.0, 300.0));
    f.state().with_output_state(|os| {
        os.edge_pan_velocity = Some(Point::from((f64::MAX, 0.0)));
        os.edge_pan_screen_pos = Some(edge);
    });
    f.state().tick_viewports(TICK);
    assert_eq!(f.state().camera(), camera, "the edge pan moves nothing");

    let anchor = ZoomAnimationAnchor {
        canvas: screen_to_canvas(ScreenPos(edge), camera, f.state().zoom()).0,
        screen: edge,
    };
    f.state().with_output_state(|os| {
        os.zoom_target = Some(1.0);
        os.zoom_animation_anchor = Some(anchor);
    });
    f.state().tick_viewports(TICK);
    assert_eq!(
        f.state()
            .with_output_state(|os| os.zoom_animation_anchor)
            .flatten(),
        Some(anchor),
        "the zoom flight keeps its anchor"
    );
    let moved = f.state().camera();
    assert!(
        moved.x.is_finite() && moved.y.is_finite(),
        "camera at {moved:?}"
    );
}

/// An edge-pan step the camera can take but a camera flight's target, far
/// ahead of it, cannot: it moves none of them, and the frame goes as with no
/// edge-pan, the flight on toward its target.
#[test]
fn an_edge_pan_step_carrying_a_flights_target_past_f64_moves_nothing() {
    let target = Point::from((1.7e308, 0.0));
    let frame = |edge_pan: bool| {
        let (mut f, _) = far_view(Point::from((0.0, 0.0)));
        f.state().with_output_state(|os| {
            os.camera_target = Some(target);
            if edge_pan {
                // About 8.6e307 canvas px in one tick at zoom 1.
                os.edge_pan_velocity = Some(Point::from((3e307, 0.0)));
                os.edge_pan_screen_pos = Some(Point::from((1900.0, 540.0)));
            }
        });
        f.state().tick_viewports(TICK);
        f.state()
            .with_output_state(|os| (os.camera, os.zoom_animation_anchor, os.camera_target))
            .unwrap()
    };

    let (camera, anchor, kept) = frame(true);
    assert_eq!(kept, Some(target), "the flight keeps its target");
    assert_eq!(
        (camera, anchor, kept),
        frame(false),
        "the frame goes as with no edge-pan"
    );
}

/// A window dragged into the edge zone at edge-pan speeds past f64 is carried
/// nowhere: the refused step warps no cursor for the drag to follow.
#[test]
fn a_window_dragged_at_an_edge_pan_speed_past_f64_stays_where_the_drag_holds_it() {
    let mut f = Fixture::with_config(config(&format!(
        "[navigation.edge_pan]\nspeed_min = {LARGEST_F64}\nspeed_max = {LARGEST_F64}\n"
    )));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    map_window(&mut f, id, "w", (400, 300));
    let window = window_by_app_id(&mut f, "w").unwrap();
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    f.state()
        .map_window(StageWindow::Client(window.clone()), (400, 300), true);
    assert!(
        f.state()
            .try_start_gesture_move(Point::from((600.0, 450.0)), false)
    );
    motion(&mut f, Point::from((50.0, 500.0)));
    assert!(
        f.state()
            .with_output_state(|os| os.edge_pan_velocity)
            .flatten()
            .is_some(),
        "precondition: the drag armed an edge pan"
    );
    let (camera, held) = (
        f.state().camera(),
        f.state().stage.position_of(&window).unwrap(),
    );

    for _ in 0..3 {
        f.state().tick_viewports(TICK);
    }
    assert_eq!(f.state().camera(), camera);
    assert_eq!(f.state().stage.position_of(&window), Some(held));
    end_grab(&mut f);
}

/// Window steps are i32 px, so even the largest at the zoom floor moves a
/// window a finite way: a thousand times `i32::MAX` saturates to `i32::MAX`
/// canvas px. A grow by that much stops where the width reaches `i32::MAX`.
#[test]
fn the_largest_window_steps_at_the_zoom_floor_move_a_window_a_finite_way() {
    let mut f = Fixture::with_config(config(
        "[navigation]\nnudge_step = 2147483647\nresize_step = 2147483647\n",
    ));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    map_window(&mut f, id, "w", (400, 300));
    let window = window_by_app_id(&mut f, "w").unwrap();
    park_at_the_zoom_floor(&mut f);
    let at = |f: &mut Fixture| f.state().stage.position_of(&window).unwrap();

    let before = at(&mut f);
    f.state()
        .execute_action(&Action::NudgeWindow(Direction::Right));
    let nudged = at(&mut f);
    f.state()
        .execute_action(&Action::GrowWindow(Direction::Left));
    let grown = at(&mut f);

    let width = f64::from(window.geometry().size.w);
    let largest = f64::from(i32::MAX);
    assert_eq!(
        (nudged.x() - before.x(), nudged.y()),
        (largest, before.y()),
        "{before:?} nudged to {nudged:?}"
    );
    assert_eq!(
        (nudged.x() - grown.x(), grown.y()),
        (largest - width, nudged.y()),
        "{nudged:?} grown to {grown:?}"
    );
}
