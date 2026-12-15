//! A relaunched app's splash or sign-in window is fixed at another size than
//! the stand-in the app was relaunched from. It opens in front of the stand-in
//! at its own size, the stand-in waits for as long as it is open, and the app's
//! real window then takes the stand-in's place behind it.
//!
//! The scenes share one layout, at zoom 1 with the camera on the canvas origin
//! of a 1920×1080 output: the stand-in of `app` at [`PLACE`], wholly in view
//! and, unless the user works elsewhere, focused.

use std::time::{Duration, Instant};

use driftwm::config::{Action, BTN_LEFT, BTN_RIGHT};
use driftwm::session::{self, Origin};
use driftwm::window_ext::WindowExt;
use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};
use wayland_client::Proxy;
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;

use crate::state::{FocusIntent, RelaunchCommand, StageWindow, SuspendedId};

use super::client::ClientId;
use super::input_backend::{FakeDevice, click, key_press, key_release, pointer_to, press, release};
use super::real::TempDir;
use super::relaunch::{begin_window, client_close, finish_window, inject_cache, present_token};
use super::{
    Fixture, PositionOfI32, ack_but_keep_size, adopt_last_configure, config, is_activated,
    keyboard_focus, last_configured, map_window, map_window_with_limits, park_view, server_surface,
    settle,
};

const PLACE: (i32, i32) = (400, 300);
const PLACE_SIZE: (i32, i32) = (1000, 600);
const SPLASH: (u16, u16) = (500, 300);
/// What the app's real window maps at, before it is told the place's size.
const MAIN: (u16, u16) = (640, 480);
const KEY_A: u32 = 30;
const KEY_LEFTALT: u32 = 56;

/// The server window behind `surface`, one of `app_id`'s.
fn window_of(f: &mut Fixture, app_id: &str, surface: &ClientSurface) -> Window {
    let id = surface.id().protocol_id();
    f.state()
        .stage
        .windows()
        .filter_map(|w| w.client())
        .find(|w| {
            w.app_id_or_class().unwrap_or_default() == app_id
                && server_surface(w).id().protocol_id() == id
        })
        .cloned()
        .expect("mapped")
}

/// Open the app's next window, one that can be resized.
fn open(f: &mut Fixture, app: ClientId, size: (u16, u16)) -> (Window, ClientSurface) {
    let surface = map_window(f, app, "app", size);
    (window_of(f, "app", &surface), surface)
}

/// Open the app's next window, fixed at `size`.
fn open_fixed(f: &mut Fixture, app: ClientId, size: (u16, u16)) -> (Window, ClientSurface) {
    let limit = (i32::from(size.0), i32::from(size.1));
    let surface = map_window_with_limits(f, app, "app", size, limit, limit);
    (window_of(f, "app", &surface), surface)
}

/// Start the app's next window, fixed at `size`, up to its first buffer.
fn begin_fixed(f: &mut Fixture, app: ClientId, app_id: &str, size: (u16, u16)) -> ClientSurface {
    let surface = begin_window(f, app, app_id);
    fix(f, app, &surface, size);
    surface
}

fn fix(f: &mut Fixture, app: ClientId, surface: &ClientSurface, size: (u16, u16)) {
    let window = f.client(app).window(surface);
    window.set_min_size(i32::from(size.0), i32::from(size.1));
    window.set_max_size(i32::from(size.0), i32::from(size.1));
    window.commit();
    f.roundtrip(app);
}

/// A stand-in of `app` at `pos`, being relaunched by hand.
fn relaunching(f: &mut Fixture, id: u64, pos: (i32, i32), size: (i32, i32)) -> SuspendedId {
    let sid = f
        .state()
        .insert_suspended_for_test(id, pos, Size::from(size), "app", "app");
    assert!(f.state().relaunch_suspended(sid));
    sid
}

/// The shared layout: the stand-in focused and being relaunched.
fn relaunch(f: &mut Fixture, tmp: &TempDir) -> SuspendedId {
    f.add_output(1, (1920, 1080));
    inject_cache(f, tmp, &["app"]);
    park_view(f, Point::from((0.0, 0.0)), 1.0);
    let sid = relaunching(f, 100, PLACE, PLACE_SIZE);
    f.state().focus_and_raise_suspended(sid);
    sid
}

/// [`relaunch`], but the user has gone on working in a window of another app.
fn relaunch_while_working_elsewhere(f: &mut Fixture, tmp: &TempDir) -> (SuspendedId, Window) {
    let sid = relaunch(f, tmp);
    let cid = f.add_client();
    let surface = map_window(f, cid, "other", (300, 200));
    let other = window_of(f, "other", &surface);
    f.state()
        .map_window(StageWindow::Client(other.clone()), (20, 40), false);
    f.state()
        .raise_and_focus(&other, SERIAL_COUNTER.next_serial());
    settle(f);
    park_view(f, Point::from((0.0, 0.0)), 1.0);
    (sid, other)
}

fn standin(f: &mut Fixture, sid: SuspendedId) -> StageWindow {
    StageWindow::Suspended(f.state().find_suspended(sid).expect("the stand-in stands"))
}

fn z_of(f: &mut Fixture, element: &StageWindow) -> usize {
    f.state()
        .stage
        .windows()
        .position(|w| w == element)
        .expect("on the stage")
}

fn view(f: &mut Fixture) -> (Point<f64, Logical>, f64) {
    settle(f);
    (f.state().camera(), f.state().zoom())
}

fn frame_center(f: &mut Fixture, element: &StageWindow) -> Point<f64, Logical> {
    let r = f.state().visual_frame_rect(element).expect("on the canvas");
    Point::from(((r.x_low + r.x_high) / 2.0, (r.y_low + r.y_high) / 2.0))
}

/// `splash` stands at its own size in front of the stand-in `sid`, which waits.
fn assert_in_front(f: &mut Fixture, splash: &Window, sid: SuspendedId) {
    let standin = standin(f, sid);
    let splash = StageWindow::Client(splash.clone());
    let off = frame_center(f, &splash) - frame_center(f, &standin);
    assert!(
        off.x.abs() <= 1.0 && off.y.abs() <= 1.0,
        "centred on the stand-in, off by {off:?}"
    );
    assert!(z_of(f, &splash) > z_of(f, &standin), "above the stand-in");
    assert_place(f, &standin);
    assert!(
        f.state().is_suspended_launching(sid),
        "the stand-in goes on waiting"
    );
}

/// `element` has the place: the stand-in's position.
fn assert_place(f: &mut Fixture, element: &StageWindow) {
    assert_eq!(
        f.state().stage.position_of_i32(element),
        Some(Point::from(PLACE)),
        "in the place"
    );
}

/// `window` took the stand-in's place and was told its size.
fn assert_took_place(f: &mut Fixture, app: ClientId, window: &Window, surface: &ClientSurface) {
    assert_place(f, &StageWindow::Client(window.clone()));
    assert_eq!(last_configured(f, app, surface), PLACE_SIZE, "at its size");
}

fn standin_has_the_focus(f: &mut Fixture, sid: SuspendedId) -> bool {
    f.state().window_focus == Some(FocusIntent::Suspended(sid))
}

fn focus(f: &mut Fixture, window: &Window) {
    f.state()
        .raise_and_focus(window, SERIAL_COUNTER.next_serial());
}

/// The user clicks into `window` and types.
fn use_window(f: &mut Fixture, window: &Window) {
    let at = frame_center(f, &StageWindow::Client(window.clone()));
    click(f, &FakeDevice::mouse(), at, BTN_LEFT);
    key_press(f, KEY_A);
    key_release(f, KEY_A);
}

fn stand_ins(f: &mut Fixture) -> Vec<SuspendedId> {
    f.state()
        .stage
        .windows()
        .filter_map(|w| w.suspended().map(|s| s.id))
        .collect()
}

/// Put `window` on the side of the place given by `left`, snapped to it.
fn dock_to_place(f: &mut Fixture, window: &Window, left: bool) {
    let window = StageWindow::Client(window.clone());
    let place = f
        .state()
        .stage
        .windows()
        .find(|w| w.suspended().is_some())
        .cloned()
        .expect("the stand-in stands");
    let place = f.state().visual_frame_rect(&place).unwrap();
    let gap = f.state().config.snap_gap;
    let bw = f64::from(f.state().default_border_width());
    let x = if left {
        place.x_low - gap - bw - f64::from(window.geometry().size.w)
    } else {
        place.x_high + gap + bw
    };
    f.state()
        .map_window(window.clone(), (x as i32, PLACE.1), false);
    f.state().refresh_stable_snap_rect(&window);
}

/// The window on `surface` draws itself at `size` without being asked.
fn grow(f: &mut Fixture, app: ClientId, surface: &ClientSurface, size: (i32, i32)) {
    let window = f.client(app).window(surface);
    window.set_size(size.0 as u16, size.1 as u16);
    window.attach_new_buffer();
    window.commit();
    f.double_roundtrip(app);
}

/// Move every clock the compositor sweeps on by `by`.
fn pass_time(f: &mut Fixture, by: Duration) {
    f.state().sweep_pending_relaunches(Instant::now() + by);
}

fn tear_down(f: &mut Fixture) {
    for sid in stand_ins(f) {
        f.state().dismiss_suspended(sid);
    }
    f.state().take_relaunch_spawns_for_test();
}

#[test]
fn a_fixed_splash_opens_in_front_of_the_stand_in_at_its_own_size() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let before = view(&mut f);
    let app = f.add_client();

    let (splash, surface) = open_fixed(&mut f, app, SPLASH);

    assert_in_front(&mut f, &splash, sid);
    assert_ne!(
        last_configured(&mut f, app, &surface),
        PLACE_SIZE,
        "not stretched to the place"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&splash)),
        "it has the keyboard the stand-in had"
    );
    assert!(is_activated(&splash));
    assert_eq!(view(&mut f), before, "the camera stays");
    tear_down(&mut f);
}

/// Also when a rule that goes by its title resizes it before it is placed.
#[test]
fn a_splash_without_an_app_id_opens_in_front_by_its_token() {
    for resized in [false, true] {
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config(
            "[[window_rules]]\ntitle = \"resized\"\nsize = [700, 420]\n",
        ));
        let sid = relaunch(&mut f, &tmp);
        let token = f.state().pending_relaunch_token_for_test(sid).unwrap();
        let app = f.add_client();

        let surface = begin_fixed(&mut f, app, "", SPLASH);
        present_token(&mut f, app, &surface, token);
        if resized {
            f.client(app).window(&surface).set_title("resized");
        }
        finish_window(&mut f, app, &surface, SPLASH);
        if resized {
            adopt_last_configure(&mut f, app, &surface);
        }

        let splash = window_of(&mut f, "", &surface);
        assert_in_front(&mut f, &splash, sid);
        tear_down(&mut f);
    }
}

/// An X11 toolkit's splash can state its limits at the first commit and take
/// them back before the first buffer.
#[test]
fn a_splash_that_takes_its_limits_back_before_it_maps_opens_in_front() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();

    let surface = begin_fixed(&mut f, app, "app", SPLASH);
    let window = f.client(app).window(&surface);
    window.set_min_size(0, 0);
    window.set_max_size(0, 0);
    window.commit();
    f.roundtrip(app);
    finish_window(&mut f, app, &surface, SPLASH);

    let splash = window_of(&mut f, "app", &surface);
    assert_in_front(&mut f, &splash, sid);
    tear_down(&mut f);
}

/// Open the app's next window, fixed at [`SPLASH`], under a `size` rule: one that
/// matches at its first commit, or `late`, by the title it sets with its first
/// buffer, so that it comes at its own size and is resized before it is placed.
fn open_fixed_under_a_size_rule(
    f: &mut Fixture,
    app: ClientId,
    size: (i32, i32),
    late: bool,
) -> (Window, ClientSurface) {
    let matcher = if late {
        "title = \"splash\""
    } else {
        "app_id = \"app\""
    };
    f.state().config.window_rules = config(&format!(
        "[[window_rules]]\n{matcher}\nsize = [{}, {}]\n",
        size.0, size.1
    ))
    .window_rules;
    let surface = begin_fixed(f, app, "app", SPLASH);
    f.client(app).window(&surface).set_title("splash");
    if late {
        finish_window(f, app, &surface, SPLASH);
    }
    adopt_last_configure(f, app, &surface);
    let window = window_of(f, "app", &surface);
    assert_eq!(window.geometry().size, Size::from(size), "the rule's size");
    (window, surface)
}

#[test]
fn a_size_rule_sizes_the_splash_in_front_of_the_stand_in() {
    for late in [false, true] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let sid = relaunch(&mut f, &tmp);
        let app = f.add_client();

        let (splash, _) = open_fixed_under_a_size_rule(&mut f, app, (700, 420), late);

        assert_in_front(&mut f, &splash, sid);
        tear_down(&mut f);
    }
}

#[test]
fn a_fixed_window_a_rule_gives_the_stand_ins_size_takes_the_place() {
    for late in [false, true] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        relaunch(&mut f, &tmp);
        let app = f.add_client();

        let (window, surface) = open_fixed_under_a_size_rule(&mut f, app, PLACE_SIZE, late);

        assert_took_place(&mut f, app, &window, &surface);
        assert!(stand_ins(&mut f).is_empty());
        tear_down(&mut f);
    }
}

/// The stand-in was left by a window that can't be resized: the same window
/// coming back is the size of the stand-in.
#[test]
fn a_fixed_window_of_the_stand_ins_own_size_takes_the_place() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    relaunch(&mut f, &tmp);
    let app = f.add_client();

    let (window, surface) = open_fixed(&mut f, app, (PLACE_SIZE.0 as u16, PLACE_SIZE.1 as u16));

    assert_took_place(&mut f, app, &window, &surface);
    tear_down(&mut f);
}

/// A client-decorated window's stand-in gave the top of its rect to the bar.
#[test]
fn a_fixed_client_decorated_window_coming_back_takes_the_place() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["app"]);
    let bar = f.state().config.decorations.title_bar_height;
    let (w, h) = PLACE_SIZE;
    let sid = f.state().insert_suspended_csd_for_test(
        100,
        (PLACE.0, PLACE.1 + bar),
        Size::from((w, h - bar)),
        "app",
        "app",
    );
    assert!(f.state().relaunch_suspended(sid));
    let app = f.add_client();

    let (window, surface) = open_fixed(&mut f, app, (w as u16, h as u16));

    assert_took_place(&mut f, app, &window, &surface);
    tear_down(&mut f);
}

#[test]
fn a_fixed_window_takes_the_younger_stand_in_of_its_own_size() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let older = relaunch(&mut f, &tmp);
    let younger = relaunching(&mut f, 101, (1450, 300), (300, 200));
    let app = f.add_client();

    let (window, _) = open_fixed(&mut f, app, (300, 200));

    assert_eq!(
        f.state().stage.position_of_i32(&window),
        Some(Point::from((1450, 300)))
    );
    assert!(f.state().find_suspended(younger).is_none());
    assert!(f.state().is_suspended_launching(older));
    tear_down(&mut f);
}

#[test]
fn a_second_fixed_window_is_an_ordinary_new_one() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (splash, _) = open_fixed(&mut f, app, SPLASH);

    let (second, _) = open_fixed(&mut f, app, (320, 240));

    assert_in_front(&mut f, &splash, sid);
    let standin = standin(&mut f, sid);
    let second = f
        .state()
        .visual_frame_rect(&StageWindow::Client(second))
        .unwrap();
    let place = f.state().visual_frame_rect(&standin).unwrap();
    assert!(!second.overlaps(&place), "placed beside the stand-in");
    tear_down(&mut f);
}

/// No clock runs while the splash is open, and the launch token ends with its
/// opening: an app started from it must not be taken for the one relaunched.
#[test]
fn the_stand_in_waits_for_as_long_as_the_splash_is_open() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (splash, _) = open_fixed(&mut f, app, SPLASH);

    let hour = Duration::from_secs(3600);
    f.state().age_pending_relaunch_for_test(sid, hour);
    pass_time(&mut f, hour);

    assert_in_front(&mut f, &splash, sid);
    assert_eq!(f.state().xdg_activation_state.tokens().count(), 0);

    let (main, surface) = open(&mut f, app, MAIN);
    assert_took_place(&mut f, app, &main, &surface);
    tear_down(&mut f);
}

#[test]
fn the_stand_in_stops_waiting_once_the_splash_has_gone() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (_, surface) = open_fixed(&mut f, app, SPLASH);
    f.state()
        .age_pending_relaunch_for_test(sid, Duration::from_secs(3600));

    client_close(&mut f, app, &surface);

    pass_time(&mut f, Duration::from_secs(29));
    assert!(
        f.state().is_suspended_launching(sid),
        "the usual 30 seconds start over"
    );
    pass_time(&mut f, Duration::from_secs(31));
    assert!(!f.state().is_suspended_launching(sid));
    assert!(f.state().find_suspended(sid).is_some(), "dormant again");
    tear_down(&mut f);
}

/// A stand-in closed behind the splash does not come back with it.
#[test]
fn closing_the_splash_starts_nothing_once_the_stand_in_was_closed() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (_, surface) = open_fixed(&mut f, app, SPLASH);
    f.state().dismiss_suspended(sid);

    client_close(&mut f, app, &surface);

    assert_eq!(f.counters()["pending_relaunches"], 0);
    assert_eq!(f.counters()["stage_entries"], 0);
    tear_down(&mut f);
}

/// The stand-ins of one app start one after another. A splash answers its
/// launch, so the next one starts then, not hours later when a sign-in window
/// is closed.
#[test]
fn the_next_window_of_the_app_starts_when_the_splash_opens() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["app"]);
    let first =
        f.state()
            .insert_suspended_for_test(100, PLACE, Size::from(PLACE_SIZE), "app", "app");
    let second =
        f.state()
            .insert_suspended_for_test(101, (1450, 300), Size::from((400, 500)), "app", "app");
    f.state().session_store.startup_relaunches = vec![first, second];
    f.state().start_restored_relaunches();
    assert!(!f.state().is_suspended_launching(second), "one at a time");
    let app = f.add_client();

    let (splash, surface) = open_fixed(&mut f, app, SPLASH);

    assert_in_front(&mut f, &splash, first);
    assert!(f.state().is_suspended_launching(second));
    assert_eq!(f.state().take_relaunch_spawns_for_test().len(), 2);

    client_close(&mut f, app, &surface);
    assert!(
        f.state().take_relaunch_spawns_for_test().is_empty(),
        "nothing starts again when it closes"
    );
    tear_down(&mut f);
}

#[test]
fn a_splash_that_opens_while_the_user_works_elsewhere_stays_out_of_the_way() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let (sid, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
    let before = view(&mut f);
    let app = f.add_client();

    let (splash, _) = open_fixed(&mut f, app, SPLASH);

    assert_in_front(&mut f, &splash, sid);
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&other)));
    assert!(is_activated(&other));
    assert!(!is_activated(&splash));
    assert_eq!(view(&mut f), before, "the camera stays");
    let (splash, other) = (StageWindow::Client(splash), StageWindow::Client(other));
    assert!(
        z_of(&mut f, &splash) < z_of(&mut f, &other),
        "under what was above the stand-in"
    );
    assert_eq!(
        f.state().stage.focus_history(),
        [other, splash],
        "Alt-Tab reaches it last"
    );
    tear_down(&mut f);
}

#[test]
fn a_splash_asking_for_fullscreen_gets_it_only_with_the_keyboard() {
    for elsewhere in [false, true] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let sid = if elsewhere {
            relaunch_while_working_elsewhere(&mut f, &tmp).0
        } else {
            relaunch(&mut f, &tmp)
        };
        let app = f.add_client();

        let surface = begin_fixed(&mut f, app, "app", SPLASH);
        f.client(app).window(&surface).set_fullscreen(None);
        f.roundtrip(app);
        finish_window(&mut f, app, &surface, SPLASH);

        let splash = window_of(&mut f, "app", &surface);
        assert_eq!(f.state().is_window_fullscreen(&splash), !elsewhere);
        assert!(f.state().is_suspended_launching(sid));
        tear_down(&mut f);
    }
}

#[test]
fn the_real_window_takes_the_place_behind_the_splash() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    relaunch(&mut f, &tmp);
    let before = view(&mut f);
    let app = f.add_client();
    let (splash, splash_surface) = open_fixed(&mut f, app, SPLASH);

    let (main, surface) = open(&mut f, app, MAIN);

    assert_took_place(&mut f, app, &main, &surface);
    let (below, above) = (
        StageWindow::Client(main.clone()),
        StageWindow::Client(splash),
    );
    assert!(z_of(&mut f, &below) < z_of(&mut f, &above));
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&main)));
    assert!(is_activated(&main));
    assert_eq!(view(&mut f), before, "the camera stays");

    client_close(&mut f, app, &splash_surface);

    assert_took_place(&mut f, app, &main, &surface);
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&main)));
    assert_eq!(view(&mut f), before);
    assert!(stand_ins(&mut f).is_empty(), "nothing starts launching");
    assert_eq!(f.counters()["pending_relaunches"], 0);
    tear_down(&mut f);
}

/// Another window is in the focus history and must not be picked instead.
#[test]
fn a_splash_closing_first_hands_the_keyboard_back_to_the_stand_in() {
    for used in [false, true] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let (sid, _) = relaunch_while_working_elsewhere(&mut f, &tmp);
        f.state().focus_and_raise_suspended(sid);
        let before = view(&mut f);
        let app = f.add_client();
        let (splash, splash_surface) = open_fixed(&mut f, app, SPLASH);
        if used {
            use_window(&mut f, &splash);
        }

        client_close(&mut f, app, &splash_surface);

        assert!(standin_has_the_focus(&mut f, sid));
        assert!(f.state().is_suspended_launching(sid));
        assert_eq!(view(&mut f), before, "the camera stays");

        let (main, surface) = open(&mut f, app, MAIN);

        assert_took_place(&mut f, app, &main, &surface);
        assert_eq!(keyboard_focus(&mut f), Some(server_surface(&main)));
        assert_eq!(view(&mut f), before);
        tear_down(&mut f);
    }
}

/// The place reaches past the screen's edge, where the choice a closing window
/// makes otherwise would pan to it.
#[test]
fn a_splash_closing_with_the_keyboard_hands_it_to_the_real_window() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (splash, splash_surface) = open_fixed(&mut f, app, SPLASH);
    let (main, surface) = open(&mut f, app, MAIN);
    adopt_last_configure(&mut f, app, &surface);
    focus(&mut f, &splash);
    park_view(&mut f, Point::from((700.0, 0.0)), 1.0);
    let before = view(&mut f);

    client_close(&mut f, app, &splash_surface);

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&main)));
    assert_eq!(view(&mut f), before, "the camera stays");
    tear_down(&mut f);
}

#[test]
fn a_splash_closing_without_the_keyboard_leaves_it_where_it_is() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let (sid, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
    let app = f.add_client();
    let (_, splash_surface) = open_fixed(&mut f, app, SPLASH);

    client_close(&mut f, app, &splash_surface);

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&other)));
    assert!(f.state().is_suspended_launching(sid));
    tear_down(&mut f);
}

/// With the place out of sight, the keyboard goes to a window the user can see.
#[test]
fn a_splash_closing_with_its_place_off_screen_leaves_the_keyboard_in_view() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let (sid, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
    f.state().focus_and_raise_suspended(sid);
    let app = f.add_client();
    let (_, splash_surface) = open_fixed(&mut f, app, SPLASH);
    f.state()
        .map_window(StageWindow::Client(other.clone()), (5000, 100), false);
    park_view(&mut f, Point::from((4500.0, 0.0)), 1.0);

    client_close(&mut f, app, &splash_surface);

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&other)));
    tear_down(&mut f);
}

#[test]
fn a_fullscreen_splash_keeps_the_keyboard_as_the_real_window_takes_the_place() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    relaunch(&mut f, &tmp);
    let app = f.add_client();
    let splash_surface = begin_fixed(&mut f, app, "app", SPLASH);
    f.client(app).window(&splash_surface).set_fullscreen(None);
    f.roundtrip(app);
    finish_window(&mut f, app, &splash_surface, SPLASH);
    let splash = window_of(&mut f, "app", &splash_surface);

    let (main, surface) = open(&mut f, app, MAIN);

    assert_took_place(&mut f, app, &main, &surface);
    assert!(f.state().is_window_fullscreen(&splash));
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&splash)));
    tear_down(&mut f);
}

#[test]
fn a_used_sign_in_window_leaves_no_stand_in_of_its_own() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config("[session]\nsuspend_on_close = true\n"));
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (sign_in, surface) = open_fixed(&mut f, app, SPLASH);
    use_window(&mut f, &sign_in);

    client_close(&mut f, app, &surface);

    assert_eq!(stand_ins(&mut f), [sid]);
    tear_down(&mut f);
}

#[test]
fn suspending_the_sign_in_window_leaves_one_and_lets_the_first_go() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (_, surface) = open_fixed(&mut f, app, SPLASH);

    f.state().execute_action(&Action::SuspendWindow);
    f.roundtrip(app);
    client_close(&mut f, app, &surface);

    assert_eq!(stand_ins(&mut f).len(), 2);
    assert!(f.state().is_suspended_launching(sid));
    pass_time(&mut f, Duration::from_secs(31));
    assert!(!f.state().is_suspended_launching(sid), "no longer held");
    tear_down(&mut f);
}

/// An app that hands a later launch to the window it has open moves that window
/// into the later stand-in's slot.
#[test]
fn a_splash_that_moves_into_another_stand_ins_slot_lets_the_first_go() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (splash, surface) = open_fixed(&mut f, app, SPLASH);
    let later = relaunching(&mut f, 101, (1450, 300), (300, 200));
    let token = f.state().pending_relaunch_token_for_test(later).unwrap();

    present_token(&mut f, app, &surface, token);

    assert_eq!(
        f.state().stage.position_of_i32(&splash),
        Some(Point::from((1450, 300)))
    );
    pass_time(&mut f, Duration::from_secs(31));
    assert!(!f.state().is_suspended_launching(sid), "no longer held");
    tear_down(&mut f);
}

#[test]
fn a_splash_whose_client_dies_lets_the_stand_in_go() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    open_fixed(&mut f, app, SPLASH);

    f.kill_client(app);
    f.pump(10);

    assert_eq!(f.counters()["front_windows"], 0);
    assert!(standin_has_the_focus(&mut f, sid));
    pass_time(&mut f, Duration::from_secs(31));
    assert!(!f.state().is_suspended_launching(sid));
    tear_down(&mut f);
}

#[test]
fn the_splash_stays_in_front_of_a_stand_in_that_is_clicked_or_dragged() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (splash, _) = open_fixed(&mut f, app, SPLASH);
    let splash = StageWindow::Client(splash);
    let standin = standin(&mut f, sid);
    let mouse = FakeDevice::mouse();

    let beside_the_splash = Point::from(PLACE).to_f64() + Point::from((40.0, 560.0));
    click(&mut f, &mouse, beside_the_splash, BTN_LEFT);

    assert!(standin_has_the_focus(&mut f, sid));
    assert!(z_of(&mut f, &splash) > z_of(&mut f, &standin));

    let bar = f64::from(f.state().config.decorations.title_bar_height);
    let grip = Point::from(PLACE).to_f64() + Point::from((200.0, -bar / 2.0));
    pointer_to(&mut f, &mouse, grip);
    press(&mut f, &mouse, BTN_LEFT);
    pointer_to(&mut f, &mouse, grip + Point::from((90.0, 60.0)));
    assert!(z_of(&mut f, &splash) > z_of(&mut f, &standin));
    release(&mut f, &mouse, BTN_LEFT);

    assert_ne!(
        f.state().stage.position_of_i32(&standin),
        Some(Point::from(PLACE)),
        "it was dragged"
    );
    assert!(z_of(&mut f, &splash) > z_of(&mut f, &standin));
    tear_down(&mut f);
}

#[test]
fn the_splash_stays_in_front_of_a_stand_in_a_growing_neighbour_pushes() {
    for by_hand in [true, false] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let (sid, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
        dock_to_place(&mut f, &other, true);
        let app = f.add_client();
        let (splash, _) = open_fixed(&mut f, app, SPLASH);
        let splash = StageWindow::Client(splash);
        let standin = standin(&mut f, sid);

        if by_hand {
            let mouse = FakeDevice::mouse();
            let at = frame_center(&mut f, &StageWindow::Client(other)) + Point::from((120.0, 0.0));
            key_press(&mut f, KEY_LEFTALT);
            pointer_to(&mut f, &mouse, at);
            press(&mut f, &mouse, BTN_RIGHT);
            pointer_to(&mut f, &mouse, at + Point::from((60.0, 0.0)));
            release(&mut f, &mouse, BTN_RIGHT);
            key_release(&mut f, KEY_LEFTALT);
        } else {
            f.state().execute_action(&Action::FitWindowSnapped);
        }

        assert_ne!(
            f.state().stage.position_of_i32(&standin),
            Some(Point::from(PLACE)),
            "it was pushed"
        );
        assert!(z_of(&mut f, &splash) > z_of(&mut f, &standin));
        tear_down(&mut f);
    }
}

/// The splash is what a new window would be placed beside: with the keyboard,
/// and, with the keyboard on a window out of view, as the one nearest the middle
/// of the screen. The place stands for it, with the stand-in there and with the
/// real window.
#[test]
fn another_apps_window_opens_beside_the_place_and_off_the_splash() {
    for (focused, taken) in [(true, false), (true, true), (false, false), (false, true)] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let (sid, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
        f.state().focus_and_raise_suspended(sid);
        f.state()
            .map_window(StageWindow::Client(other.clone()), (5000, 100), false);
        let app = f.add_client();
        let (splash, _) = open_fixed(&mut f, app, SPLASH);
        let place = if taken {
            let (main, surface) = open(&mut f, app, MAIN);
            adopt_last_configure(&mut f, app, &surface);
            StageWindow::Client(main)
        } else {
            standin(&mut f, sid)
        };
        focus(&mut f, if focused { &splash } else { &other });
        park_view(&mut f, Point::from((0.0, 0.0)), 1.0);

        let cid = f.add_client();
        let surface = map_window(&mut f, cid, "third", (300, 200));

        let third = StageWindow::Client(window_of(&mut f, "third", &surface));
        let third = f.state().visual_frame_rect(&third).unwrap();
        let splash = StageWindow::Client(splash);
        let splash = f.state().visual_frame_rect(&splash).unwrap();
        let place = f.state().visual_frame_rect(&place).unwrap();
        let case = format!("splash focused: {focused}, place taken: {taken}");
        assert!(!third.overlaps(&splash), "off the splash ({case})");
        assert!(!third.overlaps(&place), "off the place ({case})");
        let gap = f.state().config.snap_gap;
        assert!(
            driftwm::layout::cluster::adjacent_side(&place, &third, gap).is_some(),
            "docked to the place ({case})"
        );
        tear_down(&mut f);
    }
}

/// One start of the app is one window after the next login, the focused one if
/// the splash was.
#[test]
fn a_session_saved_with_the_splash_open_holds_the_place_alone() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config("[session]\nrestore_windows = true\n"));
    relaunch(&mut f, &tmp);
    let path = tmp.path().join("session.json");
    f.state().session_store.path = Some(path.clone());
    let app = f.add_client();
    let (splash, _) = open_fixed(&mut f, app, SPLASH);

    let assert_saved_once = |f: &mut Fixture, when: &str| {
        focus(f, &splash);
        f.state().session_store_write_now();
        let saved = session::read(&path).entries;
        assert_eq!(saved.len(), 1, "{when}");
        assert!(saved[0].size[0] >= PLACE_SIZE.0, "the place, {when}");
        assert!(saved[0].focused, "{when}");
    };
    assert_saved_once(&mut f, "with the stand-in waiting");

    let (_, surface) = open(&mut f, app, MAIN);
    adopt_last_configure(&mut f, app, &surface);

    assert_saved_once(&mut f, "with the real window there");
    tear_down(&mut f);
}

#[test]
fn a_splash_whose_stand_in_was_closed_is_saved_as_itself() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config("[session]\nrestore_windows = true\n"));
    let sid = relaunch(&mut f, &tmp);
    let path = tmp.path().join("session.json");
    f.state().session_store.path = Some(path.clone());
    let app = f.add_client();
    open_fixed(&mut f, app, SPLASH);

    f.state().dismiss_suspended(sid);
    f.state().session_store_write_now();

    assert_eq!(session::read(&path).entries.len(), 1);
    tear_down(&mut f);
}

/// The splash stands inside the real window's rect, so the two overlap
/// whatever the real window does.
#[test]
fn a_real_window_that_grows_behind_the_splash_stays_in_its_place() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let (_, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
    dock_to_place(&mut f, &other, false);
    let app = f.add_client();
    open_fixed(&mut f, app, SPLASH);
    let (main, surface) = open(&mut f, app, MAIN);
    adopt_last_configure(&mut f, app, &surface);

    grow(&mut f, app, &surface, (PLACE_SIZE.0, PLACE_SIZE.1 + 80));

    assert_eq!(main.geometry().size.h, PLACE_SIZE.1 + 80, "it grew");
    assert_place(&mut f, &StageWindow::Client(main));
    tear_down(&mut f);
}

/// One that adopts as it maps, so that nothing but the adoption can put it into
/// the Alt-Tab history. It is in there once, also after it was used.
#[test]
fn alt_tab_reaches_a_window_that_took_its_place_without_the_keyboard() {
    for behind_a_splash in [false, true] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let (_, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
        let app = f.add_client();
        let splash = behind_a_splash.then(|| open_fixed(&mut f, app, SPLASH).0);

        let (main, surface) = open(&mut f, app, MAIN);

        assert_took_place(&mut f, app, &main, &surface);
        assert_eq!(keyboard_focus(&mut f), Some(server_surface(&other)));
        let mut cycle = vec![StageWindow::Client(other)];
        cycle.extend(splash.map(StageWindow::Client));
        cycle.push(StageWindow::Client(main.clone()));
        assert_eq!(f.state().stage.focus_history(), cycle);

        focus(&mut f, &main);

        cycle.rotate_right(1);
        assert_eq!(f.state().stage.focus_history(), cycle);
        tear_down(&mut f);
    }
}

/// A window that is open already and is handed a later launch while another one
/// has the keyboard.
#[test]
fn a_window_moving_into_a_place_keeps_its_turn_in_alt_tab() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["app"]);
    let client = f.add_client();
    let mut by_age = Vec::new();
    for app_id in ["older", "app", "newer"] {
        let surface = map_window(&mut f, client, app_id, (300, 200));
        by_age.push((window_of(&mut f, app_id, &surface), surface));
    }
    let cycle: Vec<StageWindow> = by_age
        .iter()
        .rev()
        .map(|(window, _)| StageWindow::Client(window.clone()))
        .collect();
    assert_eq!(f.state().stage.focus_history(), cycle);
    let sid = relaunching(&mut f, 100, PLACE, PLACE_SIZE);
    let token = f.state().pending_relaunch_token_for_test(sid).unwrap();

    let (window, surface) = by_age[1].clone();
    present_token(&mut f, client, &surface, token);

    assert_took_place(&mut f, client, &window, &surface);
    assert_eq!(f.state().stage.focus_history(), cycle);
    tear_down(&mut f);
}

fn assert_centred_on(f: &mut Fixture, window: &Window, place: &StageWindow) {
    let off = frame_center(f, &StageWindow::Client(window.clone())) - frame_center(f, place);
    assert!(
        off.x.abs() <= 1.0 && off.y.abs() <= 1.0,
        "centred on the place, off by {off:?}"
    );
}

/// The slot given back by a first window that closed untouched is a stand-in
/// with no launch token, matched by app id alone.
#[test]
fn a_second_fixed_window_leaves_a_stand_in_that_was_given_back_waiting() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (_, first) = open(&mut f, app, MAIN);
    client_close(&mut f, app, &first);
    assert_eq!(stand_ins(&mut f), [sid], "the slot is given back");
    let (splash, _) = open_fixed(&mut f, app, SPLASH);

    open_fixed(&mut f, app, (320, 240));

    assert_in_front(&mut f, &splash, sid);
    assert_eq!(stand_ins(&mut f), [sid]);
    tear_down(&mut f);
}

#[test]
fn two_stand_ins_of_one_app_each_get_their_real_window_behind_their_own_splash() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let first = relaunch(&mut f, &tmp);
    let second = relaunching(&mut f, 101, (1450, 300), (300, 200));
    let app = f.add_client();
    let (splash_one, splash_one_surface) = open_fixed(&mut f, app, SPLASH);
    let (splash_two, _) = open_fixed(&mut f, app, (320, 240));

    for (splash, sid) in [(&splash_one, first), (&splash_two, second)] {
        let standin = standin(&mut f, sid);
        assert_centred_on(&mut f, splash, &standin);
        assert!(f.state().is_suspended_launching(sid));
    }

    let (main_one, _) = open(&mut f, app, MAIN);
    let (main_two, _) = open(&mut f, app, MAIN);

    let mut places = [main_one, main_two].map(|w| f.state().stage.position_of_i32(&w).unwrap());
    places.sort_by_key(|p| (p.x, p.y));
    assert_eq!(places, [Point::from(PLACE), Point::from((1450, 300))]);
    assert!(stand_ins(&mut f).is_empty());

    f.state().take_relaunch_spawns_for_test();
    client_close(&mut f, app, &splash_one_surface);
    assert!(
        f.state().take_relaunch_spawns_for_test().is_empty(),
        "nothing starts again when the first splash closes"
    );
    tear_down(&mut f);
}

#[test]
fn the_real_window_leaves_the_users_other_work_alone_and_alt_tab_reaches_both() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let (_, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
    let app = f.add_client();
    let (splash, _) = open_fixed(&mut f, app, SPLASH);
    let before = view(&mut f);

    let (main, surface) = open(&mut f, app, MAIN);

    assert_took_place(&mut f, app, &main, &surface);
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&other)));
    assert!(is_activated(&other));
    assert!(!is_activated(&main));
    assert_eq!(view(&mut f), before, "the camera stays");
    let (other, splash, main) = (
        StageWindow::Client(other),
        StageWindow::Client(splash),
        StageWindow::Client(main),
    );
    assert!(z_of(&mut f, &main) < z_of(&mut f, &other));
    assert!(z_of(&mut f, &splash) < z_of(&mut f, &other));
    assert_eq!(f.state().stage.focus_history(), [other, splash, main]);
    tear_down(&mut f);
}

#[test]
fn a_splash_opening_while_the_stand_in_is_dragged_opens_where_it_is_and_the_drag_goes_on() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let standin = standin(&mut f, sid);
    let app = f.add_client();
    let mouse = FakeDevice::mouse();
    let bar = f64::from(f.state().config.decorations.title_bar_height);
    let grip = Point::from(PLACE).to_f64() + Point::from((200.0, -bar / 2.0));
    pointer_to(&mut f, &mouse, grip);
    press(&mut f, &mouse, BTN_LEFT);
    pointer_to(&mut f, &mouse, grip + Point::from((90.0, 60.0)));
    let held = f.state().stage.position_of_i32(&standin);
    assert_ne!(held, Some(Point::from(PLACE)), "precondition: dragged");

    let (splash, _) = open_fixed(&mut f, app, SPLASH);

    assert_centred_on(&mut f, &splash, &standin);
    pointer_to(&mut f, &mouse, grip + Point::from((180.0, 120.0)));
    assert_ne!(
        f.state().stage.position_of_i32(&standin),
        held,
        "the drag went on"
    );
    release(&mut f, &mouse, BTN_LEFT);
    assert!(z_of(&mut f, &StageWindow::Client(splash)) > z_of(&mut f, &standin));
    assert!(f.state().is_suspended_launching(sid));
    tear_down(&mut f);
}

#[test]
fn a_real_window_arriving_while_the_stand_in_is_dragged_takes_the_place_it_is_dropped_at() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let standin = standin(&mut f, sid);
    let app = f.add_client();
    open_fixed(&mut f, app, SPLASH);
    let mouse = FakeDevice::mouse();
    let bar = f64::from(f.state().config.decorations.title_bar_height);
    let grip = Point::from(PLACE).to_f64() + Point::from((200.0, -bar / 2.0));
    pointer_to(&mut f, &mouse, grip);
    press(&mut f, &mouse, BTN_LEFT);
    pointer_to(&mut f, &mouse, grip + Point::from((90.0, 60.0)));

    let (main, _) = open(&mut f, app, MAIN);

    assert!(f.state().is_suspended_launching(sid), "still waiting");
    pointer_to(&mut f, &mouse, grip + Point::from((180.0, 120.0)));
    let dropped = f.state().stage.position_of_i32(&standin);
    release(&mut f, &mouse, BTN_LEFT);
    f.pump(1);

    assert_ne!(dropped, Some(Point::from(PLACE)), "it was dragged");
    assert_eq!(f.state().stage.position_of_i32(&main), dropped);
    assert!(stand_ins(&mut f).is_empty());
    tear_down(&mut f);
}

/// The stand-in is gone, so its place is nobody's: nothing waits for the app.
#[test]
fn a_real_window_after_the_stand_in_was_closed_behind_the_splash_is_an_ordinary_new_one() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    open_fixed(&mut f, app, SPLASH);
    f.state().dismiss_suspended(sid);

    let (main, _) = open(&mut f, app, MAIN);

    assert_eq!(
        main.geometry().size,
        Size::from((i32::from(MAIN.0), i32::from(MAIN.1)))
    );
    assert_ne!(
        f.state().stage.position_of_i32(&main),
        Some(Point::from(PLACE))
    );
    assert!(stand_ins(&mut f).is_empty());
    assert_eq!(f.counters()["pending_relaunches"], 0);
    tear_down(&mut f);
}

/// The token is the stand-in's: another app showing it is not the relaunch.
#[test]
fn another_apps_window_showing_the_launch_token_is_not_adopted_while_the_splash_is_open() {
    for token_before_it_maps in [true, false] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let sid = relaunch(&mut f, &tmp);
        let token = f.state().pending_relaunch_token_for_test(sid).unwrap();
        let app = f.add_client();
        let (splash, _) = open_fixed(&mut f, app, SPLASH);
        let cid = f.add_client();

        let surface = if token_before_it_maps {
            let surface = begin_window(&mut f, cid, "other");
            present_token(&mut f, cid, &surface, token);
            finish_window(&mut f, cid, &surface, (300, 200));
            surface
        } else {
            let surface = map_window(&mut f, cid, "other", (300, 200));
            present_token(&mut f, cid, &surface, token);
            surface
        };

        let other = window_of(&mut f, "other", &surface);
        assert_ne!(
            f.state().stage.position_of_i32(&other),
            Some(Point::from(PLACE)),
            "token shown before it maps: {token_before_it_maps}"
        );
        assert_in_front(&mut f, &splash, sid);
        tear_down(&mut f);
    }
}

/// Another window out of view would be the ordinary choice, and the camera
/// would go there.
#[test]
fn a_splash_closing_while_nothing_has_the_keyboard_moves_neither_keyboard_nor_camera() {
    for real_window_there in [false, true] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let (_, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
        f.state()
            .map_window(StageWindow::Client(other), (5000, 100), false);
        let app = f.add_client();
        let (_, splash_surface) = open_fixed(&mut f, app, SPLASH);
        if real_window_there {
            open(&mut f, app, MAIN);
        }
        f.state()
            .clear_focus_to_empty_canvas(SERIAL_COUNTER.next_serial());
        let before = view(&mut f);

        client_close(&mut f, app, &splash_surface);

        assert_eq!(
            keyboard_focus(&mut f),
            None,
            "real window there: {real_window_there}"
        );
        assert_eq!(view(&mut f), before, "the camera stays");
        tear_down(&mut f);
    }
}

/// The stand-in was closed by the user, so the fixed window is the only thing
/// the app has left: closing it leaves a stand-in like any window.
#[test]
fn a_fixed_window_whose_stand_in_was_closed_leaves_a_stand_in_of_its_own_when_it_closes() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config("[session]\nsuspend_on_close = true\n"));
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (window, surface) = open_fixed(&mut f, app, SPLASH);
    use_window(&mut f, &window);
    f.state().dismiss_suspended(sid);

    client_close(&mut f, app, &surface);

    assert_eq!(stand_ins(&mut f).len(), 1);
    tear_down(&mut f);
}

/// The app may come back later still: the stand-in goes dormant, like one whose
/// app never opened a window. So does one an earlier splash, that could be
/// resized, had taken and given back.
#[test]
fn a_fixed_window_long_after_the_splash_closed_leaves_the_stand_in_standing() {
    for given_back in [false, true] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let sid = relaunch(&mut f, &tmp);
        let app = f.add_client();
        if given_back {
            let (_, first) = open(&mut f, app, MAIN);
            assert!(
                stand_ins(&mut f).is_empty(),
                "precondition: it took the slot"
            );
            client_close(&mut f, app, &first);
            assert_eq!(stand_ins(&mut f), [sid], "precondition: and gave it back");
        }
        let (_, surface) = open_fixed(&mut f, app, SPLASH);
        client_close(&mut f, app, &surface);
        f.state()
            .age_pending_relaunch_for_test(sid, Duration::from_secs(6));

        let (late, _) = open_fixed(&mut f, app, SPLASH);

        let standin = standin(&mut f, sid);
        let late = f
            .state()
            .visual_frame_rect(&StageWindow::Client(late))
            .unwrap();
        let place = f.state().visual_frame_rect(&standin).unwrap();
        assert!(!late.overlaps(&place), "an ordinary new window");
        tear_down(&mut f);
    }
}

/// Hidden first and closed later, it is the same splash: it leaves the keyboard
/// to the stand-in and no stand-in of its own.
#[test]
fn a_splash_that_hides_without_closing_lets_the_stand_in_go() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config("[session]\nsuspend_on_close = true\n"));
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (splash, surface) = open_fixed(&mut f, app, SPLASH);
    use_window(&mut f, &splash);
    f.state()
        .age_pending_relaunch_for_test(sid, Duration::from_secs(3600));

    let window = f.client(app).window(&surface);
    window.attach_null();
    window.commit();
    f.double_roundtrip(app);

    pass_time(&mut f, Duration::from_secs(29));
    assert!(
        f.state().is_suspended_launching(sid),
        "the usual 30 seconds start over"
    );
    f.state()
        .age_pending_relaunch_for_test(sid, Duration::from_secs(20));

    client_close(&mut f, app, &surface);

    assert_eq!(stand_ins(&mut f), [sid]);
    assert!(standin_has_the_focus(&mut f, sid));
    pass_time(&mut f, Duration::from_secs(11));
    assert!(
        !f.state().is_suspended_launching(sid),
        "they ran since it hid"
    );
    tear_down(&mut f);
}

/// A game that opens small and grows to its size was the real window all along.
/// It is snapped to the place's neighbour from the start, as the place is, and
/// grows in place all the same.
#[test]
fn a_front_window_that_grows_to_the_stand_ins_size_takes_the_place() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let (sid, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
    dock_to_place(&mut f, &other, false);
    f.state().focus_and_raise_suspended(sid);
    let app = f.add_client();
    let as_wide_as_the_place = (PLACE_SIZE.0 as u16, 500);
    let (game, surface) = open_fixed(&mut f, app, as_wide_as_the_place);
    let before = view(&mut f);

    grow(&mut f, app, &surface, PLACE_SIZE);

    assert_took_place(&mut f, app, &game, &surface);
    assert!(stand_ins(&mut f).is_empty());
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&game)));
    assert_eq!(view(&mut f), before, "the camera stays");

    grow(&mut f, app, &surface, (900, 500));
    grow(&mut f, app, &surface, PLACE_SIZE);
    assert_place(&mut f, &StageWindow::Client(game));
    tear_down(&mut f);
}

/// It covered its own place from the start, so growing over more of it is no
/// collision to move out of.
#[test]
fn a_front_window_snapped_to_the_places_neighbour_grows_where_it_is() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let (sid, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
    dock_to_place(&mut f, &other, false);
    f.state().focus_and_raise_suspended(sid);
    let app = f.add_client();
    let as_wide_as_the_place = (PLACE_SIZE.0 as u16, 500);
    let (splash, surface) = open_fixed(&mut f, app, as_wide_as_the_place);
    let opened = f.state().stage.position_of_i32(&splash);

    grow(&mut f, app, &surface, (PLACE_SIZE.0, 560));

    assert_eq!(f.state().stage.position_of_i32(&splash), opened);
    assert_eq!(stand_ins(&mut f), [sid]);
    tear_down(&mut f);
}

/// The stand-in stands under the window the user works in, and so does the
/// window that takes its place, unless the user has gone to it by then.
#[test]
fn a_front_window_taking_the_place_stays_above_other_windows_only_with_the_keyboard() {
    for used in [false, true] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let (_, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
        let app = f.add_client();
        let (game, surface) = open_fixed(&mut f, app, SPLASH);
        if used {
            use_window(&mut f, &game);
        }

        grow(&mut f, app, &surface, PLACE_SIZE);

        assert_took_place(&mut f, app, &game, &surface);
        let focused = if used { &game } else { &other };
        assert_eq!(keyboard_focus(&mut f), Some(server_surface(focused)));
        let (game, other) = (StageWindow::Client(game), StageWindow::Client(other));
        assert_eq!(z_of(&mut f, &game) > z_of(&mut f, &other), used);
        tear_down(&mut f);
    }
}

#[test]
fn a_front_window_that_grows_to_another_size_stays_in_front() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (splash, surface) = open_fixed(&mut f, app, SPLASH);

    grow(&mut f, app, &surface, (PLACE_SIZE.0, PLACE_SIZE.1 - 2));

    assert!(f.state().is_suspended_launching(sid));
    let (splash, standin) = (StageWindow::Client(splash), standin(&mut f, sid));
    assert_place(&mut f, &standin);
    assert!(z_of(&mut f, &splash) > z_of(&mut f, &standin));
    tear_down(&mut f);
}

/// A stand-in can be of the size a maximized or fullscreen window has, and a
/// pinned window is off the canvas, where the place is.
#[test]
fn a_front_window_the_user_maximizes_or_pins_leaves_the_place_free() {
    for action in [
        Action::FitWindow,
        Action::ToggleFullscreen,
        Action::TogglePinToScreen,
    ] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let sid = relaunch(&mut f, &tmp);
        let app = f.add_client();
        let (splash, surface) = open_fixed(&mut f, app, SPLASH);
        f.state().execute_action(&action);
        f.roundtrip(app);
        let size = match last_configured(&mut f, app, &surface) {
            (0, 0) => (i32::from(SPLASH.0), i32::from(SPLASH.1)),
            asked => asked,
        };
        let standin = standin(&mut f, sid);
        standin.suspended().unwrap().size.set(Size::from(size));

        grow(&mut f, app, &surface, size);

        assert_eq!(splash.geometry().size, Size::from(size));
        assert_eq!(stand_ins(&mut f), [sid], "{action}");
        assert!(f.state().is_suspended_launching(sid), "{action}");
        tear_down(&mut f);
    }
}

/// Open a front window that can be resized and maximize it, or make it
/// fullscreen, over a stand-in of the size it then has.
fn open_at_the_stand_ins_size_by(
    f: &mut Fixture,
    app: ClientId,
    sid: SuspendedId,
    action: &Action,
) -> (Window, ClientSurface) {
    let (splash, surface) = open_fixed(f, app, SPLASH);
    fix(f, app, &surface, (0, 0));
    f.state().execute_action(action);
    let size = last_configured(f, app, &surface);
    let standin = standin(f, sid);
    standin.suspended().unwrap().size.set(Size::from(size));
    adopt_last_configure(f, app, &surface);
    assert_eq!(splash.geometry().size, Size::from(size), "precondition");
    (splash, surface)
}

/// Apps ack the size they go back to and draw another frame at the old one.
#[test]
fn a_front_window_leaving_maximized_or_fullscreen_goes_back_to_its_own_size() {
    for action in [Action::FitWindow, Action::ToggleFullscreen] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let sid = relaunch(&mut f, &tmp);
        let app = f.add_client();
        let (_, surface) = open_at_the_stand_ins_size_by(&mut f, app, sid, &action);

        f.state().execute_action(&action);
        f.double_roundtrip(app);
        ack_but_keep_size(&mut f, app, &surface);
        assert_eq!(stand_ins(&mut f), [sid], "{action}");
        let own = (i32::from(SPLASH.0), i32::from(SPLASH.1));
        assert_eq!(last_configured(&mut f, app, &surface), own, "{action}");
        grow(&mut f, app, &surface, own);

        assert_eq!(stand_ins(&mut f), [sid], "{action}");
        assert!(f.state().is_suspended_launching(sid), "{action}");
        tear_down(&mut f);
    }
}

/// The drag ends the maximizing, and the window is still of the stand-in's size
/// when it draws its first frame under it.
#[test]
fn a_maximized_front_window_keeps_the_size_its_border_is_dragged_to() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (splash, surface) = open_at_the_stand_ins_size_by(&mut f, app, sid, &Action::FitWindow);
    let Size { w, h, .. } = splash.geometry().size;
    let mouse = FakeDevice::mouse();
    let at = frame_center(&mut f, &StageWindow::Client(splash.clone()))
        + Point::from((f64::from(w) / 2.0 - 100.0, f64::from(h) / 2.0 - 100.0));
    key_press(&mut f, KEY_LEFTALT);
    pointer_to(&mut f, &mouse, at);
    press(&mut f, &mouse, BTN_RIGHT);
    grow(&mut f, app, &surface, (w, h));

    pointer_to(&mut f, &mouse, at - Point::from((300.0, 200.0)));
    f.double_roundtrip(app);
    adopt_last_configure(&mut f, app, &surface);
    release(&mut f, &mouse, BTN_RIGHT);
    key_release(&mut f, KEY_LEFTALT);
    f.double_roundtrip(app);
    adopt_last_configure(&mut f, app, &surface);
    f.pump(1);

    assert_eq!(splash.geometry().size, Size::from((w - 300, h - 200)));
    assert_eq!(stand_ins(&mut f), [sid]);
    assert!(f.state().is_suspended_launching(sid));
    tear_down(&mut f);
}

/// A launcher in front of the stand-in of its game, which was suspended while
/// the launcher stayed open.
fn open_launcher_of_a_suspended_game(
    f: &mut Fixture,
    tmp: &TempDir,
) -> (ClientId, Window, ClientSurface, SuspendedId) {
    relaunch(f, tmp);
    let app = f.add_client();
    let (launcher, launcher_surface) = open_fixed(f, app, SPLASH);
    let (game, surface) = open(f, app, MAIN);
    adopt_last_configure(f, app, &surface);
    focus(f, &game);
    f.state().execute_action(&Action::SuspendWindow);
    client_close(f, app, &surface);
    let left = stand_ins(f);
    assert_eq!(left.len(), 1, "precondition: the game was suspended");
    (app, launcher, launcher_surface, left[0])
}

/// The launcher that stays open is not the app coming back to the stand-in its
/// game left, nor what a new relaunch of the game is waiting for.
#[test]
fn a_launcher_growing_in_front_of_the_stand_in_its_game_left_stays_in_front() {
    for relaunched in [false, true] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let (app, _, launcher, left) = open_launcher_of_a_suspended_game(&mut f, &tmp);
        if relaunched {
            assert!(f.state().relaunch_suspended(left));
        }

        grow(&mut f, app, &launcher, PLACE_SIZE);

        assert_eq!(stand_ins(&mut f), [left], "relaunched: {relaunched}");
        tear_down(&mut f);
    }
}

/// Dropped clear of the window, the stand-in does not pull it along.
#[test]
fn a_front_window_growing_while_the_stand_in_is_dragged_takes_the_place_if_dropped_under_it() {
    for (by, under_it) in [((180.0, 120.0), true), ((-1000.0, 120.0), false)] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let sid = relaunch(&mut f, &tmp);
        let standin = standin(&mut f, sid);
        let app = f.add_client();
        let (game, surface) = open_fixed(&mut f, app, SPLASH);
        let mouse = FakeDevice::mouse();
        let bar = f64::from(f.state().config.decorations.title_bar_height);
        let grip = Point::from(PLACE).to_f64() + Point::from((800.0, -bar / 2.0));
        pointer_to(&mut f, &mouse, grip);
        press(&mut f, &mouse, BTN_LEFT);
        pointer_to(&mut f, &mouse, grip + Point::from((90.0, 60.0)));
        let opened = f.state().stage.position_of_i32(&game);

        grow(&mut f, app, &surface, PLACE_SIZE);

        assert!(f.state().is_suspended_launching(sid), "still dragged");
        pointer_to(&mut f, &mouse, grip + Point::from(by));
        let dropped = f.state().stage.position_of_i32(&standin);
        release(&mut f, &mouse, BTN_LEFT);
        f.pump(1);

        assert_ne!(dropped, Some(Point::from(PLACE)), "it was dragged");
        let (place, left) = if under_it {
            (dropped, vec![])
        } else {
            (opened, vec![sid])
        };
        assert_eq!(f.state().stage.position_of_i32(&game), place);
        assert_eq!(stand_ins(&mut f), left);
        tear_down(&mut f);
    }
}

/// Its size has nothing to do with it: the app answers the relaunch with the
/// window it has open.
#[test]
fn a_launcher_given_the_stand_ins_token_during_a_drag_takes_the_place_at_the_drop() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let (app, launcher, surface, left) = open_launcher_of_a_suspended_game(&mut f, &tmp);
    assert!(f.state().relaunch_suspended(left));
    let token = f.state().pending_relaunch_token_for_test(left).unwrap();
    let standin = standin(&mut f, left);
    let mouse = FakeDevice::mouse();
    let bar = f64::from(f.state().config.decorations.title_bar_height);
    let place = f.state().stage.position_of_i32(&standin).unwrap();
    let grip = place.to_f64() + Point::from((200.0, -bar / 2.0));
    pointer_to(&mut f, &mouse, grip);
    press(&mut f, &mouse, BTN_LEFT);
    pointer_to(&mut f, &mouse, grip + Point::from((90.0, 60.0)));

    present_token(&mut f, app, &surface, token);

    assert_eq!(stand_ins(&mut f), [left], "still dragged");
    release(&mut f, &mouse, BTN_LEFT);
    f.pump(1);

    assert!(stand_ins(&mut f).is_empty());
    assert_eq!(
        f.state().stage.position_of_i32(&launcher),
        Some(Point::from(PLACE) + Point::from((90, 60)))
    );
    tear_down(&mut f);
}

#[test]
fn a_front_window_that_hides_while_the_stand_in_is_dragged_leaves_it_standing() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (_, surface) = open_fixed(&mut f, app, SPLASH);
    let mouse = FakeDevice::mouse();
    let bar = f64::from(f.state().config.decorations.title_bar_height);
    let grip = Point::from(PLACE).to_f64() + Point::from((200.0, -bar / 2.0));
    pointer_to(&mut f, &mouse, grip);
    press(&mut f, &mouse, BTN_LEFT);
    pointer_to(&mut f, &mouse, grip + Point::from((90.0, 60.0)));
    grow(&mut f, app, &surface, PLACE_SIZE);
    let window = f.client(app).window(&surface);
    window.attach_null();
    window.commit();
    f.double_roundtrip(app);

    release(&mut f, &mouse, BTN_LEFT);
    f.pump(1);

    assert_eq!(stand_ins(&mut f), [sid]);
    tear_down(&mut f);
}

/// Drag `launcher` off to the canvas east of the screen and look at it there.
fn move_far_away(f: &mut Fixture, launcher: &Window) {
    let launcher = StageWindow::Client(launcher.clone());
    f.state().map_window(launcher.clone(), (5000, 300), false);
    f.state().refresh_stable_snap_rect(&launcher);
    park_view(f, Point::from((4300.0, 0.0)), 1.0);
}

#[test]
fn a_front_window_moved_off_the_stand_in_grows_to_its_size_where_it_is() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (game, surface) = open_fixed(&mut f, app, SPLASH);
    move_far_away(&mut f, &game);
    let moved_to = f.state().stage.position_of_i32(&game);

    grow(&mut f, app, &surface, PLACE_SIZE);

    assert_eq!(f.state().stage.position_of_i32(&game), moved_to);
    assert_eq!(stand_ins(&mut f), [sid]);
    assert!(f.state().is_suspended_launching(sid));
    tear_down(&mut f);
}

/// The place is out of view by then, and a window docked to it would take the
/// camera there.
#[test]
fn a_new_window_docks_to_a_launcher_moved_away_from_its_place() {
    for focused in [true, false] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let (_, other) = relaunch_while_working_elsewhere(&mut f, &tmp);
        let app = f.add_client();
        let (launcher, _) = open_fixed(&mut f, app, SPLASH);
        move_far_away(&mut f, &launcher);
        focus(&mut f, if focused { &launcher } else { &other });

        let cid = f.add_client();
        let surface = map_window(&mut f, cid, "third", (300, 200));

        settle(&mut f);
        let third = StageWindow::Client(window_of(&mut f, "third", &surface));
        let third = f.state().visual_frame_rect(&third).unwrap();
        let launcher = StageWindow::Client(launcher);
        let frame = f.state().visual_frame_rect(&launcher).unwrap();
        let gap = f.state().config.snap_gap;
        let case = format!("launcher focused: {focused}");
        assert!(
            driftwm::layout::cluster::adjacent_side(&frame, &third, gap).is_some(),
            "{case}"
        );
        assert!(f.state().window_fully_in_viewport(&launcher), "{case}");
        tear_down(&mut f);
    }
}

/// Another app's window beside the launcher, and the app's own one in the place
/// the launcher was moved off.
#[test]
fn a_window_growing_up_to_a_launcher_moved_away_from_its_place_is_kept_off_it() {
    for own in [false, true] {
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        relaunch(&mut f, &tmp);
        let app = f.add_client();
        let (launcher, _) = open_fixed(&mut f, app, SPLASH);
        let (cid, window, surface) = if own {
            dock_to_place(&mut f, &launcher, false);
            let (main, surface) = open(&mut f, app, MAIN);
            adopt_last_configure(&mut f, app, &surface);
            (app, main, surface)
        } else {
            move_far_away(&mut f, &launcher);
            let cid = f.add_client();
            let surface = map_window(&mut f, cid, "third", (300, 200));
            (cid, window_of(&mut f, "third", &surface), surface)
        };
        let Size { w, h, .. } = window.geometry().size;

        grow(&mut f, cid, &surface, (w + 250, h + 250));

        let [window, launcher] = [window, launcher].map(|w| {
            f.state()
                .visual_frame_rect(&StageWindow::Client(w))
                .unwrap()
        });
        assert!(!window.overlaps(&launcher), "the app's own window: {own}");
        tear_down(&mut f);
    }
}

#[test]
fn a_launcher_moved_beside_its_place_is_kept_off_it_as_it_grows() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (launcher, surface) = open_fixed(&mut f, app, SPLASH);
    dock_to_place(&mut f, &launcher, true);

    grow(&mut f, app, &surface, (750, 550));

    let place = standin(&mut f, sid);
    let [launcher, place] =
        [StageWindow::Client(launcher), place].map(|w| f.state().visual_frame_rect(&w).unwrap());
    assert!(!launcher.overlaps(&place));
    tear_down(&mut f);
}

/// A second splash, one that can be resized, took the place and was raised.
#[test]
fn a_stand_in_coming_back_from_a_window_that_was_raised_stays_behind_the_splash() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (splash, _) = open_fixed(&mut f, app, SPLASH);
    let (second, surface) = open(&mut f, app, MAIN);
    focus(&mut f, &second);

    client_close(&mut f, app, &surface);

    assert_in_front(&mut f, &splash, sid);
    tear_down(&mut f);
}

/// Fades are drawn above every window, so the stand-in's would flash over the
/// splash.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_stand_in_leaving_behind_a_splash_does_not_fade_over_it() {
    let _gl = super::gl::lock();
    for by in ["the real window", "the splash itself", "the user"] {
        let Some(renderer) = super::gl::surfaceless_renderer("stand-in fade under a splash") else {
            return;
        };
        let tmp = TempDir::new();
        let mut f = Fixture::new();
        let sid = relaunch(&mut f, &tmp);
        let output = f.state().space.outputs().next().cloned().unwrap();
        super::gl::install(&mut f, renderer);
        let app = f.add_client();
        let (_, surface) = open_fixed(&mut f, app, SPLASH);

        match by {
            "the real window" => {
                open(&mut f, app, MAIN);
            }
            "the splash itself" => grow(&mut f, app, &surface, PLACE_SIZE),
            _ => f.state().dismiss_suspended(sid),
        }

        assert!(stand_ins(&mut f).is_empty(), "precondition: gone by {by}");
        assert!(f.state().standin_fades.is_empty(), "gone by {by}");
        tear_down(&mut f);
        f.state().render.remove_output(&output.name());
        super::gl::uninstall(&mut f);
    }
}

/// A login starts again what was running at the logout, and a stand-in with a
/// splash in front of it is the app starting. Where windows open at the logout
/// don't come back at all, it stays the stand-in it was.
#[test]
fn a_stand_in_behind_a_splash_is_saved_as_a_running_app() {
    for (setting, behind_a_splash) in [
        ("\"relaunch\"", Origin::Quit),
        ("true", Origin::Quit),
        ("false", Origin::Explicit),
    ] {
        let tmp = TempDir::new();
        let mut f =
            Fixture::with_config(config(&format!("[session]\nrestore_windows = {setting}\n")));
        relaunch(&mut f, &tmp);
        let path = tmp.path().join("session.json");
        f.state().session_store.path = Some(path.clone());
        let saved_origin = |f: &mut Fixture| {
            f.state().session_store_write_now();
            let saved = session::read(&path).entries;
            assert_eq!(saved.len(), 1, "{setting}");
            saved[0].origin
        };
        assert_eq!(saved_origin(&mut f), Origin::Explicit, "{setting}");
        let app = f.add_client();
        let (_, splash) = open_fixed(&mut f, app, SPLASH);

        assert_eq!(saved_origin(&mut f), behind_a_splash, "{setting}");

        client_close(&mut f, app, &splash);

        assert_eq!(
            saved_origin(&mut f),
            Origin::Explicit,
            "the stand-in itself is what it was ({setting})"
        );
        tear_down(&mut f);
    }
}

/// Have stand-in `sid` start its app with `arg`.
fn set_command(f: &mut Fixture, sid: SuspendedId, arg: &str) -> Option<RelaunchCommand> {
    let command = RelaunchCommand::new(vec!["app".into(), arg.into()], None);
    assert!(command.is_some());
    let standin = f.state().find_suspended(sid).unwrap();
    *standin.relaunch_command.borrow_mut() = command.clone();
    command
}

/// With the stand-in closed, the fixed window is what is left of the app, and
/// how the app is started must not go with the stand-in.
#[test]
fn a_fixed_window_keeps_the_stand_ins_relaunch_command() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let command = set_command(&mut f, sid, "--resume");
    let app = f.add_client();
    let (window, surface) = open_fixed(&mut f, app, SPLASH);
    f.state().dismiss_suspended(sid);
    focus(&mut f, &window);

    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, app, &surface);

    let left = stand_ins(&mut f);
    assert_eq!(left.len(), 1);
    let left = f.state().find_suspended(left[0]).unwrap();
    assert_eq!(*left.relaunch_command.borrow(), command);
    tear_down(&mut f);
}

#[test]
fn a_fixed_window_keeps_its_own_relaunch_command_over_a_stand_ins() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    let app = f.add_client();
    let (window, _) = open_fixed(&mut f, app, SPLASH);
    let another = relaunching(&mut f, 101, (1450, 300), (300, 200));
    set_command(&mut f, another, "--another");

    f.state().dismiss_suspended(another);
    assert_eq!(
        RelaunchCommand::get(&window),
        None,
        "not in front of that one"
    );

    let own = set_command(&mut f, sid, "--own");
    RelaunchCommand::set(&window, own.clone());
    set_command(&mut f, sid, "--resume");
    f.state().dismiss_suspended(sid);
    assert_eq!(RelaunchCommand::get(&window), own);
    tear_down(&mut f);
}

#[test]
fn a_front_window_that_moves_into_another_stand_ins_slot_is_started_as_that_one() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    let sid = relaunch(&mut f, &tmp);
    set_command(&mut f, sid, "--first");
    let app = f.add_client();
    let (window, surface) = open_fixed(&mut f, app, SPLASH);
    let later = relaunching(&mut f, 101, (1450, 300), (300, 200));
    let command = set_command(&mut f, later, "--later");
    let token = f.state().pending_relaunch_token_for_test(later).unwrap();

    present_token(&mut f, app, &surface, token);

    assert_eq!(
        stand_ins(&mut f),
        [sid],
        "precondition: it took the later slot"
    );
    assert_eq!(RelaunchCommand::get(&window), command);
    tear_down(&mut f);
}
