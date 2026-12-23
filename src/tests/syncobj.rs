//! Explicit sync (linux-drm-syncobj-v1) for the fixture, on a real DRM render
//! node.
//!
//! A sync point is a point on a kernel timeline, so there is nothing to fake:
//! the fixture gets the syncobj global the udev backend creates, on the first
//! render node that can wait on a syncobj through an eventfd, whatever its
//! driver. Machine-gated like [`super::gl`]: [`Syncobj::enable`] answers `None`
//! (with a printed reason) where there is no such node, and the caller returns
//! early.

use std::os::fd::AsFd;

use smithay::backend::drm::DrmDeviceFd;
use smithay::reexports::drm::control::{Device, syncobj};
use smithay::utils::DeviceFd;
use smithay::wayland::drm_syncobj::{DrmSyncobjState, supports_syncobj_eventfd};
use wayland_client::protocol::wl_surface::WlSurface;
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
