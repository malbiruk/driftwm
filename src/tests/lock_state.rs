//! The Caps Lock and Num Lock state is reported in the `state` reply, pushed
//! to subscribers when it changes, and written to the state file.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::input_backend::{key_press, key_release};
use super::real::TempDir;
use super::{Fixture, config};
use crate::ipc::dispatch;
use crate::ipc::protocol::Request;

/// evdev codes, the space `key_press` reports in.
const KEY_Z: u32 = 44;
const KEY_CAPSLOCK: u32 = 58;
const KEY_NUMLOCK: u32 = 69;

fn fixture(toml: &str) -> Fixture {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    f
}

/// `(caps_lock, num_lock)` of the `state` reply as it goes over the wire.
fn locks_in_state_reply(f: &mut Fixture) -> (Value, Value) {
    let reply = dispatch(Request::State, f.state());
    let state = &serde_json::to_value(&reply).unwrap()["Ok"]["State"];
    (state["caps_lock"].clone(), state["num_lock"].clone())
}

fn tap(f: &mut Fixture, keycode: u32) {
    key_press(f, keycode);
    key_release(f, keycode);
}

/// Let the writer's 100 ms file throttle elapse, then run its tick.
fn tick(f: &mut Fixture) {
    std::thread::sleep(Duration::from_millis(110));
    f.state().write_state_file_if_dirty();
}

/// Lines readable on `stream` right now, without waiting for more.
fn lines_ready(stream: &mut UnixStream) -> Vec<String> {
    stream.set_nonblocking(true).unwrap();
    let mut bytes = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) => panic!("ipc read error: {e}"),
        }
    }
    String::from_utf8(bytes)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Connect a subscriber and drain its acknowledgement and initial snapshot.
fn subscribe_and_drain(f: &mut Fixture, ipc: &Path) -> UnixStream {
    let mut subscriber = UnixStream::connect(ipc).expect("connect ipc socket");
    let mut line = serde_json::to_vec(&Request::Subscribe).unwrap();
    line.push(b'\n');
    subscriber.write_all(&line).unwrap();
    let mut drained = 0;
    for _ in 0..50 {
        f.pump(1);
        drained += lines_ready(&mut subscriber).len();
        if drained >= 2 {
            break;
        }
    }
    assert_eq!(drained, 2, "acknowledgement and initial snapshot");
    subscriber
}

/// A subscriber that has drained its snapshot, after the writer has settled on
/// the start-up state and the layout name, so any line it reads next was pushed by a change.
fn subscribed(toml: &str, socket_dir: &TempDir) -> (Fixture, UnixStream) {
    let mut f = fixture(toml);
    f.skip_baseline_check();
    let ipc = f.start_ipc(socket_dir.path());
    let mut subscriber = subscribe_and_drain(&mut f, &ipc);
    // The first physical key reports the layout name, which is not under test.
    tap(&mut f, KEY_Z);
    tick(&mut f);
    lines_ready(&mut subscriber);
    (f, subscriber)
}

/// `(caps_lock, num_lock)` of each event the subscriber was pushed.
fn pushed_locks(subscriber: &mut UnixStream) -> Vec<(Value, Value)> {
    lines_ready(subscriber)
        .iter()
        .map(|line| {
            let event: Value = serde_json::from_str(line).unwrap();
            (
                event["State"]["caps_lock"].clone(),
                event["State"]["num_lock"].clone(),
            )
        })
        .collect()
}

#[test]
fn the_state_reply_follows_the_lock_keys() {
    let mut f = fixture("[input.keyboard]\nnum_lock = false\n");
    assert_eq!(locks_in_state_reply(&mut f), (false.into(), false.into()));

    tap(&mut f, KEY_CAPSLOCK);
    assert_eq!(locks_in_state_reply(&mut f), (true.into(), false.into()));

    tap(&mut f, KEY_NUMLOCK);
    assert_eq!(locks_in_state_reply(&mut f), (true.into(), true.into()));

    tap(&mut f, KEY_CAPSLOCK);
    assert_eq!(locks_in_state_reply(&mut f), (false.into(), true.into()));
}

#[test]
fn a_bound_caps_lock_still_changes_the_reported_state() {
    let mut f = fixture("[keybindings]\n\"Caps_Lock\" = \"zoom-out\"\n");

    tap(&mut f, KEY_CAPSLOCK);

    assert_eq!(locks_in_state_reply(&mut f).0, Value::Bool(true));
}

#[test]
fn locks_set_in_the_config_show_in_the_first_reply() {
    let mut f = fixture("[input.keyboard]\nnum_lock = false\ncaps_lock = true\n");
    assert_eq!(locks_in_state_reply(&mut f), (true.into(), false.into()));

    let mut f = fixture("[input.keyboard]\nnum_lock = true\n");
    assert_eq!(locks_in_state_reply(&mut f), (false.into(), true.into()));
}

#[test]
fn a_toggle_reaches_a_subscriber_with_the_new_value() {
    let socket_dir = TempDir::new();
    let (mut f, mut subscriber) = subscribed("[input.keyboard]\nnum_lock = false\n", &socket_dir);

    tap(&mut f, KEY_CAPSLOCK);
    tick(&mut f);
    assert_eq!(
        pushed_locks(&mut subscriber),
        [(Value::Bool(true), Value::Bool(false))]
    );

    tap(&mut f, KEY_CAPSLOCK);
    tick(&mut f);
    assert_eq!(
        pushed_locks(&mut subscriber),
        [(Value::Bool(false), Value::Bool(false))]
    );
}

#[test]
fn a_key_that_is_not_a_lock_key_pushes_nothing() {
    let socket_dir = TempDir::new();
    let (mut f, mut subscriber) = subscribed("", &socket_dir);

    tap(&mut f, KEY_Z);
    tick(&mut f);
    tick(&mut f);

    assert_eq!(pushed_locks(&mut subscriber), []);
}

#[test]
fn a_reload_that_resets_a_lock_reaches_a_subscriber() {
    let socket_dir = TempDir::new();
    let (mut f, mut subscriber) = subscribed("[input.keyboard]\nlayout = \"us\"\n", &socket_dir);
    tap(&mut f, KEY_CAPSLOCK);
    tick(&mut f);
    assert_eq!(pushed_locks(&mut subscriber).len(), 1);

    f.state()
        .reload_config_from_contents("[input.keyboard]\nlayout = \"de\"\n");
    f.state().pending_mode_changes.clear();
    tick(&mut f);

    let expected = f
        .state()
        .seat
        .get_keyboard()
        .unwrap()
        .modifier_state()
        .caps_lock;
    assert!(
        !expected,
        "precondition: the keymap reload dropped Caps Lock"
    );
    assert_eq!(
        pushed_locks(&mut subscriber),
        [(Value::Bool(false), Value::Bool(true))]
    );
}

#[test]
fn the_state_file_carries_the_locks_after_the_layout() {
    let socket_dir = TempDir::new();
    let state_dir = TempDir::new();
    let (mut f, _subscriber) = subscribed("[input.keyboard]\nnum_lock = false\n", &socket_dir);
    f.state().state_file.dir = Some(state_dir.path().to_path_buf());

    tap(&mut f, KEY_CAPSLOCK);
    tick(&mut f);

    let written = std::fs::read_to_string(state_dir.path().join("state")).expect("state file");
    let lines: Vec<&str> = written.lines().collect();
    let short = lines
        .iter()
        .position(|l| l.starts_with("layout_short="))
        .expect("layout_short line");
    assert_eq!(
        lines[short + 1..short + 3],
        ["caps_lock=on", "num_lock=off"]
    );
}
