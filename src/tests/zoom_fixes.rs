//! What a view above 1 (and a zoom that leaves the camera in place) must keep
//! right outside the renderer: pinned windows, flight landings, the screen
//! region screenshot.

use smithay::utils::Point;

use driftwm::canvas::{self, ScreenPos};
use driftwm::stage::PinnedSite;

use super::{Fixture, TICK, config, map_window, park_view, window_by_app_id};
use crate::ipc::protocol::ScreenshotTarget;

const PIN: &str = "[[window_rules]]\napp_id = \"p\"\npinned_to_screen = true\n";

/// Zoom from `from` to `to` anchored at screen (0, 0), so the camera stays
/// where it is, and check a window pinned at the far side of the screen is
/// still where its screen position says on the canvas.
fn pinned_window_follows_a_zoom_that_keeps_the_camera(toml: &str, from: f64, to: f64) {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    map_window(&mut f, id, "p", (400, 300));
    let window = window_by_app_id(&mut f, "p").unwrap();
    park_view(&mut f, Point::from((0.0, 0.0)), from);
    let site = PinnedSite {
        output: f.state().active_output().unwrap().name(),
        screen_pos: Point::from((1500, 700)),
        edge: None,
        limited: None,
    };
    f.state().stage.set_pin(&window, site.clone());
    f.state().update_output_from_camera();

    let output = f.state().active_output().unwrap();
    f.state().set_camera_anchor(
        &output,
        Point::from((0.0, 0.0)),
        Point::from((0.0, 0.0)),
        to,
    );
    for _ in 0..600 {
        if f.state().zoom_target().is_none() {
            break;
        }
        f.state().tick_viewports(TICK);
    }
    assert_eq!(f.state().zoom(), to);
    let camera = f.state().camera();
    assert_eq!(
        camera,
        Point::from((0.0, 0.0)),
        "the anchor keeps the camera"
    );

    let expected = canvas::screen_to_canvas(ScreenPos(site.screen_pos.to_f64()), camera, to).0;
    let at = f.state().stage.position_of(&window).unwrap().to_f64();
    assert_eq!(
        (at.x, at.y),
        (expected.x.round(), expected.y.round()),
        "the pin's canvas position follows the zoom"
    );
}

#[test]
fn a_pinned_window_follows_a_zoom_out_anchored_at_the_origin() {
    pinned_window_follows_a_zoom_that_keeps_the_camera(PIN, 0.5, 0.9);
}

#[test]
fn a_pinned_window_follows_a_zoom_in_anchored_at_the_origin() {
    pinned_window_follows_a_zoom_that_keeps_the_camera("[zoom]\nmax = 4\n", 1.0, 4.0);
}

type Camera = Point<f64, smithay::utils::Logical>;

/// A camera flight to `target`.
fn camera_flight(f: &mut Fixture, target: Camera) {
    f.state().set_camera_target(Some(target));
}

/// A flight that holds a canvas point at a screen point, as zoom keys and `msg
/// zoom` fly, here one that keeps the zoom and moves the camera to `target`.
fn anchored_flight(f: &mut Fixture, target: Camera) {
    let output = f.state().active_output().unwrap();
    let zoom = f.state().zoom();
    f.state()
        .set_camera_anchor(&output, target, Point::from((0.0, 0.0)), zoom);
}

/// Flies the camera `distance` canvas px at `zoom` with `fly` and returns the
/// screen px still to cover when the flight snapped onto its target, and where
/// it ended.
fn landing_jump(zoom: f64, distance: f64, fly: fn(&mut Fixture, Camera)) -> (f64, Camera) {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 8\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_view(&mut f, Point::from((0.0, 0.0)), zoom);
    let target = Point::from((distance, distance * 0.5));
    fly(&mut f, target);
    let in_flight =
        |f: &mut Fixture| f.state().camera_target().is_some() || f.state().zoom_target().is_some();
    let mut jump = f64::NAN;
    for _ in 0..2000 {
        if !in_flight(&mut f) {
            break;
        }
        let left = target - f.state().camera();
        f.state().tick_viewports(TICK);
        if !in_flight(&mut f) {
            jump = left.x.hypot(left.y) * zoom;
        }
    }
    (jump, f.state().camera())
}

#[test]
fn a_flight_at_zoom_8_lands_within_half_a_screen_px() {
    for distance in [10.0, 10.3, 37.7, 101.9] {
        let (jump, camera) = landing_jump(8.0, distance, camera_flight);
        assert_eq!(camera, Point::from((distance, distance * 0.5)));
        assert!(jump <= 0.5, "distance {distance}: final jump {jump} px");
    }
}

#[test]
fn an_anchored_flight_at_zoom_8_lands_within_half_a_screen_px() {
    for distance in [10.0, 10.3, 37.7, 101.9] {
        let (jump, camera) = landing_jump(8.0, distance, anchored_flight);
        assert_eq!(camera, Point::from((distance, distance * 0.5)));
        assert!(jump <= 0.5, "distance {distance}: final jump {jump} px");
    }
}

#[test]
fn a_flight_at_zoom_1_still_lands_on_its_target_from_within_half_a_canvas_px() {
    for distance in [10.0, 37.7] {
        let (jump, camera) = landing_jump(1.0, distance, camera_flight);
        assert_eq!(camera, Point::from((distance, distance * 0.5)));
        assert!(jump < 0.5, "distance {distance}: final jump {jump} px");
    }
}

fn region_at(
    zoom: f64,
    camera: (f64, f64),
    sel: (i64, i64, i32, i32),
) -> driftwm::canvas::CanvasRect {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 8\n"));
    f.add_output(1, (1920, 1080));
    park_view(&mut f, camera.into(), zoom);
    let target = ScreenshotTarget::Region {
        x: sel.0,
        y: sel.1,
        w: sel.2,
        h: sel.3,
        from_screen: true,
    };
    crate::ipc::resolve_screenshot_region(&target, f.state())
        .unwrap()
        .0
}

#[test]
fn a_screen_region_at_zoom_8_contains_the_selection_even_when_tiny() {
    let camera = (0.3, 0.7);
    for sel in [(100, 100, 4, 4), (101, 103, 200, 130), (97, 99, 1, 1)] {
        let r = region_at(8.0, camera, sel);
        let (left, top) = (camera.0 + sel.0 as f64 / 8.0, camera.1 + sel.1 as f64 / 8.0);
        let (right, bottom) = (left + sel.2 as f64 / 8.0, top + sel.3 as f64 / 8.0);
        assert!(r.size.w > 0 && r.size.h > 0, "{sel:?}: empty {r:?}");
        assert!(r.loc.x() <= left && r.loc.y() <= top, "{sel:?}: {r:?}");
        assert!(
            r.loc.x() + r.size.w as f64 >= right && r.loc.y() + r.size.h as f64 >= bottom,
            "{sel:?}: {r:?}"
        );
    }
}

#[test]
fn a_screen_region_at_zoom_1_rounds_as_before() {
    let r = region_at(1.0, (0.5, 0.5), (100, 100, 200, 100));
    assert_eq!(
        (r.loc.x(), r.loc.y(), r.size.w, r.size.h),
        (101.0, 101.0, 200, 100)
    );
}
