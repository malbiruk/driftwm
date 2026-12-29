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
use driftwm::config::{Action, BTN_LEFT, BTN_RIGHT, DecorationMode, Direction};
use driftwm::layout::snap::SnapRect;
use driftwm::session::{self, Origin, SessionEntry, SessionEnvelope};
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::ClientId;
use super::input_backend::{
    FakeDevice, click, key_press, key_release, pointer_relative_motion, pointer_to_screen, press,
    release, touch_down_screen_at, touch_motion_screen_at, touch_up,
};
use super::real::TempDir;
use super::relaunch::{begin_window, finish_window, inject_cache, present_token};
use super::{
    Fixture, ack_but_keep_size, adopt_last_configure, config, last_configured, map_top_layer,
    map_window, map_window_with_limits, park_view, server_surface, settle, tick_until_settled,
    window_by_app_id,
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
pub(super) fn drag(f: &mut Fixture, keys: &[u32], from: (f64, f64), path: &[(f64, f64)]) {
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
    for placement in ["center", "auto"] {
        let mut f = Fixture::with_config(config(&format!(
            "window_placement = \"{placement}\"\n[canvas]\nsize = [450, 350]\n",
        )));
        f.add_output(1, (1920, 1080));

        for w in open(&mut f, 8, (400, 300)) {
            let r = window_frame(&mut f, &w);
            assert!(
                r.x_low >= -225.0 && r.x_high <= 225.0 && r.y_low >= -175.0 && r.y_high <= 175.0,
                "{placement}: {r:?}"
            );
        }
    }
}

/// The middle of the view lies on a window near the bottom edge, below its own
/// middle: the new one would go below it, outside.
#[test]
fn on_a_canvas_with_a_border_the_slot_beside_the_window_there_is_inside() {
    let mut f = fixture(CHROME);
    let a = window_at(&mut f, "a", (400, 300), (0, 1100));
    park_view(&mut f, pt(-760.0, 760.0), 1.0);
    f.state().update_output_from_camera();
    click(&mut f, &FakeDevice::mouse(), pt(-700.0, 800.0), BTN_LEFT);

    let id = f.add_client();
    map_window(&mut f, id, "ssd", (400, 300));
    let new = window_by_app_id(&mut f, "ssd").unwrap();

    let (a, new) = (window_frame(&mut f, &a), window_frame(&mut f, &new));
    assert!(inside(&new), "{new:?}");
    let gap = f.state().config.snap_gap;
    assert!(
        !new.overlaps(&a) && driftwm::layout::cluster::adjacent_side(&a, &new, gap).is_some(),
        "beside it: {a:?}, {new:?}"
    );
}

/// `a` has no room above, below and to its left on the canvas, and `b` to its
/// right.
#[test]
fn on_a_canvas_with_a_border_a_window_with_no_slot_opens_on_top_inside() {
    let mut f = Fixture::with_config(config("[canvas]\nsize = [1400, 500]\n"));
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "b", (400, 300), (-160, -150));
    let a = window_at(&mut f, "a", (400, 300), (-600, -150));
    focus(&mut f, &a);
    park_view(&mut f, pt(-1360.0, -540.0), 1.0);
    f.state().update_output_from_camera();

    let id = f.add_client();
    map_window(&mut f, id, "new", (400, 300));
    let new = window_by_app_id(&mut f, "new").unwrap();

    assert_eq!(position(&mut f, &new), (-575.0, -125.0));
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

/// `a` grows into `n`, snapped to its right, in a cluster beyond the left
/// edge: every slot beside it lies outside, and it reflows to where it goes
/// with no size.
#[test]
fn a_grown_window_in_a_cluster_outside_reflows_as_with_no_size() {
    let reflowed = |toml: &str| {
        let mut f = Fixture::with_config(config(toml));
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        let surface = map_window(&mut f, id, "a", (800, 600));
        let a = window_by_app_id(&mut f, "a").unwrap();
        f.state()
            .map_window(StageWindow::Client(a.clone()), (-3900, -300), false);
        f.state()
            .refresh_stable_snap_rect(&StageWindow::Client(a.clone()));
        window_at(&mut f, "n", (300, 400), (-3088, -300));
        park_view(&mut f, pt(-4400.0, -540.0), 1.0);
        f.state().update_output_from_camera();

        let grown = f.client(id).window(&surface);
        grown.set_size(1000, 600);
        grown.attach_new_buffer();
        grown.commit();
        f.double_roundtrip(id);
        position(&mut f, &a)
    };

    let free = reflowed("");
    assert_ne!(free, (-3900.0, -300.0), "precondition: it reflows");
    assert_eq!(reflowed(CANVAS), free);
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
    let mut f = fixture("[[layer_rules]]\nnamespace = \"panel\"\nposition = [-3000, 0]\n");
    let id = f.add_client();

    map_top_layer(&mut f, id, "panel", (200, 100), None);

    let layer = f.state().canvas_layers.first().expect("a canvas layer");
    assert_eq!(layer.position, Some(CanvasLoc::from((-3100, -50))));
}

#[test]
fn a_new_window_waits_for_its_first_commit_at_the_middle_of_a_view_outside() {
    let mut f = fixture("");
    park_view(&mut f, pt(-8000.0, -540.0), 1.0);
    f.state().update_output_from_camera();

    let id = f.add_client();
    begin_window(&mut f, id, "w");

    let w = window_by_app_id(&mut f, "w").unwrap();
    assert_eq!(position(&mut f, &w), (-7040.0, 0.0));
}

/// A client window `app_id` of `size` with its content top-left at `at`.
fn client_at(
    f: &mut Fixture,
    app_id: &str,
    size: (u16, u16),
    at: (i32, i32),
) -> (ClientId, WlSurface, Window) {
    let id = f.add_client();
    let surface = map_window(f, id, app_id, size);
    let w = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(w.clone()), at, true);
    (id, surface, w)
}

/// Alt+right pressed at screen `at`: a resize of the window's nearest edge,
/// carrying its snap cluster.
fn resize_press(f: &mut Fixture, at: (f64, f64)) -> FakeDevice {
    let mouse = FakeDevice::mouse();
    key_press(f, KEY_LEFTALT);
    pointer_to_screen(f, &mouse, at.into());
    press(f, &mouse, BTN_RIGHT);
    mouse
}

/// Run `op`, and let the client answer a configure it sends, if it sends one:
/// acking a configure twice is a protocol error. One with no size leaves the
/// client the size it has.
fn and_adopt(
    f: &mut Fixture,
    (id, surface): (ClientId, &WlSurface),
    op: impl FnOnce(&mut Fixture),
) {
    let configures = f.client(id).window(surface).configures_received.len();
    op(f);
    f.double_roundtrip(id);
    let received = &f.client(id).window(surface).configures_received;
    if received.len() > configures {
        if received.last().unwrap().1.size == (0, 0) {
            ack_but_keep_size(f, id, surface);
        } else {
            adopt_last_configure(f, id, surface);
        }
    }
}

/// The resize's pointer moved to screen `to`.
fn resize_to(f: &mut Fixture, mouse: &FakeDevice, client: (ClientId, &WlSurface), to: (f64, f64)) {
    and_adopt(f, client, |f| pointer_to_screen(f, mouse, to.into()));
}

fn resize_release(f: &mut Fixture, mouse: &FakeDevice, client: (ClientId, &WlSurface)) {
    and_adopt(f, client, |f| {
        release(f, mouse, BTN_RIGHT);
        key_release(f, KEY_LEFTALT);
    });
}

fn resize_drag(
    f: &mut Fixture,
    client: (ClientId, &WlSurface),
    from: (f64, f64),
    path: &[(f64, f64)],
) {
    let mouse = resize_press(f, from);
    for &to in path {
        resize_to(f, &mouse, client, to);
    }
    resize_release(f, &mouse, client);
}

/// The 400x300 window wears a title bar of 25 and a border of 5; each grab
/// lands in the middle of the third of it nearest the edge.
#[test]
fn a_resize_stops_at_each_edge_and_the_opposite_edge_stays() {
    for (grab, to, edge) in [
        ((150.0, 0.0), (1919.0, 540.0), Edge::Right),
        ((-150.0, 0.0), (0.0, 540.0), Edge::Left),
        ((0.0, -100.0), (960.0, 0.0), Edge::Top),
        ((0.0, 100.0), (960.0, 1079.0), Edge::Bottom),
    ] {
        let mut f = fixture(CHROME);
        let (id, surface, w) = client_at(&mut f, "ssd", (400, 300), (-200, -150));
        whole_canvas_in_view(&mut f);
        let before = window_frame(&mut f, &w);
        let from = screen_of(&mut f, grab);
        let halfway = ((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);

        resize_drag(&mut f, (id, &surface), from, &[halfway, to, to]);

        let after = window_frame(&mut f, &w);
        let (flush, opposite) = match edge {
            Edge::Left => (after.x_low == LEFT, after.x_high == before.x_high),
            Edge::Right => (after.x_high == RIGHT, after.x_low == before.x_low),
            Edge::Top => (after.y_low == TOP, after.y_high == before.y_high),
            Edge::Bottom => (after.y_high == BOTTOM, after.y_low == before.y_low),
        };
        assert!(
            flush && opposite && inside(&after),
            "{edge:?}: {before:?} -> {after:?}"
        );
    }
}

/// Its left edge starts 100 px outside. Grabbed there, it goes no farther
/// out, comes in, and from there goes no farther back out than the edge.
#[test]
fn a_window_outside_resized_from_its_outer_edge_comes_in_and_goes_no_farther_out() {
    let mut f = fixture("");
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (-2100, -150));
    park_view(&mut f, pt(-2400.0, -540.0), 1.0);
    f.state().update_output_from_camera();
    let client = (id, &surface);
    let mouse = resize_press(&mut f, (350.0, 540.0));

    resize_to(&mut f, &mouse, client, (250.0, 540.0));
    assert_eq!(window_frame(&mut f, &w).x_low, -2100.0, "no farther out");
    resize_to(&mut f, &mouse, client, (500.0, 540.0));
    assert_eq!(window_frame(&mut f, &w).x_low, -1950.0, "in freely");
    resize_to(&mut f, &mouse, client, (250.0, 540.0));
    assert_eq!(
        window_frame(&mut f, &w).x_low,
        LEFT,
        "back out to the edge only"
    );

    resize_release(&mut f, &mouse, client);
    assert_eq!(
        window_frame(&mut f, &w).x_high,
        -1700.0,
        "the right edge never moved"
    );
}

/// Dragged by its right edge, the window's width drives and its height
/// follows the ratio downward: near the bottom edge the height stops first,
/// near the right edge the width.
#[test]
fn a_locked_aspect_ratio_stops_on_both_axes() {
    for (at, grab, size) in [
        ((-200, 1000), (150.0, 1150.0), (667, 500)),
        ((1500, -150), (1850.0, 0.0), (500, 375)),
    ] {
        let mut f = fixture("[[window_rules]]\napp_id = \"r\"\npreserve_aspect_ratio = true\n");
        let (id, surface, w) = client_at(&mut f, "r", (400, 300), at);
        whole_canvas_in_view(&mut f);
        let from = screen_of(&mut f, grab);

        resize_drag(&mut f, (id, &surface), from, &[(1919.0, from.1)]);

        assert_eq!(last_configured(&mut f, id, &surface), size, "at {at:?}");
        assert!(inside(&window_frame(&mut f, &w)), "at {at:?}");
    }
}

/// A client asking for at least `min_w` px of width while it has 400, its
/// content top-left at `at`.
fn under_its_minimum(
    f: &mut Fixture,
    app_id: &str,
    min_w: i32,
    at: (i32, i32),
) -> (ClientId, WlSurface, Window) {
    let id = f.add_client();
    let surface = map_window_with_limits(f, id, app_id, (400, 300), (min_w, 0), (0, 0));
    let w = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(w.clone()), at, true);
    (id, surface, w)
}

/// The right edge has 100 px of room for a drag, and 50 for a `msg resize`
/// to 600 px around the centre.
#[test]
fn a_minimum_size_wins_over_the_fence() {
    let mut f = fixture("");
    let (id, surface, _) = under_its_minimum(&mut f, "m", 600, (1500, -150));
    park_view(&mut f, pt(1000.0, -540.0), 1.0);
    f.state().update_output_from_camera();

    resize_drag(&mut f, (id, &surface), (850.0, 540.0), &[(950.0, 540.0)]);
    assert_eq!(last_configured(&mut f, id, &surface), (600, 300), "a drag");

    let (_, _, w) = under_its_minimum(&mut f, "k", 600, (1550, 400));
    assert_eq!(
        msg_resize(&mut f, &StageWindow::Client(w), (600, 300)),
        Response::Size {
            width: 600,
            height: 300
        },
        "msg resize"
    );
}

/// As below, with `a` asking for at least 450 px: every size it may take
/// pushes `c` out, so it keeps the size it had.
#[test]
fn a_resize_with_no_size_its_push_fits_keeps_the_size_it_had() {
    let mut f = fixture("");
    let (id, surface, a) = under_its_minimum(&mut f, "a", 450, (1088, -150));
    let b = window_at(&mut f, "b", (400, 300), (1500, -150));
    let c = window_at(&mut f, "c", (70, 300), (1930, -150));
    window_at(&mut f, "d", (600, 300), (1400, 162));
    park_view(&mut f, pt(1000.0, -540.0), 1.0);
    f.state().update_output_from_camera();

    resize_drag(&mut f, (id, &surface), (450.0, 540.0), &[(750.0, 540.0)]);

    assert_eq!(size(&a), (400, 300));
    assert_eq!(position(&mut f, &b), (1500.0, -150.0));
    assert_eq!(position(&mut f, &c), (1930.0, -150.0));
}

/// As above by the bottom-right corner, 100 px down as well: the width keeps
/// what it had, and the height, which nothing blocks, follows the pointer and
/// pushes `d` down.
#[test]
fn a_corner_resize_whose_width_has_no_room_still_follows_the_pointer_down() {
    let mut f = fixture("");
    let (id, surface, a) = under_its_minimum(&mut f, "a", 450, (1088, -150));
    let b = window_at(&mut f, "b", (400, 300), (1500, -150));
    let c = window_at(&mut f, "c", (70, 300), (1930, -150));
    let d = window_at(&mut f, "d", (600, 300), (1400, 162));
    park_view(&mut f, pt(1000.0, -540.0), 1.0);
    f.state().update_output_from_camera();

    resize_drag(&mut f, (id, &surface), (450.0, 660.0), &[(750.0, 760.0)]);

    assert_eq!(size(&a), (400, 400));
    assert_eq!(position(&mut f, &b), (1500.0, -150.0));
    assert_eq!(position(&mut f, &c), (1930.0, -150.0));
    assert_eq!(position(&mut f, &d), (1400.0, 262.0));
}

/// `n` is docked right of `a` in a cluster beyond the left edge. Shrinking
/// `a` from the right would pull `n` farther out, so the width holds; by the
/// bottom-right corner the height still follows the pointer.
#[test]
fn a_shrink_that_would_pull_a_neighbour_farther_out_holds_the_width_only() {
    let shrink = |toml: &str, from: (f64, f64), to: (f64, f64)| {
        let mut f = Fixture::with_config(config(toml));
        f.add_output(1, (1920, 1080));
        let (id, surface, a) = client_at(&mut f, "a", (400, 300), (-3000, -150));
        let n = window_at(&mut f, "n", (400, 300), (-2588, -150));
        park_view(&mut f, pt(-3400.0, -540.0), 1.0);
        f.state().update_output_from_camera();

        resize_drag(&mut f, (id, &surface), from, &[to]);
        (size(&a), position(&mut f, &n))
    };
    for (from, to, want) in [
        ((750.0, 540.0), (650.0, 540.0), (400, 300)),
        ((750.0, 660.0), (650.0, 760.0), (400, 400)),
    ] {
        assert_eq!(
            shrink("", from, to).1,
            (-2688.0, -150.0),
            "precondition: with no size it pulls n"
        );
        assert_eq!(
            shrink(CANVAS, from, to),
            (want, (-2588.0, -150.0)),
            "from {from:?}"
        );
    }
}

/// `b` is docked right of `a`, 100 px from the right edge. `c`, 30 px past
/// `b`, is too far to be docked to it and joins the cluster only through `d`
/// beneath them all, so growing `a` moves `c` only once `b` comes within the
/// gap of it, 18 px on. Asked to grow 300 px, `a` grows 18; shrunk back to 5
/// px, it takes `b` along and leaves `c`.
#[test]
fn a_resize_whose_push_would_leave_the_canvas_stops_growing_and_leaves_no_bond() {
    let mut f = fixture("");
    let (id, surface, a) = client_at(&mut f, "a", (400, 300), (1088, -150));
    let b = window_at(&mut f, "b", (400, 300), (1500, -150));
    let c = window_at(&mut f, "c", (70, 300), (1930, -150));
    let d = window_at(&mut f, "d", (600, 300), (1400, 162));
    park_view(&mut f, pt(1000.0, -540.0), 1.0);
    f.state().update_output_from_camera();
    let client = (id, &surface);
    let mouse = resize_press(&mut f, (450.0, 540.0));

    resize_to(&mut f, &mouse, client, (750.0, 540.0));
    assert_eq!(last_configured(&mut f, id, &surface), (418, 300));
    assert_eq!(position(&mut f, &b), (1518.0, -150.0), "b pushed 18 px");
    for w in [&a, &b, &c, &d] {
        assert!(
            inside(&window_frame(&mut f, w)),
            "{:?}",
            window_frame(&mut f, w)
        );
    }

    resize_to(&mut f, &mouse, client, (455.0, 540.0));
    resize_release(&mut f, &mouse, client);
    assert_eq!(last_configured(&mut f, id, &surface), (405, 300));
    assert_eq!(position(&mut f, &b), (1505.0, -150.0), "b followed a back");
    assert_eq!(
        position(&mut f, &c),
        (1930.0, -150.0),
        "c never moved, so no refused size bonded it to b"
    );
}

/// What the active output shows, as a canvas rect.
fn view(f: &mut Fixture) -> SnapRect {
    let (camera, zoom) = (f.state().camera(), f.state().zoom());
    SnapRect {
        x_low: camera.x,
        x_high: camera.x + 1920.0 / zoom,
        y_low: camera.y,
        y_high: camera.y + 1080.0 / zoom,
    }
}

/// Run `op` on `w`, let the client take what it is asked for and the view and
/// the windows land.
fn and_settle(f: &mut Fixture, client: (ClientId, &WlSurface), op: impl FnOnce(&mut Fixture)) {
    and_adopt(f, client, op);
    // A fit holds its pan until the window's own animation lets it go.
    tick_until_settled(f);
    settle(f);
}

fn fit(f: &mut Fixture, client: (ClientId, &WlSurface), w: &Window, snapped: bool) {
    and_settle(f, client, |f| {
        if snapped {
            f.state().fit_window_snapped(w);
        } else {
            f.state().fit_window(w);
        }
    });
}

fn unfit(f: &mut Fixture, client: (ClientId, &WlSurface), w: &Window, snapped: bool) {
    and_settle(f, client, |f| {
        if snapped {
            f.state().unfit_window_snapped(w);
        } else {
            f.state().unfit_window(w);
        }
    });
}

fn size(w: &Window) -> (i32, i32) {
    let size = w.geometry().size;
    (size.w, size.h)
}

/// 100 px from the left edge, a fit centred on the window would reach 660 px
/// past it.
#[test]
fn a_fit_near_the_border_lies_inside_fills_the_view_and_unfits_to_its_place() {
    for snapped in [false, true] {
        let mut f = fixture("");
        let (id, surface, w) = client_at(&mut f, "w", (400, 300), (-1900, -150));
        let client = (id, &surface);

        fit(&mut f, client, &w, snapped);
        let (fitted, shown) = (window_frame(&mut f, &w), view(&mut f));
        assert_eq!(
            (fitted.x_low, fitted.y_low, fitted.x_high, fitted.y_high),
            (shown.x_low, shown.y_low, shown.x_high, shown.y_high),
            "snapped {snapped}: the window fills the view"
        );
        assert!(
            fitted.x_low == LEFT && inside(&shown),
            "snapped {snapped}: at the edge, the view on the canvas: {shown:?}"
        );

        unfit(&mut f, client, &w, snapped);
        assert_eq!(position(&mut f, &w), (-1900.0, -150.0), "snapped {snapped}");
        assert_eq!(size(&w), (400, 300), "snapped {snapped}");
        assert!(inside(&view(&mut f)), "snapped {snapped}: the view stays");
    }
}

#[test]
fn a_fit_near_the_border_unfits_to_its_place_through_a_fullscreen() {
    let mut f = fixture("");
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (-1900, -150));
    let client = (id, &surface);
    fit(&mut f, client, &w, false);

    and_settle(&mut f, client, |f| f.state().enter_fullscreen(&w, None));
    and_settle(&mut f, client, |f| f.state().exit_fullscreen());
    assert_eq!(
        window_frame(&mut f, &w).x_low,
        LEFT,
        "precondition: fit again after the fullscreen"
    );
    unfit(&mut f, client, &w, false);

    assert_eq!(position(&mut f, &w), (-1900.0, -150.0));
}

/// A maximize request on a window already fit, as an app may send.
#[test]
fn a_second_fit_near_the_border_keeps_the_first_ones_shift() {
    let mut f = fixture("");
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (-1900, -150));
    let client = (id, &surface);
    fit(&mut f, client, &w, false);

    and_settle(&mut f, client, |f| f.state().decoration_fit(&w));
    unfit(&mut f, client, &w, false);

    assert_eq!(position(&mut f, &w), (-1900.0, -150.0));
}

#[test]
fn a_fitted_window_moved_by_hand_unfits_moved_by_as_much() {
    let mut f = fixture("");
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (-1900, -150));
    let client = (id, &surface);
    fit(&mut f, client, &w, false);
    let fitted = position(&mut f, &w);

    drag(&mut f, &[KEY_LEFTALT], (960.0, 540.0), &[(1060.0, 540.0)]);
    assert!(
        position(&mut f, &w) == (fitted.0 + 100.0, fitted.1) && f.state().stage.is_fit(&w),
        "precondition: moved 100 px, still fit"
    );
    unfit(&mut f, client, &w, false);

    assert_eq!(position(&mut f, &w), (-1800.0, -150.0));
}

/// Fill takes a fit window's pre-fit size: it has to take the fit's shift
/// with it, or the unfill comes back 660 px off.
#[test]
fn a_fill_of_a_window_fitted_near_the_border_unfills_to_its_place_before_the_fit() {
    let mut f = fixture("");
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (-1900, -150));
    let client = (id, &surface);
    fit(&mut f, client, &w, false);
    park_view(&mut f, pt(-2000.0, -540.0), 0.5);

    and_settle(&mut f, client, |f| f.state().fill_window(&w));
    and_settle(&mut f, client, |f| f.state().unfill_window(&w));

    assert_eq!(position(&mut f, &w), (-1900.0, -150.0));
}

#[test]
fn a_fit_of_a_window_outside_the_canvas_is_centred_on_it_as_always() {
    let mut f = fixture("");
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (-3000, -150));
    let client = (id, &surface);

    fit(&mut f, client, &w, false);
    assert_eq!(position(&mut f, &w), (-3760.0, -540.0));

    unfit(&mut f, client, &w, false);
    assert_eq!(position(&mut f, &w), (-3000.0, -150.0));
}

#[test]
fn on_a_canvas_the_size_of_the_screen_a_fit_covers_exactly_the_canvas() {
    let mut f = Fixture::with_config(config("[canvas]\nsize = [1920, 1080]\n"));
    f.add_output(1, (1920, 1080));
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (-900, -500));

    fit(&mut f, (id, &surface), &w, false);

    let r = window_frame(&mut f, &w);
    assert_eq!(
        (r.x_low, r.y_low, r.x_high, r.y_high),
        (-960.0, -540.0, 960.0, 540.0)
    );
    assert_eq!(f.state().camera(), pt(-960.0, -540.0));
}

/// The view reaches 500 px past the left edge; the fill keeps `outer_gap` (12)
/// from the view's other edges and goes flush to the canvas's.
#[test]
fn a_fill_of_a_window_outside_the_canvas_fills_the_view_as_always() {
    let mut f = fixture("");
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (-2450, -150));
    park_view(&mut f, pt(-2500.0, -540.0), 1.0);

    and_settle(&mut f, (id, &surface), |f| f.state().fill_window(&w));

    let r = window_frame(&mut f, &w);
    assert_eq!(
        (r.x_low, r.y_low, r.x_high, r.y_high),
        (-2488.0, -528.0, -592.0, 528.0)
    );
}

#[test]
fn fill_stops_at_the_border_and_unfills_inside() {
    let mut f = fixture("");
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (-1900, -150));
    park_view(&mut f, pt(-2500.0, -540.0), 1.0);
    let client = (id, &surface);

    and_settle(&mut f, client, |f| f.state().fill_window(&w));
    let r = window_frame(&mut f, &w);
    assert_eq!(
        (r.x_low, r.y_low, r.x_high, r.y_high),
        (LEFT, -528.0, -592.0, 528.0)
    );

    and_settle(&mut f, client, |f| f.state().unfill_window(&w));
    assert_eq!(position(&mut f, &w), (-1900.0, -150.0));
    assert_eq!(size(&w), (400, 300));
}

/// `n` docked right of `p`. Fitted at `p_at`, the fit reaches `n`'s far edge
/// past the canvas's right edge (no room) or not (room).
fn snapped_pair(f: &mut Fixture, p_at: (i32, i32)) -> (ClientId, WlSurface, Window, Window) {
    let (id, surface, p) = client_at(f, "p", (400, 300), p_at);
    let n = window_at(f, "n", (400, 300), (p_at.0 + 412, p_at.1));
    (id, surface, p, n)
}

#[test]
fn a_snapped_fit_whose_neighbour_has_no_room_pushes_nobody_and_its_exit_moves_nobody() {
    let mut f = fixture("");
    let (id, surface, p, n) = snapped_pair(&mut f, (1000, -150));
    let client = (id, &surface);

    fit(&mut f, client, &p, true);
    assert_eq!(
        window_frame(&mut f, &p).x_high,
        RIGHT,
        "precondition: fit at the edge"
    );
    assert_eq!(
        position(&mut f, &n),
        (1412.0, -150.0),
        "n is covered, not pushed"
    );
    assert!(f.state().stage.fit_push(&p).is_none(), "no push recorded");
    let cached = f
        .state()
        .stable_snap_rects
        .get(&server_surface(&p).id())
        .map(|r| r.x_high);
    assert_ne!(
        cached,
        Some(RIGHT),
        "the fitted rect is not p's snap identity"
    );

    unfit(&mut f, client, &p, true);
    assert_eq!(position(&mut f, &p), (1000.0, -150.0));
    assert_eq!(position(&mut f, &n), (1412.0, -150.0));
}

/// Near the left edge, so the fit is moved inside too, and the exit has to take
/// that back before it measures how far `n` comes home.
#[test]
fn a_snapped_fit_with_room_pushes_and_its_exit_releases_as_always() {
    let mut f = fixture("");
    let (id, surface, p, n) = snapped_pair(&mut f, (-1900, -150));
    let client = (id, &surface);

    fit(&mut f, client, &p, true);
    assert_eq!(
        window_frame(&mut f, &p).x_low,
        LEFT,
        "precondition: moved inside"
    );
    assert_eq!(position(&mut f, &n), (-68.0, -150.0), "pushed past the fit");
    assert!(f.state().stage.fit_push(&p).is_some());

    unfit(&mut f, client, &p, true);
    assert_eq!(position(&mut f, &p), (-1900.0, -150.0));
    assert_eq!(position(&mut f, &n), (-1488.0, -150.0));
}

/// `w` opened with no title bar, docked under `n`; toggled to a server-side
/// bar, its frame grows 25 px upward into `n`.
#[test]
fn a_decoration_toggle_pushes_its_neighbour_only_when_it_has_room() {
    for (n_y, pushed_to) in [(-1500, -1500.0), (-1000, -1025.0)] {
        let mut f = fixture("[[window_rules]]\napp_id = \"w\"\ndecoration = \"minimal\"\n");
        let n = window_at(&mut f, "n", (400, 300), (0, n_y));
        let w = window_at(&mut f, "w", (400, 300), (0, n_y + 312));
        focus(&mut f, &w);

        f.state()
            .execute_action(&Action::ToggleDecoration(DecorationMode::Server));

        assert_eq!(
            f.state().element_chrome(&w).bar,
            25,
            "precondition: the toggle took"
        );
        assert_eq!(position(&mut f, &w), (0.0, f64::from(n_y + 312)));
        assert_eq!(position(&mut f, &n), (0.0, pushed_to), "n at {n_y}");
    }
}

#[test]
fn a_title_bar_a_toggle_adds_to_a_window_flush_with_the_top_is_left_hanging_out() {
    let mut f = fixture("[[window_rules]]\napp_id = \"w\"\ndecoration = \"minimal\"\n");
    let w = window_at(&mut f, "w", (400, 300), (0, -1500));
    focus(&mut f, &w);

    f.state()
        .execute_action(&Action::ToggleDecoration(DecorationMode::Server));

    assert_eq!(position(&mut f, &w), (0.0, -1500.0));
    assert_eq!(window_frame(&mut f, &w).y_low, TOP - 25.0);
}

fn msg_resize(f: &mut Fixture, element: &StageWindow, to: (i32, i32)) -> Response {
    let id = f.state().stage.id_of(element).unwrap().0;
    dispatch(
        Request::Resize {
            window: Some(WindowSelector::Id(id)),
            to: Some(to),
        },
        f.state(),
    )
    .unwrap()
}

/// Each grown from 400 to 800 px wide around its centre, 100 px from the
/// right edge: the left edge goes out 200 px, the right edge 100.
#[test]
fn msg_resize_stops_at_the_fence_for_a_window_and_a_stand_in_and_replies_with_the_size_given() {
    let mut f = fixture("");
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (1500, -150));
    let w = StageWindow::Client(w);
    let sid = f
        .state()
        .insert_suspended_for_test(1, (1500, 400), Size::from((400, 300)), "s", "S");
    let s = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());

    for element in [&w, &s] {
        let before = frame(&mut f, element);
        let height = (before.y_high - before.y_low) as i32;

        let mut reply = None;
        and_adopt(&mut f, (id, &surface), |f| {
            reply = Some(msg_resize(f, element, (800, height)));
        });
        let reply = reply.unwrap();

        let after = frame(&mut f, element);
        assert_eq!((after.x_low, after.x_high), (1300.0, RIGHT), "{element:?}");
        assert_eq!(reply, Response::Size { width: 700, height }, "{element:?}");
    }

    f.state().dismiss_suspended(sid);
}

/// Each window 10 px from the edge it grows toward.
#[test]
fn grow_keys_stop_at_the_fence_on_every_side() {
    for (dir, at, edge) in [
        (Direction::Right, (1590, -150), Edge::Right),
        (Direction::Left, (-1990, -150), Edge::Left),
        (Direction::Up, (-200, -1490), Edge::Top),
        (Direction::Down, (-200, 1190), Edge::Bottom),
    ] {
        let mut f = fixture("");
        let (id, surface, w) = client_at(&mut f, "w", (400, 300), at);
        focus(&mut f, &w);
        park_view(&mut f, pt(-960.0, -540.0), 1.0);

        f.state().execute_action(&Action::GrowWindow(dir));
        f.double_roundtrip(id);
        adopt_last_configure(&mut f, id, &surface);

        let r = window_frame(&mut f, &w);
        let flush = match edge {
            Edge::Left => r.x_low == LEFT,
            Edge::Right => r.x_high == RIGHT,
            Edge::Top => r.y_low == TOP,
            Edge::Bottom => r.y_high == BOTTOM,
        };
        assert!(flush && inside(&r), "{edge:?}: {r:?}");
        assert_eq!(
            size(&w),
            if matches!(edge, Edge::Left | Edge::Right) {
                (410, 300)
            } else {
                (400, 310)
            },
            "{edge:?}"
        );
    }
}

#[test]
fn shrink_keys_at_the_fence_pull_the_edge_in_as_always() {
    let mut f = fixture("");
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (1600, -150));
    focus(&mut f, &w);
    park_view(&mut f, pt(-960.0, -540.0), 1.0);

    f.state()
        .execute_action(&Action::ShrinkWindow(Direction::Right));
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);

    assert_eq!(size(&w), (380, 300));
    assert_eq!(position(&mut f, &w), (1600.0, -150.0));
}

/// The view reaches past the right edge, so the next stop, `outer_gap` short
/// of the view's edge, lies outside.
#[test]
fn resize_to_snap_stops_at_the_fence() {
    let mut f = fixture("");
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (1500, -150));
    focus(&mut f, &w);
    park_view(&mut f, pt(1000.0, -540.0), 1.0);
    f.state().update_output_from_camera();

    f.state()
        .execute_action(&Action::ResizeToSnap(Direction::Right));

    assert_eq!(last_configured(&mut f, id, &surface), (500, 300));
}

/// `n` is docked on `a`'s far side, 100 px from the edge: asked to grow 300
/// px toward it, `a` grows 100 and `n` stops flush with the edge.
#[test]
fn a_resize_push_stops_at_the_left_and_at_the_top_edge() {
    for (edge, n_at, a_at, camera, from, to) in [
        (
            Edge::Left,
            (-1900, -150),
            (-1488, -150),
            pt(-2400.0, -540.0),
            (950.0, 540.0),
            (650.0, 540.0),
        ),
        (
            Edge::Top,
            (-200, -1400),
            (-200, -1088),
            pt(-960.0, -1700.0),
            (960.0, 660.0),
            (960.0, 360.0),
        ),
    ] {
        let mut f = fixture("");
        let n = window_at(&mut f, "n", (400, 300), n_at);
        let (id, surface, a) = client_at(&mut f, "a", (400, 300), a_at);
        park_view(&mut f, camera, 1.0);
        f.state().update_output_from_camera();

        resize_drag(&mut f, (id, &surface), from, &[to]);

        let (r, n_frame) = (window_frame(&mut f, &a), window_frame(&mut f, &n));
        match edge {
            Edge::Left => {
                assert_eq!((r.x_low, r.x_high), (-1588.0, -1088.0), "{edge:?}");
                assert_eq!(n_frame.x_low, LEFT, "{edge:?}");
            }
            _ => {
                assert_eq!((r.y_low, r.y_high), (-1188.0, -788.0), "{edge:?}");
                assert_eq!(n_frame.y_low, TOP, "{edge:?}");
            }
        }
    }
}

/// A navigation flies to a bookmark beyond the left edge while a bare cursor
/// rests at the left edge of the screen: the edge-pan takes no step farther
/// out, and the flight lands where it was going.
#[test]
fn edge_pan_during_a_navigation_landing_outside_leaves_its_landing() {
    let mut f = fixture(
        "[navigation.edge_pan]\ncursor_pan = true\ncursor_zone = 200.0\n\
         [navigation.bookmarks]\n\"b\" = [-3000, 0]\n",
    );
    pointer_to_screen(&mut f, &FakeDevice::mouse(), pt(0.0, 540.0));
    f.state().execute_action(&Action::GoToBookmark("b".into()));
    let landing = f.state().landing_view();

    for _ in 0..30 {
        f.state().refresh_cursor_edge_pan();
        f.state().tick_viewports(super::TICK);
        if f.state().zoom_target().is_some() {
            assert_eq!(f.state().landing_view(), landing);
        }
    }
    settle(&mut f);
    assert_eq!(f.state().viewport_center_canvas(), pt(-3000.0, 0.0));
}

/// Its client grew it from 400 to 600 px wide 100 px from the right edge, so
/// its right edge lies 200 px past it.
fn grown_past_the_right_edge(f: &mut Fixture) -> (ClientId, WlSurface, Window) {
    let (id, surface, w) = client_at(f, "w", (400, 300), (1600, -150));
    let grown = f.client(id).window(&surface);
    grown.set_size(600, 300);
    grown.attach_new_buffer();
    grown.commit();
    f.double_roundtrip(id);
    assert_eq!(window_frame(f, &w).x_high, 2200.0, "precondition");
    (id, surface, w)
}

#[test]
fn msg_resize_of_a_window_grown_past_the_edge_holds_its_outer_edge() {
    let mut f = fixture("");
    let (id, surface, w) = grown_past_the_right_edge(&mut f);

    and_adopt(&mut f, (id, &surface), |f| {
        msg_resize(f, &StageWindow::Client(w.clone()), (800, 400));
    });

    let r = window_frame(&mut f, &w);
    assert_eq!((r.x_low, r.x_high), (1500.0, 2200.0), "{r:?}");
    assert_eq!((r.y_low, r.y_high), (-200.0, 200.0), "{r:?}");
}

#[test]
fn grow_keys_on_a_window_grown_past_the_edge_hold_its_outer_edge() {
    for (dir, want) in [
        (Direction::Right, (1600.0, 2200.0)),
        (Direction::Left, (1580.0, 2200.0)),
    ] {
        let mut f = fixture("");
        let (id, surface, w) = grown_past_the_right_edge(&mut f);
        focus(&mut f, &w);
        park_view(&mut f, pt(1000.0, -540.0), 1.0);

        and_adopt(&mut f, (id, &surface), |f| {
            f.state().execute_action(&Action::GrowWindow(dir.clone()));
        });

        let r = window_frame(&mut f, &w);
        assert_eq!((r.x_low, r.x_high), want, "{dir:?}");
    }
}

/// A reload shrinks the canvas to x ±1000 while a drag holds the window at
/// x 1210: nothing moves at the reload, the drag goes no farther out, and
/// comes back in freely.
#[test]
fn a_reload_that_shrinks_the_canvas_mid_drag_fences_the_next_motion() {
    let mut f = fixture("");
    let w = window_at(&mut f, "w", (400, 300), (1200, -150));
    park_view(&mut f, pt(500.0, -540.0), 1.0);
    f.state().update_output_from_camera();
    let mouse = FakeDevice::mouse();
    key_press(&mut f, KEY_LEFTALT);
    pointer_to_screen(&mut f, &mouse, pt(900.0, 540.0));
    press(&mut f, &mouse, BTN_LEFT);
    pointer_to_screen(&mut f, &mouse, pt(910.0, 540.0));
    assert_eq!(position(&mut f, &w), (1210.0, -150.0), "precondition");

    f.state()
        .reload_config_from_contents("[canvas]\nsize = [2000, 1500]\n");
    f.state().pending_mode_changes.clear();
    f.pump(1);
    assert_eq!(position(&mut f, &w), (1210.0, -150.0), "at the reload");

    pointer_to_screen(&mut f, &mouse, pt(1010.0, 540.0));
    assert_eq!(position(&mut f, &w), (1210.0, -150.0), "no farther out");
    pointer_to_screen(&mut f, &mouse, pt(700.0, 540.0));
    assert_eq!(position(&mut f, &w), (1000.0, -150.0), "in freely");

    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTALT);
}

/// As above for a resize by the right edge, which the drag holds at x 1610.
#[test]
fn a_reload_that_shrinks_the_canvas_mid_resize_fences_the_next_motion() {
    let mut f = fixture("");
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (1200, -150));
    park_view(&mut f, pt(500.0, -540.0), 1.0);
    f.state().update_output_from_camera();
    let client = (id, &surface);
    let mouse = resize_press(&mut f, (1050.0, 540.0));
    resize_to(&mut f, &mouse, client, (1060.0, 540.0));
    assert_eq!(window_frame(&mut f, &w).x_high, 1610.0, "precondition");

    f.state()
        .reload_config_from_contents("[canvas]\nsize = [2000, 1500]\n");
    f.state().pending_mode_changes.clear();
    f.pump(1);
    assert_eq!(window_frame(&mut f, &w).x_high, 1610.0, "at the reload");

    resize_to(&mut f, &mouse, client, (1160.0, 540.0));
    assert_eq!(window_frame(&mut f, &w).x_high, 1610.0, "no farther out");
    resize_to(&mut f, &mouse, client, (950.0, 540.0));
    assert_eq!(window_frame(&mut f, &w).x_high, 1500.0, "in freely");

    resize_release(&mut f, &mouse, client);
}

/// A bookmark at rule point (500, 200).
const BOOKMARK: &str = "[navigation.bookmarks]\n\"b\" = [500, 200]\n";

/// Fitted 100 px from the left edge of the canvas under `toml`, put somewhere
/// by `op`, and unfitted: where it comes back. A second output's view lies on
/// the canvas.
fn fitted_put_and_unfitted(toml: &str, op: impl FnOnce(&mut Fixture, &Window)) -> (f64, f64) {
    let mut f = Fixture::with_config(config(&format!("{toml}{BOOKMARK}")));
    f.add_output(1, (1920, 1080));
    let second = f.add_output(2, (1920, 1080));
    output_state(&second).camera = pt(0.0, -540.0);
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (-1900, -150));
    let client = (id, &surface);
    focus(&mut f, &w);
    fit(&mut f, client, &w, false);

    and_settle(&mut f, client, |f| op(f, &w));
    unfit(&mut f, client, &w, false);

    assert_eq!(size(&w), (400, 300), "{toml:?}");
    position(&mut f, &w)
}

/// A place it is told to go voids the place the fit's shift would bring it
/// back to: each unfits centred where it went, as with no size.
fn unfits_where_it_was_put(op: fn(&mut Fixture, &Window), want: (f64, f64)) {
    assert_eq!(fitted_put_and_unfitted("", op), want, "no size");
    assert_eq!(fitted_put_and_unfitted(CANVAS, op), want, "a fixed size");
}

#[test]
fn a_window_fitted_near_the_border_and_sent_to_another_output_unfits_centred_there() {
    unfits_where_it_was_put(
        |f, _| {
            f.state()
                .execute_action(&Action::SendToOutput(Direction::Right))
        },
        (760.0, -150.0),
    );
}

#[test]
fn a_window_fitted_near_the_border_and_moved_to_a_point_unfits_centred_on_it() {
    unfits_where_it_was_put(
        |f, w| {
            msg_move(f, &StageWindow::Client(w.clone()), (500, 200));
        },
        (300.0, -350.0),
    );
}

#[test]
fn a_window_fitted_near_the_border_and_moved_to_a_bookmark_unfits_centred_on_it() {
    unfits_where_it_was_put(
        |f, _| {
            f.state()
                .execute_action(&Action::MoveToBookmark("b".into()))
        },
        (300.0, -350.0),
    );
}

/// Pinned, sent to the other output and unpinned there: a place it was told
/// to go, as with no size.
#[test]
fn a_window_fitted_near_the_border_pinned_and_sent_to_another_output_unfits_as_with_no_size() {
    let op = |f: &mut Fixture, _: &Window| {
        for action in [
            Action::TogglePinToScreen,
            Action::SendToOutput(Direction::Right),
            Action::TogglePinToScreen,
        ] {
            f.state().execute_action(&action);
        }
    };
    let free = fitted_put_and_unfitted("", op);
    assert_eq!(fitted_put_and_unfitted(CANVAS, op), free);
}

/// The toggle's push on `n`, flush with the top, was refused; closing `w`
/// then moves nobody.
#[test]
fn closing_a_window_whose_decoration_push_was_refused_moves_nobody() {
    let mut f = fixture("[[window_rules]]\napp_id = \"w\"\ndecoration = \"minimal\"\n");
    let n = window_at(&mut f, "n", (400, 300), (0, -1500));
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (0, -1188));
    focus(&mut f, &w);
    f.state()
        .execute_action(&Action::ToggleDecoration(DecorationMode::Server));
    assert_eq!(
        position(&mut f, &n),
        (0.0, -1500.0),
        "precondition: refused"
    );

    f.client(id).window(&surface).destroy();
    f.roundtrip(id);
    settle(&mut f);

    assert!(
        f.state().stage.position_of(&w).is_none(),
        "precondition: closed"
    );
    assert_eq!(position(&mut f, &n), (0.0, -1500.0));
}

const WINDOWS: &str = "[canvas]\nsize = \"windows\"\n";

/// `a` near the box's left border, with `b` far right holding the box open.
fn near_the_box_border(f: &mut Fixture) -> (ClientId, WlSurface, Window) {
    let made = client_at(f, "a", (400, 300), (-1900, -150));
    window_at(f, "b", (400, 300), (3000, -150));
    park_view(f, pt(-2500.0, -540.0), 1.0);
    f.state().update_output_from_camera();
    made
}

/// The frames a grow key, a fit and its unfit, a fill and a new window give
/// under `toml`.
fn writers_near_the_border(toml: &str) -> Vec<[f64; 4]> {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    let (id, surface, a) = near_the_box_border(&mut f);
    let client = (id, &surface);
    focus(&mut f, &a);
    let mut frames = Vec::new();

    and_adopt(&mut f, client, |f| {
        f.state()
            .execute_action(&Action::GrowWindow(Direction::Left))
    });
    frames.push(window_frame(&mut f, &a));
    fit(&mut f, client, &a, false);
    frames.push(window_frame(&mut f, &a));
    unfit(&mut f, client, &a, false);
    frames.push(window_frame(&mut f, &a));
    park_view(&mut f, pt(-2500.0, -540.0), 1.0);
    and_settle(&mut f, client, |f| f.state().fill_window(&a));
    frames.push(window_frame(&mut f, &a));
    let other = f.add_client();
    map_window(&mut f, other, "new", (400, 300));
    let new = window_by_app_id(&mut f, "new").unwrap();
    frames.push(window_frame(&mut f, &new));
    frames
        .iter()
        .map(|r| [r.x_low, r.y_low, r.x_high, r.y_high])
        .collect()
}

#[test]
fn under_the_windows_box_writers_near_its_border_do_what_they_do_with_no_size() {
    let free = writers_near_the_border("");
    assert_eq!(writers_near_the_border(WINDOWS), free);
}

/// Five identical windows opened at the middle of the view, and a fit and
/// unfit 100 px from where the canvas's left edge would be, with no
/// `[canvas]` section: the cascade steps a title bar down and right, and the
/// fit is centred on the window.
#[test]
fn with_no_size_the_cascade_and_a_fit_near_where_a_border_would_be_are_unchanged() {
    let mut f = Fixture::with_config(config("window_placement = \"center\"\n"));
    f.add_output(1, (1920, 1080));
    let spots: Vec<(f64, f64)> = open(&mut f, 5, (400, 300))
        .iter()
        .map(|w| position(&mut f, w))
        .collect();
    assert_eq!(
        spots,
        [
            (-200.0, -150.0),
            (-175.0, -125.0),
            (-150.0, -100.0),
            (-125.0, -75.0),
            (-100.0, -50.0)
        ]
    );

    let mut f = Fixture::with_config(config(""));
    f.add_output(1, (1920, 1080));
    let (id, surface, w) = client_at(&mut f, "w", (400, 300), (-1900, -150));
    let client = (id, &surface);
    fit(&mut f, client, &w, false);
    let r = window_frame(&mut f, &w);
    assert_eq!(
        (r.x_low, r.y_low, r.x_high, r.y_high),
        (-2660.0, -540.0, -740.0, 540.0)
    );
    unfit(&mut f, client, &w, false);
    assert_eq!(position(&mut f, &w), (-1900.0, -150.0));
    assert_eq!(size(&w), (400, 300));
}

/// The parent straddles the left edge: the dialog opens centred on it,
/// reaching past the edge.
#[test]
fn a_dialog_of_a_window_straddling_the_edge_opens_centred_on_it() {
    let mut f = fixture("");
    let (id, parent) = parent_at(&mut f, (400, 300), (-2100, -150));

    let dialog = open_dialog(&mut f, id, &parent, (300, 200));

    assert_eq!(position(&mut f, &dialog), (-2050.0, -100.0));
}

/// On a canvas with no room beside the fullscreen window's place, the window
/// parked below that place is held inside, over most of it.
#[test]
fn a_window_opened_over_a_fullscreen_one_with_no_room_beside_it_is_held_inside() {
    let mut f = Fixture::with_config(config("[canvas]\nsize = [450, 350]\n"));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "fs", (400, 300));
    let fs = window_by_app_id(&mut f, "fs").unwrap();
    f.state()
        .map_window(StageWindow::Client(fs.clone()), (-200, -150), true);
    f.client(id).window(&surface).set_fullscreen(None);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    assert!(f.state().is_window_fullscreen(&fs), "precondition");

    let other = f.add_client();
    map_window(&mut f, other, "new", (400, 300));
    let new = window_by_app_id(&mut f, "new").unwrap();

    let r = window_frame(&mut f, &new);
    assert_eq!(
        (r.x_low, r.y_low, r.x_high, r.y_high),
        (-200.0, -125.0, 200.0, 175.0)
    );
}
