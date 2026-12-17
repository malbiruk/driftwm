//! Pointer lock coordinate space, and staying quiet while the lock holds.
//!
//! A locked client keeps its own cursor and tells the compositor where it is
//! with `set_cursor_position_hint`, in surface-local coordinates. Convert that
//! from the wrong origin, or hand the client an absolute motion it never made,
//! and a client reading absolute positions reads the difference as camera
//! movement.
//!
//! The silence is conditional in both directions: a confined cursor really
//! moves and is owed its motion, and a lock whose surface the cursor has left
//! has to be let go, or it freezes there with nothing to release it.
//!
//! A constraint carrying a region arms only while the pointer is inside it,
//! and the region is surface-local, so the tests below also pin the origin
//! the compositor measures it from — the path that used to deadlock by
//! re-locking the surface's user-data mutex.

use driftwm::canvas::{CanvasPos, canvas_to_screen};
use smithay::backend::input::InputTime;
use smithay::utils::{Logical, Point};
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_confined_pointer_v1::ZwpConfinedPointerV1;
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_locked_pointer_v1::ZwpLockedPointerV1;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1;

use super::client::{ClientId, ConstraintEvent};
use super::input_backend::{
    FakeDevice, key_press, key_release, pointer_relative_motion, pointer_to, trackpad_scroll,
};
use super::{Fixture, PositionOfI32, TICK, config, map_top_layer, map_window, window_by_app_id};
use crate::state::{PointerOver, StageWindow};

const SHADOW: Point<i32, Logical> = Point::new(26, 23);
const GEOMETRY: (i32, i32) = (800, 600);
const GEOMETRY_U16: (u16, u16) = (GEOMETRY.0 as u16, GEOMETRY.1 as u16);

/// Surface-local position of the pointer after [`point_at_window_center`]: the
/// geometry centre, measured from the surface origin the shadow pushes out.
const CENTER_IN_SURFACE: (i32, i32) = (GEOMETRY.0 / 2 + SHADOW.x, GEOMETRY.1 / 2 + SHADOW.y);

/// A mapped window whose surface reaches [`SHADOW`] beyond its geometry on
/// every side, like a client drawing its own shadows. Returns the client
/// surface and the canvas-space *surface* origin, which sits [`SHADOW`] above
/// and left of the geometry origin the stage positions the window by.
fn shadowed_window(f: &mut Fixture, id: ClientId) -> (WlSurface, Point<f64, Logical>) {
    let surface = map_window(
        f,
        id,
        "game",
        (
            (GEOMETRY.0 + SHADOW.x * 2) as u16,
            (GEOMETRY.1 + SHADOW.y * 2) as u16,
        ),
    );
    f.client(id)
        .window(&surface)
        .set_geometry(SHADOW.x, SHADOW.y, GEOMETRY.0, GEOMETRY.1);
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);

    let window = window_by_app_id(f, "game").unwrap();
    assert_eq!(
        window.geometry().loc,
        SHADOW,
        "the window must carry the shadow offset, or this scenario tests nothing"
    );
    let position = f.state().stage.position_of_i32(&window).unwrap();
    (surface, (position - SHADOW).to_f64())
}

/// Put the pointer over the window's center, where a constraint on it can arm.
fn point_at_window_center(f: &mut Fixture, id: ClientId) {
    let window = window_by_app_id(f, "game").unwrap();
    let position = f.state().stage.position_of_i32(&window).unwrap().to_f64();
    pointer_to(
        f,
        &FakeDevice::mouse(),
        position + Point::from((GEOMETRY.0 as f64 / 2.0, GEOMETRY.1 as f64 / 2.0)),
    );
    f.roundtrip(id);
}

/// Put the pointer over the window's center and lock it there.
fn lock_pointer_over(f: &mut Fixture, id: ClientId, surface: &WlSurface) -> ZwpLockedPointerV1 {
    point_at_window_center(f, id);

    let lock = f.client(id).lock_pointer(surface);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_active(),
        "the lock must activate with the pointer over its surface, or this \
         scenario tests nothing"
    );
    lock
}

/// Put the pointer over the window's center and confine it to the surface.
fn confine_pointer_over(
    f: &mut Fixture,
    id: ClientId,
    surface: &WlSurface,
) -> ZwpConfinedPointerV1 {
    point_at_window_center(f, id);

    let confine = f.client(id).confine_pointer(surface);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_active() && !f.state().pointer_constraint_locked(),
        "the confine must activate with the pointer over its surface and must \
         not read as a lock, or this scenario tests nothing"
    );
    confine
}

/// The hint is surface-local, so it must be measured from the surface origin,
/// not the geometry origin the stage positions the window by.
#[test]
fn cursor_position_hint_lands_at_the_surface_origin() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, surface_origin) = shadowed_window(&mut f, id);
    let lock = lock_pointer_over(&mut f, id, &surface);

    lock.set_cursor_position_hint(400.0, 300.0);
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);

    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        surface_origin + Point::from((400.0, 300.0)),
        "a surface-local hint must be measured from the surface origin"
    );
}

/// The pointer never moved — the client moved its own cursor — so re-creating
/// the lock must not replay the hinted position back as a `wl_pointer.motion`.
#[test]
fn relocking_does_not_replay_the_hint_as_motion() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    let lock = lock_pointer_over(&mut f, id, &surface);

    lock.set_cursor_position_hint(400.0, 300.0);
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);

    f.client(id).state.pointer_positions.clear();
    lock.destroy();
    let _relock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);

    assert_eq!(
        f.client(id).state.pointer_positions,
        Vec::new(),
        "tearing the lock down and putting it back must not deliver absolute \
         motion — the pointer is frozen and the client moved its own cursor"
    );
}

/// A scene change away from the cursor must not re-seat pointer focus through
/// the locked surface: the re-seat carries an absolute motion the locked client
/// cannot tell from a real one.
#[test]
fn a_layer_dying_elsewhere_sends_the_locked_client_nothing() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    let _lock = lock_pointer_over(&mut f, id, &surface);

    let layer_surface = map_top_layer(
        &mut f,
        id,
        "notification",
        (300, 100),
        Some(zwlr_layer_surface_v1::Anchor::Top),
    );

    f.client(id).state.pointer_positions.clear();
    f.client(id).layer(&layer_surface).layer_surface.destroy();
    f.client(id).layer(&layer_surface).surface.destroy();
    f.double_roundtrip(id);

    assert_eq!(
        f.client(id).state.pointer_positions,
        Vec::new(),
        "a layer teardown elsewhere on screen must not reach a locked client"
    );
}

/// Fullscreening a window that already holds the cursor lock must leave the
/// lock alone: dropping and re-arming it sends an absolute motion.
#[test]
fn fullscreening_a_locked_game_leaves_its_lock_untouched() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    let _lock = lock_pointer_over(&mut f, id, &surface);

    f.client(id).state.pointer_positions.clear();

    let window = window_by_app_id(&mut f, "game").unwrap();
    f.state().enter_fullscreen(&window, Some(output));
    f.double_roundtrip(id);

    assert!(
        f.state().pointer_constraint_locked(),
        "the game's lock must survive the fullscreen entry"
    );
    assert_eq!(
        f.client(id).state.pointer_positions,
        Vec::new(),
        "fullscreening must not hand the locked client an absolute jump"
    );
}

/// Silent is not the same as skipped. The entry parks the viewport at zoom 1,
/// which moves every canvas point on screen, and the frozen cursor has to be
/// carried along or it ends up somewhere it never was — off the fullscreen rect
/// entirely once the pre-fullscreen zoom was small enough.
#[test]
fn fullscreening_a_locked_game_still_relocates_its_cursor() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    // Zoomed out and panned away from where the entry parks the camera: at the
    // parked zoom 1 with the camera already there the relocation is the
    // identity, and the assertions below would hold whether or not it ran. The
    // pan is relative because the fixture's camera does not start at the canvas
    // origin — an absolute one moves the window off screen, and then the cursor
    // this scenario has to place cannot be reached by any device.
    f.state().set_zoom(0.5);
    let panned = f.state().camera() + Point::from((100.0, 50.0));
    f.state().set_camera(panned);
    let _lock = lock_pointer_over(&mut f, id, &surface);

    let camera_before = f.state().camera();
    let zoom_before = f.state().zoom();
    let frozen = f.state().seat.get_pointer().unwrap().current_location();
    let on_screen = canvas_to_screen(CanvasPos(frozen), camera_before, zoom_before).0;

    let window = window_by_app_id(&mut f, "game").unwrap();
    f.state().enter_fullscreen(&window, Some(output));
    f.double_roundtrip(id);

    let relocated = f.state().seat.get_pointer().unwrap().current_location();
    let camera_after = f.state().camera();
    let zoom_after = f.state().zoom();
    assert_ne!(
        relocated, frozen,
        "the entry rescales the viewport, so the cursor's canvas position has \
         to move with it"
    );
    assert_eq!(
        canvas_to_screen(CanvasPos(relocated), camera_after, zoom_after).0,
        on_screen,
        "a locked cursor must come out of the entry on the screen pixel it went \
         in on"
    );
}

/// A confine is not a freeze — that cursor really does move inside its surface
/// — so the relocation the fullscreen entry applies has to reach the client as
/// motion. Only a lock gets it silently.
#[test]
fn fullscreening_a_confined_client_sends_it_the_motion() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    let _confine = confine_pointer_over(&mut f, id, &surface);

    f.client(id).state.pointer_positions.clear();

    let window = window_by_app_id(&mut f, "game").unwrap();
    f.state().enter_fullscreen(&window, Some(output));
    f.double_roundtrip(id);

    assert!(
        !f.client(id).state.pointer_positions.is_empty(),
        "a confined cursor moves with the viewport, so the entry owes the \
         client the motion — nothing re-seats it afterwards"
    );
    assert!(
        f.state().pointer_constraint_active(),
        "and the confine must be back in force once the motion is out"
    );
}

/// A CSD client that drops its shadow inset on fullscreen gets a corrected
/// surface-local coordinate on its own commit, without waiting for an
/// unrelated refresh. `fullscreening_a_confined_client_sends_it_the_motion`
/// above doesn't exercise this because its client never changes geometry —
/// this one does, the way GTK drops its CSD margin on fullscreen.
#[test]
fn a_csd_client_dropping_its_shadow_on_fullscreen_is_corrected_on_its_own_commit() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    point_at_window_center(&mut f, id);

    let window = window_by_app_id(&mut f, "game").unwrap();
    assert_eq!(
        window.geometry().loc,
        SHADOW,
        "the window must still carry the shadow offset going into \
         fullscreen, or this scenario tests nothing"
    );

    f.state().enter_fullscreen(&window, Some(output));
    f.double_roundtrip(id);
    super::adopt_last_configure(&mut f, id, &surface);

    // The entry's own dispatch used the geometry the client hadn't dropped
    // yet — captured here for contrast with the corrected delivery below.
    let stale_delivery = f.state().last_pointer_delivery.clone();

    // The client's second commit: same content size, but the geometry origin
    // moves to (0, 0) as the shadow inset is dropped.
    f.client(id)
        .window(&surface)
        .set_geometry(0, 0, GEOMETRY.0, GEOMETRY.1);
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);

    assert_eq!(
        window.geometry().loc,
        Point::from((0, 0)),
        "the shadow inset must actually be gone, or this scenario tests nothing"
    );

    let true_origin =
        (f.state().stage.position_of_i32(&window).unwrap() - window.geometry().loc).to_f64();
    let cursor = f.state().seat.get_pointer().unwrap().current_location();
    let expected_local = cursor - true_origin;

    assert_eq!(
        f.client(id).state.pointer_positions.last(),
        Some(&(expected_local.x, expected_local.y)),
        "the commit that drops the shadow must itself correct the client's \
         surface-local coordinate, without waiting for an unrelated refresh \
         to run"
    );
    assert_ne!(
        f.state().last_pointer_delivery,
        stale_delivery,
        "the correction must actually differ from the stale, pre-commit \
         delivery, or this scenario tests nothing"
    );
}

/// The other half of the re-seat guard: a scene change that slides a *different*
/// surface under the frozen cursor strands the lock on a surface the cursor has
/// left. That one has to fall through, clearing the lock and handing the motion
/// to whatever the cursor is over now.
#[test]
fn a_panel_over_a_locked_cursor_takes_the_pointer() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let game_id = f.add_client();
    let panel_id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, game_id);
    let _lock = lock_pointer_over(&mut f, game_id, &surface);

    f.client(panel_id).state.pointer_positions.clear();
    // Output-sized, so it covers the cursor wherever the game was placed; the
    // map's own roundtrip pulls.
    let _panel = map_top_layer(&mut f, panel_id, "panel", (1920, 1080), None);
    f.double_roundtrip(game_id);
    f.double_roundtrip(panel_id);

    assert!(
        !f.state().pointer_constraint_locked(),
        "a lock must not outlive the cursor's surface being covered — the \
         cursor would freeze on a window it is no longer over"
    );
    assert!(
        !f.client(panel_id).state.pointer_positions.is_empty(),
        "the surface that took the cursor must get the motion"
    );
}

/// A camera pan drops a constraint without re-seating focus — that waits for the
/// next frame — so between the two, focus names a surface the cursor has left. A
/// lock re-created in that gap must not arm there: relative motion would take the
/// locked path and the deferred resync bails on an active constraint, leaving the
/// cursor stuck until the next pan.
#[test]
fn a_lock_recreated_after_the_cursor_left_does_not_arm() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    let lock = lock_pointer_over(&mut f, id, &surface);

    // What a camera pan does: the cursor holds its screen position while the
    // canvas slides beneath it, ending up clear of the window it was locked to.
    // Measured off the window rather than written as a fixed canvas point — the
    // fixture centers the window on a camera that is not at the canvas origin,
    // so a hand-picked constant lands *inside* the window and the warp keeps the
    // lock it is supposed to drop.
    let window = window_by_app_id(&mut f, "game").unwrap();
    let above_left = f.state().stage.position_of_i32(&window).unwrap().to_f64();
    f.state()
        .warp_pointer(above_left - Point::from((100.0, 100.0)));
    assert!(
        !f.state().pointer_constraint_active(),
        "the warp must drop the lock it left behind, or this scenario tests \
         nothing"
    );

    // The relock a warp emulator issues on its next frame, while pointer focus
    // still names the game.
    lock.destroy();
    let _relock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);

    assert!(
        !f.state().pointer_constraint_active(),
        "a lock must not arm on a window the cursor has already left"
    );

    let before = f.state().seat.get_pointer().unwrap().current_location();
    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((40.0, 25.0)));
    assert_ne!(
        f.state().seat.get_pointer().unwrap().current_location(),
        before,
        "the cursor must still be free to move"
    );
}

/// A one-shot lock is defunct once deactivated, and a client replaces it by
/// creating another before destroying the old object.
#[test]
fn destroying_a_defunct_oneshot_lock_leaves_its_replacement_to_arm() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (surface, _) = shadowed_window(&mut f, id);
    point_at_window_center(&mut f, id);
    let defunct = f.client(id).lock_pointer_oneshot(&surface);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_active(),
        "the lock must arm, or this scenario tests nothing"
    );
    let window = window_by_app_id(&mut f, "game").unwrap();
    let origin = f.state().stage.position_of_i32(&window).unwrap().to_f64();
    f.state().warp_pointer(origin - Point::from((100.0, 100.0)));
    f.roundtrip(id);
    assert_eq!(
        f.client(id).state.constraint_events.last(),
        Some(&ConstraintEvent::Unlocked),
        "the lock must end, or this scenario tests nothing"
    );
    let _replacement = f.client(id).lock_pointer_oneshot(&surface);
    f.double_roundtrip(id);

    defunct.destroy();
    f.double_roundtrip(id);
    point_at_window_center(&mut f, id);
    f.double_roundtrip(id);

    assert!(f.state().pointer_constraint_active());
    assert_eq!(
        f.client(id).state.constraint_events.last(),
        Some(&ConstraintEvent::Locked),
        "the replacement must tell its client it is locked"
    );
}

#[test]
fn a_locked_pointer_neither_moves_nor_reports_absolute_motion() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    let _lock = lock_pointer_over(&mut f, id, &surface);

    let frozen = f.state().seat.get_pointer().unwrap().current_location();
    f.client(id).state.pointer_positions.clear();

    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((40.0, 25.0)));
    f.double_roundtrip(id);

    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        frozen,
        "a locked pointer must not move"
    );
    assert_eq!(
        f.client(id).state.pointer_positions,
        Vec::new(),
        "a locked client must see relative motion only"
    );
}

#[test]
fn a_region_around_the_pointer_arms_the_lock() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    point_at_window_center(&mut f, id);

    // Reaches less than `SHADOW` from the pointer, so measuring from the
    // geometry origin instead of the surface origin would put it outside.
    let _lock = f.client(id).lock_pointer_with_region(
        &surface,
        &[(
            CENTER_IN_SURFACE.0 - SHADOW.x + 1,
            CENTER_IN_SURFACE.1 - SHADOW.y + 1,
            SHADOW.x * 2 - 2,
            SHADOW.y * 2 - 2,
        )],
    );
    f.double_roundtrip(id);

    assert!(
        f.state().pointer_constraint_active(),
        "a lock whose region covers the pointer must arm"
    );
}

#[test]
fn a_lock_stays_disarmed_until_the_pointer_enters_its_region() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, surface_origin) = shadowed_window(&mut f, id);
    point_at_window_center(&mut f, id);

    // Its centre sits less than `SHADOW` from the near edges, so the same wrong
    // origin would miss it on the way back in — which needs the offset to clear
    // both `SHADOW` components.
    let region = (30, 30, SHADOW.x * 2 - 2, SHADOW.y * 2 - 2);
    let _lock = f.client(id).lock_pointer_with_region(&surface, &[region]);
    f.double_roundtrip(id);

    assert!(
        !f.state().pointer_constraint_active(),
        "a lock must not arm with the pointer outside its region"
    );

    pointer_to(
        &mut f,
        &FakeDevice::mouse(),
        surface_origin
            + Point::from((
                (region.0 + region.2 / 2) as f64,
                (region.1 + region.3 / 2) as f64,
            )),
    );
    f.double_roundtrip(id);

    assert!(
        f.state().pointer_constraint_active(),
        "the lock must arm once the pointer moves inside its region"
    );
}

/// A confine's region is surface-local like a lock's, but unlike a lock the
/// cursor inside it really moves — so the compositor has to hold it in the
/// region itself. Refused, not clamped: clamping to the region's bounding box
/// can slide the cursor onto another output, where the confine could never
/// re-establish.
#[test]
fn a_confine_with_a_region_holds_the_cursor_inside_it() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    point_at_window_center(&mut f, id);

    // Reaches less than `SHADOW` from the pointer on every side, so measuring
    // from the geometry origin instead of the surface origin would read it
    // as outside.
    let region = (
        CENTER_IN_SURFACE.0 - SHADOW.x + 1,
        CENTER_IN_SURFACE.1 - SHADOW.y + 1,
        SHADOW.x * 2 - 2,
        SHADOW.y * 2 - 2,
    );
    let _confine = f
        .client(id)
        .confine_pointer_with_region(&surface, &[region]);
    f.double_roundtrip(id);

    assert!(
        f.state().pointer_constraint_active() && !f.state().pointer_constraint_locked(),
        "a confine whose region covers the pointer must arm and must not read \
         as a lock, or this scenario tests nothing"
    );

    // Past the region's right edge, well short of the window's. A confined move
    // is refused for leaving the surface *or* the region, so a destination off
    // the window would be refused even by a compositor that lost the region.
    let out_of_region = Point::from((40.0, 0.0));
    assert!(
        f64::from(CENTER_IN_SURFACE.0) + out_of_region.x > f64::from(region.0 + region.2)
            && f64::from(CENTER_IN_SURFACE.0) + out_of_region.x < f64::from(SHADOW.x + GEOMETRY.0),
        "the refused destination must land outside the region but still inside \
         the window, or this scenario tests nothing"
    );

    let start = f.state().seat.get_pointer().unwrap().current_location();
    pointer_relative_motion(&mut f, &FakeDevice::mouse(), out_of_region);
    f.double_roundtrip(id);

    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        start,
        "a move out of the confine's region must be refused outright, not \
         clamped to the region's edge"
    );

    // The refusal left the cursor at `start`, so this move sets off from the
    // region's centre exactly like the last one did.
    let in_region = Point::from((10.0, 10.0));
    pointer_relative_motion(&mut f, &FakeDevice::mouse(), in_region);
    f.double_roundtrip(id);

    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        start + in_region,
        "a move that stays inside the region must go through untouched"
    );
}

#[test]
fn a_locked_window_with_subsurface_delivers_relative_motion_only() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, surface_origin) = shadowed_window(&mut f, id);

    let sub_surf = f
        .client(id)
        .create_subsurface(&surface, (100, 100), (400, 300));
    f.double_roundtrip(id);

    // Position cursor over the subsurface (offset 150, 150 from surface origin)
    pointer_to(
        &mut f,
        &FakeDevice::mouse(),
        surface_origin + Point::from((150.0, 150.0)),
    );
    f.double_roundtrip(id);

    use smithay::reexports::wayland_server::Resource as _;
    use wayland_client::Proxy as _;
    let current_focus = f
        .state()
        .seat
        .get_pointer()
        .unwrap()
        .current_focus()
        .map(|f| f.0);
    assert_eq!(
        current_focus.as_ref().map(|s| s.id().protocol_id()),
        Some(sub_surf.id().protocol_id()),
        "pointer focus must be on the subsurface"
    );

    let _lock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);

    assert!(
        f.state().pointer_constraint_locked(),
        "a lock on the toplevel window must arm when focus is on a subsurface"
    );

    let frozen = f.state().seat.get_pointer().unwrap().current_location();
    f.client(id).state.pointer_positions.clear();

    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((20.0, 15.0)));
    f.double_roundtrip(id);

    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        frozen,
        "a locked pointer must not move even when focused on a subsurface"
    );
    assert_eq!(
        f.client(id).state.pointer_positions,
        Vec::new(),
        "a locked subsurface client must see relative motion only, never absolute motion"
    );
    assert!(
        f.state().pointer_constraint_locked(),
        "the lock must remain active after relative motion"
    );

    // Position hint from client moves internal position without sending motion
    _lock.set_cursor_position_hint(50.0, 50.0);
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);

    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        surface_origin + Point::from((50.0, 50.0)),
        "cursor hint must update location relative to surface origin"
    );
    assert_eq!(
        f.client(id).state.pointer_positions,
        Vec::new(),
        "cursor position hint must not replay as absolute motion"
    );
    assert!(
        f.state().pointer_constraint_locked(),
        "the lock must survive cursor position hints"
    );

    // Subsequent relative motion still delivers relative only
    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((10.0, 5.0)));
    f.double_roundtrip(id);

    assert_eq!(
        f.client(id).state.pointer_positions,
        Vec::new(),
        "further motion must remain strictly relative"
    );
}

/// Cover the game's whole surface with a subsurface, the way a game drawing
/// into one does, and lock the pointer to the toplevel with the cursor over it.
/// The surface under the cursor is then never the one holding the lock, and the
/// cursor leaves the window straight from the subsurface.
fn lock_over_a_subsurface(
    f: &mut Fixture,
    id: ClientId,
    surface: &WlSurface,
) -> ZwpLockedPointerV1 {
    use smithay::reexports::wayland_server::Resource as _;
    use wayland_client::Proxy as _;

    let size = (
        (GEOMETRY.0 + SHADOW.x * 2) as u16,
        (GEOMETRY.1 + SHADOW.y * 2) as u16,
    );
    let sub_surf = f.client(id).create_subsurface(surface, (0, 0), size);
    f.double_roundtrip(id);
    point_at_window_center(f, id);
    let focus = f.state().seat.get_pointer().unwrap().current_focus();
    assert_eq!(
        focus.map(|focus| focus.0.id().protocol_id()),
        Some(sub_surf.id().protocol_id()),
        "the cursor must be over the subsurface, or this scenario tests nothing"
    );

    let lock = f.client(id).lock_pointer(surface);
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.constraint_events.last(),
        Some(&ConstraintEvent::Locked),
        "the lock must arm over the subsurface, or this scenario tests nothing"
    );
    lock
}

/// Fullscreening another window under a cursor locked over a subsurface still
/// has to release the lock, or the game is never told it ended.
#[test]
fn fullscreening_another_window_releases_a_lock_held_over_a_subsurface() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let other_id = f.add_client();
    let game_id = f.add_client();

    // Mapped first, so the game's map leaves the camera on the game.
    map_window(&mut f, other_id, "other", (400, 300));
    let (surface, _) = shadowed_window(&mut f, game_id);
    let _lock = lock_over_a_subsurface(&mut f, game_id, &surface);

    let other = window_by_app_id(&mut f, "other").unwrap();
    f.state().enter_fullscreen(&other, Some(output));
    f.double_roundtrip(game_id);
    f.double_roundtrip(other_id);

    assert_eq!(
        f.client(game_id).state.constraint_events.last(),
        Some(&ConstraintEvent::Unlocked),
        "the game must be told its lock ended once another window takes the cursor"
    );
}

/// The session lock takes the cursor from every window, and a lock held over a
/// subsurface has to go with it: smithay's leave releases only a constraint on
/// the surface it leaves.
#[test]
fn locking_the_session_releases_a_lock_held_over_a_subsurface() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let game_id = f.add_client();
    let locker_id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, game_id);
    let _lock = lock_over_a_subsurface(&mut f, game_id, &surface);

    f.client(locker_id).lock_session();
    f.roundtrip(locker_id);
    f.double_roundtrip(game_id);
    assert!(
        f.state().session_lock.is_locked(),
        "the session must lock, or this scenario tests nothing"
    );

    assert_eq!(
        f.client(game_id).state.constraint_events.last(),
        Some(&ConstraintEvent::Unlocked),
        "the game must be told its lock ended once the session lock takes the cursor"
    );
}

/// A pan dispatches straight to whatever slides under the cursor. Carrying the
/// cursor off a game locked over a subsurface has to end the lock, or the
/// game's next cursor hint pulls the freed cursor back onto it.
#[test]
fn panning_off_a_game_releases_a_lock_held_over_a_subsurface() {
    let mut f = Fixture::with_config(super::config(
        "[mouse.on-window]\n\"trackpad-scroll\" = \"pan-viewport\"\n",
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    let lock = lock_over_a_subsurface(&mut f, id, &surface);

    let trackpad = FakeDevice::touchpad();
    for _ in 0..80 {
        trackpad_scroll(&mut f, &trackpad);
        f.double_roundtrip(id);
    }
    assert!(
        f.state()
            .seat
            .get_pointer()
            .unwrap()
            .current_focus()
            .is_none(),
        "the pan must carry the cursor off the game, or this scenario tests nothing"
    );
    assert_eq!(
        f.client(id).state.constraint_events.last(),
        Some(&ConstraintEvent::Unlocked),
        "a pan that carries the cursor off the game must end its lock"
    );

    let cursor = f.state().seat.get_pointer().unwrap().current_location();
    lock.set_cursor_position_hint(5.0, 5.0);
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);
    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        cursor,
        "an ended lock's cursor hint must not move the cursor"
    );
}

/// Super is the default `mod_key`, and `mod+trackpad-scroll` pans by default.
const KEY_LEFTMETA: u32 = 125;
/// `alt+left` moves a window by default.
const KEY_LEFTALT: u32 = 56;

/// A pan that leaves the cursor over the locked game slides the canvas under a
/// frozen cursor: the client is told nothing, and its lock holds.
#[test]
fn a_scroll_pan_under_a_lock_sends_the_locked_client_no_motion() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    let _lock = lock_pointer_over(&mut f, id, &surface);
    key_press(&mut f, KEY_LEFTMETA);
    f.double_roundtrip(id);
    let camera = f.state().camera();
    let constraint_events = f.client(id).state.constraint_events.len();
    f.client(id).state.pointer_positions.clear();

    trackpad_scroll(&mut f, &FakeDevice::touchpad());
    f.double_roundtrip(id);

    assert_ne!(
        f.state().camera(),
        camera,
        "the scroll must pan the camera, or this scenario tests nothing"
    );
    assert_eq!(
        f.client(id).state.pointer_positions,
        Vec::new(),
        "a pan under a lock must not reach the locked client as motion"
    );
    assert!(
        f.state().pointer_constraint_locked(),
        "the cursor is still over the game, so its lock must hold"
    );
    assert_eq!(
        f.client(id).state.constraint_events[constraint_events..],
        [],
        "the lock must hold through the pan without a release"
    );

    key_release(&mut f, KEY_LEFTMETA);
}

/// The "game" window pinned under the identity view, the pointer locked over
/// its centre. A pin stays put on screen as the camera moves under it.
fn locked_pinned_game(f: &mut Fixture, id: ClientId) -> ZwpLockedPointerV1 {
    let (surface, _) = shadowed_window(f, id);
    let window = window_by_app_id(f, "game").unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), (400, 200), false);
    f.state().with_output_state(|os| {
        os.camera = Point::from((0.0, 0.0));
        os.camera_target = None;
        os.zoom = 1.0;
        os.zoom_target = None;
    });
    f.state().pin_window(&window).unwrap();
    f.double_roundtrip(id);
    let lock = lock_pointer_over(f, id, &surface);
    assert_eq!(
        f.state().pointer_over,
        PointerOver::Pinned,
        "test setup bug: the pointer must rest on the pin"
    );
    lock
}

#[test]
fn a_scroll_pan_over_a_locked_pinned_window_keeps_the_lock_and_sends_no_motion() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let _lock = locked_pinned_game(&mut f, id);
    key_press(&mut f, KEY_LEFTMETA);
    f.double_roundtrip(id);
    let camera = f.state().camera();
    let constraint_events = f.client(id).state.constraint_events.len();
    f.client(id).state.pointer_positions.clear();

    trackpad_scroll(&mut f, &FakeDevice::touchpad());
    f.double_roundtrip(id);

    assert_ne!(
        f.state().camera(),
        camera,
        "the scroll must pan the camera, or this scenario tests nothing"
    );
    assert_eq!(
        f.client(id).state.pointer_positions,
        Vec::new(),
        "a pan under a lock must not reach the locked client as motion"
    );
    assert!(
        f.state().pointer_constraint_locked(),
        "the cursor is still over the pin, so its lock must hold"
    );
    assert_eq!(
        f.client(id).state.constraint_events[constraint_events..],
        [],
        "the lock must hold through the pan without a release"
    );

    key_release(&mut f, KEY_LEFTMETA);
}

/// A client that moves its own cursor with a hint knows where it is, so
/// tearing the lock down and putting it back must not tell it as motion — over
/// a pin as over any window.
#[test]
fn relocking_over_a_pinned_window_does_not_replay_the_hint_as_motion() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let lock = locked_pinned_game(&mut f, id);
    let surface = f.client(id).state.windows[0].surface.clone();
    let before = f.state().seat.get_pointer().unwrap().current_location();

    lock.set_cursor_position_hint(400.0, 300.0);
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);
    f.client(id).state.pointer_positions.clear();
    lock.destroy();
    let _relock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);

    assert_ne!(
        f.state().seat.get_pointer().unwrap().current_location(),
        before,
        "precondition: the hint moved the cursor"
    );
    assert_eq!(f.client(id).state.pointer_positions, Vec::new());
}

#[test]
fn a_camera_flight_under_a_locked_pinned_window_keeps_the_lock() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let _lock = locked_pinned_game(&mut f, id);
    let constraint_events = f.client(id).state.constraint_events.len();

    f.state()
        .with_output_state(|os| os.camera_target = Some(Point::from((600.0, 400.0))));
    for _ in 0..20 {
        f.state().tick_viewports(TICK);
    }
    f.double_roundtrip(id);

    assert!(
        f.state().camera().x > 300.0,
        "the flight must carry the camera far, or this scenario tests nothing"
    );
    assert!(
        f.state().pointer_constraint_locked(),
        "the cursor is still over the pin, so its lock must hold"
    );
    assert_eq!(
        f.client(id).state.constraint_events[constraint_events..],
        [],
        "the lock must hold through the flight without a release"
    );
}

/// A cursor crossing from a subsurface onto its own toplevel has not left the
/// window, so a confine held over the subsurface stays in force without so much
/// as a flap.
#[test]
fn a_confine_held_over_a_subsurface_survives_crossing_onto_the_toplevel() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let (surface, surface_origin) = shadowed_window(&mut f, id);
    f.client(id)
        .create_subsurface(&surface, (100, 100), (400, 300));
    f.double_roundtrip(id);
    pointer_to(
        &mut f,
        &FakeDevice::mouse(),
        surface_origin + Point::from((150.0, 150.0)),
    );
    f.double_roundtrip(id);
    let _confine = f.client(id).confine_pointer(&surface);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_active(),
        "the confine must arm over the subsurface, or this scenario tests nothing"
    );

    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((-100.0, -100.0)));
    f.double_roundtrip(id);

    use smithay::reexports::wayland_server::Resource as _;
    use wayland_client::Proxy as _;
    let focus = f.state().seat.get_pointer().unwrap().current_focus();
    assert_eq!(
        focus.map(|focus| focus.0.id().protocol_id()),
        Some(surface.id().protocol_id()),
        "the cursor must have crossed onto the toplevel, or this scenario tests nothing"
    );
    assert_eq!(
        f.client(id).state.constraint_events,
        vec![ConstraintEvent::Confined],
        "the confine must hold across the window's own surfaces"
    );
}

/// A motion the confine rejects still reaches the client as relative motion,
/// and smithay records its focus as the one a grab's release re-enters. Held
/// over a subsurface, that focus keeps the subsurface's own origin: the enter
/// after an Alt-drag's release lands where the cursor sits in the subsurface,
/// not where it sits in the toplevel.
#[test]
fn a_grab_released_over_a_confined_subsurface_reenters_it_at_its_own_coordinates() {
    use super::input_backend::{press, release};

    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (surface, surface_origin) = shadowed_window(&mut f, id);
    f.client(id)
        .create_subsurface(&surface, (100, 100), (400, 300));
    f.double_roundtrip(id);
    let mouse = FakeDevice::mouse();
    let held_at = surface_origin + Point::from((150.0, 150.0));
    pointer_to(&mut f, &mouse, held_at);
    f.double_roundtrip(id);
    let _confine = f.client(id).confine_pointer(&surface);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_active(),
        "test setup bug: the confine must arm over the subsurface"
    );

    pointer_relative_motion(&mut f, &mouse, Point::from((-1000.0, 0.0)));
    f.double_roundtrip(id);
    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        held_at,
        "test setup bug: the confine must reject a motion out of the window"
    );

    f.client(id).state.pointer_positions.clear();
    key_press(&mut f, KEY_LEFTALT);
    press(&mut f, &mouse, driftwm::config::BTN_LEFT);
    f.double_roundtrip(id);
    release(&mut f, &mouse, driftwm::config::BTN_LEFT);
    f.double_roundtrip(id);
    key_release(&mut f, KEY_LEFTALT);
    f.double_roundtrip(id);

    assert_eq!(
        f.client(id).state.pointer_positions.last(),
        Some(&(50.0, 50.0)),
        "the release must re-enter the subsurface at its own coordinates"
    );
}

/// A destroyed subsurface is cut from its parent first, so nothing can walk up
/// from it to the toplevel's lock. The lock still has to end once the cursor
/// is left over bare canvas, or the game's next cursor hint pulls the free
/// cursor back.
#[test]
fn destroying_the_subsurface_under_a_locked_cursor_releases_the_lock() {
    use smithay::reexports::wayland_server::Resource as _;
    use wayland_client::Proxy as _;

    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "game", (800, 600));
    let window = window_by_app_id(&mut f, "game").unwrap();
    // Overhangs the toplevel's right edge, so its destruction leaves the
    // cursor over nothing.
    let sub_surf = f
        .client(id)
        .create_subsurface(&surface, (700, 100), (300, 100));
    f.double_roundtrip(id);
    let position = f.state().stage.position_of_i32(&window).unwrap().to_f64();
    pointer_to(
        &mut f,
        &FakeDevice::mouse(),
        position + Point::from((850.0, 150.0)),
    );
    f.double_roundtrip(id);
    let focus = f.state().seat.get_pointer().unwrap().current_focus();
    assert_eq!(
        focus.map(|focus| focus.0.id().protocol_id()),
        Some(sub_surf.id().protocol_id()),
        "the cursor must be over the overhanging subsurface, or this scenario \
         tests nothing"
    );
    let lock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.constraint_events.last(),
        Some(&ConstraintEvent::Locked),
        "the lock must arm over the subsurface, or this scenario tests nothing"
    );

    sub_surf.destroy();
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);
    assert!(
        f.state()
            .seat
            .get_pointer()
            .unwrap()
            .current_focus()
            .is_none(),
        "the cursor must be left over bare canvas, or this scenario tests nothing"
    );
    assert_eq!(
        f.client(id).state.constraint_events.last(),
        Some(&ConstraintEvent::Unlocked),
        "the lock must end once the cursor is off the window"
    );

    let cursor = f.state().seat.get_pointer().unwrap().current_location();
    lock.set_cursor_position_hint(5.0, 5.0);
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);
    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        cursor,
        "an ended lock's cursor hint must not move the cursor"
    );
}

/// A subsurface destroyed inside the window leaves the cursor over the
/// toplevel, so the lock must hold without so much as a flap — a oneshot lock
/// would not come back.
#[test]
fn destroying_a_subsurface_inside_a_locked_window_keeps_the_lock() {
    use smithay::reexports::wayland_server::Resource as _;
    use wayland_client::Proxy as _;

    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (surface, surface_origin) = shadowed_window(&mut f, id);
    let sub_surf = f
        .client(id)
        .create_subsurface(&surface, (100, 100), (400, 300));
    f.double_roundtrip(id);
    pointer_to(
        &mut f,
        &FakeDevice::mouse(),
        surface_origin + Point::from((150.0, 150.0)),
    );
    f.double_roundtrip(id);
    let _lock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.constraint_events,
        vec![ConstraintEvent::Locked],
        "the lock must arm over the subsurface, or this scenario tests nothing"
    );

    sub_surf.destroy();
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);
    let focus = f.state().seat.get_pointer().unwrap().current_focus();
    assert_eq!(
        focus.map(|focus| focus.0.id().protocol_id()),
        Some(surface.id().protocol_id()),
        "the cursor must be left over the toplevel, or this scenario tests nothing"
    );
    assert_eq!(
        f.client(id).state.constraint_events,
        vec![ConstraintEvent::Locked],
        "the cursor never left the window, so the lock must not be released"
    );
}

/// A window may lock its toplevel and then one of its subsurfaces too. Only the
/// nearer lock applies, and once the cursor leaves the window every lock the
/// game was given must have ended, or a forgotten one keeps taking its hints.
#[test]
fn every_nested_lock_ends_once_the_cursor_leaves_the_window() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (surface, surface_origin) = shadowed_window(&mut f, id);
    let sub_surf = f
        .client(id)
        .create_subsurface(&surface, (100, 100), (400, 300));
    f.double_roundtrip(id);
    pointer_to(
        &mut f,
        &FakeDevice::mouse(),
        surface_origin + Point::from((150.0, 150.0)),
    );
    f.double_roundtrip(id);
    let _window_lock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);
    let _sub_lock = f.client(id).lock_pointer(&sub_surf);
    f.double_roundtrip(id);
    assert!(
        f.state().pointer_constraint_locked(),
        "the locks must arm, or this scenario tests nothing"
    );

    f.state()
        .warp_pointer(surface_origin - Point::from((100.0, 100.0)));
    f.double_roundtrip(id);
    assert!(
        f.state()
            .seat
            .get_pointer()
            .unwrap()
            .current_focus()
            .is_none(),
        "the cursor must be off the window, or this scenario tests nothing"
    );

    let events = &f.client(id).state.constraint_events;
    let count = |kind| events.iter().filter(|&&event| event == kind).count();
    assert_eq!(
        count(ConstraintEvent::Unlocked),
        count(ConstraintEvent::Locked),
        "every lock that armed must have ended ({events:?})"
    );
}

/// A held button pins focus to the surface it pressed, even one the client has
/// detached from the window by destroying only its subsurface role. The cursor
/// never left the window, so the lock must not end under the click.
#[test]
fn a_held_click_over_a_detached_subsurface_keeps_the_lock() {
    use super::input_backend::{press, release};
    use smithay::reexports::wayland_server::Resource as _;
    use wayland_client::Proxy as _;

    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (surface, _) = shadowed_window(&mut f, id);
    let size = (
        (GEOMETRY.0 + SHADOW.x * 2) as u16,
        (GEOMETRY.1 + SHADOW.y * 2) as u16,
    );
    let (sub_surf, role) = f
        .client(id)
        .create_subsurface_with_role(&surface, (0, 0), size);
    f.double_roundtrip(id);
    point_at_window_center(&mut f, id);
    let focus = f.state().seat.get_pointer().unwrap().current_focus();
    assert_eq!(
        focus.map(|focus| focus.0.id().protocol_id()),
        Some(sub_surf.id().protocol_id()),
        "the cursor must be over the subsurface, or this scenario tests nothing"
    );
    let _lock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);

    let mouse = FakeDevice::mouse();
    press(&mut f, &mouse, driftwm::config::BTN_LEFT);
    f.double_roundtrip(id);
    role.destroy();
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);
    let during_click = f.client(id).state.constraint_events.clone();
    release(&mut f, &mouse, driftwm::config::BTN_LEFT);
    f.double_roundtrip(id);

    assert_eq!(
        during_click,
        vec![ConstraintEvent::Locked],
        "the lock must hold while the click pins the cursor inside the window"
    );
}

/// A pan or a session lock moves focus outside the pull, and the lock it
/// strands stays active until the pull that follows. A hint arriving in that
/// gap must not drag the cursor back onto the game.
#[test]
fn a_hint_arriving_before_the_pull_does_not_move_a_released_cursor() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (surface, _) = shadowed_window(&mut f, id);
    let lock = lock_over_a_subsurface(&mut f, id, &surface);

    let cursor = f.state().seat.get_pointer().unwrap().current_location();
    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
    f.state()
        .dispatch_pointer_motion(None, cursor, serial, InputTime::from_millis(0));
    let pointer = f.state().seat.get_pointer().unwrap();
    pointer.frame(f.state());

    lock.set_cursor_position_hint(5.0, 5.0);
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);
    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        cursor,
        "a hint from a lock the cursor has left must not move the cursor"
    );
}

/// A hint sent in the same batch as the destruction of the subsurface under the
/// cursor reaches the compositor before the pull has re-seated focus on the
/// toplevel. The lock holds through that, so its hint has to apply too.
#[test]
fn a_hint_batched_with_destroying_an_inner_subsurface_applies() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (surface, surface_origin) = shadowed_window(&mut f, id);
    let sub_surf = f
        .client(id)
        .create_subsurface(&surface, (100, 100), (400, 300));
    f.double_roundtrip(id);
    pointer_to(
        &mut f,
        &FakeDevice::mouse(),
        surface_origin + Point::from((150.0, 150.0)),
    );
    f.double_roundtrip(id);
    let lock = f.client(id).lock_pointer(&surface);
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.constraint_events,
        vec![ConstraintEvent::Locked],
        "the lock must arm over the subsurface, or this scenario tests nothing"
    );

    sub_surf.destroy();
    lock.set_cursor_position_hint(300.0, 200.0);
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);
    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        surface_origin + Point::from((300.0, 200.0)),
        "a lock that still holds must take its hint"
    );
}

/// A press handled after a session lock request but before the pull that
/// follows starts a click grab on nothing. The lock screen still takes the
/// game's lock, and the game's hints must not move a cursor the lock screen
/// keeps in screen space.
#[test]
fn a_click_racing_the_session_lock_does_not_keep_the_game_lock() {
    use super::input_backend::{press, release};

    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let game_id = f.add_client();
    let locker_id = f.add_client();
    let (surface, _) = shadowed_window(&mut f, game_id);
    let lock = lock_over_a_subsurface(&mut f, game_id, &surface);

    f.client(locker_id).lock_session();
    f.client(locker_id).flush();
    f.state.server.dispatch_clients();
    assert!(
        f.state().session_lock.is_locked(),
        "the session must lock before the press, or this scenario tests nothing"
    );
    let mouse = FakeDevice::mouse();
    press(&mut f, &mouse, driftwm::config::BTN_LEFT);
    f.double_roundtrip(game_id);

    let cursor = f.state().seat.get_pointer().unwrap().current_location();
    lock.set_cursor_position_hint(5.0, 5.0);
    f.client(game_id).window(&surface).commit();
    f.double_roundtrip(game_id);

    assert_eq!(
        f.client(game_id).state.constraint_events.last(),
        Some(&ConstraintEvent::Unlocked),
        "the lock screen must take the game's lock even under a held click"
    );
    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        cursor,
        "the game's hint must not move the lock screen's cursor"
    );
    release(&mut f, &mouse, driftwm::config::BTN_LEFT);
}

/// Relative motion under a lock skips the blanket redraw mark, since the
/// cursor is frozen and the game redraws through its own commits. A lock the
/// toplevel holds is the same lock when the cursor is over its subsurface.
#[test]
fn relative_motion_under_a_lock_held_over_a_subsurface_marks_no_output_dirty() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    // `mark_all_dirty` copies `active_outputs`, which only the udev backend
    // populates, so without this no motion could mark anything.
    f.state().active_outputs.insert(output);
    let id = f.add_client();

    let (surface, _) = shadowed_window(&mut f, id);
    let _lock = lock_over_a_subsurface(&mut f, id, &surface);

    f.state().redraws_needed.clear();
    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((40.0, 25.0)));

    assert!(
        f.state().redraws_needed.is_empty(),
        "relative motion under a lock must not mark the outputs dirty"
    );
}

/// Map an 800x600 "game" window with its top-left at screen `(x, y)` under the
/// identity view, confine the pointer to it, and rest the pointer at its
/// centre. Returns that centre.
fn confine_game_at(f: &mut Fixture, id: ClientId, x: i32, y: i32) -> Point<f64, Logical> {
    let surface = map_window(f, id, "game", GEOMETRY_U16);
    let window = window_by_app_id(f, "game").unwrap();
    f.state()
        .map_window(StageWindow::Client(window), (x, y), false);
    f.state().with_output_state(|os| {
        os.camera = Point::from((0.0, 0.0));
        os.camera_target = None;
        os.zoom = 1.0;
        os.zoom_target = None;
    });
    let _confine = confine_pointer_over(f, id, &surface);
    let center = f.state().seat.get_pointer().unwrap().current_location();
    assert_eq!(
        center,
        Point::from((f64::from(x) + 400.0, f64::from(y) + 300.0)),
        "precondition: under the identity view the pointer rests at the window centre"
    );
    assert_eq!(
        f.state().pointer_over,
        PointerOver::Canvas,
        "precondition: a pointer on a plain canvas window reads as over the canvas"
    );
    center
}

/// A confined move is refused for leaving the surface, but the pick that
/// judged it has already written `pointer_over`, and the refusal has to restore
/// it: the cursor is still on the confined canvas window. Checked straight
/// after the event, before any dispatch — the per-iteration pull would repair
/// it on its own.
#[test]
fn a_rejected_confined_move_onto_a_pinned_window_leaves_what_the_pointer_is_over_as_it_was() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "pin"
pinned_to_screen = true
size = [400, 300]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;

    // Flush against the pin's left edge, vertically centred on it, so the
    // pointer lands on the pin with no gap in between.
    let center = confine_game_at(
        &mut f,
        id,
        site.x - GEOMETRY.0,
        site.y + 150 - GEOMETRY.1 / 2,
    );
    let delta = Point::from((400.0 + 50.0, 0.0));
    assert!(
        f.state().pinned_element_under(center + delta).is_some(),
        "precondition: the move lands on the pinned window"
    );

    pointer_relative_motion(&mut f, &FakeDevice::mouse(), delta);

    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        center,
        "sanity: the move was rejected and the cursor stayed put"
    );
    assert_eq!(
        f.state().pointer_over,
        PointerOver::Canvas,
        "the cursor is still on the confined canvas window, not the pin it was refused onto"
    );
}

#[test]
fn a_rejected_confined_move_onto_a_layer_bar_leaves_what_the_pointer_is_over_as_it_was() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_top_layer(
        &mut f,
        id,
        "bar",
        (1920, 40),
        Some(
            zwlr_layer_surface_v1::Anchor::Bottom
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
        ),
    );

    // Bottom edge at y = 1000, clear of the bar's 1040..1080 band.
    let center = confine_game_at(&mut f, id, 500, 400);
    let delta = Point::from((0.0, 300.0 + 60.0));
    assert!(
        f.state()
            .layer_surface_under(center + delta, center + delta, &[WlrLayer::Top])
            .is_some(),
        "precondition: the move lands on the bar"
    );

    pointer_relative_motion(&mut f, &FakeDevice::mouse(), delta);

    assert_eq!(
        f.state().seat.get_pointer().unwrap().current_location(),
        center,
        "sanity: the move was rejected and the cursor stayed put"
    );
    assert_eq!(
        f.state().pointer_over,
        PointerOver::Canvas,
        "the cursor is still on the confined canvas window, not the bar it was refused onto"
    );
}
