//! The keyboard layout systemd-localed holds, asked once at start-up.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use driftwm::config::{KeyboardLayout, SystemKeyboard, parse_locale1_json};

/// The most of an answer that is read; four properties take a few hundred bytes.
const ANSWER_LIMIT: u64 = 64 * 1024;

/// Runs `program` with `args` and reads its output as busctl's answer: the
/// output up to its end, if that comes within `limit`. Returns by `limit`
/// whatever the child does, and kills and reaps a child still there. Blocks
/// for up to `limit`, so it must not run once the event loop has started. An
/// answer that is late or does not parse is a warning with `warn`, else a
/// debug line.
pub(super) fn query(
    program: &str,
    args: &[&str],
    limit: Duration,
    warn: bool,
) -> Option<KeyboardLayout> {
    let deadline = Instant::now() + limit;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: `prepare_child` makes only async-signal-safe calls.
    unsafe {
        command.pre_exec(super::prepare_child);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            tracing::debug!("keyboard: no layout from the system ({program}: {e})");
            return None;
        }
    };
    // Read on a thread of its own: a child blocks once the pipe is full, and a
    // process that inherited the pipe can hold it open after the child exits.
    let stdout = child.stdout.take().expect("stdout is piped");
    let (sender, received) = mpsc::channel();
    std::thread::spawn(move || {
        let mut answer = Vec::new();
        let read = stdout.take(ANSWER_LIMIT + 1).read_to_end(&mut answer);
        let _ = sender.send(read.map(|_| answer));
    });
    let answer = received.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    let fits = matches!(&answer, Ok(Ok(answer)) if answer.len() as u64 <= ANSWER_LIMIT);
    // A busctl that fails writes nothing: its status tells that from an answer
    // that does not parse.
    let status = fits.then(|| exit_status_by(&mut child, deadline)).flatten();
    // `try_wait` fails once the kernel has reaped the child itself, as with
    // SIGCHLD ignored, and its pid may then name another process.
    if child.try_wait().is_ok() {
        let _ = child.kill();
        let _ = child.wait();
    }

    let answer = match answer {
        Ok(Ok(answer)) => answer,
        Ok(Err(e)) => {
            tracing::debug!("keyboard: no layout from the system ({program}: {e})");
            return None;
        }
        Err(_) => {
            unanswered(
                warn,
                format_args!("no answer from systemd-localed within {limit:?}"),
            );
            return None;
        }
    };
    if let Some(status) = status
        && !status.success()
    {
        tracing::debug!("keyboard: no layout from the system ({program}: {status})");
        return None;
    }
    let layout = fits
        .then(|| String::from_utf8(answer).ok())
        .flatten()
        .and_then(|stdout| parse_locale1_json(&stdout));
    let Some(layout) = layout else {
        unanswered(
            warn,
            format_args!("the answer from systemd-localed did not parse"),
        );
        return None;
    };
    if layout.layout.is_empty() {
        tracing::debug!("keyboard: no layout from the system (systemd-localed has none set)");
    }
    Some(layout)
}

fn unanswered(warn: bool, what: std::fmt::Arguments) {
    if warn {
        tracing::warn!("keyboard: {what}; [input.keyboard] layout in the config sets the layout");
    } else {
        tracing::debug!("keyboard: {what}");
    }
}

/// `child`'s exit status once it exits, by `deadline`. `None` for a child still
/// running then, and for a status that cannot be read, as with SIGCHLD ignored.
fn exit_status_by(child: &mut Child, deadline: Instant) -> Option<ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => return None,
        }
    }
}

/// The start-up line that names the layout taken from the system and what
/// became of its layout switch options.
pub(super) fn log_adopted(system: &KeyboardLayout, adopted: &SystemKeyboard) {
    let mut line = format!(
        "keyboard: using the system's layout {:?}, variant {:?}, options {:?}, model {:?}",
        system.layout,
        system.variant,
        system.options.as_deref().unwrap_or_default(),
        system.model,
    );
    for (option, chord) in &adopted.taps {
        line.push_str(&format!("; {option} became a tap of {chord}"));
    }
    for (option, chord) in &adopted.chords_in_keybindings {
        line.push_str(&format!("; {option} dropped, [keybindings] binds {chord}"));
    }
    if let Some(chord) = &adopted.added_switch {
        line.push_str(&format!(
            "; no switch among the layouts, added a tap of {chord}"
        ));
    }
    tracing::info!("{line}");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Children of this process running `sleep 7.31`, and any `sleep` left a
    /// zombie, whose command line is gone.
    fn leftover_sleeps() -> Vec<String> {
        let me = std::process::id().to_string();
        std::fs::read_dir("/proc")
            .unwrap()
            .filter_map(|entry| {
                let dir = entry.ok()?.path();
                let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
                // The name sits in parentheses and may hold spaces.
                let (head, tail) = stat.rsplit_once(')')?;
                let name = head.split_once('(')?.1;
                let mut fields = tail.split_whitespace();
                let (state, parent) = (fields.next()?, fields.next()?);
                let cmdline = std::fs::read(dir.join("cmdline")).ok()?;
                (parent == me
                    && name == "sleep"
                    && (cmdline == b"sleep\x007.31\x00" || state == "Z"))
                    .then_some(stat)
            })
            .collect()
    }

    #[test]
    fn a_query_past_its_limit_returns_nothing_and_leaves_no_child() {
        let started = Instant::now();

        let answer = query("sleep", &["7.31"], Duration::from_millis(150), true);

        assert_eq!(answer, None);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(leftover_sleeps(), Vec::<String>::new());
    }

    #[test]
    fn a_query_whose_output_a_leftover_process_holds_open_returns_by_its_limit() {
        let started = Instant::now();

        let answer = query(
            "sh",
            &["-c", "sleep 3.31 & echo"],
            Duration::from_millis(150),
            true,
        );

        assert_eq!(answer, None);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn an_answer_past_the_size_limit_is_no_answer_and_does_not_wait() {
        let line = |value: &str| format!("{{\"type\":\"s\",\"data\":\"{value}\"}}");
        let (huge, empty) = (line(&"a".repeat(70_000)), line(""));
        let started = Instant::now();

        let answer = query(
            "printf",
            &["%s\\n", &huge, &empty, &empty, &empty],
            Duration::from_secs(5),
            true,
        );

        assert_eq!(answer, None);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_query_reads_the_answer_of_a_program_that_exited() {
        let line = |value: &str| format!("{{\"type\":\"s\",\"data\":\"{value}\"}}");
        let (layout, model, variant, options) = (
            line("de,us"),
            line("pc105"),
            line("nodeadkeys,"),
            line("caps:escape"),
        );

        let answer = query(
            "printf",
            &["%s\\n", &layout, &model, &variant, &options],
            Duration::from_secs(5),
            true,
        );

        assert_eq!(
            answer,
            Some(KeyboardLayout {
                layout: "de,us".into(),
                variant: "nodeadkeys,".into(),
                options: Some("caps:escape".into()),
                model: "pc105".into(),
            })
        );
    }
}
