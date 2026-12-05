//! A touch on a layer drawn above the windows — a bar, an on-screen keyboard —
//! belongs to the layer, though a window's server-side title bar or close
//! button lies under it, as a click there belongs to the layer on the pointer.
//! A layer whose input region leaves the point out lets it through to the
//! chrome beneath.

use std::time::Duration;

use smithay::desktop::Window;
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

use super::client::{ClientId, TouchEvent};
use super::input_backend::{touch_down_screen_at, touch_motion_screen_at, touch_up};
use super::{
    Fixture, give_ssd, keyboard_focus, map_top_layer, map_window, park_view, server_surface,
    window_by_app_id,
};
use crate::state::StageWindow;

/// Where the window with the chrome under test sits: its 25 px title bar spans
/// screen y 5..30, its close button x 1067..1092.
const UNDER_AT: Point<i32, Logical> = Point::new(700, 30);
const ON_TITLE_BAR: Point<f64, Logical> = Point::new(900.0, 18.0);
const ON_CLOSE_BUTTON: Point<f64, Logical> = Point::new(1080.0, 18.0);
const DRAG: Point<f64, Logical> = Point::new(100.0, 60.0);

/// A window `under` with SSD at [`UNDER_AT`], and a window `top` stacked above
/// it and focused, so a touch that reached `under`'s chrome would show as a
/// raise and a focus change. `shell` is the client a layer is mapped from.
struct Scene {
    f: Fixture,
    apps: ClientId,
    shell: ClientId,
    under: Window,
    under_surface: ClientSurface,
    top: Window,
}

fn scene() -> Scene {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let apps = f.add_client();
    let shell = f.add_client();
    let under_surface = map_window(&mut f, apps, "under", (400, 300));
    let under = window_by_app_id(&mut f, "under").unwrap();
    map_window(&mut f, apps, "top", (400, 300));
    let top = window_by_app_id(&mut f, "top").unwrap();
    f.state()
        .map_window(StageWindow::Client(under.clone()), UNDER_AT, false);
    f.state().map_window(
        StageWindow::Client(top.clone()),
        Point::from((100, 500)),
        false,
    );
    give_ssd(&mut f, &under);
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&top)),
        "setup: the window on top holds the focus"
    );
    Scene {
        f,
        apps,
        shell,
        under,
        under_surface,
        top,
    }
}

/// A 300×40 Top bar at screen (810,0)-(1110,40), over `under`'s title bar and
/// close button.
fn map_bar(f: &mut Fixture, shell: ClientId) -> ClientSurface {
    map_top_layer(f, shell, "bar", (300, 40), Some(Anchor::Top))
}

impl Scene {
    fn under_position(&mut self) -> Point<i32, Logical> {
        self.f.state().stage.position_of(&self.under).unwrap()
    }

    fn close_requested(&mut self) -> bool {
        self.f.roundtrip(self.apps);
        self.f
            .client(self.apps)
            .window(&self.under_surface)
            .close_requested
    }

    fn shell_touches(&mut self) -> Vec<TouchEvent> {
        self.f.roundtrip(self.shell);
        self.f.client(self.shell).state.touch_events.clone()
    }

    fn drag_from(&mut self, start: Point<f64, Logical>) {
        touch_down_screen_at(&mut self.f, start, 0, 2000);
        // Past the holdback, so a down forwarded to a client has reached it.
        std::thread::sleep(Duration::from_millis(80));
        self.f.pump(5);
        touch_motion_screen_at(&mut self.f, start + DRAG, 0, 2100);
        touch_up(&mut self.f, 0);
    }

    fn tap(&mut self, at: Point<f64, Logical>) {
        touch_down_screen_at(&mut self.f, at, 0, 1000);
        touch_up(&mut self.f, 0);
    }
}

#[test]
fn a_drag_on_a_bar_over_a_title_bar_reaches_the_bar_and_leaves_the_window() {
    let mut s = scene();
    map_bar(&mut s.f, s.shell);

    s.drag_from(ON_TITLE_BAR);

    assert!(
        s.shell_touches().contains(&TouchEvent::Down),
        "the bar must receive the touch"
    );
    assert_eq!(
        s.under_position(),
        UNDER_AT,
        "the window under the bar must not move"
    );
    let z = |s: &mut Scene, w: &Window| {
        s.f.state()
            .stage
            .windows()
            .position(|e| e == w)
            .expect("staged")
    };
    let (under, top) = (s.under.clone(), s.top.clone());
    assert!(
        z(&mut s, &under) < z(&mut s, &top),
        "the window under the bar must not be raised"
    );
    assert_eq!(
        keyboard_focus(&mut s.f),
        Some(server_surface(&top)),
        "the window under the bar must not take the focus"
    );
}

#[test]
fn a_tap_on_a_bar_over_a_close_button_reaches_the_bar_and_closes_nothing() {
    let mut s = scene();
    map_bar(&mut s.f, s.shell);

    s.tap(ON_CLOSE_BUTTON);

    assert!(
        !s.close_requested(),
        "a tap on the bar must not close the window under it"
    );
    let touches = s.shell_touches();
    assert!(
        touches.contains(&TouchEvent::Down) && touches.contains(&TouchEvent::Up),
        "the bar must receive the tap: {touches:?}"
    );
}

#[test]
fn a_bar_mapped_over_a_pressed_close_button_keeps_the_lift_from_closing() {
    let mut s = scene();
    touch_down_screen_at(&mut s.f, ON_CLOSE_BUTTON, 0, 1000);
    assert!(
        s.f.state().touch_state.pending_close.is_some(),
        "precondition: the finger armed a close"
    );

    map_bar(&mut s.f, s.shell);
    touch_up(&mut s.f, 0);

    assert!(
        !s.close_requested(),
        "a lift on the bar that mapped over the button must not close the window"
    );
}

/// Control: a layer that takes no input leaves the chrome under it reachable.
#[test]
fn a_bar_with_an_empty_input_region_lets_a_title_bar_drag_through() {
    let mut s = scene();
    let bar = map_bar(&mut s.f, s.shell);
    s.f.client(s.shell).set_input_region(&bar, &[]);
    s.f.client(s.shell).layer(&bar).commit();
    s.f.double_roundtrip(s.shell);

    s.drag_from(ON_TITLE_BAR);

    assert_eq!(
        s.under_position(),
        UNDER_AT + DRAG.to_i32_round(),
        "the title bar under a bar taking no input must still drag"
    );
    assert!(
        s.shell_touches().is_empty(),
        "a bar taking no input must not receive the touch"
    );
}

/// Control: with no layer over them, the same touches close and move the
/// window.
#[test]
fn without_a_bar_the_same_touches_close_and_move_the_window() {
    let mut s = scene();

    s.tap(ON_CLOSE_BUTTON);
    assert!(s.close_requested(), "the tap must close the window");

    s.drag_from(ON_TITLE_BAR);
    assert_eq!(
        s.under_position(),
        UNDER_AT + DRAG.to_i32_round(),
        "the drag must move the window"
    );
}
