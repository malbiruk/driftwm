//! Explicit sync (linux-drm-syncobj-v1) for the fixture, on a real DRM render
//! node.
//!
//! A sync point is a point on a kernel timeline, so there is nothing to fake:
//! the fixture gets the syncobj global the udev backend creates, on the first
//! render node that can wait on a syncobj through an eventfd, whatever its
//! driver. Machine-gated like [`super::gl`]: [`Syncobj::enable`] answers `None`
//! (with a printed reason) where there is no such node, and the caller returns
//! early.
//!
//! A commit with sync points needs a dmabuf, which [`Syncobj::offer_dmabufs`]
//! and [`Syncobj::dmabuf`] make on the same node.

use std::os::fd::AsFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use smithay::backend::allocator::dmabuf::{AsDmabuf, Dmabuf};
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Allocator, Buffer as _, Fourcc, Modifier};
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::renderer::ImportDma as _;
use smithay::reexports::drm::control::{Device, syncobj};
use smithay::utils::DeviceFd;
use smithay::wayland::drm_syncobj::{DrmSyncobjState, supports_syncobj_eventfd};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1;
use wayland_protocols::wp::linux_drm_syncobj::v1::client::{
    wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
    wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
};

use super::client::Client;
use super::fixture::Fixture;
use crate::state::DriftWm;

/// The render node both sides use: the compositor imports and signals sync
/// points on it, the test client creates timelines and reads them back.
pub struct Syncobj {
    device: DrmDeviceFd,
}

/// One client timeline, as the compositor knows it and as the kernel does.
pub struct Timeline {
    pub proxy: WpLinuxDrmSyncobjTimelineV1,
    handle: syncobj::Handle,
}

/// A client's dmabuf-backed `wl_buffer`.
pub struct DmaBuffer {
    pub proxy: WlBuffer,
    releases: Arc<AtomicUsize>,
}

impl DmaBuffer {
    /// How many `wl_buffer.release` events the client got for it.
    pub fn releases(&self) -> usize {
        self.releases.load(Ordering::Relaxed)
    }
}

impl Syncobj {
    /// Give `f` the syncobj global, before any client binds the registry.
    /// `test` names the caller in the printed skip line.
    pub fn enable(f: &mut Fixture, test: &str) -> Option<Self> {
        let Some(device) = render_node() else {
            eprintln!("skipping {test}: no render node that can wait on a syncobj");
            return None;
        };
        let state: &mut DriftWm = f.state();
        state.syncobj_state = Some(DrmSyncobjState::new::<DriftWm>(
            &state.display_handle,
            device.clone(),
        ));
        Some(Self { device })
    }

    /// A new, unsignalled timeline, imported by `client`.
    pub fn timeline(&self, client: &mut Client) -> Timeline {
        let handle = self.device.create_syncobj(false).unwrap();
        let fd = self.device.syncobj_to_fd(handle, false).unwrap();
        let manager = client.state.syncobj_manager.as_ref().unwrap();
        let proxy = manager.import_timeline(fd.as_fd(), &client.qh, ());
        Timeline { proxy, handle }
    }

    /// The highest point of `timeline` that has been signalled.
    pub fn signalled(&self, timeline: &Timeline) -> u64 {
        let mut points = [0];
        self.device
            .syncobj_timeline_query(&[timeline.handle], &mut points, false)
            .unwrap();
        points[0]
    }

    /// Signal `point` of `timeline`, as a client's GPU does once it has drawn.
    pub fn signal(&self, timeline: &Timeline, point: u64) {
        self.device
            .syncobj_timeline_signal(&[timeline.handle], &[point])
            .unwrap();
    }

    /// Give `f` the dmabuf global. False, with a printed skip line, where its
    /// renderer can't read a buffer of this node.
    pub fn offer_dmabufs(&self, f: &mut Fixture, test: &str) -> bool {
        let probe = self.allocate();
        let state: &mut DriftWm = f.state();
        let renderer = state.backend.as_mut().unwrap().renderer();
        if let Err(err) = renderer.import_dmabuf(&probe, None) {
            eprintln!("skipping {test}: the renderer can't import a dmabuf: {err}");
            return false;
        }
        state
            .dmabuf_state
            .create_global::<DriftWm>(&state.display_handle, [probe.format()]);
        true
    }

    /// A new buffer of `client`.
    pub fn dmabuf(&self, client: &Client) -> DmaBuffer {
        let dmabuf = self.allocate();
        let manager = client.state.linux_dmabuf.as_ref().unwrap();
        let params = manager.create_params(&client.qh, ());
        let modifier = u64::from(dmabuf.format().modifier);
        for (i, ((fd, offset), stride)) in dmabuf
            .handles()
            .zip(dmabuf.offsets())
            .zip(dmabuf.strides())
            .enumerate()
        {
            let (high, low) = ((modifier >> 32) as u32, modifier as u32);
            params.add(fd, i as u32, offset, stride, high, low);
        }
        let releases = Arc::new(AtomicUsize::new(0));
        let proxy = params.create_immed(
            dmabuf.width() as i32,
            dmabuf.height() as i32,
            dmabuf.format().code as u32,
            zwp_linux_buffer_params_v1::Flags::empty(),
            &client.qh,
            releases.clone(),
        );
        DmaBuffer { proxy, releases }
    }

    fn allocate(&self) -> Dmabuf {
        let gbm = GbmDevice::new(self.device.clone()).unwrap();
        GbmAllocator::new(gbm, GbmBufferFlags::RENDERING)
            .create_buffer(64, 64, Fourcc::Xrgb8888, &[Modifier::Linear])
            .unwrap()
            .export()
            .unwrap()
    }
}

/// Explicit sync for `surface`.
pub fn syncobj_surface(client: &mut Client, surface: &WlSurface) -> WpLinuxDrmSyncobjSurfaceV1 {
    let manager = client.state.syncobj_manager.as_ref().unwrap();
    manager.get_surface(surface, &client.qh, ())
}

fn render_node() -> Option<DrmDeviceFd> {
    let mut nodes: Vec<_> = std::fs::read_dir("/dev/dri")
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    nodes.into_iter().find_map(|path| {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .ok()?;
        let device = DrmDeviceFd::new(DeviceFd::from(std::os::fd::OwnedFd::from(file)));
        supports_syncobj_eventfd(&device).then_some(device)
    })
}
