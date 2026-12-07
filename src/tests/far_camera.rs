//! A camera far past where an i32 saturates: what is derived from the camera
//! each output was last synced at, re-anchoring pins and output membership,
//! still follows it there, and so do pointer input and popup placement.

use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::utils::{Logical, Point, Size};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::xdg_positioner::ConstraintAdjustment;

use driftwm::canvas::CanvasLoc;
use driftwm::config::BTN_LEFT;

use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, ScreenshotTarget, WindowSelector};

use super::client::{ClientId, PopupProps};
use super::input_backend::{FakeDevice, key_press, pointer_to, press, release};
use super::real::TempDir;
use super::{
    Fixture, assert_resize_entered, config, last_configured, map_popup_with, map_window, park_view,
    pointer_focus, server_surface, window_by_app_id,
};

const FAR: f64 = 1e12;

/// evdev code for left Alt, which the default `alt+left` move binding needs held.
const KEY_LEFTALT: u32 = 56;

/// The canvas location `(x, y)` past `FAR` on the x axis.
fn far(x: f64, y: f64) -> CanvasLoc {
    CanvasLoc::rounded(Point::from((FAR + x, y)))
}

/// The canvas point `(x, y)` past `FAR` on the x axis.
fn far_pt(x: f64, y: f64) -> Point<f64, Logical> {
    Point::from((FAR + x, y))
}

/// Put the camera `x` past `FAR` at `zoom` and sync the output to it.
fn sync_camera_at(f: &mut Fixture, x: f64, zoom: f64) {
    park_view(f, Point::from((FAR + x, 0.0)), zoom);
    f.state().update_output_from_camera();
}

/// A 400x300 window at `(500, 200)` past `FAR`, with the camera at `FAR` on a
/// 1920x1080 output: the window sits wholly in view.
fn far_window(f: &mut Fixture) -> (ClientId, WlSurface) {
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let surface = map_window(f, id, "far", (400, 300));
    let window = window_by_app_id(f, "far").unwrap();
    sync_camera_at(f, 0.0, 1.0);
    f.state().map_window(window, far(500.0, 200.0), false);
    f.roundtrip(id);
    (id, surface)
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
    f.roundtrip(id);

    assert_eq!(f.client(id).outputs_of(&near), vec![output.name()]);
    assert_eq!(f.client(id).outputs_of(&away), Vec::<String>::new());
}

#[test]
fn at_a_far_camera_the_pointer_focuses_the_window_under_it_and_not_the_canvas_beside_it() {
    let mut f = Fixture::new();
    let (id, _) = far_window(&mut f);
    let window = window_by_app_id(&mut f, "far").unwrap();
    let mouse = FakeDevice::mouse();

    pointer_to(&mut f, &mouse, far_pt(700.0, 350.0));
    assert_eq!(pointer_focus(&mut f), Some(server_surface(&window)));
    f.roundtrip(id);
    assert_eq!(
        f.client(id).state.pointer_positions.last(),
        Some(&(200.0, 150.0)),
        "the client hears the pointer at its own surface-local position"
    );

    pointer_to(&mut f, &mouse, far_pt(1000.0, 350.0));
    assert_eq!(pointer_focus(&mut f), None);
}

#[test]
fn at_a_far_camera_a_press_on_the_right_border_resizes_the_right_edge() {
    let mut f = Fixture::with_config(config("[snap]\nenabled = false\n"));
    let (id, surface) = far_window(&mut f);
    let window = window_by_app_id(&mut f, "far").unwrap();
    let mouse = FakeDevice::mouse();

    // The window's right edge is at 900; the resize border runs 8 px past it.
    pointer_to(&mut f, &mouse, far_pt(904.0, 350.0));
    press(&mut f, &mouse, BTN_LEFT);
    assert_resize_entered(
        &mut f,
        &window,
        ResizeEdge::Right,
        Size::from((400, 300)),
        None,
    );

    pointer_to(&mut f, &mouse, far_pt(954.0, 350.0));
    assert_eq!(last_configured(&mut f, id, &surface), (450, 300));
    release(&mut f, &mouse, BTN_LEFT);
}

#[test]
fn at_a_far_camera_a_move_drag_moves_the_window_by_the_pointer_delta() {
    let mut f = Fixture::with_config(config("[snap]\nenabled = false\n"));
    far_window(&mut f);
    let window = window_by_app_id(&mut f, "far").unwrap();
    let mouse = FakeDevice::mouse();

    key_press(&mut f, KEY_LEFTALT);
    pointer_to(&mut f, &mouse, far_pt(700.0, 350.0));
    press(&mut f, &mouse, BTN_LEFT);
    pointer_to(&mut f, &mouse, far_pt(823.0, 305.0));
    release(&mut f, &mouse, BTN_LEFT);

    assert_eq!(
        f.state().stage.position_of(&window),
        Some(far(623.0, 155.0))
    );
}

/// A popup asking to slide back on screen, on a parent whose right side hangs
/// past the right edge of the view, with the camera at `camera_x`. Returns
/// where the popup lands relative to its parent.
fn slid_popup_at(camera_x: f64) -> (i32, i32) {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let parent = map_window(&mut f, id, "parent", (400, 300));
    let window = window_by_app_id(&mut f, "parent").unwrap();
    park_view(&mut f, Point::from((camera_x, 0.0)), 1.0);
    f.state().update_output_from_camera();
    f.state().map_window(
        window,
        CanvasLoc::rounded(Point::from((camera_x + 1300.0, 200.0))),
        false,
    );
    f.roundtrip(id);

    let popup = map_popup_with(
        &mut f,
        id,
        &parent,
        PopupProps {
            offset: (700, 0),
            constraint_adjustment: ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY,
            ..Default::default()
        },
    );
    f.client(id).popup(&popup).pending_configure.pos
}

#[test]
fn at_a_far_camera_a_popup_slides_on_screen_as_it_does_near_the_origin() {
    // Parent-relative, the view is (-1300, -200, 1922, 1082). The popup starts
    // at (600, -50) and its right edge overshoots x = 622 by 178.
    assert_eq!(
        slid_popup_at(0.0),
        (422, -50),
        "test setup bug: near the origin"
    );
    assert_eq!(slid_popup_at(FAR), (422, -50));
}

/// Where a popup with no constraint adjustment lands relative to a parent at
/// `parent`, with the camera at `camera`.
fn popup_with_parent_at(parent: CanvasLoc, camera: Point<f64, Logical>) -> (i32, i32) {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let surface = map_window(&mut f, id, "parent", (400, 300));
    let window = window_by_app_id(&mut f, "parent").unwrap();
    park_view(&mut f, camera, 1.0);
    f.state().update_output_from_camera();
    f.state().map_window(window, parent, false);
    f.roundtrip(id);

    let popup = map_popup_with(&mut f, id, &surface, PopupProps::default());
    f.client(id).popup(&popup).pending_configure.pos
}

#[test]
fn a_popup_on_a_parent_a_far_way_off_screen_keeps_its_requested_place() {
    assert_eq!(
        popup_with_parent_at(far(0.0, 0.0), Point::from((-960.0, -540.0))),
        (-100, -50),
        "a parent far past the camera"
    );
    assert_eq!(
        popup_with_parent_at(CanvasLoc::from((0, 0)), far_pt(0.0, 0.0)),
        (-100, -50),
        "a camera far past the parent"
    );
}

#[test]
fn an_all_screenshot_wider_than_the_i32_range_is_refused() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    map_window(&mut f, id, "left", (400, 300));
    map_window(&mut f, id, "right", (400, 300));
    let left = window_by_app_id(&mut f, "left").unwrap();
    let right = window_by_app_id(&mut f, "right").unwrap();
    // Each inside the i32 range, 3e9 apart.
    f.state()
        .map_window(left, CanvasLoc::from((-1_500_000_000, 0)), false);
    f.state()
        .map_window(right, CanvasLoc::from((1_500_000_000, 0)), false);

    let temp = TempDir::new();
    let reply = dispatch(
        Request::Screenshot {
            target: ScreenshotTarget::All,
            scale: 1.0,
            path: temp.path().join("all.png").to_string_lossy().into_owned(),
        },
        f.state(),
    );
    let Err(error) = reply else {
        panic!("expected a refusal, got {reply:?}");
    };
    assert!(
        error.starts_with("region width and height must be at most"),
        "{error}"
    );
}
