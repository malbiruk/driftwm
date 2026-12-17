//! The IPC `bindings` verb: the effective key, tap, mouse, gesture and touch
//! bindings, in config syntax, after defaults and the user's config are merged.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Debug;
use std::hash::Hash;

use driftwm::config::{ACTION_NAMES, Config, ContextBindings, MOUSE_BUTTONS};

use super::{Fixture, config};
use crate::ipc::dispatch;
use crate::ipc::protocol::{BindingInfo, BindingsInfo, Request, Response};

fn bindings(f: &mut Fixture) -> BindingsInfo {
    match dispatch(Request::Bindings, f.state()) {
        Ok(Response::Bindings(info)) => info,
        other => panic!("expected a Bindings reply, got {other:?}"),
    }
}

fn action_of<'a>(list: &'a [BindingInfo], trigger: &str) -> Option<&'a str> {
    list.iter()
        .find(|b| b.trigger == trigger)
        .map(|b| b.action.as_str())
}

#[test]
fn lists_the_defaults_in_config_syntax() {
    let mut f = Fixture::new();
    let info = bindings(&mut f);

    assert_eq!(info.mod_key, "super");
    assert_eq!(action_of(&info.keys, "super+Return"), Some("exec-terminal"));
    assert_eq!(action_of(&info.keys, "super+Up"), Some("focus-nearest up"));
    assert_eq!(
        action_of(&info.keys, "alt+Tab"),
        Some("cycle-windows forward")
    );
}

#[test]
fn user_bindings_override_defaults_and_none_unbinds() {
    let mut f = Fixture::with_config(config(
        r#"
[keybindings]
"mod+return" = "exec foot"
"mod+q" = "none"
"mod+w" = "spawn notify-send hi"
"#,
    ));
    let info = bindings(&mut f);

    assert_eq!(action_of(&info.keys, "super+Return"), Some("exec foot"));
    assert_eq!(action_of(&info.keys, "super+q"), None);
    assert_eq!(
        action_of(&info.keys, "super+w"),
        Some("spawn notify-send hi")
    );
}

#[test]
fn disabled_default_categories_are_absent() {
    let mut f = Fixture::with_config(config(
        "[bindings]\ndisable_defaults = [\"keys\", \"mouse\", \"gestures\", \"touch\"]\n",
    ));
    let info = bindings(&mut f);

    assert!(info.keys.is_empty());
    assert!(info.mouse.is_empty());
    assert!(info.gestures.is_empty());
    assert!(info.touch.is_empty());
}

#[test]
fn tap_chords_are_listed_apart_from_keys() {
    let mut f = Fixture::with_config(config(
        "[keybindings]\n\"alt+shift\" = \"switch-layout next\"\n",
    ));
    let info = bindings(&mut f);

    assert_eq!(
        action_of(&info.taps, "alt+shift"),
        Some("switch-layout next")
    );
    assert!(info.keys.iter().all(|b| b.trigger != "alt+shift"));
}

#[test]
fn mouse_bindings_carry_their_context() {
    let mut f = Fixture::new();
    let info = bindings(&mut f);

    assert!(!info.mouse.is_empty());
    assert!(
        info.mouse
            .iter()
            .any(|b| b.trigger == "alt+left" && b.action == "move-window"),
        "no alt+left move-window default in {:?}",
        info.mouse
    );
}

#[test]
fn default_gestures_and_touch_carry_their_context() {
    let mut f = Fixture::new();
    let info = bindings(&mut f);
    let listed = |list: &[BindingInfo], trigger: &str, context: Option<&str>, action: &str| {
        list.iter()
            .any(|b| b.trigger == trigger && b.context.as_deref() == context && b.action == action)
    };

    for (trigger, context, action) in [
        (
            "alt+3-finger-swipe",
            Some("on-window"),
            "resize-window-snapped",
        ),
        ("3-finger-swipe", None, "pan-viewport"),
        ("super+3-finger-swipe", None, "focus-nearest"),
    ] {
        assert!(
            listed(&info.gestures, trigger, context, action),
            "no {trigger} {context:?} = {action} in {:?}",
            info.gestures
        );
    }
    for (trigger, context, action) in [
        ("3-finger-tap", None, "center-window"),
        ("1-finger-swipe", Some("on-canvas"), "pan-viewport"),
        (
            "3-finger-doubletap-hold-swipe",
            Some("on-window"),
            "move-snapped-windows",
        ),
    ] {
        assert!(
            listed(&info.touch, trigger, context, action),
            "no {trigger} {context:?} = {action} in {:?}",
            info.touch
        );
    }
}

#[test]
fn every_list_is_sorted_by_trigger() {
    let mut f = Fixture::new();
    let info = bindings(&mut f);

    for list in [
        &info.keys,
        &info.taps,
        &info.mouse,
        &info.gestures,
        &info.touch,
    ] {
        let triggers: Vec<_> = list.iter().map(|b| (&b.trigger, &b.context)).collect();
        assert!(triggers.is_sorted());
    }
}

/// Fails on any warning: the loader drops a line it warns about, so a binding
/// meant to be covered would never reach the listing.
fn clean_config(source: &str) -> Config {
    let (config, warnings) = Config::from_toml_collect(source).unwrap();
    assert!(warnings.is_empty(), "source config warns: {warnings:#?}");
    config
}

/// The config file a listing reads as, with every default turned off so the
/// listed bindings are all it binds.
fn listing_as_config(info: &BindingsInfo) -> String {
    fn by_context(list: &[BindingInfo]) -> toml::Value {
        let mut contexts: BTreeMap<&str, toml::Table> = BTreeMap::new();
        for b in list {
            contexts
                .entry(b.context.as_deref().unwrap_or("anywhere"))
                .or_default()
                .insert(b.trigger.clone(), b.action.as_str().into());
        }
        contexts.into()
    }

    let mut root = toml::toml! {
        [bindings]
        disable_defaults = ["keys", "mouse", "gestures", "touch"]
    };
    root.insert("mod_key".into(), info.mod_key.as_str().into());
    let keys: toml::Table = info
        .keys
        .iter()
        .chain(&info.taps)
        .map(|b| (b.trigger.clone(), b.action.as_str().into()))
        .collect();
    root.insert("keybindings".into(), keys.into());
    root.insert("mouse".into(), by_context(&info.mouse));
    root.insert("gestures".into(), by_context(&info.gestures));
    root.insert("touch".into(), by_context(&info.touch));
    toml::to_string(&root).unwrap()
}

/// One line per binding `rebuilt` lost or gained against `original`, so a
/// failure names the binding instead of dumping both maps.
fn changed<K: Eq + Hash + Debug, V: PartialEq + Debug>(
    original: impl IntoIterator<Item = (K, V)>,
    rebuilt: impl IntoIterator<Item = (K, V)>,
) -> Vec<String> {
    let original: HashMap<K, V> = original.into_iter().collect();
    let rebuilt: HashMap<K, V> = rebuilt.into_iter().collect();
    let lost = original
        .iter()
        .filter(|&(k, v)| rebuilt.get(k) != Some(v))
        .map(|(k, v)| format!("lost {k:?} = {v:?}"));
    let gained = rebuilt
        .iter()
        .filter(|&(k, v)| original.get(k) != Some(v))
        .map(|(k, v)| format!("gained {k:?} = {v:?}"));
    lost.chain(gained).collect()
}

fn changed_by_context<K: Eq + Hash + Debug, V: PartialEq + Debug>(
    original: &ContextBindings<K, V>,
    rebuilt: &ContextBindings<K, V>,
) -> Vec<String> {
    [
        ("anywhere", &original.anywhere, &rebuilt.anywhere),
        ("on-window", &original.on_window, &rebuilt.on_window),
        ("on-canvas", &original.on_canvas, &rebuilt.on_canvas),
    ]
    .into_iter()
    .flat_map(|(context, original, rebuilt)| {
        changed(original, rebuilt)
            .into_iter()
            .map(move |line| format!("{context}: {line}"))
    })
    .collect()
}

/// Lists `source`'s bindings, loads that listing back as a config file, and
/// checks it rebuilds exactly the same bindings. Returns the listing.
fn assert_listing_loads_back(source: &str) -> BindingsInfo {
    let mut f = Fixture::with_config(clean_config(source));
    let listed = bindings(&mut f);
    let rendered = listing_as_config(&listed);
    let (rebuilt, warnings) = Config::from_toml_collect(&rendered)
        .unwrap_or_else(|e| panic!("the listing is not valid TOML: {e}\n{rendered}"));
    assert!(
        warnings.is_empty(),
        "the loader rejects listed bindings: {warnings:#?}\n{rendered}"
    );

    let original = &f.state().config;
    let differences = [
        changed(original.iter_key_bindings(), rebuilt.iter_key_bindings()),
        changed(original.iter_tap_bindings(), rebuilt.iter_tap_bindings()),
        changed_by_context(&original.mouse, &rebuilt.mouse),
        changed_by_context(&original.gestures, &rebuilt.gestures),
        changed_by_context(&original.touch_gestures, &rebuilt.touch_gestures),
    ]
    .concat();
    assert!(
        differences.is_empty(),
        "the listing loads back as other bindings: {differences:#?}\n{rendered}"
    );
    // The one listed field the bindings above leave unchecked.
    assert_eq!(rebuilt.mod_key, original.mod_key, "{rendered}");
    listed
}

#[test]
fn listed_defaults_load_back_as_the_same_bindings() {
    assert_listing_loads_back("");
}

#[test]
fn listed_user_bindings_load_back_as_the_same_bindings() {
    assert_listing_loads_back(
        r#"
mod_key = "alt"

[keybindings]
"mod+return" = "exec foot"
"mod+q" = "none"
"mod+e" = 'exec notify-send "drift wm" "hello there"'
"mod+shift" = "switch-layout next"

[mouse.on-window]
"mod+right" = "move-window"
"ctrl+right" = "center-nearest up"

[mouse.on-canvas]
"wheel-scroll" = "none"
"ctrl+wheel-up" = "zoom-in"
"ctrl+wheel-down" = "zoom-out"

[mouse.anywhere]
"ctrl+shift+left" = "center-nearest"

[gestures.on-window]
"mod+3-finger-swipe" = "none"

[gestures.anywhere]
"4-finger-hold" = "zoom-to-fit"
"5-finger-swipe-up" = "focus-nearest up"
"5-finger-swipe-down" = "home-toggle"
"5-finger-swipe-left" = "center-nearest"
"5-finger-swipe-right" = "zoom-reset"

[touch.on-window]
"4-finger-swipe-up" = "zoom-in"
"4-finger-swipe-down" = "zoom-out"
"4-finger-swipe-left" = "nudge-window left"
"4-finger-swipe-right" = "nudge-window right"

[touch.on-canvas]
"1-finger-swipe" = "none"

[touch.anywhere]
"3-finger-tap" = "focus-center"
"#,
    );
}

#[test]
fn adaptive_pan_bindings_are_listed_as_written_and_load_back() {
    let listed = assert_listing_loads_back(
        r#"
[mouse.anywhere]
"mod+right" = "adaptive-pan center 400"

[gestures.anywhere]
"mod+4-finger-swipe" = "adaptive-pan focus 300"

[touch.anywhere]
"4-finger-swipe" = "adaptive-pan center 800"
"#,
    );

    assert_eq!(
        action_of(&listed.mouse, "super+right"),
        Some("adaptive-pan center 400")
    );
    assert_eq!(
        action_of(&listed.gestures, "super+4-finger-swipe"),
        Some("adaptive-pan focus 300")
    );
    assert_eq!(
        action_of(&listed.touch, "4-finger-swipe"),
        Some("adaptive-pan center 800")
    );
}

#[test]
fn every_mouse_button_is_listed_by_name_and_loads_back() {
    let trigger = |name: &str| format!("ctrl+{name}");
    let lines: String = MOUSE_BUTTONS
        .iter()
        .map(|&(name, _)| format!("\"{}\" = \"move-window\"\n", trigger(name)))
        .collect();

    let listed = assert_listing_loads_back(&format!("[mouse.anywhere]\n{lines}"));
    for &(name, _) in MOUSE_BUTTONS {
        assert_eq!(
            action_of(&listed.mouse, &trigger(name)),
            Some("move-window"),
            "{name} is not listed by its name in {:?}",
            listed.mouse
        );
    }
}

/// The listing looks a button's name up by its code, the parser its code by
/// name, so either kind of duplicate would make one of them pick the wrong row.
#[test]
fn mouse_button_names_and_codes_are_unique() {
    let names: HashSet<_> = MOUSE_BUTTONS.iter().map(|&(name, _)| name).collect();
    let codes: HashSet<_> = MOUSE_BUTTONS.iter().map(|&(_, code)| code).collect();

    assert_eq!(names.len(), MOUSE_BUTTONS.len(), "{MOUSE_BUTTONS:?}");
    assert_eq!(codes.len(), MOUSE_BUTTONS.len(), "{MOUSE_BUTTONS:?}");
}

#[test]
fn every_action_spelling_is_listed_as_written_and_loads_back() {
    // Argument forms the one-sample-per-action table leaves out.
    let more = [
        "nudge-window up-left",
        "nudge-window up-right",
        "nudge-window down-left",
        "nudge-window down-right",
        "cycle-windows backward",
        "switch-layout prev",
        "switch-layout 2",
        "set-trackpad on",
        "set-trackpad off",
        "toggle-decoration server",
        "toggle-decoration none",
    ];
    let actions: Vec<&str> = ACTION_NAMES
        .iter()
        .map(|&(_, sample)| sample)
        .chain(more)
        .collect();
    let combos: Vec<String> = ["ctrl", "ctrl+shift", "ctrl+alt"]
        .iter()
        .flat_map(|mods| ('a'..='z').map(move |key| format!("{mods}+{key}")))
        .collect();
    // The zip below would quietly skip whatever actions run past the combos.
    assert!(
        combos.len() >= actions.len(),
        "{} combos for {} actions",
        combos.len(),
        actions.len()
    );

    let mut keys: toml::Table = combos
        .into_iter()
        .zip(actions)
        .map(|(combo, action)| (combo, action.into()))
        .collect();
    // No default binds mod3, so it is covered here.
    keys.insert("super+ctrl+alt+shift+mod3+Escape".into(), "quit".into());
    let source = toml::Table::from_iter([("keybindings".to_owned(), keys.clone().into())]);

    let listed = assert_listing_loads_back(&toml::to_string(&source).unwrap());
    // Loading back proves a spelling parses, not that it is the canonical one
    // (`SUPER+a` would load too); these were written canonically.
    for (combo, action) in &keys {
        assert_eq!(
            action_of(&listed.keys, combo),
            action.as_str(),
            "{combo} is not listed as written"
        );
    }
}

#[test]
fn a_config_with_the_old_action_names_lists_the_new_ones() {
    let mut f = Fixture::with_config(config(
        r#"
[keybindings]
"mod+m" = "fit-window-snapped"
"mod+shift+m" = "fit-window"
"#,
    ));
    let info = bindings(&mut f);

    assert_eq!(
        action_of(&info.keys, "super+m"),
        Some("maximize-window-snapped")
    );
    assert_eq!(
        action_of(&info.keys, "super+shift+m"),
        Some("maximize-window")
    );
}
