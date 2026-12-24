//! Fills the settings blocks of the pages in `docs/` from `config.reference.toml`
//! and checks that every setting is on exactly one page. The reference is the
//! single source of truth (see `dev/docs/reference-config-format.md`); a block is
//! written between a `<!-- settings: input.trackpad -->` line and a
//! `<!-- /settings -->` line, and `docs/config.md` lists every setting between
//! `<!-- settings: all -->` and `<!-- /settings -->`.
//!
//! Regenerate after editing the reference or a marker:
//!
//! ```sh
//! UPDATE_CONFIG_DOCS=1 cargo test --test config_docs_test
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use driftwm::config::{ACTION_NAMES, Config};
use regex::Regex;

mod docs_common;
use docs_common::{
    Marker, Numbering, docs_pages, headings, markers, prose, read, repo, toml_fences,
    without_generated,
};

const REFERENCE: &str = include_str!("../config.reference.toml");

type Pages = BTreeMap<String, String>;

#[test]
fn settings_in_docs_are_up_to_date() {
    let pages: Pages = docs_pages()
        .iter()
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, read(path))
        })
        .collect();
    let retold: Vec<(&str, &str)> = RETOLD.iter().map(|&(name, page, _)| (name, page)).collect();
    let filled = fill(REFERENCE, &pages, &retold).unwrap_or_else(|problems| {
        panic!(
            "the settings blocks in docs/ have problems:\n{}",
            problems.join("\n")
        )
    });
    let stale: Vec<&String> = filled
        .iter()
        .filter(|(name, text)| &pages[*name] != *text)
        .map(|(name, _)| name)
        .collect();
    if std::env::var_os("UPDATE_CONFIG_DOCS").is_some() {
        for name in stale {
            std::fs::write(repo().join("docs").join(name), &filled[name])
                .unwrap_or_else(|e| panic!("write docs/{name}: {e}"));
        }
        return;
    }
    assert!(
        stale.is_empty(),
        "out of date with config.reference.toml: {}\nRegenerate with:\n    \
         UPDATE_CONFIG_DOCS=1 cargo test --test config_docs_test",
        stale
            .iter()
            .map(|name| format!("docs/{name}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
}

/// Nothing generates the pages in `RETOLD`, so somebody has to look at them when
/// the text they tell changes.
#[test]
fn retold_texts_have_not_changed() {
    let sections = parse(REFERENCE);
    let mut changed = Vec::new();
    for &(name, page, number) in RETOLD {
        let (s, items) = resolve(&sections, name, None)
            .unwrap_or_else(|| panic!("RETOLD: `{name}` is not in the reference"));
        let text: String = (items.iter())
            .map(|&i| sections[s].items[i].markdown.as_str())
            .collect();
        let now = checksum(&text);
        if now != number {
            changed.push(format!(
                "`{name}`: read docs/{page} again, then set its number in RETOLD to {now:#010x}"
            ));
        }
    }
    assert!(
        changed.is_empty(),
        "texts of config.reference.toml that a page tells in its own words have changed:\n{}",
        changed.join("\n")
    );
}

/// Every example in the reference must be valid, warning-free config in its section.
/// One without a header of its own can hold several, split by blank lines, that set
/// the same key.
#[test]
fn examples_in_the_reference_parse() {
    let mut checked = 0;
    for section in parse(REFERENCE) {
        let id = &section.id;
        for example in section.items.iter().flat_map(|i| toml_fences(&i.markdown)) {
            let has_header = example.starts_with('[');
            let above = match id.as_str() {
                "general" => String::new(),
                "outputs.hot_corners" => "[[outputs]]\nname = \"DP-1\"\n".to_string(),
                _ if has_header => String::new(),
                _ => format!("[{id}]\n"),
            };
            let parts: Vec<&str> = match has_header {
                true => vec![&example],
                false => example.split("\n\n").collect(),
            };
            for part in parts {
                let toml = above.clone() + part;
                let (_, warnings) = Config::from_toml_collect(&toml)
                    .unwrap_or_else(|e| panic!("example in [{id}] failed to parse: {e}\n\n{toml}"));
                assert!(
                    warnings.is_empty(),
                    "example in [{id}] produced warnings:\n{warnings:#?}\n\n{toml}"
                );
                checked += 1;
            }
        }
    }
    assert!(checked > 0, "found no examples");
}

/// Names in backticks on the README and the pages must exist in the reference,
/// so a renamed or removed setting cannot linger in the prose. Checked forms:
/// `[section]` and `[[table]]`; `section.key`; `[section] key`, also with
/// ` = value`; `key = value`; names with an underscore (`resize_on_border`);
/// and names with a hyphen, which must be an action, a mouse action, a trigger
/// or a program. One-word names (`gap`, `blur`) are not checked.
#[test]
fn names_in_backticks_exist() {
    /// Names in backticks that are no setting, section or action: an example
    /// of a section heading, fields of the IPC output, a build tool, an IPC
    /// counter and verbs, a Nix package set, and dotted names of files, Nix options
    /// and a shader input.
    const OTHER_NAMES: &[&str] = &[
        "[section]",
        "is_widget",
        "uncaptured_layers",
        "pkg-config",
        "debug-counters",
        "relaunch-command",
        "click-through",
        "click-through on",
        "pkgs-unstable",
        "up-left",
        "up-right",
        "down-left",
        "down-right",
        "config.reference.toml",
        "dot_grid.glsl",
        "flake.lock",
        "flake.nix",
        "hardware.graphics.package",
        "programs.driftwm.package",
        "u_camera_velocity.x",
        "driftwm.service",
    ];
    const PROGRAMS: &[&str] = &[
        "driftwm-",
        "wl-",
        "wlr-",
        "ext-",
        "xdg-",
        "xwayland-",
        "rpm-ostree",
        "home-manager",
    ];
    const NO_SNAKE_CASE: &[&str] = &["ipc.md", "ipc-protocol.md", "shaders.md"];

    let sections = parse(REFERENCE);
    let ids: BTreeSet<&str> = sections.iter().map(|s| s.id.as_str()).collect();
    let keys_of = |id: &str| -> BTreeSet<&str> {
        sections
            .iter()
            .filter(|s| s.id == id)
            .flat_map(|s| &s.items)
            .filter(|item| !item.is_text())
            .map(|item| item.name.as_str())
            .collect()
    };
    let keys: BTreeSet<&str> = sections
        .iter()
        .flat_map(|s| &s.items)
        .filter(|item| !item.is_text())
        .map(|item| item.name.as_str())
        .collect();
    let actions: BTreeSet<&str> = ACTION_NAMES.iter().map(|(name, _)| *name).collect();
    let mouse_words = list_words(REFERENCE);
    let triggers = triggers(REFERENCE);
    let mut extras = BTreeSet::new();
    stems_below(&repo().join("extras"), &mut extras);

    let span = Regex::new(r"`([^`]+)`").unwrap();
    let section = Regex::new(r"^\[\[?[a-z_.-]+\]\]?$").unwrap();
    let section_key = Regex::new(r"^\[\[?([a-z_.-]+)\]\]? ([a-z][a-z0-9_]*)( = .*)?$").unwrap();
    let dotted = Regex::new(r"^[a-z_]+(\.[a-z_-]+)+$").unwrap();
    let assignment = Regex::new(r"^([a-z][a-z0-9_]*) = ").unwrap();
    let snake = Regex::new(r"^[a-z][a-z0-9]*(_[a-z0-9]+)+$").unwrap();
    let kebab = Regex::new(r"^[a-z]+(-[a-z0-9]+)+$").unwrap();

    let mut pages = vec![("README.md".to_string(), repo().join("README.md"))];
    for path in docs_pages() {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name != "cli.md" {
            pages.push((format!("docs/{name}"), path));
        }
    }
    let mut unknown = Vec::new();
    for (label, path) in pages {
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = prose(&without_generated(&read(&path)));
        for name in span.captures_iter(&text).map(|c| c[1].to_string()) {
            let first = name.split_whitespace().next().unwrap_or("");
            let known = if section.is_match(&name) {
                ids.contains(name.trim_matches(['[', ']']))
            } else if let Some(c) = section_key.captures(&name) {
                keys_of(&c[1]).contains(&c[2])
            } else if let Some(c) = assignment.captures(&name) {
                keys.contains(&c[1])
            } else if dotted.is_match(&name) {
                let owner = ids
                    .iter()
                    .filter(|id| name.starts_with(&format!("{id}.")))
                    .max_by_key(|id| id.len());
                ids.contains(name.as_str())
                    || owner.is_some_and(|id| keys_of(id).contains(&name[id.len() + 1..]))
            } else if snake.is_match(&name) {
                NO_SNAKE_CASE.contains(&file.as_str())
                    || keys.contains(name.as_str())
                    || extras.contains(&name)
            } else if kebab.is_match(first) {
                PROGRAMS.iter().any(|prefix| first.starts_with(prefix))
                    || actions.contains(first)
                    || mouse_words.contains(first)
                    || triggers.contains(first)
            } else {
                true
            };
            if !known && !OTHER_NAMES.contains(&name.as_str()) {
                unknown.push(format!("{label}: `{name}`"));
            }
        }
    }
    assert!(
        unknown.is_empty(),
        "names in backticks that the reference does not know:\n{}",
        unknown.join("\n")
    );
}

/// The first word of every `name — description` list line of the reference.
fn list_words(reference: &str) -> BTreeSet<String> {
    reference
        .lines()
        .filter(|line| line.contains(" — "))
        .filter_map(|line| line.strip_prefix("# #")?.strip_prefix("  "))
        .filter_map(|rest| rest.split_whitespace().next())
        .map(String::from)
        .collect()
}

/// The words of the sentence that starts with `Triggers:`.
fn triggers(reference: &str) -> BTreeSet<String> {
    let (_, after) = reference
        .split_once("Triggers:")
        .expect("the reference lists the mouse triggers");
    after
        .split('.')
        .next()
        .unwrap()
        .replace("\n# #", " ")
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|word| !word.is_empty())
        .map(String::from)
        .collect()
}

/// The names of the files below `dir`, without their extension.
fn stems_below(dir: &Path, stems: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            stems_below(&path, stems);
        } else if let Some(stem) = path.file_stem() {
            stems.insert(stem.to_string_lossy().into_owned());
        }
    }
}

const SMALL: &str = r#"
# ## General
# # The modifier.
# mod_key = "super"

[snap]
# # Snapping.

# enabled = true  # snap windows
# gap = 12.0      # px between windows
# # Example:
# # gap = 8.0

[zoom]
# max = 1.0       # how far in

[env]
# # Variables.
"#;

const CONFIG: &str = "# All settings\n\n<!-- settings: all -->\n<!-- /settings -->\n";

fn block(names: &str) -> String {
    format!("<!-- settings: {names} -->\n<!-- /settings -->\n")
}

/// A page with one block for each list of names.
fn page(title: &str, blocks: &[&str]) -> String {
    let blocks: Vec<String> = blocks.iter().map(|names| block(names)).collect();
    format!("# {title}\n\n{}", blocks.join("\n"))
}

fn everything() -> String {
    page("A", &["general", "snap", "zoom", "env"])
}

fn pages(list: &[(&str, String)]) -> Pages {
    let mut pages: Pages = list
        .iter()
        .map(|(name, text)| (name.to_string(), text.clone()))
        .collect();
    pages.insert("config.md".into(), CONFIG.into());
    pages
}

fn problems(reference: &str, pages: &Pages) -> String {
    fill(reference, pages, &[])
        .expect_err("fill should fail")
        .join("\n")
}

#[test]
fn a_changed_default_changes_the_page() {
    let pages = pages(&[("a.md", everything())]);
    let before = fill(SMALL, &pages, &[]).unwrap();
    let after = fill(&SMALL.replace("gap = 12.0", "gap = 10.0"), &pages, &[]).unwrap();
    assert!(before["a.md"].contains("Default: `12.0`"));
    assert!(after["a.md"].contains("Default: `10.0`"));
    assert!(!after["a.md"].contains("Default: `12.0`"));
    assert!(after["config.md"].contains("| `10.0` |"));
}

#[test]
fn a_page_is_filled_with_labels_settings_and_what_belongs_to_them() {
    let pages = pages(&[("a.md", everything())]);
    let a = &fill(SMALL, &pages, &[]).unwrap()["a.md"];
    let general = "\
<!-- settings: general -->

At the top of the file, before any section:

### `mod_key`

Default: `\"super\"`

The modifier.

<!-- /settings -->
";
    let snap = "\
<!-- settings: snap -->

Snapping.

In `[snap]`:

### `enabled`

Default: `true`

Snap windows.

### `gap`

Default: `12.0`

px between windows.

**Example:**

```toml
gap = 8.0
```

<!-- /settings -->
";
    let env = "<!-- settings: env -->\n\nIn `[env]`:\n\nVariables.\n\n<!-- /settings -->\n";
    for expected in [general, snap, env] {
        assert!(a.contains(expected), "{expected}\nnot in\n{a}");
    }
}

#[test]
fn a_section_of_text_alone_is_labelled_so_its_page_says_where_it_is_from() {
    let reference = "# ## General\n# x = 1\n\n[one]\n# # Same.\n\n[two]\n# # Same.\n";
    let on_a = |one: &str, two: &str| {
        pages(&[
            ("a.md", page("A", &["general", one])),
            ("b.md", page("B", &[two])),
        ])
    };
    let filled = fill(reference, &on_a("one", "two"), &[]).unwrap();
    let swapped = fill(reference, &on_a("two", "one"), &[]).unwrap();
    assert!(filled["a.md"].contains("In `[one]`:\n\nSame."));
    assert_ne!(filled["a.md"], swapped["a.md"]);
}

#[test]
fn a_key_on_no_page_is_named() {
    let pages = pages(&[(
        "a.md",
        page(
            "A",
            &["general", "snap.enabled", "snap.text", "zoom", "env"],
        ),
    )]);
    assert!(problems(SMALL, &pages).contains("[snap] gap is on no page"));
}

#[test]
fn the_text_of_a_section_on_no_page_is_named() {
    let pages = pages(&[(
        "a.md",
        page("A", &["general", "snap.enabled, snap.gap", "zoom", "env"]),
    )]);
    assert!(problems(SMALL, &pages).contains("[snap] text is on no page"));
}

#[test]
fn a_key_named_twice_names_both_pages() {
    let by_section = pages(&[("a.md", everything()), ("b.md", page("B", &["snap.gap"]))]);
    let message = problems(SMALL, &by_section);
    assert!(
        message.contains("[snap] gap is named more than once: a.md, b.md"),
        "{message}"
    );

    let by_key = pages(&[
        (
            "a.md",
            page(
                "A",
                &[
                    "general",
                    "snap.gap, snap.enabled, snap.text",
                    "zoom",
                    "env",
                ],
            ),
        ),
        ("b.md", page("B", &["snap.gap, snap.gap"])),
    ]);
    let message = problems(SMALL, &by_key);
    assert!(
        message.contains("[snap] gap is named more than once: a.md, b.md, b.md"),
        "{message}"
    );
}

#[test]
fn a_name_that_does_not_exist_is_named_with_its_page() {
    let pages = pages(&[("a.md", page("A", &["snap.gapp"]))]);
    let message = problems(SMALL, &pages);
    assert!(message.contains("a.md: `snap.gapp`"), "{message}");
}

#[test]
fn a_marker_names_one_section() {
    let pages = pages(&[("a.md", page("A", &["snap, zoom"]))]);
    let message = problems(SMALL, &pages);
    assert!(
        message.contains(
            "a.md: a settings marker names two sections, snap and zoom: use a block for each"
        ),
        "{message}"
    );
}

#[test]
fn broken_markers_are_all_reported() {
    let cases = [
        ("<!-- settings: snap -->\n", "without a closing one"),
        ("<!-- /settings -->\n", "without an opening one"),
        (
            "<!-- settings: snap -->\n<!-- settings: zoom -->\n<!-- /settings -->\n",
            "opens inside",
        ),
        (
            "<!-- settings: snap --> \n<!-- /settings -->\n",
            "not a marker",
        ),
        (
            " <!-- settings: snap -->\n<!-- /settings -->\n",
            "not a marker",
        ),
        (
            "<!-- Settings: snap -->\n<!-- /settings -->\n",
            "not a marker",
        ),
        ("<!-- /settings  -->\n", "not a marker"),
        ("<!-- settings:  -->\n<!-- /settings -->\n", "names nothing"),
    ];
    for (text, expected) in cases {
        let pages = pages(&[("a.md", format!("# A\n\n{text}"))]);
        let message = problems(SMALL, &pages);
        assert!(message.contains(expected), "{text:?}: {message}");
    }
    let mut none = pages(&[("a.md", everything())]);
    none.insert("config.md".into(), "# All settings\n".into());
    assert!(problems(SMALL, &none).contains("once; found in []"));
    none.insert("config.md".into(), CONFIG.repeat(2));
    assert!(problems(SMALL, &none).contains("once; found in [\"config.md\", \"config.md\"]"));
    none.insert("config.md".into(), "# All settings\n".into());
    none.insert("b.md".into(), CONFIG.into());
    assert!(problems(SMALL, &none).contains("once; found in [\"b.md\"]"));
}

#[test]
fn a_note_becomes_a_sentence() {
    for (note, expected) in [
        ("snap windows", "Snap windows."),
        ("one value. Another.", "One value. Another."),
        ("per-pass spread", "Per-pass spread."),
        ("true turns it on", "true turns it on."),
        (
            "xwayland-satellite or a path",
            "xwayland-satellite or a path.",
        ),
        ("\"left\" or \"center\"", "\"left\" or \"center\"."),
        ("`mod` and a key (any)", "`mod` and a key (any)."),
        ("one of these:", "One of these:"),
    ] {
        assert_eq!(sentence(note), expected);
    }
}

#[test]
fn a_page_without_blocks_stays_as_it_is() {
    let odd = "# B\r\n\n\n  no final newline";
    let pages = pages(&[("a.md", everything()), ("b.md", odd.into())]);
    assert_eq!(fill(SMALL, &pages, &[]).unwrap()["b.md"], odd);
}

#[test]
fn text_of_a_section_can_be_picked_alone() {
    let pages = pages(&[
        ("a.md", page("A", &["snap.text", "zoom", "env", "general"])),
        ("b.md", page("B", &["snap.enabled, snap.gap"])),
    ]);
    let filled = fill(SMALL, &pages, &[]).unwrap();
    assert!(filled["a.md"].contains("Snapping."));
    assert!(!filled["a.md"].contains("`enabled`"));
    assert!(!filled["b.md"].contains("Snapping."));
    assert!(!filled["a.md"].contains("In `[snap]`"));
}

#[test]
fn anchors_count_repeated_keys_and_headings() {
    let reference = "# ## General\n# x = 1\n\n[b]\n# x = 2\n";
    let a = format!("# Page\n\n## x\n\n{}\n{}", block("general"), block("b"));
    let filled = fill(reference, &pages(&[("a.md", a)]), &[]).unwrap();
    let config = &filled["config.md"];
    assert!(
        config.contains("| <a id=\"x\"></a>[`x`](a.md#x-1) | `1` |"),
        "{config}"
    );
    assert!(
        config.contains("| <a id=\"x-1\"></a>[`x`](a.md#x-2) | `2` |"),
        "{config}"
    );
}

#[test]
fn the_settings_page_lists_sections_without_settings_with_a_link() {
    let a = format!(
        "# A\n\n## All\n\n{}",
        everything().split_once("\n\n").unwrap().1
    );
    let config = &fill(SMALL, &pages(&[("a.md", a)]), &[]).unwrap()["config.md"];
    assert!(
        config.contains("## General\n\n| Setting | Default |"),
        "{config}"
    );
    assert!(
        config.contains("## `[env]`\n\nSee [A](a.md#all)."),
        "{config}"
    );
}

#[test]
fn fields_of_an_array_table_get_a_heading_and_a_link_each() {
    let reference = "# ## Things\n# # Supported fields:\n# #   name — the name\n# #            of it.\n# #   size — the size:\n# #            a — small\n# #\n# # Example:\n# # [[things]]\n# # name = \"x\"\n";
    let pages = pages(&[("a.md", page("A", &["things"]))]);
    let filled = fill(reference, &pages, &[]).unwrap();
    let expected = "name = \"x\"\n```\n\nIn each `[[things]]` entry:\n\n### `name`\n\nThe name of it.\n\n### `size`\n\nThe size:\n\n- `a`: small.\n\n";
    assert!(filled["a.md"].contains(expected), "{}", filled["a.md"]);
    assert!(filled["config.md"].contains("Fields: [`name`](a.md#name), [`size`](a.md#size)\n"));
}

#[test]
fn fields_follow_prose_with_no_blank_line_between() {
    let reference = "# ## Things\n# # Each has:\n# # Supported fields:\n# #   name — the name\n# #\n# # Example:\n# # [[things]]\n# # name = \"x\"\n";
    let pages = pages(&[("a.md", page("A", &["things.name, things.text"]))]);
    let filled = fill(reference, &pages, &[]).unwrap();
    assert!(filled["a.md"].contains("### `name`\n\nThe name.\n"));
}

#[test]
fn fields_stand_next_to_the_settings_of_a_section() {
    let reference = r##"
[background]
# # What is drawn.
# type = "default"

# # Supported fields:
# #   path — the image

# fps = 0
"##;
    let pages = pages(&[("a.md", page("A", &["background"]))]);
    let filled = fill(reference, &pages, &[]).unwrap();
    let a = &filled["a.md"];
    let order: Vec<&str> = a
        .lines()
        .filter(|l| l.starts_with("In ") || l.starts_with("### "))
        .collect();
    assert_eq!(
        order,
        [
            "In `[background]`:",
            "### `type`",
            "### `path`",
            "### `fps`"
        ],
        "{a}"
    );
    assert!(
        filled["config.md"].contains("[`fps`](a.md#fps) | `0` |\n\nFields: [`path`](a.md#path)\n")
    );
}

#[test]
fn a_section_is_named_by_the_table_of_its_first_example() {
    let reference = r##"
# ## Outputs
# # Supported fields:
# #   name    — the connector
# #   corners — the corners
# #
# # Example:
# # [[outputs]]
# # name = "x"

# ## Corners
# # Supported fields:
# #   left — an action
# #
# # Example:
# # [outputs.corners]
# # left = "quit"
"##;
    let filled = |outputs: &str| {
        let pages = pages(&[
            ("a.md", page("A", &[outputs])),
            ("b.md", page("B", &["outputs.corners"])),
        ]);
        fill(reference, &pages, &[]).unwrap_or_else(|problems| panic!("{}", problems.join("\n")))
    };
    let whole = filled("outputs");
    assert!(whole["a.md"].contains("In each `[[outputs]]` entry:\n\n### `name`"));
    assert!(whole["b.md"].contains("In `[outputs.corners]`:\n\n### `left`"));
    let one_by_one = filled("outputs.text, outputs.name, outputs.corners");
    assert_eq!(whole["b.md"], one_by_one["b.md"]);
    assert!(one_by_one["a.md"].contains("### `corners`\n\nThe corners.\n"));
}

const KEYS: &str = r##"
[keybindings]
# # How to write one.
# #
# # Window actions (any key):
# #   close-window — close the window
# #   pin on|off   — pin it:
# #                  on — always

# # Windows:
# "mod+q" = "close-window"  # close the window
# # It asks the app.
# # Example: pin
# # "mod+p" = "pin on"
"##;

#[test]
fn parts_of_a_section_go_to_different_pages() {
    let pages = pages(&[
        ("a.md", page("A", &["keybindings.window-actions"])),
        ("b.md", page("B", &["keybindings.defaults"])),
        ("c.md", page("C", &["keybindings.text"])),
    ]);
    let filled = fill(KEYS, &pages, &[]).unwrap();
    let body = |name: &str| {
        let (_, body) = filled[name].split_once(" -->\n\n").unwrap();
        body.replace("\n<!-- /settings -->\n", "")
    };
    assert_eq!(
        body("a.md"),
        "\
| Action | What it does |
| --- | --- |
| `close-window` | Close the window. |
| `pin on\\|off` | Pin it: `on`: always. |
"
    );
    assert_eq!(
        body("b.md"),
        "\
In `[keybindings]`:

Windows:

| Keys | Action | Name in the config |
| --- | --- | --- |
| `Mod+Q` | Close the window | `close-window` |

It asks the app.
"
    );
    assert_eq!(
        body("c.md"),
        "\
In `[keybindings]`:

How to write one.

**Example: pin**

```toml
\"mod+p\" = \"pin on\"
```
"
    );
}

#[test]
fn a_part_on_no_page_or_on_two_is_named() {
    let pages = pages(&[
        (
            "a.md",
            page("A", &["keybindings.text, keybindings.defaults"]),
        ),
        ("b.md", page("B", &["keybindings.defaults"])),
    ]);
    let message = problems(KEYS, &pages);
    assert!(
        message.contains("[keybindings] window-actions is on no page"),
        "{message}"
    );
    assert!(
        message.contains("[keybindings] defaults is named more than once: a.md, b.md"),
        "{message}"
    );
    assert!(!message.contains("[keybindings] text"), "{message}");
}

#[test]
fn a_list_in_the_description_of_a_setting_stays_there() {
    let list =
        "# # Modes:\n# #   \"a\" — the first\n# #   `b`, c — any\n# #          other. Really.\n";
    let bullets = "Modes:\n\n- `\"a\"`: the first.\n- `b`, c: any other. Really.\n";
    for reference in [
        format!("[x]\n{list}# mode = 1\n"),
        format!("[x]\n# mode = 1\n{list}"),
    ] {
        let pages = pages(&[("a.md", page("A", &["x.mode"]))]);
        let a = &fill(&reference, &pages, &[]).unwrap()["a.md"];
        assert!(a.contains(bullets), "{a}");
    }
}

#[test]
fn two_things_in_a_section_cannot_have_one_name() {
    for (reference, expected) in [
        (
            "[x]\n# # Gap:\n# #   a — b\n\n# gap = 1\n",
            "[x] the list `Gap:` and the setting `gap` have the same name",
        ),
        (
            "[x]\n# # Supported fields:\n# #   gap — b\n# #\n# # Gap:\n# #   a — b\n",
            "[x] the field `gap` and the list `Gap:` have the same name",
        ),
        (
            "[x]\n# # Types (2):\n# #   a — b\n# #\n# # Types, more:\n# #   a — b\n",
            "[x] the list `Types (2):` and the list `Types, more:` have the same name",
        ),
        (
            "[x]\n# # Defaults:\n# #   a — b\n",
            "[x] the part `defaults` and the list `Defaults:` have the same name",
        ),
        (
            "[x]\n# # Text:\n# #   a — b\n",
            "[x] the part `text` and the list `Text:` have the same name",
        ),
    ] {
        let panic = std::panic::catch_unwind(|| parse(reference)).err().unwrap();
        let message = panic.downcast_ref::<String>().unwrap();
        assert!(message.contains(expected), "{message}");
    }
}

#[test]
fn a_line_of_no_known_form_is_named() {
    for line in ["gap = 12.0", "#gap = 12.0", "  # wraps nothing"] {
        for (reference, number) in [
            (format!("# # Intro.\n{line}\n"), 2),
            (format!("[x]\n# # Text.\n\n{line}\n"), 4),
        ] {
            let panic = std::panic::catch_unwind(|| parse(&reference))
                .err()
                .unwrap();
            let message = panic.downcast_ref::<String>().unwrap();
            let expected = format!("line {number} of the reference has no known form: {line:?}");
            assert_eq!(*message, expected);
        }
    }
}

/// A combo, its action and its note.
type Row<'a> = (&'a str, &'a str, &'a str);

fn binding_lines(rows: &[Row]) -> String {
    rows.iter()
        .map(|(combo, action, note)| format!("# \"{combo}\" = \"{action}\"  # {note}\n"))
        .collect()
}

/// The paragraphs and table rows that a page shows for a section of these lines.
fn shown(section: &str, lines: &str) -> Vec<String> {
    let reference = format!("[{section}]\n{lines}");
    let pages = pages(&[("a.md", page("A", &[section]))]);
    let a = &fill(&reference, &pages, &[]).unwrap()["a.md"];
    let (_, body) = a.split_once("`:\n\n").unwrap();
    body.lines()
        .filter(|line| !line.is_empty() && !line.starts_with("| ---") && !line.starts_with("<!--"))
        .map(String::from)
        .collect()
}

#[test]
fn prose_above_a_binding_starts_a_new_table() {
    let groups = r##"# # Windows:
# "mod+q" = "close-window"  # close

# "mod+f" = "fullscreen"    # fullscreen
# # View:
# "mod+a" = "home-toggle"   # go home
"##;
    let expected = [
        "Windows:",
        "| Keys | Action | Name in the config |",
        "| `Mod+Q` | Close | `close-window` |",
        "| `Mod+F` | Fullscreen | `fullscreen` |",
        "View:",
        "| Keys | Action | Name in the config |",
        "| `Mod+A` | Go home | `home-toggle` |",
    ];
    assert_eq!(shown("keybindings", groups), expected);
    let spaced = groups.replace("# # View:", "\n# # View:");
    assert_eq!(shown("keybindings", &spaced), expected);
}

#[test]
fn the_combo_is_written_as_people_say_it() {
    for (section, combo, expected) in [
        ("keybindings", "mod+shift+q", "`Mod+Shift+Q`"),
        ("keybindings", "mod+ctrl+return", "`Mod+Ctrl+Return`"),
        ("keybindings", "alt+tab", "`Alt+Tab`"),
        ("keybindings", "super+equal", "`Super+=`"),
        ("keybindings", "mod3+minus", "`Mod3+-`"),
        ("keybindings", "XF86AudioMute", "`XF86AudioMute`"),
        (
            "mouse.on-window",
            "alt+shift+left",
            "`Alt+Shift` + left button",
        ),
        ("mouse.on-window", "back", "Back button"),
        ("mouse.on-canvas", "trackpad-scroll", "2-finger scroll"),
        ("mouse.anywhere", "mod+wheel-scroll", "`Mod` + wheel"),
        ("mouse.anywhere", "mod+wheel-up", "`Mod` + wheel up"),
        (
            "gestures.on-window",
            "alt+3-finger-swipe",
            "`Alt` + 3-finger swipe",
        ),
        (
            "touch.anywhere",
            "3-finger-doubletap-swipe",
            "3-finger doubletap swipe",
        ),
    ] {
        let rows = shown(
            section,
            &binding_lines(&[(combo, "x | y", "do it. Really.")]),
        );
        assert_eq!(
            rows[1],
            format!("| {expected} | Do it. Really | `x \\| y` |")
        );
    }
    for (section, first) in [
        ("mouse.on-canvas", "Button"),
        ("gestures.on-canvas", "Gesture"),
        ("touch.anywhere", "Gesture"),
    ] {
        let rows = shown(section, &binding_lines(&[("x", "y", "z")]));
        assert_eq!(
            rows[0],
            format!("| {first} | Action | Name in the config |")
        );
    }
}

#[test]
fn bindings_that_differ_in_a_direction_or_a_digit_are_one_row() {
    let rows = |rows: &[Row]| shown("keybindings", &binding_lines(rows)).split_off(1);
    let arrows = [
        ("mod+up", "go up", ""),
        ("mod+left", "go left", "go that way"),
        ("mod+down", "go down", ""),
        ("mod+right", "go right", "go that way"),
    ];
    assert_eq!(
        rows(&arrows),
        ["| `Mod` + arrow | Go that way | `go <dir>` |"]
    );
    let bare = arrows.map(|(combo, action, note)| (&combo[4..], action, note));
    assert_eq!(rows(&bare), ["| Arrow | Go that way | `go <dir>` |"]);

    let digits = [
        ("mod+1", "go 1", "go to 1 to 3"),
        ("mod+2", "go 2", ""),
        ("mod+3", "go 3", ""),
        ("mod+5", "go 5", "go to 5"),
    ];
    assert_eq!(
        rows(&digits),
        [
            "| `Mod+1` to `Mod+3` | Go to 1 to 3 | `go 1` to `3` |",
            "| `Mod+5` | Go to 5 | `go 5` |",
        ]
    );
}

#[test]
fn bindings_that_differ_in_more_stay_rows_of_their_own() {
    let cases: [(&str, &[Row]); 6] = [
        (
            "three directions",
            &[
                ("up", "go up", "a"),
                ("down", "go down", "a"),
                ("left", "go left", "a"),
            ],
        ),
        ("another note", &[("1", "go 1", "a"), ("2", "go 2", "b")]),
        (
            "another action",
            &[("1", "go 1", "a"), ("2", "save 2", "a")],
        ),
        (
            "other modifiers",
            &[("mod+1", "go 1", "a"), ("alt+2", "go 2", "a")],
        ),
        (
            "another digit in the action",
            &[("1", "go 2", "a"), ("2", "go 3", "a")],
        ),
        (
            "a digit left out",
            &[("1", "go 1", "a"), ("3", "go 3", "a")],
        ),
    ];
    for (case, bindings) in cases {
        let rows = shown("keybindings", &binding_lines(bindings)).split_off(1);
        assert_eq!(rows.len(), bindings.len(), "{case}: {rows:?}");
    }
}

#[test]
fn a_binding_without_a_description_is_named() {
    let reference = r##"
[keybindings]
# "mod+q" = "quit"
# "mod+1" = "go 1"
# "mod+2" = "go 2"
# "mod+3" = "go 3"  # the third

[navigation.bookmarks]
# "1" = [0, 0]
"##;
    let pages = pages(&[("a.md", page("A", &["keybindings", "navigation.bookmarks"]))]);
    assert_eq!(
        problems(reference, &pages),
        "[keybindings] mod+q has no description"
    );
}

#[test]
fn a_text_told_in_other_words_needs_no_marker_and_gets_a_link() {
    let told = [
        ("keybindings.text", "b.md"),
        ("keybindings.window-actions", "b.md"),
    ];
    let pages = pages(&[
        ("a.md", page("A", &["keybindings.defaults"])),
        ("b.md", "# Told\n\nBy hand.\n".into()),
    ]);
    let filled = fill(KEYS, &pages, &told).unwrap();
    assert!(
        filled["config.md"].contains("## `[keybindings]`\n\nSee [A](a.md#a), [Told](b.md).\n"),
        "{}",
        filled["config.md"]
    );
}

#[test]
fn wrong_entries_of_retold_are_reported() {
    let pages = pages(&[("a.md", everything())]);
    for (entry, expected) in [
        (
            ("snap.text", "a.md"),
            "[snap] text is named on a.md, but RETOLD says that a.md tells it in its own words",
        ),
        (
            ("snap.defaults", "a.md"),
            "RETOLD: `snap.defaults` is no text of the reference",
        ),
        (
            ("snap.gap", "a.md"),
            "RETOLD: `snap.gap` is no text of the reference",
        ),
        (("env", "gone.md"), "RETOLD: gone.md, for `env`, is no page"),
    ] {
        let message = fill(SMALL, &pages, &[entry]).unwrap_err().join("\n");
        assert!(message.contains(expected), "{message}");
    }
}

#[test]
fn the_settings_page_links_every_page_with_text_of_a_section_once() {
    let with_settings = pages(&[
        (
            "a.md",
            page("A", &["general", "snap.enabled, snap.gap", "zoom", "env"]),
        ),
        ("b.md", format!("# B\n\n## Snap\n\n{}", block("snap.text"))),
    ]);
    let config = &fill(SMALL, &with_settings, &[]).unwrap()["config.md"];
    assert!(
        config.contains("| `12.0` |\n\nSee [B](b.md#snap).\n"),
        "{config}"
    );

    let parts = format!(
        "# A\n\n## One\n\n{}\n## Two\n\n{}",
        block("keybindings.text"),
        block("keybindings.window-actions")
    );
    let text_alone = pages(&[
        ("a.md", parts),
        ("b.md", page("B", &["keybindings.defaults"])),
    ]);
    let config = &fill(KEYS, &text_alone, &[]).unwrap()["config.md"];
    assert!(
        config.contains("\n\nSee [A](a.md#one), [B](b.md#b).\n"),
        "{config}"
    );
}

/// A block of a page that is filled: the items of one section, in order.
struct Block {
    open: usize,
    close: usize,
    names: Vec<String>,
    section: usize,
    items: Vec<usize>,
}

impl Block {
    /// The block of the page that lists every setting.
    fn all(&self) -> bool {
        self.names == ["all"]
    }
}

/// Text of the reference that a page tells in its own words, with the checksum of the
/// text that the page was last compared with.
const RETOLD: &[(&str, &str, u32)] = &[
    ("session.text", "session.md", 0xa648b619),
    ("navigation.edge_pan.text", "navigation.md", 0x6807a5dc),
    ("background.text", "background.md", 0x2ca2212b),
    ("keybindings.text", "bindings.md", 0x8a5b27f4),
    ("mouse.text", "bindings.md", 0x28e7eddc),
    ("mouse.anywhere.text", "bindings.md", 0x5385701b),
    ("gestures.text", "bindings.md", 0xf3e7bb38),
    ("gestures.on-window.text", "bindings.md", 0x59c371b0),
    ("gestures.anywhere.text", "bindings.md", 0x84ebce6b),
    ("touch.text", "bindings.md", 0x0c3416c3),
    ("touch.anywhere.text", "bindings.md", 0xf4edbb33),
    ("outputs.text", "monitors.md", 0xe67b8a4f),
    ("window_rules.text", "window-rules.md", 0x12f6467c),
    ("layer_rules.text", "layer-rules.md", 0x4b9d28c3),
];

/// 32-bit FNV-1a: std promises no stable hash.
fn checksum(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

/// Returns the pages with every block filled, or every problem found.
fn fill(reference: &str, pages: &Pages, retold: &[(&str, &str)]) -> Result<Pages, Vec<String>> {
    let sections = parse(reference);
    let mut problems = Vec::new();
    let mut blocks: BTreeMap<&String, Vec<Block>> = BTreeMap::new();
    let mut claims: BTreeMap<(usize, &str), Vec<&str>> = BTreeMap::new();
    for (page, text) in pages {
        let mut found = find_blocks(page, text, &mut problems);
        for block in found.iter_mut().filter(|block| !block.all()) {
            for name in &block.names {
                let opened = (!block.items.is_empty()).then_some(block.section);
                let Some((section, items)) = resolve(&sections, name, opened) else {
                    problems.push(format!(
                        "{page}: `{name}` in a settings marker is no section, setting, field or part"
                    ));
                    continue;
                };
                if opened.is_some_and(|opened| opened != section) {
                    problems.push(format!(
                        "{page}: a settings marker names two sections, {} and {}: use a block for each",
                        sections[block.section].id, sections[section].id
                    ));
                    break;
                }
                for unit in units(&sections[section], &items) {
                    claims.entry((section, unit)).or_default().push(page);
                }
                block.section = section;
                block.items.extend(items);
            }
        }
        blocks.insert(page, found);
    }

    let mut told: BTreeMap<(usize, &str), &str> = BTreeMap::new();
    for &(name, page) in retold {
        match resolve(&sections, name, None) {
            Some((s, items)) if items.iter().all(|&i| sections[s].items[i].is_text()) => {
                for unit in units(&sections[s], &items) {
                    told.insert((s, unit), page);
                }
            }
            _ => problems.push(format!("RETOLD: `{name}` is no text of the reference")),
        }
        if !pages.contains_key(page) {
            problems.push(format!("RETOLD: {page}, for `{name}`, is no page"));
        }
    }

    let all: Vec<&String> = blocks
        .iter()
        .flat_map(|(page, found)| found.iter().filter(|b| b.all()).map(move |_| *page))
        .collect();
    if all != ["config.md"] {
        problems.push(format!(
            "`<!-- settings: all -->` belongs in config.md, once; found in {all:?}"
        ));
    }
    for (s, section) in sections.iter().enumerate() {
        let every: Vec<usize> = (0..section.items.len()).collect();
        for unit in units(section, &every) {
            let named = claims.get(&(s, unit)).map_or(&[][..], Vec::as_slice);
            let problem = match (told.get(&(s, unit)), named) {
                (None, [_]) | (Some(_), []) => continue,
                (None, []) => "is on no page".to_string(),
                (None, named) => format!("is named more than once: {}", named.join(", ")),
                (Some(page), named) => format!(
                    "is named on {}, but RETOLD says that {page} tells it in its own words",
                    named.join(", ")
                ),
            };
            problems.push(format!("[{}] {unit} {problem}", section.id));
        }
        for combo in &section.undescribed {
            problems.push(format!("[{}] {combo} has no description", section.id));
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }

    let mut filled = Pages::new();
    for (page, text) in pages {
        let bodies = blocks[page]
            .iter()
            .map(|block| match block.all() {
                true => String::new(),
                false => render_block(&sections, block),
            })
            .collect();
        filled.insert(page.clone(), replace_blocks(text, &blocks[page], bodies));
    }

    // Where each item landed, read from the filled pages.
    let mut placed: BTreeMap<(usize, usize), (&String, String)> = BTreeMap::new();
    let mut text_at: BTreeMap<(usize, &str), String> = BTreeMap::new();
    let mut titles: BTreeMap<&str, String> = BTreeMap::new();
    for (page, text) in &filled {
        let headings = headings(text);
        let shown = find_blocks(page, text, &mut Vec::new());
        let generated = shown
            .iter()
            .zip(&blocks[page])
            .filter(|(_, block)| !block.all());
        for (now, block) in generated {
            let own = headings
                .iter()
                .filter(|h| now.open < h.line && h.line < now.close);
            let section = &sections[block.section];
            let keyed: Vec<usize> = (block.items.iter().copied())
                .filter(|&i| !section.items[i].is_text())
                .collect();
            assert_eq!(
                keyed.len(),
                own.clone().count(),
                "{page}: headings and items of a block differ"
            );
            for (item, heading) in keyed.into_iter().zip(own) {
                placed.insert((block.section, item), (page, heading.anchor.clone()));
            }
            if block.items.iter().any(|&i| section.items[i].is_text()) {
                let above = headings
                    .iter()
                    .filter(|h| h.line < now.open)
                    .rfind(|h| !shown.iter().any(|b| b.open <= h.line && h.line <= b.close));
                text_at
                    .entry((block.section, page))
                    .or_insert_with(|| above.map_or(String::new(), |h| h.anchor.clone()));
            }
        }
        let title = (headings.iter().find(|h| h.level == 1)).map_or(page.as_str(), |h| &h.text);
        titles.insert(page, title.to_string());
    }
    for ((section, _), page) in told {
        text_at.entry((section, page)).or_default();
    }

    let all = render_all(&sections, &placed, &text_at, &titles);
    for (page, text) in &mut filled {
        let found = find_blocks(page, text, &mut Vec::new());
        if let Some(block) = found.iter().find(|b| b.all()) {
            *text = replace_blocks(text, [block], vec![all.clone()]);
        }
    }
    Ok(filled)
}

fn find_blocks(page: &str, text: &str, problems: &mut Vec<String>) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut open: Option<(usize, Vec<String>)> = None;
    for (line, marker) in markers(text) {
        let at = line + 1;
        match (marker, open.take()) {
            (Marker::Bad, was) => {
                problems.push(format!(
                    "{page}:{at}: not a marker; write `<!-- settings: a, b -->` or `<!-- /settings -->` alone on a line"
                ));
                open = was;
            }
            (Marker::Open(names), None) => {
                let names: Vec<String> = (names.split(',').map(str::trim))
                    .filter(|name| !name.is_empty())
                    .map(String::from)
                    .collect();
                if names.is_empty() {
                    problems.push(format!("{page}:{at}: a settings marker names nothing"));
                }
                open = Some((line, names));
            }
            (Marker::Open(_), Some((start, names))) => {
                problems.push(format!(
                    "{page}:{at}: a block opens inside the one opened on line {}",
                    start + 1
                ));
                open = Some((start, names));
            }
            (Marker::Close, Some((start, names))) => blocks.push(Block {
                open: start,
                close: line,
                names,
                section: 0,
                items: Vec::new(),
            }),
            (Marker::Close, None) => problems.push(format!(
                "{page}:{at}: a closing marker without an opening one"
            )),
        }
    }
    if let Some((start, _)) = open {
        problems.push(format!(
            "{page}:{}: an opening marker without a closing one",
            start + 1
        ));
    }
    blocks
}

/// The items a name in a marker selects: a section id takes all of its items,
/// `<section>.<name>` one setting, field or part of the text (`general` needs no
/// prefix). `outputs.hot_corners` is a section and a field of another one: it is
/// the field in a marker that `opened` with a name of that other section.
fn resolve(sections: &[Section], name: &str, opened: Option<usize>) -> Option<(usize, Vec<usize>)> {
    let position = |id: &str| sections.iter().position(|s| s.id == id);
    let (id, item) = name.rsplit_once('.').unwrap_or(("general", name));
    let one = position(id).and_then(|s| {
        let items: Vec<usize> = (sections[s].items.iter().enumerate())
            .filter(|(_, i)| i.name == item)
            .map(|(i, _)| i)
            .collect();
        (!items.is_empty()).then_some((s, items))
    });
    match (position(name), one) {
        (Some(_), Some(one)) if opened == Some(one.0) => Some(one),
        (Some(s), _) => Some((s, (0..sections[s].items.len()).collect())),
        (None, one) => one,
    }
}

/// What a page has to show once: each setting, each field and each part of the text.
fn units<'a>(section: &'a Section, items: &[usize]) -> BTreeSet<&'a str> {
    items
        .iter()
        .map(|&i| section.items[i].name.as_str())
        .collect()
}

/// The text of the section comes first, then the label that says where the keys
/// go, then the settings and fields. A section of text alone has its label
/// first; the text of a section with settings, picked alone, has none, and
/// neither do lists: nobody writes their entries below the header.
fn render_block(sections: &[Section], block: &Block) -> String {
    let section = &sections[block.section];
    let (text, keyed): (Vec<usize>, Vec<usize>) =
        (block.items.iter().copied()).partition(|&i| section.items[i].is_text());
    let markdown = |items: &[usize]| -> String {
        items
            .iter()
            .map(|&i| section.items[i].markdown.as_str())
            .collect()
    };
    let only_lists =
        (block.items.iter()).all(|&i| matches!(section.items[i].kind, Kind::List { .. }));
    let mut body = match section.items.iter().all(Item::is_text) {
        true if !only_lists => label(section) + &markdown(&text),
        _ if keyed.is_empty() => markdown(&text),
        _ => markdown(&text) + &label(section) + &markdown(&keyed),
    };
    while body.contains("\n\n\n") {
        body = body.replace("\n\n\n", "\n\n");
    }
    body
}

fn label(section: &Section) -> String {
    match (section.id.as_str(), section.array) {
        ("general", _) => "At the top of the file, before any section:\n\n".to_string(),
        (id, true) => format!("In each `[[{id}]]` entry:\n\n"),
        (id, false) => format!("In `[{id}]`:\n\n"),
    }
}

/// The text with each block's content replaced by its body; the rest stays as it is.
fn replace_blocks<'a>(
    text: &str,
    blocks: impl IntoIterator<Item = &'a Block>,
    bodies: Vec<String>,
) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut out = String::new();
    let mut next = 0;
    for (block, body) in blocks.into_iter().zip(bodies) {
        out.push_str(&lines[next..=block.open].concat());
        out.push('\n');
        out.push_str(&body);
        next = block.close;
    }
    out.push_str(&lines[next..].concat());
    out
}

/// The content of the `all` block: the settings and fields of every section.
fn render_all(
    sections: &[Section],
    placed: &BTreeMap<(usize, usize), (&String, String)>,
    text_at: &BTreeMap<(usize, &str), String>,
    titles: &BTreeMap<&str, String>,
) -> String {
    let mut out = String::new();
    // Links to single settings of this page are out there: the ids of their former headings.
    let mut ids = Numbering::default();
    for (s, section) in sections.iter().enumerate() {
        out.push_str(&format!("## {}\n\n", section.heading));
        let link = |i: usize, key: &str| {
            let (page, anchor) = &placed[&(s, i)];
            format!("[`{}`]({page}#{anchor})", esc_cell(key))
        };
        let mut settings = String::new();
        let mut fields = Vec::new();
        for (i, item) in section.items.iter().enumerate() {
            match &item.kind {
                Kind::Setting { default } => settings.push_str(&format!(
                    "| <a id=\"{}\"></a>{} | `{}` |\n",
                    ids.number(&item.name),
                    link(i, &item.name),
                    esc_cell(default),
                )),
                Kind::Field => fields.push(link(i, &item.name)),
                Kind::List { .. } | Kind::Text => {}
            }
        }
        if !settings.is_empty() {
            out.push_str(&format!(
                "| Setting | Default |\n| --- | --- |\n{settings}\n"
            ));
        }
        if !fields.is_empty() {
            out.push_str(&format!("Fields: {}\n\n", fields.join(", ")));
        }
        let shown_on: BTreeSet<&str> = (0..section.items.len())
            .filter_map(|i| placed.get(&(s, i)))
            .map(|(page, _)| page.as_str())
            .collect();
        let see: Vec<String> = text_at
            .iter()
            .filter(|((of, page), _)| *of == s && !shown_on.contains(page))
            .map(|((_, page), anchor)| match anchor.as_str() {
                "" => format!("[{}]({page})", titles[page]),
                anchor => format!("[{}]({page}#{anchor})", titles[page]),
            })
            .collect();
        if !see.is_empty() {
            out.push_str(&format!("See {}.\n\n", see.join(", ")));
        }
    }
    out
}

struct Item {
    /// The key of a setting or field, or the part that a text belongs to.
    name: String,
    kind: Kind,
    markdown: String,
}

enum Kind {
    Setting {
        default: String,
    },
    /// An entry of a `Supported fields:` list.
    Field,
    /// Any other list that stands on its own, named after its title.
    List {
        title: String,
    },
    /// The parts `text` and `defaults`.
    Text,
}

impl Item {
    fn text(part: &str, markdown: String) -> Item {
        Item {
            name: part.to_string(),
            kind: Kind::Text,
            markdown,
        }
    }

    /// Text of any part, named or not.
    fn is_text(&self) -> bool {
        matches!(self.kind, Kind::List { .. } | Kind::Text)
    }
}

fn markdown(items: Vec<Item>) -> String {
    items.iter().map(|item| item.markdown.as_str()).collect()
}

struct Section {
    /// The TOML path: `input.keyboard`, `general` for the keys before any section.
    id: String,
    heading: String,
    /// An array table, written `[[id]]`.
    array: bool,
    items: Vec<Item>,
    /// The default bindings that say nothing about what they do.
    undescribed: Vec<String>,
}

/// What the prose of a comment block, the lines up to a blank one, belongs to.
#[derive(Clone, Copy, Default, PartialEq)]
enum Owner {
    #[default]
    Section,
    Setting,
    Bindings,
}

/// A default binding. The combo is without its quotes, the note may be empty.
struct Binding {
    combo: String,
    action: String,
    note: String,
}

#[derive(Default)]
struct Parsed {
    sections: Vec<Section>,
    /// The setting or the bindings in the comment block so far.
    owner: Owner,
    /// The rows of a table that is still open.
    bindings: Vec<Binding>,
}

impl Parsed {
    fn start(&mut self, id: &str, heading: String) {
        self.add_bindings();
        self.sections.push(Section {
            id: id.to_string(),
            heading,
            array: false,
            items: Vec::new(),
            undescribed: Vec::new(),
        });
        self.owner = Owner::Section;
    }

    fn section(&mut self) -> &mut Section {
        self.sections
            .last_mut()
            .expect("a section opens before its content")
    }

    fn add(&mut self, item: Item) {
        if item.is_text() && item.markdown.trim().is_empty() {
            return;
        }
        self.add_bindings();
        let owner = self.owner;
        let items = &mut self.section().items;
        match items.last_mut() {
            Some(last)
                if owner == Owner::Setting
                    && item.is_text()
                    && matches!(last.kind, Kind::Setting { .. }) =>
            {
                last.markdown.push_str(&item.markdown)
            }
            _ => items.push(item),
        }
    }

    fn add_prose(&mut self, prose: &mut ProseBuf) {
        for item in prose.take(self.owner) {
            self.add(item);
        }
    }

    fn add_bindings(&mut self) {
        if self.bindings.is_empty() {
            return;
        }
        let bindings = std::mem::take(&mut self.bindings);
        let section = self.section();
        let table = if section.id == "navigation.bookmarks" {
            render_bookmarks(&bindings)
        } else {
            let (table, undescribed) = render_bindings(&bindings, &section.id);
            section.undescribed.extend(undescribed);
            table
        };
        section.items.push(Item::text("defaults", table));
    }
}

/// One unit of accumulated section prose.
enum Prose {
    /// Flowing text — wraps into a paragraph with its neighbours.
    Text(String),
    /// Indented (preformatted) text — rendered verbatim in a code fence.
    Pre(String),
    /// A `# #` soft separator — a paragraph break inside a prose block.
    Break,
}

#[derive(Default)]
struct ProseBuf(Vec<Prose>);

impl ProseBuf {
    fn push_text(&mut self, s: &str) {
        self.0.push(Prose::Text(s.to_string()));
    }
    fn push_pre(&mut self, s: &str) {
        self.0.push(Prose::Pre(s.to_string()));
    }
    fn push_break(&mut self) {
        self.0.push(Prose::Break);
    }
    /// Render the buffered prose and clear it.
    fn take(&mut self, owner: Owner) -> Vec<Item> {
        let items = render_prose(&self.0, owner);
        self.0.clear();
        items
    }
}

fn render_prose(items: &[Prose], owner: Owner) -> Vec<Item> {
    let part = match owner {
        Owner::Bindings => "defaults",
        Owner::Section | Owner::Setting => "text",
    };
    let mut parsed = Vec::new();
    let mut out = String::new();
    let mut para: Vec<&str> = Vec::new();
    let mut pre: Vec<&str> = Vec::new();
    // The title of the list in `pre`, if its entries are not bullets.
    let mut title: Option<&str> = None;
    // A list becomes items of its own, after the text before it.
    let mut flush_pre = |out: &mut String, pre: &mut Vec<&str>, title: &mut Option<&str>| {
        if let Some(title) = title.take() {
            parsed.push(Item::text(part, std::mem::take(out)));
            let entries = parse_definition_list(pre);
            match title {
                "Supported fields" => parsed.extend(entries.iter().map(render_field)),
                _ => parsed.push(render_list(title, &entries)),
            }
        } else if !pre.is_empty() {
            out.push_str(&render_pre_block(pre));
        }
        pre.clear();
    };
    for item in items {
        match item {
            Prose::Text(s) => {
                flush_pre(&mut out, &mut pre, &mut title);
                para.push(s);
            }
            Prose::Pre(s) => {
                if let Some(above) = para.last().and_then(|line| line.strip_suffix(':'))
                    && (above == "Supported fields" || owner == Owner::Section && s.contains(" — "))
                {
                    title = Some(above);
                    para.pop();
                }
                flush_para(&mut out, &mut para);
                pre.push(s);
            }
            Prose::Break => {
                flush_para(&mut out, &mut para);
                flush_pre(&mut out, &mut pre, &mut title);
            }
        }
    }
    flush_para(&mut out, &mut para);
    flush_pre(&mut out, &mut pre, &mut title);
    parsed.push(Item::text(part, out));
    parsed
}

fn flush_para(out: &mut String, para: &mut Vec<&str>) {
    if !para.is_empty() {
        out.push_str(&para.join(" "));
        out.push_str("\n\n");
        para.clear();
    }
}

/// An indented block in the reference is either actual code (commands, GLSL) or
/// a hand-aligned `name — description` list. Code stays monospace in a fence;
/// the lists become markdown bullets. The em-dash separator tells them apart.
fn render_pre_block(lines: &[&str]) -> String {
    let is_list = lines
        .iter()
        .find(|l| !l.trim().is_empty())
        .is_some_and(|l| l.contains(" — "));
    if is_list {
        render_definition_list(lines)
    } else {
        render_code_block(lines)
    }
}

fn render_code_block(lines: &[&str]) -> String {
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(leading_spaces)
        .min()
        .unwrap_or(0);
    let mut out = String::from("```text\n");
    for l in lines {
        out.push_str(l.get(indent..).unwrap_or(""));
        out.push('\n');
    }
    out.push_str("```\n\n");
    out
}

type Line = (String, String);

/// An entry of a list, with the deeper lines that have a name of their own.
type Entry = (Line, Vec<Line>);

fn parse_definition_list(lines: &[&str]) -> Vec<Entry> {
    let base = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(leading_spaces)
        .min()
        .unwrap_or(0);
    // A `name — desc` line starts an entry at the base indent and belongs to the
    // entry above it when deeper; anything else wraps the line above it.
    let mut items: Vec<Entry> = Vec::new();
    for l in lines {
        let text = l.trim();
        if text.is_empty() {
            continue;
        }
        if let Some((name, desc)) = text.split_once(" — ") {
            let line = (name.trim().to_string(), desc.trim().to_string());
            match items.last_mut() {
                Some((_, deeper)) if leading_spaces(l) > base => deeper.push(line),
                _ => items.push((line, Vec::new())),
            }
        } else {
            match items.last_mut() {
                Some((line, deeper)) => {
                    append_wrapped(&mut deeper.last_mut().unwrap_or(line).1, text)
                }
                None => items.push(((String::new(), text.to_string()), Vec::new())),
            }
        }
    }
    items
}

fn render_definition_list(lines: &[&str]) -> String {
    let mut out = String::new();
    for (line, deeper) in &parse_definition_list(lines) {
        out.push_str(&format!("- {}\n", render_line(line)));
        for line in deeper {
            out.push_str(&format!("  - {}\n", render_line(line)));
        }
    }
    out.push('\n');
    out
}

fn render_line((name, desc): &Line) -> String {
    let desc = full_stop(desc);
    match name.as_str() {
        "" => desc,
        name => format!("{}: {desc}", code(name)),
    }
}

/// The name of a list entry in backticks, if it has none of its own.
fn code(name: &str) -> String {
    match name.contains('`') {
        true => name.to_string(),
        false => format!("`{name}`"),
    }
}

fn render_field(((name, desc), deeper): &Entry) -> Item {
    let mut markdown = format!("### `{name}`\n\n{}\n\n", sentence(desc));
    for line in deeper {
        markdown.push_str(&format!("- {}\n", render_line(line)));
    }
    if !deeper.is_empty() {
        markdown.push('\n');
    }
    Item {
        name: name.clone(),
        kind: Kind::Field,
        markdown,
    }
}

/// A list as a table and a part of its own: `Gesture types (2 to 5 fingers)` is
/// `gesture-types`.
fn render_list(title: &str, entries: &[Entry]) -> Item {
    let short = title.split(['(', ',']).next().unwrap_or_default().trim();
    let slug = short
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-");
    let (header, second) = match slug.ends_with("actions") {
        true => ("Action", "What it does"),
        false => (short.strip_suffix('s').unwrap_or(short), "Meaning"),
    };
    let mut markdown = format!("| {} | {second} |\n| --- | --- |\n", esc_cell(header));
    for ((name, desc), deeper) in entries {
        let mut cell = sentence(desc);
        for line in deeper {
            append_wrapped(&mut cell, &render_line(line));
        }
        markdown.push_str(&format!(
            "| {} | {} |\n",
            esc_cell(&code(name)),
            esc_cell(&cell)
        ));
    }
    markdown.push('\n');
    Item {
        name: slug,
        kind: Kind::List {
            title: title.to_string(),
        },
        markdown,
    }
}

fn append_wrapped(target: &mut String, text: &str) {
    if !target.is_empty() {
        target.push(' ');
    }
    target.push_str(text);
}

fn leading_spaces(l: &&str) -> usize {
    l.len() - l.trim_start().len()
}

fn parse(reference: &str) -> Vec<Section> {
    let lines: Vec<&str> = reference.lines().collect();

    // Skip the file's preamble (TOML-template grammar notes) — the docs pages have
    // their own intro. The preamble is `# #` prose; it ends at the first heading,
    // section, or default.
    let mut i = 0;
    while i < lines.len()
        && (lines[i].trim().is_empty()
            || lines[i].starts_with("# #") && !lines[i].starts_with("# ##"))
    {
        i += 1;
    }

    let mut parsed = Parsed::default();
    let mut prose = ProseBuf::default();

    while i < lines.len() {
        let line = lines[i];

        if line.trim().is_empty() {
            // A blank line leaves the comment block: pending prose is standalone.
            parsed.add_prose(&mut prose);
            parsed.owner = Owner::Section;
            i += 1;
            continue;
        }

        // A section header, active (`[x]`) or commented out (`# [x]` — an inert
        // template section whose keys are all defaults, like an explicit-empty
        // escape hatch).
        let header = line.strip_prefix("# ").unwrap_or(line);
        if header.starts_with('[') && header.ends_with(']') {
            parsed.add_prose(&mut prose);
            parsed.start(&header[1..header.len() - 1], format!("`{header}`"));
            i += 1;
            continue;
        }

        // Such a line would be on no page, and nothing else would say so. The default
        // above a continuation line has taken it.
        let Some(rest) = line.strip_prefix("# ") else {
            panic!(
                "line {} of the reference has no known form: {line:?}",
                i + 1
            );
        };

        if !rest.starts_with('#') {
            // `# key = value  # gloss` — a default, plus any continuation lines.
            let (decl, gloss) = gloss_split(rest);
            let (key, value) = split_kv(decl);
            let mut desc = gloss.to_string();
            while i + 1 < lines.len() && is_continuation(lines[i + 1]) {
                let cont = continuation_text(lines[i + 1]);
                if !desc.is_empty() {
                    desc.push(' ');
                }
                desc.push_str(&cont);
                i += 1;
            }
            if is_quoted(key) {
                // A binding row. Prose directly above it starts a new table.
                parsed.owner = Owner::Bindings;
                parsed.add_prose(&mut prose);
                parsed.bindings.push(Binding {
                    combo: strip_quotes(key).to_string(),
                    action: strip_quotes(value).to_string(),
                    note: desc,
                });
            } else {
                // A scalar setting. Prose directly abutting it is its lead-in
                // description (a blank line would have flushed it already).
                let lead = markdown(prose.take(Owner::Setting));
                parsed.add(Item {
                    name: key.to_string(),
                    kind: Kind::Setting {
                        default: value.to_string(),
                    },
                    markdown: render_setting(key, value, &lead, &desc),
                });
                parsed.owner = Owner::Setting;
            }
            i += 1;
            continue;
        }

        // `# #` prose, `# ## heading`, or `# # Example:`.
        let hashes = rest.chars().take_while(|c| *c == '#').count();
        if hashes >= 2 {
            parsed.add_prose(&mut prose);
            let title = rest[hashes..].trim();
            parsed.start(
                if title == "General" { "general" } else { "" },
                title.to_string(),
            );
            i += 1;
            continue;
        }

        let content_raw = &rest[1..];
        let content = content_raw.strip_prefix(' ').unwrap_or(content_raw);

        if let Some(label) = content.strip_prefix("Example:") {
            parsed.add_prose(&mut prose);
            let label = label.trim().to_string();
            let mut body: Vec<String> = Vec::new();
            i += 1;
            while i < lines.len() {
                let bl = lines[i];
                let Some(brest) = bl.strip_prefix("# ") else {
                    break;
                };
                if !brest.starts_with('#') {
                    break;
                }
                let bcontent_raw = &brest[1..];
                let bcontent = bcontent_raw.strip_prefix(' ').unwrap_or(bcontent_raw);
                if bcontent.starts_with("Example:") {
                    break;
                }
                body.push(bcontent.to_string());
                i += 1;
            }
            while body.first().is_some_and(String::is_empty) {
                body.remove(0);
            }
            while body.last().is_some_and(String::is_empty) {
                body.pop();
            }
            // A section with no `[header]` is named by the table its first example opens.
            let section = parsed.section();
            if section.id.is_empty()
                && let Some(opened) = body.first().and_then(|l| l.strip_prefix('['))
                && let Some((name, _)) = opened.trim_start_matches('[').split_once(']')
            {
                section.id = name.to_string();
                section.array = opened.starts_with('[');
            }
            parsed.add(Item::text("text", render_example(&label, &body)));
            continue;
        }

        if content.is_empty() {
            prose.push_break();
        } else if content.starts_with(' ') {
            prose.push_pre(content);
        } else {
            prose.push_text(content);
        }
        i += 1;
    }

    parsed.add_prose(&mut prose);
    parsed.add_bindings();
    for section in &parsed.sections {
        assert!(
            !section.id.is_empty(),
            "the section `# ## {}` has no example that starts with `[[name]]` or `[name]`, so it has no id",
            section.heading
        );
        check_names(section);
    }
    parsed.sections
}

/// Every name in a section stands for one thing, so that a marker can name it.
fn check_names(section: &Section) {
    let part = |name| (name, format!("the part `{name}`"));
    let mut taken = BTreeMap::from([part("text"), part("defaults")]);
    for Item { name, kind, .. } in &section.items {
        let what = match kind {
            Kind::Setting { .. } => format!("the setting `{name}`"),
            Kind::Field => format!("the field `{name}`"),
            Kind::List { title } => format!("the list `{title}:`"),
            Kind::Text => continue,
        };
        if let Some(other) = taken.get(name.as_str()) {
            panic!(
                "[{}] {other} and {what} have the same name, `{name}`",
                section.id
            );
        }
        taken.insert(name, what);
    }
}

fn render_bookmarks(bookmarks: &[Binding]) -> String {
    let mut out = String::from("| Name | Position |\n| --- | --- |\n");
    for Binding {
        combo: name,
        action: position,
        ..
    } in bookmarks
    {
        out.push_str(&format!(
            "| `{}` | `{}` |\n",
            esc_cell(name),
            esc_cell(position),
        ));
    }
    out.push('\n');
    out
}

/// The table of a group of bindings, and the combos of the rows without a note.
fn render_bindings(bindings: &[Binding], section: &str) -> (String, Vec<String>) {
    let (header, pressed): (&str, fn(&str) -> String) = match section.split('.').next() {
        Some("keybindings") => ("Keys", keys),
        Some("mouse") => ("Button", button_or_gesture),
        _ => ("Gesture", button_or_gesture),
    };
    let mut out = format!("| {header} | Action | Name in the config |\n| --- | --- | --- |\n");
    let mut undescribed = Vec::new();
    let mut rest = bindings;
    while let Some(first) = rest.first() {
        let (count, combo, action) = next_row(rest, pressed);
        let (row, after) = rest.split_at(count);
        match row.iter().find(|binding| !binding.note.is_empty()) {
            Some(Binding { note, .. }) => {
                let note = capital(note);
                let note = note.strip_suffix('.').unwrap_or(&note);
                out.push_str(&format!(
                    "| {} | {} | {} |\n",
                    esc_cell(&combo),
                    esc_cell(note),
                    esc_cell(&action),
                ));
            }
            None => undescribed.push(first.combo.clone()),
        }
        rest = after;
    }
    out.push('\n');
    (out, undescribed)
}

/// How many of the bindings the next row of the table stands for, and its cells for
/// their combos and actions. Those of the four arrow keys share a row, and so do
/// those whose digit goes up by one.
fn next_row(bindings: &[Binding], pressed: fn(&str) -> String) -> (usize, String, String) {
    let first = &bindings[0];
    let (combo, whole) = (pressed(&first.combo), format!("`{}`", first.action));
    let Some((modifiers, action, _)) = split_last(first) else {
        return (1, combo, whole);
    };
    let mut note = "";
    let last: Vec<&str> = bindings
        .iter()
        .map_while(|binding| {
            if note.is_empty() {
                note = &binding.note;
            }
            let (m, a, last) = split_last(binding)?;
            let same_note = binding.note.is_empty() || binding.note == note;
            ((m, a) == (modifiers, action) && same_note).then_some(last)
        })
        .collect();
    let directions: BTreeSet<&str> = last.iter().take(4).copied().collect();
    if directions == BTreeSet::from(["up", "down", "left", "right"]) {
        let combo = with_modifiers(modifiers, "arrow");
        return (4, combo, format!("`{action} <dir>`"));
    }
    let digit = |s: &str| s.parse::<u8>().ok().filter(|_| s.len() == 1);
    let more = last
        .windows(2)
        .take_while(|two| digit(two[0]).is_some_and(|d| digit(two[1]) == Some(d + 1)))
        .count();
    if more == 0 {
        return (1, combo, whole);
    }
    let combo = format!("{combo} to {}", pressed(&bindings[more].combo));
    (more + 1, combo, format!("{whole} to `{}`", last[more]))
}

/// `mod+shift+up` = `move-to-snap up` as `mod+shift`, `move-to-snap` and `up`.
fn split_last(binding: &Binding) -> Option<(&str, &str, &str)> {
    let (modifiers, key) = binding
        .combo
        .rsplit_once('+')
        .unwrap_or(("", &binding.combo));
    let (action, argument) = binding.action.rsplit_once(' ')?;
    (key == argument).then_some((modifiers, action, key))
}

fn keys(combo: &str) -> String {
    let names: Vec<String> = combo
        .split('+')
        .map(|key| match key {
            "equal" => "=".to_string(),
            "minus" => "-".to_string(),
            "mod" | "alt" | "ctrl" | "shift" | "super" | "mod3" | "return" | "tab" => {
                key[..1].to_uppercase() + &key[1..]
            }
            _ if key.len() == 1 => key.to_uppercase(),
            _ => key.to_string(),
        })
        .collect();
    format!("`{}`", names.join("+"))
}

/// A combo that ends in a mouse button, a wheel or a gesture.
fn button_or_gesture(combo: &str) -> String {
    let (modifiers, trigger) = combo.rsplit_once('+').unwrap_or(("", combo));
    let trigger = match trigger {
        "left" | "right" | "middle" | "back" | "forward" => format!("{trigger} button"),
        "trackpad-scroll" => "2-finger scroll".to_string(),
        "wheel-scroll" => "wheel".to_string(),
        _ => trigger.replace('-', " ").replace(" finger ", "-finger "),
    };
    with_modifiers(modifiers, &trigger)
}

fn with_modifiers(modifiers: &str, trigger: &str) -> String {
    match modifiers {
        "" => capital(trigger),
        modifiers => format!("{} + {trigger}", keys(modifiers)),
    }
}

fn render_setting(key: &str, value: &str, lead: &str, desc: &str) -> String {
    let mut out = format!("### `{key}`\n\nDefault: `{value}`\n\n");
    if !lead.trim().is_empty() {
        out.push_str(lead);
    }
    if !desc.is_empty() {
        out.push_str(&sentence(desc));
        out.push_str("\n\n");
    }
    out
}

/// A note of the reference as a sentence.
fn sentence(note: &str) -> String {
    full_stop(&capital(note))
}

/// The note with a capital first, unless it starts with a value, a name or a unit.
fn capital(note: &str) -> String {
    const AS_WRITTEN: &[&str] = &["true", "false", "driftwm", "xwayland", "px", "mm", "ms"];
    let word = note
        .split([' ', ',', ':', ';', '-', '/'])
        .next()
        .unwrap_or("");
    let mut out = note.to_string();
    if word.chars().all(|c| c.is_ascii_lowercase()) && !AS_WRITTEN.contains(&word) {
        out[..word.len().min(1)].make_ascii_uppercase();
    }
    out
}

fn full_stop(note: &str) -> String {
    match note.ends_with(['.', ':']) {
        true => note.to_string(),
        false => format!("{note}."),
    }
}

fn render_example(label: &str, body: &[String]) -> String {
    let mut out = if label.is_empty() {
        String::from("**Example:**\n\n")
    } else {
        format!("**Example: {label}**\n\n")
    };
    out.push_str("```toml\n");
    out.push_str(&body.join("\n"));
    out.push_str("\n```\n\n");
    out
}
/// Split a `key = value  # gloss` declaration at the comment `#`, ignoring any
/// `#` inside a double-quoted string (e.g. a `"#303030"` hex colour).
fn gloss_split(decl: &str) -> (&str, &str) {
    let mut in_str = false;
    let mut escaped = false;
    for (idx, c) in decl.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if in_str => escaped = true,
            '"' => in_str = !in_str,
            '#' if !in_str => return (decl[..idx].trim_end(), decl[idx + 1..].trim()),
            _ => {}
        }
    }
    (decl.trim_end(), "")
}

fn split_kv(decl: &str) -> (&str, &str) {
    match decl.split_once('=') {
        Some((k, v)) => (k.trim(), v.trim()),
        None => (decl.trim(), ""),
    }
}

fn is_quoted(s: &str) -> bool {
    s.starts_with('"')
}

fn strip_quotes(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s)
}

fn is_continuation(line: &str) -> bool {
    line.starts_with(char::is_whitespace) && line.trim_start().starts_with('#')
}

fn continuation_text(line: &str) -> String {
    line.trim_start()
        .strip_prefix('#')
        .unwrap_or("")
        .trim()
        .to_string()
}

fn esc_cell(s: &str) -> String {
    s.replace('|', "\\|")
}
