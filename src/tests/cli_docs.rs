//! Generates `docs/cli.md` from the clap command tree and asserts the committed
//! page is in sync — the CLI analogue of `tests/config_docs_test.rs`. The
//! `driftwm` root command and its `msg` subcommands are the single source of
//! truth; this walks `Cli::command()` and renders deterministic markdown.
//!
//! Lives bin-side because `Cli` and `Msg` are private to the binary crate and a
//! `tests/` integration test only sees the library.
//!
//! Regenerate after changing the CLI:
//!
//! ```sh
//! UPDATE_CLI_DOCS=1 cargo test docs_cli_md_is_up_to_date
//! ```

use clap::error::ErrorKind;
use clap::{Arg, Command, CommandFactory};
use regex::Regex;

use super::docs_common::{fences, inline_spans, read, readme_and_docs, repo};

const DOCS_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/cli.md");

const INTRO: &str = "\
# CLI reference

<!-- description: Every command and option of driftwm and driftwm msg, with examples and JSON replies. -->

<!-- Generated from the clap command tree, do not edit by hand.
     Regenerate with: UPDATE_CLI_DOCS=1 cargo test docs_cli_md_is_up_to_date -->

`driftwm` starts the compositor, and `driftwm msg` controls a running one.
[IPC](ipc.md) explains how to use it in scripts, and
[IPC protocol](ipc-protocol.md) the JSON behind it.

";

/// One runnable invocation per command section, keyed by its full path. They
/// live here rather than in the doc comments so `--help` stays terminal-shaped.
const EXAMPLES: &[(&str, &[&str])] = &[
    ("driftwm", &["driftwm --backend winit --config ~/dev.toml"]),
    (
        "driftwm msg",
        &["driftwm msg state", "driftwm msg --json focus --id 5"],
    ),
    (
        "driftwm msg state",
        &["driftwm msg --json state | jq '.Ok.State.windows'"],
    ),
    (
        "driftwm msg bindings",
        &[
            "driftwm msg --json bindings | jq -r '.Ok.Bindings.keys[] | \"\\(.trigger)\\t\\(.action)\"'",
        ],
    ),
    (
        "driftwm msg subscribe",
        &["driftwm msg --json subscribe | jq --unbuffered -r '.State.zoom'"],
    ),
    (
        "driftwm msg focus",
        &["driftwm msg focus firefox", "driftwm msg focus --id 5"],
    ),
    (
        "driftwm msg move",
        &["driftwm msg move", "driftwm msg move -400 200 --id 5"],
    ),
    (
        "driftwm msg resize",
        &["driftwm msg resize", "driftwm msg resize 800 600 --id 5"],
    ),
    ("driftwm msg close", &["driftwm msg close firefox"]),
    ("driftwm msg opacity", &["driftwm msg opacity 0.85 --id 5"]),
    (
        "driftwm msg pin",
        &["driftwm msg pin", "driftwm msg pin on --id 5"],
    ),
    (
        "driftwm msg click-through",
        &[
            "driftwm msg click-through on",
            "driftwm msg click-through off --id 5",
        ],
    ),
    ("driftwm msg suspend", &["driftwm msg suspend firefox"]),
    ("driftwm msg relaunch", &["driftwm msg relaunch firefox"]),
    (
        "driftwm msg relaunch-command",
        &[
            "driftwm msg relaunch-command -- kitty --directory ~/src claude --resume abc123",
            "driftwm msg relaunch-command --label notes -- kitty nvim notes.md",
            "driftwm msg relaunch-command --clear",
        ],
    ),
    (
        "driftwm msg camera",
        &["driftwm msg camera", "driftwm msg camera 500 300"],
    ),
    ("driftwm msg zoom", &["driftwm msg zoom 0.5"]),
    (
        "driftwm msg bookmark",
        &[
            "driftwm msg bookmark",
            "driftwm msg bookmark inbox 500 300",
            "driftwm msg bookmark inbox --delete",
        ],
    ),
    ("driftwm msg layout", &["driftwm msg layout --short"]),
    ("driftwm msg cursor", &["driftwm msg --json cursor"]),
    (
        "driftwm msg action",
        &[
            "driftwm msg action switch-layout next",
            "driftwm msg action toggle-fullscreen",
        ],
    ),
    (
        "driftwm msg screenshot",
        &["driftwm msg screenshot --scale 2 -o ~/canvas.png"],
    ),
    (
        "driftwm msg screenshot window",
        &["driftwm msg screenshot window -o - | wl-copy"],
    ),
    (
        "driftwm msg screenshot all",
        &["driftwm msg screenshot all --scale 0.5"],
    ),
    (
        "driftwm msg screenshot region",
        &[
            "driftwm msg screenshot region -1000 -500 2000 1000",
            "driftwm msg screenshot region \"$(slurp)\" --from-screen",
        ],
    ),
    (
        "driftwm msg debug-counters",
        &["driftwm msg debug-counters"],
    ),
];

/// Every example is checked against the real command tree. Renaming a command
/// or adding one already fails at `examples()`, but retyping or renaming a
/// *flag* would otherwise leave a stale invocation rendered into the docs.
#[test]
fn cli_doc_examples_still_parse() {
    for (section, lines) in EXAMPLES {
        for line in *lines {
            if let Outcome::Checked(Err(err)) = check_words(&shell_words(line)) {
                panic!("`{line}` under `{section}` no longer parses: {err}");
            }
        }
    }
}

/// Value substituted for each `<name>` before its command is parsed. A missing
/// name fails the test: add it with a value the CLI accepts.
const PLACEHOLDERS: &[(&str, &str)] = &[
    ("path", "/tmp/driftwm.toml"),
    ("ID", "5"),
    ("X", "100"),
    ("Y", "100"),
    ("command", "kitty"),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    Fence,
    Span,
    ExtrasConfig,
    ExtrasScript,
}

struct Found {
    source: Source,
    page: String,
    line: usize,
    /// The text as written, starting at the word `driftwm`.
    text: String,
}

/// Words after which a command stands: shell keywords, a prompt, wrappers, and
/// the actions that run a command.
const COMMAND_LEADS: &[&str] = &[
    "if",
    "then",
    "elif",
    "else",
    "do",
    "while",
    "until",
    "!",
    "$",
    "env",
    "sudo",
    "dbus-run-session",
    "nohup",
    "setsid",
    "exec",
    "spawn",
    "spawn-locked",
];

/// Each `driftwm ` command in `text`, where a shell starts a command (the
/// start, after `&&`, `||`, `;`, `|`, `(`, a backtick, an opening quote,
/// `NAME=value` or a `COMMAND_LEADS` word). A command ends at the end of `text`,
/// at the quote it stands in, or at an unquoted `)` or backtick; a substitution
/// inside quotes is quoted anew. Right after an opening quote the second word
/// must be `msg` or a flag, so `notify-send "driftwm reloaded"` is prose.
fn commands_in(text: &str) -> Vec<String> {
    static ASSIGNMENT: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*=").unwrap());
    let mut found = Vec::new();
    for (at, _) in text.match_indices("driftwm ") {
        let before = &text[..at];
        let trimmed = before.trim_end();
        let spaced = trimmed.len() != before.len();
        let mut open = open_quote(before);
        let rest = &text[at..];
        let starts = match trimmed.chars().last() {
            None => true,
            Some(';' | '|' | '&') => true,
            Some('(') => {
                open = None;
                true
            }
            Some('`') if !spaced => {
                open = None;
                true
            }
            Some('\'' | '"') => {
                let second = rest["driftwm ".len()..].split_whitespace().next();
                !spaced
                    && open.is_some()
                    && second.is_some_and(|w| w == "msg" || w.starts_with('-'))
            }
            Some(_) => {
                let last = trimmed.rsplit(char::is_whitespace).next().unwrap_or("");
                COMMAND_LEADS.contains(&last) || ASSIGNMENT.is_match(last)
            }
        };
        if !starts {
            continue;
        }
        let command = rest[..command_end(rest, open)].trim_end();
        found.push(if open == Some('"') {
            command.replace("\\\"", "\"").replace("\\\\", "\\")
        } else {
            command.to_string()
        });
    }
    found
}

/// The quote that is still open at the end of `text`, if any.
fn open_quote(text: &str) -> Option<char> {
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' => {
                chars.next();
            }
            Some(_) => {}
            None if c == '\\' => {
                chars.next();
            }
            None if c == '\'' || c == '"' => quote = Some(c),
            None => {}
        }
    }
    quote
}

/// Where the command at the start of `rest` ends: at the quote `open` that it
/// stands in, else at the first `)` or backtick outside quotes. A backslash in
/// double quotes escapes the next character.
fn command_end(rest: &str, open: Option<char>) -> usize {
    let mut inner = None;
    let mut chars = rest.char_indices();
    while let Some((at, c)) = chars.next() {
        let current = open.or(inner);
        match current {
            Some(q) if c == q => {
                if open.is_some() {
                    return at;
                }
                inner = None;
            }
            Some('"') if c == '\\' => {
                chars.next();
            }
            Some(_) => {}
            None if c == '\\' => {
                chars.next();
            }
            None if c == '\'' || c == '"' => inner = Some(c),
            None if c == ')' || c == '`' => return at,
            None => {}
        }
    }
    rest.len()
}

/// Where a `#` comment starts in `line`, outside quotes. In a shell the `#` must
/// also follow whitespace.
fn comment_start(line: &str, shell: bool) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut previous = ' ';
    for (at, c) in line.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == '#' && (!shell || previous.is_whitespace()) => return Some(at),
            None => {}
        }
        previous = c;
    }
    None
}

fn strip_comment(line: &str) -> &str {
    &line[..comment_start(line, true).unwrap_or(line.len())]
}

/// The lines of a shell snippet with `\` continuations joined, each with the
/// number (from 1) of the line it starts on.
fn logical_lines(body: &str, first_line: usize) -> Vec<(usize, String)> {
    let mut joined: Vec<(usize, String)> = Vec::new();
    let mut continued = false;
    for (offset, line) in body.lines().enumerate() {
        let (text, wraps) = match line.trim_end().strip_suffix('\\') {
            Some(rest) => (rest, true),
            None => (line, false),
        };
        match joined.last_mut() {
            Some((_, last)) if continued => {
                last.push(' ');
                last.push_str(text.trim());
            }
            _ => joined.push((first_line + offset, text.to_string())),
        }
        continued = wraps;
    }
    joined
}

/// The strings of a parsed config that are run as commands: `autostart`
/// entries and any `exec`, `spawn` or `spawn-locked` action string. A
/// `title = "driftwm settings"` in a rule is not one.
fn command_strings(table: &toml::Table) -> Vec<String> {
    fn runs_command(value: &str) -> bool {
        let first = value.split_whitespace().next().unwrap_or("");
        matches!(first, "exec" | "spawn" | "spawn-locked")
    }
    fn walk(value: &toml::Value, found: &mut Vec<String>) {
        match value {
            toml::Value::String(s) if runs_command(s) => found.push(s.clone()),
            toml::Value::Table(table) => table.values().for_each(|v| walk(v, found)),
            toml::Value::Array(items) => items.iter().for_each(|v| walk(v, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    if let Some(toml::Value::Array(entries)) = table.get("autostart") {
        found.extend(entries.iter().filter_map(|e| e.as_str()).map(String::from));
    }
    for (key, value) in table {
        if key != "autostart" {
            walk(value, &mut found);
        }
    }
    found
}

/// The texts of a TOML block that can hold a command, with line numbers (from
/// 1): code spans in comments and the strings the config runs. A block that
/// does not parse is an error, since its commands cannot be read.
fn toml_texts(text: &str) -> Result<Vec<(usize, String)>, String> {
    let comments: Vec<&str> = text
        .lines()
        .map(|line| comment_start(line, false).map_or("", |at| &line[at + 1..]))
        .collect();
    let mut texts: Vec<(usize, String)> = inline_spans(&comments.join("\n"))
        .into_iter()
        .map(|span| (span.line, span.text))
        .collect();
    // A reference example may be several parts that set the same key, split by
    // blank lines.
    let mut strings = Vec::new();
    match text.parse::<toml::Table>() {
        Ok(table) => strings = command_strings(&table),
        Err(_) => {
            let mut parts: Vec<(usize, String)> = Vec::new();
            let mut after_blank = true;
            for (number, line) in text.lines().enumerate() {
                if line.trim().is_empty() {
                    after_blank = true;
                } else if after_blank {
                    parts.push((number + 1, format!("{line}\n")));
                    after_blank = false;
                } else {
                    parts.last_mut().unwrap().1.push_str(&format!("{line}\n"));
                }
            }
            for (start, part) in parts {
                let table = part.parse::<toml::Table>().map_err(|err| {
                    format!(
                        "this toml does not parse, so its commands cannot be read \
                         (the part from line {start} of the block): {err}"
                    )
                })?;
                strings.extend(command_strings(&table));
            }
        }
    }
    for string in strings {
        let first = string.lines().next().unwrap_or("");
        let line = text
            .lines()
            .position(|l| !l.trim_start().starts_with('#') && l.contains(first))
            .map_or(1, |p| p + 1);
        texts.push((line, string));
    }
    Ok(texts)
}

fn commands_in_docs() -> (Vec<Found>, Vec<String>) {
    let mut found = Vec::new();
    let mut unreadable = Vec::new();
    let mut add = |source, page: &str, line, text: &str| {
        for text in commands_in(text) {
            found.push(Found {
                source,
                page: page.to_string(),
                line,
                text,
            });
        }
    };
    for path in readme_and_docs() {
        let page = path.strip_prefix(repo()).unwrap().display().to_string();
        if page == "docs/cli.md" {
            continue;
        }
        let text = read(&path);
        for fence in fences(&text) {
            match fence.lang.as_str() {
                "sh" | "bash" | "shell" | "console" | "" => {
                    for (line, command) in logical_lines(&fence.body, fence.line) {
                        add(Source::Fence, &page, line, strip_comment(&command));
                    }
                }
                "toml" => match toml_texts(&fence.body) {
                    Ok(texts) => {
                        for (line, text) in texts {
                            add(Source::Fence, &page, fence.line - 1 + line, &text);
                        }
                    }
                    Err(err) => unreadable.push(format!("  {page}:{}\n      {err}", fence.line)),
                },
                _ => {}
            }
        }
        for span in inline_spans(&text) {
            add(
                Source::Span,
                &page,
                span.line,
                &span.text.replace("\\|", "|"),
            );
        }
    }

    match toml_texts(&read(&repo().join("extras/config.toml"))) {
        Ok(texts) => {
            for (line, text) in texts {
                add(Source::ExtrasConfig, "extras/config.toml", line, &text);
            }
        }
        Err(err) => unreadable.push(format!("  extras/config.toml\n      {err}")),
    }

    let mut scripts: Vec<_> = std::fs::read_dir(repo().join("extras/scripts"))
        .expect("read extras/scripts")
        .map(|entry| entry.expect("extras/scripts entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "sh"))
        .collect();
    scripts.sort();
    for path in scripts {
        let page = path.strip_prefix(repo()).unwrap().display().to_string();
        for (line, command) in logical_lines(&read(&path), 1) {
            add(Source::ExtrasScript, &page, line, strip_comment(&command));
        }
    }
    (found, unreadable)
}

/// The words of a shell command up to the first `|`, `&&`, `;`, `>`, `2>` or
/// comment, with quotes and backslashes resolved. A `<placeholder>`, also inside
/// a word, stays whole and its `>` is not a redirect.
fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut placeholder = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), c) => word.push(c),
            (Some(_), '\\') => match chars.peek() {
                Some(&next) if matches!(next, '"' | '\\' | '$' | '`') => {
                    word.push(next);
                    chars.next();
                }
                _ => word.push('\\'),
            },
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    word.push(next);
                    started = true;
                }
            }
            (None, '<') => {
                placeholder = true;
                started = true;
                word.push(c);
            }
            (None, '>') if placeholder => {
                placeholder = false;
                word.push(c);
            }
            (None, c) if c.is_whitespace() => {
                placeholder = false;
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (None, '#') if !started => break,
            (None, '|' | ';' | '&' | '>') => {
                if c == '>' && matches!(word.as_str(), "1" | "2") {
                    word.clear();
                    started = false;
                }
                break;
            }
            (None, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// Where the words of a command stand in the clap tree.
struct Walk {
    /// The word where a subcommand, or the action after `msg action`, goes.
    verb_slot: Option<usize>,
    /// Every word after `driftwm` is a subcommand or a global flag.
    only_subcommands: bool,
}

/// Follows `words` down the clap tree. A flag and its value are no position.
fn walk_words(words: &[String]) -> Walk {
    let mut root = crate::Cli::command();
    root.build();
    let mut cmd = &root;
    let mut walk = Walk {
        verb_slot: None,
        only_subcommands: true,
    };
    let mut i = 1;
    while i < words.len() {
        let word = &words[i];
        if word == "--" {
            walk.only_subcommands = false;
            break;
        }
        if word.len() > 1 && word.starts_with('-') {
            let arg = match word.strip_prefix("--") {
                Some(long) => {
                    let long = long.split('=').next().unwrap_or("");
                    cmd.get_arguments().find(|a| a.get_long() == Some(long))
                }
                None => word
                    .chars()
                    .nth(1)
                    .and_then(|c| cmd.get_arguments().find(|a| a.get_short() == Some(c))),
            };
            match arg {
                Some(arg) => {
                    // `--json` keeps a prefix a prefix; a flag with a value ends it.
                    walk.only_subcommands &= arg.is_global_set() && !takes_value(arg);
                    let attached =
                        word.contains('=') || (!word.starts_with("--") && word.len() > 2);
                    if takes_value(arg) && !attached {
                        i += 1;
                    }
                }
                // Unknown: clap says so, and what follows can't be placed.
                None => {
                    walk.only_subcommands = false;
                    break;
                }
            }
        } else if subcommands(cmd).next().is_some() {
            match cmd.find_subcommand(word) {
                Some(sub) => cmd = sub,
                None => {
                    walk.verb_slot = Some(i);
                    walk.only_subcommands = false;
                    break;
                }
            }
        } else {
            walk.only_subcommands = false;
            if cmd.get_name() == "action" {
                walk.verb_slot = Some(i);
                break;
            }
        }
        i += 1;
    }
    walk
}

/// `words` with each `<name>` through `PLACEHOLDERS`; `Ok(None)` when a name
/// stands where a subcommand or an action goes, so there is nothing to check.
fn fill_placeholders(
    words: &[String],
    verb_slot: Option<usize>,
) -> Result<Option<Vec<String>>, String> {
    static NAME: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"<([^<>\s]+)>").unwrap());
    let mut filled = Vec::new();
    for (index, word) in words.iter().enumerate() {
        if !NAME.is_match(word) {
            filled.push(word.clone());
            continue;
        }
        let whole = NAME.find(word).is_some_and(|m| m.as_str() == word);
        if whole && verb_slot == Some(index) {
            return Ok(None);
        }
        let mut unknown = None;
        let value = NAME.replace_all(word, |caps: &regex::Captures| {
            match PLACEHOLDERS.iter().find(|(name, _)| *name == &caps[1]) {
                Some((_, value)) => value.to_string(),
                None => {
                    unknown = Some(caps[1].to_string());
                    String::new()
                }
            }
        });
        if let Some(name) = unknown {
            return Err(format!(
                "the placeholder <{name}> is not in PLACEHOLDERS in src/tests/cli_docs.rs"
            ));
        }
        filled.push(value.into_owned());
    }
    Ok(Some(filled))
}

/// Parses one command against the clap tree. A prefix made of subcommands only
/// (`driftwm msg`, `driftwm msg action`) is valid when `--help` is what clap
/// answers. An `action` also goes through the parser the compositor uses.
fn check_command(words: &[String]) -> Result<(), String> {
    let matches = match crate::Cli::command().try_get_matches_from(words) {
        Ok(matches) => matches,
        Err(err) => {
            if matches!(
                err.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) {
                return Ok(());
            }
            let missing = matches!(
                err.kind(),
                ErrorKind::MissingSubcommand
                    | ErrorKind::MissingRequiredArgument
                    | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            );
            let mut with_help = words.to_vec();
            with_help.push("--help".to_string());
            let help = crate::Cli::command().try_get_matches_from(with_help);
            let is_help = help.is_err_and(|e| e.kind() == ErrorKind::DisplayHelp);
            if missing && is_help && walk_words(words).only_subcommands {
                return Ok(());
            }
            let message: Vec<String> = err
                .to_string()
                .lines()
                .take_while(|line| !line.starts_with("Usage:"))
                .map(|line| line.trim().to_string())
                .filter(|line| !line.is_empty())
                .collect();
            return Err(message.join(" "));
        }
    };
    let spec = matches
        .subcommand_matches("msg")
        .and_then(|msg| msg.subcommand_matches("action"))
        .and_then(|action| action.get_many::<String>("spec"));
    if let Some(spec) = spec {
        let spec = spec.cloned().collect::<Vec<_>>().join(" ");
        driftwm::config::parse_action(&spec)
            .map_err(|err| format!("`{spec}` is not an action: {err}"))?;
    }
    Ok(())
}

enum Outcome {
    /// Nothing to check: a shell expansion, or a placeholder for a verb.
    Skipped,
    Checked(Result<(), String>),
}

/// Checks the words of one command. A word with `$` or a backtick is what the
/// shell would fill in, not what the page says.
fn check_words(words: &[String]) -> Outcome {
    if words.iter().any(|w| w.contains(['$', '`'])) {
        return Outcome::Skipped;
    }
    match fill_placeholders(words, walk_words(words).verb_slot) {
        Ok(None) => Outcome::Skipped,
        Ok(Some(filled)) => Outcome::Checked(check_command(&filled)),
        Err(err) => Outcome::Checked(Err(err)),
    }
}

/// Every `driftwm` command on the README, on the pages of `docs/` (not the
/// generated `cli.md`) and in `extras/` parses against the CLI, and an action
/// after `msg action` is one the config parser accepts. Fix the command on the
/// page, or the CLI.
#[test]
fn commands_in_the_docs_parse() {
    let mut checked: Vec<(Source, usize)> = [
        Source::Fence,
        Source::Span,
        Source::ExtrasConfig,
        Source::ExtrasScript,
    ]
    .map(|source| (source, 0))
    .into();
    let (commands, unreadable) = commands_in_docs();
    let mut failures = unreadable;
    for found in commands {
        let Outcome::Checked(result) = check_words(&shell_words(&found.text)) else {
            continue;
        };
        checked
            .iter_mut()
            .find(|(s, _)| *s == found.source)
            .unwrap()
            .1 += 1;
        if let Err(err) = result {
            failures.push(format!(
                "  {}:{} ({:?}): `{}`\n      {err}",
                found.page, found.line, found.source, found.text
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} problem(s) with the commands on the pages:\n{}\n\
         Fix the command on the page, or the CLI, or add the placeholder to PLACEHOLDERS.",
        failures.len(),
        failures.join("\n")
    );
    // floors that catch a broken extractor
    let minimum = |source| match source {
        Source::Fence => 10,
        Source::Span => 30,
        Source::ExtrasConfig | Source::ExtrasScript => 1,
    };
    for (source, count) in checked {
        assert!(
            count >= minimum(source),
            "only {count} commands found in {source:?}, at least {} expected: the extractor is broken or, if pages really lost commands, lower the minimum here",
            minimum(source)
        );
    }
}

fn toml_commands_fail(toml: &str) -> bool {
    toml_texts(toml)
        .unwrap()
        .iter()
        .flat_map(|(_, text)| commands_in(text))
        .any(|command| {
            matches!(
                check_words(&shell_words(&command)),
                Outcome::Checked(Err(_))
            )
        })
}

#[test]
fn a_binding_string_is_read_as_a_command_and_checked() {
    let good = r#""mod+x" = "spawn driftwm msg action zoom-to-fit""#;
    let found: Vec<_> = toml_texts(good)
        .unwrap()
        .iter()
        .flat_map(|(_, text)| commands_in(text))
        .collect();
    assert_eq!(found, ["driftwm msg action zoom-to-fit"]);
    assert!(!toml_commands_fail(good));
    assert!(toml_commands_fail(
        r#""mod+x" = "spawn driftwm msg action zoom-to-fitt""#
    ));
}

#[test]
fn a_rule_title_is_no_command() {
    let rule = "[[window_rules]]\ntitle = \"driftwm settings\"\n";
    assert!(toml_texts(rule).unwrap().is_empty());
}

#[test]
fn a_comment_span_in_toml_is_read() {
    let toml = "name = \"eDP-1\"  # `driftwm msg state` lists them\n";
    assert_eq!(
        toml_texts(toml).unwrap(),
        [(1, "driftwm msg state".to_string())]
    );
}

#[test]
fn a_hot_corner_command_is_checked() {
    let toml = "[outputs.hot_corners]\nbottom_left = \"spawn driftwm msg action zoom-to-fitt\"\n";
    assert!(toml_commands_fail(toml));
}

#[test]
fn toml_that_does_not_parse_is_an_error() {
    assert!(toml_texts("key = = 1").is_err());
    let err = toml_texts("a = 1\n  \na = 2\n\nkey = = 1\n").unwrap_err();
    assert!(err.contains("part from line 5"), "{err}");
}

#[test]
fn a_block_of_parts_that_repeat_a_key_is_read_part_by_part() {
    let parts = "x = \"spawn driftwm msg state\"\n\nx = \"spawn driftwm msg layoutt\"\n";
    assert!(toml_texts(parts).is_ok());
    assert!(toml_commands_fail(parts));
}

#[test]
fn an_autostart_entry_is_checked() {
    assert!(toml_commands_fail("autostart = [\"driftwm msg statee\"]"));
    assert!(!toml_commands_fail("autostart = [\"driftwm msg state\"]"));
}

#[test]
fn a_hash_inside_a_word_or_quote_is_no_comment() {
    assert_eq!(
        strip_comment("driftwm msg focus --id#3"),
        "driftwm msg focus --id#3"
    );
    let quoted = "swayidle t 'driftwm msg action zoom-to-fit # x'";
    assert_eq!(strip_comment(quoted), quoted);
    assert_eq!(strip_comment("driftwm msg state # x"), "driftwm msg state ");
}

#[test]
fn a_quoted_word_that_begins_with_driftwm_is_prose_unless_it_is_a_command() {
    assert!(commands_in("notify-send \"driftwm reloaded\"").is_empty());
    assert_eq!(
        commands_in("notify-send \"driftwm msg state\""),
        ["driftwm msg state"]
    );
}

#[test]
fn a_command_ends_where_its_substitution_or_quote_ends() {
    let outcomes = |line: &str| -> Vec<Outcome> {
        commands_in(line)
            .iter()
            .map(|c| check_words(&shell_words(c)))
            .collect()
    };
    let ok = |line: &str| {
        let found = outcomes(line);
        !found.is_empty() && found.iter().all(|o| matches!(o, Outcome::Checked(Ok(()))))
    };
    let fails = |line: &str| {
        let found = outcomes(line);
        !found.is_empty() && found.iter().any(|o| matches!(o, Outcome::Checked(Err(_))))
    };
    assert_eq!(commands_in("x=$(driftwm msg layout --short)").len(), 1);
    assert!(ok("x=$(driftwm msg layout --short)"));
    assert!(ok("x=`driftwm msg state`"));
    assert!(fails("x=$(driftwm msg layoutt)"));
    assert!(ok(r#"notify-send "Layout: $(driftwm msg layout --short)""#));
    assert!(ok(r#"x="$(driftwm msg cursor)""#));
    assert!(fails(r#"notify-send "`driftwm msg layoutt`""#));
    assert_eq!(
        commands_in(r#"swayidle timeout 300 "driftwm msg focus \"Mozilla Firefox\"""#),
        [r#"driftwm msg focus "Mozilla Firefox""#]
    );
    let words = shell_words(
        &commands_in(r#"swayidle timeout 300 "driftwm msg focus \"Mozilla Firefox\"""#)[0],
    );
    assert_eq!(words, ["driftwm", "msg", "focus", "Mozilla Firefox"]);
    assert_eq!(
        commands_in("swayidle -w timeout 300 'sleep 1; driftwm msg action zoom-to-fit' resume 'x'"),
        ["driftwm msg action zoom-to-fit"]
    );
    assert_eq!(
        commands_in(r#"sh -c "notify-send \"hi\"; driftwm msg focus \"a b\"""#),
        [r#"driftwm msg focus "a b""#]
    );
    assert!(ok(
        r#"sh -c "notify-send \"hi\"; driftwm msg focus \"a b\"""#
    ));
    assert_eq!(
        commands_in(r#"sh -c "driftwm msg focus \\ x""#),
        [r"driftwm msg focus \ x"]
    );
    assert_eq!(
        commands_in(r#"notify-send "driftwm --check-config""#),
        ["driftwm --check-config"]
    );
    assert_eq!(
        commands_in(r#"echo $(driftwm msg focus \"a\") done"#),
        [r#"driftwm msg focus \"a\""#]
    );
    assert_eq!(
        commands_in("dbus-run-session driftwm --backend winit"),
        ["driftwm --backend winit"]
    );
}

#[test]
fn commands_are_found_where_a_shell_starts_one() {
    let found = |text: &str| commands_in(text);
    assert_eq!(found("sleep 1 && driftwm msg state"), ["driftwm msg state"]);
    assert_eq!(
        found("swayidle -w timeout 300 'driftwm msg action zoom-to-fit' resume x"),
        ["driftwm msg action zoom-to-fit"]
    );
    assert_eq!(
        found("RUST_LOG=debug driftwm --backend winit"),
        ["driftwm --backend winit"]
    );
    assert_eq!(
        found("$ driftwm --check-config"),
        ["driftwm --check-config"]
    );
    assert!(found("pacman -S driftwm xwayland-satellite").is_empty());
    assert!(found("driftwm-session start").is_empty());
}

#[test]
fn a_missing_argument_passes_only_for_a_prefix_of_subcommands() {
    let ok = |line: &str| matches!(check_words(&shell_words(line)), Outcome::Checked(Ok(())));
    assert!(ok("driftwm msg"));
    assert!(ok("driftwm msg action"));
    assert!(ok("driftwm msg screenshot region"));
    assert!(ok("driftwm --version"));
    assert!(ok("driftwm msg focus --help"));
    assert!(!ok("driftwm msg bookmark --delete"));
    assert!(!ok("driftwm msg relaunch-command --label notes"));
    assert!(!ok("driftwm msg bookmark inbox 500"));
    assert!(!ok("driftwm msg screenshot region -o shot.png"));
}

#[test]
fn a_placeholder_is_a_verb_only_where_a_subcommand_goes() {
    let skipped = |line: &str| matches!(check_words(&shell_words(line)), Outcome::Skipped);
    assert!(skipped("driftwm msg <command> --help"));
    assert!(skipped("driftwm msg --json <command>"));
    assert!(skipped("driftwm msg screenshot <target>"));
    assert!(skipped("driftwm msg action <action>"));
    assert!(!skipped("driftwm --config <path>"));
    assert!(!skipped("driftwm msg move --id=<ID>"));
}

#[test]
fn docs_cli_md_is_up_to_date() {
    let rendered = render();
    if std::env::var_os("UPDATE_CLI_DOCS").is_some() {
        std::fs::write(DOCS_PATH, &rendered).expect("write docs/cli.md");
        return;
    }
    let current = std::fs::read_to_string(DOCS_PATH).unwrap_or_default();
    assert!(
        rendered == current,
        "docs/cli.md is out of date with the clap CLI definition.\n\
         Regenerate with:\n    UPDATE_CLI_DOCS=1 cargo test docs_cli_md_is_up_to_date"
    );
}

fn render() -> String {
    // clap only adds its auto-generated args when the command is built, and
    // `--version` is one of them.
    let mut cmd = crate::Cli::command();
    cmd.build();
    let mut out = String::from(INTRO);
    render_command(&mut out, &cmd, &[], &[]);
    format!("{}\n", out.trim_end())
}

/// Render one command, then recurse into its subcommands. `path` is the chain of
/// ancestor names; `shown_globals` are ids of global args already listed by an
/// ancestor (clap propagates globals to children — list each only once).
fn render_command(out: &mut String, cmd: &Command, path: &[String], shown_globals: &[String]) {
    let full: Vec<String> = path
        .iter()
        .cloned()
        .chain([cmd.get_name().to_string()])
        .collect();
    let title = full.join(" ");
    let level = (full.len() + 1).min(6);
    out.push_str(&format!("{} `{}`\n\n", "#".repeat(level), title));

    out.push_str("```\n");
    out.push_str(&usage_line(cmd, &title, shown_globals));
    out.push_str("\n```\n\n");

    if let Some(about) = cmd.get_long_about().or_else(|| cmd.get_about()) {
        out.push_str(about.to_string().trim_end());
        out.push_str("\n\n");
    }

    let mut child_globals = shown_globals.to_vec();
    let mut opts = String::new();
    for arg in visible_args(cmd) {
        if arg.is_global_set() {
            let id = arg.get_id().as_str().to_string();
            if shown_globals.contains(&id) {
                continue;
            }
            child_globals.push(id);
        }
        // Positionals appear in the usage line; only list them here when they
        // carry help worth repeating.
        if arg.is_positional() && arg.get_help().is_none() {
            continue;
        }
        opts.push_str(&format!("- `{}`", arg_signature(arg)));
        if let Some(help) = arg.get_help() {
            opts.push_str(&format!(": {}", help.to_string().trim()));
        }
        if let Some(default) = default_value(arg) {
            opts.push_str(&format!(" (default: `{default}`)"));
        }
        opts.push('\n');
    }
    if !opts.is_empty() {
        out.push_str(&opts);
        out.push('\n');
    }

    out.push_str("```bash\n");
    for line in examples(&title) {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str("```\n\n");

    // Only a long subcommand list needs an index; a handful reads fine inline.
    if subcommands(cmd).count() > 3 {
        out.push_str(&subcommand_table(cmd, &full));
    }

    for sub in subcommands(cmd) {
        render_command(out, sub, &full, &child_globals);
    }
}

/// The example block for one section. Missing entries are a hard error so a new
/// command can't ship without a runnable invocation.
fn examples(title: &str) -> &'static [&'static str] {
    EXAMPLES
        .iter()
        .find(|(name, _)| *name == title)
        .map(|(_, lines)| *lines)
        .unwrap_or_else(|| panic!("add a `{title}` entry to EXAMPLES in src/tests/cli_docs.rs"))
}

/// A verb | summary | link table over `cmd`'s subcommands, for jumping into a
/// long list of sections.
fn subcommand_table(cmd: &Command, path: &[String]) -> String {
    let mut table = String::from("| Command | Description |\n| --- | --- |\n");
    for sub in subcommands(cmd) {
        let name = sub.get_name();
        let anchor = path
            .iter()
            .map(String::as_str)
            .chain([name])
            .collect::<Vec<_>>()
            .join("-")
            .to_lowercase();
        let about = sub
            .get_about()
            .map(|a| a.to_string().replace('\n', " "))
            .unwrap_or_default();
        table.push_str(&format!("| [`{name}`](#{anchor}) | {} |\n", about.trim()));
    }
    table.push('\n');
    table
}

/// A command's arguments, minus clap's auto-generated `--help`.
fn visible_args(cmd: &Command) -> impl Iterator<Item = &Arg> {
    cmd.get_arguments().filter(|a| a.get_id() != "help")
}

/// A command's real subcommands, minus clap's auto-generated `help`.
fn subcommands(cmd: &Command) -> impl Iterator<Item = &Command> {
    cmd.get_subcommands().filter(|s| s.get_name() != "help")
}

/// `driftwm msg move [OPTIONS] [X] [Y]` — the full path, an options marker, each
/// positional's value token, and a subcommand slot. Globals an ancestor already
/// listed don't earn the marker, matching where they're documented.
fn usage_line(cmd: &Command, title: &str, shown_globals: &[String]) -> String {
    let mut s = title.to_string();
    let own_option =
        |a: &Arg| !a.is_positional() && !shown_globals.iter().any(|g| g == a.get_id().as_str());
    if visible_args(cmd).any(own_option) {
        s.push_str(" [OPTIONS]");
    }
    for arg in visible_args(cmd).filter(|a| a.is_positional()) {
        s.push(' ');
        s.push_str(&positional_token(arg));
    }
    if subcommands(cmd).next().is_some() {
        s.push(' ');
        s.push_str(if cmd.is_subcommand_required_set() {
            "<COMMAND>"
        } else {
            "[COMMAND]"
        });
    }
    s
}

fn value_name(arg: &Arg) -> String {
    arg.get_value_names()
        .and_then(|v| v.first())
        .map(|s| s.to_string())
        .unwrap_or_else(|| arg.get_id().as_str().to_uppercase())
}

/// `[X]` / `<SPEC>...` for a positional, honouring required and multi-value.
fn positional_token(arg: &Arg) -> String {
    let name = value_name(arg);
    let repeated = arg.get_num_args().is_some_and(|r| r.max_values() > 1);
    let dots = if repeated { "..." } else { "" };
    if arg.is_required_set() {
        format!("<{name}>{dots}")
    } else {
        format!("[{name}]{dots}")
    }
}

/// `--json`, `-o, --output <OUTPUT>`, or a positional's value token.
fn arg_signature(arg: &Arg) -> String {
    if arg.is_positional() {
        return positional_token(arg);
    }
    let mut s = String::new();
    if let Some(short) = arg.get_short() {
        s.push_str(&format!("-{short}, "));
    }
    if let Some(long) = arg.get_long() {
        s.push_str(&format!("--{long}"));
    }
    if takes_value(arg) {
        s.push_str(&format!(" <{}>", value_name(arg)));
    }
    s
}

fn takes_value(arg: &Arg) -> bool {
    matches!(
        arg.get_action(),
        clap::ArgAction::Set | clap::ArgAction::Append
    )
}

fn default_value(arg: &Arg) -> Option<String> {
    // Building the command gives every flag an implicit `false`; only an arg
    // that takes a value has a default worth printing.
    if !takes_value(arg) {
        return None;
    }
    let defaults = arg.get_default_values();
    (!defaults.is_empty()).then(|| {
        defaults
            .iter()
            .map(|v| v.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(",")
    })
}
