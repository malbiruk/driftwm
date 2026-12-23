use std::collections::HashSet;
use std::path::PathBuf;

use smithay::{
    backend::{
        drm::{DrmDeviceFd, DrmNode},
        egl::context::ContextPriority,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            ImportDma,
            gles::GlesRenderer,
            multigpu::{GpuManager, gbm::GbmGlesBackend},
        },
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{self, UdevBackend, UdevEvent},
    },
    reexports::{
        calloop::{
            Dispatcher, EventLoop,
            channel::{Event as ChannelEvent, channel},
        },
        drm::{Device as _, control::connector},
        input::Libinput,
    },
    wayland::dmabuf::DmabufFeedbackBuilder,
    wayland::drm_syncobj::{DrmSyncobjState, supports_syncobj_eventfd},
};

use crate::backend::Backend;
use crate::state::DriftWm;
use driftwm::config::{GpuScope, RenderGpu};

use super::connectors::{
    connector_name, gpu_has_connected_displays, kernel_routes, routing_changes,
    scan_device_connectors,
};
use super::frame::{cross_gpu_frame, render_frame};
use super::gpu::{
    GfxError, GfxProbeResult, OpenedGpu, attach_gpu, gpu_added, gpu_removed, init_gfx,
    is_primary_device, open_drm, register_gfx, reinit_device_surfaces,
};
use super::input::{LibinputBatches, take_startup_devices, track_libinput_device};
use super::{DeviceData, SurfaceData, UdevDevice, UdevRenderer, apply_gamma};

const NVIDIA_DRIVER: &str = "nvidia-drm";

#[derive(Debug, PartialEq, Eq)]
enum ExplicitSync {
    Offered,
    Disabled,
    OtherDriver,
    NoEventfd,
}

/// Mesa's Vulkan stops using implicit fences once the protocol is offered. Only
/// `state::HeldBuffers` then keeps a buffer from going back before the GPU has read
/// it, and only tests have run that on other drivers.
fn explicit_sync(disabled: bool, driver: &str, syncobj_eventfd: bool) -> ExplicitSync {
    if disabled {
        ExplicitSync::Disabled
    } else if driver != NVIDIA_DRIVER {
        ExplicitSync::OtherDriver
    } else if !syncobj_eventfd {
        ExplicitSync::NoEventfd
    } else {
        ExplicitSync::Offered
    }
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
        "Backend config: wait_for_frame_completion={}, disable_direct_scanout={}, disable_explicit_sync={}, disable_hardware_cursor={}",
        data.config.backend.wait_for_frame_completion,
        data.config.backend.disable_direct_scanout,
        data.config.backend.disable_explicit_sync,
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
    let (gpu_paths, unmatched) = crate::backend::gpu_select::order_candidates(
        gpu_paths,
        &data.config.backend.render_gpu,
        crate::backend::gpu_select::classify,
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
    // Explicit sync: see the readiness blocker in `new_surface`.
    let driver = opened[0].drm_fd.get_driver().map_or_else(
        |err| format!("unknown ({err})"),
        |driver| driver.name().to_string_lossy().into_owned(),
    );
    match explicit_sync(
        data.config.backend.disable_explicit_sync,
        &driver,
        supports_syncobj_eventfd(&opened[0].drm_fd),
    ) {
        ExplicitSync::Offered => {
            tracing::info!("Explicit sync (linux-drm-syncobj-v1) offered");
            let syncobj =
                DrmSyncobjState::new::<DriftWm>(&data.display_handle, opened[0].drm_fd.clone());
            data.syncobj_state = Some(syncobj);
        }
        ExplicitSync::Disabled => {
            tracing::info!("Explicit sync not offered: [backend] disable_explicit_sync is true")
        }
        ExplicitSync::OtherDriver => tracing::info!(
            "Explicit sync not offered: the primary GPU's driver is {driver}, not {NVIDIA_DRIVER}"
        ),
        ExplicitSync::NoEventfd => tracing::info!(
            "Explicit sync not offered: the kernel can't wait on a syncobj through an eventfd"
        ),
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_sync_needs_nvidias_driver_and_a_kernel_that_can_wait() {
        assert_eq!(
            explicit_sync(false, "nvidia-drm", true),
            ExplicitSync::Offered
        );
        assert_eq!(
            explicit_sync(false, "nvidia-drm", false),
            ExplicitSync::NoEventfd
        );
        for driver in ["amdgpu", "i915", "xe", "nouveau", "virtio_gpu"] {
            assert_eq!(
                explicit_sync(false, driver, true),
                ExplicitSync::OtherDriver
            );
        }
        for (driver, eventfd) in [
            ("nvidia-drm", true),
            ("nvidia-drm", false),
            ("amdgpu", true),
        ] {
            assert_eq!(explicit_sync(true, driver, eventfd), ExplicitSync::Disabled);
        }
    }
}
