//! Where a new window opens that would cover another one: the nearest place
//! that is free. Pure frame-space canvas math; `state/placement.rs` supplies
//! the rects.

use super::snap::SnapRect;

/// Places this close to the nearest count as equally near. The ways off a
/// window that a navigation centered differ by its rounding, up to 1 px each.
const TIE: f64 = 2.0;

/// How far from the others a window stands that had to move to a free place:
/// farther than the snap gap, so that it is in no group. A group forgives 1 px,
/// and rounding costs up to one more.
pub fn free_distance(snap_gap: f64) -> f64 {
    (2.0 * snap_gap).max(snap_gap + 3.0)
}

/// `seed`, if a frame of `size` with its top-left there covers no obstacle, else
/// the top-left nearest to it where the frame keeps `gap` to every obstacle. Of
/// equally near ones it is the rightmost, then the lowest.
/// `bounds` are the top-lefts allowed, edges included, `seed` among them; `None`
/// means that nothing in them is free.
pub fn nearest_free_place(
    obstacles: &[SnapRect],
    size: (f64, f64),
    seed: (f64, f64),
    gap: f64,
    bounds: Option<SnapRect>,
) -> Option<(f64, f64)> {
    let at_seed = SnapRect {
        x_low: seed.0,
        x_high: seed.0 + size.0,
        y_low: seed.1,
        y_high: seed.1 + size.1,
    };
    if !obstacles.iter().any(|o| o.overlaps(&at_seed)) {
        return Some(seed);
    }
    // The top-lefts each obstacle rules out. The edges themselves are free.
    let taken: Vec<SnapRect> = obstacles
        .iter()
        .map(|o| SnapRect {
            x_low: o.x_low - size.0 - gap,
            x_high: o.x_high + gap,
            y_low: o.y_low - size.1 - gap,
            y_high: o.y_high + gap,
        })
        .collect();
    let in_column = |t: &SnapRect, x: f64| t.x_low < x && x < t.x_high;
    let in_row = |t: &SnapRect, y: f64| t.y_low < y && y < t.y_high;
    let bounds = bounds.unwrap_or(SnapRect {
        x_low: f64::NEG_INFINITY,
        x_high: f64::INFINITY,
        y_low: f64::NEG_INFINITY,
        y_high: f64::INFINITY,
    });

    // The nearest place is in one of these: from any other column a frame could
    // slide along its row toward the seed.
    let mut columns: Vec<f64> = taken
        .iter()
        .flat_map(|t| [t.x_low, t.x_high])
        .filter(|x| (bounds.x_low..=bounds.x_high).contains(x))
        .chain([seed.0])
        .collect();
    columns.sort_by(|a, b| (a - seed.0).abs().total_cmp(&(b - seed.0).abs()));

    let mut nearest = f64::INFINITY;
    let mut places = Vec::new();
    for x in columns {
        if (x - seed.0).abs() > nearest + TIE {
            break;
        }
        let mut blocks: Vec<&SnapRect> = taken.iter().filter(|&t| in_column(t, x)).collect();
        blocks.sort_by(|a, b| a.y_low.total_cmp(&b.y_low));
        let mut free_from = bounds.y_low;
        let ends = blocks.iter().map(|t| (t.y_low, t.y_high));
        for (low, high) in ends.chain([(bounds.y_high, f64::INFINITY)]) {
            let free_to = low.min(bounds.y_high);
            // Equal where a hole fits the frame exactly.
            if free_from <= free_to {
                let y = seed.1.clamp(free_from, free_to);
                let distance = (x - seed.0).hypot(y - seed.1);
                nearest = nearest.min(distance);
                places.push((distance, x, y));
            }
            free_from = free_from.max(high);
        }
    }

    // A column can be the side of an obstacle in another row. There the frame
    // could still slide toward the seed, so that is no way off by itself.
    let held = |x: f64, y: f64| {
        let side = |t: &SnapRect| if x > seed.0 { t.x_high } else { t.x_low };
        x == seed.0 || taken.iter().any(|t| side(t) == x && in_row(t, y))
    };
    places
        .into_iter()
        .filter(|&(distance, x, y)| distance <= nearest + TIE && held(x, y))
        .map(|(_, x, y)| (x, y))
        .max_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> SnapRect {
        SnapRect {
            x_low: f64::from(x),
            x_high: f64::from(x + w),
            y_low: f64::from(y),
            y_high: f64::from(y + h),
        }
    }

    /// 1 px to the right and down there is another free place, held by both
    /// windows.
    #[test]
    fn a_free_seed_stays() {
        let above_right = rect(110, -309, 300, 300);
        let below_left = rect(-309, 110, 300, 300);
        assert_eq!(
            nearest_free_place(
                &[above_right, below_left],
                (100.0, 100.0),
                (0.0, 0.0),
                10.0,
                None
            ),
            Some((0.0, 0.0))
        );
    }

    #[test]
    fn a_covered_seed_slides_off_the_shorter_way() {
        assert_eq!(
            nearest_free_place(
                &[rect(0, 0, 400, 300)],
                (100.0, 100.0),
                (250.0, 100.0),
                12.0,
                None
            ),
            Some((412.0, 100.0))
        );
    }

    /// Centered on the window, then 1 px off to the left and up.
    #[test]
    fn equal_ways_go_right_then_down() {
        for off in [0.0, -1.0] {
            let seed = (off, off);
            let place = |w, h| {
                let size = (f64::from(w), f64::from(h));
                nearest_free_place(&[rect(0, 0, w, h)], size, seed, 12.0, None)
            };
            assert_eq!(place(300, 300), Some((312.0, off)));
            assert_eq!(place(400, 300), Some((off, 312.0)));
        }
    }

    /// The second window, in another row, ends 1 px farther to the right.
    #[test]
    fn a_place_is_at_the_gap_from_the_window_it_slid_off() {
        assert_eq!(
            nearest_free_place(
                &[rect(0, 0, 300, 300), rect(0, 700, 301, 300)],
                (300.0, 300.0),
                (0.0, 0.0),
                12.0,
                None
            ),
            Some((312.0, 0.0))
        );
    }

    #[test]
    fn a_hole_that_fits_exactly_is_a_place() {
        let above = rect(-1000, -1000, 2000, 1050);
        let below = rect(-1000, 170, 2000, 1000);
        let left = rect(-1000, -1000, 1050, 2000);
        let right = rect(170, -1000, 1000, 2000);
        let place = |obstacles: &[SnapRect]| {
            nearest_free_place(obstacles, (100.0, 100.0), (0.0, 0.0), 10.0, None)
        };
        assert_eq!(place(&[above, below]), Some((0.0, 60.0)));
        assert_eq!(place(&[left, right]), Some((60.0, 0.0)));
    }

    #[test]
    fn a_place_flush_with_the_bounds_is_the_last() {
        let place = |bounds| {
            nearest_free_place(
                &[rect(0, 0, 300, 300)],
                (300.0, 300.0),
                (0.0, 0.0),
                12.0,
                Some(bounds),
            )
        };
        assert_eq!(place(rect(0, 0, 312, 0)), Some((312.0, 0.0)));
        assert_eq!(place(rect(0, 0, 0, 312)), Some((0.0, 312.0)));
        assert_eq!(place(rect(-311, -311, 622, 622)), None);
    }

    #[derive(Clone, Debug)]
    struct Scene {
        obstacles: Vec<SnapRect>,
        size: (f64, f64),
        seed: (f64, f64),
        gap: f64,
        bounds: Option<SnapRect>,
    }

    impl Scene {
        fn place(&self) -> Option<(f64, f64)> {
            nearest_free_place(&self.obstacles, self.size, self.seed, self.gap, self.bounds)
        }

        fn free(&self, (x, y): (f64, f64)) -> bool {
            let gap = if (x, y) == self.seed { 0.0 } else { self.gap };
            let with_gap = SnapRect {
                x_low: x,
                x_high: x + self.size.0,
                y_low: y,
                y_high: y + self.size.1,
            }
            .inset(-gap);
            !self.obstacles.iter().any(|o| o.overlaps(&with_gap))
                && self.bounds.is_none_or(|b| {
                    (b.x_low..=b.x_high).contains(&x) && (b.y_low..=b.y_high).contains(&y)
                })
        }

        fn distance(&self, (x, y): (f64, f64)) -> f64 {
            (x - self.seed.0).hypot(y - self.seed.1)
        }

        /// Every point where the side of a frame meets one of an obstacle or
        /// the bounds, or that shares a coordinate with the seed.
        fn grid(&self) -> Vec<(f64, f64)> {
            let (mut xs, mut ys) = (vec![self.seed.0], vec![self.seed.1]);
            for o in &self.obstacles {
                xs.extend([o.x_low - self.size.0 - self.gap, o.x_high + self.gap]);
                ys.extend([o.y_low - self.size.1 - self.gap, o.y_high + self.gap]);
            }
            if let Some(b) = &self.bounds {
                xs.extend([b.x_low, b.x_high]);
                ys.extend([b.y_low, b.y_high]);
            }
            xs.iter()
                .flat_map(|&x| ys.iter().map(move |&y| (x, y)))
                .collect()
        }

        fn shifted(&self, (dx, dy): (f64, f64)) -> Self {
            let shift = |r: &SnapRect| SnapRect {
                x_low: r.x_low + dx,
                x_high: r.x_high + dx,
                y_low: r.y_low + dy,
                y_high: r.y_high + dy,
            };
            Self {
                obstacles: self.obstacles.iter().map(shift).collect(),
                seed: (self.seed.0 + dx, self.seed.1 + dy),
                bounds: self.bounds.as_ref().map(shift),
                ..self.clone()
            }
        }
    }

    fn scene() -> impl Strategy<Value = Scene> {
        let obstacle = (-400..400i32, -400..400i32, 1..300i32, 1..300i32)
            .prop_map(|(x, y, w, h)| rect(x, y, w, h));
        let seed = (-200..200i32, -200..200i32);
        let reach = || 0..500i32;
        (
            prop::collection::vec(obstacle, 0..12),
            (1..300i32, 1..300i32),
            seed,
            0..30i32,
            prop::option::of((reach(), reach(), reach(), reach())),
        )
            .prop_map(|(obstacles, (w, h), (x, y), gap, reach)| Scene {
                obstacles,
                size: (f64::from(w), f64::from(h)),
                seed: (f64::from(x), f64::from(y)),
                gap: f64::from(gap),
                bounds: reach.map(|(l, t, r, b)| rect(x - l, y - t, l + r, t + b)),
            })
    }

    proptest! {
        #[test]
        fn the_place_is_free_and_none_is_nearer(
            scene in scene(),
            points in prop::collection::vec((-900..900i32, -900..900i32), 20),
        ) {
            let place = scene.place();
            if let Some(place) = place {
                prop_assert!(scene.free(place), "{place:?} is not free");
            }
            let points = points.iter().map(|&(x, y)| (f64::from(x), f64::from(y)));
            for point in scene.grid().into_iter().chain(points).filter(|&p| scene.free(p)) {
                prop_assert!(
                    place.is_some_and(|p| scene.distance(p) <= scene.distance(point) + TIE),
                    "{point:?} is free, got {place:?}"
                );
            }
        }

        #[test]
        fn no_step_from_the_place_toward_the_seed_is_free(scene in scene()) {
            if let Some((x, y)) = scene.place() {
                let (dx, dy) = (scene.seed.0 - x, scene.seed.1 - y);
                prop_assert!(dx == 0.0 || !scene.free((x + dx.signum(), y)), "{:?}", (x, y));
                prop_assert!(dy == 0.0 || !scene.free((x, y + dy.signum())), "{:?}", (x, y));
            }
        }

        /// 1e15 is far out, where the canvas still holds every whole number.
        #[test]
        fn shifting_everything_shifts_the_place(
            scene in scene(),
            (dx, dy) in prop_oneof![(-1000..1000i32, -1000..1000i32).prop_map(|(x, y)| (f64::from(x), f64::from(y))), Just((1e15, -1e15))],
        ) {
            prop_assert_eq!(
                scene.shifted((dx, dy)).place(),
                scene.place().map(|(x, y)| (x + dx, y + dy))
            );
        }
    }
}
