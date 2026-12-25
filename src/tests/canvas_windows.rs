//! `[canvas] size = "windows"`: the canvas is the box round the windows' frames,
//! each grown by `[snap] gap`, and the navigation anchors, grown to the largest
//! monitor's usable area.
//! Nothing fences a window; the box follows them, and a view the box shrank
//! away from flies back onto it.

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};
use wayland_client::protocol::wl_surface::WlSurface;

use driftwm::canvas::Chrome;
use driftwm::config::BTN_LEFT;

use super::client::ClientId;
use super::input_backend::{
    FakeDevice, key_press, key_release, pointer_to_screen, press, release, touch_down_screen_at,
    touch_motion_screen_at, touch_up, trackpad_pinch_begin, trackpad_pinch_end,
    trackpad_pinch_update, trackpad_swipe,
};
use super::{
    Fixture, MAX_TICKS, TICK, ack_but_keep_size, adopt_last_configure, config, map_top_panel,
    map_window, server_surface, window_by_app_id,
};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, WindowSelector};
use crate::state::{AdoptOrigin, DeferredAdopt, MapPending, StageWindow, output_state};

const WINDOWS: &str = "[canvas]\nsize = \"windows\"\n";

/// evdev code for Alt: Alt+drag moves a window, Alt+right-drag resizes it.
const KEY_LEFTALT: u32 = 56;

/// One 1920x1080 output under `extra` config, the canvas the windows' box.
/// `extra` goes first, so it may hold top-level keys.
fn fixture(extra: &str) -> (Fixture, Output) {
    let mut f = Fixture::with_config(config(&format!("{extra}\n{WINDOWS}")));
    let output = f.add_output(1, (1920, 1080));
    (f, output)
}

fn pt(x: f64, y: f64) -> Point<f64, Logical> {
    Point::from((x, y))
}

/// Map `app_id` at `size` on a client of its own, with its content top-left at
/// `at`.
fn window_at(
    f: &mut Fixture,
    app_id: &str,
    size: (u16, u16),
    at: (i32, i32),
) -> (ClientId, WlSurface, Window) {
    let id = f.add_client();
    let surface = map_window(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), at, true);
    // A loop pass, as follows every placement outside the tests.
    f.pump(1);
    (id, surface, window)
}

fn focus(f: &mut Fixture, window: &Window) {
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(window, serial);
}

fn close(f: &mut Fixture, id: ClientId, surface: &WlSurface) {
    f.client(id).window(surface).destroy();
    f.roundtrip(id);
}

/// The canvas rect's edges: left, top, right, bottom.
fn canvas(f: &mut Fixture) -> [f64; 4] {
    let r = f.state().canvas_bounds().expect("the windows' box");
    [r.left, r.top, r.right, r.bottom]
}

/// `element`'s frame's edges: left, top, right, bottom.
fn frame(f: &mut Fixture, element: &StageWindow) -> [f64; 4] {
    let loc = f.state().stage.position_of(element).unwrap();
    let size = driftwm::stage::StageElement::size(element);
    let Chrome { bar, border } = f.state().element_chrome(element);
    let (bar, border) = (f64::from(bar), f64::from(border));
    [
        loc.x() - border,
        loc.y() - bar - border,
        loc.x() + f64::from(size.w) + border,
        loc.y() + f64::from(size.h) + border,
    ]
}

/// Park `output`'s view with its usable centre on `at`, nothing in flight.
fn centre_on(f: &mut Fixture, output: &Output, at: (f64, f64), zoom: f64) {
    let u = f.state().usable_center_screen_on(output);
    let mut os = output_state(output);
    os.camera = pt(at.0 - u.x / zoom, at.1 - u.y / zoom);
    os.camera_target = None;
    os.zoom = zoom;
    os.zoom_target = None;
    os.zoom_animation_anchor = None;
    os.momentum.stop();
}

/// The canvas point `output`'s view lands its usable centre on.
fn landing_centre(f: &mut Fixture, output: &Output) -> Point<f64, Logical> {
    let (camera, zoom) = f.state().landing_view_on(output);
    let u = f.state().usable_center_screen_on(output);
    camera + u.downscale(zoom)
}

/// Whether anything steers `output`'s view.
fn in_flight(output: &Output) -> bool {
    let os = output_state(output);
    os.camera_target.is_some() || os.zoom_target.is_some() || os.zoom_animation_anchor.is_some()
}

/// Tick until nothing steers `output`'s view and no momentum coasts it.
fn come_to_rest(f: &mut Fixture, output: &Output) {
    for _ in 0..MAX_TICKS {
        if !in_flight(output) && output_state(output).momentum.velocity == Point::default() {
            return;
        }
        f.state().tick_viewports(TICK);
    }
    panic!("the view did not come to rest");
}

fn assert_near(got: Point<f64, Logical>, want: (f64, f64), why: &str) {
    assert!(
        (got.x - want.0).abs() < 1e-6 && (got.y - want.1).abs() < 1e-6,
        "{why}: {got:?}, wanted {want:?}"
    );
}

/// A 400x300 window at (-200, -150): its frame grown to 1920x1080.
const ROUND_A: [f64; 4] = [-960.0, -540.0, 960.0, 540.0];

#[test]
fn the_box_of_one_window_is_the_minimum_round_its_frame() {
    let (mut f, _) = fixture("");
    window_at(&mut f, "w", (400, 300), (1000, 500));

    assert_eq!(canvas(&mut f), [240.0, 110.0, 2160.0, 1190.0]);
}

#[test]
fn the_box_of_several_windows_is_their_frames_union() {
    let (mut f, _) = fixture("[decorations]\nborder_width = 5\n");
    window_at(&mut f, "a", (400, 300), (-3000, -2000));
    window_at(&mut f, "b", (400, 300), (2600, 1700));

    assert_eq!(canvas(&mut f), [-3017.0, -2017.0, 3017.0, 2017.0]);
}

#[test]
fn with_no_window_the_box_is_the_minimum_round_home() {
    let (mut f, _) = fixture("[navigation]\nhome = [3000, 500]\n");

    assert_eq!(canvas(&mut f), [2040.0, -1040.0, 3960.0, 40.0]);
}

#[test]
fn with_no_window_a_fractional_home_gives_whole_edges() {
    let (mut f, _) = fixture("[navigation]\nhome = [3000.5, 500.5]\n");

    assert_eq!(canvas(&mut f), [2041.0, -1041.0, 3961.0, 39.0]);
}

#[test]
fn a_stand_in_counts_title_bar_and_all() {
    let (mut f, _) = fixture("");
    window_at(&mut f, "a", (400, 300), (-200, -150));
    let sid = f
        .state()
        .insert_suspended_for_test(1, (5000, 0), Size::from((400, 300)), "s", "S");
    let s = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    let fs = frame(&mut f, &s);

    assert_eq!(fs, [5000.0, -25.0, 5400.0, 300.0], "test setup");

    assert_eq!(canvas(&mut f), [-212.0, -465.0, 5412.0, 615.0]);
    f.state().dismiss_suspended(sid);
}

#[test]
fn a_widget_does_not_count() {
    let (mut f, _) = fixture("[[window_rules]]\napp_id = \"nailed\"\nwidget = true\n");
    window_at(&mut f, "a", (400, 300), (-200, -150));
    let (_, _, nailed) = window_at(&mut f, "nailed", (400, 300), (5000, 0));
    assert!(
        f.state().stage.position_of(&nailed).unwrap().x() == 5000.0,
        "test setup: the widget sits far out"
    );

    assert_eq!(canvas(&mut f), ROUND_A);
}

#[test]
fn a_pinned_window_does_not_count() {
    let (mut f, _) = fixture("");
    window_at(&mut f, "a", (400, 300), (-200, -150));
    // Partly on screen, so it can be pinned, and reaching past the box.
    let (_, _, p) = window_at(&mut f, "p", (1000, 300), (300, -150));
    assert_ne!(canvas(&mut f), ROUND_A, "test setup: it counts unpinned");
    let id = f.state().stage.id_of(&p).unwrap().0;

    dispatch(
        Request::Pin {
            window: Some(WindowSelector::Id(id)),
            value: Some(true),
        },
        f.state(),
    )
    .unwrap();

    assert_eq!(canvas(&mut f), ROUND_A);
}

#[test]
fn a_fullscreen_window_does_not_count() {
    let (mut f, output) = fixture("");
    window_at(&mut f, "a", (400, 300), (3000, -150));
    centre_on(&mut f, &output, (0.0, 0.0), 1.0);
    let (id, surface, w) = window_at(&mut f, "w", (400, 300), (-200, -150));
    let alone = [2240.0, -540.0, 4160.0, 540.0];
    assert_ne!(canvas(&mut f), alone, "test setup: it counts on the canvas");

    f.client(id).window(&surface).set_fullscreen(None);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    assert!(f.state().is_window_fullscreen(&w), "test setup");

    assert_eq!(canvas(&mut f), alone);
}

#[test]
fn a_window_before_its_first_placement_does_not_count() {
    let (mut f, _) = fixture("");
    window_at(&mut f, "a", (400, 300), (-200, -150));
    let (_, _, seeded) = window_at(&mut f, "seeded", (400, 300), (5000, 0));

    f.state()
        .map_pending
        .insert(server_surface(&seeded), MapPending::default());

    assert_eq!(canvas(&mut f), ROUND_A);
}

#[test]
fn a_window_held_back_for_an_adoption_does_not_count() {
    let (mut f, _) = fixture("");
    window_at(&mut f, "a", (400, 300), (-200, -150));
    let (_, _, held) = window_at(&mut f, "held", (400, 300), (5000, 0));
    let sid =
        f.state()
            .insert_suspended_for_test(1, (-200, -150), Size::from((400, 300)), "s", "S");
    f.state().deferred_adoptions.push(DeferredAdopt {
        root: server_surface(&held),
        sid,
        origin: AdoptOrigin::FirstCommit,
    });

    assert_eq!(canvas(&mut f)[2], 960.0);

    f.state().deferred_adoptions.pop();
    f.state().dismiss_suspended(sid);
}

#[test]
fn the_minimum_follows_the_largest_monitor_whichever_came_first() {
    for sizes in [[(1920, 1080), (2560, 1440)], [(2560, 1440), (1920, 1080)]] {
        let mut f = Fixture::with_config(config(WINDOWS));
        f.add_output(1, sizes[0]);
        let second = f.add_output(2, sizes[1]);
        assert_eq!(
            canvas(&mut f),
            [-1280.0, -720.0, 1280.0, 720.0],
            "{sizes:?}"
        );

        if sizes[1] == (2560, 1440) {
            f.remove_output(&second);
            assert_eq!(
                canvas(&mut f),
                [-960.0, -540.0, 960.0, 540.0],
                "{sizes:?}: it went"
            );
        }
    }
}

/// A bar takes 30 px of the monitor; once it is unplugged the bar's client
/// goes, and the placeholder kept for the monitor shows its whole height again.
#[test]
fn the_minimum_ignores_the_placeholder_and_survives_the_last_unplug() {
    let (mut f, output) = fixture("");
    let bar = f.add_client();
    map_top_panel(&mut f, bar, 30);
    assert_eq!(canvas(&mut f), [-960.0, -525.0, 960.0, 525.0]);

    f.remove_output(&output);
    f.kill_client(bar);
    f.pump(5);

    assert_eq!(canvas(&mut f), [-960.0, -525.0, 960.0, 525.0]);
    // A monitor plugged back in retires the placeholder.
    f.add_output(2, (1920, 1080));
}

#[test]
fn a_bar_appearing_shrinks_the_minimum() {
    let (mut f, _) = fixture("");
    assert_eq!(canvas(&mut f), [-960.0, -540.0, 960.0, 540.0], "test setup");

    let bar = f.add_client();
    map_top_panel(&mut f, bar, 30);

    assert_eq!(canvas(&mut f), [-960.0, -525.0, 960.0, 525.0]);
}

/// 2560x1440 at scale 1.25 is 2048x1152 logical px.
#[test]
fn the_minimum_of_a_scaled_monitor_is_its_logical_area() {
    let mut f = Fixture::with_config(config(WINDOWS));
    f.add_output_scaled(1, (2560, 1440), 1.25);

    assert_eq!(canvas(&mut f), [-1024.0, -576.0, 1024.0, 576.0]);
}

#[test]
fn a_monitor_turned_by_the_config_turns_the_minimum() {
    let (mut f, _) = fixture("");

    f.state().reload_config_from_contents(&format!(
        "{WINDOWS}\n[[outputs]]\nname = \"HEADLESS-1\"\ntransform = \"90\"\n"
    ));

    assert_eq!(canvas(&mut f), [-540.0, -960.0, 540.0, 960.0]);
    // The reload queues the backend's mode pick, which the fixture has none for.
    f.state().pending_mode_changes.clear();
}

#[test]
fn a_swipe_stops_with_the_centre_on_the_box() {
    let (mut f, output) = fixture("");
    window_at(&mut f, "a", (400, 300), (-200, -150));
    centre_on(&mut f, &output, (0.0, 0.0), 1.0);

    trackpad_swipe(&mut f, 3, pt(6000.0, 0.0), 60);
    come_to_rest(&mut f, &output);

    assert_near(
        f.state().viewport_center_canvas(),
        (-960.0, 0.0),
        "the left edge",
    );
}

/// Alt+drag from screen `from` through `path`, keys and button held.
fn drag_by(f: &mut Fixture, mouse: &FakeDevice, from: (f64, f64), path: &[(f64, f64)]) {
    key_press(f, KEY_LEFTALT);
    pointer_to_screen(f, mouse, from.into());
    press(f, mouse, BTN_LEFT);
    for &p in path {
        pointer_to_screen(f, mouse, p.into());
        f.pump(1);
    }
}

fn let_go(f: &mut Fixture, mouse: &FakeDevice) {
    release(f, mouse, BTN_LEFT);
    key_release(f, KEY_LEFTALT);
    f.pump(1);
}

#[test]
fn a_drag_outward_goes_where_the_cursor_takes_it_and_the_box_follows() {
    let (mut f, output) = fixture("");
    window_at(&mut f, "c", (400, 300), (-200, -150));
    let (_, _, w) = window_at(&mut f, "w", (400, 300), (-200, -150));
    centre_on(&mut f, &output, (0.0, 0.0), 0.25);
    assert_eq!(canvas(&mut f), ROUND_A, "test setup");
    let mouse = FakeDevice::mouse();

    drag_by(&mut f, &mouse, (960.0, 540.0), &[(400.0, 540.0)]);
    let_go(&mut f, &mouse);

    let moved = frame(&mut f, &StageWindow::Client(w));
    assert_eq!(moved[0], -2440.0, "no fence stopped it");
    assert_eq!(canvas(&mut f)[0], -2452.0, "the box follows it");
}

/// `w` dragged by Alt into the left edge zone and held there while the view
/// pans after it.
fn carry_out_left(f: &mut Fixture, mouse: &FakeDevice, ticks: usize) {
    drag_by(f, mouse, (960.0, 540.0), &[(50.0, 540.0)]);
    for _ in 0..ticks {
        f.state().tick_viewports(TICK);
        f.pump(1);
    }
}

#[test]
fn edge_pan_follows_a_window_dragged_out_and_the_window_leads() {
    let (mut f, output) = fixture("");
    window_at(&mut f, "c", (400, 300), (-200, -150));
    let (_, _, w) = window_at(&mut f, "w", (400, 300), (-200, -150));
    centre_on(&mut f, &output, (0.0, 0.0), 1.0);
    let mouse = FakeDevice::mouse();

    carry_out_left(&mut f, &mouse, 300);

    let centre = f.state().viewport_center_canvas();
    let out = frame(&mut f, &StageWindow::Client(w));
    assert!(centre.x < -1500.0, "the view went with it: {centre:?}");
    assert!(out[0] < centre.x, "the window leads: {out:?} {centre:?}");
    assert_eq!(canvas(&mut f)[0], out[0] - 12.0);
    let_go(&mut f, &mouse);
}

/// `a` in the middle, `b` far right, the view on `b`'s right half.
fn a_and_b_far_right(f: &mut Fixture, output: &Output) -> (Window, ClientId, WlSurface) {
    let (_, _, a) = window_at(f, "a", (400, 300), (-200, -150));
    let (id, surface, _) = window_at(f, "b", (400, 300), (3000, -150));
    focus(f, &a);
    centre_on(f, output, (3300.0, 0.0), 1.0);
    f.pump(1);
    (a, id, surface)
}

#[test]
fn closing_the_outermost_window_flies_a_view_left_outside_onto_the_box() {
    let (mut f, output) = fixture("");
    let (_, id, surface) = a_and_b_far_right(&mut f, &output);
    close(&mut f, id, &surface);
    assert!(in_flight(&output), "a flight is armed");
    come_to_rest(&mut f, &output);

    assert_near(
        f.state().viewport_center_canvas(),
        (960.0, 0.0),
        "the nearest point of the box",
    );
}

#[test]
fn a_close_flies_an_output_that_is_not_the_active_one() {
    let (mut f, first) = fixture("");
    let second = f.add_output(2, (1920, 1080));
    let (_, id, surface) = a_and_b_far_right(&mut f, &first);
    centre_on(&mut f, &first, (0.0, 0.0), 1.0);
    centre_on(&mut f, &second, (3300.0, 0.0), 1.0);
    assert_ne!(
        f.state().active_output().as_ref(),
        Some(&second),
        "test setup"
    );

    close(&mut f, id, &surface);

    assert_near(landing_centre(&mut f, &second), (960.0, 0.0), "the second");
    assert_near(
        landing_centre(&mut f, &first),
        (0.0, 0.0),
        "the first stays",
    );
}

#[test]
fn a_close_during_a_zoom_flight_lands_on_the_box_at_the_flights_zoom() {
    let (mut f, output) = fixture("");
    let (_, id, surface) = a_and_b_far_right(&mut f, &output);
    let u = f.state().usable_center_screen_on(&output);
    f.state()
        .set_camera_anchor(&output, pt(3300.0, 0.0), u, 0.5);

    close(&mut f, id, &surface);
    come_to_rest(&mut f, &output);

    assert_eq!(f.state().zoom(), 0.5);
    assert_near(
        f.state().viewport_center_canvas(),
        (960.0, 0.0),
        "the nearest point of the box",
    );
}

#[test]
fn a_view_already_outside_is_left_alone() {
    let (mut f, output) = fixture("");
    let (_, id, surface) = a_and_b_far_right(&mut f, &output);
    let reply = dispatch(Request::Camera(Some((8000.0, 0.0))), f.state());
    assert!(reply.is_ok(), "{reply:?}");
    come_to_rest(&mut f, &output);
    let outside = f.state().viewport_center_canvas();
    assert!(outside.x > 3400.0, "test setup: {outside:?}");

    close(&mut f, id, &surface);

    assert!(!in_flight(&output));
    assert_near(
        f.state().viewport_center_canvas(),
        (outside.x, outside.y),
        "it stays",
    );
}

/// `b` dragged 560 px inward from under the view's centre: nothing flies while
/// the button is down, and at the release the view, inside the box from
/// before the drag, flies onto the box the drag left.
#[test]
fn at_a_drag_release_the_view_is_judged_against_the_box_before_the_drag() {
    let (mut f, output) = fixture("");
    a_and_b_far_right(&mut f, &output);
    centre_on(&mut f, &output, (3200.0, 0.0), 1.0);
    let mouse = FakeDevice::mouse();

    drag_by(
        &mut f,
        &mouse,
        (960.0, 540.0),
        &[(680.0, 540.0), (400.0, 540.0)],
    );
    assert_eq!(canvas(&mut f)[2], 2852.0, "test setup: the box shrank");
    assert!(!in_flight(&output), "nothing flies during the drag");

    let_go(&mut f, &mouse);
    come_to_rest(&mut f, &output);

    assert_near(
        f.state().viewport_center_canvas(),
        (2852.0, 0.0),
        "onto the box",
    );
}

/// Edge-pan carries the view out after `w`; `w` is then dragged back to the
/// right of the screen, leaving the view outside the box, and let go.
#[test]
fn a_view_edge_pan_carried_out_flies_back_when_the_window_is_dragged_home() {
    let (mut f, output) = fixture("");
    window_at(&mut f, "c", (400, 300), (-200, -150));
    window_at(&mut f, "w", (400, 300), (-200, -150));
    centre_on(&mut f, &output, (0.0, 0.0), 1.0);
    let mouse = FakeDevice::mouse();
    carry_out_left(&mut f, &mouse, 300);
    let carried = f.state().viewport_center_canvas();
    assert!(carried.x < -1000.0, "test setup: {carried:?}");

    pointer_to_screen(&mut f, &mouse, pt(1500.0, 540.0));
    f.pump(1);
    let left = canvas(&mut f)[0];
    assert!(left > carried.x, "test setup: the view is outside: {left}");
    assert!(!in_flight(&output), "nothing flies during the drag");
    let_go(&mut f, &mouse);
    come_to_rest(&mut f, &output);

    assert_near(
        f.state().viewport_center_canvas(),
        (left, 0.0),
        "onto the box",
    );
}

/// A stand-in on the right, its right edge 50 px right of the view's centre,
/// resized 200 px narrower by Alt+right-drag from its right edge.
#[test]
fn nothing_flies_during_a_stand_ins_resize() {
    let (mut f, output) = fixture("");
    window_at(&mut f, "a", (400, 300), (-200, -150));
    let sid =
        f.state()
            .insert_suspended_for_test(1, (2000, -150), Size::from((400, 300)), "s", "S");
    centre_on(&mut f, &output, (2350.0, 0.0), 1.0);
    f.pump(1);
    let mouse = FakeDevice::mouse();
    key_press(&mut f, KEY_LEFTALT);
    pointer_to_screen(&mut f, &mouse, pt(990.0, 540.0));
    press(&mut f, &mouse, driftwm::config::BTN_RIGHT);
    pointer_to_screen(&mut f, &mouse, pt(790.0, 540.0));
    f.pump(1);
    assert_eq!(canvas(&mut f)[2], 2212.0, "test setup: the box shrank");
    assert!(!in_flight(&output), "nothing flies during the resize");

    release(&mut f, &mouse, driftwm::config::BTN_RIGHT);
    key_release(&mut f, KEY_LEFTALT);
    f.pump(1);
    come_to_rest(&mut f, &output);

    assert_near(
        f.state().viewport_center_canvas(),
        (2212.0, 0.0),
        "onto the box at the release",
    );
    f.state().dismiss_suspended(sid);
}

#[test]
fn a_fullscreen_output_does_not_fly() {
    let (mut f, output) = fixture("");
    let (_, id, surface) = a_and_b_far_right(&mut f, &output);
    let (fid, fsurface, fw) = window_at(&mut f, "f", (400, 300), (3100, -150));
    f.client(fid).window(&fsurface).set_fullscreen(None);
    f.double_roundtrip(fid);
    adopt_last_configure(&mut f, fid, &fsurface);
    assert!(f.state().is_window_fullscreen(&fw), "test setup");
    let camera = f.state().camera();

    close(&mut f, id, &surface);

    assert!(!in_flight(&output));
    assert_eq!(f.state().camera(), camera);
}

/// The placeholder kept for an unplugged monitor holds the view it comes back
/// with: a close while it is unplugged flies nothing.
#[test]
fn the_placeholder_of_an_unplugged_monitor_does_not_fly() {
    let (mut f, output) = fixture("");
    let (_, id, surface) = a_and_b_far_right(&mut f, &output);
    f.remove_output(&output);
    assert!(
        f.state().disconnected_outputs.contains(&output.name()),
        "test setup"
    );

    close(&mut f, id, &surface);

    assert!(!in_flight(&output));
    f.add_output(2, (1920, 1080));
}

/// A border of 100 makes `b`'s frame reach 3500, the view's centre at 3450; a
/// reload taking the border away shrinks the box past the centre.
#[test]
fn a_reload_flies_nothing() {
    let (mut f, output) = fixture("[decorations]\nborder_width = 100\n");
    a_and_b_far_right(&mut f, &output);
    centre_on(&mut f, &output, (3450.0, 0.0), 1.0);
    f.pump(1);
    assert_eq!(canvas(&mut f)[2], 3512.0, "test setup");

    f.state().reload_config_from_contents(WINDOWS);
    // The headless fixture has no backend to drain a queued mode intent.
    f.state().pending_mode_changes.clear();
    f.pump(1);

    assert_eq!(canvas(&mut f)[2], 3412.0, "test setup: the box shrank");
    assert!(!in_flight(&output));
    assert_near(
        f.state().viewport_center_canvas(),
        (3450.0, 0.0),
        "it stays",
    );
}

/// A stand-in far out where no output shows it; the second output's view
/// between it and `a`. The stand-in is moved to the far left with nothing
/// marking a redraw, as a client shrinking off the view leaves it: no output
/// showed it before or after, yet the border moved on both.
#[test]
fn a_box_change_no_output_shows_dirties_every_output_and_flies() {
    let (mut f, first) = fixture("");
    let second = f.add_output(2, (1920, 1080));
    for output in [&first, &second] {
        f.state().active_outputs.insert(output.clone());
    }
    window_at(&mut f, "a", (400, 300), (-200, -150));
    let sid =
        f.state()
            .insert_suspended_for_test(1, (6000, -150), Size::from((400, 300)), "s", "S");
    let s = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    centre_on(&mut f, &first, (0.0, 0.0), 1.0);
    centre_on(&mut f, &second, (4000.0, 0.0), 1.0);
    f.pump(1);
    f.state().redraws_needed.clear();

    f.state().stage.set_position(&s, (-3200, -150));
    f.pump(1);

    assert!(f.state().redraws_needed.contains(&first));
    assert!(f.state().redraws_needed.contains(&second));
    assert_near(
        landing_centre(&mut f, &second),
        (212.0, 0.0),
        "the second flies",
    );
    assert_near(
        landing_centre(&mut f, &first),
        (0.0, 0.0),
        "the first stays",
    );
    f.state().dismiss_suspended(sid);
}

/// Home lies far right of the only window; a monitor plugged in starts on the
/// box's nearest point, the box grown by the monitor's own size.
#[test]
fn a_new_output_starts_on_the_box_when_home_is_outside_it() {
    let mut f = Fixture::with_config(config(&format!(
        "[navigation]\nhome = [6000, 0]\n\n{WINDOWS}"
    )));
    f.add_output(1, (1280, 720));
    window_at(&mut f, "a", (400, 300), (-200, -150));

    let second = f.add_output(2, (1920, 1080));

    assert_eq!(output_state(&second).camera, pt(0.0, -540.0));
}

#[test]
fn at_boot_the_first_output_starts_on_the_box_when_home_is_outside_it() {
    let mut f = Fixture::with_config(config(&format!(
        "[navigation]\nhome = [6000, 0]\n\n{WINDOWS}"
    )));
    let sid =
        f.state()
            .insert_suspended_for_test(1, (-200, -150), Size::from((400, 300)), "s", "S");

    let output = f.add_output(1, (1920, 1080));

    assert_eq!(output_state(&output).camera, pt(0.0, -540.0));
    f.state().dismiss_suspended(sid);
}

/// `surface`'s client reads what the compositor sent and draws the last size
/// asked for.
fn answer(f: &mut Fixture, id: ClientId, surface: &WlSurface) {
    f.double_roundtrip(id);
    adopt_last_configure(f, id, surface);
}

/// `a` in the middle, `b` far right with the view centred on it, focused.
fn a_and_b_on_b(f: &mut Fixture, output: &Output) -> (ClientId, WlSurface, Window) {
    window_at(f, "a", (400, 300), (-200, -150));
    let (id, surface, b) = window_at(f, "b", (400, 300), (3000, -150));
    focus(f, &b);
    centre_on(f, output, (3200.0, 0.0), 1.0);
    f.pump(1);
    (id, surface, b)
}

/// Before `b`'s client answers, the loop passes over the fit; then it draws
/// the fitted size and the view settles on it.
fn assert_lands_on_fitted_b(f: &mut Fixture, output: &Output, id: ClientId, surface: &WlSurface) {
    f.pump(2);
    assert_near(
        landing_centre(f, output),
        (3200.0, 0.0),
        "before the answer",
    );
    answer(f, id, surface);
    come_to_rest(f, output);
    assert_near(
        f.state().viewport_center_canvas(),
        (3200.0, 0.0),
        "after it",
    );
    assert_eq!(canvas(f)[2], 4172.0, "the box holds the fitted frame");
}

#[test]
fn fitting_the_outermost_window_lands_the_view_on_it() {
    let (mut f, output) = fixture("");
    let (id, surface, b) = a_and_b_on_b(&mut f, &output);

    f.state().fit_window(&b);

    assert_lands_on_fitted_b(&mut f, &output, id, &surface);
}

#[test]
fn a_snapped_fit_of_the_outermost_window_lands_the_view_on_it() {
    let (mut f, output) = fixture("");
    let (id, surface, b) = a_and_b_on_b(&mut f, &output);

    f.state().fit_window_snapped(&b);

    assert_lands_on_fitted_b(&mut f, &output, id, &surface);
}

#[test]
fn a_maximize_request_from_the_outermost_window_lands_the_view_on_it() {
    let (mut f, output) = fixture("");
    let (id, surface, _) = a_and_b_on_b(&mut f, &output);

    f.client(id).window(&surface).set_maximized();
    f.roundtrip(id);

    assert_lands_on_fitted_b(&mut f, &output, id, &surface);
}

/// The client acks the fit in one pass and draws it in a later one, as a
/// toolkit that acks on receipt and repaints on its next frame does.
#[test]
fn a_fit_acked_but_not_yet_drawn_still_counts_at_the_fitted_size() {
    let (mut f, output) = fixture("");
    let (id, surface, b) = a_and_b_on_b(&mut f, &output);
    f.state().fit_window(&b);
    f.double_roundtrip(id);
    let (w, h) = f
        .client(id)
        .window(&surface)
        .configures_received
        .last()
        .unwrap()
        .1
        .size;

    let window = f.client(id).window(&surface);
    window.set_size(w as u16, h as u16);
    window.ack_last();
    f.roundtrip(id);
    f.pump(2);
    assert_near(landing_centre(&mut f, &output), (3200.0, 0.0), "acked");

    let window = f.client(id).window(&surface);
    window.attach_new_buffer();
    window.commit();
    f.double_roundtrip(id);
    come_to_rest(&mut f, &output);
    assert_near(f.state().viewport_center_canvas(), (3200.0, 0.0), "drawn");
}

/// The box's right edge, 3412, the gap past `b`'s, under the view's centre.
fn at_bs_wall(f: &mut Fixture, output: &Output) -> (ClientId, WlSurface, Window) {
    let (id, surface, b) = a_and_b_on_b(f, output);
    centre_on(f, output, (3412.0, 0.0), 1.0);
    f.pump(1);
    (id, surface, b)
}

#[test]
fn growing_the_outermost_window_inward_flies_no_view_at_its_wall() {
    let (mut f, output) = fixture("");
    let (id, surface, _) = at_bs_wall(&mut f, &output);

    f.state()
        .execute_action(&driftwm::config::Action::GrowWindow(
            driftwm::config::Direction::Left,
        ));
    f.pump(2);
    assert!(!in_flight(&output), "before the answer");
    answer(&mut f, id, &surface);

    assert!(!in_flight(&output), "after it");
    assert_eq!(canvas(&mut f)[2], 3412.0);
}

/// The client acks the step and draws its old size once more: at the place the
/// step gave the window that one ends short of the wall.
#[test]
fn an_old_frame_after_the_ack_of_a_step_flies_no_view_at_the_wall() {
    let (mut f, output) = fixture("");
    let (id, surface, _) = at_bs_wall(&mut f, &output);

    f.state()
        .execute_action(&driftwm::config::Action::GrowWindow(
            driftwm::config::Direction::Left,
        ));
    ack_but_keep_size(&mut f, id, &surface);
    f.pump(2);

    assert!(!in_flight(&output));
    assert_eq!(canvas(&mut f)[2], 3412.0);
}

#[test]
fn msg_resize_of_the_outermost_window_flies_no_view_at_its_wall() {
    let (mut f, output) = fixture("");
    let (id, surface, b) = at_bs_wall(&mut f, &output);
    let wid = f.state().stage.id_of(&b).unwrap().0;

    dispatch(
        Request::Resize {
            window: Some(WindowSelector::Id(wid)),
            to: Some((600, 300)),
        },
        f.state(),
    )
    .unwrap();
    f.pump(2);
    assert!(!in_flight(&output), "before the answer");
    answer(&mut f, id, &surface);

    assert!(!in_flight(&output), "after it");
    assert_eq!(canvas(&mut f)[2], 3512.0);
}

/// A terminal rounding the size asked for down to a whole cell.
#[test]
fn a_client_drawing_less_than_asked_gets_the_box_on_what_it_drew() {
    let (mut f, output) = fixture("");
    let (id, surface, b) = at_bs_wall(&mut f, &output);
    let wid = f.state().stage.id_of(&b).unwrap().0;

    dispatch(
        Request::Resize {
            window: Some(WindowSelector::Id(wid)),
            to: Some((600, 300)),
        },
        f.state(),
    )
    .unwrap();
    super::ack_with_size(&mut f, id, &surface, (550, 300));
    f.pump(1);

    assert_eq!(canvas(&mut f)[2], 3462.0);
}

/// `b` fitted with its client's answer drawn, the second output's view resting
/// right of the fitted frame, outside the box.
fn fitted_b_and_a_view_outside(
    f: &mut Fixture,
    first: &Output,
) -> (Output, ClientId, WlSurface, Window) {
    let (id, surface, b) = a_and_b_on_b(f, first);
    let second = f.add_output(2, (1920, 1080));
    f.state().fit_window(&b);
    answer(f, id, &surface);
    centre_on(f, &second, (4500.0, 0.0), 1.0);
    f.pump(1);
    assert_eq!(canvas(f)[2], 4172.0, "test setup");
    (second, id, surface, b)
}

fn assert_left_alone(f: &mut Fixture, second: &Output, id: ClientId, surface: &WlSurface) {
    f.pump(2);
    answer(f, id, surface);
    f.pump(1);
    assert!(!in_flight(second));
    assert_near(landing_centre(f, second), (4500.0, 0.0), "it stays");
}

#[test]
fn an_unfit_leaves_a_view_that_was_outside() {
    let (mut f, first) = fixture("");
    let (second, id, surface, b) = fitted_b_and_a_view_outside(&mut f, &first);

    f.state().unfit_window(&b);

    assert_left_alone(&mut f, &second, id, &surface);
}

#[test]
fn a_fullscreen_exit_leaves_a_view_that_was_outside() {
    let (mut f, first) = fixture("");
    let second = f.add_output(2, (1920, 1080));
    let (id, surface, b) = a_and_b_on_b(&mut f, &first);
    f.client(id).window(&surface).set_fullscreen(None);
    f.double_roundtrip(id);
    answer(&mut f, id, &surface);
    assert!(f.state().is_window_fullscreen(&b), "test setup");
    centre_on(&mut f, &second, (4500.0, 0.0), 1.0);
    f.pump(1);

    f.client(id).window(&surface).unset_fullscreen();
    f.roundtrip(id);

    assert_left_alone(&mut f, &second, id, &surface);
}

#[test]
fn a_fill_flies_no_view_at_the_windows_wall() {
    let (mut f, output) = fixture("");
    let (id, surface, b) = at_bs_wall(&mut f, &output);

    f.state().fill_window(&b);
    f.pump(2);
    assert!(!in_flight(&output), "before the answer");
    answer(&mut f, id, &surface);

    assert!(!in_flight(&output), "after it");
}

#[test]
fn an_unfill_leaves_a_view_that_was_outside() {
    let (mut f, first) = fixture("");
    let second = f.add_output(2, (1920, 1080));
    let (id, surface, b) = at_bs_wall(&mut f, &first);
    f.state().fill_window(&b);
    answer(&mut f, id, &surface);
    let right = canvas(&mut f)[2];
    assert!(right > 4000.0 && right < 4500.0, "test setup: {right}");
    centre_on(&mut f, &second, (4500.0, 0.0), 1.0);
    f.pump(1);

    f.state().unfill_window(&b);

    assert_left_alone(&mut f, &second, id, &surface);
}

/// A swipe by `dx` from `from` at `zoom`, until the view rests at the wall.
fn swipe_to_the_wall(f: &mut Fixture, output: &Output, from: f64, dx: f64, zoom: f64) {
    centre_on(f, output, (from, 0.0), zoom);
    trackpad_swipe(f, 3, pt(dx, 0.0), 60);
    come_to_rest(f, output);
}

/// At these zooms the centre read back off a camera at the wall lands a
/// fraction of a pixel outside the edge it was held on: -2012 on the left at
/// 0.9, -948 on the right at 1.1.
#[test]
fn a_view_resting_at_the_wall_flies_when_the_window_there_closes() {
    for (zoom, left, right, from, dx, wall, landed) in [
        (
            0.9,
            (-2000, -150),
            (1000, -150),
            0.0,
            6000.0,
            -2012.0,
            240.0,
        ),
        (
            1.1,
            (-4000, -150),
            (-1360, -150),
            -2500.0,
            -6000.0,
            -948.0,
            -2840.0,
        ),
    ] {
        let (mut f, output) = fixture("");
        let (lid, lsurface, _) = window_at(&mut f, "l", (400, 300), left);
        let (rid, rsurface, _) = window_at(&mut f, "r", (400, 300), right);
        swipe_to_the_wall(&mut f, &output, from, dx, zoom);
        let centre = f.state().viewport_center_canvas();
        assert!((centre.x - wall).abs() < 1e-9, "test setup: {centre:?}");

        if dx > 0.0 {
            close(&mut f, lid, &lsurface);
        } else {
            close(&mut f, rid, &rsurface);
        }

        assert!(in_flight(&output), "zoom {zoom}: a flight is armed");
        come_to_rest(&mut f, &output);
        assert_near(
            f.state().viewport_center_canvas(),
            (landed, 0.0),
            &format!("zoom {zoom}"),
        );
    }
}

/// The first close flies the view onto the right edge at -988, where its
/// centre reads back a hair outside; the second shrinks the box past it.
#[test]
fn a_view_flown_onto_an_edge_flies_again_at_the_next_shrink() {
    let (mut f, output) = fixture("");
    window_at(&mut f, "a", (400, 300), (-5000, -150));
    let (mid, msurface, _) = window_at(&mut f, "m", (400, 300), (-1400, -150));
    let (bid, bsurface, _) = window_at(&mut f, "b", (400, 300), (2000, -150));
    centre_on(&mut f, &output, (1000.0, 0.0), 1.1);
    f.pump(1);
    close(&mut f, bid, &bsurface);
    come_to_rest(&mut f, &output);
    let centre = f.state().viewport_center_canvas();
    assert!((centre.x + 988.0).abs() < 1e-9, "test setup: {centre:?}");

    close(&mut f, mid, &msurface);

    assert!(in_flight(&output), "a flight is armed");
    come_to_rest(&mut f, &output);
    assert_near(
        f.state().viewport_center_canvas(),
        (-3840.0, 0.0),
        "the box round `a`",
    );
}

/// `b` closes halfway through a pinch over empty canvas above it: nothing flies
/// while the fingers are down; once they lift, the view, left outside the box,
/// flies onto it at the zoom the pinch ended at.
fn assert_flies_after_the_pinch(
    f: &mut Fixture,
    output: &Output,
    pinch_with_a_close_halfway: impl FnOnce(&mut Fixture) -> bool,
) {
    let flew_during = pinch_with_a_close_halfway(f);
    assert!(!flew_during, "nothing flies while the fingers are down");
    let zoom = f.state().zoom();
    assert!(zoom < 0.95, "test setup: the pinch zoomed out to {zoom}");

    f.pump(1);
    assert!(in_flight(output), "a flight is armed once they lift");
    come_to_rest(f, output);

    assert_eq!(f.state().zoom(), zoom, "the pinch's zoom is kept");
    let centre = f.state().viewport_center_canvas();
    assert!((centre.x - 960.0).abs() < 1e-6, "onto the box: {centre:?}");
}

#[test]
fn a_box_shrinking_during_a_trackpad_pinch_flies_the_view_only_after_it() {
    let (mut f, output) = fixture("");
    let (id, surface, _) = a_and_b_on_b(&mut f, &output);
    let a = window_by_app_id(&mut f, "a").unwrap();
    // A close of the focused window would navigate.
    focus(&mut f, &a);
    pointer_to_screen(&mut f, &FakeDevice::mouse(), pt(960.0, 100.0));

    assert_flies_after_the_pinch(&mut f, &output, |f| {
        trackpad_pinch_begin(f, 2);
        trackpad_pinch_update(f, 0.9);
        close(f, id, &surface);
        let flew = in_flight(&output);
        trackpad_pinch_update(f, 0.8);
        trackpad_pinch_end(f);
        flew || in_flight(&output)
    });
}

#[test]
fn a_box_shrinking_during_a_touchscreen_pinch_flies_the_view_only_after_it() {
    let (mut f, output) = fixture("");
    let (id, surface, _) = a_and_b_on_b(&mut f, &output);
    let a = window_by_app_id(&mut f, "a").unwrap();
    focus(&mut f, &a);
    let finger = |half: f64, side: f64| pt(960.0 + side * half, 100.0);

    assert_flies_after_the_pinch(&mut f, &output, |f| {
        let mut flew = false;
        touch_down_screen_at(f, finger(200.0, -1.0), 0, 1_000);
        touch_down_screen_at(f, finger(200.0, 1.0), 1, 1_000);
        for step in 1..=12u32 {
            let half = 200.0 - 100.0 * f64::from(step) / 12.0;
            let t = 1_000 + step * 10;
            touch_motion_screen_at(f, finger(half, -1.0), 0, t);
            touch_motion_screen_at(f, finger(half, 1.0), 1, t);
            if step == 6 {
                close(f, id, &surface);
            }
            flew |= in_flight(&output);
        }
        touch_up(f, 0);
        touch_up(f, 1);
        flew || in_flight(&output)
    });
}

/// `a` in the middle, `b` 400x300 at (3000, 1500), right of and below every
/// other window, the view centred on it: `b` spans screen x 760 to 1160 and y
/// 390 to 690, and the box's right and bottom edges are its own.
fn b_far_right_and_below(f: &mut Fixture, output: &Output) -> (ClientId, WlSurface, StageWindow) {
    window_at(f, "a", (400, 300), (-200, -150));
    let (id, surface, b) = window_at(f, "b", (400, 300), (3000, 1500));
    centre_on(f, output, (3200.0, 1650.0), 1.0);
    f.pump(1);
    assert_eq!(canvas(f), [-212.0, -162.0, 3412.0, 1812.0], "test setup");
    (id, surface, StageWindow::Client(b))
}

/// Run `op` and let a loop pass go by before `b`'s client answers what it was
/// sent, then one after: the box's edge `edge` beside `b`'s frame's on each.
fn step_answered_late(
    f: &mut Fixture,
    (id, surface): (ClientId, &WlSurface),
    b: &StageWindow,
    edge: usize,
    op: impl FnOnce(&mut Fixture),
) -> [(f64, f64); 2] {
    let configures = f.client(id).window(surface).configures_received.len();
    op(f);
    f.pump(1);
    let before = (canvas(f)[edge], frame(f, b)[edge]);
    f.double_roundtrip(id);
    let received = &f.client(id).window(surface).configures_received;
    if received.len() > configures {
        if received.last().unwrap().1.size == (0, 0) {
            ack_but_keep_size(f, id, surface);
        } else {
            adopt_last_configure(f, id, surface);
        }
    }
    f.pump(1);
    [before, (canvas(f)[edge], frame(f, b)[edge])]
}

/// Alt+right-drag `b` from screen `from` through `path` and let go, its client
/// answering every step a loop pass late.
fn resize_answered_late(
    f: &mut Fixture,
    client: (ClientId, &WlSurface),
    b: &StageWindow,
    (from, path): ((f64, f64), &[(f64, f64)]),
    edge: usize,
) -> Vec<(f64, f64)> {
    let mouse = FakeDevice::mouse();
    let mut seen = Vec::new();
    seen.extend(step_answered_late(f, client, b, edge, |f| {
        key_press(f, KEY_LEFTALT);
        pointer_to_screen(f, &mouse, pt(from.0, from.1));
        press(f, &mouse, driftwm::config::BTN_RIGHT);
    }));
    for &(x, y) in path {
        seen.extend(step_answered_late(f, client, b, edge, |f| {
            pointer_to_screen(f, &mouse, pt(x, y));
        }));
    }
    seen.extend(step_answered_late(f, client, b, edge, |f| {
        release(f, &mouse, driftwm::config::BTN_RIGHT);
        key_release(f, KEY_LEFTALT);
    }));
    seen
}

#[test]
fn a_left_edge_drag_keeps_the_boxs_right_edge_the_gap_past_the_windows_fixed_one() {
    let (mut f, output) = fixture("");
    let (id, surface, b) = b_far_right_and_below(&mut f, &output);
    let path = [(780.0, 540.0), (740.0, 540.0), (700.0, 540.0)];

    let seen = resize_answered_late(&mut f, (id, &surface), &b, ((810.0, 540.0), &path), 2);

    assert!(seen.iter().all(|&(edge, _)| edge == 3412.0), "{seen:?}");
    assert_eq!(
        frame(&mut f, &b),
        [2890.0, 1500.0, 3400.0, 1800.0],
        "grown 110 leftwards"
    );
    assert_eq!(canvas(&mut f)[2], 3412.0, "the gap past the final frame");
}

#[test]
fn a_top_edge_drag_keeps_the_boxs_bottom_edge_the_gap_past_the_windows_fixed_one() {
    let (mut f, output) = fixture("");
    let (id, surface, b) = b_far_right_and_below(&mut f, &output);
    let path = [(960.0, 420.0), (960.0, 380.0), (960.0, 350.0)];

    let seen = resize_answered_late(&mut f, (id, &surface), &b, ((960.0, 440.0), &path), 3);

    assert!(seen.iter().all(|&(edge, _)| edge == 1812.0), "{seen:?}");
    assert_eq!(
        frame(&mut f, &b),
        [3000.0, 1410.0, 3400.0, 1800.0],
        "grown 90 upwards"
    );
    assert_eq!(canvas(&mut f)[3], 1812.0, "the gap past the final frame");
}

/// The box's right edge is the gap past the frame last drawn on every pass: a
/// size asked for and not yet drawn does not reach it.
#[test]
fn a_right_edge_drag_keeps_the_boxs_right_edge_the_gap_past_the_frame_last_drawn() {
    let (mut f, output) = fixture("");
    let (id, surface, b) = b_far_right_and_below(&mut f, &output);
    let path = [(1130.0, 540.0), (1170.0, 540.0), (1200.0, 540.0)];

    let seen = resize_answered_late(&mut f, (id, &surface), &b, ((1110.0, 540.0), &path), 2);

    assert!(
        seen.iter().all(|&(edge, drawn)| edge == drawn + 12.0),
        "{seen:?}"
    );
    assert_eq!(
        frame(&mut f, &b),
        [3000.0, 1500.0, 3490.0, 1800.0],
        "grown 90 rightwards"
    );
    assert_eq!(canvas(&mut f)[2], 3502.0, "the gap past the final frame");
}

/// A 3000x1000 window centred on the origin, the view's centre at x 1200,
/// fitted and then unfitted under `toml`, its client answering a loop pass
/// late each time: the view's centre and the window's frame after each.
fn wide_window_fitted_then_unfitted(toml: &str) -> [([f64; 2], [f64; 4]); 2] {
    let mut f = Fixture::with_config(config(toml));
    let output = f.add_output(1, (1920, 1080));
    let (id, surface, w) = window_at(&mut f, "w", (3000, 1000), (-1500, -500));
    centre_on(&mut f, &output, (1200.0, 0.0), 1.0);
    f.pump(1);
    let s = StageWindow::Client(w.clone());
    let mut seen = Vec::new();
    for fit in [true, false] {
        if fit {
            f.state().fit_window(&w);
            assert!(
                f.state()
                    .window_animations
                    .pending_view_on(&output.name())
                    .is_some(),
                "{toml:?}: test setup: the fit parks its pan on the window's freeze"
            );
        } else {
            f.state().unfit_window(&w);
        }
        f.pump(2);
        answer(&mut f, id, &surface);
        // A window-animation tick hands the parked pan back.
        super::tick_until_settled(&mut f);
        come_to_rest(&mut f, &output);
        let centre = f.state().viewport_center_canvas();
        seen.push(([centre.x, centre.y], frame(&mut f, &s)));
    }
    [seen[0], seen[1]]
}

#[test]
fn a_fit_that_shrinks_the_box_lands_the_view_on_the_window_and_unfits_as_with_no_size() {
    let [fitted, unfitted] = wide_window_fitted_then_unfitted(WINDOWS);
    let [free_fitted, free_unfitted] = wide_window_fitted_then_unfitted("");

    let [left, top, right, bottom] = fitted.1;
    assert!(right - left < 3000.0, "test setup: fitted, {fitted:?}");
    let centre = [(left + right) / 2.0, (top + bottom) / 2.0];
    assert!(
        (fitted.0[0] - centre[0]).abs() < 1e-6 && (fitted.0[1] - centre[1]).abs() < 1e-6,
        "on the fitted window: {fitted:?}"
    );
    assert_eq!(fitted, free_fitted, "the fit as with no size");
    assert_eq!(unfitted, free_unfitted, "the unfit as with no size");
}

/// `b` on the right, the view on it, Alt+right-dragged 20 px out at its right
/// edge, its client answering; then a fit and the release in the order
/// `fit_first` says, with nothing drawn for either until two loop passes have
/// gone by, after which the client draws the fit. Returns the view's centre
/// and `b`'s fitted frame.
fn fit_around_a_resize_release(fit_first: bool) -> ([f64; 2], [f64; 4]) {
    let (mut f, output) = fixture("");
    let (id, surface, b) = a_and_b_on_b(&mut f, &output);
    let sb = StageWindow::Client(b);
    let mouse = FakeDevice::mouse();
    step_answered_late(&mut f, (id, &surface), &sb, 2, |f| {
        key_press(f, KEY_LEFTALT);
        pointer_to_screen(f, &mouse, pt(1110.0, 540.0));
        press(f, &mouse, driftwm::config::BTN_RIGHT);
    });
    step_answered_late(&mut f, (id, &surface), &sb, 2, |f| {
        pointer_to_screen(f, &mouse, pt(1130.0, 540.0));
    });
    assert_eq!(frame(&mut f, &sb)[2], 3420.0, "test setup: the drag drew");
    let fit = |f: &mut Fixture| {
        f.state()
            .execute_action(&driftwm::config::Action::FitWindow);
    };
    let let_go = |f: &mut Fixture| {
        release(f, &mouse, driftwm::config::BTN_RIGHT);
        key_release(f, KEY_LEFTALT);
    };
    if fit_first {
        fit(&mut f);
        let_go(&mut f);
    } else {
        let_go(&mut f);
        f.pump(1);
        fit(&mut f);
    }
    f.pump(2);
    answer(&mut f, id, &surface);
    super::tick_until_settled(&mut f);
    come_to_rest(&mut f, &output);
    let centre = f.state().viewport_center_canvas();
    ([centre.x, centre.y], frame(&mut f, &sb))
}

fn assert_on_the_fitted_window((centre, [left, top, right, bottom]): ([f64; 2], [f64; 4])) {
    assert_eq!(right - left, 1920.0, "test setup: fitted");
    assert_eq!(
        centre,
        [(left + right) / 2.0, (top + bottom) / 2.0],
        "on the fitted window"
    );
}

#[test]
fn a_fit_during_a_resize_grab_lands_the_view_on_the_fitted_window() {
    assert_on_the_fitted_window(fit_around_a_resize_release(true));
}

#[test]
fn a_fit_before_the_resizes_last_commit_lands_the_view_on_the_fitted_window() {
    assert_on_the_fitted_window(fit_around_a_resize_release(false));
}

/// A fit parks its pan; inside the freeze a swipe takes the view out to x 3000,
/// and a window out there closes. The swipe dropped the parked pan, so the
/// view is the one the shrunken box left outside, and flies back to its edge.
#[test]
fn a_view_panned_off_a_parked_fit_flies_back_when_the_box_shrinks() {
    let (mut f, output) = fixture("[navigation]\ndrift = 0\ntrackpad_speed = 1.0");
    let (id, surface, w) = window_at(&mut f, "w", (800, 600), (-400, -300));
    let (xid, xsurface, _) = window_at(&mut f, "x", (400, 300), (5000, -150));
    centre_on(&mut f, &output, (0.0, 0.0), 1.0);
    f.pump(1);

    f.state().fit_window(&w);
    assert!(
        f.state()
            .window_animations
            .pending_view_on(&output.name())
            .is_some(),
        "test setup: the fit parks its pan on the window's freeze"
    );
    trackpad_swipe(&mut f, 3, pt(-3000.0, 0.0), 60);
    let centre = f.state().viewport_center_canvas();
    assert_near(centre, (3000.0, 0.0), "test setup: the swipe took the view");
    close(&mut f, xid, &xsurface);
    f.pump(2);
    answer(&mut f, id, &surface);
    super::tick_until_settled(&mut f);
    come_to_rest(&mut f, &output);

    assert_eq!(canvas(&mut f), [-972.0, -552.0, 972.0, 552.0], "test setup");
    assert_near(
        f.state().viewport_center_canvas(),
        (972.0, 0.0),
        "flown back onto the box",
    );
}

/// Written Y-up, so stored at (3000, 2000): beyond a window at the origin on
/// both axes.
const FAR_ANCHOR: &str = "[navigation]\nanchors = [[3000, -2000]]\n";

#[test]
fn an_anchor_beyond_the_windows_grows_the_box_to_hold_it() {
    let (mut f, _) = fixture(FAR_ANCHOR);
    window_at(&mut f, "a", (400, 300), (-200, -150));

    assert_eq!(canvas(&mut f), [-212.0, -162.0, 3000.0, 2000.0]);
}

#[test]
fn an_anchor_inside_the_windows_union_leaves_the_box_as_it_is() {
    let (mut f, _) = fixture("[navigation]\nanchors = [[100, -300]]\n");
    window_at(&mut f, "a", (400, 300), (-3000, -2000));
    window_at(&mut f, "b", (400, 300), (2600, 1700));

    assert_eq!(canvas(&mut f), [-3012.0, -2012.0, 3012.0, 2012.0]);
}

#[test]
fn an_anchor_with_a_fraction_is_held_whole_pixel_edges_and_all() {
    let (mut f, _) = fixture("[navigation]\nanchors = [[3000.4, -2000.4]]\n");
    window_at(&mut f, "a", (400, 300), (-200, -150));

    assert_eq!(canvas(&mut f), [-212.0, -162.0, 3001.0, 2001.0]);
}

#[test]
fn with_no_window_the_box_holds_home_and_the_anchors() {
    let (mut f, _) = fixture("[navigation]\nhome = [3000, 500]\nanchors = [[-2000, -1500]]\n");

    assert_eq!(canvas(&mut f), [-2000.0, -500.0, 3000.0, 1500.0]);
}

#[test]
fn with_a_window_home_is_out_and_the_anchors_are_in() {
    let (mut f, _) = fixture("[navigation]\nhome = [3000, 500]\nanchors = [[-2000, -1500]]\n");
    window_at(&mut f, "a", (400, 300), (-200, -150));

    assert_eq!(canvas(&mut f), [-2000.0, -162.0, 212.0, 1500.0]);
}

#[test]
fn an_anchor_counts_while_the_only_window_is_before_its_first_placement() {
    let (mut f, _) = fixture(FAR_ANCHOR);
    let (_, _, seeded) = window_at(&mut f, "seeded", (400, 300), (-200, -150));

    f.state()
        .map_pending
        .insert(server_surface(&seeded), MapPending::default());

    assert_eq!(canvas(&mut f), [0.0, 0.0, 3000.0, 2000.0]);
}

#[test]
fn a_bookmark_far_away_leaves_the_box_unchanged() {
    let (mut f, _) = fixture("[navigation.bookmarks]\nfar = [9000, -9000]\n");
    window_at(&mut f, "a", (400, 300), (-200, -150));

    assert_eq!(canvas(&mut f), ROUND_A);
}

#[test]
fn under_an_infinite_canvas_an_anchor_gives_no_canvas_rect() {
    let mut f = Fixture::with_config(config(&format!(
        "[canvas]\nsize = \"infinite\"\n\n{FAR_ANCHOR}"
    )));
    f.add_output(1, (1920, 1080));

    assert!(f.state().canvas_bounds().is_none());
}

const HOME_AND_FAR_ANCHORS: &str = "[navigation]\nhome = [300, 200]\nanchors = [[6000, -4000]]\n";

#[test]
fn at_boot_with_a_far_anchor_and_no_window_the_first_output_starts_at_home() {
    let mut f = Fixture::with_config(config(&format!("{HOME_AND_FAR_ANCHORS}\n{WINDOWS}")));

    let output = f.add_output(1, (1920, 1080));

    assert_eq!(output_state(&output).camera, pt(-660.0, -740.0));
}

#[test]
fn an_output_added_with_a_far_anchor_and_no_window_starts_at_home() {
    let mut f = Fixture::with_config(config(&format!("{HOME_AND_FAR_ANCHORS}\n{WINDOWS}")));
    f.add_output(1, (1280, 720));

    let second = f.add_output(2, (1920, 1080));

    assert_eq!(output_state(&second).camera, pt(-660.0, -740.0));
}

/// The first window opens at the view's centre, away from home; the last one
/// closing puts home back into the box.
#[test]
fn the_first_window_takes_home_out_of_the_box_and_the_last_one_puts_it_back() {
    let (mut f, output) = fixture("[navigation]\nhome = [3000, 500]\nanchors = [[-2000, -1500]]\n");
    centre_on(&mut f, &output, (-1000.0, 500.0), 1.0);
    assert_eq!(
        canvas(&mut f),
        [-2000.0, -500.0, 3000.0, 1500.0],
        "test setup"
    );

    let (id, surface, _) = window_at(&mut f, "w", (400, 300), (-1200, 350));

    assert_eq!(
        canvas(&mut f),
        [-2354.0, 338.0, -434.0, 1500.0],
        "home is out"
    );
    come_to_rest(&mut f, &output);
    assert_near(
        f.state().viewport_center_canvas(),
        (-1000.0, 500.0),
        "nothing flies at the first window",
    );

    close(&mut f, id, &surface);

    assert_eq!(
        canvas(&mut f),
        [-2000.0, -500.0, 3000.0, 1500.0],
        "home is back"
    );
    come_to_rest(&mut f, &output);
    assert_near(
        f.state().viewport_center_canvas(),
        (-1000.0, 500.0),
        "nothing flies at the last close",
    );
}

/// `config(toml)` fails the test on a config warning, which the reload would only log.
fn reload(f: &mut Fixture, toml: &str) {
    config(toml);
    f.state().reload_config_from_contents(toml);
    f.state().pending_mode_changes.clear();
    f.pump(1);
}

#[test]
fn a_reload_adding_an_anchor_moves_the_box_off_the_view_and_flies_nothing() {
    let (mut f, output) = fixture("");
    window_at(&mut f, "a", (400, 300), (-200, -150));
    centre_on(&mut f, &output, (-900.0, 0.0), 1.0);
    f.pump(1);
    assert_eq!(canvas(&mut f), ROUND_A, "test setup");

    reload(
        &mut f,
        &format!("[navigation]\nanchors = [[1500, 0]]\n{WINDOWS}"),
    );

    // The union on x is 1712 wide, grown evenly to 1920: the left edge moves
    // from -960 to -316, past the view's centre.
    assert_eq!(canvas(&mut f), [-316.0, -540.0, 1604.0, 540.0]);
    assert!(!in_flight(&output));
    assert_near(
        f.state().viewport_center_canvas(),
        (-900.0, 0.0),
        "it stays",
    );
}

#[test]
fn a_reload_removing_an_anchor_shrinks_the_box_and_flies_nothing() {
    let (mut f, output) = fixture(FAR_ANCHOR);
    window_at(&mut f, "a", (400, 300), (-200, -150));
    centre_on(&mut f, &output, (3000.0, 2000.0), 1.0);
    f.pump(1);
    assert_eq!(canvas(&mut f)[2], 3000.0, "test setup");

    reload(&mut f, WINDOWS);

    assert_eq!(canvas(&mut f), ROUND_A);
    assert!(!in_flight(&output));
    assert_near(
        f.state().viewport_center_canvas(),
        (3000.0, 2000.0),
        "it stays",
    );
}

/// Half a pixel of slack: a camera stored as anchor minus screen over zoom reads
/// a rounding step off the outermost point.
fn assert_centre_on_the_canvas(f: &mut Fixture) {
    let centre = f.state().viewport_center_canvas();
    let [left, top, right, bottom] = canvas(f);
    assert!(
        (left - 0.5..=right + 0.5).contains(&centre.x)
            && (top - 0.5..=bottom + 0.5).contains(&centre.y),
        "{centre:?} is off the canvas {left} {top} {right} {bottom}"
    );
}

#[test]
fn landing_on_an_anchor_with_no_window_there_leaves_the_centre_on_the_canvas() {
    // Y-up (3000, -800): the box's right edge is the anchor itself.
    let (mut f, output) = fixture("[navigation]\nanchors = [[3000, -800]]\n");
    let (_, _, a) = window_at(&mut f, "a", (400, 300), (-200, -150));
    focus(&mut f, &a);
    centre_on(&mut f, &output, (0.0, 0.0), 1.0);
    f.pump(1);

    f.state()
        .execute_action(&driftwm::config::Action::CenterNearest(
            driftwm::config::Direction::Right,
        ));
    come_to_rest(&mut f, &output);

    assert_near(
        f.state().viewport_center_canvas(),
        (3000.0, 800.0),
        "on the anchor",
    );
    assert_centre_on_the_canvas(&mut f);
}

#[test]
fn zoom_to_fit_with_a_far_anchor_lands_with_the_centre_on_the_canvas() {
    let (mut f, output) = fixture("[navigation]\nanchors = [[3000, -800]]\n");
    window_at(&mut f, "a", (400, 300), (-200, -150));
    centre_on(&mut f, &output, (0.0, 0.0), 1.0);
    f.pump(1);

    f.state()
        .execute_action(&driftwm::config::Action::ZoomToFit);
    come_to_rest(&mut f, &output);

    let centre = f.state().viewport_center_canvas();
    assert!(centre.x > 960.0, "the anchor is framed: {centre:?}");
    assert_centre_on_the_canvas(&mut f);
}

/// A 2400x1400 window at (100, 200), over the minimum on both axes, alone on a
/// canvas whose `[snap] gap` is `gap`.
fn box_of_a_big_window_under_gap(gap: &str) -> [f64; 4] {
    let (mut f, _) = fixture(&format!("[snap]\ngap = {gap}\n"));
    window_at(&mut f, "w", (2400, 1400), (100, 200));
    canvas(&mut f)
}

#[test]
fn the_box_of_a_window_over_the_minimum_keeps_the_default_gap_beyond_it() {
    let (mut f, _) = fixture("");
    window_at(&mut f, "w", (2400, 1400), (100, 200));

    assert_eq!(canvas(&mut f), [88.0, 188.0, 2512.0, 1612.0]);
}

#[test]
fn with_no_gap_the_box_of_a_window_over_the_minimum_is_its_frame() {
    assert_eq!(
        box_of_a_big_window_under_gap("0"),
        [100.0, 200.0, 2500.0, 1600.0]
    );
}

#[test]
fn a_custom_gap_sets_how_far_the_box_reaches_past_a_window() {
    assert_eq!(
        box_of_a_big_window_under_gap("40"),
        [60.0, 160.0, 2540.0, 1640.0]
    );
}

#[test]
fn a_fractional_gap_rounds_down_below_half_to_whole_edges() {
    assert_eq!(
        box_of_a_big_window_under_gap("12.4"),
        [88.0, 188.0, 2512.0, 1612.0]
    );
}

#[test]
fn a_fractional_gap_rounds_up_from_half_to_whole_edges() {
    assert_eq!(
        box_of_a_big_window_under_gap("12.5"),
        [87.0, 187.0, 2513.0, 1613.0]
    );
}

#[test]
fn a_window_a_little_narrower_than_the_minimum_gives_a_box_of_its_padded_frame() {
    let (mut f, _) = fixture("");
    window_at(&mut f, "w", (1900, 1400), (0, 0));

    // The frame, [0, 0, 1900, 1400], is 20 narrower than the 1920 minimum, but
    // 12 more on every side makes 1924 x 1424, past it, so nothing grows.
    assert_eq!(canvas(&mut f), [-12.0, -12.0, 1912.0, 1412.0]);
}

#[test]
fn an_anchor_beyond_the_windows_gets_no_margin_while_the_window_opposite_does() {
    let (mut f, _) = fixture("[navigation]\nanchors = [[5000, -3000]]\n");
    window_at(&mut f, "w", (2400, 1400), (100, 200));

    assert_eq!(canvas(&mut f), [88.0, 188.0, 5000.0, 3000.0]);
}

#[test]
fn on_an_axis_under_the_minimum_the_box_shifts_half_the_gap_toward_the_window() {
    let (mut f, _) = fixture("[navigation]\nanchors = [[-1000, 0]]\n");
    window_at(&mut f, "w", (400, 300), (-200, -150));

    // x: the anchor -1000 to the padded edge 212 is 1212, short of 1920 by 708,
    // 354 a side. Without the padding the box would start at -1360.
    assert_eq!(canvas(&mut f), [-1354.0, -540.0, 566.0, 540.0]);
}

#[test]
fn with_no_window_home_and_the_anchors_get_no_margin() {
    let (mut f, _) = fixture("[navigation]\nhome = [0, 0]\nanchors = [[3000, 0], [-3000, 0]]\n");

    assert_eq!(canvas(&mut f), [-3000.0, -540.0, 3000.0, 540.0]);
}

#[test]
fn a_stand_in_gets_the_gap_beyond_its_frame_like_a_window() {
    let (mut f, _) = fixture("");
    let sid =
        f.state()
            .insert_suspended_for_test(1, (100, 200), Size::from((2400, 1400)), "s", "S");

    assert_eq!(canvas(&mut f), [88.0, 163.0, 2512.0, 1612.0]);
    f.state().dismiss_suspended(sid);
}

#[test]
fn a_reload_shrinking_the_gap_moves_the_box_off_the_view_and_flies_nothing() {
    let (mut f, output) = fixture("[snap]\ngap = 40\n");
    window_at(&mut f, "w", (2400, 1400), (100, 200));
    // Between the new right edge, 2512, and the old one, 2540.
    centre_on(&mut f, &output, (2530.0, 900.0), 1.0);
    f.pump(1);
    assert_eq!(canvas(&mut f), [60.0, 160.0, 2540.0, 1640.0], "test setup");

    reload(&mut f, WINDOWS);

    assert_eq!(canvas(&mut f), [88.0, 188.0, 2512.0, 1612.0]);
    assert!(!in_flight(&output));
    assert_near(
        f.state().viewport_center_canvas(),
        (2530.0, 900.0),
        "it stays",
    );
}
