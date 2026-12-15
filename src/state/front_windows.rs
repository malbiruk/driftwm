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
    pub(super) fn open_front_window(&mut self, window: &Window, sid: SuspendedId) {
        let Some(place) = self.standin_place(sid) else {
            return;
        };
        self.front_windows.insert(window.clone(), place);
        self.hold_relaunch(sid);
    }

    /// Stand-in `sid` is about to be dismissed: the windows in front of it are
    /// what is left of the app, so how it is started goes to them, as it would
    /// to an adopting window.
    pub(super) fn leave_relaunch_command(&self, sid: SuspendedId) {
        let Some(s) = self.find_suspended(sid) else {
            return;
        };
        let place = self.standin_place(sid);
        for (window, &p) in &self.front_windows {
            if Some(p) == place && RelaunchCommand::get(window).is_none() {
                RelaunchCommand::set(window, s.relaunch_command.borrow().clone());
            }
        }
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

    /// The stand-in `window` opened in front of, while it still stands there.
    pub(super) fn standin_behind(&self, window: &Window) -> Option<SuspendedId> {
        self.place_behind(window)
            .and_then(|place| place.suspended().map(|s| s.id))
    }

    /// [`Self::place_behind`], while `window` still overlaps it: not once it was
    /// moved off, is fullscreen or is pinned.
    fn overlapped_place(&self, window: &Window) -> Option<StageWindow> {
        let frame = self.visual_frame_rect(&StageWindow::Client(window.clone()))?;
        self.place_behind(window).filter(|place| {
            self.visual_frame_rect(place)
                .is_some_and(|place| frame.overlaps(&place))
        })
    }

    /// Where a window that would be placed beside `anchor` goes: a front window
    /// over its place has nothing free at its own edges. Moved off it, or
    /// fullscreen, it is an anchor like any window.
    pub(crate) fn placement_anchor(&self, anchor: StageWindow) -> StageWindow {
        anchor
            .client()
            .and_then(|window| self.overlapped_place(window))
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

    /// Whether front window `window` has come to the size stand-in `sid` has for
    /// the app's window by itself. Then it was no splash but that window, which
    /// a game opens small. Maximized or fullscreen, or still drawn at that size
    /// on the way out, it was given its size, and a window the user moved off
    /// its place must not jump back there.
    pub(super) fn came_to_the_slots_size(&self, window: &Window, sid: SuspendedId) -> bool {
        self.pending_relaunches.get(&sid).is_some_and(|p| p.held)
            && self.sized_as_slot(window.geometry().size, sid)
            && !self.placement_owns_size(window)
            && self.overlapped_place(window).is_some()
    }

    /// What a commit of front window `window` changes for its stand-in, if that
    /// still stands. Hidden without closing, it no longer keeps it waiting. Come
    /// to the stand-in's size, it takes the place after all.
    pub(crate) fn front_window_committed(&mut self, window: &Window, root: &WlSurface) {
        if self.front_windows.is_empty() {
            return;
        }
        let Some(sid) = self.standin_behind(window) else {
            return;
        };
        if window.geometry().size.is_empty() {
            if !self.has_front_window(sid) {
                self.let_go_relaunch(sid);
            }
        } else if self.came_to_the_slots_size(window, sid) {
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
