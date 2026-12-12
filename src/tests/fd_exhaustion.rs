//! A listener whose `accept` finds no free descriptor leaves the connection
//! queued: it neither spins on it nor ends the session, and serves it once
//! descriptors free up.
//!
//! Each scenario fills a descriptor table of its own and never moves the
//! process's open-file limit, so the tests running beside it are not starved.

use std::fs::File;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::client::Client;
use super::ipc_socket::{answered, connect};
use super::real::TempDir;
use super::{Fixture, warnings_during};

static NOFILE_LIMIT: Mutex<()> = Mutex::new(());

/// Held by each test that moves the open-file limit or fills descriptors up to
/// it: the limit is the whole process's, and a raise under a full table frees a
/// slot.
pub(super) fn hold_nofile_limit() -> MutexGuard<'static, ()> {
    // A failed test poisons the mutex; the next one still needs the lock.
    NOFILE_LIMIT.lock().unwrap_or_else(|e| e.into_inner())
}

/// An open-file limit above this is too slow to fill, and costs too much
/// kernel memory.
const MAX_FILLABLE: libc::rlim_t = 1 << 21;

/// Run `scenario` on a thread whose descriptor table is its own and starts
/// with stdio alone, so filling it takes nothing from any other thread.
fn on_own_fd_table(scenario: impl FnOnce() + Send + 'static) {
    // A font scan started on that thread would open its files from the table
    // the scenario fills, and a ping queued behind another test's scan would
    // be written to this table's fd number in the shared one.
    let (loaded, wait) = std::sync::mpsc::channel();
    driftwm::text::warm_fonts(move || {
        let _ = loaded.send(());
    });
    wait.recv().unwrap();

    let _limit = hold_nofile_limit();
    let mut rlim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit only writes the struct it is handed.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) },
        0
    );
    if rlim.rlim_cur > MAX_FILLABLE {
        eprintln!(
            "skipping: an open-file limit of {} is too large to fill",
            rlim.rlim_cur
        );
        return;
    }

    let outcome = std::thread::spawn(|| {
        // SAFETY: changes this thread's descriptors only: it gets a table of
        // its own, copied from fds 0-2 alone.
        let unshared = unsafe {
            libc::syscall(
                libc::SYS_close_range,
                3 as libc::c_uint,
                libc::c_uint::MAX,
                libc::CLOSE_RANGE_UNSHARE,
            )
        };
        assert_eq!(unshared, 0, "{}", std::io::Error::last_os_error());
        scenario();
    })
    .join();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

/// Every free descriptor below the open-file limit, so the next one asked for
/// fails with EMFILE until these are dropped.
fn exhaust() -> Vec<File> {
    let null = File::open("/dev/null").unwrap();
    let mut held = Vec::new();
    loop {
        match null.try_clone() {
            Ok(fd) => held.push(fd),
            Err(e) if e.raw_os_error() == Some(libc::EMFILE) => break,
            Err(e) => panic!("filling the descriptor table: {e}"),
        }
    }
    held.push(null);
    held
}

/// Long enough to span a couple of retries: a resting listener makes a few a
/// second.
const SHORTAGE: Duration = Duration::from_millis(600);

/// Hold every free descriptor for [`SHORTAGE`] and return how many times the
/// compositor's loop woke meanwhile, sleeping whenever nothing was ready, and
/// the warnings it logged. A dispatch error fails the test: in `main` it ends
/// the session.
fn through_a_shortage(f: &mut Fixture) -> (usize, String) {
    let mut wakeups = 0;
    let warnings = warnings_during(|| {
        let held = exhaust();
        let server = &mut f.state.server;
        let end = Instant::now() + SHORTAGE;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            if let Err(e) = server.event_loop.dispatch(left, &mut server.state) {
                panic!("the loop's dispatch failed after {wakeups} wakeups: {e}");
            }
            wakeups += 1;
        }
        drop(held);
    });
    (wakeups, warnings)
}

#[test]
fn an_ipc_listener_with_no_descriptor_to_accept_into_rests_and_serves_later() {
    on_own_fd_table(|| {
        let temp = TempDir::new();
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let ipc = f.start_ipc(temp.path());
        f.pump(2);
        let mut stream = connect(&ipc);

        let (wakeups, warnings) = through_a_shortage(&mut f);
        let warned = warnings.lines().count();
        assert!(
            wakeups <= 10,
            "the loop woke {wakeups} times in {SHORTAGE:?} over one queued connection, \
             warning {warned} times"
        );
        assert_eq!(warned, 1, "one warning for the whole shortage: {warnings}");
        assert!(
            answered(&mut f, &mut stream),
            "the queued connection is served once descriptors free up"
        );
    });
}

#[test]
fn a_second_shortage_after_a_recovery_warns_and_recovers_again() {
    on_own_fd_table(|| {
        let temp = TempDir::new();
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let ipc = f.start_ipc(temp.path());
        f.pump(2);

        for shortage in ["first", "second"] {
            let mut stream = connect(&ipc);
            let (_, warnings) = through_a_shortage(&mut f);
            assert_eq!(
                warnings.lines().count(),
                1,
                "one warning for the {shortage} shortage: {warnings}"
            );
            assert!(
                answered(&mut f, &mut stream),
                "the connection queued in the {shortage} shortage is served"
            );
        }
    });
}

#[test]
fn a_wayland_socket_with_no_descriptor_to_accept_into_keeps_the_session_and_serves_later() {
    on_own_fd_table(|| {
        let temp = TempDir::new();
        let mut f = Fixture::new();
        let socket = f.listen(temp.path());
        f.pump(2);
        let mut client = Client::new(UnixStream::connect(&socket).unwrap());

        let (wakeups, warnings) = through_a_shortage(&mut f);
        let warned = warnings.lines().count();
        assert!(
            wakeups <= 10,
            "the loop woke {wakeups} times in {SHORTAGE:?} over one queued client, \
             warning {warned} times"
        );
        assert_eq!(warned, 1, "one warning for the whole shortage: {warnings}");

        let synced = client.send_sync();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !synced.done.load(Ordering::Relaxed) {
            assert!(
                Instant::now() < deadline,
                "the queued client is served once descriptors free up"
            );
            f.pump(1);
            client.dispatch();
        }
    });
}
