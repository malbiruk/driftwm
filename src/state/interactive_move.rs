//! The targets of every live move grab and of a stand-in's resize grab, armed
//! at grab install and disarmed at unset. Arming stops every camera flight;
//! the last disarm lands the view moves held back meanwhile. Also answers the
//! wider "under any live grab" question, which adds a client resize, witnessed
//! by its surface.

use driftwm::canvas::{CanvasPos, canvas_to_screen};
use smithay::input::pointer::GrabStartData;
use smithay::output::Output;
use smithay::wayland::compositor::with_states;
use smithay::wayland::seat::WaylandFocus;

use crate::grabs::{MoveGrab, ResizeState};

use super::{ClusterMember, DriftWm, StageWindow, output_state};

impl DriftWm {
    /// The grab that moves `element` from `start`: in screen space on its pin's
    /// output for a pinned window, else on `output`'s canvas, carrying its snap
    /// cluster when `cluster`. Every lookup comes before the arm, so `None`
    /// leaves nothing behind. Raising, focusing and installing are the caller's.
    pub(crate) fn begin_move(
        &mut self,
        element: &StageWindow,
        start: GrabStartData<DriftWm>,
        output: Option<Output>,
        cluster: bool,
    ) -> Option<MoveGrab> {
        let target = ClusterMember::from_element(element);
        if let Some(site) = self.stage.pin_of(element).cloned() {
            let output = self.output_by_name(&site.output)?;
            let (camera, zoom) = {
                let os = output_state(&output);
                (os.camera, os.zoom)
            };
            let cursor_screen = canvas_to_screen(CanvasPos(start.location), camera, zoom).0;
            let grab_offset = site.screen_pos.to_f64() - cursor_screen;
            self.arm_interactive_move(&target);
            return Some(MoveGrab::new_pinned(start, target, output, grab_offset));
        }
        let origin = self.stage.position_of(element)?;
        let output = output?;
        let members = if cluster {
            self.cluster_snapshot_for_drag(element, origin)
        } else {
            Vec::new()
        };
        self.arm_interactive_move(&target);
        Some(MoveGrab::new(start, target, origin, output, members))
    }

    /// Take every output's viewport out of flight — camera target, zoom target,
    /// zoom anchor and momentum — and record `target` as under a fresh
    /// interactive move grab. Called at grab install (not first motion) so a
    /// press-and-hold with no motion is still guarded. Only the bookkeeping half
    /// is balanced by `disarm_interactive_move` on grab unset; the cancel is a
    /// one-way snapshot of the moment the grab took over.
    pub fn arm_interactive_move<T: Clone + Into<ClusterMember>>(&mut self, target: &T) {
        // The grab measures its delta against a frozen canvas anchor, and a
        // camera tick warps the pointer synchronously into it — so a flight the
        // grab did not cause would drag the window from a motionless mouse.
        // Stopping momentum drops the pan samples behind it too, which is what
        // we want: a drag decided mid-swipe must not inherit that swipe's fling.
        self.cancel_animations_everywhere();
        self.interactive_move.push(target.clone().into());
    }

    /// Drop one `target` entry armed by `arm_interactive_move`. Removes a single
    /// occurrence so overlapping pointer/touch moves stay balanced. Mirroring
    /// the arm's cancel, the last one out hands back the view moves the grab
    /// held off.
    pub fn disarm_interactive_move<T: Clone + Into<ClusterMember>>(&mut self, target: &T) {
        let target = target.clone().into();
        if let Some(i) = self.interactive_move.iter().position(|m| *m == target) {
            self.interactive_move.remove(i);
        }
        self.flush_deferred_views();
        self.schedule_deferred_adoptions();
    }

    /// Whether `element` is in `interactive_move` —
    /// [`Self::element_under_interactive_grab`] is the wider question, since a
    /// client resize is witnessed by the surface rather than by this list.
    pub(crate) fn element_under_interactive_move(&self, element: &StageWindow) -> bool {
        self.interactive_move
            .contains(&ClusterMember::from_element(element))
    }

    /// An element mid-interactive-move or -resize is being driven by a live
    /// grab, so nothing may reposition it out from under that grab: adopting a
    /// window into a stand-in slot would be fought by the next motion (which
    /// snaps it back, with the grab's end reseeding the snap rect), and an
    /// animation entry would re-seed its leg on every motion and rubber-band
    /// behind the cursor. Unlike the durable fullscreen/pinned/widget/dialog
    /// carve-outs this is transient, so the relaunch caller stashes the adopt
    /// for the grab's release rather than dismissing.
    pub(crate) fn element_under_interactive_grab(&self, element: &StageWindow) -> bool {
        if self.element_under_interactive_move(element) {
            return true;
        }
        // The resize half is a client-side protocol state, so it answers for
        // clients only; a stand-in's resize grab is compositor-side.
        element.wl_surface().is_some_and(|surface| {
            with_states(&surface, |states| {
                !matches!(
                    *states
                        .data_map
                        .get_or_insert(|| std::cell::RefCell::new(ResizeState::Idle))
                        .borrow(),
                    ResizeState::Idle
                )
            })
        })
    }
}
