//! A bound key never reaches the client, so a lock it flips has to be
//! advertised on its own, or the client keeps typing with the old lock state
//! until the next forwarded modifier change.

use super::client::{ClientId, KeyboardEvent};
use super::input_backend::{key_press, key_release};
use super::{Fixture, config, map_window};

/// evdev codes, the space `key_press` reports in.
const KEY_Z: u32 = 44;
const KEY_CAPSLOCK: u32 = 58;
const KEY_NUMLOCK: u32 = 69;
const KEY_LEFTCTRL: u32 = 29;

/// Bit positions in the standard pc keymap's modifier mask.
const LOCK: u32 = 1 << 1;
const MOD2: u32 = 1 << 4;

fn focused_client(toml: &str) -> (Fixture, ClientId) {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "term", (400, 300));
    f.client(id).drain_keyboard_events();
    (f, id)
}

/// `(mods_depressed, mods_locked)` of the last modifiers event the client heard.
fn last_modifiers(f: &mut Fixture, id: ClientId) -> Option<(u32, u32)> {
    f.roundtrip(id);
    f.client(id)
        .keyboard_events()
        .iter()
        .rev()
        .find_map(|e| match e {
            KeyboardEvent::Modifiers {
                mods_depressed,
                mods_locked,
            } => Some((*mods_depressed, *mods_locked)),
            _ => None,
        })
}

fn last_locked(f: &mut Fixture, id: ClientId) -> Option<u32> {
    last_modifiers(f, id).map(|(_, locked)| locked)
}

fn modifiers_events(f: &mut Fixture, id: ClientId) -> usize {
    f.roundtrip(id);
    f.client(id)
        .keyboard_events()
        .iter()
        .filter(|e| matches!(e, KeyboardEvent::Modifiers { .. }))
        .count()
}

fn key_events(f: &mut Fixture, id: ClientId) -> usize {
    f.roundtrip(id);
    f.client(id)
        .keyboard_events()
        .iter()
        .filter(|e| matches!(e, KeyboardEvent::Key { .. }))
        .count()
}

#[test]
fn a_bound_caps_lock_tells_the_focused_client_the_lock_is_on() {
    let (mut f, id) = focused_client("[keybindings]\n\"Caps_Lock\" = \"zoom-out\"\n");

    key_press(&mut f, KEY_CAPSLOCK);
    key_release(&mut f, KEY_CAPSLOCK);

    assert_eq!(key_events(&mut f, id), 0, "the bound key is intercepted");
    let (depressed, locked) = last_modifiers(&mut f, id).unwrap();
    assert_eq!(
        (depressed, locked & LOCK),
        (0, LOCK),
        "locked, and not left held down"
    );
}

#[test]
fn a_bound_num_lock_tells_the_focused_client_the_lock_is_off() {
    let (mut f, id) = focused_client(
        "[input.keyboard]\nnum_lock = true\n[keybindings]\n\"Num_Lock\" = \"zoom-out\"\n",
    );

    key_press(&mut f, KEY_NUMLOCK);
    key_release(&mut f, KEY_NUMLOCK);

    assert_eq!(key_events(&mut f, id), 0, "the bound key is intercepted");
    assert_eq!(last_locked(&mut f, id).map(|m| m & MOD2), Some(0));
}

#[test]
fn a_bound_letter_sends_the_client_no_modifiers_of_its_own() {
    let (mut f, id) = focused_client("[keybindings]\n\"ctrl+z\" = \"zoom-out\"\n");
    key_press(&mut f, KEY_LEFTCTRL);
    f.roundtrip(id);
    f.client(id).drain_keyboard_events();

    key_press(&mut f, KEY_Z);
    key_release(&mut f, KEY_Z);

    assert_eq!(modifiers_events(&mut f, id), 0);
}

#[test]
fn an_unbound_caps_lock_reaches_the_client_with_the_lock_on() {
    let (mut f, id) = focused_client("");

    key_press(&mut f, KEY_CAPSLOCK);
    key_release(&mut f, KEY_CAPSLOCK);

    assert!(key_events(&mut f, id) > 0, "the key itself is forwarded");
    assert_eq!(last_locked(&mut f, id).map(|m| m & LOCK), Some(LOCK));
}
