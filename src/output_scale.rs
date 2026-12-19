//! The scale an output takes when its config gives none, from the panel's
//! physical size and the pixel size of the mode it shows.
//!
//! Adapted from niri's `src/utils/scale.rs`, after Mutter's `src/backends/meta-monitor.c` (GPL).

/// Sizes some panels report in place of their size: their aspect ratio.
const ASPECT_RATIO_SIZES: [(i32, i32); 6] = [
    (16, 9),
    (16, 10),
    (160, 90),
    (160, 100),
    (1600, 900),
    (1600, 1000),
];

/// Below this diagonal a panel is a laptop's or a phone's, seen from closer,
/// so it is made denser.
const SMALL_PANEL_INCHES: f64 = 20.0;
const SMALL_PANEL_DPI: f64 = 135.0;
const LARGE_PANEL_DPI: f64 = 110.0;

/// The fewest logical pixels a scale may leave an output with.
const MIN_LOGICAL_AREA: f64 = 800.0 * 480.0;

/// The scale for a panel `size_mm` large showing `resolution` pixels: of the
/// quarter steps from 1 to 4 that leave at least 800x480 logical pixels, the
/// one nearest the scale that brings the panel to its target density. 1 for a
/// panel whose size is unknown or only an aspect ratio. Every result is exact
/// in the steps of the fractional-scale protocol and of `wl_fixed`.
pub fn guess_scale(size_mm: (i32, i32), resolution: (i32, i32)) -> f64 {
    if size_mm.0 <= 0 || size_mm.1 <= 0 || ASPECT_RATIO_SIZES.contains(&size_mm) {
        return 1.0;
    }
    let (w_mm, h_mm) = (f64::from(size_mm.0), f64::from(size_mm.1));
    let (w_px, h_px) = (f64::from(resolution.0), f64::from(resolution.1));

    let diag_in = (w_mm * w_mm + h_mm * h_mm).sqrt() / 25.4;
    let target_dpi = if diag_in < SMALL_PANEL_INCHES {
        SMALL_PANEL_DPI
    } else {
        LARGE_PANEL_DPI
    };
    let dpi = (w_px * w_px + h_px * h_px).sqrt() / diag_in;
    let perfect = dpi / target_dpi;

    // Nearest as a scale, not as the density it gives, which would lean to the
    // larger scale near a step. `min_by` keeps the first of a tie, the smaller.
    (4..=16)
        .map(|quarters| f64::from(quarters) / 4.0)
        .filter(|scale| (w_px / scale).round() * (h_px / scale).round() >= MIN_LOGICAL_AREA)
        .min_by(|a, b| (a - perfect).abs().total_cmp(&(b - perfect).abs()))
        .unwrap_or(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_panels_get_the_scale_their_density_calls_for() {
        let cases = [
            ("13.3in 1080p laptop", (294, 165), (1920, 1080), 1.25),
            ("14in 1200p laptop", (301, 188), (1920, 1200), 1.25),
            ("14in 1800p laptop", (301, 188), (2880, 1800), 1.75),
            ("15.6in 1080p laptop", (344, 194), (1920, 1080), 1.0),
            ("16in 1600p laptop", (344, 215), (2560, 1600), 1.5),
            ("23.8in 1440p monitor", (527, 296), (2560, 1440), 1.0),
            ("24in 1080p monitor", (531, 299), (1920, 1080), 1.0),
            ("27in 1440p monitor", (597, 336), (2560, 1440), 1.0),
            ("27in 4K monitor", (597, 336), (3840, 2160), 1.5),
            ("32in 4K monitor", (708, 398), (3840, 2160), 1.25),
            ("34in ultrawide", (800, 335), (3440, 1440), 1.0),
            ("55in 4K TV", (1210, 680), (3840, 2160), 1.0),
        ];
        for (panel, size_mm, resolution, scale) in cases {
            assert_eq!(guess_scale(size_mm, resolution), scale, "{panel}");
        }
    }

    #[test]
    fn an_unknown_size_gives_1() {
        for size_mm in [(0, 0), (0, 200), (300, 0), (-1, 200)] {
            assert_eq!(guess_scale(size_mm, (3840, 2160)), 1.0, "{size_mm:?}");
        }
    }

    #[test]
    fn a_size_that_is_only_an_aspect_ratio_gives_1() {
        // Each of these would get 2.25 if read as a size.
        let cases = [
            ((16, 9), (1920, 1080)),
            ((16, 10), (1920, 1200)),
            ((160, 90), (1920, 1080)),
            ((160, 100), (1920, 1200)),
            ((1600, 900), (15360, 8640)),
            ((1600, 1000), (15360, 9600)),
        ];
        for (size_mm, resolution) in cases {
            assert_eq!(guess_scale(size_mm, resolution), 1.0, "{size_mm:?}");
        }
    }

    #[test]
    fn a_portrait_panel_gets_the_scale_of_its_landscape_twin() {
        assert_eq!(guess_scale((188, 301), (1800, 2880)), 1.75);
        assert_eq!(
            guess_scale((188, 301), (1800, 2880)),
            guess_scale((301, 188), (2880, 1800))
        );
    }

    #[test]
    fn no_scale_leaves_fewer_than_800x480_logical_pixels() {
        // A phone whose density calls for 2.1: 2 and 1.75 would leave too few.
        assert_eq!(guess_scale((65, 129), (720, 1440)), 1.5);
    }

    #[test]
    fn the_scale_stops_at_4() {
        assert_eq!(guess_scale((100, 60), (7680, 4320)), 4.0);
    }

    #[test]
    fn an_exact_tie_goes_to_the_smaller_scale() {
        // A 100in diagonal at 123.75 dpi: 1.125, halfway between 1 and 1.25.
        assert_eq!(guess_scale((1524, 2032), (7425, 9900)), 1.0);
    }

    #[test]
    fn no_candidate_gives_1() {
        assert_eq!(guess_scale((100, 60), (640, 480)), 1.0);
    }
}
