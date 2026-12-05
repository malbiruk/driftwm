use insta::assert_snapshot;
use wayland_protocols_misc::server_decoration::client::org_kde_kwin_server_decoration::Mode as KdeMode;

use driftwm::config::Config;
use smithay::reexports::wayland_server::Resource as _;
use smithay::utils::Point;

use crate::state::StageWindow;

use super::{
    Fixture, adopt_last_configure, config, keyboard_focus, map_window, motion, server_surface,
    settle, to_canvas, window_by_app_id,
};

/// One output, a plain toplevel. Captures the initial configure, then the
/// post-map configure once a buffer is attached (window becomes Activated).
#[test]
fn simple() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);

    let window = f.client(id).window(&surface);
    assert_snapshot!(
        window.format_recent_configures(),
        @"size: 0 × 0, bounds: 0 × 0, states: [TiledLeft, TiledRight, TiledTop, TiledBottom]"
    );

    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    let window = f.client(id).window(&surface);
    assert_snapshot!(
        window.format_recent_configures(),
        @"size: 0 × 0, bounds: 0 × 0, states: [TiledLeft, TiledRight, TiledTop, TiledBottom, Activated]"
    );
}

/// No outputs: opening a window must not panic. Whatever driftwm configures
/// with zero outputs is snapshotted as-is.
#[test]
fn no_output() {
    let mut f = Fixture::new();

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);

    let window = f.client(id).window(&surface);
    assert_snapshot!(
        window.format_recent_configures(),
        @"size: 0 × 0, bounds: 0 × 0, states: [TiledLeft, TiledRight, TiledTop, TiledBottom]"
    );

    window.attach_new_buffer();
    window.set_size(100, 100);
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    let window = f.client(id).window(&surface);
    assert_snapshot!(
        window.format_recent_configures(),
        @"size: 0 × 0, bounds: 0 × 0, states: [TiledLeft, TiledRight, TiledTop, TiledBottom, Activated]"
    );
}

/// A window rule keyed on `app_id` forces size and canvas position. The initial
/// configure carries the rule size; after map, the stage records the window at
/// the rule position (converted from center/Y-up rule coords to internal
/// top-left via the production transform).
#[test]
fn window_rule_size_and_position() {
    let config = Config::from_toml(
        r#"
[[window_rules]]
app_id = "test-rule"
size = [640, 480]
position = [100, 200]
"#,
    )
    .unwrap();

    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("test-rule");
    window.commit();
    f.roundtrip(id);

    let window = f.client(id).window(&surface);
    assert_snapshot!(
        window.format_recent_configures(),
        @r"
        size: 640 × 480, bounds: 0 × 0, states: []
        size: 640 × 480, bounds: 0 × 0, states: [TiledLeft, TiledRight, TiledTop, TiledBottom]
        "
    );

    // Match the configured size so the mapped geometry is the rule size.
    window.set_size(640, 480);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    // Activation was withheld from the size-only rule configures above; it
    // arrives on the placement configure once the buffer commit maps the window.
    assert_snapshot!(
        f.client(id).window(&surface).format_recent_configures(),
        @"size: 640 × 480, bounds: 0 × 0, states: [TiledLeft, TiledRight, TiledTop, TiledBottom, Activated]"
    );

    let mapped = f.state().stage.windows().next().cloned().unwrap();
    let pos = f.state().stage.position_of(&mapped).unwrap();
    // Rule (100, 200) names the window CENTER in Y-up canvas coords; internal
    // top-left = (100 - 640/2, -200 - 480/2). Literal on purpose: computing it
    // via rule_to_internal would track a semantics regression instead of
    // catching it.
    assert_eq!(pos, smithay::utils::Point::from((-220, -440)));
}

/// A window rule's `size` names the *visual frame*: under a per-window SSD
/// rule the client is configured with the content that frame encloses, not
/// the frame itself.
#[test]
fn window_rule_size_is_the_visual_frame_under_ssd() {
    let config = Config::from_toml(
        r#"
[decorations]
border_width = 4

[[window_rules]]
app_id = "ssd-rule"
size = [800, 600]
decoration = "server"
"#,
    )
    .unwrap();

    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("ssd-rule");
    window.commit();
    f.roundtrip(id);

    // The rule names an 800×600 frame; the initial configure carries the
    // content it encloses, deflated by the 25px bar and 4px border on every
    // side: 800 - 2×4 = 792 wide, 600 - 25 - 2×4 = 567 tall. Literal on
    // purpose.
    let configures = f.client(id).window(&surface).format_recent_configures();
    assert!(
        configures.contains("size: 792 × 567"),
        "expected the chrome-deflated content size, got:\n{configures}"
    );
}

/// A rule `size` smaller than its own chrome floors the configured content at
/// 1×1 rather than sending a zero or negative size — xdg-shell reads 0 as
/// "client picks its own", which would silently drop the rule instead of
/// shrinking the window.
#[test]
fn window_rule_size_smaller_than_its_own_chrome_floors_at_one_pixel() {
    let config = Config::from_toml(
        r#"
[decorations]
border_width = 4

[[window_rules]]
app_id = "tiny-rule"
size = [4, 4]
decoration = "server"
"#,
    )
    .unwrap();

    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("tiny-rule");
    window.commit();
    f.roundtrip(id);

    let configures = f.client(id).window(&surface).format_recent_configures();
    assert!(
        configures.contains("size: 1 × 1"),
        "a frame smaller than its own chrome must floor at 1×1, not vanish to \
         0×0, got:\n{configures}"
    );
}

/// A window rule's `position` centers the *visual frame* — the same rule
/// convention `size` uses — so an SSD window's content lands stepped in from
/// the rule point by the bar and border.
#[test]
fn window_rule_position_centers_the_frame_under_ssd() {
    let config = Config::from_toml(
        r#"
[decorations]
border_width = 4

[[window_rules]]
app_id = "pos-rule"
size = [400, 300]
position = [100, -50]
decoration = "server"
"#,
    )
    .unwrap();

    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("pos-rule");
    window.commit();
    f.roundtrip(id);

    // Match the deflated content size (400 - 2×4 = 392 wide, 300 - 25 - 2×4 =
    // 267 tall) so the position configure lands.
    let window = f.client(id).window(&surface);
    window.set_size(392, 267);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    let mapped = window_by_app_id(&mut f, "pos-rule").unwrap();
    let pos = f.state().stage.position_of(&mapped).unwrap();
    // Rule (100, -50) names the FRAME's center, Y-up. The frame recovers to
    // exactly 400×300 (392+2×4, 267+25+2×4); frame top-left =
    // (100 - 400/2, 50 - 300/2) = (-100, -100). Content top-left steps in by
    // the border and (bar+border): (-100+4, -100+25+4) = (-96, -71). Literal
    // on purpose.
    assert_eq!(pos, smithay::utils::Point::from((-96, -71)));
}

/// Fullscreen round-trip: map a window, request fullscreen (expect an
/// output-sized Fullscreen configure), then unset it (expect the restored
/// pre-fullscreen size).
#[test]
fn fullscreen_configure_sequence() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);

    let window = f.client(id).window(&surface);
    window.set_size(800, 600);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    // Advance the cursor past the map-time configures.
    f.client(id).window(&surface).format_recent_configures();

    let window = f.client(id).window(&surface);
    window.set_fullscreen(None);
    f.double_roundtrip(id);

    let window = f.client(id).window(&surface);
    assert_snapshot!(
        window.format_recent_configures(),
        @"size: 1920 × 1080, bounds: 0 × 0, states: [TiledLeft, TiledRight, TiledTop, TiledBottom, Activated, Fullscreen]"
    );
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    let window = f.client(id).window(&surface);
    window.unset_fullscreen();
    f.double_roundtrip(id);

    let window = f.client(id).window(&surface);
    assert_snapshot!(
        window.format_recent_configures(),
        @"size: 800 × 600, bounds: 0 × 0, states: [TiledLeft, TiledRight, TiledTop, TiledBottom, Activated]"
    );
}

/// A window mapped under a fullscreen window is background-placed and must not
/// steal the fullscreen window's Activated hint. Focus later moving to that
/// window must flush an Activated configure on its own — activation isn't
/// riding any other pending send at that point.
#[test]
fn new_window_under_fullscreen_keeps_activation() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let a_surface = map_window(&mut f, id, "a", (800, 600));
    let a = window_by_app_id(&mut f, "a").unwrap();

    // A enters fullscreen and adopts the fullscreen size.
    let cw = f.client(id).window(&a_surface);
    cw.set_fullscreen(None);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &a_surface);
    // Drain A's configures so only its exit configure is inspected later.
    f.client(id).window(&a_surface).format_recent_configures();

    // A second window maps under the fullscreen one.
    let c_surface = map_window(&mut f, id, "c", (400, 300));

    // Keyboard focus stays on the fullscreen window.
    assert_eq!(
        f.state().focused_window().as_ref(),
        Some(&a),
        "a new background window must not take focus from the fullscreen window"
    );

    // The newcomer is background-placed; its initial configure is not activated.
    let c_configures = f.client(id).window(&c_surface).format_recent_configures();
    assert!(
        !c_configures.contains("Activated"),
        "a background-placed window's configures must not be activated, got:\n{c_configures}"
    );

    // The fullscreen window still carries Activated when it exits.
    let cw = f.client(id).window(&a_surface);
    cw.unset_fullscreen();
    f.double_roundtrip(id);
    let a_configures = f.client(id).window(&a_surface).format_recent_configures();
    assert!(
        a_configures.contains("Activated"),
        "the fullscreen window must keep its Activated hint through exit, got:\n{a_configures}"
    );

    // Focus now moves to the background window; the flip must flush its own
    // Activated configure since nothing else is queued to carry it.
    f.client(id).window(&c_surface).format_recent_configures();
    f.client(id).window(&a_surface).format_recent_configures();
    let c = window_by_app_id(&mut f, "c").unwrap();
    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&c, serial);
    f.double_roundtrip(id);

    let c_focused = f.client(id).window(&c_surface).format_recent_configures();
    assert!(
        c_focused.contains("Activated"),
        "focusing the background window must flush an Activated configure, got:\n{c_focused}"
    );
    let a_deactivated = f.client(id).window(&a_surface).format_recent_configures();
    assert!(
        !a_deactivated.is_empty() && !a_deactivated.contains("Activated"),
        "the de-focused window must receive a deactivate configure, got:\n{a_deactivated}"
    );
}

/// Raising a parent re-raises its whole subtree, but activation is exclusive to
/// the topmost of it — the child. When the child already holds Activated, the
/// re-raise must be a no-op on the wire: activating once for the final target
/// avoids ping-ponging the hint (and flushing a burst of configures) between a
/// parent and its modal child.
#[test]
fn raise_parent_with_activated_child_is_quiet() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    // Parent, then a child parented to it — the child ends up topmost/activated.
    let p_surface = map_window(&mut f, id, "parent", (800, 600));
    let p = window_by_app_id(&mut f, "parent").unwrap();
    let p_toplevel = f.client(id).window(&p_surface).xdg_toplevel.clone();

    let child = f.client(id).create_window();
    let c_surface = child.surface.clone();
    child.set_app_id("child");
    child.set_parent(Some(&p_toplevel));
    child.commit();
    f.roundtrip(id);
    let child = f.client(id).window(&c_surface);
    child.set_size(400, 300);
    child.attach_new_buffer();
    child.ack_last_and_commit();
    f.double_roundtrip(id);

    // Drain both windows' configures to isolate the re-raise.
    f.client(id).window(&p_surface).format_recent_configures();
    f.client(id).window(&c_surface).format_recent_configures();

    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&p, serial);
    f.double_roundtrip(id);

    let p_after = f.client(id).window(&p_surface).format_recent_configures();
    let c_after = f.client(id).window(&c_surface).format_recent_configures();
    assert!(
        p_after.is_empty() && c_after.is_empty(),
        "re-raising a parent with an already-activated child must emit no configures, \
         got parent:\n{p_after}\nchild:\n{c_after}"
    );
}

/// A KDE server decoration — the only decoration protocol GTK speaks — hears
/// the configured default as its mode when created, and a request for another
/// mode is granted.
#[test]
fn a_kde_decoration_hears_the_default_mode_then_the_mode_it_requests() {
    let mut f = Fixture::with_config(
        Config::from_toml("[decorations]\ndefault_mode = \"minimal\"\n").unwrap(),
    );
    let id = f.add_client();
    let surface = f.client(id).create_window().surface.clone();

    let decoration = f.client(id).create_kde_decoration(&surface);
    f.roundtrip(id);
    assert_eq!(f.client(id).state.kde_decoration_modes, [KdeMode::Server]);

    decoration.request_mode(KdeMode::Client);
    f.roundtrip(id);
    assert_eq!(
        f.client(id).state.kde_decoration_modes,
        [KdeMode::Server, KdeMode::Client]
    );
}

/// A client can size its surface without limit, so a window of any width must
/// open with its server-side title bar.
#[test]
fn a_server_decorated_window_wider_than_any_buffer_opens() {
    let mut f = Fixture::with_config(super::config(
        "[[window_rules]]\napp_id = \"huge\"\ndecoration = \"server\"\n",
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("huge");
    window.commit();
    f.roundtrip(id);

    let window = f.client(id).window(&surface);
    window.viewport.set_destination(30_000_000, 300);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    let window = window_by_app_id(&mut f, "huge").unwrap();
    assert_eq!(window.geometry().size.w, 30_000_000);
    let key = crate::decorations::DecorationKey::Surface(server_surface(&window).id());
    assert!(
        f.state().decorations.contains_key(&key),
        "the window got its title bar"
    );
}

/// Map a dialog of `parent` on `id`. It is not modal until the caller sets the
/// hint on the returned xdg-dialog object.
fn map_dialog(
    f: &mut Fixture,
    id: super::client::ClientId,
    app_id: &str,
    parent: Option<&wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel>,
) -> wayland_protocols::xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1 {
    let dialog = f.client(id).create_window();
    let surface = dialog.surface.clone();
    dialog.set_app_id(app_id);
    dialog.set_parent(parent);
    dialog.commit();
    f.roundtrip(id);
    let dialog = f.client(id).window(&surface);
    dialog.set_size(300, 200);
    dialog.attach_new_buffer();
    dialog.ack_last_and_commit();
    f.double_roundtrip(id);
    let toplevel = f.client(id).window(&surface).xdg_toplevel.clone();
    f.client(id).get_dialog(&toplevel)
}

/// The modal hint redirects focus from the dialog's parent to the dialog, so
/// it acts while that parent's app holds the keyboard.
#[test]
fn a_dialog_turning_modal_takes_focus_from_its_focused_parent() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let p_surface = map_window(&mut f, id, "parent", (800, 600));
    let p_toplevel = f.client(id).window(&p_surface).xdg_toplevel.clone();
    let dialog = map_dialog(&mut f, id, "dialog", Some(&p_toplevel));
    let parent = window_by_app_id(&mut f, "parent").unwrap();
    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&parent, serial);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&parent)),
        "precondition: the parent holds the keyboard"
    );

    dialog.set_modal();
    f.double_roundtrip(id);

    let dialog_window = window_by_app_id(&mut f, "dialog").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&dialog_window)));
}

/// Any app can flag one of its windows modal at any time, so the hint must not
/// pull the keyboard off another app's window.
#[test]
fn a_dialog_turning_modal_leaves_another_apps_focus_alone() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let a = f.add_client();
    let p_surface = map_window(&mut f, a, "parent", (800, 600));
    let p_toplevel = f.client(a).window(&p_surface).xdg_toplevel.clone();
    let dialog = map_dialog(&mut f, a, "dialog", Some(&p_toplevel));
    let b = f.add_client();
    map_window(&mut f, b, "other", (400, 300));
    let other = window_by_app_id(&mut f, "other").unwrap();
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&other)),
        "precondition: the other app holds the keyboard"
    );

    dialog.set_modal();
    f.double_roundtrip(a);
    dialog.unset_modal();
    dialog.set_modal();
    f.double_roundtrip(a);

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&other)));
}

#[test]
fn a_parentless_dialog_turning_modal_takes_no_focus() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let dialog = map_dialog(&mut f, id, "dialog", None);
    map_window(&mut f, id, "other", (400, 300));
    let other = window_by_app_id(&mut f, "other").unwrap();
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&other)),
        "precondition: another window of the same app holds the keyboard"
    );

    dialog.set_modal();
    f.double_roundtrip(id);

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&other)));
}

/// A child toplevel with an xdg parent maps centred on that parent, whatever
/// the placement mode would otherwise have chosen.
#[test]
fn a_child_toplevel_maps_centred_on_its_parent() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let p_surface = map_window(&mut f, id, "parent", (800, 600));
    let parent = window_by_app_id(&mut f, "parent").unwrap();
    let p_toplevel = f.client(id).window(&p_surface).xdg_toplevel.clone();

    let _dialog = map_dialog(&mut f, id, "child", Some(&p_toplevel));

    let child = window_by_app_id(&mut f, "child").unwrap();
    let parent_loc = f.state().stage.position_of(&parent).unwrap();
    // The 300×200 child's centre sits on the 800×600 parent's: top-left is
    // (800 - 300) / 2 = 250 right and (600 - 200) / 2 = 200 down. Literal on
    // purpose.
    assert_eq!(
        f.state().stage.position_of(&child).unwrap(),
        parent_loc + Point::from((250, 200))
    );
}

/// The frame centre of the window mapped under `app_id`, in canvas coordinates.
fn frame_centre(f: &mut Fixture, app_id: &str) -> (f64, f64) {
    let window = window_by_app_id(f, app_id).unwrap();
    let rect = f
        .state()
        .visual_frame_rect(&StageWindow::Client(window))
        .unwrap();
    (
        (rect.x_low + rect.x_high) / 2.0,
        (rect.y_low + rect.y_high) / 2.0,
    )
}

/// Under `window_placement = "cursor"` the new window's visual frame is centred
/// on the pointer.
#[test]
fn cursor_placement_centres_the_frame_on_the_pointer() {
    let mut f = Fixture::with_config(config(r#"window_placement = "cursor""#));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let pointer = to_canvas(&mut f, Point::from((700.0, 400.0)));
    motion(&mut f, pointer);

    map_window(&mut f, id, "a", (400, 300));

    assert_eq!(frame_centre(&mut f, "a"), (pointer.x, pointer.y));
}

/// A pointer too near the corner for the frame to fit around it is clamped: the
/// frame sits flush in the usable area's top-left instead of hanging off it.
#[test]
fn cursor_placement_clamps_the_frame_into_the_usable_area() {
    let mut f = Fixture::with_config(config(r#"window_placement = "cursor""#));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let corner = to_canvas(&mut f, Point::from((5.0, 5.0)));
    motion(&mut f, corner);

    map_window(&mut f, id, "a", (400, 300));

    let window = window_by_app_id(&mut f, "a").unwrap();
    let rect = f
        .state()
        .visual_frame_rect(&StageWindow::Client(window))
        .unwrap();
    let camera = f.state().camera();
    assert_eq!((rect.x_low, rect.y_low), (camera.x, camera.y));
}

/// At zoom 1 a cursor-placed window is already under the pointer, so the map
/// raises and focuses it without flying the camera anywhere.
#[test]
fn cursor_placement_focuses_without_a_camera_flight() {
    let mut f = Fixture::with_config(config(r#"window_placement = "cursor""#));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let pointer = to_canvas(&mut f, Point::from((700.0, 400.0)));
    motion(&mut f, pointer);

    map_window(&mut f, id, "a", (400, 300));

    let window = window_by_app_id(&mut f, "a").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&window)));
    assert!(f.state().camera_target().is_none());
}

/// Zoomed out with `zoom.reset_on_new_window`, a cursor-placed map is the
/// overview rescue: the window may be a speck at this zoom, so the map flies
/// the view to it at zoom 1 rather than staying put.
#[test]
fn cursor_placement_zoomed_out_with_zoom_reset_flies_to_zoom_one() {
    let mut f = Fixture::with_config(config(
        r#"
window_placement = "cursor"

[zoom]
reset_on_new_window = true
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    f.state().with_output_state(|os| os.zoom = 0.5);
    let pointer = to_canvas(&mut f, Point::from((700.0, 400.0)));
    motion(&mut f, pointer);

    map_window(&mut f, id, "a", (400, 300));
    settle(&mut f);

    assert_eq!(f.state().zoom(), 1.0);
}

/// Without the reset option the same zoomed-out cursor map stays put: no
/// camera flight, and the zoom is left where the user had it.
#[test]
fn cursor_placement_zoomed_out_without_zoom_reset_stays_put() {
    let mut f = Fixture::with_config(config(r#"window_placement = "cursor""#));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    f.state().with_output_state(|os| os.zoom = 0.5);
    let pointer = to_canvas(&mut f, Point::from((700.0, 400.0)));
    motion(&mut f, pointer);
    let camera_before = f.state().camera();

    map_window(&mut f, id, "a", (400, 300));
    settle(&mut f);

    assert_eq!(f.state().camera(), camera_before);
    assert_eq!(f.state().zoom(), 0.5);
}

/// Under `window_placement = "center"` a window mapped onto the spot an
/// equal-size one holds is cascaded one title-bar height down and right, so the
/// two do not sit exactly on top of each other.
#[test]
fn center_placement_cascades_a_second_equal_window_by_the_title_bar_height() {
    let mut f = Fixture::with_config(config(
        r#"
window_placement = "center"

[decorations]
title_bar_height = 30
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    map_window(&mut f, id, "first", (400, 300));
    map_window(&mut f, id, "second", (400, 300));

    let first = window_by_app_id(&mut f, "first").unwrap();
    let second = window_by_app_id(&mut f, "second").unwrap();
    let first_loc = f.state().stage.position_of(&first).unwrap();
    assert_eq!(
        f.state().stage.position_of(&second).unwrap(),
        first_loc + Point::from((30, 30))
    );
}

/// `zoom.reset_on_new_window` makes the map's navigation reset a zoomed-out view
/// to zoom 1.
#[test]
fn a_map_resets_a_zoomed_out_view_when_zoom_reset_is_on() {
    let mut f = Fixture::with_config(config("[zoom]\nreset_on_new_window = true\n"));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    f.state().with_output_state(|os| os.zoom = 0.5);

    map_window(&mut f, id, "a", (400, 300));
    settle(&mut f);

    assert_eq!(f.state().zoom(), 1.0);
}

/// By default the map's navigation leaves a zoomed-out view at the zoom the user
/// chose.
#[test]
fn a_map_keeps_a_zoomed_out_view_when_zoom_reset_is_off() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    f.state().with_output_state(|os| os.zoom = 0.5);

    map_window(&mut f, id, "a", (400, 300));
    settle(&mut f);

    assert_eq!(f.state().zoom(), 0.5);
}

/// The loading cursor an `exec` shows is cleared the moment a window arrives:
/// both its timers and the cursor image itself.
#[test]
fn a_new_window_clears_the_exec_loading_cursor() {
    use smithay::input::pointer::{CursorIcon, CursorImageStatus};
    use std::time::{Duration, Instant};

    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let now = Instant::now();
    f.state().cursor.exec_cursor_show_at = Some(now + Duration::from_millis(150));
    f.state().cursor.exec_cursor_deadline = Some(now + Duration::from_secs(5));
    f.state().cursor.cursor_status = CursorImageStatus::Named(CursorIcon::Progress);

    map_window(&mut f, id, "a", (400, 300));

    let cursor = &f.state().cursor;
    assert!(cursor.exec_cursor_deadline.is_none());
    assert!(cursor.exec_cursor_show_at.is_none());
    assert_eq!(cursor.cursor_status, CursorImageStatus::default_named());
}

/// The size a window mapped at is what a later unfit restores, even if the
/// client has since resized itself: the map captures it once, and a fit reads
/// that capture rather than whatever the window measures at the time.
#[test]
fn unfit_restores_the_size_the_window_mapped_at() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();

    // The client resizes itself, with no configure from the compositor.
    let cw = f.client(id).window(&surface);
    cw.set_size(500, 350);
    cw.attach_new_buffer();
    cw.commit();
    f.double_roundtrip(id);
    assert_eq!(window.geometry().size, (500, 350).into(), "precondition");

    f.state().fit_window(&window);
    f.state().unfit_window(&window);

    assert_eq!(super::last_configured(&mut f, id, &surface), (400, 300));
}
