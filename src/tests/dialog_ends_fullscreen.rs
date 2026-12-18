//! A dialog that would open hidden behind its own fullscreen app ends that
//! fullscreen, shows on its parent and takes the keyboard. A dialog holding the
//! keyboard frees the pointer its window has locked.

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::utils::{Logical, Point};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{State, XdgToplevel};

use crate::state::{StageWindow, output_state};

use super::client::{ClientId, ConstraintEvent};
use super::input_backend::{FakeDevice, key_press, key_release, pointer_to};
use super::{
    Fixture, adopt_last_configure, config, configure_count, keyboard_focus, last_configured,
    map_window, park_view, server_surface, settle, tick_until_settled, window_by_app_id,
};

type ClientSurface = wayland_client::protocol::wl_surface::WlSurface;

const OUTPUT: (u16, u16) = (1920, 1080);
const DIALOG: (u16, u16) = (400, 300);
const KEY_A: u32 = 30;

fn fullscreen_on(
    f: &mut Fixture,
    output: &Output,
    app_id: &str,
) -> (ClientId, ClientSurface, Window) {
    let id = f.add_client();
    let surface = map_window(f, id, app_id, (800, 600));
    let window = window_by_app_id(f, app_id).unwrap();
    go_fullscreen(f, output, id, &surface, &window);
    (id, surface, window)
}

fn go_fullscreen(
    f: &mut Fixture,
    output: &Output,
    id: ClientId,
    surface: &ClientSurface,
    window: &Window,
) {
    f.state().enter_fullscreen(window, Some(output.clone()));
    f.double_roundtrip(id);
    adopt_last_configure(f, id, surface);
    tick_until_settled(f);
}

fn toplevel(f: &mut Fixture, id: ClientId, surface: &ClientSurface) -> XdgToplevel {
    f.client(id).window(surface).xdg_toplevel.clone()
}

/// Map a [`DIALOG`]-sized window, a child of `parent` from its first commit.
fn open_dialog(
    f: &mut Fixture,
    id: ClientId,
    app_id: &str,
    parent: &ClientSurface,
) -> (ClientSurface, Window) {
    let parent = toplevel(f, id, parent);
    let dialog = f.client(id).create_window();
    let surface = dialog.surface.clone();
    dialog.set_app_id(app_id);
    dialog.set_parent(Some(&parent));
    dialog.commit();
    f.roundtrip(id);
    let dialog = f.client(id).window(&surface);
    dialog.set_size(DIALOG.0, DIALOG.1);
    dialog.attach_new_buffer();
    dialog.ack_last_and_commit();
    f.double_roundtrip(id);
    let window = window_by_app_id(f, app_id).unwrap();
    (surface, window)
}

fn has_keyboard(f: &mut Fixture, window: &Window) -> bool {
    keyboard_focus(f) == Some(server_surface(window))
}

fn stacked_above(f: &mut Fixture, upper: &Window, lower: &Window) -> bool {
    let stack: Vec<StageWindow> = f.state().stage.windows().cloned().collect();
    let z = |w: &Window| stack.iter().position(|e| e == w).expect("staged");
    z(upper) > z(lower)
}

/// The canvas centre of `window`'s rect at `size`.
fn centre(f: &mut Fixture, window: &Window, size: (i32, i32)) -> Point<f64, Logical> {
    let at = f.state().stage.position_of(window).unwrap();
    Point::from((
        at.x() + f64::from(size.0) / 2.0,
        at.y() + f64::from(size.1) / 2.0,
    ))
}

#[test]
fn a_dialog_of_a_fullscreen_window_ends_the_fullscreen_and_opens_on_it_with_the_keyboard() {
    let mut f = Fixture::new();
    let output = f.add_output(1, OUTPUT);
    let (id, surface, app) = fullscreen_on(&mut f, &output, "app");
    let told_before = configure_count(&mut f, id, &surface);

    let (_, dialog) = open_dialog(&mut f, id, "dialog", &surface);

    assert_eq!(f.state().fullscreen_window_on(&output), None);
    assert!(stacked_above(&mut f, &dialog, &app));
    assert!(has_keyboard(&mut f, &dialog));
    let restored = last_configured(&mut f, id, &surface);
    let at = centre(&mut f, &dialog, (DIALOG.0.into(), DIALOG.1.into()));
    assert_eq!(at, centre(&mut f, &app, restored));
    assert!(f.state().output_shows_canvas_point(&output, at));
    let told = &f.client(id).window(&surface).configures_received[told_before..];
    assert_eq!(
        told.len(),
        1,
        "one configure ends both the fullscreen and the activation"
    );
    assert!(!told[0].1.states.contains(&State::Fullscreen));
    assert!(!told[0].1.states.contains(&State::Activated));
}

#[test]
fn a_dialog_opened_while_its_window_is_still_entering_fullscreen_ends_it() {
    let mut f = Fixture::new();
    let output = f.add_output(1, OUTPUT);
    let id = f.add_client();
    let surface = map_window(&mut f, id, "app", (800, 600));
    let app = window_by_app_id(&mut f, "app").unwrap();
    f.state().enter_fullscreen(&app, Some(output.clone()));

    let (_, dialog) = open_dialog(&mut f, id, "dialog", &surface);

    assert_eq!(f.state().fullscreen_window_on(&output), None);
    assert!(has_keyboard(&mut f, &dialog));
}

#[test]
fn a_dialog_of_a_dialog_hidden_behind_the_fullscreen_app_ends_it_and_takes_the_keyboard() {
    let mut f = Fixture::new();
    let output = f.add_output(1, OUTPUT);
    let id = f.add_client();
    let surface = map_window(&mut f, id, "app", (800, 600));
    let app = window_by_app_id(&mut f, "app").unwrap();
    let (tool, _) = open_dialog(&mut f, id, "tool", &surface);
    go_fullscreen(&mut f, &output, id, &surface, &app);
    assert!(
        has_keyboard(&mut f, &app),
        "precondition: the app has the keyboard, its hidden dialog does not"
    );

    let (_, dialog) = open_dialog(&mut f, id, "dialog", &tool);

    assert_eq!(f.state().fullscreen_window_on(&output), None);
    assert!(has_keyboard(&mut f, &dialog));
}

#[test]
fn a_dialog_the_app_opens_as_it_leaves_fullscreen_itself_opens_on_its_restored_middle() {
    let mut f = Fixture::new();
    let output = f.add_output(1, OUTPUT);
    let (id, surface, app) = fullscreen_on(&mut f, &output, "app");
    f.client(id).window(&surface).unset_fullscreen();
    f.double_roundtrip(id);

    let (_, dialog) = open_dialog(&mut f, id, "dialog", &surface);

    let restored = last_configured(&mut f, id, &surface);
    assert_eq!(
        centre(&mut f, &dialog, (DIALOG.0.into(), DIALOG.1.into())),
        centre(&mut f, &app, restored)
    );
}

#[test]
fn a_dialog_stays_above_its_window_when_that_one_commits_its_restored_size() {
    let mut f = Fixture::new();
    let output = f.add_output(1, OUTPUT);
    let (id, surface, app) = fullscreen_on(&mut f, &output, "app");
    f.client(id).window(&surface).unset_fullscreen();
    f.double_roundtrip(id);
    let (_, dialog) = open_dialog(&mut f, id, "dialog", &surface);

    adopt_last_configure(&mut f, id, &surface);
    tick_until_settled(&mut f);

    assert!(stacked_above(&mut f, &dialog, &app));
}

#[test]
fn with_focus_follows_mouse_a_dialog_that_ended_the_fullscreen_keeps_the_keyboard() {
    let mut f = Fixture::with_config(config("focus_follows_mouse = true\n"));
    let output = f.add_output(1, OUTPUT);
    let id = f.add_client();
    let surface = map_window(&mut f, id, "app", (800, 600));
    let app = window_by_app_id(&mut f, "app").unwrap();
    // Fullscreen from a zoomed-out view, so the exit moves the view. The cursor
    // rests on the corner the app is restored to, clear of the dialog.
    let at = f.state().stage.position_of(&app).unwrap().to_f64();
    park_view(&mut f, at - Point::from((200.0, 200.0)), 0.8);
    f.state().user_moved_camera();
    pointer_to(&mut f, &FakeDevice::mouse(), at + Point::from((60.0, 60.0)));
    go_fullscreen(&mut f, &output, id, &surface, &app);
    f.state().refresh_pointer_focus();

    let (_, dialog) = open_dialog(&mut f, id, "dialog", &surface);
    assert!(
        has_keyboard(&mut f, &dialog),
        "precondition: the dialog took the keyboard"
    );

    adopt_last_configure(&mut f, id, &surface);
    tick_until_settled(&mut f);
    let cursor = f.state().seat.get_pointer().unwrap().current_location();
    assert_eq!(
        f.state().topmost_client_under(cursor).as_ref(),
        Some(&app),
        "precondition: the cursor rests on the app, off its dialog"
    );
    for _ in 0..3 {
        f.state().refresh_pointer_focus();
        f.double_roundtrip(id);
    }
    assert!(has_keyboard(&mut f, &dialog), "the pull took the keyboard");
}

#[test]
fn a_dialog_that_ended_the_fullscreen_out_of_the_restored_view_is_brought_into_it() {
    // Far off, and with 20 px of it in view.
    for from_app in [(6000.0, 4000.0), (1700.0, 0.0)] {
        let mut f = Fixture::new();
        let output = f.add_output(1, OUTPUT);
        let id = f.add_client();
        let surface = map_window(&mut f, id, "app", (800, 600));
        let app = window_by_app_id(&mut f, "app").unwrap();
        let (tool_surface, tool) = open_dialog(&mut f, id, "tool", &surface);
        let at = f.state().stage.position_of(&app).unwrap().to_f64();
        let tool_at = (at + Point::from(from_app)).to_i32_round::<i32>();
        f.state()
            .map_window(StageWindow::Client(tool), (tool_at.x, tool_at.y), false);
        park_view(&mut f, at - Point::from((200.0, 200.0)), 1.0);
        go_fullscreen(&mut f, &output, id, &surface, &app);

        let (_, dialog) = open_dialog(&mut f, id, "dialog", &tool_surface);

        settle(&mut f);
        assert_eq!(f.state().fullscreen_window_on(&output), None);
        assert!(has_keyboard(&mut f, &dialog));
        let at = centre(&mut f, &dialog, (DIALOG.0.into(), DIALOG.1.into()));
        assert!(
            f.state().output_shows_canvas_point(&output, at),
            "the dialog with the keyboard is out of view, at {at:?}"
        );
    }
}

/// An app fullscreen on the first monitor, and a dialog of it, the tool, on
/// the canvas the second monitor shows from `camera` at `zoom`.
fn app_with_tool_on_the_second(
    f: &mut Fixture,
    camera: (f64, f64),
    zoom: f64,
) -> (Output, ClientId, ClientSurface, Window) {
    let first = f.add_output(1, OUTPUT);
    let second = f.add_output(2, OUTPUT);
    f.state().focused_output = Some(first.clone());
    let id = f.add_client();
    let surface = map_window(f, id, "app", (800, 600));
    let app = window_by_app_id(f, "app").unwrap();
    let (tool_surface, tool) = open_dialog(f, id, "tool", &surface);
    f.state()
        .map_window(StageWindow::Client(app.clone()), (0, 0), false);
    f.state()
        .map_window(StageWindow::Client(tool.clone()), (3000, 2000), false);
    park_view(f, Point::from((0.0, 0.0)), 1.0);
    {
        let mut os = output_state(&second);
        os.camera = Point::from(camera);
        os.zoom = zoom;
    }
    go_fullscreen(f, &first, id, &surface, &app);
    (first, id, tool_surface, app)
}

#[test]
fn a_dialog_of_a_tool_on_the_other_monitor_leaves_the_fullscreen_alone() {
    let mut f = Fixture::new();
    let (first, id, tool, app) = app_with_tool_on_the_second(&mut f, (2800.0, 1800.0), 1.0);

    open_dialog(&mut f, id, "dialog", &tool);

    assert_eq!(f.state().fullscreen_window_on(&first), Some(app));
}

#[test]
fn a_dialog_of_a_tool_on_the_other_monitor_zoomed_out_over_the_fullscreen_leaves_it_alone() {
    let mut f = Fixture::new();
    let (first, id, tool, app) = app_with_tool_on_the_second(&mut f, (-500.0, -500.0), 0.3);

    open_dialog(&mut f, id, "dialog", &tool);

    assert_eq!(f.state().fullscreen_window_on(&first), Some(app));
}

#[test]
fn a_dialog_of_a_tool_pinned_on_the_other_monitor_leaves_the_fullscreen_alone() {
    let mut f = Fixture::new();
    let (first, id, tool_surface, app) = app_with_tool_on_the_second(&mut f, (2800.0, 1800.0), 1.0);
    let tool = window_by_app_id(&mut f, "tool").unwrap();
    f.state().pin_window(&tool).unwrap();
    assert_eq!(
        f.state().stage.pin_of(&tool).map(|p| p.output.clone()),
        Some(f.state().space.outputs().nth(1).unwrap().name()),
        "precondition: the tool is pinned on the second monitor"
    );

    open_dialog(&mut f, id, "dialog", &tool_surface);

    assert_eq!(f.state().fullscreen_window_on(&first), Some(app));
}

/// A game holding a persistent pointer lock, the pointer on it away from
/// where its dialogs and popups open.
fn locked_game(f: &mut Fixture) -> (ClientId, ClientSurface) {
    let id = f.add_client();
    let surface = map_window(f, id, "game", (800, 600));
    let game = window_by_app_id(f, "game").unwrap();
    settle(f);
    let at = f.state().stage.position_of(&game).unwrap().to_f64();
    pointer_to(f, &FakeDevice::mouse(), at + Point::from((700.0, 500.0)));
    f.roundtrip(id);
    f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_locked(),
        "precondition: the game holds the pointer"
    );
    (id, surface)
}

#[test]
fn a_dialog_with_the_keyboard_frees_its_games_locked_pointer_until_it_closes() {
    let mut f = Fixture::new();
    f.add_output(1, OUTPUT);
    let (id, surface) = locked_game(&mut f);

    let (dialog_surface, dialog) = open_dialog(&mut f, id, "dialog", &surface);
    assert!(
        has_keyboard(&mut f, &dialog),
        "precondition: the dialog took the keyboard"
    );
    f.state().refresh_pointer_focus();
    f.double_roundtrip(id);
    let told = f.client(id).state.constraint_events.clone();
    f.state().refresh_pointer_focus();
    f.double_roundtrip(id);
    assert!(!f.state().pointer_constraint_active());
    assert_eq!(told.last(), Some(&ConstraintEvent::Unlocked));
    assert_eq!(
        f.client(id).state.constraint_events,
        told,
        "the lock stays off, not re-armed on every turn"
    );

    f.client(id).window(&dialog_surface).destroy();
    f.double_roundtrip(id);
    f.state().refresh_pointer_focus();
    assert!(f.state().pointer_constraint_locked());
}

#[test]
fn a_popup_of_the_game_with_the_keyboard_leaves_its_lock_on() {
    let mut f = Fixture::new();
    f.add_output(1, OUTPUT);
    let (id, surface) = locked_game(&mut f);
    let popup = f.client(id).create_popup(&surface);
    let popup_surface = popup.surface.clone();
    popup.commit();
    f.roundtrip(id);
    let popup = f.client(id).popup(&popup_surface);
    popup.grab(1);
    popup.attach_new_buffer();
    popup.ack_last_and_commit();
    f.double_roundtrip(id);
    key_press(&mut f, KEY_A);
    key_release(&mut f, KEY_A);
    let on_popup =
        keyboard_focus(&mut f).is_some_and(|k| f.state().popups.find_popup(&k).is_some());
    assert!(
        on_popup,
        "precondition: the popup's grab holds the keyboard"
    );

    f.state().refresh_pointer_focus();

    assert!(f.state().pointer_constraint_locked());
}
