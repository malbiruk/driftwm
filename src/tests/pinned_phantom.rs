//! A screen-pinned window renders at a fixed screen position, always at scale
//! 1, but its stage entry is a canvas rect sized from the window's own
//! geometry and re-anchored only when the camera moves. At zoom != 1 that rect
//! is a phantom on two counts: it spans `zoom` times the linear screen extent
//! the window really occupies, and a zoom change with a stationary camera
//! leaves its origin behind as well. Canvas-space hit-tests must skip it; the
//! paths that genuinely need pinned coverage ask `pinned_window_under` /
//! `pinned_element_under` in screen space instead.
//!
//! The hover and gesture halves of this live with their own subsystems
//! (`hover_focus.rs`, `gesture_resize.rs`). Four consumers here read the
//! phantom through `element_under` / `element_under_raw`: binding context, a
//! bound `MouseAction::Action`'s raise, click-to-focus, and the touch tap. The
//! two raises carry no pinned arm of their own — `try_pinned_button` consumes a
//! press over a real pin before either can run — so the click scenario pins them
//! by pinning it.
//!
//! That screen-space arm also answers for a pinned window's chrome, so the
//! `resize_on_border` margin scenarios live here as well.
//!
//! A related but separate defect also lives here: `pinned_decoration_under`'s
//! `Covered` answer (a pin's content or popup owns a point, but not its
//! chrome) must stop the caller rather than fall through to
//! `decoration_under`, which skips pins and would answer for a canvas window
//! drawn behind the one actually there.

use driftwm::canvas::{CanvasPos, canvas_to_screen};
use driftwm::config::{BTN_LEFT, BTN_RIGHT, BindingContext};
use driftwm::stage::PinnedSite;
use smithay::desktop::Window;
use smithay::input::keyboard::ModifiersState;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::compositor::get_parent;
use wayland_client::protocol::wl_surface::WlSurface;

use crate::decorations::DecorationHit;
use crate::input::PinnedChrome;
use crate::state::StageWindow;

use super::client::ClientId;
use super::input_backend::{
    FakeDevice, click, key_press, key_release, pointer_to, press, release, touch_down,
    touch_motion, touch_up,
};
use super::popups::grow_popup;
use super::{
    Fixture, PositionOfI32, adopt_last_configure, canvas_loc, config, end_grab, give_ssd,
    is_activated, map_popup, map_window, motion, server_surface, to_canvas, window_by_app_id,
};

/// Every window here is 400x300 so a rect test needs only its origin.
const W: f64 = 400.0;
const H: f64 = 300.0;

const PIN_RULE: &str = r#"
[[window_rules]]
app_id = "pin"
pinned_to_screen = true
size = [400, 300]
"#;

/// The pin rule plus a single-finger tap, so one finger drives the tap path a
/// 3-finger tap drives on real hardware.
const PIN_RULE_WITH_TAP: &str = r#"
[[window_rules]]
app_id = "pin"
pinned_to_screen = true
size = [400, 300]

[touch.anywhere]
"1-finger-tap" = "center-window"
"#;

/// The pin rule plus a one-finger drag bound to window move. On-canvas, because
/// a finger landing on chrome holds no surface and so starts in that context.
const PIN_RULE_WITH_TOUCH_MOVE: &str = r#"
[[window_rules]]
app_id = "pin"
pinned_to_screen = true
size = [400, 300]

[touch.on-canvas]
"1-finger-swipe" = "move-window"
"#;

/// evdev code, the space `key_press` reports in.
const KEY_LEFTALT: u32 = 56;

/// The pin rule with the invisible resize border switched off. No border is
/// drawn, so nothing is left of the margin round any window.
const PIN_RULE_NO_BORDER_RESIZE: &str = r#"
[mouse]
resize_on_border = false

[[window_rules]]
app_id = "pin"
pinned_to_screen = true
size = [400, 300]
"#;

/// [`PIN_RULE_NO_BORDER_RESIZE`] with an 8 px border drawn round the pin and
/// round the "canvas" window: what the option leaves of their margins, which
/// holds the probes 4 px outside them. The pin's frame grows by the border on
/// every side, so its content stays 400x300.
const PIN_RULE_NO_BORDER_RESIZE_BORDERED: &str = r#"
[mouse]
resize_on_border = false

[[window_rules]]
app_id = "pin"
pinned_to_screen = true
size = [416, 316]
border_width = 8

[[window_rules]]
app_id = "canvas"
border_width = 8
"#;

/// A smaller pin (200x150) for the chrome fall-through scenarios below, whose
/// geometry is worked out against that exact size.
const PIN_RULE_SMALL: &str = r#"
[[window_rules]]
app_id = "pin"
pinned_to_screen = true
size = [200, 150]
"#;

fn pt(x: f64, y: f64) -> Point<f64, Logical> {
    Point::from((x, y))
}

fn in_rect(origin: Point<i32, Logical>, p: Point<f64, Logical>) -> bool {
    p.x >= origin.x as f64
        && p.x < origin.x as f64 + W
        && p.y >= origin.y as f64
        && p.y < origin.y as f64 + H
}

fn to_screen(f: &mut Fixture, canvas: Point<f64, Logical>) -> Point<f64, Logical> {
    let (camera, zoom) = (f.state().camera(), f.state().zoom());
    canvas_to_screen(CanvasPos(canvas), camera, zoom).0
}

/// A pinned window on a 1920x1080 output, then zoom 2 without a pan. Returns
/// the pin, the screen site it keeps rendering at, and the canvas origin its
/// stage entry still claims.
fn pin_then_zoom(
    f: &mut Fixture,
    id: ClientId,
) -> (Window, Point<i32, Logical>, Point<i32, Logical>) {
    map_window(f, id, "pin", (400, 300));
    let pin = window_by_app_id(f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;
    let phantom = f.state().stage.position_of_i32(&pin).unwrap();
    // Pins re-anchor on camera moves only, so zooming alone strands the entry.
    f.state().with_output_state(|os| os.zoom = 2.0);
    (pin, site, phantom)
}

/// Re-anchor every pin to the live view the way a camera move does, so the
/// phantom rect's *origin* is right and only its extent is still wrong.
/// `update_output_from_camera` re-anchors only when the camera differs from the
/// output's cached position, so nudge it away and back.
fn resync_pins(f: &mut Fixture) {
    let camera = f.state().camera();
    f.state()
        .with_output_state(|os| os.camera = camera + pt(1000.0, 1000.0));
    f.state().update_output_from_camera();
    f.state().with_output_state(|os| os.camera = camera);
    f.state().update_output_from_camera();
}

/// Assert `canvas` sits in the band the phantom rect claims but the pinned
/// window does not actually cover — without this the scenarios below could pass
/// by aiming somewhere the bug never reached.
fn assert_phantom_band(
    f: &mut Fixture,
    site: Point<i32, Logical>,
    phantom: Point<i32, Logical>,
    canvas: Point<f64, Logical>,
) {
    assert!(
        in_rect(phantom, canvas),
        "precondition: {canvas:?} must fall inside the phantom rect at {phantom:?}"
    );
    let screen = to_screen(f, canvas);
    assert!(
        !in_rect(site, screen),
        "precondition: {screen:?} must fall outside the pin as drawn, at {site:?}"
    );
}

/// Binding context of the resize margin just outside a pinned window and just
/// outside a canvas one, under `rules`. Zoom stays 1 so the margin is the only
/// thing in play — the phantom rect coincides with the pin there and reaches no
/// further than it does.
fn margin_contexts(rules: &str) -> (BindingContext, BindingContext) {
    let mut f = Fixture::with_config(config(rules));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;

    map_window(&mut f, id, "canvas", (400, 300));
    let canvas = window_by_app_id(&mut f, "canvas").unwrap();
    let origin = Point::from((5000, 5000));
    f.state().map_window(
        StageWindow::Client(canvas.clone()),
        canvas_loc(origin),
        false,
    );

    // 4 px outside the left edge, halfway down: inside the 8 px margin, outside
    // every window's own rect.
    let pinned = to_canvas(&mut f, pt(site.x as f64 - 4.0, site.y as f64 + 150.0));
    let unpinned = pt(origin.x as f64 - 4.0, origin.y as f64 + 150.0);
    (
        f.state().pointer_context(pinned),
        f.state().pointer_context(unpinned),
    )
}

/// Whether the resize margin just outside a pinned window, and just outside a
/// canvas one, hands the window pointer focus — the same two points
/// `margin_contexts` asks the binding question about, put to the focus cascade.
fn margin_takes_pointer_focus(rules: &str) -> (bool, bool) {
    let mut f = Fixture::with_config(config(rules));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;

    map_window(&mut f, id, "canvas", (400, 300));
    let canvas = window_by_app_id(&mut f, "canvas").unwrap();
    let origin = Point::from((5000, 5000));
    f.state().map_window(
        StageWindow::Client(canvas.clone()),
        canvas_loc(origin),
        false,
    );

    let pinned_screen = pt(site.x as f64 - 4.0, site.y as f64 + 150.0);
    let pinned_canvas = to_canvas(&mut f, pinned_screen);
    let unpinned_canvas = pt(origin.x as f64 - 4.0, origin.y as f64 + 150.0);
    let unpinned_screen = to_screen(&mut f, unpinned_canvas);
    let pinned = f
        .state()
        .pointer_focus_under(pinned_screen, pinned_canvas)
        .is_some();
    let unpinned = f
        .state()
        .pointer_focus_under(unpinned_screen, unpinned_canvas)
        .is_some();
    (pinned, unpinned)
}

/// Binding context 4 px above a *server-decorated* canvas window's title bar —
/// inside the margin the frame adds above the bar, outside the bar and the
/// content. A server frame reads its margin through its own arm, so the CSD
/// pair above can't answer for it.
fn ssd_margin_context(rules: &str) -> BindingContext {
    let mut f = Fixture::with_config(config(rules));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "canvas", (400, 300));
    let window = window_by_app_id(&mut f, "canvas").unwrap();
    give_ssd(&mut f, &window);
    let origin = Point::from((5000, 5000));
    f.state()
        .map_window(StageWindow::Client(window), canvas_loc(origin), false);

    let bar = f.state().config.decorations.title_bar_height as f64;
    f.state()
        .pointer_context(pt(origin.x as f64 + 200.0, origin.y as f64 - bar - 4.0))
}

/// Whether a left press in a canvas window's left-edge resize margin starts a
/// compositor resize, driven through the real button dispatch. `Resizing` is
/// seeded by `begin_client_resize` and nothing else, so this reports the resize
/// half of the band rather than merely that some grab took the pointer.
fn margin_press_starts_resize(rules: &str) -> bool {
    use crate::grabs::ResizeState;
    use smithay::wayland::compositor::with_states;
    use std::cell::RefCell;

    let mut f = Fixture::with_config(config(rules));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "canvas", (400, 300));
    let window = window_by_app_id(&mut f, "canvas").unwrap();
    // Canvas == screen, so the margin point below is on the viewport for the
    // pointer to reach.
    f.state().with_output_state(|os| {
        os.zoom = 1.0;
        os.camera = pt(0.0, 0.0);
    });
    let origin = Point::from((500, 400));
    f.state().map_window(
        StageWindow::Client(window.clone()),
        canvas_loc(origin),
        false,
    );

    let mouse = FakeDevice::mouse();
    pointer_to(
        &mut f,
        &mouse,
        pt(origin.x as f64 - 4.0, origin.y as f64 + 150.0),
    );
    press(&mut f, &mouse, BTN_LEFT);
    let resizing = with_states(&server_surface(&window), |states| {
        states
            .data_map
            .get::<RefCell<ResizeState>>()
            .is_some_and(|s| matches!(*s.borrow(), ResizeState::Resizing { .. }))
    });
    release(&mut f, &mouse, BTN_LEFT);
    resizing
}

/// The resize margin is compositor chrome: it yields no client pointer focus
/// (`surface_under` and `pinned_window_under` return None so out-of-bounds pointer
/// events are not sent to the client), but it occludes anything rendered beneath.
/// With the option off what is left of it is the drawn border, so the second
/// half draws one round both windows.
#[test]
fn the_resize_margin_takes_no_pointer_focus_whether_or_not_it_resizes() {
    assert_eq!(
        margin_takes_pointer_focus(PIN_RULE),
        (false, false),
        "a grabbable border is compositor chrome, so no client surface takes pointer focus"
    );
    assert_eq!(
        margin_takes_pointer_focus(PIN_RULE_NO_BORDER_RESIZE_BORDERED),
        (false, false),
        "an inert border is compositor chrome, so no client surface takes pointer focus"
    );
}

/// The option off with no border drawn: nothing is left of the margin, so it
/// occludes nothing. The probes of `margin_takes_pointer_focus`, each over a
/// canvas window drawn behind: under the pin, and under the upper window,
/// stacked below it.
#[test]
fn without_resize_on_border_the_window_behind_a_borderless_margin_takes_pointer_focus() {
    let mut f = Fixture::with_config(config(PIN_RULE_NO_BORDER_RESIZE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;
    map_window(&mut f, id, "behind-pin", (400, 300));
    let behind_pin = window_by_app_id(&mut f, "behind-pin").unwrap();
    map_window(&mut f, id, "behind-canvas", (400, 300));
    let behind_canvas = window_by_app_id(&mut f, "behind-canvas").unwrap();
    map_window(&mut f, id, "canvas", (400, 300));
    let canvas = window_by_app_id(&mut f, "canvas").unwrap();

    let origin = Point::from((5000, 5000));
    let pinned_screen = pt(site.x as f64 - 4.0, site.y as f64 + 150.0);
    let pinned_canvas = to_canvas(&mut f, pinned_screen);
    let unpinned_canvas = pt(origin.x as f64 - 4.0, origin.y as f64 + 150.0);
    let unpinned_screen = to_screen(&mut f, unpinned_canvas);
    for (window, probe) in [
        (&behind_pin, pinned_canvas),
        (&behind_canvas, unpinned_canvas),
    ] {
        let at = Point::from((probe.x as i32 - 80, probe.y as i32 - 70));
        f.state()
            .map_window(StageWindow::Client(window.clone()), canvas_loc(at), false);
        assert!(
            in_rect(at, probe),
            "precondition: the window behind covers its probe"
        );
    }
    // Mapped last, so it is the upper of the two canvas windows.
    f.state().map_window(
        StageWindow::Client(canvas.clone()),
        canvas_loc(origin),
        false,
    );

    assert_eq!(
        f.state()
            .pointer_focus_under(pinned_screen, pinned_canvas)
            .map(|(t, _)| t.0),
        Some(server_surface(&behind_pin)),
        "beside a borderless pin the canvas window drawn behind takes pointer focus"
    );
    assert_eq!(
        f.state()
            .pointer_focus_under(unpinned_screen, unpinned_canvas)
            .map(|(t, _)| t.0),
        Some(server_surface(&behind_canvas)),
        "beside a borderless window the lower window drawn there takes pointer focus"
    );
}

/// The option at its default: with the border live the margin is chrome, so
/// both answers are on-window and the point really is in the band. Paired with
/// the scenario below, which changes only what the option is set to.
#[test]
fn the_live_resize_margin_binds_as_window_pinned_or_not() {
    assert_eq!(
        margin_contexts(PIN_RULE),
        (BindingContext::OnWindow, BindingContext::OnWindow),
        "the invisible resize border is chrome, and chrome binds on-window"
    );
}

/// With the option off and no border drawn nothing is left of the margin, so
/// both points are the bare canvas they lie on.
#[test]
fn without_resize_on_border_a_borderless_margin_binds_as_canvas_pinned_or_not() {
    assert_eq!(
        margin_contexts(PIN_RULE_NO_BORDER_RESIZE),
        (BindingContext::OnCanvas, BindingContext::OnCanvas),
        "nothing of either window is drawn at its probe, so both bind on-canvas"
    );
}

/// With `resize_on_border = false` what is left of the margin is the drawn
/// border, and it is the window's on both paths, it just can't be dragged.
/// The option gates the decoration channel (`decoration_hit_for`), which is the
/// only arm that reads a *canvas* window's margin for binding context, so that
/// path carries a membership arm to match the pinned one.
#[test]
fn an_inert_border_binds_as_window_pinned_or_not() {
    assert_eq!(
        margin_contexts(PIN_RULE_NO_BORDER_RESIZE_BORDERED),
        (BindingContext::OnWindow, BindingContext::OnWindow),
        "an inert border is still the window's, so the same ring binds on-window either side"
    );
}

/// The same for a server-decorated window, whose margin wraps the title bar as
/// well and comes from the other arm of the geometry. With the option off the
/// strip is the window's under its drawn border.
#[test]
fn a_resize_margin_above_a_server_frame_binds_as_window_either_way() {
    assert_eq!(
        (
            ssd_margin_context(PIN_RULE),
            ssd_margin_context(PIN_RULE_NO_BORDER_RESIZE_BORDERED)
        ),
        (BindingContext::OnWindow, BindingContext::OnWindow),
        "the strip above an SSD title bar is the window's whether it resizes or not"
    );
}

/// The other half of that separation: what the option *does* gate still works.
/// The same inert border starts no resize, so membership moved to on-window
/// without the drag following it.
#[test]
fn an_inert_border_starts_no_resize() {
    assert!(
        margin_press_starts_resize(PIN_RULE),
        "control: with the option on, a press in the margin drags the edge"
    );
    assert!(
        !margin_press_starts_resize(PIN_RULE_NO_BORDER_RESIZE_BORDERED),
        "with the option off the border is inert, whatever it binds as"
    );
}

/// With the option off and no border drawn, the strip above a server frame's
/// title bar is the bare canvas it lies on.
#[test]
fn without_resize_on_border_the_strip_above_a_borderless_server_frame_binds_as_canvas() {
    assert_eq!(
        ssd_margin_context(PIN_RULE_NO_BORDER_RESIZE),
        BindingContext::OnCanvas,
        "nothing of the window is drawn above its bar, so the strip binds on-canvas"
    );
}

/// Nothing is drawn in the phantom band, so a binding there is an on-canvas
/// binding — the stale rect must not make it read as on-window.
#[test]
fn binding_context_in_the_phantom_band_is_on_canvas() {
    let mut f = Fixture::with_config(config(PIN_RULE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (_pin, site, phantom) = pin_then_zoom(&mut f, id);

    let band = pt(phantom.x as f64 + 100.0, phantom.y as f64 + 60.0);
    assert_phantom_band(&mut f, site, phantom, band);

    assert_eq!(
        f.state().pointer_context(band),
        BindingContext::OnCanvas,
        "empty canvas inside the pin's phantom rect must bind as canvas"
    );
}

/// The extent half of the phantom on its own: after a camera move the entry's
/// origin is correct again, yet a 400x300 window still claims 400x300 *canvas*
/// units — 800x600 screen pixels at zoom 2. No amount of re-anchoring fixes
/// the outer band; only skipping the entry does.
#[test]
fn binding_context_in_the_phantom_band_is_on_canvas_after_a_resync() {
    let mut f = Fixture::with_config(config(PIN_RULE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (pin, site, _) = pin_then_zoom(&mut f, id);
    resync_pins(&mut f);
    let phantom = f.state().stage.position_of_i32(&pin).unwrap();

    // Three-quarters across the phantom rect: still inside it, but well past
    // the half that the window's real screen extent accounts for.
    let band = pt(phantom.x as f64 + 300.0, phantom.y as f64 + 225.0);
    assert_phantom_band(&mut f, site, phantom, band);

    assert_eq!(
        f.state().pointer_context(band),
        BindingContext::OnCanvas,
        "the phantom rect's outer band is empty canvas, not the pinned window"
    );
}

/// The regression the screen-space arm exists to prevent: with the canvas walk
/// skipping pinned windows, a point on the pinned window as drawn would read as
/// bare canvas and every on-window binding over it would stop applying.
#[test]
fn binding_context_on_a_pinned_window_as_drawn_is_on_window() {
    let mut f = Fixture::with_config(config(PIN_RULE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (_pin, site, phantom) = pin_then_zoom(&mut f, id);

    let on_pin = to_canvas(&mut f, pt(site.x as f64 + 200.0, site.y as f64 + 150.0));
    assert!(
        !in_rect(phantom, on_pin),
        "precondition: the phantom rect must not cover the pin as drawn, or the \
         canvas walk would answer this by accident"
    );

    assert_eq!(
        f.state().pointer_context(on_pin),
        BindingContext::OnWindow,
        "the pinned window is really drawn here, so bindings apply on-window"
    );
}

/// Click-to-focus through the real dispatch entry point: the window rendered in
/// the phantom band takes the click, not the pin whose stale rect covers it.
#[test]
fn a_click_in_the_phantom_band_focuses_the_window_really_there() {
    let mut f = Fixture::with_config(config(PIN_RULE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (pin, site, phantom) = pin_then_zoom(&mut f, id);

    map_window(&mut f, id, "under", (400, 300));
    let under = window_by_app_id(&mut f, "under").unwrap();
    // Cover the phantom rect exactly, then re-raise the pin: the click must
    // reach `under` by skipping the phantom, not because `under` is on top.
    f.state().map_window(
        StageWindow::Client(under.clone()),
        canvas_loc(phantom),
        false,
    );
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&pin, serial);
    assert!(is_activated(&pin), "precondition: the pin starts focused");

    let band = pt(phantom.x as f64 + 100.0, phantom.y as f64 + 60.0);
    assert_phantom_band(&mut f, site, phantom, band);

    click(&mut f, &FakeDevice::mouse(), band, BTN_LEFT);
    f.double_roundtrip(id);

    assert!(
        is_activated(&under),
        "the click belongs to the window drawn under the pointer"
    );
    assert!(!is_activated(&pin));
}

/// The extent half of the phantom through the click path. The origin is right
/// again after the resync, so re-anchoring pins on every zoom — the other
/// conceivable fix — would still leave this band claimed; only skipping the
/// entry clears it.
#[test]
fn a_click_in_the_phantom_band_focuses_the_window_really_there_after_a_resync() {
    let mut f = Fixture::with_config(config(PIN_RULE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (pin, site, _) = pin_then_zoom(&mut f, id);
    resync_pins(&mut f);
    let phantom = f.state().stage.position_of_i32(&pin).unwrap();

    map_window(&mut f, id, "under", (400, 300));
    let under = window_by_app_id(&mut f, "under").unwrap();
    f.state().map_window(
        StageWindow::Client(under.clone()),
        canvas_loc(phantom),
        false,
    );
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&pin, serial);
    assert!(is_activated(&pin), "precondition: the pin starts focused");

    // Three-quarters across the phantom rect: past the half the window's real
    // screen extent accounts for, so no re-anchoring could reach it.
    let band = pt(phantom.x as f64 + 300.0, phantom.y as f64 + 225.0);
    assert_phantom_band(&mut f, site, phantom, band);

    click(&mut f, &FakeDevice::mouse(), band, BTN_LEFT);
    f.double_roundtrip(id);

    assert!(
        is_activated(&under),
        "the click belongs to the window drawn under the pointer"
    );
    assert!(!is_activated(&pin));
}

/// The click path's screen-space arm, mirroring the tap one below: a press on
/// the pinned window as drawn targets the pin, not the canvas window the walk
/// reaches once the phantom rect is out of the way. `try_pinned_button` is the
/// only dispatch arm that can answer here — the raise sites past it (a bound
/// `MouseAction::Action`, the click-to-focus fallback) read `element_under`,
/// which skips pins.
#[test]
fn a_click_on_a_pinned_window_as_drawn_targets_it() {
    let mut f = Fixture::with_config(config(PIN_RULE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (pin, site, phantom) = pin_then_zoom(&mut f, id);

    let on_pin = to_canvas(&mut f, pt(site.x as f64 + 200.0, site.y as f64 + 150.0));
    assert!(
        !in_rect(phantom, on_pin),
        "precondition: the phantom rect must not cover the pin as drawn"
    );

    // A canvas window right where the pin is drawn — visually behind it, and
    // the only thing the canvas walk can find there.
    map_window(&mut f, id, "beneath", (400, 300));
    let beneath = window_by_app_id(&mut f, "beneath").unwrap();
    let origin = Point::from((on_pin.x as i32 - 80, on_pin.y as i32 - 70));
    f.state().map_window(
        StageWindow::Client(beneath.clone()),
        canvas_loc(origin),
        false,
    );
    assert!(
        in_rect(origin, on_pin),
        "precondition: the canvas window covers the click point"
    );
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&beneath, serial);
    assert!(
        !is_activated(&pin),
        "precondition: the pin starts unfocused, so a focus change is the click's"
    );

    click(&mut f, &FakeDevice::mouse(), on_pin, BTN_LEFT);
    f.double_roundtrip(id);

    assert!(
        is_activated(&pin),
        "the click belongs to the pinned window drawn under the pointer"
    );
    assert!(!is_activated(&beneath));
}

/// With `resize_on_border` off what is left of the margin around a pinned
/// window is its drawn border, inert chrome rather than a live border, but it
/// still belongs to the pin — a click there must not fall through to the
/// canvas window drawn behind the pin.
#[test]
fn a_click_in_a_pinned_windows_inert_border_targets_the_pin() {
    let mut f = Fixture::with_config(config(PIN_RULE_NO_BORDER_RESIZE_BORDERED));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;

    let margin_screen = pt(site.x as f64 - 4.0, site.y as f64 + 150.0);
    let margin_canvas = to_canvas(&mut f, margin_screen);
    assert!(
        f.state()
            .pointer_focus_under(margin_screen, margin_canvas)
            .is_none(),
        "precondition: the inert border is chrome, so it yields no client pointer focus"
    );
    assert_eq!(
        f.state().pointer_context(margin_canvas),
        BindingContext::OnWindow,
        "precondition: the border still belongs to the pin"
    );

    // Behind the pin's border: the only thing the canvas walk can find there.
    map_window(&mut f, id, "beneath", (400, 300));
    let beneath = window_by_app_id(&mut f, "beneath").unwrap();
    let origin = Point::from((margin_canvas.x as i32 - 80, margin_canvas.y as i32 - 70));
    f.state().map_window(
        StageWindow::Client(beneath.clone()),
        canvas_loc(origin),
        false,
    );
    assert!(
        in_rect(origin, margin_canvas),
        "precondition: the canvas window covers the click point"
    );
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&beneath, serial);
    assert!(
        !is_activated(&pin),
        "precondition: the pin starts unfocused, so a focus change is the click's"
    );

    click(&mut f, &FakeDevice::mouse(), margin_canvas, BTN_LEFT);
    f.double_roundtrip(id);

    assert!(
        is_activated(&pin),
        "a click in the pin's own inert border belongs to the pin"
    );
    assert!(!is_activated(&beneath));
}

/// With the option off and no border drawn nothing of the pin is beside it, so
/// a click there reaches the canvas window drawn behind and focuses it.
#[test]
fn without_resize_on_border_a_click_beside_a_borderless_pin_reaches_the_window_behind() {
    let mut f = Fixture::with_config(config(PIN_RULE_NO_BORDER_RESIZE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;

    let margin_screen = pt(site.x as f64 - 4.0, site.y as f64 + 150.0);
    let margin_canvas = to_canvas(&mut f, margin_screen);
    map_window(&mut f, id, "beneath", (400, 300));
    let beneath = window_by_app_id(&mut f, "beneath").unwrap();
    let origin = Point::from((margin_canvas.x as i32 - 80, margin_canvas.y as i32 - 70));
    f.state().map_window(
        StageWindow::Client(beneath.clone()),
        canvas_loc(origin),
        false,
    );
    assert!(
        in_rect(origin, margin_canvas),
        "precondition: the canvas window covers the click point"
    );
    assert_eq!(
        f.state()
            .pointer_focus_under(margin_screen, margin_canvas)
            .map(|(t, _)| t.0),
        Some(server_surface(&beneath)),
        "precondition: the window behind takes pointer focus beside the pin"
    );
    assert_eq!(
        f.state().pointer_context(margin_canvas),
        BindingContext::OnWindow,
        "precondition: the window behind's content binds on-window"
    );
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&pin, serial);
    assert!(is_activated(&pin), "precondition: the pin starts focused");

    click(&mut f, &FakeDevice::mouse(), margin_canvas, BTN_LEFT);
    f.double_roundtrip(id);

    assert!(
        is_activated(&beneath),
        "the click belongs to the window drawn behind the pin"
    );
    assert!(!is_activated(&pin));
}

/// A press other than a bare left one on a pin's live border starts no resize,
/// but the border is still the pin's — the press must not fall through to the
/// canvas window drawn behind the pin either.
#[test]
fn a_right_press_on_a_pinned_windows_border_targets_the_pin() {
    let mut f = Fixture::with_config(config(PIN_RULE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;

    let margin_screen = pt(site.x as f64 - 4.0, site.y as f64 + 150.0);
    let margin_canvas = to_canvas(&mut f, margin_screen);
    assert!(
        matches!(
            f.state().pinned_decoration_under(margin_screen),
            PinnedChrome::Hit(_, DecorationHit::ResizeBorder(_))
        ),
        "precondition: the probe point must land on the pin's live resize border"
    );
    assert!(
        f.state()
            .config
            .mouse_button_lookup_ctx(
                &ModifiersState::default(),
                BTN_RIGHT,
                BindingContext::OnWindow
            )
            .is_none(),
        "precondition: no default binding claims a bare right press on-window, \
         or this scenario would be exercising that binding instead"
    );

    // Behind the pin's border: the only thing the canvas walk can find there.
    map_window(&mut f, id, "beneath", (400, 300));
    let beneath = window_by_app_id(&mut f, "beneath").unwrap();
    let origin = Point::from((margin_canvas.x as i32 - 80, margin_canvas.y as i32 - 70));
    f.state().map_window(
        StageWindow::Client(beneath.clone()),
        canvas_loc(origin),
        false,
    );
    assert!(
        in_rect(origin, margin_canvas),
        "precondition: the canvas window covers the click point"
    );
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&beneath, serial);
    assert!(
        !is_activated(&pin),
        "precondition: the pin starts unfocused, so a focus change is the click's"
    );

    click(&mut f, &FakeDevice::mouse(), margin_canvas, BTN_RIGHT);
    f.double_roundtrip(id);

    assert!(
        is_activated(&pin),
        "a right press on the pin's own border belongs to the pin"
    );
    assert!(!is_activated(&beneath));
}

/// A held modifier keeps a press off the title bar's own chrome arm, so the
/// bound move has to find its window some other way — and the bar, giving no
/// pointer focus, must still resolve to the pin rather than to the canvas
/// window drawn behind it.
#[test]
fn alt_left_on_a_pins_title_bar_moves_the_pin_not_the_window_behind() {
    let mut f = Fixture::with_config(config(PIN_RULE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    give_ssd(&mut f, &pin);
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;

    let bar = f.state().config.decorations.title_bar_height as f64;
    let bar_screen = pt(site.x as f64 + 200.0, site.y as f64 - bar / 2.0);
    let bar_canvas = to_canvas(&mut f, bar_screen);
    assert!(
        matches!(
            f.state().pinned_decoration_under(bar_screen),
            PinnedChrome::Hit(_, DecorationHit::TitleBar)
        ),
        "precondition: the probe point must land on the pin's title bar"
    );

    // Behind the pin's bar: the only thing the canvas walk can find there.
    map_window(&mut f, id, "beneath", (400, 300));
    let beneath = window_by_app_id(&mut f, "beneath").unwrap();
    let origin = Point::from((bar_canvas.x as i32 - 80, bar_canvas.y as i32 - 70));
    f.state().map_window(
        StageWindow::Client(beneath.clone()),
        canvas_loc(origin),
        false,
    );
    assert!(
        in_rect(origin, bar_canvas),
        "precondition: the canvas window covers the press point"
    );

    let mouse = FakeDevice::mouse();
    key_press(&mut f, KEY_LEFTALT);
    pointer_to(&mut f, &mouse, bar_canvas);
    press(&mut f, &mouse, BTN_LEFT);
    pointer_to(&mut f, &mouse, bar_canvas + pt(60.0, 40.0));
    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTALT);

    assert_ne!(
        f.state().stage.pin_of(&pin).unwrap().screen_pos,
        site,
        "alt+left on the pin's own title bar drags the pin"
    );
    assert_eq!(
        f.state().stage.position_of_i32(&beneath),
        Some(origin),
        "the window drawn behind the pin stays put"
    );
}

/// A subsurface is part of the pin as drawn, but it is not the toplevel's own
/// surface — a lookup that matches only that one finds no window for it.
#[test]
fn a_click_on_a_pins_subsurface_targets_the_pin() {
    let mut f = Fixture::with_config(config(PIN_RULE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let pin_surface = map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;
    f.client(id)
        .create_subsurface(&pin_surface, (100, 80), (120, 90));
    f.double_roundtrip(id);

    let child_screen = pt(site.x as f64 + 150.0, site.y as f64 + 120.0);
    let child_canvas = to_canvas(&mut f, child_screen);
    let focus = f
        .state()
        .pointer_focus_under(child_screen, child_canvas)
        .map(|(t, _)| t.0);
    assert!(
        focus
            .as_ref()
            .is_some_and(|s| *s != server_surface(&pin) && get_parent(s).is_some()),
        "precondition: the probe point must land on the pin's subsurface, got {focus:?}"
    );

    map_window(&mut f, id, "beneath", (400, 300));
    let beneath = window_by_app_id(&mut f, "beneath").unwrap();
    let origin = Point::from((child_canvas.x as i32 - 80, child_canvas.y as i32 - 70));
    f.state().map_window(
        StageWindow::Client(beneath.clone()),
        canvas_loc(origin),
        false,
    );
    assert!(
        in_rect(origin, child_canvas),
        "precondition: the canvas window covers the click point"
    );
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&beneath, serial);
    assert!(
        !is_activated(&pin),
        "precondition: the pin starts unfocused, so a focus change is the click's"
    );

    click(&mut f, &FakeDevice::mouse(), child_canvas, BTN_LEFT);
    f.double_roundtrip(id);

    assert!(
        is_activated(&pin),
        "a click on the pin's subsurface belongs to the pin"
    );
    assert!(!is_activated(&beneath));
}

/// A tap in the phantom band lands on empty canvas, so it must leave focus
/// alone — the pin is nowhere near the finger.
#[test]
fn a_tap_in_the_phantom_band_does_not_take_the_pinned_window() {
    let mut f = Fixture::with_config(config(PIN_RULE_WITH_TAP));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (pin, site, phantom) = pin_then_zoom(&mut f, id);

    map_window(&mut f, id, "other", (400, 300));
    let other = window_by_app_id(&mut f, "other").unwrap();
    f.state()
        .map_window(StageWindow::Client(other.clone()), (0, 0), false);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&other, serial);

    let band = pt(phantom.x as f64 + 100.0, phantom.y as f64 + 60.0);
    assert_phantom_band(&mut f, site, phantom, band);
    assert!(
        !in_rect(Point::from((0, 0)), band),
        "precondition: nothing but the phantom rect covers the tap point"
    );

    // The recorded tap time is the control below; a double tap clears it, so
    // pin down that it starts clear and the touch is what sets it.
    assert!(
        f.state().touch_state.last_three_finger_tap.is_none(),
        "precondition: no tap has been recorded yet"
    );
    touch_down(&mut f, band, 0);
    touch_up(&mut f, 0);
    f.double_roundtrip(id);

    // The focus assertions below are pure negatives: they would also hold if the
    // sequence never reached the tap path. Only `apply_tap` records a tap time.
    assert!(
        f.state().touch_state.last_three_finger_tap.is_some(),
        "control: the finger's down/up must have been recognized as a tap"
    );
    assert!(
        is_activated(&other),
        "a tap on empty canvas must not move focus"
    );
    assert!(!is_activated(&pin));
}

/// The tap path's screen-space arm: a finger on the pinned window as drawn
/// targets the pin, not whichever canvas window happens to sit at the same
/// point once the phantom rect is out of the way.
#[test]
fn a_tap_on_a_pinned_window_as_drawn_targets_it() {
    let mut f = Fixture::with_config(config(PIN_RULE_WITH_TAP));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (pin, site, phantom) = pin_then_zoom(&mut f, id);

    let on_pin = to_canvas(&mut f, pt(site.x as f64 + 200.0, site.y as f64 + 150.0));
    assert!(
        !in_rect(phantom, on_pin),
        "precondition: the phantom rect must not cover the pin as drawn"
    );

    // A canvas window right where the pin is drawn — visually behind it, and
    // the only thing the canvas walk can find there.
    map_window(&mut f, id, "beneath", (400, 300));
    let beneath = window_by_app_id(&mut f, "beneath").unwrap();
    let origin = Point::from((on_pin.x as i32 - 80, on_pin.y as i32 - 70));
    f.state().map_window(
        StageWindow::Client(beneath.clone()),
        canvas_loc(origin),
        false,
    );
    assert!(
        in_rect(origin, on_pin),
        "precondition: the canvas window covers the tap point"
    );

    // The recorded tap time is the control below; a double tap clears it, so
    // pin down that it starts clear and the touch is what sets it.
    assert!(
        f.state().touch_state.last_three_finger_tap.is_none(),
        "precondition: no tap has been recorded yet"
    );
    touch_down(&mut f, on_pin, 0);
    touch_up(&mut f, 0);
    f.double_roundtrip(id);

    // Touch-down already focuses what it lands on, so the assertions below would
    // hold even if the finger's lift never resolved as a tap. Only `apply_tap`
    // records a tap time.
    assert!(
        f.state().touch_state.last_three_finger_tap.is_some(),
        "control: the finger's down/up must have been recognized as a tap"
    );
    assert!(
        is_activated(&pin),
        "the tap belongs to the pinned window drawn under the finger"
    );
    assert!(!is_activated(&beneath));
}

/// The tap path's chrome half: a finger on a pin's border holds no surface, so
/// the touch-down focuses nothing and the tap has to resolve the pin itself —
/// not the canvas window drawn behind it.
#[test]
fn a_tap_on_a_pins_border_targets_the_pin_not_the_window_behind() {
    let mut f = Fixture::with_config(config(PIN_RULE_WITH_TAP));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;

    let border_screen = pt(site.x as f64 - 4.0, site.y as f64 + 150.0);
    let border_canvas = to_canvas(&mut f, border_screen);
    assert!(
        matches!(
            f.state().pinned_decoration_under(border_screen),
            PinnedChrome::Hit(_, DecorationHit::ResizeBorder(_))
        ),
        "precondition: the probe point must land on the pin's resize border"
    );

    map_window(&mut f, id, "beneath", (400, 300));
    let beneath = window_by_app_id(&mut f, "beneath").unwrap();
    let origin = Point::from((border_canvas.x as i32 - 80, border_canvas.y as i32 - 70));
    f.state().map_window(
        StageWindow::Client(beneath.clone()),
        canvas_loc(origin),
        false,
    );
    assert!(
        in_rect(origin, border_canvas),
        "precondition: the canvas window covers the tap point"
    );
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&beneath, serial);
    assert!(
        !is_activated(&pin),
        "precondition: the pin starts unfocused, so a focus change is the tap's"
    );

    assert!(
        f.state().touch_state.last_three_finger_tap.is_none(),
        "precondition: no tap has been recorded yet"
    );
    touch_down(&mut f, border_canvas, 0);
    touch_up(&mut f, 0);
    f.double_roundtrip(id);

    assert!(
        f.state().touch_state.last_three_finger_tap.is_some(),
        "control: the finger's down/up must have been recognized as a tap"
    );
    assert!(
        is_activated(&pin),
        "the tap belongs to the pin whose border is under the finger"
    );
    assert!(!is_activated(&beneath));
}

/// The touch gesture grab's move picker over a pin's chrome: a one-finger drag
/// along the pin's border moves the pin, not the canvas window drawn behind
/// it. Driven by one finger so it reaches the picker the way a multi-finger
/// drag does on real hardware — a finger on the bar itself would take the
/// direct title-bar move instead.
#[test]
fn a_touch_move_from_a_pins_border_moves_the_pin_not_the_window_behind() {
    let mut f = Fixture::with_config(config(PIN_RULE_WITH_TOUCH_MOVE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;

    // Straight down the pin's left border: still in the band once the drag
    // passes the dead zone and the picker runs.
    let start_screen = pt(site.x as f64 - 4.0, site.y as f64 + 100.0);
    let along_screen = start_screen + pt(0.0, 40.0);
    for probe in [start_screen, along_screen] {
        assert!(
            matches!(
                f.state().pinned_decoration_under(probe),
                PinnedChrome::Hit(_, DecorationHit::ResizeBorder(_))
            ),
            "precondition: {probe:?} must land on the pin's resize border"
        );
    }
    let start = to_canvas(&mut f, start_screen);
    let along = to_canvas(&mut f, along_screen);

    map_window(&mut f, id, "beneath", (400, 300));
    let beneath = window_by_app_id(&mut f, "beneath").unwrap();
    let origin = Point::from((start.x as i32 - 80, start.y as i32 - 70));
    f.state().map_window(
        StageWindow::Client(beneath.clone()),
        canvas_loc(origin),
        false,
    );
    assert!(
        in_rect(origin, start) && in_rect(origin, along),
        "precondition: the canvas window covers the whole drag"
    );

    touch_down(&mut f, start, 0);
    touch_motion(&mut f, along, 0);
    touch_motion(&mut f, along + pt(60.0, 0.0), 0);
    touch_up(&mut f, 0);

    assert_ne!(
        f.state().stage.pin_of(&pin).unwrap().screen_pos,
        site,
        "the drag began on the pin's own border, so the pin moves"
    );
    assert_eq!(
        f.state().stage.position_of_i32(&beneath),
        Some(origin),
        "the window drawn behind the pin stays put"
    );
}

/// The pin moves by the finger's exact screen travel from where the swipe was
/// recognized (the grab anchors there, past the dead zone), whatever the camera
/// and zoom: under a panned, zoomed view a canvas-space slip in the grab's
/// offset would land the pin elsewhere.
#[test]
fn a_touch_move_of_a_pin_follows_the_finger_by_its_exact_screen_travel() {
    let mut f = Fixture::with_config(config(PIN_RULE_WITH_TOUCH_MOVE));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;
    f.state().with_output_state(|os| {
        os.zoom = 2.0;
        os.camera = Point::from((300.0, 200.0));
    });

    let start_screen = pt(site.x as f64 - 4.0, site.y as f64 + 100.0);
    let start = to_canvas(&mut f, start_screen);
    touch_down(&mut f, start, 0);
    let along = to_canvas(&mut f, start_screen + pt(0.0, 40.0));
    let end = to_canvas(&mut f, start_screen + pt(60.0, 40.0));
    touch_motion(&mut f, along, 0);
    touch_motion(&mut f, end, 0);
    touch_up(&mut f, 0);

    assert_eq!(
        f.state().stage.pin_of(&pin).unwrap().screen_pos,
        site + Point::from((60, 0)),
    );
}

/// Map P (CSD pin, 200x150 via [`PIN_RULE_SMALL`]) and return its client-side
/// surface (for `map_popup`) and screen site.
fn map_small_pin(f: &mut Fixture, id: ClientId) -> (WlSurface, Point<i32, Logical>) {
    let client_surface = map_window(f, id, "pin", (200, 150));
    let pin = window_by_app_id(f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;
    (client_surface, site)
}

/// A plain 100x100 client "beneath" positioned so `probe`'s canvas coordinate
/// lands in its left resize band, mid-height — never a corner. Returns
/// `probe`'s canvas coordinate.
fn window_beneath(
    f: &mut Fixture,
    id: ClientId,
    probe: Point<f64, Logical>,
) -> Point<f64, Logical> {
    let canvas_probe = to_canvas(f, probe);
    map_window(f, id, "beneath", (100, 100));
    let window = window_by_app_id(f, "beneath").unwrap();
    let origin = (
        (canvas_probe.x + 4.0) as i32,
        (canvas_probe.y - 50.0) as i32,
    );
    f.state()
        .map_window(StageWindow::Client(window), origin, false);
    canvas_probe
}

/// A pinned window's own content silences its chrome walk at `probe`: the
/// caller must stop there, not fall through to the canvas window drawn behind
/// the pin, which is exactly what the canvas-space fallback would otherwise
/// answer for.
#[test]
fn pinned_content_does_not_fall_through_to_the_window_beneath() {
    let mut f = Fixture::with_config(config(PIN_RULE_SMALL));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (_client_surface, site) = map_small_pin(&mut f, id);

    // Inside P's body: content, not chrome, but still the pin's own surface.
    let probe = pt(site.x as f64 + 96.0, site.y as f64 + 75.0);
    let canvas_probe = window_beneath(&mut f, id, probe);

    assert!(
        matches!(
            f.state().decoration_under(canvas_probe).map(|(_, h)| h),
            Some(DecorationHit::ResizeBorder(xdg_toplevel::ResizeEdge::Left))
        ),
        "test setup bug: the canvas walk must have a wrong answer ready here"
    );

    assert!(
        matches!(
            f.state().pinned_decoration_under(probe),
            PinnedChrome::Covered
        ),
        "the pin's own content owns this point; the walk must stop, not fall through"
    );

    // Latch a decoration cursor on P's own left band first; an already-clear
    // latch would hold for a caller that never touches it.
    let band = to_canvas(&mut f, pt(site.x as f64 - 4.0, site.y as f64 + 75.0));
    f.state().update_decoration_cursor(band);
    assert!(
        f.state().cursor.decoration_cursor,
        "test setup bug: the pin's own resize band must latch a decoration cursor"
    );

    f.state().update_decoration_cursor(canvas_probe);
    assert!(
        !f.state().cursor.decoration_cursor,
        "no chrome answered, so the decoration-cursor latch must clear"
    );
    assert_eq!(
        f.state().cursor.cursor_status,
        CursorImageStatus::Named(CursorIcon::Default),
        "the pin's content must silence the resize cursor the window beneath would show"
    );
}

/// The popup half of the same scenario: a pin's own popup silences its chrome
/// walk exactly like its content does, so the caller must stop rather than
/// fall through to the window drawn behind the pin.
#[test]
fn a_popup_over_a_pinned_band_does_not_fall_through_either() {
    let mut f = Fixture::with_config(config(PIN_RULE_SMALL));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (client_surface, site) = map_small_pin(&mut f, id);

    let popup_surface = map_popup(&mut f, id, &client_surface);
    grow_popup(&mut f, id, &popup_surface, (200, 100));

    // The default positioner centers the 200x100 popup on P's top-left
    // corner, so its right half laps over P's left band — the same band
    // `popups.rs`'s `popup_over_a_pinned_parents_resize_band_is_not_a_chrome_hit`
    // already relies on.
    let probe = pt(site.x as f64 - 4.0, site.y as f64 + 10.0);
    let canvas_probe = window_beneath(&mut f, id, probe);

    assert!(
        matches!(
            f.state().decoration_under(canvas_probe).map(|(_, h)| h),
            Some(DecorationHit::ResizeBorder(xdg_toplevel::ResizeEdge::Left))
        ),
        "test setup bug: the canvas walk must have a wrong answer ready here"
    );

    assert!(
        matches!(
            f.state().pinned_decoration_under(probe),
            PinnedChrome::Covered
        ),
        "the pin's own popup owns this point; the walk must stop, not fall through"
    );

    // Same latch-then-clear as the content twin: the same left band, below the
    // popup's bottom edge so P's own chrome still answers there.
    let band = to_canvas(&mut f, pt(site.x as f64 - 4.0, site.y as f64 + 75.0));
    f.state().update_decoration_cursor(band);
    assert!(
        f.state().cursor.decoration_cursor,
        "test setup bug: the pin's uncovered resize band must latch a decoration cursor"
    );

    f.state().update_decoration_cursor(canvas_probe);
    assert!(
        !f.state().cursor.decoration_cursor,
        "no chrome answered, so the decoration-cursor latch must clear"
    );
    assert_eq!(
        f.state().cursor.cursor_status,
        CursorImageStatus::Named(CursorIcon::Default),
        "the pin's popup must silence the resize cursor the window beneath would show"
    );

    f.client(id).popup(&popup_surface).destroy();
    f.double_roundtrip(id);
}

/// A pin's popup is part of the pin as drawn — the canvas counts a window's
/// popups as its own — so a swipe starting on one moves the pin, not the
/// canvas window behind the popup. The test popup takes no grab, like a
/// tooltip or an autocomplete list, so nothing else claims the input first.
#[test]
fn a_swipe_move_from_a_pins_popup_moves_the_pin_not_the_window_behind() {
    let mut f = Fixture::with_config(config(PIN_RULE_SMALL));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (client_surface, site) = map_small_pin(&mut f, id);
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let popup_surface = map_popup(&mut f, id, &client_surface);
    grow_popup(&mut f, id, &popup_surface, (200, 100));

    // The popup is centered on P's top-left corner, so up and left of it the
    // popup overhangs clear of P and its margin.
    let probe = pt(site.x as f64 - 50.0, site.y as f64 - 20.0);
    let canvas_probe = to_canvas(&mut f, probe);

    map_window(&mut f, id, "beneath", (400, 300));
    let beneath = window_by_app_id(&mut f, "beneath").unwrap();
    let origin = Point::from((canvas_probe.x as i32 - 80, canvas_probe.y as i32 - 70));
    f.state().map_window(
        StageWindow::Client(beneath.clone()),
        canvas_loc(origin),
        false,
    );
    assert!(
        in_rect(origin, canvas_probe),
        "precondition: the canvas window covers the swipe point"
    );
    let focus = f
        .state()
        .pointer_focus_under(probe, canvas_probe)
        .map(|(t, _)| t.0);
    assert!(
        focus
            .as_ref()
            .is_some_and(|s| *s != server_surface(&pin) && get_parent(s).is_none()),
        "precondition: the probe point must land on the pin's popup, got {focus:?}"
    );

    assert!(
        f.state().try_start_gesture_move(canvas_probe, false),
        "the swipe found something to drag"
    );
    motion(&mut f, canvas_probe + pt(50.0, 30.0));
    end_grab(&mut f);

    assert_ne!(
        f.state().stage.pin_of(&pin).unwrap().screen_pos,
        site,
        "the swipe started on the pin's own popup, so the pin moves"
    );
    assert_eq!(
        f.state().stage.position_of_i32(&beneath),
        Some(origin),
        "the window drawn behind the popup stays put"
    );

    f.client(id).popup(&popup_surface).destroy();
    f.double_roundtrip(id);
}

/// An inert border still belongs to its pin, whatever is drawn beneath it. The
/// upper pin's border here lies over the lower pin's title bar: a bound drag
/// there is the upper pin's, exactly as it is over the lower pin's content.
#[test]
fn alt_left_on_a_pins_inert_border_over_a_lower_pins_bar_moves_the_upper_pin() {
    // The upper frame grows by its 8 px border on every side, so its content
    // stays 400x300.
    let mut f = Fixture::with_config(config(
        r#"
[mouse]
resize_on_border = false

[[window_rules]]
app_id = "lower"
pinned_to_screen = true
size = [400, 300]

[[window_rules]]
app_id = "upper"
pinned_to_screen = true
size = [416, 316]
border_width = 8
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "lower", (400, 300));
    let lower = window_by_app_id(&mut f, "lower").unwrap();
    give_ssd(&mut f, &lower);
    map_window(&mut f, id, "upper", (400, 300));
    let upper = window_by_app_id(&mut f, "upper").unwrap();

    // The upper pin's bottom edge on the top of the lower pin's bar, so its
    // 8 px bottom border covers the bar's top 8 px.
    let bar = f.state().config.decorations.title_bar_height;
    let lower_site = f.state().stage.pin_of(&lower).unwrap().clone();
    let upper_site = PinnedSite {
        output: lower_site.output.clone(),
        screen_pos: lower_site.screen_pos - Point::from((0, bar + 300)),
    };
    f.state().stage.set_pin(&upper, upper_site.clone());

    let probe = pt(
        lower_site.screen_pos.x as f64 + 100.0,
        (lower_site.screen_pos.y - bar) as f64 + 4.0,
    );
    let canvas_probe = to_canvas(&mut f, probe);
    assert!(
        matches!(
            f.state().pinned_decoration_under(probe),
            PinnedChrome::Hit(ref w, DecorationHit::TitleBar) if *w == lower
        ),
        "precondition: the lower pin's title bar must be what is drawn here"
    );
    assert_eq!(
        f.state().pinned_resize_margin_under(probe),
        Some(upper.clone()),
        "precondition: the upper pin's inert border must cover the probe point"
    );

    let mouse = FakeDevice::mouse();
    key_press(&mut f, KEY_LEFTALT);
    pointer_to(&mut f, &mouse, canvas_probe);
    press(&mut f, &mouse, BTN_LEFT);
    pointer_to(&mut f, &mouse, canvas_probe + pt(60.0, -40.0));
    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTALT);

    assert_ne!(
        f.state().stage.pin_of(&upper).unwrap().screen_pos,
        upper_site.screen_pos,
        "the border is the upper pin's, so the drag moves it"
    );
    assert_eq!(
        f.state().stage.pin_of(&lower).unwrap().screen_pos,
        lower_site.screen_pos,
        "the lower pin stays put"
    );
}

/// With the option off and no border drawn nothing of the upper pin lies over
/// the lower pin's title bar, so a bound drag there is the lower pin's.
#[test]
fn without_resize_on_border_alt_left_beside_a_borderless_pin_drags_the_lower_pin_drawn_there() {
    let mut f = Fixture::with_config(config(
        r#"
[mouse]
resize_on_border = false

[[window_rules]]
app_id = "lower"
pinned_to_screen = true
size = [400, 300]

[[window_rules]]
app_id = "upper"
pinned_to_screen = true
size = [400, 300]
"#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "lower", (400, 300));
    let lower = window_by_app_id(&mut f, "lower").unwrap();
    give_ssd(&mut f, &lower);
    map_window(&mut f, id, "upper", (400, 300));
    let upper = window_by_app_id(&mut f, "upper").unwrap();

    // The upper pin's bottom edge on the top of the lower pin's bar, the probe
    // 4 px below it: in the 8 px margin the option on would give the upper pin.
    let bar = f.state().config.decorations.title_bar_height;
    let lower_site = f.state().stage.pin_of(&lower).unwrap().clone();
    let upper_site = PinnedSite {
        output: lower_site.output.clone(),
        screen_pos: lower_site.screen_pos - Point::from((0, bar + 300)),
    };
    f.state().stage.set_pin(&upper, upper_site.clone());

    let probe = pt(
        lower_site.screen_pos.x as f64 + 100.0,
        (lower_site.screen_pos.y - bar) as f64 + 4.0,
    );
    let canvas_probe = to_canvas(&mut f, probe);
    assert!(
        matches!(
            f.state().pinned_decoration_under(probe),
            PinnedChrome::Hit(ref w, DecorationHit::TitleBar) if *w == lower
        ),
        "precondition: the lower pin's title bar must be what is drawn here"
    );
    assert_eq!(
        f.state().pinned_resize_margin_under(probe),
        None,
        "precondition: nothing of the upper pin covers the probe point"
    );

    let mouse = FakeDevice::mouse();
    key_press(&mut f, KEY_LEFTALT);
    pointer_to(&mut f, &mouse, canvas_probe);
    press(&mut f, &mouse, BTN_LEFT);
    pointer_to(&mut f, &mouse, canvas_probe + pt(60.0, -40.0));
    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTALT);

    assert_ne!(
        f.state().stage.pin_of(&lower).unwrap().screen_pos,
        lower_site.screen_pos,
        "the bar is the lower pin's, so the drag moves it"
    );
    assert_eq!(
        f.state().stage.pin_of(&upper).unwrap().screen_pos,
        upper_site.screen_pos,
        "the upper pin stays put"
    );
}

/// The `Miss` non-vacuity guard: a pin exists on the output, but nowhere near
/// this canvas window's own resize band, so the band must still answer from
/// the canvas walk. Without this, the whole fix could have been "a pinned
/// window's presence silences chrome everywhere," which would also make the
/// `Covered` tests above pass.
#[test]
fn chrome_beside_every_pin_still_answers_from_the_canvas() {
    let mut f = Fixture::with_config(config(PIN_RULE_SMALL));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    // Via the helper: its `pin_of` unwrap is what keeps this test from passing
    // vacuously if the rule ever stopped pinning, since an unpinned "pin" would
    // make the walk return `Miss` from its `has_pinned` guard alone.
    let (_client_surface, _site) = map_small_pin(&mut f, id);

    // A canvas origin the fixture camera leaves far outside the output's screen
    // rect, so no pin's screen site could ever reach it.
    map_window(&mut f, id, "canvas", (400, 300));
    let window = window_by_app_id(&mut f, "canvas").unwrap();
    let origin = Point::from((5000, 5000));
    f.state()
        .map_window(StageWindow::Client(window), canvas_loc(origin), false);

    // 4px outside the left edge, mid-height: inside the resize border.
    let probe = pt(origin.x as f64 - 4.0, origin.y as f64 + 150.0);

    f.state().update_decoration_cursor(probe);
    assert!(
        f.state().cursor.decoration_cursor,
        "a pin elsewhere on the output must not swallow chrome the canvas walk owns"
    );
    assert_eq!(
        f.state().cursor.cursor_status,
        CursorImageStatus::Named(CursorIcon::WResize),
        "the canvas window's own resize cursor must still show"
    );
}

/// The touch twin of `pinned_content_does_not_fall_through_to_the_window_beneath`:
/// a finger on a pinned window's resize band must not start a drag on an SSD
/// window's title bar drawn behind the pin.
#[test]
fn a_tap_on_a_pinned_resize_band_does_not_move_the_window_beneath() {
    let mut f = Fixture::with_config(config(PIN_RULE_SMALL));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (_client_surface, site) = map_small_pin(&mut f, id);

    // P's left band, mid-height.
    let probe = pt(site.x as f64 - 4.0, site.y as f64 + 75.0);
    let canvas_probe = to_canvas(&mut f, probe);

    // A plain CSD "beneath" would offer the canvas walk only a resize border,
    // which it discards anyway — so this has to be SSD for the fall-through to
    // be observable at all.
    map_window(&mut f, id, "beneath", (100, 100));
    let window = window_by_app_id(&mut f, "beneath").unwrap();
    give_ssd(&mut f, &window);
    let origin = (
        (canvas_probe.x - 50.0) as i32,
        (canvas_probe.y + 12.0) as i32,
    );
    f.state()
        .map_window(StageWindow::Client(window.clone()), origin, false);

    assert!(
        matches!(
            f.state().decoration_under(canvas_probe).map(|(_, h)| h),
            Some(DecorationHit::TitleBar)
        ),
        "test setup bug: the canvas walk must have a drag-start answer ready here"
    );

    let before = f.state().stage.position_of_i32(&window).unwrap();

    touch_down(&mut f, canvas_probe, 0);
    touch_motion(&mut f, pt(canvas_probe.x + 40.0, canvas_probe.y + 40.0), 0);

    assert_eq!(
        f.state().stage.position_of_i32(&window).unwrap(),
        before,
        "the pin's resize band must not start a touch move on the window beneath"
    );

    touch_up(&mut f, 0);
}

/// An SSD pin's padding strip right of the close button is chrome too,
/// mirroring `suspended_bar_right_pad_strip_is_chrome` and its client-SSD twin.
#[test]
fn pinned_bar_right_pad_strip_is_chrome() {
    let mut f = Fixture::with_config(config(PIN_RULE_SMALL));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (_client_surface, site) = map_small_pin(&mut f, id);
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    give_ssd(&mut f, &pin);

    // A point in the 8px strip right of the close button, within the bar
    // band: x in [site.x+200-8, site.x+200), y in [site.y-25, site.y).
    let strip = pt(site.x as f64 + 200.0 - 4.0, site.y as f64 - 13.0);

    assert!(
        matches!(
            f.state().pinned_decoration_under(strip),
            PinnedChrome::Hit(_, DecorationHit::TitleBar)
        ),
        "the right-pad strip of a pinned SSD window's bar is chrome, not a hole"
    );
}

/// A fullscreen window covers a pin on its output entirely: the resize margin
/// around the pin must yield to it exactly as the pin's content and chrome do.
#[test]
fn a_pins_resize_margin_does_not_punch_through_a_fullscreen_window() {
    let mut f = Fixture::with_config(config(PIN_RULE));
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "pin", (400, 300));
    let pin = window_by_app_id(&mut f, "pin").unwrap();
    let site = f.state().stage.pin_of(&pin).unwrap().screen_pos;

    let fs_surface = map_window(&mut f, id, "fs", (400, 300));
    let fs = window_by_app_id(&mut f, "fs").unwrap();
    f.state().enter_fullscreen(&fs, Some(output));
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &fs_surface);

    let content_screen = pt(site.x as f64 + 200.0, site.y as f64 + 150.0);
    let content_canvas = to_canvas(&mut f, content_screen);
    assert_eq!(
        f.state()
            .pointer_focus_under(content_screen, content_canvas)
            .map(|(t, _)| t.0),
        Some(server_surface(&fs)),
        "precondition: the fullscreen window's surface must cover the pin, \
         or this scenario proves nothing"
    );

    let margin_screen = pt(site.x as f64 - 4.0, site.y as f64 + 150.0);
    let margin_canvas = to_canvas(&mut f, margin_screen);
    assert_eq!(
        f.state()
            .pointer_focus_under(margin_screen, margin_canvas)
            .map(|(t, _)| t.0),
        Some(server_surface(&fs)),
        "a pin's resize margin must not punch a hole through a fullscreen \
         window covering it"
    );
}
