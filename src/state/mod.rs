//! The [`DriftWm`] struct — every field of compositor state — together with the
//! ancillary types those fields are built from and the whole-state routines
//! that have to enumerate them ([`DriftWm::debug_counters`],
//! [`DriftWm::verify_stage_invariants`]).
//!
//! Behaviour does not belong here. An `impl DriftWm` method goes beside the
//! subsystem it serves — `output.rs`, `keyboard_focus.rs`, `redraw.rs`,
//! `window_lifecycle.rs`, … — leaving this file the state declarations and the
//! routines that must name every field. Nothing said so before, and the file
//! grew past 3,000 lines of methods that each had a better home.

mod activation;
mod adoption;
mod canvas_box;
mod capture_rule;
mod click_through;
mod cluster_snapshot;
mod cursor;
mod edge_pan;
mod errors;
mod fence;
pub mod fill;
pub mod fit;
mod focus;
mod front_windows;
mod fullscreen;
mod held_buffers;
mod init;
mod interactive_move;
mod keyboard_focus;
mod keyboard_snap;
mod layers;
mod map_pending;
mod membership;
mod navigation;
mod output;
pub mod persistence;
mod pinned;
pub(crate) use pinned::clamp_pin_frame;
mod placement;
mod recenter;
pub(crate) use recenter::Settle;
mod redraw;
mod relaunch;
mod reload;
mod render_cache;
mod resize;
pub(crate) mod session_lock;
mod session_store;
mod sharp_zoom;
mod stage_window;
mod suspend_conversion;
mod suspended;
mod viewport;
pub(crate) mod viewport_animation;
pub(crate) mod window_animation;
mod window_animation_driver;
mod window_frame;
mod window_lifecycle;
mod young_windows;
pub use adoption::{AdoptOrigin, DeferredAdopt, RevealCause};
pub(crate) use capture_rule::{Hidden, HiddenWindow};
pub(crate) use click_through::is_click_through;
pub use cluster_snapshot::{ClusterMember, ClusterResizeSnapshot};
pub use cursor::CursorState;
use edge_pan::EdgePanDelay;
pub(crate) use edge_pan::{cursor_edge_pan_velocity, edge_pan_velocity, layer_map_output_size};
pub use errors::ErrorSource;
pub use focus::{FocusIntent, FocusTarget, PointerMute};
pub(crate) use held_buffers::HeldBuffers;
pub use layers::CanvasLayer;
pub(crate) use layers::{
    layer_awaits_initial_commit, layer_counts_for_exclusive_focus, layer_is_mapped,
    layer_just_mapped, layer_owes_initial_configure, reset_layer_map_record,
};
pub use map_pending::MapPending;
pub(crate) use membership::{
    end_popup_membership, enter_canvas_layer, from_x_bridge, popup_rect, send_layer_output_leaves,
};
pub(crate) use navigation::{CLICK_NAVIGATE_SLOP, MinimalPan};
pub use navigation::{NavZoom, RevealPan};
pub use persistence::{StateFile, read_all_per_output_state, state_file_dir_for};
pub use relaunch::{PendingRelaunch, RelaunchMarker};
pub use render_cache::{BorderCacheEntry, RenderCache, ShadowCacheEntry};
pub(crate) use resize::{owes_a_configured_size, resize_constraints};
pub(crate) use session_store::{
    CAMERA_LIMIT, POSITION_LIMIT, valid_canvas_point, within_window_range,
};
pub use session_store::{CameraSeed, SessionStore};
pub use stage_window::{RelaunchCommand, StageWindow, SuspendedId, SuspendedWindow};
pub use suspend_conversion::{SuspendMark, UnmapSnapshot};
pub(crate) use window_frame::{
    answered_configured_size, configured_window_size, frame_loc_for_center, owes_last_size,
    visual_frame_center,
};
pub(crate) use young_windows::just_arrived;

// Kept out of the group above so tests can name these limits without widening
// them for production.
#[cfg(test)]
pub(crate) use relaunch::{FALLBACK_WINDOW, RELAUNCH_TTL};
#[cfg(test)]
pub(crate) use session_store::{
    CAMERA_WRITE_DEBOUNCE, MAX_BOOKMARK_NAME, MAX_BOOKMARKS, WRITE_DEBOUNCE,
};
#[cfg(test)]
pub(crate) use suspend_conversion::MARK_TTL;
#[cfg(test)]
pub(crate) use young_windows::{ARRIVAL_GRACE, YOUNG_GRACE, age_arrival_for_test};

use smithay::{
    desktop::{PopupGrab, PopupManager, Space, Window},
    input::{Seat, SeatState},
    output::Output,
    reexports::{
        calloop::{LoopHandle, LoopSignal},
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            DisplayHandle,
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::{Logical, Point, Serial, Size},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        cursor_shape::CursorShapeManagerState,
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        shell::xdg::XdgShellState,
        shm::ShmState,
    },
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use driftwm::protocols::virtual_keyboard::VirtualKeyboardManagerState;
use smithay::backend::input::InputTime;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesTexture;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1;
use smithay::utils::Physical;
use smithay::wayland::background_effect::BackgroundEffectState;
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufState};
use smithay::wayland::drm_syncobj::DrmSyncobjState;
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::idle_inhibit::IdleInhibitManagerState;
use smithay::wayland::idle_notify::IdleNotifierState;
use smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState;
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::presentation::PresentationState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::security_context::SecurityContextState;
use smithay::wayland::selection::ext_data_control::DataControlState as ExtDataControlState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::selection::wlr_data_control::DataControlState;
use smithay::wayland::session_lock::{LockSurface, SessionLockManagerState, SessionLocker};
use smithay::wayland::shell::kde::decoration::KdeDecorationState;
use smithay::wayland::shell::wlr_layer::WlrLayerShellState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::xdg_activation::XdgActivationState;
use smithay::wayland::xdg_foreign::XdgForeignState;

use smithay::backend::session::libseat::LibSeatSession;

use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::drm::control::crtc;

/// A CRTC on one DRM device. CRTC handles are only unique within a device, so
/// per-CRTC frame bookkeeping is keyed by the device's KMS node as well —
/// otherwise two GPUs whose CRTCs share a handle value would clear each other's
/// in-flight state on every VBlank.
pub type CrtcKey = (smithay::backend::drm::DrmNode, crtc::Handle);

use crate::backend::Backend;
use crate::input::gestures::GestureState;
use crate::input::keyboard::TapTracker;
use crate::input::{PointerDevices, PointerMotionKind, RelativeMotionCarry};
use driftwm::canvas::{CanvasLoc, CanvasRect, MomentumState, ViewVelocity, ZoomDetent};
use driftwm::config::{Action, BindingContext, Config, Direction, HotCorner, MouseAction};
use driftwm::sharp_zoom::ZoomRest;

/// Min visible fraction an element needs before auto-placement will anchor a
/// new window to its cluster — of the focused window, and of every candidate
/// the fallback picker considers. Lower than the navigation/activation thresholds:
/// even a small sliver of the cluster on-screen is a stronger signal than the
/// alternative (dropping the new window in the middle of an unrelated region).
pub(crate) const AUTO_PLACE_CLUSTER_THRESHOLD: f64 = 0.33;

/// Capture state per output and protocol, or per captured toplevel. The damage
/// tracker and texture back the SHM path's persistent texture; a wlr dmabuf
/// capture only stamps the rate cap and the idle clock here.
pub struct CaptureOutputState {
    pub damage_tracker: OutputDamageTracker,
    pub offscreen_texture: Option<(GlesTexture, Size<i32, Physical>)>,
    pub age: usize,
    /// Reset age when cursor inclusion changes between frames.
    pub last_paint_cursors: bool,
    /// [`monotonic_now`] when a capture last used this state; idle
    /// entries are evicted so a finished capture's texture doesn't linger
    /// until output disconnect.
    pub last_used: std::time::Duration,
    /// Last frame time submitted to a continuous capture client, for
    /// `max_capture_fps` rate-limiting.
    pub last_submit: Option<std::time::Duration>,
}

/// Buffered middle-click from a 3-finger tap. Held for DOUBLE_TAP_WINDOW_MS
/// to see if a 3-finger swipe follows (→ move window); on timeout a tap on a
/// pick target closes it, and any other click is forwarded to the client
/// (paste).
pub struct PendingMiddleClick {
    pub press_time: InputTime,
    pub release_time: Option<InputTime>,
    /// The pick target the tap landed on in pick mode, the only thing its
    /// flush may close; `None` makes it a paste whatever the zoom is by then.
    pub pick: Option<PickTarget>,
    pub timer_token: RegistrationToken,
}

/// A click armed for auto-navigate: a normal window was pressed with
/// `auto_navigate_on_click` enabled. On release — if the pointer barely moved
/// and the window is still clipped — the camera scrolls it just into view, as a
/// focus-nearest walk does.
pub struct PendingClickNavigate {
    pub window: Window,
    /// Press position in screen space, so the click/drag slop is measured in
    /// physical pixels regardless of zoom.
    pub press_screen_pos: Point<f64, Logical>,
    pub button: u32,
    /// Active output at press time. `canvas_to_screen` and the pan both follow
    /// the active output, so a release on a different output would compare
    /// incompatible screen coords — resolve drops the pending instead.
    pub output: Output,
    /// Wait out the double-click window before panning. Only the SSD title bar
    /// hosts the compositor's own double-click (fit), so its pan must defer —
    /// otherwise release #1 slides the window out from under click #2. Content
    /// clicks pan immediately: protecting a *client's* double-click isn't the
    /// compositor's job, and a deferral there would put a dead beat on every
    /// click.
    pub defer: bool,
}

/// What a pick-mode press landed on: a canvas client window or a suspended
/// stand-in. Below `zoom_interact_min` both are one uniform click/drag target.
#[derive(Clone, PartialEq)]
pub enum PickTarget {
    Client(Window),
    Suspended(SuspendedId),
}

/// A left or middle click armed in pick mode (below `zoom_interact_min`). On
/// release within the slop a left click centers the target and a middle click
/// closes it; a drag past the slop cancels this, and a left one promotes to a
/// move, or from the band to a resize of `edge`. Mirrors
/// `PendingClickNavigate` — press screen coords and output make the slop
/// comparison zoom- and output-safe.
pub struct PendingPick {
    pub target: PickTarget,
    pub press_screen_pos: Point<f64, Logical>,
    pub button: u32,
    pub output: Output,
    pub edge: Option<xdg_toplevel::ResizeEdge>,
}

/// What a bare drag binding starts, resolved at its press unless it is
/// `Unresolved`.
pub enum BindingDrag {
    Move {
        window: Window,
        cluster: bool,
    },
    /// `edge: None` infers it from where the grab starts.
    Resize {
        window: Window,
        cluster: bool,
        edge: Option<xdg_toplevel::ResizeEdge>,
    },
    PinnedMove(Window),
    Pan {
        from_empty_canvas: bool,
    },
    Navigate(fn(Direction) -> Action),
    AdaptivePan {
        from_empty_canvas: bool,
        action: driftwm::config::AdaptivePanAction,
    },
    /// A drag pressed over the fullscreen `window`: its target is found at the
    /// press point once the output has left fullscreen. `window` is not that
    /// target, only what the press was on: closed or suspended during the
    /// hold, it takes the press with it.
    Unresolved {
        action: MouseAction,
        window: Window,
    },
}

impl BindingDrag {
    pub fn window(&self) -> Option<&Window> {
        match self {
            Self::Move { window, .. }
            | Self::Resize { window, .. }
            | Self::PinnedMove(window)
            | Self::Unresolved { window, .. } => Some(window),
            Self::Pan { .. } | Self::Navigate(_) | Self::AdaptivePan { .. } => None,
        }
    }

    /// A pan pressed on empty canvas, whose click clears window focus.
    pub fn pans_from_empty_canvas(&self) -> bool {
        matches!(
            self,
            Self::Pan {
                from_empty_canvas: true
            } | Self::AdaptivePan {
                from_empty_canvas: true,
                ..
            }
        )
    }
}

/// What a press carries from its backend event besides the button, kept with
/// a held-back press so its replay is the press it was.
#[derive(Clone, Copy)]
pub struct PressOrigin {
    /// The device emits touchpad gestures, so a middle press may be the start
    /// of a three-finger tap.
    pub gesture_device: bool,
    /// The serial another stream already announced the press with.
    pub forward_serial: Option<Serial>,
}

/// A bare drag binding's press over a window, chrome or layer surface,
/// neither acted on nor forwarded yet: a drag past the slop starts `drag`, a
/// click replays the press as though nothing were bound.
pub struct HeldBackPress {
    pub button: u32,
    /// Screen position of the press. The grab's canvas start is derived from
    /// it through the camera at promotion, so a camera that moved during the
    /// hold does not make the first drag motion jump.
    pub screen_pos: Point<f64, Logical>,
    pub output: Output,
    /// The root surface under the pointer at the press, `None` over no
    /// surface: the click goes only to it.
    pub root: Option<WlSurface>,
    pub drag: BindingDrag,
    pub origin: PressOrigin,
}

/// Session lock state machine: Unlocked → Pending → Locked → Unlocked.
///
/// `Pending` waits for all lock surfaces to commit their first buffer, with a
/// 1-second deadline after which we force-enter `Locked` regardless. Locking an
/// unlocked session leaves the desktop up for that wait so there is no blank
/// flash; `keep_lock_frames` covers the cases where that would leak unlocked
/// content instead (see its own doc).
/// `Locked` renders lock frames and defers the `locked` protocol event until
/// every output has presented one.
pub enum SessionLock {
    Unlocked,
    /// Lock granted; the lock surfaces have yet to commit.
    Pending {
        locker: SessionLocker,
        /// Outputs whose lock surface has committed its first buffer.
        ready_outputs: HashSet<Output>,
        /// Keep painting lock frames for the wait instead of the desktop.
        /// Set wherever letting the desktop through would put unlocked content
        /// on a screen that must not show it: a takeover of a lock already in
        /// place, a `Pending` no deadline bounds, and a lock whose wait a
        /// DPMS-off panel overlaps.
        keep_lock_frames: bool,
        /// Deadline after which `Locked` is forced even if not all surfaces
        /// mapped; see `PENDING_LOCK_DEADLINE`.
        deadline_token: Option<RegistrationToken>,
    },
    /// Rendering only the lock surface. Carries the client's lock object partly
    /// so a later lock request can tell a live locker (which it must not
    /// displace) from one whose client died (which it may).
    ///
    /// Entering this state is *not* the same as telling the client the session
    /// is locked: the protocol forbids the `locked` event until a lock frame has
    /// been presented on every output, so the locker is held here until the
    /// outputs report in.
    Locked {
        lock: ExtSessionLockV1,
        /// Held until every output owing a lock frame has presented one;
        /// consuming it sends `locked`. `None` once sent.
        pending_confirmation: Option<SessionLocker>,
        /// Outputs that still owe a presented lock frame.
        awaiting_present: HashSet<Output>,
    },
}

impl SessionLock {
    /// Whether the session is locked at all — pending and confirmed alike. Both
    /// blank the screen, so every input/navigation gate wants this, not a
    /// specific variant.
    pub fn is_locked(&self) -> bool {
        !matches!(self, SessionLock::Unlocked)
    }

    /// Whether the compositor is currently painting a lock frame rather than the
    /// desktop. Deliberately distinct from [`Self::is_locked`], which gates
    /// input: the two answer different questions.
    ///
    /// The renderer and the lock-frame bookkeeping must both read *this* — a
    /// disagreement about whether a given frame was a lock frame would make the
    /// confirmation meaningless. The two remaining render-path readers of
    /// `is_locked` (`src/render/cursor.rs` and the ghost-cursor alpha in
    /// `src/backend/udev/frame.rs`) deliberately stay on it: they ask which coordinate
    /// space the pointer is in, which is settled when `Pending` is entered, not
    /// what the frame paints.
    pub fn renders_lock_frame(&self) -> bool {
        matches!(
            self,
            SessionLock::Locked { .. }
                | SessionLock::Pending {
                    keep_lock_frames: true,
                    ..
                }
        )
    }

    /// Whether `locked` is still being withheld for outputs that owe a lock
    /// frame. Input must not re-light a panel meanwhile: the backstop blanks
    /// an output that never presents, and a wake would undo that blank before
    /// it lands, re-arming the backstop with every keystroke.
    pub fn confirmation_pending(&self) -> bool {
        matches!(
            self,
            SessionLock::Locked {
                pending_confirmation: Some(_),
                ..
            }
        )
    }

    /// The lock object of the client that owns the session, pending or
    /// confirmed. Identifies the incumbent: whether it is still alive, and which
    /// client may put surfaces on the lock.
    pub fn incumbent(&self) -> Option<&ExtSessionLockV1> {
        match self {
            SessionLock::Unlocked => None,
            SessionLock::Pending { locker, .. } => Some(locker.ext_session_lock()),
            SessionLock::Locked { lock, .. } => Some(lock),
        }
    }
}

#[inline]
pub(crate) fn log_err(context: &str, result: Result<impl Sized, impl std::fmt::Display>) {
    if let Err(e) = result {
        tracing::error!("{context}: {e}");
    }
}

/// The open-file limit driftwm started with, kept by [`raise_nofile_limit`]
/// for children to get back; zero until then.
static ORIGINAL_NOFILE_CUR: AtomicU64 = AtomicU64::new(0);
static ORIGINAL_NOFILE_MAX: AtomicU64 = AtomicU64::new(0);

/// Raise the soft open-file limit to the hard one. Every client, IPC
/// connection and dmabuf holds fds, and the common soft default of 1024 runs
/// out long before the hard limit does. Children get the original back in
/// [`prepare_child`], since some still `select()` on fds below 1024.
pub fn raise_nofile_limit() {
    let mut rlim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit only writes the struct it is handed.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) } != 0 {
        tracing::warn!("getrlimit(NOFILE): {}", std::io::Error::last_os_error());
        return;
    }
    ORIGINAL_NOFILE_CUR.store(rlim.rlim_cur, Ordering::Relaxed);
    ORIGINAL_NOFILE_MAX.store(rlim.rlim_max, Ordering::Relaxed);
    rlim.rlim_cur = rlim.rlim_max;
    // SAFETY: setrlimit only reads the struct it is handed.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &rlim) } != 0 {
        tracing::warn!("setrlimit(NOFILE): {}", std::io::Error::last_os_error());
    }
}

/// Reset what a child must not inherit from the compositor. Runs in `pre_exec`,
/// between fork and exec, so it sticks to plain syscalls.
///
/// The compositor sets SIG_IGN on SIGCHLD for zombie reaping, but children
/// inherit this — breaking GLib's waitpid()-based subprocess management
/// (swaync-client hangs because GSpawnSync gets ECHILD).
/// We also block SIGINT/SIGTERM/SIGHUP via pthread_sigmask for our own
/// shutdown handling, and that mask is inherited too — clear it so apps
/// with their own signal handlers still see those signals normally.
///
/// Every fd past stdio goes close-on-exec: libraries open some without it (the
/// GPU render node among them), and a child has no use for any.
pub(crate) fn prepare_child() -> std::io::Result<()> {
    // SAFETY: async-signal-safe, and SIG_DFL is always a valid disposition.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
    crate::signals::unblock_all()?;
    let cur = ORIGINAL_NOFILE_CUR.load(Ordering::Relaxed);
    if cur != 0 {
        let rlim = libc::rlimit {
            rlim_cur: cur,
            rlim_max: ORIGINAL_NOFILE_MAX.load(Ordering::Relaxed),
        };
        // SAFETY: setrlimit only reads the struct it is handed.
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &rlim) };
    }
    // Raw syscall: libc's wrapper needs glibc 2.34. A kernel before 5.11
    // refuses the call, leaving those fds as they were rather than failing the
    // spawn. SAFETY: only changes fd flags.
    unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3 as libc::c_uint,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    Ok(())
}

/// The current time on `CLOCK_MONOTONIC`, the clock driftwm advertises for
/// presentation times. A capture client lines its audio up against these stamps.
pub fn monotonic_now() -> std::time::Duration {
    smithay::utils::Clock::<smithay::utils::Monotonic>::new()
        .now()
        .into()
}

/// The variables that mark a child as running inside this session.
pub fn session_env_for(socket_name: &str) -> HashMap<String, String> {
    [
        ("WAYLAND_DISPLAY", socket_name),
        ("XDG_SESSION_TYPE", "wayland"),
        ("XDG_CURRENT_DESKTOP", "driftwm"),
        ("XDG_SESSION_CLASS", "user"),
        ("XDG_SESSION_DESKTOP", "driftwm"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

/// Put the session variables into a freshly built `child_env`. The socket is
/// this compositor's own, so it replaces any `[env]` entry; the `XDG_*` markers
/// only fill what the user left unset.
pub fn layer_session_env(
    child_env: &mut HashMap<String, String>,
    session: &HashMap<String, String>,
) {
    for (k, v) in session {
        if k == "WAYLAND_DISPLAY" {
            child_env.insert(k.clone(), v.clone());
        } else {
            child_env.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
}

/// Spawn a shell command, reset by [`prepare_child`].
///
/// `env` is layered on top of inherited env (toolkit defaults + user `[env]` +
/// XCURSOR_*); driftwm never mutates its own process env at runtime, so this
/// is the only way config-defined env vars reach children.
pub fn spawn_command(cmd: &str, env: &HashMap<String, String>) {
    use std::os::unix::process::CommandExt;
    #[cfg(test)]
    if capture_spawn(cmd) {
        return;
    }
    let mut child = std::process::Command::new("sh");
    child.args(["-c", cmd]).envs(env);
    // SAFETY: `prepare_child` makes only async-signal-safe calls.
    unsafe {
        child.pre_exec(prepare_child);
    }
    log_err("spawn command", child.spawn());
}

#[cfg(test)]
thread_local! {
    /// Commands `spawn_command` recorded instead of forking, on a thread
    /// holding a [`SpawnCapture`]. Per-thread, so each test sees its own.
    static CAPTURED_SPAWNS: std::cell::RefCell<Option<Vec<String>>> =
        const { std::cell::RefCell::new(None) };
}

/// Records the commands this thread spawns instead of running them, until the
/// guard drops, so a later test on a reused thread still forks. Tests that need
/// the real fork do not take one.
#[cfg(test)]
#[must_use]
pub struct SpawnCapture;

#[cfg(test)]
impl Drop for SpawnCapture {
    fn drop(&mut self) {
        CAPTURED_SPAWNS.with(|c| *c.borrow_mut() = None);
    }
}

#[cfg(test)]
pub fn capture_spawns() -> SpawnCapture {
    CAPTURED_SPAWNS.with(|c| *c.borrow_mut() = Some(Vec::new()));
    SpawnCapture
}

#[cfg(test)]
fn capture_spawn(cmd: &str) -> bool {
    CAPTURED_SPAWNS.with(|c| {
        c.borrow_mut()
            .as_mut()
            .map(|v| v.push(cmd.to_string()))
            .is_some()
    })
}

/// Drain the commands captured since the capture began or the last drain.
#[cfg(test)]
pub fn take_captured_spawns() -> Vec<String> {
    CAPTURED_SPAWNS.with(|c| {
        c.borrow_mut()
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    })
}

/// Saved viewport state for HomeToggle return, plus the optional fullscreen window to restore.
#[derive(Clone)]
pub struct HomeReturn {
    pub camera: Point<f64, Logical>,
    pub zoom: f64,
    pub fullscreen_window: Option<Window>,
}

/// Pre-fullscreen viewport, restored on exit — the third saved-viewport slot
/// on [`OutputState`] alongside `home_return` and `overview_return`. The
/// membership and geometry half (window, saved location/size) lives on the
/// stage, which is the sole authority for "what is fullscreen where"; this is
/// only the restore payload.
#[derive(Clone)]
pub struct FullscreenReturn {
    /// The view at the entry, or where a flight that the entry stopped was to
    /// land.
    pub camera: Point<f64, Logical>,
    pub zoom: f64,
    /// What the screen showed at the entry, and shows behind the window until
    /// that covers it.
    pub entry_view: (Point<f64, Logical>, f64),
    /// If the window was screen-pinned when it entered fullscreen, its pin
    /// site, re-inserted on exit so fullscreen is a transparent round-trip
    /// (pinned → fullscreen → pinned) rather than a permanent unpin.
    pub pinned: Option<driftwm::stage::PinnedSite>,
}

pub struct PendingRecenter {
    /// `None` after an unfill or a fit or filled window's fullscreen exit: the
    /// window keeps its corner at whatever size the client commits.
    pub target_center: Option<Point<f64, Logical>>,
    pub pre_exit_size: Size<i32, Logical>,
}

/// Active drag-and-drop icon. `offset` accumulates `wl_surface.attach` deltas
/// so the icon stays anchored to the client's grab point (e.g. a Firefox tab
/// dragged from its mid-point doesn't snap to top-left of the cursor).
pub struct DndIcon {
    pub surface: WlSurface,
    pub offset: Point<i32, Logical>,
    pub hidden: Hidden,
    /// Seat slot of the finger a touch drag's icon follows; `None` for a
    /// pointer drag, whose icon follows the pointer.
    pub touch_slot: Option<smithay::backend::input::TouchSlot>,
}

/// What mode the user (config or wlr-output-management client) asked for.
/// Resolved to a concrete `drm::control::Mode` in the udev backend.
#[derive(Clone, Debug, PartialEq)]
pub enum ModeIntent {
    /// Index into the connector's EDID-advertised modes list. Sent by
    /// wlr-output-management `SetMode` after the protocol layer chose a
    /// specific `ZwlrOutputModeV1`.
    EdidIndex(usize),
    /// Custom WxH@refresh_mHz. Tried as an exact EDID match first; if not
    /// found, a CVT modeline is synthesized.
    Custom { w: i32, h: i32, refresh_mhz: i32 },
    /// The connector's preferred mode. Queued by config reload when an
    /// output's rule is (or reverts to) "preferred"; the backend resolves it
    /// against the connector and skips the modeset when it's already active.
    Preferred,
    /// The highest-resolution mode (then highest refresh). Queued by config
    /// reload for a "max" rule; resolved against the connector, and the
    /// modeset is skipped when it's already active.
    Max,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoomAnimationAnchor {
    pub canvas: Point<f64, Logical>,
    pub screen: Point<f64, Logical>,
}

/// A view move that belongs to a window transition and must not start before the
/// window does. Fit pans the camera to centre the window it is resizing; starting
/// that while the window is still frozen on its pre-fit picture reads as two
/// motions instead of one.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingView {
    /// The output whose viewport this moves — resolved when the move was staged,
    /// not when it lands, since the pointer (and so the active output) can move
    /// while the window is frozen.
    pub output: String,
    pub camera: Point<f64, Logical>,
    pub zoom: f64,
    pub anchor: ZoomAnimationAnchor,
    /// The viewport as the staging action left it. Anything that moves the camera
    /// in the meantime — a pan gesture, momentum, a navigation action — takes
    /// ownership of the view, and this move is dropped rather than yanking the
    /// canvas back a third of a second later.
    pub staged_camera: Point<f64, Logical>,
    pub staged_zoom: f64,
}

impl PendingView {
    /// Whether landing this view on `os` would still go ahead: nothing has
    /// taken the view since it was staged.
    pub fn would_land(&self, os: &OutputState) -> bool {
        // Compared exactly, like the fullscreen cover's stamp — a camera that
        // drifted from `staged_camera` by even a hair took ownership of the view.
        // Staging cleared both targets, so a target that exists now was armed by
        // a later action — one whose own move has not started travelling yet, and
        // so leaves no trace in the camera itself.
        os.camera == self.staged_camera
            && os.zoom == self.staged_zoom
            && os.camera_target.is_none()
            && os.zoom_target.is_none()
    }
}

/// Per-output viewport state, stored on each `Output` via `UserDataMap`
/// (wrapped in `Mutex` since `UserDataMap` requires `Sync`). !Send fields
/// and non-Copy ownership types (fullscreen, lock_surface) stay on DriftWm.
#[derive(Clone)]
pub struct OutputState {
    pub camera: Point<f64, Logical>,
    pub zoom: f64,
    pub zoom_target: Option<f64>,
    pub zoom_animation_anchor: Option<ZoomAnimationAnchor>,
    pub last_rendered_zoom: f64,
    pub overview_return: Option<(Point<f64, Logical>, f64)>,
    pub camera_target: Option<Point<f64, Logical>>,
    pub last_scroll_pan: Option<Instant>,
    /// The stepped zoom gesture in progress here (a wheel run, a held key),
    /// which stops at native zoom on its way through.
    pub zoom_step_detent: Option<ZoomDetent>,
    /// Event time of the last wheel zoom event here: a wheel run goes on while
    /// its events come without a pause.
    pub wheel_zoom_msec: Option<u32>,
    /// The anchor and zoom the last wheel notch here flew to: while the flight
    /// in the air still carries them, its landing is one the camera rule
    /// judged.
    pub wheel_zoom_flight: Option<(ZoomAnimationAnchor, f64)>,
    pub momentum: MomentumState,
    pub panning: bool,
    pub edge_pan_velocity: Option<Point<f64, Logical>>,
    /// Cursor/finger position in this output's screen-local coordinates for
    /// the current edge-pan request. Stored with the velocity so latency can
    /// be scoped to the exact shared segment of a partially adjacent output.
    pub edge_pan_screen_pos: Option<Point<f64, Logical>>,
    /// Monitor-facing velocity components currently waiting for the edge-pan
    /// latency. Kept per-output so the render tick can finish the wait even
    /// when no new pointer motion arrives.
    pub edge_pan_delay: Option<EdgePanDelay>,
    pub last_rendered_camera: Point<f64, Logical>,
    /// The whole-pixel camera this output was last synced at, which window
    /// membership places the output at. Written only by `output_connected`
    /// and `update_output_from_camera`.
    pub synced_camera: CanvasLoc,
    /// The zoom pinned windows' canvas positions were last synced at: their
    /// canvas position depends on it as much as on the camera. Window
    /// membership sizes the output's view by it.
    pub synced_zoom: f64,
    /// Physical arrangement in layout space: (0,0) for single output,
    /// from config for multi-monitor.
    pub layout_position: Point<i32, Logical>,
    pub home_return: Option<HomeReturn>,
    pub fullscreen_return: Option<FullscreenReturn>,
    /// This output's active bookmark: the visible bookmark nearest its usable
    /// center, with hysteresis. Recomputed per frame by the ext-workspace
    /// refresh; the focused output's value is what the protocol and IPC report.
    pub active_bookmark: Option<String>,
    /// The backend, not the config, owns this output's mode, scale and
    /// transform — set for the nested output, whose host window drives size
    /// and scale and whose transform is the renderer's Y-flip compensation.
    /// Config reload skips those three here and applies position only.
    pub backend_owned_mode: bool,
    /// The transform on this output is a render-space artifact — the nested
    /// backend's Y-flip compensation — not a rotation of the panel, so absolute
    /// input positions map as if it were `Normal`.
    pub render_only_transform: bool,
    /// How fast the view moves, measured from this output's composed frames — what
    /// background shaders read as `u_camera_velocity` / `u_zoom_velocity`.
    pub view_velocity: ViewVelocity,
    /// Whether the zoom is at rest, and the factor its last rest lends the
    /// scale of the windows this output shows most of.
    pub sharp_rest: ZoomRest,
    /// Two or more fingers of a touchscreen gesture are down on this output.
    /// Set and cleared by the gesture grab, so the settle never locks the
    /// touch handle to ask.
    pub touch_hand_on: bool,
}

pub fn init_output_state(
    output: &Output,
    camera: Point<f64, Logical>,
    drift: f64,
    layout_position: Point<i32, Logical>,
) {
    if output.user_data().get::<Mutex<OutputState>>().is_some() {
        tracing::debug!("OutputState already initialized for output, skipping");
        return;
    }
    output.user_data().insert_if_missing_threadsafe(|| {
        Mutex::new(OutputState {
            camera,
            zoom: 1.0,
            zoom_target: None,
            zoom_animation_anchor: None,
            last_rendered_zoom: f64::NAN,
            overview_return: None,
            camera_target: None,
            last_scroll_pan: None,
            zoom_step_detent: None,
            wheel_zoom_msec: None,
            wheel_zoom_flight: None,
            momentum: MomentumState::new(drift),
            panning: false,
            edge_pan_velocity: None,
            edge_pan_screen_pos: None,
            edge_pan_delay: None,
            last_rendered_camera: Point::from((f64::NAN, f64::NAN)),
            synced_camera: CanvasLoc::default(),
            synced_zoom: 1.0,
            layout_position,
            home_return: None,
            fullscreen_return: None,
            active_bookmark: None,
            backend_owned_mode: false,
            render_only_transform: false,
            view_velocity: ViewVelocity::default(),
            sharp_rest: ZoomRest::seeded(1.0),
            touch_hand_on: false,
        })
    });
}

pub fn usable_center_for_output(output: &Output) -> Point<f64, Logical> {
    let map = smithay::desktop::layer_map_for_output(output);
    let zone = map.non_exclusive_zone();
    Point::from((
        zone.loc.x as f64 + zone.size.w as f64 / 2.0,
        zone.loc.y as f64 + zone.size.h as f64 / 2.0,
    ))
}

/// One refresh period of `output`'s current mode, 60 Hz when it has none.
pub fn output_refresh_interval(output: &Output) -> Duration {
    // Clamp refresh mHz before the cast: a negative i32 would wrap to a huge
    // u64 and produce a near-zero duration.
    output
        .current_mode()
        .map(|m| m.refresh.max(1_000) as u64)
        .map(|mhz| Duration::from_nanos(1_000_000_000_000 / mhz))
        .unwrap_or_else(|| Duration::from_micros(16_667))
}

/// Logical output size accounting for scale and transform (90°/270° swap width/height).
pub fn output_logical_size(output: &Output) -> Size<i32, Logical> {
    let scale = output.current_scale().fractional_scale();
    output
        .current_mode()
        .map(|m| {
            output
                .current_transform()
                .transform_size(m.size)
                .to_f64()
                .to_logical(scale)
                .to_i32_ceil()
        })
        .unwrap_or((1, 1).into())
}

/// Render-space position of a canvas window: stage position minus the client's
/// geometry offset, relative to the camera. Single home of this formula —
/// `window_render_transform`'s canvas branch and the isolated-capture bypass
/// both use it, so they can't diverge.
pub fn canvas_render_loc(
    loc: CanvasLoc,
    geom_loc: Point<i32, Logical>,
    camera: Point<f64, Logical>,
) -> Point<f64, Logical> {
    Point::from((
        loc.x() - geom_loc.x as f64 - camera.x,
        loc.y() - geom_loc.y as f64 - camera.y,
    ))
}

pub fn output_state(output: &Output) -> MutexGuard<'_, OutputState> {
    let mutex = output
        .user_data()
        .get::<Mutex<OutputState>>()
        .expect("OutputState not initialized on output");
    // Only the main thread locks this, so contention can only be a re-entrant
    // lock — fail loudly instead of freezing the session on a deadlock.
    match mutex.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::WouldBlock) => panic!("output_state locked re-entrantly"),
        Err(TryLockError::Poisoned(err)) => panic!("OutputState mutex poisoned: {err}"),
    }
}

/// An output's current viewport as a canvas rect: `screen = (canvas − camera) ·
/// zoom`, so it spans `size / zoom` canvas units from the camera. Single source
/// of truth for the bare-`screenshot` region and the capture wallpaper anchor,
/// which must agree or the wallpaper crop misaligns.
pub fn output_viewport_rect(output: &Output) -> CanvasRect {
    let (camera, zoom) = {
        let os = output_state(output);
        (os.camera, os.zoom)
    };
    let size = output_logical_size(output);
    CanvasRect::new(
        CanvasLoc::rounded(camera),
        Size::<i32, Logical>::from((
            (size.w as f64 / zoom).round() as i32,
            (size.h as f64 / zoom).round() as i32,
        )),
    )
}

/// An active xdg-popup grab and the toplevel/layer surface it is rooted on.
/// Kept so focus changes can tear the grab down explicitly: smithay leaves the
/// grab attached to the keyboard after the popup is gone, so without this the
/// keyboard would stay pinned to `root` while navigation moves the camera.
pub struct PopupGrabState {
    pub root: WlSurface,
    pub grab: PopupGrab<DriftWm>,
    /// False = pointer-only grab, for a root that takes no keyboard focus. Gates
    /// the focus-change teardown: focus can never reach such a root, so tearing
    /// down there would just dismiss the popup.
    pub has_keyboard_grab: bool,
}

/// One `wl_pointer.motion` as the client received it: the focus target, the
/// surface origin it was measured against, and the resulting surface-local
/// point. See [`DriftWm::last_pointer_delivery`].
pub type PointerDelivery = (FocusTarget, Point<f64, Logical>, Point<f64, Logical>);

/// What the last pointer hit test landed on, as far as routing cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerOver {
    /// A canvas window or its chrome, a suspended stand-in, a canvas-positioned
    /// layer, a widget, or bare canvas.
    Canvas,
    /// A screen-pinned window or its chrome.
    Pinned,
    /// A screen-anchored layer surface (one in the layer map), any of the four
    /// layers, where [`Self::Background`] does not apply.
    Layer,
    /// A surface on the `Background` layer, a wallpaper program's.
    Background,
}

impl PointerOver {
    /// Any screen-anchored layer surface.
    pub fn is_layer(self) -> bool {
        self.layer_context().is_some()
    }

    /// The bindings that apply over a layer surface; `None` over anything
    /// else. A wallpaper counts as empty canvas.
    pub fn layer_context(self) -> Option<BindingContext> {
        match self {
            Self::Layer => Some(BindingContext::Anywhere),
            Self::Background => Some(BindingContext::OnCanvas),
            Self::Canvas | Self::Pinned => None,
        }
    }

    /// A screen-anchored layer surface or a screen-pinned window: both are hit
    /// in screen coordinates, unlike anything on the canvas.
    pub fn is_screen_space(self) -> bool {
        matches!(self, Self::Layer | Self::Background | Self::Pinned)
    }
}

/// Central compositor state.
pub struct DriftWm {
    pub start_time: Instant,
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, DriftWm>,
    pub loop_signal: LoopSignal,

    /// Sole source of truth for the window list, z-order, positions, focus
    /// history / MRU cycle, fullscreen membership, and fit state. Mutate
    /// through [`Self::map_window`] / [`Self::raise_window`] /
    /// [`Self::unmap_window`] and the stage-backed methods.
    pub stage: driftwm::stage::Stage<StageWindow>,
    /// Output registry only (`map_output` / `outputs` / `output_geometry`);
    /// holds no window elements. Per-window output membership
    /// (`wl_surface.enter`/`leave`) is driven by [`Self::refresh_window_outputs`],
    /// not by this. A clippy lint bans every `Space` element method.
    pub space: Space<Window>,
    pub popups: PopupManager,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub shm_state: ShmState,
    #[allow(dead_code)]
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<DriftWm>,
    pub data_device_state: DataDeviceState,

    pub seat: Seat<DriftWm>,

    pub cursor: CursorState,
    pub dnd_icon: Option<DndIcon>,

    pub backend: Option<Backend>,
    // -- global: IPC server --
    pub ipc_server: Option<crate::ipc::IpcServer>,
    /// Subscribed IPC connections receiving pushed state events. Pruned when a
    /// push write finds the connection gone, and on connection teardown.
    pub ipc_subscribers: Vec<std::rc::Rc<std::cell::RefCell<crate::ipc::Outbox>>>,
    /// The state every subscriber holds or has queued, and the one the state
    /// file is written from: a pass that builds an equal one sends nothing.
    pub ipc_last_event: Option<crate::ipc::protocol::Event>,
    // -- global: SSD decorations --
    pub decorations:
        HashMap<crate::decorations::DecorationKey, crate::decorations::WindowDecoration>,
    pub pending_ssd: HashSet<smithay::reexports::wayland_server::backend::ObjectId>,
    /// Supersample factor for SSD decoration buffers: `ceil` of the largest
    /// output scale. One buffer rendered at this density serves every output
    /// (downscaling stays crisp; only upscaling blurs). Serves what is drawn
    /// at zoom 1: the error bar and pinned windows' bars.
    pub decoration_scale: i32,
    /// [`Self::decoration_scale`] for title bars and stand-in labels on the
    /// canvas: as dense as the sharpest scale an output resting zoomed in tells
    /// its windows, so bar text stays as sharp as theirs. One value for the
    /// compositor, as the bar caches are per window, not per output.
    pub canvas_decoration_scale: i32,
    pub render: RenderCache,
    /// Per-window open/close/move/resize/fullscreen animation bookkeeping,
    /// keyed by stable `ElementId`. Render-only; the stage stays authoritative.
    pub(crate) window_animations: window_animation::WindowAnimations,
    /// Flattened textures of closed windows, faded out after teardown.
    pub(crate) closing_snapshots: Vec<crate::render::ClosingSnapshot>,
    /// Departing stand-in chrome fading out — over the window that adopted its
    /// slot, or in place when the stand-in was dismissed.
    pub(crate) standin_fades: Vec<crate::render::StandInFade>,
    /// Content textures captured at unmap/teardown, keyed by root surface id,
    /// consumed when the close animation flattens.
    pub(crate) close_pixels: std::collections::HashMap<
        smithay::reexports::wayland_server::backend::ObjectId,
        crate::render::ClosePixels,
    >,
    /// Content captured while a compositor resize is frozen, consumed when the
    /// client's redraw releases the freeze.
    pub(crate) resize_captures: crate::render::ResizeCaptures,
    /// The old content of a resized window, fading out over the new content for
    /// the length of its geometry leg.
    pub(crate) resize_crossfades:
        HashMap<driftwm::stage::ElementId, crate::render::ResizeCrossfade>,

    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    /// Explicit sync (`wp_linux_drm_syncobj_manager_v1`). Udev only, and only
    /// when the primary GPU can export a fence and wait on a syncobj through an
    /// eventfd.
    pub syncobj_state: Option<DrmSyncobjState>,
    pub(crate) held_buffers: HeldBuffers,
    /// DRM render-node `dev_t` and DMA-BUF formats. `None` on winit (nested
    /// compositor has no direct DRM device). Used by ext-image-copy-capture.
    pub render_device: Option<u64>,
    pub render_dmabuf_formats: Option<smithay::backend::allocator::format::FormatSet>,
    #[allow(dead_code)]
    pub cursor_shape_state: CursorShapeManagerState,
    #[allow(dead_code)]
    pub viewporter_state: ViewporterState,
    #[allow(dead_code)]
    pub fractional_scale_state: FractionalScaleManagerState,
    pub xdg_activation_state: XdgActivationState,
    pub primary_selection_state: PrimarySelectionState,
    pub data_control_state: DataControlState,
    pub ext_data_control_state: ExtDataControlState,
    #[allow(dead_code)]
    pub pointer_constraints_state: PointerConstraintsState,
    #[allow(dead_code)]
    pub relative_pointer_state: RelativePointerManagerState,
    #[allow(dead_code)]
    pub keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    #[allow(dead_code)]
    pub virtual_keyboard_state: VirtualKeyboardManagerState,
    /// Per-virtual-keyboard xkb mirror for resolving compositor bindings on
    /// OSK input (see `protocols::virtual_keyboard`).
    pub virtual_kb_bindings: driftwm::protocols::virtual_keyboard::VirtualKeyboardBindings,
    #[allow(dead_code)]
    pub security_context_state: SecurityContextState,
    #[allow(dead_code)]
    pub idle_inhibit_state: IdleInhibitManagerState,
    /// Surfaces holding zwp-idle-inhibit-v1 inhibitors. Only those actively
    /// scanning out count, so a hidden browser tab playing video can't keep
    /// the screen awake.
    pub idle_inhibiting_surfaces: HashSet<WlSurface>,
    pub idle_notifier_state: IdleNotifierState<DriftWm>,
    #[allow(dead_code)]
    pub presentation_state: PresentationState,
    #[allow(dead_code)]
    pub decoration_state: XdgDecorationState,
    pub layer_shell_state: WlrLayerShellState,
    pub foreign_toplevel_state: driftwm::protocols::foreign_toplevel::ForeignToplevelManagerState,
    pub foreign_toplevel_list_state:
        smithay::wayland::foreign_toplevel_list::ForeignToplevelListState,
    pub ext_workspace_state: driftwm::protocols::ext_workspace::ExtWorkspaceManagerState,
    pub screencopy_state: driftwm::protocols::screencopy::ScreencopyManagerState,
    pub output_management_state: driftwm::protocols::output_management::OutputManagementState,
    pub output_power_state: driftwm::protocols::output_power::OutputPowerState,
    pub kde_decoration_state: KdeDecorationState,
    /// Outputs currently in DPMS off; render loop skips these.
    pub dpms_off_outputs: HashSet<Output>,
    /// Client-requested DPMS transitions awaiting the udev render loop —
    /// can't touch DrmCompositor from wayland dispatch (it lives behind
    /// Rc<RefCell<>> in calloop closures).
    pub pending_dpms: HashMap<Output, bool>,
    pub pending_screencopies: Vec<driftwm::protocols::screencopy::Screencopy>,
    #[allow(dead_code)]
    pub image_capture_source_state: smithay::wayland::image_capture_source::ImageCaptureSourceState,
    pub output_capture_source_state:
        smithay::wayland::image_capture_source::OutputCaptureSourceState,
    pub toplevel_capture_source_state:
        smithay::wayland::image_capture_source::ToplevelCaptureSourceState,
    pub image_copy_capture_state: driftwm::protocols::image_copy_capture::ImageCopyCaptureState,
    pub pending_captures: Vec<driftwm::protocols::image_copy_capture::PendingCapture>,
    pub xdg_foreign_state: XdgForeignState,
    #[allow(dead_code)]
    pub background_effect_state: BackgroundEffectState,
    pub session_lock_manager_state: SessionLockManagerState,
    #[allow(dead_code)]
    pub tablet_state: smithay::wayland::tablet_manager::TabletManagerState,
    pub gamma_control_manager_state: driftwm::protocols::gamma_control::GammaControlManagerState,
    pub session_lock: SessionLock,
    pub lock_surfaces: HashMap<Output, LockSurface>,

    pub pointer_over: PointerOver,
    /// The pen that owns the seat pointer: the last device to move it, still
    /// in proximity. While set, a client with the tool bound gets `wl_pointer`
    /// enter and leave only (see `PointerTarget for FocusTarget`). Mouse motion
    /// clears it, or a pen and a mouse used together would flap the client's
    /// focus.
    pub pointer_pen: Option<smithay::backend::input::TabletToolDescriptor>,
    pub pointer_mute: PointerMute,
    pub canvas_layers: Vec<CanvasLayer>,

    /// Runs in a window of another desktop; config loads and reloads resolve an
    /// unset or unknown `mod_key` from it.
    pub nested: bool,
    pub config: Config,
    /// The keyboard layout systemd-localed gave at start-up, for every config
    /// loaded that names none. Asked once: a reload must not block the loop.
    pub system_keyboard: Option<driftwm::config::KeyboardLayout>,
    /// The widest border any window can wear, the largest
    /// [`Config::widest_border`] of every config loaded: a window keeps the
    /// rule it was mapped under, so a reload never lowers it. Bounds the
    /// lookup-free first test of the resize-band hit test.
    pub widest_border: i32,
    /// Some config loaded had a rule with `capture = false`, kept over a reload
    /// as [`Self::widest_border`] is. Without one, no frame asks what is hidden.
    pub captures_hide: bool,

    /// Toplevels from `new_toplevel` until the commit that places them, with
    /// what each gathers meanwhile.
    pub map_pending: HashMap<WlSurface, MapPending>,
    /// Surfaces that requested set_maximized / set_fullscreen before their
    /// first sized commit. Deferred until after first-commit positioning so
    /// `restore_size` / `saved_size` capture the client's preferred geometry.
    pub pending_fit: HashSet<WlSurface>,
    /// Surfaces that requested fullscreen before their first sized commit,
    /// mapped to the client-requested output (if any). Resolved against window
    /// rules + active output when the deferred fullscreen fires on first commit.
    pub pending_fullscreen: HashMap<WlSurface, Option<Output>>,
    /// Set only by a deliberate click on empty canvas, cleared by every focus
    /// write. Lets auto placement tell "the user asked for a blank slate" (stay
    /// centered) apart from "the anchor merely isn't usable" (fall back to the
    /// nearest element in view).
    pub suppress_auto_anchor: bool,
    /// Windows nobody has touched since their first placement, which a splash
    /// screen is among: their app's next windows anchor where they did.
    pub young_windows: young_windows::YoungWindows,
    /// Windows that opened in front of a relaunched app's stand-in, each with
    /// the stage id of the stand-in's entry. `Stage::replace` keeps that id, so
    /// it finds the stand-in or the window that has its place since.
    pub front_windows: HashMap<Window, driftwm::stage::ElementId>,
    /// The settle a fit, fill or fullscreen exit owes, paid by the client's
    /// first commit at another size than `pre_exit_size` (see `owed_loc`):
    /// until then the client (Chromium) may still report the pre-exit size.
    pub pending_recenter:
        HashMap<smithay::reexports::wayland_server::backend::ObjectId, PendingRecenter>,
    /// Last "settled" snap rect per window, captured at initial map and
    /// move/resize grab end. Used as authoritative rect in
    /// `toplevel_destroyed` — protects against clients (foot) that
    /// shrink/reposition their buffer during destroy.
    pub stable_snap_rects: HashMap<
        smithay::reexports::wayland_server::backend::ObjectId,
        driftwm::layout::snap::SnapRect,
    >,
    /// Adopted windows still owing the stable snap rect their adopt would have
    /// written, holding the size the adopt configured. Seeding at adopt time
    /// asserts a footprint the client has not committed: one that acks the
    /// configure before it redraws keeps committing its pre-adopt (larger) size,
    /// which `reflow_grown_snapped_window` reads as a grow past the settled
    /// footprint and answers by relocating the window beside a neighbor. The
    /// entry is consumed by the first commit that carries the adopt size; a
    /// client that never commits it keeps its window out of the reflow (and out
    /// of `markless_suspend_rect`'s shrink protection) until unmap clears it.
    pub(crate) pending_adopt_settle:
        HashMap<smithay::reexports::wayland_server::backend::ObjectId, Size<i32, Logical>>,
    /// Sizes a non-interactive resize (`msg resize`, `grow-window` /
    /// `shrink-window`) has asked a client for and is still waiting to see
    /// answered, keyed by surface id. The next request measures against the
    /// entry instead of against geometry the client may not have repainted yet,
    /// and a step's entry also carries the placement it promised. Overwritten by
    /// the next request on the same surface, and dropped with the surface; a step
    /// that turns out to be a no-op leaves the standing entry alone.
    pub(crate) pending_resizes:
        HashMap<smithay::reexports::wayland_server::backend::ObjectId, resize::PendingResize>,

    /// Windows whose close was requested via `suspend-window`: their next
    /// `toplevel_destroyed` converts into a suspended window. Keyed by surface
    /// id; each carries the trigger-time identity + geometry and a deadline
    /// (a refused close lets the mark lapse). Swept on the per-frame tick.
    pub suspend_marks: HashMap<smithay::reexports::wayland_server::backend::ObjectId, SuspendMark>,
    /// Windows whose close was requested by the compositor (close-window,
    /// `msg close`, taskbar close): their destroy stays a real close even when
    /// `suspend_on_close` is on. Deadline mirrors the suspend marks so a refused
    /// close can't real-close a crash days later.
    pub real_close_marks:
        HashMap<smithay::reexports::wayland_server::backend::ObjectId, std::time::Instant>,
    /// Markless-conversion inputs captured when a mapped toplevel unmaps, so a
    /// client that unmaps before destroying (which resets its xdg role and wipes
    /// app_id / title / geometry) still converts under `suspend_on_close`. Keyed
    /// by surface id; consumed by the destroy and dropped on remap. See
    /// [`UnmapSnapshot`].
    pub unmap_snapshots:
        HashMap<smithay::reexports::wayland_server::backend::ObjectId, UnmapSnapshot>,
    /// Resolved desktop-entry database for identity + relaunch. Warmed on a
    /// background thread at startup (delivered by ping); a suspend before the
    /// warm lands builds it synchronously. `None` until either populates it.
    pub desktop_entry_cache: Option<driftwm::desktop_entry::DesktopEntryCache>,
    /// Monotonic source of per-process suspended-window ids. Durable session
    /// keys are layered on top later (session restore).
    pub next_suspended_id: u64,
    /// In-flight relaunches, keyed by the suspended window being relaunched
    /// (the suspended window itself holds no pending state). Drives the
    /// "launching…" label ([`Self::is_suspended_launching`]) and both match
    /// signals; see [`PendingRelaunch`].
    pub pending_relaunches: BTreeMap<SuspendedId, PendingRelaunch>,
    /// Adoptions a live interactive grab held back, in deferral order. The
    /// window keeps whatever placement it was given and moves into the
    /// stand-in's slot once the grab lets go; see
    /// [`DriftWm::flush_deferred_adoptions`] for what lands and what doesn't.
    /// A first-commit entry does more than postpone: it is also what keeps its
    /// window off the screen and out of every canvas relation for the duration
    /// ([`DriftWm::reveal_deferred_adopt`] hands all of that back), so an entry
    /// that outlives its purpose is an invisible window.
    pub(crate) deferred_adoptions: Vec<DeferredAdopt>,
    /// Durable session store (session restore): the `session.json` path, dirty
    /// timer, carried-forward entries, and fresh-boot camera seed.
    pub session_store: SessionStore,
    /// The bookmark registry: named canvas points (Y-up, window-center
    /// convention). Seeded from `[navigation.bookmarks]` at startup, then the
    /// live source of truth — set-bookmark, IPC, and reload mutate it.
    pub bookmarks: BTreeMap<String, [f64; 2]>,

    /// Window-level keyboard-focus intent. The actual keyboard focus is
    /// derived from this plus any higher-priority owner (session lock,
    /// exclusive / on-demand layer surface) in `update_keyboard_focus`. A
    /// `Suspended` intent derives to no seat keyboard focus.
    pub window_focus: Option<FocusIntent>,
    /// The layer holding the `OnDemand` keyboard claim: granted by a press or
    /// a menu grab on it, or by its map as a screen layer on Top or Overlay;
    /// dropped by any window focus, a press elsewhere, a hide, a switch to
    /// `None`, or its destruction.
    pub on_demand_layer: Option<WlSurface>,
    /// The active popup keyboard/pointer grab, if any. See [`PopupGrabState`].
    pub popup_grab: Option<PopupGrabState>,
    /// Stage elements under a live `MoveGrab` or a stand-in's `ResizeGrab`,
    /// tracked so the relaunch adopt path and the animation start path can tell
    /// whether *this* element is being dragged right now — a plain "any grab
    /// active" check would wrongly block them while something else is being
    /// moved. Stand-ins are drag targets too, hence [`ClusterMember`] rather
    /// than `Window`. A multiset (not an `Option`) because a pointer move and a
    /// touch move can run on different elements at once; grabs push on install
    /// and remove on unset.
    pub interactive_move: Vec<ClusterMember>,
    /// View moves a live grab held back, keyed by the output each was staged
    /// for. Landing one warps the pointer into the grab, so it waits — and the
    /// animation entry that carried it is gone by the time it is held back, so
    /// this is the only thing left that can hand it over once the grab lets go.
    pub(crate) deferred_views: HashMap<String, PendingView>,

    pub held_action: Option<(u32, driftwm::config::Action, Instant)>,

    /// Fractional wheel-notch credit for wheel-up/wheel-down bindings.
    /// High-resolution wheels emit sub-notch v120 deltas; they accumulate
    /// here and the bound action fires once per whole notch. Direction
    /// flips discard the residual.
    pub wheel_notch_accum: f64,

    /// The last finger-scroll deltas delivered, newest last: the sliding
    /// window `trackpad.scroll_liftoff_damping` caps against and parts from.
    /// Cleared at every lift; wheels and other axis sources clear it and never
    /// add to it.
    ///
    /// Per axis the sample is `None` when the event carried no delta for it,
    /// which is not the same as a delta of zero: counting an absent axis as
    /// `0.0` would drag its average toward zero, and a vertical gesture would
    /// leave the horizontal cap resting on an average of nothing.
    pub scroll_window: VecDeque<(Option<f64>, Option<f64>)>,

    /// Event time of the newest sample in [`Self::scroll_window`]. libinput
    /// reports nothing at all while fingers rest motionless on the pad, so the
    /// window alone cannot tell a gesture still in flight from one that paused
    /// — this timestamp can, and a window older than the pause threshold is
    /// dropped rather than used.
    pub scroll_window_time: Option<u32>,

    /// The last finger-scroll frame delivered and the pointer focus it went
    /// to. The frame is the template the parting delta at a lift is built
    /// from — it carries the source and per-axis relative direction the
    /// client is already seeing — and the focus is the one surface that delta
    /// may reach.
    pub scroll_last_frame: Option<(smithay::input::pointer::AxisFrame, Option<FocusTarget>)>,

    /// The part of a wheel unit that a `scroll_factor` rule has left unsent, per
    /// axis. Below one unit, 1/120 of a notch, so it outlives the window and the
    /// direction it comes from.
    pub scroll_rest: (f64, f64),

    pub tap: TapTracker,
    /// Action queued by a completed tap chord, run after the closure forwards
    /// the modifier events so the focused client still sees them. While the
    /// screen is locked it also carries a `switch-layout` key binding's action.
    pub pending_tap_action: Option<driftwm::config::Action>,

    /// Keycodes whose press was intercepted by a binding. Their releases must
    /// also be intercepted, otherwise the focused client receives a "release
    /// without press" — games / Discord / state-tracking apps break, and
    /// launchers leak the trigger key into the previously focused window.
    pub suppressed_keys: HashSet<u32>,

    /// Mouse buttons currently held down. Cleared on VT switch and session
    /// pause alongside `suppressed_keys`.
    pub held_buttons: HashSet<u32>,

    /// Buttons whose press was swallowed, so their release is swallowed too
    /// rather than forwarded to a client that never saw the press. Drained in
    /// `track_held_button` (not on the release path) so a release missed while
    /// locked or after an output drop can't leave a stale entry that suppresses
    /// a later real release.
    pub swallowed_buttons: HashSet<u32>,

    pub gesture_state: Option<GestureState>,
    pub pending_middle_click: Option<PendingMiddleClick>,

    pub momentum_timer: Option<RegistrationToken>,
    /// When a pan burst's auto-launch is due, and the output it pans. Moves with
    /// every pan event while `momentum_timer` stays inserted for the whole burst
    /// — the timer reschedules itself onto this deadline instead of being torn
    /// down and re-registered per event. Held by name so a launch pending on an
    /// output that disconnects mid-burst simply resolves to nothing.
    pub momentum_deadline: Option<(Instant, String)>,

    pub session: Option<LibSeatSession>,
    pub input_devices: Vec<smithay::reexports::input::Device>,

    /// Runtime trackpad send-events override set by
    /// [`Action::SetTrackpad`](driftwm::config::Action::SetTrackpad). `None`
    /// follows `[input.trackpad]`. Config is a seed: reload clears this only
    /// when the resolved mode changed, so an unrelated edit can't silently
    /// re-enable a trackpad the user turned off.
    pub trackpad_send_events: Option<driftwm::config::SendEvents>,

    pub state_file: StateFile,
    /// The session variables every child sees (`WAYLAND_DISPLAY`, `XDG_*`);
    /// empty until [`DriftWm::set_session_env`] runs. Layered into
    /// `config.child_env` rather than the process environment, so a config
    /// reload re-applies them.
    pub session_env: HashMap<String, String>,

    pub autostart: Vec<String>,

    /// Outputs whose CRTC is currently active. Universe for [`Self::mark_all_dirty`].
    pub active_outputs: HashSet<Output>,
    pub redraws_needed: HashSet<Output>,
    pub frames_pending: HashSet<CrtcKey>,
    /// CRTCs whose rejected flip has already armed its one retry, until a flip
    /// lands. Bounds the retry, which would otherwise spin at refresh rate on a
    /// failure a full repaint can't cure.
    pub rejected_flip_retried: HashSet<CrtcKey>,
    /// One-shot timers that wake the loop at ~refresh rate where no VBlank will,
    /// to advance animations (e.g. xcursor frames). An armed one holds off the
    /// output's render; see `gate_left_open` for the empty frame that arms none.
    pub estimated_vblank_timers: HashMap<CrtcKey, RegistrationToken>,
    /// Consecutive render-fence timeouts per CRTC (see [`CrtcKey`]), driving the udev backend's
    /// escalating wait budget. Per-CRTC because one wedged output among several
    /// must not have its budget reset by its healthy neighbours in the same
    /// render pass. No entry is a fence that came back on its last frame.
    pub fence_failures: HashMap<CrtcKey, u32>,
    /// Backstop for a lock confirmation that never gets its frames presented —
    /// see `LOCK_CONFIRM_TIMEOUT`.
    pub lock_confirm_timer: Option<RegistrationToken>,
    /// CRTCs whose in-flight (queued, not yet flipped) frame was composed as a
    /// lock frame.
    pub lock_frame_queued: HashSet<CrtcKey>,
    /// CRTCs whose currently scanned-out frame was composed as a lock frame.
    pub lock_frame_on_screen: HashSet<CrtcKey>,

    /// Clock for `tick_all_animations`' dt: one per frame, not per output, so
    /// outputs rendering in one iteration don't double-tick.
    pub last_animation_tick: Instant,
    /// The last [`PointerDelivery`] put on the wire. `None` while the record
    /// can't be trusted — nothing under the cursor, or a grab that does
    /// its own work in `motion` (every driftwm grab); smithay's click and popup
    /// grabs are recorded as what they forward. Written only by
    /// [`DriftWm::dispatch_pointer_motion`], read by
    /// [`DriftWm::refresh_pointer_focus`] to drop a re-seat the client would see
    /// as a phantom mouse move.
    ///
    /// It also records motions a client the pen mutes never got. The re-seat
    /// at proximity-out, or the next mouse motion (which clears `pointer_pen`
    /// first), brings that client back in line; a re-seat a grab holds off
    /// forgets the record instead. Any new way out of the mute needs the same.
    pub last_pointer_delivery: Option<PointerDelivery>,
    /// The raw `under` last handed to `pointer.motion`, grabbed or not — a
    /// shadow of smithay's `pending_focus`, which `unset_grab` restores focus
    /// from. `relative_motion` sets that too, but with the same focus, so the
    /// shadow stays exact.
    pub last_pointer_under: Option<(FocusTarget, Point<f64, Logical>)>,
    /// The kind of the last motion a pointer device reported, `None` before
    /// the first; gates the zero relative motion in
    /// [`DriftWm::dispatch_compositor_pointer_motion`]. A pen leaves it alone:
    /// a client that takes the tool gets no `wl_pointer` from the pen.
    pub last_device_motion: Option<PointerMotionKind>,
    /// What the last relative motion lost to the canvas grid, for the next one.
    pub relative_motion_carry: Option<RelativeMotionCarry>,
    /// The pointer devices in `input_devices` by kind, for the no-motion-yet
    /// decision. Kept by the udev backend only; the nested backend has none.
    pub pointer_devices: PointerDevices,
    /// The surface whose constraint [`DriftWm::maybe_activate_pointer_constraint`]
    /// last armed, for the pull to release. Recorded rather than found by
    /// walking up from focus: a destroyed subsurface is cut from its parent first.
    pub armed_constraint: Option<WlSurface>,
    /// The viewport `(camera, zoom)` sloppy focus was last evaluated at, on the
    /// active output. Written by [`DriftWm::maybe_hover_focus`] on every path
    /// through it, and by the pull while [`Self::hover_follows_camera`] holds
    /// it back or touch hides the cursor; read by
    /// [`DriftWm::refresh_pointer_focus`] to tell a viewport that has moved —
    /// the case where a different window slides under a cursor that never
    /// does — from a scene change that left the one under it alone.
    pub hover_viewport: Option<(Point<f64, Logical>, f64)>,
    /// Whether a camera move may still hand sloppy focus to whatever slides
    /// under the cursor — the viewport gate's other half, beside
    /// [`Self::hover_viewport`]. `true` by default; a focus-setting action (an
    /// Alt-Tab, an activation, a `center-nearest`, a `focus-center`, a `msg
    /// focus`) drops it where it sets focus, so neither its own pan nor a
    /// flight still under way hands the keyboard to whatever slides under the
    /// resting cursor — which is the bug the pull fixes, read backwards. Any
    /// camera move the user drives brings it back, since then the viewport is
    /// where they are looking and sloppy focus owes them the window it lands
    /// on. Real pointer motion never reads it: a hover the user steered to with
    /// the cursor is unaffected. The pull also declines while touch hides the
    /// cursor, regardless of this flag.
    pub hover_follows_camera: bool,
    /// Whether the window focus has changed since hover last looked for a window
    /// under the pointer. Every change sets it, hover's own too
    /// ([`DriftWm::set_focus_intent`]); [`DriftWm::hover_waits`] reads it as a key
    /// that went to another window.
    pub focus_moved_since_hover: bool,
    /// wl_surface commits since the last rendered frame. Tracy diagnostic
    /// counter (plotted as `frame.commits`); sampled and reset on every
    /// render_frame, so it's only meaningful on a single-output profiling
    /// session — with multiple outputs the count splits across them.
    pub commits_since_render: u32,
    /// Output the pointer is on (for input routing).
    pub focused_output: Option<Output>,
    /// Output a gesture started on (pinned for the gesture's duration).
    pub gesture_output: Option<Output>,
    /// A fullscreen window that input-layer code exited ahead of dispatching an
    /// action, so `execute_action` can still treat it as the was-fullscreen
    /// window. Set by the touch tier-crossing exit, consumed by
    /// `execute_action`, and cleared on touch-grab teardown so it can't leak
    /// into a later action.
    pub pre_exited_fullscreen: Option<Window>,
    /// Set while an Alt-Tab cycle step is navigating, so the focus change it
    /// causes is recognized as cycle-initiated: `focus_changed` neither commits
    /// the session nor promotes. Any other focus change during a session commits.
    pub cycle_navigating: bool,
    /// Virtual output placeholders kept when all physical outputs disconnect,
    /// so `active_output().unwrap()` doesn't panic.
    pub disconnected_outputs: HashSet<String>,
    /// Under `size = "windows"`, the boxes the event loop compares the
    /// windows' box with on each pass.
    pub canvas_boxes: canvas_box::CanvasBoxes,
    /// The view held for each unplugged output's reconnect, by name, as the
    /// state file lists only mapped outputs. Taken at the unplug, and for the
    /// last monitor taken again when a monitor connecting retires its
    /// placeholder, whose view can move while none is attached. Kept as the
    /// file keeps it, a viewport centre, so a monitor that returns at another
    /// size is framed as the file would frame it.
    pub unplugged_cameras: HashMap<String, (CameraSeed, f64)>,
    /// The size of each output that its pins were last placed for. Kept by name,
    /// for one that comes back at the same size.
    pub pins_placed_for: HashMap<String, Size<i32, Logical>>,
    /// An output's geometry changed, or a mode change failed: the backend's
    /// loop reports the outputs' state to output-management clients again.
    pub output_config_dirty: bool,
    /// Mode-change requests from wlr-output-management Apply or config reload.
    /// Drained by the udev render loop, which resolves each intent to a
    /// concrete `control::Mode`. Keyed by output name; backend resolves CRTCs.
    pub pending_mode_changes: HashMap<String, ModeIntent>,
    /// wl_output globals by output name.
    pub output_globals: HashMap<String, smithay::reexports::wayland_server::backend::GlobalId>,
    /// Outputs turned off through output-management, by name.
    pub disabled_outputs: HashMap<String, Output>,

    pub satellite: Option<crate::xwayland::Satellite>,

    /// Udev backend devices, keyed by their KMS (primary) DRM node. Each value
    /// is an `Rc`-cloneable handle so the render loop and protocols
    /// (gamma_control) can borrow independently of `DriftWm`. Empty when the
    /// winit backend is in use; one entry per GPU we drive.
    pub udev_devices: HashMap<smithay::backend::drm::DrmNode, crate::backend::udev::UdevDevice>,

    pub last_titlebar_click: Option<(
        Instant,
        smithay::reexports::wayland_server::backend::ObjectId,
    )>,

    /// Corner the pointer currently occupies, and the output it's on. Latched
    /// even when fullscreen/dragging suppresses the action; cleared only when
    /// the pointer leaves the corner (or that output).
    pub hot_corner_latch: Option<(Output, HotCorner)>,

    /// Click armed for auto-navigate on release (see `auto_navigate_on_click`).
    pub pending_click_navigate: Option<PendingClickNavigate>,

    /// Left or middle click armed in pick mode (see `PendingPick`, `arm_pick`).
    pub pending_pick: Option<PendingPick>,

    /// A bare drag binding's press waiting to become a drag or a click.
    pub held_back_press: Option<HeldBackPress>,

    /// Set while a held-back press replays as a click: binding lookups answer none.
    pub replaying_press: bool,

    /// Buttons whose held-back press was dropped (or lost to a VT switch) while
    /// down: the press never reached smithay, so the release goes nowhere, even
    /// through a grab.
    pub unsent_buttons: HashSet<u32>,

    /// Timer for the deferred click-navigate pan. The pan waits out the
    /// double-click window so a second click can cancel it; a fresh press clears
    /// this via `cancel_click_navigate`.
    pub click_navigate_timer: Option<RegistrationToken>,

    /// The timer that wakes an idle loop when the nearest zoom rest falls due,
    /// and the instant it is armed for.
    pub sharp_timer: Option<(RegistrationToken, Instant)>,

    /// The widest texture the GPU takes, as a backend reports it, never above
    /// `MAX_BUFFER_EXTENT`. Bounds the sharp scale a large window is told.
    pub texture_limit: i32,

    /// Compositor-generated errors shown in the on-screen error bar, keyed by
    /// source. Empty = no bar. Use [`Self::set_error`]/[`Self::clear_error`].
    pub errors: BTreeMap<ErrorSource, String>,

    /// Namespaces of the layer surfaces that opened so far, up to
    /// `MAX_SEEN_NAMESPACES`: a reload checks the window rules against them.
    pub seen_layer_namespaces: BTreeSet<String>,

    /// Cursor edge-pan: when true, the viewport pans while the bare cursor
    /// touches a screen edge. Toggled by
    /// [`Action::ToggleCursorPan`](driftwm::config::Action::ToggleCursorPan).
    pub cursor_edge_pan: bool,
    pub touch_state: crate::input::touch::TouchState,
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    /// True for clients connected via a security-context listener; denied
    /// privileged protocols (screencopy, foreign-toplevel, virtual keyboard).
    pub is_restricted: bool,
    /// True for the X bridge driftwm spawned, whose windows are told only
    /// their output's plain scale (`scale_to_tell`).
    pub is_x_bridge: bool,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}

    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        // A protocol error reaches the client as a bare EOF whenever we posted
        // it on an already-destroyed object, so this is the only place the
        // interface and message survive at all. Worth a warn: a toolkit bug
        // report otherwise arrives as an unattributable "broken pipe".
        if let DisconnectReason::ProtocolError(err) = reason {
            tracing::warn!(
                "client {client_id:?} disconnected: {}@{} code={} — {}",
                err.object_interface,
                err.object_id,
                err.code,
                err.message
            );
        }
    }
}

pub(crate) fn client_is_unrestricted(client: &smithay::reexports::wayland_server::Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_none_or(|d| !d.is_restricted)
}

impl DriftWm {
    /// Record the session variables for this compositor's socket and put them
    /// into the children's environment.
    pub fn set_session_env(&mut self, socket_name: &str) {
        self.session_env = session_env_for(socket_name);
        layer_session_env(&mut self.config.child_env, &self.session_env);
    }

    /// Sizes of every unbounded, window/surface/client/output-name-keyed
    /// collection, keyed by field name. Exposed over IPC (`debug-counters`) and
    /// snapshotted by the test fixture at teardown, so a collection that grows
    /// without draining becomes an assertable regression instead of an invisible
    /// slow leak. Bounded maps and ones keyed by live hardware handles
    /// (DPMS sets, vblank timers) are deliberately omitted so they don't add
    /// baseline noise, save one gauge that is 0 without DRM outputs
    /// (`direct_scanout_outputs`); the keys are implementation detail, not a
    /// stable interface.
    pub fn debug_counters(&self) -> BTreeMap<String, usize> {
        [
            ("stage_entries", self.stage.windows().len()),
            ("stage_focus_history", self.stage.focus_history().len()),
            ("stage_fullscreen", self.stage.fullscreen_entries().count()),
            ("stage_pinned", self.stage.pinned_windows().count()),
            ("decorations", self.decorations.len()),
            ("pending_ssd", self.pending_ssd.len()),
            ("map_pending", self.map_pending.len()),
            ("young_windows", self.young_windows.len()),
            ("front_windows", self.front_windows.len()),
            ("pending_fit", self.pending_fit.len()),
            ("pending_fullscreen", self.pending_fullscreen.len()),
            ("pending_recenter", self.pending_recenter.len()),
            ("stable_snap_rects", self.stable_snap_rects.len()),
            ("pending_adopt_settle", self.pending_adopt_settle.len()),
            ("pending_resizes", self.pending_resizes.len()),
            ("suspend_marks", self.suspend_marks.len()),
            ("real_close_marks", self.real_close_marks.len()),
            ("window_animations", self.window_animations.len()),
            ("closing_snapshots", self.closing_snapshots.len()),
            ("standin_fades", self.standin_fades.len()),
            ("close_pixels", self.close_pixels.len()),
            ("resize_captures", self.resize_captures.len()),
            ("resize_crossfades", self.resize_crossfades.len()),
            ("held_buffers", self.held_buffers.len()),
            ("unmap_snapshots", self.unmap_snapshots.len()),
            ("pending_relaunches", self.pending_relaunches.len()),
            ("deferred_adoptions", self.deferred_adoptions.len()),
            (
                "idle_inhibiting_surfaces",
                self.idle_inhibiting_surfaces.len(),
            ),
            ("canvas_layers", self.canvas_layers.len()),
            ("lock_surfaces", self.lock_surfaces.len()),
            ("pending_screencopies", self.pending_screencopies.len()),
            ("pending_captures", self.pending_captures.len()),
            ("ipc_subscribers", self.ipc_subscribers.len()),
            (
                "virtual_kb_bindings",
                self.virtual_kb_bindings.keyboard_count(),
            ),
            (
                "virtual_keymaps_held",
                self.virtual_kb_bindings.held_keymap_count(),
            ),
            ("disconnected_outputs", self.disconnected_outputs.len()),
            ("disabled_outputs", self.disabled_outputs.len()),
            ("output_globals", self.output_globals.len()),
            ("pending_mode_changes", self.pending_mode_changes.len()),
            ("blur_cache", self.render.blur_cache.len()),
            ("shared_blur", self.render.shared_blur.len()),
            (
                "blur_scratch",
                self.render.blur_scratch.values().map(|p| p.len()).sum(),
            ),
            ("shadow_cache", self.render.shadow_cache.len()),
            ("border_cache", self.render.border_cache.len()),
            ("cached_bg", self.render.cached_bg.len()),
            ("capture_state", self.render.capture_state.len()),
            ("cached_tile_chunks", self.render.cached_tile_chunks.len()),
            (
                "cached_shader_chunks",
                self.render.cached_shader_chunks.len(),
            ),
            // Both stay at 0 for a fullscreen output that conceals its canvas:
            // pending work there keeps the udev scheduler marking it dirty every
            // vblank.
            (
                "bg_chunk_loads_in_flight",
                self.render
                    .cached_tile_chunks
                    .values()
                    .map(|c| c.in_flight_len())
                    .sum(),
            ),
            (
                "shader_chunk_caches_pending",
                self.render
                    .cached_shader_chunks
                    .values()
                    .filter(|c| c.has_pending_bakes())
                    .count(),
            ),
            ("cached_error_bar", self.render.cached_error_bar.len()),
            ("cached_outlines", self.render.cached_outlines.len()),
            (
                "background_last_animate",
                self.render.background_last_animate.len(),
            ),
            (
                "direct_scanout_outputs",
                crate::backend::udev::direct_scanout_outputs(self),
            ),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    }

    /// Debug-only end-of-tick check: the stage's own structural invariants
    /// hold; the two halves of the fullscreen split (stage membership and
    /// per-output viewport-return) cover the same outputs; and every SSD
    /// decoration entry belongs to a live window on the stage or a stand-in
    /// still fading out. A panic here is a routing bug — some mutation
    /// bypassed the stage wrappers.
    #[cfg(debug_assertions)]
    pub fn verify_stage_invariants(&self) {
        use smithay::reexports::wayland_server::Resource;
        use smithay::wayland::seat::WaylandFocus;

        self.stage.verify_invariants();

        for output in self.space.outputs() {
            assert_eq!(
                self.stage.fullscreen_on(&output.name()).is_some(),
                output_state(output).fullscreen_return.is_some(),
                "fullscreen membership and viewport-return presence diverged on {}",
                output.name()
            );
        }
        for (name, _) in self.stage.fullscreen_entries() {
            assert!(
                self.output_by_name(name).is_some(),
                "stage fullscreen entry for {name} outlived its output"
            );
        }
        for (_, site) in self.stage.pinned_windows() {
            assert!(
                self.output_by_name(&site.output).is_some(),
                "pin references dead output {}",
                site.output
            );
        }
        self.verify_pins();
        for output in self.space.outputs() {
            if let Some(site) = output_state(output)
                .fullscreen_return
                .as_ref()
                .and_then(|ret| ret.pinned.as_ref())
            {
                assert!(
                    self.output_by_name(&site.output).is_some(),
                    "pin suspended by fullscreen on {} references dead output {}",
                    output.name(),
                    site.output
                );
            }
        }

        for key in self.decorations.keys() {
            let present = match key {
                crate::decorations::DecorationKey::Surface(id) => self
                    .stage
                    .windows()
                    .any(|w| w.wl_surface().is_some_and(|s| s.id() == *id)),
                // A departing stand-in's fade redraws its chrome off the
                // stage; the tick purges it when the fade ends.
                crate::decorations::DecorationKey::Suspended(sid) => {
                    self.stage
                        .windows()
                        .any(|w| w.suspended().is_some_and(|s| s.id == *sid))
                        || self.standin_fades.iter().any(|f| f.suspended.id == *sid)
                }
            };
            assert!(present, "decoration entry for a window not on the stage");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_state_relock_panics_instead_of_deadlocking() {
        let output = Output::new(
            "relock-test".to_string(),
            smithay::output::PhysicalProperties {
                size: (0, 0).into(),
                subpixel: smithay::output::Subpixel::Unknown,
                make: "test".to_string(),
                model: "test".to_string(),
                serial_number: "0".to_string(),
            },
        );
        init_output_state(&output, Point::from((0.0, 0.0)), 0.96, Point::from((0, 0)));
        let _guard = output_state(&output);
        let relock = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(output_state(&output));
        }));
        assert!(relock.is_err(), "re-entrant lock must panic, not deadlock");
    }
}
