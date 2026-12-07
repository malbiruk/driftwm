//! Closing a window while it is fit. A snapped fit pushes the window's cluster
//! aside, and the unfit that brings it home never runs for a window that goes
//! away, so the close pulls the cluster back the way the unfit would. A suspend
//! leaves it, since the stand-in keeps the fitted spot, and a close that pushed
//! nothing moves nothing: closes don't tidy gaps.

use driftwm::config::Action;
use driftwm::desktop_entry::DesktopEntryCache;
use smithay::desktop::Window;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use wayland_client::protocol::wl_surface::WlSurface;

use crate::state::StageWindow;

use super::client::ClientId;
use super::real::TempDir;
use super::{
    Fixture, PositionOfI32, adopt_last_configure, end_grab, install_client_resize_grab, map_window,
    motion, park_view, settle, tick_until_settled, window_by_app_id,
};

/// Map `app_id` at `size` and park it at canvas `pos`.
fn map_at(
    f: &mut Fixture,
    id: ClientId,
    app_id: &str,
    size: (u16, u16),
    pos: (i32, i32),
) -> (WlSurface, Window) {
    let surface = map_window(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), pos, false);
    (surface, window)
}

/// Client-initiated close, driven to the server.
fn client_close(f: &mut Fixture, id: ClientId, surface: &WlSurface) {
    f.client(id).window(surface).destroy();
    f.roundtrip(id);
    f.dispatch();
}

fn position(f: &mut Fixture, window: &Window) -> Point<i32, Logical> {
    f.state().stage.position_of_i32(window).unwrap()
}

/// `primary` (400x300) with `neighbour` (300x300) docked a gap to its right.
/// Returns the primary's surface, both windows, and where the neighbour docked.
fn docked_pair(f: &mut Fixture, id: ClientId) -> (WlSurface, Window, Window, Point<i32, Logical>) {
    let gap = f.state().config.snap_gap as i32;
    let (surface, primary) = map_at(f, id, "primary", (400, 300), (900, 300));
    let (_, neighbour) = map_at(f, id, "neighbour", (300, 300), (900 + 400 + gap, 300));
    settle(f);
    tick_until_settled(f);
    let docked = position(f, &neighbour);
    (surface, primary, neighbour, docked)
}

/// Run a fit to completion: the configure acked and the camera landed.
fn fit_and_settle(f: &mut Fixture, id: ClientId, surface: &WlSurface, snapped: bool, w: &Window) {
    if snapped {
        f.state().fit_window_snapped(w);
    } else {
        f.state().fit_window(w);
    }
    f.double_roundtrip(id);
    adopt_last_configure(f, id, surface);
    settle(f);
    tick_until_settled(f);
}

#[test]
fn closing_a_snapped_fit_window_pulls_its_neighbour_back() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let (surface, primary, neighbour, docked) = docked_pair(&mut f, id);
    fit_and_settle(&mut f, id, &surface, true, &primary);
    assert_ne!(
        position(&mut f, &neighbour),
        docked,
        "precondition: the fit pushed the neighbour aside"
    );
    // Zoomed out so the pushed neighbour is on screen: an element that starts
    // off screen moves without a slide.
    f.state().with_output_state(|os| {
        os.zoom = 0.5;
        os.camera = Point::from((0.0, -500.0));
    });

    client_close(&mut f, id, &surface);

    assert_eq!(
        position(&mut f, &neighbour),
        docked,
        "the close pulled the neighbour back to where it docked"
    );
    let eid = f
        .state()
        .stage
        .id_of(&StageWindow::Client(neighbour))
        .unwrap();
    assert!(
        f.state().window_animations.generation_of(eid).is_some(),
        "and it slides back rather than jumping"
    );
}

/// After the fit, a drag on the left neighbour's right edge pushes the fit
/// window right, wavering on the way. The close finds the cluster around where
/// the window was pushed to: the left neighbour comes back to where it docked,
/// the right one to where it docked plus the push.
#[test]
fn closing_a_snapped_fit_window_a_drag_pushed_pulls_its_neighbours_back() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    let gap = f.state().config.snap_gap as i32;
    let id = f.add_client();
    let (left_surface, left) = map_at(&mut f, id, "left", (400, 300), (400, 300));
    let (surface, primary) = map_at(&mut f, id, "primary", (400, 300), (800 + gap, 300));
    let (_, right) = map_at(&mut f, id, "right", (300, 300), (1200 + 2 * gap, 300));
    settle(&mut f);
    tick_until_settled(&mut f);
    let docked = (position(&mut f, &left), position(&mut f, &right));
    fit_and_settle(&mut f, id, &surface, true, &primary);
    assert_ne!(
        (position(&mut f, &left), position(&mut f, &right)),
        docked,
        "precondition: the fit pushed both neighbours aside"
    );
    // The fit pushed the left neighbour off screen; the grab needs its edge on.
    park_view(&mut f, Point::from((-500.0, 0.0)), 1.0);
    let edge_x = f64::from(position(&mut f, &left).x + 400);
    let edge = ResizeEdge::Right;
    let cluster = f
        .state()
        .cluster_snapshot_for_resize(&StageWindow::Client(left.clone()), edge);
    install_client_resize_grab(
        &mut f,
        &left,
        edge,
        Point::from((edge_x, 450.0)),
        output,
        cluster,
    );
    let before = position(&mut f, &primary);
    for dx in [50.0, 100.0, 80.0, 120.0] {
        motion(&mut f, Point::from((edge_x + dx, 450.0)));
    }
    end_grab(&mut f);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &left_surface);
    let pushed_by = position(&mut f, &primary) - before;
    assert_eq!(
        pushed_by,
        Point::from((120, 0)),
        "precondition: the drag pushed the fit window"
    );

    client_close(&mut f, id, &surface);

    assert_eq!(
        (position(&mut f, &left), position(&mut f, &right)),
        (docked.0, docked.1 + pushed_by)
    );
}

/// Under the defaults, an app that opens maximized is placed beside the
/// focused window and its queued maximize fits the cluster, pushing that window
/// aside. Closing the app puts it back.
#[test]
fn closing_an_app_that_opened_maximized_puts_its_neighbour_back() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    map_window(&mut f, id, "terminal", (600, 400));
    let terminal = window_by_app_id(&mut f, "terminal").unwrap();
    settle(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&terminal, serial);
    let before = position(&mut f, &terminal);

    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("browser");
    window.set_maximized();
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_size(800, 600);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    settle(&mut f);
    assert_ne!(
        position(&mut f, &terminal),
        before,
        "precondition: the browser's maximize pushed the terminal aside"
    );

    client_close(&mut f, id, &surface);

    assert_eq!(position(&mut f, &terminal), before);
}

#[test]
fn closing_an_initially_maximized_window_leaves_later_neighbours_in_place() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();

    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("browser");
    window.set_maximized();
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_size(800, 600);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    settle(&mut f);

    let browser = window_by_app_id(&mut f, "browser").unwrap();
    map_window(&mut f, id, "terminal", (600, 400));
    let terminal = window_by_app_id(&mut f, "terminal").unwrap();
    settle(&mut f);
    let before = position(&mut f, &terminal);
    let browser_rect = f
        .state()
        .visual_frame_rect(&StageWindow::Client(browser))
        .unwrap();
    let terminal_rect = f
        .state()
        .visual_frame_rect(&StageWindow::Client(terminal.clone()))
        .unwrap();
    assert!(
        driftwm::layout::cluster::adjacent_side(
            &browser_rect,
            &terminal_rect,
            f.state().config.snap_gap
        )
        .is_some(),
        "the terminal docked against the maximized browser"
    );

    client_close(&mut f, id, &surface);

    assert_eq!(
        position(&mut f, &terminal),
        before,
        "the browser never pushed this terminal, so closing must not pull it back"
    );
}

#[test]
fn suspending_a_snapped_fit_window_leaves_its_neighbour_where_the_fit_put_it() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    std::fs::write(
        tmp.path().join("primary.desktop"),
        "[Desktop Entry]\nType=Application\nName=primary\nExec=primary\n",
    )
    .unwrap();
    f.state().desktop_entry_cache = Some(DesktopEntryCache::new(vec![tmp.path().to_path_buf()]));
    let id = f.add_client();
    let (surface, primary, neighbour, _) = docked_pair(&mut f, id);
    fit_and_settle(&mut f, id, &surface, true, &primary);
    let pushed = position(&mut f, &neighbour);

    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, id, &surface);

    assert!(
        f.state().stage.windows().any(|w| w.suspended().is_some()),
        "precondition: a stand-in took the window's place"
    );
    assert_eq!(
        position(&mut f, &neighbour),
        pushed,
        "the stand-in keeps the fitted spot, so the neighbour stays clear of it"
    );
}

#[test]
fn closing_an_unfit_window_leaves_the_gap() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let (surface, _, neighbour, docked) = docked_pair(&mut f, id);

    client_close(&mut f, id, &surface);

    assert_eq!(position(&mut f, &neighbour), docked);
}

/// A plain fit pushes nothing, so its close pulls nothing — not even a window
/// docked against the fitted window afterwards.
#[test]
fn closing_a_plain_fit_window_leaves_a_window_docked_to_it() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let gap = f.state().config.snap_gap as i32;
    let id = f.add_client();
    let (surface, primary) = map_at(&mut f, id, "primary", (400, 300), (900, 300));
    fit_and_settle(&mut f, id, &surface, false, &primary);
    let fit_loc = position(&mut f, &primary);
    let fit_size = crate::state::configured_window_size(&primary);
    let (_, neighbour) = map_at(
        &mut f,
        id,
        "neighbour",
        (300, 300),
        (fit_loc.x + fit_size.w + gap, fit_loc.y),
    );
    tick_until_settled(&mut f);
    let docked = position(&mut f, &neighbour);

    client_close(&mut f, id, &surface);

    assert_eq!(position(&mut f, &neighbour), docked);
}

/// A fit window that went fullscreen is still fit underneath, and its close
/// still owes the cluster the fit pushed.
#[test]
fn closing_a_fit_window_from_fullscreen_pulls_its_neighbour_back() {
    let mut f = Fixture::new();
    let output = f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let id = f.add_client();
    let (surface, primary, neighbour, docked) = docked_pair(&mut f, id);
    fit_and_settle(&mut f, id, &surface, true, &primary);
    f.state().enter_fullscreen(&primary, Some(output));
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    assert_ne!(
        position(&mut f, &neighbour),
        docked,
        "precondition: the fit pushed the neighbour aside"
    );

    client_close(&mut f, id, &surface);

    assert_eq!(position(&mut f, &neighbour), docked);
}

/// A client that disconnects instead of closing has its title bar torn down
/// before the close runs; the neighbour docked against that bar comes back
/// with the rest.
#[test]
fn a_disconnect_pulls_back_the_neighbour_docked_above_the_title_bar() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    let gap = f.state().config.snap_gap as i32;
    let bar = f.state().config.decorations.title_bar_height;
    let app = f.add_client();
    let (surface, primary) = map_at(&mut f, app, "primary", (400, 300), (900, 300));
    super::give_ssd(&mut f, &primary);
    let other = f.add_client();
    let (_, neighbour) = map_at(
        &mut f,
        other,
        "neighbour",
        (300, 300),
        (900, 300 - bar - gap - 300),
    );
    settle(&mut f);
    tick_until_settled(&mut f);
    let docked = position(&mut f, &neighbour);
    fit_and_settle(&mut f, app, &surface, true, &primary);
    assert_ne!(
        position(&mut f, &neighbour),
        docked,
        "precondition: the fit pushed the neighbour aside"
    );

    f.kill_client(app);
    f.pump(3);

    assert_eq!(position(&mut f, &neighbour), docked);
}
