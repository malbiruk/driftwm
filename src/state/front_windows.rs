//! Windows standing in front of a relaunched app's stand-in. A window fixed at
//! another size than the stand-in's is not the one that left it but a splash or
//! a sign-in window ahead of it: it opens in front at its own size, and the
//! stand-in goes on waiting for as long as it is open.

use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::seat::WaylandFocus;

use driftwm::stage::ElementId;

use super::{AdoptOrigin, DriftWm, RelaunchCommand, StageWindow, SuspendedId};
use crate::surface_tree::focus_belongs_to_toplevel;

impl DriftWm {
    fn standin_place(&self, sid: SuspendedId) -> Option<ElementId> {
        self.find_suspended(sid)
            .and_then(|s| self.stage.id_of(&StageWindow::Suspended(s)))
    }

    /// `window`, just placed, stands in front of stand-in `sid` from here on.
    /// It answers the stand-in's relaunch, so it inherits the command as an
    /// adopting window would.
    pub(super) fn open_front_window(&mut self, window: &Window, sid: SuspendedId) {
        let Some(s) = self.find_suspended(sid) else {
            return;
        };
        if RelaunchCommand::get(window).is_none() {
            RelaunchCommand::set(window, s.relaunch_command.borrow().clone());
        }
        let Some(place) = self.stage.id_of(&StageWindow::Suspended(s)) else {
            return;
        };
        self.front_windows.insert(window.clone(), place);
        self.hold_relaunch(sid);
    }

    /// Stack `window` directly above stand-in `sid` and leave the windows over
    /// it there, for one that opens while the user works elsewhere. Alt-Tab
    /// reaches it last.
    pub(super) fn stack_on_standin(&mut self, window: &Window, sid: SuspendedId) {
        let above: Vec<StageWindow> = self
            .stage
            .windows()
            .skip_while(|w| w.suspended().is_none_or(|s| s.id != sid))
            .skip(1)
            .filter(|w| *w != window)
            .cloned()
            .collect();
        for element in &above {
            self.stage.raise(element);
        }
        self.enforce_below_windows();
        self.join_focus_history_last(&StageWindow::Client(window.clone()));
    }

    /// Whether a window stands in front of stand-in `sid`. One that took its
    /// buffer away to hide does not.
    pub(super) fn has_front_window(&self, sid: SuspendedId) -> bool {
        self.standin_place(sid).is_some_and(|place| {
            self.front_windows
                .iter()
                .any(|(window, &p)| p == place && !window.geometry().size.is_empty())
        })
    }

    /// What has the place `window` opened in front of: the stand-in, or the
    /// window that took its slot. `None` once that is gone, and for a `window`
    /// that is in front of nothing.
    pub(crate) fn place_behind(&self, window: &Window) -> Option<StageWindow> {
        let place = self.front_windows.get(window)?;
        self.stage.window_by_id(*place).cloned()
    }

    /// Where a window that would be placed beside `anchor` goes: a front window
    /// over its place has nothing free at its own edges. Moved off it, or
    /// fullscreen, it is an anchor like any window.
    pub(crate) fn placement_anchor(&self, anchor: StageWindow) -> StageWindow {
        let frame = self.visual_frame_rect(&anchor);
        anchor
            .client()
            .and_then(|window| self.place_behind(window))
            .filter(|place| {
                frame
                    .zip(self.visual_frame_rect(place))
                    .is_some_and(|(frame, place)| frame.overlaps(&place))
            })
            .unwrap_or(anchor)
    }

    /// Raise the front windows whose stand-in was raised over them back above
    /// it, with their dialogs. Activation and focus stay where they are.
    pub(crate) fn raise_covered_front_windows(&mut self) {
        if self.front_windows.is_empty() {
            return;
        }
        let stack: Vec<StageWindow> = self.stage.windows().cloned().collect();
        for (z, element) in stack.iter().enumerate() {
            let covered = element
                .client()
                .and_then(|window| self.place_behind(window))
                .is_some_and(|place| place.suspended().is_some() && stack[z..].contains(&place));
            if covered {
                self.stage.raise_with_children(element);
            }
        }
    }

    /// [`Self::place_behind`], if any output shows some of it.
    pub(crate) fn visible_place_behind(&self, window: &Window) -> Option<StageWindow> {
        let place = self.place_behind(window)?;
        // These two have no canvas frame to look for.
        let on_screen = self.is_pinned(&place)
            || self.is_window_fullscreen(&place)
            || self
                .space
                .outputs()
                .any(|output| self.window_intersects_viewport_on(&place, output));
        on_screen.then_some(place)
    }

    /// Whether the window adopting stand-in `sid` takes the keyboard from the
    /// one in front of it. A fullscreen one, which covers it, keeps it.
    pub(super) fn front_window_yields_focus(&self, sid: SuspendedId) -> bool {
        let (Some(place), Some(focus)) = (self.standin_place(sid), self.window_focus_surface())
        else {
            return false;
        };
        self.front_windows.iter().any(|(window, &p)| {
            p == place
                && !self.is_window_fullscreen(window)
                && window
                    .wl_surface()
                    .is_some_and(|s| focus_belongs_to_toplevel(&focus.0, &s))
        })
    }

    /// What a commit of front window `window` changes for its stand-in, if that
    /// still stands. Hidden without closing, it no longer keeps it waiting.
    /// Come to the size the stand-in has for it, it was no splash but the app's
    /// window, which a game opens small, and takes the place after all.
    pub(crate) fn front_window_committed(&mut self, window: &Window, root: &WlSurface) {
        if self.front_windows.is_empty() {
            return;
        }
        let Some(sid) = self
            .place_behind(window)
            .and_then(|place| place.suspended().map(|s| s.id))
        else {
            return;
        };
        let size = window.geometry().size;
        if size.is_empty() {
            if !self.has_front_window(sid) {
                self.let_go_relaunch(sid);
            }
            return;
        }
        let waits = self.pending_relaunches.get(&sid).is_some_and(|p| p.held);
        // A maximized one was given its size.
        if waits
            && self.sized_as_slot(size, sid)
            && self.is_canvas_window(window)
            && !self.stage.is_fit(window)
        {
            self.resolve_placed_adopt(window, root, sid, AdoptOrigin::Activation);
        }
    }

    /// The window on `surface` goes away or moves into a slot of its own. The
    /// stand-in it stood in front of, if it is still there, waits only as long
    /// as any relaunch does from here on.
    pub(crate) fn forget_front_window(&mut self, surface: &WlSurface) {
        let Some(window) = self
            .front_windows
            .keys()
            .find(|w| w.wl_surface().is_some_and(|s| &*s == surface))
            .cloned()
        else {
            return;
        };
        let Some(place) = self.front_windows.remove(&window) else {
            return;
        };
        if let Some(sid) = self
            .stage
            .window_by_id(place)
            .and_then(|w| w.suspended())
            .map(|s| s.id)
            && !self.has_front_window(sid)
        {
            self.let_go_relaunch(sid);
        }
    }
}
