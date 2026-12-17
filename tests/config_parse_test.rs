use driftwm::config::{
    Action, BTN_BACK, BTN_EXTRA, BTN_FORWARD, BTN_LEFT, BTN_RIGHT, BTN_SIDE, BackgroundKind,
    BindingContext, Config, ContinuousAction, Direction, GestureConfigEntry, LayoutSwitch, ModKey,
    MouseAction, MouseTrigger, ThresholdAction, parse_action, parse_direction,
    parse_gesture_binding, parse_gesture_config_entry, parse_gesture_trigger, parse_key_combo,
    parse_mouse_action, parse_mouse_binding,
};
use smithay::backend::input::AxisSource;
use smithay::input::keyboard::{Keysym, ModifiersState, keysyms};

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

// ── parse_key_combo ───────────────────────────────────────────────────────

#[test]
fn parse_key_combo_mod_expands_to_logo_with_super() {
    let combo = parse_key_combo("Mod+Return", ModKey::Super).unwrap();
    assert!(
        combo.modifiers.logo,
        "Mod should expand to logo with ModKey::Super"
    );
    assert!(!combo.modifiers.alt);
    assert_eq!(combo.sym, Keysym::from(keysyms::KEY_Return));
}

#[test]
fn parse_key_combo_mod_expands_to_alt_with_alt_modkey() {
    let combo = parse_key_combo("Mod+Return", ModKey::Alt).unwrap();
    assert!(
        combo.modifiers.alt,
        "Mod should expand to alt with ModKey::Alt"
    );
    assert!(!combo.modifiers.logo);
    assert_eq!(combo.sym, Keysym::from(keysyms::KEY_Return));
}

#[test]
fn parse_key_combo_literal_alt_is_always_alt() {
    let combo = parse_key_combo("Alt+Tab", ModKey::Super).unwrap();
    assert!(
        combo.modifiers.alt,
        "literal Alt should set alt regardless of mod_key"
    );
    assert!(!combo.modifiers.logo);
    assert_eq!(combo.sym, Keysym::from(keysyms::KEY_Tab));
}

#[test]
fn parse_key_combo_ctrl_shift_combination() {
    let combo = parse_key_combo("Ctrl+Shift+a", ModKey::Super).unwrap();
    assert!(combo.modifiers.ctrl);
    assert!(combo.modifiers.shift);
    assert!(!combo.modifiers.logo);
    assert!(!combo.modifiers.alt);
    assert_eq!(combo.sym, Keysym::from(keysyms::KEY_a));
}

#[test]
fn parse_key_combo_keysym_is_case_insensitive() {
    let lower = parse_key_combo("Mod+Return", ModKey::Super).unwrap();
    let upper = parse_key_combo("Mod+RETURN", ModKey::Super).unwrap();
    assert_eq!(
        lower.sym, upper.sym,
        "keysym lookup should be case insensitive"
    );
}

#[test]
fn parse_key_combo_unknown_keysym_is_error() {
    let result = parse_key_combo("Mod+nonexistent_key", ModKey::Super);
    assert!(result.is_err(), "unknown keysym should return Err");
}

#[test]
fn parse_key_combo_unknown_modifier_is_error() {
    let result = parse_key_combo("Badmod+a", ModKey::Super);
    assert!(result.is_err(), "unknown modifier should return Err");
}

// ── parse_action ──────────────────────────────────────────────────────────

#[test]
fn parse_action_exec_single_word() {
    let result = parse_action("exec foot").unwrap();
    assert!(
        matches!(result, Action::Exec(ref s) if s == "foot"),
        "exec foot should yield Exec(\"foot\")"
    );
}

#[test]
fn parse_action_exec_with_arguments() {
    let result = parse_action("exec sh -c 'echo hello'").unwrap();
    assert!(
        matches!(result, Action::Exec(ref s) if s == "sh -c 'echo hello'"),
        "exec with args should preserve entire argument string"
    );
}

#[test]
fn parse_action_exec_terminal() {
    let result = parse_action("exec-terminal").unwrap();
    assert!(matches!(result, Action::ExecTerminal));
}

#[test]
fn parse_action_exec_launcher() {
    let result = parse_action("exec-launcher").unwrap();
    assert!(matches!(result, Action::ExecLauncher));
}

#[test]
fn parse_action_close_window() {
    let result = parse_action("close-window").unwrap();
    assert!(matches!(result, Action::CloseWindow));
}

#[test]
fn parse_action_suspend_window() {
    assert!(matches!(
        parse_action("suspend-window").unwrap(),
        Action::SuspendWindow
    ));
}

// suspend-window is a plain action, so it maps on the non-keyboard paths too:
// a mouse button wraps it, and a gesture treats it as a threshold action.
#[test]
fn suspend_window_maps_on_mouse_and_gesture_paths() {
    use driftwm::config::GestureTrigger;
    assert!(matches!(
        parse_mouse_action("suspend-window").unwrap(),
        MouseAction::Action(Action::SuspendWindow)
    ));
    let trigger = GestureTrigger::Hold { fingers: 4 };
    let entry = parse_gesture_config_entry(&trigger, "suspend-window").unwrap();
    assert!(matches!(
        entry,
        GestureConfigEntry::Threshold(ThresholdAction::Fixed(Action::SuspendWindow))
    ));
}

#[test]
fn parse_action_nudge_window_up() {
    let result = parse_action("nudge-window up").unwrap();
    assert!(matches!(result, Action::NudgeWindow(Direction::Up)));
}

#[test]
fn parse_action_grow_and_shrink_window() {
    assert!(matches!(
        parse_action("grow-window up").unwrap(),
        Action::GrowWindow(Direction::Up)
    ));
    assert!(matches!(
        parse_action("shrink-window down-right").unwrap(),
        Action::ShrinkWindow(Direction::DownRight)
    ));
    assert!(parse_action("grow-window").is_err());
    assert!(parse_action("shrink-window sideways").is_err());
}

/// `resize-window` on a keybinding is a drag action — point at the two that
/// do work rather than leaving a bare "unknown action".
#[test]
fn resize_window_on_a_keybinding_points_at_the_step_actions() {
    use driftwm::config::GestureTrigger;
    for name in ["resize-window", "resize-window-snapped"] {
        let err = parse_action(name).expect_err("a drag action must not bind to a key");
        assert!(err.contains("grow-window"), "got {err}");
        assert!(matches!(
            parse_mouse_action(name),
            Ok(MouseAction::ResizeWindow | MouseAction::ResizeWindowSnapped)
        ));
        assert!(matches!(
            parse_gesture_config_entry(&GestureTrigger::Swipe { fingers: 3 }, name),
            Ok(GestureConfigEntry::Continuous(_))
        ));
    }
}

/// Held arrows step the size continuously. The fullscreen omission is
/// deliberate: exiting fullscreen and then resizing is visible, where a canvas
/// guard rejecting a fullscreen window would be a silent no-op.
#[test]
fn resize_actions_repeat_and_leave_fullscreen_first() {
    for action in [
        Action::GrowWindow(Direction::Up),
        Action::ShrinkWindow(Direction::Up),
    ] {
        assert!(action.is_repeatable());
        assert!(!action.runs_during_fullscreen());
    }
}

#[test]
fn parse_action_center_nearest_down_left() {
    let result = parse_action("center-nearest down-left").unwrap();
    assert!(matches!(result, Action::CenterNearest(Direction::DownLeft)));
}

#[test]
fn parse_action_focus_nearest_up_right() {
    let result = parse_action("focus-nearest up-right").unwrap();
    assert!(matches!(result, Action::FocusNearest(Direction::UpRight)));
}

#[test]
fn parse_action_focus_nearest_requires_a_direction() {
    assert!(parse_action("focus-nearest").is_err());
}

#[test]
fn parse_action_cycle_windows_forward() {
    let result = parse_action("cycle-windows forward").unwrap();
    assert!(matches!(result, Action::CycleWindows { backward: false }));
}

#[test]
fn parse_action_cycle_windows_backward() {
    let result = parse_action("cycle-windows backward").unwrap();
    assert!(matches!(result, Action::CycleWindows { backward: true }));
}

#[test]
fn parse_action_zoom_in() {
    let result = parse_action("zoom-in").unwrap();
    assert!(matches!(result, Action::ZoomIn));
}

#[test]
fn parse_action_switch_layout_next_prev() {
    assert!(matches!(
        parse_action("switch-layout next").unwrap(),
        Action::SwitchLayout(LayoutSwitch::Next)
    ));
    assert!(matches!(
        parse_action("switch-layout prev").unwrap(),
        Action::SwitchLayout(LayoutSwitch::Prev)
    ));
}

#[test]
fn parse_action_switch_layout_index() {
    assert!(matches!(
        parse_action("switch-layout 2").unwrap(),
        Action::SwitchLayout(LayoutSwitch::Index(2))
    ));
}

#[test]
fn parse_action_switch_layout_invalid_is_error() {
    assert!(parse_action("switch-layout sideways").is_err());
    assert!(parse_action("switch-layout").is_err());
}

#[test]
fn parse_action_unknown_is_error() {
    let result = parse_action("unknown-action");
    assert!(result.is_err(), "unknown action name should return Err");
}

// ── parse_mouse_binding ───────────────────────────────────────────────────

#[test]
fn parse_mouse_binding_mod_left_with_super() {
    let binding = parse_mouse_binding("Mod+Left", ModKey::Super).unwrap();
    assert!(binding.modifiers.logo);
    assert!(!binding.modifiers.shift);
    assert_eq!(binding.trigger, MouseTrigger::Button(BTN_LEFT));
}

#[test]
fn parse_mouse_binding_mod_shift_right_with_super() {
    let binding = parse_mouse_binding("Mod+Shift+Right", ModKey::Super).unwrap();
    assert!(binding.modifiers.logo);
    assert!(binding.modifiers.shift);
    assert_eq!(binding.trigger, MouseTrigger::Button(BTN_RIGHT));
}

#[test]
fn parse_mouse_binding_mod_trackpad_scroll_with_super() {
    let binding = parse_mouse_binding("Mod+trackpad-scroll", ModKey::Super).unwrap();
    assert!(binding.modifiers.logo);
    assert_eq!(binding.trigger, MouseTrigger::TrackpadScroll);
}

#[test]
fn parse_mouse_binding_mod_wheel_scroll_with_super() {
    let binding = parse_mouse_binding("Mod+wheel-scroll", ModKey::Super).unwrap();
    assert!(binding.modifiers.logo);
    assert_eq!(binding.trigger, MouseTrigger::WheelScroll);
}

#[test]
fn parse_mouse_binding_unknown_trigger_is_error() {
    let result = parse_mouse_binding("Mod+BadTrigger", ModKey::Super);
    assert!(result.is_err(), "unknown mouse trigger should return Err");
}

#[test]
fn parse_mouse_binding_back_and_forward() {
    let back = parse_mouse_binding("back", ModKey::Super).unwrap();
    assert!(back.modifiers.is_empty());
    assert_eq!(back.trigger, MouseTrigger::Button(BTN_SIDE));

    let forward = parse_mouse_binding("forward", ModKey::Super).unwrap();
    assert!(forward.modifiers.is_empty());
    assert_eq!(forward.trigger, MouseTrigger::Button(BTN_EXTRA));

    let mod_back = parse_mouse_binding("mod+back", ModKey::Super).unwrap();
    assert!(mod_back.modifiers.logo);
    assert_eq!(mod_back.trigger, MouseTrigger::Button(BTN_SIDE));
}

/// Mice report back and forward under either of two codes, and one binding
/// answers both.
#[test]
fn one_back_or_forward_binding_answers_both_codes_of_its_button() {
    let config = Config::from_toml(
        r#"
[mouse.anywhere]
"back" = "pan-viewport"
"forward" = "focus-nearest"
"#,
    )
    .unwrap();
    let bare = ModifiersState::default();
    for code in [BTN_SIDE, BTN_BACK] {
        assert_eq!(
            config.mouse_button_lookup_ctx(&bare, code, BindingContext::Anywhere),
            Some(&MouseAction::PanViewport),
            "back binding for code {code:#x}"
        );
    }
    for code in [BTN_EXTRA, BTN_FORWARD] {
        assert_eq!(
            config.mouse_button_lookup_ctx(&bare, code, BindingContext::Anywhere),
            Some(&MouseAction::FocusNearest),
            "forward binding for code {code:#x}"
        );
    }
}

// ── parse_mouse_action ────────────────────────────────────────────────────

#[test]
fn parse_mouse_action_move_window() {
    let result = parse_mouse_action("move-window").unwrap();
    assert!(matches!(result, MouseAction::MoveWindow));
}

#[test]
fn parse_mouse_action_move_snapped_windows() {
    let result = parse_mouse_action("move-snapped-windows").unwrap();
    assert!(matches!(result, MouseAction::MoveSnappedWindows));
}

#[test]
fn parse_mouse_action_resize_window() {
    let result = parse_mouse_action("resize-window").unwrap();
    assert!(matches!(result, MouseAction::ResizeWindow));
}

#[test]
fn parse_mouse_action_resize_window_snapped() {
    let result = parse_mouse_action("resize-window-snapped").unwrap();
    assert!(matches!(result, MouseAction::ResizeWindowSnapped));
}

#[test]
fn parse_mouse_action_zoom() {
    let result = parse_mouse_action("zoom").unwrap();
    assert!(matches!(result, MouseAction::Zoom));
}

#[test]
fn parse_mouse_action_adaptive_pan_is_a_drag() {
    let result = parse_mouse_action("adaptive-pan center 500").unwrap();
    assert!(matches!(result, MouseAction::AdaptivePan(_)));
    assert!(result.is_drag());
}

#[test]
fn parse_mouse_action_adaptive_pan_with_bad_arguments_says_what_is_wrong() {
    for (action, problem) in [
        ("adaptive-pan centre 400", "expected 'center' or 'focus'"),
        (
            "adaptive-pan center soon",
            "threshold must be a number (ms)",
        ),
        (
            "adaptive-pan center",
            "expected 'adaptive-pan <center|focus> <ms>'",
        ),
    ] {
        let err = parse_mouse_action(action).unwrap_err();
        assert!(err.contains(problem), "{action}: {err}");
    }
}

#[test]
fn adaptive_pan_swipe_with_bad_arguments_says_what_is_wrong() {
    use driftwm::config::{GestureTrigger, parse_touch_config_entry};
    let swipe = GestureTrigger::Swipe { fingers: 3 };

    let gesture = parse_gesture_config_entry(&swipe, "adaptive-pan center soon").unwrap_err();
    assert!(
        gesture.contains("threshold must be a number (ms)"),
        "{gesture}"
    );
    let touch = parse_touch_config_entry(&swipe, "adaptive-pan centre 400").unwrap_err();
    assert!(touch.contains("expected 'center' or 'focus'"), "{touch}");
}

/// A scroll has no drag for adaptive-pan to time, so only a button takes it.
#[test]
fn adaptive_pan_takes_a_button_trigger_and_no_scroll_trigger() {
    for trigger in ["trackpad-scroll", "wheel-scroll", "wheel-up", "wheel-down"] {
        let toml = format!("[mouse.anywhere]\n\"ctrl+{trigger}\" = \"adaptive-pan center 400\"\n");
        let (_, warnings) = Config::from_toml_collect(&toml).unwrap();
        assert!(
            matches!(warnings.as_slice(), [w] if w.contains("adaptive-pan requires a button trigger")),
            "{trigger}: {warnings:?}"
        );
    }

    let (_, warnings) = Config::from_toml_collect(
        "[mouse.anywhere]\n\"ctrl+right\" = \"adaptive-pan center 400\"\n",
    )
    .unwrap();
    assert!(warnings.is_empty(), "a button: {warnings:?}");
}

#[test]
fn parse_mouse_action_unknown_is_error() {
    let result = parse_mouse_action("bad-action");
    assert!(result.is_err(), "unknown mouse action should return Err");
}

// ── parse_direction ───────────────────────────────────────────────────────

#[test]
fn parse_direction_up() {
    assert_eq!(parse_direction("up").unwrap(), Direction::Up);
}

#[test]
fn parse_direction_down_right() {
    assert_eq!(parse_direction("down-right").unwrap(), Direction::DownRight);
}

#[test]
fn parse_direction_is_case_insensitive() {
    assert_eq!(parse_direction("UP").unwrap(), Direction::Up);
}

#[test]
fn parse_direction_unknown_is_error() {
    let result = parse_direction("diagonal");
    assert!(result.is_err(), "unknown direction should return Err");
}

// ── Default mouse bindings (context-aware) ───────────────────────────────

#[test]
fn default_mouse_bindings_move_window_on_alt_left() {
    let config = Config::default();
    let alt = mods(true, false, false, false);
    let result = config.mouse_button_lookup_ctx(&alt, BTN_LEFT, BindingContext::OnWindow);
    assert!(result.is_some(), "Alt+Left on window should be bound");
    assert!(
        matches!(result.unwrap(), MouseAction::MoveWindow),
        "Alt+Left on window should resolve to MoveWindow"
    );
}

#[test]
fn default_mouse_bindings_move_snapped_windows_on_alt_shift_left() {
    let config = Config::default();
    let alt_shift = mods(true, false, true, false);
    let result = config.mouse_button_lookup_ctx(&alt_shift, BTN_LEFT, BindingContext::OnWindow);
    assert!(result.is_some(), "Alt+Shift+Left on window should be bound");
    assert!(
        matches!(result.unwrap(), MouseAction::MoveSnappedWindows),
        "Alt+Shift+Left on window should resolve to MoveSnappedWindows"
    );
}

#[test]
fn default_mouse_bindings_resize_snapped_on_alt_right() {
    let config = Config::default();
    let alt = mods(true, false, false, false);
    let result = config.mouse_button_lookup_ctx(&alt, BTN_RIGHT, BindingContext::OnWindow);
    assert!(result.is_some(), "Alt+Right on window should be bound");
    assert!(
        matches!(result.unwrap(), MouseAction::ResizeWindowSnapped),
        "Alt+Right on window should resolve to ResizeWindowSnapped"
    );
}

#[test]
fn default_mouse_bindings_resize_window_on_alt_shift_right() {
    let config = Config::default();
    let alt_shift = mods(true, false, true, false);
    let result = config.mouse_button_lookup_ctx(&alt_shift, BTN_RIGHT, BindingContext::OnWindow);
    assert!(
        result.is_some(),
        "Alt+Shift+Right on window should be bound"
    );
    assert!(
        matches!(result.unwrap(), MouseAction::ResizeWindow),
        "Alt+Shift+Right on window should resolve to ResizeWindow"
    );
}

#[test]
fn decoration_resize_snapped_exposed_on_config() {
    let default_config = Config::default();
    assert!(default_config.decoration_resize_snapped);

    let flipped = Config::from_toml("[mouse]\ndecoration_resize_snapped = false").unwrap();
    assert!(!flipped.decoration_resize_snapped);
}

#[test]
fn decoration_fit_snapped_exposed_on_config() {
    let default_config = Config::default();
    assert!(default_config.decoration_fit_snapped);

    let flipped = Config::from_toml("[mouse]\ndecoration_maximize_snapped = false").unwrap();
    assert!(!flipped.decoration_fit_snapped);
}

#[test]
fn default_mouse_bindings_pan_viewport_on_super_left_anywhere() {
    let config = Config::default();
    let result = config.mouse_button_lookup_ctx(&logo(), BTN_LEFT, BindingContext::Anywhere);
    assert!(result.is_some(), "Super+Left anywhere should be bound");
    assert!(
        matches!(result.unwrap(), MouseAction::PanViewport),
        "Super+Left anywhere should resolve to PanViewport"
    );
}

#[test]
fn default_mouse_bindings_zoom_on_super_wheel_scroll() {
    let config = Config::default();
    let result =
        config.mouse_scroll_lookup_ctx(&logo(), AxisSource::Wheel, BindingContext::Anywhere);
    assert!(result.is_some(), "Super+WheelScroll should be bound");
    assert!(
        matches!(result.unwrap(), MouseAction::Zoom),
        "Super+WheelScroll should resolve to Zoom"
    );
}

#[test]
fn default_mouse_bindings_pan_on_super_trackpad_scroll() {
    let config = Config::default();
    let result =
        config.mouse_scroll_lookup_ctx(&logo(), AxisSource::Finger, BindingContext::Anywhere);
    assert!(result.is_some(), "Super+TrackpadScroll should be bound");
    assert!(
        matches!(result.unwrap(), MouseAction::PanViewport),
        "Super+TrackpadScroll should resolve to PanViewport"
    );
}

#[test]
fn default_mouse_bindings_empty_canvas_left_click_pans() {
    let config = Config::default();
    let result = config.mouse_button_lookup_ctx(
        &mods(false, false, false, false),
        BTN_LEFT,
        BindingContext::OnCanvas,
    );
    assert!(
        matches!(result, Some(MouseAction::PanViewport)),
        "Unmodified left click on canvas should resolve to PanViewport"
    );
}

#[test]
fn default_mouse_bindings_context_fallback_to_anywhere() {
    let config = Config::default();
    // Super+Left is defined in anywhere → should be found from on-window context too
    let result = config.mouse_button_lookup_ctx(&logo(), BTN_LEFT, BindingContext::OnWindow);
    assert!(
        matches!(result, Some(MouseAction::PanViewport)),
        "Super+Left should fall back from on-window to anywhere"
    );
}

// ── Gesture trigger parsing ──────────────────────────────────────────────

#[test]
fn parse_gesture_trigger_3_finger_swipe() {
    use driftwm::config::GestureTrigger;
    let trigger = parse_gesture_trigger("3-finger-swipe").unwrap();
    assert_eq!(trigger, GestureTrigger::Swipe { fingers: 3 });
}

#[test]
fn parse_gesture_trigger_4_finger_pinch_in() {
    use driftwm::config::GestureTrigger;
    let trigger = parse_gesture_trigger("4-finger-pinch-in").unwrap();
    assert_eq!(trigger, GestureTrigger::PinchIn { fingers: 4 });
}

#[test]
fn parse_gesture_trigger_3_finger_doubletap_swipe() {
    use driftwm::config::GestureTrigger;
    let trigger = parse_gesture_trigger("3-finger-doubletap-swipe").unwrap();
    assert_eq!(trigger, GestureTrigger::DoubletapSwipe { fingers: 3 });
}

#[test]
fn parse_gesture_trigger_4_finger_hold() {
    use driftwm::config::GestureTrigger;
    let trigger = parse_gesture_trigger("4-finger-hold").unwrap();
    assert_eq!(trigger, GestureTrigger::Hold { fingers: 4 });
}

#[test]
fn parse_gesture_trigger_invalid_finger_count() {
    assert!(parse_gesture_trigger("1-finger-swipe").is_err());
    assert!(parse_gesture_trigger("6-finger-swipe").is_err());
}

// ── Gesture binding parsing ──────────────────────────────────────────────

#[test]
fn parse_gesture_binding_with_modifier() {
    use driftwm::config::GestureTrigger;
    let binding = parse_gesture_binding("mod+3-finger-swipe", ModKey::Super).unwrap();
    assert!(binding.modifiers.logo);
    assert_eq!(binding.trigger, GestureTrigger::Swipe { fingers: 3 });
}

#[test]
fn parse_gesture_binding_without_modifier() {
    use driftwm::config::GestureTrigger;
    let binding = parse_gesture_binding("4-finger-pinch-out", ModKey::Super).unwrap();
    assert_eq!(binding.modifiers, driftwm::config::Modifiers::EMPTY);
    assert_eq!(binding.trigger, GestureTrigger::PinchOut { fingers: 4 });
}

// ── Gesture config entry validation ──────────────────────────────────────

#[test]
fn gesture_swipe_continuous_action_is_valid() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::Swipe { fingers: 3 };
    let entry = parse_gesture_config_entry(&trigger, "pan-viewport").unwrap();
    assert!(matches!(
        entry,
        GestureConfigEntry::Continuous(ContinuousAction::PanViewport)
    ));
}

#[test]
fn gesture_swipe_threshold_action_is_valid() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::Swipe { fingers: 4 };
    let entry = parse_gesture_config_entry(&trigger, "center-nearest").unwrap();
    assert!(matches!(
        entry,
        GestureConfigEntry::Threshold(ThresholdAction::CenterNearest)
    ));
}

#[test]
fn gesture_pinch_continuous_is_valid() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::Pinch { fingers: 3 };
    let entry = parse_gesture_config_entry(&trigger, "zoom").unwrap();
    assert!(matches!(
        entry,
        GestureConfigEntry::Continuous(ContinuousAction::Zoom)
    ));
}

#[test]
fn gesture_pinch_threshold_is_error() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::Pinch { fingers: 3 };
    let result = parse_gesture_config_entry(&trigger, "zoom-to-fit");
    assert!(
        result.is_err(),
        "pinch + threshold action should be rejected"
    );
    assert!(
        result.unwrap_err().contains("pinch-in/pinch-out"),
        "error message should suggest pinch-in/pinch-out"
    );
}

#[test]
fn gesture_pinch_in_threshold_is_valid() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::PinchIn { fingers: 4 };
    let entry = parse_gesture_config_entry(&trigger, "zoom-to-fit").unwrap();
    assert!(matches!(
        entry,
        GestureConfigEntry::Threshold(ThresholdAction::Fixed(_))
    ));
}

#[test]
fn gesture_pinch_in_continuous_is_error() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::PinchIn { fingers: 4 };
    let result = parse_gesture_config_entry(&trigger, "zoom");
    assert!(
        result.is_err(),
        "pinch-in + continuous action should be rejected"
    );
}

#[test]
fn gesture_swipe_up_continuous_is_error() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::SwipeUp { fingers: 4 };
    let result = parse_gesture_config_entry(&trigger, "pan-viewport");
    assert!(
        result.is_err(),
        "swipe-up + continuous action should be rejected"
    );
}

#[test]
fn gesture_swipe_up_threshold_is_valid() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::SwipeUp { fingers: 4 };
    let entry = parse_gesture_config_entry(&trigger, "exec notify-send hi").unwrap();
    assert!(matches!(
        entry,
        GestureConfigEntry::Threshold(ThresholdAction::Fixed(_))
    ));
}

#[test]
fn gesture_hold_continuous_is_error() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::Hold { fingers: 4 };
    let result = parse_gesture_config_entry(&trigger, "zoom");
    assert!(
        result.is_err(),
        "hold + continuous action should be rejected"
    );
}

#[test]
fn gesture_hold_threshold_is_valid() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::Hold { fingers: 4 };
    let entry = parse_gesture_config_entry(&trigger, "center-window").unwrap();
    assert!(matches!(
        entry,
        GestureConfigEntry::Threshold(ThresholdAction::Fixed(_))
    ));
}

// ── Gesture validation edge cases ─────────────────────────────────────────

#[test]
fn gesture_binding_invalid_modifier_is_error() {
    let result = parse_gesture_binding("typo+3-finger-swipe", ModKey::Super);
    assert!(
        result.is_err(),
        "unknown modifier in gesture binding should be rejected"
    );
}

#[test]
fn gesture_zoom_on_swipe_is_error() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::Swipe { fingers: 3 };
    let result = parse_gesture_config_entry(&trigger, "zoom");
    assert!(result.is_err(), "zoom on swipe trigger should be rejected");
    assert!(
        result.unwrap_err().contains("pinch trigger"),
        "error message should mention pinch trigger"
    );
}

/// Bare `focus-nearest` takes its direction from the input exactly as bare
/// `center-nearest` does, so both parsers accept it on the same triggers.
#[test]
fn bare_focus_nearest_parses_wherever_bare_center_nearest_does() {
    use driftwm::config::{GestureTrigger, parse_touch_config_entry};
    type Parse = fn(&GestureTrigger, &str) -> Result<GestureConfigEntry, String>;
    let fingers = 4;
    let triggers = [
        GestureTrigger::Swipe { fingers },
        GestureTrigger::SwipeUp { fingers },
        GestureTrigger::SwipeDown { fingers },
        GestureTrigger::SwipeLeft { fingers },
        GestureTrigger::SwipeRight { fingers },
        GestureTrigger::DoubletapSwipe { fingers },
        GestureTrigger::Pinch { fingers },
        GestureTrigger::PinchIn { fingers },
        GestureTrigger::PinchOut { fingers },
        GestureTrigger::Hold { fingers },
        GestureTrigger::Tap { fingers },
        GestureTrigger::Doubletap { fingers },
        GestureTrigger::HoldSwipe { fingers },
        GestureTrigger::DoubletapHoldSwipe { fingers },
    ];
    let parsers: [(&str, Parse); 2] = [
        ("gestures", parse_gesture_config_entry),
        ("touch", parse_touch_config_entry),
    ];
    for (section, parse) in parsers {
        for trigger in &triggers {
            match (
                parse(trigger, "center-nearest"),
                parse(trigger, "focus-nearest"),
            ) {
                (Ok(_), Ok(entry)) => assert_eq!(
                    entry,
                    GestureConfigEntry::Threshold(ThresholdAction::FocusNearest),
                    "[{section}] {trigger:?}"
                ),
                (Err(center), Err(focus)) => assert_eq!(
                    focus,
                    center.replace("center-nearest", "focus-nearest"),
                    "[{section}] {trigger:?}"
                ),
                (center, focus) => {
                    panic!(
                        "[{section}] {trigger:?}: center-nearest {center:?}, focus-nearest {focus:?}"
                    )
                }
            }
        }
    }
    assert_eq!(
        parse_mouse_action("focus-nearest"),
        Ok(MouseAction::FocusNearest)
    );
}

#[test]
fn gesture_center_nearest_on_hold_is_error() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::Hold { fingers: 4 };
    let result = parse_gesture_config_entry(&trigger, "center-nearest");
    assert!(result.is_err(), "center-nearest on hold should be rejected");
}

#[test]
fn gesture_center_nearest_on_pinch_in_is_error() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::PinchIn { fingers: 4 };
    let result = parse_gesture_config_entry(&trigger, "center-nearest");
    assert!(
        result.is_err(),
        "center-nearest on pinch-in should be rejected"
    );
}

#[test]
fn gesture_doubletap_swipe_move_is_valid() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::DoubletapSwipe { fingers: 3 };
    let entry = parse_gesture_config_entry(&trigger, "move-window").unwrap();
    assert!(matches!(
        entry,
        GestureConfigEntry::Continuous(ContinuousAction::MoveWindow)
    ));
}

#[test]
fn gesture_doubletap_swipe_pan_is_error() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::DoubletapSwipe { fingers: 3 };
    let result = parse_gesture_config_entry(&trigger, "pan-viewport");
    assert!(
        result.is_err(),
        "doubletap-swipe + pan-viewport should be rejected"
    );
    let err = result.unwrap_err();
    assert!(
        err.contains("move-window")
            && err.contains("resize-window")
            && err.contains("resize-window-snapped"),
        "error message should mention all supported actions, got: {err}"
    );
}

#[test]
fn gesture_doubletap_swipe_resize_snapped_is_valid() {
    use driftwm::config::GestureTrigger;
    let trigger = GestureTrigger::DoubletapSwipe { fingers: 3 };
    let entry = parse_gesture_config_entry(&trigger, "resize-window-snapped").unwrap();
    assert!(matches!(
        entry,
        GestureConfigEntry::Continuous(ContinuousAction::ResizeWindowSnapped)
    ));
}

#[test]
fn gesture_alt_shift_3_finger_swipe_defaults_to_resize_window() {
    use driftwm::config::GestureTrigger;
    let config = Config::default();
    let alt_shift = mods(true, false, true, false);
    let result = config.gesture_lookup(
        &alt_shift,
        &GestureTrigger::Swipe { fingers: 3 },
        BindingContext::OnWindow,
    );
    assert!(
        matches!(
            result,
            Some(GestureConfigEntry::Continuous(
                ContinuousAction::ResizeWindow
            ))
        ),
        "default Alt+Shift+3-finger-swipe on window should resolve to resize-window, got: {result:?}"
    );
}

// ── Background paths ─────────────────────────────────────────────────────

#[test]
fn default_config_background_kind_is_default() {
    let config = Config::default();
    assert_eq!(
        config.background.kind,
        BackgroundKind::Default,
        "default config should resolve to BackgroundKind::Default"
    );
}

fn config_using(fit: &str, fit_snapped: &str, setting: &str) -> String {
    format!(
        r#"
[keybindings]
"mod+m" = "{fit_snapped}"
"mod+shift+m" = "{fit}"

[mouse]
{setting} = false

[mouse.on-window]
"alt+middle" = "{fit_snapped}"
"alt+shift+middle" = "{fit}"

[gestures.anywhere]
"3-finger-hold" = "{fit}"
"4-finger-hold" = "{fit_snapped}"

[touch.anywhere]
"3-finger-doubletap" = "{fit_snapped}"
"3-finger-tap" = "{fit}"

[[outputs]]
name = "DP-1"

[outputs.hot_corners]
top_left = "{fit}"
bottom_right = "{fit_snapped}"
"#
    )
}

#[test]
fn old_action_and_setting_names_load_as_the_new_ones() {
    let old = config_using("fit-window", "fit-window-snapped", "decoration_fit_snapped");
    let new = config_using(
        "maximize-window",
        "maximize-window-snapped",
        "decoration_maximize_snapped",
    );
    let (old, old_warnings) = Config::from_toml_collect(&old).unwrap();
    let (new, new_warnings) = Config::from_toml_collect(&new).unwrap();

    assert!(old_warnings.is_empty(), "old names warn: {old_warnings:#?}");
    assert!(new_warnings.is_empty(), "new names warn: {new_warnings:#?}");
    assert_eq!(old, new);
    assert!(!old.decoration_fit_snapped);
    assert_eq!(
        parse_action("fit-window"),
        Ok(Action::FitWindow),
        "the old name still parses"
    );
    assert_eq!(
        parse_action("maximize-window-snapped"),
        Ok(Action::FitWindowSnapped)
    );
}

#[test]
fn the_new_setting_name_wins_over_the_old_in_either_order() {
    for text in [
        "[mouse]\ndecoration_maximize_snapped = false\ndecoration_fit_snapped = true",
        "[mouse]\ndecoration_fit_snapped = true\ndecoration_maximize_snapped = false",
    ] {
        let (config, warnings) = Config::from_toml_collect(text).unwrap();
        assert!(!config.decoration_fit_snapped, "{text}");
        assert!(warnings.is_empty(), "{text}: {warnings:#?}");
    }
    for text in [
        "[mouse]\ndecoration_maximize_snapped = true\ndecoration_fit_snapped = false",
        "[mouse]\ndecoration_fit_snapped = false\ndecoration_maximize_snapped = true",
    ] {
        let (config, warnings) = Config::from_toml_collect(text).unwrap();
        assert!(config.decoration_fit_snapped, "{text}");
        assert!(warnings.is_empty(), "{text}: {warnings:#?}");
    }
}
