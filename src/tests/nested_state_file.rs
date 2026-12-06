//! The state file belongs to the session: an instance with no directory for it
//! (a nested one) writes and removes nothing, yet its `msg subscribe` clients
//! still get their events, which the same writer feeds.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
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

/// A fixture with one subscriber that has drained its acknowledgement and
/// initial snapshot, so any line it reads next was pushed by a state change.
fn subscribed_fixture(socket_dir: &TempDir) -> (Fixture, UnixStream) {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    // The writer's camera baseline outlives the scenario by design.
    f.skip_baseline_check();
    let ipc = f.start_ipc(socket_dir.path());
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

#[test]
fn an_instance_with_no_state_directory_leaves_files_alone_and_still_feeds_subscribers() {
    let socket_dir = TempDir::new();
    let session_dir = TempDir::new();
    let session_file = session_dir.path().join("state");
    std::fs::write(&session_file, "the host session's file").unwrap();
    let (mut f, mut subscriber) = subscribed_fixture(&socket_dir);
    assert!(f.state().state_file.dir.is_none());

    change_state_and_write(&mut f);
    assert!(lines_ready(&mut subscriber) >= 1, "subscriber got an event");

    f.state().remove_state_file();
    assert_eq!(
        std::fs::read_to_string(&session_file).unwrap(),
        "the host session's file"
    );
    let entries = std::fs::read_dir(session_dir.path()).unwrap().count();
    assert_eq!(entries, 1, "no other file appeared");
}
