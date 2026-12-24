//! Keyboard event handling: VT-switch, session-lock forwarding, compositor
//! action lookup + execution, and key-repeat bookkeeping.

use smithay::{
    backend::{
        input::{Event, InputBackend, KeyState, KeyboardKeyEvent},
        session::Session,
    },
    input::keyboard::{FilterResult, Keysym, KeysymHandle, keysyms},
    utils::SERIAL_COUNTER,
};

use driftwm::config::{Action, Modifiers};

use crate::state::DriftWm;

impl DriftWm {
    /// Drop the input state that only a release event would otherwise clear,
    /// for the moments where releases stop being delivered: a VT switch, and a
    /// session pause. `held_action` above all — its repeat would go on firing,
    /// and forcing a redraw per frame, on the VT we just left.
    pub(crate) fn reset_held_input_state(&mut self) {
        self.suppressed_keys.clear();
        self.held_buttons.clear();
        // libinput posts a release per pressed button as it suspends, after
        // this; the held-back press's must go nowhere. A stale entry is
        // cleared by the button's next press.
        if let Some(held) = self.held_back_press.take() {
            self.unsent_buttons.insert(held.button);
        }
        self.held_action = None;
        self.stage.cancel_cycle();
        self.tap.reset();
    }

    /// The symbols a binding can name this key by, in the order they are tried:
    /// the one it types, then, when `layout_independent` is on, that of the
    /// layout's Latin key and the digit it types with Shift.
    fn binding_syms(&self, handle: &KeysymHandle<'_>) -> impl Iterator<Item = Keysym> + use<> {
        let typed = Some(handle.modified_sym());
        let (latin, digit) = if self.config.layout_independent {
            (
                handle.raw_latin_sym_or_raw_current_sym(),
                shifted_digit(handle),
            )
        } else {
            (None, None)
        };
        [typed, latin, digit].into_iter().flatten()
    }

    pub(super) fn on_keyboard<I: InputBackend>(&mut self, event: I::KeyboardKeyEvent) {
        let serial = SERIAL_COUNTER.next_serial();
        let time = Event::time(&event);
        let key_state = event.state();
        let keycode = event.key_code();
        let keycode_u32: u32 = keycode.into();

        // A virtual keyboard may have left the focused client on its own keymap.
        let seat = self.seat.clone();
        driftwm::protocols::virtual_keyboard::restore_seat_keymap(self, &seat);

        // While locked only the VT switch, `spawn-locked` bindings and
        // `switch-layout`, as a tap or as a key binding, are acted on; every
        // other key, bound or not, belongs to the lock surface.
        if self.session_lock.is_locked() {
            let keyboard = self.seat.get_keyboard().unwrap();
            let mods_before = keyboard.modifier_state();
            let intercepted = keyboard.input::<(), _>(
                self,
                keycode,
                key_state,
                serial,
                time,
                |state, modifiers, handle| {
                    // A password may need another layout than the one the
                    // lock found.
                    let mods = Modifiers::from_state(modifiers);
                    if let Some(peak) = state.tap.update(
                        key_state,
                        is_modifier_keysym(handle.modified_sym().raw()),
                        &mods,
                    ) && let Some(action @ Action::SwitchLayout(_)) =
                        state.config.tap_lookup(&peak)
                    {
                        state.pending_tap_action = Some(action.clone());
                    }
                    if key_state == KeyState::Released {
                        // The press was swallowed, so the lock surface must not
                        // see a release without it.
                        return if state.suppressed_keys.remove(&keycode_u32) {
                            FilterResult::Intercept(())
                        } else {
                            FilterResult::Forward
                        };
                    }
                    let raw = handle.modified_sym().raw();
                    if (0x1008FE01..=0x1008FE0C).contains(&raw) {
                        let vt = (raw - 0x1008FE01 + 1) as i32;
                        state.reset_held_input_state();
                        if let Some(ref mut session) = state.session
                            && let Err(e) = session.change_vt(vt)
                        {
                            tracing::warn!("Failed to switch to VT{vt}: {e}");
                        }
                        return FilterResult::Forward;
                    }
                    let binding = state
                        .binding_syms(&handle)
                        .find_map(|sym| state.config.lookup(modifiers, sym));
                    match binding {
                        // The plain spawn path, with no repeat: a release missed
                        // at the lock boundary would otherwise repeat the key
                        // until the unlock.
                        Some(Action::SpawnLocked(cmd)) => {
                            let cmd = cmd.clone();
                            tracing::info!("Spawning (locked): {cmd}");
                            crate::state::spawn_command(&cmd, &state.config.child_env);
                            state.suppressed_keys.insert(keycode_u32);
                            return FilterResult::Intercept(());
                        }
                        // Run after the call, like the tap.
                        Some(action @ Action::SwitchLayout(_)) => {
                            state.pending_tap_action = Some(action.clone());
                            state.suppressed_keys.insert(keycode_u32);
                            return FilterResult::Intercept(());
                        }
                        _ => {}
                    }
                    FilterResult::Forward
                },
            );
            // As unlocked: an intercepted key that changed the modifiers (a
            // lock key, AltGr) would leave the lock surface on the old state.
            if intercepted.is_some() && keyboard.modifier_state() != mods_before {
                keyboard.advertise_modifier_state(self);
            }
            if let Some(tap_action @ Action::SwitchLayout(_)) = self.pending_tap_action.take() {
                self.execute_action(&tap_action);
            }
            return;
        }

        // A key a binding consumes counts too.
        if key_state == KeyState::Pressed {
            self.touch_focused_young_window();
        }

        // Clear key repeat on release of the held key
        if key_state == KeyState::Released
            && let Some((held_keycode, _, _)) = &self.held_action
            && *held_keycode == keycode_u32
        {
            self.held_action = None;
        }

        let keyboard = self.seat.get_keyboard().unwrap();

        // THE GATE for suspended-focus keyboard behavior, captured before the
        // input closure borrows the keyboard: intent is `Suspended` AND no
        // higher-priority owner holds the derived seat focus.
        let suspended_gate = self.gated_suspended_focus();

        let mods_before = keyboard.modifier_state();
        let action = keyboard.input(
            self,
            keycode,
            key_state,
            serial,
            time,
            |state, modifiers, handle| {
                let sym = handle.modified_sym();

                // Observe-only: never intercepts, so the modifier events still
                // forward to apps. The action fires on release (below).
                let mods = Modifiers::from_state(modifiers);
                if let Some(peak) =
                    state
                        .tap
                        .update(key_state, is_modifier_keysym(sym.raw()), &mods)
                    && let Some(action) = state.config.tap_lookup(&peak)
                {
                    state.pending_tap_action = Some(action.clone());
                }

                if state.stage.cycle_state().is_some()
                    && !state.config.cycle_hold.all_held(modifiers)
                {
                    state.end_cycle();
                    return FilterResult::Forward;
                }

                if key_state == KeyState::Released {
                    // Suppress the release of any key whose press we intercepted —
                    // otherwise the focused client sees a "release without press".
                    if state.suppressed_keys.remove(&keycode_u32) {
                        return FilterResult::Intercept(None);
                    }
                    return FilterResult::Forward;
                }

                // VT switching: Ctrl+Alt+F1..F12 produces XF86Switch_VT_1..12
                let raw = sym.raw();
                if (0x1008FE01..=0x1008FE0C).contains(&raw) {
                    let vt = (raw - 0x1008FE01 + 1) as i32;
                    state.reset_held_input_state();
                    if let Some(ref mut session) = state.session
                        && let Err(e) = session.change_vt(vt)
                    {
                        tracing::warn!("Failed to switch to VT{vt}: {e}");
                    }
                    return FilterResult::Intercept(None);
                }

                // pass_keys: forward compositor keybindings to the focused window.
                // PassKeys::All  — forward everything (game-friendly).
                // PassKeys::Only — forward only the listed combos; rest stay active.
                // VT-switching above is always handled regardless.
                // Uses live config so a config-reload takes effect immediately.
                // Skip pass_keys entirely when a suspended window holds the
                // gated focus: it has no client, so a matching rule would only
                // Forward bindings (and Enter) into a `None` seat focus.
                let pass_keys = match suspended_gate {
                    Some(_) => None,
                    None => state
                        .focused_window()
                        .and_then(|w| state.live_rule_for(&w))
                        .map(|r| r.pass_keys),
                };
                for sym in state.binding_syms(&handle) {
                    if pass_keys
                        .as_ref()
                        .is_some_and(|pk| pk.allows_raw(modifiers, sym))
                    {
                        return FilterResult::Forward;
                    }
                    if let Some(action) = state.config.lookup(modifiers, sym).cloned() {
                        state.suppressed_keys.insert(keycode_u32);
                        return FilterResult::Intercept(Some(action));
                    }
                }

                // Enter over a focused suspended window relaunches it (bindings
                // above keep precedence). Suppress the release too so the
                // adopted client never sees a stray key-up. (The release path
                // returns above; the `Pressed` guard makes that explicit.)
                if let Some(id) = suspended_gate
                    && key_state == KeyState::Pressed
                    && is_enter_keysym(sym.raw())
                {
                    state.suppressed_keys.insert(keycode_u32);
                    state.relaunch_suspended(id);
                    return FilterResult::Intercept(None);
                }

                FilterResult::Forward
            },
        );

        // smithay sends modifiers only alongside a forwarded key, so a bound
        // key that changes them (Caps_Lock, Num_Lock, Super_L) would leave the
        // client on the old state until its next forwarded modifier change.
        if action.is_some() && keyboard.modifier_state() != mods_before {
            keyboard.advertise_modifier_state(self);
        }

        if let Some(ref action) = action.flatten() {
            // Set up key repeat for repeatable actions
            if action.is_repeatable() {
                let delay = std::time::Duration::from_millis(self.config.repeat_delay as u64);
                self.held_action = Some((
                    keycode_u32,
                    action.clone(),
                    std::time::Instant::now() + delay,
                ));
            } else {
                // Non-repeatable action pressed — cancel any active repeat
                self.held_action = None;
            }
            self.execute_action(action);
        }

        // Run the tap action after the modifier events were forwarded above.
        if let Some(tap_action) = self.pending_tap_action.take() {
            self.execute_action(&tap_action);
        }
    }
}

/// The digit the key types with Shift in the active layout. No layout has
/// another digit on the same key without Shift.
fn shifted_digit(handle: &KeysymHandle<'_>) -> Option<Keysym> {
    let xkb = handle.xkb().lock().unwrap();
    let layout = xkb.active_layout().0;
    // SAFETY: the symbol is copied out, no reference to the keymap is kept.
    let syms = unsafe { xkb.keymap() }.key_get_syms_by_level(handle.raw_code(), layout, 1);
    syms.first()
        .copied()
        .filter(|sym| (keysyms::KEY_0..=keysyms::KEY_9).contains(&sym.raw()))
}

/// Return or keypad-Enter — the relaunch key for a focused suspended window.
fn is_enter_keysym(raw: u32) -> bool {
    raw == keysyms::KEY_Return || raw == keysyms::KEY_KP_Enter
}

/// Tells a held chord modifier apart from a real key landing on top. The
/// modifier keysyms are the contiguous block Shift_L … Hyper_R, minus the two
/// lock keysyms in that range (Caps_Lock, Shift_Lock): those toggle rather than
/// hold, so pressing one should cancel a tap like any other key.
///
/// ISO_Level5_Shift (the Mod3 keysym) sits far below that block, so it must
/// be named separately or `mod3` taps would taint their own chord and never
/// fire.
fn is_modifier_keysym(raw: u32) -> bool {
    (keysyms::KEY_Shift_L..=keysyms::KEY_Hyper_R).contains(&raw)
        && raw != keysyms::KEY_Caps_Lock
        && raw != keysyms::KEY_Shift_Lock
        || raw == keysyms::KEY_ISO_Level5_Shift
}

/// Tracks held modifier chords so tap-modifier bindings can fire — an action
/// bound to a bare modifier combo (e.g. `alt+shift`) that triggers when the
/// chord is pressed and released with no other key on top.
#[derive(Default)]
pub(crate) struct TapTracker {
    /// High-water mark of modifiers held since the chord began.
    peak: Modifiers,
    /// Set once a non-modifier key (or pointer button) lands on top, demoting
    /// the chord from a tap to an ordinary binding prefix.
    tainted: bool,
}

impl TapTracker {
    /// Advance tracking for one key event. Returns the completed chord (the peak
    /// modifier set) when this event is the release that finishes an untainted
    /// modifier-only chord — the caller looks that up in the tap bindings.
    ///
    /// Fires at most once per chord: `peak` is a high-water mark that only clears
    /// once every modifier lifts, so the chord must fully release before it can
    /// fire again (holding one modifier and re-tapping another won't re-fire).
    pub(crate) fn update(
        &mut self,
        key_state: KeyState,
        is_modifier: bool,
        mods: &Modifiers,
    ) -> Option<Modifiers> {
        match key_state {
            KeyState::Pressed => {
                if is_modifier {
                    self.peak = self.peak.union(mods);
                } else {
                    // A real key on top: this chord is a binding prefix, not a tap.
                    self.tainted = true;
                }
                None
            }
            KeyState::Released => {
                let completed = (is_modifier && !self.tainted && !self.peak.is_empty())
                    .then(|| self.peak.clone());
                // Once the chord starts releasing, don't let later releases refire it.
                if completed.is_some() {
                    self.tainted = true;
                }
                if mods.is_empty() {
                    self.reset();
                }
                completed
            }
        }
    }

    /// Cancel any in-progress chord (a pointer button landed on top of it).
    pub(crate) fn taint(&mut self) {
        if !self.peak.is_empty() {
            self.tainted = true;
        }
    }

    /// Drop all chord state — used when key delivery may have been interrupted
    /// (VT switch), so a stale half-chord can't fire later.
    pub(crate) fn reset(&mut self) {
        self.peak = Modifiers::EMPTY;
        self.tainted = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(ctrl: bool, alt: bool, shift: bool, logo: bool) -> Modifiers {
        Modifiers {
            ctrl,
            alt,
            shift,
            logo,
            ..Modifiers::EMPTY
        }
    }

    const NONE: Modifiers = Modifiers::EMPTY;

    #[test]
    fn clean_alt_shift_tap_fires_on_release() {
        let mut t = TapTracker::default();
        let alt = m(false, true, false, false);
        let alt_shift = m(false, true, true, false);
        // Press alt, then shift.
        assert_eq!(t.update(KeyState::Pressed, true, &alt), None);
        assert_eq!(t.update(KeyState::Pressed, true, &alt_shift), None);
        // Release shift → completes the {alt,shift} chord.
        assert_eq!(
            t.update(KeyState::Released, true, &alt),
            Some(alt_shift.clone())
        );
        // Releasing alt must not refire.
        assert_eq!(t.update(KeyState::Released, true, &NONE), None);
    }

    #[test]
    fn key_on_top_taints_the_chord() {
        let mut t = TapTracker::default();
        let alt = m(false, true, false, false);
        let alt_shift = m(false, true, true, false);
        t.update(KeyState::Pressed, true, &alt);
        t.update(KeyState::Pressed, true, &alt_shift);
        // A real key (q) is pressed while the chord is held.
        t.update(KeyState::Pressed, false, &alt_shift);
        t.update(KeyState::Released, false, &alt_shift); // q up
        // Neither modifier release fires now.
        assert_eq!(t.update(KeyState::Released, true, &alt), None);
        assert_eq!(t.update(KeyState::Released, true, &NONE), None);
    }

    #[test]
    fn pointer_button_taints_the_chord() {
        let mut t = TapTracker::default();
        let alt = m(false, true, false, false);
        let alt_shift = m(false, true, true, false);
        t.update(KeyState::Pressed, true, &alt);
        t.update(KeyState::Pressed, true, &alt_shift);
        t.taint(); // alt+shift+click
        assert_eq!(t.update(KeyState::Released, true, &alt), None);
    }

    #[test]
    fn single_modifier_tap_fires() {
        let mut t = TapTracker::default();
        let alt = m(false, true, false, false);
        t.update(KeyState::Pressed, true, &alt);
        assert_eq!(t.update(KeyState::Released, true, &NONE), Some(alt));
    }

    #[test]
    fn adding_a_modifier_changes_the_completed_chord() {
        // Tapping alt+shift reports {alt,shift}, never the sub-chord {alt}.
        let mut t = TapTracker::default();
        let alt = m(false, true, false, false);
        let alt_shift = m(false, true, true, false);
        t.update(KeyState::Pressed, true, &alt);
        t.update(KeyState::Pressed, true, &alt_shift);
        assert_eq!(
            t.update(KeyState::Released, true, &alt),
            Some(alt_shift),
            "peak chord, not the partial {{alt}}"
        );
    }

    #[test]
    fn reset_clears_a_stale_half_chord() {
        // A chord held when key delivery is interrupted (lock / VT switch) must
        // not survive the reset and fire on the next unrelated tap.
        let mut t = TapTracker::default();
        let alt = m(false, true, false, false);
        let alt_shift = m(false, true, true, false);
        t.update(KeyState::Pressed, true, &alt);
        t.update(KeyState::Pressed, true, &alt_shift); // releases never observed
        t.reset();
        // A fresh alt tap fires {alt} — not the stale {alt,shift}.
        t.update(KeyState::Pressed, true, &alt);
        assert_eq!(t.update(KeyState::Released, true, &NONE), Some(alt));
    }

    #[test]
    fn plain_typing_leaves_no_residual_state() {
        let mut t = TapTracker::default();
        let q = NONE;
        t.update(KeyState::Pressed, false, &q);
        t.update(KeyState::Released, false, &q);
        // A subsequent clean alt tap still fires.
        let alt = m(false, true, false, false);
        t.update(KeyState::Pressed, true, &alt);
        assert_eq!(t.update(KeyState::Released, true, &NONE), Some(alt));
    }

    #[test]
    fn mod3_tap_fires_via_is_modifier_keysym() {
        // Other tests pass a hand-picked `is_modifier` bool; this one runs the
        // real is_modifier_keysym so a regression there is caught here too.
        let mut t = TapTracker::default();
        let mod3 = Modifiers {
            mod3: true,
            ..Modifiers::EMPTY
        };
        let is_mod3 = is_modifier_keysym(keysyms::KEY_ISO_Level5_Shift);
        t.update(KeyState::Pressed, is_mod3, &mod3);
        assert_eq!(t.update(KeyState::Released, is_mod3, &NONE), Some(mod3));
    }

    #[test]
    fn mod3_press_would_taint_its_own_chord_if_treated_as_a_normal_key() {
        // Without the ISO_Level5_Shift carve-out, this press taints the chord
        // as a non-modifier key, so the release never completes it.
        let mut t = TapTracker::default();
        let mod3 = Modifiers {
            mod3: true,
            ..Modifiers::EMPTY
        };
        t.update(KeyState::Pressed, false, &mod3);
        assert_eq!(t.update(KeyState::Released, false, &NONE), None);
    }
}
