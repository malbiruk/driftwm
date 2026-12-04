//! A toplevel is staged when its client creates it but placed on its first
//! sized commit. Until then its position and size are provisional, so `state`
//! does not list it and the `move` / `resize` reads refuse it.

use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response, WindowSelector};

use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;

use super::relaunch::{begin_window, finish_window};
use super::{Fixture, window_by_app_id};

const CLIENT_SIZE: (u16, u16) = (400, 300);

fn by_app_id() -> Option<WindowSelector> {
    Some(WindowSelector::AppId("probe".into()))
}

fn state_windows(f: &mut Fixture) -> Vec<(String, [i32; 2])> {
    match dispatch(Request::State, f.state()) {
        Ok(Response::State(info)) => info
            .windows
            .into_iter()
            .map(|w| (w.app_id, w.size))
            .collect(),
        other => panic!("expected a State reply, got {other:?}"),
    }
}

/// A fixture with one toplevel created and committed without a buffer.
fn unplaced() -> (Fixture, super::client::ClientId, ClientSurface) {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let cid = f.add_client();
    let surface = begin_window(&mut f, cid, "probe");
    assert!(
        window_by_app_id(&mut f, "probe").is_some(),
        "precondition: the window is staged"
    );
    (f, cid, surface)
}

#[test]
fn inventory_omits_a_window_until_its_first_sized_commit() {
    let (mut f, _, _) = unplaced();
    assert!(f.state().window_inventory().is_empty());
}

#[test]
fn state_reply_omits_a_window_until_its_first_sized_commit() {
    let (mut f, _, _) = unplaced();
    assert!(state_windows(&mut f).is_empty());
}

#[test]
fn state_lists_a_placed_window_at_the_clients_size() {
    let (mut f, cid, surface) = unplaced();
    finish_window(&mut f, cid, &surface, CLIENT_SIZE);

    let size = i32::from(CLIENT_SIZE.0);
    let height = i32::from(CLIENT_SIZE.1);
    assert_eq!(
        state_windows(&mut f),
        vec![("probe".to_string(), [size, height])]
    );
}

#[test]
fn state_position_matches_move_read_once_placed() {
    let (mut f, cid, surface) = unplaced();
    finish_window(&mut f, cid, &surface, CLIENT_SIZE);

    let listed = f.state().window_inventory()[0].position;
    assert_eq!(
        dispatch(
            Request::Move {
                window: by_app_id(),
                to: None
            },
            f.state()
        ),
        Ok(Response::Position {
            x: listed[0],
            y: listed[1]
        })
    );
}

#[test]
fn move_read_refuses_a_window_before_its_first_sized_commit() {
    let (mut f, _, _) = unplaced();
    let reply = dispatch(
        Request::Move {
            window: by_app_id(),
            to: None,
        },
        f.state(),
    );
    assert_eq!(reply, Err("this window is not on screen yet".to_string()));
}

#[test]
fn resize_read_refuses_a_window_before_its_first_sized_commit() {
    let (mut f, _, _) = unplaced();
    let reply = dispatch(
        Request::Resize {
            window: by_app_id(),
            to: None,
        },
        f.state(),
    );
    assert_eq!(reply, Err("this window is not on screen yet".to_string()));
}

#[test]
fn resize_read_answers_the_clients_size_once_placed() {
    let (mut f, cid, surface) = unplaced();
    finish_window(&mut f, cid, &surface, CLIENT_SIZE);

    let reply = dispatch(
        Request::Resize {
            window: by_app_id(),
            to: None,
        },
        f.state(),
    );
    assert_eq!(
        reply,
        Ok(Response::Size {
            width: i32::from(CLIENT_SIZE.0),
            height: i32::from(CLIENT_SIZE.1)
        })
    );
}
