use driftwm::config::{AppliedLayerRule, Config, LayerRule, Pattern};

fn load(toml: &str) -> Config {
    let (config, warnings) = Config::from_toml_collect(toml).unwrap();
    assert!(warnings.is_empty(), "{toml}\nwarns {warnings:?}");
    config
}

#[test]
fn a_layer_rule_with_every_key_loads_each_one() {
    let config = load(
        r##"
        [[layer_rules]]
        namespace = "/^way/"
        position = [10, -20]
        layer_order = 5
        opacity = 0.5
        blur = true
        border_width = 3
        border_color = "#11223344"
        corner_radius = 8
        shadow = false
        capture = false
        click_through = "transparent"
        "##,
    );
    let [rule] = &config.layer_rules[..] else {
        panic!("one rule in the file, got {:?}", config.layer_rules);
    };
    assert!(rule.matches("waybar") && !rule.matches("bar"));
    assert_eq!(rule.position, Some((10, -20)));
    assert_eq!(
        rule.applied,
        AppliedLayerRule {
            layer_order: Some(5),
            opacity: Some(0.5),
            blur: Some(true),
            border_width: Some(3),
            border_color: Some([0x11, 0x22, 0x33, 0x44]),
            corner_radius: Some(8),
            shadow: Some(false),
            capture: Some(false),
            click_through: Some(true),
        }
    );
}

#[test]
fn a_layer_rule_full_of_mistakes_loads_and_names_each_one() {
    let (config, warnings) = Config::from_toml_collect(
        r#"
        [[layer_rules]]
        namespace = "bar"
        position = [9100000000000000, 0]
        opacity = 1.5
        border_width = -1
        border_color = "red"
        corner_radius = -2
        shadow = true
        "#,
    )
    .unwrap();
    assert_eq!(
        warnings,
        [
            "config: layer rule position must be within ±9007000000000000, got \
             [9100000000000000, 0]",
            "config: layer rule border_color 'red' invalid, ignoring",
            "config: layer rule opacity 1.5 above maximum 1, using 1",
            "config: layer rule border_width -1 below minimum 0, using 0",
            "config: layer rule corner_radius -2 below minimum 0, using 0",
        ]
    );
    assert_eq!(
        config.layer_rules,
        [LayerRule {
            namespace: Pattern::Glob("bar".to_string()),
            position: None,
            applied: AppliedLayerRule {
                opacity: Some(1.0),
                border_width: Some(0),
                corner_radius: Some(0),
                shadow: Some(true),
                ..Default::default()
            },
        }]
    );
}

#[test]
fn click_through_takes_false_or_transparent_and_nothing_else() {
    let rule = |value: &str| {
        format!("[[layer_rules]]\nnamespace = \"bar\"\nshadow = true\nclick_through = {value}\n")
    };
    for (value, expected) in [("false", false), ("\"transparent\"", true)] {
        let config = load(&rule(value));
        let applied = config.resolve_layer_rules("bar");
        assert_eq!(applied.click_through, Some(expected), "{value}");
        assert_eq!(config.layers_pass_clicks(), expected, "{value}");
    }
    for value in ["true", "\"yes\"", "\"false\""] {
        let (config, warnings) = Config::from_toml_collect(&rule(value)).unwrap();
        assert_eq!(
            warnings,
            ["config: layer rule click_through takes false or \"transparent\", ignoring it"],
            "{value}"
        );
        let applied = config.resolve_layer_rules("bar");
        assert_eq!((applied.shadow, applied.click_through), (Some(true), None));
    }
    assert!(Config::from_toml_collect(&rule("1")).is_err());
}

#[test]
fn a_layer_rule_takes_no_window_key_and_needs_a_namespace() {
    for (toml, named) in [
        (
            "[[layer_rules]]\nnamespace = \"bar\"\nsize = [100, 40]\n",
            "`size`",
        ),
        ("[[layer_rules]]\nblur = true\n", "`namespace`"),
    ] {
        let error = Config::from_toml_collect(toml)
            .map(|(_, warnings)| warnings)
            .expect_err(toml)
            .to_string();
        assert!(error.contains(named), "{toml}\nsays {error}");
    }
}

/// What two rules make of each key is in `docs_rule_classes_test.rs`; this is
/// about which rules count.
#[test]
fn every_layer_rule_that_matches_counts_and_no_window_rule_does() {
    let config = load(
        r#"
        [[window_rules]]
        app_id = "*"
        shadow = true
        border_width = 9

        [[layer_rules]]
        namespace = "*"
        opacity = 0.5
        blur = true

        [[layer_rules]]
        namespace = "bar"
        blur = false

        [[layer_rules]]
        namespace = "dock"
        opacity = 0.9
        "#,
    );
    assert_eq!(
        config.resolve_layer_rules("bar"),
        AppliedLayerRule {
            opacity: Some(0.5),
            blur: Some(false),
            ..Default::default()
        }
    );
}

#[test]
fn a_layer_rule_leaves_a_window_of_that_name_alone() {
    let config = load(
        r#"
        [decorations]
        border_width = 2

        [[layer_rules]]
        namespace = "*"
        border_width = 40
        "#,
    );
    assert!(config.resolve_window_rules("bar", "").is_none());
    assert_eq!(config.widest_border(), 2);
}

/// A shared rule above the ones with a position must not shift their count.
#[test]
fn each_surface_of_a_name_takes_the_next_position_and_the_look_beside_it() {
    let config = load(
        r#"
        [[layer_rules]]
        namespace = "bar"
        opacity = 0.5
        border_width = 1

        [[layer_rules]]
        namespace = "bar"
        position = [100, 0]
        border_width = 10

        [[layer_rules]]
        namespace = "other"
        position = [5, 5]
        border_width = 99

        [[layer_rules]]
        namespace = "bar"
        position = [200, 0]
        border_width = 20
        "#,
    );
    let positions: Vec<_> = (0..3)
        .map(|n| config.nth_layer_position("bar", n))
        .collect();
    assert_eq!(positions, [Some((100, 0)), Some((200, 0)), None]);
    for (n, border) in [(0, 10), (1, 20)] {
        assert_eq!(
            config.resolve_layer_rules_for_instance("bar", n),
            AppliedLayerRule {
                opacity: Some(0.5),
                border_width: Some(border),
                ..Default::default()
            },
            "surface {n}"
        );
    }
    // The third one stays on the screen, where every rule for the name counts.
    assert_eq!(
        config.resolve_layer_rules("bar"),
        AppliedLayerRule {
            opacity: Some(0.5),
            border_width: Some(20),
            ..Default::default()
        }
    );
}

/// What is said of a window rule with `keys` for `app_id` when a panel called
/// `waybar` opens.
fn said_of(app_id: &str, keys: &str) -> Option<String> {
    load(&format!("[[window_rules]]\napp_id = '{app_id}'\n{keys}\n")).misplaced_panel_rule("waybar")
}

#[test]
fn a_window_rule_for_a_panel_is_named_as_it_is_written() {
    for (app_id, written) in [
        ("waybar", "waybar"),
        ("way*", "way*"),
        (r"/^way\w+$/", r"/^way\\w+$/"),
    ] {
        assert_eq!(
            said_of(app_id, "shadow = true"),
            Some(format!(
                "the rule for app_id \"{written}\" doesn't count for panels: write it as \
                 [[layer_rules]] with namespace = \"waybar\""
            ))
        );
    }
}

#[test]
fn a_window_rule_for_everything_is_not_taken_for_a_panels() {
    for app_id in ["*", "**", "/.*/", r"/\w+/", "/^[a-z]/", "/^[a-z]+$/"] {
        assert_eq!(said_of(app_id, "shadow = true"), None, "{app_id}");
    }
    let by_title = load("[[window_rules]]\ntitle = \"*\"\nshadow = true\n");
    assert_eq!(by_title.misplaced_panel_rule("waybar"), None);
}

#[test]
fn only_a_window_rule_with_a_key_that_panels_have_is_taken_for_a_panels() {
    for keys in [
        "position = [0, 0]",
        "opacity = 0.5",
        "blur = true",
        "border_width = 0",
        "border_color = \"#112233\"",
        "corner_radius = 4",
        "shadow = false",
    ] {
        assert!(said_of("waybar", keys).is_some(), "{keys}");
    }
    for keys in [
        "blur = false",
        "size = [100, 40]",
        "decoration = \"none\"",
        "border_color_focused = \"#112233\"",
        "widget = true",
        "title = \"clock\"\nshadow = true",
    ] {
        assert_eq!(said_of("waybar", keys), None, "{keys}");
    }
}

/// The first rule sets nothing that counts, so the second is the one to move.
#[test]
fn the_rule_that_is_named_is_the_one_to_move() {
    let config = load(
        r#"
        [[window_rules]]
        app_id = "way*"
        size = [100, 40]

        [[window_rules]]
        app_id = "waybar"
        opacity = 0.5
        "#,
    );
    let said = config.misplaced_panel_rule("waybar").unwrap();
    assert!(said.contains("app_id \"waybar\""), "{said}");
}

#[test]
fn a_layer_rule_with_nothing_but_the_name_says_that_the_window_rule_is_for_a_window() {
    let config = load(
        r#"
        [[window_rules]]
        app_id = "mixer"
        opacity = 0.5

        [[layer_rules]]
        namespace = "mixer"
        "#,
    );
    assert_eq!(config.misplaced_panel_rule("mixer"), None);
}

#[test]
fn a_layer_rule_for_everything_leaves_the_message_about_a_window_rule() {
    for namespace in ["*", "/.*/", "/^[a-z]+$/"] {
        let config = load(&format!(
            "[[window_rules]]\napp_id = \"waybar\"\nopacity = 0.5\n\n\
             [[layer_rules]]\nnamespace = '{namespace}'\nshadow = true\n"
        ));
        assert!(
            config.misplaced_panel_rule("waybar").is_some(),
            "{namespace}"
        );
    }
}
