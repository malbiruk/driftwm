use std::collections::HashMap;

use smithay::{
    backend::drm::DrmDevice,
    output::Mode,
    reexports::drm::control::{self, connector, crtc},
};

use crate::backend::cvt;
use crate::state::DriftWm;
use driftwm::config::OutputMode as ConfigOutputMode;
use driftwm::protocols::output_management::{ModeInfo, OutputHeadState};

use super::SurfaceData;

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
pub(super) fn pick_preferred_mode(modes: &[control::Mode]) -> Option<control::Mode> {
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
pub(super) fn resolve_pending_mode(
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

/// Apply queued mode changes for outputs on this device via
/// `DrmCompositor::use_mode`; entries for other devices' outputs are returned
/// unclaimed. Safe with a page flip in flight: `use_mode` only validates
/// (TEST_ONLY commit) and stages the mode; the real modeset lands with the next
/// frame commit.
pub(super) fn apply_pending_mode_changes(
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
                data.mode_landed(&surface.output, new_smithay_mode);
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
pub(super) fn collect_all_head_states(data: &DriftWm) -> HashMap<String, OutputHeadState> {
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
