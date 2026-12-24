//! The `confine_pointer` window rule: what a relative motion can't leave.
//! Nothing is stored. Each motion asks anew, so whatever takes the keyboard off
//! the window, or the window away from the pointer, has let go of it already.

use smithay::desktop::{PopupKind, PopupManager, Window};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::seat::WaylandFocus;

use super::pointer_focus::PointerGrabKind;
use crate::grabs::ScreenSpaceClickGrab;
use crate::state::{DriftWm, FocusTarget, from_x_bridge, popup_rect};
use driftwm::canvas::{CanvasPos, ScreenPos, canvas_to_screen, clamp_to_rect, screen_to_canvas};
use driftwm::config::{ConfinePointer, applied_rule};

/// What holds the pointer, in the space where the window's edges are whole
/// numbers: in the other one an edge can round to just outside the window.
pub(super) enum PointerHold {
    Monitor,
    Canvas(Rectangle<f64, Logical>),
    Screen(Rectangle<f64, Logical>),
}

impl PointerHold {
    /// `screen`, a point on the pointer's monitor, and the canvas point it
    /// shows, both moved into the area.
    pub(super) fn keep_in(
        mut self,
        screen: Point<f64, Logical>,
        camera: Point<f64, Logical>,
        zoom: f64,
    ) -> (Point<f64, Logical>, Point<f64, Logical>) {
        let to_canvas = |screen| screen_to_canvas(ScreenPos(screen), camera, zoom).0;
        if let Self::Canvas(area) | Self::Screen(area) = &mut self {
            // Worked out again by a zoom, or for a pin from its place on the
            // canvas, the point can come back a hair lower. The app is told
            // multiples of 1/256, so it doesn't see this one.
            area.loc += Point::from((1.0 / 1024.0, 1.0 / 1024.0));
        }
        match self {
            Self::Monitor => (screen, to_canvas(screen)),
            Self::Canvas(area) => {
                let canvas = to_canvas(screen);
                let held = clamp_to_rect(canvas, area, (1.0 / zoom).min(1.0));
                // Only a clamped axis: the other one may carry what the canvas
                // grid can't show.
                let mut on_screen = canvas_to_screen(CanvasPos(held), camera, zoom).0;
                if held.x == canvas.x {
                    on_screen.x = screen.x;
                }
                if held.y == canvas.y {
                    on_screen.y = screen.y;
                }
                (on_screen, held)
            }
            Self::Screen(area) => {
                let held = clamp_to_rect(screen, area, 1.0);
                (held, to_canvas(held))
            }
        }
    }
}

impl DriftWm {
    /// What the next relative motion can't leave: the focused window's content,
    /// if its rule asks for it and the pointer is in it.
    pub(super) fn pointer_hold(&self) -> Option<PointerHold> {
        // Zoomed out, the mouse acts on whole windows.
        if self.pick_mode() {
            return None;
        }
        let window = self.focus_root_window()?;
        if self.passes_clicks(&window) {
            return None;
        }
        let surface = window.wl_surface()?;
        let rule = applied_rule(&surface)?.confine_pointer;
        let fullscreen_on = self.stage.fullscreen_output_of(&window);
        if rule == ConfinePointer::Off
            || (rule == ConfinePointer::Fullscreen && fullscreen_on.is_none())
            || !self.grab_lets_hold(&surface)
        {
            return None;
        }

        // Every monitor has its own view, so a pointer on another one can have
        // the canvas coordinates of this window.
        let output = self.active_output()?;
        let fullscreen = self.stage.fullscreen_on(&output.name());
        let on_monitor = match fullscreen_on {
            Some(name) => name == output.name(),
            None => fullscreen.is_none(),
        };
        if !on_monitor {
            return None;
        }

        let mut area = Rectangle::from_size(window.geometry().size);
        for menu in self.menu_rects(&surface) {
            area = area.merge(menu);
        }
        let mut area = area.to_f64();
        let canvas = self.seat.get_pointer()?.current_location();

        if let Some(site) = self.stage.pin_of(&window) {
            area.loc += site.screen_pos.to_f64();
            let screen = canvas_to_screen(CanvasPos(canvas), self.camera(), self.zoom()).0;
            return (site.output == output.name() && area.contains(screen))
                .then_some(PointerHold::Screen(area));
        }
        area.loc += self.stage.position_of(&window)?.to_f64();
        // An app that hasn't answered the new size yet still has its old one,
        // and one that answered with less leaves bands around it.
        if fullscreen.is_some_and(|fs| fs.awaiting_size.is_some() || !area.contains(canvas)) {
            return Some(PointerHold::Monitor);
        }
        area.contains(canvas).then_some(PointerHold::Canvas(area))
    }

    /// A press in the app and the window's own menu do. A move, a pan or a drag
    /// and drop has to reach any place, another surface's menu its entries.
    fn grab_lets_hold(&self, surface: &WlSurface) -> bool {
        let Some(pointer) = self.seat.get_pointer() else {
            return false;
        };
        match self.pointer_grab_kind(&pointer) {
            PointerGrabKind::Free | PointerGrabKind::Click => true,
            PointerGrabKind::Popup => self
                .popup_grab
                .as_ref()
                .is_some_and(|grab| grab.root == *surface),
            PointerGrabKind::Other => {
                pointer.with_grab(|_, grab| grab.is::<ScreenSpaceClickGrab>()) == Some(true)
            }
        }
    }

    /// The window `focus` belongs to, if its rule also holds outside fullscreen.
    fn always_confining(&self, focus: Option<&FocusTarget>) -> Option<Window> {
        let window = self.window_for_surface_root(&focus?.0)?;
        let rule = window
            .wl_surface()
            .and_then(|surface| applied_rule(&surface))?;
        (rule.confine_pointer == ConfinePointer::Always).then_some(window)
    }

    /// Whether a motion from `old_focus` leaves the hover focus alone: it stays in
    /// a confining window that the keyboard has been taken from, and hover would
    /// give it back and hold the pointer again.
    pub(super) fn hover_waits(&self, old_focus: Option<&FocusTarget>) -> bool {
        if !self.config.focus_follows_mouse || !self.focus_moved_since_hover {
            return false;
        }
        let focus = self.seat.get_pointer().and_then(|p| p.current_focus());
        let confining = self.always_confining(old_focus);
        confining.is_some() && confining == self.always_confining(focus.as_ref())
    }

    /// For a stand-in or the window `closing` that gave the focus on: a window it
    /// lay over lost the focus to no key, so the next motion in it may give it the
    /// focus. One that the pointer was in already goes on waiting.
    pub(crate) fn hover_takes_uncovered(&mut self, closing: Option<&Window>) {
        let pointer_focus = self.seat.get_pointer().and_then(|p| p.current_focus());
        let confining = self.always_confining(pointer_focus.as_ref());
        if confining.is_none() || confining.as_ref() == closing {
            self.focus_moved_since_hover = false;
        }
    }

    /// The open menus of the window `root` belongs to, measured from its content.
    /// Not a tooltip: it closes by itself, and a pointer in it would be free. One
    /// of an X11 app can't be told from a menu.
    fn menu_rects(&self, root: &WlSurface) -> Vec<Rectangle<i32, Logical>> {
        // The X bridge opens menus without a grab, so every popup of it counts.
        let every = from_x_bridge(Some(root));
        let mut menu = self
            .popup_grab
            .as_ref()
            .filter(|grab| grab.root == *root)
            .and_then(|grab| grab.grab.current_grab())
            .map(|focus| focus.0);
        let mut rects = Vec::new();
        // A popup comes before the one it opened from.
        for (popup, location) in PopupManager::popups_for_surface(root) {
            let PopupKind::Xdg(xdg) = &popup else {
                continue;
            };
            let grabbed = menu.as_ref() == Some(xdg.wl_surface());
            if grabbed {
                menu = xdg.get_parent_surface();
            }
            if grabbed || every {
                rects.extend(popup_rect(&popup, location));
            }
        }
        rects
    }
}
