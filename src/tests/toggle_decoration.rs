//! `toggle-decoration <mode>`: switching a live window between the `server`,
//! `minimal` and `none` decoration modes, and back to the one it opened with.
//! A switched window has to wear exactly what a window opened with that
//! `decoration` rule wears, so most scenarios compare against a reference
//! window opened that way.

use driftwm::canvas::CanvasLoc;
use driftwm::config::{
    Action, BTN_LEFT, DecorationMode, applied_rule, effective_corner_radius,
    effective_decoration_mode, effective_shadow_enabled,
};
use driftwm::desktop_entry::DesktopEntryCache;
use driftwm::layout::snap::SnapRect;
use driftwm::session::{self, SessionEntry};
use driftwm::window_ext::WindowExt as _;
use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource as _;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;

use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response};
use crate::state::{DriftWm, StageWindow};

use super::client::ClientId;
use super::input_backend::{
    FakeDevice, key_press, key_release, pointer_to, press, release, touch_down, touch_up,
};
use super::real::TempDir;
use super::{
    FillRecord, FitPushRecord, Fixture, PositionOfI32, adopt_last_configure, canvas_loc, config,
    map_window, park_view, server_surface, settle, tick_until_settled, window_by_app_id,
    window_position,
};

/// Every mode draws something different under this config: `none` drops the
/// border, corner clip and shadow that `minimal` keeps, and `server` adds the bar.
const BORDERED: &str = "[decorations]\nborder_width = 4\ncorner_radius = 12\n";

/// evdev codes, the space `key_press` reports in.
const KEY_LEFTSHIFT: u32 = 42;
const KEY_LEFTALT: u32 = 56;

const MODES: [DecorationMode; 3] = [
    DecorationMode::Server,
    DecorationMode::Minimal,
    DecorationMode::None,
];

/// What a window wears, read the way the renderer, the snap and cluster code,
/// and the pointer read it.
#[derive(Debug, PartialEq)]
struct Look {
    bar: i32,
    border: i32,
    corner_radius: i32,
    shadow: bool,
    /// How far the snap rect reaches past the content: left, top, right,
    /// bottom. `None` for an element with no snap rect (a widget).
    frame_insets: Option<[i32; 4]>,
    /// What the pointer lands on 2, 12 and 27 px above the content's top edge:
    /// resize border or title bar or nothing, depending on the bar.
    above_content: [Option<String>; 3],
}

fn look(f: &mut Fixture, window: &Window) -> Look {
    let state: &DriftWm = f.state();
    let applied = applied_rule(&server_surface(window));
    let decorations = &state.config.decorations;
    let mode = effective_decoration_mode(
        applied.as_ref().and_then(|r| r.decoration.as_ref()),
        &decorations.default_mode,
    );
    let chrome = state.element_chrome(window);
    let loc = state.stage.position_of_i32(window).expect("staged");
    let size = window.geometry().size;
    let frame_insets = state
        .snap_rect_for(&StageWindow::Client(window.clone()))
        .map(|r| {
            [
                loc.x - r.x_low as i32,
                loc.y - r.y_low as i32,
                r.x_high as i32 - (loc.x + size.w),
                r.y_high as i32 - (loc.y + size.h),
            ]
        });
    let hit = |dy: i32| {
        state
            .decoration_under(Point::from((f64::from(loc.x + 20), f64::from(loc.y - dy))))
            .map(|(_, hit)| format!("{hit:?}"))
    };
    Look {
        bar: chrome.bar,
        border: chrome.border,
        corner_radius: effective_corner_radius(applied.as_ref(), mode, decorations),
        shadow: effective_shadow_enabled(applied.as_ref(), mode, decorations),
        frame_insets,
        above_content: [hit(2), hit(12), hit(27)],
    }
}

fn rule(app_id: &str, mode: &DecorationMode) -> String {
    format!("[[window_rules]]\napp_id = \"{app_id}\"\ndecoration = \"{mode}\"\n")
}

/// One output and one client under [`BORDERED`] plus `extra`.
fn fixture(extra: &str) -> (Fixture, ClientId) {
    let mut f = Fixture::with_config(config(&format!("{BORDERED}{extra}")));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    (f, id)
}

/// A focused 400x300 window `"w"`, mapped under [`BORDERED`] plus `extra`.
fn window_under(extra: &str) -> (Fixture, ClientId, Window) {
    let (mut f, id) = fixture(extra);
    map_window(&mut f, id, "w", (400, 300));
    let window = window_by_app_id(&mut f, "w").unwrap();
    (f, id, window)
}

fn opened_with(mode: &DecorationMode) -> (Fixture, ClientId, Window) {
    window_under(&rule("w", mode))
}

/// What a window opened with `decoration = mode` looks like.
fn reference(mode: &DecorationMode) -> Look {
    let (mut f, _, window) = opened_with(mode);
    look(&mut f, &window)
}

fn toggle(f: &mut Fixture, mode: &DecorationMode) {
    f.state()
        .execute_action(&Action::ToggleDecoration(mode.clone()));
}

fn focus(f: &mut Fixture, window: &Window) {
    f.state()
        .raise_and_focus(window, SERIAL_COUNTER.next_serial());
    assert_focused(f, window);
}

/// Focus picks the toggle's target, so a "nothing changed" check must not pass
/// because focus sat elsewhere.
fn assert_focused(f: &mut Fixture, window: &Window) {
    assert_eq!(
        f.state().focused_window().as_ref(),
        Some(window),
        "precondition: the action's target holds focus"
    );
}

fn reload_with_default_mode(f: &mut Fixture, default_mode: &str) {
    f.state()
        .reload_config_from_contents(&format!("{BORDERED}default_mode = \"{default_mode}\"\n"));
    // Only the udev render loop drains the mode intent a reload queues.
    f.state().pending_mode_changes.clear();
}

/// Every comparison below leans on this: were two modes to look alike, a toggle
/// between them could do nothing and still pass.
#[test]
fn under_the_test_config_each_mode_looks_different() {
    let [server, minimal, none] = MODES.each_ref().map(reference);
    assert_ne!(server, minimal);
    assert_ne!(minimal, none);
    assert_ne!(none, server);
}

#[test]
fn a_toggled_window_looks_opened_with_the_mode_and_toggles_back() {
    for opened in &MODES {
        for target in MODES.iter().filter(|m| *m != opened) {
            let (mut f, _, window) = opened_with(opened);

            toggle(&mut f, target);
            assert_eq!(
                look(&mut f, &window),
                reference(target),
                "opened {opened}, toggled {target}: looks opened with {target}"
            );

            toggle(&mut f, target);
            assert_eq!(
                look(&mut f, &window),
                reference(opened),
                "opened {opened}, toggled {target} twice: back to {opened}"
            );
        }
    }
}

#[test]
fn toggling_to_the_mode_a_window_opened_with_changes_nothing() {
    for mode in &MODES {
        let (mut f, _, window) = opened_with(mode);
        let before = look(&mut f, &window);

        toggle(&mut f, mode);

        assert_eq!(look(&mut f, &window), before, "opened {mode}");
    }
}

/// A switch from one toggled mode to another keeps the mode the window opened
/// with as the way back.
#[test]
fn a_window_switched_twice_goes_back_to_the_mode_it_opened_with() {
    let (mut f, _, window) = opened_with(&DecorationMode::Server);

    toggle(&mut f, &DecorationMode::Minimal);
    toggle(&mut f, &DecorationMode::None);
    toggle(&mut f, &DecorationMode::None);

    assert_eq!(look(&mut f, &window), reference(&DecorationMode::Server));
}

/// The app draws its own title bar; nothing the action switches to fits it.
#[test]
fn a_client_decorated_window_is_left_alone() {
    let client_rule = rule("w", &DecorationMode::Client);
    for (extra, which) in [(client_rule.as_str(), "client rule"), ("", "no rule")] {
        for target in &MODES {
            let (mut f, _, window) = window_under(extra);
            let before = look(&mut f, &window);

            toggle(&mut f, target);

            assert_eq!(look(&mut f, &window), before, "{which}, toggled {target}");
        }
    }
}

/// A window with no rule took its mode from `default_mode`; going back restores
/// exactly that, with no `decoration` value left behind for a later
/// `default_mode` to lose to.
#[test]
fn a_window_without_a_rule_toggles_back_to_following_default_mode() {
    let default_minimal = "default_mode = \"minimal\"\n";
    let (mut f, _, window) = window_under(default_minimal);
    let opened = look(&mut f, &window);

    toggle(&mut f, &DecorationMode::None);
    let (mut g, _, bare) = window_under(&format!(
        "{default_minimal}{}",
        rule("w", &DecorationMode::None)
    ));
    assert_eq!(look(&mut f, &window), look(&mut g, &bare));

    toggle(&mut f, &DecorationMode::None);
    assert_eq!(look(&mut f, &window), opened);
    assert_eq!(
        applied_rule(&server_surface(&window)).and_then(|r| r.decoration),
        None
    );
}

#[test]
fn the_ipc_action_verb_toggles_and_refuses_client() {
    let (mut f, _, window) = opened_with(&DecorationMode::Minimal);

    assert_eq!(
        dispatch(Request::Action("toggle-decoration none".into()), f.state()),
        Ok(Response::Ok)
    );
    assert_eq!(look(&mut f, &window), reference(&DecorationMode::None));

    assert!(
        dispatch(
            Request::Action("toggle-decoration client".into()),
            f.state()
        )
        .is_err()
    );
}

/// A `server` window `"w"` gone fullscreen, and how it looked before.
fn fullscreen_server_window() -> (Fixture, ClientId, ClientSurface, Window, Look) {
    let (mut f, id) = fixture(&rule("w", &DecorationMode::Server));
    let surface = map_window(&mut f, id, "w", (400, 300));
    let window = window_by_app_id(&mut f, "w").unwrap();
    let before = look(&mut f, &window);
    let output = f.state().active_output();
    f.state().enter_fullscreen(&window, output);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    (f, id, surface, window, before)
}

/// The client takes the restore size the exit configured, and the view settles.
fn finish_exit(f: &mut Fixture, id: ClientId, surface: &ClientSurface) {
    f.double_roundtrip(id);
    adopt_last_configure(f, id, surface);
    tick_until_settled(f);
}

/// The action must not take the guard that exits fullscreen first: the window
/// stays fullscreen and comes out of it with the bar it went in with.
#[test]
fn a_fullscreen_window_stays_fullscreen_and_keeps_its_bar() {
    let (mut f, id, surface, window, before) = fullscreen_server_window();
    assert_focused(&mut f, &window);

    toggle(&mut f, &DecorationMode::Minimal);
    assert!(f.state().is_window_fullscreen(&window), "still fullscreen");

    f.state().exit_fullscreen();
    finish_exit(&mut f, id, &surface);
    assert_eq!(look(&mut f, &window), before);
}

/// A toggle between the exit and the client taking its restore size is
/// refused: the window settles with the bar it went in with.
#[test]
fn a_window_still_settling_out_of_fullscreen_is_left_alone() {
    let (mut f, id, surface, window, before) = fullscreen_server_window();
    f.state().exit_fullscreen();
    assert_focused(&mut f, &window);

    toggle(&mut f, &DecorationMode::Minimal);

    finish_exit(&mut f, id, &surface);
    assert_eq!(look(&mut f, &window), before);
}

/// A fit or fill was sized against the bar the window has now; the toggle
/// would leave it a bar off the area it fills.
#[test]
fn fit_and_filled_windows_are_left_alone() {
    for action in [Action::FitWindow, Action::FillWindow] {
        let (mut f, id) = fixture(&rule("w", &DecorationMode::Server));
        let surface = map_window(&mut f, id, "w", (400, 300));
        let window = window_by_app_id(&mut f, "w").unwrap();
        f.state().execute_action(&action);
        f.double_roundtrip(id);
        adopt_last_configure(&mut f, id, &surface);
        settle(&mut f);
        tick_until_settled(&mut f);
        assert!(
            f.state().stage.is_fit(&window) || f.state().stage.is_fill(&window),
            "precondition: {action} took"
        );
        assert_focused(&mut f, &window);
        let before = look(&mut f, &window);

        toggle(&mut f, &DecorationMode::Minimal);

        assert_eq!(look(&mut f, &window), before, "{action}");
    }
}

#[test]
fn widgets_are_left_alone() {
    for kind in ["true", "\"movable\""] {
        let (mut f, id) = fixture(&format!(
            "{}widget = {kind}\n",
            rule("w", &DecorationMode::Server)
        ));
        map_window(&mut f, id, "w", (400, 300));
        let widget = window_by_app_id(&mut f, "w").unwrap();
        focus(&mut f, &widget);
        let before = look(&mut f, &widget);

        toggle(&mut f, &DecorationMode::Minimal);

        assert_eq!(look(&mut f, &widget), before, "widget = {kind}");
    }
}

/// A pin holds its screen spot and has no canvas frame for the switch to
/// re-measure.
#[test]
fn a_pinned_window_is_left_alone() {
    let (mut f, _, window) = opened_with(&DecorationMode::Server);
    f.state().execute_action(&Action::TogglePinToScreen);
    assert!(f.state().is_pinned(&window), "precondition: pinned");
    assert_focused(&mut f, &window);
    let decoration = || applied_rule(&server_surface(&window)).and_then(|r| r.decoration);
    let before = (look(&mut f, &window), decoration());

    toggle(&mut f, &DecorationMode::Minimal);

    assert_eq!((look(&mut f, &window), decoration()), before);
}

/// An app that asks for client-side decoration after mapping under a `server`
/// rule keeps the bar, so its mode is `server`, and the bar can be hidden.
#[test]
fn a_server_window_whose_app_turns_to_client_side_can_still_hide_its_bar() {
    let (mut f, _, window) = opened_with(&DecorationMode::Server);
    let toplevel = window.toplevel().unwrap().clone();
    <DriftWm as XdgDecorationHandler>::request_mode(f.state(), toplevel, Mode::ClientSide);
    let bar = f.state().config.decorations.title_bar_height;
    assert_eq!(
        f.state().window_ssd_bar(&window),
        bar,
        "precondition: the rule kept the bar"
    );

    toggle(&mut f, &DecorationMode::Minimal);
    assert_eq!(f.state().window_ssd_bar(&window), 0, "hidden");

    toggle(&mut f, &DecorationMode::Minimal);
    assert_eq!(f.state().window_ssd_bar(&window), bar, "back");
}

/// Our bar over an app's own title bar would show two.
#[test]
fn a_minimal_window_whose_app_draws_its_own_bar_gets_no_second_one() {
    let (mut f, _, window) = opened_with(&DecorationMode::Minimal);
    let toplevel = window.toplevel().unwrap().clone();
    <DriftWm as XdgDecorationHandler>::request_mode(f.state(), toplevel, Mode::ClientSide);

    toggle(&mut f, &DecorationMode::Server);

    assert_eq!(f.state().window_ssd_bar(&window), 0);
}

/// Our bar came from the app asking for it, not from a rule. Once the app has
/// switched to drawing its own, toggling back must not put ours over it.
#[test]
fn a_negotiated_bar_does_not_come_back_over_the_apps_own() {
    let (mut f, _, window) = window_under("");
    let toplevel = window.toplevel().unwrap().clone();
    <DriftWm as XdgDecorationHandler>::request_mode(f.state(), toplevel.clone(), Mode::ServerSide);
    let bar = f.state().config.decorations.title_bar_height;
    assert_eq!(
        f.state().window_ssd_bar(&window),
        bar,
        "precondition: the app asked for ours"
    );

    toggle(&mut f, &DecorationMode::None);
    <DriftWm as XdgDecorationHandler>::request_mode(f.state(), toplevel, Mode::ClientSide);
    toggle(&mut f, &DecorationMode::None);

    assert_eq!(f.state().window_ssd_bar(&window), 0);
    assert_eq!(look(&mut f, &window), reference(&DecorationMode::Client));
}

/// A no-rule window under `default_mode` whose app asked for our bar after
/// mapping, and how it looks then.
fn negotiated_server_side_under(default_mode: &str) -> (Fixture, Window, Look) {
    let (mut f, _, window) = window_under(&format!("default_mode = \"{default_mode}\"\n"));
    let toplevel = window.toplevel().unwrap().clone();
    <DriftWm as XdgDecorationHandler>::request_mode(f.state(), toplevel, Mode::ServerSide);
    let opened = look(&mut f, &window);
    (f, window, opened)
}

/// `minimal` draws no bar for the app that asked for one; `client` would.
/// Going back after a reload to `client` restores what the window opened with.
#[test]
fn a_window_that_opened_without_a_bar_goes_back_without_one_after_a_reload() {
    let (mut f, window, opened) = negotiated_server_side_under("minimal");
    assert_eq!(opened.bar, 0, "precondition: minimal drew no bar");

    toggle(&mut f, &DecorationMode::None);
    assert_ne!(look(&mut f, &window), opened, "precondition: switched");
    reload_with_default_mode(&mut f, "client");
    toggle(&mut f, &DecorationMode::None);

    assert_eq!(look(&mut f, &window), opened);
}

/// The reverse: a bar the app negotiated under `client` comes back after a
/// reload to `minimal`, which would not draw one.
#[test]
fn a_window_that_opened_with_a_bar_gets_it_back_after_a_reload() {
    let (mut f, window, opened) = negotiated_server_side_under("client");
    assert!(opened.bar > 0, "precondition: the app got our bar");

    toggle(&mut f, &DecorationMode::Minimal);
    assert_ne!(look(&mut f, &window), opened, "precondition: switched");
    reload_with_default_mode(&mut f, "minimal");
    toggle(&mut f, &DecorationMode::Minimal);

    assert_eq!(look(&mut f, &window), opened);
}

/// The snap rect is cached at settle events. A frame that changes without the
/// cache following would read as a resize on the next commit.
#[test]
fn the_cached_snap_rect_follows_the_frame() {
    let (mut f, _, window) = opened_with(&DecorationMode::Server);
    let id = server_surface(&window).id();
    let element = StageWindow::Client(window.clone());
    for target in [DecorationMode::Minimal, DecorationMode::None] {
        for step in ["switched", "back"] {
            toggle(&mut f, &target);
            let cached = f.state().stable_snap_rects.get(&id).copied().unwrap();
            let live = f.state().snap_rect_for(&element).unwrap();
            assert_eq!(edges(&cached), edges(&live), "{target}, {step}");
        }
    }
}

#[test]
fn going_back_restores_a_rules_own_border_width() {
    let (mut f, _, window) = window_under(&format!(
        "{}border_width = 9\n",
        rule("w", &DecorationMode::Minimal)
    ));
    assert_eq!(f.state().element_chrome(&window).border, 9);

    toggle(&mut f, &DecorationMode::None);
    assert_eq!(f.state().element_chrome(&window).border, 0);

    toggle(&mut f, &DecorationMode::None);
    assert_eq!(f.state().element_chrome(&window).border, 9);
}

fn edges(r: &SnapRect) -> [f64; 4] {
    [r.x_low, r.y_low, r.x_high, r.y_high]
}

fn frame(f: &mut Fixture, window: &Window) -> SnapRect {
    f.state()
        .snap_rect_for(&StageWindow::Client(window.clone()))
        .unwrap()
}

/// Map `app_id` with its frame's top-left at `corner`, chrome and all.
fn map_frame_at(
    f: &mut Fixture,
    id: ClientId,
    app_id: &str,
    size: (u16, u16),
    corner: impl FnOnce(&SnapRect) -> (f64, f64),
) -> Window {
    map_window(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    place_frame_at(f, &window, corner);
    window
}

/// Move `window` so its frame's top-left lands at `corner`.
fn place_frame_at(f: &mut Fixture, window: &Window, corner: impl FnOnce(&SnapRect) -> (f64, f64)) {
    let rect = frame(f, window);
    let loc = f.state().stage.position_of_i32(window).unwrap();
    let (x, y) = corner(&rect);
    let to = (
        loc.x + (x - rect.x_low) as i32,
        loc.y + (y - rect.y_low) as i32,
    );
    f.state()
        .map_window(StageWindow::Client(window.clone()), to, false);
}

/// The gap between two frames side by side or stacked: the one positive
/// distance between facing edges.
fn frame_gap(a: &SnapRect, b: &SnapRect) -> f64 {
    [
        b.x_low - a.x_high,
        a.x_low - b.x_high,
        b.y_low - a.y_high,
        a.y_low - b.y_high,
    ]
    .into_iter()
    .fold(f64::MIN, f64::max)
}

/// `neighbour` is docked to `primary`: one cluster, frames exactly a gap apart.
fn assert_docked(f: &mut Fixture, primary: &Window, neighbour: &Window, when: &str) {
    let gap = f.state().config.snap_gap;
    let rects = f.state().all_windows_with_snap_rects();
    assert!(
        driftwm::layout::cluster::cluster_of(&StageWindow::Client(primary.clone()), &rects, gap)
            .contains(&StageWindow::Client(neighbour.clone())),
        "{when}: one cluster"
    );
    let (a, b) = (frame(f, primary), frame(f, neighbour));
    assert_eq!(frame_gap(&a, &b), gap, "{when}: frames a gap apart");
}

/// Toggle `primary` to `target` and back: after each, `neighbour` is still
/// docked to its frame, and its content has the place and size it had.
fn assert_neighbour_follows(
    f: &mut Fixture,
    primary: &Window,
    neighbour: &Window,
    target: DecorationMode,
) {
    let content = |f: &mut Fixture| {
        (
            f.state().stage.position_of_i32(primary),
            primary.geometry().size,
        )
    };
    assert_docked(f, primary, neighbour, "precondition");
    let before = content(f);
    focus(f, primary);

    for step in ["switched", "back"] {
        toggle(f, &target);
        tick_until_settled(f);

        assert_docked(f, primary, neighbour, step);
        assert_eq!(
            content(f),
            before,
            "{step}: the content kept its place and size"
        );
    }
}

/// A `minimal` window `"primary"` with `"neighbour"` docked to its right.
fn neighbour_to_the_right() -> (Fixture, Window, Window) {
    let (mut f, id) = fixture(&rule("primary", &DecorationMode::Minimal));
    let gap = f.state().config.snap_gap;
    let primary = map_frame_at(&mut f, id, "primary", (400, 300), |_| (900.0, 300.0));
    let a = frame(&mut f, &primary);
    let neighbour = map_frame_at(&mut f, id, "neighbour", (300, 300), |_| {
        (a.x_high + gap, a.y_low)
    });
    settle(&mut f);
    tick_until_settled(&mut f);
    (f, primary, neighbour)
}

#[test]
fn a_neighbour_to_the_right_follows_the_border() {
    let (mut f, primary, neighbour) = neighbour_to_the_right();

    assert_neighbour_follows(&mut f, &primary, &neighbour, DecorationMode::None);
}

/// A drag re-places the cluster from where it started on every motion, which
/// would undo the neighbour's follow, so the toggle waits for the release.
#[test]
fn a_toggle_during_a_drag_does_nothing_and_works_after_the_release() {
    let (mut f, primary, neighbour) = neighbour_to_the_right();
    let state = |f: &mut Fixture| {
        (
            look(f, &primary),
            f.state().stage.position_of_i32(&primary),
            f.state().stage.position_of_i32(&neighbour),
        )
    };
    focus(&mut f, &primary);
    // Bring the pair on screen for the pointer to reach.
    f.state().execute_action(&Action::CenterWindow);
    settle(&mut f);
    let loc = f.state().stage.position_of_i32(&primary).unwrap();
    let on_primary = Point::from((f64::from(loc.x + 200), f64::from(loc.y + 150)));
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, on_primary);
    // The default `move-snapped-windows` binding grabs on the press.
    key_press(&mut f, KEY_LEFTALT);
    key_press(&mut f, KEY_LEFTSHIFT);
    press(&mut f, &mouse, BTN_LEFT);
    assert!(
        f.state().seat.get_pointer().unwrap().is_grabbed(),
        "precondition: dragging"
    );
    assert_focused(&mut f, &primary);
    let before = state(&mut f);

    toggle(&mut f, &DecorationMode::None);
    assert_eq!(state(&mut f), before, "during the drag");

    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTSHIFT);
    key_release(&mut f, KEY_LEFTALT);
    toggle(&mut f, &DecorationMode::None);
    tick_until_settled(&mut f);
    assert_eq!(look(&mut f, &primary), reference(&DecorationMode::None));
    assert_docked(&mut f, &primary, &neighbour, "after the release");
}

#[test]
fn a_toggle_during_a_touch_drag_does_nothing_and_works_after_the_lift() {
    let Stacked { mut f, p, n, .. } = n_docked_above_p("", false);
    let state = |f: &mut Fixture| (look(f, &p), window_position(f, &p), window_position(f, &n));
    let loc = window_position(&mut f, &p);
    let bar = f64::from(f.state().config.decorations.title_bar_height);
    let on_bar = Point::from((f64::from(loc.x + 200), f64::from(loc.y) - bar / 2.0));
    touch_down(&mut f, on_bar, 0);
    assert!(
        !f.state().interactive_move.is_empty(),
        "precondition: dragging"
    );
    assert_focused(&mut f, &p);
    let before = state(&mut f);

    toggle(&mut f, &DecorationMode::Minimal);
    assert_eq!(state(&mut f), before, "during the drag");

    touch_up(&mut f, 0);
    toggle(&mut f, &DecorationMode::Minimal);
    tick_until_settled(&mut f);
    assert_eq!(look(&mut f, &p), reference(&DecorationMode::Minimal));
    assert_docked(&mut f, &p, &n, "after the lift");
}

/// A touch binding fires from inside the touch grab that every finger-down
/// installs, which is no drag.
#[test]
fn a_touch_bound_toggle_switches_the_tapped_window() {
    let tap = "[touch.on-window]\n\"1-finger-tap\" = \"toggle-decoration none\"\n";
    let (mut f, id) = fixture(&format!("{tap}{}", rule("w", &DecorationMode::Minimal)));
    map_window(&mut f, id, "w", (400, 300));
    let w = window_by_app_id(&mut f, "w").unwrap();
    f.state().execute_action(&Action::CenterWindow);
    settle(&mut f);
    let loc = window_position(&mut f, &w);
    let on_w = Point::from((f64::from(loc.x + 200), f64::from(loc.y + 150)));

    touch_down(&mut f, on_w, 0);
    touch_up(&mut f, 0);

    assert_eq!(look(&mut f, &w), reference(&DecorationMode::None));
}

/// A `minimal` window `"p"` docked below a focused `"w"` centred on screen, and
/// `"w"`'s client surface.
fn p_docked_below_w() -> (Fixture, ClientId, ClientSurface, Window, Window) {
    let (mut f, id) = fixture(&rule("p", &DecorationMode::Minimal));
    let gap = f.state().config.snap_gap;
    let w_surface = map_window(&mut f, id, "w", (400, 300));
    let w = window_by_app_id(&mut f, "w").unwrap();
    let a = frame(&mut f, &w);
    let p = map_frame_at(&mut f, id, "p", (400, 200), |_| (a.x_low, a.y_high + gap));
    focus(&mut f, &w);
    f.state().execute_action(&Action::CenterWindow);
    settle(&mut f);
    tick_until_settled(&mut f);
    assert_docked(&mut f, &w, &p, "precondition");
    (f, id, w_surface, w, p)
}

#[test]
fn a_neighbour_above_follows_a_bar_the_window_gains() {
    let (mut f, _, _, w, p) = p_docked_below_w();
    focus(&mut f, &p);
    let before = f.state().stage.position_of_i32(&w);

    toggle(&mut f, &DecorationMode::Server);
    tick_until_settled(&mut f);

    assert_eq!(look(&mut f, &p), reference(&DecorationMode::Server));
    assert_ne!(f.state().stage.position_of_i32(&w), before, "pushed up");
    assert_docked(&mut f, &w, &p, "after");
}

/// Run `action` on the focused window through the client taking the size it
/// was configured, with the view and the animations settled.
fn act_and_settle(f: &mut Fixture, id: ClientId, surface: &ClientSurface, action: &Action) {
    f.state().execute_action(action);
    f.double_roundtrip(id);
    adopt_last_configure(f, id, surface);
    settle(f);
    tick_until_settled(f);
}

/// [`p_docked_below_w`] with `"w"` filled, then pushed by `"p"` dropping its
/// border. `filled` and `fill_view` are from before the push.
struct PushedFill {
    f: Fixture,
    id: ClientId,
    w_surface: ClientSurface,
    w: Window,
    filled: FillRecord,
    fill_view: (Point<f64, Logical>, f64),
    pushed_by: Point<i32, Logical>,
}

fn filled_w_pushed_by_a_toggle() -> PushedFill {
    let (mut f, id, w_surface, w, p) = p_docked_below_w();
    act_and_settle(&mut f, id, &w_surface, &Action::FillWindow);
    let filled = FillRecord::of(&mut f, &w).expect("precondition: filled");
    assert_docked(&mut f, &w, &p, "precondition: the fill kept the pair");
    let fill_view = (f.state().camera(), f.state().zoom());
    let before = window_position(&mut f, &w);
    focus(&mut f, &p);

    toggle(&mut f, &DecorationMode::None);
    tick_until_settled(&mut f);

    assert_docked(&mut f, &w, &p, "precondition: w followed");
    let pushed_by = window_position(&mut f, &w) - before;
    assert_ne!(pushed_by, Point::default(), "precondition: w was pushed");
    PushedFill {
        f,
        id,
        w_surface,
        w,
        filled,
        fill_view,
        pushed_by,
    }
}

#[test]
fn a_filled_neighbour_pushed_by_a_toggle_stays_filled_where_it_landed() {
    let mut s = filled_w_pushed_by_a_toggle();

    assert_eq!(
        FillRecord::of(&mut s.f, &s.w),
        Some(s.filled.moved_by(s.pushed_by))
    );
}

#[test]
fn center_window_takes_a_pushed_filled_neighbour_to_its_fill_view_moved_with_it() {
    let mut s = filled_w_pushed_by_a_toggle();
    let (fill_camera, fill_zoom) = s.fill_view;
    // Away from the fill view, at another zoom, so landing on it is the restore.
    park_view(&mut s.f, Point::from((4000.0, -3000.0)), 0.5);
    focus(&mut s.f, &s.w);

    s.f.state().execute_action(&Action::CenterWindow);
    settle(&mut s.f);

    let (camera, zoom) = (s.f.state().camera(), s.f.state().zoom());
    let expected = fill_camera + s.pushed_by.to_f64();
    assert!(
        (camera.x - expected.x).abs() < 1e-6
            && (camera.y - expected.y).abs() < 1e-6
            && (zoom - fill_zoom).abs() < 1e-9,
        "camera {camera:?} at zoom {zoom}, expected {expected:?} at zoom {fill_zoom}"
    );
}

#[test]
fn unfilling_a_pushed_neighbour_restores_its_size_where_the_push_left_it() {
    let mut s = filled_w_pushed_by_a_toggle();
    focus(&mut s.f, &s.w);

    act_and_settle(&mut s.f, s.id, &s.w_surface, &Action::FillWindow);

    let at = window_position(&mut s.f, &s.w);
    assert_eq!(
        (CanvasLoc::from((at.x, at.y)), s.w.geometry().size),
        (
            s.filled.pre_fill_position + s.pushed_by,
            s.filled.pre_fill_size
        )
    );
}

/// A `minimal` window `"p"` docked above a focused `"w"` centred on screen, and
/// `"w"`'s client surface.
fn p_docked_above_w() -> (Fixture, ClientId, ClientSurface, Window, Window) {
    let (mut f, id) = fixture(&rule("p", &DecorationMode::Minimal));
    let gap = f.state().config.snap_gap;
    let w_surface = map_window(&mut f, id, "w", (400, 300));
    let w = window_by_app_id(&mut f, "w").unwrap();
    let a = frame(&mut f, &w);
    let p = map_frame_at(&mut f, id, "p", (400, 200), |own| {
        (a.x_low, a.y_low - gap - (own.y_high - own.y_low))
    });
    focus(&mut f, &w);
    f.state().execute_action(&Action::CenterWindow);
    settle(&mut f);
    tick_until_settled(&mut f);
    assert_docked(&mut f, &w, &p, "precondition");
    (f, id, w_surface, w, p)
}

fn owes_a_settle(f: &mut Fixture, window: &Window) -> bool {
    f.state()
        .pending_recenter
        .contains_key(&server_surface(window).id())
}

/// `"p"` drops its border while `"w"` still owes the settle of an exit, then
/// `"w"`'s client takes the size it was configured. Returns how far the toggle
/// pushed `"w"` and where `"w"` sat before it.
fn push_while_settling(
    f: &mut Fixture,
    id: ClientId,
    w_surface: &ClientSurface,
    w: &Window,
    p: &Window,
) -> (Point<i32, Logical>, Point<i32, Logical>) {
    assert!(owes_a_settle(f, w), "precondition: w owes a settle");
    let before = window_position(f, w);
    focus(f, p);

    toggle(f, &DecorationMode::None);

    let pushed_by = window_position(f, w) - before;
    assert_ne!(pushed_by, Point::default(), "precondition: w was pushed");
    adopt_last_configure(f, id, w_surface);
    assert!(!owes_a_settle(f, w), "precondition: w settled");
    tick_until_settled(f);
    (pushed_by, before)
}

#[test]
fn a_window_settling_out_of_a_fill_lands_where_a_push_left_it() {
    let (mut f, id, w_surface, w, p) = p_docked_above_w();
    act_and_settle(&mut f, id, &w_surface, &Action::FillWindow);
    assert!(f.state().stage.is_fill(&w), "precondition: filled");
    f.state().execute_action(&Action::FillWindow);
    f.double_roundtrip(id);

    let (pushed_by, before) = push_while_settling(&mut f, id, &w_surface, &w, &p);

    assert_eq!(window_position(&mut f, &w), before + pushed_by);
    assert_docked(&mut f, &p, &w, "after the settle");
}

/// A filled window keeps its fill through fullscreen, so its record has to land
/// with it too.
#[test]
fn a_filled_window_settling_out_of_fullscreen_lands_with_its_record_where_a_push_left_it() {
    let (mut f, id, w_surface, w, p) = p_docked_above_w();
    act_and_settle(&mut f, id, &w_surface, &Action::FillWindow);
    let filled = FillRecord::of(&mut f, &w).expect("precondition: filled");
    let output = f.state().active_output();
    f.state().enter_fullscreen(&w, output);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &w_surface);
    f.state().exit_fullscreen();
    f.double_roundtrip(id);
    assert!(f.state().stage.is_fill(&w), "precondition: still filled");

    let (pushed_by, before) = push_while_settling(&mut f, id, &w_surface, &w, &p);

    assert_eq!(window_position(&mut f, &w), before + pushed_by);
    assert_eq!(FillRecord::of(&mut f, &w), Some(filled.moved_by(pushed_by)));
    assert_docked(&mut f, &p, &w, "after the settle");
}

/// [`p_docked_below_w`] with `"w"` fit snapped, which pushes `"p"` down out of
/// its way, then pushed up by a bar `"p"` gains. `docked` is where `"p"` sat
/// before the fit, `fit_push` is from before the bar.
struct PushedFit {
    f: Fixture,
    id: ClientId,
    w_surface: ClientSurface,
    w: Window,
    p: Window,
    docked: Point<i32, Logical>,
    fit_push: FitPushRecord,
    pushed_by: Point<i32, Logical>,
}

fn fit_w_pushed_by_a_toggle() -> PushedFit {
    let (mut f, id, w_surface, w, p) = p_docked_below_w();
    let docked = window_position(&mut f, &p);
    act_and_settle(&mut f, id, &w_surface, &Action::FitWindowSnapped);
    let fit_push = FitPushRecord::of(&mut f, &w).expect("precondition: the fit pushed p");
    assert_docked(&mut f, &w, &p, "precondition: the fit kept the pair");
    let before = window_position(&mut f, &w);
    focus(&mut f, &p);

    toggle(&mut f, &DecorationMode::Server);
    tick_until_settled(&mut f);

    assert_docked(&mut f, &w, &p, "precondition: w followed");
    let pushed_by = window_position(&mut f, &w) - before;
    assert_ne!(pushed_by, Point::default(), "precondition: w was pushed");
    PushedFit {
        f,
        id,
        w_surface,
        w,
        p,
        docked,
        fit_push,
        pushed_by,
    }
}

#[test]
fn a_fit_neighbour_pushed_by_a_toggle_carries_its_fit_push_along() {
    let mut s = fit_w_pushed_by_a_toggle();

    assert_eq!(
        FitPushRecord::of(&mut s.f, &s.w),
        Some(s.fit_push.moved_by(s.pushed_by))
    );
}

/// The close finds what the fit pushed around the fit window's moved frame and
/// brings it back. `"p"`'s bar grew upward, so its content goes back to where
/// it docked.
#[test]
fn closing_a_fit_neighbour_a_toggle_pushed_brings_back_what_its_fit_pushed() {
    let mut s = fit_w_pushed_by_a_toggle();

    client_close(&mut s.f, s.id, &s.w_surface);

    assert_eq!(window_position(&mut s.f, &s.p), s.docked);
}

#[test]
fn a_neighbour_above_follows_the_title_bar() {
    let (mut f, id) = fixture(&rule("primary", &DecorationMode::Server));
    let gap = f.state().config.snap_gap;
    let primary = map_frame_at(&mut f, id, "primary", (400, 300), |_| (900.0, 300.0));
    let a = frame(&mut f, &primary);
    let neighbour = map_frame_at(&mut f, id, "neighbour", (400, 200), |own| {
        (a.x_low, a.y_low - gap - (own.y_high - own.y_low))
    });
    settle(&mut f);
    tick_until_settled(&mut f);

    assert_neighbour_follows(&mut f, &primary, &neighbour, DecorationMode::Minimal);
}

#[test]
fn neighbours_to_the_left_and_below_follow_the_border() {
    let (mut f, id) = fixture(&rule("primary", &DecorationMode::Minimal));
    let gap = f.state().config.snap_gap;
    let primary = map_frame_at(&mut f, id, "primary", (400, 300), |_| (900.0, 300.0));
    let a = frame(&mut f, &primary);
    let left = map_frame_at(&mut f, id, "left", (300, 300), |own| {
        (a.x_low - gap - (own.x_high - own.x_low), a.y_low)
    });
    let below = map_frame_at(&mut f, id, "below", (400, 200), |_| {
        (a.x_low, a.y_high + gap)
    });
    settle(&mut f);
    tick_until_settled(&mut f);

    for neighbour in [&left, &below] {
        assert_neighbour_follows(&mut f, &primary, neighbour, DecorationMode::None);
    }
}

#[test]
fn a_neighbour_of_a_neighbour_follows_the_border() {
    let (mut f, primary, near) = neighbour_to_the_right();
    let id = f.add_client();
    let gap = f.state().config.snap_gap;
    let b = frame(&mut f, &near);
    let far = map_frame_at(&mut f, id, "far", (300, 300), |_| (b.x_high + gap, b.y_low));
    settle(&mut f);
    tick_until_settled(&mut f);
    assert_docked(&mut f, &near, &far, "precondition");
    focus(&mut f, &primary);

    for step in ["switched", "back"] {
        toggle(&mut f, &DecorationMode::None);
        tick_until_settled(&mut f);

        assert_docked(&mut f, &primary, &near, step);
        assert_docked(&mut f, &near, &far, step);
    }
}

/// A focused `server` window `"p"` with `"n"` docked above it, under `extra`.
/// Toggled, `"p"` is switched to `minimal` and `"n"` has slid down after it.
struct Stacked {
    f: Fixture,
    id: ClientId,
    p_surface: ClientSurface,
    n_surface: ClientSurface,
    p: Window,
    n: Window,
}

fn n_docked_above_p(extra: &str, toggled: bool) -> Stacked {
    let (mut f, id) = fixture(&format!("{extra}{}", rule("p", &DecorationMode::Server)));
    let p_surface = map_window(&mut f, id, "p", (400, 300));
    n_docked_above(f, id, p_surface, toggled)
}

/// [`n_docked_above_p`] for a `"p"` already mapped with our bar.
fn n_docked_above(
    mut f: Fixture,
    id: ClientId,
    p_surface: ClientSurface,
    toggled: bool,
) -> Stacked {
    let gap = f.state().config.snap_gap;
    let p = window_by_app_id(&mut f, "p").unwrap();
    let a = frame(&mut f, &p);
    let n_surface = map_window(&mut f, id, "n", (400, 200));
    let n = window_by_app_id(&mut f, "n").unwrap();
    place_frame_at(&mut f, &n, |own| {
        (a.x_low, a.y_low - gap - (own.y_high - own.y_low))
    });
    focus(&mut f, &p);
    f.state().execute_action(&Action::CenterWindow);
    settle(&mut f);
    tick_until_settled(&mut f);
    assert_docked(&mut f, &p, &n, "precondition");
    if toggled {
        let before = f.state().stage.position_of_i32(&n);
        toggle(&mut f, &DecorationMode::Minimal);
        tick_until_settled(&mut f);
        assert_ne!(
            f.state().stage.position_of_i32(&n),
            before,
            "precondition: the neighbour followed the toggle"
        );
    }
    Stacked {
        f,
        id,
        p_surface,
        n_surface,
        p,
        n,
    }
}

/// Seat a desktop-entry cache resolving each `stem` to a launchable identity.
fn inject_cache(f: &mut Fixture, tmp: &TempDir, stems: &[&str]) {
    for stem in stems {
        let contents = format!("[Desktop Entry]\nType=Application\nName={stem}\nExec={stem}\n");
        std::fs::write(tmp.path().join(format!("{stem}.desktop")), contents).unwrap();
    }
    f.state().desktop_entry_cache = Some(DesktopEntryCache::new(vec![tmp.path().to_path_buf()]));
}

fn client_close(f: &mut Fixture, id: ClientId, surface: &ClientSurface) {
    f.client(id).window(surface).destroy();
    f.roundtrip(id);
    f.dispatch();
}

/// A null-buffer commit, the unmap some toolkits run before destroying.
fn client_unmap(f: &mut Fixture, id: ClientId, surface: &ClientSurface) {
    f.client(id).window(surface).attach_null();
    f.client(id).window(surface).commit();
    f.roundtrip(id);
    f.dispatch();
}

/// What `"p"` closing into a stand-in leaves behind.
#[derive(Debug, PartialEq)]
struct Converted {
    stand_in: Rectangle<i32, Logical>,
    csd: bool,
    neighbour: Option<Point<i32, Logical>>,
    /// The stack bottom to top, by app id.
    stack: Vec<String>,
}

/// `"p"` closes through `close` into a stand-in.
fn converted(mut s: Stacked, close: impl FnOnce(&mut Stacked)) -> Converted {
    let tmp = TempDir::new();
    inject_cache(&mut s.f, &tmp, &["p"]);
    s.f.touch_all_windows();
    close(&mut s);
    let f = &mut s.f;
    let stand_in = f
        .state()
        .stage
        .windows()
        .find_map(|w| w.suspended().cloned())
        .expect("a stand-in took the window's place");
    let element = StageWindow::Suspended(stand_in.clone());
    let converted = Converted {
        stand_in: Rectangle::new(
            f.state().stage.position_of_i32(&element).unwrap(),
            stand_in.size.get(),
        ),
        csd: stand_in.csd,
        neighbour: f.state().stage.position_of_i32(&s.n),
        stack: f
            .state()
            .stage
            .windows()
            .map(|w| match w.suspended() {
                Some(_) => "stand-in".to_string(),
                None => w.app_id_or_class().unwrap_or_default(),
            })
            .collect(),
    };
    f.state().dismiss_suspended(stand_in.id);
    converted
}

const SUSPEND_ON_CLOSE: &str = "[session]\nsuspend_on_close = true\n";

/// A toggle ends with the window: whatever outlives it records the window as
/// it opened.
#[test]
fn a_suspended_window_leaves_the_stand_in_it_opened_as() {
    let suspend = |s: &mut Stacked| {
        s.f.state().execute_action(&Action::SuspendWindow);
        client_close(&mut s.f, s.id, &s.p_surface);
    };
    assert_eq!(
        converted(n_docked_above_p("", true), suspend),
        converted(n_docked_above_p("", false), suspend)
    );
}

/// The stand-in takes back the bar `"p"` opened with and pushes the fit `"n"`
/// above it up, which stays fit with its fit push moved along.
#[test]
fn a_fit_neighbour_follows_a_stand_in_back_to_the_opened_frame_and_stays_fit() {
    let tmp = TempDir::new();
    let Stacked {
        mut f,
        id,
        p_surface,
        n_surface,
        p,
        n,
    } = n_docked_above_p("", true);
    inject_cache(&mut f, &tmp, &["p"]);
    focus(&mut f, &n);
    act_and_settle(&mut f, id, &n_surface, &Action::FitWindowSnapped);
    let fit_push = FitPushRecord::of(&mut f, &n).expect("precondition: the fit pushed p");
    focus(&mut f, &p);
    let before = window_position(&mut f, &n);

    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, id, &p_surface);

    let bar = f.state().config.decorations.title_bar_height;
    let followed_by = window_position(&mut f, &n) - before;
    assert_eq!(followed_by, Point::from((0, -bar)), "pushed up by the bar");
    assert!(f.state().stage.is_fit(&n), "still fit");
    assert_eq!(
        FitPushRecord::of(&mut f, &n),
        Some(fit_push.moved_by(followed_by))
    );
    let stand_in = f
        .state()
        .stage
        .windows()
        .find_map(|w| w.suspended().map(|s| s.id))
        .expect("a stand-in took the window's place");
    f.state().dismiss_suspended(stand_in);
}

#[test]
fn a_window_closing_into_a_stand_in_leaves_the_one_it_opened_as() {
    let close = |s: &mut Stacked| client_close(&mut s.f, s.id, &s.p_surface);
    assert_eq!(
        converted(n_docked_above_p(SUSPEND_ON_CLOSE, true), close),
        converted(n_docked_above_p(SUSPEND_ON_CLOSE, false), close)
    );
}

/// The unmap resets the role state before the destroy, the decoration mode the
/// app asked for with it; the stand-in still takes the frame it opened with.
#[test]
fn a_window_unmapped_before_it_closes_leaves_the_stand_in_it_opened_as() {
    assert_eq!(
        converted(n_docked_above_p(SUSPEND_ON_CLOSE, true), unmap_then_close),
        converted(n_docked_above_p(SUSPEND_ON_CLOSE, false), unmap_then_close)
    );
}

fn unmap_then_close(s: &mut Stacked) {
    client_unmap(&mut s.f, s.id, &s.p_surface);
    client_close(&mut s.f, s.id, &s.p_surface);
}

/// The follow back re-maps the windows it moves; the close must not lift them,
/// or the stand-in, over a window stacked above.
#[test]
fn a_stand_in_keeps_the_windows_place_in_the_stack() {
    let cover_then_close = |s: &mut Stacked| {
        map_window(&mut s.f, s.id, "x", (300, 200));
        let x = window_by_app_id(&mut s.f, "x").unwrap();
        let over_p = s.f.state().stage.position_of_i32(&s.p).unwrap() + Point::from((200, 150));
        s.f.state()
            .map_window(StageWindow::Client(x), canvas_loc(over_p), false);
        client_close(&mut s.f, s.id, &s.p_surface);
    };
    let converted_from = |toggled: bool| {
        converted(
            n_docked_above_p(SUSPEND_ON_CLOSE, toggled),
            cover_then_close,
        )
    };
    let untoggled = converted_from(false);
    assert_eq!(
        untoggled.stack.last().map(String::as_str),
        Some("x"),
        "precondition: x on top"
    );
    assert_eq!(converted_from(true), untoggled);
}

/// [`n_docked_above_p`] for a `"p"` with no `decoration` rule that wears our
/// bar because its app asked for one, under `suspend_on_close`.
fn n_docked_above_negotiated_p(toggled: bool) -> Stacked {
    let (mut f, id) = fixture(&format!("default_mode = \"client\"\n{SUSPEND_ON_CLOSE}"));
    let p_surface = map_window(&mut f, id, "p", (400, 300));
    let toplevel = window_by_app_id(&mut f, "p")
        .unwrap()
        .toplevel()
        .unwrap()
        .clone();
    <DriftWm as XdgDecorationHandler>::request_mode(f.state(), toplevel, Mode::ServerSide);
    n_docked_above(f, id, p_surface, toggled)
}

/// The unmap wipes the decoration mode the app asked for; that is not the app
/// giving up our bar.
#[test]
fn a_negotiated_bar_unmapped_before_it_closes_comes_back_on_the_stand_in() {
    assert_eq!(
        converted(n_docked_above_negotiated_p(true), unmap_then_close),
        converted(n_docked_above_negotiated_p(false), unmap_then_close)
    );
}

const RESTORE_WINDOWS: &str = "[session]\nrestore_windows = true\n";

/// The session file, written while the toggle is live.
fn saved_session(mut s: Stacked) -> Vec<SessionEntry> {
    let cache = TempDir::new();
    inject_cache(&mut s.f, &cache, &["p", "n"]);
    session_file(&mut s.f)
}

/// The session file as saved from the fixture's current state.
fn session_file(f: &mut Fixture) -> Vec<SessionEntry> {
    let dir = TempDir::new();
    let path = dir.path().join("session.json");
    f.state().session_store.path = Some(path.clone());
    f.state().session_store_write_now();
    session::read(&path).entries
}

#[test]
fn the_session_file_saves_a_toggled_window_as_it_opened() {
    let saved = saved_session(n_docked_above_p(RESTORE_WINDOWS, true));
    assert_eq!(saved.len(), 2, "precondition: both windows saved");
    assert_eq!(
        saved,
        saved_session(n_docked_above_p(RESTORE_WINDOWS, false))
    );
}

/// A fullscreen window has no frame on the canvas, yet the neighbour that
/// followed its toggle still has to be saved where the way back puts it.
#[test]
fn the_session_file_saves_a_toggled_window_gone_fullscreen_as_it_opened() {
    let fullscreen = |toggled: bool| {
        let mut s = n_docked_above_p(RESTORE_WINDOWS, toggled);
        let output = s.f.state().active_output();
        s.f.state().enter_fullscreen(&s.p, output);
        s.f.double_roundtrip(s.id);
        adopt_last_configure(&mut s.f, s.id, &s.p_surface);
        assert!(
            s.f.state().is_window_fullscreen(&s.p),
            "precondition: fullscreen"
        );
        saved_session(s)
    };
    let saved = fullscreen(true);
    assert_eq!(saved.len(), 2, "precondition: both windows saved");
    assert_eq!(saved, fullscreen(false));
}

/// A drag re-places its cluster from where it started on every motion, which
/// would undo a follow back: a window the drag carries that closes during it
/// leaves the stand-in it wore, docked to the window being dragged.
#[test]
fn a_toggled_window_closing_during_a_drag_is_captured_as_worn() {
    // Snapping off: it would pull the neighbour onto a stand-in within reach,
    // hiding where the drag itself puts it.
    let unsnapped = format!("{SUSPEND_ON_CLOSE}[snap]\nenabled = false\n");
    let Stacked {
        mut f,
        id,
        p_surface,
        n,
        ..
    } = n_docked_above_p(&unsnapped, true);
    let tmp = TempDir::new();
    inject_cache(&mut f, &tmp, &["p"]);
    let loc = window_position(&mut f, &n);
    let on_n = Point::from((f64::from(loc.x + 200), f64::from(loc.y + 100)));
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, on_n);
    // The default `move-snapped-windows` binding grabs on the press.
    key_press(&mut f, KEY_LEFTALT);
    key_press(&mut f, KEY_LEFTSHIFT);
    press(&mut f, &mouse, BTN_LEFT);
    assert!(
        f.state().seat.get_pointer().unwrap().is_grabbed(),
        "precondition: dragging"
    );
    pointer_to(&mut f, &mouse, on_n + Point::from((30.0, 0.0)));

    client_close(&mut f, id, &p_surface);
    pointer_to(&mut f, &mouse, on_n + Point::from((60.0, 0.0)));
    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTSHIFT);
    key_release(&mut f, KEY_LEFTALT);

    let stand_in = f
        .state()
        .stage
        .windows()
        .find_map(|w| w.suspended().cloned())
        .expect("a stand-in took the window's place");
    let gap = f.state().config.snap_gap;
    let stand_in_frame = f
        .state()
        .snap_rect_for(&StageWindow::Suspended(stand_in.clone()))
        .unwrap();
    assert_eq!(
        frame_gap(&frame(&mut f, &n), &stand_in_frame),
        gap,
        "the stand-in stays docked to the neighbour"
    );
    f.state().dismiss_suspended(stand_in.id);
}

/// A button held on another window is no move or resize grab: nothing re-places
/// the cluster, so the neighbour's follow back stands.
#[test]
fn a_window_closing_while_a_button_is_held_on_another_leaves_the_stand_in_it_opened_as() {
    let close_holding_a_button = |s: &mut Stacked| {
        let beside = frame(&mut s.f, &s.p);
        let o = map_frame_at(&mut s.f, s.id, "o", (300, 200), |_| {
            (beside.x_high + 200.0, beside.y_low)
        });
        let loc = window_position(&mut s.f, &o);
        let mouse = FakeDevice::mouse();
        pointer_to(
            &mut s.f,
            &mouse,
            Point::from((f64::from(loc.x + 150), f64::from(loc.y + 100))),
        );
        press(&mut s.f, &mouse, BTN_LEFT);
        assert!(
            s.f.state().seat.get_pointer().unwrap().is_grabbed(),
            "precondition: the press holds a click grab"
        );
        assert!(
            s.f.state().interactive_move.is_empty(),
            "precondition: no move grab"
        );

        client_close(&mut s.f, s.id, &s.p_surface);
        release(&mut s.f, &mouse, BTN_LEFT);
    };
    assert_eq!(
        converted(
            n_docked_above_p(SUSPEND_ON_CLOSE, true),
            close_holding_a_button
        ),
        converted(
            n_docked_above_p(SUSPEND_ON_CLOSE, false),
            close_holding_a_button
        )
    );
}

/// A pin closing itself has no frame on the canvas for its neighbours to
/// follow back to, so its stand-in takes the frame it wore and nothing moves.
#[test]
fn a_pin_closing_into_a_stand_in_is_captured_as_worn() {
    let mut s = n_docked_above_p(SUSPEND_ON_CLOSE, true);
    s.f.state().execute_action(&Action::TogglePinToScreen);
    assert!(s.f.state().is_pinned(&s.p), "precondition: pinned");
    let neighbour = s.f.state().stage.position_of_i32(&s.n);

    let converted = converted(s, |s| client_close(&mut s.f, s.id, &s.p_surface));

    assert!(converted.csd, "the stand-in has the barless origin worn");
    assert_eq!(converted.neighbour, neighbour);
}

/// A fit or filled window has no opened frame to go back to: its stand-in takes
/// the one it wears and the neighbour stays put.
#[test]
fn a_fit_or_filled_toggled_window_closing_into_a_stand_in_is_captured_as_worn() {
    for action in [
        Action::FitWindowSnapped,
        Action::FitWindow,
        Action::FillWindow,
    ] {
        let mut s = n_docked_above_p(SUSPEND_ON_CLOSE, true);
        act_and_settle(&mut s.f, s.id, &s.p_surface, &action);
        assert!(
            s.f.state().stage.is_fit(&s.p) || s.f.state().stage.is_fill(&s.p),
            "precondition: {action} took"
        );
        let mut before_close = None;

        let converted = converted(s, |s| {
            before_close = s.f.state().stage.position_of_i32(&s.n);
            client_close(&mut s.f, s.id, &s.p_surface);
        });

        assert!(converted.csd, "{action}: the stand-in has the worn origin");
        assert_eq!(converted.neighbour, before_close, "{action}");
    }
}

/// A neighbour's fill is carried along by the toggle's push and the way back
/// moves it by the same offset, so the session saves it as the untoggled
/// scenario does.
#[test]
fn the_session_file_saves_a_toggled_window_beside_a_filled_neighbour_as_it_opened() {
    let filled_n = |toggled: bool| {
        let mut s = n_docked_above_p(RESTORE_WINDOWS, false);
        focus(&mut s.f, &s.n);
        act_and_settle(&mut s.f, s.id, &s.n_surface, &Action::FillWindow);
        focus(&mut s.f, &s.p);
        assert!(s.f.state().stage.is_fill(&s.n), "precondition: n filled");
        assert_docked(&mut s.f, &s.p, &s.n, "precondition: the fill kept the pair");
        if toggled {
            let before = window_position(&mut s.f, &s.n);
            toggle(&mut s.f, &DecorationMode::Minimal);
            tick_until_settled(&mut s.f);
            assert_eq!(
                look(&mut s.f, &s.p),
                reference(&DecorationMode::Minimal),
                "p toggled"
            );
            assert_ne!(window_position(&mut s.f, &s.n), before, "n followed");
            assert!(s.f.state().stage.is_fill(&s.n), "n stays filled");
            assert_docked(&mut s.f, &s.p, &s.n, "after the toggle");
        }
        saved_session(s)
    };
    let saved = filled_n(true);
    assert_eq!(saved.len(), 2, "precondition: both windows saved");
    assert_eq!(saved, filled_n(false));
}

/// The session leaves a `restore_windows = false` window out, so nothing of its
/// toggle is undone there: the neighbour is saved where it sits.
#[test]
fn a_toggled_window_left_out_of_the_session_leaves_its_neighbour_as_it_sits() {
    let (cache, dir) = (TempDir::new(), TempDir::new());
    let path = dir.path().join("session.json");
    let left_out = "[[window_rules]]\napp_id = \"p\"\nrestore_windows = false\n";
    let mut s = n_docked_above_p(&format!("{RESTORE_WINDOWS}{left_out}"), true);
    inject_cache(&mut s.f, &cache, &["p", "n"]);
    s.f.state().session_store.path = Some(path.clone());
    let saved_n = |f: &mut Fixture| {
        f.state().session_store_write_now();
        let entries = session::read(&path).entries;
        let [n] = entries.as_slice() else {
            panic!("precondition: only the neighbour saved, got {entries:?}");
        };
        (n.position, n.size, n.csd)
    };
    let beside_p = saved_n(&mut s.f);

    client_close(&mut s.f, s.id, &s.p_surface);

    assert_eq!(beside_p, saved_n(&mut s.f));
}

/// `"n"` follows neither the toggle nor what undoes it, the session file and
/// the stand-in, if either of the two has `snap = false`.
#[test]
fn a_toggle_and_its_undo_move_no_neighbour_out_of_snapping() {
    for free in ["n", "p"] {
        let rule = format!("[[window_rules]]\napp_id = \"{free}\"\nsnap = false\n");
        let extra = format!("{RESTORE_WINDOWS}suspend_on_close = true\n{rule}");
        let cache = TempDir::new();
        let mut s = n_docked_above_p(&extra, false);
        inject_cache(&mut s.f, &cache, &["p", "n"]);
        let before = s.f.state().stage.position_of_i32(&s.n);
        let saved_before = session_file(&mut s.f);

        toggle(&mut s.f, &DecorationMode::Minimal);
        tick_until_settled(&mut s.f);

        assert_eq!(s.f.state().stage.position_of_i32(&s.n), before, "{free}");
        assert_eq!(session_file(&mut s.f), saved_before, "{free}");

        let left = converted(s, |s| client_close(&mut s.f, s.id, &s.p_surface));
        assert_eq!(left.neighbour, before, "{free}");
    }
}

/// Where `"d"` sits against `"c"`, with `"x"` docked above.
enum Trio {
    /// `"d"` to `"c"`'s right, and `"x"` spanning both.
    SideBySide,
    /// `"d"` below `"c"`, and `"x"` above `"c"`.
    Chain,
}

impl Trio {
    /// The pairs docked to each other.
    fn docked(&self) -> &'static [(&'static str, &'static str)] {
        match self {
            Trio::SideBySide => &[("x", "c"), ("x", "d"), ("c", "d")],
            Trio::Chain => &[("x", "c"), ("c", "d")],
        }
    }
}

/// A [`Trio`] under `restore_windows`.
struct Docked {
    f: Fixture,
    id: ClientId,
    c_surface: ClientSurface,
    d_surface: ClientSurface,
    /// Resolves the three app ids for as long as the scenario runs.
    _cache: TempDir,
}

/// A [`Trio`] with `"c"` and `"d"` opened in `opened`, then toggled to `to`,
/// `"c"` first.
fn toggled_trio(trio: &Trio, opened: &DecorationMode, to: &DecorationMode) -> Docked {
    let mut s = opened_trio(trio, opened);
    for app_id in ["c", "d"] {
        let window = window_by_app_id(&mut s.f, app_id).unwrap();
        focus(&mut s.f, &window);
        toggle(&mut s.f, to);
        tick_until_settled(&mut s.f);
    }
    assert_trio_docked(&mut s.f, trio, "precondition: after the toggles");
    s
}

/// A [`Trio`] with `"c"` and `"d"` opened in `opened`.
fn opened_trio(trio: &Trio, opened: &DecorationMode) -> Docked {
    let (mut f, id) = fixture(&format!(
        "{RESTORE_WINDOWS}{}{}",
        rule("c", opened),
        rule("d", opened)
    ));
    let gap = f.state().config.snap_gap;
    let c_surface = map_window(&mut f, id, "c", (400, 300));
    let c = window_by_app_id(&mut f, "c").unwrap();
    place_frame_at(&mut f, &c, |_| (300.0, 400.0));
    let a = frame(&mut f, &c);
    let d_surface = map_window(&mut f, id, "d", (400, 300));
    let d = window_by_app_id(&mut f, "d").unwrap();
    place_frame_at(&mut f, &d, |_| match trio {
        Trio::SideBySide => (a.x_high + gap, a.y_low),
        Trio::Chain => (a.x_low, a.y_high + gap),
    });
    let span = match trio {
        Trio::SideBySide => frame(&mut f, &d).x_high - a.x_low,
        Trio::Chain => a.x_high - a.x_low,
    };
    // Every frame here wears the same border.
    let width = span as i32 - 2 * f.state().element_chrome(&c).border;
    map_frame_at(&mut f, id, "x", (width as u16, 200), |own| {
        (a.x_low, a.y_low - gap - (own.y_high - own.y_low))
    });
    settle(&mut f);
    tick_until_settled(&mut f);
    assert_trio_docked(&mut f, trio, "precondition");
    let cache = TempDir::new();
    inject_cache(&mut f, &cache, &["c", "d", "x"]);
    Docked {
        f,
        id,
        c_surface,
        d_surface,
        _cache: cache,
    }
}

fn assert_trio_docked(f: &mut Fixture, trio: &Trio, when: &str) {
    for (one, other) in trio.docked() {
        let one = window_by_app_id(f, one).unwrap();
        let other = window_by_app_id(f, other).unwrap();
        assert_docked(f, &one, &other, when);
    }
}

/// The session file after `"c"` and then `"d"` close into stand-ins.
fn session_after_closing_in_turn(mut s: Docked) -> Vec<SessionEntry> {
    s.f.state().config.session.suspend_on_close = true;
    s.f.touch_all_windows();
    for surface in [&s.c_surface, &s.d_surface] {
        client_close(&mut s.f, s.id, surface);
    }
    // Off again before the teardown closes `"x"` into a stand-in too.
    s.f.state().config.session.suspend_on_close = false;
    let saved = session_file(&mut s.f);
    let stand_ins: Vec<_> =
        s.f.state()
            .stage
            .windows()
            .filter_map(|w| w.suspended().map(|s| s.id))
            .collect();
    assert_eq!(
        stand_ins.len(),
        2,
        "precondition: both closed into stand-ins"
    );
    for stand_in in stand_ins {
        s.f.state().dismiss_suspended(stand_in);
    }
    saved
}

/// The frame an entry records: `position` is its visual centre in rule space.
fn saved_frame(entry: &SessionEntry) -> SnapRect {
    let [x, y] = entry.position;
    let [w, h] = entry.size;
    let corner = driftwm::canvas::rule_to_internal(x, y, Size::from((w, h)));
    SnapRect {
        x_low: corner.x(),
        y_low: corner.y(),
        x_high: corner.x() + f64::from(w),
        y_high: corner.y() + f64::from(h),
    }
}

fn saved_entry<'a>(entries: &'a [SessionEntry], app_id: &str) -> &'a SessionEntry {
    entries
        .iter()
        .find(|e| e.app_id == app_id)
        .unwrap_or_else(|| panic!("{app_id} saved, got {entries:?}"))
}

fn assert_saved_docked(entries: &[SessionEntry], trio: &Trio, gap: f64) {
    for (one, other) in trio.docked() {
        let (a, b) = (
            saved_frame(saved_entry(entries, one)),
            saved_frame(saved_entry(entries, other)),
        );
        assert_eq!(
            frame_gap(&a, &b),
            gap,
            "{one} and {other} saved a gap apart"
        );
        assert!(
            (a.x_low < b.x_high && b.x_low < a.x_high)
                || (a.y_low < b.y_high && b.y_low < a.y_high),
            "{one} and {other} saved facing each other"
        );
    }
}

/// What the file says of each window, by app id.
fn saved_layout(entries: &[SessionEntry]) -> Vec<(String, [i64; 2], [i32; 2], bool)> {
    let mut layout: Vec<_> = entries
        .iter()
        .map(|e| (e.app_id.clone(), e.position, e.size, e.csd))
        .collect();
    layout.sort();
    layout
}

/// The file undid the toggles of `s`, opened in `opened`: a save that undid
/// nothing would still match a closing in turn that undid nothing. `"c"` and
/// `"d"` are saved as the untoggled windows are, and `"x"` is not saved where it
/// sits.
fn assert_saved_undone(
    s: &mut Docked,
    saved: &[SessionEntry],
    trio: &Trio,
    opened: &DecorationMode,
) {
    let as_opened = session_file(&mut opened_trio(trio, opened).f);
    for app_id in ["c", "d"] {
        let (got, want) = (saved_entry(saved, app_id), saved_entry(&as_opened, app_id));
        assert_eq!(
            (got.csd, got.size),
            (want.csd, want.size),
            "{app_id} saved as it opened"
        );
    }
    let x = window_by_app_id(&mut s.f, "x").unwrap();
    assert_ne!(
        edges(&saved_frame(saved_entry(saved, "x"))),
        edges(&frame(&mut s.f, &x)),
        "x saved where the undos put it"
    );
}

/// The save undoes each toggle as closing the windows one at a time would:
/// planned against the live layout alone, both undos push `"x"` back by a bar
/// and the file lifts it clear of both.
#[test]
fn the_session_file_saves_two_toggled_windows_as_closing_them_in_turn_leaves() {
    let toggled = || {
        toggled_trio(
            &Trio::SideBySide,
            &DecorationMode::Server,
            &DecorationMode::Minimal,
        )
    };
    let mut s = toggled();
    let gap = s.f.state().config.snap_gap;

    let saved = session_file(&mut s.f);

    assert_saved_docked(&saved, &Trio::SideBySide, gap);
    assert_saved_undone(&mut s, &saved, &Trio::SideBySide, &DecorationMode::Server);
    assert_eq!(
        saved_layout(&saved),
        saved_layout(&session_after_closing_in_turn(toggled()))
    );
}

#[test]
fn the_session_file_saves_two_windows_toggled_to_a_bar_as_closing_them_in_turn_leaves() {
    let toggled = || {
        toggled_trio(
            &Trio::SideBySide,
            &DecorationMode::Minimal,
            &DecorationMode::Server,
        )
    };
    let mut s = toggled();
    let gap = s.f.state().config.snap_gap;

    let saved = session_file(&mut s.f);

    assert_saved_docked(&saved, &Trio::SideBySide, gap);
    assert_saved_undone(&mut s, &saved, &Trio::SideBySide, &DecorationMode::Minimal);
    assert_eq!(
        saved_layout(&saved),
        saved_layout(&session_after_closing_in_turn(toggled()))
    );
}

#[test]
fn the_session_file_saves_a_toggled_chain_as_closing_it_in_turn_leaves() {
    let toggled = || {
        toggled_trio(
            &Trio::Chain,
            &DecorationMode::Server,
            &DecorationMode::Minimal,
        )
    };
    let mut s = toggled();
    let gap = s.f.state().config.snap_gap;

    let saved = session_file(&mut s.f);

    assert_saved_docked(&saved, &Trio::Chain, gap);
    assert_saved_undone(&mut s, &saved, &Trio::Chain, &DecorationMode::Server);
    assert_eq!(
        saved_layout(&saved),
        saved_layout(&session_after_closing_in_turn(toggled()))
    );
}

/// A fullscreen window has no canvas frame for another window's undo to move,
/// toggled or not, so the file does not depend on which of two toggled windows
/// is undone first.
#[test]
fn the_session_file_saves_a_chain_around_a_toggled_fullscreen_window_whatever_the_stack() {
    let saved_with_on_top = |top: &str| {
        let mut s = toggled_trio(
            &Trio::Chain,
            &DecorationMode::Server,
            &DecorationMode::Minimal,
        );
        let c = window_by_app_id(&mut s.f, "c").unwrap();
        let output = s.f.state().active_output();
        s.f.state().enter_fullscreen(&c, output);
        s.f.double_roundtrip(s.id);
        adopt_last_configure(&mut s.f, s.id, &s.c_surface);
        assert!(
            s.f.state().is_window_fullscreen(&c),
            "precondition: fullscreen"
        );
        let top = window_by_app_id(&mut s.f, top).unwrap();
        s.f.state().raise_window(&top, false);
        saved_layout(&session_file(&mut s.f))
    };
    assert_eq!(saved_with_on_top("c"), saved_with_on_top("d"));
}
