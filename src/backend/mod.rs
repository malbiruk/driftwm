pub mod cvt;
pub mod gamma;
pub mod gpu_select;
pub mod udev;
pub mod winit;

use std::os::fd::OwnedFd;
use std::sync::Once;

use smithay::backend::drm::DrmNode;
use smithay::backend::egl::fence::EGLFence;
use smithay::backend::renderer::gles::{Capability, GlesRenderer};
use smithay::backend::renderer::multigpu::ApiDevice as _;
use smithay::backend::winit::WinitGraphicsBackend;

use crate::backend::udev::UdevRenderer;
use crate::render::AsGlesRenderer;

/// Backend abstraction — winit (nested) or udev (real hardware).
/// Only the renderer lives here; udev-specific state (DRM, session, etc.)
/// is captured by calloop closures in udev/.
pub enum Backend {
    Winit(Box<WinitGraphicsBackend<GlesRenderer>>),
    Udev(Box<UdevRenderer>),
    /// A bare renderer for the test fixtures, which have no window or DRM
    /// device but still exercise the udev-only code paths.
    #[cfg(test)]
    Headless(Box<GlesRenderer>),
}

impl Backend {
    /// Run `f` with a primary-GPU [`GlesRenderer`] for one-off work (shader
    /// compilation, dmabuf import, off-screen screenshot). For udev this is the
    /// underlying GlesRenderer of the multi-GPU manager's primary render node.
    /// Returns `None` when that renderer is unavailable — e.g. after the
    /// primary GPU was unplugged, which keeps the compositor alive.
    ///
    /// The render loop does NOT go through this — it grabs a full
    /// `MultiGpuRenderer` via `single_renderer` so cross-GPU scanout works.
    pub fn with_renderer<T>(&mut self, f: impl FnOnce(&mut GlesRenderer) -> T) -> Option<T> {
        match self {
            Backend::Winit(backend) => Some(f(backend.renderer())),
            #[cfg(test)]
            Backend::Headless(renderer) => Some(f(renderer)),
            Backend::Udev(udev) => {
                match udev.gpu_manager.single_renderer(&udev.primary_render_node) {
                    Ok(mut renderer) => Some(f(renderer.as_gles_renderer())),
                    Err(err) => {
                        tracing::warn!("primary GPU renderer unavailable: {err:?}");
                        None
                    }
                }
            }
        }
    }

    /// Fences for the work queued so far on the primary GPU and on `nodes`. A
    /// GPU whose driver can't export one is left out.
    pub fn queued_work_fences(&mut self, nodes: &[DrmNode]) -> Vec<OwnedFd> {
        match self {
            Backend::Winit(backend) => queued_work_fence(backend.renderer()).into_iter().collect(),
            #[cfg(test)]
            Backend::Headless(renderer) => queued_work_fence(renderer).into_iter().collect(),
            Backend::Udev(udev) => {
                let primary = udev.primary_render_node;
                let Ok(devices) = udev.gpu_manager.devices_mut() else {
                    return Vec::new();
                };
                devices
                    .filter(|device| *device.node() == primary || nodes.contains(device.node()))
                    .filter_map(|device| queued_work_fence(device.renderer_mut()))
                    .collect()
            }
        }
    }

    /// The renderer of a headless test backend, for tests that compose and read
    /// back frames with a concrete `GlesRenderer`.
    #[cfg(test)]
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        match self {
            Backend::Headless(renderer) => renderer,
            Backend::Winit(backend) => backend.renderer(),
            Backend::Udev(_) => panic!("the udev backend has no bare renderer"),
        }
    }
}

/// Whether the driver can tell when the GPU has done its work, which
/// [`Backend::queued_work_fences`] needs.
pub fn exports_fences(renderer: &GlesRenderer) -> bool {
    // The extension that imports native fences is the one that exports them.
    renderer.capabilities().contains(&Capability::ExportFence)
        && EGLFence::supports_importing(renderer.egl_context().display())
}

fn queued_work_fence(renderer: &mut GlesRenderer) -> Option<OwnedFd> {
    static WARNED: Once = Once::new();
    export_fence(renderer)
        .inspect_err(|err| {
            WARNED.call_once(|| {
                tracing::warn!(
                    "no fence to tell when the GPU has read an app's buffer, which can \
                     flicker as it goes back too early: {err}"
                );
            });
        })
        .ok()
}

fn export_fence(renderer: &mut GlesRenderer) -> Result<OwnedFd, Box<dyn std::error::Error>> {
    if !exports_fences(renderer) {
        return Err("the driver exports none".into());
    }
    let display = renderer.egl_context().display().clone();
    let exported = renderer.with_context(|gl| {
        let fence = EGLFence::create(&display)?;
        // SAFETY: `with_context` made the context current. A fence has no fd
        // before the commands ahead of it are flushed.
        unsafe { gl.Flush() };
        fence.export()
    })?;
    Ok(exported?)
}
