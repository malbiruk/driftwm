//! A taskbar learns which outputs a window is on from the `output_enter` of its
//! foreign-toplevel handle, sent for the client's own `wl_output`. An output
//! that comes (back) later is a new `wl_output`, so the enter follows its bind.

use std::collections::HashSet;

use wayland_client::protocol::wl_output::WlOutput;

use super::client::ClientId;
use super::foreign_toplevel_client::HandleEvent::{self, Done, Enter, Leave};
use super::foreign_toplevel_client::Taskbar;
use super::output_management::set_enabled;
use super::*;

fn refresh(f: &mut Fixture) {
    crate::render::refresh_foreign_toplevels(f.state());
}

/// A client with its outputs bound, then the manager, settled.
fn taskbar_client(f: &mut Fixture) -> (ClientId, Taskbar) {
    let id = f.add_client();
    let taskbar = f.client(id).bind_taskbar_globals();
    f.double_roundtrip(id);
    f.client(id).bind_taskbar_outputs(&taskbar);
    f.double_roundtrip(id);
    f.client(id).bind_taskbar_manager(&taskbar);
    f.double_roundtrip(id);
    (id, taskbar)
}

fn map_and_list(f: &mut Fixture, id: ClientId, app_ids: &[&str]) {
    for app_id in app_ids {
        map_window(f, id, app_id, (400, 300));
    }
    refresh(f);
    f.double_roundtrip(id);
}

fn wl_outputs(taskbar: &Taskbar, name: &str) -> Vec<WlOutput> {
    taskbar.lock().unwrap().wl_outputs(name)
}

fn events_of(taskbar: &Taskbar, app_id: &str) -> Vec<HandleEvent> {
    taskbar.lock().unwrap().events_of(app_id)
}

#[test]
fn a_window_enters_an_output_connected_after_its_handle_was_made() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    let (id, taskbar) = taskbar_client(&mut f);
    map_and_list(&mut f, id, &["a"]);
    let seen = events_of(&taskbar, "a").len();

    f.add_output(1, (1920, 1080));
    f.double_roundtrip(id);

    let new = wl_outputs(&taskbar, "HEADLESS-1");
    assert_eq!(new.len(), 1);
    assert_eq!(
        events_of(&taskbar, "a")[seen..],
        [Enter(new[0].clone()), Done]
    );
}

#[test]
fn a_window_enters_an_output_turned_off_and_on_but_not_the_one_it_left() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    let (id, taskbar) = taskbar_client(&mut f);
    map_and_list(&mut f, id, &["a"]);
    let seen = events_of(&taskbar, "a").len();

    set_enabled(&mut f, "HEADLESS-1", false);
    f.double_roundtrip(id);
    set_enabled(&mut f, "HEADLESS-1", true);
    f.double_roundtrip(id);

    let [old, new] = wl_outputs(&taskbar, "HEADLESS-1")
        .try_into()
        .expect("the retired and the new wl_output");
    assert_eq!(
        events_of(&taskbar, "a")[seen..],
        [Leave(old), Done, Enter(new.clone()), Done]
    );

    let seen = events_of(&taskbar, "a").len();
    set_enabled(&mut f, "HEADLESS-1", false);
    f.double_roundtrip(id);
    assert_eq!(events_of(&taskbar, "a")[seen..], [Leave(new), Done]);
    set_enabled(&mut f, "HEADLESS-1", true);
}

#[test]
fn a_client_binding_its_outputs_before_the_manager_hears_one_enter_per_output() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_and_list(&mut f, id, &["a", "b"]);
    let taskbar = f.client(id).bind_taskbar_globals();
    f.double_roundtrip(id);
    f.client(id).bind_taskbar_outputs(&taskbar);
    f.double_roundtrip(id);
    f.client(id).bind_taskbar_manager(&taskbar);
    f.double_roundtrip(id);

    let outputs = [
        wl_outputs(&taskbar, "HEADLESS-0")[0].clone(),
        wl_outputs(&taskbar, "HEADLESS-1")[0].clone(),
    ];
    for app_id in ["a", "b"] {
        let events = events_of(&taskbar, app_id);
        assert_eq!(events.len(), 3, "{app_id}: {events:?}");
        assert_eq!(events[2], Done);
        assert!(outputs.iter().all(|o| events.contains(&Enter(o.clone()))));
    }

    refresh(&mut f);
    f.double_roundtrip(id);
    assert_eq!(events_of(&taskbar, "a").len(), 3, "nothing more arrives");
}

#[test]
fn a_client_binding_the_manager_before_its_outputs_hears_one_enter_per_output() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_and_list(&mut f, id, &["a"]);
    let taskbar = f.client(id).bind_taskbar_globals();
    f.double_roundtrip(id);
    f.client(id).bind_taskbar_manager(&taskbar);
    f.double_roundtrip(id);
    f.client(id).bind_taskbar_outputs(&taskbar);
    f.double_roundtrip(id);

    let outputs = [
        wl_outputs(&taskbar, "HEADLESS-0")[0].clone(),
        wl_outputs(&taskbar, "HEADLESS-1")[0].clone(),
    ];
    let enters: Vec<_> = events_of(&taskbar, "a")
        .into_iter()
        .filter(|e| matches!(e, Enter(_)))
        .collect();
    assert_eq!(enters, outputs.map(Enter));
}

#[test]
fn a_client_binding_the_global_of_an_output_that_went_off_hears_no_enter() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    let (id, taskbar) = taskbar_client(&mut f);
    map_and_list(&mut f, id, &["a"]);
    let global = taskbar.lock().unwrap().registry_name("HEADLESS-1");

    set_enabled(&mut f, "HEADLESS-1", false);
    f.double_roundtrip(id);
    let seen = events_of(&taskbar, "a").len();
    f.client(id).bind_taskbar_output_again(&taskbar, global);
    f.double_roundtrip(id);

    assert_eq!(
        wl_outputs(&taskbar, "HEADLESS-1").len(),
        2,
        "the retired global was bound"
    );
    assert_eq!(events_of(&taskbar, "a")[seen..], []);
    set_enabled(&mut f, "HEADLESS-1", true);
}

#[test]
fn a_second_wl_output_of_an_output_is_the_only_one_entered_at_its_bind() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    let (id, taskbar) = taskbar_client(&mut f);
    map_and_list(&mut f, id, &["a"]);
    let seen = events_of(&taskbar, "a").len();

    let global = taskbar.lock().unwrap().registry_name("HEADLESS-0");
    f.client(id).bind_taskbar_output_again(&taskbar, global);
    f.double_roundtrip(id);

    let second = wl_outputs(&taskbar, "HEADLESS-0")[1].clone();
    assert_eq!(events_of(&taskbar, "a")[seen..], [Enter(second), Done]);
}

#[test]
fn a_window_enters_the_last_output_again_only_once_it_is_back() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    let (id, taskbar) = taskbar_client(&mut f);
    map_and_list(&mut f, id, &["a"]);
    let global = taskbar.lock().unwrap().registry_name("HEADLESS-0");

    set_enabled(&mut f, "HEADLESS-0", false);
    f.double_roundtrip(id);
    let seen = events_of(&taskbar, "a").len();
    f.client(id).bind_taskbar_output_again(&taskbar, global);
    f.double_roundtrip(id);
    assert_eq!(events_of(&taskbar, "a")[seen..], []);

    set_enabled(&mut f, "HEADLESS-0", true);
    f.double_roundtrip(id);
    let new = wl_outputs(&taskbar, "HEADLESS-0")[2].clone();
    assert_eq!(events_of(&taskbar, "a")[seen..], [Enter(new), Done]);
}

#[test]
fn a_manager_bound_while_the_last_output_is_off_hears_no_enter() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    let id = f.add_client();
    map_and_list(&mut f, id, &["a"]);
    let taskbar = f.client(id).bind_taskbar_globals();
    f.double_roundtrip(id);
    f.client(id).bind_taskbar_outputs(&taskbar);
    f.double_roundtrip(id);

    set_enabled(&mut f, "HEADLESS-0", false);
    f.double_roundtrip(id);
    f.client(id).bind_taskbar_manager(&taskbar);
    f.double_roundtrip(id);

    let events = events_of(&taskbar, "a");
    assert!(!events.iter().any(|e| matches!(e, Enter(_))), "{events:?}");
    set_enabled(&mut f, "HEADLESS-0", true);
}

#[test]
fn a_widget_has_no_handle_and_each_window_enters_each_output_once() {
    let mut f = Fixture::with_config(config(
        r#"
[[window_rules]]
app_id = "widget"
widget = true
"#,
    ));
    f.add_output(0, (1920, 1080));
    let id = f.add_client();
    map_and_list(&mut f, id, &["widget", "a", "b"]);
    let taskbar = f.client(id).bind_taskbar_globals();
    f.double_roundtrip(id);
    f.client(id).bind_taskbar_outputs(&taskbar);
    f.double_roundtrip(id);
    f.client(id).bind_taskbar_manager(&taskbar);
    f.double_roundtrip(id);

    let output = wl_outputs(&taskbar, "HEADLESS-0")[0].clone();
    assert_eq!(taskbar.lock().unwrap().handles.len(), 2);
    for app_id in ["a", "b"] {
        assert_eq!(
            events_of(&taskbar, app_id),
            [Enter(output.clone()), Done],
            "{app_id}"
        );
    }
}

#[test]
fn a_window_enters_an_output_that_came_back_on_the_wl_surface_too() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));

    set_enabled(&mut f, "HEADLESS-1", false);
    f.double_roundtrip(id);
    assert_eq!(f.client(id).outputs_of(&surface), ["HEADLESS-0"]);
    set_enabled(&mut f, "HEADLESS-1", true);
    f.double_roundtrip(id);

    let mut on = f.client(id).outputs_of(&surface);
    on.sort();
    assert_eq!(on, ["HEADLESS-0", "HEADLESS-1"]);
}

#[test]
fn a_workspace_group_enters_an_output_that_came_back() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    f.double_roundtrip(id);
    let entered = |f: &mut Fixture| {
        let state = &f.client(id).state;
        state
            .ext_workspace
            .output_enters
            .iter()
            .filter(|o| state.outputs[*o] == "HEADLESS-1")
            .collect::<HashSet<_>>()
            .len()
    };

    crate::render::refresh_ext_workspaces(f.state());
    f.double_roundtrip(id);
    assert_eq!(entered(&mut f), 1);

    set_enabled(&mut f, "HEADLESS-1", false);
    f.double_roundtrip(id);
    set_enabled(&mut f, "HEADLESS-1", true);
    f.double_roundtrip(id);
    crate::render::refresh_ext_workspaces(f.state());
    f.double_roundtrip(id);

    assert_eq!(entered(&mut f), 2);
}
