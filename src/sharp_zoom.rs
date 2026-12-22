//! Sharp zoom-in, the decisions without compositor state: when an output's
//! zoom is at rest, and the scale an output tells a window. While a zoom rests
//! above 100%, apps draw denser, enough for the zoom up to [`SHARP_ZOOM_CAP`];
//! while it moves, nothing is asked of them and the picture is stretched.

use std::time::{Duration, Instant};

use crate::canvas::{NATIVE_ZOOM, NATIVE_ZOOM_NOISE};

/// How long a zoom with no hand on it holds still before it is at rest.
const SHARP_REST_DELAY: Duration = Duration::from_millis(250);

/// How long a zoom with a hand on it holds still before it is at rest:
/// fingers pausing mid-pinch are no rest, and a hand state left set by mistake
/// costs a second, never a zoom stuck stretched.
const SHARP_HELD_DELAY: Duration = Duration::from_secs(1);

/// The zoom up to which a rest makes apps draw denser. Past it the picture is
/// stretched, or not yet where the scale rounds up to a whole number (a 1.25
/// output at 2.0 is told 3, sharp up to 2.4).
pub const SHARP_ZOOM_CAP: f64 = 2.0;

/// The texture side assumed until a backend reports its GPU's.
pub const DEFAULT_TEXTURE_LIMIT: i32 = 8192;

/// A product whole on paper can land a hair above it in floats (1.5 x 4/3);
/// within this it rounds to that whole number, not the next. The finest scale
/// step the fractional-scale protocol carries, 1/120, is far outside it.
const WHOLE_SLACK: f64 = 1e-3;

/// One output's zoom against the rest rule, and the factor its last rest lent.
///
/// The zoom is moving from its first change until it has held still for
/// [`SHARP_REST_DELAY`], or [`SHARP_HELD_DELAY`] with a hand on it, and is not
/// flying; then it is at rest. A flight never rests, but the time since its
/// last change counts, so one that lands that long after it rests at once.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoomRest {
    /// The zoom at the last look.
    seen: f64,
    /// When the zoom last changed, until it rests.
    changed_at: Option<Instant>,
    factor: f64,
}

impl ZoomRest {
    /// At rest at `zoom`, with the factor it lends already set: a new or
    /// restored view is at rest by definition, and windows that kept a sharp
    /// scale across it are not told plain and then sharp again.
    pub fn seeded(zoom: f64) -> Self {
        Self {
            seen: zoom,
            changed_at: None,
            factor: rest_factor(zoom),
        }
    }

    /// The factor the last rest lent: 1 at or below 100%, else the zoom up to
    /// [`SHARP_ZOOM_CAP`]. Kept while the zoom moves.
    pub fn factor(&self) -> f64 {
        self.factor
    }

    /// Whether the zoom is moving. `zoom` is the live one, so a change no look
    /// has seen yet counts: on the frame a zoom starts, membership runs before
    /// the settle.
    pub fn moving(&self, zoom: f64, flying: bool) -> bool {
        flying || zoom != self.seen || self.changed_at.is_some()
    }

    /// One look at `now`: notes a change and, once the zoom is at rest, sets
    /// the factor from it, at every look, so a repeat is harmless. `flying`:
    /// a zoom target differs from the zoom. Returns when the pending rest falls
    /// due, for a timer: an idle output draws no frame to look again.
    pub fn look(
        &mut self,
        zoom: f64,
        flying: bool,
        hand_on: bool,
        now: Instant,
    ) -> Option<Instant> {
        if zoom != self.seen {
            self.seen = zoom;
            self.changed_at = Some(now);
        }
        if flying {
            return None;
        }
        if let Some(changed_at) = self.changed_at {
            let delay = if hand_on {
                SHARP_HELD_DELAY
            } else {
                SHARP_REST_DELAY
            };
            let due = changed_at + delay;
            if now < due {
                return Some(due);
            }
            self.changed_at = None;
        }
        self.factor = rest_factor(zoom);
        None
    }
}

/// The factor a zoom at rest lends: a zoom a float step above 100% is 100%.
fn rest_factor(zoom: f64) -> f64 {
    if zoom <= NATIVE_ZOOM + NATIVE_ZOOM_NOISE {
        1.0
    } else {
        zoom.min(SHARP_ZOOM_CAP)
    }
}

/// The scale an output with output scale `plain`, resting with `factor`,
/// tells the windows it shows most of: `plain` times `factor` rounded up to a
/// whole number when the factor is above 1, else `plain` as it is. A whole
/// scale never gives a buffer a texel wider than its window paints, which a
/// fractional one does at half-pixel sizes.
pub fn sharp_scale(plain: f64, factor: f64) -> f64 {
    if factor <= 1.0 {
        return plain;
    }
    (plain * factor - WHOLE_SLACK).ceil().max(plain)
}

/// The scale an output tells a window, before [`fit_texture`]. At rest, its
/// [`sharp_scale`]. While it moves, nothing rises and nothing drops: the
/// window keeps `held`, the sharp scale it already holds, unless that is below
/// `plain`, and is told `plain` otherwise.
pub fn wanted_scale(plain: f64, factor: f64, moving: bool, held: Option<f64>) -> f64 {
    if moving {
        held.filter(|&held| held >= plain).unwrap_or(plain)
    } else {
        sharp_scale(plain, factor)
    }
}

/// `scale` lowered to the largest whole number at which a window `side`
/// logical px long fits a texture `limit` texels wide, never below `plain`.
/// Past the limit an shm upload fails and samples black, and a GPU buffer
/// fails to import.
pub fn fit_texture(scale: f64, plain: f64, side: i32, limit: i32) -> f64 {
    let fits = (f64::from(limit) / f64::from(side)).floor();
    scale.min(fits).max(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn at(t0: Instant, ms: u32) -> Instant {
        t0 + MS * ms
    }

    #[test]
    fn a_seeded_zoom_is_at_rest_and_lends_its_factor_at_once() {
        let rest = ZoomRest::seeded(1.5);
        assert!(!rest.moving(1.5, false));
        assert_eq!(rest.factor(), 1.5);
    }

    #[test]
    fn the_factor_is_one_at_or_below_100_percent_and_the_zoom_up_to_the_cap_above() {
        let cases = [
            (0.4, 1.0),
            (1.0, 1.0),
            (1.0 + NATIVE_ZOOM_NOISE, 1.0),
            (1.1, 1.1),
            (2.0, 2.0),
            (3.0, 2.0),
        ];
        for (zoom, factor) in cases {
            assert_eq!(ZoomRest::seeded(zoom).factor(), factor, "at zoom {zoom}");
        }
    }

    #[test]
    fn a_change_is_moving_until_it_has_held_still_for_the_rest_delay() {
        let t0 = Instant::now();
        let mut rest = ZoomRest::seeded(1.0);

        assert_eq!(rest.look(1.5, false, false, t0), Some(at(t0, 250)));
        assert!(rest.moving(1.5, false));
        assert_eq!(rest.look(1.5, false, false, at(t0, 249)), Some(at(t0, 250)));
        assert_eq!(rest.factor(), 1.0, "the factor waits for the rest");

        assert_eq!(rest.look(1.5, false, false, at(t0, 250)), None);
        assert!(!rest.moving(1.5, false));
        assert_eq!(rest.factor(), 1.5);
    }

    #[test]
    fn with_a_hand_on_only_a_second_of_stillness_is_a_rest() {
        let t0 = Instant::now();
        let mut rest = ZoomRest::seeded(1.0);

        assert_eq!(rest.look(1.5, false, true, t0), Some(at(t0, 1000)));
        assert_eq!(rest.look(1.5, false, true, at(t0, 300)), Some(at(t0, 1000)));
        assert_eq!(rest.factor(), 1.0);

        assert_eq!(rest.look(1.5, false, true, at(t0, 1000)), None);
        assert_eq!(rest.factor(), 1.5);
    }

    #[test]
    fn a_hand_lifting_brings_the_rest_forward_to_the_rest_delay() {
        let t0 = Instant::now();
        let mut rest = ZoomRest::seeded(1.0);
        assert_eq!(rest.look(1.5, false, true, t0), Some(at(t0, 1000)));

        assert_eq!(rest.look(1.5, false, false, at(t0, 100)), Some(at(t0, 250)));
    }

    #[test]
    fn every_change_restarts_the_wait() {
        let t0 = Instant::now();
        let mut rest = ZoomRest::seeded(1.0);
        rest.look(1.5, false, false, t0);

        assert_eq!(rest.look(1.7, false, false, at(t0, 200)), Some(at(t0, 450)));
        assert_eq!(rest.look(1.7, false, false, at(t0, 300)), Some(at(t0, 450)));
        assert_eq!(rest.factor(), 1.0);
    }

    #[test]
    fn a_flight_never_rests_however_long_it_lasts() {
        let t0 = Instant::now();
        let mut rest = ZoomRest::seeded(1.0);

        assert_eq!(rest.look(1.5, true, false, t0), None);
        assert_eq!(rest.look(1.5, true, false, at(t0, 3_600_000)), None);
        assert!(rest.moving(1.5, true));
        assert_eq!(rest.factor(), 1.0);
    }

    #[test]
    fn a_flight_that_landed_long_after_its_last_change_rests_at_once() {
        let t0 = Instant::now();
        let mut rest = ZoomRest::seeded(1.0);
        rest.look(1.5, true, false, t0);

        assert_eq!(rest.look(1.5, false, false, at(t0, 10_000)), None);
        assert_eq!(rest.factor(), 1.5);
    }

    #[test]
    fn a_flight_is_moving_before_its_zoom_has_changed() {
        let rest = ZoomRest::seeded(1.0);
        assert!(rest.moving(1.0, true));
    }

    #[test]
    fn a_change_no_look_has_seen_is_moving_already() {
        let rest = ZoomRest::seeded(1.0);
        assert!(rest.moving(1.5, false));
    }

    #[test]
    fn the_factor_keeps_its_last_value_while_the_zoom_moves_back_to_100_percent() {
        let t0 = Instant::now();
        let mut rest = ZoomRest::seeded(2.0);

        rest.look(1.0, false, false, t0);
        assert_eq!(rest.factor(), 2.0);
        rest.look(1.0, false, false, at(t0, 250));
        assert_eq!(rest.factor(), 1.0);
    }

    #[test]
    fn a_look_at_rest_with_no_change_keeps_the_rest() {
        let t0 = Instant::now();
        let mut rest = ZoomRest::seeded(1.5);

        assert_eq!(rest.look(1.5, false, true, t0), None);
        assert!(!rest.moving(1.5, false));
        assert_eq!(rest.factor(), 1.5);
    }

    #[test]
    fn on_a_scale_one_output_every_sharp_rest_up_to_200_percent_is_two() {
        for factor in [1.1, 1.5, 2.0] {
            assert_eq!(sharp_scale(1.0, factor), 2.0, "factor {factor}");
        }
        assert_eq!(sharp_scale(1.0, 1.0), 1.0);
    }

    #[test]
    fn on_a_scale_two_output_a_sharp_rest_is_three_up_to_150_percent_and_four_above() {
        assert_eq!(sharp_scale(2.0, 1.3), 3.0);
        assert_eq!(sharp_scale(2.0, 1.5), 3.0);
        assert_eq!(sharp_scale(2.0, 1.51), 4.0);
        assert_eq!(sharp_scale(2.0, 2.0), 4.0);
    }

    #[test]
    fn a_fractional_output_scale_is_told_as_it_is_at_factor_one() {
        assert_eq!(sharp_scale(1.2, 1.0), 1.2);
    }

    #[test]
    fn a_product_whole_on_paper_does_not_step_up_through_float_noise() {
        // A float step above 4/3.
        let factor = 1.333_333_333_333_333_7;
        assert!(1.5 * factor > 2.0, "test setup bug: no float noise");
        assert_eq!(sharp_scale(1.5, factor), 2.0);
    }

    #[test]
    fn at_rest_the_wanted_scale_is_the_sharp_one_whatever_is_held() {
        assert_eq!(wanted_scale(1.0, 1.5, false, None), 2.0);
        assert_eq!(wanted_scale(2.0, 1.0, false, Some(4.0)), 2.0);
    }

    #[test]
    fn while_moving_a_window_keeps_what_it_holds_and_a_newcomer_stays_plain() {
        assert_eq!(wanted_scale(1.0, 2.0, true, Some(2.0)), 2.0);
        assert_eq!(wanted_scale(1.0, 1.0, true, Some(2.0)), 2.0);
        assert_eq!(wanted_scale(1.0, 2.0, true, None), 1.0);
    }

    #[test]
    fn while_moving_a_held_scale_below_plain_gives_way_to_plain() {
        assert_eq!(wanted_scale(3.0, 1.5, true, Some(2.0)), 3.0);
    }

    #[test]
    fn the_texture_guard_lowers_in_whole_steps_and_never_below_plain() {
        assert_eq!(fit_texture(4.0, 1.0, 3000, 8192), 2.0);
        assert_eq!(fit_texture(2.0, 1.0, 4096, 8192), 2.0);
        assert_eq!(fit_texture(2.0, 1.0, 4097, 8192), 1.0);
        assert_eq!(fit_texture(3.0, 1.5, 6000, 8192), 1.5);
        assert_eq!(fit_texture(2.0, 1.0, 9000, 8192), 1.0);
    }

    #[test]
    fn the_texture_guard_leaves_a_window_without_a_buffer_alone() {
        assert_eq!(fit_texture(2.0, 1.0, 0, 8192), 2.0);
    }

    mod properties {
        use proptest::prelude::*;

        use super::*;

        /// An output scale the protocol can carry, 1 to 5 in steps of 1/120.
        fn output_scale() -> impl Strategy<Value = f64> {
            (120..=600u32).prop_map(|n| f64::from(n) / 120.0)
        }

        /// One look of a zoom: its value, a flight, a hand, and ms since the last.
        /// Few distinct zooms, so a zoom often holds still across looks.
        fn looks() -> impl Strategy<Value = Vec<(f64, bool, bool, u64)>> {
            let zoom = prop::sample::select(vec![0.5, 1.0, 1.5, 2.0, 3.0]);
            prop::collection::vec((zoom, any::<bool>(), any::<bool>(), 0..600u64), 1..30)
        }

        proptest! {
            #[test]
            fn a_sharp_scale_above_100_percent_is_whole_and_at_least_plain(
                plain in output_scale(),
                factor in 1.000_001..=2.0f64,
            ) {
                let scale = sharp_scale(plain, factor);
                prop_assert_eq!(scale, scale.round());
                prop_assert!(scale >= plain);
            }

            #[test]
            fn a_sharp_scale_is_never_above_twice_plain_rounded_up(
                plain in output_scale(),
                factor in 1.000_001..=2.0f64,
            ) {
                prop_assert!(sharp_scale(plain, factor) <= (plain * 2.0).ceil());
            }

            #[test]
            fn at_or_below_100_percent_the_scale_is_plain(
                plain in output_scale(),
                factor in 0.1..=1.0f64,
            ) {
                prop_assert_eq!(sharp_scale(plain, factor), plain);
            }

            #[test]
            fn the_texture_guard_fits_the_limit_whenever_plain_fits_and_never_goes_below_plain(
                plain in output_scale(),
                extra in 0.0..4.0f64,
                side in 1..20_000i32,
                limit in 1..20_000i32,
            ) {
                let scale = fit_texture(plain + extra, plain, side, limit);
                prop_assert!(scale >= plain);
                if plain * f64::from(side) <= f64::from(limit) {
                    prop_assert!(scale * f64::from(side) <= f64::from(limit));
                }
            }

            #[test]
            fn the_texture_guard_never_raises_the_scale_it_is_given(
                plain in output_scale(),
                extra in 0.0..4.0f64,
                side in 1..20_000i32,
                limit in 1..20_000i32,
            ) {
                prop_assert!(fit_texture(plain + extra, plain, side, limit) <= plain + extra);
            }

            #[test]
            fn while_moving_the_wanted_scale_is_never_below_plain_nor_above_what_is_held(
                plain in output_scale(),
                factor in 1.0..=2.0f64,
                held in prop::option::of(1.0..10.0f64),
            ) {
                let wanted = wanted_scale(plain, factor, true, held);
                prop_assert!(wanted >= plain);
                prop_assert!(wanted <= plain.max(held.unwrap_or(0.0)));
            }

            #[test]
            fn a_zoom_that_never_rises_above_100_percent_lends_no_factor(
                steps in looks().prop_map(|v| v.into_iter()
                    .map(|(zoom, flying, hand, dt)| (zoom.min(1.0), flying, hand, dt))
                    .collect::<Vec<_>>()),
            ) {
                let t0 = Instant::now();
                let mut rest = ZoomRest::seeded(1.0);
                let mut now = t0;
                for (zoom, flying, hand, dt) in steps {
                    now += Duration::from_millis(dt);
                    rest.look(zoom, flying, hand, now);
                    prop_assert_eq!(rest.factor(), 1.0);
                }
            }

            #[test]
            fn a_zoom_never_rests_at_a_look_while_it_flies(steps in looks()) {
                let t0 = Instant::now();
                let mut rest = ZoomRest::seeded(1.0);
                let mut now = t0;
                for (zoom, flying, hand, dt) in steps {
                    now += Duration::from_millis(dt);
                    let before = rest.factor();
                    rest.look(zoom, flying, hand, now);
                    if flying {
                        prop_assert!(rest.moving(zoom, true));
                        prop_assert_eq!(rest.factor(), before);
                    }
                }
            }

            #[test]
            fn a_factor_is_one_or_a_zoom_between_100_percent_and_the_cap(steps in looks()) {
                let mut rest = ZoomRest::seeded(1.0);
                let mut now = Instant::now();
                for (zoom, flying, hand, dt) in steps {
                    now += Duration::from_millis(dt);
                    rest.look(zoom, flying, hand, now);
                    let factor = rest.factor();
                    prop_assert!(factor == 1.0 || (1.0..=SHARP_ZOOM_CAP).contains(&factor));
                }
            }
        }
    }
}
