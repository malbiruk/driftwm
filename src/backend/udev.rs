mod connectors;
mod fence;
mod frame;
mod gpu;
mod input;
mod modes;
mod recovery;
mod surface;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use smithay::{
    backend::{
        allocator::{
            Format,
            gbm::{GbmAllocator, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmError, DrmNode, compositor::DrmCompositor,
            exporter::gbm::GbmFramebufferExporter,
        },
        egl::context::ContextPriority,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            ImportDma, RendererSuper,
            gles::GlesRenderer,
            multigpu::{GpuManager, MultiFrame, MultiRenderer, gbm::GbmGlesBackend},
        },
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{self, UdevBackend, UdevEvent},
    },
    output::{Mode, Output},
    reexports::{
        calloop::{
            Dispatcher, EventLoop, RegistrationToken,
            channel::{Event as ChannelEvent, Sender, channel},
        },
        drm::control::{self, connector, crtc},
        input::Libinput,
    },
    wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder},
};

use smithay_drm_extras::drm_scanner::DrmScanner;

use crate::backend::Backend;
use crate::backend::gamma::{GammaProps, set_gamma_for_crtc_legacy};
use crate::state::{CrtcKey, DriftWm};
use driftwm::config::{GpuScope, RenderGpu};

use connectors::{
    connector_name, gpu_has_connected_displays, kernel_routes, routing_changes,
    scan_device_connectors,
};
use frame::{cross_gpu_frame, render_frame};
use gpu::{
    GfxError, GfxProbeResult, OpenedGpu, attach_gpu, gpu_added, gpu_removed, init_gfx,
    is_primary_device, open_drm, register_gfx, reinit_device_surfaces,
};
use input::{LibinputBatches, take_startup_devices, track_libinput_device};
use modes::resolve_pending_mode;
use surface::reset_gamma;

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
