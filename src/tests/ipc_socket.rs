//! The IPC socket under clients that misbehave: one streaming requests is
//! served a read at a time so the loop keeps turning, one that leaves its
//! replies unread waits on its own and is closed after a while, and a
//! connection past the cap is told so and closed as soon as it is accepted.

use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{EventLoop, Interest, Mode, PostAction};

use super::Fixture;
use super::real::TempDir;
use crate::ipc::WRITE_TIMEOUT;
use crate::ipc::protocol::{Reply, Request, Response, WindowSelector};

fn line(request: &Request) -> Vec<u8> {
    let mut line = serde_json::to_vec(request).unwrap();
    line.push(b'\n');
    line
}

fn request_line() -> Vec<u8> {
    line(&Request::Layout { short: false })
}

/// A request whose reply is `len` bytes long, give or take its frame, and what
/// it answers.
fn long_request(f: &mut Fixture, len: usize) -> (Vec<u8>, Reply) {
    let long = "x".repeat(len);
    f.state().config.keyboard_layout.layout = long.clone();
    (
        line(&Request::Layout { short: true }),
        Ok(Response::Layout(long)),
    )
}

/// Reply lines readable on `stream` right now, without waiting for more.
fn replies_ready(stream: &mut UnixStream) -> usize {
    stream.set_nonblocking(true).unwrap();
    let mut count = 0;
    let mut buf = [0u8; 4096];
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

/// Everything the server sent on `stream` before closing it, or `None` if it
/// kept the connection open.
fn sent_before_close(f: &mut Fixture, stream: &mut UnixStream) -> Option<String> {
    stream
        .set_read_timeout(Some(Duration::from_millis(10)))
        .unwrap();
    let mut sent = Vec::new();
    let mut buf = [0u8; 256];
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        f.pump(1);
        match stream.read(&mut buf) {
            Ok(0) => return Some(String::from_utf8_lossy(&sent).into_owned()),
            Ok(n) => sent.extend_from_slice(&buf[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return Some(String::from_utf8_lossy(&sent).into_owned()),
        }
    }
    None
}

/// Send one request on `stream` and wait for its reply.
pub(super) fn answered(f: &mut Fixture, stream: &mut UnixStream) -> bool {
    stream.write_all(&request_line()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        f.pump(1);
        if replies_ready(stream) > 0 {
            return true;
        }
    }
    false
}

pub(super) fn connect(ipc: &Path) -> UnixStream {
    UnixStream::connect(ipc).expect("connect ipc socket")
}

#[test]
fn a_client_streaming_requests_is_served_one_read_per_turn_of_the_loop() {
    let temp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let ipc = f.start_ipc(temp.path());

    let mut stream = connect(&ipc);
    let count = 200;
    let burst: Vec<u8> = (0..count).flat_map(|_| request_line()).collect();
    stream.write_all(&burst).unwrap();

    // The first turn that answers anything answers only what one read held.
    let mut first = 0;
    for _ in 0..50 {
        f.pump(1);
        first = replies_ready(&mut stream);
        if first > 0 {
            break;
        }
    }
    assert!(
        (1..count).contains(&first),
        "one turn of the loop answered {first} of {count} requests"
    );

    // Later turns pick up the rest, none stranded behind the read boundary.
    let mut total = first;
    let deadline = Instant::now() + Duration::from_secs(5);
    while total < count && Instant::now() < deadline {
        f.pump(1);
        total += replies_ready(&mut stream);
    }
    assert_eq!(total, count, "every request was answered");
}

#[test]
fn connections_past_the_cap_are_dropped_and_a_freed_slot_is_reused() {
    let temp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let cap = 8;
    let ipc = f.start_ipc_with_cap(temp.path(), cap);

    let mut held: Vec<UnixStream> = (0..cap).map(|_| connect(&ipc)).collect();
    f.pump(2);
    assert!(
        answered(&mut f, &mut held[0]),
        "a connection under the cap is served"
    );
    assert!(
        answered(&mut f, &mut held[cap - 1]),
        "the cap's last slot is served"
    );

    let mut over = connect(&ipc);
    let refusal =
        sent_before_close(&mut f, &mut over).expect("a connection past the cap is closed");
    assert!(
        refusal.contains("connections are already open"),
        "it is told why first: {refusal:?}"
    );

    drop(held.pop());
    f.pump(2);
    let mut next = connect(&ipc);
    f.pump(2);
    assert!(
        answered(&mut f, &mut next),
        "a freed slot takes a new connection"
    );
}

/// Enough [`Client::ask`] pairs that their replies fill a socket several times.
const PAIRS: u64 = 200;

struct Client {
    stream: UnixStream,
    got: Vec<u8>,
}

impl Client {
    fn new(ipc: &Path) -> Self {
        let stream = connect(ipc);
        stream.set_nonblocking(true).unwrap();
        let got = Vec::new();
        Self { stream, got }
    }

    /// Send [`PAIRS`] times a request with a long reply and one whose reply
    /// names its place in the order, reading nothing. Returns the longest turn
    /// of the loop while the replies come.
    fn ask(&mut self, f: &mut Fixture) -> Duration {
        let requests: Vec<u8> = (0..PAIRS)
            .flat_map(|n| {
                let numbered = Request::Resize {
                    window: Some(WindowSelector::Id(1_000_000 + n)),
                    to: None,
                };
                [line(&Request::Bindings), line(&numbered)].concat()
            })
            .collect();
        self.stream.write_all(&requests).unwrap();
        (0..50)
            .map(|_| {
                let start = Instant::now();
                f.pump(1);
                start.elapsed()
            })
            .max()
            .unwrap()
    }

    /// Read up to `max` bytes of what has arrived. `false` once the server has
    /// closed the connection.
    fn read(&mut self, max: usize) -> bool {
        let mut buf = vec![0u8; max];
        match self.stream.read(&mut buf) {
            Ok(0) => false,
            Ok(n) => {
                self.got.extend_from_slice(&buf[..n]);
                true
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => true,
            Err(e) if e.kind() == ErrorKind::ConnectionReset => false,
            Err(e) => panic!("ipc read error: {e}"),
        }
    }

    fn lines(&self) -> usize {
        self.got.iter().filter(|&&b| b == b'\n').count()
    }

    fn wait_for_lines(&mut self, f: &mut Fixture, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.lines() < count {
            let come = self.lines();
            assert!(Instant::now() < deadline, "only {come} of {count} lines");
            assert!(self.read(65536), "closed after {come} of {count} lines");
            f.pump(1);
        }
    }

    fn read_all_in_order(&mut self, f: &mut Fixture) {
        let expected = 2 * PAIRS as usize;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut open = true;
        while self.lines() < expected {
            let bytes = self.got.len();
            assert!(open, "closed after {bytes} bytes of the replies");
            assert!(Instant::now() < deadline, "stuck after {bytes} bytes");
            f.pump(1);
            open = self.read(65536);
        }
        let replies: Vec<Reply> = self
            .got
            .split_inclusive(|&b| b == b'\n')
            .map(|line| serde_json::from_slice(line).expect("a whole reply line"))
            .collect();
        assert_eq!(replies.len(), expected);
        for (n, pair) in replies.chunks(2).enumerate() {
            assert!(matches!(pair[0], Ok(Response::Bindings(_))), "pair {n}");
            let numbered = format!("no window with id {}", 1_000_000 + n);
            assert_eq!(pair[1], Err(numbered), "pair {n}");
        }
    }
}

/// Whether a new connection is served rather than refused.
fn slot_is_free(f: &mut Fixture, ipc: &Path) -> bool {
    let mut probe = Client::new(ipc);
    probe.stream.write_all(&request_line()).unwrap();
    for _ in 0..50 {
        f.pump(1);
        probe.read(256);
        if !probe.got.is_empty() {
            return probe.got.starts_with(b"{\"Ok\"");
        }
    }
    false
}

/// Fails if the connection holding the only slot is never closed.
fn wait_for_free_slot(f: &mut Fixture, ipc: &Path) {
    let start = Instant::now();
    while !slot_is_free(f, ipc) {
        assert!(
            start.elapsed() < WRITE_TIMEOUT * 5,
            "the slot is still taken"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Turn the loop until a reply that waits already, and doesn't move meanwhile,
/// has had its time.
fn pump_past_the_time_limit(f: &mut Fixture) {
    let start = Instant::now();
    while start.elapsed() < WRITE_TIMEOUT {
        f.pump(1);
        std::thread::sleep(Duration::from_millis(5));
    }
    f.pump(1);
}

/// How much of one long write a socket takes with nobody reading.
fn socket_capacity() -> usize {
    let (mut stream, _peer) = UnixStream::pair().unwrap();
    stream.set_nonblocking(true).unwrap();
    stream.write(&vec![0; 16 << 20]).unwrap()
}

/// Whether the compositor's loop would go round at once instead of waiting for
/// something to happen.
pub(super) fn loop_is_busy(f: &Fixture) -> bool {
    let fd = f
        .state
        .server
        .event_loop
        .as_fd()
        .try_clone_to_owned()
        .unwrap();
    let mut outer: EventLoop<bool> = EventLoop::try_new().unwrap();
    outer
        .handle()
        .insert_source(
            Generic::new(fd, Interest::READ, Mode::Level),
            |_, _, busy| {
                *busy = true;
                Ok(PostAction::Continue)
            },
        )
        .unwrap();
    let mut busy = false;
    outer.dispatch(Duration::ZERO, &mut busy).unwrap();
    busy
}

#[test]
fn a_client_that_leaves_its_replies_unread_holds_up_neither_the_loop_nor_another_client() {
    let temp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let ipc = f.start_ipc(temp.path());
    let mut unread = Client::new(&ipc);
    let mut other = connect(&ipc);

    let longest = unread.ask(&mut f);

    assert!(
        longest < Duration::from_millis(500),
        "one turn of the loop took {longest:?}"
    );
    assert!(answered(&mut f, &mut other));
}

#[test]
fn a_client_that_reads_late_gets_every_reply_whole_and_in_order() {
    let temp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let ipc = f.start_ipc(temp.path());
    let mut client = Client::new(&ipc);

    client.ask(&mut f);

    client.read_all_in_order(&mut f);
    assert!(
        answered(&mut f, &mut client.stream),
        "and its next request is served"
    );
}

#[test]
fn a_client_that_reads_one_reply_slowly_is_kept_past_the_time_limit() {
    let temp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let ipc = f.start_ipc(temp.path());
    let (request, answer) = long_request(&mut f, 1_000_000);
    let mut client = Client::new(&ipc);
    client.stream.write_all(&request).unwrap();
    f.pump(2);

    // So slowly that the socket isn't polled as writable, which takes it to be
    // three quarters empty, within the limit.
    let bytes_per_second = 80_000.0;
    let start = Instant::now();
    while start.elapsed() < WRITE_TIMEOUT * 5 / 2 {
        let due = (bytes_per_second * start.elapsed().as_secs_f64()) as usize;
        if due > client.got.len() {
            let open = client.read(due - client.got.len());
            assert!(open, "closed after {:?}", start.elapsed());
        }
        f.pump(1);
        std::thread::sleep(Duration::from_millis(5));
    }

    client.wait_for_lines(&mut f, 1);
    let reply: Reply = serde_json::from_slice(&client.got).expect("a whole reply line");
    assert_eq!(reply, answer);
}

#[test]
fn a_client_that_reads_nothing_is_closed_after_the_time_limit_and_its_slot_is_free() {
    let temp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let ipc = f.start_ipc_with_cap(temp.path(), 1);
    let mut unread = Client::new(&ipc);

    let start = Instant::now();
    unread.ask(&mut f);
    wait_for_free_slot(&mut f, &ipc);

    let held = start.elapsed();
    assert!(held >= WRITE_TIMEOUT, "closed after only {held:?}");
}

#[test]
fn a_client_that_stops_reading_a_second_time_is_closed_too() {
    let temp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let ipc = f.start_ipc_with_cap(temp.path(), 1);
    let (request, _) = long_request(&mut f, 1_000_000);
    let mut client = Client::new(&ipc);
    client.stream.write_all(&request).unwrap();
    f.pump(2);
    client.wait_for_lines(&mut f, 1);
    pump_past_the_time_limit(&mut f);

    client.stream.write_all(&request).unwrap();
    f.pump(1);
    assert!(!slot_is_free(&mut f, &ipc), "precondition: still connected");

    wait_for_free_slot(&mut f, &ipc);
}

/// The time limit runs out while the client has read enough for the rest of the
/// reply to fit, but not enough for the socket to be polled as writable.
#[test]
fn a_request_behind_a_reply_that_is_finished_at_the_time_limit_is_answered() {
    let temp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let ipc = f.start_ipc(temp.path());
    let capacity = socket_capacity();
    let (request, _) = long_request(&mut f, capacity + 10_000);
    let mut client = Client::new(&ipc);
    let both = [request, request_line()].concat();
    client.stream.write_all(&both).unwrap();
    f.pump(2);
    client.read(capacity / 2);
    pump_past_the_time_limit(&mut f);
    client.read(2 * capacity);
    assert_eq!(client.lines(), 1, "precondition: the first reply is out");

    client.wait_for_lines(&mut f, 2);
}

#[test]
fn a_connection_at_rest_lets_the_loop_sleep() {
    let temp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let ipc = f.start_ipc(temp.path());
    let (request, _) = long_request(&mut f, 1_000_000);
    let mut client = Client::new(&ipc);
    f.pump(2);
    assert!(!loop_is_busy(&f), "a connection that has asked nothing");

    client.stream.write_all(&request).unwrap();
    assert!(loop_is_busy(&f), "precondition: a request wakes the loop");
    f.pump(1);
    assert!(!loop_is_busy(&f), "a reply that waits for its reader");

    client.wait_for_lines(&mut f, 1);
    f.pump(2);
    assert!(!loop_is_busy(&f), "a reply that is out");
}

#[test]
fn a_client_that_dies_with_replies_unread_frees_its_slot_at_once() {
    let temp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let ipc = f.start_ipc_with_cap(temp.path(), 1);
    let mut unread = Client::new(&ipc);
    unread.ask(&mut f);
    assert!(!slot_is_free(&mut f, &ipc), "precondition: still connected");

    drop(unread);
    f.pump(1);

    assert!(slot_is_free(&mut f, &ipc));
}

#[test]
fn a_client_that_shuts_its_write_side_gets_every_reply_before_the_end() {
    let temp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let ipc = f.start_ipc(temp.path());
    let mut client = Client::new(&ipc);

    client.ask(&mut f);
    client.stream.shutdown(Shutdown::Write).unwrap();

    client.read_all_in_order(&mut f);
    let deadline = Instant::now() + Duration::from_secs(2);
    while client.read(256) {
        assert!(Instant::now() < deadline, "the connection stays open");
        f.pump(1);
    }
}

#[test]
fn quit_is_answered_in_the_turn_that_ends_the_loop() {
    let temp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let ipc = f.start_ipc(temp.path());
    let mut client = Client::new(&ipc);
    f.pump(1);

    let quit = line(&Request::Action("quit".into()));
    client.stream.write_all(&quit).unwrap();
    f.pump(1);

    client.read(256);
    let reply: Reply = serde_json::from_slice(&client.got).expect("a reply");
    assert_eq!(reply, Ok(Response::Ok));
}
