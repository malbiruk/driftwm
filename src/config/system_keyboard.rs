//! The keyboard layout systemd-localed holds, for a config that names none.

use std::collections::HashMap;
use std::hash::Hash;

use serde::Deserialize;

use super::{
    Action, Config, ContextBindings, GestureConfigEntry, KeyboardLayout, LayoutSwitch, Modifiers,
    MouseAction, ThresholdAction, tap_combo_label,
};

/// The chord that switches a list of layouts from the system that nothing else
/// switches.
const FALLBACK_SWITCH: Modifiers = Modifiers {
    alt: true,
    shift: true,
    ..Modifiers::EMPTY
};

/// What [`Config::use_system_keyboard`] made of the system's layout switch
/// options, each as `(option, chord)`.
#[derive(Debug, Default, PartialEq)]
pub struct SystemKeyboard {
    /// Options that became a tap binding of their chord.
    pub taps: Vec<(String, String)>,
    /// Options dropped with no tap because `[keybindings]` names their chord.
    pub chords_in_keybindings: Vec<(String, String)>,
    /// Several layouts and nothing to switch them got a tap of this chord.
    pub added_switch: Option<String>,
    /// Several layouts and nothing to switch them, and `[keybindings]` names
    /// alt+shift, so nothing switches them.
    pub unswitched: bool,
}

impl Config {
    /// Installs `system` as the keyboard layout when the config names none of
    /// layout, variant, options and model, and says what became of its layout
    /// switch options; `None` when nothing was installed.
    ///
    /// A switch on a modifier pair makes the pair's second key a switch inside
    /// xkb, which stops every binding that holds the pair, so it does not reach
    /// xkb: with two or more layouts a tap of the pair switches instead, unless
    /// `[keybindings]` names that chord. Two or more layouts that nothing
    /// switches, no `grp:` option and no `switch-layout` binding, get a tap of
    /// alt+shift unless `[keybindings]` names it.
    pub fn use_system_keyboard(&mut self, system: &KeyboardLayout) -> Option<SystemKeyboard> {
        if !self.keyboard_layout_unset || system.layout.is_empty() {
            return None;
        }
        let options = system.options.as_deref().unwrap_or_default();
        let kept: Vec<&str> = options
            .split(',')
            .filter(|option| switch_chord(option.trim()).is_none())
            .collect();
        self.keyboard_layout = KeyboardLayout {
            layout: system.layout.clone(),
            variant: system.variant.clone(),
            // Empty but set once a switch is dropped, so that
            // XKB_DEFAULT_OPTIONS cannot put it back.
            options: (!options.is_empty()).then(|| kept.join(",")),
            model: system.model.clone(),
        };
        self.layout_from_system = true;
        Some(self.add_system_taps(system))
    }

    /// Takes the keyboard layout of `old`, for a reload whose layout xkb
    /// rejected. When that layout is the system's, the system's taps are the
    /// ones this config's bindings give, as on any load.
    pub fn keep_keyboard_of(&mut self, old: &Config, system: Option<&KeyboardLayout>) {
        self.keyboard_layout = old.keyboard_layout.clone();
        self.layout_from_system = old.layout_from_system;
        self.drop_system_taps();
        if self.layout_from_system
            && let Some(system) = system
        {
            self.add_system_taps(system);
        }
    }

    /// Takes xkb's default layout in place of one it rejected at start-up.
    pub fn use_default_keyboard(&mut self) {
        self.keyboard_layout = KeyboardLayout {
            layout: "us".into(),
            variant: String::new(),
            options: None,
            model: String::new(),
        };
        self.layout_from_system = false;
        // They would switch between layouts that `us` does not have.
        self.drop_system_taps();
    }

    /// Adds the taps `system`'s layout switch gives this config's bindings.
    fn add_system_taps(&mut self, system: &KeyboardLayout) -> SystemKeyboard {
        let several_layouts = system
            .layout
            .split(',')
            .filter(|layout| !layout.trim().is_empty())
            .count()
            > 1;
        let mut result = SystemKeyboard::default();
        let mut grp_left = false;
        for option in system.options.as_deref().unwrap_or_default().split(',') {
            let option = option.trim();
            let Some(chord) = switch_chord(option) else {
                grp_left |= option.starts_with("grp:");
                continue;
            };
            let entry = (option.to_owned(), tap_combo_label(&chord));
            if self.named_taps.contains(&chord) {
                result.chords_in_keybindings.push(entry);
            } else if several_layouts {
                self.tap_bindings
                    .insert(chord, Action::SwitchLayout(LayoutSwitch::Next));
                result.taps.push(entry);
            }
        }
        // A tap converted above counts as a switch-layout binding.
        if several_layouts && !grp_left && !self.binds_switch_layout() {
            if self.named_taps.contains(&FALLBACK_SWITCH) {
                result.unswitched = true;
            } else {
                self.tap_bindings
                    .insert(FALLBACK_SWITCH, Action::SwitchLayout(LayoutSwitch::Next));
                result.added_switch = Some(tap_combo_label(&FALLBACK_SWITCH));
            }
        }
        result
    }

    /// Drops the taps the system's layout switch options became, leaving those
    /// `[keybindings]` names.
    fn drop_system_taps(&mut self) {
        self.tap_bindings
            .retain(|chord, _| self.named_taps.contains(chord));
    }

    /// Whether a key, tap, mouse, gesture, touch or hot corner binding runs
    /// `switch-layout`. The one place that walks every binding table.
    fn binds_switch_layout(&self) -> bool {
        fn all<K: Eq + Hash, V>(bindings: &ContextBindings<K, V>) -> impl Iterator<Item = &V> {
            [&bindings.on_window, &bindings.on_canvas, &bindings.anywhere]
                .into_iter()
                .flat_map(HashMap::values)
        }
        let switches = |action: &Action| matches!(action, Action::SwitchLayout(_));
        self.bindings.values().chain(self.tap_bindings.values()).any(switches)
            || all(&self.mouse).any(|action| matches!(action, MouseAction::Action(a) if switches(a)))
            || all(&self.gestures)
                .chain(all(&self.touch_gestures))
                .any(|entry| {
                    matches!(entry, GestureConfigEntry::Threshold(ThresholdAction::Fixed(a)) if switches(a))
                })
            || self
                .output_configs
                .iter()
                .flat_map(|output| output.hot_corners.bindings.values())
                .any(switches)
    }
}

/// The modifier pair a layout switch option puts the switch on. Exact names
/// only: these are the options that take a key of a pair that bindings hold.
pub(super) fn switch_chord(option: &str) -> Option<Modifiers> {
    let (ctrl, alt, shift, logo) = match option {
        "grp:alt_shift_toggle"
        | "grp:lalt_lshift_toggle"
        | "grp:ralt_rshift_toggle"
        | "grp:alt_shift_toggle_bidir" => (false, true, true, false),
        "grp:ctrl_shift_toggle"
        | "grp:lctrl_lshift_toggle"
        | "grp:rctrl_rshift_toggle"
        | "grp:ctrl_shift_toggle_bidir" => (true, false, true, false),
        "grp:ctrl_alt_toggle"
        | "grp:lctrl_lalt_toggle"
        | "grp:rctrl_ralt_toggle"
        | "grp:ctrl_alt_toggle_bidir" => (true, true, false, false),
        "grp:lctrl_lwin_toggle" => (true, false, false, true),
        _ => return None,
    };
    Some(Modifiers {
        ctrl,
        alt,
        shift,
        logo,
        ..Modifiers::EMPTY
    })
}

#[derive(Deserialize)]
struct Property {
    #[serde(rename = "type")]
    kind: String,
    data: String,
}

/// The systemd-localed properties `parse_locale1_json` reads, in the order of
/// its input lines.
pub const LOCALE1_PROPERTIES: [&str; 4] = ["X11Layout", "X11Model", "X11Variant", "X11Options"];

/// The keyboard layout in `busctl --json=short get-property` output for
/// [`LOCALE1_PROPERTIES`]: four lines of `{"type":"s","data":...}`. `None` for
/// anything else, and for a NUL in a value, which no xkb name holds.
pub fn parse_locale1_json(stdout: &str) -> Option<KeyboardLayout> {
    let values = stdout
        .lines()
        .map(|line| {
            let property: Property = serde_json::from_str(line).ok()?;
            (property.kind == "s" && !property.data.contains('\0')).then_some(property.data)
        })
        .collect::<Option<Vec<String>>>()?;
    let [layout, model, variant, options] = <[String; 4]>::try_from(values).ok()?;
    Some(KeyboardLayout {
        layout,
        variant,
        options: (!options.is_empty()).then_some(options),
        model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(layout: &str, model: &str, variant: &str, options: &str) -> String {
        [layout, model, variant, options]
            .map(|value| format!("{{\"type\":\"s\",\"data\":\"{value}\"}}\n"))
            .concat()
    }

    fn system(layout: &str, options: &str) -> KeyboardLayout {
        KeyboardLayout {
            layout: layout.into(),
            variant: String::new(),
            options: (!options.is_empty()).then(|| options.into()),
            model: String::new(),
        }
    }

    fn config(toml: &str) -> Config {
        let (config, warnings) = Config::from_toml_collect(toml).unwrap();
        assert!(warnings.is_empty(), "test config warns: {warnings:#?}");
        config
    }

    fn adopted(toml: &str, system: &KeyboardLayout) -> Config {
        let mut config = config(toml);
        config.use_system_keyboard(system);
        config
    }

    fn chord(ctrl: bool, alt: bool, shift: bool) -> Modifiers {
        Modifiers {
            ctrl,
            alt,
            shift,
            ..Modifiers::EMPTY
        }
    }

    const NEXT: Action = Action::SwitchLayout(LayoutSwitch::Next);

    #[test]
    fn a_full_answer_parses_in_the_order_asked() {
        assert_eq!(
            parse_locale1_json(&answer(
                "us,ru",
                "pc105",
                ",phonetic",
                "grp:alt_shift_toggle"
            )),
            Some(KeyboardLayout {
                layout: "us,ru".into(),
                variant: ",phonetic".into(),
                options: Some("grp:alt_shift_toggle".into()),
                model: "pc105".into(),
            })
        );
    }

    #[test]
    fn an_empty_layout_parses_and_installs_nothing() {
        let parsed = parse_locale1_json(&answer("", "", "", "")).unwrap();
        assert_eq!(parsed.layout, "");

        let mut config = config("");
        assert_eq!(config.use_system_keyboard(&parsed), None);
        assert_eq!(config.keyboard_layout.layout, "us");
    }

    #[test]
    fn values_with_commas_are_kept_whole() {
        let parsed = parse_locale1_json(&answer(
            "us,de,ru",
            "",
            ",nodeadkeys,",
            "caps:escape,compose:ralt",
        ))
        .unwrap();
        assert_eq!(parsed.layout, "us,de,ru");
        assert_eq!(parsed.variant, ",nodeadkeys,");
        assert_eq!(parsed.options.as_deref(), Some("caps:escape,compose:ralt"));
    }

    #[test]
    fn anything_but_four_string_lines_is_no_answer() {
        let good = answer("us", "", "", "");
        let three: String = good.lines().take(3).map(|l| format!("{l}\n")).collect();
        let broken = good.replacen("{\"type\"", "{\"type", 1);
        let not_a_string = good.replacen("\"type\":\"s\"", "\"type\":\"as\"", 1);
        let five = format!("{good}{}", good.lines().next().unwrap());
        for stdout in [three, broken, not_a_string, five, String::new()] {
            assert_eq!(parse_locale1_json(&stdout), None, "{stdout:?}");
        }
    }

    #[test]
    fn an_escaped_nul_in_a_value_is_no_answer() {
        assert_eq!(
            parse_locale1_json(&answer("us", "", "", "caps:escape\\u0000")),
            None
        );
    }

    #[test]
    fn with_no_keyboard_key_the_system_layout_is_used_whole() {
        let system = KeyboardLayout {
            layout: "de,fr".into(),
            variant: "nodeadkeys,".into(),
            options: Some("caps:escape".into()),
            model: "pc105".into(),
        };
        assert_eq!(adopted("", &system).keyboard_layout, system);
    }

    #[test]
    fn any_one_keyboard_key_keeps_the_config_alone() {
        let system = KeyboardLayout {
            layout: "de".into(),
            variant: "nodeadkeys".into(),
            options: Some("compose:ralt".into()),
            model: "pc105".into(),
        };
        for line in [
            "layout = \"fr\"",
            "variant = \"dvorak\"",
            "options = \"caps:escape\"",
            "model = \"pc104\"",
        ] {
            let toml = format!("[input.keyboard]\n{line}\n");
            let mut config = config(&toml);
            let before = config.keyboard_layout.clone();
            assert_eq!(config.use_system_keyboard(&system), None, "{line}");
            assert_eq!(config.keyboard_layout, before, "{line}");
        }
        assert_eq!(
            config("[input.keyboard]\noptions = \"caps:escape\"\n")
                .keyboard_layout
                .layout,
            "us"
        );
    }

    #[test]
    fn a_keyboard_key_set_empty_counts_as_set() {
        let config = adopted("[input.keyboard]\noptions = \"\"\n", &system("de", ""));
        assert!(!config.keyboard_layout_unset);
        assert_eq!(config.keyboard_layout.layout, "us");
    }

    #[test]
    fn the_other_keys_of_the_section_do_not_count() {
        let config = adopted(
            "[input.keyboard]\nrepeat_rate = 30\nremember_layout_per_window = true\n",
            &system("de", ""),
        );
        assert_eq!(config.keyboard_layout.layout, "de");
    }

    #[test]
    fn with_no_keyboard_key_and_no_system_layout_the_layout_is_us() {
        let config = config("");
        assert!(config.keyboard_layout_unset);
        assert_eq!(
            config.keyboard_layout,
            KeyboardLayout {
                layout: "us".into(),
                variant: String::new(),
                options: None,
                model: String::new(),
            }
        );
    }

    #[test]
    fn system_options_with_no_layout_give_us_with_no_options() {
        let config = adopted("", &system("", "caps:escape"));
        assert_eq!(config.keyboard_layout.layout, "us");
        assert_eq!(config.keyboard_layout.options, None);
    }

    #[test]
    fn an_alt_shift_switch_becomes_a_tap_and_the_rest_reaches_xkb() {
        let mut config = config("");
        let result =
            config.use_system_keyboard(&system("us,ru", "grp:alt_shift_toggle,caps:escape"));

        assert_eq!(
            config.keyboard_layout.options.as_deref(),
            Some("caps:escape")
        );
        assert_eq!(config.tap_lookup(&chord(false, true, true)), Some(&NEXT));
        assert_eq!(
            result,
            Some(SystemKeyboard {
                taps: vec![("grp:alt_shift_toggle".into(), "alt+shift".into())],
                ..SystemKeyboard::default()
            })
        );
    }

    #[test]
    fn ctrl_shift_and_ctrl_alt_switches_become_taps() {
        for (option, pair) in [
            ("grp:lctrl_lshift_toggle", chord(true, false, true)),
            ("grp:rctrl_ralt_toggle", chord(true, true, false)),
        ] {
            let config = adopted("", &system("us,ru", option));
            assert_eq!(config.tap_lookup(&pair), Some(&NEXT), "{option}");
            assert_eq!(
                config.keyboard_layout.options.as_deref(),
                Some(""),
                "{option}"
            );
        }
    }

    #[test]
    fn a_ctrl_super_switch_becomes_a_tap_and_the_one_that_picks_a_layout_passes_through() {
        let ctrl_super = Modifiers {
            ctrl: true,
            logo: true,
            ..Modifiers::EMPTY
        };
        let mut config = config("");
        let result = config.use_system_keyboard(&system("us,ru", "grp:lctrl_lwin_toggle"));
        assert_eq!(config.tap_lookup(&ctrl_super), Some(&NEXT));
        assert_eq!(config.keyboard_layout.options.as_deref(), Some(""));
        assert_eq!(
            result.unwrap().taps,
            [("grp:lctrl_lwin_toggle".into(), "ctrl+super".into())]
        );

        let config = adopted("", &system("us,ru", "grp:lctrl_lwin_rctrl_menu"));
        assert_eq!(config.iter_tap_bindings().count(), 0);
        assert_eq!(
            config.keyboard_layout.options.as_deref(),
            Some("grp:lctrl_lwin_rctrl_menu")
        );
    }

    #[test]
    fn options_that_take_no_key_of_a_held_pair_pass_through() {
        let options =
            "caps:ctrl_shifted_capslock,grp:win_space_toggle,grp:shifts_toggle,grp:caps_toggle";
        let config = adopted("", &system("us,ru", options));
        assert_eq!(config.keyboard_layout.options.as_deref(), Some(options));
        assert_eq!(config.iter_tap_bindings().count(), 0);
    }

    #[test]
    fn with_one_layout_a_pair_switch_is_dropped_and_no_tap_added() {
        let config = adopted("", &system("us", "grp:alt_shift_toggle,caps:escape"));
        assert_eq!(
            config.keyboard_layout.options.as_deref(),
            Some("caps:escape")
        );
        assert_eq!(config.iter_tap_bindings().count(), 0);
    }

    #[test]
    fn several_layouts_with_nothing_to_switch_them_get_a_tap_of_alt_shift() {
        let mut config = config("");
        let result = config.use_system_keyboard(&system("us,ru", "caps:escape"));

        assert_eq!(config.tap_lookup(&chord(false, true, true)), Some(&NEXT));
        assert_eq!(config.iter_tap_bindings().count(), 1);
        assert_eq!(
            result,
            Some(SystemKeyboard {
                added_switch: Some("alt+shift".into()),
                ..SystemKeyboard::default()
            })
        );
    }

    #[test]
    fn a_grp_option_left_for_xkb_or_a_switch_layout_binding_adds_no_tap() {
        let with_grp_option = adopted("", &system("us,ru", "grp:win_space_toggle"));
        assert_eq!(with_grp_option.iter_tap_bindings().count(), 0);

        for toml in [
            "[keybindings]\n\"mod+space\" = \"switch-layout next\"\n",
            "[keybindings]\n\"ctrl+shift\" = \"switch-layout next\"\n",
            "[mouse.anywhere]\n\"mod+wheel-up\" = \"switch-layout prev\"\n",
            "[gestures.anywhere]\n\"4-finger-hold\" = \"switch-layout 1\"\n",
            "[touch.anywhere]\n\"4-finger-doubletap\" = \"switch-layout next\"\n",
        ] {
            let mut config = config(toml);
            let result = config.use_system_keyboard(&system("us,ru", ""));
            assert_eq!(config.tap_lookup(&chord(false, true, true)), None, "{toml}");
            assert_eq!(result, Some(SystemKeyboard::default()), "{toml}");
        }
    }

    #[test]
    fn a_hot_corner_that_switches_layouts_counts_as_a_switch() {
        const CORNER: &str = "[[outputs]]\nname = \"eDP-1\"\n[outputs.hot_corners]\ntop_left = \"switch-layout next\"\n";
        let with_corner = adopted(CORNER, &system("us,ru", ""));
        assert_eq!(with_corner.iter_tap_bindings().count(), 0);

        let mut alt_shift_named = config(&format!(
            "[keybindings]\n\"alt+shift\" = \"none\"\n{CORNER}"
        ));
        assert_eq!(
            alt_shift_named.use_system_keyboard(&system("us,ru", "")),
            Some(SystemKeyboard::default())
        );
    }

    #[test]
    fn one_layout_or_a_layout_in_the_config_gets_no_tap() {
        let one_layout = adopted("", &system("us", ""));
        assert_eq!(one_layout.iter_tap_bindings().count(), 0);

        let mut own_layout = config("[input.keyboard]\nlayout = \"us,ru\"\n");
        assert_eq!(own_layout.use_system_keyboard(&system("de,fr", "")), None);
        assert_eq!(own_layout.iter_tap_bindings().count(), 0);
    }

    #[test]
    fn with_alt_shift_named_nothing_switches_and_the_result_says_so() {
        for binding in ["\"alt+shift\" = \"none\"", "\"alt+shift\" = \"zoom-in\""] {
            let mut config = config(&format!("[keybindings]\n{binding}\n"));
            let result = config.use_system_keyboard(&system("us,ru", ""));
            assert_ne!(
                config.tap_lookup(&chord(false, true, true)),
                Some(&NEXT),
                "{binding}"
            );
            assert_eq!(
                result,
                Some(SystemKeyboard {
                    unswitched: true,
                    ..SystemKeyboard::default()
                }),
                "{binding}"
            );
        }
    }

    #[test]
    fn a_chord_unbound_with_none_gets_no_tap_and_no_option() {
        let mut config = config("[keybindings]\n\"alt+shift\" = \"none\"\n");
        let result = config.use_system_keyboard(&system("us,ru", "grp:alt_shift_toggle"));

        assert_eq!(config.tap_lookup(&chord(false, true, true)), None);
        assert_eq!(config.keyboard_layout.options.as_deref(), Some(""));
        assert_eq!(
            result.unwrap().chords_in_keybindings,
            [("grp:alt_shift_toggle".into(), "alt+shift".into())]
        );
    }

    #[test]
    fn a_chord_the_user_binds_through_mod_keeps_the_users_action() {
        let config = adopted(
            "mod_key = \"alt\"\n[keybindings]\n\"mod+shift\" = \"zoom-in\"\n",
            &system("us,ru", "grp:alt_shift_toggle"),
        );
        assert_eq!(
            config.tap_lookup(&chord(false, true, true)),
            Some(&Action::ZoomIn)
        );
        assert_eq!(config.keyboard_layout.options.as_deref(), Some(""));
    }

    #[test]
    fn two_switches_in_one_list_are_both_handled() {
        let mut config = config("");
        let result = config.use_system_keyboard(&system(
            "us,ru",
            "grp:alt_shift_toggle,compose:ralt,grp:ctrl_shift_toggle",
        ));

        assert_eq!(
            config.keyboard_layout.options.as_deref(),
            Some("compose:ralt")
        );
        assert_eq!(config.tap_lookup(&chord(false, true, true)), Some(&NEXT));
        assert_eq!(config.tap_lookup(&chord(true, false, true)), Some(&NEXT));
        assert_eq!(result.unwrap().taps.len(), 2);
    }

    #[test]
    fn options_from_the_config_are_not_rewritten() {
        let mut config =
            config("[input.keyboard]\nlayout = \"us,ru\"\noptions = \"grp:alt_shift_toggle\"\n");
        assert_eq!(
            config.use_system_keyboard(&system("us,ru", "grp:ctrl_shift_toggle")),
            None
        );
        assert_eq!(
            config.keyboard_layout.options.as_deref(),
            Some("grp:alt_shift_toggle")
        );
        assert_eq!(config.iter_tap_bindings().count(), 0);
    }

    #[test]
    fn the_last_option_removed_leaves_an_explicit_empty_string() {
        let config = adopted("", &system("us,ru", "grp:alt_shift_toggle"));
        assert_eq!(config.keyboard_layout.options, Some(String::new()));
    }

    #[test]
    fn a_failed_layout_keeps_the_old_layout_and_its_taps() {
        let system = system("us,ru", "grp:alt_shift_toggle");
        let old = adopted("", &system);
        let mut new = config("[input.keyboard]\nlayout = \"nosuch\"\n");

        new.keep_keyboard_of(&old, Some(&system));

        assert_eq!(new.keyboard_layout, old.keyboard_layout);
        assert_eq!(new.tap_lookup(&chord(false, true, true)), Some(&NEXT));
    }

    #[test]
    fn a_failed_layout_takes_the_systems_taps_for_its_own_bindings_not_the_old_ones() {
        const REJECTED: &str = "[input.keyboard]\nlayout = \"nosuch\"\n";
        let system = system("us,ru", "grp:alt_shift_toggle");
        let mut configs = vec![adopted("", &system)];
        for toml in [
            REJECTED.to_owned(),
            format!("{REJECTED}[keybindings]\n\"alt+shift\" = \"none\"\n"),
            REJECTED.to_owned(),
        ] {
            let mut new = config(&toml);
            new.keep_keyboard_of(configs.last().unwrap(), Some(&system));
            configs.push(new);
        }

        let alt_shift = chord(false, true, true);
        let taps: Vec<_> = configs.iter().map(|c| c.tap_lookup(&alt_shift)).collect();
        assert_eq!(taps, [Some(&NEXT), Some(&NEXT), None, Some(&NEXT)]);
    }

    #[test]
    fn a_failed_layout_over_a_layout_not_from_the_system_takes_no_system_tap() {
        let system = system("us,ru", "grp:alt_shift_toggle");
        let own = config("[input.keyboard]\nlayout = \"de\"\n");
        let mut fallback = adopted("", &system);
        fallback.use_default_keyboard();

        for old in [&own, &fallback] {
            let mut new = config("[input.keyboard]\nlayout = \"nosuch\"\n");
            new.keep_keyboard_of(old, Some(&system));
            assert_eq!(new.keyboard_layout, old.keyboard_layout);
            assert_eq!(new.iter_tap_bindings().count(), 0);
        }
    }
}
