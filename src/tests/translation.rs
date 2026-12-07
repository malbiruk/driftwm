//! A scene near the canvas origin and the same scene translated far out: the
//! compositor does everything identically with both. Each scenario builds its
//! scene around an [`Origin`] and reports what it saw relative to it, and
//! [`assert_translates`] runs it at a base and at offsets out to 1e12 (4e15
//! for whole-pixel scenes), each in a fresh fixture, holding every run to the
//! base field by field.
//!
//! Exact equality asks three things of a scenario. A scene and all its
//! translations stay on one side of zero on both axes, since truncation and
//! rounding half away from zero only translate while the sign holds; so every
//! scenario runs twice, above zero with positive offsets and below it with
//! negative ones. Inputs are whole or quarter pixels and zooms 1 or 0.5, which
//! stay exact at every offset. And only settled states are compared.

use std::fmt::Debug;

use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Size};
use smithay::wayland::seat::WaylandFocus;
use wayland_client::protocol::wl_surface::WlSurface;

use driftwm::canvas::CanvasLoc;
use driftwm::config::{Action, BTN_LEFT, BTN_RIGHT, Direction};
use driftwm::layout::snap::SnapRect;
use driftwm::window_ext::WindowExt;

use crate::ipc::dispatch;
use crate::ipc::protocol::{Reply, Request, Response, WindowSelector};
use crate::state::StageWindow;

use super::client::ClientId;
use super::input_backend::{FakeDevice, key_press, key_release, pointer_to, press, release};
use super::{
    Fixture, MAX_TICKS, TICK, config, keyboard_focus, map_window, park_view, window_by_app_id,
};

/// evdev codes of the keys the default bindings hold.
const KEY_LEFTALT: u32 = 56;
const KEY_LEFTSHIFT: u32 = 42;

/// How far each side's base sits from zero on both axes: far enough that a
/// whole scene, built a few thousand px either way of its origin, stays on
/// that side.
const BASE: f64 = 100_000.0;

/// How much further from zero than the base the shifted runs sit.
const OFFSETS: [f64; 3] = [2_147_483_655.0, 10_000_000_019.0, 999_999_999_989.0];

/// [`OFFSETS`] plus one under 2^52, where half pixels are still exact and
/// quarter pixels no longer are: for scenarios that type only whole pixels and
/// stay at zoom 1.
const WITH_WHOLE_PIXEL_OFFSET: [f64; 4] =
    [2_147_483_655.0, 10_000_000_019.0, 999_999_999_989.0, 4e15];

/// Where a scenario's scene sits on the canvas. The scenario adds it to every
/// absolute coordinate it types and takes it off every one it reads.
#[derive(Clone, Copy, Debug)]
struct Origin {
    x: f64,
    y: f64,
}

impl Origin {
    fn at(v: f64) -> Self {
        Self { x: v, y: v }
    }

    /// The canvas point `(x, y)` from the origin.
    fn pt(self, x: f64, y: f64) -> Point<f64, Logical> {
        Point::from((self.x + x, self.y + y))
    }

    /// The canvas location `(x, y)` from the origin.
    fn loc(self, x: i32, y: i32) -> CanvasLoc {
        CanvasLoc::rounded(self.pt(f64::from(x), f64::from(y)))
    }

    /// The rule-space point (frame centre, Y-up) `(x, y)` from the origin.
    fn rule(self, x: i64, y: i64) -> (i64, i64) {
        (x + self.x as i64, y - self.y as i64)
    }

    /// A canvas point read back from the origin. Adding zero folds a -0.0,
    /// which only the sign of the run's side could have put there.
    fn back(self, p: Point<f64, Logical>) -> (f64, f64) {
        (p.x - self.x + 0.0, p.y - self.y + 0.0)
    }

    fn back_loc(self, loc: CanvasLoc) -> (f64, f64) {
        self.back(loc.to_f64())
    }

    /// A rule-space point (Y-up) read back from the origin.
    fn back_rule(self, (x, y): (i64, i64)) -> (i64, i64) {
        (x - self.x as i64, y + self.y as i64)
    }

    fn back_rule_f64(self, (x, y): (f64, f64)) -> (f64, f64) {
        (x - self.x + 0.0, y + self.y + 0.0)
    }

    fn back_rect(self, r: &SnapRect) -> [f64; 4] {
        let (x_low, y_low) = self.back(Point::from((r.x_low, r.y_low)));
        let (x_high, y_high) = self.back(Point::from((r.x_high, r.y_high)));
        [x_low, y_low, x_high, y_high]
    }
}

/// What a scenario saw, as `(field, value)` lines in the order it read them,
/// each canvas coordinate taken relative to its origin.
#[derive(Debug, Default)]
struct Record(Vec<(String, String)>);

impl Record {
    fn note(&mut self, field: impl Into<String>, value: impl Debug) {
        self.0.push((field.into(), format!("{value:?}")));
    }
}

/// A scene built around an origin, reporting what it saw relative to it. It
/// asserts nothing about what it saw, so it can run anywhere on the canvas;
/// [`assert_translates`] does the comparing.
type Scenario = fn(&mut Fixture, Origin) -> Record;

/// Run `scenario` in a fresh fixture under `toml`, on one 1920x1080 output
/// whose camera starts at `origin`, with the pointer on the view's centre.
fn run(toml: &str, scenario: Scenario, origin: Origin) -> Record {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_view(&mut f, origin.pt(0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    pointer_to(&mut f, &FakeDevice::mouse(), origin.pt(960.0, 540.0));
    scenario(&mut f, origin)
}

/// The first line on which `shifted` departs from `base`.
fn first_difference(base: &Record, shifted: &Record) -> Option<String> {
    for ((field, at_base), (shifted_field, at_shifted)) in base.0.iter().zip(&shifted.0) {
        if field != shifted_field {
            return Some(format!(
                "the base run read {field:?} where the shifted run read {shifted_field:?}"
            ));
        }
        if at_base != at_shifted {
            return Some(format!(
                "{field}: {at_base} at the base, {at_shifted} shifted"
            ));
        }
    }
    (base.0.len() != shifted.0.len()).then(|| {
        format!(
            "the base run read {} fields, the shifted run {}",
            base.0.len(),
            shifted.0.len()
        )
    })
}

/// Run `scenario` above zero at [`BASE`] and at `BASE` plus each offset, and
/// below zero at the mirror images, and hold every shifted run to its side's
/// base run with no difference at all.
fn assert_translates(name: &str, toml: &str, offsets: &[f64], scenario: Scenario) {
    for side in [1.0, -1.0] {
        let base = run(toml, scenario, Origin::at(side * BASE));
        for offset in offsets {
            let origin = Origin::at(side * (BASE + offset));
            let shifted = run(toml, scenario, origin);
            if let Some(difference) = first_difference(&base, &shifted) {
                panic!("{name}, shifted by {:e}: {difference}", side * offset);
            }
        }
    }
}

/// The app id an element answers to, a stand-in's included.
fn name_of(w: &StageWindow) -> String {
    w.app_id_or_class().unwrap_or_default()
}

/// Note everything observable now, under `step`: the view and the pointer,
/// focus, each element bottom to top with its position, sizes and
/// memberships, and the `state` reply.
fn observe(f: &mut Fixture, o: Origin, step: &str, rec: &mut Record) {
    let camera = f.state().camera();
    rec.note(format!("{step}: camera"), o.back(camera));
    rec.note(format!("{step}: zoom"), f.state().zoom());
    let target = f.state().camera_target().map(|t| o.back(t));
    rec.note(format!("{step}: camera target"), target);
    rec.note(format!("{step}: zoom target"), f.state().zoom_target());
    let view = f
        .state()
        .with_output_state(|os| {
            (
                o.back_loc(os.synced_camera),
                os.overview_return.map(|(c, z)| (o.back(c), z)),
                os.home_return.as_ref().map(|r| (o.back(r.camera), r.zoom)),
                os.fullscreen_return
                    .as_ref()
                    .map(|r| (o.back(r.camera), r.zoom, r.pinned.clone())),
                os.edge_pan_velocity,
            )
        })
        .unwrap();
    rec.note(format!("{step}: synced camera, returns, edge pan"), view);
    let pointer = f.state().seat.get_pointer().unwrap().current_location();
    rec.note(format!("{step}: pointer"), o.back(pointer));

    let keyboard = keyboard_focus(f).map(|surface| {
        f.state()
            .stage
            .windows()
            .find(|w| w.wl_surface().as_deref() == Some(&surface))
            .map_or_else(|| "a surface off the stage".to_string(), name_of)
    });
    rec.note(format!("{step}: keyboard focus"), keyboard);
    let focused = f.state().focused_element().map(|w| name_of(&w));
    rec.note(format!("{step}: focused element"), focused);

    let elements: Vec<StageWindow> = f.state().stage.windows().cloned().collect();
    for w in &elements {
        let field = |what: &str| format!("{step}: {} {what}", name_of(w));
        let stage = &f.state().stage;
        rec.note(field("id"), stage.id_of(w));
        rec.note(
            field("position"),
            stage.position_of(w).map(|l| o.back_loc(l)),
        );
        rec.note(field("size"), w.geometry().size);
        rec.note(field("restore size"), stage.restore_size(w));
        rec.note(field("fit"), stage.fit_saved_size(w));
        let push = stage
            .fit_push(w)
            .map(|p| (o.back_rect(&p.fitted), o.back_rect(&p.home)));
        rec.note(field("fit push"), push);
        let fill = stage.fill_saved(w).map(|s| {
            (
                o.back_loc(s.pre_fill_position),
                s.pre_fill_size,
                o.back_rect(&s.viewport_bounds),
                s.viewport_output.clone(),
                o.back_loc(s.filled_at),
            )
        });
        rec.note(field("fill"), fill);
        rec.note(field("pin"), stage.pin_of(w).cloned());
        let fullscreen = stage
            .fullscreen_entries()
            .find(|(_, e)| &e.window == w)
            .map(|(output, e)| {
                (
                    output.clone(),
                    o.back_loc(e.saved_location),
                    e.saved_size,
                    e.centre_offset,
                    e.awaiting_size,
                )
            });
        rec.note(field("fullscreen"), fullscreen);
        if let Some(toplevel) = w.toplevel() {
            let pending = toplevel.with_pending_state(|s| (s.size, s.states.clone()));
            rec.note(field("configure"), pending);
        }
        if let Some(surface) = w.wl_surface() {
            let id = surface.id();
            let recenter = f
                .state()
                .pending_recenter
                .get(&id)
                .map(|r| (o.back(r.target_center), r.pre_exit_size));
            rec.note(field("pending recenter"), recenter);
            let stable = f.state().stable_snap_rects.get(&id).map(|r| o.back_rect(r));
            rec.note(field("stable snap rect"), stable);
        }
    }

    observe_reply(f, o, step, "state", Request::State, rec);
}

/// Send `request` over IPC dispatch and note the reply under `step: what`,
/// with every canvas coordinate in it read back from the origin.
fn observe_reply(
    f: &mut Fixture,
    o: Origin,
    step: &str,
    what: &str,
    request: Request,
    rec: &mut Record,
) {
    let reply = dispatch(request, f.state());
    let field = format!("{step}: {what}");
    match reply {
        Ok(Response::State(mut state)) => {
            state.camera = o.back_rule_f64(state.camera);
            for output in &mut state.outputs {
                output.camera = o.back_rule_f64(output.camera);
            }
            let windows = std::mem::take(&mut state.windows);
            for mut w in windows {
                let (x, y) = o.back_rule((w.position[0], w.position[1]));
                w.position = [x, y];
                rec.note(format!("{field} window {}", w.app_id), w);
            }
            for layer in &mut state.canvas_layers {
                let (x, y) = o.back_rule((layer.position[0], layer.position[1]));
                layer.position = [x, y];
            }
            rec.note(field, state);
        }
        Ok(Response::Position { x, y }) => {
            let (x, y) = o.back_rule((x, y));
            rec.note(field, Reply::Ok(Response::Position { x, y }));
        }
        Ok(Response::Camera { x, y }) => {
            let (x, y) = o.back_rule_f64((x, y));
            rec.note(field, Reply::Ok(Response::Camera { x, y }));
        }
        Ok(Response::Bookmark { x, y }) => {
            let (x, y) = o.back_rule_f64((x, y));
            rec.note(field, Reply::Ok(Response::Bookmark { x, y }));
        }
        Ok(Response::Cursor {
            x,
            y,
            output,
            canvas,
        }) => {
            let canvas = canvas.map(|mut c| {
                (c.x, c.y) = o.back_rule_f64((c.x, c.y));
                c
            });
            rec.note(
                field,
                Reply::Ok(Response::Cursor {
                    x,
                    y,
                    output,
                    canvas,
                }),
            );
        }
        other => rec.note(field, other),
    }
}

/// Map a client window `app_id` of `size` and move it to `at` from the origin.
fn window_at(
    f: &mut Fixture,
    o: Origin,
    app_id: &str,
    size: (u16, u16),
    at: (i32, i32),
) -> (ClientId, WlSurface, Window) {
    let id = f.add_client();
    let surface = map_window(f, id, app_id, size);
    // The map answered these.
    f.client(id).window(&surface).recent_configures().count();
    let window = window_by_app_id(f, app_id).unwrap();
    f.state()
        .map_window(window.clone(), o.loc(at.0, at.1), true);
    (id, surface, window)
}

/// Land every flight and window animation, then park the view at `camera`
/// from the origin at zoom 1, still.
fn settle_view_at(f: &mut Fixture, o: Origin, camera: (f64, f64)) {
    settle_all(f);
    park_view(f, o.pt(camera.0, camera.1), 1.0);
    f.state().update_output_from_camera();
}

/// Run frames, window animations first as the frame loop does, so a pan a
/// window animation holds back is released and lands too, until nothing is
/// moving.
fn settle_all(f: &mut Fixture) {
    for _ in 0..MAX_TICKS {
        let state = f.state();
        if !state.window_animations.is_active()
            && state.camera_target().is_none()
            && state.zoom_target().is_none()
        {
            return;
        }
        state.tick_window_animations(TICK);
        state.tick_viewports(TICK);
    }
    panic!("the scene did not settle within {MAX_TICKS} frames");
}

fn focus(f: &mut Fixture, window: &Window) {
    f.state()
        .raise_and_focus(window, SERIAL_COUNTER.next_serial());
}

/// `a`, 401x301 at (300, 300) and focused, with `b`, 301x301, level with it
/// `b_x` px from the origin; the view parked on the origin and still.
fn a_and_b(f: &mut Fixture, o: Origin, b_x: i32) -> [(ClientId, WlSurface, Window); 2] {
    let a = window_at(f, o, "a", (401, 301), (300, 300));
    let b = window_at(f, o, "b", (301, 301), (b_x, 300));
    focus(f, &a.2);
    settle_view_at(f, o, (0.0, 0.0));
    [a, b]
}

/// Ack the newest configure `window` was sent since it last answered one, and
/// commit at the size it asked for, keeping the window's own size on an axis
/// the configure leaves to the client. With none new there is nothing to ack.
fn adopt(f: &mut Fixture, (id, surface, window): &(ClientId, WlSurface, Window)) {
    f.double_roundtrip(*id);
    let kept = window.geometry().size;
    let client = f.client(*id).window(surface);
    let Some((w, h)) = client.recent_configures().last().map(|c| c.size) else {
        return;
    };
    client.set_size(
        if w > 0 { w } else { kept.w } as u16,
        if h > 0 { h } else { kept.h } as u16,
    );
    client.attach_new_buffer();
    client.ack_last_and_commit();
    f.double_roundtrip(*id);
}

/// Press `button` at `from` with `keys` held, move through `path`, noting
/// what each motion left behind, and let go.
fn drag(
    f: &mut Fixture,
    o: Origin,
    keys: &[u32],
    button: u32,
    from: (f64, f64),
    path: &[(f64, f64)],
    rec: &mut Record,
) {
    let mouse = FakeDevice::mouse();
    for &key in keys {
        key_press(f, key);
    }
    pointer_to(f, &mouse, o.pt(from.0, from.1));
    press(f, &mouse, button);
    for (i, &(x, y)) in path.iter().enumerate() {
        pointer_to(f, &mouse, o.pt(x, y));
        observe(f, o, &format!("drag motion {i}"), rec);
    }
    release(f, &mouse, button);
    for &key in keys.iter().rev() {
        key_release(f, key);
    }
}

/// Three windows of odd sizes opened one after another under auto placement:
/// the first on the view centre, each next docked beside the focused one.
fn auto_placement(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let id = f.add_client();
    for (app_id, size) in [("a", (401, 301)), ("b", (301, 201)), ("c", (251, 151))] {
        map_window(f, id, app_id, size);
        settle_all(f);
        observe(f, o, &format!("{app_id} opened"), &mut rec);
    }
    rec
}

#[test]
fn auto_placement_translates() {
    assert_translates(
        "auto placement",
        "",
        &WITH_WHOLE_PIXEL_OFFSET,
        auto_placement,
    );
}

/// Three equal windows opened on the view centre: each one after the first
/// wants the spot already taken and cascades off it.
fn cascade(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let id = f.add_client();
    for app_id in ["first", "second", "third"] {
        map_window(f, id, app_id, (401, 301));
        settle_all(f);
        observe(f, o, &format!("{app_id} opened"), &mut rec);
    }
    rec
}

#[test]
fn a_cascade_translates() {
    assert_translates(
        "cascade",
        "window_placement = \"center\"\n",
        &WITH_WHOLE_PIXEL_OFFSET,
        cascade,
    );
}

/// An odd-sized window opened centred on the cursor, whose top-left lands on
/// a tie on both axes.
fn cursor_spawn(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    pointer_to(f, &FakeDevice::mouse(), o.pt(700.0, 400.0));
    let id = f.add_client();
    map_window(f, id, "new", (401, 301));
    settle_all(f);
    observe(f, o, "opened", &mut rec);
    rec
}

#[test]
fn a_cursor_spawn_translates() {
    assert_translates(
        "cursor spawn",
        "window_placement = \"cursor\"\n",
        &WITH_WHOLE_PIXEL_OFFSET,
        cursor_spawn,
    );
}

/// `a` dragged by alt+left from a quarter-pixel grab point: once through open
/// canvas, where the drag truncates, then to within snapping range of `b`.
fn client_drag_with_snap(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    a_and_b(f, o, 1100);
    observe(f, o, "set up", &mut rec);
    drag(
        f,
        o,
        &[KEY_LEFTALT],
        BTN_LEFT,
        (500.25, 450.75),
        &[(560.5, 380.25), (880.75, 470.5)],
        &mut rec,
    );
    settle_all(f);
    observe(f, o, "dropped", &mut rec);
    rec
}

#[test]
fn a_client_drag_with_snapping_translates() {
    assert_translates(
        "client drag with snapping",
        "",
        &OFFSETS,
        client_drag_with_snap,
    );
}

/// A stand-in the size of `a`, dragged by its title bar the way
/// [`client_drag_with_snap`] drags `a`.
fn stand_in_drag_with_snap(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    window_at(f, o, "b", (301, 301), (1100, 300));
    let sid =
        f.state()
            .insert_suspended_for_test(1, o.loc(300, 300), Size::from((401, 301)), "s", "S");
    f.state().focus_and_raise_suspended(sid);
    settle_view_at(f, o, (0.0, 0.0));
    observe(f, o, "set up", &mut rec);
    drag(
        f,
        o,
        &[],
        BTN_LEFT,
        (400.25, 287.75),
        &[(460.5, 217.25), (780.75, 307.5)],
        &mut rec,
    );
    settle_all(f);
    observe(f, o, "dropped", &mut rec);
    rec
}

#[test]
fn a_stand_in_drag_with_snapping_translates() {
    assert_translates(
        "stand-in drag with snapping",
        "",
        &OFFSETS,
        stand_in_drag_with_snap,
    );
}

/// `a` with `b` docked on its right: alt+shift+left drags the pair, while
/// `c`, clear of both, stays where it is.
fn cluster_move(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    window_at(f, o, "c", (251, 151), (1500, 750));
    a_and_b(f, o, 713);
    observe(f, o, "set up", &mut rec);
    drag(
        f,
        o,
        &[KEY_LEFTALT, KEY_LEFTSHIFT],
        BTN_LEFT,
        (500.25, 450.75),
        &[(560.5, 380.25), (620.75, 520.5)],
        &mut rec,
    );
    settle_all(f);
    observe(f, o, "dropped", &mut rec);
    rec
}

#[test]
fn a_cluster_move_translates() {
    assert_translates("cluster move", "", &OFFSETS, cluster_move);
}

/// `a` with `b` docked on its right: alt+right on `a`'s right third widens
/// it by a quarter-pixel pointer travel and pushes `b` along.
fn cluster_resize(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let [a, b] = a_and_b(f, o, 713);
    observe(f, o, "set up", &mut rec);
    let mouse = FakeDevice::mouse();
    key_press(f, KEY_LEFTALT);
    pointer_to(f, &mouse, o.pt(650.25, 450.75));
    press(f, &mouse, BTN_RIGHT);
    pointer_to(f, &mouse, o.pt(691.0, 452.5));
    observe(f, o, "dragged", &mut rec);
    adopt(f, &a);
    adopt(f, &b);
    observe(f, o, "answered", &mut rec);
    release(f, &mouse, BTN_RIGHT);
    key_release(f, KEY_LEFTALT);
    adopt(f, &a);
    adopt(f, &b);
    settle_all(f);
    observe(f, o, "released", &mut rec);
    rec
}

#[test]
fn a_cluster_resize_translates() {
    assert_translates("cluster resize", "", &OFFSETS, cluster_resize);
}

/// `a`'s left border dragged out by a quarter-pixel travel, then its top-left
/// corner: each answer moves the window so the opposite edges stay put.
fn anchored_edge_resize(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let a = window_at(f, o, "a", (401, 301), (300, 300));
    focus(f, &a.2);
    settle_view_at(f, o, (0.0, 0.0));
    observe(f, o, "set up", &mut rec);
    for (step, from, to) in [
        ("left edge", (296.25, 450.75), (245.5, 452.25)),
        ("top-left corner", (246.0, 296.0), (215.75, 275.25)),
    ] {
        let mouse = FakeDevice::mouse();
        pointer_to(f, &mouse, o.pt(from.0, from.1));
        press(f, &mouse, BTN_LEFT);
        pointer_to(f, &mouse, o.pt(to.0, to.1));
        observe(f, o, &format!("{step} dragged"), &mut rec);
        adopt(f, &a);
        observe(f, o, &format!("{step} answered"), &mut rec);
        release(f, &mouse, BTN_LEFT);
        adopt(f, &a);
        settle_all(f);
        observe(f, o, &format!("{step} released"), &mut rec);
    }
    rec
}

#[test]
fn a_resize_with_an_anchored_edge_translates() {
    assert_translates(
        "resize with an anchored edge",
        "",
        &OFFSETS,
        anchored_edge_resize,
    );
}

/// Run `action` on the focused `a` twice, answering each configure and
/// landing every flight: in, then back out.
fn toggle_twice(
    f: &mut Fixture,
    o: Origin,
    a: &(ClientId, WlSurface, Window),
    action: Action,
    rec: &mut Record,
) {
    for step in ["in", "out"] {
        f.state().execute_action(&action);
        adopt(f, a);
        settle_all(f);
        observe(f, o, step, rec);
    }
}

/// The odd-sized `a`, whose centre sits on a half pixel, fit to the view and
/// back.
fn fit_and_unfit(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let [a, _] = a_and_b(f, o, 1100);
    observe(f, o, "set up", &mut rec);
    toggle_twice(f, o, &a, Action::FitWindow, &mut rec);
    rec
}

#[test]
fn fit_and_unfit_translate() {
    assert_translates("fit and unfit", "", &WITH_WHOLE_PIXEL_OFFSET, fit_and_unfit);
}

/// `a` filled up to `b` under a camera on a quarter pixel, and back.
fn fill_and_unfill(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let [a, _] = a_and_b(f, o, 1100);
    park_view(f, o.pt(0.5, 0.25), 1.0);
    observe(f, o, "set up", &mut rec);
    toggle_twice(f, o, &a, Action::FillWindow, &mut rec);
    rec
}

#[test]
fn fill_and_unfill_translate() {
    assert_translates("fill and unfill", "", &OFFSETS, fill_and_unfill);
}

/// `a` taken fullscreen from a camera on a half and a quarter pixel, which
/// the park rounds, and back.
fn fullscreen_in_and_out(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let [a, _] = a_and_b(f, o, 1100);
    park_view(f, o.pt(0.5, 0.25), 1.0);
    observe(f, o, "set up", &mut rec);
    toggle_twice(f, o, &a, Action::ToggleFullscreen, &mut rec);
    rec
}

#[test]
fn fullscreen_in_and_out_translates() {
    assert_translates("fullscreen in and out", "", &OFFSETS, fullscreen_in_and_out);
}

/// `a` pinned under a camera on a half and a quarter pixel, the view zoomed
/// out to 0.5 under it, and `a` unpinned back onto the canvas spot its
/// screen site now covers.
fn pin_zoom_unpin(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    a_and_b(f, o, 1100);
    park_view(f, o.pt(0.5, 0.25), 1.0);
    f.state().update_output_from_camera();
    observe(f, o, "set up", &mut rec);
    let pin = |value| Request::Pin {
        window: None,
        value: Some(value),
    };
    observe_reply(f, o, "pinned", "pin", pin(true), &mut rec);
    settle_all(f);
    observe(f, o, "pinned", &mut rec);
    observe_reply(f, o, "zoomed", "zoom", Request::Zoom(Some(0.5)), &mut rec);
    settle_all(f);
    f.state().update_output_from_camera();
    // The zoom carries the pointer by a warp each tick, each off by up to a
    // grid step, and the grid coarsens with distance: put it back on a
    // quarter pixel, as any later motion would.
    pointer_to(f, &FakeDevice::mouse(), o.pt(800.25, 600.5));
    observe(f, o, "zoomed", &mut rec);
    observe_reply(f, o, "unpinned", "pin", pin(false), &mut rec);
    settle_all(f);
    observe(f, o, "unpinned", &mut rec);
    rec
}

#[test]
fn pin_zoom_and_unpin_translate() {
    assert_translates("pin, zoom, unpin", "", &OFFSETS, pin_zoom_unpin);
}

/// `a` nudged straight and diagonally, walked to its snap stops beside `b`
/// and grown to the stops on its right and bottom.
fn keyboard_nudge_and_snap(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let [a, _] = a_and_b(f, o, 1100);
    observe(f, o, "set up", &mut rec);
    for action in [
        Action::NudgeWindow(Direction::Right),
        Action::NudgeWindow(Direction::DownLeft),
        Action::MoveToSnap(Direction::Right),
        Action::MoveToSnap(Direction::Up),
        Action::MoveToSnap(Direction::Left),
        Action::ResizeToSnap(Direction::Down),
        Action::ResizeToSnap(Direction::Right),
    ] {
        f.state().execute_action(&action);
        adopt(f, &a);
        settle_all(f);
        observe(f, o, &format!("{action:?}"), &mut rec);
    }
    rec
}

#[test]
fn keyboard_nudge_and_snap_translate() {
    assert_translates(
        "keyboard nudge and snap",
        "",
        &WITH_WHOLE_PIXEL_OFFSET,
        keyboard_nudge_and_snap,
    );
}

/// The IPC verbs that take or report canvas numbers: `move` by selector and
/// on the focused window, its read-back, `camera` set and read, `cursor`,
/// `focus`, `resize`, a bookmark set, read and moved to; `state` after each.
fn ipc_move_and_state(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    a_and_b(f, o, 1100);
    observe(f, o, "set up", &mut rec);
    let (x, y) = o.rule(1250, -451);
    let to_b = Request::Move {
        window: Some(WindowSelector::AppId("b".into())),
        to: Some((x, y)),
    };
    observe_reply(f, o, "move b", "reply", to_b, &mut rec);
    let (x, y) = o.rule(701, -300);
    let to_focused = Request::Move {
        window: None,
        to: Some((x, y)),
    };
    observe_reply(f, o, "move a", "reply", to_focused, &mut rec);
    settle_all(f);
    observe(f, o, "moved", &mut rec);
    for (what, request) in [
        (
            "move a",
            Request::Move {
                window: None,
                to: None,
            },
        ),
        (
            "move b",
            Request::Move {
                window: Some(WindowSelector::AppId("b".into())),
                to: None,
            },
        ),
        (
            "resize",
            Request::Resize {
                window: None,
                to: None,
            },
        ),
        ("focus", Request::Focus(None)),
        ("cursor", Request::Cursor),
        ("camera", Request::Camera(None)),
    ] {
        observe_reply(f, o, "read back", what, request, &mut rec);
    }

    let (x, y) = o.rule(1500, -900);
    let camera = Request::Camera(Some((x as f64, y as f64)));
    observe_reply(f, o, "camera set", "reply", camera, &mut rec);
    settle_all(f);
    observe(f, o, "camera set", &mut rec);
    observe_reply(
        f,
        o,
        "camera set",
        "camera",
        Request::Camera(None),
        &mut rec,
    );
    observe_reply(f, o, "camera set", "cursor", Request::Cursor, &mut rec);

    let (x, y) = o.rule(1001, -1001);
    let mark = Request::Bookmark {
        name: Some("m".into()),
        to: Some((x as f64, y as f64)),
        delete: false,
    };
    observe_reply(f, o, "bookmark set", "reply", mark, &mut rec);
    let read = Request::Bookmark {
        name: Some("m".into()),
        to: None,
        delete: false,
    };
    observe_reply(f, o, "bookmark read", "reply", read, &mut rec);
    let move_to = Request::Action("move-to-bookmark m".into());
    observe_reply(f, o, "moved to bookmark", "reply", move_to, &mut rec);
    settle_all(f);
    observe(f, o, "moved to bookmark", &mut rec);
    rec
}

#[test]
fn ipc_move_and_state_translate() {
    assert_translates(
        "msg move and msg state",
        "",
        &WITH_WHOLE_PIXEL_OFFSET,
        ipc_move_and_state,
    );
}
