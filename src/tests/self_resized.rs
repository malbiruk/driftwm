//! A window that takes another size by itself after driftwm has sized it, as a
//! game does with its resolution. A view that goes to it, and a search that
//! measures to it, take the size it has. Until the client has answered the last
//! size it was sent, that one counts.

use driftwm::config::{Action, Direction};
use driftwm::window_ext::WindowExt;
use smithay::desktop::Window;
use smithay::utils::{Point, SERIAL_COUNTER, Size};
use wayland_client::protocol::wl_surface::WlSurface;

use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, WindowSelector};
use crate::state::{StageWindow, configured_window_size};

use super::client::ClientId;
use super::resize_ipc::client_resizes_itself;
use super::{
    Fixture, ack_but_keep_size, ack_with_size, adopt_last_configure, config, last_configured,
    map_window, park_view, settle, tick_until_settled, window_by_app_id,
};

const LOC: (i32, i32) = (300, 200);

/// Left, top, right and bottom on the 1920x1080 screen.
type Edges = (f64, f64, f64, f64);

/// Something that sends the view to a window.
type Go = fn(&mut Fixture, &Window);

fn window_at(
    f: &mut Fixture,
    id: ClientId,
    app_id: &str,
    loc: (i32, i32),
    size: (u16, u16),
) -> (Window, WlSurface) {
    let surface = map_window(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    put_at(f, &window, loc);
    (window, surface)
}

fn put_at(f: &mut Fixture, window: &Window, loc: (i32, i32)) {
    let element = StageWindow::Client(window.clone());
    f.state().map_window(element.clone(), loc, false);
    f.state().refresh_stable_snap_rect(&element);
}

/// A window at `loc` that driftwm has put back to `asked` after `toggled`, and
/// that has then taken the size `own`.
fn self_resized_at(
    f: &mut Fixture,
    toggled: &Action,
    loc: (i32, i32),
    asked: (u16, u16),
    own: (u16, u16),
) -> (Window, ClientId, WlSurface) {
    let id = f.add_client();
    let (game, surface) = window_at(f, id, "game", loc, asked);
    focus(f, &game);
    for _ in 0..2 {
        f.state().execute_action(toggled);
        f.double_roundtrip(id);
        adopt_last_configure(f, id, &surface);
    }
    client_resizes_itself(f, id, &surface, own);
    put_at(f, &game, loc);
    assert_eq!(configured_window_size(&game), size(asked), "precondition");
    assert_eq!(game.geometry().size, size(own), "precondition");
    tick_until_settled(f);
    settle(f);
    (game, id, surface)
}

fn size((w, h): (u16, u16)) -> Size<i32, smithay::utils::Logical> {
    Size::from((i32::from(w), i32::from(h)))
}

/// Give `window` the focus and leave the view alone.
fn focus(f: &mut Fixture, window: &Window) {
    f.state()
        .raise_and_focus(window, SERIAL_COUNTER.next_serial());
}

fn focused(f: &mut Fixture) -> Option<String> {
    f.state().focused_window()?.app_id_or_class()
}

/// Where the view shows `window` once it has landed.
fn on_screen(f: &mut Fixture, window: &Window) -> Edges {
    settle(f);
    let element = StageWindow::Client(window.clone());
    let frame = f.state().visual_frame_rect(&element).unwrap();
    let (camera, zoom) = (f.state().camera(), f.state().zoom());
    (
        (frame.x_low - camera.x) * zoom,
        (frame.y_low - camera.y) * zoom,
        (frame.x_high - camera.x) * zoom,
        (frame.y_high - camera.y) * zoom,
    )
}

fn center_window(f: &mut Fixture, window: &Window) {
    focus(f, window);
    f.state().execute_action(&Action::CenterWindow);
}

fn alt_tab(f: &mut Fixture, _window: &Window) {
    f.state()
        .execute_action(&Action::CycleWindows { backward: false });
}

fn msg_focus(f: &mut Fixture, window: &Window) {
    let id = f.state().stage.id_of(window).unwrap().0;
    dispatch(Request::Focus(Some(WindowSelector::Id(id))), f.state()).unwrap();
}

fn msg_resize(f: &mut Fixture, window: &Window, (w, h): (u16, u16)) {
    let id = f.state().stage.id_of(window).unwrap().0;
    let request = Request::Resize {
        window: Some(WindowSelector::Id(id)),
        to: Some((i32::from(w), i32::from(h))),
    };
    dispatch(request, f.state()).unwrap();
}

/// What asks a window for another size.
#[derive(Clone, Copy, Debug)]
enum Asked {
    FullscreenExit,
    MsgResize,
}

impl Asked {
    /// The size the window draws, and the one it is asked for.
    fn sizes(self) -> ((u16, u16), (u16, u16)) {
        match self {
            Asked::FullscreenExit => ((1920, 1080), (800, 600)),
            Asked::MsgResize => ((640, 480), (1600, 900)),
        }
    }
}

/// A window whose client has acked the size it was asked for and has drawn the
/// old one once more. The focus and the view are at `editor`, far off.
fn acked_but_not_drawn(f: &mut Fixture, asked: Asked) -> (Window, ClientId, WlSurface, Window) {
    let id = f.add_client();
    let (editor, _) = window_at(f, id, "editor", (9000, 0), (400, 300));
    let id = f.add_client();
    let (game, surface) = match asked {
        Asked::FullscreenExit => {
            let (game, surface) = window_at(f, id, "game", LOC, asked.sizes().1);
            focus(f, &game);
            f.state().execute_action(&Action::ToggleFullscreen);
            f.double_roundtrip(id);
            adopt_last_configure(f, id, &surface);
            f.state().execute_action(&Action::ToggleFullscreen);
            (game, surface)
        }
        Asked::MsgResize => {
            let (game, surface) = window_at(f, id, "game", LOC, asked.sizes().0);
            focus(f, &game);
            msg_resize(f, &game, asked.sizes().1);
            (game, surface)
        }
    };
    ack_but_keep_size(f, id, &surface);
    let (old, new) = asked.sizes();
    assert_eq!(game.geometry().size, size(old), "precondition");
    assert_eq!(configured_window_size(&game), size(new), "precondition");
    focus(f, &editor);
    park_view(f, Point::from((9000.0, 0.0)), 1.0);
    (game, id, surface, editor)
}

/// The place of a window of this size in the middle of the screen.
fn middle((w, h): (u16, u16)) -> Edges {
    let (x, y) = ((1920.0 - f64::from(w)) / 2.0, (1080.0 - f64::from(h)) / 2.0);
    (x, y, x + f64::from(w), y + f64::from(h))
}

#[test]
fn a_window_that_acks_before_it_draws_ends_in_the_middle() {
    let ways: [(&str, Go); 3] = [
        ("center-window", center_window),
        ("Alt+Tab", alt_tab),
        ("msg focus", msg_focus),
    ];
    let mut off = Vec::new();
    for asked in [Asked::FullscreenExit, Asked::MsgResize] {
        for (way, go) in ways {
            let mut f = Fixture::new();
            f.add_output(1, (1920, 1080));
            f.skip_baseline_check();
            let (game, id, surface, editor) = acked_but_not_drawn(&mut f, asked);
            let (_, new) = asked.sizes();

            go(&mut f, &game);
            client_resizes_itself(&mut f, id, &surface, new);
            assert_eq!(focused(&mut f).as_deref(), Some("game"));
            let first = on_screen(&mut f, &game);
            focus(&mut f, &editor);
            go(&mut f, &game);
            let second = on_screen(&mut f, &game);

            if (first, second) != (middle(new), middle(new)) {
                off.push((asked, way, first, second));
            }
        }
    }
    assert!(off.is_empty(), "{off:#?}");
}

/// The old size is the app's own once it has drawn the one asked for.
#[test]
fn a_window_back_at_the_size_it_had_before_the_request_is_centred_at_that() {
    for asked in [Asked::FullscreenExit, Asked::MsgResize] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        f.skip_baseline_check();
        let (game, id, surface, _) = acked_but_not_drawn(&mut f, asked);
        let (old, new) = asked.sizes();

        for own in [new, (1000, 700), old] {
            client_resizes_itself(&mut f, id, &surface, own);
            center_window(&mut f, &game);
            assert_eq!(
                on_screen(&mut f, &game),
                middle(own),
                "{asked:?}, own {own:?}"
            );
        }
    }
}

/// The ack of the first request has the size of the second one too.
#[test]
fn a_size_asked_for_again_after_the_app_took_another_counts_before_it_is_drawn() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let (game, surface) = window_at(&mut f, id, "game", LOC, (800, 600));
    msg_resize(&mut f, &game, (640, 480));
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    client_resizes_itself(&mut f, id, &surface, (1600, 900));

    msg_resize(&mut f, &game, (640, 480));
    center_window(&mut f, &game);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);

    assert_eq!(on_screen(&mut f, &game), middle((640, 480)));
}

#[test]
fn every_way_to_a_window_that_resized_itself_puts_all_of_it_in_the_middle() {
    let grown = ((640, 480), (1600, 900), (160.0, 90.0, 1760.0, 990.0));
    let shrunk = ((1600, 900), (640, 480), (640.0, 300.0, 1280.0, 780.0));
    let ways: [(&str, Go); 3] = [
        ("center-window", center_window),
        ("Alt+Tab", alt_tab),
        ("msg focus", msg_focus),
    ];
    for toggled in [Action::ToggleFullscreen, Action::FitWindow] {
        for (asked, own, middle) in [grown, shrunk] {
            for (way, go) in ways {
                let mut f = Fixture::new();
                f.add_output(1, (1920, 1080));
                f.skip_baseline_check();
                let (game, ..) = self_resized_at(&mut f, &toggled, LOC, asked, own);
                let id = f.add_client();
                let (editor, _) = window_at(&mut f, id, "editor", (9000, 0), (400, 300));
                park_view(&mut f, Point::from((9000.0, 0.0)), 1.0);

                for request in ["first", "second"] {
                    focus(&mut f, &editor);
                    go(&mut f, &game);
                    assert_eq!(focused(&mut f).as_deref(), Some("game"));
                    assert_eq!(
                        on_screen(&mut f, &game),
                        middle,
                        "{way} after {toggled:?}, asked {asked:?}, own {own:?}, {request} request"
                    );
                }
            }
        }
    }
}

/// 1910 px leave no room for the two gaps, so that window is centred across.
#[test]
fn focus_placement_keeps_the_gap_to_the_edges_the_window_has() {
    for (placement, asked, own, place) in [
        (
            "top-left",
            (640, 480),
            (1910, 900),
            (5.0, 12.0, 1915.0, 912.0),
        ),
        (
            "top-left",
            (1910, 900),
            (640, 480),
            (12.0, 12.0, 652.0, 492.0),
        ),
        (
            "bottom-right",
            (640, 480),
            (1600, 900),
            (308.0, 168.0, 1908.0, 1068.0),
        ),
    ] {
        let mut f = Fixture::with_config(config(&format!(
            "focus_placement = \"{placement}\"\n[snap]\nouter_gap = 12.0\n"
        )));
        f.add_output(1, (1920, 1080));
        f.skip_baseline_check();
        let (game, ..) = self_resized_at(&mut f, &Action::ToggleFullscreen, LOC, asked, own);
        park_view(&mut f, Point::from((9000.0, 0.0)), 1.0);

        center_window(&mut f, &game);

        assert_eq!(on_screen(&mut f, &game), place, "{placement}, own {own:?}");
    }
}

#[test]
fn focus_nearest_pans_just_far_enough_for_the_size_the_window_has() {
    for (asked, own) in [((300, 200), (700, 200)), ((700, 200), (300, 200))] {
        let mut f = Fixture::with_config(config("[snap]\ngap = 12.0\nouter_gap = 20.0\n"));
        f.add_output(1, (1920, 1080));
        f.skip_baseline_check();
        let (game, ..) =
            self_resized_at(&mut f, &Action::ToggleFullscreen, (1750, 440), asked, own);
        let id = f.add_client();
        let (editor, _) = window_at(&mut f, id, "editor", (1438, 440), (300, 200));
        park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
        focus(&mut f, &editor);

        f.state()
            .execute_action(&Action::FocusNearest(Direction::Right));

        assert_eq!(focused(&mut f).as_deref(), Some("game"));
        let (.., right, _) = on_screen(&mut f, &game);
        assert_eq!(right, 1900.0, "asked {asked:?}, own {own:?}");
    }
}

/// `center-window` before a terminal has answered the end of its fullscreen goes
/// where the restored window will be. The terminal then takes whole cells of it
/// and stays around the same middle, so asking again moves nothing.
#[test]
fn a_terminal_asked_for_before_and_after_its_answer_stays_in_the_middle() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let (term, surface) = window_at(&mut f, id, "term", LOC, (800, 600));
    focus(&mut f, &term);
    f.state().execute_action(&Action::ToggleFullscreen);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);

    f.state().execute_action(&Action::ToggleFullscreen);
    f.state().execute_action(&Action::CenterWindow);
    let landing = f.state().landing_view();
    ack_with_size(&mut f, id, &surface, (792, 594));
    assert_eq!(on_screen(&mut f, &term), (564.0, 243.0, 1356.0, 837.0));

    f.state().execute_action(&Action::CenterWindow);
    assert_eq!(f.state().landing_view(), landing);
}

/// Its border hangs past the screen, so `Alt+Tab` never finds it whole and parks
/// it each time.
#[test]
fn a_maximized_terminal_a_part_of_a_cell_short_keeps_the_view_of_the_fit() {
    let mut f = Fixture::with_config(config("[decorations]\nborder_width = 4\n"));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let (editor, _) = window_at(&mut f, id, "editor", (9000, 0), (400, 300));
    let id = f.add_client();
    let (term, surface) = window_at(&mut f, id, "term", LOC, (800, 600));
    focus(&mut f, &term);
    f.state().execute_action(&Action::FitWindow);
    ack_with_size(&mut f, id, &surface, (1912, 1070));
    tick_until_settled(&mut f);
    settle(&mut f);
    let fitted = f.state().landing_view();

    for go in [alt_tab, center_window] {
        focus(&mut f, &editor);
        go(&mut f, &term);
        assert_eq!(focused(&mut f).as_deref(), Some("term"));
        assert_eq!(f.state().landing_view(), fitted);
    }
}

/// The client still draws the fullscreen size at the place the window goes back
/// to, whose middle lies beyond the neighbour.
#[test]
fn a_step_right_behind_a_fullscreen_exit_starts_from_the_restored_window() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let (_right, _) = window_at(&mut f, id, "right", (700, 200), (300, 200));
    let (game, surface) = window_at(&mut f, id, "game", LOC, (300, 200));
    park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
    focus(&mut f, &game);
    f.state().execute_action(&Action::ToggleFullscreen);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);

    f.state()
        .execute_action(&Action::CenterNearest(Direction::Right));

    assert_eq!(focused(&mut f).as_deref(), Some("right"));
}

/// The last used window is out of view, so the focus goes to the nearest one in
/// view, from middle to middle.
#[test]
fn the_focus_after_a_close_goes_by_the_middle_each_window_has() {
    let ordinary = (200, 200);
    for (game_at, own, others, closes, nearest) in [
        (
            (400, 400),
            (800, 200),
            [(0, 400), (1300, 400)],
            "game",
            "right",
        ),
        (
            (1100, 400),
            (1600, 200),
            [(100, 400), (800, 400)],
            "right",
            "left",
        ),
    ] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        f.skip_baseline_check();
        let toggled = Action::ToggleFullscreen;
        let mut closing = self_resized_at(&mut f, &toggled, game_at, ordinary, own);
        for (app_id, loc) in [
            ("left", others[0]),
            ("right", others[1]),
            ("far", (9000, 0)),
        ] {
            let id = f.add_client();
            let (window, surface) = window_at(&mut f, id, app_id, loc, ordinary);
            focus(&mut f, &window);
            if app_id == closes {
                closing = (window, id, surface);
            }
        }
        park_view(&mut f, Point::from((0.0, 0.0)), 1.0);
        let (window, id, surface) = closing;
        focus(&mut f, &window);

        f.client(id).window(&surface).destroy();
        f.double_roundtrip(id);

        assert_eq!(focused(&mut f).as_deref(), Some(nearest), "{closes} closed");
    }
}

/// The app opens at its own size whatever its rule says.
#[test]
fn a_window_that_did_not_take_the_size_of_its_rule_is_centred_at_its_own() {
    let mut f = Fixture::with_config(config(
        "[[window_rules]]\napp_id = \"game\"\nsize = [640, 480]\n",
    ));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let (game, _) = window_at(&mut f, id, "game", LOC, (1600, 900));
    assert_eq!(configured_window_size(&game), size((640, 480)));
    park_view(&mut f, Point::from((9000.0, 0.0)), 1.0);

    center_window(&mut f, &game);

    assert_eq!(on_screen(&mut f, &game), (160.0, 90.0, 1760.0, 990.0));
}

/// The size on record comes from driftwm: the configure of a map leaves it to
/// the client.
#[test]
fn a_window_that_driftwm_never_sized_has_no_other_size_on_record() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let (game, surface) = window_at(&mut f, id, "game", LOC, (640, 480));
    assert_eq!(last_configured(&mut f, id, &surface), (0, 0));

    client_resizes_itself(&mut f, id, &surface, (1600, 900));

    assert_eq!(configured_window_size(&game), size((1600, 900)));
    park_view(&mut f, Point::from((9000.0, 0.0)), 1.0);
    center_window(&mut f, &game);
    assert_eq!(on_screen(&mut f, &game), (160.0, 90.0, 1760.0, 990.0));
}
