//! Per-touchscreen output routing (`[[input.touch.devices]]`). A touchscreen
//! is a display, so its touches must land on the output it overlays — and two
//! touchscreens on two outputs must route independently, which the global
//! `[input.touch] map_to_output` cannot express. The fake touchscreen's device
//! name is what the entries match against; the real libinput tag and
//! physical-size heuristics need no coverage here because a matched entry
//! claims the device before any of them run.

use smithay::utils::{Logical, Point, Size};

use super::input_backend::{
    FakeDevice, touch_down, touch_down_screen_from, touch_motion_screen_from, touch_up,
};
use super::{Fixture, config};
use crate::state::StageWindow;

const STAND_IN_AT: Point<i32, Logical> = Point::new(400, 300);

#[test]
fn a_device_entry_pins_touch_to_its_output() {
    let mut f = Fixture::with_config(config(
        r#"
            [[input.touch.devices]]
            name = "fake-touchscreen"
            map_to_output = "HEADLESS-2"
            "#,
    ));
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));
    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out1),
        "the first output must start active, or this scenario tests nothing"
    );

    touch_down(&mut f, Point::<f64, Logical>::from((0.0, 0.0)), 0);

    // A device pinned to one output makes that output active, or every
    // camera and layer read afterwards acts on the wrong monitor.
    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out2),
        "a touchscreen with a matching entry must touch the entry's output"
    );
}

/// An entry with `map_to_output = "none"` opts its device out of the global
/// pin: the matched device runs the auto-detect chain (here: first output),
/// while an unmatched device would still get the global. This is what lets a
/// multi-touchscreen setup keep auto-detection for one panel and a manual
/// route for the other.
#[test]
fn a_matched_device_with_none_ignores_the_global_pin() {
    let mut f = Fixture::with_config(config(
        r#"
            [input.touch]
            map_to_output = "HEADLESS-2"

            [[input.touch.devices]]
            name = "fake-touchscreen"
            map_to_output = "none"
            "#,
    ));
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));
    // A dropped touch must not pass as landing on the first output.
    f.state().focused_output = Some(out2.clone());

    touch_down(&mut f, Point::<f64, Logical>::from((0.0, 0.0)), 0);

    assert!(
        f.state().seat.get_touch().unwrap().is_grabbed(),
        "the touch must be delivered, not dropped"
    );
    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out1),
        "a matched entry with \"none\" must skip the global pin, not land on it"
    );
    assert_ne!(*out1.name(), *out2.name(), "or this scenario tests nothing");
}

#[test]
fn an_unmatched_device_still_gets_the_global_pin() {
    let mut f = Fixture::with_config(config(
        r#"
            [input.touch]
            map_to_output = "HEADLESS-2"

            [[input.touch.devices]]
            name = "some other panel"
            map_to_output = "HEADLESS-1"
            "#,
    ));
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));

    touch_down(&mut f, Point::<f64, Logical>::from((0.0, 0.0)), 0);

    assert_eq!(
        f.state().focused_output.as_ref(),
        Some(&out2),
        "a touchscreen no entry matches must fall through to the global pin"
    );
    assert_ne!(*out1.name(), *out2.name(), "or this scenario tests nothing");
}

/// A finger's motion keeps mapping through its own touchscreen's output after
/// a finger lands on another touchscreen. A cache shared by every device would
/// map the drag through the other screen's camera, so the stand-in would land
/// wherever that camera looks. Starting on the title bar drives the real
/// `on_touch_down` decoration walk.
#[test]
fn a_touch_down_on_another_touchscreen_does_not_reroute_a_drag() {
    let mut f = Fixture::with_config(config(
        r#"
            [[input.touch.devices]]
            name = "left-panel"
            map_to_output = "HEADLESS-1"

            [[input.touch.devices]]
            name = "right-panel"
            map_to_output = "HEADLESS-2"
            "#,
    ));
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));
    let sid = f
        .state()
        .insert_suspended_for_test(1, STAND_IN_AT, Size::from((400, 300)), "s", "S");
    // After the insert, so nothing re-centres out1 before the first touch.
    for (out, camera) in [(&out1, (0.0, 0.0)), (&out2, (10000.0, 10000.0))] {
        let mut os = crate::state::output_state(out);
        os.camera = Point::from(camera);
        os.zoom = 1.0;
    }
    let left = FakeDevice::touchscreen_named("left-panel");
    let right = FakeDevice::touchscreen_named("right-panel");
    let pt = |x, y| Point::<f64, Logical>::from((x, y));

    // The bar band sits directly above the stand-in's content rect.
    touch_down_screen_from(&mut f, &left, pt(450.0, 296.0), 0, 1000);
    assert!(
        f.state().seat.get_touch().unwrap().is_grabbed(),
        "the bar touch must start a grab, or this scenario tests nothing"
    );
    // A slot of its own: smithay passes on libinput's per-device slot, so two
    // real panels' first fingers would both arrive as slot 0. Not modelled here.
    touch_down_screen_from(&mut f, &right, pt(500.0, 500.0), 1, 1010);
    touch_motion_screen_from(&mut f, &left, pt(570.0, 356.0), 0, 1020);

    let s = f.state().find_suspended(sid).unwrap();
    assert_eq!(
        f.state().stage.position_of(&StageWindow::Suspended(s)),
        Some(STAND_IN_AT + Point::from((120, 60))),
        "a finger landing on the other touchscreen must not re-route this \
         drag through that screen's output"
    );

    touch_up(&mut f, 0);
    touch_up(&mut f, 1);
    f.state().dismiss_suspended(sid);
}
