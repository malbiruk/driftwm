mod connectors;
mod fence;
mod frame;
mod gpu;
mod init;
mod input;
mod modes;
mod recovery;
mod surface;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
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
        renderer::{
            RendererSuper,
            gles::GlesRenderer,
            multigpu::{GpuManager, MultiFrame, MultiRenderer, gbm::GbmGlesBackend},
        },
    },
    output::{Mode, Output},
    reexports::{
        calloop::{RegistrationToken, channel::Sender},
        drm::control::{self, connector, crtc},
    },
    wayland::dmabuf::DmabufFeedback,
};

use smithay_drm_extras::drm_scanner::DrmScanner;

use crate::backend::gamma::{GammaProps, set_gamma_for_crtc_legacy};
use crate::state::{CrtcKey, DriftWm};

use gpu::GfxProbeResult;
use modes::resolve_pending_mode;
use surface::reset_gamma;

pub(crate) use frame::render_if_needed;
pub use init::init_udev;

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
    /// An empty frame since the last one queued filled a client's copy and left
    /// the render gate open. Only one may: a client that keeps asking, each time
    /// for another region, would otherwise spin `render_frame`.
    gate_left_open: bool,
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
