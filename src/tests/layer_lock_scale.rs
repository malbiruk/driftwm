//! The scale a screen-anchored layer or a lock surface is told: its own
//! output's, from the moment it exists and again whenever that output's scale
//! changes, though it never commits in between. Logs are compared whole, in
//! 120ths of a scale.

use driftwm::protocols::output_management::{OutputManagementHandler, RequestedHeadConfig};
use smithay::output::Output;
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;

use super::Fixture;
use super::client::{ClientId, LayerConfigureProps};

/// A coarse output, the active one, and a sharper one at 1.5: what a surface
/// on the sharper one is told cannot come from the active output.
fn two_outputs() -> (Fixture, Output, ClientId) {
    let mut f = Fixture::new();
    f.add_output_scaled(1, (1920, 1080), 1.0);
    let fine = f.add_output_scaled(2, (2880, 1800), 1.5);
    let id = f.add_client();
    f.roundtrip(id);
    assert_eq!(
        f.state().active_output().map(|o| o.name()),
        Some("HEADLESS-1".to_owned()),
        "precondition: the coarse output is the active one"
    );
    (f, fine, id)
}

/// A 400x300 bar on `output` holding its scale object, drawn once. Anchored
/// nowhere, it keeps its size whatever the output's size or scale, so nothing
/// makes it commit again.
fn bar_on(f: &mut Fixture, id: ClientId, output: &Output) -> ClientSurface {
    let wl_output = f.client(id).output(&output.name());
    let layer = f
        .client(id)
        .create_layer(Some(&wl_output), Layer::Top, "bar");
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        size: Some((400, 300)),
        ..Default::default()
    });
    layer.commit();
    f.double_roundtrip(id);

    f.client(id).get_fractional_scale(&surface);
    let layer = f.client(id).layer(&surface);
    layer.set_size(400, 300);
    layer.attach_new_buffer();
    layer.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}

/// Lock the session with a surface on `output` alone, which asks for its
/// scale object once the lock role is taken. The lock stays up.
fn lock_surface_on(f: &mut Fixture, id: ClientId, output: &Output) -> ClientSurface {
    f.skip_baseline_check();
    f.client(id).lock_session();
    f.roundtrip(id);
    let wl_output = f.client(id).output(&output.name());
    let surface = f.client(id).create_lock_surface(&wl_output).surface.clone();
    f.roundtrip(id);
    f.client(id).get_fractional_scale(&surface);
    f.double_roundtrip(id);
    surface
}

/// `[[outputs]]` giving the sharper output `scale`, reloaded.
fn reload_scale(f: &mut Fixture, scale: f64) {
    f.state().reload_config_from_contents(&format!(
        "[[outputs]]\nname = \"HEADLESS-2\"\nscale = {scale}\n"
    ));
    // The reload queues the backend's mode pick, which the fixture has none for.
    f.state().pending_mode_changes.clear();
}

/// An output-management client applying `scale` and `position` to the sharper
/// output.
fn apply_head(f: &mut Fixture, scale: f64, position: (i32, i32)) {
    let applied = f.state().apply_output_config(vec![RequestedHeadConfig {
        output_name: "HEADLESS-2".to_owned(),
        enabled: true,
        mode_index: None,
        custom_mode: None,
        position: Some(position),
        transform: None,
        scale: Some(scale),
    }]);
    assert!(applied, "precondition: the configuration applies");
}

#[test]
fn a_lock_surface_on_a_sharper_output_is_told_that_outputs_scale() {
    let (mut f, fine, id) = two_outputs();

    let surface = lock_surface_on(&mut f, id, &fine);

    assert_eq!(
        f.client(id).preferred_scales_for(&surface),
        vec![180],
        "the lock screen renders for its own 1.5 output, not the active 1.0 one"
    );
}

#[test]
fn a_bar_is_told_its_outputs_new_scale_from_a_config_reload() {
    let (mut f, fine, id) = two_outputs();
    let surface = bar_on(&mut f, id, &fine);

    reload_scale(&mut f, 2.0);
    f.double_roundtrip(id);

    assert_eq!(f.client(id).preferred_scales_for(&surface), vec![180, 240]);
}

#[test]
fn a_bar_is_told_its_outputs_new_scale_from_output_management() {
    let (mut f, fine, id) = two_outputs();
    let surface = bar_on(&mut f, id, &fine);

    apply_head(&mut f, 2.0, (1920, 0));
    f.double_roundtrip(id);

    assert_eq!(f.client(id).preferred_scales_for(&surface), vec![180, 240]);
}

#[test]
fn a_bar_is_told_its_outputs_new_scale_from_the_nested_host() {
    let (mut f, fine, id) = two_outputs();
    let surface = bar_on(&mut f, id, &fine);

    let size = fine.current_mode().unwrap().size;
    crate::backend::winit::host_resized(f.state(), &fine, size, 2.0);
    f.double_roundtrip(id);

    assert_eq!(f.client(id).preferred_scales_for(&surface), vec![180, 240]);
}

#[test]
fn a_lock_surface_is_told_its_outputs_new_scale() {
    let (mut f, fine, id) = two_outputs();
    let surface = lock_surface_on(&mut f, id, &fine);

    reload_scale(&mut f, 2.0);
    f.double_roundtrip(id);

    assert_eq!(f.client(id).preferred_scales_for(&surface), vec![180, 240]);
}

#[test]
fn a_change_that_keeps_the_scale_tells_nothing_again() {
    let (mut f, fine, id) = two_outputs();
    let bar = bar_on(&mut f, id, &fine);
    let lock = lock_surface_on(&mut f, id, &fine);

    apply_head(&mut f, 1.5, (1920, 500));
    f.double_roundtrip(id);

    assert_eq!(f.client(id).preferred_scales_for(&bar), vec![180]);
    assert_eq!(f.client(id).preferred_scales_for(&lock), vec![180]);
}
