use smithay::{
    desktop::Window,
    input::keyboard::Layout,
    reexports::wayland_server::Resource,
    utils::{Logical, Point, Size},
    wayland::seat::WaylandFocus,
};

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt;

use crate::state::{DriftWm, HomeReturn, NavZoom, RevealPan, StageWindow, ZoomAnimationAnchor};
use driftwm::canvas::{self, CanvasLoc};
use driftwm::config::{Action, Direction, LayoutSwitch, Modifiers, SendEvents, TrackpadState};
use driftwm::window_ext::WindowExt;

/// Use the focused window as the cone-search origin only when it's fully
/// inside the viewport (or, too big for that, shown as fully as it fits). Any
/// other clipping → search from viewport center instead (cone can still return
/// the focused window if it's the nearest in that direction, which is useful
/// for snapping back to a partially-visible focused window).
const NEAREST_ANCHOR_THRESHOLD: f64 = 1.0;

/// A directional-search hit: a canvas element, or a bare `navigation.anchors`
/// point.
#[derive(Clone, PartialEq)]
enum NavTarget {
    Window(StageWindow),
    Anchor(Point<f64, Logical>),
}

impl DriftWm {
    /// The cone search shared by `center-nearest` and `focus-nearest`: the
    /// nearest canvas element or `navigation.anchors` point in `dir`, searched
    /// from the focused element when in view, else the viewport center — both
    /// judged where the view lands.
    fn nearest_in_direction(
        &self,
        dir: &Direction,
        was_fullscreen: Option<&Window>,
    ) -> Option<NavTarget> {
        // Focus intent, not seat focus: a focused stand-in holds no
        // keyboard focus but anchors the search like any other element.
        let focused = self.focused_anchor_element().filter(|e| !self.is_pinned(e));

        // A step taken while the last one's pan is under way searches from
        // where that pan lands: at the frame it is on, the window it is
        // revealing is still clipped and would be found again.
        let (camera, zoom) = self.landing_view();

        // Anchor the directional search to the just-exited fullscreen
        // window (wherever the restored view placed it) — otherwise the
        // anchor falls back to a corner/offscreen spot and the swipe
        // finds nothing.
        let anchor = was_fullscreen
            .cloned()
            .map(StageWindow::Client)
            .or_else(|| {
                // A window too big for the view never reads as fully visible;
                // searched for from the viewport center it would be the
                // nearest hit again and again.
                focused.filter(|e| {
                    self.window_visible_at_least_at(e, camera, zoom, NEAREST_ANCHOR_THRESHOLD)
                        || self.window_shown_as_fully_at(e, camera, zoom)
                })
            });

        let (origin, skip) = if let Some(ref elem) = anchor {
            (self.nav_center(elem), Some(NavTarget::Window(elem.clone())))
        } else {
            let vc = self.usable_center_screen();
            (
                Point::from((camera.x + vc.x / zoom, camera.y + vc.y / zoom)),
                None,
            )
        };

        // Candidates are every canvas element, stand-ins included, so a
        // directional swipe can land on one and Enter relaunches it.
        let windows = self
            .stage
            .windows()
            .filter(|w| self.is_canvas_window(*w))
            .map(|w| {
                let closest = self.element_closest_point(origin, w);
                // A directional search needs a direction vector, and a
                // point sitting on the origin has none.
                let point = if closest == origin {
                    self.nav_center(w)
                } else {
                    closest
                };
                (NavTarget::Window(w.clone()), point)
            });

        let anchors = self
            .config
            .nav_anchors
            .iter()
            .map(|&p| (NavTarget::Anchor(p), p));

        canvas::find_nearest(origin, dir, windows.chain(anchors), skip.as_ref())
    }

    /// Land the camera on a bare anchor point. Unfocuses so the next
    /// directional step searches from the viewport center — which is now the
    /// anchor.
    fn center_on_anchor(&mut self, p: Point<f64, Logical>) {
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        self.set_window_focus(None, serial);
        // As the window arms do: otherwise the pull hands focus to whatever the
        // pan leaves under the resting cursor, undoing the unfocus above.
        self.hover_follows_camera = false;
        let Some(output) = self.active_output() else {
            return;
        };
        // Through the anchor, not a bare `camera_target`: the anchor of a
        // flight still under way would steer the camera back every tick.
        let vc = self.usable_center_screen_on(&output);
        let zoom = self.navigation_target_zoom(&output, false);
        self.set_camera_anchor(&output, p, vc, zoom);
    }

    fn center_window(&mut self) {
        match self.focused_element() {
            Some(StageWindow::Client(w)) if self.is_canvas_window(&w) => {
                self.navigate_to_element(&StageWindow::Client(w), NavZoom::RestoreFillElseReset);
            }
            // A focused stand-in holds no seat focus, so `focused_window`
            // never sees it — center it like any other focused element.
            Some(StageWindow::Suspended(s)) => {
                self.navigate_to_element(&StageWindow::Suspended(s), NavZoom::RestoreFillElseReset);
            }
            // Nothing focused, or a focused non-canvas (pinned/fullscreen)
            // client: center the nearest canvas element to the viewport
            // center — stand-ins included, so the user can land on one and
            // press Enter to relaunch.
            _ => {
                let center = self.viewport_center_canvas();
                let closest = self
                    .stage
                    .windows()
                    .filter(|w| self.is_canvas_window(*w))
                    .min_by(|a, b| {
                        let dist = |w: &StageWindow| {
                            let c = self.nav_center(w);
                            let dx = c.x - center.x;
                            let dy = c.y - center.y;
                            dx * dx + dy * dy
                        };
                        dist(a).total_cmp(&dist(b))
                    })
                    .cloned();
                if let Some(elem) = closest {
                    // Restores here too: the camera is traveling to this
                    // window regardless, and centering a filled one is
                    // wrong for the same reason it's wrong when focused.
                    self.navigate_to_element(&elem, NavZoom::RestoreFillElseReset);
                }
            }
        }
    }

    /// Spawn a command and reveal the cursor briefly so the launched app is
    /// easy to find.
    fn exec_command(&mut self, cmd: &str) {
        tracing::info!("Spawning: {cmd}");
        crate::state::spawn_command(cmd, &self.config.child_env);
        let now = std::time::Instant::now();
        self.cursor.exec_cursor_show_at = Some(now + std::time::Duration::from_millis(150));
        self.cursor.exec_cursor_deadline = Some(now + std::time::Duration::from_secs(5));
    }

    pub fn execute_action(&mut self, action: &Action) {
        self.execute_action_as(action, ZoomStepKind::Fresh);
    }

    /// [`Self::execute_action`] for the callers that can continue a zoom
    /// gesture: key repeat and the wheel-notch bindings. `kind` says how a zoom
    /// step relates to the one before it.
    pub(crate) fn execute_action_as(&mut self, action: &Action, kind: ZoomStepKind) {
        // A non-cycle action from any input source ends an in-progress Alt-Tab
        // cycle here, committing the selection before it runs. CycleWindows
        // itself is exempt so stepping deeper keeps working.
        if !matches!(action, Action::CycleWindows { .. }) && self.stage.cycle_state().is_some() {
            self.end_cycle();
        }

        // Snapshot fullscreen window before the guard exits it. Also check
        // pre_exited_fullscreen (set by input-layer code that exited fullscreen
        // ahead of dispatching this action).
        let was_fullscreen = self
            .active_fullscreen_window()
            .or_else(|| self.pre_exited_fullscreen.take());

        // A suspend of a fullscreen window must record the windowed rect, not
        // the fullscreen buffer the client still reports until it acks the exit
        // configure the prelude below sends. Capture it before the exit.
        let suspend_restore_rect = matches!(action, Action::SuspendWindow)
            .then(|| self.focused_fullscreen_restore_rect())
            .flatten();

        if self.is_fullscreen() && !action.runs_during_fullscreen() {
            self.exit_fullscreen();
        }

        self.with_output_state(|os| os.momentum.stop());
        match action {
            Action::Exec(cmd) => self.exec_command(cmd),
            Action::ExecTerminal => self.exec_command(&detect_terminal(&self.config.child_env)),
            Action::ExecLauncher => self.exec_command(&detect_launcher(&self.config.child_env)),
            Action::Spawn(cmd) | Action::SpawnLocked(cmd) => {
                tracing::info!("Spawning (no cursor): {cmd}");
                crate::state::spawn_command(cmd, &self.config.child_env);
            }
            Action::CloseWindow => match self.focused_element() {
                // A focused stand-in has no client to close — the close binding
                // dismisses it instead.
                Some(StageWindow::Suspended(s)) => self.dismiss_suspended(s.id),
                Some(StageWindow::Client(window)) if !window.is_widget() => {
                    // Keep `suspend_on_close` from converting a user-initiated
                    // close into a stand-in.
                    self.mark_real_close(&window);
                    window.send_close();
                }
                _ => {}
            },
            Action::SuspendWindow => match self.focused_element() {
                // Repeating the put-away gesture escalates: the second press
                // dismisses the stand-in, mirroring a second click on its close
                // button.
                Some(StageWindow::Suspended(s)) => self.dismiss_suspended(s.id),
                // `suspend_focused_window` self-resolves the client and applies
                // stricter filters (widget / child / modal), so this stays a bare
                // call rather than a guarded Client arm.
                _ => self.suspend_focused_window(suspend_restore_rect),
            },
            Action::NudgeWindow(dir) => {
                if let Some(element) = self.focused_element().filter(|e| self.is_movable_window(e))
                    && let Some(loc) = self.stage.position_of(&element)
                {
                    let step = self.canvas_step(&element, self.config.nudge_step);
                    let (ux, uy) = dir.to_unit_vec();
                    let offset = (
                        (ux * step as f64).round() as i32,
                        (uy * step as f64).round() as i32,
                    );
                    self.keyboard_move_element(&element, loc, loc + Point::from(offset));
                }
            }
            Action::MoveToSnap(dir) => self.move_to_snap_focused(dir),
            Action::GrowWindow(dir) => self.step_resize_focused(dir, self.config.resize_step),
            Action::ShrinkWindow(dir) => self.step_resize_focused(dir, -self.config.resize_step),
            Action::ResizeToSnap(dir) => self.resize_to_snap_focused(dir),
            Action::PanViewport(dir) => {
                self.user_moved_camera();
                // Built on where the view is heading, so a flight in the air
                // keeps its zoom and its destination, and repeated presses
                // extend it instead of restarting from the frame in between.
                let (from, zoom) = self.landing_view();
                let step = self.config.pan_step / zoom;
                let (ux, uy) = dir.to_unit_vec();
                let delta: Point<f64, smithay::utils::Logical> =
                    Point::from((ux * step, uy * step));
                // Judged from the destination, so only the key's own step is
                // ever cut, never where a navigation was going.
                let shift = self.hand_camera((from, zoom), from + delta, zoom) - from;
                let flight = self
                    .with_output_state(|os| {
                        os.overview_return = None;
                        os.zoom_animation_anchor
                    })
                    .flatten();
                match flight {
                    // The zoom tick steers by the anchor alone and drops a
                    // bare target, so the step rides on the anchor.
                    Some(anchor) => {
                        self.with_output_state(|os| {
                            let moved = ZoomAnimationAnchor {
                                canvas: anchor.canvas + shift,
                                ..anchor
                            };
                            // Refused past f64, as `set_camera_target` refuses
                            // a target: the flight would never land.
                            if !canvas::is_finite_point(moved.canvas) {
                                return;
                            }
                            // A wheel flight stays the wheel's own: the step
                            // was judged from its landing.
                            if let Some((wheel, wheel_zoom)) = os.wheel_zoom_flight
                                && wheel == anchor
                            {
                                os.wheel_zoom_flight = Some((moved, wheel_zoom));
                            }
                            os.zoom_animation_anchor = Some(moved);
                        });
                    }
                    None => self.set_camera_target(Some(from + shift)),
                }
            }
            Action::CenterWindow => self.center_window(),
            Action::FocusCenter => {
                let pos = self.seat.get_pointer().unwrap().current_location();
                let screen_pos =
                    canvas::canvas_to_screen(canvas::CanvasPos(pos), self.camera(), self.zoom()).0;
                // A pin lives in screen space, with no canvas position to center
                // the camera on, and the canvas walk below passes through it to
                // the window it covers.
                if let Some(pin) = self.pinned_owner_under(screen_pos) {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    self.raise_and_focus(&pin, serial);
                    // Hover skips a pin's resize band for the window behind
                    // it, so a flight under way would take this focus back.
                    self.hover_follows_camera = false;
                } else if let Some((element, _)) = self.topmost_under(pos, |_, _| true) {
                    // Chrome counts as part of its window, and a stand-in is
                    // centered by its own visual frame rather than the client
                    // hidden beneath it.
                    self.navigate_to_element(&element, NavZoom::RestoreFillElseReset);
                } else {
                    self.center_window();
                }
            }
            Action::CenterNearest(dir) => {
                match self.nearest_in_direction(dir, was_fullscreen.as_ref()) {
                    Some(NavTarget::Window(elem)) => {
                        // No fill-view restore here, unlike every other centering
                        // path: those land at a definite zoom anyway (1.0 when
                        // there is no view), so a restore only corrects *which*
                        // zoom. This one deliberately preserves the user's, and a
                        // restore would make that sticky — one filled window in a
                        // traversal ends it zoomed out, since every later step
                        // inherits the zoom it left behind.
                        self.navigate_to_element(&elem, NavZoom::Keep);
                    }
                    Some(NavTarget::Anchor(p)) => self.center_on_anchor(p),
                    None => {}
                }
            }
            Action::FocusNearest(dir) => {
                match self.nearest_in_direction(dir, was_fullscreen.as_ref()) {
                    Some(NavTarget::Window(elem)) => {
                        // A step to an unrelated window is a jump, and jumps park.
                        let pan = if self.related_to_focus(&elem, was_fullscreen.as_ref()) {
                            RevealPan::Minimal
                        } else {
                            RevealPan::Park(NavZoom::Keep)
                        };
                        self.reveal_element(&elem, pan);
                    }
                    Some(NavTarget::Anchor(p)) => self.center_on_anchor(p),
                    None => {}
                }
            }
            Action::CycleWindows { backward } => {
                // The active output's fullscreen was already exited above (not
                // allowlisted), so any fullscreen entry the stage skips is on
                // another output — shown only on its own monitor, never a
                // target here.
                if !self.step_cycle(*backward) {
                    return;
                }
                // A truly modifier-less fire (gesture, bare wheel, IPC) has no key
                // release to end the session, so each fire is a single step with a
                // fresh anchor and commits now. If any real modifier is physically
                // held (alt+tab, mod+wheel with any mod_key), keep the session: the
                // modifier's release is a keyboard event and the keyboard check
                // commits then, so a session still can't dangle. Lock states
                // (num_lock, caps_lock) are ignored — `from_state` reads only the
                // real modifiers, so a num_lock-on keyboard still commits.
                let mods = self.seat.get_keyboard().unwrap().modifier_state();
                if Modifiers::from_state(&mods).is_empty() {
                    self.end_cycle();
                }
            }
            Action::HomeToggle => {
                self.user_moved_camera();
                let viewport_size = self.get_viewport_size();
                let zoom = self.zoom();
                let camera = self.camera();
                let home = self.config.home;

                // At home means zoom ≈ 1.0 AND home visible
                let at_home = (zoom - 1.0).abs() < 0.01
                    && canvas::is_point_visible(home, camera, viewport_size, zoom);

                if at_home {
                    // We're at home — return to saved position
                    let ret = self.with_output_state(|os| os.home_return.take()).flatten();
                    if let Some(ret) = ret {
                        let can_fullscreen = ret
                            .fullscreen_window
                            .as_ref()
                            .is_some_and(|w| self.stage.contains(w));
                        if can_fullscreen {
                            // Set camera/zoom directly — enter_fullscreen locks the viewport
                            self.set_camera(ret.camera);
                            self.set_zoom(ret.zoom);
                            let window = ret.fullscreen_window.as_ref().unwrap();
                            self.enter_fullscreen(window, None);
                            // The camera arrived in one frame, so the window
                            // does too, instead of growing into a viewport it
                            // is already filling.
                            self.cancel_window_animation(window);
                        } else {
                            let vc = self.usable_center_screen();
                            self.set_zoom_animation_anchor(
                                Point::from((
                                    ret.camera.x + vc.x / ret.zoom,
                                    ret.camera.y + vc.y / ret.zoom,
                                )),
                                vc,
                            );
                            self.set_camera_target(Some(ret.camera));
                            self.set_zoom_target(Some(ret.zoom));
                        }
                    }
                } else {
                    // Not at home — save current position+zoom and go home at zoom=1.0
                    self.with_output_state(|os| {
                        os.home_return = Some(HomeReturn {
                            camera,
                            zoom,
                            fullscreen_window: was_fullscreen.clone(),
                        });
                    });
                    self.set_overview_return(None);
                    let vc = self.usable_center_screen();
                    let home_camera = Point::from((home.x - vc.x, home.y - vc.y));
                    if let Some(window) = &was_fullscreen {
                        // Snap instantly — matches the instant return path and
                        // avoids animation warps that misplace the cursor.
                        // Whatever exited fullscreen to get here also armed a
                        // leg back toward the view this snap is leaving, so
                        // cancel it and let the window come along instead of
                        // shrinking into a stale viewport.
                        self.cancel_window_animation(window);
                        self.set_camera(home_camera);
                        self.set_zoom(1.0);
                        self.update_output_from_camera();
                        self.warp_pointer(home);
                    } else {
                        self.set_zoom_animation_anchor(home, vc);
                        self.set_camera_target(Some(home_camera));
                        self.set_zoom_target(Some(1.0));
                    }
                }
            }
            Action::GoToBookmark(name) => match self.bookmarks.get(name) {
                Some(&[x, y]) => self.go_to_canvas_point(x, y),
                None => {
                    tracing::info!("no bookmark named '{name}' — set it with set-bookmark")
                }
            },
            Action::SetBookmark(name) => {
                let vc = self.usable_center_screen();
                // Capture the destination of an in-flight animation, not a
                // mid-flight frame, so set → go-to-bookmark round-trips exactly.
                // This is the exact inverse of `go_to_canvas_point`'s camera math.
                let (cam, zoom) = self.landing_view();
                let x = cam.x + vc.x / zoom;
                let y = -(cam.y + vc.y / zoom);
                if let Err(e) = self.set_bookmark(name.clone(), [x, y]) {
                    tracing::info!("set-bookmark '{name}': {e}");
                }
            }
            Action::MoveToBookmark(name) => {
                let Some(&[x, y]) = self.bookmarks.get(name) else {
                    tracing::info!("no bookmark named '{name}' — set it with set-bookmark");
                    return;
                };
                let (rx, ry) = (x.round() as i64, y.round() as i64);
                match self.focused_element().filter(|e| !e.widget_is_immovable()) {
                    Some(StageWindow::Client(window)) => {
                        // Pinned/fullscreen windows live in screen space — no
                        // canvas position to move (same rule as `msg move`).
                        // Early return here (not a match guard), so the log
                        // still fires before bailing.
                        if !self.is_movable_window(&window) {
                            tracing::info!(
                                "cannot move a pinned or fullscreen window to a bookmark"
                            );
                            return;
                        }
                        // The prelude may have just exited fullscreen on this
                        // window, and a fit or fill exit can be settling too; the
                        // shared placement re-aims what that exit still owes.
                        // Widgets never activate.
                        self.map_window_to_rule_point(&window, rx, ry, !window.is_widget());
                        // Restack for the blur geometry generation, as in `cmd_move`.
                        if window.is_widget() {
                            self.enforce_below_windows();
                        }
                    }
                    Some(StageWindow::Suspended(s)) => {
                        // No live client — move the focused suspended stand-in in
                        // place, the durable path `msg move` uses for a stand-in.
                        let element = StageWindow::Suspended(s.clone());
                        let cur = self.stage.position_of(&element);
                        let chrome = self.suspended_chrome();
                        let (loc, (x, y)) =
                            self.fenced_rule_point(cur, (rx, ry), s.size.get(), chrome);
                        self.stage.set_position(&element, loc);
                        let centre = Point::from((x as f64, -(y as f64)));
                        self.user_moved(&element, crate::state::Settle::Centre(centre));
                    }
                    None => {}
                }
            }
            Action::ZoomIn | Action::ZoomOut => {
                // A press builds on the zoom the view is heading to, so quick
                // presses compound. A repeat's step builds on the live zoom:
                // the heading one would make a held key several times faster.
                // The stop still judges the heading zoom, which the live one
                // trails, possibly on the other side of 1.
                let heading = self.landing_view().1;
                let base = if kind == ZoomStepKind::Repeat {
                    self.zoom()
                } else {
                    heading
                };
                let proposed = if matches!(action, Action::ZoomIn) {
                    base * self.config.zoom_step
                } else {
                    base / self.config.zoom_step
                };
                let clamped = proposed.clamp(self.min_zoom(), self.config.zoom_max);
                let stepped = self.stepped_zoom(kind, heading, clamped);
                self.zoom_to_anchored(canvas::snap_zoom_toward_native(base, stepped));
            }
            Action::ZoomReset => {
                self.zoom_to_anchored(1.0);
            }
            Action::ZoomToFit => {
                if self.try_restore_overview() {
                    // toggled back
                } else {
                    let windows = self
                        .stage
                        .windows()
                        .filter(|w| self.is_canvas_window(*w))
                        .map(|w| {
                            let loc = self.stage.position_of(w).unwrap_or_default();
                            let size = w.geometry().size;
                            (loc, size)
                        });
                    let anchors = self
                        .config
                        .nav_anchors
                        .iter()
                        .map(|p| (CanvasLoc::truncated(*p), Size::from((0, 0))));
                    if let Some(bbox) = canvas::all_windows_bbox(windows.chain(anchors)) {
                        self.fit_to_bbox(bbox);
                    }
                }
            }
            Action::ZoomToFitSnapped => {
                if self.try_restore_overview() {
                    // toggled back
                } else if let Some(focused) =
                    self.focused_element().filter(|e| self.is_canvas_window(e))
                {
                    let mut rects = self.all_windows_with_snap_rects();
                    rects.retain(|(w, _)| w.takes_part_in_snapping());
                    // StageWindow's Hash/Eq are pointer identity — stable despite
                    // interior mutability. Same allow as cluster_snapshot.rs.
                    #[allow(clippy::mutable_key_type)]
                    let cluster = driftwm::layout::cluster::cluster_of(
                        &focused,
                        &rects,
                        self.config.snap_gap,
                    );
                    // Suspended stand-ins in the cluster are fit alongside the
                    // live members.
                    let members = self
                        .stage
                        .windows()
                        .filter(|w| cluster.contains(*w))
                        .map(|w| {
                            let loc = self.stage.position_of(w).unwrap_or_default();
                            let size = w.geometry().size;
                            (loc, size)
                        });
                    if let Some(bbox) = canvas::all_windows_bbox(members) {
                        self.fit_to_bbox(bbox);
                    }
                }
            }
            Action::ToggleFullscreen => {
                let focused = self.focused_window().filter(|w| !w.is_widget());
                if was_fullscreen.is_some() && !self.is_fullscreen() {
                    // Input-layer code exited the active output's fullscreen
                    // before this ran — the toggle is done; don't re-enter or
                    // reach into another output's fullscreen.
                } else if let Some(output) = focused
                    .as_ref()
                    .and_then(|w| w.wl_surface())
                    .and_then(|s| self.find_fullscreen_output_for_surface(&s))
                {
                    // Toggle the focused window, not the active output: Mod+F
                    // exits a fullscreen window wherever it lives — keyboard focus
                    // can be on it while the pointer is on another monitor, where
                    // `is_fullscreen()` (active output) reads false.
                    self.exit_fullscreen_on(&output);
                } else if self.is_fullscreen() {
                    // The focused window isn't fullscreen (focus on a layer, a
                    // windowed window, or nothing) but the active output is.
                    self.exit_fullscreen();
                } else if let Some(window) = focused {
                    let target = window
                        .wl_surface()
                        .and_then(|s| self.resolve_fullscreen_output(&s, None));
                    self.enter_fullscreen(&window, target);
                }
            }
            Action::FitWindow => {
                if let Some(window) = self.focused_window().filter(|w| self.is_canvas_window(w)) {
                    self.toggle_fit_window(&window);
                }
            }
            Action::FitWindowSnapped => {
                if let Some(window) = self.focused_window().filter(|w| self.is_canvas_window(w)) {
                    self.toggle_fit_window_snapped(&window);
                }
            }
            Action::FillWindow => {
                if let Some(window) = self.focused_window().filter(|w| self.is_canvas_window(w)) {
                    self.toggle_fill_window(&window);
                }
            }
            Action::SendToOutput(dir) => {
                let Some(element) = self.focused_element().filter(|e| !e.is_widget()) else {
                    return;
                };

                // Fullscreen and pinned are structurally client-only concepts,
                // resolved and dispatched in screen space; the plain-canvas tail
                // below serves a plain client and a suspended stand-in alike.
                if let StageWindow::Client(window) = &element {
                    if self.is_window_fullscreen(window) {
                        // A fullscreen window is parked at its output's camera
                        // origin, so the geometric output_for_window can
                        // mis-resolve it to another monitor whose independent
                        // camera shows the same canvas region — resolve it from
                        // the fullscreen entry instead.
                        let Some(from_output) = window
                            .wl_surface()
                            .and_then(|s| self.find_fullscreen_output_for_surface(&s))
                        else {
                            return;
                        };
                        let Some(target_output) = self.output_in_direction(&from_output, dir)
                        else {
                            return;
                        };
                        // enter_fullscreen tears down the old output's fullscreen
                        // (restoring its camera/zoom and any suspended pin) and
                        // sets focus itself.
                        self.enter_fullscreen(window, Some(target_output));
                        // The window is fullscreen on both sides of this, so it
                        // lands at the target's size rather than replaying an
                        // entry out of a windowed rect it never returned to.
                        self.cancel_window_animation(window);
                        return;
                    }
                    if self.is_pinned(window) {
                        let Some(from_output) = self.output_for_window(&element) else {
                            return;
                        };
                        let Some(target_output) = self.output_in_direction(&from_output, dir)
                        else {
                            return;
                        };
                        // Pinned windows live outside the MRU history and are
                        // already focused.
                        self.send_pinned_to_output(window, &target_output);
                        return;
                    }
                }

                let Some(from_output) = self.output_for_window(&element) else {
                    return;
                };
                let Some(target_output) = self.output_in_direction(&from_output, dir) else {
                    return;
                };
                // Nothing navigates after this, so the window has to land where a
                // navigation would have parked it: on the target output's
                // `focus_placement` point, at the zoom that output is already at.
                // Centering here instead would disagree with where a fresh spawn
                // lands on that same monitor.
                let (target_cam, target_zoom) = {
                    let os = crate::state::output_state(&target_output);
                    (os.camera, os.zoom)
                };
                let geo = element.geometry();
                let chrome = self.element_chrome(&element);
                let align = self.align_point_on(&target_output, chrome, geo.size, target_zoom);
                // A border is symmetric and cancels out of a center; only the bar
                // shifts it.
                let bar_f = chrome.bar as f64;
                let center_x = target_cam.x + align.x / target_zoom;
                let center_y = target_cam.y + bar_f / 2.0 + align.y / target_zoom;
                let new_loc = CanvasLoc::truncated(Point::from((
                    center_x - geo.size.w as f64 / 2.0,
                    center_y - geo.size.h as f64 / 2.0,
                )));
                // A target view that lies outside the canvas gets the window on
                // the nearest point inside, which that output may not show.
                let new_loc = match self.stage.position_of(&element) {
                    Some(cur) => self.fenced(cur, new_loc, self.element_frame(&element, geo.size)),
                    None => new_loc,
                };
                self.map_window(element.clone(), new_loc, true);
                let centre = crate::state::visual_frame_center(new_loc, geo.size, bar_f);
                self.user_moved(&element, crate::state::Settle::Centre(centre));
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                self.raise_and_focus_element(&element, serial);
            }
            Action::SendCursorToOutput(dir) => {
                // The cursor's output (active_output), not keyboard focus or
                // focus_follows_mouse: absolute devices stay pinned to it.
                let Some(from_output) = self.active_output() else {
                    return;
                };
                let Some(target_output) = self.output_in_direction(&from_output, dir) else {
                    return;
                };

                // Center of the target output's usable area in canvas coords,
                // excluding layer-shell exclusive zones (panels). Deliberately
                // the true center, not the focus_placement point send-to-output
                // and the new-window seed aim at: the cursor lands in the middle
                // of what the monitor shows, not on whichever edge windows park
                // against.
                let (target_cam, target_zoom) = {
                    let os = crate::state::output_state(&target_output);
                    (os.camera, os.zoom)
                };
                let target_vc = crate::state::usable_center_for_output(&target_output);
                let target_canvas = Point::<f64, Logical>::from((
                    target_cam.x + target_vc.x / target_zoom,
                    target_cam.y + target_vc.y / target_zoom,
                ));

                self.warp_pointer(target_canvas);
                // Match what the pointer-motion handler does on real cursor
                // moves so the next action (center-nearest, focus, etc.) targets
                // the new output even though no real motion event happened.
                self.focused_output = Some(target_output);
                // No motion inside such a window gives it the hover focus, so
                // the next pull has to, whatever navigation or view came before.
                let under = self.pointer_pick(target_vc, target_canvas).under;
                if self
                    .always_confining(under.map(|(focus, _)| focus).as_ref())
                    .is_some()
                {
                    self.user_moved_camera();
                    self.hover_viewport = None;
                }
            }
            Action::SwitchLayout(target) => {
                // with_xkb_state broadcasts the layout/modifier change to the
                // focused client on exit, so the app sees the new layout too.
                let keyboard = self.seat.get_keyboard().unwrap();
                keyboard.with_xkb_state(self, |mut ctx| match target {
                    LayoutSwitch::Next => ctx.cycle_next_layout(),
                    LayoutSwitch::Prev => ctx.cycle_prev_layout(),
                    LayoutSwitch::Index(i) => {
                        let count = ctx.xkb().lock().unwrap().layouts().count();
                        if *i < count {
                            ctx.set_layout(Layout(*i as u32));
                        } else {
                            tracing::warn!(
                                "switch-layout: index {i} out of range ({count} layouts)"
                            );
                        }
                    }
                });
            }
            Action::TogglePinToScreen => {
                self.toggle_pin_to_screen();
            }
            Action::ToggleDecoration(mode) => {
                if let Some(window) = self.decoration_toggle_target() {
                    self.toggle_window_decoration(&window, mode.clone());
                }
            }
            Action::ReloadConfig => {
                self.reload_config();
            }
            Action::ToggleCursorPan => {
                self.set_cursor_edge_pan(!self.cursor_edge_pan);
            }
            Action::SetTrackpad(state) => self.set_trackpad(state),
            Action::Quit => {
                tracing::info!("Quit action triggered — stopping compositor");
                // The pending write is guarded: this arrives over IPC too, so it
                // can share a batch with a session manager's client teardown.
                self.quit_saving_session();
            }
        }
    }

    /// Jump the camera so the viewport centers on canvas point `(x, y)` (Y-up),
    /// panel-aware (`usable_center_screen_on`). `SetBookmark` captures the exact
    /// inverse, so set → go-to-bookmark round-trips. Keeps the zoom the view is
    /// heading to.
    fn go_to_canvas_point(&mut self, x: f64, y: f64) {
        self.user_moved_camera();
        let Some(output) = self.active_output() else {
            return;
        };
        // Through the anchor, not a bare `camera_target`: the anchor of a
        // flight still under way would steer the camera back every tick.
        let vc = self.usable_center_screen_on(&output);
        let zoom = self.navigation_target_zoom(&output, false);
        self.set_camera_anchor(&output, Point::from((x, -y)), vc, zoom);
    }

    /// Toggle screen-pinning of the focused window. Pin/unpin keeps the window
    /// in the same on-screen position (no visual jump) and survives reload
    /// (state lives on the stage, not the rules).
    fn toggle_pin_to_screen(&mut self) {
        // Focus can linger on another output's fullscreen window (the guard in
        // execute_action only exits the active output's); pinning it would mix
        // two screen-space modes on one window.
        let Some(window) = self
            .focused_window()
            .filter(|w| !self.is_window_fullscreen(w))
        else {
            return;
        };
        if self.stage.pin_of(&window).is_some() {
            self.unpin_window(&window, true);
        } else {
            // A window with no output to pin to stays as it was; the keybinding
            // has no one to tell.
            let _ = self.pin_window(&window);
        }
    }

    /// The focused window, unless its frame is not ours to change: fit, fill
    /// and fullscreen windows (or ones queued for it) were sized against the
    /// current chrome, a widget's chrome is its rule's, a pinned window holds
    /// its screen spot with no canvas frame to re-measure (a bar could land
    /// past the screen edge), a window still placing or settling an exit would
    /// lose the switch or be re-measured, and a move or resize grab re-places its
    /// cluster from the start on every motion, undoing the neighbours' follow.
    fn decoration_toggle_target(&self) -> Option<Window> {
        if self.move_or_resize_grab_is_live() {
            return None;
        }
        self.focused_window().filter(|w| {
            let Some(s) = w.wl_surface() else {
                return false;
            };
            !w.is_widget()
                && !self.is_pinned(w)
                && !self.is_window_fullscreen(w)
                && !self.stage.is_fit(w)
                && !self.stage.is_fill(w)
                && !self.pending_fit.contains(&*s)
                && !self.pending_fullscreen.contains_key(&*s)
                && !self.queues_geometry_request(&s)
                && !self.pending_recenter.contains_key(&s.id())
                && !crate::state::owes_a_configured_size(w)
        })
    }

    /// Override `[input.trackpad]`'s send-events mode for the rest of the
    /// session and push it to every connected trackpad. Tracking the intent
    /// rather than each device's current mode keeps two trackpads from drifting
    /// apart under one keybinding, and lets a hotplugged one come up in the
    /// state the user last asked for.
    fn set_trackpad(&mut self, state: &TrackpadState) {
        let target = match state {
            TrackpadState::On => SendEvents::Enabled,
            TrackpadState::Off => SendEvents::Disabled,
            // Only a true Disabled toggles back on. From
            // DisabledOnExternalMouse the trackpad is live whenever no mouse
            // is attached, so a press means "off" — with a mouse attached
            // that first press is a no-op and it takes two to reach on.
            // libinput reports the configured mode, not whether it's
            // suppressed right now, so intent-tracking can't do better.
            TrackpadState::Toggle => match self.effective_send_events() {
                SendEvents::Disabled => SendEvents::Enabled,
                _ => SendEvents::Disabled,
            },
        };
        self.trackpad_send_events = Some(target);
        self.apply_trackpad_send_events();
    }

    /// If an overview-return is pending, animate back to it and return true.
    fn try_restore_overview(&mut self) -> bool {
        let Some((saved_camera, saved_zoom)) = self.overview_return() else {
            return false;
        };
        self.user_moved_camera();
        self.set_overview_return(None);
        let vc = self.usable_center_screen();
        self.set_zoom_animation_anchor(
            Point::from((
                saved_camera.x + vc.x / saved_zoom,
                saved_camera.y + vc.y / saved_zoom,
            )),
            vc,
        );
        self.set_camera_target(Some(saved_camera));
        self.set_zoom_target(Some(saved_zoom));
        true
    }

    /// Animate zoom + camera to fit `bbox` inside the viewport. Saves the
    /// current camera/zoom into `overview_return` so the next zoom-to-fit
    /// press toggles back.
    fn fit_to_bbox(&mut self, bbox: smithay::utils::Rectangle<f64, smithay::utils::Logical>) {
        self.user_moved_camera();
        let usable = self.get_usable_area();
        let vc = self.usable_center_screen();
        let mut fit_zoom = canvas::zoom_to_fit(bbox, usable.size, self.config.zoom_fit_padding);
        // A fixed floor wins over showing everything: input could not go below
        // it, so a view under it would jump back in at the next zoom-out.
        if let Some(floor) = self.config.zoom_min.fixed_floor() {
            fit_zoom = fit_zoom.max(floor);
        }
        let bbox_cx = bbox.loc.x + bbox.size.w / 2.0;
        let bbox_cy = bbox.loc.y + bbox.size.h / 2.0;
        let new_camera: Point<f64, smithay::utils::Logical> =
            Point::from((bbox_cx - vc.x / fit_zoom, bbox_cy - vc.y / fit_zoom));
        self.set_overview_return(Some((self.camera(), self.zoom())));
        self.set_zoom_animation_anchor(Point::from((bbox_cx, bbox_cy)), vc);
        self.set_camera_target(Some(new_camera));
        self.set_zoom_target(Some(fit_zoom));
    }

    /// Animate zoom to `target_zoom`, holding the point at the usable center
    /// where the view is heading (for keyboard actions and `msg zoom`): a
    /// flight still under way keeps its destination.
    pub(crate) fn zoom_to_anchored(&mut self, target_zoom: f64) {
        self.user_moved_camera();
        let Some(output) = self.active_output() else {
            return;
        };
        let vc = self.usable_center_screen_on(&output);
        let (camera, zoom) = self.landing_view_on(&output);
        let vc_canvas = Point::from((camera.x + vc.x / zoom, camera.y + vc.y / zoom));
        self.set_camera_anchor(&output, vc_canvas, vc, target_zoom);
    }

    /// `proposed`, already clamped to the zoom range, after the active
    /// output's stepped gesture has stopped it at native zoom on its way
    /// through. `heading` is the zoom the view is heading to.
    pub(crate) fn stepped_zoom(&mut self, kind: ZoomStepKind, heading: f64, proposed: f64) -> f64 {
        self.with_output_state(|os| {
            let detent = match kind {
                ZoomStepKind::Fresh => os
                    .zoom_step_detent
                    .insert(canvas::ZoomDetent::starting_at(heading)),
                // A detent left over from an older gesture restarts itself
                // when it does not fit `heading`.
                ZoomStepKind::Continued | ZoomStepKind::Repeat => os
                    .zoom_step_detent
                    .get_or_insert_with(|| canvas::ZoomDetent::starting_at(heading)),
            };
            detent.apply(heading, proposed)
        })
        .unwrap_or(proposed)
    }
}

/// How a stepped zoom (a key press, a wheel event) relates to the one before
/// it, which decides whether it is part of the same gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ZoomStepKind {
    /// A gesture of its own: a key press, a button or gesture binding, `msg
    /// action`.
    Fresh,
    /// A wheel event, in the output's wheel run; the wheel paths start a new
    /// run after a pause before they step.
    Continued,
    /// A held key's repeat.
    Repeat,
}

/// A child-env variable as children see it: the config-built env first, then
/// the process env it is layered on.
fn child_var(env: &HashMap<String, String>, key: &str) -> Option<OsString> {
    env.get(key)
        .map(OsString::from)
        .or_else(|| std::env::var_os(key))
}

/// Whether `cmd` is an executable regular file in a `PATH` directory. Searched
/// in-process: SIGCHLD is ignored, so a `which` child could never be waited on.
/// An empty entry would mean the compositor's working directory; it is skipped.
fn on_path(cmd: &str, path: &OsStr) -> bool {
    std::env::split_paths(path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| {
            std::fs::metadata(dir.join(cmd))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// The terminals `exec-terminal` tries in order when `$TERMINAL` is unset.
pub(crate) const TERMINAL_FALLBACKS: [&str; 7] = [
    "foot",
    "alacritty",
    "ptyxis",
    "kitty",
    "wezterm",
    "gnome-terminal",
    "konsole",
];

/// The launchers `exec-launcher` tries in order when `$LAUNCHER` is unset, with
/// the flags that make a bare menu open apps.
pub(crate) const LAUNCHER_FALLBACKS: [&str; 7] = [
    "fuzzel",
    "wofi --show drun",
    "rofi -show drun",
    "bemenu-run",
    "wmenu-run",
    "tofi-drun",
    "mew-run",
];

/// `$TERMINAL`, else the first installed of a preference list, else `foot`.
pub(crate) fn detect_terminal(env: &HashMap<String, String>) -> String {
    if let Some(term) = child_var(env, "TERMINAL").and_then(|t| t.into_string().ok())
        && !term.is_empty()
    {
        return term;
    }
    let path = child_var(env, "PATH").unwrap_or_default();
    for cmd in TERMINAL_FALLBACKS {
        if on_path(cmd, &path) {
            return cmd.to_string();
        }
    }
    "foot".to_string()
}

/// `$LAUNCHER`, else the first installed of a preference list, else `fuzzel`.
/// Detection probes only the binary; the returned string carries drun-mode
/// flags so bare menus actually launch apps.
pub(crate) fn detect_launcher(env: &HashMap<String, String>) -> String {
    if let Some(launcher) = child_var(env, "LAUNCHER").and_then(|l| l.into_string().ok())
        && !launcher.is_empty()
    {
        return launcher;
    }
    let path = child_var(env, "PATH").unwrap_or_default();
    for cmd in LAUNCHER_FALLBACKS {
        let bin = cmd.split_whitespace().next().unwrap();
        if on_path(bin, &path) {
            return cmd.to_string();
        }
    }
    "fuzzel".to_string()
}
