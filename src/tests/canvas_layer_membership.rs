//! A canvas layer, a widget a window rule places on the canvas, belongs to the
//! outputs whose views show it, as a canvas window does: entered on each, left
//! by the others, the output it was created for included, and told the scale of
//! the one that shows most of it. Until its first sized commit places it, it
//! stays on the output it was created for and is told that output's scale.

use smithay::output::Output;
use smithay::utils::Point;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;

use super::client::{ClientId, LayerConfigureProps, PopupProps};
use super::layer_hide_focus::{hide, show};
use super::zoomed_membership::view;
use super::{Fixture, config};

/// Places the 400 x 300 `widget` at canvas (-200, -150)..(200, 150).
const WIDGET_AT_ORIGIN: &str = r#"
[[window_rules]]
app_id = "widget"
position = [0, 0]
"#;

/// A camera whose view shows nothing a test puts on the canvas.
const AWAY: (f64, f64) = (100_000.0, 0.0);

/// The coarse output (scale 1, 1920 x 1080 logical) is the active one; the
/// fine output is at scale 2, 1440 x 900 logical.
fn two_outputs() -> (Fixture, Output, Output, ClientId) {
    let mut f = Fixture::with_config(config(WIDGET_AT_ORIGIN));
    let coarse = f.add_output_scaled(1, (1920, 1080), 1.0);
    let fine = f.add_output_scaled(2, (2880, 1800), 2.0);
    let id = f.add_client();
    // The client learns the outputs' names.
    f.roundtrip(id);
    (f, coarse, fine, id)
}

/// Put each output's view at its camera, at 100%.
fn views(f: &mut Fixture, cameras: [(&Output, (f64, f64)); 2]) {
    for (output, camera) in cameras {
        view(output, camera, 1.0);
    }
    f.state().update_output_from_camera();
}

/// Take a `layer_namespace` layer role for `output` asking for 400 x 300, and
/// bind its scale object; no commit yet.
fn create_layer_for(
    f: &mut Fixture,
    id: ClientId,
    output: &Output,
    layer_namespace: &str,
) -> WlSurface {
    let wl_output = f.client(id).output(&output.name());
    let layer = f
        .client(id)
        .create_layer(Some(&wl_output), Layer::Overlay, layer_namespace);
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        size: Some((400, 300)),
        ..Default::default()
    });
    f.client(id).get_fractional_scale(&surface);
    f.double_roundtrip(id);
    surface
}

fn commit(f: &mut Fixture, id: ClientId, surface: &WlSurface) {
    f.client(id).layer(surface).commit();
    f.double_roundtrip(id);
}

fn commit_new_buffer(f: &mut Fixture, id: ClientId, surface: &WlSurface) {
    let layer = f.client(id).layer(surface);
    layer.attach_new_buffer();
    layer.commit();
    f.double_roundtrip(id);
}

/// The widget created for `output` and shown: placed by its first sized commit.
fn shown_widget(f: &mut Fixture, id: ClientId, output: &Output) -> WlSurface {
    let surface = create_layer_for(f, id, output, "widget");
    commit(f, id, &surface);
    show(f, id, &surface);
    assert_eq!(
        f.state()
            .canvas_layers
            .iter()
            .map(|cl| cl.position.map(|p| p.to_f64()))
            .collect::<Vec<_>>(),
        [Some(Point::from((-200.0, -150.0)))],
        "test setup bug: the rule places the widget on the canvas"
    );
    surface
}

/// The surface's whole `wl_surface.enter`/`leave` log and its whole
/// `preferred_scale` log.
fn logs(f: &mut Fixture, id: ClientId, surface: &WlSurface) -> (Vec<(String, bool)>, Vec<u32>) {
    let client = f.client(id);
    (
        client.output_events_of(surface),
        client.preferred_scales_for(surface),
    )
}

#[test]
fn a_canvas_layer_shown_mostly_on_a_second_output_is_entered_on_both_and_told_its_scale() {
    let (mut f, coarse, fine, id) = two_outputs();
    views(&mut f, [(&coarse, (-960.0, -540.0)), (&fine, AWAY)]);
    let surface = shown_widget(&mut f, id, &coarse);
    assert_eq!(
        logs(&mut f, id, &surface),
        (vec![(coarse.name(), true)], vec![120]),
        "test setup bug: the widget is shown on the coarse output alone"
    );

    // The coarse view, from x 100, shows 100 x 300 of the widget; the fine
    // one, up to x 100, the other 300 x 300.
    views(
        &mut f,
        [(&coarse, (100.0, -540.0)), (&fine, (-1340.0, -450.0))],
    );
    f.double_roundtrip(id);

    assert_eq!(
        logs(&mut f, id, &surface),
        (
            vec![(coarse.name(), true), (fine.name(), true)],
            vec![120, 240]
        )
    );
}

/// Each surface of the layer is entered where it is shown: a popup reaching
/// past the widget's left edge into the fine view, which shows none of the
/// widget itself, is entered there and the widget is not.
#[test]
fn a_canvas_layers_popup_is_entered_on_an_output_that_shows_only_the_popup() {
    let (mut f, coarse, fine, id) = two_outputs();
    // The coarse view starts at the widget's left edge, x -200; the fine one
    // ends there.
    views(
        &mut f,
        [(&coarse, (-200.0, -540.0)), (&fine, (-1640.0, -650.0))],
    );
    let surface = shown_widget(&mut f, id, &coarse);
    assert_eq!(
        logs(&mut f, id, &surface),
        (vec![(coarse.name(), true)], vec![120]),
        "test setup bug: the widget is shown on the coarse output alone"
    );

    // 200 x 100, centred on the widget's top-left corner: canvas
    // (-300, -200)..(-100, -100).
    let popup = f
        .client(id)
        .create_layer_popup_with(&surface, PopupProps::default())
        .surface
        .clone();
    f.client(id).popup(&popup).commit();
    f.roundtrip(id);
    let mapped = f.client(id).popup(&popup);
    mapped.set_size(200, 100);
    mapped.attach_new_buffer();
    mapped.ack_last_and_commit();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).popup(&popup).pending_configure.pos,
        (-100, -50),
        "test setup bug: the popup's place on the widget"
    );

    assert_eq!(
        [
            f.client(id).output_events_of(&surface),
            f.client(id).output_events_of(&popup)
        ],
        [
            vec![(coarse.name(), true)],
            vec![(coarse.name(), true), (fine.name(), true)]
        ]
    );

    f.client(id).popup(&popup).destroy();
    f.double_roundtrip(id);
}

#[test]
fn a_canvas_layer_first_shown_only_on_another_output_leaves_the_output_it_was_created_for() {
    let (mut f, coarse, fine, id) = two_outputs();
    views(&mut f, [(&coarse, AWAY), (&fine, (-720.0, -450.0))]);
    let surface = create_layer_for(&mut f, id, &coarse, "widget");
    commit(&mut f, id, &surface);
    assert_eq!(
        logs(&mut f, id, &surface),
        (vec![(coarse.name(), true)], vec![120]),
        "test setup bug: created for the coarse output, the widget is entered there"
    );

    show(&mut f, id, &surface);

    assert_eq!(
        logs(&mut f, id, &surface),
        (
            vec![
                (coarse.name(), true),
                (fine.name(), true),
                (coarse.name(), false)
            ],
            vec![120, 240]
        )
    );
}

#[test]
fn a_canvas_layer_whose_first_output_is_unplugged_takes_the_remaining_scale_and_no_more_from_commits()
 {
    let (mut f, coarse, fine, id) = two_outputs();
    // The coarse view shows the whole widget, the fine one 100 x 300 of it.
    views(
        &mut f,
        [(&coarse, (-960.0, -540.0)), (&fine, (100.0, -450.0))],
    );
    let surface = shown_widget(&mut f, id, &coarse);
    assert_eq!(
        logs(&mut f, id, &surface),
        (vec![(coarse.name(), true), (fine.name(), true)], vec![120]),
        "test setup bug: shown on both, the widget takes the coarse output's scale"
    );

    f.remove_output(&coarse);
    f.double_roundtrip(id);
    let unplugged = (
        vec![
            (coarse.name(), true),
            (fine.name(), true),
            (coarse.name(), false),
        ],
        vec![120, 240],
    );
    assert_eq!(logs(&mut f, id, &surface), unplugged);

    commit_new_buffer(&mut f, id, &surface);
    assert_eq!(logs(&mut f, id, &surface), unplugged);
}

#[test]
fn a_canvas_layer_panned_off_every_screen_is_left_everywhere_and_keeps_its_scale() {
    let (mut f, coarse, fine, id) = two_outputs();
    views(
        &mut f,
        [(&coarse, (100.0, -540.0)), (&fine, (-1340.0, -450.0))],
    );
    let surface = shown_widget(&mut f, id, &coarse);
    assert_eq!(
        logs(&mut f, id, &surface),
        (
            vec![(coarse.name(), true), (fine.name(), true)],
            vec![120, 240]
        ),
        "test setup bug: shown on both, the widget takes the fine output's scale"
    );

    views(&mut f, [(&coarse, AWAY), (&fine, AWAY)]);
    f.double_roundtrip(id);

    assert_eq!(
        logs(&mut f, id, &surface),
        (
            vec![
                (coarse.name(), true),
                (fine.name(), true),
                (coarse.name(), false),
                (fine.name(), false)
            ],
            vec![120, 240]
        )
    );
}

#[test]
fn a_hidden_canvas_layer_keeps_its_outputs_and_its_scale() {
    let (mut f, coarse, fine, id) = two_outputs();
    views(
        &mut f,
        [(&coarse, (100.0, -540.0)), (&fine, (-1340.0, -450.0))],
    );
    let surface = shown_widget(&mut f, id, &coarse);
    let shown = (
        vec![(coarse.name(), true), (fine.name(), true)],
        vec![120, 240],
    );
    assert_eq!(
        logs(&mut f, id, &surface),
        shown,
        "test setup bug: shown on both, the widget takes the fine output's scale"
    );

    hide(&mut f, id, &surface);

    assert_eq!(logs(&mut f, id, &surface), shown);
}

#[test]
fn before_its_first_sized_commit_a_canvas_layer_stays_on_its_creation_output_and_is_told_its_scale()
{
    let (mut f, coarse, fine, id) = two_outputs();
    views(
        &mut f,
        [(&coarse, (-960.0, -540.0)), (&fine, (-720.0, -450.0))],
    );
    let surface = create_layer_for(&mut f, id, &fine, "widget");
    assert_eq!(
        f.state()
            .canvas_layers
            .iter()
            .map(|cl| (cl.output.name(), cl.position))
            .collect::<Vec<_>>(),
        [(fine.name(), None)],
        "test setup bug: a canvas layer created for the fine output, not placed yet"
    );

    commit(&mut f, id, &surface);

    // The active output's scale as the object binds, then the fine output's.
    assert_eq!(
        logs(&mut f, id, &surface),
        (vec![(fine.name(), true)], vec![120, 240])
    );
}

#[test]
fn a_placed_canvas_layers_commit_tells_it_no_scale() {
    let (mut f, coarse, fine, id) = two_outputs();
    views(&mut f, [(&coarse, AWAY), (&fine, (-720.0, -450.0))]);
    let surface = shown_widget(&mut f, id, &coarse);
    assert_eq!(
        f.client(id).preferred_scales_for(&surface),
        [120, 240],
        "test setup bug: shown on the fine output alone, the widget takes its scale"
    );

    commit_new_buffer(&mut f, id, &surface);

    assert_eq!(f.client(id).preferred_scales_for(&surface), [120, 240]);
}

#[test]
fn a_screen_anchored_layer_stays_on_its_output_whatever_the_views_show() {
    let (mut f, coarse, fine, id) = two_outputs();
    views(&mut f, [(&coarse, (-960.0, -540.0)), (&fine, AWAY)]);
    let surface = create_layer_for(&mut f, id, &fine, "panel");
    commit(&mut f, id, &surface);
    show(&mut f, id, &surface);
    assert!(
        f.state().canvas_layers.is_empty(),
        "test setup bug: no rule places the panel on the canvas"
    );
    let on_fine = (vec![(fine.name(), true)], vec![120, 240]);
    assert_eq!(
        logs(&mut f, id, &surface),
        on_fine,
        "test setup bug: anchored to the fine output, the panel is entered there"
    );

    views(&mut f, [(&coarse, AWAY), (&fine, (-720.0, -450.0))]);
    f.double_roundtrip(id);

    assert_eq!(logs(&mut f, id, &surface), on_fine);
}
