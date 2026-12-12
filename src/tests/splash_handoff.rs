//! The splash hand-off: a window nobody has touched since it was placed (a
//! splash screen, for all anything can tell) is young, and while one leads its
//! app, the app's next windows anchor where it did instead of on it.
//!
//! Most scenarios share one layout, at zoom 1 on a 1920×1080 output: W, another
//! app's 400×300 window, sits at the canvas origin with the focus; the app's
//! 800×600 splash S docks on W's right and takes the focus, and the camera lands
//! on it. With the camera there an anchor on S picks S's far side for a 400×300
//! window, so docking against W tells the hand-off apart from a chain off S.

use std::time::Duration;

use driftwm::config::{BTN_LEFT, Config};
use driftwm::layout::cluster::adjacent_side;
use driftwm::layout::snap::SnapRect;
use driftwm::window_ext::WindowExt;
use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};
use wayland_client::Proxy;
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;

use crate::ipc::dispatch;
use crate::ipc::protocol::Request;
use crate::state::StageWindow;

use super::client::ClientId;
use super::input_backend::{
    FakeDevice, click, key_press, key_release, pointer_to, touch_down, touch_up,
    trackpad_pinch_begin, trackpad_pinch_end, wheel_notch_down,
};
use super::real::TempDir;
use super::relaunch::{begin_window, client_close, finish_window, inject_cache, present_token};
use super::{Fixture, config, keyboard_focus, map_window, park_view, server_surface, settle};

const SPLASH: (u16, u16) = (800, 600);
const MAIN: (u16, u16) = (400, 300);
const KEY_A: u32 = 30;

/// The server window behind `surface`, one of `app_id`'s.
fn window_of(f: &mut Fixture, app_id: &str, surface: &ClientSurface) -> Window {
    let id = surface.id().protocol_id();
    f.state()
        .stage
        .windows()
        .filter_map(|w| w.client())
        .find(|w| {
            w.app_id_or_class().as_deref() == Some(app_id)
                && server_surface(w).id().protocol_id() == id
        })
        .cloned()
        .expect("mapped")
}

/// Open `app_id`'s next window on client `cid`, mapped and placed.
fn open(f: &mut Fixture, cid: ClientId, app_id: &str, size: (u16, u16)) -> (Window, ClientSurface) {
    let surface = map_window(f, cid, app_id, size);
    (window_of(f, app_id, &surface), surface)
}

/// A window of `app_id` on a client of its own, seated at `pos`.
fn place(f: &mut Fixture, app_id: &str, size: (u16, u16), pos: (i32, i32)) -> Window {
    let cid = f.add_client();
    let (window, _) = open(f, cid, app_id, size);
    f.state()
        .map_window(StageWindow::Client(window.clone()), pos, false);
    window
}

/// The camera on the canvas origin and `window` focused: the user working in it.
fn focus_at_origin(f: &mut Fixture, window: &Window) {
    park_view(f, Point::from((0.0, 0.0)), 1.0);
    f.state()
        .raise_and_focus(window, SERIAL_COUNTER.next_serial());
}

struct Launch {
    w: Window,
    app: ClientId,
    s: Window,
    s_surface: ClientSurface,
}

/// W focused at the origin, then the app's splash S: it docks on W's right,
/// takes the focus, and the camera lands on it.
fn launch(f: &mut Fixture) -> Launch {
    f.add_output(1, (1920, 1080));
    let w = place(f, "w", MAIN, (0, 0));
    focus_at_origin(f, &w);
    let app = f.add_client();
    let (s, s_surface) = open(f, app, "app", SPLASH);
    settle(f);
    Launch {
        w,
        app,
        s,
        s_surface,
    }
}

fn frame(f: &mut Fixture, window: &Window) -> SnapRect {
    f.state()
        .visual_frame_rect(&StageWindow::Client(window.clone()))
        .expect("on the canvas")
}

fn center(f: &mut Fixture, window: &Window) -> Point<f64, Logical> {
    let r = frame(f, window);
    Point::from(((r.x_low + r.x_high) / 2.0, (r.y_low + r.y_high) / 2.0))
}

/// `a` docks gap-adjacent to `b` on some side.
fn adjacent(f: &mut Fixture, a: &Window, b: &Window) -> bool {
    let (a, b) = (frame(f, a), frame(f, b));
    adjacent_side(&a, &b, f.state().config.snap_gap).is_some()
}

fn overlaps(f: &mut Fixture, a: &Window, b: &Window) -> bool {
    let (a, b) = (frame(f, a), frame(f, b));
    a.x_low < b.x_high && b.x_low < a.x_high && a.y_low < b.y_high && b.y_low < a.y_high
}

/// `m` chained off S on S's far side, the place an anchor on S gives it.
fn assert_chained_off_splash(f: &mut Fixture, l: &Launch, m: &Window, why: &str) {
    let at = frame(f, m);
    assert!(adjacent(f, m, &l.s), "{why}: M docks on S (M at {at:?})");
    assert!(!adjacent(f, m, &l.w), "{why}: not against W (M at {at:?})");
}

/// Test 1. The splash S took the focus, so it is the main window's snapshot; the
/// main window still lands against W, beside the splash.
#[test]
fn main_window_docks_where_the_splash_docked() {
    let mut f = Fixture::new();
    let l = launch(&mut f);

    let (m, _) = open(&mut f, l.app, "app", MAIN);

    let at = frame(&mut f, &m);
    assert!(
        adjacent(&mut f, &m, &l.w),
        "M docks against W (M at {at:?})"
    );
    assert!(
        !overlaps(&mut f, &m, &l.s),
        "without covering the splash (M at {at:?})"
    );
}

/// Test 2. The point of test 1: once the splash closes, the main window is left
/// against W, not floating where the splash's far side was.
#[test]
fn main_window_stays_against_w_once_the_splash_closes() {
    let mut f = Fixture::new();
    let l = launch(&mut f);
    let (m, _) = open(&mut f, l.app, "app", MAIN);

    client_close(&mut f, l.app, &l.s_surface);
    settle(&mut f);

    let at = frame(&mut f, &m);
    assert!(
        adjacent(&mut f, &m, &l.w),
        "M docks against W (M at {at:?})"
    );
}

/// Test 3. A splash the user acted on is a window like any other, so the next
/// window chains off it.
fn after_touching_the_splash(f: &mut Fixture, touch: impl FnOnce(&mut Fixture, &Launch)) {
    let l = launch(f);
    touch(f, &l);
    let (m, _) = open(f, l.app, "app", MAIN);
    assert_chained_off_splash(f, &l, &m, "a touched splash anchors its app's next window");
}

#[test]
fn a_click_on_the_splash_touches_it() {
    after_touching_the_splash(&mut Fixture::new(), |f, l| {
        let at = center(f, &l.s);
        click(f, &FakeDevice::mouse(), at, BTN_LEFT);
    });
}

#[test]
fn a_key_press_in_the_splash_touches_it() {
    after_touching_the_splash(&mut Fixture::new(), |f, _| {
        key_press(f, KEY_A);
        key_release(f, KEY_A);
    });
}

#[test]
fn a_scroll_over_the_splash_touches_it() {
    after_touching_the_splash(&mut Fixture::new(), |f, l| {
        let mouse = FakeDevice::mouse();
        let at = center(f, &l.s);
        pointer_to(f, &mouse, at);
        wheel_notch_down(f, &mouse);
    });
}

#[test]
fn a_finger_on_the_splash_touches_it() {
    after_touching_the_splash(&mut Fixture::new(), |f, l| {
        let at = center(f, &l.s);
        touch_down(f, at, 0);
        touch_up(f, 0);
    });
}

/// The pinch begins and ends without spreading, so its action never fires: only
/// the begin of a gesture bound on the window is left to count.
#[test]
fn an_on_window_gesture_on_the_splash_touches_it() {
    let cfg = config(
        r#"
[gestures.on-window]
"4-finger-pinch-out" = "center-window"
"#,
    );
    after_touching_the_splash(&mut Fixture::with_config(cfg), |f, l| {
        let at = center(f, &l.s);
        pointer_to(f, &FakeDevice::mouse(), at);
        trackpad_pinch_begin(f, 4);
        trackpad_pinch_end(f);
    });
}

#[test]
fn an_ipc_verb_on_the_splash_touches_it() {
    after_touching_the_splash(&mut Fixture::new(), |f, _| {
        let request = Request::Opacity {
            window: None,
            value: Some(1.0),
        };
        dispatch(request, f.state()).unwrap();
    });
}

/// Test 4. Past the grace the splash counts as the app's real window.
#[test]
fn a_splash_past_the_grace_anchors_like_any_window() {
    let mut f = Fixture::new();
    let l = launch(&mut f);
    f.state()
        .age_young_window_for_test(&l.s, Duration::from_secs(31));

    let (m, _) = open(&mut f, l.app, "app", MAIN);

    assert_chained_off_splash(&mut f, &l, &m, "an old splash anchors as today");
}

/// Test 5. Only the app's own windows pass the splash by.
#[test]
fn another_apps_window_docks_on_a_young_splash() {
    let mut f = Fixture::new();
    let l = launch(&mut f);
    let other = f.add_client();

    let (x, _) = open(&mut f, other, "x", MAIN);

    assert_chained_off_splash(&mut f, &l, &x, "another app's window anchors as today");
}

/// Test 6. The main window leads its app as the splash did, so a third window of
/// the burst anchors on W too, around the two before it.
#[test]
fn a_third_window_of_the_burst_docks_against_w_too() {
    let mut f = Fixture::new();
    let l = launch(&mut f);
    let (m, _) = open(&mut f, l.app, "app", MAIN);

    let (t, _) = open(&mut f, l.app, "app", MAIN);

    let at = frame(&mut f, &t);
    assert!(
        adjacent(&mut f, &t, &l.w),
        "T docks against W (T at {at:?})"
    );
    assert!(
        !overlaps(&mut f, &t, &l.s),
        "T leaves S clear (T at {at:?})"
    );
    assert!(!overlaps(&mut f, &t, &m), "T leaves M clear (T at {at:?})");
}

/// Test 7. W panned mostly out of view no longer anchors anything, and the
/// window the camera is on is the right neighbour: the main window docks on S.
#[test]
fn a_splash_whose_anchor_left_the_view_anchors_as_today() {
    let mut f = Fixture::new();
    let l = launch(&mut f);
    // A quarter of W stays on screen, under the third auto placement needs.
    let y = f.state().camera().y;
    park_view(&mut f, Point::from((300.0, y)), 1.0);

    let (m, _) = open(&mut f, l.app, "app", MAIN);

    assert_chained_off_splash(&mut f, &l, &m, "W out of view");
}

/// Test 8. W is walled in: the splash seals its right side, three neighbours
/// the rest. The main window goes on along W's cluster, past the splash, which
/// is in the way but never an anchor.
#[test]
fn a_walled_in_anchor_hands_on_to_its_cluster_not_the_splash() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let w = place(&mut f, "w", MAIN, (0, 0));
    let left = place(&mut f, "left", (400, 300), (-412, 0));
    let top = place(&mut f, "top", (400, 400), (0, -412));
    let bottom = place(&mut f, "bottom", (400, 400), (0, 312));
    focus_at_origin(&mut f, &w);
    let app = f.add_client();
    let (s, _) = open(&mut f, app, "app", (200, 300));
    settle(&mut f);
    assert!(adjacent(&mut f, &s, &w), "the splash seals W's right side");

    let (m, _) = open(&mut f, app, "app", MAIN);

    let at = frame(&mut f, &m);
    assert!(
        [&left, &top, &bottom]
            .into_iter()
            .any(|n| adjacent(&mut f, &m, n)),
        "M docks on one of W's neighbours (M at {at:?})"
    );
    assert!(!adjacent(&mut f, &m, &s), "not on the splash (M at {at:?})");
    assert!(!overlaps(&mut f, &m, &s), "nor over it (M at {at:?})");
}

/// Test 8b. W's cluster is W alone (its neighbours stand off by more than the
/// gap) and the splash seals the one side left: with nowhere to go around W,
/// the main window docks on the splash, as today, not on the centre seed.
#[test]
fn an_anchor_with_no_room_falls_back_to_the_splash() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let w = place(&mut f, "w", MAIN, (0, 0));
    place(&mut f, "left", (400, 300), (-414, 0));
    place(&mut f, "top", (400, 400), (0, -414));
    place(&mut f, "bottom", (400, 400), (0, 314));
    focus_at_origin(&mut f, &w);
    let app = f.add_client();
    let (s, _) = open(&mut f, app, "app", (200, 300));
    settle(&mut f);
    assert!(adjacent(&mut f, &s, &w), "the splash seals W's right side");

    let (m, _) = open(&mut f, app, "app", MAIN);

    let at = frame(&mut f, &m);
    assert!(
        adjacent(&mut f, &m, &s),
        "M docks on the splash (M at {at:?})"
    );
    assert!(!overlaps(&mut f, &m, &s), "beside it (M at {at:?})");
}

/// Test 9. The splash closes while the main window waits for its first buffer:
/// the main window keeps the splash's anchor, so it lands against W, not
/// against whatever lies nearest the view centre.
#[test]
fn a_splash_closing_first_leaves_its_anchor_behind() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let w = place(&mut f, "w", MAIN, (0, 0));
    let decoy = place(&mut f, "decoy", (300, 200), (700, 500));
    focus_at_origin(&mut f, &w);
    let app = f.add_client();
    let (_, s_surface) = open(&mut f, app, "app", SPLASH);
    settle(&mut f);

    let m_surface = begin_window(&mut f, app, "app");
    client_close(&mut f, app, &s_surface);
    finish_window(&mut f, app, &m_surface, MAIN);

    let m = window_of(&mut f, "app", &m_surface);
    let at = frame(&mut f, &m);
    assert!(adjacent(&mut f, &m, &w), "M docks against W (M at {at:?})");
    assert!(
        !adjacent(&mut f, &m, &decoy),
        "not against the decoy (M at {at:?})"
    );
}

/// Test 10. In an app that already has a real window, a new window is no
/// leader, so the next one chains off it as today.
#[test]
fn windows_of_a_running_app_chain_as_today() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let app = f.add_client();
    let (real, _) = open(&mut f, app, "app", MAIN);
    f.state()
        .map_window(StageWindow::Client(real.clone()), (0, 0), false);
    focus_at_origin(&mut f, &real);
    // The user types into it: the app's real window.
    key_press(&mut f, KEY_A);
    key_release(&mut f, KEY_A);
    let (first, _) = open(&mut f, app, "app", SPLASH);
    settle(&mut f);

    let (second, _) = open(&mut f, app, "app", MAIN);

    let at = frame(&mut f, &second);
    assert!(
        adjacent(&mut f, &second, &first),
        "the second chains off the first (at {at:?})"
    );
    assert!(
        !adjacent(&mut f, &second, &real),
        "not against the real window (at {at:?})"
    );
}

/// Test 11. A splash that took a stand-in's slot (its token arriving after it
/// was placed) redirects nobody: the main window anchors beside the slot.
#[test]
fn a_splash_that_adopted_a_slot_anchors_beside_it() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(Config::default());
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["app"]);
    let w = place(&mut f, "w", MAIN, (0, 0));
    let sid =
        f.state()
            .insert_suspended_for_test(1, (1000, 400), Size::from((400, 300)), "app", "app");
    f.state().relaunch_suspended(sid);
    let token = f.state().pending_relaunch_token_for_test(sid).unwrap();
    // Only the token can adopt: the splash is placed fresh first.
    f.state().expire_relaunch_fallback_for_test(sid);
    focus_at_origin(&mut f, &w);
    let app = f.add_client();
    let (s, s_surface) = open(&mut f, app, "app", (300, 200));
    settle(&mut f);
    present_token(&mut f, app, &s_surface, token);
    finish_window(&mut f, app, &s_surface, (400, 300));
    assert_eq!(
        f.state().stage.position_of(&s).map(|p| (p.x(), p.y())),
        Some((1000.0, 400.0)),
        "the splash took the slot"
    );
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&s)));

    let (m, _) = open(&mut f, app, "app", MAIN);

    let at = frame(&mut f, &m);
    assert!(
        adjacent(&mut f, &m, &s),
        "M docks beside the slot (M at {at:?})"
    );
    assert!(!adjacent(&mut f, &m, &w), "not against W (M at {at:?})");
}

/// Test 12, pinned. A splash pinned to the screen anchors nothing, as today: the
/// main window docks on what lies nearest the view centre, not against W.
#[test]
fn a_pinned_splash_anchors_as_today() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
title = "splash"
pinned_to_screen = true
"#,
    ));
    f.add_output(1, (1920, 1080));
    let w = place(&mut f, "w", MAIN, (0, 0));
    let decoy = place(&mut f, "decoy", (300, 200), (900, 700));
    focus_at_origin(&mut f, &w);
    let app = f.add_client();
    let splash = f.client(app).create_window();
    let s_surface = splash.surface.clone();
    splash.set_app_id("app");
    splash.set_title("splash");
    splash.commit();
    f.roundtrip(app);
    finish_window(&mut f, app, &s_surface, SPLASH);
    let s = window_of(&mut f, "app", &s_surface);
    assert!(f.state().is_pinned(&s), "the rule pinned the splash");
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&s)));

    let (m, _) = open(&mut f, app, "app", MAIN);

    let at = frame(&mut f, &m);
    assert!(
        adjacent(&mut f, &m, &decoy),
        "M docks on the window nearest the centre (M at {at:?})"
    );
    assert!(!adjacent(&mut f, &m, &w), "not against W (M at {at:?})");
}

/// Test 12, fullscreen. A splash gone fullscreen keeps the screen: the main
/// window lands behind it, beside the splash's windowed place, without the
/// focus, as today.
#[test]
fn a_fullscreen_splash_keeps_the_main_window_behind_it() {
    let mut f = Fixture::new();
    let l = launch(&mut f);
    f.client(l.app).window(&l.s_surface).set_fullscreen(None);
    f.double_roundtrip(l.app);
    f.client(l.app).window(&l.s_surface).ack_last_and_commit();
    f.double_roundtrip(l.app);
    assert!(f.state().is_window_fullscreen(&l.s));

    let (m, _) = open(&mut f, l.app, "app", MAIN);

    assert!(
        f.state().is_window_fullscreen(&l.s),
        "the splash keeps the screen"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&l.s)),
        "and the focus"
    );
    let at = frame(&mut f, &m);
    assert!(
        !adjacent(&mut f, &m, &l.w),
        "M docks beside the splash's own place, not against W (M at {at:?})"
    );
}
