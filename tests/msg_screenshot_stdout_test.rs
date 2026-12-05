use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn files_under(dir: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_under(&path, found);
        } else {
            found.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
}

fn capture_path(request: &str) -> Option<PathBuf> {
    let request: serde_json::Value = serde_json::from_str(request).ok()?;
    Some(PathBuf::from(request["Screenshot"]["path"].as_str()?))
}

/// The child's exit status, or `None` once it has been killed at the deadline.
fn exit_within(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// Removed on every exit path, so a failed run leaves no socket behind.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_json_error_reply_to_screenshot_to_stdout_leaves_no_capture_file() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let runtime = TempDir(
        std::env::temp_dir().join(format!("driftwm-msg-test-{}-{nanos}", std::process::id())),
    );
    std::fs::create_dir(&runtime.0).unwrap();
    let socket = runtime.0.join("fake.sock");
    let listener = UnixListener::bind(&socket).unwrap();

    let (tx, rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        // The client removes its capture file on the reply, so whether it
        // reserved one can only be seen before replying.
        let reserved = capture_path(&request).is_some_and(|path| path.is_file());
        tx.send((request, reserved)).unwrap();
        let mut stream = &stream;
        stream.write_all(b"{\"Err\":\"no such window\"}\n").unwrap();
    });

    // stderr goes to a file, not a pipe: nothing drains a pipe while the exit
    // is polled, so a full one would stall the client into a false timeout.
    let stderr_path = runtime.0.join("client.stderr");
    let mut client = Command::new(env!("CARGO_BIN_EXE_driftwm"))
        .args(["msg", "--json", "screenshot", "-o", "-", "window"])
        .env("DRIFTWM_SOCKET", &socket)
        .env("XDG_RUNTIME_DIR", &runtime.0)
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&stderr_path).unwrap())
        .spawn()
        .unwrap();

    // A client that exits without connecting leaves the server blocked in
    // `accept`, so wait on the channel, never on the thread.
    let received = rx.recv_timeout(Duration::from_secs(10));
    if received.is_err() {
        let _ = client.kill();
    }
    let status = exit_within(&mut client, Duration::from_secs(10));
    let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    let Ok((request, reserved)) = received else {
        panic!("the client sent no request within 10 s; its stderr: {stderr}");
    };
    let Some(status) = status else {
        panic!("the client did not exit within 10 s of the reply; its stderr: {stderr}");
    };
    server.join().unwrap();

    let capture = capture_path(&request)
        .unwrap_or_else(|| panic!("not a screenshot request with a path: {request}"));
    assert_eq!(
        capture.parent(),
        Some(runtime.0.join("driftwm").as_path()),
        "the capture file is not under the runtime dir's driftwm/: {request}"
    );
    assert!(
        reserved,
        "the client sent {} without creating it first",
        capture.display()
    );

    let mut files = Vec::new();
    files_under(&runtime.0, &mut files);
    let leftover: Vec<_> = files
        .iter()
        .filter(|f| f.starts_with("screenshot-"))
        .collect();

    assert_eq!(status.code(), Some(1));
    assert!(
        leftover.is_empty(),
        "capture file left behind: {leftover:?}"
    );
}
