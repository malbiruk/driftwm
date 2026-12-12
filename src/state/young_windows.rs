//! Windows nobody has touched since their first placement. Nothing at map time
//! tells a splash screen from an app's main window, so a window that turns out
//! to be one has to leave no trace: while it is young and leads its app, the
//! app's next windows anchor where it anchored, not on it.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::seat::WaylandFocus;

use driftwm::window_ext::WindowExt;

use super::{DriftWm, StageWindow};

/// How long an untouched window stays young: a splash loading a project can
/// outlast several seconds, and a long grace costs little.
const YOUNG_GRACE: Duration = Duration::from_secs(30);

#[derive(Debug)]
struct YoungWindow {
    placed_at: Instant,
    /// Placed while its app had no real window: the app's next windows anchor
    /// on [`Self::anchor`] instead of on it.
    leads: bool,
    /// Its own focus snapshot from map time, or the one a redirect gave it.
    anchor: Option<StageWindow>,
}

impl YoungWindow {
    fn young(&self) -> bool {
        self.placed_at.elapsed() < YOUNG_GRACE
    }
}

#[derive(Debug, Default)]
pub struct YoungWindows(HashMap<Window, YoungWindow>);

impl YoungWindows {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    fn get(&self, window: &Window) -> Option<&YoungWindow> {
        self.0.get(window).filter(|y| y.young())
    }
}

impl DriftWm {
    /// The user acted on `window`, so it is no longer young.
    pub fn touch_young_window(&mut self, window: &Window) {
        self.young_windows.0.remove(window);
    }

    /// [`Self::touch_young_window`] for the canvas window under the pointer.
    pub(crate) fn touch_young_window_under_pointer(&mut self) {
        if self.young_windows.0.is_empty() || self.pointer_over.is_screen_space() {
            return;
        }
        let pos = self.seat.get_pointer().unwrap().current_location();
        if let Some(window) = self.topmost_client_under(pos) {
            self.touch_young_window(&window);
        }
    }

    /// [`Self::touch_young_window`] for the window holding the keyboard.
    pub(crate) fn touch_focused_young_window(&mut self) {
        if self.young_windows.0.is_empty() {
            return;
        }
        if let Some(window) = self.focus_root_window() {
            self.touch_young_window(&window);
        }
    }

    /// Start `window`'s youth as its first placement finishes. `anchor` is its
    /// focus snapshot; an adopter has a stand-in's slot instead and redirects
    /// nobody.
    pub(super) fn record_young_window(
        &mut self,
        window: &Window,
        root: &WlSurface,
        anchor: Option<StageWindow>,
        adopted: bool,
    ) {
        self.young_windows.0.retain(|_, y| y.young());
        let app_id = window.app_id_or_class().unwrap_or_default();
        if app_id.is_empty()
            || window.parent_surface().is_some()
            || window.is_modal()
            || window.is_widget()
            || self.is_window_fullscreen(window)
            || self.pending_fullscreen.contains_key(root)
        {
            return;
        }
        let leads = !adopted && !self.app_has_real_window(window, &app_id);
        self.young_windows.0.insert(
            window.clone(),
            YoungWindow {
                placed_at: Instant::now(),
                leads,
                anchor: anchor.filter(|_| !adopted),
            },
        );
    }

    /// Whether `app_id` has a placed client window, other than `window`, that
    /// is not young.
    fn app_has_real_window(&self, window: &Window, app_id: &str) -> bool {
        self.stage.windows().filter_map(|w| w.client()).any(|w| {
            w != window
                && w.app_id_or_class().as_deref() == Some(app_id)
                && !w
                    .wl_surface()
                    .is_some_and(|s| self.map_pending.contains_key(&*s))
                && self.young_windows.get(w).is_none()
        })
    }

    /// An adopter holds a stand-in's slot, so it redirects nobody.
    pub(super) fn young_window_adopted(&mut self, window: &Window) {
        if let Some(young) = self.young_windows.0.get_mut(window) {
            young.leads = false;
            young.anchor = None;
        }
    }

    /// Where `window` anchors when its focus `snapshot` is a young canvas
    /// window leading `window`'s app, whose own anchor can still serve: that
    /// anchor, with the app's young windows, which the search must not anchor
    /// on.
    pub(super) fn redirected_anchor(
        &self,
        window: &Window,
        snapshot: Option<&StageWindow>,
    ) -> Option<(StageWindow, Vec<Window>)> {
        let young = snapshot?.client()?;
        let app_id = window.app_id_or_class().filter(|a| !a.is_empty())?;
        if young.app_id_or_class().as_deref() != Some(app_id.as_str())
            || !self.is_canvas_window(young)
        {
            return None;
        }
        let record = self.young_windows.get(young).filter(|y| y.leads)?;
        let anchor = record
            .anchor
            .clone()
            .filter(|a| self.usable_auto_anchor(a))?;
        let siblings = self
            .young_windows
            .0
            .iter()
            .filter(|(w, y)| y.young() && w.app_id_or_class().as_deref() == Some(app_id.as_str()))
            .map(|(w, _)| w.clone())
            .collect();
        Some((anchor, siblings))
    }

    /// The anchor a dying young leading window on `surface` leaves the windows
    /// still waiting with it as their focus snapshot.
    pub(super) fn anchor_left_behind(&self, surface: &WlSurface) -> Option<StageWindow> {
        self.young_windows
            .0
            .iter()
            .find(|(w, y)| y.young() && y.leads && w.wl_surface().is_some_and(|s| &*s == surface))
            .and_then(|(_, y)| y.anchor.clone())
    }

    /// Drop the record of the window on `surface`, which is going away.
    pub(crate) fn forget_young_window(&mut self, surface: &WlSurface) {
        self.young_windows
            .0
            .retain(|w, _| w.wl_surface().is_none_or(|s| &*s != surface));
    }

    #[cfg(test)]
    pub fn age_young_window_for_test(&mut self, window: &Window, by: Duration) {
        if let Some(young) = self.young_windows.0.get_mut(window) {
            young.placed_at -= by;
        }
    }
}
