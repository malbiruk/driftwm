use driftwm::canvas::{
    CanvasLoc, MIN_ZOOM_FLOOR, all_windows_bbox, is_point_visible, snap_zoom, visible_canvas_rect,
    zoom_anchor_camera, zoom_to_fit,
};
use smithay::utils::{Logical, Point, Rectangle, Size};

// --- is_point_visible tests ---

fn vp(w: i32, h: i32) -> Size<i32, Logical> {
    Size::from((w, h))
}

fn cam(x: f64, y: f64) -> Point<f64, Logical> {
    Point::from((x, y))
}

fn origin() -> Point<f64, Logical> {
    Point::from((0.0, 0.0))
}

#[test]
fn a_point_away_from_the_origin_is_judged_against_the_viewport() {
    // camera = (3000, -2000) → viewport spans [3000..4920, -2000..-920]
    let point = cam(4000.0, -1500.0);
    assert!(is_point_visible(
        point,
        cam(3000.0, -2000.0),
        vp(1920, 1080),
        1.0
    ));
    assert!(!is_point_visible(
        point,
        cam(-960.0, -540.0),
        vp(1920, 1080),
        1.0
    ));
    assert!(!is_point_visible(
        point,
        cam(3000.0, -500.0),
        vp(1920, 1080),
        1.0
    ));
}

#[test]
fn origin_visible_when_camera_centers_on_origin() {
    // camera = (-960, -540) → viewport spans [-960..960, -540..540] — origin is inside
    assert!(is_point_visible(
        origin(),
        cam(-960.0, -540.0),
        vp(1920, 1080),
        1.0
    ));
}

#[test]
fn origin_visible_at_camera_zero() {
    // camera = (0, 0) → viewport spans [0..1920, 0..1080] — origin is at top-left corner
    assert!(is_point_visible(
        origin(),
        cam(0.0, 0.0),
        vp(1920, 1080),
        1.0
    ));
}

#[test]
fn origin_not_visible_when_scrolled_far_right() {
    // camera = (500, 0) → viewport spans [500..2420, 0..1080] — origin is left of viewport
    assert!(!is_point_visible(
        origin(),
        cam(500.0, 0.0),
        vp(1920, 1080),
        1.0
    ));
}

#[test]
fn origin_not_visible_when_scrolled_far_left() {
    // camera = (-2000, 0) → viewport spans [-2000..-80, 0..1080] — origin is right of viewport
    assert!(!is_point_visible(
        origin(),
        cam(-2000.0, 0.0),
        vp(1920, 1080),
        1.0
    ));
}

#[test]
fn origin_not_visible_when_scrolled_far_down() {
    // camera = (0, 500) → viewport spans [0..1920, 500..1580] — origin is above viewport
    assert!(!is_point_visible(
        origin(),
        cam(0.0, 500.0),
        vp(1920, 1080),
        1.0
    ));
}

#[test]
fn origin_visible_at_bottom_right_edge() {
    // camera = (-1920, -1080) → viewport spans [-1920..0, -1080..0] — origin at exact corner
    assert!(is_point_visible(
        origin(),
        cam(-1920.0, -1080.0),
        vp(1920, 1080),
        1.0
    ));
}

#[test]
fn origin_not_visible_just_past_edge() {
    // camera = (-1920.1, -1080) → viewport x spans [-1920.1..-0.1] — origin at x=0 is outside
    assert!(!is_point_visible(
        origin(),
        cam(-1920.1, -1080.0),
        vp(1920, 1080),
        1.0
    ));
}

#[test]
fn origin_visible_with_zoom_half_extends_visible_area() {
    // camera = (-2000, 0), viewport 1920x1080, zoom 0.5
    // visible_w = 1920/0.5 = 3840 → viewport spans [-2000..1840] — origin at 0 is inside
    assert!(is_point_visible(
        origin(),
        cam(-2000.0, 0.0),
        vp(1920, 1080),
        0.5
    ));
}

#[test]
fn origin_not_visible_at_zoom_half_when_too_far() {
    // camera = (-4000, 0), viewport 1920x1080, zoom 0.5
    // visible_w = 3840 → viewport spans [-4000..-160] — origin at 0 is outside
    assert!(!is_point_visible(
        origin(),
        cam(-4000.0, 0.0),
        vp(1920, 1080),
        0.5
    ));
}

// --- zoom_anchor_camera tests ---

#[test]
fn zoom_anchor_preserves_canvas_point() {
    // Canvas point (500, 300) is at screen (100, 50) at some zoom
    // After changing zoom, the canvas point should still map to the same screen pos
    let anchor_canvas = Point::<f64, Logical>::from((500.0, 300.0));
    let anchor_screen = Point::<f64, Logical>::from((100.0, 50.0));
    let new_zoom = 0.5;

    let new_camera = zoom_anchor_camera(anchor_canvas, anchor_screen, new_zoom);

    // Verify: screen = (canvas - camera) * zoom
    let verify_x = (anchor_canvas.x - new_camera.x) * new_zoom;
    let verify_y = (anchor_canvas.y - new_camera.y) * new_zoom;
    assert!((verify_x - anchor_screen.x).abs() < 1e-10);
    assert!((verify_y - anchor_screen.y).abs() < 1e-10);
}

#[test]
fn zoom_anchor_at_origin() {
    let anchor_canvas = Point::<f64, Logical>::from((0.0, 0.0));
    let anchor_screen = Point::<f64, Logical>::from((960.0, 540.0));
    let new_zoom = 0.5;

    let new_camera = zoom_anchor_camera(anchor_canvas, anchor_screen, new_zoom);
    // camera = 0 - 960/0.5 = -1920
    assert!((new_camera.x - (-1920.0)).abs() < 1e-10);
    assert!((new_camera.y - (-1080.0)).abs() < 1e-10);
}

#[test]
fn zoom_anchor_at_zoom_one() {
    let anchor_canvas = Point::<f64, Logical>::from((100.0, 200.0));
    let anchor_screen = Point::<f64, Logical>::from((50.0, 100.0));
    let camera = zoom_anchor_camera(anchor_canvas, anchor_screen, 1.0);
    // camera = canvas - screen/1.0 = canvas - screen
    assert!((camera.x - 50.0).abs() < 1e-10);
    assert!((camera.y - 100.0).abs() < 1e-10);
}

// --- snap_zoom tests ---

#[test]
fn snap_zoom_within_dead_zone() {
    assert_eq!(snap_zoom(0.96), 1.0);
    assert_eq!(snap_zoom(1.04), 1.0);
    assert_eq!(snap_zoom(0.951), 1.0);
    assert_eq!(snap_zoom(1.049), 1.0);
}

#[test]
fn snap_zoom_outside_dead_zone() {
    assert_eq!(snap_zoom(0.94), 0.94);
    assert_eq!(snap_zoom(1.06), 1.06);
    assert_eq!(snap_zoom(0.5), 0.5);
    assert_eq!(snap_zoom(0.05), 0.05);
}

#[test]
fn snap_zoom_exactly_at_boundary() {
    // 0.95 is within ±0.05
    assert_eq!(snap_zoom(0.95), 0.95); // |0.95 - 1.0| = 0.05, NOT < 0.05
    assert_eq!(snap_zoom(1.05), 1.05); // |1.05 - 1.0| = 0.05, NOT < 0.05
}

// --- zoom_to_fit tests ---

#[test]
fn zoom_to_fit_single_small_window() {
    // 200x200 window in 1920x1080 viewport, 100 viewport-px padding
    // avail = 1720x880 → zoom_x = 1720/200 = 8.6, zoom_y = 880/200 = 4.4
    // min = 4.4, clamped to NATIVE_ZOOM (1.0)
    let bbox = Rectangle::<f64, Logical>::new((0.0, 0.0).into(), (200.0, 200.0).into());
    let viewport = Size::<i32, Logical>::from((1920, 1080));
    assert_eq!(zoom_to_fit(bbox, viewport, 100.0), 1.0);
}

#[test]
fn zoom_to_fit_windows_wider_than_viewport() {
    // 4000x200 bbox in 1920x1080, 100 viewport-px padding
    // avail = 1720x880 → zoom_x = 1720/4000 = 0.43, zoom_y = 880/200 = 4.4
    // min = 0.43
    let bbox = Rectangle::<f64, Logical>::new((0.0, 0.0).into(), (4000.0, 200.0).into());
    let viewport = Size::<i32, Logical>::from((1920, 1080));
    let z = zoom_to_fit(bbox, viewport, 100.0);
    assert!((z - 1720.0 / 4000.0).abs() < 1e-10);
}

#[test]
fn zoom_to_fit_clamps_to_min_zoom() {
    // Enormous bbox — zoom_to_fit now goes as low as needed (only floor clamp)
    let bbox = Rectangle::<f64, Logical>::new((0.0, 0.0).into(), (100000.0, 100000.0).into());
    let viewport = Size::<i32, Logical>::from((1920, 1080));
    let z = zoom_to_fit(bbox, viewport, 100.0);
    // 880 / 100000 ≈ 0.0088
    assert!(z > MIN_ZOOM_FLOOR);
    assert!(z < 0.02);
}

#[test]
fn zoom_to_fit_spread_windows() {
    // 3000x2000 bbox in 1920x1080, 100 viewport-px padding
    // avail = 1720x880 → zoom_x ≈ 0.573, zoom_y = 0.44
    let bbox = Rectangle::<f64, Logical>::new((-500.0, -500.0).into(), (3000.0, 2000.0).into());
    let viewport = Size::<i32, Logical>::from((1920, 1080));
    let z = zoom_to_fit(bbox, viewport, 100.0);
    let expected = (880.0 / 2000.0_f64).min(1720.0 / 3000.0);
    assert!((z - expected).abs() < 1e-10);
}

#[test]
fn zoom_to_fit_padding_is_viewport_px_not_canvas_px() {
    // Same bbox in two viewports with proportional padding produces the SAME
    // zoom scaling behavior only when padding is screen-space. At zoom=0.5, a
    // viewport-px padding of 100 leaves 100 screen px on each side — not 50
    // (which is what the old canvas-px semantics would give).
    //
    // Bbox 4000x4000, viewport 1000x1000, padding 100 (viewport px).
    // avail = 800x800 → zoom = 800/4000 = 0.2.
    // After zoom, bbox renders at 800 screen px, leaving exactly 100 screen
    // px of gutter on each side — invariant over bbox size.
    let bbox = Rectangle::<f64, Logical>::new((0.0, 0.0).into(), (4000.0, 4000.0).into());
    let viewport = Size::<i32, Logical>::from((1000, 1000));
    let z = zoom_to_fit(bbox, viewport, 100.0);
    assert!((z - 0.2).abs() < 1e-10);
    // Verify the gutter is exactly 100 screen px.
    let rendered = bbox.size.w * z;
    let gutter = (viewport.w as f64 - rendered) / 2.0;
    assert!((gutter - 100.0).abs() < 1e-9);
}

// --- visible_canvas_rect tests ---

#[test]
fn visible_canvas_rect_at_zoom_one() {
    let camera = Point::<f64, Logical>::from((100.0, 200.0));
    let viewport = Size::<i32, Logical>::from((1920, 1080));
    let rect = visible_canvas_rect(camera, viewport, 1.0);
    // loc = camera, size = ceil(viewport/zoom) + 2
    assert_eq!(rect.loc.x, 100.0);
    assert_eq!(rect.loc.y, 200.0);
    assert_eq!(rect.size.w, 1922.0);
    assert_eq!(rect.size.h, 1082.0);
}

#[test]
fn visible_canvas_rect_at_zoom_half() {
    let camera = Point::<f64, Logical>::from((0.0, 0.0));
    let viewport = Size::<i32, Logical>::from((1920, 1080));
    let rect = visible_canvas_rect(camera, viewport, 0.5);
    // visible_w = 1920/0.5 = 3840, +2 = 3842
    assert_eq!(rect.loc.x, 0.0);
    assert_eq!(rect.loc.y, 0.0);
    assert_eq!(rect.size.w, 3842.0);
    assert_eq!(rect.size.h, 2162.0);
}

#[test]
fn visible_canvas_rect_far_out_is_the_near_rect_translated() {
    let viewport = Size::<i32, Logical>::from((1920, 1080));
    let shift = 1e12;
    // Ties on both axes: the origin rounds away from zero on either side of it.
    let near = visible_canvas_rect(cam(100.5, -200.5), viewport, 0.7);
    let far = visible_canvas_rect(cam(shift + 100.5, -shift - 200.5), viewport, 0.7);
    assert_eq!(near.loc, cam(101.0, -201.0));
    assert_eq!(far.loc, cam(shift + 101.0, -shift - 201.0));
    assert_eq!(far.size, near.size);
}

// --- all_windows_bbox tests ---

#[test]
fn all_windows_bbox_empty() {
    let result = all_windows_bbox(std::iter::empty());
    assert!(result.is_none());
}

#[test]
fn all_windows_bbox_single_window() {
    let windows = vec![(
        CanvasLoc::from((100, 200)),
        Size::<i32, Logical>::from((300, 400)),
    )];
    let bbox = all_windows_bbox(windows.into_iter()).unwrap();
    assert_eq!(bbox.loc.x, 100.0);
    assert_eq!(bbox.loc.y, 200.0);
    assert_eq!(bbox.size.w, 300.0);
    assert_eq!(bbox.size.h, 400.0);
}

#[test]
fn all_windows_bbox_multiple_windows() {
    let windows = vec![
        (
            CanvasLoc::from((-100, -200)),
            Size::<i32, Logical>::from((200, 200)),
        ),
        (
            CanvasLoc::from((500, 300)),
            Size::<i32, Logical>::from((100, 100)),
        ),
    ];
    let bbox = all_windows_bbox(windows.into_iter()).unwrap();
    // min_x=-100, min_y=-200, max_x=600, max_y=400
    assert_eq!(bbox.loc.x, -100.0);
    assert_eq!(bbox.loc.y, -200.0);
    assert_eq!(bbox.size.w, 700.0);
    assert_eq!(bbox.size.h, 600.0);
}

#[test]
fn visible_canvas_rect_above_zoom_one_starts_at_the_floored_camera() {
    let viewport = Size::<i32, Logical>::from((1920, 1080));
    let rect = visible_canvas_rect(cam(100.6, -200.4), viewport, 8.0);
    assert_eq!(rect.loc, cam(100.0, -201.0));
}
