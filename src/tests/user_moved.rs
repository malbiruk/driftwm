//! A window the user moves stays where it went. A drag or a send-to-output
//! before the client answered an unfit is not pulled back by the answer, the
//! cached snap rect follows each kind of move, and a fit window told where to
//! go unfits centred there, also when its client draws less than the fit.
//!
//! Two 1920x1080 outputs side by side, the view on the first at canvas
//! (1000, 1000); window "a" is 800x600 at (1300, 1300).

use driftwm::config::{Action, BTN_LEFT, Direction};
use driftwm::layout::snap::SnapRect;
use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};

use crate::decorations::DecorationHit;
use crate::input::DecoTarget;
use crate::ipc::protocol::{Request, WindowSelector};
use crate::state::StageWindow;

use super::client::ClientId;
use super::input_backend::{FakeDevice, pointer_to, press, release, trackpad_swipe};
use super::{
    Fixture, ack_with_size, adopt_last_configure, config, give_ssd, last_configured, map_window,
    park_view, server_surface, settle, tick_until_settled, window_by_app_id, window_position,
};

type Surface = wayland_client::protocol::wl_surface::WlSurface;
type Answer = fn(&mut Fixture, ClientId, &Surface);
type Move = fn(&mut Fixture, &Window);
/// A neighbour to map: app id, content top-left, size.
type Placed<'a> = (&'a str, (i32, i32), (u16, u16));

const START: (i32, i32) = (1300, 1300);
const ORIGINAL: (i32, i32) = (800, 600);
/// What a terminal leaves undrawn of any size it is asked for: whole cells.
const LOST: (i32, i32) = (3, 7);
/// The answer to an unfit: neither the size drawn before the fit nor the fitted
/// one.
const ANSWER: (u16, u16) = (640, 480);

const CONFIG: &str = r#"
[snap]
outer_gap = 12.0
gap = 12.0

[gestures.on-window]
"3-finger-swipe" = "move-window"
"#;

fn pt(x: f64, y: f64) -> Point<f64, Logical> {
    Point::from((x, y))
}

fn fixture() -> (Fixture, ClientId) {
    let mut f = Fixture::with_config(config(CONFIG));
    f.add_output(1, (1920, 1080));
    f.add_output(2, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    (f, id)
}

/// Window "a" at [`START`], focused, its cached snap rect where it stands,
/// beside `others` (name, top-left, size).
fn scene(f: &mut Fixture, id: ClientId, others: &[Placed]) -> (Window, Surface) {
    for &(name, at, size) in others {
        map_window(f, id, name, size);
        let other = window_by_app_id(f, name).unwrap();
        f.state().map_window(other, at, false);
    }
    let surface = map_window(f, id, "a", (ORIGINAL.0 as u16, ORIGINAL.1 as u16));
    let a = window_by_app_id(f, "a").unwrap();
    f.state().map_window(a.clone(), START, false);
    f.state()
        .refresh_stable_snap_rect(&StageWindow::Client(a.clone()));
    park_view(f, pt(1000.0, 1000.0), 1.0);
    tick_until_settled(f);
    f.state().raise_and_focus(&a, SERIAL_COUNTER.next_serial());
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

/// The window's centre on the canvas, from what it draws.
fn centre(f: &mut Fixture, window: &Window) -> (f64, f64) {
    let (x, y) = pos(f, window);
    let (w, h) = drawn(window);
    (
        f64::from(x) + f64::from(w) / 2.0,
        f64::from(y) + f64::from(h) / 2.0,
    )
}

fn assert_centred(f: &mut Fixture, window: &Window, on: (f64, f64)) {
    let (x, y) = centre(f, window);
    assert!(
        (x - on.0).abs() <= 0.5 && (y - on.1).abs() <= 0.5,
        "centred at ({x}, {y}), wanted {on:?}"
    );
}

fn adopt(f: &mut Fixture, id: ClientId, surface: &Surface) {
    adopt_last_configure(f, id, surface);
    tick_until_settled(f);
}

/// Answer the last configure [`LOST`] short of it.
fn cells(f: &mut Fixture, id: ClientId, surface: &Surface) {
    let (w, h) = last_configured(f, id, surface);
    let size = ((w - LOST.0) as u16, (h - LOST.1) as u16);
    ack_with_size(f, id, surface, size);
    tick_until_settled(f);
}

fn fit_press(f: &mut Fixture, id: ClientId, surface: &Surface, answer: Answer) {
    f.state().execute_action(&Action::FitWindow);
    f.double_roundtrip(id);
    answer(f, id, surface);
    settle(f);
}

/// Fit, answered, then an unfit the client has not answered yet.
fn unfit_unanswered(f: &mut Fixture, id: ClientId, a: &Window, surface: &Surface) {
    fit_press(f, id, surface, adopt);
    assert!(f.state().stage.is_fit(a), "precondition: fit");
    let fitted = drawn(a);
    f.state().execute_action(&Action::FitWindow);
    assert_eq!(
        last_configured(f, id, surface),
        ORIGINAL,
        "precondition: the unfit asked for the size from before the fit"
    );
    assert_eq!(drawn(a), fitted, "precondition: not answered yet");
}

fn answer_the_unfit(f: &mut Fixture, id: ClientId, surface: &Surface) {
    ack_with_size(f, id, surface, ANSWER);
    tick_until_settled(f);
}

fn mouse() -> FakeDevice {
    FakeDevice::mouse()
}

fn title_bar_drag(f: &mut Fixture, a: &Window, by: Point<f64, Logical>) {
    hold_title_bar_drag(f, a, by);
    release(f, &mouse(), BTN_LEFT);
}

/// Press `a`'s title bar and drag it `by`, without letting go.
fn hold_title_bar_drag(f: &mut Fixture, a: &Window, by: Point<f64, Logical>) {
    give_ssd(f, a);
    let p = window_position(f, a);
    let bar = pt(f64::from(p.x) + 300.0, f64::from(p.y) - 6.0);
    assert!(
        matches!(
            f.state().decoration_under(bar),
            Some((DecoTarget::Client(_), DecorationHit::TitleBar))
        ),
        "precondition: the point is on the title bar"
    );
    pointer_to(f, &mouse(), bar);
    press(f, &mouse(), BTN_LEFT);
    pointer_to(f, &mouse(), bar + by);
}

fn send_right(f: &mut Fixture, _: &Window) {
    f.state()
        .execute_action(&Action::SendToOutput(Direction::Right));
}

fn msg_move(f: &mut Fixture, to: (i64, i64)) {
    let reply = crate::ipc::dispatch(
        Request::Move {
            window: None,
            to: Some(to),
        },
        f.state(),
    );
    assert!(reply.is_ok(), "precondition: the move was accepted");
    tick_until_settled(f);
}

fn nudge(f: &mut Fixture, _: &Window) {
    f.state()
        .execute_action(&Action::NudgeWindow(Direction::Right));
    tick_until_settled(f);
}

fn swipe_move(f: &mut Fixture, a: &Window) {
    let p = window_position(f, a);
    pointer_to(
        f,
        &mouse(),
        pt(f64::from(p.x) + 300.0, f64::from(p.y) + 300.0),
    );
    trackpad_swipe(f, 3, pt(120.0, 60.0), 4);
}

fn edges(r: SnapRect) -> [f64; 4] {
    [r.x_low, r.y_low, r.x_high, r.y_high]
}

fn cached(f: &mut Fixture, a: &Window) -> [f64; 4] {
    let id = server_surface(a).id();
    edges(f.state().stable_snap_rects[&id])
}

fn live(f: &mut Fixture, a: &Window) -> [f64; 4] {
    let element = StageWindow::Client(a.clone());
    edges(f.state().visual_frame_rect(&element).unwrap())
}

#[test]
fn a_drag_before_the_client_answers_an_unfit_keeps_the_corner_it_was_dragged_to() {
    let (mut f, id) = fixture();
    let (a, surface) = scene(&mut f, id, &[]);
    unfit_unanswered(&mut f, id, &a, &surface);
    let before = pos(&mut f, &a);
    title_bar_drag(&mut f, &a, pt(60.0, 40.0));
    let dragged = pos(&mut f, &a);
    assert_ne!(dragged, before, "precondition: the drag moved it");

    answer_the_unfit(&mut f, id, &surface);

    assert_eq!((pos(&mut f, &a), drawn(&a)), (dragged, (640, 480)));
}

#[test]
fn a_send_to_output_before_the_client_answers_an_unfit_keeps_it_centred_where_it_was_sent() {
    let (mut f, id) = fixture();
    let (a, surface) = scene(&mut f, id, &[]);
    unfit_unanswered(&mut f, id, &a, &surface);
    send_right(&mut f, &a);
    let sent_to = centre(&mut f, &a);
    let output = f.state().output_for_window(&StageWindow::Client(a.clone()));
    assert_eq!(
        output.map(|o| o.name()).as_deref(),
        Some("HEADLESS-2"),
        "precondition: sent"
    );

    answer_the_unfit(&mut f, id, &surface);

    assert_eq!(drawn(&a), (640, 480));
    assert_centred(&mut f, &a, sent_to);
}

#[test]
fn the_cached_snap_rect_follows_a_nudge_an_ipc_move_a_send_to_output_and_a_gesture_move() {
    let moves: [(&str, Move); 4] = [
        ("nudge", nudge),
        ("msg move", |f, _| msg_move(f, (1900, -1900))),
        ("send-to-output", send_right),
        ("gesture move", swipe_move),
    ];
    for (name, how) in moves {
        let (mut f, id) = fixture();
        let (a, _) = scene(&mut f, id, &[]);
        assert_eq!(cached(&mut f, &a), live(&mut f, &a), "precondition");
        how(&mut f, &a);
        assert_ne!(pos(&mut f, &a), START, "precondition: the {name} moved it");

        assert_eq!(cached(&mut f, &a), live(&mut f, &a), "after a {name}");
    }
}

#[test]
fn a_nudge_before_the_client_answers_a_grow_beside_a_snapped_neighbour_does_not_jump() {
    let (mut f, id) = fixture();
    let beside = (START.0 + ORIGINAL.0 + 12, START.1);
    let (a, surface) = scene(&mut f, id, &[("b", beside, (400, 600))]);
    f.state()
        .execute_action(&Action::GrowWindow(Direction::Right));
    let grown = last_configured(&mut f, id, &surface);
    assert_eq!(grown, (820, 600), "precondition: the grow asked for more");
    f.state()
        .execute_action(&Action::NudgeWindow(Direction::Up));
    let nudged = pos(&mut f, &a);
    assert_eq!(nudged, (START.0, START.1 - 20), "precondition: the nudge");

    adopt(&mut f, id, &surface);

    assert_eq!((pos(&mut f, &a), drawn(&a)), (nudged, grown));
}

/// Commit `size` without acking anything.
fn commit_at(f: &mut Fixture, id: ClientId, surface: &Surface, size: (i32, i32)) {
    let window = f.client(id).window(surface);
    window.set_size(size.0 as u16, size.1 as u16);
    window.attach_new_buffer();
    window.commit();
    f.double_roundtrip(id);
    tick_until_settled(f);
}

/// `toggle` on and answered, then off and not answered, beside a snapped
/// neighbour; a nudge down; then a client that acks the way off but commits
/// once more at the covering size before the size it was asked for.
fn nudge_down_and_answer_one_frame_late(f: &mut Fixture, id: ClientId, toggle: Action) {
    let beside = (START.0 + ORIGINAL.0 + 12, START.1);
    let (a, surface) = scene(f, id, &[("b", beside, (400, 600))]);
    f.state().execute_action(&toggle);
    f.double_roundtrip(id);
    adopt(f, id, &surface);
    let covering = drawn(&a);
    assert_ne!(covering, ORIGINAL, "precondition: it covers more");
    f.state().execute_action(&toggle);
    assert_eq!(
        last_configured(f, id, &surface),
        ORIGINAL,
        "precondition: the way off asked for the size from before"
    );
    let before = pos(f, &a);
    f.state()
        .execute_action(&Action::NudgeWindow(Direction::Down));
    let nudged = pos(f, &a);
    assert_ne!(nudged, before, "precondition: the nudge moved it");

    ack_with_size(f, id, &surface, (covering.0 as u16, covering.1 as u16));
    assert_eq!(pos(f, &a), nudged, "after the frame at the covering size");
    commit_at(f, id, &surface, ORIGINAL);

    assert_eq!((pos(f, &a), drawn(&a)), (nudged, ORIGINAL));
}

#[test]
fn a_nudge_before_the_client_answers_an_unfill_keeps_the_corner_through_a_late_frame() {
    let (mut f, id) = fixture();
    nudge_down_and_answer_one_frame_late(&mut f, id, Action::FillWindow);
}

#[test]
fn a_nudge_before_the_client_answers_an_unfit_keeps_the_corner_through_a_late_frame() {
    let (mut f, id) = fixture();
    nudge_down_and_answer_one_frame_late(&mut f, id, Action::FitWindow);
}

#[test]
fn an_ipc_move_of_another_window_during_a_drag_caches_its_snap_rect() {
    let (mut f, id) = fixture();
    let (a, _) = scene(&mut f, id, &[("b", (100, 100), (400, 300))]);
    let b = window_by_app_id(&mut f, "b").unwrap();
    f.state()
        .refresh_stable_snap_rect(&StageWindow::Client(b.clone()));
    hold_title_bar_drag(&mut f, &a, pt(60.0, 40.0));
    assert!(
        !f.state().interactive_move.is_empty(),
        "precondition: the drag is live"
    );

    let reply = crate::ipc::dispatch(
        Request::Move {
            window: Some(WindowSelector::AppId("b".into())),
            to: Some((2500, -1700)),
        },
        f.state(),
    );
    assert!(reply.is_ok(), "precondition: the move was accepted");
    assert_ne!(pos(&mut f, &b), (100, 100), "precondition: it moved");

    assert_eq!(cached(&mut f, &b), live(&mut f, &b));
    release(&mut f, &mouse(), BTN_LEFT);
}

#[test]
fn an_ipc_move_of_a_fit_window_drawn_short_of_the_fit_unfits_centred_on_the_point() {
    let (mut f, id) = fixture();
    let (a, surface) = scene(&mut f, id, &[]);
    fit_press(&mut f, id, &surface, cells);
    assert!(f.state().stage.is_fit(&a), "precondition: fit");

    msg_move(&mut f, (1500, -1500));
    fit_press(&mut f, id, &surface, adopt);

    assert_eq!(drawn(&a), ORIGINAL, "precondition: unfit");
    assert_centred(&mut f, &a, (1500.0, 1500.0));
}

#[test]
fn a_fit_window_drawn_short_of_the_fit_sent_to_another_output_unfits_centred_where_it_was_sent() {
    let (mut f, id) = fixture();
    let (a, surface) = scene(&mut f, id, &[]);
    fit_press(&mut f, id, &surface, cells);
    assert!(f.state().stage.is_fit(&a), "precondition: fit");

    send_right(&mut f, &a);
    let sent_to = centre(&mut f, &a);
    fit_press(&mut f, id, &surface, adopt);

    assert_eq!(drawn(&a), ORIGINAL, "precondition: unfit");
    assert_centred(&mut f, &a, sent_to);
}
