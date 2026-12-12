//! A window's popups are entered on the outputs whose views show them, wherever
//! they open around the window: above or left of it as well as below or right,
//! past client-side margins, nested, on a pin, moved by a reposition or with
//! their window.

use smithay::output::Output;
use smithay::utils::Point;
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::{ClientId, PopupProps};
use super::zoomed_membership::{outputs, place, view};
use super::{Fixture, config, map_window, window_by_app_id};

/// Two 1920 x 1080 outputs at scale 1, in the order the pass walks them.
fn two_outputs() -> (Fixture, Output, Output, ClientId) {
    let mut f = Fixture::new();
    let first = f.add_output(1, (1920, 1080));
    let second = f.add_output(2, (1920, 1080));
    let id = f.add_client();
    (f, first, second, id)
}

/// `top`'s view shows the canvas above y `seam`, `bottom`'s below it.
fn stacked(f: &mut Fixture, top: &Output, bottom: &Output, seam: f64) {
    view(top, (0.0, seam - 1080.0), 1.0);
    view(bottom, (0.0, seam), 1.0);
    f.state().update_output_from_camera();
}

/// `left`'s view shows the canvas left of x 0, `right`'s right of it.
fn side_by_side(f: &mut Fixture, left: &Output, right: &Output) {
    view(left, (-1920.0, 0.0), 1.0);
    view(right, (0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
}

/// A `size` popup whose top-left lands `at` from its parent's geometry origin:
/// with neither anchor nor gravity, the positioner centres it on that origin.
fn popup_at(size: (i32, i32), at: (i32, i32)) -> PopupProps {
    PopupProps {
        size,
        offset: (at.0 + size.0 / 2, at.1 + size.1 / 2),
        ..Default::default()
    }
}

/// Map a popup on `parent`, a toplevel or a popup, its surface `props.size`
/// from its first buffer.
fn open_popup(f: &mut Fixture, id: ClientId, parent: &WlSurface, props: PopupProps) -> WlSurface {
    let surface = f
        .client(id)
        .create_popup_with(parent, props)
        .surface
        .clone();
    f.client(id).popup(&surface).commit();
    f.roundtrip(id);
    let popup = f.client(id).popup(&surface);
    popup.set_size(props.size.0 as u16, props.size.1 as u16);
    popup.attach_new_buffer();
    popup.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}

fn events(f: &mut Fixture, id: ClientId, surface: &WlSurface) -> Vec<(String, bool)> {
    f.client(id).output_events_of(surface)
}

fn assert_popup_at(f: &mut Fixture, id: ClientId, popup: &WlSurface, at: (i32, i32)) {
    assert_eq!(
        f.client(id).popup(popup).pending_configure.pos,
        at,
        "test setup bug: the popup's place on its parent"
    );
}

/// A menu opening wholly above its window, onto the part of the canvas another
/// output shows, is entered there; the window is not.
#[test]
fn a_popup_above_its_window_is_entered_on_the_output_that_shows_it() {
    let (mut f, top, bottom, id) = two_outputs();
    let parent = map_window(&mut f, id, "app", (400, 300));
    stacked(&mut f, &top, &bottom, 0.0);
    // Canvas y 100..400.
    place(&mut f, "app", (500, 100));

    // Canvas (550, -150)..(750, -50).
    let popup = open_popup(&mut f, id, &parent, popup_at((200, 100), (50, -250)));
    assert_popup_at(&mut f, id, &popup, (50, -250));

    assert_eq!(
        (outputs(&mut f, id, &parent), events(&mut f, id, &popup)),
        (vec![bottom.name()], vec![(top.name(), true)])
    );
}

#[test]
fn a_popup_left_of_its_window_is_entered_on_the_output_that_shows_it() {
    let (mut f, left, right, id) = two_outputs();
    let parent = map_window(&mut f, id, "app", (400, 300));
    side_by_side(&mut f, &left, &right);
    // Canvas x 100..500.
    place(&mut f, "app", (100, 300));

    // Canvas (-250, 350)..(-50, 450).
    let popup = open_popup(&mut f, id, &parent, popup_at((200, 100), (-350, 50)));
    assert_popup_at(&mut f, id, &popup, (-350, 50));

    assert_eq!(
        (outputs(&mut f, id, &parent), events(&mut f, id, &popup)),
        (vec![right.name()], vec![(left.name(), true)])
    );
}

#[test]
fn a_popup_below_right_of_its_window_is_entered_on_the_output_that_shows_it() {
    let (mut f, top, bottom, id) = two_outputs();
    let parent = map_window(&mut f, id, "app", (400, 300));
    stacked(&mut f, &top, &bottom, 0.0);
    // Canvas y -450..-150.
    place(&mut f, "app", (500, -450));

    // Canvas (750, 50)..(950, 150).
    let popup = open_popup(&mut f, id, &parent, popup_at((200, 100), (250, 500)));
    assert_popup_at(&mut f, id, &popup, (250, 500));

    assert_eq!(
        (outputs(&mut f, id, &parent), events(&mut f, id, &popup)),
        (vec![top.name()], vec![(bottom.name(), true)])
    );
}

/// A window drawing its own 20 px shadow: its popups are placed from the
/// window's visible top-left, not its surface's. A menu above it whose bottom
/// 10 px reach into the second output's view is entered on both.
#[test]
fn a_popup_above_a_window_with_client_side_margins_is_entered_where_it_reaches() {
    let (mut f, top, bottom, id) = two_outputs();
    let parent = map_window(&mut f, id, "app", (440, 340));
    f.client(id).window(&parent).set_geometry(20, 20, 400, 300);
    f.client(id).window(&parent).commit();
    f.double_roundtrip(id);
    assert_eq!(
        window_by_app_id(&mut f, "app").unwrap().geometry().loc,
        Point::from((20, 20)),
        "test setup bug: the window carries its shadow margins"
    );
    stacked(&mut f, &top, &bottom, -60.0);
    // Canvas y 100..400, the surface from y 80.
    place(&mut f, "app", (500, 100));

    // Canvas (550, -150)..(750, -50).
    let popup = open_popup(&mut f, id, &parent, popup_at((200, 100), (50, -250)));
    assert_popup_at(&mut f, id, &popup, (50, -250));

    assert_eq!(
        (outputs(&mut f, id, &parent), events(&mut f, id, &popup)),
        (
            vec![bottom.name()],
            vec![(top.name(), true), (bottom.name(), true)]
        )
    );
}

/// A submenu opening above its menu, past the seam the menu stays below, is
/// entered on the other output; the menu stays where it is.
#[test]
fn a_submenu_above_its_menu_is_entered_on_the_output_that_shows_it() {
    let (mut f, top, bottom, id) = two_outputs();
    let parent = map_window(&mut f, id, "app", (400, 300));
    stacked(&mut f, &top, &bottom, 0.0);
    // Canvas y 100..400.
    place(&mut f, "app", (500, 100));
    // Canvas (550, 20)..(750, 120).
    let menu = open_popup(&mut f, id, &parent, popup_at((200, 100), (50, -80)));
    assert_popup_at(&mut f, id, &menu, (50, -80));

    // Canvas (570, -180)..(720, -80).
    let submenu = open_popup(&mut f, id, &menu, popup_at((150, 100), (20, -200)));
    assert_popup_at(&mut f, id, &submenu, (20, -200));

    assert_eq!(
        [events(&mut f, id, &menu), events(&mut f, id, &submenu)],
        [vec![(bottom.name(), true)], vec![(top.name(), true)]]
    );
}

/// A popup inside its window's box changes nothing the window is judged on:
/// it is entered as it maps, and later passes leave it entered.
#[test]
fn a_popup_inside_its_windows_box_is_entered_as_it_maps_and_stays_entered() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let parent = map_window(&mut f, id, "app", (400, 300));
    view(&output, (0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    place(&mut f, "app", (500, 300));

    let popup = open_popup(&mut f, id, &parent, popup_at((100, 50), (50, 50)));
    assert_popup_at(&mut f, id, &popup, (50, 50));
    let entered = vec![(output.name(), true)];
    assert_eq!(events(&mut f, id, &popup), entered);

    // The window and its popup still wholly in view.
    view(&output, (100.0, 100.0), 1.0);
    f.state().update_output_from_camera();
    f.double_roundtrip(id);
    f.double_roundtrip(id);

    assert_eq!(events(&mut f, id, &popup), entered);
}

#[test]
fn a_window_leaving_an_output_takes_its_popup_with_it() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let parent = map_window(&mut f, id, "app", (400, 300));
    view(&output, (0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    place(&mut f, "app", (500, 300));
    // Canvas (550, 150)..(750, 250), above the window.
    let popup = open_popup(&mut f, id, &parent, popup_at((200, 100), (50, -150)));
    assert_popup_at(&mut f, id, &popup, (50, -150));

    place(&mut f, "app", (5000, 300));
    f.double_roundtrip(id);

    assert_eq!(
        events(&mut f, id, &popup),
        [(output.name(), true), (output.name(), false)]
    );
}

/// A pin is judged on screen, where it is drawn at zoom 1 whatever the view's
/// zoom: a menu above it stays entered at 50% and at 200%.
#[test]
fn a_pins_popup_above_it_stays_entered_at_any_zoom() {
    let mut f = Fixture::with_config(config("[zoom]\nmax = 2\n"));
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let parent = map_window(&mut f, id, "pin", (400, 300));
    view(&output, (0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    place(&mut f, "pin", (1400, 400));
    let window = window_by_app_id(&mut f, "pin").unwrap();
    f.state().pin_window(&window).unwrap();
    assert_eq!(
        f.state().stage.pin_of(&window).unwrap().screen_pos,
        Point::from((1400, 400)),
        "test setup bug: the pin site"
    );
    // Screen (1450, 250)..(1650, 350).
    let popup = open_popup(&mut f, id, &parent, popup_at((200, 100), (50, -150)));
    assert_popup_at(&mut f, id, &popup, (50, -150));

    for zoom in [0.5, 2.0] {
        view(&output, (0.0, 0.0), zoom);
        f.state().update_output_from_camera();
        f.double_roundtrip(id);
        assert_eq!(
            events(&mut f, id, &popup),
            [(output.name(), true)],
            "at zoom {zoom}"
        );
    }
}

#[test]
fn a_popup_repositioned_onto_another_outputs_part_of_the_canvas_moves_over_to_it() {
    let (mut f, left, right, id) = two_outputs();
    let parent = map_window(&mut f, id, "app", (400, 300));
    side_by_side(&mut f, &left, &right);
    // Canvas x 100..500.
    place(&mut f, "app", (100, 300));
    // Canvas (150, 350)..(350, 450).
    let popup = open_popup(&mut f, id, &parent, popup_at((200, 100), (50, 50)));
    assert_popup_at(&mut f, id, &popup, (50, 50));

    // Canvas (-250, 350)..(-50, 450).
    f.client(id)
        .reposition_popup(&popup, popup_at((200, 100), (-350, 50)));
    f.roundtrip(id);
    f.client(id).popup(&popup).ack_last_and_commit();
    f.double_roundtrip(id);
    assert_popup_at(&mut f, id, &popup, (-350, 50));

    assert_eq!(
        events(&mut f, id, &popup),
        [
            (right.name(), true),
            (left.name(), true),
            (right.name(), false)
        ]
    );
}

/// Moved onto another output's part of the canvas, a window takes its menu
/// along. Once the menu is destroyed, moving the window back sends it nothing.
#[test]
fn a_popup_moves_across_outputs_with_its_window_and_hears_nothing_once_destroyed() {
    let (mut f, left, right, id) = two_outputs();
    let parent = map_window(&mut f, id, "app", (400, 300));
    side_by_side(&mut f, &left, &right);
    // Canvas x 100..500.
    place(&mut f, "app", (100, 300));
    // Canvas (150, 150)..(350, 250), above the window.
    let popup = open_popup(&mut f, id, &parent, popup_at((200, 100), (50, -150)));
    assert_popup_at(&mut f, id, &popup, (50, -150));

    // Canvas x -1000..-600.
    place(&mut f, "app", (-1000, 300));
    f.double_roundtrip(id);
    let moved = vec![
        (right.name(), true),
        (left.name(), true),
        (right.name(), false),
    ];
    assert_eq!(events(&mut f, id, &popup), moved);

    f.client(id).popup(&popup).destroy();
    f.double_roundtrip(id);
    place(&mut f, "app", (100, 300));
    f.double_roundtrip(id);

    assert_eq!(
        (outputs(&mut f, id, &parent), events(&mut f, id, &popup)),
        (vec![right.name()], moved)
    );
}
