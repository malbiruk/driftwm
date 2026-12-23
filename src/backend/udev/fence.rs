use std::sync::Once;
use std::time::Duration;

use smithay::{
    backend::{egl::fence::EGLFence, renderer::sync::SyncPoint},
    output::Output,
};

use crate::state::{CrtcKey, DriftWm};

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
pub(super) fn wait_for_fence(data: &mut DriftWm, key: CrtcKey, sync: &SyncPoint, output: &Output) {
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
