//! Drag-and-drop started by a finger. With a multi-finger gesture bound, a
//! finger landing on a window is held back until no gesture can claim it, and
//! the window gets its down only then; the serial it cites from that down must
//! still be the one the touch grab holds, or no drag can start from a
//! touchscreen.

use std::time::Duration;

use driftwm::config::Config;
use smithay::backend::input::TouchSlot;
use smithay::input::dnd::DnDGrab;
use smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource;
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;

use super::client::ClientId;
use super::input_backend::{touch_down, touch_up};
use super::{Fixture, map_window, park_view, window_by_app_id};
use crate::state::{DriftWm, FocusTarget, StageWindow};

const A_AT: Point<i32, Logical> = Point::new(100, 100);
const B_AT: Point<i32, Logical> = Point::new(1000, 100);
const ON_A: Point<f64, Logical> = Point::new(300.0, 250.0);

/// Two clients with a 400×300 window each, `a` at [`A_AT`] and `b` at
/// [`B_AT`], both with a data device, under a camera that makes canvas and
/// screen points the same.
struct Scene {
    f: Fixture,
    a: ClientId,
    a_surface: ClientSurface,
}

fn scene(config: Config) -> Scene {
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    let a = f.add_client();
    let b = f.add_client();
    let a_surface = map_window(&mut f, a, "a", (400, 300));
    map_window(&mut f, b, "b", (400, 300));
    for (app_id, at) in [("a", A_AT), ("b", B_AT)] {
        let window = window_by_app_id(&mut f, app_id).unwrap();
        f.state().map_window(StageWindow::Client(window), at, false);
    }
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    for id in [a, b] {
        f.client(id).get_data_device();
        f.double_roundtrip(id);
    }
    Scene { f, a, a_surface }
}

impl Scene {
    /// Wait out the hold-back, so the fingers down so far reach `a`.
    fn past_holdback(&mut self) {
        std::thread::sleep(Duration::from_millis(80));
        self.f.pump(5);
        self.f.roundtrip(self.a);
    }

    /// The serial `a` got with the down of touch point `id`.
    fn down_serial(&mut self, id: i32) -> u32 {
        let serials = &self.f.client(self.a).state.touch_down_serials;
        serials
            .iter()
            .find(|(down, _)| *down == id)
            .map(|&(_, serial)| serial)
            .unwrap_or_else(|| {
                panic!("precondition: a got no down for touch point {id}: {serials:?}")
            })
    }

    /// `a` starts dragging out of its window, citing `serial`.
    fn start_drag(&mut self, serial: u32) {
        let surface = self.a_surface.clone();
        self.f.client(self.a).start_drag(&surface, serial);
        self.f.roundtrip(self.a);
    }
}

/// The slot the live touch drag follows; `None` when no drag holds the touch.
fn drag_slot(f: &mut Fixture) -> Option<TouchSlot> {
    f.state()
        .seat
        .get_touch()
        .unwrap()
        .with_grab(|_, grab| {
            grab.is::<DnDGrab<DriftWm, WlDataSource, FocusTarget>>()
                .then(|| grab.start_data().slot)
        })
        .flatten()
}

fn slot(n: u32) -> TouchSlot {
    TouchSlot::from(Some(n))
}

#[test]
fn a_held_back_finger_can_start_a_drag_once_its_down_is_sent() {
    let mut s = scene(Config::default());
    touch_down(&mut s.f, ON_A, 0);
    s.past_holdback();
    let serial = s.down_serial(0);

    s.start_drag(serial);

    assert_eq!(
        drag_slot(&mut s.f),
        Some(slot(0)),
        "the drag must start, following the finger"
    );
}

/// A lift sends what was held back at once. The first finger's down keeps its
/// serial on that path too, and the drag that cites it follows that finger.
#[test]
fn a_finger_held_back_until_another_lifts_can_start_a_drag() {
    let mut s = scene(Config::default());
    touch_down(&mut s.f, ON_A, 0);
    touch_down(&mut s.f, ON_A + Point::from((40.0, 0.0)), 1);
    touch_up(&mut s.f, 1);
    s.f.roundtrip(s.a);
    let serial = s.down_serial(0);

    s.start_drag(serial);

    assert_eq!(
        drag_slot(&mut s.f),
        Some(slot(0)),
        "the drag must start, following the finger still down"
    );
}
