//! What `[[layer_rules]]` do to the surfaces they match: which one takes which
//! place on the canvas, which of two that overlap is on top, and what a reload
//! changes. Also the message about a window rule that is written for a panel. The
//! look of a surface is in the pixel tests.

use driftwm::config::BTN_LEFT;
use smithay::utils::Point;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::KeyboardInteractivity;

use super::client::ClientId;
use super::input_backend::{FakeDevice, pointer_to_screen, press, release};
use super::layer_popup_focus::set_interactivity;
use super::{Fixture, config, keyboard_focus, map_top_layer, park_view, warnings_during};
use crate::ipc::state_info;
use crate::state::ErrorSource;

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

/// Three places for the surfaces called `name`, each with a border of its own.
fn three_places(name: &str) -> String {
    [(-500, 10), (0, 20), (500, 30)]
        .map(|(x, border)| {
            format!(
                "[[layer_rules]]\nnamespace = \"{name}\"\nposition = [{x}, 0]\n\
                 border_width = {border}\n"
            )
        })
        .concat()
}

fn open_bar(f: &mut Fixture, id: ClientId, name: &str) -> WlSurface {
    map_top_layer(f, id, name, (300, 40), None)
}

fn close_bar(f: &mut Fixture, id: ClientId, surface: &WlSurface) {
    f.client(id).layer(surface).layer_surface.destroy();
    f.double_roundtrip(id);
}

/// The x and the border of the bars called `name` on the canvas, from the left.
/// The size in the state has the border twice.
fn places_and_borders(f: &mut Fixture, name: &str) -> Vec<(i64, i32)> {
    state_info(f.state())
        .canvas_layers
        .iter()
        .filter(|layer| layer.app_id == name)
        .map(|layer| (layer.position[0], (layer.size[1] - 40) / 2))
        .collect()
}

#[test]
fn the_other_bars_keep_place_and_look_when_one_closes_and_it_comes_back_to_its_own() {
    let all = [(-500, 10), (0, 20), (500, 30)];
    for closes in 0..3 {
        let (mut f, id) = fixture_with_an_output(&three_places("bar"));
        let bars = [(); 3].map(|()| open_bar(&mut f, id, "bar"));
        assert_eq!(places_and_borders(&mut f, "bar"), all, "precondition");

        close_bar(&mut f, id, &bars[closes]);
        let mut left = all.to_vec();
        left.remove(closes);
        assert_eq!(places_and_borders(&mut f, "bar"), left, "bar {closes}");

        open_bar(&mut f, id, "bar");
        assert_eq!(places_and_borders(&mut f, "bar"), all, "bar {closes}");
        open_bar(&mut f, id, "bar");
        assert_eq!(state_info(f.state()).layers, ["bar"], "no place is left");
    }
}

#[test]
fn bars_that_restart_one_after_the_other_come_back_to_their_places() {
    let (mut f, id) = fixture_with_an_output(&three_places("bar"));
    let mut bars = [(); 2].map(|()| open_bar(&mut f, id, "bar"));
    for bar in &mut bars {
        close_bar(&mut f, id, bar);
        *bar = open_bar(&mut f, id, "bar");
        assert_eq!(places_and_borders(&mut f, "bar"), [(-500, 10), (0, 20)]);
    }
}

#[test]
fn bars_of_another_name_take_no_place_away() {
    let rules = three_places("bar") + &three_places("dock");
    let (mut f, id) = fixture_with_an_output(&rules);
    let first = open_bar(&mut f, id, "bar");
    open_bar(&mut f, id, "dock");
    open_bar(&mut f, id, "bar");
    close_bar(&mut f, id, &first);
    open_bar(&mut f, id, "dock");
    assert_eq!(places_and_borders(&mut f, "bar"), [(0, 20)]);
    assert_eq!(places_and_borders(&mut f, "dock"), [(-500, 10), (0, 20)]);
}

/// The rule for everything has no position, so it is what a bar has left when the
/// reload takes the rule for its place away.
#[test]
fn a_reload_with_fewer_places_gives_no_bar_the_rule_of_another() {
    let (mut f, id) = fixture_with_an_output(&three_places("bar"));
    let first = open_bar(&mut f, id, "bar");
    open_bar(&mut f, id, "bar");
    close_bar(&mut f, id, &first);

    reload(
        &mut f,
        "[[layer_rules]]\nnamespace = \"*\"\nborder_width = 1\n\
         [[layer_rules]]\nnamespace = \"bar\"\nposition = [-500, 0]\nborder_width = 5\n",
    );
    assert_eq!(places_and_borders(&mut f, "bar"), [(0, 1)]);
    open_bar(&mut f, id, "bar");
    assert_eq!(places_and_borders(&mut f, "bar"), [(-500, 5), (0, 1)]);
}

/// Reload `rules` as the file. Only a real backend drains the mode changes that a
/// reload queues, and the fixture's teardown wants none.
fn reload(f: &mut Fixture, rules: &str) {
    f.state().reload_config_from_contents(rules);
    f.state().pending_mode_changes.clear();
}

/// The surfaces `older` and `newer`, mapped in this order at one place.
struct Pair {
    f: Fixture,
    clients: [(&'static str, ClientId); 2],
    surfaces: Vec<WlSurface>,
}

impl Pair {
    fn new(rules: &str) -> Self {
        Self::open_in(fixture_with_an_output(rules).0)
    }

    fn open_in(mut f: Fixture) -> Self {
        let mut surfaces = Vec::new();
        let clients = ["older", "newer"].map(|name| {
            let id = f.add_client();
            surfaces.push(map_top_layer(&mut f, id, name, (400, 300), None));
            (name, id)
        });
        park_view(&mut f, Point::from((-960.0, -540.0)), 1.0);
        pointer_to_screen(&mut f, &FakeDevice::mouse(), Point::from((960.0, 540.0)));
        Self {
            f,
            clients,
            surfaces,
        }
    }

    /// Click where both are. The name of the one that gets it.
    fn clicked(&mut self) -> &'static str {
        let mouse = FakeDevice::mouse();
        press(&mut self.f, &mouse, BTN_LEFT);
        release(&mut self.f, &mouse, BTN_LEFT);

        let mut hit = Vec::new();
        for (name, id) in self.clients {
            self.f.double_roundtrip(id);
            let buttons = std::mem::take(&mut self.f.client(id).state.pointer_buttons);
            if !buttons.is_empty() {
                hit.push(name);
            }
        }
        assert_eq!(hit.len(), 1, "one surface gets the click, got {hit:?}");
        hit[0]
    }
}

const OLDER_ABOVE: &str = "[[layer_rules]]\nnamespace = \"older\"\nlayer_order = 1\n";

#[test]
fn a_layer_order_lifts_the_older_surface_on_the_screen() {
    assert_eq!(
        Pair::new("").clicked(),
        "newer",
        "without an order the newest is on top"
    );
    assert_eq!(Pair::new(OLDER_ABOVE).clicked(), "older");
}

#[test]
fn a_layer_order_lifts_the_newer_surface_on_the_canvas() {
    let on_canvas = "[[layer_rules]]\nnamespace = \"*\"\nposition = [0, 0]\n";
    assert_eq!(
        Pair::new(on_canvas).clicked(),
        "older",
        "without an order the first one to open is on top"
    );
    assert_eq!(
        Pair::new(&format!(
            "{on_canvas}\n[[layer_rules]]\nnamespace = \"newer\"\nlayer_order = 1\n"
        ))
        .clicked(),
        "newer"
    );
}

#[test]
fn a_surface_on_the_canvas_keeps_its_layer_order_when_the_first_of_its_name_closes() {
    let (mut f, id) = fixture_with_an_output(
        "[[layer_rules]]\nnamespace = \"older\"\nposition = [5000, 0]\nlayer_order = 2\n\
         [[layer_rules]]\nnamespace = \"older\"\nposition = [0, 0]\n\
         [[layer_rules]]\nnamespace = \"newer\"\nposition = [0, 0]\nlayer_order = 1\n",
    );
    let first = open_bar(&mut f, id, "older");
    let mut pair = Pair::open_in(f);
    assert_eq!(pair.clicked(), "newer", "precondition");

    close_bar(&mut pair.f, id, &first);
    assert_eq!(pair.clicked(), "newer");
}

#[test]
fn a_negative_layer_order_puts_a_surface_below_the_ones_without() {
    let newer_below = "[[layer_rules]]\nnamespace = \"newer\"\nlayer_order = -1\n";
    assert_eq!(Pair::new(newer_below).clicked(), "older");
}

#[test]
fn surfaces_with_one_layer_order_stay_as_they_opened() {
    let same = "[[layer_rules]]\nnamespace = \"*\"\nlayer_order = 5\n";
    assert_eq!(Pair::new(same).clicked(), "newer");
}

#[test]
fn the_keyboard_goes_to_the_surface_the_layer_order_puts_on_top() {
    let typed_into = |rules: &str| {
        let mut pair = Pair::new(rules);
        for i in 0..2 {
            let (id, surface) = (pair.clients[i].1, pair.surfaces[i].clone());
            set_interactivity(&mut pair.f, id, &surface, KeyboardInteractivity::Exclusive);
        }
        let holder = keyboard_focus(&mut pair.f).expect("one of them has it");
        let layer = pair.f.state().find_layer(&holder).unwrap();
        layer.namespace().to_string()
    };
    assert_eq!(typed_into(""), "newer");
    assert_eq!(typed_into(OLDER_ABOVE), "older");
}

#[test]
fn a_reload_changes_the_order_of_open_panels() {
    let mut pair = Pair::new("");
    assert_eq!(pair.clicked(), "newer");

    reload(&mut pair.f, OLDER_ABOVE);
    // The pointer rests; what is under it is picked again as the loop turns.
    pair.f.double_roundtrip(pair.clients[0].1);
    assert_eq!(pair.clicked(), "older");
}

/// The size in the state has the border twice, so it shows the look the bar takes
/// from the new rule.
#[test]
fn a_reload_changes_the_border_of_an_open_panel_and_not_its_place() {
    let rules = |position: &str, border: i32| {
        format!(
            "[[layer_rules]]\nnamespace = \"bar\"\nposition = {position}\n\
             border_width = {border}\n"
        )
    };
    let mut f = Fixture::with_config(config(&rules("[-500, 0]", 1)));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_top_layer(&mut f, id, "bar", (300, 40), None);
    let place_and_size = |f: &mut Fixture| {
        let state = state_info(f.state());
        let [bar] = &state.canvas_layers[..] else {
            panic!("one bar on the canvas, got {:?}", state.canvas_layers);
        };
        (bar.position, bar.size)
    };
    assert_eq!(place_and_size(&mut f), ([-500, 0], [302, 42]));

    reload(&mut f, &rules("[500, 0]", 10));
    f.client(id).layer(&surface).commit();
    f.double_roundtrip(id);
    assert_eq!(place_and_size(&mut f), ([-500, 0], [320, 60]));
}

#[test]
fn a_reload_with_a_position_leaves_an_open_panel_on_the_screen() {
    let mut f = Fixture::with_config(config(""));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_top_layer(&mut f, id, "bar", (300, 40), None);

    reload(
        &mut f,
        "[[layer_rules]]\nnamespace = \"bar\"\nposition = [0, 0]\n",
    );
    f.client(id).layer(&surface).commit();
    f.double_roundtrip(id);

    let state = state_info(f.state());
    assert_eq!(state.layers, ["bar"]);
    assert!(state.canvas_layers.is_empty());
}

const RULE_FOR_WAYBAR: &str = "[[window_rules]]\napp_id = \"waybar\"\nshadow = true\n";
const WAYBAR_MESSAGE: &str = "the rule for app_id \"waybar\" doesn't count for panels: write it \
                              as [[layer_rules]] with namespace = \"waybar\"";

fn panel_message(f: &mut Fixture) -> Option<String> {
    f.state().errors.get(&ErrorSource::PanelRules).cloned()
}

fn fixture_with_an_output(rules: &str) -> (Fixture, ClientId) {
    let mut f = Fixture::with_config(config(rules));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    (f, id)
}

/// Open a surface of each name, without a first commit.
fn open(f: &mut Fixture, id: ClientId, names: impl IntoIterator<Item = String>) {
    for name in names {
        f.client(id).create_layer(None, Layer::Top, &name);
    }
    f.roundtrip(id);
}

#[test]
fn a_window_rule_for_a_panel_is_reported_when_the_panel_opens() {
    let (mut f, id) = fixture_with_an_output(RULE_FOR_WAYBAR);
    map_top_layer(&mut f, id, "dock", (300, 40), None);
    assert_eq!(panel_message(&mut f), None, "no panel of that name yet");

    map_top_layer(&mut f, id, "waybar", (300, 40), None);
    assert_eq!(panel_message(&mut f).as_deref(), Some(WAYBAR_MESSAGE));
}

#[test]
fn the_message_goes_with_the_window_rule_or_with_a_layer_rule_for_the_name() {
    let (mut f, id) = fixture_with_an_output(RULE_FOR_WAYBAR);
    map_top_layer(&mut f, id, "waybar", (300, 40), None);

    let named = format!("{RULE_FOR_WAYBAR}[[layer_rules]]\nnamespace = \"waybar\"\n");
    reload(&mut f, &named);
    assert_eq!(panel_message(&mut f), None, "a layer rule names it");

    reload(&mut f, RULE_FOR_WAYBAR);
    assert_eq!(panel_message(&mut f).as_deref(), Some(WAYBAR_MESSAGE));

    reload(&mut f, "");
    assert_eq!(panel_message(&mut f), None, "the window rule is gone");
}

#[test]
fn the_message_stays_through_a_broken_reload_and_after_the_panel_closes() {
    let (mut f, id) = fixture_with_an_output(RULE_FOR_WAYBAR);
    let surface = map_top_layer(&mut f, id, "waybar", (300, 40), None);

    reload(&mut f, "this is [not toml");
    assert_eq!(panel_message(&mut f).as_deref(), Some(WAYBAR_MESSAGE));

    f.client(id).layer(&surface).layer_surface.destroy();
    f.double_roundtrip(id);
    assert!(state_info(f.state()).layers.is_empty(), "the panel closed");
    reload(&mut f, RULE_FOR_WAYBAR);
    assert_eq!(panel_message(&mut f).as_deref(), Some(WAYBAR_MESSAGE));
    assert!(
        !f.state().errors.contains_key(&ErrorSource::Config),
        "the file itself has no mistake"
    );
}

#[test]
fn a_reload_that_adds_a_window_rule_for_an_open_panel_is_reported() {
    let (mut f, id) = fixture_with_an_output("");
    map_top_layer(&mut f, id, "waybar", (300, 40), None);
    assert_eq!(panel_message(&mut f), None);

    reload(&mut f, RULE_FOR_WAYBAR);
    assert_eq!(panel_message(&mut f).as_deref(), Some(WAYBAR_MESSAGE));
}

/// The bar has room for one, the log has them all.
#[test]
fn rules_for_two_panels_are_counted_in_the_bar_and_both_in_the_log() {
    let (mut f, id) =
        fixture_with_an_output("[[window_rules]]\napp_id = \"/^(waybar|dock)$/\"\nshadow = true\n");
    let log = warnings_during(|| open(&mut f, id, ["waybar", "dock"].map(String::from)));

    let said = panel_message(&mut f).unwrap();
    assert!(
        said.ends_with("namespace = \"dock\" (+1 more)"),
        "the names are in order: {said}"
    );
    for name in ["waybar", "dock"] {
        assert_eq!(log.matches(&format!("namespace = \"{name}\"")).count(), 1);
    }
}

#[test]
fn ten_panels_of_one_name_are_one_line_in_the_log() {
    let (mut f, id) = fixture_with_an_output(RULE_FOR_WAYBAR);
    let log = warnings_during(|| open(&mut f, id, (0..10).map(|_| "waybar".to_string())));

    assert_eq!(log.matches(WAYBAR_MESSAGE).count(), 1, "{log}");
    assert_eq!(panel_message(&mut f).as_deref(), Some(WAYBAR_MESSAGE));
}

/// A program can give every surface a new name, for as long as it runs.
#[test]
fn after_256_names_a_new_one_is_ignored() {
    let (mut f, id) = fixture_with_an_output(RULE_FOR_WAYBAR);
    let log = warnings_during(|| {
        open(&mut f, id, (0..256).map(|n| format!("popup-{n}")));
        open(&mut f, id, (0..2).map(|_| "waybar".to_string()));
    });

    assert_eq!(log.matches(WAYBAR_MESSAGE).count(), 0, "{log}");
    assert_eq!(panel_message(&mut f), None);
    reload(&mut f, RULE_FOR_WAYBAR);
    assert_eq!(panel_message(&mut f), None, "nor is it known at a reload");
}

#[test]
fn the_256th_name_is_still_reported() {
    let (mut f, id) = fixture_with_an_output(RULE_FOR_WAYBAR);
    open(&mut f, id, (0..255).map(|n| format!("popup-{n}")));
    open(&mut f, id, ["waybar".to_string()]);
    assert_eq!(panel_message(&mut f).as_deref(), Some(WAYBAR_MESSAGE));
}
