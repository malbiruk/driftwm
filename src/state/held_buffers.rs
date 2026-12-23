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

struct Held {
    buffer: Rc<Buffer>,
    points: ReleasePoints,
}

#[derive(Default)]
struct ReleasePoints {
    /// The one smithay's `Buffer` took, and signals when its last clone drops:
    /// the DRM compositor may keep one past our fence, up to the flip. None if the
    /// buffer was first committed without explicit sync, and then nothing tells.
    first: Option<DrmSyncPoint>,
    /// Those of later commits of the same buffer, which smithay leaves to us: the
    /// highest one of each timeline, since it covers the others.
    later: Vec<DrmSyncPoint>,
}

impl ReleasePoints {
    fn add_later(&mut self, point: DrmSyncPoint) {
        let kept = self
            .later
            .iter_mut()
            .find(|kept| kept.timeline() == point.timeline());
        match kept {
            Some(kept) if kept.point() >= point.point() => {}
            Some(kept) => *kept = point,
            None => self.later.push(point),
        }
    }

    /// Whether `first`'s timeline has reached it, or can't be asked. With a release
    /// timeline per buffer, as every known client has, the last `Buffer` clone is
    /// gone then. A timeline shared with acquire points or another buffer may get
    /// there sooner, and a buffer committed twice go back while it is scanned out.
    fn first_signalled(&self) -> bool {
        self.first.as_ref().is_none_or(|first| {
            first
                .timeline()
                .query_signalled_point()
                .map_or(true, |reached| reached >= first.point())
        })
    }
}

fn signal(point: &DrmSyncPoint) {
    if let Err(err) = point.signal() {
        tracing::warn!("failed to signal a buffer's release point: {err}");
    }
}

#[derive(Default)]
pub(crate) struct HeldBuffers {
    shown: HashMap<ObjectId, Held>,
    replaced: Vec<Held>,
    /// Points of buffers that went back, with later ones left to signal.
    recommitted: Vec<ReleasePoints>,
    /// Stands in for the GPU's fences.
    #[cfg(test)]
    pub test_fences: Option<Vec<OwnedFd>>,
}

impl HeldBuffers {
    pub fn len(&self) -> usize {
        self.shown.len() + self.replaced.len() + self.recommitted.len()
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
    /// `release` is the point the commit brought.
    pub fn committed(&mut self, surface: &WlSurface, release: Option<DrmSyncPoint>) {
        // Left in place, the next commit would signal it, whatever the GPU still
        // reads.
        let left_to_us = with_states(surface, |states| {
            let mut points = states.cached_state.get::<DrmSyncobjCachedState>();
            std::mem::take(points.current()).release_point.is_some()
        });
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
        let Some(release) = release else {
            return;
        };
        let Some(buffer) = current else {
            signal(&release);
            return;
        };
        let held = self.shown.entry(id).or_insert_with(|| Held {
            buffer: Rc::new(buffer),
            points: ReleasePoints::default(),
        });
        if left_to_us {
            held.points.add_later(release);
        } else {
            held.points.first = Some(release);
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

    /// Give up one hold on `buffers`. The last one gives them back.
    fn let_go(&mut self, buffers: Rc<Vec<Held>>) {
        for Held { buffer, points } in Rc::into_inner(buffers).into_iter().flatten() {
            drop(buffer);
            if !points.later.is_empty() {
                self.recommitted.push(points);
            }
        }
    }

    fn signal_later_points(&mut self) {
        self.recommitted
            .extract_if(.., |points| points.first_signalled())
            .flat_map(|points| points.later)
            .for_each(|point| signal(&point));
    }
}

impl DriftWm {
    /// Give the replaced buffers back once the GPU has done the work queued so
    /// far, or at once where no fence can tell.
    pub(crate) fn release_replaced_buffers(&mut self) {
        let buffers = self.held_buffers.take_replaced();
        if !buffers.is_empty() {
            let fences = self.read_fences(&buffers);
            let buffers = Rc::new(buffers);
            for fence in fences {
                let mut buffers = Some(buffers.clone());
                let inserted = self.loop_handle.insert_source(
                    Generic::new(fence, Interest::READ, Mode::OneShot),
                    move |_, _, data: &mut DriftWm| {
                        if let Some(buffers) = buffers.take() {
                            data.held_buffers.let_go(buffers);
                        }
                        Ok(PostAction::Remove)
                    },
                );
                if let Err(err) = inserted {
                    tracing::warn!("failed to wait for the GPU before a buffer release: {err}");
                }
            }
            self.held_buffers.let_go(buffers);
        }
        // Whatever drops smithay's last clone runs in a loop turn, and this runs
        // after it in the same one.
        self.held_buffers.signal_later_points();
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
