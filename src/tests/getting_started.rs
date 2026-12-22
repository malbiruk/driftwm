//! A walk through `docs/getting-started.md`: each test does what one numbered
//! section tells the reader to do, on the default config, and checks what the
//! section promises. A failure quotes the sentence it stands for.

use std::fmt::Display;

use smithay::desktop::Window;
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_surface::WlSurface;

use driftwm::canvas::is_point_visible;
use driftwm::config::{Action, BTN_LEFT, BTN_RIGHT};
use driftwm::layout::cluster::{Side, adjacent_side};
use driftwm::layout::snap::SnapRect;
use driftwm::window_ext::WindowExt;

use crate::input::actions::{detect_launcher, detect_terminal};
use crate::state::{StageWindow, capture_spawns, take_captured_spawns};

use super::canvas_fence::drag;
use super::client::ClientId;
use super::input_backend::{
    FakeDevice, KEY_1, KEY_2, KEY_3, KEY_4, KEY_A, KEY_C, KEY_D, KEY_DOWN, KEY_ENTER, KEY_EQUAL,
    KEY_L, KEY_LEFT, KEY_LEFTALT, KEY_LEFTCTRL, KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_M, KEY_MINUS,
    KEY_Q, KEY_RIGHT, KEY_TAB, KEY_UP, KEY_W, KEY_X, click, combo, key_press, key_release,
    pointer_to, pointer_to_screen, press, release, screen_of, trackpad_pinch_begin,
    trackpad_pinch_end, trackpad_pinch_update,
};
use super::lock_bindings::keys;
use super::real::TempDir;
use super::relaunch::{client_close, inject_cache};
use super::splash_handoff::{center, frame};
use super::{
    Fixture, ack_but_keep_size, adopt_last_configure, keyboard_focus, map_window, park_view,
    pointer_focus, server_surface, settle, window_by_app_id,
};

/// `Mod` is the Super key.
const MOD: u32 = KEY_LEFTMETA;

/// Each arrow key, its name, and the way it points on the canvas, y down.
const ARROWS: [(u32, &str, (f64, f64)); 4] = [
    (KEY_UP, "Up", (0.0, -1.0)),
    (KEY_DOWN, "Down", (0.0, 1.0)),
    (KEY_LEFT, "Left", (-1.0, 0.0)),
    (KEY_RIGHT, "Right", (1.0, 0.0)),
];

#[track_caller]
fn promise(ok: bool, sentence: &str, instead: impl Display) {
    assert!(
        ok,
        "docs/getting-started.md says \"{sentence}\": {instead}. \
         If the change is meant, update docs/getting-started.md"
    );
}

fn started() -> Fixture {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f
}

fn open(f: &mut Fixture, app_id: &str, size: (u16, u16)) -> (ClientId, WlSurface, Window) {
    let id = f.add_client();
    let surface = map_window(f, id, app_id, size);
    settle(f);
    (id, surface, window_by_app_id(f, app_id).unwrap())
}

fn press_and_settle(f: &mut Fixture, keys: &[u32]) {
    combo(f, keys);
    settle(f);
}

/// Answer the last configure as a client does. A 0x0 one leaves the size to
/// the client, which keeps the size it has.
fn adopt(f: &mut Fixture, id: ClientId, surface: &WlSurface) {
    f.double_roundtrip(id);
    let last = f.client(id).window(surface).configures_received.last();
    if last.is_some_and(|(_, c)| c.size == (0, 0)) {
        ack_but_keep_size(f, id, surface);
    } else {
        adopt_last_configure(f, id, surface);
    }
}

fn holds(r: &SnapRect, p: Point<f64, Logical>) -> bool {
    (r.x_low..=r.x_high).contains(&p.x) && (r.y_low..=r.y_high).contains(&p.y)
}

fn near(a: Point<f64, Logical>, b: Point<f64, Logical>, tolerance: f64) -> bool {
    (a.x - b.x).abs() <= tolerance && (a.y - b.y).abs() <= tolerance
}

fn same_place(a: &SnapRect, b: &SnapRect) -> bool {
    [
        a.x_low - b.x_low,
        a.x_high - b.x_high,
        a.y_low - b.y_low,
        a.y_high - b.y_high,
    ]
    .iter()
    .all(|d| d.abs() <= 1.0)
}

fn middle(f: &mut Fixture) -> Point<f64, Logical> {
    f.state().viewport_center_canvas()
}

fn view(f: &mut Fixture) -> (Point<f64, Logical>, f64) {
    (f.state().camera(), f.state().zoom())
}

/// Puts `at` in the middle of the screen at `zoom`.
fn look_at(f: &mut Fixture, at: Point<f64, Logical>, zoom: f64) {
    let vc = f.state().usable_center_screen();
    park_view(f, at - vc.downscale(zoom), zoom);
}

fn arrow_toward(from: Point<f64, Logical>, to: Point<f64, Logical>) -> (u32, &'static str) {
    let way = to - from;
    let (key, name, _) = ARROWS
        .into_iter()
        .max_by(|(_, _, a), (_, _, b)| {
            (a.0 * way.x + a.1 * way.y).total_cmp(&(b.0 * way.x + b.1 * way.y))
        })
        .unwrap();
    (key, name)
}

fn stand_ins(f: &mut Fixture) -> Vec<StageWindow> {
    f.state()
        .stage
        .windows()
        .filter(|w| w.suspended().is_some())
        .cloned()
        .collect()
}

fn focused_app(f: &mut Fixture) -> Option<String> {
    f.state().focused_window()?.app_id_or_class()
}

#[test]
fn section_1_starting() {
    let mut f = started();
    let sentence = "The canvas starts empty, without a panel or a menu";

    let windows = f.state().stage.windows().count();
    promise(
        windows == 0,
        sentence,
        format_args!("{windows} windows are on it"),
    );
    let autostart = f.state().autostart.clone();
    promise(
        autostart.is_empty(),
        sentence,
        format_args!("the default config starts {autostart:?}"),
    );
}

#[test]
fn section_2_opening_windows() {
    // A real terminal cannot start here: the spawn is recorded instead.
    let _spawns = capture_spawns();
    let mut f = started();
    let env = f.state().config.child_env.clone();

    combo(&mut f, &[MOD, KEY_ENTER]);
    let spawned = take_captured_spawns();
    promise(
        spawned == [detect_terminal(&env)],
        "`Mod+Return` opens a terminal",
        format_args!("it ran {spawned:?}"),
    );
    combo(&mut f, &[MOD, KEY_D]);
    let spawned = take_captured_spawns();
    promise(
        spawned == [detect_launcher(&env)],
        "`Mod+D` opens the launcher, which starts other programs",
        format_args!("it ran {spawned:?}"),
    );

    let (_, _, first) = open(&mut f, "first", (400, 300));
    let camera = f.state().camera();
    let (id, surface, second) = open(&mut f, "second", (400, 300));
    let (a, b) = (frame(&mut f, &first), frame(&mut f, &second));
    let side = adjacent_side(&a, &b, f.state().config.snap_gap);
    let sentence =
        "The second window opens beside the first one or below it, and the camera moves to it";
    promise(
        matches!(side, Some(Side::Right | Side::Left | Side::Bottom)),
        sentence,
        format_args!("the first is at {a:?}, the second at {b:?}"),
    );
    let mid = middle(&mut f);
    promise(
        f.state().camera() != camera && holds(&b, mid),
        sentence,
        format_args!("the middle of the view is at {mid:?}, the second window at {b:?}"),
    );

    // An app that can be started again, which a put-away would leave a stand-in for.
    let entries = TempDir::new();
    inject_cache(&mut f, &entries, &["second"]);
    combo(&mut f, &[MOD, KEY_Q]);
    f.roundtrip(id);
    let asked = f.client(id).window(&surface).close_requested;
    if asked {
        client_close(&mut f, id, &surface);
    }
    let stand_ins = stand_ins(&mut f).len();
    promise(
        asked && stand_ins == 0,
        "`Mod+Q` closes a window",
        format_args!("asked to close: {asked}, stand-ins left in its place: {stand_ins}"),
    );
}

#[test]
fn section_3_moving_around() {
    let mut f = started();
    let (_, _, first) = open(&mut f, "first", (400, 300));
    let (_, _, second) = open(&mut f, "second", (400, 300));

    for (arrow, name, (dx, dy)) in ARROWS {
        let from = middle(&mut f);
        press_and_settle(&mut f, &[MOD, KEY_LEFTCTRL, KEY_LEFTSHIFT, arrow]);
        let moved = middle(&mut f) - from;
        promise(
            moved.x * dx + moved.y * dy > 0.0 && moved.x * dy - moved.y * dx == 0.0,
            "Move the view | `Mod+Ctrl+Shift+arrow`",
            format_args!("Mod+Ctrl+Shift+{name} moved the view by {moved:?}"),
        );
    }

    let zoom = "Zoom | `Mod+-`, `Mod+=`";
    let full = f.state().zoom();
    press_and_settle(&mut f, &[MOD, KEY_MINUS]);
    let out = f.state().zoom();
    promise(
        out < full,
        zoom,
        format_args!("Mod+- took the zoom from {full} to {out}"),
    );
    press_and_settle(&mut f, &[MOD, KEY_EQUAL]);
    let mut closest = f.state().zoom();
    promise(
        closest > out,
        zoom,
        format_args!("Mod+= took the zoom from {out} to {closest}"),
    );
    for _ in 0..50 {
        press_and_settle(&mut f, &[MOD, KEY_EQUAL]);
        let zoom = f.state().zoom();
        if zoom == closest {
            break;
        }
        closest = zoom;
    }
    promise(
        closest == 1.0,
        "100% is the closest zoom",
        format_args!("Mod+= pressed until the zoom stops changing ends at {closest}"),
    );

    for (from, to) in [(&second, &first), (&first, &second)] {
        let (a, b) = (center(&mut f, from), center(&mut f, to));
        let (arrow, name) = arrow_toward(a, b);
        press_and_settle(&mut f, &[MOD, arrow]);
        let focused = focused_app(&mut f);
        promise(
            focused == to.app_id_or_class(),
            "Go to the next window | `Mod+arrow`",
            format_args!(
                "Mod+{name} from {:?} at {a:?} focused {focused:?}, not the window at {b:?}",
                from.app_id_or_class()
            ),
        );
    }

    // Far from the other window, so the two are not one cluster.
    let on_first = center(&mut f, &first);
    look_at(&mut f, on_first, 1.0);
    let grip = screen_of(&mut f, on_first);
    drag(&mut f, &[KEY_LEFTALT], grip.into(), &[(150.0, 150.0)]);
    for _ in 0..8 {
        combo(&mut f, &[MOD, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_LEFT]);
    }
    settle(&mut f);
    assert!(
        !f.state().window_fully_in_viewport(&second),
        "test setup: a window is partly off the screen"
    );
    press_and_settle(&mut f, &[MOD, KEY_W]);
    for window in [&first, &second] {
        promise(
            f.state().window_fully_in_viewport(window),
            "See all windows | `Mod+W`",
            format_args!(
                "{:?} is not wholly on the screen after Mod+W",
                window.app_id_or_class()
            ),
        );
    }

    // Alone on the canvas, so no neighbour stops a step.
    let mut f = started();
    let (id, surface, window) = open(&mut f, "window", (400, 300));

    for (arrow, name, (dx, dy)) in ARROWS {
        let from = center(&mut f, &window);
        press_and_settle(&mut f, &[MOD, KEY_LEFTSHIFT, arrow]);
        let moved = center(&mut f, &window) - from;
        promise(
            moved.x * dx + moved.y * dy > 0.0 && moved.x * dy - moved.y * dx == 0.0,
            "Move a window | `Mod+Shift+arrow`",
            format_args!("Mod+Shift+{name} moved the window by {moved:?}"),
        );
    }

    for (arrow, name, (dx, _)) in ARROWS {
        let from = window.geometry().size;
        combo(&mut f, &[MOD, KEY_LEFTCTRL, arrow]);
        adopt(&mut f, id, &surface);
        let to = window.geometry().size;
        let along_the_arrow = if dx != 0.0 {
            to.w != from.w && to.h == from.h
        } else {
            to.h != from.h && to.w == from.w
        };
        promise(
            along_the_arrow,
            "Resize a window | `Mod+Ctrl+arrow`",
            format_args!("Mod+Ctrl+{name} took the window from {from:?} to {to:?}"),
        );
    }

    let maximize = "Maximize a window | `Mod+M`, again to undo";
    settle(&mut f);
    let (size, place) = (window.geometry().size, center(&mut f, &window));
    combo(&mut f, &[MOD, KEY_M]);
    adopt(&mut f, id, &surface);
    let maximized = window.geometry().size;
    promise(
        f.state().stage.is_fit(&window) && maximized.w > size.w && maximized.h > size.h,
        maximize,
        format_args!("Mod+M took the window from {size:?} to {maximized:?}"),
    );
    combo(&mut f, &[MOD, KEY_M]);
    adopt(&mut f, id, &surface);
    settle(&mut f);
    let (undone, undone_place) = (window.geometry().size, center(&mut f, &window));
    promise(
        !f.state().stage.is_fit(&window) && undone == size && near(undone_place, place, 1.0),
        maximize,
        format_args!(
            "the second Mod+M left the window at {undone:?} {undone_place:?}, \
             it was at {size:?} {place:?}"
        ),
    );

    let mut f = started();
    let (left_id, left_surface, left) = open(&mut f, "left", (400, 300));
    let (_, _, right) = open(&mut f, "right", (400, 300));
    let gap = f.state().config.snap_gap;
    let attached = |a: &SnapRect, b: &SnapRect| adjacent_side(a, b, gap) == Some(Side::Right);

    let (a, b) = (frame(&mut f, &left), frame(&mut f, &right));
    assert!(
        !attached(&a, &b),
        "test setup: the second window does not open on the right of the first"
    );
    let ten_px_off = Point::from((
        a.x_high + gap + 10.0 + (b.x_high - b.x_low) / 2.0,
        center(&mut f, &left).y,
    ));
    let grip = center(&mut f, &right);
    let (grip, drop) = (screen_of(&mut f, grip), screen_of(&mut f, ten_px_off));
    drag(&mut f, &[KEY_LEFTALT], grip.into(), &[drop.into()]);
    let (a, b) = (frame(&mut f, &left), frame(&mut f, &right));
    promise(
        attached(&a, &b),
        "A window dragged next to another one, by its title bar or with `Alt`, snaps to it",
        format_args!("dropped 10 px off, the window lies at {b:?} beside {a:?}"),
    );

    let mouse = FakeDevice::mouse();
    let grip = screen_of(
        &mut f,
        Point::from((a.x_high - 40.0, (a.y_low + a.y_high) / 2.0)),
    );
    key_press(&mut f, KEY_LEFTALT);
    pointer_to_screen(&mut f, &mouse, grip);
    press(&mut f, &mouse, BTN_RIGHT);
    pointer_to_screen(&mut f, &mouse, grip + Point::from((60.0, 0.0)));
    release(&mut f, &mouse, BTN_RIGHT);
    key_release(&mut f, KEY_LEFTALT);
    adopt(&mut f, left_id, &left_surface);
    let (resized, b) = (frame(&mut f, &left), frame(&mut f, &right));
    promise(
        resized.x_high - resized.x_low > a.x_high - a.x_low,
        "Resize a window | `Alt` + right button drag",
        format_args!("the drag took the window from {a:?} to {resized:?}"),
    );
    promise(
        attached(&resized, &b),
        "When one is resized, the others stay attached",
        format_args!("after a resize to {resized:?} the other lies at {b:?}"),
    );

    let grip = center(&mut f, &left);
    let grip = screen_of(&mut f, grip);
    drag(
        &mut f,
        &[KEY_LEFTALT, KEY_LEFTSHIFT],
        grip.into(),
        &[(grip + Point::from((100.0, 60.0))).into()],
    );
    let (a, moved_b) = (frame(&mut f, &left), frame(&mut f, &right));
    let moved = (a.x_low - resized.x_low, a.y_low - resized.y_low);
    let moved_too = (moved_b.x_low - b.x_low, moved_b.y_low - b.y_low);
    promise(
        moved != (0.0, 0.0) && moved == moved_too,
        "`Alt+Shift` + drag moves them all",
        format_args!("the dragged window moved by {moved:?}, the other by {moved_too:?}"),
    );
}

#[test]
fn section_4_finding_the_way_back() {
    let goes_home = "`Mod+A` goes home, to the middle of the canvas, where the session starts";
    let mut f = started();
    let home = f.state().config.home;
    let start = view(&mut f);
    let mid = middle(&mut f);
    promise(
        near(mid, home, 1e-6),
        goes_home,
        format_args!("the session starts with {mid:?} in the middle, home is {home:?}"),
    );
    combo(&mut f, &[MOD, KEY_A]);
    let flight = (f.state().camera_target(), f.state().zoom_target());
    let after = view(&mut f);
    promise(
        flight == (None, None) && after == start,
        "Right after the start there is nowhere to return to, and the key does nothing",
        format_args!("the view went from {start:?} to {after:?}, flying to {flight:?}"),
    );

    for _ in 0..10 {
        combo(&mut f, &[MOD, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_DOWN]);
    }
    press_and_settle(&mut f, &[MOD, KEY_MINUS]);
    let away = view(&mut f);
    press_and_settle(&mut f, &[MOD, KEY_A]);
    let (mid, zoom) = (middle(&mut f), f.state().zoom());
    promise(
        near(mid, home, 1e-6) && zoom == 1.0,
        goes_home,
        format_args!("Mod+A put {mid:?} in the middle at the zoom {zoom}, home is {home:?}"),
    );
    press_and_settle(&mut f, &[MOD, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_RIGHT]);
    press_and_settle(&mut f, &[MOD, KEY_A]);
    let back = view(&mut f);
    promise(
        near(back.0, away.0, 1e-6) && (back.1 - away.1).abs() < 1e-9,
        "A second press returns to where it was, also after a small move",
        format_args!("it went from home to {back:?}, the view was at {away:?}"),
    );
    trackpad_pinch_begin(&mut f, 4);
    trackpad_pinch_update(&mut f, 2.0);
    trackpad_pinch_end(&mut f);
    settle(&mut f);
    let (mid, zoom) = (middle(&mut f), f.state().zoom());
    promise(
        near(mid, home, 1e-6) && zoom == 1.0,
        "On a trackpad, a pinch out with 4 fingers does the same",
        format_args!("the pinch put {mid:?} in the middle at the zoom {zoom}, home is {home:?}"),
    );

    let mut f = started();
    let mouse = FakeDevice::mouse();
    let (_, _, a) = open(&mut f, "a", (300, 200));
    let (_, _, b) = open(&mut f, "b", (300, 200));
    let (_, _, c) = open(&mut f, "c", (300, 200));

    let overview = "From there, `Mod+X` goes to the one under the pointer, or `Mod+W` again returns to the view from before";
    for _ in 0..6 {
        combo(&mut f, &[MOD, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_DOWN]);
    }
    press_and_settle(&mut f, &[MOD, KEY_W]);
    for window in [&a, &b, &c] {
        promise(
            f.state().window_fully_in_viewport(window),
            "`Mod+W` shows every window at once",
            format_args!(
                "{:?} is not wholly on the screen after Mod+W",
                window.app_id_or_class()
            ),
        );
    }
    let over_a = center(&mut f, &a);
    pointer_to(&mut f, &mouse, over_a);
    press_and_settle(&mut f, &[MOD, KEY_X]);
    let (focused, mid, place) = (focused_app(&mut f), middle(&mut f), frame(&mut f, &a));
    promise(
        focused.as_deref() == Some("a") && holds(&place, mid),
        overview,
        format_args!(
            "Mod+X over the window a focused {focused:?} with {mid:?} in the middle, a is at {place:?}"
        ),
    );
    for _ in 0..6 {
        combo(&mut f, &[MOD, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_UP]);
    }
    settle(&mut f);
    let before = view(&mut f);
    press_and_settle(&mut f, &[MOD, KEY_W]);
    assert!(view(&mut f) != before, "test setup: Mod+W moved the view");
    press_and_settle(&mut f, &[MOD, KEY_W]);
    let after = view(&mut f);
    promise(
        near(after.0, before.0, 1e-6) && (after.1 - before.1).abs() < 1e-9,
        overview,
        format_args!("Mod+W twice went from {before:?} to {after:?}"),
    );

    let cycle = "`Alt+Tab` goes through the windows, the last used first";
    press_and_settle(&mut f, &[KEY_LEFTALT, KEY_TAB]);
    let focused = focused_app(&mut f);
    promise(
        focused.as_deref() == Some("c"),
        cycle,
        format_args!("opened a, b, c and used c, then a: Alt+Tab focused {focused:?}"),
    );
    key_press(&mut f, KEY_LEFTALT);
    combo(&mut f, &[KEY_TAB]);
    combo(&mut f, &[KEY_TAB]);
    key_release(&mut f, KEY_LEFTALT);
    settle(&mut f);
    let focused = focused_app(&mut f);
    promise(
        focused.as_deref() == Some("b"),
        cycle,
        format_args!("with Alt held, a second Tab focused {focused:?}"),
    );

    let near_c = center(&mut f, &c) + Point::from((40.0, 30.0));
    look_at(&mut f, near_c, 0.8);
    let on_a = center(&mut f, &a);
    click(&mut f, &mouse, on_a, BTN_LEFT);
    // Away from the clicked window, so `Mod+C` can't pass by going to the one
    // under the pointer.
    let on_c = center(&mut f, &c);
    pointer_to(&mut f, &mouse, on_c);
    press_and_settle(&mut f, &[MOD, KEY_C]);
    let (mid, zoom, at) = (middle(&mut f), f.state().zoom(), center(&mut f, &a));
    promise(
        near(at, mid, 1.0) && zoom == 1.0,
        "`Mod+C` goes to the window that has the focus, the last one clicked, and puts it in the middle of the screen at 100% zoom",
        format_args!(
            "after a click on a, Mod+C put {mid:?} in the middle at the zoom {zoom}, a's middle is {at:?}"
        ),
    );
    let nearest = "After a click on the empty canvas no window has it, and `Mod+C` goes to the window nearest to the middle of the view";
    let above_a = Point::from((mid.x, frame(&mut f, &a).y_low - 100.0));
    click(&mut f, &mouse, above_a, BTN_LEFT);
    let focused = focused_app(&mut f);
    promise(
        focused.is_none(),
        nearest,
        format_args!("after a click at {above_a:?}, {focused:?} has the focus"),
    );
    let near_b = center(&mut f, &b) + Point::from((40.0, 30.0));
    look_at(&mut f, near_b, 0.8);
    press_and_settle(&mut f, &[MOD, KEY_C]);
    let (mid, zoom, at) = (middle(&mut f), f.state().zoom(), center(&mut f, &b));
    promise(
        near(at, mid, 1.0) && zoom == 1.0,
        nearest,
        format_args!(
            "with the middle near b, Mod+C put {mid:?} in the middle at the zoom {zoom}, b's middle is {at:?}"
        ),
    );

    // The page names no key for pinning or fullscreen.
    click(&mut f, &mouse, at, BTN_LEFT);
    f.state().execute_action(&Action::TogglePinToScreen);
    let pinned = |f: &mut Fixture| {
        f.state()
            .stage
            .pin_of(&b)
            .map(|site| (site.screen_pos, b.geometry().size))
    };
    let on_screen = pinned(&mut f);
    assert!(on_screen.is_some(), "test setup: the window is pinned");
    let spot = screen_of(&mut f, at);
    let camera = f.state().camera();
    for _ in 0..4 {
        combo(&mut f, &[MOD, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_RIGHT]);
    }
    settle(&mut f);
    assert!(
        f.state().camera().x - camera.x > f64::from(b.geometry().size.w),
        "test setup: the view moved further than the window is wide"
    );
    pointer_to_screen(&mut f, &mouse, spot);
    let (after, under) = (pinned(&mut f), pointer_focus(&mut f));
    promise(
        after == on_screen && under == Some(server_surface(&b)),
        "A pinned window stays in place while the view moves",
        format_args!(
            "its place on the screen went from {on_screen:?} to {after:?}, \
             and the pointer at {spot:?} is over {under:?}"
        ),
    );
    f.state().execute_action(&Action::TogglePinToScreen);
    f.state().execute_action(&Action::ToggleFullscreen);
    assert!(
        f.state().is_window_fullscreen(&b),
        "test setup: the window is fullscreen"
    );
    press_and_settle(&mut f, &[MOD, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_RIGHT]);
    promise(
        !f.state().is_window_fullscreen(&b),
        "Moving the view ends fullscreen",
        "the window is still fullscreen after Mod+Ctrl+Shift+Right",
    );

    let mut places = Vec::new();
    for (n, key) in [KEY_1, KEY_2, KEY_3, KEY_4].into_iter().enumerate() {
        press_and_settle(&mut f, &[MOD, key]);
        let (camera, zoom) = view(&mut f);
        let size = f.state().get_viewport_size();
        let mid = middle(&mut f);
        let shown: Vec<_> = [&a, &b, &c]
            .into_iter()
            .filter(|w| f.state().window_visible_at_least(*w, f64::MIN_POSITIVE))
            .filter_map(|w| w.app_id_or_class())
            .collect();
        promise(
            !is_point_visible(home, camera, size, zoom)
                && shown.is_empty()
                && !places.contains(&mid),
            "`Mod+1` to `Mod+4` jump to four bookmarks, which are empty places away from home at first",
            format_args!(
                "Mod+{} put {mid:?} in the middle, showing the windows {shown:?}, after {places:?}",
                n + 1
            ),
        );
        places.push(mid);
    }
    press_and_settle(&mut f, &[MOD, KEY_A]);
    press_and_settle(&mut f, &[MOD, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_DOWN]);
    let saved = middle(&mut f);
    combo(&mut f, &[MOD, KEY_LEFTSHIFT, KEY_1]);
    press_and_settle(&mut f, &[MOD, KEY_2]);
    press_and_settle(&mut f, &[MOD, KEY_1]);
    let mid = middle(&mut f);
    promise(
        near(mid, saved, 1e-6),
        "`Mod+Shift+1` saves the current view as bookmark 1",
        format_args!("saved at {saved:?}, Mod+1 put {mid:?} in the middle"),
    );
}

#[test]
fn section_5_locking_and_quitting() {
    let _spawns = capture_spawns();
    let session = TempDir::new();
    let path = session.path().join("session.json");
    let entries = TempDir::new();
    let quits = "`Mod+Ctrl+Shift+Q` quits driftwm at once, without asking";

    let (left_at, place) = {
        let mut f = Fixture::new();
        f.state().session_store.path = Some(path.clone());
        f.add_output(1, (1920, 1080));
        // A window comes back only if its app can be started again.
        inject_cache(&mut f, &entries, &["term"]);
        let (id, _, term) = open(&mut f, "term", (400, 300));
        // The write a second after the opening, so the view's write is on the 5 s interval.
        f.state().session_store_write_now();

        combo(&mut f, &[MOD, KEY_L]);
        let spawned = take_captured_spawns();
        let program = spawned
            .first()
            .and_then(|cmd| cmd.split_whitespace().next());
        promise(
            program == Some("swaylock"),
            "`Mod+L` locks the screen, if `swaylock` is installed",
            format_args!("it ran {spawned:?}"),
        );

        combo(&mut f, &[MOD, KEY_MINUS]);
        press_and_settle(&mut f, &[MOD, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_DOWN]);
        let left_at = view(&mut f);
        let place = frame(&mut f, &term);
        assert_eq!(
            keyboard_focus(&mut f),
            Some(server_surface(&term)),
            "test setup: the app has the keyboard"
        );
        keys(&mut f, id);
        // Checked last before the quit: a round-trip runs timers, and a write
        // that fired would leave nothing for Quit to save.
        assert!(
            f.state().session_store_debounce_remaining().is_some(),
            "test setup: the view's write is pending"
        );

        combo(&mut f, &[MOD, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_Q]);
        // The loop's stop flag is not observable here; what Quit does first is.
        let pending = f.state().session_store_debounce_remaining();
        promise(
            pending.is_none(),
            quits,
            format_args!("a write is still pending {pending:?} from now"),
        );
        let heard = keys(&mut f, id);
        promise(
            heard.iter().all(|&(key, _)| key != KEY_Q),
            quits,
            format_args!("the app got the keys {heard:?}"),
        );
        (left_at, place)
    };

    // The next start: a second compositor on the same session file.
    let mut f = Fixture::new();
    f.state().session_store.path = Some(path);
    // Before the monitor, as at a real start: it connects with its saved view.
    f.state().load_session();
    f.hotplug_output(1, (1920, 1080));
    let back = view(&mut f);
    promise(
        near(back.0, left_at.0, 1e-6) && (back.1 - left_at.1).abs() < 1e-9,
        "At the next start the view comes back",
        format_args!("it was {left_at:?} at the quit and is {back:?}"),
    );
    let stand_ins = stand_ins(&mut f);
    let places: Vec<SnapRect> = stand_ins
        .iter()
        .filter_map(|s| f.state().visual_frame_rect(s))
        .collect();
    promise(
        places.iter().any(|r| same_place(r, &place)),
        "In the place of most windows that were open there is a stand-in",
        format_args!("the window was at {place:?}, the stand-ins are at {places:?}"),
    );
    for s in stand_ins {
        if let Some(s) = s.suspended() {
            f.state().dismiss_suspended(s.id);
        }
    }
}
