//! Rendering for suspended windows: a shader-drawn body in the SSD title-bar
//! background color, the app name centered in it (with the relaunch command
//! under it when the stand-in carries one), and the reused SSD title bar,
//! border, and shadow. Chrome caches (title bar, border, shadow) key on the
//! suspended id; the body element and label buffers live in the stand-in's
//! `chrome` cell.

use std::collections::HashMap;
use std::rc::Rc;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size, Transform};

use driftwm::canvas::{CanvasLoc, CanvasRect};
use driftwm::config::DecorationConfig;

use crate::decorations::{DecorationKey, WindowDecoration, bounded_scale};
use crate::render::PixelSnapRescaleElement;
use crate::render::chrome::{
    DrawnChrome, WindowChrome, barred_inner, push_border_and_shadow, push_chrome, push_fill,
    push_title_bar,
};
use crate::render::elements::OutputRenderElements;
use crate::render::renderer::DriftRenderer;
use crate::render::shaders::ring_outer_rect;
use crate::render::uncaptured::hide_run;
use crate::state::{RenderCache, SuspendedWindow};

/// Points → logical pixels (96 dpi), matching the title bar's font sizing.
const PT_TO_PX: f32 = 4.0 / 3.0;
/// Horizontal padding inside the body before the label ellipsizes.
const LABEL_SIDE_PAD: i32 = 24;
/// The relaunch line's font size and text strength, relative to the name's:
/// smaller and quieter, so the name still reads first.
const RELAUNCH_LINE_SIZE: f32 = 0.75;
const RELAUNCH_LINE_ALPHA: f32 = 0.6;

/// The name of a stand-in whose app is starting.
pub(crate) fn launching_label(name: &str) -> String {
    format!("{name} launching…")
}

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
#[allow(clippy::too_many_arguments)]
pub(crate) fn ensure_label(
    s: &SuspendedWindow,
    body: Size<i32, Logical>,
    scale: i32,
    floor: i32,
    texture_limit: i32,
    launching: bool,
    fonts_ready: bool,
    config: &DecorationConfig,
) {
    // The label spans at most the padded body, in logical px, so it is bounded
    // like a bar; worked out before the key so a bounded label is not redrawn
    // each frame.
    let scale = bounded_scale(
        (body.w - 2 * LABEL_SIDE_PAD).max(1),
        scale,
        floor,
        texture_limit,
    );
    let key = (body.w, body.h, scale, launching, fonts_ready);
    let line_text = relaunch_line_text(s);
    {
        let chrome = s.chrome.borrow();
        if chrome.label_key == Some(key) && chrome.relaunch_line_key == line_text {
            return;
        }
    }

    let text = if launching {
        launching_label(&s.identity.display_name)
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

/// Everything stand-in `s` at `loc` can paint, for culling. Padded by the
/// shadow's reach even with the shadow off: the visible rect starts at the
/// rounded camera, and the slack keeps a ring sliver short of a pixel outside it
/// from being culled.
pub(super) fn cull_rect(
    config: &DecorationConfig,
    s: &SuspendedWindow,
    loc: CanvasLoc,
) -> Rectangle<f64, Logical> {
    let reach = DrawnChrome {
        shadow: true,
        ..WindowChrome::stand_in(config, s.id).frame()
    };
    reach.reach_around(
        CanvasRect::new(loc, s.size.get()).to_f64(),
        config.title_bar_height,
    )
}

/// Emit the render elements for a suspended window into `target` (the
/// non-widget canvas bucket). Takes the decorations and render caches as
/// borrows disjoint from the stage, so the caller can keep its stage iterator
/// alive. Its label and bar are drawn at `canvas_scale`, lowered to fit
/// `texture_limit` but never below `plain_scale`.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_suspended_element<R: DriftRenderer>(
    renderer: &mut R,
    s: &Rc<SuspendedWindow>,
    render_loc: Point<f64, Logical>,
    focused: bool,
    launching: bool,
    alpha: f32,
    animation: Option<super::WindowRenderAnimation>,
    config: &DecorationConfig,
    canvas_scale: i32,
    plain_scale: i32,
    texture_limit: i32,
    decorations: &mut HashMap<DecorationKey, WindowDecoration>,
    render: &mut RenderCache,
    zoom: f64,
    scale: Scale<f64>,
    target: &mut Vec<OutputRenderElements<R>>,
) {
    let start = target.len();
    let size = s.size.get();
    // Every stand-in draws the same bar; a CSD-origin one already shrank its
    // body under it, so the outer footprint matches the window it replaced.
    let stand_in = WindowChrome::stand_in(config, s.id);

    // `render_loc` is the pre-zoom, output-relative logical origin (geometry
    // loc is 0 for a suspended window, and they're never pinned/fullscreen).
    let loc_phys: Point<i32, Physical> = render_loc.to_physical_precise_round(scale);
    // `None` keeps the opaque fast path when fully drawn; the adoption crossfade
    // passes alpha < 1 so the departing stand-in fades over the live window.
    let elem_alpha = (alpha < 1.0).then_some(alpha);

    // Centered app-name label and the relaunch line under it. Pushed BEFORE the
    // body fill: earlier in the vec is topmost in smithay z-order, so the opaque
    // body must sit below the label or it occludes it.
    ensure_label(
        s,
        size,
        canvas_scale,
        plain_scale,
        texture_limit,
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

    // The bar always covers the top corners, so only the bottom pair rounds, and
    // to the stand-in's own radius: square where its bar and frame are square.
    if let Some(shader) = render.fill_shader.as_ref() {
        push_fill(
            target,
            &mut s.chrome.borrow_mut().body,
            shader,
            render_loc,
            size,
            stand_in.content_clip().unwrap_or_default(),
            config.bg_color,
            alpha as f64,
            scale,
            zoom,
            animation,
        );
    }

    // Title bar via the reused windowless rasterizer. Rendered textless (the
    // centered label already names the app); the close button and its hover
    // highlight stay. A stand-in is never subject to the screen-coverage rule,
    // so its bar rounds to the configured radius like its border does.
    let deco = decorations
        .entry(stand_in.key().clone())
        .or_insert_with(|| WindowDecoration::new(size.w, focused, config));
    deco.update(
        size.w,
        focused,
        false,
        canvas_scale,
        plain_scale,
        texture_limit,
        "",
        stand_in.drawn().corner_radius,
        config,
    );
    push_title_bar(
        target,
        renderer,
        &deco.title_bar,
        loc_phys,
        size.w,
        stand_in.bar(),
        alpha as f64,
        scale,
        zoom,
        animation,
    );

    let inner = barred_inner(render_loc, size, stand_in.bar(), scale);
    let border_and_shadow = stand_in.border_and_shadow(focused);
    let trailing = push_border_and_shadow(
        target,
        render,
        stand_in.key().clone(),
        inner,
        &border_and_shadow,
        alpha as f64,
        scale,
        zoom,
        animation,
    );
    let nudge = super::zoom_pixel_offset(render_loc, scale, zoom);
    super::nudge_run(&mut target[start..], nudge);
    if let Some(id) = s.capture_box() {
        let mut frame = ring_outer_rect(inner, border_and_shadow.border_width, scale, zoom);
        frame.loc += nudge;
        if let Some(animation) = animation {
            frame = animation.transform_phys_rect(frame);
        }
        let head = target.len() - start - trailing;
        hide_run(target, start, head, 0, id, frame);
    }
}
