//! Smithay-free source of truth for window state: the window list, z-order,
//! per-window canvas position, focus history / MRU cycle, fullscreen
//! membership, pin-to-screen membership, and fit state. `DriftWm` wrapper
//! methods (`map_window` / `raise_window` / `unmap_window`) are the only way
//! to mutate it, and a debug end-of-tick check asserts its invariants.
//!
//! The stage never touches protocol state (configures, buffers, damage). It
//! answers queries and records decisions; the compositor applies the effects
//! (keyboard focus, camera moves, configure sends).

mod element;
#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;

pub use element::StageElement;

use crate::canvas::{CanvasLoc, PinEdge};
use crate::layout::snap::SnapRect;
use smithay::utils::{Logical, Point, Size};
use std::collections::BTreeMap;

/// Stable per-window handle, assigned once when a window is first mapped.
/// Survives position/z-order changes; never reused within a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ElementId(pub u64);

/// Fullscreen membership plus the pre-fullscreen geometry restored on exit.
/// The viewport half of fullscreen state (saved camera/zoom) stays on
/// `DriftWm`'s per-output state — *live* camera state is not stage domain.
/// [`FillSaved`] keeps to that rule with a snapshot derived from the camera
/// rather than the camera itself, and says there why the snapshot belongs here.
pub struct FullscreenEntry<W> {
    pub window: W,
    pub saved_location: CanvasLoc,
    pub saved_size: Size<i32, Logical>,
    /// How far the window sits from the origin its fullscreen parked the
    /// viewport at, so a client that commits smaller than the output is centred
    /// in it rather than pinned to its top-left corner. Zero for a client that
    /// takes the size it was offered.
    ///
    /// Held here rather than recomputed from live geometry because the position
    /// and this are one fact written twice: anything that derived it separately
    /// could read a size the position had not been moved for yet, and the
    /// parked-camera predicate subtracts it back out to recover the park.
    pub centre_offset: Point<i32, Logical>,
    /// The committed size the window entered fullscreen with, while it differs
    /// from what the entry offered and the client has not answered yet: for
    /// those frames the rect the pointer path hit-tests is the old size at the
    /// new position, and the pull holds off it. `None` once the centring pass
    /// has taken the answer, at whatever size the client commits.
    pub awaiting_size: Option<Size<i32, Logical>>,
}

/// Screen-space pin site for a window pinned to one output (the
/// `pinned_to_screen` rule or the pin toggle): output by name, plus the
/// output-relative top-left (Y-down, pre-zoom). Rendering, hit-testing, and
/// capture route through this instead of the camera transform.
#[derive(Clone, Debug, PartialEq)]
pub struct PinnedSite {
    pub output: String,
    pub screen_pos: Point<i32, Logical>,
    /// `None` for a pin that only keeps its top-left.
    pub edge: Option<HeldEdge>,
    /// From where and to where a monitor limited a pin without an edge. The first
    /// counts only while the pin still is at the second.
    pub limited: Option<(Point<i32, Logical>, Point<i32, Logical>)>,
}

/// The edge or corner a pinned window keeps its distance to. `screen_pos` is
/// worked out from it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeldEdge {
    pub edge: PinEdge,
    /// As a rule or the user's hand set it, in the numbers of a rule's
    /// `position`.
    pub distance: (i64, i64),
    /// The hand left the window partly off the monitor, so it is not limited
    /// to it.
    pub partly_off: bool,
}

/// The frame rects a snapped fit pushed its cluster between, `home` being the
/// pre-fit one. Kept so a close can put the cluster back after the window's own
/// geometry has stopped describing the fit — a disconnect drops its title bar
/// first, a fullscreen parks it elsewhere. A neighbour's push carries both
/// rects along.
#[derive(Clone, Copy, Debug)]
pub struct FitPush {
    pub fitted: SnapRect,
    pub home: SnapRect,
}

/// What an unfit hands back: the pre-fit size, and the whole way the fit moved
/// the window's centre, the fence's push and the whole-pixel camera's rounding
/// both. One value, so nothing can put the size back and leave the window where
/// the shift took it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FitSaved {
    pub size: Size<i32, Logical>,
    pub shift: Point<f64, Logical>,
}

impl From<Size<i32, Logical>> for FitSaved {
    fn from(size: Size<i32, Logical>) -> Self {
        Self {
            size,
            shift: Point::default(),
        }
    }
}

/// What a filled window has to be handed back: the pre-fill position an unfill
/// restores at the window's own size, the size the fill gave, plus the viewport
/// the fill grew inside so `center-window` can return to it. A neighbour's push
/// carries the whole record along.
///
/// That viewport rect is a canvas-space snapshot, not live camera state, and its
/// lifetime is exactly fill membership's — which is why it lives here rather
/// than on `DriftWm`: `clear_fill` is a stage method and cannot reach a second
/// half elsewhere, so each of its call sites would be a chance to desync.
pub struct FillSaved {
    pub pre_fill_position: CanvasLoc,
    /// What the window keeps when the fill ends without being undone (a move).
    pub filled_size: Size<i32, Logical>,
    /// The output's usable area in canvas coords at fill time — the `bounds`
    /// `compute_fill_geometry` grew inside. Inverts to the camera+zoom the fill
    /// was computed in.
    pub viewport_bounds: SnapRect,
    /// Name of the output `viewport_bounds` was measured against. A rect
    /// inverted through a different output's usable area yields a camera for a
    /// viewport nobody looked through, and shape alone can't tell two
    /// identically-sized monitors apart.
    pub viewport_output: String,
    /// Where the fill placed the window (`new_loc`) — the post-fill epoch, not
    /// `pre_fill_position`. The stored framing only describes the window at this
    /// position, so the restore rejects if it has moved.
    pub filled_at: CanvasLoc,
}

/// What a window goes back to, and what covers its own rect meanwhile.
#[derive(Default)]
struct Placement {
    /// The size the window has with nothing covering it, the one an unfit or an
    /// unfill hands back. Tracked separately from live geometry because some
    /// clients (Chromium) shrink their reported geometry after each sized
    /// configure.
    own_size: Option<Size<i32, Logical>>,
    /// The size the client drew at its last fit, fill or fullscreen entry out
    /// of its own rect: an exit it answers with this size keeps the corner the
    /// exit mapped it to. `None` when unknown.
    drawn_size: Option<Size<i32, Logical>>,
    layer: Layer,
}

/// One at a time: a fit or a fill moves the window off the rect the other's
/// record describes.
#[derive(Default)]
enum Layer {
    #[default]
    None,
    /// `push` is set by a snapped fit, which pushed its cluster.
    Fit {
        shift: Point<f64, Logical>,
        push: Option<FitPush>,
    },
    /// Unlike fit, fill restores position too — a filled window grows in
    /// place rather than centering, so the exact origin must round-trip.
    Fill(FillSaved),
}

impl Placement {
    fn fit_saved(&self) -> Option<FitSaved> {
        match self.layer {
            Layer::Fit { shift, .. } => self.own_size.map(|size| FitSaved { size, shift }),
            _ => None,
        }
    }
}

struct Entry<W> {
    window: W,
    id: ElementId,
    position: CanvasLoc,
    placement: Placement,
    /// `Some` while the window is pinned to an output's screen space.
    pinned: Option<PinnedSite>,
}

/// One entry's element plus its position and pin state, as yielded by
/// [`Stage::entries`].
pub struct StageEntry<'a, W> {
    pub window: &'a W,
    pub position: CanvasLoc,
    pub pinned: bool,
}

pub struct Stage<W: StageElement> {
    /// Z-order, bottom → top (matches `Space::elements`).
    entries: Vec<Entry<W>>,
    /// MRU focus history, front = most recently focused.
    focus_history: Vec<W>,
    /// Index into `focus_history` while an Alt-Tab cycle is in progress.
    cycle_state: Option<usize>,
    /// Fullscreen window per output, keyed by output name.
    fullscreen: BTreeMap<String, FullscreenEntry<W>>,
    next_id: u64,
}

impl<W: StageElement> Default for Stage<W> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            focus_history: Vec::new(),
            cycle_state: None,
            fullscreen: BTreeMap::new(),
            next_id: 0,
        }
    }
}

impl<W: StageElement> Stage<W> {
    pub fn new() -> Self {
        Self::default()
    }

    fn entry<Q>(&self, window: &Q) -> Option<&Entry<W>>
    where
        W: PartialEq<Q>,
    {
        self.entries.iter().find(|e| &e.window == window)
    }

    fn entry_mut<Q>(&mut self, window: &Q) -> Option<&mut Entry<W>>
    where
        W: PartialEq<Q>,
    {
        self.entries.iter_mut().find(|e| &e.window == window)
    }

    /// Insert `window` at the top of the z-order and set its position. A
    /// re-map moves and raises it again, a widget only past the widgets
    /// directly above it: widgets paint below the windows and the input
    /// hit-tests walk this order, so one raised past a window would take that
    /// window's input. A first map lands on top, since the window rule that
    /// makes a widget is not resolved yet.
    pub fn map(&mut self, window: impl Into<W>, position: impl Into<CanvasLoc>) {
        let window = window.into();
        let position = position.into();
        if let Some(idx) = self.entries.iter().position(|e| e.window == window) {
            let mut entry = self.entries.remove(idx);
            entry.position = position;
            let slot = if entry.window.is_widget() {
                self.entries[idx..]
                    .iter()
                    .position(|e| !e.window.is_widget())
                    .map_or(self.entries.len(), |above| idx + above)
            } else {
                self.entries.len()
            };
            self.entries.insert(slot, entry);
        } else {
            let id = ElementId(self.next_id);
            self.next_id += 1;
            self.entries.push(Entry {
                window,
                id,
                position,
                placement: Placement::default(),
                pinned: None,
            });
        }
    }

    /// Swap the element in `old`'s slot for `new`, preserving the z-order
    /// index, `ElementId`, and per-entry state (position, fit, pin, restore
    /// size). Deliberately a pure primitive: no raise, no focus-history or
    /// fullscreen reconciliation — the caller owns those (the old element may
    /// linger in the history/fullscreen until it does). No-op for an unknown
    /// `old`.
    pub fn replace<Q>(&mut self, old: &Q, new: W)
    where
        W: PartialEq<Q>,
    {
        // Catch a compound-adoption caller that forgot to remove the new
        // element's own entry first, at the call site rather than at the
        // end-of-tick invariant check.
        debug_assert!(
            !self.contains(&new),
            "replacement element already on the stage"
        );
        if let Some(e) = self.entries.iter_mut().find(|e| &e.window == old) {
            e.window = new;
        }
    }

    /// Swap `window` for the stand-in taking its place at `position`, in the
    /// same z-order slot and with the same `ElementId`. A stand-in has no
    /// focus-history standing, placement or pin.
    pub fn convert<Q>(&mut self, window: &Q, stand_in: W, position: impl Into<CanvasLoc>)
    where
        W: PartialEq<Q>,
    {
        self.drop_from_focus_history(window);
        if let Some(e) = self.entry_mut(window) {
            e.position = position.into();
            e.placement = Placement::default();
            e.pinned = None;
        }
        self.replace(window, stand_in);
    }

    /// Move an already-mapped window to the top of the z-order. No-op for
    /// unknown windows (mirrors `Space::raise_element`).
    pub fn raise<Q>(&mut self, window: &Q)
    where
        W: PartialEq<Q>,
    {
        if let Some(idx) = self.entries.iter().position(|e| &e.window == window) {
            let entry = self.entries.remove(idx);
            self.entries.push(entry);
        }
    }

    /// Remove a window everywhere: z-order, focus history (clamping any active
    /// cycle), and fullscreen.
    pub fn remove<Q>(&mut self, window: &Q)
    where
        W: PartialEq<Q>,
    {
        self.entries.retain(|e| &e.window != window);
        self.focus_history.retain(|w| w != window);
        self.clamp_cycle();
        self.fullscreen.retain(|_, fs| &fs.window != window);
    }

    /// Drop dead windows from the z-order. Mirrors `Space::refresh`'s element
    /// retention and, like it, leaves focus history untouched — dead history
    /// entries are purged by the destroy handlers.
    pub fn retain_alive(&mut self) {
        self.entries.retain(|e| e.window.is_alive());
    }

    /// Windows in z-order, bottom → top.
    pub fn windows(&self) -> impl DoubleEndedIterator<Item = &W> + ExactSizeIterator {
        self.entries.iter().map(|e| &e.window)
    }

    /// `windows()` with each element's position and pin state carried along, in
    /// the same order. Hit-test walks take this so the facts arrive with the
    /// element instead of costing a linear `entry` scan apiece.
    pub fn entries(
        &self,
    ) -> impl DoubleEndedIterator<Item = StageEntry<'_, W>> + ExactSizeIterator {
        self.entries.iter().map(|e| StageEntry {
            window: &e.window,
            position: e.position,
            pinned: e.pinned.is_some(),
        })
    }

    pub fn contains<Q>(&self, window: &Q) -> bool
    where
        W: PartialEq<Q>,
    {
        self.entry(window).is_some()
    }

    pub fn position_of<Q>(&self, window: &Q) -> Option<CanvasLoc>
    where
        W: PartialEq<Q>,
    {
        self.entry(window).map(|e| e.position)
    }

    pub fn id_of<Q>(&self, window: &Q) -> Option<ElementId>
    where
        W: PartialEq<Q>,
    {
        self.entry(window).map(|e| e.id)
    }

    pub fn window_by_id(&self, id: ElementId) -> Option<&W> {
        self.entries.iter().find(|e| e.id == id).map(|e| &e.window)
    }

    /// Raise `window`, then its descendants breadth-first, so each child ends
    /// up directly above its own parent without jumping over unrelated windows
    /// higher in the stack. Returns the raise order so the caller can apply
    /// per-window side effects (activation).
    pub fn raise_with_children(&mut self, window: &W) -> Vec<W> {
        let stack: Vec<W> = self.entries.iter().map(|e| e.window.clone()).collect();
        let order = subtree_raise_order(&stack, window, |child, parent| child.is_child_of(parent));
        for w in &order {
            self.raise(w);
        }
        order
    }

    /// Re-assert stacking classes: every non-widget window is raised (in
    /// current relative order) above any widget, then fullscreen windows go on
    /// top.
    pub fn enforce_stacking(&mut self) {
        let raised: Vec<W> = self
            .entries
            .iter()
            .filter(|e| !e.window.is_widget())
            .map(|e| e.window.clone())
            .collect();
        for w in &raised {
            self.raise(w);
        }
        let fullscreen: Vec<W> = self
            .fullscreen
            .values()
            .map(|fs| fs.window.clone())
            .collect();
        for w in &fullscreen {
            self.raise(w);
        }
    }

    /// Move `window` to the front of the MRU history. Eligibility (widgets,
    /// pinned, modals stay out) is the caller's business.
    pub fn push_focus(&mut self, window: &W) {
        self.focus_history.retain(|w| w != window);
        self.focus_history.insert(0, window.clone());
    }

    pub fn focus_history(&self) -> &[W] {
        &self.focus_history
    }

    /// Re-insert `window` into the focus history at `index` (clamped to the
    /// current length), restoring the MRU standing a compound adopt dropped when
    /// its `remove` cleared the old entry. No-op if already present.
    pub fn restore_focus_history_at(&mut self, window: &W, index: usize) {
        if self.focus_history.iter().any(|w| w == window) {
            return;
        }
        let idx = index.min(self.focus_history.len());
        self.focus_history.insert(idx, window.clone());
    }

    /// Remove `window` from the focus history, clamping any active cycle.
    /// Used by paths that exclude a still-live window from the cycle
    /// (pinning, widget rules).
    pub fn drop_from_focus_history<Q>(&mut self, window: &Q)
    where
        W: PartialEq<Q>,
    {
        self.focus_history.retain(|w| w != window);
        self.clamp_cycle();
    }

    /// Crash-path removal from the focus history by predicate (the surface is
    /// gone, so the caller can't always name the `W`). Clamps the cycle.
    pub fn remove_from_history_matching(&mut self, pred: impl Fn(&W) -> bool) {
        self.focus_history.retain(|w| !pred(w));
        self.clamp_cycle();
    }

    pub fn cycle_state(&self) -> Option<usize> {
        self.cycle_state
    }

    pub fn cancel_cycle(&mut self) {
        self.cycle_state = None;
    }

    /// Advance the MRU cycle one step (first step jumps to the previous
    /// window), skipping fullscreen windows. `focused` is the window holding
    /// keyboard focus, which decides where a fresh cycle starts. Returns the
    /// window to navigate to, or `None` when the history is empty or
    /// all-fullscreen.
    pub fn cycle_step<Q>(&mut self, backward: bool, focused: Option<&Q>) -> Option<W>
    where
        W: PartialEq<Q>,
    {
        if self.focus_history.is_empty() {
            return None;
        }
        let len = self.focus_history.len();
        let step = |i: usize| {
            if backward {
                (i + len - 1) % len
            } else {
                (i + 1) % len
            }
        };
        let mut idx = match self.cycle_state {
            Some(cur) => step(cur),
            // The head is normally the focused window, so a fresh cycle steps
            // past it. But focus can sit on a window the history never records
            // (pinned, widget), and then the head is already the window the
            // user wants back.
            None if focused
                .is_some_and(|f| !self.focus_history.first().is_some_and(|h| h == f)) =>
            {
                0
            }
            None => 1 % len,
        };
        // Bounded by `len` so an all-fullscreen history can't loop.
        let mut steps = 0;
        while steps < len
            && self
                .focus_history
                .get(idx)
                .is_some_and(|w| self.is_fullscreen(w))
        {
            idx = step(idx);
            steps += 1;
        }
        let window = self
            .focus_history
            .get(idx)
            .filter(|w| !self.is_fullscreen(*w))
            .cloned()?;
        self.cycle_state = Some(idx);
        Some(window)
    }

    /// End an Alt-Tab cycle: commit the selected window to the front of the
    /// history.
    pub fn end_cycle(&mut self) {
        let idx = self.cycle_state.take();
        if let Some(idx) = idx
            && let Some(window) = self.focus_history.get(idx).cloned()
        {
            self.focus_history.retain(|w| w != &window);
            self.focus_history.insert(0, window);
        }
    }

    fn clamp_cycle(&mut self) {
        if self.cycle_state.is_some() {
            if self.focus_history.is_empty() {
                self.cycle_state = None;
            } else if let Some(idx) = self.cycle_state.as_mut() {
                *idx = (*idx).min(self.focus_history.len() - 1);
            }
        }
    }

    pub fn set_fullscreen(
        &mut self,
        output: &str,
        window: impl Into<W>,
        saved_location: CanvasLoc,
        saved_size: Size<i32, Logical>,
    ) {
        self.fullscreen.insert(
            output.to_owned(),
            FullscreenEntry {
                window: window.into(),
                saved_location,
                saved_size,
                centre_offset: Point::default(),
                awaiting_size: None,
            },
        );
    }

    /// Record where the fullscreen window on `output` was moved to relative to
    /// its park. Paired with the [`Self::set_position`] that moved it — the two
    /// are one write and drift apart if separated.
    pub fn set_fullscreen_centre_offset(&mut self, output: &str, offset: Point<i32, Logical>) {
        if let Some(entry) = self.fullscreen.get_mut(output) {
            entry.centre_offset = offset;
        }
    }

    pub fn set_fullscreen_awaiting_size(&mut self, output: &str, size: Option<Size<i32, Logical>>) {
        if let Some(entry) = self.fullscreen.get_mut(output) {
            entry.awaiting_size = size;
        }
    }

    pub fn take_fullscreen(&mut self, output: &str) -> Option<FullscreenEntry<W>> {
        self.fullscreen.remove(output)
    }

    pub fn fullscreen_on(&self, output: &str) -> Option<&FullscreenEntry<W>> {
        self.fullscreen.get(output)
    }

    pub fn fullscreen_entries(&self) -> impl Iterator<Item = (&String, &FullscreenEntry<W>)> {
        self.fullscreen.iter()
    }

    pub fn has_fullscreen(&self) -> bool {
        !self.fullscreen.is_empty()
    }

    pub fn is_fullscreen<Q>(&self, window: &Q) -> bool
    where
        W: PartialEq<Q>,
    {
        self.fullscreen.values().any(|fs| &fs.window == window)
    }

    pub fn fullscreen_output_of<Q>(&self, window: &Q) -> Option<&str>
    where
        W: PartialEq<Q>,
    {
        self.fullscreen
            .iter()
            .find(|(_, fs)| &fs.window == window)
            .map(|(name, _)| name.as_str())
    }

    fn layer<Q>(&self, window: &Q) -> Option<&Layer>
    where
        W: PartialEq<Q>,
    {
        self.entry(window).map(|e| &e.placement.layer)
    }

    /// Mark `window` fit, saving what the eventual unfit hands back: the size
    /// becomes its own. A fill it had ends.
    pub fn set_fit<Q>(&mut self, window: &Q, saved: impl Into<FitSaved>)
    where
        W: PartialEq<Q>,
    {
        if let Some(e) = self.entry_mut(window) {
            let FitSaved { size, shift } = saved.into();
            e.placement.own_size = Some(size);
            e.placement.layer = Layer::Fit { shift, push: None };
        }
    }

    /// Record the cluster push of the snapped fit that made `window` fit.
    /// Cleared with fit membership.
    pub fn set_fit_push<Q>(&mut self, window: &Q, push: FitPush)
    where
        W: PartialEq<Q>,
    {
        if let Some(Layer::Fit { push: slot, .. }) =
            self.entry_mut(window).map(|e| &mut e.placement.layer)
        {
            *slot = Some(push);
        }
    }

    pub fn fit_push<Q>(&self, window: &Q) -> Option<FitPush>
    where
        W: PartialEq<Q>,
    {
        match self.layer(window) {
            Some(Layer::Fit { push, .. }) => *push,
            _ => None,
        }
    }

    pub fn is_fit<Q>(&self, window: &Q) -> bool
    where
        W: PartialEq<Q>,
    {
        matches!(self.layer(window), Some(Layer::Fit { .. }))
    }

    pub fn fit_saved<Q>(&self, window: &Q) -> Option<FitSaved>
    where
        W: PartialEq<Q>,
    {
        self.entry(window)?.placement.fit_saved()
    }

    /// `window` was told where to go: forget the size it drew at its last
    /// entry, and on a fit window take `fit_shift` as how far the fit now
    /// stands from that point, so the unfit centres there. The rest of the fit
    /// record stays.
    pub fn retarget<Q>(&mut self, window: &Q, fit_shift: Point<f64, Logical>)
    where
        W: PartialEq<Q>,
    {
        let Some(e) = self.entry_mut(window) else {
            return;
        };
        e.placement.drawn_size = None;
        if let Layer::Fit { shift, .. } = &mut e.placement.layer {
            *shift = fit_shift;
        }
    }

    /// Clear fit state, returning what it saved (the unfit path). The size
    /// stays the window's own.
    pub fn take_fit_saved<Q>(&mut self, window: &Q) -> Option<FitSaved>
    where
        W: PartialEq<Q>,
    {
        let placement = &mut self.entry_mut(window)?.placement;
        let saved = placement.fit_saved()?;
        placement.layer = Layer::None;
        Some(saved)
    }

    /// [`Self::take_fit_saved`]'s size alone, for the tests of the record's
    /// lifetime: no unfit may put the size back without the shift.
    #[cfg(test)]
    pub fn take_fit_saved_size<Q>(&mut self, window: &Q) -> Option<Size<i32, Logical>>
    where
        W: PartialEq<Q>,
    {
        self.take_fit_saved(window).map(|saved| saved.size)
    }

    pub fn clear_fit<Q>(&mut self, window: &Q)
    where
        W: PartialEq<Q>,
    {
        self.take_fit_saved(window);
    }

    /// Mark `window` filled from `own_size`, saving what an unfill and the view
    /// restore need (see [`FillSaved`]). Takes the struct so both locations
    /// arrive named — positionally they are the same type and swapping them is
    /// silent. A fit it had ends.
    pub fn set_fill<Q>(&mut self, window: &Q, own_size: Size<i32, Logical>, saved: FillSaved)
    where
        W: PartialEq<Q>,
    {
        if let Some(e) = self.entry_mut(window) {
            e.placement.own_size = Some(own_size);
            e.placement.layer = Layer::Fill(saved);
        }
    }

    pub fn is_fill<Q>(&self, window: &Q) -> bool
    where
        W: PartialEq<Q>,
    {
        matches!(self.layer(window), Some(Layer::Fill(_)))
    }

    /// The saved fill state while `window` is filled — the read half of
    /// [`Self::take_fill_saved`], for callers that only inspect it.
    pub fn fill_saved<Q>(&self, window: &Q) -> Option<&FillSaved>
    where
        W: PartialEq<Q>,
    {
        match self.layer(window) {
            Some(Layer::Fill(saved)) => Some(saved),
            _ => None,
        }
    }

    /// Clear fill state, returning what it saved (the unfill path). The
    /// pre-fill size stays the window's own.
    pub fn take_fill_saved<Q>(&mut self, window: &Q) -> Option<FillSaved>
    where
        W: PartialEq<Q>,
    {
        let layer = &mut self.entry_mut(window)?.placement.layer;
        match std::mem::take(layer) {
            Layer::Fill(saved) => Some(saved),
            other => {
                *layer = other;
                None
            }
        }
    }

    /// End `window`'s fill where it stands: the filled size becomes its own.
    pub fn clear_fill<Q>(&mut self, window: &Q)
    where
        W: PartialEq<Q>,
    {
        if let Some(saved) = self.take_fill_saved(window) {
            self.set_restore_size(window, saved.filled_size);
        }
    }

    /// Move `window`'s fit push and fill records by `by` when a neighbour's
    /// frame pushes it. The sizes and the output stay.
    pub fn translate_fit_and_fill<Q>(&mut self, window: &Q, by: Point<f64, Logical>)
    where
        W: PartialEq<Q>,
    {
        let Some(e) = self.entry_mut(window) else {
            return;
        };
        let shift = |r: &SnapRect| SnapRect {
            x_low: r.x_low + by.x,
            x_high: r.x_high + by.x,
            y_low: r.y_low + by.y,
            y_high: r.y_high + by.y,
        };
        match &mut e.placement.layer {
            Layer::Fit {
                push: Some(push), ..
            } => {
                push.fitted = shift(&push.fitted);
                push.home = shift(&push.home);
            }
            Layer::Fill(fill) => {
                fill.pre_fill_position = fill.pre_fill_position.moved_by(by);
                fill.filled_at = fill.filled_at.moved_by(by);
                fill.viewport_bounds = shift(&fill.viewport_bounds);
            }
            _ => {}
        }
    }

    /// The size `window` keeps if nothing undoes its layer: the filled one
    /// while filled, else its own.
    pub fn restore_size<Q>(&self, window: &Q) -> Option<Size<i32, Logical>>
    where
        W: PartialEq<Q>,
    {
        let e = self.entry(window)?;
        match &e.placement.layer {
            Layer::Fill(saved) => Some(saved.filled_size),
            _ => e.placement.own_size,
        }
    }

    /// The size `window` has with nothing covering it, whatever covers it now.
    pub fn own_size<Q>(&self, window: &Q) -> Option<Size<i32, Logical>>
    where
        W: PartialEq<Q>,
    {
        self.entry(window).and_then(|e| e.placement.own_size)
    }

    /// Record `window`'s own size, for a window nothing covers.
    pub fn set_restore_size<Q>(&mut self, window: &Q, size: Size<i32, Logical>)
    where
        W: PartialEq<Q>,
    {
        if let Some(e) = self.entry_mut(window) {
            e.placement.own_size = Some(size);
        }
    }

    pub fn drawn_size<Q>(&self, window: &Q) -> Option<Size<i32, Logical>>
    where
        W: PartialEq<Q>,
    {
        self.entry(window).and_then(|e| e.placement.drawn_size)
    }

    pub fn set_drawn_size<Q>(&mut self, window: &Q, size: Option<Size<i32, Logical>>)
    where
        W: PartialEq<Q>,
    {
        if let Some(e) = self.entry_mut(window) {
            e.placement.drawn_size = size;
        }
    }

    /// Set an entry's canvas position in place — no z-order change (unlike
    /// [`Self::map`], which raises). Used by suspend conversion to seat the
    /// stand-in at the recorded rect without disturbing its slot.
    pub fn set_position<Q>(&mut self, window: &Q, position: impl Into<CanvasLoc>)
    where
        W: PartialEq<Q>,
    {
        if let Some(e) = self.entry_mut(window) {
            e.position = position.into();
        }
    }

    pub fn set_restore_size_if_missing<Q>(&mut self, window: &Q, size: Size<i32, Logical>)
    where
        W: PartialEq<Q>,
    {
        if let Some(e) = self.entry_mut(window)
            && e.placement.own_size.is_none()
        {
            e.placement.own_size = Some(size);
        }
    }

    pub fn set_pin<Q>(&mut self, window: &Q, site: PinnedSite)
    where
        W: PartialEq<Q>,
    {
        if let Some(e) = self.entry_mut(window) {
            e.pinned = Some(site);
        }
    }

    pub fn take_pin<Q>(&mut self, window: &Q) -> Option<PinnedSite>
    where
        W: PartialEq<Q>,
    {
        self.entry_mut(window).and_then(|e| e.pinned.take())
    }

    pub fn pin_of<Q>(&self, window: &Q) -> Option<&PinnedSite>
    where
        W: PartialEq<Q>,
    {
        self.entry(window).and_then(|e| e.pinned.as_ref())
    }

    pub fn is_pinned<Q>(&self, window: &Q) -> bool
    where
        W: PartialEq<Q>,
    {
        self.entry(window).is_some_and(|e| e.pinned.is_some())
    }

    pub fn has_pinned(&self) -> bool {
        self.entries.iter().any(|e| e.pinned.is_some())
    }

    /// Pinned windows with their sites, in z-order bottom → top.
    pub fn pinned_windows(&self) -> impl Iterator<Item = (&W, &PinnedSite)> {
        self.entries
            .iter()
            .filter_map(|e| e.pinned.as_ref().map(|site| (&e.window, site)))
    }

    /// Assert structural invariants. Panics on violation — fix the stage bug,
    /// never lower the invariant. Membership checks are scoped to live
    /// windows: a dead window may linger in the focus history until its
    /// destroy handler runs.
    pub fn verify_invariants(&self) {
        let whole = |loc: CanvasLoc| {
            [loc.x(), loc.y()]
                .iter()
                .all(|v| v.is_finite() && v.fract() == 0.0)
        };
        for (i, e) in self.entries.iter().enumerate() {
            assert!(
                !self.entries[i + 1..].iter().any(|o| o.window == e.window),
                "duplicate window in z-order"
            );
            assert!(
                !self.entries[i + 1..].iter().any(|o| o.id == e.id),
                "duplicate element id"
            );
            assert!(
                whole(e.position),
                "window position {:?} is not whole and finite",
                e.position
            );
        }

        for (i, w) in self.focus_history.iter().enumerate() {
            assert!(
                !self.focus_history[i + 1..].contains(w),
                "duplicate window in focus history"
            );
            assert!(
                !w.is_alive() || self.contains(w),
                "live focus-history window missing from window list"
            );
        }

        if let Some(idx) = self.cycle_state {
            assert!(
                idx < self.focus_history.len(),
                "cycle index {idx} out of bounds (history len {})",
                self.focus_history.len()
            );
        }

        let mut seen_fullscreen: Vec<&W> = Vec::new();
        for (output, fs) in &self.fullscreen {
            assert!(
                !fs.window.is_alive() || self.contains(&fs.window),
                "live fullscreen window on {output} missing from window list"
            );
            assert!(
                fs.saved_size.w > 0 && fs.saved_size.h > 0,
                "fullscreen window on {output} has empty saved geometry"
            );
            assert!(
                whole(fs.saved_location),
                "fullscreen window on {output} has a saved location that is not whole and finite"
            );
            assert!(
                !seen_fullscreen.contains(&&fs.window),
                "window fullscreen on more than one output"
            );
            seen_fullscreen.push(&fs.window);
        }

        for e in &self.entries {
            let own_size_set = e.placement.own_size.is_some_and(|s| s.w > 0 && s.h > 0);
            if matches!(e.placement.layer, Layer::Fit { .. }) {
                assert!(own_size_set, "fit window has empty saved size");
            }
            if let Layer::Fill(saved) = &e.placement.layer {
                assert!(own_size_set, "fill window has empty saved size");
                // A degenerate viewport rect divides to an infinite zoom in
                // `fill_restore_view`, which rejects it — but a stored one is a
                // bug at the recording end, not something to discover later.
                assert!(
                    saved.viewport_bounds.x_high > saved.viewport_bounds.x_low
                        && saved.viewport_bounds.y_high > saved.viewport_bounds.y_low,
                    "fill window has an empty saved viewport rect"
                );
                assert!(
                    whole(saved.pre_fill_position) && whole(saved.filled_at),
                    "fill window has a saved position that is not whole and finite"
                );
            }
            if e.pinned.is_some() {
                assert!(
                    !self.focus_history.contains(&e.window),
                    "pinned window in focus history"
                );
                assert!(
                    !seen_fullscreen.contains(&&e.window),
                    "window both pinned and fullscreen"
                );
            }
        }
    }
}

/// Order in which to raise `target` and its descendants so each child ends up
/// directly above its own parent: `target` first, then descendants breadth-first,
/// leaving unrelated windows below the subtree untouched. `is_child(a, b)` reports
/// whether `a`'s parent is `b`. Already-visited windows are skipped, so cyclic
/// parent links still terminate.
pub fn subtree_raise_order<T>(stack: &[T], target: &T, is_child: impl Fn(&T, &T) -> bool) -> Vec<T>
where
    T: Clone + PartialEq,
{
    let mut order = vec![target.clone()];
    let mut i = 0;
    while i < order.len() {
        let parent = order[i].clone();
        for w in stack {
            if !order.contains(w) && is_child(w, &parent) {
                order.push(w.clone());
            }
        }
        i += 1;
    }
    order
}
