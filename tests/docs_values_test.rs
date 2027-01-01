//! The values the reference and the pages list, against the code behind them.
//!
//! - Action arguments: each placeholder of the action list in
//!   `config.reference.toml` (`<dir>`, `<mode>`, `on|off|toggle`, ...) has a row in
//!   `placeholders()`, and every name it stands for is accepted by the actions that
//!   take it. Which actions take four directions and which eight is read from the
//!   text of the reference and of `docs/actions.md`.
//! - Settings and rule fields with listed values: every variant of the enum
//!   behind the key is in the key's reference text and loads without a warning,
//!   and where the reference writes a definition list, every item of it is a
//!   variant. A key whose reference text has a list of values has a row, or an
//!   entry with its reason in `SKIPPED_LISTS`; so does one that states a limit.
//! - Clamps the reference states ("up to 1000", "from 1 to 8"): the number in the
//!   text is the number the loader clamps to.
//! - Every `key = value` span in the prose of the pages loads in a table that has
//!   the key.
//! - The actions `docs/actions.md` says do not end fullscreen are those whose
//!   `ends_fullscreen()` is false.
//!
//! Not claimed: aliases. A parser that accepts a second spelling of a variant
//! (`previous`, `fit-window`, upper case) is not seen here.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use driftwm::canvas::PinEdge;
use driftwm::config::{
    ACTION_NAMES, AccelProfile, Action, BackgroundKind, CanvasSize, Config, ConfinePointer,
    DecorationMode, Direction, FocusPlacement, FontWeight, GpuScope, LayoutSwitch, ModKey,
    OutputMode, OutputPosition, PassKeys, PassList, PassMouse, PinnedToScreen, RenderGpu,
    RestoreWindows, TitleAlign, TrackpadState, WidgetKind, WindowPlacement, ZoomMin, parse_action,
    parse_mouse_action,
};
use regex::Regex;
use smithay::utils::Transform;

mod docs_common;
use docs_common::{
    REFERENCE, collapsed, generated_blocks, inline_spans, names, prose, read, readme_and_docs,
    repo, table_rows,
};

/// A part of the reference that tells of one key: the comment above a setting
/// and the one after its value, or a field of a list of supported fields.
#[derive(Clone)]
struct Block {
    /// The line of the setting or of the field, from 1.
    line: usize,
    /// The `[table]` the setting is under, "" before the first one.
    section: String,
    /// The comment as one line of text: not the default of a setting.
    text: String,
    /// The labels of a definition list in it, without quotes.
    labels: Vec<String>,
    /// The comment lists values in a form that is no definition list: `"a": text`
    /// or `"a", "b" or "c"`.
    inline_list: bool,
}

/// Where the reference tells of a key.
#[derive(Clone, Copy)]
enum Form {
    /// A default `key = value` line in this section ("" for the top).
    Setting(&'static str),
    /// A field in the list of supported fields under the heading line given
    /// first; a loaded config puts the second string before the field.
    Field(&'static str, &'static str),
}

const RULE_ENTRY: &str = "[[window_rules]]\napp_id = \"x\"\n";
const LAYER_RULE_ENTRY: &str = "[[layer_rules]]\nnamespace = \"x\"\n";
const OUTPUT_ENTRY: &str = "[[outputs]]\nname = \"X\"\n";
const RULES: Form = Form::Field("# ## Window rules", RULE_ENTRY);
const LAYER_RULES: Form = Form::Field("# ## Layer rules", LAYER_RULE_ENTRY);
const OUTPUTS: Form = Form::Field("# ## Outputs", OUTPUT_ENTRY);

fn flat(lines: &[&str]) -> String {
    let text: Vec<&str> = lines
        .iter()
        .map(|line| line.trim_start_matches(['#', ' ']))
        .collect();
    let default = Regex::new(r"\(default: [^)]*\)").unwrap();
    // A default is not a value the text names.
    default
        .replace_all(&collapsed(&text.join(" ")), "")
        .into_owned()
}

/// Whether the text lists values in a line of prose: `"a": text` or
/// `"a", "b" or "c"`.
fn inline_list(text: &str) -> bool {
    let colon = Regex::new(r#""[a-z_0-9-]+": "#).unwrap();
    let list = Regex::new(r#""[a-z_0-9-]+"(?:, "[a-z_0-9-]+")*,? or "[a-z_0-9-]+""#).unwrap();
    colon.is_match(text) || list.is_match(text)
}

/// The items of a definition list among the lines: `# #   "label" — text`.
fn labels(lines: &[&str]) -> Vec<String> {
    let label = Regex::new(r#"^# #\s+("[^"]+"|\[[^\]]*\]|[^\s"`]+)\s+— "#).unwrap();
    lines
        .iter()
        .filter_map(|line| label.captures(line))
        .map(|c| c[1].trim_matches('"').to_string())
        .collect()
}

fn setting_id(section: &str, key: &str) -> String {
    match section {
        "" => key.to_string(),
        section => format!("{section}.{key}"),
    }
}

fn id(key: &str, form: Form) -> String {
    match form {
        Form::Setting(section) => setting_id(section, key),
        Form::Field(heading, _) => format!("{heading}:{key}"),
    }
}

/// Every setting and every field of the reference with its block, by id.
fn all_blocks() -> &'static [(String, Block)] {
    static BLOCKS: LazyLock<Vec<(String, Block)>> = LazyLock::new(read_blocks);
    &BLOCKS
}

fn read_blocks() -> Vec<(String, Block)> {
    let lines: Vec<&str> = REFERENCE.lines().collect();
    let setting = Regex::new(r"^(?:# )?([a-z_0-9]+)\s*= ").unwrap();
    let header = Regex::new(r"^\[([^\]]+)\]$").unwrap();
    let field = Regex::new(r"^# #   ([a-z_]+)\s+— ").unwrap();
    let (mut section, mut heading, mut in_fields) = (String::new(), String::new(), false);
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some(c) = header.captures(line) {
            section = c[1].to_string();
            heading = format!("[{section}]");
        }
        if line.starts_with("# ## ") {
            heading = line.to_string();
        }
        if *line == "# # Supported fields:" {
            in_fields = true;
        } else if !line.starts_with("# #")
            || line.starts_with("# # ") && !line[4..].starts_with(' ')
        {
            in_fields = false;
        }
        if let Some(c) = setting.captures(line) {
            let mut from = i;
            while from > 0 && lines[from - 1].starts_with("# #") {
                from -= 1;
            }
            let mut to = i + 1;
            while to < lines.len() && lines[to].starts_with(' ') {
                to += 1;
            }
            // The default stands before the first ` # `; the rest is comment.
            let own = line.trim_start_matches("# ");
            let trailing = own.find(" # ").map_or("", |at| &own[at + 3..]);
            let mut text = lines[from..i].to_vec();
            text.push(trailing);
            text.extend(&lines[i + 1..to]);
            found.push((
                setting_id(&section, &c[1]),
                Block {
                    line: i + 1,
                    section: section.clone(),
                    text: flat(&text),
                    labels: labels(&lines[from..i]),
                    inline_list: inline_list(&flat(&text)),
                },
            ));
        } else if let (true, Some(c)) = (in_fields, field.captures(line)) {
            let mut to = i + 1;
            while to < lines.len() && lines[to].starts_with("# #    ") {
                to += 1;
            }
            found.push((
                format!("{heading}:{}", &c[1]),
                Block {
                    line: i + 1,
                    section: String::new(),
                    text: flat(&lines[i..to]),
                    labels: labels(&lines[i + 1..to]),
                    inline_list: inline_list(&flat(&lines[i..to])),
                },
            ));
        }
    }
    found
}

fn block(key: &str, form: Form) -> Block {
    let wanted = id(key, form);
    all_blocks()
        .iter()
        .find(|(id, _)| *id == wanted)
        .map(|(_, block)| block.clone())
        .unwrap_or_else(|| {
            panic!(
                "config.reference.toml has no `{key}` as {form}: correct the row of \
                 tests/docs_values_test.rs",
                form = match form {
                    Form::Setting(section) => format!("a setting in [{section}]"),
                    Form::Field(heading, _) => format!("a field under `{heading}`"),
                }
            )
        })
}

/// Whether `name` stands in the text as a word of its own: `90` is not in
/// `flipped-90`, `center` is not in `centered`.
fn mentions(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    text.match_indices(name).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + name.len()..].chars().next();
        !before.is_some_and(word) && !after.is_some_and(word)
    })
}

fn load(toml: &str) -> Result<Config, String> {
    match Config::from_toml_collect(toml) {
        Ok((config, warnings)) if warnings.is_empty() => Ok(config),
        Ok((_, warnings)) => Err(format!("warns {warnings:?}")),
        Err(e) => Err(format!("is refused: {e}")),
    }
}

/// How a value is written in TOML, from the name the reference gives it.
fn quoted(name: &str) -> String {
    format!("\"{name}\"")
}

/// For a name that is the TOML literal itself: `true`, `"movable"`.
fn raw(name: &str) -> String {
    name.to_string()
}

fn canvas_literal(name: &str) -> String {
    match name.starts_with('[') {
        true => "[1000, 1000]".to_string(),
        false => quoted(name),
    }
}

fn position_literal(name: &str) -> String {
    match name.starts_with('[') {
        true => "[10, 20]".to_string(),
        false => quoted(name),
    }
}

fn number_literal(name: &str) -> String {
    match name {
        "number" => "0.25".to_string(),
        name => quoted(name),
    }
}

fn plain(key: &str, _name: &str, literal: &str) -> String {
    format!("{key} = {literal}\n")
}

/// A background that reads a file needs the path beside its type.
fn background(key: &str, name: &str, literal: &str) -> String {
    match name {
        "shader" | "tile" | "wallpaper" => format!("{key} = {literal}\npath = \"x\"\n"),
        _ => plain(key, name, literal),
    }
}

fn toml_for(block: &Block, form: Form, body: &str) -> String {
    match form {
        Form::Setting("") => body.to_string(),
        Form::Setting(_) => format!("[{}]\n{body}", block.section),
        Form::Field(_, prefix) => format!("{prefix}{body}"),
    }
}

/// A key with listed values. `names` are what the reference writes for each
/// variant; `read` gives the value a loaded config holds for the key.
struct Row<T: 'static> {
    key: &'static str,
    form: Form,
    names: (Vec<&'static str>, fn(&T) -> &'static str),
    literal: fn(&str) -> String,
    body: fn(&str, &str, &str) -> String,
    /// Variants the text says the key does not take: they warn instead.
    refused: &'static [&'static str],
    read: fn(&Config) -> Option<T>,
}

fn row<T: 'static>(
    key: &'static str,
    form: Form,
    names: (Vec<&'static str>, fn(&T) -> &'static str),
    read: fn(&Config) -> Option<T>,
) -> Row<T> {
    Row {
        key,
        form,
        names,
        literal: quoted,
        body: plain,
        refused: &[],
        read,
    }
}

/// What the row finds wrong, one message for each.
fn check_row<T: 'static>(row: &Row<T>, problems: &mut Vec<String>) {
    let block = block(row.key, row.form);
    let at = format!("config.reference.toml:{}", block.line);
    let fix =
        "correct the text in config.reference.toml and regenerate docs/config.md, or the loader";
    let (list, of) = &row.names;
    let bare = |name: &str| name.trim_matches('"').to_string();
    for name in list {
        let refused = row.refused.contains(name);
        if !mentions(&block.text, &bare(name)) {
            problems.push(format!(
                "`{}` ({at}): the comment does not name {name}, a value of the key; {fix}",
                row.key
            ));
        }
        if !refused && !block.labels.is_empty() && !block.labels.contains(&bare(name)) {
            problems.push(format!(
                "`{}` ({at}): the list of values lacks {name}; {fix}",
                row.key
            ));
        }
        let literal = (row.literal)(name);
        let toml = toml_for(&block, row.form, &(row.body)(row.key, name, &literal));
        if refused {
            if load(&toml).is_ok() {
                problems.push(format!(
                    "`{} = {literal}` loads with no warning, but the text ({at}) \
                     says the key does not take it; {fix}",
                    row.key
                ));
            }
            continue;
        }
        match load(&toml) {
            Err(e) => problems.push(format!(
                "`{} = {literal}` {e} ({at}); {fix}:\n{toml}",
                row.key
            )),
            Ok(config) => match (row.read)(&config) {
                Some(value) if of(&value) == *name => {}
                Some(value) => problems.push(format!(
                    "`{} = {literal}` loads as {}, which the reference writes {name} ({at}); {fix}",
                    row.key,
                    of(&value)
                )),
                None => problems.push(format!(
                    "`{} = {literal}` leaves the key unset ({at}); {fix}",
                    row.key
                )),
            },
        }
    }
    let known: BTreeSet<String> = list.iter().map(|name| bare(name)).collect();
    for label in &block.labels {
        if !known.contains(label) {
            problems.push(format!(
                "`{}` ({at}) lists {label}, which is no value of the key; {fix}",
                row.key
            ));
        }
    }
}

/// Lists of values in the reference that have no row, and why: the key takes
/// no enum of the lib.
const SKIPPED_LISTS: &[(&str, &str)] = &[
    (
        "input.trackpad.click_method",
        "a libinput string matched in the bin, no enum in the lib",
    ),
    (
        "[background]:path",
        "names the types that read a file; `type` has the row",
    ),
];

/// Blocks with a list of values found today, less a quarter.
const MIN_LISTED_BLOCKS: usize = 13;

/// Limits in the reference text that have no clamp row, and why.
const SKIPPED_LIMITS: &[(&str, &str)] = &[];

#[test]
fn listed_values_are_the_variants_and_load() {
    let mut problems = Vec::new();
    let mut covered = Vec::new();
    macro_rules! check {
        ($row:expr) => {{
            let row = $row;
            covered.push(id(row.key, row.form));
            check_row(&row, &mut problems)
        }};
    }

    check!(row(
        "mod_key",
        Form::Setting(""),
        names!(ModKey {
            ModKey::Super => "super",
            ModKey::Alt => "alt",
            ModKey::Mod3 => "mod3",
        }),
        |c| Some(c.mod_key),
    ));
    check!(row(
        "focus_placement",
        Form::Setting(""),
        names!(FocusPlacement {
            FocusPlacement::Center => "center",
            FocusPlacement::Top => "top",
            FocusPlacement::Bottom => "bottom",
            FocusPlacement::Left => "left",
            FocusPlacement::Right => "right",
            FocusPlacement::TopLeft => "top-left",
            FocusPlacement::TopRight => "top-right",
            FocusPlacement::BottomLeft => "bottom-left",
            FocusPlacement::BottomRight => "bottom-right",
        }),
        |c| Some(c.focus_placement),
    ));
    check!(row(
        "window_placement",
        Form::Setting(""),
        names!(WindowPlacement {
            WindowPlacement::Auto => "auto",
            WindowPlacement::Center => "center",
            WindowPlacement::Cursor => "cursor",
        }),
        |c| Some(c.window_placement),
    ));
    check!(Row {
        literal: raw,
        ..row(
            "restore_windows",
            Form::Setting("session"),
            names!(RestoreWindows {
                RestoreWindows::StandIn => "true",
                RestoreWindows::Relaunch => "\"relaunch\"",
                RestoreWindows::Off => "false",
            }),
            |c| Some(c.session.restore_windows),
        )
    });
    check!(Row {
        literal: canvas_literal,
        ..row(
            "size",
            Form::Setting("canvas"),
            names!(CanvasSize {
                CanvasSize::Infinite => "infinite",
                CanvasSize::Fixed(_) => "[width, height]",
                CanvasSize::Windows => "windows",
            }),
            |c| Some(c.canvas_size),
        )
    });
    check!(row(
        "accel_profile",
        Form::Setting("input.trackpad"),
        names!(AccelProfile {
            AccelProfile::Adaptive => "adaptive",
            AccelProfile::Flat => "flat",
        }),
        |c| Some(c.trackpad.accel_profile),
    ));
    check!(row(
        "accel_profile",
        Form::Setting("input.mouse"),
        names!(AccelProfile {
            AccelProfile::Adaptive => "adaptive",
            AccelProfile::Flat => "flat",
        }),
        |c| Some(c.mouse_device.accel_profile),
    ));
    // The text says `server` is for rules only, and the loader warns for it.
    check!(Row {
        refused: &["server"],
        ..row(
            "default_mode",
            Form::Setting("decorations"),
            names!(DecorationMode {
                DecorationMode::Client => "client",
                DecorationMode::Server => "server",
                DecorationMode::Minimal => "minimal",
                DecorationMode::None => "none",
            }),
            |c| Some(c.decorations.default_mode.clone()),
        )
    });
    check!(row(
        "font_weight",
        Form::Setting("decorations"),
        names!(FontWeight {
            FontWeight::Thin => "thin",
            FontWeight::ExtraLight => "extralight",
            FontWeight::Light => "light",
            FontWeight::Normal => "regular",
            FontWeight::Medium => "medium",
            FontWeight::SemiBold => "semibold",
            FontWeight::Bold => "bold",
            FontWeight::ExtraBold => "extrabold",
            FontWeight::Black => "black",
        }),
        |c| Some(c.decorations.font_weight),
    ));
    check!(row(
        "title_align",
        Form::Setting("decorations"),
        names!(TitleAlign {
            TitleAlign::Center => "center",
            TitleAlign::Left => "left",
        }),
        |c| Some(c.decorations.title_align),
    ));
    check!(Row {
        body: background,
        ..row(
            "type",
            Form::Setting("background"),
            names!(BackgroundKind {
                BackgroundKind::Default => "default",
                BackgroundKind::Shader { .. } => "shader",
                BackgroundKind::Tile(_) => "tile",
                BackgroundKind::Wallpaper(_) => "wallpaper",
                BackgroundKind::None => "none",
            }),
            |c| Some(c.background.kind.clone()),
        )
    });
    check!(row(
        "mode",
        OUTPUTS,
        names!(OutputMode {
            OutputMode::Preferred => "preferred",
            OutputMode::Max => "max",
            OutputMode::Size(..) => "1920x1080",
            OutputMode::SizeRefresh(..) => "2560x1440@144",
        }),
        |c| c.output_configs.first().map(|o| o.mode.clone()),
    ));
    check!(row(
        "transform",
        OUTPUTS,
        names!(Transform {
            Transform::Normal => "normal",
            Transform::_90 => "90",
            Transform::_180 => "180",
            Transform::_270 => "270",
            Transform::Flipped => "flipped",
            Transform::Flipped90 => "flipped-90",
            Transform::Flipped180 => "flipped-180",
            Transform::Flipped270 => "flipped-270",
        }),
        |c| c.output_configs.first().and_then(|o| o.transform),
    ));
    check!(Row {
        literal: raw,
        ..row(
            "widget",
            RULES,
            names!(WidgetKind {
                WidgetKind::Fixed => "true",
                WidgetKind::Movable => "\"movable\"",
                WidgetKind::Off => "false",
            }),
            |c| c.window_rules.first().and_then(|r| r.widget),
        )
    });
    check!(Row {
        literal: raw,
        ..row(
            "pinned_to_screen",
            RULES,
            names!(PinnedToScreen {
                PinnedToScreen::Middle => "true",
                PinnedToScreen::Edge(PinEdge::TopLeft) => "\"top-left\"",
                PinnedToScreen::Edge(PinEdge::Top) => "\"top\"",
                PinnedToScreen::Edge(PinEdge::TopRight) => "\"top-right\"",
                PinnedToScreen::Edge(PinEdge::Left) => "\"left\"",
                PinnedToScreen::Edge(PinEdge::Right) => "\"right\"",
                PinnedToScreen::Edge(PinEdge::BottomLeft) => "\"bottom-left\"",
                PinnedToScreen::Edge(PinEdge::Bottom) => "\"bottom\"",
                PinnedToScreen::Edge(PinEdge::BottomRight) => "\"bottom-right\"",
                PinnedToScreen::Off => "false",
            }),
            |c| c.window_rules.first().and_then(|r| r.pinned_to_screen),
        )
    });
    check!(Row {
        literal: raw,
        ..row(
            "confine_pointer",
            RULES,
            names!(ConfinePointer {
                ConfinePointer::Always => "true",
                ConfinePointer::Fullscreen => "\"fullscreen\"",
                ConfinePointer::Off => "false",
            }),
            |c| c.window_rules.first().and_then(|r| r.confine_pointer),
        )
    });
    check!(Row {
        literal: raw,
        ..row(
            "click_through",
            LAYER_RULES,
            names!(bool {
                true => "\"transparent\"",
                false => "false",
            }),
            |c| c.layer_rules.first().and_then(|r| r.applied.click_through),
        )
    });
    check!(row(
        "decoration",
        RULES,
        names!(DecorationMode {
            DecorationMode::Client => "client",
            DecorationMode::Server => "server",
            DecorationMode::Minimal => "minimal",
            DecorationMode::None => "none",
        }),
        |c| c.window_rules.first().and_then(|r| r.decoration.clone()),
    ));
    check!(Row {
        literal: raw,
        ..row(
            "restore_windows",
            RULES,
            names!(RestoreWindows {
                RestoreWindows::StandIn => "true",
                RestoreWindows::Relaunch => "\"relaunch\"",
                RestoreWindows::Off => "false",
            }),
            |c| c.window_rules.first().and_then(|r| r.restore_windows),
        )
    });
    check!(Row {
        literal: raw,
        ..row(
            "pass_keys",
            RULES,
            names!(PassKeys {
                PassList::All => "true",
                PassList::Only(_) => "[\"mod+return\", \"mod+f\"]",
                PassList::None => "false",
            }),
            |c| c.window_rules.first().and_then(|r| r.pass_keys.clone()),
        )
    });
    check!(Row {
        literal: raw,
        ..row(
            "pass_mouse",
            RULES,
            names!(PassMouse {
                PassList::All => "true",
                PassList::Only(_) => "[\"alt+left\", \"alt+right\"]",
                PassList::None => "false",
            }),
            |c| c.window_rules.first().and_then(|r| r.pass_mouse.clone()),
        )
    });
    check!(Row {
        literal: position_literal,
        ..row(
            "position",
            OUTPUTS,
            names!(OutputPosition {
                OutputPosition::Auto => "auto",
                OutputPosition::Fixed(..) => "[x, y]",
            }),
            |c| c.output_configs.first().map(|o| o.position.clone()),
        )
    });
    check!(Row {
        literal: number_literal,
        ..row(
            "min",
            Form::Setting("zoom"),
            names!(ZoomMin {
                ZoomMin::Fit => "fit",
                ZoomMin::Fixed(_) => "number",
            }),
            |c| Some(c.zoom_min),
        )
    });
    check!(row(
        "render_gpu",
        Form::Setting("backend"),
        names!(RenderGpu {
            RenderGpu::Auto => "auto",
            RenderGpu::Integrated => "integrated",
            RenderGpu::Discrete => "discrete",
            RenderGpu::Path(_) => "/dev/dri/card1",
        }),
        |c| Some(c.backend.render_gpu.clone()),
    ));
    // A list of strings that the loader matches itself: each name is in the
    // text and loads, and another one warns.
    {
        let form = Form::Setting("bindings");
        let block = block("disable_defaults", form);
        covered.push(id("disable_defaults", form));
        for name in ["keys", "mouse", "gestures", "touch"] {
            let at = format!("config.reference.toml:{}", block.line);
            if !mentions(&block.text, name) {
                problems.push(format!(
                    "`disable_defaults` ({at}): the comment does not name \"{name}\", a kind \
                     the loader takes: correct the text and regenerate docs/config.md"
                ));
            }
            let toml = format!("[bindings]\ndisable_defaults = [\"{name}\"]\n");
            if let Err(e) = load(&toml) {
                problems.push(format!(
                    "`disable_defaults = [\"{name}\"]` {e} ({at}): correct the text or the loader"
                ));
            }
        }
        if load("[bindings]\ndisable_defaults = [\"nothing\"]\n").is_ok() {
            problems.push(
                "`disable_defaults = [\"nothing\"]` loads with no warning: the loader no longer \
                 refuses an unknown kind"
                    .to_string(),
            );
        }
    }
    check!(row(
        "gpus",
        Form::Setting("backend"),
        names!(GpuScope {
            GpuScope::All => "all",
            GpuScope::RenderOnly => "render",
        }),
        |c| Some(c.backend.gpus),
    ));

    assert!(
        covered.len() >= 20,
        "only {} keys with listed values are checked",
        covered.len()
    );
    let listed_blocks = all_blocks()
        .iter()
        .filter(|(_, b)| !b.labels.is_empty() || b.inline_list)
        .count();
    assert!(
        listed_blocks >= MIN_LISTED_BLOCKS,
        "only {listed_blocks} blocks of config.reference.toml with a list of values found; \
         the extractor of tests/docs_values_test.rs has stopped reading a form"
    );
    for (id, block) in all_blocks() {
        let skipped = SKIPPED_LISTS.iter().any(|(skipped, _)| *skipped == id);
        if (!block.labels.is_empty() || block.inline_list) && !covered.contains(id) && !skipped {
            problems.push(format!(
                "config.reference.toml:{}: `{id}` has a list of values and no row: add a row \
                 to listed_values_are_the_variants_and_load, or an entry with the reason \
                 to SKIPPED_LISTS",
                block.line
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// A key whose text states a limit: a number far outside it loads as the number
/// in the text. `upper` and `lower` are patterns with one group around the
/// number, applied to the key's text; a limit with no pattern is not stated in a
/// form that loads as a clamp.
struct Clamp {
    key: &'static str,
    form: Form,
    upper: Option<&'static str>,
    lower: Option<&'static str>,
    read: fn(&Config) -> f64,
}

/// "from 0.0 to 1.0": the number after `to`, and the one after `from`.
const RANGE_UPPER: &str = r"from -?\d+(?:\.\d+)? to (-?\d+(?:\.\d+)?)";
const RANGE_LOWER: &str = r"from (-?\d+(?:\.\d+)?) to -?\d+(?:\.\d+)?";

fn clamp(
    key: &'static str,
    form: Form,
    upper: Option<&'static str>,
    lower: Option<&'static str>,
    read: fn(&Config) -> f64,
) -> Clamp {
    Clamp {
        key,
        form,
        upper,
        lower,
        read,
    }
}

#[test]
fn limits_in_the_text_are_the_limits_the_loader_applies() {
    let up_to = r"up to (-?\d+(?:\.\d+)?)";
    let rows = [
        clamp(
            "animate_fps",
            Form::Setting("background"),
            Some(up_to),
            None,
            |c| c.background.animate_fps as f64,
        ),
        clamp(
            "animate_blur_fps",
            Form::Setting("effects"),
            Some(up_to),
            None,
            |c| c.effects.animate_blur_fps as f64,
        ),
        clamp(
            "border_width",
            Form::Setting("decorations"),
            Some(up_to),
            None,
            |c| c.decorations.border_width as f64,
        ),
        clamp(
            "corner_radius",
            Form::Setting("decorations"),
            Some(up_to),
            None,
            |c| c.decorations.corner_radius as f64,
        ),
        clamp("border_width", RULES, Some(up_to), None, |c| {
            c.window_rules[0].border_width.unwrap_or(0) as f64
        }),
        clamp("corner_radius", RULES, Some(up_to), None, |c| {
            c.window_rules[0].corner_radius.unwrap_or(0) as f64
        }),
        clamp(
            "title_bar_height",
            Form::Setting("decorations"),
            Some(up_to),
            None,
            |c| c.decorations.title_bar_height as f64,
        ),
        clamp("border_width", LAYER_RULES, Some(up_to), None, |c| {
            c.layer_rules[0].applied.border_width.unwrap_or(0) as f64
        }),
        clamp("corner_radius", LAYER_RULES, Some(up_to), None, |c| {
            c.layer_rules[0].applied.corner_radius.unwrap_or(0) as f64
        }),
        clamp(
            "drift",
            Form::Setting("navigation"),
            Some(up_to),
            Some(r"(-?\d+(?:\.\d+)?) is off"),
            |c| c.drift,
        ),
        clamp(
            "camera_speed",
            Form::Setting("navigation"),
            Some(up_to),
            None,
            |c| c.camera_speed,
        ),
        clamp(
            "animation_speed",
            Form::Setting("effects"),
            Some(up_to),
            None,
            |c| c.effects.animation_speed,
        ),
        clamp(
            "max",
            Form::Setting("zoom"),
            Some(RANGE_UPPER),
            Some(RANGE_LOWER),
            |c| c.zoom_max,
        ),
        clamp(
            "min",
            Form::Setting("zoom"),
            Some(up_to),
            Some(r"(-?\d+(?:\.\d+)?) is the lowest"),
            |c| match c.zoom_min {
                ZoomMin::Fixed(floor) => floor,
                ZoomMin::Fit => f64::NAN,
            },
        ),
        clamp(
            "accel_speed",
            Form::Setting("input.trackpad"),
            Some(RANGE_UPPER),
            Some(RANGE_LOWER),
            |c| c.trackpad.accel_speed,
        ),
        clamp(
            "accel_speed",
            Form::Setting("input.mouse"),
            Some(RANGE_UPPER),
            Some(RANGE_LOWER),
            |c| c.mouse_device.accel_speed,
        ),
        clamp(
            "inactive_opacity",
            Form::Setting("cursor"),
            Some(RANGE_UPPER),
            Some(RANGE_LOWER),
            |c| c.inactive_cursor_opacity,
        ),
        clamp(
            "opacity",
            Form::Setting("decorations"),
            Some(RANGE_UPPER),
            Some(RANGE_LOWER),
            |c| c.decorations.opacity,
        ),
        clamp(
            "opacity",
            Form::Setting("canvas.outline"),
            Some(RANGE_UPPER),
            Some(RANGE_LOWER),
            |c| c.canvas_outline.opacity,
        ),
        clamp(
            "opacity",
            Form::Setting("output.outline"),
            Some(RANGE_UPPER),
            Some(RANGE_LOWER),
            |c| c.output_outline.opacity,
        ),
        clamp(
            "opacity",
            RULES,
            Some(RANGE_UPPER),
            Some(RANGE_LOWER),
            |c| c.window_rules[0].opacity.unwrap_or(f64::NAN),
        ),
        clamp(
            "scroll_factor",
            RULES,
            Some(RANGE_UPPER),
            Some(RANGE_LOWER),
            |c| c.window_rules[0].scroll_factor.unwrap_or(f64::NAN),
        ),
        clamp(
            "opacity",
            LAYER_RULES,
            Some(RANGE_UPPER),
            Some(RANGE_LOWER),
            |c| c.layer_rules[0].applied.opacity.unwrap_or(f64::NAN),
        ),
    ];
    assert!(rows.len() >= 12);

    let mut problems = Vec::new();
    let limit = Regex::new(r"\bup to -?\d|\bfrom -?\d+(?:\.\d+)? to -?\d").unwrap();
    let covered: Vec<String> = rows.iter().map(|r| id(r.key, r.form)).collect();
    for (id, block) in all_blocks() {
        let skipped = SKIPPED_LIMITS.iter().any(|(skipped, _)| *skipped == id);
        if limit.is_match(&block.text) && !covered.contains(id) && !skipped {
            problems.push(format!(
                "config.reference.toml:{}: the text of `{id}` states a limit and there is no row: \
                 add a clamp row to limits_in_the_text_are_the_limits_the_loader_applies, or \
                 an entry with the reason to SKIPPED_LIMITS",
                block.line
            ));
        }
    }
    for row in &rows {
        let block = block(row.key, row.form);
        let at = format!("config.reference.toml:{} `{}`", block.line, row.key);
        let limits = [
            (row.upper, "1000000000", "above"),
            (row.lower, "-1000000000", "below"),
        ];
        for (pattern, probe, side) in limits {
            let Some(pattern) = pattern else { continue };
            let Some(caps) = Regex::new(pattern).unwrap().captures(&block.text) else {
                problems.push(format!(
                    "{at}: the text has no limit like {pattern}; correct the text in \
                     config.reference.toml and regenerate docs/config.md, or the row of \
                     tests/docs_values_test.rs"
                ));
                continue;
            };
            let stated: f64 = caps[1].parse().unwrap();
            let toml = toml_for(&block, row.form, &format!("{} = {probe}\n", row.key));
            let loaded = match Config::from_toml_collect(&toml) {
                Ok((config, _)) => (row.read)(&config),
                Err(e) => {
                    problems.push(format!(
                        "{at}: `{} = {probe}` is refused: {e}; correct the loader or the row",
                        row.key
                    ));
                    continue;
                }
            };
            if loaded != stated {
                problems.push(format!(
                    "{at} says {stated} for a value {side} its range; \
                     the loader gives {loaded}: correct the text or the code"
                ));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The kinds of value an action can take after its name, in the form the
/// reference writes them.
struct Placeholder {
    token: &'static str,
    /// What the token stands for. For a free one, one sample.
    names: Vec<&'static str>,
    /// A word no action accepts for it; `""` for none.
    counter: &'static str,
    /// Free text, such as a command or a bookmark name: there is no list.
    free: bool,
}

fn listed(token: &'static str, names: Vec<&'static str>, counter: &'static str) -> Placeholder {
    Placeholder {
        token,
        names,
        counter,
        free: false,
    }
}

fn free(token: &'static str, sample: &'static str) -> Placeholder {
    Placeholder {
        token,
        names: vec![sample],
        counter: "",
        free: true,
    }
}

/// One row for each placeholder the action list uses.
fn placeholders() -> Vec<Placeholder> {
    let (directions, _) = names!(Direction {
        Direction::Up => "up",
        Direction::Down => "down",
        Direction::Left => "left",
        Direction::Right => "right",
        Direction::UpLeft => "up-left",
        Direction::UpRight => "up-right",
        Direction::DownLeft => "down-left",
        Direction::DownRight => "down-right",
    });
    let (modes, _) = names!(DecorationMode {
        DecorationMode::Server => "server",
        DecorationMode::Minimal => "minimal",
        DecorationMode::None => "none",
        DecorationMode::Client => "client",
    });
    let (states, _) = names!(TrackpadState {
        TrackpadState::On => "on",
        TrackpadState::Off => "off",
        TrackpadState::Toggle => "toggle",
    });
    let (targets, _) = names!(LayoutSwitch {
        LayoutSwitch::Next => "next",
        LayoutSwitch::Prev => "prev",
        LayoutSwitch::Index(_) => "0",
    });
    let (directions_of_cycle, _) = names!(bool {
        false => "forward",
        true => "backward",
    });
    // A changed argument type of an action stops this compiling until the
    // placeholder it belongs to is named again.
    let _: [fn(Direction) -> Action; 10] = [
        Action::NudgeWindow,
        Action::MoveToSnap,
        Action::GrowWindow,
        Action::ShrinkWindow,
        Action::ResizeToSnap,
        Action::PanViewport,
        Action::CenterNearest,
        Action::FocusNearest,
        Action::SendToOutput,
        Action::SendCursorToOutput,
    ];
    let _: fn(DecorationMode) -> Action = Action::ToggleDecoration;
    let _: fn(TrackpadState) -> Action = Action::SetTrackpad;
    let _: fn(LayoutSwitch) -> Action = Action::SwitchLayout;
    let _ = |backward: bool| Action::CycleWindows { backward };
    vec![
        listed("<dir>", directions, "sideways"),
        // `client` is a mode of the rule that an action cannot switch to.
        listed("<mode>", modes, "client"),
        listed("on|off|toggle", states, "maybe"),
        listed("<target>", targets, "last"),
        listed("forward|backward", directions_of_cycle, "sideways"),
        free("<cmd>", "foot"),
        free("<name>", "work"),
        free("<ms>", "300"),
    ]
}

/// One action line of the reference: the action, its argument words as
/// written, and the text of the line.
struct ActionLine {
    action: String,
    args: Vec<String>,
    text: String,
    line: usize,
}

/// The lines from the start of the action list to the sentence on directions,
/// with their line numbers (from 1).
fn action_list_lines() -> Vec<(usize, &'static str)> {
    let lines: Vec<&str> = REFERENCE.lines().collect();
    let from = lines
        .iter()
        .position(|l| *l == "# # Program actions:")
        .expect("config.reference.toml has no `Program actions:` list");
    let to = lines
        .iter()
        .position(|l| l.starts_with("# # Directions:"))
        .expect("config.reference.toml has no `Directions:` sentence");
    (from..to).map(|i| (i + 1, lines[i])).collect()
}

fn action_lines(problems: &mut Vec<String>) -> Vec<ActionLine> {
    let label = Regex::new(r"^# #   ([a-z][a-z-]*)((?: +[^\s—]+)*) +— ").unwrap();
    let lines = action_list_lines();
    let mut found = Vec::new();
    for (i, (number, line)) in lines.iter().enumerate() {
        let entry = line.starts_with("# #   ") && !line[6..].starts_with(' ');
        let Some(c) = label.captures(line) else {
            if entry {
                problems.push(format!(
                    "config.reference.toml:{number}: `{line}` looks like an entry of the action \
                     list and tests/docs_values_test.rs does not read it: write it as \
                     `name <argument> — text`, or teach action_lines the new shape"
                ));
            }
            continue;
        };
        let mut to = i + 1;
        while to < lines.len() && lines[to].1.starts_with("# #    ") {
            to += 1;
        }
        let texts: Vec<&str> = lines[i..to].iter().map(|(_, l)| *l).collect();
        found.push(ActionLine {
            action: c[1].to_string(),
            args: c[2].split_whitespace().map(str::to_string).collect(),
            text: flat(&texts),
            line: *number,
        });
    }
    found
}

/// The words a sentence lists in backticks after its lead-in.
fn backticked_list(text: &str, lead: &str, source: &str) -> Vec<String> {
    let list = r"((?:`[a-z-]+`(?:, | and | or )?)+)";
    let found = Regex::new(&format!("{lead}{list}"))
        .unwrap()
        .captures(text)
        .unwrap_or_else(|| {
            panic!("{source} has no sentence with `{lead}` and a list in backticks")
        });
    Regex::new(r"`([a-z-]+)`")
        .unwrap()
        .captures_iter(&found[1])
        .map(|c| c[1].to_string())
        .collect()
}

fn number_word(word: &str) -> usize {
    match word {
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        other => panic!("`take only the first {other}`: add the number to number_word"),
    }
}

/// The actions that take only the first few directions, and how many, from the
/// text of a page or of the reference.
fn few_directions(text: &str, source: &str) -> (BTreeSet<String>, usize) {
    let found = Regex::new(r"((?:`[a-z-]+`(?:, | and )?)+) take only the first (\w+)")
        .unwrap()
        .captures(text)
        .unwrap_or_else(|| panic!("{source} has no sentence `... take only the first four`"));
    let names = Regex::new(r"`([a-z-]+)`")
        .unwrap()
        .captures_iter(&found[1])
        .map(|c| c[1].to_string())
        .collect();
    (names, number_word(&found[2]))
}

fn placeholder<'a>(table: &'a [Placeholder], arg: &str) -> Option<&'a Placeholder> {
    // An `a|b|c` argument belongs to the token it shares a part with, so that a
    // reordered or shortened one is compared with the names, not called unknown.
    table.iter().find(|p| {
        p.token == arg
            || arg
                .split('|')
                .any(|part| p.token.contains('|') && p.token.split('|').any(|t| t == part))
    })
}

/// What an action takes for a placeholder, and what it refuses: the names of
/// the placeholder except its counter-value, narrowed to the first `few` of the
/// directions for an action that takes only those.
fn takes_and_refuses<'a>(
    p: &'a Placeholder,
    arg: &str,
    few: Option<usize>,
) -> (Vec<&'a str>, Vec<&'a str>) {
    let accepted: Vec<&str> = p
        .names
        .iter()
        .copied()
        .filter(|n| *n != p.counter)
        .filter(|n| !p.token.contains('|') || *n == arg || arg.contains('|'))
        .collect();
    let mut refused: Vec<&str> = (!p.counter.is_empty())
        .then_some(p.counter)
        .into_iter()
        .collect();
    match few {
        Some(count) if p.token == "<dir>" => {
            refused.extend(&accepted[count..]);
            (accepted[..count].to_vec(), refused)
        }
        _ => (accepted, refused),
    }
}

#[test]
fn action_arguments_are_what_the_actions_accept() {
    let table = placeholders();
    let sentences = flat(
        &REFERENCE
            .lines()
            .skip_while(|l| !l.starts_with("# # Directions:"))
            .take_while(|l| l.starts_with("# #"))
            .collect::<Vec<_>>(),
    );
    let actions_page = collapsed(&prose(&read(&repo().join("docs/actions.md"))));
    let split = Regex::new(", | and | or ").unwrap();

    let dir_names: Vec<String> = table[0].names.iter().map(|n| n.to_string()).collect();
    let mut problems = Vec::new();

    let in_reference: Vec<String> = split
        .split(
            &Regex::new(r"Directions: ([a-z, -]+)\.")
                .unwrap()
                .captures(&sentences)
                .expect("config.reference.toml has no `Directions: up, down, ...` sentence")[1],
        )
        .map(str::to_string)
        .collect();
    if in_reference != dir_names {
        problems.push(format!(
            "config.reference.toml, the `Directions:` sentence, lists {in_reference:?}; \
             Direction has {dir_names:?}: correct the sentence and regenerate docs/config.md"
        ));
    }
    let on_page = backticked_list(&actions_page, "`<dir>` is ", "docs/actions.md");
    if on_page != dir_names {
        problems.push(format!(
            "docs/actions.md, the sentence on `<dir>`, lists {on_page:?}; Direction has \
             {dir_names:?}: correct the page"
        ));
    }
    let (few_in_reference, count_in_reference) =
        few_directions(&sentences, "config.reference.toml");
    let (few_on_page, count_on_page) = few_directions(&actions_page, "docs/actions.md");
    if (&few_in_reference, count_in_reference) != (&few_on_page, count_on_page) {
        problems.push(format!(
            "config.reference.toml says {few_in_reference:?} take the first {count_in_reference} \
             directions, docs/actions.md says {few_on_page:?} take the first {count_on_page}: \
             make the two sentences agree (the page's is hand-written)"
        ));
    }

    let lines = action_lines(&mut problems);
    let with_args = lines.iter().filter(|l| !l.args.is_empty()).count();
    assert!(
        with_args >= 15,
        "only {with_args} actions with an argument found in the reference"
    );
    for name in &few_in_reference {
        let takes_dir = lines
            .iter()
            .any(|l| l.action == *name && l.args.iter().any(|a| a == "<dir>"));
        if !takes_dir {
            problems.push(format!(
                "`{name}` is said to take only the first {count_in_reference} directions, \
                 and the action list of config.reference.toml gives it no `<dir>`: correct \
                 the sentence"
            ));
        }
    }
    let mut seen_words: Vec<(&str, BTreeSet<String>)> = Vec::new();
    for line in &lines {
        let at = format!("config.reference.toml:{}", line.line);
        if line.action != "none" && !ACTION_NAMES.iter().any(|(name, _)| *name == line.action) {
            problems.push(format!(
                "{at}: `{}` is no action: correct the list, or add the action",
                line.action
            ));
            continue;
        }
        let mut resolved = Vec::new();
        for arg in &line.args {
            match placeholder(&table, arg) {
                Some(p) => resolved.push((p, arg)),
                None => problems.push(format!(
                    "{at}: `{} {arg}`: `{arg}` stands for nothing known; add it to the \
                     placeholder table of tests/docs_values_test.rs",
                    line.action
                )),
            }
        }
        if resolved.len() != line.args.len() {
            continue;
        }
        let few = few_in_reference
            .contains(&line.action)
            .then_some(count_in_reference);
        for (p, arg) in &resolved {
            if p.token.contains('|') {
                let words = match seen_words.iter_mut().find(|(t, _)| *t == p.token) {
                    Some((_, words)) => words,
                    None => {
                        seen_words.push((p.token, BTreeSet::new()));
                        &mut seen_words.last_mut().unwrap().1
                    }
                };
                words.extend(arg.split('|').map(str::to_string));
            }
        }
        // Each argument takes each of its names while the others hold their first.
        for (at_arg, (p, arg)) in resolved.iter().enumerate() {
            let (takes, refused) = takes_and_refuses(p, arg, few);
            let first_of_others: Vec<String> = resolved
                .iter()
                .map(|(q, a)| takes_and_refuses(q, a, few).0[0].to_string())
                .collect();
            let with = |name: &str| {
                let mut words = first_of_others.clone();
                words[at_arg] = name.to_string();
                format!("{} {}", line.action, words.join(" "))
            };
            for name in &takes {
                let text = with(name);
                if let Err(e) = parse_action(&text) {
                    problems.push(format!(
                        "{at}: `{text}` is refused ({e}), and the reference lists it: \
                         correct the list or the parser"
                    ));
                }
            }
            for name in &refused {
                let text = with(name);
                if parse_action(&text).is_ok() {
                    problems.push(format!(
                        "{at}: `{text}` is accepted, but the reference says `{}` does not \
                         take it: correct the text or the parser",
                        line.action
                    ));
                }
            }
            if !p.free && p.token != "<dir>" && !p.token.contains('|') {
                for name in &takes {
                    if !mentions(&line.text, name) {
                        problems.push(format!(
                            "{at}: the entry of `{}` does not name {name}, a value the action \
                             takes: add it to the text and regenerate docs/actions.md",
                            line.action
                        ));
                    }
                }
            }
        }
    }
    for (token, words) in seen_words {
        let want: BTreeSet<String> = table
            .iter()
            .find(|p| p.token == token)
            .unwrap()
            .names
            .iter()
            .map(|n| n.to_string())
            .collect();
        if words != want {
            problems.push(format!(
                "the action list of config.reference.toml gives {words:?} for {token}; the code \
                 has {want:?}: correct the list and regenerate docs/actions.md"
            ));
        }
    }
    let used: BTreeSet<&String> = lines.iter().flat_map(|l| &l.args).collect();
    assert!(
        used.len() >= 5,
        "only {} placeholders found in the reference: {used:?}",
        used.len()
    );

    let mut rows_with_args = 0;
    for (number, cells) in table_rows(&read(&repo().join("docs/actions.md"))) {
        let Some(cell) = cells.first().and_then(|c| c.strip_prefix('`')) else {
            continue;
        };
        let Some((action, args)) = cell.trim_end_matches('`').split_once(' ') else {
            continue;
        };
        rows_with_args += 1;
        if action == "adaptive-pan" {
            let sample = args.replace("<ms>", "300");
            if let Err(e) = parse_mouse_action(&format!("{action} {sample}")) {
                problems.push(format!(
                    "docs/actions.md:{number}: `{cell}` is refused ({e}): the table is \
                     generated from config.reference.toml, correct it there"
                ));
            }
        }
        for arg in args.split_whitespace() {
            if placeholder(&table, arg).is_none() && !table.iter().any(|p| p.token == arg) {
                // A word such as `focus` after `adaptive-pan` is a name of the action.
                if arg.starts_with('<') || arg.contains('|') {
                    problems.push(format!(
                        "docs/actions.md:{number}: `{action} {arg}`: `{arg}` stands for nothing \
                         known; add it to the placeholder table of tests/docs_values_test.rs"
                    ));
                }
            }
        }
    }
    assert!(
        rows_with_args >= 15,
        "only {rows_with_args} action rows with an argument"
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_names_of_the_actions_are_the_actions() {
    let (list, of) = names!(Action {
        Action::Exec(_) => "exec",
        Action::ExecTerminal => "exec-terminal",
        Action::ExecLauncher => "exec-launcher",
        Action::Spawn(_) => "spawn",
        Action::SpawnLocked(_) => "spawn-locked",
        Action::CloseWindow => "close-window",
        Action::SuspendWindow => "suspend-window",
        Action::NudgeWindow(_) => "nudge-window",
        Action::MoveToSnap(_) => "move-to-snap",
        Action::GrowWindow(_) => "grow-window",
        Action::ShrinkWindow(_) => "shrink-window",
        Action::ResizeToSnap(_) => "resize-to-snap",
        Action::PanViewport(_) => "pan-viewport",
        Action::CenterWindow => "center-window",
        Action::CenterNearest(_) => "center-nearest",
        Action::FocusNearest(_) => "focus-nearest",
        Action::CycleWindows { .. } => "cycle-windows",
        Action::HomeToggle => "home-toggle",
        Action::GoToBookmark(_) => "go-to-bookmark",
        Action::SetBookmark(_) => "set-bookmark",
        Action::MoveToBookmark(_) => "move-to-bookmark",
        Action::ZoomIn => "zoom-in",
        Action::ZoomOut => "zoom-out",
        Action::ZoomReset => "zoom-reset",
        Action::ZoomToFit => "zoom-to-fit",
        Action::ZoomToFitSnapped => "zoom-to-fit-snapped",
        Action::ToggleFullscreen => "toggle-fullscreen",
        Action::FitWindow => "maximize-window",
        Action::FitWindowSnapped => "maximize-window-snapped",
        Action::FillWindow => "fill-window",
        Action::SendToOutput(_) => "send-to-output",
        Action::SendCursorToOutput(_) => "send-cursor-to-output",
        Action::FocusCenter => "focus-center",
        Action::TogglePinToScreen => "toggle-pin-to-screen",
        Action::ToggleClickThrough => "toggle-click-through",
        Action::ToggleDecoration(_) => "toggle-decoration",
        Action::SwitchLayout(_) => "switch-layout",
        Action::ReloadConfig => "reload-config",
        Action::ToggleCursorPan => "toggle-cursor-pan",
        Action::SetTrackpad(_) => "set-trackpad",
        Action::Quit => "quit",
    });
    let documented: BTreeSet<&str> = ACTION_NAMES.iter().map(|(name, _)| *name).collect();
    let named: BTreeSet<&str> = list.iter().copied().collect();
    assert_eq!(
        list.len(),
        named.len(),
        "two actions have the same name in {list:?}"
    );
    assert_eq!(
        named, documented,
        "the actions of tests/docs_values_test.rs and ACTION_NAMES differ"
    );
    for (name, sample) in ACTION_NAMES {
        let action = parse_action(sample).unwrap_or_else(|e| panic!("`{sample}`: {e}"));
        assert_eq!(of(&action), *name, "`{sample}` parses as another action");
    }
}

/// Whether an action ends fullscreen, as this test classes it. A match with no
/// `_`: a new action does not compile until it is classed here.
fn ends_fullscreen_per_test(action: &Action) -> bool {
    match action {
        Action::Spawn(_)
        | Action::SpawnLocked(_)
        | Action::ReloadConfig
        | Action::SwitchLayout(_)
        | Action::ToggleCursorPan
        | Action::SetTrackpad(_)
        | Action::SendToOutput(_)
        | Action::SendCursorToOutput(_)
        | Action::ToggleClickThrough
        | Action::ToggleDecoration(_)
        | Action::Quit => false,
        // It runs in place, and it is what ends the fullscreen.
        Action::ToggleFullscreen => true,
        Action::Exec(_)
        | Action::ExecTerminal
        | Action::ExecLauncher
        | Action::CloseWindow
        | Action::SuspendWindow
        | Action::NudgeWindow(_)
        | Action::MoveToSnap(_)
        | Action::GrowWindow(_)
        | Action::ShrinkWindow(_)
        | Action::ResizeToSnap(_)
        | Action::PanViewport(_)
        | Action::CenterWindow
        | Action::CenterNearest(_)
        | Action::FocusNearest(_)
        | Action::CycleWindows { .. }
        | Action::HomeToggle
        | Action::GoToBookmark(_)
        | Action::SetBookmark(_)
        | Action::MoveToBookmark(_)
        | Action::ZoomIn
        | Action::ZoomOut
        | Action::ZoomReset
        | Action::ZoomToFit
        | Action::ZoomToFitSnapped
        | Action::FitWindow
        | Action::FitWindowSnapped
        | Action::FillWindow
        | Action::FocusCenter
        | Action::TogglePinToScreen => true,
    }
}

/// `docs/actions.md` lists the actions that leave fullscreen alone. That list
/// is the actions the test classes as keeping it, which are the ones whose
/// `ends_fullscreen()` is false. `toggle-fullscreen` is not on it: it runs in
/// place, and it is what ends the fullscreen.
#[test]
fn the_actions_that_keep_fullscreen_are_the_ones_the_page_lists() {
    let page = collapsed(&prose(&read(&repo().join("docs/actions.md"))));
    let listed: BTreeSet<String> =
        backticked_list(&page, r"Every action ends .*? except ", "docs/actions.md")
            .into_iter()
            .collect();
    assert!(
        listed.len() >= 6,
        "only {} actions found in the fullscreen sentence of docs/actions.md: {listed:?}",
        listed.len()
    );
    let mut problems = Vec::new();
    let mut kept = BTreeSet::new();
    for (name, sample) in ACTION_NAMES {
        let action = parse_action(sample).unwrap();
        let ends = ends_fullscreen_per_test(&action);
        if ends != action.ends_fullscreen() {
            problems.push(format!(
                "`{name}`: Action::ends_fullscreen() says {}, tests/docs_values_test.rs says \
                 {ends}: read the sentence of docs/actions.md, then correct the page, the code \
                 or the test",
                action.ends_fullscreen()
            ));
        }
        if !ends {
            kept.insert(name.to_string());
        }
    }
    for name in &listed {
        if !ACTION_NAMES.iter().any(|(action, _)| action == name) {
            problems.push(format!(
                "docs/actions.md, the sentence `Every action ends fullscreen ... except`: \
                 `{name}` is no action: correct the name"
            ));
        }
    }
    let too_much: Vec<_> = listed.difference(&kept).collect();
    let lacks: Vec<_> = kept.difference(&listed).collect();
    if !too_much.is_empty() || !lacks.is_empty() {
        problems.push(format!(
            "docs/actions.md `Every action ends fullscreen ... except` names actions that do \
             end it: {too_much:?}, and lacks actions that do not: {lacks:?}: correct the sentence"
        ));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The tables where a config can hold a key, by their headers. Tables that
/// take any name for a key (`[env]`, the bookmarks) are left out: every span
/// would load there.
fn tables() -> Vec<String> {
    let header = Regex::new(r"^(?:# )?(\[[A-Za-z0-9_.\-]+\])\s*$").unwrap();
    let mut found: Vec<String> = vec![String::new()];
    for line in REFERENCE.lines() {
        if let Some(c) = header.captures(line) {
            let table = format!("{}\n", &c[1]);
            let free_names = ["[env]\n", "[navigation.bookmarks]\n"];
            if !found.contains(&table) && !free_names.contains(&table.as_str()) {
                found.push(table);
            }
        }
    }
    found
}

/// Entries of arrays of tables, and a background that reads a file: a header
/// and the fields a valid entry needs. The field a span sets itself is left out.
const ENTRIES: &[(&str, &[(&str, &str)])] = &[
    ("[background]\n", &[("path", "\"x\"")]),
    ("[[window_rules]]\n", &[("app_id", "\"x\"")]),
    ("[[layer_rules]]\n", &[("namespace", "\"x\"")]),
    ("[[outputs]]\n", &[("name", "\"X\"")]),
    ("[[outputs]]\nname = \"X\"\n[outputs.hot_corners]\n", &[]),
    (
        "[[input.touch.devices]]\n",
        &[("name", "\"x\""), ("map_to_output", "\"none\"")],
    ),
];

fn span_loads(key: &str, value: &str) -> bool {
    let plain = tables()
        .into_iter()
        .map(|t| format!("{t}{key} = {value}\n"));
    let entries = ENTRIES.iter().map(|(header, fields)| {
        let own: String = fields
            .iter()
            .filter(|(field, _)| *field != key)
            .map(|(field, value)| format!("{field} = {value}\n"))
            .collect();
        format!("{header}{own}{key} = {value}\n")
    });
    plain.chain(entries).any(|toml| load(&toml).is_ok())
}

#[test]
fn key_value_spans_in_the_prose_load() {
    let span = Regex::new(r"^([a-z][a-z0-9_]*) = (.+)$").unwrap();
    let mut problems = Vec::new();
    let mut seen = 0;
    for page in readme_and_docs() {
        let name = page.strip_prefix(repo()).unwrap().display().to_string();
        let text = read(&page);
        let generated: Vec<(usize, usize)> = generated_blocks(&text)
            .iter()
            .map(|b| (b.line, b.line + b.body.lines().count() + 1))
            .collect();
        for s in inline_spans(&text) {
            let inside = generated.iter().any(|(a, b)| (*a..=*b).contains(&s.line));
            let Some(c) = span.captures(&s.text) else {
                continue;
            };
            if inside || s.text.ends_with(';') {
                continue;
            }
            seen += 1;
            if !span_loads(&c[1], &c[2]) {
                let fix = match name.as_str() {
                    "docs/cli.md" => {
                        "correct the doc comment in src/main.rs or src/ipc/client.rs, then \
                         regenerate docs/cli.md (its header gives the command)"
                    }
                    _ => "correct the page, or the reference if the key changed",
                };
                problems.push(format!(
                    "{name}:{}: `{}` does not load in any table of the config; {fix}",
                    s.line, s.text
                ));
            }
        }
    }
    assert!(seen >= 20, "only {seen} `key = value` spans found");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
