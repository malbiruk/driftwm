//! A click-through window is drawn as always, but no pointer, finger, pen or
//! drag lands on any part of it: what is behind it takes them. It keeps the
//! keyboard, and the key that turned it on turns it off with the pointer over
//! it.
//!
//! "overlay" is 400x300 at (500, 400), over "behind", 900x700 at (300, 200),
//! with the view on the canvas origin, so canvas and screen points agree. The
//! overlay wears a title bar and a 4 px border.

use driftwm::config::{Action, BTN_LEFT, BTN_MIDDLE, Direction};
use smithay::desktop::Window;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;
use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor, Gravity};

use super::client::{
    ClientId, ConstraintEvent, DataDeviceEvent, KeyboardEvent, PopupProps, TabletToolEvent,
    TouchEvent,
};
use super::input_backend::{
    FakeDevice, KEY_A, KEY_C, KEY_LEFTALT, KEY_LEFTMETA, click, combo, key_press, key_release,
    pen_proximity_in, pen_tip_down, pen_to, pointer_relative_motion, pointer_to, press, release,
    tablet_added, touch_down, touch_down_screen_at, touch_up, touch_up_at, trackpad_scroll,
    trackpad_swipe, wheel_notch_down,
};
use super::popups::grow_popup;
use super::real::TempDir;
use super::relaunch::{client_close, inject_cache, present_token};
use super::{
    Fixture, PositionOfI32, adopt_last_configure, canvas_loc, config, keyboard_focus,
    map_popup_with, map_top_layer, map_window, park_view, pointer_focus, resizing_edge,
    server_surface, settle, tick_until_settled, window_by_app_id,
};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Reply, Request, Response, WindowSelector};
use crate::state::StageWindow;

const BASE: &str = r#"
[keybindings]
"mod+c" = "toggle-click-through"

[bindings]
disable_defaults = ["touch"]
"#;

const OVERLAY_AT: (i32, i32) = (500, 400);
const BEHIND_AT: (i32, i32) = (300, 200);

const CONTENT: (f64, f64) = (700.0, 550.0);
const TITLE_BAR: (f64, f64) = (600.0, 388.0);
const CLOSE_BUTTON: (f64, f64) = (888.0, 388.0);
const BORDER: (f64, f64) = (498.0, 550.0);
const RESIZE_BAND: (f64, f64) = (494.0, 550.0);
const MENU: (f64, f64) = (1000.0, 740.0);
const PARTS: [(&str, (f64, f64)); 6] = [
    ("content", CONTENT),
    ("title bar", TITLE_BAR),
    ("close button", CLOSE_BUTTON),
    ("border", BORDER),
    ("resize band", RESIZE_BAND),
    ("open menu", MENU),
];
/// On "behind", away from every part of the overlay.
const BESIDE: (f64, f64) = (350.0, 850.0);

fn pt(at: (f64, f64)) -> Point<f64, Logical> {
    Point::from(at)
}

struct Side {
    id: ClientId,
    surface: ClientSurface,
    window: Window,
}

fn map_at(f: &mut Fixture, app_id: &str, size: (u16, u16), at: (i32, i32)) -> Side {
    let id = f.add_client();
    let surface = map_window(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state().map_window(
        StageWindow::Client(window.clone()),
        canvas_loc(at.into()),
        false,
    );
    f.state().touch_young_window(&window);
    Side {
        id,
        surface,
        window,
    }
}

struct Scene {
    f: Fixture,
    behind: Side,
    overlay: Side,
}

/// Both windows with the overlay focused, not click-through yet. `extra` is
/// config, `rule` more keys in the overlay's rule.
fn scene(extra: &str, rule: &str, pinned: bool) -> Scene {
    let mut f = Fixture::with_config(config(&format!(
        "{extra}\n{BASE}\n[[window_rules]]\napp_id = \"overlay\"\ndecoration = \"server\"\n\
         border_width = 4\n{rule}\n"
    )));
    f.add_output(1, (1920, 1080));
    let behind = map_at(&mut f, "behind", (900, 700), BEHIND_AT);
    let overlay = map_at(&mut f, "overlay", (400, 300), OVERLAY_AT);
    let mut s = Scene { f, behind, overlay };
    park_view(&mut s.f, pt((0.0, 0.0)), 1.0);
    s.focus_overlay();
    if pinned {
        s.f.state().execute_action(&Action::TogglePinToScreen);
    }
    tick_until_settled(&mut s.f);
    s.f.dispatch();
    s
}

/// [`scene`] with the overlay turned on by its key.
fn click_through(pinned: bool) -> Scene {
    click_through_with("", "", pinned)
}

fn click_through_with(extra: &str, rule: &str, pinned: bool) -> Scene {
    let mut s = scene(extra, rule, pinned);
    s.toggle();
    s
}

impl Scene {
    fn focus_overlay(&mut self) {
        let window = self.overlay.window.clone();
        self.f
            .state()
            .raise_and_focus(&window, SERIAL_COUNTER.next_serial());
    }

    /// The overlay on top again, after a click raised the window behind.
    fn raise_overlay(&mut self) {
        let (behind, overlay) = (self.behind.window.clone(), self.overlay.window.clone());
        let serial = SERIAL_COUNTER.next_serial();
        self.f.state().raise_and_focus(&overlay, serial);
        let focus = crate::state::FocusTarget(server_surface(&behind));
        self.f.state().set_window_focus(Some(focus), serial);
    }

    fn toggle(&mut self) {
        combo(&mut self.f, &[KEY_LEFTMETA, KEY_C]);
        self.sync();
    }

    fn sync(&mut self) {
        self.f.double_roundtrip(self.behind.id);
        self.f.double_roundtrip(self.overlay.id);
    }

    fn point_at(&mut self, at: (f64, f64)) {
        pointer_to(&mut self.f, &FakeDevice::mouse(), pt(at));
        self.sync();
    }

    fn click_at(&mut self, at: (f64, f64)) {
        click(&mut self.f, &FakeDevice::mouse(), pt(at), BTN_LEFT);
        self.sync();
    }

    /// The app id of the window the pointer is in at `at`.
    fn pointer_lands_on(&mut self, at: (f64, f64)) -> Option<&'static str> {
        self.point_at(at);
        let focus = pointer_focus(&mut self.f);
        self.named(focus)
    }

    fn typing_in(&mut self) -> Option<&'static str> {
        let focus = keyboard_focus(&mut self.f);
        self.named(focus)
    }

    fn named(
        &mut self,
        surface: Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>,
    ) -> Option<&'static str> {
        let window = self.f.state().window_for_surface_root(&surface?)?;
        if window == self.behind.window {
            Some("behind")
        } else if window == self.overlay.window {
            Some("overlay")
        } else {
            Some("another")
        }
    }

    fn clicks(&mut self) -> (usize, usize) {
        self.sync();
        let count = |f: &mut Fixture, id| f.client(id).state.pointer_buttons.len() / 2;
        (
            count(&mut self.f, self.behind.id),
            count(&mut self.f, self.overlay.id),
        )
    }

    fn at(&mut self, window: &Window) -> Point<i32, Logical> {
        self.f.state().stage.position_of_i32(window).unwrap()
    }

    fn fullscreen(&mut self, app: fn(&Scene) -> &Side) {
        let (id, surface) = (app(self).id, app(self).surface.clone());
        self.f.state().execute_action(&Action::ToggleFullscreen);
        self.f.double_roundtrip(id);
        adopt_last_configure(&mut self.f, id, &surface);
    }
}

#[test]
fn a_click_on_any_part_of_it_reaches_the_window_behind() {
    const WIDGET: &str = "[[window_rules]]\napp_id = \"behind\"\nwidget = true";
    for (extra, pinned) in [("", false), ("", true), (WIDGET, false), (WIDGET, true)] {
        for (part, at) in PARTS {
            let mut s = scene(extra, "", pinned);
            let menu = map_popup_with(
                &mut s.f,
                s.overlay.id,
                &s.overlay.surface.clone(),
                PopupProps {
                    anchor_rect: (390, 280, 1, 1),
                    anchor: Anchor::BottomRight,
                    gravity: Gravity::BottomRight,
                    ..Default::default()
                },
            );
            let overlay = s.overlay.id;
            grow_popup(&mut s.f, overlay, &menu, (200, 100));
            let case = format!(
                "{part}, pinned: {pinned}, over a widget: {}",
                !extra.is_empty()
            );
            assert_ne!(
                s.pointer_lands_on(at),
                Some("behind"),
                "precondition: {case}"
            );

            s.toggle();
            s.click_at(at);

            assert_eq!(s.clicks(), (1, 0), "clicks for (behind, overlay): {case}");
            assert_eq!(s.typing_in(), Some("behind"), "{case}");
        }
    }
}

#[test]
fn the_pointer_a_scroll_and_a_finger_reach_the_window_behind() {
    for pinned in [false, true] {
        let mut s = click_through(pinned);

        assert_eq!(s.pointer_lands_on(CONTENT), Some("behind"));
        wheel_notch_down(&mut s.f, &FakeDevice::mouse());
        s.sync();
        assert_eq!(
            s.f.client(s.behind.id).state.pointer_axes.len(),
            1,
            "pinned: {pinned}"
        );

        touch_down(&mut s.f, pt(CONTENT), 0);
        touch_up(&mut s.f, 0);
        s.sync();
        assert!(
            s.f.client(s.behind.id)
                .state
                .touch_events
                .contains(&TouchEvent::Down),
            "pinned: {pinned}"
        );
        let overlay = &s.f.client(s.overlay.id).state;
        assert!(overlay.pointer_axes.is_empty() && overlay.touch_events.is_empty());
    }
}

#[test]
fn a_pen_reaches_the_window_behind() {
    for pinned in [false, true] {
        let mut s = scene("", "", pinned);
        for id in [s.behind.id, s.overlay.id] {
            s.f.client(id).get_tablet_seat();
        }
        s.toggle();

        let pen = FakeDevice::tablet();
        tablet_added(&mut s.f, &pen);
        pen_proximity_in(&mut s.f, &pen, pt(CONTENT));
        pen_to(&mut s.f, &pen, pt(CONTENT));
        pen_tip_down(&mut s.f, &pen);
        s.sync();
        let pen_down = |f: &mut Fixture, id| {
            let events = &f.client(id).state.tablet_tool_events;
            events.contains(&TabletToolEvent::Down)
        };
        assert!(pen_down(&mut s.f, s.behind.id), "pinned: {pinned}");
        assert!(!pen_down(&mut s.f, s.overlay.id), "pinned: {pinned}");
    }
}

#[test]
fn a_drop_reaches_the_window_behind() {
    for pinned in [false, true] {
        let mut s = scene("", "", pinned);
        for id in [s.behind.id, s.overlay.id] {
            s.f.client(id).get_data_device();
        }
        s.toggle();

        let mouse = FakeDevice::mouse();
        s.point_at(BESIDE);
        press(&mut s.f, &mouse, BTN_LEFT);
        // The press raised the window behind.
        s.raise_overlay();
        s.sync();
        let (id, origin) = (s.behind.id, s.behind.surface.clone());
        let serial = s.f.client(id).state.pointer_button_serial.unwrap();
        s.f.client(id).start_drag(&origin, serial);
        s.f.roundtrip(id);
        s.point_at(CONTENT);
        release(&mut s.f, &mouse, BTN_LEFT);
        s.sync();
        assert!(
            s.f.client(id)
                .state
                .data_device_events
                .contains(&DataDeviceEvent::Drop),
            "pinned: {pinned}"
        );
        let overlay = s.overlay.id;
        assert_eq!(s.f.client(overlay).state.data_device_events, []);
    }
}

/// A trackpad scroll over the empty canvas pans, and one over a window
/// scrolls the window.
#[test]
fn over_the_empty_canvas_it_counts_as_canvas() {
    for pinned in [false, true] {
        let mut s = scene("", "", pinned);
        let behind = s.behind.window.clone();
        s.f.state().map_window(
            StageWindow::Client(behind.clone()),
            canvas_loc((3000, 200).into()),
            false,
        );
        s.toggle();
        let serial = SERIAL_COUNTER.next_serial();
        s.f.state().raise_and_focus(&behind, serial);

        for (slot, x) in [600.0, 700.0, 800.0].into_iter().enumerate() {
            touch_down_screen_at(&mut s.f, pt((x, 550.0)), slot as u32, 1000);
        }
        for slot in 0..3 {
            touch_up_at(&mut s.f, slot, 1050);
        }
        assert_eq!(
            s.typing_in(),
            Some("behind"),
            "a tap with 3 fingers focuses what it lands on, pinned: {pinned}"
        );

        s.point_at(CONTENT);
        let camera = s.f.state().camera();
        trackpad_scroll(&mut s.f, &FakeDevice::touchpad());
        assert_ne!(s.f.state().camera(), camera, "pinned: {pinned}");
    }
}

/// The band of the window beside it, where the overlay is nearer, and where it
/// is drawn over the band.
#[test]
fn the_resize_band_of_a_window_beside_it_stays_whole() {
    let resized_at = |x: f64, toggled: bool| {
        let mut s = scene("", "", false);
        let neighbour = map_at(&mut s.f, "neighbour", (200, 300), (1300, 400));
        let overlay = s.overlay.window.clone();
        // Its border begins 7 px beside the neighbour, whose band is 8 px.
        s.f.state().map_window(
            StageWindow::Client(overlay),
            canvas_loc((1511, 400).into()),
            false,
        );
        s.focus_overlay();
        if toggled {
            s.toggle();
        }
        s.point_at((x, 550.0));
        press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
        let edge = resizing_edge(&neighbour.window);
        release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
        edge.is_some()
    };

    for x in [1506.0, 1507.5] {
        assert!(
            !resized_at(x, false),
            "precondition: x {x} is the overlay's"
        );
        assert!(resized_at(x, true), "x {x}");
    }
}

#[test]
fn turned_on_it_keeps_the_keyboard_until_a_click_raises_the_window_behind() {
    let mut s = scene("", "", false);
    s.point_at(CONTENT);
    s.toggle();

    assert_eq!(s.typing_in(), Some("overlay"));
    s.f.client(s.overlay.id).drain_keyboard_events();
    key_press(&mut s.f, KEY_A);
    key_release(&mut s.f, KEY_A);
    s.sync();
    assert!(
        s.f.client(s.overlay.id)
            .keyboard_events()
            .contains(&KeyboardEvent::Key {
                key: KEY_A,
                state: 1
            }),
        "typing goes on"
    );

    s.click_at(CONTENT);
    assert_eq!(s.typing_in(), Some("behind"));
    let top = s.f.state().stage.windows().last().cloned();
    assert!(top.is_some_and(|w| w == s.behind.window), "raised");
}

#[test]
fn the_key_turns_it_off_under_the_pointer_and_on_again_whatever_has_the_focus() {
    let mut s = click_through(true);
    s.click_at(CONTENT);
    assert_eq!(s.typing_in(), Some("behind"), "precondition");

    s.toggle();
    assert_eq!(s.pointer_lands_on(CONTENT), Some("overlay"), "off");
    assert_eq!(
        s.pointer_lands_on(BESIDE),
        Some("behind"),
        "the focused window is as it was"
    );
    assert_eq!(s.typing_in(), Some("overlay"));

    s.point_at(CONTENT);
    s.toggle();
    assert_eq!(s.pointer_lands_on(CONTENT), Some("behind"), "on again");
}

/// With focus by hover, a view still moving under the resting pointer brings
/// another window under it.
#[test]
fn the_window_turned_off_keeps_the_keyboard_while_the_view_moves() {
    let mut s = click_through_with("focus_follows_mouse = true", "", false);
    s.point_at((890.0, 550.0));
    assert_eq!(s.typing_in(), Some("behind"), "precondition");

    s.f.state()
        .execute_action(&Action::PanViewport(Direction::Right));
    s.toggle();
    settle(&mut s.f);
    s.sync();

    let focus = pointer_focus(&mut s.f);
    assert_eq!(s.named(focus), Some("behind"), "precondition: it moved");
    assert_eq!(s.typing_in(), Some("overlay"));
}

#[test]
fn away_from_the_pointer_the_key_turns_the_focused_one_off() {
    let mut s = click_through(false);
    s.point_at((1500.0, 900.0));

    s.toggle();

    assert_eq!(s.pointer_lands_on(CONTENT), Some("overlay"));
}

/// Whatever covers the overlay at the pointer, the key is for the focused
/// window, and the overlay stays as it is.
#[test]
fn a_covered_one_is_not_switched_unseen() {
    // The window behind, raised by a click.
    let mut s = click_through(false);
    s.click_at(CONTENT);
    s.toggle();
    assert_eq!(s.pointer_lands_on(BESIDE), None, "the focused one switched");
    assert_eq!(s.pointer_lands_on(CONTENT), None, "the overlay did not");

    // A stand-in.
    let mut s = click_through(false);
    s.click_at(BESIDE);
    s.raise_overlay();
    let sid =
        s.f.state()
            .insert_suspended_for_test(1, OVERLAY_AT, Size::from((400, 300)), "s", "S");
    s.point_at(CONTENT);
    s.toggle();
    s.f.state().dismiss_suspended(sid);
    assert_eq!(s.pointer_lands_on(CONTENT), None, "under a stand-in");

    // A panel.
    let mut s = click_through(true);
    s.click_at(BESIDE);
    let shell = s.f.add_client();
    map_top_layer(&mut s.f, shell, "panel", (1920, 1080), None);
    s.point_at(CONTENT);
    s.toggle();
    s.f.kill_client(shell);
    assert_eq!(s.pointer_lands_on(CONTENT), None, "under a panel");

    // A panel on the canvas, which is drawn over widgets.
    const WIDGETS: &str = "[[window_rules]]\napp_id = \"*\"\nwidget = true\n\
                           [[layer_rules]]\nnamespace = \"panel\"\nposition = [700, -550]";
    let mut s = click_through_with(WIDGETS, "", false);
    s.click_at(BESIDE);
    let shell = s.f.add_client();
    map_top_layer(&mut s.f, shell, "panel", (400, 300), None);
    s.point_at(CONTENT);
    s.toggle();
    s.f.kill_client(shell);
    assert_eq!(
        s.pointer_lands_on(CONTENT),
        None,
        "under a panel on the canvas"
    );
}

/// A finger hides the pointer and leaves it where it was.
#[test]
fn after_a_touch_the_key_is_for_the_focused_window() {
    let mut s = click_through(false);
    s.point_at(CONTENT);
    touch_down(&mut s.f, pt(BESIDE), 0);
    touch_up(&mut s.f, 0);
    s.sync();
    s.raise_overlay();
    assert_eq!(s.typing_in(), Some("behind"), "precondition");

    s.toggle();

    assert_eq!(s.pointer_lands_on(BESIDE), None, "the focused one switched");
    assert_eq!(s.pointer_lands_on(CONTENT), None, "the overlay did not");
}

#[test]
fn a_pin_under_a_fullscreen_window_is_not_switched_unseen() {
    let mut s = click_through(true);
    s.click_at(BESIDE);
    s.fullscreen(|s| &s.behind);
    s.point_at(CONTENT);

    s.toggle();
    assert!(s.f.state().is_fullscreen(), "fullscreen stays");
    assert_eq!(s.typing_in(), Some("behind"));

    s.fullscreen(|s| &s.behind);
    assert!(!s.f.state().is_fullscreen());
    assert_eq!(s.pointer_lands_on(CONTENT), Some("behind"));
}

#[test]
fn in_the_overview_a_canvas_window_is_picked_and_closed_as_always() {
    let overview = "[zoom]\ninteract_min = 0.5";
    let zoomed_out = |pinned: bool| {
        let mut s = click_through_with(overview, "", pinned);
        s.click_at(BESIDE);
        s.raise_overlay();
        park_view(&mut s.f, pt((0.0, 0.0)), 0.3);
        s
    };

    let mut s = zoomed_out(false);
    s.click_at(CONTENT);
    assert_eq!(s.typing_in(), Some("overlay"));

    let mut s = zoomed_out(false);
    click(&mut s.f, &FakeDevice::mouse(), pt(CONTENT), BTN_MIDDLE);
    s.sync();
    let (id, surface) = (s.overlay.id, s.overlay.surface.clone());
    assert!(s.f.client(id).window(&surface).close_requested);

    // A finger is no pick: it goes to an app here too.
    let mut s = zoomed_out(false);
    touch_down(&mut s.f, pt(CONTENT), 0);
    touch_up(&mut s.f, 0);
    s.sync();
    assert_eq!(s.typing_in(), Some("behind"));
    assert_eq!(s.f.client(s.overlay.id).state.touch_events, []);

    // The pin is at its place on the screen, over the window behind.
    let mut s = zoomed_out(true);
    park_view(&mut s.f, pt((-100.0, -500.0)), 0.3);
    let on_pin = pt((-100.0, -500.0)) + pt(CONTENT).upscale(1.0 / 0.3);
    let behind = s.behind.window.clone();
    s.f.state().map_window(
        StageWindow::Client(behind),
        canvas_loc((on_pin - pt((450.0, 350.0))).to_i32_round()),
        false,
    );
    click(&mut s.f, &FakeDevice::mouse(), on_pin, BTN_LEFT);
    s.sync();
    settle(&mut s.f);
    assert_eq!(s.typing_in(), Some("behind"));
    assert_eq!(s.f.state().zoom(), 1.0, "the window behind was picked");
}

#[test]
fn fullscreen_it_takes_clicks_and_lets_them_through_again_after() {
    for pinned in [false, true] {
        let mut s = click_through(pinned);
        s.fullscreen(|s| &s.overlay);
        s.click_at(CONTENT);
        assert_eq!(s.clicks(), (0, 1), "(behind, overlay), pinned: {pinned}");

        s.toggle();
        assert!(s.f.state().is_fullscreen(), "the key leaves it fullscreen");

        // Its client hasn't answered the exit yet.
        s.f.state().execute_action(&Action::ToggleFullscreen);
        s.f.dispatch();
        s.point_at(CONTENT);
        assert_eq!(
            s.pointer_lands_on(CONTENT),
            Some("behind"),
            "pinned: {pinned}"
        );
    }
}

/// The exit from fullscreen under a pointer at rest: the frames until the
/// client answers belong to the window behind too.
#[test]
fn a_click_right_after_its_fullscreen_goes_to_the_window_behind() {
    let mut s = click_through(false);
    s.fullscreen(|s| &s.overlay);
    s.point_at(CONTENT);

    s.f.state().execute_action(&Action::ToggleFullscreen);
    s.f.dispatch();
    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
    release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(s.clicks(), (1, 0), "(behind, overlay)");
}

#[test]
fn turned_on_under_a_held_button_it_keeps_the_button_until_the_release() {
    let mut s = scene("", "", false);
    s.point_at(CONTENT);
    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    s.toggle();
    s.point_at((710.0, 560.0));
    release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);

    assert_eq!(s.clicks(), (0, 1), "(behind, overlay)");
    assert_eq!(s.pointer_lands_on(CONTENT), Some("behind"));
}

#[test]
fn turned_on_it_lets_go_of_a_locked_and_of_a_confined_pointer() {
    let mut s = scene("", "", false);
    s.point_at(CONTENT);
    let (id, surface) = (s.overlay.id, s.overlay.surface.clone());
    s.f.client(id).lock_pointer(&surface);
    s.f.double_roundtrip(id);
    s.toggle();
    assert_eq!(
        s.f.client(id).state.constraint_events,
        [ConstraintEvent::Locked, ConstraintEvent::Unlocked]
    );
    let focus = pointer_focus(&mut s.f);
    assert_eq!(s.named(focus), Some("behind"), "with no motion");

    let mut s = scene("", "confine_pointer = true", false);
    let leaves = |s: &mut Scene| {
        s.point_at(CONTENT);
        pointer_relative_motion(&mut s.f, &FakeDevice::mouse(), pt((600.0, 0.0)));
        s.f.state().seat.get_pointer().unwrap().current_location() == pt((1300.0, 550.0))
    };
    assert!(!leaves(&mut s), "precondition: the rule holds the pointer");
    s.point_at((1500.0, 900.0));
    s.toggle();
    assert!(leaves(&mut s));
}

#[test]
fn focus_by_hover_and_focus_center_take_the_window_behind() {
    for pinned in [false, true] {
        for at in [CONTENT, TITLE_BAR] {
            let mut s = click_through_with("focus_follows_mouse = true", "", pinned);
            s.point_at((1500.0, 900.0));
            s.focus_overlay();
            s.point_at(at);
            assert_eq!(s.typing_in(), Some("behind"), "hover, pinned: {pinned}");

            let mut s = click_through(pinned);
            s.point_at(at);
            s.f.state().execute_action(&Action::FocusCenter);
            assert_eq!(
                s.typing_in(),
                Some("behind"),
                "focus-center, pinned: {pinned}"
            );
        }
    }
}

#[test]
fn a_window_drag_and_a_swipe_move_the_window_behind() {
    const SWIPE: &str = "[gestures.on-window]\n\"3-finger-swipe\" = \"move-window\"";
    for pinned in [false, true] {
        for by_swipe in [false, true] {
            let mut s = click_through_with(SWIPE, "", pinned);
            let (behind, overlay) = (s.behind.window.clone(), s.overlay.window.clone());
            let before = (s.at(&behind), s.at(&overlay));
            s.point_at(CONTENT);

            if by_swipe {
                trackpad_swipe(&mut s.f, 3, pt((60.0, 0.0)), 3);
            } else {
                key_press(&mut s.f, KEY_LEFTALT);
                press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
                s.point_at((760.0, 550.0));
                release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
                key_release(&mut s.f, KEY_LEFTALT);
            }

            let case = format!("pinned: {pinned}, by swipe: {by_swipe}");
            assert_ne!(s.at(&behind), before.0, "{case}");
            assert_eq!(s.at(&overlay), before.1, "{case}");
        }
    }
}

#[test]
fn pass_mouse_counts_for_the_window_behind() {
    const PASS: &str = "[[window_rules]]\napp_id = \"behind\"\npass_mouse = [\"alt+left\"]";
    for pinned in [false, true] {
        let mut s = click_through_with(PASS, "", pinned);
        let behind = s.behind.window.clone();
        let before = s.at(&behind);
        s.point_at(CONTENT);

        key_press(&mut s.f, KEY_LEFTALT);
        press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
        s.point_at((760.0, 550.0));
        release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
        key_release(&mut s.f, KEY_LEFTALT);

        assert_eq!(s.clicks(), (1, 0), "(behind, overlay), pinned: {pinned}");
        assert_eq!(s.at(&behind), before, "no binding moved it");
    }
}

#[test]
fn suspended_and_started_again_it_takes_clicks() {
    let tmp = TempDir::new();
    let mut s = scene("", "", false);
    inject_cache(&mut s.f, &tmp, &["overlay"]);
    s.toggle();
    s.f.state().execute_action(&Action::SuspendWindow);
    let (id, surface) = (s.overlay.id, s.overlay.surface.clone());
    client_close(&mut s.f, id, &surface);
    let sid =
        s.f.state()
            .stage
            .windows()
            .find_map(|w| w.suspended().map(|s| s.id))
            .expect("the window left a stand-in");

    s.f.state().relaunch_suspended(sid);
    let token = s.f.state().pending_relaunch_token_for_test(sid).unwrap();
    let surface = map_window(&mut s.f, id, "overlay", (400, 300));
    present_token(&mut s.f, id, &surface, token);
    s.f.double_roundtrip(id);
    s.overlay.window = window_by_app_id(&mut s.f, "overlay").unwrap();
    s.overlay.surface = surface;
    park_view(&mut s.f, pt((0.0, 0.0)), 1.0);

    let overlay = s.overlay.window.clone();
    let at = s.at(&overlay).to_f64() + pt((200.0, 150.0));
    assert_eq!(s.pointer_lands_on((at.x, at.y)), Some("overlay"));
}

fn msg(f: &mut Fixture, window: Option<WindowSelector>, value: Option<bool>) -> Reply {
    dispatch(Request::ClickThrough { window, value }, f.state())
}

fn id_of(f: &mut Fixture, element: &StageWindow) -> Option<WindowSelector> {
    let id = f.state().stage.id_of(element).unwrap().0;
    Some(WindowSelector::Id(id))
}

#[test]
fn msg_turns_it_on_and_off_and_reads_it() {
    const BOTH_WIDGETS: &str = "[[window_rules]]\napp_id = \"*\"\nwidget = true";
    for (extra, pinned) in [("", false), ("", true), (BOTH_WIDGETS, false)] {
        let mut s = scene(extra, "", pinned);
        // The verb is about the window it names, not the focused one.
        s.raise_overlay();
        let overlay = id_of(&mut s.f, &StageWindow::Client(s.overlay.window.clone()));

        assert_eq!(s.pointer_lands_on(CONTENT), Some("overlay"), "{extra}");
        for on in [true, true, false, false] {
            let reply = msg(&mut s.f, overlay.clone(), Some(on));
            assert_eq!(reply, Ok(Response::ClickThrough(on)));
            let read = msg(&mut s.f, overlay.clone(), None);
            assert_eq!(read, Ok(Response::ClickThrough(on)));
            let lands_on = if on { "behind" } else { "overlay" };
            assert_eq!(s.pointer_lands_on(CONTENT), Some(lands_on), "{extra}");
        }
        assert_eq!(s.typing_in(), Some("behind"), "the focus stays: {extra}");
        assert_eq!(
            msg(&mut s.f, None, None),
            Ok(Response::ClickThrough(false)),
            "the focused window"
        );
    }
}

#[test]
fn msg_turns_a_fullscreen_window_off_but_not_on() {
    let mut s = scene("", "", false);
    s.fullscreen(|s| &s.overlay);
    assert_eq!(
        msg(&mut s.f, None, Some(true)),
        Err("fullscreen windows can't be click-through".to_string())
    );
    assert_eq!(msg(&mut s.f, None, None), Ok(Response::ClickThrough(false)));

    let mut s = click_through(false);
    s.fullscreen(|s| &s.overlay);
    let off = Ok(Response::ClickThrough(false));
    assert_eq!(msg(&mut s.f, None, Some(false)), off);
    s.f.state().execute_action(&Action::ToggleFullscreen);
    s.f.dispatch();
    s.point_at(CONTENT);
    assert_eq!(s.pointer_lands_on(CONTENT), Some("overlay"));
}

#[test]
fn msg_refuses_a_stand_in_and_a_window_not_on_the_screen_yet() {
    let mut s = scene("", "", false);
    let size = Size::from((400, 300));
    let sid =
        s.f.state()
            .insert_suspended_for_test(1, (1400, 300), size, "s", "S");
    let stand_in = StageWindow::Suspended(s.f.state().find_suspended(sid).unwrap());
    let stand_in = id_of(&mut s.f, &stand_in);
    for value in [None, Some(true), Some(false)] {
        assert_eq!(
            msg(&mut s.f, stand_in.clone(), value),
            Err("stand-ins can't be click-through".to_string())
        );
    }

    let window = s.f.client(s.behind.id).create_window();
    window.set_app_id("early");
    window.commit();
    s.f.roundtrip(s.behind.id);
    let early = || Some(WindowSelector::AppId("early".into()));
    assert_eq!(
        msg(&mut s.f, early(), Some(true)),
        Err("this window is not on screen yet".to_string())
    );
    assert_eq!(
        msg(&mut s.f, early(), None),
        Ok(Response::ClickThrough(false))
    );
    s.f.state().dismiss_suspended(sid);
}
