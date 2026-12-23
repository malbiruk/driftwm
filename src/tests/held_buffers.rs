//! When a client gets a replaced buffer back: with explicit sync, only once the
//! GPU has read it.
//!
//! A real fence may fire before a scenario can look, so most of them put in
//! sockets instead: a [`Fence`] fires when it is told to. `released` is the
//! highest release point the client's own timeline has reached.

use std::io::Write as _;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::MutexGuard;
use std::time::{Duration, Instant};

use smithay::backend::renderer::utils::{Buffer, with_renderer_surface_state};
use smithay::utils::{Point, Size};
use smithay::wayland::seat::WaylandFocus;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::wp::linux_drm_syncobj::v1::client::wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1;

use crate::state::StageWindow;
use crate::state::window_animation::MAX_START_HOLD;

use super::client::ClientId;
use super::syncobj::{DmaBuffer, Syncobj, Timeline, syncobj_surface};
use super::{Fixture, TICK, canvas_loc, gl, map_window, tick_until_settled, window_by_app_id};

/// Stands in for a GPU fence.
struct Fence(UnixStream);

impl Fence {
    fn new() -> (Self, OwnedFd) {
        let (trigger, fd) = UnixStream::pair().unwrap();
        (Fence(trigger), fd.into())
    }

    fn fire(&self) {
        (&self.0).write_all(&[1]).unwrap();
    }
}

/// A surface with explicit sync.
struct Explicit {
    surface: WlSurface,
    points: WpLinuxDrmSyncobjSurfaceV1,
}

/// One window of one client that can commit dmabufs with sync points.
struct Scene {
    f: Fixture,
    sync: Syncobj,
    id: ClientId,
    window: WlSurface,
    /// Point 1 is signalled: what the client commits with it is drawn.
    acquire: Timeline,
    release: Timeline,
    _gl: MutexGuard<'static, ()>,
}

impl Scene {
    fn new(test: &str) -> Option<Self> {
        let _gl = gl::lock();
        let renderer = gl::surfaceless_renderer(test)?;
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        gl::install(&mut f, renderer);
        let sync = Syncobj::enable(&mut f, test)?;
        if !sync.offer_dmabufs(&mut f, test) {
            return None;
        }
        let id = f.add_client();
        let window = map_window(&mut f, id, "app", (400, 300));
        tick_until_settled(&mut f);
        let acquire = sync.timeline(f.client(id));
        sync.signal(&acquire, 1);
        let release = sync.timeline(f.client(id));
        Some(Scene {
            f,
            sync,
            id,
            window,
            acquire,
            release,
            _gl,
        })
    }

    /// What the compositor waits for from here on. Empty: no fence can be made.
    fn fences(&mut self, fences: Vec<OwnedFd>) {
        self.f.state().held_buffers.test_fences = Some(fences);
    }

    fn fence(&mut self) -> Fence {
        let (fence, fd) = Fence::new();
        self.fences(vec![fd]);
        fence
    }

    fn buffer(&mut self) -> DmaBuffer {
        self.sync.dmabuf(self.f.client(self.id))
    }

    fn explicit(&mut self, surface: &WlSurface) -> Explicit {
        Explicit {
            surface: surface.clone(),
            points: syncobj_surface(self.f.client(self.id), surface),
        }
    }

    fn explicit_window(&mut self) -> Explicit {
        self.explicit(&self.window.clone())
    }

    /// Commit `buffer`, drawn at `acquire`, to go back at `release`.
    fn commit(&mut self, on: &Explicit, buffer: &DmaBuffer, acquire: u32, release: u32) {
        on.points.set_acquire_point(&self.acquire.proxy, 0, acquire);
        on.points.set_release_point(&self.release.proxy, 0, release);
        on.surface.attach(Some(&buffer.proxy), 0, 0);
        on.surface.commit();
    }

    /// Commit `buffer` to go back at `point`.
    fn show(&mut self, on: &Explicit, buffer: &DmaBuffer, point: u32) {
        self.commit(on, buffer, 1, point);
        self.settle();
    }

    /// The window's buffer as the compositor has it.
    fn shown(&mut self) -> Buffer {
        let window = window_by_app_id(&mut self.f, "app").unwrap();
        let surface = window.wl_surface().unwrap();
        with_renderer_surface_state(&surface, |state| state.buffer().cloned())
            .flatten()
            .unwrap()
    }

    fn hide(&mut self, surface: &WlSurface) {
        surface.attach(None, 0, 0);
        surface.commit();
        self.settle();
    }

    fn settle(&mut self) {
        self.f.double_roundtrip(self.id);
    }

    fn released(&self) -> u64 {
        self.sync.signalled(&self.release)
    }

    /// Ask the window for another size, which holds its old picture until it
    /// answers.
    fn resize(&mut self, size: (i32, i32)) {
        let window = StageWindow::Client(window_by_app_id(&mut self.f, "app").unwrap());
        let state = self.f.state();
        state.resize_element_to(
            &window,
            Size::from(size),
            canvas_loc(Point::from((20, 20))),
            false,
            None,
        );
        let id = state.stage.id_of(&window).unwrap();
        assert!(
            state.window_animations.start_held(id),
            "test setup bug: the resize holds the old picture"
        );
        self.settle();
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        // The fixture runs no animation tick, and its leak check counts the
        // closing pictures.
        for _ in 0..super::MAX_TICKS {
            self.f.state().tick_window_animations(TICK);
        }
        gl::uninstall(&mut self.f);
    }
}

#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_replaced_buffer_goes_back_when_the_gpu_has_read_it() {
    let Some(mut s) = Scene::new("a_replaced_buffer_goes_back_when_the_gpu_has_read_it") else {
        return;
    };
    let fence = s.fence();
    let window = s.explicit_window();
    let (a, b) = (s.buffer(), s.buffer());

    s.show(&window, &a, 1);
    s.show(&window, &b, 2);
    assert_eq!((s.released(), a.releases()), (0, 0), "a frame may read it");

    fence.fire();
    s.settle();
    assert_eq!((s.released(), a.releases()), (1, 1));
    assert_eq!(b.releases(), 0, "the shown buffer stays");
}

/// On a subsurface, whose buffers change with its parent's commit.
#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_removed_buffer_goes_back_when_the_gpu_has_read_it() {
    let Some(mut s) = Scene::new("a_removed_buffer_goes_back_when_the_gpu_has_read_it") else {
        return;
    };
    let fence = s.fence();
    let window = s.window.clone();
    let child =
        s.f.client(s.id)
            .create_subsurface(&window, (0, 0), (50, 50));
    let child = s.explicit(&child);
    let a = s.buffer();
    s.show(&child, &a, 1);
    window.commit();
    s.settle();

    s.hide(&child.surface);
    window.commit();
    s.settle();
    assert_eq!(s.released(), 0, "a frame may read it");

    fence.fire();
    s.settle();
    assert_eq!(s.released(), 1);
}

#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_destroyed_surface_gives_its_buffer_back_when_the_gpu_has_read_it() {
    for killed in [false, true] {
        let Some(mut s) =
            Scene::new("a_destroyed_surface_gives_its_buffer_back_when_the_gpu_has_read_it")
        else {
            return;
        };
        let fence = s.fence();
        let window = s.explicit_window();
        let a = s.buffer();
        s.show(&window, &a, 1);

        if killed {
            s.f.kill_client(s.id);
        } else {
            s.f.client(s.id).window(&window.surface).destroy();
            s.settle();
        }
        s.f.pump(5);
        assert_eq!(s.released(), 0, "killed: {killed}: a frame may read it");

        fence.fire();
        s.f.pump(5);
        assert_eq!(s.released(), 1, "killed: {killed}");
    }
}

/// smithay keeps the first commit's release point with the buffer and leaves
/// each later one behind, for the next commit to signal.
#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_buffer_committed_three_times_goes_back_once() {
    let Some(mut s) = Scene::new("a_buffer_committed_three_times_goes_back_once") else {
        return;
    };
    let fence = s.fence();
    let window = s.explicit_window();
    let (a, b) = (s.buffer(), s.buffer());

    for point in 1..=3 {
        s.show(&window, &a, point);
        assert_eq!(s.released(), 0, "commit {point} shows it");
    }
    s.show(&window, &b, 4);
    assert_eq!(s.released(), 0, "a frame may read it");

    fence.fire();
    s.settle();
    assert_eq!((s.released(), a.releases()), (3, 1));
}

/// The DRM compositor keeps a buffer it scans out until the flip to the next
/// one, past any fence.
#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn no_point_of_a_scanned_out_buffer_is_signalled_before_the_flip() {
    for killed in [false, true] {
        let Some(mut s) =
            Scene::new("no_point_of_a_scanned_out_buffer_is_signalled_before_the_flip")
        else {
            return;
        };
        s.fences(Vec::new());
        let window = s.explicit_window();
        let (a, b) = (s.buffer(), s.buffer());
        s.show(&window, &a, 1);
        s.show(&window, &a, 2);
        let scanned_out = s.shown();

        if killed {
            s.f.kill_client(s.id);
        } else {
            s.show(&window, &b, 3);
        }
        s.f.pump(5);
        assert_eq!(s.released(), 0, "killed: {killed}: it is on the screen");

        drop(scanned_out);
        s.f.pump(1);
        assert_eq!(s.released(), 2, "killed: {killed}");
    }
}

/// An app that stops using explicit sync.
#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_buffer_replaced_by_one_without_points_goes_back_when_the_gpu_has_read_it() {
    let Some(mut s) =
        Scene::new("a_buffer_replaced_by_one_without_points_goes_back_when_the_gpu_has_read_it")
    else {
        return;
    };
    let fence = s.fence();
    let window = s.explicit_window();
    let (a, b, c) = (s.buffer(), s.buffer(), s.buffer());
    s.show(&window, &a, 1);

    window.points.destroy();
    for buffer in [&b, &c] {
        window.surface.attach(Some(&buffer.proxy), 0, 0);
        window.surface.commit();
        s.settle();
    }
    assert_eq!(s.released(), 0, "a frame may read it");
    assert_eq!(b.releases(), 1, "this one came without a point");

    fence.fire();
    s.settle();
    assert_eq!((s.released(), a.releases()), (1, 1));
}

/// The shown buffer stays while the next picture isn't drawn yet.
#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_commit_still_being_drawn_replaces_no_buffer() {
    let Some(mut s) = Scene::new("a_commit_still_being_drawn_replaces_no_buffer") else {
        return;
    };
    s.fences(Vec::new());
    let window = s.explicit_window();
    let (a, b) = (s.buffer(), s.buffer());
    s.show(&window, &a, 1);
    s.commit(&window, &b, 2, 2);
    s.settle();
    assert_eq!(s.released(), 0, "it is still shown");

    let fence = s.fence();
    s.sync.signal(&s.acquire, 2);
    s.settle();
    assert_eq!(s.released(), 0, "a frame may read it");

    fence.fire();
    s.settle();
    assert_eq!(s.released(), 1);
}

/// The old picture of a resize samples the client's buffer until the window
/// answers and the picture is baked.
#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_buffer_goes_back_when_the_old_picture_of_a_resize_is_baked() {
    let Some(mut s) = Scene::new("a_buffer_goes_back_when_the_old_picture_of_a_resize_is_baked")
    else {
        return;
    };
    s.fences(Vec::new());
    let window = s.explicit_window();
    let (a, b, c) = (s.buffer(), s.buffer(), s.buffer());

    s.show(&window, &a, 1);
    s.resize((600, 400));
    s.show(&window, &b, 2);
    assert_eq!(s.released(), 0, "the old picture is drawn from it");

    let toplevel = s.f.client(s.id).window(&window.surface);
    toplevel.ack_last();
    toplevel.set_size(600, 400);
    s.show(&window, &c, 3);
    assert_eq!(s.f.state().resize_crossfades.len(), 1, "test setup bug");
    assert_eq!(s.released(), 2);
}

/// An app with two buffers has none to draw into while the old picture of a
/// resize keeps one of them, so that has to end by itself.
#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn an_unanswered_resize_keeps_a_buffer_no_longer_than_its_freeze() {
    let Some(mut s) = Scene::new("an_unanswered_resize_keeps_a_buffer_no_longer_than_its_freeze")
    else {
        return;
    };
    s.fences(Vec::new());
    let window = s.explicit_window();
    let (a, b) = (s.buffer(), s.buffer());
    s.show(&window, &a, 1);
    s.resize((600, 400));
    s.show(&window, &b, 2);

    let start = Instant::now();
    let mut waited = Duration::ZERO;
    while s.released() == 0 {
        assert!(waited < MAX_START_HOLD + TICK, "kept for {waited:?}");
        s.f.state().tick_window_animations_at(TICK, start + waited);
        s.f.pump(1);
        waited += TICK;
    }
    assert!(waited > TICK, "the freeze keeps it");
}

/// A window that hides keeps its last picture for a close animation, for as
/// long as one could still use it.
#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_hidden_window_gives_its_buffer_back() {
    let Some(mut s) = Scene::new("a_hidden_window_gives_its_buffer_back") else {
        return;
    };
    s.fences(Vec::new());
    let window = s.explicit_window();
    let a = s.buffer();
    s.show(&window, &a, 1);
    s.hide(&window.surface);

    let now = Instant::now();
    s.f.state().sweep_close_pixels(now);
    s.f.pump(1);
    assert_eq!(s.released(), 0, "a close would still animate it");

    s.f.state().sweep_close_pixels(now + Duration::from_secs(2));
    s.f.pump(1);
    assert_eq!(s.released(), 1);
}

/// A client that hides before it closes, whose close animation is baked from
/// the kept picture.
#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_buffer_goes_back_when_the_close_animation_is_baked() {
    let Some(mut s) = Scene::new("a_buffer_goes_back_when_the_close_animation_is_baked") else {
        return;
    };
    s.fences(Vec::new());
    let window = s.explicit_window();
    let a = s.buffer();
    s.show(&window, &a, 1);
    s.hide(&window.surface);
    assert_eq!(s.released(), 0, "the animation is drawn from it");

    let fence = s.fence();
    s.f.client(s.id).window(&window.surface).destroy();
    s.settle();
    assert_eq!(s.f.state().closing_snapshots.len(), 1, "test setup bug");
    assert_eq!(s.released(), 0, "the bake reads it");

    fence.fire();
    s.settle();
    assert_eq!(s.released(), 1);
}

#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_client_without_sync_points_gets_its_buffer_back_at_once() {
    let Some(mut s) = Scene::new("a_client_without_sync_points_gets_its_buffer_back_at_once")
    else {
        return;
    };
    let _fence = s.fence();
    let window = s.window.clone();
    let (a, b) = (s.buffer(), s.buffer());
    for buffer in [&a, &b] {
        window.attach(Some(&buffer.proxy), 0, 0);
        window.commit();
        s.settle();
    }
    assert_eq!((a.releases(), b.releases()), (1, 0));
    assert_eq!(s.f.counters()["held_buffers"], 0);
}

#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_buffer_goes_back_at_once_without_a_fence_to_wait_for() {
    // epoll can't watch /dev/null.
    let unwatchable = || std::fs::File::open("/dev/null").unwrap().into();
    for fences in [Vec::new(), vec![unwatchable()]] {
        let Some(mut s) = Scene::new("a_buffer_goes_back_at_once_without_a_fence_to_wait_for")
        else {
            return;
        };
        s.fences(fences);
        let window = s.explicit_window();
        let (a, b) = (s.buffer(), s.buffer());
        s.show(&window, &a, 1);
        s.show(&window, &b, 2);
        assert_eq!((s.released(), a.releases()), (1, 1));
    }
}

#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_buffer_read_by_two_gpus_waits_for_both() {
    for last in [0, 1] {
        let Some(mut s) = Scene::new("a_buffer_read_by_two_gpus_waits_for_both") else {
            return;
        };
        let (fences, fds): (Vec<_>, Vec<_>) = [Fence::new(), Fence::new()].into_iter().unzip();
        s.fences(fds);
        let window = s.explicit_window();
        let (a, b) = (s.buffer(), s.buffer());
        s.show(&window, &a, 1);
        s.show(&window, &b, 2);

        fences[1 - last].fire();
        s.settle();
        assert_eq!(s.released(), 0, "GPU {last} may read it");

        fences[last].fire();
        s.settle();
        assert_eq!(s.released(), 1);
    }
}

#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_fence_that_never_fires_stops_nothing_else() {
    let Some(mut s) = Scene::new("a_fence_that_never_fires_stops_nothing_else") else {
        return;
    };
    let stuck = s.fence();
    let window = s.explicit_window();
    let buffers = [s.buffer(), s.buffer(), s.buffer()];
    s.show(&window, &buffers[0], 1);
    s.show(&window, &buffers[1], 2);
    assert_eq!(s.released(), 0);

    let working = s.fence();
    working.fire();
    s.show(&window, &buffers[2], 3);
    assert_eq!(
        buffers.each_ref().map(DmaBuffer::releases),
        [0, 1, 0],
        "a later frame's fence gives its own buffer back"
    );
    drop(stuck);
}

#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn the_gpus_own_fence_gives_a_buffer_back() {
    let Some(mut s) = Scene::new("the_gpus_own_fence_gives_a_buffer_back") else {
        return;
    };
    let backend = s.f.state().backend.as_mut().unwrap();
    if backend.renderer().is_software() {
        eprintln!("skipping the_gpus_own_fence_gives_a_buffer_back: no GPU");
        return;
    }

    let window = s.explicit_window();
    let (a, b) = (s.buffer(), s.buffer());
    s.show(&window, &a, 1);
    let old = (*s.shown()).clone();
    s.commit(&window, &b, 1, 2);
    s.f.client(s.id).flush();
    for _ in 0..100 {
        s.f.pump(1);
        if s.shown() != old {
            break;
        }
    }
    // The turn that replaced it has looked for fired fences already, so even one
    // that fires at once gives it back in the next.
    assert_eq!(s.released(), 0, "it waits for a fence");

    let deadline = Instant::now() + Duration::from_secs(2);
    while s.released() == 0 && Instant::now() < deadline {
        s.f.pump(1);
    }
    assert_eq!(s.released(), 1);
}
