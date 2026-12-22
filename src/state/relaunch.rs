//! Relaunching a stand-in's app: the spawn under a compositor-minted activation
//! token, the pending relaunch (single owner of the token and the "launching…"
//! label), and the match of a newly mapped window back to its stand-in.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use smithay::desktop::Window;
use smithay::utils::{Logical, Size};
use smithay::wayland::xdg_activation::XdgActivationToken;

use driftwm::desktop_entry::DesktopEntryCache;
use driftwm::window_ext::WindowExt;

use crate::state::{DriftWm, SuspendedId};

/// How long the identity fallback (Signal B) keeps matching a token-less new
/// window to a pending relaunch. Kept tight — token-ignoring clients map
/// quickly, and a short window shrinks the same-app capture hazard. Start-up
/// relaunches may outlast it, see [`DriftWm::relaunch_at_startup`].
pub(crate) const FALLBACK_WINDOW: Duration = Duration::from_secs(5);

/// How long a pending relaunch lives before it is garbage-collected: the token
/// is deregistered and the "launching…" label reverts to the app name.
pub(crate) const RELAUNCH_TTL: Duration = Duration::from_secs(30);

/// Stamped into a compositor-minted activation token's `user_data` so the
/// relaunched window can be matched back to the suspended window it came from
/// (Signal A), ahead of the normal serial-gated activation path.
pub struct RelaunchMarker(pub SuspendedId);

/// One in-flight relaunch. The suspended window holds no pending state — this
/// is the single owner.
pub struct PendingRelaunch {
    /// The compositor-minted token, deregistered on every exit. `None` for a
    /// slot given back, whose token went with the adoption, and once a front
    /// window has opened: these match by app id alone.
    pub(super) token: Option<XdgActivationToken>,
    /// Pending again because the window that adopted the stand-in turned out to
    /// be a splash, not because it was relaunched.
    given_back: bool,
    /// When the relaunch was spawned — FIFO ordering for the identity fallback.
    /// A slot given back keeps it, and with it its place among its app's.
    spawned_at: Instant,
    /// What the identity fallback's time counts from: the spawn, or the
    /// give-back.
    fallback_from: Instant,
    /// How long the identity fallback matches (token match still works).
    fallback: Duration,
    /// After this, the whole pending relaunch is garbage-collected.
    deadline: Instant,
    /// A window stands in front of the stand-in, which waits for as long as
    /// that one is open: neither clock counts.
    pub(super) held: bool,
}

/// What a newly mapped window does about a stand-in waiting for its app.
#[derive(Clone, Copy, Debug)]
pub(crate) enum RelaunchMatch {
    /// Take its place.
    Adopt(SuspendedId),
    /// Open in front of it, see `front_windows.rs`.
    InFront(SuspendedId),
}

/// A pending relaunch's place among its app's, kept by the window that adopts
/// its stand-in so that a slot it gives back keeps it.
#[derive(Clone, Copy, Debug)]
pub struct RelaunchPlace {
    spawned_at: Instant,
    fallback: Duration,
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
        self.begin_relaunch(id, FALLBACK_WINDOW)
    }

    /// Relaunch for the session-start queue. A slow app may map its window
    /// without its token late into the launch, so the app-id fallback lasts the
    /// whole pending time while this is its app's only relaunch in flight (the
    /// queue keeps one per app, so the only window it can take by mistake is
    /// one the user opens meanwhile). Beside a hand relaunch of the same app it
    /// would take that one's window, so it gets [`FALLBACK_WINDOW`] instead.
    pub(crate) fn relaunch_at_startup(&mut self, id: SuspendedId) -> bool {
        self.begin_relaunch(id, RELAUNCH_TTL)
    }

    fn begin_relaunch(&mut self, id: SuspendedId, fallback: Duration) -> bool {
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
                token: Some(token.clone()),
                given_back: false,
                spawned_at: now,
                fallback_from: now,
                fallback,
                deadline: now + RELAUNCH_TTL,
                held: false,
            },
        );
        // A stand-in gets one launch whoever starts it, so a hand relaunch takes
        // it off the start-up queue.
        self.session_store
            .startup_relaunches
            .retain(|&queued| queued != id);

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
            if let Some(token) = &pending.token {
                self.xdg_activation_state.remove_token(token);
            }
            self.advance_startup_relaunches();
        }
    }

    /// Where `id`'s relaunch stands among its app's, while it is pending.
    pub(super) fn relaunch_place(&self, id: SuspendedId) -> Option<RelaunchPlace> {
        self.pending_relaunches.get(&id).map(|p| RelaunchPlace {
            spawned_at: p.spawned_at,
            fallback: p.fallback,
        })
    }

    /// Make `id` pending again without spawning anything: its app is running,
    /// and the app's next window takes the slot by app id. It keeps its `place`
    /// among its app's; the match by app id and the time to live start over.
    pub(super) fn repend_relaunch(&mut self, id: SuspendedId, place: RelaunchPlace) {
        let now = Instant::now();
        let held = self.has_front_window(id);
        self.pending_relaunches.insert(
            id,
            PendingRelaunch {
                token: None,
                given_back: true,
                spawned_at: place.spawned_at,
                fallback_from: now,
                fallback: place.fallback,
                deadline: now + RELAUNCH_TTL,
                held,
            },
        );
        // The label reads the pending map.
        self.mark_all_dirty();
    }

    /// Keep `id` pending until [`Self::let_go_relaunch`]: a window opened in
    /// front of it. That window answered the launch, so as on an adoption the
    /// token ends (an app started from the window may have inherited it) and
    /// the start-up queue goes on.
    pub(super) fn hold_relaunch(&mut self, id: SuspendedId) {
        let Some(pending) = self.pending_relaunches.get_mut(&id) else {
            return;
        };
        pending.held = true;
        if let Some(token) = pending.token.take() {
            self.xdg_activation_state.remove_token(&token);
        }
        self.advance_startup_relaunches();
    }

    /// Start the clocks of `id` over, if it is held: the last window in front of
    /// it closed, hid or moved into a slot. It stops counting as given back, so
    /// that no later window of the app dismisses it.
    pub(super) fn let_go_relaunch(&mut self, id: SuspendedId) {
        if let Some(pending) = self.pending_relaunches.get_mut(&id).filter(|p| p.held) {
            let now = Instant::now();
            pending.held = false;
            pending.given_back = false;
            pending.fallback_from = now;
            pending.deadline = now + RELAUNCH_TTL;
        }
    }

    /// Dismiss `app_id`'s slots given back and still waiting: a window leading
    /// the app was placed fresh instead, and would stand beside them.
    pub(super) fn dismiss_returned_slots(&mut self, app_id: &str) {
        let returned: Vec<SuspendedId> = self
            .pending_relaunches
            .iter()
            .filter(|(_, p)| p.given_back && !p.held)
            .map(|(&id, _)| id)
            .filter(|&id| {
                self.find_suspended(id)
                    .is_some_and(|s| s.identity.app_id == app_id)
            })
            .collect();
        for id in returned {
            self.dismiss_suspended(id);
        }
    }

    /// Garbage-collect pending relaunches whose 30s deadline has passed,
    /// deregistering their tokens and reverting the "launching…" label. Takes
    /// `now` explicitly so tests drive expiry deterministically; production
    /// passes the wall clock from the per-frame tick.
    pub fn sweep_pending_relaunches(&mut self, now: Instant) {
        let mut expired = Vec::new();
        self.pending_relaunches.retain(|_, p| {
            if !p.held && now >= p.deadline {
                expired.push(p.token.clone());
                false
            } else {
                true
            }
        });
        if expired.is_empty() {
            return;
        }
        for token in expired.iter().flatten() {
            self.xdg_activation_state.remove_token(token);
        }
        // A reverted label needs a redraw.
        self.mark_all_dirty();
        self.advance_startup_relaunches();
    }

    /// The suspended window a freshly-mapped relaunched `window` should adopt
    /// or open in front of, resolving both match signals. Signal A: `stashed`,
    /// the activation-token stash for this exact surface (authoritative — a
    /// stale stash means normal placement, never a fall-through to the identity
    /// fallback). Signal B: the oldest pending relaunch of the same app whose
    /// fallback window is still open, for a window that is not a dialog, a
    /// modal window or a widget.
    ///
    /// `fixed_at` is the size of a window that can't be resized. It adopts only
    /// a stand-in of that size and opens in front of any other, one window to a
    /// stand-in.
    pub(crate) fn adoption_target(
        &self,
        stashed: Option<SuspendedId>,
        window: &Window,
        fixed_at: Option<Size<i32, Logical>>,
    ) -> Option<RelaunchMatch> {
        // Saves and suspends leave dialogs, modal windows and widgets out, so
        // one is another window of its app, not the one a launch is waiting
        // for. The rule is resolved live, as the placement pass resolves it,
        // so the two agree on every pass.
        let secondary = window.parent_surface().is_some()
            || window.is_modal()
            || self.live_rule_for(window).is_some_and(|r| r.is_widget());

        if let Some(sid) = stashed {
            let pending = self
                .pending_relaunches
                .get(&sid)
                .filter(|_| self.find_suspended(sid).is_some())?;
            if secondary || fixed_at.is_none_or(|size| self.sized_as_slot(size, sid)) {
                return Some(RelaunchMatch::Adopt(sid));
            }
            return (!pending.held).then_some(RelaunchMatch::InFront(sid));
        }

        if secondary {
            return None;
        }
        let app_id = window.app_id_or_class().unwrap_or_default();
        if app_id.is_empty() {
            // An app-id-less window would match a (never-happens) empty-identity
            // pending; skip rather than risk an accidental capture.
            return None;
        }
        let now = Instant::now();
        let mut same_app: Vec<(SuspendedId, &PendingRelaunch)> = self
            .pending_relaunches
            .iter()
            .filter(|(sid, _)| {
                self.find_suspended(**sid)
                    .is_some_and(|s| s.identity.app_id == app_id)
            })
            .map(|(&sid, p)| (sid, p))
            .collect();
        // See `relaunch_at_startup`: the long fallback needs the app's sole relaunch.
        let shared = same_app.iter().filter(|(_, p)| !p.held).count() > 1;
        same_app.retain(|(_, p)| {
            let fallback = if shared {
                p.fallback.min(FALLBACK_WINDOW)
            } else {
                p.fallback
            };
            p.held || now < p.fallback_from + fallback
        });
        // FIFO: earliest spawn wins; ties broken by id for determinism.
        same_app.sort_by_key(|(sid, p)| (p.spawned_at, *sid));
        let Some(size) = fixed_at else {
            return same_app.first().map(|(sid, _)| RelaunchMatch::Adopt(*sid));
        };
        if let Some((sid, _)) = same_app
            .iter()
            .find(|(sid, _)| self.sized_as_slot(size, *sid))
        {
            return Some(RelaunchMatch::Adopt(*sid));
        }
        same_app
            .iter()
            .find(|(_, p)| !p.held)
            .map(|(sid, _)| RelaunchMatch::InFront(*sid))
    }

    /// Whether a window of `size` is the size stand-in `sid` gives the one that
    /// adopts it.
    pub(super) fn sized_as_slot(&self, size: Size<i32, Logical>, sid: SuspendedId) -> bool {
        self.find_suspended(sid).is_some_and(|s| {
            let (_, slot) = self.adopt_rect(&s);
            (size.w - slot.w).abs() <= 1 && (size.h - slot.h).abs() <= 1
        })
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
            .and_then(|p| p.token.as_ref())
            .map(|token| token.as_str().to_string())
    }

    /// Close a pending relaunch's fallback window, so a token-less same-app
    /// window no longer adopts it (the identity fallback expired) while the
    /// relaunch itself is still pending.
    pub fn expire_relaunch_fallback_for_test(&mut self, id: SuspendedId) {
        if let Some(p) = self.pending_relaunches.get_mut(&id) {
            p.fallback = Duration::ZERO;
        }
    }

    /// Move a pending relaunch's clocks back by `by`, as if it had started
    /// that much earlier.
    pub fn age_pending_relaunch_for_test(&mut self, id: SuspendedId, by: Duration) {
        if let Some(p) = self.pending_relaunches.get_mut(&id) {
            p.spawned_at -= by;
            p.fallback_from -= by;
            p.deadline -= by;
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
