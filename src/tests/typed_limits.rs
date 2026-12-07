//! Every door a typed canvas number comes in by holds it to its limit: the
//! limit and the number just inside it are taken, the number just past it is
//! refused and changes nothing. Inside the limits a number round-trips exactly
//! through IPC, the state file and the session file, and hand motion is not
//! capped at all: a window moved past the limit is saved where it is.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use smithay::utils::{Logical, Point};

use driftwm::canvas::{CanvasLoc, CanvasPos, camera_for_center, canvas_to_screen};
use driftwm::config::Action;
use driftwm::desktop_entry::DesktopEntryCache;
use driftwm::session::{self, Origin, SessionEntry, SessionEnvelope, SessionOutput};

use super::input_backend::{FakeDevice, pointer_relative_motion, pointer_to};
use super::real::TempDir;
use super::{Fixture, config, map_window, park_view, window_by_app_id};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Reply, Request, Response, ScreenshotTarget, WindowInfo};
use crate::state::{CAMERA_LIMIT, POSITION_LIMIT, RelaunchCommand, StageWindow};

const RESTORE_WINDOWS: &str = "[session]\nrestore_windows = true\n";

fn msg_move(f: &mut Fixture, to: (i64, i64)) -> Reply {
    dispatch(
        Request::Move {
            window: None,
            to: Some(to),
        },
        f.state(),
    )
}

/// The focused window's position as `msg move` reads it back.
fn read_position(f: &mut Fixture) -> (i64, i64) {
    match dispatch(
        Request::Move {
            window: None,
            to: None,
        },
        f.state(),
    ) {
        Ok(Response::Position { x, y }) => (x, y),
        other => panic!("expected a position, got {other:?}"),
    }
}

/// `msg state`'s windows, by app id and position, sorted.
fn state_positions(f: &mut Fixture) -> Vec<(String, [i64; 2])> {
    let Ok(Response::State(state)) = dispatch(Request::State, f.state()) else {
        panic!("expected a state reply");
    };
    let mut windows: Vec<_> = state
        .windows
        .iter()
        .map(|w| (w.app_id.clone(), w.position))
        .collect();
    windows.sort();
    windows
}

fn state_position(f: &mut Fixture, app_id: &str) -> [i64; 2] {
    state_positions(f)
        .into_iter()
        .find_map(|(id, position)| (id == app_id).then_some(position))
        .unwrap_or_else(|| panic!("{app_id} is not listed"))
}

/// The window's position on the state file's `windows=` line, written now
/// into `dir`, past the writer's throttle.
fn state_file_position(f: &mut Fixture, dir: &TempDir, app_id: &str) -> [i64; 2] {
    f.state().state_file.dir = Some(dir.path().to_path_buf());
    f.state().state_file.last_write = Instant::now() - Duration::from_secs(1);
    f.state().write_state_file_if_dirty();
    let text = std::fs::read_to_string(dir.path().join("state")).expect("state file");
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix("windows="))
        .unwrap_or_else(|| panic!("no windows line in {text:?}"));
    let windows: Vec<WindowInfo> = serde_json::from_str(line).unwrap();
    windows
        .iter()
        .find(|w| w.app_id == app_id)
        .unwrap_or_else(|| panic!("{app_id} is not on {line:?}"))
        .position
}

/// A live window the session store will save with no `.desktop` entry: a
/// relaunch command is enough.
fn map_saveable(f: &mut Fixture, cache: &TempDir, app_id: &str) -> smithay::desktop::Window {
    f.state().desktop_entry_cache = Some(DesktopEntryCache::new(vec![cache.path().to_path_buf()]));
    let client = f.add_client();
    map_window(f, client, app_id, (400, 300));
    let window = window_by_app_id(f, app_id).unwrap();
    let command = RelaunchCommand::new(vec![app_id.to_string()], None).unwrap();
    RelaunchCommand::set(&window, Some(command));
    window
}

fn stand_in_entry(id: u64, app_id: &str, position: [i64; 2]) -> SessionEntry {
    SessionEntry {
        id,
        app_id: app_id.to_string(),
        desktop_id: format!("{app_id}.desktop"),
        display_name: app_id.to_string(),
        position,
        size: [400, 300],
        origin: Origin::Explicit,
        csd: false,
        focused: false,
        relaunch_command: None,
        relaunch_label: None,
    }
}

fn dismiss_stand_ins(f: &mut Fixture) {
    let ids: Vec<_> = f
        .state()
        .stage
        .windows()
        .filter_map(|w| w.suspended().map(|s| s.id))
        .collect();
    for id in ids {
        f.state().dismiss_suspended(id);
    }
}

#[test]
fn msg_camera_takes_its_limit_and_refuses_one_past() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let before = f.state().landing_view();

    for to in [
        (CAMERA_LIMIT + 1.0, 0.0),
        (0.0, -CAMERA_LIMIT - 1.0),
        (f64::NAN, 0.0),
        (0.0, f64::INFINITY),
    ] {
        assert!(
            dispatch(Request::Camera(Some(to)), f.state()).is_err(),
            "{to:?} is refused"
        );
    }
    assert_eq!(f.state().landing_view(), before, "nothing moved");

    for to in [
        (CAMERA_LIMIT, -CAMERA_LIMIT),
        (-(CAMERA_LIMIT - 1.0), CAMERA_LIMIT - 1.0),
    ] {
        assert!(
            dispatch(Request::Camera(Some(to)), f.state()).is_ok(),
            "{to:?} is taken"
        );
    }
}

#[test]
fn msg_bookmark_takes_its_limit_and_refuses_one_past() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let set = |f: &mut Fixture, name: &str, to: (f64, f64)| {
        dispatch(
            Request::Bookmark {
                name: Some(name.to_string()),
                to: Some(to),
                delete: false,
            },
            f.state(),
        )
    };

    for to in [
        (CAMERA_LIMIT + 1.0, 0.0),
        (0.0, -CAMERA_LIMIT - 1.0),
        (f64::NAN, 0.0),
        (f64::NEG_INFINITY, 0.0),
    ] {
        assert!(set(&mut f, "past", to).is_err(), "{to:?} is refused");
    }
    assert!(!f.state().bookmarks.contains_key("past"));

    for (name, (x, y)) in [
        ("edge", (CAMERA_LIMIT, -CAMERA_LIMIT)),
        ("inside", (-(CAMERA_LIMIT - 1.0), CAMERA_LIMIT - 1.0)),
    ] {
        assert!(set(&mut f, name, (x, y)).is_ok(), "{name} is taken");
        assert_eq!(f.state().bookmarks[name], [x, y]);
    }
}

/// The `set-bookmark` action stores the view's centre, so a view panned by
/// hand past the camera's range has nothing it can store; at the range's edge
/// it stores the edge exactly.
#[test]
fn set_bookmark_takes_a_view_at_the_limit_and_refuses_one_past() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let viewport = f.state().get_viewport_size();
    let centre_on = |f: &mut Fixture, x: f64, y: f64| {
        park_view(f, camera_for_center(x, y, 1.0, viewport), 1.0);
    };

    centre_on(&mut f, CAMERA_LIMIT + 1.0, 0.0);
    f.state()
        .execute_action(&Action::SetBookmark("past".into()));
    assert!(!f.state().bookmarks.contains_key("past"));

    centre_on(&mut f, CAMERA_LIMIT, -CAMERA_LIMIT);
    f.state()
        .execute_action(&Action::SetBookmark("edge".into()));
    assert_eq!(f.state().bookmarks["edge"], [CAMERA_LIMIT, -CAMERA_LIMIT]);
}

/// `msg move` takes its limit and the number just inside it, and the window
/// reads back the very number it was sent to through `msg move`, `msg state`
/// and the state file; one past the limit moves nothing.
#[test]
fn msg_move_takes_its_limit_and_reads_back_the_same_number_everywhere() {
    let state_dir = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    // The state file writer's camera baseline outlives the scenario.
    f.skip_baseline_check();
    let client = f.add_client();
    map_window(&mut f, client, "app", (400, 300));

    let inside = (-(POSITION_LIMIT - 1), POSITION_LIMIT - 1);
    for to in [(POSITION_LIMIT, -POSITION_LIMIT), inside] {
        assert!(msg_move(&mut f, to).is_ok(), "{to:?} is taken");
        assert_eq!(read_position(&mut f), to, "msg move");
        assert_eq!(state_position(&mut f, "app"), [to.0, to.1], "msg state");
        assert_eq!(
            state_file_position(&mut f, &state_dir, "app"),
            [to.0, to.1],
            "state file"
        );
    }

    for to in [(POSITION_LIMIT + 1, 0), (0, -POSITION_LIMIT - 1)] {
        assert!(msg_move(&mut f, to).is_err(), "{to:?} is refused");
    }
    assert_eq!(read_position(&mut f), inside, "the window stayed put");
}

#[test]
fn a_screenshot_region_takes_its_limit_and_refuses_one_past() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let region = |x: i64, y: i64, from_screen: bool| ScreenshotTarget::Region {
        x,
        y,
        w: 100,
        h: 100,
        from_screen,
    };
    let screen_max = i64::from(i32::MAX);

    for target in [
        region(POSITION_LIMIT, -POSITION_LIMIT, false),
        region(-(POSITION_LIMIT - 1), POSITION_LIMIT - 1, false),
        region(screen_max, -screen_max, true),
    ] {
        assert!(
            crate::ipc::resolve_screenshot_region(&target, f.state()).is_ok(),
            "{target:?} is taken"
        );
    }
    for target in [
        region(POSITION_LIMIT + 1, 0, false),
        region(0, -POSITION_LIMIT - 1, false),
        region(screen_max + 1, 0, true),
        region(0, -screen_max - 1, true),
    ] {
        assert!(
            crate::ipc::resolve_screenshot_region(&target, f.state()).is_err(),
            "{target:?} is refused"
        );
    }
}

/// A number past the i32 range, and its negative, round-trip exactly: a `msg
/// move` sent as JSON text, its read-back as JSON text, `msg state`, the state
/// file, and the session file a fresh compositor restores the window from.
#[test]
fn a_position_past_the_i32_range_round_trips_exactly() {
    let far = 9_000_000_000_000_001_i64;
    let tmp = TempDir::new();
    let path = tmp.path().join("session.json");
    {
        let cache = TempDir::new();
        let mut f = Fixture::with_config(config(RESTORE_WINDOWS));
        f.add_output(1, (1920, 1080));
        // The state file writer's camera baseline outlives the scenario.
        f.skip_baseline_check();
        f.state().session_store.path = Some(path.clone());
        map_saveable(&mut f, &cache, "app");

        let request = r#"{"Move":{"to":[9000000000000001,-9000000000000001]}}"#;
        assert!(dispatch(serde_json::from_str(request).unwrap(), f.state()).is_ok());
        let reply = dispatch(serde_json::from_str(r#"{"Move":{}}"#).unwrap(), f.state());
        assert_eq!(
            serde_json::to_string(&reply).unwrap(),
            r#"{"Ok":{"Position":{"x":9000000000000001,"y":-9000000000000001}}}"#
        );
        assert_eq!(state_position(&mut f, "app"), [far, -far], "msg state");
        assert_eq!(
            state_file_position(&mut f, &tmp, "app"),
            [far, -far],
            "state file"
        );
        f.state().session_store_write_now();
    }

    let saved = session::read(&path);
    assert_eq!(saved.entries.len(), 1);
    assert_eq!(saved.entries[0].position, [far, -far], "session file");

    let mut f = Fixture::with_config(config(RESTORE_WINDOWS));
    f.add_output(1, (1920, 1080));
    f.state().session_store.path = Some(path);
    f.state().load_session();
    assert_eq!(
        state_position(&mut f, "app"),
        [far, -far],
        "the stand-in lands on the saved number"
    );
    dismiss_stand_ins(&mut f);
}

/// A restore holds entries and cameras to the windows' range: at the limit
/// and just inside it they restore, one past it they are dropped.
#[test]
fn a_restore_keeps_an_entry_and_a_camera_at_the_limit_and_drops_one_past() {
    let tmp = TempDir::new();
    let path = tmp.path().join("session.json");
    let edge = [POSITION_LIMIT, -POSITION_LIMIT];
    let inside = [-(POSITION_LIMIT - 1), POSITION_LIMIT - 1];
    let camera = |x: i64, y: i64| SessionOutput {
        camera: [x as f64, y as f64],
        zoom: 1.0,
    };
    let envelope = SessionEnvelope {
        entries: vec![
            stand_in_entry(1, "edge", edge),
            stand_in_entry(2, "inside", inside),
            stand_in_entry(3, "past", [POSITION_LIMIT + 1, 0]),
            stand_in_entry(4, "past-y", [0, -POSITION_LIMIT - 1]),
        ],
        outputs: BTreeMap::from([
            ("EDGE".to_string(), camera(edge[0], edge[1])),
            ("INSIDE".to_string(), camera(inside[0], inside[1])),
            ("PAST".to_string(), camera(POSITION_LIMIT + 1, 0)),
            ("PAST-Y".to_string(), camera(0, -POSITION_LIMIT - 1)),
        ]),
        ..SessionEnvelope::empty()
    };
    session::write(&path, &envelope, false).unwrap();

    let mut f = Fixture::with_config(config(RESTORE_WINDOWS));
    f.add_output(1, (1920, 1080));
    f.state().session_store.path = Some(path);
    f.state().load_session();

    assert_eq!(
        state_positions(&mut f),
        [("edge".to_string(), edge), ("inside".to_string(), inside)]
    );
    let mut cameras: Vec<_> = f
        .state()
        .session_store
        .durable_cameras
        .keys()
        .cloned()
        .collect();
    cameras.sort();
    assert_eq!(cameras, ["EDGE", "INSIDE"]);
    dismiss_stand_ins(&mut f);
}

/// Hand motion is not capped: a window dragged past the limit is saved at
/// the position `msg state` reports for it. A restore holds to the limit, so
/// the next boot drops the entry and does not carry it forward.
#[test]
fn a_window_moved_by_hand_past_the_limit_is_saved_where_it_is_and_dropped_at_restore() {
    let tmp = TempDir::new();
    let path = tmp.path().join("session.json");
    let reported = {
        let cache = TempDir::new();
        let mut f = Fixture::with_config(config(RESTORE_WINDOWS));
        f.add_output(1, (1920, 1080));
        f.state().session_store.path = Some(path.clone());
        let window = map_saveable(&mut f, &cache, "app");
        // Where a drag lets go, the window is mapped at the location it reached.
        let far = CanvasLoc::rounded(Point::from((2.0 * POSITION_LIMIT as f64, 0.0)));
        f.state()
            .map_window(StageWindow::Client(window), far, false);
        let reported = state_position(&mut f, "app");
        assert!(
            reported[0] > POSITION_LIMIT,
            "precondition: past the limit, {reported:?}"
        );
        f.state().session_store_write_now();
        reported
    };

    let saved = session::read(&path);
    assert_eq!(saved.entries.len(), 1);
    assert_eq!(saved.entries[0].position, reported);

    let mut f = Fixture::with_config(config(RESTORE_WINDOWS));
    f.add_output(1, (1920, 1080));
    f.state().session_store.path = Some(path.clone());
    f.state().load_session();
    assert!(state_positions(&mut f).is_empty(), "the restore drops it");
    f.state().session_store_write_now();
    assert!(
        session::read(&path).entries.is_empty(),
        "and does not carry it forward"
    );
}

/// A pinned rule's position is output-relative: one at the far end of the
/// typed range lands clamped onto the monitor, where any position off it does.
#[test]
fn a_pinned_rule_at_the_limit_lands_clamped_like_any_position_off_the_monitor() {
    let rule = |app_id: &str, x: i64, y: i64| {
        format!(
            "[[window_rules]]\napp_id = \"{app_id}\"\npinned_to_screen = true\n\
             position = [{x}, {y}]\nsize = [400, 300]\n"
        )
    };
    let mut f = Fixture::with_config(config(
        &[
            rule("far-low-right", POSITION_LIMIT, -POSITION_LIMIT),
            rule("near-low-right", 100_000, -100_000),
            rule("far-up-left", -POSITION_LIMIT, POSITION_LIMIT),
            rule("near-up-left", -100_000, 100_000),
        ]
        .concat(),
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    for app_id in [
        "far-low-right",
        "near-low-right",
        "far-up-left",
        "near-up-left",
    ] {
        map_window(&mut f, id, app_id, (400, 300));
    }
    let site = |f: &mut Fixture, app_id: &str| {
        let window = window_by_app_id(f, app_id).unwrap();
        f.state().stage.pin_of(&window).expect("pinned").screen_pos
    };

    let low_right = site(&mut f, "far-low-right");
    assert_eq!(low_right, site(&mut f, "near-low-right"));
    assert_eq!(site(&mut f, "far-up-left"), site(&mut f, "near-up-left"));
    assert!(
        (1..1920).contains(&low_right.x) && (1..1080).contains(&low_right.y),
        "on the monitor: {low_right:?}"
    );
}

/// At the camera's limit the canvas grid is one whole pixel, so each 0.3 px
/// motion alone lands the cursor back where it was; the carried remainder
/// still moves it the whole stroke.
#[test]
fn a_slow_stroke_at_the_camera_limit_still_moves_the_cursor() {
    let camera: Point<f64, Logical> = Point::from((CAMERA_LIMIT, 0.0));
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_view(&mut f, camera, 1.0);
    f.state().update_output_from_camera();
    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, camera + Point::from((600.0, 450.0)));
    let cursor_screen = |f: &mut Fixture| {
        let at = f.state().seat.get_pointer().unwrap().current_location();
        canvas_to_screen(CanvasPos(at), f.state().camera(), f.state().zoom()).0
    };
    let start = cursor_screen(&mut f);

    for _ in 0..100 {
        pointer_relative_motion(&mut f, &mouse, Point::from((0.3, 0.0)));
    }

    let travelled = cursor_screen(&mut f) - start;
    assert!(
        (travelled.x - 30.0).abs() <= 1.0,
        "the stroke travels 30 px, to the nearest pixel: {travelled:?}"
    );
    assert_eq!(travelled.y, 0.0);
}
