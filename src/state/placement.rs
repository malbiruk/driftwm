use std::collections::HashSet;

use smithay::desktop::Window;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::seat::WaylandFocus;

use driftwm::canvas::{CanvasLoc, Chrome};
use driftwm::layout::free_place::{free_distance, nearest_free_place};
use driftwm::layout::snap::SnapRect;
use driftwm::window_ext::WindowExt;

use super::fence::frame_of;
use super::{AUTO_PLACE_CLUSTER_THRESHOLD, DriftWm, StageWindow};

impl DriftWm {
    /// Spawn pos for `window_placement = "cursor"`: center the visual frame
    /// (titlebar + content + border) on the cursor, clamped to the active
    /// output's usable rect. Returns a content top-left.
    pub fn cursor_placement_pos(
        &self,
        window_size: Size<i32, Logical>,
        chrome: Chrome,
    ) -> Option<CanvasLoc> {
        // A locked session keeps *screen* coords in `current_location` (see
        // `SessionLockHandler::lock`), which read as canvas would spawn the
        // window at a position nobody pointed at. Fall back to centering.
        if self.session_lock.is_locked() {
            return None;
        }
        self.active_output()?;

        let pointer = self.seat.get_pointer()?;
        let cursor = pointer.current_location();

        // usable area is screen-local; convert to canvas coords.
        let usable = self.get_usable_area();
        let zoom = self.zoom();
        let camera = self.camera();
        let cx_min = camera.x + usable.loc.x as f64 / zoom;
        let cy_min = camera.y + usable.loc.y as f64 / zoom;
        let cx_max = camera.x + (usable.loc.x + usable.size.w) as f64 / zoom;
        let cy_max = camera.y + (usable.loc.y + usable.size.h) as f64 / zoom;

        // Target: visual frame center on cursor. Frame spans [loc.y - bar, loc.y + h],
        // so frame center = loc.y + (h - bar)/2  →  loc.y = cursor.y - h/2 + bar/2.
        // A border is symmetric and cancels out of the center; only the clamps
        // below have to know about it.
        let bar_f = chrome.bar as f64;
        let bw = chrome.border as f64;
        let raw_x = cursor.x - window_size.w as f64 / 2.0;
        let raw_y = cursor.y - window_size.h as f64 / 2.0 + bar_f / 2.0;

        // Clamp so the frame stays fully inside the usable canvas rect.
        // For oversized windows, .max() keeps the upper bound >= lower bound
        // (the top sticks at the usable edge; the bottom overflows).
        let max_x = (cx_max - window_size.w as f64 - bw).max(cx_min + bw);
        let max_y = (cy_max - window_size.h as f64 - bw).max(cy_min + bar_f + bw);
        let x = raw_x.clamp(cx_min + bw, max_x);
        let y = raw_y.clamp(cy_min + bar_f + bw, max_y);

        Some(CanvasLoc::rounded(Point::from((x, y))))
    }

    /// Spawn pos for `window_placement = "center"`: center the visual frame on
    /// the active output's align point. Also the seed cursor and auto placement
    /// fall back to when they find no spot. Returns a content top-left.
    pub(super) fn center_placement_pos(
        &self,
        size: Size<i32, Logical>,
        chrome: Chrome,
    ) -> CanvasLoc {
        let output = self
            .active_output()
            .filter(|o| self.space.output_geometry(o).is_some());
        if let Some(output) = output {
            // Seed under the align point, not the usable
            // center, so the spawn doesn't visibly slide
            // to the edge. The align point takes the zoom
            // the navigate lands at while the canvas
            // conversion keeps the current one: that makes
            // the two agree exactly when they already
            // match (the common case, and the only one
            // where no-pan is reachable — a zoom change
            // animates the camera regardless), and leaves
            // the `Center` default untouched at every zoom.
            let target_zoom =
                self.navigation_target_zoom(&output, self.config.zoom_reset_on_new_window);
            let align = self.align_point_on(&output, chrome, size, target_zoom);
            // A border is symmetric and cancels out of a
            // center; only the bar shifts it.
            let bar_f = chrome.bar as f64;
            let cam = self.camera();
            let z = self.zoom();
            CanvasLoc::rounded(Point::from((
                cam.x + align.x / z,
                cam.y + bar_f / 2.0 + align.y / z,
            ))) - Point::from((size.w / 2, size.h / 2))
        } else {
            CanvasLoc::rounded(self.config.home)
        }
    }

    /// Spawn pos for `window_placement = "auto"`: snap-place adjacent to the
    /// cluster of [`Self::auto_anchor`]. Returns a content top-left — stepped in
    /// from the frame `place_auto` picks, so it is the visual frame that snaps to
    /// the neighbor. `None` without an anchor or when no slot fits.
    ///
    /// `new_window` is excluded from anchor search and obstacle list. Without
    /// the skip we'd anchor the new window against itself, since by the time
    /// this runs `new_window` is already at the viewport center and front of
    /// `focus_history`.
    pub fn auto_placement_pos(
        &self,
        new_window: &Window,
        anchor: Option<&StageWindow>,
        new_size: Size<i32, Logical>,
        chrome: Chrome,
    ) -> Option<CanvasLoc> {
        let anchor = self.auto_anchor(new_window, anchor)?;
        self.place_adjacent_to(&anchor, new_window, new_size, chrome)
    }

    /// The element `new_window` opens beside with `window_placement = "auto"`.
    ///
    /// `anchor` is the focus snapshotted at `new_toplevel` time, used while it
    /// is *usable* — an eligible canvas element, visible enough that the user is
    /// plausibly working on its cluster. When it isn't (panned away, on another
    /// output, widget/pinned/fullscreen, or gone) the nearest element in view
    /// stands in for it, so a new window still joins what you are looking at.
    /// `None` when the user deliberately cleared focus by clicking empty canvas
    /// or when nothing in view qualifies.
    pub(super) fn auto_anchor(
        &self,
        new_window: &Window,
        anchor: Option<&StageWindow>,
    ) -> Option<StageWindow> {
        if let Some(focused) = anchor.filter(|a| self.usable_auto_anchor(a)) {
            return Some(focused.clone());
        }

        // Clicking empty canvas is a deliberate blank slate: honor it and let
        // the caller center. Any other unusable anchor falls back to view.
        if self.suppress_auto_anchor {
            return None;
        }

        self.nearest_auto_anchor(new_window)
    }

    /// Whether the focus snapshot `anchor` can anchor an auto placement: an
    /// eligible canvas element, visible enough that the user is plausibly
    /// working on its cluster.
    pub(super) fn usable_auto_anchor(&self, anchor: &StageWindow) -> bool {
        self.is_canvas_window(anchor)
            && self.window_visible_at_least(anchor, AUTO_PLACE_CLUSTER_THRESHOLD)
    }

    /// The element auto placement anchors to when the focus snapshot can't
    /// serve: the one nearest the viewport center among sufficiently visible
    /// canvas elements, suspended stand-ins included.
    fn nearest_auto_anchor(&self, placing: &Window) -> Option<StageWindow> {
        let origin = self.viewport_center_canvas();
        self.stage
            .windows()
            // Bottom→top reversed: `min_by` keeps the first minimum, so the
            // top-most of overlapping elements wins ties — the one the user
            // is looking at.
            .rev()
            .filter(|w| {
                // `placing` is already on the stage at the viewport center, so
                // without this skip it scores distance 0 and anchors itself;
                // `place_adjacent_to` then skips it while building rects, finds
                // no anchor, and the fallback silently no-ops.
                *w != placing
                    && self.is_canvas_window(*w)
                    && !self.awaiting_placement(w)
                    && self.window_visible_at_least(*w, AUTO_PLACE_CLUSTER_THRESHOLD)
            })
            .map(|w| {
                // Deliberately without `CenterNearest`'s closest-== origin
                // substitution (it exists there for a direction vector): using
                // it here would score an element spanning the center by its
                // distant center point, losing to a small one at the edge.
                let closest = self.element_closest_point(origin, w);
                let dist_sq = (closest.x - origin.x).powi(2) + (closest.y - origin.y).powi(2);
                (w, dist_sq)
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(w, _)| self.placement_anchor(w.clone()))
    }

    /// True while `w` is still parked on the viewport-center seed `new_toplevel`
    /// gave it (`map_pending`): a `size` window rule holds it there through a
    /// client roundtrip with real, fully-visible geometry, so it would otherwise
    /// score distance 0 and win the anchor with a rect it's about to leave.
    /// Stand-ins have no surface, so they're always eligible.
    pub(crate) fn awaiting_placement(&self, w: &StageWindow) -> bool {
        w.wl_surface()
            .is_some_and(|s| self.map_pending.contains_key(&*s))
    }

    /// Geometry-only placement of `placing` (content sized `new_size`, wearing
    /// `chrome`) adjacent to `anchor`'s snap cluster — a live window or a
    /// focused suspended stand-in — treating every other mapped window as an
    /// obstacle. Returns the content top-left in canvas coords, or `None` when
    /// `anchor` is ineligible or no slot fits.
    pub fn place_adjacent_to(
        &self,
        anchor: &StageWindow,
        placing: &Window,
        new_size: Size<i32, Logical>,
        chrome: Chrome,
    ) -> Option<CanvasLoc> {
        self.place_adjacent(
            anchor,
            placing,
            new_size,
            chrome,
            |_| true,
            |pos| self.slot_fits(pos, new_size, chrome),
        )
    }

    /// [`Self::place_adjacent_to`] on an anchor `placing` was redirected to:
    /// `young` stay obstacles but are never anchors on the way through the
    /// anchor's cluster.
    pub(super) fn place_adjacent_past(
        &self,
        anchor: &StageWindow,
        placing: &Window,
        new_size: Size<i32, Logical>,
        chrome: Chrome,
        young: &[Window],
    ) -> Option<CanvasLoc> {
        self.place_adjacent(
            anchor,
            placing,
            new_size,
            chrome,
            |w| !young.iter().any(|y| w == y),
            |pos| self.slot_fits(pos, new_size, chrome),
        )
    }

    /// [`Self::place_adjacent_to`] for `window`, which already has a place on
    /// the canvas: outside the canvas it takes any slot, as with no fence, or
    /// beside a cluster out there it would find none. It stays snapped, so
    /// `snap = false` elements are obstacles and never anchors.
    pub(crate) fn reflow_adjacent_to(
        &self,
        anchor: &StageWindow,
        window: &Window,
        new_size: Size<i32, Logical>,
        chrome: Chrome,
    ) -> Option<CanvasLoc> {
        let inside = self.stage.position_of(window).is_some_and(|loc| {
            self.frame_fits(loc, frame_of(chrome, super::configured_window_size(window)))
        });
        self.place_adjacent(
            anchor,
            window,
            new_size,
            chrome,
            StageWindow::takes_part_in_snapping,
            |pos| !inside || self.slot_fits(pos, new_size, chrome),
        )
    }

    /// Elements that `can_anchor` refuses block like any other but are never
    /// anchors; `anchor` itself always is one, or the search would have nowhere
    /// to start.
    fn place_adjacent(
        &self,
        anchor: &StageWindow,
        placing: &Window,
        new_size: Size<i32, Logical>,
        chrome: Chrome,
        can_anchor: impl Fn(&StageWindow) -> bool,
        fits: impl Fn((f64, f64)) -> bool,
    ) -> Option<CanvasLoc> {
        placing.wl_surface()?;

        // Widgets sit visually below windows (wallpaper-like) — neither
        // anchors nor obstacles for auto placement.
        let mut rects: Vec<driftwm::layout::auto_placement::Rect> = Vec::new();
        let mut eligible: HashSet<usize> = HashSet::new();
        let mut anchor_idx: Option<usize> = None;
        for w in self.stage.windows() {
            if w == placing {
                continue;
            }
            let widget = w
                .wl_surface()
                .and_then(|s| driftwm::config::applied_rule(&s))
                .is_some_and(|r| r.is_widget());
            let is_fs = self.is_window_fullscreen(w);
            // A window awaiting a deferred adopt occupies no visible ground: it
            // is not drawn where it sits and the flush moves it, so reserving
            // that ground would push the window being placed off into free
            // canvas for nothing.
            if widget || is_fs || self.is_pinned(w) || self.hidden_by_deferred_adopt(w) {
                continue;
            }
            let Some(loc) = self.stage.position_of(w) else {
                continue;
            };
            let size = w.geometry().size;
            let b = self.window_ssd_bar(w);
            let bw = self.element_border_width(w) as f64;
            let idx = rects.len();
            rects.push(driftwm::layout::auto_placement::Rect {
                x: loc.x() - bw,
                y: loc.y() - b as f64 - bw,
                w: size.w as f64 + 2.0 * bw,
                h: (size.h + b) as f64 + 2.0 * bw,
            });
            if w == anchor {
                anchor_idx = Some(idx);
                eligible.insert(idx);
            } else if can_anchor(w) {
                eligible.insert(idx);
            }
        }
        let anchor_idx = anchor_idx?;

        let frame = chrome.frame_size(new_size);
        let (new_w_f, new_h_f) = (frame.w as f64, frame.h as f64);

        let camera = self.camera();
        let zoom = self.zoom();
        let vc_screen = self.usable_center_screen();
        let vc = (camera.x + vc_screen.x / zoom, camera.y + vc_screen.y / zoom);

        let pos = driftwm::layout::auto_placement::place_auto_within(
            &rects,
            anchor_idx,
            &eligible,
            new_w_f,
            new_h_f,
            vc,
            self.config.snap_gap,
            fits,
        )?;

        // place_auto returns frame top-left (outside border, above title bar);
        // shift inward to content top-left.
        Some(chrome.content_loc(CanvasLoc::rounded(Point::from(pos))))
    }

    /// Whether a frame whose top-left the slot search offers at `pos` lies
    /// inside the fence.
    fn slot_fits(&self, pos: (f64, f64), size: Size<i32, Logical>, chrome: Chrome) -> bool {
        let loc = chrome.content_loc(CanvasLoc::rounded(Point::from(pos)));
        self.frame_fits(loc, frame_of(chrome, size))
    }

    /// The content top-left nearest to `seed` where the new window `placing`,
    /// of `frame` as [`frame_of`] gives it, covers no other window or stand-in,
    /// and is in no group if it had to move there. `None` when the fence leaves
    /// no such place.
    pub(super) fn free_place_near(
        &self,
        seed: CanvasLoc,
        placing: &Window,
        frame: Rectangle<f64, Logical>,
    ) -> Option<CanvasLoc> {
        let in_the_way: Vec<SnapRect> = self
            .stage
            .windows()
            .filter(|w| *w != placing && !self.awaiting_placement(w))
            .filter_map(|w| self.snap_rect_for(w))
            .collect();
        let bounds = self.fence_bounds().map(|fence| SnapRect {
            x_low: fence.left,
            x_high: fence.left.max(fence.right - frame.size.w),
            y_low: fence.top,
            y_high: fence.top.max(fence.bottom - frame.size.h),
        });
        let place = nearest_free_place(
            &in_the_way,
            frame.size.into(),
            (seed.to_f64() + frame.loc).into(),
            free_distance(self.config.snap_gap),
            bounds,
        )?;
        Some(CanvasLoc::rounded(Point::from(place) - frame.loc))
    }

    /// Placement for a new window that would otherwise land on top of a
    /// fullscreen window. Anchors to the fullscreen window's *saved*
    /// (pre-fullscreen) canvas rect so the new window tucks in beside it, off
    /// the fullscreen viewport — culled now, revealed cleanly on exit.
    ///
    /// Output-scoped: only fires when the output the window opens on, the
    /// pointer's, is the fullscreen one, so a window on a monitor you're actively
    /// using still places normally, whichever window holds the focus. `None` when
    /// there's no fullscreen window to tuck behind.
    pub fn fullscreen_background_pos(
        &self,
        new_window: &Window,
        new_size: Size<i32, Logical>,
        chrome: Chrome,
    ) -> Option<CanvasLoc> {
        let output = self.active_output()?;
        let fs = self.stage.fullscreen_on(&output.name())?;

        // Anchor rect = the fullscreen window's canvas home, reconstructed as a
        // frame rect (borders + SSD bar) exactly like `auto_placement_pos`.
        let fs_bw = fs
            .window
            .wl_surface()
            .map_or(0, |s| self.window_border_width(&s)) as f64;
        let fs_bar = self.window_ssd_bar(&fs.window);
        let anchor_rect = driftwm::layout::auto_placement::Rect {
            x: fs.saved_location.x() - fs_bw,
            y: fs.saved_location.y() - fs_bar as f64 - fs_bw,
            w: fs.saved_size.w as f64 + 2.0 * fs_bw,
            h: (fs.saved_size.h + fs_bar) as f64 + 2.0 * fs_bw,
        };

        let mut rects = vec![anchor_rect];
        let mut eligible: HashSet<usize> = HashSet::new();
        eligible.insert(0);

        for w in self.stage.windows() {
            if w == new_window || w == &fs.window {
                continue;
            }
            let widget = w
                .wl_surface()
                .and_then(|s| driftwm::config::applied_rule(&s))
                .is_some_and(|r| r.is_widget());
            if widget || self.is_window_fullscreen(w) || self.is_pinned(w) {
                continue;
            }
            let Some(loc) = self.stage.position_of(w) else {
                continue;
            };
            let size = w.geometry().size;
            let b = self.window_ssd_bar(w);
            let bw = self.element_border_width(w) as f64;
            let idx = rects.len();
            rects.push(driftwm::layout::auto_placement::Rect {
                x: loc.x() - bw,
                y: loc.y() - b as f64 - bw,
                w: size.w as f64 + 2.0 * bw,
                h: (size.h + b) as f64 + 2.0 * bw,
            });
            eligible.insert(idx);
        }

        let frame = chrome.frame_size(new_size);
        let (new_w_f, new_h_f) = (frame.w as f64, frame.h as f64);

        // Bias toward the fullscreen window's home center; its live location is
        // the fullscreen viewport, which is irrelevant to canvas placement.
        let vc = (
            anchor_rect.x + anchor_rect.w / 2.0,
            anchor_rect.y + anchor_rect.h / 2.0,
        );

        if let Some(pos) = driftwm::layout::auto_placement::place_auto_within(
            &rects,
            0,
            &eligible,
            new_w_f,
            new_h_f,
            vc,
            self.config.snap_gap,
            |pos| self.slot_fits(pos, new_size, chrome),
        ) {
            return Some(chrome.content_loc(CanvasLoc::rounded(Point::from(pos))));
        }

        // No adjacent slot: park it just below the fullscreen window's saved
        // home so it doesn't overlap where that window restores to on exit.
        let gap = self.config.snap_gap.round() as i32;
        Some(fs.saved_location + Point::from((0, fs.saved_size.h + gap)))
    }

    /// Walk a spawn position in title-bar-sized diagonal steps until it
    /// doesn't sit on top of an existing window. A pinned one doesn't count: it
    /// belongs to the screen. Under a fence a step that would carry `frame` out
    /// turns back on that axis, and the walk stops where it comes round to a spot
    /// and heading it already took: no spot within reach is free.
    pub fn cascade_position(
        &self,
        mut pos: CanvasLoc,
        skip: &Window,
        frame: Rectangle<f64, Logical>,
    ) -> CanvasLoc {
        let step = self.config.decorations.title_bar_height;
        let mut heading = Point::<i32, Logical>::from((step, step));
        let mut walked = Vec::new();
        loop {
            let dominated = self.stage.windows().any(|w| {
                w != skip
                    && !self.is_pinned(w)
                    && self.stage.position_of(w).is_some_and(|loc| {
                        (loc.x() - pos.x()).abs() <= 2.0 && (loc.y() - pos.y()).abs() <= 2.0
                    })
            });
            if !dominated {
                break pos;
            }
            if self.fence_bounds().is_some() {
                heading = self.turn_at_fence(pos, heading, frame);
                if walked.contains(&(pos, heading)) {
                    break pos;
                }
                walked.push((pos, heading));
            }
            // Far out a step can be finer than the float grid and leave the
            // position where it was; walking on would never get anywhere.
            let next = pos + heading;
            if next == pos {
                break pos;
            }
            pos = next;
        }
    }

    /// `heading`, reversed on each axis where a step from `pos` would carry
    /// `frame` out of the fence, and stopped on one where neither way fits.
    fn turn_at_fence(
        &self,
        pos: CanvasLoc,
        heading: Point<i32, Logical>,
        frame: Rectangle<f64, Logical>,
    ) -> Point<i32, Logical> {
        let fits = |step: (i32, i32)| self.frame_fits(pos + Point::from(step), frame);
        let x = [heading.x, -heading.x].into_iter().find(|&x| fits((x, 0)));
        let y = [heading.y, -heading.y].into_iter().find(|&y| fits((0, y)));
        Point::from((x.unwrap_or(0), y.unwrap_or(0)))
    }
}
