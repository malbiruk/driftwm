use std::cell::RefCell;
use std::convert::Infallible;
use std::fmt::Display;
use std::hash::Hash;
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde::Serialize;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{
    self, EventSource, Interest, LoopHandle, Mode, Poll, PostAction, Readiness, RegistrationToken,
    Token, TokenFactory,
};
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::seat::WaylandFocus;

use crate::state::{
    DriftWm, NavZoom, RelaunchCommand, RevealPan, StageWindow, SuspendedId, is_click_through,
};
use driftwm::canvas::{CanvasLoc, CanvasRect, REL_I32_BOUND};
use driftwm::config::{CanvasSize, Config, ContextBindings, ModKey};
use driftwm::window_ext::WindowExt;

pub mod client;
pub mod protocol;

use self::protocol::{
    BindingInfo, BindingsInfo, CanvasInfo, CanvasMode, CanvasPoint, Event, OutputInfo,
    RelaunchCommandInfo, Reply, Request, Response, ScreenshotTarget, StateInfo, WindowSelector,
    socket_path,
};

/// Reject a command line longer than this (without a newline) — bounds the
/// per-connection buffer against a client that never terminates a command.
pub(crate) const MAX_COMMAND_SIZE: usize = 1 << 20;

/// Connections served at once. One past it is accepted and closed straight
/// away, which also takes it off the level-triggered listener.
pub(crate) const MAX_CONNECTIONS: usize = 1024;

/// Close a connection once its socket has taken nothing of a waiting reply for
/// this long. It starts once the reply is ready, so a slow command (a large
/// screenshot) doesn't eat into it.
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

/// The largest size a request may ask for: a looser outer gate than the
/// stand-in size cap, which clamps a suspended window afterward. Coordinates
/// share session restore's [`crate::state::POSITION_LIMIT`].
pub(crate) const SIZE_LIMIT: i32 = 32767;

/// The range of the screen coordinates of a `Region` with `from_screen`.
pub(crate) const SCREEN_COORD_LIMIT: i64 = i32::MAX as i64;

fn check_point(x: i64, y: i64) -> Result<(), String> {
    let limit = crate::state::POSITION_LIMIT;
    let range = -limit..=limit;
    if range.contains(&x) && range.contains(&y) {
        Ok(())
    } else {
        Err(format!("coordinates must be within ±{limit}"))
    }
}

fn check_size(w: i32, h: i32) -> Result<(), String> {
    if w <= SIZE_LIMIT && h <= SIZE_LIMIT {
        Ok(())
    } else {
        Err(format!("sizes must be at most {SIZE_LIMIT}"))
    }
}

pub struct IpcServer {
    socket_path: PathBuf,
}

impl IpcServer {
    pub fn new(
        event_loop: &LoopHandle<'static, DriftWm>,
        wayland_display: &str,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::new_at(event_loop, socket_path(wayland_display)?)
    }

    /// Bind the IPC listener at an explicit path instead of the
    /// `WAYLAND_DISPLAY`-derived one. Tests point this at a private temp dir so
    /// they never touch the live session's socket directory.
    pub fn new_at(
        event_loop: &LoopHandle<'static, DriftWm>,
        socket_path: PathBuf,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::with_cap(event_loop, socket_path, MAX_CONNECTIONS)
    }

    /// [`Self::new_at`], serving at most `max_connections` at once.
    pub(crate) fn with_cap(
        event_loop: &LoopHandle<'static, DriftWm>,
        socket_path: PathBuf,
        max_connections: usize,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        std::fs::remove_file(&socket_path).ok();
        if let Some(parent) = socket_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;
        std::fs::set_permissions(&socket_path, PermissionsExt::from_mode(0o600))?;

        tracing::info!("IPC socket started at {}", socket_path.display());

        // Each connection's callback holds a clone; calloop drops it with the
        // source, so the count is the live connections plus this one.
        let slots = Rc::new(());
        crate::listener::insert_listener(event_loop, "IPC", listener, move |listener, state| {
            loop {
                match listener.accept() {
                    Ok((stream, _)) if Rc::strong_count(&slots) > max_connections => {
                        tracing::debug!(
                            "IPC: {max_connections} connections open, closing a new one"
                        );
                        refuse_connection(stream, max_connections);
                    }
                    Ok((stream, _)) => accept_client(state, stream, slots.clone()),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(()),
                    Err(e) if crate::listener::out_of_resources(&e) => return Err(e),
                    // Any other accept error must never tear down the
                    // compositor — log and keep serving.
                    Err(e) => {
                        tracing::warn!("IPC accept error: {e}");
                        return Ok(());
                    }
                }
            }
        })?;

        Ok(Self { socket_path })
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        std::fs::remove_file(&self.socket_path).ok();
        tracing::debug!("IPC socket cleaned up");
    }
}

/// Tell a connection past the cap why it is closed, so `driftwm msg` reports
/// more than a missing reply. Never blocks: a fresh socket takes one short
/// line, and a write that fails anyway changes nothing.
fn refuse_connection(stream: UnixStream, max_connections: usize) {
    let _ = stream.set_nonblocking(true);
    let reply: Reply = Err(format!(
        "{max_connections} IPC connections are already open"
    ));
    if let Ok(line) = json_line(&reply) {
        let _ = (&stream).write_all(&line);
    }
}

/// A connection's socket, polled for what its outbox needs next: a plain
/// `Generic` keeps the interest it was made with.
struct ConnectionSource {
    socket: Generic<Rc<UnixStream>>,
    outbox: Rc<RefCell<Outbox>>,
}

impl EventSource for ConnectionSource {
    type Event = ();
    type Metadata = ();
    /// `false` ends the connection.
    type Ret = bool;
    /// An error would end the compositor's loop, so a client can't cause one.
    type Error = Infallible;

    fn process_events<F>(
        &mut self,
        _: Readiness,
        _: Token,
        mut callback: F,
    ) -> Result<PostAction, Self::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        Ok(if callback((), &mut ()) {
            PostAction::Reregister
        } else {
            PostAction::Remove
        })
    }

    fn register(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        self.socket.register(poll, tokens)
    }

    fn reregister(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        self.socket.interest = self.outbox.borrow().interest();
        self.socket.reregister(poll, tokens)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.socket.unregister(poll)
    }
}

/// Register an accepted connection as its own calloop source. The closure owns a
/// per-connection read buffer so partial commands survive across event-loop
/// ticks, and the connection's `slot` for as long as the source lives.
fn accept_client(state: &mut DriftWm, stream: UnixStream, slot: Rc<()>) {
    if let Err(e) = stream.set_nonblocking(true) {
        tracing::warn!("IPC: failed to set client nonblocking: {e}");
        return;
    }
    let stream = Rc::new(stream);
    let outbox = Rc::new(RefCell::new(Outbox::new(stream.clone())));
    let mut buffer: Vec<u8> = Vec::with_capacity(256);
    let source = ConnectionSource {
        socket: Generic::new(stream, Interest::READ, Mode::Level),
        outbox: outbox.clone(),
    };
    let served = outbox.clone();
    let registered = state
        .loop_handle
        .insert_source(source, move |(), (), state| {
            let _slot = &slot;
            let open = serve_connection(&served, &mut buffer, state).is_some();
            if !open {
                unsubscribe(&served, state);
            }
            open
        });
    match registered {
        Ok(token) => outbox.borrow_mut().source = Some(token),
        Err(e) => tracing::warn!("IPC: failed to register client connection: {e}"),
    }
}

/// Send what waits, then read once, answering each complete `\n`-terminated
/// command the buffer then holds. The source is level-triggered, so anything
/// still unread brings the callback back on the next turn of the loop, and a
/// client streaming requests can't keep the loop here. While a reply waits for
/// the socket, the commands behind it wait too, read or not. Returns `None`
/// once the connection is over.
fn serve_connection(
    outbox: &Rc<RefCell<Outbox>>,
    buffer: &mut Vec<u8>,
    state: &mut DriftWm,
) -> Option<()> {
    let reply_waited = outbox.borrow().reply_pending;
    outbox.borrow_mut().flush().ok()?;
    if !reply_waited {
        let mut chunk = [0u8; 1024];
        let read = (&*outbox.borrow().stream).read(&mut chunk);
        let n = match read {
            Ok(0) => return None, // EOF
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Some(()),
            Err(e) => {
                tracing::warn!("IPC read error: {e}");
                return None;
            }
        };
        buffer.extend_from_slice(&chunk[..n]);
        if buffer.len() > MAX_COMMAND_SIZE {
            tracing::warn!("IPC command too large, disconnecting");
            return None;
        }
        // Only the bytes just read can complete a command: rescanning a long
        // partial one on every read would stall the loop.
        if !chunk[..n].contains(&b'\n') {
            return Some(());
        }
    }
    while !outbox.borrow().reply_pending
        && let Some(nl) = buffer.iter().position(|&b| b == b'\n')
    {
        let line: Vec<u8> = buffer.drain(..=nl).collect();
        let reply = match serde_json::from_slice::<Request>(&line[..nl]) {
            // Needs the outbox, which `dispatch` doesn't get.
            Ok(Request::Subscribe) => subscribe(outbox, state),
            Ok(request) => json_line(&dispatch(request, state)),
            Err(e) => json_line(&Reply::Err(format!("invalid request: {e}"))),
        };
        outbox.borrow_mut().send_reply(&reply.ok()?).ok()?;
    }
    // A long command leaves its capacity behind on a connection that may live
    // on as a subscriber.
    buffer.shrink_to(4096);
    if outbox.borrow().reply_pending {
        close_if_stalled(outbox, state);
    }
    Some(())
}

/// Watch a waiting reply, closing the connection once the socket has taken
/// nothing of it for [`WRITE_TIMEOUT`].
fn close_if_stalled(outbox: &Rc<RefCell<Outbox>>, state: &DriftWm) {
    if outbox.borrow().watched {
        return;
    }
    let deadline = outbox.borrow().last_progress + WRITE_TIMEOUT;
    let connection = Rc::downgrade(outbox);
    let timer = state
        .loop_handle
        .insert_source(Timer::from_deadline(deadline), move |_, (), _| {
            let Some(outbox) = connection.upgrade() else {
                return TimeoutAction::Drop;
            };
            let mut outbox = outbox.borrow_mut();
            // A socket is polled as writable only once it is mostly empty, which
            // a slow reader may not get it to in time.
            let _ = outbox.write_out();
            if !outbox.reply_pending || outbox.writing.is_empty() {
                outbox.watched = false;
                return TimeoutAction::Drop;
            }
            let deadline = outbox.last_progress + WRITE_TIMEOUT;
            if Instant::now() < deadline {
                return TimeoutAction::ToInstant(deadline);
            }
            tracing::debug!("IPC: a client doesn't read its reply, disconnecting");
            // Wakes the connection's own source, whose write then fails.
            let _ = outbox.stream.shutdown(Shutdown::Both);
            TimeoutAction::Drop
        });
    outbox.borrow_mut().watched = timer.is_ok();
}

pub(crate) fn dispatch(request: Request, state: &mut DriftWm) -> Reply {
    // The animated setters (Camera/Zoom) only stash a target — they don't
    // self-schedule a frame — so every state-changing command needs the kick.
    // Pure queries don't, and shouldn't force a redraw.
    if is_mutating(&request) {
        state.mark_all_dirty();
    }

    match request {
        Request::Camera(arg) => cmd_camera(arg, state),
        Request::Zoom(arg) => cmd_zoom(arg, state),
        Request::Layout { short } => cmd_layout(short, state),
        Request::Cursor => cmd_cursor(state),
        Request::State => Ok(cmd_state(state)),
        Request::Bindings => Ok(Response::Bindings(bindings_info(&state.config))),
        Request::DebugCounters => Ok(Response::DebugCounters(state.debug_counters())),
        // Handled in serve_connection, which has the outbox Subscribe needs.
        Request::Subscribe => unreachable!("Subscribe is handled before dispatch"),
        Request::Focus(arg) => cmd_focus(arg, state),
        Request::Move { window, to } => cmd_move(window, to, state),
        Request::Resize { window, to } => cmd_resize(window, to, state),
        Request::Opacity { window, value } => cmd_opacity(window, value, state),
        Request::Pin { window, value } => cmd_pin(window, value, state),
        Request::ClickThrough { window, value } => cmd_click_through(window, value, state),
        Request::Close(sel) => cmd_close(sel, state),
        Request::Suspend(sel) => cmd_suspend(sel, state),
        Request::Relaunch(sel) => cmd_relaunch(sel, state),
        Request::RelaunchCommand {
            window,
            pids,
            command,
            label,
            clear,
        } => cmd_relaunch_command(window, &pids, command, label, clear, state),
        Request::Action(spec) => cmd_action(&spec, state),
        Request::Bookmark { name, to, delete } => cmd_bookmark(name, to, delete, state),
        Request::Screenshot {
            target,
            scale,
            path,
        } => cmd_screenshot(&target, scale, &path, state),
    }
}

fn is_mutating(request: &Request) -> bool {
    match request {
        Request::Camera(to) => to.is_some(),
        Request::Zoom(to) => to.is_some(),
        Request::Focus(window) => window.is_some(),
        Request::Move { window: _, to } => to.is_some(),
        Request::Resize { window: _, to } => to.is_some(),
        Request::Opacity { window: _, value } => value.is_some(),
        Request::Pin { window: _, value } => value.is_some(),
        Request::ClickThrough { window: _, value } => value.is_some(),
        Request::Close(_) | Request::Suspend(_) | Request::Relaunch(_) | Request::Action(_) => true,
        Request::RelaunchCommand {
            window: _,
            pids: _,
            command,
            label: _,
            clear,
        } => command.is_some() || *clear,
        // Setting or deleting a bookmark can flip an active-bookmark incumbent
        // without moving the camera; the per-frame refresh needs a render to
        // pick it up. Bare get/list (no `to`, no `delete`) stays a pure query.
        Request::Bookmark {
            name: _,
            to,
            delete,
        } => to.is_some() || *delete,
        Request::Layout { short: _ }
        | Request::Cursor
        | Request::State
        | Request::Bindings
        | Request::DebugCounters
        | Request::Subscribe
        | Request::Screenshot {
            target: _,
            scale: _,
            path: _,
        } => false,
    }
}

fn cmd_camera(arg: Option<(f64, f64)>, state: &mut DriftWm) -> Reply {
    match arg {
        None => {
            let (x, y) = camera_center(state);
            Ok(Response::Camera { x, y })
        }
        Some((x, y)) => {
            // Before the exit, so a malformed request can't tear down fullscreen
            // on its way to being rejected. serde_json parses `1e999` as `inf`
            // without error, and an infinite target never satisfies the camera
            // animation's arrival test — the viewport would never settle again.
            if !x.is_finite() || !y.is_finite() {
                return Err("camera coordinates must be finite numbers".to_string());
            }
            if !crate::state::valid_canvas_point(x, y) {
                return Err(format!(
                    "camera coordinates must be within ±{:e}",
                    crate::state::CAMERA_LIMIT
                ));
            }
            // Exit before deriving the target below: a fullscreen output
            // refuses camera moves, and the target is derived from the zoom,
            // which the park pins at 1.0 until the exit restores it.
            if state.is_fullscreen() {
                state.exit_fullscreen();
            }
            // (x, y) is the viewport center, Y-up. Through the anchor at the
            // zoom the view is heading to: a flight still under way steers by
            // its anchor every tick, which would drop a bare camera target.
            if let Some(output) = state.active_output() {
                let size = state.get_viewport_size();
                let center = Point::from((size.w as f64 / 2.0, size.h as f64 / 2.0));
                let zoom = state.navigation_target_zoom(&output, false);
                state.user_moved_camera();
                state.set_camera_anchor(&output, Point::from((x, -y)), center, zoom);
            }
            Ok(Response::Camera { x, y })
        }
    }
}

fn cmd_zoom(arg: Option<f64>, state: &mut DriftWm) -> Reply {
    match arg {
        None => Ok(Response::Zoom(state.zoom())),
        Some(zoom) => {
            if !zoom.is_finite() || zoom <= 0.0 {
                return Err("zoom must be a positive number".to_string());
            }
            // As in `cmd_camera`: exit first, since `zoom_to_anchored` below
            // anchors on the view the output is heading to, which the exit
            // restores.
            if state.is_fullscreen() {
                state.exit_fullscreen();
            }
            // Same bounds as keyboard/gesture zoom; reply reports what was applied.
            let clamped = zoom.clamp(state.min_zoom(), state.config.zoom_max);
            // Hold the centre of the view it is heading to (like keyboard
            // zoom): a `camera` request still in flight keeps its point there.
            state.zoom_to_anchored(clamped);
            Ok(Response::Zoom(clamped))
        }
    }
}

fn cmd_cursor(state: &mut DriftWm) -> Reply {
    let pointer = state.seat.get_pointer().ok_or("no pointer")?;
    let output = state.active_output().ok_or("no output")?;
    // The pointer is in canvas space on the active output, which follows it —
    // except while locked, when the stored location is already screen space
    // (see `SessionLockHandler::lock`).
    let location = pointer.current_location();
    let (camera, zoom, origin) = {
        let os = crate::state::output_state(&output);
        (os.camera, os.zoom, os.layout_position)
    };
    let (screen, canvas) = if state.session_lock.is_locked() {
        (location, None)
    } else {
        (
            driftwm::canvas::canvas_to_screen(driftwm::canvas::CanvasPos(location), camera, zoom).0,
            Some(CanvasPoint {
                x: location.x,
                y: -location.y,
            }),
        )
    };
    Ok(Response::Cursor {
        x: origin.x as f64 + screen.x,
        y: origin.y as f64 + screen.y,
        output: output.name(),
        canvas,
    })
}

fn cmd_layout(short: bool, state: &mut DriftWm) -> Reply {
    Ok(Response::Layout(if short {
        active_layout_short(state)
    } else {
        active_layout_name(state)
    }))
}

/// The active layout's full name in the seat's keymap (e.g. `English (US)`).
fn active_layout_name(state: &mut DriftWm) -> String {
    let keyboard = state.seat.get_keyboard().unwrap();
    keyboard.with_xkb_state(state, |ctx| {
        let xkb = ctx.xkb().lock().unwrap();
        xkb.layout_name(xkb.active_layout()).to_owned()
    })
}

/// The `input.keyboard.layout` token at the active XKB group index (e.g. `ru`),
/// for status bars that want the code rather than the full display name.
///
/// The stored config always matches the loaded keymap (init pins it on the
/// invalid-config fallback, reload swaps both together), so the index resolves;
/// the display-name fallback only guards a malformed token (e.g. a trailing comma).
pub(crate) fn active_layout_short(state: &mut DriftWm) -> String {
    let keyboard = state.seat.get_keyboard().unwrap();
    let index =
        keyboard.with_xkb_state(state, |ctx| ctx.xkb().lock().unwrap().active_layout().0) as usize;
    layout_code(&state.config.keyboard_layout.layout, index)
        .unwrap_or_else(|| active_layout_name(state))
}

/// The `index`-th code in a comma-separated layout list, trimmed; `None` if the
/// index is out of range or the token is empty (e.g. a trailing comma).
fn layout_code(layout_list: &str, index: usize) -> Option<String> {
    layout_list
        .split(',')
        .nth(index)
        .map(str::trim)
        .filter(|code| !code.is_empty())
        .map(str::to_owned)
}

fn bindings_info(config: &Config) -> BindingsInfo {
    fn sorted(mut list: Vec<BindingInfo>) -> Vec<BindingInfo> {
        list.sort_by(|a, b| (&a.trigger, &a.context).cmp(&(&b.trigger, &b.context)));
        list
    }
    fn binding(trigger: String, context: Option<&str>, action: String) -> BindingInfo {
        BindingInfo {
            trigger,
            context: context.map(str::to_owned),
            action,
        }
    }
    fn by_context<K: Display + Eq + Hash, V: Display>(
        bindings: &ContextBindings<K, V>,
    ) -> Vec<BindingInfo> {
        [
            (&bindings.anywhere, None),
            (&bindings.on_window, Some("on-window")),
            (&bindings.on_canvas, Some("on-canvas")),
        ]
        .into_iter()
        .flat_map(|(map, context)| {
            map.iter().map(move |(trigger, action)| {
                binding(trigger.to_string(), context, action.to_string())
            })
        })
        .collect()
    }

    let keys = config
        .iter_key_bindings()
        .map(|(combo, action)| binding(combo.to_string(), None, action.to_string()))
        .collect();
    let taps = config
        .iter_tap_bindings()
        .map(|(mods, action)| binding(mods.to_string(), None, action.to_string()))
        .collect();

    BindingsInfo {
        mod_key: match config.mod_key {
            ModKey::Alt => "alt",
            ModKey::Super => "super",
            ModKey::Mod3 => "mod3",
        }
        .to_owned(),
        keys: sorted(keys),
        taps: sorted(taps),
        mouse: sorted(by_context(&config.mouse)),
        gestures: sorted(by_context(&config.gestures)),
        touch: sorted(by_context(&config.touch_gestures)),
    }
}

fn cmd_state(state: &mut DriftWm) -> Response {
    Response::State(Box::new(state_info(state)))
}

/// Build the full state snapshot shared by the `state` reply and subscription
/// events, so the two representations can't drift.
pub(crate) fn state_info(state: &mut DriftWm) -> StateInfo {
    let windows = state.window_inventory();
    let (fullscreen, pinned) = state.screen_space_inventory();
    let (layers, canvas_layers) = state.layer_inventory();
    let uncaptured_layers = state.uncaptured_layers(&layers);
    let layout = active_layout_name(state);
    let layout_short = active_layout_short(state);
    let (caps_lock, num_lock) = state.lock_state();
    let camera = camera_center(state);
    let zoom = state.zoom();

    let active = state.active_output();
    let outputs = state
        .space
        .outputs()
        .map(|output| {
            let (cam, z, active_bookmark) = {
                let os = crate::state::output_state(output);
                (os.camera, os.zoom, os.active_bookmark.clone())
            };
            let logical = crate::state::output_logical_size(output);
            OutputInfo {
                name: output.name(),
                camera: driftwm::canvas::viewport_center(cam, z, logical),
                zoom: z,
                size: [logical.w, logical.h],
                active: active.as_ref() == Some(output),
                active_bookmark,
            }
        })
        .collect();

    // The focused output's incumbent — the value ext-workspace advertises.
    let active_bookmark =
        active.and_then(|o| crate::state::output_state(&o).active_bookmark.clone());

    StateInfo {
        camera,
        zoom,
        canvas: canvas_info(state),
        layout,
        layout_short,
        caps_lock,
        num_lock,
        windows,
        fullscreen,
        pinned,
        layers,
        uncaptured_layers,
        canvas_layers,
        outputs,
        active_bookmark,
    }
}

pub(crate) fn canvas_info(state: &DriftWm) -> CanvasInfo {
    let mode = match state.config.canvas_size {
        CanvasSize::Infinite => CanvasMode::Infinite,
        CanvasSize::Fixed(_) => CanvasMode::Fixed,
        CanvasSize::Windows => CanvasMode::Windows,
    };
    let rule = state.canvas_bounds().map(|rect| rect.to_rule());
    CanvasInfo {
        mode,
        position: rule.map(|(position, _)| position),
        size: rule.map(|(_, size)| size),
    }
}

/// Resolve a selector to a live window. `None` = the focused window. AppId
/// matching is a case-insensitive substring search that skips widgets; id
/// lookup is exact and reaches widgets too.
fn window_by_selector(
    state: &DriftWm,
    selector: Option<&WindowSelector>,
) -> Result<smithay::desktop::Window, String> {
    match selector {
        None => state
            .focused_window()
            .ok_or_else(|| "no focused window".to_string()),
        Some(WindowSelector::Id(n)) => state
            .stage
            .window_by_id(driftwm::stage::ElementId(*n))
            .and_then(|w| w.client())
            .cloned()
            .ok_or_else(|| format!("no window with id {n}")),
        Some(WindowSelector::AppId(s)) => {
            let needle = s.to_lowercase();
            state
                .stage
                .windows()
                .filter_map(|w| w.client())
                .find(|w| {
                    !w.is_widget()
                        && w.app_id_or_class()
                            .is_some_and(|a| a.to_lowercase().contains(&needle))
                })
                .cloned()
                .ok_or_else(|| format!("no window matching '{needle}'"))
        }
    }
}

/// Whether `window` is still to be put on screen: its placement is to come, or
/// it is held back for a deferred adopt. Until then its position and size are
/// provisional.
fn not_on_screen_yet(state: &DriftWm, window: &smithay::desktop::Window) -> bool {
    window
        .wl_surface()
        .is_some_and(|s| state.queues_geometry_request(&s))
}

/// Resolve a selector to a suspended window's [`SuspendedId`], if it names one.
/// `None` selector resolves to the gated-focused suspended window. Id matches
/// the stage `ElementId` (the IPC handle, stable across suspend/relaunch);
/// AppId is a case-insensitive substring match on the original app_id.
fn suspended_by_selector(
    state: &DriftWm,
    selector: Option<&WindowSelector>,
) -> Option<SuspendedId> {
    match selector {
        None => state.gated_suspended_focus(),
        Some(WindowSelector::Id(n)) => state
            .stage
            .window_by_id(driftwm::stage::ElementId(*n))
            .and_then(|w| w.suspended())
            .map(|s| s.id),
        Some(WindowSelector::AppId(s)) => {
            let needle = s.to_lowercase();
            state
                .stage
                .windows()
                .filter_map(|w| w.suspended())
                .find(|s| s.identity.app_id.to_lowercase().contains(&needle))
                .map(|s| s.id)
        }
    }
}

/// IPC handle + app_id for a suspended window (its stage `ElementId`), for the
/// `Focused` reply.
fn suspended_focused_info(state: &DriftWm, id: SuspendedId) -> Option<protocol::FocusedWindow> {
    let element = state
        .stage
        .windows()
        .find(|w| w.suspended().is_some_and(|s| s.id == id))?;
    Some(protocol::FocusedWindow {
        id: state.stage.id_of(element)?.0,
        app_id: element.app_id_or_class(),
    })
}

fn cmd_focus(arg: Option<WindowSelector>, state: &mut DriftWm) -> Reply {
    let Some(selector) = arg else {
        // Report the focused window, preferring a live client and falling back
        // to a focused suspended stand-in.
        if let Some(w) = state.focused_window() {
            return Ok(Response::Focused(Some(focused_window_info(state, &w))));
        }
        let info = state
            .gated_suspended_focus()
            .and_then(|id| suspended_focused_info(state, id));
        return Ok(Response::Focused(info));
    };
    // A live client wins over a same-named suspended stand-in; a selector that
    // resolves only to a stand-in navigates to it (focus + raise + pan).
    let window = match window_by_selector(state, Some(&selector)) {
        Ok(window) => window,
        Err(e) => {
            let Some(id) = suspended_by_selector(state, Some(&selector)) else {
                return Err(e);
            };
            let info = suspended_focused_info(state, id);
            if let Some(s) = state.find_suspended(id) {
                state.reveal_element(&StageWindow::Suspended(s), RevealPan::Park(NavZoom::Keep));
            }
            return Ok(Response::Focused(info));
        }
    };
    state.touch_young_window(&window);
    // Widgets are only reachable by id (the app_id search skips them) and can't
    // take focus.
    if window.is_widget() {
        let id = focused_window_info(state, &window).id;
        return Err(format!("window #{id} is a widget and cannot be focused"));
    }
    // A window not on screen yet is about to be put somewhere, and before its
    // first buffer a keyboard enter is unusable: the placement's own focus is
    // then a no-op, so the client could stay unfocused. Its placement or reveal
    // decides whether it takes the keyboard.
    if not_on_screen_yet(state, &window) {
        let id = focused_window_info(state, &window).id;
        return Err(format!(
            "window #{id} is not on screen yet and cannot be focused"
        ));
    }
    let info = focused_window_info(state, &window);
    let zoom = NavZoom::from_reset(state.config.zoom_reset_on_activation);
    state.reveal_element(&StageWindow::Client(window), RevealPan::Park(zoom));
    Ok(Response::Focused(Some(info)))
}

fn focused_window_info(
    state: &DriftWm,
    window: &smithay::desktop::Window,
) -> protocol::FocusedWindow {
    protocol::FocusedWindow {
        id: state
            .stage
            .id_of(window)
            .expect("window from the stage has an id")
            .0,
        app_id: window.app_id_or_class(),
    }
}

/// Reuses the config-file parser so the IPC `action` command stays in lockstep
/// with keybindable actions.
fn cmd_action(spec: &str, state: &mut DriftWm) -> Reply {
    let action = driftwm::config::parse_action(spec)?;
    if let Some(window) = state.focused_window() {
        state.touch_young_window(&window);
    }
    state.execute_action(&action);
    Ok(Response::Ok)
}

/// List / get / set / delete bookmarks. The registry is a flat name → [x, y]
/// (Y-up) map that the config seeds and set-bookmark/reload also mutate; every
/// change here marks the durable session dirty. Never touches zoom.
fn cmd_bookmark(
    name: Option<String>,
    to: Option<(f64, f64)>,
    delete: bool,
    state: &mut DriftWm,
) -> Reply {
    if delete {
        let name = name.ok_or_else(|| "bookmark delete requires a name".to_string())?;
        if to.is_some() {
            return Err("bookmark delete does not take coordinates".to_string());
        }
        if state.bookmarks.remove(&name).is_none() {
            return Err(format!("no bookmark named '{name}'"));
        }
        state.session_store_mark_dirty();
        return Ok(Response::Ok);
    }
    match (name, to) {
        // No name and no coordinates → list everything (BTreeMap sorts by name).
        (None, None) => Ok(Response::Bookmarks(state.bookmarks.clone())),
        // Coordinates without a name can't identify a bookmark to set.
        (None, Some(_)) => Err("bookmark coordinates require a name".to_string()),
        (Some(name), None) => {
            let &[x, y] = state
                .bookmarks
                .get(&name)
                .ok_or_else(|| format!("no bookmark named '{name}'"))?;
            Ok(Response::Bookmark { x, y })
        }
        (Some(name), Some((x, y))) => {
            state.set_bookmark(name, [x, y])?;
            Ok(Response::Bookmark { x, y })
        }
    }
}

/// Resolve a selector to a stage element, **live client first**: a selector
/// naming both a client and a stand-in must reach the client, and only one
/// matching nothing live falls back to a stand-in. The order decides which
/// target an ambiguous `AppId` hits, so every window verb shares this.
fn element_by_selector(
    state: &DriftWm,
    selector: Option<&WindowSelector>,
) -> Result<StageWindow, String> {
    match window_by_selector(state, selector) {
        Ok(window) => Ok(StageWindow::Client(window)),
        Err(e) => {
            let Some(id) = suspended_by_selector(state, selector) else {
                return Err(e);
            };
            state
                .find_suspended(id)
                .map(StageWindow::Suspended)
                .ok_or_else(|| "suspended window is gone".to_string())
        }
    }
}

fn cmd_move(window: Option<WindowSelector>, to: Option<(i64, i64)>, state: &mut DriftWm) -> Reply {
    if let Some((x, y)) = to {
        check_point(x, y)?;
    }
    let window = match element_by_selector(state, window.as_ref())? {
        StageWindow::Client(window) => window,
        // No client to reconfigure: read or set the stand-in's canvas position
        // in place, without the re-raise `map_window` would carry.
        element @ StageWindow::Suspended(_) => {
            let size = driftwm::stage::StageElement::size(&element);
            let chrome = state.element_chrome(&element);
            return match to {
                None => {
                    let loc = state.stage.position_of(&element).unwrap_or_default();
                    let (x, y) = driftwm::canvas::content_to_rule(loc, size, chrome);
                    Ok(Response::Position { x, y })
                }
                Some(to) => {
                    let cur = state.stage.position_of(&element);
                    let (loc, (x, y)) = state.fenced_rule_point(cur, to, size, chrome);
                    state.stage.set_position(&element, loc);
                    let centre = Point::from((x as f64, -(y as f64)));
                    state.user_moved(&element, crate::state::Settle::Centre(centre));
                    Ok(Response::Position { x, y })
                }
            };
        }
    };
    match to {
        None => {
            if not_on_screen_yet(state, &window) {
                return Err("this window is not on screen yet".to_string());
            }
            // Committed geometry, matching what `msg state` and the state file
            // derive a position from, so the two can't disagree mid-settle.
            let size = window.geometry().size;
            let loc = state.stage.position_of(&window).unwrap_or_default();
            // The read arm answers before the canvas guard below, so it is the one
            // `move` path a fullscreen window — which wears no chrome — reaches.
            let chrome = state.reported_chrome(&window);
            let (x, y) = driftwm::canvas::content_to_rule(loc, size, chrome);
            Ok(Response::Position { x, y })
        }
        Some((x, y)) => {
            state.touch_young_window(&window);
            // A pinned window renders at its pin, a fullscreen one at its
            // camera park, and one whose placement is still to come — or that
            // is held back for a deferred adopt — is about to be put somewhere:
            // writing the canvas position would silently do nothing, displace
            // the park, or be overwritten.
            if state.is_pinned(&window)
                || state.is_window_fullscreen(&window)
                || not_on_screen_yet(state, &window)
            {
                return Err(
                    "this window has no canvas position to move: it is pinned, fullscreen, or \
                     not on screen yet"
                        .into(),
                );
            }
            // Activating is only consistent when the target already holds
            // focus; a selector can reach any window. Widgets never activate.
            let activate = state.focused_window().as_ref() == Some(&window) && !window.is_widget();
            let (x, y) = state.map_window_to_rule_point(&window, x, y, activate);
            // The restack bumps the blur geometry generation, which frosted
            // windows over the widget's old and new rect sample.
            if window.is_widget() {
                state.enforce_below_windows();
            }
            Ok(Response::Position { x, y })
        }
    }
}

fn cmd_resize(
    window: Option<WindowSelector>,
    to: Option<(i32, i32)>,
    state: &mut DriftWm,
) -> Reply {
    let element = element_by_selector(state, window.as_ref())?;

    // Fullscreen-aware because the read arm below answers before the canvas
    // guard; on the set path the guard rejects a fullscreen window anyway.
    let chrome = state.reported_chrome(&element);

    let Some((width, height)) = to else {
        if let StageWindow::Client(window) = &element
            && not_on_screen_yet(state, window)
        {
            return Err("this window is not on screen yet".to_string());
        }
        // Committed size, matching what `msg state` and the state file report,
        // so the two can't disagree mid-settle.
        let size = chrome.frame_size(driftwm::stage::StageElement::size(&element));
        return Ok(Response::Size {
            width: size.w,
            height: size.h,
        });
    };

    if let StageWindow::Client(window) = &element {
        state.touch_young_window(window);
    }
    if width <= 0 || height <= 0 {
        return Err("size must be positive".to_string());
    }
    check_size(width, height)?;
    // A pinned window has no canvas rect to write: its pin says where it is.
    let pinned = element.client().filter(|window| {
        state.is_pinned(*window)
            && !window.widget_is_immovable()
            && !not_on_screen_yet(state, window)
    });
    // A fullscreen window fills its output, an immovable widget is nailed to the
    // canvas, and one held back for a deferred adopt is about to be replaced —
    // none of them hold a canvas rect a resize could write.
    if pinned.is_none() && !state.is_movable_window(&element) {
        return Err(
            "this window has no canvas size to set: it is fullscreen, an immovable widget, \
             or not on screen yet"
                .into(),
        );
    }
    // A live grab recomputes the rect absolutely from its own start anchors on
    // every motion tick, so anything written mid-drag is erased by the next one.
    // The settling tail counts too: `handle_resize_commit` still owes a
    // top/left edge compensation, and this call clears every witness
    // `placement_owns_size` would have used to skip it.
    //
    // Only the window being dragged carries the state this reads, not the
    // snapped neighbours a cluster drag carries along — a resize aimed at one of
    // those is accepted and then overwritten by the drag's next tick.
    if state.element_under_interactive_grab(&element) {
        return Err(
            "this window is under an interactive move or resize, or still settling one".to_string(),
        );
    }

    // The request names a visual frame; the client's own min/max hints, and
    // everything downstream of here, are content-space. Deflate, clamp there, and
    // re-inflate for the echo.
    let requested = chrome.content_size(Size::from((width, height)));
    let (width, height) =
        crate::state::resize_constraints(&element, chrome).clamp(requested.w, requested.h);
    if let Some(window) = pinned {
        state.resize_pinned(window, Size::from((width, height)));
        let echo = chrome.frame_size(Size::from((width, height)));
        return Ok(Response::Size {
            width: echo.w,
            height: echo.h,
        });
    }
    let current = state.requested_element_size(&element);
    let loc = state.stage.position_of(&element).unwrap_or_default();
    // Center-preserving: half the size delta off each axis. Chrome is a constant
    // offset across the resize, so holding the frame's center is the same
    // arithmetic as holding the content's and needs no term of its own.
    let loc = loc + Point::from(((current.w - width) / 2, (current.h - height) / 2));
    // Raise a client, as `move` does; leave a stand-in's z-order alone, as
    // `move` also does.
    let raise = matches!(element, StageWindow::Client(_));
    // Absolute: this rect is the whole answer, so there is no promise for a later
    // call to reconcile against.
    let given = state.resize_element_to(&element, Size::from((width, height)), loc, raise, None);
    let echo = chrome.frame_size(given);
    Ok(Response::Size {
        width: echo.w,
        height: echo.h,
    })
}

/// Runtime per-window opacity. A set writes a pin into the stored
/// `AppliedWindowRule`, and applies to anything the compositor renders, so no
/// widget/pinned/fullscreen guard.
fn cmd_opacity(window: Option<WindowSelector>, value: Option<f64>, state: &mut DriftWm) -> Reply {
    let window = window_by_selector(state, window.as_ref())?;
    let surface = window
        .wl_surface()
        .ok_or_else(|| "window has no surface".to_string())?;
    match value {
        None => {
            let focused = state.focus_root_window();
            Ok(Response::Opacity(
                state.effective_opacity_of(&window, focused.as_ref()),
            ))
        }
        Some(v) => {
            state.touch_young_window(&window);
            // Reject rather than clamp: the docs promise commands fail on bad values.
            if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                return Err("opacity must be between 0.0 and 1.0".to_string());
            }
            // The placement pass still to come rewrites the stored record when a
            // rule matches, so the value would be lost. A window only held back
            // for a deferred adopt would keep it, and is refused anyway so every
            // verb shares one "not on screen yet" rule.
            if not_on_screen_yet(state, &window) {
                return Err("this window is not on screen yet".to_string());
            }
            smithay::wayland::compositor::with_states(&surface, |states| {
                states.data_map.insert_if_missing_threadsafe(|| {
                    std::sync::Mutex::new(driftwm::config::AppliedWindowRule::default())
                });
                states
                    .data_map
                    .get::<std::sync::Mutex<driftwm::config::AppliedWindowRule>>()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .opacity = Some(v);
            });
            Ok(Response::Opacity(v))
        }
    }
}

/// Screen-pinning as a bool: the scriptable form of `toggle-pin-to-screen`.
fn cmd_pin(window: Option<WindowSelector>, value: Option<bool>, state: &mut DriftWm) -> Reply {
    let window = match element_by_selector(state, window.as_ref())? {
        StageWindow::Client(window) => window,
        StageWindow::Suspended(_) => return Err("stand-ins can't be pinned".to_string()),
    };
    let pinned = state.is_pinned(&window);
    let Some(value) = value else {
        return Ok(Response::Pin(pinned));
    };
    state.touch_young_window(&window);
    // Fullscreen holds the pin for its duration — entry stashes it, exit
    // restores it — so neither direction is settable until the window leaves.
    if state.is_window_fullscreen(&window) {
        return Err("fullscreen windows can't be pinned".to_string());
    }
    if value == pinned {
        return Ok(Response::Pin(value));
    }
    if value {
        // Not on screen yet: a pin would be taken from a provisional position,
        // which the placement never re-derives, and the reveal maps a held-back
        // window into a slot a pin would make visually inert.
        if not_on_screen_yet(state, &window) {
            return Err("this window is not on screen yet".to_string());
        }
        state.pin_window(&window)?;
    } else {
        // Activating is only consistent when the target already holds focus; a
        // selector can reach any window. Widgets never activate.
        let activate = state.focused_window().as_ref() == Some(&window) && !window.is_widget();
        state.unpin_window(&window, activate);
        // The restack bumps the blur geometry generation (see `cmd_move`).
        if window.is_widget() {
            state.enforce_below_windows();
        }
    }
    Ok(Response::Pin(value))
}

/// Click-through as a bool: the scriptable form of `toggle-click-through`.
fn cmd_click_through(
    window: Option<WindowSelector>,
    value: Option<bool>,
    state: &mut DriftWm,
) -> Reply {
    let window = match element_by_selector(state, window.as_ref())? {
        StageWindow::Client(window) => window,
        StageWindow::Suspended(_) => return Err("stand-ins can't be click-through".to_string()),
    };
    let Some(value) = value else {
        return Ok(Response::ClickThrough(is_click_through(&window)));
    };
    state.touch_young_window(&window);
    state.set_click_through(&window, value)?;
    Ok(Response::ClickThrough(value))
}

fn cmd_close(sel: Option<WindowSelector>, state: &mut DriftWm) -> Reply {
    match window_by_selector(state, sel.as_ref()) {
        Ok(window) => {
            state.touch_young_window(&window);
            // An explicit `msg close` is a real close — it must not convert
            // under `suspend_on_close`.
            state.mark_real_close(&window);
            window.send_close();
            Ok(Response::Ok)
        }
        // No live client — a suspended stand-in has none to close, so `msg
        // close` dismisses it.
        Err(e) => match suspended_by_selector(state, sel.as_ref()) {
            Some(id) => {
                state.dismiss_suspended(id);
                Ok(Response::Ok)
            }
            None => Err(e),
        },
    }
}

/// Suspend the window a selector names (the focused one when `None`) without
/// touching focus, so it works whatever holds the keyboard, a lock or an
/// exclusive layer included, and ends no fullscreen but the target's own. A
/// window driftwm cannot relaunch is closed instead, still with an Ok reply.
fn cmd_suspend(sel: Option<WindowSelector>, state: &mut DriftWm) -> Reply {
    let window = match window_by_selector(state, sel.as_ref()) {
        Ok(window) => window,
        Err(e) => {
            return match suspended_by_selector(state, sel.as_ref()) {
                Some(_) => Err("window is already suspended".to_string()),
                None => Err(e),
            };
        }
    };
    state.touch_young_window(&window);
    if window.is_widget() {
        return Err("widgets cannot be suspended".to_string());
    }
    // The window itself must not be a dialog/modal (same restriction as the
    // `suspend-window` action).
    if window.parent_surface().is_some() || window.is_modal() {
        return Err("cannot suspend a dialog".to_string());
    }
    // A window with an open modal child is ineligible too, as for the binding,
    // whose focus would sit on the child.
    if state.topmost_modal_child(&window).is_some() {
        return Err("window has an open modal dialog".to_string());
    }
    // A window whose placement is still to come has only a provisional size and
    // position to make a stand-in from. One held back for a deferred adopt is
    // the exception: it already has the slot its stand-in takes over.
    if !state.hidden_by_deferred_adopt(&window) && not_on_screen_yet(state, &window) {
        return Err("this window is not on screen yet".to_string());
    }
    // Captured before `suspend_window` exits the fullscreen: until the client
    // acks the exit it reports the fullscreen size, which the stand-in would
    // otherwise take.
    let restore_rect = state.fullscreen_restore_rect(&window);
    state.suspend_window(&window, restore_rect);
    Ok(Response::Ok)
}

/// Relaunch a suspended window by selector (the focused stand-in when `None`).
fn cmd_relaunch(sel: Option<WindowSelector>, state: &mut DriftWm) -> Reply {
    let id = suspended_by_selector(state, sel.as_ref())
        .ok_or_else(|| "no suspended window matching selector".to_string())?;
    // Captured before the call, so a failed relaunch can name the app in the error.
    let name = state
        .find_suspended(id)
        .map(|s| s.identity.display_name.clone());
    if state.relaunch_suspended(id) {
        Ok(Response::Ok)
    } else {
        let name = name.unwrap_or_else(|| "the app".to_string());
        Err(format!("{name} is no longer installed"))
    }
}

enum RelaunchTarget {
    Live(smithay::desktop::Window),
    Suspended(std::rc::Rc<crate::state::SuspendedWindow>),
}

/// Get, set, or clear a window's relaunch command; target resolution is
/// documented on [`Request::RelaunchCommand`].
fn cmd_relaunch_command(
    sel: Option<WindowSelector>,
    pids: &[u32],
    command: Option<Vec<String>>,
    label: Option<String>,
    clear: bool,
    state: &mut DriftWm,
) -> Reply {
    // A blank label is no label, so `{"label":"","clear":true}` still clears.
    let label = label.filter(|label| !label.trim().is_empty());
    if label.is_some() && command.is_none() {
        return Err("a label needs a command".to_string());
    }
    let command = match command {
        Some(argv) => Some(RelaunchCommand::new(argv, label).ok_or("relaunch command is empty")?),
        None => None,
    };
    let target = if sel.is_some() {
        match window_by_selector(state, sel.as_ref()) {
            Ok(window) => RelaunchTarget::Live(window),
            Err(e) => suspended_by_selector(state, sel.as_ref())
                .and_then(|id| state.find_suspended(id))
                .map(RelaunchTarget::Suspended)
                .ok_or(e)?,
        }
    } else {
        let owned = |pid: u32| -> Vec<smithay::desktop::Window> {
            state
                .stage
                .windows()
                .filter_map(|w| w.client())
                .filter(|w| {
                    w.wl_surface()
                        .is_some_and(|s| state.client_pid(&s) == Some(pid))
                })
                .cloned()
                .collect()
        };
        let Some((pid, windows)) = pids
            .iter()
            .map(|&pid| (pid, owned(pid)))
            .find(|(_, windows)| !windows.is_empty())
        else {
            return Err("no window owned by this process or its ancestors".to_string());
        };
        // The nearest process with any window decides, even when none of them
        // can become a stand-in: walking on would land on the window of
        // whatever launched it, e.g. the terminal a widget was started from.
        // Dialogs don't count, so an app with one open still resolves to its
        // main window.
        let mut eligible: Vec<_> = windows
            .into_iter()
            .filter(|w| !w.is_widget() && w.parent_surface().is_none() && !w.is_modal())
            .collect();
        match eligible.len() {
            0 => {
                return Err(format!(
                    "process {pid} owns no window that can be suspended; pick one with --id"
                ));
            }
            1 => RelaunchTarget::Live(eligible.remove(0)),
            n => {
                return Err(format!(
                    "process {pid} owns {n} windows; pick one with --id"
                ));
            }
        }
    };

    let update = clear || command.is_some();
    match target {
        RelaunchTarget::Live(window) => {
            if update {
                RelaunchCommand::set(&window, command);
            } else {
                return Ok(relaunch_command_reply(RelaunchCommand::get(&window)));
            }
        }
        RelaunchTarget::Suspended(s) => {
            if update {
                *s.relaunch_command.borrow_mut() = command;
            } else {
                return Ok(relaunch_command_reply(s.relaunch_command.borrow().clone()));
            }
        }
    }
    state.session_store_mark_dirty();
    Ok(Response::Ok)
}

fn relaunch_command_reply(command: Option<RelaunchCommand>) -> Response {
    Response::RelaunchCommand(command.map(|command| RelaunchCommandInfo {
        command: command.argv().to_vec(),
        label: command.label().map(String::from),
    }))
}

/// Capture a screenshot synchronously to `path`.
///
/// The renderer lives on the backend, so we take it out of `state` to split the
/// borrow (as the render loop does) and put it back on every path.
fn cmd_screenshot(target: &ScreenshotTarget, scale: f64, path: &str, state: &mut DriftWm) -> Reply {
    if !std::path::Path::new(path).is_absolute() {
        return Err("screenshot path must be absolute".to_string());
    }
    let (region, isolate) = resolve_screenshot_region(target, state)?;
    // `window` captures isolate the window on transparency; every other target is
    // a scene capture with the background.
    let include_background = !matches!(target, ScreenshotTarget::Window { .. });

    let mut backend = state
        .backend
        .take()
        .ok_or("no renderer available for capture")?;
    let result = backend.with_renderer(|renderer| {
        crate::render::capture_region_to_png(
            state,
            renderer,
            region,
            scale,
            include_background,
            isolate.as_ref(),
            std::path::Path::new(path),
        )
    });
    state.backend = Some(backend);

    let cap = result.ok_or("primary GPU renderer unavailable")??;
    Ok(Response::Screenshot {
        path: path.to_string(),
        width: cap.width,
        height: cap.height,
    })
}

/// Resolve a screenshot target to an internal canvas rect (top-left, Y-down)
/// and, for a `window` target, the element to compose in isolation (`None` for
/// scene targets, which render every window).
pub(crate) fn resolve_screenshot_region(
    target: &ScreenshotTarget,
    state: &DriftWm,
) -> Result<(CanvasRect, Option<crate::state::StageWindow>), String> {
    let (rect, isolate) = screenshot_target_rect(target, state)?;
    // Refused before the rect narrows: the capture works in i32 sizes from here.
    if rect.size.w > REL_I32_BOUND || rect.size.h > REL_I32_BOUND {
        return Err(format!(
            "region width and height must be at most {REL_I32_BOUND} canvas pixels"
        ));
    }
    // Every target resolves to whole values, so the rounding is exact.
    let region = CanvasRect::new(
        CanvasLoc::rounded(rect.loc),
        Size::from((rect.size.w as i32, rect.size.h as i32)),
    );
    Ok((region, isolate))
}

/// [`resolve_screenshot_region`]'s rect, before it is checked and narrowed.
fn screenshot_target_rect(
    target: &ScreenshotTarget,
    state: &DriftWm,
) -> Result<(Rectangle<f64, Logical>, Option<crate::state::StageWindow>), String> {
    use crate::state::StageWindow;
    match target {
        ScreenshotTarget::Viewport => {
            let output = state.active_output().ok_or("no active output to capture")?;
            Ok((crate::state::output_viewport_rect(&output).to_f64(), None))
        }
        ScreenshotTarget::Window { window } => {
            // A selector resolving only to a stand-in captures its chrome in
            // isolation (docs promise suspended ids screenshot). Pinned and
            // fullscreen clients capture fine too — `window_visual_rect` returns
            // the right rect for both.
            let element = element_by_selector(state, window.as_ref())?;
            let rect = match &element {
                StageWindow::Client(w) => window_visual_rect(state, w)
                    .ok_or_else(|| "window has no capturable area".to_string())?,
                StageWindow::Suspended(_) => state
                    .visual_frame_rect(&element)
                    .map(snap_rect_to_rect)
                    .ok_or_else(|| "suspended window has no capturable area".to_string())?,
            };
            Ok((rect, Some(element)))
        }
        ScreenshotTarget::All => {
            // Union over every canvas element, stand-ins included — the capture
            // renders their chrome, so an all-suspended canvas must frame them,
            // not error "no windows to capture".
            let mut acc: Option<Rectangle<f64, Logical>> = None;
            for element in state.stage.windows() {
                let r = match element {
                    StageWindow::Client(w) if state.is_canvas_window(w) => {
                        window_visual_rect(state, w)
                    }
                    StageWindow::Suspended(_) => {
                        state.visual_frame_rect(element).map(snap_rect_to_rect)
                    }
                    _ => None,
                };
                let Some(r) = r else {
                    continue;
                };
                acc = Some(match acc {
                    Some(a) => union_rect(a, r),
                    None => r,
                });
            }
            let rect = acc.ok_or_else(|| "no windows to capture".to_string())?;
            // Frame the windows with `fit_padding` canvas units of margin.
            // `fit_padding` is defined as screen px at the fit zoom; applied in
            // canvas units it equals that px count only at `--scale 1`.
            let pad = state.config.zoom_fit_padding.max(0.0).round();
            Ok((
                Rectangle::new(
                    Point::from((rect.loc.x - pad, rect.loc.y - pad)),
                    Size::from((rect.size.w + 2.0 * pad, rect.size.h + 2.0 * pad)),
                ),
                None,
            ))
        }
        ScreenshotTarget::Region {
            x,
            y,
            w,
            h,
            from_screen,
        } => {
            let (x, y, w, h, from_screen) = (*x, *y, *w, *h, *from_screen);
            if w <= 0 || h <= 0 {
                return Err("region width and height must be positive".to_string());
            }
            check_point(x, y)?;
            check_size(w, h)?;
            if from_screen {
                // slurp coords live in the output *layout* space (`current_location()`,
                // what wl_output/xdg-output advertise), NOT the output's position in the
                // canvas Space (which tracks the camera). Map through the output hit.
                let layout_range = -SCREEN_COORD_LIMIT..=SCREEN_COORD_LIMIT;
                if !layout_range.contains(&x) || !layout_range.contains(&y) {
                    return Err(format!(
                        "screen coordinates must be within ±{SCREEN_COORD_LIMIT}"
                    ));
                }
                let point = Point::<i32, Logical>::from((x as i32, y as i32));
                let output = state
                    .space
                    .outputs()
                    .find(|o| {
                        Rectangle::new(o.current_location(), crate::state::output_logical_size(o))
                            .contains(point)
                    })
                    .cloned()
                    .or_else(|| state.active_output())
                    .ok_or("no output for the screen region")?;
                let layout_pos = output.current_location();
                let (camera, zoom) = {
                    let os = crate::state::output_state(&output);
                    (os.camera, os.zoom)
                };
                let canvas_x = camera.x + (x - i64::from(layout_pos.x)) as f64 / zoom;
                let canvas_y = camera.y + (y - i64::from(layout_pos.y)) as f64 / zoom;
                // Zoomed out, a screen point in range can land on the canvas
                // far past it.
                if !crate::state::within_window_range(canvas_x, canvas_y) {
                    return Err("region lies past the canvas range".to_string());
                }
                // Above 1 the region is the smallest whole-px one holding the
                // selection: rounding could miss its edges by half a zoom step
                // and empty a small one.
                let (loc, size) = if zoom > 1.0 {
                    let far_x = canvas_x + w as f64 / zoom;
                    let far_y = canvas_y + h as f64 / zoom;
                    let loc = CanvasLoc::rounded(Point::from((canvas_x.floor(), canvas_y.floor())));
                    (
                        loc,
                        Size::<i32, Logical>::from((
                            (far_x.ceil() - canvas_x.floor()) as i32,
                            (far_y.ceil() - canvas_y.floor()) as i32,
                        )),
                    )
                } else {
                    (
                        CanvasLoc::rounded(Point::from((canvas_x, canvas_y))),
                        Size::<i32, Logical>::from((
                            (w as f64 / zoom).round() as i32,
                            (h as f64 / zoom).round() as i32,
                        )),
                    )
                };
                Ok((CanvasRect::new(loc, size).to_f64(), None))
            } else {
                let size = Size::<i32, Logical>::from((w, h));
                let loc = driftwm::canvas::rule_to_internal(x, y, size);
                Ok((CanvasRect::new(loc, size).to_f64(), None))
            }
        }
    }
}

/// A window's full visual extent on the canvas: its content plus everything its
/// chrome paints around it, resolved the way `compose_capture_elements` draws
/// it. `None` if the window has no location or zero size.
fn window_visual_rect(
    state: &DriftWm,
    window: &smithay::desktop::Window,
) -> Option<Rectangle<f64, Logical>> {
    let loc = state.stage.position_of(window)?;
    let size = window.geometry().size;
    if size.w <= 0 || size.h <= 0 {
        return None;
    }
    let wl_surface = window.wl_surface()?;
    let chrome =
        crate::render::WindowChrome::resolve(state, &wl_surface, state.stage.is_fullscreen(window));
    Some(chrome.reach_around(CanvasRect::new(loc, size).to_f64()))
}

/// A `SnapRect` (f64 canvas bounds) rounded out to whole canvas pixels, for
/// framing a suspended stand-in in a screenshot region.
fn snap_rect_to_rect(r: driftwm::layout::snap::SnapRect) -> Rectangle<f64, Logical> {
    let x = r.x_low.floor();
    let y = r.y_low.floor();
    // Anchor and extent round outward independently so fractional bounds stay
    // covered (ceil of the difference can end short of x_high).
    let w = (r.x_high.ceil() - x).max(1.0);
    let h = (r.y_high.ceil() - y).max(1.0);
    Rectangle::new((x, y).into(), (w, h).into())
}

fn union_rect(a: Rectangle<f64, Logical>, b: Rectangle<f64, Logical>) -> Rectangle<f64, Logical> {
    let x0 = a.loc.x.min(b.loc.x);
    let y0 = a.loc.y.min(b.loc.y);
    let x1 = (a.loc.x + a.size.w).max(b.loc.x + b.size.w);
    let y1 = (a.loc.y + a.size.h).max(b.loc.y + b.size.h);
    Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into())
}

fn json_line(value: &impl Serialize) -> serde_json::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    Ok(line)
}

/// What a connection has still to be sent. Nothing here blocks: what the socket
/// doesn't take stays for later.
pub struct Outbox {
    stream: Rc<UnixStream>,
    source: Option<RegistrationToken>,
    /// On its way out: events, then at most one reply.
    writing: Vec<u8>,
    /// The newest event behind `writing`. It supersedes an older one, since each
    /// is a full snapshot.
    event: Option<Vec<u8>>,
    /// `writing` ends with a reply, or did until the timer sent the rest. Only
    /// the connection's source clears it, since it has to answer the commands
    /// held back behind the reply. Until then events only queue.
    reply_pending: bool,
    /// When the reply was ready, or when the socket last took anything since.
    last_progress: Instant,
    /// A timer watches `last_progress`.
    watched: bool,
}

impl Outbox {
    fn new(stream: Rc<UnixStream>) -> Self {
        Self {
            stream,
            source: None,
            writing: Vec::new(),
            event: None,
            reply_pending: false,
            last_progress: Instant::now(),
            watched: false,
        }
    }

    /// Send `reply` behind the events that came before it.
    fn send_reply(&mut self, reply: &[u8]) -> std::io::Result<()> {
        debug_assert!(!self.reply_pending, "a reply already waits");
        if let Some(event) = self.event.take() {
            self.writing.extend_from_slice(&event);
        }
        self.writing.extend_from_slice(reply);
        self.reply_pending = true;
        self.last_progress = Instant::now();
        self.flush()
    }

    /// Queue `event` and send what waits unless a reply is among it. `false`
    /// means the connection is gone.
    fn send_event(&mut self, event: Vec<u8>) -> bool {
        self.event = Some(event);
        self.reply_pending || self.flush().is_ok()
    }

    fn flush(&mut self) -> std::io::Result<()> {
        loop {
            self.write_out()?;
            if !self.writing.is_empty() {
                return Ok(());
            }
            self.reply_pending = false;
            let Some(event) = self.event.take() else {
                return Ok(());
            };
            self.writing = event;
        }
    }

    fn write_out(&mut self) -> std::io::Result<()> {
        while !self.writing.is_empty() {
            match (&*self.stream).write(&self.writing) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => {
                    self.writing.drain(..n);
                    self.last_progress = Instant::now();
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        // As with a long command in `serve_connection`: a long reply leaves its
        // capacity behind.
        self.writing.shrink_to(4096);
        Ok(())
    }

    fn interest(&self) -> Interest {
        if self.reply_pending {
            Interest::WRITE
        } else if self.writing.is_empty() {
            Interest::READ
        } else {
            Interest::BOTH
        }
    }
}

/// Register the connection for the state events. Returns the reply: the
/// acknowledgement, then the last event as the snapshot. A repeat on an
/// already-subscribed connection gets the same.
fn subscribe(outbox: &Rc<RefCell<Outbox>>, state: &mut DriftWm) -> serde_json::Result<Vec<u8>> {
    // Off the list while the others get the state brought up to date, or this
    // one would get an event ahead of the acknowledgement.
    unsubscribe(outbox, state);
    broadcast_state_event(state);
    // The snapshot is the last event, so every subscriber holds that event or
    // has it queued, and the next change reaches this one too.
    let event = state
        .ipc_last_event
        .as_ref()
        .expect("broadcast_state_event records the event");
    let mut reply = json_line(&Reply::Ok(Response::Ok))?;
    reply.extend(json_line(event)?);
    state.ipc_subscribers.push(outbox.clone());
    Ok(reply)
}

fn unsubscribe(outbox: &Rc<RefCell<Outbox>>, state: &mut DriftWm) {
    state.ipc_subscribers.retain(|s| !Rc::ptr_eq(s, outbox));
}

/// Send every subscriber the state if it differs from the last event, and
/// record it as that, subscribers or not: the state file is written from it.
/// Writes never block: a subscriber still draining a previous event gets this
/// one queued (superseding any older queued event) and converges once its
/// socket drains; one whose connection is gone is dropped.
pub(crate) fn broadcast_state_event(state: &mut DriftWm) {
    let event = Event::State(state_info(state));
    if state.ipc_last_event.as_ref() == Some(&event) {
        return;
    }
    if !state.ipc_subscribers.is_empty()
        && let Ok(line) = json_line(&event)
    {
        let loop_handle = &state.loop_handle;
        state.ipc_subscribers.retain(|outbox| {
            let connected = outbox.borrow_mut().send_event(line.clone());
            // The source's interest is from its last callback, before this event.
            let waiting = outbox.borrow();
            if waiting.interest().writable
                && let Some(source) = waiting.source
            {
                let _ = loop_handle.update(&source);
            }
            connected
        });
    }
    state.ipc_last_event = Some(event);
    state.state_file.stale = true;
}

/// The viewport center, Y-up — same representation as the state file, so `camera`,
/// `state`, and the state file all agree.
fn camera_center(state: &DriftWm) -> (f64, f64) {
    driftwm::canvas::viewport_center(state.camera(), state.zoom(), state.get_viewport_size())
}

#[cfg(test)]
mod tests {
    use super::{Outbox, layout_code};
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::rc::Rc;

    #[test]
    fn an_outbox_gives_back_the_memory_of_a_long_reply_once_it_is_sent() {
        let (server, mut client) = UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        let mut outbox = Outbox::new(Rc::new(server));
        let mut buf = vec![0u8; 1_000_000];
        outbox.send_reply(&buf).unwrap();
        assert!(!outbox.writing.is_empty(), "precondition: it waits");

        while !outbox.writing.is_empty() {
            assert!(client.read(&mut buf).unwrap() > 0);
            outbox.write_out().unwrap();
        }

        let kept = outbox.writing.capacity();
        assert!(kept <= 4096, "{kept} bytes kept");
    }

    #[test]
    fn layout_code_indexes_the_list() {
        assert_eq!(layout_code("us,ru", 0).as_deref(), Some("us"));
        assert_eq!(layout_code("us,ru", 1).as_deref(), Some("ru"));
    }

    #[test]
    fn layout_code_trims_whitespace() {
        assert_eq!(layout_code("us, ru", 1).as_deref(), Some("ru"));
    }

    #[test]
    fn layout_code_rejects_out_of_range_and_empty() {
        assert_eq!(layout_code("us,ru", 2), None);
        assert_eq!(layout_code("us,", 1), None);
    }
}
