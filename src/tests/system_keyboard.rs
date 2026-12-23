//! The system's keyboard layout for a config that names none: what clients get
//! at start-up, what reloads keep, and the tap a modifier-pair layout switch
//! from the system becomes.

use smithay::input::keyboard::xkb;
use smithay::utils::SERIAL_COUNTER;

use driftwm::config::{BTN_LEFT, KeyboardLayout};

use super::client::{ClientId, KeyboardEvent};
use super::input_backend::{FakeDevice, key_press, key_release, press, release};
use super::session_lock::confirm_lock;
use super::virtual_keyboard::compile_keymap;
use super::{Fixture, config, map_window, window_by_app_id};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response};
use crate::state::{ErrorSource, capture_spawns, take_captured_spawns};

/// evdev codes, the space `key_press` reports in.
const KEY_LEFTALT: u32 = 56;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_LEFTCTRL: u32 = 29;
const KEY_TAB: u32 = 15;

const SWITCHES_ON_ALT_SHIFT: (&str, &str) = ("us,ru", "grp:alt_shift_toggle");

fn system((layout, options): (&str, &str)) -> KeyboardLayout {
    KeyboardLayout {
        layout: layout.into(),
        variant: String::new(),
        options: (!options.is_empty()).then(|| options.into()),
        model: String::new(),
    }
}

/// A focused window under `toml` and the system's `layout`, its client's
/// keyboard events drained.
fn focused(toml: &str, layout: (&str, &str)) -> (Fixture, ClientId) {
    let mut f = Fixture::with_system_keyboard(config(toml), system(layout));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "term", (400, 300));
    f.client(id).drain_keyboard_events();
    (f, id)
}

fn keymap_text(layout: &str) -> String {
    compile_keymap(layout).get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
}

/// The keymaps `id` received since its events were last drained.
fn keymaps(f: &mut Fixture, id: ClientId) -> Vec<String> {
    f.roundtrip(id);
    f.client(id)
        .drain_keyboard_events()
        .into_iter()
        .filter_map(|e| match e {
            KeyboardEvent::Keymap(text) => Some(text),
            _ => None,
        })
        .collect()
}

fn active_layout(f: &mut Fixture) -> u32 {
    let keyboard = f.state().seat.get_keyboard().unwrap();
    keyboard.with_xkb_state(f.state(), |ctx| ctx.xkb().lock().unwrap().active_layout().0)
}

/// What `msg layout` prints.
fn layout_name(f: &mut Fixture) -> String {
    match dispatch(Request::Layout { short: false }, f.state()) {
        Ok(Response::Layout(name)) => name,
        other => panic!("expected a Layout reply, got {other:?}"),
    }
}

fn tap_alt_shift(f: &mut Fixture) {
    key_press(f, KEY_LEFTALT);
    key_press(f, KEY_LEFTSHIFT);
    key_release(f, KEY_LEFTSHIFT);
    key_release(f, KEY_LEFTALT);
}

/// `focused`, then locked by a second client whose lock surface holds the
/// keyboard.
fn locked(toml: &str, layout: (&str, &str)) -> Fixture {
    let (mut f, _) = focused(toml, layout);
    f.skip_baseline_check();
    let output = f.state().space.outputs().next().unwrap().clone();
    let locker = f.add_client();
    f.client(locker).lock_session();
    f.roundtrip(locker);
    confirm_lock(&mut f, locker, &output);
    f
}

/// Reloads `toml`, then drops the mode change the reload queues for the
/// headless output, which nothing here applies and the leak check counts.
fn reload(f: &mut Fixture, toml: &str) {
    f.state().reload_config_from_contents(toml);
    f.state().pending_mode_changes.clear();
}

#[test]
fn a_client_gets_the_systems_layout_when_the_config_names_none() {
    let mut f = Fixture::with_system_keyboard(config(""), system(("de", "")));
    let id = f.add_client();
    // The keyboard binds off the seat global, which shows up after the first
    // roundtrip; the second sees the keymap that bind brings.
    f.double_roundtrip(id);

    assert_eq!(keymaps(&mut f, id), [keymap_text("de")]);
    assert_eq!(crate::ipc::active_layout_short(f.state()), "de");
}

#[test]
fn the_layouts_name_is_reported_before_the_first_key() {
    for (toml, layout, name) in [
        ("", "us", "English (US)"),
        ("", "de", "German"),
        ("[input.keyboard]\nlayout = \"ru,us\"\n", "de", "Russian"),
        ("", "nosuchlayout", "English (US)"),
    ] {
        let mut f = Fixture::with_system_keyboard(config(toml), system((layout, "")));
        assert_eq!(layout_name(&mut f), name, "{toml:?} over {layout}");
    }
}

#[test]
fn the_reported_name_follows_a_reload_with_no_key_pressed() {
    let (mut f, _) = focused("", ("de", ""));

    for (toml, name) in [
        ("[input.keyboard]\nlayout = \"fr\"\n", "French"),
        ("[input.keyboard]\nlayout = \"nosuchlayout\"\n", "French"),
        ("", "German"),
    ] {
        reload(&mut f, toml);
        assert_eq!(layout_name(&mut f), name, "{toml:?}");
    }
}

#[test]
fn a_tap_of_alt_shift_moves_one_layout_on_and_alt_shift_tab_still_cycles() {
    let (mut f, id) = focused("", SWITCHES_ON_ALT_SHIFT);
    map_window(&mut f, id, "other", (400, 300));

    tap_alt_shift(&mut f);
    assert_eq!(active_layout(&mut f), 1);
    assert_eq!(crate::ipc::active_layout_short(f.state()), "ru");

    key_press(&mut f, KEY_LEFTALT);
    key_press(&mut f, KEY_LEFTSHIFT);
    key_press(&mut f, KEY_TAB);
    assert!(
        f.state().stage.cycle_state().is_some(),
        "alt+shift+tab cycles windows"
    );
    key_release(&mut f, KEY_TAB);
    key_release(&mut f, KEY_LEFTSHIFT);
    key_release(&mut f, KEY_LEFTALT);
    assert_eq!(
        active_layout(&mut f),
        1,
        "the chord with tab switched nothing"
    );
}

#[test]
fn a_tap_of_alt_shift_switches_the_layout_on_the_lock_screen() {
    let mut f = locked("", SWITCHES_ON_ALT_SHIFT);

    tap_alt_shift(&mut f);

    assert_eq!(active_layout(&mut f), 1);
}

#[test]
fn on_the_lock_screen_a_click_inside_the_chord_cancels_the_tap() {
    let mut f = locked("", SWITCHES_ON_ALT_SHIFT);
    let mouse = FakeDevice::mouse();

    key_press(&mut f, KEY_LEFTALT);
    key_press(&mut f, KEY_LEFTSHIFT);
    press(&mut f, &mouse, BTN_LEFT);
    release(&mut f, &mouse, BTN_LEFT);
    key_release(&mut f, KEY_LEFTSHIFT);
    key_release(&mut f, KEY_LEFTALT);
    assert_eq!(active_layout(&mut f), 0);

    tap_alt_shift(&mut f);
    assert_eq!(active_layout(&mut f), 1, "a plain tap still switches");
}

#[test]
fn on_the_lock_screen_a_tap_bound_to_anything_else_does_nothing() {
    let _capture = capture_spawns();
    let mut f = locked(
        "[keybindings]\n\"ctrl+shift\" = \"spawn-locked echo tap\"\n",
        SWITCHES_ON_ALT_SHIFT,
    );

    key_press(&mut f, KEY_LEFTCTRL);
    key_press(&mut f, KEY_LEFTSHIFT);
    key_release(&mut f, KEY_LEFTSHIFT);
    key_release(&mut f, KEY_LEFTCTRL);
    tap_alt_shift(&mut f);

    assert_eq!(take_captured_spawns(), Vec::<String>::new());
    assert_eq!(active_layout(&mut f), 1, "taps are seen while locked");
}

#[test]
fn the_tap_from_the_system_is_listed_with_the_bindings() {
    let mut f = Fixture::with_system_keyboard(config(""), system(SWITCHES_ON_ALT_SHIFT));

    let Ok(Response::Bindings(info)) = dispatch(Request::Bindings, f.state()) else {
        panic!("expected a Bindings reply");
    };

    assert!(
        info.taps
            .iter()
            .any(|b| b.trigger == "alt+shift" && b.action == "switch-layout next"),
        "{:?}",
        info.taps
    );
}

#[test]
fn a_reload_of_something_else_sends_no_keymap_and_shows_no_keyboard_error() {
    let (mut f, id) = focused("", SWITCHES_ON_ALT_SHIFT);

    reload(&mut f, "[navigation]\ndrift = 0.25\n");

    assert_eq!(keymaps(&mut f, id), Vec::<String>::new());
    assert!(!f.state().errors.contains_key(&ErrorSource::Keyboard));
    tap_alt_shift(&mut f);
    assert_eq!(active_layout(&mut f), 1, "the tap outlives the reload");
}

#[test]
fn a_reload_that_adds_a_layout_uses_it_and_one_that_removes_it_returns_to_the_systems() {
    let (mut f, id) = focused("", ("de", ""));

    reload(&mut f, "[input.keyboard]\nlayout = \"fr\"\n");
    assert_eq!(keymaps(&mut f, id), [keymap_text("fr")]);

    reload(&mut f, "");
    assert_eq!(keymaps(&mut f, id), [keymap_text("de")]);
}

#[test]
fn a_rejected_system_layout_falls_back_to_us_and_says_so_again_after_a_reload() {
    let (mut f, _) = focused("", ("nosuchlayout", ""));
    let said = f.state().errors.get(&ErrorSource::Keyboard).cloned();

    assert_eq!(
        said.as_deref(),
        Some(
            "keyboard: the system's keyboard layout is not valid, using us; \
             [input.keyboard] layout in the config replaces it"
        )
    );
    assert_eq!(crate::ipc::active_layout_short(f.state()), "us");

    reload(&mut f, "[navigation]\ndrift = 0.25\n");
    assert_eq!(f.state().errors.get(&ErrorSource::Keyboard), said.as_ref());
}

#[test]
fn a_rejected_system_layout_leaves_no_tap_from_its_switch_option() {
    let mut f = Fixture::with_system_keyboard(
        config(""),
        system(("nosuchlayout,ru", "grp:alt_shift_toggle")),
    );

    let Ok(Response::Bindings(info)) = dispatch(Request::Bindings, f.state()) else {
        panic!("expected a Bindings reply");
    };

    assert!(info.taps.is_empty(), "{:?}", info.taps);
    assert_eq!(
        f.state()
            .errors
            .get(&ErrorSource::Keyboard)
            .map(String::as_str),
        Some(
            "keyboard: the system's keyboard layout is not valid, using us; \
             [input.keyboard] layout in the config replaces it"
        )
    );
}

/// The taps `msg bindings` lists, as `(trigger, action)`.
fn listed_taps(f: &mut Fixture) -> Vec<(String, String)> {
    let Ok(Response::Bindings(info)) = dispatch(Request::Bindings, f.state()) else {
        panic!("expected a Bindings reply");
    };
    info.taps
        .into_iter()
        .map(|binding| (binding.trigger, binding.action))
        .collect()
}

const NOTHING_SWITCHES: (&str, &str) = ("us,ru", "");

#[test]
fn several_system_layouts_that_nothing_switches_switch_on_a_tap_of_alt_shift() {
    let (mut f, _) = focused("", NOTHING_SWITCHES);

    assert_eq!(
        listed_taps(&mut f),
        [("alt+shift".to_owned(), "switch-layout next".to_owned())]
    );
    tap_alt_shift(&mut f);
    assert_eq!(active_layout(&mut f), 1);
    assert!(!f.state().errors.contains_key(&ErrorSource::Keyboard));
}

#[test]
fn with_alt_shift_named_and_no_switch_the_error_bar_says_so_until_a_reload_binds_one() {
    const UNBOUND: &str = "[keybindings]\n\"alt+shift\" = \"none\"\n";
    let (mut f, _) = focused(UNBOUND, NOTHING_SWITCHES);

    assert_eq!(listed_taps(&mut f), []);
    assert_eq!(
        f.state()
            .errors
            .get(&ErrorSource::Keyboard)
            .map(String::as_str),
        Some(
            "keyboard: the system's layouts have no key to switch them; \
             bind switch-layout in [keybindings] or set layout in [input.keyboard]"
        )
    );
    reload(&mut f, &format!("{UNBOUND}[navigation]\ndrift = 0.25\n"));
    assert!(f.state().errors.contains_key(&ErrorSource::Keyboard));

    reload(
        &mut f,
        &format!("{UNBOUND}\"ctrl+shift\" = \"switch-layout next\"\n"),
    );
    assert!(!f.state().errors.contains_key(&ErrorSource::Keyboard));

    reload(&mut f, UNBOUND);
    assert!(f.state().errors.contains_key(&ErrorSource::Keyboard));
    reload(
        &mut f,
        &format!("{UNBOUND}[input.keyboard]\nlayout = \"us,ru\"\n"),
    );
    assert!(!f.state().errors.contains_key(&ErrorSource::Keyboard));
}

#[test]
fn a_rejected_system_list_that_nothing_switches_gets_no_tap() {
    let mut f = Fixture::with_system_keyboard(config(""), system(("nosuchlayout,ru", "")));
    assert_eq!(listed_taps(&mut f), []);

    reload(&mut f, "[navigation]\ndrift = 0.25\n");
    assert_eq!(listed_taps(&mut f), []);
    assert_eq!(f.state().config.keyboard_layout.layout, "us");
}

#[test]
fn a_reload_that_adds_an_invalid_layout_keeps_the_systems_layout_and_its_tap() {
    let (mut f, _) = focused("", SWITCHES_ON_ALT_SHIFT);

    reload(&mut f, "[input.keyboard]\nlayout = \"nosuchlayout\"\n");

    assert!(f.state().errors.contains_key(&ErrorSource::Keyboard));
    assert_eq!(f.state().config.keyboard_layout.layout, "us,ru");
    tap_alt_shift(&mut f);
    assert_eq!(active_layout(&mut f), 1);
}

/// A layout xkb rejects, at start-up and on every reload.
const REJECTED_LAYOUT: &str = "[input.keyboard]\nlayout = \"nosuchlayout\"\n";

const TAP_SPAWNS: &str = "[keybindings]\n\"ctrl+shift\" = \"spawn echo tap\"\n";

fn tap_ctrl_shift(f: &mut Fixture) {
    key_press(f, KEY_LEFTCTRL);
    key_press(f, KEY_LEFTSHIFT);
    key_release(f, KEY_LEFTSHIFT);
    key_release(f, KEY_LEFTCTRL);
}

#[test]
fn a_tap_added_by_a_reload_whose_layout_is_rejected_runs() {
    let _capture = capture_spawns();
    let (mut f, _) = focused(REJECTED_LAYOUT, ("de", ""));

    reload(&mut f, &format!("{REJECTED_LAYOUT}{TAP_SPAWNS}"));
    tap_ctrl_shift(&mut f);

    assert!(f.state().errors.contains_key(&ErrorSource::Keyboard));
    assert_eq!(take_captured_spawns(), ["echo tap"]);
}

#[test]
fn a_tap_removed_by_a_reload_whose_layout_is_rejected_is_gone() {
    let _capture = capture_spawns();
    let (mut f, _) = focused(&format!("{REJECTED_LAYOUT}{TAP_SPAWNS}"), ("de", ""));

    reload(&mut f, REJECTED_LAYOUT);
    tap_ctrl_shift(&mut f);

    assert_eq!(take_captured_spawns(), Vec::<String>::new());
}

#[test]
fn a_reload_whose_layout_is_rejected_and_that_sets_the_systems_chord_to_none_drops_its_tap() {
    let (mut f, _) = focused("", SWITCHES_ON_ALT_SHIFT);

    reload(
        &mut f,
        &format!("{REJECTED_LAYOUT}[keybindings]\n\"alt+shift\" = \"none\"\n"),
    );
    tap_alt_shift(&mut f);

    assert_eq!(f.state().config.keyboard_layout.layout, "us,ru");
    assert_eq!(active_layout(&mut f), 0);
}

#[test]
fn after_rejected_reloads_the_systems_tap_follows_the_last_config_alone() {
    let (mut f, _) = focused("", SWITCHES_ON_ALT_SHIFT);
    let alt_shift = [("alt+shift".to_owned(), "switch-layout next".to_owned())];

    reload(&mut f, REJECTED_LAYOUT);
    assert_eq!(listed_taps(&mut f), alt_shift);
    reload(
        &mut f,
        &format!("{REJECTED_LAYOUT}[keybindings]\n\"alt+shift\" = \"none\"\n"),
    );
    assert_eq!(listed_taps(&mut f), []);
    reload(&mut f, REJECTED_LAYOUT);

    assert_eq!(listed_taps(&mut f), alt_shift);
    tap_alt_shift(&mut f);
    assert_eq!(active_layout(&mut f), 1);
}

#[test]
fn with_us_in_place_of_a_rejected_system_layout_a_rejected_reload_gives_no_systems_tap() {
    let mut f = Fixture::with_system_keyboard(
        config(""),
        system(("nosuchlayout,ru", "grp:alt_shift_toggle")),
    );

    reload(&mut f, REJECTED_LAYOUT);

    assert_eq!(f.state().config.keyboard_layout.layout, "us");
    assert_eq!(listed_taps(&mut f), []);
}

/// What a client is sent for `layout` with `options`.
fn keymap_text_with(layout: &str, options: &str) -> String {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    xkb::Keymap::new_from_names(
        &context,
        "",
        "",
        layout,
        "",
        Some(options.to_owned()),
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("compile a keymap")
    .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
}

fn focus(f: &mut Fixture, app_id: &str) {
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .raise_and_focus(&window, SERIAL_COUNTER.next_serial());
}

#[test]
fn other_system_options_reach_the_keymap_and_a_pair_switch_does_not() {
    let mut f = Fixture::with_system_keyboard(
        config(""),
        system((
            "us,ru",
            "grp:win_space_toggle,grp:alt_shift_toggle,caps:escape",
        )),
    );
    let id = f.add_client();
    f.double_roundtrip(id);

    assert_eq!(
        keymaps(&mut f, id),
        [keymap_text_with(
            "us,ru",
            "grp:win_space_toggle,caps:escape"
        )]
    );
}

#[test]
fn a_reload_that_names_the_systems_chord_takes_its_tap_away_and_one_that_drops_it_brings_it_back() {
    for binding in [
        "\"alt+shift\" = \"pan-viewport left\"",
        "\"alt+shift\" = \"none\"",
    ] {
        let (mut f, _) = focused("", SWITCHES_ON_ALT_SHIFT);

        reload(&mut f, &format!("[keybindings]\n{binding}\n"));
        tap_alt_shift(&mut f);
        assert_eq!(active_layout(&mut f), 0, "{binding}");

        reload(&mut f, "");
        tap_alt_shift(&mut f);
        assert_eq!(active_layout(&mut f), 1, "{binding}");
    }
}

#[test]
fn a_window_keeps_the_layout_a_tap_gave_it() {
    let (mut f, id) = focused(
        "[input.keyboard]\nremember_layout_per_window = true\n",
        SWITCHES_ON_ALT_SHIFT,
    );
    map_window(&mut f, id, "other", (400, 300));
    focus(&mut f, "term");

    tap_alt_shift(&mut f);
    assert_eq!(active_layout(&mut f), 1);

    focus(&mut f, "other");
    assert_eq!(active_layout(&mut f), 0, "the other window never switched");

    focus(&mut f, "term");
    assert_eq!(active_layout(&mut f), 1);
}

#[test]
fn a_chord_held_into_the_lock_does_not_switch_and_the_tap_works_again_after_the_unlock() {
    let (mut f, _) = focused("", SWITCHES_ON_ALT_SHIFT);
    f.skip_baseline_check();
    let output = f.state().space.outputs().next().unwrap().clone();
    let locker = f.add_client();

    key_press(&mut f, KEY_LEFTALT);
    key_press(&mut f, KEY_LEFTSHIFT);
    f.client(locker).lock_session();
    f.roundtrip(locker);
    confirm_lock(&mut f, locker, &output);
    key_release(&mut f, KEY_LEFTSHIFT);
    key_release(&mut f, KEY_LEFTALT);
    assert_eq!(active_layout(&mut f), 0);

    f.client(locker).unlock_session();
    f.double_roundtrip(locker);
    tap_alt_shift(&mut f);
    assert_eq!(active_layout(&mut f), 1);
}
