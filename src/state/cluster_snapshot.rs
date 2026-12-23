//! Cluster snapshots captured at drag/resize grab start: cluster membership
//! plus per-member offsets / classifications for the motion loop. Only reads
//! `stage`, `decorations`, and `config.snap_gap`.

use driftwm::canvas::CanvasLoc;
use driftwm::window_ext::WindowExt;
use smithay::{
    desktop::Window,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    },
    utils::{Logical, Point, Size},
    wayland::seat::WaylandFocus,
};
use std::collections::{HashMap, HashSet};

use crate::decorations::{DecorationKey, WindowDecoration};

use super::{DriftWm, PendingRecenter, StageWindow, SuspendedId};

/// A cluster member a grab holds across motion ticks. `PointerGrab`/`TouchGrab`
/// require `Send`, but `StageWindow` wraps a non-`Send` `Rc`, so a grab can't
/// store one directly. `Window` and `SuspendedId` are both `Send`; the grab
/// stores this and re-resolves it to a live `StageWindow` each tick (a member
/// closed mid-drag simply stops resolving).
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum ClusterMember {
    Client(Window),
    Suspended(SuspendedId),
}

impl ClusterMember {
    pub fn from_element(w: &StageWindow) -> Self {
        match w {
            StageWindow::Client(c) => Self::Client(c.clone()),
            StageWindow::Suspended(s) => Self::Suspended(s.id),
        }
    }

    /// Resolve back to the live stage element, or `None` if it left the stage.
    /// The `Client` arm checks *liveness* (`IsAlive`); the `Suspended` arm checks
    /// *stage presence* — two different notions, so this can't be collapsed into
    /// one uniform check.
    pub fn resolve(&self, stage: &driftwm::stage::Stage<StageWindow>) -> Option<StageWindow> {
        match self {
            Self::Client(w) => {
                smithay::utils::IsAlive::alive(w).then(|| StageWindow::Client(w.clone()))
            }
            Self::Suspended(id) => stage
                .windows()
                .filter_map(|w| w.suspended())
                .find(|s| s.id == *id)
                .map(|s| StageWindow::Suspended(s.clone())),
        }
    }
}

impl From<Window> for ClusterMember {
    fn from(w: Window) -> Self {
        Self::Client(w)
    }
}

impl From<SuspendedId> for ClusterMember {
    fn from(id: SuspendedId) -> Self {
        Self::Suspended(id)
    }
}

/// Cluster member (other than primary) captured at resize grab start.
/// Non-shifted members are stored too so the motion-time cascade can detect
/// post-shift overlap and pull them in.
///
/// `axis_x` / `axis_y` are `Some` for the *static* shift set (direct
/// neighbors of the primary's resized edge, plus downstream cluster
/// members). `None` means stationary unless cascade picks it up.
pub struct ClusterResizeMember {
    pub window: ClusterMember,
    pub initial_pos: CanvasLoc,
    pub initial_rect: driftwm::layout::snap::SnapRect,
    pub axis_x: Option<driftwm::layout::cluster::Side>,
    pub axis_y: Option<driftwm::layout::cluster::Side>,
}

impl ClusterResizeMember {
    /// A member is in the static-shift (exclude) set exactly when it has an
    /// axis classification; stationary members stay snap targets.
    pub fn is_shifted(&self) -> bool {
        self.axis_x.is_some() || self.axis_y.is_some()
    }
}

/// Frozen-at-grab-start cluster snapshot for `ResizeGrab`.
///
/// `members` holds every cluster member except primary. The snap-target
/// exclude set is the *static* shift set only (members with an axis
/// classification, see [`ClusterResizeMember::is_shifted`]) — stationary
/// members stay valid `snap_targets` so e.g. `A.right` can snap to a
/// still-life neighbor; grabs resolve it live via [`Self::exclude_set`].
pub struct ClusterResizeSnapshot {
    pub members: Vec<ClusterResizeMember>,
    /// Sticky bonds formed during push cascade. Once `(m, n)` is bonded, `n`
    /// tracks `m`'s leading edge ± gap unconditionally — including drag
    /// reversal past `n`'s initial position. Vec preserves insertion order
    /// for transitive chains (A→B before B→C). Persists until grab end.
    pub bonds: Vec<(usize, usize)>,
    /// O(1) dedup mirror of `bonds`.
    bonds_set: HashSet<(usize, usize)>,
    /// Primary's rect frozen at grab start, for primary-push encroachment.
    pub primary_rect: driftwm::layout::snap::SnapRect,
    /// Active resize edges as raw bitmask (top=1, bottom=2, left=4, right=8).
    /// Combined with `primary_rect` + current deltas, reconstructs the
    /// primary's current rect each frame.
    pub resize_edges: u32,
}

impl ClusterResizeSnapshot {
    /// Empty snapshot for single-window resize (no cluster members).
    pub fn empty() -> Self {
        Self {
            members: Vec::new(),
            bonds: Vec::new(),
            bonds_set: HashSet::new(),
            primary_rect: driftwm::layout::snap::SnapRect {
                x_low: 0.0,
                x_high: 0.0,
                y_low: 0.0,
                y_high: 0.0,
            },
            resize_edges: 0,
        }
    }

    /// The static-shift members resolved to live stage elements — the snap
    /// exclude set for the active resize. Rebuilt per tick since a grab can't
    /// hold `StageWindow`s.
    #[allow(clippy::mutable_key_type)]
    pub fn exclude_set(&self, stage: &driftwm::stage::Stage<StageWindow>) -> HashSet<StageWindow> {
        self.members
            .iter()
            .filter(|m| m.is_shifted())
            .filter_map(|m| m.window.resolve(stage))
            .collect()
    }

    /// Compute shifts, reposition every affected cluster member, and re-map
    /// the primary so it stays on top of its own cluster: to the top of the
    /// z-order, or of the widgets for a widget. Writes go through the stage
    /// (the map_window contract, inlined here because the grab owns this
    /// snapshot, not `DriftWm`). A member that moves takes its fit and fill
    /// records and the settle it owes in `pending_recenter` along.
    ///
    /// Returns the members whose *live* position actually changed this call
    /// (compared before each re-map, excluding the primary's z-raise re-map) —
    /// the interactive-resize blur bump and the animation take-down consume
    /// this. "Shifts non-empty" would over-report, bumping every tick of a held
    /// cascade.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_member_shifts(
        &mut self,
        stage: &mut driftwm::stage::Stage<crate::state::StageWindow>,
        pending_recenter: &mut HashMap<ObjectId, PendingRecenter>,
        primary: &StageWindow,
        initial_size: Size<i32, Logical>,
        new_w: i32,
        new_h: i32,
        gap: f64,
    ) -> Vec<StageWindow> {
        if self.members.is_empty() {
            return Vec::new();
        }
        let width_delta = new_w - initial_size.w;
        let height_delta = new_h - initial_size.h;
        let shifts = self.compute_shifts(stage, width_delta, height_delta, gap);

        let mut moved = Vec::new();
        for (i, (dx, dy)) in &shifts {
            let m = &self.members[*i];
            let Some(element) = m.window.resolve(stage) else {
                continue;
            };
            let new_pos = m.initial_pos + Point::from((*dx, *dy));
            let old_pos = stage.position_of(&element);
            if old_pos != Some(new_pos) {
                moved.push(element.clone());
            }
            // Delta from the position found here, not `initial_pos`: a drag
            // re-maps from `initial_pos` every tick.
            if let Some(old) = old_pos
                && old != new_pos
            {
                let by = new_pos - old;
                stage.translate_fit_and_fill(&element, by);
                if let Some(center) = element
                    .wl_surface()
                    .and_then(|s| pending_recenter.get_mut(&s.id()))
                    .and_then(|owed| owed.target_center.as_mut())
                {
                    *center += by;
                }
            }
            stage.map(element, new_pos);
        }

        if !shifts.is_empty()
            && let Some(cur) = stage.position_of(primary)
        {
            stage.map(primary.clone(), cur);
        }
        moved
    }

    /// Per-member translation vector for one motion tick. Wraps
    /// `resolve_cluster_shifts`, persisting newly-formed bonds across frames.
    /// `stage` resolves each member's liveness: a client dies with its surface,
    /// but a stand-in can also leave the stage mid-drag (dismissed via IPC or a
    /// keybind, or adopted by a relaunch), so both degrade to `DEAD_RECT` rather
    /// than ghost-push at their frozen rect.
    pub fn compute_shifts(
        &mut self,
        stage: &driftwm::stage::Stage<StageWindow>,
        width_delta: i32,
        height_delta: i32,
        gap: f64,
    ) -> HashMap<usize, (i32, i32)> {
        let (shifts, new_bonds) = self.resolve_shifts(stage, width_delta, height_delta, gap);
        for bond in new_bonds {
            if self.bonds_set.insert(bond) {
                self.bonds.push(bond);
            }
        }
        shifts
    }

    /// [`Self::compute_shifts`] without recording the bonds it forms, which it
    /// returns instead: for trying a size the grab may not take.
    pub fn resolve_shifts(
        &self,
        stage: &driftwm::stage::Stage<StageWindow>,
        width_delta: i32,
        height_delta: i32,
        gap: f64,
    ) -> driftwm::layout::cluster::ShiftsAndBonds {
        use driftwm::layout::cluster::{ResizeClassification, resolve_cluster_shifts};

        // Dead windows get a degenerate rect that can't overlap in cascade,
        // preventing ghost-rect collisions from mid-drag unmaps.
        const DEAD_RECT: driftwm::layout::snap::SnapRect = driftwm::layout::snap::SnapRect {
            x_low: f64::MAX / 2.0,
            x_high: f64::MAX / 2.0,
            y_low: f64::MAX / 2.0,
            y_high: f64::MAX / 2.0,
        };

        let classifications: Vec<ResizeClassification> = self
            .members
            .iter()
            .map(|m| {
                let alive = m.window.resolve(stage).is_some();
                ResizeClassification {
                    axis_x: if alive { m.axis_x } else { None },
                    axis_y: if alive { m.axis_y } else { None },
                    initial_rect: if alive { m.initial_rect } else { DEAD_RECT },
                }
            })
            .collect();

        // Reconstruct primary's current rect from frozen initial + active
        // edges + deltas, so phase 2.5 can push members.
        let mut p_cur = self.primary_rect;
        if self.resize_edges & 8 != 0 {
            p_cur.x_high += width_delta as f64;
        }
        if self.resize_edges & 4 != 0 {
            p_cur.x_low -= width_delta as f64;
        }
        if self.resize_edges & 2 != 0 {
            p_cur.y_high += height_delta as f64;
        }
        if self.resize_edges & 1 != 0 {
            p_cur.y_low -= height_delta as f64;
        }
        let primary = Some((self.primary_rect, p_cur));

        resolve_cluster_shifts(
            &classifications,
            width_delta,
            height_delta,
            gap,
            &self.bonds,
            primary,
        )
    }
}

/// Snapshot for a move drag: each cluster member (other than primary) with its
/// canvas offset from the primary. Members may be suspended stand-ins. The
/// grab converts these into `Send`-safe [`ClusterMember`]s and derives the
/// `snap_targets` exclude set from them each tick.
pub type ClusterDragSnapshot = Vec<(StageWindow, Point<f64, Logical>)>;

impl DriftWm {
    /// Snap target rects for all windows except `primary` and
    /// `cluster_excludes` (latter used during multi-window cluster drags to
    /// stop members snapping against each other). The targets are `primary`'s own
    /// class (see [`Self::snap_rects_for_layer`]); pinned and fullscreen windows
    /// are never snap targets (see `snap_rect_for`).
    #[allow(clippy::mutable_key_type)]
    pub fn snap_targets(
        &self,
        primary: &StageWindow,
        cluster_excludes: &HashSet<StageWindow>,
    ) -> (Vec<driftwm::layout::snap::SnapRect>, i32, i32) {
        let self_bar = self.window_ssd_bar(primary);
        let self_bw = self.element_border_width(primary);

        let others = self
            .snap_rects_for_layer(primary, false)
            .into_iter()
            .filter(|(w, _)| w != primary && !cluster_excludes.contains(w))
            .map(|(_, rect)| rect)
            .collect();
        (others, self_bar, self_bw)
    }

    /// The rects of the elements `primary` may align to: its own class only.
    /// Widgets are the class `widget = "movable"` hands to the pointer, and they snap
    /// to each other — a dragged panel docks to the bar beside it, while a widget
    /// never magnetises to an application window and a window never magnetises to
    /// a widget. `movable_only` narrows the list to what a drag can carry along,
    /// which is what a *cluster* wants: an immovable widget is a fine thing to
    /// snap to and a broken thing to be moved by one.
    pub fn snap_rects_for_layer(
        &self,
        primary: &StageWindow,
        movable_only: bool,
    ) -> Vec<(StageWindow, driftwm::layout::snap::SnapRect)> {
        // `snap = false` takes a window out of both directions: it has no neighbours,
        // and is nobody else's.
        if !primary.takes_part_in_snapping() {
            return Vec::new();
        }
        self.rects_in_layer(primary)
            .into_iter()
            .filter(|(w, _)| w.takes_part_in_snapping())
            .filter(|(w, _)| !movable_only || !w.widget_is_immovable())
            .collect()
    }

    /// The rects of `primary`'s class, itself and `snap = false` elements included.
    pub(crate) fn rects_in_layer(
        &self,
        primary: &StageWindow,
    ) -> Vec<(StageWindow, driftwm::layout::snap::SnapRect)> {
        let widgets = primary.is_widget();
        self.stage
            .windows()
            .filter(|w| w.is_widget() == widgets)
            .filter_map(|w| {
                self.snap_rect_for_with(w, widgets)
                    .map(|rect| (w.clone(), rect))
            })
            .collect()
    }

    /// Snap a dragged element's natural content top-left to nearby windows,
    /// mirroring the client move-grab magnetic snap. `primary` identifies the
    /// dragged element (its size + SSD bar + border set the snapped extent);
    /// `excludes` is its frozen cluster, kept out of the target set. Returns the
    /// snapped content top-left. Callers gate on `config.snap_enabled`; the
    /// suspended and client move grabs share this so their snap is identical.
    #[allow(clippy::mutable_key_type)]
    pub(crate) fn snap_move_location(
        &self,
        primary: &StageWindow,
        zoom: f64,
        natural: Point<f64, Logical>,
        snap: &mut driftwm::layout::snap::SnapState,
        excludes: &HashSet<StageWindow>,
    ) -> Point<f64, Logical> {
        use driftwm::layout::snap::{SnapParams, update_axis};

        let effective_distance = self.config.snap_distance / zoom;
        let effective_break = self.config.snap_break_force / zoom;
        let gap = self.config.snap_gap;
        let (others, self_bar, self_bw) = self.snap_targets(primary, excludes);
        let size = primary.geometry().size;

        // Inflate self's extent by `self_bw` on each side (and the SSD bar on
        // top) so the snap math operates on the same visible-frame coords as
        // `others`, which `window_snap_rect` already inflated.
        let extent_x = size.w as f64 + 2.0 * self_bw as f64;
        let extent_y = size.h as f64 + self_bar as f64 + 2.0 * self_bw as f64;
        let visual_x = natural.x - self_bw as f64;
        let visual_y = natural.y - self_bar as f64 - self_bw as f64;

        // Perpendicular ranges track the *visual* window, not the raw cursor:
        // a held-snapped axis can let the cursor drift by up to break_force
        // while the window stays pinned, which would otherwise spawn spurious
        // corner snaps on the other axis.
        let visual_y_for_perp = snap.y.as_ref().map_or(visual_y, |s| s.snapped_pos);
        let params_x = SnapParams {
            extent: extent_x,
            perp_low: visual_y_for_perp,
            perp_high: visual_y_for_perp + extent_y,
            horizontal: true,
            others: &others,
            gap,
            threshold: effective_distance,
            break_force: effective_break,
            same_edge: self.config.snap_corners,
            edge_center: self.config.snap_centers,
        };
        let final_visual_x = update_axis(&mut snap.x, &mut snap.cooldown_x, visual_x, &params_x);

        let visual_x_for_perp = snap.x.as_ref().map_or(visual_x, |s| s.snapped_pos);
        let params_y = SnapParams {
            extent: extent_y,
            perp_low: visual_x_for_perp,
            perp_high: visual_x_for_perp + extent_x,
            horizontal: false,
            others: &others,
            gap,
            threshold: effective_distance,
            break_force: effective_break,
            same_edge: self.config.snap_corners,
            edge_center: self.config.snap_centers,
        };
        let final_visual_y = update_axis(&mut snap.y, &mut snap.cooldown_y, visual_y, &params_y);

        Point::from((
            final_visual_x + self_bw as f64,
            final_visual_y + self_bar as f64 + self_bw as f64,
        ))
    }

    /// Every snappable element with its `SnapRect`, keyed by `StageWindow` so
    /// suspended stand-ins traverse `cluster_of` as ordinary members. Feeds
    /// `cluster_of` at drag start; BFS needs element identity, not surface.
    #[allow(clippy::mutable_key_type)]
    pub fn all_windows_with_snap_rects(
        &self,
    ) -> Vec<(StageWindow, driftwm::layout::snap::SnapRect)> {
        self.stage
            .windows()
            .filter_map(|w| self.snap_rect_for(w).map(|rect| (w.clone(), rect)))
            .collect()
    }

    /// Border + title-bar inflated `SnapRect` for any stage element. `None` for
    /// widgets / pinned / fullscreen / unmapped. Pinned and fullscreen windows
    /// live in screen space (a fullscreen window is parked at its output's
    /// camera origin), so they have no canvas snap rect — this excludes them
    /// from snapping, clustering, and all the viewport-relation queries built
    /// on top of it. A suspended stand-in's rect mirrors its live window's:
    /// body rect + `window_ssd_bar` strip + the global-default border, so other
    /// windows snap to it exactly as they would to the window it replaced.
    pub fn snap_rect_for(&self, w: &StageWindow) -> Option<driftwm::layout::snap::SnapRect> {
        self.snap_rect_for_with(w, false)
    }

    /// [`Self::snap_rect_for`] with the widget refusal liftable, for the widget
    /// layer's own snapping. Every other reader wants widgets absent: a relation
    /// to something no window may move is not one worth clustering, navigating or
    /// fitting over.
    fn snap_rect_for_with(
        &self,
        w: &StageWindow,
        widgets: bool,
    ) -> Option<driftwm::layout::snap::SnapRect> {
        if self.is_pinned(w) || self.is_window_fullscreen(w) {
            return None;
        }
        // A window held back for a deferred adopt is not drawn where it sits, so
        // it must not be snapped to, clustered with, or navigated against there
        // either — every relation built on this rect would be a relation to
        // something the user cannot see.
        if self.hidden_by_deferred_adopt(w) {
            return None;
        }
        match w {
            StageWindow::Client(c) => window_snap_rect(
                &self.stage,
                &self.decorations,
                &self.config.decorations,
                c,
                widgets,
            )
            .map(|(_, r)| r),
            StageWindow::Suspended(s) => {
                let chrome = self.suspended_chrome();
                Some(super::fit::snap_rect_at(
                    self.stage.position_of(w)?,
                    s.size.get(),
                    chrome.bar,
                    chrome.border,
                ))
            }
        }
    }

    /// Where an element's visible frame (border + SSD title bar + content) sits
    /// on the canvas — the *navigation* rect. Delegates to
    /// [`Self::snap_rect_for`] (stand-ins are snap targets too); kept as a
    /// named alias so navigation / IPC callsites read by intent.
    pub fn visual_frame_rect(&self, w: &StageWindow) -> Option<driftwm::layout::snap::SnapRect> {
        self.snap_rect_for(w)
    }

    /// Snapshot `w`'s current `SnapRect` into `stable_snap_rects`. Call on
    /// settled events: initial map, post-unfit recenter, a deferred
    /// adopt's reveal, the commit that settles a relaunch adopt to the size it
    /// configured, fit/unfit-snapped cluster members. Fit/unfit primaries are
    /// cached by those paths directly (configure not yet acked, so
    /// `geometry().size` would be wrong here). The cached rect outlives
    /// mid-teardown geometry changes and is consulted by
    /// `first_spatially_related_in_history`.
    pub fn refresh_stable_snap_rect(&mut self, w: &StageWindow) {
        let Some(rect) = self.snap_rect_for(w) else {
            return;
        };
        // A stand-in has no surface to key the cache on — and needs none: its
        // `snap_rect_for` is always live-correct (no configure lag to outlast).
        let Some(surface) = w.wl_surface() else {
            return;
        };
        self.stable_snap_rects.insert(surface.id(), rect);
    }

    /// Cache `window`'s stable snap rect at a rect it has been *configured* into
    /// rather than one built from `geometry()`, for the paths that place a
    /// window optimistically — a non-interactive resize, an adopt's owed-rect
    /// payoff. Their `geometry()` is still the pre-ack size, so
    /// [`Self::refresh_stable_snap_rect`] would pair the new position with the
    /// old dimensions.
    pub fn cache_stable_snap_rect(
        &mut self,
        window: &Window,
        loc: CanvasLoc,
        size: Size<i32, Logical>,
    ) {
        let Some(surface) = window.wl_surface() else {
            return;
        };
        let bar = self.window_ssd_bar(window);
        let bw = self.window_border_width(&surface);
        self.stable_snap_rects
            .insert(surface.id(), super::fit::snap_rect_at(loc, size, bar, bw));
    }

    /// Cache `w`'s stable snap rect where the user moved it: at the configured
    /// size while it owes a recenter, at the larger of configured and committed
    /// per axis while a sized configure is unanswered (a smaller one would read
    /// the answer as growth and the reflow would move the window), else at the
    /// committed size. Windows `snap_rect_for` refuses and stand-ins keep none.
    pub(crate) fn cache_moved_snap_rect(&mut self, w: &StageWindow) {
        let Some(window) = w.client().filter(|_| self.snap_rect_for(w).is_some()) else {
            return;
        };
        let owed = window
            .wl_surface()
            .is_some_and(|s| self.pending_recenter.contains_key(&s.id()));
        let committed = window.geometry().size;
        let configured = super::configured_window_size(window);
        let size = if owed {
            configured
        } else if super::answered_configured_size(window) {
            committed
        } else {
            Size::from((configured.w.max(committed.w), configured.h.max(committed.h)))
        };
        if let Some(loc) = self.stage.position_of(window) {
            self.cache_stable_snap_rect(window, loc, size);
        }
    }

    /// Snapshot the focused element's cluster for a move drag: each member with
    /// its canvas offset from the primary. Frozen at drag start — cluster
    /// membership and offsets are invariant over motion / snap / cross-output
    /// teleport. Members may include suspended stand-ins, which ride along at
    /// their fixed offset.
    //
    // `StageWindow` (like `Window`) hashes on pointer identity over an
    // interior-mutable payload; the lint's concern doesn't apply.
    #[allow(clippy::mutable_key_type)]
    pub fn cluster_snapshot_for_drag(
        &self,
        window: &StageWindow,
        primary_pos: CanvasLoc,
    ) -> ClusterDragSnapshot {
        let rects = self.snap_rects_for_layer(window, true);
        let component = driftwm::layout::cluster::cluster_of(window, &rects, self.config.snap_gap);

        let mut members = Vec::new();
        for m in component {
            if &m == window {
                continue;
            }
            let Some(pos) = self.stage.position_of(&m) else {
                continue;
            };
            let offset = pos - primary_pos;
            members.push((m, offset));
        }
        members
    }

    /// Snapshot focused window's cluster for a resize drag, classified against
    /// live committed geometry — what an interactive resize wants.
    pub fn cluster_snapshot_for_resize(
        &self,
        window: &StageWindow,
        edges: xdg_toplevel::ResizeEdge,
    ) -> ClusterResizeSnapshot {
        self.cluster_snapshot_for_resize_with_rects(
            window,
            edges,
            &self.snap_rects_for_layer(window, true),
        )
    }

    /// [`Self::cluster_snapshot_for_resize`] over a caller-supplied rect list, so
    /// the fit paths can classify against the pre-op primary rect their deltas
    /// are measured from rather than the size the client still commits.
    ///
    /// Three-step classification per active resize edge:
    ///   1. **Seed**: primary's direct neighbors on that edge.
    ///   2. **BFS expand**: through the full cluster graph, adding any
    ///      member whose rect is *downstream* of the primary's edge
    ///      (for Right: `m.x_low >= primary.x_high`).
    ///   3. Off-shift-set members are stored with `axis_x/axis_y = None` so
    ///      the motion-time cascade can still detect overlap with them.
    //
    // Same Arc-identity rationale as `cluster_snapshot_for_drag`.
    #[allow(clippy::mutable_key_type)]
    pub fn cluster_snapshot_for_resize_with_rects(
        &self,
        window: &StageWindow,
        edges: xdg_toplevel::ResizeEdge,
        rects: &[(StageWindow, driftwm::layout::snap::SnapRect)],
    ) -> ClusterResizeSnapshot {
        use crate::grabs::{has_bottom, has_left, has_right, has_top};
        use driftwm::layout::cluster::{Side, adjacent_side, cluster_of};
        use driftwm::layout::snap::SnapRect;

        // Every push comes through here, so a `snap = false` element is dropped
        // here, before the cluster is found: it neither moves nor links two others.
        let rects: Vec<(StageWindow, SnapRect)> = rects
            .iter()
            .filter(|(w, _)| w.takes_part_in_snapping())
            .cloned()
            .collect();
        let gap = self.config.snap_gap;
        let full = cluster_of(window, &rects, gap);

        // Primary's SnapRect for downstream filter; bail empty if absent
        // (widget, unmapped, `snap = false`).
        let Some(primary_rect) = rects.iter().find(|(w, _)| w == window).map(|(_, r)| *r) else {
            return ClusterResizeSnapshot::empty();
        };

        // Rect lookup keyed on cloned element identity — cheap.
        let rect_of: HashMap<StageWindow, SnapRect> =
            rects.iter().map(|(w, r)| (w.clone(), *r)).collect();

        let compute_shift_set = |side: Side| -> HashSet<StageWindow> {
            // Step 1: direct neighbors of primary on this side.
            let mut set: HashSet<StageWindow> = HashSet::new();
            let mut queue: std::collections::VecDeque<StageWindow> =
                std::collections::VecDeque::new();
            for (w, r) in &rects {
                if w == window {
                    continue;
                }
                if adjacent_side(&primary_rect, r, gap) == Some(side) {
                    set.insert(w.clone());
                    queue.push_back(w.clone());
                }
            }

            // Step 2: BFS the full cluster graph, adding downstream members.
            let is_downstream = |r: &SnapRect| -> bool {
                match side {
                    Side::Right => r.x_low >= primary_rect.x_high,
                    Side::Left => r.x_high <= primary_rect.x_low,
                    Side::Bottom => r.y_low >= primary_rect.y_high,
                    Side::Top => r.y_high <= primary_rect.y_low,
                }
            };

            while let Some(current) = queue.pop_front() {
                let Some(cur_rect) = rect_of.get(&current).copied() else {
                    continue;
                };
                for (w, r) in &rects {
                    if w == window || set.contains(w) || !full.contains(w) {
                        continue;
                    }
                    if adjacent_side(&cur_rect, r, gap).is_none() {
                        continue;
                    }
                    if !is_downstream(r) {
                        continue;
                    }
                    set.insert(w.clone());
                    queue.push_back(w.clone());
                }
            }

            set
        };

        let right_set = if has_right(edges) {
            compute_shift_set(Side::Right)
        } else {
            HashSet::new()
        };
        let left_set = if has_left(edges) {
            compute_shift_set(Side::Left)
        } else {
            HashSet::new()
        };
        let bottom_set = if has_bottom(edges) {
            compute_shift_set(Side::Bottom)
        } else {
            HashSet::new()
        };
        let top_set = if has_top(edges) {
            compute_shift_set(Side::Top)
        } else {
            HashSet::new()
        };

        // Members come from the FULL cluster — unshifted ones still ride
        // along so the cascade can reach them. The static-shift (exclude) set
        // is recovered later from each member's axis classification.
        let mut members = Vec::new();
        for m in full {
            if &m == window {
                continue;
            }
            let Some(initial_pos) = self.stage.position_of(&m) else {
                continue;
            };
            let Some(initial_rect) = rect_of.get(&m).copied() else {
                continue;
            };
            let axis_x = if right_set.contains(&m) {
                Some(Side::Right)
            } else if left_set.contains(&m) {
                Some(Side::Left)
            } else {
                None
            };
            let axis_y = if bottom_set.contains(&m) {
                Some(Side::Bottom)
            } else if top_set.contains(&m) {
                Some(Side::Top)
            } else {
                None
            };
            members.push(ClusterResizeMember {
                window: ClusterMember::from_element(&m),
                initial_pos,
                initial_rect,
                axis_x,
                axis_y,
            });
        }

        ClusterResizeSnapshot {
            members,
            bonds: Vec::new(),
            bonds_set: HashSet::new(),
            primary_rect,
            resize_edges: edges as u32,
        }
    }
}

/// `(surface, snap_rect)` for one window. Y-low includes title-bar height
/// for SSD windows; the rect is inflated by border_width on all four sides
/// so snap/cluster math operates on the visible footprint. `None` for
/// unmapped / surfaceless windows, and for widgets unless `widgets` is set
/// (the widget layer's own snapping, [`DriftWm::snap_rects_for_layer`]).
fn window_snap_rect(
    stage: &driftwm::stage::Stage<crate::state::StageWindow>,
    decorations: &HashMap<DecorationKey, WindowDecoration>,
    decoration_config: &driftwm::config::DecorationConfig,
    w: &Window,
    widgets: bool,
) -> Option<(WlSurface, driftwm::layout::snap::SnapRect)> {
    let surface = w.wl_surface()?.into_owned();
    let applied = driftwm::config::applied_rule(&surface);
    if !widgets && applied.as_ref().is_some_and(|r| r.is_widget()) {
        return None;
    }
    let loc = stage.position_of(w)?;
    let size = w.geometry().size;
    let bar = if decorations.contains_key(&DecorationKey::Surface(surface.id())) {
        decoration_config.title_bar_height
    } else {
        0
    };
    let mode = driftwm::config::effective_decoration_mode(
        applied.as_ref().and_then(|r| r.decoration.as_ref()),
        &decoration_config.default_mode,
    );
    let bw = driftwm::config::effective_border_width(applied.as_ref(), mode, decoration_config);
    Some((surface, super::fit::snap_rect_at(loc, size, bar, bw)))
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use driftwm::canvas::CanvasLoc;
    use driftwm::desktop_entry::AppIdentity;
    use driftwm::layout::cluster::Side;
    use driftwm::layout::snap::SnapRect;
    use driftwm::session::Origin;
    use driftwm::stage::Stage;
    use smithay::utils::Size;

    use super::{ClusterMember, ClusterResizeMember, ClusterResizeSnapshot};
    use crate::state::{StageWindow, SuspendedId, SuspendedWindow};

    fn stand_in(id: u64) -> StageWindow {
        StageWindow::Suspended(Rc::new(SuspendedWindow::new(
            SuspendedId(id),
            Size::from((100, 100)),
            AppIdentity {
                app_id: "app".into(),
                desktop_id: "app.desktop".into(),
                display_name: "App".into(),
            },
            Origin::Explicit,
            false,
        )))
    }

    /// A single member shifted along the right edge; primary parked far away so
    /// no primary-push interferes with the phase-1 static shift.
    fn snapshot_with_shifted_member(id: u64) -> ClusterResizeSnapshot {
        let mut snap = ClusterResizeSnapshot::empty();
        snap.members.push(ClusterResizeMember {
            window: ClusterMember::Suspended(SuspendedId(id)),
            initial_pos: CanvasLoc::from((0, 0)),
            initial_rect: SnapRect {
                x_low: 0.0,
                x_high: 100.0,
                y_low: 0.0,
                y_high: 100.0,
            },
            axis_x: Some(Side::Right),
            axis_y: None,
        });
        snap.primary_rect = SnapRect {
            x_low: 5000.0,
            x_high: 5100.0,
            y_low: 5000.0,
            y_high: 5100.0,
        };
        snap.resize_edges = 0;
        snap
    }

    #[test]
    fn dismissed_standin_member_degrades_to_dead_rect() {
        // Alive: the stand-in is on the stage, so its Right-axis classification
        // yields the static shift.
        let mut stage: Stage<StageWindow> = Stage::new();
        stage.map(stand_in(1), (0, 0));
        let shifts = snapshot_with_shifted_member(1).compute_shifts(&stage, 100, 0, 8.0);
        assert_eq!(
            shifts.get(&0),
            Some(&(100, 0)),
            "a live member takes its edge-delta shift"
        );

        // Dismissed mid-drag: no stage entry, so liveness resolves false and the
        // member drops to `DEAD_RECT` with no axis — no shift, no ghost push.
        let empty: Stage<StageWindow> = Stage::new();
        let shifts = snapshot_with_shifted_member(1).compute_shifts(&empty, 100, 0, 8.0);
        assert!(
            !shifts.contains_key(&0),
            "a dismissed stand-in no longer pushes as a ghost"
        );
    }
}
