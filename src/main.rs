mod backend;
mod decorations;
mod grabs;
mod handlers;
mod input;
mod ipc;
mod listener;
mod loop_watch;
mod region;
mod render;
mod signals;
mod state;
mod surface_tree;
#[cfg(test)]
mod tests;
mod xwayland;

use clap::Parser;
use state::DriftWm;

/// A trackpad-first infinite canvas Wayland compositor.
///
/// Without a subcommand it starts the compositor, with the udev backend on a TTY
/// and the winit one in a window on another desktop. `msg` controls a running
/// driftwm over its IPC socket.
#[derive(Parser)]
#[command(
    name = "driftwm",
    version,
    after_help = concat!("Documentation & source: ", env!("CARGO_PKG_REPOSITORY"))
)]
struct Cli {
    /// Backend to use (default: udev on a TTY, winit in a window on another
    /// desktop)
    #[arg(long, value_name = "udev|winit")]
    backend: Option<String>,
    /// Use this config file instead of the default one
    #[arg(long, value_name = "PATH")]
    config: Option<std::path::PathBuf>,
    /// Check the config and exit
    #[arg(long)]
    check_config: bool,
    /// Use this session file instead of the default one. With it, driftwm in a
    /// window on another desktop saves and restores the session too, which it
    /// skips otherwise
    #[arg(long, value_name = "PATH")]
    session_file: Option<std::path::PathBuf>,
    #[command(subcommand)]
    command: Option<Sub>,
}

#[derive(clap::Subcommand)]
enum Sub {
    /// Send a command to the running driftwm over its IPC socket.
    ///
    /// Reaches the driftwm of the session it runs in (`WAYLAND_DISPLAY`).
    /// `DRIFTWM_SOCKET` names another socket and wins.
    ///
    /// Most window commands find their window by part of its `app_id` (upper
    /// and lower case are the same) or by `--id <n>`, the number `state`
    /// prints. `move`, `resize`, `opacity`, `pin` and `click-through` take
    /// `--id` only. With neither, a command acts on the focused window, except
    /// `relaunch-command`. An `app_id` never finds a widget: use `--id`.
    ///
    /// `--json` prints the JSON reply. A command that fails prints an error and
    /// exits with a code other than 0. Without `--json` the error goes to
    /// stderr, with `--json` the `{"Err":...}` reply goes to stdout.
    Msg {
        /// Print the JSON reply
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        msg: ipc::client::Msg,
    },
}

/// Wrap the system allocator with Tracy's profiled allocator when the
/// allocations feature is on. Tracks every allocation on the timeline; only
/// useful when chasing allocation hotspots.
#[cfg(feature = "profile-with-tracy-allocations")]
#[global_allocator]
static GLOBAL: tracy_client::ProfiledAllocator<std::alloc::System> =
    tracy_client::ProfiledAllocator::new(std::alloc::System, 100);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    // `driftwm msg ...` runs as a client and exits — before any backend, event
    // loop, or signal blocking.
    if let Some(Sub::Msg { json, msg }) = &cli.command {
        if let Err(e) = ipc::client::run(msg, *json) {
            eprintln!("driftwm msg: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }

    // Block SIGINT/SIGTERM/SIGHUP before any threads spawn so they're
    // delivered via signalfd (see signals::listen) instead of killing the
    // process. Child threads inherit the mask; spawn_command clears it for
    // exec'd children.
    signals::block_early()?;

    // Start Tracy server connection BEFORE other threads spawn so they're
    // captured. No-op without the profile-with-tracy feature.
    #[cfg(feature = "profile-with-tracy")]
    tracy_client::Client::start();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::builder()
                .with_default_directive(tracing_subscriber::filter::LevelFilter::INFO.into())
                .from_env_lossy(),
        )
        .init();

    state::raise_nofile_limit();

    // --config <path>: override config file (useful for nested/test sessions).
    // Set before --check-config so validation targets the requested file.
    if let Some(path) = &cli.config {
        driftwm::config::set_config_path(path);
        let resolved = driftwm::config::config_path();
        // Only directories are rejected outright — `--config <(gen-config)` is
        // a pipe, and read_to_string is happy with it.
        let problem = match std::fs::metadata(&resolved) {
            Ok(m) if m.is_dir() => Some("is a directory".to_string()),
            Ok(_) => None,
            Err(e) => Some(e.to_string()),
        };
        // A file the user named explicitly has to be there. Falling back to
        // built-in defaults would look like the config was silently ignored.
        if let Some(problem) = problem {
            eprintln!("driftwm: --config {}: {problem}", resolved.display());
            std::process::exit(1);
        }
    }

    if cli.check_config {
        // Printed rather than returned so the TOML parse error keeps its
        // multi-line caret diagram: main's Box<dyn Error> is Debug-formatted.
        let warnings = match driftwm::config::Config::check_from(&driftwm::config::config_path()) {
            Ok(warnings) => warnings,
            Err(e) => {
                eprintln!("driftwm: {e}");
                std::process::exit(1);
            }
        };
        // stdout so the summary survives RUST_LOG=error, which also swallows
        // push_warn's own logging — hence a count instead of a bare "OK".
        match warnings.len() {
            0 => println!("Config OK"),
            n => println!("Config OK, {n} warning(s)"),
        }
        return Ok(());
    }

    // --backend: default udev on bare metal, winit if nested.
    let backend_name = cli.backend.clone().unwrap_or_else(|| {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
            "winit".to_string()
        } else {
            "udev".to_string()
        }
    });
    let nested = backend_name != "udev";

    let mut event_loop: smithay::reexports::calloop::EventLoop<DriftWm> =
        smithay::reexports::calloop::EventLoop::try_new()?;

    // signalfd path so SIGTERM from systemd / `pkill driftwm` goes through
    // the same clean exit as the Quit keybind.
    signals::listen(&event_loop.handle());

    let display = smithay::reexports::wayland_server::Display::<DriftWm>::new()?;

    let mut data = DriftWm::new(
        display.handle(),
        event_loop.handle(),
        event_loop.get_signal(),
        nested,
    );

    // Scan the desktop-entry database off-thread so the first `suspend-window`
    // (or `suspend_on_close`) never parses hundreds of files on the input path.
    data.warm_desktop_entry_cache();

    // A nested winit dev session skips persistence unless --session-file
    // overrides (so it can't clobber the real udev session). Must happen
    // before backend init so udev's connector scan can seed fresh-boot cameras.
    data.session_store.path = match &cli.session_file {
        Some(path) => Some(path.clone()),
        None if !nested => driftwm::session::default_session_path(),
        None => None,
    };
    data.state_file.dir = state::state_file_dir_for(
        &backend_name,
        std::env::var("XDG_RUNTIME_DIR")
            .ok()
            .map(std::path::PathBuf::from),
    );
    data.load_session();

    // The nested backend reads the host's display from the process environment,
    // which stays as the host left it.
    match backend_name.as_str() {
        "udev" => backend::udev::init_udev(&mut event_loop, &mut data)?,
        _ => backend::winit::init_winit(&mut event_loop, &mut data)?,
    }

    // Deferred until here: the restored focus is only handed over when its
    // stand-in is on screen, which needs the boot outputs and their seeded
    // cameras to exist.
    data.apply_restored_focus();

    // Register Wayland Display as a calloop source for auto client dispatch.
    let display_source = smithay::reexports::calloop::generic::Generic::new(
        display,
        smithay::reexports::calloop::Interest::READ,
        smithay::reexports::calloop::Mode::Level,
    );
    event_loop
        .handle()
        .insert_source(display_source, |_, display, data: &mut DriftWm| {
            // SAFETY: Display is never dropped while the Generic source is alive.
            unsafe { display.get_mut() }.dispatch_clients(data).ok();
            Ok(smithay::reexports::calloop::PostAction::Continue)
        })?;

    // From wayland-1 up: wayland-0 is where a client with no WAYLAND_DISPLAY
    // looks, which may be another compositor's.
    let listening_socket =
        smithay::reexports::wayland_server::ListeningSocket::bind_auto("wayland", 1..33)?;
    let socket_name = listening_socket
        .socket_name()
        .expect("a socket bound by name has one")
        .to_string_lossy()
        .into_owned();
    tracing::info!("Listening on WAYLAND_DISPLAY={socket_name}");
    // Toolkit env vars (MOZ_ENABLE_WAYLAND, QT_QPA_PLATFORM, ...) live in
    // Config::load() with user [env] overrides taking precedence.
    data.set_session_env(&socket_name);

    // The IPC socket name derives from WAYLAND_DISPLAY, so start it now that the
    // wayland display is known — this lets `driftwm msg` auto-target this instance.
    match crate::ipc::IpcServer::new(&event_loop.handle(), &socket_name) {
        Ok(server) => data.ipc_server = Some(server),
        Err(e) => tracing::warn!("IPC server failed to start: {e}"),
    }

    // A nested instance is a window inside another session: exporting its
    // displays would point that session's services and D-Bus activations at
    // sockets that go away with the window.
    let export_to_session = !nested;

    // Export only session-level vars to systemd and D-Bus. Pass them through
    // Command::env() rather than relying on process env — the policy is "don't
    // touch process env at runtime", so the shell-out gets only what we hand it.
    if export_to_session {
        let session_vars = [
            "WAYLAND_DISPLAY",
            "XDG_CURRENT_DESKTOP",
            "XDG_SESSION_TYPE",
            "XDG_SESSION_DESKTOP",
        ]
        .map(|name| (name, data.session_env[name].as_str()));
        let names = session_vars
            .iter()
            .map(|(k, _)| *k)
            .collect::<Vec<_>>()
            .join(" ");
        let cmd = format!(
            "systemctl --user import-environment {names}; \
             hash dbus-update-activation-environment 2>/dev/null && \
             dbus-update-activation-environment {names}"
        );
        match std::process::Command::new("/bin/sh")
            .args(["-c", &cmd])
            .envs(session_vars.iter().copied())
            .spawn()
        {
            Ok(mut child) => {
                if let Err(e) = child.wait() {
                    tracing::warn!("Error waiting for environment import: {e}");
                }
            }
            Err(e) => tracing::warn!("Failed to import environment: {e}"),
        }
    }

    // READY=1 lets graphical-session.target units (e.g. foot-server.socket
    // gated on ConditionEnvironment=WAYLAND_DISPLAY) evaluate post-export.
    // unset_env=true so children don't inherit NOTIFY_SOCKET.
    if let Err(e) = sd_notify::notify(true, &[sd_notify::NotifyState::Ready]) {
        tracing::warn!("Failed to send READY=1 to systemd: {e}");
    }

    listener::listen_wayland(&event_loop.handle(), listening_socket)?;

    data.watch_config(driftwm::config::config_path());

    // Drives the off-screen frame-callback heartbeat when no rendering is
    // happening (#141); see send_frame_callbacks_fallback. Must stay strictly
    // longer than FRAME_CALLBACK_THROTTLE (995ms), or smithay's `elapsed >
    // throttle` gate never fires.
    event_loop.handle().insert_source(
        smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_secs(1)),
        |_, _, data: &mut DriftWm| {
            crate::render::send_frame_callbacks_fallback(data);
            smithay::reexports::calloop::timer::TimeoutAction::ToDuration(
                std::time::Duration::from_secs(1),
            )
        },
    )?;

    // After WAYLAND_DISPLAY is set so satellite can connect as a Wayland client.
    xwayland::setup(&mut data, export_to_session);

    // Auto-reap children. Must run after backend init — libseat uses
    // waitpid() during session setup.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };

    // Defer startup launches so the event loop is running first — GTK apps
    // (swaync) need Wayland event processing before they connect. Restored
    // relaunches also need `DISPLAY` in `child_env`, which is set by now.
    let autostart = data.autostart.clone();
    event_loop.handle().insert_source(
        smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_millis(
            100,
        )),
        move |_, _, data: &mut DriftWm| {
            data.start_restored_relaunches();
            for cmd in &autostart {
                tracing::info!("Autostart: {cmd}");
                state::spawn_command(cmd, &data.config.child_env);
            }
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        },
    )?;

    tracing::info!("Starting event loop — launch apps with: WAYLAND_DISPLAY={socket_name} <app>");
    let mut loop_watch = loop_watch::LoopWatch::new(&event_loop.handle())?;
    let run_result = event_loop.run(None, &mut data, |data| {
        let callbacks_done = std::time::Instant::now();
        // Before the render: on an idle loop the outputs it marks dirty are
        // drawn by this same pass. Before the settle too, which then sees a
        // flight this arms.
        data.keep_up_canvas_box();
        // Ahead of the render, so a rest that redraws the bars at a new density
        // is drawn in this turn: after it the loop may sleep until the next
        // input or the one-second heartbeat. A flight this render lands is
        // looked at in the turn its frame wakes, and counts as moving until
        // then.
        data.settle_sharp_zoom(std::time::Instant::now());
        // Ahead of the render, so the fences don't wait for the new frame.
        data.release_replaced_buffers();
        backend::udev::render_if_needed(data);
        // Expire suspend / real-close marks a refused close left behind, and
        // garbage-collect pending relaunches past their deadline. The fixture
        // drives these with an injected `now`; production uses the wall clock
        // here (the only wall-clock read for these deadlines). Ahead of the
        // shared refresh, so its adoption sweep reveals a deferral whose
        // deadline just passed on this tick rather than the next.
        let now = std::time::Instant::now();
        data.sweep_marks(now);
        data.sweep_pending_relaunches(now);
        data.sweep_close_pixels(now);
        data.refresh_and_flush_clients();
        // Last, so a camera animation that ticked during this iteration's
        // render is diffed at the position it actually reached.
        data.session_store_watch_cameras();
        if let Some(warning) = loop_watch.turn_done(callbacks_done) {
            tracing::warn!("{warning}");
        }
    });

    // Deliberately no durable session write here: by this point the batch that
    // stopped the loop has already dispatched whatever client disconnects came
    // with it, so a rebuild would serialize a drained stage over a good file
    // (see `DriftWm::session_store_mark_dirty`).
    data.remove_state_file();

    run_result?;
    Ok(())
}
