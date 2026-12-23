//! A layer surface asking for `OnDemand` keyboard interactivity takes the
//! keyboard as it maps, the way a click on it would, so a launcher takes typing
//! as it shows. Only a screen layer drawn over the windows does, and only when
//! the user can see it and no exclusive layer or higher claim outranks it; every
//! other layer still waits for a click.

use driftwm::config::{BTN_LEFT, BTN_RIGHT};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Point, SERIAL_COUNTER};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::KeyboardInteractivity;

use crate::state::{FocusTarget, layer_is_mapped};

use super::client::{ClientId, KeyboardEvent, LayerConfigureProps, PopupProps};
use super::input_backend::{FakeDevice, click, key_press, key_release, pointer_to_screen, press};
use super::layer_hide_focus::{
    create_layer, drop_down, focused_window, hide, on_demand_panel, show,
};
use super::layer_popup_focus::{
    TwoOutputs, click_at, fullscreen_game, open_window_menu, set_interactivity, two_outputs,
    window_at_600_400,
};
use super::session_lock::confirm_lock;
use super::{
    Fixture, adopt_last_configure, config, keyboard_focus, map_layer_popup_with, map_window,
    pointer_focus, server_surface, tick_until_settled, window_by_app_id,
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

/// The screen layer with `namespace`.
fn screen_layer(f: &mut Fixture, namespace: &str) -> smithay::desktop::LayerSurface {
    f.state()
        .space
        .outputs()
        .find_map(|output| {
            smithay::desktop::layer_map_for_output(output)
                .layers()
                .find(|l| l.namespace() == namespace)
                .cloned()
        })
        .expect("test setup bug: no screen layer has that namespace")
}

/// The server surface of the screen layer with `namespace`.
pub(super) fn layer_root(f: &mut Fixture, namespace: &str) -> WlSurface {
    screen_layer(f, namespace).wl_surface().clone()
}

/// For a test asserting a layer takes nothing: a hidden one never does, so
/// the assert would prove nothing.
fn assert_layer_mapped(f: &mut Fixture, namespace: &str) {
    assert!(
        layer_is_mapped(&screen_layer(f, namespace)),
        "test setup bug: the {namespace} layer must be mapped"
    );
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
        assert_layer_mapped(&mut f, "panel");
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
[[layer_rules]]
namespace = "panel"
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
    assert!(
        layer_is_mapped(&f.state().canvas_layers[0].surface),
        "test setup bug: the canvas layer must be mapped"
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
    assert!(
        f.state().session_lock.is_locked(),
        "test setup bug: the layer must map while the session is locked"
    );
    assert_layer_mapped(&mut f, "panel");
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
    assert_layer_mapped(&mut f, "panel");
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
    assert!(
        f.state().is_window_fullscreen(&window),
        "test setup bug: the window must be fullscreen"
    );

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

/// Over a fullscreen window as anywhere else, a click gives an `OnDemand`
/// layer the keyboard.
#[test]
fn a_click_on_an_on_demand_overlay_layer_over_a_fullscreen_window_takes_the_keyboard() {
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
    let panel = layer_root(&mut f, "panel");
    f.state().set_window_focus(
        Some(FocusTarget(game.clone())),
        SERIAL_COUNTER.next_serial(),
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(game),
        "test setup bug: the fullscreen window must hold the keyboard again"
    );

    click_at(&mut f, &device, (960.0, 540.0));
    assert_eq!(
        pointer_focus(&mut f),
        Some(panel.clone()),
        "test setup bug: the click must land on the layer"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(panel),
        "a click on the on-demand layer must give it the keyboard"
    );
}

/// A click on a layer that takes no keyboard, an on-screen display say, is a
/// click elsewhere for the layer holding the keyboard, fullscreen or not.
#[test]
fn a_click_on_a_none_overlay_over_a_fullscreen_window_drops_a_claim_held_elsewhere() {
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
        "test setup bug: the on-demand layer must take the keyboard as it maps"
    );
    // Screen y 0-400, clear of the panel at y 465-615.
    map_layer(
        &mut f,
        lid,
        "osd",
        drop_down(Layer::Overlay, KeyboardInteractivity::None),
    );

    click_at(&mut f, &device, (300.0, 200.0));
    assert_eq!(
        pointer_focus(&mut f),
        Some(layer_root(&mut f, "osd")),
        "test setup bug: the click must land on the layer taking no keyboard"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(game),
        "the click must take the keyboard from the on-demand layer"
    );
}

/// A click on a notification over a fullscreen game gives the game the
/// keyboard, so typing goes to the game and not a window on another output.
#[test]
fn a_click_on_a_none_overlay_over_a_fullscreen_window_takes_the_keyboard_from_another_output() {
    let TwoOutputs {
        mut f,
        fullscreen,
        clear,
        bar_client,
        game,
    } = two_outputs();
    let device = FakeDevice::mouse();
    let chat_client = f.add_client();
    f.state().focused_output = Some(clear);
    let (_, chat) = window_at_600_400(&mut f, chat_client, "chat");
    click_at(&mut f, &device, (800.0, 550.0));
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&chat)),
        "test setup bug: a click on the other output's window must give it the keyboard"
    );
    let fullscreen_wl = f.client(bar_client).output(&fullscreen.name());
    map_layer_on_output(
        &mut f,
        bar_client,
        &fullscreen_wl,
        "osd",
        drop_down(Layer::Overlay, KeyboardInteractivity::None),
    );
    assert!(
        f.state().is_output_fullscreen(&fullscreen),
        "test setup bug: the first output must still show the fullscreen window"
    );

    f.state().focused_output = Some(fullscreen);
    click_at(&mut f, &device, (300.0, 200.0));
    assert_eq!(
        pointer_focus(&mut f),
        Some(layer_root(&mut f, "osd")),
        "test setup bug: the click must land on the layer taking no keyboard"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(game),
        "a click on a layer taking no keyboard over the fullscreen window must give it the keyboard"
    );
}

/// A press held on a `Top` layer keeps the pointer on it after a window goes
/// fullscreen over it, so a second press elsewhere still finds that layer
/// under the pointer. The hidden layer gets no keyboard from it, and the press
/// still drops a claim held elsewhere.
#[test]
fn a_press_while_a_press_is_held_on_a_layer_a_fullscreen_window_hides_gives_it_no_keyboard() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let wid = f.add_client();
    let lid = f.add_client();
    let device = FakeDevice::mouse();
    let game_surface = map_window(&mut f, wid, "game", (800, 600));
    let game = server_surface(&window_by_app_id(&mut f, "game").unwrap());
    // Screen y 0-400, clear of the panels at y 465-615.
    map_layer(
        &mut f,
        lid,
        "osd",
        drop_down(Layer::Overlay, KeyboardInteractivity::None),
    );
    map_layer(&mut f, lid, "panel", on_demand_panel());
    let panel = layer_root(&mut f, "panel");

    pointer_to_screen(&mut f, &device, Point::from((960.0, 540.0)));
    press(&mut f, &device, BTN_LEFT);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(panel.clone()),
        "test setup bug: the press must leave the layer the keyboard"
    );
    f.client(wid).window(&game_surface).set_fullscreen(None);
    f.double_roundtrip(wid);
    adopt_last_configure(&mut f, wid, &game_surface);
    tick_until_settled(&mut f);
    assert!(
        f.state().is_output_fullscreen(&output) && f.state().layer_hidden_by_fullscreen(&panel),
        "test setup bug: the fullscreen window must hide the layer"
    );
    map_layer(&mut f, lid, "launcher", on_demand_on(Layer::Overlay));
    assert_eq!(
        keyboard_focus(&mut f),
        Some(layer_root(&mut f, "launcher")),
        "test setup bug: the overlay layer must take the keyboard as it maps"
    );

    pointer_to_screen(&mut f, &device, Point::from((300.0, 200.0)));
    assert!(
        f.state().pointer_over.is_layer() && pointer_focus(&mut f) == Some(panel.clone()),
        "test setup bug: over the overlay, the held press must keep the pointer on the hidden layer"
    );
    press(&mut f, &device, BTN_RIGHT);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(game),
        "the press must give the hidden layer nothing and drop the overlay's claim"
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
    assert_layer_mapped(&mut f, "panel");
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
    assert_layer_mapped(&mut f, "panel");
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
[[layer_rules]]
namespace = "widget"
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

/// evdev code of A, which nothing binds.
pub(super) const KEY_A: u32 = 30;

/// Press and release A, and return the key events each of `ids` got.
pub(super) fn type_a(f: &mut Fixture, ids: [ClientId; 2]) -> [Vec<KeyboardEvent>; 2] {
    for id in ids {
        f.client(id).drain_keyboard_events();
    }
    key_press(f, KEY_A);
    key_release(f, KEY_A);
    ids.map(|id| {
        f.roundtrip(id);
        f.client(id)
            .drain_keyboard_events()
            .into_iter()
            .filter(|e| matches!(e, KeyboardEvent::Key { .. }))
            .collect()
    })
}

/// Typing goes where the keyboard went: to the layer from its map on, and to
/// the window again once the layer hides.
#[test]
fn typing_reaches_an_on_demand_layer_from_its_map_and_the_window_after_its_hide() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let wid = f.add_client();
    let lid = f.add_client();
    focused_window(&mut f, wid);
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

    let surface = map_layer(&mut f, lid, "panel", on_demand_on(Layer::Top));
    assert_eq!(
        type_a(&mut f, [wid, lid]),
        [vec![], a.clone()],
        "with the layer shown, typing must reach the layer and not the window"
    );

    hide(&mut f, lid, &surface);
    assert_eq!(
        type_a(&mut f, [wid, lid]),
        [a, vec![]],
        "with the layer hidden, typing must reach the window and not the layer"
    );
}

#[test]
fn the_last_of_two_on_demand_layers_on_one_level_to_map_takes_the_keyboard() {
    for layer in [Layer::Top, Layer::Overlay] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        focused_window(&mut f, id);
        map_layer(&mut f, id, "first", on_demand_on(layer));
        assert_eq!(
            keyboard_focus(&mut f),
            Some(layer_root(&mut f, "first")),
            "test setup bug: the first {layer:?} layer must take the keyboard as it maps"
        );

        map_layer(&mut f, id, "second", on_demand_on(layer));
        assert_eq!(
            keyboard_focus(&mut f),
            Some(layer_root(&mut f, "second")),
            "the second {layer:?} layer must take the keyboard as it maps"
        );
    }
}

/// A layer role destroyed and taken anew on the same surface starts unmapped:
/// its bufferless first commit takes nothing, and its first buffer is a map.
#[test]
fn a_layer_role_recreated_on_its_surface_takes_the_keyboard_once_shown() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = focused_window(&mut f, id);
    let props = on_demand_on(Layer::Top);
    let surface = map_layer(&mut f, id, "panel", props);
    f.state()
        .set_window_focus(Some(FocusTarget(a.clone())), SERIAL_COUNTER.next_serial());
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a.clone()),
        "test setup bug: the window must hold the keyboard again"
    );

    let layer = f
        .client(id)
        .recreate_layer(&surface, None, Layer::Top, "panel");
    layer.set_configure_props(props);
    layer.commit();
    f.double_roundtrip(id);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(a),
        "the new role's bufferless commit must not take the keyboard"
    );

    show(&mut f, id, &surface);
    assert_eq!(
        keyboard_focus(&mut f),
        Some(layer_root(&mut f, "panel")),
        "the new role takes the keyboard as it shows"
    );
}

/// A fullscreen window hides the layers of its own output only: a `Top` layer
/// mapping on another output takes the keyboard, one mapping on the window's
/// output does not.
#[test]
fn a_top_layer_takes_the_keyboard_as_it_maps_only_off_the_fullscreen_windows_output() {
    for on_fullscreen_output in [false, true] {
        let TwoOutputs {
            mut f,
            fullscreen,
            clear,
            bar_client,
            game,
        } = two_outputs();
        let output = if on_fullscreen_output {
            fullscreen
        } else {
            clear
        };
        let wl_output = f.client(bar_client).output(&output.name());
        map_layer_on_output(
            &mut f,
            bar_client,
            &wl_output,
            "panel",
            on_demand_on(Layer::Top),
        );
        assert_eq!(
            smithay::desktop::layer_map_for_output(&output)
                .layers()
                .count(),
            1,
            "test setup bug: the layer must map on the output it asked for"
        );
        assert_layer_mapped(&mut f, "panel");

        let (expected, why) = if on_fullscreen_output {
            (
                game,
                "a layer under the fullscreen window must leave it the keyboard",
            )
        } else {
            (
                layer_root(&mut f, "panel"),
                "a layer on another output than the fullscreen window must take the keyboard",
            )
        };
        assert_eq!(keyboard_focus(&mut f), Some(expected), "{why}");
    }
}

/// A layer taking the keyboard as it maps closes a window's menu that held the
/// keyboard, and nothing of the menu's grab is left behind.
#[test]
fn an_on_demand_layer_mapping_closes_a_windows_menu() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let wid = f.add_client();
    let lid = f.add_client();
    let (surface, _) = window_at_600_400(&mut f, wid, "app");
    let menu = open_window_menu(&mut f, wid, &surface);

    map_layer(&mut f, lid, "panel", on_demand_on(Layer::Top));
    f.roundtrip(wid);
    assert!(
        f.client(wid).popup(&menu).popup_done,
        "the layer taking the keyboard must close the menu"
    );
    assert!(
        f.state().popup_grab.is_none(),
        "the menu's grab must end with it"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(layer_root(&mut f, "panel")),
        "the layer must take the keyboard"
    );

    f.dispatch();
    assert!(
        !f.state().seat.get_pointer().unwrap().is_grabbed(),
        "the menu's pointer grab must end too"
    );

    f.client(wid).popup(&menu).destroy();
    f.double_roundtrip(wid);
}
