//! Rendering for suspended windows: a solid body in the SSD title-bar
//! background color, the app name centered in it (with the relaunch command
//! under it when the stand-in carries one), and the reused SSD title bar,
//! border, and shadow. Chrome caches (title bar, border, shadow) key on the
//! suspended id; the body/label buffers live on the element, rebuilt only when
//! the size, scale, "launching…" flag, or relaunch text change.

use std::collections::HashMap;
use std::rc::Rc;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::gles::{GlesPixelProgram, GlesRenderer};
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size, Transform};

use driftwm::config::DecorationConfig;

use crate::decorations::{DecorationKey, WindowDecoration};
use crate::render::elements::OutputRenderElements;
use crate::render::shaders::{outer_corner_radius, push_border_element, push_shadow_element};
use crate::render::{PixelSnapRescaleElement, TrimmedElement, painted_size};
use crate::state::{BorderCacheEntry, ShadowCacheEntry, SuspendedWindow};

/// Points → logical pixels (96 dpi), matching the title bar's font sizing.
const PT_TO_PX: f32 = 4.0 / 3.0;
/// Horizontal padding inside the body before the label ellipsizes.
const LABEL_SIDE_PAD: i32 = 24;
/// The relaunch line's font size and text strength, relative to the name's:
/// smaller and quieter, so the name still reads first.
const RELAUNCH_LINE_SIZE: f32 = 0.75;
const RELAUNCH_LINE_ALPHA: f32 = 0.6;

/// What the relaunch line under the name says: the command's label, else its
/// words. `None` when a click relaunches the bare `.desktop` entry.
fn relaunch_line_text(s: &SuspendedWindow) -> Option<String> {
    let command = s.relaunch_command.borrow();
    let command = command.as_ref()?;
    Some(
        command
            .label()
            .map_or_else(|| command.argv().join(" "), String::from),
    )
}

/// Height of a line's buffer in buffer pixels: room around the font size for
/// ascenders and descenders.
fn buffer_h(font_px: f32) -> i32 {
    (font_px * 1.5).ceil() as i32
}

/// Rasterize one fitted line into a [`buffer_h`]-tall buffer, returning it
/// with its logical size.
fn text_line(
    text: &str,
    text_w: i32,
    font_px: f32,
    color: [u8; 4],
    scale: i32,
    config: &DecorationConfig,
) -> (MemoryRenderBuffer, Size<i32, Logical>) {
    let buf_w = text_w;
    let buf_h = buffer_h(font_px);
    let mut pixels = vec![0u8; (buf_w * buf_h * 4) as usize];
    driftwm::text::rasterize_into(
        &mut pixels,
        buf_w,
        buf_h,
        text,
        &config.font,
        font_px,
        config.font_weight,
        color,
        0,
    );
    let buffer = MemoryRenderBuffer::from_slice(
        &pixels,
        Fourcc::Abgr8888,
        (buf_w, buf_h),
        scale,
        Transform::Normal,
        None,
    );
    let size = Size::from(((buf_w / scale).max(1), (buf_h / scale).max(1)));
    (buffer, size)
}

/// Rebuild the label buffer (and record its body-local rect) for the current
/// body size / scale / launching / font-readiness state, and the relaunch line
/// under it for the stand-in's relaunch text. Writes into the element's
/// `chrome` cell. `fonts_ready` is part of the key so a label built before the
/// background font scan completes re-rasters with text once it lands, rather
/// than keeping its empty launch-time text forever.
pub(crate) fn ensure_label(
    s: &SuspendedWindow,
    body: Size<i32, Logical>,
    scale: i32,
    launching: bool,
    fonts_ready: bool,
    config: &DecorationConfig,
) {
    let key = (body.w, body.h, scale, launching, fonts_ready);
    let line_text = relaunch_line_text(s);
    {
        let chrome = s.chrome.borrow();
        if chrome.label_key == Some(key) && chrome.relaunch_line_key == line_text {
            return;
        }
    }

    let text = if launching {
        format!("{} launching…", s.identity.display_name)
    } else {
        s.identity.display_name.clone()
    };
    let font_px = (config.font_size as f32 * PT_TO_PX * scale as f32).max(1.0);
    let avail = (body.w - 2 * LABEL_SIDE_PAD).max(1) * scale;
    let (fitted, text_w) =
        driftwm::text::fit_text(&text, &config.font, font_px, config.font_weight, avail);

    let mut chrome = s.chrome.borrow_mut();
    chrome.relaunch_line = None;
    chrome.relaunch_line_rect = None;
    chrome.relaunch_line_key = line_text.clone();
    if fitted.is_empty() || text_w <= 0 {
        chrome.label = None;
        chrome.label_rect = None;
        chrome.label_key = Some(key);
        return;
    }

    let (label, name) = text_line(&fitted, text_w, font_px, config.fg_color, scale, config);
    chrome.label = Some(label);
    // Body-local rect for the Label hit region. The bar sits above the body, so
    // center within the full bar+body footprint (shift up by half the bar) to
    // read as centered together with the title bar rather than in the body alone.
    let free_h = body.h - config.title_bar_height - name.h;
    let mut name_y = free_h / 2;

    let line_px = font_px * RELAUNCH_LINE_SIZE;
    let line_h = (buffer_h(line_px) / scale).max(1);
    let line = line_text
        // The name and the line move as one block; a body too short for both
        // keeps the name where it sits alone.
        .filter(|_| free_h - line_h >= 0)
        .map(|text| {
            // Shaping runs on the render thread and a command can be a whole
            // script; hardly a glyph is narrower than a pixel, so more characters
            // than the line has pixels never show. A control character would
            // start another line drawn over this one.
            let text: String = text
                .chars()
                .take(avail as usize)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            driftwm::text::fit_text(&text, &config.font, line_px, config.font_weight, avail)
        })
        .filter(|(fitted, w)| !fitted.is_empty() && *w > 0);
    if let Some((fitted, w)) = line {
        let [r, g, b, a] = config.fg_color;
        let color = [r, g, b, (a as f32 * RELAUNCH_LINE_ALPHA).round() as u8];
        let (buffer, size) = text_line(&fitted, w, line_px, color, scale, config);
        name_y = (free_h - size.h) / 2;
        chrome.relaunch_line = Some(buffer);
        chrome.relaunch_line_rect = Some(Rectangle::new(
            Point::from(((body.w - size.w) / 2, name_y + name.h)),
            size,
        ));
    }

    chrome.label_rect = Some(Rectangle::new(
        Point::from(((body.w - name.w) / 2, name_y)),
        name,
    ));
    chrome.label_key = Some(key);
}

/// Rebuild the rounded body buffer for the current size / scale. The bar always
/// covers the top corners, so only the bottom pair rounds. Writes into the
/// element's `chrome` cell.
pub(crate) fn ensure_body(
    s: &SuspendedWindow,
    body: Size<i32, Logical>,
    scale: i32,
    config: &DecorationConfig,
) {
    let key = (body.w, body.h, scale);
    if s.chrome.borrow().body_key == Some(key) {
        return;
    }
    let buf = crate::decorations::render_body_fill(body.w, body.h, scale, config);
    let mut chrome = s.chrome.borrow_mut();
    chrome.body = Some(buf);
    chrome.body_key = Some(key);
}

/// Push one stand-in chrome buffer, wrapped in the fade transform when the
/// caller supplied one (a dismiss shrinks; the adoption crossfade passes `None`
/// so its elements stay exactly what they were).
fn push_chrome<E>(
    target: &mut Vec<OutputRenderElements>,
    elem: PixelSnapRescaleElement<E>,
    animation: Option<super::WindowRenderAnimation>,
) where
    OutputRenderElements: From<PixelSnapRescaleElement<E>>
        + From<super::WindowTransformElement<PixelSnapRescaleElement<E>>>,
{
    match animation {
        Some(a) => target
            .push(super::WindowTransformElement::new(elem, a.origin, a.offset, a.scale).into()),
        None => target.push(elem.into()),
    }
}

/// Emit the render elements for a suspended window into `target` (the
/// non-widget canvas bucket). Takes the chrome caches as disjoint borrows so
/// the caller can keep the stage iterator alive.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_suspended_element(
    renderer: &mut GlesRenderer,
    s: &Rc<SuspendedWindow>,
    loc: Point<i32, Logical>,
    focused: bool,
    launching: bool,
    alpha: f32,
    animation: Option<super::WindowRenderAnimation>,
    config: &DecorationConfig,
    decoration_scale: i32,
    decorations: &mut HashMap<DecorationKey, WindowDecoration>,
    border_cache: &mut HashMap<DecorationKey, BorderCacheEntry>,
    shadow_cache: &mut HashMap<DecorationKey, ShadowCacheEntry>,
    border_shader: Option<&GlesPixelProgram>,
    shadow_shader: Option<&GlesPixelProgram>,
    camera: Point<f64, Logical>,
    zoom: f64,
    scale: Scale<f64>,
    target: &mut Vec<OutputRenderElements>,
) {
    let key = DecorationKey::Suspended(s.id);
    let size = s.size.get();
    // Every stand-in draws the same bar; a CSD-origin one already shrank its
    // body under it, so the outer footprint matches the window it replaced.
    let bar_height = config.title_bar_height;

    // Pre-zoom, output-relative logical origin (geometry loc is 0 for a
    // suspended window, and they're never pinned/fullscreen).
    let render_loc: Point<f64, Logical> =
        Point::from((loc.x as f64 - camera.x, loc.y as f64 - camera.y));
    let loc_phys: Point<i32, Physical> = render_loc.to_physical_precise_round(scale);
    // `None` keeps the opaque fast path when fully drawn; the adoption crossfade
    // passes alpha < 1 so the departing stand-in fades over the live window.
    let elem_alpha = (alpha < 1.0).then_some(alpha);

    let bar_h_phys = (bar_height as f64 * scale.y).round();
    let bar_h_logical = bar_h_phys / scale.y;

    // Centered app-name label and the relaunch line under it. Pushed BEFORE the
    // body fill: earlier in the vec is topmost in smithay z-order, so the opaque
    // body must sit below the label or it occludes it.
    ensure_label(
        s,
        size,
        decoration_scale,
        launching,
        driftwm::text::fonts_ready(),
        config,
    );
    {
        let chrome = s.chrome.borrow();
        let lines = [
            (chrome.label.as_ref(), chrome.label_rect),
            (chrome.relaunch_line.as_ref(), chrome.relaunch_line_rect),
        ];
        for (buf, rect) in lines {
            let (Some(buf), Some(rect)) = (buf, rect) else {
                continue;
            };
            let label_x = render_loc.x + rect.loc.x as f64;
            let label_y = render_loc.y + rect.loc.y as f64;
            let label_phys: Point<f64, Physical> =
                Point::from((label_x * scale.x, label_y * scale.y));
            if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                label_phys,
                buf,
                elem_alpha,
                None,
                None,
                Kind::Unspecified,
            ) {
                push_chrome(
                    target,
                    PixelSnapRescaleElement::from_element(
                        elem,
                        Point::<i32, Physical>::from((0, 0)),
                        zoom,
                    ),
                    animation,
                );
            }
        }
    }

    // Rounded body fill in the SSD background color, below the label.
    ensure_body(s, size, decoration_scale, config);
    {
        let chrome = s.chrome.borrow();
        if let Some(buf) = chrome.body.as_ref() {
            let body_phys: Point<f64, Physical> =
                Point::from((loc_phys.x as f64, loc_phys.y as f64));
            let body_dst = Rectangle::new(loc_phys, painted_size(size.to_f64(), scale));
            if let Ok(body_elem) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                body_phys,
                buf,
                elem_alpha,
                None,
                None,
                Kind::Unspecified,
            ) {
                push_chrome(
                    target,
                    PixelSnapRescaleElement::from_element(
                        TrimmedElement::from_element(body_elem, body_dst),
                        Point::<i32, Physical>::from((0, 0)),
                        zoom,
                    ),
                    animation,
                );
            }
        }
    }

    let mode = driftwm::config::effective_decoration_mode(None, &config.default_mode);
    let border_width = driftwm::config::effective_border_width(None, mode, config);
    let corner_radius = driftwm::config::effective_corner_radius(None, mode, config);

    // Title bar via the reused windowless rasterizer. Rendered textless (the
    // centered label already names the app); the close button and its hover
    // highlight stay. A stand-in is never subject to the screen-coverage rule,
    // so its bar rounds to the configured radius like its border does.
    let deco = decorations
        .entry(key.clone())
        .or_insert_with(|| WindowDecoration::new(size.w, focused, config));
    deco.update(
        size.w,
        focused,
        false,
        decoration_scale,
        "",
        corner_radius,
        config,
    );
    let bar_physical: Point<f64, Physical> =
        Point::from((loc_phys.x as f64, loc_phys.y as f64 - bar_h_phys));
    let bar_dst = Rectangle::new(
        Point::from((loc_phys.x, loc_phys.y - bar_h_phys as i32)),
        painted_size(
            Size::<f64, Logical>::from((size.w as f64, bar_h_logical)),
            scale,
        ),
    );
    if let Ok(bar_elem) = MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        bar_physical,
        &deco.title_bar,
        elem_alpha,
        None,
        None,
        Kind::Unspecified,
    ) {
        push_chrome(
            target,
            PixelSnapRescaleElement::from_element(
                TrimmedElement::from_element(bar_elem, bar_dst),
                Point::<i32, Physical>::from((0, 0)),
                zoom,
            ),
            animation,
        );
    }

    // Border + shadow around title bar + body, keyed by the suspended id.
    let border_color = if focused {
        driftwm::config::effective_border_color_focused(None, config)
    } else {
        driftwm::config::effective_border_color(None, config)
    };

    if border_width > 0
        && let Some(shader) = border_shader
    {
        let inner_logical: Rectangle<f64, Logical> = Rectangle::new(
            (render_loc.x, render_loc.y - bar_h_logical).into(),
            (size.w as f64, size.h as f64 + bar_h_logical).into(),
        );
        push_border_element(
            target,
            border_cache,
            key.clone(),
            shader,
            inner_logical,
            corner_radius as f32,
            border_width,
            border_color,
            focused,
            alpha as f64,
            scale,
            zoom,
            animation,
        );
    }

    if driftwm::config::effective_shadow_enabled(None, mode, config)
        && let Some(shader) = shadow_shader
    {
        let bw = border_width as f64;
        let body_logical: Rectangle<f64, Logical> = Rectangle::new(
            (render_loc.x - bw, render_loc.y - bar_h_logical - bw).into(),
            (
                size.w as f64 + 2.0 * bw,
                size.h as f64 + bar_h_logical + 2.0 * bw,
            )
                .into(),
        );
        push_shadow_element(
            target,
            shadow_cache,
            key,
            shader,
            body_logical,
            outer_corner_radius(corner_radius as f32, border_width as f32),
            alpha as f64,
            scale,
            zoom,
            animation,
        );
    }
}
