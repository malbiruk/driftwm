//! Relaunching a stand-in's app: the spawn under a compositor-minted activation
//! token, the pending relaunch (single owner of the token and the "launching…"
//! label), and the match of a newly mapped window back to its stand-in.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use smithay::desktop::Window;
use smithay::wayland::xdg_activation::XdgActivationToken;

use driftwm::desktop_entry::DesktopEntryCache;
use driftwm::window_ext::WindowExt;

use crate::state::{DriftWm, SuspendedId};

/// How long the identity fallback (Signal B) keeps matching a token-less new
/// window to a pending relaunch. Kept tight — token-ignoring clients map
/// quickly, and a short window shrinks the same-app capture hazard.
const FALLBACK_WINDOW: Duration = Duration::from_secs(5);

/// How long a pending relaunch lives before it is garbage-collected: the token
/// is deregistered and the "launching…" label reverts to the app name.
const RELAUNCH_TTL: Duration = Duration::from_secs(30);

/// Stamped into a compositor-minted activation token's `user_data` so the
/// relaunched window can be matched back to the suspended window it came from
/// (Signal A), ahead of the normal serial-gated activation path.
pub struct RelaunchMarker(pub SuspendedId);

/// One in-flight relaunch. The suspended window holds no pending state — this
/// is the single owner.
pub struct PendingRelaunch {
    /// The compositor-minted token, deregistered on every exit.
    token: XdgActivationToken,
    /// When the relaunch was spawned — FIFO ordering for the identity fallback.
    spawned_at: Instant,
    /// After this, the identity fallback stops matching (token match still works).
    fallback_deadline: Instant,
    /// After this, the whole pending relaunch is garbage-collected.
    deadline: Instant,
}

impl DriftWm {
    /// Relaunch the app behind a suspended window: resolve its `Exec=`, mint a
    /// compositor-owned activation token stamped so the new window can be
    /// matched back, spawn the app with that token in the child env, and record
    /// the pending relaunch (the label flips to "launching…"). Returns `false`
    /// only when the app no longer resolves to a launchable entry (so `msg
    /// relaunch` can report it); an already-in-flight relaunch is a `true`
    /// no-op.
    pub fn relaunch_suspended(&mut self, id: SuspendedId) -> bool {
        let Some(s) = self.find_suspended(id) else {
            return true;
        };
        if self.pending_relaunches.contains_key(&id) {
            return true;
        }

        // Resolve the command fresh — the app may have been uninstalled since
        // the window was suspended.
        let desktop_id = s.identity.desktop_id.clone();
        let relaunch_command = s
            .relaunch_command
            .borrow()
            .as_ref()
            .map(|command| command.argv().to_vec());
        let argv = relaunch_command.or_else(|| {
            let cache = self.desktop_entry_cache.get_or_insert_with(|| {
                tracing::info!(
                    "desktop-entry cache used before warm completed; building synchronously"
                );
                DesktopEntryCache::from_env()
            });
            cache.refresh();
            cache.launch_command(&desktop_id)
        });
        let Some(argv) = argv else {
            tracing::info!(
                "relaunch of {id:?}: '{desktop_id}' no longer resolves to a launchable entry"
            );
            return false;
        };

        // Serial-less by design: `request_activation` honors the marker ahead
        // of its serial gate.
        let now = Instant::now();
        let token = {
            let (token, data) = self.xdg_activation_state.create_external_token(None);
            data.user_data
                .insert_if_missing_threadsafe(|| RelaunchMarker(id));
            token.clone()
        };
        self.pending_relaunches.insert(
            id,
            PendingRelaunch {
                token: token.clone(),
                spawned_at: now,
                fallback_deadline: now + FALLBACK_WINDOW,
                deadline: now + RELAUNCH_TTL,
            },
        );

        let (command, env) =
            relaunch_command_and_env(&argv, token.as_str(), &self.config.child_env);
        Self::spawn_relaunch(&command, &env);

        // The label reads the pending map — flip it to "launching…" now.
        self.mark_all_dirty();
        true
    }

    /// Whether a suspended window is mid-relaunch, for the "launching…" label.
    pub fn is_suspended_launching(&self, id: SuspendedId) -> bool {
        self.pending_relaunches.contains_key(&id)
    }

    /// End an in-flight relaunch: drop the pending entry and deregister its
    /// token so a late activation of it falls through to normal placement.
    pub(super) fn cancel_pending_relaunch(&mut self, id: SuspendedId) {
        if let Some(pending) = self.pending_relaunches.remove(&id) {
            self.xdg_activation_state.remove_token(&pending.token);
        }
    }

    /// Garbage-collect pending relaunches whose 30s deadline has passed,
    /// deregistering their tokens and reverting the "launching…" label. Takes
    /// `now` explicitly so tests drive expiry deterministically; production
    /// passes the wall clock from the per-frame tick.
    pub fn sweep_pending_relaunches(&mut self, now: Instant) {
        let mut expired = Vec::new();
        self.pending_relaunches.retain(|_, p| {
            if now >= p.deadline {
                expired.push(p.token.clone());
                false
            } else {
                true
            }
        });
        if expired.is_empty() {
            return;
        }
        for token in &expired {
            self.xdg_activation_state.remove_token(token);
        }
        // A reverted label needs a redraw.
        self.mark_all_dirty();
    }

    /// The suspended window a freshly-mapped relaunched `window` should adopt,
    /// resolving both match signals. Signal A: `stashed`, the activation-token
    /// stash for this exact surface (authoritative — a stale stash means normal
    /// placement, never a fall-through to the identity fallback). Signal B: the
    /// oldest pending relaunch of the same app whose 5s fallback window is still
    /// open.
    pub(crate) fn adoption_target(
        &self,
        stashed: Option<SuspendedId>,
        window: &Window,
    ) -> Option<SuspendedId> {
        if let Some(sid) = stashed {
            return (self.pending_relaunches.contains_key(&sid)
                && self.find_suspended(sid).is_some())
            .then_some(sid);
        }

        let app_id = window.app_id_or_class().unwrap_or_default();
        if app_id.is_empty() {
            // An app-id-less window would match a (never-happens) empty-identity
            // pending; skip rather than risk an accidental capture.
            return None;
        }
        let now = Instant::now();
        let mut candidates: Vec<(SuspendedId, Instant)> = self
            .pending_relaunches
            .iter()
            .filter(|(_, p)| now < p.fallback_deadline)
            .map(|(&sid, p)| (sid, p.spawned_at))
            .collect();
        candidates.retain(|(sid, _)| {
            self.find_suspended(*sid)
                .is_some_and(|s| s.identity.app_id == app_id)
        });
        // FIFO: earliest spawn wins; ties broken by id for determinism.
        candidates.sort_by_key(|(sid, spawned)| (*spawned, *sid));
        candidates.first().map(|(sid, _)| *sid)
    }

    #[cfg(not(test))]
    fn spawn_relaunch(command: &str, env: &HashMap<String, String>) {
        crate::state::spawn_command(command, env);
    }

    #[cfg(test)]
    fn spawn_relaunch(command: &str, env: &HashMap<String, String>) {
        // Tests drive the relaunched client by hand and must never fork the real
        // app; record the request so a scenario can assert on it.
        TEST_SPAWNS.with(|spawns| spawns.borrow_mut().push((command.to_string(), env.clone())));
    }
}

/// Build the `sh -c` command line and child environment for a relaunch. The
/// activation token is exported under both env-var names clients read
/// (`XDG_ACTIVATION_TOKEN` / `DESKTOP_STARTUP_ID`), layered over the config's
/// child env. `spawn_command` runs the string through `sh -c`, so each argv
/// token is shell-quoted to survive whitespace and metacharacters.
fn relaunch_command_and_env(
    argv: &[String],
    token: &str,
    child_env: &HashMap<String, String>,
) -> (String, HashMap<String, String>) {
    let command = argv
        .iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let mut env = child_env.clone();
    env.insert("XDG_ACTIVATION_TOKEN".to_string(), token.to_string());
    env.insert("DESKTOP_STARTUP_ID".to_string(), token.to_string());
    (command, env)
}

/// POSIX single-quote a shell word: wrap in single quotes, closing and escaping
/// each embedded quote as `'\''`. Safe for any argv token.
fn shell_quote(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for c in arg.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
thread_local! {
    /// Relaunch spawns recorded in place of forking (see `spawn_relaunch`).
    /// Per-thread, so each test's fixture sees only its own spawns.
    static TEST_SPAWNS: std::cell::RefCell<Vec<(String, HashMap<String, String>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
impl DriftWm {
    /// The activation-token string minted for a pending relaunch, for a fixture
    /// client to present via `xdg_activation.activate`.
    pub fn pending_relaunch_token_for_test(&self, id: SuspendedId) -> Option<String> {
        self.pending_relaunches
            .get(&id)
            .map(|p| p.token.as_str().to_string())
    }

    /// Backdate a pending relaunch's fallback window into the past, so a
    /// token-less same-app window no longer adopts it (the identity fallback
    /// expired) while the relaunch itself is still pending.
    pub fn expire_relaunch_fallback_for_test(&mut self, id: SuspendedId) {
        if let Some(p) = self.pending_relaunches.get_mut(&id) {
            p.fallback_deadline = Instant::now() - Duration::from_secs(1);
        }
    }

    /// Drain the relaunch spawns recorded on this thread since the last drain.
    pub fn take_relaunch_spawns_for_test(&self) -> Vec<(String, HashMap<String, String>)> {
        TEST_SPAWNS.with(|spawns| std::mem::take(&mut *spawns.borrow_mut()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relaunch_command_shell_quotes_and_sets_both_token_vars() {
        let mut child_env = HashMap::new();
        child_env.insert("EXISTING".to_string(), "1".to_string());
        let argv = vec![
            "my app".to_string(),
            "--flag".to_string(),
            "a'b".to_string(),
        ];
        let (command, env) = relaunch_command_and_env(&argv, "TOK123", &child_env);
        assert_eq!(command, r#"'my app' '--flag' 'a'\''b'"#);
        assert_eq!(env["XDG_ACTIVATION_TOKEN"], "TOK123");
        assert_eq!(env["DESKTOP_STARTUP_ID"], "TOK123");
        // The child env is preserved.
        assert_eq!(env["EXISTING"], "1");
    }

    #[test]
    fn shell_quote_wraps_plain_words() {
        assert_eq!(shell_quote("firefox"), "'firefox'");
        assert_eq!(shell_quote(""), "''");
    }
}
