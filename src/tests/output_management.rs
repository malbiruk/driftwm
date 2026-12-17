use driftwm::protocols::output_management::{
    ModeInfo, OutputManagementHandler, RequestedHeadConfig,
};
use driftwm::stage::PinnedSite;
use smithay::output::Output;
use smithay::utils::Point;
use std::collections::HashMap;
use wayland_client::protocol::wl_shm::Format;
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_configuration_v1::ZwlrOutputConfigurationV1;
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1;

use super::capture_client::{CaptureBuffer, Record};
use super::client::{ClientId, ConfOutcome};
use super::*;

#[test]
fn test_disable_output_unmaps_and_reassigns_pinned() {
    let mut f = Fixture::new();
    let _o0 = f.add_output(0, (1920, 1080));
    let o1 = f.add_output(1, (1920, 1080));
    // The udev backend seeds this set on connect; the headless fixture has no
    // backend, so seed it here to assert disable's bookkeeping for real.
    f.state().active_outputs.insert(o1.clone());
    f.state().active_outputs.insert(_o0.clone());

    let client = f.add_client();
    map_window(&mut f, client, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();

    // Pin window to HEADLESS-1
    f.state().stage.set_pin(
        &window,
        PinnedSite {
            output: o1.name(),
            screen_pos: Point::from((100, 100)),
        },
    );
    assert_eq!(
        f.state().stage.pin_of(&window).map(|p| p.output.as_str()),
        Some("HEADLESS-1")
    );

    // Disable HEADLESS-1
    let req = RequestedHeadConfig {
        output_name: o1.name(),
        enabled: false,
        mode_index: None,
        custom_mode: None,
        position: None,
        transform: None,
        scale: None,
    };
    let ok = f.state().apply_output_config(vec![req]);
    assert!(ok, "Disabling HEADLESS-1 should succeed");

    // HEADLESS-1 should be unmapped from space and recorded as disabled
    assert!(f.state().disabled_outputs.contains_key("HEADLESS-1"));
    assert!(!f.state().space.outputs().any(|o| o.name() == "HEADLESS-1"));
    assert!(!f.state().active_outputs.contains(&o1));

    // The surviving output (HEADLESS-0) must still be active
    assert!(f.state().space.outputs().any(|o| o.name() == "HEADLESS-0"));

    // Pinned window must have been reassigned to survivor HEADLESS-0
    assert_eq!(
        f.state().stage.pin_of(&window).map(|p| p.output.as_str()),
        Some("HEADLESS-0")
    );

    // Re-enable before fixture drop so baseline check succeeds
    let enable_req = RequestedHeadConfig {
        output_name: o1.name(),
        enabled: true,
        mode_index: None,
        custom_mode: None,
        position: None,
        transform: None,
        scale: None,
    };
    assert!(f.state().apply_output_config(vec![enable_req]));
}

#[test]
fn test_reenable_disabled_output() {
    let mut f = Fixture::new();
    let _o0 = f.add_output(0, (1920, 1080));
    let o1 = f.add_output(1, (1920, 1080));

    // Disable HEADLESS-1
    let disable_req = RequestedHeadConfig {
        output_name: o1.name(),
        enabled: false,
        mode_index: None,
        custom_mode: None,
        position: None,
        transform: None,
        scale: None,
    };
    assert!(f.state().apply_output_config(vec![disable_req]));
    assert!(f.state().disabled_outputs.contains_key("HEADLESS-1"));
    assert!(!f.state().space.outputs().any(|o| o.name() == "HEADLESS-1"));

    // Re-enable HEADLESS-1
    let enable_req = RequestedHeadConfig {
        output_name: o1.name(),
        enabled: true,
        mode_index: None,
        custom_mode: None,
        position: Some((1920, 0)),
        transform: None,
        scale: Some(1.5),
    };
    assert!(f.state().apply_output_config(vec![enable_req]));

    // HEADLESS-1 should now be back in space.outputs() and active_outputs
    assert!(!f.state().disabled_outputs.contains_key("HEADLESS-1"));
    assert!(f.state().space.outputs().any(|o| o.name() == "HEADLESS-1"));
    assert!(f.state().active_outputs.contains(&o1));
    assert_eq!(o1.current_scale().fractional_scale(), 1.5);
    assert!(f.state().output_globals.contains_key("HEADLESS-1"));
}

#[test]
fn test_disable_last_active_output_keeps_placeholder_and_reenables() {
    let mut f = Fixture::new();
    let o0 = f.add_output(0, (1920, 1080));
    f.state().active_outputs.insert(o0.clone());
    assert_eq!(f.state().space.outputs().count(), 1);

    // Zero active outputs is a supported runtime state.
    assert!(
        f.state()
            .apply_output_config(vec![head_config("HEADLESS-0", false)])
    );
    assert!(f.state().disabled_outputs.contains_key("HEADLESS-0"));
    assert!(f.state().disconnected_outputs.contains("HEADLESS-0"));
    assert!(f.state().active_outputs.is_empty());
    // IPC's state snapshot must stay usable with zero active outputs.
    let _ = crate::ipc::state_info(f.state());
    assert!(!f.state().output_globals.contains_key("HEADLESS-0"));
    assert_eq!(f.counters()["disconnected_outputs"], 1);

    // The virtual placeholder keeps space, focus and routing anchored.
    assert_eq!(f.state().space.outputs().count(), 1);
    assert!(f.state().space.outputs().any(|o| o.name() == "HEADLESS-0"));
    assert!(f.state().active_output().is_some());

    // Re-enable retires the placeholder and restores the head exactly once.
    assert!(
        f.state()
            .apply_output_config(vec![head_config("HEADLESS-0", true)])
    );
    assert!(!f.state().disabled_outputs.contains_key("HEADLESS-0"));
    assert!(f.state().disconnected_outputs.is_empty());
    assert_eq!(f.state().space.outputs().count(), 1);
    assert!(f.state().space.outputs().any(|o| o.name() == "HEADLESS-0"));
    assert!(f.state().active_output().is_some());
    assert!(f.state().active_outputs.contains(&o0));
    assert!(f.state().output_globals.contains_key("HEADLESS-0"));
    assert_eq!(f.counters()["output_globals"], 1);
}

#[test]
fn test_disable_drops_active_outputs_bookkeeping() {
    let mut f = Fixture::new();
    let o0 = f.add_output(0, (1920, 1080));
    let o1 = f.add_output(1, (1920, 1080));
    // The real udev backend seeds this set; the fixture has no backend.
    f.state().active_outputs.insert(o0.clone());
    f.state().active_outputs.insert(o1.clone());
    assert_eq!(f.state().active_outputs.len(), 2);

    assert!(
        f.state()
            .apply_output_config(vec![head_config("HEADLESS-1", false)])
    );
    assert!(!f.state().active_outputs.contains(&o1));
    assert!(f.state().active_outputs.contains(&o0));

    assert!(
        f.state()
            .apply_output_config(vec![head_config("HEADLESS-1", true)])
    );
    assert_eq!(f.state().active_outputs.len(), 2);
}

fn head_config(output_name: &str, enabled: bool) -> RequestedHeadConfig {
    RequestedHeadConfig {
        output_name: output_name.to_string(),
        enabled,
        mode_index: None,
        custom_mode: None,
        position: None,
        transform: None,
        scale: None,
    }
}

/// The backend's post-Apply re-notify: a fresh atomic head state and serial.
/// The headless test server has no render loop, so a scenario drives it where
/// production's udev/winit loop would.
fn broadcast(f: &mut Fixture) {
    let state = f.state();
    let outputs: HashMap<String, Output> = state
        .space
        .outputs()
        .chain(state.disabled_outputs.values())
        .map(|output| (output.name(), output.clone()))
        .collect();
    let heads = outputs
        .into_iter()
        .map(|(name, output)| {
            let mode = output.current_mode().unwrap();
            let modes = vec![ModeInfo {
                width: mode.size.w,
                height: mode.size.h,
                refresh: mode.refresh,
                preferred: true,
            }];
            (name, state.output_head_state(&output, modes))
        })
        .collect();
    driftwm::protocols::output_management::notify_changes::<crate::state::DriftWm>(
        &mut f.state().output_management_state,
        heads,
    );
}

fn disable_config(
    f: &mut Fixture,
    id: ClientId,
    serial: u32,
    name: &str,
) -> ZwlrOutputConfigurationV1 {
    let client = f.client(id);
    let manager = client.state.output_management.manager.clone().unwrap();
    let head = client.state.output_management.head(name).unwrap();
    let conf = manager.create_configuration(serial, &client.qh, ());
    conf.disable_head(&head);
    conf
}

fn enable_config(
    f: &mut Fixture,
    id: ClientId,
    serial: u32,
    name: &str,
) -> ZwlrOutputConfigurationV1 {
    let client = f.client(id);
    let manager = client.state.output_management.manager.clone().unwrap();
    let head = client.state.output_management.head(name).unwrap();
    let conf = manager.create_configuration(serial, &client.qh, ());
    conf.enable_head(&head, &client.qh, ());
    conf
}

#[test]
fn test_disable_all_outputs_in_one_config_leaves_a_placeholder() {
    let mut f = Fixture::new();
    let _o0 = f.add_output(0, (1920, 1080));
    let _o1 = f.add_output(1, (1920, 1080));

    // A config with no enabled head is not refused.
    assert!(f.state().apply_output_config(vec![
        head_config("HEADLESS-0", false),
        head_config("HEADLESS-1", false),
    ]));
    assert!(f.state().disabled_outputs.contains_key("HEADLESS-0"));
    assert!(f.state().disabled_outputs.contains_key("HEADLESS-1"));
    assert_eq!(f.state().space.outputs().count(), 1);
    assert_eq!(f.counters()["disconnected_outputs"], 1);
    assert!(f.state().active_output().is_some());

    // Re-enabling both retires the placeholder: no name in either set, one
    // global per head.
    assert!(f.state().apply_output_config(vec![
        head_config("HEADLESS-0", true),
        head_config("HEADLESS-1", true),
    ]));
    assert!(f.state().disabled_outputs.is_empty());
    assert!(f.state().disconnected_outputs.is_empty());
    assert_eq!(f.state().space.outputs().count(), 2);
    assert_eq!(f.counters()["output_globals"], 2);
}

#[test]
fn test_reenable_refreshes_config_position_changed_while_disabled() {
    use driftwm::config::OutputPosition;

    let mut f = Fixture::with_config(config(
        r#"
[[outputs]]
name = "HEADLESS-1"
position = [2000, 0]
"#,
    ));
    let _o0 = f.add_output(0, (1920, 1080));
    let o1 = f.add_output(1, (1920, 1080));
    assert_eq!(
        {
            let pos = crate::state::output_state(&o1).layout_position;
            (pos.x, pos.y)
        },
        (2000, 0)
    );

    assert!(
        f.state()
            .apply_output_config(vec![head_config("HEADLESS-1", false)])
    );
    // A config reload while the head is off changes its configured position.
    f.state().config.output_configs[0].position = OutputPosition::Fixed(3000, 100);

    assert!(
        f.state()
            .apply_output_config(vec![head_config("HEADLESS-1", true)])
    );
    let pos = crate::state::output_state(&o1).layout_position;
    assert_eq!((pos.x, pos.y), (3000, 100));
    assert_eq!(
        {
            let loc = o1.current_location();
            (loc.x, loc.y)
        },
        (3000, 100)
    );
}

#[test]
fn test_apply_disable_then_reenable_through_protocol() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    broadcast(&mut f);

    let id = f.add_client();
    f.double_roundtrip(id);
    {
        let om = &f.client(id).state.output_management;
        assert!(om.manager.is_some());
        assert_eq!(om.serial, Some(1));
        assert_eq!(om.enabled("HEADLESS-1"), Some(true));
    }
    assert_eq!(f.counters()["output_globals"], 2);

    // Test: a config naming only the head to disable is accepted.
    let test_conf = disable_config(&mut f, id, 1, "HEADLESS-1");
    test_conf.test();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.output_management.last_outcome(),
        Some(ConfOutcome::Succeeded)
    );

    // Apply: disable over the protocol, not through the handler directly.
    let conf = disable_config(&mut f, id, 1, "HEADLESS-1");
    conf.apply();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.output_management.last_outcome(),
        Some(ConfOutcome::Succeeded)
    );
    assert!(f.state().disabled_outputs.contains_key("HEADLESS-1"));
    assert!(!f.state().space.outputs().any(|o| o.name() == "HEADLESS-1"));
    assert!(f.state().output_config_dirty);
    assert_eq!(f.counters()["output_globals"], 1);

    // The re-notify sends head.enabled(0) and a new serial.
    broadcast(&mut f);
    f.double_roundtrip(id);
    assert_eq!(f.client(id).state.output_management.serial, Some(2));
    assert_eq!(
        f.client(id).state.output_management.enabled("HEADLESS-1"),
        Some(false)
    );

    // Apply: re-enable the disabled head from the fresh head proxy.
    let conf = enable_config(&mut f, id, 2, "HEADLESS-1");
    conf.apply();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.output_management.last_outcome(),
        Some(ConfOutcome::Succeeded)
    );
    assert!(!f.state().disabled_outputs.contains_key("HEADLESS-1"));
    assert!(f.state().space.outputs().any(|o| o.name() == "HEADLESS-1"));
    assert!(f.state().output_globals.contains_key("HEADLESS-1"));
    assert_eq!(f.counters()["output_globals"], 2);
}

#[test]
fn test_apply_disable_only_output_through_protocol() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    broadcast(&mut f);

    let id = f.add_client();
    f.double_roundtrip(id);
    assert_eq!(f.client(id).state.output_management.serial, Some(1));

    // `wlr-randr --output <only-output> --off` applies and leaves a live session.
    let conf = disable_config(&mut f, id, 1, "HEADLESS-0");
    conf.apply();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.output_management.last_outcome(),
        Some(ConfOutcome::Succeeded)
    );
    assert!(f.state().disabled_outputs.contains_key("HEADLESS-0"));
    assert!(f.state().disconnected_outputs.contains("HEADLESS-0"));
    assert!(f.state().active_output().is_some());

    broadcast(&mut f);
    f.double_roundtrip(id);
    assert_eq!(f.client(id).state.output_management.serial, Some(2));

    let conf = enable_config(&mut f, id, 2, "HEADLESS-0");
    conf.apply();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.output_management.last_outcome(),
        Some(ConfOutcome::Succeeded)
    );
    assert!(!f.state().disabled_outputs.contains_key("HEADLESS-0"));
    assert!(f.state().disconnected_outputs.is_empty());
    assert!(f.state().space.outputs().any(|o| o.name() == "HEADLESS-0"));
    assert!(f.state().active_output().is_some());
}

fn set_enabled(f: &mut Fixture, name: &str, enabled: bool) {
    assert!(
        f.state()
            .apply_output_config(vec![head_config(name, enabled)])
    );
}

/// Copy a wlr frame into a buffer of the size it asked for.
fn copy_frame(
    f: &mut Fixture,
    id: ClientId,
    frame: &ZwlrScreencopyFrameV1,
    record: &Record,
) -> CaptureBuffer {
    let (w, h, stride) = record.lock().unwrap().shm.expect("the frame's buffer");
    let buffer = f.client(id).capture_buffer(
        Format::Xrgb8888,
        (w, h),
        stride,
        0,
        (stride * h) as usize,
        0,
    );
    frame.copy(&buffer.buffer);
    buffer
}

#[test]
fn a_screen_capture_begun_before_its_output_went_off_fails() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let globals = f.client(id).bind_capture_globals();
    f.roundtrip(id);
    let (frame, record) = f.client(id).wlr_capture(&globals, "HEADLESS-1", None);
    f.roundtrip(id);

    set_enabled(&mut f, "HEADLESS-1", false);
    let _buffer = copy_frame(&mut f, id, &frame, &record);
    f.roundtrip(id);

    assert!(record.lock().unwrap().failed);
    set_enabled(&mut f, "HEADLESS-1", true);
}

#[test]
fn a_screen_capture_of_the_last_output_while_it_is_off_fails() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    let id = f.add_client();
    let globals = f.client(id).bind_capture_globals();
    f.roundtrip(id);

    set_enabled(&mut f, "HEADLESS-0", false);
    let (frame, record) = f.client(id).wlr_capture(&globals, "HEADLESS-0", None);
    f.roundtrip(id);
    let _buffer = copy_frame(&mut f, id, &frame, &record);
    f.roundtrip(id);

    assert!(record.lock().unwrap().failed);
    set_enabled(&mut f, "HEADLESS-0", true);
}

#[test]
fn an_image_copy_session_on_an_output_that_is_off_stops_at_once() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let globals = f.client(id).bind_capture_globals();
    f.roundtrip(id);

    set_enabled(&mut f, "HEADLESS-1", false);
    let (_session, record) = f.client(id).ext_capture_session(&globals, "HEADLESS-1");
    f.roundtrip(id);

    assert!(record.lock().unwrap().failed, "the session is stopped");
    set_enabled(&mut f, "HEADLESS-1", true);
}

#[test]
fn a_window_asking_for_fullscreen_on_an_output_that_is_off_gets_a_live_one() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));
    let window = window_by_app_id(&mut f, "a").unwrap();
    let gone = f.client(id).output("HEADLESS-1");

    set_enabled(&mut f, "HEADLESS-1", false);
    f.client(id).window(&surface).set_fullscreen(Some(&gone));
    f.double_roundtrip(id);

    assert_eq!(
        f.state().stage.fullscreen_output_of(&window),
        Some("HEADLESS-0")
    );
    set_enabled(&mut f, "HEADLESS-1", true);
}

#[test]
fn a_lock_surface_on_the_last_output_while_it_is_off_is_not_configured() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    let id = f.add_client();
    f.roundtrip(id);
    let gone = f.client(id).output("HEADLESS-0");

    set_enabled(&mut f, "HEADLESS-0", false);
    f.client(id).lock_session();
    f.roundtrip(id);
    let surface = f.client(id).create_lock_surface(&gone).surface.clone();
    f.roundtrip(id);

    assert!(
        f.client(id)
            .lock_surface(&surface)
            .configures_received
            .is_empty()
    );
    assert!(f.state().lock_surfaces.is_empty());
    set_enabled(&mut f, "HEADLESS-0", true);
}

#[test]
fn the_last_output_turned_off_forgets_that_its_panel_was_dark() {
    let mut f = Fixture::new();
    let output = f.add_output(0, (1920, 1080));
    // Set by hand: a DPMS request needs the seat session the fixture lacks.
    f.state().dpms_off_outputs.insert(output.clone());
    f.state().pending_dpms.insert(output, false);

    set_enabled(&mut f, "HEADLESS-0", false);

    assert!(f.state().dpms_off_outputs.is_empty());
    assert!(f.state().pending_dpms.is_empty());
    set_enabled(&mut f, "HEADLESS-0", true);
}
