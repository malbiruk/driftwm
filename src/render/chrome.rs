//! Which chrome a window's picture actually wears, as opposed to the chrome its
//! config asks for, how far that chrome paints around it, and the pushes for
//! the pieces of it the compositor draws itself: the title bar, the border and
//! the shadow.
//!
//! The live frame, the capture and the screenshot region all resolve a window's
//! chrome through [`WindowChrome`] and then have to gate it identically; keeping
//! the two gates — fullscreen, and how the window's frame covers the output's
//! usable area — in one pure function is what stops them drifting.

use driftwm::canvas::Coverage;
use driftwm::config::{AppliedWindowRule, DecorationConfig, DecorationMode};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size};

use super::shaders::{outer_corner_radius, push_border_element, push_shadow_element};
use super::{
    OutputRenderElements, PixelSnapRescaleElement, TrimmedElement, WindowRenderAnimation,
    WindowTransformElement, painted_size,
};
use crate::decorations::DecorationKey;
use crate::state::RenderCache;

/// The chrome the compositor draws around one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DrawnChrome {
    pub ssd_bar: bool,
    pub border_width: i32,
    pub corner_radius: i32,
    pub shadow: bool,
}

impl DrawnChrome {
    pub(crate) const NONE: Self = Self {
        ssd_bar: false,
        border_width: 0,
        corner_radius: 0,
        shadow: false,
    };

    /// A fullscreen window sheds all of it. One flush with the usable area keeps
    /// its bar and border but draws square and without shadow; one hanging past
    /// that edge loses the border too, which would otherwise be drawn under a
    /// panel or off the output instead of around the window.
    pub(crate) fn drawn(self, is_fullscreen: bool, coverage: Coverage) -> Self {
        if is_fullscreen {
            return Self::NONE;
        }
        match coverage {
            Coverage::None => self,
            Coverage::Exact => Self {
                corner_radius: 0,
                shadow: false,
                ..self
            },
            Coverage::Overhang => Self {
                border_width: 0,
                corner_radius: 0,
                shadow: false,
                ..self
            },
        }
    }

    /// What a rule and `[decorations]` ask for around a window that wears an
    /// SSD bar when `ssd_bar`. `decoration = "none"` vetoes the border, corners
    /// and shadow but not the bar: the decoration map decides that, and a
    /// stand-in always wears one.
    pub(crate) fn for_rule(
        applied: Option<&AppliedWindowRule>,
        config: &DecorationConfig,
        ssd_bar: bool,
    ) -> Self {
        let mode = driftwm::config::effective_decoration_mode(
            applied.and_then(|r| r.decoration.as_ref()),
            &config.default_mode,
        );
        Self {
            ssd_bar,
            border_width: driftwm::config::effective_border_width(applied, mode, config),
            corner_radius: driftwm::config::effective_corner_radius(applied, mode, config),
            shadow: driftwm::config::effective_shadow_enabled(applied, mode, config),
        }
    }

    /// `rect` grown to everything this chrome paints around it: the bar,
    /// `bar_height` tall, above it, the border, and the shadow beyond that.
    pub(crate) fn painted_around(
        self,
        mut rect: Rectangle<i32, Logical>,
        bar_height: i32,
    ) -> Rectangle<i32, Logical> {
        let bar = if self.ssd_bar { bar_height } else { 0 };
        let shadow_pad = if self.shadow {
            DecorationConfig::SHADOW_RADIUS.ceil() as i32
        } else {
            0
        };
        let pad = self.border_width + shadow_pad;
        rect.loc.x -= pad;
        rect.loc.y -= bar + pad;
        rect.size.w += 2 * pad;
        rect.size.h += bar + 2 * pad;
        rect
    }

    /// The per-corner radii, `(top_left, top_right, bottom_right, bottom_left)`,
    /// the content is clipped to its geometry with, or `None` to pass its
    /// surfaces through untouched. Under a bar only the bottom corners round,
    /// and only drawn chrome clips. Without one the clip stays on at radius 0,
    /// so a client's own shadow outside its geometry doesn't double up under
    /// ours — unless the window is bare or fullscreen.
    pub(crate) fn content_clip(self, bare: bool, fullscreen: bool) -> Option<[f32; 4]> {
        let r = self.corner_radius as f32;
        if self.ssd_bar {
            (self.border_width > 0 || r > 0.0).then_some([0.0, 0.0, r, r])
        } else {
            (!bare && !fullscreen).then_some([r; 4])
        }
    }

    pub(super) fn border_and_shadow(self, border_color: [u8; 4], focused: bool) -> BorderAndShadow {
        BorderAndShadow {
            border_width: self.border_width,
            corner_radius: self.corner_radius,
            shadow: self.shadow,
            border_color,
            focused,
        }
    }
}

/// The border and shadow around one frame — a window's, a stand-in's or a
/// layer surface's.
pub(super) struct BorderAndShadow {
    pub border_width: i32,
    pub corner_radius: i32,
    pub shadow: bool,
    pub border_color: [u8; 4],
    pub focused: bool,
}

/// The title-bar band snapped to whole physical pixels: its physical height,
/// and the logical height that maps back onto it. Bar, border and shadow all
/// derive from it — each rounding the raw height on its own would put their
/// shared top edge a pixel apart at fractional scale
/// (`round(t*s) - round(h*s) != round((t-h)*s)`).
pub(super) fn snapped_bar(bar_height: i32, scale: Scale<f64>) -> (f64, f64) {
    let physical = (bar_height as f64 * scale.y).round();
    (physical, physical / scale.y)
}

/// The rect a barred frame's border wraps: content of `size` at `loc`, plus the
/// snapped bar band above it.
pub(super) fn barred_inner(
    loc: Point<f64, Logical>,
    size: Size<i32, Logical>,
    bar_height: i32,
    scale: Scale<f64>,
) -> Rectangle<f64, Logical> {
    let (_, bar) = snapped_bar(bar_height, scale);
    Rectangle::new(
        (loc.x, loc.y - bar).into(),
        (size.w as f64, size.h as f64 + bar).into(),
    )
}

/// Push the border, then the shadow, around `inner` — the content, plus the bar
/// band when there is one. With a border the shadow grades from its outer edge,
/// and its radius follows [`outer_corner_radius`], so a square frame keeps a
/// square shadow. Returns how many shadow elements it pushed, 0 or 1: they come
/// last, and a window's blur counts them as trailing chrome.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_border_and_shadow(
    target: &mut Vec<OutputRenderElements>,
    render: &mut RenderCache,
    key: DecorationKey,
    inner: Rectangle<f64, Logical>,
    chrome: &BorderAndShadow,
    alpha: f64,
    scale: Scale<f64>,
    zoom: f64,
    animation: Option<WindowRenderAnimation>,
) -> usize {
    if chrome.border_width > 0
        && let Some(shader) = render.border_shader.as_ref()
    {
        push_border_element(
            target,
            &mut render.border_cache,
            key.clone(),
            shader,
            inner,
            chrome.corner_radius as f32,
            chrome.border_width,
            chrome.border_color,
            chrome.focused,
            alpha,
            scale,
            zoom,
            animation,
        );
    }
    if !chrome.shadow {
        return 0;
    }
    let Some(shader) = render.shadow_shader.as_ref() else {
        return 0;
    };
    let bw = chrome.border_width as f64;
    let body: Rectangle<f64, Logical> = Rectangle::new(
        (inner.loc.x - bw, inner.loc.y - bw).into(),
        (inner.size.w + 2.0 * bw, inner.size.h + 2.0 * bw).into(),
    );
    push_shadow_element(
        target,
        &mut render.shadow_cache,
        key,
        shader,
        body,
        outer_corner_radius(chrome.corner_radius as f32, chrome.border_width as f32),
        alpha,
        scale,
        zoom,
        animation,
    );
    1
}

/// Push the title bar rasterized in `buffer`, its band ending at the surface
/// origin `loc_phys` and trimmed to `width` — the border's inner width, so it
/// stops where the content does instead of covering the ring's inner stroke.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_title_bar(
    target: &mut Vec<OutputRenderElements>,
    renderer: &mut GlesRenderer,
    buffer: &MemoryRenderBuffer,
    loc_phys: Point<i32, Physical>,
    width: i32,
    bar_height: i32,
    alpha: f64,
    scale: Scale<f64>,
    zoom: f64,
    animation: Option<WindowRenderAnimation>,
) {
    let (bar_h_phys, bar_h_logical) = snapped_bar(bar_height, scale);
    let bar_physical: Point<f64, Physical> =
        Point::from((loc_phys.x as f64, loc_phys.y as f64 - bar_h_phys));
    let bar_dst = Rectangle::new(
        Point::from((loc_phys.x, loc_phys.y - bar_h_phys as i32)),
        painted_size(
            Size::<f64, Logical>::from((width as f64, bar_h_logical)),
            scale,
        ),
    );
    let Ok(bar) = MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        bar_physical,
        buffer,
        (alpha < 1.0).then_some(alpha as f32),
        None,
        None,
        Kind::Unspecified,
    ) else {
        return;
    };
    let bar = PixelSnapRescaleElement::from_element(
        TrimmedElement::from_element(bar, bar_dst),
        Point::<i32, Physical>::from((0, 0)),
        zoom,
    );
    target.push(match animation {
        Some(a) => OutputRenderElements::AnimatedTrimmedDecoration(WindowTransformElement::new(
            bar, a.origin, a.offset, a.scale,
        )),
        None => OutputRenderElements::TrimmedDecoration(bar),
    });
}

/// One client window's chrome for one compose pass: what its rule and
/// `[decorations]` ask for, and what the pass draws of it.
pub(crate) struct WindowChrome {
    pub applied: Option<AppliedWindowRule>,
    pub configured: DrawnChrome,
    /// `configured` gated by fullscreen, and by coverage once [`Self::cover`]
    /// ran.
    pub drawn: DrawnChrome,
    key: DecorationKey,
    bar_height: i32,
    /// `decoration = "none"`: the surfaces pass through without even a clip.
    bare: bool,
    fullscreen: bool,
    border_color: [u8; 4],
    border_color_focused: [u8; 4],
}

impl WindowChrome {
    /// `fullscreen` is the pass's own reading of it: stage membership for a
    /// capture, the chrome ramp for a live frame.
    pub(crate) fn resolve(
        state: &crate::state::DriftWm,
        surface: &WlSurface,
        fullscreen: bool,
    ) -> Self {
        let applied = driftwm::config::applied_rule(surface);
        let config = &state.config.decorations;
        let key = DecorationKey::Surface(surface.id());
        let mode = driftwm::config::effective_decoration_mode(
            applied.as_ref().and_then(|r| r.decoration.as_ref()),
            &config.default_mode,
        );
        let configured = DrawnChrome::for_rule(
            applied.as_ref(),
            config,
            state.decorations.contains_key(&key),
        );
        Self {
            configured,
            drawn: configured.drawn(fullscreen, Coverage::None),
            bare: matches!(mode, DecorationMode::None),
            border_color: driftwm::config::effective_border_color(applied.as_ref(), config),
            border_color_focused: driftwm::config::effective_border_color_focused(
                applied.as_ref(),
                config,
            ),
            applied,
            key,
            bar_height: config.title_bar_height,
            fullscreen,
        }
    }

    /// Re-decide what is drawn against how the window's frame covers its
    /// output's usable area.
    pub(crate) fn cover(&mut self, coverage: Coverage) {
        self.drawn = self.configured.drawn(self.fullscreen, coverage);
    }

    pub(crate) fn key(&self) -> &DecorationKey {
        &self.key
    }

    /// The bar's height while it is drawn, else 0.
    pub(crate) fn bar(&self) -> i32 {
        if self.drawn.ssd_bar {
            self.bar_height
        } else {
            0
        }
    }

    /// `rect` grown to everything the window's chrome paints around it, judged
    /// before coverage: a window covering its output still occupies its whole
    /// frame, so the answer doesn't depend on whether [`Self::cover`] ran.
    pub(crate) fn painted_around(&self, rect: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        self.configured
            .drawn(self.fullscreen, Coverage::None)
            .painted_around(rect, self.bar_height)
    }

    /// See [`DrawnChrome::content_clip`].
    pub(crate) fn content_clip(&self) -> Option<[f32; 4]> {
        self.drawn.content_clip(self.bare, self.fullscreen)
    }

    pub(crate) fn border_color(&self, focused: bool) -> [u8; 4] {
        if focused {
            self.border_color_focused
        } else {
            self.border_color
        }
    }

    /// What this pass draws of the border and shadow; `focused` picks the
    /// border colour.
    pub(super) fn border_and_shadow(&self, focused: bool) -> BorderAndShadow {
        self.drawn
            .border_and_shadow(self.border_color(focused), focused)
    }
}

#[cfg(test)]
mod tests {
    use super::DrawnChrome;
    use driftwm::canvas::Coverage;
    use driftwm::config::{AppliedWindowRule, DecorationConfig, DecorationMode};
    use smithay::utils::Rectangle;

    fn configured() -> DrawnChrome {
        DrawnChrome {
            ssd_bar: true,
            border_width: 5,
            corner_radius: 8,
            shadow: true,
        }
    }

    #[test]
    fn fullscreen_sheds_all_chrome_at_every_coverage() {
        for coverage in [Coverage::None, Coverage::Exact, Coverage::Overhang] {
            assert_eq!(configured().drawn(true, coverage), DrawnChrome::NONE);
        }
    }

    #[test]
    fn an_exact_cover_squares_corners_and_drops_shadow_but_keeps_bar_and_border() {
        let drawn = configured().drawn(false, Coverage::Exact);
        assert_eq!(drawn.corner_radius, 0);
        assert!(!drawn.shadow);
        assert_eq!(drawn.ssd_bar, configured().ssd_bar);
        assert_eq!(drawn.border_width, configured().border_width);
    }

    #[test]
    fn an_overhanging_cover_drops_the_border_too_and_keeps_the_bar() {
        let drawn = configured().drawn(false, Coverage::Overhang);
        assert_eq!(drawn.border_width, 0);
        assert_eq!(drawn.corner_radius, 0);
        assert!(!drawn.shadow);
        assert_eq!(drawn.ssd_bar, configured().ssd_bar);
    }

    #[test]
    fn no_coverage_is_the_identity() {
        assert_eq!(configured().drawn(false, Coverage::None), configured());
    }

    fn decorations() -> DecorationConfig {
        DecorationConfig {
            border_width: 2,
            corner_radius: 6,
            shadow: true,
            ..DecorationConfig::default()
        }
    }

    #[test]
    fn a_rule_overrides_the_decorations_defaults() {
        let rule = AppliedWindowRule {
            border_width: Some(7),
            corner_radius: Some(0),
            shadow: Some(false),
            ..AppliedWindowRule::default()
        };
        assert_eq!(
            DrawnChrome::for_rule(Some(&rule), &decorations(), false),
            DrawnChrome {
                ssd_bar: false,
                border_width: 7,
                corner_radius: 0,
                shadow: false,
            }
        );
        assert_eq!(
            DrawnChrome::for_rule(None, &decorations(), true),
            DrawnChrome {
                ssd_bar: true,
                border_width: 2,
                corner_radius: 6,
                shadow: true,
            }
        );
    }

    #[test]
    fn decoration_none_vetoes_border_corners_and_shadow_but_not_the_bar() {
        let config = DecorationConfig {
            default_mode: DecorationMode::None,
            ..decorations()
        };
        let rule = AppliedWindowRule {
            border_width: Some(7),
            ..AppliedWindowRule::default()
        };
        let bare = DrawnChrome {
            ssd_bar: true,
            ..DrawnChrome::NONE
        };
        assert_eq!(DrawnChrome::for_rule(Some(&rule), &config, true), bare);
        assert_eq!(DrawnChrome::for_rule(None, &config, true), bare);
    }

    #[test]
    fn painted_bounds_take_the_bar_above_and_border_and_shadow_all_round() {
        let rect = Rectangle::new((100, 200).into(), (300, 150).into());
        let shadow = DecorationConfig::SHADOW_RADIUS.ceil() as i32;
        let pad = 5 + shadow;
        assert_eq!(
            configured().painted_around(rect, 25),
            Rectangle::new(
                (100 - pad, 200 - 25 - pad).into(),
                (300 + 2 * pad, 150 + 25 + 2 * pad).into()
            )
        );
        let unbarred = DrawnChrome {
            ssd_bar: false,
            shadow: false,
            ..configured()
        };
        assert_eq!(
            unbarred.painted_around(rect, 25),
            Rectangle::new((95, 195).into(), (310, 160).into())
        );
        assert_eq!(DrawnChrome::NONE.painted_around(rect, 25), rect);
    }

    #[test]
    fn a_bar_clips_only_the_bottom_corners_and_only_under_drawn_chrome() {
        assert_eq!(
            configured().content_clip(false, false),
            Some([0.0, 0.0, 8.0, 8.0])
        );
        let bordered_square = DrawnChrome {
            corner_radius: 0,
            ..configured()
        };
        assert_eq!(bordered_square.content_clip(false, false), Some([0.0; 4]));
        let unchromed = DrawnChrome {
            ssd_bar: true,
            ..DrawnChrome::NONE
        };
        assert_eq!(unchromed.content_clip(false, false), None);
    }

    #[test]
    fn without_a_bar_the_clip_stays_on_unless_bare_or_fullscreen() {
        let csd = DrawnChrome {
            ssd_bar: false,
            ..configured()
        };
        assert_eq!(csd.content_clip(false, false), Some([8.0; 4]));
        assert_eq!(DrawnChrome::NONE.content_clip(false, false), Some([0.0; 4]));
        assert_eq!(DrawnChrome::NONE.content_clip(true, false), None);
        assert_eq!(DrawnChrome::NONE.content_clip(false, true), None);
    }
}
