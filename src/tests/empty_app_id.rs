//! A window whose client sets no app_id, or an empty one (a browser's
//! picture-in-picture window), is listed in `state` like any other: with an
//! empty `app_id` and its title, selectable by `id`.

use std::time::{Duration, Instant};

use super::client::ClientId;
use super::real::TempDir;
use super::{Fixture, config};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response, StateInfo, WindowSelector};

const TITLE: &str = "Picture in picture";

const PIN_BY_TITLE: &str = r#"
[[window_rules]]
title = "Picture in picture"
pinned_to_screen = true
"#;

/// Map a toplevel with a title; `app_id` is declared (possibly as "") only
/// when given.
fn map_nameless(f: &mut Fixture, id: ClientId, app_id: Option<&str>) -> smithay::desktop::Window {
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    if let Some(app_id) = app_id {
        window.set_app_id(app_id);
    }
    window.set_title(TITLE);
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_size(400, 300);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    f.state()
        .stage
        .windows()
        .find_map(|w| w.client().cloned())
        .expect("the window mapped")
}

fn state(f: &mut Fixture) -> StateInfo {
    match dispatch(Request::State, f.state()) {
        Ok(Response::State(info)) => *info,
        other => panic!("expected a State reply, got {other:?}"),
    }
}

fn state_file(f: &mut Fixture, dir: &TempDir) -> String {
    f.state().state_file.dir = Some(dir.path().to_path_buf());
    f.state().state_file.last_write = Instant::now() - Duration::from_secs(1);
    f.state().write_state_file_if_dirty();
    std::fs::read_to_string(dir.path().join("state")).expect("state file")
}

fn fixture(rules: &str) -> Fixture {
    let mut f = Fixture::with_config(config(rules));
    f.add_output(1, (1920, 1080));
    f
}

#[test]
fn a_window_with_an_empty_app_id_is_listed_with_its_title() {
    let mut f = fixture("");
    let id = f.add_client();
    map_nameless(&mut f, id, Some(""));

    let windows = state(&mut f).windows;

    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].app_id, "");
    assert_eq!(windows[0].title, TITLE);
}

#[test]
fn a_window_that_never_set_an_app_id_is_listed() {
    let mut f = fixture("");
    let id = f.add_client();
    map_nameless(&mut f, id, None);

    let windows = state(&mut f).windows;

    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].app_id, "");
    assert_eq!(windows[0].title, TITLE);
}

#[test]
fn the_listed_id_selects_the_window() {
    let mut f = fixture("");
    let id = f.add_client();
    let window = map_nameless(&mut f, id, Some(""));
    let listed = state(&mut f).windows[0].id;

    let reply = dispatch(Request::Focus(Some(WindowSelector::Id(listed))), f.state());

    assert!(
        matches!(reply, Ok(Response::Focused(Some(_)))),
        "expected a Focused reply, got {reply:?}"
    );
    assert_eq!(f.state().focused_window(), Some(window));
}

#[test]
fn a_pinned_window_with_an_empty_app_id_is_listed() {
    let mut f = fixture(PIN_BY_TITLE);
    let id = f.add_client();
    map_nameless(&mut f, id, Some(""));
    let dir = TempDir::new();
    // The writer's camera baseline outlives the scenario by design.
    f.skip_baseline_check();

    let (fullscreen, pinned) = f.state().screen_space_inventory();
    let file = state_file(&mut f, &dir);

    assert!(fullscreen.is_empty());
    assert_eq!(pinned.len(), 1, "precondition: the rule pinned it");
    assert_eq!(
        (pinned[0].app_id.as_str(), pinned[0].title.as_str()),
        ("", TITLE)
    );
    let line = file
        .lines()
        .find(|l| l.starts_with("outputs.HEADLESS-1.pinned="))
        .unwrap_or_else(|| panic!("no pinned line in {file:?}"));
    assert!(
        line.contains(r#""app_id":"""#) && line.contains(TITLE),
        "{line}"
    );
}

#[test]
fn a_fullscreen_window_with_an_empty_app_id_is_listed() {
    let mut f = fixture("");
    let output = f.state().active_output().unwrap();
    let id = f.add_client();
    let window = map_nameless(&mut f, id, Some(""));
    f.state().enter_fullscreen(&window, Some(output));
    let dir = TempDir::new();
    // The writer's camera baseline outlives the scenario by design.
    f.skip_baseline_check();

    let (fullscreen, pinned) = f.state().screen_space_inventory();
    let file = state_file(&mut f, &dir);

    assert!(pinned.is_empty());
    assert_eq!(fullscreen.len(), 1, "precondition: it is fullscreen");
    assert_eq!(
        (fullscreen[0].app_id.as_str(), fullscreen[0].title.as_str()),
        ("", TITLE)
    );
    let line = file
        .lines()
        .find(|l| l.starts_with("outputs.HEADLESS-1.fullscreen="))
        .unwrap_or_else(|| panic!("no fullscreen line in {file:?}"));
    assert!(
        line.contains(r#""app_id":"""#) && line.contains(TITLE),
        "{line}"
    );
}
