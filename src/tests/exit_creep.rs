//! A fit or a fullscreen and its exit leave the window where it was, however
//! often they repeat: a client that draws a few px less than asked (a terminal
//! rounding to whole cells) and a frame of odd size (centred on a camera that
//! rounds to whole pixels) both come back to the same corner.
//!
//! A lone window on a 1920x1080 output with a 12 px outer gap and snap gap.

use driftwm::config::{Action, BTN_LEFT};
use smithay::desktop::Window;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};

use crate::decorations::DecorationHit;
use crate::input::DecoTarget;
use crate::ipc::protocol::Request;

use super::client::ClientId;
use super::input_backend::{FakeDevice, key_press, key_release, pointer_to, press, release};
use super::{
    Fixture, ack_with_size, adopt_last_configure, config, give_ssd, last_configured, map_window,
    park_view, settle, tick_until_settled, window_by_app_id, window_position,
};

type Surface = wayland_client::protocol::wl_surface::WlSurface;

const START: (i32, i32) = (1300, 1300);
/// A terminal cell: the client draws whole cells.
const CELL: (i32, i32) = (19, 31);
const PAIRS: usize = 4;
const KEY_LEFTALT: u32 = 56;

type Placed<'a> = (&'a str, (i32, i32), (u16, u16));

type Answer = fn(&mut Fixture, ClientId, &Surface);

fn pt(x: f64, y: f64) -> Point<f64, Logical> {
    Point::from((x, y))
}

fn fixture() -> (Fixture, ClientId) {
    let mut f = Fixture::with_config(config("[snap]\nouter_gap = 12.0\ngap = 12.0\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    (f, id)
}

fn adopt(f: &mut Fixture, id: ClientId, surface: &Surface) {
    f.double_roundtrip(id);
    adopt_last_configure(f, id, surface);
    tick_until_settled(f);
}

fn cells(f: &mut Fixture, id: ClientId, surface: &Surface) {
    let (w, h) = last_configured(f, id, surface);
    ack_with_size(
        f,
        id,
        surface,
        ((w - w % CELL.0) as u16, (h - h % CELL.1) as u16),
    );
    tick_until_settled(f);
}

/// Map `others` (name, top-left, size) and window "a" of `size` at `loc`, with
/// the view 100 px up and left of `a`; `a` ends focused.
fn scene(
    f: &mut Fixture,
    id: ClientId,
    others: &[Placed],
    loc: (i32, i32),
    size: (u16, u16),
) -> (Window, Surface) {
    for &(name, at, size) in others {
        map_window(f, id, name, size);
        let other = window_by_app_id(f, name).unwrap();
        f.state().map_window(other, at, false);
    }
    let surface = map_window(f, id, "a", size);
    let a = window_by_app_id(f, "a").unwrap();
    f.state().map_window(a.clone(), loc, false);
    park_view(f, pt(f64::from(loc.0 - 100), f64::from(loc.1 - 100)), 1.0);
    tick_until_settled(f);
    f.state().raise_and_focus(&a, SERIAL_COUNTER.next_serial());
    (a, surface)
}

/// An 800x600 window at [`START`] whose client rounds: grown 20 px to the right
/// by the real action, so the size it saved (asked) is not the size it draws.
fn rounding_scene(f: &mut Fixture, id: ClientId) -> (Window, Surface) {
    let (a, surface) = scene(f, id, &[], START, (800, 600));
    f.state()
        .execute_action(&Action::GrowWindow(driftwm::config::Direction::Right));
    let asked = last_configured(f, id, &surface);
    assert_eq!(
        asked,
        (820, 600),
        "precondition: the grow asked for 820x600"
    );
    cells(f, id, &surface);
    assert_eq!(drawn(&a), (817, 589), "precondition: the client rounds");
    assert_eq!(pos(f, &a), START, "precondition: the left edge held");
    (a, surface)
}

fn pos(f: &mut Fixture, window: &Window) -> (i32, i32) {
    let p = window_position(f, window);
    (p.x, p.y)
}

fn drawn(window: &Window) -> (i32, i32) {
    let s = window.geometry().size;
    (s.w, s.h)
}

fn is_fit(f: &mut Fixture, window: &Window) -> bool {
    f.state().stage.is_fit(window)
}

fn is_fullscreen(f: &mut Fixture, window: &Window) -> bool {
    f.state().stage.is_fullscreen(window)
}

/// One press of `action` that fits, then one that unfits, each answered by
/// `answer`; the window's position after the pair.
fn fit_pair(
    f: &mut Fixture,
    id: ClientId,
    a: &Window,
    surface: &Surface,
    action: &Action,
    answer: Answer,
) -> (i32, i32) {
    f.state().execute_action(action);
    answer(f, id, surface);
    settle(f);
    assert!(is_fit(f, a), "precondition: it fit");
    f.state().execute_action(action);
    answer(f, id, surface);
    settle(f);
    assert!(!is_fit(f, a), "precondition: it unfit");
    pos(f, a)
}

fn enter_fullscreen(f: &mut Fixture, id: ClientId, a: &Window, surface: &Surface) {
    f.state().execute_action(&Action::ToggleFullscreen);
    f.double_roundtrip(id);
    adopt(f, id, surface);
    settle(f);
    assert!(is_fullscreen(f, a), "precondition: fullscreen");
}

/// Leave fullscreen; the client answers with `answer`.
fn exit_fullscreen(f: &mut Fixture, id: ClientId, a: &Window, surface: &Surface, answer: Answer) {
    f.state().execute_action(&Action::ToggleFullscreen);
    answer(f, id, surface);
    settle(f);
    assert!(!is_fullscreen(f, a), "precondition: left fullscreen");
}

fn fullscreen_pair(
    f: &mut Fixture,
    id: ClientId,
    a: &Window,
    surface: &Surface,
    answer: Answer,
) -> (i32, i32) {
    enter_fullscreen(f, id, a, surface);
    exit_fullscreen(f, id, a, surface, answer);
    pos(f, a)
}

#[test]
fn a_rounding_client_does_not_creep_through_fit_and_unfit() {
    let (mut f, id) = fixture();
    let (a, surface) = rounding_scene(&mut f, id);

    let after: Vec<_> = (0..PAIRS)
        .map(|_| fit_pair(&mut f, id, &a, &surface, &Action::FitWindow, cells))
        .collect();

    assert_eq!(after, vec![START; PAIRS]);
}

#[test]
fn a_rounding_client_does_not_creep_through_fullscreen_and_back() {
    let (mut f, id) = fixture();
    let (a, surface) = rounding_scene(&mut f, id);

    let after: Vec<_> = (0..PAIRS)
        .map(|_| fullscreen_pair(&mut f, id, &a, &surface, cells))
        .collect();

    assert_eq!(after, vec![START; PAIRS]);
}

/// Windows of odd frame size at positive and negative coordinates.
const ODD_AT: [(i32, i32); 4] = [(100, 100), (2000, 2000), (-1500, -900), (-1501, -901)];
const ODD: (u16, u16) = (801, 601);

fn assert_odd(a: &Window) {
    let (w, h) = drawn(a);
    assert!(w % 2 == 1 && h % 2 == 1, "precondition: odd size {w}x{h}");
}

#[test]
fn an_odd_sized_window_does_not_creep_through_fit_and_unfit() {
    let mut got = Vec::new();
    for loc in ODD_AT {
        let (mut f, id) = fixture();
        let (a, surface) = scene(&mut f, id, &[], loc, ODD);
        assert_odd(&a);

        let after: Vec<_> = (0..PAIRS)
            .map(|_| fit_pair(&mut f, id, &a, &surface, &Action::FitWindow, adopt))
            .collect();

        got.push((loc, after));
    }

    let want: Vec<_> = ODD_AT.iter().map(|&loc| (loc, vec![loc; PAIRS])).collect();
    assert_eq!(got, want);
}

#[test]
fn an_odd_sized_window_and_its_neighbour_do_not_creep_through_a_snapped_fit() {
    let mut got = Vec::new();
    let mut want = Vec::new();
    for loc in ODD_AT {
        let (mut f, id) = fixture();
        let b_at = (loc.0 - 12 - 401, loc.1);
        let (a, surface) = scene(&mut f, id, &[("b", b_at, (401, 301))], loc, ODD);
        let b = window_by_app_id(&mut f, "b").unwrap();
        assert_odd(&a);
        assert_eq!(
            pos(&mut f, &b),
            b_at,
            "precondition: the neighbour is placed"
        );

        let after: Vec<_> = (0..PAIRS)
            .map(|_| {
                let a_at = fit_pair(&mut f, id, &a, &surface, &Action::FitWindowSnapped, adopt);
                (a_at, pos(&mut f, &b))
            })
            .collect();

        got.push((loc, after));
        want.push((loc, vec![(loc, b_at); PAIRS]));
    }

    assert_eq!(got, want);
}

#[test]
fn fullscreen_over_a_fit_rounding_window_keeps_its_corner_and_the_unfit_is_exact() {
    let (mut f, id) = fixture();
    let (a, surface) = rounding_scene(&mut f, id);
    f.state().execute_action(&Action::FitWindow);
    cells(&mut f, id, &surface);
    settle(&mut f);
    assert!(is_fit(&mut f, &a), "precondition: fit");
    let fit_at = pos(&mut f, &a);

    let after_fullscreen = fullscreen_pair(&mut f, id, &a, &surface, cells);
    f.state().execute_action(&Action::FitWindow);
    cells(&mut f, id, &surface);
    settle(&mut f);
    assert!(!is_fit(&mut f, &a), "precondition: unfit");

    assert_eq!((after_fullscreen, pos(&mut f, &a)), (fit_at, START));
}

/// A fresh 800x600 window "a" with a server border, widened to 900 by dragging
/// its right edge; the client rounds the answer. Returns `a`'s surface.
fn hand_resized_scene(f: &mut Fixture, id: ClientId) -> (Window, Surface) {
    let (a, surface) = scene(f, id, &[], START, (800, 600));
    give_ssd(f, &a);
    let edge = pt(f64::from(START.0) + 800.0 + 3.0, 1600.0);
    assert!(
        matches!(
            f.state().decoration_under(edge),
            Some((DecoTarget::Client(_), DecorationHit::ResizeBorder(_)))
        ),
        "precondition: the point is on the resize border"
    );
    let mouse = FakeDevice::mouse();
    pointer_to(f, &mouse, edge);
    press(f, &mouse, BTN_LEFT);
    pointer_to(f, &mouse, edge + pt(100.0, 0.0));
    release(f, &mouse, BTN_LEFT);
    let asked = last_configured(f, id, &surface);
    assert_eq!(asked.0, 900, "precondition: the resize asked for 900 wide");
    cells(f, id, &surface);
    assert_ne!(drawn(&a), asked, "precondition: the client rounds");
    (a, surface)
}

#[test]
fn a_hand_resize_the_client_rounds_does_not_cost_the_first_fit_pair() {
    let (mut f, id) = fixture();
    let (a, surface) = hand_resized_scene(&mut f, id);
    let start = pos(&mut f, &a);

    let after = fit_pair(&mut f, id, &a, &surface, &Action::FitWindow, cells);

    assert_eq!(after, start);
}

#[test]
fn a_hand_resized_rounding_window_and_its_neighbour_are_back_after_each_snapped_fit() {
    let (mut f, id) = fixture();
    let (a, surface) = hand_resized_scene(&mut f, id);
    let a_at = pos(&mut f, &a);
    map_window(&mut f, id, "b", (401, 301));
    let b = window_by_app_id(&mut f, "b").unwrap();
    let b_at = (a_at.0 + drawn(&a).0 + 12, a_at.1);
    f.state().map_window(b.clone(), b_at, false);
    tick_until_settled(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&a, serial);
    assert_eq!(
        pos(&mut f, &b),
        b_at,
        "precondition: the neighbour is on the real right edge"
    );

    let mut after = Vec::new();
    for pair in 0..2 {
        f.state().execute_action(&Action::FitWindowSnapped);
        cells(&mut f, id, &surface);
        settle(&mut f);
        assert!(is_fit(&mut f, &a), "precondition: it fit");
        if pair == 0 {
            assert_ne!(
                pos(&mut f, &b),
                b_at,
                "precondition: the fit pushed the neighbour"
            );
        }
        f.state().execute_action(&Action::FitWindowSnapped);
        cells(&mut f, id, &surface);
        settle(&mut f);
        assert!(!is_fit(&mut f, &a), "precondition: it unfit");
        after.push((pos(&mut f, &a), pos(&mut f, &b)));
    }

    assert_eq!(after, vec![(a_at, b_at); 2]);
}

#[test]
fn a_maximize_request_while_fit_leaves_the_unfit_at_the_start_corner() {
    let (mut f, id) = fixture();
    let (a, surface) = rounding_scene(&mut f, id);
    f.state().execute_action(&Action::FitWindow);
    cells(&mut f, id, &surface);
    settle(&mut f);
    assert!(is_fit(&mut f, &a), "precondition: fit");

    f.client(id).window(&surface).set_maximized();
    f.roundtrip(id);
    settle(&mut f);
    assert!(is_fit(&mut f, &a), "precondition: still fit");
    f.state().execute_action(&Action::FitWindow);
    cells(&mut f, id, &surface);
    settle(&mut f);
    assert!(!is_fit(&mut f, &a), "precondition: unfit");

    assert_eq!(pos(&mut f, &a), START);
}

#[test]
fn leaving_fullscreen_through_the_fit_key_and_unfitting_is_exact() {
    let (mut f, id) = fixture();
    let (a, surface) = rounding_scene(&mut f, id);
    enter_fullscreen(&mut f, id, &a, &surface);

    f.state().execute_action(&Action::FitWindow);
    cells(&mut f, id, &surface);
    settle(&mut f);
    assert!(is_fit(&mut f, &a), "precondition: the key fit the window");
    assert!(
        !is_fullscreen(&mut f, &a),
        "precondition: the key left fullscreen"
    );
    f.state().execute_action(&Action::FitWindow);
    cells(&mut f, id, &surface);
    settle(&mut f);
    assert!(!is_fit(&mut f, &a), "precondition: unfit");

    assert_eq!(pos(&mut f, &a), START);
}

#[test]
fn a_fit_window_dragged_unfits_to_the_start_corner_plus_the_drag() {
    let (mut f, id) = fixture();
    let (a, surface) = rounding_scene(&mut f, id);
    f.state().execute_action(&Action::FitWindow);
    cells(&mut f, id, &surface);
    settle(&mut f);
    assert!(is_fit(&mut f, &a), "precondition: fit");
    let fit_at = pos(&mut f, &a);

    let mouse = FakeDevice::mouse();
    let grab = pt(f64::from(fit_at.0) + 300.0, f64::from(fit_at.1) + 300.0);
    pointer_to(&mut f, &mouse, grab);
    key_press(&mut f, KEY_LEFTALT);
    press(&mut f, &mouse, BTN_LEFT);
    pointer_to(&mut f, &mouse, grab + pt(60.0, 40.0));
    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTALT);
    tick_until_settled(&mut f);
    let moved_to = pos(&mut f, &a);
    let by = (moved_to.0 - fit_at.0, moved_to.1 - fit_at.1);
    assert_ne!(by, (0, 0), "precondition: the drag moved it");
    assert!(is_fit(&mut f, &a), "precondition: the drag kept the fit");

    f.state().execute_action(&Action::FitWindow);
    cells(&mut f, id, &surface);
    settle(&mut f);

    assert_eq!(pos(&mut f, &a), (START.0 + by.0, START.1 + by.1));
}

/// Window centre on the canvas, from what it draws.
fn centre(f: &mut Fixture, a: &Window) -> (f64, f64) {
    let (x, y) = pos(f, a);
    let (w, h) = drawn(a);
    (
        f64::from(x) + f64::from(w) / 2.0,
        f64::from(y) + f64::from(h) / 2.0,
    )
}

#[test]
fn an_ipc_move_during_an_owed_exit_centres_a_rounding_client_on_the_rule_point() {
    let (mut f, id) = fixture();
    let (a, surface) = rounding_scene(&mut f, id);
    enter_fullscreen(&mut f, id, &a, &surface);
    f.state().execute_action(&Action::ToggleFullscreen);
    f.double_roundtrip(id);

    let reply = crate::ipc::dispatch(
        Request::Move {
            window: None,
            to: Some((1500, -1500)),
        },
        f.state(),
    );
    assert!(reply.is_ok(), "precondition: the move was accepted");
    cells(&mut f, id, &surface);
    settle(&mut f);

    let (cx, cy) = centre(&mut f, &a);
    assert!(
        (cx - 1500.0).abs() <= 0.5 && (cy - 1500.0).abs() <= 0.5,
        "centred at ({cx}, {cy}), wanted (1500, 1500)"
    );
}

#[test]
fn a_client_that_comes_back_much_smaller_from_a_fit_is_centred() {
    let (mut f, id) = fixture();
    let (a, surface) = scene(&mut f, id, &[], START, (800, 600));
    f.state().execute_action(&Action::FitWindow);
    adopt(&mut f, id, &surface);
    settle(&mut f);
    assert!(is_fit(&mut f, &a), "precondition: fit");

    f.state().execute_action(&Action::FitWindow);
    ack_with_size(&mut f, id, &surface, (600, 400));
    tick_until_settled(&mut f);
    settle(&mut f);

    assert_eq!((drawn(&a), pos(&mut f, &a)), ((600, 400), (1400, 1400)));
}

#[test]
fn an_ipc_move_of_a_fit_rounding_window_centres_its_unfit_on_the_rule_point() {
    let (mut f, id) = fixture();
    let (a, surface) = rounding_scene(&mut f, id);
    f.state().execute_action(&Action::FitWindow);
    // Whole, so that only the size after the unfit is a rounded one.
    adopt(&mut f, id, &surface);
    settle(&mut f);
    assert!(is_fit(&mut f, &a), "precondition: fit");

    let reply = crate::ipc::dispatch(
        Request::Move {
            window: None,
            to: Some((1500, -1500)),
        },
        f.state(),
    );
    assert!(reply.is_ok(), "precondition: the move was accepted");
    settle(&mut f);
    assert!(is_fit(&mut f, &a), "precondition: the move kept the fit");
    f.state().execute_action(&Action::FitWindow);
    cells(&mut f, id, &surface);
    settle(&mut f);
    assert!(!is_fit(&mut f, &a), "precondition: unfit");

    let (cx, cy) = centre(&mut f, &a);
    assert!(
        (cx - 1500.0).abs() <= 0.5 && (cy - 1500.0).abs() <= 0.5,
        "centred at ({cx}, {cy}), wanted (1500, 1500)"
    );
}

#[test]
fn a_fit_right_after_an_unanswered_grow_unfits_to_the_start_corner() {
    let (mut f, id) = fixture();
    let (a, surface) = scene(&mut f, id, &[], START, (800, 600));
    f.state()
        .execute_action(&Action::GrowWindow(driftwm::config::Direction::Right));
    assert_eq!(
        last_configured(&mut f, id, &surface),
        (820, 600),
        "precondition: the grow asked for 820x600"
    );

    f.state().execute_action(&Action::FitWindow);
    adopt(&mut f, id, &surface);
    settle(&mut f);
    assert!(is_fit(&mut f, &a), "precondition: fit");
    f.state().execute_action(&Action::FitWindow);
    adopt(&mut f, id, &surface);
    settle(&mut f);
    assert!(!is_fit(&mut f, &a), "precondition: unfit");

    assert_eq!(pos(&mut f, &a), START);
}

#[test]
fn a_client_that_grew_itself_stays_at_its_corner_through_fullscreen_pairs() {
    let (mut f, id) = fixture();
    let (a, surface) = scene(&mut f, id, &[], START, (800, 600));
    ack_with_size(&mut f, id, &surface, (900, 700));
    tick_until_settled(&mut f);
    assert_eq!(drawn(&a), (900, 700), "precondition: the client grew");
    assert_eq!(pos(&mut f, &a), START, "precondition: the corner held");

    let after: Vec<_> = (0..2)
        .map(|_| fullscreen_pair(&mut f, id, &a, &surface, adopt))
        .collect();

    assert_eq!(after, vec![START; 2]);
}

fn tiny(f: &mut Fixture, id: ClientId, surface: &Surface) {
    ack_with_size(f, id, surface, (90, 90));
    tick_until_settled(f);
}

#[test]
fn a_window_under_the_restore_floor_is_centred_in_the_view_after_fullscreen() {
    let (mut f, id) = fixture();
    let (a, surface) = scene(&mut f, id, &[], START, (90, 90));
    assert_eq!(drawn(&a), (90, 90), "precondition: the window is tiny");

    enter_fullscreen(&mut f, id, &a, &surface);
    exit_fullscreen(&mut f, id, &a, &surface, tiny);

    // View top-left (1200, 1200) plus half the 1920x1080 output, minus half the window.
    assert_eq!(pos(&mut f, &a), (1200 + 960 - 45, 1200 + 540 - 45));

    // The view it comes back to is the one a flight was going to.
    let output = f.state().active_output().unwrap();
    f.state()
        .set_camera_anchor(&output, pt(3000.0, 2000.0), pt(960.0, 540.0), 1.0);
    f.state().tick_viewports(super::TICK);
    enter_fullscreen(&mut f, id, &a, &surface);
    exit_fullscreen(&mut f, id, &a, &surface, tiny);
    assert_eq!(pos(&mut f, &a), (3000 - 45, 2000 - 45));
}
