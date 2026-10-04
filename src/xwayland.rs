//! xwayland-satellite integration.
//!
//! Spawns `xwayland-satellite` eagerly at compositor startup so X11 apps
//! can connect immediately.
//!
//! Background: the on-demand `-listenfd` pattern (compositor pre-binds the
//! X11 socket and hands the FD to satellite on first X11 connection) has an
//! interop bug with Xwayland 24.x and multi-layout XKB configs (e.g.
//! `layout = "us,ru"` + `options = "grp:win_space_toggle"`): the queued X11
//! connection on the pre-bound socket triggers Xwayland's keyboard
//! initialization before the `wl_keyboard.keymap` event arrives, causing
//! `XKB: Failed to compile keymap` and a satellite panic. Vanilla mode
//! (satellite binds its own X11 socket on startup) avoids the race entirely.
//! Trade-off: ~30MB resident even if no X11 client ever runs. Acceptable;
//! if upstream fixes the listenfd path we can revisit.

use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

use smithay::reexports::rustix;
use smithay::reexports::rustix::io::Errno;
use smithay::reexports::rustix::net::sockopt::socket_peercred;
use smithay::reexports::rustix::process::Pid;

use crate::state::DriftWm;

const MAX_DISPLAY: u32 = 50;

pub struct Satellite {
    /// Held for the satellite's lifetime; satellite exits when its Wayland
    /// connection closes on drop. SIGCHLD is SIG_IGN so the kernel auto-reaps.
    child: Child,
}

impl Satellite {
    /// Whether `stream`, a Wayland connection just accepted, was opened by
    /// the satellite: every X11 window arrives through it.
    pub fn opened(&self, stream: &UnixStream) -> bool {
        socket_peercred(stream).is_ok_and(|peer| peer.pid == Pid::from_child(&self.child))
    }
}

/// Spawn `xwayland-satellite :N` eagerly and hand `DISPLAY=:N` to children;
/// `export_to_session` also exports it to systemd and D-Bus. Fails soft: any
/// error leaves `state.satellite = None` so X11 apps don't work but the
/// compositor runs.
pub fn setup(state: &mut DriftWm, export_to_session: bool) {
    if state.satellite.is_some() {
        return;
    }
    if !state.config.xwayland_enabled {
        return;
    }

    let path = state.config.xwayland_path.clone();
    if !probe_satellite(&path) {
        return;
    }

    let display = match find_free_display() {
        Some(n) => n,
        None => {
            tracing::warn!("no free X11 display number found, disabling xwayland-satellite");
            return;
        }
    };
    let display_name = format!(":{display}");

    let mut process = Command::new(&path);
    process
        .arg(&display_name)
        .envs(&state.config.child_env)
        .env_remove("DISPLAY")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    // stderr inherits so satellite startup messages surface alongside our log.

    // SAFETY: `prepare_child` makes only async-signal-safe calls.
    unsafe {
        process.pre_exec(crate::state::prepare_child);
    }

    let child = match process.spawn() {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!("failed to spawn xwayland-satellite ({path:?}): {err}");
            return;
        }
    };

    tracing::info!(
        "spawned xwayland-satellite pid={} on {display_name}",
        child.id()
    );

    // Make DISPLAY visible to children via child_env (process env untouched).
    state
        .config
        .child_env
        .insert("DISPLAY".into(), display_name.clone());

    if export_to_session {
        export_display(&display_name);
    }

    state.satellite = Some(Satellite { child });
}

/// Check whether the satellite child is still alive and, if it has exited
/// (crash or otherwise), clear the stale handle and spawn a fresh one so X11
/// apps recover instead of staying dead for the rest of the session.
///
/// SIGCHLD is process-wide `SIG_IGN` (see `main`), so the kernel auto-reaps
/// the child before driftwm ever sees its exit — `Child::try_wait` would just
/// see `ECHILD` for a child that's already gone. Liveness is probed directly
/// with a signal-0 kill instead, which works regardless of reaping.
pub fn respawn_if_dead(state: &mut DriftWm, export_to_session: bool) {
    let Some(satellite) = state.satellite.as_ref() else {
        return;
    };
    let Some(pid) = rustix::process::Pid::from_raw(satellite.child.id() as i32) else {
        return;
    };
    if rustix::process::test_kill_process(pid).is_ok() {
        return;
    }
    tracing::warn!("xwayland-satellite (pid={pid:?}) is gone — respawning");
    state.satellite = None;
    setup(state, export_to_session);
}

/// Probe whether the binary at `path` is launchable and supports our
/// expected protocol. Uses `--test-listenfd-support` because it's a cheap
/// "binary exists and responds to argv" check that all satellites since 0.7
/// implement and exit zero on. We don't actually use listenfd downstream.
fn probe_satellite(path: &str) -> bool {
    let mut process = Command::new(path);
    process
        .args([":0", "--test-listenfd-support"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("DISPLAY")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE");

    let mut child = match process.spawn() {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!(
                "xwayland-satellite not found at {path:?}: {err} — X11 apps disabled \
                 (install xwayland-satellite, or set [xwayland] enabled = false to silence)"
            );
            return false;
        }
    };
    match child.wait() {
        Ok(s) if s.success() => true,
        Ok(_) => {
            tracing::warn!(
                "xwayland-satellite at {path:?} is too old (need >= 0.7) — X11 apps disabled"
            );
            false
        }
        Err(err) => {
            tracing::warn!("error waiting for xwayland-satellite probe: {err}");
            false
        }
    }
}

/// Display number with both lock file AND unix socket absent — either
/// artifact present means another X server (SDDM Xorg greeter, etc.) holds
/// it. Non-ENOENT stat errors count as occupied (so a root-owned lock file
/// with no read permission doesn't look free).
fn find_free_display() -> Option<u32> {
    (0..MAX_DISPLAY).find(|&n| !display_in_use(n))
}

fn display_in_use(n: u32) -> bool {
    path_present(&format!("/tmp/.X{n}-lock")) || path_present(&format!("/tmp/.X11-unix/X{n}"))
}

fn path_present(path: &str) -> bool {
    match rustix::fs::lstat(path) {
        Ok(_) => true,
        Err(Errno::NOENT) => false,
        Err(_) => true,
    }
}

fn export_display(display_name: &str) {
    let cmd = "systemctl --user import-environment DISPLAY; \
               hash dbus-update-activation-environment 2>/dev/null && \
               dbus-update-activation-environment DISPLAY";
    match Command::new("/bin/sh")
        .args(["-c", cmd])
        .env("DISPLAY", display_name)
        .spawn()
    {
        Ok(mut child) => {
            // Deliberately synchronous, like the session import in `main`:
            // autostart, and whatever it starts through the user manager, must
            // find DISPLAY already exported. Startup-only, and bounded by
            // systemctl's own bus timeout.
            if let Err(e) = child.wait() {
                tracing::warn!("Error waiting for DISPLAY import: {e}");
            }
        }
        Err(e) => tracing::warn!("Failed to import DISPLAY: {e}"),
    }
}
