//! `window_placement = "auto"`: which element a new window docks beside, and when
//! it opens alone at its place or on top of the group there.
//! Unless a scenario says otherwise it runs at zoom 1 with the camera at the canvas
//! origin, so a 1920×1080 output puts the viewport center at canvas (960, 540) and
//! canvas coordinates read straight off the screen.

use driftwm::config::{Action, BTN_LEFT};
use driftwm::layout::cluster::adjacent_side;
use smithay::desktop::Window;
use smithay::utils::{Point, SERIAL_COUNTER, Size};

use crate::state::{MapPending, StageWindow, SuspendedId};

use super::input_backend::{FakeDevice, click};
use super::relaunch::{begin_window, client_close, finish_window};
use super::{
    Fixture, config, keyboard_focus, map_window, park_view, server_surface, settle,
    window_by_app_id, window_position,
};

fn origin_view(f: &mut Fixture) {
    park_view(f, Point::from((0.0, 0.0)), 1.0);
}

/// Open the 200×200 window whose place the scenarios ask about: with nothing in the
/// way it covers x 860 to 1060 and y 440 to 640.
fn open_placing(f: &mut Fixture) -> Window {
    let id = f.add_client();
    map_window(f, id, "placing", (200, 200));
    window_by_app_id(f, "placing").unwrap()
}

/// Whether `placing` is docked gap-adjacent to `other` without overlapping it.
fn docks_against(f: &mut Fixture, placing: &Window, other: &StageWindow) -> bool {
    let new = f
        .state()
        .visual_frame_rect(&StageWindow::Client(placing.clone()))
        .unwrap();
    let other = f.state().visual_frame_rect(other).unwrap();
    let gap = f.state().config.snap_gap;
    adjacent_side(&new, &other, gap).is_some() && !new.overlaps(&other)
}

/// A stand-in — the element a restored session leaves on screen before its app
/// is relaunched.
fn stand_in(f: &mut Fixture, id: u64, pos: (i32, i32), size: (i32, i32)) -> SuspendedId {
    f.state()
        .insert_suspended_for_test(id, pos, Size::from(size), "s", "S")
}

fn element(f: &mut Fixture, sid: SuspendedId) -> StageWindow {
    StageWindow::Suspended(f.state().find_suspended(sid).unwrap())
}

/// Restore-shaped: stand-ins are on screen and nothing holds focus. The new
/// window joins the cluster at its place.
#[test]
fn elements_at_the_place_anchor_a_new_window_with_no_focus() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);

    let near = stand_in(&mut f, 1, (640, 440), (200, 200));
    let far = stand_in(&mut f, 2, (1080, 680), (200, 200));

    let placing = open_placing(&mut f);
    let near_elem = element(&mut f, near);
    let far_elem = element(&mut f, far);
    assert!(
        docks_against(&mut f, &placing, &near_elem),
        "the new window docks against the element nearest the middle of its place"
    );
    assert!(
        !docks_against(&mut f, &placing, &far_elem),
        "and not against the farther one"
    );

    f.state().dismiss_suspended(near);
    f.state().dismiss_suspended(far);
}

/// The window being placed is already on the stage at the viewport center, so
/// it out-scores every real candidate by distance. Anchoring it against itself
/// finds no slot, and it would open on top of what is there.
#[test]
fn the_window_being_placed_is_never_its_own_anchor() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);
    // Off to the side of the middle, unlike the window being placed.
    let side = stand_in(&mut f, 1, (640, 440), (200, 200));
    let id = f.add_client();
    let surface = begin_window(&mut f, id, "placing");
    let placing = window_by_app_id(&mut f, "placing").unwrap();
    assert_eq!(
        window_position(&mut f, &placing),
        (960, 540).into(),
        "precondition: it waits in the middle of the view"
    );

    finish_window(&mut f, id, &surface, (200, 200));

    let side_elem = element(&mut f, side);
    assert!(
        docks_against(&mut f, &placing, &side_elem),
        "the new window docks against the other element, not the spot it already occupies"
    );

    f.state().dismiss_suspended(side);
}

/// A window rule with `size` re-defers a fresh toplevel's positioning by a
/// client roundtrip, leaving it parked on the viewport-center seed with real,
/// fully-visible geometry — a rect it is about to leave, at distance 0 from the
/// center. Two apps launched together must not dock against that phantom.
#[test]
fn a_window_still_awaiting_placement_is_never_an_anchor() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "seeded", (200, 200));
    let seeded = window_by_app_id(&mut f, "seeded").unwrap();
    origin_view(&mut f);

    // Exactly where `new_toplevel` seeds a toplevel, and still awaiting the
    // commit that will move it to its real spot.
    f.state()
        .map_window(StageWindow::Client(seeded.clone()), (960, 540), true);
    f.state()
        .map_pending
        .insert(server_surface(&seeded), MapPending::default());

    let side = stand_in(&mut f, 1, (640, 440), (200, 200));
    let placing = open_placing(&mut f);
    let side_elem = element(&mut f, side);
    assert!(
        docks_against(&mut f, &placing, &side_elem),
        "the placed element takes the anchor, not the unplaced window over the viewport center"
    );

    f.state().dismiss_suspended(side);
}

/// A bookmark jump leaves the focused window far off screen. Focus never
/// changed, but the new window opens where the view is.
#[test]
fn an_off_screen_anchor_hands_off_to_the_element_at_the_place() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "away", (400, 300));
    let away = window_by_app_id(&mut f, "away").unwrap();
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(away.clone()), (6000, 6000), true);
    assert_eq!(
        f.state().focused_anchor_element(),
        Some(StageWindow::Client(away)),
        "precondition: the off-screen window is the one holding focus"
    );

    let sid = stand_in(&mut f, 1, (640, 440), (200, 200));
    let placing = open_placing(&mut f);
    let near = element(&mut f, sid);
    assert!(
        docks_against(&mut f, &placing, &near),
        "the new window docks against the element on screen"
    );

    f.state().dismiss_suspended(sid);
}

/// Proximity is measured to the nearest point of an element, not its center: a
/// large element the viewport center sits inside beats a small one off to the
/// side whose center is nearer.
#[test]
fn an_element_under_the_viewport_center_beats_a_nearer_center_off_to_the_side() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);

    // Spans the viewport center, but its own center is ~649px away.
    let under = stand_in(&mut f, 1, (900, 500), (1200, 800));
    // Sits clear of the center, but its center is only ~233px away.
    let beside = stand_in(&mut f, 2, (1080, 330), (100, 100));

    let placing = open_placing(&mut f);
    let under_elem = element(&mut f, under);
    let beside_elem = element(&mut f, beside);
    assert!(
        docks_against(&mut f, &placing, &under_elem),
        "the element the viewport center falls inside is the nearest one"
    );
    assert!(
        !docks_against(&mut f, &placing, &beside_elem),
        "not the one whose center happens to be closer"
    );

    f.state().dismiss_suspended(under);
    f.state().dismiss_suspended(beside);
}

/// Two overlapping windows both contain the viewport center, so proximity
/// can't separate them. The one on top, what the user is actually looking at,
/// anchors the placement.
#[test]
fn the_top_most_of_two_overlapping_elements_anchors_the_placement() {
    for [below, top] in [["left", "right"], ["right", "left"]] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        let [below, on_top] = [below, top].map(|app_id| {
            map_window(&mut f, id, app_id, (900, 200));
            let window = StageWindow::Client(window_by_app_id(&mut f, app_id).unwrap());
            let x = if app_id == "left" { 160 } else { 860 };
            f.state().map_window(window.clone(), (x, 440), true);
            window
        });
        origin_view(&mut f);
        f.state()
            .set_window_focus(None, SERIAL_COUNTER.next_serial());

        let placing = open_placing(&mut f);

        assert!(docks_against(&mut f, &placing, &on_top), "{top} on top");
        assert!(!docks_against(&mut f, &placing, &below), "{top} on top");
    }
}

/// Visibility is judged on the output the window opens on: an element within
/// reach of its place, but on screen elsewhere only, is not at the place.
#[test]
fn an_element_visible_only_on_another_output_is_not_an_anchor() {
    let mut f = Fixture::with_config(config("focus_placement = \"right\"\n"));
    f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));
    // The first output is the active one; park the second's camera to its right.
    origin_view(&mut f);
    {
        let mut os = crate::state::output_state(&out2);
        os.zoom = 1.0;
        os.camera = Point::from((1920.0, 0.0));
    }

    let sid = stand_in(&mut f, 1, (1930, 440), (200, 200));
    let elem = element(&mut f, sid);
    assert!(
        f.state().window_visible_at_least_on(&elem, &out2, 1.0),
        "the stand-in is fully on screen — on the other output"
    );

    let placing = open_placing(&mut f);
    assert_eq!(
        window_position(&mut f, &placing),
        (1708, 440).into(),
        "an element on another output does not anchor a window placed on this one"
    );

    f.state().dismiss_suspended(sid);
}

/// Widgets, screen-pinned windows, and fullscreen windows are not canvas
/// windows: none of them anchors a placement, even sitting under the viewport
/// center, so the eligible element off to the side wins.
#[test]
fn widget_pinned_and_fullscreen_elements_are_never_anchors() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "widget"
widget = true

[[window_rules]]
app_id = "pinned"
pinned_to_screen = true
"#,
    ));
    f.add_output(1, (1920, 1080));
    let out2 = f.add_output(2, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "widget", (200, 200));
    map_window(&mut f, id, "pinned", (200, 200));
    map_window(&mut f, id, "fs", (400, 300));
    let widget = window_by_app_id(&mut f, "widget").unwrap();
    let pinned = window_by_app_id(&mut f, "pinned").unwrap();
    let fs = window_by_app_id(&mut f, "fs").unwrap();

    // On the other output, whose view overlaps this one.
    crate::state::output_state(&out2).camera = Point::from((500.0, 0.0));
    f.state().enter_fullscreen(&fs, Some(out2));
    assert!(f.state().is_window_fullscreen(&fs));
    assert!(f.state().is_pinned(&pinned));
    origin_view(&mut f);
    f.state()
        .map_window(StageWindow::Client(widget.clone()), (860, 440), true);
    let eligible = stand_in(&mut f, 1, (640, 440), (200, 200));

    let placing = open_placing(&mut f);
    let eligible_elem = element(&mut f, eligible);
    assert!(
        docks_against(&mut f, &placing, &eligible_elem),
        "the new window docks against the canvas element, not the widget over the center"
    );

    f.state().dismiss_suspended(eligible);
}

/// The focused window at the place anchors the placement itself, docked on the
/// edge facing the viewport center.
#[test]
fn a_visible_focused_anchor_keeps_the_new_window_beside_itself() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "anchor", (440, 200));
    origin_view(&mut f);

    let placing = open_placing(&mut f);

    // CSD, so frame == content: the anchor spans x[440,840], y[200,500]. The
    // viewport center (960, 540) lies to its right, so the newcomer takes that
    // edge across the 12px snap gap (x = 840 + 12), centered on the anchor's
    // 300px height (y = 350 - 200/2).
    assert_eq!(window_position(&mut f, &placing), (852, 250).into());
}

/// Where a 400×300 window lies that is centered in the view.
const MIDDLE: (i32, i32) = (760, 390);

/// Map a 400×300 window on a client of its own and put it at `at`.
fn window_at(f: &mut Fixture, app_id: &str, at: (i32, i32)) -> Window {
    let id = f.add_client();
    map_window(f, id, app_id, (400, 300));
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), at, true);
    window
}

/// Focus `window`, with the view at rest at `camera` and `zoom`.
fn work_in(f: &mut Fixture, window: &Window, camera: (f64, f64), zoom: f64) {
    f.state()
        .raise_and_focus(window, SERIAL_COUNTER.next_serial());
    park_view(f, Point::from(camera), zoom);
}

fn click_on_the_empty_canvas(f: &mut Fixture) {
    park_view(f, Point::from((0.0, 0.0)), 1.0);
    click(
        f,
        &FakeDevice::mouse(),
        Point::from((100.0, 1000.0)),
        BTN_LEFT,
    );
}

/// Open a 400×300 window and report where it lands.
fn opened_at(f: &mut Fixture, app_id: &str) -> (i32, i32) {
    let id = f.add_client();
    map_window(f, id, app_id, (400, 300));
    let window = window_by_app_id(f, app_id).unwrap();
    window_position(f, &window).into()
}

/// Open 400×300 windows that all appeared before any had a size.
fn opened_together<const N: usize>(f: &mut Fixture) -> [(i32, i32); N] {
    std::array::from_fn(|i| {
        let app_id = format!("window {i}");
        let id = f.add_client();
        let surface = begin_window(f, id, &app_id);
        (app_id, id, surface)
    })
    .map(|(app_id, id, surface)| {
        finish_window(f, id, &surface, (400, 300));
        let window = window_by_app_id(f, &app_id).unwrap();
        window_position(f, &window).into()
    })
}

/// Whether a drag of `app_id`'s window with its group moves that window alone.
fn in_no_group(f: &mut Fixture, app_id: &str) -> bool {
    let window = StageWindow::Client(window_by_app_id(f, app_id).unwrap());
    let at = f.state().stage.position_of(&window).unwrap();
    f.state().cluster_snapshot_for_drag(&window, at).is_empty()
}

/// The view goes to where the window went, or stays if the window takes no
/// focus.
#[test]
fn after_a_click_on_the_empty_canvas_a_window_in_the_middle_is_not_covered() {
    for (rule, camera) in [("", (0.0, 312.0)), ("focus_on_open = false", (0.0, 0.0))] {
        let mut f = Fixture::with_config(config(&format!(
            "[[window_rules]]\napp_id = \"new\"\n{rule}\n"
        )));
        f.add_output(1, (1920, 1080));
        window_at(&mut f, "middle", MIDDLE);
        click_on_the_empty_canvas(&mut f);

        assert_eq!(opened_at(&mut f, "new"), (760, 702), "{rule}");

        settle(&mut f);
        assert_eq!(f.state().camera(), Point::from(camera), "{rule}");
    }
}

#[test]
fn closing_a_window_that_opened_alone_gives_the_focus_to_the_window_used_before() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "nearer", (1200, MIDDLE.1));
    let used = window_at(&mut f, "used", (100, MIDDLE.1));
    click_on_the_empty_canvas(&mut f);
    let id = f.add_client();
    let new = map_window(&mut f, id, "new", (400, 300));
    settle(&mut f);

    client_close(&mut f, id, &new);

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&used)));
}

/// The first one takes the focus and the view with it, so the second goes beside
/// it.
#[test]
fn two_windows_opened_together_after_a_click_cover_nothing() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "middle", MIDDLE);
    click_on_the_empty_canvas(&mut f);

    assert_eq!(opened_together(&mut f), [(760, 702), (1172, 702)]);
}

/// A focused window in the middle of the view, with four more 40 px off its
/// sides: beside it there is no room.
fn cross(f: &mut Fixture) -> Window {
    for (app_id, at) in [
        ("left", (320, 390)),
        ("right", (1200, 390)),
        ("above", (760, 50)),
        ("below", (760, 730)),
    ] {
        window_at(f, app_id, at);
    }
    let anchor = window_at(f, "anchor", MIDDLE);
    f.state()
        .raise_and_focus(&anchor, SERIAL_COUNTER.next_serial());
    park_view(f, Point::from((0.0, 0.0)), 1.0);
    anchor
}

#[test]
fn with_no_slot_beside_its_group_the_window_opens_on_top_in_the_middle() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    cross(&mut f);

    assert_eq!(opened_at(&mut f, "new"), (785, 415));
}

#[test]
fn closing_a_window_on_top_of_a_group_goes_back_to_the_group() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let anchor = cross(&mut f);
    let id = f.add_client();
    let new = map_window(&mut f, id, "new", (400, 300));
    park_view(&mut f, Point::from((5000.0, 5000.0)), 1.0);

    client_close(&mut f, id, &new);
    settle(&mut f);

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&anchor)));
    assert_eq!(f.state().camera(), Point::from((0.0, 0.0)));
}

#[test]
fn two_windows_opened_together_with_no_slot_do_not_hide_each_other() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    cross(&mut f);

    assert_eq!(opened_together(&mut f), [(785, 415), (810, 440)]);
}

/// Of the window at the place it doesn't matter how much is in view.
#[test]
fn a_view_on_a_sliver_of_a_large_element_opens_the_new_window_beside_it() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let sid = stand_in(&mut f, 1, (400, -1000), (4000, 3000));
    let large = element(&mut f, sid);
    assert!(
        !f.state().window_visible_at_least(&large, 0.33),
        "precondition: a sliver"
    );
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);

    assert_eq!(opened_at(&mut f, "new"), (-12, 338));

    f.state().dismiss_suspended(sid);
}

/// Flush with it, and 1 px over it.
#[test]
fn a_window_that_touches_the_middle_gets_the_new_one_at_the_gap() {
    for (away, x) in [(0, 772), (-1, 773)] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        window_at(&mut f, "beside", (MIDDLE.0 - 400 - away, MIDDLE.1));
        click_on_the_empty_canvas(&mut f);

        assert_eq!(opened_at(&mut f, "new"), (x, 390), "{away} away");

        settle(&mut f);
        let moved = f64::from(x - MIDDLE.0);
        assert_eq!(f.state().camera(), Point::from((moved, 0.0)), "{away} away");
    }
}

#[test]
fn a_window_fills_the_hole_that_a_closed_one_left_in_a_row() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "left", (MIDDLE.0 - 412, MIDDLE.1));
    window_at(&mut f, "right", (MIDDLE.0 + 412, MIDDLE.1));
    let id = f.add_client();
    let closing = map_window(&mut f, id, "closing", (400, 300));
    let window = window_by_app_id(&mut f, "closing").unwrap();
    f.state()
        .map_window(StageWindow::Client(window), MIDDLE, true);
    client_close(&mut f, id, &closing);
    click_on_the_empty_canvas(&mut f);

    assert_eq!(opened_at(&mut f, "new"), MIDDLE);
    assert!(!in_no_group(&mut f, "new"));
}

#[test]
fn widgets_and_pinned_windows_are_not_in_the_way() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "widget"
widget = true

[[window_rules]]
app_id = "pinned"
pinned_to_screen = true
"#,
    ));
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "widget", MIDDLE);
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    assert_eq!(opened_at(&mut f, "pinned"), MIDDLE, "precondition");
    click_on_the_empty_canvas(&mut f);

    assert_eq!(opened_at(&mut f, "new"), MIDDLE);
}

#[test]
fn center_placement_does_not_step_off_a_pinned_window() {
    let mut f = Fixture::with_config(config(
        "window_placement = \"center\"\n\
         [[window_rules]]\napp_id = \"pinned\"\npinned_to_screen = true\n",
    ));
    f.add_output(1, (1920, 1080));
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    assert_eq!(opened_at(&mut f, "pinned"), MIDDLE, "precondition");

    assert_eq!(opened_at(&mut f, "new"), MIDDLE);
}

/// No widget is in the way of another either, so they step off each other, on the
/// empty canvas and beside a window.
#[test]
fn two_widgets_opened_without_a_position_do_not_hide_each_other() {
    for (beside_a_window, places) in [
        (false, [MIDDLE, (785, 415)]),
        (true, [(760, 702), (785, 727)]),
    ] {
        let mut f = Fixture::with_config(config(
            "[[window_rules]]\napp_id = \"widget *\"\nwidget = true\n",
        ));
        f.add_output(1, (1920, 1080));
        if beside_a_window {
            window_at(&mut f, "window", MIDDLE);
        }
        park_view(&mut f, Point::from((0.0, 0.0)), 1.0);

        let opened = ["widget 1", "widget 2"].map(|app_id| opened_at(&mut f, app_id));

        assert_eq!(opened, places);
    }
}

/// Put a 400×300 window at `at` and have its app hide it, with a commit without a
/// picture that leaves the window there.
fn hidden_at(f: &mut Fixture, at: (i32, i32)) {
    let id = f.add_client();
    let surface = map_window(f, id, "hidden", (400, 300));
    let window = window_by_app_id(f, "hidden").unwrap();
    f.state().map_window(StageWindow::Client(window), at, true);
    let toplevel = f.client(id).window(&surface);
    toplevel.attach_null();
    toplevel.commit();
    f.double_roundtrip(id);
}

/// At the place itself, and where the new one goes beside another.
#[test]
fn a_window_that_its_app_hides_is_not_in_the_way() {
    for (placement, hidden, shown, at) in [
        ("auto", MIDDLE, None, MIDDLE),
        ("auto", (760, 702), Some(MIDDLE), (760, 702)),
        ("center", MIDDLE, None, MIDDLE),
    ] {
        let mut f = Fixture::with_config(config(&format!("window_placement = \"{placement}\"\n")));
        f.add_output(1, (1920, 1080));
        hidden_at(&mut f, hidden);
        if let Some(shown) = shown {
            window_at(&mut f, "shown", shown);
        }
        park_view(&mut f, Point::from((0.0, 0.0)), 1.0);

        assert_eq!(opened_at(&mut f, "new"), at, "{placement}, {hidden:?}");
    }
}

#[test]
fn a_window_opened_behind_a_fullscreen_one_takes_the_side_of_a_hidden_window() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    hidden_at(&mut f, (760, 702));
    let fullscreen = window_at(&mut f, "fullscreen", MIDDLE);
    f.state().enter_fullscreen(&fullscreen, Some(output));

    assert_eq!(opened_at(&mut f, "new"), (760, 702));
}

/// It was snapped to both. The title bar of the hidden one is all that is left of
/// its frame, and it is the first that the growing one finds.
#[test]
fn a_window_that_grows_over_its_neighbour_moves_off_it_beside_a_hidden_one() {
    let mut f = Fixture::with_config(config(
        "[[window_rules]]\napp_id = \"hidden\"\ndecoration = \"server\"\n",
    ));
    f.add_output(1, (1920, 1080));
    hidden_at(&mut f, (1172, 450));
    let below = window_at(&mut f, "below", (760, 702));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "growing", (400, 300));
    let growing = StageWindow::Client(window_by_app_id(&mut f, "growing").unwrap());
    f.state().map_window(growing.clone(), MIDDLE, true);
    f.state().refresh_stable_snap_rect(&growing);

    let toplevel = f.client(id).window(&surface);
    toplevel.set_size(400, 500);
    toplevel.attach_new_buffer();
    toplevel.commit();
    f.double_roundtrip(id);

    let below = f
        .state()
        .snap_rect_for(&StageWindow::Client(below))
        .unwrap();
    let grown = f.state().snap_rect_for(&growing).unwrap();
    assert_eq!(grown.y_high - grown.y_low, 500.0, "precondition: it grew");
    assert!(!grown.overlaps(&below), "{grown:?} over {below:?}");
}

/// A rule that matches only as the window gets its first picture holds it in
/// the middle of the view until its app answers with the size of the rule.
#[test]
fn a_window_waiting_for_its_place_is_not_in_the_way() {
    let mut f = Fixture::with_config(config(
        "[[window_rules]]\napp_id = \"waiting\"\nsize = [500, 500]\n",
    ));
    f.add_output(1, (1920, 1080));
    click_on_the_empty_canvas(&mut f);
    let id = f.add_client();
    let surface = begin_window(&mut f, id, "unnamed");
    f.client(id).window(&surface).set_app_id("waiting");
    finish_window(&mut f, id, &surface, (400, 300));
    let waiting = window_by_app_id(&mut f, "waiting").unwrap();
    assert!(
        f.state()
            .map_pending
            .contains_key(&server_surface(&waiting)),
        "precondition: it waits"
    );

    assert_eq!(opened_at(&mut f, "new"), MIDDLE);
}

#[test]
fn a_rule_position_still_opens_on_a_window() {
    let mut f = Fixture::with_config(config(
        "[[window_rules]]\napp_id = \"new\"\nposition = [0, 0]\n",
    ));
    f.add_output(1, (1920, 1080));
    let there = (-200, -150);
    window_at(&mut f, "there", there);

    assert_eq!(opened_at(&mut f, "new"), there);
}

/// The focused window is in a corner of the view, in a group.
#[test]
fn zoomed_out_a_window_opens_alone_in_the_middle_and_the_view_stays() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "beside", (412, 0));
    let focused = window_at(&mut f, "focused", (0, 0));
    work_in(&mut f, &focused, (0.0, 0.0), 0.44);

    // The middle of the view is at (2181.8, 1227.3).
    assert_eq!(opened_at(&mut f, "new"), (1982, 1077));

    assert!(in_no_group(&mut f, "new"));
    settle(&mut f);
    let camera = f.state().camera();
    assert!(camera.x.abs() <= 1.0 && camera.y.abs() <= 1.0, "{camera:?}");
}

/// `gap` and `distance` over the zoom: 36 px at 100 %, 60 at 50 %. With borders it is
/// measured from border to border.
#[test]
fn a_window_joins_only_what_is_within_the_snapping_range_of_its_place() {
    for (border, zoom, place, away, x) in [
        (0, 1.0, MIDDLE, 35, 737),
        (0, 1.0, MIDDLE, 36, MIDDLE.0),
        (0, 0.5, (1720, 930), 59, 1673),
        (0, 0.5, (1720, 930), 60, 1720),
        (10, 1.0, MIDDLE, 55, 737),
        (10, 1.0, MIDDLE, 56, MIDDLE.0),
    ] {
        let mut f =
            Fixture::with_config(config(&format!("[decorations]\nborder_width = {border}\n")));
        f.add_output(1, (1920, 1080));
        let focused = window_at(&mut f, "focused", (place.0 - 400 - away, place.1));
        work_in(&mut f, &focused, (0.0, 0.0), zoom);
        let case = format!("{away} away at zoom {zoom}, border {border}");

        assert_eq!(opened_at(&mut f, "new"), (x, place.1), "{case}");

        assert_eq!(in_no_group(&mut f, "new"), x == place.0, "{case}");
        settle(&mut f);
        let moved = f64::from(x - place.0);
        assert_eq!(f.state().camera(), Point::from((moved, 0.0)), "{case}");
    }
}

/// In a far corner of the view, 1 px in it at the side, and just past that edge.
#[test]
fn with_an_endless_snap_distance_a_window_joins_any_window_in_view() {
    for (there, at) in [
        ((0, 0), (412, 0)),
        ((1919, 390), (1507, 390)),
        ((1920, 390), MIDDLE),
    ] {
        let mut f = Fixture::with_config(config("[snap]\ndistance = inf\n"));
        f.add_output(1, (1920, 1080));
        let there = window_at(&mut f, "there", there);
        work_in(&mut f, &there, (0.0, 0.0), 1.0);

        assert_eq!(opened_at(&mut f, "new"), at);
    }
}

#[test]
fn a_window_opens_beside_the_one_at_its_place_and_not_the_focused_one_elsewhere() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let focused = window_at(&mut f, "focused", (100, 390));
    window_at(&mut f, "there", (760, 290));
    work_in(&mut f, &focused, (0.0, 0.0), 1.0);

    assert_eq!(opened_at(&mut f, "new"), (760, 602));
}

/// A row of four with its right end in the middle of the view. Its left end is out
/// of view.
#[test]
fn a_window_opens_beside_the_focused_one_of_the_row_there_while_it_is_in_view() {
    for (focused, at) in [(1, (-64, 702)), (0, (760, 702))] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let row =
            [-476, -64, 348, 760].map(|x| window_at(&mut f, &format!("at {x}"), (x, MIDDLE.1)));
        work_in(&mut f, &row[focused], (0.0, 0.0), 1.0);

        assert_eq!(opened_at(&mut f, "new"), at, "{focused} focused");
    }
}

/// The windows are so tall that the view on one doesn't show all of the other.
#[test]
fn closing_a_window_opened_after_a_click_goes_back_to_the_one_it_was_beside() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "there", (800, 500));
    let there = window_by_app_id(&mut f, "there").unwrap();
    f.state()
        .map_window(StageWindow::Client(there.clone()), (560, 290), true);
    click_on_the_empty_canvas(&mut f);
    let new = map_window(&mut f, id, "new", (800, 500));
    settle(&mut f);
    assert_ne!(
        f.state().camera(),
        Point::from((0.0, 0.0)),
        "precondition: the view went with it"
    );

    client_close(&mut f, id, &new);
    settle(&mut f);

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&there)));
    assert_eq!(f.state().camera(), Point::from((0.0, 0.0)));
}

/// Toward the free part of the screen, whichever of the two is wider.
#[test]
fn at_the_left_edge_a_window_opens_on_the_right_of_the_one_resting_there() {
    for width in [300, 400, 600] {
        let mut f = Fixture::with_config(config("focus_placement = \"left\"\n"));
        f.add_output(1, (1920, 1080));
        let resting = window_at(&mut f, "resting", (12, 390));
        work_in(&mut f, &resting, (0.0, 0.0), 1.0);

        let id = f.add_client();
        map_window(&mut f, id, "new", (width, 300));

        let new = window_by_app_id(&mut f, "new").unwrap();
        assert_eq!(
            window_position(&mut f, &new),
            (424, 390).into(),
            "{width} wide"
        );
    }
}

/// The focus went to it without a move of the view.
#[test]
fn at_the_left_edge_a_window_opens_on_the_right_of_the_focused_one_next_to_the_resting_one() {
    let mut f = Fixture::with_config(config("focus_placement = \"left\"\n"));
    f.add_output(1, (1920, 1080));
    window_at(&mut f, "resting", (12, 390));
    let focused = window_at(&mut f, "focused", (424, 390));
    work_in(&mut f, &focused, (0.0, 0.0), 1.0);

    assert_eq!(opened_at(&mut f, "new"), (836, 390));
}

/// Those that still wait for their place stand in the middle of the view, where the
/// row passes.
#[test]
fn at_the_left_edge_four_windows_opened_together_stand_in_a_row() {
    let mut f = Fixture::with_config(config("focus_placement = \"left\"\n"));
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);

    assert_eq!(
        opened_together(&mut f),
        [(12, 390), (424, 390), (836, 390), (1248, 390)]
    );
}

/// On its right the new one would lie two windows off its place.
#[test]
fn a_window_reaching_into_the_left_place_gets_the_new_one_on_its_left() {
    let mut f = Fixture::with_config(config("focus_placement = \"left\"\n"));
    f.add_output(1, (1920, 1080));
    let reaching = window_at(&mut f, "reaching", (300, 390));
    work_in(&mut f, &reaching, (0.0, 0.0), 1.0);

    assert_eq!(opened_at(&mut f, "new"), (-112, 390));
}

/// The focused window is on the other side of the screen.
#[test]
fn at_an_edge_with_nothing_there_a_window_opens_alone_and_the_view_stays() {
    for (placement, zoom, focused, at) in [
        ("left", 1.0, (1500, 390), (12, 390)),
        ("top-left", 0.5, (3400, 1800), (12, 12)),
    ] {
        let mut f = Fixture::with_config(config(&format!("focus_placement = \"{placement}\"\n")));
        f.add_output(1, (1920, 1080));
        let focused = window_at(&mut f, "focused", focused);
        work_in(&mut f, &focused, (0.0, 0.0), zoom);

        assert_eq!(opened_at(&mut f, "new"), at, "{placement}");

        settle(&mut f);
        assert_eq!(f.state().camera(), Point::from((0.0, 0.0)), "{placement}");
    }
}

/// The first one opens at the left edge of the zoomed-out view, away from the
/// focused window, and the view comes to 100 % with it still at that edge.
#[test]
fn with_reset_on_new_window_windows_opened_zoomed_out_line_up_from_the_left_edge() {
    let mut f = Fixture::with_config(config(
        "focus_placement = \"left\"\n[zoom]\nreset_on_new_window = true\n",
    ));
    f.add_output(1, (1920, 1080));
    let focused = window_at(&mut f, "focused", (3000, 1700));
    work_in(&mut f, &focused, (0.0, 0.0), 0.5);

    assert_eq!(opened_at(&mut f, "first"), (224, 930));
    settle(&mut f);
    assert_eq!(f.state().zoom(), 1.0);
    assert_eq!(f.state().camera(), Point::from((212.0, 540.0)));

    assert_eq!(opened_at(&mut f, "second"), (636, 930));
}

/// Onto a window and onto an empty spot, away from the focused window.
#[test]
fn while_the_view_flies_a_window_opens_where_it_lands() {
    for (placement, landing, at) in [
        ("auto", (5000.0, 0.0), (5760, 702)),
        ("auto", (5000.0, 3000.0), (5760, 3390)),
        ("center", (5000.0, 3000.0), (5760, 3390)),
    ] {
        let mut f = Fixture::with_config(config(&format!("window_placement = \"{placement}\"\n")));
        f.add_output(1, (1920, 1080));
        window_at(&mut f, "there", (5760, 390));
        let focused = window_at(&mut f, "focused", MIDDLE);
        work_in(&mut f, &focused, (0.0, 0.0), 1.0);
        f.state().set_camera_target(Some(Point::from(landing)));

        assert_eq!(opened_at(&mut f, "new"), at, "{placement}");
    }
}

/// 50 px from the place is within the range at 50 % and out of it at 100 %.
#[test]
fn while_the_view_zooms_to_100_percent_the_snapping_range_is_the_one_there() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let focused = window_at(&mut f, "focused", (MIDDLE.0 - 450, MIDDLE.1));
    work_in(&mut f, &focused, (-960.0, -540.0), 0.5);
    f.state().execute_action(&Action::ZoomReset);
    assert_eq!(f.state().zoom(), 0.5, "precondition: on its way");

    assert_eq!(opened_at(&mut f, "new"), MIDDLE);
}

/// The pointer is on the second monitor, the focused window in the middle of the
/// first.
#[test]
fn on_a_second_monitor_a_window_opens_in_the_middle_of_that_view() {
    let mut f = Fixture::new();
    let first = f.add_output(1, (1920, 1080));
    let second = f.add_output(2, (1280, 720));
    window_at(&mut f, "corner", (5000, 0));
    let focused = window_at(&mut f, "focused", MIDDLE);
    work_in(&mut f, &focused, (0.0, 0.0), 1.0);
    f.state().focused_output = Some(second);
    park_view(&mut f, Point::from((5000.0, 0.0)), 0.5);

    assert_eq!(opened_at(&mut f, "new"), (6080, 570));

    settle(&mut f);
    assert_eq!(f.state().camera(), Point::from((5000.0, 0.0)));
    let camera = crate::state::output_state(&first).camera;
    assert_eq!(camera, Point::from((0.0, 0.0)));
}

/// The middle of the view is 140 px too far left for a window inside the canvas.
/// The place it is pulled to is 20 px from one window and 200 px from the other.
#[test]
fn at_the_border_of_the_canvas_the_place_inside_counts() {
    for (there, x) in [(-1580, -1992), (-1400, -2000)] {
        let mut f = Fixture::with_config(config("[canvas]\nsize = [4000, 3000]\n"));
        f.add_output(1, (1920, 1080));
        let focused = window_at(&mut f, "focused", (there, -150));
        work_in(&mut f, &focused, (-2900.0, -540.0), 1.0);

        assert_eq!(opened_at(&mut f, "new"), (x, -150), "{there}");
    }
}
