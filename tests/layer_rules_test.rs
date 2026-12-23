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
}
