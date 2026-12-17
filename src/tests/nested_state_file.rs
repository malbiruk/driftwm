//! The state file belongs to the session: only the udev backend gets a
//! directory for it (`state_file_dir_for`). An instance without one still
//! feeds its `msg subscribe` clients, which the same writer serves.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use smithay::utils::Point;

use super::Fixture;
use super::real::TempDir;
use crate::ipc::protocol::Request;

/// Lines readable on `stream` right now, without waiting for more.
fn lines_ready(stream: &mut UnixStream) -> usize {
    stream.set_nonblocking(true).unwrap();
    let mut count = 0;
    let mut buf = [0u8; 65536];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => count += buf[..n].iter().filter(|&&b| b == b'\n').count(),
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) => panic!("ipc read error: {e}"),
        }
    }
    count
}

/// Connect a subscriber and drain its acknowledgement and initial snapshot, so
/// any line it reads next was pushed afterwards.
fn subscribe_and_drain(f: &mut Fixture, ipc: &Path) -> UnixStream {
    let mut subscriber = UnixStream::connect(ipc).expect("connect ipc socket");
    let mut line = serde_json::to_vec(&Request::Subscribe).unwrap();
    line.push(b'\n');
    subscriber.write_all(&line).unwrap();
    let mut drained = 0;
    for _ in 0..50 {
        f.pump(1);
        drained += lines_ready(&mut subscriber);
        if drained >= 2 {
            break;
        }
    }
    assert_eq!(drained, 2, "acknowledgement and initial snapshot");
    subscriber
}

/// A fixture with one subscriber that has drained its acknowledgement and
/// initial snapshot, so any line it reads next was pushed by a state change.
fn subscribed_fixture(socket_dir: &TempDir) -> (Fixture, UnixStream) {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let ipc = f.start_ipc(socket_dir.path());
    let subscriber = subscribe_and_drain(&mut f, &ipc);
    (f, subscriber)
}

/// Move the camera, then let the writer's 100 ms file throttle elapse before
/// the render loop would call it.
fn change_state_and_write(f: &mut Fixture) {
    f.state().set_camera(Point::from((700.0, 400.0)));
    std::thread::sleep(Duration::from_millis(110));
    f.state().write_state_file_if_dirty();
}

#[test]
fn the_state_file_is_written_and_removed_in_the_directory_it_is_given() {
    let socket_dir = TempDir::new();
    let state_dir = TempDir::new();
    let (mut f, _subscriber) = subscribed_fixture(&socket_dir);
    f.state().state_file.dir = Some(state_dir.path().to_path_buf());

    change_state_and_write(&mut f);
    let written = std::fs::read_to_string(state_dir.path().join("state")).expect("state file");
    assert!(written.contains("zoom="), "state file content: {written:?}");

    f.state().remove_state_file();
    assert!(!state_dir.path().join("state").exists());
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_write_leaves_only_the_state_file_and_the_removal_leaves_nothing() {
    let socket_dir = TempDir::new();
    let state_dir = TempDir::new();
    let (mut f, _subscriber) = subscribed_fixture(&socket_dir);
    f.state().state_file.dir = Some(state_dir.path().to_path_buf());

    change_state_and_write(&mut f);
    assert_eq!(names_in(state_dir.path()), ["state"]);

    // What an interrupted write of this process leaves behind.
    std::fs::write(
        state_dir
            .path()
            .join(format!("state.{}.tmp", std::process::id())),
        "partial",
    )
    .unwrap();
    f.state().remove_state_file();
    assert!(names_in(state_dir.path()).is_empty());
}

#[test]
fn another_instances_temp_file_is_neither_used_nor_deleted() {
    let socket_dir = TempDir::new();
    let state_dir = TempDir::new();
    let (mut f, _subscriber) = subscribed_fixture(&socket_dir);
    f.state().state_file.dir = Some(state_dir.path().to_path_buf());
    let foreign = [
        state_dir.path().join("state.tmp"),
        state_dir.path().join("state.4000000000.tmp"),
    ];
    for path in &foreign {
        std::fs::write(path, "half-written by someone else").unwrap();
    }

    change_state_and_write(&mut f);
    let written = std::fs::read_to_string(state_dir.path().join("state")).unwrap();
    assert!(written.contains("zoom="), "state file content: {written:?}");
    f.state().remove_state_file();

    for path in &foreign {
        assert_eq!(
            std::fs::read_to_string(path).as_deref().ok(),
            Some("half-written by someone else"),
            "{path:?}"
        );
    }
}

#[test]
fn an_instance_with_no_state_directory_still_feeds_subscribers() {
    let socket_dir = TempDir::new();
    let (mut f, mut subscriber) = subscribed_fixture(&socket_dir);
    assert!(
        f.state().state_file.dir.is_none(),
        "precondition: no directory"
    );

    change_state_and_write(&mut f);

    assert_eq!(
        lines_ready(&mut subscriber),
        1,
        "the subscriber must get the change"
    );
}

/// A client that subscribes after the last broadcast, with nothing changed
/// since, holds the state from its snapshot: the next broadcast of that same
/// state sends it nothing.
#[test]
fn a_later_subscriber_gets_no_repeat_of_the_state_its_snapshot_holds() {
    let socket_dir = TempDir::new();
    let (mut f, mut first) = subscribed_fixture(&socket_dir);
    change_state_and_write(&mut f);
    assert_eq!(
        lines_ready(&mut first),
        1,
        "precondition: the change went out"
    );

    let mut second = subscribe_and_drain(&mut f, &socket_dir.path().join("ipc.sock"));
    crate::ipc::broadcast_state_event(f.state());

    assert_eq!(lines_ready(&mut second), 0);
}
