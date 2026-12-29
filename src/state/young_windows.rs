//! Windows nobody has touched since their first placement. Nothing at map time
//! tells a splash screen from an app's main window, so a window that turns out
//! to be one has to leave no trace: while it is young and leads its app, the
//! app's next windows anchor where it anchored, not on it, and a stand-in slot
//! it adopted goes back to the app's next window when it goes away. Only one that
//! opened beside nothing has no anchor to pass on: the next window opens beside it.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Point, SERIAL_COUNTER};
use smithay::wayland::seat::WaylandFocus;

use driftwm::canvas::CanvasLoc;
use driftwm::window_ext::WindowExt;

use super::relaunch::RelaunchPlace;
use super::{DriftWm, StageWindow, SuspendedWindow};
use crate::surface_tree::focus_belongs_to_toplevel;

/// How long an untouched window stays young: a splash loading a project can
/// outlast several seconds, and a long grace costs little.
pub(crate) const YOUNG_GRACE: Duration = Duration::from_secs(30);

/// How long after its arrival a window's own app can't call the focus to it: it
/// asks once it has loaded, measured up to 4.3 s after the first frame.
pub(crate) const ARRIVAL_GRACE: Duration = Duration::from_secs(10);

/// When a window opened or took a stand-in's place. Apart from [`YoungWindow`],
/// as using the window doesn't end it.
struct Arrival(Cell<Instant>);

pub(super) fn note_arrival(window: &Window) {
    let now = Instant::now();
    window
        .user_data()
        .get_or_insert(|| Arrival(Cell::new(now)))
        .0
        .set(now);
}

pub(crate) fn just_arrived(window: &Window) -> bool {
    window
        .user_data()
        .get::<Arrival>()
        .is_some_and(|arrival| arrival.0.get().elapsed() < ARRIVAL_GRACE)
}

#[cfg(test)]
pub(crate) fn age_arrival_for_test(window: &Window, by: Duration) {
    let arrival = &window.user_data().get::<Arrival>().unwrap().0;
    arrival.set(arrival.get() - by);
}

#[derive(Debug)]
struct YoungWindow {
    placed_at: Instant,
    /// Placed while its app had no real window: the app's next windows anchor
    /// on [`Self::anchor`] instead of on it.
    leads: bool,
    /// What it was put beside, the anchor a redirect gave it, or its focus
    /// snapshot from map time.
    anchor: Option<StageWindow>,
    slot: Option<AdoptedSlot>,
}

/// The stand-in slot a young window adopted, as it stood before the adoption.
#[derive(Debug)]
struct AdoptedSlot {
    standin: Rc<SuspendedWindow>,
    /// The stand-in's body position.
    pos: CanvasLoc,
    place: RelaunchPlace,
    /// A window leading the app was placed fresh since the adoption: it stands
    /// beside the slot, so the slot stays lost.
    blocked: bool,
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

    /// Drop the records past the grace, so that the input paths skip their
    /// lookups again once the last placement is that old.
    fn prune(&mut self) {
        self.0.retain(|_, y| y.young());
    }
}

impl DriftWm {
    /// The user acted on `window`, so it is no longer young.
    pub fn touch_young_window(&mut self, window: &Window) {
        self.young_windows.0.remove(window);
    }

    /// [`Self::touch_young_window`] for the canvas window under the pointer.
    pub(crate) fn touch_young_window_under_pointer(&mut self) {
        self.young_windows.prune();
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
        self.young_windows.prune();
        if self.young_windows.0.is_empty() {
            return;
        }
        if let Some(window) = self.focus_root_window() {
            self.touch_young_window(&window);
        }
    }

    /// Start `window`'s youth at its first placement. `anchor` is where its app's
    /// next windows go; an adopter has a stand-in's slot instead and redirects
    /// nobody.
    pub(super) fn record_young_window(
        &mut self,
        window: &Window,
        root: &WlSurface,
        anchor: Option<StageWindow>,
        adopted: bool,
    ) {
        self.young_windows.prune();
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
                slot: None,
            },
        );
    }

    /// `window` was placed fresh rather than into a stand-in's slot. If it
    /// leads its app it stands beside wherever a slot of the app would come
    /// back: a young adopter of the app keeps its slot, and a slot already
    /// given back goes.
    pub(super) fn window_placed_fresh(&mut self, window: &Window) {
        let app_id = window.app_id_or_class().unwrap_or_default();
        if app_id.is_empty()
            || window.parent_surface().is_some()
            || window.is_modal()
            || window.is_widget()
            || self.app_has_real_window(window, &app_id)
        {
            return;
        }
        for (adopter, young) in &mut self.young_windows.0 {
            if let Some(slot) = &mut young.slot
                && adopter.app_id_or_class().as_deref() == Some(app_id.as_str())
            {
                slot.blocked = true;
            }
        }
        self.dismiss_returned_slots(&app_id);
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

    /// An adopter holds a stand-in's slot, so it redirects nobody. It keeps the
    /// stand-in, at its body position `pos`, to give back if it goes away young.
    pub(super) fn young_window_adopted(
        &mut self,
        window: &Window,
        standin: &Rc<SuspendedWindow>,
        pos: CanvasLoc,
    ) {
        let place = self.relaunch_place(standin.id);
        if let Some(young) = self.young_windows.0.get_mut(window) {
            young.leads = false;
            young.anchor = None;
            young.slot = place.map(|place| AdoptedSlot {
                standin: standin.clone(),
                pos,
                place,
                blocked: false,
            });
        }
    }

    /// Whether nobody has touched `window` since its placement, within the
    /// grace.
    pub(super) fn is_young(&self, window: &Window) -> bool {
        self.young_windows.get(window).is_some()
    }

    /// As `toplevel_destroyed` tears down `window`, give back the stand-in slot
    /// it adopted if it goes away young: it was a splash, and the app's next
    /// window is due in the slot. The same stand-in stands again in the
    /// window's place, its relaunch pending without a spawn. Returns whether it
    /// did, for the caller to end the teardown as after a suspend conversion.
    pub(crate) fn give_back_slot(&mut self, window: &Window, surface: &WlSurface) -> bool {
        let now = Instant::now();
        // Peeked, not taken: a refused give-back leaves them to the suspend
        // conversion.
        let marked = self
            .suspend_marks
            .get(&surface.id())
            .is_some_and(|mark| mark.deadline > now)
            || self
                .real_close_marks
                .get(&surface.id())
                .is_some_and(|deadline| *deadline > now);
        if marked || self.is_pinned(window) || self.root_hidden_by_deferred_adopt(surface) {
            return false;
        }
        let Some(slot) = self
            .young_windows
            .0
            .get_mut(window)
            .filter(|y| y.young())
            .and_then(|y| y.slot.take_if(|slot| !slot.blocked))
        else {
            return false;
        };
        let was_focused = self
            .window_focus_surface()
            .is_some_and(|t| focus_belongs_to_toplevel(&t.0, surface));
        // Crossfade the window over the stand-in taking its place, captured
        // ahead of the stage surgery.
        self.snapshot_closing_window(window, surface, None, Point::default(), true);
        // The element keeps its id through the replace, so the stand-in would
        // otherwise wear the adoption's chase.
        if let Some(id) = self.stage.id_of(window) {
            self.window_animations.remove(id);
            self.drop_resize_crossfade(id);
        }
        let sid = slot.standin.id;
        // The adoption's fade holds this same stand-in, which would draw it
        // twice.
        self.standin_fades.retain(|fade| fade.suspended.id != sid);
        self.release_fit_push(window);
        self.stage
            .convert(window, StageWindow::Suspended(slot.standin), slot.pos);
        self.raise_covered_front_windows();
        self.repend_relaunch(sid, slot.place);
        if was_focused {
            self.set_suspended_focus(sid, SERIAL_COUNTER.next_serial());
        }
        self.session_store_mark_dirty();
        true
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
