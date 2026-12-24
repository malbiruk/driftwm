//! Which client surfaces a rule with `capture = false` keeps out of captures.

use driftwm::config::{AppliedLayerRule, applied_rule};
use smithay::desktop::layer_map_for_output;
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::seat::WaylandFocus;

use super::DriftWm;
use super::membership::from_x_bridge;
use super::persistence::window_app_id_title;

/// Whether a surface stays out of captures. Only this module makes one, so
/// whoever draws a client's surface has asked the rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hidden(bool);

impl Hidden {
    /// No rule matches the lock screen.
    pub(crate) const LOCK_SCREEN: Self = Self(false);

    pub(crate) fn layer(rule: &AppliedLayerRule) -> Self {
        Self(rule.hidden_from_captures())
    }

    pub(crate) fn yes(self) -> bool {
        self.0
    }
}

/// The answer for a window, and for each popup on it.
#[derive(Clone, Copy)]
pub(crate) struct HiddenWindow {
    pub window: Hidden,
    bridge_hides: bool,
}

impl HiddenWindow {
    /// The X bridge puts a popup on the window the pointer entered last, which
    /// can be another app's. The popup of an input method isn't the bridge's.
    pub(crate) fn popup(self, popup: &WlSurface) -> Hidden {
        let beside = self.bridge_hides && from_x_bridge(Some(popup));
        Hidden(self.window.0 || stays_hidden(popup, beside))
    }
}

/// Set on a surface that was hidden for another window of the X bridge. That
/// window can close first, and must not bare this one.
struct StaysHidden;

fn stays_hidden(surface: &WlSurface, hidden: bool) -> bool {
    with_states(surface, |states| {
        if hidden {
            states.data_map.insert_if_missing_threadsafe(|| StaysHidden);
        }
        states.data_map.get::<StaysHidden>().is_some()
    })
}

fn rule_hides(window: &WlSurface) -> bool {
    applied_rule(window).is_some_and(|rule| rule.hidden_from_captures())
}

impl DriftWm {
    pub(crate) fn window_hidden(&self, window: &WlSurface) -> HiddenWindow {
        if !self.captures_hide {
            return HiddenWindow {
                window: Hidden(false),
                bridge_hides: false,
            };
        }
        let bridge_hides = from_x_bridge(Some(window)) && self.client_hides(window);
        // With no window to put a popup on, the X bridge sends it as a window,
        // often without an app_id that a rule could match.
        let nameless = || window_app_id_title(window).0.is_empty();
        let stray = stays_hidden(window, bridge_hides && nameless());
        HiddenWindow {
            window: Hidden(rule_hides(window) || stray && self.name_hides(window)),
            bridge_hides,
        }
    }

    /// Of a window that came without an app_id: an X11 app can set it later, and
    /// then the rules for that name count. One that asks for a title hides the
    /// window under any, as titles change.
    fn name_hides(&self, window: &WlSurface) -> bool {
        let (app_id, title) = window_app_id_title(window);
        let rule = self.config.resolve_window_rules(&app_id, &title);
        app_id.is_empty()
            || self.app_hidden_from_captures(&app_id)
            || rule.is_some_and(|rule| rule.hidden_from_captures())
    }

    /// Marks what the X bridge opens beside a hidden window. Drawing it is too
    /// late: out of sight it isn't drawn, and the hidden window can close first.
    pub(crate) fn mark_beside_hidden(&self, opened: &WlSurface) {
        self.window_hidden(opened);
    }

    /// Of the pointer image that a client draws. Nothing says which of its
    /// windows the image is for.
    pub(crate) fn pointer_image_hidden(&self, image: &WlSurface) -> Hidden {
        Hidden(self.cursor.image_hidden || self.captures_hide && self.client_hides(image))
    }

    /// Shows the image that a client has set for the pointer or a pen.
    pub(crate) fn show_client_image(&mut self, image: CursorImageStatus) {
        if let CursorImageStatus::Surface(surface) = &image {
            // Only a grab or a pen can still be on a window that closed.
            self.cursor.image_hidden &=
                self.pointer_pen_tool().is_some() || self.seat.get_pointer().unwrap().is_grabbed();
            self.cursor.image_hidden = self.pointer_image_hidden(surface).yes();
        }
        self.cursor.cursor_status = image;
    }

    /// Of a drag's icon. One that comes from no window or panel is hidden.
    pub(crate) fn drag_hidden(&self, origin: Option<&WlSurface>) -> Hidden {
        if !self.captures_hide {
            return Hidden(false);
        }
        let Some(root) = origin.and_then(|surface| self.surface_root(surface)) else {
            return Hidden(true);
        };
        if self.window_for_surface(&root).is_some() {
            let hidden = self.window_hidden(&root);
            return Hidden(hidden.window.0 || hidden.bridge_hides);
        }
        let on_canvas = self
            .canvas_layers
            .iter()
            .position(|layer| layer.surface.wl_surface() == &root);
        match on_canvas {
            Some(idx) => Hidden::layer(&self.canvas_layer_applied_rule(idx)),
            None => self.find_layer(&root).map_or(Hidden(true), |layer| {
                Hidden::layer(&self.config.resolve_layer_rules(layer.namespace()))
            }),
        }
    }

    /// Whether a rule hides a window or panel of the client `surface` is from.
    fn client_hides(&self, surface: &WlSurface) -> bool {
        let id = surface.id();
        let theirs = |other: &WlSurface| other.id().same_client_as(&id);
        self.stage
            .windows()
            .filter_map(|window| window.wl_surface())
            .any(|window| theirs(&window) && rule_hides(&window))
            || self.canvas_layers.iter().enumerate().any(|(idx, layer)| {
                theirs(layer.surface.wl_surface())
                    && self.canvas_layer_applied_rule(idx).hidden_from_captures()
            })
            || self.space.outputs().any(|output| {
                layer_map_for_output(output).layers().any(|layer| {
                    theirs(layer.wl_surface())
                        && self
                            .config
                            .resolve_layer_rules(layer.namespace())
                            .hidden_from_captures()
                })
            })
    }
}
