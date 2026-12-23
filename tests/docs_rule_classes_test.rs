//! The classes `docs/window-rules.md` sorts the window-rule fields into, probed
//! against the rule merging: two rules that match one window, and what
//! `resolve_window_rules` makes of them.
//!
//! The two classes are found by their lead words (`LEADS`), the only frozen
//! wording. Their field names are the code spans of the sentence that holds the
//! lead words, so a re-wrap or a reordering passes. Together the classes hold
//! every field of the reference's `Supported fields:` list under `Window rules`
//! except the match keys, which the reference names in its sentence "A rule needs
//! `app_id` or `title`".
//!
//! Not checked: the table of fields that count on a layer surface; its logic is
//! in the bin's render code.

use std::collections::BTreeSet;
use std::fmt::Debug;

use driftwm::config::{AppliedWindowRule, Config, PassList};
use regex::Regex;

mod docs_common;
use docs_common::{collapsed, documented_fields, read, reference_section, repo};

const PAGE: &str = "docs/window-rules.md";
const RULES_HEADING: &str = "# ## Window rules";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Class {
    /// Of two rules the later value is the result.
    LaterWins,
    /// The lists of the rules are one list, and `false` empties it.
    Added,
}

const LEADS: [(Class, &str); 2] = [
    (Class::LaterWins, "A later rule wins for"),
    (Class::Added, "added together"),
];

/// One row per documented rule field, except the match keys: two TOML values
/// and a reader of the resolved field. The values are a later-wins pair or two
/// lists with nothing in common, by class.
struct Row {
    field: &'static str,
    first: &'static str,
    second: &'static str,
    read: fn(&AppliedWindowRule) -> Vec<String>,
}

fn one<T: Debug>(value: &T) -> Vec<String> {
    vec![format!("{value:?}")]
}

fn items<C: Debug>(list: &PassList<C>) -> Vec<String> {
    match list {
        PassList::None => vec![],
        PassList::All => vec!["all".into()],
        PassList::Only(items) => items.iter().map(|item| format!("{item:?}")).collect(),
    }
}

macro_rules! row {
    ($field:ident, $first:literal, $second:literal) => {
        Row {
            field: stringify!($field),
            first: $first,
            second: $second,
            read: |rule| one(&rule.$field),
        }
    };
}

fn rows() -> Vec<Row> {
    vec![
        row!(position, "[1, 2]", "[3, 4]"),
        row!(size, "[100, 200]", "[300, 400]"),
        row!(fullscreen, "true", "false"),
        row!(focus_on_open, "true", "false"),
        row!(output, "\"DP-1\"", "\"DP-2\""),
        row!(pinned_to_screen, "true", "false"),
        row!(widget, "\"movable\"", "true"),
        row!(preserve_aspect_ratio, "true", "false"),
        row!(layer_order, "1", "2"),
        row!(decoration, "\"server\"", "\"minimal\""),
        row!(opacity, "0.5", "0.9"),
        row!(blur, "true", "false"),
        row!(border_width, "1", "2"),
        row!(border_color, "\"#112233\"", "\"#445566\""),
        row!(border_color_focused, "\"#112233\"", "\"#445566\""),
        row!(corner_radius, "4", "8"),
        row!(shadow, "true", "false"),
        row!(suspend_on_close, "true", "false"),
        row!(restore_windows, "true", "\"relaunch\""),
        Row {
            field: "pass_keys",
            first: "[\"mod+return\"]",
            second: "[\"mod+f\"]",
            read: |rule| items(&rule.pass_keys),
        },
        Row {
            field: "pass_mouse",
            first: "[\"alt+left\"]",
            second: "[\"alt+right\"]",
            read: |rule| items(&rule.pass_mouse),
        },
    ]
}

/// The code spans of `text` that look like a field name, without `true` and `false`.
fn spans(text: &str) -> Vec<String> {
    let span = Regex::new(r"`([a-z][a-z_]*)`").unwrap();
    span.captures_iter(text)
        .map(|c| c[1].to_string())
        .filter(|name| name != "true" && name != "false")
        .collect()
}

/// The rule fields among the spans of a class sentence of `source`. Any other
/// name there is a field the code dropped, or a typo.
fn class_fields(
    text: &str,
    source: &str,
    fields: &BTreeSet<String>,
    keys: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for name in spans(text) {
        if fields.contains(&name) {
            names.insert(name);
        } else if !keys.contains(&name) {
            panic!("{source} names `{name}`, which is no rule field: correct {source}");
        }
    }
    names
}

/// What the lead words' sentence of the page names, by class. A unit with the
/// words but no field in their sentence is ordinary prose and does not count.
fn page_classes(
    page: &str,
    fields: &BTreeSet<String>,
    keys: &BTreeSet<String>,
) -> Vec<(Class, BTreeSet<String>)> {
    let text = read(&repo().join(page));
    let mut units: Vec<String> = Vec::new();
    let mut open = String::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with("- ") || line.starts_with('#') {
            units.push(std::mem::take(&mut open));
        }
        open.push(' ');
        open.push_str(line);
    }
    units.push(open);
    let units: Vec<String> = units.iter().map(|unit| collapsed(unit)).collect();
    let sentence_end = Regex::new(r"\.(?:\s|$)").unwrap();
    LEADS
        .iter()
        .map(|(class, lead)| {
            let holders: Vec<&str> = units
                .iter()
                .filter_map(|unit| {
                    let at = unit.find(lead)?;
                    let start = unit[..at].rfind(". ").map_or(0, |i| i + 2);
                    let end = sentence_end
                        .find_at(unit, at)
                        .map_or(unit.len(), |m| m.start());
                    let sentence = &unit[start..end];
                    spans(sentence)
                        .iter()
                        .any(|name| fields.contains(name))
                        .then_some(sentence)
                })
                .collect();
            assert_eq!(
                holders.len(),
                1,
                "{page} has the words {lead:?} in {} sentences that name rule fields; the test \
                 needs one, the sentence that sorts the rule fields",
                holders.len()
            );
            (*class, class_fields(holders[0], page, fields, keys))
        })
        .collect()
}

/// The fields the reference's sentence on several rules puts in "added together".
fn reference_added(fields: &BTreeSet<String>, keys: &BTreeSet<String>) -> BTreeSet<String> {
    let source = "config.reference.toml";
    let text = collapsed(&reference_section(RULES_HEADING).replace("# #", ""));
    let at = text.find("added together").unwrap_or_else(|| {
        panic!(
            "{source}, {RULES_HEADING}: the sentence with \"added together\" is gone; the test \
             reads the class there"
        )
    });
    let start = [". ", ": ", ", but "]
        .iter()
        .filter_map(|m| text[..at].rfind(m).map(|i| i + m.len()))
        .max()
        .unwrap_or(0);
    class_fields(&text[start..at], source, fields, keys)
}

/// The fields a rule matches on, as the reference names them.
fn match_keys() -> BTreeSet<String> {
    let section = collapsed(&reference_section(RULES_HEADING).replace("# #", ""));
    let sentence = Regex::new(r"A rule needs ([^.]*)\.").unwrap();
    let name = Regex::new(r"`([a-z_]+)`").unwrap();
    let found = sentence.captures(&section).unwrap_or_else(|| {
        panic!(
            "config.reference.toml, {RULES_HEADING}: the sentence \"A rule needs `app_id` or \
             `title`\" that names the match keys is gone; the test reads them there"
        )
    });
    name.captures_iter(&found[1])
        .map(|c| c[1].to_string())
        .collect()
}

fn resolved(rules: &[(&str, &str)]) -> AppliedWindowRule {
    let toml: String = rules
        .iter()
        .map(|(field, value)| match *field {
            "" => "[[window_rules]]\napp_id = \"x\"\n".to_string(),
            _ => format!("[[window_rules]]\napp_id = \"x\"\n{field} = {value}\n"),
        })
        .collect();
    let (config, warnings) =
        Config::from_toml_collect(&toml).unwrap_or_else(|e| panic!("{toml}\nis refused: {e}"));
    assert!(warnings.is_empty(), "{toml}\nwarns {warnings:?}");
    config
        .resolve_window_rules("x", "t")
        .unwrap_or_else(|| panic!("{toml}\ndoes not match the window"))
}

fn probe(row: &Row, class: Class) -> Result<(), String> {
    let (f, a, b) = (row.field, row.first, row.second);
    let get = |rules: &[(&str, &str)]| (row.read)(&resolved(rules));
    let (only_a, only_b) = (get(&[(f, a)]), get(&[(f, b)]));
    let (a_then_b, b_then_a) = (get(&[(f, a), (f, b)]), get(&[(f, b), (f, a)]));
    if only_a == only_b {
        return Err(format!("the two sample values of `{f}` give one result"));
    }
    let silent = [get(&[("", ""), (f, a)]), get(&[(f, a), ("", "")])];
    if silent.iter().any(|r| *r != only_a) {
        return Err(format!(
            "a rule that leaves `{f}` out changes {only_a:?} to {silent:?}"
        ));
    }
    if class == Class::Added {
        let all = [get(&[(f, "true"), (f, a)]), get(&[(f, a), (f, "true")])];
        if all.iter().any(|r| *r != ["all"]) {
            return Err(format!("`true` and {only_a:?} give {all:?}, not all"));
        }
        for value in [a, "true"] {
            let emptied = get(&[(f, value), (f, "false")]);
            if !emptied.is_empty() {
                return Err(format!("`false` after `{value}` gives {emptied:?}"));
            }
        }
        let anew = get(&[(f, "false"), (f, a)]);
        if anew != only_a {
            return Err(format!("{only_a:?} after `false` gives {anew:?}"));
        }
    }
    match class {
        Class::LaterWins if a_then_b == only_b && b_then_a == only_a => Ok(()),
        Class::Added => {
            let all: BTreeSet<&String> = only_a.iter().chain(&only_b).collect();
            let merged = |r: &[String]| r.iter().collect::<BTreeSet<_>>() == all;
            if merged(&a_then_b) && merged(&b_then_a) {
                Ok(())
            } else {
                Err(format!(
                    "the rules {only_a:?} and {only_b:?} give {a_then_b:?}, then {b_then_a:?} the \
                     other way round, not the two lists together"
                ))
            }
        }
        _ => Err(format!(
            "of {only_a:?} and {only_b:?} the rules give {a_then_b:?} (first, second) and \
             {b_then_a:?} (second, first)"
        )),
    }
}

/// The two classes of the page cover the documented fields minus the match
/// keys, and every field behaves in the class the page gives it.
#[test]
fn window_rule_classes_on_the_page_match_the_rule_merging() {
    let documented = documented_fields(reference_section(RULES_HEADING));
    let keys = match_keys();
    assert!(!keys.is_empty());
    let fields: BTreeSet<String> = documented.difference(&keys).cloned().collect();
    let classes = page_classes(PAGE, &fields, &keys);
    for ((class, names), minimum) in classes.iter().zip([13, 2]) {
        assert!(
            names.len() >= minimum,
            "{PAGE}: only {} fields found for {class:?}, at least {minimum} expected: {names:?}",
            names.len()
        );
    }
    let mut seen: BTreeSet<&String> = BTreeSet::new();
    for (class, names) in &classes {
        for name in names {
            assert!(
                seen.insert(name),
                "{PAGE}: `{name}` is in two classes ({class:?} and another): keep it in one"
            );
        }
    }
    assert_eq!(
        reference_added(&fields, &keys),
        classes[1].1,
        "config.reference.toml, {RULES_HEADING}: the fields that are \"added together\" differ \
         from the ones in {PAGE}: make them the same"
    );
    let page: BTreeSet<&String> = seen.clone();
    let unsorted: Vec<&String> = fields.iter().filter(|f| !page.contains(f)).collect();
    assert!(
        unsorted.is_empty(),
        "{PAGE}: the fields {unsorted:?} are in the reference's `Supported fields:` of \
         {RULES_HEADING:?} but in neither class: add them to the sentence that fits"
    );

    let rows = rows();
    let row_fields: BTreeSet<&str> = rows.iter().map(|r| r.field).collect();
    for field in &page {
        assert!(
            row_fields.contains(field.as_str()),
            "tests/docs_rule_classes_test.rs: add two sample values for {field} to `rows()`"
        );
    }
    for row in &rows {
        assert!(
            page.iter().any(|f| f.as_str() == row.field),
            "tests/docs_rule_classes_test.rs: `{}` is no longer documented as a rule field: \
             drop its row from `rows()`",
            row.field
        );
    }

    let mut probed = 0;
    for (class, names) in &classes {
        for row in rows.iter().filter(|r| names.contains(r.field)) {
            if let Err(why) = probe(row, *class) {
                panic!(
                    "{PAGE} puts `{}` in the class {class:?}, but {why}: correct the page, or \
                     the merging if that is the bug",
                    row.field
                );
            }
            probed += 1;
        }
    }
    assert!(probed >= 18, "only {probed} fields probed");
}
