use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use smithay::{
    backend::{
        allocator::{Format, Modifier, gbm::GbmDevice},
        drm::{DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmEvent, DrmNode, NodeType},
        egl::{EGLContext, EGLDevice, EGLDisplay, context::ContextPriority},
        renderer::{
            gles::GlesRenderer,
            multigpu::{GpuManager, gbm::GbmGlesBackend},
        },
        session::{Session, libseat::LibSeatSession},
    },
    output::Output,
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        drm::control::crtc,
        rustix::fs::OFlags,
    },
    utils::DeviceFd,
};

use smithay_drm_extras::drm_scanner::DrmScanner;

use crate::backend::Backend;
use crate::state::{CrtcKey, DriftWm};
use driftwm::config::GpuScope;

use super::connectors::{log_drm_connectors, scan_device_connectors};
use super::frame::{render_frame, shares_staging_buffer};
use super::modes::collect_all_head_states;
use super::recovery::reset_surface_state;
use super::surface::teardown_output;
use super::{DeviceData, DeviceGfx, SurfaceData, UdevDevice};

/// Result of a secondary GPU's GBM/EGL bring-up, run off the main thread so a
/// dGPU waking from runtime suspend (power-up + possible firmware reload)
/// never blocks rendering or input on other outputs. An error says why the
/// probe failed (logged on the worker thread already).
pub(super) struct GfxProbeResult {
    pub(super) node: DrmNode,
    pub(super) gfx: Result<DeviceGfx, GfxError>,
}

/// A DRM device opened but not yet attached to the event loop or scanned for
/// outputs. `gfx` is `None` for GPUs that initialise lazily.
pub(super) struct OpenedGpu {
    pub(super) node: DrmNode,
    pub(super) drm: DrmDevice,
    drm_notifier: DrmDeviceNotifier,
    pub(super) drm_fd: DrmDeviceFd,
    pub(super) gfx: Option<DeviceGfx>,
}

/// Open one DRM device (no EGL/GBM yet). Returns `None` (with a log line) on
/// any failure so callers can skip to the next candidate.
pub(super) fn open_drm(session: &mut LibSeatSession, path: &Path) -> Option<OpenedGpu> {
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
pub(super) enum GfxError {
    /// The EGL device renders in software, which the caller did not allow.
    Software,
    Failed,
}

/// Create the GBM device, probe EGL and register the render node with the GPU
/// manager.
pub(super) fn init_gfx(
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
pub(super) fn probe_gfx(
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
pub(super) fn register_gfx(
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
pub(super) fn attach_gpu(data: &mut DriftWm, gpu: OpenedGpu) {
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

/// Whether `kms_node` is the device chosen at start-up to render. Its outputs
/// keep the plain failure handling — one retry of a rejected flip, the last
/// frame left on screen, an output that failed to come up dark until it is
/// re-plugged — so a machine with one GPU never runs the recovery machinery
/// that exists for the outputs of other GPUs.
pub(super) fn is_primary_device(data: &DriftWm, kms_node: DrmNode) -> bool {
    matches!(&data.backend, Some(Backend::Udev(udev)) if udev.primary_kms_node == kms_node)
}

/// Re-read the CRTC state of every surface on a device, without tearing the
/// outputs down. The resume path the session notifier would have taken.
pub(super) fn reinit_device_surfaces(data: &mut DriftWm, device: &UdevDevice) {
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
pub(super) fn gpu_added(data: &mut DriftWm, path: &Path) {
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
pub(super) fn gpu_removed(data: &mut DriftWm, node: DrmNode) {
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
        data.rejected_flip_retried.remove(&key);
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
