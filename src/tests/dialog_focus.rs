//! Which window gets the keyboard when a dialog opens or closes: the dialog
//! takes it only when its parent is the window the user is working in, and
//! gives it back to that window when it closes.

use driftwm::window_ext::WindowExt;
use smithay::utils::{Point, SERIAL_COUNTER};
use wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel;
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use super::client::{ClientId, LayerConfigureProps};
use super::layer_map_focus::layer_root;
use super::{
    Fixture, PositionOfI32, config, is_activated, keyboard_focus, map_window, server_surface,
    window_by_app_id,
};

const PARENT_SIZE: (u16, u16) = (400, 300);
const DIALOG_SIZE: (u16, u16) = (300, 200);

fn fixture() -> Fixture {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f
}

fn toplevel_of(
    f: &mut Fixture,
    id: ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
) -> XdgToplevel {
    f.client(id).window(surface).xdg_toplevel.clone()
}

/// Map a toplevel with `parent` set before its first commit.
fn map_child(
    f: &mut Fixture,
    id: ClientId,
    app_id: &str,
    parent: Option<&XdgToplevel>,
) -> wayland_client::protocol::wl_surface::WlSurface {
    let child = f.client(id).create_window();
    let surface = child.surface.clone();
    child.set_app_id(app_id);
    child.set_parent(parent);
    child.commit();
    f.roundtrip(id);
    let child = f.client(id).window(&surface);
    child.set_size(DIALOG_SIZE.0, DIALOG_SIZE.1);
    child.attach_new_buffer();
    child.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}

fn focus_window(f: &mut Fixture, app_id: &str) {
    let window = window_by_app_id(f, app_id).unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&window, serial);
}

/// A parent on one client and, mapped after it, a focused window of another.
fn parent_then_other(f: &mut Fixture) -> (ClientId, XdgToplevel) {
    let owner = f.add_client();
    let parent = map_window(f, owner, "parent", PARENT_SIZE);
    let parent_toplevel = toplevel_of(f, owner, &parent);
    let other = f.add_client();
    map_window(f, other, "other", PARENT_SIZE);
    (owner, parent_toplevel)
}

fn z_index(f: &mut Fixture, app_id: &str) -> usize {
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .stage
        .windows()
        .position(|w| w == &window)
        .unwrap()
}

#[test]
fn a_dialog_of_the_focused_window_takes_focus() {
    let mut f = fixture();
    let id = f.add_client();
    let parent = map_window(&mut f, id, "parent", PARENT_SIZE);
    let parent_toplevel = toplevel_of(&mut f, id, &parent);

    map_child(&mut f, id, "dialog", Some(&parent_toplevel));

    let dialog = window_by_app_id(&mut f, "dialog").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&dialog)));
    assert!(is_activated(&dialog));
    assert!(f.state().camera_target().is_some());
}

#[test]
fn a_dialog_of_an_unfocused_window_opens_unfocused_above_its_parent() {
    let mut f = fixture();
    let (owner, parent_toplevel) = parent_then_other(&mut f);
    let other = window_by_app_id(&mut f, "other").unwrap();
    let parent = window_by_app_id(&mut f, "parent").unwrap();
    f.state().with_output_state(|os| os.camera_target = None);

    map_child(&mut f, owner, "dialog", Some(&parent_toplevel));

    let dialog = window_by_app_id(&mut f, "dialog").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&other)));
    assert!(is_activated(&other));
    assert!(!is_activated(&dialog));
    assert!(f.state().camera_target().is_none());
    assert!(z_index(&mut f, "dialog") > z_index(&mut f, "parent"));
    let parent_at = f.state().stage.position_of_i32(&parent).unwrap();
    let want = (
        parent_at.x + (PARENT_SIZE.0 as i32 - DIALOG_SIZE.0 as i32) / 2,
        parent_at.y + (PARENT_SIZE.1 as i32 - DIALOG_SIZE.1 as i32) / 2,
    );
    let got = f.state().stage.position_of_i32(&dialog).unwrap();
    assert_eq!((got.x, got.y), want, "centred on its parent");
    assert!(!f.state().stage.focus_history().iter().any(|w| w == &dialog));
}

#[test]
fn a_dialog_opens_unfocused_when_nothing_is_focused() {
    let mut f = fixture();
    let id = f.add_client();
    let parent = map_window(&mut f, id, "parent", PARENT_SIZE);
    let parent_toplevel = toplevel_of(&mut f, id, &parent);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().clear_focus_to_empty_canvas(serial);
    f.state().with_output_state(|os| os.camera_target = None);

    map_child(&mut f, id, "dialog", Some(&parent_toplevel));

    let dialog = window_by_app_id(&mut f, "dialog").unwrap();
    assert_eq!(keyboard_focus(&mut f), None);
    assert!(!is_activated(&dialog));
    assert!(f.state().camera_target().is_none());
}

/// An exclusive launcher keeps the keyboard, but the window the user was in
/// stays the one the dialog is judged against.
#[test]
fn a_dialog_of_the_window_under_a_launcher_takes_focus_like_any_window() {
    fn open_over_launcher(parented: bool) -> (Option<String>, bool) {
        let mut f = fixture();
        let id = f.add_client();
        let parent = map_window(&mut f, id, "parent", PARENT_SIZE);
        let parent_toplevel = toplevel_of(&mut f, id, &parent);

        let layer =
            f.client(id)
                .create_layer(None, zwlr_layer_shell_v1::Layer::Overlay, "launcher");
        let ls = layer.surface.clone();
        layer.set_configure_props(LayerConfigureProps {
            size: Some((400, 300)),
            kb_interactivity: Some(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive),
            ..Default::default()
        });
        layer.commit();
        f.roundtrip(id);
        let layer = f.client(id).layer(&ls);
        layer.set_size(400, 300);
        layer.attach_new_buffer();
        layer.ack_last_and_commit();
        f.double_roundtrip(id);
        let launcher = layer_root(&mut f, "launcher");
        assert_eq!(keyboard_focus(&mut f), Some(launcher));

        map_child(&mut f, id, "child", parented.then_some(&parent_toplevel));
        let child = window_by_app_id(&mut f, "child").unwrap();
        let intent_is_child = f
            .state()
            .window_focus_surface()
            .is_some_and(|t| t.0 == server_surface(&child));
        let keyboard_on_launcher = keyboard_focus(&mut f) == Some(layer_root(&mut f, "launcher"));
        (
            keyboard_on_launcher.then(|| "launcher".to_string()),
            intent_is_child,
        )
    }

    assert_eq!(open_over_launcher(true), open_over_launcher(false));
    assert!(open_over_launcher(true).1, "the dialog is the focus intent");
}

#[test]
fn a_dialog_of_a_focused_dialog_takes_focus() {
    let mut f = fixture();
    let id = f.add_client();
    let parent = map_window(&mut f, id, "parent", PARENT_SIZE);
    let parent_toplevel = toplevel_of(&mut f, id, &parent);
    let first = map_child(&mut f, id, "first", Some(&parent_toplevel));
    let first_toplevel = toplevel_of(&mut f, id, &first);

    map_child(&mut f, id, "second", Some(&first_toplevel));

    let second = window_by_app_id(&mut f, "second").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&second)));
}

#[test]
fn only_the_direct_parent_counts_for_a_dialog_of_a_dialog() {
    let mut f = fixture();
    let (owner, parent_toplevel) = parent_then_other(&mut f);
    let first = map_child(&mut f, owner, "first", Some(&parent_toplevel));
    let first_toplevel = toplevel_of(&mut f, owner, &first);
    focus_window(&mut f, "parent");
    let parent = window_by_app_id(&mut f, "parent").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&parent)));

    map_child(&mut f, owner, "second", Some(&first_toplevel));

    let second = window_by_app_id(&mut f, "second").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&parent)));
    assert!(!is_activated(&second));
}

const NOFOCUS: &str = r#"
[[window_rules]]
app_id = "nofocus"
focus_on_open = false
"#;

#[test]
fn focus_on_open_false_keeps_an_ordinary_window_unfocused() {
    let mut f = Fixture::with_config(config(NOFOCUS));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "first", PARENT_SIZE);
    let first = window_by_app_id(&mut f, "first").unwrap();

    map_window(&mut f, id, "nofocus", PARENT_SIZE);

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&first)));
}

#[test]
fn focus_on_open_false_wins_over_a_focused_parent() {
    let mut f = Fixture::with_config(config(NOFOCUS));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let parent = map_window(&mut f, id, "parent", PARENT_SIZE);
    let parent_toplevel = toplevel_of(&mut f, id, &parent);
    let parent = window_by_app_id(&mut f, "parent").unwrap();

    map_child(&mut f, id, "nofocus", Some(&parent_toplevel));

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&parent)));
}

#[test]
fn a_window_whose_parent_is_gone_takes_focus() {
    let mut f = fixture();
    let (owner, parent_toplevel) = parent_then_other(&mut f);
    let child = f.client(owner).create_window();
    let child_surface = child.surface.clone();
    child.set_app_id("orphan");
    child.set_parent(Some(&parent_toplevel));
    child.commit();
    f.roundtrip(owner);
    let parent_surface = f.client(owner).state.windows[0].surface.clone();
    f.client(owner).window(&parent_surface).destroy();
    f.double_roundtrip(owner);

    let child = f.client(owner).window(&child_surface);
    child.set_size(DIALOG_SIZE.0, DIALOG_SIZE.1);
    child.attach_new_buffer();
    child.ack_last_and_commit();
    f.double_roundtrip(owner);

    let orphan = window_by_app_id(&mut f, "orphan").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&orphan)));
}

#[test]
fn an_ordinary_window_takes_focus() {
    let mut f = fixture();
    let id = f.add_client();
    map_window(&mut f, id, "first", PARENT_SIZE);
    map_window(&mut f, id, "second", PARENT_SIZE);

    let second = window_by_app_id(&mut f, "second").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&second)));
    assert!(is_activated(&second));
}

#[test]
fn an_unfocused_dialog_can_be_focused_afterwards() {
    let mut f = fixture();
    let (owner, parent_toplevel) = parent_then_other(&mut f);
    map_child(&mut f, owner, "dialog", Some(&parent_toplevel));
    let dialog = window_by_app_id(&mut f, "dialog").unwrap();
    let other = window_by_app_id(&mut f, "other").unwrap();

    focus_window(&mut f, "dialog");

    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&dialog)));
    assert!(is_activated(&dialog));
    assert!(!is_activated(&other));
    assert!(f.state().stage.focus_history().iter().any(|w| w == &dialog));
}

/// A dialog of `parent`; the modal hint is sent before the first commit when
/// `hint_first`, else once it has mapped.
fn map_modal_child(
    f: &mut Fixture,
    id: ClientId,
    app_id: &str,
    parent: &XdgToplevel,
    hint_first: bool,
) -> wayland_client::protocol::wl_surface::WlSurface {
    if !hint_first {
        let surface = map_child(f, id, app_id, Some(parent));
        let toplevel = toplevel_of(f, id, &surface);
        f.client(id).get_dialog(&toplevel).set_modal();
        f.roundtrip(id);
        f.double_roundtrip(id);
        return surface;
    }
    let child = f.client(id).create_window();
    let surface = child.surface.clone();
    let toplevel = child.xdg_toplevel.clone();
    child.set_app_id(app_id);
    child.set_parent(Some(parent));
    f.client(id).get_dialog(&toplevel).set_modal();
    f.client(id).window(&surface).commit();
    f.roundtrip(id);
    let child = f.client(id).window(&surface);
    child.set_size(DIALOG_SIZE.0, DIALOG_SIZE.1);
    child.attach_new_buffer();
    child.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}

type Observed = (Option<String>, Vec<String>, Option<(f64, f64)>, bool);

/// Everything a dialog's map decides, with the parent focused and out of view.
/// A modal dialog never enters the focus history, so the dialog is left out of
/// it for both kinds.
fn open_dialog_of_focused_parent_out_of_view(modal: bool) -> Observed {
    let mut f = fixture();
    let id = f.add_client();
    let parent = map_window(&mut f, id, "parent", PARENT_SIZE);
    let parent_toplevel = toplevel_of(&mut f, id, &parent);
    f.state().with_output_state(|os| {
        os.camera = Point::from((6000.0, 0.0));
        os.camera_target = None;
    });

    if modal {
        map_modal_child(&mut f, id, "dialog", &parent_toplevel, true);
    } else {
        map_child(&mut f, id, "dialog", Some(&parent_toplevel));
    }

    let dialog = window_by_app_id(&mut f, "dialog").unwrap();
    let focused = f.state().focused_window().and_then(|w| w.app_id_or_class());
    let history = f
        .state()
        .stage
        .focus_history()
        .iter()
        .filter_map(|w| w.client()?.app_id_or_class())
        .filter(|app_id| app_id != "dialog")
        .collect();
    let target = f.state().camera_target().map(|p| (p.x, p.y));
    (focused, history, target, is_activated(&dialog))
}

#[test]
fn a_dialog_marked_modal_before_it_maps_opens_like_a_plain_dialog_of_the_focused_parent() {
    let plain = open_dialog_of_focused_parent_out_of_view(false);
    assert_eq!(plain.0.as_deref(), Some("dialog"), "precondition");
    assert!(plain.2.is_some(), "precondition: the map flies the camera");

    assert_eq!(open_dialog_of_focused_parent_out_of_view(true), plain);
}

fn modal_dialog_beside_a_focused_sibling(hint_first: bool) {
    let mut f = fixture();
    let id = f.add_client();
    let a = map_window(&mut f, id, "a", PARENT_SIZE);
    let a_toplevel = toplevel_of(&mut f, id, &a);
    map_window(&mut f, id, "b", PARENT_SIZE);
    let b = window_by_app_id(&mut f, "b").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&b)));

    map_modal_child(&mut f, id, "dialog", &a_toplevel, hint_first);

    let dialog = window_by_app_id(&mut f, "dialog").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&b)));
    assert!(is_activated(&b));
    assert!(!is_activated(&dialog));
}

#[test]
fn a_modal_dialog_of_another_window_of_the_app_leaves_the_focus_where_it_is() {
    modal_dialog_beside_a_focused_sibling(true);
}

#[test]
fn a_dialog_that_turns_modal_after_it_mapped_leaves_the_focus_on_a_sibling_of_its_parent() {
    modal_dialog_beside_a_focused_sibling(false);
}

#[test]
fn a_dialog_that_turns_modal_while_its_parent_is_focused_takes_the_focus() {
    let mut f = fixture();
    let (owner, parent_toplevel) = parent_then_other(&mut f);
    let dialog_surface = map_child(&mut f, owner, "dialog", Some(&parent_toplevel));
    focus_window(&mut f, "parent");
    let parent = window_by_app_id(&mut f, "parent").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&parent)));

    let toplevel = toplevel_of(&mut f, owner, &dialog_surface);
    f.client(owner).get_dialog(&toplevel).set_modal();
    f.roundtrip(owner);
    f.double_roundtrip(owner);

    let dialog = window_by_app_id(&mut f, "dialog").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&dialog)));
}

fn close(f: &mut Fixture, id: ClientId, surface: &wayland_client::protocol::wl_surface::WlSurface) {
    f.client(id).window(surface).destroy();
    f.double_roundtrip(id);
}

/// Typing would otherwise go to the closed dialog.
#[test]
fn closing_a_modal_dialog_gives_the_keyboard_back_to_its_window() {
    let mut f = fixture();
    let id = f.add_client();
    let parent = map_window(&mut f, id, "parent", PARENT_SIZE);
    let parent_toplevel = toplevel_of(&mut f, id, &parent);
    let dialog = map_modal_child(&mut f, id, "dialog", &parent_toplevel, true);

    close(&mut f, id, &dialog);

    let parent = window_by_app_id(&mut f, "parent").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&parent)));
}

#[test]
fn closing_a_modal_dialog_with_a_modal_dialog_of_its_own_leaves_the_keyboard_on_that() {
    let mut f = fixture();
    let id = f.add_client();
    let parent = map_window(&mut f, id, "parent", PARENT_SIZE);
    let parent_toplevel = toplevel_of(&mut f, id, &parent);
    let first = map_modal_child(&mut f, id, "first", &parent_toplevel, true);
    let first_toplevel = toplevel_of(&mut f, id, &first);
    map_modal_child(&mut f, id, "second", &first_toplevel, true);

    close(&mut f, id, &first);

    let second = window_by_app_id(&mut f, "second").unwrap();
    assert_eq!(keyboard_focus(&mut f), Some(server_surface(&second)));
}
