//! Trackpad and touch gestures over a layer surface (a bar, an on-screen
//! keyboard, a widget). They resolve the bindings a mouse press or scroll
//! there resolves: only `anywhere` ones, and an `anywhere` binding that moves
//! or resizes a window counts as unbound, since no window is there to act on.
//! Whatever is unbound is the layer's own gesture. A canvas-positioned layer
//! and a widget window are not layers in that sense: the canvas counts them
//! as windows, and so do gestures.

use std::time::Duration;

use driftwm::config::BTN_MIDDLE;
use smithay::desktop::Window;
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

use crate::state::StageWindow;

use super::client::{ClientId, GestureEvent, LayerConfigureProps, TouchEvent};
use super::input_backend::{
    FakeDevice, pointer_to_screen, press, release, touch_down_screen_at, touch_motion_screen_at,
    touch_up_at, trackpad_hold, trackpad_pinch_begin, trackpad_pinch_end, trackpad_pinch_update,
    trackpad_swipe,
};
use super::layer_bindings::overlay_over_fullscreen;
use super::{
    Fixture, PositionOfI32, canvas_loc, config, keyboard_focus, map_top_layer, map_window,
    park_view, server_surface, window_by_app_id,
};

/// A 600 x 40 bar on the bottom edge of the 1920 x 1080 output, spanning screen
/// x 660..1260. The window under it spans x 500..900 and y 780..1080, so a
/// point can be on both, on the window alone, or on the bar alone.
const ON_BAR: Point<f64, Logical> = Point::new(800.0, 1060.0);
const BESIDE_BAR: Point<f64, Logical> = Point::new(300.0, 1060.0);
const UNDER_AT: Point<i32, Logical> = Point::new(500, 780);
const TOP_AT: Point<i32, Logical> = Point::new(100, 100);
const ON_WIDGET: Point<f64, Logical> = Point::new(960.0, 540.0);

const SWIPE_5: &[GestureEvent] = &[
    GestureEvent::SwipeBegin { fingers: 5 },
    GestureEvent::SwipeUpdate,
    GestureEvent::SwipeEnd { cancelled: false },
];
const SWIPE_3: &[GestureEvent] = &[
    GestureEvent::SwipeBegin { fingers: 3 },
    GestureEvent::SwipeUpdate,
    GestureEvent::SwipeEnd { cancelled: false },
];
const PINCH_2: &[GestureEvent] = &[
    GestureEvent::PinchBegin { fingers: 2 },
    GestureEvent::PinchUpdate,
    GestureEvent::PinchEnd { cancelled: false },
];
const PINCH_5: &[GestureEvent] = &[
    GestureEvent::PinchBegin { fingers: 5 },
    GestureEvent::PinchUpdate,
    GestureEvent::PinchEnd { cancelled: false },
];
const HOLD_5: &[GestureEvent] = &[
    GestureEvent::HoldBegin { fingers: 5 },
    GestureEvent::HoldEnd { cancelled: false },
];

fn map_layer(
    f: &mut Fixture,
    id: ClientId,
    layer: Layer,
    namespace: &str,
    size: (u32, u32),
) -> WlSurface {
    let created = f.client(id).create_layer(None, layer, namespace);
    let surface = created.surface.clone();
    created.set_configure_props(LayerConfigureProps {
        size: Some(size),
        exclusive_zone: Some(0),
        ..Default::default()
    });
    created.commit();
    f.roundtrip(id);

    let mapped = f.client(id).layer(&surface);
    mapped.set_size(size.0 as u16, size.1 as u16);
    mapped.attach_new_buffer();
    mapped.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}

fn pinch(f: &mut Fixture, fingers: u32, scale: f64) {
    trackpad_pinch_begin(f, fingers);
    trackpad_pinch_update(f, scale);
    trackpad_pinch_end(f);
}

fn swipe(f: &mut Fixture, fingers: u32) {
    trackpad_swipe(f, fingers, Point::from((-200.0, 0.0)), 1);
}

/// A tap on the touchpad before a swipe: libinput reports a three-finger tap as
/// a middle click, which a swipe following soon after turns into a double-tap
/// swipe.
fn tap_then_swipe(f: &mut Fixture) {
    press(f, &FakeDevice::touchpad(), BTN_MIDDLE);
    release(f, &FakeDevice::touchpad(), BTN_MIDDLE);
    swipe(f, 3);
}

/// A window's position and the size it was last configured to.
type WindowState = (Option<Point<i32, Logical>>, Option<(i32, i32)>);

/// A window `under` beneath the bar and a focused window `top` away from it,
/// both owned by `apps`, and a bar owned by `shell` that has bound the pointer
/// gestures. The view sits at the canvas origin, so canvas and screen agree.
struct Scene {
    f: Fixture,
    apps: ClientId,
    shell: ClientId,
    under: Window,
    under_surface: WlSurface,
    top: Window,
}

fn scene_with(toml: &str) -> Scene {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    let apps = f.add_client();
    let shell = f.add_client();
    let under_surface = map_window(&mut f, apps, "under", (400, 300));
    let under = window_by_app_id(&mut f, "under").unwrap();
    map_window(&mut f, apps, "top", (400, 300));
    let top = window_by_app_id(&mut f, "top").unwrap();
    f.state().map_window(
        StageWindow::Client(under.clone()),
        canvas_loc(UNDER_AT),
        false,
    );
    f.state()
        .map_window(StageWindow::Client(top.clone()), canvas_loc(TOP_AT), false);
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    map_top_layer(&mut f, shell, "bar", (600, 40), Some(Anchor::Bottom));
    f.client(shell).get_pointer_gestures();
    f.double_roundtrip(shell);
    Scene {
        f,
        apps,
        shell,
        under,
        under_surface,
        top,
    }
}

fn scene() -> Scene {
    scene_with("")
}

impl Scene {
    fn rest_on_bar(&mut self) {
        pointer_to_screen(&mut self.f, &FakeDevice::mouse(), ON_BAR);
        assert!(
            self.f.state().pointer_over.is_layer(),
            "the pointer must rest on the bar"
        );
    }

    fn rest_at(&mut self, at: Point<f64, Logical>) {
        pointer_to_screen(&mut self.f, &FakeDevice::mouse(), at);
        assert!(
            !self.f.state().pointer_over.is_layer(),
            "the pointer must rest off the bar"
        );
    }

    fn view(&mut self) -> (Point<f64, Logical>, f64, Option<f64>) {
        let state = self.f.state();
        (state.camera(), state.zoom(), state.zoom_target())
    }

    /// Where `under` is and what size it was last configured to.
    fn under_state(&mut self) -> WindowState {
        self.f.double_roundtrip(self.apps);
        let position = self.f.state().stage.position_of_i32(&self.under);
        let size = self
            .f
            .client(self.apps)
            .window(&self.under_surface)
            .configures_received
            .last()
            .map(|(_, configure)| configure.size);
        (position, size)
    }

    fn bar_gestures(&mut self) -> Vec<GestureEvent> {
        self.f.double_roundtrip(self.shell);
        self.f.client(self.shell).state.gesture_events.clone()
    }

    fn bar_buttons(&mut self) -> Vec<(u32, u32)> {
        self.f.double_roundtrip(self.shell);
        self.f.client(self.shell).state.pointer_buttons.clone()
    }
}

#[test]
fn a_two_finger_pinch_over_a_bar_with_only_canvas_beneath_goes_to_the_bar() {
    let mut s = bar_only();
    s.rest_on_bar();
    let view = s.view();

    pinch(&mut s.f, 2, 0.7);

    assert_eq!(s.view(), view, "the pinch is the bar's, not the canvas's");
    assert_eq!(s.bar_gestures(), PINCH_2);
}

/// The scene with both windows moved away from the bar, so only canvas lies
/// beneath it.
fn bar_only() -> Scene {
    let mut s = scene();
    for (window, at) in [(s.under.clone(), (1400, 100)), (s.top.clone(), (1400, 500))] {
        s.f.state()
            .map_window(StageWindow::Client(window), at, false);
    }
    park_view(&mut s.f, Point::from((0.0, 0.0)), 1.0);
    s
}

/// Whether a Bottom or a Background surface takes a trackpad gesture from the
/// canvas is its own choice: such a surface is a layer for the wheel, and the
/// gestures follow the wheel.
#[test]
fn a_two_finger_pinch_over_a_bottom_or_background_surface_that_takes_input_goes_to_it() {
    for layer in [Layer::Bottom, Layer::Background] {
        let (mut f, shell) = widget_layer(layer);
        pointer_to_screen(&mut f, &FakeDevice::mouse(), ON_WIDGET);
        assert!(
            f.state().pointer_over.is_layer(),
            "{layer:?}: the pointer must rest on the surface"
        );
        let zoom = f.state().zoom();

        pinch(&mut f, 2, 0.7);

        assert_eq!(
            f.state().zoom(),
            zoom,
            "{layer:?}: the pinch is the surface's"
        );
        f.double_roundtrip(shell);
        assert_eq!(f.client(shell).state.gesture_events, PINCH_2, "{layer:?}");
    }
}

#[test]
fn a_three_finger_pinch_over_a_bottom_or_background_surface_still_zooms() {
    for layer in [Layer::Bottom, Layer::Background] {
        let (mut f, _) = widget_layer(layer);
        pointer_to_screen(&mut f, &FakeDevice::mouse(), ON_WIDGET);
        let zoom = f.state().zoom();

        pinch(&mut f, 3, 0.7);

        assert_ne!(
            f.state().zoom(),
            zoom,
            "{layer:?}: 3-finger-pinch is anywhere"
        );
    }
}

#[test]
fn a_two_finger_pinch_over_a_bottom_or_background_surface_with_an_empty_input_region_zooms() {
    for layer in [Layer::Bottom, Layer::Background] {
        let (mut f, shell) = widget_layer(layer);
        let surface = f.client(shell).state.layers[0].surface.clone();
        f.client(shell).set_input_region(&surface, &[]);
        f.client(shell).layer(&surface).commit();
        f.double_roundtrip(shell);
        pointer_to_screen(&mut f, &FakeDevice::mouse(), ON_WIDGET);
        let zoom = f.state().zoom();

        pinch(&mut f, 2, 0.7);

        assert_ne!(f.state().zoom(), zoom, "{layer:?}: nothing there takes it");
    }
}

/// A 400 x 300 surface on `layer` at the middle of the output, its client bound
/// to the pointer gestures, and nothing on the canvas.
fn widget_layer(layer: Layer) -> (Fixture, ClientId) {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let shell = f.add_client();
    map_layer(&mut f, shell, layer, "shell", (400, 300));
    f.client(shell).get_pointer_gestures();
    f.double_roundtrip(shell);
    (f, shell)
}

struct Case {
    name: &'static str,
    bindings: &'static str,
    perform: fn(&mut Fixture),
    forwarded: &'static [GestureEvent],
}

const ON_WINDOW_CASES: [Case; 4] = [
    Case {
        name: "swipe",
        bindings: "[gestures.on-window]\n\"5-finger-swipe\" = \"pan-viewport\"\n",
        perform: |f| swipe(f, 5),
        forwarded: SWIPE_5,
    },
    Case {
        name: "pinch",
        bindings: "[gestures.on-window]\n\"5-finger-pinch\" = \"zoom\"\n",
        perform: |f| pinch(f, 5, 0.7),
        forwarded: PINCH_5,
    },
    Case {
        name: "hold",
        bindings: "[gestures.on-window]\n\"5-finger-hold\" = \"zoom-in\"\n",
        perform: |f| trackpad_hold(f, 5),
        forwarded: HOLD_5,
    },
    Case {
        // The default `3-finger-doubletap-swipe` is on-window; the plain
        // 3-finger swipe is unbound here so the swipe itself is the bar's.
        name: "doubletap swipe",
        bindings: "[gestures.anywhere]\n\"3-finger-swipe\" = \"none\"\n",
        perform: tap_then_swipe,
        forwarded: SWIPE_3,
    },
];

#[test]
fn an_on_window_gesture_over_a_bar_covering_a_window_goes_to_the_bar() {
    for case in ON_WINDOW_CASES {
        let mut s = scene_with(case.bindings);
        s.rest_on_bar();
        let (view, window) = (s.view(), s.under_state());

        (case.perform)(&mut s.f);

        assert_eq!(s.view(), view, "{}: the canvas must not move", case.name);
        assert_eq!(
            s.under_state(),
            window,
            "{}: the window under the bar must stay as it was",
            case.name
        );
        assert_eq!(
            s.bar_gestures(),
            case.forwarded,
            "{}: the bar must get the gesture",
            case.name
        );
    }
}

#[test]
fn the_tap_before_a_swipe_over_a_bar_reaches_the_bar_as_a_middle_click() {
    let mut s = scene();
    s.rest_on_bar();
    let window = s.under_state();
    let camera = s.view().0;

    tap_then_swipe(&mut s.f);

    assert_eq!(
        s.bar_buttons(),
        vec![(BTN_MIDDLE, 1), (BTN_MIDDLE, 0)],
        "the tap is the bar's click"
    );
    assert_eq!(
        s.under_state(),
        window,
        "the window under the bar stays put"
    );
    assert_ne!(s.view().0, camera, "the swipe is the default pan");
}

#[test]
fn an_anywhere_window_gesture_over_a_bar_covering_a_window_goes_to_the_bar() {
    for action in [
        "move-window",
        "move-snapped-windows",
        "resize-window",
        "resize-window-snapped",
    ] {
        let mut s = scene_with(&format!(
            "[gestures.anywhere]\n\"5-finger-swipe\" = \"{action}\"\n"
        ));
        s.rest_on_bar();
        let (view, window) = (s.view(), s.under_state());

        trackpad_swipe(&mut s.f, 5, Point::from((150.0, -100.0)), 1);

        assert_eq!(
            s.under_state(),
            window,
            "{action}: the window stays as it was"
        );
        assert_eq!(s.view(), view, "{action}: the canvas must not move");
        assert_eq!(
            s.bar_gestures(),
            SWIPE_5,
            "{action}: the bar must get the swipe"
        );
    }
}

#[test]
fn a_three_finger_swipe_over_a_bar_pans_the_canvas() {
    let mut s = scene();
    s.rest_on_bar();
    let camera = s.view().0;

    swipe(&mut s.f, 3);

    assert_ne!(s.view().0, camera, "3-finger-swipe is anywhere");
    assert_eq!(s.bar_gestures(), Vec::new(), "the pan is not the bar's");
}

#[test]
fn a_two_finger_pinch_beside_a_bar_zooms_the_canvas() {
    let mut s = bar_only();
    s.rest_at(BESIDE_BAR);
    let zoom = s.view().1;

    pinch(&mut s.f, 2, 0.7);

    assert_ne!(s.view().1, zoom, "bare canvas takes the pinch");
    assert_eq!(s.bar_gestures(), Vec::new());
}

#[test]
fn an_on_window_gesture_over_an_overlay_above_a_fullscreen_window_goes_to_the_overlay() {
    let mut f = Fixture::with_config(config(
        "[gestures.on-window]\n\"5-finger-swipe\" = \"pan-viewport\"\n",
    ));
    let overlay = overlay_over_fullscreen(&mut f);
    f.client(overlay).get_pointer_gestures();
    f.double_roundtrip(overlay);

    swipe(&mut f, 5);

    assert!(f.state().is_fullscreen(), "the swipe is not the window's");
    f.double_roundtrip(overlay);
    assert_eq!(f.client(overlay).state.gesture_events, SWIPE_5);
}

/// The canvas counts a widget layer placed by a window rule, and a widget
/// window, as windows: an on-window gesture fires over them, as a mouse binding
/// does.
const CANVAS_WIDGETS: &str = r#"
[gestures.on-window]
"5-finger-swipe" = "pan-viewport"

[[window_rules]]
app_id = "layer-widget"
position = [0, 0]

[[window_rules]]
app_id = "window-widget"
widget = true
position = [0, 0]
"#;

#[test]
fn an_on_window_gesture_fires_over_a_canvas_layer() {
    let mut f = Fixture::with_config(config(CANVAS_WIDGETS));
    f.add_output(1, (1920, 1080));
    let shell = f.add_client();
    map_layer(&mut f, shell, Layer::Overlay, "layer-widget", (400, 300));
    park_view(&mut f, Point::from((-960.0, -540.0)), 1.0);
    pointer_to_screen(&mut f, &FakeDevice::mouse(), ON_WIDGET);
    let camera = f.state().camera();

    swipe(&mut f, 5);

    assert_ne!(
        f.state().camera(),
        camera,
        "the layer is a window to the canvas"
    );
}

#[test]
fn an_on_window_gesture_fires_over_a_widget_window() {
    let mut f = Fixture::with_config(config(CANVAS_WIDGETS));
    f.add_output(1, (1920, 1080));
    let apps = f.add_client();
    map_window(&mut f, apps, "window-widget", (400, 300));
    park_view(&mut f, Point::from((-960.0, -540.0)), 1.0);
    pointer_to_screen(&mut f, &FakeDevice::mouse(), ON_WIDGET);
    let camera = f.state().camera();

    swipe(&mut f, 5);

    assert_ne!(
        f.state().camera(),
        camera,
        "the widget is a window to the canvas"
    );
}

/// A touch on the bar leaves the pointer's own hit test stale for the rest of
/// the dispatch. A pinch with the cursor over bare canvas must read where the
/// cursor is, not where the finger was.
#[test]
fn a_pinch_over_bare_canvas_zooms_right_after_a_touch_on_a_bar() {
    let mut s = bar_only();
    s.rest_at(BESIDE_BAR);
    let zoom = s.view().1;

    touch_down_screen_at(&mut s.f, ON_BAR, 0, 1000);
    pinch(&mut s.f, 2, 0.7);

    assert_ne!(s.view().1, zoom, "the cursor is over bare canvas");
}

/// Three fingers at `points`, down together at `at` and lifted 50 ms later.
fn tap(f: &mut Fixture, points: [Point<f64, Logical>; 3], at: u32) {
    for (slot, point) in points.into_iter().enumerate() {
        touch_down_screen_at(f, point, slot as u32, at);
    }
    for slot in 0..3 {
        touch_up_at(f, slot, at + 50);
    }
}

/// Three fingers down at `points` at `at`, then moving by `by` at `at + after`
/// and lifting a little later.
fn drag(f: &mut Fixture, points: [Point<f64, Logical>; 3], at: u32, after: u32, by: f64) {
    for (slot, point) in points.into_iter().enumerate() {
        touch_down_screen_at(f, point, slot as u32, at);
    }
    for step in 1..=2 {
        for (slot, point) in points.into_iter().enumerate() {
            let to = point + Point::from((by * f64::from(step), 0.0));
            touch_motion_screen_at(f, to, slot as u32, at + after + 20 * step as u32);
        }
    }
    for slot in 0..3 {
        touch_up_at(f, slot, at + after + 100);
    }
}

const ALL_ON_BAR: [Point<f64, Logical>; 3] = [
    Point::new(760.0, 1060.0),
    Point::new(800.0, 1060.0),
    Point::new(840.0, 1060.0),
];

#[test]
fn a_three_finger_double_tap_on_a_bar_leaves_the_window_under_it_alone() {
    let mut s = scene();
    let window = s.under_state();

    tap(&mut s.f, ALL_ON_BAR, 1000);
    tap(&mut s.f, ALL_ON_BAR, 1150);

    assert_eq!(s.under_state(), window, "fit-window-snapped is on-window");
    assert!(!s.f.state().stage.is_fit(&s.under));
}

#[test]
fn a_three_finger_double_tap_swipe_from_a_bar_leaves_the_window_under_it_alone() {
    let mut s = scene();
    let window = s.under_state();

    tap(&mut s.f, ALL_ON_BAR, 1000);
    drag(&mut s.f, ALL_ON_BAR, 1150, 50, 40.0);

    assert_eq!(s.under_state(), window, "move-window is on-window");
}

#[test]
fn a_three_finger_hold_swipe_from_a_bar_leaves_the_window_under_it_alone() {
    let mut s = scene();
    let window = s.under_state();

    drag(&mut s.f, ALL_ON_BAR, 3000, 400, 40.0);

    assert_eq!(
        s.under_state(),
        window,
        "resize-window-snapped is on-window"
    );
}

/// The same fingers at the same times on the window itself.
#[test]
fn those_three_finger_gestures_act_on_a_window_they_land_on() {
    let on_window = ALL_ON_BAR.map(|p| Point::new(p.x - 200.0, 900.0));
    for (name, after_a_tap, dwell) in [("double tap swipe", true, 50), ("hold swipe", false, 400)] {
        let mut s = scene();
        let window = s.under_state();
        if after_a_tap {
            tap(&mut s.f, on_window, 1000);
        }
        drag(&mut s.f, on_window, 1150, dwell, 40.0);
        assert_ne!(s.under_state(), window, "{name}");
    }

    let mut s = scene();
    tap(&mut s.f, on_window, 1000);
    tap(&mut s.f, on_window, 1150);
    assert!(s.f.state().stage.is_fit(&s.under), "double tap");
}

/// The camera flight a tap's deferred centre ends in, with the touch's own
/// zero wait so one dispatch fires it.
const CENTER_AT_ONCE: &str = "[touch]\ndouble_tap_time = 0\n";

/// Where the camera is sent after a three-finger tap at `points`, and whether
/// the window `under` took the focus from `top`.
fn tap_outcome(points: [Point<f64, Logical>; 3]) -> (Option<Point<f64, Logical>>, bool) {
    let mut s = scene_with(CENTER_AT_ONCE);
    tap(&mut s.f, points, 1000);
    std::thread::sleep(Duration::from_millis(20));
    s.f.pump(5);
    let under_focused = keyboard_focus(&mut s.f) == Some(server_surface(&s.under));
    (s.f.state().camera_target(), under_focused)
}

const A_TAP_ON_EMPTY_CANVAS: [Point<f64, Logical>; 3] = [
    Point::new(1500.0, 300.0),
    Point::new(1540.0, 300.0),
    Point::new(1580.0, 300.0),
];

/// The tap acts at the fingers' centre, where a layer takes it: nothing under
/// it is raised or focused, and the centre-window action finds the window that
/// already had the focus, as it does after a tap on empty canvas.
fn assert_tap_acts_as_on_empty_canvas(points: [Point<f64, Logical>; 3]) {
    let on_empty_canvas = tap_outcome(A_TAP_ON_EMPTY_CANVAS);
    assert!(
        on_empty_canvas.0.is_some() && !on_empty_canvas.1,
        "precondition: a tap on empty canvas centres the focused window: {on_empty_canvas:?}"
    );

    assert_eq!(tap_outcome(points), on_empty_canvas);
}

#[test]
fn a_three_finger_tap_on_a_bar_raises_nothing_and_centres_the_focused_window() {
    assert_tap_acts_as_on_empty_canvas(ALL_ON_BAR);
}

#[test]
fn a_three_finger_tap_centred_on_a_bar_with_the_first_finger_beside_it_does_the_same() {
    // On bare canvas: a first finger on a window raises it as it lands.
    assert_tap_acts_as_on_empty_canvas([
        Point::new(450.0, 1060.0),
        Point::new(800.0, 1060.0),
        Point::new(840.0, 1060.0),
    ]);
}

#[test]
fn a_three_finger_tap_centred_on_a_window_beside_a_bar_raises_that_window() {
    let first_finger_on_the_bar = [
        Point::new(700.0, 1060.0),
        Point::new(540.0, 1060.0),
        Point::new(560.0, 1060.0),
    ];

    let (_, under_focused) = tap_outcome(first_finger_on_the_bar);

    assert!(under_focused, "the tap's centre is on the window");
}

#[test]
fn a_one_finger_tap_on_a_bar_reaches_the_bar() {
    let mut s = scene();

    touch_down_screen_at(&mut s.f, ON_BAR, 0, 1000);
    touch_up_at(&mut s.f, 0, 1050);

    s.f.double_roundtrip(s.shell);
    let touches = s.f.client(s.shell).state.touch_events.clone();
    assert!(
        touches.contains(&TouchEvent::Down) && touches.contains(&TouchEvent::Up),
        "the bar must receive the tap: {touches:?}"
    );
}

#[test]
fn a_three_finger_swipe_from_a_bar_pans_the_canvas() {
    let mut s = scene();
    let camera = s.view().0;

    drag(&mut s.f, ALL_ON_BAR, 1000, 50, 40.0);

    assert_ne!(s.view().0, camera, "3-finger-swipe is anywhere");
}
