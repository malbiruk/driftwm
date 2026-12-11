//! The fence under a canvas with a fixed size: a window's frame cannot be
//! carried out of the canvas by a move or a placement, what already lies
//! outside is never moved by itself and goes no farther out, and the writers
//! the fence leaves alone keep doing what they did.

use std::collections::BTreeMap;
use std::time::Duration;

use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};

use driftwm::canvas::{CanvasLoc, Chrome, content_to_rule, rule_to_content};
use driftwm::config::{Action, BTN_LEFT, Direction};
use driftwm::layout::snap::SnapRect;
use driftwm::session::{self, Origin, SessionEntry, SessionEnvelope};

use super::input_backend::{
    FakeDevice, key_press, key_release, pointer_relative_motion, pointer_to_screen, press, release,
    touch_down_screen_at, touch_motion_screen_at, touch_up,
};
use super::real::TempDir;
use super::relaunch::{begin_window, finish_window, inject_cache, present_token};
use super::{
    Fixture, adopt_last_configure, config, map_top_layer, map_window, park_view, server_surface,
    settle, tick_until_settled, window_by_app_id,
};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response, WindowSelector};
use crate::state::{StageWindow, output_state};

/// A canvas reaching x ±2000 and y ±1500 (internal, Y-down).
const CANVAS: &str = "[canvas]\nsize = [4000, 3000]\n";
const LEFT: f64 = -2000.0;
const RIGHT: f64 = 2000.0;
const TOP: f64 = -1500.0;
const BOTTOM: f64 = 1500.0;

/// evdev codes for Alt and Shift: Alt+drag moves a window, Alt+Shift+drag its
/// snap cluster.
const KEY_LEFTALT: u32 = 56;
const KEY_LEFTSHIFT: u32 = 42;

/// A 5 px border on every window, and a server title bar on `ssd`.
const CHROME: &str = "[decorations]\nborder_width = 5\n\n[[window_rules]]\napp_id = \"ssd\"\ndecoration = \"server\"\n";

/// One 1920x1080 output under `extra` config and a canvas of 4000x3000.
/// `extra` goes first, so it may hold top-level keys.
fn fixture(extra: &str) -> Fixture {
    let mut f = Fixture::with_config(config(&format!("{extra}\n{CANVAS}")));
    f.add_output(1, (1920, 1080));
    f
}

fn pt(x: f64, y: f64) -> Point<f64, Logical> {
    Point::from((x, y))
}

/// Map `app_id` at `size` on a client of its own, with its content top-left at
/// `at`.
fn window_at(f: &mut Fixture, app_id: &str, size: (u16, u16), at: (i32, i32)) -> Window {
    let id = f.add_client();
    map_window(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), at, true);
    window
}

fn focus(f: &mut Fixture, window: &Window) {
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(window, serial);
}

fn position(f: &mut Fixture, window: &Window) -> (f64, f64) {
    let loc = f.state().stage.position_of(window).unwrap();
    (loc.x(), loc.y())
}

/// `element`'s frame on the canvas: content, border and title bar.
fn frame(f: &mut Fixture, element: &StageWindow) -> SnapRect {
    let loc = f.state().stage.position_of(element).unwrap();
    let size = driftwm::stage::StageElement::size(element);
    let Chrome { bar, border } = f.state().element_chrome(element);
    let (bar, border) = (f64::from(bar), f64::from(border));
    SnapRect {
        x_low: loc.x() - border,
        x_high: loc.x() + f64::from(size.w) + border,
        y_low: loc.y() - bar - border,
        y_high: loc.y() + f64::from(size.h) + border,
    }
}

fn window_frame(f: &mut Fixture, window: &Window) -> SnapRect {
    frame(f, &StageWindow::Client(window.clone()))
}

fn inside(r: &SnapRect) -> bool {
    r.x_low >= LEFT && r.x_high <= RIGHT && r.y_low >= TOP && r.y_high <= BOTTOM
}

/// Zoomed out to a quarter around the canvas's middle: the whole canvas is on
/// screen, and a drag from the middle can carry a window past any edge.
fn whole_canvas_in_view(f: &mut Fixture) {
    park_view(f, pt(-3840.0, -2160.0), 0.25);
    f.state().update_output_from_camera();
}

/// Where canvas point `p` shows on the active output.
fn screen_of(f: &mut Fixture, p: (f64, f64)) -> (f64, f64) {
    let (camera, zoom) = (f.state().camera(), f.state().zoom());
    ((p.0 - camera.x) * zoom, (p.1 - camera.y) * zoom)
}

/// Press the left button at screen `from` with `keys` held, move through
/// `path`, and let go.
fn drag(f: &mut Fixture, keys: &[u32], from: (f64, f64), path: &[(f64, f64)]) {
    let mouse = FakeDevice::mouse();
    for &key in keys {
        key_press(f, key);
    }
    pointer_to_screen(f, &mouse, from.into());
    press(f, &mouse, BTN_LEFT);
    for &p in path {
        pointer_to_screen(f, &mouse, p.into());
    }
    release(f, &mouse, BTN_LEFT);
    for &key in keys.iter().rev() {
        key_release(f, key);
    }
}

#[derive(Clone, Copy, Debug)]
enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

#[test]
fn a_drag_stops_at_each_edge_with_the_frame_inside() {
    // A 400x300 window: a title bar of 25 and a border of 5 on the first, the
    // border alone on the second.
    for (app_id, frame_h) in [("ssd", 335.0), ("csd", 310.0)] {
        for (to, edge) in [
            ((0.0, 540.0), Edge::Left),
            ((1919.0, 540.0), Edge::Right),
            ((960.0, 0.0), Edge::Top),
            ((960.0, 1079.0), Edge::Bottom),
        ] {
            let mut f = fixture(CHROME);
            let w = window_at(&mut f, app_id, (400, 300), (-200, -150));
            whole_canvas_in_view(&mut f);
            let before = window_frame(&mut f, &w);
            assert_eq!(
                (before.x_high - before.x_low, before.y_high - before.y_low),
                (410.0, frame_h),
                "precondition: {app_id} wears its chrome"
            );

            drag(&mut f, &[KEY_LEFTALT], (960.0, 540.0), &[to]);

            let after = window_frame(&mut f, &w);
            let flush = match edge {
                Edge::Left => after.x_low == LEFT,
                Edge::Right => after.x_high == RIGHT,
                Edge::Top => after.y_low == TOP,
                Edge::Bottom => after.y_high == BOTTOM,
            };
            assert!(
                flush && inside(&after),
                "{app_id} dragged {edge:?}: {after:?}"
            );
        }
    }
}

#[test]
fn a_finger_dragging_a_title_bar_stops_at_the_fence() {
    let mut f = fixture(CHROME);
    let w = window_at(&mut f, "ssd", (400, 300), (-200, -150));
    whole_canvas_in_view(&mut f);
    let on_bar = screen_of(&mut f, (0.0, -160.0));

    touch_down_screen_at(&mut f, on_bar.into(), 0, 1000);
    // Past the holdback, so the down has reached the title bar.
    std::thread::sleep(Duration::from_millis(80));
    f.pump(5);
    touch_motion_screen_at(&mut f, pt(0.0, on_bar.1), 0, 1100);
    touch_up(&mut f, 0);

    assert_eq!(window_frame(&mut f, &w).x_low, LEFT);
}

#[test]
fn a_dragged_stand_in_stops_at_the_fence_bar_and_all() {
    let mut f = fixture("");
    let sid =
        f.state()
            .insert_suspended_for_test(1, (-200, 1000), Size::from((400, 300)), "s", "S");
    let s = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    whole_canvas_in_view(&mut f);
    let on_it = screen_of(&mut f, (0.0, 1150.0));

    drag(&mut f, &[KEY_LEFTALT], on_it, &[(on_it.0, 1079.0)]);

    assert_eq!(frame(&mut f, &s).y_high, BOTTOM);
    f.state().dismiss_suspended(sid);
}

#[test]
fn a_snapped_cluster_stops_as_one() {
    let mut f = fixture("");
    let a = window_at(&mut f, "a", (400, 300), (-500, -150));
    let b = window_at(&mut f, "b", (400, 300), (-88, -150));
    whole_canvas_in_view(&mut f);

    let on_a = screen_of(&mut f, (-300.0, 0.0));
    drag(
        &mut f,
        &[KEY_LEFTALT, KEY_LEFTSHIFT],
        on_a,
        &[(1919.0, 540.0)],
    );

    assert_eq!(
        window_frame(&mut f, &b).x_high,
        RIGHT,
        "b stops on the edge"
    );
    assert_eq!(
        position(&mut f, &a).0,
        position(&mut f, &b).0 - 412.0,
        "and a stays snapped beside it"
    );
}

/// `b` lies outside, its right edge 22 px past the left edge, so the spot a
/// snap to it gives `a` sits 10 px past the left edge. Dragged toward the
/// edge, `a` snaps to `b` and the fence cuts the snap at the edge.
#[test]
fn a_snap_target_beyond_the_fence_ends_at_the_fence_and_the_snap_releases_as_always() {
    let mut f = fixture("");
    let a = window_at(&mut f, "a", (400, 300), (-1950, 0));
    window_at(&mut f, "b", (400, 300), (-2422, 0));
    park_view(&mut f, pt(-2460.0, -540.0), 1.0);
    f.state().update_output_from_camera();
    let mouse = FakeDevice::mouse();
    key_press(&mut f, KEY_LEFTALT);
    pointer_to_screen(&mut f, &mouse, pt(710.0, 690.0));
    press(&mut f, &mouse, BTN_LEFT);

    // 49 px left, still 1 px inside: within the snap distance of b.
    pointer_to_screen(&mut f, &mouse, pt(661.0, 690.0));
    assert_eq!(position(&mut f, &a).0, LEFT, "the snap ends at the fence");

    // 19 px back: inside the break force, so the snap holds.
    pointer_to_screen(&mut f, &mouse, pt(680.0, 690.0));
    assert_eq!(position(&mut f, &a).0, LEFT, "the snap holds");

    // 39 px back: past it, so the snap lets go and the window follows.
    pointer_to_screen(&mut f, &mouse, pt(700.0, 690.0));
    assert_eq!(position(&mut f, &a).0, -1960.0, "the snap released");

    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTALT);
}

#[test]
fn a_window_outside_comes_in_by_hand_and_goes_no_farther_out_and_nothing_else_moves_it() {
    let mut f = fixture("");
    let w = window_at(&mut f, "w", (400, 300), (-2700, -150));
    let other = window_at(&mut f, "o", (400, 300), (0, -150));
    whole_canvas_in_view(&mut f);

    for _ in 0..10 {
        f.state().tick_viewports(super::TICK);
    }
    tick_until_settled(&mut f);
    f.state().reload_config_from_contents(CANVAS);
    f.state().pending_mode_changes.clear();
    let on_other = screen_of(&mut f, (200.0, 0.0));
    drag(&mut f, &[KEY_LEFTALT], on_other, &[(0.0, 540.0)]);
    assert_eq!(
        window_frame(&mut f, &other).x_low,
        LEFT,
        "precondition: the other window was dragged to the edge"
    );
    assert_eq!(
        position(&mut f, &w),
        (-2700.0, -150.0),
        "frames, a reload and another window's drag leave it where it is"
    );

    // 400 px farther out and 100 down.
    drag(&mut f, &[KEY_LEFTALT], (335.0, 540.0), &[(235.0, 565.0)]);
    assert_eq!(
        position(&mut f, &w),
        (-2700.0, -50.0),
        "no farther out, and along the edge freely"
    );

    // 1000 px in.
    drag(&mut f, &[KEY_LEFTALT], (335.0, 565.0), &[(585.0, 565.0)]);
    assert_eq!(position(&mut f, &w), (-1700.0, -50.0), "in freely");
}

/// The second output shows the canvas's right edge at its x 500. A drag onto
/// it past the edge stops there; brought back inside, the window sits under
/// the cursor where it was grabbed.
#[test]
fn a_drag_onto_another_output_stops_at_the_fence_and_comes_back_under_the_cursor() {
    let mut f = Fixture::with_config(config(CANVAS));
    let first = f.add_output(1, (1920, 1080));
    let second = f.add_output(2, (1920, 1080));
    let w = window_at(&mut f, "w", (400, 300), (300, 300));
    for (output, camera) in [(&first, pt(0.0, 0.0)), (&second, pt(1500.0, 0.0))] {
        let mut os = output_state(output);
        os.camera = camera;
        os.camera_target = None;
        os.zoom = 1.0;
        os.zoom_target = None;
    }
    let mouse = FakeDevice::mouse();
    key_press(&mut f, KEY_LEFTALT);
    pointer_to_screen(&mut f, &mouse, pt(400.0, 400.0));
    press(&mut f, &mouse, BTN_LEFT);

    // Onto the second output's x 1500: canvas x 3000.
    pointer_relative_motion(&mut f, &mouse, pt(3020.0, 0.0));
    assert_eq!(
        f.state().active_output().as_ref(),
        Some(&second),
        "precondition: the cursor crossed"
    );
    assert_eq!(
        window_frame(&mut f, &w).x_high,
        RIGHT,
        "stopped at the edge"
    );

    // Back to canvas x 1600, grabbed 100 px in from the window's left.
    pointer_relative_motion(&mut f, &mouse, pt(-1400.0, 0.0));
    assert_eq!(position(&mut f, &w), (1500.0, 300.0), "under the cursor");

    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTALT);
}

#[test]
fn nudges_and_move_to_snap_stop_at_the_fence() {
    for action in [
        Action::NudgeWindow(Direction::Left),
        Action::MoveToSnap(Direction::Left),
    ] {
        let mut f = fixture("");
        let w = window_at(&mut f, "w", (400, 300), (-1990, -150));
        focus(&mut f, &w);
        park_view(&mut f, pt(-2100.0, -540.0), 1.0);

        f.state().execute_action(&action);
        assert_eq!(position(&mut f, &w), (LEFT, -150.0), "{action:?}");
        f.state().execute_action(&action);
        assert_eq!(position(&mut f, &w), (LEFT, -150.0), "{action:?} again");
    }
}

/// The window's left edge rides `outer_gap` (12) from the screen's edge: the
/// view follows where the fence stopped the window, not where the step aimed.
#[test]
fn move_to_snap_at_the_fence_takes_the_view_to_where_the_window_stopped() {
    let mut f = fixture("");
    let w = window_at(&mut f, "w", (400, 300), (-1990, -150));
    focus(&mut f, &w);
    park_view(&mut f, pt(-2002.0, -540.0), 1.0);

    f.state()
        .execute_action(&Action::MoveToSnap(Direction::Left));
    settle(&mut f);

    assert_eq!(position(&mut f, &w).0, LEFT, "precondition: the fence");
    assert_eq!(f.state().camera().x, LEFT - 12.0);
}

#[test]
fn send_to_an_output_whose_view_lies_outside_lands_on_the_nearest_inside_point() {
    let mut f = Fixture::with_config(config(CANVAS));
    f.add_output(1, (1920, 1080));
    let second = f.add_output(2, (1920, 1080));
    output_state(&second).camera = pt(-8000.0, -540.0);
    let w = window_at(&mut f, "w", (400, 300), (0, -150));
    focus(&mut f, &w);

    f.state()
        .execute_action(&Action::SendToOutput(Direction::Right));

    assert_eq!(position(&mut f, &w), (LEFT, -150.0));
}

fn msg_move(f: &mut Fixture, element: &StageWindow, to: (i64, i64)) -> Response {
    let id = f.state().stage.id_of(element).unwrap().0;
    dispatch(
        Request::Move {
            window: Some(WindowSelector::Id(id)),
            to: Some(to),
        },
        f.state(),
    )
    .unwrap()
}

/// Where `element` reads as a window-rule point, the convention `msg move`
/// replies in.
fn rule_point(f: &mut Fixture, element: &StageWindow) -> Response {
    let loc = f.state().stage.position_of(element).unwrap();
    let size = driftwm::stage::StageElement::size(element);
    let chrome = f.state().element_chrome(element);
    let (x, y) = content_to_rule(loc, size, chrome);
    Response::Position { x, y }
}

#[test]
fn msg_move_stops_at_the_fence_for_a_window_and_a_stand_in_and_replies_with_where_it_went() {
    let mut f = fixture("");
    let w = StageWindow::Client(window_at(&mut f, "w", (400, 300), (0, -150)));
    let sid = f
        .state()
        .insert_suspended_for_test(1, (0, 400), Size::from((400, 300)), "s", "S");
    let s = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());

    for element in [&w, &s] {
        let reply = msg_move(&mut f, element, (-3000, 0));
        assert_eq!(frame(&mut f, element).x_low, LEFT, "{element:?}");
        assert_eq!(reply, rule_point(&mut f, element), "{element:?}");
    }
    assert_eq!(
        msg_move(&mut f, &w, (-3000, 0)),
        Response::Position { x: -1800, y: 0 },
        "the reply is the frame's centre, 200 in from the edge"
    );

    f.state().dismiss_suspended(sid);
}

#[test]
fn move_to_bookmark_stops_at_the_fence_for_a_window_and_a_stand_in() {
    let mut f = fixture("[navigation.bookmarks]\n\"b\" = [-3000, 0]\n");
    let w = window_at(&mut f, "w", (400, 300), (0, -150));
    let sid = f
        .state()
        .insert_suspended_for_test(1, (0, 400), Size::from((400, 300)), "s", "S");
    let s = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());

    focus(&mut f, &w);
    f.state()
        .execute_action(&Action::MoveToBookmark("b".into()));
    assert_eq!(window_frame(&mut f, &w).x_low, LEFT, "the window");

    f.state().focus_and_raise_suspended(sid);
    f.state()
        .execute_action(&Action::MoveToBookmark("b".into()));
    assert_eq!(frame(&mut f, &s).x_low, LEFT, "the stand-in");

    f.state().dismiss_suspended(sid);
}

/// A move while the window still settles out of a fullscreen exit: the commit
/// that settles it keeps it at the fence, not on the point typed.
#[test]
fn msg_move_mid_settle_stays_at_the_fence_once_the_client_commits() {
    let mut f = fixture("");
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));
    let a = window_by_app_id(&mut f, "a").unwrap();
    f.client(id).window(&surface).set_fullscreen(None);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    f.client(id).window(&surface).unset_fullscreen();
    f.double_roundtrip(id);
    let key = server_surface(&a).id();
    assert!(
        f.state().pending_recenter.contains_key(&key),
        "precondition: a recenter is owed"
    );

    msg_move(&mut f, &StageWindow::Client(a.clone()), (-3000, 0));
    adopt_last_configure(&mut f, id, &surface);

    assert!(
        !f.state().pending_recenter.contains_key(&key),
        "precondition: the commit settled it"
    );
    assert_eq!(window_frame(&mut f, &a).x_low, LEFT);
}

#[test]
fn a_fixed_widget_goes_where_msg_move_tells_it_and_a_movable_one_stops_at_the_fence() {
    let mut f = fixture(
        "[[window_rules]]\napp_id = \"fixed\"\nwidget = true\n\n\
         [[window_rules]]\napp_id = \"movable\"\nwidget = \"movable\"\n",
    );
    let fixed = StageWindow::Client(window_at(&mut f, "fixed", (400, 300), (0, -150)));
    let movable = StageWindow::Client(window_at(&mut f, "movable", (400, 300), (0, 400)));

    assert_eq!(
        msg_move(&mut f, &fixed, (-3000, 0)),
        Response::Position { x: -3000, y: 0 }
    );
    assert_eq!(frame(&mut f, &fixed).x_low, -3200.0, "the fixed widget");
    msg_move(&mut f, &movable, (-3000, 0));
    assert_eq!(frame(&mut f, &movable).x_low, LEFT, "the movable widget");
}

/// Each placement mode, with the view far beyond the left edge.
#[test]
fn a_new_window_lands_inside_when_the_view_is_outside() {
    for placement in ["center", "cursor", "auto"] {
        let mut f = fixture(&format!("window_placement = \"{placement}\"\n"));
        park_view(&mut f, pt(-8000.0, -540.0), 1.0);
        f.state().update_output_from_camera();
        pointer_to_screen(&mut f, &FakeDevice::mouse(), pt(960.0, 540.0));

        let id = f.add_client();
        map_window(&mut f, id, "w", (400, 300));
        let w = window_by_app_id(&mut f, "w").unwrap();

        let r = window_frame(&mut f, &w);
        assert!(r.x_low == LEFT && inside(&r), "{placement}: {r:?}");
    }
}

/// The view's centre lies left of the focused window, flush with the left
/// edge, so auto placement looks there first.
#[test]
fn auto_placement_offers_no_slot_outside() {
    let mut f = fixture("");
    let a = window_at(&mut f, "a", (400, 300), (-2000, -150));
    focus(&mut f, &a);
    park_view(&mut f, pt(-3360.0, -540.0), 1.0);
    f.state().update_output_from_camera();

    let id = f.add_client();
    map_window(&mut f, id, "b", (400, 300));
    let b = window_by_app_id(&mut f, "b").unwrap();

    let (ra, rb) = (window_frame(&mut f, &a), window_frame(&mut f, &b));
    assert!(inside(&rb), "{rb:?}");
    assert!(
        driftwm::layout::cluster::adjacent_side(&ra, &rb, f.state().config.snap_gap).is_some(),
        "docked beside a: {ra:?}, {rb:?}"
    );
}

/// A window opened over a fullscreen one tucks in beside the place that window
/// comes back to, on its right first when that place is taller than wide; here
/// it is flush with the right edge, so on another side.
#[test]
fn a_window_opened_over_a_fullscreen_one_tucks_in_on_a_side_inside() {
    let mut f = fixture("");
    let id = f.add_client();
    let surface = map_window(&mut f, id, "fs", (300, 400));
    let fs = window_by_app_id(&mut f, "fs").unwrap();
    f.state()
        .map_window(StageWindow::Client(fs.clone()), (1700, -200), true);
    let home = window_frame(&mut f, &fs);
    f.client(id).window(&surface).set_fullscreen(None);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    assert!(
        f.state().is_window_fullscreen(&fs),
        "precondition: fullscreen"
    );

    let other = f.add_client();
    map_window(&mut f, other, "new", (400, 300));
    let new = window_by_app_id(&mut f, "new").unwrap();

    let r = window_frame(&mut f, &new);
    assert!(inside(&r), "{r:?}");
    assert!(
        driftwm::layout::cluster::adjacent_side(&home, &r, f.state().config.snap_gap).is_some(),
        "beside the fullscreen window's place: {home:?}, {r:?}"
    );
}

fn open(f: &mut Fixture, n: usize, size: (u16, u16)) -> Vec<Window> {
    let id = f.add_client();
    (0..n)
        .map(|i| {
            let app_id = format!("w{i}");
            map_window(f, id, &app_id, size);
            window_by_app_id(f, &app_id).unwrap()
        })
        .collect()
}

/// Centred on a view beyond the bottom-right corner, and on one that puts
/// the first window 60 px in from it: the cascade heads for the corner, turns
/// at the edges, and walks back past the windows it opened on the way.
#[test]
fn identical_windows_opened_at_a_corner_spread_out_inside() {
    for camera in [pt(2500.0, 1500.0), pt(780.0, 750.0)] {
        let mut f = fixture("window_placement = \"center\"\n");
        park_view(&mut f, camera, 1.0);
        f.state().update_output_from_camera();

        let windows = open(&mut f, 6, (400, 300));

        let spots: Vec<(f64, f64)> = windows.iter().map(|w| position(&mut f, w)).collect();
        for (i, w) in windows.iter().enumerate() {
            assert!(inside(&window_frame(&mut f, w)), "{i}: {spots:?}");
            for j in 0..i {
                let (a, b) = (spots[i], spots[j]);
                assert!(
                    (a.0 - b.0).abs() > 2.0 || (a.1 - b.1).abs() > 2.0,
                    "{camera:?}: {i} sits on {j}: {spots:?}"
                );
            }
        }
    }
}

/// Room for three spots a step apart on each axis: the cascade runs out of
/// free spots and still opens every window, inside.
#[test]
fn identical_windows_on_a_canvas_with_no_free_spot_left_still_open_inside() {
    let mut f = Fixture::with_config(config(
        "window_placement = \"center\"\n[canvas]\nsize = [450, 350]\n",
    ));
    f.add_output(1, (1920, 1080));

    for w in open(&mut f, 8, (400, 300)) {
        let r = window_frame(&mut f, &w);
        assert!(
            r.x_low >= -225.0 && r.x_high <= 225.0 && r.y_low >= -175.0 && r.y_high <= 175.0,
            "{r:?}"
        );
    }
}

#[test]
fn a_rule_position_outside_is_honoured() {
    let mut f = fixture("[[window_rules]]\napp_id = \"r\"\nposition = [-3000, 0]\n");

    let id = f.add_client();
    map_window(&mut f, id, "r", (400, 300));
    let r = window_by_app_id(&mut f, "r").unwrap();

    let want = rule_to_content(-3000, 0, Size::from((400, 300)), Chrome::NONE);
    assert_eq!(f.state().stage.position_of(&r), Some(want));
}

/// Map a `size` dialog of `parent` (on client `id`) and return it.
fn open_dialog(
    f: &mut Fixture,
    id: super::client::ClientId,
    parent: &wayland_client::protocol::wl_surface::WlSurface,
    size: (u16, u16),
) -> Window {
    let parent_toplevel = f.client(id).window(parent).xdg_toplevel.clone();
    let dialog = f.client(id).create_window();
    let surface = dialog.surface.clone();
    dialog.set_app_id("dialog");
    dialog.set_parent(Some(&parent_toplevel));
    dialog.commit();
    f.roundtrip(id);
    let dialog = f.client(id).window(&surface);
    dialog.set_size(size.0, size.1);
    dialog.attach_new_buffer();
    dialog.ack_last_and_commit();
    f.double_roundtrip(id);
    window_by_app_id(f, "dialog").unwrap()
}

/// Map the parent `p` at `size` with its content top-left at `at`; its client.
fn parent_at(
    f: &mut Fixture,
    size: (u16, u16),
    at: (i32, i32),
) -> (
    super::client::ClientId,
    wayland_client::protocol::wl_surface::WlSurface,
) {
    let id = f.add_client();
    let surface = map_window(f, id, "p", size);
    let p = window_by_app_id(f, "p").unwrap();
    f.state().map_window(StageWindow::Client(p), at, true);
    (id, surface)
}

#[test]
fn a_dialog_of_a_window_outside_opens_on_it() {
    let mut f = fixture("");
    let (id, parent) = parent_at(&mut f, (400, 300), (-3000, -150));

    let dialog = open_dialog(&mut f, id, &parent, (300, 200));

    assert_eq!(position(&mut f, &dialog), (-2950.0, -100.0));
}

#[test]
fn a_dialog_wider_than_its_parent_at_the_fence_opens_inside() {
    let mut f = fixture("");
    let (id, parent) = parent_at(&mut f, (400, 300), (-2000, -150));

    let dialog = open_dialog(&mut f, id, &parent, (600, 200));

    assert_eq!(position(&mut f, &dialog), (LEFT, -100.0));
}

/// `a` grows into `n`, snapped to its right. Re-placed beside `n`, the slot to
/// its left, where it came from, now reaches past the left edge.
#[test]
fn a_grown_window_reflows_into_a_slot_inside() {
    let mut f = fixture("");
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (800, 600));
    let a = window_by_app_id(&mut f, "a").unwrap();
    f.state()
        .map_window(StageWindow::Client(a.clone()), (-1900, -300), false);
    f.state()
        .refresh_stable_snap_rect(&StageWindow::Client(a.clone()));
    window_at(&mut f, "n", (300, 400), (-1088, -300));
    park_view(&mut f, pt(-2400.0, -540.0), 1.0);
    f.state().update_output_from_camera();

    let grown = f.client(id).window(&surface);
    grown.set_size(1000, 600);
    grown.attach_new_buffer();
    grown.commit();
    f.double_roundtrip(id);

    assert_ne!(
        position(&mut f, &a),
        (-1900.0, -300.0),
        "precondition: it reflowed"
    );
    assert!(
        inside(&window_frame(&mut f, &a)),
        "{:?}",
        window_frame(&mut f, &a)
    );
}

#[test]
fn a_window_larger_than_the_canvas_keeps_its_top_left_on_the_canvas_top_left() {
    let mut f = Fixture::with_config(config(
        "window_placement = \"center\"\n[canvas]\nsize = [500, 400]\n",
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "big", (600, 500));
    let big = window_by_app_id(&mut f, "big").unwrap();
    assert_eq!(position(&mut f, &big), (-250.0, -200.0), "it opens there");
    settle(&mut f);

    let on_it = screen_of(&mut f, (50.0, 50.0));
    drag(
        &mut f,
        &[KEY_LEFTALT],
        on_it,
        &[(on_it.0 + 100.0, on_it.1 + 100.0)],
    );

    assert_eq!(position(&mut f, &big), (-250.0, -200.0), "a drag keeps it");
}

#[test]
fn with_no_size_or_a_box_round_the_windows_a_drag_goes_past_where_a_fence_would_stop_it() {
    for toml in ["", "[canvas]\nsize = \"windows\"\n"] {
        let mut f = Fixture::with_config(config(toml));
        f.add_output(1, (1920, 1080));
        let w = window_at(&mut f, "w", (400, 300), (-200, -150));
        whole_canvas_in_view(&mut f);

        drag(&mut f, &[KEY_LEFTALT], (960.0, 540.0), &[(0.0, 540.0)]);

        assert_eq!(position(&mut f, &w), (-4040.0, -150.0), "{toml:?}");
    }
}

/// A window `w` in a view far beyond the left edge, and its client.
fn window_in_a_view_outside(
    f: &mut Fixture,
) -> (
    super::client::ClientId,
    wayland_client::protocol::wl_surface::WlSurface,
    Window,
) {
    let id = f.add_client();
    let surface = map_window(f, id, "w", (400, 300));
    let w = window_by_app_id(f, "w").unwrap();
    f.state()
        .map_window(StageWindow::Client(w.clone()), (-7500, -150), true);
    focus(f, &w);
    park_view(f, pt(-8000.0, -540.0), 1.0);
    f.state().update_output_from_camera();
    (id, surface, w)
}

#[test]
fn a_pinned_window_is_left_alone_by_its_drag_its_sync_and_its_unpin() {
    let mut f = fixture("");
    let (_, _, w) = window_in_a_view_outside(&mut f);
    f.state().execute_action(&Action::TogglePinToScreen);
    assert!(f.state().is_pinned(&w), "precondition: pinned");

    drag(&mut f, &[KEY_LEFTALT], (700.0, 540.0), &[(300.0, 540.0)]);
    f.state().tick_viewports(super::TICK);
    assert_eq!(
        position(&mut f, &w),
        (-7900.0, -150.0),
        "dragged and synced"
    );

    f.state().execute_action(&Action::TogglePinToScreen);
    assert_eq!(position(&mut f, &w), (-7900.0, -150.0), "unpinned");
}

/// Suspend `w` and let its client close; the stand-in's frame.
fn suspend(
    f: &mut Fixture,
    (id, surface, w): (
        super::client::ClientId,
        wayland_client::protocol::wl_surface::WlSurface,
        Window,
    ),
) -> SnapRect {
    f.state().suspend_window(&w, None);
    f.client(id).window(&surface).destroy();
    f.roundtrip(id);
    f.dispatch();
    let s = f
        .state()
        .stage
        .windows()
        .find_map(|e| e.suspended().cloned())
        .expect("a stand-in");
    let r = frame(f, &StageWindow::Suspended(s.clone()));
    f.state().dismiss_suspended(s.id);
    r
}

#[test]
fn suspending_a_window_outside_leaves_its_stand_in_there() {
    for pinned in [false, true] {
        let tmp = TempDir::new();
        let mut f = fixture("");
        inject_cache(&mut f, &tmp, &["w"]);
        let window = window_in_a_view_outside(&mut f);
        if pinned {
            f.state().execute_action(&Action::TogglePinToScreen);
        }

        let r = suspend(&mut f, window);

        assert_eq!(r.x_low, -7500.0, "pinned: {pinned}: {r:?}");
    }
}

#[test]
fn a_fullscreen_window_outside_parks_and_restores_there() {
    let mut f = fixture("");
    let (_, _, w) = window_in_a_view_outside(&mut f);

    f.state().enter_fullscreen(&w, None);
    assert_eq!(
        position(&mut f, &w),
        (-8000.0, -540.0),
        "parked on the view"
    );

    f.state().exit_fullscreen();
    assert_eq!(position(&mut f, &w), (-7500.0, -150.0), "restored");
}

#[test]
fn leaving_fit_or_fill_puts_a_window_outside_back_there() {
    for fill in [false, true] {
        let mut f = fixture("");
        let (id, surface, w) = window_in_a_view_outside(&mut f);

        if fill {
            f.state().fill_window(&w);
        } else {
            f.state().fit_window(&w);
        }
        f.double_roundtrip(id);
        adopt_last_configure(&mut f, id, &surface);
        assert_ne!(
            position(&mut f, &w),
            (-7500.0, -150.0),
            "precondition: fill {fill} moved it"
        );
        if fill {
            f.state().unfill_window(&w);
        } else {
            f.state().unfit_window(&w);
        }
        f.double_roundtrip(id);
        adopt_last_configure(&mut f, id, &surface);

        assert_eq!(position(&mut f, &w), (-7500.0, -150.0), "fill: {fill}");
    }
}

#[test]
fn a_stand_in_restored_outside_stays_there() {
    let tmp = TempDir::new();
    let path = tmp.path().join("session.json");
    let entry = SessionEntry {
        id: 1,
        app_id: "s".into(),
        desktop_id: "s.desktop".into(),
        display_name: "S".into(),
        position: [-7000, 0],
        size: [400, 300],
        origin: Origin::Explicit,
        csd: false,
        focused: false,
        relaunch_command: None,
        relaunch_label: None,
    };
    let envelope = SessionEnvelope {
        version: session::VERSION,
        bookmarks: BTreeMap::new(),
        saved_at: 0,
        entries: vec![entry],
        outputs: BTreeMap::new(),
    };
    session::write(&path, &envelope, false).unwrap();
    let mut f = Fixture::with_config(config(&format!(
        "[session]\nrestore_windows = true\n{CANVAS}"
    )));
    f.add_output(1, (1920, 1080));
    f.state().session_store.path = Some(path);

    f.state().load_session();

    let s = f
        .state()
        .stage
        .windows()
        .find_map(|e| e.suspended().cloned())
        .expect("restored");
    let r = frame(&mut f, &StageWindow::Suspended(s.clone()));
    assert!(r.x_high < LEFT, "{r:?}");
    f.state().dismiss_suspended(s.id);
}

#[test]
fn a_relaunched_window_takes_the_place_of_its_stand_in_outside() {
    let tmp = TempDir::new();
    let mut f = fixture("");
    inject_cache(&mut f, &tmp, &["myapp"]);
    let sid = f.state().insert_suspended_for_test(
        1,
        (-7000, 0),
        Size::from((600, 400)),
        "myapp",
        "myapp",
    );
    f.state().relaunch_suspended(sid);
    let token = f.state().pending_relaunch_token_for_test(sid).unwrap();

    let id = f.add_client();
    let surface = begin_window(&mut f, id, "myapp");
    present_token(&mut f, id, &surface, token);
    finish_window(&mut f, id, &surface, (300, 200));

    let adopted = window_by_app_id(&mut f, "myapp").unwrap();
    assert_eq!(position(&mut f, &adopted), (-7000.0, 0.0));
}

#[test]
fn a_client_growing_at_the_fence_grows_past_it() {
    let mut f = fixture("");
    let id = f.add_client();
    let surface = map_window(&mut f, id, "w", (400, 300));
    let w = window_by_app_id(&mut f, "w").unwrap();
    f.state()
        .map_window(StageWindow::Client(w.clone()), (1600, -150), true);

    let grown = f.client(id).window(&surface);
    grown.set_size(600, 300);
    grown.attach_new_buffer();
    grown.commit();
    f.double_roundtrip(id);

    assert_eq!(position(&mut f, &w), (1600.0, -150.0));
    assert_eq!(window_frame(&mut f, &w).x_high, 2200.0);
}

#[test]
fn a_canvas_layer_outside_stays_there() {
    let mut f = fixture("[[window_rules]]\napp_id = \"panel\"\nposition = [-3000, 0]\n");
    let id = f.add_client();

    map_top_layer(&mut f, id, "panel", (200, 100), None);

    let layer = f.state().canvas_layers.first().expect("a canvas layer");
    assert_eq!(layer.position, Some(CanvasLoc::from((-3100, -50))));
}
