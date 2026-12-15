//! Windows standing in front of a relaunched app's stand-in. A window fixed at
//! another size than the stand-in's is not the one that left it but a splash or
//! a sign-in window ahead of it: it opens in front at its own size, and the
//! stand-in goes on waiting for as long as it is open.

use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::seat::WaylandFocus;

use driftwm::stage::ElementId;

use super::{DriftWm, StageWindow, SuspendedId};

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

    /// Whether a window stands in front of stand-in `sid`.
    pub(super) fn has_front_window(&self, sid: SuspendedId) -> bool {
        self.standin_place(sid)
            .is_some_and(|place| self.front_windows.values().any(|&p| p == place))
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
