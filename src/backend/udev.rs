mod fence;
mod frame;
mod input;
mod modes;
mod recovery;
mod surface;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use smithay::{
    backend::{
        allocator::{
            Format, Modifier,
            gbm::{GbmAllocator, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmError, DrmEvent, DrmNode, NodeType,
            compositor::DrmCompositor, exporter::gbm::GbmFramebufferExporter,
        },
        egl::{EGLContext, EGLDevice, EGLDisplay, context::ContextPriority},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            ImportDma, RendererSuper,
            gles::GlesRenderer,
            multigpu::{GpuManager, MultiFrame, MultiRenderer, gbm::GbmGlesBackend},
        },
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{self, UdevBackend, UdevEvent},
    },
    output::{Mode, Output, Subpixel},
    reexports::{
        calloop::{
            Dispatcher, EventLoop, RegistrationToken,
            channel::{Event as ChannelEvent, Sender, channel},
            timer::{TimeoutAction, Timer},
        },
        drm::control::{self, connector, crtc},
        input::Libinput,
        rustix::fs::OFlags,
    },
    utils::DeviceFd,
    wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder},
};

use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};

use crate::backend::Backend;
use crate::backend::gamma::{GammaProps, set_gamma_for_crtc_legacy};
use crate::state::{CrtcKey, DriftWm};
use driftwm::config::{GpuScope, RenderGpu};

use frame::{cross_gpu_frame, render_frame, shares_staging_buffer};
use input::{LibinputBatches, take_startup_devices, track_libinput_device};
use modes::{collect_all_head_states, resolve_pending_mode};
use recovery::reset_surface_state;
use surface::{create_surface, reset_gamma, teardown_output};

pub(crate) use frame::render_if_needed;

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
    /// its CRTC. A failed clear leaves a flip in flight, so the caller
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
        // Back on as a fresh head: no client buffer on the plane, identity ramp.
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
        // The CRTC went dark behind smithay's back; re-read the kernel's state.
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
    /// comes back on as. Swapping the output also restarts damage, so the first
    /// frame is a whole one.
    pub(crate) fn replace_output(&self, off: &Output, fresh: &Output) {
        let mut dev = self.0.borrow_mut();
        if let Some(surface) = dev.surfaces.values_mut().find(|s| s.output == *off) {
            surface.output = fresh.clone();
            surface.compositor.set_output_mode_source(fresh.into());
            surface.frame_failures = 0;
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
                        // surface cleared before takes a second clear for done, so there
                        // only the device-wide reset darkens it.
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
                    // A disabled head keeps its SurfaceData under this CRTC, so a
                    // resident surface, enabled or not, needs no new one here.
                    if let Some(surface) = surfaces.get(&crtc) {
                        let mode = surface.compositor.pending_mode();
                        // An empty list has nothing to compare against. A user-defined
                        // mode may be one this compositor made, never in the list. A
                        // disabled surface has no mode in use.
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

fn connector_display_info(
    drm: &impl control::Device,
    connector: connector::Handle,
) -> Option<libdisplay_info::info::Info> {
    let props = drm.get_properties(connector).ok()?;
    let (info, value) = props
        .into_iter()
        .filter_map(|(handle, value)| Some((drm.get_property(handle).ok()?, value)))
        .find(|(info, _)| info.name().to_str() == Ok("EDID"))?;
    let blob = info.value_type().convert_value(value).as_blob()?;
    let edid = drm.get_property_blob(blob).ok()?;
    libdisplay_info::info::Info::parse_edid(&edid).ok()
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
    use std::num::NonZeroU32;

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
}
