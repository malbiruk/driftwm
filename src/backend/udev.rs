use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Once;
use std::time::Duration;

use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::{
    backend::{
        allocator::{
            Format, Fourcc, Modifier,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmError, DrmEvent, DrmNode, NodeType,
            compositor::{DrmCompositor, FrameError, FrameFlags, PrimaryPlaneElement},
            exporter::gbm::GbmFramebufferExporter,
        },
        egl::{EGLContext, EGLDevice, EGLDisplay, context::ContextPriority, fence::EGLFence},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{ImportDma, sync::SyncPoint},
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{self, UdevBackend, UdevEvent},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{
            self, Dispatcher, EventLoop, EventSource, Poll, PostAction, Readiness, Token,
            TokenFactory,
            timer::{TimeoutAction, Timer},
        },
        drm::control::{self, connector, crtc},
        input::{
            Device, DeviceCapability, Event as LibinputEvent, Libinput,
            event::{DeviceEvent, EventTrait},
        },
        rustix::fs::OFlags,
    },
    utils::{DeviceFd, Transform},
    wayland::dmabuf::DmabufFeedbackBuilder,
};

use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};

use crate::backend::Backend;
use crate::backend::cvt;
use crate::backend::gamma::{GammaProps, set_gamma_for_crtc_legacy};
use crate::input::{PointerDevices, PointerMotionKind, pointer_motion_kind};
use crate::render::OutputRenderElements;
use crate::state::DriftWm;
use driftwm::config::OutputMode as ConfigOutputMode;

const SUPPORTED_COLOR_FORMATS: &[Fourcc] = &[
    Fourcc::Xrgb8888,
    Fourcc::Xbgr8888,
    Fourcc::Argb8888,
    Fourcc::Abgr8888,
];

type GbmDrmCompositor = DrmCompositor<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    smithay::desktop::utils::OutputPresentationFeedback,
    DrmDeviceFd,
>;

struct DeviceData {
    drm: DrmDevice,
    gbm: GbmDevice<DrmDeviceFd>,
    drm_scanner: DrmScanner,
    surfaces: HashMap<crtc::Handle, SurfaceData>,
    render_formats: Vec<Format>,
    libinput: Libinput,
    /// A change event from any DRM card, not only this one, arrived while the
    /// session was paused, or the resume found a surface's connector gone.
    /// logind re-triggers a change event at every session switch, and the one
    /// for the switch back lands just before activation, so an ordinary return
    /// sets this too, not only a hotplug.
    rescan_on_resume: bool,
}

struct SurfaceData {
    compositor: GbmDrmCompositor,
    output: Output,
    connector: connector::Handle,
    make: String,
    model: String,
    serial_number: String,
    global: GlobalId,
    /// Atomic GAMMA_LUT/GAMMA_LUT_SIZE property handles. `None` if the driver
    /// doesn't expose them; in that case we fall back to legacy `set_gamma`.
    gamma_props: Option<GammaProps>,
    /// Gamma ramp queued while the session is inactive (VT switched away).
    /// Re-applied on session resume. `Some(Some(ramp))` = set to ramp,
    /// `Some(None)` = reset to identity, `None` = nothing pending.
    pending_gamma_change: Option<Option<Vec<u16>>>,
}

/// Opaque handle to udev backend device data. Returned by init_udev,
/// stored on `DriftWm::udev_device` (single owner). Rc-cloneable so the
/// render loop and gamma-control handler can each grab an independent
/// `RefCell` borrow without re-routing through DriftWm.
#[derive(Clone)]
pub(crate) struct UdevDevice(Rc<RefCell<DeviceData>>);

/// Apply (or clear, with `None`) a gamma ramp on `surface` via whichever
/// path the CRTC supports — atomic GAMMA_LUT first, legacy ioctl fallback.
fn apply_gamma(
    surface: &mut SurfaceData,
    drm: &DrmDevice,
    crtc: crtc::Handle,
    ramp: Option<&[u16]>,
) -> Option<()> {
    if let Some(gp) = &mut surface.gamma_props {
        gp.set_gamma(drm, ramp)
    } else {
        set_gamma_for_crtc_legacy(drm, crtc, ramp)
    }
}

impl UdevDevice {
    /// The CRTC driving `output`, for callers that hold output-keyed state and
    /// need to consult the CRTC-keyed frame bookkeeping.
    pub(crate) fn crtc_for_output(&self, output: &Output) -> Option<crtc::Handle> {
        let dev = self.0.borrow();
        dev.surfaces
            .iter()
            .find(|(_, s)| s.output == *output)
            .map(|(crtc, _)| *crtc)
    }

    /// Clear the compositor surface for `output` (stops CRTC scanout), returning
    /// its CRTC handle. A failed clear leaves a flip in flight, so the caller
    /// must not tear down the CRTC's frame bookkeeping on `Err`.
    pub(crate) fn clear_surface_for_output(
        &self,
        output: &Output,
    ) -> Result<Option<crtc::Handle>, DrmError> {
        let mut dev = self.0.borrow_mut();
        let Some((&crtc, surface)) = dev.surfaces.iter_mut().find(|(_, s)| s.output == *output)
        else {
            return Ok(None);
        };
        surface.compositor.clear()?;
        Ok(Some(crtc))
    }

    /// Force a full repaint when a disabled head comes back: `clear()` blanked
    /// the framebuffer and left the damage tracker's age history stale, so the
    /// first frame after re-enable must not be an `EmptyFrame`.
    pub(crate) fn reset_surface_after_enable(&self, output: &Output) {
        let mut dev = self.0.borrow_mut();
        if let Some((_, surface)) = dev.surfaces.iter_mut().find(|(_, s)| s.output == *output) {
            surface.compositor.reset_buffer_ages();
        }
    }

    /// Look up the per-output gamma LUT size. Prefers atomic GAMMA_LUT_SIZE;
    /// falls back to the CRTC's legacy `gamma_length`. Returns `None` if the
    /// CRTC reports size 0 (e.g. Apple DCP on Asahi, virtual outputs without
    /// gamma support) so the protocol cleanly fails the control rather than
    /// advertising a 0-entry LUT.
    pub(crate) fn get_gamma_size(&self, output: &Output) -> Option<u32> {
        use smithay::reexports::drm::control::Device as _;
        let dev = self.0.borrow();
        let (crtc, surface) = dev.surfaces.iter().find(|(_, s)| s.output == *output)?;
        let size = if let Some(gp) = &surface.gamma_props {
            gp.gamma_size(&dev.drm)?
        } else {
            dev.drm.get_crtc(*crtc).ok()?.gamma_length()
        };
        (size != 0).then_some(size)
    }

    /// Apply a gamma ramp (or reset to identity if `None`). Atomic path if
    /// the driver exposes GAMMA_LUT; legacy ioctl otherwise. If the session
    /// is inactive (VT switched away), the ramp is queued on the surface
    /// and re-applied on resume.
    pub(crate) fn set_gamma(&self, output: &Output, ramp: Option<Vec<u16>>) -> Option<()> {
        let mut dev = self.0.borrow_mut();
        let DeviceData { drm, surfaces, .. } = &mut *dev;
        let (crtc, surface) = surfaces.iter_mut().find(|(_, s)| s.output == *output)?;

        if !drm.is_active() {
            surface.pending_gamma_change = Some(ramp);
            return Some(());
        }

        apply_gamma(surface, drm, *crtc, ramp.as_deref())
    }
}

/// Tick animations once for all outputs, mark dirty CRTCs, then render.
///
/// Reads the `UdevDevice` from `data.udev_device` (single owner). Cheap
/// `Rc` clone so we hold an independent `RefCell` borrow without conflicting
/// with mutations on `data`.
pub(crate) fn render_if_needed(data: &mut DriftWm) {
    // Fast path: nothing needs attention — skip all work when idle
    // A lock frame composes no background, so its chunks never resolve under it.
    let any_chunked_pending = !data.session_lock.renders_lock_frame()
        && (data
            .render
            .cached_tile_chunks
            .values()
            .any(|c| c.has_pending_loads())
            || data
                .render
                .cached_shader_chunks
                .values()
                .any(|c| c.has_pending_bakes()));
    if data.redraws_needed.is_empty()
        && !data.has_active_animations()
        && !data.background_animation_due_any()
        && !data.output_config_dirty
        && data.pending_dpms.is_empty()
        && !any_chunked_pending
    {
        // A capped animated background still needs a wake-up for its next
        // tick: no event fires on an idle desktop, and without this the
        // animation would only advance alongside other redraws (stutter).
        let fps = data.config.background.animate_fps;
        let eligible: Vec<String> = data.background_render_eligible_output_names().collect();
        if data.render.background_is_animated
            && fps > 0
            && !data.render.background_tick_armed
            && !eligible.is_empty()
        {
            let interval = Duration::from_secs_f64(1.0 / fps as f64);
            // Wake for the soonest-due eligible output; stamps are per-output.
            // The stamp of an output that stopped rendering its background —
            // DPMS-off, or fullscreen with the canvas concealed — goes stale
            // forever; excluding it here keeps a long-dead stamp from
            // collapsing this to the 1ms floor and busy-rescheduling.
            let elapsed = data
                .render
                .background_last_animate
                .iter()
                .filter(|(name, _)| eligible.contains(name))
                .map(|(_, t)| t.elapsed())
                .max()
                .unwrap_or(interval);
            let wait = interval
                .saturating_sub(elapsed)
                .max(Duration::from_millis(1));
            if data
                .loop_handle
                .insert_source(Timer::from_duration(wait), |_, _, data: &mut DriftWm| {
                    data.render.background_tick_armed = false;
                    render_if_needed(data);
                    TimeoutAction::Drop
                })
                .is_ok()
            {
                data.render.background_tick_armed = true;
            }
        }
        return;
    }

    // Free capture textures left by finished screenshot/screencast clients
    // (kept warm while one renders into them). Only fires on render-active
    // cycles, so a fully-idle stop frees on next activity — memory, not battery.
    data.render
        .evict_idle_capture_state(crate::state::monotonic_now());

    let Some(device) = data.udev_device.clone() else {
        return;
    };

    // 1. Tick animations once for all outputs (before device borrow)
    data.tick_all_animations();

    // After the tick, so a camera warp's motion and any cursor change it
    // implies go into this frame.
    data.refresh_pointer_focus();

    let mut dev = device.0.borrow_mut();

    // Skip all rendering when DRM is paused (VT switch away). Without this the
    // event loop wakes constantly on client commits and spam-retries render,
    // pegging a CPU and starving the rest of the system.
    if !dev.drm.is_active() {
        return;
    }

    // 2. Drain pending DPMS transitions before animation marking so DPMS-off
    //    outputs don't get re-dirtied below.
    if !data.pending_dpms.is_empty() {
        let pending: Vec<(Output, bool)> = data.pending_dpms.drain().collect();
        for (output, on) in &pending {
            let Some((&crtc, surface)) = dev.surfaces.iter_mut().find(|(_, s)| s.output == *output)
            else {
                // No surface left to apply the transition to, and no later pass
                // will find one — the request is simply lost. A lock is
                // unaffected: an output goes surface-less by being removed, and
                // removal already drops it from the awaited set.
                tracing::warn!(
                    "DPMS {}: no DRM surface for '{}', dropping the transition",
                    if *on { "on" } else { "off" },
                    output.name()
                );
                continue;
            };
            if *on {
                data.redraws_needed.insert(output.clone());
            } else {
                let cleared = surface.compositor.clear();
                match cleared {
                    Ok(()) => {
                        // Only now is the panel dark and idle: smithay drops its
                        // `pending_frame` inside a successful `clear`, so it holds
                        // no flip in flight. The kernel can still deliver the
                        // completion of one it forgot; the VBlank handler's DPMS
                        // gate keeps that from rendering. Forgetting a flight that
                        // is still in the air would let the render gate re-enter
                        // `render_frame` inside the in-flight window and credit
                        // the next VBlank to the wrong frame.
                        data.redraws_needed.remove(output);
                        data.frames_pending.remove(&crtc);
                        data.rejected_flip_retried.remove(&crtc);
                        if let Some(token) = data.estimated_vblank_timers.remove(&crtc) {
                            data.loop_handle.remove(token);
                        }
                        // A dark panel satisfies the lock as well as a lock frame
                        // does, and this output will never render again while it
                        // is off — so an awaited one has to report in here or the
                        // confirmation waits out the whole timeout for a frame
                        // that cannot come.
                        data.forget_lock_frame(crtc);
                        data.stop_awaiting_lock_frame(output);
                    }
                    // The panel may still be lit on whatever it last scanned
                    // out, which on the backstop path is precisely the frame
                    // that was never a lock frame — confirming here would put
                    // the desktop behind a `locked` event.
                    Err(e) => {
                        tracing::error!(
                            "DPMS off: compositor.clear failed for '{}': {e:?} — leaving it lit \
                             and awaiting a lock frame",
                            output.name()
                        );
                        // Recording an output as off when its panel is still lit
                        // would freeze it out of the render gate forever. Put the
                        // bookkeeping back on reality so the output keeps
                        // rendering; the `refresh` below then tells the client
                        // the output is still on. Only a lock retries from here —
                        // its backstop asks again next pass (and skips outputs
                        // already marked off, which is the other reason to undo
                        // the mark). An ordinary `wlopm --off` gets this error
                        // and nothing more.
                        data.dpms_off_outputs.remove(output);
                        data.redraws_needed.insert(output.clone());
                    }
                }
            }
        }
        // Broadcast mode events for client-initiated changes (already sent
        // inline) plus anything else that drifted; idempotent.
        driftwm::protocols::output_power::OutputPowerState::refresh(data);
    }

    // Mark outputs dirty for per-output animations.
    let renders_lock_frame = data.session_lock.renders_lock_frame();
    for surface in dev.surfaces.values() {
        if data.dpms_off_outputs.contains(&surface.output)
            || data.disabled_outputs.contains_key(&surface.output.name())
        {
            continue;
        }
        if data.output_has_active_animations(&surface.output) {
            data.redraws_needed.insert(surface.output.clone());
        }
        // Chunked-bg with tiles still to upload: keep firing frames until the
        // visible set fully resolves. Otherwise the loop idles after pan
        // stops and blurry chunks stay covered by the fallback plane until
        // unrelated damage (cursor, animation, client commit) wakes us.
        if !renders_lock_frame
            && let Some(cache) = data.render.cached_tile_chunks.get(&surface.output.name())
            && cache.has_pending_loads()
        {
            data.redraws_needed.insert(surface.output.clone());
        }
        // Same for chunked shader-bake: refine sharp chunks after pan stops.
        if !renders_lock_frame
            && let Some(cache) = data.render.cached_shader_chunks.get(&surface.output.name())
            && cache.has_pending_bakes()
        {
            data.redraws_needed.insert(surface.output.clone());
        }
    }

    // Global animations (key repeat, cursor) → every output.
    if data.held_action.is_some()
        || data.cursor.exec_cursor_show_at.is_some()
        || data.cursor.exec_cursor_deadline.is_some()
        || data.cursor_is_animated()
    {
        data.mark_all_dirty();
    } else if data.render.background_is_animated {
        // An output whose fullscreen window conceals the canvas skips the
        // background entirely, so an animated bg gives it nothing to redraw —
        // marking it just burns battery. A translucent fullscreen window
        // conceals nothing, so its output keeps ticking.
        let dirty: Vec<_> = data
            .background_render_eligible_outputs()
            .filter(|o| data.background_animation_due(&o.name()))
            .cloned()
            .collect();
        data.redraws_needed.extend(dirty);
    }

    // 4. Foreign toplevel refresh (once per frame, not per-output)
    crate::render::refresh_foreign_toplevels(data);
    crate::render::refresh_ext_workspaces(data);

    // 4a. Drain queued mode changes before re-notifying clients so the
    // re-broadcast reflects the new mode state. Mode changes either come from
    // wlr-output-management Apply or from config reload.
    // Intents for disabled heads wait in the map. Only drain when one targets
    // an enabled head, so a waiting intent doesn't spin this loop every frame.
    if data
        .pending_mode_changes
        .keys()
        .any(|name| !data.disabled_outputs.contains_key(name))
    {
        // Borrow-split: iter_mut on `surfaces` reborrows the whole RefMut.
        // Same pattern as the hotplug callback at line ~527.
        let DeviceData { drm, surfaces, .. } = &mut *dev;
        apply_pending_mode_changes(drm, surfaces, data);
    }

    // 4b. Re-notify output management clients after apply_output_config
    if data.output_config_dirty {
        data.output_config_dirty = false;
        let head_state =
            collect_output_state_from_surfaces(&dev.surfaces, &dev.drm, &data.disabled_outputs);
        driftwm::protocols::output_management::notify_changes::<DriftWm>(
            &mut data.output_management_state,
            head_state,
        );
    }

    // Render outputs that need it.
    for (&crtc, surface) in dev.surfaces.iter_mut() {
        if data.dpms_off_outputs.contains(&surface.output)
            || data.disabled_outputs.contains_key(&surface.output.name())
        {
            data.redraws_needed.remove(&surface.output);
            continue;
        }
        // An armed estimated-VBlank timer counts as waiting, like frames_pending:
        // re-rendering before either resolves spins render_frame past refresh rate.
        if data.redraws_needed.contains(&surface.output)
            && !data.frames_pending.contains(&crtc)
            && !data.estimated_vblank_timers.contains_key(&crtc)
        {
            render_frame(data, &mut surface.compositor, &surface.output, crtc);
        }
    }
}

/// Passes per `process_events` call: the drain, plus one for what handling it
/// queued.
const MAX_PASSES: usize = 2;

// The wrapper's own `before_sleep` stands in for the inner source's lifecycle
// hooks, which it never forwards.
const _: () = assert!(
    !<LibinputInputBackend as EventSource>::NEEDS_EXTRA_LIFECYCLE_EVENTS,
    "LibinputBatches does not forward lifecycle hooks to the inner source"
);

/// Hands over each libinput drain whole, so a consumer sees a device's removal
/// behind the releases libinput posts as it lets go of the device. The inner
/// source must answer `PostAction::Continue` (a pass that found events drops its
/// answer) and act on its own token whatever the readiness, since a resumed turn
/// carries none.
struct LibinputBatches<S> {
    source: S,
    /// Set when a call used up its passes, for `before_sleep` to resume it.
    resume: Option<Token>,
}

impl<S: EventSource<Ret = ()>> EventSource for LibinputBatches<S> {
    type Event = Vec<S::Event>;
    type Metadata = ();
    type Ret = ();
    type Error = S::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> Result<PostAction, S::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        // Handling a batch can queue events (a send-events toggle) that no fd
        // readiness announces, so a non-empty pass is followed by another. The
        // cap keeps a chatty device from starving rendering and clients.
        for _ in 0..MAX_PASSES {
            let mut batch = Vec::new();
            let action = self
                .source
                .process_events(readiness, token, |event, _| batch.push(event))?;
            if batch.is_empty() {
                return Ok(action);
            }
            callback(batch, &mut ());
        }
        self.resume = Some(token);
        Ok(PostAction::Continue)
    }

    fn register(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.source.register(poll, token_factory)
    }

    fn reregister(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.source.reregister(poll, token_factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.source.unregister(poll)
    }

    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
        Ok(self.resume.take().map(|token| (Readiness::EMPTY, token)))
    }
}

/// Keeps `input_devices` and the pointer-device counts in step with libinput.
/// Lives here rather than in the generic device-added path: the nested backend
/// posts a virtual pointer there that cannot be told relative from absolute.
fn track_libinput_device(data: &mut DriftWm, event: &mut InputEvent<LibinputInputBackend>) {
    match event {
        InputEvent::DeviceAdded { device } => {
            data.configure_libinput_device(device);
            data.input_devices.push(device.clone());
            if device.has_capability(DeviceCapability::Pointer) {
                let kind = libinput_pointer_kind(device);
                tracing::info!(
                    "Pointer device {}: {}",
                    device.name(),
                    match kind {
                        Some(PointerMotionKind::Relative) => "relative",
                        Some(PointerMotionKind::Absolute) => "absolute",
                        None => "moves nothing, not counted",
                    }
                );
            }
        }
        InputEvent::DeviceRemoved { device } => {
            data.input_devices.retain(|d| d != device);
        }
        _ => return,
    }
    data.pointer_devices = count_pointer_devices(&data.input_devices);
}

fn libinput_pointer_kind(device: &Device) -> Option<PointerMotionKind> {
    pointer_motion_kind(
        device.has_capability(DeviceCapability::Pointer),
        device.config_accel_is_available(),
        device.config_calibration_has_matrix(),
    )
}

/// Recounted from the whole list rather than adjusted per event, so the counts
/// always agree with `input_devices`: a removal of a device the list does not
/// hold changes nothing.
fn count_pointer_devices(devices: &[Device]) -> PointerDevices {
    let mut counts = PointerDevices::default();
    for device in devices {
        match libinput_pointer_kind(device) {
            Some(PointerMotionKind::Relative) => counts.relative += 1,
            Some(PointerMotionKind::Absolute) => counts.absolute += 1,
            None => {}
        }
    }
    counts
}

/// Pops the devices libinput queued at seat assignment. Its fd turns readable
/// only with fd activity, and smithay's source acts only on its own
/// registration token, so until then no device would be handled. Pop only:
/// `dispatch` would read device fds and pull in real input this drops. The
/// rest of the queue is dropped: the initial lid/tablet-mode toggles are not
/// handled, and a tool already in proximity loses its initial proximity and
/// tip. Its motion still drives the pointer, but tablet-protocol clients learn
/// of the tool only once it leaves hover range and comes back. That loss is
/// accepted: this runs before the connector scan, so no output exists yet to
/// map the tool to. Collected before handling, since
/// configuring a device can queue events that belong to the source's first
/// readiness.
fn take_startup_devices(libinput: &mut Libinput) -> Vec<InputEvent<LibinputInputBackend>> {
    libinput
        .filter_map(|event| match event {
            LibinputEvent::Device(DeviceEvent::Added(added)) => {
                let device = added.device();
                // These bypass smithay's source and so its log line.
                tracing::info!("New device {:?}", device.sysname());
                Some(InputEvent::DeviceAdded { device })
            }
            _ => None,
        })
        .collect()
}

pub fn init_udev(
    event_loop: &mut EventLoop<'static, DriftWm>,
    data: &mut DriftWm,
) -> Result<UdevDevice, Box<dyn std::error::Error>> {
    // 1. Create libseat session
    let (mut session, session_notifier) = LibSeatSession::new()
        .map_err(|e| format!("Failed to create session (are you running from a TTY?): {e}"))?;
    let seat_name = session.seat();
    tracing::info!("Session created on seat: {seat_name}");
    tracing::info!(
        "Backend config: wait_for_frame_completion={}, disable_direct_scanout={}, disable_hardware_cursor={}",
        data.config.backend.wait_for_frame_completion,
        data.config.backend.disable_direct_scanout,
        data.config.backend.disable_hardware_cursor,
    );

    // 2. Enumerate GPUs — UdevBackend gives us all DRM devices (also used for hotplug later)
    let udev_backend = UdevBackend::new(&seat_name)?;
    let primary_gpu_path = udev::primary_gpu(&seat_name).ok().flatten();
    if let Some(ref p) = primary_gpu_path {
        tracing::info!("System primary GPU: {}", p.display());
    }

    // Build ordered candidate list: primary GPU first, then all others.
    // On hybrid graphics (iGPU + dGPU), the "primary" GPU may not have
    // the display outputs, so we fall back to other devices.
    let gpu_paths: Vec<PathBuf> = {
        let mut paths = Vec::new();
        if let Some(ref p) = primary_gpu_path {
            paths.push(p.clone());
        }
        for (_dev_id, path) in udev_backend.device_list() {
            let p = path.to_path_buf();
            if !paths.contains(&p) {
                paths.push(p);
            }
        }
        paths
    };
    tracing::info!("GPU candidates: {gpu_paths:?}");

    if gpu_paths.is_empty() {
        return Err("No GPUs found".into());
    }

    // 3. Try each GPU until one has connected displays
    let open_flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;

    let (mut drm, drm_notifier, gbm, renderer, render_formats, render_node) = 'found: {
        for path in &gpu_paths {
            let node = match DrmNode::from_path(path) {
                Ok(n) => n,
                Err(e) => {
                    tracing::debug!("{}: not a DRM node ({e}), skipping", path.display());
                    continue;
                }
            };
            if node.ty() != NodeType::Primary {
                tracing::debug!("{}: not a primary node, skipping", path.display());
                continue;
            }

            let fd = match session.open(path, open_flags) {
                Ok(fd) => fd,
                Err(e) => {
                    tracing::warn!("{}: failed to open ({e})", path.display());
                    continue;
                }
            };
            let device_fd = DrmDeviceFd::new(DeviceFd::from(fd));

            // true = release existing CRTCs for a clean modeset (avoids conflicts
            // with previous session's DRM state)
            let (drm, drm_notifier) = match DrmDevice::new(device_fd.clone(), true) {
                Ok(pair) => pair,
                Err(e) => {
                    tracing::warn!("{}: failed to create DRM device ({e})", path.display());
                    continue;
                }
            };

            if !gpu_has_connected_displays(&drm) {
                tracing::info!("{}: no connected displays, trying next GPU", path.display());
                continue;
            }

            let gbm = match GbmDevice::new(device_fd.clone()) {
                Ok(g) => g,
                Err(e) => {
                    tracing::warn!("{}: failed to create GBM device ({e})", path.display());
                    continue;
                }
            };

            let egl_display = match unsafe { EGLDisplay::new(gbm.clone()) } {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!("{}: failed to create EGL display ({e})", path.display());
                    continue;
                }
            };
            // High priority lets the compositor's composite preempt a
            // GPU-saturating client (shader compile, screen-share encode) instead
            // of queuing behind it. EGL_IMG_context_priority is best-effort:
            // smithay falls back to default priority if the extension is absent, and
            // some drivers (notably NVIDIA) may only partially honor it.
            let egl_context =
                match EGLContext::new_with_priority(&egl_display, ContextPriority::High) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!("{}: failed to create EGL context ({e})", path.display());
                        continue;
                    }
                };
            let render_formats: Vec<Format> = egl_context
                .dmabuf_render_formats()
                .iter()
                .copied()
                .filter(|f| {
                    // Intel CCS modifiers increase display link bandwidth, which can
                    // prevent high-res/high-refresh modes from working (e.g. ultrawides
                    // that need DSC). Filter them out — the GPU falls back to
                    // uncompressed framebuffers with no visual difference.
                    let is_ccs = matches!(
                        f.modifier,
                        Modifier::I915_y_tiled_ccs
                            | Modifier::I915_y_tiled_gen12_rc_ccs
                            | Modifier::I915_y_tiled_gen12_mc_ccs
                            // Yf_TILED_CCS
                            | Modifier::Unrecognized(0x100000000000005)
                            // Y_TILED_GEN12_RC_CCS_CC
                            | Modifier::Unrecognized(0x100000000000008)
                            // 4_TILED_DG2_RC_CCS
                            | Modifier::Unrecognized(0x10000000000000a)
                            // 4_TILED_DG2_MC_CCS
                            | Modifier::Unrecognized(0x10000000000000b)
                            // 4_TILED_DG2_RC_CCS_CC
                            | Modifier::Unrecognized(0x10000000000000c)
                    );
                    !is_ccs
                })
                .collect();
            let renderer =
                match unsafe { smithay::backend::renderer::gles::GlesRenderer::new(egl_context) } {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!("{}: failed to create GLES renderer ({e})", path.display());
                        continue;
                    }
                };

            // Ask EGL/Mesa for the actual rendering device — on split-DRM
            // systems the KMS node we opened has no render node, but Mesa
            // routes rendering through the right GPU under the hood. We need
            // to advertise that GPU's render node to clients (`zwp_linux_dmabuf_v1`
            // feedback, xdph-wlr) so they don't crash trying to use the
            // display-only node.
            let render_node = EGLDevice::device_for_display(&egl_display)
                .ok()
                .and_then(|d| d.try_get_render_node().ok().flatten())
                .or_else(|| node.node_with_type(NodeType::Render).and_then(|n| n.ok()))
                .unwrap_or_else(|| {
                    tracing::warn!(
                        "could not resolve a DRM render node; falling back to KMS node {node:?} \
                         — capture clients may misbehave"
                    );
                    node
                });

            tracing::info!("Using GPU: {}", path.display());
            break 'found (
                drm,
                drm_notifier,
                gbm,
                renderer,
                render_formats,
                render_node,
            );
        }
        return Err("No GPU with connected displays found (are you running from a TTY?)".into());
    };

    // 4. Store renderer on state + create DMA-BUF global
    data.backend = Some(Backend::Udev(Box::new(renderer)));
    let formats = data.backend.as_mut().unwrap().renderer().dmabuf_formats();
    data.render_device = Some(render_node.dev_id());
    // Capture clients allocate buffers we render INTO, so advertise the
    // render-target set (already CCS-filtered above) — not the wider
    // import set, which can include formats we can't bind as a target.
    data.render_dmabuf_formats = Some(render_formats.iter().copied().collect());
    let default_feedback = DmabufFeedbackBuilder::new(render_node.dev_id(), formats)
        .build()
        .expect("failed to build dmabuf feedback");
    let dmabuf_global = data
        .dmabuf_state
        .create_global_with_default_feedback::<DriftWm>(&data.display_handle, &default_feedback);
    data.dmabuf_global = Some(dmabuf_global);

    // 5. Set up libinput
    let libinput_session = LibinputSessionInterface::from(session.clone());
    let mut libinput = Libinput::new_with_udev(libinput_session);
    libinput
        .udev_assign_seat(&seat_name)
        .map_err(|_| "Failed to assign libinput seat")?;
    let startup_devices = take_startup_devices(&mut libinput);
    data.process_input_batch(startup_devices, track_libinput_device);
    let libinput_backend = LibinputBatches {
        source: LibinputInputBackend::new(libinput.clone()),
        resume: None,
    };

    event_loop
        .handle()
        .insert_source(libinput_backend, |batch, _, data| {
            data.process_input_batch(batch, track_libinput_device);
        })?;

    // Store session on state so keyboard handler can call change_vt()
    data.session = Some(session);

    // 6. Scan connectors and set up outputs
    log_drm_connectors(&drm);

    let mut drm_scanner = DrmScanner::new();
    let scan_result = drm_scanner.scan_connectors(&drm)?;
    let mut device_surfaces: HashMap<crtc::Handle, SurfaceData> = HashMap::new();
    let saved_output_state = data.saved_camera_state();

    for event in scan_result {
        match event {
            DrmScanEvent::Connected {
                connector,
                crtc: Some(crtc),
            } => {
                tracing::info!(
                    "Connector connected: {}-{} (CRTC {:?})",
                    connector.interface().as_str(),
                    connector.interface_id(),
                    crtc,
                );
                let dh = data.display_handle.clone();
                if let Some(surface_data) =
                    create_surface(&mut drm, &gbm, &render_formats, &connector, crtc, &dh, data)
                {
                    data.output_connected(&surface_data.output, &saved_output_state);
                    device_surfaces.insert(crtc, surface_data);
                }
            }
            DrmScanEvent::Connected {
                connector,
                crtc: None,
            } => {
                tracing::warn!(
                    "Connector {}-{} has no available CRTC",
                    connector.interface().as_str(),
                    connector.interface_id()
                );
            }
            DrmScanEvent::Disconnected { connector, crtc } => {
                tracing::debug!(
                    "Connector {}-{} disconnected (CRTC {:?})",
                    connector.interface().as_str(),
                    connector.interface_id(),
                    crtc,
                );
            }
            _ => {}
        }
    }

    if device_surfaces.is_empty() {
        return Err("Display connected but failed to create DRM surfaces".into());
    }

    // 7. Compile the chrome and blur shaders (the background builds lazily per
    // output on its first frame)
    data.render
        .compile_shaders(data.backend.as_mut().unwrap().renderer());

    // 8. Build shared device state (Rc<RefCell<>> for safe sharing across calloop closures)
    let device = Rc::new(RefCell::new(DeviceData {
        drm,
        gbm,
        drm_scanner,
        surfaces: device_surfaces,
        render_formats,
        libinput,
        rescan_on_resume: false,
    }));

    // 9. Register DRM event source (VBlank handler)
    let device_for_drm = Rc::clone(&device);
    event_loop
        .handle()
        .insert_source(drm_notifier, move |event, meta, data: &mut DriftWm| {
            let mut dev = device_for_drm.borrow_mut();
            match event {
                DrmEvent::VBlank(crtc) => {
                    let Some(surface) = dev.surfaces.get_mut(&crtc) else {
                        return;
                    };
                    match surface.compositor.frame_submitted() {
                        Ok(Some(mut feedback)) => {
                            deliver_presentation(&mut feedback, &surface.output, meta.as_ref());
                        }
                        Ok(None) => {}
                        Err(e) => tracing::warn!("frame_submitted error: {e:?}"),
                    }
                    data.frames_pending.remove(&crtc);
                    // The VBlank event itself is the proof the frame flipped —
                    // `frame_submitted` returning `Ok(None)` is a real flip that
                    // simply carries no feedback.
                    if data.lock_frame_queued.remove(&crtc) {
                        data.lock_frame_on_screen.insert(crtc);
                        data.stop_awaiting_lock_frame(&surface.output);
                    } else {
                        data.lock_frame_on_screen.remove(&crtc);
                    }
                    // Real VBlank beat any estimated-VBlank timer we might have armed.
                    if let Some(token) = data.estimated_vblank_timers.remove(&crtc) {
                        data.loop_handle.remove(token);
                    }
                    // A flip `clear` forgot still completes here, and so does an
                    // ordinary one landing between a DPMS-off request and its drain.
                    if data.dpms_off_outputs.contains(&surface.output)
                        || data.disabled_outputs.contains_key(&surface.output.name())
                    {
                        data.redraws_needed.remove(&surface.output);
                    } else if data.redraws_needed.contains(&surface.output) {
                        render_frame(data, &mut surface.compositor, &surface.output, crtc);
                    }
                }
                DrmEvent::Error(err) => {
                    tracing::error!("DRM error: {err}");
                }
            }
        })?;

    // 10. Register session notifier (VT switching)
    let device_for_session = Rc::clone(&device);
    event_loop
        .handle()
        .insert_source(session_notifier, move |event, _, data: &mut DriftWm| {
            let mut dev = device_for_session.borrow_mut();
            match event {
                SessionEvent::PauseSession => {
                    tracing::info!("Session paused (VT switch away)");
                    dev.libinput.suspend();
                    dev.drm.pause();
                    for (_, token) in data.estimated_vblank_timers.drain() {
                        data.loop_handle.remove(token);
                    }
                    data.clear_lock_frames();
                    data.confirm_lock_on_session_pause();
                    // The only reset a switch we didn't initiate ourselves
                    // (`chvt`, logind) ever reaches — the keyboard handler's two
                    // copies both hang off a key we intercepted.
                    data.reset_held_input_state();
                }
                SessionEvent::ActivateSession => {
                    tracing::info!("Session resumed (VT switch back)");
                    if dev.libinput.resume().is_err() {
                        tracing::warn!("Failed to resume libinput");
                    }
                    if let Err(e) = dev.drm.activate(false) {
                        tracing::error!("Failed to activate DRM: {e}");
                        return;
                    }
                    // VBlanks for pre-switch frames never arrive, so nothing
                    // would ever retire their provenance either.
                    data.frames_pending.clear();
                    data.rejected_flip_retried.clear();
                    // Whatever wedged the GPU has had a suspend/resume or a VT
                    // round-trip to clear, and the first frame back is the
                    // slowest of the session — the tier that survived the switch
                    // would be the one most likely to cut it short.
                    data.fence_failures.clear();
                    data.clear_lock_frames();
                    for (_, token) in data.estimated_vblank_timers.drain() {
                        data.loop_handle.remove(token);
                    }
                    // VT switch implicitly wakes the screen. Clear DPMS-off so
                    // the render loop below actually paints; the daemon will
                    // re-request off after idle if still applicable.
                    data.dpms_off_outputs.clear();
                    data.pending_dpms.clear();
                    driftwm::protocols::output_power::OutputPowerState::refresh(data);
                    let DeviceData {
                        drm,
                        surfaces,
                        rescan_on_resume,
                        ..
                    } = &mut *dev;
                    // The kernel refuses a per-surface commit while the other VT still routes
                    // its connector or CRTC elsewhere; only a device-wide reset clears that. A
                    // legacy modeset moves the connector by itself.
                    if drm.is_atomic() {
                        let ours: Vec<_> = surfaces
                            .iter()
                            .map(|(&crtc, s)| (s.connector, crtc))
                            .collect();
                        let changes = match kernel_routes(drm) {
                            Ok(routes) => {
                                routing_changes(&ours, &routes, |c| connector_name(drm, c))
                            }
                            Err(e) => vec![format!("connectors unreadable ({e})")],
                        };
                        if !changes.is_empty() {
                            tracing::info!(
                                "Display routing changed while away: {}; resetting all outputs",
                                changes.join(", ")
                            );
                            if let Err(e) = drm.reset_state() {
                                tracing::warn!("Failed to reset DRM device state: {e}");
                            }
                        }
                    }
                    use smithay::reexports::drm::control::Device as _;
                    for (&crtc, surface) in surfaces.iter_mut() {
                        if let Err(e) = surface.compositor.reset_state() {
                            tracing::warn!("Failed to reset DRM surface state: {e}");
                        }
                        let _ = surface.compositor.frame_submitted();
                        if let Some(ramp) = surface.pending_gamma_change.take() {
                            if apply_gamma(surface, drm, crtc, ramp.as_deref()).is_none() {
                                tracing::warn!(
                                    "failed to re-apply gamma on session resume for crtc {crtc:?}"
                                );
                            }
                        } else if let Some(gp) = &mut surface.gamma_props
                            && gp.has_previous_blob()
                        {
                            // VT switch clears CRTC gamma to default. Re-apply
                            // the last-set blob so a tint set before the switch
                            // doesn't silently vanish until the client re-polls.
                            // Legacy path has no equivalent — kernel doesn't
                            // retain the ramp and we don't shadow it.
                            if gp.restore_gamma(drm).is_none() {
                                tracing::warn!(
                                    "failed to restore gamma on session resume for crtc {crtc:?}"
                                );
                            }
                        }
                        // A monitor unplugged while away gets no frame: its flip event could
                        // reach a new surface the scan below puts on the same CRTC. The status
                        // is the kernel's last known one, read without probing. A stale
                        // "connected" takes the ordinary path; a stale "disconnected" is
                        // corrected by the scan below and the redraw mark.
                        if data.disabled_outputs.contains_key(&surface.output.name()) {
                            // A disabled head has no scanout. Queueing a frame
                            // here is smithay's DPMS re-enable, and a redraw
                            // mark would keep it in the render gate.
                            data.redraws_needed.remove(&surface.output);
                        } else if drm
                            .get_connector(surface.connector, false)
                            .map_or(true, |info| info.state() == connector::State::Disconnected)
                        {
                            *rescan_on_resume = true;
                            data.redraws_needed.insert(surface.output.clone());
                        } else {
                            render_frame(data, &mut surface.compositor, &surface.output, crtc);
                        }
                    }
                    // After the loop: a new surface's first commit has to follow the
                    // routing reset, and the loop's `frame_submitted` would retire the
                    // frame it has just queued.
                    if std::mem::take(&mut dev.rescan_on_resume) {
                        rescan_connectors(&mut dev, data);
                    }
                }
            }
        })?;

    // 11. Register udev backend for hotplug
    let device_for_hotplug = Rc::clone(&device);
    let udev_dispatcher = Dispatcher::new(
        udev_backend,
        move |event: UdevEvent, _, data: &mut DriftWm| {
            let mut dev = device_for_hotplug.borrow_mut();
            match event {
                UdevEvent::Changed { device_id } => {
                    tracing::debug!("Udev device changed: {device_id:?}");
                    if dev.drm.is_active() {
                        rescan_connectors(&mut dev, data);
                    } else {
                        // A scan now would record a new connector but create no
                        // surface for it, and the scanner reports a connector
                        // only when its state changes: it would stay dark until
                        // replugged.
                        tracing::debug!(
                            "Display change while the session is paused; scanning connectors \
                             when it resumes"
                        );
                        dev.rescan_on_resume = true;
                    }
                }
                UdevEvent::Added { device_id: _, path } => {
                    tracing::info!("Udev device added: {path:?} (ignoring — single GPU)");
                }
                UdevEvent::Removed { device_id } => {
                    tracing::info!("Udev device removed: {device_id:?}");
                }
            }
        },
    );
    event_loop.handle().register_dispatcher(udev_dispatcher)?;

    // 12. Seed active_outputs and queue initial render
    {
        let mut dev = device.borrow_mut();
        for (&crtc, surface) in dev.surfaces.iter_mut() {
            data.active_outputs.insert(surface.output.clone());
            render_frame(data, &mut surface.compositor, &surface.output, crtc);
        }
        // 13. Notify output management clients of initial state
        let head_state =
            collect_output_state_from_surfaces(&dev.surfaces, &dev.drm, &data.disabled_outputs);
        driftwm::protocols::output_management::notify_changes::<DriftWm>(
            &mut data.output_management_state,
            head_state,
        );
    }

    Ok(UdevDevice(device))
}

/// Lights the connectors that appeared since the last scan, and an unlit one
/// whose mode list changed (a lit one keeps its mode, with a warning if the new
/// list lacks it), tears down the ones that left, then tells output-management
/// clients. Takes the device, not its `RefCell`: both callers already hold the
/// borrow, and a second would panic.
fn rescan_connectors(dev: &mut DeviceData, data: &mut DriftWm) {
    let DeviceData {
        ref mut drm_scanner,
        ref mut drm,
        ref gbm,
        ref render_formats,
        ref mut surfaces,
        ..
    } = *dev;
    if let Ok(scan_result) = drm_scanner.scan_connectors(&*drm) {
        for scan_event in scan_result {
            let modes_changed = matches!(scan_event, DrmScanEvent::Changed { .. });
            match scan_event {
                // A connector can report connected before its modes are
                // readable, so a changed mode list can be the first chance to
                // light it.
                DrmScanEvent::Connected {
                    connector,
                    crtc: Some(crtc),
                }
                | DrmScanEvent::Changed {
                    connector,
                    crtc: Some(crtc),
                } => {
                    // A disabled head keeps its SurfaceData under this CRTC.
                    // SimpleCrtcMapper reserves the CRTC for the still-connected
                    // connector, so a resident surface — enabled or not — needs
                    // no new surface here, but a disabled one has no mode in use.
                    if let Some(surface) = surfaces.get(&crtc) {
                        let mode = surface.compositor.pending_mode();
                        // An empty list has nothing to compare against. A mode marked
                        // user-defined may be one this compositor made, never in the
                        // list, so its absence there says nothing. A disabled
                        // surface is no usable surface for this comparison.
                        if !data.disabled_outputs.contains_key(&surface.output.name())
                            && modes_changed
                            && !mode.mode_type().contains(control::ModeTypeFlags::USERDEF)
                            && !connector.modes().is_empty()
                            && !connector
                                .modes()
                                .iter()
                                .any(|m| m.size() == mode.size() && m.vrefresh() == mode.vrefresh())
                        {
                            tracing::warn!(
                                "Output {}-{}: its mode list changed and does not offer the \
                                 mode in use ({}x{}@{}Hz)",
                                connector.interface().as_str(),
                                connector.interface_id(),
                                mode.size().0,
                                mode.size().1,
                                mode.vrefresh(),
                            );
                        }
                        continue;
                    }
                    tracing::info!(
                        "Hotplug: {}-{} {}",
                        connector.interface().as_str(),
                        connector.interface_id(),
                        if modes_changed {
                            "modes changed"
                        } else {
                            "connected"
                        }
                    );
                    // Placeholders are retired inside output_connected,
                    // after create_surface — the sequence is synchronous
                    // within this handler, so active_output() never
                    // observes a gap.
                    let saved = data.saved_camera_state();
                    let dh = data.display_handle.clone();
                    if let Some(sd) =
                        create_surface(drm, gbm, render_formats, &connector, crtc, &dh, data)
                    {
                        surfaces.insert(crtc, sd);
                        let new_output = surfaces[&crtc].output.clone();
                        data.output_connected(&new_output, &saved);
                        data.active_outputs.insert(new_output);
                        let surface = surfaces.get_mut(&crtc).unwrap();
                        render_frame(data, &mut surface.compositor, &surface.output, crtc);
                    }
                }
                DrmScanEvent::Disconnected {
                    crtc: Some(crtc), ..
                } => {
                    tracing::info!("Hotplug: CRTC {crtc:?} disconnected");
                    if let Some(surface) = surfaces.remove(&crtc) {
                        // A head disabled via wlr-output-management already ran
                        // the disconnect policy and retired its wl_output global.
                        // Tearing it down again would repeat the client leaves and
                        // schedule a second removal timer for a retired global.
                        let was_disabled = data
                            .disabled_outputs
                            .remove(&surface.output.name())
                            .is_some();
                        if !was_disabled {
                            // Disabled heads keep their SurfaceData, so the
                            // surface count says nothing about how many live
                            // outputs remain. Use the same derivation as
                            // disable_output: a virtual placeholder is a
                            // mapped output, and only when this unplug leaves
                            // no other mapped output do we keep one.
                            let is_last = data.space.outputs().count() <= 1;
                            teardown_output(data, surface, is_last);
                        }
                    }
                    data.frames_pending.remove(&crtc);
                    data.rejected_flip_retried.remove(&crtc);
                    data.fence_failures.remove(&crtc);
                    data.forget_lock_frame(crtc);
                    if let Some(token) = data.estimated_vblank_timers.remove(&crtc) {
                        data.loop_handle.remove(token);
                    }
                }
                _ => {}
            }
        }
    }
    // Notify output management clients after hotplug changes
    let head_state = collect_output_state_from_surfaces(surfaces, drm, &data.disabled_outputs);
    driftwm::protocols::output_management::notify_changes::<DriftWm>(
        &mut data.output_management_state,
        head_state,
    );
}

/// Quick check: does this DRM device have any connector in Connected state?
fn gpu_has_connected_displays(drm: &DrmDevice) -> bool {
    use smithay::reexports::drm::control::Device as ControlDevice;
    let Ok(res) = ControlDevice::resource_handles(drm) else {
        return false;
    };
    res.connectors().iter().any(|&handle| {
        ControlDevice::get_connector(drm, handle, true)
            .is_ok_and(|c| c.state() == connector::State::Connected)
    })
}

/// A connector's kernel routing: `Ok(None)` when unrouted, `Err` when unreadable.
struct KernelRoute {
    connector: connector::Handle,
    crtc: io::Result<Option<crtc::Handle>>,
}

fn kernel_routes(drm: &DrmDevice) -> io::Result<Vec<KernelRoute>> {
    use smithay::reexports::drm::control::Device as ControlDevice;
    let res = ControlDevice::resource_handles(drm)?;
    Ok(res
        .connectors()
        .iter()
        .map(|&connector| KernelRoute {
            connector,
            crtc: connector_crtc(drm, connector),
        })
        .collect())
}

/// A connector's atomic `CRTC_ID`. Unlike `get_connector`, reading a property
/// never makes the kernel probe a connector that reports no modes.
fn connector_crtc(
    drm: &DrmDevice,
    connector: connector::Handle,
) -> io::Result<Option<crtc::Handle>> {
    use smithay::reexports::drm::control::Device as ControlDevice;
    for (&prop, &raw) in &ControlDevice::get_properties(drm, connector)? {
        let info = ControlDevice::get_property(drm, prop)?;
        if info.name() == c"CRTC_ID" {
            if let control::property::Value::CRTC(crtc) = info.value_type().convert_value(raw) {
                return Ok(crtc);
            }
            break;
        }
    }
    Err(io::Error::other("no CRTC_ID property"))
}

fn connector_name(drm: &DrmDevice, connector: connector::Handle) -> String {
    use smithay::reexports::drm::control::Device as ControlDevice;
    match ControlDevice::get_connector(drm, connector, false) {
        Ok(info) => format!("{}-{}", info.interface().as_str(), info.interface_id()),
        Err(_) => format!("{connector:?}"),
    }
}

/// Describes each connector routed somewhere our surfaces won't leave it; empty
/// when the kernel's routing is ours or a subset of it.
fn routing_changes(
    ours: &[(connector::Handle, crtc::Handle)],
    kernel: &[KernelRoute],
    name: impl Fn(connector::Handle) -> String,
) -> Vec<String> {
    kernel
        .iter()
        .filter_map(|route| match &route.crtc {
            Err(e) => Some(format!("{} unreadable ({e})", name(route.connector))),
            Ok(None) => None,
            Ok(Some(c)) => match ours.iter().find(|(conn, _)| *conn == route.connector) {
                Some((_, x)) if x == c => None,
                Some((_, x)) => Some(format!("{} on {c:?}, ours on {x:?}", name(route.connector))),
                None => Some(format!("{} on {c:?}, not ours", name(route.connector))),
            },
        })
        .collect()
}

/// Log all connectors and their states for the selected GPU.
fn log_drm_connectors(drm: &DrmDevice) {
    use smithay::reexports::drm::control::Device as ControlDevice;
    let Ok(res) = ControlDevice::resource_handles(drm) else {
        return;
    };
    tracing::info!(
        "DRM resources: {} connectors, {} CRTCs, {} encoders",
        res.connectors().len(),
        res.crtcs().len(),
        res.encoders().len(),
    );
    for &handle in res.connectors() {
        if let Ok(info) = ControlDevice::get_connector(drm, handle, true) {
            tracing::info!(
                "  connector {}-{}: state={:?}, modes={}",
                info.interface().as_str(),
                info.interface_id(),
                info.state(),
                info.modes().len(),
            );
        }
    }
}

/// Pick the mode with the highest resolution (w*h), then highest refresh.
fn pick_max_mode(modes: &[control::Mode]) -> Option<control::Mode> {
    modes
        .iter()
        .max_by_key(|m| {
            let (w, h) = m.size();
            (w as u64 * h as u64, m.vrefresh() as u64)
        })
        .copied()
}

/// Pick the best mode for a connector: prefer MODE_TYPE_PREFERRED,
/// fall back to the highest-resolution mode.
fn pick_preferred_mode(modes: &[control::Mode]) -> Option<control::Mode> {
    if let Some(preferred) = modes
        .iter()
        .find(|m| m.mode_type().contains(control::ModeTypeFlags::PREFERRED))
    {
        return Some(*preferred);
    }
    pick_max_mode(modes)
}

/// Where a chosen mode came from. `SynthesizedCvt` modes haven't been
/// validated by the kernel yet — callers should be prepared to retry with
/// `pick_preferred_mode` if the atomic-test fails.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModeSource {
    Edid,
    SynthesizedCvt,
}

/// Select a mode based on output config, falling back to preferred.
/// For `SizeRefresh` rules that don't match any EDID-advertised mode,
/// synthesize a CVT modeline — this lets users drive CRTs above their
/// EDID-reported refresh range.
pub(crate) fn pick_mode_for_config(
    modes: &[control::Mode],
    config: &ConfigOutputMode,
    connector_name: &str,
) -> Option<(control::Mode, ModeSource)> {
    match config {
        ConfigOutputMode::Preferred => pick_preferred_mode(modes).map(|m| (m, ModeSource::Edid)),
        ConfigOutputMode::Max => pick_max_mode(modes).map(|m| (m, ModeSource::Edid)),
        ConfigOutputMode::Size(w, h) => {
            let matched = modes
                .iter()
                .filter(|m| m.size() == (*w as u16, *h as u16))
                .max_by_key(|m| m.vrefresh() as u64);
            if matched.is_none() {
                tracing::warn!("No mode matching {w}x{h}, falling back to preferred");
            }
            matched
                .copied()
                .map(|m| (m, ModeSource::Edid))
                .or_else(|| pick_preferred_mode(modes).map(|m| (m, ModeSource::Edid)))
        }
        ConfigOutputMode::SizeRefresh(w, h, hz) => {
            if let Some(m) = modes
                .iter()
                .find(|m| m.size() == (*w as u16, *h as u16) && m.vrefresh() == *hz)
            {
                return Some((*m, ModeSource::Edid));
            }
            tracing::warn!(
                "Output {connector_name}: mode {w}x{h}@{hz}Hz not in EDID, synthesizing CVT modeline"
            );
            match cvt::synth_cvt(*w as u16, *h as u16, *hz) {
                Ok(raw) => Some((control::Mode::from(raw), ModeSource::SynthesizedCvt)),
                Err(e) => {
                    tracing::error!(
                        "Output {connector_name}: CVT synthesis failed ({e}), falling back to preferred"
                    );
                    pick_preferred_mode(modes).map(|m| (m, ModeSource::Edid))
                }
            }
        }
    }
}

/// Resolve a queued `ModeIntent` to a concrete `control::Mode` for the given
/// connector. `Custom` first looks for an exact EDID match; only synthesizes
/// CVT if nothing matches.
fn resolve_pending_mode(
    intent: &crate::state::ModeIntent,
    connector: &connector::Info,
    connector_name: &str,
) -> Option<control::Mode> {
    match intent {
        crate::state::ModeIntent::EdidIndex(idx) => connector.modes().get(*idx).copied(),
        crate::state::ModeIntent::Custom { w, h, refresh_mhz } => {
            let hz = (*refresh_mhz / 1000) as u32;
            if let Some(m) = connector
                .modes()
                .iter()
                .find(|m| m.size() == (*w as u16, *h as u16) && m.vrefresh() == hz)
            {
                return Some(*m);
            }
            match cvt::synth_cvt(*w as u16, *h as u16, hz) {
                Ok(raw) => Some(control::Mode::from(raw)),
                Err(e) => {
                    tracing::error!(
                        "Output {connector_name}: CVT synthesis failed ({e}) for {w}x{h}@{hz}Hz"
                    );
                    None
                }
            }
        }
        crate::state::ModeIntent::Preferred => pick_preferred_mode(connector.modes()),
        crate::state::ModeIntent::Max => pick_max_mode(connector.modes()),
    }
}

#[allow(clippy::too_many_arguments)]
fn create_surface(
    drm: &mut DrmDevice,
    gbm: &GbmDevice<DrmDeviceFd>,
    render_formats: &[Format],
    connector: &connector::Info,
    crtc: crtc::Handle,
    dh: &smithay::reexports::wayland_server::DisplayHandle,
    state: &mut DriftWm,
) -> Option<SurfaceData> {
    let connector_name = format!(
        "{}-{}",
        connector.interface().as_str(),
        connector.interface_id()
    );

    let output_cfg = state.config.output_config(&connector_name);

    let config_mode = output_cfg
        .map(|c| &c.mode)
        .unwrap_or(&ConfigOutputMode::Preferred);
    let Some((mode, mode_source)) =
        pick_mode_for_config(connector.modes(), config_mode, &connector_name)
    else {
        tracing::warn!("Output {connector_name}: reports no modes");
        return None;
    };
    tracing::info!(
        "Output {connector_name}: mode {}x{}@{}Hz ({:?})",
        mode.size().0,
        mode.size().1,
        mode.vrefresh(),
        mode_source,
    );

    let (drm_surface, mode) = match drm.create_surface(crtc, mode, &[connector.handle()]) {
        Ok(s) => (s, mode),
        Err(e) if mode_source == ModeSource::SynthesizedCvt => {
            tracing::error!(
                "Output {connector_name}: synthesized CVT mode rejected by kernel ({e}), falling back to preferred"
            );
            let Some(fallback) = pick_preferred_mode(connector.modes()) else {
                tracing::warn!("Output {connector_name}: reports no modes to fall back to");
                return None;
            };
            match drm.create_surface(crtc, fallback, &[connector.handle()]) {
                Ok(s) => (s, fallback),
                Err(e2) => {
                    tracing::error!("FAILED: drm.create_surface (preferred fallback): {e2}");
                    return None;
                }
            }
        }
        Err(e) => {
            tracing::error!("FAILED: drm.create_surface: {e}");
            return None;
        }
    };

    let (phys_w, phys_h) = connector.size().unwrap_or((0, 0));
    let edid = smithay_drm_extras::display_info::for_connector(drm, connector.handle());
    let make = edid
        .as_ref()
        .and_then(|i| i.make())
        .unwrap_or_else(|| "Unknown".to_string());
    let model = edid
        .as_ref()
        .and_then(|i| i.model())
        .unwrap_or_else(|| connector_name.clone());
    let serial_number = edid.as_ref().and_then(|i| i.serial()).unwrap_or_default();
    let output = Output::new(
        connector_name.clone(),
        PhysicalProperties {
            size: (phys_w as i32, phys_h as i32).into(),
            subpixel: convert_subpixel(connector.subpixel()),
            make: make.clone(),
            model: model.clone(),
            serial_number: serial_number.clone(),
        },
    );

    let output_mode = Mode {
        size: (mode.size().0 as i32, mode.size().1 as i32).into(),
        refresh: (mode.vrefresh() * 1000) as i32,
    };
    let scale_val = output_cfg.and_then(|c| c.scale).unwrap_or_else(|| {
        tracing::info!(
            "No [[outputs]] entry for '{}' — defaulting to scale 1.0. \
                 Add an [[outputs]] section to config.toml to set a custom scale.",
            connector_name,
        );
        1.0
    });
    let scale = smithay::output::Scale::Fractional(scale_val);
    let transform = output_cfg
        .and_then(|c| c.transform)
        .unwrap_or(Transform::Normal);
    // Mode/scale/transform are set here; the layout position and per-output
    // viewport state are owned by DriftWm::output_connected, called after this
    // returns.
    output.change_current_state(Some(output_mode), Some(transform), Some(scale), None);
    output.set_preferred(output_mode);

    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let compositor = match DrmCompositor::new(
        &output,
        drm_surface,
        None,
        allocator.clone(),
        GbmFramebufferExporter::new(gbm.clone(), None.into()),
        SUPPORTED_COLOR_FORMATS.iter().copied(),
        render_formats.iter().copied(),
        drm.cursor_size(),
        Some(gbm.clone()),
    ) {
        Ok(c) => c,
        Err(e) => {
            // DrmCompositor::new consumes the surface on error — recreate it.
            // Retry with Modifier::Invalid (implicit) only, which is the most
            // compatible option (lets the driver pick the layout).
            tracing::warn!("DrmCompositor failed ({e:?}), retrying with implicit modifier");

            let fallback_surface = match drm.create_surface(crtc, mode, &[connector.handle()]) {
                Ok(s) => s,
                Err(e2) => {
                    tracing::error!("Failed to recreate DRM surface: {e2}");
                    return None;
                }
            };
            let fallback_formats: Vec<Format> = render_formats
                .iter()
                .copied()
                .filter(|f| f.modifier == Modifier::Invalid)
                .collect();

            match DrmCompositor::new(
                &output,
                fallback_surface,
                None,
                allocator,
                GbmFramebufferExporter::new(gbm.clone(), None.into()),
                SUPPORTED_COLOR_FORMATS.iter().copied(),
                fallback_formats,
                drm.cursor_size(),
                Some(gbm.clone()),
            ) {
                Ok(c) => c,
                Err(e2) => {
                    tracing::error!("DrmCompositor failed even with implicit modifier: {e2:?}");
                    return None;
                }
            }
        }
    };

    let gamma_props = GammaProps::new(drm, crtc);
    if gamma_props.is_none() {
        tracing::info!(
            "GAMMA_LUT atomic property unavailable on CRTC {crtc:?} — falling back to legacy \
             drmModeCrtcSetGamma ioctl. Driver may not expose GAMMA_LUT/GAMMA_LUT_SIZE properties."
        );
    }

    // Created only after every fallible step: a late failure returns no
    // `SurfaceData`, so no teardown would ever disable the global, and clients
    // would see a phantom monitor until restart, one more per retry scan.
    let global = output.create_global::<DriftWm>(dh);
    state.output_globals.insert(output.name(), global.clone());
    let mut surface = SurfaceData {
        compositor,
        output,
        connector: connector.handle(),
        make,
        model,
        serial_number,
        global,
        gamma_props,
        pending_gamma_change: None,
    };
    // A CRTC keeps the ramp of the monitor that used it last, which would tint
    // this one until a gamma client sets its own. A CRTC with no LUT has nothing
    // to reset, and the helper would warn about it.
    use smithay::reexports::drm::control::Device as _;
    let has_lut = surface.gamma_props.is_some()
        || drm.get_crtc(crtc).is_ok_and(|info| info.gamma_length() > 0);
    if has_lut && apply_gamma(&mut surface, drm, crtc, None).is_none() {
        tracing::debug!("Output {connector_name}: could not reset gamma");
    }
    Some(surface)
}

/// Drop everything bound to a disconnected output.
///
/// The backend-independent policy (client leaves, capture/grab/fullscreen
/// cleanup, placeholder-vs-drop split) lives in [`DriftWm::output_disconnected`].
/// Here we own the two udev-side pieces: the `wl_output` global teardown, run
/// *after* the policy so every client-facing leave is sent while the global is
/// still valid, and the `active_outputs` removal, symmetric with its insert.
fn teardown_output(data: &mut DriftWm, surface: SurfaceData, is_last: bool) {
    let SurfaceData { output, global, .. } = surface;

    data.output_disconnected(&output, is_last);
    if let Some(g) = data.output_globals.remove(&output.name()) {
        data.remove_output_global(g);
    } else {
        data.remove_output_global(global);
    }
    data.active_outputs.remove(&output);
}

/// How long to wait on a render fence that has been coming back normally.
///
/// Sits well above even a pathological composite (4K, blurred, full-output
/// redraw, several monitors in one pass): tripping this on a merely slow frame
/// would trade a stall for a corrupt one. It bounds each signal-free interval
/// rather than the call — Mesa's native-fence path ends in libsync's
/// `sync_wait`, which restarts `poll` with the full timeout on every `EINTR`.
const FENCE_WAIT_BUDGET: Duration = Duration::from_secs(2);

/// Budget after a single miss. Still far above any real frame: one miss is as
/// easily a GPU climbing out of a power state or a kernel-recovered hang as a
/// wedge, and dropping straight to [`FENCE_WAIT_WEDGED`] would let a legitimate
/// 60ms frame hold the output in the wedged tier from then on.
const FENCE_WAIT_SUSPECT: Duration = Duration::from_millis(250);

/// Budget once a fence has missed twice running. The "might just be slow"
/// reading is spent by then, and the loop is rendering every output serially —
/// at the full budget a wedged GPU leaves under a percent of the loop for the VT
/// switch this bound exists to permit.
const FENCE_WAIT_WEDGED: Duration = Duration::from_millis(50);

/// How often a wait in the wedged tier is taken at [`FENCE_WAIT_SUSPECT`]
/// instead. Every wait in that tier misses by construction once the GPU is
/// merely slower than its budget, so without a periodically longer one an output
/// that came back as slow-but-working would flip early forever.
const FENCE_REPROBE_INTERVAL: u32 = 8;

/// A fence kind the budget can't be applied to has been seen. Unlike the
/// per-CRTC failure counts this is a property of the build, not of a GPU, so one
/// report for the process is all it can ever be worth.
static UNKNOWN_FENCE_SEEN: Once = Once::new();

/// Wait for the GPU to finish the frame, but never indefinitely.
///
/// `SyncPoint::wait` is `eglClientWaitSync` with `EGL_FOREVER` on the
/// compositor's only thread, so a fence that never signals takes the event loop
/// with it — input, Wayland dispatch, and the session notifier a VT switch needs
/// — leaving a reboot as the only way out.
///
/// Giving up does not make the frame correct. This path runs precisely where KMS
/// can't be gated on the fence, so a flip that goes out early can show a partial
/// frame; that is the artifact `wait_for_frame_completion` exists to suppress.
/// The trade is a rare corrupt frame against a session that has to be
/// power-cycled.
///
/// Only bounds the wait it can see: when the renderer can't export a fence at
/// all, smithay falls back to `glFinish` inside `render_frame`, which has
/// already returned by the time this runs.
fn wait_for_fence(data: &mut DriftWm, crtc: crtc::Handle, sync: &SyncPoint, output: &Output) {
    let Some(fence) = sync.get::<EGLFence>() else {
        // A sync point with no fence waits on nothing, but one holding a kind we
        // can't downcast to still has to be awaited: skipping it would tear with
        // nothing in the log to say why. Unreachable with the pinned smithay —
        // the swapchain's fence comes from the GLES renderer, which produces an
        // EGL fence or none — so this only fires after a bump.
        if sync.contains_fence() {
            UNKNOWN_FENCE_SEEN.call_once(|| {
                tracing::warn!(
                    "render fence on {} is not an EGL fence — waiting on it unbounded, which \
                     a wedged GPU can turn into a session that needs a power cycle",
                    output.name()
                );
            });
            let _ = sync.wait();
        }
        return;
    };
    let failures = data.fence_failures.get(&crtc).copied().unwrap_or(0);
    let budget = match failures {
        0 => FENCE_WAIT_BUDGET,
        n if n == 1 || n % FENCE_REPROBE_INTERVAL == 0 => FENCE_WAIT_SUSPECT,
        _ => FENCE_WAIT_WEDGED,
    };
    // Deliberately no retry on `Err`: EGL has no interrupted status, so this
    // fails only on a real EGL error, and a retry loop would hand back the whole
    // budget on every pass — the unbounded wait this exists to remove.
    let failed = match fence.client_wait(Some(budget), true) {
        Ok(true) => false,
        Ok(false) => {
            report_fence_failure(
                output,
                &format!("still unsignalled after {budget:?}"),
                failures == 0,
            );
            true
        }
        Err(err) => {
            report_fence_failure(output, &format!("wait failed: {err}"), failures == 0);
            true
        }
    };
    if failed {
        data.fence_failures.insert(crtc, failures + 1);
    } else {
        data.fence_failures.remove(&crtc);
    }
}

/// Warn on the frame a fence starts failing, then stay quiet until it recovers.
/// The condition persists while the GPU is wedged and the subscriber writes
/// synchronously on this thread, so warning per frame would itself cost frames.
fn report_fence_failure(output: &Output, what: &str, first: bool) {
    if !first {
        tracing::debug!("render fence on {}: {what}", output.name());
        return;
    }
    tracing::warn!(
        "render fence on {}: {what}. Flipping without it — the GPU is not \
         completing work, so expect missing or corrupt frames.",
        output.name()
    );
}

/// Render a single frame and queue it to the DRM compositor.
fn render_frame(
    data: &mut DriftWm,
    compositor: &mut GbmDrmCompositor,
    output: &Output,
    crtc: crtc::Handle,
) {
    #[cfg(feature = "profile-with-tracy")]
    let _span = tracy_client::span!("udev::render_frame");

    #[cfg(feature = "profile-with-tracy")]
    {
        static COMMITS_PLOT: std::sync::OnceLock<tracy_client::PlotName> =
            std::sync::OnceLock::new();
        let commits = COMMITS_PLOT
            .get_or_init(|| tracy_client::PlotName::new_leak("frame.commits".to_string()));
        if let Some(client) = tracy_client::Client::running() {
            client.plot(*commits, data.commits_since_render as f64);
        }
    }
    data.commits_since_render = 0;

    // Single chokepoint for queue_frame: smithay treats a queue after clear()
    // as a DPMS re-enable, so a disabled head must never reach it even if a
    // VBlank or a resume path calls this out of order.
    if data.disabled_outputs.contains_key(&output.name()) {
        data.redraws_needed.remove(output);
        return;
    }
    data.redraws_needed.remove(output);

    // Flush Wayland clients
    data.display_handle.flush_clients().ok();

    let (camera_moved, zoom_changed, bg_animated) =
        crate::render::prepare_background_frame(data, output, std::time::Instant::now());

    // Force full redraw when viewport shifts — DrmCompositor's damage tracker
    // doesn't know all elements moved, so without this we get partial-update artifacts.
    if camera_moved || zoom_changed {
        compositor.reset_buffer_ages();
    }

    // Force full redraw when animated background is visible through transparent windows.
    // smithay's buffer-age optimisation skips recompositing windows whose surface content
    // didn't change — but transparent windows show the background through them, so when
    // the background shader advances a frame the stale composited result is reused and
    // the background appears "frozen" inside those windows.
    // Fix: reset buffer ages so every pixel is redrawn from scratch this frame.
    // Only on frames where the animation actually advanced — between capped
    // ticks the composited result is intentionally reused.
    if bg_animated && !data.session_lock.renders_lock_frame() {
        let focused = data.focus_root_window();
        let has_transparent = data
            .stage
            .windows()
            .filter_map(|w| w.client())
            .any(|w| data.effective_opacity_of(w, focused.as_ref()) < 1.0);
        if has_transparent {
            compositor.reset_buffer_ages();
        }
    }

    // Take renderer out to split borrow from state
    let mut backend = data.backend.take().unwrap();
    let renderer = backend.renderer();

    // Build cursor + compose frame
    let cursor_alpha = if data.active_output().as_ref() == Some(output) {
        1.0
    } else if data.is_output_fullscreen(output)
        || data.is_fullscreen()
        || data.session_lock.is_locked()
    {
        // The ghost cursor shows where the pointer sits on the shared canvas,
        // which only applies between canvas viewports. A fullscreen output is
        // not one — don't ghost the pointer onto a fullscreen output's window,
        // nor project a fullscreen output's pointer onto other monitors. Nor is
        // a locked one: the pointer's location is then screen-space on the
        // active output alone, and means nothing on any other.
        0.0
    } else {
        data.config.inactive_cursor_opacity as f32
    };
    #[cfg(feature = "profile-with-tracy")]
    let _cursor_span = tracy_client::span!("udev::build_cursor_elements");
    // The cursor tracks the live camera, not `world_view` — see its doc for why
    // the two can differ during a fullscreen entry.
    let (cursor_camera, cursor_zoom) = {
        let os = crate::state::output_state(output);
        (os.camera, os.zoom)
    };
    let cursor_elements = crate::render::build_cursor_elements(
        data,
        renderer,
        output,
        cursor_camera,
        cursor_zoom,
        output.current_scale().fractional_scale(),
        cursor_alpha,
    );
    #[cfg(feature = "profile-with-tracy")]
    drop(_cursor_span);
    // Read the same predicate `compose_frame` is about to branch on, so the
    // bookkeeping below can never disagree with what was actually painted.
    let lock_frame = data.session_lock.renders_lock_frame();
    let renderer = backend.renderer();
    let elements = crate::render::compose_frame(data, renderer, output, cursor_elements);

    // Overlay planes are left off — they cause hard-to-diagnose flicker on some
    // hardware. disable_hardware_cursor composites the cursor into the frame instead
    // of using the KMS cursor plane: a workaround for NVIDIA, where a system-memory
    // cursor buffer can't be scanned out (stutter/tearing), while keeping direct
    // scanout for fullscreen apps.
    //
    // Also skip cursor plane scanout when the cursor is dimmed: smithay's cursor plane
    // cache is keyed by element id + commit and ignores alpha, so a 1.0 → <1.0 change
    // reuses the previously-drawn opaque buffer. GPU compositing reapplies alpha.
    let mut frame_flags = FrameFlags::empty();
    if !data.config.backend.disable_direct_scanout {
        frame_flags |= FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY;
    }
    if cursor_alpha >= 1.0 && !data.config.backend.disable_hardware_cursor {
        frame_flags |= FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
    }

    // Render via DRM compositor (latency-sensitive — do first)
    let renderer = backend.renderer();
    #[cfg(feature = "profile-with-tracy")]
    let _composite_span = tracy_client::span!("udev::compositor_render_frame");
    let render_result = compositor.render_frame::<_, OutputRenderElements>(
        renderer,
        &elements,
        [0.0f32, 0.0, 0.0, 1.0],
        frame_flags,
    );
    #[cfg(feature = "profile-with-tracy")]
    drop(_composite_span);

    // CPU-wait on the GPU fence when KMS can't gate the flip on it
    // (typical on NVIDIA — EGL fence isn't exportable as IN_FENCE_FD).
    // Config flag forces the wait even when smithay says it's not needed.
    if let Ok(ref rr) = render_result
        && (rr.needs_sync() || data.config.backend.wait_for_frame_completion)
        && let PrimaryPlaneElement::Swapchain(ref element) = rr.primary_element
    {
        // `has_fence` distinguishes a real wait from the fenceless case, which
        // reports needs_sync but blocks on nothing — without it a smoke test
        // reads a permanent no-op as "the path is exercised".
        tracing::debug!(
            "Fence wait: needs_sync={}, force={}, has_fence={}",
            rr.needs_sync(),
            data.config.backend.wait_for_frame_completion,
            element.sync.contains_fence(),
        );
        wait_for_fence(data, crtc, &element.sync, output);
    }

    match render_result {
        Ok(render_result) => {
            crate::render::update_primary_scanout_output(data, output, &render_result.states);
            let feedback =
                crate::render::take_presentation_feedback(data, output, &render_result.states);
            let queue_result = {
                #[cfg(feature = "profile-with-tracy")]
                let _span = tracy_client::span!("udev::queue_frame");
                compositor.queue_frame(feedback)
            };
            match queue_result {
                Ok(()) => {
                    data.frames_pending.insert(crtc);
                    data.rejected_flip_retried.remove(&crtc);
                    if lock_frame {
                        data.lock_frame_queued.insert(crtc);
                    } else {
                        data.lock_frame_queued.remove(&crtc);
                    }
                }
                Err(FrameError::EmptyFrame) => {
                    // No page flip - no real VBlank to wake us. Always arm the
                    // estimated timer so the render gate paces re-renders to the refresh
                    // period; otherwise a dirty-but-unchanged output spins render_frame.
                    //
                    // Nothing was queued, so whatever is scanned out stays — and
                    // if that was already a lock frame, this output owes nothing
                    // more. Load-bearing, not belt-and-braces: an output with no
                    // lock surface of its own paints black in both lock states,
                    // so the redraw that seeds the wait produces no damage, no
                    // flip and therefore no VBlank, ever. Reading
                    // `lock_frame_on_screen` is only sound because the render
                    // gate keeps `render_frame` out of the in-flight window, so
                    // smithay's `pending_frame` is `None` at every reachable
                    // `EmptyFrame` — an invariant of the gate, not of
                    // `EmptyFrame`, and it stops holding if triple-buffering
                    // relaxes the gate.
                    if lock_frame && data.lock_frame_on_screen.contains(&crtc) {
                        data.stop_awaiting_lock_frame(output);
                    }
                    queue_estimated_vblank_timer(data, output, crtc);
                }
                Err(e) => {
                    tracing::warn!("Failed to queue frame: {e:?}");
                    if flip_rejected(&e) {
                        // Smithay advanced its damage and buffer ages before the
                        // commit failed and nothing rewinds them, so this frame's
                        // damage is lost unless the next one repaints everything.
                        //
                        // The result still holds the failed swapchain slot, and a
                        // held slot is evicted rather than reset to age 0, which
                        // would allocate a new buffer on every failure.
                        drop(render_result);
                        compositor.reset_buffer_ages();
                        if data.rejected_flip_retried.insert(crtc) {
                            data.redraws_needed.insert(output.clone());
                        }
                    }
                    retry_dropped_lock_frame(data, output);
                    queue_estimated_vblank_timer(data, output, crtc);
                }
            }
        }
        Err(e) => {
            tracing::warn!("Render frame error: {e:?}");
            retry_dropped_lock_frame(data, output);
            queue_estimated_vblank_timer(data, output, crtc);
        }
    }

    // Fulfill capture requests after main render
    #[cfg(feature = "profile-with-tracy")]
    let _captures_span = tracy_client::span!("udev::captures");
    let renderer = backend.renderer();
    crate::render::render_screencopy(data, renderer, output, &elements);

    let renderer = backend.renderer();
    crate::render::render_capture_frames(data, renderer, output, &elements);

    let renderer = backend.renderer();
    crate::render::render_toplevel_captures(data, renderer);
    #[cfg(feature = "profile-with-tracy")]
    drop(_captures_span);

    // Put backend back
    data.backend = Some(backend);

    // Record camera+zoom for next-frame change detection
    {
        let (camera, zoom) = data.world_view(output);
        let mut os = crate::state::output_state(output);
        os.last_rendered_camera = camera;
        os.last_rendered_zoom = zoom;
    }
    data.write_state_file_if_dirty();

    // Post-render
    #[cfg(feature = "profile-with-tracy")]
    let _post_span = tracy_client::span!("udev::post_render");
    crate::render::post_render(data, output);
    data.display_handle.flush_clients().ok();
    #[cfg(feature = "profile-with-tracy")]
    drop(_post_span);

    #[cfg(feature = "profile-with-tracy")]
    {
        drop(_span);
        tracy_client::Client::running().map(|c| c.frame_mark());
    }
}

/// Forward a page-flip's timing to all clients waiting on `wp_presentation`.
/// `meta` carries the kernel timestamp + sequence; if it's missing (rare on
/// some drivers) we discard rather than fabricate, per protocol guidance.
fn deliver_presentation(
    feedback: &mut smithay::desktop::utils::OutputPresentationFeedback,
    output: &Output,
    meta: Option<&smithay::backend::drm::DrmEventMetadata>,
) {
    use smithay::backend::drm::DrmEventTime as DrmTime;
    use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
    use smithay::wayland::presentation::Refresh;

    let Some(meta) = meta else {
        feedback.discarded();
        return;
    };

    let refresh_picos = output
        .current_mode()
        .map(|m| (1_000_000_000_000u64 / (m.refresh.max(1) as u64)) as u32)
        .unwrap_or(0);
    let refresh = Refresh::Fixed(Duration::from_nanos(refresh_picos as u64));

    let flags = wp_presentation_feedback::Kind::Vsync
        | wp_presentation_feedback::Kind::HwClock
        | wp_presentation_feedback::Kind::HwCompletion;

    match meta.time {
        DrmTime::Monotonic(time) => {
            feedback.presented::<_, smithay::utils::Monotonic>(
                time,
                refresh,
                meta.sequence as u64,
                flags,
            );
        }
        DrmTime::Realtime(_) => {
            // We advertised CLOCK_MONOTONIC; a realtime stamp from the kernel
            // can't be reported safely against that clock id.
            feedback.discarded();
        }
    }
}

/// A frame that never reached the screen leaves `redraws_needed` already drained
/// (`render_frame` removes the entry before compositing), so nothing retries it.
/// While the output still owes a lock frame that would stall the confirmation to
/// the timeout — re-arm it so the post-dispatch `render_if_needed` in `main`
/// composites again (the estimated-VBlank timer only supplies the wake-up; its
/// callback does nothing but drop its own token). Scoped to the awaiting case;
/// outside it only a rejected flip is retried, once per CRTC until a flip lands.
fn retry_dropped_lock_frame(data: &mut DriftWm, output: &Output) {
    if data.is_awaiting_lock_frame(output) {
        data.redraws_needed.insert(output.clone());
    }
}

fn is_einval(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::InvalidInput
}

/// The kernel refused the commit itself. On the flip path EACCES and EBUSY stay out:
/// they happen on session changes. The commit path's failed test has no errno to tell
/// them apart, so any failure there counts; the one-retry bound keeps that harmless.
fn flip_rejected<A, B, F>(e: &FrameError<A, B, F>) -> bool
where
    A: std::error::Error + Send + Sync + 'static,
    B: std::error::Error + Send + Sync + 'static,
    F: std::error::Error + Send + Sync + 'static,
{
    match e {
        FrameError::DrmError(DrmError::TestFailed(_)) => true,
        FrameError::DrmError(DrmError::Access(a)) => is_einval(&a.source),
        _ => false,
    }
}

/// Wake the VBlank-driven loop at ~one refresh period when queue_frame returned
/// EmptyFrame, so ongoing animations keep ticking. Idempotent per CRTC.
fn queue_estimated_vblank_timer(data: &mut DriftWm, output: &Output, crtc: crtc::Handle) {
    if data.estimated_vblank_timers.contains_key(&crtc) {
        return;
    }
    let timer = Timer::from_duration(crate::state::output_refresh_interval(output));
    match data
        .loop_handle
        .insert_source(timer, move |_, _, data: &mut DriftWm| {
            data.estimated_vblank_timers.remove(&crtc);
            TimeoutAction::Drop
        }) {
        Ok(tok) => {
            data.estimated_vblank_timers.insert(crtc, tok);
        }
        Err(e) => tracing::warn!("Failed to insert estimated VBlank timer: {e:?}"),
    }
}

use driftwm::protocols::output_management::{ModeInfo, OutputHeadState};

/// Apply the ready entries of `data.pending_mode_changes` via
/// `DrmCompositor::use_mode`; intents for disabled heads stay queued for the
/// drain after re-enable. Safe with a page flip in flight: `use_mode` only
/// validates (TEST_ONLY commit) and stages the mode; the real modeset lands
/// with the next frame commit.
fn apply_pending_mode_changes(
    drm: &DrmDevice,
    surfaces: &mut HashMap<crtc::Handle, SurfaceData>,
    data: &mut DriftWm,
) {
    use smithay::reexports::drm::control::Device as ControlDevice;

    // A disabled head stays in `surfaces` but has no scanout, so its intent
    // waits: config reload queues intents by name without knowing which heads
    // are off. Re-enable forces a frame, and the next drain applies it. Remove
    // only the entries this pass actually handles.
    let ready: Vec<String> = data
        .pending_mode_changes
        .keys()
        .filter(|name| !data.disabled_outputs.contains_key(name.as_str()))
        .cloned()
        .collect();
    for name in ready {
        let intent = data.pending_mode_changes.remove(&name).unwrap();
        let Some((_, surface)) = surfaces.iter_mut().find(|(_, s)| s.output.name() == name) else {
            tracing::warn!("Mode change for '{name}' dropped: output no longer present");
            continue;
        };

        let connector = match ControlDevice::get_connector(drm, surface.connector, false) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("Mode change for '{name}': get_connector failed: {e}");
                continue;
            }
        };

        let Some(mode) = resolve_pending_mode(&intent, &connector, &name) else {
            tracing::error!("Mode change for '{name}': could not resolve intent {intent:?}");
            continue;
        };

        let new_smithay_mode = Mode {
            size: (mode.size().0 as i32, mode.size().1 as i32).into(),
            refresh: (mode.vrefresh() * 1000) as i32,
        };

        // Config reload queues Preferred/Max on every reload, so skip the
        // modeset when it resolves to the mode already in use. Scoped to those
        // rule-derived intents: reload already change-detects Size/SizeRefresh,
        // and explicit EdidIndex/Custom requests are one-shot user actions
        // worth honoring even when nominally identical to the current mode.
        if matches!(
            intent,
            crate::state::ModeIntent::Preferred | crate::state::ModeIntent::Max
        ) && surface.output.current_mode() == Some(new_smithay_mode)
        {
            tracing::debug!("Mode change for '{name}': already at requested mode, skipping");
            continue;
        }

        match surface.compositor.use_mode(mode) {
            Ok(_) => {
                surface
                    .output
                    .change_current_state(Some(new_smithay_mode), None, None, None);
                surface.output.set_preferred(new_smithay_mode);
                // Re-anchor layer surfaces (waybar/mako/swaync) to the new
                // output dimensions. Without this they keep their old
                // geometry until the client re-anchors itself.
                {
                    let mut map = smithay::desktop::layer_map_for_output(&surface.output);
                    map.arrange();
                }
                // Resize fullscreen window (if any) to the new viewport.
                let new_size = crate::state::output_logical_size(&surface.output);
                data.resize_fullscreen_for_output(&surface.output, new_size);
                data.render.remove_output(&name);
                data.redraws_needed.insert(surface.output.clone());
                data.output_config_dirty = true;
                tracing::info!(
                    "Mode change applied to '{name}': {}x{}@{}Hz",
                    mode.size().0,
                    mode.size().1,
                    mode.vrefresh(),
                );
            }
            Err(e) => {
                tracing::error!("Mode change rejected by kernel for '{name}': {e:?}");
                // Re-broadcast so clients see the state didn't actually move.
                data.output_config_dirty = true;
            }
        }
    }
}

fn collect_output_state_from_surfaces(
    surfaces: &HashMap<crtc::Handle, SurfaceData>,
    drm: &DrmDevice,
    disabled: &HashMap<String, Output>,
) -> HashMap<String, OutputHeadState> {
    use smithay::reexports::drm::control::Device as ControlDevice;
    let mut result = HashMap::new();
    for surface in surfaces.values() {
        let output = &surface.output;
        let name = output.name();
        let is_enabled = !disabled.contains_key(&name);
        let mode = output.current_mode().unwrap();
        let transform = output.current_transform();
        let scale = output.current_scale().fractional_scale();
        let layout_pos = crate::state::output_state(output).layout_position;

        let mut modes: Vec<ModeInfo> =
            match ControlDevice::get_connector(drm, surface.connector, false) {
                Ok(info) => info
                    .modes()
                    .iter()
                    .map(|m| ModeInfo {
                        width: m.size().0 as i32,
                        height: m.size().1 as i32,
                        refresh: (m.vrefresh() as i32) * 1000,
                        preferred: m.mode_type().contains(control::ModeTypeFlags::PREFERRED),
                    })
                    .collect(),
                Err(_) => vec![],
            };

        // If the active mode is a CVT-synthesized one (not in the EDID list),
        // append it so `wlr-randr` can show it as current. Without this the
        // user runs `wlr-randr --custom-mode ...`, sees the display change,
        // and then sees the old mode list with nothing marked current — looks
        // broken.
        let current_mode_index = if is_enabled {
            let mut idx = modes.iter().position(|m| {
                m.width == mode.size.w && m.height == mode.size.h && m.refresh == mode.refresh
            });
            if idx.is_none() {
                modes.push(ModeInfo {
                    width: mode.size.w,
                    height: mode.size.h,
                    refresh: mode.refresh,
                    preferred: false,
                });
                idx = Some(modes.len() - 1);
            }
            idx
        } else {
            None
        };

        let phys = output.physical_properties().size;
        result.insert(
            name.clone(),
            OutputHeadState {
                name,
                description: format!("{} {} ({})", surface.make, surface.model, output.name()),
                make: surface.make.clone(),
                model: surface.model.clone(),
                serial_number: surface.serial_number.clone(),
                physical_size: (phys.w, phys.h),
                modes,
                enabled: is_enabled,
                current_mode_index,
                position: (layout_pos.x, layout_pos.y),
                transform,
                scale,
            },
        );
    }
    result
}

fn convert_subpixel(sp: connector::SubPixel) -> Subpixel {
    match sp {
        connector::SubPixel::Unknown => Subpixel::Unknown,
        connector::SubPixel::HorizontalRgb => Subpixel::HorizontalRgb,
        connector::SubPixel::HorizontalBgr => Subpixel::HorizontalBgr,
        connector::SubPixel::VerticalRgb => Subpixel::VerticalRgb,
        connector::SubPixel::VerticalBgr => Subpixel::VerticalBgr,
        connector::SubPixel::None => Subpixel::None,
        _ => Subpixel::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::generic::Generic;
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::io::Write;
    use std::num::NonZeroU32;
    use std::os::unix::net::UnixStream;

    #[test]
    fn only_einval_is_einval() {
        let errno = io::Error::from_raw_os_error;
        assert!(is_einval(&errno(libc::EINVAL)));
        assert!(!is_einval(&errno(libc::EACCES)));
        assert!(!is_einval(&errno(libc::EBUSY)));
    }

    #[test]
    fn a_failed_test_commit_is_a_rejection_but_an_empty_frame_or_paused_device_is_not() {
        let rejected = flip_rejected::<io::Error, io::Error, io::Error>;
        let crtc = crtc::Handle::from(NonZeroU32::new(1).unwrap());

        assert!(rejected(&FrameError::DrmError(DrmError::TestFailed(crtc))));
        assert!(!rejected(&FrameError::EmptyFrame));
        assert!(!rejected(&FrameError::DrmError(DrmError::DeviceInactive)));
    }

    fn conn(n: u32) -> connector::Handle {
        connector::Handle::from(NonZeroU32::new(n).unwrap())
    }

    fn crtc_h(n: u32) -> crtc::Handle {
        crtc::Handle::from(NonZeroU32::new(n).unwrap())
    }

    fn route(connector: u32, crtc: Option<u32>) -> KernelRoute {
        KernelRoute {
            connector: conn(connector),
            crtc: Ok(crtc.map(crtc_h)),
        }
    }

    fn ours_ab() -> Vec<(connector::Handle, crtc::Handle)> {
        vec![(conn(1), crtc_h(1)), (conn(2), crtc_h(2))]
    }

    fn should_reset(ours: &[(connector::Handle, crtc::Handle)], kernel: &[KernelRoute]) -> bool {
        !routing_changes(ours, kernel, |c| format!("{c:?}")).is_empty()
    }

    #[test]
    fn an_identical_routing_needs_no_reset() {
        let kernel = [route(1, Some(1)), route(2, Some(2))];
        assert!(!should_reset(&ours_ab(), &kernel));
    }

    #[test]
    fn a_swapped_routing_needs_a_reset() {
        let kernel = [route(1, Some(2)), route(2, Some(1))];
        assert!(should_reset(&ours_ab(), &kernel));
    }

    #[test]
    fn an_output_moved_to_a_third_crtc_needs_a_reset() {
        let kernel = [route(1, Some(3)), route(2, Some(2))];
        assert!(should_reset(&ours_ab(), &kernel));
    }

    #[test]
    fn two_connectors_cloned_on_one_crtc_need_a_reset() {
        let kernel = [route(1, Some(1)), route(2, Some(1))];
        assert!(should_reset(&ours_ab(), &kernel));
    }

    #[test]
    fn a_routed_connector_we_do_not_drive_resets() {
        let kernel = [route(1, Some(1)), route(2, Some(2)), route(3, Some(3))];
        assert!(should_reset(&ours_ab(), &kernel));
    }

    #[test]
    fn an_all_unrouted_kernel_needs_no_reset() {
        let kernel = [route(1, None), route(2, None), route(3, None)];
        assert!(!should_reset(&ours_ab(), &kernel));
    }

    #[test]
    fn a_kernel_routing_that_is_a_subset_of_ours_needs_no_reset() {
        let kernel = [route(1, Some(1)), route(2, None)];
        assert!(!should_reset(&ours_ab(), &kernel));
    }

    #[test]
    fn without_surfaces_any_routed_connector_needs_a_reset() {
        assert!(should_reset(&[], &[route(1, Some(1))]));
    }

    #[test]
    fn without_surfaces_an_unrouted_kernel_needs_no_reset() {
        assert!(!should_reset(&[], &[route(1, None), route(2, None)]));
    }

    #[test]
    fn an_unreadable_connector_needs_a_reset() {
        let unreadable = KernelRoute {
            connector: conn(2),
            crtc: Err(io::Error::from_raw_os_error(libc::EIO)),
        };
        let kernel = [route(1, Some(1)), unreadable];
        assert!(should_reset(&ours_ab(), &kernel));
    }

    #[test]
    fn a_reset_description_names_the_offending_connector() {
        let kernel = [route(1, Some(1)), route(2, Some(1))];
        let changes = routing_changes(&ours_ab(), &kernel, |c| format!("DP-{}", u32::from(c)));
        assert!(changes.iter().any(|c| c.contains("DP-2")));
        assert!(!changes.iter().any(|c| c.contains("DP-1")));
    }

    /// Stands in for libinput: a byte on the socket is a readiness, and each pass
    /// on its own token drains the queue whole.
    struct FakeLibinput {
        fd: Generic<UnixStream>,
        queue: Rc<RefCell<VecDeque<u32>>>,
        /// Yields a fresh event on every pass: a device faster than handling.
        chatty: Rc<Cell<bool>>,
        passes: Rc<Cell<usize>>,
    }

    impl EventSource for FakeLibinput {
        type Event = u32;
        type Metadata = ();
        type Ret = ();
        type Error = io::Error;

        fn process_events<F>(
            &mut self,
            readiness: Readiness,
            token: Token,
            mut callback: F,
        ) -> io::Result<PostAction>
        where
            F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
        {
            let mut ours = false;
            self.fd.process_events(readiness, token, |_, _| {
                ours = true;
                Ok(PostAction::Continue)
            })?;
            if !ours {
                return Ok(PostAction::Continue);
            }
            self.passes.set(self.passes.get() + 1);
            if self.chatty.get() {
                self.queue.borrow_mut().push_back(0);
            }
            for event in self.queue.take() {
                callback(event, &mut ());
            }
            Ok(PostAction::Continue)
        }

        fn register(
            &mut self,
            poll: &mut Poll,
            token_factory: &mut TokenFactory,
        ) -> calloop::Result<()> {
            self.fd.register(poll, token_factory)
        }

        fn reregister(
            &mut self,
            poll: &mut Poll,
            token_factory: &mut TokenFactory,
        ) -> calloop::Result<()> {
            self.fd.reregister(poll, token_factory)
        }

        fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
            self.fd.unregister(poll)
        }
    }

    struct Harness {
        event_loop: EventLoop<'static, Vec<Vec<u32>>>,
        /// Kept open: a closed peer reads as a readiness.
        tx: UnixStream,
        queue: Rc<RefCell<VecDeque<u32>>>,
        chatty: Rc<Cell<bool>>,
        passes: Rc<Cell<usize>>,
        batches: Vec<Vec<u32>>,
    }

    impl Harness {
        fn new() -> Self {
            Self::replying(|_| None)
        }

        /// The loop callback queues `reply(event)` for each event it handles.
        fn replying(reply: impl Fn(u32) -> Option<u32> + 'static) -> Self {
            let (rx, tx) = UnixStream::pair().unwrap();
            let queue: Rc<RefCell<VecDeque<u32>>> = Rc::default();
            let chatty: Rc<Cell<bool>> = Rc::default();
            let passes: Rc<Cell<usize>> = Rc::default();
            let source = LibinputBatches {
                source: FakeLibinput {
                    // Edge: the byte is never read, so a later dispatch sees no
                    // readiness, as after libinput's dispatch drains its fd.
                    fd: Generic::new(rx, calloop::Interest::READ, calloop::Mode::Edge),
                    queue: queue.clone(),
                    chatty: chatty.clone(),
                    passes: passes.clone(),
                },
                resume: None,
            };
            let event_loop = EventLoop::try_new().unwrap();
            let replies = queue.clone();
            event_loop
                .handle()
                .insert_source(source, move |batch, _, batches: &mut Vec<Vec<u32>>| {
                    replies
                        .borrow_mut()
                        .extend(batch.iter().filter_map(|&event| reply(event)));
                    batches.push(batch);
                })
                .unwrap();
            Self {
                event_loop,
                tx,
                queue,
                chatty,
                passes,
                batches: Vec::new(),
            }
        }

        fn wake(&mut self) {
            self.tx.write_all(&[0]).unwrap();
        }

        /// Returns how many passes the stand-in made.
        fn dispatch(&mut self) -> usize {
            self.passes.set(0);
            self.event_loop
                .dispatch(Some(Duration::ZERO), &mut self.batches)
                .unwrap();
            self.passes.get()
        }
    }

    #[test]
    fn one_drain_arrives_as_one_batch_in_order() {
        let mut harness = Harness::new();
        harness.queue.borrow_mut().extend([1, 2, 3]);
        harness.wake();
        harness.dispatch();
        assert_eq!(harness.batches, [vec![1, 2, 3]]);
    }

    #[test]
    fn events_queued_while_handling_a_batch_arrive_in_the_same_dispatch() {
        let mut harness = Harness::replying(|event| (event == 1).then_some(2));
        harness.queue.borrow_mut().push_back(1);
        harness.wake();
        harness.dispatch();
        assert_eq!(harness.batches, [vec![1], vec![2]]);
    }

    #[test]
    fn a_chatty_source_gets_two_passes_per_readiness() {
        let mut harness = Harness::new();
        harness.chatty.set(true);
        harness.wake();
        assert_eq!(harness.dispatch(), 2, "passes in the dispatch");
    }

    #[test]
    fn a_chatty_source_gets_another_turn_without_a_new_readiness() {
        let mut harness = Harness::new();
        harness.chatty.set(true);
        harness.wake();
        harness.dispatch();
        assert_ne!(harness.dispatch(), 0, "passes in the next dispatch");
    }

    #[test]
    fn the_turns_stop_after_an_empty_pass() {
        let mut harness = Harness::new();
        harness.chatty.set(true);
        harness.wake();
        harness.dispatch();
        harness.chatty.set(false);
        let quieted = harness.dispatch();
        let idle = harness.dispatch();
        assert_eq!(
            (quieted, idle),
            (1, 0),
            "passes once the source goes quiet, then in the next dispatch"
        );
    }
}
