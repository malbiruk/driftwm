//! Suspend-flow conformance (§8): the `suspend-window` action, the
//! `suspend_on_close` conversion path, the mark lifecycle (with an injected
//! clock), the close/dismiss semantics on a suspended window, and the IPC
//! inventory. Unlike `suspended.rs`, these drive the *production* conversion
//! (`toplevel_destroyed`), not the test-only insertion hook.

use std::time::{Duration, Instant};

use driftwm::config::{Action, Config};
use driftwm::desktop_entry::{AppIdentity, DesktopEntryCache};
use driftwm::layout::snap::SnapRect;
use driftwm::window_ext::WindowExt;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Point, SERIAL_COUNTER, Size};

use crate::ipc::protocol::{Request, Response, WindowSelector};
use crate::state::{RelaunchCommand, StageWindow, SuspendedId};

use super::real::TempDir;
use super::relaunch::begin_window;
use super::{
    Fixture, TICK, config, keyboard_focus, map_window, server_surface, settle, window_by_app_id,
};

/// The default config plus an optional `[session]` / per-rule `suspend_on_close` body.
fn config_with(body: &str) -> Config {
    config(body)
}

fn origin_view(f: &mut Fixture) {
    f.state().set_camera(Point::from((0.0, 0.0)));
    f.state().with_output_state(|os| {
        os.zoom = 1.0;
        os.camera = Point::from((0.0, 0.0));
    });
}

/// Write `{stem}.desktop` files into `tmp` and seat them as the compositor's
/// desktop-entry cache, so those app_ids resolve to a launchable identity.
fn inject_cache(f: &mut Fixture, tmp: &TempDir, stems: &[&str]) {
    for stem in stems {
        let contents = format!("[Desktop Entry]\nType=Application\nName={stem}\nExec={stem}\n");
        std::fs::write(tmp.path().join(format!("{stem}.desktop")), contents).unwrap();
    }
    f.state().desktop_entry_cache = Some(DesktopEntryCache::new(vec![tmp.path().to_path_buf()]));
}

/// Map a client at `app_id`/`size` and park it at a known canvas position.
/// Returns the client-side surface (to destroy later) and the server window.
fn map_at(
    f: &mut Fixture,
    id: super::client::ClientId,
    app_id: &str,
    size: (u16, u16),
    pos: (i32, i32),
) -> (
    wayland_client::protocol::wl_surface::WlSurface,
    smithay::desktop::Window,
) {
    let surface = map_window(f, id, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(StageWindow::Client(window.clone()), Point::from(pos), true);
    (surface, window)
}

/// Client-initiated clean close, driven to the server.
fn client_close(
    f: &mut Fixture,
    id: super::client::ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
) {
    f.client(id).window(surface).destroy();
    f.roundtrip(id);
    f.dispatch();
}

/// The lone suspended stand-in on the stage, if any.
fn suspended_id(f: &mut Fixture) -> Option<SuspendedId> {
    f.state()
        .stage
        .windows()
        .find_map(|w| w.suspended().map(|s| s.id))
}

/// The `suspend-window` action converts the focused window into a stand-in in
/// place: same canvas rect, same z-slot, same `ElementId`, and the keyboard
/// focus intent moves onto the stand-in.
#[test]
fn explicit_suspend_converts_in_place() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (500, 500));
    origin_view(&mut f);

    // A second window on top so the target sits at z-slot 0 (not topmost).
    let id2 = f.add_client();
    let _top = map_window(&mut f, id2, "other", (200, 200));

    let eid = f.state().stage.id_of(&target).unwrap();
    let idx = f
        .state()
        .stage
        .windows()
        .position(|w| *w == target)
        .unwrap();

    // Focus the target without raising it, so the z-slot check is meaningful.
    let focus = server_surface(&target);
    let serial = SERIAL_COUNTER.next_serial();
    f.state()
        .set_window_focus(Some(crate::state::FocusTarget(focus)), serial);

    f.state().execute_action(&Action::SuspendWindow);
    // The action recorded a mark and asked the client to close.
    assert_eq!(f.state().debug_counters()["suspend_marks"], 1);
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("a suspended stand-in replaced the client");
    // Same slot + id.
    assert_eq!(
        f.state()
            .stage
            .windows()
            .position(|w| w.suspended().is_some()),
        Some(idx),
        "the stand-in kept the client's z-slot"
    );
    let elem = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    assert_eq!(
        f.state().stage.id_of(&elem),
        Some(eid),
        "ElementId preserved"
    );
    // Same footprint: the CSD body shrinks under the bar (position drops by the
    // bar, height loses it), so the outer bar+body still spans the (500,500)
    // 400x300 rect the live window had.
    let s = f.state().find_suspended(sid).unwrap();
    assert_eq!(
        f.state().stage.position_of(&elem),
        Some(Point::from((500, 525)))
    );
    assert_eq!(s.size.get(), Size::from((400, 275)));
    // Focus intent moved onto the stand-in; the mark was consumed.
    assert_eq!(f.state().gated_suspended_focus(), Some(sid));
    assert_eq!(f.state().debug_counters()["suspend_marks"], 0);

    f.state().dismiss_suspended(sid);
    close_client(&mut f, id2);
}

/// An SSD-origin window (a per-app `decoration = "server"` rule) suspends to a
/// barred stand-in — the bar it had stays, so the footprint is unchanged.
#[test]
fn ssd_suspend_keeps_the_bar() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config(
        "[[window_rules]]\napp_id = \"myapp\"\ndecoration = \"server\"\n",
    ));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (500, 500));
    origin_view(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);
    // Precondition: the live window carries a compositor bar.
    assert_eq!(
        f.state()
            .window_ssd_bar(&StageWindow::Client(target.clone())),
        25
    );

    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("a stand-in replaced the client");
    let s = f.state().find_suspended(sid).unwrap();
    assert!(!s.csd, "an SSD window suspends to an SSD-origin stand-in");
    let elem = StageWindow::Suspended(s.clone());
    assert_eq!(f.state().window_ssd_bar(&elem), 25);
    // An SSD origin keeps its content rect; the bar sits above it, unshrunk.
    assert_eq!(
        f.state().stage.position_of(&elem),
        Some(Point::from((500, 500)))
    );
    assert_eq!(s.size.get(), Size::from((400, 300)));
    // The visual frame includes the bar strip above the content.
    let frame = f.state().visual_frame_rect(&elem).unwrap();
    let bw = f.state().default_border_width() as f64;
    assert_eq!(frame.y_low, 500.0 - 25.0 - bw, "frame top includes the bar");

    f.state().dismiss_suspended(sid);
}

/// A CSD-origin window suspends to a barred stand-in whose body is shrunk under
/// the bar, so the outer footprint stays exactly where the live CSD window was
/// (no upward growth) even though the stand-in now carries a compositor bar.
#[test]
fn csd_suspend_yields_barred_stand_in_preserving_footprint() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config("[decorations]\ndefault_mode = \"client\"\n"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (500, 500));
    origin_view(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);
    // Precondition: the live CSD window has no compositor bar.
    assert_eq!(
        f.state()
            .window_ssd_bar(&StageWindow::Client(target.clone())),
        0
    );

    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("a stand-in replaced the client");
    let s = f.state().find_suspended(sid).unwrap();
    assert!(s.csd, "a CSD-origin stand-in records its origin");
    let elem = StageWindow::Suspended(s.clone());
    assert_eq!(f.state().window_ssd_bar(&elem), 25, "it is barred like any");
    // The body shrank under the bar: position drops by the bar, height loses it.
    assert_eq!(
        f.state().stage.position_of(&elem),
        Some(Point::from((500, 525)))
    );
    assert_eq!(s.size.get(), Size::from((400, 275)));
    // The outer footprint (bar + body) is exactly the original window rect.
    let frame = f.state().visual_frame_rect(&elem).unwrap();
    let bw = f.state().default_border_width() as f64;
    assert_eq!(frame.y_low, 500.0 - bw, "footprint top unchanged");
    assert_eq!(frame.y_high, 800.0 + bw, "footprint bottom unchanged");

    f.state().dismiss_suspended(sid);
}

/// A CSD window shorter than the bar clamps its stand-in body to 1px rather than
/// shrinking to zero/negative; the outer footprint then grows by the shortfall.
#[test]
fn csd_suspend_clamps_body_shorter_than_the_bar() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config("[decorations]\ndefault_mode = \"client\"\n"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let bar = f.state().config.decorations.title_bar_height;
    // A window shorter than the bar.
    let (surface, target) = map_at(&mut f, id, "myapp", (400, (bar - 5) as u16), (100, 100));
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("a stand-in replaced the client");
    let s = f.state().find_suspended(sid).unwrap();
    assert!(s.csd);
    assert_eq!(s.size.get().h, 1, "body clamps to 1px, not zero/negative");
    let elem = StageWindow::Suspended(s);
    assert_eq!(
        f.state().stage.position_of(&elem),
        Some(Point::from((100, 100 + bar))),
        "the body still sits a full bar below the original top"
    );
    f.state().dismiss_suspended(sid);
}

/// A window can be any size, but the stand-in it leaves is capped like a
/// resized one, at the window's top-left.
#[test]
fn suspending_a_window_past_the_stand_in_cap_leaves_a_capped_stand_in() {
    let tmp = TempDir::new();
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (30_000, 20_000), (100, 100));
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("a stand-in replaced the client");
    let s = f.state().find_suspended(sid).unwrap();
    let cap = crate::decorations::MAX_BUFFER_EXTENT;
    let frame = f.state().suspended_chrome().frame_size(s.size.get());
    assert_eq!((frame.w, frame.h), (cap, cap));
    let bar = f.state().config.decorations.title_bar_height;
    assert_eq!(
        f.state().stage.position_of(&StageWindow::Suspended(s)),
        Some(Point::from((100, 100 + bar)))
    );
    f.state().dismiss_suspended(sid);
}

/// Firing `suspend-window` again on a focused suspended window dismisses the
/// stand-in — the put-away gesture escalates, like a second close-button click.
#[test]
fn explicit_suspend_repeated_dismisses_the_stand_in() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (500, 500));
    origin_view(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, id, &surface);
    let sid = suspended_id(&mut f).expect("a suspended stand-in replaced the client");
    assert_eq!(f.state().gated_suspended_focus(), Some(sid));

    f.state().execute_action(&Action::SuspendWindow);
    assert!(
        f.state().find_suspended(sid).is_none(),
        "the second press dismissed the stand-in"
    );
    assert_eq!(f.state().stage.windows().count(), 0);
    assert_eq!(
        f.state().debug_counters()["suspend_marks"],
        0,
        "no new mark planted by the dismissing press"
    );
}

/// Tidy a leftover client so the fixture's baseline check passes.
fn close_client(f: &mut Fixture, id: super::client::ClientId) {
    let surface = f.client(id).state.windows[0].surface.clone();
    client_close(f, id, &surface);
}

/// Suspending a fullscreen window records the windowed (pre-fullscreen) rect,
/// not the fullscreen buffer the client still reports until it acks the exit.
#[test]
fn explicit_suspend_of_fullscreen_uses_windowed_rect() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    // No camera override: leaving the camera at its natural (output-aligned)
    // position keeps the fullscreen park a no-op, so the render-cache counters
    // return to baseline. This test only checks the stand-in's size.
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    // Enter fullscreen: geometry balloons to the output size (1920x1080).
    f.client(id).window(&surface).set_fullscreen(None);
    f.double_roundtrip(id);
    f.client(id).window(&surface).ack_last_and_commit();
    f.double_roundtrip(id);
    assert!(f.state().stage.has_fullscreen());

    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("fullscreen window suspended");
    assert_eq!(
        f.state().find_suspended(sid).unwrap().size.get(),
        Size::from((400, 275)),
        "the stand-in body is the windowed size shrunk under the bar, not the \
         fullscreen buffer"
    );
    assert!(
        !f.state().stage.has_fullscreen(),
        "fullscreen exited on suspend"
    );
    f.state().dismiss_suspended(sid);
}

/// A `suspend_on_close` (markless) conversion of a fullscreen self-close seats
/// the stand-in at the pre-fullscreen rect — position AND size — not the
/// fullscreen buffer parked at the camera origin.
#[test]
fn suspend_on_close_of_fullscreen_uses_windowed_rect() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    // No camera override, so the fullscreen park is a no-op and the render
    // counters return to baseline (mirrors the explicit-suspend fullscreen test).
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    // Enter fullscreen: geometry balloons to the output size.
    f.client(id).window(&surface).set_fullscreen(None);
    f.double_roundtrip(id);
    f.client(id).window(&surface).ack_last_and_commit();
    f.double_roundtrip(id);
    assert!(f.state().stage.has_fullscreen());

    // The client self-closes while fullscreen — no suspend/close action, so the
    // markless suspend_on_close path runs.
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("fullscreen self-close converted under the flag");
    let s = f.state().find_suspended(sid).unwrap();
    // CSD body shrunk under the bar; the outer footprint is the pre-fullscreen
    // (200,200) 400x300 rect, not the fullscreen buffer parked at the origin.
    assert_eq!(
        s.size.get(),
        Size::from((400, 275)),
        "the stand-in body is the windowed size shrunk under the bar"
    );
    let elem = StageWindow::Suspended(s);
    assert_eq!(
        f.state().stage.position_of(&elem),
        Some(Point::from((200, 225))),
        "the stand-in body sits below the pre-fullscreen top by the bar"
    );
    assert!(
        !f.state().stage.has_fullscreen(),
        "fullscreen state was torn down"
    );
    f.state().dismiss_suspended(sid);
}

/// A window with no `.desktop` entry can never relaunch, so `suspend-window`
/// falls back to a plain close (no stand-in, no mark left behind).
#[test]
fn suspend_without_desktop_entry_closes_plainly() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["something-else"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "unknown", (400, 300), (300, 300));
    origin_view(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    f.state().execute_action(&Action::SuspendWindow);
    assert_eq!(
        f.state().debug_counters()["suspend_marks"],
        0,
        "no mark for an unresolvable window"
    );
    client_close(&mut f, id, &surface);

    assert!(
        suspended_id(&mut f).is_none(),
        "no stand-in without an entry"
    );
    assert_eq!(f.state().stage.windows().count(), 0);
}

fn relaunch_command(words: &[&str]) -> RelaunchCommand {
    RelaunchCommand::new(words.iter().map(|w| w.to_string()).collect(), None)
        .expect("a runnable command")
}

/// The identity a stand-in gets from a relaunch command alone: the bare app_id
/// in every field.
fn bare_identity(app_id: &str) -> AppIdentity {
    AppIdentity {
        app_id: app_id.to_string(),
        desktop_id: app_id.to_string(),
        display_name: app_id.to_string(),
    }
}

fn frame_of(f: &mut Fixture, element: &StageWindow) -> (f64, f64, f64, f64) {
    let r = f.state().visual_frame_rect(element).unwrap();
    (r.x_low, r.y_low, r.x_high, r.y_high)
}

/// A relaunch command is enough to bring a window back, so one with no
/// `.desktop` entry still suspends: the stand-in covers its footprint, is named
/// by its app_id, and relaunching it runs the command.
#[test]
fn suspend_with_only_a_relaunch_command_leaves_a_stand_in_that_relaunches_it() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &[]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "noentry", (400, 300), (300, 300));
    origin_view(&mut f);
    let command = relaunch_command(&["noentry", "--resume"]);
    RelaunchCommand::set(&target, Some(command.clone()));
    let footprint = frame_of(&mut f, &StageWindow::Client(target.clone()));
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("a stand-in replaced the window");
    let s = f.state().find_suspended(sid).unwrap();
    assert_eq!(s.identity, bare_identity("noentry"));
    assert_eq!(*s.relaunch_command.borrow(), Some(command));
    assert_eq!(
        frame_of(&mut f, &StageWindow::Suspended(s)),
        footprint,
        "the stand-in covers the window's footprint"
    );

    f.state().take_relaunch_spawns_for_test();
    assert!(f.state().relaunch_suspended(sid));
    let spawned: Vec<String> = f
        .state()
        .take_relaunch_spawns_for_test()
        .into_iter()
        .map(|(command, _)| command)
        .collect();
    assert_eq!(spawned, ["'noentry' '--resume'"]);

    f.state().dismiss_suspended(sid);
}

/// `suspend_on_close` converts a client's own close of a window that has a
/// relaunch command but no `.desktop` entry.
#[test]
fn suspend_on_close_converts_a_window_with_only_a_relaunch_command() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(
        "[[window_rules]]\napp_id = \"noentry\"\nsuspend_on_close = true",
    ));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &[]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "noentry", (400, 300), (200, 200));
    origin_view(&mut f);
    let command = relaunch_command(&["noentry", "--resume"]);
    RelaunchCommand::set(&target, Some(command.clone()));

    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("the self-close converted");
    let s = f.state().find_suspended(sid).unwrap();
    assert_eq!(
        (s.identity.clone(), s.relaunch_command.borrow().clone()),
        (bare_identity("noentry"), Some(command))
    );
    f.state().dismiss_suspended(sid);
}

/// With no app_id there is nothing to name the stand-in or to match a returning
/// window against, so a relaunch command alone doesn't make it suspendable.
#[test]
fn suspend_with_a_relaunch_command_but_no_app_id_closes_plainly() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &[]);
    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_size(400, 300);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let target = f
        .state()
        .stage
        .windows()
        .find_map(|w| w.client().cloned())
        .unwrap();
    RelaunchCommand::set(&target, Some(relaunch_command(&["nameless"])));
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, id, &surface);

    assert!(
        suspended_id(&mut f).is_none(),
        "no stand-in without an app_id"
    );
    assert_eq!(f.state().stage.windows().count(), 0);
}

/// When a window has both, the `.desktop` entry still names the stand-in and
/// is its launch key, and the command rides along to run in its place.
#[test]
fn the_desktop_entry_names_a_stand_in_that_also_carries_a_relaunch_command() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    std::fs::write(
        tmp.path().join("org.example.Notes.desktop"),
        "[Desktop Entry]\nType=Application\nName=Notes\nExec=notes\nStartupWMClass=notes\n",
    )
    .unwrap();
    f.state().desktop_entry_cache = Some(DesktopEntryCache::new(vec![tmp.path().to_path_buf()]));
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "notes", (400, 300), (300, 300));
    origin_view(&mut f);
    let command = relaunch_command(&["notes", "--resume"]);
    RelaunchCommand::set(&target, Some(command.clone()));
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    f.state().execute_action(&Action::SuspendWindow);
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("a stand-in replaced the window");
    let s = f.state().find_suspended(sid).unwrap();
    let identity = AppIdentity {
        app_id: "notes".to_string(),
        desktop_id: "org.example.Notes".to_string(),
        display_name: "Notes".to_string(),
    };
    assert_eq!(
        (s.identity.clone(), s.relaunch_command.borrow().clone()),
        (identity, Some(command))
    );
    f.state().dismiss_suspended(sid);
}

/// A refused close (the client survives) lets the suspend mark lapse: a later
/// close is a plain close. The 10 s deadline is driven by the injected clock.
#[test]
fn suspend_mark_expires_then_close_is_plain() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (300, 300));
    origin_view(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    f.state().execute_action(&Action::SuspendWindow);
    assert_eq!(f.state().debug_counters()["suspend_marks"], 1);

    // The client refuses (dialog); the deadline passes.
    f.state()
        .sweep_marks(Instant::now() + Duration::from_secs(11));
    assert_eq!(
        f.state().debug_counters()["suspend_marks"],
        0,
        "mark lapsed"
    );

    // The eventual close is plain — no stand-in.
    client_close(&mut f, id, &surface);
    assert!(suspended_id(&mut f).is_none());
    assert_eq!(f.state().stage.windows().count(), 0);
}

/// Real-close marks share the same TTL: a refused `close-window` mark expires,
/// so a later client self-close still converts under `suspend_on_close`.
#[test]
fn real_close_mark_expires_allowing_conversion() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (300, 300));
    origin_view(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    // close-window sets a real-close mark; the client refuses to close.
    f.state().execute_action(&Action::CloseWindow);
    assert_eq!(f.state().debug_counters()["real_close_marks"], 1);

    f.state()
        .sweep_marks(Instant::now() + Duration::from_secs(11));
    assert_eq!(f.state().debug_counters()["real_close_marks"], 0);

    // A later client-initiated close now converts (the stale mark is gone).
    client_close(&mut f, id, &surface);
    assert!(
        suspended_id(&mut f).is_some(),
        "an expired real-close mark no longer forces a real close"
    );
    let sid = suspended_id(&mut f).unwrap();
    f.state().dismiss_suspended(sid);
}

/// With both marks live on a close-refusing window, the later command wins:
/// suspend-window escalated to close-window closes for real, and the reverse
/// order converts.
#[test]
fn later_mark_wins_when_both_are_live() {
    // suspend-window, refused, then close-window → real close.
    {
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config_with(""));
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &tmp, &["myapp"]);
        let id = f.add_client();
        let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (300, 300));
        origin_view(&mut f);
        let serial = SERIAL_COUNTER.next_serial();
        f.state().raise_and_focus(&target, serial);

        f.state().execute_action(&Action::SuspendWindow);
        f.state().execute_action(&Action::CloseWindow);
        client_close(&mut f, id, &surface);
        assert!(
            suspended_id(&mut f).is_none(),
            "the later close-window wins over the refused suspend"
        );
        assert_eq!(f.state().stage.windows().count(), 0);
    }
    // close-window, refused, then suspend-window → converts.
    {
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config_with(""));
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &tmp, &["myapp"]);
        let id = f.add_client();
        let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (300, 300));
        origin_view(&mut f);
        let serial = SERIAL_COUNTER.next_serial();
        f.state().raise_and_focus(&target, serial);

        f.state().execute_action(&Action::CloseWindow);
        f.state().execute_action(&Action::SuspendWindow);
        client_close(&mut f, id, &surface);
        let sid = suspended_id(&mut f).expect("the later suspend-window wins");
        f.state().dismiss_suspended(sid);
    }
}

/// `suspend_on_close` converts a client-initiated close (CSD X, in-app quit)
/// into a stand-in.
#[test]
fn suspend_on_close_client_self_close_converts() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, _target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);

    client_close(&mut f, id, &surface);
    let sid = suspended_id(&mut f).expect("client self-close converted under the flag");
    f.state().dismiss_suspended(sid);
}

/// A toplevel closed before its first buffer was never on screen and has no
/// rect to leave a stand-in at, so it closes plainly. A mapped window still
/// converts: `suspend_on_close_client_self_close_converts`.
#[test]
fn suspend_on_close_leaves_no_stand_in_for_a_window_closed_before_its_first_buffer() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let surface = begin_window(&mut f, id, "myapp");
    let window = window_by_app_id(&mut f, "myapp").expect("the toplevel is staged");
    assert!(
        window.geometry().size.is_empty(),
        "test setup bug: the toplevel must have no size yet"
    );

    client_close(&mut f, id, &surface);

    assert_eq!(
        suspended_id(&mut f),
        None,
        "a window never on screen must not leave a stand-in"
    );
}

/// A client that names its app only with its first buffer meets its `size`
/// rule on that commit: between the rule's two placement passes the window is
/// drawn at its spawn position but has settled nowhere, so it closes plainly
/// too.
#[test]
fn suspend_on_close_leaves_no_stand_in_for_a_window_closed_between_its_size_rules_passes() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(
        "[session]\nsuspend_on_close = true\n\
         [[window_rules]]\napp_id = \"myapp\"\nsize = [600, 400]",
    ));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let created = f.client(id).create_window();
    let surface = created.surface.clone();
    created.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_app_id("myapp");
    window.set_size(400, 300);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let window = window_by_app_id(&mut f, "myapp").expect("the toplevel is staged");
    assert!(
        !window.geometry().size.is_empty()
            && f.state().queues_geometry_request(&server_surface(&window)),
        "test setup bug: the window must be drawn and still waiting for the rule's pass"
    );

    client_close(&mut f, id, &surface);

    assert_eq!(
        suspended_id(&mut f),
        None,
        "a window with no settled rect must not leave a stand-in"
    );
}

/// The compositor-driven escape hatches — `close-window`, `msg close`, and
/// taskbar (foreign-toplevel) close — stay real closes even under the flag.
#[test]
fn suspend_on_close_compositor_closes_do_not_convert() {
    // close-window action.
    {
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &tmp, &["myapp"]);
        let id = f.add_client();
        let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
        origin_view(&mut f);
        let serial = SERIAL_COUNTER.next_serial();
        f.state().raise_and_focus(&target, serial);
        f.state().execute_action(&Action::CloseWindow);
        client_close(&mut f, id, &surface);
        assert!(
            suspended_id(&mut f).is_none(),
            "close-window is a real close"
        );
        assert_eq!(f.state().stage.windows().count(), 0);
    }
    // msg close.
    {
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &tmp, &["myapp"]);
        let id = f.add_client();
        let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
        origin_view(&mut f);
        let win_id = f.state().stage.id_of(&target).unwrap().0;
        let reply =
            crate::ipc::dispatch(Request::Close(Some(WindowSelector::Id(win_id))), f.state());
        assert!(matches!(reply, Ok(Response::Ok)));
        client_close(&mut f, id, &surface);
        assert!(suspended_id(&mut f).is_none(), "msg close is a real close");
        assert_eq!(f.state().stage.windows().count(), 0);
    }
    // Taskbar (foreign-toplevel) close.
    {
        use driftwm::protocols::foreign_toplevel::ForeignToplevelHandler;
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &tmp, &["myapp"]);
        let id = f.add_client();
        let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
        origin_view(&mut f);
        let server = server_surface(&target);
        f.state().close(server);
        client_close(&mut f, id, &surface);
        assert!(
            suspended_id(&mut f).is_none(),
            "a taskbar close is a real close"
        );
        assert_eq!(f.state().stage.windows().count(), 0);
    }
}

/// A dialog — a toplevel with a parent (dead or alive) — is ineligible, so its
/// close never leaves a dialog-shaped stand-in.
#[test]
fn suspend_on_close_dialog_with_parent_does_not_convert() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["parent", "dialog"]);
    // Parent + dialog share one client — a toplevel's parent must be its own
    // client's toplevel.
    let cid = f.add_client();
    let (parent_surface, parent) = map_at(&mut f, cid, "parent", (400, 300), (100, 100));
    let parent_toplevel = f.client(cid).window(&parent_surface).xdg_toplevel.clone();

    // A child toplevel that names `parent` before its first commit.
    let dialog = f.client(cid).create_window();
    let dsurface = dialog.surface.clone();
    dialog.set_app_id("dialog");
    dialog.set_parent(Some(&parent_toplevel));
    dialog.commit();
    f.roundtrip(cid);
    let dwin = f.client(cid).window(&dsurface);
    dwin.set_size(300, 200);
    dwin.attach_new_buffer();
    dwin.ack_last_and_commit();
    f.double_roundtrip(cid);
    origin_view(&mut f);

    client_close(&mut f, cid, &dsurface);
    assert!(
        f.state().stage.windows().all(|w| w.suspended().is_none()),
        "a dialog with a parent must not convert"
    );

    // The parent itself is eligible — close it for real so nothing leaks.
    f.state().mark_real_close(&parent);
    client_close(&mut f, cid, &parent_surface);
}

/// A dialog is ineligible for the explicit `suspend-window` action too:
/// focusing one and firing the action is a no-op, and `msg suspend` on it
/// returns an error (aligning the code with the docs).
#[test]
fn explicit_suspend_and_msg_suspend_refuse_dialog() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["parent", "dialog"]);
    let cid = f.add_client();
    let (parent_surface, parent) = map_at(&mut f, cid, "parent", (400, 300), (100, 100));
    let parent_toplevel = f.client(cid).window(&parent_surface).xdg_toplevel.clone();

    // A child toplevel that names `parent`.
    let dialog = f.client(cid).create_window();
    let dsurface = dialog.surface.clone();
    dialog.set_app_id("dialog");
    dialog.set_parent(Some(&parent_toplevel));
    dialog.commit();
    f.roundtrip(cid);
    let dwin = f.client(cid).window(&dsurface);
    dwin.set_size(300, 200);
    dwin.attach_new_buffer();
    dwin.ack_last_and_commit();
    f.double_roundtrip(cid);
    origin_view(&mut f);

    let dialog_win = window_by_app_id(&mut f, "dialog").unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&dialog_win, serial);

    // The explicit action refuses the focused dialog — no mark, no close.
    f.state().execute_action(&Action::SuspendWindow);
    assert_eq!(
        f.state().debug_counters()["suspend_marks"],
        0,
        "no mark recorded for a focused dialog"
    );

    // `msg suspend` on the dialog returns an error, not Ok.
    let dialog_id = f.state().stage.id_of(&dialog_win).unwrap().0;
    let reply = crate::ipc::dispatch(
        Request::Suspend(Some(WindowSelector::Id(dialog_id))),
        f.state(),
    );
    assert!(
        matches!(reply, Err(ref e) if e.contains("dialog")),
        "msg suspend on a dialog errors, got {reply:?}"
    );

    // Flag is off, so plain closes leave no stand-in.
    client_close(&mut f, cid, &dsurface);
    let _ = parent;
    client_close(&mut f, cid, &parent_surface);
    assert_eq!(f.state().stage.windows().count(), 0);
}

/// A per-window rule overrides the global flag both ways: off-rule beats
/// on-global (real close), on-rule beats off-global (convert).
#[test]
fn suspend_on_close_rule_override_wins() {
    // Rule off beats global on.
    {
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config_with(
            "[session]\nsuspend_on_close = true\n[[window_rules]]\napp_id = \"term\"\nsuspend_on_close = false",
        ));
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &tmp, &["term"]);
        let id = f.add_client();
        let (surface, _t) = map_at(&mut f, id, "term", (400, 300), (200, 200));
        origin_view(&mut f);
        client_close(&mut f, id, &surface);
        assert!(suspended_id(&mut f).is_none(), "rule off beats global on");
        assert_eq!(f.state().stage.windows().count(), 0);
    }
    // Rule on beats global off.
    {
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config_with(
            "[session]\nsuspend_on_close = false\n[[window_rules]]\napp_id = \"keepme\"\nsuspend_on_close = true",
        ));
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &tmp, &["keepme"]);
        let id = f.add_client();
        let (surface, _t) = map_at(&mut f, id, "keepme", (400, 300), (200, 200));
        origin_view(&mut f);
        client_close(&mut f, id, &surface);
        let sid = suspended_id(&mut f).expect("rule on beats global off");
        f.state().dismiss_suspended(sid);
    }
}

/// Terminal entries and widgets are ineligible for `suspend_on_close`.
#[test]
fn suspend_on_close_terminal_and_widget_ineligible() {
    // A Terminal=true entry fails resolution.
    {
        let tmp = TempDir::new();
        std::fs::write(
            tmp.path().join("shellapp.desktop"),
            "[Desktop Entry]\nType=Application\nName=Shell\nExec=shellapp\nTerminal=true\n",
        )
        .unwrap();
        let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
        f.add_output(1, (1920, 1080));
        f.state().desktop_entry_cache =
            Some(DesktopEntryCache::new(vec![tmp.path().to_path_buf()]));
        let id = f.add_client();
        let (surface, _t) = map_at(&mut f, id, "shellapp", (400, 300), (200, 200));
        origin_view(&mut f);
        client_close(&mut f, id, &surface);
        assert!(
            suspended_id(&mut f).is_none(),
            "Terminal=true is ineligible"
        );
        assert_eq!(f.state().stage.windows().count(), 0);
    }
    // A widget is ineligible.
    {
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config_with(
            "[session]\nsuspend_on_close = true\n[[window_rules]]\napp_id = \"panel\"\nwidget = true",
        ));
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &tmp, &["panel"]);
        let id = f.add_client();
        let (surface, _t) = map_at(&mut f, id, "panel", (400, 300), (200, 200));
        origin_view(&mut f);
        client_close(&mut f, id, &surface);
        assert!(suspended_id(&mut f).is_none(), "a widget is ineligible");
        assert_eq!(f.state().stage.windows().count(), 0);
    }
}

/// The markless geometry prefers a settled `stable_snap_rects` entry when the
/// live geometry shrank (foot's teardown), and trusts live otherwise.
#[test]
fn suspend_on_close_geometry_prefers_stable_when_live_shrinks() {
    // stable larger than live → the stand-in keeps the stable (settled) size.
    {
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &tmp, &["myapp"]);
        let id = f.add_client();
        let (surface, target) = map_at(&mut f, id, "myapp", (800, 600), (100, 100));
        origin_view(&mut f);
        seed_stable_rect(&mut f, &target, (100, 100), (900, 700));
        client_close(&mut f, id, &surface);
        let sid = suspended_id(&mut f).unwrap();
        assert_eq!(
            f.state().find_suspended(sid).unwrap().size.get(),
            Size::from((900, 675)),
            "a live shrink (800x600 < 900x700) falls back to the stable rect \
             (900x700), then the CSD body shrinks under the bar"
        );
        f.state().dismiss_suspended(sid);
    }
    // stable smaller than live → live is authoritative (cached rect is stale).
    {
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &tmp, &["myapp"]);
        let id = f.add_client();
        let (surface, target) = map_at(&mut f, id, "myapp", (800, 600), (100, 100));
        origin_view(&mut f);
        seed_stable_rect(&mut f, &target, (100, 100), (400, 300));
        client_close(&mut f, id, &surface);
        let sid = suspended_id(&mut f).unwrap();
        assert_eq!(
            f.state().find_suspended(sid).unwrap().size.get(),
            Size::from((800, 575)),
            "live (800x600) is trusted when not smaller than the stable rect, \
             then the CSD body shrinks under the bar"
        );
        f.state().dismiss_suspended(sid);
    }
}

/// Seed `stable_snap_rects` with the inflated frame for a body at `pos`/`size`,
/// matching `window_snap_rect`'s inflation (bar on y_low, border all sides).
fn seed_stable_rect(
    f: &mut Fixture,
    window: &smithay::desktop::Window,
    pos: (i32, i32),
    size: (i32, i32),
) {
    let bar = f
        .state()
        .window_ssd_bar(&StageWindow::Client(window.clone()));
    let surface = server_surface(window);
    let bw = f.state().window_border_width(&surface);
    let rect = SnapRect {
        x_low: (pos.0 - bw) as f64,
        x_high: (pos.0 + size.0 + bw) as f64,
        y_low: (pos.1 - bar - bw) as f64,
        y_high: (pos.1 + size.1 + bw) as f64,
    };
    f.state().stable_snap_rects.insert(surface.id(), rect);
}

/// `close-window` and `msg close` on a focused suspended window dismiss it.
#[test]
fn close_binding_and_msg_close_dismiss_suspended() {
    // close-window binding.
    {
        let mut f = Fixture::with_config(config_with(""));
        f.add_output(1, (1920, 1080));
        origin_view(&mut f);
        let sid = f.state().insert_suspended_for_test(
            1,
            Point::from((400, 300)),
            Size::from((300, 200)),
            "s",
            "S",
        );
        f.state().focus_and_raise_suspended(sid);
        assert_eq!(f.state().gated_suspended_focus(), Some(sid));
        f.state().execute_action(&Action::CloseWindow);
        assert!(
            f.state().find_suspended(sid).is_none(),
            "close-window dismissed the suspended window"
        );
    }
    // msg close by id.
    {
        let mut f = Fixture::with_config(config_with(""));
        f.add_output(1, (1920, 1080));
        origin_view(&mut f);
        let sid = f.state().insert_suspended_for_test(
            2,
            Point::from((400, 300)),
            Size::from((300, 200)),
            "s",
            "S",
        );
        let element = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
        let ipc_id = f.state().stage.id_of(&element).unwrap().0;
        let reply =
            crate::ipc::dispatch(Request::Close(Some(WindowSelector::Id(ipc_id))), f.state());
        assert!(matches!(reply, Ok(Response::Ok)));
        assert!(
            f.state().find_suspended(sid).is_none(),
            "msg close dismissed the suspended window"
        );
    }
}

/// The `suspend-window` action on a focused suspended window dismisses it —
/// including a materialized (restored) stand-in that never had a live client
/// this session.
#[test]
fn suspend_action_on_suspended_focus_dismisses() {
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);
    let sid = f.state().insert_suspended_for_test(
        1,
        Point::from((400, 300)),
        Size::from((300, 200)),
        "s",
        "S",
    );
    f.state().focus_and_raise_suspended(sid);

    f.state().execute_action(&Action::SuspendWindow);
    assert!(
        f.state().find_suspended(sid).is_none(),
        "the put-away press dismissed the stand-in"
    );
    assert_eq!(f.state().stage.windows().count(), 0);
    assert_eq!(f.state().debug_counters()["suspend_marks"], 0);
}

/// `fill-window` on a focused suspended window is a no-op: the action targets
/// `focused_window()`, which is `None` while a stand-in holds focus intent, so
/// the stand-in is never grown or repositioned.
#[test]
fn fill_action_on_suspended_focus_is_noop() {
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);
    let sid = f.state().insert_suspended_for_test(
        1,
        Point::from((400, 300)),
        Size::from((300, 200)),
        "s",
        "S",
    );
    f.state().focus_and_raise_suspended(sid);

    let elem = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    let before_count = f.state().stage.windows().count();
    let before_size = f.state().find_suspended(sid).unwrap().size.get();
    let before_pos = f.state().stage.position_of(&elem);

    f.state().execute_action(&Action::FillWindow);

    assert_eq!(
        f.state().find_suspended(sid).unwrap().size.get(),
        before_size,
        "stand-in not grown"
    );
    assert_eq!(
        f.state().stage.position_of(&elem),
        before_pos,
        "stand-in not moved"
    );
    assert_eq!(f.state().stage.windows().count(), before_count);

    f.state().dismiss_suspended(sid);
}

/// Fill state is cleared at suspend conversion, so it doesn't ride
/// `Stage::replace` into the stand-in and then the adopted window (which would
/// silently make the relaunched client `is_fill` with a stale pre-fill rect).
#[test]
fn suspend_clears_fill_state_through_adoption() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);

    // A filled window: a saved pre-fill rect on its stage entry. The viewport
    // rect is a non-degenerate stand-in — the conversion clears the whole field.
    let loc = f.state().stage.position_of(&target).unwrap();
    let output = f.state().active_output().expect("output").name();
    f.state().stage.set_fill(
        &target,
        driftwm::stage::FillSaved {
            pre_fill_position: Point::from((10, 10)),
            pre_fill_size: Size::from((100, 100)),
            viewport_bounds: driftwm::layout::snap::SnapRect {
                x_low: 0.0,
                x_high: 1920.0,
                y_low: 0.0,
                y_high: 1080.0,
            },
            viewport_output: output,
            filled_at: loc,
        },
    );
    assert!(f.state().stage.is_fill(&target));

    // Client self-close converts under the flag; the conversion clears fill.
    client_close(&mut f, id, &surface);
    let sid = suspended_id(&mut f).expect("converted");
    let stand_in = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    assert!(
        !f.state().stage.is_fill(&stand_in),
        "conversion cleared the fill state off the stand-in"
    );

    // Relaunch + identity-fallback adopt with a fresh client.
    assert!(f.state().relaunch_suspended(sid));
    let id2 = f.add_client();
    let surface2 = map_window(&mut f, id2, "myapp", (300, 200));
    let adopted = window_by_app_id(&mut f, "myapp").expect("adopted");
    assert!(
        !f.state().stage.is_fill(&adopted),
        "the adopted window did not inherit stale fill state"
    );

    // Flag is on, so a plain close would re-convert — close it for real.
    f.state().mark_real_close(&adopted);
    client_close(&mut f, id2, &surface2);
    assert_eq!(f.state().stage.windows().count(), 0);
}

/// The IPC inventory reports suspended windows with `suspended: true`, and a
/// focused stand-in is `windows[0]` / `is_focused` per the shared convention.
#[test]
fn inventory_reports_suspended_and_focused_convention() {
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    let cid = f.add_client();
    map_window(&mut f, cid, "live", (300, 200));
    origin_view(&mut f);
    let sid = f.state().insert_suspended_for_test(
        1,
        Point::from((600, 400)),
        Size::from((320, 240)),
        "susapp",
        "Sus App",
    );

    // Not focused: present with the flag, but not first.
    let inv = f.state().window_inventory();
    let sus = inv
        .iter()
        .find(|w| w.suspended)
        .expect("stand-in in inventory");
    assert_eq!(sus.app_id, "susapp");
    let bar = f.state().suspended_chrome().bar;
    assert_eq!(
        sus.size,
        [320, 240 + bar],
        "the inventory reports the stand-in's visible frame, not its stored body"
    );
    assert!(!sus.is_focused);

    // Focused: windows[0] and is_focused.
    f.state().focus_and_raise_suspended(sid);
    let inv = f.state().window_inventory();
    assert!(
        inv[0].suspended && inv[0].is_focused,
        "a focused stand-in leads the inventory"
    );

    f.state().dismiss_suspended(sid);
    close_client(&mut f, cid);
}

/// `msg focus` (no selector) reports a focused stand-in; `msg focus <id>`
/// navigates to one; `msg move` reads and writes its canvas position.
#[test]
fn ipc_focus_and_move_route_to_suspended() {
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);
    let sid = f.state().insert_suspended_for_test(
        7,
        Point::from((300, 200)),
        Size::from((320, 240)),
        "susapp",
        "Sus App",
    );
    let element = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    let ipc_id = f.state().stage.id_of(&element).unwrap().0;

    // msg focus <id> navigates to the stand-in and echoes its handle.
    let reply = crate::ipc::dispatch(Request::Focus(Some(WindowSelector::Id(ipc_id))), f.state());
    match reply {
        Ok(Response::Focused(Some(info))) => {
            assert_eq!(info.id, ipc_id);
            assert_eq!(info.app_id.as_deref(), Some("susapp"));
        }
        other => panic!("expected a Focused reply, got {other:?}"),
    }
    assert_eq!(f.state().gated_suspended_focus(), Some(sid));

    // A no-selector msg focus now reports the focused stand-in.
    let reply = crate::ipc::dispatch(Request::Focus(None), f.state());
    assert!(matches!(
        reply,
        Ok(Response::Focused(Some(info))) if info.id == ipc_id
    ));

    // msg move sets and reads back the canvas position.
    let reply = crate::ipc::dispatch(
        Request::Move {
            window: Some(WindowSelector::Id(ipc_id)),
            to: Some((1000, -500)),
        },
        f.state(),
    );
    assert!(matches!(reply, Ok(Response::Position { x: 1000, y: -500 })));
    let read = crate::ipc::dispatch(
        Request::Move {
            window: Some(WindowSelector::Id(ipc_id)),
            to: None,
        },
        f.state(),
    );
    assert!(matches!(read, Ok(Response::Position { x: 1000, y: -500 })));

    f.state().dismiss_suspended(sid);
}

/// `msg focus <id>` on a clipped stand-in during a zoom animation pans to it at
/// the zoom the view is heading to, so the zoom lands instead of freezing where
/// this frame caught it.
#[test]
fn ipc_focus_on_a_clipped_stand_in_during_a_zoom_out_lets_the_zoom_land() {
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);
    let sid = f.state().insert_suspended_for_test(
        7,
        Point::from((3000, 200)),
        Size::from((320, 240)),
        "susapp",
        "Sus App",
    );
    let element = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    let ipc_id = f.state().stage.id_of(&element).unwrap().0;
    let resting = f.state().zoom_target();

    f.state().execute_action(&Action::ZoomOut);
    let heading = f.state().zoom_target().expect("zoom-out armed a zoom");
    assert_ne!(Some(heading), resting, "the zoom target moved");
    f.state().tick_viewports(TICK);
    assert!(
        f.state().zoom() > heading,
        "precondition: the zoom is under way"
    );
    assert!(
        !f.state().window_fully_in_viewport(&element),
        "precondition: the stand-in is clipped"
    );

    let reply = crate::ipc::dispatch(Request::Focus(Some(WindowSelector::Id(ipc_id))), f.state());
    assert!(matches!(reply, Ok(Response::Focused(Some(_)))));
    settle(&mut f);
    assert_eq!(f.state().zoom(), heading, "the zoom-out landed");
    assert!(f.state().window_fully_in_viewport(&element));

    f.state().dismiss_suspended(sid);
}

/// `msg suspend <id>` reaches a window other than the currently-focused one.
#[test]
fn ipc_suspend_by_id_suspends_the_named_window_not_the_focused_one() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);

    // A different window holds focus; `msg suspend <id>` must still reach
    // `myapp`, not the focused one.
    let id2 = f.add_client();
    map_window(&mut f, id2, "other", (200, 200));
    let other = window_by_app_id(&mut f, "other").unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&other, serial);

    let win_id = f.state().stage.id_of(&target).unwrap().0;
    let reply = crate::ipc::dispatch(
        Request::Suspend(Some(WindowSelector::Id(win_id))),
        f.state(),
    );
    assert!(matches!(reply, Ok(Response::Ok)));
    assert_eq!(
        f.state().debug_counters()["suspend_marks"],
        1,
        "the selected window was marked, not the previously-focused one"
    );

    client_close(&mut f, id, &surface);
    let sid = suspended_id(&mut f).expect("myapp converted");
    assert_eq!(
        f.state().find_suspended(sid).unwrap().identity.app_id,
        "myapp"
    );

    f.state().dismiss_suspended(sid);
    close_client(&mut f, id2);
}

/// `msg suspend <id>` of a window without focus leaves focus alone: the
/// focused window keeps the keyboard and the active look, through the
/// suspend and the close that converts the target.
#[test]
fn ipc_suspend_of_an_unfocused_window_leaves_focus_where_it_was() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);
    let id2 = f.add_client();
    map_window(&mut f, id2, "other", (200, 200));
    let other = window_by_app_id(&mut f, "other").unwrap();
    f.state()
        .raise_and_focus(&other, SERIAL_COUNTER.next_serial());
    let focus_unchanged = |f: &mut Fixture| {
        keyboard_focus(f) == Some(server_surface(&other))
            && super::is_activated(&other)
            && f.state().gated_suspended_focus().is_none()
    };
    assert!(
        focus_unchanged(&mut f),
        "test setup bug: the other window must hold focus"
    );

    let win_id = f.state().stage.id_of(&target).unwrap().0;
    let reply = crate::ipc::dispatch(
        Request::Suspend(Some(WindowSelector::Id(win_id))),
        f.state(),
    );
    assert!(matches!(reply, Ok(Response::Ok)), "got {reply:?}");
    assert!(
        focus_unchanged(&mut f),
        "the suspend must leave focus and the active window as they were"
    );

    client_close(&mut f, id, &surface);
    let sid = suspended_id(&mut f).expect("myapp converted");
    assert!(
        focus_unchanged(&mut f),
        "the conversion must leave focus and the active window as they were"
    );

    f.state().dismiss_suspended(sid);
    close_client(&mut f, id2);
}

/// `msg suspend` of the focused window sends focus where its converting close
/// does under the `suspend-window` binding: onto its stand-in.
#[test]
fn ipc_suspend_of_the_focused_window_hands_focus_to_its_stand_in() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id2 = f.add_client();
    map_window(&mut f, id2, "other", (200, 200));
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);
    f.state()
        .raise_and_focus(&target, SERIAL_COUNTER.next_serial());
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&target)),
        "test setup bug: the target must hold focus"
    );

    let reply = crate::ipc::dispatch(Request::Suspend(None), f.state());
    assert!(matches!(reply, Ok(Response::Ok)), "got {reply:?}");
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("myapp converted");
    assert_eq!(
        f.state().gated_suspended_focus(),
        Some(sid),
        "focus must move onto the stand-in, as the binding's does"
    );

    f.state().dismiss_suspended(sid);
    close_client(&mut f, id2);
}

/// A pinned window lands back on the canvas before its stand-in is made. When
/// `msg suspend` names one that does not have focus, that landing must not
/// take the active look off the window that does.
#[test]
fn ipc_suspend_of_an_unfocused_pinned_window_keeps_the_focused_one_active() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);
    f.state().pin_window(&target).unwrap();
    let id2 = f.add_client();
    map_window(&mut f, id2, "other", (200, 200));
    let other = window_by_app_id(&mut f, "other").unwrap();
    f.state()
        .raise_and_focus(&other, SERIAL_COUNTER.next_serial());
    assert!(
        super::is_activated(&other) && f.state().is_pinned(&target),
        "test setup bug: the focused window must be active and the target pinned"
    );

    let win_id = f.state().stage.id_of(&target).unwrap().0;
    let reply = crate::ipc::dispatch(
        Request::Suspend(Some(WindowSelector::Id(win_id))),
        f.state(),
    );
    assert!(matches!(reply, Ok(Response::Ok)), "got {reply:?}");
    assert!(
        super::is_activated(&other),
        "the focused window must stay active"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&other)),
        "the focused window must keep the keyboard"
    );

    client_close(&mut f, id, &surface);
    let sid = suspended_id(&mut f).expect("myapp converted");
    f.state().dismiss_suspended(sid);
    close_client(&mut f, id2);
}

/// Map `myapp`, let `hold` take the keyboard from it, then `msg suspend` it by
/// id. The selector names the target, so the keyboard's owner has no say: the
/// reply is Ok, the target alone is marked, and its close leaves its stand-in.
fn assert_ipc_suspend_reaches_its_target_without_the_keyboard(hold: fn(&mut Fixture)) {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);
    hold(&mut f);
    assert_ne!(
        keyboard_focus(&mut f),
        Some(server_surface(&target)),
        "test setup bug: the target must not hold the keyboard"
    );

    let win_id = f.state().stage.id_of(&target).unwrap().0;
    let reply = crate::ipc::dispatch(
        Request::Suspend(Some(WindowSelector::Id(win_id))),
        f.state(),
    );
    assert!(matches!(reply, Ok(Response::Ok)), "got {reply:?}");
    assert_eq!(
        f.state().debug_counters()["suspend_marks"],
        1,
        "the named window must be marked for a stand-in"
    );

    client_close(&mut f, id, &surface);
    let stand_ins: Vec<_> = f
        .state()
        .stage
        .windows()
        .filter_map(|w| w.suspended().map(|s| s.identity.app_id.clone()))
        .collect();
    assert_eq!(
        stand_ins,
        ["myapp"],
        "the close must leave exactly the target's stand-in"
    );
    let sid = suspended_id(&mut f).unwrap();
    f.state().dismiss_suspended(sid);
}

#[test]
fn ipc_suspend_reaches_its_target_while_the_session_is_locked() {
    assert_ipc_suspend_reaches_its_target_without_the_keyboard(|f| {
        let output = f.state().active_output().unwrap();
        let locker = f.add_client();
        f.client(locker).lock_session();
        f.roundtrip(locker);
        super::session_lock::confirm_lock(f, locker, &output);
    });
}

#[test]
fn ipc_suspend_reaches_its_target_while_an_exclusive_layer_holds_the_keyboard() {
    assert_ipc_suspend_reaches_its_target_without_the_keyboard(|f| {
        use wayland_protocols_wlr::layer_shell::v1::client::{
            zwlr_layer_shell_v1, zwlr_layer_surface_v1,
        };
        let launcher = f.add_client();
        let created =
            f.client(launcher)
                .create_layer(None, zwlr_layer_shell_v1::Layer::Overlay, "launcher");
        let surface = created.surface.clone();
        created.set_configure_props(super::client::LayerConfigureProps {
            size: Some((400, 300)),
            kb_interactivity: Some(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive),
            ..Default::default()
        });
        created.commit();
        f.roundtrip(launcher);
        let layer = f.client(launcher).layer(&surface);
        layer.set_size(400, 300);
        layer.attach_new_buffer();
        layer.ack_last_and_commit();
        f.double_roundtrip(launcher);
    });
}

/// Make `surface`'s window fullscreen and adopt the fullscreen size, so the
/// client reports the whole screen as its geometry.
fn fullscreen_and_adopt(
    f: &mut Fixture,
    id: super::client::ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
) {
    f.client(id).window(surface).set_fullscreen(None);
    f.double_roundtrip(id);
    super::adopt_last_configure(f, id, surface);
    f.double_roundtrip(id);
}

/// A fullscreen target is suspended at the windowed rect its fullscreen exit
/// restores, not at the screen-sized buffer it still reports.
#[test]
fn ipc_suspend_of_a_fullscreen_window_leaves_its_stand_in_at_its_windowed_rect() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);
    let windowed = f
        .state()
        .visual_frame_rect(&StageWindow::Client(target.clone()))
        .unwrap();
    fullscreen_and_adopt(&mut f, id, &surface);
    assert!(
        f.state().stage.is_fullscreen(&target) && target.geometry().size.w == 1920,
        "test setup bug: the target must be fullscreen at the screen's size"
    );

    let win_id = f.state().stage.id_of(&target).unwrap().0;
    let reply = crate::ipc::dispatch(
        Request::Suspend(Some(WindowSelector::Id(win_id))),
        f.state(),
    );
    assert!(matches!(reply, Ok(Response::Ok)), "got {reply:?}");
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("myapp converted");
    let stand_in = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    let frame = f.state().visual_frame_rect(&stand_in).unwrap();
    assert_eq!(
        (frame.x_low, frame.y_low, frame.x_high, frame.y_high),
        (
            windowed.x_low,
            windowed.y_low,
            windowed.x_high,
            windowed.y_high
        ),
        "the stand-in must cover the window's windowed footprint"
    );
    f.state().dismiss_suspended(sid);
}

/// Suspending one window leaves another's fullscreen alone, even on the
/// output the suspend is asked from.
#[test]
fn ipc_suspend_leaves_another_windows_fullscreen_on_the_active_output() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);
    let gid = f.add_client();
    let (game_surface, game) = map_at(&mut f, gid, "game", (800, 600), (900, 300));
    fullscreen_and_adopt(&mut f, gid, &game_surface);
    assert!(
        f.state().is_fullscreen() && f.state().stage.is_fullscreen(&game),
        "test setup bug: the other window must be fullscreen on the active output"
    );

    let win_id = f.state().stage.id_of(&target).unwrap().0;
    let reply = crate::ipc::dispatch(
        Request::Suspend(Some(WindowSelector::Id(win_id))),
        f.state(),
    );
    assert!(matches!(reply, Ok(Response::Ok)), "got {reply:?}");
    assert!(
        f.state().stage.is_fullscreen(&game),
        "the other window must stay fullscreen"
    );

    client_close(&mut f, id, &surface);
    let sid = suspended_id(&mut f).expect("the target must still leave its stand-in");
    f.state().dismiss_suspended(sid);
}

/// A toplevel can carry its app_id before its first buffer, so a selector
/// reaches it while it has no size or position to leave a stand-in at. `msg
/// suspend` refuses it without marking it or moving the keyboard, and once the
/// window is on screen suspends it to the footprint it was placed at.
#[test]
fn ipc_suspend_refuses_a_window_that_is_not_on_screen_yet() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);

    let id2 = f.add_client();
    map_window(&mut f, id2, "other", (200, 200));
    let other = window_by_app_id(&mut f, "other").unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&other, serial);

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("myapp");
    window.commit();
    f.roundtrip(id);
    let target = window_by_app_id(&mut f, "myapp").unwrap();
    let win_id = f.state().stage.id_of(&target).unwrap().0;
    let suspend = |f: &mut Fixture| {
        crate::ipc::dispatch(
            Request::Suspend(Some(WindowSelector::Id(win_id))),
            f.state(),
        )
    };
    let marks = |f: &mut Fixture| {
        let counters = f.state().debug_counters();
        (counters["suspend_marks"], counters["real_close_marks"])
    };
    let marks_before = marks(&mut f);

    let reply = suspend(&mut f);
    assert!(reply.is_err(), "got {reply:?}");
    assert_eq!(
        marks(&mut f),
        marks_before,
        "neither a suspend nor a real close was marked"
    );
    assert_eq!(
        keyboard_focus(&mut f),
        Some(server_surface(&other)),
        "the keyboard stayed where it was"
    );

    let window = f.client(id).window(&surface);
    window.set_size(400, 300);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let footprint = f
        .state()
        .visual_frame_rect(&StageWindow::Client(target))
        .unwrap();

    assert!(matches!(suspend(&mut f), Ok(Response::Ok)));
    client_close(&mut f, id, &surface);
    let sid = suspended_id(&mut f).expect("myapp converted");
    let stand_in = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    let frame = f.state().visual_frame_rect(&stand_in).unwrap();
    assert_eq!(
        (frame.x_low, frame.y_low, frame.x_high, frame.y_high),
        (
            footprint.x_low,
            footprint.y_low,
            footprint.x_high,
            footprint.y_high
        ),
        "the stand-in covers the footprint the window was placed at"
    );

    f.state().dismiss_suspended(sid);
    close_client(&mut f, id2);
}

/// `msg suspend` rejects a widget (nothing to leave a stand-in for) and a
/// selector that already names a suspended stand-in (no client left to close).
#[test]
fn ipc_suspend_rejects_widget_and_already_suspended() {
    // Widget.
    {
        let mut f = Fixture::with_config(config_with(
            "[[window_rules]]\napp_id = \"panel\"\nwidget = true",
        ));
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        let (surface, target) = map_at(&mut f, id, "panel", (400, 300), (200, 200));
        origin_view(&mut f);
        let win_id = f.state().stage.id_of(&target).unwrap().0;
        let reply = crate::ipc::dispatch(
            Request::Suspend(Some(WindowSelector::Id(win_id))),
            f.state(),
        );
        assert!(reply.is_err(), "a widget cannot be suspended");
        client_close(&mut f, id, &surface);
    }
    // Already suspended.
    {
        let mut f = Fixture::with_config(config_with(""));
        f.add_output(1, (1920, 1080));
        origin_view(&mut f);
        let sid = f.state().insert_suspended_for_test(
            1,
            Point::from((300, 200)),
            Size::from((320, 240)),
            "s",
            "S",
        );
        let element = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
        let ipc_id = f.state().stage.id_of(&element).unwrap().0;
        let reply = crate::ipc::dispatch(
            Request::Suspend(Some(WindowSelector::Id(ipc_id))),
            f.state(),
        );
        assert!(
            reply.is_err(),
            "an already-suspended stand-in cannot be re-suspended"
        );
        f.state().dismiss_suspended(sid);
    }
}

/// `screenshot all` frames suspended stand-ins: a mix of live + suspended far
/// apart yields a region covering both, and an all-suspended canvas resolves a
/// valid region instead of erroring "no windows to capture".
#[test]
fn screenshot_all_frames_suspended_windows() {
    use crate::ipc::protocol::ScreenshotTarget;

    // Mixed: a live client far left, a stand-in far right.
    {
        let mut f = Fixture::with_config(config_with(""));
        f.add_output(1, (1920, 1080));
        let cid = f.add_client();
        map_window(&mut f, cid, "live", (300, 200));
        let live = window_by_app_id(&mut f, "live").unwrap();
        origin_view(&mut f);
        f.state()
            .map_window(StageWindow::Client(live), Point::from((-2000, 0)), true);
        let sid = f.state().insert_suspended_for_test(
            1,
            Point::from((2000, 0)),
            Size::from((300, 200)),
            "sus",
            "Sus",
        );

        let (region, isolate) =
            crate::ipc::resolve_screenshot_region(&ScreenshotTarget::All, f.state()).unwrap();
        assert!(isolate.is_none(), "an `all` capture composes every window");
        assert!(
            region.loc.x <= -2000,
            "region reaches the live client at the left: {region:?}"
        );
        assert!(
            region.loc.x + region.size.w >= 2300,
            "region reaches the stand-in at the right: {region:?}"
        );

        f.state().dismiss_suspended(sid);
        close_client(&mut f, cid);
    }
    // All-suspended canvas: a valid region, not an error.
    {
        let mut f = Fixture::with_config(config_with(""));
        f.add_output(1, (1920, 1080));
        origin_view(&mut f);
        let sid = f.state().insert_suspended_for_test(
            1,
            Point::from((100, 100)),
            Size::from((300, 200)),
            "sus",
            "Sus",
        );
        let resolved = crate::ipc::resolve_screenshot_region(&ScreenshotTarget::All, f.state());
        assert!(
            resolved.is_ok(),
            "an all-suspended canvas frames the stand-ins, got {resolved:?}"
        );
        f.state().dismiss_suspended(sid);
    }
}

/// `msg screenshot window` resolves a suspended stand-in by id: a non-empty
/// region and a suspended isolate target (docs promise suspended ids screenshot).
#[test]
fn screenshot_window_resolves_suspended_by_id() {
    use crate::ipc::protocol::ScreenshotTarget;

    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    origin_view(&mut f);
    let sid = f.state().insert_suspended_for_test(
        7,
        Point::from((300, 200)),
        Size::from((320, 240)),
        "sus",
        "Sus",
    );
    let element = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    let ipc_id = f.state().stage.id_of(&element).unwrap().0;

    let (region, isolate) = crate::ipc::resolve_screenshot_region(
        &ScreenshotTarget::Window {
            window: Some(WindowSelector::Id(ipc_id)),
        },
        f.state(),
    )
    .unwrap();
    assert!(
        region.size.w > 0 && region.size.h > 0,
        "non-empty region: {region:?}"
    );
    assert!(
        matches!(isolate, Some(StageWindow::Suspended(ref s)) if s.id == sid),
        "the isolate target is the stand-in"
    );

    f.state().dismiss_suspended(sid);
}

/// Client unmap: attach a null buffer and commit, then let the server's
/// refresh/frame logic run — mirroring the unmap-before-destroy teardown some
/// toolkits perform (a null-buffer commit that resets the xdg role) with server
/// work landing between the unmap and the destroys.
fn client_unmap(
    f: &mut Fixture,
    id: super::client::ClientId,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
) {
    f.client(id).window(surface).attach_null();
    f.client(id).window(surface).commit();
    f.roundtrip(id);
    f.dispatch();
}

/// `suspend_on_close` converts a client that unmaps its toplevel before
/// destroying it (a null-buffer commit that resets the xdg role, wiping
/// app_id / geometry). The pre-unmap snapshot carries the origin decoration
/// mode, so the stand-in reassembles with the right geometry either way.
#[test]
fn suspend_on_close_converts_on_unmap_before_destroy() {
    // SSD origin: the stand-in carries a bar.
    {
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config(
            "[session]\nsuspend_on_close = true\n[[window_rules]]\napp_id = \"myapp\"\ndecoration = \"server\"\n",
        ));
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &tmp, &["myapp"]);
        let id = f.add_client();
        let (surface, _target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
        origin_view(&mut f);

        client_unmap(&mut f, id, &surface);
        client_close(&mut f, id, &surface);

        let sid = suspended_id(&mut f).expect("unmap-then-destroy converted under the flag");
        let s = f.state().find_suspended(sid).unwrap();
        assert!(!s.csd, "an SSD-origin stand-in records its origin");
        let elem = StageWindow::Suspended(s.clone());
        assert_eq!(
            f.state().stage.position_of(&elem),
            Some(Point::from((200, 200))),
            "the stand-in sits at the pre-unmap position"
        );
        assert_eq!(
            s.size.get(),
            Size::from((400, 300)),
            "the pre-unmap body size"
        );
        f.state().dismiss_suspended(sid);
    }
    // CSD origin: the stand-in records its origin (still barred, body shrunk).
    {
        let tmp = TempDir::new();
        let mut f = Fixture::with_config(config(
            "[session]\nsuspend_on_close = true\n[decorations]\ndefault_mode = \"client\"\n",
        ));
        f.add_output(1, (1920, 1080));
        inject_cache(&mut f, &tmp, &["myapp"]);
        let id = f.add_client();
        let (surface, _target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
        origin_view(&mut f);

        client_unmap(&mut f, id, &surface);
        client_close(&mut f, id, &surface);

        let sid = suspended_id(&mut f).expect("unmap-then-destroy converted under the flag");
        let s = f.state().find_suspended(sid).unwrap();
        assert!(s.csd, "a CSD-origin stand-in records its origin");
        f.state().dismiss_suspended(sid);
    }
}

/// The unmap wipes the window's own app_id, so a window that comes back only
/// through its relaunch command is named from the pre-unmap snapshot, and still
/// converts.
#[test]
fn suspend_on_close_converts_a_command_only_window_that_unmaps_before_destroy() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(
        "[[window_rules]]\napp_id = \"noentry\"\nsuspend_on_close = true",
    ));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &[]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "noentry", (400, 300), (200, 200));
    origin_view(&mut f);
    let command = relaunch_command(&["noentry", "--resume"]);
    RelaunchCommand::set(&target, Some(command.clone()));

    client_unmap(&mut f, id, &surface);
    assert_eq!(
        target.app_id_or_class(),
        None,
        "precondition: the unmap wiped the window's app_id"
    );
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("unmap-then-destroy converted");
    let s = f.state().find_suspended(sid).unwrap();
    assert_eq!(
        (s.identity.clone(), s.relaunch_command.borrow().clone()),
        (bare_identity("noentry"), Some(command))
    );
    f.state().dismiss_suspended(sid);
}

/// An app that unmaps to hide and remaps to show (a null-buffer commit followed
/// by a fresh buffer) never leaves a stand-in: the unmap alone does not convert,
/// the remap drops the snapshot, and the live window is still on the stage.
#[test]
fn unmap_then_remap_does_not_convert_or_leak() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, _target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);

    // Unmap: a snapshot is stashed, but no conversion happens without a destroy.
    client_unmap(&mut f, id, &surface);
    assert!(
        suspended_id(&mut f).is_none(),
        "an unmap alone leaves no stand-in"
    );
    assert_eq!(
        f.state().debug_counters()["unmap_snapshots"],
        1,
        "the unmap stashed a snapshot"
    );

    // Remap: re-ack the role's fresh initial configure, attach a buffer, commit.
    // (The role reset wiped the app_id server-side; the client library doesn't
    // re-send it, so the remapped window is identified by its live stage entry,
    // not app_id.)
    let window = f.client(id).window(&surface);
    window.set_size(400, 300);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    assert_eq!(
        f.state().debug_counters()["unmap_snapshots"],
        0,
        "the remap dropped the stale snapshot"
    );
    assert!(suspended_id(&mut f).is_none(), "no stand-in after a remap");
    let live = f
        .state()
        .stage
        .windows()
        .find_map(|w| w.client().cloned())
        .expect("the remapped window is live on the stage, not converted");

    // A real close for cleanup (the flag is on, so mark it).
    f.state().mark_real_close(&live);
    client_close(&mut f, id, &surface);
    assert_eq!(f.state().stage.windows().count(), 0);
}

/// A crash — the client connection drops without an orderly toplevel destroy —
/// still converts under `suspend_on_close`: smithay fires the destroy handler on
/// disconnect too, so the crash promise holds (no unmap, no mark, live geometry
/// seats the stand-in).
#[test]
fn suspend_on_close_converts_on_client_crash() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (_surface, _target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);

    // Abrupt disconnect: no unmap, no mark — the socket just closes.
    f.kill_client(id);
    f.pump(10);

    let sid = suspended_id(&mut f).expect("a crash converted under the flag");
    let s = f.state().find_suspended(sid).unwrap();
    assert_eq!(s.identity.app_id, "myapp");
    let elem = StageWindow::Suspended(s.clone());
    // CSD body shrinks under the bar; the outer footprint is the crashed
    // window's (200,200) 400x300 rect.
    assert_eq!(
        f.state().stage.position_of(&elem),
        Some(Point::from((200, 225))),
        "the stand-in sits at the crashed window's rect"
    );
    assert_eq!(s.size.get(), Size::from((400, 275)));
    f.state().dismiss_suspended(sid);
}

/// A `suspend-window` mark on a client that then unmaps before destroying still
/// converts, seating the stand-in at the MARK's rect (marks decide first, so the
/// unmap snapshot never supplies the geometry) — the suspend-mark counterpart to
/// the real-close ordering below.
#[test]
fn suspend_mark_wins_over_unmap_before_destroy() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with(""));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    // suspend-window plants a mark capturing the (200,200) + (400,300) rect.
    f.state().execute_action(&Action::SuspendWindow);
    assert_eq!(f.state().debug_counters()["suspend_marks"], 1);

    // The client unmaps (role reset wipes live geometry) then destroys.
    client_unmap(&mut f, id, &surface);
    client_close(&mut f, id, &surface);

    let sid = suspended_id(&mut f).expect("the suspend mark converted the unmap-then-destroy");
    let s = f.state().find_suspended(sid).unwrap();
    let elem = StageWindow::Suspended(s.clone());
    // The mark's (200,200) 400x300 rect drives the footprint; the CSD body then
    // shrinks under the bar (not a snapshot fallback).
    assert_eq!(
        f.state().stage.position_of(&elem),
        Some(Point::from((200, 225))),
        "the stand-in sits at the mark's rect, not a snapshot fallback"
    );
    assert_eq!(
        s.size.get(),
        Size::from((400, 275)),
        "the mark's body, shrunk"
    );
    f.state().dismiss_suspended(sid);
}

/// A live real-close mark still wins over the unmap snapshot: a compositor close
/// (close-window) on a client that then unmaps before destroying stays a real
/// close, no stand-in.
#[test]
fn real_close_mark_wins_over_unmap_before_destroy() {
    let tmp = TempDir::new();
    let mut f = Fixture::with_config(config_with("[session]\nsuspend_on_close = true"));
    f.add_output(1, (1920, 1080));
    inject_cache(&mut f, &tmp, &["myapp"]);
    let id = f.add_client();
    let (surface, target) = map_at(&mut f, id, "myapp", (400, 300), (200, 200));
    origin_view(&mut f);
    let serial = SERIAL_COUNTER.next_serial();
    f.state().raise_and_focus(&target, serial);

    // close-window plants a real-close mark, then the client unmaps and destroys.
    f.state().execute_action(&Action::CloseWindow);
    client_unmap(&mut f, id, &surface);
    client_close(&mut f, id, &surface);

    assert!(
        suspended_id(&mut f).is_none(),
        "a real-close mark keeps an unmap-then-destroy a real close"
    );
    assert_eq!(f.state().stage.windows().count(), 0);
}

/// The mark maps are exposed as debug counters (leak tracking + fixture
/// baseline).
#[test]
fn debug_counters_include_mark_maps() {
    let mut f = Fixture::with_config(config_with(""));
    let counters = f.state().debug_counters();
    assert!(counters.contains_key("suspend_marks"));
    assert!(counters.contains_key("real_close_marks"));
}
