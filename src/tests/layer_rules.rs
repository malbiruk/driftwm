//! What `[[layer_rules]]` do to the surfaces they match: which one takes which
//! place on the canvas, and which of two that overlap is on top. The look they give
//! is in the pixel tests.

use driftwm::config::BTN_LEFT;
use smithay::utils::Point;

use super::input_backend::{FakeDevice, pointer_to_screen, press, release};
use super::{Fixture, config, map_top_layer, park_view};
use crate::ipc::state_info;

#[test]
fn a_window_rule_leaves_a_panel_of_that_name_on_the_screen() {
    let mut f = Fixture::with_config(config(
        "[[window_rules]]\napp_id = \"panel\"\nposition = [0, 0]\n",
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_top_layer(&mut f, id, "panel", (400, 300), None);

    let state = state_info(f.state());
    assert_eq!(state.layers, ["panel"]);
    assert!(state.canvas_layers.is_empty());
}

/// The shared rule stands first, so a count over all rules would be off by one.
/// The size in the state is the frame's, with the border twice.
#[test]
fn surfaces_of_one_name_take_the_positions_in_turn_and_the_next_one_stays_on_the_screen() {
    let mut f = Fixture::with_config(config(
        r#"
[[layer_rules]]
namespace = "bar"
border_width = 1

[[layer_rules]]
namespace = "bar"
position = [-500, 0]
border_width = 10

[[layer_rules]]
namespace = "bar"
position = [500, 0]
border_width = 20
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let mut seen = Vec::new();
    for _ in 0..3 {
        map_top_layer(&mut f, id, "bar", (300, 40), None);
        let state = state_info(f.state());
        let on_canvas: Vec<_> = state
            .canvas_layers
            .iter()
            .map(|layer| (layer.position, layer.size))
            .collect();
        seen.push((on_canvas, state.layers.len()));
    }

    let first = ([-500, 0], [320, 60]);
    let second = ([500, 0], [340, 80]);
    assert_eq!(
        seen,
        [
            (vec![first], 0),
            (vec![first, second], 0),
            (vec![first, second], 1),
        ]
    );
}

/// Map the surfaces `older` and `newer`, in this order and at one place, and click
/// where both are. The name of the one that gets it.
fn clicked(rules: &str) -> &'static str {
    let mut f = Fixture::with_config(config(rules));
    f.add_output(1, (1920, 1080));
    let clients = ["older", "newer"].map(|name| {
        let id = f.add_client();
        map_top_layer(&mut f, id, name, (400, 300), None);
        (name, id)
    });
    park_view(&mut f, Point::from((-960.0, -540.0)), 1.0);

    let mouse = FakeDevice::mouse();
    pointer_to_screen(&mut f, &mouse, Point::from((960.0, 540.0)));
    press(&mut f, &mouse, BTN_LEFT);
    release(&mut f, &mouse, BTN_LEFT);

    let mut hit = Vec::new();
    for (name, id) in clients {
        f.double_roundtrip(id);
        if !f.client(id).state.pointer_buttons.is_empty() {
            hit.push(name);
        }
    }
    assert_eq!(hit.len(), 1, "one surface gets the click, got {hit:?}");
    hit[0]
}

#[test]
fn a_layer_order_lifts_the_older_surface_on_the_screen() {
    assert_eq!(
        clicked(""),
        "newer",
        "without an order the newest is on top"
    );
    assert_eq!(
        clicked("[[layer_rules]]\nnamespace = \"older\"\nlayer_order = 1\n"),
        "older"
    );
}

#[test]
fn a_layer_order_lifts_the_newer_surface_on_the_canvas() {
    let on_canvas = "[[layer_rules]]\nnamespace = \"*\"\nposition = [0, 0]\n";
    assert_eq!(
        clicked(on_canvas),
        "older",
        "without an order the first one to open is on top"
    );
    assert_eq!(
        clicked(&format!(
            "{on_canvas}\n[[layer_rules]]\nnamespace = \"newer\"\nlayer_order = 1\n"
        )),
        "newer"
    );
}
