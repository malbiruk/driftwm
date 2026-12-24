//! A window pinned to an edge or corner of the monitor keeps its distance to it
//! when its size, its frame or its monitor changes, and only the hand changes
//! the distance. `verify_stage_invariants` checks after every dispatch that the
//! pin is where its distance says, so an event that is missed also fails there.
//! One pinned with `true` keeps its place, but for what the monitor has no room
//! for.

use std::time::{Duration, Instant};

use driftwm::config::{BTN_LEFT, BTN_RIGHT};
use driftwm::protocols::output_management::{OutputManagementHandler, RequestedHeadConfig};
use serde_json::{Value, json};
use smithay::desktop::Window;
use smithay::output::{Mode, Output};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationWireMode;
use smithay::utils::{Logical, Point, Transform};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::ClientId;
use super::input_backend::{
    FakeDevice, KEY_LEFTALT, KEY_LEFTSHIFT, key_press, key_release, pointer_to_screen, press,
    release,
};
use super::output_management::head_config;
use super::real::TempDir;
use super::resize_ipc::client_resizes_itself;
use super::{
    Fixture, ack_with_size, adopt_last_configure, client_sees_maximized, config, fit_and_frame,
    map_window, to_canvas, window_by_app_id,
};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Request, Response, WindowSelector};
use crate::state::{DriftWm, StageWindow, output_logical_size};

/// A 1920x1080 monitor with one window that the rule `keys` pins.
struct Pinned {
    f: Fixture,
    output: Output,
    id: ClientId,
    surface: WlSurface,
    window: Window,
}

fn rule(keys: &str) -> String {
    format!("[[window_rules]]\napp_id = \"pin\"\n{keys}\n")
}

fn pinned(keys: &str, size: (u16, u16)) -> Pinned {
    pinned_with("", keys, size)
}

fn pinned_with(settings: &str, keys: &str, size: (u16, u16)) -> Pinned {
    let mut f = Fixture::with_config(config(&format!("{settings}\n{}", rule(keys))));
    let output = f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let surface = map_window(&mut f, id, "pin", size);
    let window = window_by_app_id(&mut f, "pin").unwrap();
    assert!(f.state().is_pinned(&window), "precondition: the rule pins");
    Pinned {
        f,
        output,
        id,
        surface,
        window,
    }
}

/// How far the frame of the window is from each side of its monitor.
#[derive(Debug, PartialEq)]
struct Gaps {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Pinned {
    fn gaps(&mut self) -> Gaps {
        let state = self.f.state();
        let site = state.stage.pin_of(&self.window).expect("pinned").clone();
        let output = output_logical_size(&state.output_by_name(&site.output).unwrap());
        let chrome = state.element_chrome(&self.window);
        let frame = chrome.frame_loc(site.screen_pos);
        let size = chrome.frame_size(self.window.geometry().size);
        Gaps {
            left: frame.x,
            top: frame.y,
            right: output.w - frame.x - size.w,
            bottom: output.h - frame.y - size.h,
        }
    }

    /// The gaps to the right and the bottom, for a window pinned there.
    fn corner(&mut self) -> (i32, i32) {
        let gaps = self.gaps();
        (gaps.right, gaps.bottom)
    }

    fn app_takes(&mut self, size: (u16, u16)) {
        client_resizes_itself(&mut self.f, self.id, &self.surface, size);
    }

    /// A commit that changes nothing: a frame with the size of the last one.
    fn repaint(&mut self) {
        let window = self.f.client(self.id).window(&self.surface);
        window.attach_new_buffer();
        window.commit();
        self.f.double_roundtrip(self.id);
    }

    fn content_loc(&mut self) -> Point<f64, Logical> {
        let site = self.f.state().stage.pin_of(&self.window).unwrap();
        site.screen_pos.to_f64()
    }

    /// Hold Alt and drag from `(x, y)` in the window by `by`, and keep the
    /// button down.
    fn hold_drag(&mut self, from: (f64, f64), by: (f64, f64)) -> FakeDevice {
        let mouse = FakeDevice::mouse();
        let at = self.content_loc() + Point::from(from);
        key_press(&mut self.f, KEY_LEFTALT);
        pointer_to_screen(&mut self.f, &mouse, at);
        press(&mut self.f, &mouse, BTN_LEFT);
        key_release(&mut self.f, KEY_LEFTALT);
        pointer_to_screen(&mut self.f, &mouse, at + Point::from(by));
        self.f.double_roundtrip(self.id);
        mouse
    }

    fn drag(&mut self, from: (f64, f64), by: (f64, f64)) {
        let mouse = self.hold_drag(from, by);
        release(&mut self.f, &mouse, BTN_LEFT);
        self.f.double_roundtrip(self.id);
    }

    /// Resize by hand from the corner of the window at `(x, y)`, in two steps.
    /// The app is slow: it answers the first one after the button is up, and
    /// the last one after that.
    fn resize_by_hand(&mut self, from: (f64, f64), by: (f64, f64)) {
        let mouse = FakeDevice::mouse();
        let at = self.content_loc() + Point::from(from);
        key_press(&mut self.f, KEY_LEFTALT);
        key_press(&mut self.f, KEY_LEFTSHIFT);
        pointer_to_screen(&mut self.f, &mouse, at);
        press(&mut self.f, &mouse, BTN_RIGHT);
        key_release(&mut self.f, KEY_LEFTSHIFT);
        key_release(&mut self.f, KEY_LEFTALT);
        let half = Point::from((by.0 / 2.0, by.1 / 2.0));
        pointer_to_screen(&mut self.f, &mouse, at + half);
        self.f.double_roundtrip(self.id);

        let (w, h) = self.asked_size();
        let window = self.f.client(self.id).window(&self.surface);
        window.set_size(w as u16, h as u16);
        window.attach_new_buffer();
        window.ack_last_and_commit();
        pointer_to_screen(&mut self.f, &mouse, at + Point::from(by));
        release(&mut self.f, &mouse, BTN_RIGHT);
        self.f.double_roundtrip(self.id);
        assert_eq!(
            self.window.geometry().size,
            (w, h).into(),
            "precondition: the first answer is in"
        );
        assert_ne!(
            self.asked_size(),
            (w, h),
            "precondition: another size was asked for since"
        );
        adopt_last_configure(&mut self.f, self.id, &self.surface);
    }

    /// Press the resize button in the top left of the window and let go.
    fn resize_without_motion(&mut self) {
        let mouse = FakeDevice::mouse();
        let at = self.content_loc() + Point::from((10.0, 10.0));
        key_press(&mut self.f, KEY_LEFTALT);
        pointer_to_screen(&mut self.f, &mouse, at);
        press(&mut self.f, &mouse, BTN_RIGHT);
        release(&mut self.f, &mouse, BTN_RIGHT);
        key_release(&mut self.f, KEY_LEFTALT);
    }

    fn asked_size(&mut self) -> (i32, i32) {
        let window = self.f.client(self.id).window(&self.surface);
        window.configures_received.last().unwrap().1.size
    }

    fn set_scale(&mut self, scale: f64) {
        self.apply(vec![RequestedHeadConfig {
            scale: Some(scale),
            ..head_config(&self.output.name(), true)
        }]);
    }

    fn rotate(&mut self, transform: Transform) {
        self.apply(vec![RequestedHeadConfig {
            transform: Some(transform),
            ..head_config(&self.output.name(), true)
        }]);
    }

    fn apply(&mut self, heads: Vec<RequestedHeadConfig>) {
        assert!(self.f.state().apply_output_config(heads));
    }

    fn set_mode(&mut self, size: (i32, i32)) {
        let mode = Mode {
            size: size.into(),
            refresh: 60_000,
        };
        self.f.state().mode_landed(&self.output, mode);
    }

    /// Unplug the only monitor and bring it back at `size`.
    fn replug(&mut self, size: (u16, u16)) {
        self.f.remove_output(&self.output);
        self.output = self.f.add_output(1, size);
    }

    fn enter_fullscreen(&mut self) {
        let output = self.output.clone();
        self.f.state().enter_fullscreen(&self.window, Some(output));
        self.f.double_roundtrip(self.id);
        adopt_last_configure(&mut self.f, self.id, &self.surface);
        let size = output_logical_size(&self.output);
        assert_eq!(self.window.geometry().size, size);
    }

    fn exit_fullscreen(&mut self) {
        let output = self.output.clone();
        self.f.state().exit_fullscreen_on(&output);
        self.f.double_roundtrip(self.id);
    }

    /// The mode a reload queues doesn't land: it is in use already, or refused.
    fn reload(&mut self, toml: &str) {
        self.reload_and_land(toml, None);
    }

    /// Reload, and take the queued mode as the udev backend does before it draws.
    fn reload_and_land(&mut self, toml: &str, mode: Option<(i32, i32)>) {
        self.f.state().reload_config_from_contents(toml);
        self.land_queued_mode(mode);
    }

    fn land_queued_mode(&mut self, mode: Option<(i32, i32)>) {
        assert!(!self.f.state().pending_mode_changes.is_empty());
        self.f.state().pending_mode_changes.clear();
        if let Some(size) = mode {
            self.set_mode(size);
        }
    }

    fn pin_verb(&mut self, on: bool) {
        dispatch(
            Request::Pin {
                window: None,
                value: Some(on),
            },
            self.f.state(),
        )
        .unwrap();
    }

    /// The size `msg resize` replies with.
    fn resize_verb(&mut self, (width, height): (i32, i32)) -> Result<(i32, i32), String> {
        let id = self.f.state().stage.id_of(&self.window).unwrap().0;
        let request = Request::Resize {
            window: Some(WindowSelector::Id(id)),
            to: Some((width, height)),
        };
        let reply = dispatch(request, self.f.state())?;
        self.f.double_roundtrip(self.id);
        match reply {
            Response::Size { width, height } => Ok((width, height)),
            other => panic!("not a size: {other:?}"),
        }
    }
}

const CORNER: &str = "pinned_to_screen = \"bottom-right\"\nposition = [20, 40]";

#[test]
fn a_window_at_an_edge_touches_it_with_its_title_bar_and_border() {
    let mut p = pinned(
        "pinned_to_screen = \"top\"\ndecoration = \"server\"\nborder_width = 4",
        (400, 300),
    );
    let chrome = p.f.state().element_chrome(&p.window);
    assert_eq!((chrome.bar, chrome.border), (25, 4), "precondition");
    assert_eq!(
        p.gaps(),
        Gaps {
            left: 756,
            top: 0,
            right: 756,
            bottom: 747
        }
    );
}

#[test]
fn a_position_past_the_edge_opens_on_the_monitor() {
    let mut p = pinned(
        "pinned_to_screen = \"bottom-right\"\nposition = [-50, 5000]",
        (400, 300),
    );
    assert_eq!(
        p.gaps(),
        Gaps {
            left: 1520,
            top: 0,
            right: 0,
            bottom: 780
        }
    );
}

#[test]
fn a_window_larger_than_the_monitor_sticks_out_opposite_its_edge() {
    let mut p = pinned(CORNER, (400, 1200));
    assert_eq!(
        p.gaps(),
        Gaps {
            left: 1500,
            top: -120,
            right: 20,
            bottom: 0
        }
    );
}

#[test]
fn an_app_that_changes_its_size_keeps_its_corner() {
    let mut p = pinned(CORNER, (400, 300));
    for size in [(800, 600), (333, 251), (400, 300)] {
        p.app_takes(size);
        assert_eq!(p.corner(), (20, 40), "at {size:?}");
    }
}

#[test]
fn odd_sizes_do_not_walk_a_window_along_its_edge() {
    let mut p = pinned("pinned_to_screen = \"top\"\nposition = [7, 10]", (400, 300));
    let opened = p.gaps();
    for i in 0..20 {
        p.app_takes((401 + 2 * i, 301 + 2 * i));
        p.app_takes((400 + 2 * i, 300));
    }
    p.app_takes((400, 300));
    assert_eq!(p.gaps(), opened);
}

#[test]
fn a_window_pinned_with_true_keeps_its_top_left_where_the_monitor_has_room_for_it() {
    let mut p = pinned(
        "pinned_to_screen = true\nposition = [-600, 300]",
        (400, 300),
    );
    let opened = p.content_loc();
    p.app_takes((500, 360));
    p.set_scale(1.5);
    p.set_mode((1280, 720));
    assert_eq!(p.content_loc(), opened, "a smaller monitor");
    p.set_mode((3840, 2160));
    assert_eq!(p.content_loc(), opened, "a larger one");
}

/// In the bottom right corner, but only because the monitor stops it there.
const TRUE_IN_THE_CORNER: &str = "pinned_to_screen = true\nposition = [5000, -5000]\n\
                                  decoration = \"server\"\nborder_width = 4";

#[test]
fn a_window_pinned_with_true_stays_on_a_monitor_that_gets_smaller() {
    for (what, corner) in [("mode", (0, 0)), ("scale", (0, 0)), ("rotation", (0, 840))] {
        for fullscreen in [false, true] {
            let mut p = pinned(TRUE_IN_THE_CORNER, (400, 300));
            assert_eq!(p.corner(), (0, 0), "precondition");
            if fullscreen {
                p.enter_fullscreen();
            }
            match what {
                "mode" => p.set_mode((1280, 720)),
                "scale" => p.set_scale(2.0),
                _ => p.rotate(Transform::_90),
            }
            if fullscreen {
                p.exit_fullscreen();
                adopt_last_configure(&mut p.f, p.id, &p.surface);
            }
            assert_eq!(p.corner(), corner, "{what}, fullscreen: {fullscreen}");
            let place = p.content_loc();
            let canvas = p.f.state().stage.position_of(&p.window).unwrap().to_f64();
            assert_eq!(canvas, to_canvas(&mut p.f, place), "{what}");
        }
    }
}

#[test]
fn a_window_pinned_with_true_is_back_at_its_place_when_the_monitor_has_its_old_size() {
    for what in ["mode", "scale", "rotation"] {
        for fullscreen in [false, true] {
            let mut p = pinned(TRUE_IN_THE_CORNER, (400, 300));
            let before = p.content_loc();
            if fullscreen {
                p.enter_fullscreen();
            }
            match what {
                "mode" => {
                    p.set_mode((1280, 720));
                    p.set_mode((800, 600));
                    p.set_mode((1920, 1080));
                }
                "scale" => {
                    p.set_scale(2.0);
                    p.set_scale(1.0);
                }
                _ => {
                    p.rotate(Transform::_90);
                    p.rotate(Transform::Normal);
                }
            }
            if fullscreen {
                p.exit_fullscreen();
                adopt_last_configure(&mut p.f, p.id, &p.surface);
            }
            assert_eq!(p.content_loc(), before, "{what}, fullscreen: {fullscreen}");
        }
    }
}

/// As with a program that sets the mode once the monitor is there.
#[test]
fn a_monitor_that_comes_on_smaller_at_first_leaves_a_window_pinned_with_true_at_its_place() {
    let mut p = pinned(TRUE_IN_THE_CORNER, (400, 300));
    let before = p.content_loc();
    p.replug((1280, 720));
    assert_eq!(p.corner(), (0, 0), "limited meanwhile");
    p.set_mode((1920, 1080));
    assert_eq!(p.content_loc(), before);
}

#[test]
fn a_window_pinned_with_true_and_moved_on_the_smaller_monitor_stays_there_when_it_grows() {
    let mut p = pinned(TRUE_IN_THE_CORNER, (400, 300));
    p.set_mode((1280, 720));
    p.drag((200.0, 150.0), (-100.0, -80.0));
    assert_eq!(p.corner(), (100, 80), "precondition: the drag moved it");
    let dragged = p.content_loc();
    p.set_mode((1920, 1080));
    assert_eq!(p.content_loc(), dragged);
}

#[test]
fn a_window_pinned_with_true_is_at_its_place_once_the_mode_of_its_new_monitor_lands() {
    for way in ["sent", "unplugged", "unplugged, fullscreen on the new one"] {
        let mut p = pinned(TRUE_IN_THE_CORNER, (400, 300));
        let before = p.content_loc();
        let old = p.output.clone();
        p.output = p.f.add_output(2, (1280, 720));
        p.f.state().reload_config_from_contents(
            "[[outputs]]\nname = \"HEADLESS-2\"\nmode = \"1920x1080\"\n",
        );
        match way {
            "sent" => p.f.state().send_pinned_to_output(&p.window, &p.output),
            "unplugged" => p.f.remove_output(&old),
            _ => {
                p.enter_fullscreen();
                p.f.remove_output(&old);
                p.exit_fullscreen();
                adopt_last_configure(&mut p.f, p.id, &p.surface);
            }
        }
        assert_eq!(p.corner(), (0, 0), "{way}: limited to 1280x720 meanwhile");
        p.land_queued_mode(Some((1920, 1080)));
        assert_eq!(p.content_loc(), before, "{way}");
    }
}

/// Through 960x540 back to the size from before.
const DENSER: &str = "[[outputs]]\nname = \"HEADLESS-1\"\nmode = \"3840x2160\"\nscale = 2.0\n";

#[test]
fn a_window_pinned_with_true_is_at_its_place_after_a_reload_with_a_new_scale_and_mode() {
    for fullscreen in [false, true] {
        let mut p = pinned(TRUE_IN_THE_CORNER, (400, 300));
        let before = p.content_loc();
        if fullscreen {
            p.enter_fullscreen();
        }
        p.reload_and_land(DENSER, Some((3840, 2160)));
        if fullscreen {
            p.exit_fullscreen();
            adopt_last_configure(&mut p.f, p.id, &p.surface);
        }
        assert_eq!(p.content_loc(), before, "fullscreen: {fullscreen}");
    }
}

#[test]
fn a_window_pinned_with_true_is_limited_when_the_queued_mode_is_refused() {
    let mut p = pinned(TRUE_IN_THE_CORNER, (400, 300));
    p.reload_and_land(DENSER, None);
    assert_eq!(p.corner(), (0, 0));
}

#[test]
fn a_window_pinned_with_true_goes_to_another_monitor_out_of_its_fullscreen() {
    for unplug in [true, false] {
        let mut p = pinned(
            "pinned_to_screen = true\nposition = [-460, 190]",
            (400, 300),
        );
        let before = p.content_loc();
        let small = p.f.add_output(2, (800, 600));
        p.enter_fullscreen();
        if unplug {
            let output = p.output.clone();
            p.f.remove_output(&output);
        } else {
            p.exit_fullscreen();
            p.f.state().send_pinned_to_output(&p.window, &small);
        }
        let site = p.f.state().stage.pin_of(&p.window).unwrap().clone();
        assert_eq!(site.output, small.name());
        assert_eq!(p.content_loc(), before, "unplug: {unplug}");

        p.f.double_roundtrip(p.id);
        adopt_last_configure(&mut p.f, p.id, &p.surface);
        assert_eq!(p.content_loc(), before, "unplug: {unplug}, answered");
    }
}

#[test]
fn a_dragged_window_grows_from_its_corner_at_the_new_distance() {
    let mut p = pinned(CORNER, (400, 300));
    p.drag((200.0, 150.0), (-300.0, -200.0));
    assert_eq!(p.corner(), (320, 240), "precondition: the drag moved it");
    p.app_takes((500, 360));
    assert_eq!(p.corner(), (320, 240));
}

#[test]
fn a_window_that_grows_under_a_drag_stays_with_the_pointer() {
    let mut p = pinned(CORNER, (400, 300));
    let mouse = p.hold_drag((200.0, 150.0), (-300.0, -200.0));
    let held = p.content_loc();

    p.app_takes((500, 360));
    assert_eq!(p.content_loc(), held, "the pointer holds it");

    release(&mut p.f, &mouse, BTN_LEFT);
    p.f.double_roundtrip(p.id);
    let released = p.corner();
    p.app_takes((400, 300));
    assert_eq!(p.corner(), released);
}

#[test]
fn a_hand_resize_keeps_the_side_opposite_to_the_dragged_one() {
    // From the top left the pinned corner stays, from the bottom right the
    // other one does and the distance is another.
    for (from, by, gaps) in [
        ((10.0, 10.0), (-100.0, -60.0), (1400, 680, 20, 40)),
        ((390.0, 290.0), (-100.0, -60.0), (1500, 740, 120, 100)),
    ] {
        let mut p = pinned(CORNER, (400, 300));
        p.resize_by_hand(from, by);
        let (left, top, right, bottom) = gaps;
        let after = Gaps {
            left,
            top,
            right,
            bottom,
        };
        assert_eq!(p.gaps(), after, "from {from:?}");

        p.app_takes((250, 200));
        assert_eq!(p.corner(), (right, bottom), "from {from:?}, then the app");
    }
}

/// A window whose `decoration` is `none` may never have been sent a size.
#[test]
fn a_resize_that_asks_for_no_size_ends_with_the_button() {
    let mut p = pinned(&format!("{CORNER}\ndecoration = \"none\""), (400, 300));
    let element = StageWindow::Client(p.window.clone());
    p.resize_without_motion();
    assert!(!p.f.state().element_under_interactive_grab(&element));
}

#[test]
fn a_new_scale_or_mode_keeps_the_distance() {
    let mut p = pinned(CORNER, (400, 300));
    p.set_scale(1.5);
    assert_eq!(p.corner(), (20, 40), "another scale");
    p.set_mode((1280, 1024));
    assert_eq!(p.corner(), (20, 40), "another mode");
}

/// The scale counts at once and the mode only when it lands, so the monitor
/// has a size in between that is too small for the distance.
#[test]
fn a_mode_and_scale_changed_together_leave_the_distance_as_it_was() {
    let mut p = pinned(
        "pinned_to_screen = \"bottom-right\"\nposition = [900, 500]",
        (400, 300),
    );
    p.set_scale(2.0);
    assert_eq!(p.corner(), (560, 240), "limited to 960x540 meanwhile");
    p.set_mode((3840, 2160));
    assert_eq!(p.corner(), (900, 500));
}

#[test]
fn a_mode_changed_while_it_is_fullscreen_keeps_the_distance() {
    let mut p = pinned(CORNER, (400, 300));
    p.enter_fullscreen();
    p.set_mode((1280, 1024));
    p.exit_fullscreen();
    // 1280-20-400 and 1024-40-300, before the app has answered.
    assert_eq!(p.content_loc(), (860.0, 684.0).into());
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    assert_eq!(p.corner(), (20, 40));
}

#[test]
fn an_old_frame_after_a_fullscreen_does_not_move_it() {
    let mut p = pinned(CORNER, (400, 300));
    let before = p.content_loc();
    p.enter_fullscreen();
    p.exit_fullscreen();
    assert_eq!(p.content_loc(), before, "back at once");

    p.repaint();
    assert_eq!(p.window.geometry().size, (1920, 1080).into());
    assert_eq!(p.content_loc(), before, "a frame before the ack");

    // A toolkit acks on receipt and draws the new size on its next frame.
    p.f.client(p.id).window(&p.surface).ack_last();
    p.repaint();
    assert_eq!(p.window.geometry().size, (1920, 1080).into());
    assert_eq!(p.content_loc(), before, "a frame after the ack");

    p.app_takes((400, 300));
    assert_eq!(p.content_loc(), before);

    // Another size than the one asked for.
    p.enter_fullscreen();
    p.exit_fullscreen();
    ack_with_size(&mut p.f, p.id, &p.surface, (390, 290));
    assert_eq!(p.corner(), (20, 40));
}

/// The canvas place is what decides whether the window is in view at all.
#[test]
fn the_canvas_place_follows_the_pin_after_a_fullscreen() {
    for value in ["true", "\"top-left\""] {
        let mut p = pinned(&format!("pinned_to_screen = {value}"), (400, 300));
        p.enter_fullscreen();
        p.exit_fullscreen();
        ack_with_size(&mut p.f, p.id, &p.surface, (300, 200));
        let place = p.content_loc();
        let canvas = p.f.state().stage.position_of(&p.window).unwrap().to_f64();
        assert_eq!(canvas, to_canvas(&mut p.f, place), "{value}");
    }
}

#[test]
fn it_keeps_edge_and_distance_on_another_monitor() {
    // On 500x400 the distance of 900 has no room.
    for (position, there) in [((20, 40), (20, 40)), ((900, 40), (100, 40))] {
        let keys = format!(
            "pinned_to_screen = \"bottom-right\"\nposition = [{}, {}]",
            position.0, position.1
        );
        let mut p = pinned(&keys, (400, 300));
        let small = p.f.add_output(2, (500, 400));

        p.f.state().send_pinned_to_output(&p.window, &small);
        assert_eq!(p.corner(), there, "sent to the small one");
        p.f.state().send_pinned_to_output(&p.window, &p.output);
        assert_eq!(p.corner(), position, "and back");

        let output = p.output.clone();
        p.f.remove_output(&output);
        assert_eq!(p.corner(), there, "its monitor was unplugged");
    }
}

#[test]
fn a_monitor_unplugged_under_its_fullscreen_hands_it_over_at_its_distance() {
    let mut p = pinned(CORNER, (400, 300));
    let small = p.f.add_output(2, (800, 600));
    p.enter_fullscreen();
    let output = p.output.clone();
    p.f.remove_output(&output);
    let site = p.f.state().stage.pin_of(&p.window).unwrap().clone();
    assert_eq!(site.output, small.name());
    // 800-20-400 and 600-40-300, for the size it was asked to go back to.
    assert_eq!(site.screen_pos, (380, 260).into());

    p.f.double_roundtrip(p.id);
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    assert_eq!(p.corner(), (20, 40));
}

#[test]
fn the_last_monitor_back_with_another_size_keeps_the_distance() {
    let mut p = pinned(CORNER, (400, 300));
    let output = p.output.clone();
    p.f.remove_output(&output);
    p.f.add_output(1, (1280, 720));
    assert_eq!(p.corner(), (20, 40));
}

#[test]
fn pinned_again_it_has_the_edge_of_its_rule_and_the_new_distance() {
    let mut p = pinned(CORNER, (400, 300));
    p.pin_verb(false);
    p.app_takes((300, 200));
    p.pin_verb(true);
    let pinned = p.corner();
    assert_eq!(pinned, (120, 140), "pinned where it was drawn");
    p.app_takes((400, 300));
    assert_eq!(p.corner(), pinned);
}

#[test]
fn pinned_again_without_an_edge_in_the_rule_it_keeps_its_top_left() {
    let mut p = pinned("pinned_to_screen = true", (400, 300));
    p.pin_verb(false);
    p.pin_verb(true);
    let pinned = p.content_loc();
    p.app_takes((600, 500));
    assert_eq!(p.content_loc(), pinned);
}

/// The app still draws the fullscreen size when the pin is measured.
#[test]
fn pinned_right_after_a_fullscreen_it_stays_where_that_put_it() {
    let mut p = pinned(CORNER, (400, 300));
    p.pin_verb(false);
    p.enter_fullscreen();
    p.exit_fullscreen();
    p.pin_verb(true);
    let place = p.content_loc();
    p.repaint();
    assert_eq!(p.content_loc(), place, "still the fullscreen size");
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    assert_eq!(p.content_loc(), place, "the size from before");
}

#[test]
fn a_reload_with_a_wider_border_keeps_the_distance_of_the_frame() {
    let mut p = pinned(CORNER, (400, 300));
    let wider = format!("[decorations]\nborder_width = 10\n{}", rule(CORNER));
    p.reload(&wider);
    assert_eq!(p.f.state().element_chrome(&p.window).border, 10);
    assert_eq!(p.corner(), (20, 40));
}

/// A window that the hand left partly off the monitor stays where it is through
/// `change`, with an edge and without.
fn stays_partly_off(change: impl Fn(&mut Pinned, &str)) {
    for (keys, corner) in [(CORNER, (-150, -60)), (TRUE_IN_THE_CORNER, (-170, -100))] {
        let mut p = pinned(keys, (400, 300));
        p.drag((200.0, 150.0), (170.0, 100.0));
        assert_eq!(p.corner(), corner, "precondition: partly off");
        change(&mut p, keys);
        assert_eq!(p.corner(), corner, "{keys}");
    }
}

#[test]
fn a_reload_leaves_a_window_partly_off_the_monitor() {
    stays_partly_off(|p, keys| p.reload(&rule(keys)));
}

/// A program that sets the displays sends all of them, also the unchanged ones.
#[test]
fn a_change_of_another_monitor_leaves_a_window_partly_off_its_own() {
    stays_partly_off(|p, _| {
        let other = p.f.add_output(2, (1280, 720));
        p.apply(vec![
            head_config(&p.output.name(), true),
            RequestedHeadConfig {
                scale: Some(2.0),
                ..head_config(&other.name(), true)
            },
        ]);
    });
}

#[test]
fn a_monitor_that_comes_back_at_its_size_leaves_a_window_partly_off() {
    stays_partly_off(|p, _| p.replug((1920, 1080)));
}

#[test]
fn an_app_that_asks_for_a_title_bar_keeps_the_distance_of_the_frame() {
    let mut p = pinned("pinned_to_screen = \"top\"", (400, 300));
    let toplevel = p.window.toplevel().unwrap().clone();
    for (mode, bar) in [
        (DecorationWireMode::ServerSide, 25),
        (DecorationWireMode::ClientSide, 0),
    ] {
        <DriftWm as XdgDecorationHandler>::request_mode(p.f.state(), toplevel.clone(), mode);
        assert_eq!(p.f.state().element_chrome(&p.window).bar, bar);
        assert_eq!(p.gaps().top, 0, "with a bar of {bar}");
    }
}

#[test]
fn a_window_dragged_partly_off_the_monitor_stays_there_until_the_monitor_changes() {
    let mut p = pinned(CORNER, (400, 300));
    p.drag((200.0, 150.0), (170.0, 100.0));
    let dragged = p.corner();
    assert_eq!(dragged, (-150, -60), "precondition: partly off");
    p.repaint();
    assert_eq!(p.corner(), dragged, "a repaint");
    p.app_takes((500, 400));
    assert_eq!(p.corner(), dragged, "another size");
    p.set_scale(1.25);
    assert_eq!(p.corner(), (0, 0), "another monitor size");
}

#[test]
fn a_window_pinned_with_true_and_dragged_partly_off_is_whole_after_the_monitor_changes() {
    let mut p = pinned(TRUE_IN_THE_CORNER, (400, 300));
    p.drag((200.0, 150.0), (170.0, 100.0));
    assert_eq!(p.corner(), (-170, -100), "precondition: partly off");
    p.set_scale(1.25);
    assert_eq!(p.corner(), (0, 0));
}

#[test]
fn a_window_partly_off_the_monitor_is_back_on_it_after_a_mode_change_in_fullscreen() {
    let mut p = pinned(CORNER, (400, 300));
    p.drag((200.0, 150.0), (170.0, 100.0));
    p.enter_fullscreen();
    p.set_mode((1280, 1024));
    p.exit_fullscreen();
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    assert_eq!(p.corner(), (0, 0));
}

#[test]
fn growth_far_from_its_corner_stops_at_the_monitor_and_is_undone() {
    let mut p = pinned(CORNER, (400, 300));
    p.drag((200.0, 150.0), (-1450.0, -700.0));
    let dragged = p.gaps();
    assert_eq!((dragged.left, dragged.top), (50, 40), "precondition");
    p.app_takes((800, 600));
    let grown = p.gaps();
    assert_eq!((grown.left, grown.top), (0, 0));
    p.app_takes((400, 300));
    assert_eq!(p.gaps(), dragged);
}

fn reported(p: &mut Pinned) -> Value {
    let reply = serde_json::to_value(dispatch(Request::State, p.f.state())).unwrap();
    reply["Ok"]["State"]["pinned"][0].clone()
}

#[test]
fn what_the_state_says_of_a_pin_opens_a_window_at_the_same_place() {
    let framed = "decoration = \"server\"\nborder_width = 4";
    let opened = pinned(&format!("{CORNER}\n{framed}"), (400, 300));
    // Limited to the monitor, so its place is not the distance it holds.
    let mut limited = pinned(&format!("{CORNER}\n{framed}"), (400, 300));
    limited.drag((200.0, 150.0), (-1450.0, -650.0));
    limited.app_takes((800, 600));

    for (mut p, position) in [(opened, [20, 40]), (limited, [1112, 447])] {
        let pin = reported(&mut p);
        assert_eq!(pin["edge"], "bottom-right");
        assert_eq!(pin["position"], json!(position));

        let keys = format!(
            "pinned_to_screen = {}\nposition = {}\nsize = {}\n{framed}",
            pin["edge"], pin["position"], pin["size"]
        );
        let size = p.window.geometry().size;
        let mut pasted = pinned(&keys, (size.w as u16, size.h as u16));
        assert_eq!(pasted.content_loc(), p.content_loc(), "{keys}");
        assert_eq!(reported(&mut pasted)["size"], pin["size"]);
    }
}

#[test]
fn the_state_file_has_the_edge_of_a_pin() {
    let mut p = pinned(CORNER, (400, 300));
    let dir = TempDir::new();
    p.f.state().state_file.dir = Some(dir.path().to_path_buf());
    p.f.state().state_file.last_write = Instant::now() - Duration::from_secs(1);
    p.f.state().write_state_file_if_dirty();
    let text = std::fs::read_to_string(dir.path().join("state")).unwrap();
    assert!(
        text.contains(r#""edge":"bottom-right","position":[20,40],"size":[400,300]"#),
        "{text}"
    );
}

#[test]
fn the_state_names_no_edge_for_a_pin_without_one() {
    let mut p = pinned("pinned_to_screen = true", (400, 300));
    let pin = reported(&mut p);
    let keys: Vec<&str> = pin.as_object().unwrap().keys().map(|k| &**k).collect();
    assert_eq!(
        keys,
        [
            "app_id",
            "click_through",
            "id",
            "output",
            "pid",
            "position",
            "size",
            "title"
        ]
    );
}

#[test]
fn msg_resize_holds_the_edge_or_the_top_left_corner() {
    for (keys, moves) in [(CORNER, true), ("pinned_to_screen = true", false)] {
        let mut p = pinned(keys, (400, 300));
        let before = p.content_loc();
        assert_eq!(p.resize_verb((600, 500)), Ok((600, 500)));
        p.repaint();
        assert_eq!(p.content_loc(), before, "{keys}: the size is not in yet");

        adopt_last_configure(&mut p.f, p.id, &p.surface);
        assert_eq!(p.window.geometry().size, (600, 500).into());
        let grown = Point::from((200.0, 200.0));
        let after = if moves { before - grown } else { before };
        assert_eq!(p.content_loc(), after, "{keys}");
    }
}

#[test]
fn msg_resize_with_another_answer_from_the_app_keeps_the_distance() {
    let mut p = pinned(CORNER, (400, 300));
    p.resize_verb((600, 500)).unwrap();
    ack_with_size(&mut p.f, p.id, &p.surface, (595, 490));
    assert_eq!(p.corner(), (20, 40));
}

#[test]
fn msg_resize_of_a_pinned_widget_needs_a_movable_one() {
    let mut fixed = pinned(&format!("{CORNER}\nwidget = true"), (400, 300));
    let refused = fixed.resize_verb((600, 500)).unwrap_err();
    assert!(refused.contains("immovable widget"), "{refused}");
    assert_ne!(fixed.asked_size(), (600, 500));

    let mut movable = pinned(&format!("{CORNER}\nwidget = \"movable\""), (400, 300));
    assert_eq!(movable.resize_verb((600, 500)), Ok((600, 500)));
}

#[test]
fn msg_resize_of_a_pinned_window_is_refused_while_it_is_dragged() {
    let mut p = pinned(CORNER, (400, 300));
    let mouse = p.hold_drag((200.0, 150.0), (-300.0, -200.0));
    assert!(p.resize_verb((600, 500)).is_err());
    release(&mut p.f, &mouse, BTN_LEFT);
}

#[test]
fn the_size_of_msg_resize_comes_back_after_a_fullscreen() {
    let mut p = pinned(CORNER, (400, 300));
    p.resize_verb((600, 500)).unwrap();
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    p.enter_fullscreen();
    p.exit_fullscreen();
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    assert_eq!(p.window.geometry().size, (600, 500).into());
    assert_eq!(p.corner(), (20, 40));
}

#[test]
fn msg_resize_right_after_a_fullscreen_places_the_window_for_the_new_size() {
    let mut p = pinned(CORNER, (400, 300));
    p.enter_fullscreen();
    p.exit_fullscreen();
    p.resize_verb((600, 500)).unwrap();
    // 1920-20-600 and 1080-40-500.
    let place = Point::from((1300.0, 540.0));
    assert_eq!(p.content_loc(), place);
    p.repaint();
    assert_eq!(p.window.geometry().size, (1920, 1080).into());
    assert_eq!(p.content_loc(), place, "still the fullscreen size");
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    assert_eq!(p.corner(), (20, 40));
}

#[test]
fn msg_resize_ends_the_maximized_state_of_a_pinned_window() {
    let mut p = pinned(CORNER, (400, 300));
    p.pin_verb(false);
    fit_and_frame(&mut p.f, &p.window, p.id);
    p.pin_verb(true);
    p.resize_verb((600, 500)).unwrap();
    assert!(!client_sees_maximized(&mut p.f, p.id, &p.surface));
    assert!(!p.f.state().stage.is_fit(&p.window));
}

#[test]
fn the_commit_that_answers_msg_resize_queues_a_write_of_the_session() {
    let dir = TempDir::new();
    let mut p = pinned("pinned_to_screen = true", (400, 300));
    p.f.state().session_store.path = Some(dir.path().join("session.json"));
    p.resize_verb((600, 500)).unwrap();
    p.f.state().session_store_write_now();
    assert!(!p.f.state().session_store_dirty(), "precondition");
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    assert!(p.f.state().session_store_dirty());
    p.f.state().session_store_write_now();
}

/// Dragged to 50, 40, then grown until the monitor stops it at 0, 0.
fn stopped_by_the_monitor() -> Pinned {
    let mut p = pinned(CORNER, (400, 300));
    p.drag((200.0, 150.0), (-1450.0, -700.0));
    assert_eq!(p.content_loc(), (50.0, 40.0).into(), "precondition");
    p.app_takes((800, 600));
    assert_eq!(p.content_loc(), (0.0, 0.0).into(), "precondition");
    p
}

#[test]
fn a_click_on_the_border_keeps_the_distance_of_a_window_the_monitor_stops() {
    for repaints in [true, false] {
        let mut p = stopped_by_the_monitor();
        let mouse = FakeDevice::mouse();
        pointer_to_screen(&mut p.f, &mouse, Point::from((803.0, 300.0)));
        press(&mut p.f, &mouse, BTN_LEFT);
        let element = StageWindow::Client(p.window.clone());
        assert!(
            p.f.state().element_under_interactive_grab(&element),
            "precondition: the press is on the border"
        );
        if repaints {
            p.repaint();
        }
        release(&mut p.f, &mouse, BTN_LEFT);
        p.f.double_roundtrip(p.id);
        if repaints {
            p.repaint();
        }

        p.app_takes((400, 300));
        assert_eq!(p.content_loc(), (50.0, 40.0).into(), "repaints: {repaints}");
    }
}

#[test]
fn a_press_without_a_move_keeps_the_distance_of_a_window_the_monitor_stops() {
    let mut p = stopped_by_the_monitor();
    let mouse = p.hold_drag((200.0, 150.0), (0.0, 0.0));
    p.repaint();
    release(&mut p.f, &mouse, BTN_LEFT);
    p.f.double_roundtrip(p.id);

    p.app_takes((400, 300));
    assert_eq!(p.content_loc(), (50.0, 40.0).into());
}

/// At 600x500 the old distance still puts it at 0, 0.
#[test]
fn a_hand_resize_gives_a_window_the_monitor_stops_a_new_distance() {
    let mut p = stopped_by_the_monitor();
    p.resize_by_hand((790.0, 590.0), (-200.0, -100.0));
    assert_eq!(p.window.geometry().size, (600, 500).into(), "precondition");
    assert_eq!(p.content_loc(), (0.0, 0.0).into(), "precondition");

    p.resize_verb((400, 300)).unwrap();
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    assert_eq!(p.content_loc(), (200.0, 200.0).into());
}

/// The app has acked the size it had at the start, but draws a larger one.
#[test]
fn a_hand_resize_out_and_back_leaves_the_window_where_it_was() {
    let mut p = pinned(CORNER, (400, 300));
    let before = p.content_loc();
    let mouse = FakeDevice::mouse();
    let at = before + Point::from((390.0, 290.0));
    key_press(&mut p.f, KEY_LEFTALT);
    key_press(&mut p.f, KEY_LEFTSHIFT);
    pointer_to_screen(&mut p.f, &mouse, at);
    press(&mut p.f, &mouse, BTN_RIGHT);
    key_release(&mut p.f, KEY_LEFTSHIFT);
    key_release(&mut p.f, KEY_LEFTALT);
    pointer_to_screen(&mut p.f, &mouse, at - Point::from((100.0, 60.0)));
    p.f.double_roundtrip(p.id);
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    pointer_to_screen(&mut p.f, &mouse, at);
    p.f.double_roundtrip(p.id);
    assert_eq!(p.asked_size(), (400, 300), "precondition");
    p.f.client(p.id).window(&p.surface).ack_last();
    p.repaint();
    assert_eq!(p.window.geometry().size, (300, 240).into(), "precondition");
    release(&mut p.f, &mouse, BTN_RIGHT);
    p.f.double_roundtrip(p.id);

    adopt_last_configure(&mut p.f, p.id, &p.surface);
    assert_eq!(p.window.geometry().size, (400, 300).into());
    assert_eq!(p.content_loc(), before);
}

#[test]
fn pinned_right_after_msg_resize_it_stays_where_that_put_it() {
    let mut p = pinned(CORNER, (400, 300));
    let id = Some(WindowSelector::Id(
        p.f.state().stage.id_of(&p.window).unwrap().0,
    ));
    // One after the other, before the app hears of any.
    for request in [
        Request::Pin {
            window: id.clone(),
            value: Some(false),
        },
        Request::Resize {
            window: id.clone(),
            to: Some((600, 500)),
        },
        Request::Pin {
            window: id,
            value: Some(true),
        },
    ] {
        dispatch(request, p.f.state()).unwrap();
    }
    p.f.double_roundtrip(p.id);
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    assert_eq!(p.window.geometry().size, (600, 500).into());
    assert_eq!(p.content_loc(), (1400.0, 640.0).into());
}

/// The size it was sent last is not the one it draws, but it has answered.
#[test]
fn pinned_with_a_size_of_its_own_it_stays_when_the_focus_is_answered() {
    let mut p = pinned(CORNER, (400, 300));
    p.pin_verb(false);
    p.resize_verb((600, 500)).unwrap();
    ack_with_size(&mut p.f, p.id, &p.surface, (595, 490));
    map_window(&mut p.f, p.id, "other", (300, 200));
    p.f.state().pin_window(&p.window.clone()).unwrap();
    let place = p.content_loc();
    p.f.client(p.id).window(&p.surface).ack_last();
    p.repaint();
    assert_eq!(p.content_loc(), place);
}

/// A pin ignores a request to maximize, but one of a maximized window can be
/// restored by its app.
#[test]
fn a_pinned_window_that_is_maximized_and_restored_keeps_its_distance() {
    let mut p = pinned(CORNER, (400, 300));
    let place = p.content_loc();
    p.f.client(p.id).window(&p.surface).set_maximized();
    p.f.double_roundtrip(p.id);
    p.f.client(p.id).window(&p.surface).unset_maximized();
    p.f.double_roundtrip(p.id);
    p.repaint();
    assert_eq!(p.content_loc(), place);

    p.pin_verb(false);
    fit_and_frame(&mut p.f, &p.window, p.id);
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    p.pin_verb(true);
    let maximized = p.corner();
    assert_ne!(p.window.geometry().size, (400, 300).into(), "precondition");
    p.f.client(p.id).window(&p.surface).unset_maximized();
    p.f.double_roundtrip(p.id);
    p.repaint();
    adopt_last_configure(&mut p.f, p.id, &p.surface);
    assert_eq!(p.window.geometry().size, (400, 300).into());
    assert_eq!(p.corner(), maximized);
}
