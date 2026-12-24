use std::collections::{BTreeMap, HashMap};
use std::os::fd::AsFd as _;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::time::Duration;

use smithay::output::Output;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{
    EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
};
use smithay::reexports::wayland_server::backend::GlobalId;

use driftwm::config::{Config, KeyboardLayout};

use super::client::{Client, ClientId};
use super::headless;
use super::server::Server;
use crate::state::{ARRIVAL_GRACE, ClientState, DriftWm, age_arrival_for_test};

/// Drives the whole graph: an outer calloop loop that nests the server's loop
/// and every client's loop by their epoll fds. Reading a nested loop's fd means
/// "it has work", so its callback pumps it once — a single [`Fixture::dispatch`]
/// therefore fans out to whichever side has pending events.
pub struct Fixture {
    pub event_loop: EventLoop<'static, FixtureState>,
    pub handle: LoopHandle<'static, FixtureState>,
    pub state: FixtureState,
    /// Outer-loop source token per client, so `kill_client` can unregister the
    /// nested client loop before dropping the client (whose callback would
    /// otherwise fire against a missing client).
    client_tokens: HashMap<ClientId, RegistrationToken>,
    /// `wl_output` global per output name, stashed by `add_output` so
    /// `remove_output` can disable then remove it like the udev backend does.
    output_globals: HashMap<String, GlobalId>,
    /// Counter snapshot taken at construction; `Drop` asserts every counter
    /// returns here once the clients are torn down.
    baseline: BTreeMap<String, usize>,
    /// Opt out of the drop-time baseline check for a scenario that legitimately
    /// ends in a non-baseline state.
    skip_baseline: bool,
}

pub struct FixtureState {
    pub server: Server,
    pub clients: Vec<Client>,
}

impl Fixture {
    pub fn new() -> Self {
        Self::with_config(Config::default())
    }

    pub fn with_config(config: Config) -> Self {
        Self::with_config_for(config, false)
    }

    /// For a compositor that runs `nested` in a window of another desktop.
    pub fn with_config_for(config: Config, nested: bool) -> Self {
        Self::with_server(Server::new((config, Vec::new()), nested))
    }

    /// With `system` as the keyboard layout systemd-localed would give.
    pub fn with_system_keyboard(config: Config, system: KeyboardLayout) -> Self {
        Self::with_server(Server::with_system_keyboard(
            (config, Vec::new()),
            Some(system),
            false,
        ))
    }

    fn with_server(server: Server) -> Self {
        let event_loop = EventLoop::try_new().unwrap();
        let handle = event_loop.handle();

        // Level-triggered so any events still queued after one pump keep the fd
        // readable and get drained on the next outer dispatch.
        let fd = server.event_loop.as_fd().try_clone_to_owned().unwrap();
        let source = Generic::new(fd, Interest::READ, Mode::Level);
        handle
            .insert_source(source, |_, _, state: &mut FixtureState| {
                state.server.dispatch();
                Ok(PostAction::Continue)
            })
            .unwrap();

        let state = FixtureState {
            server,
            clients: Vec::new(),
        };

        let baseline = state.server.state.debug_counters();

        Self {
            event_loop,
            handle,
            state,
            client_tokens: HashMap::new(),
            output_globals: HashMap::new(),
            baseline,
            skip_baseline: false,
        }
    }

    pub fn dispatch(&mut self) {
        self.event_loop
            .dispatch(Duration::ZERO, &mut self.state)
            .unwrap();
    }

    pub fn state(&mut self) -> &mut DriftWm {
        &mut self.state.server.state
    }

    /// Current counter snapshot — for a scenario that wants to assert its own
    /// intermediate baseline.
    pub fn counters(&mut self) -> BTreeMap<String, usize> {
        self.state().debug_counters()
    }

    /// Pump until the counters return to `target`, bounded so a genuine leak
    /// leaves the caller's following assertion to fail instead of spinning
    /// forever. The disconnect cascade settles over several dispatch rounds,
    /// so pump one round at a time and re-check. A burst of zero-timeout pumps
    /// completes in microseconds, which is useless against work that lands a
    /// moment later from another thread (a fixture shares its process with
    /// detached threads and 190+ sibling tests) — so after the burst, fall
    /// back to sleep-then-pump until a wall-clock deadline.
    pub fn settle_to(&mut self, target: &BTreeMap<String, usize>) {
        for _ in 0..200 {
            if self.state().debug_counters() == *target {
                return;
            }
            self.pump(1);
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if self.state().debug_counters() == *target {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
            self.pump(1);
        }
    }

    /// Opt this fixture out of the drop-time baseline assertion, for a scenario
    /// that legitimately ends off-baseline.
    pub fn skip_baseline_check(&mut self) {
        self.skip_baseline = true;
    }

    /// Count every window on the stage as one the user has worked in, so that
    /// none going away reads as a splash screen: it gives no stand-in slot
    /// back, and leaves its stand-in under `suspend_on_close`.
    pub fn touch_all_windows(&mut self) {
        let windows: Vec<_> = self
            .state()
            .stage
            .windows()
            .filter_map(|w| w.client())
            .cloned()
            .collect();
        for window in &windows {
            self.state().touch_young_window(window);
        }
    }

    /// Let every open window have arrived so long ago that its own app can call
    /// the focus to it.
    pub fn age_arrivals(&mut self) {
        for window in self.state().stage.windows().filter_map(|w| w.client()) {
            age_arrival_for_test(window, ARRIVAL_GRACE);
        }
    }

    pub fn add_output(&mut self, n: u8, size: (u16, u16)) -> Output {
        let (output, global) = headless::add_output(self.state(), n, size);
        self.output_globals.insert(output.name(), global);
        output
    }

    /// [`Fixture::add_output`] seeded the way the udev hotplug arm connects a
    /// monitor, from [`DriftWm::saved_camera_state`] with no runtime state
    /// file: the real one belongs to the session running the tests.
    pub fn hotplug_output(&mut self, n: u8, size: (u16, u16)) -> Output {
        let saved = self.state().saved_camera_state_over(HashMap::new());
        let (output, global) = headless::add_output_with_saved(self.state(), n, size, &saved);
        self.output_globals.insert(output.name(), global);
        output
    }

    /// [`Fixture::add_output`] at a fractional output scale — `size` stays the
    /// mode in physical pixels, so the logical viewport shrinks by `scale`.
    pub fn add_output_scaled(&mut self, n: u8, size: (u16, u16), scale: f64) -> Output {
        let (output, global) = headless::add_output_scaled(self.state(), n, size, scale);
        self.output_globals.insert(output.name(), global);
        output
    }

    /// [`Fixture::add_output`] on a panel `size_mm` large, at the scale the udev
    /// backend connects it at.
    pub fn add_output_sized(&mut self, n: u8, size: (u16, u16), size_mm: (i32, i32)) -> Output {
        let (output, global) = headless::add_output_sized(self.state(), n, size, size_mm);
        self.output_globals.insert(output.name(), global);
        output
    }

    /// Disconnect an output the way the udev backend does: run the backend-
    /// independent disconnect policy, then disable and remove its `wl_output`
    /// global. udev delays the removal 10s for in-flight binds; the fixture pumps
    /// a few rounds between disable and remove so clients observe the disable
    /// deterministically.
    pub fn remove_output(&mut self, output: &Output) {
        let is_last = self.state().space.outputs().count() == 1;
        let dh = self.state().display_handle.clone();
        self.state().output_disconnected(output, is_last);
        self.state().output_globals.remove(&output.name());
        let global = self.output_globals.remove(&output.name()).unwrap();
        dh.disable_global::<DriftWm>(global.clone());
        self.pump(3);
        dh.remove_global::<DriftWm>(global);
        self.pump(3);
    }

    pub fn add_client(&mut self) -> ClientId {
        self.connect_client(ClientState::default())
    }

    /// A client connected through a security-context listener — a sandboxed
    /// app, denied the privileged globals.
    pub fn add_restricted_client(&mut self) -> ClientId {
        self.connect_client(ClientState {
            is_restricted: true,
            ..ClientState::default()
        })
    }

    /// A client taken for the X bridge driftwm spawned, which production
    /// recognises by its process id: every fixture client shares the test's.
    pub fn add_x_bridge_client(&mut self) -> ClientId {
        self.connect_client(ClientState {
            is_x_bridge: true,
            ..ClientState::default()
        })
    }

    fn connect_client(&mut self, data: ClientState) -> ClientId {
        let (sock1, sock2) = UnixStream::pair().unwrap();
        self.state.server.insert_client(sock1, data);

        let client = Client::new(sock2);
        let id = client.id;

        let fd = client.event_loop.as_fd().try_clone_to_owned().unwrap();
        let source = Generic::new(fd, Interest::READ, Mode::Level);
        let token = self
            .handle
            .insert_source(source, move |_, _, state: &mut FixtureState| {
                state.client(id).dispatch();
                Ok(PostAction::Continue)
            })
            .unwrap();
        self.client_tokens.insert(id, token);

        self.state.clients.push(client);
        self.roundtrip(id);
        id
    }

    /// Simulate abrupt client death: unregister the client's nested loop from
    /// the outer loop, then drop the client so its socket closes and the server
    /// observes the disconnect. Does not settle — the caller pumps and asserts.
    pub fn kill_client(&mut self, id: ClientId) {
        if let Some(token) = self.client_tokens.remove(&id) {
            self.handle.remove(token);
        }
        self.state.clients.retain(|c| c.id != id);
    }

    /// Dispatch the server loop `rounds` times with no client to roundtrip
    /// against. Used after `kill_client` to let the server process the socket
    /// close (destroy handlers, `retain_alive`, invariant check) to completion.
    pub fn pump(&mut self, rounds: usize) {
        for _ in 0..rounds {
            self.state.server.dispatch();
        }
    }

    pub fn client(&mut self, id: ClientId) -> &mut Client {
        self.state.client(id)
    }

    pub fn roundtrip(&mut self, id: ClientId) {
        let client = self.state.client(id);
        let data = client.send_sync();
        while !data.done.load(Ordering::Relaxed) {
            self.dispatch();
            // Also pump both endpoints directly: progress must never depend on
            // readiness propagating through the nested epoll chain, which can
            // (rarely) miss an edge.
            self.state.server.dispatch();
            self.state.client(id).dispatch();
        }
    }

    /// Roundtrip twice in a row. Configures are emitted from the server loop's
    /// commit callback, so they can trail the sync `done` and miss the client
    /// dispatch that observed `done`; a second roundtrip picks them up.
    pub fn double_roundtrip(&mut self, id: ClientId) {
        self.roundtrip(id);
        self.roundtrip(id);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // A panicking unwind is already failing the test; asserting here would
        // bury the real cause under a double-panic abort.
        if std::thread::panicking() || self.skip_baseline {
            return;
        }

        // Tear down whatever the scenario left connected before checking for
        // drainage. The disconnects are the teardown, not an app going away.
        self.touch_all_windows();
        for id in self.client_tokens.keys().copied().collect::<Vec<_>>() {
            self.kill_client(id);
        }

        // A scenario may leave outputs connected at teardown, so retire the
        // globals of the still-mapped ones. An entry for an unmapped output is
        // a leak: leave it for the comparison below. Go by the state's map, as
        // some scenarios add outputs through headless::add_output directly.
        let active = self
            .state()
            .space
            .outputs()
            .map(|o| o.name())
            .collect::<std::collections::HashSet<_>>();
        let names = self
            .state()
            .output_globals
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let dh = self.state().display_handle.clone();
        for name in names {
            if active.contains(&name)
                && let Some(global) = self.state().output_globals.remove(&name)
            {
                dh.disable_global::<DriftWm>(global.clone());
                dh.remove_global::<DriftWm>(global);
            }
        }

        let baseline = std::mem::take(&mut self.baseline);
        self.settle_to(&baseline);

        assert_eq!(
            self.state().debug_counters(),
            baseline,
            "fixture teardown left compositor state above baseline — a \
             window/surface/client-keyed collection leaked (see \
             DriftWm::debug_counters); tear the scenario down cleanly or call \
             skip_baseline_check"
        );
    }
}

impl FixtureState {
    pub fn client(&mut self, id: ClientId) -> &mut Client {
        self.clients.iter_mut().find(|c| c.id == id).unwrap()
    }
}
