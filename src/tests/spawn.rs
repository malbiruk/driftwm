//! What a child spawned through `spawn_command` gets from the compositor: the
//! open-file limit driftwm started with, not the one it raised for itself, no
//! fd driftwm left open, and the compositor's own session.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::fixture::Fixture;
use super::real::TempDir;

/// Run `cmd` through `spawn_command` and return what it printed.
fn output_of(cmd: &str) -> String {
    output_with_env(cmd, &HashMap::new())
}

fn output_with_env(cmd: &str, env: &HashMap<String, String>) -> String {
    let dir = TempDir::new();
    let out = dir.path().join("out");
    let partial = dir.path().join("out.partial");
    crate::state::spawn_command(
        &format!(
            "{cmd} > '{}' && mv '{}' '{}'",
            partial.display(),
            partial.display(),
            out.display()
        ),
        env,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(&out) {
            return text;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("`{cmd}` wrote nothing within 5s");
}

fn nofile() -> libc::rlimit {
    let mut rlim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit only writes the struct it is handed.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) },
        0
    );
    rlim
}

#[test]
fn a_child_gets_the_open_file_limit_driftwm_started_with() {
    let _limit = super::fd_exhaustion::hold_nofile_limit();
    // Start one under the hard limit, so the raise shows whatever this machine
    // hands the test.
    let hard = nofile().rlim_max;
    let started = hard - 1;
    let lowered = libc::rlimit {
        rlim_cur: started,
        rlim_max: hard,
    };
    // SAFETY: setrlimit only reads the struct it is handed.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lowered) }, 0);

    crate::state::raise_nofile_limit();
    assert_eq!(nofile().rlim_cur, hard, "driftwm runs at the hard limit");
    assert_eq!(
        output_of("ulimit -Sn").trim(),
        started.to_string(),
        "the child starts at the original soft limit"
    );
}

#[test]
fn a_child_inherits_no_fd_the_compositor_left_open() {
    let file = std::fs::File::open("/dev/null").unwrap();
    // A dup drops CLOEXEC, like an fd a library opened without it.
    // SAFETY: duplicating a valid open fd.
    let leaky = unsafe { libc::dup(std::os::fd::AsRawFd::as_raw_fd(&file)) };
    assert!(leaky > 2);

    let fds = output_of("ls /proc/$$/fd");
    // SAFETY: closing the fd dup'd above, which nothing else owns.
    unsafe { libc::close(leaky) };
    assert!(
        !fds.lines().any(|fd| fd.trim() == leaky.to_string()),
        "fd {leaky} reached the child: {fds:?}"
    );
}

/// The session field of a `/proc/<pid>/stat` line.
fn session_of(stat: &str) -> String {
    // `pid (comm) state ppid pgrp session ...`; comm may hold spaces.
    let after_comm = &stat[stat.rfind(')').unwrap() + 1..];
    after_comm.split_whitespace().nth(3).unwrap().to_owned()
}

/// A child left in the compositor's session is hung up with it, so a TTY
/// logout still ends autostarted daemons.
#[test]
fn a_child_stays_in_the_compositors_session() {
    let child = output_of("cat /proc/$$/stat");
    let ours = std::fs::read_to_string("/proc/self/stat").unwrap();
    assert_eq!(session_of(&child), session_of(&ours));
}

#[test]
fn spawns_run_for_real_once_a_capture_is_dropped() {
    let capture = crate::state::capture_spawns();
    crate::state::spawn_command("echo captured", &HashMap::new());
    assert_eq!(crate::state::take_captured_spawns(), ["echo captured"]);
    drop(capture);

    assert_eq!(output_of("echo ran").trim(), "ran");
}

const SESSION_KEYS: [&str; 5] = [
    "WAYLAND_DISPLAY",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_CLASS",
    "XDG_SESSION_DESKTOP",
];

fn printed_session(env: &HashMap<String, String>) -> Vec<String> {
    let cmd = SESSION_KEYS
        .iter()
        .map(|k| format!("echo \"${k}\""))
        .collect::<Vec<_>>()
        .join("; ");
    output_with_env(&format!("{{ {cmd}; }}"), env)
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn a_spawned_command_sees_the_session_environment() {
    let mut f = Fixture::new();
    f.state().set_session_env("wayland-7");

    assert_eq!(
        printed_session(&f.state().config.child_env),
        ["wayland-7", "wayland", "driftwm", "user", "driftwm"]
    );
}

#[test]
fn the_session_environment_survives_a_config_reload() {
    let mut f = Fixture::new();
    f.state().set_session_env("wayland-7");

    f.state()
        .reload_config_from_contents("[navigation]\ndrift = 0.5\n");

    assert_eq!(
        printed_session(&f.state().config.child_env),
        ["wayland-7", "wayland", "driftwm", "user", "driftwm"]
    );
}

#[test]
fn a_user_env_entry_overrides_the_markers_but_not_the_socket() {
    let mut f = Fixture::new();
    f.state().set_session_env("wayland-7");
    let toml = "[env]\nXDG_CURRENT_DESKTOP = \"mine\"\nWAYLAND_DISPLAY = \"elsewhere\"\n";

    f.state().reload_config_from_contents(toml);

    assert_eq!(
        printed_session(&f.state().config.child_env),
        ["wayland-7", "wayland", "mine", "user", "driftwm"]
    );
}

#[test]
fn the_compositors_own_environment_is_not_rewritten() {
    let mut f = Fixture::new();
    let before: Vec<_> = SESSION_KEYS.iter().map(std::env::var_os).collect();

    f.state().set_session_env("wayland-7");

    let after: Vec<_> = SESSION_KEYS.iter().map(std::env::var_os).collect();
    assert_eq!(before, after);
}
