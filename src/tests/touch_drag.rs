//! Drag-and-drop started by a finger. With a multi-finger gesture bound, a
//! finger landing on a window is held back until no gesture can claim it, and
//! the window gets its down only then; the serial it cites from that down must
//! still be the one the touch grab holds, or no drag can start from a
//! touchscreen. That serial outlives its finger, so a drag starts only while
//! its finger is the one finger down, and never under a lock.

use std::time::Duration;

use driftwm::config::Config;
use smithay::backend::input::TouchSlot;
use smithay::input::dnd::DnDGrab;
use smithay::input::touch::TouchDownGrab;
use smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource;
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;

use super::client::{ClientId, DataSourceEvent, TouchEvent};
use super::input_backend::{touch_down, touch_down_screen_at, touch_up};
use super::session_lock::confirm_lock;
use super::{Fixture, map_window, park_view, window_by_app_id};
use crate::grabs::TouchGestureGrab;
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

    /// `a` starts dragging out of its window with an icon, citing `serial`.
    fn start_drag(&mut self, serial: u32) {
        let surface = self.a_surface.clone();
        let icon = self.f.client(self.a).create_icon_surface();
        self.f
            .client(self.a)
            .start_drag_with_icon(&surface, Some(&icon), serial);
        self.f.roundtrip(self.a);
    }

    /// The drag `a` asked for was refused: its source is cancelled, its icon
    /// is not kept, and the gesture grab it would have replaced is still live.
    fn assert_refused(&mut self) {
        assert_eq!(drag_slot(&mut self.f), None, "no drag may start");
        assert_eq!(
            self.f.client(self.a).state.data_source_events,
            [DataSourceEvent::Cancelled],
            "the refused drag's source must be cancelled"
        );
        assert!(
            self.f.state().dnd_icon.is_none(),
            "a refused drag must leave no icon to draw"
        );
        let gesture = self
            .f
            .state()
            .seat
            .get_touch()
            .unwrap()
            .with_grab(|_, grab| grab.is::<TouchGestureGrab>());
        assert_eq!(
            gesture,
            Some(true),
            "the gesture grab must be left in place"
        );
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

/// The first of two fingers lifts. Its serial still names the gesture grab,
/// but a drag citing it would follow a finger that is gone.
#[test]
fn a_drag_citing_a_lifted_finger_is_refused() {
    let mut s = scene(Config::default());
    touch_down(&mut s.f, ON_A, 0);
    touch_down(&mut s.f, ON_A + Point::from((40.0, 0.0)), 1);
    touch_up(&mut s.f, 0);
    s.f.roundtrip(s.a);
    let serial = s.down_serial(0);

    s.start_drag(serial);

    s.assert_refused();
}

#[test]
fn a_drag_while_a_second_finger_is_down_is_refused() {
    let mut s = scene(Config::default());
    touch_down(&mut s.f, ON_A, 0);
    touch_down(&mut s.f, ON_A + Point::from((40.0, 0.0)), 1);
    s.past_holdback();
    let serial = s.down_serial(0);

    s.start_drag(serial);

    s.assert_refused();
}

/// A third finger makes the sequence a system gesture, which cancels it for
/// the window; the first finger's serial still names the grab.
#[test]
fn a_drag_from_a_sequence_a_gesture_claimed_is_refused() {
    let mut s = scene(Config::default());
    touch_down(&mut s.f, ON_A, 0);
    s.past_holdback();
    let serial = s.down_serial(0);
    touch_down(&mut s.f, ON_A + Point::from((40.0, 0.0)), 1);
    touch_down(&mut s.f, ON_A + Point::from((80.0, 0.0)), 2);
    s.f.roundtrip(s.a);
    assert!(
        s.f.client(s.a)
            .state
            .touch_events
            .contains(&TouchEvent::Cancel),
        "precondition: the gesture took the sequence from the window"
    );

    s.start_drag(serial);

    s.assert_refused();
}

/// The lock screen's own finger installs a touch grab holding its serial; a
/// drag from there would look for drop targets behind the lock.
#[test]
fn a_drag_from_the_lock_screen_is_refused() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let locker = f.add_client();
    f.client(locker).get_data_device();
    f.client(locker).lock_session();
    f.roundtrip(locker);
    confirm_lock(&mut f, locker, &output);
    let lock_surface = f.client(locker).last_lock_surface().surface.clone();
    touch_down_screen_at(&mut f, ON_A, 0, 1000);
    f.roundtrip(locker);
    let serial = f
        .client(locker)
        .state
        .touch_down_serials
        .last()
        .expect("precondition: the finger landed on the lock screen")
        .1;

    f.client(locker).start_drag(&lock_surface, serial);
    f.roundtrip(locker);

    assert_eq!(drag_slot(&mut f), None, "no drag may start under a lock");
    assert_eq!(
        f.client(locker).state.data_source_events,
        [DataSourceEvent::Cancelled],
        "the refused drag's source must be cancelled"
    );
    let finger_grab = f
        .state()
        .seat
        .get_touch()
        .unwrap()
        .with_grab(|_, grab| grab.is::<TouchDownGrab<DriftWm>>());
    assert_eq!(
        finger_grab,
        Some(true),
        "the lock screen's finger must keep its grab"
    );
}
