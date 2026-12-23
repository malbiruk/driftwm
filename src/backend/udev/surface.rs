use smithay::{
    backend::{
        allocator::{
            Format, Fourcc, Modifier,
            format::FormatSet,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmNode, compositor::DrmCompositor,
            exporter::gbm::GbmFramebufferExporter,
        },
        renderer::ImportDma,
    },
    output::{Mode, Output, PhysicalProperties},
    reexports::drm::control::{self, connector, crtc},
    utils::Transform,
    wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder},
};
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;

use crate::backend::Backend;
use crate::backend::gamma::GammaProps;
use crate::state::DriftWm;
use driftwm::config::OutputMode as ConfigOutputMode;

use super::connectors::{connector_display_info, convert_subpixel};
use super::modes::{ModeSource, pick_mode_for_config, pick_preferred_mode};
use super::{GbmDrmCompositor, SurfaceData, SurfaceDmabufFeedback, apply_gamma};

const SUPPORTED_COLOR_FORMATS: &[Fourcc] = &[
    Fourcc::Xrgb8888,
    Fourcc::Xbgr8888,
    Fourcc::Argb8888,
    Fourcc::Abgr8888,
];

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

/// Build the DRM compositor for an already-created surface. Split out of
/// `create_surface` so `rebuild_surface_compositor` can replace a live output's
/// compositor without touching the `Output` or its clients.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_compositor(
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
pub(super) fn surface_dmabuf_feedback_for(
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
pub(super) fn create_surface(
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
    let edid = connector_display_info(drm, connector.handle());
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
    let scale = smithay::output::Scale::Fractional(state.connect_scale(&output, output_mode));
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
        gate_left_open: false,
    };
    // A CRTC keeps the ramp of the monitor that used it last, which would tint
    // this one until a gamma client sets its own.
    reset_gamma(&mut surface, drm, crtc);
    Some(surface)
}

/// Put `surface`'s CRTC back on the identity ramp. A CRTC with no LUT has
/// nothing to reset, and `apply_gamma` would warn about it.
pub(super) fn reset_gamma(surface: &mut SurfaceData, drm: &DrmDevice, crtc: crtc::Handle) {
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
pub(super) fn teardown_output(data: &mut DriftWm, surface: SurfaceData) {
    let SurfaceData { output, .. } = surface;
    let name = output.name();
    if data.disabled_outputs.remove(&name).is_some() {
        data.pending_mode_changes.remove(&name);
        return;
    }

    // Off heads keep their SurfaceData, so count mapped outputs, not surfaces.
    let is_last = data.space.outputs().count() <= 1;
    data.output_disconnected(&output, is_last);
    if let Some(global) = data.output_globals.remove(&name) {
        data.remove_output_global(global);
    }
    data.active_outputs.remove(&output);
}
