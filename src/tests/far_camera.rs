//! A camera far past where an i32 saturates: what is derived from the camera
//! each output was last synced at, re-anchoring pins and output membership,
//! still follows it there.

use smithay::utils::{Logical, Point};

use driftwm::canvas::CanvasLoc;

use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, WindowSelector};

use super::{Fixture, map_window, park_view, window_by_app_id};

const FAR: f64 = 1e12;

/// The canvas location `(x, y)` past `FAR` on the x axis.
fn far(x: f64, y: f64) -> CanvasLoc {
    CanvasLoc::rounded(Point::from((FAR + x, y)))
}

/// Put the camera `x` past `FAR` at `zoom` and sync the output to it.
fn sync_camera_at(f: &mut Fixture, x: f64, zoom: f64) {
    park_view(f, Point::from((FAR + x, 0.0)), zoom);
    f.state().update_output_from_camera();
}

#[test]
fn a_far_camera_move_re_anchors_a_pin_only_when_its_whole_pixel_changes() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let window = window_by_app_id(&mut f, "pin").unwrap();

    sync_camera_at(&mut f, 0.0, 0.75);
    f.state()
        .map_window(window.clone(), far(401.0, 300.0), true);
    let reply = dispatch(
        Request::Pin {
            window: Some(WindowSelector::AppId("pin".into())),
            value: Some(true),
        },
        f.state(),
    );
    assert!(reply.is_ok(), "pin: {reply:?}");
    // Screen x 301 sits 401.33 canvas px from the camera at zoom 0.75, so a
    // re-anchor after a sub-pixel camera move would cross a pixel.
    assert_eq!(
        f.state().stage.pin_of(&window).unwrap().screen_pos,
        Point::<i32, Logical>::from((301, 225)),
        "test setup bug: the pin site"
    );
    let position = |f: &mut Fixture| f.state().stage.position_of(&window).unwrap();

    sync_camera_at(&mut f, 10.0, 0.75);
    assert_eq!(
        position(&mut f),
        far(411.0, 300.0),
        "a move to another whole camera pixel re-anchors the pin"
    );

    sync_camera_at(&mut f, 10.4, 0.75);
    assert_eq!(
        position(&mut f),
        far(411.0, 300.0),
        "a move within the same whole camera pixel leaves it where it is, \
         where a re-anchor would have put it at 412"
    );
}

#[test]
fn at_a_far_camera_a_window_in_view_enters_the_output_and_one_a_viewport_away_does_not() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let near = map_window(&mut f, id, "near", (400, 300));
    let away = map_window(&mut f, id, "away", (400, 300));
    let near_window = window_by_app_id(&mut f, "near").unwrap();
    let away_window = window_by_app_id(&mut f, "away").unwrap();
    assert_eq!(
        [
            f.client(id).outputs_of(&near),
            f.client(id).outputs_of(&away)
        ],
        [vec![output.name()], vec![output.name()]],
        "test setup bug: both windows open in view"
    );

    sync_camera_at(&mut f, 0.0, 1.0);
    f.state().map_window(near_window, far(500.0, 200.0), false);
    f.state()
        .map_window(away_window, far(500.0 + 1920.0, 200.0), false);
    // Refreshed and delivered by hand: a loop iteration also runs the pointer
    // pull, whose hit test does not take a position this far out yet.
    f.state().refresh_window_outputs();
    f.state().display_handle.flush_clients().unwrap();
    f.client(id).dispatch();

    assert_eq!(f.client(id).outputs_of(&near), vec![output.name()]);
    assert_eq!(f.client(id).outputs_of(&away), Vec::<String>::new());
}
