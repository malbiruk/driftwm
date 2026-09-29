//! The line along the border of a canvas with a size, and the black void
//! beyond it.

use smithay::backend::renderer::Color32F;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::{Id, Kind};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::output::Output;
use smithay::utils::{Logical, Physical, Point, Rectangle, Size};

use driftwm::canvas::CanvasBounds;
use driftwm::config::OutputOutlineSettings;

use super::OutputRenderElements;
use super::renderer::DriftRenderer;

/// The line's strips, then the void's rects, each as top, bottom, left, right:
/// the order of [`edge_rects`] and of the ids.
const PIECES: usize = 8;

/// The line elements and the void elements for `output`, drawn from the frame's
/// `camera` and `zoom`. Both empty while the canvas has no rect.
pub(super) fn build_canvas_edge_elements<R: DriftRenderer>(
    state: &mut crate::state::DriftWm,
    output: &Output,
    camera: Point<f64, Logical>,
    zoom: f64,
) -> (Vec<OutputRenderElements<R>>, Vec<OutputRenderElements<R>>) {
    let Some(rect) = state.canvas_bounds() else {
        return (Vec::new(), Vec::new());
    };
    let Some(mode) = output.current_mode() else {
        return (Vec::new(), Vec::new());
    };
    let size = output.current_transform().transform_size(mode.size);
    let scale = output.current_scale().fractional_scale();
    let outline = &state.config.canvas_outline;
    let rects = edge_rects(rect, camera, scale, zoom, size, outline.thickness);
    let line_color = premultiplied(outline);
    let void = state.config.canvas_void;
    let ids = edge_ids(&mut state.render.canvas_edge_ids, rect);

    let element = |i: usize, color: Color32F| {
        rects[i].map(|geometry| {
            OutputRenderElements::Solid(SolidColorRenderElement::new(
                ids[i].clone(),
                geometry,
                CommitCounter::default(),
                color,
                Kind::Unspecified,
            ))
        })
    };
    let line = if outline.opacity > 0.0 {
        (0..4).filter_map(|i| element(i, line_color)).collect()
    } else {
        Vec::new()
    };
    let void = if void {
        (4..PIECES)
            .filter_map(|i| element(i, Color32F::BLACK))
            .collect()
    } else {
        Vec::new()
    };
    (line, void)
}

/// The void for one tile of a canvas screenshot: the tile's top-left is canvas
/// point `camera`, at `dpi` px per canvas unit, `size` px large. The line is a
/// guide on screen and stays out. Each edge comes off the tile's own camera
/// through the expression a window's edge goes through: past the first tile
/// that camera is inexact, and a half pixel rounds the way it rounds for a
/// window flush with the edge. Empty with no canvas rect or with `void = false`.
pub(super) fn capture_void_elements(
    state: &crate::state::DriftWm,
    camera: Point<f64, Logical>,
    dpi: f64,
    size: Size<i32, Physical>,
) -> Vec<OutputRenderElements> {
    let Some(rect) = state.canvas_bounds().filter(|_| state.config.canvas_void) else {
        return Vec::new();
    };
    let edge = |x: f64, origin: f64| ((x - origin) * dpi).round();
    let edges = [
        edge(rect.left, camera.x),
        edge(rect.top, camera.y),
        edge(rect.right, camera.x),
        edge(rect.bottom, camera.y),
    ];
    pieces(edges, size, None)[4..]
        .iter()
        .flatten()
        .map(|&geometry| {
            OutputRenderElements::Solid(SolidColorRenderElement::new(
                Id::new(),
                geometry,
                CommitCounter::default(),
                Color32F::BLACK,
                Kind::Unspecified,
            ))
        })
        .collect()
}

/// The ids for `rect`, minted afresh whenever the rect differs from the one they
/// were minted for. The damage tracker compares an element's geometry and alpha
/// but not its colour, and the blur's backdrop fingerprints compare background
/// ids but not where they draw: a kept id would leave a recoloured line, or frost
/// over a border that moved under a still camera, as it was.
fn edge_ids(slot: &mut Option<(CanvasBounds, [Id; PIECES])>, rect: CanvasBounds) -> &[Id; PIECES] {
    if slot
        .as_ref()
        .is_none_or(|(minted_for, _)| *minted_for != rect)
    {
        *slot = Some((rect, std::array::from_fn(|_| Id::new())));
    }
    &slot.as_ref().expect("filled above").1
}

/// `smithay` draws a solid colour as given, blended as premultiplied.
fn premultiplied(outline: &OutputOutlineSettings) -> Color32F {
    let [r, g, b, a] = outline.color.map(|c| f32::from(c) / 255.0);
    let alpha = a * outline.opacity as f32;
    Color32F::new(r * alpha, g * alpha, b * alpha, alpha)
}

/// Where the line's strips and the void's rects land on an output `size` device
/// px large, in the order of [`PIECES`]. The line lies outside the rect,
/// `thickness` times the scale thick, rounded and at least 1 px; none of its
/// strips overlaps another, so a translucent corner blends once. The void is
/// the output minus the rect. `None` for a piece that is empty once cut to the
/// output, and for every strip of the line at thickness 0.
///
/// A canvas coordinate lands where a window's left or top edge at it would.
/// Everything stays f64 until cut to the output, so edges far off it, and a
/// thickness of `i32::MAX` at a scale above 1, never narrow out of range.
fn edge_rects(
    rect: CanvasBounds,
    camera: Point<f64, Logical>,
    scale: f64,
    zoom: f64,
    size: Size<i32, Physical>,
    thickness: i32,
) -> [Option<Rectangle<i32, Physical>>; PIECES] {
    let device_px = |x: f64, camera: f64| {
        let exact = (x - camera) * scale;
        let placed = exact.round();
        let offset = if zoom > 1.0 {
            ((exact - placed) * zoom).round()
        } else {
            0.0
        };
        (placed * zoom).round() + offset
    };
    let t = (thickness > 0).then(|| (f64::from(thickness) * scale).round().max(1.0));
    pieces(
        [
            device_px(rect.left, camera.x),
            device_px(rect.top, camera.y),
            device_px(rect.right, camera.x),
            device_px(rect.bottom, camera.y),
        ],
        size,
        t,
    )
}

/// The line's strips, `t` px thick, and the void's rects round a rect whose
/// device edges are `[left, top, right, bottom]`, each cut to an output `size`
/// device px large, in the order of [`PIECES`]. The edges narrow only once cut.
fn pieces(
    [left, top, right, bottom]: [f64; 4],
    size: Size<i32, Physical>,
    t: Option<f64>,
) -> [Option<Rectangle<i32, Physical>>; PIECES] {
    let (w, h) = (f64::from(size.w), f64::from(size.h));
    let cut = |x0: f64, x1: f64, y0: f64, y1: f64| {
        let (x0, x1, y0, y1) = (x0.max(0.0), x1.min(w), y0.max(0.0), y1.min(h));
        (x0 < x1 && y0 < y1).then(|| {
            Rectangle::new(
                Point::from((x0 as i32, y0 as i32)),
                Size::from(((x1 - x0) as i32, (y1 - y0) as i32)),
            )
        })
    };
    [
        t.and_then(|t| cut(left - t, right + t, top - t, top)),
        t.and_then(|t| cut(left - t, right + t, bottom, bottom + t)),
        t.and_then(|t| cut(left - t, left, top, bottom)),
        t.and_then(|t| cut(right, right + t, top, bottom)),
        cut(0.0, w, 0.0, top),
        cut(0.0, w, bottom, h),
        cut(0.0, left, top, bottom),
        cut(right, w, top, bottom),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    type Px = Option<Rectangle<i32, Physical>>;

    fn px(x: i32, y: i32, w: i32, h: i32) -> Px {
        Some(Rectangle::new((x, y).into(), (w, h).into()))
    }

    /// A rect whose four edges sit at four different distances from the view.
    const RECT: CanvasBounds = CanvasBounds {
        left: -200.0,
        top: -100.0,
        right: 250.0,
        bottom: 130.0,
    };
    const OUTPUT: (i32, i32) = (800, 600);

    fn rects_at(camera: (f64, f64), scale: f64, zoom: f64, thickness: i32) -> [Px; PIECES] {
        edge_rects(
            RECT,
            Point::from(camera),
            scale,
            zoom,
            OUTPUT.into(),
            thickness,
        )
    }

    #[test]
    fn at_full_zoom_each_edge_lands_where_its_canvas_coordinate_does() {
        // L 200, R 650, T 200, B 430.
        let rects = rects_at((-400.0, -300.0), 1.0, 1.0, 1);
        assert_eq!(
            rects,
            [
                px(199, 199, 452, 1),
                px(199, 430, 452, 1),
                px(199, 200, 1, 230),
                px(650, 200, 1, 230),
                px(0, 0, 800, 200),
                px(0, 430, 800, 170),
                px(0, 200, 200, 230),
                px(650, 200, 150, 230),
            ]
        );
    }

    #[test]
    fn the_line_is_thickness_times_scale_rounded_and_never_thinner_than_one_px() {
        for (thickness, scale, t) in [
            (1, 1.0, 1),
            (1, 1.5, 2),
            (2, 1.5, 3),
            (1, 1.25, 1),
            (1, 0.4, 1),
        ] {
            let rects = rects_at((-400.0, -300.0), scale, 1.0, thickness);
            let top = rects[0].expect("the top strip shows");
            let left = rects[2].expect("the left strip shows");
            assert_eq!(
                (top.size.h, left.size.w),
                (t, t),
                "thickness {thickness} at scale {scale}"
            );
        }
    }

    #[test]
    fn at_thickness_zero_there_is_no_line_and_the_void_is_unchanged() {
        let rects = rects_at((-400.0, -300.0), 1.0, 1.0, 0);
        assert_eq!(rects[..4], [None; 4]);
        assert_eq!(rects[4..], rects_at((-400.0, -300.0), 1.0, 1.0, 1)[4..]);
    }

    /// Zoomed out to 0.5 on a 1.5 output: each edge rounds to the pre-zoom
    /// device grid first, then scales.
    #[test]
    fn zoomed_out_each_edge_rounds_on_the_device_grid_then_scales() {
        // (X - c) * 1.5: left 300.75 -> 301 -> 150.5 -> 151; right 975.75 ->
        // 976 -> 488; top 450.15 -> 450 -> 225; bottom 795.15 -> 795 -> 397.5
        // -> 398.
        let rects = rects_at((-400.5, -400.1), 1.5, 0.5, 1);
        let (l, r, t, b) = (151, 488, 225, 398);
        assert_eq!(rects[2], px(l - 2, t, 2, b - t), "left strip");
        assert_eq!(rects[3], px(r, t, 2, b - t), "right strip");
        assert_eq!(rects[0], px(l - 2, t - 2, r - l + 4, 2), "top strip");
        assert_eq!(rects[1], px(l - 2, b, r - l + 4, 2), "bottom strip");
    }

    /// Magnified, the pre-zoom grid alone would move an edge in steps of the
    /// zoom while the camera moves smoothly; a window carries the remainder,
    /// and so does the edge.
    #[test]
    fn magnified_each_edge_carries_the_remainder_a_window_carries() {
        // At zoom 2, scale 1: left -200 - -400.3 = 200.3 -> 200 -> 400, plus
        // round(0.3 * 2) = 1; right 650.3 -> 650 -> 1300 + 1, off the output;
        // top -100 - -300.4 = 200.4 -> 400 + round(0.8) = 401; bottom 430.4 ->
        // 860 + 1, off the output.
        let rects = rects_at((-400.3, -300.4), 1.0, 2.0, 1);
        assert_eq!(rects[2], px(400, 401, 1, 199), "left strip");
        assert_eq!(rects[0], px(400, 400, 400, 1), "top strip");
        assert_eq!(rects[1], None, "bottom strip off the output");
        assert_eq!(rects[3], None, "right strip off the output");
        assert_eq!(rects[6], px(0, 401, 401, 199), "void left");
    }

    /// At exactly zoom 1 the remainder of a tie would round to a whole px: the
    /// remainder is a magnified view's only.
    #[test]
    fn at_full_zoom_a_half_px_camera_carries_no_remainder() {
        // 200.5 rounds to 201; its remainder of -0.5 would take it back to 200.
        let rects = rects_at((-400.5, -300.0), 1.0, 1.0, 1);
        assert_eq!(rects[6], px(0, 200, 201, 230), "void left");
        assert_eq!(rects[3], px(651, 200, 1, 230), "right strip");
    }

    fn area(r: &Rectangle<i32, Physical>) -> i64 {
        i64::from(r.size.w) * i64::from(r.size.h)
    }

    #[test]
    fn a_view_inside_the_rect_draws_nothing_and_one_outside_it_is_all_void() {
        let inside = edge_rects(
            RECT,
            Point::from((-150.0, -80.0)),
            1.0,
            0.25,
            Size::new(80, 50),
            1,
        );
        assert_eq!(inside, [None; PIECES]);

        for camera in [(1000.0, 0.0), (-2000.0, 0.0), (0.0, 1000.0), (0.0, -2000.0)] {
            let rects = rects_at(camera, 1.0, 1.0, 1);
            assert_eq!(rects[..4], [None; 4], "camera {camera:?}: no line");
            assert_eq!(
                rects[4..].iter().flatten().map(area).sum::<i64>(),
                area(&Rectangle::from_size(OUTPUT.into())),
                "camera {camera:?}: the void covers the output"
            );
        }
    }

    /// At the edge of a rect of 9e15 the edge lands exactly: an f64 holds
    /// every whole coordinate there, and the far edges never narrow.
    #[test]
    fn at_the_edge_of_a_rect_of_9e15_the_edge_lands_where_it_would_near_the_origin() {
        let huge = CanvasBounds::fixed(9e15, 9e15);
        let far = edge_rects(
            huge,
            Point::from((huge.right - 300.0, huge.top - 200.0)),
            1.0,
            1.0,
            OUTPUT.into(),
            1,
        );
        let near = edge_rects(
            CanvasBounds {
                left: -1e4,
                top: 0.0,
                right: 0.0,
                bottom: 1e4,
            },
            Point::from((-300.0, -200.0)),
            1.0,
            1.0,
            OUTPUT.into(),
            1,
        );
        assert_eq!(far, near);
        assert_eq!(far[3], px(300, 200, 1, 400), "right strip");
    }

    #[test]
    fn a_thickness_past_the_output_fills_it_without_overflow() {
        // At scale 2 the top edge is at 400.
        let rects = rects_at((-400.0, -300.0), 2.0, 1.0, i32::MAX);
        assert_eq!(rects[0], px(0, 0, 800, 400), "top strip");
    }

    /// Over many views: the line's strips are pairwise disjoint and so are the
    /// void's, and the line lies wholly in the void, outside the rect.
    #[test]
    fn the_pieces_never_overlap_and_the_line_lies_outside_the_rect() {
        let mut strips_seen = 0;
        for camera in [
            (-400.0, -300.0),
            (-650.3, -90.7),
            (90.2, 70.6),
            (-123.5, -456.5),
        ] {
            for scale in [1.0, 1.5, 2.0] {
                for zoom in [0.25, 0.5, 1.0, 1.7, 3.0] {
                    let what = format!("{camera:?} scale {scale} zoom {zoom}");
                    let rects = rects_at(camera, scale, zoom, 3);
                    let line: Vec<_> = rects[..4].iter().flatten().collect();
                    let void: Vec<_> = rects[4..].iter().flatten().collect();
                    strips_seen += line.len();
                    for group in [&line, &void] {
                        for (i, a) in group.iter().enumerate() {
                            for b in &group[i + 1..] {
                                assert!(!a.overlaps(**b), "{what}: {a:?} overlaps {b:?}");
                            }
                        }
                    }
                    for strip in &line {
                        let in_void: i64 = void
                            .iter()
                            .filter_map(|v| v.intersection(**strip))
                            .map(|r| area(&r))
                            .sum();
                        assert_eq!(in_void, area(strip), "{what}: {strip:?} is in the void");
                    }
                }
            }
        }
        assert!(
            strips_seen > 100,
            "test setup: {strips_seen} strips on screen"
        );
    }
}
