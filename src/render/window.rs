//! Everything one client window draws, as one z-ordered run: popups, title bar,
//! a resize crossfade's old picture, content, border and shadow. The live frame
//! and the capture both push windows through [`push_window`], so the two can't
//! drift.

use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::backend::renderer::element::{Id, Kind};
use smithay::desktop::{PopupManager, Window};
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale};

use super::chrome::{WindowChrome, barred_inner, push_border_and_shadow, push_title_bar};
use super::elements::corner_round_rect;
use super::renderer::DriftRenderer;
use super::shaders::ring_outer_rect;
use super::uncaptured::{ClientElements, client_elements, hide_run};
use super::{
    OutputRenderElements, WindowRenderAnimation, nudge_run, painted_rect,
    push_corner_clipped_elements, push_plain_elements, zoom_pixel_offset,
};
use crate::state::{HiddenWindow, RenderCache};

/// Where and how one window is drawn in this pass.
pub(super) struct WindowPlacement {
    /// Pre-zoom, output-relative logical origin of the window's surface.
    pub render_loc: Point<f64, Logical>,
    pub scale: Scale<f64>,
    pub zoom: f64,
    pub animation: Option<WindowRenderAnimation>,
    /// Alpha of the window's surfaces.
    pub opacity: f64,
    /// Alpha of its bar, border and shadow.
    pub chrome_opacity: f64,
    pub focused: bool,
    pub hidden: HiddenWindow,
}

/// Where a window's run landed in its bucket, for the blur splice: `head`
/// elements from `start` (popups, bar, crossfade, content, border), then
/// `trailing` ones (the shadow) that the frost goes above.
pub(super) struct WindowRun {
    pub start: usize,
    pub head: usize,
    pub trailing: usize,
    /// The output px the window's content shows in, offset as the run is: the
    /// bar band and body under a title bar, the corner clip, or the client's
    /// geometry inside its surface where nothing clips it. Only the magnified
    /// frost reads it: at or under 100% `compose_frame` places the frost by its
    /// own truncating formula, and frosting from this there would move pixels.
    pub shown: Rectangle<i32, Physical>,
}

/// Push `window`'s whole run into `target`. `title_bar` is the window's
/// rasterized bar, drawn when its chrome wears one; `overlay` is a resize
/// crossfade's old picture, which goes above the live content and below the
/// bar and popups.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_window<R: DriftRenderer>(
    target: &mut Vec<OutputRenderElements<R>>,
    renderer: &mut R,
    render: &mut RenderCache,
    title_bar: Option<&MemoryRenderBuffer>,
    window: &Window,
    chrome: &WindowChrome,
    place: &WindowPlacement,
    overlay: Option<OutputRenderElements<R>>,
) -> WindowRun {
    let start = target.len();
    let loc_phys: Point<i32, Physical> = place.render_loc.to_physical_precise_round(place.scale);
    let (elems, popups) = surface_elements(
        renderer,
        window,
        loc_phys,
        place.scale,
        place.opacity as f32,
        place.hidden,
    );
    let popup_count = popups.len();
    let geo = window.geometry();

    // Popups push first (earlier in vec = on-top in smithay z-order) so they sit
    // above the title bar and clipped window content.
    push_plain_elements(target, popups, place.zoom, place.animation);
    if chrome.drawn().ssd_bar
        && let Some(buffer) = title_bar
    {
        push_title_bar(
            target,
            renderer,
            buffer,
            loc_phys,
            geo.size.w,
            chrome.bar(),
            place.chrome_opacity,
            place.scale,
            place.zoom,
            place.animation,
        );
    }
    let overlay_at = target.len();

    let geometry = Rectangle::new(
        Point::<f64, Logical>::from((
            place.render_loc.x + geo.loc.x as f64,
            place.render_loc.y + geo.loc.y as f64,
        )),
        (geo.size.w as f64, geo.size.h as f64).into(),
    );
    let clipped = match (chrome.content_clip(), render.corner_clip_shader.as_ref()) {
        (Some(radii), Some(shader)) => {
            push_corner_clipped_elements(
                target,
                elems,
                shader,
                geometry,
                radii,
                place.zoom,
                place.scale.x,
                place.animation,
            );
            true
        }
        _ => {
            push_plain_elements(target, elems, place.zoom, place.animation);
            false
        }
    };

    // A client-decorated window that can't be clipped keeps its own shadow,
    // which ours would only double up. A barred window's frame hangs off its
    // surface origin, a client-decorated one's off its geometry.
    let framed = chrome.drawn().ssd_bar || clipped;
    let inner = if chrome.drawn().ssd_bar {
        barred_inner(place.render_loc, geo.size, chrome.bar(), place.scale)
    } else {
        geometry
    };
    let border_and_shadow = chrome.border_and_shadow(place.focused);
    let trailing = if framed {
        push_border_and_shadow(
            target,
            render,
            chrome.key().clone(),
            inner,
            &border_and_shadow,
            place.chrome_opacity,
            place.scale,
            place.zoom,
            place.animation,
        )
    } else {
        0
    };

    // Inside the head, ahead of the trailing shadow, so the blur's element
    // counts stay valid.
    if let Some(overlay) = overlay {
        target.insert(overlay_at, overlay);
    }
    let nudge = zoom_pixel_offset(place.render_loc, place.scale, place.zoom);
    nudge_run(&mut target[start..], nudge);
    let shown = if framed {
        painted_rect(inner, place.scale).to_f64()
    } else {
        // The client draws its geometry inside a surface placed on the whole
        // pre-zoom px, so at a fractional scale it can sit a px off where the
        // geometry alone rounds to.
        Rectangle::new(
            loc_phys.to_f64() + geo.loc.to_f64().to_physical(place.scale),
            geo.size.to_f64().to_physical(place.scale),
        )
    };
    let mut shown = corner_round_rect(shown, Scale::from(place.zoom));
    shown.loc += nudge;
    let head = target.len() - start - trailing;
    if place.hidden.window.yes()
        && let Some(toplevel) = window.toplevel()
    {
        let mut frame = shown;
        if framed {
            frame = ring_outer_rect(
                inner,
                border_and_shadow.border_width,
                place.scale,
                place.zoom,
            );
            frame.loc += nudge;
        }
        if let Some(animation) = place.animation {
            frame = animation.transform_phys_rect(frame);
        }
        hide_run(
            target,
            start,
            head,
            popup_count,
            &Id::from_wayland_resource(toplevel.wl_surface()),
            frame,
        );
    }
    WindowRun {
        start,
        head,
        trailing,
        shown,
    }
}

/// A window's surface tree as two runs: the toplevel and its subsurfaces, which
/// get corner-clipped, and its popups, which don't — they can legitimately
/// extend outside the parent's geometry (GTK menus, tooltips, autocomplete).
/// smithay's `Window::render_elements` bundles the popups in.
fn surface_elements<R: DriftRenderer>(
    renderer: &mut R,
    window: &Window,
    loc_phys: Point<i32, Physical>,
    scale: Scale<f64>,
    alpha: f32,
    hidden: HiddenWindow,
) -> (ClientElements<R>, ClientElements<R>) {
    let mut popups = ClientElements::none();
    let Some(toplevel) = window.toplevel() else {
        return (ClientElements::none(), popups);
    };
    let root = toplevel.wl_surface();
    let top = client_elements(
        renderer,
        root,
        loc_phys,
        scale,
        alpha,
        Kind::Unspecified,
        hidden.window,
    );
    for (popup, popup_offset) in PopupManager::popups_for_surface(root) {
        let offset: Point<i32, Physical> = (window.geometry().loc + popup_offset
            - popup.geometry().loc)
            .to_physical_precise_round(scale);
        popups.append(client_elements(
            renderer,
            popup.wl_surface(),
            loc_phys + offset,
            scale,
            alpha,
            Kind::Unspecified,
            hidden.popup(popup.wl_surface()),
        ));
    }
    (top, popups)
}
