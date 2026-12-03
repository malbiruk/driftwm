//! `restore_windows = "relaunch"`: the stand-ins of windows open at the last
//! save relaunch once the session starts, one window of an app at a time so each
//! lands back in its own slot, while stand-ins made on purpose wait for the user.

use std::time::{Duration, Instant};

use driftwm::config::{Action, Config, RestoreWindows};
use driftwm::session::{self, Origin, SessionEntry, SessionEnvelope};
use driftwm::stage::ElementId;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};

use crate::state::{FocusTarget, SuspendedId};

use super::real::TempDir;
use super::relaunch::{begin_window, client_close, finish_window, inject_cache, present_token};
use super::{Fixture, keyboard_focus, map_window, server_surface, settle, window_by_app_id};

const RELAUNCH: &str = r#""relaunch""#;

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
            Some((s.id, stage.id_of(w)?, stage.position_of(w)?))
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
        .and_then(|w| stage.position_of(w))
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

/// A rule "relaunch" relaunches just its app while the session keeps every
/// other stand-in dormant.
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

    for (cid, surface) in windows {
        client_close(&mut f, cid, &surface);
    }
}

/// Several windows of one app relaunch one after another, so an app that shows
/// its activation token before its first frame lands each window in its own
/// stand-in's slot.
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

/// A relaunch that never brings a window back gives up at its timeout, and the
/// next stand-in of its app starts then instead of waiting forever.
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

/// A stand-in whose app can no longer be launched stays dormant without
/// holding back the next stand-in of the same app.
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

/// Dismissing the stand-in whose relaunch is in flight hands the turn to the
/// next stand-in of its app.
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

/// A queued stand-in the user relaunches by hand gets that one launch: once it
/// ends, the start-up queue does not launch the stand-in a second time.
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

    client_close(&mut f, beta_client, &beta_surface);
    client_close(&mut f, alpha_client, &alpha_surface);
}

/// `true` keeps restored stand-ins dormant: the session start launches nothing.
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

/// Turning "relaunch" on mid-session launches nothing: it acts on what the
/// next session start restores, not on stand-ins already waiting.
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

/// A window suspended during the session waits for the user even under
/// "relaunch": only what the session start restored relaunches by itself.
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
