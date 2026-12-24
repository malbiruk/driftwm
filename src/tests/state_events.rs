//! The state event pushed to `msg subscribe` clients and the state file follow
//! every change in the state, rest when nothing changes, and a client that
//! joins late misses nothing. Both come from the same inventory, so each
//! scenario is observed through the socket and the written file.
//!
//! The writer's pass is driven by hand: [`Rig::pass`] rewinds its 100 ms
//! throttle instead of sleeping, and a frame is a viewport tick plus a pass.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use smithay::desktop::Window;
use smithay::output::{Mode, Output};
use smithay::utils::{Point, SERIAL_COUNTER};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

use super::client::ClientId;
use super::input_backend::{KEY_C, KEY_LEFTMETA, combo};
use super::ipc_socket::loop_is_busy;
use super::real::TempDir;
use super::{
    Fixture, MAX_TICKS, TICK, adopt_last_configure, config, map_top_layer, map_window, park_view,
    tick_until_settled, window_by_app_id,
};
use crate::ipc::protocol::{Request, Response};
use crate::ipc::{WRITE_TIMEOUT, dispatch};
use driftwm::config::Action;

const BAR_ANCHOR: Anchor = Anchor::Top.union(Anchor::Left).union(Anchor::Right);

fn pt(x: f64, y: f64) -> Point<f64, smithay::utils::Logical> {
    Point::from((x, y))
}

struct Rig {
    f: Fixture,
    id: ClientId,
    output: Output,
    ipc: PathBuf,
    state_dir: TempDir,
    _socket_dir: TempDir,
}

impl Rig {
    /// One 1920x1080 output parked at the origin, an IPC socket, a state file
    /// directory, and one pass so the state is already on record.
    fn new() -> Self {
        Self::with_config("")
    }

    fn with_config(text: &str) -> Self {
        let socket_dir = TempDir::new();
        let state_dir = TempDir::new();
        let mut f = Fixture::with_config(config(text));
        let output = f.add_output(1, (1920, 1080));
        let ipc = f.start_ipc(socket_dir.path());
        let id = f.add_client();
        park_view(&mut f, pt(0.0, 0.0), 1.0);
        f.state().state_file.dir = Some(state_dir.path().to_path_buf());
        let mut rig = Self {
            f,
            id,
            output,
            ipc,
            state_dir,
            _socket_dir: socket_dir,
        };
        rig.pass();
        rig
    }

    fn pass(&mut self) {
        self.f.state().state_file.last_write = Instant::now() - Duration::from_secs(1);
        self.f.state().write_state_file_if_dirty();
    }

    /// What one rendered frame does: the viewport tick, then the writer.
    fn frame(&mut self) {
        self.f.state().tick_viewports(TICK);
        self.pass();
    }

    fn subscribe(&mut self) -> Subscriber {
        let mut subscriber = Subscriber {
            stream: UnixStream::connect(&self.ipc).expect("connect ipc socket"),
            pending: Vec::new(),
            snapshot: Value::Null,
        };
        subscriber.subscribe(&mut self.f);
        subscriber
    }

    /// A subscriber to a state that has just grown past what a socket holds.
    fn subscribe_with_huge_state(&mut self) -> Subscriber {
        self.map("w");
        let subscriber = self.subscribe();
        let toplevel = self.window("w").toplevel().unwrap().clone();
        let huge_title = "x".repeat(300_000);
        with_states(toplevel.wl_surface(), |states| {
            let data = states.data_map.get::<XdgToplevelSurfaceData>().unwrap();
            data.lock().unwrap().title = Some(huge_title);
        });
        subscriber
    }

    fn state_reply(&mut self) -> Value {
        let reply = dispatch(Request::State, self.f.state());
        serde_json::to_value(&reply).unwrap()["Ok"]["State"].clone()
    }

    fn view(&mut self) -> (Value, Value) {
        let state = self.state_reply();
        (state["camera"].clone(), state["zoom"].clone())
    }

    fn file_path(&self) -> PathBuf {
        self.state_dir.path().join("state")
    }

    fn file(&self) -> Option<String> {
        std::fs::read_to_string(self.file_path()).ok()
    }

    fn forget_file(&self) {
        std::fs::remove_file(self.file_path()).ok();
    }

    fn map(&mut self, app_id: &str) -> WlSurface {
        let surface = map_window(&mut self.f, self.id, app_id, (400, 300));
        let window = window_by_app_id(&mut self.f, app_id).unwrap();
        self.f
            .state()
            .raise_and_focus(&window, SERIAL_COUNTER.next_serial());
        surface
    }

    fn window(&mut self, app_id: &str) -> Window {
        window_by_app_id(&mut self.f, app_id).unwrap()
    }

    fn retitle(&mut self, surface: &WlSurface, title: &str) {
        let window = self.f.client(self.id).window(surface);
        window.set_title(title);
        window.commit();
        self.f.roundtrip(self.id);
    }

    fn map_bar(&mut self, namespace: &str) -> WlSurface {
        map_top_layer(
            &mut self.f,
            self.id,
            namespace,
            (1920, 30),
            Some(BAR_ANCHOR),
        )
    }

    fn move_camera(&mut self, to: (f64, f64)) {
        self.f.state().set_camera(pt(to.0, to.1));
    }

    fn landed(&mut self) -> bool {
        self.f
            .state()
            .with_output_state(|os| {
                os.camera_target.is_none() && os.zoom_target.is_none() && !os.momentum.coasting
            })
            .unwrap()
    }
}

/// A subscribed connection that keeps what it has read of the next line.
struct Subscriber {
    stream: UnixStream,
    pending: Vec<u8>,
    snapshot: Value,
}

impl Subscriber {
    /// Send `Subscribe`; the acknowledgement and the snapshot come back.
    fn subscribe(&mut self, f: &mut Fixture) {
        self.send(&Request::Subscribe);
        let mut lines = Vec::new();
        for _ in 0..50 {
            f.pump(1);
            lines.extend(self.lines());
            if lines.len() >= 2 {
                break;
            }
        }
        assert_eq!(lines.len(), 2, "acknowledgement and snapshot: {lines:?}");
        assert!(lines[0].get("Ok").is_some(), "acknowledged: {}", lines[0]);
        self.snapshot = lines[1]["State"].clone();
        assert!(self.snapshot.is_object(), "snapshot: {}", lines[1]);
    }

    fn send(&mut self, request: &Request) {
        let mut line = serde_json::to_vec(request).unwrap();
        line.push(b'\n');
        self.stream.write_all(&line).unwrap();
    }

    /// The next `count` lines, turning the loop and rendering nothing.
    fn wait_for_lines(&mut self, f: &mut Fixture, count: usize) -> Vec<Value> {
        let mut lines = self.lines();
        let deadline = Instant::now() + Duration::from_secs(5);
        while lines.len() < count {
            let come = lines.len();
            assert!(Instant::now() < deadline, "only {come} of {count} lines");
            f.pump(1);
            lines.extend(self.lines());
        }
        assert_eq!(lines.len(), count);
        lines
    }

    /// Every line that has arrived, whole: a torn line fails the parse.
    fn lines(&mut self) -> Vec<Value> {
        self.stream.set_nonblocking(true).unwrap();
        let mut buf = [0u8; 65536];
        loop {
            match self.stream.read(&mut buf) {
                Ok(0) => panic!("the subscription closed"),
                Ok(n) => self.pending.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => panic!("ipc read error: {e}"),
            }
        }
        let mut lines = Vec::new();
        while let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            lines.push(serde_json::from_slice(&line[..end]).expect("a whole JSON line"));
        }
        lines
    }

    /// The state events that have arrived.
    fn events(&mut self) -> Vec<Value> {
        self.lines()
            .into_iter()
            .map(|line| {
                line.get("State")
                    .cloned()
                    .unwrap_or_else(|| panic!("not an event: {line}"))
            })
            .collect()
    }
}

fn title_of(event: &Value, array: &str) -> Value {
    event[array][0]["title"].clone()
}

type Start = fn(&mut Rig, &WlSurface);

fn start_glide(rig: &mut Rig, _: &WlSurface) {
    rig.f.state().with_output_state(|os| {
        os.momentum.velocity = pt(3000.0, 1500.0);
        os.momentum.coasting = true;
    });
}

fn start_keyboard_zoom_step(rig: &mut Rig, _: &WlSurface) {
    rig.f.state().execute_action(&Action::ZoomOut);
}

fn start_anchored_zoom(rig: &mut Rig, _: &WlSurface) {
    let output = rig.output.clone();
    let zoom = rig.f.state().zoom();
    let camera = crate::state::output_state(&output).camera;
    let screen = pt(600.0, 300.0);
    let canvas = pt(camera.x + screen.x / zoom, camera.y + screen.y / zoom);
    rig.f
        .state()
        .set_camera_anchor(&output, canvas, screen, zoom * 0.6);
}

fn start_camera_flight(rig: &mut Rig, _: &WlSurface) {
    let Ok(Response::Camera { x, y }) = dispatch(Request::Camera(None), rig.f.state()) else {
        panic!("a camera reply");
    };
    dispatch(Request::Camera(Some((x + 500.0, y - 300.0))), rig.f.state()).unwrap();
}

fn start_fit(rig: &mut Rig, surface: &WlSurface) {
    rig.f.state().execute_action(&Action::FitWindow);
    rig.f.double_roundtrip(rig.id);
    adopt_last_configure(&mut rig.f, rig.id, surface);
    tick_until_settled(&mut rig.f);
}

/// Frames until the motion has landed, returning how many gave an event.
fn run_until_landed(rig: &mut Rig, subscriber: &mut Subscriber, label: &str) -> usize {
    let mut events = 0;
    for _ in 0..MAX_TICKS {
        rig.frame();
        events += subscriber.events().len();
        if rig.landed() {
            return events;
        }
    }
    panic!("{label}: the motion did not land within {MAX_TICKS} frames");
}

#[test]
fn at_rest_after_a_motion_has_landed_nothing_is_sent_and_the_file_is_not_rewritten() {
    let motions: [(&str, Start); 5] = [
        ("momentum glide", start_glide),
        ("keyboard zoom step", start_keyboard_zoom_step),
        ("anchored zoom", start_anchored_zoom),
        ("camera flight", start_camera_flight),
        ("fit", start_fit),
    ];
    let views = [
        ("at the origin", pt(0.0, 0.0), 1.0),
        ("far out", pt(1e15, 1e15), 1.0),
        ("at a fractional zoom", pt(-300.0, 120.0), 0.73),
    ];
    for (motion, start) in motions {
        for (view, camera, zoom) in views {
            let label = format!("{motion} {view}");
            let mut rig = Rig::new();
            let surface = rig.map("w");
            park_view(&mut rig.f, camera, zoom);
            rig.pass();
            let mut subscriber = rig.subscribe();

            start(&mut rig, &surface);
            let moved = run_until_landed(&mut rig, &mut subscriber, &label);
            rig.pass();
            subscriber.events();
            assert!(moved > 0, "{label}: the motion moved nothing");
            assert!(rig.file().is_some(), "{label}: the file caught up");

            rig.forget_file();
            for _ in 0..30 {
                rig.frame();
            }
            assert!(subscriber.events().is_empty(), "{label}: an event at rest");
            assert!(rig.file().is_none(), "{label}: the file rewritten at rest");
        }
    }
}

#[test]
fn each_frame_of_a_glide_that_moves_the_camera_gives_one_event_and_the_last_matches_the_state_reply()
 {
    let mut rig = Rig::new();
    let surface = rig.map("w");
    rig.pass();
    let mut subscriber = rig.subscribe();
    start_glide(&mut rig, &surface);
    let mut moving_frames = 0;
    let mut last_event = None;

    for _ in 0..MAX_TICKS {
        let before = rig.view();
        rig.frame();
        let after = rig.view();
        let events = subscriber.events();
        assert_eq!(events.len(), usize::from(before != after));
        moving_frames += events.len();
        last_event = events.into_iter().last().or(last_event);
        if rig.landed() {
            break;
        }
    }

    assert!(moving_frames > 5, "the glide ran {moving_frames} frames");
    let last = last_event.unwrap();
    let reply = rig.state_reply();
    assert_eq!(last["camera"], reply["camera"]);
    assert_eq!(last["zoom"], reply["zoom"]);
}

#[derive(Clone, Copy)]
enum Kind {
    Canvas,
    Pinned,
    Fullscreen,
}

fn a_title_only_change_reaches_the_subscriber_but_not_the_file(kind: Kind, array: &str) {
    let mut rig = Rig::new();
    let surface = rig.map("w");
    rig.retitle(&surface, "old");
    let window = rig.window("w");
    match kind {
        Kind::Canvas => {}
        Kind::Pinned => rig.f.state().pin_window(&window).unwrap(),
        Kind::Fullscreen => {
            let output = rig.output.clone();
            rig.f.state().enter_fullscreen(&window, Some(output));
        }
    }
    rig.pass();
    let mut subscriber = rig.subscribe();
    assert_eq!(title_of(&subscriber.snapshot, array), "old");
    rig.forget_file();

    rig.retitle(&surface, "new");
    rig.pass();
    let events = subscriber.events();
    assert_eq!(events.len(), 1);
    assert_eq!(title_of(&events[0], array), "new");
    assert!(rig.file().is_none(), "the file was rewritten for a title");

    rig.map_bar("panel");
    rig.pass();
    let file = rig.file().expect("the next change the file carries");
    assert!(file.contains(r#""title":"new""#), "{file}");
}

#[test]
fn a_title_only_change_of_a_canvas_window_reaches_the_subscriber_but_not_the_file() {
    a_title_only_change_reaches_the_subscriber_but_not_the_file(Kind::Canvas, "windows");
}

#[test]
fn a_title_only_change_of_a_pinned_window_reaches_the_subscriber_but_not_the_file() {
    a_title_only_change_reaches_the_subscriber_but_not_the_file(Kind::Pinned, "pinned");
}

#[test]
fn a_title_only_change_of_a_fullscreen_window_reaches_the_subscriber_but_not_the_file() {
    a_title_only_change_reaches_the_subscriber_but_not_the_file(Kind::Fullscreen, "fullscreen");
}

#[test]
fn a_layer_replaced_by_one_of_another_namespace_reaches_the_subscriber_and_the_file() {
    let mut rig = Rig::new();
    let panel = rig.map_bar("panel");
    rig.pass();
    let mut subscriber = rig.subscribe();
    assert_eq!(subscriber.snapshot["layers"], json!(["panel"]));
    rig.forget_file();

    let layer = rig.f.client(rig.id).layer(&panel);
    layer.layer_surface.destroy();
    layer.surface.destroy();
    rig.f.roundtrip(rig.id);
    rig.map_bar("dock");
    rig.pass();

    let events = subscriber.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["layers"], json!(["dock"]));
    assert!(rig.file().unwrap().contains("layers=dock\n"));
}

#[test]
fn an_output_that_only_changes_its_logical_size_reaches_the_subscriber_with_the_new_size() {
    let mut rig = Rig::new();
    let second = rig.f.add_output(2, (1280, 720));
    rig.pass();
    let mut subscriber = rig.subscribe();

    let refresh = second.current_mode().unwrap().refresh;
    second.change_current_state(
        Some(Mode {
            size: (1600, 900).into(),
            refresh,
        }),
        None,
        None,
        None,
    );
    rig.f.state().output_geometry_changed(&second);
    rig.pass();

    let events = subscriber.events();
    assert_eq!(events.len(), 1);
    let size = events[0]["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|output| output["name"] == "HEADLESS-2")
        .map(|output| output["size"].clone());
    assert_eq!(size, Some(json!([1600, 900])));
}

#[test]
fn an_active_bookmark_that_changes_reaches_the_subscriber_with_the_camera_still() {
    let mut rig = Rig::new();
    park_view(&mut rig.f, pt(-960.0, -540.0), 1.0);
    rig.f.state().bookmarks.clear();
    crate::render::refresh_ext_workspaces(rig.f.state());
    rig.pass();
    let mut subscriber = rig.subscribe();
    assert_eq!(subscriber.snapshot["active_bookmark"], Value::Null);

    rig.f.state().bookmarks.insert("here".into(), [0.0, 0.0]);
    crate::render::refresh_ext_workspaces(rig.f.state());
    rig.pass();

    let events = subscriber.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["active_bookmark"], "here");
    assert_eq!(events[0]["camera"], subscriber.snapshot["camera"]);
}

#[test]
fn a_client_that_subscribes_before_a_pass_sees_a_change_is_sent_the_state_going_back() {
    let mut rig = Rig::new();
    let mut early = rig.subscribe();
    let home = early.snapshot["camera"].clone();

    rig.move_camera((700.0, 400.0));
    let mut late = rig.subscribe();
    assert_ne!(late.snapshot["camera"], home, "the snapshot has the change");
    rig.move_camera((0.0, 0.0));
    rig.pass();

    let events = late.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["camera"], home);
    let early_cameras: Vec<_> = early.events().iter().map(|e| e["camera"].clone()).collect();
    assert_eq!(early_cameras.last(), Some(&home));
}

#[test]
fn a_client_that_subscribes_at_rest_gets_its_snapshot_and_then_nothing_and_so_do_the_others() {
    let mut rig = Rig::new();
    let mut earlier = rig.subscribe();
    let mut joined = rig.subscribe();

    for _ in 0..3 {
        rig.frame();
    }

    assert!(earlier.events().is_empty());
    assert!(joined.events().is_empty());
}

#[test]
fn a_second_subscribe_on_one_connection_is_acknowledged_and_gets_one_event_per_change() {
    let mut rig = Rig::new();
    let mut subscriber = rig.subscribe();

    subscriber.subscribe(&mut rig.f);
    rig.move_camera((700.0, 400.0));
    rig.pass();

    assert_eq!(subscriber.events().len(), 1);
}

#[test]
fn with_the_socket_full_every_line_is_whole_across_a_repeated_subscribe() {
    let mut rig = Rig::new();
    let mut subscriber = rig.subscribe_with_huge_state();
    // Nobody reads: this event cannot fit the socket and stays pending, the next
    // one queues behind it, and the last change is one no pass has seen.
    rig.pass();
    rig.move_camera((700.0, 400.0));
    rig.pass();
    rig.move_camera((900.0, 100.0));

    subscriber.send(&Request::Subscribe);
    let lines = subscriber.wait_for_lines(&mut rig.f, 4);

    let acknowledgements = lines.iter().filter(|line| line.get("Ok").is_some()).count();
    assert_eq!(acknowledgements, 1);
    let reply = rig.state_reply();
    assert_eq!(lines.last().unwrap()["State"]["camera"], reply["camera"]);
}

#[test]
fn a_request_on_a_full_socket_is_answered_between_whole_events_in_the_order_things_happened() {
    let mut rig = Rig::new();
    let mut subscriber = rig.subscribe_with_huge_state();
    let (home, _) = rig.view();
    rig.pass();
    rig.move_camera((700.0, 400.0));
    rig.pass();
    let (before, _) = rig.view();

    subscriber.send(&Request::Layout { short: false });
    rig.f.pump(1);
    rig.move_camera((900.0, 100.0));
    rig.pass();
    let (after, _) = rig.view();

    let lines = subscriber.wait_for_lines(&mut rig.f, 4);
    assert_eq!(lines[0]["State"]["camera"], home);
    assert_eq!(lines[1]["State"]["camera"], before);
    assert!(lines[2]["Ok"].get("Layout").is_some(), "{}", lines[2]);
    assert_eq!(lines[3]["State"]["camera"], after);

    subscriber.send(&Request::Layout { short: false });
    let next = subscriber.wait_for_lines(&mut rig.f, 1);
    assert!(next[0]["Ok"].get("Layout").is_some(), "still served");
}

#[test]
fn an_event_queued_behind_a_reply_arrives_with_no_further_frame() {
    let mut rig = Rig::new();
    let mut subscriber = rig.subscribe_with_huge_state();
    subscriber.send(&Request::State);
    rig.f.pump(1);
    rig.move_camera((700.0, 400.0));
    rig.pass();
    let (moved, _) = rig.view();

    let lines = subscriber.wait_for_lines(&mut rig.f, 2);

    assert!(lines[0]["Ok"].get("State").is_some());
    assert_eq!(lines[1]["State"]["camera"], moved);
}

#[test]
fn a_subscriber_that_reads_late_gets_the_last_state_with_no_further_frame() {
    let mut rig = Rig::new();
    let mut subscriber = rig.subscribe_with_huge_state();
    rig.pass();
    rig.move_camera((700.0, 400.0));
    rig.pass();
    rig.move_camera((900.0, 100.0));
    rig.pass();
    let (last, _) = rig.view();

    let lines = subscriber.wait_for_lines(&mut rig.f, 2);

    assert_eq!(lines[1]["State"]["camera"], last);
}

#[test]
fn a_subscriber_that_reads_nothing_stays_connected_and_lets_the_loop_sleep() {
    let mut rig = Rig::new();
    let mut subscriber = rig.subscribe_with_huge_state();
    rig.pass();
    rig.f.pump(2);
    assert!(!loop_is_busy(&rig.f), "an event that waits for its reader");

    std::thread::sleep(WRITE_TIMEOUT);
    rig.f.pump(2);

    subscriber.wait_for_lines(&mut rig.f, 1);
    rig.f.pump(2);
    assert!(!loop_is_busy(&rig.f), "an event that is out");
}

#[test]
fn a_request_on_a_socket_that_has_been_full_for_long_gets_its_own_time() {
    let mut rig = Rig::new();
    let mut subscriber = rig.subscribe_with_huge_state();
    rig.pass();
    std::thread::sleep(WRITE_TIMEOUT);

    subscriber.send(&Request::Layout { short: false });
    rig.f.pump(3);

    let lines = subscriber.wait_for_lines(&mut rig.f, 2);
    assert!(lines[0].get("State").is_some());
    assert!(lines[1]["Ok"].get("Layout").is_some());
}

#[test]
fn a_frame_while_a_reply_waits_leaves_the_request_behind_it_to_be_answered() {
    let mut rig = Rig::new();
    let mut subscriber = rig.subscribe_with_huge_state();
    subscriber.send(&Request::State);
    subscriber.send(&Request::Layout { short: false });
    rig.f.pump(1);
    let begun = subscriber.lines();
    assert!(begun.is_empty(), "precondition: the reply is cut off");
    rig.move_camera((700.0, 400.0));
    rig.pass();

    let lines = subscriber.wait_for_lines(&mut rig.f, 3);

    assert!(lines[0]["Ok"].get("State").is_some());
    assert!(lines[1].get("State").is_some());
    assert!(lines[2]["Ok"].get("Layout").is_some());
}

#[test]
fn a_failed_state_file_write_is_retried_at_the_next_pass_with_no_further_change() {
    let mut rig = Rig::new();
    rig.forget_file();
    std::fs::create_dir(rig.file_path()).unwrap();

    rig.move_camera((700.0, 400.0));
    rig.pass();
    assert!(rig.file().is_none(), "a directory is in the way");

    std::fs::remove_dir(rig.file_path()).unwrap();
    rig.pass();

    assert!(rig.file().is_some());
}

#[test]
fn click_through_reaches_the_subscriber_after_its_key_and_after_msg() {
    for (kind, array) in [(Kind::Canvas, "windows"), (Kind::Pinned, "pinned")] {
        let mut rig = Rig::with_config("[keybindings]\n\"mod+c\" = \"toggle-click-through\"");
        let output = rig.output.clone();
        rig.f.state().active_outputs.insert(output);
        rig.map("w");
        if matches!(kind, Kind::Pinned) {
            let window = rig.window("w");
            rig.f.state().pin_window(&window).unwrap();
        }
        rig.pass();
        let mut subscriber = rig.subscribe();
        let on = |state: &Value| state[array][0]["click_through"].clone();
        assert_eq!(on(&subscriber.snapshot), false);

        let mut frame_after = |step: &dyn Fn(&mut Fixture), value: bool| {
            rig.f.state().redraws_needed.clear();
            step(&mut rig.f);
            assert!(
                !rig.f.state().redraws_needed.is_empty(),
                "no frame, so no event"
            );
            rig.pass();
            let events = subscriber.events();
            assert_eq!(events.len(), 1);
            assert_eq!(on(&events[0]), value, "{array}");
        };
        frame_after(&|f| combo(f, &[KEY_LEFTMETA, KEY_C]), true);
        frame_after(
            &|f| {
                let request = Request::ClickThrough {
                    window: None,
                    value: Some(false),
                };
                dispatch(request, f.state()).unwrap();
            },
            false,
        );
    }
}
