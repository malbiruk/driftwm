use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;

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

#[test]
fn a_json_error_reply_to_screenshot_to_stdout_leaves_no_capture_file() {
    let runtime = std::env::temp_dir().join(format!("driftwm-msg-test-{}", std::process::id()));
    std::fs::create_dir_all(&runtime).unwrap();
    let socket = runtime.join("fake.sock");
    let listener = UnixListener::bind(&socket).unwrap();

    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        let mut stream = &stream;
        stream.write_all(b"{\"Err\":\"no such window\"}\n").unwrap();
    });

    let status = Command::new(env!("CARGO_BIN_EXE_driftwm"))
        .args(["msg", "--json", "screenshot", "-o", "-", "window"])
        .env("DRIFTWM_SOCKET", &socket)
        .env("XDG_RUNTIME_DIR", &runtime)
        .output()
        .unwrap()
        .status;
    server.join().unwrap();

    let mut files = Vec::new();
    files_under(&runtime, &mut files);
    let leftover: Vec<_> = files
        .iter()
        .filter(|f| f.starts_with("screenshot-"))
        .collect();
    std::fs::remove_dir_all(&runtime).unwrap();

    assert_eq!(status.code(), Some(1));
    assert!(
        leftover.is_empty(),
        "capture file left behind: {leftover:?}"
    );
}
