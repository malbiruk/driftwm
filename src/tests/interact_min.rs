//! `zoom.interact_min` ("pick mode"): below the threshold a canvas window or
//! stand-in stops receiving pointer input and becomes one uniform click/drag
//! target — a left click centers it on release, a drag past the slop moves it,
//! a middle click closes it, and pointer focus is suppressed over it in both
//! cascades. Above the threshold (or with the feature off at `0.0`) nothing
//! changes.

use driftwm::canvas::{CanvasPos, canvas_to_screen};
use driftwm::config::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BindingContext, Config, MouseAction};
use smithay::backend::input::AxisSource;
use smithay::input::keyboard::ModifiersState;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::utils::{IsAlive, Point, Rectangle, SERIAL_COUNTER, Size};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1;

use crate::state::{PickTarget, StageWindow};

use super::client::ClientId;
use super::input_backend::{
    FakeDevice, click, key_press, key_release, pointer_relative_motion, pointer_to,
    pointer_to_screen, press, release, trackpad_scroll, trackpad_swipe,
};
use super::{
    Fixture, PositionOfI32, config, give_ssd, map_window, resizing_edge, settle, window_by_app_id,
};

/// The evdev code `key_press` reports Alt as, the modifier of the default
/// `alt+left` move binding.
const KEY_LEFTALT: u32 = 56;

/// Feature armed with a 0.5 threshold.
fn config_pick() -> Config {
    config(
        r#"
        [zoom]
        interact_min = 0.5
    "#,
    )
}

/// As `config_pick`, plus a `widget = "movable"` rule and a `widget = true` one.
fn config_pick_widgets() -> Config {
    config(
        r#"
        [zoom]
        interact_min = 0.5
        [[window_rules]]
        app_id = "movable"
        widget = "movable"
        [[window_rules]]
        app_id = "nailed"
        widget = true
    "#,
    )
}

/// [`map_client_at`] for a 400×300 window that also hands back its client, so
/// a scenario can read what the client received.
fn map_client_with_id_at(
    f: &mut Fixture,
    app_id: &str,
    pos: (i32, i32),
) -> (ClientId, smithay::desktop::Window) {
    let id = f.add_client();
    map_window(f, id, app_id, (400, 300));
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), pos, false);
    (id, window)
}

/// [`map_client_with_id_at`] that also hands back the client's own surface, so
/// a scenario can read what that window received.
fn map_client_side_at(
    f: &mut Fixture,
    app_id: &str,
    pos: (i32, i32),
) -> (ClientId, WlSurface, smithay::desktop::Window) {
    let id = f.add_client();
    let surface = map_window(f, id, app_id, (400, 300));
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), pos, true);
    (id, surface, window)
}

fn close_requested(f: &mut Fixture, id: ClientId, surface: &WlSurface) -> bool {
    f.roundtrip(id);
    f.client(id).window(surface).close_requested
}

/// Map a client and park it at a known canvas position, so a body point is
/// predictable. Returns the server-side window.
fn map_client_at(
    f: &mut Fixture,
    app_id: &str,
    size: (u16, u16),
    pos: (i32, i32),
) -> smithay::desktop::Window {
    let id = f.add_client();
    map_window(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), pos, true);
    window
}

fn pt(x: f64, y: f64) -> Point<f64, smithay::utils::Logical> {
    Point::from((x, y))
}

/// Drop the camera/zoom targets a window's activation left behind, so a later
/// assertion sees only what the pick itself did (as `auto_navigate_click` does).
fn clear_targets(f: &mut Fixture) {
    f.state().with_output_state(|os| {
        os.camera_target = None;
        os.zoom_target = None;
    });
}

fn pointer(f: &mut Fixture) -> smithay::input::pointer::PointerHandle<crate::state::DriftWm> {
    f.state().seat.get_pointer().unwrap()
}

/// Above the threshold, pick mode is inert: a press over a window is not
/// consumed and nothing is armed.
#[test]
fn above_threshold_press_is_not_consumed() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let _window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    f.state().set_zoom(0.8);

    let pointer = pointer(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    let consumed = f
        .state()
        .try_pick_button(&pointer, pt(700.0, 550.0), BTN_LEFT, serial, mods());

    assert!(!consumed, "above the threshold a press falls through");
    assert!(f.state().pending_pick.is_none(), "nothing is armed");
}

/// Below the threshold, a left press over a window is consumed and arms a
/// client pick.
#[test]
fn below_threshold_press_over_window_arms() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let _window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    f.state().set_zoom(0.3);

    let pointer = pointer(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    let consumed = f
        .state()
        .try_pick_button(&pointer, pt(700.0, 550.0), BTN_LEFT, serial, mods());

    assert!(consumed, "a press over a window in pick mode is consumed");
    let armed = f.state().pending_pick.as_ref().map(|p| p.target.clone());
    assert!(
        matches!(armed, Some(PickTarget::Client(_))),
        "a client pick is armed"
    );
}

/// A held-modifier move binding wins over pick mode, so `alt/super+drag`
/// still moves a single window: the press is not consumed and nothing is armed.
#[test]
fn held_modifier_binding_defers_to_bindings() {
    let mut f = Fixture::with_config(config(
        r#"
            [zoom]
            interact_min = 0.5
            [mouse.anywhere]
            "super+left" = "move-window"
        "#,
    ));
    f.add_output(1, (1920, 1080));
    let _window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    f.state().set_zoom(0.3);

    let held = ModifiersState {
        logo: true,
        ..Default::default()
    };
    let pointer = pointer(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    let consumed = f
        .state()
        .try_pick_button(&pointer, pt(700.0, 550.0), BTN_LEFT, serial, held);

    assert!(!consumed, "a held-modifier binding wins over pick mode");
    assert!(f.state().pending_pick.is_none(), "no pick armed");
}

/// A press on a stand-in's close button is consumed and arms a suspended
/// pick — the `×` is bypassed, so the stand-in is not dismissed.
#[test]
fn stand_in_press_arms_and_bypasses_close_button() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let sid = f
        .state()
        .insert_suspended_for_test(1, (500, 500), Size::from((400, 300)), "s", "S");
    // At 0.3 the whole 25 px bar lies in the 8 screen px top band, which
    // resizes; at 0.45 the band is 17.8 px and the bar's lower part clears it.
    f.state().set_zoom(0.45);

    // The close button sits on the right of the 25px bar band.
    let close = pt(500.0 + 400.0 - 20.0, 500.0 - 3.0);
    let pointer = pointer(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    let consumed = f
        .state()
        .try_pick_button(&pointer, close, BTN_LEFT, serial, mods());

    assert!(consumed, "a press over a stand-in is consumed");
    assert!(
        f.state().find_suspended(sid).is_some(),
        "the close button is bypassed below the threshold — not a dismiss"
    );
    let armed = f.state().pending_pick.as_ref().map(|p| p.target.clone());
    assert!(
        matches!(armed, Some(PickTarget::Suspended(s)) if s == sid),
        "a suspended pick is armed"
    );

    f.state().dismiss_suspended(sid);
}

/// A press on a stand-in's relaunch label is likewise a plain pick — the
/// label is bypassed, so it does not fire the relaunch.
#[test]
fn stand_in_press_bypasses_relaunch_label() {
    let tmp = super::real::TempDir::new();
    std::fs::write(
        tmp.path().join("s.desktop"),
        "[Desktop Entry]\nType=Application\nName=S\nExec=s\n",
    )
    .unwrap();
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    f.state().desktop_entry_cache = Some(driftwm::desktop_entry::DesktopEntryCache::new(vec![
        tmp.path().to_path_buf(),
    ]));
    let sid = f
        .state()
        .insert_suspended_for_test(1, (500, 500), Size::from((400, 300)), "s", "S");
    // Simulate a rendered label centered in the body (render doesn't run here).
    f.state()
        .find_suspended(sid)
        .unwrap()
        .chrome
        .borrow_mut()
        .label_rect = Some(Rectangle::new(
        Point::from((150, 130)),
        Size::from((100, 40)),
    ));
    f.state().set_zoom(0.3);

    let label = pt(500.0 + 200.0, 500.0 + 150.0);
    let pointer = pointer(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    let consumed = f
        .state()
        .try_pick_button(&pointer, label, BTN_LEFT, serial, mods());

    assert!(consumed, "a press over the label is consumed");
    assert!(
        !f.state().is_suspended_launching(sid),
        "the relaunch label is bypassed below the threshold"
    );

    f.state().dismiss_suspended(sid);
}

/// A press over empty canvas is not consumed — it falls through to the
/// normal on-canvas dispatch.
#[test]
fn press_over_empty_canvas_falls_through() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let _window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    f.state().set_zoom(0.3);

    let pointer = pointer(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    // Far from the window.
    let consumed =
        f.state()
            .try_pick_button(&pointer, pt(4000.0, 4000.0), BTN_LEFT, serial, mods());

    assert!(!consumed, "empty canvas falls through");
    assert!(f.state().pending_pick.is_none());
}

/// A resolve within the slop fires the centre: the camera and zoom animate
/// toward the window at 1.0.
#[test]
fn resolve_within_slop_centers_the_window() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let window = map_client_at(&mut f, "w", (400, 300), (5000, 400));
    f.state().set_zoom(0.3);
    clear_targets(&mut f);

    let press = pt(5200.0, 550.0);
    f.state()
        .arm_pick(PickTarget::Client(window), press, BTN_LEFT, None);
    f.state().resolve_pick(BTN_LEFT);

    assert_eq!(
        f.state().zoom_target(),
        Some(1.0),
        "a pick resets zoom to 1.0"
    );
    assert!(
        f.state().camera_target().is_some(),
        "a pick pans toward the window"
    );
}

/// A drag past the slop promotes to a move and cancels the pick, so a
/// later release resolves to nothing.
#[test]
fn drag_past_slop_promotes_and_cancels_the_pick() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    f.state().set_zoom(0.3);

    let press = pt(700.0, 550.0);
    f.state()
        .arm_pick(PickTarget::Client(window), press, BTN_LEFT, None);
    // The real press path records the held button (track_held_button); a promote
    // requires it still held, so mirror that here.
    f.state().held_buttons.insert(BTN_LEFT);

    // 100 canvas px at zoom 0.3 ≈ 30 screen px, well past the 5 px slop.
    let promoted = f.state().maybe_promote_pick(press + pt(100.0, 0.0));

    assert!(promoted, "a drag past the slop promotes to a move");
    assert!(
        f.state().pending_pick.is_none(),
        "promotion cancels the pick, so a release won't also center"
    );
}

/// A resolve drops a pick — no centre — when the target's client has died.
/// Without the alive guard the camera would animate to the canvas origin.
#[test]
fn resolve_drops_when_target_died() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "w", (400, 300));
    let window = window_by_app_id(&mut f, "w").unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), (500, 400), true);
    f.state().set_zoom(0.3);
    clear_targets(&mut f);

    f.state()
        .arm_pick(PickTarget::Client(window), pt(700.0, 550.0), BTN_LEFT, None);
    f.kill_client(id);
    f.pump(10);

    f.state().resolve_pick(BTN_LEFT);

    assert!(
        f.state().camera_target().is_none(),
        "a dead pick target must not pan to origin"
    );
}

/// A resolve on a different output than the press drops the pick — the
/// press coords are incomparable across outputs. Both outputs sit below the
/// threshold, so only the output guard (not the pick-mode guard) can drop it.
#[test]
fn resolve_drops_on_different_output() {
    let mut f = Fixture::with_config(config_pick());
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1280, 720));
    let window = map_client_at(&mut f, "w", (400, 300), (500, 400));

    // Put both outputs below the threshold, so out2 is still in pick mode when
    // the release lands there — the pick-mode guard would pass, isolating the
    // cross-output guard as the sole reason the pick drops.
    f.state().focused_output = Some(out2.clone());
    f.state().set_zoom(0.3);
    f.state().focused_output = Some(out1);
    f.state().set_zoom(0.3);

    f.state()
        .arm_pick(PickTarget::Client(window), pt(700.0, 550.0), BTN_LEFT, None);
    f.state().focused_output = Some(out2);
    clear_targets(&mut f);
    assert!(
        f.state().pick_mode(),
        "the release output is still in pick mode"
    );
    f.state().resolve_pick(BTN_LEFT);

    assert!(
        f.state().camera_target().is_none(),
        "a cross-output release must not center"
    );
}

/// A resolve while a grab is active drops the pick — a grab installed
/// between press and release (gesture, edge-pan) owns the interaction.
#[test]
fn resolve_drops_while_grabbed() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let sid = f
        .state()
        .insert_suspended_for_test(1, (500, 500), Size::from((400, 300)), "s", "S");
    f.state().set_zoom(0.3);

    f.state()
        .arm_pick(PickTarget::Suspended(sid), pt(700.0, 650.0), BTN_LEFT, None);

    // Install a real grab by dragging the stand-in's title bar.
    let bar = pt(500.0 + 50.0, 500.0 - 12.0);
    let pointer = pointer(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state()
        .try_suspended_button(&pointer, bar, BTN_LEFT, serial, mods());
    assert!(pointer.is_grabbed(), "the title-bar drag installed a grab");

    f.state().resolve_pick(BTN_LEFT);

    assert!(
        f.state().camera_target().is_none(),
        "a resolve under an active grab must not center"
    );

    f.state().dismiss_suspended(sid);
}

/// A resolve after zoom rose back above the threshold drops the pick — the
/// deliberate zoom-out must not be stomped back to 1.0.
#[test]
fn resolve_drops_when_zoom_rose_above_threshold() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    f.state().set_zoom(0.3);
    clear_targets(&mut f);

    f.state()
        .arm_pick(PickTarget::Client(window), pt(700.0, 550.0), BTN_LEFT, None);
    // The user zooms back in while holding.
    f.state().set_zoom(0.8);
    f.state().resolve_pick(BTN_LEFT);

    assert!(
        f.state().camera_target().is_none(),
        "a resolve above the threshold must not center"
    );
}

/// Pointer focus is suppressed over a canvas window in pick mode, in both
/// the real-input cascade and the per-frame resync path.
#[test]
fn focus_suppressed_over_window_in_pick_mode() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let _window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    f.state().set_zoom(0.3);

    let canvas = pt(700.0, 550.0);
    let camera = f.state().camera();
    let zoom = f.state().zoom();
    let screen = canvas_to_screen(CanvasPos(canvas), camera, zoom).0;
    assert!(
        f.state().pointer_focus_under_pick(screen, canvas).is_none(),
        "a canvas window yields no pointer focus in pick mode"
    );

    // The pull agrees, so no camera/zoom frame hands the client its
    // enter back.
    f.state().warp_pointer(canvas);
    f.state().refresh_pointer_focus();
    assert!(
        f.state()
            .seat
            .get_pointer()
            .unwrap()
            .current_focus()
            .is_none(),
        "a pull over the window sends no enter to the client"
    );
}

/// Suppression is conditional, not blanket: a canvas widget/layer stays
/// interactive and still receives pointer focus in pick mode.
#[test]
fn focus_reaches_canvas_content_in_pick_mode() {
    let mut f = Fixture::with_config(config(
        r#"
            [zoom]
            interact_min = 0.5
            [[layer_rules]]
            namespace = "widget"
            position = [100, 100]
        "#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    // A canvas-positioned layer widget at (100,100), size 200×150.
    let layer = f
        .client(id)
        .create_layer(None, zwlr_layer_shell_v1::Layer::Background, "widget");
    let layer_surface = layer.surface.clone();
    layer.set_configure_props(super::client::LayerConfigureProps {
        size: Some((200, 150)),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(id);
    let layer = f.client(id).layer(&layer_surface);
    layer.set_size(200, 150);
    layer.attach_new_buffer();
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    f.state().set_zoom(0.3);
    assert!(f.state().pick_mode(), "below the threshold");

    // The rule position is Y-up/window-centered; read the resolved canvas
    // top-left and aim at the widget's center (size 200×150).
    let cl_pos = f.state().canvas_layers[0].position.unwrap();
    let canvas = pt(cl_pos.x() + 100.0, cl_pos.y() + 75.0);
    let camera = f.state().camera();
    let zoom = f.state().zoom();
    let screen = canvas_to_screen(CanvasPos(canvas), camera, zoom).0;
    assert!(
        f.state().pointer_focus_under_pick(screen, canvas).is_some(),
        "a canvas widget stays reachable — suppression is conditional"
    );
}

/// `interact_min = 0` disables the feature: even at an extreme zoom-out a
/// press behaves as above-threshold and focus is not suppressed.
#[test]
fn zero_disables_pick_mode() {
    let mut f = Fixture::with_config(config("[zoom]\ninteract_min = 0.0\n"));
    f.add_output(1, (1920, 1080));
    let _window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    f.state().set_zoom(0.001);

    assert!(!f.state().pick_mode(), "0.0 threshold is off at any zoom");

    let pointer = pointer(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    let consumed = f
        .state()
        .try_pick_button(&pointer, pt(700.0, 550.0), BTN_LEFT, serial, mods());
    assert!(
        !consumed,
        "the press is not consumed when the feature is off"
    );

    let canvas = pt(700.0, 550.0);
    let camera = f.state().camera();
    let zoom = f.state().zoom();
    let screen = canvas_to_screen(CanvasPos(canvas), camera, zoom).0;
    assert!(
        f.state().pointer_focus_under_pick(screen, canvas).is_some(),
        "focus is not suppressed when the feature is off"
    );
}

/// A press over a canvas window's SSD title-bar band is one uniform pick target
/// below the threshold: it is consumed and arms a client pick — not a close, a
/// move, or a fit — and the affordance shows the Pointer cursor there.
#[test]
fn chrome_below_threshold_is_one_pick_target() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    give_ssd(&mut f, &window);
    // At 0.3 the whole 25 px bar lies in the 8 screen px top band, which
    // resizes; at 0.45 the band is 17.8 px and the bar's lower part clears it.
    f.state().set_zoom(0.45);

    // A point in the SSD title-bar band, above the window rect (bar height 25).
    let bar = pt(550.0, 397.0);
    let pointer = pointer(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    let consumed = f
        .state()
        .try_pick_button(&pointer, bar, BTN_LEFT, serial, mods());

    assert!(consumed, "a chrome press picks below the threshold");
    let armed = f.state().pending_pick.as_ref().map(|p| p.target.clone());
    assert!(
        matches!(armed, Some(PickTarget::Client(_))),
        "the chrome press arms a client pick, not a close/move/fit"
    );
    assert!(window.alive(), "the close button did not close the window");
    assert!(
        !pointer.is_grabbed(),
        "the title bar did not start a move grab"
    );

    // Affordance parity: the same position shows the pick Pointer cursor.
    f.state().update_decoration_cursor(bar);
    assert!(f.state().cursor.decoration_cursor);
    assert!(
        matches!(
            f.state().cursor.cursor_status,
            CursorImageStatus::Named(CursorIcon::Pointer)
        ),
        "a pick target hover shows the Pointer cursor"
    );
}

/// Above the threshold the same chrome press is left to normal chrome handling:
/// `try_pick_button` does not consume it.
#[test]
fn chrome_above_threshold_is_not_a_pick() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    give_ssd(&mut f, &window);
    f.state().set_zoom(0.8);

    let bar = pt(550.0, 388.0);
    let pointer = pointer(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    let consumed = f
        .state()
        .try_pick_button(&pointer, bar, BTN_LEFT, serial, mods());

    assert!(!consumed, "above the threshold chrome behaves normally");
}

/// A pick armed but never held (a release lost while locked / after an output
/// drop) must not promote: `maybe_promote_pick` bails and cancels the pick, so
/// the next drag can't glue the window to the cursor with no button down.
#[test]
fn stale_pick_does_not_promote() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    f.state().set_zoom(0.3);

    let press = pt(700.0, 550.0);
    f.state()
        .arm_pick(PickTarget::Client(window), press, BTN_LEFT, None);
    // BTN_LEFT is deliberately NOT in held_buttons — the lost-release case.

    let promoted = f.state().maybe_promote_pick(press + pt(100.0, 0.0));

    assert!(!promoted, "a pick with no held button must not promote");
    assert!(
        f.state().pending_pick.is_none(),
        "the stale pick is cancelled"
    );
    assert!(
        !f.state().seat.get_pointer().unwrap().is_grabbed(),
        "no move grab was installed"
    );
}

/// A consumed left press records its button in the swallowed set, the
/// precondition for suppressing the matching release forward.
#[test]
fn left_press_records_swallowed_button() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let _window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    f.state().set_zoom(0.3);

    let pointer = pointer(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state()
        .try_pick_button(&pointer, pt(700.0, 550.0), BTN_LEFT, serial, mods());

    assert!(
        f.state().swallowed_buttons.contains(&BTN_LEFT),
        "the swallowed press is recorded so its release is swallowed too"
    );
}

/// A right click on a pick target reaches no client and closes nothing (right
/// is a two-finger tap on a trackpad), and leaves the next left click its pick.
#[test]
fn a_right_click_in_pick_mode_reaches_no_client_and_closes_nothing() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);
    clear_targets(&mut f);

    click(&mut f, &FakeDevice::mouse(), pt(700.0, 550.0), BTN_RIGHT);

    f.roundtrip(id);
    assert_eq!(
        f.client(id).state.pointer_buttons,
        Vec::new(),
        "the client sees no right button"
    );
    assert!(
        !close_requested(&mut f, id, &surface),
        "a right click closes nothing"
    );
    assert_eq!(f.state().zoom_target(), None, "a right click picks nothing");
    click(&mut f, &FakeDevice::mouse(), pt(700.0, 550.0), BTN_LEFT);
    assert_eq!(
        f.state().zoom_target(),
        Some(1.0),
        "the next left click still picks"
    );
}

/// A middle click on a window in pick mode asks it to close the way its close
/// button does, so under `suspend_on_close` the window leaves a stand-in.
#[test]
fn a_middle_click_in_pick_mode_closes_the_window_as_its_close_button_does() {
    let tmp = super::real::TempDir::new();
    std::fs::write(
        tmp.path().join("myapp.desktop"),
        "[Desktop Entry]\nType=Application\nName=myapp\nExec=myapp\n",
    )
    .unwrap();
    let mut f = Fixture::with_config(config(
        "[zoom]\ninteract_min = 0.5\n[session]\nsuspend_on_close = true",
    ));
    f.add_output(1, (1920, 1080));
    f.state().desktop_entry_cache = Some(driftwm::desktop_entry::DesktopEntryCache::new(vec![
        tmp.path().to_path_buf(),
    ]));
    let (id, surface, _window) = map_client_side_at(&mut f, "myapp", (500, 400));
    f.state().set_zoom(0.3);

    click(&mut f, &FakeDevice::mouse(), pt(700.0, 550.0), BTN_MIDDLE);

    assert!(
        close_requested(&mut f, id, &surface),
        "the window is asked to close"
    );
    f.client(id).window(&surface).destroy();
    f.roundtrip(id);
    f.dispatch();
    let sid = f
        .state()
        .stage
        .windows()
        .find_map(|w| w.suspended().map(|s| s.id))
        .expect("the close was not marked real, so suspend_on_close converted it");
    f.state().dismiss_suspended(sid);
}

#[test]
fn a_middle_click_in_pick_mode_dismisses_a_stand_in() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let sid = f
        .state()
        .insert_suspended_for_test(1, (500, 500), Size::from((400, 300)), "s", "S");
    f.state().set_zoom(0.3);

    click(&mut f, &FakeDevice::mouse(), pt(700.0, 650.0), BTN_MIDDLE);

    let dismissed = f.state().find_suspended(sid).is_none();
    f.state().dismiss_suspended(sid);
    assert!(dismissed, "the stand-in is dismissed");
}

/// A middle press dragged past the click slop is no click: it closes nothing,
/// and unlike a left drag it moves nothing either.
#[test]
fn a_middle_drag_in_pick_mode_closes_and_moves_nothing() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);
    let before = f.state().stage.position_of_i32(&window).unwrap();

    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, pt(700.0, 550.0));
    press(&mut f, &mouse, BTN_MIDDLE);
    // 300 canvas px at zoom 0.3 is 90 screen px, far past the 5 px slop.
    pointer_to(&mut f, &mouse, pt(1000.0, 550.0));
    pointer_to(&mut f, &mouse, pt(1100.0, 550.0));
    release(&mut f, &mouse, BTN_MIDDLE);

    assert!(
        !close_requested(&mut f, id, &surface),
        "a drag closes nothing"
    );
    assert_eq!(
        f.state().stage.position_of_i32(&window).unwrap(),
        before,
        "a middle drag moves nothing"
    );
}

/// A held-modifier binding on middle still wins over the close.
#[test]
fn a_modifier_middle_binding_runs_instead_of_the_close() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);

    key_press(&mut f, KEY_LEFTALT);
    click(&mut f, &FakeDevice::mouse(), pt(700.0, 550.0), BTN_MIDDLE);
    key_release(&mut f, KEY_LEFTALT);

    assert!(
        f.state().stage.is_fit(&window),
        "the default alt+middle fit ran"
    );
    assert!(
        !close_requested(&mut f, id, &surface),
        "the binding's press closes nothing"
    );
}

/// As `config_pick`, with a bare middle drag panning the view.
fn config_pick_middle_pans() -> Config {
    config(
        r#"
        [zoom]
        interact_min = 0.5
        [mouse.anywhere]
        "middle" = "pan-viewport"
    "#,
    )
}

/// A bare middle binding that drags the view still passes through: the drag
/// pans and closes nothing.
#[test]
fn a_bare_middle_pan_drag_in_pick_mode_pans_and_closes_nothing() {
    let mut f = Fixture::with_config(config_pick_middle_pans());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);
    clear_targets(&mut f);

    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, pt(700.0, 550.0));
    let camera = f.state().camera();
    press(&mut f, &mouse, BTN_MIDDLE);
    pointer_to(&mut f, &mouse, pt(1000.0, 550.0));
    pointer_to(&mut f, &mouse, pt(1100.0, 550.0));
    release(&mut f, &mouse, BTN_MIDDLE);

    assert_ne!(f.state().camera(), camera, "the middle drag panned");
    assert!(
        !close_requested(&mut f, id, &surface),
        "a pan closes nothing"
    );
}

/// Under the same binding a middle click that never drags is a plain click,
/// so it closes the target.
#[test]
fn a_bare_middle_pan_click_in_pick_mode_closes_the_window() {
    let mut f = Fixture::with_config(config_pick_middle_pans());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);

    click(&mut f, &FakeDevice::mouse(), pt(700.0, 550.0), BTN_MIDDLE);

    assert!(
        close_requested(&mut f, id, &surface),
        "a click that did not drag closes the window"
    );
}

/// Pick mode's own clicks are hardcoded: a bare middle action binding does not
/// run over a pick target, and the click closes it.
#[test]
fn a_bare_middle_action_binding_in_pick_mode_yields_to_the_close() {
    let mut f = Fixture::with_config(config(
        r#"
        [zoom]
        interact_min = 0.5
        [mouse.on-window]
        "middle" = "maximize-window"
    "#,
    ));
    f.add_output(1, (1920, 1080));
    let (id, surface, window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);

    click(&mut f, &FakeDevice::mouse(), pt(700.0, 550.0), BTN_MIDDLE);

    assert!(
        close_requested(&mut f, id, &surface),
        "the click closes the window"
    );
    assert!(!f.state().stage.is_fit(&window), "the binding did not run");
}

#[test]
fn a_middle_click_above_the_threshold_closes_nothing() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.8);

    click(&mut f, &FakeDevice::mouse(), pt(700.0, 550.0), BTN_MIDDLE);

    assert!(
        !close_requested(&mut f, id, &surface),
        "above the threshold a middle click is the client's"
    );
}

/// A middle click while a left press is still held closes the window, and the
/// left release afterwards centres nothing: the middle press was the newer
/// interaction.
#[test]
fn a_middle_click_during_a_held_left_press_closes_and_the_left_release_does_nothing() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);

    let mouse = FakeDevice::mouse();
    pointer_to(&mut f, &mouse, pt(700.0, 550.0));
    press(&mut f, &mouse, BTN_LEFT);
    press(&mut f, &mouse, BTN_MIDDLE);
    release(&mut f, &mouse, BTN_MIDDLE);
    assert!(
        close_requested(&mut f, id, &surface),
        "the middle click closes the window"
    );
    clear_targets(&mut f);
    release(&mut f, &mouse, BTN_LEFT);

    assert_eq!(
        f.state().zoom_target(),
        None,
        "the left release picks nothing"
    );
    assert_eq!(
        f.state().camera_target(),
        None,
        "the left release pans nowhere"
    );
}

#[test]
fn a_middle_click_in_pick_mode_never_reaches_the_client() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, _surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);

    click(&mut f, &FakeDevice::mouse(), pt(700.0, 550.0), BTN_MIDDLE);

    f.roundtrip(id);
    assert!(
        !f.client(id)
            .state
            .pointer_buttons
            .iter()
            .any(|&(button, _)| button == BTN_MIDDLE),
        "neither the press nor the release is forwarded"
    );
}

/// A three-finger tap at canvas `at`: the middle click a touchpad emits for it,
/// which waits in its buffer for a swipe that may follow.
fn three_finger_tap(f: &mut Fixture, at: Point<f64, smithay::utils::Logical>) {
    let touchpad = FakeDevice::touchpad();
    pointer_to(f, &touchpad, at);
    press(f, &touchpad, BTN_MIDDLE);
    release(f, &touchpad, BTN_MIDDLE);
}

fn middle_buttons(f: &mut Fixture, id: ClientId) -> Vec<(u32, u32)> {
    f.roundtrip(id);
    f.client(id)
        .state
        .pointer_buttons
        .iter()
        .copied()
        .filter(|&(button, _)| button == BTN_MIDDLE)
        .collect()
}

/// A touchpad's middle click, the only one a trackpad has, closes a pick target
/// once its buffer gives up waiting for a swipe, and never reaches the client.
#[test]
fn a_three_finger_tap_in_pick_mode_closes_the_window() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);

    three_finger_tap(&mut f, pt(700.0, 550.0));
    assert!(
        !close_requested(&mut f, id, &surface),
        "the tap waits for a swipe"
    );
    // What the buffer's timer runs once no swipe came.
    f.state().flush_pending_middle_click();

    assert!(
        close_requested(&mut f, id, &surface),
        "the tap closes the window"
    );
    assert_eq!(middle_buttons(&mut f, id), Vec::new());
}

#[test]
fn a_three_finger_tap_in_pick_mode_dismisses_a_stand_in() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let sid = f
        .state()
        .insert_suspended_for_test(1, (500, 500), Size::from((400, 300)), "s", "S");
    f.state().set_zoom(0.3);

    three_finger_tap(&mut f, pt(700.0, 650.0));
    f.state().flush_pending_middle_click();

    let dismissed = f.state().find_suspended(sid).is_none();
    f.state().dismiss_suspended(sid);
    assert!(dismissed, "the stand-in is dismissed");
}

/// A three-finger swipe right after the tap is the default double-tap move:
/// it takes the tap, so nothing closes.
#[test]
fn a_three_finger_tap_then_swipe_in_pick_mode_moves_and_closes_nothing() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);
    let before = f.state().stage.position_of_i32(&window).unwrap();

    three_finger_tap(&mut f, pt(700.0, 550.0));
    trackpad_swipe(&mut f, 3, pt(60.0, 0.0), 4);
    f.state().flush_pending_middle_click();

    assert_ne!(
        f.state().stage.position_of_i32(&window).unwrap(),
        before,
        "the swipe moved the window"
    );
    assert!(
        !close_requested(&mut f, id, &surface),
        "the swipe took the tap"
    );
}

#[test]
fn a_three_finger_tap_above_the_threshold_reaches_the_client() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.8);

    three_finger_tap(&mut f, pt(700.0, 550.0));
    f.state().flush_pending_middle_click();

    assert_eq!(
        middle_buttons(&mut f, id),
        vec![(BTN_MIDDLE, 1), (BTN_MIDDLE, 0)],
        "the client gets its paste click"
    );
    assert!(!close_requested(&mut f, id, &surface));
}

#[test]
fn a_three_finger_tap_on_empty_canvas_in_pick_mode_closes_nothing() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);
    clear_targets(&mut f);
    let view = (f.state().camera(), f.state().zoom());

    three_finger_tap(&mut f, pt(1500.0, 550.0));
    f.state().flush_pending_middle_click();

    assert!(!close_requested(&mut f, id, &surface));
    assert_eq!(middle_buttons(&mut f, id), Vec::new());
    assert_eq!((f.state().camera(), f.state().zoom()), view);
}

/// The buffer can give up while the finger is still down (a tap held into a
/// drag): the press arms the close, and the lift fires it.
#[test]
fn a_touchpad_middle_press_held_past_its_buffer_closes_on_the_lift() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);

    let touchpad = FakeDevice::touchpad();
    pointer_to(&mut f, &touchpad, pt(700.0, 550.0));
    press(&mut f, &touchpad, BTN_MIDDLE);
    f.state().flush_pending_middle_click();
    assert!(
        !close_requested(&mut f, id, &surface),
        "nothing closes while the finger is down"
    );
    release(&mut f, &touchpad, BTN_MIDDLE);

    assert!(
        close_requested(&mut f, id, &surface),
        "the lift closes the window"
    );
    assert_eq!(middle_buttons(&mut f, id), Vec::new());
}

#[test]
fn a_touchpad_middle_press_held_past_its_buffer_and_dragged_closes_nothing() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);
    let before = f.state().stage.position_of_i32(&window).unwrap();

    let touchpad = FakeDevice::touchpad();
    pointer_to(&mut f, &touchpad, pt(700.0, 550.0));
    press(&mut f, &touchpad, BTN_MIDDLE);
    f.state().flush_pending_middle_click();
    pointer_to(&mut f, &touchpad, pt(1000.0, 550.0));
    pointer_to(&mut f, &touchpad, pt(1100.0, 550.0));
    release(&mut f, &touchpad, BTN_MIDDLE);

    assert!(
        !close_requested(&mut f, id, &surface),
        "a drag closes nothing"
    );
    assert_eq!(
        f.state().stage.position_of_i32(&window).unwrap(),
        before,
        "a middle drag moves nothing"
    );
}

/// A tap made above the threshold was a paste, not a close, even if the zoom
/// drops into pick mode before its buffer gives up.
#[test]
fn a_three_finger_tap_made_above_the_threshold_never_closes() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.6);

    three_finger_tap(&mut f, pt(700.0, 550.0));
    f.state().set_zoom(0.3);
    pointer_to(&mut f, &FakeDevice::touchpad(), pt(700.0, 550.0));
    f.state().flush_pending_middle_click();

    assert!(!close_requested(&mut f, id, &surface));
}

/// A tap made in pick mode was a close, never a paste: when the zoom leaves
/// pick mode before its buffer gives up, it is dropped.
#[test]
fn a_three_finger_tap_in_pick_mode_is_dropped_when_the_zoom_leaves_pick_mode() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);

    three_finger_tap(&mut f, pt(700.0, 550.0));
    f.state().set_zoom(0.8);
    pointer_to(&mut f, &FakeDevice::touchpad(), pt(700.0, 550.0));
    f.state().flush_pending_middle_click();

    assert!(!close_requested(&mut f, id, &surface));
    assert_eq!(middle_buttons(&mut f, id), Vec::new(), "nothing is pasted");
}

#[test]
fn a_three_finger_tap_closes_nothing_once_the_pointer_moves_to_another_window() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (a_id, a_surface, _a) = map_client_side_at(&mut f, "a", (500, 400));
    let (b_id, b_surface, _b) = map_client_side_at(&mut f, "b", (1500, 400));
    f.state().set_zoom(0.3);

    three_finger_tap(&mut f, pt(700.0, 550.0));
    pointer_to(&mut f, &FakeDevice::touchpad(), pt(1700.0, 550.0));
    f.state().flush_pending_middle_click();

    assert!(!close_requested(&mut f, a_id, &a_surface));
    assert!(!close_requested(&mut f, b_id, &b_surface));
}

#[test]
fn a_three_finger_tap_closes_nothing_once_a_pan_brings_another_window_under_the_pointer() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (a_id, a_surface, _a) = map_client_side_at(&mut f, "a", (500, 400));
    let (b_id, b_surface, _b) = map_client_side_at(&mut f, "b", (1500, 400));
    f.state().set_zoom(0.3);

    three_finger_tap(&mut f, pt(700.0, 550.0));
    // The pointer keeps its screen pixel while the canvas slides under it.
    let applied = f.state().drift_pan(pt(1000.0, 0.0), 0);
    let pos = pointer(&mut f).current_location();
    f.state().warp_pointer(pos + applied);
    let pos = pointer(&mut f).current_location();
    assert!(
        (1500.0..1900.0).contains(&pos.x),
        "setup: b is under the pointer, at {pos:?}"
    );
    f.state().flush_pending_middle_click();

    assert!(!close_requested(&mut f, a_id, &a_surface));
    assert!(!close_requested(&mut f, b_id, &b_surface));
}

/// A swipe right after a pick-mode tap means the tap was the swipe's hesitant
/// start: with no double-tap move bound, the swipe runs and nothing closes.
#[test]
fn a_swipe_after_a_three_finger_tap_in_pick_mode_closes_nothing() {
    let mut f = Fixture::with_config(config(
        r#"
        [zoom]
        interact_min = 0.5
        [gestures.on-window]
        "3-finger-doubletap-swipe" = "none"
    "#,
    ));
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);
    clear_targets(&mut f);
    let camera = f.state().camera();

    three_finger_tap(&mut f, pt(700.0, 550.0));
    trackpad_swipe(&mut f, 3, pt(60.0, 0.0), 4);
    f.state().flush_pending_middle_click();

    assert_ne!(f.state().camera(), camera, "the swipe's own pan ran");
    assert!(!close_requested(&mut f, id, &surface));
}

#[test]
fn a_three_finger_tap_closes_its_window_when_the_pointer_stays_on_it() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);

    three_finger_tap(&mut f, pt(700.0, 550.0));
    pointer_to(&mut f, &FakeDevice::touchpad(), pt(800.0, 600.0));
    f.state().flush_pending_middle_click();

    assert!(close_requested(&mut f, id, &surface));
}

#[test]
fn a_three_finger_tap_dismisses_nothing_once_the_pointer_moves_to_another_stand_in() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let first =
        f.state()
            .insert_suspended_for_test(1, (500, 500), Size::from((400, 300)), "s", "S");
    let second =
        f.state()
            .insert_suspended_for_test(2, (1500, 500), Size::from((400, 300)), "t", "T");
    f.state().set_zoom(0.3);

    three_finger_tap(&mut f, pt(700.0, 650.0));
    pointer_to(&mut f, &FakeDevice::touchpad(), pt(1700.0, 650.0));
    f.state().flush_pending_middle_click();

    let kept = [first, second].map(|sid| f.state().find_suspended(sid).is_some());
    f.state().dismiss_suspended(first);
    f.state().dismiss_suspended(second);
    assert_eq!(kept, [true, true], "neither stand-in is dismissed");
}

/// A dropped tap whose finger is still down: the lift that follows must not
/// reach the client either, which never saw the press.
#[test]
fn a_dropped_three_finger_tap_held_past_its_buffer_sends_no_lone_release() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);

    let touchpad = FakeDevice::touchpad();
    pointer_to(&mut f, &touchpad, pt(700.0, 550.0));
    press(&mut f, &touchpad, BTN_MIDDLE);
    f.state().set_zoom(0.8);
    pointer_to(&mut f, &touchpad, pt(700.0, 550.0));
    f.state().flush_pending_middle_click();
    release(&mut f, &touchpad, BTN_MIDDLE);

    assert!(!close_requested(&mut f, id, &surface));
    assert_eq!(middle_buttons(&mut f, id), Vec::new());
}

/// A pin takes a press before the pick does, so a tap on one in pick mode is
/// the plain paste it is at any zoom.
#[test]
fn a_three_finger_tap_on_a_pinned_window_in_pick_mode_reaches_it() {
    let mut f = Fixture::with_config(config(
        r#"
        [zoom]
        interact_min = 0.5
        [[window_rules]]
        app_id = "pin"
        pinned_to_screen = true
    "#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let window = window_by_app_id(&mut f, "pin").unwrap();
    f.state().set_zoom(0.3);
    let site = f.state().stage.pin_of(&window).expect("pinned").screen_pos;

    let touchpad = FakeDevice::touchpad();
    pointer_to_screen(
        &mut f,
        &touchpad,
        pt(f64::from(site.x) + 200.0, f64::from(site.y) + 150.0),
    );
    press(&mut f, &touchpad, BTN_MIDDLE);
    release(&mut f, &touchpad, BTN_MIDDLE);
    f.state().flush_pending_middle_click();

    assert_eq!(
        middle_buttons(&mut f, id),
        vec![(BTN_MIDDLE, 1), (BTN_MIDDLE, 0)]
    );
}

/// The scroll fallback gate discriminates by `pick_target_under`: in pick
/// mode a bare scroll over a canvas window would retry the OnCanvas binding
/// (which pans) instead of dying, while a widget/canvas-layer is not a pick
/// target so its scroll path is untouched.
#[test]
fn scroll_fallback_gate_hits_windows_not_widgets() {
    let mut f = Fixture::with_config(config(
        r#"
            [zoom]
            interact_min = 0.5
            [[layer_rules]]
            namespace = "widget"
            position = [100, 100]
        "#,
    ));
    f.add_output(1, (1920, 1080));
    let _window = map_client_at(&mut f, "w", (400, 300), (2000, 400));

    // A canvas-positioned layer widget away from the window.
    let id = f.add_client();
    let layer = f
        .client(id)
        .create_layer(None, zwlr_layer_shell_v1::Layer::Background, "widget");
    let layer_surface = layer.surface.clone();
    layer.set_configure_props(super::client::LayerConfigureProps {
        size: Some((200, 150)),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(id);
    let layer = f.client(id).layer(&layer_surface);
    layer.set_size(200, 150);
    layer.attach_new_buffer();
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    f.state().set_zoom(0.3);

    // The gate fires over the window, not over the widget.
    assert!(
        f.state().pick_target_under(pt(2200.0, 550.0)).is_some(),
        "a canvas window is a scroll-fallback target"
    );
    let cl_pos = f.state().canvas_layers[0].position.unwrap();
    assert!(
        f.state()
            .pick_target_under(pt(cl_pos.x() + 100.0, cl_pos.y() + 75.0))
            .is_none(),
        "a canvas widget is not a scroll-fallback target"
    );

    // The fallback target the gate reaches for is real: bare scroll finds no
    // OnWindow binding (it would die), but OnCanvas pans.
    let bare = ModifiersState::default();
    assert!(
        f.state()
            .config
            .mouse_scroll_lookup_ctx(&bare, AxisSource::Finger, BindingContext::OnWindow)
            .is_none(),
        "a bare scroll over a window has no OnWindow binding — it would die"
    );
    assert!(
        matches!(
            f.state().config.mouse_scroll_lookup_ctx(
                &bare,
                AxisSource::Finger,
                BindingContext::OnCanvas
            ),
            Some(MouseAction::PanViewport)
        ),
        "the OnCanvas fallback pans"
    );
}

/// A widget window is no pick target, a movable one included: it stays
/// interactive below the threshold, like a canvas layer.
#[test]
fn widget_windows_are_not_pick_targets() {
    let mut f = Fixture::with_config(config_pick_widgets());
    f.add_output(1, (1920, 1080));
    map_client_with_id_at(&mut f, "movable", (500, 400));
    map_client_with_id_at(&mut f, "nailed", (1500, 400));
    f.state().set_zoom(0.3);

    assert!(
        f.state().pick_target_under(pt(700.0, 550.0)).is_none(),
        "a movable widget is not a pick target"
    );
    assert!(
        f.state().pick_target_under(pt(1700.0, 550.0)).is_none(),
        "an immovable widget is not a pick target"
    );
}

/// A click on a movable widget below the threshold reaches the widget and
/// leaves the camera alone — no pick swallows it and flies to the widget.
#[test]
fn a_click_on_a_movable_widget_below_threshold_reaches_it() {
    let mut f = Fixture::with_config(config_pick_widgets());
    f.add_output(1, (1920, 1080));
    let (id, _widget) = map_client_with_id_at(&mut f, "movable", (500, 400));
    f.state().set_zoom(0.3);
    clear_targets(&mut f);
    let view = (f.state().camera(), f.state().zoom());

    click(&mut f, &FakeDevice::mouse(), pt(700.0, 550.0), BTN_LEFT);
    settle(&mut f);

    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.pointer_buttons,
        vec![(BTN_LEFT, 1), (BTN_LEFT, 0)],
        "the widget received the click"
    );
    assert_eq!(
        (f.state().camera(), f.state().zoom()),
        view,
        "the camera did not move"
    );
}

#[test]
fn a_scroll_over_a_movable_widget_below_threshold_reaches_it() {
    let mut f = Fixture::with_config(config_pick_widgets());
    f.add_output(1, (1920, 1080));
    let (id, _widget) = map_client_with_id_at(&mut f, "movable", (500, 400));
    f.state().set_zoom(0.3);
    clear_targets(&mut f);
    pointer_to(&mut f, &FakeDevice::touchpad(), pt(700.0, 550.0));
    f.double_roundtrip(id);
    let camera = f.state().camera();
    let before = f.client(id).state.pointer_axes.len();

    trackpad_scroll(&mut f, &FakeDevice::touchpad());
    f.double_roundtrip(id);

    assert_eq!(
        f.client(id).state.pointer_axes[before..],
        [15.0],
        "the widget received the scroll"
    );
    assert_eq!(f.state().camera(), camera, "the canvas did not pan");
}

/// The held-modifier move binding still reaches a movable widget below the
/// threshold: keeping widgets out of the pick does not take their drag away.
#[test]
fn alt_drag_moves_a_movable_widget_below_threshold() {
    let mut f = Fixture::with_config(config_pick_widgets());
    f.add_output(1, (1920, 1080));
    let (_id, widget) = map_client_with_id_at(&mut f, "movable", (500, 400));
    f.state().set_zoom(0.3);
    clear_targets(&mut f);
    let before = f.state().stage.position_of_i32(&widget).unwrap();

    key_press(&mut f, KEY_LEFTALT);
    pointer_to(&mut f, &FakeDevice::mouse(), pt(700.0, 550.0));
    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    pointer_to(&mut f, &FakeDevice::mouse(), pt(1000.0, 550.0));
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    key_release(&mut f, KEY_LEFTALT);

    assert_ne!(
        f.state().stage.position_of_i32(&widget).unwrap(),
        before,
        "alt+left moved the widget"
    );
}

fn mods() -> ModifiersState {
    ModifiersState::default()
}

/// The cursor the pointer shows once moved onto canvas `at`.
fn cursor_at(f: &mut Fixture, at: Point<f64, smithay::utils::Logical>) -> CursorImageStatus {
    pointer_to(f, &FakeDevice::mouse(), at);
    f.state().cursor.cursor_status.clone()
}

fn named(icon: CursorIcon) -> CursorImageStatus {
    CursorImageStatus::Named(icon)
}

/// Below the threshold content takes no input, so the band lies just inside
/// the frame, and nothing outside the frame is the window's. A click on the
/// band still picks.
#[test]
fn in_pick_mode_the_band_lies_inside_the_frame_and_a_click_there_picks() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let window = map_client_at(&mut f, "w", (400, 300), (500, 400));
    f.state().set_zoom(0.3);
    clear_targets(&mut f);

    assert_eq!(
        cursor_at(&mut f, pt(895.0, 550.0)),
        named(CursorIcon::EResize),
        "just inside the right edge"
    );
    assert_eq!(
        cursor_at(&mut f, pt(700.0, 550.0)),
        named(CursorIcon::Pointer),
        "the middle picks"
    );
    assert_eq!(
        cursor_at(&mut f, pt(905.0, 550.0)),
        CursorImageStatus::default_named(),
        "just outside is the canvas"
    );

    click(&mut f, &FakeDevice::mouse(), pt(895.0, 550.0), BTN_LEFT);
    assert_eq!(resizing_edge(&window), None, "a click resizes nothing");
    assert_eq!(f.state().zoom_target(), Some(1.0), "the click picks");
}

/// Dragged past the slop, a press on the band resizes that edge from where
/// it was pressed: the edge follows the whole drag and the far edge stays.
#[test]
fn in_pick_mode_a_drag_on_the_band_resizes_its_edge_from_the_press_point() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);

    pointer_to(&mut f, &FakeDevice::mouse(), pt(895.0, 550.0));
    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    pointer_to(&mut f, &FakeDevice::mouse(), pt(995.0, 550.0));
    assert_eq!(resizing_edge(&window), Some(ResizeEdge::Right));
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);

    assert!(!pointer(&mut f).is_grabbed(), "the release ends the resize");
    assert_eq!(super::last_configured(&mut f, id, &surface), (500, 300));
    assert_eq!(
        f.state().stage.position_of_i32(&window),
        Some(Point::from((500, 400))),
        "the left edge stays"
    );
}

/// Nothing outside a thumbnail's frame is its own: a press there pans, and
/// so does one in the snap gap between two thumbnails.
#[test]
fn in_pick_mode_a_drag_outside_the_frame_or_in_a_gap_pans() {
    for packed in [false, true] {
        let mut f = Fixture::with_config(config_pick());
        f.add_output(1, (1920, 1080));
        let window = map_client_at(&mut f, "w", (400, 300), (500, 400));
        if packed {
            map_client_at(&mut f, "beside", (400, 300), (912, 400));
        }
        f.state().set_zoom(0.3);
        clear_targets(&mut f);
        let camera = f.state().camera();

        pointer_to(&mut f, &FakeDevice::mouse(), pt(906.0, 550.0));
        press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
        pointer_relative_motion(&mut f, &FakeDevice::mouse(), pt(60.0, 0.0));
        release(&mut f, &FakeDevice::mouse(), BTN_LEFT);

        assert_ne!(
            f.state().camera(),
            camera,
            "the drag panned (packed: {packed})"
        );
        assert_eq!(
            f.state().stage.position_of_i32(&window),
            Some(Point::from((500, 400))),
            "nothing moved (packed: {packed})"
        );
    }
}

/// A thumbnail 30 px tall on screen: a fifth of it, 6 px, is band at the top
/// and at the bottom, and the 18 px between pick and drag.
#[test]
fn in_pick_mode_a_small_thumbnails_band_is_capped_at_a_fifth_of_it() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let window = map_client_at(&mut f, "w", (400, 100), (500, 400));
    f.state().with_output_state(|os| {
        os.camera = Point::from((0.0, 0.0));
        os.camera_target = None;
        os.zoom = 0.3;
        os.zoom_target = None;
    });
    // On screen the thumbnail spans x 150..270 and y 120..150.
    let mouse = FakeDevice::mouse();
    let cursor_at_screen_y = |f: &mut Fixture, y: f64| {
        pointer_to_screen(f, &FakeDevice::mouse(), pt(210.0, y));
        f.state().cursor.cursor_status.clone()
    };

    for y in [121.0, 125.5] {
        assert_eq!(
            cursor_at_screen_y(&mut f, y),
            named(CursorIcon::NResize),
            "y {y}"
        );
    }
    for y in [126.5, 135.0, 143.5] {
        assert_eq!(
            cursor_at_screen_y(&mut f, y),
            named(CursorIcon::Pointer),
            "y {y}"
        );
    }
    for y in [144.5, 149.0] {
        assert_eq!(
            cursor_at_screen_y(&mut f, y),
            named(CursorIcon::SResize),
            "y {y}"
        );
    }

    let before = f.state().stage.position_of_i32(&window).unwrap();
    pointer_to_screen(&mut f, &mouse, pt(210.0, 135.0));
    press(&mut f, &mouse, BTN_LEFT);
    // The first motion past the slop starts the move, the second drags it.
    pointer_to_screen(&mut f, &mouse, pt(260.0, 135.0));
    pointer_to_screen(&mut f, &mouse, pt(310.0, 135.0));
    release(&mut f, &mouse, BTN_LEFT);
    assert_ne!(
        f.state().stage.position_of_i32(&window).unwrap(),
        before,
        "a drag between the bands moves it"
    );
}

/// What the pointer shows 5 px inside the edge, with the rule against `[mouse]`.
#[test]
fn in_pick_mode_a_rule_decides_whether_a_window_has_the_band() {
    for (rule, shown) in [(true, CursorIcon::EResize), (false, CursorIcon::Pointer)] {
        let mut f = Fixture::with_config(config(&format!(
            "[zoom]\ninteract_min = 0.5\n[mouse]\nresize_on_border = {}\n\
             [[window_rules]]\napp_id = \"w\"\nresize_on_border = {rule}\n",
            !rule
        )));
        f.add_output(1, (1920, 1080));
        map_client_at(&mut f, "w", (400, 300), (500, 400));
        f.state().set_zoom(0.3);
        clear_targets(&mut f);

        assert_eq!(
            cursor_at(&mut f, pt(895.0, 550.0)),
            named(shown),
            "resize_on_border = {rule}"
        );
    }
}

#[test]
fn in_pick_mode_without_resize_on_border_the_edge_picks() {
    let mut f = Fixture::with_config(config(
        r#"
        [zoom]
        interact_min = 0.5
        [mouse]
        resize_on_border = false
    "#,
    ));
    f.add_output(1, (1920, 1080));
    map_client_at(&mut f, "w", (400, 300), (500, 400));
    f.state().set_zoom(0.3);
    clear_targets(&mut f);

    assert_eq!(
        cursor_at(&mut f, pt(895.0, 550.0)),
        named(CursorIcon::Pointer)
    );
    click(&mut f, &FakeDevice::mouse(), pt(895.0, 550.0), BTN_LEFT);
    assert_eq!(f.state().zoom_target(), Some(1.0), "the click picks");
}

#[test]
fn in_pick_mode_a_middle_click_on_the_band_closes_and_a_scroll_there_pans() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let (id, surface, _window) = map_client_side_at(&mut f, "w", (500, 400));
    f.state().set_zoom(0.3);
    clear_targets(&mut f);

    pointer_to(&mut f, &FakeDevice::touchpad(), pt(895.0, 550.0));
    let camera = f.state().camera();
    trackpad_scroll(&mut f, &FakeDevice::touchpad());
    assert_ne!(f.state().camera(), camera, "the scroll panned");

    click(&mut f, &FakeDevice::mouse(), pt(895.0, 550.0), BTN_MIDDLE);
    assert!(close_requested(&mut f, id, &surface));
}

#[test]
fn in_pick_mode_a_stand_in_has_its_band_inside_its_frame() {
    let mut f = Fixture::with_config(config_pick());
    f.add_output(1, (1920, 1080));
    let sid = f
        .state()
        .insert_suspended_for_test(1, (500, 500), Size::from((400, 300)), "s", "S");
    f.state().set_zoom(0.3);
    clear_targets(&mut f);

    let cursor = cursor_at(&mut f, pt(895.0, 650.0));
    click(&mut f, &FakeDevice::mouse(), pt(895.0, 650.0), BTN_LEFT);
    let picked = f.state().camera_target().is_some();
    let width_after_click = f.state().find_suspended(sid).unwrap().size.get().w;
    f.state().set_zoom(0.3);
    clear_targets(&mut f);

    pointer_to(&mut f, &FakeDevice::mouse(), pt(895.0, 650.0));
    press(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    pointer_to(&mut f, &FakeDevice::mouse(), pt(995.0, 650.0));
    release(&mut f, &FakeDevice::mouse(), BTN_LEFT);
    let stand_in = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    let width = stand_in.geometry().size.w;
    let position = f.state().stage.position_of_i32(&stand_in);

    f.state().dismiss_suspended(sid);
    assert_eq!(cursor, named(CursorIcon::EResize));
    assert!(picked, "a click on the band picks");
    assert_eq!(width_after_click, 400, "a click resizes nothing");
    assert_eq!(width, 500, "the drag from the band widened it by the drag");
    assert_eq!(
        position,
        Some(Point::from((500, 500))),
        "the left edge stays"
    );
}
