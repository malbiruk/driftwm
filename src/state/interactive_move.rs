//! The elements under a live interactive move grab: armed at grab install,
//! disarmed at unset. Arming also takes every viewport out of flight, since a
//! camera tick under the grab would drag the window from a motionless mouse.
//! Also answers the wider "under any live grab" question, which adds a client
//! resize, witnessed by its surface rather than by the move list.

use smithay::wayland::compositor::with_states;
use smithay::wayland::seat::WaylandFocus;

use crate::grabs::ResizeState;

use super::{ClusterMember, DriftWm, StageWindow};

impl DriftWm {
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

    /// Whether `element` is the target of a live move grab. Membership only —
    /// [`Self::element_under_interactive_grab`] is the wider question, since a
    /// client resize is witnessed by the surface rather than by this list.
    pub(crate) fn element_under_interactive_move(&self, element: &StageWindow) -> bool {
        self.interactive_move
            .contains(&ClusterMember::from_element(element))
    }

    /// An element mid-interactive-move or -resize is being driven by a live
    /// grab, so nothing may reposition it out from under that grab: adopting a
    /// window into a stand-in slot would be fought by the next motion (which
    /// snaps it back, with button-up reseeding the snap rect), and an animation
    /// entry would re-seed its leg on every motion and rubber-band behind the
    /// cursor. Unlike the durable fullscreen/pinned/widget/dialog carve-outs
    /// this is transient, so the relaunch caller stashes the adopt for the
    /// grab's release rather than dismissing.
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
