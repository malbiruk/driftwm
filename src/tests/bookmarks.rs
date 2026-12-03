//! Bookmarks: the flat name → canvas-point registry seeded from config and
//! mutated by the set-bookmark / move-to-bookmark actions, the IPC `bookmark`
//! verb, session restore, and the hot-reload diff. `set-bookmark` captures the
//! exact inverse of the `go-to-bookmark` camera math, so the two round-trip.

use std::collections::BTreeMap;

use driftwm::config::{Action, BTN_LEFT, Direction, parse_action};
use driftwm::session::{self, SessionEnvelope};
use smithay::utils::{Logical, Point};

use super::input_backend::{FakeDevice, click};
use super::real::TempDir;
use super::{
    Fixture, TICK, adopt_last_configure, config, is_activated, map_window, settle, window_by_app_id,
};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response};

fn bookmark_request(name: Option<&str>, to: Option<(f64, f64)>, delete: bool) -> Request {
    Request::Bookmark {
        name: name.map(str::to_string),
        to,
        delete,
    }
}

/// Seed `name` at `(x, y)`, jump to it, and return where the camera lands.
/// Pass a point the camera isn't already heading to, so a bookmark lookup that
/// silently missed can't hide behind a stale destination from an earlier jump.
fn jump_to(f: &mut Fixture, name: &str, x: f64, y: f64) -> Point<f64, Logical> {
    let before = f.state().landing_view().0;
    f.state().bookmarks.insert(name.to_string(), [x, y]);
    f.state()
        .execute_action(&Action::GoToBookmark(name.to_string()));
    let landing = f.state().landing_view().0;
    assert_ne!(landing, before, "the jump to '{name}' was a no-op");
    landing
}

#[test]
fn set_bookmark_then_go_to_round_trips_the_camera() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let dest = jump_to(&mut f, "dest", 500.0, -300.0);

    // set-bookmark captures the pending destination, not a mid-flight frame,
    // and stores the exact canvas point the jump centered on.
    f.state().execute_action(&Action::SetBookmark("a".into()));
    assert_eq!(f.state().bookmarks["a"], [500.0, -300.0]);

    // Move the destination elsewhere, then jump back through the bookmark.
    jump_to(&mut f, "away", -2000.0, 1000.0);
    f.state().execute_action(&Action::GoToBookmark("a".into()));

    let restored = f.state().landing_view().0;
    assert!((restored.x - dest.x).abs() < 1e-6);
    assert!((restored.y - dest.y).abs() < 1e-6);
}

#[test]
fn set_bookmark_then_go_to_round_trips_at_nondefault_zoom() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.state().set_zoom(2.5);

    let dest = jump_to(&mut f, "dest", 500.0, -300.0);

    f.state().execute_action(&Action::SetBookmark("z".into()));
    // The captured canvas point does not depend on zoom.
    assert_eq!(f.state().bookmarks["z"], [500.0, -300.0]);

    jump_to(&mut f, "away", -2000.0, 1000.0);
    f.state().execute_action(&Action::GoToBookmark("z".into()));

    let (restored, landing_zoom) = f.state().landing_view();
    assert!((restored.x - dest.x).abs() < 1e-6);
    assert!((restored.y - dest.y).abs() < 1e-6);
    // The round trip never touches zoom.
    assert_eq!(landing_zoom, 2.5);
}

#[test]
fn set_bookmark_captures_pending_target_not_a_stale_camera() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    // Simulate a camera still mid-flight from an earlier jump: the per-tick
    // camera sits far from a freshly requested destination.
    f.state().set_camera(Point::from((10.0, 10.0)));
    jump_to(&mut f, "dest", 500.0, -300.0);
    assert_ne!(
        f.state().camera(),
        f.state().landing_view().0,
        "the destination and the per-tick camera must differ for this test to be meaningful"
    );

    f.state().execute_action(&Action::SetBookmark("mid".into()));
    // The bookmark captures the animation's destination, not the stale
    // mid-flight camera.
    assert_eq!(f.state().bookmarks["mid"], [500.0, -300.0]);
}

/// One frame into a navigation, the zoom anchor steering it has already
/// cleared `camera_target`; set-bookmark still captures where the view lands.
#[test]
fn set_bookmark_one_frame_into_an_anchor_step_captures_the_anchor() {
    let mut f = Fixture::with_config(config("[navigation]\nanchors = [[2000, -400]]\n"));
    f.add_output(1, (1920, 1080));
    f.state().with_output_state(|os| {
        os.camera = Point::from((0.0, 0.0));
        os.camera_target = None;
        os.zoom = 1.0;
        os.zoom_target = None;
        os.zoom_animation_anchor = None;
    });

    f.state()
        .execute_action(&Action::CenterNearest(Direction::Right));
    f.state().apply_zoom_animation(TICK);
    f.state().apply_camera_animation(TICK);
    assert!(
        f.state().camera_target().is_none(),
        "precondition: the anchor alone says where the camera lands"
    );

    f.state().execute_action(&Action::SetBookmark("mid".into()));
    assert_eq!(f.state().bookmarks["mid"], [2000.0, -400.0]);
}

/// A go-to-bookmark one frame into a navigation lands on the bookmark: the
/// anchor steering that flight would otherwise pull the camera back to the
/// navigation's destination every tick.
#[test]
fn go_to_bookmark_one_frame_into_an_anchor_step_lands_on_the_bookmark() {
    let mut f = Fixture::with_config(config("[navigation]\nanchors = [[2000, -400]]\n"));
    f.add_output(1, (1920, 1080));
    f.state().with_output_state(|os| {
        os.camera = Point::from((0.0, 0.0));
        os.camera_target = None;
        os.zoom = 1.0;
        os.zoom_target = None;
        os.zoom_animation_anchor = None;
    });
    f.state().bookmarks.insert("b".into(), [500.0, -300.0]);

    f.state()
        .execute_action(&Action::CenterNearest(Direction::Right));
    f.state().apply_zoom_animation(TICK);
    f.state().apply_camera_animation(TICK);
    f.state().execute_action(&Action::GoToBookmark("b".into()));
    settle(&mut f);

    // The bookmark is Y-up; the view center is the canvas's Y-down.
    let center = f.state().viewport_center_canvas();
    assert!(
        (center.x - 500.0).abs() < 1e-6 && (center.y - 300.0).abs() < 1e-6,
        "the view must center on the bookmark, got {center:?}"
    );
}

/// A go-to-bookmark one frame into a zoom animation keeps the zoom it is
/// heading to: armed at the live zoom, the jump would stop the zoom where this
/// frame caught it.
#[test]
fn go_to_bookmark_during_a_zoom_animation_lets_the_zoom_land() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.state().bookmarks.insert("b".into(), [500.0, -300.0]);

    assert_eq!(
        dispatch(Request::Zoom(Some(0.5)), f.state()),
        Ok(Response::Zoom(0.5))
    );
    f.state().apply_zoom_animation(TICK);
    f.state().apply_camera_animation(TICK);
    assert!(
        f.state().zoom() > 0.5,
        "precondition: the zoom is under way"
    );
    f.state().execute_action(&Action::GoToBookmark("b".into()));
    settle(&mut f);

    assert_eq!(f.state().zoom(), 0.5, "the zoom must land");
    let center = f.state().viewport_center_canvas();
    assert!(
        (center.x - 500.0).abs() < 1e-6 && (center.y - 300.0).abs() < 1e-6,
        "the view must center on the bookmark, got {center:?}"
    );
}

#[test]
fn bookmark_names_containing_spaces_work_through_parse_and_registry() {
    // Config binding values are the whole trimmed remainder, so a bookmark
    // name may contain spaces.
    assert_eq!(
        parse_action("go-to-bookmark my spot"),
        Ok(Action::GoToBookmark("my spot".into()))
    );

    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    jump_to(&mut f, "elsewhere", -500.0, 250.0);
    jump_to(&mut f, "my spot", 80.0, -40.0);

    // Re-capturing the camera center recovers the spaced name's exact point.
    f.state()
        .execute_action(&Action::SetBookmark("copy".into()));
    assert_eq!(f.state().bookmarks["copy"], [80.0, -40.0]);
}

#[test]
fn go_to_bookmark_unset_name_is_a_no_op() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    jump_to(&mut f, "dest", 100.0, 100.0);
    let before = f.state().landing_view();
    f.state()
        .execute_action(&Action::GoToBookmark("nope".into()));
    assert_eq!(f.state().landing_view(), before);
}

#[test]
fn move_to_bookmark_places_the_focused_window_center() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "term", (400, 300));
    let window = window_by_app_id(&mut f, "term").unwrap();

    f.state().bookmarks.insert("b".into(), [300.0, -200.0]);
    f.state()
        .execute_action(&Action::MoveToBookmark("b".into()));

    let loc = f.state().stage.position_of(&window).unwrap();
    let (x, y) = driftwm::canvas::internal_to_rule(loc, window.geometry().size);
    assert_eq!((x, y), (300, -200));
}

#[test]
fn move_to_bookmark_refuses_a_pinned_window() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "term", (400, 300));
    let window = window_by_app_id(&mut f, "term").unwrap();

    f.state().execute_action(&Action::TogglePinToScreen);
    assert!(f.state().is_pinned(&window));

    f.state().bookmarks.insert("b".into(), [300.0, -200.0]);
    f.state()
        .execute_action(&Action::MoveToBookmark("b".into()));
    // The pinned window is left in screen space, not re-mapped onto the canvas.
    assert!(f.state().is_pinned(&window));
}

/// A movable widget moves to a bookmark like any window and keeps a widget's
/// standing: no xdg `Activated` hint, which `msg move` never hands one either.
#[test]
fn move_to_bookmark_leaves_a_focused_widget_unactivated() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "widget"
widget = "movable"
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "widget", (400, 300));
    let widget = window_by_app_id(&mut f, "widget").unwrap();
    f.state().with_output_state(|os| {
        os.zoom = 1.0;
        os.camera = Point::from((0.0, 0.0));
        os.camera_target = None;
        os.zoom_target = None;
    });
    f.state()
        .map_window(widget.clone(), Point::from((100, 100)), false);
    click(
        &mut f,
        &FakeDevice::mouse(),
        Point::from((300.0, 250.0)),
        BTN_LEFT,
    );
    assert_eq!(
        f.state().focused_window().as_ref(),
        Some(&widget),
        "test setup bug: the click must focus the widget"
    );
    assert!(
        !is_activated(&widget),
        "focusing a widget does not activate it"
    );

    f.state().bookmarks.insert("b".into(), [300.0, -200.0]);
    f.state()
        .execute_action(&Action::MoveToBookmark("b".into()));

    let loc = f.state().stage.position_of(&widget).unwrap();
    assert_eq!(
        driftwm::canvas::internal_to_rule(loc, widget.geometry().size),
        (300, -200),
        "the widget moved to the bookmark"
    );
    assert!(
        !is_activated(&widget),
        "the move did not activate the widget"
    );
}

#[test]
fn move_to_bookmark_on_fullscreen_centers_the_windowed_size() {
    use smithay::utils::Size;

    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "term", (400, 300));
    let window = window_by_app_id(&mut f, "term").unwrap();

    // Fullscreen the window and let the client adopt the output-sized buffer.
    f.client(id).window(&surface).set_fullscreen(None);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    assert!(f.state().is_window_fullscreen(&window));

    // move-to-bookmark exits fullscreen; the client still reports the 1920×1080
    // buffer, so the placement must use the pre-exit windowed 400×300 size.
    f.state().bookmarks.insert("fs".into(), [300.0, -200.0]);
    f.state()
        .execute_action(&Action::MoveToBookmark("fs".into()));

    let loc = f.state().stage.position_of(&window).unwrap();
    let expected = driftwm::canvas::rule_to_internal(300, -200, Size::from((400, 300)));
    assert_eq!(
        loc, expected,
        "centered on the fullscreen buffer, not the windowed size"
    );
}

#[test]
fn move_to_bookmark_unset_name_is_a_no_op() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "term", (400, 300));
    let window = window_by_app_id(&mut f, "term").unwrap();

    let before = f.state().stage.position_of(&window).unwrap();
    f.state()
        .execute_action(&Action::MoveToBookmark("nope".into()));
    let after = f.state().stage.position_of(&window).unwrap();
    assert_eq!(before, after);
}

#[test]
fn ipc_list_get_set_delete_round_trip_and_errors() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    // set / create.
    assert_eq!(
        dispatch(
            bookmark_request(Some("home"), Some((10.0, 20.0)), false),
            f.state()
        ),
        Ok(Response::Bookmark { x: 10.0, y: 20.0 })
    );
    // get.
    assert_eq!(
        dispatch(bookmark_request(Some("home"), None, false), f.state()),
        Ok(Response::Bookmark { x: 10.0, y: 20.0 })
    );
    // list — the four seeded corners plus the new one, sorted.
    match dispatch(bookmark_request(None, None, false), f.state()) {
        Ok(Response::Bookmarks(map)) => {
            assert_eq!(map["home"], [10.0, 20.0]);
            assert!(map.contains_key("1"));
            assert_eq!(map.len(), 5);
        }
        other => panic!("expected a Bookmarks reply, got {other:?}"),
    }
    // get unknown → error.
    assert_eq!(
        dispatch(bookmark_request(Some("nope"), None, false), f.state()),
        Err("no bookmark named 'nope'".to_string())
    );
    // non-finite set → error.
    assert_eq!(
        dispatch(
            bookmark_request(Some("bad"), Some((f64::NAN, 0.0)), false),
            f.state()
        ),
        Err("bookmark coordinates must be finite".to_string())
    );
    // coordinates without a name can't identify a bookmark → error, not a list.
    assert_eq!(
        dispatch(bookmark_request(None, Some((1.0, 2.0)), false), f.state()),
        Err("bookmark coordinates require a name".to_string())
    );
    // delete.
    assert_eq!(
        dispatch(bookmark_request(Some("home"), None, true), f.state()),
        Ok(Response::Ok)
    );
    // delete again (now unknown) → same wording as get.
    assert_eq!(
        dispatch(bookmark_request(Some("home"), None, true), f.state()),
        Err("no bookmark named 'home'".to_string())
    );
    // delete without a name → error.
    assert_eq!(
        dispatch(bookmark_request(None, None, true), f.state()),
        Err("bookmark delete requires a name".to_string())
    );
    // delete combined with coordinates → error.
    assert_eq!(
        dispatch(
            bookmark_request(Some("home"), Some((0.0, 0.0)), true),
            f.state()
        ),
        Err("bookmark delete does not take coordinates".to_string())
    );
}

/// Write an envelope carrying `bookmarks` to `path`.
fn write_envelope(path: &std::path::Path, bookmarks: BTreeMap<String, [f64; 2]>) {
    let envelope = SessionEnvelope {
        version: session::VERSION,
        saved_at: 0,
        entries: Vec::new(),
        outputs: BTreeMap::new(),
        bookmarks,
    };
    session::write(path, &envelope, false).unwrap();
}

#[test]
fn session_write_serializes_live_registry_when_restore_on() {
    let tmp = TempDir::new();
    let path = tmp.path().join("session.json");

    let mut f = Fixture::with_config(config("[session]\nrestore_bookmarks = true\n"));
    f.add_output(1, (1920, 1080));
    f.state().session_store.path = Some(path.clone());
    f.state().bookmarks.insert("custom".into(), [42.0, -7.0]);
    f.state().session_store_write_now();

    // Flag on → the live registry is the durable one: the runtime edit and the
    // seeds both reach the file.
    let envelope = session::read(&path);
    assert_eq!(envelope.bookmarks["custom"], [42.0, -7.0]);
    assert_eq!(envelope.bookmarks["1"], [-1750.0, 1750.0]);
}

#[test]
fn restore_off_carries_saved_registry_forward_then_flag_on_restores() {
    let tmp = TempDir::new();
    let path = tmp.path().join("session.json");
    write_envelope(&path, BTreeMap::from([("saved".to_string(), [1.0, 2.0])]));

    // Session 1 — restore off: load stashes the saved registry, a runtime edit
    // is ephemeral, and the write carries the stash forward, not the edit.
    {
        let mut f = Fixture::with_config(config("[session]\nrestore_bookmarks = false\n"));
        f.add_output(1, (1920, 1080));
        f.state().session_store.path = Some(path.clone());
        f.state().load_session();
        f.state().bookmarks.insert("ephemeral".into(), [9.0, 9.0]);
        f.state().session_store_write_now();
    }
    let after_off = session::read(&path);
    assert_eq!(after_off.bookmarks["saved"], [1.0, 2.0]);
    assert!(
        !after_off.bookmarks.contains_key("ephemeral"),
        "a flag-off session's runtime edits must not reach the file"
    );

    // Session 2 — flag flipped on: the previously saved registry restores.
    {
        let mut f = Fixture::with_config(config("[session]\nrestore_bookmarks = true\n"));
        f.add_output(1, (1920, 1080));
        f.state().session_store.path = Some(path.clone());
        f.state().load_session();
        assert_eq!(f.state().bookmarks["saved"], [1.0, 2.0]);
    }
}

#[test]
fn session_restore_off_keeps_config_seeds() {
    let tmp = TempDir::new();
    let path = tmp.path().join("session.json");
    write_envelope(
        &path,
        BTreeMap::from([
            ("custom".to_string(), [1.0, 2.0]),
            ("1".to_string(), [9.0, 9.0]),
        ]),
    );

    let mut f = Fixture::with_config(config("[session]\nrestore_bookmarks = false\n"));
    f.add_output(1, (1920, 1080));
    f.state().session_store.path = Some(path);
    f.state().load_session();

    // The saved registry is not overlaid: seeds stand, saved-only names absent.
    assert!(!f.state().bookmarks.contains_key("custom"));
    assert_eq!(f.state().bookmarks["1"], [-1750.0, 1750.0]);
}

#[test]
fn session_restore_on_overlays_and_seeds_fill_gaps() {
    let tmp = TempDir::new();
    let path = tmp.path().join("session.json");
    write_envelope(
        &path,
        BTreeMap::from([
            ("custom".to_string(), [1.0, 2.0]),
            ("1".to_string(), [9.0, 9.0]),
        ]),
    );

    let mut f = Fixture::with_config(config("[session]\nrestore_bookmarks = true\n"));
    f.add_output(1, (1920, 1080));
    f.state().session_store.path = Some(path);
    f.state().load_session();

    // Restored names win, including over a config seed of the same name…
    assert_eq!(f.state().bookmarks["custom"], [1.0, 2.0]);
    assert_eq!(f.state().bookmarks["1"], [9.0, 9.0]);
    // …and seeds fill the names the save lacks.
    assert_eq!(f.state().bookmarks["2"], [1750.0, 1750.0]);
}

#[test]
fn reload_preserves_runtime_bookmark_reasserts_changed_and_drops_removed() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    // A runtime-only bookmark and a runtime override of a seeded one.
    f.state().bookmarks.insert("runtime".into(), [5.0, 6.0]);
    f.state().bookmarks.insert("1".into(), [999.0, 999.0]);

    // Reload with a full four-corner table where only "1" differs from the old
    // (default) config, and "4" is dropped from the config entirely.
    f.state().reload_config_from_contents(
        "[navigation.bookmarks]\n\
         \"1\" = [10, 20]\n\
         \"2\" = [1750, 1750]\n\
         \"3\" = [1750, -1750]\n",
    );

    // "runtime" was in neither config table → the runtime value survives.
    assert_eq!(f.state().bookmarks["runtime"], [5.0, 6.0]);
    // "1" changed in config → re-asserts over the runtime override.
    assert_eq!(f.state().bookmarks["1"], [10.0, 20.0]);
    // "4" was dropped from config → removed from the registry.
    assert!(!f.state().bookmarks.contains_key("4"));
    // Unchanged seeds stay.
    assert_eq!(f.state().bookmarks["2"], [1750.0, 1750.0]);

    // Reload queues a headless-output mode intent the fixture never drains.
    f.state().pending_mode_changes.clear();
}

#[test]
fn reload_with_unrelated_config_change_preserves_runtime_bookmarks() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    // Override a seeded corner and add a brand-new runtime-only bookmark.
    f.state().bookmarks.insert("1".into(), [111.0, 222.0]);
    f.state().bookmarks.insert("custom".into(), [7.0, 8.0]);

    // Reload with an edit that never touches [navigation.bookmarks]: the old
    // and new config both compile to the same corner-default table, so the
    // diff is empty and every runtime value rides through untouched.
    f.state()
        .reload_config_from_contents("[navigation]\ndrift = 0.5\n");

    assert_eq!(f.state().bookmarks["1"], [111.0, 222.0]);
    assert_eq!(f.state().bookmarks["custom"], [7.0, 8.0]);

    f.state().pending_mode_changes.clear();
}

#[test]
fn reload_removing_bookmarks_section_resets_untouched_names_to_corner_defaults() {
    let mut f = Fixture::with_config(config(
        "[navigation.bookmarks]\n\"1\" = [111, 222]\n\"3\" = [333, 444]\n",
    ));
    f.add_output(1, (1920, 1080));

    // Reload to a config with the whole section gone: the new table is the
    // compiled corner defaults, diffed against the old (custom, partial) one.
    f.state().reload_config_from_contents("");

    assert_eq!(f.state().bookmarks["1"], [-1750.0, 1750.0]);
    assert_eq!(f.state().bookmarks["3"], [1750.0, -1750.0]);
    // Names the old config never had also appear, filled with their defaults.
    assert_eq!(f.state().bookmarks["2"], [1750.0, 1750.0]);
    assert_eq!(f.state().bookmarks["4"], [-1750.0, -1750.0]);

    f.state().pending_mode_changes.clear();
}
