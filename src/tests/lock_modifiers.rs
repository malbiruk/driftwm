//! A bound key never reaches the client, so a lock it flips has to be
//! advertised on its own, or the client keeps typing with the old lock state
//! until the next forwarded modifier change.

use smithay::input::keyboard::xkb;

use super::client::{ClientId, KeyboardEvent};
use super::input_backend::{key_press, key_release};
use super::virtual_keyboard::compile_keymap;
use super::{Fixture, config, map_window};

/// evdev codes, the space `key_press` reports in.
const KEY_Z: u32 = 44;
const KEY_CAPSLOCK: u32 = 58;
const KEY_NUMLOCK: u32 = 69;
const KEY_LEFTCTRL: u32 = 29;
const KEY_LEFTSHIFT: u32 = 42;

/// Bit positions in the standard pc keymap's modifier mask.
pub(super) const LOCK: u32 = 1 << 1;
const MOD2: u32 = 1 << 4;
const SHIFT: u32 = 1;

/// `wl_keyboard.key` states.
const RELEASED: u32 = 0;
const PRESSED: u32 = 1;

fn focused_client(toml: &str) -> (Fixture, ClientId) {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "term", (400, 300));
    f.client(id).drain_keyboard_events();
    (f, id)
}

/// `(mods_depressed, mods_locked)` of the last modifiers event the client heard.
pub(super) fn last_modifiers(f: &mut Fixture, id: ClientId) -> Option<(u32, u32)> {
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

fn keymaps_received(f: &mut Fixture, id: ClientId) -> usize {
    f.roundtrip(id);
    f.client(id)
        .keyboard_events()
        .iter()
        .filter(|e| matches!(e, KeyboardEvent::Keymap(_)))
        .count()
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

#[test]
fn a_layout_reload_leaves_the_client_with_num_lock_on() {
    let (mut f, id) = focused_client("[input.keyboard]\nlayout = \"us\"\nnum_lock = true\n");

    f.state()
        .reload_config_from_contents("[input.keyboard]\nlayout = \"de\"\n");

    assert_eq!(last_locked(&mut f, id).map(|m| m & MOD2), Some(MOD2));
    // The reload queues a mode change for the headless output; nothing here
    // applies it, and the teardown leak check counts it.
    f.state().pending_mode_changes.clear();
}

#[test]
fn a_layout_reload_with_an_identical_keymap_keeps_the_client_in_step_with_the_lock_keys() {
    let (mut f, id) = focused_client("[input.keyboard]\nnum_lock = false\n");
    key_press(&mut f, KEY_CAPSLOCK);
    key_release(&mut f, KEY_CAPSLOCK);
    assert_eq!(last_locked(&mut f, id).map(|m| m & LOCK), Some(LOCK));
    f.client(id).drain_keyboard_events();

    f.state()
        .reload_config_from_contents("[input.keyboard]\nnum_lock = false\nmodel = \"pc105\"\n");

    assert_eq!(
        keymaps_received(&mut f, id),
        0,
        "precondition: the new layout compiles to the keymap the client holds"
    );
    let keyboard = f.state().seat.get_keyboard().unwrap();
    assert_eq!(
        last_locked(&mut f, id),
        Some(keyboard.modifier_state().serialized.locked)
    );
    f.state().pending_mode_changes.clear();
}

#[test]
fn a_virtual_key_after_an_identical_keymap_reload_still_decodes_under_its_own_keymap_and_shift() {
    let (mut f, a) = focused_client("");
    let b = f.add_client();
    let vk = f.client(b).create_virtual_keyboard();
    let keymap = compile_keymap("de");
    let text = keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    f.client(b).virtual_keyboard_keymap(&vk, &text);
    let shift = 1u32 << keymap.mod_get_index(xkb::MOD_NAME_SHIFT);
    f.client(b).virtual_keyboard_modifiers(&vk, shift);
    f.client(b).virtual_keyboard_key(&vk, 1, KEY_Z, true);
    f.client(b).virtual_keyboard_key(&vk, 2, KEY_Z, false);
    f.roundtrip(b);
    f.roundtrip(a);

    f.state()
        .reload_config_from_contents("[input.keyboard]\nmodel = \"pc105\"\n");
    f.state().pending_mode_changes.clear();
    f.roundtrip(a);
    f.client(a).drain_keyboard_events();

    f.client(b).virtual_keyboard_key(&vk, 3, KEY_Z, true);
    f.roundtrip(b);
    f.roundtrip(a);

    let events = f.client(a).drain_keyboard_events();
    let key = events
        .iter()
        .position(|e| matches!(e, KeyboardEvent::Key { .. }))
        .expect("the virtual key reaches the client");
    let modifiers = events[..key].iter().rposition(|e| {
        matches!(e, KeyboardEvent::Modifiers { mods_depressed, .. } if *mods_depressed == shift)
    });
    let keymap_sent = events[..key]
        .iter()
        .position(|e| *e == KeyboardEvent::Keymap(text.clone()));
    assert!(
        matches!((keymap_sent, modifiers), (Some(k), Some(m)) if k < m),
        "the virtual keymap, then its Shift, must precede the key: {events:?}"
    );
}

/// smithay's order: a modifier key goes out first, then the `modifiers` it
/// caused.
#[test]
fn a_modifier_press_reaches_the_client_as_a_key_and_then_the_modifiers_it_causes() {
    let (mut f, id) = focused_client("");

    key_press(&mut f, KEY_LEFTSHIFT);
    f.roundtrip(id);

    let events = f.client(id).drain_keyboard_events();
    assert!(
        matches!(
            events.as_slice(),
            [
                KeyboardEvent::Key {
                    key: KEY_LEFTSHIFT,
                    state: PRESSED,
                },
                KeyboardEvent::Modifiers {
                    mods_depressed: SHIFT,
                    ..
                }
            ]
        ),
        "{events:?}"
    );
}

#[test]
fn a_modifier_release_reaches_the_client_as_a_key_and_then_the_modifiers_it_causes() {
    let (mut f, id) = focused_client("");
    key_press(&mut f, KEY_LEFTSHIFT);
    f.roundtrip(id);
    f.client(id).drain_keyboard_events();

    key_release(&mut f, KEY_LEFTSHIFT);
    f.roundtrip(id);

    let events = f.client(id).drain_keyboard_events();
    assert!(
        matches!(
            events.as_slice(),
            [
                KeyboardEvent::Key {
                    key: KEY_LEFTSHIFT,
                    state: RELEASED,
                },
                KeyboardEvent::Modifiers {
                    mods_depressed: 0,
                    ..
                }
            ]
        ),
        "{events:?}"
    );
}
