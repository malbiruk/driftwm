//! `spawn-locked` and `switch-layout` are the key bindings that run while the
//! screen is locked (a `switch-layout` tap too, see `system_keyboard`); every
//! other key still belongs to the lock surface's password field.

use std::time::Duration;

use super::client::{ClientId, KeyboardEvent};
use super::input_backend::{KEY_1, key_press, key_release};
use super::lock_modifiers::{LOCK, last_modifiers};
use super::session_lock::confirm_lock;
use super::{Fixture, config, map_window};
use crate::ipc::dispatch;
use crate::ipc::protocol::Request;
use crate::state::{SpawnCapture, capture_spawns, take_captured_spawns};

/// evdev codes, the space `key_press` reports in.
const KEY_Z: u32 = 44;
const KEY_L: u32 = 38;
const KEY_SPACE: u32 = 57;
const KEY_LEFTALT: u32 = 56;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_CAPSLOCK: u32 = 58;
const KEY_RIGHTALT: u32 = 100;
const KEY_LEFTCTRL: u32 = 29;
const KEY_MUTE: u32 = 113;
const KEY_VOLUMEDOWN: u32 = 114;
const KEY_F1: u32 = 59;
const KEY_F2: u32 = 60;
const KEY_F3: u32 = 61;
const KEY_F4: u32 = 62;
const KEY_F10: u32 = 68;

/// `wl_keyboard.key` states.
const RELEASED: u32 = 0;
const PRESSED: u32 = 1;

/// A desktop window client and a lock client whose lock surface holds the
/// keyboard. Spawns are captured, so nothing here runs a real command.
struct Locked {
    _capture: SpawnCapture,
    f: Fixture,
    window: ClientId,
    locker: ClientId,
}

fn locked(toml: &str) -> Locked {
    let mut l = unlocked(toml);
    l.f.skip_baseline_check();
    let output = l.f.state().space.outputs().next().unwrap().clone();
    l.f.client(l.locker).lock_session();
    l.f.roundtrip(l.locker);
    confirm_lock(&mut l.f, l.locker, &output);
    l.f.client(l.locker).drain_keyboard_events();
    l
}

fn unlocked(toml: &str) -> Locked {
    let capture = capture_spawns();
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    let window = f.add_client();
    map_window(&mut f, window, "term", (400, 300));
    f.client(window).drain_keyboard_events();
    let locker = f.add_client();
    Locked {
        _capture: capture,
        f,
        window,
        locker,
    }
}

/// The `(key, state)` pairs the client received since the last call.
pub(super) fn keys(f: &mut Fixture, id: ClientId) -> Vec<(u32, u32)> {
    f.roundtrip(id);
    f.client(id)
        .drain_keyboard_events()
        .into_iter()
        .filter_map(|e| match e {
            KeyboardEvent::Key { key, state } => Some((key, state)),
            _ => None,
        })
        .collect()
}

fn tap(f: &mut Fixture, key: u32) {
    key_press(f, key);
    key_release(f, key);
}

/// Repeats are 10ms apart with no initial delay; `apply_key_repeat` reads the
/// wall clock, so wait one out.
fn repeat_tick(f: &mut Fixture) {
    std::thread::sleep(Duration::from_millis(15));
    f.state().apply_key_repeat();
}

const REPEATING: &str = "[input.keyboard]\nrepeat_delay = 0\nrepeat_rate = 100\n";

#[test]
fn a_spawn_locked_key_runs_once_and_the_lock_surface_never_sees_it() {
    let mut l = locked("[keybindings]\n\"XF86AudioMute\" = \"spawn-locked echo mute\"\n");

    key_press(&mut l.f, KEY_MUTE);
    assert_eq!(take_captured_spawns(), ["echo mute"]);
    key_release(&mut l.f, KEY_MUTE);

    assert_eq!(take_captured_spawns(), Vec::<String>::new());
    assert_eq!(keys(&mut l.f, l.locker), []);
}

#[test]
fn a_spawn_or_exec_key_stays_blocked_and_reaches_the_lock_surface() {
    let mut l = locked(
        "[keybindings]\n\"XF86AudioMute\" = \"spawn echo a\"\n\"XF86AudioLowerVolume\" = \"exec echo b\"\n",
    );

    tap(&mut l.f, KEY_MUTE);
    tap(&mut l.f, KEY_VOLUMEDOWN);

    assert_eq!(take_captured_spawns(), Vec::<String>::new());
    assert_eq!(
        keys(&mut l.f, l.locker),
        [
            (KEY_MUTE, PRESSED),
            (KEY_MUTE, RELEASED),
            (KEY_VOLUMEDOWN, PRESSED),
            (KEY_VOLUMEDOWN, RELEASED)
        ]
    );
}

#[test]
fn quit_reload_focus_and_camera_bindings_do_nothing_and_reach_the_lock_surface() {
    let mut l = locked(
        "[keybindings]\n\"F1\" = \"quit\"\n\"F2\" = \"reload-config\"\n\"F3\" = \"focus-nearest up\"\n\"F4\" = \"pan-viewport left\"\n",
    );
    let camera = l.f.state().camera();

    for key in [KEY_F1, KEY_F2, KEY_F3, KEY_F4] {
        tap(&mut l.f, key);
    }

    assert_eq!(l.f.state().camera(), camera);
    assert_eq!(
        keys(&mut l.f, l.locker).len(),
        8,
        "all four keys, both edges"
    );
}

#[test]
fn unbound_keys_and_text_reach_the_lock_surface() {
    let mut l = locked("[keybindings]\n\"XF86AudioMute\" = \"spawn-locked echo mute\"\n");

    tap(&mut l.f, KEY_Z);
    tap(&mut l.f, KEY_F10);

    assert_eq!(take_captured_spawns(), Vec::<String>::new());
    assert_eq!(
        keys(&mut l.f, l.locker),
        [
            (KEY_Z, PRESSED),
            (KEY_Z, RELEASED),
            (KEY_F10, PRESSED),
            (KEY_F10, RELEASED)
        ]
    );
}

#[test]
fn unlocked_spawn_locked_is_spawn_in_every_respect() {
    let mut l = unlocked(&format!(
        "{REPEATING}[keybindings]\n\"z\" = \"spawn-locked echo z\"\n"
    ));

    key_press(&mut l.f, KEY_Z);
    assert_eq!(take_captured_spawns(), ["echo z"]);
    repeat_tick(&mut l.f);
    assert_eq!(take_captured_spawns(), ["echo z"], "held, it repeats");

    key_release(&mut l.f, KEY_Z);
    repeat_tick(&mut l.f);
    assert_eq!(take_captured_spawns(), Vec::<String>::new());
    assert_eq!(
        keys(&mut l.f, l.window),
        [],
        "the focused client sees no key"
    );

    dispatch(Request::Action("spawn-locked echo ipc".into()), l.f.state()).unwrap();
    assert_eq!(take_captured_spawns(), ["echo ipc"]);
}

#[test]
fn a_spawn_locked_binding_with_a_modifier_needs_the_modifier_while_locked() {
    let mut l = locked("[keybindings]\n\"ctrl+z\" = \"spawn-locked echo z\"\n");

    tap(&mut l.f, KEY_Z);
    assert_eq!(take_captured_spawns(), Vec::<String>::new());
    assert_eq!(
        keys(&mut l.f, l.locker).len(),
        2,
        "bare z is the password's"
    );

    key_press(&mut l.f, KEY_LEFTCTRL);
    tap(&mut l.f, KEY_Z);
    assert_eq!(take_captured_spawns(), ["echo z"]);
}

#[test]
fn a_held_spawn_locked_key_runs_once_however_long_it_is_held() {
    let mut l = locked(&format!(
        "{REPEATING}[keybindings]\n\"XF86AudioMute\" = \"spawn-locked echo mute\"\n"
    ));

    key_press(&mut l.f, KEY_MUTE);
    for _ in 0..3 {
        repeat_tick(&mut l.f);
    }

    assert_eq!(take_captured_spawns(), ["echo mute"]);
}

#[test]
fn a_key_pressed_while_locked_and_released_after_the_unlock_leaves_no_stray_release() {
    let mut l = locked("[keybindings]\n\"XF86AudioMute\" = \"spawn-locked echo mute\"\n");
    key_press(&mut l.f, KEY_MUTE);

    l.f.client(l.locker).unlock_session();
    l.f.double_roundtrip(l.locker);
    l.f.roundtrip(l.window);
    l.f.client(l.window).drain_keyboard_events();
    key_release(&mut l.f, KEY_MUTE);

    assert_eq!(keys(&mut l.f, l.window), []);
}

#[test]
fn a_repeating_key_held_when_the_lock_engages_stops_repeating() {
    let mut l = unlocked(&format!(
        "{REPEATING}[keybindings]\n\"z\" = \"spawn echo z\"\n"
    ));
    key_press(&mut l.f, KEY_Z);
    assert_eq!(take_captured_spawns(), ["echo z"]);

    l.f.skip_baseline_check();
    let output = l.f.state().space.outputs().next().unwrap().clone();
    l.f.client(l.locker).lock_session();
    l.f.roundtrip(l.locker);
    confirm_lock(&mut l.f, l.locker, &output);
    repeat_tick(&mut l.f);
    repeat_tick(&mut l.f);

    assert_eq!(take_captured_spawns(), Vec::<String>::new());
}

#[test]
fn a_lock_requested_but_not_yet_confirmed_already_runs_the_key() {
    let mut l = unlocked("[keybindings]\n\"XF86AudioMute\" = \"spawn-locked echo mute\"\n");
    l.f.skip_baseline_check();
    l.f.client(l.locker).lock_session();
    l.f.roundtrip(l.locker);

    tap(&mut l.f, KEY_MUTE);

    assert_eq!(take_captured_spawns(), ["echo mute"]);
}

#[test]
fn a_spawn_locked_binding_on_a_latin_key_runs_under_a_non_latin_layout() {
    let mut l = locked(
        "[input.keyboard]\nlayout = \"ru,us\"\nlayout_independent = true\n[keybindings]\n\"z\" = \"spawn-locked echo z\"\n",
    );

    tap(&mut l.f, KEY_Z);

    assert_eq!(take_captured_spawns(), ["echo z"]);
    assert_eq!(keys(&mut l.f, l.locker), []);
}

#[test]
fn a_spawn_locked_binding_on_a_digit_that_needs_shift_runs() {
    let mut l = locked(
        "[input.keyboard]\nlayout = \"fr\"\n[keybindings]\n\"ctrl+1\" = \"spawn-locked echo 1\"\n",
    );

    key_press(&mut l.f, KEY_LEFTCTRL);
    tap(&mut l.f, KEY_1);

    assert_eq!(take_captured_spawns(), ["echo 1"]);
    assert_eq!(keys(&mut l.f, l.locker), [(KEY_LEFTCTRL, PRESSED)]);
}

const TWO_LAYOUTS: &str = "[input.keyboard]\nlayout = \"us,ru\"\n";

fn active_layout(f: &mut Fixture) -> u32 {
    let keyboard = f.state().seat.get_keyboard().unwrap();
    keyboard.with_xkb_state(f.state(), |ctx| ctx.xkb().lock().unwrap().active_layout().0)
}

#[test]
fn a_switch_layout_key_binding_switches_the_layout_on_the_lock_screen_unseen() {
    let mut l = locked(&format!(
        "{TWO_LAYOUTS}[keybindings]\n\"ctrl+space\" = \"switch-layout next\"\n"
    ));
    key_press(&mut l.f, KEY_LEFTCTRL);

    tap(&mut l.f, KEY_SPACE);

    assert_eq!(active_layout(&mut l.f), 1);
    assert_eq!(keys(&mut l.f, l.locker), [(KEY_LEFTCTRL, PRESSED)]);
}

#[test]
fn a_switch_layout_key_binding_by_index_goes_back_on_the_lock_screen() {
    let mut l = locked(&format!(
        "{TWO_LAYOUTS}[keybindings]\n\"ctrl+space\" = \"switch-layout next\"\n\"ctrl+f1\" = \"switch-layout 0\"\n"
    ));
    key_press(&mut l.f, KEY_LEFTCTRL);
    tap(&mut l.f, KEY_SPACE);
    assert_eq!(active_layout(&mut l.f), 1);

    tap(&mut l.f, KEY_F1);

    assert_eq!(active_layout(&mut l.f), 0);
}

#[test]
fn another_key_binding_stays_blocked_and_reaches_the_lock_surface_next_to_a_switch_layout_one() {
    let mut l = locked(&format!(
        "{TWO_LAYOUTS}[keybindings]\n\"ctrl+space\" = \"switch-layout next\"\n\"ctrl+z\" = \"pan-viewport left\"\n"
    ));
    assert_eq!(l.f.state().camera_target(), None);
    key_press(&mut l.f, KEY_LEFTCTRL);
    keys(&mut l.f, l.locker);

    tap(&mut l.f, KEY_Z);

    assert_eq!(
        l.f.state().camera_target(),
        None,
        "pan-viewport would have set a flight target"
    );
    assert_eq!(active_layout(&mut l.f), 0);
    assert_eq!(
        keys(&mut l.f, l.locker),
        [(KEY_Z, PRESSED), (KEY_Z, RELEASED)]
    );
}

#[test]
fn a_switch_layout_binding_on_a_latin_key_runs_under_a_non_latin_layout_on_the_lock_screen() {
    let mut l = locked(
        "[input.keyboard]\nlayout = \"ru,us\"\nlayout_independent = true\n[keybindings]\n\"ctrl+l\" = \"switch-layout next\"\n",
    );
    key_press(&mut l.f, KEY_LEFTCTRL);

    tap(&mut l.f, KEY_L);

    assert_eq!(active_layout(&mut l.f), 1);
}

/// The last modifiers the locker heard as `(depressed, locked & LOCK)`.
fn depressed_and_lock(f: &mut Fixture, id: ClientId) -> Option<(u32, u32)> {
    last_modifiers(f, id).map(|(depressed, locked)| (depressed, locked & LOCK))
}

#[test]
fn a_caps_lock_key_bound_to_switch_layout_keeps_the_lock_surface_on_the_lock_state() {
    let mut l = locked(&format!(
        "{TWO_LAYOUTS}[keybindings]\n\"Caps_Lock\" = \"switch-layout next\"\n"
    ));

    tap(&mut l.f, KEY_CAPSLOCK);
    assert_eq!(active_layout(&mut l.f), 1);
    assert_eq!(depressed_and_lock(&mut l.f, l.locker), Some((0, LOCK)));

    tap(&mut l.f, KEY_CAPSLOCK);
    assert_eq!(active_layout(&mut l.f), 0);
    assert_eq!(depressed_and_lock(&mut l.f, l.locker), Some((0, 0)));
    assert_eq!(keys(&mut l.f, l.locker), []);
}

#[test]
fn a_switch_that_changes_nothing_still_tells_the_lock_surface_of_the_caps_toggle() {
    let mut l = locked(&format!(
        "{TWO_LAYOUTS}[keybindings]\n\"Caps_Lock\" = \"switch-layout 0\"\n"
    ));

    tap(&mut l.f, KEY_CAPSLOCK);

    assert_eq!(active_layout(&mut l.f), 0);
    assert_eq!(depressed_and_lock(&mut l.f, l.locker), Some((0, LOCK)));
    assert_eq!(keys(&mut l.f, l.locker), []);
}

#[test]
fn a_caps_lock_key_bound_to_spawn_locked_tells_the_lock_surface_of_the_toggle() {
    let mut l = locked("[keybindings]\n\"Caps_Lock\" = \"spawn-locked echo caps\"\n");

    tap(&mut l.f, KEY_CAPSLOCK);

    assert_eq!(take_captured_spawns(), ["echo caps"]);
    assert_eq!(depressed_and_lock(&mut l.f, l.locker), Some((0, LOCK)));
    assert_eq!(keys(&mut l.f, l.locker), []);
}

#[test]
fn a_modifier_key_bound_to_switch_layout_leaves_nothing_held_on_the_lock_surface() {
    let mut l = locked(
        "[input.keyboard]\nlayout = \"de,us\"\n[keybindings]\n\"ISO_Level3_Shift\" = \"switch-layout next\"\n",
    );

    tap(&mut l.f, KEY_RIGHTALT);

    assert_eq!(active_layout(&mut l.f), 1);
    assert_eq!(depressed_and_lock(&mut l.f, l.locker), Some((0, 0)));
}

const TAP_AND_KEY: &str = "[input.keyboard]\nlayout = \"us,ru\"\n[keybindings]\n\"alt+shift\" = \"switch-layout next\"\n\"alt+shift+space\" = \"switch-layout next\"\n";

#[test]
fn a_switch_layout_key_binding_inside_a_switch_layout_tap_chord_switches_once() {
    for release in [
        [KEY_SPACE, KEY_LEFTSHIFT, KEY_LEFTALT],
        [KEY_SPACE, KEY_LEFTALT, KEY_LEFTSHIFT],
    ] {
        let mut l = locked(TAP_AND_KEY);
        key_press(&mut l.f, KEY_LEFTALT);
        key_press(&mut l.f, KEY_LEFTSHIFT);
        key_press(&mut l.f, KEY_SPACE);
        for key in release {
            key_release(&mut l.f, key);
        }

        assert_eq!(active_layout(&mut l.f), 1, "released in order {release:?}");
    }
}
