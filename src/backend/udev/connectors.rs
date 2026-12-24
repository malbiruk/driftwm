use std::io;
use std::rc::Rc;
use std::time::Duration;

use smithay::{
    backend::drm::DrmDevice,
    output::Subpixel,
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        drm::control::{self, connector, crtc},
    },
};

use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};

use crate::backend::Backend;
use crate::state::{CrtcKey, DriftWm};

use super::frame::{render_frame, shares_staging_buffer};
use super::gpu::{GfxProbeResult, is_primary_device, probe_gfx};
use super::modes::collect_all_head_states;
use super::surface::{create_surface, teardown_output};
use super::{DeviceData, DeviceGfx, UdevDevice};

/// Rescan a device's connectors, creating surfaces for newly connected ones
/// and tearing down disconnected ones. Shared between initial attach and
/// udev change events.
///
/// Returns whether the scan reported anything for a connector. A DRM `change`
/// uevent that reports nothing means the device was touched without a hotplug —
/// on this seat that is how a system resume arrives.
pub(super) fn scan_device_connectors(data: &mut DriftWm, device: &UdevDevice) -> bool {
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
                        data.make_room_for(std::slice::from_ref(&new_output), &[]);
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

/// Quick check: does this DRM device have any connector in Connected state?
pub(super) fn gpu_has_connected_displays(drm: &DrmDevice) -> bool {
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
pub(super) struct KernelRoute {
    connector: connector::Handle,
    crtc: io::Result<Option<crtc::Handle>>,
}

pub(super) fn kernel_routes(drm: &DrmDevice) -> io::Result<Vec<KernelRoute>> {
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

pub(super) fn connector_name(drm: &DrmDevice, connector: connector::Handle) -> String {
    use smithay::reexports::drm::control::Device as ControlDevice;
    match ControlDevice::get_connector(drm, connector, false) {
        Ok(info) => format!("{}-{}", info.interface().as_str(), info.interface_id()),
        Err(_) => format!("{connector:?}"),
    }
}

/// Describes each connector routed somewhere our surfaces won't leave it; empty
/// when the kernel's routing is ours or a subset of it.
pub(super) fn routing_changes(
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
pub(super) fn log_drm_connectors(drm: &DrmDevice) {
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

pub(super) fn connector_display_info(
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

pub(super) fn convert_subpixel(sp: connector::SubPixel) -> Subpixel {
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
