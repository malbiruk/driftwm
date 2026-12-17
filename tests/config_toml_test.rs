use driftwm::canvas::{CAMERA_LIMIT, CanvasBounds, POSITION_LIMIT};
use driftwm::config::{
    Action, BTN_RIGHT, BackgroundKind, BindingContext, CanvasSize, Config, ContinuousAction,
    GestureConfigEntry, GestureTrigger, Modifiers, MouseAction, OutputOutlineSettings,
    RestoreWindows, ThresholdAction, ZoomMin,
};
use smithay::backend::input::AxisSource;
use smithay::input::keyboard::{Keysym, ModifiersState, keysyms};
use smithay::utils::Point;

// ── Modifier helpers ─────────────────────────────────────────────────────

fn mods(alt: bool, ctrl: bool, shift: bool, logo: bool) -> ModifiersState {
    ModifiersState {
        alt,
        ctrl,
        shift,
        logo,
        ..ModifiersState::default()
    }
}

fn logo() -> ModifiersState {
    mods(false, false, false, true)
}

fn alt() -> ModifiersState {
    mods(true, false, false, false)
}

// ── TOML round-trip integration tests ─────────────────────────────────────

#[test]
fn empty_toml_produces_defaults() {
    let config = Config::from_toml("").unwrap();
    // mod_key defaults to Super
    let result = config.lookup(&logo(), Keysym::from(keysyms::KEY_q));
    assert!(
        matches!(result, Some(Action::CloseWindow)),
        "empty config should use Super as mod_key"
    );
}

#[test]
fn toml_mod_key_alt_switches_all_bindings() {
    let config = Config::from_toml("mod_key = \"alt\"").unwrap();
    // Alt+q should now work (not Super+q)
    let result = config.lookup(&alt(), Keysym::from(keysyms::KEY_q));
    assert!(
        matches!(result, Some(Action::CloseWindow)),
        "mod_key=alt should bind Alt+q to CloseWindow"
    );
    // Super+q should NOT be bound
    let result = config.lookup(&logo(), Keysym::from(keysyms::KEY_q));
    assert!(
        result.is_none(),
        "Super+q should not be bound when mod_key=alt"
    );
}

#[test]
fn toml_keybinding_override() {
    let toml = r#"
        [keybindings]
        "Mod+x" = "exec alacritty"
    "#;
    let config = Config::from_toml(toml).unwrap();
    let result = config.lookup(&logo(), Keysym::from(keysyms::KEY_x));
    assert!(
        matches!(result, Some(Action::Exec(s)) if s == "alacritty"),
        "user binding Mod+x should resolve to exec alacritty"
    );
    // Default bindings should still be present
    let result = config.lookup(&logo(), Keysym::from(keysyms::KEY_q));
    assert!(
        matches!(result, Some(Action::CloseWindow)),
        "default Mod+q should still work after adding Mod+x"
    );
}

#[test]
fn toml_keybinding_unbind_with_none() {
    let toml = r#"
        [keybindings]
        "Mod+q" = "none"
    "#;
    let config = Config::from_toml(toml).unwrap();
    let result = config.lookup(&logo(), Keysym::from(keysyms::KEY_q));
    assert!(
        result.is_none(),
        "Mod+q should be unbound after setting to none"
    );
    // Other bindings should still work
    let result = config.lookup(&logo(), Keysym::from(keysyms::KEY_c));
    assert!(
        matches!(result, Some(Action::CenterWindow)),
        "Mod+c should still work after unbinding Mod+q"
    );
}

#[test]
fn toml_mouse_binding_override_anywhere() {
    let toml = r#"
        [mouse.anywhere]
        "Mod+Right" = "pan-viewport"
    "#;
    let config = Config::from_toml(toml).unwrap();
    let result = config.mouse_button_lookup_ctx(&logo(), BTN_RIGHT, BindingContext::Anywhere);
    assert!(
        matches!(result, Some(MouseAction::PanViewport)),
        "Mod+Right in anywhere should resolve to PanViewport"
    );
}

#[test]
fn toml_mouse_binding_unbind_with_none() {
    let toml = r#"
        [mouse.anywhere]
        "Mod+wheel-scroll" = "none"
    "#;
    let config = Config::from_toml(toml).unwrap();
    let result =
        config.mouse_scroll_lookup_ctx(&logo(), AxisSource::Wheel, BindingContext::Anywhere);
    assert!(
        result.is_none(),
        "Mod+wheel-scroll should be unbound after setting to none"
    );
}

#[test]
fn toml_gesture_section_parses() {
    let toml = r#"
        [gestures.anywhere]
        "4-finger-swipe" = "center-nearest"
    "#;
    let config = Config::from_toml(toml).unwrap();
    let entry = config.gesture_lookup(
        &ModifiersState::default(),
        &GestureTrigger::Swipe { fingers: 4 },
        BindingContext::Anywhere,
    );
    assert!(
        entry.is_some(),
        "4-finger-swipe should be bound in gestures.anywhere"
    );
}

#[test]
fn toml_gesture_context_priority() {
    let toml = r#"
        [gestures.on-window]
        "3-finger-swipe" = "move-window"
        [gestures.anywhere]
        "3-finger-swipe" = "pan-viewport"
    "#;
    let config = Config::from_toml(toml).unwrap();
    // on-window should override anywhere
    let entry = config.gesture_lookup(
        &ModifiersState::default(),
        &GestureTrigger::Swipe { fingers: 3 },
        BindingContext::OnWindow,
    );
    assert!(
        matches!(
            entry,
            Some(GestureConfigEntry::Continuous(ContinuousAction::MoveWindow))
        ),
        "on-window should take priority over anywhere"
    );
    // on-canvas should fall back to anywhere
    let entry = config.gesture_lookup(
        &ModifiersState::default(),
        &GestureTrigger::Swipe { fingers: 3 },
        BindingContext::OnCanvas,
    );
    assert!(
        matches!(
            entry,
            Some(GestureConfigEntry::Continuous(
                ContinuousAction::PanViewport
            ))
        ),
        "on-canvas should fall back to anywhere"
    );
}

#[test]
fn toml_touch_thresholds_default_to_the_recognizer_constants() {
    let (config, warnings) = Config::from_toml_collect("").unwrap();
    let th = &config.touch_thresholds;
    assert_eq!(th.swipe_distance_mm, 15.0);
    assert_eq!(th.pinch_in_scale, 0.85);
    assert_eq!(th.pinch_out_scale, 1.15);
    assert_eq!(th.tap_max_ms, 250);
    assert_eq!(th.double_tap_ms, 300);
    assert_eq!(th.hold_ms, 350);
    assert_eq!(th.dead_zone_mm, 2.0);
    assert!(
        warnings.is_empty(),
        "defaults must not warn, got {warnings:?}"
    );
}

#[test]
fn toml_touch_thresholds_can_be_overridden() {
    let toml = r#"
        [touch]
        swipe_threshold = 25.0
        pinch_in_threshold = 0.7
        pinch_out_threshold = 1.4
        tap_time = 180
        double_tap_time = 220
        hold_time = 500
        tap_travel = 3.5
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    let th = &config.touch_thresholds;
    assert_eq!(th.swipe_distance_mm, 25.0);
    assert_eq!(th.pinch_in_scale, 0.7);
    assert_eq!(th.pinch_out_scale, 1.4);
    assert_eq!(th.tap_max_ms, 180);
    assert_eq!(th.double_tap_ms, 220);
    assert_eq!(th.hold_ms, 500);
    assert_eq!(th.dead_zone_mm, 3.5);
    assert!(
        warnings.is_empty(),
        "valid values must not warn, got {warnings:?}"
    );
}

/// The whole point of the separate `[touch]` knobs: a trackpad tune must not
/// silently retune the touchscreen (their swipe units differ), and vice versa.
#[test]
fn toml_touch_thresholds_are_independent_of_gesture_thresholds() {
    let toml = r#"
        [gestures]
        swipe_threshold = 40.0
        pinch_in_threshold = 0.5
        pinch_out_threshold = 2.0
    "#;
    let config = Config::from_toml(toml).unwrap();
    let th = &config.touch_thresholds;
    assert_eq!(th.swipe_distance_mm, 15.0);
    assert_eq!(th.pinch_in_scale, 0.85);
    assert_eq!(th.pinch_out_scale, 1.15);

    let toml = r#"
        [touch]
        swipe_threshold = 40.0
        pinch_in_threshold = 0.5
        pinch_out_threshold = 2.0
    "#;
    let config = Config::from_toml(toml).unwrap();
    let gt = &config.gesture_thresholds;
    assert_eq!(gt.swipe_distance, 12.0);
    assert_eq!(gt.pinch_in_scale, 0.85);
    assert_eq!(gt.pinch_out_scale, 1.15);
}

#[test]
fn toml_touch_thresholds_reject_negatives_with_a_warning() {
    let toml = r#"
        [touch]
        pinch_in_threshold = -0.5
        tap_travel = -1.0
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert_eq!(config.touch_thresholds.pinch_in_scale, 0.0);
    assert_eq!(config.touch_thresholds.dead_zone_mm, 0.0);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("touch.pinch_in_threshold"))
            && warnings.iter().any(|w| w.contains("touch.tap_travel")),
        "a negative value should floor at 0 with a warning, got {warnings:?}"
    );
}

/// `swipe_threshold` is a divisor, not a floored knob: the recognizer rates a
/// swipe's travel as a fraction of it and weighs that against the pinch scales,
/// so 0 would read as infinite swipe progress and starve the pinch rather than
/// hair-trigger the swipe. It falls back to the default instead.
#[test]
fn toml_non_positive_touch_swipe_threshold_falls_back_to_the_default() {
    for value in ["0.0", "-5.0"] {
        let toml = format!("[touch]\nswipe_threshold = {value}\n");
        let (config, warnings) = Config::from_toml_collect(&toml).unwrap();
        assert_eq!(config.touch_thresholds.swipe_distance_mm, 15.0);
        assert!(
            warnings.iter().any(|w| w.contains("touch.swipe_threshold")),
            "{value} should warn, got {warnings:?}"
        );
    }
}

/// The timings are integers, so a negative one must still correct-and-warn like
/// every other numeric key rather than failing the whole file to parse.
#[test]
fn toml_touch_timings_reject_negatives_with_a_warning() {
    let toml = r#"
        [touch]
        tap_time = -1
        hold_time = -200
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert_eq!(config.touch_thresholds.tap_max_ms, 0);
    assert_eq!(config.touch_thresholds.hold_ms, 0);
    assert!(
        warnings.iter().any(|w| w.contains("touch.tap_time"))
            && warnings.iter().any(|w| w.contains("touch.hold_time")),
        "negative timings should floor at 0 with a warning, got {warnings:?}"
    );
}

/// Each device entry resolves into a pattern + connector name, and a device
/// that two entries match takes the earlier entry's output.
#[test]
fn toml_touch_device_entries_parse_and_first_match_wins() {
    let toml = r#"
        [[input.touch.devices]]
        name = "ELAN*Touchscreen"
        map_to_output = "DP-2"

        [[input.touch.devices]]
        name = "/^(ELAN|Wacom)/"
        map_to_output = "HDMI-A-1"
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert!(
        warnings.is_empty(),
        "valid device entries must not warn, got {warnings:?}"
    );
    assert_eq!(config.touch.devices.len(), 2);

    let elan_name = "ELAN1234:00 04F3:2E2E Touchscreen";
    assert!(
        config.touch.devices[1].name.matches(elan_name),
        "the second entry must match the ELAN panel too, or order can't decide anything"
    );
    let elan = config
        .touch
        .device_mapping_for(elan_name)
        .expect("glob must match the real device name");
    assert_eq!(
        elan.map_to_output.as_deref(),
        Some("DP-2"),
        "a device both entries match must take the first entry's output"
    );

    let wacom = config
        .touch
        .device_mapping_for("Wacom HID 2.4in Pen touchscreen")
        .expect("regex must match");
    assert_eq!(wacom.map_to_output.as_deref(), Some("HDMI-A-1"));

    assert!(
        config.touch.device_mapping_for("Logitech K400").is_none(),
        "an unrelated device matches no entry"
    );
}

/// An entry with `map_to_output = "none"` opts that device out of the global
/// pin while the global keeps answering for every other touchscreen.
#[test]
fn toml_touch_device_none_normalizes_to_auto_detect() {
    let toml = r#"
        [input.touch]
        map_to_output = "DP-1"

        [[input.touch.devices]]
        name = "external panel"
        map_to_output = "none"

        [[input.touch.devices]]
        name = "laptop panel*"
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert!(warnings.is_empty(), "got {warnings:?}");
    assert_eq!(config.touch.map_to_output.as_deref(), Some("DP-1"));

    // A glob without `*` is an exact match, like window rules.
    let matched = config
        .touch
        .device_mapping_for("external panel")
        .expect("exact name must match");
    assert!(
        matched.map_to_output.is_none(),
        "\"none\" must normalize to auto-detect, same sentinel as the scalar"
    );
    let other = config
        .touch
        .device_mapping_for("laptop panel touchscreen")
        .expect("wildcard suffix must match");
    assert_eq!(
        other.map_to_output.as_deref(),
        None,
        "an omitted map_to_output is also auto-detect for the matched device"
    );
}

/// A nameless entry can never match anything; keeping it would silently do
/// nothing, so it is dropped with a warning instead — like a window rule with
/// no criteria.
#[test]
fn toml_touch_device_entry_without_name_warns_and_is_dropped() {
    let toml = r#"
        [[input.touch.devices]]
        map_to_output = "DP-2"

        [[input.touch.devices]]
        name = ""
        map_to_output = "DP-3"
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert!(
        config.touch.devices.is_empty(),
        "the nameless entries must be dropped"
    );
    assert!(
        warnings.iter().any(|w| w.contains("input.touch.devices")),
        "a missing or empty name should warn, got {warnings:?}"
    );
}

/// A typoed field inside a device entry must fail loudly (deny_unknown_fields),
/// like every other config table.
#[test]
fn toml_touch_device_entry_rejects_unknown_fields() {
    let toml = r#"
        [[input.touch.devices]]
        name = "panel"
        output = "DP-2"
    "#;
    assert!(
        Config::from_toml_collect(toml).is_err(),
        "a misspelled field in a device entry must be a parse error"
    );
}

// ── [bindings] disable_defaults ──────────────────────────────────────────

#[test]
fn toml_disable_defaults_keys_clears_default_keybindings_only() {
    let toml = r#"
        [bindings]
        disable_defaults = ["keys"]
        [keybindings]
        "Mod+x" = "close-window"
    "#;
    let config = Config::from_toml(toml).unwrap();

    assert!(
        config
            .lookup(&logo(), Keysym::from(keysyms::KEY_q))
            .is_none(),
        "default Mod+q should be gone when keys defaults are disabled"
    );
    assert!(
        matches!(
            config.lookup(&logo(), Keysym::from(keysyms::KEY_x)),
            Some(Action::CloseWindow)
        ),
        "user-defined Mod+x should still resolve"
    );
    assert!(
        matches!(
            config.mouse_button_lookup_ctx(&alt(), BTN_RIGHT, BindingContext::OnWindow),
            Some(MouseAction::ResizeWindowSnapped)
        ),
        "mouse defaults should survive disabling keys defaults"
    );
    assert!(
        config
            .gesture_lookup(
                &ModifiersState::default(),
                &GestureTrigger::Swipe { fingers: 3 },
                BindingContext::Anywhere,
            )
            .is_some(),
        "gesture defaults should survive disabling keys defaults"
    );
}

#[test]
fn toml_disable_defaults_mouse_clears_default_mouse_bindings_only() {
    let toml = r#"
        [bindings]
        disable_defaults = ["mouse"]
    "#;
    let config = Config::from_toml(toml).unwrap();

    assert!(
        config
            .mouse_button_lookup_ctx(&alt(), BTN_RIGHT, BindingContext::OnWindow)
            .is_none(),
        "default Alt+RightClick resize should be gone when mouse defaults are disabled"
    );
    assert!(
        matches!(
            config.lookup(&logo(), Keysym::from(keysyms::KEY_q)),
            Some(Action::CloseWindow)
        ),
        "key defaults should survive disabling mouse defaults"
    );
}

#[test]
fn toml_disable_defaults_gestures_clears_default_gestures_only() {
    let toml = r#"
        [bindings]
        disable_defaults = ["gestures"]
    "#;
    let config = Config::from_toml(toml).unwrap();

    assert!(
        config
            .gesture_lookup(
                &ModifiersState::default(),
                &GestureTrigger::Swipe { fingers: 3 },
                BindingContext::Anywhere,
            )
            .is_none(),
        "default 3-finger swipe should be gone when gesture defaults are disabled"
    );
    assert!(
        matches!(
            config.lookup(&logo(), Keysym::from(keysyms::KEY_q)),
            Some(Action::CloseWindow)
        ),
        "key defaults should survive disabling gesture defaults"
    );
}

#[test]
fn toml_disable_defaults_touch_clears_default_touch_bindings_only() {
    let toml = r#"
        [bindings]
        disable_defaults = ["touch"]
        [touch.on-canvas]
        "1-finger-swipe" = "center-nearest"
    "#;
    let config = Config::from_toml(toml).unwrap();

    assert!(
        config
            .touch_lookup(
                &GestureTrigger::Pinch { fingers: 2 },
                BindingContext::OnCanvas,
            )
            .is_none(),
        "default 2-finger canvas pinch should be gone when touch defaults are disabled"
    );
    assert!(
        config
            .touch_lookup(
                &GestureTrigger::Swipe { fingers: 3 },
                BindingContext::Anywhere,
            )
            .is_none(),
        "default 3-finger touch swipe should be gone when touch defaults are disabled"
    );
    assert_eq!(
        config.touch_lookup(
            &GestureTrigger::Swipe { fingers: 1 },
            BindingContext::OnCanvas,
        ),
        Some(&GestureConfigEntry::Threshold(
            ThresholdAction::CenterNearest
        )),
        "user-defined touch binding should still resolve"
    );
    assert!(
        config
            .gesture_lookup(
                &ModifiersState::default(),
                &GestureTrigger::Swipe { fingers: 3 },
                BindingContext::Anywhere,
            )
            .is_some(),
        "trackpad gesture defaults should survive disabling touch defaults"
    );
    assert!(
        matches!(
            config.lookup(&logo(), Keysym::from(keysyms::KEY_q)),
            Some(Action::CloseWindow)
        ),
        "key defaults should survive disabling touch defaults"
    );
    assert!(
        matches!(
            config.mouse_button_lookup_ctx(&alt(), BTN_RIGHT, BindingContext::OnWindow),
            Some(MouseAction::ResizeWindowSnapped)
        ),
        "mouse defaults should survive disabling touch defaults"
    );
}

#[test]
fn toml_disable_defaults_unknown_category_warns_and_keeps_defaults() {
    let toml = r#"
        [bindings]
        disable_defaults = ["typo"]
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();

    assert!(
        warnings.iter().any(|w| w.contains("typo")),
        "an unknown disable_defaults category should produce a warning, got: {warnings:?}"
    );
    assert!(
        matches!(
            config.lookup(&logo(), Keysym::from(keysyms::KEY_q)),
            Some(Action::CloseWindow)
        ),
        "defaults should be untouched for an unknown category"
    );
}

#[test]
fn toml_old_flat_mouse_section_is_rejected() {
    let toml = r#"
        [mouse]
        "alt+left" = "move-window"
    "#;
    let result = Config::from_toml(toml);
    assert!(
        result.is_err(),
        "old flat [mouse] format should be rejected by deny_unknown_fields"
    );
}

#[test]
fn toml_scalar_overrides() {
    let toml = r#"
        [navigation]
        trackpad_speed = 2.5
        nudge_step = 50
        drift = 0.92

        [zoom]
        step = 1.2
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert!((config.trackpad_speed - 2.5).abs() < f64::EPSILON);
    assert!((config.drift - 0.92).abs() < f64::EPSILON);
    assert_eq!(config.nudge_step, 50);
    assert!((config.zoom_step - 1.2).abs() < f64::EPSILON);
}

#[test]
fn toml_navigation_friction_is_migration_error_not_fatal() {
    // `friction` was renamed to `drift`, but deny_unknown_fields would otherwise
    // make a stale value fail the whole parse — it must degrade to a migration
    // message instead.
    let toml = r#"
        [navigation]
        friction = 0.94
        nudge_step = 42
    "#;
    let (config, warnings) =
        Config::from_toml_collect(toml).expect("friction should not fail the parse");
    assert_eq!(
        config.nudge_step, 42,
        "rest of the config should still apply"
    );
    assert!(
        (config.drift - 0.5).abs() < f64::EPSILON,
        "drift falls back to default"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("friction") && w.contains("drift")),
        "expected a friction→drift migration message, got {warnings:?}"
    );
}

#[test]
fn toml_navigation_animation_speed_is_migration_error_not_fatal() {
    // `[navigation] animation_speed` was renamed to `camera_speed`, but
    // deny_unknown_fields would otherwise make a stale value fail the whole
    // parse — it must degrade to a migration message instead. The value is
    // discarded (not carried over): window effects are tuned separately.
    let toml = r#"
        [navigation]
        animation_speed = 0.8
        nudge_step = 42
    "#;
    let (config, warnings) =
        Config::from_toml_collect(toml).expect("animation_speed should not fail the parse");
    assert_eq!(
        config.nudge_step, 42,
        "rest of the config should still apply"
    );
    assert!(
        (config.camera_speed - 0.3).abs() < f64::EPSILON,
        "camera_speed falls back to default (value not carried over)"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("animation_speed") && w.contains("camera_speed")),
        "expected an animation_speed→camera_speed migration message, got {warnings:?}"
    );
}

#[test]
fn toml_snap_renamed_keys_are_migration_errors_not_fatal() {
    // `same_edge`/`edge_center` were renamed to `corners`/`centers`, but
    // deny_unknown_fields would otherwise make a stale value fail the whole
    // parse — each must degrade to a migration message instead.
    let toml = r#"
        [snap]
        same_edge = true
        edge_center = true
        gap = 20.0
    "#;
    let (config, warnings) =
        Config::from_toml_collect(toml).expect("renamed snap keys should not fail the parse");
    assert_eq!(
        config.snap_gap, 20.0,
        "rest of the config should still apply"
    );
    assert!(
        config.snap_corners && !config.snap_centers,
        "corners/centers fall back to their defaults (corners on, centers off)"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("same_edge") && w.contains("corners")),
        "expected a same_edge→corners migration message, got {warnings:?}"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("edge_center") && w.contains("centers")),
        "expected an edge_center→centers migration message, got {warnings:?}"
    );
}

#[test]
fn toml_outer_gap_omitted_defaults_to_12_not_gap() {
    let toml = r#"
        [snap]
        gap = 20.0
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert_eq!(config.outer_gap_on("eDP-1"), 12.0);
}

#[test]
fn toml_outer_gap_explicit_value_overrides_gap() {
    let toml = r#"
        [snap]
        gap = 20.0
        outer_gap = 3.0
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert_eq!(config.outer_gap_on("eDP-1"), 3.0);
}

#[test]
fn toml_outer_gap_negative_clamps_to_zero_with_warning() {
    let toml = r#"
        [snap]
        outer_gap = -5.0
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert_eq!(config.outer_gap_on("eDP-1"), 0.0);
    assert!(
        warnings.iter().any(|w| w.contains("snap.outer_gap")),
        "expected a snap.outer_gap warning, got {warnings:?}"
    );
}

#[test]
fn toml_zoom_reset_policies_defaults() {
    let config = Config::from_toml("").unwrap();
    assert!(!config.zoom_reset_on_new_window);
    assert!(config.zoom_reset_on_activation);
}

#[test]
fn toml_zoom_reset_policies_can_be_set_independently() {
    let toml = r#"
        [zoom]
        reset_on_new_window = true
        reset_on_activation = false
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert!(config.zoom_reset_on_new_window);
    assert!(!config.zoom_reset_on_activation);
}

#[test]
fn toml_zoom_interact_min_defaults_to_half_without_warning() {
    let (config, warnings) = Config::from_toml_collect("").unwrap();
    assert_eq!(config.zoom_interact_min, 0.5);
    assert!(
        !warnings.iter().any(|w| w.contains("interact_min")),
        "the default must parse warning-free, got {warnings:?}"
    );
}

#[test]
fn toml_zoom_interact_min_valid_value_parses_without_warning() {
    let toml = r#"
        [zoom]
        interact_min = 0.3
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert!((config.zoom_interact_min - 0.3).abs() < f64::EPSILON);
    assert!(
        !warnings.iter().any(|w| w.contains("interact_min")),
        "a valid in-range value must not warn, got {warnings:?}"
    );
}

#[test]
fn toml_zoom_interact_min_above_max_clamps_to_one_with_warning() {
    let toml = r#"
        [zoom]
        interact_min = 2.0
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert!((config.zoom_interact_min - 1.0).abs() < f64::EPSILON);
    assert!(
        warnings.iter().any(|w| w.contains("interact_min")),
        "an above-max value should clamp with a warning, got {warnings:?}"
    );
}

#[test]
fn toml_zoom_interact_min_negative_clamps_to_zero_with_warning() {
    let toml = r#"
        [zoom]
        interact_min = -1.0
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert_eq!(config.zoom_interact_min, 0.0);
    assert!(
        warnings.iter().any(|w| w.contains("interact_min")),
        "a negative value should clamp with a warning, got {warnings:?}"
    );
}

fn zoom_toml(body: &str) -> (Config, Vec<String>) {
    Config::from_toml_collect(&format!("[zoom]\n{body}\n")).unwrap()
}

#[test]
fn toml_zoom_max_defaults_to_native_without_warning() {
    let (config, warnings) = Config::from_toml_collect("").unwrap();
    assert_eq!(config.zoom_max, 1.0);
    assert!(warnings.is_empty(), "got {warnings:?}");
}

#[test]
fn toml_zoom_max_takes_integers_and_floats() {
    for body in ["max = 4", "max = 4.0"] {
        let (config, warnings) = zoom_toml(body);
        assert_eq!(config.zoom_max, 4.0, "{body}");
        assert!(warnings.is_empty(), "{body}: got {warnings:?}");
    }
}

#[test]
fn toml_zoom_max_outside_its_range_clamps_with_a_warning() {
    for (body, expected) in [
        ("max = 0.5", 1.0),
        ("max = 1000", 8.0),
        ("max = inf", 8.0),
        ("max = nan", 1.0),
    ] {
        let (config, warnings) = zoom_toml(body);
        assert_eq!(config.zoom_max, expected, "{body}");
        assert!(
            warnings.iter().any(|w| w.contains("zoom.max")),
            "{body}: got {warnings:?}"
        );
    }
}

#[test]
fn toml_zoom_min_defaults_to_fit_without_warning() {
    let (config, warnings) = Config::from_toml_collect("").unwrap();
    assert_eq!(config.zoom_min, ZoomMin::Fit);
    assert!(warnings.is_empty(), "got {warnings:?}");
}

#[test]
fn toml_zoom_min_names_fit_or_a_fixed_floor_without_warning() {
    for (body, expected) in [
        ("min = \"fit\"", ZoomMin::Fit),
        ("min = 0.25", ZoomMin::Fixed(0.25)),
        ("min = 0", ZoomMin::Fixed(0.0)),
        ("min = 1", ZoomMin::Fixed(1.0)),
    ] {
        let (config, warnings) = zoom_toml(body);
        assert_eq!(config.zoom_min, expected, "{body}");
        assert!(warnings.is_empty(), "{body}: got {warnings:?}");
    }
}

#[test]
fn toml_zoom_min_outside_its_range_clamps_with_a_warning() {
    for (body, expected) in [("min = 1.5", 1.0), ("min = -1", 0.0)] {
        let (config, warnings) = zoom_toml(body);
        assert_eq!(config.zoom_min, ZoomMin::Fixed(expected), "{body}");
        assert!(
            warnings.iter().any(|w| w.contains("zoom.min")),
            "{body}: got {warnings:?}"
        );
    }
}

#[test]
fn toml_zoom_min_unknown_name_or_nan_falls_back_to_fit_with_a_warning() {
    for body in ["min = \"foo\"", "min = nan"] {
        let (config, warnings) = zoom_toml(body);
        assert_eq!(config.zoom_min, ZoomMin::Fit, "{body}");
        assert!(
            warnings.iter().any(|w| w.contains("zoom.min")),
            "{body}: got {warnings:?}"
        );
    }
}

#[test]
fn toml_zoom_min_of_another_type_fails_the_parse() {
    assert!(Config::from_toml_collect("[zoom]\nmin = true\n").is_err());
}

#[test]
fn toml_zoom_interact_min_a_fixed_floor_cannot_go_below_warns() {
    for body in [
        "interact_min = 0.3\nmin = 0.5",
        "interact_min = 0.5\nmin = 0.5",
    ] {
        let (config, warnings) = zoom_toml(body);
        assert!(
            warnings.iter().any(|w| w.contains("never reached")),
            "{body}: got {warnings:?}"
        );
        assert_eq!(config.zoom_min, ZoomMin::Fixed(0.5), "the floor is kept");
    }
}

#[test]
fn toml_zoom_interact_min_reachable_or_off_does_not_warn() {
    for body in [
        "min = 0.6",
        "interact_min = 0\nmin = 0.5",
        "interact_min = 0.3\nmin = \"fit\"",
        "interact_min = 0.5\nmin = 0.25",
    ] {
        let (_, warnings) = zoom_toml(body);
        assert!(warnings.is_empty(), "{body}: got {warnings:?}");
    }
}

#[test]
fn toml_auto_navigate_on_close_defaults_true() {
    let config = Config::from_toml("").unwrap();
    assert!(config.auto_navigate_on_close);
}

#[test]
fn toml_auto_navigate_on_close_can_be_disabled() {
    let toml = r#"
        [navigation]
        auto_navigate_on_close = false
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert!(!config.auto_navigate_on_close);
}

#[test]
fn toml_auto_navigate_on_click_defaults_false() {
    let config = Config::from_toml("").unwrap();
    assert!(!config.auto_navigate_on_click);
}

#[test]
fn toml_auto_navigate_on_click_can_be_enabled() {
    let toml = r#"
        [navigation]
        auto_navigate_on_click = true
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert!(config.auto_navigate_on_click);
}

fn home_toml(value: &str) -> Result<(Config, Vec<String>), toml::de::Error> {
    Config::from_toml_collect(&format!("[navigation]\nhome = {value}\nnudge_step = 42\n"))
}

fn bookmark_toml(value: &str) -> Result<(Config, Vec<String>), toml::de::Error> {
    Config::from_toml_collect(&format!("[navigation.bookmarks]\nb = {value}\n"))
}

#[test]
fn toml_home_defaults_to_the_origin_without_warning() {
    let (config, warnings) = Config::from_toml_collect("").unwrap();
    assert_eq!(config.home, Point::from((0.0, 0.0)));
    assert!(warnings.is_empty(), "got {warnings:?}");
}

/// Written Y-up, as bookmarks and anchors are; the camera limit itself loads.
#[test]
fn toml_home_takes_a_y_up_canvas_point() {
    let cam = CAMERA_LIMIT;
    for (value, expected) in [
        ("[3000, -2000]".to_string(), (3000.0, 2000.0)),
        ("[-1.5, 2.5]".to_string(), (-1.5, -2.5)),
        (format!("[{cam:?}, {:?}]", -cam), (cam, cam)),
    ] {
        let (config, warnings) = home_toml(&value).unwrap();
        assert_eq!(config.home, Point::from(expected), "{value}");
        assert!(warnings.is_empty(), "{value}: got {warnings:?}");
    }
}

/// What a bookmark does with the same value: a warning, and the value is not
/// used. Home stays the origin and the rest of the section loads.
#[test]
fn toml_home_non_finite_or_past_the_camera_limit_warns_and_stays_the_origin() {
    let past = CAMERA_LIMIT + 1.0;
    for (value, why) in [
        ("[nan, 0.0]".to_string(), "non-finite"),
        ("[0.0, inf]".to_string(), "non-finite"),
        (format!("[{past:?}, 0.0]"), "must be within"),
        (format!("[0.0, {:?}]", -past), "must be within"),
    ] {
        let (config, warnings) = home_toml(&value).unwrap();
        assert_eq!(config.home, Point::from((0.0, 0.0)), "{value}");
        assert_eq!(config.nudge_step, 42, "{value}: the section still loads");
        assert!(
            warnings.len() == 1 && warnings[0].contains("home") && warnings[0].contains(why),
            "{value}: got {warnings:?}"
        );

        let (config, warnings) = bookmark_toml(&value).unwrap();
        assert!(config.navigation_bookmarks.is_empty(), "bookmark {value}");
        assert!(
            warnings.len() == 1 && warnings[0].contains(why),
            "bookmark {value}: got {warnings:?}"
        );
    }
}

/// One number, or anything but numbers, fails the parse, for home as for a
/// bookmark. Three numbers load as their first two, as a bookmark's do: the
/// TOML reader stops after the two it was asked for.
#[test]
fn toml_home_of_another_shape_parses_as_a_bookmark_does() {
    for value in ["[1]", "[\"a\", \"b\"]", "\"origin\"", "true"] {
        assert!(home_toml(value).is_err(), "{value}");
        assert!(bookmark_toml(value).is_err(), "bookmark {value}");
    }

    let (config, warnings) = home_toml("[1, 2, 3]").unwrap();
    assert_eq!(config.home, Point::from((1.0, -2.0)));
    assert!(warnings.is_empty(), "got {warnings:?}");
    let (config, warnings) = bookmark_toml("[1, 2, 3]").unwrap();
    assert_eq!(config.navigation_bookmarks["b"], [1.0, 2.0]);
    assert!(warnings.is_empty(), "bookmark: got {warnings:?}");
}

fn canvas_toml(size: &str) -> Result<(Config, Vec<String>), toml::de::Error> {
    Config::from_toml_collect(&format!("[canvas]\nsize = {size}\n"))
}

fn fixed(w: f64, h: f64) -> CanvasSize {
    CanvasSize::Fixed(CanvasBounds::fixed(w, h))
}

#[test]
fn toml_canvas_size_defaults_to_infinite_without_warning() {
    let (config, warnings) = Config::from_toml_collect("").unwrap();
    assert_eq!(config.canvas_size, CanvasSize::Infinite);
    assert!(warnings.is_empty(), "got {warnings:?}");
}

#[test]
fn toml_canvas_size_takes_its_three_shapes_without_warning() {
    let limit = POSITION_LIMIT as f64;
    let around_the_origin = CanvasSize::Fixed(CanvasBounds {
        left: -2000.0,
        top: -1500.0,
        right: 2000.0,
        bottom: 1500.0,
    });
    for (value, expected) in [
        ("\"infinite\"".to_string(), CanvasSize::Infinite),
        ("\"windows\"".to_string(), CanvasSize::Windows),
        ("[4000, 3000]".to_string(), around_the_origin),
        ("[4000.0, 3000.0]".to_string(), around_the_origin),
        ("[1, 1]".to_string(), fixed(1.0, 1.0)),
        (format!("[{limit:?}, 5]"), fixed(limit, 5.0)),
    ] {
        let (config, warnings) = canvas_toml(&value).unwrap();
        assert_eq!(config.canvas_size, expected, "{value}");
        assert!(warnings.is_empty(), "{value}: got {warnings:?}");
    }
}

#[test]
fn toml_canvas_size_rounds_a_fraction_and_holds_the_limit_each_with_a_notice() {
    let limit = POSITION_LIMIT as f64;
    for (value, expected, why) in [
        ("[4000.4, 3000]", fixed(4000.0, 3000.0), "whole"),
        ("[4000, 2999.5]", fixed(4000.0, 3000.0), "whole"),
        ("[1.4, 7]", fixed(1.0, 7.0), "whole"),
        ("[1e20, 7]", fixed(limit, 7.0), "maximum"),
    ] {
        let (config, warnings) = canvas_toml(value).unwrap();
        assert_eq!(config.canvas_size, expected, "{value}");
        assert!(
            warnings.len() == 1 && warnings[0].contains("canvas.size") && warnings[0].contains(why),
            "{value}: got {warnings:?}"
        );
    }
}

#[test]
fn toml_canvas_size_zero_negative_non_finite_or_unknown_warns_and_stays_infinite() {
    for value in [
        "[0, 3000]",
        "[4000, -1]",
        "[0.5, 3000]",
        "[nan, 3000]",
        "[4000, inf]",
        "\"huge\"",
        "\"\"",
    ] {
        let (config, warnings) = canvas_toml(value).unwrap();
        assert_eq!(config.canvas_size, CanvasSize::Infinite, "{value}");
        assert!(
            warnings.len() == 1 && warnings[0].contains("canvas.size"),
            "{value}: got {warnings:?}"
        );
    }
}

/// As for `[zoom] min`, three numbers included.
#[test]
fn toml_canvas_size_of_another_type_fails_the_parse() {
    for value in [
        "true",
        "4000",
        "[4000]",
        "[1, 2, 3]",
        "[\"a\", \"b\"]",
        "{ w = 1, h = 2 }",
    ] {
        assert!(canvas_toml(value).is_err(), "{value}");
    }
}

fn home_and_canvas_toml(home: &str, size: &str) -> (Config, Vec<String>) {
    Config::from_toml_collect(&format!(
        "[navigation]\nhome = {home}\n[canvas]\nsize = {size}\n"
    ))
    .unwrap()
}

/// Kept as written: navigation is never held to the canvas. A canvas of
/// 5 x 3 reaches x -2 to 3 and, Y-up, y -2 to 1: its odd row lies below.
#[test]
fn toml_home_outside_a_fixed_canvas_is_kept_with_one_notice() {
    for (home, size, expected) in [
        ("[3000, -2000]", "[4000, 3000]", (3000.0, 2000.0)),
        ("[3, 2]", "[5, 3]", (3.0, -2.0)),
        ("[0, -3]", "[5, 3]", (0.0, 3.0)),
    ] {
        let (config, warnings) = home_and_canvas_toml(home, size);
        assert_eq!(config.home, Point::from(expected), "{home} in {size}");
        assert!(
            warnings.len() == 1 && warnings[0].contains("home"),
            "{home} in {size}: got {warnings:?}"
        );
    }
}

#[test]
fn toml_home_inside_or_on_the_edge_of_a_canvas_or_with_no_fixed_size_says_nothing() {
    for (home, size) in [
        ("[2000, -1500]", "[4000, 3000]"),
        ("[-2000, 1500]", "[4000, 3000]"),
        ("[3, -2]", "[5, 3]"),
        ("[-2, 1]", "[5, 3]"),
        ("[3000, -2000]", "\"windows\""),
        ("[3000, -2000]", "\"infinite\""),
    ] {
        let (_, warnings) = home_and_canvas_toml(home, size);
        assert!(warnings.is_empty(), "{home} in {size}: got {warnings:?}");
    }
}

#[test]
fn toml_canvas_void_and_outline_default_to_black_and_a_gray_line() {
    let (config, warnings) = Config::from_toml_collect("").unwrap();
    assert!(config.canvas_void);
    assert_eq!(
        config.canvas_outline,
        OutputOutlineSettings {
            color: [0x77, 0x76, 0x7B, 0xFF],
            thickness: 1,
            opacity: 1.0,
        }
    );
    assert!(warnings.is_empty(), "got {warnings:?}");
}

/// Read whatever the size, and dormant without a warning while it is infinite.
#[test]
fn toml_canvas_void_and_outline_keys_are_read_without_warning() {
    for size in ["", "size = \"infinite\"\n", "size = [4000, 3000]\n"] {
        let (config, warnings) = Config::from_toml_collect(&format!(
            "[canvas]\n{size}void = false\n\n[canvas.outline]\ncolor = \"#ff000080\"\n\
             thickness = 3\nopacity = 0.25\n"
        ))
        .unwrap();
        assert!(!config.canvas_void, "{size}");
        assert_eq!(
            config.canvas_outline,
            OutputOutlineSettings {
                color: [0xFF, 0x00, 0x00, 0x80],
                thickness: 3,
                opacity: 0.25,
            },
            "{size}"
        );
        assert!(warnings.is_empty(), "{size}: got {warnings:?}");
    }
}

/// The two tables share a parser, and each warning names the table it came
/// from.
#[test]
fn toml_outline_warnings_name_their_own_table() {
    for (section, other) in [
        ("canvas.outline", "output.outline"),
        ("output.outline", "canvas.outline"),
    ] {
        for (key, value) in [
            ("color", "\"white\""),
            ("thickness", "-1"),
            ("opacity", "2.0"),
        ] {
            let (config, warnings) =
                Config::from_toml_collect(&format!("[{section}]\n{key} = {value}\n")).unwrap();
            assert!(
                warnings.len() == 1
                    && warnings[0].contains(section)
                    && !warnings[0].contains(other),
                "[{section}] {key} = {value}: got {warnings:?}"
            );
            let untouched = if other == "canvas.outline" {
                &config.canvas_outline
            } else {
                &config.output_outline
            };
            assert_eq!(*untouched, OutputOutlineSettings::default(), "[{other}]");
        }
    }
}

#[test]
fn toml_resize_on_border_defaults_true() {
    let config = Config::from_toml("").unwrap();
    assert!(config.resize_on_border);
}

#[test]
fn toml_resize_on_border_can_be_disabled() {
    let toml = r#"
        [mouse]
        resize_on_border = false
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert!(!config.resize_on_border);
}

/// `[session] restore_windows` from `toml`, and the warnings the load raised.
fn session_restore_windows(toml: &str) -> (RestoreWindows, Vec<String>) {
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    (config.session.restore_windows, warnings)
}

/// The bool forms keep their meaning, without a warning.
#[test]
fn toml_session_restore_windows_bools_parse_warning_free() {
    assert_eq!(
        session_restore_windows("[session]\nrestore_windows = true\n"),
        (RestoreWindows::StandIn, vec![])
    );
    assert_eq!(
        session_restore_windows("[session]\nrestore_windows = false\n"),
        (RestoreWindows::Off, vec![])
    );
}

/// `"relaunch"` names the mode that relaunches restored windows at session start.
#[test]
fn toml_session_restore_windows_named_relaunch_parses_to_relaunch() {
    assert_eq!(
        session_restore_windows("[session]\nrestore_windows = \"relaunch\"\n"),
        (RestoreWindows::Relaunch, vec![])
    );
}

/// A misspelled mode warns once and keeps the default, so a typo never costs
/// the restored windows.
#[test]
fn toml_session_restore_windows_unknown_name_warns_and_keeps_stand_ins() {
    let (mode, warnings) = session_restore_windows("[session]\nrestore_windows = \"launch\"\n");
    assert_eq!(mode, RestoreWindows::StandIn);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("restore_windows") && warnings[0].contains("launch"),
        "the warning must name the field and the value: {warnings:?}"
    );
}

#[test]
fn toml_session_restore_windows_defaults_to_stand_ins() {
    assert_eq!(
        session_restore_windows(""),
        (RestoreWindows::StandIn, vec![])
    );
}

#[test]
fn toml_invalid_keybinding_is_skipped() {
    let toml = r#"
        [keybindings]
        "Mod+nonexistent_key_xyz" = "close-window"
        "Mod+c" = "center-window"
    "#;
    let config = Config::from_toml(toml).unwrap();
    // Valid binding should still work
    let result = config.lookup(&logo(), Keysym::from(keysyms::KEY_c));
    assert!(matches!(result, Some(Action::CenterWindow)));
}

#[test]
fn toml_invalid_action_is_skipped() {
    let toml = r#"
        [keybindings]
        "Mod+y" = "not-a-real-action"
        "Mod+c" = "center-window"
    "#;
    let config = Config::from_toml(toml).unwrap();
    // The invalid action binding should be skipped
    let result = config.lookup(&logo(), Keysym::from(keysyms::KEY_y));
    assert!(result.is_none());
    // Valid binding should still work
    let result = config.lookup(&logo(), Keysym::from(keysyms::KEY_c));
    assert!(matches!(result, Some(Action::CenterWindow)));
}

#[test]
fn toml_deny_unknown_fields() {
    let toml = "typo_field = \"oops\"";
    let result = Config::from_toml(toml);
    assert!(
        result.is_err(),
        "unknown top-level field should be rejected"
    );
}

#[test]
fn cycle_hold_modifier_follows_forward_binding() {
    // Default Alt+Tab cycling → the hold modifier (released to commit) is Alt.
    let config = Config::from_toml("").unwrap();
    assert_eq!(
        config.cycle_hold,
        Modifiers {
            alt: true,
            ..Modifiers::EMPTY
        }
    );

    // Rebinding cycle-windows forward moves the hold modifier with it — any
    // modifier works now, not just alt/ctrl. (Unbind the default so there's a
    // single forward binding.)
    let toml = r#"
        [keybindings]
        "alt+tab" = "none"
        "super+grave" = "cycle-windows forward"
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert_eq!(
        config.cycle_hold,
        Modifiers {
            logo: true,
            ..Modifiers::EMPTY
        }
    );
}

#[test]
fn toml_background_new_form_wallpaper() {
    let toml = r#"
        [background]
        type = "wallpaper"
        path = "~/Pictures/wp.png"
    "#;
    let config = Config::from_toml(toml).unwrap();
    match config.background.kind {
        BackgroundKind::Wallpaper(path) => {
            assert!(!path.starts_with("~"), "tilde should be expanded");
            assert!(path.ends_with("/Pictures/wp.png"));
        }
        other => panic!("expected BackgroundKind::Wallpaper, got {other:?}"),
    }
}

#[test]
fn toml_background_unknown_type_falls_back_to_default() {
    let toml = r#"
        [background]
        type = "video"
        path = "~/v.mp4"
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert_eq!(config.background.kind, BackgroundKind::Default);
}

#[test]
fn toml_background_new_form_shader() {
    let toml = r#"
        [background]
        type = "shader"
        path = "~/shaders/my.glsl"
    "#;
    let config = Config::from_toml(toml).unwrap();
    match config.background.kind {
        BackgroundKind::Shader { path, texture } => {
            assert!(!path.starts_with("~"), "tilde should be expanded");
            assert!(path.ends_with("/shaders/my.glsl"));
            assert_eq!(texture, None);
        }
        other => panic!("expected BackgroundKind::Shader, got {other:?}"),
    }
}

#[test]
fn toml_background_shader_with_texture() {
    let toml = r#"
        [background]
        type = "shader"
        path = "~/shaders/my.glsl"
        texture = "~/Pictures/tex.png"
    "#;
    let config = Config::from_toml(toml).unwrap();
    match config.background.kind {
        BackgroundKind::Shader { path, texture } => {
            assert!(path.ends_with("/shaders/my.glsl"));
            let texture = texture.expect("texture should be set");
            assert!(!texture.starts_with("~"), "tilde should be expanded");
            assert!(texture.ends_with("/Pictures/tex.png"));
        }
        other => panic!("expected BackgroundKind::Shader, got {other:?}"),
    }
}

#[test]
fn toml_background_transparent_shader_parses() {
    let toml = r#"
        [background]
        type = "shader"
        path = "~/shaders/my.glsl"
        transparent_shader = true
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert!(config.background.transparent_shader);
}

#[test]
fn toml_background_transparent_shader_defaults_false() {
    let toml = r#"
        [background]
        type = "shader"
        path = "~/shaders/my.glsl"
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert!(!config.background.transparent_shader);
}

#[test]
fn toml_background_new_form_tile() {
    let toml = r#"
        [background]
        type = "tile"
        path = "~/Pictures/tile.png"
    "#;
    let config = Config::from_toml(toml).unwrap();
    match config.background.kind {
        BackgroundKind::Tile(path) => {
            assert!(!path.starts_with("~"), "tilde should be expanded");
            assert!(path.ends_with("/Pictures/tile.png"));
        }
        other => panic!("expected BackgroundKind::Tile, got {other:?}"),
    }
}

#[test]
fn toml_background_type_without_path_falls_back_to_default() {
    let toml = r#"
        [background]
        type = "wallpaper"
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert_eq!(config.background.kind, BackgroundKind::Default);
}

#[test]
fn toml_background_none() {
    let toml = r#"
        [background]
        type = "none"
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert_eq!(config.background.kind, BackgroundKind::None);
}

#[test]
fn toml_background_none_ignores_path() {
    let toml = r#"
        [background]
        type = "none"
        path = "~/Pictures/ignored.png"
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert_eq!(config.background.kind, BackgroundKind::None);
}

#[test]
fn toml_gesture_anywhere_only_not_on_window() {
    let toml = r#"
        [gestures.on-window]
        "3-finger-swipe" = "move-window"
        [gestures.anywhere]
        "3-finger-swipe" = "pan-viewport"
    "#;
    let config = Config::from_toml(toml).unwrap();
    // Query with Anywhere context — should return the anywhere binding, not on-window
    let entry = config.gesture_lookup(
        &ModifiersState::default(),
        &GestureTrigger::Swipe { fingers: 3 },
        BindingContext::Anywhere,
    );
    assert!(
        matches!(
            entry,
            Some(GestureConfigEntry::Continuous(
                ContinuousAction::PanViewport
            ))
        ),
        "Anywhere context should return the anywhere binding, not on-window"
    );
}

#[test]
fn toml_decoration_opacity_defaults_to_opaque_with_blur_off() {
    let config = Config::from_toml("").unwrap();
    assert_eq!(config.decorations.opacity, 1.0);
    assert_eq!(config.decorations.opacity_focused, 1.0);
    assert!(!config.decorations.blur);
}

#[test]
fn toml_decoration_opacity_and_blur_round_trip() {
    let toml = r#"
        [decorations]
        opacity = 0.6
        opacity_focused = 0.9
        blur = true
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert_eq!(config.decorations.opacity, 0.6);
    assert_eq!(config.decorations.opacity_focused, 0.9);
    assert!(config.decorations.blur);
}

#[test]
fn toml_decoration_opacity_above_one_clamps_with_a_warning() {
    let toml = r#"
        [decorations]
        opacity = 1.5
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert_eq!(config.decorations.opacity, 1.0);
    assert!(
        warnings.iter().any(|w| w.contains("decorations.opacity")),
        "an out-of-range opacity should clamp with a warning, got {warnings:?}"
    );
}

#[test]
fn backend_gpu_selection_defaults_to_auto_and_all() {
    use driftwm::config::{GpuScope, RenderGpu};
    let config = Config::from_toml("").unwrap();
    assert_eq!(config.backend.render_gpu, RenderGpu::Auto);
    assert_eq!(config.backend.gpus, GpuScope::All);
}

#[test]
fn backend_gpu_selection_parses_every_form() {
    use driftwm::config::{GpuScope, RenderGpu};
    let cases = [
        ("integrated", RenderGpu::Integrated),
        ("discrete", RenderGpu::Discrete),
        ("auto", RenderGpu::Auto),
        (
            "/dev/dri/card1",
            RenderGpu::Path("/dev/dri/card1".to_string()),
        ),
    ];
    for (value, expected) in cases {
        let toml = format!("[backend]\nrender_gpu = \"{value}\"\ngpus = \"render\"\n");
        let (config, warnings) = Config::from_toml_collect(&toml).unwrap();
        assert_eq!(config.backend.render_gpu, expected, "{value}");
        assert_eq!(config.backend.gpus, GpuScope::RenderOnly);
        assert!(warnings.is_empty(), "{value}: {warnings:?}");
    }
}

#[test]
fn backend_gpu_selection_rejects_unknown_values_with_a_warning() {
    use driftwm::config::{GpuScope, RenderGpu};
    let (config, warnings) =
        Config::from_toml_collect("[backend]\nrender_gpu = \"nvidia\"\ngpus = \"both\"\n").unwrap();
    assert_eq!(config.backend.render_gpu, RenderGpu::Auto);
    assert_eq!(config.backend.gpus, GpuScope::All);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
}

#[test]
fn nested_with_no_mod_key_binds_alt() {
    let (config, _) = Config::from_toml_collect_for("", true).unwrap();
    assert!(matches!(
        config.lookup(&alt(), Keysym::from(keysyms::KEY_q)),
        Some(Action::CloseWindow)
    ));
    assert!(
        config
            .lookup(&logo(), Keysym::from(keysyms::KEY_q))
            .is_none()
    );
}

#[test]
fn nested_with_mod_key_super_binds_super() {
    let (config, _) = Config::from_toml_collect_for("mod_key = \"super\"", true).unwrap();
    assert!(matches!(
        config.lookup(&logo(), Keysym::from(keysyms::KEY_q)),
        Some(Action::CloseWindow)
    ));
    assert!(
        config
            .lookup(&alt(), Keysym::from(keysyms::KEY_q))
            .is_none()
    );
}

#[test]
fn nested_an_unknown_mod_key_falls_back_to_alt() {
    let (config, warnings) = Config::from_toml_collect_for("mod_key = \"hyper\"", true).unwrap();
    assert!(matches!(
        config.lookup(&alt(), Keysym::from(keysyms::KEY_q)),
        Some(Action::CloseWindow)
    ));
    assert_eq!(warnings.len(), 1, "{warnings:?}");
}

const POWEROFF: &str = "[keybindings]\n\"mod+alt+shift+q\" = \"exec systemctl poweroff\"\n";

fn alt_shift_q(config: &Config) -> Option<&Action> {
    config.lookup(
        &mods(true, false, true, false),
        Keysym::from(keysyms::KEY_q),
    )
}

#[test]
fn nested_a_binding_naming_mod_and_alt_is_skipped_without_a_warning() {
    let (config, warnings) = Config::from_toml_collect_for(POWEROFF, true).unwrap();
    assert_eq!(alt_shift_q(&config), Some(&Action::SuspendWindow));
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn with_mod_key_alt_a_binding_naming_mod_and_alt_is_skipped_with_a_warning() {
    let (config, warnings) =
        Config::from_toml_collect(&format!("mod_key = \"alt\"\n{POWEROFF}")).unwrap();
    assert_eq!(alt_shift_q(&config), Some(&Action::SuspendWindow));
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("mod+alt+shift+q"), "{warnings:?}");
}

/// The error bar names the first warning, so a reload must not shuffle them.
#[test]
fn skipped_bindings_are_warned_about_once_each_and_in_one_order() {
    let toml = r#"
        mod_key = "alt"

        [keybindings]
        "mod+alt+up" = "send-to-output up"
        "mod+alt+down" = "send-to-output down"
        "mod+alt+left" = "send-to-output left"
        "mod+alt+right" = "send-to-output right"

        [[window_rules]]
        app_id = "term"
        pass_keys = ["mod+alt+up"]
    "#;
    for _ in 0..32 {
        let (_, warnings) = Config::from_toml_collect(toml).unwrap();
        let named: Vec<_> = warnings.iter().map(|w| w.split('\'').nth(1)).collect();
        assert_eq!(
            named,
            ["down", "left", "right", "up"]
                .map(|d| format!("mod+alt+{d}"))
                .iter()
                .map(|s| Some(s.as_str()))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn not_nested_a_binding_naming_mod_and_alt_binds_super_and_alt() {
    let (config, warnings) = Config::from_toml_collect(POWEROFF).unwrap();
    assert_eq!(
        config.lookup(&mods(true, false, true, true), Keysym::from(keysyms::KEY_q)),
        Some(&Action::Exec("systemctl poweroff".into()))
    );
    assert_eq!(alt_shift_q(&config), None);
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn nested_a_combo_naming_mod_and_alt_changes_no_table() {
    use driftwm::config::{BTN_MIDDLE, PassList};
    let toml = r#"
        [keybindings]
        "mod+alt+q" = "none"
        "mod+alt" = "zoom-out"

        [mouse.on-window]
        "mod+alt+middle" = "fill-window"

        [gestures.anywhere]
        "mod+alt+2-finger-pinch" = "none"

        [[window_rules]]
        app_id = "term"
        pass_keys = ["mod+alt+q"]
        pass_mouse = ["mod+alt+left"]
    "#;
    let (config, warnings) = Config::from_toml_collect_for(toml, true).unwrap();
    let alt_only = Modifiers {
        alt: true,
        ..Modifiers::EMPTY
    };
    let pinch = GestureTrigger::Pinch { fingers: 2 };
    assert_eq!(
        (
            config.lookup(&alt(), Keysym::from(keysyms::KEY_q)),
            config.tap_lookup(&alt_only),
            config.mouse_button_lookup_ctx(&alt(), BTN_MIDDLE, BindingContext::OnWindow),
            config.gesture_lookup(&alt(), &pinch, BindingContext::OnCanvas),
            &config.window_rules[0].pass_keys,
            &config.window_rules[0].pass_mouse,
        ),
        (
            Some(&Action::CloseWindow),
            None,
            Some(&MouseAction::Action(Action::FitWindowSnapped)),
            Some(&GestureConfigEntry::Continuous(ContinuousAction::Zoom)),
            &PassList::None,
            &PassList::None,
        )
    );
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// The order a table's entries come out of the TOML differs from load to load.
#[test]
fn two_spellings_of_one_combo_resolve_the_same_way_on_every_load() {
    use driftwm::config::BTN_MIDDLE;
    let nested = r#"
        [keybindings]
        "mod+q" = "zoom-in"
        "alt+q" = "zoom-out"

        [mouse.on-window]
        "mod+middle" = "fill-window"
        "alt+middle" = "maximize-window"
    "#;
    let spelled_twice = "[keybindings]\n\"super+x\" = \"zoom-in\"\n\"logo+x\" = \"zoom-out\"\n";
    for _ in 0..64 {
        let (config, _) = Config::from_toml_collect_for(nested, true).unwrap();
        assert_eq!(
            config.lookup(&alt(), Keysym::from(keysyms::KEY_q)),
            Some(&Action::ZoomOut)
        );
        assert_eq!(
            config.mouse_button_lookup_ctx(&alt(), BTN_MIDDLE, BindingContext::OnWindow),
            Some(&MouseAction::Action(Action::FitWindow))
        );
        let (config, _) = Config::from_toml_collect(spelled_twice).unwrap();
        assert_eq!(
            config.lookup(&logo(), Keysym::from(keysyms::KEY_x)),
            Some(&Action::ZoomIn)
        );
    }
}
