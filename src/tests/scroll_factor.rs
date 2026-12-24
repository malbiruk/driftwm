//! The window rule `scroll_factor`: what the app under the pointer gets from a
//! wheel or a trackpad is multiplied, and what driftwm does with a scroll itself
//! is not. Each scenario reads the whole `wl_pointer` frame, so an axis that
//! wasn't turned shows as well. Times are pinned (see `scroll_liftoff.rs`).

use driftwm::config::BTN_LEFT;
use smithay::backend::input::AxisSource;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use wayland_client::WEnum;
use wayland_client::protocol::wl_pointer::{Axis, AxisSource as ClientSource};
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

use crate::state::StageWindow;

use super::client::PointerLogEvent::{
    self, Scroll, ScrollNotches, ScrollSource, ScrollStop, ScrollUnits,
};
use super::client::{ClientId, PointerLog, PopupProps};
use super::input_backend::{
    FakeDevice, axis_both_at, key_press, key_release, pointer_to, press, release,
    trackpad_scroll_axes_at, trackpad_scroll_lift_at,
};
use super::{
    Fixture, adopt_last_configure, config, map_popup_with, map_top_layer, map_window, park_view,
    pointer_focus, server_surface, to_canvas, window_by_app_id,
};

const KEY_LEFTALT: u32 = 56;
const KEY_LEFTMETA: u32 = 125;

const H: WEnum<Axis> = WEnum::Value(Axis::HorizontalScroll);
const V: WEnum<Axis> = WEnum::Value(Axis::VerticalScroll);
const WHEEL: PointerLogEvent = ScrollSource(WEnum::Value(ClientSource::Wheel));
const FINGER: PointerLogEvent = ScrollSource(WEnum::Value(ClientSource::Finger));

/// The middles of the two windows of [`Scene`].
const APP: (f64, f64) = (300.0, 250.0);
const OTHER: (f64, f64) = (900.0, 250.0);

type Frame = Vec<PointerLogEvent>;

fn rule(app_id: &str, factor: f64) -> String {
    format!("[[window_rules]]\napp_id = \"{app_id}\"\nscroll_factor = {factor:?}\n")
}

/// `axis` turned by a wheel. A notch, 120 units, is 15 px.
fn wheel(axis: WEnum<Axis>, units: i32) -> Frame {
    let px = f64::from(units) / 8.0;
    vec![WHEEL, ScrollUnits { axis, units }, Scroll { axis, px }]
}

fn finger(axes: &[(WEnum<Axis>, f64)]) -> Frame {
    let scrolls = axes.iter().map(|&(axis, px)| Scroll { axis, px });
    [FINGER].into_iter().chain(scrolls).collect()
}

/// "app" and "other", 400x300 each, on clients of their own.
struct Scene {
    f: Fixture,
    app: (ClientId, ClientSurface, PointerLog),
    other: (ClientId, ClientSurface, PointerLog),
    clock: u32,
}

fn scene(toml: &str) -> Scene {
    scene_with(toml, 9)
}

/// Apps built for `version` of `wl_pointer`.
fn scene_with(toml: &str, version: u32) -> Scene {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    let mut window = |app_id: &str, x: i32| {
        let id = f.add_client();
        let surface = map_window(&mut f, id, app_id, (400, 300));
        let window = window_by_app_id(&mut f, app_id).unwrap();
        if !f.state().stage.is_pinned(&window) {
            f.state()
                .map_window(StageWindow::Client(window), (x, 100), false);
        }
        (id, surface, f.client(id).pointer_log(version))
    };
    let app = window("app", 100);
    let other = window("other", 700);
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    let mut s = Scene {
        f,
        app,
        other,
        clock: 10_000,
    };
    s.point_at(APP);
    s
}

impl Scene {
    fn point_at(&mut self, at: (f64, f64)) {
        pointer_to(&mut self.f, &FakeDevice::mouse(), Point::from(at));
        self.of_app();
        self.of_other();
    }

    fn tick(&mut self) -> u32 {
        self.clock += 4;
        self.clock
    }

    /// Turn a wheel by `units`, which move 15 px a notch.
    fn turn(&mut self, axis: WEnum<Axis>, units: f64) {
        let time = self.tick();
        let (amount, v120) = (Some(units / 8.0), Some(units));
        let on_axis = |value| {
            if axis == H {
                (value, None)
            } else {
                (None, value)
            }
        };
        axis_both_at(
            &mut self.f,
            &FakeDevice::mouse(),
            AxisSource::Wheel,
            on_axis(amount),
            on_axis(v120),
            time,
        );
    }

    fn drag_fingers(&mut self, amount: (Option<f64>, Option<f64>)) {
        let time = self.tick();
        trackpad_scroll_axes_at(&mut self.f, &FakeDevice::touchpad(), amount, time);
    }

    fn lift(&mut self) {
        let time = self.tick();
        trackpad_scroll_lift_at(&mut self.f, &FakeDevice::touchpad(), time);
    }

    /// What "app" has got since the last call.
    fn of_app(&mut self) -> Vec<Frame> {
        self.f.double_roundtrip(self.app.0);
        let frames = self.app.2.frames();
        self.app.2.clear();
        frames
    }

    fn of_other(&mut self) -> Vec<Frame> {
        self.f.double_roundtrip(self.other.0);
        let frames = self.other.2.frames();
        self.other.2.clear();
        frames
    }
}

#[test]
fn a_trackpad_scroll_is_multiplied_on_each_axis_and_a_lift_stays_a_stop() {
    let mut s = scene(&rule("app", 0.5));
    s.drag_fingers((Some(10.0), Some(-30.0)));
    s.drag_fingers((None, Some(10.0)));
    s.lift();
    assert_eq!(
        s.of_app(),
        [
            finger(&[(H, 5.0), (V, -15.0)]),
            finger(&[(V, 5.0)]),
            vec![FINGER, ScrollStop(H), ScrollStop(V)],
        ]
    );
}

/// The spike is capped at 1.1 of the 15 px before it, 16.5, and the lift parts
/// with 0.3 of them, 4.5. Both are measured on what the pad reports, and
/// multiplied once.
#[test]
fn liftoff_damping_measures_the_scroll_before_it_is_multiplied() {
    let damping = "[input.trackpad]\nscroll_liftoff_damping = true\n";
    let mut s = scene(&format!("{damping}{}", rule("app", 0.5)));
    for amount in [15.0, 15.0, 15.0, 15.0, 150.0] {
        s.drag_fingers((None, Some(amount)));
    }
    s.clock += 1000;
    for _ in 0..4 {
        s.drag_fingers((None, Some(15.0)));
    }
    s.lift();

    let moved = |px: f64| finger(&[(V, px)]);
    let mut expected = vec![moved(7.5); 4];
    expected.push(moved(8.25));
    expected.extend(vec![moved(7.5); 4]);
    expected.push(moved(2.25));
    expected.push(vec![FINGER, ScrollStop(H), ScrollStop(V)]);
    assert_eq!(s.of_app(), expected);
}

#[test]
fn a_notch_is_multiplied_in_units_and_in_distance() {
    for (factor, units) in [(0.5, 60), (3.0, 360), (1.0, 120)] {
        for axis in [H, V] {
            let mut s = scene(&rule("app", factor));
            s.turn(axis, 120.0);
            s.turn(axis, -120.0);
            let expected = [wheel(axis, units), wheel(axis, -units)];
            assert_eq!(s.of_app(), expected, "{factor} {axis:?}");
        }
    }
}

/// Nested in another desktop, driftwm can get a distance alone.
#[test]
fn an_axis_without_units_is_multiplied_like_a_trackpad() {
    let mut s = scene(&rule("app", 0.5));
    let (mouse, time) = (FakeDevice::mouse(), s.tick());
    let amount = (Some(10.0), Some(15.0));
    let v120 = (None, Some(120.0));
    axis_both_at(&mut s.f, &mouse, AxisSource::Wheel, amount, v120, time);
    let time = s.tick();
    axis_both_at(
        &mut s.f,
        &mouse,
        AxisSource::Wheel,
        amount,
        (None, None),
        time,
    );

    let across = Scroll { axis: H, px: 5.0 };
    let down = Scroll { axis: V, px: 7.5 };
    let units = ScrollUnits { axis: V, units: 60 };
    assert_eq!(
        s.of_app(),
        [vec![WHEEL, units, across, down], vec![WHEEL, across, down]]
    );
}

/// The units and the px of the frames that carry any, every one of them in step
/// at 15 px for 120 units. A frame in between is empty.
fn totals(frames: Vec<Frame>, axis: WEnum<Axis>) -> (i32, f64) {
    let mut total = (0, 0.0);
    for frame in frames.iter().filter(|frame| !frame.is_empty()) {
        let [_, ScrollUnits { units, .. }, Scroll { px, .. }] = frame[..] else {
            panic!("half a scroll: {frame:?}");
        };
        assert_eq!(*frame, wheel(axis, units));
        assert_ne!(units, 0);
        total = (total.0 + units, total.1 + px);
    }
    total
}

#[test]
fn a_wheel_with_fine_steps_loses_nothing_at_a_small_factor() {
    for (step, events, factor, units) in [
        (15.0, 160, 0.1, 240),
        (15.0, 160, 0.5, 1200),
        (-15.0, 160, 0.1, -240),
        // Less than one unit an event, so most have nothing to send.
        (2.0, 160, 0.1, 32),
        // 0.12 is a hair off in binary: cut and not rounded, 71 would go out.
        (120.0, 5, 0.12, 72),
    ] {
        let mut s = scene(&rule("app", factor));
        for _ in 0..events {
            s.turn(V, step);
        }
        assert_eq!(
            totals(s.of_app(), V),
            (units, f64::from(units) / 8.0),
            "{step} units at {factor}"
        );
    }
}

/// 7.5 units an event, so what one axis leaves would tilt the other.
#[test]
fn each_axis_of_a_wheel_keeps_its_own_rest() {
    let mut s = scene(&rule("app", 0.5));
    let (mut across, mut down) = (vec![], vec![]);
    for _ in 0..20 {
        s.turn(H, 15.0);
        across.extend(s.of_app());
        s.turn(V, 15.0);
        down.extend(s.of_app());
    }
    assert_eq!((totals(across, H).0, totals(down, V).0), (150, 150));
}

/// It is told whole notches only: at 0.5 one step for every second one.
#[test]
fn an_app_that_knows_only_whole_notches_moves_at_every_second_one() {
    let mut s = scene_with(&rule("app", 0.5), 7);
    for _ in 0..4 {
        s.turn(V, 120.0);
    }
    let moved = Scroll { axis: V, px: 7.5 };
    let step = ScrollNotches {
        axis: V,
        notches: 1,
    };
    let (between, at_a_step) = (vec![WHEEL, moved], vec![WHEEL, step, moved]);
    assert_eq!(
        s.of_app(),
        [between.clone(), at_a_step.clone(), between, at_a_step]
    );
}

/// Fine steps leave a rest behind, which is not for the other window.
#[test]
fn a_window_without_the_rule_gets_the_scroll_as_it_comes() {
    let mut s = scene(&rule("app", 0.5));
    s.turn(V, -15.0);
    assert_eq!(s.of_app(), [wheel(V, -8)]);

    s.point_at(OTHER);
    for units in [1.0, 120.0, 7.0] {
        s.turn(V, units);
    }
    s.drag_fingers((Some(0.25), Some(-10.0)));
    s.lift();
    assert_eq!(
        s.of_other(),
        [
            wheel(V, 1),
            wheel(V, 120),
            wheel(V, 7),
            finger(&[(H, 0.25), (V, -10.0)]),
            vec![FINGER, ScrollStop(H), ScrollStop(V)],
        ]
    );
}

/// With the keyboard on the other window, whose factor is another one.
#[test]
fn the_window_under_the_pointer_says_the_factor() {
    let mut s = scene(&format!("{}{}", rule("app", 0.5), rule("other", 2.0)));
    for (at, focused, expected) in [
        (APP, "other", (vec![wheel(V, 60)], vec![])),
        (OTHER, "app", (vec![], vec![wheel(V, 240)])),
    ] {
        let window = window_by_app_id(&mut s.f, focused).unwrap();
        s.f.state()
            .raise_and_focus(&window, SERIAL_COUNTER.next_serial());
        s.point_at(at);
        s.turn(V, 120.0);
        assert_eq!(
            (s.of_app(), s.of_other()),
            expected,
            "{focused} has the focus"
        );
    }
}

#[test]
fn a_menu_scrolls_as_its_window() {
    let mut s = scene(&rule("app", 0.5));
    let (id, surface, _) = s.app.clone();
    let props = PopupProps {
        offset: (500, 150),
        ..Default::default()
    };
    let menu = map_popup_with(&mut s.f, id, &surface, props);
    let popup = s.f.client(id).popup(&menu);
    popup.set_size(200, 100);
    popup.commit();
    s.point_at((600.0, 250.0));
    let app = window_by_app_id(&mut s.f, "app").unwrap();
    let under = pointer_focus(&mut s.f).expect("precondition: beside the window");
    assert_ne!(under, server_surface(&app), "precondition");

    s.turn(V, 120.0);
    assert_eq!(s.of_app(), [wheel(V, 60)]);
}

/// A panel has no window rules, also not those of the window below it.
#[test]
fn a_panel_over_the_window_gets_the_scroll_as_it_comes() {
    let mut s = scene(&rule("*", 0.5));
    let id = s.other.0;
    let corner = Anchor::Top | Anchor::Left;
    map_top_layer(&mut s.f, id, "panel", (400, 300), Some(corner));
    s.point_at((200.0, 200.0));
    s.turn(V, 120.0);
    assert_eq!(s.of_other(), [wheel(V, 120)]);
}

#[test]
fn a_scroll_with_a_button_held_has_the_factor_of_the_window_that_holds_it() {
    let mut s = scene(&format!("{}{}", rule("app", 0.5), rule("other", 2.0)));
    let mouse = FakeDevice::mouse();
    press(&mut s.f, &mouse, BTN_LEFT);
    s.point_at(OTHER);
    s.turn(V, 120.0);
    assert_eq!((s.of_app(), s.of_other()), (vec![wheel(V, 60)], vec![]));
    release(&mut s.f, &mouse, BTN_LEFT);
}

#[test]
fn a_pinned_window_a_widget_and_a_fullscreen_one_have_the_factor() {
    for state in ["pinned_to_screen = true", "widget = true", ""] {
        let mut s = scene(&format!("{}{state}\n", rule("app", 0.5)));
        let (id, surface, _) = s.app.clone();
        let app = window_by_app_id(&mut s.f, "app").unwrap();
        if state.is_empty() {
            s.f.state().enter_fullscreen(&app, None);
            s.f.double_roundtrip(id);
            adopt_last_configure(&mut s.f, id, &surface);
        }
        // Not where the widget is.
        if state != "widget = true" {
            let middle = to_canvas(&mut s.f, Point::from((960.0, 540.0)));
            s.point_at((middle.x, middle.y));
        }
        let under = pointer_focus(&mut s.f);
        assert_eq!(under, Some(server_surface(&app)), "precondition: {state}");
        s.turn(V, 120.0);
        assert_eq!(s.of_app(), [wheel(V, 60)], "{state}");
    }
}

/// Over the window, whose factor would show: `Mod` + trackpad moves the view,
/// `Mod` + wheel zooms, and a notch with `Alt` runs its action.
#[test]
fn what_driftwm_does_with_a_scroll_is_as_without_the_rule() {
    let view_after = |rules: &str| {
        let binding = "[mouse.on-window]\n\"alt+wheel-up\" = \"toggle-pin-to-screen\"\n";
        let mut s = scene(&format!("{binding}{rules}"));
        key_press(&mut s.f, KEY_LEFTMETA);
        s.drag_fingers((Some(40.0), Some(20.0)));
        let camera = s.f.state().camera();
        s.turn(V, 120.0);
        let zoom = s.f.state().zoom_target().unwrap_or(s.f.state().zoom());
        key_release(&mut s.f, KEY_LEFTMETA);

        key_press(&mut s.f, KEY_LEFTALT);
        s.turn(V, -120.0);
        let pinned = s.f.state().stage.has_pinned();
        key_release(&mut s.f, KEY_LEFTALT);
        (camera, zoom, pinned)
    };
    let plain = view_after("");
    assert_ne!(plain.0, Point::<f64, Logical>::default(), "precondition");
    assert!(plain.1 != 1.0 && plain.2, "precondition: {plain:?}");
    for factor in [0.5, 3.0] {
        assert_eq!(view_after(&rule("app", factor)), plain, "{factor}");
    }
}
