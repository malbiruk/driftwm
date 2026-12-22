//! `extras/config.toml` and `extras/install.sh`, run the way a user runs them.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use driftwm::config::Config;

const EXTRAS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/extras");

/// An empty folder for one test, with spaces in its path as some homes have.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("extras test/{name} home"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs `install.sh` from `extras` with `home` as HOME and every XDG folder
/// inside it, stdin closed. Returns whether it succeeded, and what it printed.
fn install(extras: &Path, home: &Path, flag: &str) -> (bool, String) {
    install_with_config_home(extras, home, flag, home.join(".config").as_os_str())
}

/// Like `install`, with `XDG_CONFIG_HOME` set to `config_home` as given.
fn install_with_config_home(
    extras: &Path,
    home: &Path,
    flag: &str,
    config_home: &OsStr,
) -> (bool, String) {
    let out = Command::new("sh")
        .arg(extras.join("install.sh"))
        .arg(flag)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", config_home)
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .stdin(Stdio::null())
        .output()
        .expect("sh runs");
    let log =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    (out.status.success(), log)
}

fn read(path: impl AsRef<Path>) -> String {
    let path = path.as_ref();
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Every file under `dir`, with its content.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            found.insert(path.clone(), fs::read(&path).unwrap());
        }
    }
    found
}

const PHOTO: &str = "~/.config/driftwm/wallpapers/seaside.jpg";

#[test]
fn config_parses_without_warnings() {
    let (_, warnings) = Config::from_toml_collect(&read(format!("{EXTRAS}/config.toml")))
        .unwrap_or_else(|e| panic!("extras/config.toml: {e}"));
    assert!(
        warnings.is_empty(),
        "extras/config.toml warns:\n{warnings:#?}"
    );
}

#[test]
fn fresh_install_and_a_second_run_that_changes_nothing() {
    let home = scratch("fresh");
    let extras = Path::new(EXTRAS);
    let (ok, log) = install(extras, &home, "--no-island");
    assert!(ok, "{log}");

    let config = home.join(".config");
    for file in [
        "config.toml",
        "shortcuts.svg",
        "swaylock.conf",
        "scripts/lock.sh",
        "wallpapers/static/dark_sea.glsl",
    ] {
        assert_eq!(
            read(config.join("driftwm").join(file)),
            read(extras.join(file)),
            "{file}"
        );
    }
    assert_eq!(
        read(config.join("fuzzel/fuzzel.ini")),
        read(extras.join("fuzzel/fuzzel.ini"))
    );
    let installed = read(config.join("driftwm/config.toml"));
    assert_eq!(installed.matches(PHOTO).count(), 1, "{installed}");
    let parsed: toml::Table = installed.parse().unwrap();
    let picture = parsed["background"]["path"].as_str().unwrap();
    let picture = home.join(picture.strip_prefix("~/").unwrap());
    assert!(picture.is_file(), "{}", picture.display());
    let mode = fs::metadata(config.join("driftwm/scripts/lock.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert!(mode & 0o111 != 0, "lock.sh is not executable: {mode:o}");

    let before = files(&home);
    let (ok, log) = install(extras, &home, "--no-island");
    assert!(ok, "{log}");
    assert_eq!(files(&home), before, "the second run changed files:\n{log}");
}

#[test]
fn an_earlier_config_moves_to_a_backup_and_nothing_else_is_touched() {
    let home = scratch("earlier");
    let driftwm = home.join(".config/driftwm");
    fs::create_dir_all(driftwm.join("scripts")).unwrap();
    fs::create_dir_all(driftwm.join("quickshell")).unwrap();
    let old = "[background]\ntype = \"shader\"\npath = \"~/my.glsl\"\n";
    fs::write(driftwm.join("config.toml"), old).unwrap();
    fs::write(driftwm.join("scripts/mine.sh"), "# mine\n").unwrap();
    fs::write(
        driftwm.join("quickshell/shell.qml"),
        "// the old dashboard\n",
    )
    .unwrap();

    let (ok, log) = install(Path::new(EXTRAS), &home, "--no-island");
    assert!(ok, "{log}");

    let backups: Vec<PathBuf> = fs::read_dir(&driftwm)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with("config.toml.") && name.ends_with(".bak")
        })
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}\n{log}");
    assert_eq!(read(&backups[0]), old);
    let installed = read(driftwm.join("config.toml"));
    assert!(installed.contains("driftwm-shortcuts"));
    assert_eq!(installed.matches(PHOTO).count(), 1, "{installed}");
    let parsed: toml::Table = installed.parse().unwrap();
    assert_eq!(parsed["background"]["path"].as_str(), Some(PHOTO));
    assert_eq!(read(driftwm.join("scripts/mine.sh")), "# mine\n");
    assert_eq!(
        read(driftwm.join("quickshell/shell.qml")),
        "// the old dashboard\n"
    );
}

#[test]
fn a_new_version_updates_untouched_files_and_leaves_edited_ones() {
    let root = scratch("upgrade");
    let extras = root.join("extras copy");
    let home = root.join("home");
    let copied = Command::new("cp")
        .arg("-R")
        .arg(EXTRAS)
        .arg(&extras)
        .status()
        .unwrap();
    assert!(copied.success());
    let driftwm = home.join(".config/driftwm");

    let (ok, log) = install(&extras, &home, "--no-island");
    assert!(ok, "{log}");
    let edited = read(driftwm.join("config.toml")) + "# my edit\n";
    fs::write(driftwm.join("config.toml"), &edited).unwrap();

    let (ok, log) = install(&extras, &home, "--no-island");
    assert!(ok, "{log}");
    assert_eq!(read(driftwm.join("config.toml")), edited, "{log}");
    assert!(!driftwm.join("config.toml.new").exists(), "{log}");

    for file in ["config.toml", "scripts/lock.sh"] {
        let new = read(extras.join(file)) + "# a new version\n";
        fs::write(extras.join(file), new).unwrap();
    }
    let (ok, log) = install(&extras, &home, "--no-island");
    assert!(ok, "{log}");
    assert_eq!(
        read(driftwm.join("scripts/lock.sh")),
        read(extras.join("scripts/lock.sh")),
        "{log}"
    );
    assert_eq!(read(driftwm.join("config.toml")), edited, "{log}");
    assert_eq!(
        read(driftwm.join("config.toml.new")),
        read(extras.join("config.toml")),
        "{log}"
    );

    fs::remove_file(driftwm.join("config.toml.new")).unwrap();
    let (ok, log) = install(&extras, &home, "--no-island");
    assert!(ok, "{log}");
    assert!(
        !driftwm.join("config.toml.new").exists(),
        "the .new came back:\n{log}"
    );
}

/// The script runs from a copy of `extras`, so a relative folder that was
/// wrongly honoured lands in the scratch folder and never in the repo.
#[test]
fn a_relative_config_home_is_ignored() {
    let root = scratch("relative config home");
    let extras = root.join("extras copy");
    let home = root.join("home");
    let copied = Command::new("cp")
        .arg("-R")
        .arg(EXTRAS)
        .arg(&extras)
        .status()
        .unwrap();
    assert!(copied.success());

    let (ok, log) = install_with_config_home(&extras, &home, "--no-island", OsStr::new("rel"));
    assert!(ok, "{log}");
    let installed = home.join(".config/driftwm/config.toml");
    assert!(installed.is_file(), "no {}:\n{log}", installed.display());
}

#[test]
fn a_failed_island_step_still_installs_the_rest_and_fails() {
    let home = scratch("island");
    // With stdin closed the island step can't run its installer.
    let (ok, log) = install(Path::new(EXTRAS), &home, "--island");
    assert!(!ok, "{log}");
    assert_eq!(
        read(home.join(".config/driftwm/config.toml")),
        read(format!("{EXTRAS}/config.toml"))
    );
    assert!(
        !home
            .join(".local/state/driftwm-extras/flotsam-ref")
            .exists(),
        "{log}"
    );
}
