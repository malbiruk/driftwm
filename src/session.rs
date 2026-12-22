//! Durable session store: the versioned `session.json` envelope plus its
//! robustness rules (atomic write, corrupt-file quarantine, origin filtering,
//! carry-forward).
//!
//! This is the smithay-free half of session restore: pure serde types and file
//! IO over a path. The compositor-side glue that builds an envelope from live
//! state and materializes it back into suspended windows lives in the bin crate
//! (`state/session_store.rs`).
//!
//! Path: `$XDG_STATE_HOME/driftwm/session.json` (`~/.local/state/driftwm/`).
//! Distinct from the runtime tmpfs state file, which is wiped on logout.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The current on-disk schema version. A file from an *older* version is read
/// and converted by the caller; anything else — a newer schema this build cannot
/// know, or a garbled number — is quarantined, so a downgrade never misparses a
/// file it would corrupt.
pub const VERSION: u32 = 2;

/// The oldest schema this build converts on read rather than quarantining.
pub const MIN_READABLE_VERSION: u32 = 1;

/// Why a durable entry exists, which decides whether it materializes on restore.
/// `Explicit` (a live suspend) always comes back; `Quit` (a window that was
/// still open at the last save) only when `restore_windows` resolves on for its
/// app — the global default, or a window rule keyed on the record's `app_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Explicit,
    Quit,
}

/// One saved window. `position` and `size` describe the stand-in's **visual
/// frame** — body plus the title bar every stand-in wears, plus borders — with
/// `position` its center in Y-up rule coordinates, matching the window-rules and
/// state-file convention. Schema v1 stored the bare body instead; those entries
/// are converted on read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEntry {
    pub id: u64,
    pub app_id: String,
    pub desktop_id: String,
    pub display_name: String,
    pub position: [i64; 2],
    pub size: [i32; 2],
    pub origin: Origin,
    /// Whether the suspended window's origin was client-decorated. Every
    /// stand-in is barred; a CSD origin shrank its body under the bar (this
    /// entry frames that shrunken body) so adopt can reassemble the full
    /// geometry. Additive: a file without this field defaults to `false`
    /// (SSD-origin).
    #[serde(default)]
    pub csd: bool,
    /// Whether this entry held the focus at write time — or was restored as
    /// focused and never handed it over — so restore can hand the focus back and
    /// a new window's auto placement anchors where the user left off. At most
    /// one entry per file carries it: the write side clears it on
    /// carried-forward entries, whose focus belongs to a boot that's over.
    /// Additive: a file without this field defaults to unfocused.
    #[serde(default)]
    pub focused: bool,
    /// Command that relaunches this window in place of its `.desktop` entry's
    /// `Exec=`, set over IPC by the app (or a hook in it) so a relaunch can
    /// reopen what the window held, not just the bare app. Additive: a file
    /// without this field relaunches from the `.desktop` entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relaunch_command: Option<Vec<String>>,
    /// A short name set with `relaunch_command`, meaningless without it.
    /// Additive: a file without this field has no label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relaunch_label: Option<String>,
}

/// A per-output camera/zoom, mirroring the runtime state file's shape.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SessionOutput {
    pub camera: [f64; 2],
    pub zoom: f64,
}

/// The whole durable session: entries bottom→top (z-order restores in file
/// order), plus per-output cameras keyed by output name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEnvelope {
    pub version: u32,
    /// Unix seconds at write time. Informational (for humans inspecting the
    /// file); nothing reads it back.
    pub saved_at: u64,
    pub entries: Vec<SessionEntry>,
    pub outputs: std::collections::BTreeMap<String, SessionOutput>,
    /// The bookmark registry, name → [x, y] (Y-up rule coords). Additive: a
    /// file predating this field defaults to empty.
    #[serde(default)]
    pub bookmarks: std::collections::BTreeMap<String, [f64; 2]>,
}

impl SessionEnvelope {
    /// A fresh, empty envelope at the current version.
    pub fn empty() -> Self {
        Self {
            version: VERSION,
            saved_at: 0,
            entries: Vec::new(),
            outputs: std::collections::BTreeMap::new(),
            bookmarks: std::collections::BTreeMap::new(),
        }
    }
}

/// `$XDG_STATE_HOME/driftwm/session.json`, falling back to
/// `$HOME/.local/state/driftwm/session.json`. `None` when neither is set.
pub fn default_session_path() -> Option<PathBuf> {
    default_session_path_in(
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .as_deref(),
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
    )
}

/// [`default_session_path`] from the values of `XDG_STATE_HOME` and `HOME`. A
/// relative `XDG_STATE_HOME` is ignored.
pub fn default_session_path_in(
    xdg_state_home: Option<&std::path::Path>,
    home: Option<&std::path::Path>,
) -> Option<PathBuf> {
    let state_home = xdg_state_home
        .filter(|p| p.is_absolute())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".local/state")))?;
    Some(state_home.join("driftwm").join("session.json"))
}

/// Read and parse the session file. An unparseable file (or a version outside
/// `MIN_READABLE_VERSION..=VERSION`) is quarantined to
/// `session.json.corrupt.<unix-ts>`, an unreadable one to
/// `session.json.unreadable.<unix-ts>`; both return an empty envelope — a bad
/// file never crashes startup and never silently overwrites a file a human might
/// want to recover. A missing file is the normal fresh start.
///
/// An older-but-readable envelope comes back with its own `version` intact, so
/// the caller can convert its entries before using them; quarantining those
/// instead would silently drop every suspended window on upgrade.
pub fn read(path: &Path) -> SessionEnvelope {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return SessionEnvelope::empty();
        }
        // Permissions, is-a-directory, IO — anything but "missing" must not
        // read as an empty session, or the next durable write renames a fresh
        // envelope over data that was never read.
        Err(err) => {
            tracing::warn!("session store unreadable ({err}); quarantining");
            quarantine(path, "unreadable");
            return SessionEnvelope::empty();
        }
    };
    match serde_json::from_str::<SessionEnvelope>(&content) {
        Ok(envelope) if (MIN_READABLE_VERSION..=VERSION).contains(&envelope.version) => envelope,
        _ => {
            quarantine(path, "corrupt");
            SessionEnvelope::empty()
        }
    }
}

/// Atomically write the envelope: serialize to a sibling temp file named for
/// this process, so two instances sharing the path never write through each
/// other's, then rename over the target. `fsync` flushes the file before the
/// rename, at the cost of blocking the caller.
pub fn write(path: &Path, envelope: &SessionEnvelope, fsync: bool) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_string_pretty(envelope)?;

    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    write_private(Path::new(&tmp), path, json.as_bytes(), fsync)
}

/// Write `bytes` to `tmp`, then rename it over `path`, so a reader only ever
/// sees a whole file. The file is the owner's alone: `tmp` is created afresh,
/// mode 0600, even where an older one was left behind.
pub fn write_private(tmp: &Path, path: &Path, bytes: &[u8], fsync: bool) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    match std::fs::remove_file(tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(tmp)?;
    file.write_all(bytes)?;
    if fsync {
        file.sync_all()?;
    }
    drop(file);
    std::fs::rename(tmp, path)
}

/// Split entries into those to materialize now and those to carry forward
/// unchanged (re-emitted on the next write), so a flag-off session never
/// destroys the saved session. `restore` answers per entry, since a window rule
/// can override the global flag for one app; `Explicit` entries always
/// materialize, bypassing it.
pub fn partition_for_restore(
    entries: Vec<SessionEntry>,
    restore: impl Fn(&SessionEntry) -> bool,
) -> (Vec<SessionEntry>, Vec<SessionEntry>) {
    entries
        .into_iter()
        .partition(|e| e.origin == Origin::Explicit || restore(e))
}

/// Rename a bad file aside (`.<label>.<unix-ts>`) so startup can continue from
/// empty. Best-effort: a failed rename just means the directory isn't writable,
/// so the next write's tmp+rename can't clobber anything either.
fn quarantine(path: &Path, label: &str) {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(".{label}.{ts}"));
    let _ = std::fs::rename(path, PathBuf::from(aside));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    /// Self-cleaning unique temp directory (the bin-crate fixture's is
    /// unreachable from a lib-crate test — mirror `desktop_entry`'s pattern).
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("driftwm-session-test-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn entry(id: u64, origin: Origin) -> SessionEntry {
        SessionEntry {
            id,
            app_id: format!("app{id}"),
            desktop_id: format!("app{id}.desktop"),
            display_name: format!("App {id}"),
            position: [id as i64 * 10, -(id as i64) * 5],
            size: [400, 300],
            origin,
            csd: false,
            focused: false,
            relaunch_command: None,
            relaunch_label: None,
        }
    }

    #[test]
    fn round_trip_preserves_envelope_and_version() {
        let tmp = TempDir::new();
        let path = tmp.path.join("session.json");
        let mut outputs = BTreeMap::new();
        outputs.insert(
            "eDP-1".to_string(),
            SessionOutput {
                camera: [-960.0, -540.0],
                zoom: 1.25,
            },
        );
        let envelope = SessionEnvelope {
            version: VERSION,
            saved_at: 123,
            entries: vec![entry(1, Origin::Explicit), entry(2, Origin::Quit)],
            outputs,
            bookmarks: BTreeMap::new(),
        };

        write(&path, &envelope, false).unwrap();
        // The serialized file carries the version field.
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"version\""));

        let read_back = read(&path);
        assert_eq!(read_back, envelope);
        assert_eq!(read_back.version, VERSION);
    }

    /// A position past the i32 range, and its negative, survive the file
    /// exactly; an entry with small numbers keeps its exact text, and that
    /// text reads back as the same entry.
    #[test]
    fn positions_round_trip_far_past_i32_and_small_ones_keep_their_text() {
        let tmp = TempDir::new();
        let path = tmp.path.join("session.json");
        let mut far = entry(1, Origin::Explicit);
        far.position = [9_000_000_000_000_001, -9_000_000_000_000_001];
        let envelope = SessionEnvelope {
            entries: vec![far, entry(2, Origin::Quit)],
            ..SessionEnvelope::empty()
        };
        write(&path, &envelope, false).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("-9000000000000001"), "{raw}");
        assert_eq!(read(&path), envelope);

        let small = r#"{"id":2,"app_id":"app2","desktop_id":"app2.desktop","display_name":"App 2","position":[20,-10],"size":[400,300],"origin":"quit","csd":false,"focused":false}"#;
        assert_eq!(
            serde_json::to_string(&entry(2, Origin::Quit)).unwrap(),
            small
        );
        assert_eq!(
            serde_json::from_str::<SessionEntry>(small).unwrap(),
            entry(2, Origin::Quit)
        );
    }

    fn empty_envelope() -> SessionEnvelope {
        SessionEnvelope {
            version: VERSION,
            saved_at: 0,
            entries: vec![entry(1, Origin::Explicit)],
            outputs: BTreeMap::new(),
            bookmarks: BTreeMap::new(),
        }
    }

    #[test]
    fn the_session_file_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new();
        let path = tmp.path.join("session.json");
        write(&path, &empty_envelope(), false).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_write_leaves_another_instances_temp_file_alone() {
        let tmp = TempDir::new();
        let path = tmp.path.join("session.json");
        let other = tmp.path.join("session.json.tmp");
        std::fs::write(&other, "another instance mid-write").unwrap();

        write(&path, &empty_envelope(), false).unwrap();

        assert_eq!(
            std::fs::read_to_string(&other).unwrap(),
            "another instance mid-write"
        );
        assert_eq!(read(&path), empty_envelope());
    }

    #[test]
    fn a_private_write_tightens_a_stale_temp_file() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new();
        let path = tmp.path.join("state");
        let stale = tmp.path.join("state.tmp");
        std::fs::write(&stale, "left by a crash").unwrap();
        std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o644)).unwrap();

        write_private(&stale, &path, b"x=1\n", false).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "x=1\n");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn csd_round_trips_and_defaults_false_for_old_files() {
        let tmp = TempDir::new();
        let path = tmp.path.join("session.json");
        let mut csd = entry(1, Origin::Explicit);
        csd.csd = true;
        let envelope = SessionEnvelope {
            version: VERSION,
            saved_at: 0,
            entries: vec![csd, entry(2, Origin::Explicit)],
            outputs: BTreeMap::new(),
            bookmarks: BTreeMap::new(),
        };
        write(&path, &envelope, false).unwrap();
        let read_back = read(&path);
        assert!(read_back.entries[0].csd, "csd flag survives the write");
        assert!(!read_back.entries[1].csd);

        // A file predating the field omits it entirely and defaults to SSD.
        std::fs::write(
            &path,
            r#"{"version":1,"saved_at":0,"outputs":{},"entries":[
                {"id":1,"app_id":"a","desktop_id":"a","display_name":"A","title":"t",
                 "position":[0,0],"size":[400,300],"origin":"explicit"}]}"#,
        )
        .unwrap();
        let legacy = read(&path);
        assert_eq!(legacy.entries.len(), 1);
        assert!(
            !legacy.entries[0].csd,
            "a pre-field file defaults to an SSD-origin stand-in"
        );
    }

    #[test]
    fn focused_defaults_false_for_a_file_predating_the_field() {
        let tmp = TempDir::new();
        let path = tmp.path.join("session.json");
        std::fs::write(
            &path,
            r#"{"version":1,"saved_at":0,"outputs":{},"entries":[
                {"id":1,"app_id":"a","desktop_id":"a","display_name":"A",
                 "position":[0,0],"size":[400,300],"origin":"explicit","csd":false}]}"#,
        )
        .unwrap();

        let legacy = read(&path);
        assert!(
            !legacy.entries[0].focused,
            "a pre-field file restores unfocused"
        );
    }

    #[test]
    fn corrupt_file_is_quarantined_and_reads_empty() {
        let tmp = TempDir::new();
        let path = tmp.path.join("session.json");
        std::fs::write(&path, "{ not valid json ][").unwrap();

        let envelope = read(&path);
        assert!(envelope.entries.is_empty());
        assert_eq!(envelope.version, VERSION);

        // The bad file was renamed aside, not left in place or deleted.
        assert!(!path.exists());
        let quarantined: Vec<_> = std::fs::read_dir(&tmp.path)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .contains("session.json.corrupt.")
            })
            .collect();
        assert_eq!(quarantined.len(), 1, "exactly one quarantined copy");
    }

    #[test]
    fn version_mismatch_is_quarantined() {
        let tmp = TempDir::new();
        let path = tmp.path.join("session.json");
        // Well-formed JSON, but a schema version this build can't trust.
        std::fs::write(
            &path,
            r#"{"version":999,"saved_at":0,"entries":[],"outputs":{}}"#,
        )
        .unwrap();

        let envelope = read(&path);
        assert!(envelope.entries.is_empty());
        assert!(!path.exists(), "a future-version file is quarantined");
    }

    #[test]
    fn missing_file_reads_empty_without_quarantine() {
        let tmp = TempDir::new();
        let path = tmp.path.join("does-not-exist.json");
        let envelope = read(&path);
        assert!(envelope.entries.is_empty());
    }

    #[test]
    fn unreadable_file_is_quarantined_and_reads_empty() {
        let tmp = TempDir::new();
        let path = tmp.path.join("session.json");
        // A directory where the file should be makes `read_to_string` fail
        // with a non-`NotFound` error on every platform.
        std::fs::create_dir(&path).unwrap();

        let envelope = read(&path);
        assert!(envelope.entries.is_empty());

        // The unreadable path was renamed aside, not left in place — so the
        // next durable write can't clobber it.
        assert!(!path.exists());
        let quarantined: Vec<_> = std::fs::read_dir(&tmp.path)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .contains("session.json.unreadable.")
            })
            .collect();
        assert_eq!(quarantined.len(), 1, "exactly one quarantined copy");
    }

    #[test]
    fn origin_filtering_with_restore_off_keeps_explicit_carries_quit() {
        let entries = vec![
            entry(1, Origin::Explicit),
            entry(2, Origin::Quit),
            entry(3, Origin::Explicit),
        ];
        let (materialize, carried) = partition_for_restore(entries, |_| false);
        assert_eq!(
            materialize.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![1, 3],
            "explicit entries always materialize"
        );
        assert_eq!(
            carried.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![2],
            "quit entries are carried forward when restore is off"
        );
    }

    #[test]
    fn origin_filtering_with_restore_on_materializes_everything() {
        let entries = vec![entry(1, Origin::Explicit), entry(2, Origin::Quit)];
        let (materialize, carried) = partition_for_restore(entries, |_| true);
        assert_eq!(materialize.len(), 2);
        assert!(carried.is_empty());
    }

    #[test]
    fn carry_forward_survives_a_rewrite() {
        let tmp = TempDir::new();
        let path = tmp.path.join("session.json");

        // A prior session saved one explicit + one quit entry.
        let original = SessionEnvelope {
            version: VERSION,
            saved_at: 1,
            entries: vec![entry(1, Origin::Explicit), entry(2, Origin::Quit)],
            outputs: BTreeMap::new(),
            bookmarks: BTreeMap::new(),
        };
        write(&path, &original, false).unwrap();

        // Restore is off: the quit entry is carried, not materialized.
        let loaded = read(&path);
        let (_materialize, carried) = partition_for_restore(loaded.entries, |_| false);

        // The next rewrite re-emits the carried entry, so it isn't destroyed.
        let rewritten = SessionEnvelope {
            version: VERSION,
            saved_at: 2,
            entries: carried,
            outputs: BTreeMap::new(),
            bookmarks: BTreeMap::new(),
        };
        write(&path, &rewritten, false).unwrap();

        let after = read(&path);
        assert_eq!(after.entries, vec![entry(2, Origin::Quit)]);
    }

    #[test]
    fn relaunch_command_round_trips_and_defaults_none_for_old_files() {
        let tmp = TempDir::new();
        let path = tmp.path.join("session.json");
        let mut labelled = entry(1, Origin::Explicit);
        labelled.relaunch_command = Some(vec!["kitty".into(), "claude".into()]);
        labelled.relaunch_label = Some("notes".into());
        let mut unlabelled = entry(2, Origin::Explicit);
        unlabelled.relaunch_command = Some(vec!["kitty".into()]);
        let envelope = SessionEnvelope {
            version: VERSION,
            saved_at: 0,
            entries: vec![labelled, unlabelled, entry(3, Origin::Explicit)],
            outputs: BTreeMap::new(),
            bookmarks: BTreeMap::new(),
        };
        write(&path, &envelope, false).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            raw.matches("relaunch_command").count(),
            2,
            "None is not written"
        );
        assert_eq!(
            raw.matches("relaunch_label").count(),
            1,
            "None is not written"
        );
        assert_eq!(read(&path), envelope);

        std::fs::write(
            &path,
            r#"{"version":2,"saved_at":0,"outputs":{},"entries":[
                {"id":1,"app_id":"a","desktop_id":"a","display_name":"A",
                 "position":[0,0],"size":[400,300],"origin":"explicit"}]}"#,
        )
        .unwrap();
        let old = &read(&path).entries[0];
        assert_eq!(old.relaunch_command, None);
        assert_eq!(old.relaunch_label, None);
    }
}
