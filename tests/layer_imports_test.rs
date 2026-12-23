//! Which of the compositor's directories may use which. The check reads the
//! source text, so it sees the paths a file names, not what a `DriftWm` method
//! it calls uses in turn. The same goes for the one file that may draw under a
//! multi-GPU frame.

use std::path::{Path, PathBuf};

use regex::Regex;

/// A directory of `src/`, and the ones it may not use.
const BANNED: [(&str, &[&str]); 4] = [
    ("grabs", &["backend", "render", "handlers", "ipc"]),
    ("render", &["input", "grabs", "ipc"]),
    ("backend", &["handlers", "grabs", "ipc"]),
    ("ipc", &["backend", "handlers", "input", "grabs"]),
];

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            files.push(path);
        }
    }
    files
}

/// `source` without its `//` comments, line for line.
fn code(source: &str) -> String {
    source
        .lines()
        .map(|line| line.split("//").next().unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The first names of a `{…}` group, given what follows its opening brace, with
/// their offsets.
fn group_names(group: &str) -> Vec<(usize, &str)> {
    let name = Regex::new(r"^\w+").unwrap();
    let mut names = Vec::new();
    let mut depth = 1;
    let mut starts_item = true;
    for (at, c) in group.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 1 => starts_item = true,
            c if starts_item && !c.is_whitespace() => {
                starts_item = false;
                names.extend(name.find(&group[at..]).map(|m| (at, m.as_str())));
            }
            _ => {}
        }
        if depth == 0 {
            break;
        }
    }
    names
}

/// What `layer` may not name in `source`, as `(line, message)`. None of the
/// four has a submodule named like a directory it may not use, so `super::` in
/// front of such a name is always the crate root.
fn violations(layer: &str, banned: &[&str], source: &str) -> Vec<(usize, String)> {
    let code = code(source);
    let line = |at: usize| code[..at].matches('\n').count() + 1;
    let path = Regex::new(r"\b(crate|super)\s*::\s*(?:super\s*::\s*)*(\w+|\{|\*)").unwrap();
    let mut found = Vec::new();
    for c in path.captures_iter(&code) {
        let next = c.get(2).unwrap();
        let names = match next.as_str() {
            "{" => group_names(&code[next.end()..])
                .into_iter()
                .map(|(at, name)| (next.end() + at, name))
                .collect(),
            "*" if &c[1] == "crate" => {
                let message = "imports crate::*, which hides what it uses: name the paths";
                found.push((line(next.start()), message.to_string()));
                continue;
            }
            name => vec![(next.start(), name)],
        };
        for (at, name) in names {
            if banned.contains(&name) {
                let message = format!(
                    "imports crate::{name}: {layer} may not use {name}. Move the shared code \
                     to state/ or the lib, or call a DriftWm method."
                );
                found.push((line(at), message));
            }
        }
    }
    for renamed in Regex::new(r"\bcrate\s+as\b").unwrap().find_iter(&code) {
        let message = "renames crate, which hides what it uses: name the paths";
        found.push((line(renamed.start()), message.to_string()));
    }
    found
}

#[test]
fn no_directory_uses_one_it_may_not() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = Vec::new();
    for (layer, banned) in BANNED {
        let files = rust_files(&root.join("src").join(layer));
        assert!(!files.is_empty(), "no source in src/{layer}");
        for file in files {
            let source = std::fs::read_to_string(&file).unwrap();
            let shown = file.strip_prefix(root).unwrap().display();
            for (line, message) in violations(layer, banned, &source) {
                found.push(format!("{shown}:{line} {message}"));
            }
        }
    }
    assert!(found.is_empty(), "\n{}", found.join("\n"));
}

/// `MultiFrame` hands out the `GlesFrame` under it through `AsMut`, and no lint
/// can ban that for one type.
#[test]
fn only_the_bridge_draws_under_a_multi_gpu_frame() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let bypass = Regex::new(r"\bframe\s*\.\s*as_mut\(\)").unwrap();
    let mut found = Vec::new();
    for file in rust_files(&root.join("src")) {
        let code = code(&std::fs::read_to_string(&file).unwrap());
        let shown = file.strip_prefix(root).unwrap();
        for m in bypass.find_iter(&code) {
            let line = code[..m.start()].matches('\n').count() + 1;
            found.push((shown.to_path_buf(), line));
        }
    }
    let (bridge, elsewhere): (Vec<_>, Vec<_>) = found
        .into_iter()
        .partition(|(file, _)| file == Path::new("src/render/bridge.rs"));
    assert!(
        !bridge.is_empty(),
        "the bridge no longer calls frame.as_mut()"
    );
    let elsewhere: Vec<String> = elsewhere
        .iter()
        .map(|(file, line)| {
            format!(
                "{}:{line} calls frame.as_mut(): what is drawn there never reaches an output on \
                 another GPU. Draw through render::bridge::draw_bridged.",
                file.display()
            )
        })
        .collect();
    assert!(elsewhere.is_empty(), "\n{}", elsewhere.join("\n"));
}

#[test]
fn every_way_to_write_a_path_is_seen() {
    let lines = |source| -> Vec<usize> {
        violations("grabs", &["render", "ipc"], source)
            .into_iter()
            .map(|(line, _)| line)
            .collect()
    };
    for (source, expected) in [
        ("use crate::render::blur;", vec![1]),
        ("use crate::render;", vec![1]),
        ("fn f() {\n    crate::ipc::send();\n}", vec![2]),
        ("use super::super::render::blur;", vec![1]),
        (
            "use crate::{\n    state::{DriftWm, render},\n    render::blur,\n    ipc,\n};",
            vec![3, 4],
        ),
        ("use super::{super::render, Grab};", vec![1]),
        ("use crate::*;", vec![1]),
        ("use crate as root;", vec![1]),
        (
            "// crate::render draws it\nuse crate::state; // not crate::ipc",
            vec![],
        ),
        ("use crate::state::render::Thing;", vec![]),
        ("use crate::render_state;", vec![]),
        ("use super::*;", vec![]),
    ] {
        assert_eq!(lines(source), expected, "{source}");
    }
}
