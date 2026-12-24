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
fn a_request_sending_back_a_scale_that_is_no_multiple_of_1_256_leaves_it_as_configured() {
    let mut f = Fixture::with_config(config("[[outputs]]\nname = \"HEADLESS-0\"\nscale = 1.33\n"));
    let output = f.add_output_sized(0, NATIVE, PANEL_MM);

    // 1.33 is no multiple of 1/256: the head told its tool 1.328125.
    set_scale(&mut f, "HEADLESS-0", 1.328125);

    assert_eq!(scale_of(&output), 1.33);
}

#[test]
fn a_reload_that_adds_a_scale_ends_the_following_and_one_that_drops_it_starts_it_again() {
    let mut f = Fixture::new();
    let output = f.add_output_sized(0, NATIVE, PANEL_MM);
    let reload = |f: &mut Fixture, toml: &str| {
        f.state().reload_config_from_contents(toml);
        f.state().pending_mode_changes.clear();
    };

    // The same value the rule gives, so only the config can hold it.
    reload(&mut f, "[[outputs]]\nname = \"HEADLESS-0\"\nscale = 1.75\n");
    f.state().mode_landed(&output, lower());
    assert_eq!(scale_of(&output), 1.75);

    reload(&mut f, "");
    assert_eq!(scale_of(&output), 1.25, "the scale for the mode in use");
    f.state().mode_landed(
        &output,
        Mode {
            size: (i32::from(NATIVE.0), i32::from(NATIVE.1)).into(),
            refresh: 60_000,
        },
    );
    assert_eq!(scale_of(&output), 1.75);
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
    let on = f.state().enable_output(&off, Some(lower()), None);

    assert_eq!(on.current_mode(), Some(lower()));
    assert_eq!(scale_of(&on), 1.25);
}

const ONE_PANEL_1_25: (u16, u16) = (1920, 1200);

const POSITIONS_FOR_1: &str = "\
[[outputs]]
name = \"HEADLESS-0\"
position = [0, 0]

[[outputs]]
name = \"HEADLESS-1\"
position = [1920, 0]
";

fn gap_error(f: &mut Fixture) -> Option<String> {
    f.state()
        .errors
        .get(&crate::state::ErrorSource::Outputs)
        .cloned()
}

/// A panel that guesses 1.25 at the left, a plain 1080p monitor right of it.
fn gap_fixture(toml: &str) -> Fixture {
    let mut f = Fixture::with_config(config(toml));
    f.add_output_sized(0, ONE_PANEL_1_25, PANEL_MM);
    f.add_output(1, (1920, 1080));
    f
}

#[test]
fn an_automatic_scale_that_cuts_two_outputs_apart_shows_in_the_error_bar() {
    let mut f = gap_fixture(POSITIONS_FOR_1);

    assert_eq!(
        gap_error(&mut f).as_deref(),
        Some(
            "outputs: HEADLESS-0 at scale 1.25 leaves a gap to HEADLESS-1, \
             the pointer cannot cross. Set scale or position in [[outputs]]"
        )
    );
}

#[test]
fn with_both_scales_automatic_the_message_names_the_output_whose_edge_moved() {
    // Two 27in 4K panels, both at 1.5: HEADLESS-1's right edge moved away
    // from HEADLESS-0, whose left edge stayed where it is fixed.
    let mut f = Fixture::with_config(config(
        "[[outputs]]\nname = \"HEADLESS-0\"\nposition = [3840, 0]\n\n\
         [[outputs]]\nname = \"HEADLESS-1\"\nposition = [0, 0]\n",
    ));
    f.add_output_sized(0, (3840, 2160), (597, 336));
    f.add_output_sized(1, (3840, 2160), (597, 336));

    assert_eq!(
        gap_error(&mut f).as_deref(),
        Some(
            "outputs: HEADLESS-1 at scale 1.5 leaves a gap to HEADLESS-0, \
             the pointer cannot cross. Set scale or position in [[outputs]]"
        )
    );
}

#[test]
fn a_scale_in_the_config_is_no_gap_to_report_even_the_same_value() {
    let mut f = gap_fixture(
        &POSITIONS_FOR_1.replace("position = [0, 0]\n", "position = [0, 0]\nscale = 1.25\n"),
    );

    assert_eq!(gap_error(&mut f), None);
}

#[test]
fn a_gap_that_is_there_at_scale_1_too_is_not_reported() {
    let mut f = gap_fixture(&POSITIONS_FOR_1.replace("[1920, 0]", "[2100, 0]"));
    assert_eq!(gap_error(&mut f), None);

    // The same outputs, touching at scale 1: the check does report there.
    f.state().reload_config_from_contents(POSITIONS_FOR_1);
    assert!(gap_error(&mut f).is_some());

    // Only the udev render loop drains the queued mode pick.
    f.state().pending_mode_changes.clear();
}

#[test]
fn a_third_output_that_still_joins_the_two_hides_the_gap() {
    let mut f = Fixture::with_config(config(&format!(
        "{POSITIONS_FOR_1}\n[[outputs]]\nname = \"HEADLESS-2\"\nposition = [0, 960]\n"
    )));
    f.add_output_sized(0, ONE_PANEL_1_25, PANEL_MM);
    f.add_output(1, (1920, 1080));
    f.add_output(2, (1920, 1080));

    assert_eq!(gap_error(&mut f), None);
}

#[test]
fn a_reload_that_moves_the_position_to_close_the_gap_clears_the_message() {
    let mut f = gap_fixture(POSITIONS_FOR_1);
    assert!(gap_error(&mut f).is_some());

    f.state()
        .reload_config_from_contents(&POSITIONS_FOR_1.replace("[1920, 0]", "[1536, 0]"));

    assert_eq!(gap_error(&mut f), None);

    // Only the udev render loop drains the queued mode pick.
    f.state().pending_mode_changes.clear();
}

#[test]
fn a_reload_that_adds_the_scale_clears_the_message() {
    let mut f = gap_fixture(POSITIONS_FOR_1);
    assert!(gap_error(&mut f).is_some());

    f.state().reload_config_from_contents(
        &POSITIONS_FOR_1.replace("position = [0, 0]\n", "position = [0, 0]\nscale = 1.25\n"),
    );

    assert_eq!(gap_error(&mut f), None);

    // Only the udev render loop drains the queued mode pick.
    f.state().pending_mode_changes.clear();
}

#[test]
fn turning_the_second_output_off_clears_the_message_and_on_brings_it_back() {
    let mut f = gap_fixture(POSITIONS_FOR_1);
    assert!(gap_error(&mut f).is_some());

    set_enabled(&mut f, "HEADLESS-1", false);
    assert_eq!(gap_error(&mut f), None);

    set_enabled(&mut f, "HEADLESS-1", true);
    assert!(gap_error(&mut f).is_some());
}

#[test]
fn unplugging_the_second_output_clears_the_message() {
    let mut f = Fixture::with_config(config(POSITIONS_FOR_1));
    f.add_output_sized(0, ONE_PANEL_1_25, PANEL_MM);
    let right = f.add_output(1, (1920, 1080));
    assert!(gap_error(&mut f).is_some());

    f.remove_output(&right);

    assert_eq!(gap_error(&mut f), None);
}

#[test]
fn a_scale_a_client_sets_ends_the_message() {
    let mut f = gap_fixture(POSITIONS_FOR_1);
    assert!(gap_error(&mut f).is_some());

    set_scale(&mut f, "HEADLESS-0", 1.5);

    assert_eq!(gap_error(&mut f), None);
}

#[test]
fn an_output_on_auto_position_that_no_longer_reaches_a_fixed_one_is_reported() {
    let mut f = Fixture::with_config(config(
        "[[outputs]]\nname = \"HEADLESS-1\"\nposition = [1920, 0]\n",
    ));
    f.add_output_sized(0, ONE_PANEL_1_25, PANEL_MM);
    f.add_output(1, (1920, 1080));

    assert!(gap_error(&mut f).is_some_and(|m| m.contains("HEADLESS-0 at scale 1.25")));
}

#[test]
fn a_mode_that_brings_a_scale_opens_the_gap_and_one_that_takes_it_away_closes_it() {
    // 15.6in at 1080p guesses 1, at 1600p 1.5.
    let mut f = Fixture::with_config(config(POSITIONS_FOR_1));
    let panel = f.add_output_sized(0, (1920, 1080), (344, 194));
    f.add_output(1, (1920, 1080));
    assert_eq!(gap_error(&mut f), None);

    let landed = |size: (i32, i32)| Mode {
        size: size.into(),
        refresh: 60_000,
    };
    f.state().mode_landed(&panel, landed((2560, 1600)));
    assert!(gap_error(&mut f).is_some());

    f.state().mode_landed(&panel, landed((1920, 1080)));
    assert_eq!(gap_error(&mut f), None);
}
