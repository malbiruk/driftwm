//! `[snap] outer_gap`: fill measures the inset from the usable area to a
//! window's title bar / content edge, not to its visual frame — the border
//! lies outside that inset, off screen at `outer_gap = 0`. Fit ignores it: a
//! fitted window's content covers the usable area edge to edge, its border
//! hanging off screen. An `[[outputs]]` entry's own `outer_gap` replaces it on
//! that monitor.

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size};

use crate::state::{NavZoom, StageWindow};
use driftwm::config::{Action, Direction};

use super::{
    Fixture, TICK, adopt_last_configure, config, last_configured, map_top_panel, map_window,
    settle, tick_until_settled, window_by_app_id,
};

/// Fit `window`, deliver the configure, ack it at the size the compositor
/// asked for, and settle the resulting camera/zoom animation — the shape
/// `configure_sequences.rs::fit_and_settle` drives, needed here because
/// `window.geometry().size` only reflects the fit's target size once the
/// client has acked it.
fn fit_and_adopt(
    f: &mut Fixture,
    window: &Window,
    id: super::client::ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
) {
    f.state().fit_window(window);
    f.double_roundtrip(id);
    adopt_last_configure(f, id, surface);
    f.double_roundtrip(id);
    f.state().tick_window_animations(TICK);
    settle(f);
}

/// `window`'s content rect (no chrome) in screen space, at the active
/// output's current camera and zoom.
fn content_screen_rect(f: &mut Fixture, window: &Window) -> Rectangle<f64, Logical> {
    let loc = f.state().stage.position_of(window).unwrap();
    let size = window.geometry().size;
    let camera = f.state().camera();
    let zoom = f.state().zoom();
    Rectangle::new(
        Point::from((
            (loc.x as f64 - camera.x) * zoom,
            (loc.y as f64 - camera.y) * zoom,
        )),
        Size::from((size.w as f64 * zoom, size.h as f64 * zoom)),
    )
}

/// `window`'s visual frame (border + SSD title bar + content) in screen
/// space, as `focus_placement.rs::screen_edges`.
fn frame_screen_rect(f: &mut Fixture, window: &Window) -> Rectangle<f64, Logical> {
    let elem = StageWindow::Client(window.clone());
    let rect = f.state().visual_frame_rect(&elem).unwrap();
    let camera = f.state().camera();
    let zoom = f.state().zoom();
    Rectangle::new(
        Point::from((
            (rect.x_low - camera.x) * zoom,
            (rect.y_low - camera.y) * zoom,
        )),
        Size::from((
            (rect.x_high - rect.x_low) * zoom,
            (rect.y_high - rect.y_low) * zoom,
        )),
    )
}

fn assert_rect_eq(actual: Rectangle<f64, Logical>, expected: Rectangle<i32, Logical>, msg: &str) {
    let expected = expected.to_f64();
    assert!(
        (actual.loc.x - expected.loc.x).abs() < 1e-6
            && (actual.loc.y - expected.loc.y).abs() < 1e-6
            && (actual.size.w - expected.size.w).abs() < 1e-6
            && (actual.size.h - expected.size.h).abs() < 1e-6,
        "{msg}: got {actual:?}, expected {expected:?}"
    );
}

/// A fit lands the content edge exactly on the usable area and hangs the
/// border off the far side of it, rather than inside, whatever `outer_gap`.
#[test]
fn fit_with_a_border_lands_content_on_the_usable_area_whatever_the_outer_gap() {
    let mut f = Fixture::with_config(config(
        r#"
        [snap]
        outer_gap = 20.0

        [decorations]
        border_width = 4
        "#,
    ));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();

    let surface = map_window(&mut f, id, "a", (800, 600));
    let window = window_by_app_id(&mut f, "a").unwrap();

    fit_and_adopt(&mut f, &window, id, &surface);

    let usable = f.state().get_usable_area();
    let content = content_screen_rect(&mut f, &window);
    assert_rect_eq(content, usable, "content must span the usable area exactly");

    let frame = frame_screen_rect(&mut f, &window);
    let expected_frame = Rectangle::new(
        Point::from((usable.loc.x - 4, usable.loc.y - 4)),
        Size::from((usable.size.w + 8, usable.size.h + 8)),
    );
    assert_rect_eq(
        frame,
        expected_frame,
        "the border hangs 4px past the usable area on every side",
    );
}

/// With no border, a fit collapses frame and content onto the usable area
/// alike, whatever `outer_gap`.
#[test]
fn fit_with_no_border_lands_frame_and_content_flush_whatever_the_outer_gap() {
    let mut f = Fixture::with_config(config("[snap]\nouter_gap = 20.0\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();

    let surface = map_window(&mut f, id, "a", (800, 600));
    let window = window_by_app_id(&mut f, "a").unwrap();

    fit_and_adopt(&mut f, &window, id, &surface);

    let usable = f.state().get_usable_area();
    let content = content_screen_rect(&mut f, &window);
    assert_rect_eq(content, usable, "content must span the usable area exactly");

    let frame = frame_screen_rect(&mut f, &window);
    assert_rect_eq(
        frame,
        usable,
        "with no border the frame is the content rect",
    );
}

/// A cluster fit grows the window edge to edge, its border hanging past the
/// usable area, and pushes its neighbour along to stay docked to that frame,
/// whatever `outer_gap`.
#[test]
fn a_cluster_fit_covers_the_usable_area_whatever_the_outer_gap() {
    let mut f = Fixture::with_config(config(
        r#"
        [snap]
        outer_gap = 20.0

        [decorations]
        border_width = 4
        "#,
    ));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();

    let surface = map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    map_window(&mut f, id, "b", (300, 300));
    let neighbour = window_by_app_id(&mut f, "b").unwrap();
    let gap = f.state().config.snap_gap as i32;
    let bw = 4;
    f.state()
        .map_window(window.clone(), Point::from((900, 300)), false);
    f.state().map_window(
        neighbour.clone(),
        Point::from((900 + 400 + 2 * bw + gap, 300)),
        false,
    );
    settle(&mut f);
    tick_until_settled(&mut f);

    f.state().fit_window_snapped(&window);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    f.double_roundtrip(id);
    f.state().tick_window_animations(TICK);
    settle(&mut f);

    let usable = f.state().get_usable_area();
    let content = content_screen_rect(&mut f, &window);
    assert_rect_eq(content, usable, "content must span the usable area exactly");
    let fitted = f.state().stage.position_of(&window).unwrap();
    let fitted_w = window.geometry().size.w;
    assert_eq!(
        f.state().stage.position_of(&neighbour).unwrap().x,
        fitted.x + fitted_w + 2 * bw + gap,
        "the neighbour stays docked a gap off the fitted frame"
    );
}

/// A panel's exclusive zone shrinks the usable area fit reads from, not the
/// bare output rect: the content edge tracks that shrunk area, landing at the
/// panel's own bottom edge, whatever `outer_gap`.
#[test]
fn fit_respects_a_panels_exclusive_zone_not_the_bare_output_rect() {
    let mut f = Fixture::with_config(config("[snap]\nouter_gap = 20.0\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();

    map_top_panel(&mut f, id, 100);
    assert_eq!(
        f.state().get_usable_area().size,
        Size::from((1920, 980)),
        "precondition: the panel claimed a 100px exclusive zone"
    );

    let surface = map_window(&mut f, id, "a", (800, 600));
    let window = window_by_app_id(&mut f, "a").unwrap();

    fit_and_adopt(&mut f, &window, id, &surface);

    let usable = f.state().get_usable_area();
    let content = content_screen_rect(&mut f, &window);
    assert_rect_eq(
        content,
        usable,
        "content must span the panel-shrunk usable area, top edge at y=100",
    );
}

/// At `outer_gap = 0` a lone window's fill lands its content on the usable
/// area — the same rect a fit grows to.
#[test]
fn fill_on_a_lone_window_lands_content_on_the_usable_area() {
    let mut f = Fixture::with_config(config(
        r#"
        [snap]
        outer_gap = 0.0

        [decorations]
        border_width = 4
        "#,
    ));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    // Fill silently no-ops once the window has fallen off the active
    // viewport, so map and fill immediately, before any camera move.
    let surface = map_window(&mut f, id, "a", (800, 600));
    let window = window_by_app_id(&mut f, "a").unwrap();

    f.state().fill_window(&window);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    f.double_roundtrip(id);

    let usable = f.state().get_usable_area();
    let content = content_screen_rect(&mut f, &window);
    assert_rect_eq(
        content,
        usable,
        "a lone window's fill must land on the content rect fit would produce",
    );
}

/// A lone window's fill stops the default 12px `outer_gap` in from the usable
/// area on every side.
#[test]
fn fill_on_a_lone_window_stops_the_default_12_px_in() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    assert_eq!(
        f.state().config.outer_gap_on(&output.name()),
        12.0,
        "precondition: the default outer_gap"
    );
    let id = f.add_client();

    // Fill no-ops on a window off the active viewport, so fill before any
    // camera move.
    let surface = map_window(&mut f, id, "a", (800, 600));
    let window = window_by_app_id(&mut f, "a").unwrap();

    f.state().fill_window(&window);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    f.double_roundtrip(id);

    let usable = f.state().get_usable_area();
    let content = content_screen_rect(&mut f, &window);
    let expected = Rectangle::new(
        Point::from((usable.loc.x + 12, usable.loc.y + 12)),
        Size::from((usable.size.w - 24, usable.size.h - 24)),
    );
    assert_rect_eq(
        content,
        expected,
        "a lone window's fill must stop 12px in from the usable area",
    );
}

/// An odd content height (no SSD bar to balance it) can leave the pre-round
/// camera on a half-pixel value; it must still land on a whole pixel, with
/// the content edge exactly on `usable.loc`.
#[test]
fn fit_rounds_the_camera_to_a_whole_pixel_even_with_an_odd_height_window() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();

    let surface = map_window(&mut f, id, "a", (800, 601));
    let window = window_by_app_id(&mut f, "a").unwrap();

    fit_and_adopt(&mut f, &window, id, &surface);

    let camera = f.state().camera();
    assert!(
        camera.x.fract() == 0.0 && camera.y.fract() == 0.0,
        "the fit camera must land on a whole pixel, got {camera:?}"
    );

    let usable = f.state().get_usable_area().to_f64();
    let content = content_screen_rect(&mut f, &window);
    assert!(
        (content.loc.x - usable.loc.x).abs() < 1e-6 && (content.loc.y - usable.loc.y).abs() < 1e-6,
        "content edge must land exactly on usable.loc, got {content:?}"
    );
}

const OUTPUT_1_GAP: f64 = 8.0;
const OUTPUT_2_GAP: f64 = 40.0;
const SNAP_GAP: f64 = 20.0;
const BORDER: f64 = 4.0;

/// Two 1920x1080 outputs: `HEADLESS-1` with its own `outer_gap` of 8,
/// `HEADLESS-2` with 40, `[snap]` saying 20 for anything else; every window has
/// a 4 px border. The returned output is the active one, at the canvas origin
/// and zoom 1, while the other is panned far away so a window near the origin
/// is on the active output alone.
fn two_outputs_active_on(n: u8) -> (Fixture, Output) {
    let mut f = Fixture::with_config(config(
        r#"
        focus_placement = "left"

        [snap]
        outer_gap = 20.0

        [decorations]
        border_width = 4

        [[outputs]]
        name = "HEADLESS-1"
        outer_gap = 8.0

        [[outputs]]
        name = "HEADLESS-2"
        outer_gap = 40.0
        "#,
    ));
    let outputs = [f.add_output(1, (1920, 1080)), f.add_output(2, (1920, 1080))];
    f.skip_baseline_check();
    let (active, other) = if n == 1 { (0, 1) } else { (1, 0) };
    crate::state::output_state(&outputs[other]).camera = Point::from((50_000.0, 50_000.0));
    let output = outputs[active].clone();
    f.state().focused_output = Some(output.clone());
    park_at_origin(&mut f);
    (f, output)
}

/// Back to the canvas origin at zoom 1 with nothing in flight: mapping a
/// window can arm a camera flight of its own.
fn park_at_origin(f: &mut Fixture) {
    f.state().with_output_state(|os| {
        os.camera = Point::from((0.0, 0.0));
        os.camera_target = None;
        os.zoom = 1.0;
        os.zoom_target = None;
        os.zoom_animation_anchor = None;
    });
}

fn window_on_canvas(
    f: &mut Fixture,
    id: super::client::ClientId,
    app_id: &str,
    loc: (i32, i32),
    size: (u16, u16),
) -> (Window, wayland_client::protocol::wl_surface::WlSurface) {
    let surface = map_window(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), Point::from(loc), true);
    (window, surface)
}

fn fill_lands_content_at_the_outputs_margin(n: u8, gap: f64) {
    let (mut f, _) = two_outputs_active_on(n);
    let id = f.add_client();
    let (window, surface) = window_on_canvas(&mut f, id, "a", (300, 300), (400, 300));

    f.state().fill_window(&window);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    f.double_roundtrip(id);

    let usable = f.state().get_usable_area().to_f64();
    let content = content_screen_rect(&mut f, &window);
    assert_eq!(
        (content.loc.x, content.loc.y, content.size.w, content.size.h),
        (
            usable.loc.x + gap,
            usable.loc.y + gap,
            usable.size.w - 2.0 * gap,
            usable.size.h - 2.0 * gap
        )
    );
}

/// Fill on the first output stops at that output's own `outer_gap`.
#[test]
fn fill_stops_at_the_first_outputs_outer_gap() {
    fill_lands_content_at_the_outputs_margin(1, OUTPUT_1_GAP);
}

/// Fill on the second output stops at that output's own `outer_gap`, not the
/// first's or `[snap]`'s, with a border outside the margin.
#[test]
fn fill_stops_at_the_second_outputs_outer_gap() {
    fill_lands_content_at_the_outputs_margin(2, OUTPUT_2_GAP);
}

/// Fill stops at the margin of the output showing the window, not the active
/// one's.
#[test]
fn fill_on_a_window_only_the_inactive_output_shows_stops_at_that_outputs_margin() {
    let (mut f, active) = two_outputs_active_on(1);
    let other = f.state().output_by_name("HEADLESS-2").unwrap();
    let id = f.add_client();
    let (window, surface) = window_on_canvas(&mut f, id, "a", (50_300, 50_300), (400, 300));
    assert_eq!(
        f.state().output_for_window(&window).map(|o| o.name()),
        Some(other.name()),
        "precondition: HEADLESS-2 alone shows the window"
    );
    assert_eq!(
        f.state().active_output().map(|o| o.name()),
        Some(active.name())
    );

    f.state().fill_window(&window);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    f.double_roundtrip(id);

    let (camera, zoom) = {
        let os = crate::state::output_state(&other);
        (os.camera, os.zoom)
    };
    let loc = f.state().stage.position_of(&window).unwrap();
    let size = window.geometry().size;
    let usable = f.state().usable_area_on(&other).to_f64();
    assert_eq!(
        (
            (loc.x as f64 - camera.x) * zoom,
            (loc.y as f64 - camera.y) * zoom,
            size.w as f64 * zoom,
            size.h as f64 * zoom
        ),
        (
            usable.loc.x + OUTPUT_2_GAP,
            usable.loc.y + OUTPUT_2_GAP,
            usable.size.w - 2.0 * OUTPUT_2_GAP,
            usable.size.h - 2.0 * OUTPUT_2_GAP
        )
    );
}

fn left_placement_parks_frame_at_the_outputs_inset(n: u8, gap: f64) {
    let (mut f, output) = two_outputs_active_on(n);
    let id = f.add_client();
    let (window, _surface) = window_on_canvas(&mut f, id, "a", (300, 300), (400, 300));

    f.state()
        .navigate_to_window_on(&window, &output, NavZoom::Reset);
    settle(&mut f);

    let usable = f.state().usable_area_on(&output);
    let frame = frame_screen_rect(&mut f, &window);
    assert_eq!(frame.loc.x, usable.loc.x as f64 + gap - BORDER);
}

/// An edge `focus_placement` on the first output parks the frame at that
/// output's `outer_gap` less the border.
#[test]
fn left_placement_parks_at_the_first_outputs_inset() {
    left_placement_parks_frame_at_the_outputs_inset(1, OUTPUT_1_GAP);
}

/// The same on the second output, whose `outer_gap` differs.
#[test]
fn left_placement_parks_at_the_second_outputs_inset() {
    left_placement_parks_frame_at_the_outputs_inset(2, OUTPUT_2_GAP);
}

fn resize_to_snap_stops_at_the_outputs_margin(n: u8, gap: f64) {
    let (mut f, _) = two_outputs_active_on(n);
    let id = f.add_client();
    let (window, surface) = window_on_canvas(&mut f, id, "a", (100, 100), (400, 300));
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&window, serial);

    f.state()
        .execute_action(&Action::ResizeToSnap(Direction::Right));

    let (width, _) = last_configured(&mut f, id, &surface);
    assert_eq!(f64::from(width), 1920.0 - gap - 100.0);
}

/// Resize-to-snap toward the right edge of the first output stops at its margin.
#[test]
fn resize_to_snap_stops_at_the_first_outputs_margin() {
    resize_to_snap_stops_at_the_outputs_margin(1, OUTPUT_1_GAP);
}

/// The same on the second output.
#[test]
fn resize_to_snap_stops_at_the_second_outputs_margin() {
    resize_to_snap_stops_at_the_outputs_margin(2, OUTPUT_2_GAP);
}

fn focus_nearest_reveals_at_the_outputs_margin(n: u8, gap: f64) {
    let (mut f, _) = two_outputs_active_on(n);
    let id = f.add_client();
    // One snap gap between the frames, borders included, makes them a cluster.
    let (a, _) = window_on_canvas(&mut f, id, "a", (1400, 100), (300, 200));
    let (b, _) = window_on_canvas(&mut f, id, "b", (1720, 100), (300, 200));
    park_at_origin(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&a, serial);

    f.state()
        .execute_action(&Action::FocusNearest(Direction::Right));
    settle(&mut f);

    let frame = frame_screen_rect(&mut f, &b);
    let usable = f.state().get_usable_area().to_f64();
    assert_eq!(
        frame.loc.x + frame.size.w,
        usable.loc.x + usable.size.w - (gap - BORDER)
    );
}

/// Revealing a clipped window pans it in to the first output's margin.
#[test]
fn focus_nearest_reveals_at_the_first_outputs_margin() {
    focus_nearest_reveals_at_the_outputs_margin(1, OUTPUT_1_GAP);
}

/// The same on the second output.
#[test]
fn focus_nearest_reveals_at_the_second_outputs_margin() {
    focus_nearest_reveals_at_the_outputs_margin(2, OUTPUT_2_GAP);
}

/// An output with no `[[outputs]]` entry of its own takes `[snap] outer_gap`.
#[test]
fn an_output_without_an_entry_fills_at_the_snap_outer_gap() {
    let mut f = Fixture::with_config(config(
        r#"
        [snap]
        outer_gap = 20.0

        [[outputs]]
        name = "HEADLESS-1"
        outer_gap = 8.0
        "#,
    ));
    let out1 = f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));
    f.skip_baseline_check();
    crate::state::output_state(&out1).camera = Point::from((50_000.0, 50_000.0));
    f.state().focused_output = Some(out2);
    let id = f.add_client();
    let (window, surface) = window_on_canvas(&mut f, id, "a", (300, 300), (400, 300));

    f.state().fill_window(&window);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    f.double_roundtrip(id);

    let usable = f.state().get_usable_area().to_f64();
    let content = content_screen_rect(&mut f, &window);
    assert_eq!(content.loc.x, usable.loc.x + SNAP_GAP);
}
