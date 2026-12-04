//! Edge-pan arming: which output edges the pointer is pushing against and how
//! fast the camera should follow. Only the request is recorded here; the
//! animation tick in `viewport_animation.rs` applies it.
//!
//! An edge that physically touches another monitor is held back by
//! `edge_pan_latency_ms`, so a pointer heading for the next screen crosses to
//! it instead of dragging the canvas along. Components not facing a monitor
//! stay immediate, including at a mixed inner/outer corner.

use std::time::{Duration, Instant};

use smithay::output::Output;
use smithay::utils::{Logical, Point, Rectangle, Size};

use super::{DriftWm, output_logical_size, output_state};

#[derive(Clone, Copy)]
pub(crate) struct EdgePanDelay {
    pub(crate) edges: u8,
    pub(crate) entered_at: Instant,
}

/// The edge-pan curve window drags and the bare cursor share: eases in from 0
/// at the zone's inner boundary to `speed_max` at the edge of `area`. `None`
/// outside the zone, and for a zone that is not positive and finite.
pub(crate) fn edge_pan_velocity(
    screen_pos: Point<f64, Logical>,
    area: Rectangle<f64, Logical>,
    zone: f64,
    speed_min: f64,
    speed_max: f64,
) -> Option<Point<f64, Logical>> {
    // Depths divide by the zone: 0 or infinite yields NaN, which nothing
    // downstream filters.
    if zone <= 0.0 || !zone.is_finite() {
        return None;
    }

    let dist_left = screen_pos.x - area.loc.x;
    let dist_right = (area.loc.x + area.size.w) - screen_pos.x;
    let dist_top = screen_pos.y - area.loc.y;
    let dist_bottom = (area.loc.y + area.size.h) - screen_pos.y;
    let min_dist = dist_left.min(dist_right).min(dist_top).min(dist_bottom);

    if min_dist >= zone {
        return None;
    }

    let t = ((zone - min_dist) / zone).clamp(0.0, 1.0);
    let speed = speed_min + (speed_max - speed_min) * t * t;

    let mut vx = 0.0;
    let mut vy = 0.0;
    if dist_left < zone {
        vx -= speed * ((zone - dist_left) / zone);
    }
    if dist_right < zone {
        vx += speed * ((zone - dist_right) / zone);
    }
    if dist_top < zone {
        vy -= speed * ((zone - dist_top) / zone);
    }
    if dist_bottom < zone {
        vy += speed * ((zone - dist_bottom) / zone);
    }

    // Caps a deep corner at `speed`; below ~0.71 depth on both axes the pushes
    // stay under the cap, so a shallow corner runs up to √2 faster than an edge.
    let len = (vx * vx + vy * vy).sqrt();
    if len > speed {
        vx = vx / len * speed;
        vy = vy / len * speed;
    }

    Some(Point::from((vx, vy)))
}

/// Edge-pan velocity for the bare cursor across `zone` px of the *usable* area.
/// Measuring from the usable area keeps the zone reachable below a bar whose
/// exclusive zone is taller than `zone`. A side shared with `output` takes the
/// window drag's ramp; a side with a bar pans at flat `speed_max` across its
/// band, since the cursor cannot push against a bar and a ramp would leave the
/// speed to wherever it happens to rest. `None` outside the usable area or the
/// zone.
pub(crate) fn cursor_edge_pan_velocity(
    screen_pos: Point<f64, Logical>,
    output: Size<i32, Logical>,
    usable: Rectangle<i32, Logical>,
    zone: f64,
    speed_min: f64,
    speed_max: f64,
) -> Option<Point<f64, Logical>> {
    // The bar bands compare against the zone directly: an infinite one would
    // pan everywhere.
    if zone <= 0.0 || !zone.is_finite() {
        return None;
    }

    let bar_left = usable.loc.x > 0;
    let bar_top = usable.loc.y > 0;
    let bar_right = usable.loc.x + usable.size.w < output.w;
    let bar_bottom = usable.loc.y + usable.size.h < output.h;

    let usable = usable.to_f64();
    let usable_right = usable.loc.x + usable.size.w;
    let usable_bottom = usable.loc.y + usable.size.h;

    // Over a bar's reserved space the distances go negative and would read as
    // "even deeper in the zone". A far bar's space starts on the usable edge
    // itself.
    let past_right = if bar_right {
        screen_pos.x >= usable_right
    } else {
        screen_pos.x > usable_right
    };
    let past_bottom = if bar_bottom {
        screen_pos.y >= usable_bottom
    } else {
        screen_pos.y > usable_bottom
    };
    if screen_pos.x < usable.loc.x || past_right || screen_pos.y < usable.loc.y || past_bottom {
        return None;
    }

    // The pointer stops on the output's last pixel, one short of the far edge,
    // so measure a bare right or bottom edge to that pixel or a cursor pushed
    // against it never reaches the ramp's top. On a bar's side the ramp's edge
    // sits a zone further out, so only the flat band below acts there.
    let ramp_area = Rectangle::from_extremities(
        (
            if bar_left {
                usable.loc.x - zone
            } else {
                usable.loc.x
            },
            if bar_top {
                usable.loc.y - zone
            } else {
                usable.loc.y
            },
        ),
        (
            if bar_right {
                usable_right + zone
            } else {
                (usable_right - 1.0).max(usable.loc.x)
            },
            if bar_bottom {
                usable_bottom + zone
            } else {
                (usable_bottom - 1.0).max(usable.loc.y)
            },
        ),
    );
    // At a fractional scale the pointer can rest a column past the last pixel
    // the layer map counts; measured from there, a tiny zone would push the
    // ramp's depth to infinity.
    let ramp_pos = Point::from((
        screen_pos
            .x
            .clamp(ramp_area.loc.x, ramp_area.loc.x + ramp_area.size.w),
        screen_pos
            .y
            .clamp(ramp_area.loc.y, ramp_area.loc.y + ramp_area.size.h),
    ));
    let ramp = edge_pan_velocity(ramp_pos, ramp_area, zone, speed_min, speed_max);

    let mut flat = Point::<f64, Logical>::default();
    if bar_left && screen_pos.x - usable.loc.x < zone {
        flat.x -= speed_max;
    }
    if bar_right && usable_right - screen_pos.x < zone {
        flat.x += speed_max;
    }
    if bar_top && screen_pos.y - usable.loc.y < zone {
        flat.y -= speed_max;
    }
    if bar_bottom && usable_bottom - screen_pos.y < zone {
        flat.y += speed_max;
    }
    if flat == Point::default() {
        return ramp;
    }

    // Where a bar's band meets another band the two add up past the cap.
    let v = ramp.unwrap_or_default() + flat;
    let len = v.x.hypot(v.y);
    if len > speed_max {
        return Some(Point::from((v.x / len * speed_max, v.y / len * speed_max)));
    }
    Some(v)
}

/// The output size the layer map arranges bars in: it rounds the logical size
/// where `output_logical_size` rounds up, so at a fractional scale a bare edge
/// would look 1 px inset against the latter.
pub(crate) fn layer_map_output_size(output: &Output) -> Size<i32, Logical> {
    output
        .current_mode()
        .map(|mode| {
            let logical = mode
                .size
                .to_f64()
                .to_logical(output.current_scale().fractional_scale())
                .to_i32_round();
            output.current_transform().transform_size(logical)
        })
        .unwrap_or_default()
}

impl DriftWm {
    const EDGE_LEFT: u8 = 1 << 0;
    const EDGE_RIGHT: u8 = 1 << 1;
    const EDGE_TOP: u8 = 1 << 2;
    const EDGE_BOTTOM: u8 = 1 << 3;

    /// Arm edge-pan from a screen-local pointer position. The animation tick
    /// applies monitor-boundary latency; callers only describe pointer intent.
    pub(crate) fn update_edge_pan_request(
        &self,
        output: &Output,
        velocity: Option<Point<f64, Logical>>,
        screen_pos: Point<f64, Logical>,
    ) {
        let mut os = output_state(output);
        os.edge_pan_velocity = velocity;
        os.edge_pan_screen_pos = velocity.map(|_| screen_pos);
        if velocity.is_none() {
            os.edge_pan_delay = None;
        }
    }

    pub(crate) fn clear_edge_pan(&self, output: &Output) {
        let mut os = output_state(output);
        os.edge_pan_velocity = None;
        os.edge_pan_screen_pos = None;
        os.edge_pan_delay = None;
    }

    /// Edges of `output` that physically touch another output in layout space.
    /// A positive overlap is required, so monitors meeting only at a corner do
    /// not delay either edge.
    fn monitor_facing_edges_at(&self, output: &Output, screen_pos: Point<f64, Logical>) -> u8 {
        let os = output_state(output);
        let loc = os.layout_position;
        drop(os);
        let size = output_logical_size(output);
        let mut edges = 0;

        for other in self.space.outputs().filter(|other| *other != output) {
            let other_os = output_state(other);
            let other_loc = other_os.layout_position;
            drop(other_os);
            let other_size = output_logical_size(other);
            edges |= Self::shared_edges_at(loc, size, screen_pos, other_loc, other_size);
        }
        edges
    }

    /// Shared sides at one point on `loc`/`size`. Half-open spans match the
    /// layout's rectangle containment rule and make a point where two monitor
    /// segments meet belong to exactly one of them.
    fn shared_edges_at(
        loc: Point<i32, Logical>,
        size: Size<i32, Logical>,
        screen_pos: Point<f64, Logical>,
        other_loc: Point<i32, Logical>,
        other_size: Size<i32, Logical>,
    ) -> u8 {
        // Promote before adding sizes: fixed output positions are user input,
        // and a valid i32 position near either extreme must not overflow.
        let left = i64::from(loc.x);
        let right = left + i64::from(size.w);
        let top = i64::from(loc.y);
        let bottom = top + i64::from(size.h);
        let other_left = i64::from(other_loc.x);
        let other_right = other_left + i64::from(other_size.w);
        let other_top = i64::from(other_loc.y);
        let other_bottom = other_top + i64::from(other_size.h);
        let layout_x = loc.x as f64 + screen_pos.x;
        let layout_y = loc.y as f64 + screen_pos.y;
        let on_shared_vertical_span =
            top.max(other_top) as f64 <= layout_y && layout_y < bottom.min(other_bottom) as f64;
        let on_shared_horizontal_span =
            left.max(other_left) as f64 <= layout_x && layout_x < right.min(other_right) as f64;
        let mut edges = 0;

        if on_shared_vertical_span && left == other_right {
            edges |= Self::EDGE_LEFT;
        }
        if on_shared_vertical_span && right == other_left {
            edges |= Self::EDGE_RIGHT;
        }
        if on_shared_horizontal_span && top == other_bottom {
            edges |= Self::EDGE_TOP;
        }
        if on_shared_horizontal_span && bottom == other_top {
            edges |= Self::EDGE_BOTTOM;
        }
        edges
    }

    /// Resolve monitor-boundary latency on the frame tick. Non-monitor-facing
    /// components remain immediate, including at mixed inner/outer corners.
    ///
    /// A fullscreen output has no effective velocity: its camera is locked
    /// (see `set_camera_on`), and the caller's compensating pointer warp
    /// would otherwise walk the cursor off the parked window. The request
    /// stays armed and resumes once fullscreen exits.
    pub(super) fn effective_edge_pan_velocity(
        &self,
        output: &Output,
        now: Instant,
    ) -> Option<Point<f64, Logical>> {
        let latency = Duration::from_millis(self.config.edge_pan_latency_ms);
        let os = output_state(output);
        let requested = os.edge_pan_velocity?;
        let screen_pos = os.edge_pan_screen_pos?;
        drop(os);
        // Below the arming check, which is the common case and free: the
        // fullscreen lookup allocates the output name, and every output would pay
        // it every frame if it ran first. `edge_pan_delay` is left as it stands —
        // an armed delay keeps its `entered_at` frozen across the whole
        // fullscreen session, so a monitor-facing edge held throughout is already
        // past its latency when the exit lets the pan resume.
        if self.is_output_fullscreen(output) {
            return None;
        }
        let monitor_edges = self.monitor_facing_edges_at(output, screen_pos);
        let mut os = output_state(output);
        let mut immediate = requested;
        let mut delayed_edges = 0;

        if requested.x < 0.0 && monitor_edges & Self::EDGE_LEFT != 0 {
            immediate.x = 0.0;
            delayed_edges |= Self::EDGE_LEFT;
        } else if requested.x > 0.0 && monitor_edges & Self::EDGE_RIGHT != 0 {
            immediate.x = 0.0;
            delayed_edges |= Self::EDGE_RIGHT;
        }
        if requested.y < 0.0 && monitor_edges & Self::EDGE_TOP != 0 {
            immediate.y = 0.0;
            delayed_edges |= Self::EDGE_TOP;
        } else if requested.y > 0.0 && monitor_edges & Self::EDGE_BOTTOM != 0 {
            immediate.y = 0.0;
            delayed_edges |= Self::EDGE_BOTTOM;
        }

        if delayed_edges == 0 || latency.is_zero() {
            os.edge_pan_delay = None;
            return Some(requested);
        }

        let entered_at = match os.edge_pan_delay {
            Some(delay) if delay.edges == delayed_edges => delay.entered_at,
            _ => {
                os.edge_pan_delay = Some(EdgePanDelay {
                    edges: delayed_edges,
                    entered_at: now,
                });
                now
            }
        };
        if now.saturating_duration_since(entered_at) >= latency {
            Some(requested)
        } else if immediate.x != 0.0 || immediate.y != 0.0 {
            Some(immediate)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: f64 = 4.0;
    const MAX: f64 = 10.0;
    const ZONE: f64 = 100.0;

    fn output() -> Size<i32, Logical> {
        (1000, 800).into()
    }

    fn usable() -> Rectangle<i32, Logical> {
        Rectangle::from_size(output())
    }

    fn velocity_at(usable: Rectangle<i32, Logical>, x: f64, y: f64) -> Option<Point<f64, Logical>> {
        cursor_edge_pan_velocity(Point::from((x, y)), output(), usable, ZONE, MIN, MAX)
    }

    fn speed_at(x: f64, y: f64) -> Option<f64> {
        let v = velocity_at(usable(), x, y)?;
        Some(v.x.hypot(v.y))
    }

    fn assert_velocity(v: Option<Point<f64, Logical>>, expected: (f64, f64), context: &str) {
        let v = v.unwrap_or_else(|| panic!("{context}: no pan"));
        assert!(
            (v.x - expected.0).abs() < 1e-9 && (v.y - expected.1).abs() < 1e-9,
            "{context}: velocity {v:?}, expected {expected:?}"
        );
    }

    /// Closed form for a single edge at depth `t` into the zone.
    fn single_edge(t: f64) -> f64 {
        t * (MIN + (MAX - MIN) * t * t)
    }

    #[test]
    fn cursor_pan_starts_from_nothing_at_the_zone_boundary() {
        let speed = speed_at(ZONE - 0.01, 400.0).unwrap();
        assert!(speed < 1e-3, "speed {speed}");
    }

    #[test]
    fn cursor_pan_halfway_into_the_zone_follows_the_ramp() {
        let speed = speed_at(ZONE / 2.0, 400.0).unwrap();
        assert!((speed - single_edge(0.5)).abs() < 1e-9, "speed {speed}");
    }

    #[test]
    fn cursor_pan_at_the_edge_is_speed_max() {
        let speed = speed_at(0.0, 400.0).unwrap();
        assert!((speed - MAX).abs() < 1e-9, "speed {speed}");
    }

    #[test]
    fn cursor_pan_never_slows_as_the_cursor_goes_deeper() {
        let mut previous = 0.0;
        for step in 0..=100 {
            let x = ZONE - ZONE * step as f64 / 100.0;
            let speed = speed_at(x, 400.0).unwrap_or(0.0);
            assert!(speed >= previous, "x {x}: {speed} < {previous}");
            previous = speed;
        }
    }

    #[test]
    fn cursor_pan_in_the_corner_apex_equals_the_edge_apex() {
        let speed = speed_at(0.0, 0.0).unwrap();
        assert!((speed - MAX).abs() < 1e-9, "speed {speed}");
    }

    #[test]
    fn cursor_pan_never_exceeds_speed_max_anywhere_in_the_zone() {
        for xi in 0..=100 {
            for yi in 0..=100 {
                let (x, y) = (ZONE * xi as f64 / 100.0, ZONE * yi as f64 / 100.0);
                if let Some(speed) = speed_at(x, y) {
                    assert!(speed <= MAX + 1e-9, "({x}, {y}): {speed}");
                }
            }
        }
    }

    /// Usable area, cursor position, pan direction.
    type BesideBar = (Rectangle<i32, Logical>, (f64, f64), (f64, f64));

    /// A bar on the top, left, right and bottom in turn: the usable area beside
    /// it, the cursor `dist` px from the bar halfway along it (negative is over
    /// the bar), and the direction the camera pans there.
    fn beside_each_bar(dist: f64) -> [BesideBar; 4] {
        [
            (
                Rectangle::new((0, 40).into(), (1000, 760).into()),
                (500.0, 40.0 + dist),
                (0.0, -1.0),
            ),
            (
                Rectangle::new((60, 0).into(), (940, 800).into()),
                (60.0 + dist, 400.0),
                (-1.0, 0.0),
            ),
            (
                Rectangle::new((0, 0).into(), (940, 800).into()),
                (940.0 - dist, 400.0),
                (1.0, 0.0),
            ),
            (
                Rectangle::new((0, 0).into(), (1000, 760).into()),
                (500.0, 760.0 - dist),
                (0.0, 1.0),
            ),
        ]
    }

    #[test]
    fn cursor_pan_beside_a_bar_is_speed_max_across_the_whole_band() {
        for dist in [0.5, 1.0, ZONE / 4.0, ZONE / 2.0, ZONE - 1.0, ZONE - 0.01] {
            for (usable, (x, y), (dx, dy)) in beside_each_bar(dist) {
                assert_velocity(
                    velocity_at(usable, x, y),
                    (dx * MAX, dy * MAX),
                    &format!("{usable:?} at {dist} px from the bar"),
                );
            }
        }
    }

    #[test]
    fn cursor_pan_stops_just_past_a_bars_band() {
        for (usable, (x, y), _) in beside_each_bar(ZONE + 0.01) {
            assert_eq!(velocity_at(usable, x, y), None, "{usable:?}");
        }
    }

    #[test]
    fn cursor_over_a_bar_outside_the_usable_area_does_not_pan() {
        for dist in [-0.5, -10.0] {
            for (usable, (x, y), _) in beside_each_bar(dist) {
                assert_eq!(velocity_at(usable, x, y), None, "{usable:?} at {dist}");
            }
        }
    }

    #[test]
    fn cursor_on_a_right_or_bottom_bars_first_pixel_does_not_pan() {
        let right_bar = Rectangle::new((0, 0).into(), (940, 800).into());
        assert_eq!(velocity_at(right_bar, 940.0, 400.0), None);
        let bottom_bar = Rectangle::new((0, 0).into(), (1000, 760).into());
        assert_eq!(velocity_at(bottom_bar, 500.0, 760.0), None);
    }

    #[test]
    fn cursor_pan_on_the_sides_without_a_bar_still_ramps() {
        let half = single_edge(0.5);
        for (usable, _, bar_direction) in beside_each_bar(0.0) {
            let (left, top) = (usable.loc.x as f64, usable.loc.y as f64);
            // Bare far edges measure to the last pixel.
            let right = left + usable.size.w as f64 - 1.0;
            let bottom = top + usable.size.h as f64 - 1.0;
            let (mid_x, mid_y) = ((left + right) / 2.0, (top + bottom) / 2.0);
            let halfway_in = [
                ((left + ZONE / 2.0, mid_y), (-1.0, 0.0)),
                ((mid_x, top + ZONE / 2.0), (0.0, -1.0)),
                ((right - ZONE / 2.0, mid_y), (1.0, 0.0)),
                ((mid_x, bottom - ZONE / 2.0), (0.0, 1.0)),
            ];
            for ((x, y), (dx, dy)) in halfway_in {
                if (dx, dy) == bar_direction {
                    continue;
                }
                assert_velocity(
                    velocity_at(usable, x, y),
                    (dx * half, dy * half),
                    &format!("{usable:?} at ({x}, {y})"),
                );
            }
        }
    }

    /// A top bar beside a bare left edge: the bar's axis is flat, the bare one
    /// ramps, and the sum is held to `speed_max`.
    #[test]
    fn cursor_pan_in_a_corner_between_a_bar_and_a_bare_edge() {
        let usable = Rectangle::new((0, 40).into(), (1000, 760).into());
        let diagonal = MAX / 2f64.sqrt();

        // Against the bare edge both axes ask for full speed; the cap leaves the
        // same diagonal as a corner between two bars.
        assert_velocity(
            velocity_at(usable, 0.0, 90.0),
            (-diagonal, -diagonal),
            "pushed against the bare edge",
        );

        // Halfway into the bare zone the bar's axis leads.
        let half = single_edge(0.5);
        let scale = MAX / half.hypot(MAX);
        assert_velocity(
            velocity_at(usable, ZONE / 2.0, 90.0),
            (-half * scale, -MAX * scale),
            "halfway into the bare zone",
        );

        // Just outside the bare zone only the bar's band pans.
        assert_velocity(
            velocity_at(usable, ZONE + 0.01, 90.0),
            (0.0, -MAX),
            "past the bare zone",
        );
    }

    #[test]
    fn cursor_pan_in_a_corner_between_two_bars_is_the_diagonal() {
        let usable = Rectangle::new((60, 40).into(), (940, 760).into());
        let diagonal = MAX / 2f64.sqrt();
        for dist in [0.5, ZONE / 2.0, ZONE - 0.01] {
            assert_velocity(
                velocity_at(usable, 60.0 + dist, 40.0 + dist),
                (-diagonal, -diagonal),
                &format!("{dist} px from both bars"),
            );
        }
    }

    #[test]
    fn cursor_pan_never_exceeds_speed_max_anywhere_beside_bars() {
        let corner_bars = Rectangle::new((60, 40).into(), (880, 720).into());
        for usable in usable_areas().into_iter().chain([corner_bars]) {
            for xi in 0..=200 {
                for yi in 0..=160 {
                    let (x, y) = (xi as f64 * 5.0, yi as f64 * 5.0);
                    if let Some(v) = velocity_at(usable, x, y) {
                        let speed = v.x.hypot(v.y);
                        assert!(
                            speed.is_finite() && speed <= MAX + 1e-9,
                            "{usable:?} at ({x}, {y}): {v:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn cursor_pan_with_an_infinite_zone_beside_a_bar_never_pans() {
        let usable = Rectangle::new((0, 40).into(), (1000, 760).into());
        let v = cursor_edge_pan_velocity(
            Point::from((500.0, 400.0)),
            output(),
            usable,
            f64::INFINITY,
            MIN,
            MAX,
        );
        assert_eq!(v, None);
    }

    /// No bar, then a bar on the top, left, right and bottom in turn.
    fn usable_areas() -> [Rectangle<i32, Logical>; 5] {
        [
            usable(),
            Rectangle::new((0, 40).into(), (1000, 760).into()),
            Rectangle::new((60, 0).into(), (940, 800).into()),
            Rectangle::new((0, 0).into(), (940, 800).into()),
            Rectangle::new((0, 0).into(), (1000, 760).into()),
        ]
    }

    #[test]
    fn cursor_pan_on_the_right_edges_last_pixel_is_speed_max() {
        for usable in usable_areas() {
            let x = usable.loc.x + usable.size.w - 1;
            let y = usable.loc.y + usable.size.h / 2;
            let pos = Point::from((x as f64, y as f64));
            let v = cursor_edge_pan_velocity(pos, output(), usable, ZONE, MIN, MAX).unwrap();
            assert!(
                (v.x - MAX).abs() < 1e-9 && v.y == 0.0,
                "{usable:?}: velocity {v:?}"
            );
        }
    }

    #[test]
    fn cursor_pan_on_the_bottom_edges_last_pixel_is_speed_max() {
        for usable in usable_areas() {
            let x = usable.loc.x + usable.size.w / 2;
            let y = usable.loc.y + usable.size.h - 1;
            let pos = Point::from((x as f64, y as f64));
            let v = cursor_edge_pan_velocity(pos, output(), usable, ZONE, MIN, MAX).unwrap();
            assert!(
                v.x == 0.0 && (v.y - MAX).abs() < 1e-9,
                "{usable:?}: velocity {v:?}"
            );
        }
    }

    #[test]
    fn cursor_pan_with_a_zero_zone_never_pans() {
        // Inside the usable area by the rejection's count, yet 1 px past the
        // last pixel the ramp measures to.
        let v = cursor_edge_pan_velocity(
            Point::from((1000.0, 400.0)),
            output(),
            usable(),
            0.0,
            MIN,
            MAX,
        );
        assert_eq!(v, None);
    }

    /// 1 px past the last pixel the ramp measures to, where a fractional scale
    /// lets the pointer rest: the depth there must not divide by a subnormal
    /// zone into infinity.
    #[test]
    fn cursor_pan_with_a_tiny_zone_past_the_last_pixel_is_speed_max_not_nan() {
        let v = cursor_edge_pan_velocity(
            Point::from((1000.0, 400.0)),
            output(),
            usable(),
            1e-310,
            MIN,
            MAX,
        );
        assert_velocity(v, (MAX, 0.0), "tiny zone");
    }

    /// With no bar the bare cursor is the window drag's curve measured to the
    /// last pixel, even with a `speed_min` above `speed_max`.
    #[test]
    fn cursor_pan_without_a_bar_is_the_drags_curve() {
        let reachable = Rectangle::from_size((999.0, 799.0).into());
        for xi in 0..=100 {
            for yi in 0..80 {
                let pos = Point::from((xi as f64 * 9.99, yi as f64 * 9.99));
                assert_eq!(
                    cursor_edge_pan_velocity(pos, output(), usable(), ZONE, MAX, MIN),
                    edge_pan_velocity(pos, reachable, ZONE, MAX, MIN),
                    "at {pos:?}"
                );
            }
        }
    }

    #[test]
    fn shared_pan_with_a_zero_zone_and_a_position_off_the_area_is_none_not_nan() {
        let area = Rectangle::from_size((1000.0, 800.0).into());
        let v = edge_pan_velocity(Point::from((-5.0, 400.0)), area, 0.0, MIN, MAX);
        assert_eq!(v, None);
    }

    #[test]
    fn shared_pan_with_an_infinite_zone_is_none_not_nan() {
        let area = Rectangle::from_size((1000.0, 800.0).into());
        let v = edge_pan_velocity(Point::from((500.0, 400.0)), area, f64::INFINITY, MIN, MAX);
        assert_eq!(v, None);
    }

    #[test]
    fn cursor_pan_stops_just_past_the_zone() {
        assert_eq!(speed_at(ZONE + 0.01, 400.0), None);
    }

    #[test]
    fn edge_pan_delay_only_covers_shared_vertical_segment() {
        let loc = Point::from((0, 0));
        let size = Size::from((1920, 1080));
        let other_loc = Point::from((1920, 300));
        let other_size = Size::from((1280, 600));

        let edges = |y| {
            DriftWm::shared_edges_at(loc, size, Point::from((1919.0, y)), other_loc, other_size)
        };
        assert_eq!(edges(299.999), 0);
        assert_eq!(edges(300.0), DriftWm::EDGE_RIGHT);
        assert_eq!(edges(899.999), DriftWm::EDGE_RIGHT);
        assert_eq!(edges(900.0), 0);
    }

    #[test]
    fn edge_pan_delay_only_covers_shared_horizontal_segment() {
        let edges = DriftWm::shared_edges_at(
            Point::from((-1000, 200)),
            Size::from((1600, 900)),
            Point::from((750.0, 0.0)),
            Point::from((-500, -700)),
            Size::from((600, 900)),
        );
        assert_eq!(edges, DriftWm::EDGE_TOP);

        let outside = DriftWm::shared_edges_at(
            Point::from((-1000, 200)),
            Size::from((1600, 900)),
            Point::from((1100.0, 0.0)),
            Point::from((-500, -700)),
            Size::from((600, 900)),
        );
        assert_eq!(outside, 0);
    }

    #[test]
    fn edge_pan_delay_ignores_corner_only_contact() {
        let edges = DriftWm::shared_edges_at(
            Point::from((0, 0)),
            Size::from((1000, 1000)),
            Point::from((999.0, 999.0)),
            Point::from((1000, 1000)),
            Size::from((500, 500)),
        );
        assert_eq!(edges, 0);
    }

    #[test]
    fn edge_pan_delay_segment_endpoints_are_half_open() {
        let loc = Point::from((0, 0));
        let size = Size::from((1000, 1000));
        let screen_pos = Point::from((999.0, 500.0));
        let upper = DriftWm::shared_edges_at(
            loc,
            size,
            screen_pos,
            Point::from((1000, 0)),
            Size::from((500, 500)),
        );
        let lower = DriftWm::shared_edges_at(
            loc,
            size,
            screen_pos,
            Point::from((1000, 500)),
            Size::from((500, 500)),
        );
        assert_eq!(upper, 0);
        assert_eq!(lower, DriftWm::EDGE_RIGHT);
    }

    #[test]
    fn edge_pan_delay_geometry_does_not_overflow_extreme_positions() {
        let edges = DriftWm::shared_edges_at(
            Point::from((i32::MAX - 10, i32::MIN)),
            Size::from((100, 100)),
            Point::from((99.0, 50.0)),
            Point::from((i32::MIN, i32::MAX - 10)),
            Size::from((100, 100)),
        );
        assert_eq!(edges, 0);
    }
}
