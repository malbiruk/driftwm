//! Window output membership follows what each output's view shows: zoomed out,
//! the view enters windows past the rect its logical size covers; magnified,
//! it leaves those past its own edge. A window's scale goes to the output that
//! draws most of it in screen pixels, and a pin is judged on screen, where it
//! is drawn.

use smithay::output::Output;
use smithay::utils::Point;
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::{ClientId, PopupProps};
use super::{Fixture, config, map_popup_with, map_window, settle, window_by_app_id};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response};
use crate::state::output_state;

/// Put `output`'s view at `camera` and `zoom` with nothing in flight. The
/// membership pass reads the view synced by `update_output_from_camera`.
pub(super) fn view(output: &Output, camera: (f64, f64), zoom: f64) {
    let mut os = output_state(output);
    os.camera = Point::from(camera);
    os.camera_target = None;
    os.zoom = zoom;
    os.zoom_target = None;
    os.zoom_animation_anchor = None;
}

pub(super) fn place(f: &mut Fixture, app_id: &str, at: (i32, i32)) {
    let window = window_by_app_id(f, app_id).unwrap();
    f.state().map_window(window, at, false);
}

fn events(f: &mut Fixture, id: ClientId, surface: &WlSurface) -> Vec<(String, bool)> {
    f.client(id).output_events_of(surface)
}

pub(super) fn outputs(f: &mut Fixture, id: ClientId, surface: &WlSurface) -> Vec<String> {
    let mut names = f.client(id).outputs_of(surface);
    names.sort();
    names
}

/// At 100% each view is the output's logical size from its camera. On two
/// outputs side by side, a window across the seam is entered on both and told
/// the scale of the one holding more of it.
#[test]
fn at_full_zoom_a_window_across_two_outputs_enters_both_and_takes_the_scale_of_the_larger_share() {
    let mut f = Fixture::new();
    let coarse = f.add_output_scaled(1, (1920, 1080), 1.0);
    // 1440 x 900 logical, from x = 1920 on: flush with the coarse output.
    let fine = f.add_output_scaled(2, (2880, 1800), 2.0);
    view(&coarse, (0.0, 0.0), 1.0);
    view(&fine, (1920.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    let id = f.add_client();
    let left = map_window(&mut f, id, "left", (400, 300));
    let right = map_window(&mut f, id, "right", (400, 300));

    // 220 px of it on the coarse output, 180 on the fine one.
    place(&mut f, "left", (1700, 100));
    // 120 px of it on the coarse output, 280 on the fine one.
    place(&mut f, "right", (1800, 500));
    f.double_roundtrip(id);
    f.client(id).get_fractional_scale(&left);
    f.client(id).get_fractional_scale(&right);
    f.double_roundtrip(id);

    let both = vec![coarse.name(), fine.name()];
    assert_eq!(
        [outputs(&mut f, id, &left), outputs(&mut f, id, &right)],
        [both.clone(), both]
    );
    assert_eq!(
        [
            f.client(id).preferred_scales_for(&left),
            f.client(id).preferred_scales_for(&right)
        ],
        [vec![120], vec![240]]
    );
}

/// Zoomed out to 50%, the view shows twice the canvas its logical size
/// covers. A window in that far part is entered, and told the scale of the
/// output showing it.
#[test]
fn a_window_in_the_far_part_of_a_zoomed_out_view_is_entered_and_told_its_scale() {
    let mut f = Fixture::new();
    let coarse = f.add_output_scaled(1, (1920, 1080), 1.0);
    // 1440 x 900 logical.
    let fine = f.add_output_scaled(2, (2880, 1800), 2.0);
    view(&coarse, (0.0, 0.0), 1.0);
    view(&fine, (100_000.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    let id = f.add_client();
    let surface = map_window(&mut f, id, "app", (400, 300));
    f.client(id).get_fractional_scale(&surface);
    f.double_roundtrip(id);
    assert_eq!(
        (
            events(&mut f, id, &surface),
            f.client(id).preferred_scales_for(&surface)
        ),
        (vec![(coarse.name(), true)], vec![120]),
        "test setup bug: the window opens on the coarse output alone"
    );

    // 2000..2400 x 1200..1500: past the coarse output's right edge, and past
    // the 1440 x 900 the fine output's logical size covers, inside the
    // 2880 x 1800 its view shows at 50%.
    place(&mut f, "app", (2000, 1200));
    view(&fine, (0.0, 0.0), 0.5);
    f.state().update_output_from_camera();
    f.double_roundtrip(id);

    assert_eq!(
        events(&mut f, id, &surface),
        [
            (coarse.name(), true),
            (fine.name(), true),
            (coarse.name(), false)
        ]
    );
    assert_eq!(f.client(id).preferred_scales_for(&surface), [120, 240]);
}

/// Magnified to 200%, the view shows a quarter of the canvas its logical size
/// covers. A window past the view's edge but inside that rect is left; one in
/// view stays entered.
#[test]
fn a_window_past_the_edge_of_a_magnified_view_is_left() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 2\n"));
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let near = map_window(&mut f, id, "near", (400, 300));
    let away = map_window(&mut f, id, "away", (400, 300));
    place(&mut f, "near", (100, 100));
    // 1200..1600 x 600..900: inside the 1920 x 1080 the logical size covers,
    // past the 960 x 540 the view shows at 200%.
    place(&mut f, "away", (1200, 600));
    view(&output, (0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    f.double_roundtrip(id);
    let entered = vec![(output.name(), true)];
    assert_eq!(
        [events(&mut f, id, &near), events(&mut f, id, &away)],
        [entered.clone(), entered.clone()],
        "test setup bug: both windows are in view at 100%"
    );

    view(&output, (0.0, 0.0), 2.0);
    f.state().update_output_from_camera();
    f.double_roundtrip(id);

    assert_eq!(events(&mut f, id, &near), entered);
    assert_eq!(
        events(&mut f, id, &away),
        [(output.name(), true), (output.name(), false)]
    );
}

/// One output zoomed out to an overview shows the whole window as a
/// thumbnail; the other shows 60% of it at full size, far more screen pixels.
/// The window is told the second one's scale, though the overview's is the
/// sharper.
#[test]
fn an_overview_does_not_win_a_window_from_the_output_showing_most_of_it_at_full_size() {
    let mut f = Fixture::new();
    let coarse = f.add_output_scaled(1, (1920, 1080), 1.0);
    // 1440 x 900 logical.
    let fine = f.add_output_scaled(2, (2880, 1800), 2.0);
    view(&coarse, (100_000.0, 0.0), 1.0);
    view(&fine, (0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    f.state().focused_output = Some(fine.clone());
    let id = f.add_client();
    let surface = map_window(&mut f, id, "app", (1000, 500));
    place(&mut f, "app", (0, 0));
    f.client(id).get_fractional_scale(&surface);
    f.double_roundtrip(id);
    assert_eq!(
        (
            events(&mut f, id, &surface),
            f.client(id).preferred_scales_for(&surface)
        ),
        (vec![(fine.name(), true)], vec![240]),
        "test setup bug: the window opens on the fine output alone"
    );

    // The fine output's view at 25% holds the whole window, 1000 x 500 canvas
    // px drawn as 250 x 125. The coarse output's at 100% holds x 400..1000 of
    // it: 600 x 500.
    view(&fine, (-100.0, -100.0), 0.25);
    view(&coarse, (400.0, -100.0), 1.0);
    f.state().update_output_from_camera();
    f.double_roundtrip(id);

    assert_eq!(
        events(&mut f, id, &surface),
        [(fine.name(), true), (coarse.name(), true)]
    );
    assert_eq!(f.client(id).preferred_scales_for(&surface), [240, 120]);
}

/// A pin is drawn at its screen site at zoom 1 whatever the view's zoom.
/// Wholly on its output, it stays entered at 50% and at 200%, and so does a
/// popup in its right-hand part, which the view's canvas rect at 200% would
/// cut off.
#[test]
fn a_pin_on_its_output_stays_entered_with_its_popup_at_any_zoom() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 2\n"));
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let parent = map_window(&mut f, id, "pin", (400, 300));
    view(&output, (0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    place(&mut f, "pin", (1400, 100));
    let window = window_by_app_id(&mut f, "pin").unwrap();
    f.state().pin_window(&window).unwrap();
    assert_eq!(
        f.state().stage.pin_of(&window).unwrap().screen_pos,
        Point::from((1400, 100)),
        "test setup bug: the pin site"
    );

    // At 200% the pin sits at canvas x 700 and the 960 px wide view ends 260
    // px into it, short of the popup.
    let popup = map_popup_with(
        &mut f,
        id,
        &parent,
        PopupProps {
            size: (50, 50),
            offset: (325, 125),
            ..Default::default()
        },
    );
    assert_eq!(
        f.client(id).popup(&popup).pending_configure.pos,
        (300, 100),
        "test setup bug: the popup's place in the window"
    );

    let entered = vec![(output.name(), true)];
    for zoom in [0.5, 2.0] {
        view(&output, (0.0, 0.0), zoom);
        f.state().update_output_from_camera();
        f.double_roundtrip(id);
        assert_eq!(
            [events(&mut f, id, &parent), events(&mut f, id, &popup)],
            [entered.clone(), entered.clone()],
            "at zoom {zoom}"
        );
    }

    f.client(id).popup(&popup).destroy();
    f.double_roundtrip(id);
}

/// A user's zoom out, flown to its landing with no hand sync of the view:
/// the window in the far part of the output's view is entered, and the client
/// is told that output's scale, not the active output's guess.
#[test]
fn msg_zoom_out_enters_a_window_in_the_far_part_of_the_view_and_tells_it_the_scale() {
    let mut f = Fixture::new();
    let coarse = f.add_output_scaled(1, (1920, 1080), 1.0);
    // 1440 x 900 logical.
    let fine = f.add_output_scaled(2, (2880, 1800), 2.0);
    view(&coarse, (100_000.0, 0.0), 1.0);
    view(&fine, (0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    f.state().focused_output = Some(coarse.clone());
    let id = f.add_client();
    let surface = map_window(&mut f, id, "app", (400, 300));
    // Past the 1440 x 900 the fine view shows at 100%, inside what it shows
    // at 50%.
    place(&mut f, "app", (1500, 900));
    f.client(id).get_fractional_scale(&surface);
    f.double_roundtrip(id);
    assert_eq!(
        (
            events(&mut f, id, &surface),
            f.client(id).preferred_scales_for(&surface)
        ),
        (
            vec![(coarse.name(), true), (coarse.name(), false)],
            vec![120]
        ),
        "test setup bug: opened in view, then placed out of every view, with the \
         active output's scale as its guess"
    );

    f.state().focused_output = Some(fine.clone());
    view(&fine, (0.0, 0.0), 1.0);
    assert_eq!(
        dispatch(Request::Zoom(Some(0.5)), f.state()),
        Ok(Response::Zoom(0.5)),
        "test setup bug: the zoom is accepted as asked"
    );
    assert_eq!(
        f.state().zoom_target(),
        Some(0.5),
        "test setup bug: the zoom is a flight to 50%, not yet landed"
    );
    settle(&mut f);
    f.double_roundtrip(id);

    assert_eq!(output_state(&fine).zoom, 0.5, "test setup bug: it landed");
    assert_eq!(
        events(&mut f, id, &surface),
        [
            (coarse.name(), true),
            (coarse.name(), false),
            (fine.name(), true)
        ]
    );
    assert_eq!(f.client(id).preferred_scales_for(&surface), [120, 240]);
}

/// The camera stays where it is and only the zoom changes: the view alone
/// shows more canvas, and the window out of view at 100% is entered.
#[test]
fn zooming_out_without_moving_the_camera_enters_a_window_that_was_out_of_view() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    view(&output, (0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    let id = f.add_client();
    let surface = map_window(&mut f, id, "app", (400, 300));
    place(&mut f, "app", (2000, 1200));
    f.double_roundtrip(id);
    assert_eq!(
        events(&mut f, id, &surface),
        [(output.name(), true), (output.name(), false)],
        "test setup bug: opened in view, then placed out of it at 100%"
    );

    view(&output, (0.0, 0.0), 0.5);
    f.state().update_output_from_camera();
    f.double_roundtrip(id);

    assert_eq!(
        events(&mut f, id, &surface),
        [
            (output.name(), true),
            (output.name(), false),
            (output.name(), true)
        ]
    );
}

/// Equal screen-pixel weight goes to the larger output scale, whichever
/// output registered first. The coarse output shows the whole 400 x 300 window
/// at 100% (120000 px); the fine one, at 200%, a quarter of it (30000 x 4).
#[test]
fn equal_screen_pixels_at_different_zooms_go_to_the_larger_scale() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 2\n"));
    // 1440 x 900 logical.
    let fine = f.add_output_scaled(1, (2880, 1800), 2.0);
    let coarse = f.add_output_scaled(2, (1920, 1080), 1.0);
    view(&coarse, (0.0, 0.0), 1.0);
    view(&fine, (100_000.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    f.state().focused_output = Some(coarse.clone());
    let id = f.add_client();
    let surface = map_window(&mut f, id, "app", (400, 300));
    place(&mut f, "app", (100, 100));
    f.client(id).get_fractional_scale(&surface);
    f.double_roundtrip(id);
    assert_eq!(
        (
            events(&mut f, id, &surface),
            f.client(id).preferred_scales_for(&surface)
        ),
        (vec![(coarse.name(), true)], vec![120]),
        "test setup bug: the window opens on the coarse output alone"
    );

    // The fine view's top-left corner on the window's centre.
    view(&fine, (300.0, 250.0), 2.0);
    f.state().update_output_from_camera();
    f.double_roundtrip(id);

    assert_eq!(
        events(&mut f, id, &surface),
        [(coarse.name(), true), (fine.name(), true)]
    );
    assert_eq!(f.client(id).preferred_scales_for(&surface), [120, 240]);
}

/// Magnified until no view shows it, the window is left on its output and
/// keeps the scale it had: no output is left to tell it one for.
#[test]
fn a_window_magnified_out_of_the_only_view_is_left_and_keeps_its_scale() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 2\n"));
    let output = f.add_output_scaled(1, (2880, 1800), 1.5);
    view(&output, (0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    let id = f.add_client();
    let surface = map_window(&mut f, id, "app", (400, 300));
    // The 1920 x 1200 logical view shows it at 100%, the 960 x 600 one does not.
    place(&mut f, "app", (1200, 700));
    f.client(id).get_fractional_scale(&surface);
    f.double_roundtrip(id);
    assert_eq!(
        (
            events(&mut f, id, &surface),
            f.client(id).preferred_scales_for(&surface)
        ),
        (vec![(output.name(), true)], vec![180]),
        "test setup bug: shown at 100%"
    );

    view(&output, (0.0, 0.0), 2.0);
    f.state().update_output_from_camera();
    f.double_roundtrip(id);

    assert_eq!(
        events(&mut f, id, &surface),
        [(output.name(), true), (output.name(), false)]
    );
    assert_eq!(f.client(id).preferred_scales_for(&surface), [180]);
}

/// The surfaces of a window are entered where the window is: a subsurface in
/// the far part of a zoomed-out view comes with it.
#[test]
fn a_subsurface_of_a_window_in_the_far_part_of_a_zoomed_out_view_is_entered_too() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    view(&output, (0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    let id = f.add_client();
    let parent = map_window(&mut f, id, "app", (400, 300));
    let sub = f
        .client(id)
        .create_subsurface(&parent, (50, 50), (100, 100));
    place(&mut f, "app", (2000, 1200));
    f.double_roundtrip(id);
    let opened_then_left = vec![(output.name(), true), (output.name(), false)];
    assert_eq!(
        events(&mut f, id, &parent),
        opened_then_left,
        "test setup bug: opened in view, then placed out of it at 100%"
    );

    view(&output, (0.0, 0.0), 0.5);
    f.state().update_output_from_camera();
    f.double_roundtrip(id);

    // The subsurface was born after the window's first enter, so it hears
    // only this one.
    let mut reentered = opened_then_left;
    reentered.push((output.name(), true));
    assert_eq!(
        [events(&mut f, id, &parent), events(&mut f, id, &sub)],
        [reentered, vec![(output.name(), true)]]
    );
}

/// A pin belongs to its home output alone, though a second output's view
/// covers the canvas point its site maps to.
#[test]
fn a_pin_is_not_entered_on_a_second_output_whose_view_covers_its_canvas_point() {
    let mut f = Fixture::new();
    let home = f.add_output(1, (1920, 1080));
    let other = f.add_output(2, (1920, 1080));
    view(&home, (0.0, 0.0), 1.0);
    view(&other, (100_000.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    f.state().focused_output = Some(home.clone());
    let id = f.add_client();
    let surface = map_window(&mut f, id, "pin", (400, 300));
    place(&mut f, "pin", (500, 300));
    let window = window_by_app_id(&mut f, "pin").unwrap();
    f.state().pin_window(&window).unwrap();
    assert_eq!(
        f.state().stage.pin_of(&window).unwrap().output,
        home.name(),
        "test setup bug: pinned to the first output"
    );
    f.double_roundtrip(id);
    assert_eq!(
        events(&mut f, id, &surface),
        [(home.name(), true)],
        "test setup bug: the pin opens on its home output alone"
    );

    view(&other, (0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    f.double_roundtrip(id);

    assert_eq!(events(&mut f, id, &surface), [(home.name(), true)]);
}

/// Entering and leaving fullscreen on an output zoomed out beforehand: the
/// window is entered once and never left and re-entered on the way.
#[test]
fn fullscreen_on_a_zoomed_out_output_keeps_its_one_enter_across_entry_and_exit() {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let output = f.add_output(1, (1920, 1080));
    view(&output, (0.0, 0.0), 0.5);
    f.state().update_output_from_camera();
    let id = f.add_client();
    let surface = map_window(&mut f, id, "app", (400, 300));
    // Past the 1920 x 1080 the output's logical size covers: only the zoomed
    // out view shows it.
    place(&mut f, "app", (2000, 1200));
    f.double_roundtrip(id);
    assert_eq!(
        events(&mut f, id, &surface),
        [(output.name(), true)],
        "test setup bug: shown by the zoomed out view"
    );

    let window = window_by_app_id(&mut f, "app").unwrap();
    f.state().enter_fullscreen(&window, Some(output.clone()));
    f.double_roundtrip(id);
    assert!(
        f.state().is_fullscreen(),
        "test setup bug: the window is fullscreen"
    );
    f.state().exit_fullscreen_on(&output);
    f.double_roundtrip(id);

    assert!(
        !f.state().is_fullscreen(),
        "test setup bug: the window left fullscreen"
    );
    assert_eq!(events(&mut f, id, &surface), [(output.name(), true)]);
}
