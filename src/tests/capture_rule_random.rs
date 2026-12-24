//! The guard for the next way to draw or to capture: random runs of what
//! happens to hidden windows and panels, with the rule and without it side by
//! side. After each step the screen is the same in both and no picture that
//! leaves shows anything of them; without the rule every way out does.
//!
//! The seeds are 0, 1, 2 and so on, so a run is the same everywhere, and a
//! failure names its seed and what was done. `PROPTEST_CASES=100` tries more of
//! them.

use std::collections::BTreeSet;
use std::time::Instant;

use driftwm::canvas::CanvasLoc;
use driftwm::config::BTN_LEFT;
use driftwm::window_ext::WindowExt;
use smithay::desktop::Window;
use smithay::utils::{Logical, Point, Size};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

use super::capture_client::{CaptureBuffer, Record};
use super::capture_pixels::{delivered, ext_frame, session_buffer};
use super::capture_rule::{GREEN_BGRA, Picture, Scene, shm_picture, toml};
use super::client::LayerConfigureProps;
use super::input_backend::{FakeDevice, pointer_to, release};
use super::real::TempDir;
use super::{PositionOfI32, gl, pointer_focus, server_surface, window_by_app_id};
use crate::ipc::protocol::{ScreenshotTarget, WindowSelector};
use crate::state::StageWindow;

const CASES: u64 = 5;
const STEPS: usize = 30;
const OUTPUT: (i32, i32) = (400, 260);

/// SplitMix64: a short run of small numbers needs no more.
struct Random(u64);

impl Random {
    fn below(&mut self, n: i32) -> i32 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as i32
    }

    fn pick<T: Clone>(&mut self, from: &[T]) -> Option<T> {
        let n = from.len() as i32;
        (n > 0).then(|| from[self.below(n) as usize].clone())
    }
}

/// A recorder that keeps its session from start to end, as they do.
struct Recording {
    session: ExtImageCopyCaptureSessionV1,
    buffer: CaptureBuffer,
    frame: Record,
}

struct World {
    s: Scene,
    capture: bool,
    /// Two panes of glass lie below everything, side by side, so their frost is
    /// cut from one backdrop.
    panes: bool,
    random: Random,
    opened: usize,
    windows: Vec<(String, WlSurface)>,
    popups: Vec<(WlSurface, WlSurface)>,
    panels: Vec<WlSurface>,
    /// Started again from their stand-in: a recorder may still hold the handle
    /// of the first window with the name.
    again: Vec<String>,
    dragging: bool,
    recording: Recording,
    /// The clock of the animations stands still, so none of their deadlines
    /// passes on a slow machine.
    start: Instant,
}

const SESSION: &str = "\n[session]\nsuspend_on_close = true\n";

impl World {
    fn new(seed: u64, capture: bool, apps: &TempDir) -> Option<Self> {
        let toml = toml(capture, SESSION);
        let mut s = Scene::sized("capture rule, random", &toml, 1.0, OUTPUT, (1.0, 200))?;
        let names: Vec<_> = (0..STEPS).map(|i| format!("secret-{i}")).collect();
        s.apps(apps, &names.iter().map(String::as_str).collect::<Vec<_>>());
        let client = s.f.client(s.recorder);
        let (session, record) = client.ext_cursor_capture_session(&s.globals, &s.output.name());
        let buffer = session_buffer(&mut s.f, s.recorder, &record);
        let frame = ext_frame(&mut s.f, s.recorder, &session, &buffer);
        let panes = seed % 2 == 1;
        if panes {
            // Neither reaches the other with its blur.
            for (app, x) in [("glass-0", 0), ("glass-1", 212)] {
                s.glass(app, (x, 0), (188, OUTPUT.1 as u16));
            }
        }
        Some(Self {
            s,
            panes,
            capture,
            random: Random(seed),
            opened: 0,
            windows: Vec::new(),
            popups: Vec::new(),
            panels: Vec::new(),
            again: Vec::new(),
            dragging: false,
            recording: Recording {
                session,
                buffer,
                frame,
            },
            start: Instant::now(),
        })
    }

    fn at(&mut self) -> (i32, i32) {
        (self.random.below(360) - 40, self.random.below(230) - 30)
    }

    fn size(&mut self) -> (u16, u16) {
        let (w, h) = (self.random.below(120), self.random.below(80));
        (50 + w as u16, 40 + h as u16)
    }

    fn live(&mut self, app: &str) -> Window {
        window_by_app_id(&mut self.s.f, app).expect("it is open")
    }

    fn open(&mut self, app: String) {
        let (at, size) = (self.at(), self.size());
        let texels = (i32::from(size.0), i32::from(size.1));
        let green = GREEN_BGRA.repeat((texels.0 * texels.1) as usize);
        let f = &mut self.s.f;
        let surface = super::map_window_shm(f, self.s.client, &app, size, texels, &green);
        let window = self.live(&app);
        // A window that nobody used closes without a stand-in.
        self.s.f.state().touch_young_window(&window);
        if !self.again.contains(&app) {
            self.s.f.state().map_window(window, at, false);
        }
        self.windows.push((app, surface));
    }

    fn close(&mut self, app: &str) {
        let i = self.windows.iter().position(|(a, _)| a == app).unwrap();
        let (_, surface) = self.windows.remove(i);
        self.close_popup(&surface);
        if self.random.below(2) == 0 {
            let window = self.s.f.client(self.s.client).window(&surface);
            window.attach_null();
            window.commit();
            self.s.f.roundtrip(self.s.client);
        }
        self.s.close(&surface);
    }

    fn close_popup(&mut self, parent: &WlSurface) -> bool {
        let Some(i) = self.popups.iter().position(|(p, _)| p == parent) else {
            return false;
        };
        let (_, popup) = self.popups.remove(i);
        self.s.f.client(self.s.client).popup(&popup).destroy();
        self.s.f.roundtrip(self.s.client);
        true
    }

    fn anchor(&mut self) -> Anchor {
        let bottom = Anchor::Bottom;
        let anchors = [Anchor::Top, bottom | Anchor::Right, bottom | Anchor::Left];
        self.random.pick(&anchors).unwrap()
    }

    fn move_panel(&mut self, panel: &WlSurface) -> Anchor {
        let anchor = self.anchor();
        let layer = self.s.f.client(self.s.client).layer(panel);
        layer.set_configure_props(LayerConfigureProps {
            anchor: Some(anchor),
            ..Default::default()
        });
        layer.commit();
        self.s.f.double_roundtrip(self.s.client);
        anchor
    }

    fn panel(&mut self) -> &'static str {
        let most = if self.panes { 1 } else { 3 };
        if self.panels.len() == most {
            let panel = self.panels.remove(0);
            self.close_popup(&panel);
            let layer = self.s.f.client(self.s.client).layer(&panel);
            layer.attach_null();
            layer.commit();
            self.s.f.double_roundtrip(self.s.client);
            return "a panel goes";
        }
        let anchor = Some(self.anchor());
        let kinds = [
            ("secret-bar", "a panel", anchor),
            ("secret-note", "a panel on the canvas", None),
            ("secret-low", "a panel below the windows", anchor),
        ];
        // The panes see only what is below the windows, and one narrow panel can
        // move from the one to the other.
        let kinds = if self.panes { &kinds[2..] } else { &kinds };
        let (namespace, what, anchor) = self.random.pick(kinds).unwrap();
        let wide = if self.panes { 100 } else { 200 };
        let size = (80 + self.random.below(wide) as u32, 40);
        let (f, client) = (&mut self.s.f, self.s.client);
        let panel = super::map_top_layer(f, client, namespace, size, anchor);
        if namespace == "secret-low" {
            let layer = f.client(client).layer(&panel);
            layer.set_configure_props(LayerConfigureProps {
                layer: Some(zwlr_layer_shell_v1::Layer::Bottom),
                ..Default::default()
            });
            layer.commit();
            f.double_roundtrip(client);
        }
        self.panels.push(panel);
        what
    }

    fn reload(&mut self, capture: bool) {
        let state = self.s.f.state();
        state.reload_config_from_contents(&toml(capture, SESSION));
        state.pending_mode_changes.clear();
    }

    fn drag(&mut self, window: &Window, surface: &WlSurface) -> bool {
        let state = self.s.f.state();
        let half = window.geometry().size.to_f64().downscale(2.0).to_point();
        let middle: Point<f64, Logical> = state.stage.position_of(window).unwrap().to_f64() + half;
        let (camera, zoom) = (state.camera(), state.zoom());
        let on_screen = (middle - camera).upscale(zoom);
        let screen = (f64::from(OUTPUT.0) - 1.0, f64::from(OUTPUT.1) - 1.0);
        if !(0.0..screen.0).contains(&on_screen.x) || !(0.0..screen.1).contains(&on_screen.y) {
            return false;
        }
        pointer_to(&mut self.s.f, &FakeDevice::mouse(), middle);
        if pointer_focus(&mut self.s.f) != Some(server_surface(window)) {
            return false;
        }
        self.s.drag(surface, (middle.x, middle.y));
        self.dragging = true;
        true
    }

    /// Does one thing that can happen, and says what.
    fn step(&mut self) -> String {
        let mut window = self.random.pick(&self.windows.clone());
        let mut kind = self.random.below(24);
        if self.panes && self.random.below(2) == 0 {
            kind = 15 + self.random.below(6);
        }
        // Under a fullscreen window nothing else shows, so it doesn't last.
        if self.random.below(3) == 0
            && let Some(full) = self.s.f.state().fullscreen_window_on(&self.s.output)
        {
            let on_top =
                |(app, _): &&(String, WlSurface)| full.app_id_or_class().as_deref() == Some(app);
            window = self.windows.iter().find(on_top).cloned();
            kind = 11;
        }
        let what = match (kind, window) {
            (0..=1, _) | (_, None) if self.windows.len() < 4 => {
                let app = format!("secret-{}", self.opened);
                self.opened += 1;
                self.open(app.clone());
                format!("{app} opens")
            }
            (2, Some((app, surface))) => {
                if self.close_popup(&surface) {
                    format!("the popup of {app} goes")
                } else {
                    let popup = self.s.popup(&surface, false);
                    self.popups.push((surface, popup));
                    format!("a popup of {app}")
                }
            }
            (3, Some((app, surface))) => {
                let (at, client) = (self.at(), self.s.client);
                let at = (at.0 / 4, at.1 / 4);
                self.s
                    .f
                    .client(client)
                    .create_subsurface(&surface, at, (40, 30));
                self.s.f.double_roundtrip(client);
                format!("a subsurface of {app} at {at:?}")
            }
            (4..=5, Some((app, _))) => {
                let (window, to) = (self.live(&app), self.at());
                let state = self.s.f.state();
                let from = state.stage.position_of(&window).unwrap();
                state.map_window(window.clone(), to, false);
                state.animate_window_move_from(&window, from, None);
                format!("{app} moves to {to:?}")
            }
            (6..=7, Some((app, surface))) => {
                let element = StageWindow::Client(self.live(&app));
                let (w, h) = self.size();
                let size = Size::from((i32::from(w), i32::from(h)));
                let state = self.s.f.state();
                let at: CanvasLoc = state.stage.position_of(&element).unwrap();
                state.resize_element_to(&element, size, at, false, None);
                let answered = self.random.below(4) > 0;
                if answered {
                    self.s.answer(&surface);
                }
                format!("{app} is resized to {size:?}, answered: {answered}")
            }
            (8, Some((app, _))) => {
                let window = self.live(&app);
                self.s.f.state().mark_real_close(&window);
                self.close(&app);
                format!("{app} closes")
            }
            (9..=10, Some((app, _))) => {
                self.close(&app);
                format!("{app} closes and leaves a stand-in")
            }
            (11, Some((app, surface))) => {
                let window = self.live(&app);
                let full = self.s.f.state().is_window_fullscreen(&window);
                let proxy = self.s.f.client(self.s.client).window(&surface);
                if full {
                    proxy.unset_fullscreen();
                } else {
                    proxy.set_fullscreen(None);
                }
                self.s.answer(&surface);
                format!("{app} is fullscreen: {}", !full)
            }
            (12, Some((app, _))) => {
                let window = self.live(&app);
                let state = self.s.f.state();
                let pinned = state.stage.pin_of(&window).is_some();
                if pinned {
                    state.unpin_window(&window, true);
                } else if state.is_window_fullscreen(&window) || state.pin_window(&window).is_err()
                {
                    return format!("{app} can't be pinned");
                }
                format!("{app} is pinned: {}", !pinned)
            }
            (13, Some((app, surface))) => {
                if std::mem::take(&mut self.dragging) {
                    release(&mut self.s.f, &FakeDevice::mouse(), BTN_LEFT);
                    self.s.f.double_roundtrip(self.s.client);
                    "a drag ends".into()
                } else {
                    let window = self.live(&app);
                    let started = self.drag(&window, &surface);
                    format!("a drag out of {app}, started: {started}")
                }
            }
            (14, _) => {
                let Some(id) = self.random.pick(&self.s.stand_ins()) else {
                    return "no stand-in to start".into();
                };
                let app = self.s.f.state().find_suspended(id).unwrap();
                let app = app.identity.app_id.clone();
                self.s.f.state().relaunch_suspended(id);
                self.again.push(app.clone());
                self.open(app.clone());
                format!("{app} is started again")
            }
            (15..=17, beside) => {
                let app = format!("glass-{}", self.random.below(2));
                let (w, h) = self.size();
                if window_by_app_id(&mut self.s.f, &app).is_none() {
                    self.s.open_glass(&app, (2 * w, 2 * h));
                }
                let glass = self.live(&app);
                let mut to = self.at();
                if self.panes {
                    let at = self.s.f.state().stage.position_of_i32(&glass).unwrap();
                    self.s.f.state().stage.set_position(&glass, (at.x ^ 1, 0));
                    // The backdrop still has a panel that moves at its old place.
                    let panel = self.random.pick(&self.panels.clone());
                    let to = panel.map(|panel| self.move_panel(&panel));
                    return format!("{app} moves by a pixel, a panel to {to:?}");
                }
                if let Some((beside, _)) = beside.filter(|_| self.random.below(2) == 0) {
                    // Out of its sight, and within the reach of its blur.
                    let window = self.live(&beside);
                    let at = self.s.f.state().stage.position_of_i32(&window).unwrap();
                    to = (at.x + window.geometry().size.w + 6, at.y);
                }
                self.s.f.state().map_window(glass, to, true);
                format!("{app} goes to {to:?}")
            }
            (18..=20, _) => {
                let panels = self.panels.clone();
                match (self.random.below(5), self.random.pick(&panels)) {
                    (0..=1, Some(panel)) if !self.close_popup(&panel) => {
                        let popup = self.s.popup(&panel, true);
                        self.popups.push((panel, popup));
                        "a panel's popup".into()
                    }
                    (2, Some(panel)) => {
                        let anchor = self.move_panel(&panel);
                        format!("a panel moves to {anchor:?}")
                    }
                    _ => self.panel().into(),
                }
            }
            (21, _) if !self.panes => {
                let zoom = self.random.pick(&[0.6, 0.85, 1.0, 1.0, 1.3, 2.0]).unwrap();
                let (x, y) = self.at();
                let camera = (f64::from(x) / 3.0, f64::from(y) / 3.0);
                self.s.view(camera, zoom);
                format!("the view goes to {camera:?} at {zoom}")
            }
            (22, _) => {
                // What the rule of a panel hides changes with the file, so for
                // a frame nothing of them is hidden.
                self.reload(true);
                self.s.idle(1);
                self.reload(self.capture);
                "the rules go and come back".into()
            }
            (_, Some((app, surface))) => {
                let shade = [0, 160 + self.random.below(96) as u8, 0, 255];
                let window = self.s.f.client(self.s.client).window(&surface);
                window.attach_shm_buffer((20, 10), &shade.repeat(20 * 10));
                window.commit();
                self.s.f.double_roundtrip(self.s.client);
                format!("{app} draws")
            }
            (_, None) => unreachable!("the first thing that happens is a window"),
        };
        let ticks = self.random.below(4);
        for _ in 0..ticks {
            let state = self.s.f.state();
            state.tick_window_animations_at(super::TICK, self.start);
        }
        format!("{what}, {ticks} ticks")
    }

    /// One frame, on the screen and through every way out.
    fn look(&mut self) -> (Picture, Vec<Picture>) {
        if self.panes {
            // A window that closes gives the focus back, and that raises a pane.
            let stage = &mut self.s.f.state().stage;
            let is_pane =
                |w: &StageWindow| w.app_id_or_class().is_some_and(|a| a.starts_with("glass"));
            let others: Vec<_> = stage.windows().filter(|w| !is_pane(w)).cloned().collect();
            for window in &others {
                stage.raise(window);
            }
        }
        let alone: Vec<_> = self.windows.iter().map(|(app, _)| app.clone()).collect();
        let alone: Vec<_> = alone
            .iter()
            .filter(|app| !self.again.contains(app))
            .map(String::as_str)
            .collect();
        let (screen, mut pictures) = self.s.pictures(&alone);
        let Recording {
            session,
            buffer,
            frame,
        } = &mut self.recording;
        if delivered(frame) {
            pictures.push(shm_picture("a long recording", buffer, OUTPUT));
            *frame = ext_frame(&mut self.s.f, self.s.recorder, session, buffer);
        }
        if let Some(id) = self.s.stand_ins().first() {
            let element = StageWindow::Suspended(self.s.f.state().find_suspended(*id).unwrap());
            let id = self.s.f.state().stage.id_of(&element).unwrap().0;
            let window = Some(WindowSelector::Id(id));
            let target = ScreenshotTarget::Window { window };
            pictures.push(
                self.s
                    .screenshot("a screenshot of a stand-in", &target, 1.0, 4096),
            );
        }
        (screen, pictures)
    }
}

/// Tells how a run got to where it failed.
struct Run {
    seed: u64,
    done: Vec<String>,
}

impl Drop for Run {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("seed {}: {:#?}", self.seed, self.done);
        }
    }
}

/// The blur rounds by one now and then, also between two runs without the rule.
fn alike(a: &Picture, b: &Picture) -> bool {
    let (a, b) = (a.px.as_flattened(), b.px.as_flattened());
    a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 2)
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn whatever_hidden_windows_and_panels_do_no_picture_shows_them() {
    let _gl = gl::lock();
    let cases = std::env::var("PROPTEST_CASES").map_or(CASES, |n| n.parse().expect("a number"));
    let apps = TempDir::new();
    let mut ways = BTreeSet::new();
    let mut shown = BTreeSet::new();
    for seed in 0..cases {
        let Some(mut open) = World::new(seed, true, &apps) else {
            return;
        };
        let mut hidden = World::new(seed, false, &apps).expect("EGL is there");
        let mut run = Run {
            seed,
            done: Vec::new(),
        };
        for _ in 0..STEPS {
            run.done.push(open.step());
            assert_eq!(run.done.last(), Some(&hidden.step()), "both do the same");
            let (open_screen, open) = open.look();
            let (screen, hidden) = hidden.look();
            assert!(alike(&screen, &open_screen), "the screens differ");
            for picture in &hidden {
                assert_eq!(picture.green(), 0, "{} shows it", picture.way);
            }
            ways.extend(open.iter().map(|p| p.way));
            shown.extend(open.iter().filter(|p| p.green() > 0).map(|p| p.way));
        }
    }
    assert_eq!(ways.len(), 9, "every way out was looked at: {ways:?}");
    assert_eq!(shown, ways, "without the rule each shows it");
}
