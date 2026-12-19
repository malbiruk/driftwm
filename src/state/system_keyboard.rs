//! The keyboard layout systemd-localed holds, asked once at start-up.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use driftwm::config::{KeyboardLayout, SystemKeyboard, parse_locale1_json};

/// The four properties in the order `parse_locale1_json` reads them.
const LOCALE1_ARGS: &[&str] = &[
    "--system",
    "--json=short",
    "get-property",
    "org.freedesktop.locale1",
    "/org/freedesktop/locale1",
    "org.freedesktop.locale1",
    "X11Layout",
    "X11Model",
    "X11Variant",
    "X11Options",
];

/// Asks systemd-localed for the keyboard layout. Blocks for up to two seconds,
/// so it runs only before the event loop starts, and before SIGCHLD is
/// ignored, after which the child could not be waited on.
pub(super) fn ask_system() -> Option<KeyboardLayout> {
    query("busctl", LOCALE1_ARGS, Duration::from_secs(2))
}

/// Runs `program` with `args` and reads its output as busctl's answer. A child
/// still running at `limit` is killed and its output left unread.
fn query(program: &str, args: &[&str], limit: Duration) -> Option<KeyboardLayout> {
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
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                tracing::warn!(
                    "keyboard: no answer from systemd-localed within {limit:?}; \
                     [input.keyboard] layout in the config sets the layout"
                );
                return None;
            }
            Err(e) => {
                tracing::debug!("keyboard: no layout from the system ({program}: {e})");
                return None;
            }
        }
    };
    if !status.success() {
        tracing::debug!("keyboard: no layout from the system ({program}: {status})");
        return None;
    }
    // The answer is smaller than the pipe's buffer, so all of it is there once
    // the child has exited.
    let mut stdout = String::new();
    let read = child
        .stdout
        .take()
        .is_some_and(|mut pipe| pipe.read_to_string(&mut stdout).is_ok());
    let answer = read.then(|| parse_locale1_json(&stdout)).flatten();
    let Some(layout) = answer else {
        tracing::warn!(
            "keyboard: the answer from systemd-localed did not parse; \
             [input.keyboard] layout in the config sets the layout"
        );
        return None;
    };
    if layout.layout.is_empty() {
        tracing::debug!("keyboard: no layout from the system (systemd-localed has none set)");
    }
    Some(layout)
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

        let answer = query("sleep", &["7.31"], Duration::from_millis(150));

        assert_eq!(answer, None);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(leftover_sleeps(), Vec::<String>::new());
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
