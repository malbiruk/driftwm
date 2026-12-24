//! The window rule `confine_pointer`: a mouse or trackpad motion can't leave
//! the window that has the keyboard, and whatever takes the keyboard, the
//! window or the view away lets go of the pointer at the next motion.
//!
//! Two monitors side by side, 1920x1080 and 1280x1024, both with the view on
//! the canvas origin, so a point of the canvas can be on both. "game" is
//! 800x600 at (500, 200), and the pointer starts at (900, 500) in it.

use driftwm::config::{Action, BTN_LEFT, BTN_RIGHT, Direction};
use smithay::backend::input::AxisSource;
use smithay::desktop::Window;
use smithay::output::Output;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor, Gravity};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use super::client::{ClientId, LayerConfigureProps, PointerLog, PointerLogEvent, PopupProps};
use super::input_backend::{
    FakeDevice, KEY_A, KEY_LEFTALT, KEY_LEFTMETA, axis_at, key_press, key_release,
    pen_proximity_in, pen_to, pointer_relative_motion, pointer_to_screen, press, release,
    tablet_added,
};
use super::popups::{grow_popup, keyboard_enter_serial};
use super::session_lock::confirm_lock;
use super::{
    Fixture, TICK, ack_with_size, adopt_last_configure, canvas_loc, config, give_ssd,
    keyboard_focus, map_popup_with, map_top_layer, map_window, pointer_focus, server_surface,
    settle, tick_until_settled, window_by_app_id,
};
use crate::state::{StageWindow, output_state};

type Surface = wayland_client::protocol::wl_surface::WlSurface;

const GAME_AT: (i32, i32) = (500, 200);
const START: (f64, f64) = (900.0, 500.0);
const LEFT: &str = "HEADLESS-1";
const RIGHT: &str = "HEADLESS-2";
/// Farther than any window or monitor here is wide.
const FAR: f64 = 3000.0;
const HOVER: &str = "focus_follows_mouse = true\n";

struct Scene {
    f: Fixture,
    id: ClientId,
    surface: Surface,
    game: Window,
}

/// `value` as the rule's `confine_pointer`, with `extra` keys in the rule and
/// `config_toml` in front of it.
fn scene_with(value: &str, extra: &str, config_toml: &str) -> Scene {
    scene_of(value, extra, config_toml, Fixture::add_client)
}

fn scene_of(
    value: &str,
    extra: &str,
    config_toml: &str,
    add_client: fn(&mut Fixture) -> ClientId,
) -> Scene {
    let mut f = Fixture::with_config(config(&format!(
        "{config_toml}\n[[window_rules]]\napp_id = \"game\"\nconfine_pointer = {value}\n{extra}\n"
    )));
    f.add_output(1, (1920, 1080));
    f.add_output(2, (1280, 1024));
    let id = add_client(&mut f);
    let surface = map_window(&mut f, id, "game", (800, 600));
    let game = window_by_app_id(&mut f, "game").unwrap();
    let mut s = Scene {
        f,
        id,
        surface,
        game,
    };
    let game = s.game.clone();
    if !s.f.state().is_pinned(&game) {
        s.place(&game, GAME_AT);
    }
    s.look(LEFT, (0.0, 0.0), 1.0);
    s.look(RIGHT, (0.0, 0.0), 1.0);
    s.point_at(LEFT, START);
    s
}

fn scene(value: &str) -> Scene {
    scene_with(value, "", "")
}

impl Scene {
    fn output(&mut self, name: &str) -> Output {
        self.f.state().output_by_name(name).unwrap()
    }

    fn place(&mut self, window: &Window, at: (i32, i32)) {
        self.f.state().map_window(
            StageWindow::Client(window.clone()),
            canvas_loc(at.into()),
            false,
        );
        tick_until_settled(&mut self.f);
    }

    /// The view of one monitor, with nothing in flight.
    fn look(&mut self, output: &str, camera: (f64, f64), zoom: f64) {
        let output = self.output(output);
        let mut os = output_state(&output);
        os.camera = camera.into();
        os.camera_target = None;
        os.zoom = zoom;
        os.zoom_target = None;
        os.zoom_animation_anchor = None;
    }

    /// Put the pointer on a monitor the way an absolute device does, which the
    /// rule doesn't hold.
    fn point_at(&mut self, output: &str, screen: (f64, f64)) {
        let output = self.output(output);
        self.f.state().focused_output = Some(output);
        pointer_to_screen(&mut self.f, &FakeDevice::mouse(), screen.into());
    }

    fn push(&mut self, x: f64, y: f64) {
        pointer_relative_motion(&mut self.f, &FakeDevice::mouse(), (x, y).into());
    }

    fn send_pointer(&mut self, dir: Direction) {
        self.f
            .state()
            .execute_action(&Action::SendCursorToOutput(dir));
        self.f.state().refresh_pointer_focus();
    }

    /// The pointer's monitor and place on it, as exact as an app is told.
    fn pointer(&mut self) -> (String, (f64, f64)) {
        let output = self.f.state().active_output().unwrap();
        let canvas = self.canvas();
        let (camera, zoom) = {
            let os = output_state(&output);
            (os.camera, os.zoom)
        };
        let round = |v: f64| (v * 256.0).round() / 256.0;
        (
            output.name(),
            (
                round((canvas.x - camera.x) * zoom),
                round((canvas.y - camera.y) * zoom),
            ),
        )
    }

    fn canvas(&mut self) -> Point<f64, Logical> {
        self.f
            .state()
            .seat
            .get_pointer()
            .unwrap()
            .current_location()
    }

    #[track_caller]
    fn assert_at(&mut self, output: &str, at: (f64, f64), why: &str) {
        assert_eq!(self.pointer(), (output.to_owned(), at), "{why}");
    }

    /// Two pushes to the left out of the window: held, the pointer is at its
    /// left edge after each.
    #[track_caller]
    fn assert_held(&mut self, why: &str) {
        for _ in 0..2 {
            self.push(-FAR, 0.0);
            self.assert_at(LEFT, (500.0, 500.0), why);
        }
        self.push(400.0, 0.0);
        self.assert_at(LEFT, START, why);
    }

    /// One push to the left, out of the window: free, the pointer goes the
    /// whole way.
    #[track_caller]
    fn assert_free(&mut self, why: &str) {
        self.push(-600.0, 0.0);
        self.assert_at(LEFT, (300.0, 500.0), why);
    }

    /// The window's fullscreen on the pointer's monitor, answered.
    fn fullscreen(&mut self) {
        self.f
            .client(self.id)
            .window(&self.surface)
            .set_fullscreen(None);
        self.f.double_roundtrip(self.id);
        adopt_last_configure(&mut self.f, self.id, &self.surface.clone());
        assert!(
            self.f.state().is_window_fullscreen(&self.game),
            "setup: the game is fullscreen"
        );
        self.assert_at(LEFT, START, "setup: the pointer keeps its place");
    }

    /// Another window at `at`, without the keyboard.
    fn other(&mut self, app_id: &str, at: (i32, i32)) -> (ClientId, Surface, Window) {
        let id = self.f.add_client();
        let surface = map_window(&mut self.f, id, app_id, (400, 300));
        let window = window_by_app_id(&mut self.f, app_id).unwrap();
        self.place(&window, at);
        let game = self.game.clone();
        self.focus(&game);
        self.look(LEFT, (0.0, 0.0), 1.0);
        self.look(RIGHT, (0.0, 0.0), 1.0);
        self.point_at(LEFT, START);
        (id, surface, window)
    }

    /// The keyboard to `window`, as a key binding gives it: the pointer stays.
    fn focus(&mut self, window: &Window) {
        self.f
            .state()
            .raise_and_focus(window, SERIAL_COUNTER.next_serial());
        self.assert_focus(window, "setup: the window has the keyboard");
    }

    #[track_caller]
    fn assert_focus(&mut self, window: &Window, why: &str) {
        let surface = server_surface(window);
        assert_eq!(keyboard_focus(&mut self.f), Some(surface), "{why}");
    }

    #[track_caller]
    fn assert_over_game(&mut self, why: &str) {
        self.f.state().refresh_pointer_focus();
        let game = server_surface(&self.game);
        assert_eq!(pointer_focus(&mut self.f), Some(game), "{why}");
    }
}

/// Where a client's own pointer was last told to be, in its window.
fn told(log: &PointerLog) -> (f64, f64) {
    log.frames()
        .into_iter()
        .flatten()
        .filter_map(|event| match event {
            PointerLogEvent::Motion { x, y } | PointerLogEvent::Enter { x, y } => Some((x, y)),
            _ => None,
        })
        .next_back()
        .expect("the client was told a position")
}

#[test]
fn a_fullscreen_window_keeps_the_pointer_on_its_monitor() {
    for value in ["\"fullscreen\"", "true"] {
        let mut s = scene(value);
        s.fullscreen();
        s.push(1500.0, 40.0);
        s.assert_at(LEFT, (1919.0, 540.0), "a push toward the other monitor");
        s.push(FAR, 100.0);
        s.assert_at(
            LEFT,
            (1919.0, 640.0),
            "a slanted push slides along the edge",
        );
        s.push(-FAR, -FAR);
        s.assert_at(LEFT, (0.0, 0.0), "the far corner");
    }

    let mut s = scene("false");
    s.fullscreen();
    s.push(1500.0, 40.0);
    s.assert_at(RIGHT, (480.0, 540.0), "without the rule");
}

#[test]
fn the_fullscreen_value_leaves_a_window_that_is_not_fullscreen_alone() {
    scene("\"fullscreen\"").assert_free("not fullscreen");

    let mut s = scene("\"fullscreen\"");
    s.fullscreen();
    s.f.client(s.id).window(&s.surface).unset_fullscreen();
    s.f.double_roundtrip(s.id);
    adopt_last_configure(&mut s.f, s.id, &s.surface.clone());
    let (_, (x, _)) = s.pointer();
    s.push(-600.0, 0.0);
    assert_eq!(s.pointer().1.0, x - 600.0, "fullscreen left");
}

/// The four sides, at places where the canvas and the screen don't share whole
/// numbers. The app is told its first pixel and its last.
#[test]
fn a_window_keeps_the_pointer_in_its_content_on_every_side() {
    for (camera, zoom, title_bar) in [
        ((0.0, 0.0), 1.0, false),
        ((133.7, -41.3), 0.7, false),
        ((133.7, -41.3), 0.7, true),
        ((417.3, 123.1), 1.3, false),
    ] {
        let mut s = scene_with("true", "", "[zoom]\nmax = 4.0\n");
        if title_bar {
            let game = s.game.clone();
            give_ssd(&mut s.f, &game);
        }
        s.look(LEFT, camera, zoom);
        let log = s.f.client(s.id).relative_pointer_log();
        s.f.double_roundtrip(s.id);
        let near = 0.0;
        let short = (1.0 / zoom).min(1.0);
        for (push, side) in [
            ((-FAR, 0.0), (Some(near), None)),
            ((FAR, 0.0), (Some(800.0 - short), None)),
            ((0.0, -FAR), (None, Some(near))),
            ((0.0, FAR), (None, Some(600.0 - short))),
        ] {
            let why = format!("camera {camera:?}, zoom {zoom}, title bar {title_bar}, {push:?}");
            let middle = ((900.0 - camera.0) * zoom, (500.0 - camera.1) * zoom);
            s.point_at(LEFT, middle);
            for _ in 0..2 {
                s.push(push.0, push.1);
                s.assert_over_game(&why);
                s.f.double_roundtrip(s.id);
                let (x, y) = told(&log);
                for (told, side) in [(x, side.0), (y, side.1)] {
                    if let Some(side) = side {
                        assert!((told - side).abs() < 1.0 / 128.0, "{why}: {told}");
                    }
                }
            }
        }
    }
}

/// Stored on the canvas, a pinned window's edge comes back from there as
/// 559.9999, which is outside.
#[test]
fn a_pinned_window_keeps_the_pointer_in_its_content_on_every_side() {
    let mut s = scene_with("true", "pinned_to_screen = true", "");
    s.look(LEFT, (133.7, -41.3), 0.7);
    let log = s.f.client(s.id).relative_pointer_log();
    s.f.double_roundtrip(s.id);
    // In the middle of the monitor, at (560, 240).
    for (push, expected) in [
        ((-FAR, 0.0), (0.0, 300.0)),
        ((FAR, 0.0), (799.0, 300.0)),
        ((0.0, -FAR), (400.0, 0.0)),
        ((0.0, FAR), (400.0, 599.0)),
    ] {
        s.point_at(LEFT, (960.0, 540.0));
        for _ in 0..20 {
            s.push(push.0, push.1);
            s.assert_over_game("pushed over the edge of a pinned window");
        }
        s.f.double_roundtrip(s.id);
        assert_eq!(told(&log), expected, "pushed by {push:?}");
    }
}

/// Ten pixels wide on the canvas, half a pixel on the screen.
#[test]
fn a_window_smaller_than_a_pixel_of_the_screen_holds_the_pointer_too() {
    let mut s = scene_with("true", "", "[zoom]\ninteract_min = 0.0\n");
    ack_with_size(&mut s.f, s.id, &s.surface.clone(), (10, 10));
    s.look(LEFT, (0.0, 0.0), 0.05);
    s.point_at(LEFT, (25.25, 10.25));
    for (push, corner) in [(FAR, (509.0, 209.0)), (-FAR, (500.0, 200.0))] {
        s.push(push, push);
        let off = s.canvas() - Point::from(corner);
        assert!(
            off.x.abs().max(off.y.abs()) < 1.0 / 256.0,
            "{push}: {off:?}"
        );
        s.assert_over_game("pushed over its edge");
    }
}

/// Both monitors look at the same place, so the pointer on the second one has
/// canvas coordinates inside a window that only the first one shows.
#[test]
fn a_window_shown_on_the_other_monitor_does_not_hold() {
    let mut s = scene("true");
    s.fullscreen();
    let camera = output_state(&s.output(LEFT)).camera;
    s.look(RIGHT, (camera.x, camera.y), 1.0);
    s.point_at(RIGHT, (100.0, 100.0));
    let game = s.game.clone();
    s.assert_focus(&game, "setup: the game keeps the keyboard");
    s.push(-300.0, 0.0);
    s.assert_at(
        LEFT,
        (1720.0, 100.0),
        "a window fullscreen on the other monitor",
    );

    let mut s = scene_with("true", "pinned_to_screen = true", "");
    s.point_at(RIGHT, (640.0, 512.0));
    s.push(-1000.0, 0.0);
    s.assert_at(
        LEFT,
        (1560.0, 512.0),
        "a window pinned to the other monitor",
    );

    let mut s = scene("true");
    let (id, surface, movie) = s.other("movie", (100, 100));
    let right = s.f.client(id).output(RIGHT);
    s.f.client(id).window(&surface).set_fullscreen(Some(&right));
    s.f.double_roundtrip(id);
    adopt_last_configure(&mut s.f, id, &surface);
    let game = s.game.clone();
    s.focus(&game);
    assert!(
        s.f.state().is_window_fullscreen(&movie),
        "setup: the movie is still fullscreen"
    );
    s.look(RIGHT, (0.0, 0.0), 1.0);
    s.point_at(RIGHT, (640.0, 512.0));
    s.push(-1000.0, 0.0);
    s.assert_at(
        LEFT,
        (1560.0, 512.0),
        "a window behind another one's fullscreen",
    );
}

#[test]
fn a_pointer_outside_is_not_moved_and_held_only_once_it_is_in() {
    let mut s = scene("true");
    let (_, _, other) = s.other("other", (1400, 200));
    s.focus(&other);
    s.point_at(LEFT, (100.0, 100.0));
    let game = s.game.clone();
    s.focus(&game);
    s.assert_at(LEFT, (100.0, 100.0), "the focus alone moves nothing");
    s.push(50.0, 0.0);
    s.assert_at(LEFT, (150.0, 100.0), "outside, the pointer is free");
    s.push(750.0, 400.0);
    s.assert_at(LEFT, START, "into the window");
    s.assert_held("inside, it is held");
}

#[test]
fn the_pointer_is_free_once_the_keyboard_is_elsewhere() {
    let mut s = scene("true");
    s.assert_held("setup");
    let (_, _, other) = s.other("other", (1400, 200));
    s.focus(&other);
    s.assert_free("another window has the keyboard");

    let mut s = scene("true");
    s.assert_held("setup");
    let id = s.f.add_client();
    let launcher = map_launcher(&mut s.f, id);
    s.assert_free("a launcher has the keyboard");
    s.point_at(LEFT, START);
    s.f.client(id).layer(&launcher).layer_surface.destroy();
    s.f.double_roundtrip(id);
    s.assert_held("the launcher is gone and the pointer still inside");

    let mut s = scene("true");
    s.assert_held("setup");
    let id = s.f.add_client();
    s.f.client(id).lock_session();
    s.f.roundtrip(id);
    for name in [LEFT, RIGHT] {
        let output = s.output(name);
        confirm_lock(&mut s.f, id, &output);
    }
    s.push(-800.0, 0.0);
    s.assert_at(LEFT, (100.0, 500.0), "on the lock screen");
    s.f.client(id).unlock_session();
    s.f.double_roundtrip(id);
    s.push(50.0, 0.0);
    s.assert_at(LEFT, (150.0, 500.0), "unlocked, outside the window");
}

/// A 300x100 overlay in the middle of the screen that takes the keyboard.
fn map_launcher(f: &mut Fixture, id: ClientId) -> Surface {
    let created = f
        .client(id)
        .create_layer(None, zwlr_layer_shell_v1::Layer::Overlay, "launcher");
    let surface = created.surface.clone();
    created.set_configure_props(LayerConfigureProps {
        size: Some((300, 100)),
        kb_interactivity: Some(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive),
        ..Default::default()
    });
    created.commit();
    f.roundtrip(id);
    let layer = f.client(id).layer(&surface);
    layer.set_size(300, 100);
    layer.attach_new_buffer();
    layer.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}

#[test]
fn the_pointer_is_free_once_the_window_or_its_monitor_is_gone() {
    let mut s = scene("true");
    s.assert_held("setup");
    s.f.client(s.id).window(&s.surface).destroy();
    s.f.double_roundtrip(s.id);
    s.assert_free("the window is closed");

    let mut s = scene("\"fullscreen\"");
    let third = s.f.add_output(3, (1280, 1024)).name();
    s.fullscreen();
    s.push(FAR, 0.0);
    let left = s.output(LEFT);
    s.f.remove_output(&left);
    s.f.double_roundtrip(s.id);
    adopt_last_configure(&mut s.f, s.id, &s.surface.clone());
    let game = s.game.clone();
    s.place(&game, GAME_AT);
    s.look(RIGHT, (0.0, 0.0), 1.0);
    s.point_at(RIGHT, START);
    s.assert_over_game("setup: the pointer is in the window");
    s.push(600.0, 0.0);
    s.assert_at(&third, (220.0, 500.0), "the monitor is unplugged");
}

/// Until the app has answered, its content still has the old size, and a
/// smaller answer leaves black bands around it.
#[test]
fn a_fullscreen_window_smaller_than_the_monitor_leaves_no_way_out() {
    let mut s = scene("\"fullscreen\"");
    s.f.client(s.id).window(&s.surface).set_fullscreen(None);
    s.f.double_roundtrip(s.id);
    s.push(-FAR, 0.0);
    s.assert_at(LEFT, (0.0, 500.0), "the new size is not answered");
    s.push(FAR, 0.0);
    s.assert_at(LEFT, (1919.0, 500.0), "the new size is not answered");

    ack_with_size(&mut s.f, s.id, &s.surface.clone(), (1280, 720));
    s.assert_at(LEFT, (1919.0, 500.0), "setup: the pointer is in a band");
    s.push(500.0, 10.0);
    s.assert_at(LEFT, (1919.0, 510.0), "a band has no way out");
    s.push(-1000.0, 0.0);
    s.assert_at(LEFT, (919.0, 510.0), "from the band into the game");
    s.push(-FAR, -FAR);
    s.assert_at(LEFT, (320.0, 180.0), "the game's own edge");
    s.push(FAR, FAR);
    s.assert_at(LEFT, (1599.0, 899.0), "the game's own edge");
}

#[test]
fn a_button_held_in_the_app_keeps_the_pointer_held() {
    let mouse = FakeDevice::mouse();
    let mut s = scene("true");
    press(&mut s.f, &mouse, BTN_LEFT);
    s.push(-FAR, 0.0);
    s.assert_at(LEFT, (500.0, 500.0), "a selection box in a window");
    release(&mut s.f, &mouse, BTN_LEFT);

    let mut s = scene_with("true", "pinned_to_screen = true", "");
    press(&mut s.f, &mouse, BTN_LEFT);
    s.push(-FAR, 0.0);
    let (_, (x, _)) = s.pointer();
    assert!(
        (x - 560.0).abs() < 0.01,
        "a selection box in a pinned window: {x}"
    );
    release(&mut s.f, &mouse, BTN_LEFT);
}

#[test]
fn a_move_a_resize_and_a_drag_and_drop_go_the_whole_way() {
    let mouse = FakeDevice::mouse();
    for (button, what) in [(BTN_LEFT, "a move"), (BTN_RIGHT, "a resize")] {
        let mut s = scene("true");
        key_press(&mut s.f, KEY_LEFTALT);
        press(&mut s.f, &mouse, button);
        s.push(-20.0, 0.0);
        s.push(-780.0, 0.0);
        s.assert_at(LEFT, (100.0, 500.0), what);
        release(&mut s.f, &mouse, button);
        key_release(&mut s.f, KEY_LEFTALT);
    }

    let mut s = scene("true");
    s.f.client(s.id).get_data_device();
    s.f.double_roundtrip(s.id);
    press(&mut s.f, &mouse, BTN_LEFT);
    s.f.roundtrip(s.id);
    let serial = s.f.client(s.id).state.pointer_button_serial.unwrap();
    let surface = s.surface.clone();
    s.f.client(s.id).start_drag(&surface, serial);
    s.f.roundtrip(s.id);
    s.push(-800.0, 0.0);
    s.assert_at(LEFT, (100.0, 500.0), "a drag and drop");
    release(&mut s.f, &mouse, BTN_LEFT);
}

/// A 200x300 popup whose top left is `at` in its parent.
fn popup_at(at: (i32, i32)) -> PopupProps {
    PopupProps {
        size: (200, 300),
        anchor_rect: (at.0, at.1, 1, 1),
        anchor: Anchor::TopLeft,
        gravity: Gravity::BottomRight,
        ..Default::default()
    }
}

/// A grabbed menu with its top left at `at` in `parent`, and a key pressed in
/// it, which moves the keyboard from the window onto the menu.
fn open_menu(s: &mut Scene, id: ClientId, parent: &Surface, at: (i32, i32)) -> Surface {
    let serial = keyboard_enter_serial(&mut s.f);
    let popup = s.f.client(id).create_popup_with(parent, popup_at(at));
    let surface = popup.surface.clone();
    popup.commit();
    s.f.roundtrip(id);
    let popup = s.f.client(id).popup(&surface);
    popup.grab(serial);
    popup.set_size(200, 300);
    popup.attach_new_buffer();
    popup.ack_last_and_commit();
    s.f.double_roundtrip(id);
    key_press(&mut s.f, KEY_A);
    key_release(&mut s.f, KEY_A);
    surface
}

/// The window ends at (1300, 800). The menu hangs out of it below, the submenu
/// on the right.
#[test]
fn the_last_entry_of_a_menu_that_hangs_out_of_the_window_can_be_reached() {
    let mut s = scene("true");
    let (id, surface) = (s.id, s.surface.clone());
    let menu = open_menu(&mut s, id, &surface, (500, 500));
    let submenu = open_menu(&mut s, id, &menu, (200, -100));
    assert_ne!(
        keyboard_focus(&mut s.f),
        Some(server_surface(&s.game)),
        "setup: the keyboard is on the menu"
    );
    s.push(0.0, FAR);
    s.assert_at(LEFT, (900.0, 999.0), "the end of the menu");
    s.push(FAR, 0.0);
    s.assert_at(LEFT, (1399.0, 999.0), "the end of the submenu");
    s.push(-FAR, 0.0);
    s.assert_at(LEFT, (500.0, 999.0), "the window's own side");

    s.f.client(s.id).popup(&submenu).destroy();
    s.f.client(s.id).popup(&menu).destroy();
    s.f.double_roundtrip(s.id);
    s.push(-200.0, 0.0);
    s.assert_at(
        LEFT,
        (300.0, 999.0),
        "closed with the pointer outside: free",
    );
}

/// An X11 menu comes without a grab.
#[test]
fn an_x11_menu_that_hangs_out_of_the_window_can_be_reached() {
    let mut s = scene_of("true", "", "", Fixture::add_x_bridge_client);
    let menu = map_popup_with(&mut s.f, s.id, &s.surface.clone(), popup_at((300, 400)));
    grow_popup(&mut s.f, s.id, &menu, (200, 300));
    s.push(0.0, FAR);
    s.assert_at(LEFT, (900.0, 899.0), "the end of the menu");
}

#[test]
fn a_tooltip_that_closes_leaves_the_pointer_held() {
    let mut s = scene("true");
    let tooltip = map_popup_with(&mut s.f, s.id, &s.surface.clone(), popup_at((300, 400)));
    grow_popup(&mut s.f, s.id, &tooltip, (200, 300));
    s.push(0.0, FAR);
    s.assert_at(
        LEFT,
        (900.0, 799.0),
        "held to the window, not to its tooltip",
    );
    s.f.client(s.id).popup(&tooltip).destroy();
    s.f.double_roundtrip(s.id);
    s.push(0.0, FAR);
    s.assert_at(LEFT, (900.0, 799.0), "the tooltip is gone");
}

/// A panel's menu leaves the keyboard on the window under it.
#[test]
fn a_panels_menu_over_the_window_can_be_reached() {
    let mut s = scene("true");
    let id = s.f.add_client();
    let panel = map_top_layer(&mut s.f, id, "panel", (300, 100), None);
    let popup = s.f.client(id).create_layer_popup(&panel);
    let menu = popup.surface.clone();
    popup.commit();
    s.f.roundtrip(id);
    let popup = s.f.client(id).popup(&menu);
    popup.grab(1);
    popup.attach_new_buffer();
    popup.ack_last_and_commit();
    s.f.double_roundtrip(id);
    assert!(
        s.f.state().popup_grab.is_some(),
        "setup: the menu holds a grab"
    );
    let game = s.game.clone();
    s.assert_focus(&game, "setup: the game keeps the keyboard");
    s.assert_free("a panel's menu is open");

    s.point_at(LEFT, START);
    s.f.client(id).popup(&menu).destroy();
    s.f.double_roundtrip(id);
    s.assert_held("the menu is closed");
}

#[test]
fn a_notification_over_the_window_takes_the_pointer_but_is_no_way_out() {
    let mut s = scene("true");
    let id = s.f.add_client();
    map_top_layer(&mut s.f, id, "notification", (300, 100), None);
    s.push(1.0, 0.0);
    let game = server_surface(&s.game);
    assert!(
        pointer_focus(&mut s.f).is_some_and(|focus| focus != game),
        "the notification takes the pointer"
    );
    s.push(-FAR, 0.0);
    s.assert_at(LEFT, (500.0, 500.0), "from the notification");
}

/// An app's own confine refuses a motion out of the window where the rule
/// would slide the pointer to the edge.
#[test]
fn an_apps_own_lock_and_confine_go_before_the_rule() {
    for value in ["true", "false"] {
        let mut s = scene(value);
        let surface = s.surface.clone();
        let _confine = s.f.client(s.id).confine_pointer(&surface);
        s.f.double_roundtrip(s.id);
        s.push(10.0, 0.0);
        s.assert_at(LEFT, (910.0, 500.0), "confined by the app");
        s.push(-FAR, 0.0);
        s.assert_at(LEFT, (910.0, 500.0), "confined by the app");

        let mut s = scene(value);
        let surface = s.surface.clone();
        let _lock = s.f.client(s.id).lock_pointer(&surface);
        s.f.double_roundtrip(s.id);
        s.push(-FAR, 0.0);
        s.assert_at(LEFT, START, "locked by the app");
    }
}

#[test]
fn below_interact_min_nothing_is_held() {
    for extra in ["", "pinned_to_screen = true"] {
        let mut s = scene_with("true", extra, "");
        s.look(LEFT, (0.0, 0.0), 0.4);
        // In the window at either place: (900, 500) on the canvas is (360, 200).
        let at = if extra.is_empty() {
            (360.0, 200.0)
        } else {
            (960.0, 540.0)
        };
        s.point_at(LEFT, at);
        s.push(FAR, 0.0);
        s.push(-FAR, 0.0);
        s.assert_at(LEFT, (0.0, at.1), "zoomed out");
    }
}

/// The window reaches over the left edge of the monitor.
#[test]
fn the_view_stands_still_while_the_pointer_is_held_at_the_edge_of_the_screen() {
    for (value, stands) in [("true", true), ("false", false)] {
        let mut s = scene_with(
            value,
            "",
            "[navigation.edge_pan]\ncursor_pan = true\ncursor_zone = 200.0\n",
        );
        s.look(LEFT, (700.0, 0.0), 1.0);
        s.point_at(LEFT, (300.0, 500.0));
        s.push(-290.0, 0.0);
        s.assert_at(LEFT, (10.0, 500.0), "setup: the pointer is at the edge");
        for _ in 0..10 {
            s.f.state().refresh_cursor_edge_pan();
            s.f.state().tick_viewports(TICK);
        }
        let camera = s.f.state().camera();
        assert_eq!(camera.x == 700.0, stands, "{value}: {camera:?}");
    }
}

#[test]
fn the_way_back_from_the_edge_starts_at_the_edge() {
    let mut s = scene("true");
    s.push(-700.0, 0.0);
    s.push(10.0, 0.0);
    s.assert_at(LEFT, (510.0, 500.0), "300 px too far out, then 10 back");
}

/// A zoom works the pointer's place in the window out again, and in some views
/// it comes back lower by a rounding error.
#[test]
fn a_wheel_zoom_at_the_edge_is_no_way_out() {
    let mut s = scene("true");
    key_press(&mut s.f, KEY_LEFTMETA);
    for i in 0..50 {
        let camera = (133.7 + 7.31 * f64::from(i), -41.3 + 3.17 * f64::from(i));
        s.look(LEFT, camera, 1.0);
        s.point_at(LEFT, (600.0, 400.0));
        s.push(-FAR, -FAR);
        axis_at(
            &mut s.f,
            &FakeDevice::mouse(),
            AxisSource::Wheel,
            (None, Some(15.0)),
            Some(120.0),
            10_000 + 1000 * i,
        );
        settle(&mut s.f);
        assert_ne!(s.f.state().zoom(), 1.0, "setup: the wheel zooms");
        s.assert_over_game("the zoom leaves the app its pointer");
        s.push(-FAR, -FAR);
        let off = s.canvas() - Point::from((500.0, 200.0));
        assert!(
            off.x.abs().max(off.y.abs()) < 1.0 / 256.0,
            "{camera:?}: {off:?}"
        );
    }
    key_release(&mut s.f, KEY_LEFTMETA);
}

#[test]
fn a_window_panned_away_from_under_the_pointer_lets_go() {
    let mut s = scene("true");
    for _ in 0..10 {
        s.f.state()
            .execute_action(&Action::PanViewport(Direction::Right));
        settle(&mut s.f);
    }
    s.assert_at(LEFT, START, "a pan keeps the pointer's place on the screen");
    s.assert_free("the window is panned away");
}

#[test]
fn a_reload_leaves_the_rule_of_an_open_window_alone() {
    let mut s = scene("true");
    s.f.state().reload_config_from_contents(
        "[[window_rules]]\napp_id = \"game\"\nconfine_pointer = false\n",
    );
    // The headless fixture has no backend to drain a queued mode intent.
    s.f.state().pending_mode_changes.clear();
    s.assert_held("the rule is read when the window opens");
}

#[test]
fn a_pen_and_an_absolute_pointer_go_where_they_point() {
    let mut s = scene("true");
    s.point_at(LEFT, (100.0, 100.0));
    s.assert_at(LEFT, (100.0, 100.0), "an absolute pointer");

    let mut s = scene("true");
    let pen = FakeDevice::tablet();
    tablet_added(&mut s.f, &pen);
    pen_proximity_in(&mut s.f, &pen, START.into());
    pen_to(&mut s.f, &pen, Point::from((100.0, 100.0)));
    s.assert_at(LEFT, (100.0, 100.0), "a pen");
}

/// `Alt+Tab` to a window in view leaves the pointer over the one it came from.
/// The next small motion would bring that one back and hold the pointer again.
#[test]
fn with_focus_follows_mouse_a_window_the_pointer_has_not_left_stays_without_the_focus() {
    let focused_after_a_small_motion = |value: &str| {
        let mut s = scene_with(value, "", HOVER);
        let (_, _, other) = s.other("other", (1400, 200));
        s.f.state()
            .execute_action(&Action::CycleWindows { backward: false });
        settle(&mut s.f);
        s.assert_focus(&other, "setup: the key went to the other window");
        s.push(5.0, 0.0);
        s.f.state().refresh_pointer_focus();
        (s, other)
    };

    for value in ["false", "\"fullscreen\""] {
        let (mut s, _) = focused_after_a_small_motion(value);
        let game = s.game.clone();
        s.assert_focus(&game, "a window that doesn't hold the pointer is back");
    }

    let (mut s, other) = focused_after_a_small_motion("true");
    s.assert_focus(&other, "a motion within the window");
    s.push(-605.0, 0.0);
    s.assert_at(LEFT, (300.0, 500.0), "the pointer is free");
    s.assert_focus(&other, "over the empty canvas");
    s.push(600.0, 0.0);
    let game = s.game.clone();
    s.assert_focus(&game, "the pointer has come back");
    s.assert_held("with the focus");

    let (mut s, _) = focused_after_a_small_motion("true");
    let mouse = FakeDevice::mouse();
    press(&mut s.f, &mouse, BTN_LEFT);
    release(&mut s.f, &mouse, BTN_LEFT);
    let game = s.game.clone();
    s.assert_focus(&game, "a click");
}

/// The pointer comes in without a motion of its own: with the release of a
/// button, or as what lay over the window closes. No key has taken the keyboard
/// from the window, so the next motion gives it the focus, as any other.
#[test]
fn with_focus_follows_mouse_a_window_entered_without_a_motion_takes_the_focus_at_the_next_one() {
    type Enter = fn(&mut Scene, ClientId, &Surface);
    let selection: Enter = |s, _, _| {
        press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
        s.push(-600.0, 0.0);
        release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
    };
    let drop: Enter = |s, id, surface| {
        s.f.client(id).get_data_device();
        s.f.double_roundtrip(id);
        press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
        s.f.roundtrip(id);
        let serial = s.f.client(id).state.pointer_button_serial.unwrap();
        s.f.client(id).start_drag(surface, serial);
        s.f.roundtrip(id);
        s.push(-600.0, 0.0);
        release(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
    };
    let menu: Enter = |s, id, surface| {
        let menu = open_menu(s, id, surface, (-450, 100));
        s.push(-600.0, 0.0);
        s.f.client(id).popup(&menu).destroy();
        s.f.double_roundtrip(id);
    };
    let launcher: Enter = |s, id, _| {
        let launcher = map_launcher(&mut s.f, id);
        s.push(-600.0, 0.0);
        s.f.client(id).layer(&launcher).layer_surface.destroy();
        s.f.double_roundtrip(id);
    };
    for (what, enter) in [
        ("a selection dragged over it", selection),
        ("a drop", drop),
        ("a menu closed over it", menu),
        ("a launcher closed over it", launcher),
    ] {
        let mut s = scene_with("true", "", HOVER);
        let (id, surface, other) = s.other("other", (1400, 400));
        s.f.state()
            .execute_action(&Action::CycleWindows { backward: false });
        settle(&mut s.f);
        s.push(600.0, 50.0);
        s.assert_focus(&other, "setup: the pointer and the focus are elsewhere");

        enter(&mut s, id, &surface);
        s.assert_over_game(what);
        s.assert_focus(&other, what);
        s.push(5.0, 0.0);
        let game = s.game.clone();
        s.assert_focus(&game, what);
        s.push(-FAR, 0.0);
        s.assert_at(LEFT, (500.0, 550.0), what);
    }
}

/// What lies over the window for a while takes the motions made in it, and they
/// say nothing about the window behind.
#[test]
fn with_focus_follows_mouse_a_window_a_menu_or_launcher_closed_over_stays_without_the_focus() {
    for by_menu in [false, true] {
        let mut s = scene_with("true", "", HOVER);
        let (id, surface, other) = s.other("other", (1400, 200));
        s.f.state()
            .execute_action(&Action::CycleWindows { backward: false });
        settle(&mut s.f);

        if by_menu {
            let menu = open_menu(&mut s, id, &surface, (-600, 200));
            s.push(5.0, 0.0);
            s.f.client(id).popup(&menu).destroy();
        } else {
            let launcher = map_launcher(&mut s.f, id);
            s.push(5.0, 0.0);
            s.f.client(id).layer(&launcher).layer_surface.destroy();
        }
        s.f.double_roundtrip(id);
        s.assert_over_game("setup: nothing lies over the window");

        s.push(5.0, 0.0);
        s.f.state().refresh_pointer_focus();
        s.assert_focus(&other, &format!("a menu: {by_menu}"));
    }
}

/// The window that closed gave the focus to another one, and no key did.
#[test]
fn with_focus_follows_mouse_a_window_another_closed_over_takes_the_focus_at_the_next_motion() {
    const CONFINING_TOO: &str = "[[window_rules]]\napp_id = \"over\"\nconfine_pointer = true";
    for extra in ["", CONFINING_TOO] {
        let mut s = scene_with("true", extra, HOVER);
        let (_, _, third) = s.other("third", (1400, 200));
        let (id, surface, over) = s.other("over", (700, 350));
        s.focus(&third);
        s.focus(&over);
        s.point_at(LEFT, START);
        let covering = Some(server_surface(&over));
        assert_eq!(pointer_focus(&mut s.f), covering, "setup: it is on top");

        s.f.client(id).window(&surface).destroy();
        s.f.double_roundtrip(id);
        settle(&mut s.f);
        s.assert_focus(&third, "setup: the one used before has the focus");
        s.assert_over_game("setup: the pointer is in the window behind");

        s.push(5.0, 0.0);
        let game = s.game.clone();
        s.assert_focus(&game, &format!("the next motion, {extra:?}"));
    }
}

#[test]
fn with_focus_follows_mouse_a_window_a_stand_in_closed_over_takes_the_focus_at_the_next_motion() {
    let mut s = scene_with("true", "", HOVER);
    // Lies over the stand-in's place too, so the focus goes to it.
    let (_, _, third) = s.other("third", (950, 550));
    s.focus(&third);
    let size = (400, 300).into();
    let state = s.f.state();
    let over = state.insert_suspended_for_test(1, (700, 350), size, "over", "Over");
    state.focus_and_raise_suspended(over);
    state.refresh_pointer_focus();
    assert_eq!(pointer_focus(&mut s.f), None, "setup: it is on top");

    s.f.state().dismiss_suspended(over);
    settle(&mut s.f);
    s.assert_focus(&third, "setup: the one used before has the focus");
    s.assert_over_game("setup: the pointer is in the window behind");

    s.push(5.0, 0.0);
    let game = s.game.clone();
    s.assert_focus(&game, "the next motion");
}

/// A key has taken the keyboard from the window, and nothing lay over it.
#[test]
fn with_focus_follows_mouse_a_close_elsewhere_leaves_a_window_without_the_focus() {
    for stand_in in [false, true] {
        let mut s = scene_with("true", "", HOVER);
        let (_, _, other) = s.other("other", (1400, 200));
        let (id, surface, closing) = s.other("closing", (1400, 600));
        s.focus(&other);
        if stand_in {
            let size = (400, 100).into();
            let state = s.f.state();
            let sid = state.insert_suspended_for_test(1, (1400, 950), size, "s", "S");
            state.focus_and_raise_suspended(sid);
            state.dismiss_suspended(sid);
        } else {
            s.focus(&closing);
            s.f.client(id).window(&surface).destroy();
            s.f.double_roundtrip(id);
        }
        settle(&mut s.f);
        s.assert_focus(&other, "setup: the one used before has the focus");
        s.assert_over_game("setup: the pointer has not left the window");

        s.push(5.0, 0.0);
        s.f.state().refresh_pointer_focus();
        s.assert_focus(&other, &format!("a stand-in: {stand_in}"));
    }
}

/// The view moves and the pointer with it, before the next frame looks at what
/// the pointer is over.
#[test]
fn with_focus_follows_mouse_a_motion_within_the_window_answers_for_a_view_that_moved() {
    let mut s = scene_with("true", "", HOVER);
    let (_, _, other) = s.other("other", (1400, 200));
    s.focus(&other);
    s.look(LEFT, (5.0, 0.0), 1.0);
    s.f.state().user_moved_camera();
    s.push(5.0, 0.0);
    s.f.state().refresh_pointer_focus();
    s.assert_focus(&other, "a motion within the window");
}

#[test]
fn the_pointer_can_be_sent_out_of_a_fullscreen_window_and_back() {
    let mut s = scene("\"fullscreen\"");
    s.fullscreen();
    let game = s.game.clone();
    s.send_pointer(Direction::Right);
    s.assert_at(RIGHT, (640.0, 512.0), "on the other monitor");
    s.push(-300.0, 0.0);
    s.assert_at(RIGHT, (340.0, 512.0), "free there");
    assert!(
        s.f.state().is_window_fullscreen(&game),
        "the game stays fullscreen"
    );
    s.assert_focus(&game, "the game keeps the keyboard");

    s.send_pointer(Direction::Left);
    s.push(1500.0, 0.0);
    s.assert_at(LEFT, (1919.0, 540.0), "held again");
    assert!(
        s.f.state().is_window_fullscreen(&game),
        "the game stays fullscreen"
    );
}

#[test]
fn the_pointer_can_be_sent_away_while_the_app_locks_it() {
    let mut s = scene("\"fullscreen\"");
    s.fullscreen();
    let surface = s.surface.clone();
    let _lock = s.f.client(s.id).lock_pointer(&surface);
    s.f.double_roundtrip(s.id);
    s.push(50.0, 0.0);
    s.assert_at(LEFT, START, "setup: the app holds the lock");

    s.send_pointer(Direction::Right);
    s.push(-300.0, 0.0);
    s.assert_at(RIGHT, (340.0, 512.0), "free on the other monitor");
    s.send_pointer(Direction::Left);
    s.push(50.0, 0.0);
    s.assert_at(LEFT, (960.0, 540.0), "locked again");
}

/// A key has given another window the focus, and the pointer comes in without a
/// motion.
#[test]
fn with_focus_follows_mouse_a_window_the_pointer_is_sent_into_takes_the_focus() {
    let mut s = scene_with("true", "", HOVER);
    let (_, _, other) = s.other("other", (1400, 200));
    s.look(LEFT, (320.0, 0.0), 1.0);
    s.look(RIGHT, (320.0, 0.0), 1.0);
    s.point_at(RIGHT, (100.0, 100.0));
    s.focus(&other);
    s.f.state().refresh_pointer_focus();
    s.assert_focus(&other, "setup: the pointer and the focus are elsewhere");

    s.send_pointer(Direction::Left);
    s.push(5.0, 0.0);
    let game = s.game.clone();
    s.assert_focus(&game, "the pointer was sent into the window");
    s.push(-FAR, 0.0);
    s.assert_at(LEFT, (180.0, 540.0), "and is held");
}
