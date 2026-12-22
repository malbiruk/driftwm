//! The paths and the fall-back order the pages name, against the code. The pure
//! variants of the path functions get the strings the pages write (`~`,
//! `$XDG_CONFIG_HOME`, ...), so no test sets an environment variable.

use std::path::{Path, PathBuf};

use regex::Regex;

use super::docs_common::{REFERENCE, collapsed, inline_spans, read, repo, tables};
use crate::input::actions::{LAUNCHER_FALLBACKS, TERMINAL_FALLBACKS};
use crate::ipc::protocol::socket_path_in;
use crate::state::persistence::STATE_FILE_NAME;
use crate::state::state_file_dir_for;
use driftwm::config::config_path_in;
use driftwm::session::default_session_path_in;

fn page(name: &str) -> String {
    collapsed(&read(&repo().join(name)))
}

struct Row {
    page: &'static str,
    what: &'static str,
    /// Where the page speaks of the path, for the line in a message.
    needle: &'static str,
    result: PathBuf,
}

fn rows() -> Vec<Row> {
    let home = Some(Path::new("~"));
    vec![
        Row {
            page: "docs/config-file.md",
            what: "the config file under XDG_CONFIG_HOME",
            needle: "driftwm/config.toml",
            result: Path::new("$XDG_CONFIG_HOME").join(
                config_path_in(Some("/xdg"), Some("~"))
                    .strip_prefix("/xdg")
                    .expect("the config file is below XDG_CONFIG_HOME"),
            ),
        },
        Row {
            page: "docs/config-file.md",
            what: "the config file under the home folder",
            needle: "driftwm/config.toml",
            result: config_path_in(None, Some("~")),
        },
        Row {
            page: "docs/session.md",
            what: "the session file under the home folder",
            needle: "session.json",
            result: default_session_path_in(None, home).unwrap(),
        },
        Row {
            page: "docs/ipc-protocol.md",
            what: "the socket",
            needle: "ipc-<WAYLAND_DISPLAY>",
            result: socket_path_in(Path::new("$XDG_RUNTIME_DIR"), "<WAYLAND_DISPLAY>"),
        },
        Row {
            page: "docs/ipc-protocol.md",
            what: "the socket in a shell line",
            needle: "ipc-$WAYLAND_DISPLAY",
            result: socket_path_in(Path::new("$XDG_RUNTIME_DIR"), "$WAYLAND_DISPLAY"),
        },
        Row {
            page: "docs/ipc-protocol.md",
            what: "the state file",
            needle: "driftwm/state",
            result: state_file_dir_for("udev", Some(PathBuf::from("$XDG_RUNTIME_DIR")))
                .expect("a udev instance has a state folder")
                .join(STATE_FILE_NAME),
        },
    ]
}

#[test]
fn paths_the_pages_write_are_the_ones_the_code_builds() {
    let rows = rows();
    let mut problems = Vec::new();
    for row in &rows {
        let written = row.result.to_string_lossy();
        if !page(row.page).contains(&*written) {
            let raw = read(&repo().join(row.page));
            let line = raw
                .lines()
                .position(|line| line.contains(row.needle))
                .map_or(String::new(), |at| format!(":{}", at + 1));
            problems.push(format!(
                "{}{line}: {} is `{written}` in the code, and the page does not write it: \
                 correct the page",
                row.page, row.what
            ));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn a_relative_xdg_state_home_is_ignored_and_the_page_says_so() {
    let home = Some(Path::new("~"));
    assert_eq!(
        default_session_path_in(Some(Path::new("state")), home),
        default_session_path_in(None, home),
        "a relative XDG_STATE_HOME falls back to the home folder"
    );
    assert_eq!(default_session_path_in(None, None), None);
    // The page tells the home form in full and the other as "below" the variable,
    // so the two must differ only in the folder.
    let below = |path: PathBuf, base: &str| {
        path.strip_prefix(base)
            .expect("the session file is below its base")
            .to_path_buf()
    };
    assert_eq!(
        below(
            default_session_path_in(Some(Path::new("/state")), home).unwrap(),
            "/state"
        ),
        below(
            default_session_path_in(None, home).unwrap(),
            "~/.local/state"
        ),
    );
    let text = page("docs/session.md");
    let sentence = text
        .split(". ")
        .find(|sentence| sentence.contains("$XDG_STATE_HOME"))
        .expect("docs/session.md names `$XDG_STATE_HOME`");
    assert!(
        sentence.contains("absolute"),
        "docs/session.md: the sentence on `$XDG_STATE_HOME` must say \"absolute\": the variable \
         counts only as an absolute path (default_session_path_in in src/session.rs ignores a \
         relative one). Add that to the sentence: {sentence:?}"
    );
}

#[test]
fn a_relative_xdg_config_home_is_ignored_and_the_page_says_so() {
    assert_eq!(
        config_path_in(Some("rel"), Some("/home/u")),
        config_path_in(None, Some("/home/u")),
        "a relative XDG_CONFIG_HOME falls back to the home folder"
    );
    let text = page("docs/config-file.md");
    let sentence = text
        .split(". ")
        .find(|sentence| sentence.contains("$XDG_CONFIG_HOME"))
        .expect("docs/config-file.md names `$XDG_CONFIG_HOME`");
    assert!(
        sentence.contains("absolute"),
        "docs/config-file.md: the sentence on `$XDG_CONFIG_HOME` must say \"absolute\": the \
         variable counts only as an absolute path (config_path_in in src/config/toml.rs ignores \
         a relative or empty one). Add that to the sentence: {sentence:?}"
    );
}

#[test]
fn a_window_on_another_desktop_has_no_state_file_as_the_page_says() {
    assert_eq!(
        state_file_dir_for("winit", Some(PathBuf::from("/run/user/1"))),
        None
    );
    assert!(
        page("docs/ipc-protocol.md").contains("on another desktop doesn't write it"),
        "docs/ipc-protocol.md: the state file is written only by the udev backend \
         (state_file_dir_for in src/state/persistence.rs): the page must say that a driftwm in a \
         window on another desktop \"doesn't write it\""
    );
}

/// The text of the reference as running text: each comment line without its
/// `# #`, so that the line numbers stay those of the file.
fn reference_text() -> String {
    REFERENCE
        .lines()
        .map(|line| line.trim_start_matches(['#', ' ']))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The lists that follow `$<variable>` in a text, as `$TERMINAL, a, b and c` or
/// `$TERMINAL, or the first of a, b, and c`: the line of each and its names. The
/// list ends at the first thing that is no name after a separator.
fn lists_after(text: &str, variable: &str) -> Vec<(usize, Vec<String>)> {
    let start = Regex::new(&format!(r"\${variable}`?,\s+(?:or\s+the\s+first\s+of\s+)?")).unwrap();
    let name = Regex::new(r"^`?([a-z][a-z0-9-]*)`?").unwrap();
    let separator = Regex::new(r"^(?:,\s+(?:and\s+|or\s+)?|\s+(?:and|or)\s+)").unwrap();
    let mut lists = Vec::new();
    for found in start.find_iter(text) {
        let mut rest = &text[found.end()..];
        let mut names = Vec::new();
        while let Some(caught) = name.captures(rest) {
            names.push(caught[1].to_string());
            rest = &rest[caught.get(0).unwrap().end()..];
            match separator.find(rest) {
                Some(sep) => rest = &rest[sep.end()..],
                None => break,
            }
        }
        let line = text[..found.start()].matches('\n').count() + 1;
        lists.push((line, names));
    }
    lists
}

#[test]
fn terminal_and_launcher_fall_backs_are_the_lists_the_code_tries_in_order() {
    let first_words = |list: &[&str]| -> Vec<String> {
        list.iter()
            .map(|command| command.split_whitespace().next().unwrap().to_string())
            .collect()
    };
    let sources = [
        ("docs/install.md", read(&repo().join("docs/install.md"))),
        ("docs/actions.md", read(&repo().join("docs/actions.md"))),
        ("config.reference.toml", reference_text()),
    ];
    let mut problems = Vec::new();
    for (what, variable, code) in [
        ("terminal", "TERMINAL", first_words(&TERMINAL_FALLBACKS)),
        ("launcher", "LAUNCHER", first_words(&LAUNCHER_FALLBACKS)),
    ] {
        for (name, text) in &sources {
            let lists: Vec<_> = lists_after(text, variable)
                .into_iter()
                .filter(|(_, names)| names.len() >= 3)
                .collect();
            if lists.is_empty() {
                problems.push(format!(
                    "{name}: no list of {what} fall-backs after `${variable}`: write it, in the \
                     order of src/input/actions.rs: {code:?}"
                ));
            }
            for (line, names) in lists {
                if names != code {
                    problems.push(format!(
                        "{name}:{line}: the {what} fall-backs are {names:?}, the code tries \
                         {code:?} (src/input/actions.rs): correct the text"
                    ));
                }
            }
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn the_terminal_and_launcher_rows_of_the_programs_table_start_with_the_first_fall_back() {
    let install = read(&repo().join("docs/install.md"));
    let table = tables(&install)
        .into_iter()
        .find(|table| table.header.first().is_some_and(|cell| cell == "Program"))
        .expect("a table with the header \"Program\" in docs/install.md");
    let mut problems = Vec::new();
    for (word, fallbacks) in [
        ("terminal", &TERMINAL_FALLBACKS[..]),
        ("launcher", &LAUNCHER_FALLBACKS[..]),
    ] {
        let row = table
            .rows
            .iter()
            .find(|(_, cells)| cells[0].contains(&format!("another {word}")))
            .unwrap_or_else(|| panic!("docs/install.md:{}: no row \"another {word}\"", table.line));
        let first = inline_spans(&row.1[0]).into_iter().next().map(|s| s.text);
        let wanted = fallbacks[0].split_whitespace().next().unwrap();
        if first.as_deref() != Some(wanted) {
            problems.push(format!(
                "docs/install.md:{}: the {word} row starts with {first:?}, but the first \
                 fall-back is `{wanted}` (src/input/actions.rs): correct the row",
                row.0
            ));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}
