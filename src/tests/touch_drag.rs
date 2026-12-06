//! Drag-and-drop started by a finger. With a multi-finger gesture bound, a
//! finger landing on a window is held back until no gesture can claim it, and
//! the window gets its down only then; the serial it cites from that down must
//! still be the one the touch grab holds, or no drag can start from a
//! touchscreen. That serial outlives its finger, so a drag starts only while
//! the finger whose down a client got with it is the one finger down and no
//! gesture has claimed it, and never under a lock. The drag offers itself to
//! whatever lies under its finger, and its icon is drawn there.

use std::collections::HashSet;
use std::time::Duration;

use driftwm::config::{BTN_LEFT, Config};
use smithay::backend::input::TouchSlot;
use smithay::input::dnd::DnDGrab;
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource;
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use super::client::{ClientId, DataDeviceEvent, DataSourceEvent, LayerConfigureProps, TouchEvent};
use super::input_backend::{
    FakeDevice, pointer_relative_motion, pointer_to, press, touch_down, touch_down_screen_at,
    touch_down_screen_from, touch_motion, touch_motion_screen_at, touch_motion_screen_from,
    touch_up, touch_up_from,
};
use super::session_lock::confirm_lock;
use super::touch_output::{left_panel, two_panels};
use super::{Fixture, config, give_ssd, map_window, park_view, window_by_app_id};
use crate::state::{DriftWm, FocusTarget, StageWindow, output_state};

const A_AT: Point<i32, Logical> = Point::new(100, 100);
const B_AT: Point<i32, Logical> = Point::new(1000, 100);
const ON_A: Point<f64, Logical> = Point::new(300.0, 250.0);
const ON_B: Point<f64, Logical> = Point::new(1200.0, 250.0);
const ON_CANVAS: Point<f64, Logical> = Point::new(700.0, 700.0);

/// Two clients with a 400×300 window each, `a` at [`A_AT`] and `b` at
/// [`B_AT`], both with a data device, under a camera that makes canvas and
/// screen points the same.
struct Scene {
    f: Fixture,
    a: ClientId,
    a_surface: ClientSurface,
    b: ClientId,
    b_surface: ClientSurface,
}

fn scene(config: Config) -> Scene {
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    let a = f.add_client();
    let b = f.add_client();
    let a_surface = map_window(&mut f, a, "a", (400, 300));
    let b_surface = map_window(&mut f, b, "b", (400, 300));
    for (app_id, at) in [("a", A_AT), ("b", B_AT)] {
        let window = window_by_app_id(&mut f, app_id).unwrap();
        f.state().map_window(StageWindow::Client(window), at, false);
    }
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    for id in [a, b] {
        f.client(id).get_data_device();
        f.double_roundtrip(id);
    }
    Scene {
        f,
        a,
        a_surface,
        b,
        b_surface,
    }
}

/// No finger-count tier bound at all, so a finger on a window reaches it at
/// once instead of being held back.
fn touch_unbound() -> Config {
    config("[bindings]\ndisable_defaults = [\"touch\"]\n")
}

impl Scene {
    /// Wait out the hold-back, so the fingers down so far reach `a`.
    fn past_holdback(&mut self) {
        std::thread::sleep(Duration::from_millis(80));
        self.f.pump(5);
        self.f.roundtrip(self.a);
    }

    /// The serial `a` got with the latest down of touch point `id`.
    fn down_serial(&mut self, id: i32) -> u32 {
        let serials = &self.f.client(self.a).state.touch_down_serials;
        serials
            .iter()
            .rfind(|(down, _)| *down == id)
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

    /// The finger in slot 0 moves to `to`. Two roundtrips for `b`, so its
    /// answer to an `enter` is back before the next event.
    fn finger_to(&mut self, to: Point<f64, Logical>) {
        touch_motion(&mut self.f, to, 0);
        self.f.state().frame_touch_if_owed();
        self.f.double_roundtrip(self.b);
    }

    /// The finger in slot 0 lifts.
    fn lift(&mut self) {
        touch_up(&mut self.f, 0);
        self.f.state().frame_touch_if_owed();
        self.f.roundtrip(self.b);
        self.f.roundtrip(self.a);
    }

    fn b_enter(&self) -> DataDeviceEvent {
        DataDeviceEvent::Enter {
            surface: self.b_surface.clone(),
        }
    }

    /// Every `wl_data_device` enter, leave and drop `b` has received.
    fn b_drag_events(&mut self) -> Vec<DataDeviceEvent> {
        self.f.client(self.b).state.data_device_events.clone()
    }

    /// The drag is over: no touch grab is left, and no icon to draw.
    fn assert_drag_over(&mut self) {
        assert!(
            !self.f.state().seat.get_touch().unwrap().is_grabbed(),
            "no touch grab may outlive the drag"
        );
        assert!(
            self.f.state().dnd_icon.is_none(),
            "the drag's icon must go with it"
        );
    }

    /// The drag `a` asked for was refused: its source is cancelled at once and
    /// no icon is drawn, and the finger in `slot` moving over `b` and lifting
    /// there offers no window a drop. Returns the touch events `a` got from
    /// that motion and lift.
    fn assert_refused(&mut self, slot: u32) -> Vec<(TouchEvent, i32)> {
        assert_eq!(
            self.f.client(self.a).state.data_source_events,
            [DataSourceEvent::Cancelled],
            "the refused drag's source must be cancelled"
        );
        let output = self.f.state().active_output().unwrap();
        assert_eq!(
            self.f.state().touch_drag_icon_at(&output, 1.0),
            None,
            "a refused drag must leave no icon to draw"
        );
        let seen = self.f.client(self.a).state.touch_ids.len();
        touch_motion(&mut self.f, ON_B, slot);
        self.f.state().frame_touch_if_owed();
        self.f.double_roundtrip(self.b);
        touch_up(&mut self.f, slot);
        self.f.state().frame_touch_if_owed();
        self.f.roundtrip(self.b);
        self.f.roundtrip(self.a);
        for id in [self.a, self.b] {
            let events = &self.f.client(id).state.data_device_events;
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, DataDeviceEvent::Enter { .. })),
                "no window may be offered a drop: {events:?}"
            );
        }
        self.f.client(self.a).state.touch_ids[seen..].to_vec()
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
fn a_held_back_finger_drags_from_one_window_and_drops_on_another() {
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

    s.finger_to(ON_B);
    assert_eq!(
        s.b_drag_events(),
        [s.b_enter()],
        "the window under the finger must be offered the drop"
    );
    assert!(
        s.f.client(s.b).state.touch_events.is_empty(),
        "the drag reaches it on wl_data_device alone, not on wl_touch: {:?}",
        s.f.client(s.b).state.touch_events
    );

    s.lift();
    let b_events = s.b_drag_events();
    assert!(
        b_events.contains(&DataDeviceEvent::Drop),
        "the lift must drop onto the window under the finger: {b_events:?}"
    );
    assert_eq!(
        s.f.client(s.a).state.data_source_events,
        [DataSourceEvent::DropPerformed]
    );
    s.assert_drag_over();
}

/// With no gesture bound, nothing is held back and the serial matched before
/// any of this; the drop target is what has to be found.
#[test]
fn a_finger_drags_and_drops_with_no_gesture_bound() {
    let mut s = scene(touch_unbound());
    touch_down(&mut s.f, ON_A, 0);
    s.f.roundtrip(s.a);
    let serial = s.down_serial(0);
    s.start_drag(serial);

    s.finger_to(ON_B);
    s.lift();

    assert_eq!(
        s.b_drag_events(),
        [s.b_enter(), DataDeviceEvent::Drop, DataDeviceEvent::Leave]
    );
    assert_eq!(
        s.f.client(s.a).state.data_source_events,
        [DataSourceEvent::DropPerformed]
    );
    s.assert_drag_over();
}

/// A target the finger left is not dropped on: the lift over bare canvas
/// cancels the drag.
#[test]
fn a_drag_lifted_over_bare_canvas_is_cancelled() {
    let mut s = scene(Config::default());
    touch_down(&mut s.f, ON_A, 0);
    s.past_holdback();
    let serial = s.down_serial(0);
    s.start_drag(serial);

    s.finger_to(ON_B);
    s.finger_to(ON_CANVAS);
    s.lift();

    assert_eq!(s.b_drag_events(), [s.b_enter(), DataDeviceEvent::Leave]);
    assert_eq!(
        s.f.client(s.a).state.data_source_events,
        [DataSourceEvent::Cancelled]
    );
    s.assert_drag_over();
}

/// The drag's lift ends the touch point the window started it from, so the
/// next finger there is a fresh sequence, and can drag again.
#[test]
fn a_drags_lift_ends_the_touch_point_it_started_from() {
    let mut s = scene(Config::default());
    touch_down(&mut s.f, ON_A, 0);
    s.past_holdback();
    let serial = s.down_serial(0);
    s.start_drag(serial);
    s.finger_to(ON_B);

    s.lift();
    let ids = s.f.client(s.a).state.touch_ids.clone();
    assert_eq!(
        ids.last(),
        Some(&(TouchEvent::Up, 0)),
        "the window must see its touch point end: {ids:?}"
    );
    let ups = ids.iter().filter(|e| **e == (TouchEvent::Up, 0)).count();
    assert_eq!(ups, 1, "the touch point must end once: {ids:?}");
    assert!(
        s.f.client(s.b).state.touch_events.is_empty(),
        "the window dropped on gets no touch event from the drag: {:?}",
        s.f.client(s.b).state.touch_events
    );

    touch_down(&mut s.f, ON_A, 0);
    s.past_holdback();
    let mut down = HashSet::new();
    for (event, id) in s.f.client(s.a).state.touch_ids.clone() {
        match event {
            TouchEvent::Down => assert!(down.insert(id), "a second down on live point {id}"),
            TouchEvent::Up => assert!(down.remove(&id), "an up on point {id}, not down"),
            _ => {}
        }
    }
    let serial = s.down_serial(0);
    s.start_drag(serial);
    assert_eq!(
        drag_slot(&mut s.f),
        Some(slot(0)),
        "a second drag must start"
    );
}

/// Two touchscreens on two outputs, and a client with a window at [`A_AT`]
/// and a data device. The first output's canvas and screen points are the
/// same; the second looks at canvas far away.
struct Panels {
    f: Fixture,
    out1: Output,
    out2: Output,
    a: ClientId,
    a_surface: ClientSurface,
}

fn panels() -> Panels {
    let (mut f, out1, out2) = two_panels();
    let a = f.add_client();
    let a_surface = map_window(&mut f, a, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    f.state()
        .map_window(StageWindow::Client(window), A_AT, false);
    for (output, camera) in [(&out1, (0.0, 0.0)), (&out2, (10000.0, 10000.0))] {
        let mut os = output_state(output);
        os.camera = Point::from(camera);
        os.camera_target = None;
        os.zoom = 1.0;
        os.zoom_target = None;
    }
    f.client(a).get_data_device();
    f.double_roundtrip(a);
    Panels {
        f,
        out1,
        out2,
        a,
        a_surface,
    }
}

/// A bar is found by the output the pick runs for. The mouse took that to the
/// other output mid-drag; the finger's own output must still be searched.
#[test]
fn a_drag_finds_a_bar_on_the_fingers_output_while_the_mouse_is_on_another() {
    let Panels {
        mut f,
        out1,
        out2,
        a,
        a_surface,
    } = panels();
    let bar = f.add_client();
    f.double_roundtrip(bar);
    let out1_wl = f.client(bar).output(&out1.name());
    let layer = f
        .client(bar)
        .create_layer(Some(&out1_wl), zwlr_layer_shell_v1::Layer::Top, "bar");
    let bar_surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        size: Some((400, 50)),
        anchor: Some(zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Left),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(bar);
    let layer = f.client(bar).layer(&bar_surface);
    layer.set_size(400, 50);
    layer.attach_new_buffer();
    layer.ack_last_and_commit();
    f.double_roundtrip(bar);
    f.client(bar).get_data_device();
    f.double_roundtrip(bar);
    let left = left_panel();

    touch_down_screen_from(&mut f, &left, ON_A, 0, 1000);
    std::thread::sleep(Duration::from_millis(80));
    f.pump(5);
    f.roundtrip(a);
    let serial = f.client(a).state.touch_down_serials[0].1;
    f.client(a).start_drag(&a_surface, serial);
    f.roundtrip(a);
    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((2500.0, 0.0)));
    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out2),
        "precondition: the mouse took the focused output to the other panel"
    );

    touch_motion_screen_from(&mut f, &left, Point::from((200.0, 25.0)), 0, 1100);
    f.state().frame_touch_if_owed();
    f.double_roundtrip(bar);

    assert_eq!(
        f.client(bar).state.data_device_events,
        [DataDeviceEvent::Enter {
            surface: bar_surface
        }],
        "the bar under the finger must be offered the drop"
    );
}

/// The icon is drawn under the finger the drag follows, on that finger's
/// output alone, and not at the pointer: a mouse moving elsewhere shows the
/// pointer again but does not take the icon along, and a camera moving under
/// a finger that holds still does not move it either.
#[test]
fn a_touch_drags_icon_stays_under_its_finger() {
    let Panels {
        mut f,
        out1,
        out2,
        a,
        a_surface,
    } = panels();
    let left = left_panel();
    let icon_at = |f: &mut Fixture, output: &Output| f.state().touch_drag_icon_at(output, 1.0);

    touch_down_screen_from(&mut f, &left, ON_A, 0, 1000);
    std::thread::sleep(Duration::from_millis(80));
    f.pump(5);
    touch_motion_screen_from(&mut f, &left, Point::from((330.0, 250.0)), 0, 1050);
    f.roundtrip(a);
    let serial = f.client(a).state.touch_down_serials[0].1;
    let icon = f.client(a).create_icon_surface();
    f.client(a)
        .start_drag_with_icon(&a_surface, Some(&icon), serial);
    f.roundtrip(a);
    f.state().dnd_icon.as_mut().unwrap().offset = Point::from((-10, -5));
    assert_eq!(
        icon_at(&mut f, &out1),
        Some(Point::from((320, 245))),
        "the icon starts where the finger is, not where it went down, shifted by its offset"
    );
    assert_eq!(icon_at(&mut f, &out2), None, "no icon on another output");

    touch_motion_screen_from(&mut f, &left, Point::from((800.0, 600.0)), 0, 1100);
    assert_eq!(
        icon_at(&mut f, &out1),
        Some(Point::from((790, 595))),
        "the icon follows the finger"
    );

    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((2500.0, 0.0)));
    assert!(
        !f.state().cursor.hidden_by_touch,
        "precondition: the mouse shows the pointer again"
    );
    assert_eq!(
        icon_at(&mut f, &out1),
        Some(Point::from((790, 595))),
        "the mouse moving on another output leaves the icon at the finger"
    );
    assert_eq!(
        icon_at(&mut f, &out2),
        None,
        "nor does the icon go to the mouse"
    );
    assert!(
        f.state().pointer_drag_icon().is_none(),
        "the pointer, shown again, must not draw the touch drag's icon"
    );

    output_state(&out1).camera = Point::from((200.0, 300.0));
    assert_eq!(
        icon_at(&mut f, &out1),
        Some(Point::from((790, 595))),
        "a camera moving under a still finger leaves the icon under it"
    );

    touch_up_from(&mut f, &left, 0);
    f.roundtrip(a);
    assert_eq!(
        icon_at(&mut f, &out1),
        None,
        "no icon once the drag is over"
    );
}

/// A mouse drag keeps its icon at the pointer while a finger rests on the
/// screen.
#[test]
fn a_pointer_drags_icon_is_not_drawn_at_a_finger() {
    let mut s = scene(touch_unbound());
    let output = s.f.state().active_output().unwrap();
    touch_down(&mut s.f, ON_CANVAS, 1);
    pointer_to(&mut s.f, &FakeDevice::mouse(), ON_A);
    press(&mut s.f, &FakeDevice::mouse(), BTN_LEFT);
    s.f.roundtrip(s.a);
    let serial =
        s.f.client(s.a)
            .state
            .pointer_button_serial
            .expect("precondition: the press reached a");

    s.start_drag(serial);

    assert!(
        s.f.state().pointer_drag_icon().is_some(),
        "the pointer must draw its own drag's icon"
    );
    assert_eq!(
        s.f.state().touch_drag_icon_at(&output, 1.0),
        None,
        "no finger may draw it"
    );
}

/// A second finger that comes and goes mid-drag takes neither the drag nor
/// its icon.
#[test]
fn a_second_finger_during_a_drag_leaves_it_with_the_first() {
    let mut s = scene(Config::default());
    let output = s.f.state().active_output().unwrap();
    touch_down(&mut s.f, ON_A, 0);
    s.past_holdback();
    let serial = s.down_serial(0);
    s.start_drag(serial);
    let icon_before = s.f.state().touch_drag_icon_at(&output, 1.0);
    assert!(icon_before.is_some(), "precondition: the drag has an icon");

    touch_down(&mut s.f, ON_CANVAS, 1);
    touch_motion(&mut s.f, ON_B, 1);
    touch_up(&mut s.f, 1);
    s.f.state().frame_touch_if_owed();
    s.f.roundtrip(s.a);

    assert_eq!(drag_slot(&mut s.f), Some(slot(0)), "the drag must live on");
    assert_eq!(
        s.f.state().touch_drag_icon_at(&output, 1.0),
        icon_before,
        "the icon must stay with the first finger"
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

    assert_eq!(
        s.assert_refused(1),
        [(TouchEvent::Motion, 1), (TouchEvent::Up, 1)],
        "the window must keep the finger still down"
    );
}

#[test]
fn a_drag_while_a_second_finger_is_down_is_refused() {
    let mut s = scene(Config::default());
    touch_down(&mut s.f, ON_A, 0);
    touch_down(&mut s.f, ON_A + Point::from((40.0, 0.0)), 1);
    s.past_holdback();
    let serial = s.down_serial(0);

    s.start_drag(serial);

    assert_eq!(
        s.assert_refused(0),
        [(TouchEvent::Motion, 0), (TouchEvent::Up, 0)],
        "the window must keep the finger"
    );
}

/// A new finger lands while the first lifts, and takes its slot. The first
/// finger's serial still names the grab, but the one finger down is not the
/// finger it was minted for.
#[test]
fn a_drag_citing_a_finger_whose_slot_a_new_finger_took_is_refused() {
    let mut s = scene(Config::default());
    touch_down(&mut s.f, ON_A, 0);
    touch_down(&mut s.f, ON_A + Point::from((40.0, 0.0)), 1);
    touch_up(&mut s.f, 0);
    s.f.roundtrip(s.a);
    let serial = s.down_serial(0);
    touch_down(&mut s.f, ON_A + Point::from((80.0, 0.0)), 0);
    touch_up(&mut s.f, 1);
    s.f.roundtrip(s.a);
    assert_ne!(
        s.down_serial(0),
        serial,
        "precondition: the new finger reached the window in the first one's slot"
    );

    s.start_drag(serial);

    assert_eq!(
        s.assert_refused(0),
        [(TouchEvent::Motion, 0), (TouchEvent::Up, 0)],
        "the window must keep the new finger"
    );
}

/// A third finger makes the sequence a system gesture, which cancels it for
/// the window. Once the other two lift, the first finger is the one finger
/// down again and its serial still names the grab, but the finger is the
/// gesture's.
#[test]
fn a_drag_from_the_last_finger_of_a_claimed_gesture_is_refused() {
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
    touch_up(&mut s.f, 1);
    touch_up(&mut s.f, 2);

    s.start_drag(serial);

    assert_eq!(
        s.assert_refused(0),
        [],
        "the finger must stay the gesture's"
    );
}

/// A finger on a pinned window's title bar moves the window, and focuses it
/// with the finger's serial, the one the move grab holds. The window never got
/// the finger's down, so a drag citing that focus must leave the move alone.
#[test]
fn a_drag_citing_the_focus_a_pinned_title_bar_touch_gave_is_refused() {
    let mut s = scene(Config::default());
    let window = window_by_app_id(&mut s.f, "a").unwrap();
    give_ssd(&mut s.f, &window);
    s.f.state().pin_window(&window).unwrap();
    // The bar is 25px tall, above the window's top edge at A_AT.
    touch_down(&mut s.f, Point::from((200.0, 88.0)), 0);
    s.f.roundtrip(s.a);
    let serial =
        s.f.client(s.a)
            .state
            .keyboard_enter_serial
            .expect("precondition: the touch focused a");
    let grab_serial =
        s.f.state()
            .seat
            .get_touch()
            .unwrap()
            .with_grab(|serial, _| u32::from(serial));
    assert_eq!(
        grab_serial,
        Some(serial),
        "precondition: the move grab holds the serial a was focused with"
    );
    let pinned_at = |f: &mut Fixture| f.state().stage.pin_of(&window).unwrap().screen_pos;
    let before = pinned_at(&mut s.f);

    s.start_drag(serial);

    assert_eq!(s.assert_refused(0), [], "the window never had the finger");
    assert_ne!(
        pinned_at(&mut s.f),
        before,
        "the finger must still have moved the window"
    );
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

    let icon = f.client(locker).create_icon_surface();
    f.client(locker)
        .start_drag_with_icon(&lock_surface, Some(&icon), serial);
    f.roundtrip(locker);

    assert_eq!(
        f.client(locker).state.data_source_events,
        [DataSourceEvent::Cancelled],
        "the refused drag's source must be cancelled"
    );
    assert_eq!(
        f.state().touch_drag_icon_at(&output, 1.0),
        None,
        "a refused drag must leave no icon to draw"
    );
    let seen = f.client(locker).state.touch_ids.len();
    touch_motion_screen_at(&mut f, ON_B, 0, 1100);
    touch_up(&mut f, 0);
    f.state().frame_touch_if_owed();
    f.roundtrip(locker);
    assert_eq!(
        f.client(locker).state.touch_ids[seen..],
        [(TouchEvent::Motion, 0), (TouchEvent::Up, 0)],
        "the lock screen must keep its finger"
    );
    assert_eq!(
        f.client(locker).state.data_device_events,
        [],
        "nothing may be offered a drop"
    );
}
