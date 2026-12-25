//! What the set-up pages and the feature map say about the repo, against the repo.
//!
//! Not checked: the TIFF claims of the pages, the packages of the Fedora and Arch
//! lines, and the names of the fall-back terminals and launchers, which live in the
//! bin (`src/tests/docs_paths.rs` reads them).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use driftwm::config::{
    Action, Config, GestureConfigEntry, MouseAction, TOOLKIT_DEFAULTS, ThresholdAction,
};
use regex::Regex;

mod docs_common;
use docs_common::{REFERENCE, fences, headings, inline_spans, read, readme_and_docs, repo, tables};

/// Every page of the set-up part with its text: `README.md` and `docs/*.md`.
fn pages() -> Vec<(String, String)> {
    readme_and_docs()
        .into_iter()
        .map(|path| {
            let name = path
                .strip_prefix(repo())
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let text = read(&path);
            (name, text)
        })
        .collect()
}

fn page(name: &str) -> String {
    read(&repo().join(name))
}

/// The page text without web addresses, whose paths are other projects'.
fn without_urls(text: &str) -> String {
    Regex::new(r"https?://[^\s)>\]]*")
        .unwrap()
        .replace_all(text, " ")
        .into_owned()
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].matches('\n').count() + 1
}

fn cargo_toml() -> toml::Value {
    toml::from_str(&read(&repo().join("Cargo.toml"))).expect("Cargo.toml parses")
}

#[test]
fn the_rust_version_of_the_pages_is_the_one_in_cargo_toml() {
    let cargo = cargo_toml();
    let wanted = cargo["package"]["rust-version"]
        .as_str()
        .expect("package.rust-version in Cargo.toml");
    let phrase = Regex::new(r"\bRust\s+(\d+\.\d+)\s+or\s+newer").unwrap();
    let mut found = 0;
    let mut wrong = Vec::new();
    for (name, text) in pages() {
        for caught in phrase.captures_iter(&text) {
            found += 1;
            if &caught[1] != wanted {
                wrong.push(format!(
                    "{name}:{}: \"Rust {} or newer\", but rust-version in Cargo.toml is {wanted}: \
                     change the page, or Cargo.toml if the page is right",
                    line_of(&text, caught.get(0).unwrap().start()),
                    &caught[1]
                ));
            }
        }
    }
    assert!(
        found >= 2,
        "found {found} \"Rust x.y or newer\", expected 2 or more"
    );
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn the_nixpkgs_release_of_the_nixos_page_is_the_one_ci_tests() {
    let workflow = read(&repo().join(".github/workflows/nix.yml"));
    let release = Regex::new(r"nixos-(\d+\.\d+)").unwrap();
    let tested: BTreeSet<&str> = release
        .captures_iter(&workflow)
        .map(|caught| caught.get(1).unwrap().as_str())
        .collect();
    assert_eq!(
        tested.len(),
        1,
        ".github/workflows/nix.yml names several nixos releases: {tested:?}"
    );
    let tested = tested.into_iter().next().unwrap();

    let text = page("docs/nixos.md");
    let promised =
        Regex::new(r"(?:NixOS|Home\s+Manager)\s+\(?(\d{2}\.\d{2})\s+or\s+newer").unwrap();
    let found: Vec<(usize, &str)> = promised
        .captures_iter(&text)
        .map(|caught| {
            (
                line_of(&text, caught.get(0).unwrap().start()),
                caught.get(1).unwrap().as_str(),
            )
        })
        .collect();
    assert!(
        found.len() >= 2,
        "docs/nixos.md: found {} \"NixOS NN.NN or newer\" or \"Home Manager (NN.NN or newer)\", \
         expected 2",
        found.len()
    );
    for (line, release) in found {
        assert_eq!(
            release, tested,
            "docs/nixos.md:{line} promises nixpkgs {release} or newer, the CI job of \
             .github/workflows/nix.yml tests {tested}: change the page or the workflow"
        );
    }
}

/// Packages `DEPS_APT` of CI installs that a build does not need: Mesa's software
/// rasterizer gives the pixel tests a GL context. An entry is dropped from the
/// page's line, with its reason. A name here that CI no longer installs fails.
const CI_ONLY_PACKAGES: &[(&str, &str)] = &[
    ("libegl1", "EGL loader for the pixel tests"),
    ("libegl-mesa0", "Mesa's EGL for the pixel tests"),
    (
        "libgl1-mesa-dri",
        "Mesa's software rasterizer for the pixel tests",
    ),
];

/// Packages the page's line has and `DEPS_APT` has not: CI's runner has them or
/// does not build the way a reader does. A name here that CI installs fails.
const BUILD_TOOLS: &[(&str, &str)] = &[
    ("git", "to clone the repository"),
    ("make", "`make build` and `make install`"),
    ("gcc", "the C compiler of the build scripts"),
    ("pkg-config", "finds the libraries"),
    ("curl", "downloads rustup, which Debian 13 needs"),
];

#[test]
fn the_debian_line_is_the_ci_packages_without_the_runtime_ones_and_with_the_tools() {
    let workflow = read(&repo().join(".github/workflows/ci.yml"));
    let deps = Regex::new(r"(?m)^\s*DEPS_APT:\s*(.+?)\s*$")
        .unwrap()
        .captures(&workflow)
        .expect("DEPS_APT in .github/workflows/ci.yml")[1]
        .to_string();
    let ci: BTreeSet<&str> = deps.split_whitespace().collect();
    let mut expected = ci.clone();
    for (name, _) in CI_ONLY_PACKAGES {
        assert!(
            expected.remove(name),
            "CI_ONLY_PACKAGES has {name}, but DEPS_APT of ci.yml does not install it: remove the entry"
        );
    }
    for (name, _) in BUILD_TOOLS {
        assert!(
            expected.insert(name),
            "BUILD_TOOLS has {name}, but DEPS_APT of ci.yml installs it: remove the entry"
        );
    }

    let install = page("docs/install.md");
    let section = headings(&install)
        .into_iter()
        .find(|h| h.text == "Building on Debian and Ubuntu")
        .expect("a heading \"Building on Debian and Ubuntu\" in docs/install.md");
    let fence = fences(&install)
        .into_iter()
        .find(|f| f.line > section.line && f.body.contains("apt install"))
        .expect("an apt install line under \"Building on Debian and Ubuntu\" in docs/install.md");
    let line: BTreeSet<&str> = fence
        .body
        .split_once("apt install")
        .unwrap()
        .1
        .split_whitespace()
        .filter(|word| !word.starts_with('-') && *word != "\\")
        .collect();
    assert!(
        line.len() >= 8,
        "docs/install.md:{}: only {} packages found",
        fence.line,
        line.len()
    );

    let missing: Vec<&&str> = expected.difference(&line).collect();
    let extra: Vec<&&str> = line.difference(&expected).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "docs/install.md:{}: the Debian line lacks {missing:?} and has {extra:?} that CI \
         (DEPS_APT in .github/workflows/ci.yml, minus CI_ONLY_PACKAGES, plus BUILD_TOOLS) does \
         not: change the line, or the lists of this test",
        fence.line
    );
}

/// Options of nixpkgs, NixOS and Home Manager that `docs/nixos.md` names. Not
/// driftwm's, so `nix/` does not declare them.
const OPTIONS_OF_OTHERS: &[&str] = &[
    "programs.xwayland.enable",
    "hardware.graphics.package",
    "targets.genericLinux.enable",
    "environment.systemPackages",
];

/// Options of driftwm's modules that take free-form keys below them: `settings`
/// is the config file.
const FREE_FORM_OPTIONS: &[&str] = &["settings"];

/// The options declared under `options.<root>` in a Nix module, as dotted paths
/// below the root. An attribute set that is not an option holds options of its
/// own (`systemd = { enable = ...; }`).
fn declared_options(module: &str, root: &str) -> BTreeSet<String> {
    let attribute = Regex::new(r"^\s*([A-Za-z_][\w-]*)\s*=\s*(.*)$").unwrap();
    let net = |line: &str| line.matches('{').count() as i32 - line.matches('}').count() as i32;
    let mut lines = module.lines();
    let header = format!("options.{root} = {{");
    assert!(
        lines.any(|line| line.trim() == header),
        "no `{header}` in the module"
    );
    let mut options = BTreeSet::new();
    let mut path: Vec<String> = Vec::new();
    let mut depth = 1;
    // The depth an option's own body returns to; its lines hold no options.
    let mut inside_option: Option<i32> = None;
    for line in lines {
        if let Some(back) = inside_option {
            depth += net(line);
            if depth <= back {
                inside_option = None;
            }
            continue;
        }
        if let Some(caught) = attribute.captures(line) {
            let (name, rest) = (&caught[1], &caught[2]);
            let change = net(rest);
            if rest.contains("lib.mk") {
                options.insert(
                    path.iter()
                        .map(String::as_str)
                        .chain([name])
                        .collect::<Vec<_>>()
                        .join("."),
                );
                if change > 0 {
                    inside_option = Some(depth);
                }
            } else if change > 0 {
                path.push(name.to_string());
            }
            depth += change;
            continue;
        }
        let change = net(line);
        depth += change;
        if change < 0 && path.len() as i32 >= depth {
            path.pop();
        }
        if depth <= 0 {
            break;
        }
    }
    options
}

/// The keys one level down in `<root> = { ... }` blocks of a text, with their lines.
fn block_keys(text: &str, root: &str) -> Vec<(usize, String)> {
    let attribute = Regex::new(r"^\s*([A-Za-z_][\w-]*(?:\.[A-Za-z_][\w-]*)*)\s*=").unwrap();
    let net = |line: &str| line.matches('{').count() as i32 - line.matches('}').count() as i32;
    let header = format!("{root} = {{");
    let lines: Vec<&str> = text.lines().collect();
    let mut keys = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        if !lines[at].trim_end().ends_with(&header) {
            at += 1;
            continue;
        }
        let mut depth = 1;
        at += 1;
        while at < lines.len() && depth > 0 {
            if depth == 1
                && let Some(caught) = attribute.captures(lines[at])
            {
                keys.push((at + 1, caught[1].to_string()));
            }
            depth += net(lines[at]);
            at += 1;
        }
    }
    keys
}

#[test]
fn options_and_modules_of_the_nixos_page_exist() {
    let page_text = page("docs/nixos.md");
    let nixos = declared_options(
        &read(&repo().join("nix/nixos-module.nix")),
        "programs.driftwm",
    );
    let home = declared_options(
        &read(&repo().join("nix/home-module.nix")),
        "wayland.windowManager.driftwm",
    );
    assert!(
        nixos.len() >= 2 && home.len() >= 7,
        "found {nixos:?} and {home:?}: was the Nix parser of this test broken?"
    );
    let roots = [
        ("programs.driftwm", &nixos),
        ("wayland.windowManager.driftwm", &home),
    ];

    let driftwm_option = Regex::new(
        r"\b(?:programs\.driftwm|wayland\.windowManager\.driftwm)(?:\.[A-Za-z][A-Za-z0-9]*)*",
    )
    .unwrap();
    let other_option = Regex::new(
        r"\b(?:programs|hardware|targets|services|security|xdg|environment|boot)\.[A-Za-z][A-Za-z0-9.]*[A-Za-z0-9]",
    )
    .unwrap();
    let mut seen = 0;
    let mut problems = Vec::new();
    for caught in driftwm_option.find_iter(&page_text) {
        seen += 1;
        let line = line_of(&page_text, caught.start());
        let token = caught.as_str();
        let ok = roots.iter().any(|(root, declared)| {
            token
                .strip_prefix(root)
                .map(|below| below.trim_start_matches('.'))
                .is_some_and(|below| {
                    below.is_empty()
                        || declared.iter().any(|option| {
                            below == option
                                || (FREE_FORM_OPTIONS.contains(&option.as_str())
                                    && below.starts_with(&format!("{option}.")))
                        })
                })
        });
        if !ok {
            problems.push(format!(
                "docs/nixos.md:{line}: `{token}` is not an option of nix/nixos-module.nix or \
                 nix/home-module.nix: change the page, or declare the option"
            ));
        }
    }
    for (root, declared) in roots {
        for (line, key) in block_keys(&page_text, root) {
            seen += 1;
            let known = declared.iter().any(|option| {
                *option == key
                    || option.starts_with(&format!("{key}."))
                    || (FREE_FORM_OPTIONS.contains(&option.as_str())
                        && key.starts_with(&format!("{option}.")))
            });
            if !known {
                problems.push(format!(
                    "docs/nixos.md:{line}: `{key}` in the `{root} = {{ ... }}` block is not an \
                     option of the module in nix/: change the page, or declare the option"
                ));
            }
        }
    }
    for other in OPTIONS_OF_OTHERS {
        assert!(
            page_text.contains(other),
            "OPTIONS_OF_OTHERS has {other}, which is not on docs/nixos.md: remove the entry"
        );
    }
    for free_form in FREE_FORM_OPTIONS {
        assert!(
            home.contains(*free_form) || nixos.contains(*free_form),
            "FREE_FORM_OPTIONS has {free_form}, which no module declares: remove the entry"
        );
        assert!(
            page_text.contains(&format!(".{free_form}.")),
            "FREE_FORM_OPTIONS has {free_form}, but docs/nixos.md names no key below it: \
             remove the entry"
        );
    }
    for caught in other_option.find_iter(&page_text) {
        let (line, token) = (line_of(&page_text, caught.start()), caught.as_str());
        if token.contains(".driftwm") || driftwm_option.is_match(token) {
            continue;
        }
        if !OPTIONS_OF_OTHERS.contains(&token) {
            problems.push(format!(
                "docs/nixos.md:{line}: `{token}` is no option of driftwm and not in \
                 OPTIONS_OF_OTHERS of this test: add it there if it is one of nixpkgs or Home Manager"
            ));
        }
    }
    assert!(
        seen >= 8,
        "found {seen} driftwm options on docs/nixos.md, expected 8 or more"
    );

    let flake = read(&repo().join("flake.nix"));
    let module = Regex::new(r"\b(nixosModules|homeModules)\.([A-Za-z]+)").unwrap();
    let mut modules = 0;
    for caught in module.captures_iter(&page_text) {
        modules += 1;
        let (line, name) = (
            line_of(&page_text, caught.get(0).unwrap().start()),
            &caught[0],
        );
        let output = Regex::new(&format!(r"(?m)^\s*{}\s*=", regex::escape(name))).unwrap();
        if !output.is_match(&flake) {
            problems.push(format!(
                "docs/nixos.md:{line}: `{name}` is not an output of flake.nix: change the page"
            ));
        }
    }
    assert!(
        modules >= 4,
        "found {modules} module names on docs/nixos.md, expected 4 or more"
    );
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn units_and_scripts_the_pages_name_are_in_resources() {
    // Only driftwm's own names: another program's unit or desktop file is not in resources/.
    let name =
        Regex::new(r"(?:^|[^\w-])(driftwm[\w@-]*\.(?:service|target|desktop)|driftwm-session)\b")
            .unwrap();
    let mut found = 0;
    let mut missing = Vec::new();
    for (page, text) in pages() {
        let text = without_urls(&text);
        for caught in name.captures_iter(&text) {
            found += 1;
            let file = &caught[1];
            if !repo().join("resources").join(file).exists() {
                missing.push(format!(
                    "{page}:{}: `{file}` is not in resources/: correct the name on the page",
                    line_of(&text, caught.get(1).unwrap().start())
                ));
            }
        }
    }
    assert!(
        found >= 5,
        "found {found} unit and session names, expected 5 or more"
    );
    assert!(missing.is_empty(), "\n{}", missing.join("\n"));
}

#[test]
fn folders_and_files_of_the_repo_the_pages_name_exist() {
    // A path starts after anything but a word character, `/`, `.` or `-`, so
    // `/dev/null` and `noctalia-dev/noctalia` are not repo paths; `./` and `}/`
    // (`"${driftwm}/nix/package.nix"`) may come before it.
    let path = Regex::new(
        r#"(?:^|[^\w/.-]|\}/|\./)((?:\.\./)*(?:extras|resources|dev|docs|nix)/[^\s`'"<>*{}()\[\],;:#]*)"#,
    )
    .unwrap();
    let mut found = 0;
    let mut missing = Vec::new();
    for (page, text) in pages() {
        let text = without_urls(&text);
        for caught in path.captures_iter(&text) {
            found += 1;
            let written = caught[1].trim_end_matches('.');
            let in_repo = written.trim_start_matches("../");
            if !repo().join(in_repo).exists() {
                missing.push(format!(
                    "{page}:{}: `{written}` is not in the repo: correct the path on the page",
                    line_of(&text, caught.get(1).unwrap().start())
                ));
            }
        }
    }
    assert!(found >= 15, "found {found} repo paths, expected 15 or more");
    assert!(missing.is_empty(), "\n{}", missing.join("\n"));
}

/// `path` (relative to the repo) if it is a file, or every file below it.
fn files_below(path: &str) -> Vec<String> {
    let full = repo().join(path);
    if full.is_file() {
        return vec![path.to_string()];
    }
    let Ok(entries) = std::fs::read_dir(&full) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| {
            files_below(&format!(
                "{}/{}",
                path.trim_end_matches('/'),
                entry.file_name().to_string_lossy()
            ))
        })
        .collect()
}

/// A name such as `udev/frame.rs` gives the end of a path in `src/` or `tests/`.
#[test]
fn the_tests_the_feature_map_names_exist() {
    let map = read(&repo().join("dev/docs/feature-map.md"));
    let test = Regex::new(r"`([^`\s]+\.(?:rs|py))`").unwrap();
    let rust = [files_below("src"), files_below("tests")].concat();
    let mut entry = "";
    let mut found = 0;
    let mut missing = Vec::new();
    for line in map.lines() {
        entry = line.strip_prefix("### ").unwrap_or(entry);
        if !line.starts_with("- **Checked by:**") {
            continue;
        }
        for caught in test.captures_iter(line) {
            found += 1;
            let name = &caught[1];
            let exists = if name.ends_with(".py") {
                repo().join("dev/rig/scenarios").join(name).is_file()
            } else {
                rust.iter().any(|file| Path::new(file).ends_with(name))
            };
            if !exists {
                missing.push(format!(
                    "\"{entry}\" in dev/docs/feature-map.md is checked by `{name}`, \
                     which is gone: name the test that checks it now"
                ));
            }
        }
    }
    assert!(
        found >= 200,
        "found {found} test files, expected 200 or more"
    );
    assert!(missing.is_empty(), "\n{}", missing.join("\n"));
}

/// What an install line of the `Makefile` puts at its destination.
enum Installed {
    /// A file of the repo, or a build product (`None`).
    File(Option<String>),
    /// The files of a folder of the repo that the loop's globs match, at the same
    /// place below the destination.
    Folder { from: String, globs: Vec<Regex> },
}

/// The install lines of the `Makefile` with `PREFIX` as given:
/// destination (without `DESTDIR`) and what lands there.
fn installed_by_make(prefix: &str) -> Vec<(String, Installed)> {
    let makefile = read(&repo().join("Makefile"));
    let variable = Regex::new(r"^(\w+)\s*(?:\?=|=)\s*(.*)$").unwrap();
    let mut variables: BTreeMap<String, String> = BTreeMap::new();
    for line in makefile.lines() {
        if let Some(caught) = variable.captures(line) {
            let value = if &caught[1] == "PREFIX" {
                prefix.to_string()
            } else {
                caught[2].trim().to_string()
            };
            variables.insert(caught[1].to_string(), value);
        }
    }
    let resolve = |text: &str| {
        let mut text = text.replace("$(DESTDIR)", "");
        for _ in 0..4 {
            for (name, value) in &variables {
                text = text.replace(&format!("$({name})"), value);
            }
        }
        text
    };
    let install =
        Regex::new(r#"^\s*install\s+-D\S*\s+"?(\S+?)"?\s+"?([^"\s;]+)"?\s*;?\s*\\?\s*$"#).unwrap();
    let strip = Regex::new(r"rel=\$\$\{f#([^}]*)\}").unwrap();
    let loop_globs = Regex::new(r"for\s+f\s+in\s+(.*?);\s*do").unwrap();
    let mut folder: Option<(String, Vec<Regex>)> = None;
    let mut installed = Vec::new();
    for line in makefile.lines() {
        if let Some(caught) = loop_globs.captures(line) {
            let globs = caught[1]
                .split_whitespace()
                .map(|glob| {
                    let pattern = regex::escape(glob).replace(r"\*", "[^/]*");
                    Regex::new(&format!("^{pattern}$")).unwrap()
                })
                .collect();
            folder = Some((String::new(), globs));
        }
        if let Some(caught) = strip.captures(line) {
            folder.as_mut().expect("a for loop before rel=").0 = caught[1].to_string();
        }
        let Some(caught) = install.captures(line) else {
            continue;
        };
        let (from, to) = (caught[1].to_string(), resolve(&caught[2]));
        if let Some(dir) = to.strip_suffix("/$$rel") {
            let (from, globs) = folder
                .clone()
                .expect("a rel=${f#...} before the loop's install line");
            installed.push((dir.to_string(), Installed::Folder { from, globs }));
        } else if from.starts_with("$(") {
            installed.push((to, Installed::File(None)));
        } else {
            installed.push((to, Installed::File(Some(from))));
        }
    }
    installed
}

#[test]
fn installed_paths_on_the_pages_are_put_there_by_make_install() {
    let path = Regex::new(r"(?:^|[^\w/.~-])((?:/usr/local|/usr|/etc)/[\w./@-]*[\w/])").unwrap();
    let by_prefix: Vec<Vec<(String, Installed)>> = ["/usr/local", "/usr"]
        .into_iter()
        .map(installed_by_make)
        .collect();
    assert!(
        by_prefix[0].len() >= 6,
        "found {} install lines in the Makefile, expected 6 or more",
        by_prefix[0].len()
    );
    let mut found = 0;
    let mut problems = Vec::new();
    for (page, text) in pages() {
        let text = without_urls(&text);
        for caught in path.captures_iter(&text) {
            let written = caught[1].trim_end_matches('/');
            // Other programs' places (`/etc/xdg/autostart`, `/usr/lib/rust-1.91`) are not ours.
            // The commands on the install page themselves write apt's files.
            if written.starts_with("/etc/apt/")
                || !written.split('/').any(|part| {
                    part == "driftwm"
                        || part.starts_with("driftwm-")
                        || part.starts_with("driftwm.")
                })
            {
                continue;
            }
            found += 1;
            let exists = by_prefix.iter().flatten().any(|(destination, what)| {
                if written == destination || destination.starts_with(&format!("{written}/")) {
                    return true;
                }
                match what {
                    Installed::File(_) => false,
                    Installed::Folder { from, globs } => written
                        .strip_prefix(&format!("{destination}/"))
                        .is_some_and(|rest| {
                            let below = format!("{from}{rest}");
                            files_below(&below)
                                .iter()
                                .any(|file| globs.iter().any(|glob| glob.is_match(file)))
                        }),
                }
            });
            if !exists {
                problems.push(format!(
                    "{page}:{}: `{written}` is not put there by `make install` (Makefile, with \
                     PREFIX=/usr/local or /usr): correct the path on the page",
                    line_of(&text, caught.get(1).unwrap().start())
                ));
            }
            // The repo file behind it exists, unless it is a build product.
            for (destination, what) in by_prefix.iter().flatten() {
                if let Installed::File(Some(from)) = what
                    && written == destination
                    && !repo().join(from).exists()
                {
                    problems.push(format!(
                        "Makefile installs {from}, which is not in the repo"
                    ));
                }
            }
        }
    }
    assert!(
        found >= 5,
        "found {found} installed paths, expected 5 or more"
    );
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// Names in backticks that look like environment variables and are none of
/// driftwm's or of a program driftwm starts, each with what it is instead.
const NOT_DRIFTWM_VARIABLES: &[(&str, &str)] = &[
    ("WM_CLASS", "a property of X11 windows"),
    ("F12", "a key"),
    (
        "APP_ID",
        "the name of the argument of `driftwm msg`, from the clap help",
    ),
    ("BG_COLOR", "a constant of the wallpaper shaders"),
    ("DOT_COLOR", "a constant of the wallpaper shaders"),
];

/// The code of a Rust source without comments. A string or a character literal
/// is kept whole, so `"//"` is no comment.
fn without_comments(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match (c, next) {
            ('/', Some('/')) => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            ('/', Some('*')) => {
                let mut depth = 0;
                while i < chars.len() {
                    match (chars[i], chars.get(i + 1)) {
                        ('/', Some('*')) => {
                            depth += 1;
                            i += 2;
                        }
                        ('*', Some('/')) => {
                            depth -= 1;
                            i += 2;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => i += 1,
                    }
                }
            }
            ('"', _) => {
                out.push(c);
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' {
                        out.push(chars[i]);
                        i += 1;
                    }
                    if i < chars.len() {
                        out.push(chars[i]);
                        i += 1;
                    }
                }
                if i < chars.len() {
                    out.push('"');
                    i += 1;
                }
            }
            ('\'', Some(n)) if n != '\\' && chars.get(i + 2) == Some(&'\'') => {
                out.extend([c, n, '\'']);
                i += 3;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// The code without `#[cfg(test)] mod name { ... }` blocks: a test that sets a
/// variable does not read it for driftwm.
fn without_test_modules(code: &str) -> String {
    let marker =
        Regex::new(r"#\[cfg\(test\)\]\s*(?:pub(?:\([a-z]+\))?\s+)?mod\s+\w+\s*\{").unwrap();
    let mut out = String::new();
    let mut rest = code;
    while let Some(found) = marker.find(rest) {
        out.push_str(&rest[..found.start()]);
        let mut depth = 1;
        let mut end = rest.len();
        let chars: Vec<(usize, char)> = rest[found.end()..].char_indices().collect();
        let mut at = 0;
        while at < chars.len() {
            let (offset, c) = chars[at];
            match c {
                '"' => {
                    at += 1;
                    while at < chars.len() && chars[at].1 != '"' {
                        at += if chars[at].1 == '\\' { 2 } else { 1 };
                    }
                }
                '\'' if chars.get(at + 2).is_some_and(|(_, q)| *q == '\'') => at += 2,
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                end = found.end() + offset + 1;
                break;
            }
            at += 1;
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Every `.rs` file below `dir`, except the test folders and `tests.rs` files.
fn sources(dir: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("read src/") {
        let path = entry.expect("src/ entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "tests") {
                sources(&path, found);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && path.file_name().is_some_and(|name| name != "tests.rs")
        {
            found.push(read(&path));
        }
    }
}

#[test]
fn environment_variables_on_the_pages_are_read_or_set_by_driftwm() {
    let mut code = Vec::new();
    sources(&repo().join("src"), &mut code);
    let code: String = code
        .iter()
        .map(|source| without_test_modules(&without_comments(source)))
        .collect();
    let mut resources = String::new();
    for entry in std::fs::read_dir(repo().join("resources")).expect("read resources/") {
        let path = entry.expect("resources/ entry").path();
        let ours = path
            .file_name()
            .is_some_and(|name| name == "driftwm-session")
            || path
                .extension()
                .is_some_and(|ext| ["service", "target", "desktop"].iter().any(|e| ext == *e));
        if !ours {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
                resources.push_str(line);
                resources.push('\n');
            }
        }
    }

    let candidate = Regex::new(r"^\$?([A-Z][A-Z0-9_]{2,})$").unwrap();
    let mut found = 0;
    let mut problems = Vec::new();
    for (page, text) in pages() {
        for span in inline_spans(&text) {
            let Some(caught) = candidate.captures(&span.text) else {
                continue;
            };
            let name = &caught[1];
            found += 1;
            let read_by_driftwm = code.contains(&format!("\"{name}\""))
                || Regex::new(&format!(r"\b{name}\b"))
                    .unwrap()
                    .is_match(&resources);
            let listed = NOT_DRIFTWM_VARIABLES
                .iter()
                .any(|(other, _)| *other == name);
            if !read_by_driftwm && !listed {
                problems.push(format!(
                    "{page}:{}: `{name}` is no variable driftwm reads or sets (no string \"{name}\" \
                     in src/, none in resources/): correct the page, or add it to \
                     NOT_DRIFTWM_VARIABLES of this test if it is not a variable",
                    span.line
                ));
            }
        }
    }
    for (name, _) in NOT_DRIFTWM_VARIABLES {
        let on_a_page = pages().iter().any(|(_, text)| {
            inline_spans(text)
                .iter()
                .any(|span| span.text.trim_start_matches('$') == *name)
        });
        assert!(
            !code.contains(&format!("\"{name}\"")),
            "NOT_DRIFTWM_VARIABLES has {name}, but src/ has the string \"{name}\" now: remove the entry"
        );
        assert!(
            on_a_page,
            "NOT_DRIFTWM_VARIABLES has {name}, which is on no page: remove the entry"
        );
    }
    assert!(
        found >= 15,
        "found {found} variable names, expected 15 or more"
    );
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn the_env_text_of_the_reference_lists_the_toolkit_defaults() {
    let start = REFERENCE
        .find("\n[env]\n")
        .expect("a [env] table in the reference")
        + 1;
    let text: String = REFERENCE[start..]
        .lines()
        .skip(1)
        .take_while(|line| line.starts_with("# #") && !line.contains("Example"))
        .collect::<Vec<_>>()
        .join(" ");
    let listed: BTreeSet<&str> = Regex::new(r"`([A-Z][A-Z0-9_]+)`")
        .unwrap()
        .captures_iter(&text)
        .map(|caught| caught.get(1).unwrap().as_str())
        .collect();
    let set: BTreeSet<&str> = TOOLKIT_DEFAULTS.iter().map(|(key, _)| *key).collect();
    assert!(set.len() >= 5, "TOOLKIT_DEFAULTS has {} keys", set.len());
    let missing: Vec<&&str> = set.difference(&listed).collect();
    let extra: Vec<&&str> = listed.difference(&set).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "config.reference.toml, [env]: the text lacks {missing:?} and lists {extra:?} that \
         TOOLKIT_DEFAULTS (src/config/mod.rs) does not have: change the text, then run the \
         regeneration of docs/config.md and docs/autostart.md"
    );
}

/// The package that has a program, for a program whose package has another
/// name. A program not here is its own package.
const PACKAGE_OF: &[(&str, &str)] = &[("wl-copy", "wl-clipboard")];

/// Programs of the default keys that the programs table does not have, with the
/// reason.
const NOT_IN_TABLE: &[(&str, &str)] = &[("driftwm", "driftwm itself")];

/// The first word of each command of a shell line: of each pipeline segment, and
/// of each `$(...)` inside.
fn programs_of(command: &str) -> Vec<String> {
    let mut commands = Vec::new();
    let mut pending = vec![command.to_string()];
    let inner = Regex::new(r"\$\(([^()]*)\)").unwrap();
    while let Some(line) = pending.pop() {
        for caught in inner.captures_iter(&line) {
            pending.push(caught[1].to_string());
        }
        let outer = inner.replace_all(&line, " ");
        commands.extend(
            outer
                .split(['|', ';', '&'])
                .filter_map(|segment| segment.split_whitespace().next())
                .map(str::to_string),
        );
    }
    commands
}

fn fixed(entry: &GestureConfigEntry) -> Option<&Action> {
    match entry {
        GestureConfigEntry::Threshold(ThresholdAction::Fixed(action)) => Some(action),
        _ => None,
    }
}

fn default_commands() -> Vec<String> {
    let config = Config::default();
    let mut actions: Vec<&Action> = config
        .iter_key_bindings()
        .map(|(_, action)| action)
        .chain(config.iter_tap_bindings().map(|(_, action)| action))
        .collect();
    for context in [
        &config.mouse.on_window,
        &config.mouse.on_canvas,
        &config.mouse.anywhere,
    ] {
        actions.extend(context.values().filter_map(|action| match action {
            MouseAction::Action(action) => Some(action),
            _ => None,
        }));
    }
    for context in [
        &config.gestures.on_window,
        &config.gestures.on_canvas,
        &config.gestures.anywhere,
    ] {
        actions.extend(context.values().filter_map(fixed));
    }
    for context in [
        &config.touch_gestures.on_window,
        &config.touch_gestures.on_canvas,
        &config.touch_gestures.anywhere,
    ] {
        actions.extend(context.values().filter_map(fixed));
    }
    actions
        .into_iter()
        .filter_map(|action| match action {
            Action::Exec(command) | Action::Spawn(command) | Action::SpawnLocked(command) => {
                Some(command.clone())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn programs_of_the_default_keys_are_in_the_programs_table() {
    let install = page("docs/install.md");
    let table = tables(&install)
        .into_iter()
        .find(|table| table.header.first().is_some_and(|cell| cell == "Program"))
        .expect("a table with the header \"Program\" in docs/install.md");
    let in_table: BTreeSet<String> = table
        .rows
        .iter()
        .flat_map(|(_, cells)| inline_spans(&cells[0]))
        .flat_map(|span| {
            span.text
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect();

    let commands = default_commands();
    let programs: BTreeSet<String> = commands.iter().flat_map(|c| programs_of(c)).collect();
    assert!(
        programs.len() >= 8,
        "found only {} programs in {} default commands: {programs:?}",
        programs.len(),
        commands.len()
    );
    for (name, _) in PACKAGE_OF.iter().chain(NOT_IN_TABLE) {
        assert!(
            programs.contains(*name),
            "{name} is in PACKAGE_OF or NOT_IN_TABLE, but no default key starts it: remove the entry"
        );
    }
    let mut missing = Vec::new();
    for program in &programs {
        if NOT_IN_TABLE.iter().any(|(name, _)| name == program) {
            continue;
        }
        let package = PACKAGE_OF
            .iter()
            .find(|(name, _)| name == program)
            .map_or(program.as_str(), |(_, package)| package);
        if !in_table.contains(package) {
            missing.push(format!(
                "`{program}` is started by a default key, but `{package}` is not in the programs \
                 table of docs/install.md (line {}): add a row, or change the key",
                table.line
            ));
        }
    }
    assert!(missing.is_empty(), "\n{}", missing.join("\n"));
}

/// The features of the `image` crate that "PNG or JPG" on `docs/background.md` was
/// written for: png is PNG, jpeg is JPG.
const PINNED_FORMATS: [&str; 2] = ["jpeg", "png"];

#[test]
fn the_image_formats_of_background_are_the_features_of_the_image_crate() {
    let cargo = cargo_toml();
    let features: BTreeSet<&str> = cargo["dependencies"]["image"]["features"]
        .as_array()
        .expect("features of the image crate in Cargo.toml")
        .iter()
        .map(|feature| feature.as_str().unwrap())
        .collect();
    assert_eq!(
        cargo["dependencies"]["image"]["default-features"].as_bool(),
        Some(false),
        "the image crate in Cargo.toml has its default features on, which decode more formats \
         than docs/background.md names (\"PNG or JPG\")"
    );
    assert_eq!(
        features,
        PINNED_FORMATS.iter().copied().collect::<BTreeSet<_>>(),
        "the image crate in Cargo.toml has other features than the formats docs/background.md was \
         written for (\"PNG or JPG\"): update the page, then PINNED_FORMATS of this test"
    );
    let text = page("docs/background.md");
    let phrase = Regex::new(r"PNG\s+or\s+JPG").unwrap();
    let lines: Vec<usize> = phrase
        .find_iter(&text)
        .map(|found| line_of(&text, found.start()))
        .collect();
    assert!(
        lines.len() >= 2,
        "docs/background.md names \"PNG or JPG\" {} times (lines {lines:?}), expected 2 or more; \
         the image crate decodes {features:?}",
        lines.len()
    );
}
