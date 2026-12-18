//! Windows that open while another is fullscreen: one whose parents lead to
//! the fullscreen window shows on top of it, any other stays hidden behind it.

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::utils::Point;

use crate::state::output_state;

use super::client::ClientId;
use super::{
    Fixture, adopt_last_configure, keyboard_focus, map_window, server_surface, window_by_app_id,
};

type ClientSurface = wayland_client::protocol::wl_surface::WlSurface;

/// `app_id` mapped and fullscreen on `output`, its client caught up.
fn fullscreen_on(
    f: &mut Fixture,
    output: &Output,
    app_id: &str,
) -> (ClientId, ClientSurface, Window) {
    let id = f.add_client();
    let surface = map_window(f, id, app_id, (800, 600));
    let window = window_by_app_id(f, app_id).unwrap();
    f.state().enter_fullscreen(&window, Some(output.clone()));
    f.double_roundtrip(id);
    adopt_last_configure(f, id, &surface);
    f.double_roundtrip(id);
    (id, surface, window)
}

#[test]
fn a_window_opened_on_the_second_monitor_ignores_the_first_ones_fullscreen() {
    let mut f = Fixture::new();
    let first = f.add_output(1, (1920, 1080));
    let second = f.add_output(2, (1280, 720));
    let (_, _, game) = fullscreen_on(&mut f, &first, "game");
    output_state(&second).camera = Point::from((50_000.0, 0.0));
    f.state().focused_output = Some(second.clone());
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&game)),
        "precondition: the game holds the keyboard"
    );

    let id = f.add_client();
    map_window(&mut f, id, "notes", (400, 300));

    let notes = window_by_app_id(&mut f, "notes").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&notes)));
    let at = f.state().stage.position_of(&notes).unwrap();
    assert!(
        f.state().output_shows_canvas_point(&second, at.to_f64()),
        "it opens in the second monitor's view, not at {at:?}"
    );
    assert_eq!(f.state().fullscreen_window_on(&first), Some(game));
}
