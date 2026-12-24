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
use super::client::{ClientId, ConfOutcome, LockEvent};
use super::input_backend::{FakeDevice, pointer_relative_motion};
use super::session_lock::confirm_lock;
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

    f.state().stage.set_pin(
        &window,
        PinnedSite {
            output: o1.name(),
            screen_pos: Point::from((100, 100)),
            edge: None,
            limited: None,
        },
    );
    assert_eq!(
        f.state().stage.pin_of(&window).map(|p| p.output.as_str()),
        Some("HEADLESS-1")
    );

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

    assert!(f.state().disabled_outputs.contains_key("HEADLESS-1"));
    assert!(!f.state().space.outputs().any(|o| o.name() == "HEADLESS-1"));
    assert!(!f.state().active_outputs.contains(&o1));

    assert!(f.state().space.outputs().any(|o| o.name() == "HEADLESS-0"));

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

    assert!(!f.state().disabled_outputs.contains_key("HEADLESS-1"));
    let o1 = f.state().output_by_name("HEADLESS-1").unwrap();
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
}

pub(super) fn head_config(output_name: &str, enabled: bool) -> RequestedHeadConfig {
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
    let o1 = f.state().output_by_name("HEADLESS-1").unwrap();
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

    let test_conf = disable_config(&mut f, id, 1, "HEADLESS-1");
    test_conf.test();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).state.output_management.last_outcome(),
        Some(ConfOutcome::Succeeded)
    );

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

    broadcast(&mut f);
    f.double_roundtrip(id);
    assert_eq!(f.client(id).state.output_management.serial, Some(2));
    assert_eq!(
        f.client(id).state.output_management.enabled("HEADLESS-1"),
        Some(false)
    );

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

pub(super) fn set_enabled(f: &mut Fixture, name: &str, enabled: bool) {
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
fn a_running_image_copy_session_stops_when_its_output_goes_off() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let globals = f.client(id).bind_capture_globals();
    f.roundtrip(id);
    let (_session, record) = f.client(id).ext_capture_session(&globals, "HEADLESS-1");
    f.roundtrip(id);
    assert!(!record.lock().unwrap().failed, "precondition: it runs");

    set_enabled(&mut f, "HEADLESS-1", false);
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

#[test]
fn a_client_keeping_the_wl_output_of_an_output_that_went_off_hears_nothing_on_it_once_it_is_back() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));
    let kept = f.client(id).output("HEADLESS-1");
    set_enabled(&mut f, "HEADLESS-1", false);
    f.double_roundtrip(id);
    let seen = f.client(id).state.surface_output_events.len();

    set_enabled(&mut f, "HEADLESS-1", true);
    f.double_roundtrip(id);

    let client = f.client(id);
    let since: Vec<_> = client.state.surface_output_events[seen..]
        .iter()
        .filter(|(s, ..)| *s == surface)
        .map(|(_, output, entered)| (output.clone(), *entered))
        .collect();
    assert!(
        since.iter().all(|(output, _)| *output != kept),
        "events on the kept wl_output: {since:?}"
    );
    assert!(
        since
            .iter()
            .any(|(output, entered)| *entered && client.state.outputs[output] == "HEADLESS-1"),
        "the window entered the output again: {since:?}"
    );
}

#[test]
fn an_output_turned_off_and_on_keeps_its_view() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    let second = f.add_output(1, (1920, 1080));
    for output in [f.state().output_by_name("HEADLESS-0").unwrap(), second] {
        let mut os = crate::state::output_state(&output);
        os.camera = Point::from((3000.0, -200.0));
        os.zoom = 0.8;
    }

    for name in ["HEADLESS-1", "HEADLESS-0"] {
        set_enabled(&mut f, name, false);
        set_enabled(&mut f, name, true);

        let output = f.state().output_by_name(name).unwrap();
        let os = crate::state::output_state(&output);
        assert_eq!(
            (os.camera, os.zoom),
            (Point::from((3000.0, -200.0)), 0.8),
            "{name}"
        );
    }
}

#[test]
fn the_last_output_turned_off_and_on_keeps_its_view() {
    let mut f = Fixture::new();
    let output = f.add_output(0, (1920, 1080));
    {
        let mut os = crate::state::output_state(&output);
        os.camera = Point::from((3000.0, -200.0));
        os.zoom = 0.8;
    }

    set_enabled(&mut f, "HEADLESS-0", false);
    set_enabled(&mut f, "HEADLESS-0", true);

    let output = f.state().output_by_name("HEADLESS-0").unwrap();
    let os = crate::state::output_state(&output);
    assert_eq!((os.camera, os.zoom), (Point::from((3000.0, -200.0)), 0.8));
}

#[test]
fn a_nested_session_confirms_a_lock_at_once_after_its_output_was_off_and_on() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    set_enabled(&mut f, "HEADLESS-0", false);
    set_enabled(&mut f, "HEADLESS-0", true);
    let id = f.add_client();
    f.roundtrip(id);

    f.client(id).lock_session();
    f.roundtrip(id);
    let output = f.state().output_by_name("HEADLESS-0").unwrap();
    confirm_lock(&mut f, id, &output);

    assert_eq!(f.client(id).lock_events(), &[LockEvent::Locked]);
    f.client(id).unlock_session();
    f.roundtrip(id);
}

#[test]
fn an_output_comes_back_on_at_the_scale_and_position_a_reload_gave_it_while_off() {
    let mut f = Fixture::new();
    f.add_output(0, (1920, 1080));
    f.add_output(1, (1920, 1080));
    set_enabled(&mut f, "HEADLESS-1", false);

    f.state().reload_config_from_contents(
        "[[outputs]]\nname = \"HEADLESS-1\"\nscale = 1.5\nposition = [3000, 100]\n",
    );
    // The reload queues the backend's mode pick, which the fixture has none for.
    f.state().pending_mode_changes.clear();
    set_enabled(&mut f, "HEADLESS-1", true);

    let output = f.state().output_by_name("HEADLESS-1").unwrap();
    assert_eq!(output.current_scale().fractional_scale(), 1.5);
    assert_eq!(output.current_location(), Point::from((3000, 100)));
}

#[test]
fn a_request_turning_one_output_off_and_another_on_lays_them_out_the_same_in_either_order() {
    let layouts = [["HEADLESS-0", "HEADLESS-1"], ["HEADLESS-1", "HEADLESS-0"]].map(|order| {
        let mut f = Fixture::new();
        f.add_output(0, (1920, 1080));
        f.add_output(1, (1920, 1080));
        set_enabled(&mut f, "HEADLESS-1", false);

        let configs = order.map(|name| head_config(name, name == "HEADLESS-1"));
        assert!(f.state().apply_output_config(configs.into()));

        let layout: Vec<_> = f
            .state()
            .space
            .outputs()
            .map(|o| (o.name(), o.current_location()))
            .collect();
        set_enabled(&mut f, "HEADLESS-0", true);
        layout
    });
    assert_eq!(layouts[0], layouts[1]);
}

#[test]
fn a_nested_session_sends_no_frame_callbacks_while_its_output_is_off() {
    let mut f = Fixture::new();
    let output = f.add_output(0, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "a", (400, 300));
    set_enabled(&mut f, "HEADLESS-0", false);
    let frame = f.client(id).frame(&surface);
    f.roundtrip(id);

    crate::backend::winit::post_render(f.state(), &output);
    f.roundtrip(id);

    assert!(!frame.done.load(std::sync::atomic::Ordering::Relaxed));
    set_enabled(&mut f, "HEADLESS-0", true);
}

/// The left edges of all outputs, in the order of their names.
fn starts(f: &mut Fixture) -> Vec<i32> {
    let mut outputs: Vec<_> = f.state().space.outputs().cloned().collect();
    outputs.sort_by_key(|o| o.name());
    let start = |output: Output| {
        let place = crate::state::output_state(&output).layout_position;
        assert_eq!(output.current_location(), place, "as clients are told");
        place.x
    };
    outputs.into_iter().map(start).collect()
}

fn reload(f: &mut Fixture, toml: &str) {
    f.state().reload_config_from_contents(toml);
    // The reload queues the backend's mode pick, which the fixture has none for.
    f.state().pending_mode_changes.clear();
}

/// `HEADLESS-0` and on, connected in this order.
fn a_row_of(count: u8, toml: &str) -> Fixture {
    let mut f = Fixture::with_config(config(toml));
    for n in 0..count {
        f.add_output(n, (1920, 1080));
    }
    f
}

#[test]
fn an_output_that_was_away_comes_back_to_its_place_and_a_reload_leaves_it_there() {
    let middle_is_fixed = "[[outputs]]\nname = \"HEADLESS-1\"\nposition = [1920, 0]\n";
    let cases = [
        (2, 0, ""),
        (3, 0, ""),
        (3, 1, ""),
        (3, 2, ""),
        (3, 0, middle_is_fixed),
    ];
    for unplugged in [false, true] {
        let seen = cases.map(|(count, away, toml)| {
            let mut f = a_row_of(count, toml);
            let at_first = starts(&mut f);
            let name = format!("HEADLESS-{away}");
            if unplugged {
                let output = f.state().output_by_name(&name).unwrap();
                f.remove_output(&output);
                f.hotplug_output(away, (1920, 1080));
            } else {
                set_enabled(&mut f, &name, false);
                set_enabled(&mut f, &name, true);
            }
            let back = starts(&mut f);
            reload(&mut f, toml);
            [at_first, back, starts(&mut f)]
        });

        let row = |count| (0..count).map(|n| 1920 * n).collect::<Vec<_>>();
        assert_eq!(
            seen,
            cases.map(|(count, ..)| [(); 3].map(|()| row(count.into()))),
            "at first, back, after a reload; unplugged: {unplugged}"
        );
    }
}

#[test]
fn a_reload_closes_the_row_in_the_order_it_stands() {
    let mut f = a_row_of(3, "");
    // From here on the first one is the last that connected.
    set_enabled(&mut f, "HEADLESS-0", false);
    set_enabled(&mut f, "HEADLESS-0", true);

    reload(
        &mut f,
        "[[outputs]]\nname = \"HEADLESS-0\"\nscale = 2.0\n\
         [[outputs]]\nname = \"HEADLESS-1\"\ntransform = \"90\"\n",
    );

    assert_eq!(starts(&mut f), [0, 960, 960 + 1080]);
}

#[test]
fn automatic_places_go_around_a_fixed_one_after_a_reload() {
    let mut f = a_row_of(3, "");

    reload(
        &mut f,
        "[[outputs]]\nname = \"HEADLESS-2\"\nposition = [960, 0]\n",
    );

    assert_eq!(starts(&mut f), [2880, 4800, 960]);
}

#[test]
fn an_output_too_wide_for_the_gap_goes_to_the_end_until_a_reload_closes_the_gap() {
    let mut f = a_row_of(3, "");
    let first = f.state().output_by_name("HEADLESS-0").unwrap();
    f.remove_output(&first);

    f.hotplug_output(0, (2560, 1440));
    assert_eq!(starts(&mut f), [5760, 1920, 3840]);

    reload(&mut f, "");
    assert_eq!(starts(&mut f), [3840, 0, 1920]);
}

/// `HEADLESS-1` and `HEADLESS-2` in a row, then `HEADLESS-0`, which `toml`
/// fixes, as with a laptop whose lid opens after the start.
#[test]
fn automatic_outputs_make_room_for_a_fixed_one_that_connects() {
    let at = |n: u8, x: i32, y: i32| {
        format!("[[outputs]]\nname = \"HEADLESS-{n}\"\nposition = [{x}, {y}]\n")
    };
    let cases = [
        (at(0, 0, 0), [0, 3840, 1920]),
        (at(0, 960, 0), [960, 2880, 4800]),
        (at(0, 3840, 0), [3840, 0, 1920]),
        (at(0, 0, -1080), [0, 0, 1920]),
        // A fixed one keeps its place, as in a picture shown twice.
        (at(0, 0, 0) + &at(1, 0, 0), [0, 0, 1920]),
    ];
    let seen = cases.clone().map(|(toml, _)| {
        let mut f = Fixture::with_config(config(&toml));
        f.add_output(1, (1920, 1080));
        f.add_output(2, (1920, 1080));
        f.hotplug_output(0, (1920, 1080));
        let connected = starts(&mut f);
        reload(&mut f, &toml);
        [connected, starts(&mut f)]
    });

    assert_eq!(
        seen,
        cases.map(|(_, places)| [places.to_vec(), places.to_vec()]),
        "once connected, after a reload"
    );
}

const FIRST_IS_FIXED: &str = "[[outputs]]\nname = \"HEADLESS-0\"\nposition = [0, 0]\n";

#[test]
fn the_pointer_stays_on_an_output_that_makes_room_and_reaches_the_new_one() {
    let mut f = Fixture::with_config(config(FIRST_IS_FIXED));
    f.add_output(1, (1920, 1080));
    let pointer = |f: &mut Fixture| {
        let output = f.state().active_output().unwrap().name();
        (
            output,
            f.state().seat.get_pointer().unwrap().current_location(),
        )
    };
    let before = pointer(&mut f);
    f.state().output_config_dirty = false;

    f.hotplug_output(0, (1920, 1080));

    assert_eq!(pointer(&mut f), before);
    assert!(f.state().output_config_dirty, "display tools are told");
    pointer_relative_motion(&mut f, &FakeDevice::mouse(), Point::from((-1920.0, 0.0)));
    assert_eq!(pointer(&mut f).0, "HEADLESS-0");
}

/// What a display tool sends to move `name`, turned on if it is off.
fn put_at(f: &mut Fixture, name: &str, position: (i32, i32)) {
    let mut request = head_config(name, true);
    request.position = Some(position);
    assert!(f.state().apply_output_config(vec![request]));
}

#[test]
fn a_place_a_client_gave_is_kept_unless_a_fixed_output_connects_on_it() {
    for (place, kept) in [((3000, 500), true), ((500, 500), false)] {
        let mut f = Fixture::with_config(config(FIRST_IS_FIXED));
        let output = f.add_output(1, (1920, 1080));
        put_at(&mut f, "HEADLESS-1", place);

        f.hotplug_output(0, (1920, 1080));

        let expected = if kept { place } else { (1920, 0) };
        assert_eq!(output.current_location(), Point::from(expected));
    }
}

#[test]
fn a_fixed_output_turned_on_at_another_place_moves_no_other() {
    let mut f = Fixture::with_config(config(FIRST_IS_FIXED));
    f.add_output(0, (1920, 1080));
    set_enabled(&mut f, "HEADLESS-0", false);
    f.add_output(1, (1920, 1080));
    assert_eq!(starts(&mut f), [0], "precondition");

    put_at(&mut f, "HEADLESS-0", (1920, 0));

    assert_eq!(starts(&mut f), [1920, 0]);
}

/// `HEADLESS-0` and on, connected in this order, and `HEADLESS-2`, off, which
/// the config fixes at the start of their row.
fn a_row_with_a_fixed_output_off(count: u8, size: (u16, u16)) -> Fixture {
    let mut f = Fixture::with_config(config(
        "[[outputs]]\nname = \"HEADLESS-2\"\nposition = [0, 0]\n",
    ));
    f.add_output(2, size);
    set_enabled(&mut f, "HEADLESS-2", false);
    for n in 0..count {
        f.add_output(n, (1920, 1080));
    }
    f
}

#[test]
fn an_output_turned_off_by_the_request_that_turns_a_fixed_one_on_holds_no_place() {
    let mut f = a_row_with_a_fixed_output_off(2, (2560, 1440));

    assert!(f.state().apply_output_config(vec![
        head_config("HEADLESS-0", false),
        head_config("HEADLESS-1", true),
        head_config("HEADLESS-2", true),
    ]));

    assert_eq!(starts(&mut f), [2560, 0]);
    set_enabled(&mut f, "HEADLESS-0", true);
}

/// The one turned on is 1920 wide at the scale the request gives it.
#[test]
fn a_request_is_applied_as_a_whole_before_automatic_outputs_make_room() {
    let cases = [
        // The places asked for, then those they get.
        ([None, None], [1920, 0]),
        ([Some((1920, 0)), None], [1920, 0]),
        ([Some((500, 0)), None], [500, 0]),
        // At a place of its own it can cover another, as one that is on can.
        ([None, Some((500, 0))], [0, 500]),
    ];
    let seen = cases.map(|(asked, _)| {
        let mut f = a_row_with_a_fixed_output_off(1, (3840, 2160));
        let [mut automatic, mut fixed] =
            ["HEADLESS-0", "HEADLESS-2"].map(|name| head_config(name, true));
        [automatic.position, fixed.position] = asked;
        fixed.scale = Some(2.0);
        assert!(f.state().apply_output_config(vec![automatic, fixed]));
        starts(&mut f)
    });

    assert_eq!(seen, cases.map(|(_, places)| places.to_vec()));
}

#[test]
fn an_automatic_output_turned_on_with_a_fixed_one_makes_room_for_it() {
    let mut f = a_row_with_a_fixed_output_off(1, (2560, 1440));
    set_enabled(&mut f, "HEADLESS-0", false);

    assert!(f.state().apply_output_config(vec![
        head_config("HEADLESS-0", true),
        head_config("HEADLESS-2", true),
    ]));

    assert_eq!(starts(&mut f), [2560, 0]);
}
