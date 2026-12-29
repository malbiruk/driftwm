//! A scene near the canvas origin and the same scene translated far out: the
//! compositor does everything identically with both. Each scenario builds its
//! scene around an [`Origin`] and reports what it saw relative to it, and
//! [`assert_translates`] runs it at a base and at offsets out to 1e12 (4e15
//! for whole-pixel scenes), each in a fresh fixture, holding every run to the
//! base field by field. Each run also checks the scenario did what it set out
//! to, so one that does nothing anywhere cannot pass by matching itself.
//!
//! Exact equality asks three things of a scenario. A scene and all its
//! translations stay on one side of zero on both axes, since truncation and
//! rounding half away from zero only translate while the sign holds; so every
//! scenario runs twice, above zero with positive offsets and below it with
//! negative ones. Inputs are whole or quarter pixels and zooms 1 or 0.5, which
//! stay exact at every offset. And only settled states are compared.
//!
//! What cannot be exact, a fractional zoom or motion that eases or coasts, is
//! held to its base within a tolerance at 1e10 by [`assert_translates_within`].
//! Every scenario also runs once near the typed limit, where the grid is a
//! whole pixel and quarter-pixel inputs round onto it, within 2 px: a teleport
//! there lands somewhere that works.

use std::fmt::Debug;

use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size};
use smithay::wayland::seat::WaylandFocus;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::xdg_positioner::{
    Anchor, ConstraintAdjustment, Gravity,
};

use driftwm::canvas::{CAMERA_LIMIT, CanvasLoc, REL_I32_BOUND};
use driftwm::config::{Action, BTN_LEFT, BTN_RIGHT, Config, Direction};
use driftwm::desktop_entry::DesktopEntryCache;
use driftwm::layout::snap::SnapRect;
use driftwm::session::{self, SessionEnvelope};
use driftwm::window_ext::WindowExt;

use crate::ipc::dispatch;
use crate::ipc::protocol::{Reply, Request, Response, WindowSelector};
use crate::state::{NavZoom, RelaunchCommand, StageWindow, output_state};

use super::client::{ClientId, PopupProps};
use super::input_backend::{
    FakeDevice, key_press, key_release, pointer_to, press, release, trackpad_scroll_axes_at,
    trackpad_scroll_lift_at,
};
use super::real::TempDir;
use super::{
    Fixture, MAX_TICKS, TICK, config, keyboard_focus, map_popup_with, map_top_layer, map_window,
    park_view, window_by_app_id,
};

/// evdev codes of the keys the default bindings hold.
const KEY_LEFTALT: u32 = 56;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_LEFTMETA: u32 = 125;

/// How far each side's base sits from zero on both axes: far enough that a
/// whole scene, built a few thousand px either way of its origin, stays on
/// that side.
pub(super) const BASE: f64 = 100_000.0;

/// How much further from zero than the base the shifted runs sit.
const OFFSETS: [f64; 3] = [2_147_483_655.0, 10_000_000_019.0, 999_999_999_989.0];

/// [`OFFSETS`] plus one under 2^52, where half pixels are still exact and
/// quarter pixels no longer are: for scenarios that type only whole pixels and
/// stay at zoom 1.
const WITH_WHOLE_PIXEL_OFFSET: [f64; 4] =
    [2_147_483_655.0, 10_000_000_019.0, 999_999_999_989.0, 4e15];

/// Where the scenarios that cannot be exact are held to their base.
const TOLERANT_OFFSET: [f64; 1] = [10_000_000_019.0];

/// Near the typed limit, where the grid is a whole pixel.
const NEAR_THE_LIMIT: [f64; 1] = [8e15];

/// Positions within a pixel, cameras within a thousandth of one, sizes and
/// zooms exact.
const CLOSE: Tolerance = Tolerance {
    position: 1.0,
    camera: 1e-3,
    size: 0.0,
};

/// Near the typed limit: 2 px on positions and cameras. The pointer sits on
/// the 1 px grid there, so a quarter-pixel drag travels a different whole
/// number of pixels and the size it resizes to may be one off.
const AT_THE_LIMIT: Tolerance = Tolerance {
    position: 2.0,
    camera: 2.0,
    size: 1.0,
};

/// Where a scenario's scene sits on the canvas. The scenario adds it to every
/// absolute coordinate it types and takes it off every one it reads.
#[derive(Clone, Copy, Debug)]
pub(super) struct Origin {
    x: f64,
    y: f64,
}

impl Origin {
    pub(super) fn at(v: f64) -> Self {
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

    /// Whether the scene lies in the range a camera may be typed into, where
    /// every whole pixel is exact. There a scenario checks it did what it set
    /// out to; past it a scene need only keep working.
    fn in_typed_range(self) -> bool {
        self.x.abs() <= CAMERA_LIMIT
    }

    /// `d` pointing away from zero on the run's side, so a scene reaching that
    /// far still stays on it.
    fn outward(self, d: f64) -> f64 {
        d.copysign(self.x)
    }

    /// The rule-space point (frame centre, Y-up) `(x, y)` from the origin.
    /// Saturating, so an origin past the i64 range types a number the doors
    /// refuse instead of overflowing here.
    fn rule(self, x: i64, y: i64) -> (i64, i64) {
        (
            (self.x as i64).saturating_add(x),
            y.saturating_sub(self.y as i64),
        )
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
        (
            x.saturating_sub(self.x as i64),
            y.saturating_add(self.y as i64),
        )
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
pub(super) struct Record(Vec<(String, String)>);

impl Record {
    fn note(&mut self, field: impl Into<String>, value: impl Debug) {
        self.0.push((field.into(), format!("{value:?}")));
    }
}

/// A scene built around an origin, reporting what it saw relative to it, for
/// [`assert_translates`] to compare. In [`Origin::in_typed_range`] it also
/// checks, by [`did`], that it did what it set out to. Past that range it
/// asserts nothing, so it can run anywhere on the canvas.
pub(super) type Scenario = fn(&mut Fixture, Origin) -> Record;

/// A scenario and the config it runs under.
pub(super) struct Case {
    pub(super) name: &'static str,
    pub(super) toml: &'static str,
    pub(super) scenario: Scenario,
}

/// A fresh fixture under `toml`, on one 1920x1080 output whose camera starts
/// at `origin`, with the pointer on the view's centre.
pub(super) fn scene(toml: &str, origin: Origin) -> Fixture {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    f.skip_baseline_check();
    park_view(&mut f, origin.pt(0.0, 0.0), 1.0);
    f.state().update_output_from_camera();
    pointer_to(&mut f, &FakeDevice::mouse(), origin.pt(960.0, 540.0));
    f
}

/// Run `scenario` in a fresh [`scene`].
fn run(toml: &str, scenario: Scenario, origin: Origin) -> Record {
    let mut f = scene(toml, origin);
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

/// How far a shifted run may stray from its base, by what a number measures.
/// Zooms, ids and counts never may.
#[derive(Clone, Copy, Debug)]
struct Tolerance {
    position: f64,
    camera: f64,
    size: f64,
}

/// Fields that hold positions, alongside anything else they name.
const POSITION_FIELDS: [&str; 14] = [
    "position",
    "pointer",
    "fit push",
    "fill",
    "fullscreen",
    "pin",
    "pending recenter",
    "stable snap rect",
    "canvas layers",
    "state",
    " window",
    "reply",
    "cursor",
    "velocity",
];

impl Tolerance {
    /// What a number under `field`, inside the Debug fields `names`, may stray
    /// by: the tightest that the field and each name allow. A field that is
    /// not a position, camera or size is exact, as is a number under an id or
    /// a zoom; one under a size or a camera takes that tolerance.
    fn of(self, field: &str, names: &[&str]) -> f64 {
        let field_is = |kinds: &[&str]| kinds.iter().any(|kind| field.ends_with(kind));
        let by_field = if field_is(&["camera", "camera target"]) {
            self.camera
        } else if field_is(&["size", " fit", "configure"]) {
            self.size
        } else if field_is(&POSITION_FIELDS) {
            self.position
        } else {
            0.0
        };
        names.iter().fold(by_field, |within, name| match *name {
            "id" | "pid" | "zoom" => 0.0,
            "camera" => within.min(self.camera),
            "size" | "w" | "h" | "width" | "height" => within.min(self.size),
            _ => within,
        })
    }
}

/// How many bytes of `s` the number it starts with takes, as `Debug` prints an
/// integer or a float; 0 when it does not start with one.
fn number_len(s: &str) -> usize {
    let b = s.as_bytes();
    let digits = |from: usize| {
        b[from.min(b.len())..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count()
    };
    let mut len = usize::from(b.first() == Some(&b'-'));
    let whole = digits(len);
    if whole == 0 {
        return 0;
    }
    len += whole;
    if b.get(len) == Some(&b'.') && digits(len + 1) > 0 {
        len += 1 + digits(len + 1);
    }
    if b.get(len) == Some(&b'e') {
        let sign = usize::from(b.get(len + 1) == Some(&b'-'));
        let exponent = digits(len + 1 + sign);
        if exponent > 0 {
            len += 1 + sign + exponent;
        }
    }
    len
}

/// The Debug field name `s` starts with, as in `name: value`.
fn field_name(s: &str) -> Option<&str> {
    let len = s
        .bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
        .count();
    let starts_with_a_letter = s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
    (starts_with_a_letter && s[len..].starts_with(": ")).then(|| &s[..len])
}

/// A number in a Debug-printed value, with the names of the Debug fields it
/// sits inside, outermost first.
type Number<'a> = (f64, Vec<&'a str>);

/// `value`'s numbers, and its text with each number replaced by `#`.
fn numbers_and_text(value: &str) -> (Vec<Number<'_>>, String) {
    let mut numbers = Vec::new();
    let mut text = String::new();
    // Each field name open at this point, with the bracket depth it sits at:
    // a comma at that depth or a bracket closing it ends the field.
    let mut names: Vec<(usize, &str)> = Vec::new();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut rest = value;
    while let Some(c) = rest.chars().next() {
        let len = number_len(rest);
        if len > 0 {
            let under = names.iter().map(|&(_, name)| name).collect();
            numbers.push((rest[..len].parse().expect("a number Debug printed"), under));
            text.push('#');
            rest = &rest[len..];
            continue;
        }
        if in_string {
            in_string = escaped || c != '"';
            escaped = !escaped && c == '\\';
        } else {
            match c {
                '"' => in_string = true,
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth = depth.saturating_sub(1);
                    names.retain(|&(at, _)| at <= depth);
                }
                ',' => names.retain(|&(at, _)| at < depth),
                _ if text.ends_with("{ ") || text.ends_with(", ") => {
                    names.extend(field_name(rest).map(|name| (depth, name)));
                }
                _ => {}
            }
        }
        text.push(c);
        rest = &rest[c.len_utf8()..];
    }
    (numbers, text)
}

/// The first line on which `shifted` strays from `base` by more than
/// `tolerance`: the text between the numbers must match, and each number lie
/// within the tolerance of its field and the Debug fields it sits inside.
fn first_departure(base: &Record, shifted: &Record, tolerance: Tolerance) -> Option<String> {
    for ((field, at_base), (shifted_field, at_shifted)) in base.0.iter().zip(&shifted.0) {
        if field != shifted_field {
            return Some(format!(
                "the base run read {field:?} where the shifted run read {shifted_field:?}"
            ));
        }
        let (base_numbers, base_text) = numbers_and_text(at_base);
        let (shifted_numbers, shifted_text) = numbers_and_text(at_shifted);
        if base_text != shifted_text {
            return Some(format!(
                "{field}: {at_base} at the base, {at_shifted} shifted"
            ));
        }
        let departure =
            base_numbers
                .iter()
                .zip(&shifted_numbers)
                .find_map(|((a, names), (b, _))| {
                    let within = tolerance.of(field, names);
                    ((a - b).abs() > within)
                        .then(|| format!("{a} and {b} more than {within} apart"))
                });
        if let Some(departure) = departure {
            return Some(format!(
                "{field}: {at_base} at the base, {at_shifted} shifted: {departure}"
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
/// base run by `differ`: the first difference of each shifted run that has
/// one.
fn departures_from_base(
    name: &str,
    toml: &str,
    offsets: &[f64],
    scenario: Scenario,
    differ: impl Fn(&Record, &Record) -> Option<String>,
) -> Vec<String> {
    let mut departures = Vec::new();
    for side in [1.0, -1.0] {
        let base = run(toml, scenario, Origin::at(side * BASE));
        for offset in offsets {
            let origin = Origin::at(side * (BASE + offset));
            let shifted = run(toml, scenario, origin);
            if let Some(difference) = differ(&base, &shifted) {
                departures.push(format!(
                    "{name}, shifted by {:e}: {difference}",
                    side * offset
                ));
            }
        }
    }
    departures
}

fn assert_none(departures: Vec<String>) {
    assert!(departures.is_empty(), "{}", departures.join("\n"));
}

/// Hold every shifted run to its side's base run with no difference at all.
fn assert_translates(name: &str, toml: &str, offsets: &[f64], scenario: Scenario) {
    assert_none(departures_from_base(
        name,
        toml,
        offsets,
        scenario,
        first_difference,
    ));
}

/// Every shifted run that strays from its side's base run by more than
/// `tolerance`.
fn departures_beyond(
    name: &str,
    toml: &str,
    offsets: &[f64],
    tolerance: Tolerance,
    scenario: Scenario,
) -> Vec<String> {
    departures_from_base(name, toml, offsets, scenario, |base, shifted| {
        first_departure(base, shifted, tolerance)
    })
}

/// Hold every shifted run to its side's base run within `tolerance`.
fn assert_translates_within(
    name: &str,
    toml: &str,
    offsets: &[f64],
    tolerance: Tolerance,
    scenario: Scenario,
) {
    assert_none(departures_beyond(name, toml, offsets, tolerance, scenario));
}

/// The app id an element answers to, a stand-in's included.
fn name_of(w: &StageWindow) -> String {
    w.app_id_or_class().unwrap_or_default()
}

/// Assert, where `o` is [`Origin::in_typed_range`], that the scenario did
/// `what`.
fn did(o: Origin, what: &str, done: bool) {
    assert!(!o.in_typed_range() || done, "the scenario did not {what}");
}

/// The element `app_id` on the stage, a stand-in's included.
fn element(f: &mut Fixture, app_id: &str) -> StageWindow {
    f.state()
        .stage
        .windows()
        .find(|w| name_of(w) == app_id)
        .cloned()
        .unwrap_or_else(|| panic!("no {app_id} on the stage"))
}

/// Where an element sits, from the origin, and its size.
type Frame = ((f64, f64), Size<i32, Logical>);

/// The element `app_id`'s [`Frame`].
fn frame_of(f: &mut Fixture, o: Origin, app_id: &str) -> Frame {
    let w = element(f, app_id);
    let at = f.state().stage.position_of(&w).unwrap();
    (o.back_loc(at), w.geometry().size)
}

fn rect((at, size): Frame) -> Rectangle<f64, Logical> {
    Rectangle::new(at.into(), size.to_f64())
}

/// Whether no two of `frames` overlap.
fn apart(frames: &[Frame]) -> bool {
    frames
        .iter()
        .enumerate()
        .all(|(i, &a)| frames[i + 1..].iter().all(|&b| !rect(a).overlaps(rect(b))))
}

fn focused_name(f: &mut Fixture) -> Option<String> {
    f.state().focused_element().map(|w| name_of(&w))
}

fn pan_grab_held(f: &mut Fixture) -> bool {
    f.state()
        .seat
        .get_pointer()
        .unwrap()
        .with_grab(|_, grab| grab.is::<crate::grabs::PanGrab>())
        .unwrap_or(false)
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
    let os = f.state().with_output_state(|os| os.clone()).unwrap();
    rec.note(
        format!("{step}: synced camera"),
        o.back_loc(os.synced_camera),
    );
    let overview_return = os.overview_return.map(|(c, z)| (o.back(c), z));
    let home_return = os.home_return.as_ref().map(|r| (o.back(r.camera), r.zoom));
    let fullscreen_return = os.fullscreen_return.as_ref();
    for (which, back) in [
        ("overview", overview_return),
        ("home", home_return),
        (
            "fullscreen",
            fullscreen_return.map(|r| (o.back(r.camera), r.zoom)),
        ),
    ] {
        rec.note(format!("{step}: {which} return camera"), back.map(|b| b.0));
        rec.note(format!("{step}: {which} return zoom"), back.map(|b| b.1));
    }
    rec.note(
        format!("{step}: fullscreen return pin"),
        fullscreen_return.map(|r| r.pinned.clone()),
    );
    rec.note(format!("{step}: edge pan velocity"), os.edge_pan_velocity);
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
        rec.note(field("fit"), stage.fit_saved(w).map(|saved| saved.size));
        let push = stage
            .fit_push(w)
            .map(|p| (o.back_rect(&p.fitted), o.back_rect(&p.home)));
        rec.note(field("fit push"), push);
        let fill = stage.fill_saved(w).map(|s| {
            (
                o.back_loc(s.pre_fill_position),
                stage.own_size(w),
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
                .map(|r| (r.target_center.map(|c| o.back(c)), r.pre_exit_size));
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
                rec.note(format!("{field}: {} window", w.app_id), w);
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

/// Map a client window `app_id` of `size` and move it to `at` from the origin. The
/// view stays: gone to where the window opened, it would be up to a pixel further
/// for every odd size, and the next window would open there.
fn window_at(
    f: &mut Fixture,
    o: Origin,
    app_id: &str,
    size: (u16, u16),
    at: (i32, i32),
) -> (ClientId, WlSurface, Window) {
    let view = (f.state().camera(), f.state().zoom());
    let id = f.add_client();
    let surface = map_window(f, id, app_id, size);
    park_view(f, view.0, view.1);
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
pub(super) fn settle_all(f: &mut Fixture) {
    for _ in 0..MAX_TICKS {
        if !moving(f) {
            return;
        }
        let state = f.state();
        state.tick_window_animations(TICK);
        state.tick_viewports(TICK);
    }
    panic!("the scene did not settle within {MAX_TICKS} frames");
}

/// Whether a window animation runs, or on any output a flight or a coast.
fn moving(f: &mut Fixture) -> bool {
    let state = f.state();
    state.window_animations.is_active()
        || state.space.outputs().any(|output| {
            let os = output_state(output);
            os.camera_target.is_some() || os.zoom_target.is_some() || os.momentum.coasting
        })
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
    let frames = ["a", "b", "c"].map(|name| frame_of(f, o, name));
    did(
        o,
        &format!("open the three clear of each other: {frames:?}"),
        apart(&frames),
    );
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
    let [first, second, third] = ["first", "second", "third"].map(|name| frame_of(f, o, name).0);
    did(
        o,
        &format!("cascade the three: {first:?}, {second:?}, {third:?}"),
        first != second && second != third && first != third,
    );
    rec
}

const CENTER_PLACEMENT: &str = "window_placement = \"center\"\n";
const CURSOR_PLACEMENT: &str = "window_placement = \"cursor\"\n";

#[test]
fn a_cascade_translates() {
    assert_translates(
        "cascade",
        CENTER_PLACEMENT,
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
    let opened = frame_of(f, o, "new");
    did(
        o,
        &format!("open the window under the cursor: {opened:?}"),
        rect(opened).contains((700.0, 400.0)),
    );
    rec
}

#[test]
fn a_cursor_spawn_translates() {
    assert_translates(
        "cursor spawn",
        CURSOR_PLACEMENT,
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
    let (dropped, _) = frame_of(f, o, "a");
    did(o, &format!("drag a: {dropped:?}"), dropped.0 > 600.0);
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
    let (dropped, _) = frame_of(f, o, "s");
    did(
        o,
        &format!("drag the stand-in: {dropped:?}"),
        dropped.0 > 600.0,
    );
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
    let [a, b, c] = ["a", "b", "c"].map(|name| frame_of(f, o, name).0);
    did(
        o,
        &format!("drag a and b together and leave c: {a:?}, {b:?}, {c:?}"),
        a != (300.0, 300.0) && (b.0 - a.0, b.1 - a.1) == (413.0, 0.0) && c == (1500.0, 750.0),
    );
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
    let (a, b) = (frame_of(f, o, "a"), frame_of(f, o, "b"));
    did(
        o,
        &format!("widen a and push b: {a:?}, {b:?}"),
        a.1.w > 401 && b.0.0 > 713.0,
    );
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
        let ((x, y), size) = frame_of(f, o, "a");
        did(
            o,
            &format!(
                "resize a by its {step}, keeping its far edges: {:?}",
                ((x, y), size)
            ),
            (x + f64::from(size.w), y + f64::from(size.h)) == (701.0, 601.0)
                && size.w > 401
                && (step == "left edge" || size.h > 301),
        );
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
/// landing every flight: in, then back out, as `is_in` tells.
fn toggle_twice(
    f: &mut Fixture,
    o: Origin,
    a: &(ClientId, WlSurface, Window),
    action: Action,
    is_in: fn(&mut Fixture, &StageWindow) -> bool,
    rec: &mut Record,
) {
    for (step, want_in) in [("in", true), ("out", false)] {
        f.state().execute_action(&action);
        adopt(f, a);
        settle_all(f);
        observe(f, o, step, rec);
        let in_now = is_in(f, &StageWindow::Client(a.2.clone()));
        did(
            o,
            &format!("take a {step} by {action:?}"),
            in_now == want_in,
        );
    }
}

/// The odd-sized `a`, whose centre sits on a half pixel, fit to the view and
/// back.
fn fit_and_unfit(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let [a, _] = a_and_b(f, o, 1100);
    observe(f, o, "set up", &mut rec);
    let fit = |f: &mut Fixture, a: &StageWindow| f.state().stage.fit_saved(a).is_some();
    toggle_twice(f, o, &a, Action::FitWindow, fit, &mut rec);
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
    let filled = |f: &mut Fixture, a: &StageWindow| f.state().stage.fill_saved(a).is_some();
    toggle_twice(f, o, &a, Action::FillWindow, filled, &mut rec);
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
    let fullscreen = |f: &mut Fixture, a: &StageWindow| {
        f.state()
            .stage
            .fullscreen_entries()
            .any(|(_, e)| &e.window == a)
    };
    toggle_twice(f, o, &a, Action::ToggleFullscreen, fullscreen, &mut rec);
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
    let pinned = |f: &mut Fixture| {
        let a = element(f, "a");
        f.state().stage.pin_of(&a).is_some()
    };
    observe_reply(f, o, "pinned", "pin", pin(true), &mut rec);
    settle_all(f);
    observe(f, o, "pinned", &mut rec);
    did(o, "pin a", pinned(f));
    observe_reply(f, o, "zoomed", "zoom", Request::Zoom(Some(0.5)), &mut rec);
    settle_all(f);
    f.state().update_output_from_camera();
    // The zoom carries the pointer by a warp each tick, each off by up to a
    // grid step, and the grid coarsens with distance: put it back on a
    // quarter pixel, as any later motion would.
    pointer_to(f, &FakeDevice::mouse(), o.pt(800.25, 600.5));
    observe(f, o, "zoomed", &mut rec);
    did(o, "zoom out to 0.5", f.state().zoom() == 0.5);
    observe_reply(f, o, "unpinned", "pin", pin(false), &mut rec);
    settle_all(f);
    observe(f, o, "unpinned", &mut rec);
    did(o, "unpin a", !pinned(f));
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
        let before = frame_of(f, o, "a");
        f.state().execute_action(&action);
        adopt(f, &a);
        settle_all(f);
        observe(f, o, &format!("{action:?}"), &mut rec);
        let after = frame_of(f, o, "a");
        did(
            o,
            &format!("move or grow a by {action:?}: {before:?} to {after:?}"),
            after != before,
        );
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
    // Each move centres the window on the point it names, Y-up.
    let moved = (frame_of(f, o, "a").0, frame_of(f, o, "b").0);
    did(
        o,
        &format!("move a and b: {moved:?}"),
        moved == ((501.0, 150.0), (1100.0, 301.0)),
    );
    for (what, request) in [
        (
            "a position",
            Request::Move {
                window: None,
                to: None,
            },
        ),
        (
            "b position",
            Request::Move {
                window: Some(WindowSelector::AppId("b".into())),
                to: None,
            },
        ),
        (
            "size",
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
    // The view's centre on the point it names, Y-up.
    let camera = o.back(f.state().camera());
    did(
        o,
        &format!("set the camera: {camera:?}"),
        camera == (540.0, 360.0),
    );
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
    let (at, _) = frame_of(f, o, "a");
    did(
        o,
        &format!("move a to the bookmark: {at:?}"),
        at == (801.0, 851.0),
    );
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

/// Map a popup positioned by `props` on `parent`, note where it was
/// configured relative to its parent, and take it down again. Returns that
/// position.
fn place_popup(
    f: &mut Fixture,
    (id, parent, _): &(ClientId, WlSurface, Window),
    what: &str,
    props: PopupProps,
    rec: &mut Record,
) -> (i32, i32) {
    let popup = map_popup_with(f, *id, parent, props);
    let configure = f.client(*id).popup(&popup).pending_configure;
    rec.note(format!("{what} popup position"), configure.pos);
    rec.note(format!("{what} popup size"), configure.size);
    f.client(*id).popup(&popup).destroy();
    f.double_roundtrip(*id);
    configure.pos
}

/// Popups on `a`, whose right and bottom edges sit near the view's: one slides
/// back on screen, one flips to the other side of its anchor.
fn popups_on_screen(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let a = window_at(f, o, "a", (401, 301), (1400, 700));
    focus(f, &a.2);
    settle_view_at(f, o, (0.0, 0.0));
    observe(f, o, "set up", &mut rec);
    let sliding = PopupProps {
        anchor_rect: (390, 290, 1, 1),
        anchor: Anchor::BottomRight,
        gravity: Gravity::BottomRight,
        constraint_adjustment: ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY,
        ..Default::default()
    };
    // Its 200x100 would end at (1991, 1091) on screen, so it slides back to
    // end on the view's edges.
    let slid = place_popup(f, &a, "sliding", sliding, &mut rec);
    did(o, &format!("slide the popup: {slid:?}"), slid == (320, 280));
    let flipping = PopupProps {
        anchor_rect: (390, 140, 1, 1),
        anchor: Anchor::Right,
        gravity: Gravity::Right,
        constraint_adjustment: ConstraintAdjustment::FlipX | ConstraintAdjustment::FlipY,
        ..Default::default()
    };
    // It would end at 1991 too, so it flips to end on its anchor's left.
    let flipped = place_popup(f, &a, "flipping", flipping, &mut rec);
    did(
        o,
        &format!("flip the popup: {flipped:?}"),
        flipped == (190, 90),
    );
    rec
}

#[test]
fn popups_on_a_parent_on_screen_translate() {
    assert_translates(
        "popups on a parent on screen",
        "",
        &WITH_WHOLE_PIXEL_OFFSET,
        popups_on_screen,
    );
}

/// Popups on a parent 3e9 px past the view, further than an i32 reaches: the
/// view made relative to the parent is clamped to the positioner's range, and
/// a popup that may slide or flip lands where that clamped view sends it.
fn popups_far_off_screen(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let id = f.add_client();
    let surface = map_window(f, id, "far", (401, 301));
    let window = window_by_app_id(f, "far").unwrap();
    let far = CanvasLoc::rounded(o.pt(o.outward(3e9), 300.0));
    f.state().map_window(window.clone(), far, false);
    settle_view_at(f, o, (0.0, 0.0));
    observe(f, o, "set up", &mut rec);
    let parent = (id, surface, window);
    // The 200x100 popup centred on the parent's top-left, 700 px right of it.
    let natural = (600, -50);
    // The view's left edge from the parent, 3e9 px away, clamped; and the
    // popup slid to lie within the view's 1920 px from there.
    let view_left = -o.outward(REL_I32_BOUND);
    let slid = (600f64.clamp(view_left, view_left + 1720.0) as i32, -50);
    for (what, adjustment, lands) in [
        ("unadjusted", ConstraintAdjustment::empty(), natural),
        (
            "sliding",
            ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY,
            slid,
        ),
        // Flipped about its centred anchor, it fits no better, so it stays.
        (
            "flipping",
            ConstraintAdjustment::FlipX | ConstraintAdjustment::FlipY,
            natural,
        ),
    ] {
        let props = PopupProps {
            offset: (700, 0),
            constraint_adjustment: adjustment,
            ..Default::default()
        };
        let at = place_popup(f, &parent, what, props, &mut rec);
        did(
            o,
            &format!("place the {what} popup at {lands:?}: {at:?}"),
            at == lands,
        );
    }
    rec
}

#[test]
fn popups_on_a_parent_far_off_screen_translate() {
    assert_translates(
        "popups on a parent far off screen",
        "",
        &WITH_WHOLE_PIXEL_OFFSET,
        popups_far_off_screen,
    );
}

/// `a` focused with `b` in view to its right, `c` past the view's right edge
/// and `d` below its bottom edge: focus-nearest right twice, centre-nearest
/// back left, focus-nearest down.
fn nearest_navigation(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    window_at(f, o, "c", (301, 201), (2400, 350));
    window_at(f, o, "d", (251, 151), (1150, 1400));
    a_and_b(f, o, 1100);
    observe(f, o, "set up", &mut rec);
    for (i, (action, lands_on)) in [
        (Action::FocusNearest(Direction::Right), "b"),
        (Action::FocusNearest(Direction::Right), "c"),
        (Action::CenterNearest(Direction::Left), "b"),
        (Action::FocusNearest(Direction::Down), "d"),
    ]
    .into_iter()
    .enumerate()
    {
        f.state().execute_action(&action);
        settle_all(f);
        observe(f, o, &format!("{i}: {action:?}"), &mut rec);
        let focused = focused_name(f);
        did(
            o,
            &format!("focus {lands_on} by {action:?}: {focused:?}"),
            focused.as_deref() == Some(lands_on),
        );
    }
    rec
}

#[test]
fn focus_nearest_and_centre_nearest_translate() {
    assert_translates(
        "focus-nearest and centre-nearest",
        "",
        &WITH_WHOLE_PIXEL_OFFSET,
        nearest_navigation,
    );
}

/// Put the pointer back on a quarter pixel after a zoom flight: each tick
/// carries it by a warp, each off by up to a grid step, and the grid coarsens
/// with distance, as [`pin_zoom_unpin`] says.
fn replace_pointer(f: &mut Fixture, o: Origin) {
    pointer_to(f, &FakeDevice::mouse(), o.pt(800.25, 600.5));
}

/// `a` and `b` spread 3520 px wide, twice the 1760 px the 80 px fit padding
/// leaves of the view, so the fit zooms out to exactly 0.5; then the toggle
/// back.
fn zoom_to_fit_and_back(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    a_and_b(f, o, 3519);
    observe(f, o, "set up", &mut rec);
    for (step, zoom) in [("fit", 0.5), ("back", 1.0)] {
        f.state().execute_action(&Action::ZoomToFit);
        settle_all(f);
        replace_pointer(f, o);
        observe(f, o, step, &mut rec);
        let now = f.state().zoom();
        did(o, &format!("zoom to {zoom} on {step}: {now}"), now == zoom);
    }
    rec
}

#[test]
fn zoom_to_fit_and_back_translate() {
    assert_translates("zoom-to-fit and back", "", &OFFSETS, zoom_to_fit_and_back);
}

/// A bookmark `name` at `(x, y)` from the origin, set over IPC.
fn bookmark(f: &mut Fixture, o: Origin, name: &str, (x, y): (i64, i64), rec: &mut Record) {
    let (x, y) = o.rule(x, y);
    let mark = Request::Bookmark {
        name: Some(name.into()),
        to: Some((x as f64, y as f64)),
        delete: false,
    };
    observe_reply(f, o, "bookmark set", "reply", mark, rec);
}

/// Camera flights to their landings: to a bookmark, and to `b` from zoom 0.5,
/// the zoom reset on the way and the camera held to an anchor every tick.
fn camera_flights(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let [_, b] = a_and_b(f, o, 1100);
    observe(f, o, "set up", &mut rec);
    bookmark(f, o, "far", (2500, -1500), &mut rec);
    f.state()
        .execute_action(&Action::GoToBookmark("far".into()));
    settle_all(f);
    observe(f, o, "at the bookmark", &mut rec);
    let camera = o.back(f.state().camera());
    did(
        o,
        &format!("centre the view on the bookmark: {camera:?}"),
        camera == BOOKMARKED_CAMERA,
    );
    park_view(f, o.pt(-500.0, -300.0), 0.5);
    f.state().update_output_from_camera();
    f.state().navigate_to_window(&b.2, NavZoom::Reset);
    settle_all(f);
    replace_pointer(f, o);
    observe(f, o, "at b", &mut rec);
    let (camera, zoom) = (o.back(f.state().camera()), f.state().zoom());
    let view = Rectangle::new(camera.into(), (1920.0, 1080.0).into());
    let b = rect(frame_of(f, o, "b"));
    did(
        o,
        &format!("bring b into a view at zoom 1: {camera:?} at {zoom}"),
        zoom == 1.0 && view.contains_rect(b),
    );
    rec
}

/// Where the view lands centred on the bookmark at (2500, -1500), Y-up, from
/// the origin.
const BOOKMARKED_CAMERA: (f64, f64) = (2500.0 - 960.0, 1500.0 - 540.0);

#[test]
fn camera_flights_translate() {
    assert_translates("camera flights", "", &OFFSETS, camera_flights);
}

/// A pan grab pressed on empty canvas and held still while a flight to a
/// bookmark runs: each tick's warp reaches the grab as a motion that moved
/// nothing on screen, so the flight lands, and the release is a click.
fn flight_under_a_held_pan_grab(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    a_and_b(f, o, 1100);
    bookmark(f, o, "far", (2500, -1500), &mut rec);
    let mouse = FakeDevice::mouse();
    key_press(f, KEY_LEFTMETA);
    pointer_to(f, &mouse, o.pt(960.25, 800.75));
    press(f, &mouse, BTN_LEFT);
    rec.note("pan grab", pan_grab_held(f));
    observe(f, o, "pressed", &mut rec);
    f.state()
        .execute_action(&Action::GoToBookmark("far".into()));
    // A grab lost cannot come back without a new press, so one held as the
    // flight sets off and again once it lands was held all the way.
    let flying = f.state().camera_target().is_some();
    did(
        o,
        "set off under a held pan grab",
        flying && pan_grab_held(f),
    );
    settle_all(f);
    observe(f, o, "landed", &mut rec);
    let camera = o.back(f.state().camera());
    did(
        o,
        &format!("land on the bookmark under the pan grab: {camera:?}"),
        camera == BOOKMARKED_CAMERA && pan_grab_held(f),
    );
    release(f, &mouse, BTN_LEFT);
    key_release(f, KEY_LEFTMETA);
    settle_all(f);
    observe(f, o, "released", &mut rec);
    rec
}

#[test]
fn a_flight_under_a_held_pan_grab_translates() {
    assert_translates(
        "flight under a held pan grab",
        "",
        &OFFSETS,
        flight_under_a_held_pan_grab,
    );
}

/// `a` sent to a second output, right of the first and zoomed out to 0.5
/// over another part of the scene, and back.
fn send_to_output_and_back(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    a_and_b(f, o, 1100);
    let second = f.add_output(2, (1280, 720));
    {
        let mut os = output_state(&second);
        os.camera = o.pt(3000.0, 2000.0);
        os.zoom = 0.5;
    }
    f.state().update_output_from_camera();
    observe(f, o, "set up", &mut rec);
    // What each output shows, from the origin: the second 1280x720 at 0.5.
    let first = Rectangle::new((0.0, 0.0).into(), (1920.0, 1080.0).into());
    let second = Rectangle::new((3000.0, 2000.0).into(), (2560.0, 1440.0).into());
    for (dir, view) in [(Direction::Right, second), (Direction::Left, first)] {
        let step = format!("sent {dir:?}");
        f.state().execute_action(&Action::SendToOutput(dir));
        settle_all(f);
        observe(f, o, &step, &mut rec);
        let a = frame_of(f, o, "a");
        did(
            o,
            &format!("send a into {view:?}: {a:?}"),
            view.contains_rect(rect(a)),
        );
    }
    rec
}

#[test]
fn send_to_output_and_back_translates() {
    assert_translates(
        "send-to-output and back",
        "",
        &WITH_WHOLE_PIXEL_OFFSET,
        send_to_output_and_back,
    );
}

/// The rules the rule scenarios map under, written around `o`: `placed`
/// centred on a canvas point, `pinned` pinned to the screen, and a
/// canvas-layer `widget` centred on another canvas point.
fn rules(o: Origin) -> String {
    let (px, py) = o.rule(700, -400);
    let (wx, wy) = o.rule(1500, -900);
    format!(
        "[[window_rules]]\napp_id = \"placed\"\nposition = [{px}, {py}]\n\n\
         [[window_rules]]\napp_id = \"pinned\"\npinned_to_screen = true\n\
         position = [200, -150]\nsize = [320, 240]\n\n\
         [[layer_rules]]\nnamespace = \"widget\"\nposition = [{wx}, {wy}]\n"
    )
}

/// Load [`rules`] for `o` as a config reload does, noting how many lines of
/// it the loader warned about.
fn load_rules(f: &mut Fixture, o: Origin, rec: &mut Record) {
    let toml = rules(o);
    let (_, warnings) = Config::from_toml_collect(&toml).unwrap();
    rec.note("rule warnings", warnings.len());
    f.state().reload_config_from_contents(&toml);
}

/// An odd-sized window a rule centres on a canvas point.
fn rule_placed_window(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    load_rules(f, o, &mut rec);
    let id = f.add_client();
    map_window(f, id, "placed", (401, 301));
    settle_all(f);
    observe(f, o, "opened", &mut rec);
    // Centred on (700, 400), the size halved as an i32.
    let (at, _) = frame_of(f, o, "placed");
    did(
        o,
        &format!("place the window by its rule: {at:?}"),
        at == (500.0, 250.0),
    );
    rec
}

#[test]
fn a_rule_placed_window_translates() {
    assert_translates(
        "rule-placed window",
        "",
        &WITH_WHOLE_PIXEL_OFFSET,
        rule_placed_window,
    );
}

/// A window a rule pins to the screen, its canvas position following the
/// camera.
fn rule_pinned_window(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    load_rules(f, o, &mut rec);
    let id = f.add_client();
    map_window(f, id, "pinned", (320, 240));
    settle_all(f);
    observe(f, o, "opened", &mut rec);
    let pinned = element(f, "pinned");
    let site = f.state().stage.pin_of(&pinned).cloned();
    did(
        o,
        &format!("pin the window by its rule: {site:?}"),
        site.is_some(),
    );
    rec
}

#[test]
fn a_rule_pinned_window_translates() {
    assert_translates(
        "rule-pinned window",
        "",
        &WITH_WHOLE_PIXEL_OFFSET,
        rule_pinned_window,
    );
}

/// An odd-sized layer surface a rule turns into a canvas widget centred on a
/// canvas point.
fn rule_placed_widget(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    load_rules(f, o, &mut rec);
    let id = f.add_client();
    map_top_layer(f, id, "widget", (201, 151), None);
    settle_all(f);
    let layers: Vec<_> = f
        .state()
        .canvas_layers
        .iter()
        .map(|l| {
            (
                l.namespace.clone(),
                o.back_rule(l.rule_position),
                l.position.map(|p| o.back_loc(p)),
            )
        })
        .collect();
    // Centred on (1500, 900), the size halved as an i32.
    let placed = [("widget".to_string(), (1500, -900), Some((1400.0, 825.0)))];
    did(
        o,
        &format!("make the widget a canvas layer where its rule says: {layers:?}"),
        layers == placed,
    );
    rec.note("canvas layers", layers);
    observe(f, o, "opened", &mut rec);
    rec
}

#[test]
fn a_rule_placed_widget_translates() {
    assert_translates(
        "rule-placed widget",
        "",
        &WITH_WHOLE_PIXEL_OFFSET,
        rule_placed_widget,
    );
}

pub(super) const RESTORE_WINDOWS: &str = "[session]\nrestore_windows = true\n";

/// `a` and `b` and a parked view saved to a session file, and a fresh
/// compositor restored from it. Returns what was saved and the restored
/// compositor, its pointer on its view's centre.
pub(super) fn save_and_restore(f: &mut Fixture, o: Origin) -> (SessionEnvelope, Fixture) {
    let dir = TempDir::new();
    let path = dir.path().join("session.json");
    f.state().session_store.path = Some(path.clone());
    // Neither window needs a desktop entry: a relaunch command is enough.
    f.state().desktop_entry_cache = Some(DesktopEntryCache::new(vec![dir.path().to_path_buf()]));
    for (_, _, window) in a_and_b(f, o, 1100) {
        let name = window.app_id_or_class().unwrap_or_default();
        let command = RelaunchCommand::new(vec![name], None).unwrap();
        RelaunchCommand::set(&window, Some(command));
    }
    park_view(f, o.pt(-300.0, 200.0), 1.0);
    f.state().update_output_from_camera();
    f.state().session_store_write_now();
    let saved = session::read(&path);

    let mut restored = Fixture::with_config(config(RESTORE_WINDOWS));
    restored.skip_baseline_check();
    restored.state().session_store.path = Some(path);
    restored.state().load_session();
    // Nothing writes to the file once its directory is gone.
    restored.state().session_store.path = None;
    restored.hotplug_output(1, (1920, 1080));
    let centre = restored.state().camera() + Point::from((960.0, 540.0));
    pointer_to(&mut restored, &FakeDevice::mouse(), centre);
    (saved, restored)
}

/// [`save_and_restore`]: the saved entries and camera, and the restored
/// compositor, all read from the origin.
fn session_save_and_restore(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let (saved, mut restored) = save_and_restore(f, o);
    for entry in &saved.entries {
        let name = &entry.app_id;
        let position = o.back_rule((entry.position[0], entry.position[1]));
        rec.note(format!("saved {name} position"), position);
        rec.note(format!("saved {name} size"), entry.size);
        rec.note(
            format!("saved {name} origin and focus"),
            (entry.origin, entry.focused),
        );
    }
    for (name, view) in &saved.outputs {
        let camera = o.back(Point::from((view.camera[0], view.camera[1])));
        rec.note(format!("saved {name} camera"), camera);
        rec.note(format!("saved {name} zoom"), view.zoom);
    }
    observe(&mut restored, o, "restored", &mut rec);
    let restored_count = restored.state().stage.windows().count();
    did(
        o,
        &format!(
            "save two windows and restore them: {} saved, {restored_count} restored",
            saved.entries.len()
        ),
        saved.entries.len() == 2 && restored_count == 2,
    );
    rec
}

#[test]
fn session_save_and_restore_translate() {
    assert_translates(
        "session save and restore",
        RESTORE_WINDOWS,
        &WITH_WHOLE_PIXEL_OFFSET,
        session_save_and_restore,
    );
}

/// [`client_drag_with_snap`] at zoom 0.7, then focus-nearest right twice: to
/// `b` in view, and on to `c` past the view's edge.
fn drag_and_step_at_zoom_point_seven(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    window_at(f, o, "c", (301, 201), (2900, 350));
    a_and_b(f, o, 1100);
    park_view(f, o.pt(-100.0, -50.0), 0.7);
    f.state().update_output_from_camera();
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
    let (dropped, _) = frame_of(f, o, "a");
    did(o, &format!("drag a: {dropped:?}"), dropped.0 > 600.0);
    for (step, lands_on) in [("to b", "b"), ("to c", "c")] {
        f.state()
            .execute_action(&Action::FocusNearest(Direction::Right));
        settle_all(f);
        observe(f, o, step, &mut rec);
        let focused = focused_name(f);
        did(
            o,
            &format!("step {step}: {focused:?}"),
            focused.as_deref() == Some(lands_on),
        );
    }
    rec
}

#[test]
fn a_drag_and_steps_at_zoom_point_seven_translate_within_a_pixel() {
    assert_translates_within(
        "drag and steps at zoom 0.7",
        "",
        &TOLERANT_OFFSET,
        CLOSE,
        drag_and_step_at_zoom_point_seven,
    );
}

/// A two-finger fling on empty canvas, coasting to rest after the lift.
fn fling_to_rest(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    a_and_b(f, o, 1100);
    observe(f, o, "set up", &mut rec);
    let touchpad = FakeDevice::touchpad();
    for time in [20_000, 20_008, 20_016] {
        trackpad_scroll_axes_at(f, &touchpad, (Some(-30.0), Some(20.0)), time);
    }
    trackpad_scroll_lift_at(f, &touchpad, 20_024);
    observe(f, o, "lifted", &mut rec);
    let lifted = f.state().camera();
    let coasting = f.state().with_output_state(|os| os.momentum.coasting);
    did(o, "coast after the lift", coasting == Some(true));
    settle_all(f);
    observe(f, o, "at rest", &mut rec);
    let coasted = f.state().camera() - lifted;
    did(
        o,
        &format!("coast a long way: {coasted:?}"),
        coasted.x.hypot(coasted.y) >= MIN_COAST,
    );
    rec
}

/// How far the fling coasts at the least, in px.
const MIN_COAST: f64 = 2000.0;

#[test]
fn a_fling_coasting_to_rest_translates_within_a_pixel() {
    assert_translates_within(
        "fling coasting to rest",
        "",
        &TOLERANT_OFFSET,
        CLOSE,
        fling_to_rest,
    );
}

/// `a` dragged by alt+left into the view's right edge zone and held there for
/// half a second of frames while the view pans under it, then dropped.
fn edge_pan_under_a_drag(f: &mut Fixture, o: Origin) -> Record {
    let mut rec = Record::default();
    let a = window_at(f, o, "a", (401, 301), (300, 300));
    focus(f, &a.2);
    settle_view_at(f, o, (0.0, 0.0));
    observe(f, o, "set up", &mut rec);
    let mouse = FakeDevice::mouse();
    key_press(f, KEY_LEFTALT);
    pointer_to(f, &mouse, o.pt(500.25, 450.75));
    press(f, &mouse, BTN_LEFT);
    pointer_to(f, &mouse, o.pt(1880.25, 700.5));
    observe(f, o, "in the edge zone", &mut rec);
    let in_the_zone = f.state().camera();
    for _ in 0..30 {
        f.state().tick_window_animations(TICK);
        f.state().tick_viewports(TICK);
    }
    observe(f, o, "panned", &mut rec);
    let panned = f.state().camera() - in_the_zone;
    did(
        o,
        &format!("pan the view right under the drag: {panned:?}"),
        panned.x > 100.0 && panned.y == 0.0,
    );
    release(f, &mouse, BTN_LEFT);
    key_release(f, KEY_LEFTALT);
    settle_all(f);
    observe(f, o, "dropped", &mut rec);
    rec
}

#[test]
fn an_edge_pan_under_a_drag_translates_within_a_pixel() {
    assert_translates_within(
        "edge pan under a drag",
        "",
        &TOLERANT_OFFSET,
        CLOSE,
        edge_pan_under_a_drag,
    );
}

/// Every scenario in this file, with its config.
pub(super) const SCENARIOS: &[Case] = &[
    Case {
        name: "auto placement",
        toml: "",
        scenario: auto_placement,
    },
    Case {
        name: "cascade",
        toml: CENTER_PLACEMENT,
        scenario: cascade,
    },
    Case {
        name: "cursor spawn",
        toml: CURSOR_PLACEMENT,
        scenario: cursor_spawn,
    },
    Case {
        name: "client drag with snapping",
        toml: "",
        scenario: client_drag_with_snap,
    },
    Case {
        name: "stand-in drag with snapping",
        toml: "",
        scenario: stand_in_drag_with_snap,
    },
    Case {
        name: "cluster move",
        toml: "",
        scenario: cluster_move,
    },
    Case {
        name: "cluster resize",
        toml: "",
        scenario: cluster_resize,
    },
    Case {
        name: "resize with an anchored edge",
        toml: "",
        scenario: anchored_edge_resize,
    },
    Case {
        name: "fit and unfit",
        toml: "",
        scenario: fit_and_unfit,
    },
    Case {
        name: "fill and unfill",
        toml: "",
        scenario: fill_and_unfill,
    },
    Case {
        name: "fullscreen in and out",
        toml: "",
        scenario: fullscreen_in_and_out,
    },
    Case {
        name: "pin, zoom, unpin",
        toml: "",
        scenario: pin_zoom_unpin,
    },
    Case {
        name: "keyboard nudge and snap",
        toml: "",
        scenario: keyboard_nudge_and_snap,
    },
    Case {
        name: "msg move and msg state",
        toml: "",
        scenario: ipc_move_and_state,
    },
    Case {
        name: "popups on a parent on screen",
        toml: "",
        scenario: popups_on_screen,
    },
    Case {
        name: "popups on a parent far off screen",
        toml: "",
        scenario: popups_far_off_screen,
    },
    Case {
        name: "focus-nearest and centre-nearest",
        toml: "",
        scenario: nearest_navigation,
    },
    Case {
        name: "zoom-to-fit and back",
        toml: "",
        scenario: zoom_to_fit_and_back,
    },
    Case {
        name: "camera flights",
        toml: "",
        scenario: camera_flights,
    },
    Case {
        name: "flight under a held pan grab",
        toml: "",
        scenario: flight_under_a_held_pan_grab,
    },
    Case {
        name: "send-to-output and back",
        toml: "",
        scenario: send_to_output_and_back,
    },
    Case {
        name: "rule-placed window",
        toml: "",
        scenario: rule_placed_window,
    },
    Case {
        name: "rule-pinned window",
        toml: "",
        scenario: rule_pinned_window,
    },
    Case {
        name: "rule-placed widget",
        toml: "",
        scenario: rule_placed_widget,
    },
    Case {
        name: "session save and restore",
        toml: RESTORE_WINDOWS,
        scenario: session_save_and_restore,
    },
    Case {
        name: "drag and steps at zoom 0.7",
        toml: "",
        scenario: drag_and_step_at_zoom_point_seven,
    },
    Case {
        name: "fling coasting to rest",
        toml: "",
        scenario: fling_to_rest,
    },
    Case {
        name: "edge pan under a drag",
        toml: "",
        scenario: edge_pan_under_a_drag,
    },
];

/// Scenarios left out near the typed limit. The edge pan adds a fractional
/// step to the camera every frame, and on a 1 px grid each step rounds, 10.7
/// px to 11: after half a second the view is 8 px ahead of its base. The
/// camera moving in grid steps there is an accepted artifact.
const FRAME_STEPPED: [&str; 1] = ["edge pan under a drag"];

#[test]
fn every_scenario_lands_within_two_pixels_near_the_typed_limit() {
    assert_none(
        SCENARIOS
            .iter()
            .filter(|case| !FRAME_STEPPED.contains(&case.name))
            .flat_map(|case| {
                departures_beyond(
                    case.name,
                    case.toml,
                    &NEAR_THE_LIMIT,
                    AT_THE_LIMIT,
                    case.scenario,
                )
            })
            .collect(),
    );
}
