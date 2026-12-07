//! Every place a float becomes a whole canvas position, pinned at the pixel it
//! lands on today. Each scenario feeds the site a fractional input, on both
//! sides of zero and on exact `.5` ties where it can see one, because that is
//! where rounding, truncating and flooring disagree: a site that changes its
//! mode, or halves an odd size the other way, lands a pixel off here.

use smithay::desktop::Window;
use smithay::input::pointer::{Focus, GrabStartData, PointerGrab};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};
use wayland_client::protocol::wl_surface::WlSurface;

use driftwm::canvas::CanvasLoc;
use driftwm::config::{Action, BTN_LEFT, Direction};

use crate::grabs::{MoveGrab, ResizeGrab, SizeConstraints};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, ScreenshotTarget, WindowSelector};
use crate::state::{
    ClusterResizeSnapshot, DriftWm, frame_loc_for_center, output_state, visual_frame_center,
};

use super::client::ClientId;
use super::real::TempDir;
use super::{
    Fixture, PositionOfI32, config, end_grab, install_client_resize_grab, last_configured,
    map_window, motion, park_view, server_surface, tick_until_settled, window_by_app_id,
    window_position,
};

fn pt(x: f64, y: f64) -> Point<f64, Logical> {
    Point::from((x, y))
}

fn at(x: i32, y: i32) -> Point<i32, Logical> {
    Point::from((x, y))
}

fn canvas_at(x: i32, y: i32) -> CanvasLoc {
    CanvasLoc::from((x, y))
}

/// Map `app_id` at `size` on a client of its own and move it to canvas `pos`.
fn window_at(
    f: &mut Fixture,
    app_id: &str,
    size: (u16, u16),
    pos: (i32, i32),
) -> (ClientId, WlSurface, Window) {
    let id = f.add_client();
    let surface = map_window(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state().map_window(window.clone(), pos, true);
    (id, surface, window)
}

fn pin(f: &mut Fixture, app_id: &str, on: bool) {
    let reply = dispatch(
        Request::Pin {
            window: Some(WindowSelector::AppId(app_id.into())),
            value: Some(on),
        },
        f.state(),
    );
    assert!(reply.is_ok(), "pin {on}: {reply:?}");
}

fn install<G: PointerGrab<DriftWm> + 'static>(f: &mut Fixture, grab: G) {
    let pointer = f.state().seat.get_pointer().unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    pointer.set_grab(f.state(), grab, serial, Focus::Clear);
}

fn grab_start(location: Point<f64, Logical>) -> GrabStartData<DriftWm> {
    GrabStartData {
        focus: None,
        button: BTN_LEFT,
        location,
    }
}

/// A 400x300 `term` pinned at screen (460, 140), which is canvas (-500, -400)
/// under the default camera, with the camera then moved to `camera` and the
/// pins re-synced to it. The canvas point a site maps that screen position
/// to is on a half pixel whenever the camera is.
fn pinned_then_panned(f: &mut Fixture, camera: (f64, f64)) -> (ClientId, WlSurface, Window) {
    let (id, surface, window) = window_at(f, "term", (400, 300), (-500, -400));
    park_view(f, pt(-960.0, -540.0), 1.0);
    pin(f, "term", true);
    assert_eq!(
        f.state().stage.pin_of(&window).unwrap().screen_pos,
        at(460, 140),
        "test setup bug: the pin site"
    );
    park_view(f, camera.into(), 1.0);
    f.state().update_output_from_camera();
    (id, surface, window)
}

/// The cameras every screen -> canvas pin runs under: `(460, 140)` maps to
/// (-540.5, -460.5) under the first and (460.5, 140.5) under the second.
const PIN_CAMERAS: [(f64, f64); 2] = [(-1000.5, -600.5), (0.5, 0.5)];

/// Those two points rounded half away from zero.
fn pin_landings() -> [Point<i32, Logical>; 2] {
    [at(-541, -461), at(461, 141)]
}

#[test]
fn a_fill_rounds_its_location() {
    // The fill stops outer_gap (12) inside the usable area: at -988.5 / -588.5
    // and at 0.5 / 0.5 under these cameras.
    let filled_at = |camera: (f64, f64)| {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let (_, _, window) = window_at(&mut f, "term", (400, 300), (-200, -150));
        park_view(&mut f, camera.into(), 1.0);
        f.state().fill_window(&window);
        window_position(&mut f, &window)
    };
    assert_eq!(
        [filled_at((-1000.5, -600.5)), filled_at((-11.5, -11.5))],
        [at(-989, -589), at(1, 1)]
    );
}

#[test]
fn a_pin_rounds_its_screen_site() {
    // Canvas (-500, -400) sits at screen (500.5, 200.5) and (-200.5, -200.5).
    let site_under = |camera: (f64, f64)| {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let (_, _, window) = window_at(&mut f, "term", (400, 300), (-500, -400));
        park_view(&mut f, camera.into(), 1.0);
        pin(&mut f, "term", true);
        f.state().stage.pin_of(&window).unwrap().screen_pos
    };
    assert_eq!(
        [site_under((-1000.5, -600.5)), site_under((-299.5, -199.5))],
        [at(501, 201), at(-201, -201)]
    );
}

#[test]
fn a_camera_move_rounds_each_pinned_windows_canvas_location() {
    let synced_under = |camera: (f64, f64)| {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let (_, _, window) = pinned_then_panned(&mut f, camera);
        window_position(&mut f, &window)
    };
    assert_eq!(PIN_CAMERAS.map(synced_under), pin_landings());
}

#[test]
fn an_unpin_rounds_the_canvas_landing() {
    let unpinned_under = |camera: (f64, f64)| {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let (_, _, window) = pinned_then_panned(&mut f, camera);
        pin(&mut f, "term", false);
        window_position(&mut f, &window)
    };
    assert_eq!(PIN_CAMERAS.map(unpinned_under), pin_landings());
}

#[test]
fn a_suspend_rounds_the_unpinned_landing() {
    // No desktop entry, so the suspend closes the window instead — after it has
    // landed the pin back on the canvas.
    let suspended_under = |camera: (f64, f64)| {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let (_, _, window) = pinned_then_panned(&mut f, camera);
        let reply = dispatch(
            Request::Suspend(Some(WindowSelector::AppId("term".into()))),
            f.state(),
        );
        assert!(reply.is_ok(), "suspend: {reply:?}");
        window_position(&mut f, &window)
    };
    assert_eq!(PIN_CAMERAS.map(suspended_under), pin_landings());
}

#[test]
fn a_session_save_rounds_a_pinned_windows_canvas_rect() {
    // A CSD window saves the stand-in body under a 25px bar, whose frame is the
    // window's own 400x300 rect: its centre is the landing plus (200, 150).
    let saved_under = |camera: (f64, f64)| {
        let tmp = TempDir::new();
        let path = tmp.path().join("session.json");
        {
            let cache = TempDir::new();
            let mut f = Fixture::with_config(config("[session]\nrestore_windows = true\n"));
            f.add_output(1, (1920, 1080));
            super::relaunch::inject_cache(&mut f, &cache, &["term"]);
            f.state().session_store.path = Some(path.clone());
            pinned_then_panned(&mut f, camera);
            f.state().session_store_write_now();
        }
        driftwm::session::read(&path).entries[0].position
    };
    assert_eq!(PIN_CAMERAS.map(saved_under), [[-341, 311], [661, -291]]);
}

#[test]
fn a_pinned_drag_rounds_the_canvas_location() {
    // The cursor sits on screen (500, 200), canvas (-500.5, -400.5) and
    // (500.5, 200.5).
    let dragged_under = |camera: (f64, f64)| {
        let mut f = Fixture::new();
        let output = f.add_output(1, (1920, 1080));
        let (_, _, window) = pinned_then_panned(&mut f, camera);
        let to = pt(camera.0 + 500.0, camera.1 + 200.0);
        let grab = MoveGrab::new_pinned(grab_start(to), window.clone(), output, pt(0.0, 0.0));
        install(&mut f, grab);
        motion(&mut f, to);
        end_grab(&mut f);
        window_position(&mut f, &window)
    };
    assert_eq!(
        PIN_CAMERAS.map(dragged_under),
        [at(-501, -401), at(501, 201)]
    );
}

#[test]
fn a_pinned_drag_rounds_the_screen_site() {
    // The cursor sits on screen (500.5, 200.5); the second grab holds the
    // window (1001, 401) up-left of it, at (-500.5, -200.5).
    let site_after = |offset: (f64, f64)| {
        let mut f = Fixture::new();
        let output = f.add_output(1, (1920, 1080));
        let (_, _, window) = pinned_then_panned(&mut f, (-960.0, -540.0));
        let to = pt(-459.5, -339.5);
        let grab = MoveGrab::new_pinned(grab_start(to), window.clone(), output, offset.into());
        install(&mut f, grab);
        motion(&mut f, to);
        end_grab(&mut f);
        f.state().stage.pin_of(&window).unwrap().screen_pos
    };
    assert_eq!(
        [site_after((0.0, 0.0)), site_after((-1001.0, -401.0))],
        [at(501, 201), at(-501, -201)]
    );
}

#[test]
fn a_pinned_left_edge_resize_rounds_the_canvas_location() {
    // Ten pixels wider from the left moves the site to screen (450, 140):
    // canvas (-550.5, -460.5) and (450.5, 140.5).
    let resized_under = |camera: (f64, f64)| {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let (id, surface, window) = pinned_then_panned(&mut f, camera);
        let site = f.state().stage.pin_of(&window).unwrap().screen_pos;
        f.state().begin_client_resize(
            &window,
            &server_surface(&window),
            ResizeEdge::Left,
            window.geometry().size,
            Some(site),
        );
        let client_window = f.client(id).window(&surface);
        client_window.set_size(410, 300);
        client_window.attach_new_buffer();
        client_window.commit();
        f.double_roundtrip(id);
        window_position(&mut f, &window)
    };
    assert_eq!(
        PIN_CAMERAS.map(resized_under),
        [at(-551, -461), at(451, 141)]
    );
}

#[test]
fn a_pin_rule_rounds_the_seeded_canvas_location() {
    // The rule centres the 400x300 window on screen at (760, 390): canvas
    // (-240.5, -210.5) and (760.5, 390.5).
    let seeded_under = |camera: (f64, f64)| {
        let mut f = Fixture::with_config(config(
            "[[window_rules]]\napp_id = \"pin\"\npinned_to_screen = true\n",
        ));
        f.add_output(1, (1920, 1080));
        park_view(&mut f, camera.into(), 1.0);
        f.state().update_output_from_camera();
        let id = f.add_client();
        map_window(&mut f, id, "pin", (400, 300));
        let window = window_by_app_id(&mut f, "pin").unwrap();
        assert_eq!(
            f.state().stage.pin_of(&window).map(|site| site.screen_pos),
            Some(at(760, 390)),
            "test setup bug: the rule pins the window"
        );
        window_position(&mut f, &window)
    };
    assert_eq!(
        PIN_CAMERAS.map(seeded_under),
        [at(-241, -211), at(761, 391)]
    );
}

#[test]
fn a_fullscreen_entry_rounds_the_parked_camera_and_location() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let (_, _, window) = window_at(&mut f, "fs", (400, 300), (-200, -150));
    park_view(&mut f, pt(-1000.5, 0.5), 1.0);
    f.state().enter_fullscreen(&window, Some(output.clone()));
    let parked = window_position(&mut f, &window);
    f.state().exit_fullscreen_on(&output);
    assert_eq!(parked, at(-1001, 1));
}

#[test]
fn a_fullscreen_entry_seed_rounds_the_camera_relative_location() {
    // At zoom 0.5 under camera (-1001, -601) the window sits half a pixel off
    // the grid relative to the camera: (250.5, 100.5) and (-99.5, -49.5).
    let seeded_from = |saved: (i32, i32)| {
        let mut f = Fixture::new();
        let output = f.add_output(1, (1920, 1080));
        let (_, _, window) = window_at(&mut f, "fs", (400, 300), saved);
        // An entry over a window still fading in skips straight to the park.
        tick_until_settled(&mut f);
        park_view(&mut f, pt(-1001.0, -601.0), 0.5);
        f.state().enter_fullscreen(&window, Some(output.clone()));
        let eid = f.state().stage.id_of(&window).unwrap();
        let seed = f
            .state()
            .window_animations
            .geometry_visual_rect(eid)
            .unwrap()
            .loc;
        f.state().exit_fullscreen_on(&output);
        seed
    };
    assert_eq!(
        [seeded_from((-500, -400)), seeded_from((-1200, -700))],
        [pt(-750.0, -500.0), pt(-1101.0, -651.0)]
    );
}

#[test]
fn a_tiny_window_going_fullscreen_restores_to_a_truncated_centre() {
    // Too small to restore, so the exit restores half the 1921x1081 output
    // (960x540) around the view centre: (-1039.75, -459.75) and
    // (961.25, 541.25) truncated, minus the integer half size (480, 270). The
    // centre halves the odd output in floats, to 960.5 / 540.5.
    let restore_under = |camera: (f64, f64)| {
        let mut f = Fixture::new();
        let output = f.add_output(1, (1921, 1081));
        let (_, _, window) = window_at(&mut f, "game", (50, 50), (0, 0));
        park_view(&mut f, camera.into(), 1.0);
        f.state().enter_fullscreen(&window, Some(output.clone()));
        let restore = f.state().fullscreen_restore_rect(&window).unwrap().loc;
        f.state().exit_fullscreen_on(&output);
        restore
    };
    assert_eq!(
        [
            restore_under((-2000.25, -1000.25)),
            restore_under((0.75, 0.75))
        ],
        [canvas_at(-1519, -729), canvas_at(481, 271)]
    );
}

#[test]
fn a_short_fullscreen_answer_is_centred_by_whole_half_shortfalls() {
    // 1119x479 short of the output: integer halves (559, 239).
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let (id, surface, window) = window_at(&mut f, "fs", (700, 500), (0, 0));
    f.state().enter_fullscreen(&window, Some(output.clone()));
    f.double_roundtrip(id);
    let park = window_position(&mut f, &window);
    let client_window = f.client(id).window(&surface);
    client_window.set_size(801, 601);
    client_window.attach_new_buffer();
    client_window.ack_last_and_commit();
    f.double_roundtrip(id);
    tick_until_settled(&mut f);
    let offset = window_position(&mut f, &window) - park;
    f.state().exit_fullscreen_on(&output);
    assert_eq!(offset, at(559, 239));
}

#[test]
fn a_fit_rounds_the_camera_its_location_comes_from() {
    // A 401x301 window's centre sits on a half pixel: the camera that centres
    // it is (-1259.5, -789.5) and (240.5, 310.5) before rounding.
    let fitted_from = |pos: (i32, i32)| {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let (_, _, window) = window_at(&mut f, "term", (401, 301), pos);
        f.state().fit_window(&window);
        window_position(&mut f, &window)
    };
    assert_eq!(
        [fitted_from((-500, -400)), fitted_from((1000, 700))],
        [at(-1260, -790), at(241, 311)]
    );
}

#[test]
fn a_move_to_bookmark_rounds_the_bookmark() {
    // Rounded to (-101, 201) and (101, -201), then a 400x300 window centred on it.
    let moved_to = |mark: [f64; 2]| {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let (_, _, window) = window_at(&mut f, "term", (400, 300), (0, 0));
        f.state().bookmarks.insert("b".into(), mark);
        f.state()
            .execute_action(&Action::MoveToBookmark("b".into()));
        window_position(&mut f, &window)
    };
    assert_eq!(
        [moved_to([-100.5, 200.5]), moved_to([100.5, -200.5])],
        [at(-301, -351), at(-99, 51)]
    );
}

fn screenshot_origin(camera: (f64, f64), target: ScreenshotTarget) -> CanvasLoc {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    park_view(&mut f, camera.into(), 1.0);
    crate::ipc::resolve_screenshot_region(&target, f.state())
        .unwrap()
        .0
        .loc
}

#[test]
fn a_screen_region_screenshot_rounds_its_canvas_origin() {
    // Screen (100, 100) is canvas (-900.5, 100.5) and (100.5, -900.5).
    let region = || ScreenshotTarget::Region {
        x: 100,
        y: 100,
        w: 200,
        h: 100,
        from_screen: true,
    };
    assert_eq!(
        [
            screenshot_origin((-1000.5, 0.5), region()),
            screenshot_origin((0.5, -1000.5), region())
        ],
        [canvas_at(-901, 101), canvas_at(101, -901)]
    );
}

#[test]
fn a_viewport_screenshot_rounds_the_camera() {
    assert_eq!(
        screenshot_origin((-1000.5, 0.5), ScreenshotTarget::Viewport),
        canvas_at(-1001, 1)
    );
}

#[test]
fn a_frame_centre_truncates_to_its_location_after_halving_in_floats() {
    let loc_for = |x: f64, y: f64, w: i32, h: i32, bar: i32| {
        frame_loc_for_center(pt(x, y), Size::from((w, h)), bar)
    };
    assert_eq!(
        [
            loc_for(-100.5, -50.5, 400, 300, 0),
            loc_for(300.5, 250.5, 400, 300, 0),
            // 401x301 halves to 200.5 / 150.5, not 200 / 150.
            loc_for(1000.0, 1000.0, 401, 301, 0),
            // The bar comes on after the truncation: -12.5 -> -12, then +25.
            loc_for(0.0, 150.0, 400, 300, 25),
        ],
        [
            canvas_at(-300, -200),
            canvas_at(100, 100),
            canvas_at(799, 849),
            canvas_at(-200, 13)
        ]
    );
}

#[test]
fn a_frame_centre_halves_odd_sizes_in_floats() {
    let centre_of =
        |bar: f64| visual_frame_center(canvas_at(-100, -100), Size::from((401, 301)), bar);
    assert_eq!(
        [centre_of(25.0), centre_of(0.0)],
        [pt(100.5, 38.0), pt(100.5, 50.5)]
    );
}

#[test]
fn a_new_toplevel_truncates_its_provisional_position() {
    // Half the output past a half-pixel camera: (-40.5, -60.5) and (960.5, 540.5).
    assert_eq!(
        [
            provisional_position((1920, 1080), (-1000.5, -600.5)),
            provisional_position((1920, 1080), (0.5, 0.5))
        ],
        [at(-40, -60), at(960, 540)]
    );
}

#[test]
fn a_new_toplevel_halves_an_odd_output_in_floats() {
    // Half of 1921x1081 is (960.5, 540.5), not (960, 540).
    assert_eq!(
        provisional_position((1921, 1081), (-2000.0, -1000.0)),
        at(-1039, -459)
    );
}

/// Where a toplevel sits before its first commit tells the compositor its size.
fn provisional_position(output: (u16, u16), camera: (f64, f64)) -> Point<i32, Logical> {
    let mut f = Fixture::new();
    f.add_output(1, output);
    park_view(&mut f, camera.into(), 1.0);
    let id = f.add_client();
    f.client(id).create_window();
    f.roundtrip(id);
    let window = f.state().stage.windows().next().cloned().unwrap();
    f.state().stage.position_of_i32(&window).unwrap()
}

#[test]
fn a_canvas_point_truncates_before_the_visibility_test() {
    // The view under camera (-1000, -1000) spans [-1000, 922) x [-1000, 82).
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    park_view(&mut f, pt(-1000.0, -1000.0), 1.0);
    let shows =
        |f: &mut Fixture, x: f64, y: f64| f.state().output_shows_canvas_point(&output, pt(x, y));
    assert_eq!(
        [
            shows(&mut f, -1000.5, -1000.5),
            shows(&mut f, 921.5, 81.5),
            shows(&mut f, -1001.0, 0.0)
        ],
        [true, true, false]
    );
}

#[test]
fn the_visibility_test_rounds_the_camera() {
    // Under (-1000.5, -1000.5) the view starts at -1001; under (0.5, 0.5) at 1.
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let mut shows_under = |camera: (f64, f64), point: (f64, f64)| {
        park_view(&mut f, camera.into(), 1.0);
        f.state().output_shows_canvas_point(&output, point.into())
    };
    assert_eq!(
        [
            shows_under((-1000.5, -1000.5), (-1001.0, -1001.0)),
            shows_under((0.5, 0.5), (0.0, 0.0))
        ],
        [true, false]
    );
}

#[test]
fn a_cursor_spawn_rounds_the_centred_location() {
    // A 401x301 window centred on the cursor starts at (-300.5, -200.5) and
    // (99.5, 49.5).
    let spawned_at = |cursor: (f64, f64)| {
        let mut f = Fixture::with_config(config("window_placement = \"cursor\"\n"));
        f.add_output(1, (1920, 1080));
        motion(&mut f, cursor.into());
        let id = f.add_client();
        map_window(&mut f, id, "new", (401, 301));
        let window = window_by_app_id(&mut f, "new").unwrap();
        window_position(&mut f, &window)
    };
    assert_eq!(
        [spawned_at((-100.0, -50.0)), spawned_at((300.0, 200.0))],
        [at(-301, -201), at(100, 50)]
    );
}

fn center_spawn(camera: (f64, f64)) -> Point<i32, Logical> {
    let mut f = Fixture::with_config(config("window_placement = \"center\"\n"));
    f.add_output(1, (1920, 1080));
    park_view(&mut f, camera.into(), 1.0);
    let id = f.add_client();
    map_window(&mut f, id, "new", (401, 301));
    let window = window_by_app_id(&mut f, "new").unwrap();
    window_position(&mut f, &window)
}

#[test]
fn a_center_spawn_rounds_the_view_centre() {
    // The view centre is (-40.5, -60.5) and (0.5, 0.5); a 401x301 window then
    // steps back the whole (200, 150).
    assert_eq!(
        [
            center_spawn((-1000.5, -600.5)),
            center_spawn((-959.5, -539.5))
        ],
        [at(-241, -211), at(-199, -149)]
    );
}

#[test]
fn a_center_spawn_halves_an_odd_size_as_a_whole_number() {
    // The centre (-40.25, -60.25) rounds to (-40, -60) first; rounding after
    // a float half size, (-240.75, -210.75), would land a pixel further out.
    assert_eq!(center_spawn((-1000.25, -600.25)), at(-240, -210));
}

#[test]
fn an_auto_spawn_rounds_the_slot_beside_its_anchor() {
    // A 12.5 gap and a 301-high anchor put the slot right of it at
    // (512.5, 250.5) and (-287.5, -349.5).
    let placed_beside = |anchor_at: (i32, i32), camera: (f64, f64)| {
        let mut f = Fixture::with_config(config("[snap]\ngap = 12.5\n"));
        f.add_output(1, (1920, 1080));
        let (_, _, anchor) = window_at(&mut f, "anchor", (400, 301), anchor_at);
        let (_, _, placing) = window_at(&mut f, "placing", (200, 200), (5000, 5000));
        park_view(&mut f, camera.into(), 1.0);
        let serial = SERIAL_COUNTER.next_serial();
        f.state().raise_and_focus(&anchor, serial);
        let snapshot = f.state().focused_anchor_element();
        let chrome = f
            .state()
            .element_chrome(&crate::state::StageWindow::Client(placing.clone()));
        f.state()
            .auto_placement_pos(&placing, snapshot.as_ref(), Size::from((200, 200)), chrome)
    };
    assert_eq!(
        [
            placed_beside((100, 200), (0.0, 0.0)),
            placed_beside((-700, -400), (-1000.0, -600.0))
        ],
        [Some(canvas_at(513, 251)), Some(canvas_at(-288, -350))]
    );
}

#[test]
fn a_window_opened_behind_a_fullscreen_one_rounds_its_slot() {
    // A 201x200 window tucked under the fullscreen window's 400x301 home
    // across a 12.5 gap: (199.5, 513.5) and (-600.5, -86.5).
    let placed_behind = |home: (i32, i32)| {
        let mut f = Fixture::with_config(config("[snap]\ngap = 12.5\n"));
        let output = f.add_output(1, (1920, 1080));
        let (_, _, fs) = window_at(&mut f, "fs", (400, 301), home);
        f.state().enter_fullscreen(&fs, Some(output.clone()));
        let id = f.add_client();
        map_window(&mut f, id, "new", (201, 200));
        let window = window_by_app_id(&mut f, "new").unwrap();
        let placed = window_position(&mut f, &window);
        f.state().exit_fullscreen_on(&output);
        placed
    };
    assert_eq!(
        [placed_behind((100, 200)), placed_behind((-700, -400))],
        [at(200, 514), at(-601, -87)]
    );
}

#[test]
fn a_child_centres_on_its_parent_by_whole_half_sizes() {
    // A 200x200 child over a 401x301 parent sits (100, 50) in: the parent's
    // half size truncates to (200, 150) before the child's comes off.
    let child_of = |parent_at: (i32, i32)| {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let (id, parent_surface, _) = window_at(&mut f, "parent", (401, 301), parent_at);
        let parent = f.client(id).window(&parent_surface).xdg_toplevel.clone();
        let child = f.client(id).create_window();
        let surface = child.surface.clone();
        child.set_app_id("child");
        child.set_parent(Some(&parent));
        child.commit();
        f.roundtrip(id);
        let child = f.client(id).window(&surface);
        child.set_size(200, 200);
        child.attach_new_buffer();
        child.ack_last_and_commit();
        f.double_roundtrip(id);
        let child = window_by_app_id(&mut f, "child").unwrap();
        window_position(&mut f, &child)
    };
    assert_eq!(
        [child_of((-500, -400)), child_of((500, 400))],
        [at(-400, -350), at(600, 450)]
    );
}

#[test]
fn a_send_to_output_truncates_after_halving_in_floats() {
    // A 401x301 window centred on the other output's view centre starts at
    // (-1560.5, -1290.5) and (5439.5, 5209.5).
    let sent_under = |camera: (f64, f64)| {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let out2 = f.add_output(2, (1280, 720));
        output_state(&out2).camera = camera.into();
        let id = f.add_client();
        map_window(&mut f, id, "term", (401, 301));
        let window = window_by_app_id(&mut f, "term").unwrap();
        f.state()
            .execute_action(&Action::SendToOutput(Direction::Right));
        window_position(&mut f, &window)
    };
    assert_eq!(
        [sent_under((-2000.0, -1500.0)), sent_under((5000.0, 5000.0))],
        [at(-1560, -1290), at(5439, 5209)]
    );
}

#[test]
fn a_zoom_to_fit_truncates_each_nav_anchor() {
    // The anchors truncate to (-100, -50) and (500, 400); zoom 1 then centres
    // the view on (200, 175).
    let mut f = Fixture::with_config(config(
        "[navigation]\nanchors = [[-100.2, 50.2], [500.7, -400.7]]\n",
    ));
    f.add_output(1, (1920, 1080));
    f.state().execute_action(&Action::ZoomToFit);
    assert_eq!(f.state().camera_target(), Some(pt(-760.0, -365.0)));
}

#[test]
fn a_drag_truncates_the_dragged_location() {
    let dragged_to = |from: (i32, i32), to: (f64, f64)| {
        let mut f = Fixture::with_config(config("[snap]\nenabled = false\n"));
        let output = f.add_output(1, (1920, 1080));
        let (_, _, window) = window_at(&mut f, "term", (400, 300), from);
        park_view(&mut f, pt(-960.0, -540.0), 1.0);
        let grab = MoveGrab::new(
            grab_start(pt(0.0, 0.0)),
            window.clone(),
            CanvasLoc::from(from),
            output,
            Vec::new(),
        );
        install(&mut f, grab);
        motion(&mut f, to.into());
        end_grab(&mut f);
        window_position(&mut f, &window)
    };
    assert_eq!(
        [
            dragged_to((-500, -400), (-10.5, 10.5)),
            dragged_to((500, 400), (10.5, -10.5))
        ],
        [at(-510, -389), at(510, 389)]
    );
}

#[test]
fn a_drag_onto_another_output_truncates_the_re_anchored_location() {
    // The window corner is (-200.5, -150.5) from the grab point, wherever the
    // pointer lands on the second output.
    let teleported_to = |camera: (f64, f64), to: (f64, f64)| {
        let mut f = Fixture::new();
        let out1 = f.add_output(1, (1920, 1080));
        let out2 = f.add_output(2, (1280, 720));
        let (_, _, window) = window_at(&mut f, "term", (400, 300), (400, 300));
        park_view(&mut f, pt(0.0, 0.0), 1.0);
        output_state(&out2).camera = camera.into();
        let grab = MoveGrab::new(
            grab_start(pt(600.5, 450.5)),
            window.clone(),
            canvas_at(400, 300),
            out1,
            Vec::new(),
        );
        install(&mut f, grab);
        f.state().focused_output = Some(out2);
        motion(&mut f, to.into());
        end_grab(&mut f);
        window_position(&mut f, &window)
    };
    assert_eq!(
        [
            teleported_to((5000.0, 5000.0), (5300.0, 5300.0)),
            teleported_to((-6000.0, -6000.0), (-5300.0, -5300.0))
        ],
        [at(5099, 5149), at(-5500, -5450)]
    );
}

#[test]
fn a_diagonal_nudge_rounds_the_projected_step() {
    // A 5px step on the diagonal is 3.54 px per axis.
    let nudged_by = |dir: Direction| {
        let mut f = Fixture::with_config(config("[navigation]\nnudge_step = 5\n"));
        f.add_output(1, (1920, 1080));
        let (_, _, window) = window_at(&mut f, "term", (400, 300), (0, 0));
        park_view(&mut f, pt(-960.0, -540.0), 1.0);
        let before = window_position(&mut f, &window);
        f.state().execute_action(&Action::NudgeWindow(dir));
        window_position(&mut f, &window) - before
    };
    assert_eq!(
        [
            nudged_by(Direction::DownRight),
            nudged_by(Direction::UpLeft)
        ],
        [at(4, 4), at(-4, -4)]
    );
}

#[test]
fn a_diagonal_resize_step_rounds_the_projected_step() {
    // A 5px step on the diagonal is 3.54 px per axis.
    let configured_after = |action: Action| {
        let mut f = Fixture::with_config(config("[navigation]\nresize_step = 5\n"));
        f.add_output(1, (1920, 1080));
        let (id, surface, _) = window_at(&mut f, "term", (400, 300), (0, 0));
        park_view(&mut f, pt(-960.0, -540.0), 1.0);
        f.state().execute_action(&action);
        last_configured(&mut f, id, &surface)
    };
    assert_eq!(
        [
            configured_after(Action::GrowWindow(Direction::DownRight)),
            configured_after(Action::ShrinkWindow(Direction::DownRight))
        ],
        [(404, 304), (396, 296)]
    );
}

#[test]
fn a_resize_to_snap_rounds_the_distance_to_a_half_pixel_bound() {
    // Under a half-pixel camera the fill bound (outer_gap 12 in) sits at
    // 1907.5 and 907.5: a grow from 400 and a pull-back from 1000 cover
    // 1507.5 and -92.5.
    let width_after = |camera: (f64, f64), pos: (i32, i32), width: u16, dir: Direction| {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let (id, surface, _) = window_at(&mut f, "term", (width, 300), pos);
        park_view(&mut f, camera.into(), 1.0);
        f.state().execute_action(&Action::ResizeToSnap(dir));
        last_configured(&mut f, id, &surface).0
    };
    assert_eq!(
        [
            width_after((-0.5, -600.5), (0, -100), 400, Direction::Right),
            width_after((-1000.5, -600.5), (500, -100), 500, Direction::Left)
        ],
        [1908, 407]
    );
}

/// The sizes a resize grab on each corner asks for after a pointer 10.5 px
/// off its start, each way. `pinned` runs the screen-pinned grab.
fn corner_drag_sizes(pinned: bool) -> Vec<(i32, i32)> {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let (id, surface, window) = window_at(&mut f, "term", (400, 300), (-200, -150));
    park_view(&mut f, pt(-960.0, -540.0), 1.0);
    if pinned {
        pin(&mut f, "term", true);
    }
    let start = pt(0.0, 0.0);
    let mut sizes = Vec::new();
    for edges in [ResizeEdge::BottomRight, ResizeEdge::TopLeft] {
        if pinned {
            let site = f.state().stage.pin_of(&window).unwrap().screen_pos;
            let size = window.geometry().size;
            let loc = window_position(&mut f, &window);
            f.state().begin_client_resize(
                &window,
                &server_surface(&window),
                edges,
                size,
                Some(site),
            );
            let grab = ResizeGrab::new(
                grab_start(start),
                window.clone(),
                edges,
                canvas_at(loc.x, loc.y),
                size,
                output.clone(),
                SizeConstraints::for_window(&window),
                ClusterResizeSnapshot::empty(),
                Some(site),
                None,
            );
            install(&mut f, grab);
        } else {
            install_client_resize_grab(
                &mut f,
                &window,
                edges,
                start,
                output.clone(),
                ClusterResizeSnapshot::empty(),
            );
        }
        for (dx, dy) in [(10.5, -10.5), (-10.5, 10.5)] {
            motion(&mut f, pt(start.x + dx, start.y + dy));
            sizes.push(last_configured(&mut f, id, &surface));
        }
        end_grab(&mut f);
    }
    sizes
}

/// Each edge moves by the pointer travel truncated to 10 px.
const CORNER_DRAG_SIZES: [(i32, i32); 4] = [(410, 290), (390, 310), (390, 310), (410, 290)];

#[test]
fn a_resize_grab_truncates_the_pointer_travel() {
    assert_eq!(corner_drag_sizes(false), CORNER_DRAG_SIZES);
}

#[test]
fn a_pinned_resize_grab_truncates_the_pointer_travel() {
    assert_eq!(corner_drag_sizes(true), CORNER_DRAG_SIZES);
}
