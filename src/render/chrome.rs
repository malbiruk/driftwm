//! Which chrome a window's picture actually wears, as opposed to the chrome its
//! config asks for; how far it paints around the window; and the pushes for the
//! title bar, border, shadow and a stand-in's body fill.
//!
//! The live frame, the capture and the screenshot region all resolve a window's
//! chrome through [`WindowChrome`] and then have to gate it identically; keeping
//! the two gates — fullscreen, and how the window's frame covers the output's
//! usable area — in one pure function is what stops them drifting.

use driftwm::canvas::Coverage;
use driftwm::config::{AppliedWindowRule, BorderType, DecorationConfig, DecorationMode};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::gles::GlesPixelProgram;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size};

use super::bridge::GlesBridge;
use super::renderer::DriftRenderer;
use super::shaders::{FillCacheEntry, fill_element, push_border_element, push_shadow_element};
use super::{
    OutputRenderElements, PixelSnapRescaleElement, TrimmedElement, WindowRenderAnimation,
    WindowTransformElement, painted_size,
};
use crate::decorations::DecorationKey;
use crate::state::{RenderCache, SuspendedId};

/// The chrome the compositor draws around one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DrawnChrome {
    pub ssd_bar: bool,
    pub border_width: i32,
    pub corner_radius: i32,
    pub shadow: bool,
    pub shadow_offset: [i32; 2],
}

impl DrawnChrome {
    const NONE: Self = Self {
        ssd_bar: false,
        border_width: 0,
        corner_radius: 0,
        shadow: false,
        shadow_offset: [0, 0],
    };

    /// A fullscreen window sheds all of it. One flush with the usable area keeps
    /// its bar and border but draws square and without shadow; one hanging past
    /// that edge loses the border too, which would otherwise be drawn under a
    /// panel or off the output instead of around the window.
    fn drawn(self, is_fullscreen: bool, coverage: Coverage) -> Self {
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

    /// The border, corners and shadow a rule and `[decorations]` ask for.
    /// `decoration = "none"` vetoes those but not `ssd_bar`: the decoration map
    /// decides that, and a stand-in always wears a bar.
    fn for_rule(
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
            shadow_offset: config.shadow_offset,
        }
    }

    /// `rect` grown to everything this chrome paints around it: the bar,
    /// `bar_height` tall, above it, the border, and the shadow beyond that.
    pub(super) fn reach_around(
        self,
        mut rect: Rectangle<f64, Logical>,
        bar_height: i32,
    ) -> Rectangle<f64, Logical> {
        let bar = if self.ssd_bar { bar_height } else { 0 };
        let shadow_pad = if self.shadow {
            DecorationConfig::SHADOW_RADIUS.ceil() as i32
        } else {
            0
        };
        let base_pad = self.border_width + shadow_pad;
        let left_pad = base_pad
            + if self.shadow {
                self.shadow_offset[0].saturating_neg().max(0)
            } else {
                0
            };
        let right_pad = base_pad
            + if self.shadow {
                self.shadow_offset[0].max(0)
            } else {
                0
            };
        let top_pad = base_pad
            + if self.shadow {
                self.shadow_offset[1].saturating_neg().max(0)
            } else {
                0
            };
        let bottom_pad = base_pad
            + if self.shadow {
                self.shadow_offset[1].max(0)
            } else {
                0
            };
        rect.loc.x -= f64::from(left_pad);
        rect.loc.y -= f64::from(bar + top_pad);
        rect.size.w += f64::from(left_pad + right_pad);
        rect.size.h += f64::from(bar + top_pad + bottom_pad);
        rect
    }

    /// The per-corner radii the content is clipped to its geometry with, or
    /// `None` to pass it through. Without a bar the clip stays on at radius 0,
    /// so a client's own shadow past its geometry doesn't double up under ours.
    fn content_clip(self, bare: bool, fullscreen: bool) -> Option<[f32; 4]> {
        let r = self.corner_radius as f32;
        if self.ssd_bar {
            (self.border_width > 0 || r > 0.0).then_some([0.0, 0.0, r, r])
        } else {
            (!bare && !fullscreen).then_some([r; 4])
        }
    }

    fn border_and_shadow(
        self,
        border_color: [u8; 4],
        border_type: BorderType,
        shadow_color: [u8; 4],
        focused: bool,
    ) -> BorderAndShadow {
        BorderAndShadow {
            border_width: self.border_width,
            corner_radius: self.corner_radius,
            border_type,
            shadow: self.shadow,
            border_color,
            shadow_color,
            shadow_offset: self.shadow_offset,
            focused,
        }
    }
}

/// The border and shadow around one frame — a window's, a stand-in's or a
/// layer surface's.
pub(crate) struct BorderAndShadow {
    pub border_width: i32,
    pub corner_radius: i32,
    pub border_type: BorderType,
    pub shadow: bool,
    pub border_color: [u8; 4],
    pub shadow_color: [u8; 4],
    pub shadow_offset: [i32; 2],
    pub focused: bool,
}

/// The title-bar band snapped to whole physical pixels: its physical height,
/// and the logical height that maps back onto it. Bar, border and shadow all
/// derive from it — each rounding the raw height on its own would put their
/// shared top edge a pixel apart at fractional scale
/// (`round(t*s) - round(h*s) != round((t-h)*s)`).
fn snapped_bar(bar_height: i32, scale: Scale<f64>) -> (f64, f64) {
    let physical = (bar_height as f64 * scale.y).round();
    (physical, physical / scale.y)
}

/// The rect a barred frame's border wraps: content of `size` at `loc`, plus the
/// snapped bar band above it. Its top rounds to the content's rounded top less
/// the bar's px, where [`title_bar_dst`] places the bar, so the ring wraps the
/// bar's px and the content's to the row.
pub(super) fn barred_inner(
    loc: Point<f64, Logical>,
    size: Size<i32, Logical>,
    bar_height: i32,
    scale: Scale<f64>,
) -> Rectangle<f64, Logical> {
    let (bar_px, bar) = snapped_bar(bar_height, scale);
    let top_px = (loc.y * scale.y).round() - bar_px;
    // Rounded on its own, the bar's logical top lands a px off wherever
    // `loc.y * scale` sits on a tie. Only then is it replaced: the border and
    // shadow areas round this logical top too, and keep their pixels elsewhere.
    let mut top = loc.y - bar;
    if (top * scale.y).round() != top_px {
        top = top_px / scale.y;
    }
    Rectangle::new(
        (loc.x, top).into(),
        (size.w as f64, size.h as f64 + bar).into(),
    )
}

/// Push the border, then the shadow, around `inner` — the content, plus the bar
/// band when there is one. With a border the shadow grades from its outer edge
/// and corners, so a square frame keeps a square shadow. Returns how many
/// shadow elements it pushed, 0 or 1: they come last, and a window's blur
/// counts them as trailing chrome.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_border_and_shadow<R: DriftRenderer>(
    target: &mut Vec<OutputRenderElements<R>>,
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
            chrome.border_type,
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
    push_shadow_element(
        target,
        &mut render.shadow_cache,
        key,
        shader,
        inner,
        chrome.border_width,
        chrome.corner_radius as f32,
        chrome.shadow_color,
        chrome.shadow_offset,
        alpha,
        scale,
        zoom,
        animation,
    );
    1
}

/// The pre-zoom physical rect the title bar paints: its band ending at the
/// surface origin `loc_phys`, `width` wide.
pub(super) fn title_bar_dst(
    loc_phys: Point<i32, Physical>,
    width: i32,
    bar_height: i32,
    scale: Scale<f64>,
) -> Rectangle<i32, Physical> {
    let (bar_h_phys, bar_h_logical) = snapped_bar(bar_height, scale);
    Rectangle::new(
        Point::from((loc_phys.x, loc_phys.y - bar_h_phys as i32)),
        painted_size(
            Size::<f64, Logical>::from((width as f64, bar_h_logical)),
            scale,
        ),
    )
}

/// Push the title bar rasterized in `buffer`, its band ending at the surface
/// origin `loc_phys` and trimmed to `width` — the border's inner width, so it
/// stops where the content does instead of covering the ring's inner stroke.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_title_bar<R: DriftRenderer>(
    target: &mut Vec<OutputRenderElements<R>>,
    renderer: &mut R,
    buffer: &MemoryRenderBuffer,
    loc_phys: Point<i32, Physical>,
    width: i32,
    bar_height: i32,
    alpha: f64,
    scale: Scale<f64>,
    zoom: f64,
    animation: Option<WindowRenderAnimation>,
) {
    let bar_dst = title_bar_dst(loc_phys, width, bar_height, scale);
    let Ok(bar) = MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        bar_dst.loc.to_f64(),
        buffer,
        (alpha < 1.0).then_some(alpha as f32),
        None,
        None,
        Kind::Unspecified,
    ) else {
        return;
    };
    push_chrome(
        target,
        PixelSnapRescaleElement::from_element(
            TrimmedElement::from_element(bar, bar_dst),
            Point::<i32, Physical>::from((0, 0)),
            zoom,
        ),
        animation,
    );
}

/// Push a rounded solid fill, cached in `slot`. Trimmed to the painted rect and
/// pixel-snapped through the zoom like a rasterized chrome buffer, so its edges
/// land on exactly the pixels such a buffer's would — flush with the bar above
/// and the ring around.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_fill<R: DriftRenderer>(
    target: &mut Vec<OutputRenderElements<R>>,
    slot: &mut Option<FillCacheEntry>,
    shader: &GlesPixelProgram,
    render_loc: Point<f64, Logical>,
    size: Size<i32, Logical>,
    radii: [f32; 4],
    color: [u8; 4],
    alpha: f64,
    scale: Scale<f64>,
    zoom: f64,
    animation: Option<WindowRenderAnimation>,
) {
    let dst = Rectangle::new(
        render_loc.to_physical_precise_round(scale),
        painted_size(size.to_f64(), scale),
    );
    let elem = fill_element(
        slot,
        shader,
        size,
        radii,
        color,
        alpha as f32,
        (scale.x * zoom) as f32,
    );
    push_chrome(
        target,
        PixelSnapRescaleElement::from_element(
            TrimmedElement::from_element(GlesBridge(elem), dst),
            Point::<i32, Physical>::from((0, 0)),
            zoom,
        ),
        animation,
    );
}

/// Push one chrome element, wrapped in the window's animation transform when
/// it has one (an untransformed element keeps its own variant and opaque
/// regions).
pub(super) fn push_chrome<R: DriftRenderer, E>(
    target: &mut Vec<OutputRenderElements<R>>,
    elem: PixelSnapRescaleElement<E>,
    animation: Option<WindowRenderAnimation>,
) where
    OutputRenderElements<R>:
        From<PixelSnapRescaleElement<E>> + From<WindowTransformElement<PixelSnapRescaleElement<E>>>,
{
    match animation {
        Some(a) => {
            target.push(WindowTransformElement::new(elem, a.origin, a.offset, a.scale).into())
        }
        None => target.push(elem.into()),
    }
}

/// One window's chrome for one compose pass: what its rule and `[decorations]`
/// ask for, and what the pass draws of it.
pub(crate) struct WindowChrome {
    applied: Option<AppliedWindowRule>,
    key: DecorationKey,
    configured: DrawnChrome,
    /// `configured` gated by fullscreen alone: the frame culling and coverage
    /// measure, even where coverage then trims what is drawn.
    frame: DrawnChrome,
    /// `frame`, trimmed by coverage once [`Self::cover`] ran.
    drawn: DrawnChrome,
    bar_height: i32,
    /// `decoration = "none"`: the surfaces pass through without even a clip.
    bare: bool,
    fullscreen: bool,
    border_color: [u8; 4],
    border_color_focused: [u8; 4],
    border_type: BorderType,
    shadow_color: [u8; 4],
}

impl WindowChrome {
    fn new(
        applied: Option<AppliedWindowRule>,
        key: DecorationKey,
        config: &DecorationConfig,
        ssd_bar: bool,
        fullscreen: bool,
    ) -> Self {
        let mode = driftwm::config::effective_decoration_mode(
            applied.as_ref().and_then(|r| r.decoration.as_ref()),
            &config.default_mode,
        );
        let configured = DrawnChrome::for_rule(applied.as_ref(), config, ssd_bar);
        let frame = configured.drawn(fullscreen, Coverage::None);
        Self {
            configured,
            frame,
            drawn: frame,
            bare: matches!(mode, DecorationMode::None),
            border_color: driftwm::config::effective_border_color(applied.as_ref(), config),
            border_color_focused: driftwm::config::effective_border_color_focused(
                applied.as_ref(),
                config,
            ),
            border_type: driftwm::config::effective_border_type(applied.as_ref(), config),
            shadow_color: config.shadow_color,
            applied,
            key,
            bar_height: config.title_bar_height,
            fullscreen,
        }
    }

    /// A client window's chrome. `fullscreen` is the pass's own reading of it:
    /// stage membership for a capture, the chrome ramp for a live frame.
    pub(crate) fn resolve(
        state: &crate::state::DriftWm,
        surface: &WlSurface,
        fullscreen: bool,
    ) -> Self {
        let key = DecorationKey::Surface(surface.id());
        let ssd_bar = state.decorations.contains_key(&key);
        Self::new(
            driftwm::config::applied_rule(surface),
            key,
            &state.config.decorations,
            ssd_bar,
            fullscreen,
        )
    }

    /// A suspended window's stand-in: `[decorations]` defaults and always a bar.
    /// No rule applies — a stand-in isn't the app its rules target.
    pub(super) fn stand_in(config: &DecorationConfig, id: SuspendedId) -> Self {
        Self::new(None, DecorationKey::Suspended(id), config, true, false)
    }

    pub(super) fn applied(&self) -> Option<&AppliedWindowRule> {
        self.applied.as_ref()
    }

    pub(super) fn frame(&self) -> DrawnChrome {
        self.frame
    }

    pub(super) fn drawn(&self) -> DrawnChrome {
        self.drawn
    }

    /// How the frame around content of `content` at the camera-relative
    /// `origin`, mapped through `zoom`, covers `usable`. `frame_camera` is the
    /// camera that placed it, `None` for a pin.
    pub(crate) fn coverage(
        &self,
        origin: Point<f64, Logical>,
        content: Size<i32, Logical>,
        zoom: f64,
        frame_camera: Option<Point<f64, Logical>>,
        usable: Rectangle<i32, Logical>,
    ) -> Coverage {
        let bw = self.frame.border_width as f64;
        let bar = self.bar() as f64;
        // Far out the window and the camera that frames it each sit on the
        // camera's float grid, a step or two off where flush would put
        // them; in range four steps stay below the floor. A pin is placed
        // in screen px and carries none of it.
        let noise = frame_camera.map_or(0.0, |c| {
            4.0 * zoom * driftwm::canvas::grid_step(c.x.abs().max(c.y.abs()))
        });
        let frame = Rectangle::new(
            Point::from(((origin.x - bw) * zoom, (origin.y - bar - bw) * zoom)),
            Size::from((
                (content.w as f64 + 2.0 * bw) * zoom,
                (content.h as f64 + bar + 2.0 * bw) * zoom,
            )),
        );
        driftwm::canvas::coverage(frame, usable, noise)
    }

    /// Re-decide what is drawn against how the window's frame covers its
    /// output's usable area.
    pub(crate) fn cover(&mut self, coverage: Coverage) {
        self.drawn = self.configured.drawn(self.fullscreen, coverage);
    }

    pub(super) fn key(&self) -> &DecorationKey {
        &self.key
    }

    /// The bar's height while it is drawn, else 0. Coverage never trims the
    /// bar, so this holds on either side of [`Self::cover`].
    pub(super) fn bar(&self) -> i32 {
        if self.frame.ssd_bar {
            self.bar_height
        } else {
            0
        }
    }

    /// `rect` grown to everything the window's chrome reaches around it, judged
    /// on the frame: a window covering its output still occupies all of it.
    pub(crate) fn reach_around(&self, rect: Rectangle<f64, Logical>) -> Rectangle<f64, Logical> {
        self.frame.reach_around(rect, self.bar_height)
    }

    /// See [`DrawnChrome::content_clip`].
    pub(crate) fn content_clip(&self) -> Option<[f32; 4]> {
        self.drawn.content_clip(self.bare, self.fullscreen)
    }

    /// What this pass draws of the border and shadow; `focused` picks the
    /// border colour.
    pub(crate) fn border_and_shadow(&self, focused: bool) -> BorderAndShadow {
        let border_color = if focused {
            self.border_color_focused
        } else {
            self.border_color
        };
        self.drawn
            .border_and_shadow(border_color, self.border_type, self.shadow_color, focused)
    }
}

#[cfg(test)]
mod tests {
    use super::{DrawnChrome, WindowChrome};
    use crate::decorations::DecorationKey;
    use crate::state::SuspendedId;
    use driftwm::canvas::Coverage;
    use driftwm::config::{AppliedWindowRule, DecorationConfig, DecorationMode};
    use smithay::utils::{Logical, Rectangle};

    fn configured() -> DrawnChrome {
        DrawnChrome {
            ssd_bar: true,
            border_width: 5,
            corner_radius: 8,
            shadow: true,
            shadow_offset: [0, 0],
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
            title_bar_height: 25,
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
                shadow_offset: [0, 0],
            }
        );
        assert_eq!(
            DrawnChrome::for_rule(None, &decorations(), true),
            DrawnChrome {
                ssd_bar: true,
                border_width: 2,
                corner_radius: 6,
                shadow: true,
                shadow_offset: [0, 0],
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
    fn the_reach_takes_the_bar_above_and_border_and_shadow_all_round() {
        let rect = Rectangle::<i32, Logical>::new((100, 200).into(), (300, 150).into()).to_f64();
        let shadow = DecorationConfig::SHADOW_RADIUS.ceil() as i32;
        let pad = 5 + shadow;
        assert_eq!(
            configured().reach_around(rect, 25),
            Rectangle::<i32, Logical>::new(
                (100 - pad, 200 - 25 - pad).into(),
                (300 + 2 * pad, 150 + 25 + 2 * pad).into()
            )
            .to_f64()
        );
        let unbarred = DrawnChrome {
            ssd_bar: false,
            shadow: false,
            ..configured()
        };
        assert_eq!(
            unbarred.reach_around(rect, 25),
            Rectangle::<i32, Logical>::new((95, 195).into(), (310, 160).into()).to_f64()
        );
        assert_eq!(DrawnChrome::NONE.reach_around(rect, 25), rect);
    }

    #[test]
    fn shadow_offset_extends_reach_only_in_the_direction_it_is_cast() {
        let rect = Rectangle::<i32, Logical>::new((100, 200).into(), (300, 150).into()).to_f64();
        let shadow = DecorationConfig::SHADOW_RADIUS.ceil() as i32;
        let drawn = DrawnChrome {
            shadow_offset: [7, -3],
            ..configured()
        };
        assert_eq!(
            drawn.reach_around(rect, 25),
            Rectangle::<i32, Logical>::new(
                (100 - 5 - shadow, 200 - 25 - 5 - shadow - 3).into(),
                (300 + 2 * (5 + shadow) + 7, 150 + 25 + 2 * (5 + shadow) + 3).into()
            )
            .to_f64()
        );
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

    fn stand_in(config: &DecorationConfig) -> WindowChrome {
        WindowChrome::stand_in(config, SuspendedId(7))
    }

    #[test]
    fn a_stand_in_wears_the_decorations_defaults_and_always_a_bar() {
        let chrome = stand_in(&decorations());
        assert_eq!(chrome.key(), &DecorationKey::Suspended(SuspendedId(7)));
        assert!(chrome.applied().is_none());
        assert_eq!(
            chrome.drawn(),
            DrawnChrome {
                ssd_bar: true,
                border_width: 2,
                corner_radius: 6,
                shadow: true,
                shadow_offset: [0, 0],
            }
        );
        assert_eq!(chrome.bar(), 25);

        let bare = DecorationConfig {
            default_mode: DecorationMode::None,
            ..decorations()
        };
        assert_eq!(stand_in(&bare).bar(), 25);
    }

    fn client(ssd_bar: bool, fullscreen: bool) -> WindowChrome {
        WindowChrome::new(
            None,
            DecorationKey::Suspended(SuspendedId(1)),
            &decorations(),
            ssd_bar,
            fullscreen,
        )
    }

    #[test]
    fn coverage_trims_what_is_drawn_but_not_the_frame_the_reach_is_judged_on() {
        let mut chrome = client(true, false);
        let rect = Rectangle::<i32, Logical>::new((0, 0).into(), (400, 300).into()).to_f64();
        let reach = chrome.reach_around(rect);

        chrome.cover(Coverage::Overhang);

        assert_eq!(chrome.drawn().border_width, 0);
        assert!(!chrome.drawn().shadow);
        assert_eq!(chrome.frame().border_width, 2);
        assert!(chrome.frame().shadow);
        assert_eq!(chrome.reach_around(rect), reach);
        assert_eq!(chrome.bar(), 25, "coverage never trims the bar");
    }

    #[test]
    fn a_fullscreen_window_wears_and_reaches_nothing_at_any_coverage() {
        let rect = Rectangle::<i32, Logical>::new((0, 0).into(), (400, 300).into()).to_f64();
        for coverage in [Coverage::None, Coverage::Exact, Coverage::Overhang] {
            let mut chrome = client(true, true);
            chrome.cover(coverage);
            assert_eq!(chrome.frame(), DrawnChrome::NONE);
            assert_eq!(chrome.drawn(), DrawnChrome::NONE);
            assert_eq!(chrome.bar(), 0);
            assert_eq!(chrome.reach_around(rect), rect);
            assert_eq!(chrome.content_clip(), None);
        }
    }

    #[test]
    fn the_border_takes_the_focused_colour_only_while_focused() {
        let config = DecorationConfig {
            border_color: [1, 2, 3, 255],
            border_color_focused: [4, 5, 6, 255],
            ..decorations()
        };
        let chrome = stand_in(&config);
        assert_eq!(chrome.border_and_shadow(true).border_color, [4, 5, 6, 255]);
        assert_eq!(chrome.border_and_shadow(false).border_color, [1, 2, 3, 255]);
    }
}
