//! Every translation scenario again, far past the typed range: around 1e17,
//! where the grid is 16 px, and 1e24, where it is 2^27, on both sides of zero.
//! Nothing there has to look like the base run, but everything has to work:
//! each scenario returns, every wait in it ends within the fixture's tick cap,
//! the stage stays consistent, every stored number stays finite and the scene
//! comes to rest. At 1e17 the sizes it ends with stay within two grid steps of
//! the base run's.

use smithay::output::Output;
use smithay::utils::{Logical, Point, Size};

use driftwm::canvas::{CanvasLoc, MIN_ZOOM_FLOOR};
use driftwm::config::{Action, Direction};
use driftwm::window_ext::WindowExt;

use crate::state::{StageWindow, output_state};

use super::input_backend::{FakeDevice, pointer_to};
use super::translation::{
    BASE, Case, Origin, RESTORE_WINDOWS, SCENARIOS, save_and_restore, scene, settle_all,
};
use super::{Fixture, config, map_window, park_view, window_by_app_id};

/// Where the grid is 16 px.
const PAST_THE_LIMIT: f64 = 1e17;

/// Where the grid is 2^27 px, far wider than a viewport.
const PAST_A_VIEWPORT: f64 = 1e24;

/// Where the grid is about 1.8e13 px, wider than the longest step anything
/// takes at the zoom floor.
const PAST_EVERY_STEP: f64 = 1e29;

/// Two grid steps at 1e17.
const SIZE_SLACK: i32 = 32;

/// Scenarios whose sizes at 1e17 are not held to the base run's. Their press a
/// few px outside a window's edge lands on the 16 px grid inside the window,
/// so the border resize never starts: borders go by the grid that far out.
const PRESS_FINER_THAN_THE_GRID: [&str; 1] = ["resize with an anchored edge"];

/// Each number stored for `f`'s outputs, pointer, elements, widgets and
/// bookmarks that is not finite, named. That covers every output's view, its
/// saved returns, a zoom's anchor, edge-pan and momentum velocities, and each
/// window animation's rect. The scenarios land their motion before they
/// return, and landing clears an anchor, an edge pan and an animation, so
/// those show here only when one is left behind.
fn non_finite(f: &mut Fixture) -> Vec<String> {
    let mut found = Vec::new();
    let mut check = |what: String, values: &[f64]| {
        if values.iter().any(|v| !v.is_finite()) {
            found.push(format!("{what}: {values:?}"));
        }
    };
    let state = f.state();
    for output in state.space.outputs() {
        let name = output.name();
        let os = output_state(output);
        check(format!("{name} camera"), &[os.camera.x, os.camera.y]);
        check(format!("{name} zoom"), &[os.zoom]);
        if let Some(target) = os.camera_target {
            check(format!("{name} camera target"), &[target.x, target.y]);
        }
        if let Some(target) = os.zoom_target {
            check(format!("{name} zoom target"), &[target]);
        }
        let synced = os.synced_camera;
        check(format!("{name} synced camera"), &[synced.x(), synced.y()]);
        if let Some((camera, zoom)) = os.overview_return {
            check(
                format!("{name} overview return"),
                &[camera.x, camera.y, zoom],
            );
        }
        if let Some(back) = &os.fullscreen_return {
            let (camera, zoom) = (back.camera, back.zoom);
            check(
                format!("{name} fullscreen return"),
                &[camera.x, camera.y, zoom],
            );
        }
        if let Some(back) = &os.home_return {
            let (camera, zoom) = (back.camera, back.zoom);
            check(format!("{name} home return"), &[camera.x, camera.y, zoom]);
        }
        if let Some(anchor) = os.zoom_animation_anchor {
            let (canvas, screen) = (anchor.canvas, anchor.screen);
            check(
                format!("{name} zoom anchor"),
                &[canvas.x, canvas.y, screen.x, screen.y],
            );
        }
        if let Some(v) = os.edge_pan_velocity {
            check(format!("{name} edge-pan velocity"), &[v.x, v.y]);
        }
        if let Some(at) = os.edge_pan_screen_pos {
            check(format!("{name} edge-pan position"), &[at.x, at.y]);
        }
        let momentum = os.momentum.velocity;
        check(
            format!("{name} momentum velocity"),
            &[momentum.x, momentum.y],
        );
    }
    for (_, in_flight) in state.window_animations.scoping_entries() {
        if let Some((_, r)) = in_flight {
            check(
                "window animation".into(),
                &[r.loc.x, r.loc.y, r.size.w, r.size.h],
            );
        }
    }
    for (name, &[x, y]) in &state.bookmarks {
        check(format!("bookmark {name}"), &[x, y]);
    }
    let pointer = state.seat.get_pointer().unwrap().current_location();
    check("pointer".into(), &[pointer.x, pointer.y]);
    for w in state.stage.windows() {
        let name = w.app_id_or_class().unwrap_or_default();
        if let Some(at) = state.stage.position_of(w) {
            check(format!("{name} position"), &[at.x(), at.y()]);
        }
        if let Some(fill) = state.stage.fill_saved(w) {
            let b = fill.viewport_bounds;
            check(
                format!("{name} fill"),
                &[
                    fill.pre_fill_position.x(),
                    fill.pre_fill_position.y(),
                    fill.filled_at.x(),
                    fill.filled_at.y(),
                    b.x_low,
                    b.x_high,
                    b.y_low,
                    b.y_high,
                ],
            );
        }
    }
    for (output, entry) in state.stage.fullscreen_entries() {
        let at = entry.saved_location;
        check(format!("fullscreen on {output}"), &[at.x(), at.y()]);
    }
    for layer in &state.canvas_layers {
        if let Some(at) = layer.position {
            check(format!("{} widget", layer.namespace), &[at.x(), at.y()]);
        }
    }
    for recenter in state.pending_recenter.values() {
        if let Some(at) = recenter.target_center {
            check("pending recenter".into(), &[at.x, at.y]);
        }
    }
    for r in state.stable_snap_rects.values() {
        check(
            "stable snap rect".into(),
            &[r.x_low, r.x_high, r.y_low, r.y_high],
        );
    }
    found
}

/// Whatever is still moving in `f`, named.
fn still_moving(f: &mut Fixture) -> Vec<String> {
    let state = f.state();
    let mut moving = Vec::new();
    if state.window_animations.is_active() {
        moving.push("a window animation".to_string());
    }
    for output in state.space.outputs() {
        let name = output.name();
        let os = output_state(output);
        if os.camera_target.is_some() {
            moving.push(format!("a flight on {name}"));
        }
        if os.zoom_target.is_some() {
            moving.push(format!("a zoom on {name}"));
        }
        if os.momentum.coasting {
            moving.push(format!("a coast on {name}"));
        }
        if os.edge_pan_velocity.is_some() {
            moving.push(format!("an edge pan on {name}"));
        }
    }
    moving
}

/// An element's name, the size it has and the size it was last configured to.
type SizeRecord = (String, Size<i32, Logical>, Option<Size<i32, Logical>>);

/// Each element's [`SizeRecord`], by name.
fn sizes(f: &mut Fixture) -> Vec<SizeRecord> {
    let mut sizes: Vec<_> = f
        .state()
        .stage
        .windows()
        .map(|w| {
            let configured = w.toplevel().and_then(|t| t.with_pending_state(|s| s.size));
            (
                w.app_id_or_class().unwrap_or_default(),
                w.geometry().size,
                configured,
            )
        })
        .collect();
    sizes.sort_by(|a, b| a.0.cmp(&b.0));
    sizes
}

/// Run `case` around `origin` and report what went wrong: anything not
/// finite once it returned and again once a settle within the tick cap
/// returned, and anything still moving then. The stage invariants are
/// checked on the way.
fn sweep(case: &Case, origin: f64) -> (Fixture, Vec<String>) {
    let o = Origin::at(origin);
    let mut f = scene(case.toml, o);
    (case.scenario)(&mut f, o);
    f.state().verify_stage_invariants();
    let mut wrong = non_finite(&mut f);
    settle_all(&mut f);
    f.state().verify_stage_invariants();
    let settled = non_finite(&mut f);
    wrong.extend(settled.into_iter().map(|w| format!("once settled, {w}")));
    wrong.extend(still_moving(&mut f));
    let wrong = wrong
        .into_iter()
        .map(|w| format!("{} at {origin:e}: {w}", case.name))
        .collect();
    (f, wrong)
}

/// Where `far` strays from `base` by more than [`SIZE_SLACK`] in a size.
fn size_departures(name: &str, base: &[SizeRecord], far: &[SizeRecord]) -> Option<String> {
    let near = |a: Size<i32, Logical>, b: Size<i32, Logical>| {
        (a.w - b.w).abs() <= SIZE_SLACK && (a.h - b.h).abs() <= SIZE_SLACK
    };
    let close = base.len() == far.len()
        && base.iter().zip(far).all(|(b, f)| {
            b.0 == f.0
                && near(b.1, f.1)
                && match (b.2, f.2) {
                    (Some(b), Some(f)) => near(b, f),
                    (b, f) => b == f,
                }
        });
    (!close).then(|| format!("{name}: sizes {base:?} at the base, {far:?} far out"))
}

#[test]
fn every_scenario_works_and_keeps_its_sizes_past_the_typed_limit() {
    let mut wrong = Vec::new();
    for case in SCENARIOS {
        for side in [1.0, -1.0] {
            let (mut base, _) = sweep(case, side * BASE);
            let (mut far, far_wrong) = sweep(case, side * PAST_THE_LIMIT);
            wrong.extend(far_wrong);
            if PRESS_FINER_THAN_THE_GRID.contains(&case.name) {
                continue;
            }
            let name = format!("{} at {:e}", case.name, side * PAST_THE_LIMIT);
            wrong.extend(size_departures(&name, &sizes(&mut base), &sizes(&mut far)));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn every_scenario_works_where_the_grid_is_wider_than_a_viewport() {
    let mut wrong = Vec::new();
    for case in SCENARIOS {
        for side in [1.0, -1.0] {
            wrong.extend(sweep(case, side * PAST_A_VIEWPORT).1);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A session saved far out keeps nothing past the limit: the restore drops
/// the windows and the camera, and boots as if there were none.
#[test]
fn a_session_saved_past_the_limit_restores_no_window_and_no_camera() {
    for origin in [
        PAST_THE_LIMIT,
        -PAST_THE_LIMIT,
        PAST_A_VIEWPORT,
        -PAST_A_VIEWPORT,
    ] {
        let o = Origin::at(origin);
        let mut f = scene(RESTORE_WINDOWS, o);
        let (saved, mut restored) = save_and_restore(&mut f, o);
        assert_eq!(saved.entries.len(), 2, "precondition: both windows saved");
        assert!(
            saved.outputs.contains_key("HEADLESS-1"),
            "precondition: the camera saved"
        );
        let state = restored.state();
        assert_eq!(state.stage.windows().count(), 0, "at {origin:e}");
        assert!(
            state.session_store.durable_cameras.is_empty(),
            "at {origin:e}"
        );
    }
}

/// A 1920x1080 output under `toml` with its camera at `camera` and `zoom`, the
/// pointer on the view's centre.
fn far_view(toml: &str, camera: Point<f64, Logical>, zoom: f64) -> (Fixture, Output) {
    let mut f = Fixture::with_config(config(toml));
    let output = f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_view(&mut f, camera, zoom);
    f.state().update_output_from_camera();
    let centre = camera + Point::from((960.0 / zoom, 540.0 / zoom));
    pointer_to(&mut f, &FakeDevice::mouse(), centre);
    (f, output)
}

/// A pan outward from a camera so far out that a step is under half a grid
/// step changes nothing, and lands; so does a pan back.
#[test]
fn a_pan_where_a_step_is_finer_than_the_grid_leaves_the_camera_put() {
    let camera = Point::from((PAST_EVERY_STEP, -PAST_EVERY_STEP));
    let (mut f, _) = far_view("", camera, 1.0);
    for (way, directions) in [
        ("outward", [Direction::Right, Direction::Up]),
        ("back", [Direction::Left, Direction::Down]),
    ] {
        for dir in directions {
            f.state().execute_action(&Action::PanViewport(dir));
        }
        settle_all(&mut f);
        assert_eq!(f.state().camera(), camera, "after the pan {way}");
        assert!(non_finite(&mut f).is_empty(), "after the pan {way}");
    }
}

/// The longest nudge and resize steps the config allows, `i32::MAX` screen
/// px, and a pan step as long, taken outward at the zoom floor fifty times
/// over, from the origin, from 1e12 and from a camera far out: every step
/// lands and every number stays finite. From the origin and 1e12 the camera
/// and the window travel the whole way; far out a step is finer than the
/// grid, so there this only shows nothing overflows.
#[test]
fn many_maximum_steps_in_a_row_keep_everything_finite() {
    let toml = format!(
        "[navigation]\nnudge_step = {0}\nresize_step = {0}\npan_step = {0}.0\n",
        i32::MAX
    );
    for (camera, travels) in [
        (Point::from((0.0, 0.0)), true),
        (Point::from((1e12, -1e12)), true),
        (Point::from((PAST_EVERY_STEP, -PAST_EVERY_STEP)), false),
    ] {
        let (mut f, _) = far_view(&toml, camera, MIN_ZOOM_FLOOR);
        let id = f.add_client();
        map_window(&mut f, id, "w", (400, 300));
        let window = StageWindow::Client(window_by_app_id(&mut f, "w").unwrap());
        f.state()
            .map_window(window.clone(), CanvasLoc::rounded(camera), true);
        park_view(&mut f, camera, MIN_ZOOM_FLOOR);
        f.state().update_output_from_camera();
        let placed = f.state().stage.position_of(&window).unwrap();

        for round in 0..50 {
            for dir in [Direction::Right, Direction::Up] {
                for action in [
                    Action::PanViewport(dir.clone()),
                    Action::NudgeWindow(dir.clone()),
                    Action::GrowWindow(dir),
                ] {
                    f.state().execute_action(&action);
                    settle_all(&mut f);
                    let wrong = non_finite(&mut f);
                    assert!(
                        wrong.is_empty(),
                        "from {camera:?}, round {round}, after {action:?}: {}",
                        wrong.join(", ")
                    );
                }
            }
        }
        if travels {
            let panned = f.state().camera() - camera;
            let moved = f.state().stage.position_of(&window).unwrap();
            let moved = (moved.x() - placed.x(), moved.y() - placed.y());
            // A pan step is `i32::MAX` screen px, a thousand times that on the
            // canvas at the zoom floor. A nudge saturates at `i32::MAX` canvas
            // px. The first grow up stretches the window's 300 px to
            // `i32::MAX`, moving its top edge by the difference; the rest stop
            // there.
            let largest = f64::from(i32::MAX);
            let pan = 50.0 * largest * 1000.0;
            let nudged = 50.0 * largest;
            assert_eq!(
                ((panned.x, panned.y), moved),
                ((pan, -pan), (nudged, -(nudged + largest - 300.0))),
                "from {camera:?}: how far the camera panned and the window moved"
            );
        }
    }
}
