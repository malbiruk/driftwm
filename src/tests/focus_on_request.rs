//! `focus_on_request = false`: the app's own requests for the focus are refused.

use driftwm::protocols::foreign_toplevel::ForeignToplevelHandler;
use smithay::desktop::Window;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::wayland::xdg_activation::XdgActivationToken;
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;

use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, WindowSelector};
use crate::state::StageWindow;

use super::client::ClientId;
use super::real::TempDir;
use super::relaunch::{ask_for_the_focus, inject_cache, present_token};
use super::zoomed_membership::place;
use super::{
    Fixture, PositionOfI32, adopt_last_configure, config, keyboard_focus, map_window, park_view,
    server_surface, tick_until_settled, window_by_app_id,
};

const RULE: &str = r#"
[[window_rules]]
app_id = "ruled"
focus_on_request = false
"#;

struct Scene {
    f: Fixture,
    output: Output,
    app: ClientId,
    surface: ClientSurface,
    window: Window,
    other_app: ClientId,
    other_surface: ClientSurface,
    other: Window,
}

/// The `ruled` window far out of view, below another app's focused window.
fn far_away(toml: &str) -> Scene {
    let mut f = Fixture::with_config(config(toml));
    let output = f.add_output(1, (1920, 1080));
    let app = f.add_client();
    let surface = map_window(&mut f, app, "ruled", (400, 300));
    place(&mut f, "ruled", (5000, 5000));
    let other_app = f.add_client();
    let other_surface = map_window(&mut f, other_app, "other", (400, 300));
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    f.age_arrivals();
    let window = window_by_app_id(&mut f, "ruled").unwrap();
    let other = window_by_app_id(&mut f, "other").unwrap();
    assert_eq!(f.state().focused_window(), Some(other.clone()));
    Scene {
        f,
        output,
        app,
        surface,
        window,
        other_app,
        other_surface,
        other,
    }
}

#[derive(Debug, PartialEq)]
struct Desk {
    keyboard: Option<WlSurface>,
    stack: Vec<StageWindow>,
    camera: Point<f64, Logical>,
    camera_target: Option<Point<f64, Logical>>,
    zoom: f64,
    zoom_target: Option<f64>,
}

fn desk(f: &mut Fixture) -> Desk {
    Desk {
        keyboard: keyboard_focus(f),
        stack: f.state().stage.windows().cloned().collect(),
        camera: f.state().camera(),
        camera_target: f.state().camera_target(),
        zoom: f.state().zoom(),
        zoom_target: f.state().zoom_target(),
    }
}

fn assert_followed(s: &mut Scene) {
    assert_eq!(s.f.state().focused_window(), Some(s.window.clone()));
    assert!(s.f.state().camera_target().is_some(), "the view goes there");
}

#[test]
fn an_apps_own_request_leaves_focus_stack_and_view_alone() {
    for names_surface in [true, false] {
        let mut s = far_away(RULE);
        let requester = names_surface.then(|| s.surface.clone());
        let before = desk(&mut s.f);

        ask_for_the_focus(&mut s.f, s.app, &s.surface, requester.as_ref(), 1);

        assert_eq!(desk(&mut s.f), before, "names its surface: {names_surface}");
    }
}

#[test]
fn an_apps_own_request_does_not_end_another_windows_fullscreen() {
    for names_surface in [true, false] {
        let mut s = far_away(RULE);
        s.f.state()
            .enter_fullscreen(&s.other, Some(s.output.clone()));
        s.f.double_roundtrip(s.other_app);
        adopt_last_configure(&mut s.f, s.other_app, &s.other_surface);
        tick_until_settled(&mut s.f);
        let before = desk(&mut s.f);
        let requester = names_surface.then(|| s.surface.clone());

        ask_for_the_focus(&mut s.f, s.app, &s.surface, requester.as_ref(), 1);

        assert_eq!(
            s.f.state().fullscreen_window_on(&s.output),
            Some(s.other.clone()),
            "names its surface: {names_surface}"
        );
        assert_eq!(desk(&mut s.f), before, "names its surface: {names_surface}");
    }
}

#[test]
fn a_focused_window_panned_off_the_screen_cannot_call_the_view_back() {
    for names_surface in [true, false] {
        let mut s = far_away(RULE);
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        s.f.state().raise_and_focus(&s.window, serial);
        park_view(&mut s.f, Point::from((-5000.0, -5000.0)), 1.0);
        let before = desk(&mut s.f);
        assert_eq!(before.keyboard, Some(server_surface(&s.window)));
        let requester = names_surface.then(|| s.surface.clone());

        ask_for_the_focus(&mut s.f, s.app, &s.surface, requester.as_ref(), 1);

        assert_eq!(desk(&mut s.f), before, "names its surface: {names_surface}");
    }
}

#[test]
fn a_sibling_window_cannot_ask_for_the_focus_on_the_ruled_windows_behalf() {
    for names_surface in [true, false] {
        let mut s = far_away(RULE);
        let sibling = map_window(&mut s.f, s.app, "sibling", (400, 300));
        park_view(&mut s.f, Point::from((0.0, 0.0)), 1.0);
        s.f.age_arrivals();
        let before = desk(&mut s.f);
        let sibling_window = window_by_app_id(&mut s.f, "sibling").unwrap();
        assert_eq!(before.keyboard, Some(server_surface(&sibling_window)));
        let requester = names_surface.then_some(&sibling);

        ask_for_the_focus(&mut s.f, s.app, &s.surface, requester, 1);

        assert_eq!(desk(&mut s.f), before, "names its surface: {names_surface}");
    }
}

#[test]
fn a_refused_request_ends_the_pending_launch_cursor() {
    for names_surface in [true, false] {
        let mut s = far_away(RULE);
        let requester = names_surface.then(|| s.surface.clone());
        s.f.client(s.app)
            .request_activation_token_with_serial(requester.as_ref(), 1);
        s.f.roundtrip(s.app);
        let cursor = &s.f.state().cursor;
        assert!(
            cursor.exec_cursor_deadline.is_some() && cursor.exec_cursor_show_at.is_some(),
            "precondition: the token started the launch cursor"
        );

        s.f.client(s.app).activate(&s.surface);
        s.f.double_roundtrip(s.app);

        let cursor = &s.f.state().cursor;
        assert_eq!(
            (cursor.exec_cursor_deadline, cursor.exec_cursor_show_at),
            (None, None),
            "names its surface: {names_surface}"
        );
        assert_eq!(s.f.state().focused_window(), Some(s.other.clone()));
    }
}

#[test]
fn a_refused_request_takes_the_wait_cursor_off_the_screen() {
    for names_surface in [true, false] {
        let mut s = far_away(RULE);
        let requester = names_surface.then(|| s.surface.clone());
        s.f.client(s.app)
            .request_activation_token_with_serial(requester.as_ref(), 1);
        s.f.roundtrip(s.app);
        s.f.state().cursor.exec_cursor_show_at = None;
        s.f.state().cursor.cursor_status = CursorImageStatus::Named(CursorIcon::Wait);

        s.f.client(s.app).activate(&s.surface);
        s.f.double_roundtrip(s.app);

        assert_eq!(
            s.f.state().cursor.cursor_status,
            CursorImageStatus::default_named(),
            "names its surface: {names_surface}"
        );
        assert_eq!(s.f.state().focused_window(), Some(s.other.clone()));
    }
}

#[test]
fn a_refused_token_is_spent() {
    for names_surface in [true, false] {
        let mut s = far_away(RULE);
        let requester = names_surface.then(|| s.surface.clone());

        ask_for_the_focus(&mut s.f, s.app, &s.surface, requester.as_ref(), 1);

        let token = s.f.client(s.app).state.activation_token.clone().unwrap();
        let token = XdgActivationToken::from(token);
        assert!(
            s.f.state()
                .xdg_activation_state
                .data_for_token(&token)
                .is_none(),
            "names its surface: {names_surface}"
        );
        assert_eq!(s.f.state().focused_window(), Some(s.other.clone()));
    }
}

#[test]
fn another_clients_token_still_brings_the_focus() {
    let mut s = far_away(RULE);
    let daemon = s.f.add_client();
    s.f.client(daemon)
        .request_activation_token_with_serial(None, 1);
    s.f.roundtrip(daemon);
    let token = s.f.client(daemon).state.activation_token.clone();
    s.f.client(s.app).state.activation_token = token;

    s.f.client(s.app).activate(&s.surface);
    s.f.double_roundtrip(s.app);

    assert_followed(&mut s);
}

#[test]
fn a_window_list_still_brings_the_focus() {
    let mut s = far_away(RULE);

    ForeignToplevelHandler::activate(s.f.state(), server_surface(&s.window));

    assert_followed(&mut s);
}

#[test]
fn msg_focus_still_brings_the_focus() {
    let mut s = far_away(RULE);
    let element = StageWindow::Client(s.window.clone());
    let id = s.f.state().stage.id_of(&element).unwrap().0;

    dispatch(Request::Focus(Some(WindowSelector::Id(id))), s.f.state()).unwrap();

    assert_followed(&mut s);
}

#[test]
fn an_apps_own_request_is_followed_unless_a_rule_says_false() {
    let allowed = r#"
[[window_rules]]
app_id = "ruled"
focus_on_request = true
"#;
    for toml in ["", allowed] {
        for names_surface in [true, false] {
            let mut s = far_away(toml);
            let requester = names_surface.then(|| s.surface.clone());

            ask_for_the_focus(&mut s.f, s.app, &s.surface, requester.as_ref(), 1);

            assert_followed(&mut s);
        }
    }
}

#[test]
fn a_relaunch_token_still_brings_the_open_window_into_its_stand_ins_place() {
    let tmp = TempDir::new();
    let mut s = far_away(RULE);
    inject_cache(&mut s.f, &tmp, &["ruled"]);
    let sid =
        s.f.state()
            .insert_suspended_for_test(1, (500, 500), (600, 400).into(), "ruled", "ruled");
    s.f.state().relaunch_suspended(sid);
    s.f.state().expire_relaunch_fallback_for_test(sid);
    let token = s.f.state().pending_relaunch_token_for_test(sid).unwrap();

    present_token(&mut s.f, s.app, &s.surface, token);

    assert_eq!(
        s.f.state().stage.position_of_i32(&s.window),
        Some(Point::from((500, 500)))
    );
}
