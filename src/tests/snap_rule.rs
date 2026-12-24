//! The window rule `snap = false`: the window "free" is dragged past the others
//! without a snap, no group takes it along or passes a push on through it, and
//! an app that grows its window doesn't move it. Its stand-in is as free as
//! the window.

use std::collections::BTreeMap;

use driftwm::config::{Action, BTN_MIDDLE};
use driftwm::desktop_entry::DesktopEntryCache;
use driftwm::session::{self, Origin, SessionEntry, SessionEnvelope};
use driftwm::window_ext::WindowExt;
use smithay::desktop::Window;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;

use crate::state::{RelaunchCommand, StageWindow, SuspendedId, configured_window_size};

use super::client::ClientId;
use super::input_backend::{
    FakeDevice, key_press, key_release, pointer_relative_motion, pointer_to, press, release,
};
use super::real::TempDir;
use super::relaunch::{begin_window, client_close, finish_window, present_token};
use super::{
    Fixture, PositionOfI32, adopt_last_configure, config, map_window, park_view, settle,
    tick_until_settled, window_by_app_id, window_position,
};

const FREE: &str = "[[window_rules]]\napp_id = \"free*\"\nsnap = false\n";

/// evdev code, the space `key_press` reports in.
const KEY_LEFTALT: u32 = 56;

type Rect = ((i32, i32), (u16, u16));

fn alt_middle_does(action: &str) -> String {
    format!("[mouse.on-window]\n\"alt+middle\" = \"{action}\"\n")
}

fn window_at(f: &mut Fixture, id: ClientId, app_id: &str, (at, size): Rect) -> ClientSurface {
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id(app_id);
    window.set_title(app_id);
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_size(size.0, size.1);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let window = StageWindow::Client(window_by_app_id(f, app_id).unwrap());
    f.state().map_window(window.clone(), at, false);
    f.state().refresh_stable_snap_rect(&window);
    surface
}

/// The canvas on screen 1:1, with `placed` on it and the first one focused.
fn canvas(toml: &str, placed: &[(&str, Rect)]) -> (Fixture, ClientId, Vec<ClientSurface>) {
    let mut f = Fixture::with_config(config(&format!("{toml}{FREE}")));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surfaces = placed
        .iter()
        .map(|&(app_id, rect)| window_at(&mut f, id, app_id, rect))
        .collect();
    focus(&mut f, placed[0].0);
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    tick_until_settled(&mut f);
    (f, id, surfaces)
}

/// `app_ids` side by side at the height 300, each 400x300 and a gap from the
/// one before.
fn row(toml: &str, app_ids: &[&str]) -> (Fixture, ClientId, Vec<ClientSurface>) {
    let placed: Vec<_> = app_ids
        .iter()
        .zip([100, 512, 924])
        .map(|(&app_id, x)| (app_id, ((x, 300), (400, 300))))
        .collect();
    canvas(toml, &placed)
}

/// The window `app_id` or its stand-in.
fn element(f: &mut Fixture, app_id: &str) -> StageWindow {
    let mut elements = f.state().stage.windows();
    elements
        .find(|w| w.app_id_or_class().as_deref() == Some(app_id))
        .cloned()
        .unwrap()
}

fn window(f: &mut Fixture, app_id: &str) -> Window {
    window_by_app_id(f, app_id).unwrap()
}

fn position(f: &mut Fixture, app_id: &str) -> Point<i32, Logical> {
    let window = window(f, app_id);
    window_position(f, &window)
}

fn focus(f: &mut Fixture, app_id: &str) {
    let window = window(f, app_id);
    f.state()
        .raise_and_focus(&window, SERIAL_COUNTER.next_serial());
}

/// Drag with `Alt` and the middle button from a point near the right edge of
/// the first window of a [`row`]. Without a key a stand-in would keep the press.
fn drag(f: &mut Fixture, by: (f64, f64)) {
    let mouse = FakeDevice::mouse();
    pointer_to(f, &mouse, Point::from((480.0, 450.0)));
    key_press(f, KEY_LEFTALT);
    press(f, &mouse, BTN_MIDDLE);
    pointer_relative_motion(f, &mouse, Point::from(by));
    release(f, &mouse, BTN_MIDDLE);
    key_release(f, KEY_LEFTALT);
}

/// Where a move or a resize by hand leaves the right edge of `first`, with
/// `second` 512 px to the right of it and the hand 6 px short of docking there.
fn dragged_beside(f: &mut Fixture, first: &str, second: &str) -> i32 {
    let there = element(f, second);
    f.state().map_window(there, (1012, 300), false);
    drag(f, (494.0, 0.0));
    let first = element(f, first);
    let width = match &first {
        StageWindow::Client(w) => configured_window_size(w).w,
        StageWindow::Suspended(s) => s.size.get().w,
    };
    f.state().stage.position_of_i32(&first).unwrap().x + width
}

const DOCKED: i32 = 1000;
const WHERE_THE_HAND_LEFT_IT: i32 = 994;

#[test]
fn a_free_window_snaps_to_nothing_by_hand_and_nothing_snaps_to_it() {
    for action in ["move-window", "resize-window"] {
        let dragged = |first: &str, second: &str| {
            let (mut f, ..) = row(&alt_middle_does(action), &[first, second]);
            dragged_beside(&mut f, first, second)
        };
        assert_eq!(dragged("a", "b"), DOCKED, "{action}");
        assert_eq!(dragged("free", "b"), WHERE_THE_HAND_LEFT_IT, "{action}");
        assert_eq!(dragged("a", "free"), WHERE_THE_HAND_LEFT_IT, "{action}");
    }
}

/// The rule only takes a window out: `true` is no exception from `[snap]`.
#[test]
fn snap_true_does_not_switch_snapping_on() {
    let toml = |enabled: bool| {
        format!(
            "{}[snap]\nenabled = {enabled}\n[[window_rules]]\napp_id = \"*\"\nsnap = true\n",
            alt_middle_does("move-window")
        )
    };
    let dragged = |enabled| {
        let (mut f, ..) = row(&toml(enabled), &["a", "b"]);
        dragged_beside(&mut f, "a", "b")
    };
    assert_eq!(dragged(true), DOCKED);
    assert_eq!(dragged(false), WHERE_THE_HAND_LEFT_IT);
}

/// Like most of a rule, it is read when the window opens.
#[test]
fn a_reload_to_snap_true_leaves_an_open_free_window_free() {
    let toml = alt_middle_does("move-window");
    let (mut f, id, _) = row(&toml, &["free", "b"]);
    f.state()
        .reload_config_from_contents(&format!("{toml}{}", FREE.replace("false", "true")));
    // Only the udev render loop drains the mode intent a reload queues.
    f.state().pending_mode_changes.clear();

    assert_eq!(dragged_beside(&mut f, "free", "b"), WHERE_THE_HAND_LEFT_IT);

    map_window(&mut f, id, "free2", (400, 300));
    let opened_after = window(&mut f, "free2");
    f.state().map_window(opened_after, (100, 300), false);
    assert_eq!(dragged_beside(&mut f, "free2", "b"), DOCKED);
}

fn dismiss_stand_ins(f: &mut Fixture) {
    let stand_ins: Vec<_> = f
        .state()
        .stage
        .windows()
        .filter_map(|w| w.suspended().map(|s| s.id))
        .collect();
    assert!(!stand_ins.is_empty(), "precondition");
    for sid in stand_ins {
        f.state().dismiss_suspended(sid);
    }
}

/// Close the window `app_id` into its stand-in.
fn suspend(f: &mut Fixture, id: ClientId, app_id: &str, surface: &ClientSurface) -> SuspendedId {
    f.state().desktop_entry_cache = Some(DesktopEntryCache::new(vec![]));
    let closing = window(f, app_id);
    RelaunchCommand::set(&closing, RelaunchCommand::new(vec!["app".into()], None));
    f.touch_all_windows();
    client_close(f, id, surface);
    element(f, app_id).suspended().unwrap().id
}

/// `"a"` dragged beside `"b"`, one of them closed into its stand-in, and the
/// config read once more with `snap = true` in the rule.
fn dragged_with_a_stand_in(rule: &str, suspended: &str) -> i32 {
    let toml = format!(
        "{}[session]\nsuspend_on_close = true\n{rule}",
        alt_middle_does("move-window")
    );
    let (mut f, id, surfaces) = row(&toml, &["a", "b"]);
    let surface = &surfaces[usize::from(suspended == "b")];
    suspend(&mut f, id, suspended, surface);
    f.state()
        .reload_config_from_contents(&toml.replace("snap = false", "snap = true"));
    f.state().pending_mode_changes.clear();

    let edge = dragged_beside(&mut f, "a", "b");
    dismiss_stand_ins(&mut f);
    edge
}

/// A stand-in has no title, so the rule is the one its window had.
#[test]
fn the_stand_in_of_a_free_window_is_free() {
    for suspended in ["a", "b"] {
        assert_eq!(dragged_with_a_stand_in("", suspended), DOCKED);
        for key in ["app_id", "title"] {
            let rule = format!("[[window_rules]]\n{key} = \"{suspended}\"\nsnap = false\n");
            assert_eq!(
                dragged_with_a_stand_in(&rule, suspended),
                WHERE_THE_HAND_LEFT_IT,
                "{suspended} by its {key}"
            );
        }
    }
}

/// Its rule is the one of the config it opened under, not the one its stand-in
/// kept.
#[test]
fn a_window_that_takes_the_place_of_a_stand_in_has_a_rule_of_its_own() {
    for (snap, edge) in [(true, DOCKED), (false, WHERE_THE_HAND_LEFT_IT)] {
        let toml = |snap| {
            format!(
                "{}[session]\nsuspend_on_close = true\n\
                 [[window_rules]]\napp_id = \"a\"\nsnap = {snap}\n",
                alt_middle_does("move-window")
            )
        };
        let (mut f, id, surfaces) = row(&toml(!snap), &["a", "b"]);
        let sid = suspend(&mut f, id, "a", &surfaces[0]);
        f.state().reload_config_from_contents(&toml(snap));
        f.state().pending_mode_changes.clear();

        f.state().relaunch_suspended(sid);
        let token = f.state().pending_relaunch_token_for_test(sid).unwrap();
        let back = begin_window(&mut f, id, "a");
        present_token(&mut f, id, &back, token);
        finish_window(&mut f, id, &back, (400, 300));
        assert!(element(&mut f, "a").client().is_some(), "precondition");

        assert_eq!(dragged_beside(&mut f, "a", "b"), edge, "snap = {snap}");
        client_close(&mut f, id, &back);
        dismiss_stand_ins(&mut f);
    }
}

/// `"a"` dragged beside `"b"`, both of them stand-ins from the session file.
fn dragged_after_a_restore(rule: &str) -> i32 {
    let record = |id, app_id: &str, x| SessionEntry {
        id,
        app_id: app_id.into(),
        desktop_id: app_id.into(),
        display_name: app_id.into(),
        position: [x, -450],
        size: [400, 300],
        origin: Origin::Explicit,
        csd: false,
        focused: false,
        relaunch_command: None,
        relaunch_label: None,
    };
    let saved = SessionEnvelope {
        version: session::VERSION,
        bookmarks: BTreeMap::new(),
        saved_at: 0,
        entries: vec![record(1, "a", 300), record(2, "b", 712)],
        outputs: BTreeMap::new(),
    };
    let dir = TempDir::new();
    let path = dir.path().join("session.json");
    session::write(&path, &saved, false).unwrap();

    let toml = format!("{}{rule}", alt_middle_does("move-window"));
    let mut f = Fixture::with_config(config(&toml));
    f.add_output(1, (1920, 1080));
    f.state().desktop_entry_cache = Some(DesktopEntryCache::new(vec![]));
    f.state().session_store.path = Some(path);
    f.state().load_session();
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);

    let edge = dragged_beside(&mut f, "a", "b");
    dismiss_stand_ins(&mut f);
    edge
}

/// The session file has no title either, so there the rule has to match without
/// one.
#[test]
fn a_restored_stand_in_is_free_by_its_app_id() {
    assert_eq!(dragged_after_a_restore(""), DOCKED);
    for free in ["a", "b"] {
        let rule = format!("[[window_rules]]\napp_id = \"{free}\"\nsnap = false\n");
        assert_eq!(dragged_after_a_restore(&rule), WHERE_THE_HAND_LEFT_IT);
        let with_a_title = format!("{rule}title = \"{free}\"\n");
        assert_eq!(dragged_after_a_restore(&with_a_title), DOCKED);
    }
}

/// How far maximizing the first of `app_ids` with its group moves the last one,
/// and how far from its place that one is once the first has closed.
fn maximized_then_closed(app_ids: &[&str]) -> (Point<i32, Logical>, Point<i32, Logical>) {
    let (mut f, id, surfaces) = row("", app_ids);
    f.skip_baseline_check();
    let last = app_ids[app_ids.len() - 1];
    let home = position(&mut f, last);

    f.state().execute_action(&Action::FitWindowSnapped);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surfaces[0]);
    settle(&mut f);
    tick_until_settled(&mut f);
    let pushed = position(&mut f, last) - home;

    f.client(id).window(&surfaces[0]).destroy();
    f.roundtrip(id);
    f.dispatch();
    (pushed, position(&mut f, last) - home)
}

#[test]
fn a_window_maximized_with_its_group_pushes_no_free_one_and_a_free_one_pushes_nobody() {
    let still = Point::from((0, 0));
    let (pushed, home) = maximized_then_closed(&["a", "b"]);
    assert!(pushed.x > 0, "precondition: {pushed:?}");
    assert_eq!(home, still);

    assert_eq!(maximized_then_closed(&["a", "free"]), (still, still));
    assert_eq!(maximized_then_closed(&["free", "b"]), (still, still));
}

/// Whether the last of a row of three goes along when the first one is moved,
/// resized and maximized with its group.
fn last_of_three_moves(middle: &str) -> [bool; 3] {
    let app_ids = ["a", middle, "c"];
    let moves_with = |action: &str| {
        let (mut f, id, surfaces) = row(&alt_middle_does(action), &app_ids);
        let home = position(&mut f, "c");
        drag(&mut f, (60.0, 40.0));
        if action == "resize-window-snapped" {
            f.double_roundtrip(id);
            adopt_last_configure(&mut f, id, &surfaces[0]);
        }
        position(&mut f, "c") != home
    };
    [
        moves_with("move-snapped-windows"),
        moves_with("resize-window-snapped"),
        maximized_then_closed(&app_ids).0.x != 0,
    ]
}

#[test]
fn a_free_window_between_two_others_keeps_them_two_groups() {
    assert_eq!(last_of_three_moves("b"), [true; 3]);
    assert_eq!(last_of_three_moves("free"), [false; 3]);
}

#[test]
fn zoom_to_fit_snapped_beside_a_free_window_shows_the_focused_one_alone() {
    let shown = |app_ids: &[&str]| {
        let (mut f, ..) = row("", app_ids);
        f.state().execute_action(&Action::ZoomToFitSnapped);
        let target = f.state().camera_target();
        assert!(target.is_some(), "precondition: {app_ids:?} fits");
        target
    };
    let alone = shown(&["a"]);
    assert_ne!(shown(&["a", "b"]), alone);
    assert_eq!(shown(&["a", "free"]), alone);
    assert_eq!(shown(&["free", "b"]), alone);
}

/// How far the first of `placed` goes when its app makes it `size`.
fn grown(placed: &[(&str, Rect)], size: (u16, u16)) -> Point<i32, Logical> {
    let (mut f, id, surfaces) = canvas("", placed);
    let before = position(&mut f, placed[0].0);
    let client = f.client(id).window(&surfaces[0]);
    client.set_size(size.0, size.1);
    client.attach_new_buffer();
    client.commit();
    f.double_roundtrip(id);
    position(&mut f, placed[0].0) - before
}

const LEFT: Rect = ((100, 300), (400, 300));
const RIGHT: Rect = ((512, 300), (400, 300));

#[test]
fn a_window_growing_over_a_free_neighbour_and_a_growing_free_one_stay() {
    let wider = |first, second| grown(&[(first, LEFT), (second, RIGHT)], (600, 300));
    let stays = Point::from((0, 0));
    assert_ne!(wider("a", "b"), stays);
    assert_eq!(wider("a", "free"), stays);
    assert_eq!(wider("free", "b"), stays);
}

/// The neighbour it is snapped to isn't covered, so the free window lying over
/// both is no reason to move.
#[test]
fn a_snapped_window_growing_under_a_free_one_stays() {
    let over_both: Rect = ((300, 400), (400, 100));
    let placed = |over| [("a", LEFT), ("b", RIGHT), (over, over_both)];
    let stays = Point::from((0, 0));
    assert_ne!(grown(&placed("c"), (400, 340)), stays);
    assert_eq!(grown(&placed("free"), (400, 340)), stays);
}

/// Every side of the neighbour is taken, so the only places left are beside the
/// windows around it.
#[test]
fn a_window_growing_over_its_neighbour_never_docks_to_a_free_one() {
    let placed = |around: [&'static str; 4]| {
        [
            ("a", LEFT),
            ("b", RIGHT),
            (around[0], ((-500, 612), (2000, 100))),
            (around[1], ((-500, 188), (2000, 100))),
            (around[2], ((924, 300), (400, 300))),
            (around[3], ((-312, 300), (400, 300))),
        ]
    };
    let stays = Point::from((0, 0));
    assert_ne!(
        grown(&placed(["below", "above", "right", "left"]), (900, 300)),
        stays
    );
    assert_eq!(
        grown(&placed(["free1", "free2", "free3", "free4"]), (900, 300)),
        stays
    );
}
