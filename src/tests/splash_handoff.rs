//! The splash hand-off: a window nobody has touched since it was placed (a
//! splash screen, for all anything can tell) is young, and while one leads its
//! app, the app's next windows anchor where it did instead of on it. A young
//! window that took a stand-in's slot and goes away untouched gives the slot
//! back to the app's next window.
//!
//! Most anchor scenarios share one layout, at zoom 1 on a 1920×1080 output: W,
//! another app's 400×300 window, sits at the canvas origin with the focus; the
//! app's 800×600 splash S has its place close to W's right, docks there and takes
//! the focus, and the camera lands on it. With the camera there an anchor on S
//! picks S's far side for a 400×300 window, so docking against W tells the
//! hand-off apart from a chain off S.

use std::rc::Rc;
use std::time::{Duration, Instant};

use driftwm::config::{Action, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Config};
use driftwm::layout::cluster::adjacent_side;
use driftwm::layout::snap::SnapRect;
use driftwm::protocols::foreign_toplevel::ForeignToplevelHandler;
use driftwm::session::Origin;
use driftwm::window_ext::WindowExt;
use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};
use wayland_client::Proxy;
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;

use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response};
use crate::state::{FocusIntent, RelaunchCommand, StageWindow, SuspendedId};

use super::client::ClientId;
use super::input_backend::{
    FakeDevice, click, key_press, key_release, pointer_to, press, release, touch_down, touch_up,
    trackpad_pinch_begin, trackpad_pinch_end, trackpad_swipe, wheel_notch_down,
};
use super::real::TempDir;
use super::relaunch::{begin_window, client_close, finish_window, inject_cache, present_token};
use super::{
    Fixture, PositionOfI32, adopt_last_configure, config, give_ssd, keyboard_focus, map_window,
    park_view, server_surface, settle, tick_until_settled, window_position,
};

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

/// The view in which an app's splash of [`SPLASH`]'s size has its place 20 px to
/// the right of a [`MAIN`] window at the canvas origin.
const SPLASH_BESIDE_W: (f64, f64) = (-140.0, 0.0);

/// The camera at `view` and `window` focused: the user working in it.
fn focus_in(f: &mut Fixture, view: (f64, f64), window: &Window) {
    park_view(f, Point::from(view), 1.0);
    f.state()
        .raise_and_focus(window, SERIAL_COUNTER.next_serial());
}

struct Launch {
    w: Window,
    app: ClientId,
    s: Window,
    s_surface: ClientSurface,
}

/// W focused, then the app's splash S: it docks on W's right, takes the focus,
/// and the camera lands on it.
fn launch(f: &mut Fixture) -> Launch {
    f.add_output(1, (1920, 1080));
    let w = place(f, "w", MAIN, (0, 0));
    focus_in(f, SPLASH_BESIDE_W, &w);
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

pub(super) fn frame(f: &mut Fixture, window: &Window) -> SnapRect {
    f.state()
        .visual_frame_rect(&StageWindow::Client(window.clone()))
        .expect("on the canvas")
}

pub(super) fn center(f: &mut Fixture, window: &Window) -> Point<f64, Logical> {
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

/// A move acts on the window, even one that leaves it where it was.
#[test]
fn an_ipc_move_of_the_splash_touches_it() {
    after_touching_the_splash(&mut Fixture::new(), |f, _| {
        let read = Request::Move {
            window: None,
            to: None,
        };
        let Ok(Response::Position { x, y }) = dispatch(read, f.state()) else {
            panic!("the splash has a position");
        };
        let request = Request::Move {
            window: None,
            to: Some((x, y)),
        };
        dispatch(request, f.state()).unwrap();
    });
}

#[test]
fn a_taskbar_activation_of_the_splash_touches_it() {
    after_touching_the_splash(&mut Fixture::new(), |f, l| {
        ForeignToplevelHandler::activate(f.state(), server_surface(&l.s));
    });
}

/// The press is held until the pointer travels and the drag takes it, so no
/// click reaches the app to count in its place.
#[test]
fn a_binding_drag_of_the_splash_touches_it() {
    let cfg = config("[mouse.on-window]\n\"right\" = \"move-window\"\n");
    after_touching_the_splash(&mut Fixture::with_config(cfg), |f, l| {
        let mouse = FakeDevice::mouse();
        let at = center(f, &l.s);
        pointer_to(f, &mouse, at);
        press(f, &mouse, BTN_RIGHT);
        pointer_to(f, &mouse, at + Point::from((0.0, 40.0)));
        assert!(
            f.state().seat.get_pointer().unwrap().is_grabbed(),
            "precondition: dragging"
        );
        release(f, &mouse, BTN_RIGHT);
    });
}

#[test]
fn a_three_finger_tap_on_the_splash_touches_it() {
    after_touching_the_splash(&mut Fixture::new(), |f, l| {
        let at = center(f, &l.s);
        let touchpad = FakeDevice::touchpad();
        pointer_to(f, &touchpad, at);
        press(f, &touchpad, BTN_MIDDLE);
        assert!(
            f.state().pending_middle_click.is_some(),
            "precondition: the tap waits for a swipe"
        );
        release(f, &touchpad, BTN_MIDDLE);
    });
}

/// What the user did only looked, or acted on the canvas: the splash stays
/// young and the main window still lands against W.
fn after_leaving_the_splash_young(f: &mut Fixture, look: impl FnOnce(&mut Fixture, &Launch)) {
    let l = launch(f);
    look(f, &l);
    let (m, _) = open(f, l.app, "app", MAIN);
    let at = frame(f, &m);
    assert!(adjacent(f, &m, &l.w), "M docks against W (M at {at:?})");
}

/// The `anywhere` pan on three fingers resolves over the window ahead of the
/// on-window swipe up, so the pan acts on the canvas, not on the splash.
#[test]
fn a_pan_over_the_splash_leaves_it_young() {
    let (cfg, warnings) = Config::from_toml_collect(
        r#"
[gestures.on-window]
"3-finger-swipe-up" = "maximize-window"
"#,
    )
    .unwrap();
    assert_eq!(
        warnings.len(),
        1,
        "precondition: the swipe up is shadowed: {warnings:#?}"
    );
    after_leaving_the_splash_young(&mut Fixture::with_config(cfg), |f, l| {
        let at = center(f, &l.s);
        pointer_to(f, &FakeDevice::mouse(), at);
        trackpad_swipe(f, 3, Point::from((0.0, 0.0)), 0);
    });
}

/// A bar polling the focused window's place, size or pin only reads it.
#[test]
fn reading_the_splash_position_leaves_it_young() {
    after_leaving_the_splash_young(&mut Fixture::new(), |f, _| {
        let request = Request::Move {
            window: None,
            to: None,
        };
        dispatch(request, f.state()).unwrap();
    });
}

#[test]
fn reading_the_splash_size_leaves_it_young() {
    after_leaving_the_splash_young(&mut Fixture::new(), |f, _| {
        let request = Request::Resize {
            window: None,
            to: None,
        };
        dispatch(request, f.state()).unwrap();
    });
}

#[test]
fn reading_the_splash_pin_leaves_it_young() {
    after_leaving_the_splash_young(&mut Fixture::new(), |f, _| {
        let request = Request::Pin {
            window: None,
            value: None,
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

/// A record past the grace goes at the next input that looks the records up,
/// not only at the next placement.
#[test]
fn an_old_record_goes_at_the_next_key_press() {
    let mut f = Fixture::new();
    let l = launch(&mut f);
    f.state()
        .raise_and_focus(&l.w, SERIAL_COUNTER.next_serial());
    f.state()
        .age_young_window_for_test(&l.s, Duration::from_secs(31));

    key_press(&mut f, KEY_A);
    key_release(&mut f, KEY_A);

    assert_eq!(f.counters()["young_windows"], 0);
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
    focus_in(&mut f, (-440.0, -390.0), &w);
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
    focus_in(&mut f, (-440.0, -390.0), &w);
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

/// W in the middle of the view, focused, with a window 40 px off each side, and the
/// app's splash on top of W.
fn launch_with_no_room(f: &mut Fixture) -> ClientId {
    f.add_output(1, (1920, 1080));
    let w = place(f, "w", MAIN, (0, 0));
    for (app_id, at) in [
        ("left", (-440, 0)),
        ("right", (440, 0)),
        ("above", (0, -340)),
        ("below", (0, 340)),
    ] {
        place(f, app_id, MAIN, at);
    }
    focus_in(f, (-760.0, -390.0), &w);
    let app = f.add_client();
    let (s, _) = open(f, app, "app", (200, 150));
    let at = frame(f, &s);
    assert_eq!((at.x_low, at.y_low), (100.0, 75.0), "the splash is on W");
    app
}

/// Test 8c. With no room beside W or the splash the main window opens on them.
#[test]
fn an_anchor_and_a_splash_with_no_room_are_covered() {
    let mut f = Fixture::new();
    let app = launch_with_no_room(&mut f);

    let (m, _) = open(&mut f, app, "app", MAIN);

    let at = frame(&mut f, &m);
    assert_eq!((at.x_low, at.y_low), (25.0, 25.0));
}

/// Test 8d. While the main window loads, the user pans to another window. W is
/// still in view and has room above it, but the main window opens in the middle of
/// the view, away from W and the splash, so it docks on the window there.
#[test]
fn a_main_window_opens_where_the_user_went_from_the_splash() {
    let mut f = Fixture::new();
    let l = launch(&mut f);
    place(&mut f, "there", MAIN, (-640, 0));
    focus_in(&mut f, SPLASH_BESIDE_W, &l.s);
    let surface = begin_window(&mut f, l.app, "app");
    park_view(&mut f, Point::from((-1300.0, -390.0)), 1.0);

    finish_window(&mut f, l.app, &surface, MAIN);

    let m = window_of(&mut f, "app", &surface);
    assert_eq!(window_position(&mut f, &m), (-640, 312).into());
}

/// W is in view, but where the user panned to there is neither it nor the splash.
#[test]
fn a_main_window_opens_alone_on_the_empty_spot_the_user_went_to_from_the_splash() {
    let mut f = Fixture::new();
    let l = launch(&mut f);
    park_view(&mut f, Point::from((-1300.0, -390.0)), 1.0);

    let (m, _) = open(&mut f, l.app, "app", MAIN);

    assert_eq!(window_position(&mut f, &m), (-540, 0).into());
}

/// W has the focus and is in view, 160 px from where the splash opens.
#[test]
fn a_main_window_opens_beside_a_splash_that_opened_alone_and_stays_there() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let w = place(&mut f, "w", MAIN, (0, 0));
    focus_in(&mut f, (0.0, 0.0), &w);
    let app = f.add_client();
    let (s, s_surface) = open(&mut f, app, "app", SPLASH);
    settle(&mut f);
    assert_eq!(window_position(&mut f, &s), (560, 240).into());

    let (m, _) = open(&mut f, app, "app", MAIN);
    assert_eq!(window_position(&mut f, &m), (760, 852).into());

    client_close(&mut f, app, &s_surface);
    settle(&mut f);
    assert_eq!(window_position(&mut f, &m), (760, 852).into());
}

/// Test 9. The splash closes while the main window waits for its first buffer:
/// the main window keeps the splash's anchor, so it lands against W, not
/// against the window nearest to the middle of its place.
#[test]
fn a_splash_closing_first_leaves_its_anchor_behind() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let w = place(&mut f, "w", MAIN, (0, 0));
    let decoy = place(&mut f, "decoy", (300, 200), (500, 330));
    focus_in(&mut f, (-340.0, -390.0), &w);
    let app = f.add_client();
    let (_, s_surface) = open(&mut f, app, "app", MAIN);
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
    focus_in(&mut f, SPLASH_BESIDE_W, &real);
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
    focus_in(&mut f, (-390.0, -390.0), &w);
    let app = f.add_client();
    let (s, s_surface) = open(&mut f, app, "app", (300, 200));
    settle(&mut f);
    assert!(
        adjacent(&mut f, &s, &w),
        "precondition: the splash docks on W"
    );
    present_token(&mut f, app, &s_surface, token);
    finish_window(&mut f, app, &s_surface, (400, 300));
    assert_eq!(
        f.state().stage.position_of(&s).map(|p| (p.x(), p.y())),
        Some((1000.0, 400.0)),
        "the splash took the slot"
    );
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&s)));
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);

    let (m, _) = open(&mut f, app, "app", MAIN);

    let at = frame(&mut f, &m);
    assert!(
        adjacent(&mut f, &m, &s),
        "M docks beside the slot (M at {at:?})"
    );
    assert!(!adjacent(&mut f, &m, &w), "not against W (M at {at:?})");
}

/// Test 12. A splash pinned to the screen anchors nothing, as today: the main
/// window docks on what lies nearest the view centre, not against W, which is at
/// its place too.
#[test]
fn a_pinned_splash_anchors_as_today() {
    let mut f = Fixture::new();
    let Launch { w, app, s, .. } = launch(&mut f);
    assert!(
        adjacent(&mut f, &s, &w),
        "precondition: the splash docks on W"
    );
    // Pinned after its youth was recorded, and by the action itself, past the
    // input that would count as a touch: only the anchor's own check is left.
    f.state().execute_action(&Action::TogglePinToScreen);
    assert!(
        f.state().is_pinned(&s),
        "precondition: the splash is pinned"
    );
    let decoy = place(&mut f, "decoy", (300, 200), (500, 330));
    focus_in(&mut f, (-340.0, -390.0), &s);
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&s)));

    let (m, _) = open(&mut f, app, "app", MAIN);

    let at = frame(&mut f, &m);
    assert!(
        adjacent(&mut f, &m, &decoy),
        "M docks on the window nearest the centre (M at {at:?})"
    );
    assert!(!adjacent(&mut f, &m, &w), "not against W (M at {at:?})");
}

/// Where a stand-in's slot stands: its body position and size.
const SLOT: (i32, i32) = (1000, 400);
const SLOT_SIZE: (i32, i32) = (400, 300);
/// Past a hand relaunch's match by app id, well inside its time to live.
const PAST_THE_MATCH: Duration = Duration::from_secs(6);
const KEY_Z: u32 = 44;

/// A stand-in of `app` at [`SLOT`] holding the focus, the camera on the canvas
/// origin.
fn standing_slot(f: &mut Fixture, tmp: &TempDir) -> SuspendedId {
    f.add_output(1, (1920, 1080));
    inject_cache(f, tmp, &["app"]);
    park_view(f, Point::from((0.0, 0.0)), 1.0);
    let sid = f
        .state()
        .insert_suspended_for_test(100, SLOT, Size::from(SLOT_SIZE), "app", "app");
    f.state().focus_and_raise_suspended(sid);
    sid
}

/// [`standing_slot`] with a relaunch by hand in flight.
fn pending_slot(f: &mut Fixture, tmp: &TempDir) -> SuspendedId {
    let sid = standing_slot(f, tmp);
    assert!(f.state().relaunch_suspended(sid));
    f.state().take_relaunch_spawns_for_test();
    sid
}

/// The app's splash, on a client of its own, taking the slot by app id.
fn splash_in_slot(f: &mut Fixture, size: (u16, u16)) -> (ClientId, Window, ClientSurface) {
    let app = f.add_client();
    let (s, s_surface) = open(f, app, "app", size);
    assert_eq!(
        f.state().stage.position_of_i32(&s),
        Some(Point::from(SLOT)),
        "the splash took the slot"
    );
    (app, s, s_surface)
}

fn stand_ins(f: &mut Fixture) -> Vec<SuspendedId> {
    f.state()
        .stage
        .windows()
        .filter_map(|w| w.suspended().map(|s| s.id))
        .collect()
}

/// The stand-in `sid` back in the slot, waiting for the app's next window.
fn assert_slot_back(f: &mut Fixture, sid: SuspendedId) {
    let back = f.state().find_suspended(sid).expect("the slot came back");
    assert_eq!(
        f.state()
            .stage
            .position_of_i32(&StageWindow::Suspended(back.clone())),
        Some(Point::from(SLOT)),
        "at the slot"
    );
    assert_eq!(back.size.get(), Size::from(SLOT_SIZE), "at the slot's size");
    assert!(
        f.state().is_suspended_launching(sid),
        "waiting for the app's next window"
    );
}

/// Leave nothing for the fixture's teardown: no stand-in stays.
fn tear_down(f: &mut Fixture) {
    for sid in stand_ins(f) {
        f.state().dismiss_suspended(sid);
    }
}

/// Test 13. The splash took the slot and goes away untouched: the same stand-in
/// stands in the slot again, waiting, with nothing spawned, and the main window
/// takes the slot after it. The camera stays where it was.
#[test]
fn a_splash_that_goes_away_untouched_gives_its_slot_back() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    let standin = f.state().find_suspended(sid).unwrap();
    let command = RelaunchCommand::new(vec!["app".into(), "--project".into()], None);
    *standin.relaunch_command.borrow_mut() = command.clone();
    let eid = f
        .state()
        .stage
        .id_of(&StageWindow::Suspended(standin.clone()))
        .unwrap();
    // Slow enough that only its token lets the splash in: the main window then
    // matches by app id only on a time counted from the give-back.
    f.state().age_pending_relaunch_for_test(sid, PAST_THE_MATCH);
    let token = f.state().pending_relaunch_token_for_test(sid).unwrap();
    let view = (f.state().camera(), f.state().zoom());
    let app = f.add_client();
    let s_surface = begin_window(&mut f, app, "app");
    present_token(&mut f, app, &s_surface, token);
    finish_window(&mut f, app, &s_surface, SPLASH);
    let s = window_of(&mut f, "app", &s_surface);
    assert_eq!(
        f.state().stage.id_of(&s),
        Some(eid),
        "the splash took the slot"
    );

    client_close(&mut f, app, &s_surface);

    assert_slot_back(&mut f, sid);
    let back = f.state().find_suspended(sid).unwrap();
    assert!(Rc::ptr_eq(&back, &standin), "the same stand-in");
    assert_eq!(back.origin, Origin::Explicit);
    assert_eq!(*back.relaunch_command.borrow(), command);
    assert_eq!(
        f.state().stage.id_of(&StageWindow::Suspended(back)),
        Some(eid),
        "in the window's place"
    );
    assert!(
        f.state().take_relaunch_spawns_for_test().is_empty(),
        "nothing spawned: the app is running"
    );
    assert!(
        matches!(f.state().window_focus, Some(FocusIntent::Suspended(id)) if id == sid),
        "the stand-in has the focus the splash held"
    );

    let (m, _) = open(&mut f, app, "app", MAIN);

    assert_eq!(
        f.state().stage.id_of(&m),
        Some(eid),
        "the main window took the slot"
    );
    assert!(stand_ins(&mut f).is_empty());
    assert_eq!(
        (f.state().camera(), f.state().zoom()),
        view,
        "the camera never moved"
    );
    tear_down(&mut f);
}

/// Test 14. The main window mapped while the splash held the slot, so it stands
/// on its own: the slot stays lost when the splash goes.
#[test]
fn a_main_window_placed_while_the_splash_holds_the_slot_keeps_it_lost() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    let (app, _, s_surface) = splash_in_slot(&mut f, SPLASH);
    let (m, _) = open(&mut f, app, "app", MAIN);
    assert_ne!(
        f.state().stage.position_of_i32(&m),
        Some(Point::from(SLOT)),
        "precondition: the main window was placed fresh"
    );

    client_close(&mut f, app, &s_surface);

    assert!(
        stand_ins(&mut f).is_empty(),
        "no stand-in beside the main window"
    );
    assert!(!f.state().is_suspended_launching(sid));
    tear_down(&mut f);
}

/// The app's next window, asking for fullscreen before its first buffer.
fn open_fullscreen(f: &mut Fixture, app: ClientId, parent: Option<&ClientSurface>) -> Window {
    let surface = begin_window(f, app, "app");
    if let Some(parent) = parent {
        let parent = f.client(app).window(parent).xdg_toplevel.clone();
        f.client(app).window(&surface).set_parent(Some(&parent));
    }
    f.client(app).window(&surface).set_fullscreen(None);
    f.roundtrip(app);
    finish_window(f, app, &surface, MAIN);
    let window = window_of(f, "app", &surface);
    assert!(
        f.state().is_window_fullscreen(&window),
        "precondition: it opened fullscreen"
    );
    window
}

/// Test 14, fullscreen. A main window that opens fullscreen stands on its own
/// all the same.
#[test]
fn a_main_window_opening_fullscreen_keeps_the_slot_lost() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    let (app, _, s_surface) = splash_in_slot(&mut f, SPLASH);
    open_fullscreen(&mut f, app, None);

    client_close(&mut f, app, &s_surface);

    assert_slot_lost(&mut f, sid);
}

/// Test 14, pinned. As does one a rule pins to the screen.
#[test]
fn a_main_window_pinned_by_a_rule_keeps_the_slot_lost() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config(
        "[[window_rules]]\ntitle = \"main\"\npinned_to_screen = true\n",
    ));
    let sid = pending_slot(&mut f, &tmp);
    let (app, _, s_surface) = splash_in_slot(&mut f, SPLASH);
    let m_surface = begin_window(&mut f, app, "app");
    f.client(app).window(&m_surface).set_title("main");
    f.roundtrip(app);
    finish_window(&mut f, app, &m_surface, MAIN);
    let m = window_of(&mut f, "app", &m_surface);
    assert!(f.state().is_pinned(&m), "precondition: the rule pinned it");

    client_close(&mut f, app, &s_surface);

    assert_slot_lost(&mut f, sid);
}

/// Test 14, revealed. The main window waited hidden to adopt a stand-in the
/// user was dragging, which was dismissed before the drag let go: shown where
/// it was placed, it stands on its own after all.
#[test]
fn a_main_window_revealed_from_a_deferred_adopt_keeps_the_slot_lost() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    let (app, _, s_surface) = splash_in_slot(&mut f, SPLASH);
    let dragged =
        f.state()
            .insert_suspended_for_test(101, (200, 600), Size::from((500, 350)), "app", "app");
    assert!(f.state().relaunch_suspended(dragged));
    f.state().take_relaunch_spawns_for_test();
    let token = f.state().pending_relaunch_token_for_test(dragged).unwrap();
    f.state().arm_interactive_move(&dragged);
    let m_surface = begin_window(&mut f, app, "app");
    present_token(&mut f, app, &m_surface, token);
    finish_window(&mut f, app, &m_surface, MAIN);
    assert_eq!(
        f.counters()["deferred_adoptions"],
        1,
        "precondition: hidden for the adopt"
    );
    f.state().dismiss_suspended(dragged);
    f.state().disarm_interactive_move(&dragged);
    f.pump(1);
    assert_eq!(
        f.counters()["deferred_adoptions"],
        0,
        "precondition: revealed"
    );

    client_close(&mut f, app, &s_surface);

    assert_slot_lost(&mut f, sid);
}

/// A dialog of the app is not its main window, fullscreen or not.
#[test]
fn a_fullscreen_dialog_of_the_splash_leaves_the_slot_to_come_back() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    let (app, _, s_surface) = splash_in_slot(&mut f, SPLASH);
    open_fullscreen(&mut f, app, Some(&s_surface));

    client_close(&mut f, app, &s_surface);

    assert_slot_back(&mut f, sid);
    tear_down(&mut f);
}

/// Test 15. However the user closes the splash, the close touched it, so the
/// slot stays lost as today.
fn close_the_splash(
    f: &mut Fixture,
    tmp: &TempDir,
    close: impl FnOnce(&mut Fixture, &Window),
) -> SuspendedId {
    let sid = pending_slot(f, tmp);
    let (app, s, s_surface) = splash_in_slot(f, (400, 300));
    close(f, &s);
    f.roundtrip(app);
    assert!(
        f.client(app).window(&s_surface).close_requested,
        "the app was asked to close"
    );
    client_close(f, app, &s_surface);
    sid
}

fn assert_slot_lost(f: &mut Fixture, sid: SuspendedId) {
    assert!(stand_ins(f).is_empty(), "no stand-in");
    assert!(!f.state().is_suspended_launching(sid));
}

#[test]
fn closing_the_splash_by_the_close_binding_gives_no_slot_back() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config("[keybindings]\n\"z\" = \"close-window\"\n"));
    let sid = close_the_splash(&mut f, &tmp, |f, _| {
        key_press(f, KEY_Z);
        key_release(f, KEY_Z);
    });
    assert_slot_lost(&mut f, sid);
}

#[test]
fn closing_the_splash_by_msg_close_gives_no_slot_back() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = close_the_splash(&mut f, &tmp, |f, _| {
        dispatch(Request::Close(None), f.state()).unwrap();
    });
    assert_slot_lost(&mut f, sid);
}

#[test]
fn closing_the_splash_by_its_title_bar_button_gives_no_slot_back() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = close_the_splash(&mut f, &tmp, |f, s| {
        give_ssd(f, s);
        // The close button of a 400 px wide window under a 25 px bar.
        let button = Point::from((f64::from(SLOT.0 + 400 - 20), f64::from(SLOT.1 - 12)));
        click(f, &FakeDevice::mouse(), button, BTN_LEFT);
    });
    assert_slot_lost(&mut f, sid);
}

/// `msg suspend` leaves the stand-in a suspend always leaves: a fresh one, not
/// waiting for anything.
#[test]
fn suspending_the_splash_by_msg_suspend_leaves_a_stand_in_of_its_own() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = close_the_splash(&mut f, &tmp, |f, _| {
        dispatch(Request::Suspend(None), f.state()).unwrap();
    });
    let ids = stand_ins(&mut f);
    assert_eq!(ids.len(), 1, "the suspend's stand-in");
    assert_ne!(ids[0], sid, "not the slot");
    assert!(!f.state().is_suspended_launching(ids[0]));
    assert!(!f.state().is_suspended_launching(sid));
    tear_down(&mut f);
}

/// Test 16. Under `suspend_on_close` the splash leaves no stand-in of its own:
/// the slot it gives back is the one stand-in, waiting.
#[test]
fn a_slot_given_back_under_suspend_on_close_is_the_one_stand_in() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config("[session]\nsuspend_on_close = true\n"));
    let sid = pending_slot(&mut f, &tmp);
    let (app, _, s_surface) = splash_in_slot(&mut f, SPLASH);

    client_close(&mut f, app, &s_surface);

    assert_eq!(stand_ins(&mut f), [sid], "one stand-in: the slot");
    assert_slot_back(&mut f, sid);
    tear_down(&mut f);
}

/// Test 17. Nothing comes for the slot given back: the wait, counted from the
/// give-back, runs out as for a relaunch that never showed, and the stand-in
/// stays for a relaunch by hand.
#[test]
fn a_slot_given_back_that_nothing_takes_stays_for_a_relaunch_by_hand() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    f.state()
        .age_pending_relaunch_for_test(sid, Duration::from_secs(4));
    let (app, _, s_surface) = splash_in_slot(&mut f, SPLASH);
    client_close(&mut f, app, &s_surface);
    assert_slot_back(&mut f, sid);

    f.state()
        .sweep_pending_relaunches(Instant::now() + Duration::from_secs(28));
    assert!(
        f.state().is_suspended_launching(sid),
        "past the first wait, still waiting"
    );
    f.state()
        .sweep_pending_relaunches(Instant::now() + Duration::from_secs(31));

    assert_eq!(stand_ins(&mut f), [sid], "the stand-in stays");
    assert!(!f.state().is_suspended_launching(sid), "no longer waiting");
    assert!(f.state().relaunch_suspended(sid));
    assert_eq!(
        f.state().take_relaunch_spawns_for_test().len(),
        1,
        "a relaunch by hand spawns the app"
    );
    tear_down(&mut f);
}

/// Test 18. The main window comes after the slot given back stopped matching by
/// app id: it is placed fresh, and the returned stand-in goes rather than stand
/// beside it as a placeholder.
#[test]
fn a_main_window_too_late_for_the_slot_given_back_dismisses_it() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    let (app, _, s_surface) = splash_in_slot(&mut f, SPLASH);
    client_close(&mut f, app, &s_surface);
    assert_slot_back(&mut f, sid);
    f.state().age_pending_relaunch_for_test(sid, PAST_THE_MATCH);

    let (m, _) = open(&mut f, app, "app", MAIN);

    assert_ne!(
        f.state().stage.position_of_i32(&m),
        Some(Point::from(SLOT)),
        "the main window was placed fresh"
    );
    assert!(
        stand_ins(&mut f).is_empty(),
        "the returned stand-in is dismissed"
    );
    assert!(!f.state().is_suspended_launching(sid));
    tear_down(&mut f);
}

/// Test 18, fullscreen. The same for a main window that opens fullscreen: only
/// the match having run out keeps it from adopting the slot.
#[test]
fn a_main_window_opening_fullscreen_too_late_dismisses_the_slot_given_back() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    let (app, _, s_surface) = splash_in_slot(&mut f, SPLASH);
    client_close(&mut f, app, &s_surface);
    assert_slot_back(&mut f, sid);
    f.state().age_pending_relaunch_for_test(sid, PAST_THE_MATCH);

    open_fullscreen(&mut f, app, None);

    assert_slot_lost(&mut f, sid);
}

/// A stand-in of the app the user relaunched by hand while the returned one
/// waits is a launch of its own, which a main window placed fresh leaves be.
#[test]
fn a_main_window_placed_fresh_spares_a_slot_relaunched_by_hand() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    let (app, _, s_surface) = splash_in_slot(&mut f, SPLASH);
    client_close(&mut f, app, &s_surface);
    assert_slot_back(&mut f, sid);
    let by_hand =
        f.state()
            .insert_suspended_for_test(101, (200, 600), Size::from((500, 350)), "app", "app");
    assert!(f.state().relaunch_suspended(by_hand));
    f.state().take_relaunch_spawns_for_test();
    // Neither matches by app id any more, so the main window is placed fresh.
    f.state().age_pending_relaunch_for_test(sid, PAST_THE_MATCH);
    f.state().expire_relaunch_fallback_for_test(by_hand);

    open(&mut f, app, "app", MAIN);

    assert_eq!(stand_ins(&mut f), [by_hand], "only the returned one went");
    assert!(f.state().is_suspended_launching(by_hand));
    tear_down(&mut f);
}

/// Test 20. The splash took the oldest slot by app id, then its token moved it
/// into its own: going away untouched, it gives back the slot it moved into,
/// and the one it left stays lost.
#[test]
fn a_splash_moved_by_a_late_token_gives_back_the_slot_it_moved_into() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    pending_slot(&mut f, &tmp);
    let own =
        f.state()
            .insert_suspended_for_test(101, (200, 600), Size::from((500, 350)), "app", "app");
    assert!(f.state().relaunch_suspended(own));
    let token = f.state().pending_relaunch_token_for_test(own).unwrap();
    let (app, s, s_surface) = splash_in_slot(&mut f, SPLASH);
    present_token(&mut f, app, &s_surface, token);
    assert_eq!(
        f.state().stage.position_of_i32(&s),
        Some(Point::from((200, 600))),
        "precondition: the token moved the splash"
    );

    client_close(&mut f, app, &s_surface);

    assert_eq!(
        stand_ins(&mut f),
        [own],
        "only the slot it moved into comes back"
    );
    assert!(f.state().is_suspended_launching(own));
    tear_down(&mut f);
}

/// Test 22. Under `suspend_on_close` a window that goes away untouched leaves
/// no stand-in: it may well have been a splash.
#[test]
fn a_young_window_going_away_untouched_leaves_no_stand_in() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config("[session]\nsuspend_on_close = true\n"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["app"]);
    let app = f.add_client();
    let (_, surface) = open(&mut f, app, "app", SPLASH);

    client_close(&mut f, app, &surface);

    assert!(stand_ins(&mut f).is_empty());
}

/// Test 22, control. Touched first, it leaves a stand-in, as today.
#[test]
fn a_touched_window_going_away_leaves_a_stand_in() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config("[session]\nsuspend_on_close = true\n"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["app"]);
    let app = f.add_client();
    let (x, surface) = open(&mut f, app, "app", SPLASH);
    settle(&mut f);
    let at = center(&mut f, &x);
    click(&mut f, &FakeDevice::mouse(), at, BTN_LEFT);

    client_close(&mut f, app, &surface);

    assert_eq!(stand_ins(&mut f).len(), 1);
    tear_down(&mut f);
}

/// Test 23. In an app already running, the user's own next window is no
/// leader: it neither keeps the adopter's slot from coming back nor dismisses
/// the returned stand-in.
#[test]
fn a_window_opened_in_a_running_app_leaves_the_slot_given_back_alone() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = standing_slot(&mut f, &tmp);
    let app = f.add_client();
    let (real, _) = open(&mut f, app, "app", MAIN);
    f.state()
        .raise_and_focus(&real, SERIAL_COUNTER.next_serial());
    key_press(&mut f, KEY_A);
    key_release(&mut f, KEY_A);
    assert!(f.state().relaunch_suspended(sid));
    let (relaunched, _, s_surface) = splash_in_slot(&mut f, SPLASH);
    let (opened, _) = open(&mut f, app, "app", MAIN);
    assert_ne!(
        f.state().stage.position_of_i32(&opened),
        Some(Point::from(SLOT)),
        "precondition: the user's window was placed fresh"
    );

    client_close(&mut f, relaunched, &s_surface);
    assert_slot_back(&mut f, sid);

    f.state().age_pending_relaunch_for_test(sid, PAST_THE_MATCH);
    let (again, _) = open(&mut f, app, "app", MAIN);
    assert_ne!(
        f.state().stage.position_of_i32(&again),
        Some(Point::from(SLOT)),
        "precondition: the user's window was placed fresh"
    );
    assert_slot_back(&mut f, sid);
    tear_down(&mut f);
}

/// Test 24. A client-decorated stand-in comes back at its body, under its bar,
/// with nothing of the window left on its entry.
#[test]
fn a_client_decorated_slot_comes_back_at_its_body() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["app"]);
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    let sid =
        f.state()
            .insert_suspended_csd_for_test(100, SLOT, Size::from(SLOT_SIZE), "app", "app");
    f.state().focus_and_raise_suspended(sid);
    assert!(f.state().relaunch_suspended(sid));
    let app = f.add_client();
    let (s, s_surface) = open(&mut f, app, "app", SPLASH);
    let bar = f.state().config.decorations.title_bar_height;
    assert_eq!(
        f.state().stage.position_of_i32(&s),
        Some(Point::from((SLOT.0, SLOT.1 - bar))),
        "precondition: the window took the slot, bar and all"
    );

    client_close(&mut f, app, &s_surface);

    assert_slot_back(&mut f, sid);
    let back = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    let eid = f.state().stage.id_of(&back).unwrap();
    assert!(
        f.state().window_animations.geometry_space(eid).is_none(),
        "no chase left from the adoption"
    );
    assert_eq!(f.state().stage.restore_size(&back), None, "no restore size");
    assert!(
        !f.state()
            .stage
            .focus_history()
            .iter()
            .any(|w| w.client() == Some(&s)),
        "the window left the focus history"
    );
    tear_down(&mut f);
}

/// Test 24, the fade. The adoption fades the stand-in out over the window that
/// took its slot; a give-back while that runs must not draw it twice.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_give_back_during_the_adoption_fade_draws_one_stand_in() {
    let _gl = super::gl::lock();
    let Some(renderer) = super::gl::surfaceless_renderer("give-back mid fade") else {
        return;
    };
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    let output = f.state().space.outputs().next().cloned().unwrap();
    super::gl::install(&mut f, renderer);
    let (app, _, s_surface) = splash_in_slot(&mut f, SPLASH);
    assert!(
        f.state()
            .standin_fades
            .iter()
            .any(|fade| fade.suspended.id == sid),
        "precondition: the adoption fades the stand-in out"
    );

    client_close(&mut f, app, &s_surface);

    assert_slot_back(&mut f, sid);
    assert!(
        f.state()
            .standin_fades
            .iter()
            .all(|fade| fade.suspended.id != sid),
        "drawn once: the fade that held it is gone"
    );
    tear_down(&mut f);
    for _ in 0..super::MAX_TICKS {
        if f.state().standin_fades.is_empty() {
            break;
        }
        f.state().tick_window_animations(super::TICK);
    }
    f.state().render.remove_output(&output.name());
    super::gl::uninstall(&mut f);
}

/// Test 25. The splash's client dies without destroying its window: the slot
/// still comes back.
#[test]
fn a_splash_whose_client_dies_gives_its_slot_back() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    let (app, _, _) = splash_in_slot(&mut f, SPLASH);

    f.kill_client(app);
    f.pump(3);

    assert_slot_back(&mut f, sid);
    tear_down(&mut f);
}

/// The splash asked to be maximized, which pushed its neighbour aside: the slot
/// comes back at its own size, and the neighbour comes home.
#[test]
fn a_maximized_splash_giving_its_slot_back_brings_its_neighbour_home() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    let gap = f.state().config.snap_gap;
    let slot = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    let slot_frame = f.state().visual_frame_rect(&slot).unwrap();
    let neighbour = place(&mut f, "n", (300, 300), (0, 0));
    let own = frame(&mut f, &neighbour);
    let loc = f.state().stage.position_of_i32(&neighbour).unwrap();
    let docked = (
        loc.x + (slot_frame.x_high + gap - own.x_low) as i32,
        loc.y + (slot_frame.y_low - own.y_low) as i32,
    );
    f.state()
        .map_window(StageWindow::Client(neighbour.clone()), docked, false);
    let docked = Point::from(docked);
    let (app, s, s_surface) = splash_in_slot(&mut f, (400, 300));
    assert!(
        adjacent(&mut f, &s, &neighbour),
        "precondition: the neighbour docks on the splash"
    );
    f.client(app).window(&s_surface).set_maximized();
    f.double_roundtrip(app);
    adopt_last_configure(&mut f, app, &s_surface);
    settle(&mut f);
    tick_until_settled(&mut f);
    assert_ne!(
        f.state().stage.position_of_i32(&neighbour),
        Some(docked),
        "precondition: the maximize pushed the neighbour aside"
    );

    client_close(&mut f, app, &s_surface);

    assert_slot_back(&mut f, sid);
    assert_eq!(f.state().stage.position_of_i32(&neighbour), Some(docked));
    tear_down(&mut f);
}

/// Test 26, control. A splash gone fullscreen gives no slot back, as today.
#[test]
fn a_fullscreen_splash_gives_no_slot_back() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = pending_slot(&mut f, &tmp);
    let (app, s, s_surface) = splash_in_slot(&mut f, SPLASH);
    f.client(app).window(&s_surface).set_fullscreen(None);
    f.double_roundtrip(app);
    f.client(app).window(&s_surface).ack_last_and_commit();
    f.double_roundtrip(app);
    assert!(f.state().is_window_fullscreen(&s));

    client_close(&mut f, app, &s_surface);

    assert_slot_lost(&mut f, sid);
    tear_down(&mut f);
}
