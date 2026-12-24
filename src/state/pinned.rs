//! Screen-pinned windows: pinning and unpinning without a visual jump, keeping
//! each pin's canvas location in step with the fixed screen position it renders
//! at, and rehoming pins whose output changes or is unplugged.
//!
//! The canvas location is bookkeeping — rendering and hit-testing read
//! `screen_pos` — but it has to be re-anchored whenever the camera moves, or
//! the window drifts off its output and the visibility culls freeze it.

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::seat::WaylandFocus;

use driftwm::canvas::{
    CanvasLoc, Chrome, PinEdge, rel_i32, rule_to_screen_top_left, screen_top_left_to_rule,
};
use driftwm::stage::{HeldEdge, PinnedSite};

use super::window_animation::{AnimSpace, ContentPolicy, GeometryRole};
use super::{DriftWm, StageWindow, output_logical_size, output_state};

impl DriftWm {
    /// Pin `window` at the on-screen rect it is drawn at right now, on the
    /// output showing it. It keeps its distance to the edge its rule names, if
    /// any. No-op when it is already pinned; `Err` when there is no output to
    /// pin to.
    pub(crate) fn pin_window(&mut self, window: &Window) -> Result<(), String> {
        if self.stage.pin_of(window).is_some() {
            return Ok(());
        }
        let output = self.output_for_window(window);
        // The on-screen rect the window is drawn at right now, read before the
        // mutation flips which space "on screen" is derived from. At zoom != 1
        // the flip is a `1/z` scale jump anchored at the content-box top-left,
        // and this is the picture the new entry grows out of.
        let pre_pin = output
            .as_ref()
            .and_then(|output| self.window_screen_rect_on(window, output));
        // Pinning flips the chase space (canvas → screen); an in-flight entry
        // would keep a stale-space visual, so drop it — along with any parked
        // pan and stashed capture belonging to the transition it supersedes.
        self.cancel_window_animation(window);
        let edge = window
            .wl_surface()
            .and_then(|s| driftwm::config::applied_rule(&s))
            .and_then(|rule| rule.pinned_to_screen.edge());
        // The pin decides where the window lives from here on. One that holds
        // an edge keeps the recenter: it tells that the size drawn is still the
        // old one.
        if edge.is_none() {
            self.drop_owed_recenter(window);
        }
        // The cancel and the drop sit above this guard because the pre-pin rect
        // has to be read before the cancel; the guard only fails with no output
        // at all, where nothing was on screen to disturb.
        let Some(output) = output else {
            return Err("no output to pin to".to_string());
        };
        let Some(loc) = self.stage.position_of(window) else {
            return Err("window has no position".to_string());
        };
        let (camera, zoom) = {
            let os = output_state(&output);
            (os.camera, os.zoom)
        };
        let screen = driftwm::canvas::canvas_to_screen(
            driftwm::canvas::CanvasPos(loc.to_f64()),
            camera,
            zoom,
        )
        .0;
        let screen_pos = Point::from((rel_i32(screen.x.round()), rel_i32(screen.y.round())));
        let edge = edge.map(|edge| {
            // On the canvas a resize has placed the window for the size it asked
            // for, before the app draws it.
            let size = if super::owes_last_size(window) {
                super::configured_window_size(window)
            } else {
                self.pin_size(window)
            };
            measure_edge(
                edge,
                screen_pos,
                size,
                output_logical_size(&output),
                self.element_chrome(window),
            )
        });
        // Pinned windows are out of the focus cycle.
        self.stage.drop_from_focus_history(window);
        self.stage.set_pin(
            window,
            PinnedSite {
                output: output.name(),
                screen_pos,
                edge,
            },
        );
        // The entry chases `screen_pos` at the window's real size under zoom
        // 1, so a capture taken at zoom 0.5 grows into it from half size.
        if let Some(seed) = pre_pin {
            self.begin_geometry_animation_seeded(
                window,
                seed,
                AnimSpace::Screen(output.name()),
                None,
                GeometryRole::Normal,
                ContentPolicy::Cap,
                None,
            );
        }
        Ok(())
    }

    /// Return a pinned `window` to the canvas at the point its pin site maps to
    /// under the current camera, so nothing moves on screen. The re-map raises
    /// it, a widget no further than the windows; `activate` says whether it
    /// also takes the activated hint. No-op when the window isn't pinned.
    pub(crate) fn unpin_window(&mut self, window: &Window, activate: bool) {
        // Read rather than take: the pre-unpin rect below is the pinned picture.
        let Some(site) = self.stage.pin_of(window).cloned() else {
            return;
        };
        let output = self.output_by_name(&site.output);
        // The on-screen rect the window is drawn at right now, read before the
        // mutation flips which space "on screen" is derived from. At zoom != 1
        // the flip is a `1/z` scale jump anchored at the content-box top-left,
        // and this is the picture the new entry grows out of.
        let pre_unpin = output
            .as_ref()
            .and_then(|output| self.window_screen_rect_on(window, output));
        // Unpinning flips the chase space (screen → canvas); an in-flight entry
        // would keep a stale-space visual, so drop it — along with any parked
        // pan and stashed capture belonging to the transition it supersedes.
        self.cancel_window_animation(window);
        // The canvas location decides where the window lives from here on.
        self.drop_owed_recenter(window);
        self.stage.take_pin(window);
        if let Some(output) = output {
            // Convert the fixed screen position back to a canvas location at the
            // current camera/zoom — no visual jump.
            let (camera, zoom) = {
                let os = output_state(&output);
                (os.camera, os.zoom)
            };
            let canvas = CanvasLoc::rounded(
                driftwm::canvas::screen_to_canvas(
                    driftwm::canvas::ScreenPos(site.screen_pos.to_f64()),
                    camera,
                    zoom,
                )
                .0,
            );
            self.map_window(window.clone(), canvas, activate);
            // A zero-travel entry stays live and would chase the next move
            // (`msg move` right after `msg pin off`) into a slide; sub-pixel
            // gaps are rounding, not travel.
            let landed = self.window_screen_rect_on(window, &output);
            if let Some(screen) = pre_unpin
                && landed.is_none_or(|landed| {
                    let edges = |r: Rectangle<f64, Logical>| {
                        [r.loc.x, r.loc.y, r.loc.x + r.size.w, r.loc.y + r.size.h]
                    };
                    edges(screen)
                        .into_iter()
                        .zip(edges(landed))
                        .any(|(a, b)| (a - b).abs() >= 1.0)
                })
            {
                // Converting the pre-unpin screen rect back through the same
                // camera reproduces it exactly on the first frame; the chase
                // then runs it out to the canvas rect the camera magnifies by
                // `1/z`.
                let seed = Rectangle::new(
                    Point::from((
                        camera.x + screen.loc.x / zoom,
                        camera.y + screen.loc.y / zoom,
                    )),
                    Size::from((screen.size.w / zoom, screen.size.h / zoom)),
                );
                self.begin_geometry_animation_seeded(
                    window,
                    seed,
                    AnimSpace::Canvas,
                    None,
                    GeometryRole::Normal,
                    ContentPolicy::Cap,
                    None,
                );
            }
        }
    }

    /// Re-anchor each pinned window's canvas location to the point its fixed
    /// `screen_pos` currently maps to. Without this the loc freezes at placement
    /// and drifts off its output as the camera pans — triggering the
    /// visibility culls, which would freeze the pinned
    /// window at 0 FPS. Only the position is touched: this runs on every camera
    /// move, and a re-map would raise each pinned window to the top of the
    /// z-order every time, above windows the user put there — including one
    /// growing into the fullscreen a pinned window is on its way out of.
    /// Rendering and hit-testing still read `screen_pos`.
    pub(crate) fn sync_pinned_locs(&mut self) {
        if !self.stage.has_pinned() {
            return;
        }
        for (window, site) in self.pins() {
            let Some(output) = self.output_by_name(&site.output) else {
                continue;
            };
            let (camera, zoom) = {
                let os = output_state(&output);
                (os.camera, os.zoom)
            };
            let canvas = CanvasLoc::rounded(
                driftwm::canvas::screen_to_canvas(
                    driftwm::canvas::ScreenPos(site.screen_pos.to_f64()),
                    camera,
                    zoom,
                )
                .0,
            );
            self.stage.set_position(&window, canvas);
        }
    }

    fn pins(&self) -> Vec<(StageWindow, PinnedSite)> {
        self.stage
            .pinned_windows()
            .map(|(w, site)| (w.clone(), site.clone()))
            .collect()
    }

    /// The size the place of a pinned `window` is written for. One that leaves a
    /// fullscreen, fit or fill can go on committing the old size, even after the
    /// ack, so there it is the size asked for.
    fn pin_size(&self, window: &Window) -> Size<i32, Logical> {
        let owes_recenter = window
            .wl_surface()
            .is_some_and(|s| self.pending_recenter.contains_key(&s.id()));
        if owes_recenter {
            super::configured_window_size(window)
        } else {
            window.geometry().size
        }
    }

    /// Where the pin `site` of `window` belongs: at its distance from the edge
    /// it holds. `None` for one that holds none, or whose window has no size.
    fn seat_of(&self, window: &Window, site: &PinnedSite) -> Option<Point<i32, Logical>> {
        let output = self.output_by_name(&site.output)?;
        let size = self.pin_size(window);
        (size.w > 0 && size.h > 0).then_some(())?;
        Some(place_at_edge(
            site.edge?,
            size,
            output_logical_size(&output),
            self.element_chrome(window),
        ))
    }

    /// Put a pinned `window` that holds an edge back at its distance from it.
    /// Call it wherever the size, the frame or the monitor has changed.
    pub(crate) fn seat_pin(&mut self, window: &Window) {
        let Some(site) = self.stage.pin_of(window).cloned() else {
            return;
        };
        if let Some(screen_pos) = self.seat_of(window, &site)
            && screen_pos != site.screen_pos
        {
            self.stage
                .set_pin(window, PinnedSite { screen_pos, ..site });
            self.sync_pinned_locs();
            self.render.blur_geometry_generation += 1;
        }
    }

    /// Take the place the hand gave a pinned `window` as its distance from the
    /// edge it holds. Call it wherever a resize by hand has written `screen_pos`.
    pub(crate) fn measure_pin(&mut self, window: &Window) {
        if let Some(site) = self.stage.pin_of(window).cloned()
            && let Some(held) = site.edge
            && let Some(output) = self.output_by_name(&site.output)
        {
            let edge = Some(measure_edge(
                held.edge,
                site.screen_pos,
                self.pin_size(window),
                output_logical_size(&output),
                self.element_chrome(window),
            ));
            self.stage.set_pin(window, PinnedSite { edge, ..site });
        }
    }

    /// [`Self::measure_pin`] for a drag. A click is one too, so this does nothing
    /// while the window is where its distance puts it, which can be the limit of
    /// the monitor.
    pub(crate) fn measure_dragged_pin(&mut self, window: &Window) {
        if let Some(site) = self.stage.pin_of(window)
            && self.seat_of(window, site) != Some(site.screen_pos)
        {
            self.measure_pin(window);
        }
    }

    /// A pinned `window` has committed: it keeps its edge if its size changed,
    /// but under a drag its place is the pointer's.
    pub(crate) fn pinned_window_committed(&mut self, window: &Window) {
        if self.element_under_interactive_move(&StageWindow::Client(window.clone())) {
            self.measure_dragged_pin(window);
        } else {
            self.seat_pin(window);
        }
    }

    pub(super) fn seat_all_pins(&mut self) {
        for (window, _) in self.pins() {
            if let Some(window) = window.client() {
                self.seat_pin(window);
            }
        }
    }

    /// `output` has another size: its pins are placed for it, also one the hand
    /// left partly off it.
    pub(super) fn reseat_pins_on(&mut self, output: &Output) {
        let name = output.name();
        let await_mode = self.pending_mode_changes.contains_key(&name);
        output_state(output).pins_await_mode = await_mode;
        if await_mode {
            // This size doesn't last, and a pin without an edge would not come
            // back from the place it is limited to.
            self.seat_all_pins();
        } else {
            self.rebind_pins(output, |pinned_to| *pinned_to == name);
        }
    }

    /// Place the pins that waited for a queued mode. Call it when the queue has
    /// been worked off, whether the modes landed or not.
    pub(crate) fn reseat_waiting_pins(&mut self) {
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            if output_state(&output).pins_await_mode {
                self.reseat_pins_on(&output);
            }
        }
    }

    /// Asserts that every pin holding an edge is at its distance from it, but
    /// for one whose client still has to answer a size.
    #[cfg(debug_assertions)]
    pub(super) fn verify_pins(&self) {
        for (window, site) in self.stage.pinned_windows() {
            if let Some(window) = window.client()
                && !super::owes_last_size(window)
                && let Some(seat) = self.seat_of(window, site)
            {
                assert_eq!(site.screen_pos, seat, "pin off its place: {site:?}");
            }
        }
    }

    /// Move a screen-pinned window to `target`, keeping its on-screen position
    /// (clamped into the target output's bounds) or its distance to the edge it
    /// holds, and rebinding the pin to it. No-op if the window isn't pinned or
    /// is already on `target`.
    pub(crate) fn send_pinned_to_output(&mut self, window: &Window, target: &Output) {
        let Some(mut site) = self.stage.pin_of(window).cloned() else {
            return;
        };
        if site.output == target.name() {
            return;
        }
        let chrome = self.element_chrome(window);
        rebind(&mut site, target, self.pin_size(window), chrome);
        self.stage.set_pin(window, site);
        self.seat_pin(window);
        // A fit's unfit centres where the window was sent, as for a window on
        // the canvas.
        self.stage.retarget(window, Point::default());
        // Re-anchor the Space loc to the new output now — `sync_pinned_locs`
        // only fires on camera changes, which this rebind doesn't trigger, so
        // without it the window keeps its stale (off the new output) canvas loc
        // and gets culled until the next pan.
        self.sync_pinned_locs();
    }

    /// Reassign every pinned window whose output is no longer a live space
    /// output (it was unplugged) to `to`, clamping `screen_pos` into the new
    /// output's bounds. Covers both the multi-output unplug (output already
    /// unmapped) and the last-output reconnection (virtual placeholder swapped
    /// for the new monitor).
    pub fn reassign_orphaned_pinned(&mut self, to: &Output) {
        let live: Vec<String> = self.space.outputs().map(|o| o.name()).collect();
        self.rebind_pins(to, |pinned_to| !live.contains(pinned_to));
    }

    /// [`rebind`] to `to` every pin on an output whose name `takes` accepts.
    fn rebind_pins(&mut self, to: &Output, takes: impl Fn(&String) -> bool) {
        let mut moved = false;
        for (window, mut site) in self.pins() {
            // Stand-ins are never pinned.
            let Some(window) = window.client().filter(|_| takes(&site.output)) else {
                continue;
            };
            let chrome = self.element_chrome(window);
            rebind(&mut site, to, self.pin_size(window), chrome);
            self.stage.set_pin(window, site);
            self.seat_pin(window);
            moved = true;
        }
        if moved {
            // Re-anchor the Space loc to the output now — `sync_pinned_locs`
            // only fires on camera changes, which a hotplug doesn't guarantee, so
            // without this the window keeps its stale (off the output) canvas loc
            // and gets culled until the next pan.
            self.sync_pinned_locs();
            self.render.blur_geometry_generation += 1;
        }
        // A pin suspended by fullscreen (`fullscreen_return.pinned` on the
        // fullscreen output) is invisible to `stage.pinned_windows()`; rebind
        // it too, or fullscreen-exit restores the pin onto a dead output or off
        // a smaller one and the window strands there. Clamp against the
        // fullscreen entry's saved size — the window's current geometry is the
        // fullscreen viewport.
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            // A `fullscreen_return` without a stage entry is a divergence the
            // stage invariants assert against; don't paper over it here.
            let Some((saved_size, window)) = self
                .stage
                .fullscreen_on(&output.name())
                .map(|fs| (fs.saved_size, fs.window.clone()))
            else {
                continue;
            };
            // The chrome the window wears once the exit restores the pin: it has
            // none right now, which is why `element_chrome` is fullscreen-blind.
            let chrome = self.element_chrome(&window);
            let mut os = output_state(&output);
            if let Some(ret) = os.fullscreen_return.as_mut()
                && let Some(site) = ret.pinned.as_mut()
                && takes(&site.output)
            {
                rebind(site, to, saved_size, chrome);
            }
        }
    }

    /// True if `window` is pinned to an output's screen space.
    pub fn is_pinned<Q>(&self, window: &Q) -> bool
    where
        StageWindow: PartialEq<Q>,
    {
        self.stage.is_pinned(window)
    }
}

/// Bind a pin to the monitor `to`, which can be its own in another size. One
/// that holds an edge keeps its distance and is placed by [`DriftWm::seat_pin`];
/// any other keeps its place, clamped.
fn rebind(site: &mut PinnedSite, to: &Output, size: Size<i32, Logical>, chrome: Chrome) {
    site.output = to.name();
    match &mut site.edge {
        Some(held) => held.partly_off = false,
        None => {
            site.screen_pos =
                clamp_pin_frame(site.screen_pos, size, output_logical_size(to), chrome);
        }
    }
}

/// The content top-left of a window of `content_size` that holds an edge, its
/// whole *visual frame* on the output unless the hand left it partly off. A
/// frame larger than the output is at its edge and overflows on the other side.
pub(super) fn place_at_edge(
    held: HeldEdge,
    content_size: Size<i32, Logical>,
    output_size: Size<i32, Logical>,
    chrome: Chrome,
) -> Point<i32, Logical> {
    let frame_size = chrome.frame_size(content_size);
    let at = |(x, y)| rule_to_screen_top_left(x, y, frame_size, output_size, Some(held.edge));
    let mut frame = at(held.distance);
    if !held.partly_off {
        let touching = at((0, 0));
        let limited = |v: i32, touching: i32, room: i32| match room {
            0.. => v.clamp(0, room),
            _ => touching,
        };
        frame.x = limited(frame.x, touching.x, output_size.w - frame_size.w);
        frame.y = limited(frame.y, touching.y, output_size.h - frame_size.h);
    }
    chrome.content_loc(frame)
}

/// Inverse of [`place_at_edge`].
fn measure_edge(
    edge: PinEdge,
    screen_pos: Point<i32, Logical>,
    content_size: Size<i32, Logical>,
    output_size: Size<i32, Logical>,
    chrome: Chrome,
) -> HeldEdge {
    let (x, y) = screen_top_left_to_rule(
        chrome.frame_loc(screen_pos),
        chrome.frame_size(content_size),
        output_size,
        Some(edge),
    );
    let mut held = HeldEdge {
        edge,
        distance: (x.into(), y.into()),
        partly_off: false,
    };
    held.partly_off = place_at_edge(held, content_size, output_size, chrome) != screen_pos;
    held
}

/// Clamp a pin so its whole *visual frame* stays on an output of `output_size`.
/// Clamping the frame rather than the content is what keeps a rehome from
/// pushing a title bar off the top edge.
///
/// Takes and returns the content top-left, the form `PinnedSite::screen_pos`
/// stores, so no caller has to remember which space it is handing over — one
/// that inflated only the position and not the size would compile and silently
/// displace the pin by the whole chrome.
///
/// An output too small for the frame parks the frame's top-left at the origin and
/// lets the rest overflow, matching the placement clamp's `.max(0)`.
pub(crate) fn clamp_pin_frame(
    screen_pos: Point<i32, Logical>,
    content_size: Size<i32, Logical>,
    output_size: Size<i32, Logical>,
    chrome: driftwm::canvas::Chrome,
) -> Point<i32, Logical> {
    let frame_size = chrome.frame_size(content_size);
    let frame = chrome.frame_loc(screen_pos);
    chrome.content_loc(Point::from((
        frame.x.clamp(0, (output_size.w - frame_size.w).max(0)),
        frame.y.clamp(0, (output_size.h - frame_size.h).max(0)),
    )))
}
