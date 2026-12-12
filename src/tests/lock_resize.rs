//! A lock surface covers its output whatever changes the output's logical size
//! while the session is locked: each change sends it a configure with the new
//! size, and a change that keeps the size sends none. Logs of configured sizes
//! are compared whole.

use driftwm::protocols::output_management::{OutputManagementHandler, RequestedHeadConfig};
use smithay::output::Output;

use super::Fixture;
use super::client::ClientId;
use super::session_lock::confirm_lock;
use crate::state::SessionLock;

/// A 1920x1080 output at scale 1, locked by a client whose lock surface has
/// drawn its first frame. The lock stays up.
fn locked() -> (Fixture, Output, ClientId) {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    f.client(id).lock_session();
    f.roundtrip(id);
    confirm_lock(&mut f, id, &output);
    (f, output, id)
}

/// Every size the client's latest lock surface has been configured to,
/// oldest first.
fn configured_sizes(f: &mut Fixture, id: ClientId) -> Vec<(u32, u32)> {
    f.client(id)
        .last_lock_surface()
        .configures_received
        .iter()
        .map(|(_, size)| *size)
        .collect()
}

fn reload(f: &mut Fixture, id: ClientId, output_rule: &str) {
    f.state().reload_config_from_contents(&format!(
        "[[outputs]]\nname = \"HEADLESS-1\"\n{output_rule}\n"
    ));
    // The reload queues the backend's mode pick, which the fixture has none for.
    f.state().pending_mode_changes.clear();
    f.double_roundtrip(id);
}

fn apply_head(f: &mut Fixture, id: ClientId, scale: f64, position: (i32, i32)) {
    let applied = f.state().apply_output_config(vec![RequestedHeadConfig {
        output_name: "HEADLESS-1".to_owned(),
        enabled: true,
        mode_index: None,
        custom_mode: None,
        position: Some(position),
        transform: None,
        scale: Some(scale),
    }]);
    assert!(applied, "precondition: the configuration applies");
    f.double_roundtrip(id);
}

#[test]
fn output_management_rescaling_the_output_configures_the_lock_surface_to_its_new_size() {
    let (mut f, _, id) = locked();

    apply_head(&mut f, id, 2.0, (0, 0));

    assert_eq!(configured_sizes(&mut f, id), [(1920, 1080), (960, 540)]);
}

#[test]
fn a_config_reload_rescaling_the_output_configures_the_lock_surface_to_its_new_size() {
    let (mut f, _, id) = locked();

    reload(&mut f, id, "scale = 2.0");

    assert_eq!(configured_sizes(&mut f, id), [(1920, 1080), (960, 540)]);
}

#[test]
fn a_config_reload_turning_the_output_configures_the_lock_surface_to_its_new_size() {
    let (mut f, _, id) = locked();

    reload(&mut f, id, "transform = \"90\"");

    assert_eq!(configured_sizes(&mut f, id), [(1920, 1080), (1080, 1920)]);
}

#[test]
fn the_nested_host_resizing_the_output_configures_the_lock_surface_to_its_new_size() {
    let (mut f, output, id) = locked();

    crate::backend::winit::host_resized(f.state(), &output, (2560, 1440).into(), 1.0);
    f.double_roundtrip(id);

    assert_eq!(configured_sizes(&mut f, id), [(1920, 1080), (2560, 1440)]);
}

/// The lock is still pending: its surface was configured but has not drawn.
/// Configured again, it draws at the new size, and that frame locks.
#[test]
fn a_pending_locks_surface_is_configured_to_the_new_size_and_its_frame_there_locks() {
    let mut f = Fixture::new();
    f.skip_baseline_check();
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    f.client(id).lock_session();
    f.roundtrip(id);
    let wl_output = f.client(id).output(&output.name());
    f.client(id).create_lock_surface(&wl_output);
    f.roundtrip(id);

    reload(&mut f, id, "scale = 2.0");
    assert_eq!(configured_sizes(&mut f, id), [(1920, 1080), (960, 540)]);

    let lock_surface = f.client(id).last_lock_surface();
    lock_surface.set_size(960, 540);
    lock_surface.attach_new_buffer();
    lock_surface.ack_last_and_commit();
    f.double_roundtrip(id);

    assert!(
        matches!(f.state().session_lock, SessionLock::Locked { .. }),
        "the frame drawn at the new size is the lock frame, and no protocol error"
    );
}

#[test]
fn a_change_that_keeps_the_logical_size_configures_nothing() {
    let (mut f, _, id) = locked();

    apply_head(&mut f, id, 1.0, (0, 500));

    assert_eq!(configured_sizes(&mut f, id), [(1920, 1080)]);
}

#[test]
fn an_unlocked_session_configures_no_lock_surface() {
    let (mut f, _, id) = locked();
    f.client(id).unlock_session();
    f.roundtrip(id);

    reload(&mut f, id, "scale = 2.0");

    assert_eq!(configured_sizes(&mut f, id), [(1920, 1080)]);
}

/// A role destroyed while locked leaves its `wl_surface` in the lock's map. A
/// resize then must not configure the dead role: what it would write survives
/// into the role the client takes on that surface at the next lock, which then
/// reads as already told its size and never gets a configure to draw from.
#[test]
fn a_role_retaken_after_a_resize_of_its_destroyed_predecessor_is_configured() {
    let (mut f, output, id) = locked();
    let surface = f.client(id).last_lock_surface().surface.clone();
    f.client(id).last_lock_surface().destroy_role();
    f.double_roundtrip(id);

    reload(&mut f, id, "scale = 2.0");
    f.client(id).unlock_session();
    f.roundtrip(id);
    f.client(id).lock_session();
    f.roundtrip(id);
    let wl_output = f.client(id).output(&output.name());
    f.client(id).retake_lock_surface(&surface, &wl_output);
    f.double_roundtrip(id);

    assert_eq!(configured_sizes(&mut f, id), [(960, 540)]);
}
