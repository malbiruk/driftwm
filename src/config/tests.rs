use smithay::utils::Transform;

use super::*;

/// #1 of the reference-config contract (#2/#3 live in
/// `tests/config_reference_test.rs`): every config field the code defines is
/// documented in `config.reference.toml`. Serializing a defaulted
/// `ConfigFile` to JSON honors serde renames (`type`, `on-window`), and each
/// leaf's full dotted path (`cursor.theme`, `input.keyboard.repeat_rate`) is
/// matched under its section, so a field documented under the wrong section
/// is still caught.
///
/// Not covered: the inner fields of `[[window_rules]]`, `[[layer_rules]]`,
/// `[[outputs]]` and `[[input.touch.devices]]`. They default to no entries, so the
/// defaulted config has no leaf for them; `tests/config_reference_test.rs` checks
/// the first three against their `Supported fields:` blocks.
#[test]
fn every_config_field_is_documented() {
    use std::collections::BTreeSet;

    const REFERENCE: &str = include_str!("../../config.reference.toml");
    // Deprecated, migration-only — intentionally undocumented.
    const ALLOWLIST: &[&str] = &[
        "navigation.animation_speed",
        "navigation.friction",
        "snap.same_edge",
        "snap.edge_center",
        "effects.animate_blur",
        "mouse.decoration_fit_snapped",
    ];

    // Each `[a.b]` header is itself a documented path and sets the section
    // for the `key = …` lines under it (→ `a.b.key`) and for the entries of a
    // `Supported fields:` block in it. A `# ## ` doc heading leaves `section`
    // naming the table above it, so the entries under it would land there.
    fn documented_paths(reference: &str) -> BTreeSet<String> {
        let mut paths = BTreeSet::new();
        let mut section = String::new();
        let mut under_doc_heading = false;
        let mut in_fields = false;
        for raw in reference.lines() {
            if raw.starts_with('[') || raw.starts_with("# [") {
                under_doc_heading = false;
            } else if raw.starts_with("# ## ") {
                under_doc_heading = true;
            }
            // An entry is `# #   name — …`; deeper lines continue it.
            if in_fields && let Some(entry) = raw.strip_prefix("# #   ") {
                if !entry.starts_with(' ')
                    && let Some((name, _)) = entry.split_once(" — ")
                {
                    paths.insert(format!("{section}.{}", name.trim()));
                }
                continue;
            }
            in_fields = !under_doc_heading && raw == "# # Supported fields:";
            let line = raw.trim_start();
            let line = line.strip_prefix("# ").unwrap_or(line);
            let line = line.strip_prefix("# ").unwrap_or(line).trim();
            // A real header is a bracketed token with nothing trailing, so
            // prose that merely opens with `[` isn't mistaken for a section
            // (mirrors the single-token key guard below).
            if line.starts_with('[') && line.ends_with(']') {
                section = line
                    .trim_matches(|c: char| c == '[' || c == ']')
                    .trim()
                    .to_string();
                paths.insert(section.clone());
            } else if let Some((key, _)) = line.split_once('=') {
                // A real config key is a single token; skip illustrative prose
                // with `=` (shell `export FOO=1`, GLSL `vec2 c = ...`).
                let key = key.trim().trim_matches('"');
                if !key.is_empty() && !key.contains(char::is_whitespace) {
                    paths.insert(if section.is_empty() {
                        key.to_string()
                    } else {
                        format!("{section}.{key}")
                    });
                }
            }
        }
        paths
    }

    // Dotted path of every leaf; an empty object counts as a leaf, not a
    // section to recurse into.
    fn collect_paths(value: &serde_json::Value, prefix: &str, out: &mut BTreeSet<String>) {
        if let serde_json::Value::Object(map) = value {
            for (key, child) in map {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                match child {
                    serde_json::Value::Object(inner) if !inner.is_empty() => {
                        collect_paths(child, &path, out)
                    }
                    _ => {
                        out.insert(path);
                    }
                }
            }
        }
    }

    // The one Option<table> that defaults to None — populate it so its
    // fields are walked individually, not hidden behind a null.
    let mut raw = ConfigFile::default();
    raw.output.outline = Some(Default::default());
    let default_json = serde_json::to_value(&raw).expect("ConfigFile should serialize");
    let mut code_paths = BTreeSet::new();
    collect_paths(&default_json, "", &mut code_paths);

    let documented = documented_paths(REFERENCE);
    let undocumented: Vec<&str> = code_paths
        .iter()
        .map(String::as_str)
        .filter(|p| !documented.contains(*p) && !ALLOWLIST.contains(p))
        .collect();

    assert!(
        undocumented.is_empty(),
        "config fields defined in code but undocumented in config.reference.toml: {undocumented:?}"
    );
}

#[test]
fn rejections_sort_before_clamps_for_error_bar() {
    // accel_speed is parsed before [decorations], so without severity
    // ordering the auto-clamped value would occupy the bar's first slot.
    let toml_str = r#"
        [input.trackpad]
        accel_speed = 5.0

        [decorations]
        font_weight = "bogus"
    "#;
    let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(warnings[0].contains("font_weight"), "got: {warnings:?}");
    assert!(warnings.iter().any(|w| w.contains("accel_speed")));
}

#[test]
fn out_of_range_navigation_values_warn_and_clamp() {
    let toml_str = r#"
        [navigation]
        drift = 5.0
        trackpad_speed = -2.0
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(config.drift, 1.0);
    assert_eq!(config.trackpad_speed, 0.0);
    assert!(warnings.iter().any(|w| w.contains("navigation.drift")));
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("navigation.trackpad_speed"))
    );
}

#[test]
fn camera_speed_zero_falls_back_to_default() {
    let toml_str = r#"
        [navigation]
        camera_speed = 0.0
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(config.camera_speed, 0.3);
    assert!(warnings.iter().any(|w| w.contains("camera_speed")));
}

#[test]
fn outer_frame_inset_goes_negative_at_zero_outer_gap_with_a_border() {
    let (config, _) = Config::from_toml_collect("[snap]\nouter_gap = 0.0\n").unwrap();
    assert_eq!(config.outer_frame_inset("eDP-1", 4), -4.0);
}

#[test]
fn effects_animation_speed_out_of_range_rejects_and_clamps() {
    let (zero, warnings) = Config::from_toml_collect(
        r#"
        [effects]
        animation_speed = 0.0
    "#,
    )
    .unwrap();
    assert_eq!(zero.effects.animation_speed, 0.5);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("effects.animation_speed"))
    );

    let (high, warnings) = Config::from_toml_collect(
        r#"
        [effects]
        animation_speed = 5.0
    "#,
    )
    .unwrap();
    assert_eq!(high.effects.animation_speed, 1.0);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("effects.animation_speed"))
    );
}

#[test]
fn effects_animation_scale_out_of_range_rejects_and_clamps() {
    let (zero, warnings) = Config::from_toml_collect(
        r#"
        [effects]
        animation_scale = 0.0
    "#,
    )
    .unwrap();
    assert_eq!(zero.effects.animation_scale, 0.95);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("effects.animation_scale"))
    );

    let (high, warnings) = Config::from_toml_collect(
        r#"
        [effects]
        animation_scale = 2.0
    "#,
    )
    .unwrap();
    assert_eq!(high.effects.animation_scale, 1.0);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("effects.animation_scale"))
    );
}

#[test]
fn bookmarks_table_parses_y_up_and_spaces_in_names() {
    let toml_str = r#"
        [navigation.bookmarks]
        "home" = [0, 0]
        "my desk" = [100, -200]
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    // Y-up values are kept verbatim (not negated like anchors).
    assert_eq!(config.navigation_bookmarks["home"], [0.0, 0.0]);
    assert_eq!(config.navigation_bookmarks["my desk"], [100.0, -200.0]);
}

#[test]
fn bookmarks_absent_section_seeds_four_corners() {
    let config = Config::from_toml("").unwrap();
    assert_eq!(config.navigation_bookmarks.len(), 4);
    assert_eq!(config.navigation_bookmarks["1"], [-1750.0, 1750.0]);
    assert_eq!(config.navigation_bookmarks["2"], [1750.0, 1750.0]);
    assert_eq!(config.navigation_bookmarks["3"], [1750.0, -1750.0]);
    assert_eq!(config.navigation_bookmarks["4"], [-1750.0, -1750.0]);
}

#[test]
fn bookmarks_empty_section_disables_seeds() {
    // A present-but-empty table is the explicit-empty escape hatch.
    let config = Config::from_toml("[navigation.bookmarks]\n").unwrap();
    assert!(config.navigation_bookmarks.is_empty());
}

#[test]
fn anchors_default_is_empty() {
    let config = Config::from_toml("").unwrap();
    assert!(config.nav_anchors.is_empty());
}

/// Each binding table wraps errors differently, so check the migration
/// message survives all of them, not just one.
#[test]
fn removed_go_to_errors_in_every_binding_table() {
    let removal = parse_action("go-to 100 200").unwrap_err();
    for toml_str in [
        "[keybindings]\n\"mod+5\" = \"go-to 100 200\"\n",
        "[gestures.anywhere]\n\"4-finger-swipe-up\" = \"go-to 0 0\"\n",
        "[mouse.on-canvas]\n\"middle\" = \"go-to 50 50\"\n",
        "[[outputs]]\nname = \"eDP-1\"\n[outputs.hot_corners]\ntop_left = \"go-to 0 0\"\n",
    ] {
        let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
        assert!(
            warnings.iter().any(|w| w.contains(&removal)),
            "got: {warnings:?} for {toml_str}"
        );
    }
}

#[test]
fn removed_go_to_binding_is_dropped_and_bookmarks_still_bind() {
    let (config, _) = Config::from_toml_collect(
        "[keybindings]\n\"mod+5\" = \"go-to 100 200\"\n\"mod+9\" = \"go-to-bookmark home\"\n",
    )
    .unwrap();
    let combo = |s| {
        let mut c = parse::parse_key_combo(s, ModKey::Super).unwrap();
        c.normalize();
        c
    };
    assert!(!config.bindings.contains_key(&combo("mod+5")));
    assert_eq!(
        config.bindings.get(&combo("mod+9")),
        Some(&Action::GoToBookmark("home".into()))
    );
}

#[test]
fn a_toggle_decoration_binding_without_a_switchable_mode_is_dropped() {
    let (config, warnings) = Config::from_toml_collect(
        r#"
        [keybindings]
        "mod+t" = "toggle-decoration client"
        "mod+shift+t" = "toggle-decoration"
        "mod+ctrl+t" = "toggle-decoration bare"
        "mod+b" = "toggle-decoration none"
        "#,
    )
    .unwrap();
    let toggles: Vec<&Action> = config
        .bindings
        .values()
        .filter(|a| matches!(a, Action::ToggleDecoration(_)))
        .collect();
    assert_eq!(toggles, [&Action::ToggleDecoration(DecorationMode::None)]);
    assert_eq!(
        warnings
            .iter()
            .filter(|w| w.contains("toggle-decoration"))
            .count(),
        3,
        "got: {warnings:?}"
    );
}

#[test]
fn a_bad_hot_corner_action_drops_only_that_corner() {
    let toml_str = r#"
        [[outputs]]
        name = "eDP-1"
        scale = 2.0
        [outputs.hot_corners]
        top_left = "go-to 0 0"
        top_right = "center-window"
    "#;
    let (config, _) = Config::from_toml_collect(toml_str).unwrap();
    let output = &config.output_configs[0];
    // The monitor keeps its scale/mode/position and its working corners.
    assert_eq!(output.scale, Some(2.0));
    assert_eq!(
        output.hot_corners.bindings.get(&HotCorner::TopRight),
        Some(&Action::CenterWindow)
    );
    assert!(
        !output
            .hot_corners
            .bindings
            .contains_key(&HotCorner::TopLeft)
    );
}

#[test]
fn non_finite_bookmark_seed_is_dropped_with_warning() {
    let toml_str = r#"
        [navigation.bookmarks]
        "good" = [1.0, 2.0]
        "bad" = [nan, 0.0]
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(config.navigation_bookmarks.contains_key("good"));
    assert!(
        !config.navigation_bookmarks.contains_key("bad"),
        "a non-finite seed must be dropped, not stored"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("non-finite") && w.contains("bad")),
        "got: {warnings:?}"
    );
}

/// TOML takes `inf` and `nan` as floats. On these keys `inf` would send the
/// camera, the zoom or a window to infinity, so every non-finite value falls
/// back to the key's default rather than to 0, which turns several of them off.
#[test]
fn a_non_finite_number_warns_and_keeps_the_keys_default() {
    type Read = fn(&Config) -> f64;
    let defaults = Config::from_toml("").unwrap();
    let keys: [(&str, &str, Read); 12] = [
        ("navigation", "trackpad_speed", |c| c.trackpad_speed),
        ("navigation", "mouse_speed", |c| c.mouse_speed),
        ("navigation", "touch_speed", |c| c.touch_speed),
        ("navigation", "pan_step", |c| c.pan_step),
        ("navigation.edge_pan", "speed_min", |c| c.edge_pan_min),
        ("navigation.edge_pan", "speed_max", |c| c.edge_pan_max),
        ("zoom", "trackpad_speed", |c| c.zoom_trackpad_speed),
        ("zoom", "touch_speed", |c| c.zoom_touch_speed),
        ("zoom", "fit_padding", |c| c.zoom_fit_padding),
        ("snap", "gap", |c| c.snap_gap),
        ("snap", "outer_gap", |c| c.snap_outer_gap),
        ("effects", "blur_strength", |c| c.effects.blur_strength),
    ];
    for (section, key, read) in keys {
        for value in ["inf", "-inf", "nan"] {
            let toml_str = format!("[{section}]\n{key} = {value}\n");
            let (config, warnings) = Config::from_toml_collect(&toml_str).unwrap();
            assert_eq!(read(&config), read(&defaults), "{section}.{key} = {value}");
            assert!(
                warnings
                    .iter()
                    .any(|w| w.contains(&format!("{section}.{key} ")) && w.contains("finite")),
                "{section}.{key} = {value}: got {warnings:?}"
            );
        }
    }
}

/// On a threshold, a distance or the zoom step `inf` means "never" or
/// "always" and harms nothing, so it loads as written; `nan` still takes the
/// key's default.
#[test]
fn an_infinite_threshold_loads_as_written_and_nan_keeps_the_keys_default() {
    type Read = fn(&Config) -> f64;
    let defaults = Config::from_toml("").unwrap();
    let keys: [(&str, &str, Read); 13] = [
        ("navigation.edge_pan", "zone", |c| c.edge_zone),
        ("navigation.edge_pan", "cursor_zone", |c| {
            c.edge_pan_cursor_zone
        }),
        ("zoom", "step", |c| c.zoom_step),
        ("zoom", "mouse_speed", |c| c.zoom_mouse_speed),
        ("snap", "distance", |c| c.snap_distance),
        ("snap", "break_force", |c| c.snap_break_force),
        ("gestures", "swipe_threshold", |c| {
            c.gesture_thresholds.swipe_distance
        }),
        ("gestures", "pinch_in_threshold", |c| {
            c.gesture_thresholds.pinch_in_scale
        }),
        ("gestures", "pinch_out_threshold", |c| {
            c.gesture_thresholds.pinch_out_scale
        }),
        ("touch", "swipe_threshold", |c| {
            c.touch_thresholds.swipe_distance_mm
        }),
        ("touch", "pinch_in_threshold", |c| {
            c.touch_thresholds.pinch_in_scale
        }),
        ("touch", "pinch_out_threshold", |c| {
            c.touch_thresholds.pinch_out_scale
        }),
        ("touch", "tap_travel", |c| c.touch_thresholds.dead_zone_mm),
    ];
    for (section, key, read) in keys {
        let load = |value: &str| {
            Config::from_toml_collect(&format!("[{section}]\n{key} = {value}\n")).unwrap()
        };

        let (config, warnings) = load("inf");
        assert_eq!(read(&config), f64::INFINITY, "{section}.{key} = inf");
        assert!(
            warnings.is_empty(),
            "{section}.{key} = inf: got {warnings:?}"
        );

        let (config, warnings) = load("nan");
        assert_eq!(read(&config), read(&defaults), "{section}.{key} = nan");
        assert!(
            warnings
                .iter()
                .any(|w| w.contains(&format!("{section}.{key} "))),
            "{section}.{key} = nan: got {warnings:?}"
        );
    }
}

/// A zoom-in multiplies the zoom by the step, and the camera anchor then
/// divides by the zoom.
#[test]
fn a_zoom_step_not_above_zero_warns_and_keeps_the_default() {
    for value in ["0", "-2", "-inf"] {
        let (config, warnings) =
            Config::from_toml_collect(&format!("[zoom]\nstep = {value}\n")).unwrap();
        assert_eq!(config.zoom_step, 1.1, "step = {value}");
        assert!(
            warnings.iter().any(|w| w.contains("zoom.step ")),
            "step = {value}: got {warnings:?}"
        );
    }
}

#[test]
fn a_positive_finite_zoom_step_loads_unchanged_without_a_warning() {
    for (value, step) in [("0.5", 0.5), ("1", 1.0), ("1.1", 1.1), ("2", 2.0)] {
        let (config, warnings) =
            Config::from_toml_collect(&format!("[zoom]\nstep = {value}\n")).unwrap();
        assert_eq!(config.zoom_step, step, "step = {value}");
        assert!(warnings.is_empty(), "step = {value}: got {warnings:?}");
    }
}

#[test]
fn non_finite_anchor_is_dropped_with_warning() {
    let toml_str = r#"
        [navigation]
        anchors = [[1.0, 2.0], [inf, 0.0], [0.0, nan]]
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(config.nav_anchors, vec![Point::from((1.0, -2.0))]);
    assert_eq!(
        warnings
            .iter()
            .filter(|w| w.contains("anchors") && w.contains("non-finite"))
            .count(),
        2,
        "got: {warnings:?}"
    );
}

/// Each config coordinate is held to its typed limit: the limit itself and a
/// number just inside it load, one just past it warns and is ignored, and the
/// rest of the config (the rule that held it, the keys after it) still loads.
#[test]
fn config_coordinates_past_their_typed_limits_warn_and_are_ignored() {
    use crate::canvas::{CAMERA_LIMIT, POSITION_LIMIT};
    let cam = CAMERA_LIMIT;
    let pos = POSITION_LIMIT;
    let toml_str = format!(
        r#"
        [navigation]
        anchors = [[{cam:?}, {neg_cam:?}], [{cam_inside:?}, 0.0], [{cam_past:?}, 0.0], [0.0, {neg_cam_past:?}]]

        [navigation.bookmarks]
        "edge" = [{neg_cam:?}, {cam:?}]
        "inside" = [{cam_inside:?}, 0.0]
        "past" = [{cam_past:?}, 0.0]
        "past-y" = [0.0, {neg_cam_past:?}]

        [[window_rules]]
        app_id = "edge"
        position = [{pos}, {neg_pos}]

        [[window_rules]]
        app_id = "inside"
        position = [{pos_inside}, 0]

        [[window_rules]]
        app_id = "past"
        position = [{pos_past}, 0]
        size = [400, 300]

        [[window_rules]]
        app_id = "past-y"
        position = [0, {neg_pos_past}]

        [zoom]
        step = 2.0
        "#,
        neg_cam = -cam,
        cam_inside = cam - 1.0,
        cam_past = cam + 1.0,
        neg_cam_past = -(cam + 1.0),
        neg_pos = -pos,
        pos_inside = pos - 1,
        pos_past = pos + 1,
        neg_pos_past = -(pos + 1),
    );
    let (config, warnings) = Config::from_toml_collect(&toml_str).unwrap();

    assert_eq!(
        config.nav_anchors,
        vec![Point::from((cam, cam)), Point::from((cam - 1.0, 0.0))]
    );
    assert_eq!(
        config.navigation_bookmarks.keys().collect::<Vec<_>>(),
        ["edge", "inside"]
    );
    assert_eq!(config.navigation_bookmarks["edge"], [-cam, cam]);
    assert_eq!(config.navigation_bookmarks["inside"], [cam - 1.0, 0.0]);

    let positions: Vec<_> = config.window_rules.iter().map(|r| r.position).collect();
    assert_eq!(
        positions,
        [Some((pos, -pos)), Some((pos - 1, 0)), None, None]
    );
    assert_eq!(
        config.window_rules[2].size,
        Some((400, 300)),
        "the rule keeps what else it sets"
    );
    assert_eq!(config.zoom_step, 2.0, "keys after the rules still load");

    for (needle, count) in [
        ("anchors entry", 2),
        ("[navigation.bookmarks]", 2),
        ("window rule position", 2),
    ] {
        assert_eq!(
            warnings
                .iter()
                .filter(|w| w.contains(needle) && w.contains("must be within"))
                .count(),
            count,
            "{needle}: got {warnings:?}"
        );
    }
    assert_eq!(warnings.len(), 6, "nothing else warns: {warnings:?}");
}

#[test]
fn a_non_ascii_colour_warns_and_keeps_the_default() {
    let toml_str = "[decorations]\nborder_color = \"#a\u{441}\u{441}0\"\n";
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(
        config.decorations.border_color,
        DecorationConfig::default().border_color
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("invalid border_color color")),
        "got: {warnings:?}"
    );
}

#[test]
fn a_nul_in_a_key_binding_drops_it_with_a_warning() {
    let toml_str = "[keybindings]\n\"mod+\\u0000\" = \"close-window\"\n";
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(config.bindings, Config::from_toml("").unwrap().bindings);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("invalid key binding 'mod+\0'")),
        "got: {warnings:?}"
    );
}

#[test]
fn a_nul_in_pass_keys_drops_that_combo_with_a_warning() {
    let toml_str = r#"
        [[window_rules]]
        app_id = "game"
        pass_keys = ["mod+\u0000", "mod+q"]
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let mut kept = parse_key_combo("mod+q", ModKey::Super).unwrap();
    kept.normalize();
    assert_eq!(
        config.window_rules[0].pass_keys,
        Some(PassList::Only(vec![kept]))
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("pass_keys invalid key combo 'mod+\0'")),
        "got: {warnings:?}"
    );
}

#[test]
fn a_nul_in_any_keyboard_layout_field_is_reported() {
    let clean = KeyboardLayout {
        layout: "de".into(),
        variant: "nodeadkeys".into(),
        options: Some("caps:escape".into()),
        model: "pc105".into(),
    };
    assert!(!clean.contains_nul());
    for layout in [
        KeyboardLayout {
            layout: "de\0".into(),
            ..clean.clone()
        },
        KeyboardLayout {
            variant: "nodeadkeys\0".into(),
            ..clean.clone()
        },
        KeyboardLayout {
            options: Some("caps:escape\0".into()),
            ..clean.clone()
        },
        KeyboardLayout {
            model: "pc105\0".into(),
            ..clean.clone()
        },
    ] {
        assert!(layout.contains_nul(), "{layout:?}");
    }
}

#[test]
fn deprecated_animate_blur_warns() {
    let toml_str = r#"
        [effects]
        animate_blur = true
    "#;
    let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("animate_blur is deprecated")),
        "got: {warnings:?}"
    );
}

#[test]
fn animate_blur_fps_zero_is_preserved() {
    let toml_str = r#"
        [effects]
        animate_blur_fps = 0
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(config.effects.animate_blur_fps, 0);
}

#[test]
fn parse_output_rule_negative_scale() {
    let toml_str = r#"
        [[outputs]]
        name = "eDP-1"
        scale = -1.0
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert!(config.output_configs.is_empty());
}

#[test]
fn parse_output_rule_zero_scale() {
    let toml_str = r#"
        [[outputs]]
        name = "eDP-1"
        scale = 0.0
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert!(config.output_configs.is_empty());
}

#[test]
fn parse_output_rule_infinite_scale() {
    let toml_str = r#"
        [[outputs]]
        name = "eDP-1"
        scale = inf
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(config.output_configs.is_empty());
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("bad [[outputs]] entry") && w.contains("'eDP-1'")),
        "got: {warnings:?}"
    );
}

#[test]
fn parse_output_rule_nan_scale() {
    let toml_str = r#"
        [[outputs]]
        name = "eDP-1"
        scale = nan
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(config.output_configs.is_empty());
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("bad [[outputs]] entry") && w.contains("'eDP-1'")),
        "got: {warnings:?}"
    );
}

#[test]
fn parse_output_rule_valid() {
    let toml_str = r#"
        [[outputs]]
        name = "eDP-1"
        scale = 1.5
        transform = "90"
        mode = "2560x1440@144"
        position = [1920, 0]
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(config.output_configs.len(), 1);
    let oc = &config.output_configs[0];
    assert_eq!(oc.name, "eDP-1");
    assert_eq!(oc.scale, Some(1.5));
    assert_eq!(oc.transform, Some(Transform::_90));
    assert_eq!(oc.mode, OutputMode::SizeRefresh(2560, 1440, 144));
    assert_eq!(oc.position, OutputPosition::Fixed(1920, 0));
}

#[test]
fn parse_output_rule_defaults() {
    let toml_str = r#"
        [[outputs]]
        name = "HDMI-A-1"
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(config.output_configs.len(), 1);
    let oc = &config.output_configs[0];
    assert_eq!(oc.scale, None);
    assert_eq!(oc.transform, None);
    assert_eq!(oc.mode, OutputMode::Preferred);
    assert_eq!(oc.position, OutputPosition::Auto);
}

#[test]
fn duplicate_output_names_keeps_first() {
    let toml_str = r#"
        [[outputs]]
        name = "eDP-1"
        scale = 1.5

        [[outputs]]
        name = "eDP-1"
        scale = 2.0
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(config.output_configs.len(), 1);
    assert_eq!(config.output_configs[0].scale, Some(1.5));
}

#[test]
fn output_config_lookup() {
    let toml_str = r#"
        [[outputs]]
        name = "eDP-1"
        scale = 1.5

        [[outputs]]
        name = "HDMI-A-1"
        scale = 1.0
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert!(config.output_config("eDP-1").is_some());
    assert!(config.output_config("HDMI-A-1").is_some());
    assert!(config.output_config("DP-2").is_none());
}

#[test]
fn output_config_wildcard_is_fallback_exact_wins() {
    let toml_str = r#"
        [[outputs]]
        name = "eDP-1"
        scale = 1.5

        [[outputs]]
        name = "*"
        scale = 2.0
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(config.output_config("eDP-1").unwrap().scale, Some(1.5));
    assert_eq!(config.output_config("HDMI-A-1").unwrap().scale, Some(2.0));
    assert_eq!(config.output_config("DP-3").unwrap().scale, Some(2.0));
}

#[test]
fn wildcard_fixed_position_warns_and_falls_back_to_auto() {
    let toml_str = r#"
        [[outputs]]
        name = "*"
        position = [100, 200]
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(config.output_configs[0].position, OutputPosition::Auto);
    assert!(warnings.iter().any(|w| w.contains("wildcard")));
}

#[test]
fn no_outputs_section_produces_empty_vec() {
    let config = Config::from_toml("").unwrap();
    assert!(config.output_configs.is_empty());
}

#[test]
fn focus_placement_absent_defaults_to_center() {
    let config = Config::from_toml("").unwrap();
    assert_eq!(config.focus_placement, FocusPlacement::Center);
}

#[test]
fn focus_placement_top_level_all_variants_parse() {
    let cases = [
        ("center", FocusPlacement::Center),
        ("top", FocusPlacement::Top),
        ("bottom", FocusPlacement::Bottom),
        ("left", FocusPlacement::Left),
        ("right", FocusPlacement::Right),
        ("top-left", FocusPlacement::TopLeft),
        ("top-right", FocusPlacement::TopRight),
        ("bottom-left", FocusPlacement::BottomLeft),
        ("bottom-right", FocusPlacement::BottomRight),
    ];
    for (input, expected) in cases {
        let toml_str = format!(r#"focus_placement = "{input}""#);
        let config = Config::from_toml(&toml_str).unwrap();
        assert_eq!(config.focus_placement, expected, "input: {input}");
    }
}

#[test]
fn unknown_top_level_focus_placement_warns_and_falls_back_to_center() {
    let toml_str = r#"focus_placement = "diagonal""#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(config.focus_placement, FocusPlacement::Center);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("focus_placement") && w.contains("diagonal")),
        "got: {warnings:?}"
    );
}

#[test]
fn output_focus_placement_center_overrides_non_center_top_level() {
    let toml_str = r#"
        focus_placement = "top"

        [[outputs]]
        name = "eDP-1"
        focus_placement = "center"
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(config.focus_placement, FocusPlacement::Top);
    assert_eq!(
        config.output_configs[0].focus_placement,
        Some(FocusPlacement::Center)
    );
}

#[test]
fn output_focus_placement_absent_inherits_top_level() {
    let toml_str = r#"
        [[outputs]]
        name = "eDP-1"
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(config.output_configs[0].focus_placement, None);
}

#[test]
fn invalid_output_focus_placement_keeps_other_fields_and_warns() {
    let toml_str = r#"
        [[outputs]]
        name = "eDP-1"
        scale = 2.0
        mode = "1920x1080"
        focus_placement = "diagonal"
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(config.output_configs.len(), 1);
    let oc = &config.output_configs[0];
    assert_eq!(oc.scale, Some(2.0));
    assert_eq!(oc.mode, OutputMode::Size(1920, 1080));
    assert_eq!(oc.focus_placement, None);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("focus_placement") && w.contains("diagonal")),
        "got: {warnings:?}"
    );
}

#[test]
fn output_outer_gap_overrides_snap_outer_gap() {
    let toml_str = r#"
        [snap]
        outer_gap = 12.0

        [[outputs]]
        name = "eDP-1"
        outer_gap = 40.0
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(config.outer_gap_on("eDP-1"), 40.0);
}

#[test]
fn output_outer_gap_absent_inherits_snap_outer_gap() {
    let toml_str = r#"
        [snap]
        outer_gap = 12.0

        [[outputs]]
        name = "eDP-1"
        scale = 2.0
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(config.outer_gap_on("eDP-1"), 12.0);
}

#[test]
fn output_without_an_entry_uses_snap_outer_gap() {
    let toml_str = r#"
        [snap]
        outer_gap = 12.0

        [[outputs]]
        name = "eDP-1"
        outer_gap = 40.0
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(config.outer_gap_on("HDMI-A-1"), 12.0);
}

#[test]
fn wildcard_output_outer_gap_applies_to_an_output_without_its_own_entry() {
    let toml_str = r#"
        [snap]
        outer_gap = 12.0

        [[outputs]]
        name = "*"
        outer_gap = 30.0
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(config.outer_gap_on("HDMI-A-1"), 30.0);
}

#[test]
fn exact_output_entry_without_outer_gap_does_not_take_the_wildcards() {
    let toml_str = r#"
        [snap]
        outer_gap = 12.0

        [[outputs]]
        name = "*"
        outer_gap = 30.0

        [[outputs]]
        name = "eDP-1"
        scale = 2.0
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(config.outer_gap_on("eDP-1"), 12.0);
}

#[test]
fn invalid_output_outer_gap_keeps_other_fields_and_warns() {
    for value in ["-5.0", "nan", "-inf", "inf"] {
        let toml_str = format!(
            r#"
            [snap]
            outer_gap = 12.0

            [[outputs]]
            name = "eDP-1"
            scale = 2.0
            mode = "1920x1080"
            outer_gap = {value}
            "#
        );
        let (config, warnings) = Config::from_toml_collect(&toml_str).unwrap();
        assert_eq!(config.output_configs.len(), 1, "{value}");
        let oc = &config.output_configs[0];
        assert_eq!(oc.scale, Some(2.0), "{value}");
        assert_eq!(oc.mode, OutputMode::Size(1920, 1080), "{value}");
        assert_eq!(config.outer_gap_on("eDP-1"), 12.0, "{value}");
        assert!(
            warnings.iter().any(|w| w.contains("outer_gap")),
            "{value}: got {warnings:?}"
        );
    }
}

#[test]
fn remember_layout_per_window_parses_from_toml() {
    let toml_str = r#"
        [input.keyboard]
        remember_layout_per_window = true
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert!(config.remember_layout_per_window);
}

#[test]
fn remember_layout_per_window_omitted_in_toml_defaults_false() {
    let config = Config::from_toml("").unwrap();
    assert!(!config.remember_layout_per_window);
}

#[test]
fn modifier_only_keybinding_parses_as_tap() {
    let toml_str = r#"
        [keybindings]
        "alt+shift" = "switch-layout next"
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    let mods = Modifiers {
        alt: true,
        shift: true,
        ..Modifiers::EMPTY
    };
    assert!(matches!(
        config.tap_lookup(&mods),
        Some(Action::SwitchLayout(LayoutSwitch::Next))
    ));
}

#[test]
fn normal_keybinding_is_not_a_tap() {
    let toml_str = r#"
        [keybindings]
        "mod+q" = "close-window"
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert!(config.tap_bindings.is_empty());
}

#[test]
fn bare_mod3_shift_keybinding_parses_as_tap() {
    let toml_str = r#"
        [keybindings]
        "mod3+shift" = "switch-layout next"
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    let mods = Modifiers {
        mod3: true,
        shift: true,
        ..Modifiers::EMPTY
    };
    assert!(matches!(
        config.tap_lookup(&mods),
        Some(Action::SwitchLayout(LayoutSwitch::Next))
    ));
}

#[test]
fn mod_key_mod3_resolves_mod_bindings_without_setting_logo_or_alt() {
    let toml_str = r#"
        mod_key = "mod3"
        [keybindings]
        "mod+q" = "close-window"
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    let sym = parse::parse_key_combo("q", ModKey::Super).unwrap().sym;

    assert_eq!(
        config.lookup(
            &ModifiersState {
                iso_level5_shift: true,
                ..Default::default()
            },
            sym
        ),
        Some(&Action::CloseWindow)
    );
    assert_eq!(
        config.lookup(
            &ModifiersState {
                logo: true,
                ..Default::default()
            },
            sym
        ),
        None,
        "mod_key = mod3 must not also satisfy super/logo bindings"
    );
    assert_eq!(
        config.lookup(
            &ModifiersState {
                alt: true,
                ..Default::default()
            },
            sym
        ),
        None,
        "mod_key = mod3 must not also satisfy alt bindings"
    );
}

#[test]
fn send_to_output_defaults_present_for_mod3_and_super_but_not_alt() {
    for (mod_key_str, mod_key) in [("mod3", ModKey::Mod3), ("super", ModKey::Super)] {
        let toml_str = format!("mod_key = \"{mod_key_str}\"");
        let config = Config::from_toml(&toml_str).unwrap();
        let mut combo = parse::parse_key_combo("mod+alt+up", mod_key).unwrap();
        combo.normalize();
        assert!(
            config.bindings.contains_key(&combo),
            "mod_key = {mod_key_str} should keep the send-to-output defaults"
        );
    }

    let config = Config::from_toml("mod_key = \"alt\"").unwrap();
    assert!(
        !config
            .bindings
            .values()
            .any(|a| matches!(a, Action::SendToOutput(_))),
        "mod_key = alt should drop the send-to-output defaults, \
         which would collapse into the plain alt bindings"
    );
}

#[test]
fn mod3_keybinding_does_not_fire_when_mod3_is_not_held() {
    let toml_str = r#"
        [keybindings]
        "mod3+q" = "close-window"
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    let sym = parse::parse_key_combo("q", ModKey::Super).unwrap().sym;

    assert_eq!(config.lookup(&ModifiersState::default(), sym), None);
    assert_eq!(
        config.lookup(
            &ModifiersState {
                iso_level5_shift: true,
                ..Default::default()
            },
            sym
        ),
        Some(&Action::CloseWindow)
    );
}

#[test]
fn plain_keybinding_does_not_fire_when_mod3_is_also_held() {
    let toml_str = r#"
        [keybindings]
        "shift+q" = "close-window"
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    let sym = parse::parse_key_combo("q", ModKey::Super).unwrap().sym;

    assert_eq!(
        config.lookup(
            &ModifiersState {
                shift: true,
                ..Default::default()
            },
            sym
        ),
        Some(&Action::CloseWindow)
    );
    assert_eq!(
        config.lookup(
            &ModifiersState {
                shift: true,
                iso_level5_shift: true,
                ..Default::default()
            },
            sym
        ),
        None,
        "an extra held modifier (mod3) must break the exact-match lookup"
    );
}

#[test]
fn tap_binding_conflicting_with_xkb_option_warns() {
    let toml_str = r#"
        [keybindings]
        "alt+shift" = "switch-layout next"

        [input.keyboard]
        options = "grp:alt_shift_toggle"
    "#;
    let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("grp:alt_shift_toggle") && w.contains("tap binding")),
        "got: {warnings:?}"
    );
}

#[test]
fn tap_binding_conflict_warns_for_side_specific_toggle() {
    // grp:lalt_lshift_toggle still consumes alt+shift — the warning names the
    // actual option token, not a hard-coded one.
    let toml_str = r#"
        [keybindings]
        "alt+shift" = "switch-layout next"

        [input.keyboard]
        options = "grp:lalt_lshift_toggle,compose:ralt"
    "#;
    let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("grp:lalt_lshift_toggle")),
        "got: {warnings:?}"
    );
}

#[test]
fn tap_binding_with_nonconflicting_xkb_option_does_not_warn() {
    let toml_str = r#"
        [keybindings]
        "alt+shift" = "switch-layout next"

        [input.keyboard]
        options = "grp:caps_toggle"
    "#;
    let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(
        !warnings.iter().any(|w| w.contains("tap binding")),
        "got: {warnings:?}"
    );
}

/// The tap binding warnings `toml_str` gives.
fn tap_option_warnings(toml_str: &str) -> Vec<String> {
    let (_config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    warnings
        .into_iter()
        .filter(|w| w.contains("tap binding"))
        .collect()
}

#[test]
fn tap_binding_conflict_warns_for_a_ctrl_alt_toggle() {
    let warnings = tap_option_warnings(
        "[keybindings]\n\"ctrl+alt\" = \"switch-layout next\"\n\
         [input.keyboard]\noptions = \"grp:ctrl_alt_toggle\"\n",
    );
    assert!(
        matches!(warnings.as_slice(), [w] if w.contains("'ctrl+alt'") && w.contains("grp:ctrl_alt_toggle")),
        "got: {warnings:?}"
    );
}

#[test]
fn a_tap_that_holds_the_switch_pair_and_more_still_conflicts() {
    let warnings = tap_option_warnings(
        "[keybindings]\n\"ctrl+alt+shift\" = \"switch-layout next\"\n\
         [input.keyboard]\noptions = \"grp:alt_shift_toggle\"\n",
    );
    assert_eq!(warnings.len(), 1, "got: {warnings:?}");
}

#[test]
fn a_ctrl_shift_tap_does_not_conflict_with_an_option_that_only_names_ctrl_and_shift() {
    let warnings = tap_option_warnings(
        "[keybindings]\n\"ctrl+shift\" = \"switch-layout next\"\n\
         [input.keyboard]\noptions = \"caps:ctrl_shifted_capslock\"\n",
    );
    assert_eq!(warnings, Vec::<String>::new());
}

#[test]
fn touch_trigger_allows_one_finger() {
    assert_eq!(
        parse_touch_trigger("1-finger-swipe"),
        Ok(GestureTrigger::Swipe { fingers: 1 })
    );
}

#[test]
fn touch_trigger_allows_five_fingers() {
    assert!(parse_touch_trigger("5-finger-swipe").is_ok());
}

#[test]
fn touch_trigger_rejects_zero_fingers() {
    assert!(parse_touch_trigger("0-finger-swipe").is_err());
}

#[test]
fn touch_trigger_rejects_six_fingers() {
    assert!(parse_touch_trigger("6-finger-swipe").is_err());
}

#[test]
fn touch_trigger_parses_tap() {
    assert_eq!(
        parse_touch_trigger("3-finger-tap"),
        Ok(GestureTrigger::Tap { fingers: 3 })
    );
}

#[test]
fn touch_trigger_parses_doubletap() {
    assert_eq!(
        parse_touch_trigger("3-finger-doubletap"),
        Ok(GestureTrigger::Doubletap { fingers: 3 })
    );
}

#[test]
fn touch_trigger_parses_doubletap_swipe() {
    assert_eq!(
        parse_touch_trigger("3-finger-doubletap-swipe"),
        Ok(GestureTrigger::DoubletapSwipe { fingers: 3 })
    );
}

#[test]
fn touch_trigger_parses_hold_swipe() {
    assert_eq!(
        parse_touch_trigger("3-finger-hold-swipe"),
        Ok(GestureTrigger::HoldSwipe { fingers: 3 })
    );
}

#[test]
fn touch_trigger_rejects_plain_hold() {
    assert!(parse_touch_trigger("3-finger-hold").is_err());
}

#[test]
fn touch_trigger_rejects_unknown_type() {
    assert!(parse_touch_trigger("3-finger-bogus").is_err());
}

#[test]
fn touch_tap_accepts_center_window() {
    let trigger = GestureTrigger::Tap { fingers: 3 };
    assert_eq!(
        parse_touch_config_entry(&trigger, "center-window"),
        Ok(GestureConfigEntry::Threshold(ThresholdAction::Fixed(
            Action::CenterWindow
        )))
    );
}

#[test]
fn touch_doubletap_accepts_fit_window() {
    let trigger = GestureTrigger::Doubletap { fingers: 3 };
    assert_eq!(
        parse_touch_config_entry(&trigger, "maximize-window"),
        Ok(GestureConfigEntry::Threshold(ThresholdAction::Fixed(
            Action::FitWindow
        )))
    );
}

#[test]
fn touch_tap_rejects_continuous_action() {
    let trigger = GestureTrigger::Tap { fingers: 3 };
    assert!(parse_touch_config_entry(&trigger, "pan-viewport").is_err());
}

#[test]
fn touch_tap_rejects_center_nearest() {
    // center-nearest needs a swipe direction, which a tap doesn't carry.
    let trigger = GestureTrigger::Tap { fingers: 3 };
    assert!(parse_touch_config_entry(&trigger, "center-nearest").is_err());
}

#[test]
fn touch_swipe_accepts_pan_viewport() {
    let trigger = GestureTrigger::Swipe { fingers: 3 };
    assert_eq!(
        parse_touch_config_entry(&trigger, "pan-viewport"),
        Ok(GestureConfigEntry::Continuous(
            ContinuousAction::PanViewport
        ))
    );
}

#[test]
fn touch_swipe_accepts_threshold_action() {
    let trigger = GestureTrigger::Swipe { fingers: 3 };
    assert_eq!(
        parse_touch_config_entry(&trigger, "center-nearest"),
        Ok(GestureConfigEntry::Threshold(
            ThresholdAction::CenterNearest
        ))
    );
}

#[test]
fn touch_swipe_accepts_move_window() {
    let trigger = GestureTrigger::Swipe { fingers: 3 };
    assert_eq!(
        parse_touch_config_entry(&trigger, "move-window"),
        Ok(GestureConfigEntry::Continuous(ContinuousAction::MoveWindow))
    );
}

#[test]
fn touch_swipe_rejects_zoom() {
    let trigger = GestureTrigger::Swipe { fingers: 3 };
    assert!(parse_touch_config_entry(&trigger, "zoom").is_err());
}

#[test]
fn touch_hold_swipe_accepts_resize_window() {
    let trigger = GestureTrigger::HoldSwipe { fingers: 3 };
    assert_eq!(
        parse_touch_config_entry(&trigger, "resize-window"),
        Ok(GestureConfigEntry::Continuous(
            ContinuousAction::ResizeWindow
        ))
    );
}

#[test]
fn touch_hold_swipe_accepts_move_window() {
    let trigger = GestureTrigger::HoldSwipe { fingers: 3 };
    assert_eq!(
        parse_touch_config_entry(&trigger, "move-window"),
        Ok(GestureConfigEntry::Continuous(ContinuousAction::MoveWindow))
    );
}

#[test]
fn touch_hold_swipe_accepts_snapped_window_grabs() {
    // Touch shares the trackpad's window-grab action set, snapped included.
    let trigger = GestureTrigger::HoldSwipe { fingers: 3 };
    assert_eq!(
        parse_touch_config_entry(&trigger, "resize-window-snapped"),
        Ok(GestureConfigEntry::Continuous(
            ContinuousAction::ResizeWindowSnapped
        ))
    );
    assert_eq!(
        parse_touch_config_entry(&trigger, "move-snapped-windows"),
        Ok(GestureConfigEntry::Continuous(
            ContinuousAction::MoveSnappedWindows
        ))
    );
}

#[test]
fn touch_doubletap_swipe_accepts_snapped_window_grabs() {
    let trigger = GestureTrigger::DoubletapSwipe { fingers: 3 };
    assert_eq!(
        parse_touch_config_entry(&trigger, "move-snapped-windows"),
        Ok(GestureConfigEntry::Continuous(
            ContinuousAction::MoveSnappedWindows
        ))
    );
    assert_eq!(
        parse_touch_config_entry(&trigger, "resize-window-snapped"),
        Ok(GestureConfigEntry::Continuous(
            ContinuousAction::ResizeWindowSnapped
        ))
    );
}

#[test]
fn gesture_doubletap_swipe_accepts_move_snapped_windows() {
    // The trackpad path shares the same window-grab action set.
    let trigger = GestureTrigger::DoubletapSwipe { fingers: 3 };
    assert_eq!(
        parse_gesture_config_entry(&trigger, "move-snapped-windows"),
        Ok(GestureConfigEntry::Continuous(
            ContinuousAction::MoveSnappedWindows
        ))
    );
}

#[test]
fn touch_hold_swipe_rejects_pan_viewport() {
    let trigger = GestureTrigger::HoldSwipe { fingers: 3 };
    assert!(parse_touch_config_entry(&trigger, "pan-viewport").is_err());
}

#[test]
fn default_touch_bindings_on_canvas_one_finger_swipe_pans() {
    let bindings = default_touch_bindings();
    assert_eq!(
        bindings
            .on_canvas
            .get(&GestureTrigger::Swipe { fingers: 1 }),
        Some(&GestureConfigEntry::Continuous(
            ContinuousAction::PanViewport
        ))
    );
}

#[test]
fn default_touch_bindings_anywhere_three_finger_tap_centers_window() {
    let bindings = default_touch_bindings();
    assert_eq!(
        bindings.anywhere.get(&GestureTrigger::Tap { fingers: 3 }),
        Some(&GestureConfigEntry::Threshold(ThresholdAction::Fixed(
            Action::CenterWindow
        )))
    );
}

#[test]
fn default_touch_bindings_window_targeted_gestures_bind_on_window() {
    let bindings = default_touch_bindings();
    assert_eq!(
        bindings
            .on_window
            .get(&GestureTrigger::Doubletap { fingers: 3 }),
        Some(&GestureConfigEntry::Threshold(ThresholdAction::Fixed(
            Action::FitWindowSnapped
        )))
    );
    assert_eq!(
        bindings
            .on_window
            .get(&GestureTrigger::DoubletapSwipe { fingers: 3 }),
        Some(&GestureConfigEntry::Continuous(
            ContinuousAction::MoveWindow
        ))
    );
    assert_eq!(
        bindings
            .on_window
            .get(&GestureTrigger::HoldSwipe { fingers: 3 }),
        Some(&GestureConfigEntry::Continuous(
            ContinuousAction::ResizeWindowSnapped
        ))
    );
    // Forwarding tiers (1-2 fingers on a window) stay unbound.
    assert!(
        !bindings
            .on_window
            .contains_key(&GestureTrigger::Swipe { fingers: 2 })
    );
}

#[test]
fn touch_anywhere_override_replaces_default_action() {
    let toml_str = r#"
        [touch.anywhere]
        "3-finger-swipe" = "center-nearest"
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(
        config.touch_lookup(
            &GestureTrigger::Swipe { fingers: 3 },
            BindingContext::Anywhere
        ),
        Some(&GestureConfigEntry::Threshold(
            ThresholdAction::CenterNearest
        ))
    );
}

#[test]
fn touch_none_removes_default_binding() {
    let toml_str = r#"
        [touch.on-canvas]
        "2-finger-pinch" = "none"
    "#;
    let config = Config::from_toml(toml_str).unwrap();
    assert_eq!(
        config.touch_lookup(
            &GestureTrigger::Pinch { fingers: 2 },
            BindingContext::OnCanvas
        ),
        None
    );
}

#[test]
fn touch_lookup_on_window_falls_back_to_anywhere_default() {
    let config = Config::from_toml("").unwrap();
    assert_eq!(
        config.touch_lookup(
            &GestureTrigger::Swipe { fingers: 3 },
            BindingContext::OnWindow
        ),
        Some(&GestureConfigEntry::Continuous(
            ContinuousAction::PanViewport
        ))
    );
}

#[test]
fn touch_lookup_on_canvas_falls_back_to_anywhere_default() {
    let config = Config::from_toml("").unwrap();
    assert_eq!(
        config.touch_lookup(
            &GestureTrigger::Swipe { fingers: 3 },
            BindingContext::OnCanvas
        ),
        Some(&GestureConfigEntry::Continuous(
            ContinuousAction::PanViewport
        ))
    );
}

/// Looked up for a layer surface (`Anywhere`), a binding that moves or resizes
/// a window counts as unbound, for trackpad and touch alike; every other
/// stays, and on a window all of them apply.
#[test]
fn an_anywhere_lookup_drops_the_window_actions_and_keeps_every_other() {
    let cases = [
        ("5-finger-swipe", "move-window", false),
        ("5-finger-swipe", "move-snapped-windows", false),
        ("5-finger-swipe", "resize-window", false),
        ("5-finger-swipe", "resize-window-snapped", false),
        ("5-finger-swipe", "pan-viewport", true),
        ("5-finger-swipe", "adaptive-pan center 300", true),
        ("5-finger-pinch", "zoom", true),
        ("5-finger-swipe", "center-nearest", true),
        ("5-finger-swipe", "zoom-in", true),
    ];
    let mods = ModifiersState::default();
    for (trigger, action, kept) in cases {
        let (config, warnings) = Config::from_toml_collect(&format!(
            "[gestures.anywhere]\n\"{trigger}\" = \"{action}\"\n\
             [touch.anywhere]\n\"{trigger}\" = \"{action}\"\n"
        ))
        .unwrap();
        assert_eq!(warnings, Vec::<String>::new(), "{action}");
        let trigger = parse_gesture_trigger(trigger).unwrap();

        assert_eq!(
            config
                .gesture_lookup(&mods, &trigger, BindingContext::Anywhere)
                .is_some(),
            kept,
            "trackpad {action}"
        );
        assert_eq!(
            config
                .touch_lookup(&trigger, BindingContext::Anywhere)
                .is_some(),
            kept,
            "touch {action}"
        );
        assert!(
            config
                .gesture_lookup(&mods, &trigger, BindingContext::OnWindow)
                .is_some(),
            "trackpad {action} on a window"
        );
        assert!(
            config
                .touch_lookup(&trigger, BindingContext::OnWindow)
                .is_some(),
            "touch {action} on a window"
        );
    }
}

#[test]
fn invalid_touch_binding_is_skipped_and_default_remains() {
    let toml_str = r#"
        [touch.anywhere]
        "3-finger-tap" = "pan-viewport"
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(
        config.touch_lookup(
            &GestureTrigger::Tap { fingers: 3 },
            BindingContext::Anywhere
        ),
        Some(&GestureConfigEntry::Threshold(ThresholdAction::Fixed(
            Action::CenterWindow
        )))
    );
    assert!(
        warnings.iter().any(|w| w.contains("invalid touch binding")),
        "got: {warnings:?}"
    );
}

fn has_shadow_warning(warnings: &[String], section_table: &str, combo: &str) -> bool {
    warnings
        .iter()
        .any(|w| w.contains("will never fire") && w.contains(section_table) && w.contains(combo))
}

#[test]
fn shadowed_direction_binding_same_context_warns() {
    let toml_str = r#"
        [gestures.on-canvas]
        "3-finger-swipe" = "pan-viewport"
        "3-finger-swipe-up" = "home-toggle"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(
        has_shadow_warning(&warnings, "[gestures.on-canvas]", "3-finger-swipe-up"),
        "got: {warnings:?}"
    );
}

#[test]
fn shadowed_direction_binding_cross_context_fallback_warns() {
    // Direction on-window, continuous base in anywhere: the on-window
    // resolution falls back to the anywhere continuous swipe.
    let toml_str = r#"
        [gestures.anywhere]
        "mod+3-finger-swipe" = "pan-viewport"
        [gestures.on-window]
        "mod+3-finger-swipe-right" = "home-toggle"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(
        has_shadow_warning(&warnings, "[gestures.on-window]", "3-finger-swipe-right"),
        "got: {warnings:?}"
    );
}

#[test]
fn direction_binding_over_non_continuous_base_does_not_warn() {
    // Base 4-finger swipe is the default focus-nearest (threshold); an
    // unbound base (5-finger, unbound here) never shadows — neither warns.
    let toml_str = r#"
        [gestures.anywhere]
        "4-finger-swipe-up" = "home-toggle"
        "5-finger-swipe" = "none"
        "5-finger-swipe-down" = "home-toggle"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(
        !warnings.iter().any(|w| w.contains("will never fire")),
        "got: {warnings:?}"
    );
}

#[test]
fn shadowed_touch_direction_binding_warns() {
    let toml_str = r#"
        [touch.anywhere]
        "3-finger-swipe" = "pan-viewport"
        "3-finger-swipe-up" = "home-toggle"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(
        has_shadow_warning(&warnings, "[touch.anywhere]", "3-finger-swipe-up"),
        "got: {warnings:?}"
    );
}

#[test]
fn default_config_has_no_shadow_warnings() {
    let (_, warnings) = Config::from_toml_collect("").unwrap();
    assert!(
        !warnings.iter().any(|w| w.contains("will never fire")),
        "got: {warnings:?}"
    );
}

fn mouse_key(s: &str) -> MouseBinding {
    parse_mouse_binding(s, ModKey::Super).unwrap()
}

fn gesture_key(s: &str) -> GestureBinding {
    parse_gesture_binding(s, ModKey::Super).unwrap()
}

#[test]
fn mouse_user_binding_lands_only_in_its_context() {
    let toml_str = r#"
        [mouse.on-window]
        "ctrl+left" = "move-window"
    "#;
    let (config, _) = Config::from_toml_collect(toml_str).unwrap();
    let key = mouse_key("ctrl+left");
    assert_eq!(
        config.mouse.on_window.get(&key),
        Some(&MouseAction::MoveWindow)
    );
    assert_eq!(config.mouse.on_canvas.get(&key), None);
    assert_eq!(config.mouse.anywhere.get(&key), None);
}

#[test]
fn mouse_none_unbinds_default_in_its_context() {
    let defaults = Config::from_toml("").unwrap();
    assert!(defaults.mouse.on_canvas.contains_key(&mouse_key("left")));
    let toml_str = r#"
        [mouse.on-canvas]
        "left" = "none"
    "#;
    let (config, _) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(config.mouse.on_canvas.get(&mouse_key("left")), None);
}

#[test]
fn mouse_none_leaves_the_same_key_in_other_contexts() {
    // "mod+left" is an anywhere default.
    let toml_str = r#"
        [mouse.on-window]
        "mod+left" = "none"
    "#;
    let (config, _) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(
        config.mouse.anywhere.get(&mouse_key("mod+left")),
        Some(&MouseAction::PanViewport)
    );
}

/// `trigger` = `action` in [mouse.anywhere]: the binding as loaded and the
/// load's warnings.
fn mouse_binding(trigger: &str, action: &str) -> (Option<MouseAction>, Vec<String>) {
    let toml = format!("[mouse.anywhere]\n\"{trigger}\" = \"{action}\"\n");
    let (config, warnings) = Config::from_toml_collect(&toml).unwrap();
    let bound = config.mouse.anywhere.get(&mouse_key(trigger)).cloned();
    (bound, warnings)
}

#[test]
fn a_mouse_binding_that_does_not_fit_its_trigger_is_refused_with_what_it_needs() {
    for (trigger, action, needs) in [
        ("ctrl+wheel-up", "move-window", "move-window needs a button"),
        (
            "ctrl+wheel-down",
            "resize-window-snapped",
            "resize-window-snapped needs a button",
        ),
        (
            "ctrl+wheel-up",
            "pan-viewport",
            "pan-viewport needs a button, trackpad-scroll or wheel-scroll",
        ),
        (
            "ctrl+wheel-down",
            "zoom",
            "zoom needs trackpad-scroll or wheel-scroll",
        ),
        (
            "ctrl+wheel-up",
            "center-nearest",
            "center-nearest needs a button, or a direction after it",
        ),
        (
            "ctrl+wheel-scroll",
            "move-snapped-windows",
            "move-snapped-windows needs a button",
        ),
        (
            "ctrl+wheel-down",
            "focus-nearest",
            "focus-nearest needs a button, or a direction after it",
        ),
        (
            "ctrl+trackpad-scroll",
            "focus-nearest",
            "focus-nearest needs a button",
        ),
        (
            "ctrl+wheel-scroll",
            "center-nearest",
            "center-nearest needs a button",
        ),
        (
            "ctrl+wheel-scroll",
            "adaptive-pan focus 300",
            "adaptive-pan needs a button",
        ),
        (
            "ctrl+trackpad-scroll",
            "zoom-in",
            "zoom-in needs a button, wheel-up or wheel-down",
        ),
        (
            "ctrl+wheel-scroll",
            "exec foo --bar",
            "exec needs a button, wheel-up or wheel-down",
        ),
        (
            "ctrl+middle",
            "zoom",
            "zoom needs trackpad-scroll or wheel-scroll",
        ),
    ] {
        let (bound, warnings) = mouse_binding(trigger, action);
        assert_eq!(bound, None, "{trigger} = {action}");
        assert_eq!(
            warnings,
            [format!(
                "config: invalid mouse binding '{trigger}' = '{action}': {needs}"
            )],
            "{trigger} = {action}"
        );
    }
}

#[test]
fn a_mouse_binding_that_fits_its_trigger_loads_with_no_warning() {
    for (trigger, action) in [
        ("ctrl+left", "move-window"),
        ("ctrl+right", "resize-window"),
        ("ctrl+back", "pan-viewport"),
        ("ctrl+forward", "center-nearest"),
        ("ctrl+middle", "adaptive-pan center 400"),
        ("ctrl+middle", "close-window"),
        ("ctrl+wheel-up", "zoom-in"),
        ("ctrl+wheel-down", "center-nearest up"),
        ("ctrl+wheel-scroll", "pan-viewport"),
        ("ctrl+trackpad-scroll", "zoom"),
    ] {
        let (bound, warnings) = mouse_binding(trigger, action);
        assert!(warnings.is_empty(), "{trigger} = {action}: {warnings:?}");
        assert_eq!(
            bound,
            Some(parse_mouse_action(action).unwrap()),
            "{trigger} = {action}"
        );
    }
}

#[test]
fn key_unparsable_action_warns_with_exact_text() {
    let toml_str = r#"
        [keybindings]
        "mod+y" = "bogus"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let e = parse_action("bogus").unwrap_err();
    assert_eq!(
        warnings,
        [format!(
            "config: invalid key binding 'mod+y' = 'bogus': {e}"
        )]
    );
}

#[test]
fn tap_unparsable_action_warns_with_exact_text() {
    let toml_str = r#"
        [keybindings]
        "alt+shift" = "bogus"
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let e = parse_action("bogus").unwrap_err();
    assert_eq!(
        warnings,
        [format!(
            "config: invalid tap binding 'alt+shift' = 'bogus': {e}"
        )]
    );
    assert!(config.tap_bindings.is_empty());
}

#[test]
fn key_unparsable_combo_warns_with_exact_text() {
    let toml_str = r#"
        [keybindings]
        "mod+nosuchkey" = "center-window"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let e = parse::parse_key_combo("mod+nosuchkey", ModKey::Super).unwrap_err();
    assert_eq!(
        warnings,
        [format!("config: invalid key binding 'mod+nosuchkey': {e}")]
    );
}

#[test]
fn mouse_unparsable_key_warns_with_exact_text() {
    let toml_str = r#"
        [mouse.on-window]
        "bogus" = "move-window"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let e = parse_mouse_binding("bogus", ModKey::Super).unwrap_err();
    assert_eq!(
        warnings,
        [format!("config: invalid mouse binding 'bogus': {e}")]
    );
}

#[test]
fn mouse_unparsable_action_warns_with_exact_text() {
    let toml_str = r#"
        [mouse.on-window]
        "ctrl+left" = "bogus"
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let e = parse_mouse_action("bogus").unwrap_err();
    assert_eq!(
        warnings,
        [format!(
            "config: invalid mouse binding 'ctrl+left' = 'bogus': {e}"
        )]
    );
    assert_eq!(config.mouse.on_window.get(&mouse_key("ctrl+left")), None);
}

#[test]
fn mouse_none_on_unparsable_key_still_warns() {
    let toml_str = r#"
        [mouse.on-window]
        "bogus" = "none"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let e = parse_mouse_binding("bogus", ModKey::Super).unwrap_err();
    assert_eq!(
        warnings,
        [format!("config: invalid mouse binding 'bogus': {e}")]
    );
}

#[test]
fn gesture_user_binding_lands_only_in_its_context() {
    let toml_str = r#"
        [gestures.on-window]
        "mod+4-finger-hold" = "home-toggle"
    "#;
    let (config, _) = Config::from_toml_collect(toml_str).unwrap();
    let key = gesture_key("mod+4-finger-hold");
    let expected = Some(&GestureConfigEntry::Threshold(ThresholdAction::Fixed(
        Action::HomeToggle,
    )));
    assert_eq!(config.gestures.on_window.get(&key), expected);
    assert_eq!(config.gestures.on_canvas.get(&key), None);
    assert_eq!(config.gestures.anywhere.get(&key), None);
}

#[test]
fn gesture_none_unbinds_default_in_its_context() {
    let defaults = Config::from_toml("").unwrap();
    assert!(
        defaults
            .gestures
            .on_canvas
            .contains_key(&gesture_key("2-finger-pinch"))
    );
    let toml_str = r#"
        [gestures.on-canvas]
        "2-finger-pinch" = "none"
    "#;
    let (config, _) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(
        config
            .gestures
            .on_canvas
            .get(&gesture_key("2-finger-pinch")),
        None
    );
}

#[test]
fn gesture_none_leaves_the_same_key_in_other_contexts() {
    // "3-finger-swipe" is an anywhere default.
    let toml_str = r#"
        [gestures.on-window]
        "3-finger-swipe" = "none"
    "#;
    let (config, _) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(
        config.gestures.anywhere.get(&gesture_key("3-finger-swipe")),
        Some(&GestureConfigEntry::Continuous(
            ContinuousAction::PanViewport
        ))
    );
}

#[test]
fn gesture_unparsable_key_warns_with_exact_text() {
    let toml_str = r#"
        [gestures.anywhere]
        "bogus" = "home-toggle"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let e = parse_gesture_binding("bogus", ModKey::Super).unwrap_err();
    assert_eq!(
        warnings,
        [format!("config: invalid gesture binding 'bogus': {e}")]
    );
}

#[test]
fn gesture_unparsable_action_warns_with_exact_text() {
    let toml_str = r#"
        [gestures.anywhere]
        "mod+4-finger-hold" = "bogus"
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let key = gesture_key("mod+4-finger-hold");
    let e = parse_gesture_config_entry(&key.trigger, "bogus").unwrap_err();
    assert_eq!(
        warnings,
        [format!(
            "config: invalid gesture binding 'mod+4-finger-hold' = 'bogus': {e}"
        )]
    );
    assert_eq!(config.gestures.anywhere.get(&key), None);
}

#[test]
fn gesture_none_on_unparsable_key_still_warns() {
    let toml_str = r#"
        [gestures.anywhere]
        "bogus" = "none"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let e = parse_gesture_binding("bogus", ModKey::Super).unwrap_err();
    assert_eq!(
        warnings,
        [format!("config: invalid gesture binding 'bogus': {e}")]
    );
}

#[test]
fn gesture_direction_over_default_pan_warns_until_base_swipe_is_none() {
    let shadowed = r#"
        [gestures.anywhere]
        "3-finger-swipe-up" = "home-toggle"
    "#;
    let (_, warnings) = Config::from_toml_collect(shadowed).unwrap();
    assert!(
        has_shadow_warning(&warnings, "[gestures.anywhere]", "3-finger-swipe-up"),
        "got: {warnings:?}"
    );

    let unshadowed = r#"
        [gestures.anywhere]
        "3-finger-swipe" = "none"
        "3-finger-swipe-up" = "home-toggle"
    "#;
    let (_, warnings) = Config::from_toml_collect(unshadowed).unwrap();
    assert!(warnings.is_empty(), "got: {warnings:?}");
}

#[test]
fn mouse_and_gesture_mod_bindings_resolve_to_the_configured_mod_key() {
    let toml_str = r#"
        mod_key = "alt"

        [mouse.on-canvas]
        "mod+right" = "center-nearest"

        [gestures.on-canvas]
        "mod+4-finger-hold" = "home-toggle"
    "#;
    let (config, _) = Config::from_toml_collect(toml_str).unwrap();

    let alt_mouse = parse_mouse_binding("mod+right", ModKey::Alt).unwrap();
    assert_eq!(
        config.mouse.on_canvas.get(&alt_mouse),
        Some(&MouseAction::CenterNearest)
    );
    assert_eq!(config.mouse.on_canvas.get(&mouse_key("mod+right")), None);

    let alt_gesture = parse_gesture_binding("mod+4-finger-hold", ModKey::Alt).unwrap();
    assert_eq!(
        config.gestures.on_canvas.get(&alt_gesture),
        Some(&GestureConfigEntry::Threshold(ThresholdAction::Fixed(
            Action::HomeToggle
        )))
    );
    assert_eq!(
        config
            .gestures
            .on_canvas
            .get(&gesture_key("mod+4-finger-hold")),
        None
    );
}

#[test]
fn touch_user_binding_lands_only_in_its_context() {
    let toml_str = r#"
        [touch.on-canvas]
        "2-finger-tap" = "home-toggle"
    "#;
    let (config, _) = Config::from_toml_collect(toml_str).unwrap();
    let key = GestureTrigger::Tap { fingers: 2 };
    let expected = Some(&GestureConfigEntry::Threshold(ThresholdAction::Fixed(
        Action::HomeToggle,
    )));
    assert_eq!(config.touch_gestures.on_canvas.get(&key), expected);
    assert_eq!(config.touch_gestures.on_window.get(&key), None);
    assert_eq!(config.touch_gestures.anywhere.get(&key), None);
}

/// `parse_action` trims what it reads, so `" none "` reaches the parser as
/// `"none"`; the unbind compares tested the raw string, refused it as an
/// invalid action, and left the key on its default.
#[test]
fn a_padded_none_unbinds_like_a_bare_one() {
    let combo = |s| {
        let mut c = parse::parse_key_combo(s, ModKey::Super).unwrap();
        c.normalize();
        c
    };
    let (defaults, _) = Config::from_toml_collect("").unwrap();
    assert!(defaults.bindings.contains_key(&combo("mod+q")));
    assert!(defaults.mouse.on_canvas.contains_key(&mouse_key("left")));
    assert!(
        defaults
            .gestures
            .on_canvas
            .contains_key(&gesture_key("2-finger-pinch"))
    );
    assert!(
        defaults
            .touch_gestures
            .anywhere
            .contains_key(&GestureTrigger::Swipe { fingers: 3 })
    );
    let toml_str = r#"
        [keybindings]
        "mod+q" = " none "
        [mouse.on-canvas]
        "left" = " none "
        [gestures.on-canvas]
        "2-finger-pinch" = " none "
        [touch.anywhere]
        "3-finger-swipe" = " none "
    "#;
    let (config, warnings) = Config::from_toml_collect(toml_str).unwrap();
    assert!(!config.bindings.contains_key(&combo("mod+q")));
    assert!(!config.mouse.on_canvas.contains_key(&mouse_key("left")));
    assert!(
        !config
            .gestures
            .on_canvas
            .contains_key(&gesture_key("2-finger-pinch"))
    );
    assert!(
        !config
            .touch_gestures
            .anywhere
            .contains_key(&GestureTrigger::Swipe { fingers: 3 })
    );
    assert!(warnings.is_empty(), "got: {warnings:?}");
}

#[test]
fn touch_none_unbinds_default_in_its_context() {
    let toml_str = r#"
        [touch.anywhere]
        "3-finger-swipe" = "none"
    "#;
    let (config, _) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(
        config
            .touch_gestures
            .anywhere
            .get(&GestureTrigger::Swipe { fingers: 3 }),
        None
    );
}

#[test]
fn touch_none_leaves_the_same_key_in_other_contexts() {
    // "3-finger-swipe" is an anywhere default.
    let toml_str = r#"
        [touch.on-window]
        "3-finger-swipe" = "none"
    "#;
    let (config, _) = Config::from_toml_collect(toml_str).unwrap();
    assert_eq!(
        config
            .touch_gestures
            .anywhere
            .get(&GestureTrigger::Swipe { fingers: 3 }),
        Some(&GestureConfigEntry::Continuous(
            ContinuousAction::PanViewport
        ))
    );
}

#[test]
fn touch_unparsable_key_warns_with_exact_text() {
    let toml_str = r#"
        [touch.anywhere]
        "bogus" = "home-toggle"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let e = parse_touch_trigger("bogus").unwrap_err();
    assert_eq!(
        warnings,
        [format!("config: invalid touch binding 'bogus': {e}")]
    );
}

#[test]
fn touch_unparsable_action_warns_with_exact_text() {
    let toml_str = r#"
        [touch.anywhere]
        "3-finger-tap" = "bogus"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let trigger = GestureTrigger::Tap { fingers: 3 };
    let e = parse_touch_config_entry(&trigger, "bogus").unwrap_err();
    assert_eq!(
        warnings,
        [format!(
            "config: invalid touch binding '3-finger-tap' = 'bogus': {e}"
        )]
    );
}

#[test]
fn touch_none_on_unparsable_key_still_warns() {
    let toml_str = r#"
        [touch.anywhere]
        "bogus" = "none"
    "#;
    let (_, warnings) = Config::from_toml_collect(toml_str).unwrap();
    let e = parse_touch_trigger("bogus").unwrap_err();
    assert_eq!(
        warnings,
        [format!("config: invalid touch binding 'bogus': {e}")]
    );
}

#[test]
fn touch_direction_over_default_pan_warns_until_base_swipe_is_none() {
    let shadowed = r#"
        [touch.anywhere]
        "3-finger-swipe-up" = "home-toggle"
    "#;
    let (_, warnings) = Config::from_toml_collect(shadowed).unwrap();
    assert!(
        has_shadow_warning(&warnings, "[touch.anywhere]", "3-finger-swipe-up"),
        "got: {warnings:?}"
    );

    let unshadowed = r#"
        [touch.anywhere]
        "3-finger-swipe" = "none"
        "3-finger-swipe-up" = "home-toggle"
    "#;
    let (_, warnings) = Config::from_toml_collect(unshadowed).unwrap();
    assert!(warnings.is_empty(), "got: {warnings:?}");
}

/// Self-cleaning unique temp directory (mirrors the helpers in
/// `desktop_entry` and `session`, which this module can't reach).
struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "driftwm-config-check-test-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn check_from_missing_file_is_ok_with_no_warnings() {
    let tmp = TempDir::new();
    let path = tmp.path.join("does-not-exist.toml");
    let warnings = Config::check_from(&path).unwrap();
    assert!(warnings.is_empty());
}

#[test]
fn check_from_malformed_toml_is_err() {
    let tmp = TempDir::new();
    let path = tmp.path.join("config.toml");
    std::fs::write(&path, "this is not [ valid toml").unwrap();
    assert!(Config::check_from(&path).is_err());
}

#[test]
fn check_from_unknown_top_level_key_is_err() {
    let tmp = TempDir::new();
    let path = tmp.path.join("config.toml");
    // There is no `[general]` table; `deny_unknown_fields` rejects it.
    std::fs::write(&path, "[general]\n").unwrap();
    assert!(Config::check_from(&path).is_err());
}

#[test]
fn check_from_valid_config_is_ok_with_no_warnings() {
    let tmp = TempDir::new();
    let path = tmp.path.join("config.toml");
    std::fs::write(&path, "mod_key = \"alt\"\nfocus_follows_mouse = true\n").unwrap();
    let warnings = Config::check_from(&path).unwrap();
    assert!(warnings.is_empty());
}

#[test]
fn check_from_unreadable_path_is_err() {
    let tmp = TempDir::new();
    // A directory reads as EISDIR, not NotFound — that is a hard failure.
    assert!(Config::check_from(&tmp.path).is_err());
}

#[test]
fn check_from_bad_value_is_ok_with_warnings() {
    let tmp = TempDir::new();
    let path = tmp.path.join("config.toml");
    std::fs::write(&path, "mod_key = \"bogus\"\n").unwrap();
    let warnings = Config::check_from(&path).unwrap();
    assert!(!warnings.is_empty());
}

#[test]
fn spawn_locked_without_a_command_is_a_config_error_like_spawn() {
    assert!(parse_action("spawn").is_err());
    assert!(parse_action("spawn-locked").is_err());
    assert_eq!(
        parse_action("spawn-locked playerctl next"),
        Ok(Action::SpawnLocked("playerctl next".into()))
    );

    let (_, warnings) =
        Config::from_toml_collect("[keybindings]\n\"XF86AudioMute\" = \"spawn-locked\"\n").unwrap();
    assert!(!warnings.is_empty(), "a bare spawn-locked binding warns");
}

#[test]
fn the_default_volume_brightness_and_media_keys_run_while_locked() {
    let config = Config::from_toml("").unwrap();
    for name in [
        "XF86AudioRaiseVolume",
        "XF86AudioLowerVolume",
        "XF86AudioMute",
        "XF86MonBrightnessUp",
        "XF86MonBrightnessDown",
        "XF86AudioPlay",
        "XF86AudioPause",
        "XF86AudioNext",
        "XF86AudioPrev",
        "XF86AudioStop",
    ] {
        let sym = parse::parse_key_combo(name, ModKey::Super).unwrap().sym;
        assert!(
            matches!(
                config.lookup(&ModifiersState::default(), sym),
                Some(Action::SpawnLocked(_))
            ),
            "{name} should be bound to spawn-locked"
        );
    }
}

#[test]
fn config_path_uses_xdg_config_home_only_when_it_is_absolute() {
    let from_home = std::path::PathBuf::from("/home/u/.config/driftwm/config.toml");
    assert_eq!(config_path_in(Some(""), Some("/home/u")), from_home);
    assert_eq!(config_path_in(Some("rel/dir"), Some("/home/u")), from_home);
    assert_eq!(
        config_path_in(Some("/x"), Some("/home/u")),
        std::path::PathBuf::from("/x/driftwm/config.toml")
    );
}
