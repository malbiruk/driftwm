use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::fmt;
use std::ops::{Add, AddAssign, Sub, SubAssign};
use std::str::FromStr;
use std::time::{Duration, Instant};

use serde::de::IntoDeserializer;
use serde::{Deserialize, Serialize};
use smithay::utils::{Logical, Point, Rectangle, Size};

use crate::config::Direction;
use crate::layout::snap::SnapRect;

/// Hard floor for zoom — prevents division by zero / absurd values.
pub const MIN_ZOOM_FLOOR: f64 = 0.001;

/// Factor on the fit zoom that sets the zoom-out floor, for breathing room.
pub const ZOOM_OUT_BEYOND_FIT: f64 = 0.5;
/// One canvas px is one logical screen px (100%).
pub const NATIVE_ZOOM: f64 = 1.0;
/// The largest `[zoom] max` accepted: a magnifier's range. Rendering stays
/// exact far beyond it (element positions reach GL as f32, whole pixels up
/// to 2^24).
pub const ZOOM_MAX_LIMIT: f64 = 8.0;
/// Distance from `NATIVE_ZOOM` within which a zoom settles on it.
pub const ZOOM_SNAP_BAND: f64 = 0.05;

/// A position in screen-local coordinates (0,0 = top-left of the output).
#[derive(Debug, Clone, Copy)]
pub struct ScreenPos(pub Point<f64, Logical>);

/// A position in infinite canvas coordinates (absolute world position).
#[derive(Debug, Clone, Copy)]
pub struct CanvasPos(pub Point<f64, Logical>);

/// A whole-pixel location on the canvas: where a window, stand-in or widget
/// sits. Whole and finite by construction.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CanvasLoc {
    x: f64,
    y: f64,
}

impl CanvasLoc {
    /// The only way a value becomes a `CanvasLoc`. Mirrors what `as i32` does
    /// (NaN -> 0, saturate) and folds -0.0 into 0.0 so `==` is total. Callers
    /// pass whole values; rounding is theirs to name.
    fn new(x: f64, y: f64) -> Self {
        fn sanitise(v: f64) -> f64 {
            if v.is_nan() {
                0.0
            } else if v == f64::INFINITY {
                f64::MAX
            } else if v == f64::NEG_INFINITY {
                -f64::MAX
            } else {
                v + 0.0
            }
        }
        Self {
            x: sanitise(x),
            y: sanitise(y),
        }
    }

    pub fn x(self) -> f64 {
        self.x
    }

    pub fn y(self) -> f64 {
        self.y
    }

    /// Nearest whole location, ties away from zero.
    pub fn rounded(p: Point<f64, Logical>) -> Self {
        Self::new(p.x.round(), p.y.round())
    }

    /// Whole location toward zero.
    pub fn truncated(p: Point<f64, Logical>) -> Self {
        Self::new(p.x.trunc(), p.y.trunc())
    }

    pub fn to_f64(self) -> Point<f64, Logical> {
        Point::from((self.x, self.y))
    }

    /// Apply a float delta; the result is rounded (half away from zero), so a
    /// whole delta lands exactly. A non-finite delta leaves the location alone.
    pub fn moved_by(self, delta: Point<f64, Logical>) -> Self {
        if !delta.x.is_finite() || !delta.y.is_finite() {
            return self;
        }
        Self::rounded(self.to_f64() + delta)
    }
}

impl From<(i32, i32)> for CanvasLoc {
    fn from((x, y): (i32, i32)) -> Self {
        Self::new(x as f64, y as f64)
    }
}

impl Add<Point<i32, Logical>> for CanvasLoc {
    type Output = CanvasLoc;
    fn add(self, rhs: Point<i32, Logical>) -> CanvasLoc {
        Self::new(self.x + rhs.x as f64, self.y + rhs.y as f64)
    }
}

impl Sub<Point<i32, Logical>> for CanvasLoc {
    type Output = CanvasLoc;
    fn sub(self, rhs: Point<i32, Logical>) -> CanvasLoc {
        Self::new(self.x - rhs.x as f64, self.y - rhs.y as f64)
    }
}

impl AddAssign<Point<i32, Logical>> for CanvasLoc {
    fn add_assign(&mut self, rhs: Point<i32, Logical>) {
        *self = *self + rhs;
    }
}

impl SubAssign<Point<i32, Logical>> for CanvasLoc {
    fn sub_assign(&mut self, rhs: Point<i32, Logical>) {
        *self = *self - rhs;
    }
}

impl Sub<CanvasLoc> for CanvasLoc {
    type Output = Point<f64, Logical>;
    fn sub(self, rhs: CanvasLoc) -> Point<f64, Logical> {
        Point::from((self.x - rhs.x, self.y - rhs.y))
    }
}

/// A rect whose origin is a canvas location and whose size is a real integer size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasRect {
    pub loc: CanvasLoc,
    pub size: Size<i32, Logical>,
}

impl CanvasRect {
    pub fn new(loc: CanvasLoc, size: Size<i32, Logical>) -> Self {
        Self { loc, size }
    }

    pub fn to_f64(self) -> Rectangle<f64, Logical> {
        Rectangle::new(self.loc.to_f64(), self.size.to_f64())
    }
}

/// Largest magnitude `rel_i32` returns. The margin keeps later sums with a
/// size (at most a visible rect at the zoom floor, well under 2^24) from
/// overflowing i32.
pub const REL_I32_BOUND: f64 = (i32::MAX - (1 << 24)) as f64;

/// A camera-, window- or output-relative whole value as the i32 smithay wants,
/// clamped so that adding sizes to it afterwards cannot overflow. NaN gives 0.
pub fn rel_i32(v: f64) -> i32 {
    v.clamp(-REL_I32_BOUND, REL_I32_BOUND) as i32
}

/// Whether both coordinates are finite. A camera, a camera flight's target
/// and a zoom anchor only ever hold such a point: a step that overflows f64
/// is refused rather than stored.
pub fn is_finite_point(p: Point<f64, Logical>) -> bool {
    p.x.is_finite() && p.y.is_finite()
}

/// The gap between `|v|` and the next larger f64: the resolution of the
/// canvas at `v`. Non-finite input gives infinity.
pub fn grid_step(v: f64) -> f64 {
    if !v.is_finite() {
        return f64::INFINITY;
    }
    let a = v.abs();
    a.next_up() - a
}

/// screen_pos = (canvas_pos - camera) * zoom  ⟹  canvas = screen / zoom + camera
#[inline]
pub fn screen_to_canvas(screen: ScreenPos, camera: Point<f64, Logical>, zoom: f64) -> CanvasPos {
    CanvasPos(Point::from((
        screen.0.x / zoom + camera.x,
        screen.0.y / zoom + camera.y,
    )))
}

/// canvas_pos → screen_pos = (canvas - camera) * zoom
#[inline]
pub fn canvas_to_screen(canvas: CanvasPos, camera: Point<f64, Logical>, zoom: f64) -> ScreenPos {
    ScreenPos(Point::from((
        (canvas.0.x - camera.x) * zoom,
        (canvas.0.y - camera.y) * zoom,
    )))
}

/// Clamp a screen-local position into an output of `size`. The far bound is one
/// short of the edge so the result stays an addressable pixel of that output
/// rather than the first one of whatever sits beyond it.
#[inline]
pub fn clamp_to_output(pos: ScreenPos, size: Size<i32, Logical>) -> ScreenPos {
    ScreenPos(Point::from((
        pos.0.x.clamp(0.0, size.w as f64 - 1.0),
        pos.0.y.clamp(0.0, size.h as f64 - 1.0),
    )))
}

/// Clamp a point into `rect`, on the far sides `short` of the edge. In a rect
/// smaller than that the near side wins, where `f64::clamp` would panic.
pub fn clamp_to_rect(
    pos: Point<f64, Logical>,
    rect: Rectangle<f64, Logical>,
    short: f64,
) -> Point<f64, Logical> {
    let far = rect.loc + rect.size.to_point();
    Point::from((
        pos.x.min(far.x - short).max(rect.loc.x),
        pos.y.min(far.y - short).max(rect.loc.y),
    ))
}

/// Focus location for a screen-space surface (wlr layer, screen-pinned window):
/// smithay derives surface-local coords as `location - focus_loc` with the
/// pointer/touch location in canvas coords, so the surface's screen origin is
/// shifted by (canvas - screen) to make the subtraction come out in screen space.
#[inline]
pub fn screen_space_focus_loc(
    origin: ScreenPos,
    canvas: CanvasPos,
    screen: ScreenPos,
) -> Point<f64, Logical> {
    origin.0 + (canvas.0 - screen.0)
}

/// Inverse of [`screen_space_focus_loc`]: recover the surface's screen origin
/// from an adjusted focus location.
#[inline]
pub fn screen_space_origin(
    focus_loc: Point<f64, Logical>,
    canvas: CanvasPos,
    screen: ScreenPos,
) -> ScreenPos {
    ScreenPos(focus_loc - (canvas.0 - screen.0))
}

/// The canvas range `msg camera`, bookmarks and the config's navigation anchors
/// may point the view at. Hand motion is not capped, and navigating to a window
/// can go up to [`POSITION_LIMIT`], which a restored camera is checked against.
pub const CAMERA_LIMIT: f64 = 9e15;

/// The canvas range a typed or restored window position may lie in. The
/// camera's range plus headroom, so a window beside one at the camera's edge
/// survives a restore, and just under 2^53, so every whole pixel in it is an
/// exact f64. A window moved by hand past it is saved where it is and dropped at
/// the next restore.
pub const POSITION_LIMIT: i64 = 9_007_000_000_000_000;

/// The rule-space core: the centre, Y-up, of a rect whose top-left is
/// `(x, y)`. The size is halved as an i32, so an odd size truncates the same
/// way in both directions. Saturates at the i64 ends.
fn top_left_to_rule(x: i64, y: i64, size: Size<i32, Logical>) -> (i64, i64) {
    (
        x.saturating_add(i64::from(size.w / 2)),
        y.saturating_add(i64::from(size.h / 2)).saturating_neg(),
    )
}

/// Inverse of [`top_left_to_rule`].
fn rule_to_top_left(x: i64, y: i64, size: Size<i32, Logical>) -> (i64, i64) {
    (
        x.saturating_sub(i64::from(size.w / 2)),
        y.saturating_neg().saturating_sub(i64::from(size.h / 2)),
    )
}

/// Convert internal canvas coords (top-left origin, Y-down) to the user-facing
/// window-rule convention (center, Y-up) used by config rules, the state file, and IPC.
/// A location moved by hand past the i64 range saturates.
///
/// Chrome-blind: it converts whatever rect it is handed. Window callers want
/// [`content_to_rule`], which inflates to the visual frame first.
#[inline]
pub fn internal_to_rule(loc: CanvasLoc, size: Size<i32, Logical>) -> (i64, i64) {
    // A whole float converts exactly, and `as` saturates past the i64 ends.
    top_left_to_rule(loc.x() as i64, loc.y() as i64, size)
}

/// Inverse of [`internal_to_rule`], and chrome-blind in the same way.
/// [`rule_to_content`] is the window-shaped form.
#[inline]
pub fn rule_to_internal(x: i64, y: i64, size: Size<i32, Logical>) -> CanvasLoc {
    let (left, top) = rule_to_top_left(x, y, size);
    // Exact up to 2^53, which holds every accepted number; past it the
    // nearest float.
    CanvasLoc::new(left as f64, top as f64)
}

/// The compositor-drawn chrome around a window's content: the SSD title-bar
/// strip above it, and a border outside all four sides (outside the bar, too).
///
/// Every user-facing size and position — window-rule `size`/`position`, the
/// state file, `driftwm msg move`/`resize`, the durable session file — describes
/// the **visual frame**, content plus this chrome, so a script can lay windows
/// out without knowing which of them are server-decorated. Compositor state
/// stays content-space (`stage.position_of` is the content top-left,
/// `geometry().size` the content size); each user-facing boundary converts here.
///
/// A window's *center* is chrome-sensitive only through `bar`: a border is
/// symmetric, so it cancels. Sizes need both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Chrome {
    /// SSD title-bar height. Zero for a client-decorated or undecorated window;
    /// a suspended stand-in always wears one.
    pub bar: i32,
    /// Border width on each side.
    pub border: i32,
}

impl Chrome {
    /// No chrome at all — a fullscreen window, or a bare CSD one.
    pub const NONE: Chrome = Chrome { bar: 0, border: 0 };

    /// The visual frame size a content size occupies.
    #[inline]
    pub fn frame_size(self, size: Size<i32, Logical>) -> Size<i32, Logical> {
        Size::from((
            size.w + 2 * self.border,
            size.h + self.bar + 2 * self.border,
        ))
    }

    /// The content size inside a visual frame, floored at 1x1: a frame no bigger
    /// than its own chrome would otherwise deflate to nothing, and a client can
    /// never be configured with a zero dimension.
    #[inline]
    pub fn content_size(self, frame: Size<i32, Logical>) -> Size<i32, Logical> {
        Size::from((
            (frame.w - 2 * self.border).max(1),
            (frame.h - self.bar - 2 * self.border).max(1),
        ))
    }

    /// The visual frame's top-left for a content top-left: a canvas location,
    /// or a pinned window's screen position.
    #[inline]
    pub fn frame_loc<P: Sub<Point<i32, Logical>, Output = P>>(self, loc: P) -> P {
        loc - self.frame_offset()
    }

    /// Inverse of [`Chrome::frame_loc`].
    #[inline]
    pub fn content_loc<P: Add<Point<i32, Logical>, Output = P>>(self, frame_loc: P) -> P {
        frame_loc + self.frame_offset()
    }

    fn frame_offset(self) -> Point<i32, Logical> {
        Point::from((self.border, self.bar + self.border))
    }
}

/// How a window's screen-space visual frame sits against an output's usable
/// area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    /// An edge falls short, leaving the canvas showing along it.
    None,
    /// Flush with the usable area on every edge.
    Exact,
    /// Covers it, and spills past at least one edge.
    Overhang,
}

/// How `frame` (output-local logical px) relates to `usable`, tolerating float
/// noise — but nothing wider — per edge. `noise` is what the transform that
/// placed `frame` can add on top of the floor, in the same px.
///
/// A frame short by even a fraction of a pixel leaves a hairline of wallpaper
/// along that edge, and square corners over a visible sliver read as a bug
/// where rounded ones read as a floating window, so anything short is
/// [`Coverage::None`] and panning a covering window by a pixel brings its
/// chrome straight back. [`Coverage::Overhang`] is kept apart from
/// [`Coverage::Exact`] because chrome drawn past the usable edge lands under a
/// panel or off the output rather than around the window.
pub fn coverage(
    frame: Rectangle<f64, Logical>,
    usable: Rectangle<i32, Logical>,
    noise: f64,
) -> Coverage {
    const FLOOR: f64 = 1e-6;
    let noise = FLOOR.max(noise);
    let usable = usable.to_f64();
    // Per edge, how far the frame falls short of the usable area; negative
    // means it reaches past. NaN fails the `all` and reads as no coverage.
    let shortfall = [
        frame.loc.x - usable.loc.x,
        frame.loc.y - usable.loc.y,
        (usable.loc.x + usable.size.w) - (frame.loc.x + frame.size.w),
        (usable.loc.y + usable.size.h) - (frame.loc.y + frame.size.h),
    ];
    if !shortfall.iter().all(|d| *d <= noise) {
        return Coverage::None;
    }
    if shortfall.iter().any(|d| *d < -noise) {
        return Coverage::Overhang;
    }
    Coverage::Exact
}

/// User-facing coordinates for a window whose content sits at `loc` with content
/// `size`: its visual frame's center, Y-up. The chrome-aware form of
/// [`internal_to_rule`].
#[inline]
pub fn content_to_rule(loc: CanvasLoc, size: Size<i32, Logical>, chrome: Chrome) -> (i64, i64) {
    internal_to_rule(chrome.frame_loc(loc), chrome.frame_size(size))
}

/// Inverse of [`content_to_rule`]: the content top-left that puts a window of
/// content `size` wearing `chrome` at the user-facing point `(x, y)`.
#[inline]
pub fn rule_to_content(x: i64, y: i64, size: Size<i32, Logical>, chrome: Chrome) -> CanvasLoc {
    chrome.content_loc(rule_to_internal(x, y, chrome.frame_size(size)))
}

/// The inward rule on one axis: `want` held to `[lo, hi]`, except that a value
/// already outside may stay or move toward the interval, never farther out and
/// never past `want`, so nothing jumps. An empty interval is the point `lo`: a
/// frame wider than the canvas keeps its top-left, and so its title bar,
/// reachable.
pub fn inward(lo: f64, hi: f64, cur: f64, want: f64) -> f64 {
    let hi = hi.max(lo);
    want.clamp(lo.min(cur), hi.max(cur))
}

/// The canvas's edges when `[canvas] size` gives it some, in internal
/// coordinates (Y-down). All f64, so a canvas of 9e15 behaves like one of 4000.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasBounds {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl CanvasBounds {
    /// A canvas of `w` x `h` around the origin. Whole sizes give whole edges, so
    /// a window can sit flush; an odd pixel goes to the right and the bottom.
    pub fn fixed(w: f64, h: f64) -> Self {
        let left = -(w / 2.0).floor();
        let top = -(h / 2.0).floor();
        Self {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    }

    /// The smallest whole-pixel rect holding `point`, so a box that counts it
    /// keeps whole edges and never has the point outside by a fraction.
    pub fn whole_pixel_rect(point: Point<f64, Logical>) -> Rectangle<f64, Logical> {
        let (left, top) = (point.x.floor(), point.y.floor());
        Rectangle::new(
            (left, top).into(),
            (point.x.ceil() - left, point.y.ceil() - top).into(),
        )
    }

    /// The box round `frames`, grown on each axis shorter than `min` equally to
    /// both sides, an odd pixel to the right and the bottom as in
    /// [`Self::fixed`]; with no frame, `min` around `home`.
    pub fn around(
        frames: impl IntoIterator<Item = Rectangle<f64, Logical>>,
        min: Size<f64, Logical>,
        home: Point<f64, Logical>,
    ) -> Self {
        let union = frames
            .into_iter()
            .map(|r| Self {
                left: r.loc.x,
                top: r.loc.y,
                right: r.loc.x + r.size.w,
                bottom: r.loc.y + r.size.h,
            })
            .reduce(Self::union)
            .unwrap_or(Self {
                left: home.x,
                top: home.y,
                right: home.x,
                bottom: home.y,
            });
        let grow = |lo: f64, hi: f64, min: f64| {
            let short = min - (hi - lo);
            if short > 0.0 {
                let before = (short / 2.0).floor();
                (lo - before, hi + short - before)
            } else {
                (lo, hi)
            }
        };
        let (left, right) = grow(union.left, union.right, min.w);
        let (top, bottom) = grow(union.top, union.bottom, min.h);
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// The smallest box holding both.
    pub fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    /// Edges included.
    pub fn contains(self, p: Point<f64, Logical>) -> bool {
        (self.left..=self.right).contains(&p.x) && (self.top..=self.bottom).contains(&p.y)
    }

    pub fn nearest_inside(self, p: Point<f64, Logical>) -> Point<f64, Logical> {
        Point::from((
            p.x.clamp(self.left, self.right),
            p.y.clamp(self.top, self.bottom),
        ))
    }

    /// [`inward`] for a frame of `size`, given and returning its top-left.
    pub fn inward_frame(
        self,
        cur: Point<f64, Logical>,
        want: Point<f64, Logical>,
        size: Size<f64, Logical>,
    ) -> Point<f64, Logical> {
        Point::from((
            inward(self.left, self.right - size.w, cur.x, want.x),
            inward(self.top, self.bottom - size.h, cur.y, want.y),
        ))
    }

    /// The rect as IPC reports a window's frame: its centre, Y-up, then its
    /// size. Sizes are i64, since a canvas may be wider than any window.
    pub fn to_rule(self) -> ([i64; 2], [i64; 2]) {
        // Whole floats convert exactly, and `as` saturates past the i64 ends.
        let (left, top) = (self.left as i64, self.top as i64);
        let (w, h) = (
            (self.right - self.left) as i64,
            (self.bottom - self.top) as i64,
        );
        (
            [
                left.saturating_add(w / 2),
                top.saturating_add(h / 2).saturating_neg(),
            ],
            [w, h],
        )
    }
}

fn saturate_i32(v: i64) -> i32 {
    v.clamp(i32::MIN.into(), i32::MAX.into()) as i32
}

/// The edge or corner of the monitor that a pinned window keeps its distance to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PinEdge {
    TopLeft,
    Top,
    TopRight,
    Left,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl fmt::Display for PinEdge {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.serialize(f)
    }
}

impl FromStr for PinEdge {
    type Err = serde::de::value::Error;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::deserialize(name.into_deserializer())
    }
}

/// What a pinned window holds on one axis: the left or top, the middle, or the
/// right or bottom.
#[derive(Clone, Copy)]
enum PinSide {
    Near,
    Middle,
    Far,
}

impl PinSide {
    /// The top-left on this axis for a distance inwards from the side, or the
    /// distance for a top-left: it is the same sum. The middle has its own.
    fn inwards(self, v: i64, len: i32, output_len: i32, middle: i64) -> i64 {
        match self {
            Self::Near => v,
            Self::Middle => middle,
            Self::Far => (i64::from(output_len) - i64::from(len)).saturating_sub(v),
        }
    }
}

impl PinEdge {
    fn sides(self) -> (PinSide, PinSide) {
        use PinSide::{Far, Middle, Near};
        match self {
            Self::TopLeft => (Near, Near),
            Self::Top => (Middle, Near),
            Self::TopRight => (Far, Near),
            Self::Left => (Near, Middle),
            Self::Right => (Far, Middle),
            Self::BottomLeft => (Near, Far),
            Self::Bottom => (Middle, Far),
            Self::BottomRight => (Far, Far),
        }
    }
}

fn pin_sides(edge: Option<PinEdge>) -> (PinSide, PinSide) {
    edge.map_or((PinSide::Middle, PinSide::Middle), PinEdge::sides)
}

/// A screen-pinned window's top-left screen position (output-relative, top-left
/// origin, Y-down) for a window-rule `position` `(x, y)` on an output of
/// `output_size`. An axis that `edge` holds counts inwards from that edge, any
/// other from the middle of the output to that of the window, Y-up. Callers
/// decide whether it has to be inside the output; a far rule position narrows
/// through [`rel_i32`] first, so their chrome offsets cannot overflow. Inverse
/// of [`screen_top_left_to_rule`].
#[inline]
pub fn rule_to_screen_top_left(
    x: i64,
    y: i64,
    size: Size<i32, Logical>,
    output_size: Size<i32, Logical>,
    edge: Option<PinEdge>,
) -> Point<i32, Logical> {
    let (left, top) = rule_to_top_left(x, y, size);
    let left = left.saturating_add(i64::from(output_size.w / 2));
    let top = top.saturating_add(i64::from(output_size.h / 2));
    let (side_x, side_y) = pin_sides(edge);
    let left = side_x.inwards(x, size.w, output_size.w, left);
    let top = side_y.inwards(y, size.h, output_size.h, top);
    Point::from((rel_i32(left as f64), rel_i32(top as f64)))
}

/// Inverse of [`rule_to_screen_top_left`]: a screen-pinned window's top-left
/// screen position back to the numbers a rule's `position` takes beside the
/// same `pinned_to_screen`, so `driftwm msg state` values paste straight into a
/// rule.
#[inline]
pub fn screen_top_left_to_rule(
    screen_pos: Point<i32, Logical>,
    size: Size<i32, Logical>,
    output_size: Size<i32, Logical>,
    edge: Option<PinEdge>,
) -> (i32, i32) {
    let (left, top) = (i64::from(screen_pos.x), i64::from(screen_pos.y));
    let (x, y) = top_left_to_rule(
        left - i64::from(output_size.w / 2),
        top - i64::from(output_size.h / 2),
        size,
    );
    let (side_x, side_y) = pin_sides(edge);
    let x = side_x.inwards(left, size.w, output_size.w, x);
    let y = side_y.inwards(top, size.h, output_size.h, y);
    (saturate_i32(x), saturate_i32(y))
}

/// The viewport center in canvas coords, in the user-facing convention (Y-up).
/// Shared by the state file and IPC so they can't drift. Inverse of
/// [`camera_for_center`].
#[inline]
pub fn viewport_center(
    camera: Point<f64, Logical>,
    zoom: f64,
    viewport: Size<i32, Logical>,
) -> (f64, f64) {
    (
        camera.x + viewport.w as f64 / (2.0 * zoom),
        -(camera.y + viewport.h as f64 / (2.0 * zoom)),
    )
}

/// The camera (internal top-left, Y-down) that centers the viewport on the Y-up
/// point `(x, y)`. Inverse of [`viewport_center`].
#[inline]
pub fn camera_for_center(
    x: f64,
    y: f64,
    zoom: f64,
    viewport: Size<i32, Logical>,
) -> Point<f64, Logical> {
    Point::from((
        x - viewport.w as f64 / (2.0 * zoom),
        -y - viewport.h as f64 / (2.0 * zoom),
    ))
}

/// Fraction of a rectangle's area visible in the current viewport (0.0–1.0).
/// Returns 0.0 for zero-area rectangles.
pub fn visible_fraction(
    rect_loc: CanvasLoc,
    rect_size: Size<i32, Logical>,
    camera: Point<f64, Logical>,
    viewport_size: Size<i32, Logical>,
    zoom: f64,
) -> f64 {
    let area = rect_size.w as f64 * rect_size.h as f64;
    if area <= 0.0 {
        return 0.0;
    }

    let vw = viewport_size.w as f64 / zoom;
    let vh = viewport_size.h as f64 / zoom;

    let ix_min = rect_loc.x().max(camera.x);
    let ix_max = (rect_loc.x() + rect_size.w as f64).min(camera.x + vw);
    let iy_min = rect_loc.y().max(camera.y);
    let iy_max = (rect_loc.y() + rect_size.h as f64).min(camera.y + vh);

    let iw = (ix_max - ix_min).max(0.0);
    let ih = (iy_max - iy_min).max(0.0);

    (iw * ih) / area
}

/// Check whether an arbitrary canvas point is visible in the current viewport.
/// At zoom < 1.0, the visible area is larger: viewport_size / zoom. Bounds are
/// inclusive on both edges (a point exactly on an edge counts as visible).
pub fn is_point_visible(
    point: Point<f64, Logical>,
    camera: Point<f64, Logical>,
    viewport_size: Size<i32, Logical>,
    zoom: f64,
) -> bool {
    let visible_w = viewport_size.w as f64 / zoom;
    let visible_h = viewport_size.h as f64 / zoom;
    camera.x <= point.x
        && point.x <= camera.x + visible_w
        && camera.y <= point.y
        && point.y <= camera.y + visible_h
}

/// A rival bookmark must be at least this fraction of the incumbent's distance
/// to steal the active title — 10% closer. Damps flip-flop when two bookmarks
/// sit near-equidistant from the viewport center.
const ACTIVE_BOOKMARK_HYSTERESIS: f64 = 0.9;

/// The active bookmark for one output's viewport: the visible bookmark nearest
/// the usable-area center, with hysteresis favoring the incumbent (see
/// `ACTIVE_BOOKMARK_HYSTERESIS`). Ties break by name (BTreeMap order); `None`
/// when no bookmark is visible.
///
/// `bookmarks` are stored Y-up (user/rule/IPC convention) while the camera is
/// internal Y-down, so each bookmark's y is negated before comparison — the
/// same flip `go_to_canvas_point` applies. `usable_center` is the screen-space
/// center of the usable area (panels excluded, as `SetBookmark` uses); the
/// canvas-space target is `camera + usable_center / zoom`.
pub fn active_bookmark(
    bookmarks: &BTreeMap<String, [f64; 2]>,
    camera: Point<f64, Logical>,
    viewport_size: Size<i32, Logical>,
    zoom: f64,
    usable_center: Point<f64, Logical>,
    incumbent: Option<&str>,
) -> Option<String> {
    let target = Point::<f64, Logical>::from((
        camera.x + usable_center.x / zoom,
        camera.y + usable_center.y / zoom,
    ));

    let mut best: Option<(&str, f64)> = None;
    let mut incumbent_dist: Option<f64> = None;
    for (name, &[x, y]) in bookmarks {
        let point = Point::from((x, -y));
        if !is_point_visible(point, camera, viewport_size, zoom) {
            continue;
        }
        let dx = point.x - target.x;
        let dy = point.y - target.y;
        let dist = (dx * dx + dy * dy).sqrt();
        if incumbent == Some(name.as_str()) {
            incumbent_dist = Some(dist);
        }
        if best.is_none_or(|(_, d)| dist < d) {
            best = Some((name.as_str(), dist));
        }
    }

    let (best_name, best_dist) = best?;
    if let (Some(inc), Some(inc_dist)) = (incumbent, incumbent_dist) {
        // Incumbent still visible: keep it unless a rival is decisively closer.
        if best_name != inc && best_dist < ACTIVE_BOOKMARK_HYSTERESIS * inc_dist {
            return Some(best_name.to_owned());
        }
        return Some(inc.to_owned());
    }
    Some(best_name.to_owned())
}

/// The canvas rectangle an output shows at `camera` + `zoom`, for culling and
/// redraw scoping. At or below zoom 1 its origin is the camera rounded to the
/// nearest whole pixel (ties away from zero), the same rounding
/// `update_output_from_camera` syncs each output at. Above 1 it is the camera
/// floored: rounded, the last half canvas px at the left or top edge, up to
/// `zoom / 2` device px of picture, would fall outside it.
pub fn visible_canvas_rect(
    camera: Point<f64, Logical>,
    viewport_size: Size<i32, Logical>,
    zoom: f64,
) -> Rectangle<f64, Logical> {
    let w = (viewport_size.w as f64 / zoom).ceil() + 2.0;
    let h = (viewport_size.h as f64 / zoom).ceil() + 2.0;
    let origin = if zoom > 1.0 {
        Point::from((camera.x.floor(), camera.y.floor()))
    } else {
        Point::from((camera.x.round(), camera.y.round()))
    };
    Rectangle::new(origin, Size::from((w, h)))
}

/// `r` with its location and its size each rounded half away from zero, apart
/// from each other: smithay's `Rectangle::to_i32_round`, without leaving f64.
pub fn round_loc_and_size(mut r: Rectangle<f64, Logical>) -> Rectangle<f64, Logical> {
    r.loc.x = r.loc.x.round();
    r.loc.y = r.loc.y.round();
    r.size.w = r.size.w.round();
    r.size.h = r.size.h.round();
    r
}

/// Bounding box of all windows. Returns None if the iterator is empty.
pub fn all_windows_bbox(
    windows: impl Iterator<Item = (CanvasLoc, Size<i32, Logical>)>,
) -> Option<Rectangle<f64, Logical>> {
    let mut bounds: Option<(f64, f64, f64, f64)> = None;
    for (loc, size) in windows {
        let (x_high, y_high) = (loc.x() + size.w as f64, loc.y() + size.h as f64);
        bounds = Some(match bounds {
            None => (loc.x(), loc.y(), x_high, y_high),
            Some((min_x, min_y, max_x, max_y)) => (
                min_x.min(loc.x()),
                min_y.min(loc.y()),
                max_x.max(x_high),
                max_y.max(y_high),
            ),
        });
    }
    bounds.map(|(min_x, min_y, max_x, max_y)| {
        Rectangle::new((min_x, min_y).into(), (max_x - min_x, max_y - min_y).into())
    })
}

/// Zoom level that fits `bbox` inside `viewport` with `padding` viewport pixels
/// on each side. Padding is screen-space so the gutter stays constant regardless
/// of the resulting zoom.
/// Clamped to [MIN_ZOOM_FLOOR, NATIVE_ZOOM] — zooms out as far as needed to fit.
pub fn zoom_to_fit(
    bbox: Rectangle<f64, Logical>,
    viewport_size: Size<i32, Logical>,
    padding: f64,
) -> f64 {
    let avail_w = (viewport_size.w as f64 - padding * 2.0).max(1.0);
    let avail_h = (viewport_size.h as f64 - padding * 2.0).max(1.0);
    let zoom_x = avail_w / bbox.size.w.max(1.0);
    let zoom_y = avail_h / bbox.size.h.max(1.0);
    zoom_x.min(zoom_y).clamp(MIN_ZOOM_FLOOR, NATIVE_ZOOM)
}

/// Dynamic minimum zoom based on the current window layout.
/// Uses a virtual 5x5 window at the origin as baseline when no windows exist,
/// so the limit stays consistent as the first window appears.
pub fn dynamic_min_zoom(
    windows: impl Iterator<Item = (CanvasLoc, Size<i32, Logical>)>,
    viewport_size: Size<i32, Logical>,
    padding: f64,
) -> f64 {
    let bbox = all_windows_bbox(windows)
        .unwrap_or_else(|| Rectangle::new((-2.0, -2.0).into(), (5.0, 5.0).into()));
    let fit = zoom_to_fit(bbox, viewport_size, padding);
    (fit * ZOOM_OUT_BEYOND_FIT).max(MIN_ZOOM_FLOOR)
}

/// Camera position that keeps `anchor_canvas` at `anchor_screen` after a zoom change.
/// Derived from: screen = (canvas - camera) * zoom  ⟹  camera = canvas - screen / zoom.
pub fn zoom_anchor_camera(
    anchor_canvas: Point<f64, Logical>,
    anchor_screen: Point<f64, Logical>,
    new_zoom: f64,
) -> Point<f64, Logical> {
    Point::from((
        anchor_canvas.x - anchor_screen.x / new_zoom,
        anchor_canvas.y - anchor_screen.y / new_zoom,
    ))
}

/// The camera nearest `camera` that shows `frame` (canvas px) whole inside
/// `usable` (screen px) at `zoom`, `inset` canvas px clear of its edges. On an
/// axis where the frame and both insets don't fit, the frame centers instead.
pub fn minimal_reveal_camera(
    frame: &SnapRect,
    camera: Point<f64, Logical>,
    zoom: f64,
    usable: Rectangle<i32, Logical>,
    inset: f64,
) -> Point<f64, Logical> {
    let axis = |camera: f64, low: f64, high: f64, usable_low: i32, usable_span: i32| {
        let (usable_low, usable_span) = (usable_low as f64 / zoom, usable_span as f64 / zoom);
        if high - low + 2.0 * inset > usable_span {
            return (low + high) / 2.0 - (usable_low + usable_span / 2.0);
        }
        let short_of_low = camera + usable_low + inset - low;
        let past_high = high - (camera + usable_low + usable_span - inset);
        if short_of_low > 0.0 {
            camera - short_of_low
        } else if past_high > 0.0 {
            camera + past_high
        } else {
            camera
        }
    };
    Point::from((
        axis(
            camera.x,
            frame.x_low,
            frame.x_high,
            usable.loc.x,
            usable.size.w,
        ),
        axis(
            camera.y,
            frame.y_low,
            frame.y_high,
            usable.loc.y,
            usable.size.h,
        ),
    ))
}

/// The camera nearest `camera` that keeps `frame`'s edge leading a move, along
/// x if `horizontal` and toward higher coordinates if `forward`, from passing
/// the line `inset` canvas px in from the `usable` (screen px) edge ahead, at
/// `zoom`. Only that axis moves; a frame too big for the view rides the line
/// like any other.
pub fn leading_edge_camera(
    frame: &SnapRect,
    camera: Point<f64, Logical>,
    zoom: f64,
    usable: Rectangle<i32, Logical>,
    inset: f64,
    horizontal: bool,
    forward: bool,
) -> Point<f64, Logical> {
    let (along, low, high) = if horizontal {
        (camera.x, frame.x_low, frame.x_high)
    } else {
        (camera.y, frame.y_low, frame.y_high)
    };
    let (usable_low, usable_span) = if horizontal {
        (usable.loc.x, usable.size.w)
    } else {
        (usable.loc.y, usable.size.h)
    };
    let (usable_low, usable_span) = (usable_low as f64 / zoom, usable_span as f64 / zoom);
    let along = if forward {
        along.max(high - (usable_low + usable_span - inset))
    } else {
        along.min(low - (usable_low + inset))
    };
    if horizontal {
        Point::from((along, camera.y))
    } else {
        Point::from((camera.x, along))
    }
}

/// Snap zoom to 1.0 if within the `ZOOM_SNAP_BAND` dead zone (avoids
/// stuck-near-1.0 feel).
pub fn snap_zoom(z: f64) -> f64 {
    if (z - 1.0).abs() < ZOOM_SNAP_BAND {
        1.0
    } else {
        z
    }
}

/// `z` snapped to `NATIVE_ZOOM` when it lies within `ZOOM_SNAP_BAND` of it and
/// a step from `base` to it moved toward it. A step away from native zoom is
/// left alone, so a step smaller than the band can still leave it.
pub fn snap_zoom_toward_native(base: f64, z: f64) -> f64 {
    let near = (z - NATIVE_ZOOM).abs();
    if near < ZOOM_SNAP_BAND && near < (base - NATIVE_ZOOM).abs() {
        NATIVE_ZOOM
    } else {
        z
    }
}

/// How far from `NATIVE_ZOOM` a zoom still counts as on it: float noise from a
/// zoom that went away and came back, or from a view worked back out of a rect.
pub const NATIVE_ZOOM_NOISE: f64 = 1e-9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetentSide {
    Below,
    Above,
}

impl DetentSide {
    /// The side of `NATIVE_ZOOM` `zoom` is on; `None` on it.
    fn of(zoom: f64) -> Option<Self> {
        if zoom < NATIVE_ZOOM - NATIVE_ZOOM_NOISE {
            Some(Self::Below)
        } else if zoom > NATIVE_ZOOM + NATIVE_ZOOM_NOISE {
            Some(Self::Above)
        } else {
            None
        }
    }
}

/// Holds one zoom gesture on the side of `NATIVE_ZOOM` it started on: it
/// stops there on its way through, and the next gesture goes on. A gesture
/// that starts at native zoom picks its side once it has moved
/// `ZOOM_SNAP_BAND` away, so a noisy first event cannot pick it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZoomDetent {
    side: Option<DetentSide>,
}

impl ZoomDetent {
    pub fn starting_at(zoom: f64) -> Self {
        Self {
            side: DetentSide::of(zoom),
        }
    }

    /// `base`: the zoom this step builds on. `proposed`: where it wants to go,
    /// already clamped to the configured range. Clamping afterwards would let
    /// a spread from native zoom under `max = 1` pick the side above and then
    /// refuse to zoom back out.
    pub fn apply(&mut self, base: f64, proposed: f64) -> f64 {
        // Something other than this gesture moved the view meanwhile.
        let stale = match self.side {
            Some(side) => DetentSide::of(base).is_some_and(|other| other != side),
            None => (base - NATIVE_ZOOM).abs() >= ZOOM_SNAP_BAND,
        };
        if stale {
            *self = Self::starting_at(base);
        }
        let zoom = match self.side {
            Some(DetentSide::Below) => proposed.min(NATIVE_ZOOM),
            Some(DetentSide::Above) => proposed.max(NATIVE_ZOOM),
            None => {
                if (proposed - NATIVE_ZOOM).abs() >= ZOOM_SNAP_BAND {
                    self.side = Some(if proposed < NATIVE_ZOOM {
                        DetentSide::Below
                    } else {
                        DetentSide::Above
                    });
                }
                proposed
            }
        };
        // A gesture back on native zoom from above through float noise leaves
        // the view on exactly it, off the magnified render paths. A float step
        // under it stays as it is: it has no side either, and with `max = 1`
        // every result is left to the arithmetic.
        if zoom > NATIVE_ZOOM && zoom <= NATIVE_ZOOM + NATIVE_ZOOM_NOISE {
            NATIVE_ZOOM
        } else {
            zoom
        }
    }
}

/// Closest point on an axis-aligned rect to `origin`.
/// If origin is inside the rect, returns origin itself (distance 0).
pub fn closest_point_on_rect(
    origin: Point<f64, Logical>,
    loc: CanvasLoc,
    size: Size<i32, Logical>,
) -> Point<f64, Logical> {
    // Summed in f64: an i32 sum can wrap below `loc`, and `f64::clamp` panics
    // on min > max.
    Point::from((
        origin.x.clamp(loc.x(), loc.x() + size.w as f64),
        origin.y.clamp(loc.y(), loc.y() + size.h as f64),
    ))
}

/// Find the nearest item in a 90° cone from `origin` in the given direction.
///
/// Uses dot/cross product against the direction unit vector: a candidate is
/// in the cone when `dot > 0 && |cross| <= dot` (i.e. within ±45° of the
/// direction). Scores by `distance / cos(angle)` — targets aligned with the
/// exact direction are preferred even if further away.
///
/// Generic over the item type so it works with `Window` in production and
/// simple types (e.g. `&str`) in tests.
pub fn find_nearest<W: PartialEq>(
    origin: Point<f64, Logical>,
    dir: &Direction,
    items: impl Iterator<Item = (W, Point<f64, Logical>)>,
    skip: Option<&W>,
) -> Option<W> {
    let (ux, uy) = dir.to_unit_vec();
    let mut best: Option<(W, f64)> = None;

    for (item, center) in items {
        if skip.is_some_and(|s| s == &item) {
            continue;
        }
        let dx = center.x - origin.x;
        let dy = center.y - origin.y;
        let dot = dx * ux + dy * uy;
        let cross = (dx * uy - dy * ux).abs();
        if dot > 0.0 && cross <= dot {
            // score = dist² / dot ∝ dist / cos(angle), avoids sqrt
            let dist_sq = dx * dx + dy * dy;
            let score = dist_sq / dot;
            if best.as_ref().is_none_or(|(_, d)| score < *d) {
                best = Some((item, score));
            }
        }
    }

    best.map(|(w, _)| w)
}

/// Sliding-window velocity tracker for scroll/gesture input.
/// Computes launch velocity from recent displacement over a fixed time window,
/// avoiding the EMA bias where the last 1-2 events dominate.
///
/// Timestamps are libinput event times (ms), not processing time: under CPU
/// load the event loop can drain a burst of events with near-identical
/// processing times, which collapses `elapsed` and explodes the launch velocity.
/// Event times are stamped when the input occurred, so they retain real spacing.
#[derive(Clone, Default)]
pub struct VelocityTracker {
    samples: VecDeque<(u32, Point<f64, Logical>)>,
}

const VELOCITY_WINDOW_MS: u32 = 80;

impl VelocityTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, time_ms: u32, delta: Point<f64, Logical>) {
        self.samples.push_back((time_ms, delta));
        // wrapping_sub keeps eviction correct across the u32 ms wrap (~49.7 days).
        while self
            .samples
            .front()
            .is_some_and(|(t, _)| time_ms.wrapping_sub(*t) > VELOCITY_WINDOW_MS)
        {
            self.samples.pop_front();
        }
    }

    /// Total displacement / elapsed time = px/sec. Zero if < 2 samples.
    pub fn launch_velocity(&self) -> Point<f64, Logical> {
        if self.samples.len() < 2 {
            return Point::from((0.0, 0.0));
        }
        let first_time = self.samples.front().unwrap().0;
        let last_time = self.samples.back().unwrap().0;
        let elapsed_ms = last_time.wrapping_sub(first_time);
        // Event times are ms-quantized, so a sub-ms window (only reachable by a
        // sub-millisecond flick on a >1000Hz device) would divide by zero. Guard
        // the clock resolution, not a device rate: any real fling spans many ms,
        // so no device is throttled.
        if elapsed_ms == 0 {
            return Point::from((0.0, 0.0));
        }
        let elapsed = elapsed_ms as f64 / 1000.0;
        let total: Point<f64, Logical> = self
            .samples
            .iter()
            .fold(Point::from((0.0, 0.0)), |acc, (_, d)| {
                Point::from((acc.x + d.x, acc.y + d.y))
            });
        Point::from((total.x / elapsed, total.y / elapsed))
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

/// Stop threshold in px/sec (15 px/sec ≈ 0.25 px/frame at 60Hz)
const MOMENTUM_STOP_THRESHOLD: f64 = 15.0;

/// Scroll momentum physics with time-based drift.
/// Velocity is in px/sec; drift is applied via `powf(dt * 60)` for
/// frame-rate independence.
#[derive(Clone)]
pub struct MomentumState {
    pub velocity: Point<f64, Logical>,
    pub tracker: VelocityTracker,
    pub drift: f64,
    pub coasting: bool,
}

impl MomentumState {
    pub fn new(drift: f64) -> Self {
        Self {
            velocity: Point::from((0.0, 0.0)),
            tracker: VelocityTracker::new(),
            drift,
            coasting: false,
        }
    }

    /// Record an input delta. Resets coasting — we're receiving live input.
    /// `time_ms` is the libinput event timestamp, not processing time.
    pub fn accumulate(&mut self, delta: Point<f64, Logical>, time_ms: u32) {
        self.tracker.push(time_ms, delta);
        self.coasting = false;
    }

    /// Snapshot launch velocity from the tracker and begin coasting. A fling
    /// too fast for f64 does not coast: its steps would never decay.
    pub fn launch(&mut self) {
        let velocity = self.tracker.launch_velocity();
        self.velocity = if is_finite_point(velocity) {
            velocity
        } else {
            Point::from((0.0, 0.0))
        };
        self.coasting = true;
        self.tracker.clear();
    }

    /// Advance momentum by `dt`. Returns Some(canvas delta) to apply, or None.
    pub fn tick(&mut self, dt: Duration) -> Option<Point<f64, Logical>> {
        if !self.coasting {
            return None;
        }
        let speed = (self.velocity.x.powi(2) + self.velocity.y.powi(2)).sqrt();
        if speed < MOMENTUM_STOP_THRESHOLD {
            self.velocity = Point::from((0.0, 0.0));
            self.coasting = false;
            return None;
        }

        let dt_secs = dt.as_secs_f64();

        // Speed-dependent drift: gentle scrolls stop quickly, fast flings coast longer
        let effective_drift = speed_dependent_drift(self.drift, speed);
        let decay = effective_drift.powf(dt_secs * 60.0);
        let delta = Point::from((self.velocity.x * dt_secs, self.velocity.y * dt_secs));
        self.velocity = Point::from((self.velocity.x * decay, self.velocity.y * decay));
        Some(delta)
    }

    pub fn stop(&mut self) {
        self.velocity = Point::from((0.0, 0.0));
        self.tracker.clear();
        self.coasting = false;
    }
}

/// Per-frame velocity retention for momentum coasting, from the user's `drift`
/// knob (0 = off … 1 = floatiest) and the current `speed`.
///
/// The knob is log-spaced in coast time: each step multiplies how long a fling
/// coasts by a roughly constant factor, so the slider feels perceptually even
/// instead of cramming every usable value into 0.9–1.0. Gentle scrolls (low
/// speed) stop sooner than hard flings (high speed). The result is normalized to
/// 60fps; `tick` applies `powf(dt * 60)` for frame-rate independence.
fn speed_dependent_drift(drift: f64, speed: f64) -> f64 {
    if drift <= 0.0 {
        return 0.0; // momentum disabled
    }
    // Fling coast time as a velocity half-life (seconds), spaced geometrically
    // across the knob. Endpoints and the default (0.5) are tuned so 0.5
    // reproduces the original feel (≈0.88 slow / ≈0.965 fast retention).
    const FLING_HALFLIFE_MIN: f64 = 0.05;
    const FLING_HALFLIFE_MAX: f64 = 2.3;
    const SLOW_COAST_RATIO: f64 = 0.28; // gentle scrolls coast ~1/3.6 as long
    let fling = FLING_HALFLIFE_MIN * (FLING_HALFLIFE_MAX / FLING_HALFLIFE_MIN).powf(drift.min(1.0));
    let reference_speed = 2500.0; // px/sec; at or above this, full fling coast
    let t = (speed / reference_speed).min(1.0);
    let half_life = fling * SLOW_COAST_RATIO.powf(1.0 - t);
    // Retention that halves the velocity every `half_life` seconds.
    0.5_f64.powf(1.0 / (60.0 * half_life)).min(0.995)
}

/// How far back the view velocities average: longer than a slow touchpad's gap
/// between two events, so a pan doesn't read as stopping between them. Fixed
/// rather than a number of refreshes because the reading lags a changing speed
/// by about half the window, and one flight should read the same on every panel.
pub const VIEW_VELOCITY_WINDOW: Duration = Duration::from_millis(50);

/// How fast an output's view moves, from that output's composed frames: camera
/// in canvas px/s, zoom in zoom units/s. Averaged over [`VIEW_VELOCITY_WINDOW`]
/// rather than taken per frame, since input moves the view per event and one
/// frame catches one event or two.
///
/// A move from rest is averaged from the last frame drawn at rest (or one
/// refresh before the move if that is older), so it reads at full speed from its
/// first frame. Once the view stops, the reading falls as the move leaves the
/// window and is exactly zero when it has.
#[derive(Clone, Debug, Default)]
pub struct ViewVelocity {
    /// Oldest first: the newest sample at or before the window's start, then
    /// every sample after it.
    history: VecDeque<ViewSample>,
    camera: Point<f64, Logical>,
    zoom: f64,
}

#[derive(Clone, Copy, Debug)]
struct ViewSample {
    camera: Point<f64, Logical>,
    zoom: f64,
    parked: bool,
    at: Instant,
}

impl ViewVelocity {
    /// Record the view a frame draws at `now`. `parked` is whether fullscreen
    /// holds the output at its parked view: entering or leaving the park swaps
    /// the whole view in one frame, which is no motion, so a flip restarts the
    /// measurement. `refresh` is one refresh interval of the output.
    pub fn sample(
        &mut self,
        camera: Point<f64, Logical>,
        zoom: f64,
        parked: bool,
        now: Instant,
        refresh: Duration,
    ) {
        let sample = ViewSample {
            camera,
            zoom,
            parked,
            at: now,
        };
        let Some(last) = self
            .history
            .back()
            .copied()
            .filter(|last| last.parked == parked)
        else {
            self.rest_at(sample);
            return;
        };
        if !self.is_moving() {
            if camera == last.camera && zoom == last.zoom {
                self.rest_at(sample);
                return;
            }
            // A move from rest asks for the next frame, so it began at most a
            // refresh ago; a longer gap since the last rest frame is idle time
            // and would hold the reading low for a whole window. Mid-motion a
            // gap is real move time.
            let gap = now.saturating_duration_since(last.at);
            if gap.is_zero() || gap > refresh {
                let Some(moved_from) = now.checked_sub(refresh) else {
                    // Only within a refresh of the clock's start.
                    self.rest_at(sample);
                    return;
                };
                self.history.clear();
                self.history.push_back(ViewSample {
                    at: moved_from,
                    ..last
                });
            }
        }
        self.history.push_back(sample);
        self.measure(sample);
        if !self.is_moving() {
            self.rest_at(sample);
        }
    }

    /// The view at rest at `sample`: the point the next move is measured from.
    fn rest_at(&mut self, sample: ViewSample) {
        self.history.clear();
        self.history.push_back(sample);
        self.camera = Point::default();
        self.zoom = 0.0;
    }

    /// Average the view's change from the window's start to `newest`, then drop
    /// the samples no later window can reach.
    fn measure(&mut self, newest: ViewSample) {
        let span = newest
            .at
            .saturating_duration_since(self.history[0].at)
            .min(VIEW_VELOCITY_WINDOW);
        let (camera, zoom) = self.view_at(newest.at - span);
        let secs = span.as_secs_f64();
        self.camera = Point::from((
            (newest.camera.x - camera.x) / secs,
            (newest.camera.y - camera.y) / secs,
        ));
        self.zoom = (newest.zoom - zoom) / secs;
        while self.history.get(1).is_some_and(|next| {
            newest.at.saturating_duration_since(next.at) >= VIEW_VELOCITY_WINDOW
        }) {
            self.history.pop_front();
        }
    }

    /// The view at `at`, interpolated between the samples around it.
    fn view_at(&self, at: Instant) -> (Point<f64, Logical>, f64) {
        let before = self
            .history
            .iter()
            .rposition(|sample| sample.at <= at)
            .unwrap_or(0);
        let from = self.history[before];
        let Some(to) = self.history.get(before + 1) else {
            return (from.camera, from.zoom);
        };
        let f = at.saturating_duration_since(from.at).as_secs_f64()
            / to.at.saturating_duration_since(from.at).as_secs_f64();
        // In this form two equal views interpolate to exactly that view, so a
        // window past the last move reads exactly zero.
        let lerp = |a: f64, b: f64| a + (b - a) * f;
        (
            Point::from((
                lerp(from.camera.x, to.camera.x),
                lerp(from.camera.y, to.camera.y),
            )),
            lerp(from.zoom, to.zoom),
        )
    }

    pub fn camera_velocity(&self) -> Point<f64, Logical> {
        self.camera
    }

    pub fn zoom_velocity(&self) -> f64 {
        self.zoom
    }

    pub fn is_moving(&self) -> bool {
        self.camera.x != 0.0 || self.camera.y != 0.0 || self.zoom != 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cam(x: f64, y: f64) -> Point<f64, Logical> {
        Point::from((x, y))
    }
    fn vp(w: i32, h: i32) -> Size<i32, Logical> {
        Size::from((w, h))
    }

    const TIES: [f64; 8] = [-0.5, -1.5, 0.5, 1.5, 2.5, -2.5, -300.5, 300.5];
    const BIG: f64 = 9_007_000_000_000_000.0;

    fn ipt(x: i32, y: i32) -> Point<i32, Logical> {
        Point::from((x, y))
    }
    fn loc(x: f64, y: f64) -> CanvasLoc {
        CanvasLoc::rounded(pt(x, y))
    }

    #[test]
    fn rounded_ties_go_away_from_zero() {
        let expected = [-1.0, -2.0, 1.0, 2.0, 3.0, -3.0, -301.0, 301.0];
        for (t, e) in TIES.iter().zip(expected) {
            assert_eq!(CanvasLoc::rounded(pt(*t, -*t)), loc(e, -e), "tie {t}");
        }
    }

    #[test]
    fn truncated_goes_toward_zero() {
        let expected = [0.0, -1.0, 0.0, 1.0, 2.0, -2.0, -300.0, 300.0];
        for (t, e) in TIES.iter().zip(expected) {
            assert_eq!(CanvasLoc::truncated(pt(*t, -*t)), loc(e, -e), "tie {t}");
        }
    }

    #[test]
    fn constructors_agree_with_i32_conversions() {
        for t in TIES.into_iter().chain([0.3, -0.3, 7.9, -7.9, 1e6 + 0.5]) {
            let p = pt(t, -t);
            let r = p.to_i32_round::<i32>();
            assert_eq!(CanvasLoc::rounded(p), CanvasLoc::from((r.x, r.y)), "{t}");
            let (tx, ty) = (t as i32, -t as i32);
            assert_eq!(CanvasLoc::truncated(p), CanvasLoc::from((tx, ty)), "{t}");
        }
    }

    #[test]
    fn non_finite_and_negative_zero_are_sanitised_everywhere() {
        let weird = pt(f64::NAN, f64::INFINITY);
        let r = CanvasLoc::rounded(weird);
        assert_eq!((r.x(), r.y()), (0.0, f64::MAX));
        let t = CanvasLoc::truncated(pt(f64::NEG_INFINITY, -0.0));
        assert_eq!((t.x(), t.y()), (-f64::MAX, 0.0));
        assert!(t.y().is_sign_positive());

        let top = CanvasLoc::rounded(pt(f64::MAX, f64::MAX));
        let added = top + ipt(1, 0);
        assert!(added.x().is_finite() && added.y().is_finite());
        let sub = CanvasLoc::rounded(pt(-f64::MAX, 0.0)) - ipt(i32::MAX, 0);
        assert!(sub.x().is_finite());

        let zero = CanvasLoc::from((5, 5)) - ipt(5, 5);
        assert!(zero.x().is_sign_positive() && zero.y().is_sign_positive());

        let m = CanvasLoc::from((1, 1)).moved_by(pt(-1.0, -1.0));
        assert!(m.x().is_sign_positive() && m.y().is_sign_positive());
    }

    #[test]
    fn locations_differing_only_by_zero_sign_are_equal() {
        assert_eq!(
            CanvasLoc::rounded(pt(-0.0, -0.0)),
            CanvasLoc::rounded(pt(0.0, 0.0))
        );
        assert_eq!(CanvasLoc::rounded(pt(-0.4, 0.4)), CanvasLoc::default());
    }

    #[test]
    fn arithmetic_is_exact_at_large_whole_values() {
        for base in [BIG, -BIG] {
            let a = loc(base, base);
            assert_eq!(a + ipt(7, -3), loc(base + 7.0, base - 3.0));
            assert_eq!(a - ipt(7, -3), loc(base - 7.0, base + 3.0));
            let mut c = a;
            c += ipt(1000, 1000);
            c -= ipt(1, 2);
            assert_eq!(c, loc(base + 999.0, base + 998.0));
            assert_eq!(a.moved_by(pt(12.0, -34.0)), loc(base + 12.0, base - 34.0));
            let b = loc(base - 5.0, base + 9.0);
            assert_eq!(a - b, pt(5.0, -9.0));
        }
    }

    #[test]
    fn moved_by_whole_fractional_and_non_finite() {
        let a = CanvasLoc::from((10, -10));
        assert_eq!(a.moved_by(pt(3.0, -4.0)), CanvasLoc::from((13, -14)));
        assert_eq!(a.moved_by(pt(0.4, 0.6)), CanvasLoc::from((10, -9)));
        // 9.5 and -10.5 both round away from zero
        assert_eq!(a.moved_by(pt(-0.5, -0.5)), CanvasLoc::from((10, -11)));
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(a.moved_by(pt(bad, 1.0)), a);
            assert_eq!(a.moved_by(pt(1.0, bad)), a);
        }
    }

    #[test]
    fn from_i32_pair_is_exact_at_extremes() {
        for (x, y) in [(i32::MAX, i32::MIN), (i32::MIN, i32::MAX), (0, -1)] {
            let l = CanvasLoc::from((x, y));
            assert_eq!((l.x(), l.y()), (x as f64, y as f64));
            assert_eq!(l.to_f64(), pt(x as f64, y as f64));
        }
    }

    #[test]
    fn canvas_rect_to_f64() {
        let r = CanvasRect::new(CanvasLoc::from((-5, 7)), vp(30, 40));
        assert_eq!(
            r.to_f64(),
            Rectangle::new(pt(-5.0, 7.0), Size::from((30.0, 40.0)))
        );
    }

    #[test]
    fn canvas_rect_to_f64_carries_a_negative_size() {
        // smithay's constructors refuse a negative size, its fields do not.
        let mut size = vp(0, 0);
        (size.w, size.h) = (-30, -40);
        let r = CanvasRect::new(CanvasLoc::from((-5, 7)), size).to_f64();
        assert_eq!(r.loc, pt(-5.0, 7.0));
        assert_eq!((r.size.w, r.size.h), (-30.0, -40.0));
    }

    #[test]
    fn rel_i32_passes_in_range_and_clamps_past_the_bound() {
        let bound = i32::MAX - (1 << 24);
        for v in [0, 1, -1, 2_100_000_000, -2_100_000_000, bound, -bound] {
            assert_eq!(rel_i32(v as f64), v);
        }
        assert_eq!(rel_i32(bound as f64 + 1.0), bound);
        assert_eq!(rel_i32(-(bound as f64) - 1.0), -bound);
        assert_eq!(rel_i32(1e18), bound);
        assert_eq!(rel_i32(f64::NEG_INFINITY), -bound);
        assert_eq!(rel_i32(f64::NAN), 0);
        assert!(bound.checked_add(1 << 24).is_some());
    }

    #[test]
    fn a_point_is_finite_only_when_both_coordinates_are() {
        assert!(is_finite_point(pt(f64::MAX, -f64::MAX)));
        assert!(is_finite_point(pt(-0.0, 1e-308)));
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(!is_finite_point(pt(bad, 0.0)), "x = {bad}");
            assert!(!is_finite_point(pt(0.0, bad)), "y = {bad}");
        }
    }

    #[test]
    fn grid_step_is_the_gap_to_the_next_float() {
        let p52 = 2f64.powi(52);
        assert_eq!(grid_step(p52), 1.0);
        assert_eq!(grid_step(-p52), 1.0);
        assert_eq!(grid_step(2.0 * p52), 2.0);
        assert_eq!(grid_step(-2.0 * p52), 2.0);
        assert_eq!(grid_step(p52 / 2.0), 0.5);
        assert_eq!(grid_step(-p52 / 2.0), 0.5);
        for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(grid_step(v), f64::INFINITY);
        }
    }

    #[test]
    fn round_loc_and_size_matches_smithays_integer_rounding() {
        for t in TIES.into_iter().chain([0.3, -0.7, 7.9]) {
            let r = Rectangle::new(pt(t, -t), Size::from((t.abs() + 0.5, t.abs() + 0.2)));
            assert_eq!(
                round_loc_and_size(r),
                r.to_i32_round::<i32>().to_f64(),
                "{t}"
            );
        }
    }

    #[test]
    fn rule_coords_round_trip() {
        // internal -> rule -> internal is identity, even for odd sizes where
        // integer halving truncates (same truncated half is used both ways).
        for (loc, size) in [
            ((0, 0), (100, 100)),
            ((200, -300), (640, 480)),
            ((-15, 7), (101, 51)),
        ] {
            let loc = CanvasLoc::from(loc);
            let size = vp(size.0, size.1);
            let (rx, ry) = internal_to_rule(loc, size);
            assert_eq!(rule_to_internal(rx, ry, size), loc);
        }
    }

    #[test]
    fn rule_coords_center_y_up() {
        assert_eq!(internal_to_rule((0, 0).into(), vp(100, 100)), (50, -50));
    }

    #[test]
    fn internal_to_rule_halves_odd_sizes_as_whole_numbers() {
        // 101x51 halves to (50, 25) on both sides of zero, never a half pixel.
        let size = vp(101, 51);
        assert_eq!(
            [
                internal_to_rule((-115, -107).into(), size),
                internal_to_rule((15, 7).into(), size),
            ],
            [(-65, 82), (65, -32)]
        );
    }

    #[test]
    fn rule_to_internal_halves_odd_sizes_as_whole_numbers() {
        let size = vp(101, 51);
        assert_eq!(
            [
                rule_to_internal(-65, 82, size),
                rule_to_internal(65, -32, size)
            ],
            [CanvasLoc::from((-115, -107)), CanvasLoc::from((15, 7))]
        );
    }

    #[test]
    fn content_rule_coords_round_trip() {
        // content -> rule -> content is identity for every chrome, including
        // odd sizes and odd chrome where the integer halving truncates.
        for (loc, size) in [
            ((0, 0), (100, 100)),
            ((200, -300), (640, 480)),
            ((-15, 7), (101, 51)),
        ] {
            for chrome in [
                Chrome::NONE,
                Chrome { bar: 25, border: 0 },
                Chrome { bar: 0, border: 4 },
                Chrome { bar: 25, border: 3 },
                Chrome { bar: 7, border: 1 },
            ] {
                let loc = CanvasLoc::from(loc);
                let size = vp(size.0, size.1);
                let (rx, ry) = content_to_rule(loc, size, chrome);
                assert_eq!(
                    rule_to_content(rx, ry, size, chrome),
                    loc,
                    "{chrome:?} at {loc:?} {size:?}"
                );
            }
        }
    }

    #[test]
    fn a_border_cancels_out_of_the_frame_center() {
        let loc = CanvasLoc::from((200, -300));
        let size = vp(640, 480);
        let bare = content_to_rule(loc, size, Chrome { bar: 25, border: 0 });
        for border in [1, 2, 4, 17] {
            assert_eq!(
                content_to_rule(loc, size, Chrome { bar: 25, border }),
                bare,
                "border {border} moved the center"
            );
        }
    }

    #[test]
    fn an_undecorated_window_keeps_the_bare_rule_coords() {
        let loc = CanvasLoc::from((-15, 7));
        let size = vp(101, 51);
        assert_eq!(
            content_to_rule(loc, size, Chrome::NONE),
            internal_to_rule(loc, size)
        );
    }

    #[test]
    fn a_bar_lifts_the_reported_center_by_half_its_height() {
        let loc = CanvasLoc::from((0, 0));
        let size = vp(100, 100);
        let (_, bare_y) = content_to_rule(loc, size, Chrome::NONE);
        let (_, barred_y) = content_to_rule(loc, size, Chrome { bar: 24, border: 0 });
        assert_eq!(barred_y - bare_y, 12);
    }

    #[test]
    fn a_frame_smaller_than_its_chrome_floors_at_one_pixel() {
        let chrome = Chrome { bar: 25, border: 4 };
        assert_eq!(chrome.content_size(vp(4, 20)), vp(1, 1));
        assert_eq!(
            chrome.content_size(chrome.frame_size(vp(800, 600))),
            vp(800, 600)
        );
    }

    const PIN_EDGES: [Option<PinEdge>; 9] = [
        None,
        Some(PinEdge::TopLeft),
        Some(PinEdge::Top),
        Some(PinEdge::TopRight),
        Some(PinEdge::Left),
        Some(PinEdge::Right),
        Some(PinEdge::BottomLeft),
        Some(PinEdge::Bottom),
        Some(PinEdge::BottomRight),
    ];

    #[test]
    fn a_pinned_position_counts_inwards_from_the_edge_it_is_pinned_to() {
        let places = [
            (780, 380),
            (20, 10),
            (780, 10),
            (1500, 10),
            (20, 380),
            (1500, 380),
            (20, 770),
            (780, 770),
            (1500, 770),
        ];
        for (edge, place) in PIN_EDGES.into_iter().zip(places) {
            assert_eq!(
                rule_to_screen_top_left(20, 10, vp(400, 300), vp(1920, 1080), edge),
                Point::from(place),
                "{edge:?}"
            );
        }
    }

    #[test]
    fn pinned_rule_screen_round_trip() {
        // rule coords -> screen top-left -> rule coords is identity, including
        // odd window/output sizes where integer halving truncates (the same
        // truncated halves cancel in both directions).
        for (rule, size, out) in [
            ((0, 0), (320, 240), (1920, 1080)),
            ((200, -150), (640, 480), (1920, 1080)),
            ((-37, 61), (101, 51), (1365, 767)),
            ((450, 320), (100, 100), (801, 601)),
        ] {
            let size = vp(size.0, size.1);
            let out = vp(out.0, out.1);
            for edge in PIN_EDGES {
                let screen = rule_to_screen_top_left(rule.0.into(), rule.1.into(), size, out, edge);
                assert_eq!(
                    screen_top_left_to_rule(screen, size, out, edge),
                    rule,
                    "{edge:?}"
                );
            }
        }
    }

    #[test]
    fn a_pin_edge_prints_as_it_is_written_in_a_rule() {
        assert_eq!(PinEdge::Top.to_string(), "top");
        assert_eq!(PinEdge::BottomRight.to_string(), "bottom-right");
    }

    #[test]
    fn viewport_center_round_trip() {
        let viewport = vp(1920, 1080);
        for (camera, zoom) in [
            (cam(0.0, 0.0), 1.0),
            (cam(-960.0, -540.0), 1.0),
            (cam(123.0, -45.0), 0.5),
            (cam(-200.0, 300.0), 2.0),
        ] {
            let (x, y) = viewport_center(camera, zoom, viewport);
            let back = camera_for_center(x, y, zoom, viewport);
            assert!((back.x - camera.x).abs() < 1e-9 && (back.y - camera.y).abs() < 1e-9);
        }
    }

    #[test]
    fn camera_for_center_centers_origin() {
        let viewport = vp(1000, 800);
        let camera = camera_for_center(0.0, 0.0, 1.0, viewport);
        assert_eq!(viewport_center(camera, 1.0, viewport), (0.0, 0.0));
    }

    #[test]
    fn fully_visible() {
        // 100x100 window at (200, 200), camera at (0,0), viewport 1000x1000, zoom 1.0
        let f = visible_fraction(
            (200, 200).into(),
            (100, 100).into(),
            cam(0.0, 0.0),
            vp(1000, 1000),
            1.0,
        );
        assert!((f - 1.0).abs() < 1e-9);
    }

    #[test]
    fn fully_off_screen() {
        // Window completely to the right of viewport
        let f = visible_fraction(
            (2000, 0).into(),
            (100, 100).into(),
            cam(0.0, 0.0),
            vp(1000, 1000),
            1.0,
        );
        assert!((f - 0.0).abs() < 1e-9);
    }

    #[test]
    fn half_off_right_edge() {
        // 100x100 window, right half off-screen
        let f = visible_fraction(
            (950, 0).into(),
            (100, 100).into(),
            cam(0.0, 0.0),
            vp(1000, 1000),
            1.0,
        );
        assert!((f - 0.5).abs() < 1e-9);
    }

    #[test]
    fn zero_area_window() {
        let f = visible_fraction(
            (0, 0).into(),
            (0, 100).into(),
            cam(0.0, 0.0),
            vp(1000, 1000),
            1.0,
        );
        assert!((f - 0.0).abs() < 1e-9);
    }

    #[test]
    fn zoom_affects_viewport() {
        // At zoom 0.5, viewport covers 2000x2000 canvas units.
        // 100x100 window at (1500, 0) is fully visible.
        let f = visible_fraction(
            (1500, 0).into(),
            (100, 100).into(),
            cam(0.0, 0.0),
            vp(1000, 1000),
            0.5,
        );
        assert!((f - 1.0).abs() < 1e-9);

        // Same window at zoom 1.0 is fully off-screen.
        let f = visible_fraction(
            (1500, 0).into(),
            (100, 100).into(),
            cam(0.0, 0.0),
            vp(1000, 1000),
            1.0,
        );
        assert!((f - 0.0).abs() < 1e-9);
    }

    // -- Coordinate transform round-trip tests --

    #[test]
    fn screen_canvas_round_trip_zoom_1() {
        let camera = cam(100.0, 200.0);
        let original = ScreenPos(Point::from((400.0, 300.0)));
        let canvas = screen_to_canvas(original, camera, 1.0);
        let back = canvas_to_screen(canvas, camera, 1.0);
        assert!((back.0.x - original.0.x).abs() < 1e-9);
        assert!((back.0.y - original.0.y).abs() < 1e-9);
    }

    #[test]
    fn screen_canvas_round_trip_zoomed_out() {
        let camera = cam(-500.0, -300.0);
        let zoom = 0.25;
        let original = ScreenPos(Point::from((640.0, 480.0)));
        let canvas = screen_to_canvas(original, camera, zoom);
        let back = canvas_to_screen(canvas, camera, zoom);
        assert!((back.0.x - original.0.x).abs() < 1e-9);
        assert!((back.0.y - original.0.y).abs() < 1e-9);
    }

    #[test]
    fn screen_to_canvas_math() {
        // screen = (canvas - camera) * zoom  ⟹  canvas = screen / zoom + camera
        let canvas = screen_to_canvas(ScreenPos(Point::from((100.0, 50.0))), cam(10.0, 20.0), 0.5);
        // 100/0.5 + 10 = 210, 50/0.5 + 20 = 120
        assert!((canvas.0.x - 210.0).abs() < 1e-9);
        assert!((canvas.0.y - 120.0).abs() < 1e-9);
    }

    #[test]
    fn canvas_to_screen_math() {
        // screen = (canvas - camera) * zoom
        let screen = canvas_to_screen(CanvasPos(Point::from((210.0, 120.0))), cam(10.0, 20.0), 0.5);
        // (210 - 10) * 0.5 = 100, (120 - 20) * 0.5 = 50
        assert!((screen.0.x - 100.0).abs() < 1e-9);
        assert!((screen.0.y - 50.0).abs() < 1e-9);
    }

    // -- find_nearest tests --

    fn pt(x: f64, y: f64) -> Point<f64, Logical> {
        Point::from((x, y))
    }

    #[test]
    fn find_nearest_right() {
        let origin = pt(0.0, 0.0);
        let items = vec![
            ("a", pt(100.0, 0.0)),  // directly right
            ("b", pt(-100.0, 0.0)), // directly left
            ("c", pt(200.0, 0.0)),  // further right
        ];
        let result = find_nearest(origin, &Direction::Right, items.into_iter(), None::<&&str>);
        assert_eq!(result, Some("a"));
    }

    #[test]
    fn find_nearest_up() {
        let origin = pt(0.0, 0.0);
        let items = vec![("above", pt(0.0, -100.0)), ("below", pt(0.0, 100.0))];
        let result = find_nearest(origin, &Direction::Up, items.into_iter(), None::<&&str>);
        assert_eq!(result, Some("above"));
    }

    #[test]
    fn find_nearest_down() {
        let origin = pt(0.0, 0.0);
        let items = vec![("above", pt(0.0, -100.0)), ("below", pt(0.0, 100.0))];
        let result = find_nearest(origin, &Direction::Down, items.into_iter(), None::<&&str>);
        assert_eq!(result, Some("below"));
    }

    #[test]
    fn find_nearest_left() {
        let origin = pt(0.0, 0.0);
        let items = vec![("left", pt(-100.0, 0.0)), ("right", pt(100.0, 0.0))];
        let result = find_nearest(origin, &Direction::Left, items.into_iter(), None::<&&str>);
        assert_eq!(result, Some("left"));
    }

    #[test]
    fn find_nearest_outside_cone() {
        // Item at 60° from the right axis — outside the 45° cone
        let origin = pt(0.0, 0.0);
        let items = vec![("diagonal", pt(50.0, 100.0))];
        let result = find_nearest(origin, &Direction::Right, items.into_iter(), None::<&&str>);
        assert_eq!(result, None);
    }

    #[test]
    fn find_nearest_skips_self() {
        let origin = pt(0.0, 0.0);
        let items = vec![("self", pt(10.0, 0.0)), ("other", pt(20.0, 0.0))];
        let result = find_nearest(origin, &Direction::Right, items.into_iter(), Some(&"self"));
        assert_eq!(result, Some("other"));
    }

    #[test]
    fn find_nearest_empty() {
        let origin = pt(0.0, 0.0);
        let items: Vec<(&str, Point<f64, Logical>)> = vec![];
        let result = find_nearest(origin, &Direction::Right, items.into_iter(), None::<&&str>);
        assert_eq!(result, None);
    }

    #[test]
    fn closest_point_on_a_rect_whose_far_edge_passes_i32_max() {
        let loc = CanvasLoc::from((1_000, -1_000));
        let size = Size::from((i32::MAX, i32::MAX));
        let far = pt(1e12, 1e12);
        assert_eq!(
            closest_point_on_rect(far, loc, size),
            pt(1_000.0 + i32::MAX as f64, -1_000.0 + i32::MAX as f64)
        );
    }

    fn bookmarks(entries: &[(&str, f64, f64)]) -> BTreeMap<String, [f64; 2]> {
        entries
            .iter()
            .map(|&(name, x, y)| (name.to_owned(), [x, y]))
            .collect()
    }

    #[test]
    fn point_visibility_inclusive_and_zoom_aware() {
        let viewport = vp(1000, 1000);
        // Origin at the top-left corner of the viewport (inclusive edge).
        assert!(is_point_visible(pt(0.0, 0.0), cam(0.0, 0.0), viewport, 1.0));
        // Just outside the right edge at zoom 1.0.
        assert!(!is_point_visible(
            pt(1001.0, 0.0),
            cam(0.0, 0.0),
            viewport,
            1.0
        ));
        // At zoom 0.5 the viewport covers 2000 canvas units, so it's visible.
        assert!(is_point_visible(
            pt(1001.0, 0.0),
            cam(0.0, 0.0),
            viewport,
            0.5
        ));
    }

    #[test]
    fn active_bookmark_none_when_empty() {
        let bms = bookmarks(&[]);
        assert_eq!(
            active_bookmark(
                &bms,
                cam(0.0, 0.0),
                vp(1000, 1000),
                1.0,
                pt(500.0, 500.0),
                None
            ),
            None
        );
    }

    #[test]
    fn active_bookmark_none_when_all_off_screen() {
        // Bookmark Y-up (500, -600) → internal (500, 600) sits inside a
        // 1000x1000 viewport at camera (0,0), so shift the camera away.
        let bms = bookmarks(&[("far", 5000.0, -5000.0)]);
        assert_eq!(
            active_bookmark(
                &bms,
                cam(0.0, 0.0),
                vp(1000, 1000),
                1.0,
                pt(500.0, 500.0),
                None
            ),
            None
        );
    }

    #[test]
    fn active_bookmark_nearest_wins() {
        // Camera (0,0), zoom 1.0, usable center (500,500) → target internal
        // (500, 500). "near" Y-up (450, -450) → internal (450, 450); "far"
        // Y-up (100, -100) → internal (100, 100). "near" is closer.
        let bms = bookmarks(&[("near", 450.0, -450.0), ("far", 100.0, -100.0)]);
        assert_eq!(
            active_bookmark(
                &bms,
                cam(0.0, 0.0),
                vp(1000, 1000),
                1.0,
                pt(500.0, 500.0),
                None
            ),
            Some("near".to_owned())
        );
    }

    #[test]
    fn active_bookmark_y_flip() {
        // A bookmark at positive Y-up y matches a camera looking at negative
        // internal y. Bookmark Y-up (0, 400) → internal (0, -400). Put it dead
        // center by aiming the target there: camera (-500, -900), usable center
        // (500, 500), zoom 1.0 → target internal (0, -400).
        let bms = bookmarks(&[("up", 0.0, 400.0)]);
        assert_eq!(
            active_bookmark(
                &bms,
                cam(-500.0, -900.0),
                vp(1000, 1000),
                1.0,
                pt(500.0, 500.0),
                None,
            ),
            Some("up".to_owned())
        );
        // A camera looking at positive internal y (i.e. negative Y-up) must NOT
        // see this bookmark as visible.
        assert_eq!(
            active_bookmark(
                &bms,
                cam(-500.0, 100.0),
                vp(1000, 1000),
                1.0,
                pt(500.0, 500.0),
                None,
            ),
            None
        );
    }

    #[test]
    fn active_bookmark_hysteresis_holds_incumbent() {
        // Two bookmarks, incumbent "a" slightly farther than rival "b" but not
        // by >10%: incumbent keeps the title. Target internal (500, 500).
        // "a" internal (450, 500) → dist 50; "b" internal (550, 500) → dist 50.
        // Nudge so "b" is only ~9% closer: a at dist 55, b at dist 50.
        let bms = bookmarks(&[("a", 445.0, -500.0), ("b", 550.0, -500.0)]);
        let held = active_bookmark(
            &bms,
            cam(0.0, 0.0),
            vp(1000, 1000),
            1.0,
            pt(500.0, 500.0),
            Some("a"),
        );
        assert_eq!(held, Some("a".to_owned()));
    }

    #[test]
    fn active_bookmark_hysteresis_yields_to_decisive_rival() {
        // Rival "b" is >10% closer than incumbent "a": rival wins.
        // "a" internal (300, 500) → dist 200; "b" internal (550, 500) → dist 50.
        let bms = bookmarks(&[("a", 300.0, -500.0), ("b", 550.0, -500.0)]);
        let flipped = active_bookmark(
            &bms,
            cam(0.0, 0.0),
            vp(1000, 1000),
            1.0,
            pt(500.0, 500.0),
            Some("a"),
        );
        assert_eq!(flipped, Some("b".to_owned()));
    }

    #[test]
    fn active_bookmark_incumbent_left_rect_falls_back_to_nearest() {
        // Incumbent "gone" is no longer visible → normal nearest-wins among the
        // remaining candidates, no hysteresis credit for the absent incumbent.
        let bms = bookmarks(&[("here", 450.0, -450.0)]);
        let result = active_bookmark(
            &bms,
            cam(0.0, 0.0),
            vp(1000, 1000),
            1.0,
            pt(500.0, 500.0),
            Some("gone"),
        );
        assert_eq!(result, Some("here".to_owned()));
    }

    #[test]
    fn active_bookmark_tie_break_by_name() {
        // Two equidistant candidates → BTreeMap order wins ("a" before "b").
        // Both at internal (500, 450) and (500, 550), dist 50 each.
        let bms = bookmarks(&[("b", 500.0, -550.0), ("a", 500.0, -450.0)]);
        assert_eq!(
            active_bookmark(
                &bms,
                cam(0.0, 0.0),
                vp(1000, 1000),
                1.0,
                pt(500.0, 500.0),
                None
            ),
            Some("a".to_owned())
        );
    }

    #[test]
    fn active_bookmark_midpoint_pan_does_not_flip() {
        // Incumbent "a" and rival "b" straddle the viewport. Panning the camera
        // toward the midpoint keeps both near-equidistant, so the incumbent
        // holds until the rival crosses the 10% margin.
        let bms = bookmarks(&[("a", 200.0, -500.0), ("b", 800.0, -500.0)]);
        // Target moved slightly toward "b" (usable center → internal 520,500):
        // a dist 320, b dist 280 → b is 12.5% closer, so it flips.
        let cam_near_b = cam(20.0, 0.0);
        assert_eq!(
            active_bookmark(
                &bms,
                cam_near_b,
                vp(1000, 1000),
                1.0,
                pt(500.0, 500.0),
                Some("a")
            ),
            Some("b".to_owned())
        );
        // A gentler pan (internal target 505,500): a dist 305, b dist 295 →
        // only ~3% closer, incumbent holds.
        let cam_slight = cam(5.0, 0.0);
        assert_eq!(
            active_bookmark(
                &bms,
                cam_slight,
                vp(1000, 1000),
                1.0,
                pt(500.0, 500.0),
                Some("a")
            ),
            Some("a".to_owned())
        );
    }

    fn usable_rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new(Point::from((x, y)), Size::from((w, h)))
    }

    fn frame_rect(x: f64, y: f64, w: f64, h: f64) -> Rectangle<f64, Logical> {
        Rectangle::new(Point::from((x, y)), Size::from((w, h)))
    }

    #[test]
    fn coverage_is_exact_at_exact_equality() {
        assert_eq!(
            coverage(
                frame_rect(0.0, 0.0, 1920.0, 1080.0),
                usable_rect(0, 0, 1920, 1080),
                0.0
            ),
            Coverage::Exact
        );
    }

    #[test]
    fn coverage_is_overhang_when_oversize() {
        assert_eq!(
            coverage(
                frame_rect(-10.0, -10.0, 1940.0, 1100.0),
                usable_rect(0, 0, 1920, 1080),
                0.0
            ),
            Coverage::Overhang
        );
    }

    #[test]
    fn coverage_is_exact_with_negligible_float_noise() {
        let usable = usable_rect(0, 0, 1920, 1080);
        assert_eq!(
            coverage(frame_rect(1e-9, 0.0, 1920.0 - 1e-9, 1080.0), usable, 0.0),
            Coverage::Exact,
            "a hair short is still flush"
        );
        assert_eq!(
            coverage(frame_rect(-1e-9, 0.0, 1920.0 + 2e-9, 1080.0), usable, 0.0),
            Coverage::Exact,
            "a hair over is still flush"
        );
    }

    #[test]
    fn coverage_is_overhang_half_a_pixel_past_one_edge() {
        assert_eq!(
            coverage(
                frame_rect(-0.5, 0.0, 1920.5, 1080.0),
                usable_rect(0, 0, 1920, 1080),
                0.0
            ),
            Coverage::Overhang
        );
    }

    #[test]
    fn coverage_is_none_half_a_pixel_short_on_one_edge() {
        // Half a pixel is a real, visible sliver (a fractional pan can leave a
        // fill exactly this short), not float noise — must not cover.
        assert_eq!(
            coverage(
                frame_rect(0.5, 0.0, 1919.5, 1080.0),
                usable_rect(0, 0, 1920, 1080),
                0.0
            ),
            Coverage::None
        );
    }

    #[test]
    fn coverage_is_none_when_exactly_one_pixel_short_on_each_edge() {
        let usable = usable_rect(0, 0, 1920, 1080);
        assert_eq!(
            coverage(frame_rect(1.0, 0.0, 1919.0, 1080.0), usable, 0.0),
            Coverage::None,
            "left edge a pixel short"
        );
        assert_eq!(
            coverage(frame_rect(0.0, 1.0, 1920.0, 1079.0), usable, 0.0),
            Coverage::None,
            "top edge a pixel short"
        );
        assert_eq!(
            coverage(frame_rect(0.0, 0.0, 1919.0, 1080.0), usable, 0.0),
            Coverage::None,
            "right edge a pixel short"
        );
        assert_eq!(
            coverage(frame_rect(0.0, 0.0, 1920.0, 1079.0), usable, 0.0),
            Coverage::None,
            "bottom edge a pixel short"
        );
    }

    #[test]
    fn coverage_is_none_when_short_on_one_edge_and_past_another() {
        // Overhang must not outrank a shortfall: a sliver of canvas still shows.
        assert_eq!(
            coverage(
                frame_rect(-10.0, 0.0, 1925.0, 1080.0),
                usable_rect(0, 0, 1920, 1080),
                0.0
            ),
            Coverage::None
        );
    }

    #[test]
    fn coverage_tolerates_the_noise_it_is_given_and_nothing_wider() {
        let usable = usable_rect(0, 0, 1920, 1080);
        assert_eq!(
            coverage(frame_rect(5.0, 0.0, 1915.0, 1080.0), usable, 0.0),
            Coverage::None,
            "test setup bug: five px short is a sliver"
        );
        assert_eq!(
            coverage(frame_rect(5.0, 0.0, 1915.0, 1080.0), usable, 64.0),
            Coverage::Exact,
            "within the noise it is flush"
        );
        assert_eq!(
            coverage(frame_rect(-9.0, 5.0, 1929.0, 1075.0), usable, 64.0),
            Coverage::Exact,
            "and so is a reach past an edge within it"
        );
        assert_eq!(
            coverage(frame_rect(65.0, 0.0, 1855.0, 1080.0), usable, 64.0),
            Coverage::None,
            "past it the sliver shows"
        );
    }

    #[test]
    fn coverage_noise_below_the_floor_changes_nothing() {
        let usable = usable_rect(0, 0, 1920, 1080);
        assert_eq!(
            coverage(
                frame_rect(1e-5, 0.0, 1920.0 - 1e-5, 1080.0),
                usable,
                4.77e-7
            ),
            Coverage::None
        );
        assert_eq!(
            coverage(
                frame_rect(-1e-5, 0.0, 1920.0 + 2e-5, 1080.0),
                usable,
                4.77e-7
            ),
            Coverage::Overhang
        );
    }

    #[test]
    fn coverage_is_none_when_far_away() {
        assert_eq!(
            coverage(
                frame_rect(5000.0, 5000.0, 1920.0, 1080.0),
                usable_rect(0, 0, 1920, 1080),
                0.0
            ),
            Coverage::None
        );
    }

    fn snap_rect(x: f64, y: f64, w: f64, h: f64) -> SnapRect {
        SnapRect {
            x_low: x,
            x_high: x + w,
            y_low: y,
            y_high: y + h,
        }
    }

    #[test]
    fn minimal_reveal_holds_a_frame_already_clear_of_the_inset() {
        let frame = snap_rect(100.0, 100.0, 300.0, 200.0);
        let usable = usable_rect(0, 0, 1920, 1080);
        assert_eq!(
            minimal_reveal_camera(&frame, cam(0.0, 0.0), 1.0, usable, 20.0),
            cam(0.0, 0.0)
        );
    }

    #[test]
    fn minimal_reveal_pans_each_clipped_edge_to_the_inset() {
        let usable = usable_rect(0, 40, 1920, 1040);
        // Past the right edge and short of the top one (under a 40 px bar).
        let frame = snap_rect(1750.0, 30.0, 300.0, 200.0);
        let camera = minimal_reveal_camera(&frame, cam(0.0, 0.0), 1.0, usable, 20.0);
        assert_eq!(camera, cam(2050.0 - 1900.0, 30.0 - 60.0));
    }

    #[test]
    fn minimal_reveal_centers_an_axis_the_frame_and_insets_overflow() {
        let usable = usable_rect(0, 0, 1920, 1080);
        // 1050 tall plus two 20 px insets overflows 1080; the width fits.
        let frame = snap_rect(1750.0, 0.0, 300.0, 1050.0);
        let camera = minimal_reveal_camera(&frame, cam(0.0, 0.0), 1.0, usable, 20.0);
        assert_eq!(camera, cam(2050.0 - 1900.0, 525.0 - 540.0));
    }

    #[test]
    fn minimal_reveal_measures_the_inset_in_canvas_px() {
        let usable = usable_rect(0, 0, 1920, 1080);
        let frame = snap_rect(3700.0, 100.0, 300.0, 200.0);
        // At zoom 0.5 the 20 px inset shows as 10: the right edge lands at
        // screen 1910, i.e. canvas 4000 = camera + 1910 / 0.5.
        let camera = minimal_reveal_camera(&frame, cam(0.0, 0.0), 0.5, usable, 20.0);
        assert_eq!(camera, cam(4000.0 - 3820.0, 0.0));
    }

    #[test]
    fn leading_edge_holds_an_edge_short_of_its_line_in_canvas_px() {
        let usable = usable_rect(0, 0, 1920, 1080);
        // Too wide for the view at zoom 0.5, its left part off screen. The
        // 20 px inset shows as 10, so the line lies at canvas 3820.
        let frame = snap_rect(-1185.0, 100.0, 5000.0, 200.0);
        let camera = leading_edge_camera(&frame, cam(0.0, 0.0), 0.5, usable, 20.0, true, true);
        assert_eq!(camera, cam(0.0, 0.0));
    }

    #[test]
    fn leading_edge_puts_each_leading_edge_on_its_line() {
        let usable = usable_rect(0, 40, 1920, 1040);
        // Past all four lines at once, too big for the view both ways.
        let frame = snap_rect(-100.0, 0.0, 2200.0, 1200.0);
        for (horizontal, forward, expected) in [
            (true, true, cam(2100.0 - 1900.0, 0.0)),
            (true, false, cam(-100.0 - 20.0, 0.0)),
            (false, true, cam(0.0, 1200.0 - 1060.0)),
            (false, false, cam(0.0, 0.0 - 60.0)),
        ] {
            let camera = leading_edge_camera(
                &frame,
                cam(0.0, 0.0),
                1.0,
                usable,
                20.0,
                horizontal,
                forward,
            );
            assert_eq!(
                camera, expected,
                "horizontal {horizontal}, forward {forward}"
            );
        }
    }

    fn every(rate_hz: f64) -> Duration {
        Duration::from_secs_f64(1.0 / rate_hz)
    }

    fn reads_zero(v: &ViewVelocity) -> bool {
        v.camera_velocity() == cam(0.0, 0.0) && v.zoom_velocity() == 0.0 && !v.is_moving()
    }

    #[test]
    fn view_velocity_first_sample_reads_zero() {
        let mut v = ViewVelocity::default();
        v.sample(cam(300.0, -200.0), 0.5, false, Instant::now(), every(60.0));
        assert!(reads_zero(&v));
    }

    #[test]
    fn view_velocity_still_view_reads_exactly_zero() {
        let refresh = every(60.0);
        let start = Instant::now();
        let mut v = ViewVelocity::default();
        for frame in 0..5 {
            v.sample(
                cam(10.0, 20.0),
                0.75,
                false,
                start + refresh * frame,
                refresh,
            );
            assert!(reads_zero(&v), "frame {frame}");
        }
    }

    #[test]
    fn view_velocity_reads_the_same_speed_at_60_and_144_hz() {
        // From the move's first frame on: the window starts at the frame drawn
        // at rest before it, not a window back.
        for rate in [60.0, 144.0] {
            let refresh = every(rate);
            let start = Instant::now();
            let mut v = ViewVelocity::default();
            for frame in 0..20 {
                let t = (refresh * frame).as_secs_f64();
                let camera = cam(600.0 * t, -300.0 * t);
                v.sample(
                    camera,
                    1.0 - 0.5 * t,
                    false,
                    start + refresh * frame,
                    refresh,
                );
                if frame == 0 {
                    continue;
                }
                let camera = v.camera_velocity();
                assert!(
                    (camera.x - 600.0).abs() < 1e-6,
                    "{rate} Hz, frame {frame}: {camera:?}"
                );
                assert!(
                    (camera.y + 300.0).abs() < 1e-6,
                    "{rate} Hz, frame {frame}: {camera:?}"
                );
                assert!(
                    (v.zoom_velocity() + 0.5).abs() < 1e-9,
                    "{rate} Hz, frame {frame}"
                );
            }
        }
    }

    #[test]
    fn view_velocity_reads_a_move_after_a_rest_from_its_first_frame() {
        // The pause before the move is idle time, whether it is shorter than
        // the window or longer: a window reaching back into it would read a
        // fraction of the speed until it filled.
        for rate in [60.0, 144.0] {
            let refresh = every(rate);
            for rest in [
                refresh * 2,
                refresh * 3,
                Duration::from_millis(45),
                Duration::from_secs(2),
            ] {
                let start = Instant::now();
                let mut v = ViewVelocity::default();
                v.sample(cam(0.0, 0.0), 1.0, false, start, refresh);
                let first = start + rest;
                for frame in 0..20 {
                    let t = (refresh * (frame + 1)).as_secs_f64();
                    v.sample(
                        cam(600.0 * t, 0.0),
                        1.0,
                        false,
                        first + refresh * frame,
                        refresh,
                    );
                    let camera = v.camera_velocity();
                    assert!(
                        (camera.x - 600.0).abs() < 1e-6,
                        "{rate} Hz after {rest:?} at rest, moving frame {frame}: {camera:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn view_velocity_reads_input_steps_at_their_speed_on_any_panel() {
        // Input moves the view per event: a 90 Hz or 125 Hz device under a 60
        // Hz or 144 Hz panel leaves a different number of events in each frame.
        const STEP: f64 = 8.0;
        for panel in [60.0, 144.0] {
            let refresh = every(panel);
            for input in [90.0, 125.0] {
                let event = every(input);
                let speed = STEP / event.as_secs_f64();
                for phase in 0..8 {
                    let start = Instant::now();
                    let first_event = start + refresh * 10 + event * phase / 8;
                    let mut next_event = first_event;
                    let mut x = 0.0;
                    let mut v = ViewVelocity::default();
                    for frame in 0..60 {
                        let now = start + refresh * frame;
                        while next_event <= now {
                            x += STEP;
                            next_event += event;
                        }
                        v.sample(cam(x, 0.0), 1.0, false, now, refresh);
                        if now >= first_event + VIEW_VELOCITY_WINDOW {
                            let ratio = v.camera_velocity().x / speed;
                            assert!(
                                (ratio - 1.0).abs() < 0.2,
                                "{input} Hz input, {panel} Hz panel, phase {phase}/8, \
                                 frame {frame}: {ratio}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn view_velocity_sign_follows_the_direction() {
        let refresh = every(60.0);
        let start = Instant::now();
        for (to, zoom_to) in [(cam(10.0, -10.0), 1.1), (cam(-10.0, 10.0), 0.9)] {
            let mut v = ViewVelocity::default();
            v.sample(cam(0.0, 0.0), 1.0, false, start, refresh);
            v.sample(to, zoom_to, false, start + refresh, refresh);
            let camera = v.camera_velocity();
            assert_eq!(camera.x.signum(), to.x.signum());
            assert_eq!(camera.y.signum(), to.y.signum());
            assert_eq!(v.zoom_velocity().signum(), (zoom_to - 1.0).signum());
        }
    }

    #[test]
    fn view_velocity_dips_by_its_share_of_the_window_on_a_frame_with_no_new_motion() {
        // A touchpad slower than the panel leaves some frames with no motion.
        let refresh = every(144.0);
        let start = Instant::now();
        let mut v = ViewVelocity::default();
        for frame in 0..=20 {
            let x = 10.0 * f64::from(frame);
            v.sample(cam(x, 0.0), 1.0, false, start + refresh * frame, refresh);
        }
        let speed = 10.0 / refresh.as_secs_f64();
        assert!((v.camera_velocity().x - speed).abs() < 1e-6);

        v.sample(cam(200.0, 0.0), 1.0, false, start + refresh * 21, refresh);
        let dipped = speed * (1.0 - refresh.as_secs_f64() / VIEW_VELOCITY_WINDOW.as_secs_f64());
        assert!(
            (v.camera_velocity().x - dipped).abs() < 1e-6,
            "{} against {dipped}",
            v.camera_velocity().x
        );

        // The next event catches the view up: the window is back to the speed.
        v.sample(cam(220.0, 0.0), 1.0, false, start + refresh * 22, refresh);
        assert!((v.camera_velocity().x - speed).abs() < 1e-6);
    }

    #[test]
    fn view_velocity_falls_each_frame_then_reads_exactly_zero_once_the_move_leaves_the_window() {
        const LAST_MOVE: u32 = 10;
        for rate in [60.0, 144.0] {
            let refresh = every(rate);
            let start = Instant::now();
            let last_move = start + refresh * LAST_MOVE;
            let mut v = ViewVelocity::default();
            let mut previous = (cam(0.0, 0.0), 0.0_f64);
            let mut falling = 0;
            let mut settled = false;
            for frame in 0..40 {
                let now = start + refresh * frame;
                let t = (refresh * frame.min(LAST_MOVE)).as_secs_f64();
                v.sample(
                    cam(600.0 * t, -300.0 * t),
                    1.0 - 0.5 * t,
                    false,
                    now,
                    refresh,
                );
                let reading = (v.camera_velocity(), v.zoom_velocity());
                if frame > LAST_MOVE {
                    if now >= last_move + VIEW_VELOCITY_WINDOW {
                        assert!(reads_zero(&v), "{rate} Hz, frame {frame}: {reading:?}");
                        settled = true;
                        break;
                    }
                    let ((camera, zoom), (was, was_zoom)) = (reading, previous);
                    assert!(
                        camera.x.abs() < was.x.abs()
                            && camera.y.abs() < was.y.abs()
                            && zoom.abs() < was_zoom.abs(),
                        "{rate} Hz, frame {frame}: {reading:?} after {previous:?}"
                    );
                    assert!(v.is_moving(), "{rate} Hz, frame {frame}");
                    falling += 1;
                }
                previous = reading;
            }
            assert!(settled, "{rate} Hz: the reading settles");
            assert!(
                falling > 0,
                "{rate} Hz: the reading falls before it settles"
            );
        }
    }

    #[test]
    fn view_velocity_settles_to_exactly_zero_past_the_pause_window() {
        let refresh = every(60.0);
        let start = Instant::now();
        let mut v = ViewVelocity::default();
        v.sample(cam(0.0, 0.0), 1.0, false, start, refresh);
        v.sample(cam(10.0, 0.0), 1.5, false, start + refresh, refresh);

        v.sample(cam(10.0, 0.0), 1.5, false, start + refresh * 3, refresh);
        assert!(v.is_moving(), "two refreshes is inside the window");

        v.sample(cam(10.0, 0.0), 1.5, false, start + refresh * 6, refresh);
        assert!(reads_zero(&v));
    }

    #[test]
    fn view_velocity_pause_window_is_never_shorter_than_a_slow_touchpad_gap() {
        // A 40 ms gap between a slow touchpad's events, on a 144 Hz panel.
        let refresh = every(144.0);
        let start = Instant::now();
        let mut v = ViewVelocity::default();
        v.sample(cam(0.0, 0.0), 1.0, false, start, refresh);
        v.sample(cam(10.0, 0.0), 1.0, false, start + refresh, refresh);
        let at = start + refresh + Duration::from_millis(40);
        v.sample(cam(10.0, 0.0), 1.0, false, at, refresh);
        assert!(v.is_moving());
    }

    #[test]
    fn view_velocity_after_a_pause_measures_over_one_refresh() {
        let refresh = every(60.0);
        let start = Instant::now();
        let mut v = ViewVelocity::default();
        v.sample(cam(0.0, 0.0), 1.0, false, start, refresh);
        v.sample(
            cam(10.0, 0.0),
            1.0,
            false,
            start + Duration::from_secs(2),
            refresh,
        );
        let one_frame = 10.0 / refresh.as_secs_f64();
        assert!((v.camera_velocity().x - one_frame).abs() < 1e-6);
    }

    #[test]
    fn view_velocity_out_of_a_recent_rest_frame_measures_over_its_gap() {
        // A frame drawn at rest just before the move (a cursor motion, a client
        // commit) bounds the move's duration: it took that gap, not a refresh.
        let refresh = every(60.0);
        let start = Instant::now();
        let mut v = ViewVelocity::default();
        v.sample(cam(0.0, 0.0), 1.0, false, start, refresh);
        v.sample(
            cam(3.0, 0.0),
            1.0,
            false,
            start + Duration::from_millis(5),
            refresh,
        );
        assert!((v.camera_velocity().x - 600.0).abs() < 1e-6);
    }

    #[test]
    fn view_velocity_measures_a_stall_mid_motion_over_its_whole_gap() {
        // A hitch while the view moves: the view kept moving through the gap,
        // so the gap is the time the move took, not idle time.
        let refresh = every(60.0);
        let start = Instant::now();
        let mut v = ViewVelocity::default();
        for frame in 0..4 {
            let at = refresh * frame;
            v.sample(
                cam(600.0 * at.as_secs_f64(), 0.0),
                1.0,
                false,
                start + at,
                refresh,
            );
        }
        // 120 ms: past the pause window.
        let at = refresh * 3 + Duration::from_millis(120);
        v.sample(
            cam(600.0 * at.as_secs_f64(), 0.0),
            1.0,
            false,
            start + at,
            refresh,
        );
        let camera = v.camera_velocity();
        assert!((camera.x - 600.0).abs() < 1e-6, "{camera:?}");
    }

    #[test]
    fn view_velocity_restarts_when_the_park_flips() {
        let refresh = every(60.0);
        let start = Instant::now();
        let mut v = ViewVelocity::default();
        v.sample(cam(0.0, 0.0), 0.5, false, start, refresh);
        v.sample(cam(10.0, 0.0), 0.5, false, start + refresh, refresh);
        assert!(v.is_moving());

        v.sample(
            cam(5000.0, -3000.0),
            1.0,
            true,
            start + refresh * 2,
            refresh,
        );
        assert!(reads_zero(&v));

        v.sample(
            cam(5010.0, -3000.0),
            1.0,
            true,
            start + refresh * 3,
            refresh,
        );
        let one_frame = 10.0 / refresh.as_secs_f64();
        assert!((v.camera_velocity().x - one_frame).abs() < 1e-6);
    }

    /// (base, proposed, result) of one `ZoomDetent::apply`.
    type DetentStep = (f64, f64, f64);

    #[test]
    fn zoom_detent_holds_a_gesture_on_its_side_of_native() {
        // (gesture starts at, its steps in order)
        let cases: &[(f64, &[DetentStep])] = &[
            // Below: stops at 1, still free below it.
            (0.6, &[(0.6, 1.8, 1.0), (0.6, 0.6, 0.6), (0.6, 0.3, 0.3)]),
            // Above, the mirror.
            (2.0, &[(2.0, 0.5, 1.0), (2.0, 3.0, 3.0)]),
            // From native: no side inside the band, then the side it leaves on.
            (
                1.0,
                &[
                    (1.0, 1.04, 1.04),
                    (1.0, 0.97, 0.97),
                    (1.0, 1.5, 1.5),
                    (1.0, 0.5, 1.0),
                ],
            ),
            (1.0, &[(1.0, 0.9, 0.9), (1.0, 1.2, 1.0)]),
            // A stop lands on exactly 1, and the same gesture stays there.
            (0.6, &[(0.6, 1.8, 1.0), (1.0, 1.1, 1.0)]),
            // A base that contradicts the side restarts from that base.
            (0.6, &[(2.0, 0.5, 1.0)]),
            (2.0, &[(0.6, 1.8, 1.0)]),
            // A side-less detent whose base is outside the band restarts too...
            (1.0, &[(0.6, 2.0, 1.0)]),
            (1.0, &[(1.5, 0.5, 1.0)]),
            // ...one whose base is inside it does not.
            (1.0, &[(0.97, 1.455, 1.455), (1.455, 0.5, 1.0)]),
            // A start a float step off 1 is on it: free both ways.
            (1.0 + 2e-16, &[(1.0 + 2e-16, 0.9, 0.9)]),
            (1.0 - 2e-16, &[(1.0 - 2e-16, 1.2, 1.2)]),
            // Nor does a base a float step off 1 restart a side.
            (0.6, &[(0.6, 1.8, 1.0), (1.0 + 2e-16, 1.1, 1.0)]),
            // A result a float step above 1 lands on exactly 1; one a float
            // step under it stays as it is.
            (
                1.0,
                &[(1.0, 1.0 + 2e-16, 1.0), (1.0, 1.0 - 2e-16, 1.0 - 2e-16)],
            ),
            (0.6, &[(0.6, 1.0 - 2e-16, 1.0 - 2e-16)]),
        ];
        for &(start, steps) in cases {
            let mut detent = ZoomDetent::starting_at(start);
            for &(base, proposed, want) in steps {
                assert_eq!(
                    detent.apply(base, proposed),
                    want,
                    "from {start}: apply({base}, {proposed})"
                );
            }
        }
    }

    #[test]
    fn zoom_detent_takes_a_proposal_already_clamped_to_the_range() {
        // `max = 1`: a spread from native zoom proposes 1.3, clamped to 1.
        let max = 1.0;
        let mut clamped_first = ZoomDetent::starting_at(1.0);
        assert_eq!(clamped_first.apply(1.0, 1.3_f64.min(max)), 1.0);
        assert_eq!(clamped_first.apply(1.0, 0.8), 0.8, "the gesture zooms out");

        let mut clamped_after = ZoomDetent::starting_at(1.0);
        assert_eq!(clamped_after.apply(1.0, 1.3).min(max), 1.0);
        assert_eq!(
            clamped_after.apply(1.0, 0.8).min(max),
            1.0,
            "unclamped, the spread picks the side above and the way out stops"
        );
    }

    #[test]
    fn a_step_snaps_to_native_only_on_its_way_toward_it() {
        // (base, stepped, result)
        let cases = [
            (0.9, 0.99, 1.0),
            (1.1, 1.01, 1.0),
            (0.96, 1.03, 1.0),
            (1.04, 1.04 / 1.02, 1.0),
            // Away from native: a step smaller than the band leaves it.
            (1.0, 1.0 / 1.05, 1.0 / 1.05),
            (1.0, 1.02, 1.02),
            (1.02, 1.04, 1.04),
            (0.97, 0.97, 0.97),
            // Outside the band, or on its edge: no snap.
            (0.5, 0.94, 0.94),
            (0.9, 0.95, 0.95),
            (1.2, 1.05, 1.05),
        ];
        for (base, z, want) in cases {
            assert_eq!(snap_zoom_toward_native(base, z), want, "{base} -> {z}");
        }
    }

    mod bounds {
        use super::*;
        use proptest::prelude::*;

        fn edges(b: CanvasBounds) -> [f64; 4] {
            [b.left, b.top, b.right, b.bottom]
        }

        fn distance_out(v: f64, lo: f64, hi: f64) -> f64 {
            (lo - v).max(v - hi).max(0.0)
        }

        // Small whole values make ties with the interval's ends common; the wide
        // range reaches past the position limit.
        fn coord() -> impl Strategy<Value = f64> {
            prop_oneof![(-40i32..40).prop_map(f64::from), -9.1e15..9.1e15f64]
        }

        proptest! {
            #[test]
            fn the_inward_rule_never_moves_out_and_never_jumps(
                lo in coord(),
                hi in coord(),
                cur in coord(),
                want in coord(),
            ) {
                let got = inward(lo, hi, cur, want);
                let hi = hi.max(lo);
                let (from, to) = (distance_out(cur, lo, hi), distance_out(got, lo, hi));
                prop_assert!(to <= from, "{got} is farther out than {cur}");
                if from == 0.0 {
                    prop_assert_eq!(to, 0.0, "an inside value left the interval");
                }
                if distance_out(want, lo, hi) == 0.0 {
                    prop_assert_eq!(got, want, "an inside want was altered");
                }
                prop_assert!(
                    cur.min(want) <= got && got <= cur.max(want),
                    "{got} is not between {cur} and {want}"
                );
            }

            #[test]
            fn an_empty_interval_is_the_point_lo_from_every_cur(
                lo in coord(),
                gap in prop_oneof![(1i32..40).prop_map(f64::from), 1.0..1e15f64],
                cur in coord(),
                want in coord(),
            ) {
                prop_assert_eq!(inward(lo, lo - gap, cur, want), inward(lo, lo, cur, want));
            }
        }

        fn rect(x: f64, y: f64, w: f64, h: f64) -> Rectangle<f64, Logical> {
            Rectangle::new(pt(x, y), Size::from((w, h)))
        }

        fn whole_rect() -> impl Strategy<Value = Rectangle<f64, Logical>> {
            (-5000i32..5000, -5000i32..5000, 0i32..3000, 0i32..3000).prop_map(|(x, y, w, h)| {
                rect(f64::from(x), f64::from(y), f64::from(w), f64::from(h))
            })
        }

        proptest! {
            #[test]
            fn the_box_round_frames_holds_them_reaches_the_minimum_and_grows_evenly(
                frames in prop::collection::vec(whole_rect(), 1..6),
                min_w in 0i32..4000,
                min_h in 0i32..4000,
            ) {
                let b = CanvasBounds::around(frames.clone(), Size::from((f64::from(min_w), f64::from(min_h))), pt(0.0, 0.0));
                let union = frames.iter().fold(None, |acc: Option<[f64; 4]>, r| {
                    let e = [r.loc.x, r.loc.y, r.loc.x + r.size.w, r.loc.y + r.size.h];
                    Some(acc.map_or(e, |a| [a[0].min(e[0]), a[1].min(e[1]), a[2].max(e[2]), a[3].max(e[3])]))
                }).unwrap();
                for (lo, hi, u_lo, u_hi, min) in [
                    (b.left, b.right, union[0], union[2], f64::from(min_w)),
                    (b.top, b.bottom, union[1], union[3], f64::from(min_h)),
                ] {
                    prop_assert!(lo <= u_lo && hi >= u_hi, "{b:?} does not hold {union:?}");
                    prop_assert_eq!(hi - lo, (u_hi - u_lo).max(min));
                    let (before, after) = (u_lo - lo, hi - u_hi);
                    prop_assert!(after == before || after == before + 1.0, "{before} before, {after} after");
                    prop_assert!(lo.fract() == 0.0 && hi.fract() == 0.0, "{b:?} has a half-pixel edge");
                }
            }
        }

        #[test]
        fn the_box_of_no_frame_is_the_minimum_round_home() {
            assert_eq!(
                edges(CanvasBounds::around(
                    [],
                    Size::from((1920.0, 1080.0)),
                    pt(3000.0, -500.0)
                )),
                [2040.0, -1040.0, 3960.0, 40.0]
            );
            assert_eq!(
                edges(CanvasBounds::around(
                    [],
                    Size::from((5.0, 3.0)),
                    pt(0.0, 0.0)
                )),
                edges(CanvasBounds::fixed(5.0, 3.0))
            );
        }

        #[test]
        fn a_box_grows_only_on_the_axis_short_of_the_minimum() {
            let wide = rect(-1500.0, 0.0, 3000.0, 300.0);
            assert_eq!(
                edges(CanvasBounds::around(
                    [wide],
                    Size::from((1920.0, 1080.0)),
                    pt(0.0, 0.0)
                )),
                [-1500.0, -390.0, 1500.0, 690.0]
            );
            let apart = [
                rect(-3000.0, -2000.0, 10.0, 10.0),
                rect(2990.0, 1990.0, 10.0, 10.0),
            ];
            assert_eq!(
                edges(CanvasBounds::around(
                    apart,
                    Size::from((1920.0, 1080.0)),
                    pt(0.0, 0.0)
                )),
                [-3000.0, -2000.0, 3000.0, 2000.0]
            );
        }

        #[test]
        fn a_point_counts_as_the_smallest_whole_pixel_rect_holding_it() {
            let whole_rect_of = |x, y| {
                let r = CanvasBounds::whole_pixel_rect(pt(x, y));
                [r.loc.x, r.loc.y, r.loc.x + r.size.w, r.loc.y + r.size.h]
            };

            assert_eq!(whole_rect_of(2.4, 7.6), [2.0, 7.0, 3.0, 8.0]);
            assert_eq!(whole_rect_of(-2.4, -7.6), [-3.0, -8.0, -2.0, -7.0]);
            assert_eq!(whole_rect_of(5.0, -3.0), [5.0, -3.0, 5.0, -3.0]);
        }

        #[test]
        fn a_union_holds_both() {
            let a = CanvasBounds::fixed(100.0, 100.0);
            let b = CanvasBounds::around(
                [rect(500.0, -20.0, 10.0, 10.0)],
                Size::default(),
                pt(0.0, 0.0),
            );
            assert_eq!(edges(a.union(b)), [-50.0, -50.0, 510.0, 50.0]);
            assert_eq!(a.union(b), b.union(a));
        }

        #[test]
        fn a_fixed_canvas_lies_around_the_origin_with_an_odd_pixel_right_and_down() {
            assert_eq!(
                edges(CanvasBounds::fixed(4000.0, 3000.0)),
                [-2000.0, -1500.0, 2000.0, 1500.0]
            );
            assert_eq!(edges(CanvasBounds::fixed(5.0, 3.0)), [-2.0, -1.0, 3.0, 2.0]);
            assert_eq!(edges(CanvasBounds::fixed(1.0, 1.0)), [0.0, 0.0, 1.0, 1.0]);
        }

        #[test]
        fn a_canvas_near_the_position_limit_keeps_whole_edges_and_stops_exactly() {
            let odd = 8_999_999_999_999_999.0;
            let b = CanvasBounds::fixed(odd, 9e15);
            assert_eq!(
                edges(b),
                [-4_499_999_999_999_999.0, -4.5e15, 4.5e15, 4.5e15]
            );
            assert_eq!(inward(b.left, b.right, 4.5e15 - 10.0, 4.6e15), 4.5e15);
            assert_eq!(inward(b.top, b.bottom, 0.0, -4.6e15), -4.5e15);
            assert_eq!(
                b.inward_frame(
                    pt(4.5e15 - 5000.0, 0.0),
                    pt(4.5e15, 0.0),
                    Size::from((1000.0, 600.0))
                ),
                pt(4.5e15 - 1000.0, 0.0)
            );
        }

        #[test]
        fn a_point_stops_on_the_edge_and_one_outside_moves_only_inward() {
            let b = CanvasBounds::fixed(4000.0, 3000.0);
            assert_eq!(inward(b.left, b.right, 0.0, 5000.0), 2000.0);
            assert_eq!(inward(b.top, b.bottom, 0.0, -9000.0), -1500.0);
            let outside = 3000.0;
            assert_eq!(inward(b.left, b.right, outside, 3500.0), outside);
            assert_eq!(inward(b.left, b.right, outside, 2500.0), 2500.0);
            assert_eq!(inward(b.left, b.right, outside, -5000.0), -2000.0);
        }

        #[test]
        fn a_frame_stops_flush_and_one_wider_than_the_canvas_keeps_its_left_edge() {
            let b = CanvasBounds::fixed(4000.0, 3000.0);
            let frame = Size::from((800.0, 600.0));
            assert_eq!(
                b.inward_frame(pt(0.0, 0.0), pt(5000.0, 5000.0), frame),
                pt(1200.0, 900.0)
            );
            assert_eq!(
                b.inward_frame(pt(0.0, 0.0), pt(-5000.0, -5000.0), frame),
                pt(-2000.0, -1500.0)
            );

            let wide = Size::from((5000.0, 600.0));
            for want in [-3000.0, -1000.0, 0.0, 3000.0] {
                assert_eq!(
                    b.inward_frame(pt(-2000.0, 0.0), pt(want, 0.0), wide).x,
                    -2000.0,
                    "want {want}"
                );
            }
            assert_eq!(
                b.inward_frame(pt(500.0, 0.0), pt(600.0, 0.0), wide).x,
                500.0
            );
            assert_eq!(
                b.inward_frame(pt(500.0, 0.0), pt(-3000.0, 0.0), wide).x,
                -2000.0
            );
            // Left of the canvas but right of where its right edge would allow:
            // it can still be brought in.
            assert_eq!(
                b.inward_frame(pt(-2500.0, 0.0), pt(0.0, 0.0), wide).x,
                -2000.0
            );
        }

        #[test]
        fn the_edges_are_inside_and_an_outside_point_has_a_nearest_inside_one() {
            let b = CanvasBounds::fixed(4000.0, 3000.0);
            assert!(b.contains(pt(-2000.0, 1500.0)));
            assert!(b.contains(pt(2000.0, -1500.0)));
            assert!(!b.contains(pt(2000.5, 0.0)));
            assert!(!b.contains(pt(0.0, -1501.0)));
            assert_eq!(b.nearest_inside(pt(9000.0, 100.0)), pt(2000.0, 100.0));
            assert_eq!(b.nearest_inside(pt(-9000.0, -9000.0)), pt(-2000.0, -1500.0));
            assert_eq!(b.nearest_inside(pt(10.0, 20.0)), pt(10.0, 20.0));
        }

        #[test]
        fn the_rule_form_is_a_windows_centre_y_up_and_size() {
            assert_eq!(
                CanvasBounds::fixed(4000.0, 3000.0).to_rule(),
                ([0, 0], [4000, 3000])
            );
            assert_eq!(CanvasBounds::fixed(5.0, 3.0).to_rule(), ([0, 0], [5, 3]));
            let off_centre = CanvasBounds {
                left: 100.0,
                top: -300.0,
                right: 401.0,
                bottom: -100.0,
            };
            let window = internal_to_rule(loc(100.0, -300.0), Size::from((301, 200)));
            assert_eq!(off_centre.to_rule(), ([window.0, window.1], [301, 200]));
            assert_eq!(window, (250, 200));
            let far = CanvasBounds::fixed(9e15, 9e15).to_rule();
            assert_eq!(
                far,
                ([0, 0], [9_000_000_000_000_000, 9_000_000_000_000_000])
            );
        }
    }
}
