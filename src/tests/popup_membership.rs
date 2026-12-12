//! A window's popups are entered on the outputs whose views show them, wherever
//! they open around the window: above or left of it as well as below or right,
//! past client-side margins, nested, on a pin, moved by a reposition or with
//! their window. Each is told the scale of the output that shows most of it,
//! not its window's.

use smithay::output::Output;
use smithay::utils::Point;
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::{ClientId, PopupProps};
use super::sharp_zoom::{scales, window_sized};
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

/// A scale-1 output whose view shows the canvas left of x 0 and a scale-2 one
/// showing it right of x 0, both 1920 x 1080 logical px; the coarse one is
/// active.
fn coarse_and_fine() -> (Fixture, Output, Output, ClientId) {
    let mut f = Fixture::new();
    let coarse = f.add_output(1, (1920, 1080));
    let fine = f.add_output_scaled(2, (3840, 2160), 2.0);
    let id = f.add_client();
    side_by_side(&mut f, &coarse, &fine);
    (f, coarse, fine, id)
}

/// A `size` popup whose top-left lands `at` from its parent's geometry origin:
/// with neither anchor nor gravity, the positioner centres it on that origin.
pub(super) fn popup_at(size: (i32, i32), at: (i32, i32)) -> PopupProps {
    PopupProps {
        size,
        offset: (at.0 + size.0 / 2, at.1 + size.1 / 2),
        ..Default::default()
    }
}

/// Map a popup on `parent`, a toplevel or a popup, its surface `props.size`
/// from its first buffer. Its scale object is bound before it maps, as by a
/// client that draws its first buffer at the scale it is told.
pub(super) fn open_popup(
    f: &mut Fixture,
    id: ClientId,
    parent: &WlSurface,
    props: PopupProps,
) -> WlSurface {
    open_popover(f, id, parent, props, 0)
}

/// [`open_popup`] drawn with `margin` px of shadow on every side, outside the
/// window geometry the positioner places; no window geometry is set at 0.
fn open_popover(
    f: &mut Fixture,
    id: ClientId,
    parent: &WlSurface,
    props: PopupProps,
    margin: i32,
) -> WlSurface {
    let surface = f
        .client(id)
        .create_popup_with(parent, props)
        .surface
        .clone();
    f.client(id).get_fractional_scale(&surface);
    f.client(id).popup(&surface).commit();
    f.roundtrip(id);
    let popup = f.client(id).popup(&surface);
    let (w, h) = props.size;
    popup.set_size((w + 2 * margin) as u16, (h + 2 * margin) as u16);
    if margin > 0 {
        popup.set_geometry(margin, margin, w, h);
    }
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

/// A window shown by the coarse output opens a menu onto the fine output's
/// part of the canvas: the menu is told 2, the window stays at 1.
#[test]
fn a_menu_on_a_finer_output_than_its_window_is_told_that_outputs_scale() {
    let (mut f, _coarse, _fine, id) = coarse_and_fine();
    // Canvas x -500..-100.
    let window = window_sized(&mut f, id, "app", (-500, 100), (400, 300));
    // Canvas (100, 100)..(400, 300).
    let menu = open_popup(&mut f, id, &window, popup_at((300, 200), (600, 0)));
    assert_popup_at(&mut f, id, &menu, (600, 0));

    assert_eq!(
        [scales(&mut f, id, &window), scales(&mut f, id, &menu)],
        [vec![120], vec![120, 240]]
    );
}

/// The reverse: a window told 2 opens a menu onto the coarse output's part of
/// the canvas, and the menu is told 1, never its window's 2.
#[test]
fn a_menu_on_a_coarser_output_than_its_window_is_told_that_outputs_scale() {
    let (mut f, _coarse, _fine, id) = coarse_and_fine();
    // Canvas x 100..500.
    let window = window_sized(&mut f, id, "app", (100, 100), (400, 300));
    // Canvas (-600, 100)..(-300, 300).
    let menu = open_popup(&mut f, id, &window, popup_at((300, 200), (-700, 0)));
    assert_popup_at(&mut f, id, &menu, (-700, 0));

    assert_eq!(
        [scales(&mut f, id, &window), scales(&mut f, id, &menu)],
        [vec![120, 240], vec![120]]
    );
}

#[test]
fn a_submenu_on_another_output_than_its_menu_is_told_its_own_scale() {
    let (mut f, _coarse, _fine, id) = coarse_and_fine();
    // Canvas x -900..-500.
    let window = window_sized(&mut f, id, "app", (-900, 100), (400, 300));
    // Canvas (-400, 100)..(-100, 300), on the coarse output.
    let menu = open_popup(&mut f, id, &window, popup_at((300, 200), (500, 0)));
    assert_popup_at(&mut f, id, &menu, (500, 0));
    // Canvas (0, 100)..(300, 300), on the fine output.
    let submenu = open_popup(&mut f, id, &menu, popup_at((300, 200), (400, 0)));
    assert_popup_at(&mut f, id, &submenu, (400, 0));

    assert_eq!(
        [
            scales(&mut f, id, &window),
            scales(&mut f, id, &menu),
            scales(&mut f, id, &submenu)
        ],
        [vec![120], vec![120], vec![120, 240]]
    );
}

#[test]
fn a_menu_repositioned_onto_the_finer_output_is_told_its_scale() {
    let (mut f, _coarse, _fine, id) = coarse_and_fine();
    // Canvas x -900..-500.
    let window = window_sized(&mut f, id, "app", (-900, 100), (400, 300));
    // Canvas (-400, 100)..(-100, 300), on the coarse output.
    let menu = open_popup(&mut f, id, &window, popup_at((300, 200), (500, 0)));
    let coarse_log = scales(&mut f, id, &menu);

    // Canvas (100, 100)..(400, 300), on the fine output.
    f.client(id)
        .reposition_popup(&menu, popup_at((300, 200), (1000, 0)));
    f.roundtrip(id);
    f.client(id).popup(&menu).ack_last_and_commit();
    f.double_roundtrip(id);
    assert_popup_at(&mut f, id, &menu, (1000, 0));

    assert_eq!(
        [coarse_log, scales(&mut f, id, &menu)],
        [vec![120], vec![120, 240]]
    );
}

/// Before its first buffer a menu is judged on the rect its configure gave
/// it, so that buffer is drawn at the fine output's scale, not its window's.
#[test]
fn a_popup_before_its_first_buffer_is_told_the_scale_where_its_configure_places_it() {
    let (mut f, _coarse, _fine, id) = coarse_and_fine();
    // Canvas x -500..-100.
    let window = window_sized(&mut f, id, "app", (-500, 100), (400, 300));

    // Configured at canvas (100, 100)..(400, 300).
    let menu = f
        .client(id)
        .create_popup_with(&window, popup_at((300, 200), (600, 0)))
        .surface
        .clone();
    f.client(id).get_fractional_scale(&menu);
    f.client(id).popup(&menu).commit();
    f.double_roundtrip(id);

    assert_eq!(
        [scales(&mut f, id, &window), scales(&mut f, id, &menu)],
        [vec![120], vec![120, 240]]
    );
}

/// A menu that acked its configure but has drawn nothing yet is judged where
/// its configure places it, not at its own offset counted twice (which would
/// put it on the fine output).
#[test]
fn an_acked_menu_without_a_buffer_is_told_the_scale_where_its_configure_places_it() {
    let (mut f, _coarse, _fine, id) = coarse_and_fine();
    // Canvas x -900..-500.
    let window = window_sized(&mut f, id, "app", (-900, 100), (400, 300));
    // Configured at canvas (-400, 100)..(-100, 300), on the coarse output;
    // counting the offset twice gives x 100, on the fine one.
    let menu = f
        .client(id)
        .create_popup_with(&window, popup_at((300, 200), (500, 0)))
        .surface
        .clone();
    f.client(id).get_fractional_scale(&menu);
    f.client(id).popup(&menu).commit();
    f.roundtrip(id);
    f.client(id).popup(&menu).ack_last_and_commit();
    f.double_roundtrip(id);
    f.state().update_output_from_camera();
    f.double_roundtrip(id);

    assert_eq!(scales(&mut f, id, &menu), vec![120]);
}

/// An undrawn submenu is placed from its menu's committed place plus its own
/// configure.
#[test]
fn an_undrawn_submenu_is_told_the_scale_where_its_configure_places_it() {
    let (mut f, _coarse, _fine, id) = coarse_and_fine();
    // Canvas x -900..-500.
    let window = window_sized(&mut f, id, "app", (-900, 100), (400, 300));
    // Canvas (-400, 100)..(-100, 300), on the coarse output.
    let menu = open_popup(&mut f, id, &window, popup_at((300, 200), (500, 0)));

    // Configured at canvas (0, 100)..(300, 300), on the fine output.
    let submenu = f
        .client(id)
        .create_popup_with(&menu, popup_at((300, 200), (400, 0)))
        .surface
        .clone();
    f.client(id).get_fractional_scale(&submenu);
    f.client(id).popup(&submenu).commit();
    f.double_roundtrip(id);

    assert_eq!(
        [scales(&mut f, id, &menu), scales(&mut f, id, &submenu)],
        [vec![120], vec![120, 240]]
    );
}

/// The X bridge sizes a menu by the scale its window is told, so a menu
/// reaching mostly onto the fine output is told its window's 1.
#[test]
fn an_x_bridge_windows_menu_is_told_its_windows_scale() {
    let (mut f, _coarse, _fine, _) = coarse_and_fine();
    let id = f.add_x_bridge_client();
    // Canvas x -500..-100.
    let window = window_sized(&mut f, id, "x11", (-500, 100), (400, 300));
    // Canvas (100, 100)..(400, 300).
    let menu = open_popup(&mut f, id, &window, popup_at((300, 200), (600, 0)));
    assert_popup_at(&mut f, id, &menu, (600, 0));

    assert_eq!(
        [scales(&mut f, id, &window), scales(&mut f, id, &menu)],
        [vec![120], vec![120]]
    );
}

/// A popover's shadow reaches 10 px across the seam left of it, though the
/// window geometry the positioner places starts right of the seam: its
/// surface is entered on both outputs.
#[test]
fn a_popovers_shadow_reaching_across_a_seam_is_entered_on_both_outputs() {
    let (mut f, left, right, id) = two_outputs();
    let parent = map_window(&mut f, id, "app", (400, 300));
    side_by_side(&mut f, &left, &right);
    // Canvas x 100..500.
    place(&mut f, "app", (100, 300));
    // Geometry at canvas (10, 350)..(210, 450); the surface 20 px past it.
    let popover = open_popover(&mut f, id, &parent, popup_at((200, 100), (-90, 50)), 20);
    assert_popup_at(&mut f, id, &popover, (-90, 50));

    let mut both = vec![left.name(), right.name()];
    both.sort();
    assert_eq!(outputs(&mut f, id, &popover), both);
}

/// A popover's geometry sits mostly on the fine output, left of x 0, and its
/// shadow keeps the surface mostly there too: told 2.
#[test]
fn a_popover_is_told_the_scale_of_the_output_showing_most_of_its_surface() {
    let (mut f, coarse, fine, id) = coarse_and_fine();
    side_by_side(&mut f, &fine, &coarse);
    // Canvas x 500..900, on the coarse output.
    let window = window_sized(&mut f, id, "app", (500, 100), (400, 300));
    // Geometry at canvas x -140..120; the surface, 20 px past it, at
    // x -160..140: 160 px on the fine output, 140 on the coarse one.
    let popover = open_popover(&mut f, id, &window, popup_at((260, 160), (-640, 0)), 20);
    assert_popup_at(&mut f, id, &popover, (-640, 0));

    assert_eq!(
        [scales(&mut f, id, &window), scales(&mut f, id, &popover)],
        [vec![120], vec![120, 240]]
    );
}

/// A toolkit hiding a popover destroys its role and keeps the surface: the
/// surface leaves the output it was entered on.
#[test]
fn a_popup_whose_role_is_destroyed_leaves_its_output_while_its_surface_lives() {
    let (mut f, left, right, id) = two_outputs();
    let parent = map_window(&mut f, id, "app", (400, 300));
    side_by_side(&mut f, &left, &right);
    // Canvas x 100..500.
    place(&mut f, "app", (100, 300));
    let popup = open_popup(&mut f, id, &parent, popup_at((200, 100), (50, 50)));

    f.client(id).drop_popup_role(&popup);
    f.double_roundtrip(id);

    assert_eq!(
        events(&mut f, id, &popup),
        [(right.name(), true), (right.name(), false)]
    );
}
