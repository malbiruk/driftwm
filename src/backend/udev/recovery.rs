use std::io;
use std::time::Duration;

use smithay::{
    backend::{
        allocator::{Format, gbm::GbmDevice},
        drm::{DrmDevice, DrmDeviceFd, DrmError, DrmNode, compositor::FrameError},
    },
    reexports::drm::control::{connector, crtc},
};

use crate::state::DriftWm;

use super::surface::{build_compositor, surface_dmabuf_feedback_for};
use super::{SurfaceData, apply_gamma};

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

/// Re-read a surface's CRTC state and drop its present buffers. This is the
/// same reset `SessionEvent::ActivateSession` performs: `DrmSurface::reset_state`
/// re-creates the mode property blob "which might got lost after suspend/resume"
/// (smithay's words), and the next commit becomes a full modeset.
pub(super) fn reset_surface_state(surface: &mut SurfaceData) {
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
pub(super) fn on_frame_failure(data: &mut DriftWm, surface: &mut SurfaceData) {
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
pub(super) fn rebuild_surface_compositor(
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

fn is_einval(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::InvalidInput
}

/// The kernel refused the commit itself. On the flip path EACCES and EBUSY stay out:
/// they happen on session changes. The commit path's failed test has no errno to tell
/// them apart, so any failure there counts; the one-retry bound keeps that harmless.
pub(super) fn flip_rejected<A, B, F>(e: &FrameError<A, B, F>) -> bool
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU32;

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
