//! A layer surface asking for `OnDemand` keyboard interactivity takes the
//! keyboard as it maps, the way a click on it would, so a launcher takes typing
//! as it shows. Only a screen layer drawn over the windows does, and only when
//! the user can see it and no exclusive layer or higher claim outranks it; every
//! other layer still waits for a click.

use driftwm::config::BTN_LEFT;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Point, SERIAL_COUNTER};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::KeyboardInteractivity;

use crate::state::FocusTarget;

use super::client::{ClientId, LayerConfigureProps, PopupProps};
use super::input_backend::{FakeDevice, click};
use super::layer_hide_focus::{
    create_layer, drop_down, focused_window, hide, on_demand_panel, show,
};
use super::layer_popup_focus::{
    TwoOutputs, click_at, fullscreen_game, set_interactivity, two_outputs,
};
use super::session_lock::confirm_lock;
use super::{
    Fixture, config, keyboard_focus, map_layer_popup_with, map_window, pointer_focus,
    server_surface, window_by_app_id,
};

/// The 200×150 on-demand panel, on `layer`.
fn on_demand_on(layer: Layer) -> LayerConfigureProps {
    LayerConfigureProps {
        layer: Some(layer),
        ..on_demand_panel()
    }
}

/// Create a layer with `namespace` and `props` and show it. Returns the client
/// surface.
fn map_layer(
    f: &mut Fixture,
    id: ClientId,
    namespace: &str,
    props: LayerConfigureProps,
) -> wayland_client::protocol::wl_surface::WlSurface {
    let surface = create_layer(f, id, namespace, props);
    show(f, id, &surface);
    surface
}

/// [`map_layer`] on `output`.
fn map_layer_on_output(
    f: &mut Fixture,
    id: ClientId,
    output: &wayland_client::protocol::wl_output::WlOutput,
    namespace: &str,
    props: LayerConfigureProps,
) -> wayland_client::protocol::wl_surface::WlSurface {
    let created = f
        .client(id)
        .create_layer(Some(output), props.layer.unwrap(), namespace);
    let surface = created.surface.clone();
    created.set_configure_props(props);
    created.commit();
    f.double_roundtrip(id);
    show(f, id, &surface);
    surface
}

/// The server surface of the screen layer with `namespace`.
fn layer_root(f: &mut Fixture, namespace: &str) -> WlSurface {
    f.state()
        .space
        .outputs()
        .find_map(|output| {
            smithay::desktop::layer_map_for_output(output)
                .layers()
                .find(|l| l.namespace() == namespace)
                .map(|l| l.wl_surface().clone())
        })
        .expect("test setup bug: no screen layer has that namespace")
}

/// Wallpapers and desktop widgets live under the windows and keep taking the
/// keyboard only from a click.
#[test]
fn an_on_demand_layer_under_the_windows_takes_no_keyboard_as_it_maps() {
    for layer in [Layer::Bottom, Layer::Background] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        let a = focused_window(&mut f, id);

        map_layer(&mut f, id, "panel", on_demand_on(layer));
        assert_eq!(
            keyboard_focus(&mut f),
            Some(a),
            "the {layer:?} layer must leave the window the keyboard"
        );
    }
}

/// A layer a rule places on the canvas, often off screen, keeps taking the
/// keyboard only from a click.
#[test]
fn an_on_demand_canvas_layer_takes_no_keyboard_as_it_maps() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "panel"
position = [600, 0]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = focused_window(&mut f, id);

    map_layer(&mut f, id, "panel", on_demand_on(Layer::Top));
    assert_eq!(
        f.state().canvas_layers.len(),
        1,
        "test setup bug: the rule must place the layer on the canvas"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "the canvas layer must leave the window the keyboard"
    );
}

/// A layer that maps behind the lock screen is not handed the keyboard by the
/// unlock.
#[test]
fn an_on_demand_layer_mapped_while_locked_leaves_the_window_the_keyboard_at_unlock() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = focused_window(&mut f, id);
    let locker = f.add_client();
    f.client(locker).lock_session();
    f.roundtrip(locker);
    confirm_lock(&mut f, locker, &output);

    map_layer(&mut f, id, "panel", on_demand_on(Layer::Top));
    f.client(locker).unlock_session();
    f.double_roundtrip(locker);

    assert!(
        !f.state().session_lock.is_locked(),
        "test setup bug: the session must be unlocked"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "the unlock must give the keyboard back to the window"
    );
}

/// A fullscreen window hides every layer of its output but `Overlay`: a `Top`
/// layer mapping under it takes no keyboard, and the fullscreen ending does
/// not hand it one.
#[test]
fn an_on_demand_top_layer_mapped_under_a_fullscreen_window_leaves_it_the_keyboard() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = focused_window(&mut f, id);
    let window = window_by_app_id(&mut f, "a").unwrap();
    f.state().enter_fullscreen(&window, Some(output.clone()));
    assert!(
        f.state().is_window_fullscreen(&window),
        "test setup bug: the window must be fullscreen"
    );

    map_layer(&mut f, id, "panel", on_demand_on(Layer::Top));
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a.clone()),
        "the hidden layer must leave the fullscreen window the keyboard"
    );

    f.state().exit_fullscreen_on(&output);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "uncovering the layer must not hand it the keyboard"
    );
}

#[test]
fn an_on_demand_overlay_layer_mapped_over_a_fullscreen_window_takes_the_keyboard() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    focused_window(&mut f, id);
    let window = window_by_app_id(&mut f, "a").unwrap();
    f.state().enter_fullscreen(&window, Some(output));

    map_layer(&mut f, id, "panel", on_demand_on(Layer::Overlay));
    assert_eq!(
        keyboard_focus(&mut f),
        Some(layer_root(&mut f, "panel")),
        "the overlay layer is drawn over the fullscreen window and takes the keyboard"
    );
}

/// A layer taking the keyboard as it maps leaves the window its focus intent,
/// so a click on the fullscreen window has to take the keyboard back from the
/// layer though the window is already the one focused.
#[test]
fn a_click_on_a_fullscreen_window_takes_the_keyboard_back_from_an_overlay_layer() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let wid = f.add_client();
    let lid = f.add_client();
    let device = FakeDevice::mouse();
    let game = fullscreen_game(&mut f, wid);
    assert!(
        f.state().is_output_fullscreen(&output),
        "test setup bug: the output must show the fullscreen window"
    );
    map_layer(&mut f, lid, "panel", on_demand_on(Layer::Overlay));
    assert_eq!(
        keyboard_focus(&mut f),
        Some(layer_root(&mut f, "panel")),
        "test setup bug: the overlay layer must take the keyboard as it maps"
    );

    click_at(&mut f, &device, (300.0, 800.0));
    assert_eq!(
        pointer_focus(&mut f),
        Some(game.clone()),
        "test setup bug: the click must land on the fullscreen window"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(game),
        "a click on the fullscreen window must take the keyboard back"
    );
}

/// The same with the layer on another output, where a `Top` layer is not
/// hidden by the fullscreen window.
#[test]
fn a_click_on_a_fullscreen_window_takes_the_keyboard_back_from_a_layer_on_another_output() {
    let TwoOutputs {
        mut f,
        fullscreen,
        clear,
        bar_client,
        game,
    } = two_outputs();
    let device = FakeDevice::mouse();
    let clear_wl = f.client(bar_client).output(&clear.name());
    map_layer_on_output(
        &mut f,
        bar_client,
        &clear_wl,
        "panel",
        on_demand_on(Layer::Top),
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(layer_root(&mut f, "panel")),
        "test setup bug: the layer must take the keyboard as it maps"
    );

    f.state().focused_output = Some(fullscreen);
    click_at(&mut f, &device, (300.0, 800.0));
    assert_eq!(
        pointer_focus(&mut f),
        Some(game.clone()),
        "test setup bug: the click must land on the fullscreen window"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(game),
        "a click on the fullscreen window must take the keyboard back"
    );
}

/// A click on the layer holding the keyboard over a fullscreen window leaves
/// it the keyboard, also once a click on another output took the window's
/// focus.
#[test]
fn a_click_on_an_overlay_layer_holding_the_keyboard_over_a_fullscreen_window_keeps_it() {
    let TwoOutputs {
        mut f,
        fullscreen,
        clear,
        bar_client,
        ..
    } = two_outputs();
    let device = FakeDevice::mouse();
    f.state().focused_output = Some(clear);
    click_at(&mut f, &device, (300.0, 800.0));
    assert_eq!(
        keyboard_focus(&mut f),
        None,
        "test setup bug: a click on the other output's bare canvas must unfocus the window"
    );
    let fullscreen_wl = f.client(bar_client).output(&fullscreen.name());
    map_layer_on_output(
        &mut f,
        bar_client,
        &fullscreen_wl,
        "panel",
        on_demand_on(Layer::Overlay),
    );
    let panel = layer_root(&mut f, "panel");
    assert_eq!(
        keyboard_focus(&mut f),
        Some(panel.clone()),
        "test setup bug: the overlay layer must take the keyboard as it maps"
    );

    f.state().focused_output = Some(fullscreen);
    click_at(&mut f, &device, (960.0, 540.0));
    assert_eq!(
        pointer_focus(&mut f),
        Some(panel.clone()),
        "test setup bug: the click must land on the layer"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(panel),
        "a click on the layer holding the keyboard must leave it there"
    );
}

/// A layer that maps while an exclusive layer holds the keyboard claims
/// nothing, so when the exclusive layer goes the keyboard is the window's.
#[test]
fn an_on_demand_layer_mapped_under_an_exclusive_layer_claims_nothing() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = focused_window(&mut f, id);
    let exclusive = map_layer(
        &mut f,
        id,
        "drop-down",
        drop_down(Layer::Overlay, KeyboardInteractivity::Exclusive),
    );
    let exclusive_root = layer_root(&mut f, "drop-down");
    assert_eq!(
        keyboard_focus(&mut f),
        Some(exclusive_root.clone()),
        "test setup bug: the exclusive layer must hold the keyboard"
    );

    map_layer(&mut f, id, "panel", on_demand_on(Layer::Top));
    assert_eq!(
        keyboard_focus(&mut f),
        Some(exclusive_root),
        "the exclusive layer keeps the keyboard"
    );

    hide(&mut f, id, &exclusive);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "with the exclusive layer gone the keyboard must go to the window"
    );
}

#[test]
fn a_top_layer_mapping_leaves_the_keyboard_to_an_overlay_layer_holding_it() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    focused_window(&mut f, id);

    map_layer(&mut f, id, "launcher", on_demand_on(Layer::Overlay));
    let launcher = layer_root(&mut f, "launcher");
    assert_eq!(
        keyboard_focus(&mut f),
        Some(launcher.clone()),
        "test setup bug: the overlay layer must hold the keyboard"
    );

    map_layer(&mut f, id, "panel", on_demand_on(Layer::Top));
    assert_eq!(
        keyboard_focus(&mut f),
        Some(launcher),
        "a layer mapping under the one holding the keyboard must leave it there"
    );
}

#[test]
fn an_overlay_layer_mapping_takes_the_keyboard_from_a_top_layer_holding_it() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    focused_window(&mut f, id);

    map_layer(&mut f, id, "panel", on_demand_on(Layer::Top));
    let panel = layer_root(&mut f, "panel");
    assert_eq!(
        keyboard_focus(&mut f),
        Some(panel),
        "test setup bug: the top layer must hold the keyboard"
    );

    map_layer(&mut f, id, "launcher", on_demand_on(Layer::Overlay));
    assert_eq!(
        keyboard_focus(&mut f),
        Some(layer_root(&mut f, "launcher")),
        "a layer mapping over the one holding the keyboard takes it"
    );
}

/// A canvas layer is drawn among the windows whatever layer it asked for, so
/// the keyboard it holds goes to a screen layer mapping over the windows.
#[test]
fn a_top_layer_mapping_takes_the_keyboard_from_a_canvas_layer_that_asked_for_overlay() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "widget"
position = [600, 0]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    focused_window(&mut f, id);
    map_layer(&mut f, id, "widget", on_demand_on(Layer::Overlay));
    assert_eq!(
        f.state().canvas_layers.len(),
        1,
        "test setup bug: the rule must place the layer on the canvas"
    );
    let canvas_layer = &f.state().canvas_layers[0];
    let widget = canvas_layer.surface.wl_surface().clone();
    let centre = canvas_layer.position.unwrap().to_f64() + Point::from((100.0, 75.0));
    click(&mut f, &FakeDevice::mouse(), centre, BTN_LEFT);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(widget),
        "test setup bug: the click must give the canvas layer the keyboard"
    );

    map_layer(&mut f, id, "panel", on_demand_on(Layer::Top));
    assert_eq!(
        keyboard_focus(&mut f),
        Some(layer_root(&mut f, "panel")),
        "a top layer mapping must take the keyboard from a canvas layer"
    );
}

/// A layer that asks for no keyboard gives its claim up: asking for `OnDemand`
/// again, still shown, takes a click as for any layer that did not just map.
#[test]
fn an_on_demand_layer_switched_to_none_and_back_does_not_take_the_keyboard_back() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = focused_window(&mut f, id);
    let surface = map_layer(&mut f, id, "panel", on_demand_on(Layer::Top));
    let root = layer_root(&mut f, "panel");
    assert_eq!(
        keyboard_focus(&mut f),
        Some(root),
        "test setup bug: the layer must take the keyboard as it maps"
    );

    set_interactivity(&mut f, id, &surface, KeyboardInteractivity::None);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a.clone()),
        "a layer asking for no keyboard must hand it back to the window"
    );

    set_interactivity(&mut f, id, &surface, KeyboardInteractivity::OnDemand);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "asking for it again without a click must not take it back"
    );
}

/// Stepping up to `Exclusive` and back down keeps the claim: the layer holds
/// the keyboard throughout.
#[test]
fn an_on_demand_layer_switched_to_exclusive_and_back_keeps_the_keyboard() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    focused_window(&mut f, id);
    let surface = map_layer(&mut f, id, "panel", on_demand_on(Layer::Top));
    let root = layer_root(&mut f, "panel");

    set_interactivity(&mut f, id, &surface, KeyboardInteractivity::Exclusive);
    set_interactivity(&mut f, id, &surface, KeyboardInteractivity::OnDemand);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(root),
        "the layer stepping back down to on-demand must keep the keyboard"
    );
}

/// A popup opening on a shown layer is no map of the layer: it does not take
/// back a keyboard the window was given since.
#[test]
fn a_popup_opening_on_a_shown_on_demand_layer_does_not_take_the_keyboard() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = focused_window(&mut f, id);
    let surface = map_layer(&mut f, id, "panel", on_demand_on(Layer::Top));
    f.state()
        .set_window_focus(Some(FocusTarget(a.clone())), SERIAL_COUNTER.next_serial());
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a.clone()),
        "test setup bug: the window must hold the keyboard again"
    );

    map_layer_popup_with(&mut f, id, &surface, PopupProps::default());
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "the popup's commits must not read as the layer mapping"
    );
}

/// A window that focuses as it opens takes the keyboard from a layer that took
/// it as it mapped.
#[test]
fn a_window_opening_after_an_on_demand_layer_mapped_takes_the_keyboard() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    focused_window(&mut f, id);
    map_layer(&mut f, id, "panel", on_demand_on(Layer::Top));
    let root = layer_root(&mut f, "panel");
    assert_eq!(
        keyboard_focus(&mut f),
        Some(root),
        "test setup bug: the layer must take the keyboard as it maps"
    );

    map_window(&mut f, id, "b", (400, 300));
    let b = server_surface(&window_by_app_id(&mut f, "b").unwrap());
    assert_eq!(
        keyboard_focus(&mut f),
        Some(b),
        "the opening window must take the keyboard"
    );
}
