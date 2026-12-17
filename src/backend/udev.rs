use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Once;
use std::time::Duration;

use smithay::{
    backend::{
        allocator::{
            Format, Fourcc, Modifier,
            format::FormatSet,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmError, DrmEvent, DrmNode, NodeType,
            compositor::{DrmCompositor, FrameError, FrameFlags, PrimaryPlaneElement},
            exporter::gbm::GbmFramebufferExporter,
        },
        egl::{EGLContext, EGLDevice, EGLDisplay, context::ContextPriority, fence::EGLFence},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            ImportDma, RendererSuper,
            gles::GlesRenderer,
            multigpu::{GpuManager, MultiFrame, MultiRenderer, gbm::GbmGlesBackend},
            sync::SyncPoint,
        },
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{self, UdevBackend, UdevEvent},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{
            self, Dispatcher, EventLoop, EventSource, Poll, PostAction, Readiness,
            RegistrationToken, Token, TokenFactory,
            channel::{Event as ChannelEvent, Sender, channel},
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
    wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder},
};
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;

use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};

use crate::backend::Backend;
use crate::backend::cvt;
use crate::backend::gamma::{GammaProps, set_gamma_for_crtc_legacy};
use crate::input::{PointerDevices, PointerMotionKind, pointer_motion_kind};
use crate::state::{CrtcKey, DriftWm};
use driftwm::config::{GpuScope, OutputMode as ConfigOutputMode, RenderGpu};

const SUPPORTED_COLOR_FORMATS: &[Fourcc] = &[
    Fourcc::Xrgb8888,
    Fourcc::Xbgr8888,
    Fourcc::Argb8888,
    Fourcc::Abgr8888,
];

/// Consecutive failed frame commits after which the surface re-reads the CRTC
/// state and re-creates its mode blob. A system suspend/resume can make the
/// kernel drop that state; `DrmSurface::reset_state` is the documented recovery.
const STALE_SURFACE_FAILURES: u8 = 3;

/// Consecutive failed commits after which the surface is rebuilt outright —
/// a new DRM surface, swapchain and compositor on the same output. This is the
/// software equivalent of re-plugging the cable, for a GPU that lost more than
/// `reset_state` restores (e.g. the present buffers themselves).
const REBUILD_SURFACE_FAILURES: u8 = 9;

/// Cool-down between rebuild attempts on one surface, for a connector that is
/// gone but never reported a hotplug.
const REBUILD_RETRY_INTERVAL: Duration = Duration::from_secs(5);

type GbmDrmCompositor = DrmCompositor<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    smithay::desktop::utils::OutputPresentationFeedback,
    DrmDeviceFd,
>;

// Multi-GPU rendering: render on the primary GPU, scan out (with an implicit
// PRIME copy) on outputs that live on other GPUs. Both type params are the same
// GBM-GLES backend; the render and target nodes differ at call time.
pub type MultiGpuRenderer<'render> = MultiRenderer<
    'render,
    'render,
    GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
    GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
>;

pub type MultiGpuFrame<'render, 'frame, 'buffer> = MultiFrame<
    'render,
    'render,
    'frame,
    'buffer,
    GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
    GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
>;

pub type MultiGpuRendererError<'render> = <MultiGpuRenderer<'render> as RendererSuper>::Error;

/// The udev backend's renderer state stored on `Backend::Udev`. Holds the
/// multi-GPU manager (one GLES renderer per DRM render node) and the primary
/// render node. `gpu_manager.single_renderer(&primary_render_node)` yields a
/// `MultiGpuRenderer` for same-GPU work; for an output on another GPU,
/// `gpu_manager.renderer(primary, target, fmt)` adds the implicit PRIME copy.
pub struct UdevRenderer {
    pub gpu_manager: GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>,
    pub primary_render_node: DrmNode,
    /// KMS node of the device chosen at start-up to render (see
    /// `is_primary_device`).
    primary_kms_node: DrmNode,
    /// KMS nodes of secondary GPUs whose GBM/EGL bring-up is running on a
    /// background thread (see `scan_device_connectors`). Guards against
    /// spawning a second probe for a device that is still waking up.
    gfx_probes_in_flight: HashSet<DrmNode>,
    /// Sends a finished background bring-up back to the main thread; cloned
    /// into each probe thread.
    gfx_probe_sender: Sender<GfxProbeResult>,
    /// The feedback the dmabuf global was created with; every output's `render`
    /// feedback is this same object.
    default_dmabuf_feedback: DmabufFeedback,
}

/// Result of a secondary GPU's GBM/EGL bring-up, run off the main thread so a
/// dGPU waking from runtime suspend (power-up + possible firmware reload)
/// never blocks rendering or input on other outputs. An error says why the
/// probe failed (logged on the worker thread already).
struct GfxProbeResult {
    node: DrmNode,
    gfx: Result<DeviceGfx, GfxError>,
}

struct DeviceData {
    /// This device's KMS (primary) node — the key in `DriftWm::udev_devices`,
    /// and the allocation target advertised in scanout dmabuf-feedback tranches.
    kms_node: DrmNode,
    drm: DrmDevice,
    drm_fd: DrmDeviceFd,
    /// GBM/EGL/GLES state. Always present on the primary GPU; on secondary
    /// GPUs it exists only while an output is attached, since a live EGL
    /// context pins a dGPU awake. The device itself stays open either way.
    gfx: Option<DeviceGfx>,
    drm_scanner: DrmScanner,
    /// Failed bring-ups of a connector since the last success; bounds the
    /// delayed rescans that retry it on a device other than the primary (see
    /// `scan_device_connectors`).
    scan_retries: u8,
    /// The background probe found only software graphics. A secondary never
    /// renders in software, so this device's connectors start no further
    /// probe or retry until one of them disconnects. The next plug then
    /// probes once more, so a one-off software verdict does not keep the
    /// device's monitors dark until restart.
    software_only: bool,
    surfaces: HashMap<crtc::Handle, SurfaceData>,
    /// Calloop token for this device's DRM (VBlank) event source; removed
    /// when the GPU is unplugged.
    drm_token: Option<RegistrationToken>,
    /// A connector scan of this device came while the session was paused, or
    /// the resume found a surface's connector gone. logind re-triggers a change
    /// event at every session switch, and the one for the switch back lands
    /// just before activation, so an ordinary return sets this too, not only a
    /// hotplug.
    rescan_on_resume: bool,
}

struct DeviceGfx {
    gbm: GbmDevice<DrmDeviceFd>,
    /// This device's DRM render node (resolved via EGL; the KMS node itself on
    /// split-DRM systems without one). Outputs here scan out buffers rendered
    /// on the primary GPU — when the nodes differ, via an implicit PRIME copy.
    render_node: DrmNode,
    /// The render node whose client buffers this device's outputs may put on a
    /// plane directly: `render_node`, or `None` under a software renderer,
    /// which composites every one.
    scanout_node: Option<DrmNode>,
    render_formats: Vec<Format>,
}

struct SurfaceData {
    compositor: GbmDrmCompositor,
    output: Output,
    connector: connector::Handle,
    /// Atomic GAMMA_LUT/GAMMA_LUT_SIZE property handles. `None` if the driver
    /// doesn't expose them; in that case we fall back to legacy `set_gamma`.
    gamma_props: Option<GammaProps>,
    /// Gamma ramp queued while the session is inactive (VT switched away).
    /// Re-applied on session resume. `Some(Some(ramp))` = set to ramp,
    /// `Some(None)` = reset to identity, `None` = nothing pending.
    pending_gamma_change: Option<Option<Vec<u16>>>,
    /// Per-surface dmabuf feedback for clients shown on this output; `None` on a
    /// device without a scan-out node or if building it failed.
    dmabuf_feedback: Option<SurfaceDmabufFeedback>,
    /// Consecutive frame commits that failed since the last one that queued,
    /// counted on the outputs of devices other than the primary.
    /// A resume the kernel reports through no session event leaves the CRTC
    /// state (and possibly the present buffers) unusable, so commits keep
    /// failing until the surface is re-initialised; this walks the recovery
    /// ladder in `on_frame_failure` instead of waiting for a hotplug.
    frame_failures: u8,
    /// Set once that ladder has run out of in-place fixes: the next render pass
    /// rebuilds the DRM surface and compositor for this output.
    rebuild_requested: bool,
    /// When the last rebuild attempt started, so a dead connector doesn't get a
    /// fresh swapchain every few frames.
    last_rebuild_at: Option<Duration>,
    /// The last frame queued, or left standing by an empty one, put a client
    /// buffer on the primary plane. Counted by `debug-counters`.
    direct_scanout: bool,
    /// A frame with a client buffer on the primary plane failed to queue (any
    /// error but an empty frame). smithay remembers only an EINVAL refusal, so
    /// without this every later frame would retry the same buffer and the output
    /// would stay frozen. Holds until a fullscreen window stops concealing the
    /// canvas, or the session resumes.
    scanout_refused: bool,
}

/// `render` is the dmabuf global's default feedback; `scanout` adds
/// scanout-flagged tranches targeting this output's KMS device so a fullscreen
/// client allocates buffers that can be promoted to a plane. Which one a surface
/// gets is picked per frame (see `render::send_dmabuf_feedbacks`).
pub struct SurfaceDmabufFeedback {
    pub render: DmabufFeedback,
    pub scanout: DmabufFeedback,
}

fn surface_dmabuf_feedback(
    compositor: &GbmDrmCompositor,
    default_feedback: &DmabufFeedback,
    primary_formats: FormatSet,
    primary_render_node: DrmNode,
    surface_render_node: DrmNode,
    surface_kms_node: DrmNode,
) -> Result<SurfaceDmabufFeedback, std::io::Error> {
    let surface = compositor.surface();
    let planes = surface.planes();

    let primary_plane_formats = surface.plane_info().formats.clone();
    let primary_or_overlay_plane_formats = primary_plane_formats
        .iter()
        .chain(planes.overlay.iter().flat_map(|p| p.formats.iter()))
        .copied()
        .collect::<FormatSet>();

    // Limit scanout tranches to formats we can also render from, so a buffer
    // that fails the scanout test still has a composite fallback path.
    let mut primary_scanout_formats = primary_plane_formats
        .intersection(&primary_formats)
        .copied()
        .collect::<Vec<_>>();
    let mut primary_or_overlay_scanout_formats = primary_or_overlay_plane_formats
        .intersection(&primary_formats)
        .copied()
        .collect::<Vec<_>>();

    // Cross-GPU scanout is only reliable with Linear buffers: iGPU+dGPU pairs
    // can share non-Linear modifiers on paper yet scan out glitched frames.
    if surface_render_node != primary_render_node {
        primary_scanout_formats.retain(|f| f.modifier == Modifier::Linear);
        primary_or_overlay_scanout_formats.retain(|f| f.modifier == Modifier::Linear);
    }

    tracing::info!(
        "dmabuf feedback for {surface_kms_node}: {} plane formats, {} render-node formats, \
         scanout tranches {} + {}",
        primary_plane_formats.iter().count(),
        primary_formats.iter().count(),
        primary_scanout_formats.len(),
        primary_or_overlay_scanout_formats.len(),
    );

    // Prefer primary-plane-only formats over primary-or-overlay: overlay
    // planes are disabled in render_frame, so this raises the chance a
    // client's buffer lands in the tranche that can actually scan out.
    let scanout = DmabufFeedbackBuilder::new(primary_render_node.dev_id(), primary_formats)
        .add_preference_tranche(
            surface_kms_node.dev_id(),
            TrancheFlags::Scanout,
            primary_scanout_formats,
            4u32..=6,
        )
        .add_preference_tranche(
            surface_kms_node.dev_id(),
            TrancheFlags::Scanout,
            primary_or_overlay_scanout_formats,
            4u32..=6,
        )
        .build()?;

    // The global's own feedback: a surface that is never a scan-out candidate
    // keeps exactly what it was first sent, and the per-frame dedup is a
    // pointer comparison.
    let render = default_feedback.clone();

    Ok(SurfaceDmabufFeedback { render, scanout })
}

/// Opaque handle to udev backend device data, stored in
/// `DriftWm::udev_devices` keyed by KMS node. Rc-cloneable so the render loop
/// and gamma-control handler can each grab an independent `RefCell` borrow
/// without re-routing through DriftWm.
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
    /// The render node of the GPU that scans `output` out, or `None` when this
    /// device doesn't own it. Captures always render on the primary render
    /// node, so this is what decides whether a client DMA-BUF can be written
    /// directly (same device) or only through a foreign-device mapping.
    pub(crate) fn render_node_of_output(&self, output: &Output) -> Option<DrmNode> {
        let dev = self.0.borrow();
        if !dev.surfaces.values().any(|s| s.output == *output) {
            return None;
        }
        dev.gfx.as_ref().map(|g| g.render_node)
    }

    /// The CRTC driving `output`, for callers that hold output-keyed state and
    /// need to consult the CRTC-keyed frame bookkeeping.
    pub(crate) fn crtc_for_output(&self, output: &Output) -> Option<CrtcKey> {
        let dev = self.0.borrow();
        dev.surfaces
            .iter()
            .find(|(_, s)| s.output == *output)
            .map(|(crtc, _)| (dev.kms_node, *crtc))
    }

    /// Clear the compositor surface for `output` (stops CRTC scanout), returning
    /// its CRTC handle. A failed clear leaves a flip in flight, so the caller
    /// must not tear down the CRTC's frame bookkeeping on `Err`.
    pub(crate) fn clear_surface_for_output(
        &self,
        output: &Output,
    ) -> Result<Option<CrtcKey>, DrmError> {
        let mut dev = self.0.borrow_mut();
        let DeviceData {
            kms_node,
            surfaces,
            drm,
            ..
        } = &mut *dev;
        let Some((&crtc, surface)) = surfaces.iter_mut().find(|(_, s)| s.output == *output) else {
            return Ok(None);
        };
        surface.compositor.clear()?;
        // The head comes back on as a fresh one would: no client buffer on its
        // plane, and the identity ramp, as its gamma client was failed.
        surface.direct_scanout = false;
        surface.pending_gamma_change = None;
        reset_gamma(surface, drm, crtc);
        Ok(Some((*kms_node, crtc)))
    }

    /// Test-commit `off`, a head that is off, in the mode `intent` resolves
    /// to, else the one it went off in, and stage it. Returns the mode staged
    /// before, for [`Self::restore_mode`], and the mode that passed.
    pub(crate) fn test_mode(
        &self,
        off: &Output,
        intent: Option<&crate::state::ModeIntent>,
    ) -> Result<(control::Mode, Mode), String> {
        use smithay::reexports::drm::control::Device as ControlDevice;
        let mut dev = self.0.borrow_mut();
        let DeviceData { drm, surfaces, .. } = &mut *dev;
        let Some(surface) = surfaces.values_mut().find(|s| s.output == *off) else {
            return Err("no surface".to_string());
        };
        let staged = surface.compositor.pending_mode();
        let mode = match intent {
            Some(intent) => {
                let connector = ControlDevice::get_connector(drm, surface.connector, false)
                    .map_err(|e| format!("get_connector failed: {e}"))?;
                resolve_pending_mode(intent, &connector, &off.name())
                    .ok_or_else(|| format!("could not resolve {intent:?}"))?
            }
            None => staged,
        };
        // The CRTC went dark behind the compositor's back; re-read it so the
        // test starts from the kernel's state.
        surface
            .compositor
            .reset_state()
            .map_err(|e| format!("reset failed: {e:?}"))?;
        // A legacy surface only checks the mode against the connector's list.
        if drm.is_atomic() || mode != staged {
            surface
                .compositor
                .use_mode(mode)
                .map_err(|e| format!("{mode:?} refused: {e:?}"))?;
        }
        let mode_now = Mode {
            size: (mode.size().0 as i32, mode.size().1 as i32).into(),
            refresh: (mode.vrefresh() * 1000) as i32,
        };
        Ok((staged, mode_now))
    }

    /// Stage `mode` on `output`'s surface again, undoing a [`Self::test_mode`].
    pub(crate) fn restore_mode(&self, output: &Output, mode: control::Mode) {
        let mut dev = self.0.borrow_mut();
        let Some(surface) = dev.surfaces.values_mut().find(|s| s.output == *output) else {
            return;
        };
        if surface.compositor.pending_mode() != mode
            && let Err(e) = surface.compositor.use_mode(mode)
        {
            tracing::warn!(
                "{}: putting back mode {mode:?} failed: {e:?}",
                output.name()
            );
        }
    }

    /// Hand the surface of `off`, a head that is off, to `fresh`, the output it
    /// comes back on as. The compositor reads the new output, which also starts
    /// its damage afresh, so the first frame is a whole one.
    pub(crate) fn replace_output(&self, off: &Output, fresh: &Output) {
        let mut dev = self.0.borrow_mut();
        if let Some(surface) = dev.surfaces.values_mut().find(|s| s.output == *off) {
            surface.output = fresh.clone();
            surface.compositor.set_output_mode_source(fresh.into());
            surface.frame_failures = 0;
            surface.rebuild_requested = false;
            surface.scanout_refused = false;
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

/// How many outputs show a client buffer on their primary plane.
pub(crate) fn direct_scanout_outputs(data: &DriftWm) -> usize {
    data.udev_devices
        .values()
        .map(|device| {
            let dev = device.0.borrow();
            dev.surfaces.values().filter(|s| s.direct_scanout).count()
        })
        .sum()
}

/// Tick animations once for all outputs, mark dirty CRTCs, then render.
///
/// Clones each device's `Rc` handle out of `data.udev_devices` first so a
/// borrow stays independent of mutations on `data`. Global per-frame work
/// (DPMS drain, mode changes, foreign-toplevel + output-management refresh)
/// runs once and is routed to the owning device; dirty-marking and rendering
/// iterate every device.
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

    // Clone the device handles out so each borrow is independent of `data`.
    let devices: Vec<UdevDevice> = data.udev_devices.values().cloned().collect();
    if devices.is_empty() {
        return;
    }

    // 1. Tick animations once for all outputs (before device borrows)
    data.tick_all_animations();

    // After the tick, so a camera warp's motion and any cursor change it
    // implies go into this frame.
    data.refresh_pointer_focus();

    // Skip all rendering while every device is paused (VT switch away). The
    // drains below would otherwise consume DPMS, mode and output-config
    // requests that only an active device can apply.
    if !devices
        .iter()
        .any(|device| device.0.borrow().drm.is_active())
    {
        return;
    }

    // 2. Drain pending DPMS transitions before animation marking so DPMS-off
    //    outputs don't get re-dirtied below. Each output lives on exactly one
    //    device, so find the surface across all devices.
    if !data.pending_dpms.is_empty() {
        let pending: Vec<(Output, bool)> = data.pending_dpms.drain().collect();
        for (output, on) in &pending {
            let mut handled = false;
            for device in &devices {
                let mut dev = device.0.borrow_mut();
                let kms_node = dev.kms_node;
                let Some((&crtc, surface)) =
                    dev.surfaces.iter_mut().find(|(_, s)| s.output == *output)
                else {
                    continue;
                };
                let key: CrtcKey = (kms_node, crtc);
                handled = true;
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
                            surface.direct_scanout = false;
                            data.redraws_needed.remove(output);
                            data.frames_pending.remove(&key);
                            data.rejected_flip_retried.remove(&key);
                            if let Some(token) = data.estimated_vblank_timers.remove(&key) {
                                data.loop_handle.remove(token);
                            }
                            // A dark panel satisfies the lock as well as a lock frame
                            // does, and this output will never render again while it
                            // is off — so an awaited one has to report in here or the
                            // confirmation waits out the whole timeout for a frame
                            // that cannot come.
                            data.forget_lock_frame(key);
                            data.stop_awaiting_lock_frame(output);
                        }
                        // The panel may still be lit on whatever it last scanned
                        // out, which on the backstop path is precisely the frame
                        // that was never a lock frame — confirming here would put
                        // the desktop behind a `locked` event.
                        Err(e) => {
                            tracing::error!(
                                "DPMS off: compositor.clear failed for '{}': {e:?} — leaving it \
                                 lit and awaiting a lock frame",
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
                break;
            }
            if !handled {
                // No surface left to apply the transition to, and no later pass
                // will find one — the request is simply lost. A lock is
                // unaffected: an output goes surface-less by being removed, and
                // removal already drops it from the awaited set.
                tracing::warn!(
                    "DPMS {}: no DRM surface for '{}', dropping the transition",
                    if *on { "on" } else { "off" },
                    output.name()
                );
            }
        }
        // Broadcast mode events for client-initiated changes (already sent
        // inline) plus anything else that drifted; idempotent.
        driftwm::protocols::output_power::OutputPowerState::refresh(data);
    }

    // 3. Mark outputs dirty for per-output animations / pending chunk uploads,
    //    across every active device.
    let renders_lock_frame = data.session_lock.renders_lock_frame();
    for device in &devices {
        let dev = device.0.borrow();
        if !dev.drm.is_active() {
            continue;
        }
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
    // re-broadcast reflects the new mode state. Mode changes come from
    // wlr-output-management Apply or config reload. Each device claims the
    // entries for outputs it owns and hands the rest back; anything left
    // after every device had a look targets a gone output.
    // Intents for disabled heads wait in the map. Only drain when one targets
    // an enabled head, so a waiting intent doesn't spin this loop every frame.
    if data
        .pending_mode_changes
        .keys()
        .any(|name| !data.disabled_outputs.contains_key(name))
    {
        // A disabled head stays in `surfaces` but has no scanout, so its intent
        // waits: config reload queues intents by name without knowing which heads
        // are off. Re-enable forces a frame, and the next drain applies it.
        let (waiting, mut pending): (HashMap<_, _>, HashMap<_, _>) =
            std::mem::take(&mut data.pending_mode_changes)
                .into_iter()
                .partition(|(name, _)| data.disabled_outputs.contains_key(name));
        data.pending_mode_changes = waiting;
        for device in &devices {
            if pending.is_empty() {
                break;
            }
            let mut dev = device.0.borrow_mut();
            let DeviceData { drm, surfaces, .. } = &mut *dev;
            pending = apply_pending_mode_changes(drm, surfaces, data, pending);
        }
        for (name, _) in pending {
            tracing::warn!("Mode change for '{name}' dropped: output no longer present");
        }
    }

    // 4b. Re-notify output management clients after apply_output_config,
    //     aggregating heads across every device.
    if data.output_config_dirty {
        data.output_config_dirty = false;
        let head_state = collect_all_head_states(data);
        driftwm::protocols::output_management::notify_changes::<DriftWm>(
            &mut data.output_management_state,
            head_state,
        );
    }

    // 5. Render outputs that need it, per device.
    for device in &devices {
        let mut dev = device.0.borrow_mut();
        let DeviceData {
            kms_node,
            drm,
            gfx,
            surfaces,
            ..
        } = &mut *dev;
        if !drm.is_active() {
            continue;
        }
        let Some(DeviceGfx {
            gbm,
            render_node,
            scanout_node,
            render_formats,
        }) = gfx.as_ref()
        else {
            continue;
        };
        let (kms_node, render_node) = (*kms_node, *render_node);
        let own_outputs = surfaces.len();
        for (&crtc, surface) in surfaces.iter_mut() {
            let key: CrtcKey = (kms_node, crtc);
            if data.dpms_off_outputs.contains(&surface.output)
                || data.disabled_outputs.contains_key(&surface.output.name())
            {
                data.redraws_needed.remove(&surface.output);
                continue;
            }
            if surface.rebuild_requested {
                if !data.frames_pending.contains(&key)
                    && rebuild_surface_compositor(
                        data,
                        drm,
                        gbm,
                        render_formats,
                        *scanout_node,
                        kms_node,
                        crtc,
                        surface,
                    )
                {
                    // The rebuild's first commit is the new modeset; let the
                    // next pass render it rather than racing the staged state.
                    continue;
                }
                // Give the rebuild up for now (dead connector, allocation
                // failure); the failure ladder re-arms it after a cool-down.
                surface.rebuild_requested = false;
                surface.frame_failures = 0;
            }
            // An armed estimated-VBlank timer counts as waiting, like frames_pending:
            // re-rendering before either resolves spins render_frame past refresh rate.
            if data.redraws_needed.contains(&surface.output)
                && !data.frames_pending.contains(&key)
                && !data.estimated_vblank_timers.contains_key(&key)
            {
                let shared_staging =
                    shares_staging_buffer(data, kms_node, render_node, own_outputs);
                render_frame(data, surface, key, render_node, shared_staging);
            }
        }
    }
}

/// Passes per `process_events` call: the drain, plus one for what handling it
/// queued.
const MAX_PASSES: usize = 2;

/// Hands over each libinput drain whole, so a consumer sees a device's removal
/// behind the releases libinput posts as it lets go of the device. The inner
/// source must answer `PostAction::Continue` (a pass that found events drops its
/// answer) and act on its own token whatever the readiness, since a resumed turn
/// carries none.
///
/// The inner source's own `before_sleep`, which dispatches whatever libinput
/// queued without making its fd readable, is not forwarded. What handling a
/// batch queues is taken by the second pass, and a call that used up its passes
/// is resumed by this wrapper's `before_sleep`; what is queued outside a batch
/// (a session suspend or resume, a send-events change from a config reload or
/// the trackpad toggle) waits for the fd's next activity.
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
) -> Result<(), Box<dyn std::error::Error>> {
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

    // 3. Open the GPUs and choose the primary render GPU (below); the others'
    // outputs scan out primary-rendered buffers via an implicit PRIME copy.

    // Multi-GPU manager: one GLES renderer per render node, created lazily as
    // nodes are added. The primary node's renderer is used for same-GPU work;
    // outputs on other GPUs go through a cross-GPU MultiRenderer (PRIME copy).
    let mut gpu_manager: GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>> =
        GpuManager::new(GbmGlesBackend::with_context_priority(ContextPriority::High))
            .map_err(|e| format!("Failed to create GPU manager: {e}"))?;

    // A render GPU the config names is tried first and becomes the primary if
    // its graphics initialise in hardware. Otherwise the primary is the first
    // candidate (boot GPU first) that has a connected display and whose
    // graphics initialise in hardware; one passed over is kept as a secondary.
    // Only when no candidate with a connected display renders in hardware is
    // software rendering accepted, for the primary alone.
    // With `gpus = "render"` only the primary stays open. Otherwise the
    // secondaries keep only their DRM fd open until an output needs them: an
    // EGL context on an NVIDIA dGPU keeps it out of runtime suspend.
    let render_only = data.config.backend.gpus == GpuScope::RenderOnly;
    let (gpu_paths, unmatched) = super::gpu_select::order_candidates(
        gpu_paths,
        &data.config.backend.render_gpu,
        super::gpu_select::classify,
    );
    let explicit = data.config.backend.render_gpu != RenderGpu::Auto && unmatched.is_none();
    if let Some(msg) = unmatched {
        tracing::warn!("{msg}");
    }
    let mut primary: Option<OpenedGpu> = None;
    let mut primary_is_explicit = false;
    let mut secondary: Vec<OpenedGpu> = Vec::new();
    // The first candidate refused only because it renders in software, with
    // its place among the secondaries and whether it was the named choice:
    // the primary of last resort.
    let mut software: Option<(usize, bool, OpenedGpu)> = None;
    for (i, path) in gpu_paths.iter().enumerate() {
        if primary.is_some() && render_only {
            break;
        }
        let Some(mut gpu) = open_drm(&mut session, path) else {
            continue;
        };
        if primary.is_none() {
            let explicit_choice = explicit && i == 0;
            if explicit_choice || gpu_has_connected_displays(&gpu.drm) {
                match init_gfx(&mut gpu_manager, gpu.node, &gpu.drm_fd, false) {
                    Ok(gfx) => {
                        tracing::info!(
                            "Primary render GPU: {} (render node {})",
                            gpu.node,
                            gfx.render_node
                        );
                        gpu.gfx = Some(gfx);
                        primary = Some(gpu);
                        primary_is_explicit = explicit_choice;
                        continue;
                    }
                    Err(GfxError::Software) if software.is_none() => {
                        software = Some((secondary.len(), explicit_choice, gpu));
                        continue;
                    }
                    Err(_) => {}
                }
            } else {
                tracing::info!("{}: no connected displays, trying next GPU", path.display());
            }
            if render_only {
                continue;
            }
        }
        tracing::info!("Secondary GPU: {}", path.display());
        secondary.push(gpu);
    }
    if primary.is_none()
        && let Some((_, explicit_choice, mut gpu)) = software.take()
        && let Ok(gfx) = init_gfx(&mut gpu_manager, gpu.node, &gpu.drm_fd, true)
    {
        tracing::warn!(
            "No GPU renders in hardware; rendering in software on {}",
            gpu.node
        );
        gpu.gfx = Some(gfx);
        primary = Some(gpu);
        primary_is_explicit = explicit_choice;
    }
    let Some(primary) = primary else {
        return Err("No GPU with connected displays found (are you running from a TTY?)".into());
    };
    if let Some((_, true, gpu)) = &software {
        tracing::warn!(
            "render_gpu picks {}, which renders only in software; passing it over",
            gpu.node
        );
    }
    if let Some((at, _, gpu)) = software
        && !render_only
    {
        tracing::info!("Secondary GPU: {}", gpu.node);
        secondary.insert(at, gpu);
    }
    let primary_gfx = primary.gfx.as_ref().unwrap();
    let primary_render_node = primary_gfx.render_node;
    let primary_render_formats = primary_gfx.render_formats.clone();

    // A named render GPU may drive no display (a discrete GPU on a laptop).
    // The GPU that does is brought up here rather than on a background
    // thread, whose result would come back only after the output check at the
    // end of start-up.
    if primary_is_explicit
        && !gpu_has_connected_displays(&primary.drm)
        && let Some(gpu) = secondary
            .iter_mut()
            .find(|gpu| gpu_has_connected_displays(&gpu.drm))
        && let Ok(gfx) = init_gfx(&mut gpu_manager, gpu.node, &gpu.drm_fd, false)
    {
        gpu.gfx = Some(gfx);
    }
    let mut opened = vec![primary];
    opened.extend(secondary);

    // 4. Store renderer on state + create DMA-BUF global
    let formats = gpu_manager
        .single_renderer(&primary_render_node)
        .expect("primary renderer available at init")
        .dmabuf_formats();
    let default_feedback = DmabufFeedbackBuilder::new(primary_render_node.dev_id(), formats)
        .build()
        .expect("failed to build dmabuf feedback");
    let (gfx_probe_sender, gfx_probe_channel) = channel::<GfxProbeResult>();
    data.backend = Some(Backend::Udev(Box::new(UdevRenderer {
        gpu_manager,
        primary_render_node,
        primary_kms_node: opened[0].node,
        gfx_probes_in_flight: HashSet::new(),
        gfx_probe_sender,
        default_dmabuf_feedback: default_feedback.clone(),
    })));
    data.render_device = Some(primary_render_node.dev_id());
    // Capture clients allocate buffers we render INTO, so advertise the
    // render-target set (already CCS-filtered above) — not the wider
    // import set, which can include formats we can't bind as a target.
    data.render_dmabuf_formats = Some(primary_render_formats.iter().copied().collect());
    let dmabuf_global = data
        .dmabuf_state
        .create_global_with_default_feedback::<DriftWm>(&data.display_handle, &default_feedback);
    data.dmabuf_global = Some(dmabuf_global);

    // Compile the chrome and blur shaders on the primary renderer before any
    // frame renders (attach_gpu below queues the first frames); the background
    // builds lazily per output on its first frame.
    {
        let mut backend = data.backend.take().unwrap();
        let limit = backend
            .with_renderer(|r| {
                data.render.compile_shaders(r);
                crate::render::max_texture_size(r)
            })
            .expect("primary renderer available at init");
        data.backend = Some(backend);
        if let Some(limit) = limit {
            data.set_texture_limit(limit);
        }
    }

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

    // 6. Register session notifier (VT switching). Pauses/resumes every DRM
    // device; libinput is seat-wide, so the one handle moves into the closure.
    event_loop
        .handle()
        .insert_source(session_notifier, move |event, _, data: &mut DriftWm| {
            match event {
                SessionEvent::PauseSession => {
                    tracing::info!("Session paused (VT switch away)");
                    libinput.suspend();
                    for device in data.udev_devices.values() {
                        device.0.borrow_mut().drm.pause();
                    }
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
                    if libinput.resume().is_err() {
                        tracing::warn!("Failed to resume libinput");
                    }
                    // Activate first: if no device comes back, what is cleared
                    // below (DPMS-off among it) stays as it was, and no output
                    // is announced on.
                    let mut devices: Vec<UdevDevice> = Vec::new();
                    for device in data.udev_devices.values() {
                        let activated = device.0.borrow_mut().drm.activate(false);
                        match activated {
                            Ok(()) => devices.push(device.clone()),
                            Err(e) => tracing::error!("Failed to activate DRM: {e}"),
                        }
                    }
                    if devices.is_empty() {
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
                    for device in &devices {
                        let mut dev = device.0.borrow_mut();
                        let kms_node = dev.kms_node;
                        let render_node = dev.gfx.as_ref().map(|g| g.render_node);
                        let DeviceData {
                            drm,
                            surfaces,
                            rescan_on_resume,
                            ..
                        } = &mut *dev;
                        // The kernel refuses a per-surface commit while the other VT still routes
                        // its connector or CRTC elsewhere; only a device-wide reset clears that. A
                        // legacy modeset moves the connector by itself.
                        let mut changes = Vec::new();
                        if drm.is_atomic() {
                            let ours: Vec<_> = surfaces
                                .iter()
                                .map(|(&crtc, s)| (s.connector, crtc))
                                .collect();
                            changes = match kernel_routes(drm) {
                                Ok(routes) => {
                                    routing_changes(&ours, &routes, |c| connector_name(drm, c))
                                }
                                Err(e) => vec![format!("connectors unreadable ({e})")],
                            };
                        }
                        // The other VT may have lit a head that is off here. A legacy
                        // clear only switches the connector's DPMS, so it leaves the CRTC
                        // scanning out: there the device-wide reset darkens it.
                        if changes.is_empty() {
                            for surface in surfaces.values_mut() {
                                let name = surface.output.name();
                                if !data.disabled_outputs.contains_key(&name) {
                                    continue;
                                }
                                if !drm.is_atomic() {
                                    changes.push(format!("{name} is off on a legacy device"));
                                } else if let Err(e) = surface
                                    .compositor
                                    .reset_state()
                                    .and_then(|()| surface.compositor.clear())
                                {
                                    changes.push(format!("{name} would not go dark ({e})"));
                                }
                            }
                        }
                        if !changes.is_empty() {
                            tracing::info!(
                                "Displays changed while away: {}; resetting all outputs",
                                changes.join(", ")
                            );
                            if let Err(e) = drm.reset_state() {
                                tracing::warn!("Failed to reset DRM device state: {e}");
                            }
                        }
                        use smithay::reexports::drm::control::Device as _;
                        for (&crtc, surface) in surfaces.iter_mut() {
                            let gone = |surface: &SurfaceData| {
                                drm.get_connector(surface.connector, false)
                                    .map_or(true, |info| info.state() == connector::State::Disconnected)
                            };
                            if data.disabled_outputs.contains_key(&surface.output.name()) {
                                // No ramp and no frame: queueing one is smithay's DPMS
                                // re-enable, and a redraw mark would keep it in the render
                                // gate. A monitor unplugged from it while away still goes.
                                if gone(surface) {
                                    *rescan_on_resume = true;
                                }
                                data.redraws_needed.remove(&surface.output);
                                continue;
                            }
                            if let Err(e) = surface.compositor.reset_state() {
                                tracing::warn!("Failed to reset DRM surface state: {e}");
                            }
                            let _ = surface.compositor.frame_submitted();
                            surface.scanout_refused = false;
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
                            if gone(surface) {
                                *rescan_on_resume = true;
                                data.redraws_needed.insert(surface.output.clone());
                            } else if let Some(render_node) = render_node {
                                // The connector rescan after this loop can light another
                                // output on the same GPU before this frame's copy is done,
                                // so it waits whatever the count.
                                let cross_gpu = cross_gpu_frame(data, render_node);
                                render_frame(
                                    data,
                                    surface,
                                    (kms_node, crtc),
                                    render_node,
                                    cross_gpu,
                                );
                            }
                        }
                        // After the loop: a new surface's first commit has to follow the
                        // routing reset, and the loop's `frame_submitted` would retire the
                        // frame it has just queued.
                        let rescan = std::mem::take(&mut dev.rescan_on_resume);
                        drop(dev);
                        if rescan {
                            scan_device_connectors(data, device);
                        }
                    }
                }
            }
        })?;

    // 6b. Register the secondary-GPU bring-up channel: a probe thread
    // spawned from `scan_device_connectors` sends its result here, off the
    // single event-loop thread it must never block.
    event_loop
        .handle()
        .insert_source(gfx_probe_channel, move |event, _, data: &mut DriftWm| {
            let ChannelEvent::Msg(GfxProbeResult { node, gfx }) = event else {
                return;
            };
            let Some(Backend::Udev(udev)) = data.backend.as_mut() else {
                return;
            };
            udev.gfx_probes_in_flight.remove(&node);
            let Some(device) = data.udev_devices.get(&node).cloned() else {
                tracing::debug!("gfx probe finished for a now-removed device {node}");
                return;
            };
            match gfx {
                Ok(probed) => {
                    let Some(Backend::Udev(udev)) = data.backend.as_mut() else {
                        return;
                    };
                    if let Some(ready) = register_gfx(&mut udev.gpu_manager, node, probed) {
                        device.0.borrow_mut().gfx = Some(ready);
                    }
                }
                // Probing the same device again finds the same software renderer.
                Err(GfxError::Software) if !is_primary_device(data, node) => {
                    tracing::warn!("{node}: renders only in software; its displays stay dark");
                    device.0.borrow_mut().software_only = true;
                }
                Err(_) => {}
            }
            // Picks the now-ready (or still-failed, logged already) gfx back
            // up immediately instead of waiting for the next retry tick.
            scan_device_connectors(data, &device);
        })?;

    // 7. Register udev backend for hotplug (connectors AND whole GPUs)
    let udev_dispatcher = Dispatcher::new(
        udev_backend,
        move |event: UdevEvent, _, data: &mut DriftWm| match event {
            UdevEvent::Changed { device_id } => {
                let Ok(node) = DrmNode::from_dev_id(device_id) else {
                    return;
                };
                let Some(device) = data.udev_devices.get(&node).cloned() else {
                    tracing::debug!("udev change for unknown device {device_id:?}");
                    return;
                };
                tracing::debug!("Udev device changed: {device_id:?}");
                if !scan_device_connectors(data, &device) && !is_primary_device(data, node) {
                    // The kernel emits this change on resume, and it is the
                    // only suspend notification this seat gets (libseat reports
                    // no session pause for sleep). Re-read the surfaces before
                    // the next commit — with the state the kernel dropped, every
                    // page flip fails until the cable is re-plugged.
                    reinit_device_surfaces(data, &device);
                }
            }
            UdevEvent::Added { device_id, path } => {
                let Ok(node) = DrmNode::from_dev_id(device_id) else {
                    return;
                };
                if data.udev_devices.contains_key(&node) {
                    return;
                }
                tracing::info!("Udev device added: {}", path.display());
                gpu_added(data, &path);
            }
            UdevEvent::Removed { device_id } => {
                let Ok(node) = DrmNode::from_dev_id(device_id) else {
                    return;
                };
                gpu_removed(data, node);
            }
        },
    );
    event_loop.handle().register_dispatcher(udev_dispatcher)?;

    // 8. Attach every opened GPU: registers its VBlank source, scans its
    // connectors, creates outputs and queues their first frames.
    for gpu in opened {
        attach_gpu(data, gpu);
    }

    let total_surfaces: usize = data
        .udev_devices
        .values()
        .map(|d| d.0.borrow().surfaces.len())
        .sum();
    if total_surfaces == 0 {
        return Err("No GPU with connected displays found (are you running from a TTY?)".into());
    }

    Ok(())
}

/// A DRM device opened but not yet attached to the event loop or scanned for
/// outputs. `gfx` is `None` for GPUs that initialise lazily.
struct OpenedGpu {
    node: DrmNode,
    drm: DrmDevice,
    drm_notifier: DrmDeviceNotifier,
    drm_fd: DrmDeviceFd,
    gfx: Option<DeviceGfx>,
}

/// Open one DRM device (no EGL/GBM yet). Returns `None` (with a log line) on
/// any failure so callers can skip to the next candidate.
fn open_drm(session: &mut LibSeatSession, path: &Path) -> Option<OpenedGpu> {
    let open_flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;

    let node = match DrmNode::from_path(path) {
        Ok(n) => n,
        Err(e) => {
            tracing::debug!("{}: not a DRM node ({e}), skipping", path.display());
            return None;
        }
    };
    if node.ty() != NodeType::Primary {
        tracing::debug!("{}: not a primary node, skipping", path.display());
        return None;
    }

    let fd = match session.open(path, open_flags) {
        Ok(fd) => fd,
        Err(e) => {
            tracing::warn!("{}: failed to open ({e})", path.display());
            return None;
        }
    };
    let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));

    // true = release existing CRTCs for a clean modeset (avoids conflicts
    // with previous session's DRM state)
    let (drm, drm_notifier) = match DrmDevice::new(drm_fd.clone(), true) {
        Ok(pair) => pair,
        Err(e) => {
            tracing::warn!("{}: failed to create DRM device ({e})", path.display());
            return None;
        }
    };

    Some(OpenedGpu {
        node,
        drm,
        drm_notifier,
        drm_fd,
        gfx: None,
    })
}

/// Why a GPU's graphics did not come up; every failure is logged where it
/// happens.
enum GfxError {
    /// The EGL device renders in software, which the caller did not allow.
    Software,
    Failed,
}

/// Create the GBM device, probe EGL and register the render node with the GPU
/// manager.
fn init_gfx(
    gpu_manager: &mut GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>,
    node: DrmNode,
    drm_fd: &DrmDeviceFd,
    allow_software: bool,
) -> Result<DeviceGfx, GfxError> {
    let gbm = probe_gfx(node, drm_fd, allow_software)?;
    register_gfx(gpu_manager, node, gbm).ok_or(GfxError::Failed)
}

/// The slow half of GPU bring-up: open GBM, create an EGL display/context and
/// resolve the render node and formats. Touches only the DRM fd and freshly
/// created EGL/GBM objects — no shared compositor state — so it's safe to run
/// on a background thread. For a dGPU waking from PCI runtime suspend this is
/// where the time goes (power-up, and on NVIDIA a GSP firmware reload), which
/// is why `scan_device_connectors` runs it off the main thread instead of
/// blocking rendering/input on every other output while it waits.
fn probe_gfx(
    node: DrmNode,
    drm_fd: &DrmDeviceFd,
    allow_software: bool,
) -> Result<DeviceGfx, GfxError> {
    let gbm = match GbmDevice::new(drm_fd.clone()) {
        Ok(g) => g,
        Err(e) => {
            tracing::warn!("{node}: failed to create GBM device ({e})");
            return Err(GfxError::Failed);
        }
    };

    let egl_display = match unsafe { EGLDisplay::new(gbm.clone()) } {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("{node}: failed to create EGL display ({e})");
            return Err(GfxError::Failed);
        }
    };
    let software = EGLDevice::device_for_display(&egl_display).is_ok_and(|d| d.is_software());
    if !allow_software && software {
        tracing::debug!("{node}: software EGL device, skipping");
        return Err(GfxError::Software);
    }
    // High priority lets the compositor's composite preempt a
    // GPU-saturating client (shader compile, screen-share encode) instead
    // of queuing behind it. EGL_IMG_context_priority is best-effort:
    // smithay falls back to default priority if the extension is absent, and
    // some drivers (notably NVIDIA) may only partially honor it.
    let egl_context = match EGLContext::new_with_priority(&egl_display, ContextPriority::High) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("{}: failed to create EGL context ({e})", node);
            return Err(GfxError::Failed);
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
    // Under a software renderer `dmabuf_imported` stamps the client buffers it
    // adopts with the primary render node, so a filter naming that node would
    // hand the display buffers no hardware rendered.
    let scanout_node = (!software).then_some(render_node);

    // Drop the probe context before handing the GBM device to the GPU
    // manager, which creates its own EGL display + GLES renderer for the
    // render node (avoids two high-priority contexts on the same device).
    drop(egl_context);

    Ok(DeviceGfx {
        gbm,
        render_node,
        scanout_node,
        render_formats,
    })
}

/// Register an already-probed GBM device's render node with the GPU manager
/// (its own EGL display + GLES renderer). Cheap once the GPU is actually
/// awake — the slow part already happened in `probe_gfx` — so this stays on
/// the main thread. `add_node` is a no-op if another KMS device already
/// registered this render node (split-DRM boards routing through one render
/// GPU). Returns `None` (with a log line) on failure.
fn register_gfx(
    gpu_manager: &mut GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>,
    node: DrmNode,
    gfx: DeviceGfx,
) -> Option<DeviceGfx> {
    if let Err(e) = gpu_manager
        .as_mut()
        .add_node(gfx.render_node, gfx.gbm.clone())
    {
        tracing::warn!("{node}: failed to add render node to GPU manager ({e})");
        return None;
    }
    // add_node only records the node; the GLES renderer is built on first use
    // and a failure there is otherwise silent. Build it now so a broken
    // secondary GPU is rejected here instead of retried on every frame.
    if let Err(e) = gpu_manager.single_renderer(&gfx.render_node) {
        tracing::warn!(
            "{node}: GLES renderer unavailable on {} ({e:?})",
            gfx.render_node
        );
        gpu_manager.as_mut().remove_node(&gfx.render_node);
        let _ = gpu_manager.devices();
        return None;
    }
    Some(gfx)
}

/// Wire an opened GPU into the compositor: register its VBlank event source,
/// store it in `udev_devices`, and scan its connectors (creating outputs and
/// queuing their first frames).
fn attach_gpu(data: &mut DriftWm, gpu: OpenedGpu) {
    let OpenedGpu {
        node,
        drm,
        drm_notifier,
        drm_fd,
        gfx,
    } = gpu;

    log_drm_connectors(&drm);

    let device = UdevDevice(Rc::new(RefCell::new(DeviceData {
        kms_node: node,
        drm,
        drm_fd,
        gfx,
        drm_scanner: DrmScanner::new(),
        scan_retries: 0,
        software_only: false,
        surfaces: HashMap::new(),
        drm_token: None,
        rescan_on_resume: false,
    })));

    let device_for_drm = device.clone();
    let token =
        data.loop_handle
            .insert_source(drm_notifier, move |event, meta, data: &mut DriftWm| {
                let mut dev = device_for_drm.0.borrow_mut();
                let kms_node = dev.kms_node;
                let Some(render_node) = dev.gfx.as_ref().map(|g| g.render_node) else {
                    return;
                };
                match event {
                    DrmEvent::VBlank(crtc) => {
                        let key: CrtcKey = (kms_node, crtc);
                        let own_outputs = dev.surfaces.len();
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
                        data.frames_pending.remove(&key);
                        // The VBlank event itself is the proof the frame flipped —
                        // `frame_submitted` returning `Ok(None)` is a real flip that
                        // simply carries no feedback.
                        if data.lock_frame_queued.remove(&key) {
                            data.lock_frame_on_screen.insert(key);
                            data.stop_awaiting_lock_frame(&surface.output);
                        } else {
                            data.lock_frame_on_screen.remove(&key);
                        }
                        // Real VBlank beat any estimated-VBlank timer we might have armed.
                        if let Some(token) = data.estimated_vblank_timers.remove(&key) {
                            data.loop_handle.remove(token);
                        }
                        // A flip `clear` forgot still completes here, and so does an
                        // ordinary one landing between a DPMS-off request and its drain.
                        if data.dpms_off_outputs.contains(&surface.output)
                            || data.disabled_outputs.contains_key(&surface.output.name())
                        {
                            data.redraws_needed.remove(&surface.output);
                        } else if data.redraws_needed.contains(&surface.output) {
                            let shared_staging =
                                shares_staging_buffer(data, kms_node, render_node, own_outputs);
                            render_frame(
                                data,
                                surface,
                                (kms_node, crtc),
                                render_node,
                                shared_staging,
                            );
                        }
                    }
                    DrmEvent::Error(err) => {
                        tracing::error!("DRM error: {err}");
                    }
                }
            });
    match token {
        Ok(token) => device.0.borrow_mut().drm_token = Some(token),
        Err(e) => tracing::error!("Failed to register DRM event source for {node}: {e}"),
    }

    data.udev_devices.insert(node, device.clone());
    scan_device_connectors(data, &device);
}

/// Rescan a device's connectors, creating surfaces for newly connected ones
/// and tearing down disconnected ones. Shared between initial attach and
/// udev change events.
///
/// Returns whether the scan reported anything for a connector. A DRM `change`
/// uevent that reports nothing means the device was touched without a hotplug —
/// on this seat that is how a system resume arrives.
fn scan_device_connectors(data: &mut DriftWm, device: &UdevDevice) -> bool {
    let mut saw_connector_event = false;
    {
        let mut dev = device.0.borrow_mut();
        if !dev.drm.is_active() {
            // A scan now would record a new connector but create no surface for
            // it, and the scanner reports a connector only when its state
            // changes: it would stay dark until replugged.
            tracing::debug!(
                "Display change while the session is paused; scanning connectors when it resumes"
            );
            dev.rescan_on_resume = true;
            return false;
        }
        let DeviceData {
            kms_node,
            ref mut drm_scanner,
            ref mut scan_retries,
            ref mut software_only,
            ref mut drm,
            ref drm_fd,
            ref mut gfx,
            ref mut surfaces,
            ..
        } = *dev;
        let scan_result = match drm_scanner.scan_connectors(&*drm) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("Failed to scan connectors: {e}");
                return false;
            }
        };
        let mut retry = false;
        // Read just before the scan creates its first output and kept for the
        // rest of the scan: each output's first frame below can rewrite the
        // runtime state file before the next connector reads it.
        let mut saved = None;
        for scan_event in scan_result {
            saw_connector_event = true;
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
                        "Connector {}: {}-{} (CRTC {:?})",
                        if modes_changed {
                            "modes changed"
                        } else {
                            "connected"
                        },
                        connector.interface().as_str(),
                        connector.interface_id(),
                        crtc,
                    );
                    if gfx.is_none() {
                        if *software_only {
                            continue;
                        }
                        let Some(Backend::Udev(udev)) = data.backend.as_mut() else {
                            continue;
                        };
                        if !udev.gfx_probes_in_flight.contains(&kms_node) {
                            udev.gfx_probes_in_flight.insert(kms_node);
                            let sender = udev.gfx_probe_sender.clone();
                            let probe_drm_fd = drm_fd.clone();
                            std::thread::spawn(move || {
                                let gfx = probe_gfx(kms_node, &probe_drm_fd, false);
                                let _ = sender.send(GfxProbeResult {
                                    node: kms_node,
                                    gfx,
                                });
                            });
                        }
                        // Bring-up (GBM/EGL, and on a dGPU waking from runtime
                        // suspend possibly a firmware reload) runs on that
                        // worker thread so it never blocks the single event
                        // loop thread that also draws every other output and
                        // reads input. The channel handler re-scans as soon
                        // as the probe finishes; the retry timer below is
                        // just a safety net.
                        retry = true;
                        continue;
                    }
                    let Some(DeviceGfx {
                        gbm,
                        render_node,
                        scanout_node,
                        render_formats,
                    }) = gfx.as_ref()
                    else {
                        tracing::warn!("{kms_node}: graphics init failed for this connector");
                        retry = true;
                        continue;
                    };
                    let render_node = *render_node;
                    // Placeholders are retired inside output_connected, after
                    // create_surface — the sequence is synchronous within this
                    // handler, so active_output() never observes a gap.
                    let dh = data.display_handle.clone();
                    let saved = saved.get_or_insert_with(|| data.saved_camera_state());
                    if let Some(sd) = create_surface(
                        drm,
                        gbm,
                        render_formats,
                        *scanout_node,
                        kms_node,
                        &connector,
                        crtc,
                        &dh,
                        data,
                    ) {
                        surfaces.insert(crtc, sd);
                        let new_output = surfaces[&crtc].output.clone();
                        data.output_connected(&new_output, saved);
                        data.active_outputs.insert(new_output);
                        let own_outputs = surfaces.len();
                        let surface = surfaces.get_mut(&crtc).unwrap();
                        let shared_staging =
                            shares_staging_buffer(data, kms_node, render_node, own_outputs);
                        render_frame(data, surface, (kms_node, crtc), render_node, shared_staging);
                        *scan_retries = 0;
                    } else {
                        retry = true;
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
                DrmScanEvent::Disconnected {
                    crtc: Some(crtc), ..
                } => {
                    tracing::info!("Hotplug: CRTC {crtc:?} disconnected");
                    *software_only = false;
                    if let Some(surface) = surfaces.remove(&crtc) {
                        teardown_output(data, surface);
                    }
                    let key: CrtcKey = (kms_node, crtc);
                    data.frames_pending.remove(&key);
                    data.rejected_flip_retried.remove(&key);
                    data.fence_failures.remove(&key);
                    data.forget_lock_frame(key);
                    if let Some(token) = data.estimated_vblank_timers.remove(&key) {
                        data.loop_handle.remove(token);
                    }
                }
                _ => {}
            }
        }
        if surfaces.is_empty()
            && let Some(released) = gfx.as_ref().map(|g| g.render_node)
            && let Some(Backend::Udev(udev)) = data.backend.as_mut()
            && released != udev.primary_render_node
        {
            let shared = data
                .udev_devices
                .values()
                .filter(|d| !Rc::ptr_eq(&d.0, &device.0))
                .any(|d| {
                    d.0.borrow()
                        .gfx
                        .as_ref()
                        .is_some_and(|g| g.render_node == released)
                });
            if !shared {
                // Last output gone: release the rendering context. A monitor
                // plugged in later creates it again.
                tracing::info!("{kms_node}: no outputs left, releasing render node {released}");
                udev.gpu_manager.as_mut().remove_node(&released);
                let _ = udev.gpu_manager.devices();
            }
            *gfx = None;
        }
        // The scanner already recorded a failed connector as connected and
        // would never report it again (e.g. a dGPU still waking from runtime
        // suspend): forget its state and rescan shortly, a few times.
        if retry && *scan_retries < 5 && !is_primary_device(data, kms_node) {
            *scan_retries += 1;
            *drm_scanner = DrmScanner::new();
            let device = device.clone();
            let timer = Timer::from_duration(Duration::from_secs(3));
            let _ = data
                .loop_handle
                .insert_source(timer, move |_, _, data: &mut DriftWm| {
                    let alive = data
                        .udev_devices
                        .values()
                        .any(|d| Rc::ptr_eq(&d.0, &device.0));
                    if alive {
                        scan_device_connectors(data, &device);
                    }
                    TimeoutAction::Drop
                });
        }
    }
    // Notify output management clients after connector changes; heads span
    // every device, so aggregate across all of them.
    let head_state = collect_all_head_states(data);
    driftwm::protocols::output_management::notify_changes::<DriftWm>(
        &mut data.output_management_state,
        head_state,
    );
    saw_connector_event
}

/// Whether `kms_node` is the device chosen at start-up to render. Its outputs
/// keep the plain failure handling — one retry of a rejected flip, the last
/// frame left on screen, an output that failed to come up dark until it is
/// re-plugged — so a machine with one GPU never runs the recovery machinery
/// that exists for the outputs of other GPUs.
fn is_primary_device(data: &DriftWm, kms_node: DrmNode) -> bool {
    matches!(&data.backend, Some(Backend::Udev(udev)) if udev.primary_kms_node == kms_node)
}

/// Re-read the CRTC state of every surface on a device, without tearing the
/// outputs down. The resume path the session notifier would have taken.
fn reinit_device_surfaces(data: &mut DriftWm, device: &UdevDevice) {
    let mut dev = device.0.borrow_mut();
    let DeviceData { drm, surfaces, .. } = &mut *dev;
    if !drm.is_active() || surfaces.is_empty() {
        return;
    }
    tracing::info!("DRM device changed without a connector change; re-initialising output state");
    for surface in surfaces.values_mut() {
        reset_surface_state(surface);
        surface.frame_failures = 0;
        data.redraws_needed.insert(surface.output.clone());
    }
}

/// A whole GPU appeared at runtime (eGPU dock, driver rebind): open it and
/// light up its outputs (graphics init happens on the first connected output).
fn gpu_added(data: &mut DriftWm, path: &Path) {
    if !matches!(data.backend, Some(Backend::Udev(_)))
        || data.config.backend.gpus == GpuScope::RenderOnly
    {
        return;
    }
    let Some(session) = data.session.as_mut() else {
        return;
    };
    let Some(gpu) = open_drm(session, path) else {
        return;
    };
    attach_gpu(data, gpu);
}

/// A whole GPU disappeared: tear down its outputs, drop its event source and
/// (unless shared or primary) its renderer.
fn gpu_removed(data: &mut DriftWm, node: DrmNode) {
    let Some(device) = data.udev_devices.remove(&node) else {
        tracing::debug!("udev removal for unknown device {node}");
        return;
    };
    tracing::info!("GPU removed: {node}");

    let (surfaces, token, render_node) = {
        let mut dev = device.0.borrow_mut();
        let surfaces: Vec<(crtc::Handle, SurfaceData)> = dev.surfaces.drain().collect();
        let render_node = dev.gfx.as_ref().map(|g| g.render_node);
        (surfaces, dev.drm_token.take(), render_node)
    };
    if let Some(token) = token {
        data.loop_handle.remove(token);
    }

    for (crtc, surface) in surfaces {
        let key: CrtcKey = (node, crtc);
        data.frames_pending.remove(&key);
        data.fence_failures.remove(&key);
        data.forget_lock_frame(key);
        if let Some(t) = data.estimated_vblank_timers.remove(&key) {
            data.loop_handle.remove(t);
        }
        teardown_output(data, surface);
    }

    // On split-DRM boards several KMS devices can route to one render node;
    // only release the render node with its last KMS device.
    let render_node_still_used = render_node.is_none_or(|rn| {
        data.udev_devices.values().any(|d| {
            d.0.borrow()
                .gfx
                .as_ref()
                .is_some_and(|g| g.render_node == rn)
        })
    });
    if let Some(Backend::Udev(udev)) = data.backend.as_mut()
        && let Some(render_node) = render_node
        && !render_node_still_used
    {
        if render_node == udev.primary_render_node {
            // We can't render without the primary GPU (no promotion of a new
            // primary — surviving outputs go dark until restart).
            // Withdraw the dmabuf global, which advertised the dead node, so new
            // clients don't allocate on it (delayed destroy, like output
            // globals).
            tracing::error!(
                "Primary render GPU {render_node} removed — rendering is unavailable \
                 until restart"
            );
            if let Some(global) = data.dmabuf_global.take() {
                data.dmabuf_state
                    .disable_global::<DriftWm>(&data.display_handle, &global);
                let timer = Timer::from_duration(Duration::from_secs(10));
                let _ = data
                    .loop_handle
                    .insert_source(timer, move |_, _, data: &mut DriftWm| {
                        let dh = data.display_handle.clone();
                        data.dmabuf_state.destroy_global::<DriftWm>(&dh, global);
                        TimeoutAction::Drop
                    });
            }
            data.render_device = None;
            data.render_dmabuf_formats = None;
            // Retracts nothing from clients: it only stops later frames from
            // sending a feedback that names the dead node.
            for device in data.udev_devices.values() {
                for surface in device.0.borrow_mut().surfaces.values_mut() {
                    surface.dmabuf_feedback = None;
                }
            }
        }
        udev.gpu_manager.as_mut().remove_node(&render_node);
        // Trigger re-enumeration so the manager actually drops the device.
        let _ = udev.gpu_manager.devices();
    }

    let head_state = collect_all_head_states(data);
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

/// Build the DRM compositor for an already-created surface. Split out of
/// `create_surface` so `rebuild_surface_compositor` can replace a live output's
/// compositor without touching the `Output` or its clients.
#[allow(clippy::too_many_arguments)]
fn build_compositor(
    output: &Output,
    drm: &mut DrmDevice,
    gbm: &GbmDevice<DrmDeviceFd>,
    render_formats: &[Format],
    scanout_node: Option<DrmNode>,
    drm_surface: smithay::backend::drm::DrmSurface,
    crtc: crtc::Handle,
    mode: control::Mode,
    connector: connector::Handle,
) -> Option<GbmDrmCompositor> {
    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    // The exporter's import filter: only buffers from the scan-out node may go
    // to a plane directly; `None` allows none.
    match DrmCompositor::new(
        output,
        drm_surface,
        None,
        allocator.clone(),
        GbmFramebufferExporter::new(gbm.clone(), scanout_node.into()),
        SUPPORTED_COLOR_FORMATS.iter().copied(),
        render_formats.iter().copied(),
        drm.cursor_size(),
        Some(gbm.clone()),
    ) {
        Ok(c) => Some(c),
        Err(e) => {
            // DrmCompositor::new consumes the surface on error — recreate it.
            // Retry with Modifier::Invalid (implicit) only, which is the most
            // compatible option (lets the driver pick the layout).
            tracing::warn!("DrmCompositor failed ({e:?}), retrying with implicit modifier");

            let fallback_surface = match drm.create_surface(crtc, mode, &[connector]) {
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
                output,
                fallback_surface,
                None,
                allocator,
                GbmFramebufferExporter::new(gbm.clone(), scanout_node.into()),
                SUPPORTED_COLOR_FORMATS.iter().copied(),
                fallback_formats,
                drm.cursor_size(),
                Some(gbm.clone()),
            ) {
                Ok(c) => Some(c),
                Err(e2) => {
                    tracing::error!("DrmCompositor failed even with implicit modifier: {e2:?}");
                    None
                }
            }
        }
    }
}

/// Dmabuf feedback for a freshly built compositor, or `None` on a device
/// without a scan-out node or when the primary renderer isn't available to
/// describe its formats.
fn surface_dmabuf_feedback_for(
    state: &mut DriftWm,
    compositor: &GbmDrmCompositor,
    scanout_node: Option<DrmNode>,
    kms_node: DrmNode,
    connector_name: &str,
) -> Option<SurfaceDmabufFeedback> {
    let scanout_node = scanout_node?;
    let Some(Backend::Udev(udev)) = state.backend.as_mut() else {
        return None;
    };
    let primary_render_node = udev.primary_render_node;
    let Ok(renderer) = udev.gpu_manager.single_renderer(&primary_render_node) else {
        return None;
    };
    let primary_formats = renderer.dmabuf_formats();
    drop(renderer);
    match surface_dmabuf_feedback(
        compositor,
        &udev.default_dmabuf_feedback,
        primary_formats,
        primary_render_node,
        scanout_node,
        kms_node,
    ) {
        Ok(f) => Some(f),
        Err(e) => {
            tracing::warn!("Failed to build dmabuf feedback for {connector_name}: {e}");
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn create_surface(
    drm: &mut DrmDevice,
    gbm: &GbmDevice<DrmDeviceFd>,
    render_formats: &[Format],
    scanout_node: Option<DrmNode>,
    kms_node: DrmNode,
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
            make,
            model,
            serial_number,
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

    let compositor = build_compositor(
        &output,
        drm,
        gbm,
        render_formats,
        scanout_node,
        drm_surface,
        crtc,
        mode,
        connector.handle(),
    )?;

    let gamma_props = GammaProps::new(drm, crtc);
    if gamma_props.is_none() {
        tracing::info!(
            "GAMMA_LUT atomic property unavailable on CRTC {crtc:?} — falling back to legacy \
             drmModeCrtcSetGamma ioctl. Driver may not expose GAMMA_LUT/GAMMA_LUT_SIZE properties."
        );
    }

    let dmabuf_feedback =
        surface_dmabuf_feedback_for(state, &compositor, scanout_node, kms_node, &connector_name);

    // Created only after every fallible step: a late failure returns no
    // `SurfaceData`, so no teardown would ever disable the global, and clients
    // would see a phantom monitor until restart, one more per retry scan.
    let global = output.create_global::<DriftWm>(dh);
    state.output_globals.insert(output.name(), global);
    let mut surface = SurfaceData {
        compositor,
        output,
        connector: connector.handle(),
        gamma_props,
        pending_gamma_change: None,
        dmabuf_feedback,
        frame_failures: 0,
        rebuild_requested: false,
        last_rebuild_at: None,
        direct_scanout: false,
        scanout_refused: false,
    };
    // A CRTC keeps the ramp of the monitor that used it last, which would tint
    // this one until a gamma client sets its own.
    reset_gamma(&mut surface, drm, crtc);
    Some(surface)
}

/// Put `surface`'s CRTC back on the identity ramp. A CRTC with no LUT has
/// nothing to reset, and `apply_gamma` would warn about it.
fn reset_gamma(surface: &mut SurfaceData, drm: &DrmDevice, crtc: crtc::Handle) {
    use smithay::reexports::drm::control::Device as _;
    let has_lut = surface.gamma_props.is_some()
        || drm.get_crtc(crtc).is_ok_and(|info| info.gamma_length() > 0);
    if has_lut && apply_gamma(surface, drm, crtc, None).is_none() {
        tracing::debug!("Output {}: could not reset gamma", surface.output.name());
    }
}

/// Drop everything bound to a disconnected output.
///
/// The backend-independent policy (client leaves, capture/grab/fullscreen
/// cleanup, placeholder-vs-drop split) lives in [`DriftWm::output_disconnected`].
/// Here we own the two udev-side pieces: the `wl_output` global teardown, run
/// *after* the policy so every client-facing leave is sent while the global is
/// still valid, and the `active_outputs` removal, symmetric with its insert.
///
/// A head that was off already ran the policy and retired its global, so it
/// is only forgotten, with the mode change waiting for it: tearing it down
/// again would repeat the client leaves and time a second removal.
fn teardown_output(data: &mut DriftWm, surface: SurfaceData) {
    let SurfaceData { output, .. } = surface;
    let name = output.name();
    if data.disabled_outputs.remove(&name).is_some() {
        data.pending_mode_changes.remove(&name);
        return;
    }

    // Off heads keep their SurfaceData, so the surface count says nothing
    // about how many outputs remain. A placeholder is a mapped output, and
    // every GPU's outputs are in the one space.
    let is_last = data.space.outputs().count() <= 1;
    data.output_disconnected(&output, is_last);
    if let Some(global) = data.output_globals.remove(&name) {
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
fn wait_for_fence(data: &mut DriftWm, key: CrtcKey, sync: &SyncPoint, output: &Output) {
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
    let failures = data.fence_failures.get(&key).copied().unwrap_or(0);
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
        data.fence_failures.insert(key, failures + 1);
    } else {
        data.fence_failures.remove(&key);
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

/// Re-read a surface's CRTC state and drop its present buffers. This is the
/// same reset `SessionEvent::ActivateSession` performs: `DrmSurface::reset_state`
/// re-creates the mode property blob "which might got lost after suspend/resume"
/// (smithay's words), and the next commit becomes a full modeset.
fn reset_surface_state(surface: &mut SurfaceData) {
    tracing::info!(
        "output {}: re-initialising surface state",
        surface.output.name()
    );
    if let Err(e) = surface.compositor.reset_state() {
        tracing::warn!(
            "output {}: failed to reset DRM surface state: {e}",
            surface.output.name()
        );
    }
    surface.compositor.reset_buffers();
}

/// Walk the stale-surface recovery ladder after a commit failed.
///
/// This seat never receives a `PauseSession`/`ActivateSession` for a system
/// suspend (libseat's logind backend only reports device pauses), so the
/// compositor can wake up with a CRTC the kernel no longer has configured. Every
/// commit then fails with EINVAL and the output stays frozen until the cable is
/// re-plugged. Count consecutive failures, re-initialise the surface once they
/// look systemic, and rebuild it if that doesn't take.
fn on_frame_failure(data: &mut DriftWm, surface: &mut SurfaceData) {
    surface.frame_failures = surface.frame_failures.saturating_add(1);
    match frame_recovery(surface.frame_failures) {
        FrameRecovery::KeepTrying => {}
        FrameRecovery::ResetState => reset_surface_state(surface),
        FrameRecovery::Rebuild => {
            let now = data.start_time.elapsed();
            if surface
                .last_rebuild_at
                .is_none_or(|last| now.saturating_sub(last) >= REBUILD_RETRY_INTERVAL)
            {
                tracing::warn!(
                    "output {}: commits still failing after a state reset; rebuilding the surface",
                    surface.output.name()
                );
                surface.rebuild_requested = true;
                surface.last_rebuild_at = Some(now);
            } else {
                // Re-marking here would keep a dead output composing every
                // refresh; the next damage tries again instead.
                surface.frame_failures = 0;
                return;
            }
        }
    }
    // `render_frame` drained `redraws_needed` before compositing, so an
    // unqueued frame has nothing left to retry it on.
    data.redraws_needed.insert(surface.output.clone());
}

/// What the nth consecutive failed commit should trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameRecovery {
    KeepTrying,
    ResetState,
    Rebuild,
}

fn frame_recovery(consecutive_failures: u8) -> FrameRecovery {
    match consecutive_failures {
        STALE_SURFACE_FAILURES => FrameRecovery::ResetState,
        REBUILD_SURFACE_FAILURES => FrameRecovery::Rebuild,
        _ => FrameRecovery::KeepTrying,
    }
}

/// Rebuild a live output's DRM surface, swapchain and compositor in place,
/// keeping the `Output` and its `wl_output` global so clients see no disconnect.
/// Returns `false` without touching the surface if the connector is gone or the
/// rebuild fails — a hotplug still recovers those normally.
#[allow(clippy::too_many_arguments)]
fn rebuild_surface_compositor(
    data: &mut DriftWm,
    drm: &mut DrmDevice,
    gbm: &GbmDevice<DrmDeviceFd>,
    render_formats: &[Format],
    scanout_node: Option<DrmNode>,
    kms_node: DrmNode,
    crtc: crtc::Handle,
    surface: &mut SurfaceData,
) -> bool {
    use smithay::reexports::drm::control::Device as _;

    let name = surface.output.name();
    let Ok(connector) = drm.get_connector(surface.connector, false) else {
        tracing::warn!("cannot rebuild {name}: connector no longer exists");
        return false;
    };
    if connector.state() != connector::State::Connected {
        tracing::warn!("cannot rebuild {name}: connector disconnected");
        return false;
    }

    let mode = surface.compositor.pending_mode();
    let drm_surface = match drm.create_surface(crtc, mode, &[connector.handle()]) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("cannot rebuild {name}: failed to create DRM surface: {e}");
            return false;
        }
    };
    let Some(compositor) = build_compositor(
        &surface.output,
        drm,
        gbm,
        render_formats,
        scanout_node,
        drm_surface,
        crtc,
        mode,
        connector.handle(),
    ) else {
        tracing::warn!("cannot rebuild {name}: failed to build compositor");
        return false;
    };

    tracing::info!("output {name}: surface rebuilt");
    surface.compositor = compositor;
    surface.frame_failures = 0;
    surface.rebuild_requested = false;
    surface.direct_scanout = false;
    surface.dmabuf_feedback =
        surface_dmabuf_feedback_for(data, &surface.compositor, scanout_node, kms_node, &name);

    // The rebuild's first commit is a full modeset, which resets the CRTC gamma.
    if let Some(ramp) = surface.pending_gamma_change.take() {
        if apply_gamma(surface, drm, crtc, ramp.as_deref()).is_none() {
            tracing::warn!("failed to re-apply gamma after rebuilding {name}");
        }
    } else if let Some(gp) = &mut surface.gamma_props
        && gp.has_previous_blob()
        && gp.restore_gamma(drm).is_none()
    {
        tracing::warn!("failed to restore gamma after rebuilding {name}");
    }

    data.frames_pending.remove(&(kms_node, crtc));
    data.redraws_needed.insert(surface.output.clone());
    true
}

/// Whether this frame composites on one GPU and scans out on another.
fn cross_gpu_frame(data: &DriftWm, render_node: DrmNode) -> bool {
    matches!(
        data.backend.as_ref(),
        Some(Backend::Udev(udev)) if udev.primary_render_node != render_node
    )
}

/// Whether another output may draw through the staging buffer this frame's
/// PRIME copy reads. The buffer is cached per (render node, target node) pair
/// and nothing orders the next draw after the previous copy's read, so every
/// output on the node counts whatever its size or state: over-counting only adds
/// a wait. A lone output is exempt: its next frame follows its own flip, which
/// waits for the copy's fence. `own_outputs` is the caller's device's surface
/// count, passed in because that device is already borrowed.
fn shares_staging_buffer(
    data: &DriftWm,
    kms_node: DrmNode,
    render_node: DrmNode,
    own_outputs: usize,
) -> bool {
    if !cross_gpu_frame(data, render_node) {
        return false;
    }
    let others: usize = data
        .udev_devices
        .iter()
        .filter(|(node, _)| **node != kms_node)
        .map(|(_, device)| {
            let dev = device.0.borrow();
            match dev.gfx.as_ref() {
                Some(gfx) if gfx.render_node == render_node => dev.surfaces.len(),
                _ => 0,
            }
        })
        .sum();
    own_outputs + others > 1
}

/// Render a single frame and queue it to the DRM compositor. `render_node` is
/// the owning device's render node, deciding same-GPU vs cross-GPU rendering.
/// `shared_staging` (see `shares_staging_buffer`) says the frame's PRIME copy
/// shares smithay's staging buffer and must be waited for.
fn render_frame(
    data: &mut DriftWm,
    surface: &mut SurfaceData,
    key: CrtcKey,
    render_node: DrmNode,
    shared_staging: bool,
) {
    render_frame_inner(data, surface, key, render_node, shared_staging);
    // Read by the compositing code to skip blur; must not leak into
    // primary-GPU-only renders (IPC screenshots) that run between frames.
    set_frame_cross_gpu(data, false);
}

/// Mark the frame being drawn as cross-GPU or not, for the compositing code
/// (`frame_is_cross_gpu`, blur) and for bridged draws (`CROSS_GPU_FRAME`,
/// their damage quad).
fn set_frame_cross_gpu(data: &mut DriftWm, cross_gpu: bool) {
    data.render.frame_is_cross_gpu = cross_gpu;
    crate::render::CROSS_GPU_FRAME.set(cross_gpu);
}

fn render_frame_inner(
    data: &mut DriftWm,
    surface: &mut SurfaceData,
    key: CrtcKey,
    render_node: DrmNode,
    shared_staging: bool,
) {
    #[cfg(feature = "profile-with-tracy")]
    let _span = tracy_client::span!("udev::render_frame");

    // The output handle is ref-counted; owning a clone keeps the rest of the
    // function free to mutate `surface` (the failure ladder writes
    // `frame_failures` / `rebuild_requested` there).
    let output = surface.output.clone();
    let output = &output;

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
        surface.compositor.reset_buffer_ages();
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
            surface.compositor.reset_buffer_ages();
        }
    }

    // Read before the backend is taken out below.
    let on_primary_device = is_primary_device(data, key.0);

    // Take the backend out to split the borrow from state, then grab a
    // MultiRenderer for the whole frame. Same GPU: plain single_renderer.
    // Output on another GPU: render on the primary, copy to the scanout GPU
    // in the compositor's framebuffer format (implicit PRIME).
    let mut backend = data.backend.take().unwrap();
    let Backend::Udev(udev) = &mut backend else {
        data.backend = Some(backend);
        return;
    };
    set_frame_cross_gpu(data, render_node != udev.primary_render_node);
    let renderer = if render_node == udev.primary_render_node {
        udev.gpu_manager.single_renderer(&udev.primary_render_node)
    } else {
        udev.gpu_manager.renderer(
            &udev.primary_render_node,
            &render_node,
            surface.compositor.format(),
        )
    };
    let mut renderer = match renderer {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("Failed to acquire renderer for {render_node}: {e:?}");
            data.backend = Some(backend);
            queue_estimated_vblank_timer(data, output, key);
            return;
        }
    };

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
        &mut renderer,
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
    let elements = crate::render::compose_frame(data, &mut renderer, output, cursor_elements);

    // Overlay planes are left off — they cause hard-to-diagnose flicker on some
    // hardware. disable_hardware_cursor composites the cursor into the frame instead
    // of using the KMS cursor plane: a workaround for NVIDIA, where a system-memory
    // cursor buffer can't be scanned out (stutter/tearing), while keeping direct
    // scanout for fullscreen apps.
    //
    // Also skip cursor plane scanout when the cursor is dimmed: smithay's cursor plane
    // cache is keyed by element id + commit and ignores alpha, so a 1.0 → <1.0 change
    // reuses the previously-drawn opaque buffer. GPU compositing reapplies alpha.
    let conceals_canvas = data.fullscreen_conceals_canvas(output);
    if !conceals_canvas {
        surface.scanout_refused = false;
    }
    let fullscreen_window_drawn = !data.visually_fullscreen_windows_on(output).is_empty();
    let overlay_layer_mapped = smithay::desktop::layer_map_for_output(output)
        .layers_on(smithay::wayland::shell::wlr_layer::Layer::Overlay)
        .any(crate::state::layer_is_mapped);
    let modeset_pending = surface.compositor.surface().commit_pending();
    let mut frame_flags = primary_plane_flags(
        data.config.backend.disable_direct_scanout,
        conceals_canvas,
        fullscreen_window_drawn,
        overlay_layer_mapped,
        lock_frame,
        surface.scanout_refused,
        modeset_pending,
    );
    if cursor_alpha >= 1.0 && !data.config.backend.disable_hardware_cursor {
        frame_flags |= FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
    }

    // Render via DRM compositor (latency-sensitive — do first)
    #[cfg(feature = "profile-with-tracy")]
    let _composite_span = tracy_client::span!("udev::compositor_render_frame");
    let render_result = surface.compositor.render_frame(
        &mut renderer,
        &elements,
        [0.0f32, 0.0, 0.0, 1.0],
        frame_flags,
    );
    #[cfg(feature = "profile-with-tracy")]
    drop(_composite_span);

    // CPU-wait on the GPU fence when KMS can't gate the flip on it
    // (typical on NVIDIA — EGL fence isn't exportable as IN_FENCE_FD).
    // Config flag forces the wait even when smithay says it's not needed;
    // `shared_staging` needs it because the next output's frame may reuse this
    // one's intermediate copy buffer before the copy finishes reading it.
    if let Ok(ref rr) = render_result
        && (rr.needs_sync() || data.config.backend.wait_for_frame_completion || shared_staging)
        && let PrimaryPlaneElement::Swapchain(ref element) = rr.primary_element
    {
        // `has_fence` distinguishes a real wait from the fenceless case, which
        // reports needs_sync but blocks on nothing — without it a smoke test
        // reads a permanent no-op as "the path is exercised".
        tracing::debug!(
            "Fence wait: needs_sync={}, force={}, shared_staging={}, has_fence={}",
            rr.needs_sync(),
            data.config.backend.wait_for_frame_completion,
            shared_staging,
            element.sync.contains_fence(),
        );
        wait_for_fence(data, key, &element.sync, output);
    }

    match render_result {
        Ok(render_result) => {
            let client_buffer_on_primary = matches!(
                render_result.primary_element,
                PrimaryPlaneElement::Element(_)
            );
            crate::render::update_primary_scanout_output(data, output, &render_result.states);
            // Composited for one modeset frame only; feedback now would reallocate clients twice.
            if !modeset_pending && let Some(surface_feedback) = surface.dmabuf_feedback.as_ref() {
                crate::render::send_dmabuf_feedbacks(
                    data,
                    output,
                    surface_feedback,
                    &render_result.states,
                );
            }
            let feedback =
                crate::render::take_presentation_feedback(data, output, &render_result.states);
            let queue_result = {
                #[cfg(feature = "profile-with-tracy")]
                let _span = tracy_client::span!("udev::queue_frame");
                surface.compositor.queue_frame(feedback)
            };
            match queue_result {
                Ok(()) => {
                    surface.frame_failures = 0;
                    surface.direct_scanout = client_buffer_on_primary;
                    data.frames_pending.insert(key);
                    data.rejected_flip_retried.remove(&key);
                    if lock_frame {
                        data.lock_frame_queued.insert(key);
                    } else {
                        data.lock_frame_queued.remove(&key);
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
                    surface.direct_scanout = client_buffer_on_primary;
                    if lock_frame && data.lock_frame_on_screen.contains(&key) {
                        data.stop_awaiting_lock_frame(output);
                    }
                    queue_estimated_vblank_timer(data, output, key);
                }
                Err(e) => {
                    tracing::warn!("Failed to queue frame: {e:?}");
                    surface.direct_scanout = false;
                    if client_buffer_on_primary {
                        surface.scanout_refused = true;
                        tracing::warn!(
                            "output {}: the kernel refused a client buffer on the primary plane; \
                             its fullscreen window is composited from here on",
                            output.name()
                        );
                        // The composited frame is what unfreezes the output, so it
                        // comes at the next refresh even when the one-retry bound
                        // for rejected flips is already spent.
                        data.redraws_needed.insert(output.clone());
                    }
                    if flip_rejected(&e) {
                        // Smithay advanced its damage and buffer ages before the
                        // commit failed and nothing rewinds them, so this frame's
                        // damage is lost unless the next one repaints everything.
                        //
                        // The result still holds the failed swapchain slot, and a
                        // held slot is evicted rather than reset to age 0, which
                        // would allocate a new buffer on every failure.
                        drop(render_result);
                        surface.compositor.reset_buffer_ages();
                        if data.rejected_flip_retried.insert(key) {
                            data.redraws_needed.insert(output.clone());
                        }
                    }
                    retry_dropped_lock_frame(data, output);
                    queue_estimated_vblank_timer(data, output, key);
                    if !on_primary_device {
                        on_frame_failure(data, surface);
                    }
                }
            }
        }
        Err(e) => {
            tracing::warn!("Render frame error: {e:?}");
            surface.direct_scanout = false;
            retry_dropped_lock_frame(data, output);
            queue_estimated_vblank_timer(data, output, key);
            if !on_primary_device {
                on_frame_failure(data, surface);
            }
        }
    }

    // Fulfill capture requests after main render
    #[cfg(feature = "profile-with-tracy")]
    let _captures_span = tracy_client::span!("udev::captures");
    // Captures always run on the primary GPU: on a cross-GPU MultiRenderer,
    // bind/create_buffer target the scanout GPU, which can't bind client
    // buffers allocated on the render GPU, and cached capture textures would
    // hop between GL contexts.
    if data.render.frame_is_cross_gpu {
        // The elements above are typed to the cross-GPU renderer, whose
        // bind/create_buffer target the scanout GPU — which can't bind client
        // buffers allocated on the render GPU. They still tell what changed,
        // so the parked output captures are judged on them; the output is
        // recomposed on a primary-only renderer only for a capture of it that
        // was promoted or is a session's first, or a wlr copy, and a window
        // capture needs that renderer alone.
        crate::render::promote_output_captures(data, output, &elements);
        drop(elements);
        drop(renderer);
        let work = crate::render::capture_work_pending(data, output);
        if work.output || work.toplevel {
            set_frame_cross_gpu(data, false);
            match udev.gpu_manager.single_renderer(&udev.primary_render_node) {
                Ok(mut primary) => {
                    if work.output {
                        let cursor = crate::render::build_cursor_elements(
                            data,
                            &mut primary,
                            output,
                            cursor_camera,
                            cursor_zoom,
                            output.current_scale().fractional_scale(),
                            cursor_alpha,
                        );
                        let elements =
                            crate::render::compose_frame(data, &mut primary, output, cursor);
                        crate::render::render_screencopy(data, &mut primary, output, &elements);
                        crate::render::render_capture_frames(data, &mut primary, output, &elements);
                    }
                    crate::render::render_toplevel_captures(data, &mut primary, output);
                }
                Err(e) => tracing::warn!("Capture skipped, primary renderer unavailable: {e:?}"),
            }
        }
    } else {
        run_captures(data, &mut renderer, output, &elements);
        drop(elements);
        drop(renderer);
    }
    #[cfg(feature = "profile-with-tracy")]
    drop(_captures_span);

    // The renderer (borrowing the backend's GPU manager) is gone by now; put
    // the backend back on state.
    data.backend = Some(backend);
    finish_frame(data, output);

    #[cfg(feature = "profile-with-tracy")]
    {
        drop(_span);
        tracy_client::Client::running().map(|c| c.frame_mark());
    }
}

fn run_captures<R: crate::render::DriftRenderer>(
    data: &mut DriftWm,
    renderer: &mut R,
    output: &Output,
    elements: &[crate::render::OutputRenderElements<R>],
) where
    crate::render::OutputRenderElements<R>: smithay::backend::renderer::element::RenderElement<R>,
{
    crate::render::render_screencopy(data, renderer, output, elements);
    crate::render::promote_output_captures(data, output, elements);
    crate::render::render_capture_frames(data, renderer, output, elements);
    crate::render::render_toplevel_captures(data, renderer, output);
}

/// Bookkeeping after a frame's GPU work is done and the backend is back on
/// state.
fn finish_frame(data: &mut DriftWm, output: &Output) {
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

/// The primary-plane flags of a frame: a client buffer may go on the plane only
/// for a fullscreen window that conceals the canvas, outside a lock frame, while
/// the output has no refusal on record, and never on a frame that carries a
/// pending modeset. smithay tests that frame's plane assignment without allowing
/// the modeset, so the test fails, and it keeps the buffer marked as failed for
/// as long as the buffer's properties stay the same. Both flags or neither:
/// smithay tries no plane unless the set holds one of its `ALLOW_SCANOUT` flags,
/// which `_ANY` is not, and `_ANY` lets a buffer differ from the swapchain format.
///
/// smithay tries whichever element is left last. Under a cover that draws no
/// client window (a suspended stand-in, or a frozen picture whose window is gone)
/// that is an overlay surface or a cursor, and an opaque overlay surface covering
/// the output takes the window's place. So the cover has to be a drawn client
/// window, and no overlay-layer surface may be mapped on the output.
fn primary_plane_flags(
    disabled: bool,
    fullscreen_conceals_canvas: bool,
    fullscreen_window_drawn: bool,
    overlay_layer_mapped: bool,
    lock_frame: bool,
    refused: bool,
    modeset_pending: bool,
) -> FrameFlags {
    if !disabled
        && fullscreen_conceals_canvas
        && fullscreen_window_drawn
        && !overlay_layer_mapped
        && !lock_frame
        && !refused
        && !modeset_pending
    {
        FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY
    } else {
        FrameFlags::empty()
    }
}

/// Wake the VBlank-driven loop at ~one refresh period when queue_frame returned
/// EmptyFrame, so ongoing animations keep ticking. Idempotent per CRTC.
fn queue_estimated_vblank_timer(data: &mut DriftWm, output: &Output, key: CrtcKey) {
    if data.estimated_vblank_timers.contains_key(&key) {
        return;
    }
    let timer = Timer::from_duration(crate::state::output_refresh_interval(output));
    match data
        .loop_handle
        .insert_source(timer, move |_, _, data: &mut DriftWm| {
            data.estimated_vblank_timers.remove(&key);
            TimeoutAction::Drop
        }) {
        Ok(tok) => {
            data.estimated_vblank_timers.insert(key, tok);
        }
        Err(e) => tracing::warn!("Failed to insert estimated VBlank timer: {e:?}"),
    }
}

use driftwm::protocols::output_management::{ModeInfo, OutputHeadState};

/// Apply queued mode changes for outputs on this device via
/// `DrmCompositor::use_mode`; entries for other devices' outputs are returned
/// unclaimed. Intents for disabled heads are not passed in: they stay queued
/// for the drain after re-enable. Safe with a page flip in flight: `use_mode`
/// only validates (TEST_ONLY commit) and stages the mode; the real modeset
/// lands with the next frame commit.
fn apply_pending_mode_changes(
    drm: &DrmDevice,
    surfaces: &mut HashMap<crtc::Handle, SurfaceData>,
    data: &mut DriftWm,
    pending: HashMap<String, crate::state::ModeIntent>,
) -> HashMap<String, crate::state::ModeIntent> {
    use smithay::reexports::drm::control::Device as ControlDevice;

    let mut unclaimed = HashMap::new();
    for (name, intent) in pending {
        let Some((_, surface)) = surfaces.iter_mut().find(|(_, s)| s.output.name() == name) else {
            unclaimed.insert(name, intent);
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
                data.output_geometry_changed(&surface.output);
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
    unclaimed
}

/// Aggregate wlr-output-management head state across every DRM device.
fn collect_all_head_states(data: &DriftWm) -> HashMap<String, OutputHeadState> {
    let mut head_state = HashMap::new();
    for device in data.udev_devices.values() {
        let dev = device.0.borrow();
        head_state.extend(collect_output_state_from_surfaces(
            data,
            &dev.surfaces,
            &dev.drm,
        ));
    }
    head_state
}

fn collect_output_state_from_surfaces(
    data: &DriftWm,
    surfaces: &HashMap<crtc::Handle, SurfaceData>,
    drm: &DrmDevice,
) -> HashMap<String, OutputHeadState> {
    use smithay::reexports::drm::control::Device as ControlDevice;
    let mut result = HashMap::new();
    for surface in surfaces.values() {
        let modes: Vec<ModeInfo> = match ControlDevice::get_connector(drm, surface.connector, false)
        {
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
        result.insert(
            surface.output.name(),
            data.output_head_state(&surface.output, modes),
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

    #[test]
    fn only_a_concealing_fullscreen_window_with_nothing_against_it_may_scan_out() {
        let allowed =
            FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY;
        let none = FrameFlags::empty();
        // (disabled, fullscreen conceals canvas, fullscreen window drawn,
        //  overlay layer mapped, lock frame, refused, modeset pending)
        let table = [
            ((false, true, true, false, false, false, false), allowed),
            ((true, true, true, false, false, false, false), none),
            ((false, false, true, false, false, false, false), none),
            ((false, true, false, false, false, false, false), none),
            ((false, true, true, true, false, false, false), none),
            ((false, true, true, false, true, false, false), none),
            ((false, true, true, false, false, true, false), none),
            ((false, true, true, false, false, false, true), none),
        ];
        for (inputs, flags) in table {
            let (disabled, conceals, drawn, overlay, lock_frame, refused, modeset) = inputs;
            assert_eq!(
                primary_plane_flags(
                    disabled, conceals, drawn, overlay, lock_frame, refused, modeset
                ),
                flags,
                "{inputs:?}"
            );
        }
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

    /// The ladder spends each of its two escapes exactly once: a reset after a
    /// few failures, a rebuild only if the reset did not take. Any other count
    /// keeps retrying (and the rebuild cool-down handles a surface that can
    /// never come back, so the counter is allowed to saturate).
    #[test]
    fn recovery_ladder_escalates_once_per_threshold() {
        assert_eq!(frame_recovery(0), FrameRecovery::KeepTrying);
        assert_eq!(
            frame_recovery(STALE_SURFACE_FAILURES - 1),
            FrameRecovery::KeepTrying
        );
        assert_eq!(
            frame_recovery(STALE_SURFACE_FAILURES),
            FrameRecovery::ResetState
        );
        assert_eq!(
            frame_recovery(REBUILD_SURFACE_FAILURES - 1),
            FrameRecovery::KeepTrying
        );
        assert_eq!(
            frame_recovery(REBUILD_SURFACE_FAILURES),
            FrameRecovery::Rebuild
        );
        assert_eq!(frame_recovery(u8::MAX), FrameRecovery::KeepTrying);
    }
}
