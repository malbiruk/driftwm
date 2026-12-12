//! `restore_windows = "relaunch"`: the stand-ins of windows open at the last
//! save relaunch once the session starts, one window of an app at a time so each
//! lands back in its own slot, while stand-ins made on purpose wait for the user.

use std::time::{Duration, Instant};

use driftwm::config::{Action, Config, RestoreWindows};
use driftwm::session::{self, Origin, SessionEntry, SessionEnvelope};
use driftwm::stage::ElementId;
use driftwm::window_ext::WindowExt;
use smithay::desktop::Window;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};

use crate::state::{FocusTarget, SuspendedId};

use super::input_backend::{key_press, key_release};
use super::real::TempDir;
use super::relaunch::{begin_window, client_close, finish_window, inject_cache, present_token};
use super::{
    Fixture, PositionOfI32, adopt_last_configure, keyboard_focus, map_window, server_surface,
    settle, window_by_app_id,
};

const RELAUNCH: &str = r#""relaunch""#;

/// How long a slow app takes to map its window: past the match by app id a hand
/// relaunch gets, well inside the time any relaunch stays pending.
const SLOW_START: Duration = Duration::from_secs(10);

/// `[session] restore_windows = {restore}` (a TOML value) plus `rules`, which
/// must load without a warning: a dropped line would leave the scenario testing
/// the default.
fn config(restore: &str, rules: &str) -> Config {
    let toml = format!("[session]\nrestore_windows = {restore}\n{rules}");
    let (config, warnings) = Config::from_toml_collect(&toml).unwrap();
    assert!(
        warnings.is_empty(),
        "the config must load whole: {warnings:?}"
    );
    config
}

/// A window rule giving `app_id` its own `restore_windows`.
fn rule(app_id: &str, restore: &str) -> String {
    format!("[[window_rules]]\napp_id = \"{app_id}\"\nrestore_windows = {restore}\n")
}

/// A saved window of `app`, whose `desktop_id` is the stem `inject_cache`
/// resolves.
fn record(app: &str, origin: Origin) -> SessionEntry {
    SessionEntry {
        id: 0,
        app_id: app.to_string(),
        desktop_id: app.to_string(),
        display_name: app.to_string(),
        position: [0, 0],
        size: [400, 300],
        origin,
        csd: false,
        focused: false,
        relaunch_command: None,
        relaunch_label: None,
    }
}

/// A window of `app` open at the last save that relaunches with `argv`.
fn record_with_command(app: &str, argv: &[&str]) -> SessionEntry {
    SessionEntry {
        relaunch_command: Some(argv.iter().map(|word| word.to_string()).collect()),
        ..record(app, Origin::Quit)
    }
}

/// Write `entries` as the session file in `dir` and restore it the way startup
/// does before its first event-loop turn: load, then hand the focus back.
fn restore(f: &mut Fixture, dir: &TempDir, entries: Vec<SessionEntry>) {
    let path = dir.path().join("session.json");
    let entries = entries
        .into_iter()
        .zip(1..)
        .map(|(entry, id)| SessionEntry { id, ..entry })
        .collect();
    let envelope = SessionEnvelope {
        entries,
        ..SessionEnvelope::empty()
    };
    session::write(&path, &envelope, false).unwrap();
    f.state().session_store.path = Some(path);
    f.state().load_session();
    f.state().apply_restored_focus();
}

/// The stand-ins on the stage, bottom to top.
fn stand_ins(f: &mut Fixture) -> Vec<SuspendedId> {
    f.state()
        .stage
        .windows()
        .filter_map(|w| w.suspended().map(|s| s.id))
        .collect()
}

/// The one stand-in of `app`.
fn stand_in_of(f: &mut Fixture, app: &str) -> SuspendedId {
    let ids: Vec<SuspendedId> = f
        .state()
        .stage
        .windows()
        .filter_map(|w| w.suspended())
        .filter(|s| s.identity.app_id == app)
        .map(|s| s.id)
        .collect();
    assert_eq!(ids.len(), 1, "one stand-in of {app}");
    ids[0]
}

/// The stand-ins with a relaunch in flight, bottom to top.
fn launching(f: &mut Fixture) -> Vec<SuspendedId> {
    stand_ins(f)
        .into_iter()
        .filter(|&id| f.state().is_suspended_launching(id))
        .collect()
}

/// The commands relaunched since the last call.
fn spawned(f: &mut Fixture) -> Vec<String> {
    f.state()
        .take_relaunch_spawns_for_test()
        .into_iter()
        .map(|(command, _)| command)
        .collect()
}

fn sorted(mut commands: Vec<String>) -> Vec<String> {
    commands.sort();
    commands
}

/// Dismiss every stand-in, ending each relaunch in flight with it.
fn dismiss_all(f: &mut Fixture) {
    for id in stand_ins(f) {
        f.state().dismiss_suspended(id);
    }
}

/// Where each stand-in sits: its id, `ElementId` and canvas position.
fn slots(f: &mut Fixture) -> Vec<(SuspendedId, ElementId, Point<i32, Logical>)> {
    let stage = &f.state().stage;
    stage
        .windows()
        .filter_map(|w| {
            let s = w.suspended()?;
            Some((s.id, stage.id_of(w)?, stage.position_of_i32(w)?))
        })
        .collect()
}

/// The canvas position of the live window holding `eid`, if one holds it.
fn client_at(f: &mut Fixture, eid: ElementId) -> Option<Point<i32, Logical>> {
    let stage = &f.state().stage;
    stage
        .windows()
        .filter(|w| w.client().is_some())
        .find(|w| stage.id_of(*w) == Some(eid))
        .and_then(|w| stage.position_of_i32(w))
}

/// Under "relaunch", every window open at the last save relaunches once when
/// the session starts, and a stand-in the user made on purpose keeps waiting
/// for them.
#[test]
fn relaunch_launches_each_window_open_at_the_last_save_once() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha", "beta", "gamma"]);
    restore(
        &mut f,
        &session_dir,
        vec![
            record("alpha", Origin::Quit),
            record("beta", Origin::Quit),
            record("gamma", Origin::Explicit),
        ],
    );

    f.state().start_restored_relaunches();
    assert_eq!(sorted(spawned(&mut f)), ["'alpha'", "'beta'"]);
    let gamma = stand_in_of(&mut f, "gamma");
    assert!(
        !f.state().is_suspended_launching(gamma),
        "a stand-in made on purpose stays dormant"
    );

    f.state().start_restored_relaunches();
    assert!(
        spawned(&mut f).is_empty(),
        "a second start launches nothing again"
    );

    dismiss_all(&mut f);
}

/// A rule `restore_windows = true` keeps one app's stand-ins dormant under a
/// session-wide "relaunch", so an app that restores its own windows can opt out.
#[test]
fn a_rule_holds_one_app_back_from_a_session_wide_relaunch() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, &rule("beta", "true")));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha", "beta"]);
    restore(
        &mut f,
        &session_dir,
        vec![record("alpha", Origin::Quit), record("beta", Origin::Quit)],
    );

    f.state().start_restored_relaunches();
    assert_eq!(spawned(&mut f), ["'alpha'"]);
    let beta = stand_in_of(&mut f, "beta");
    assert!(
        !f.state().is_suspended_launching(beta),
        "the app the rule holds back comes back as a dormant stand-in"
    );

    dismiss_all(&mut f);
}

#[test]
fn a_rule_relaunches_one_app_when_the_session_keeps_stand_ins() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config("true", &rule("beta", RELAUNCH)));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha", "beta"]);
    restore(
        &mut f,
        &session_dir,
        vec![record("alpha", Origin::Quit), record("beta", Origin::Quit)],
    );

    f.state().start_restored_relaunches();
    assert_eq!(spawned(&mut f), ["'beta'"]);
    let alpha = stand_in_of(&mut f, "alpha");
    assert!(!f.state().is_suspended_launching(alpha));

    dismiss_all(&mut f);
}

/// Three windows of one app at three different rects.
fn three_windows_of_one_app() -> Vec<SessionEntry> {
    [
        ([-600, 200], [400, 300]),
        ([0, -150], [500, 350]),
        ([600, 250], [300, 250]),
    ]
    .into_iter()
    .map(|(position, size)| SessionEntry {
        position,
        size,
        ..record("alpha", Origin::Quit)
    })
    .collect()
}

/// Relaunch three windows of one app and bring each back as the app would,
/// checking it took its own stand-in's slot before the next one starts.
/// `token_first` shows the activation token before the window's first sized
/// commit, else after it.
fn assert_each_window_of_an_app_lands_in_its_own_slot(token_first: bool) {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(&mut f, &session_dir, three_windows_of_one_app());
    let slots = slots(&mut f);
    assert_eq!(slots.len(), 3);

    f.state().start_restored_relaunches();
    let mut windows = Vec::new();
    for _ in &slots {
        let launching = launching(&mut f);
        assert_eq!(
            launching.len(),
            1,
            "one window of the app relaunches at a time"
        );
        let sid = launching[0];
        let (_, eid, pos) = *slots.iter().find(|(id, ..)| *id == sid).unwrap();
        let token = f.state().pending_relaunch_token_for_test(sid).unwrap();

        let cid = f.add_client();
        let surface = if token_first {
            let surface = begin_window(&mut f, cid, "alpha");
            present_token(&mut f, cid, &surface, token);
            finish_window(&mut f, cid, &surface, (300, 200));
            surface
        } else {
            let surface = map_window(&mut f, cid, "alpha", (300, 200));
            present_token(&mut f, cid, &surface, token);
            surface
        };
        windows.push((cid, surface));

        assert_eq!(
            client_at(&mut f, eid),
            Some(pos),
            "the window took its own stand-in's slot"
        );
    }

    for &(_, eid, pos) in &slots {
        assert_eq!(
            client_at(&mut f, eid),
            Some(pos),
            "no later window moved an earlier one out of its slot"
        );
    }
    assert!(stand_ins(&mut f).is_empty());
    assert_eq!(spawned(&mut f).len(), 3, "each stand-in launched once");

    f.touch_all_windows();
    for (cid, surface) in windows {
        client_close(&mut f, cid, &surface);
    }
}

#[test]
fn windows_of_one_app_showing_the_token_first_each_land_in_their_own_slot() {
    assert_each_window_of_an_app_lands_in_its_own_slot(true);
}

/// The same holds for an app that shows its token only after its first frame:
/// with one relaunch of the app in flight, matching by app id cannot pick
/// another window's slot.
#[test]
fn windows_of_one_app_showing_the_token_late_each_land_in_their_own_slot() {
    assert_each_window_of_an_app_lands_in_its_own_slot(false);
}

#[test]
fn a_timed_out_relaunch_lets_the_next_stand_in_of_its_app_start() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(
        &mut f,
        &session_dir,
        vec![record("alpha", Origin::Quit), record("alpha", Origin::Quit)],
    );

    f.state().start_restored_relaunches();
    let first = launching(&mut f);
    assert_eq!(first.len(), 1);
    let next = stand_ins(&mut f)
        .into_iter()
        .find(|id| *id != first[0])
        .unwrap();

    f.state()
        .sweep_pending_relaunches(Instant::now() + Duration::from_secs(31));
    assert_eq!(launching(&mut f), [next]);
    assert_eq!(
        stand_ins(&mut f).len(),
        2,
        "the timed-out stand-in stays, dormant"
    );

    dismiss_all(&mut f);
}

#[test]
fn a_stand_in_with_nothing_to_launch_does_not_hold_back_its_app() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &[]);
    restore(
        &mut f,
        &session_dir,
        vec![
            record("gamma", Origin::Quit),
            record_with_command("gamma", &["gamma", "--two"]),
        ],
    );
    let [unknown, known] = stand_ins(&mut f)[..] else {
        panic!("both windows come back as stand-ins");
    };

    f.state().start_restored_relaunches();
    assert_eq!(spawned(&mut f), ["'gamma' '--two'"]);
    assert_eq!(launching(&mut f), [known]);
    assert!(
        f.state().find_suspended(unknown).is_some(),
        "the stand-in with nothing to launch stays on the canvas"
    );

    dismiss_all(&mut f);
}

#[test]
fn dismissing_a_launching_stand_in_starts_the_next_of_its_app() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(
        &mut f,
        &session_dir,
        vec![record("alpha", Origin::Quit), record("alpha", Origin::Quit)],
    );

    f.state().start_restored_relaunches();
    let first = launching(&mut f);
    assert_eq!(first.len(), 1);
    let next = stand_ins(&mut f)
        .into_iter()
        .find(|id| *id != first[0])
        .unwrap();

    f.state().dismiss_suspended(first[0]);
    assert_eq!(launching(&mut f), [next]);

    dismiss_all(&mut f);
}

#[test]
fn a_queued_stand_in_relaunched_by_hand_is_not_launched_again_by_the_queue() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &[]);
    restore(
        &mut f,
        &session_dir,
        vec![
            record_with_command("alpha", &["alpha", "--a"]),
            record_with_command("alpha", &["alpha", "--b"]),
            record_with_command("alpha", &["alpha", "--c"]),
        ],
    );
    let [a, b, c] = stand_ins(&mut f)[..] else {
        panic!("three stand-ins come back");
    };
    let mut commands = Vec::new();

    f.state().start_restored_relaunches();
    assert_eq!(launching(&mut f), [a]);
    assert!(f.state().relaunch_suspended(c));
    commands.extend(spawned(&mut f));

    // Both relaunches end without a window.
    f.state()
        .sweep_pending_relaunches(Instant::now() + Duration::from_secs(31));
    assert_eq!(launching(&mut f), [b], "the stand-in still waiting starts");
    f.state().dismiss_suspended(b);
    commands.extend(spawned(&mut f));

    assert_eq!(
        commands
            .iter()
            .filter(|command| *command == "'alpha' '--c'")
            .count(),
        1,
        "the hand relaunch was the stand-in's only launch: {commands:?}"
    );

    dismiss_all(&mut f);
}

/// Windows relaunched at session start come back into their stand-ins' slots
/// without moving the camera, and only the one that held the focus at the last
/// save takes the keyboard: the session resumes as it was left.
#[test]
fn start_up_adoptions_keep_the_camera_and_only_the_focused_window_takes_focus() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha", "beta"]);
    restore(
        &mut f,
        &session_dir,
        vec![
            SessionEntry {
                position: [-300, 0],
                focused: true,
                ..record("alpha", Origin::Quit)
            },
            SessionEntry {
                position: [300, 0],
                ..record("beta", Origin::Quit)
            },
        ],
    );
    let alpha = stand_in_of(&mut f, "alpha");
    let beta = stand_in_of(&mut f, "beta");
    assert_eq!(
        f.state().gated_suspended_focus(),
        Some(alpha),
        "precondition: the focused window's stand-in holds the focus"
    );
    settle(&mut f);
    let view = (f.state().camera(), f.state().zoom());

    f.state().start_restored_relaunches();

    let beta_token = f.state().pending_relaunch_token_for_test(beta).unwrap();
    let beta_client = f.add_client();
    let beta_surface = begin_window(&mut f, beta_client, "beta");
    present_token(&mut f, beta_client, &beta_surface, beta_token);
    finish_window(&mut f, beta_client, &beta_surface, (300, 200));
    let beta_window = window_by_app_id(&mut f, "beta").expect("beta took its slot");
    assert_ne!(
        keyboard_focus(&mut f),
        Some(server_surface(&beta_window)),
        "a window that did not hold the focus does not take it"
    );

    let alpha_token = f.state().pending_relaunch_token_for_test(alpha).unwrap();
    let alpha_client = f.add_client();
    let alpha_surface = begin_window(&mut f, alpha_client, "alpha");
    present_token(&mut f, alpha_client, &alpha_surface, alpha_token);
    finish_window(&mut f, alpha_client, &alpha_surface, (300, 200));
    let alpha_window = window_by_app_id(&mut f, "alpha").expect("alpha took its slot");
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&alpha_window)),
        "the window that held the focus at the last save takes it back"
    );

    settle(&mut f);
    assert_eq!(
        (f.state().camera(), f.state().zoom()),
        view,
        "the camera stays where the session left it"
    );

    f.touch_all_windows();
    client_close(&mut f, beta_client, &beta_surface);
    client_close(&mut f, alpha_client, &alpha_surface);
}

#[test]
fn stand_ins_restored_under_true_do_not_launch_at_start() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config("true", ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha", "beta"]);
    restore(
        &mut f,
        &session_dir,
        vec![record("alpha", Origin::Quit), record("beta", Origin::Quit)],
    );

    f.state().start_restored_relaunches();
    assert!(spawned(&mut f).is_empty());
    assert!(launching(&mut f).is_empty());

    dismiss_all(&mut f);
}

#[test]
fn a_reload_to_relaunch_after_the_start_launches_nothing() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config("true", ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(&mut f, &session_dir, vec![record("alpha", Origin::Quit)]);
    f.state().start_restored_relaunches();

    f.state()
        .reload_config_from_contents(&format!("[session]\nrestore_windows = {RELAUNCH}\n"));
    assert_eq!(
        f.state().config.session.restore_windows,
        RestoreWindows::Relaunch,
        "precondition: the reload took"
    );
    f.state().start_restored_relaunches();

    assert!(spawned(&mut f).is_empty());
    assert!(launching(&mut f).is_empty());

    dismiss_all(&mut f);
    // The headless fixture has no backend to drain a queued mode intent.
    f.state().pending_mode_changes.clear();
}

#[test]
fn a_stand_in_suspended_mid_session_is_not_relaunched_by_a_later_start() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(&mut f, &session_dir, Vec::new());
    f.state().start_restored_relaunches();

    let cid = f.add_client();
    let surface = map_window(&mut f, cid, "alpha", (400, 300));
    let window = window_by_app_id(&mut f, "alpha").unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    f.state()
        .set_window_focus(Some(FocusTarget(server_surface(&window))), serial);
    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, cid, &surface);
    let suspended = stand_in_of(&mut f, "alpha");

    f.state().start_restored_relaunches();
    assert!(spawned(&mut f).is_empty());
    assert!(!f.state().is_suspended_launching(suspended));

    dismiss_all(&mut f);
}

fn client_in(f: &mut Fixture, eid: ElementId) -> Option<Window> {
    f.state()
        .stage
        .window_by_id(eid)
        .and_then(|w| w.client())
        .cloned()
}

/// A window brought back by a start-up relaunch takes its stand-in's slot even
/// when a slow app maps it without its token: the match by app id lasts as long
/// as the launch does.
#[test]
fn a_slow_window_of_a_start_up_relaunch_still_takes_its_slot() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(&mut f, &session_dir, vec![record("alpha", Origin::Quit)]);
    let [(sid, eid, pos)] = slots(&mut f)[..] else {
        panic!("the window comes back as one stand-in");
    };

    f.state().start_restored_relaunches();
    f.state().age_pending_relaunch_for_test(sid, SLOW_START);
    let cid = f.add_client();
    let surface = map_window(&mut f, cid, "alpha", (300, 200));

    assert_eq!(
        client_at(&mut f, eid),
        Some(pos),
        "the window took its stand-in's slot"
    );
    assert!(stand_ins(&mut f).is_empty(), "the stand-in was adopted");

    f.touch_all_windows();
    client_close(&mut f, cid, &surface);
}

/// A relaunch started by hand keeps the short match by app id: a token-less
/// window of the app that maps well after it opens as a new window, and the
/// stand-in keeps waiting for its launch.
#[test]
fn a_slow_window_of_a_hand_relaunch_opens_as_a_new_window() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config("true", ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(&mut f, &session_dir, vec![record("alpha", Origin::Quit)]);
    let [(sid, eid, _)] = slots(&mut f)[..] else {
        panic!("the window comes back as one stand-in");
    };

    assert!(f.state().relaunch_suspended(sid));
    f.state().age_pending_relaunch_for_test(sid, SLOW_START);
    let cid = f.add_client();
    let surface = map_window(&mut f, cid, "alpha", (300, 200));

    assert_eq!(
        client_at(&mut f, eid),
        None,
        "the window did not take the stand-in's slot"
    );
    assert_eq!(
        launching(&mut f),
        [sid],
        "the stand-in still waits for its launch"
    );

    dismiss_all(&mut f);
    client_close(&mut f, cid, &surface);
}

/// A stand-in the user relaunches by hand while it waits in the start-up queue
/// gets the hand relaunch's short match, not the start-up one.
#[test]
fn a_queued_stand_in_relaunched_by_hand_keeps_the_short_match() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(
        &mut f,
        &session_dir,
        vec![record("alpha", Origin::Quit), record("alpha", Origin::Quit)],
    );
    let [(a, ..), (b, b_slot, _)] = slots(&mut f)[..] else {
        panic!("two stand-ins come back");
    };

    f.state().start_restored_relaunches();
    assert_eq!(launching(&mut f), [a], "precondition: b waits in the queue");
    assert!(f.state().relaunch_suspended(b));
    // Leaves the hand relaunch the only one a window of the app can match.
    f.state().dismiss_suspended(a);
    assert_eq!(
        launching(&mut f),
        [b],
        "precondition: the queue starts nothing in a's place"
    );
    f.state().age_pending_relaunch_for_test(b, SLOW_START);
    let cid = f.add_client();
    let surface = map_window(&mut f, cid, "alpha", (300, 200));

    assert_eq!(
        client_at(&mut f, b_slot),
        None,
        "the window did not take the stand-in's slot"
    );

    dismiss_all(&mut f);
    client_close(&mut f, cid, &surface);
}

/// An app that starts slowly and ignores its token comes back once, not twice:
/// its window takes the stand-in's place, so the next save records that one
/// window, at the rect it was saved at.
#[test]
fn a_slow_token_less_relaunch_saves_one_window_where_it_was() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(
        &mut f,
        &session_dir,
        vec![SessionEntry {
            position: [700, -250],
            size: [500, 350],
            // The fixture's clients draw their own decorations, so a CSD record
            // is one the adopted window can save back unchanged.
            csd: true,
            ..record("alpha", Origin::Quit)
        }],
    );
    let [(sid, ..)] = slots(&mut f)[..] else {
        panic!("the window comes back as one stand-in");
    };

    f.state().start_restored_relaunches();
    f.state().age_pending_relaunch_for_test(sid, SLOW_START);
    let cid = f.add_client();
    let surface = map_window(&mut f, cid, "alpha", (300, 200));
    // Draw at the slot's size, as the app answers the adopt's configure.
    adopt_last_configure(&mut f, cid, &surface);
    assert!(
        stand_ins(&mut f).is_empty(),
        "the window took the stand-in's place"
    );
    f.state().session_store_write_now();

    let saved = session::read(&session_dir.path().join("session.json"));
    let records: Vec<_> = saved
        .entries
        .iter()
        .map(|e| (e.app_id.as_str(), e.origin, e.position, e.size))
        .collect();
    assert_eq!(
        records,
        [("alpha", Origin::Quit, [700, -250], [500, 350])],
        "one window of the app, where it was saved"
    );

    f.touch_all_windows();
    client_close(&mut f, cid, &surface);
}

/// Three windows of one app that starts slowly and ignores its token each land
/// in their own slot, in the order they were saved: with one launch of the app
/// at a time, the match by app id has one stand-in to pick.
#[test]
fn three_slow_windows_of_one_app_each_land_in_their_own_slot() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(&mut f, &session_dir, three_windows_of_one_app());
    let slots = slots(&mut f);
    assert_eq!(slots.len(), 3);

    f.state().start_restored_relaunches();
    let mut windows = Vec::new();
    for &(sid, eid, pos) in &slots {
        assert_eq!(
            launching(&mut f),
            [sid],
            "the next stand-in in saved order relaunches, alone"
        );
        f.state().age_pending_relaunch_for_test(sid, SLOW_START);
        let cid = f.add_client();
        windows.push((cid, map_window(&mut f, cid, "alpha", (300, 200))));
        assert_eq!(
            client_at(&mut f, eid),
            Some(pos),
            "the window took its own stand-in's slot"
        );
    }

    for &(_, eid, pos) in &slots {
        assert_eq!(
            client_at(&mut f, eid),
            Some(pos),
            "no later window moved an earlier one out of its slot"
        );
    }
    assert!(stand_ins(&mut f).is_empty());
    assert_eq!(spawned(&mut f).len(), 3, "each stand-in launched once");

    f.touch_all_windows();
    for (cid, surface) in windows {
        client_close(&mut f, cid, &surface);
    }
}

/// Restore one `alpha` window under a rule giving the app `rule`, and let a slow
/// app map its token-less window during the start-up relaunch. The match by app
/// id outranks a pin or fullscreen rule, so the window takes its stand-in's
/// slot; `check` asks what the rule left of it.
fn assert_a_slow_window_under_a_rule_takes_its_slot(rule: &str, check: fn(&mut Fixture, &Window)) {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let rules = format!("[[window_rules]]\napp_id = \"alpha\"\n{rule}\n");
    let mut f = Fixture::with_config(config(RELAUNCH, &rules));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(&mut f, &session_dir, vec![record("alpha", Origin::Quit)]);
    let [(sid, eid, pos)] = slots(&mut f)[..] else {
        panic!("the window comes back as one stand-in");
    };

    f.state().start_restored_relaunches();
    f.state().age_pending_relaunch_for_test(sid, SLOW_START);
    let cid = f.add_client();
    let surface = map_window(&mut f, cid, "alpha", (300, 200));

    assert_eq!(
        client_at(&mut f, eid),
        Some(pos),
        "the window took its stand-in's slot"
    );
    assert!(stand_ins(&mut f).is_empty(), "the stand-in was adopted");
    let window = client_in(&mut f, eid).unwrap();
    check(&mut f, &window);

    f.touch_all_windows();
    client_close(&mut f, cid, &surface);
}

#[test]
fn a_slow_window_under_a_pin_rule_takes_its_slot_unpinned() {
    assert_a_slow_window_under_a_rule_takes_its_slot("pinned_to_screen = true", |f, window| {
        assert!(!f.state().is_pinned(window));
    });
}

#[test]
fn a_slow_window_under_a_fullscreen_rule_takes_its_slot_windowed() {
    assert_a_slow_window_under_a_rule_takes_its_slot("fullscreen = true", |f, window| {
        assert!(!f.state().is_window_fullscreen(window));
    });
}

/// Makes the app's window titled `clock` a widget, and only that one.
const CLOCK_WIDGET_RULE: &str =
    "[[window_rules]]\napp_id = \"alpha\"\ntitle = \"clock\"\nwidget = true\n";

/// A widget is never the window a start-up relaunch is waiting for: one the app
/// shows token-less while its relaunch is still starting opens as a widget and
/// leaves the slot to the app's next ordinary window.
#[test]
fn a_widget_opened_during_a_slow_start_up_relaunch_leaves_the_slot_to_the_apps_next_window() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, CLOCK_WIDGET_RULE));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(&mut f, &session_dir, vec![record("alpha", Origin::Quit)]);
    let [(sid, eid, pos)] = slots(&mut f)[..] else {
        panic!("the window comes back as one stand-in");
    };

    f.state().start_restored_relaunches();
    f.state().age_pending_relaunch_for_test(sid, SLOW_START);
    let widget_client = f.add_client();
    let widget = f.client(widget_client).create_window();
    let widget_surface = widget.surface.clone();
    widget.set_app_id("alpha");
    widget.set_title("clock");
    widget.commit();
    f.roundtrip(widget_client);
    finish_window(&mut f, widget_client, &widget_surface, (300, 200));

    assert_eq!(
        client_at(&mut f, eid),
        None,
        "the widget did not take the stand-in's slot"
    );
    assert!(
        f.state()
            .stage
            .windows()
            .filter_map(|w| w.client())
            .any(|w| w.is_widget()),
        "it opened as a widget"
    );
    assert_eq!(
        launching(&mut f),
        [sid],
        "the relaunch still waits for its window"
    );

    let cid = f.add_client();
    let surface = map_window(&mut f, cid, "alpha", (300, 200));
    assert_eq!(
        client_at(&mut f, eid),
        Some(pos),
        "the app's next ordinary window took the slot"
    );
    assert!(
        launching(&mut f).is_empty() && stand_ins(&mut f).is_empty(),
        "that ended the relaunch"
    );

    f.touch_all_windows();
    client_close(&mut f, cid, &surface);
    client_close(&mut f, widget_client, &widget_surface);
}

/// A widget that presents its relaunch's token at first commit takes that
/// stand-in's slot: the token names the launch, so it outranks the widget rule.
#[test]
fn a_widget_presenting_its_relaunchs_token_takes_its_slot() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, CLOCK_WIDGET_RULE));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(&mut f, &session_dir, vec![record("alpha", Origin::Quit)]);
    let [(sid, eid, pos)] = slots(&mut f)[..] else {
        panic!("the window comes back as one stand-in");
    };

    f.state().start_restored_relaunches();
    f.state().age_pending_relaunch_for_test(sid, SLOW_START);
    let token = f.state().pending_relaunch_token_for_test(sid).unwrap();
    let cid = f.add_client();
    let widget = f.client(cid).create_window();
    let surface = widget.surface.clone();
    widget.set_app_id("alpha");
    widget.set_title("clock");
    widget.commit();
    f.roundtrip(cid);
    present_token(&mut f, cid, &surface, token);
    finish_window(&mut f, cid, &surface, (300, 200));

    assert_eq!(
        client_at(&mut f, eid),
        Some(pos),
        "the widget took the slot its token names"
    );
    assert!(
        client_in(&mut f, eid).unwrap().is_widget(),
        "it is still a widget"
    );
    assert!(
        launching(&mut f).is_empty() && stand_ins(&mut f).is_empty(),
        "the adopt ended the relaunch"
    );

    client_close(&mut f, cid, &surface);
}

/// A dialog is never the window a start-up relaunch is waiting for: one that the
/// first relaunched window opens while its app's next relaunch is still starting
/// leaves that stand-in's slot to the app's next ordinary window.
#[test]
fn a_dialog_opened_during_a_slow_start_up_relaunch_leaves_the_slot_to_the_apps_next_window() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(
        &mut f,
        &session_dir,
        vec![
            SessionEntry {
                position: [-500, 0],
                ..record("alpha", Origin::Quit)
            },
            SessionEntry {
                position: [500, 0],
                ..record("alpha", Origin::Quit)
            },
        ],
    );
    let [(_, first_slot, first_pos), (next, next_slot, next_pos)] = slots(&mut f)[..] else {
        panic!("two stand-ins come back");
    };

    f.state().start_restored_relaunches();
    let cid = f.add_client();
    let parent = map_window(&mut f, cid, "alpha", (300, 200));
    assert_eq!(
        client_at(&mut f, first_slot),
        Some(first_pos),
        "precondition: the first window took its slot"
    );
    assert_eq!(
        launching(&mut f),
        [next],
        "precondition: the next window's relaunch started"
    );
    f.state().age_pending_relaunch_for_test(next, SLOW_START);

    // A toplevel's parent must be a toplevel of its own client.
    let parent_toplevel = f.client(cid).window(&parent).xdg_toplevel.clone();
    let dialog = f.client(cid).create_window();
    let dialog_surface = dialog.surface.clone();
    dialog.set_app_id("alpha");
    dialog.set_parent(Some(&parent_toplevel));
    dialog.commit();
    f.roundtrip(cid);
    finish_window(&mut f, cid, &dialog_surface, (300, 200));

    assert_eq!(
        client_at(&mut f, next_slot),
        None,
        "the dialog did not take the next stand-in's slot"
    );
    assert!(
        f.state()
            .stage
            .windows()
            .filter_map(|w| w.client())
            .any(|w| w.parent_surface().is_some()),
        "it is still the first window's dialog"
    );
    assert_eq!(
        (launching(&mut f), slots(&mut f).len()),
        (vec![next], 1),
        "the next window's relaunch still waits"
    );

    let next_client = f.add_client();
    let next_surface = map_window(&mut f, next_client, "alpha", (300, 200));
    assert_eq!(
        client_at(&mut f, next_slot),
        Some(next_pos),
        "the app's next ordinary window took the slot"
    );
    assert!(
        launching(&mut f).is_empty() && stand_ins(&mut f).is_empty(),
        "that ended the next window's relaunch"
    );

    f.touch_all_windows();
    client_close(&mut f, next_client, &next_surface);
    client_close(&mut f, cid, &dialog_surface);
    client_close(&mut f, cid, &parent);
}

#[test]
fn a_parentless_modal_opened_during_a_slow_start_up_relaunch_leaves_the_slot_alone() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(
        &mut f,
        &session_dir,
        vec![
            SessionEntry {
                position: [-500, 0],
                ..record("alpha", Origin::Quit)
            },
            SessionEntry {
                position: [500, 0],
                ..record("alpha", Origin::Quit)
            },
        ],
    );
    let [(_, first_slot, first_pos), (next, next_slot, next_pos)] = slots(&mut f)[..] else {
        panic!("two stand-ins come back");
    };

    f.state().start_restored_relaunches();
    let cid = f.add_client();
    let parent = map_window(&mut f, cid, "alpha", (300, 200));
    assert_eq!(
        client_at(&mut f, first_slot),
        Some(first_pos),
        "precondition: the first window took its slot"
    );
    assert_eq!(
        launching(&mut f),
        [next],
        "precondition: the next window's relaunch started"
    );
    f.state().age_pending_relaunch_for_test(next, SLOW_START);

    let modal = f.client(cid).create_window();
    let modal_surface = modal.surface.clone();
    let modal_toplevel = modal.xdg_toplevel.clone();
    modal.set_app_id("alpha");
    f.client(cid).get_dialog(&modal_toplevel).set_modal();
    f.client(cid).window(&modal_surface).commit();
    f.roundtrip(cid);
    finish_window(&mut f, cid, &modal_surface, (300, 200));

    assert_eq!(
        client_at(&mut f, next_slot),
        None,
        "the modal did not take the next stand-in's slot"
    );
    assert_eq!(
        (launching(&mut f), slots(&mut f)),
        (vec![next], vec![(next, next_slot, next_pos)]),
        "the next window's relaunch still waits"
    );

    dismiss_all(&mut f);
    f.touch_all_windows();
    client_close(&mut f, cid, &modal_surface);
    client_close(&mut f, cid, &parent);
}

/// A dialog that presents its relaunch's token at first commit does take that
/// stand-in's slot: the token names the launch, so it outranks the dialog guard.
#[test]
fn a_dialog_presenting_the_next_relaunchs_token_takes_its_slot() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(
        &mut f,
        &session_dir,
        vec![
            SessionEntry {
                position: [-500, 0],
                ..record("alpha", Origin::Quit)
            },
            SessionEntry {
                position: [500, 0],
                ..record("alpha", Origin::Quit)
            },
        ],
    );
    let [(_, first_slot, first_pos), (next, next_slot, next_pos)] = slots(&mut f)[..] else {
        panic!("two stand-ins come back");
    };

    f.state().start_restored_relaunches();
    let cid = f.add_client();
    let parent = map_window(&mut f, cid, "alpha", (300, 200));
    assert_eq!(
        client_at(&mut f, first_slot),
        Some(first_pos),
        "precondition: the first window took its slot"
    );
    assert_eq!(
        launching(&mut f),
        [next],
        "precondition: the next window's relaunch started"
    );
    f.state().age_pending_relaunch_for_test(next, SLOW_START);
    let token = f.state().pending_relaunch_token_for_test(next).unwrap();

    let parent_toplevel = f.client(cid).window(&parent).xdg_toplevel.clone();
    let dialog = f.client(cid).create_window();
    let dialog_surface = dialog.surface.clone();
    dialog.set_app_id("alpha");
    dialog.set_parent(Some(&parent_toplevel));
    dialog.commit();
    f.roundtrip(cid);
    present_token(&mut f, cid, &dialog_surface, token);
    finish_window(&mut f, cid, &dialog_surface, (300, 200));

    assert_eq!(
        client_at(&mut f, next_slot),
        Some(next_pos),
        "the dialog took the slot its token names"
    );
    let dialog_window = client_in(&mut f, next_slot).unwrap();
    assert!(
        dialog_window.parent_surface().is_some(),
        "it is still the first window's dialog"
    );
    assert!(
        launching(&mut f).is_empty() && stand_ins(&mut f).is_empty(),
        "the adopt ended the next window's relaunch"
    );

    f.touch_all_windows();
    client_close(&mut f, cid, &dialog_surface);
    client_close(&mut f, cid, &parent);
}

/// A stand-in relaunched by hand while its app's start-up relaunch is still
/// pending keeps its own window: beside another launch of the app, the start-up
/// one's long match by app id steps aside, so a window that shows its token
/// only after its first frame lands in its own slot rather than passing through
/// the other's and leaving it empty. Once the hand relaunch ends, the long match
/// is back.
#[test]
fn a_hand_relaunch_beside_a_start_up_one_of_its_app_keeps_its_own_window() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(
        &mut f,
        &session_dir,
        vec![
            SessionEntry {
                position: [-500, 0],
                ..record("alpha", Origin::Quit)
            },
            SessionEntry {
                position: [500, 0],
                ..record("alpha", Origin::Quit)
            },
        ],
    );
    let [(a, a_slot, a_pos), (b, b_slot, b_pos)] = slots(&mut f)[..] else {
        panic!("two stand-ins come back");
    };

    f.state().start_restored_relaunches();
    assert_eq!(launching(&mut f), [a], "precondition: b waits in the queue");
    f.state().age_pending_relaunch_for_test(a, SLOW_START);
    assert!(f.state().relaunch_suspended(b));
    let b_token = f.state().pending_relaunch_token_for_test(b).unwrap();
    let b_client = f.add_client();
    let b_surface = map_window(&mut f, b_client, "alpha", (300, 200));
    present_token(&mut f, b_client, &b_surface, b_token);

    assert_eq!(
        client_at(&mut f, b_slot),
        Some(b_pos),
        "the window took its own stand-in's slot"
    );
    assert_eq!(
        slots(&mut f),
        [(a, a_slot, a_pos)],
        "the start-up relaunch's stand-in still holds its slot"
    );
    assert_eq!(launching(&mut f), [a], "and still waits for its launch");

    let a_client = f.add_client();
    let a_surface = map_window(&mut f, a_client, "alpha", (300, 200));
    assert_eq!(
        client_at(&mut f, a_slot),
        Some(a_pos),
        "alone again, the start-up relaunch takes a slow window by app id"
    );

    f.touch_all_windows();
    client_close(&mut f, b_client, &b_surface);
    client_close(&mut f, a_client, &a_surface);
}

/// A window of the app the user opens while its start-up relaunch is starting
/// takes that stand-in's slot, and the app's own windows each land one slot
/// further along: a launch's token dies with it, so the first real window is
/// matched by app id to the next launch, and the last opens as a new window.
#[test]
fn a_window_opened_by_hand_during_a_start_up_relaunch_shifts_the_app_one_slot_along() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(
        &mut f,
        &session_dir,
        vec![
            SessionEntry {
                position: [-500, 0],
                ..record("alpha", Origin::Quit)
            },
            SessionEntry {
                position: [500, 0],
                ..record("alpha", Origin::Quit)
            },
        ],
    );
    let [(a, a_slot, a_pos), (b, b_slot, b_pos)] = slots(&mut f)[..] else {
        panic!("two stand-ins come back");
    };

    f.state().start_restored_relaunches();
    let a_token = f.state().pending_relaunch_token_for_test(a).unwrap();
    let user_client = f.add_client();
    let user_surface = map_window(&mut f, user_client, "alpha", (300, 200));
    assert_eq!(
        client_at(&mut f, a_slot),
        Some(a_pos),
        "the window the user opened took the first slot"
    );
    let user_window = client_in(&mut f, a_slot).unwrap();
    assert_eq!(
        launching(&mut f),
        [b],
        "precondition: the next launch began"
    );
    let b_token = f.state().pending_relaunch_token_for_test(b).unwrap();

    let a_client = f.add_client();
    let a_surface = begin_window(&mut f, a_client, "alpha");
    present_token(&mut f, a_client, &a_surface, a_token);
    finish_window(&mut f, a_client, &a_surface, (300, 200));
    assert_eq!(
        client_at(&mut f, b_slot),
        Some(b_pos),
        "the first relaunched window took the next slot"
    );
    let a_window = client_in(&mut f, b_slot).unwrap();

    let b_client = f.add_client();
    let b_surface = begin_window(&mut f, b_client, "alpha");
    present_token(&mut f, b_client, &b_surface, b_token);
    finish_window(&mut f, b_client, &b_surface, (300, 200));

    assert_eq!(
        (client_in(&mut f, a_slot), client_in(&mut f, b_slot)),
        (Some(user_window), Some(a_window)),
        "the last relaunched window left both slots to the windows already in them"
    );
    assert!(stand_ins(&mut f).is_empty());
    assert_eq!(
        f.state()
            .stage
            .windows()
            .filter(|w| w.client().is_some())
            .count(),
        3,
        "the last relaunched window opened as a new one"
    );

    client_close(&mut f, b_client, &b_surface);
    client_close(&mut f, a_client, &a_surface);
    client_close(&mut f, user_client, &user_surface);
}

const KEY_A: u32 = 30;

/// Two windows of one app, each relaunching behind a splash that takes its slot
/// and goes away before the app's real window maps: each real window still
/// lands in a slot, oldest first, and the queue launched the second slot as
/// soon as the first splash took the first.
#[test]
fn windows_behind_a_splash_each_land_in_a_slot_oldest_first() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let mut f = Fixture::with_config(config(RELAUNCH, ""));
    f.state().take_relaunch_spawns_for_test();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &cache, &["alpha"]);
    restore(
        &mut f,
        &session_dir,
        three_windows_of_one_app().into_iter().take(2).collect(),
    );
    let [
        (first, first_slot, first_pos),
        (second, second_slot, second_pos),
    ] = slots(&mut f)[..]
    else {
        panic!("two stand-ins come back");
    };
    f.state().start_restored_relaunches();
    assert_eq!(launching(&mut f), [first]);

    let splash_client = f.add_client();
    let splash = map_window(&mut f, splash_client, "alpha", (200, 150));
    assert_eq!(
        launching(&mut f),
        [second],
        "the queue launched the next slot at once"
    );
    client_close(&mut f, splash_client, &splash);

    let real_client = f.add_client();
    let real = map_window(&mut f, real_client, "alpha", (300, 200));
    assert_eq!(
        client_at(&mut f, first_slot),
        Some(first_pos),
        "the first real window took the oldest slot"
    );
    let first_window = client_in(&mut f, first_slot).unwrap();
    f.state()
        .raise_and_focus(&first_window, SERIAL_COUNTER.next_serial());
    key_press(&mut f, KEY_A);
    key_release(&mut f, KEY_A);

    let splash_client = f.add_client();
    let splash = map_window(&mut f, splash_client, "alpha", (200, 150));
    client_close(&mut f, splash_client, &splash);
    let next_client = f.add_client();
    let next = map_window(&mut f, next_client, "alpha", (300, 200));

    assert_eq!(
        (
            client_at(&mut f, first_slot),
            client_at(&mut f, second_slot)
        ),
        (Some(first_pos), Some(second_pos)),
        "each real window ended in a slot"
    );
    assert!(stand_ins(&mut f).is_empty());
    assert_eq!(spawned(&mut f).len(), 2, "each stand-in launched once");

    let next_window = client_in(&mut f, second_slot).unwrap();
    f.state()
        .raise_and_focus(&next_window, SERIAL_COUNTER.next_serial());
    key_press(&mut f, KEY_A);
    key_release(&mut f, KEY_A);
    client_close(&mut f, next_client, &next);
    client_close(&mut f, real_client, &real);
}

/// A restored window's slot that a splash gave back is still the window open at
/// the last save: the next save keeps it so, and the next start relaunches it.
#[test]
fn a_restored_slot_given_back_still_relaunches_at_the_next_start() {
    let session_dir = TempDir::new();
    let cache = TempDir::new();
    let saved = {
        let mut f = Fixture::with_config(config(RELAUNCH, ""));
        f.state().take_relaunch_spawns_for_test();
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &cache, &["alpha"]);
        restore(&mut f, &session_dir, vec![record("alpha", Origin::Quit)]);
        let [(_, slot, pos)] = slots(&mut f)[..] else {
            panic!("the window comes back as one stand-in");
        };
        f.state().start_restored_relaunches();
        let cid = f.add_client();
        let splash = map_window(&mut f, cid, "alpha", (300, 200));
        assert_eq!(
            client_at(&mut f, slot),
            Some(pos),
            "the splash took the slot"
        );

        client_close(&mut f, cid, &splash);

        let back: Vec<_> = slots(&mut f).into_iter().map(|(_, e, p)| (e, p)).collect();
        assert_eq!(back, [(slot, pos)], "the slot came back");
        f.state().session_store_write_now();
        let saved = session::read(&session_dir.path().join("session.json"));
        spawned(&mut f);
        dismiss_all(&mut f);
        saved
    };

    let next_dir = TempDir::new();
    let mut next = Fixture::with_config(config(RELAUNCH, ""));
    next.state().take_relaunch_spawns_for_test();
    next.add_output(1, (1920, 1080));
    inject_cache(&mut next, &cache, &["alpha"]);
    restore(&mut next, &next_dir, saved.entries);
    next.state().start_restored_relaunches();

    assert_eq!(
        spawned(&mut next),
        ["'alpha'"],
        "the slot relaunches at the next start"
    );
    dismiss_all(&mut next);
}
