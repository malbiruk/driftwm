use driftwm::protocols::output_management::{OutputManagementHandler, RequestedHeadConfig};
use smithay::output::{Mode, Output};

use super::output_management::set_enabled;
use super::*;

/// A 14-inch laptop panel: 1.75 at 2880x1800, 1.25 at 1920x1200.
const PANEL_MM: (i32, i32) = (301, 188);
const NATIVE: (u16, u16) = (2880, 1800);

fn lower() -> Mode {
    Mode {
        size: (1920, 1200).into(),
        refresh: 60_000,
    }
}

fn scale_of(output: &Output) -> f64 {
    output.current_scale().fractional_scale()
}

fn set_scale(f: &mut Fixture, name: &str, scale: f64) {
    assert!(f.state().apply_output_config(vec![RequestedHeadConfig {
        output_name: name.to_string(),
        enabled: true,
        mode_index: None,
        custom_mode: None,
        position: None,
        transform: None,
        scale: Some(scale),
    }]));
}

#[test]
fn an_output_with_no_scale_in_the_config_connects_at_the_scale_for_its_size() {
    let mut f = Fixture::new();
    let output = f.add_output_sized(0, NATIVE, PANEL_MM);
    assert_eq!(scale_of(&output), 1.75);
}

#[test]
fn an_output_connects_at_the_scale_its_config_gives() {
    let mut f = Fixture::with_config(config("[[outputs]]\nname = \"HEADLESS-0\"\nscale = 1.0\n"));
    let output = f.add_output_sized(0, NATIVE, PANEL_MM);
    assert_eq!(scale_of(&output), 1.0);
}

#[test]
fn a_reload_that_drops_the_scale_lands_on_the_one_for_the_size_and_one_that_adds_it_uses_it() {
    let mut f = Fixture::with_config(config("[[outputs]]\nname = \"HEADLESS-0\"\nscale = 1.0\n"));
    let output = f.add_output_sized(0, NATIVE, PANEL_MM);

    f.state()
        .reload_config_from_contents("[[outputs]]\nname = \"HEADLESS-0\"\n");
    assert_eq!(scale_of(&output), 1.75);

    f.state()
        .reload_config_from_contents("[[outputs]]\nname = \"HEADLESS-0\"\nscale = 2.0\n");
    assert_eq!(scale_of(&output), 2.0);

    // Only the udev render loop drains the queued mode pick.
    f.state().pending_mode_changes.clear();
}

#[test]
fn an_automatic_scale_follows_a_new_mode() {
    let mut f = Fixture::new();
    let output = f.add_output_sized(0, NATIVE, PANEL_MM);

    f.state().mode_landed(&output, lower());

    assert_eq!(output.current_mode(), Some(lower()));
    assert_eq!(scale_of(&output), 1.25);
}

#[test]
fn a_scale_a_client_set_stays_through_a_new_mode() {
    let mut f = Fixture::new();
    let output = f.add_output_sized(0, NATIVE, PANEL_MM);
    set_scale(&mut f, "HEADLESS-0", 1.5);

    f.state().mode_landed(&output, lower());

    assert_eq!(scale_of(&output), 1.5);
}

#[test]
fn a_request_sending_back_the_scale_a_head_has_leaves_it_following_the_mode() {
    let mut f = Fixture::new();
    let output = f.add_output_sized(0, NATIVE, PANEL_MM);
    set_scale(&mut f, "HEADLESS-0", 1.75);

    f.state().mode_landed(&output, lower());

    assert_eq!(scale_of(&output), 1.25);
}

#[test]
fn a_configured_scale_stays_through_a_new_mode_even_where_it_matches_the_automatic_one() {
    let mut f = Fixture::with_config(config("[[outputs]]\nname = \"HEADLESS-0\"\nscale = 1.75\n"));
    let output = f.add_output_sized(0, NATIVE, PANEL_MM);

    f.state().mode_landed(&output, lower());

    assert_eq!(scale_of(&output), 1.75);
}

#[test]
fn an_output_turned_back_on_in_another_mode_takes_the_automatic_scale_for_it() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output_sized(1, NATIVE, PANEL_MM);
    set_enabled(&mut f, "HEADLESS-1", false);

    let off = f.state().disabled_outputs["HEADLESS-1"].clone();
    let on = f.state().enable_output(&off, Some(lower()));

    assert_eq!(on.current_mode(), Some(lower()));
    assert_eq!(scale_of(&on), 1.25);
}
