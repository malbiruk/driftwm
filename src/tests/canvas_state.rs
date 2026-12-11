//! `msg state` and its subscription events report the canvas: the
//! `[canvas] size` mode and, when the canvas has edges, its rect as a
//! window's frame is reported, by its centre (Y-up) and size.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::real::TempDir;
use super::{Fixture, config};
use crate::ipc::dispatch;
use crate::ipc::protocol::Request;

fn fixture(toml: &str) -> Fixture {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    f
}

/// The `canvas` value of the `state` reply as it goes over the wire.
fn canvas_in_state_reply(toml: &str) -> Value {
    let mut f = fixture(toml);
    let reply = dispatch(Request::State, f.state());
    serde_json::to_value(&reply).unwrap()["Ok"]["State"]["canvas"].clone()
}

/// The first event a new subscriber is sent, parsed.
fn first_event(f: &mut Fixture, ipc: &Path) -> Value {
    let mut stream = UnixStream::connect(ipc).expect("connect ipc socket");
    let mut request = serde_json::to_vec(&Request::Subscribe).unwrap();
    request.push(b'\n');
    stream.write_all(&request).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();

    let mut reader = BufReader::new(stream);
    let mut lines = Vec::new();
    let mut line = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while lines.len() < 2 {
        f.pump(1);
        match reader.read_line(&mut line) {
            Ok(0) => panic!("the subscription closed after {lines:?}"),
            Ok(_) => lines.push(std::mem::take(&mut line)),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                assert!(Instant::now() < deadline, "no event after {lines:?}");
            }
            Err(e) => panic!("ipc read error: {e}"),
        }
    }
    drop(reader);
    // Let the server see the subscriber go before the fixture's leak check.
    f.pump(2);
    serde_json::from_str(lines[1].trim_end()).expect("parse the event")
}

#[test]
fn with_nothing_configured_the_canvas_reads_infinite() {
    assert_eq!(canvas_in_state_reply(""), json!({ "mode": "Infinite" }));
    assert_eq!(
        canvas_in_state_reply("[canvas]\nsize = \"infinite\"\n"),
        json!({ "mode": "Infinite" })
    );
}

#[test]
fn a_fixed_size_reports_its_rect_centred_on_the_origin() {
    for (size, reported) in [
        ("[4000, 3000]", json!([4000, 3000])),
        ("[4001, 3001]", json!([4001, 3001])),
        (
            "[9e15, 9e15]",
            json!([9_000_000_000_000_000_i64, 9_000_000_000_000_000_i64]),
        ),
    ] {
        assert_eq!(
            canvas_in_state_reply(&format!("[canvas]\nsize = {size}\n")),
            json!({ "mode": "Fixed", "position": [0, 0], "size": reported }),
            "{size}"
        );
    }
}

/// With no window the box is the monitor round home; a window far out moves
/// it, and so does `msg move`.
#[test]
fn the_windows_mode_reports_the_box_and_it_follows_a_move() {
    let mut f = fixture("[canvas]\nsize = \"windows\"\n");
    let canvas = |f: &mut Fixture| {
        let reply = dispatch(Request::State, f.state());
        serde_json::to_value(&reply).unwrap()["Ok"]["State"]["canvas"].clone()
    };
    assert_eq!(
        canvas(&mut f),
        json!({ "mode": "Windows", "position": [0, 0], "size": [1920, 1080] })
    );

    let id = f.add_client();
    super::map_window(&mut f, id, "w", (400, 300));
    let w = super::window_by_app_id(&mut f, "w").unwrap();
    f.state().map_window(
        crate::state::StageWindow::Client(w.clone()),
        (1000, 500),
        true,
    );
    assert_eq!(
        canvas(&mut f),
        json!({ "mode": "Windows", "position": [1200, -650], "size": [1920, 1080] })
    );

    let wid = f.state().stage.id_of(&w).unwrap().0;
    dispatch(
        Request::Move {
            window: Some(crate::ipc::protocol::WindowSelector::Id(wid)),
            to: Some((3000, 0)),
        },
        f.state(),
    )
    .unwrap();
    assert_eq!(
        canvas(&mut f),
        json!({ "mode": "Windows", "position": [3000, 0], "size": [1920, 1080] })
    );
}

#[test]
fn a_subscription_event_carries_the_canvas() {
    let temp = TempDir::new();
    let mut f = fixture("[canvas]\nsize = [4000, 3000]\n");
    let ipc = f.start_ipc(temp.path());

    let event = first_event(&mut f, &ipc);

    assert_eq!(
        event["State"]["canvas"],
        json!({ "mode": "Fixed", "position": [0, 0], "size": [4000, 3000] })
    );
}
