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

/// The edge-pan curve window drags and the bare cursor share, for a screen
/// position within `zone` px of an edge of `area`. The pan eases in from 0 at
/// the zone's inner boundary to `speed_max` at the edge: each axis pushes away
/// from its edge in proportion to its own depth into the zone, times a speed
/// that rises quadratically from `speed_min` with the nearest edge's depth, and
/// a diagonal is capped at that speed. `None` outside the zone, and for a zone
/// of 0 or less or one that is not finite.
pub(crate) fn edge_pan_velocity(
    screen_pos: Point<f64, Logical>,
    area: Rectangle<f64, Logical>,
    zone: f64,
    speed_min: f64,
    speed_max: f64,
) -> Option<Point<f64, Logical>> {
    // Every depth below divides by the zone: at 0 a position past the edge comes
    // out NaN, and under an infinite zone every position does (inf / inf).
    // Nothing between here and the camera filters a NaN.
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

    // Depth into the zone: 0.0 at boundary, 1.0 at the area's edge
    let t = ((zone - min_dist) / zone).clamp(0.0, 1.0);
    // Quadratic ramp — gentle start, fast finish
    let speed = speed_min + (speed_max - speed_min) * t * t;

    // Direction: push away from the nearest edge(s)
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

    // Keeps a deep corner from exceeding `speed`. Below a depth of ~0.71 on both
    // axes the two pushes stay under the cap, so a corner there still runs up to
    // √2 faster than an edge at the same depth.
    let len = (vx * vx + vy * vy).sqrt();
    if len > speed {
        vx = vx / len * speed;
        vy = vy / len * speed;
    }

    Some(Point::from((vx, vy)))
}

/// Edge-pan velocity for the bare cursor: the window drag's ramp across `zone`
/// px of the *usable* area (output minus layer-shell exclusive zones).
/// Measuring from the usable area rather than the raw output keeps the zone
/// reachable below a bar that reserves an exclusive zone — against the raw
/// output, a bar taller than `zone` swallows that edge's zone entirely and
/// panning toward it becomes impossible. `None` outside the usable area or the
/// zone.
pub(crate) fn cursor_edge_pan_velocity(
    screen_pos: Point<f64, Logical>,
    usable: Rectangle<i32, Logical>,
    zone: f64,
    speed_min: f64,
    speed_max: f64,
) -> Option<Point<f64, Logical>> {
    let usable = usable.to_f64();
    let usable_right = usable.loc.x + usable.size.w;
    let usable_bottom = usable.loc.y + usable.size.h;

    // Outside the usable area (e.g. over a bar's reserved space) the distances
    // go negative, which would read as "even deeper in the zone" and pan.
    if screen_pos.x < usable.loc.x
        || screen_pos.x > usable_right
        || screen_pos.y < usable.loc.y
        || screen_pos.y > usable_bottom
    {
        return None;
    }

    // The pointer stops on the output's last pixel, one short of the far edge,
    // so measure the right and bottom edges to that pixel or a cursor pushed
    // against them never reaches the ramp's top.
    let reachable = Rectangle::new(
        usable.loc,
        Size::from((
            (usable.size.w - 1.0).max(0.0),
            (usable.size.h - 1.0).max(0.0),
        )),
    );
    edge_pan_velocity(screen_pos, reachable, zone, speed_min, speed_max)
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
    /// would otherwise walk the cursor off the parked window. Answered here
    /// rather than at each tick so the two can't disagree. The request stays
    /// armed and resumes once fullscreen exits.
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

    fn usable() -> Rectangle<i32, Logical> {
        Rectangle::new((0, 0).into(), (1000, 800).into())
    }

    fn speed_at(x: f64, y: f64) -> Option<f64> {
        let v = cursor_edge_pan_velocity(Point::from((x, y)), usable(), ZONE, MIN, MAX)?;
        Some(v.x.hypot(v.y))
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

    #[test]
    fn cursor_pan_measures_the_zone_from_a_top_bars_edge() {
        let usable = Rectangle::new((0, 40).into(), (1000, 760).into());
        // 50 px below the usable top: halfway into the zone.
        let v =
            cursor_edge_pan_velocity(Point::from((500.0, 90.0)), usable, ZONE, MIN, MAX).unwrap();
        assert!((v.y + single_edge(0.5)).abs() < 1e-9, "velocity {v:?}");
    }

    #[test]
    fn cursor_pan_measures_the_zone_from_a_left_bars_edge() {
        let usable = Rectangle::new((60, 0).into(), (940, 800).into());
        let v =
            cursor_edge_pan_velocity(Point::from((110.0, 400.0)), usable, ZONE, MIN, MAX).unwrap();
        assert!((v.x + single_edge(0.5)).abs() < 1e-9, "velocity {v:?}");
    }

    #[test]
    fn cursor_over_a_bar_outside_the_usable_area_does_not_pan() {
        let usable = Rectangle::new((0, 40).into(), (1000, 760).into());
        let v = cursor_edge_pan_velocity(Point::from((500.0, 10.0)), usable, ZONE, MIN, MAX);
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
            let v = cursor_edge_pan_velocity(pos, usable, ZONE, MIN, MAX).unwrap();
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
            let v = cursor_edge_pan_velocity(pos, usable, ZONE, MIN, MAX).unwrap();
            assert!(
                v.x == 0.0 && (v.y - MAX).abs() < 1e-9,
                "{usable:?}: velocity {v:?}"
            );
        }
    }

    #[test]
    fn cursor_pan_with_a_zero_zone_never_pans() {
        // Inside the usable area by the rejection's count, yet 1 px past the
        // last pixel the ramp measures to: a negative distance a zero zone would
        // divide into NaN.
        let v = cursor_edge_pan_velocity(Point::from((1000.0, 400.0)), usable(), 0.0, MIN, MAX);
        assert_eq!(v, None);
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
