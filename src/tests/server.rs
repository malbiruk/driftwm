use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
use smithay::reexports::wayland_server::Display;

use driftwm::config::{Config, KeyboardLayout};

use crate::state::{ClientState, DriftWm};

/// The real compositor wired onto its own calloop loop with no backend. A test
/// backend is deliberately absent: `DriftWm.backend` stays `None`, so every
/// render/IPC path that would touch a GPU or socket short-circuits, and only
/// pure protocol dispatch (configure, enter/leave, flush) drives the state.
///
/// The one sanctioned exception is [`super::gl::install`], which hands a real
/// surfaceless GLES renderer to the pixel scenarios; those undo it with
/// `gl::uninstall` before teardown, so the `None` contract holds everywhere
/// else.
pub struct Server {
    pub event_loop: EventLoop<'static, DriftWm>,
    pub state: DriftWm,
    display: Display<DriftWm>,
    /// The time the zoom settle runs at on every pump, moved only by the
    /// scenario. It starts an hour ahead of the wall clock, so a timer the
    /// settle arms never fires on its own while a test runs.
    pub clock: Instant,
}

impl Server {
    pub fn new(config: (Config, Vec<String>), nested: bool) -> Self {
        Self::with_system_keyboard(config, None, nested)
    }

    /// With `system_keyboard` as what systemd-localed would have answered.
    pub fn with_system_keyboard(
        config: (Config, Vec<String>),
        system_keyboard: Option<KeyboardLayout>,
        nested: bool,
    ) -> Self {
        let event_loop = EventLoop::try_new().unwrap();
        let handle = event_loop.handle();
        let mut display = Display::<DriftWm>::new().unwrap();
        let dh = display.handle();

        let state = DriftWm::new_with_config(
            dh,
            handle.clone(),
            event_loop.get_signal(),
            config,
            system_keyboard,
            nested,
        );

        // Wake-only source: a dup of the display's poll fd keeps pending client
        // data visible to the outer fixture loop (which nests this loop by fd),
        // but the actual dispatch happens unconditionally in `dispatch` below.
        let poll_fd = display.backend().poll_fd().try_clone_to_owned().unwrap();
        let source = Generic::new(poll_fd, Interest::READ, Mode::Level);
        handle
            .insert_source(source, |_, _, _: &mut DriftWm| Ok(PostAction::Continue))
            .unwrap();

        // No listening socket, IPC, xwayland, or render timer — a test drives
        // everything by hand through explicit socket pairs and dispatch pumps.
        Self {
            event_loop,
            state,
            display,
            clock: Instant::now() + Duration::from_secs(3600),
        }
    }

    pub fn dispatch(&mut self) {
        self.event_loop
            .dispatch(Duration::ZERO, &mut self.state)
            .unwrap();

        // Unlike main.rs, client requests are dispatched unconditionally per
        // pump rather than from a readiness-gated calloop source. The fixture
        // nests this loop's epoll fd inside the outer test loop, and readiness
        // propagation across the resulting epoll-in-epoll-in-epoll chain very
        // rarely misses a client disconnect, stranding its resources forever
        // (~1 in 100 full-suite runs). Unconditional dispatch is cheap and
        // makes teardown deterministic.
        self.display.dispatch_clients(&mut self.state).ok();

        // The per-iteration duties main.rs's run-closure performs, in its
        // order, minus rendering and the three sweeps (each scenario drives those
        // with its own injected `now`); the canvas box and the zoom settle run
        // first, the settle at `clock`.
        // `write_state_file_if_dirty` is intentionally not driven — production
        // only calls it from the render loops, and a test must never write
        // $XDG_RUNTIME_DIR/driftwm/state. The slow-turn warning
        // (`src/loop_watch.rs`) has nothing to mirror: it times the turn and
        // touches no state. Anything else added to that closure
        // has to be mirrored here, or a pump stops standing in for a loop
        // iteration and whatever was added goes untested.
        self.state.keep_up_canvas_box();
        self.state.settle_sharp_zoom(self.clock);
        self.state.refresh_and_flush_clients();
        self.state.session_store_watch_cameras();

        // Every pump cross-checks stage/Space parity (debug builds only, which
        // includes test builds). A violation means some mutation bypassed the
        // stage wrappers.
        #[cfg(debug_assertions)]
        self.state.verify_stage_invariants();
    }

    /// Dispatch client requests without the rest of a loop iteration, so input
    /// can land between a request and the pull after it.
    pub fn dispatch_clients(&mut self) {
        self.display.dispatch_clients(&mut self.state).ok();
    }

    /// `data` says what the client is taken for: a sandboxed app connected
    /// through a security-context listener, or the X bridge.
    pub fn insert_client(&mut self, stream: UnixStream, data: ClientState) {
        self.state
            .display_handle
            .insert_client(stream, Arc::new(data))
            .unwrap();
    }
}
