//! A layer surface hidden by a null-buffer commit, the way a drop-down
//! terminal hides while keeping its layer-shell role. smithay resets the role
//! on that commit, and the client sends its whole state again in a bufferless
//! commit before it shows. Until a buffer is back, the layer holds no keyboard,
//! and it is owed no configure until that fresh initial commit. A layer that
//! has never mapped differs: an exclusive one holds the keyboard from its first
//! commit.

use driftwm::config::BTN_LEFT;
use smithay::utils::{Point, SERIAL_COUNTER};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity,
};

use super::client::{ClientId, KeyboardEvent, LayerConfigureProps};
use super::input_backend::{FakeDevice, pointer_to, pointer_to_screen, press, release};
use super::layer_map_focus::{KEY_A, layer_root, type_a};
use super::layer_popup_focus::{fullscreen_game, set_interactivity};
use super::session_lock::confirm_lock;
use super::{
    Fixture, config, keyboard_focus, map_window, pointer_focus, server_surface, window_by_app_id,
};

/// A drop-down: full width, 400 px tall, against the top edge of a 1920×1080
/// output, so a window centred on it stays clickable below it.
pub(super) fn drop_down(layer: Layer, interactivity: KeyboardInteractivity) -> LayerConfigureProps {
    LayerConfigureProps {
        size: Some((0, 400)),
        anchor: Some(Anchor::Top | Anchor::Left | Anchor::Right),
        kb_interactivity: Some(interactivity),
        layer: Some(layer),
        ..Default::default()
    }
}

/// Places a layer with the `drop-down` namespace on the canvas.
const DROP_DOWN_ON_CANVAS: &str = r#"
[[layer_rules]]
namespace = "drop-down"
position = [0, 0]
"#;

/// A 200×150 unanchored `Top` layer asking for `OnDemand`: centred on a
/// 1920×1080 output at screen (860,465)-(1060,615).
pub(super) fn on_demand_panel() -> LayerConfigureProps {
    LayerConfigureProps {
        size: Some((200, 150)),
        kb_interactivity: Some(KeyboardInteractivity::OnDemand),
        layer: Some(Layer::Top),
        ..Default::default()
    }
}

/// Create a layer with `namespace` and make its initial commit with `props`,
/// without a buffer yet. Returns the client surface.
pub(super) fn create_layer(
    f: &mut Fixture,
    id: ClientId,
    namespace: &str,
    props: LayerConfigureProps,
) -> wayland_client::protocol::wl_surface::WlSurface {
    let created = f
        .client(id)
        .create_layer(None, props.layer.unwrap(), namespace);
    let surface = created.surface.clone();
    created.set_configure_props(props);
    created.commit();
    f.double_roundtrip(id);
    surface
}

/// Ack the newest configure and commit a buffer of its size.
pub(super) fn show(
    f: &mut Fixture,
    id: ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
) {
    let layer = f.client(id).layer(surface);
    let (w, h) = layer.configures_received.last().unwrap().1.size;
    layer.set_size(u16::try_from(w).unwrap(), u16::try_from(h).unwrap());
    layer.attach_new_buffer();
    layer.ack_last_and_commit();
    f.double_roundtrip(id);
}

/// Hide the layer by committing a null buffer, keeping its role.
pub(super) fn hide(
    f: &mut Fixture,
    id: ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
) {
    let layer = f.client(id).layer(surface);
    layer.attach_null();
    layer.commit();
    f.double_roundtrip(id);
}

/// The fresh initial commit a hidden layer makes before it shows again: its
/// whole state, no buffer. Does not wait for a configure to answer it.
fn recommit_hidden(
    f: &mut Fixture,
    id: ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
    props: LayerConfigureProps,
) {
    let layer = f.client(id).layer(surface);
    layer.set_configure_props(props);
    layer.commit();
    f.double_roundtrip(id);
}

/// The server surface of the one screen-space layer on the first output.
fn screen_layer_root(
    f: &mut Fixture,
) -> smithay::reexports::wayland_server::protocol::wl_surface::WlSurface {
    let output = f.state().space.outputs().next().cloned().unwrap();
    let map = smithay::desktop::layer_map_for_output(&output);
    assert_eq!(
        map.layers().count(),
        1,
        "test setup bug: the output must hold just the layer the test mapped"
    );
    map.layers().next().unwrap().wl_surface().clone()
}

/// A window "a" holding the keyboard. Returns its server surface.
pub(super) fn focused_window(
    f: &mut Fixture,
    id: ClientId,
) -> smithay::reexports::wayland_server::protocol::wl_surface::WlSurface {
    map_window(f, id, "a", (400, 300));
    let a = server_surface(&window_by_app_id(f, "a").unwrap());
    assert_eq!(
        keyboard_focus(f),
        Some(a.clone()),
        "test setup bug: the window must hold the keyboard"
    );
    a
}

#[test]
fn an_exclusive_layer_takes_the_keyboard_from_its_first_commit() {
    for layer in [Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        focused_window(&mut f, id);

        let props = drop_down(layer, KeyboardInteractivity::Exclusive);
        let surface = create_layer(&mut f, id, "drop-down", props);
        let root = screen_layer_root(&mut f);
        assert_eq!(
            keyboard_focus(&mut f),
            Some(root.clone()),
            "the {layer:?} layer takes the keyboard at its bufferless first commit"
        );

        show(&mut f, id, &surface);
        assert_eq!(
            keyboard_focus(&mut f),
            Some(root),
            "the {layer:?} layer keeps the keyboard once it shows"
        );
    }
}

#[test]
fn typing_before_an_exclusive_layers_first_buffer_reaches_the_layer() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let wid = f.add_client();
    let lid = f.add_client();
    focused_window(&mut f, wid);

    create_layer(
        &mut f,
        lid,
        "launcher",
        drop_down(Layer::Overlay, KeyboardInteractivity::Exclusive),
    );
    let a = vec![
        KeyboardEvent::Key {
            key: KEY_A,
            state: 1,
        },
        KeyboardEvent::Key {
            key: KEY_A,
            state: 0,
        },
    ];
    assert_eq!(
        type_a(&mut f, [wid, lid]),
        [vec![], a],
        "typing before the layer's first buffer must reach the layer and not the window"
    );
}

#[test]
fn an_exclusive_layer_role_recreated_on_its_surface_takes_the_keyboard_from_its_first_commit() {
    for hidden in [false, true] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        let a = focused_window(&mut f, id);
        let props = drop_down(Layer::Overlay, KeyboardInteractivity::Exclusive);
        let surface = create_layer(&mut f, id, "drop-down", props);
        show(&mut f, id, &surface);
        if hidden {
            hide(&mut f, id, &surface);
            assert_eq!(
                keyboard_focus(&mut f),
                Some(a),
                "test setup bug: the hidden layer must leave the window the keyboard"
            );
        }

        let layer = f
            .client(id)
            .recreate_layer(&surface, None, Layer::Overlay, "drop-down");
        layer.set_configure_props(props);
        layer.commit();
        f.double_roundtrip(id);
        assert_eq!(
            keyboard_focus(&mut f),
            Some(screen_layer_root(&mut f)),
            "the new role must take the keyboard at its bufferless first commit (old role hidden: {hidden})"
        );
    }
}

#[test]
fn an_exclusive_canvas_layer_takes_the_keyboard_from_its_first_commit() {
    let mut f = Fixture::with_config(config(DROP_DOWN_ON_CANVAS));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    focused_window(&mut f, id);

    let props = LayerConfigureProps {
        size: Some((400, 300)),
        kb_interactivity: Some(KeyboardInteractivity::Exclusive),
        layer: Some(Layer::Overlay),
        ..Default::default()
    };
    let surface = create_layer(&mut f, id, "drop-down", props);
    assert_eq!(
        f.state().canvas_layers.len(),
        1,
        "test setup bug: the rule must place the layer on the canvas"
    );
    let root = f.state().canvas_layers[0].surface.wl_surface().clone();
    assert_eq!(
        keyboard_focus(&mut f),
        Some(root.clone()),
        "the canvas layer takes the keyboard at its bufferless first commit"
    );

    show(&mut f, id, &surface);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(root),
        "the canvas layer keeps the keyboard once it shows"
    );
}

#[test]
fn a_never_mapped_exclusive_layer_under_a_fullscreen_window_leaves_it_the_keyboard() {
    for layer in [Layer::Top, Layer::Bottom, Layer::Background] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        let game = fullscreen_game(&mut f, id);

        create_layer(
            &mut f,
            id,
            "drop-down",
            drop_down(layer, KeyboardInteractivity::Exclusive),
        );
        assert_eq!(
            keyboard_focus(&mut f),
            Some(game),
            "the {layer:?} layer is hidden under the fullscreen window and takes nothing"
        );
    }
}

#[test]
fn a_never_mapped_exclusive_overlay_layer_takes_the_keyboard_over_a_fullscreen_window() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    fullscreen_game(&mut f, id);

    create_layer(
        &mut f,
        id,
        "drop-down",
        drop_down(Layer::Overlay, KeyboardInteractivity::Exclusive),
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(screen_layer_root(&mut f)),
        "the overlay layer is drawn over the fullscreen window and takes the keyboard"
    );
}

#[test]
fn a_never_mapped_exclusive_layer_takes_the_keyboard_only_once_the_session_unlocks() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    focused_window(&mut f, id);
    let locker = f.add_client();
    f.client(locker).lock_session();
    f.roundtrip(locker);
    let lock_surface = confirm_lock(&mut f, locker, &output);

    create_layer(
        &mut f,
        id,
        "drop-down",
        drop_down(Layer::Overlay, KeyboardInteractivity::Exclusive),
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(lock_surface),
        "the lock screen keeps the keyboard from a layer that has no buffer yet"
    );

    f.client(locker).unlock_session();
    f.double_roundtrip(locker);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(screen_layer_root(&mut f)),
        "the unlock hands the keyboard to the exclusive layer"
    );
}

#[test]
fn destroying_a_never_mapped_exclusive_layer_gives_the_keyboard_back_to_the_window() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = focused_window(&mut f, id);
    let props = drop_down(Layer::Overlay, KeyboardInteractivity::Exclusive);
    let surface = create_layer(&mut f, id, "drop-down", props);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(screen_layer_root(&mut f)),
        "test setup bug: the layer must hold the keyboard"
    );

    f.client(id).layer(&surface).layer_surface.destroy();
    f.double_roundtrip(id);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a.clone()),
        "destroying the role must hand the keyboard back to the window"
    );

    f.client(id).layer(&surface).surface.destroy();
    f.double_roundtrip(id);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "the window keeps the keyboard once the surface is gone too"
    );
}

#[test]
fn a_layer_switched_from_none_to_exclusive_before_its_first_buffer_takes_the_keyboard() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = focused_window(&mut f, id);
    let surface = create_layer(
        &mut f,
        id,
        "drop-down",
        drop_down(Layer::Overlay, KeyboardInteractivity::None),
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "test setup bug: a layer asking for no keyboard must leave it to the window"
    );

    set_interactivity(&mut f, id, &surface, KeyboardInteractivity::Exclusive);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(screen_layer_root(&mut f)),
        "the layer takes the keyboard once it asks for it exclusively"
    );
}

#[test]
fn an_on_demand_layer_mapping_under_a_never_mapped_exclusive_layer_claims_nothing() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = focused_window(&mut f, id);
    let launcher = create_layer(
        &mut f,
        id,
        "launcher",
        drop_down(Layer::Overlay, KeyboardInteractivity::Exclusive),
    );
    let launcher_root = layer_root(&mut f, "launcher");
    assert_eq!(
        keyboard_focus(&mut f),
        Some(launcher_root.clone()),
        "test setup bug: the launcher must hold the keyboard"
    );

    let panel = create_layer(&mut f, id, "panel", on_demand_panel());
    show(&mut f, id, &panel);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(launcher_root),
        "the on-demand layer must leave the launcher the keyboard"
    );

    f.client(id).layer(&launcher).layer_surface.destroy();
    f.double_roundtrip(id);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "with the launcher gone the keyboard must go to the window, not the panel"
    );
}

#[test]
fn a_never_mapped_exclusive_layers_client_disconnecting_gives_the_keyboard_back_to_the_window() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let wid = f.add_client();
    let lid = f.add_client();
    let a = focused_window(&mut f, wid);
    create_layer(
        &mut f,
        lid,
        "launcher",
        drop_down(Layer::Overlay, KeyboardInteractivity::Exclusive),
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(screen_layer_root(&mut f)),
        "test setup bug: the launcher must hold the keyboard"
    );

    f.kill_client(lid);
    f.pump(10);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "the keyboard must go back to the window when the launcher's client dies"
    );
}

/// On every layer, since an exclusive layer takes the keyboard on any of the
/// four and smithay's reset moves a hidden one to `Background`.
#[test]
fn a_hidden_exclusive_layer_leaves_the_keyboard_until_it_shows_again() {
    for layer in [Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        let a = focused_window(&mut f, id);

        let props = drop_down(layer, KeyboardInteractivity::Exclusive);
        let surface = create_layer(&mut f, id, "drop-down", props);
        show(&mut f, id, &surface);
        let root = screen_layer_root(&mut f);
        assert_eq!(
            keyboard_focus(&mut f),
            Some(root.clone()),
            "test setup bug: the shown {layer:?} layer must hold the keyboard"
        );

        hide(&mut f, id, &surface);
        assert_eq!(
            keyboard_focus(&mut f),
            Some(a.clone()),
            "hiding the {layer:?} layer must hand the keyboard back to the window"
        );

        recommit_hidden(&mut f, id, &surface, props);
        assert_eq!(
            keyboard_focus(&mut f),
            Some(a),
            "the {layer:?} layer's bufferless commit must not take the keyboard back"
        );

        show(&mut f, id, &surface);
        assert_eq!(
            keyboard_focus(&mut f),
            Some(root),
            "the {layer:?} layer takes the keyboard again once it shows"
        );
    }
}

#[test]
fn a_hidden_exclusive_canvas_layer_leaves_the_keyboard_until_it_shows_again() {
    let mut f = Fixture::with_config(config(DROP_DOWN_ON_CANVAS));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = focused_window(&mut f, id);

    let props = LayerConfigureProps {
        size: Some((400, 300)),
        kb_interactivity: Some(KeyboardInteractivity::Exclusive),
        layer: Some(Layer::Overlay),
        ..Default::default()
    };
    let surface = create_layer(&mut f, id, "drop-down", props);
    show(&mut f, id, &surface);
    assert_eq!(
        f.state().canvas_layers.len(),
        1,
        "test setup bug: the rule must place the layer on the canvas"
    );
    let root = f.state().canvas_layers[0].surface.wl_surface().clone();
    assert_eq!(
        keyboard_focus(&mut f),
        Some(root.clone()),
        "test setup bug: the shown canvas layer must hold the keyboard"
    );

    hide(&mut f, id, &surface);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a.clone()),
        "hiding the canvas layer must hand the keyboard back to the window"
    );

    recommit_hidden(&mut f, id, &surface, props);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "the canvas layer's bufferless commit must not take the keyboard back"
    );

    show(&mut f, id, &surface);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(root),
        "the canvas layer takes the keyboard again once it shows"
    );
}

/// Click the shown on-demand canvas layer `root` with the pointer resting on
/// it, then hide it and show it again. A canvas layer takes no keyboard as it
/// maps, so the click before the hide does not carry over: shown again, the
/// layer waits for a new click, as it did when it first mapped.
fn hide_and_show_a_clicked_on_demand_layer(
    f: &mut Fixture,
    id: ClientId,
    device: &FakeDevice,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
    root: smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    a: smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) {
    assert_eq!(
        pointer_focus(f),
        Some(root.clone()),
        "test setup bug: the pointer must rest on the layer"
    );
    press(f, device, BTN_LEFT);
    release(f, device, BTN_LEFT);
    assert_eq!(
        keyboard_focus(f),
        Some(root.clone()),
        "test setup bug: clicking the layer must grant it on-demand focus"
    );

    hide(f, id, surface);
    assert_eq!(
        keyboard_focus(f),
        Some(a.clone()),
        "hiding the layer must hand the keyboard back to the window"
    );

    recommit_hidden(f, id, surface, on_demand_panel());
    assert_eq!(
        keyboard_focus(f),
        Some(a.clone()),
        "the layer's bufferless commit must not take the keyboard back"
    );

    show(f, id, surface);
    assert_eq!(
        keyboard_focus(f),
        Some(a),
        "the click before the hide must not carry over to the shown layer"
    );

    press(f, device, BTN_LEFT);
    release(f, device, BTN_LEFT);
    assert_eq!(
        keyboard_focus(f),
        Some(root),
        "a new click gives the shown layer the keyboard"
    );
}

/// A screen layer drawn over the windows takes the keyboard every time it
/// shows, with no click: as it first maps and again after each hide.
#[test]
fn a_hidden_on_demand_layer_takes_the_keyboard_again_once_shown() {
    for layer in [Layer::Top, Layer::Overlay] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        let a = focused_window(&mut f, id);
        let props = LayerConfigureProps {
            layer: Some(layer),
            ..on_demand_panel()
        };

        let surface = create_layer(&mut f, id, "panel", props);
        show(&mut f, id, &surface);
        let root = screen_layer_root(&mut f);
        assert_eq!(
            keyboard_focus(&mut f),
            Some(root.clone()),
            "the {layer:?} layer takes the keyboard from the window as it maps"
        );

        hide(&mut f, id, &surface);
        assert_eq!(
            keyboard_focus(&mut f),
            Some(a.clone()),
            "hiding the {layer:?} layer must hand the keyboard back to the window"
        );

        recommit_hidden(&mut f, id, &surface, props);
        assert_eq!(
            keyboard_focus(&mut f),
            Some(a),
            "the {layer:?} layer's bufferless commit must not take the keyboard back"
        );

        show(&mut f, id, &surface);
        assert_eq!(
            keyboard_focus(&mut f),
            Some(root),
            "the {layer:?} layer takes the keyboard again as it shows"
        );
    }
}

#[test]
fn a_hidden_on_demand_canvas_layer_needs_a_new_click_once_shown_again() {
    // Off to the right of the window, which would take the click where the
    // two overlap.
    let mut f = Fixture::with_config(config(
        r#"
[[layer_rules]]
namespace = "panel"
position = [600, 0]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let device = FakeDevice::mouse();
    let a = focused_window(&mut f, id);

    let surface = create_layer(&mut f, id, "panel", on_demand_panel());
    show(&mut f, id, &surface);
    let canvas_layer = &f.state().canvas_layers[0];
    let root = canvas_layer.surface.wl_surface().clone();
    let centre = canvas_layer.position.unwrap().to_f64() + Point::from((100.0, 75.0));
    pointer_to(&mut f, &device, centre);

    hide_and_show_a_clicked_on_demand_layer(&mut f, id, &device, &surface, root, a);
}

/// Asked directly, the on-demand grant gives a hidden layer nothing: an
/// unmapped layer counts as asking for no keyboard. A press gets there when
/// one held on the layer as it hid keeps the pointer on it.
#[test]
fn a_hidden_on_demand_layer_is_not_granted_the_keyboard() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = focused_window(&mut f, id);

    let surface = create_layer(&mut f, id, "panel", on_demand_panel());
    show(&mut f, id, &surface);
    let root = screen_layer_root(&mut f);
    hide(&mut f, id, &surface);
    recommit_hidden(&mut f, id, &surface, on_demand_panel());

    f.state()
        .focus_layer_if_on_demand(Some(root), SERIAL_COUNTER.next_serial());
    assert!(
        f.state().on_demand_layer.is_none(),
        "a hidden layer must not be recorded as the on-demand layer"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "a hidden layer must not take the keyboard"
    );
}

#[test]
fn a_click_on_a_window_while_an_exclusive_layer_is_hidden_focuses_the_window() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let device = FakeDevice::mouse();
    let a = focused_window(&mut f, id);

    let props = drop_down(Layer::Overlay, KeyboardInteractivity::Exclusive);
    let surface = create_layer(&mut f, id, "drop-down", props);
    show(&mut f, id, &surface);
    hide(&mut f, id, &surface);
    recommit_hidden(&mut f, id, &surface, props);

    pointer_to_screen(&mut f, &device, Point::from((960.0, 600.0)));
    press(&mut f, &device, BTN_LEFT);
    release(&mut f, &device, BTN_LEFT);
    f.double_roundtrip(id);

    assert_eq!(
        pointer_focus(&mut f),
        Some(a.clone()),
        "the click must land on the window"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "a click on the window must give it the keyboard"
    );
}

/// Hide the shown layer `surface` and show it again: the hide is owed no
/// configure, and the fresh initial commit gets exactly one, of `expected`
/// size, whether or not it changed anything.
fn hide_and_show_counting_configures(
    f: &mut Fixture,
    id: ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
    props: LayerConfigureProps,
    expected: (u32, u32),
) {
    let layer = f.client(id).layer(surface);
    layer.configures_looked_at = layer.configures_received.len();

    hide(f, id, surface);
    assert_eq!(
        f.client(id).layer(surface).format_recent_configures(),
        "",
        "a hidden layer is owed no configure until its fresh initial commit"
    );

    recommit_hidden(f, id, surface, props);
    let sizes: Vec<_> = f
        .client(id)
        .layer(surface)
        .recent_configures()
        .map(|c| c.size)
        .collect();
    assert_eq!(
        sizes,
        [expected],
        "the fresh initial commit is answered by exactly one configure"
    );

    show(f, id, surface);
}

/// smithay's unmap reset keeps the layer and clears the rest of the pending
/// state, so a client that does not repeat it is still on the layer it had.
#[test]
fn a_layer_shown_again_without_resending_its_layer_is_back_on_the_same_layer() {
    use smithay::wayland::shell::wlr_layer::Layer as ServerLayer;

    for (layer, expected) in [
        (Layer::Overlay, ServerLayer::Overlay),
        (Layer::Top, ServerLayer::Top),
        (Layer::Bottom, ServerLayer::Bottom),
        (Layer::Background, ServerLayer::Background),
    ] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        let props = drop_down(layer, KeyboardInteractivity::None);
        let surface = create_layer(&mut f, id, "drop-down", props);
        show(&mut f, id, &surface);
        hide(&mut f, id, &surface);

        let without_layer = LayerConfigureProps {
            layer: None,
            ..props
        };
        recommit_hidden(&mut f, id, &surface, without_layer);
        show(&mut f, id, &surface);

        let output = f.state().space.outputs().next().cloned().unwrap();
        let map = smithay::desktop::layer_map_for_output(&output);
        assert_eq!(
            map.layers_on(expected).count(),
            1,
            "the {layer:?} layer must come back on {expected:?}"
        );
    }
}

#[test]
fn a_hidden_layer_is_configured_only_after_its_fresh_initial_commit() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let props = drop_down(Layer::Overlay, KeyboardInteractivity::Exclusive);
    let surface = create_layer(&mut f, id, "drop-down", props);
    show(&mut f, id, &surface);
    let root = screen_layer_root(&mut f);

    hide_and_show_counting_configures(&mut f, id, &surface, props, (1920, 400));
    assert_eq!(
        keyboard_focus(&mut f),
        Some(root),
        "the layer shows again on the configure it was sent"
    );
}

/// A canvas layer filling the output asks for the size it was configured
/// with before the hide, and still gets a configure for its fresh initial
/// commit.
#[test]
fn a_hidden_canvas_layer_filling_the_output_is_configured_again_when_it_shows() {
    let mut f = Fixture::with_config(config(DROP_DOWN_ON_CANVAS));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let props = LayerConfigureProps {
        size: Some((0, 0)),
        anchor: Some(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right),
        kb_interactivity: Some(KeyboardInteractivity::Exclusive),
        layer: Some(Layer::Overlay),
        ..Default::default()
    };
    let surface = create_layer(&mut f, id, "drop-down", props);
    show(&mut f, id, &surface);
    let root = f.state().canvas_layers[0].surface.wl_surface().clone();

    hide_and_show_counting_configures(&mut f, id, &surface, props, (1920, 1080));
    assert_eq!(
        keyboard_focus(&mut f),
        Some(root),
        "the canvas layer shows again on the configure it was sent"
    );
}

#[test]
fn a_hidden_fixed_size_canvas_layer_is_configured_only_after_its_fresh_initial_commit() {
    let mut f = Fixture::with_config(config(DROP_DOWN_ON_CANVAS));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let props = LayerConfigureProps {
        size: Some((200, 150)),
        kb_interactivity: Some(KeyboardInteractivity::Exclusive),
        layer: Some(Layer::Overlay),
        ..Default::default()
    };
    let surface = create_layer(&mut f, id, "drop-down", props);
    show(&mut f, id, &surface);
    let root = f.state().canvas_layers[0].surface.wl_surface().clone();

    hide_and_show_counting_configures(&mut f, id, &surface, props, (200, 150));
    assert_eq!(
        keyboard_focus(&mut f),
        Some(root),
        "the canvas layer shows again on the configure it was sent"
    );
}
