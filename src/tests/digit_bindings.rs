//! A binding on a digit matches the key that types the digit with Shift, on
//! the layouts whose number row types other characters without it. What the key
//! types by itself is tried first, and `pass_keys` goes by the same symbols.

use driftwm::config::{Action, LayoutSwitch};

use super::client::ClientId;
use super::input_backend::{KEY_1, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_W, key_press, key_release};
use super::lock_bindings::keys;
use super::{Fixture, config, map_window};
use crate::state::{SpawnCapture, capture_spawns, take_captured_spawns};

/// The key of the 0 in the number row, right of the 9.
const KEY_0: u32 = 11;
/// Left of the 1.
const KEY_GRAVE: u32 = 41;
const KEY_KP1: u32 = 79;

const RELEASED: u32 = 0;
const PRESSED: u32 = 1;

struct Typing {
    _capture: SpawnCapture,
    f: Fixture,
    app: ClientId,
}

/// A focused window under `keyboard`, the keys of `[input.keyboard]`. Each of
/// `bound` runs `echo` with its own name.
fn typing(keyboard: &str, bound: &[&str], rule: &str) -> Typing {
    let bindings: String = (bound.iter())
        .map(|combo| format!("\"{combo}\" = \"spawn echo {combo}\"\n"))
        .collect();
    let capture = capture_spawns();
    let mut f = Fixture::with_config(config(&format!(
        "[input.keyboard]\n{keyboard}\n[keybindings]\n{bindings}\n\
         [[window_rules]]\napp_id = \"app\"\n{rule}\n"
    )));
    f.add_output(1, (1920, 1080));
    let app = f.add_client();
    map_window(&mut f, app, "app", (400, 300));
    f.client(app).drain_keyboard_events();
    Typing {
        _capture: capture,
        f,
        app,
    }
}

impl Typing {
    /// Tap `key` with `held` down. Returns what ran and what the app got of
    /// `key`.
    fn tap(&mut self, held: &[u32], key: u32) -> (Vec<String>, Vec<(u32, u32)>) {
        for &modifier in held {
            key_press(&mut self.f, modifier);
        }
        key_press(&mut self.f, key);
        key_release(&mut self.f, key);
        for &modifier in held {
            key_release(&mut self.f, modifier);
        }
        let mut sent = keys(&mut self.f, self.app);
        sent.retain(|(code, _)| *code == key);
        (take_captured_spawns(), sent)
    }
}

fn ran(combo: &str) -> (Vec<String>, Vec<(u32, u32)>) {
    (vec![format!("echo {combo}")], vec![])
}

fn sent(key: u32) -> (Vec<String>, Vec<(u32, u32)>) {
    (vec![], vec![(key, PRESSED), (key, RELEASED)])
}

#[test]
fn every_digit_runs_its_binding_on_layouts_that_need_shift_for_it() {
    let digits: Vec<String> = (0..=9).map(|n| format!("ctrl+{n}")).collect();
    let digits: Vec<&str> = digits.iter().map(String::as_str).collect();
    for layout in ["fr", "be", "cz", "sk", "us"] {
        let mut t = typing(&format!("layout = \"{layout}\""), &digits, "");
        for (n, digit) in digits.iter().enumerate() {
            let key = if n == 0 { KEY_0 } else { KEY_1 + n as u32 - 1 };
            assert_eq!(t.tap(&[KEY_LEFTCTRL], key), ran(digit), "{layout}");
        }
    }
}

#[test]
fn with_shift_held_it_is_another_combination() {
    let mut t = typing("layout = \"fr\"", &["ctrl+1"], "");
    assert_eq!(t.tap(&[KEY_LEFTCTRL, KEY_LEFTSHIFT], KEY_1), sent(KEY_1));
}

#[test]
fn a_binding_on_the_character_the_key_types_comes_first() {
    let mut t = typing("layout = \"fr\"", &["ctrl+1", "ctrl+ampersand"], "");
    assert_eq!(t.tap(&[KEY_LEFTCTRL], KEY_1), ran("ctrl+ampersand"));
}

/// Hungarian has its 0 left of the 1, and a letter right of the 9.
#[test]
fn the_digit_counts_and_not_the_place_of_the_key() {
    let mut t = typing("layout = \"hu\"", &["ctrl+0"], "");
    assert_eq!(t.tap(&[KEY_LEFTCTRL], KEY_0), sent(KEY_0));
    assert_eq!(t.tap(&[KEY_LEFTCTRL], KEY_GRAVE), ran("ctrl+0"));
}

#[test]
fn the_keypad_does_not_run_it() {
    for num_lock in [true, false] {
        let keyboard = format!("layout = \"fr\"\nnum_lock = {num_lock}");
        let mut t = typing(&keyboard, &["ctrl+1"], "");
        assert_eq!(t.tap(&[KEY_LEFTCTRL], KEY_KP1), sent(KEY_KP1));
    }
}

#[test]
fn the_active_one_of_several_layouts_counts() {
    let mut t = typing("layout = \"us,fr\"", &["ctrl+1"], "");
    assert_eq!(t.tap(&[KEY_LEFTCTRL], KEY_1), ran("ctrl+1"), "us");

    t.f.state()
        .execute_action(&Action::SwitchLayout(LayoutSwitch::Next));
    assert_eq!(t.tap(&[KEY_LEFTCTRL], KEY_1), ran("ctrl+1"), "fr");
}

#[test]
fn without_layout_independent_the_app_gets_the_key() {
    let mut t = typing(
        "layout = \"fr\"\nlayout_independent = false",
        &["ctrl+1"],
        "",
    );
    assert_eq!(t.tap(&[KEY_LEFTCTRL], KEY_1), sent(KEY_1));
}

#[test]
fn pass_keys_goes_by_the_same_symbols_in_the_same_order() {
    let shift: &[u32] = &[KEY_LEFTCTRL, KEY_LEFTSHIFT];
    let ctrl: &[u32] = &[KEY_LEFTCTRL];
    for (layout, bound, listed, held, key, runs) in [
        ("fr", "ctrl+1", "ctrl+1", ctrl, KEY_1, false),
        ("us", "ctrl+shift+1", "ctrl+shift+1", shift, KEY_1, false),
        ("ru,us", "ctrl+w", "ctrl+w", ctrl, KEY_W, false),
        ("fr", "ctrl+ampersand", "ctrl+1", ctrl, KEY_1, true),
        ("fr", "ctrl+1", "ctrl+ampersand", ctrl, KEY_1, false),
    ] {
        let mut t = typing(
            &format!("layout = \"{layout}\""),
            &[bound],
            &format!("pass_keys = [\"{listed}\"]"),
        );
        let expected = if runs { ran(bound) } else { sent(key) };
        assert_eq!(
            t.tap(held, key),
            expected,
            "{layout}: {bound} bound, {listed} listed"
        );
    }
}
