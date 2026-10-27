//! Real pointer motion: the absolute and relative handlers with their locked
//! session, pointer-lock and confine arms, plus hot corners and cursor
//! edge-pan.

use smithay::backend::input::{Event, InputBackend, PointerMotionEvent};
use smithay::desktop::{WindowSurfaceType, layer_map_for_output};
use smithay::input::pointer::RelativeMotionEvent;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::RegionAttributes;
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;

use super::constraint::{ConstraintKind, find_constraint};
use super::{event_screen_pos, window_origin_for_surface};
use crate::state::{DriftWm, FocusTarget};
use driftwm::canvas::{ScreenPos, clamp_to_output, screen_to_canvas};
use driftwm::config::HotCorner;

/// Constant-speed edge-pan velocity for the bare cursor: a steady glide
/// whenever the cursor sits within `zone` px of an edge of the *usable* area
/// (output minus layer-shell exclusive zones), directed away from the edge(s)
/// it's near. Measuring from the usable area rather than the raw output keeps
/// the pan zone reachable below a bar that reserves an exclusive zone — against
/// the raw output, a bar taller than `zone` swallows that edge's zone entirely
/// and panning toward it becomes impossible. Unlike the window-drag joystick
/// curve, the magnitude does not ramp with depth — so the speed stays the same
/// no matter how hard the cursor is pushed into the edge. Diagonals are
/// normalized so a corner doesn't pan √2 faster. Returns `None` outside the
/// zone.
fn cursor_edge_pan_velocity(
    screen_pos: Point<f64, Logical>,
    usable: smithay::utils::Rectangle<i32, Logical>,
    zone: f64,
    speed: f64,
) -> Option<Point<f64, Logical>> {
    let usable_x = usable.loc.x as f64;
    let usable_y = usable.loc.y as f64;
    let usable_right = usable_x + usable.size.w as f64;
    let usable_bottom = usable_y + usable.size.h as f64;

    // Outside the usable area (e.g. over a bar's reserved space) the distances
    // below go negative, which would read as "even deeper in the zone" and pan.
    if screen_pos.x < usable_x
        || screen_pos.x > usable_right
        || screen_pos.y < usable_y
        || screen_pos.y > usable_bottom
    {
        return None;
    }

    let dist_left = screen_pos.x - usable_x;
    let dist_right = usable_right - screen_pos.x;
    let dist_top = screen_pos.y - usable_y;
    let dist_bottom = usable_bottom - screen_pos.y;

    let mut vx: f64 = 0.0;
    let mut vy: f64 = 0.0;
    if dist_left < zone {
        vx -= 1.0;
    }
    if dist_right < zone {
        vx += 1.0;
    }
    if dist_top < zone {
        vy -= 1.0;
    }
    if dist_bottom < zone {
        vy += 1.0;
    }

    let len = (vx * vx + vy * vy).sqrt();
    if len == 0.0 {
        return None;
    }
    Some(Point::from((vx / len * speed, vy / len * speed)))
}

/// Advance the per-output hot-corner latch and return a newly entered corner.
///
/// Entering is recorded even when dispatch is later suppressed. This makes the
/// latch describe pointer location, rather than whether an action happened:
/// fullscreen/dragging ending while the pointer remains in a corner must not
/// turn ordinary motion inside that corner into a fresh entry.
fn advance_hot_corner_latch(
    latched: &mut Option<HotCorner>,
    active: Option<HotCorner>,
) -> Option<HotCorner> {
    if *latched == active {
        return None;
    }
    *latched = active;
    active
}

impl DriftWm {
    /// Fire any hot-corner action the cursor is currently inside.
    /// `screen_pos` is output-local screen-space. `output` is the output the
    /// cursor is on (the caller knows — for absolute motion it's `active_output()`,
    /// for relative motion it's the one we computed from `output_at_layout_pos`).
    pub(crate) fn check_hot_corners(
        &mut self,
        output: &smithay::output::Output,
        screen_pos: Point<f64, smithay::utils::Logical>,
    ) {
        let output_name = output.name();
        let Some(cfg) = self.config.output_config(&output_name) else {
            self.hot_corner_latch = None;
            return;
        };
        if cfg.hot_corners.bindings.is_empty() {
            self.hot_corner_latch = None;
            return;
        }

        let size = crate::state::output_logical_size(output);
        let out_w = size.w as f64;
        let out_h = size.h as f64;
        let threshold = cfg.hot_corners.threshold;

        let active_corner = [
            HotCorner::TopLeft,
            HotCorner::TopRight,
            HotCorner::BottomLeft,
            HotCorner::BottomRight,
        ]
        .into_iter()
        .find(|c| c.contains(screen_pos.x, screen_pos.y, out_w, out_h, threshold));

        // A latch on another output is inherently stale here — the pointer has
        // left that output's corners — so this output's previous view is the
        // stored corner only when the slot names this output.
        let (previous_view, slot_is_other_output) = match &self.hot_corner_latch {
            Some((o, corner)) if o == output => (Some(*corner), false),
            Some(_) => (None, true),
            None => (None, false),
        };
        let mut latched = previous_view;
        let entered = advance_hot_corner_latch(&mut latched, active_corner);
        // Skip the store (and its Output clone) while the pointer idles inside or
        // outside a corner on the same output; still overwrite a stale slot.
        if latched != previous_view || slot_is_other_output {
            self.hot_corner_latch = latched.map(|c| (output.clone(), c));
        }

        let Some(entered) = entered else {
            return;
        };

        // Record the entry above before applying either suppression rule. Once
        // suppression ends, the pointer must leave this corner and enter again.
        let fullscreen_suppressed =
            cfg.hot_corners.disable_when_fullscreen && self.is_output_fullscreen(output);
        // A compositor grab covers move/resize/pan/navigate. Held mouse buttons
        // also cover client-side drags. Keyboard modifiers are intentionally not
        // considered: holding Shift/Ctrl/Super during cursor travel is normal.
        let dragging_suppressed = cfg.hot_corners.disable_while_dragging
            && (self.seat.get_pointer().is_some_and(|p| p.is_grabbed())
                || !self.held_buttons.is_empty());
        if fullscreen_suppressed || dragging_suppressed {
            return;
        }

        let Some(action) = cfg.hot_corners.bindings.get(&entered).cloned() else {
            return;
        };
        tracing::info!("hot-corner fired: {:?} on {}", entered, output_name);
        self.execute_action(&action);
    }

    /// Pointer focus while locked: `output`'s lock surface at a zero origin,
    /// since the locked handlers hand it screen coords it can use as-is.
    /// `None` on an output the lock client has not put a surface on yet.
    fn lock_surface_focus(
        &self,
        output: &smithay::output::Output,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.lock_surfaces.get(output).map(|ls| {
            (
                FocusTarget(ls.wl_surface().clone()),
                Point::from((0.0, 0.0)),
            )
        })
    }

    pub(super) fn on_pointer_motion_absolute<I: InputBackend>(
        &mut self,
        event: I::PointerMotionAbsoluteEvent,
    ) {
        // Real pointer motion restores the cursor that touch input hid.
        self.cursor.hidden_by_touch = false;
        self.pointer_pen = None;
        let output = match self.active_output() {
            Some(o) => o,
            None => return,
        };
        let Some(output_geo) = self.space.output_geometry(&output) else {
            return;
        };

        let screen_pos = event_screen_pos::<I, _>(&output, output_geo.size, &event);

        // When locked, pointer only targets the lock surface
        if self.session_lock.is_locked() {
            let serial = SERIAL_COUNTER.next_serial();
            let time = Event::time_msec(&event);
            let focus = self.lock_surface_focus(&output);
            let pointer = self.seat.get_pointer().unwrap();
            self.dispatch_pointer_motion(focus, screen_pos, serial, time);
            pointer.frame(self);
            return;
        }

        let canvas_pos = screen_to_canvas(ScreenPos(screen_pos), self.camera(), self.zoom()).0;
        let serial = SERIAL_COUNTER.next_serial();
        let time = Event::time_msec(&event);
        self.dispatch_absolute_motion(&output, screen_pos, canvas_pos, serial, time);
    }

    /// The shared tail of every absolute motion that moves the seat pointer:
    /// focus cascade, pick promotion, dispatch, and the per-motion side
    /// effects, in the order they have to run. Returns the pick, which the
    /// tablet path forwards on tablet-v2; it is not what `wl_pointer` saw,
    /// since a pen withholds that from a client that takes the tool.
    ///
    /// Both callers route through here on purpose: a second copy of this
    /// sequence silently falls behind it.
    pub(crate) fn dispatch_absolute_motion(
        &mut self,
        output: &smithay::output::Output,
        screen_pos: Point<f64, smithay::utils::Logical>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
        serial: Serial,
        time: u32,
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        let pointer = self.seat.get_pointer().unwrap();
        let old_focus = pointer.current_focus();
        let under = self.pointer_focus_under_pick(screen_pos, canvas_pos);
        // Promote an armed pick to a move once the drag clears the slop. Before
        // pointer.motion so the freshly installed grab receives this event.
        self.maybe_promote_pick(canvas_pos);
        self.dispatch_pointer_motion(under.clone(), canvas_pos, serial, time);
        pointer.frame(self);
        self.update_decoration_cursor(canvas_pos);
        self.update_pointer_constraint(old_focus);
        self.check_hot_corners(output, screen_pos);
        self.maybe_hover_focus(canvas_pos);
        self.refresh_cursor_edge_pan();
        under
    }

    /// Handle relative pointer motion (libinput mice/trackpads).
    /// Multi-monitor aware: converts to layout space for output crossing,
    /// then to target output's canvas coords.
    pub(super) fn on_pointer_motion_relative<I: InputBackend>(
        &mut self,
        event: I::PointerMotionEvent,
    ) {
        // Real pointer motion restores the cursor that touch input hid.
        self.cursor.hidden_by_touch = false;
        self.pointer_pen = None;
        // When locked, pointer only targets the lock surface
        if self.session_lock.is_locked() {
            let Some(output) = self.active_output() else {
                return;
            };
            let output_size = crate::state::output_logical_size(&output);
            let pointer = self.seat.get_pointer().unwrap();
            let old_pos = pointer.current_location();
            let delta = event.delta();
            // Screen-space while locked, and nothing else bounds it. The
            // unlocked path clamps via the output it lands on; here there is no
            // such lookup, so a mouse would walk the cursor off the output with
            // no absolute event ever coming to put it back.
            let new_pos = clamp_to_output(
                ScreenPos((old_pos.x + delta.x, old_pos.y + delta.y).into()),
                output_size,
            )
            .0;
            let serial = SERIAL_COUNTER.next_serial();
            let time = Event::time_msec(&event);
            let focus = self.lock_surface_focus(&output);
            self.dispatch_pointer_motion(focus, new_pos, serial, time);
            pointer.frame(self);
            return;
        }

        let pointer = self.seat.get_pointer().unwrap();
        let old_canvas = pointer.current_location();
        let serial = SERIAL_COUNTER.next_serial();
        let time = Event::time_msec(&event);
        let delta = event.delta();

        // Pointer lock: freeze position, only send relative motion
        if let Some(focus) = pointer.current_focus() {
            let locked = find_constraint(&focus.0, &pointer)
                .is_some_and(|(_, s)| s.active && s.kind == ConstraintKind::Locked);
            if locked {
                let origin = window_origin_for_surface(self, &focus.0).unwrap_or(old_canvas);
                pointer.relative_motion(
                    self,
                    Some((focus, origin)),
                    &RelativeMotionEvent {
                        delta,
                        delta_unaccel: event.delta_unaccel(),
                        utime: Event::time(&event),
                    },
                );
                pointer.frame(self);
                return;
            }
        }

        // A confined pointer (e.g. a fullscreen game in its menu/inventory) must
        // not leave its surface or region. Capture the active confine now; the
        // prevent check after the new position is computed rejects an offending
        // move rather than clamping it — clamping to a region's bounding box
        // would let the cursor slip onto another output, after which the
        // constraint can never re-establish.
        let confined: Option<(FocusTarget, Option<RegionAttributes>)> =
            pointer.current_focus().and_then(|focus| {
                let (constraining_surface, snapshot) = find_constraint(&focus.0, &pointer)?;
                if !snapshot.active || snapshot.kind != ConstraintKind::Confined {
                    return None;
                }
                let region = snapshot.region;
                // A confine only restricts motion while the pointer is inside its
                // region; if it's currently outside, leave this motion free so it
                // can move back in — the same gate activation uses.
                if let Some(region) = &region
                    && let Some(origin) = window_origin_for_surface(self, &constraining_surface)
                    && !region.contains((old_canvas - origin).to_i32_round())
                {
                    return None;
                }
                Some((focus, region))
            });

        let cur_output = match self.active_output() {
            Some(o) => o,
            None => return,
        };

        // Read current output's state
        let (cur_camera, cur_zoom, cur_layout_pos) = {
            let os = crate::state::output_state(&cur_output);
            (os.camera, os.zoom, os.layout_position)
        };

        let output_size = crate::state::output_logical_size(&cur_output);

        // Convert old canvas pos to screen pos, add layout_position → old layout pos
        let old_screen = driftwm::canvas::canvas_to_screen(
            driftwm::canvas::CanvasPos(old_canvas),
            cur_camera,
            cur_zoom,
        )
        .0;
        let old_layout: Point<f64, smithay::utils::Logical> = Point::from((
            old_screen.x + cur_layout_pos.x as f64,
            old_screen.y + cur_layout_pos.y as f64,
        ));

        // Add delta to get new layout pos (libinput deltas are logical pixels = layout space)
        let new_layout: Point<f64, smithay::utils::Logical> =
            (old_layout.x + delta.x, old_layout.y + delta.y).into();

        // Find target output at new layout pos. A confined pointer is pinned to
        // its current output — it must never cross to one whose camera views a
        // different canvas region, after which the confine could never
        // re-establish. The reject below keeps it inside its surface in this
        // output's coordinate space.
        let (target_output, screen_pos) = if confined.is_none()
            && let Some(target) = self.output_at_layout_pos(new_layout)
        {
            if target != cur_output {
                // Cross to target output
                let target_lp = crate::state::output_state(&target).layout_position;
                let target_screen: Point<f64, smithay::utils::Logical> = (
                    new_layout.x - target_lp.x as f64,
                    new_layout.y - target_lp.y as f64,
                )
                    .into();
                (target, target_screen)
            } else {
                // Same output — compute screen pos within it
                let screen: Point<f64, smithay::utils::Logical> = (
                    new_layout.x - cur_layout_pos.x as f64,
                    new_layout.y - cur_layout_pos.y as f64,
                )
                    .into();
                (cur_output.clone(), screen)
            }
        } else {
            // No output at new pos, or a confined pointer staying put →
            // clamp to the current output.
            let clamped = clamp_to_output(
                ScreenPos((old_screen.x + delta.x, old_screen.y + delta.y).into()),
                output_size,
            )
            .0;
            (cur_output.clone(), clamped)
        };

        // Convert target-output-local screen pos to canvas via target's camera/zoom
        let (target_camera, target_zoom) = {
            let os = crate::state::output_state(&target_output);
            (os.camera, os.zoom)
        };
        let canvas_pos =
            driftwm::canvas::screen_to_canvas(ScreenPos(screen_pos), target_camera, target_zoom).0;

        let prev_focused_output = self.focused_output.clone();
        let prev_pointer_over_layer = self.pointer_over_layer;
        let prev_pointer_over_screen_space = self.pointer_over_screen_space;
        self.focused_output = Some(target_output.clone());

        let old_focus = pointer.current_focus();
        // Compute the focus once and use it for both motion and relative_motion,
        // so zwp_relative_pointer clients agree with wl_pointer about the target
        // surface — otherwise relative motion lands on a window underneath a
        // layer surface while wl_pointer.motion lands on the layer.
        let under = self.pointer_focus_under_pick(screen_pos, canvas_pos);

        // Reject a confined move that would leave the surface or its region:
        // forward only the relative delta (the app still tracks motion) and hold
        // the absolute cursor in place, so it can't cross to another output and
        // strand the constraint.
        if let Some((focus, region)) = &confined {
            let constraining_origin = find_constraint(&focus.0, &pointer)
                .and_then(|(c_surf, _)| window_origin_for_surface(self, &c_surf));
            let origin = constraining_origin.or_else(|| window_origin_for_surface(self, &focus.0));
            let leaves_surface = match under.as_ref() {
                Some((f, _)) => {
                    let old_c = find_constraint(&focus.0, &pointer).map(|(s, _)| s);
                    let new_c = find_constraint(&f.0, &pointer).map(|(s, _)| s);
                    match (old_c, new_c) {
                        (Some(o), Some(n)) => o != n,
                        _ => f.0 != focus.0,
                    }
                }
                None => true,
            };
            let leaves_region = match (region, origin) {
                (Some(region), Some(origin)) => {
                    !region.contains((canvas_pos - origin).to_i32_round())
                }
                // No region, or the confined surface's origin can't be located
                // (a confine not owned by a space window) — fall back to the
                // surface check rather than freeze the cursor.
                _ => false,
            };
            if leaves_surface || leaves_region {
                self.focused_output = prev_focused_output;
                self.pointer_over_layer = prev_pointer_over_layer;
                self.pointer_over_screen_space = prev_pointer_over_screen_space;
                pointer.relative_motion(
                    self,
                    Some((focus.clone(), origin.unwrap_or(old_canvas))),
                    &RelativeMotionEvent {
                        delta,
                        delta_unaccel: event.delta_unaccel(),
                        utime: Event::time(&event),
                    },
                );
                pointer.frame(self);
                return;
            }
        }

        // Promote an armed pick to a move once the drag clears the slop. Before
        // pointer.motion so the freshly installed grab receives this event.
        self.maybe_promote_pick(canvas_pos);
        self.dispatch_pointer_motion(under.clone(), canvas_pos, serial, time);
        pointer.relative_motion(
            self,
            under,
            &RelativeMotionEvent {
                delta,
                delta_unaccel: event.delta_unaccel(),
                utime: Event::time(&event),
            },
        );
        pointer.frame(self);
        self.update_decoration_cursor(canvas_pos);
        self.update_pointer_constraint(old_focus);
        self.check_hot_corners(&target_output, screen_pos);
        self.maybe_hover_focus(canvas_pos);
        self.refresh_cursor_edge_pan();
    }

    /// Cursor edge-pan: recompute the velocity from the cursor's *current*
    /// position every frame, rather than latching it on pointer-motion events.
    ///
    /// Re-evaluating from position each frame makes the pan speed stable — the
    /// same whether the cursor rests against the edge or is actively shoved into
    /// it. (A per-motion latch goes stale the instant the cursor stops, so a
    /// resting cursor would keep whatever speed the last motion event sampled,
    /// while a continuously-pushed one stays at full speed: pushing felt
    /// faster.) The speed is constant within the zone, not ramped by depth, so
    /// pushing deeper never speeds it up either — a steady glide, like a game's
    /// screen-edge scroll.
    ///
    /// Only the output the cursor is on is ever armed; every other output is
    /// disarmed, so a monitor the cursor leaves stops panning immediately
    /// instead of drifting on its own.
    pub(crate) fn refresh_cursor_edge_pan(&mut self) {
        // A cursor left resting in an edge zone would otherwise re-arm the pan
        // every frame and slide the camera around under the lock surface,
        // warping the pointer as it goes. `lock` clears the velocity once; this
        // is what keeps it cleared.
        if self.session_lock.is_locked() {
            return;
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        // During a grab (e.g. window move) the grab owns edge_pan_velocity.
        if pointer.is_grabbed() {
            return;
        }
        // A touch window-move owns edge_pan_velocity too; don't let the resting
        // (hidden) cursor's position overwrite it.
        if self.seat.get_touch().is_some_and(|t| t.is_grabbed()) {
            return;
        }
        if !self.cursor_edge_pan {
            return;
        }

        let active = self.active_output();
        let outputs: Vec<_> = self.space.outputs().cloned().collect();
        for o in &outputs {
            if active.as_ref() != Some(o) {
                self.clear_edge_pan(o);
            }
        }

        let Some(output) = active else {
            return;
        };
        // A fullscreen window owns the whole viewport — edge-panning the camera
        // out from under it just breaks the fullscreen surface.
        if self.is_output_fullscreen(&output) {
            self.clear_edge_pan(&output);
            return;
        }

        let (camera, zoom) = {
            let os = crate::state::output_state(&output);
            (os.camera, os.zoom)
        };
        let canvas_pos = pointer.current_location();
        let screen_pos =
            driftwm::canvas::canvas_to_screen(driftwm::canvas::CanvasPos(canvas_pos), camera, zoom)
                .0;

        // Floating bars/docks may reserve no exclusive zone, so there's nothing
        // to measure against -- hit-test directly instead, or hovering the bar
        // to click it also pans and fights the click with pointer warps.
        // Only Top/Overlay: Background/Bottom usually hold a full-output
        // wallpaper surface, which would match everywhere and kill cursor-pan.
        //
        // surface_under() on every surface rather than a bare layer_under():
        // a bar often spans the full width while only drawing a few clusters,
        // and a pass-through overlay's bbox may cover a bar beneath it — the
        // input regions make this exactly "would a click here hit a bar?".
        let over_layer_surface = [WlrLayer::Top, WlrLayer::Overlay].iter().any(|&layer| {
            self.layers_on_sorted(&output, layer)
                .iter()
                .any(|(surface, geo)| {
                    let surface_local = screen_pos - geo.loc.to_f64();
                    surface
                        .surface_under(surface_local, WindowSurfaceType::ALL)
                        .is_some()
                })
        });
        if over_layer_surface {
            self.clear_edge_pan(&output);
            return;
        }
        let usable = layer_map_for_output(&output).non_exclusive_zone();
        let velocity = cursor_edge_pan_velocity(
            screen_pos,
            usable,
            self.config.edge_pan_cursor_zone,
            self.config.edge_pan_max,
        );
        self.update_edge_pan_request(&output, velocity, screen_pos);
    }
}

#[cfg(test)]
mod hot_corner_tests {
    use super::{HotCorner, advance_hot_corner_latch};

    #[test]
    fn suppressed_entry_stays_latched_until_pointer_leaves() {
        let mut latched = None;

        // The caller may suppress this returned entry, but the location latch
        // has already advanced and motion within the corner is not a new entry.
        assert_eq!(
            advance_hot_corner_latch(&mut latched, Some(HotCorner::TopLeft)),
            Some(HotCorner::TopLeft)
        );
        assert_eq!(latched, Some(HotCorner::TopLeft));
        assert_eq!(
            advance_hot_corner_latch(&mut latched, Some(HotCorner::TopLeft)),
            None
        );

        assert_eq!(advance_hot_corner_latch(&mut latched, None), None);
        assert_eq!(latched, None);
        assert_eq!(
            advance_hot_corner_latch(&mut latched, Some(HotCorner::TopLeft)),
            Some(HotCorner::TopLeft)
        );
    }

    #[test]
    fn moving_directly_to_another_corner_is_a_new_entry() {
        let mut latched = Some(HotCorner::TopLeft);

        assert_eq!(
            advance_hot_corner_latch(&mut latched, Some(HotCorner::TopRight)),
            Some(HotCorner::TopRight)
        );
        assert_eq!(latched, Some(HotCorner::TopRight));
    }
}
