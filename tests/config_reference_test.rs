//! Guards `config.reference.toml` against drifting from the compiled-in
//! defaults — it doubles as documentation, so a stale documented default would
//! mislead every user who reads it.
//!
//! Reconstructing the file per its grammar (see
//! `dev/docs/reference-config-format.md`) must yield TOML that parses to exactly
//! `Config::from_toml("")`.

use driftwm::config::{
    ACTION_NAMES, AdaptivePanAction, AdaptivePanType, Config, ContinuousAction, GestureTrigger,
    MouseAction,
};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};

mod docs_common;
use docs_common::{REFERENCE, documented_fields, entries, marker_blocks, reference_section};

/// Leaves only the bindings that a config sets itself.
const NO_DEFAULTS: &str = r#"disable_defaults = ["keys", "mouse", "gestures", "touch"]"#;

/// Rebuild a plain TOML config from the reference by uncommenting every
/// documented default and keeping the uncommented `[section]` headers.
fn reconstruct(reference: &str) -> String {
    let mut out = String::new();
    for line in reference.lines() {
        if let Some(rest) = line.strip_prefix("# ") {
            // `# #` introduces prose / an example body — never active config.
            if rest.starts_with('#') {
                continue;
            }
            out.push_str(rest);
            out.push('\n');
        } else if line.starts_with('[') {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Diff two configs' pretty-Debug output as a line multiset, so HashMap
/// (binding map) ordering doesn't produce spurious differences.
fn debug_diff(reference: &Config, code: &Config) -> String {
    fn line_counts(c: &Config) -> BTreeMap<String, i32> {
        let mut counts = BTreeMap::new();
        for line in format!("{c:#?}").lines() {
            *counts.entry(line.trim().to_string()).or_insert(0) += 1;
        }
        counts
    }
    let (ref_counts, code_counts) = (line_counts(reference), line_counts(code));
    let mut diff = String::new();
    for (line, n) in &ref_counts {
        for _ in 0..(n - code_counts.get(line).copied().unwrap_or(0)) {
            diff.push_str(&format!("  reference-only: {line}\n"));
        }
    }
    for (line, n) in &code_counts {
        for _ in 0..(n - ref_counts.get(line).copied().unwrap_or(0)) {
            diff.push_str(&format!("  code-only:      {line}\n"));
        }
    }
    diff
}

/// `deny_unknown_fields` catches a documented field the code dropped; a warning
/// catches a documented default that violates a clamp or is deprecated.
#[test]
fn reference_reconstruction_parses_without_warnings() {
    let reconstructed = reconstruct(REFERENCE);
    let (_, warnings) = Config::from_toml_collect(&reconstructed).unwrap_or_else(|e| {
        panic!("reconstructed config.reference.toml failed to parse: {e}\n\n{reconstructed}")
    });
    assert!(
        warnings.is_empty(),
        "config.reference.toml documents defaults that warn on parse \
         (out-of-range or deprecated):\n{warnings:#?}"
    );
}

/// A config is merged over the built-in bindings, so without `NO_DEFAULTS` one that
/// the reference lacks would be there anyway.
#[test]
fn reference_defaults_match_code_defaults() {
    let reconstructed = reconstruct(REFERENCE);
    let alone = reconstructed.replace("disable_defaults = []", NO_DEFAULTS);
    assert_ne!(
        alone, reconstructed,
        "config.reference.toml has no `disable_defaults = []`"
    );
    let from_reference =
        Config::from_toml(&alone).expect("reconstructed config.reference.toml must parse");
    let from_code = Config::from_toml("").expect("empty config must parse");
    assert!(
        from_reference == from_code,
        "config.reference.toml documents defaults that differ from the code defaults:\n{}",
        debug_diff(&from_reference, &from_code)
    );
}

/// True for a `"combo" = "action"` line, distinguishing real bindings from
/// prose that merely opens with a quoted word.
fn is_binding_line(body: &str) -> bool {
    let Some(rest) = body.strip_prefix('"') else {
        return false;
    };
    let Some(close) = rest.find('"') else {
        return false;
    };
    rest[close + 1..].trim_start().starts_with("= \"")
}

/// Every documented binding — active default or `# #` example — must parse
/// without warnings, so a renamed or removed action lingering in an example
/// surfaces here (a bad action is collected as a warning, not a hard error).
#[test]
fn reference_documented_bindings_parse() {
    let mut by_section: BTreeMap<&str, String> = BTreeMap::new();
    let mut section: Option<&str> = None;
    for line in REFERENCE.lines() {
        if line.starts_with('[') {
            section = Some(line);
            continue;
        }
        // Filters out prose that opens with a quoted word (`"wallpaper", "none"...`),
        // which lacks the `= "` of a real binding's quoted LHS.
        let body = line.trim_start_matches(['#', ' ']);
        if is_binding_line(body)
            && let Some(sec) = section
        {
            let buf = by_section.entry(sec).or_default();
            buf.push_str(body);
            buf.push('\n');
        }
    }

    for (sec, body) in &by_section {
        let toml = format!("{sec}\n{body}");
        let (_, warnings) = Config::from_toml_collect(&toml).unwrap_or_else(|e| {
            panic!("documented bindings under {sec} failed to parse: {e}\n\n{toml}")
        });
        assert!(
            warnings.is_empty(),
            "documented bindings under {sec} produced warnings:\n{warnings:#?}\n\n{toml}"
        );
    }
}

/// The field names serde lists after "expected one of" in a `deny_unknown_fields`
/// rejection — the backtick-quoted tokens.
fn expected_fields(err: &str) -> Vec<String> {
    let (_, tail) = err
        .split_once("expected one of")
        .unwrap_or_else(|| panic!("not a deny_unknown_fields error:\n{err}"));
    tail.split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

/// Assert the fields documented under `Supported fields:` and the fields serde
/// accepts are the same set, both ways — the only check keeping the two in
/// lockstep. A field added in code but missing an entry fails the forward
/// direction; an entry for a field that no longer exists fails the reverse.
/// `moved` are keys the code reads only to say where they went, so an entry for one
/// fails too.
fn assert_fields_match(bogus_toml: &str, heading: &str, moved: &[&str]) {
    let err = Config::from_toml_collect(bogus_toml)
        .expect_err("an unknown field must be rejected by deny_unknown_fields")
        .to_string();
    let mut code: BTreeSet<String> = expected_fields(&err).into_iter().collect();
    assert!(!code.is_empty(), "no field names parsed from:\n{err}");
    for key in moved {
        assert!(code.remove(*key), "the code doesn't read `{key}`");
    }
    let documented = documented_fields(reference_section(heading));

    let missing: Vec<&str> = code.difference(&documented).map(String::as_str).collect();
    assert!(
        missing.is_empty(),
        "fields exist in code but have no entry under `Supported fields:` in the \
         {heading:?} section of config.reference.toml: {missing:?}"
    );
    let extra: Vec<&str> = documented.difference(&code).map(String::as_str).collect();
    assert!(
        extra.is_empty(),
        "entries are documented under `Supported fields:` in the {heading:?} section \
         of config.reference.toml but do not exist in code: {extra:?}"
    );
}

#[test]
fn window_rule_fields_are_all_documented() {
    assert_fields_match(
        "[[window_rules]]\napp_id = \"x\"\nbogus_field_zz = 1\n",
        "# ## Window rules",
        &["layer_order"],
    );
}

#[test]
fn layer_rule_fields_are_all_documented() {
    assert_fields_match(
        "[[layer_rules]]\nnamespace = \"x\"\nbogus_field_zz = 1\n",
        "# ## Layer rules",
        &[],
    );
}

#[test]
fn output_fields_are_all_documented() {
    assert_fields_match(
        "[[outputs]]\nname = \"eDP-1\"\nbogus_field_zz = 1\n",
        "# ## Outputs",
        &[],
    );
}

#[test]
fn hot_corner_fields_are_all_documented() {
    assert_fields_match(
        "[[outputs]]\nname = \"eDP-1\"\n[outputs.hot_corners]\nbogus_field_zz = 1\n",
        "# ## Hot corners",
        &[],
    );
}

/// The reference text from a `[table]` header up to the next one.
fn reference_table(table: &str) -> &'static str {
    let (_, after) = REFERENCE
        .split_once(&format!("\n[{table}]\n"))
        .unwrap_or_else(|| panic!("config.reference.toml is missing [{table}]"));
    after.split("\n[").next().unwrap()
}

/// The action names documented in the lists of `[keybindings]` titled `Actions:`,
/// `Window actions:` and so on. The first word of an entry is the action name; rows
/// of one list that share a name collapse via the set.
fn documented_actions() -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for block in marker_blocks(reference_table("keybindings"), |line| {
        line == "Actions:" || line.ends_with(" actions:")
    }) {
        let list: BTreeSet<String> = entries(&block)
            .iter()
            .filter_map(|(name, _)| name.split_whitespace().next())
            .map(str::to_string)
            .collect();
        let twice: Vec<&String> = names.intersection(&list).collect();
        assert!(
            twice.is_empty(),
            "actions are in two lists of [keybindings] in config.reference.toml: {twice:?}"
        );
        names.extend(list);
    }
    names
}

/// Keeps `ACTION_NAMES` and the documented lists of actions in lockstep: every
/// listed action must be a real, parseable binding, and the two name sets must
/// match exactly.
#[test]
fn keybinding_actions_are_all_documented() {
    // Sample-parse: each canonical sample must parse cleanly, proving every
    // const entry names a real action (a bad action surfaces as a warning).
    for (name, sample) in ACTION_NAMES {
        let toml = format!("[keybindings]\n\"ctrl+F1\" = \"{sample}\"\n");
        let (_, warnings) = Config::from_toml_collect(&toml)
            .unwrap_or_else(|e| panic!("sample binding for {name} failed to parse: {e}\n\n{toml}"));
        assert!(
            warnings.is_empty(),
            "sample binding for {name} produced warnings:\n{warnings:#?}\n\n{toml}"
        );
    }

    // `none` is the unbind sentinel handled outside `parse_action`, but it is a
    // documented, bindable value, so it belongs in the catalog.
    let code: BTreeSet<String> = ACTION_NAMES
        .iter()
        .map(|(n, _)| n.to_string())
        .chain(std::iter::once("none".to_string()))
        .collect();
    let documented = documented_actions();

    let missing: Vec<&str> = code.difference(&documented).map(String::as_str).collect();
    assert!(
        missing.is_empty(),
        "actions exist in code but are in no list of actions of [keybindings] in \
         config.reference.toml: {missing:?}"
    );
    let extra: Vec<&str> = documented.difference(&code).map(String::as_str).collect();
    assert!(
        extra.is_empty(),
        "entries are in a list of actions of [keybindings] in config.reference.toml \
         but do not exist in code: {extra:?}"
    );
}

/// The names that the variants of an enum have in the reference. It doesn't compile
/// while a variant has none; one after the semicolon is documented elsewhere.
macro_rules! names {
    ($($variant:pat => $name:literal,)* $(; $elsewhere:pat)?) => {{
        let _ = |value| match value { $($variant => {})* $($elsewhere => {})? };
        BTreeSet::from([$($name),*])
    }};
}

fn continuous_actions() -> BTreeSet<&'static str> {
    use AdaptivePanType::*;
    names!(
        ContinuousAction::PanViewport => "pan-viewport",
        ContinuousAction::Zoom => "zoom",
        ContinuousAction::MoveWindow => "move-window",
        ContinuousAction::MoveSnappedWindows => "move-snapped-windows",
        ContinuousAction::ResizeWindow => "resize-window",
        ContinuousAction::ResizeWindowSnapped => "resize-window-snapped",
        ContinuousAction::AdaptivePan(AdaptivePanAction { pan_type: Focus, .. }) => "adaptive-pan focus <ms>",
        ContinuousAction::AdaptivePan(AdaptivePanAction { pan_type: Center, .. }) => "adaptive-pan center <ms>",
    )
}

/// Whether a binding without the default ones gives no warning. A `<ms>` in the
/// action stands for a time.
fn accepted(table: &str, trigger: &str, action: &str) -> bool {
    let action = action.replace("<ms>", "400");
    let toml = format!("[bindings]\n{NO_DEFAULTS}\n[{table}]\n\"{trigger}\" = \"{action}\"\n");
    let (_, warnings) = Config::from_toml_collect(&toml)
        .unwrap_or_else(|e| panic!("{action} on {trigger} in [{table}] failed to parse: {e}"));
    warnings.is_empty()
}

/// Asserts that the list `title` in `[table]` of the reference has exactly the actions
/// in `code`, and that each can be bound to one of the `triggers`.
fn assert_actions_match(table: &str, title: &str, code: BTreeSet<&str>, triggers: [&str; 2]) {
    let blocks = marker_blocks(reference_table(table), |line| line == title);
    let documented: Vec<(String, String)> = blocks.iter().flat_map(|b| entries(b)).collect();
    let documented: BTreeSet<&str> = documented.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        documented, code,
        "`{title}` in [{table}] of config.reference.toml against the code"
    );
    for action in code {
        assert!(
            triggers
                .iter()
                .any(|trigger| accepted(&format!("{table}.anywhere"), trigger, action)),
            "`{action}`, listed in [{table}], works with none of {triggers:?}"
        );
    }
}

#[test]
fn mouse_actions_are_all_documented() {
    use AdaptivePanType::*;
    let code = names!(
        MouseAction::MoveWindow => "move-window",
        MouseAction::MoveSnappedWindows => "move-snapped-windows",
        MouseAction::ResizeWindow => "resize-window",
        MouseAction::ResizeWindowSnapped => "resize-window-snapped",
        MouseAction::PanViewport => "pan-viewport",
        MouseAction::Zoom => "zoom",
        MouseAction::CenterNearest => "center-nearest",
        MouseAction::FocusNearest => "focus-nearest",
        MouseAction::AdaptivePan(AdaptivePanAction { pan_type: Focus, .. }) => "adaptive-pan focus <ms>",
        MouseAction::AdaptivePan(AdaptivePanAction { pan_type: Center, .. }) => "adaptive-pan center <ms>",
        ; MouseAction::Action(_)
    );
    assert_actions_match("mouse", "Mouse actions:", code, ["left", "wheel-scroll"]);
}

#[test]
fn continuous_actions_are_all_documented() {
    assert_actions_match(
        "gestures",
        "Continuous actions:",
        continuous_actions(),
        ["3-finger-swipe", "3-finger-pinch"],
    );
}

/// The list in `[gestures]` has the types that a trackpad binding takes, the one in
/// `[touch]` those of a touch binding, and the titles say with how many fingers.
#[test]
fn gesture_types_are_all_documented() {
    let types = names!(
        GestureTrigger::Swipe { .. } => "swipe",
        GestureTrigger::SwipeUp { .. } => "swipe-up",
        GestureTrigger::SwipeDown { .. } => "swipe-down",
        GestureTrigger::SwipeLeft { .. } => "swipe-left",
        GestureTrigger::SwipeRight { .. } => "swipe-right",
        GestureTrigger::DoubletapSwipe { .. } => "doubletap-swipe",
        GestureTrigger::Pinch { .. } => "pinch",
        GestureTrigger::PinchIn { .. } => "pinch-in",
        GestureTrigger::PinchOut { .. } => "pinch-out",
        GestureTrigger::Hold { .. } => "hold",
        GestureTrigger::Tap { .. } => "tap",
        GestureTrigger::Doubletap { .. } => "doubletap",
        GestureTrigger::HoldSwipe { .. } => "hold-swipe",
        GestureTrigger::DoubletapHoldSwipe { .. } => "doubletap-hold-swipe",
    );
    let title = Regex::new(r"Gesture types \((\d) to (\d) fingers\):").unwrap();
    // "`N-finger-swipe-up`: a swipe up, or with -down, -left or -right at the end".
    let other_ending = Regex::new(r" -([a-z]+)").unwrap();
    let mut in_a_list = BTreeSet::new();
    for table in ["gestures", "touch"] {
        let works = |fingers: u32, kind: &str| {
            let trigger = format!("{fingers}-finger-{kind}");
            ["zoom", "move-window", "center-window"]
                .iter()
                .any(|action| accepted(&format!("{table}.anywhere"), &trigger, action))
        };
        let code: BTreeSet<String> = types
            .iter()
            .filter(|kind| works(3, kind))
            .map(|kind| kind.to_string())
            .collect();

        let mut documented = BTreeSet::new();
        for block in marker_blocks(reference_table(table), |line| title.is_match(line)) {
            for (name, description) in entries(&block) {
                let (_, kind) = name
                    .split_once("-finger-")
                    .unwrap_or_else(|| panic!("`{name}` in [{table}] is no gesture type"));
                let stem = kind.rsplit_once('-').map_or(kind, |(stem, _)| stem);
                documented.extend(
                    other_ending
                        .captures_iter(&description)
                        .map(|c| format!("{stem}-{}", &c[1])),
                );
                documented.insert(kind.to_string());
            }
        }
        assert_eq!(
            documented, code,
            "`Gesture types` in [{table}] of config.reference.toml against the code"
        );

        let range = title.captures(reference_table(table)).unwrap();
        let range = range[1].parse().unwrap()..=range[2].parse().unwrap();
        for fingers in 0..=9 {
            assert_eq!(
                works(fingers, "swipe"),
                range.contains(&fingers),
                "a gesture with {fingers} fingers in [{table}], listed for {range:?}"
            );
        }
        in_a_list.extend(code);
    }
    assert!(
        types.iter().all(|kind| in_a_list.contains(*kind)),
        "a gesture type is accepted neither in [gestures] nor in [touch]: {types:?}"
    );
}

/// The docs claim threshold gestures accept "any action from the [keybindings]
/// Actions list" with no exceptions — this keeps that literally true: every
/// action parses clean on the threshold triggers. Bare `center-nearest` is the
/// one direction-from-swipe special case: valid on a swipe, rejected on triggers
/// that carry no direction.
#[test]
fn threshold_gestures_accept_every_action() {
    for (name, sample) in ACTION_NAMES {
        // Covers the base-swipe threshold branch, the per-direction/pinch-in/hold
        // triggers, and the touch tap arm.
        for (section, trigger) in [
            ("gestures.anywhere", "4-finger-swipe-up"),
            ("gestures.anywhere", "4-finger-pinch-in"),
            ("gestures.anywhere", "4-finger-hold"),
            ("gestures.anywhere", "4-finger-swipe"),
            ("touch.anywhere", "3-finger-tap"),
        ] {
            let toml = format!("[{section}]\n\"{trigger}\" = \"{sample}\"\n");
            let (_, warnings) = Config::from_toml_collect(&toml).unwrap_or_else(|e| {
                panic!("{name} on {trigger} in [{section}] failed to parse: {e}")
            });
            assert!(
                warnings.is_empty(),
                "`{sample}` should be a valid threshold action on {trigger} [{section}]: {warnings:?}"
            );
        }
    }

    let (_, warnings) =
        Config::from_toml_collect("[gestures.anywhere]\n\"4-finger-swipe\" = \"center-nearest\"\n")
            .expect("must parse");
    assert!(
        warnings.is_empty(),
        "bare center-nearest on a swipe should parse clean: {warnings:?}"
    );
    for trigger in ["4-finger-pinch-in", "4-finger-hold"] {
        let toml = format!("[gestures.anywhere]\n\"{trigger}\" = \"center-nearest\"\n");
        let (_, warnings) = Config::from_toml_collect(&toml).expect("must parse");
        assert!(
            !warnings.is_empty(),
            "bare center-nearest should be rejected on {trigger} (no direction)"
        );
    }
}

/// Touch and trackpad share the same swipe/pinch/grab rules (touch only adds its
/// own tap / doubletap arms), so pin their agreement: across every shared trigger
/// kind, a candidate is accepted by both parsers or rejected by both — no
/// exceptions.
#[test]
fn gesture_and_touch_rules_match() {
    const KINDS: &[&str] = &["swipe", "swipe-up", "pinch", "pinch-in", "doubletap-swipe"];

    let candidates: Vec<String> = ACTION_NAMES
        .iter()
        .map(|(_, sample)| sample.to_string())
        .chain(continuous_actions().into_iter().map(str::to_string))
        .chain(std::iter::once("center-nearest".to_string()))
        .collect();

    for candidate in &candidates {
        for kind in KINDS {
            let trigger = format!("3-finger-{kind}");
            let g = accepted("gestures.anywhere", &trigger, candidate);
            let t = accepted("touch.anywhere", &trigger, candidate);
            assert_eq!(
                g, t,
                "`{candidate}` on 3-finger-{kind}: gestures={g} touch={t} must agree"
            );
        }
    }
}

/// Every ```` ```toml ```` example in the README and in `docs/` must be valid,
/// warning-free config, so a hand-written one can't drift into broken TOML
/// unnoticed. The generated blocks are skipped: their examples come from the
/// reference, where `tests/config_docs_test.rs` checks them, and some are fragments
/// with no section header of their own.
#[test]
fn doc_config_examples_parse() {
    let mut pages = vec![docs_common::repo().join("README.md")];
    pages.extend(docs_common::docs_pages());
    let mut checked = 0;
    for page in pages {
        let name = page.display();
        let text = docs_common::without_generated(&docs_common::read(&page));
        for fence in docs_common::toml_fences(&text) {
            let (_, warnings) = Config::from_toml_collect(&fence)
                .unwrap_or_else(|e| panic!("example in {name} failed to parse: {e}\n\n{fence}"));
            assert!(
                warnings.is_empty(),
                "example in {name} produced warnings:\n{warnings:#?}\n\n{fence}"
            );
            checked += 1;
        }
    }
    assert!(checked > 0, "found no config examples");
}
