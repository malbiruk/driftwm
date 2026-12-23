//! Gives an explicit-sync buffer back to its client only once the GPU has read
//! it.
//!
//! smithay releases a buffer when the last clone of its [`Buffer`] drops: in
//! the commit that replaces it, while an earlier frame may still sample it.
//! Implicit sync makes the client wait for that frame, explicit sync does not.
//! So a clone of every buffer that came with a release point is kept here, and
//! dropped behind a GPU fence.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::rc::Rc;

use smithay::backend::renderer::utils::{Buffer, with_renderer_surface_state};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, Mode, PostAction};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::drm_syncobj::{DrmSyncPoint, DrmSyncobjCachedState};

use super::DriftWm;

/// Signals its point when it drops.
struct ReleasePoint(DrmSyncPoint);

impl Drop for ReleasePoint {
    fn drop(&mut self) {
        if let Err(err) = self.0.signal() {
            tracing::warn!("failed to signal a buffer's release point: {err}");
        }
    }
}

struct Held {
    // Declared, and so dropped, before `recommit`: that is the later point.
    buffer: Rc<Buffer>,
    /// The release point of the last commit that attached the buffer again:
    /// smithay's `Buffer` only takes the first one.
    recommit: Option<ReleasePoint>,
}

#[derive(Default)]
pub(crate) struct HeldBuffers {
    shown: HashMap<ObjectId, Held>,
    replaced: Vec<Held>,
    /// Stands in for the GPU's fences.
    #[cfg(test)]
    pub test_fences: Option<Vec<OwnedFd>>,
}

impl HeldBuffers {
    pub fn len(&self) -> usize {
        self.shown.len() + self.replaced.len()
    }

    pub fn shows(&self, surface: &WlSurface) -> bool {
        self.shown.contains_key(&surface.id())
    }

    /// The buffer on `surface`, for whoever keeps its texture: it stays with the
    /// compositor until the clone is dropped.
    pub fn share(&self, surface: &WlSurface) -> Option<Rc<Buffer>> {
        Some(self.shown.get(&surface.id())?.buffer.clone())
    }

    /// Follow a commit that changed `surface`'s buffer, after smithay took it.
    /// `explicit` says whether the commit brought a release point.
    pub fn committed(&mut self, surface: &WlSurface, explicit: bool) {
        // Left in place, the next commit would signal it, whatever the GPU still
        // reads.
        let recommit = with_states(surface, |states| {
            let mut points = states.cached_state.get::<DrmSyncobjCachedState>();
            std::mem::take(points.current()).release_point
        })
        .map(ReleasePoint);
        let current =
            with_renderer_surface_state(surface, |state| state.buffer().cloned()).flatten();

        let id = surface.id();
        let kept = self.shown.get(&id).is_some_and(|held| {
            current
                .as_ref()
                .is_some_and(|buffer| *buffer == **held.buffer)
        });
        if !kept {
            self.replaced.extend(self.shown.remove(&id));
        }
        if explicit && let Some(buffer) = current {
            let held = self.shown.entry(id).or_insert_with(|| Held {
                buffer: Rc::new(buffer),
                recommit: None,
            });
            if recommit.is_some() {
                held.recommit = recommit;
            }
        }
    }

    pub fn surface_destroyed(&mut self, surface: &WlSurface) {
        self.replaced.extend(self.shown.remove(&surface.id()));
    }

    /// The replaced buffers that nobody shares.
    fn take_replaced(&mut self) -> Vec<Held> {
        self.replaced
            .extract_if(.., |held| Rc::strong_count(&held.buffer) == 1)
            .collect()
    }
}

impl DriftWm {
    /// Give the replaced buffers back once the GPU has done the work queued so
    /// far, or at once where no fence can tell.
    pub(crate) fn release_replaced_buffers(&mut self) {
        let buffers = self.held_buffers.take_replaced();
        if buffers.is_empty() {
            return;
        }
        let fences = self.read_fences(&buffers);
        let buffers = Rc::new(buffers);
        for fence in fences {
            // The last fence to fire drops the last clone.
            let mut buffers = Some(buffers.clone());
            let inserted = self.loop_handle.insert_source(
                Generic::new(fence, Interest::READ, Mode::OneShot),
                move |_, _, _: &mut DriftWm| {
                    buffers.take();
                    Ok(PostAction::Remove)
                },
            );
            if let Err(err) = inserted {
                tracing::warn!("failed to wait for the GPU before a buffer release: {err}");
            }
        }
    }

    fn read_fences(&mut self, buffers: &[Held]) -> Vec<OwnedFd> {
        #[cfg(test)]
        if let Some(fences) = &self.held_buffers.test_fences {
            return fences.iter().map(|fd| fd.try_clone().unwrap()).collect();
        }
        let nodes: Vec<_> = buffers
            .iter()
            .filter_map(|held| get_dmabuf(&held.buffer).ok()?.node())
            .collect();
        self.backend
            .as_mut()
            .map(|backend| backend.queued_work_fences(&nodes))
            .unwrap_or_default()
    }
}
