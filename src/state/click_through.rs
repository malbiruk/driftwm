//! Click-through windows: drawn as always, while pointer, touch and pen reach
//! what is behind them.

use std::cell::Cell;

use smithay::desktop::Window;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::seat::WaylandFocus;

use driftwm::canvas::{CanvasPos, canvas_to_screen};
use driftwm::window_ext::WindowExt;

use super::{DriftWm, FocusTarget, StageWindow};

#[derive(Default)]
struct ClickThrough(Cell<bool>);

pub(crate) fn is_click_through(window: &Window) -> bool {
    window
        .user_data()
        .get::<ClickThrough>()
        .is_some_and(|flag| flag.0.get())
}

impl DriftWm {
    /// Whether a hit-test walk leaves `window` out. A fullscreen one takes
    /// clicks, or they would land in windows it hides, and a click in the
    /// overview picks a canvas window whatever its content would do with it. A
    /// finger has no overview.
    pub(crate) fn passes_clicks(&self, window: &Window) -> bool {
        is_click_through(window)
            && !self.is_window_fullscreen(window)
            && (self.cursor.hidden_by_touch || !self.pick_mode() || !self.is_canvas_window(window))
    }

    pub(crate) fn set_click_through(&self, window: &Window, on: bool) -> Result<(), String> {
        if on {
            if self.is_window_fullscreen(window) {
                return Err("fullscreen windows can't be click-through".to_string());
            }
            if window
                .wl_surface()
                .is_some_and(|s| self.queues_geometry_request(&s))
            {
                return Err("this window is not on screen yet".to_string());
            }
        }
        window
            .user_data()
            .get_or_insert(ClickThrough::default)
            .0
            .set(on);
        Ok(())
    }

    /// Turn off the click-through window at the pointer, the way back for a
    /// window that no click can focus, or else switch the focused window.
    pub(crate) fn toggle_click_through(&mut self) {
        if let Some(window) = self.click_through_at_pointer() {
            let _ = self.set_click_through(&window, false);
            // The next press then turns it on again.
            let focus = window.wl_surface().map(|s| FocusTarget(s.into_owned()));
            self.set_window_focus(focus, SERIAL_COUNTER.next_serial());
            self.set_activated_exclusive(&window);
            self.hover_follows_camera = false;
        } else if let Some(window) = self
            .focused_window()
            .filter(|w| !self.is_window_fullscreen(w))
        {
            let _ = self.set_click_through(&window, !is_click_through(&window));
        }
    }

    /// The topmost thing drawn at the pointer, if that is a click-through
    /// window: one that is covered there is not switched unseen.
    fn click_through_at_pointer(&self) -> Option<Window> {
        // A finger leaves the pointer where it was, out of sight.
        if self.cursor.hidden_by_touch {
            return None;
        }
        let output = self.active_output()?;
        let canvas = self.seat.get_pointer()?.current_location();
        let screen = canvas_to_screen(CanvasPos(canvas), self.camera(), self.zoom()).0;
        if self.is_output_fullscreen(&output)
            || self.layer_above_windows_under(screen, canvas).is_some()
        {
            return None;
        }
        let frame_holds = |element: &StageWindow, local: Point<f64, Logical>| {
            self.element_frame(element, element.geometry().size)
                .contains(local)
        };
        let pin = self.stage.windows().rev().find(|&element| {
            self.stage.pin_of(element).is_some_and(|site| {
                site.output == output.name()
                    && frame_holds(element, screen - site.screen_pos.to_f64())
            })
        });
        let top = pin.or_else(|| {
            self.stage
                .entries()
                .rev()
                .find(|entry| {
                    !entry.pinned
                        && !self.is_window_fullscreen(entry.window)
                        && !self.hidden_by_deferred_adopt(entry.window)
                        && frame_holds(entry.window, canvas - entry.position.to_f64())
                })
                .map(|entry| entry.window)
                // A panel on the canvas is drawn over widgets.
                .filter(|w| !w.is_widget() || self.canvas_layer_under(canvas).is_none())
        })?;
        top.client().filter(|w| is_click_through(w)).cloned()
    }
}
