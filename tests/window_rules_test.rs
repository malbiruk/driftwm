use driftwm::canvas::PinEdge;
use driftwm::config::{
    AppliedWindowRule, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Config, ConfinePointer, DecorationConfig,
    DecorationMode, Modifiers, MouseBinding, MouseTrigger, PassKeys, PassMouse, Pattern,
    PinnedToScreen, RestoreWindows, WidgetKind, WindowRule, effective_blur, effective_opacity,
    glob_matches,
};

fn bare_rule(app_id: Option<&str>, title: Option<&str>) -> WindowRule {
    WindowRule {
        app_id: app_id.map(|s| Pattern::Glob(s.to_string())),
        title: title.map(|s| Pattern::Glob(s.to_string())),
        position: None,
        size: None,
        fullscreen: None,
        focus_on_open: None,
        focus_on_request: None,
        snap: None,
        resize_on_border: None,
        widget: None,
        pinned_to_screen: None,
        suspend_on_close: None,
        restore_windows: None,
        preserve_aspect_ratio: None,
        decoration: None,
        blur: None,
        opacity: None,
        confine_pointer: None,
        scroll_factor: None,
        pass_keys: None,
        pass_mouse: None,
        border_width: None,
        border_color: None,
        border_color_focused: None,
        corner_radius: None,
        shadow: None,
        capture: None,
        output: None,
    }
}

// ── glob_matches ─────────────────────────────────────────────────────────────

#[test]
fn glob_exact_match_succeeds() {
    assert!(glob_matches("firefox", "firefox"));
}

#[test]
fn glob_exact_match_does_not_match_longer_string() {
    assert!(!glob_matches("firefox", "firefox-nightly"));
}

#[test]
fn glob_star_at_end_matches_prefix() {
    assert!(glob_matches("fire*", "firefox"));
    assert!(glob_matches("fire*", "fire"));
}

#[test]
fn glob_star_at_start_matches_suffix() {
    assert!(glob_matches("*fox", "firefox"));
    assert!(glob_matches("*fox", "fox"));
}

#[test]
fn glob_star_only_matches_anything_including_empty() {
    assert!(glob_matches("*", "firefox"));
    assert!(glob_matches("*", ""));
}

#[test]
fn glob_multiple_wildcards_match_correctly() {
    assert!(glob_matches("*-*", "alacritty-debug"));
    assert!(!glob_matches("*-*", "alacritty"));
}

#[test]
fn glob_empty_val_only_matches_star() {
    assert!(glob_matches("*", ""));
    assert!(!glob_matches("x", ""));
}

#[test]
fn glob_is_case_sensitive() {
    assert!(!glob_matches("Firefox", "firefox"));
    assert!(!glob_matches("firefox", "Firefox"));
}

// ── Pattern::matches ─────────────────────────────────────────────────────────

#[test]
fn pattern_glob_matches_via_glob_rules() {
    let p = Pattern::Glob("foot*".to_string());
    assert!(p.matches("footclient"));
    assert!(!p.matches("alacritty"));
}

#[test]
fn pattern_regex_matches_via_regex_rules() {
    let p = Pattern::Regex(regex::Regex::new(r"^foo\d+$").unwrap());
    assert!(p.matches("foo42"));
    assert!(!p.matches("foo"));
    assert!(!p.matches("foobar"));
}

// ── WindowRule::matches / has_criteria ───────────────────────────────────────

#[test]
fn window_rule_matches_both_app_id_and_title_must_both_match() {
    let rule = WindowRule {
        app_id: Some(Pattern::Glob("firefox".to_string())),
        title: Some(Pattern::Glob("GitHub*".to_string())),
        ..bare_rule(None, None)
    };
    assert!(rule.matches("firefox", "GitHub — Mozilla Firefox"));
    assert!(!rule.matches("chromium", "GitHub — Mozilla Firefox"));
    assert!(!rule.matches("firefox", "Google"));
}

#[test]
fn window_rule_matches_only_app_id_title_is_wildcard() {
    let rule = bare_rule(Some("foot"), None);
    assert!(rule.matches("foot", "any title"));
    assert!(rule.matches("foot", ""));
    assert!(!rule.matches("alacritty", "any title"));
}

#[test]
fn window_rule_matches_only_title_app_id_is_wildcard() {
    let rule = bare_rule(None, Some("*term*"));
    assert!(rule.matches("any-app", "terminal"));
    assert!(!rule.matches("any-app", "browser"));
}

#[test]
fn window_rule_has_criteria_false_when_both_none() {
    let rule = bare_rule(None, None);
    assert!(!rule.has_criteria());
}

#[test]
fn window_rule_has_criteria_true_when_app_id_set() {
    let rule = bare_rule(Some("foot"), None);
    assert!(rule.has_criteria());
}

#[test]
fn window_rule_has_criteria_true_when_title_set() {
    let rule = bare_rule(None, Some("*"));
    assert!(rule.has_criteria());
}

// ── PassKeys::merge_from ─────────────────────────────────────────────────────

#[test]
fn pass_keys_none_plus_none_stays_none() {
    let mut base = PassKeys::None;
    base.merge_from(&PassKeys::None);
    assert!(matches!(base, PassKeys::None));
}

#[test]
fn pass_keys_none_plus_all_becomes_all() {
    let mut base = PassKeys::None;
    base.merge_from(&PassKeys::All);
    assert!(matches!(base, PassKeys::All));
}

#[test]
fn pass_keys_none_empties_all() {
    let mut base = PassKeys::All;
    base.merge_from(&PassKeys::None);
    assert!(matches!(base, PassKeys::None));
}

#[test]
fn pass_keys_all_is_sticky_against_only() {
    let combo = smithay::input::keyboard::Keysym::from(smithay::input::keyboard::keysyms::KEY_q);
    let mut base = PassKeys::All;
    base.merge_from(&PassKeys::Only(vec![driftwm::config::KeyCombo {
        modifiers: driftwm::config::Modifiers::EMPTY,
        sym: combo,
    }]));
    assert!(matches!(base, PassKeys::All));
}

#[test]
fn pass_keys_none_plus_only_becomes_only() {
    let combo = smithay::input::keyboard::Keysym::from(smithay::input::keyboard::keysyms::KEY_q);
    let c = driftwm::config::KeyCombo {
        modifiers: driftwm::config::Modifiers::EMPTY,
        sym: combo,
    };
    let mut base = PassKeys::None;
    base.merge_from(&PassKeys::Only(vec![c]));
    assert!(matches!(base, PassKeys::Only(ref v) if v.len() == 1));
}

#[test]
fn pass_keys_only_union_deduplicates() {
    use smithay::input::keyboard::keysyms;
    let mk = |raw| driftwm::config::KeyCombo {
        modifiers: driftwm::config::Modifiers::EMPTY,
        sym: smithay::input::keyboard::Keysym::from(raw),
    };
    let a = mk(keysyms::KEY_a);
    let b = mk(keysyms::KEY_b);
    let c = mk(keysyms::KEY_c);

    let mut base = PassKeys::Only(vec![a.clone(), b.clone()]);
    base.merge_from(&PassKeys::Only(vec![b.clone(), c.clone()]));

    match base {
        PassKeys::Only(v) => assert_eq!(v.len(), 3, "expected [a,b,c], got len {}", v.len()),
        other => panic!("expected Only, got {other:?}"),
    }
}

#[test]
fn pass_keys_none_empties_a_list() {
    let combo = smithay::input::keyboard::Keysym::from(smithay::input::keyboard::keysyms::KEY_q);
    let c = driftwm::config::KeyCombo {
        modifiers: driftwm::config::Modifiers::EMPTY,
        sym: combo,
    };
    let mut base = PassKeys::Only(vec![c]);
    base.merge_from(&PassKeys::None);
    assert!(matches!(base, PassKeys::None));
}

#[test]
fn pass_keys_only_plus_all_upgrades_to_all() {
    let combo = smithay::input::keyboard::Keysym::from(smithay::input::keyboard::keysyms::KEY_q);
    let c = driftwm::config::KeyCombo {
        modifiers: driftwm::config::Modifiers::EMPTY,
        sym: combo,
    };
    let mut base = PassKeys::Only(vec![c]);
    base.merge_from(&PassKeys::All);
    assert!(matches!(base, PassKeys::All));
}

// ── AppliedWindowRule::merge_from ─────────────────────────────────────────────

fn applied_from_toml_rule(r: &WindowRule) -> AppliedWindowRule {
    AppliedWindowRule::from(r)
}

#[test]
fn applied_rule_later_blur_false_wins() {
    let rule_blur = WindowRule {
        blur: Some(true),
        ..bare_rule(Some("x"), None)
    };
    let rule_no_blur = WindowRule {
        blur: Some(false),
        ..bare_rule(Some("x"), None)
    };

    let mut applied = applied_from_toml_rule(&rule_blur);
    assert_eq!(applied.blur, Some(true));
    applied.merge_from(&rule_no_blur);
    assert_eq!(applied.blur, Some(false));
}

#[test]
fn applied_rule_scalar_decoration_last_wins() {
    let rule1 = WindowRule {
        decoration: Some(DecorationMode::Server),
        ..bare_rule(Some("x"), None)
    };
    let rule2 = WindowRule {
        decoration: Some(DecorationMode::None),
        ..bare_rule(Some("x"), None)
    };

    let mut applied = applied_from_toml_rule(&rule1);
    assert_eq!(applied.decoration, Some(DecorationMode::Server));
    applied.merge_from(&rule2);
    assert_eq!(applied.decoration, Some(DecorationMode::None));
}

#[test]
fn applied_rule_scalar_not_cleared_by_none() {
    let rule1 = WindowRule {
        opacity: Some(0.7),
        ..bare_rule(Some("x"), None)
    };
    let rule2 = WindowRule {
        opacity: None,
        ..bare_rule(Some("x"), None)
    };

    let mut applied = applied_from_toml_rule(&rule1);
    applied.merge_from(&rule2);
    assert_eq!(applied.opacity, Some(0.7));
}

#[test]
fn applied_rule_position_last_wins() {
    let rule1 = WindowRule {
        position: Some((10, 20)),
        ..bare_rule(Some("x"), None)
    };
    let rule2 = WindowRule {
        position: Some((30, 40)),
        ..bare_rule(Some("x"), None)
    };

    let mut applied = applied_from_toml_rule(&rule1);
    applied.merge_from(&rule2);
    assert_eq!(applied.position, Some((30, 40)));
}

// ── From<&WindowRule> for AppliedWindowRule ──────────────────────────────────

#[test]
fn from_window_rule_copies_all_scalar_fields() {
    let rule = WindowRule {
        widget: Some(WidgetKind::Fixed),
        blur: Some(true),
        opacity: Some(0.5),
        position: Some((1, 2)),
        size: Some((800, 600)),
        decoration: Some(DecorationMode::Minimal),
        pass_keys: Some(PassKeys::All),
        ..bare_rule(Some("x"), None)
    };
    let applied = AppliedWindowRule::from(&rule);
    assert_eq!(applied.widget, Some(WidgetKind::Fixed));
    assert_eq!(applied.blur, Some(true));
    assert_eq!(applied.opacity, Some(0.5));
    assert_eq!(applied.position, Some((1, 2)));
    assert_eq!(applied.size, Some((800, 600)));
    assert_eq!(applied.decoration, Some(DecorationMode::Minimal));
    assert!(matches!(applied.pass_keys, PassKeys::All));
}

// ── Config::resolve_window_rules ─────────────────────────────────────────────

#[test]
fn resolve_window_rules_no_rules_returns_none() {
    let config = Config::from_toml("").unwrap();
    assert!(config.resolve_window_rules("firefox", "title").is_none());
}

#[test]
fn resolve_window_rules_single_matching_rule_returns_applied() {
    let toml = r#"
        [[window_rules]]
        app_id = "foot"
        blur = true
    "#;
    let config = Config::from_toml(toml).unwrap();
    let applied = config.resolve_window_rules("foot", "shell").unwrap();
    assert_eq!(applied.blur, Some(true));
}

#[test]
fn resolve_window_rules_no_matching_rule_returns_none() {
    let toml = r#"
        [[window_rules]]
        app_id = "foot"
        blur = true
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert!(config.resolve_window_rules("firefox", "title").is_none());
}

#[test]
fn resolve_window_rules_two_matching_rules_merge_in_order() {
    // Rule 1 (wildcard): sets blur=true, opacity=0.5
    // Rule 2 (specific):  sets opacity=0.8 (last-wins), leaves blur out
    let toml = r#"
        [[window_rules]]
        app_id = "*"
        blur = true
        opacity = 0.5

        [[window_rules]]
        app_id = "foot"
        opacity = 0.8
    "#;
    let config = Config::from_toml(toml).unwrap();
    let applied = config.resolve_window_rules("foot", "shell").unwrap();
    assert_eq!(applied.blur, Some(true));
    // opacity from second rule wins
    assert!((applied.opacity.unwrap() - 0.8).abs() < f64::EPSILON);
}

#[test]
fn resolve_window_rules_wildcard_rule_matches_all_apps() {
    let toml = r#"
        [[window_rules]]
        app_id = "*"
        decoration = "server"
    "#;
    let config = Config::from_toml(toml).unwrap();
    let a = config.resolve_window_rules("firefox", "title").unwrap();
    let b = config.resolve_window_rules("alacritty", "term").unwrap();
    assert_eq!(a.decoration, Some(DecorationMode::Server));
    assert_eq!(b.decoration, Some(DecorationMode::Server));
}

fn widget_of(toml: &str) -> Option<WidgetKind> {
    Config::from_toml(toml)
        .unwrap()
        .resolve_window_rules("app", "title")
        .unwrap()
        .widget
}

/// Two matching rules, `first` from a wildcard and `second` from the app's own.
fn widget_of_two_rules(first: &str, second: &str) -> Option<WidgetKind> {
    widget_of(&format!(
        r#"
        [[window_rules]]
        app_id = "*"
        widget = {first}

        [[window_rules]]
        app_id = "app"
        widget = {second}
        "#
    ))
}

#[test]
fn widget_true_parses_to_a_fixed_widget() {
    let toml = r#"
        [[window_rules]]
        app_id = "app"
        widget = true
    "#;
    assert_eq!(widget_of(toml), Some(WidgetKind::Fixed));
}

#[test]
fn widget_named_movable_parses_to_a_movable_widget() {
    let toml = r#"
        [[window_rules]]
        app_id = "app"
        widget = "movable"
    "#;
    assert_eq!(widget_of(toml), Some(WidgetKind::Movable));
}

#[test]
fn widget_false_or_omitted_is_not_a_widget() {
    let off = r#"
        [[window_rules]]
        app_id = "app"
        widget = false
    "#;
    let omitted = r#"
        [[window_rules]]
        app_id = "app"
        blur = true
    "#;
    assert_eq!(widget_of(off), Some(WidgetKind::Off));
    assert_eq!(widget_of(omitted), None);
}

#[test]
fn widget_with_an_unknown_name_warns_and_is_not_a_widget() {
    let toml = r#"
        [[window_rules]]
        app_id = "app"
        widget = "moveable"
    "#;
    let warnings = warnings_for(toml);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("widget") && w.contains("moveable")),
        "the warning must name the field and the value: {warnings:?}"
    );
    assert_eq!(widget_of(toml), None);
}

#[test]
fn the_later_kind_of_widget_wins() {
    assert_eq!(
        widget_of_two_rules("true", r#""movable""#),
        Some(WidgetKind::Movable)
    );
    assert_eq!(
        widget_of_two_rules(r#""movable""#, "true"),
        Some(WidgetKind::Fixed)
    );
}

#[test]
fn a_misspelled_widget_leaves_the_earlier_rule_alone() {
    assert_eq!(
        widget_of_two_rules("true", r#""moveable""#),
        Some(WidgetKind::Fixed)
    );
}

#[test]
fn a_later_false_undoes_either_kind_of_widget() {
    assert_eq!(
        widget_of_two_rules(r#""movable""#, "false"),
        Some(WidgetKind::Off)
    );
    assert_eq!(widget_of_two_rules("true", "false"), Some(WidgetKind::Off));
}

#[test]
fn only_a_fixed_widget_is_immovable() {
    let toml = r#"
        [[window_rules]]
        app_id = "clock"
        widget = "movable"

        [[window_rules]]
        app_id = "waybar"
        widget = true

        [[window_rules]]
        app_id = "foot"
        widget = false

        [[window_rules]]
        app_id = "firefox"
        blur = true
    "#;
    let config = Config::from_toml(toml).unwrap();
    let rule = |app_id| config.resolve_window_rules(app_id, "").unwrap();
    assert!(rule("clock").is_widget() && !rule("clock").widget_is_immovable());
    assert!(rule("waybar").is_widget() && rule("waybar").widget_is_immovable());
    assert!(!rule("foot").is_widget() && !rule("foot").widget_is_immovable());
    assert!(!rule("firefox").is_widget() && !rule("firefox").widget_is_immovable());
}

// ── pinned_to_screen ─────────────────────────────────────────────────────────

#[test]
fn applied_rule_pinned_to_screen_defaults_to_false() {
    let rule = bare_rule(Some("foot"), None);
    let applied = AppliedWindowRule::from(&rule);
    assert_eq!(applied.pinned_to_screen, PinnedToScreen::Off);
}

#[test]
fn from_window_rule_copies_pinned_to_screen_true() {
    let rule = WindowRule {
        pinned_to_screen: Some(PinnedToScreen::Middle),
        ..bare_rule(Some("foot"), None)
    };
    let applied = AppliedWindowRule::from(&rule);
    assert_eq!(applied.pinned_to_screen, PinnedToScreen::Middle);
}

#[test]
fn pinned_to_screen_true_then_false_flips_off() {
    let rule_pinned = WindowRule {
        pinned_to_screen: Some(PinnedToScreen::Middle),
        ..bare_rule(Some("x"), None)
    };
    let rule_not_pinned = WindowRule {
        pinned_to_screen: Some(PinnedToScreen::Off),
        ..bare_rule(Some("x"), None)
    };

    let mut applied = AppliedWindowRule::from(&rule_pinned);
    assert_eq!(applied.pinned_to_screen, PinnedToScreen::Middle);
    applied.merge_from(&rule_not_pinned);
    assert_eq!(applied.pinned_to_screen, PinnedToScreen::Off);
}

#[test]
fn pinned_to_screen_false_then_true_flips_on() {
    let rule_not_pinned = WindowRule {
        pinned_to_screen: Some(PinnedToScreen::Off),
        ..bare_rule(Some("x"), None)
    };
    let rule_pinned = WindowRule {
        pinned_to_screen: Some(PinnedToScreen::Middle),
        ..bare_rule(Some("x"), None)
    };

    let mut applied = AppliedWindowRule::from(&rule_not_pinned);
    assert_eq!(applied.pinned_to_screen, PinnedToScreen::Off);
    applied.merge_from(&rule_pinned);
    assert_eq!(applied.pinned_to_screen, PinnedToScreen::Middle);
}

#[test]
fn pinned_to_screen_parses_from_toml() {
    let toml = r#"
        [[window_rules]]
        app_id = "myapp"
        pinned_to_screen = true
    "#;
    let config = Config::from_toml(toml).unwrap();
    let applied = config.resolve_window_rules("myapp", "title").unwrap();
    assert_eq!(applied.pinned_to_screen, PinnedToScreen::Middle);
}

#[test]
fn pinned_to_screen_omitted_in_toml_defaults_false() {
    let toml = r#"
        [[window_rules]]
        app_id = "myapp"
        blur = true
    "#;
    let config = Config::from_toml(toml).unwrap();
    let applied = config.resolve_window_rules("myapp", "title").unwrap();
    assert_eq!(applied.pinned_to_screen, PinnedToScreen::Off);
}

#[test]
fn pinned_to_screen_survives_a_later_rule_that_leaves_it_out() {
    let toml = r#"
        [[window_rules]]
        app_id = "*"
        pinned_to_screen = true

        [[window_rules]]
        app_id = "myapp"
        opacity = 0.9
    "#;
    let config = Config::from_toml(toml).unwrap();
    let applied = config.resolve_window_rules("myapp", "title").unwrap();
    assert_eq!(applied.pinned_to_screen, PinnedToScreen::Middle);
}

#[test]
fn pinned_to_screen_takes_every_edge_and_corner_by_name() {
    for (name, edge) in [
        ("top-left", PinEdge::TopLeft),
        ("top", PinEdge::Top),
        ("top-right", PinEdge::TopRight),
        ("left", PinEdge::Left),
        ("right", PinEdge::Right),
        ("bottom-left", PinEdge::BottomLeft),
        ("bottom", PinEdge::Bottom),
        ("bottom-right", PinEdge::BottomRight),
    ] {
        let toml = format!("[[window_rules]]\napp_id = \"app\"\npinned_to_screen = \"{name}\"\n");
        let (config, warnings) = Config::from_toml_collect(&toml).unwrap();
        assert!(warnings.is_empty(), "{name}: {warnings:?}");
        assert_eq!(
            config
                .resolve_window_rules("app", "")
                .unwrap()
                .pinned_to_screen,
            PinnedToScreen::Edge(edge),
            "{name}"
        );
    }
}

#[test]
fn an_unknown_pinned_to_screen_name_warns_and_does_not_set_the_key() {
    let toml = r#"
        [[window_rules]]
        app_id = "app"
        pinned_to_screen = "top"

        [[window_rules]]
        app_id = "app"
        pinned_to_screen = "botom"
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert_eq!(
        warnings,
        ["config: unknown pinned_to_screen 'botom', ignoring it"]
    );
    assert_eq!(
        config
            .resolve_window_rules("app", "")
            .unwrap()
            .pinned_to_screen,
        PinnedToScreen::Edge(PinEdge::Top)
    );
}

#[test]
fn the_last_rule_that_sets_pinned_to_screen_leaves_nothing_of_an_earlier_edge() {
    for (later, expected) in [
        ("false", PinnedToScreen::Off),
        ("true", PinnedToScreen::Middle),
        ("\"left\"", PinnedToScreen::Edge(PinEdge::Left)),
    ] {
        let later = format!("pinned_to_screen = {later}");
        let applied = resolved(&["pinned_to_screen = \"bottom-right\"", &later], false);
        assert_eq!(applied.pinned_to_screen, expected, "{later}");
    }
}

// ── confine_pointer ───────────────────────────────────────────────────────────

#[test]
fn confine_pointer_takes_a_bool_or_fullscreen_and_the_last_rule_wins() {
    for (values, expected) in [
        (&["true"][..], ConfinePointer::Always),
        (&["\"fullscreen\""], ConfinePointer::Fullscreen),
        (&["false"], ConfinePointer::Off),
        (&["true", "false"], ConfinePointer::Off),
        (&["\"fullscreen\"", "true"], ConfinePointer::Always),
        (&["true", "\"fullscreen\""], ConfinePointer::Fullscreen),
    ] {
        let lines: Vec<String> = values
            .iter()
            .map(|value| format!("confine_pointer = {value}"))
            .collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        assert_eq!(
            resolved(&lines, false).confine_pointer,
            expected,
            "{values:?}"
        );
    }
    assert_eq!(
        AppliedWindowRule::from(&bare_rule(Some("app"), None)).confine_pointer,
        ConfinePointer::Off,
        "left out"
    );
}

#[test]
fn an_unknown_confine_pointer_name_warns_and_does_not_set_the_key() {
    let toml = r#"
        [[window_rules]]
        app_id = "app"
        confine_pointer = "fullscreen"

        [[window_rules]]
        app_id = "app"
        confine_pointer = "fulscreen"
    "#;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert_eq!(
        warnings,
        ["config: unknown confine_pointer 'fulscreen', ignoring it"]
    );
    assert_eq!(
        config
            .resolve_window_rules("app", "")
            .unwrap()
            .confine_pointer,
        ConfinePointer::Fullscreen
    );
}

#[test]
fn a_number_for_confine_pointer_stops_the_file_from_loading() {
    let toml = "[[window_rules]]\napp_id = \"app\"\nconfine_pointer = 1\n";
    assert!(Config::from_toml_collect(toml).is_err());
}

// ── capture ───────────────────────────────────────────────────────────────────

/// The rule keeps something private, so a value that is neither yes nor no must
/// not load as a rule that hides nothing.
#[test]
fn a_text_or_a_number_for_capture_stops_the_file_from_loading() {
    for entry in ["[[window_rules]]\napp_id", "[[layer_rules]]\nnamespace"] {
        for value in ["\"false\"", "0"] {
            let toml = format!("{entry} = \"app\"\ncapture = {value}\n");
            assert!(Config::from_toml_collect(&toml).is_err(), "{toml}");
        }
        let toml = format!("{entry} = \"app\"\ncapture = false\n");
        let (_, warnings) = Config::from_toml_collect(&toml).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
    }
}

// ── scroll_factor ─────────────────────────────────────────────────────────────

/// Not multiplied: the last one counts, also after a rule for every app.
#[test]
fn the_last_scroll_factor_wins() {
    for (values, expected) in [
        (&[][..], None),
        (&["2.0"], Some(2.0)),
        (&["2.0", "0.5"], Some(0.5)),
        (&["2.0", "1.0"], Some(1.0)),
        // A whole number is a number too.
        (&["3"], Some(3.0)),
    ] {
        let mut lines = vec!["opacity = 0.5".to_string()];
        lines.extend(values.iter().map(|v| format!("scroll_factor = {v}")));
        lines.push("opacity = 0.5".into());
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        assert_eq!(
            resolved(&lines, false).scroll_factor,
            expected,
            "{values:?}"
        );
    }
    let toml = "[[window_rules]]\napp_id = \"*\"\nscroll_factor = 2.0\n\
                [[window_rules]]\napp_id = \"app\"\nscroll_factor = 0.5\n";
    let config = Config::from_toml(toml).unwrap();
    let factor = |app_id: &str| {
        config
            .resolve_window_rules(app_id, "")
            .unwrap()
            .scroll_factor
    };
    assert_eq!((factor("app"), factor("other")), (Some(0.5), Some(2.0)));
}

#[test]
fn a_scroll_factor_out_of_range_is_moved_into_it_with_a_message() {
    let below = |v| format!("config: window rule scroll_factor {v} below minimum 0.1, using 0.1");
    let above = |v| format!("config: window rule scroll_factor {v} above maximum 100, using 100");
    let (huge, inf) = (1e300.to_string(), f64::INFINITY.to_string());
    for (value, expected, message) in [
        ("0.1", 0.1, None),
        ("100.0", 100.0, None),
        ("0", 0.1, Some(below("0"))),
        ("0.05", 0.1, Some(below("0.05"))),
        ("-1.0", 0.1, Some(below("-1"))),
        ("nan", 0.1, Some(below("NaN"))),
        ("100.5", 100.0, Some(above("100.5"))),
        ("1e300", 100.0, Some(above(&huge))),
        ("inf", 100.0, Some(above(&inf))),
    ] {
        let toml = format!("[[window_rules]]\napp_id = \"app\"\nscroll_factor = {value}\n");
        let (config, warnings) = Config::from_toml_collect(&toml).unwrap();
        let rule = config.resolve_window_rules("app", "").unwrap();
        assert_eq!(rule.scroll_factor, Some(expected), "{value}");
        assert_eq!(warnings, message.into_iter().collect::<Vec<_>>(), "{value}");
    }
    let text = "[[window_rules]]\napp_id = \"app\"\nscroll_factor = \"2\"\n";
    assert!(Config::from_toml_collect(text).is_err());
}

// ── preserve_aspect_ratio ─────────────────────────────────────────────────────

#[test]
fn preserve_aspect_ratio_defaults_to_false() {
    let rule = bare_rule(Some("foot"), None);
    assert!(!AppliedWindowRule::from(&rule).preserve_aspect_ratio);
}

#[test]
fn preserve_aspect_ratio_parses_from_toml() {
    let toml = r#"
        [[window_rules]]
        app_id = "mpv"
        preserve_aspect_ratio = true
    "#;
    let config = Config::from_toml(toml).unwrap();
    let applied = config.resolve_window_rules("mpv", "title").unwrap();
    assert!(applied.preserve_aspect_ratio);
}

#[test]
fn preserve_aspect_ratio_true_then_false_flips_off() {
    let rule_on = WindowRule {
        preserve_aspect_ratio: Some(true),
        ..bare_rule(Some("x"), None)
    };
    let rule_off = WindowRule {
        preserve_aspect_ratio: Some(false),
        ..bare_rule(Some("x"), None)
    };
    let mut applied = AppliedWindowRule::from(&rule_on);
    applied.merge_from(&rule_off);
    assert!(!applied.preserve_aspect_ratio);
}

// ── focus_on_open ─────────────────────────────────────────────────────────────

#[test]
fn focus_on_open_defaults_to_none() {
    let rule = bare_rule(Some("foot"), None);
    assert_eq!(rule.focus_on_open, None);
    assert_eq!(AppliedWindowRule::from(&rule).focus_on_open, None);
}

#[test]
fn focus_on_open_parses_false_from_toml() {
    let toml = r#"
        [[window_rules]]
        app_id = "my-hud"
        focus_on_open = false
    "#;
    let config = Config::from_toml(toml).unwrap();
    let applied = config.resolve_window_rules("my-hud", "title").unwrap();
    assert_eq!(applied.focus_on_open, Some(false));
}

#[test]
fn focus_on_open_last_wins_in_merge_from() {
    let rule_false = WindowRule {
        focus_on_open: Some(false),
        ..bare_rule(Some("x"), None)
    };
    let rule_true = WindowRule {
        focus_on_open: Some(true),
        ..bare_rule(Some("x"), None)
    };
    let mut applied = AppliedWindowRule::from(&rule_false);
    assert_eq!(applied.focus_on_open, Some(false));
    applied.merge_from(&rule_true);
    assert_eq!(applied.focus_on_open, Some(true));
}

// ── restore_windows ───────────────────────────────────────────────────────────

#[test]
fn restore_windows_parses_and_merges_last_wins() {
    let toml = r#"
        [[window_rules]]
        app_id = "*"
        restore_windows = false

        [[window_rules]]
        app_id = "myapp"
        restore_windows = true
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert_eq!(
        config
            .resolve_window_rules("myapp", "")
            .unwrap()
            .restore_windows,
        Some(RestoreWindows::StandIn)
    );
    assert_eq!(
        config
            .resolve_window_rules("otherapp", "")
            .unwrap()
            .restore_windows,
        Some(RestoreWindows::Off)
    );
}

#[test]
fn restore_windows_defaults_to_none() {
    let toml = r#"
        [[window_rules]]
        app_id = "myapp"
        blur = true
    "#;
    let config = Config::from_toml(toml).unwrap();
    assert_eq!(
        config
            .resolve_window_rules("myapp", "")
            .unwrap()
            .restore_windows,
        None
    );
}

/// The `restore_windows` a rule with `value` (a TOML value) resolves to, its
/// `blur` (set beside it), and the warnings the load raised.
fn restore_windows_rule(value: &str) -> (Option<RestoreWindows>, Option<bool>, Vec<String>) {
    let toml =
        format!("[[window_rules]]\napp_id = \"app\"\nrestore_windows = {value}\nblur = true\n");
    let (config, warnings) = Config::from_toml_collect(&toml).unwrap();
    let rule = config.resolve_window_rules("app", "").unwrap();
    (rule.restore_windows, rule.blur, warnings)
}

/// The bool forms keep their meaning, without a warning.
#[test]
fn restore_windows_rule_bools_parse_warning_free() {
    assert_eq!(
        restore_windows_rule("true"),
        (Some(RestoreWindows::StandIn), Some(true), vec![])
    );
    assert_eq!(
        restore_windows_rule("false"),
        (Some(RestoreWindows::Off), Some(true), vec![])
    );
}

/// `"relaunch"` names the mode that relaunches the app's windows at start.
#[test]
fn restore_windows_rule_named_relaunch_parses_to_relaunch() {
    assert_eq!(
        restore_windows_rule(r#""relaunch""#),
        (Some(RestoreWindows::Relaunch), Some(true), vec![])
    );
}

/// A misspelled mode warns once and inherits `[session]`, and costs the rule
/// nothing else.
#[test]
fn restore_windows_rule_with_an_unknown_name_warns_and_inherits() {
    let (mode, blur, warnings) = restore_windows_rule(r#""launch""#);
    assert_eq!(mode, None);
    assert_eq!(blur, Some(true), "the rest of the rule still loads");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("restore_windows") && warnings[0].contains("launch"),
        "the warning must name the field and the value: {warnings:?}"
    );
}

#[test]
fn output_parses_from_toml() {
    let toml = r#"
        [[window_rules]]
        app_id = "myapp"
        output = "DP-1"
    "#;
    let config = Config::from_toml(toml).unwrap();
    let applied = config.resolve_window_rules("myapp", "title").unwrap();
    assert_eq!(applied.output.as_deref(), Some("DP-1"));
}

#[test]
fn output_omitted_in_toml_defaults_none() {
    let toml = r#"
        [[window_rules]]
        app_id = "myapp"
        blur = true
    "#;
    let config = Config::from_toml(toml).unwrap();
    let applied = config.resolve_window_rules("myapp", "title").unwrap();
    assert_eq!(applied.output, None);
}

#[test]
fn output_last_wins_across_two_toml_rules() {
    let toml = r#"
        [[window_rules]]
        app_id = "*"
        output = "DP-1"

        [[window_rules]]
        app_id = "myapp"
        output = "HDMI-A-1"
    "#;
    let config = Config::from_toml(toml).unwrap();
    let applied = config.resolve_window_rules("myapp", "title").unwrap();
    assert_eq!(applied.output.as_deref(), Some("HDMI-A-1"));
}

fn decorations(opacity: f64, opacity_focused: f64, blur: bool) -> DecorationConfig {
    DecorationConfig {
        opacity,
        opacity_focused,
        blur,
        ..DecorationConfig::default()
    }
}

#[test]
fn effective_opacity_pin_holds_in_both_focus_states() {
    let applied = applied_from_toml_rule(&WindowRule {
        opacity: Some(0.7),
        ..bare_rule(Some("x"), None)
    });
    let dec = decorations(0.5, 0.9, false);
    assert_eq!(effective_opacity(Some(&applied), &dec, true, false), 0.7);
    assert_eq!(effective_opacity(Some(&applied), &dec, false, false), 0.7);
}

#[test]
fn effective_opacity_pin_of_one_opts_out_of_the_global_dim() {
    let applied = applied_from_toml_rule(&WindowRule {
        opacity: Some(1.0),
        ..bare_rule(Some("x"), None)
    });
    let dec = decorations(0.5, 0.9, false);
    assert_eq!(effective_opacity(Some(&applied), &dec, false, false), 1.0);
}

#[test]
fn effective_opacity_unpinned_focused_window_takes_the_focused_default() {
    let applied = applied_from_toml_rule(&bare_rule(Some("x"), None));
    let dec = decorations(0.5, 0.9, false);
    assert_eq!(effective_opacity(Some(&applied), &dec, true, false), 0.9);
}

#[test]
fn effective_opacity_unpinned_unfocused_window_takes_the_unfocused_default() {
    let applied = applied_from_toml_rule(&bare_rule(Some("x"), None));
    let dec = decorations(0.5, 0.9, false);
    assert_eq!(effective_opacity(Some(&applied), &dec, false, false), 0.5);
}

#[test]
fn effective_opacity_without_any_rule_takes_the_focus_default() {
    let dec = decorations(0.5, 0.9, false);
    assert_eq!(effective_opacity(None, &dec, true, false), 0.9);
    assert_eq!(effective_opacity(None, &dec, false, false), 0.5);
}

#[test]
fn effective_opacity_of_a_fullscreen_window_is_opaque_in_both_focus_states() {
    let dec = decorations(0.5, 0.9, false);
    assert_eq!(effective_opacity(None, &dec, true, true), 1.0);
    assert_eq!(effective_opacity(None, &dec, false, true), 1.0);
}

#[test]
fn effective_opacity_pin_beats_the_fullscreen_exemption() {
    let applied = applied_from_toml_rule(&WindowRule {
        opacity: Some(0.7),
        ..bare_rule(Some("x"), None)
    });
    let dec = decorations(0.5, 0.9, false);
    assert_eq!(effective_opacity(Some(&applied), &dec, false, true), 0.7);
}

#[test]
fn effective_opacity_of_a_widget_is_opaque() {
    let applied = applied_from_toml_rule(&WindowRule {
        widget: Some(WidgetKind::Fixed),
        ..bare_rule(Some("x"), None)
    });
    let dec = decorations(0.5, 0.9, false);
    assert_eq!(effective_opacity(Some(&applied), &dec, false, false), 1.0);
}

#[test]
fn effective_opacity_pin_beats_the_widget_exemption() {
    let applied = applied_from_toml_rule(&WindowRule {
        widget: Some(WidgetKind::Fixed),
        opacity: Some(0.7),
        ..bare_rule(Some("x"), None)
    });
    let dec = decorations(0.5, 0.9, false);
    assert_eq!(effective_opacity(Some(&applied), &dec, false, false), 0.7);
}

#[test]
fn effective_blur_rule_blur_frosts_even_a_fullscreen_window() {
    let applied = applied_from_toml_rule(&WindowRule {
        blur: Some(true),
        ..bare_rule(Some("x"), None)
    });
    let dec = decorations(1.0, 1.0, false);
    assert!(effective_blur(Some(&applied), &dec, false));
    assert!(effective_blur(Some(&applied), &dec, true));
}

#[test]
fn effective_blur_rule_false_takes_a_window_out_of_the_global_default() {
    let applied = applied_from_toml_rule(&WindowRule {
        blur: Some(false),
        ..bare_rule(Some("x"), None)
    });
    let dec = decorations(1.0, 1.0, true);
    assert!(!effective_blur(Some(&applied), &dec, false));
}

#[test]
fn effective_blur_global_default_frosts_a_window_with_no_rule_blur() {
    let applied = applied_from_toml_rule(&bare_rule(Some("x"), None));
    let dec = decorations(1.0, 1.0, true);
    assert!(effective_blur(Some(&applied), &dec, false));
}

#[test]
fn effective_blur_global_default_leaves_a_fullscreen_window_unfrosted() {
    let applied = applied_from_toml_rule(&bare_rule(Some("x"), None));
    let dec = decorations(1.0, 1.0, true);
    assert!(!effective_blur(Some(&applied), &dec, true));
}

#[test]
fn effective_blur_is_off_when_neither_the_rule_nor_the_global_asks() {
    let applied = applied_from_toml_rule(&bare_rule(Some("x"), None));
    let dec = decorations(1.0, 1.0, false);
    assert!(!effective_blur(Some(&applied), &dec, false));
}

// ── pass_mouse ───────────────────────────────────────────────────────────────

fn mouse_combo(modifiers: Modifiers, trigger: MouseTrigger) -> MouseBinding {
    MouseBinding { modifiers, trigger }
}

fn alt() -> Modifiers {
    Modifiers {
        alt: true,
        ..Modifiers::EMPTY
    }
}

/// Warnings raised while parsing `toml`, which the compositor surfaces on the
/// error bar rather than failing the load over.
fn warnings_for(toml: &str) -> Vec<String> {
    Config::from_toml_collect(toml)
        .expect("a bad combo must not fail the parse")
        .1
}

#[test]
fn a_rule_full_of_mistakes_loads_and_names_each_one() {
    let toml = r##"
        [[window_rules]]
        app_id = "app"
        decoration = "fancy"
        widget = "moveable"
        restore_windows = "launch"
        pass_keys = ["mod+nokey"]
        pass_mouse = ["alt+nobutton"]
        title = "/(/"
        position = [9100000000000000, 0]
        size = [0, 600]
        opacity = 1.5
        border_width = -1
        corner_radius = -2
        border_color = "red"
        border_color_focused = "#12"
        shadow = false
        capture = false
        layer_order = 5

        [[window_rules]]
        opacity = 0.5
    "##;
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert_eq!(
        warnings,
        [
            "config: window rule layer_order moved to [[layer_rules]]",
            "config: unknown decoration mode 'fancy', ignoring it",
            "config: unknown widget 'moveable', ignoring it",
            "config: unknown restore_windows 'launch' in a window rule, ignoring it",
            "config: pass_keys invalid key combo 'mod+nokey': unknown keysym: nokey",
            "config: pass_mouse invalid mouse combo 'alt+nobutton': unknown mouse trigger: \
             nobutton",
            "config: invalid regex '/(/': regex parse error:\n    (\n    ^\nerror: unclosed \
             group, treating as literal glob",
            "config: window rule position must be within ±9007000000000000, got \
             [9100000000000000, 0]",
            "config: window rule size must be positive, got [0, 600]",
            "config: window rule border_color 'red' invalid, ignoring",
            "config: window rule border_color_focused '#12' invalid, ignoring",
            "config: window rule has no match criteria (app_id/title), skipping",
            "config: window rule opacity 1.5 above maximum 1, using 1",
            "config: window rule border_width -1 below minimum 0, using 0",
            "config: window rule corner_radius -2 below minimum 0, using 0",
        ]
    );
    let [rule] = &config.window_rules[..] else {
        panic!("a rule without app_id and title is dropped");
    };
    assert_eq!(
        *rule,
        WindowRule {
            title: Some(Pattern::Glob("/(/".to_string())),
            opacity: Some(1.0),
            border_width: Some(0),
            corner_radius: Some(0),
            shadow: Some(false),
            capture: Some(false),
            ..bare_rule(Some("app"), None)
        }
    );
}

fn pass_mouse_of(toml: &str) -> PassMouse {
    Config::from_toml(toml)
        .unwrap()
        .resolve_window_rules("app", "title")
        .unwrap()
        .pass_mouse
}

#[test]
fn pass_mouse_omitted_defaults_to_none() {
    let toml = r#"
        [[window_rules]]
        app_id = "app"
    "#;
    assert_eq!(pass_mouse_of(toml), PassMouse::None);
}

#[test]
fn pass_mouse_true_forwards_every_mouse_binding() {
    let toml = r#"
        [[window_rules]]
        app_id = "app"
        pass_mouse = true
    "#;
    assert_eq!(pass_mouse_of(toml), PassMouse::All);
}

#[test]
fn pass_mouse_false_forwards_nothing() {
    let toml = r#"
        [[window_rules]]
        app_id = "app"
        pass_mouse = false
    "#;
    assert_eq!(pass_mouse_of(toml), PassMouse::None);
}

#[test]
fn pass_mouse_list_forwards_only_the_listed_combos() {
    let toml = r#"
        [[window_rules]]
        app_id = "app"
        pass_mouse = ["alt+left", "mod+wheel-scroll"]
    "#;
    assert_eq!(
        pass_mouse_of(toml),
        PassMouse::Only(vec![
            mouse_combo(alt(), MouseTrigger::Button(BTN_LEFT)),
            // `mod` resolves through the default mod_key, super.
            mouse_combo(
                Modifiers {
                    logo: true,
                    ..Modifiers::EMPTY
                },
                MouseTrigger::WheelScroll
            ),
        ])
    );
}

#[test]
fn pass_mouse_keeps_the_valid_combos_beside_an_invalid_one() {
    let toml = r#"
        [[window_rules]]
        app_id = "app"
        pass_mouse = ["alt+left", "alt+scrollwheel"]
    "#;
    assert_eq!(
        pass_mouse_of(toml),
        PassMouse::Only(vec![mouse_combo(alt(), MouseTrigger::Button(BTN_LEFT))])
    );
}

#[test]
fn pass_mouse_warns_about_the_combo_it_dropped() {
    let toml = r#"
        [[window_rules]]
        app_id = "app"
        pass_mouse = ["alt+left", "alt+scrollwheel"]
    "#;
    let warnings = warnings_for(toml);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("pass_mouse") && w.contains("alt+scrollwheel")),
        "the warning must name the field and the combo: {warnings:?}"
    );
}

#[test]
fn pass_mouse_with_no_usable_combo_forwards_nothing() {
    let toml = r#"
        [[window_rules]]
        app_id = "app"
        pass_mouse = ["alt+scrollwheel", "ctrl+nonsense"]
    "#;
    assert_eq!(pass_mouse_of(toml), PassMouse::None);
}

#[test]
fn pass_mouse_only_union_deduplicates() {
    let left = mouse_combo(alt(), MouseTrigger::Button(BTN_LEFT));
    let right = mouse_combo(alt(), MouseTrigger::Button(BTN_RIGHT));
    let middle = mouse_combo(alt(), MouseTrigger::Button(BTN_MIDDLE));

    let mut base = PassMouse::Only(vec![left.clone(), right.clone()]);
    base.merge_from(&PassMouse::Only(vec![right.clone(), middle.clone()]));

    assert_eq!(base, PassMouse::Only(vec![left, right, middle]));
}

#[test]
fn resolve_window_rules_unions_pass_mouse_across_two_matching_rules() {
    let toml = r#"
        [[window_rules]]
        app_id = "*"
        pass_mouse = ["alt+left"]

        [[window_rules]]
        app_id = "app"
        pass_mouse = ["alt+right"]
    "#;
    assert_eq!(
        pass_mouse_of(toml),
        PassMouse::Only(vec![
            mouse_combo(alt(), MouseTrigger::Button(BTN_LEFT)),
            mouse_combo(alt(), MouseTrigger::Button(BTN_RIGHT)),
        ])
    );
}

#[test]
fn pass_mouse_resolves_through_a_title_match() {
    let toml = r#"
        [[window_rules]]
        title = "title"
        pass_mouse = true
    "#;
    assert_eq!(pass_mouse_of(toml), PassMouse::All);
}

/// What the window `app` gets from one rule per entry of `lines`, in order.
/// `nested` makes Alt the mod key.
fn resolved(lines: &[&str], nested: bool) -> AppliedWindowRule {
    let toml: String = lines
        .iter()
        .map(|line| format!("[[window_rules]]\napp_id = \"app\"\n{line}\n"))
        .collect();
    let (config, _) = Config::from_toml_collect_for(&toml, nested).unwrap();
    config.resolve_window_rules("app", "").unwrap()
}

/// With a rule in between that doesn't set the key.
#[test]
fn a_later_false_turns_a_key_off_and_a_later_true_turns_it_on() {
    type Read = fn(&AppliedWindowRule) -> bool;
    let keys: [(&str, Read); 9] = [
        ("focus_on_request", |r| r.focus_on_request == Some(true)),
        ("pinned_to_screen", |r| {
            r.pinned_to_screen == PinnedToScreen::Middle
        }),
        ("preserve_aspect_ratio", |r| r.preserve_aspect_ratio),
        ("blur", |r| r.blur == Some(true)),
        ("widget", |r| r.is_widget()),
        ("snap", |r| r.takes_part_in_snapping()),
        ("resize_on_border", |r| r.resize_on_border == Some(true)),
        ("pass_keys", |r| r.pass_keys == PassKeys::All),
        ("pass_mouse", |r| r.pass_mouse == PassMouse::All),
    ];
    for (key, is_on) in keys {
        let (on, off) = (format!("{key} = true"), format!("{key} = false"));
        let silent = "opacity = 0.5";
        let after = |lines: &[&str]| is_on(&resolved(lines, false));
        assert!(after(&[&on, silent]), "{key}: a silent rule turns it off");
        assert!(!after(&[&on, silent, &off]), "{key}: false leaves it on");
        assert!(after(&[&off, silent, &on]), "{key}: true leaves it off");
    }
}

#[test]
fn a_pass_list_without_a_usable_combo_leaves_the_earlier_list_alone() {
    for (key, combo, bad) in [
        ("pass_keys", "mod+q", "mod+nokey"),
        ("pass_mouse", "mod+left", "mod+nobutton"),
    ] {
        let pass = |r: AppliedWindowRule| (r.pass_keys, r.pass_mouse);
        let list = format!("{key} = [\"{combo}\"]");
        let earlier = pass(resolved(&[&list], true));
        assert_ne!(earlier, (PassKeys::None, PassMouse::None));
        for unusable in [
            format!("{key} = []"),
            format!("{key} = [\"{bad}\"]"),
            // Alt is the mod key here, so a combo that names both is dropped.
            format!("{key} = [\"alt+{combo}\"]"),
        ] {
            assert_eq!(
                pass(resolved(&[&list, &unusable], true)),
                earlier,
                "{unusable}"
            );
        }
    }
}

#[test]
fn a_pass_list_after_false_starts_anew_and_after_true_changes_nothing() {
    let left = "pass_mouse = [\"alt+left\"]";
    let right = "pass_mouse = [\"alt+right\"]";
    let pass = |lines: &[&str]| resolved(lines, false).pass_mouse;
    assert_eq!(pass(&[left, "pass_mouse = false", right]), pass(&[right]));
    assert_eq!(pass(&["pass_mouse = true", right]), PassMouse::All);
}

#[test]
fn resolve_window_rules_pass_mouse_true_beats_a_list() {
    let toml = r#"
        [[window_rules]]
        app_id = "*"
        pass_mouse = ["alt+left"]

        [[window_rules]]
        app_id = "app"
        pass_mouse = true
    "#;
    assert_eq!(pass_mouse_of(toml), PassMouse::All);
}
