//! Which monitor's view goes to a window that is asked for: the one with the
//! shortest way to show it whole. Pure canvas math; `state/navigation.rs`
//! supplies the views.

use smithay::utils::{Logical, Point, Rectangle, Size};

use crate::canvas::minimal_reveal_camera;
use crate::layout::snap::SnapRect;

/// As a share of the screen, more than rounding makes of a length.
const NOISE: f64 = 1e-6;

/// The view of one monitor, where it is or where its flight lands.
#[derive(Clone, Copy, Debug)]
pub struct View {
    pub camera: Point<f64, Logical>,
    pub zoom: f64,
    pub screen: Size<i32, Logical>,
    /// The screen without panels.
    pub usable: Rectangle<i32, Logical>,
    /// The camera and the zoom it would have once it has gone to the window.
    pub parked: (Point<f64, Logical>, f64),
    /// So far out that a window in it doesn't count as shown.
    pub zoomed_out: bool,
}

impl View {
    /// The least shift that shows `frame` whole, as a share of the screen. A
    /// frame that is too big for it comes after every one that isn't.
    fn way(&self, frame: &SnapRect) -> (bool, f64) {
        let shown = minimal_reveal_camera(frame, self.camera, self.zoom, self.usable, 0.0);
        let room = self.usable.size.to_f64().downscale(self.zoom);
        let share = |x: f64, y: f64| {
            let (w, h) = (f64::from(self.screen.w), f64::from(self.screen.h));
            (x * self.zoom / w).max(y * self.zoom / h)
        };
        let over = share(
            frame.x_high - frame.x_low - room.w,
            frame.y_high - frame.y_low - room.h,
        );
        let shift = share(
            (shown.x - self.camera.x).abs(),
            (shown.y - self.camera.y).abs(),
        );
        (over > NOISE, shift)
    }

    fn shows_a_part(&self, frame: &SnapRect) -> bool {
        seen(self.camera, self.zoom, self.usable).overlaps(frame)
    }

    /// Whether a part of what the view shows is still in it once it has gone
    /// to the window.
    fn in_reach(&self) -> bool {
        let screen = Rectangle::from_size(self.screen);
        let (camera, zoom) = self.parked;
        seen(self.camera, self.zoom, screen).overlaps(&seen(camera, zoom, screen))
    }
}

/// The canvas behind `area` of a screen.
fn seen(camera: Point<f64, Logical>, zoom: f64, area: Rectangle<i32, Logical>) -> SnapRect {
    let area = area.to_f64();
    let x_low = camera.x + area.loc.x / zoom;
    let y_low = camera.y + area.loc.y / zoom;
    SnapRect {
        x_low,
        x_high: x_low + area.size.w / zoom,
        y_low,
        y_high: y_low + area.size.h / zoom,
    }
}

/// The index of the view that goes to the window with the frame `frame`, the
/// first of equally near ones. A view that would have to leave all that it
/// shows stays, and so does one zoomed out while another shows a part of the
/// window. `None` when every view stays.
pub fn nearest_view(frame: &SnapRect, views: &[View]) -> Option<usize> {
    let shown_by = |zoomed_out: bool| {
        let shows = |v: &View| v.zoomed_out == zoomed_out && v.shows_a_part(frame);
        views.iter().any(shows)
    };
    let (shown, shown_tiny) = (shown_by(false), shown_by(true));
    let may_go = |v: &View| {
        if shown {
            !v.zoomed_out && v.in_reach()
        } else if shown_tiny {
            v.zoomed_out && v.shows_a_part(frame)
        } else {
            v.in_reach()
        }
    };
    let mut nearest: Option<(usize, (bool, f64))> = None;
    for (index, view) in views.iter().enumerate().filter(|(_, v)| may_go(v)) {
        let (too_big, shift) = view.way(frame);
        if nearest.is_none_or(|(_, best)| (too_big, shift + NOISE) < best) {
            nearest = Some((index, (too_big, shift)));
        }
    }
    nearest.map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// How far past each side of the usable screen `frame` hangs, in screens:
    /// left, right, top, bottom. Negative is room.
    fn overhang(v: &View, frame: &SnapRect) -> [f64; 4] {
        let on_screen = |canvas: f64, camera: f64| (canvas - camera) * v.zoom;
        let (left, top) = (v.usable.loc.x as f64, v.usable.loc.y as f64);
        let right = left + v.usable.size.w as f64;
        let bottom = top + v.usable.size.h as f64;
        let (w, h) = (v.screen.w as f64, v.screen.h as f64);
        [
            (left - on_screen(frame.x_low, v.camera.x)) / w,
            (on_screen(frame.x_high, v.camera.x) - right) / w,
            (top - on_screen(frame.y_low, v.camera.y)) / h,
            (on_screen(frame.y_high, v.camera.y) - bottom) / h,
        ]
    }

    fn whole(v: &View, frame: &SnapRect) -> bool {
        overhang(v, frame).iter().all(|o| *o <= 0.0)
    }

    /// The way of a view that `frame` fits, or `None`.
    fn way(v: &View, frame: &SnapRect) -> Option<f64> {
        let [left, right, top, bottom] = overhang(v, frame);
        let fits = left + right <= 0.0 && top + bottom <= 0.0;
        fits.then(|| left.max(right).max(top).max(bottom).max(0.0))
    }

    /// The middles of the views before and after are less than half of both
    /// apart.
    fn keeps_a_part(v: &View) -> bool {
        let (camera, zoom) = v.parked;
        let apart = |from: f64, to: f64, screen: i32| {
            let (half, half_after) = (screen as f64 / 2.0 / v.zoom, screen as f64 / 2.0 / zoom);
            ((to + half_after) - (from + half)).abs() < half + half_after
        };
        apart(v.camera.x, camera.x, v.screen.w) && apart(v.camera.y, camera.y, v.screen.h)
    }

    fn part_shown(v: &View, frame: &SnapRect) -> bool {
        let [left, right, top, bottom] = overhang(v, frame);
        let (w, h) = (v.screen.w as f64, v.screen.h as f64);
        let width = (frame.x_high - frame.x_low) * v.zoom / w;
        let height = (frame.y_high - frame.y_low) * v.zoom / h;
        left < width && right < width && top < height && bottom < height
    }

    fn frame() -> impl Strategy<Value = SnapRect> {
        (-3000..3000i32, -3000..3000i32, 1..3000i32, 1..2000i32).prop_map(|(x, y, w, h)| SnapRect {
            x_low: f64::from(x),
            x_high: f64::from(x + w),
            y_low: f64::from(y),
            y_high: f64::from(y + h),
        })
    }

    /// Views as navigation gives them: `parked` centers `frame`, at 100 % or at
    /// the zoom it has. The zooms are powers of two, so that every length is
    /// exact.
    fn views(frame: SnapRect) -> impl Strategy<Value = Vec<View>> {
        let view = (
            (-3000..3000i32, -3000..3000i32),
            prop::sample::select(vec![0.125, 0.25, 0.5, 1.0, 2.0]),
            prop::sample::select(vec![(1920, 1080), (1080, 1920), (1280, 720)]),
            (0..100i32, 0..100i32),
            any::<bool>(),
        );
        let view = view.prop_map(move |((x, y), zoom, (w, h), (dock, panel), resets)| {
            let usable = Rectangle::new((dock, panel).into(), (w - dock, h - panel).into());
            let zoom_after = if resets { 1.0 } else { zoom };
            let middle = |low: f64, high: f64, usable_low: i32, usable_span: i32| {
                (low + high) / 2.0
                    - (f64::from(usable_low) + f64::from(usable_span) / 2.0) / zoom_after
            };
            View {
                camera: (f64::from(x), f64::from(y)).into(),
                zoom,
                screen: (w, h).into(),
                usable,
                parked: (
                    Point::from((
                        middle(frame.x_low, frame.x_high, dock, w - dock),
                        middle(frame.y_low, frame.y_high, panel, h - panel),
                    )),
                    zoom_after,
                ),
                zoomed_out: resets && zoom < 0.5,
            }
        });
        prop::collection::vec(view, 1..5)
    }

    fn scene() -> impl Strategy<Value = (SnapRect, Vec<View>)> {
        frame().prop_flat_map(|frame| (Just(frame), views(frame)))
    }

    proptest! {
        #[test]
        fn a_window_whole_in_a_view_moves_none((frame, views) in scene()) {
            let shows_whole = |v: &View| !v.zoomed_out && whole(v, &frame);
            if let Some(first) = views.iter().position(shows_whole) {
                prop_assert_eq!(nearest_view(&frame, &views), Some(first));
            }
        }

        #[test]
        fn the_view_that_goes_may_go_and_none_that_may_is_nearer((frame, views) in scene()) {
            let part = |v: &View| part_shown(v, &frame);
            let may_go: Vec<&View> = if views.iter().any(|v| !v.zoomed_out && part(v)) {
                views.iter().filter(|v| !v.zoomed_out && keeps_a_part(v)).collect()
            } else if views.iter().any(part) {
                views.iter().filter(|v| part(v)).collect()
            } else {
                views.iter().filter(|v| keeps_a_part(v)).collect()
            };
            let Some(goes) = nearest_view(&frame, &views).map(|i| &views[i]) else {
                prop_assert!(may_go.is_empty(), "{may_go:?} may go");
                return Ok(());
            };
            prop_assert!(may_go.iter().any(|v| std::ptr::eq(*v, goes)), "{goes:?} may not go");
            for other in may_go {
                if let Some(other_way) = way(other, &frame) {
                    let nearer = way(goes, &frame).is_none_or(|w| other_way + 2.0 * NOISE < w);
                    prop_assert!(!nearer, "{other:?} is nearer than {goes:?}");
                }
            }
        }

        #[test]
        fn the_same_scene_elsewhere_on_the_canvas_moves_the_same_view(
            (frame, views) in scene(),
            (dx, dy) in (-1_000_000_000..1_000_000_000i32, -1_000_000_000..1_000_000_000i32),
        ) {
            let by = Point::from((f64::from(dx), f64::from(dy)));
            let moved_frame = SnapRect {
                x_low: frame.x_low + by.x,
                x_high: frame.x_high + by.x,
                y_low: frame.y_low + by.y,
                y_high: frame.y_high + by.y,
            };
            let moved_views: Vec<View> = views
                .iter()
                .map(|v| View {
                    camera: v.camera + by,
                    parked: (v.parked.0 + by, v.parked.1),
                    ..*v
                })
                .collect();
            prop_assert_eq!(
                nearest_view(&moved_frame, &moved_views),
                nearest_view(&frame, &views)
            );
        }
    }
}
