//! Window-rule *application* wiring on first commit. The matching/merge
//! engine has its own unit suite; these drive a real client through the
//! commit path and assert the applied effect server-side or configure-side.

use super::client::Configure;
use super::{
    Fixture, PositionOfI32, config, is_activated, keyboard_focus, map_window, server_surface,
    window_by_app_id,
};

#[test]
fn widget_rule_does_not_take_focus() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "widget"
widget = true
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    map_window(&mut f, id, "normal", (400, 300));
    let normal = window_by_app_id(&mut f, "normal").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&normal)));

    map_window(&mut f, id, "widget", (200, 100));
    let widget = window_by_app_id(&mut f, "widget").unwrap();

    // Mapping a widget must neither steal keyboard focus nor enter the MRU.
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&normal)));
    assert!(!f.state().stage.focus_history().iter().any(|w| w == &widget));
}

#[test]
fn pinned_rule_pins_to_output_screen_space() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "pin"
pinned_to_screen = true
size = [320, 240]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    map_window(&mut f, id, "normal", (400, 300));
    map_window(&mut f, id, "pin", (320, 240));
    let window = window_by_app_id(&mut f, "pin").unwrap();

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&window)));
    let site = f.state().stage.pin_of(&window).cloned().unwrap();
    assert_eq!(site.output, "HEADLESS-1");
    // No rule `position` means output center: screen top-left =
    // (1920/2 - 320/2, 1080/2 - 240/2).
    assert_eq!(site.screen_pos, smithay::utils::Point::from((800, 420)));
}

/// A screen-pinned window reports its `position`/`size` in the `state` reply in
/// rule coordinates — the same numbers the rule set, so users copy them straight
/// back into a `pinned_to_screen` rule.
#[test]
fn pinned_inventory_reports_rule_coords() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "pin"
pinned_to_screen = true
position = [200, -150]
size = [320, 240]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    map_window(&mut f, id, "pin", (320, 240));

    let (_fullscreen, pinned) = f.state().screen_space_inventory();
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].output, "HEADLESS-1");
    assert_eq!(pinned[0].position, [200, -150]);
    assert_eq!(pinned[0].size, [320, 240]);
}

/// A `pinned_to_screen` rule's `position` clamps the whole *visual frame* onto
/// the output: clamping the content instead leaves the SSD title bar and border
/// poking off the edge the clamp exists to keep everything inside of.
#[test]
fn pinned_rule_position_keeps_the_whole_frame_on_screen() {
    let mut f = Fixture::with_config(config(
        r#"
[decorations]
border_width = 4

[[window_rules]]
app_id = "pin"
pinned_to_screen = true
position = [0, 540]
size = [320, 240]
decoration = "server"
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    // The rule forces a 320×240 frame; match the deflated content (320 - 2×4
    // = 312 wide, 240 - 25 - 2×4 = 207 tall) so the pin configure lands.
    map_window(&mut f, id, "pin", (312, 207));
    let window = window_by_app_id(&mut f, "pin").unwrap();

    let site = f.state().stage.pin_of(&window).cloned().unwrap();
    // Rule center (0, 540) on a 1920×1080 output puts the frame's unclamped
    // top-left at screen (800, -120) — half the 240px frame sits above the
    // top edge. Clamping the frame (not the content) pins that top-left's y
    // at 0; x is already on screen and unclamped. Content steps in from the
    // clamped frame top-left by the border and (bar+border):
    // (800+4, 0+25+4) = (804, 29). Literal on purpose.
    assert_eq!(site.screen_pos, smithay::utils::Point::from((804, 29)));
}

/// A screen-pinned SSD+bordered window reports its `position`/`size` in the
/// `state` reply in rule coordinates (the visual frame, matching what the
/// rule set), and an identical rule targeting a second window lands it at
/// exactly the same screen site — proving the reported numbers round-trip
/// back through a rule. `pinned_inventory_reports_rule_coords` above only has
/// signal on the CSD/borderless default; this is the SSD variant.
#[test]
fn pinned_inventory_reports_rule_coords_under_ssd_and_round_trips() {
    let mut f = Fixture::with_config(config(
        r#"
[decorations]
border_width = 4

[[window_rules]]
app_id = "pin-a"
pinned_to_screen = true
position = [200, -150]
size = [320, 240]
decoration = "server"

[[window_rules]]
app_id = "pin-b"
pinned_to_screen = true
position = [200, -150]
size = [320, 240]
decoration = "server"
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    map_window(&mut f, id, "pin-a", (312, 207));
    let a = window_by_app_id(&mut f, "pin-a").unwrap();

    let (_fullscreen, pinned) = f.state().screen_space_inventory();
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].position, [200, -150]);
    assert_eq!(pinned[0].size, [320, 240]);

    map_window(&mut f, id, "pin-b", (312, 207));
    let b = window_by_app_id(&mut f, "pin-b").unwrap();

    let site_a = f.state().stage.pin_of(&a).cloned().unwrap();
    let site_b = f.state().stage.pin_of(&b).cloned().unwrap();
    assert_eq!(
        site_a.screen_pos, site_b.screen_pos,
        "two rules naming the same reported frame coords land on the same screen site"
    );
}

/// A `pinned_to_screen` rule with an `output` pins to that display initially,
/// not the active output; the rule `position` resolves against the chosen one.
#[test]
fn pinned_rule_output_chooses_display() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "pin"
pinned_to_screen = true
output = "HEADLESS-2"
size = [320, 240]
"#,
    ));
    // HEADLESS-1 (first-added) is the active output; the rule targets HEADLESS-2.
    let _out1 = f.add_output(1, (1920, 1080));
    let _out2 = f.add_output(2, (1280, 720));
    let id = f.add_client();

    map_window(&mut f, id, "pin", (320, 240));
    let window = window_by_app_id(&mut f, "pin").unwrap();

    let (_fullscreen, pinned) = f.state().screen_space_inventory();
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].output, "HEADLESS-2");
    // Center resolves against the chosen 1280×720 output, not the 1920×1080
    // active one: (1280/2 - 320/2, 720/2 - 240/2).
    let site = f.state().stage.pin_of(&window).cloned().unwrap();
    assert_eq!(site.screen_pos, smithay::utils::Point::from((480, 240)));
}

/// A `pinned_to_screen` rule naming a disconnected output falls back to the
/// active output.
#[test]
fn pinned_rule_unknown_output_falls_back_to_active() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "pin"
pinned_to_screen = true
output = "DOES-NOT-EXIST"
size = [320, 240]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let _out2 = f.add_output(2, (1280, 720));
    let id = f.add_client();

    map_window(&mut f, id, "pin", (320, 240));

    let (_fullscreen, pinned) = f.state().screen_space_inventory();
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].output, "HEADLESS-1");
}

#[test]
fn multiple_matching_rules_merge() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "merge*"
size = [500, 400]

[[window_rules]]
title = "target"
position = [0, 0]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("merge-1");
    window.set_title("target");
    window.commit();
    f.roundtrip(id);

    // The size rule shows up in the initial configure burst...
    let window = f.client(id).window(&surface);
    let configures = window.format_recent_configures();
    assert!(
        configures.contains("size: 500 × 400"),
        "size rule missing from initial configures:\n{configures}"
    );

    window.set_size(500, 400);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    // ...and the position rule from the second matching rule lands on map:
    // rule (0, 0) is the window center, so top-left = (-250, -200).
    let mapped = window_by_app_id(&mut f, "merge-1").unwrap();
    let pos = f.state().stage.position_of_i32(&mapped).unwrap();
    assert_eq!(pos, smithay::utils::Point::from((-250, -200)));
}

#[test]
fn output_rule_directs_fullscreen() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "fs"
output = "HEADLESS-2"
"#,
    ));
    f.add_output(1, (1920, 1080));
    f.add_output(2, (1280, 720));
    let id = f.add_client();

    let client_surface = map_window(&mut f, id, "fs", (400, 300));
    let window = window_by_app_id(&mut f, "fs").unwrap();

    // Client requests fullscreen with no output; the rule must win.
    let cw = f.client(id).window(&client_surface);
    cw.set_fullscreen(None);
    f.double_roundtrip(id);

    assert_eq!(
        f.state().stage.fullscreen_output_of(&window),
        Some("HEADLESS-2")
    );
    let cw = f.client(id).window(&client_surface);
    let configures = cw.format_recent_configures();
    assert!(
        configures.contains("size: 1280 × 720") && configures.contains("Fullscreen"),
        "expected a HEADLESS-2-sized fullscreen configure, got:\n{configures}"
    );
}

#[test]
fn focus_on_open_false_maps_without_focus_or_navigation() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "nofocus"
focus_on_open = false
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    map_window(&mut f, id, "normal", (400, 300));
    let normal = window_by_app_id(&mut f, "normal").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&normal)));
    assert!(
        f.state().camera_target().is_some(),
        "the default map-time behavior navigates the camera"
    );
    f.state().with_output_state(|os| os.camera_target = None);

    map_window(&mut f, id, "nofocus", (200, 100));
    let nofocus = window_by_app_id(&mut f, "nofocus").unwrap();

    // Mapping the suppressed window must neither steal keyboard focus nor
    // move the camera.
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&normal)));
    assert!(f.state().camera_target().is_none());

    // ...and it must not steal the xdg Activated chrome either: the window that
    // keeps keyboard focus stays activated, the suppressed one is not.
    assert!(is_activated(&normal));
    assert!(!is_activated(&nofocus));

    // A normal focus path (here: the same raise_and_focus click-to-focus and
    // hover-focus funnel into) still reaches it afterwards.
    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&nofocus, serial);
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&nofocus)));
}

/// The very first window mapped is suppressed: with no prior focus holder,
/// the map-sequence configure must still go out without Activated.
#[test]
fn focus_on_open_false_as_first_window_takes_no_focus_or_activation() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "nofocus"
focus_on_open = false
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    map_window(&mut f, id, "nofocus", (200, 100));
    let nofocus = window_by_app_id(&mut f, "nofocus").unwrap();

    assert_eq!(keyboard_focus(&mut f), None);
    assert!(!is_activated(&nofocus));
}

#[test]
fn focus_on_open_true_focuses_and_navigates_like_default() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "explicit"
focus_on_open = true
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    map_window(&mut f, id, "explicit", (400, 300));
    let window = window_by_app_id(&mut f, "explicit").unwrap();

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&window)));
    assert!(f.state().camera_target().is_some());
    assert!(is_activated(&window));
}

#[test]
fn focus_on_open_false_with_pinned_to_screen_does_not_steal_focus() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "hud"
pinned_to_screen = true
focus_on_open = false
size = [320, 240]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    map_window(&mut f, id, "normal", (400, 300));
    let normal = window_by_app_id(&mut f, "normal").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&normal)));

    map_window(&mut f, id, "hud", (320, 240));
    let hud = window_by_app_id(&mut f, "hud").unwrap();

    // The pinned overlay maps and pins successfully, but keeps the existing
    // window focused — and does not steal the xdg Activated chrome from it.
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&normal)));
    assert!(f.state().stage.pin_of(&hud).is_some());
    assert!(is_activated(&normal));
    assert!(!is_activated(&hud));
}

/// A CSD toplevel's committed opaque region gets its four corners carved out
/// at the *rule's own* `corner_radius`, not the global `[decorations]` one —
/// otherwise a per-window override changes what's drawn but not where the
/// background shows through, and the two visibly disagree.
#[test]
fn csd_corner_carve_uses_the_rules_own_radius() {
    use smithay::utils::Rectangle;
    use smithay::wayland::compositor::{RectangleKind, SurfaceAttributes, with_states};

    let mut f = Fixture::with_config(config(
        r#"
[decorations]
corner_radius = 8

[[window_rules]]
app_id = "rounded"
corner_radius = 40
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let surface = map_window(&mut f, id, "rounded", (400, 300));
    f.client(id)
        .set_opaque_region(&surface, &[(0, 0, 400, 300)]);
    f.client(id).window(&surface).commit();
    f.roundtrip(id);

    let window = window_by_app_id(&mut f, "rounded").unwrap();
    let carved: Vec<Rectangle<i32, smithay::utils::Logical>> =
        with_states(&server_surface(&window), |states| {
            let mut guard = states.cached_state.get::<SurfaceAttributes>();
            guard
                .current()
                .opaque_region
                .as_ref()
                .expect("opaque region survives the carve")
                .rects
                .iter()
                .filter(|(kind, _)| matches!(kind, RectangleKind::Subtract))
                .map(|(_, r)| *r)
                .collect()
        });

    // r = rule corner_radius (40) + 2 = 42, one subtract rect per corner —
    // the global corner_radius (8) would carve 10×10 corners instead.
    assert_eq!(carved.len(), 4, "expected one carved rect per corner");
    for rect in carved {
        assert_eq!(rect.size, (42, 42).into());
    }
}

/// `decoration = "none"` is a pass-through promise: the compositor must not
/// touch the client's opaque region at all, global or per-rule radius alike.
#[test]
fn decoration_none_skips_the_csd_corner_carve() {
    use smithay::wayland::compositor::{SurfaceAttributes, with_states};

    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "plain"
decoration = "none"
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let surface = map_window(&mut f, id, "plain", (400, 300));
    f.client(id)
        .set_opaque_region(&surface, &[(0, 0, 400, 300)]);
    f.client(id).window(&surface).commit();
    f.roundtrip(id);

    let window = window_by_app_id(&mut f, "plain").unwrap();
    let rect_count = with_states(&server_surface(&window), |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        guard
            .current()
            .opaque_region
            .as_ref()
            .map(|r| r.rects.len())
            .unwrap_or(0)
    });

    // Only the client's own single `Add` rect — no carved-out corners.
    assert_eq!(rect_count, 1);
}

#[test]
fn non_matching_rule_leaves_window_alone() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "other"
size = [640, 480]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("plain");
    window.commit();
    f.roundtrip(id);

    let window = f.client(id).window(&surface);
    let configures = window.format_recent_configures();
    assert!(
        configures.starts_with("size: 0 × 0"),
        "unmatched window must not receive a rule size, got:\n{configures}"
    );
}

/// The number of rects in a server surface's current opaque region, or `None`
/// when it has no opaque region at all.
fn opaque_rect_count(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> Option<usize> {
    use smithay::wayland::compositor::{SurfaceAttributes, with_states};
    with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .opaque_region
            .as_ref()
            .map(|r| r.rects.len())
    })
}

/// The server-side surface in `root`'s tree carrying the given protocol id
/// (a client surface and its server resource share the id).
fn server_surface_in_tree(
    root: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    protocol_id: u32,
) -> smithay::reexports::wayland_server::protocol::wl_surface::WlSurface {
    use smithay::reexports::wayland_server::Resource;
    use smithay::wayland::compositor::{TraversalAction, with_surface_tree_downward};
    let found = std::cell::RefCell::new(None);
    with_surface_tree_downward(
        root,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |surface, _, _| {
            if surface.id().protocol_id() == protocol_id {
                *found.borrow_mut() = Some(surface.clone());
            }
        },
        |_, _, _| true,
    );
    found.into_inner().expect("surface present in server tree")
}

/// A committed opaque region with more rects than the cap is dropped — it is
/// only an occlusion hint, and rebuilding one that large stalls the compositor.
#[test]
fn an_oversized_opaque_region_is_dropped() {
    let mut f = Fixture::with_config(config(""));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let surface = map_window(&mut f, id, "many", (400, 300));
    let rects: Vec<_> = (0..200).map(|i| (i, i, 4, 4)).collect();
    f.client(id).set_opaque_region(&surface, &rects);
    f.client(id).window(&surface).commit();
    f.roundtrip(id);

    let window = window_by_app_id(&mut f, "many").unwrap();
    assert_eq!(opaque_rect_count(&server_surface(&window)), None);
}

/// A region under the cap survives, and a rounded-corner toplevel still gets
/// its four corner subtracts — the cap sees the post-carve count, so the carve
/// must still happen for the small regions that keep it.
#[test]
fn a_small_opaque_region_keeps_its_corner_carve() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "rounded"
corner_radius = 12
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let surface = map_window(&mut f, id, "rounded", (400, 300));
    f.client(id)
        .set_opaque_region(&surface, &[(0, 0, 400, 300)]);
    f.client(id).window(&surface).commit();
    f.roundtrip(id);

    let window = window_by_app_id(&mut f, "rounded").unwrap();
    // The client's one Add rect plus the four carved corners.
    assert_eq!(opaque_rect_count(&server_surface(&window)), Some(5));
}

/// The cap applies per surface, so a subsurface's oversized region is dropped
/// while its parent's small region is left alone.
#[test]
fn a_subsurfaces_opaque_region_is_capped_independently() {
    use wayland_client::Proxy;

    let mut f = Fixture::with_config(config(""));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let surface = map_window(&mut f, id, "host", (400, 300));
    f.client(id)
        .set_opaque_region(&surface, &[(0, 0, 400, 300)]);
    let sub = f.client(id).create_subsurface(&surface, (0, 0), (120, 90));
    let sub_id = sub.id().protocol_id();
    let rects: Vec<_> = (0..200).map(|i| (i, i, 4, 4)).collect();
    f.client(id).set_opaque_region(&sub, &rects);
    sub.commit();
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);

    let window = window_by_app_id(&mut f, "host").unwrap();
    let root = server_surface(&window);
    // The parent keeps its Add rect and its four carved corners.
    assert_eq!(opaque_rect_count(&root), Some(5));
    assert_eq!(
        opaque_rect_count(&server_surface_in_tree(&root, sub_id)),
        None
    );
}

#[test]
fn fullscreen_rule_fullscreens_the_window_on_its_first_map() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "fs"
fullscreen = true
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    map_window(&mut f, id, "fs", (400, 300));

    let window = window_by_app_id(&mut f, "fs").unwrap();
    assert!(f.state().is_window_fullscreen(&window));
}

/// Every configure the client has seen so far, joined.
fn all_configures(
    f: &mut Fixture,
    id: super::client::ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
) -> String {
    f.client(id).window(surface).format_recent_configures()
}

/// Drains like [`all_configures`], but returns the configures as data.
fn collected_configures(
    f: &mut Fixture,
    id: super::client::ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
) -> Vec<Configure> {
    f.client(id)
        .window(surface)
        .recent_configures()
        .cloned()
        .collect()
}

fn is_tiled(configure: &Configure) -> bool {
    use wayland_protocols::xdg::shell::client::xdg_toplevel::State;
    [
        State::TiledLeft,
        State::TiledRight,
        State::TiledTop,
        State::TiledBottom,
    ]
    .iter()
    .all(|s| configure.states.contains(s))
}

fn has_any_tiled_state(configure: &Configure) -> bool {
    use wayland_protocols::xdg::shell::client::xdg_toplevel::State;
    configure.states.iter().any(|s| {
        matches!(
            s,
            State::TiledLeft | State::TiledRight | State::TiledTop | State::TiledBottom
        )
    })
}

/// The title arrives only with the first sized commit, so title rules match late.
fn map_window_titled_late(
    f: &mut Fixture,
    id: super::client::ClientId,
    app_id: &str,
    title: &str,
    size: (u16, u16),
) -> wayland_client::protocol::wl_surface::WlSurface {
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id(app_id);
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_title(title);
    window.set_size(size.0, size.1);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}

/// Widgets get Tiled like any window, so their clients drop their own chrome.
#[test]
fn fixed_and_movable_widgets_are_told_they_are_tiled() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "fixed"
widget = true

[[window_rules]]
app_id = "movable"
widget = "movable"
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let fixed = map_window(&mut f, id, "fixed", (200, 100));
    let movable = map_window(&mut f, id, "movable", (200, 100));

    let fixed_configures = collected_configures(&mut f, id, &fixed);
    let movable_configures = collected_configures(&mut f, id, &movable);
    assert!(
        is_tiled(fixed_configures.last().unwrap()),
        "{fixed_configures:?}"
    );
    assert!(
        is_tiled(movable_configures.last().unwrap()),
        "{movable_configures:?}"
    );
    // GTK lays out from the first configure it receives, the one sent at map.
    assert!(
        is_tiled(fixed_configures.first().unwrap()),
        "{fixed_configures:?}"
    );
    assert!(
        is_tiled(movable_configures.first().unwrap()),
        "{movable_configures:?}"
    );
}

/// The `size` rule's configure must not drop Tiled.
#[test]
fn sized_widget_ends_tiled_at_the_rule_size() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "widget"
widget = true
size = [320, 240]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let surface = map_window(&mut f, id, "widget", (200, 100));
    super::adopt_last_configure(&mut f, id, &surface);
    f.double_roundtrip(id);

    let configures = collected_configures(&mut f, id, &surface);
    assert!(is_tiled(configures.last().unwrap()), "{configures:?}");
    for c in configures.iter().filter(|c| c.size != (0, 0)) {
        assert_eq!(c.size, (320, 240), "{configures:?}");
    }
    let widget = window_by_app_id(&mut f, "widget").unwrap();
    assert_eq!(widget.geometry().size, (320, 240).into());
}

/// An explicit non-none decoration must not undo Tiled.
#[test]
fn movable_widget_with_server_decoration_is_told_it_is_tiled() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "widget"
widget = "movable"
decoration = "server"
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let surface = map_window(&mut f, id, "widget", (200, 100));

    let configures = collected_configures(&mut f, id, &surface);
    assert!(is_tiled(configures.last().unwrap()), "{configures:?}");
}

/// A late rule match re-configures the window; that configure must keep Tiled.
#[test]
fn widget_matched_late_by_title_is_told_it_is_tiled() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
title = "ready"
widget = true
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let surface = map_window_titled_late(&mut f, id, "late", "ready", (200, 100));

    let configures = collected_configures(&mut f, id, &surface);
    assert!(is_tiled(configures.last().unwrap()), "{configures:?}");
}

/// Nothing is drawn around a `decoration = "none"` widget, so it stays untiled.
#[test]
fn decoration_none_widgets_are_never_told_they_are_tiled() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "plain"
widget = true
decoration = "none"

[[window_rules]]
app_id = "sized"
widget = true
decoration = "none"
size = [320, 240]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let plain = map_window(&mut f, id, "plain", (200, 100));
    let sized = map_window(&mut f, id, "sized", (200, 100));
    super::adopt_last_configure(&mut f, id, &sized);
    f.double_roundtrip(id);

    let plain_configures = collected_configures(&mut f, id, &plain);
    let sized_configures = collected_configures(&mut f, id, &sized);
    assert!(!plain_configures.is_empty());
    assert!(!sized_configures.is_empty());
    assert!(
        !plain_configures.iter().any(has_any_tiled_state),
        "{plain_configures:?}"
    );
    assert!(
        !sized_configures.iter().any(has_any_tiled_state),
        "{sized_configures:?}"
    );
}

/// A `msg resize` configure keeps the widget tiled.
#[test]
fn ipc_resize_of_a_movable_widget_keeps_it_tiled() {
    use crate::ipc::dispatch;
    use crate::ipc::protocol::{Request, WindowSelector};

    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "widget"
widget = "movable"
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "widget", (200, 100));
    let widget = window_by_app_id(&mut f, "widget").unwrap();
    let widget_id = f.state().stage.id_of(&widget).unwrap().0;
    // Discard the map-time configures.
    let _ = collected_configures(&mut f, id, &surface);

    let reply = dispatch(
        Request::Resize {
            window: Some(WindowSelector::Id(widget_id)),
            to: Some((400, 200)),
        },
        f.state(),
    );
    f.double_roundtrip(id);

    assert!(reply.is_ok(), "{reply:?}");
    let configures = collected_configures(&mut f, id, &surface);
    let last = configures.last().expect("the resize configured the client");
    assert_eq!(last.size, (400, 200));
    assert!(is_tiled(last), "{configures:?}");
}

/// `decoration = "none"` is a bare window: the compositor draws nothing around
/// it, so it must not tell the client it is tiled either.
#[test]
fn decoration_none_window_is_never_told_it_is_tiled() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "bare"
decoration = "none"
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let surface = map_window(&mut f, id, "bare", (400, 300));

    let configures = all_configures(&mut f, id, &surface);
    assert!(
        !configures.contains("Tiled"),
        "an undecorated window must not be configured tiled, got:\n{configures}"
    );
}

/// A widget whose rule only starts matching at the first sized commit (here a
/// title the client sets after its initial commit) maps behind the windows
/// already there, wallpaper-like, instead of landing on top of them.
#[test]
fn widget_rule_matched_at_the_first_sized_commit_maps_below_an_existing_window() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
title = "ready"
widget = true
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "normal", (400, 300));

    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("widget");
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_title("ready");
    window.set_size(200, 100);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    let normal = window_by_app_id(&mut f, "normal").unwrap();
    let widget = window_by_app_id(&mut f, "widget").unwrap();
    // `windows()` runs bottom to top.
    let z = |f: &mut Fixture, w: &smithay::desktop::Window| {
        f.state().stage.windows().position(|e| e == w).unwrap()
    };
    assert!(z(&mut f, &widget) < z(&mut f, &normal));
}

/// A `size` rule that only starts matching at the first sized commit (its title
/// arrives with that buffer) makes the rule's size the one a fit returns the
/// window to, not the size the client first drew at.
#[test]
fn size_rule_matched_at_the_first_sized_commit_restores_to_the_rule_size() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
title = "ready"
size = [640, 480]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("late");
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_title("ready");
    window.set_size(400, 300);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    super::adopt_last_configure(&mut f, id, &surface);
    let late = window_by_app_id(&mut f, "late").unwrap();
    assert_eq!(late.geometry().size, (640, 480).into(), "precondition");

    f.state().fit_window(&late);
    f.state().unfit_window(&late);

    assert_eq!(super::last_configured(&mut f, id, &surface), (640, 480));
}

/// A screen-pinned widget takes neither the keyboard nor the Activated hint
/// when it maps: the widget gate holds inside the pinned arm too.
#[test]
fn pinned_widget_rule_does_not_take_focus_or_activation() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "hud"
pinned_to_screen = true
widget = true
size = [320, 240]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    map_window(&mut f, id, "normal", (400, 300));
    let normal = window_by_app_id(&mut f, "normal").unwrap();
    map_window(&mut f, id, "hud", (320, 240));
    let hud = window_by_app_id(&mut f, "hud").unwrap();

    assert!(f.state().stage.pin_of(&hud).is_some(), "precondition");
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&normal)));
    assert!(is_activated(&normal));
    assert!(!is_activated(&hud));
}
