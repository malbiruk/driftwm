use crate::grabs::{MoveGrab, ResizeGrab};
use crate::state::{
    DriftWm, FocusTarget, MapPending, NavZoom, PopupGrabState, StageWindow, output_logical_size,
    output_state,
};
use crate::surface_tree::focus_belongs_to_toplevel;
use driftwm::window_ext::WindowExt;
use smithay::{
    desktop::{
        PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Window,
        find_popup_root_surface, get_popup_toplevel_coords, layer_map_for_output,
    },
    input::pointer::{CursorIcon, CursorImageStatus, Focus, GrabStartData},
    output::Output,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            Resource,
            protocol::{wl_output, wl_seat},
        },
    },
    utils::{IsAlive, Logical, Point, Rectangle, Serial},
    wayland::{
        input_method::InputMethodSeat,
        seat::WaylandFocus,
        shell::{
            wlr_layer::KeyboardInteractivity,
            xdg::{PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState},
        },
    },
};

impl XdgShellHandler for DriftWm {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        tracing::info!("New toplevel surface");
        let wl_surface = surface.wl_surface().clone();
        let window = Window::new_wayland_window(surface);

        // Place at screen center (no size offset — size unknown until first commit).
        // The `map_pending` entry will trigger placement once size is known.
        let pos = self
            .active_output()
            .and_then(|o| self.space.output_geometry(&o))
            .map(|geo| {
                let cam = self.camera();
                let z = self.zoom();
                driftwm::canvas::CanvasLoc::truncated(Point::from((
                    cam.x + geo.size.w as f64 / (2.0 * z),
                    cam.y + geo.size.h as f64 / (2.0 * z),
                )))
            })
            .unwrap_or_else(|| driftwm::canvas::CanvasLoc::rounded(self.config.home));

        // Snapshot the focus anchor so `auto_placement_pos` can anchor a new
        // window beside it once mapping steals focus; see `focused_anchor_element`.
        // Read before `map_window`: a focus intent still naming this wl_surface,
        // left by a toplevel that died on it, would then resolve to the new
        // window itself.
        let anchor = self
            .focused_anchor_element()
            .map(|a| self.placement_anchor(a));

        // Initial configure is deferred to the first commit, whose placement
        // pass (`place_if_pending`) sends it, so rule-resolved state (size,
        // decoration_mode, tiled) can be batched into a single configure.
        // Sending one here would produce a configure with unresolved state,
        // and a second on first commit — SDL2/SCTK clients have historically
        // desynced on back-to-back initial configures.
        self.map_window(window.clone(), pos, false);
        self.raise_window(&window, false);
        self.enforce_below_windows();
        // A new live window must land in the durable session: the debounced
        // flush records live windows, so a crash or SIGKILL past the next one
        // restores it.
        self.session_store_mark_dirty();
        // Don't focus here: a pre-buffer wl_keyboard.enter is unusable, and
        // set_focus is a no-op when the target is unchanged, so focusing now
        // would trap the client unfocused (the on-commit re-focus does nothing).
        // Focus is delivered once mapped, on first commit; activation is
        // likewise deferred to that commit so it can ride the placement
        // configure instead of arriving as a premature standalone one.
        self.map_pending.insert(wl_surface, MapPending::new(anchor));
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        tracing::info!("New popup surface");

        let popup = PopupKind::Xdg(surface);
        self.unconstrain_popup(&popup);

        if let Err(err) = self.popups.track_popup(popup) {
            tracing::warn!("error tracking popup: {err}");
        }
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        // A toolkit can hide a popover this way and show its surface again.
        crate::state::end_popup_membership(surface.wl_surface(), self.space.outputs());
    }

    fn grab(&mut self, surface: PopupSurface, _seat: wl_seat::WlSeat, serial: Serial) {
        tracing::info!("Popup grab requested");
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };

        // Reject grabs whose root (or a popup of it) isn't focused — xdg-shell requires
        // popup grabs to follow user input on the focused window — or is a
        // layer nobody can see. A misbehaving (or hostile) client otherwise
        // steals input through a hidden window or layer.
        //
        // smithay keeps one popup grab chain per seat and kills a client whose
        // grab doesn't extend the chain's topmost live popup, so a live popup
        // on another root wins quietly. `current_grab` skips destroyed popups
        // and returns the root when none is left; smithay's own check accepts
        // the grab then, once its cleanup finds no live popup, whether or not
        // that root is still alive.
        let another_roots_chain = self.popup_grab.as_ref().is_some_and(|g| {
            g.root != root && g.grab.current_grab().is_some_and(|top| top.0 != g.root)
        });
        if !self.popup_grab_allowed(&root) || another_roots_chain {
            self.track_popup_for_dismissal(kind.wl_surface());
            let _ = smithay::desktop::PopupManager::dismiss_popup(&root, &kind);
            return;
        }

        // Another root's grab still recorded here holds no live popup, but its
        // teardown ends the seat-wide chain: run it before this menu joins the
        // chain, not from the focus change below, where it would end this
        // menu's grab as it is born.
        if self.popup_grab.as_ref().is_some_and(|g| g.root != root) {
            self.tear_down_popup_grab();
        }

        let popup_surface = kind.wl_surface().clone();
        let root_focus = FocusTarget(root.clone());
        let Ok(mut grab) = self.popups.grab_popup(root_focus, kind, &self.seat, serial) else {
            return;
        };

        let keyboard = self.seat.get_keyboard().unwrap();
        let pointer = self.seat.get_pointer().unwrap();

        // Give a pointer grab only when the root can't hold the keyboard — a
        // layer surface with no keyboard interactivity, or any popup while an
        // input method owns the keyboard. A keyboard grab there would be torn
        // down on the next focus recompute, since focus can't land on the root.
        let has_keyboard_grab = !self.seat.input_method().keyboard_grabbed()
            && self.layer_interactivity(&root) != Some(KeyboardInteractivity::None);

        // Refuse a grab that would clobber an unrelated live grab. A nested
        // submenu is fine — its serial (or its parent's, via previous_serial)
        // matches the existing grab.
        let keyboard_mismatch = has_keyboard_grab
            && keyboard.is_grabbed()
            && !(keyboard.has_grab(serial)
                || grab.previous_serial().is_none_or(|s| keyboard.has_grab(s)));
        let pointer_mismatch = pointer.is_grabbed()
            && !(pointer.has_grab(serial)
                || grab.previous_serial().is_none_or(|s| pointer.has_grab(s)));
        if keyboard_mismatch || pointer_mismatch {
            self.track_popup_for_dismissal(&popup_surface);
            grab.ungrab(PopupUngrabStrategy::All);
            return;
        }

        // A shell can switch its bar from `None` to `OnDemand` only as it
        // opens a menu on it, after the click that would have granted
        // on-demand focus. Grant it here, or the next focus recompute finds
        // the keyboard away from the grab root and tears the grab down,
        // closing the menu. Only once the grab is accepted, and before the
        // keyboard grab is set, which would ignore the focus change.
        if self.layer_interactivity(&root) == Some(KeyboardInteractivity::OnDemand) {
            self.focus_layer_if_on_demand(
                Some(root.clone()),
                smithay::utils::SERIAL_COUNTER.next_serial(),
            );
        }

        if has_keyboard_grab {
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        self.popup_grab = Some(PopupGrabState {
            root,
            grab,
            has_keyboard_grab,
        });
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.positioner = positioner;
        });
        self.unconstrain_popup(&PopupKind::Xdg(surface.clone()));
        surface.send_repositioned(token);
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        output: Option<wl_output::WlOutput>,
    ) {
        let wl_surface = surface.wl_surface().clone();
        let client_output = output.and_then(|wo| smithay::output::Output::from_resource(&wo));
        if self.queues_geometry_request(&wl_surface) {
            self.pending_fullscreen.insert(wl_surface, client_output);
            return;
        }
        let window = self.window_for_surface(&wl_surface);
        if let Some(window) = window {
            let target = self.resolve_fullscreen_output(&wl_surface, client_output);
            self.enter_fullscreen(&window, target);
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.pending_fullscreen.remove(surface.wl_surface());
        if let Some(output) = self.find_fullscreen_output_for_surface(surface.wl_surface()) {
            self.exit_fullscreen_on(&output);
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        let wl_surface = surface.wl_surface().clone();
        if self.queues_geometry_request(&wl_surface) {
            self.pending_fit.insert(wl_surface);
            return;
        }
        let window = self.window_for_surface(&wl_surface);
        if let Some(window) = window {
            self.decoration_fit(&window);
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        let wl_surface = surface.wl_surface().clone();
        self.pending_fit.remove(&wl_surface);
        let window = self.window_for_surface(&wl_surface);
        if let Some(window) = window {
            self.decoration_unfit(&window);
        }
    }

    // driftwm has no minimize concept, but a client that minimizes itself
    // stalls: xdg-shell carries no "minimized" state, so the toolkit stops
    // drawing and only clears its internal minimized flag on a configure with
    // `Activated`. The exclusive-activation gate would suppress that configure
    // when the window is already the activated one (idempotent, sends nothing),
    // so force `Activated` unconditionally here to un-stick the client.
    fn minimize_request(&mut self, surface: ToplevelSurface) {
        surface.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Activated);
        });
        surface.send_configure();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let wl_surface = surface.wl_surface().clone();
        // Collect first to avoid holding an immutable borrow on the stage
        let window = self.window_for_surface(&wl_surface);
        // Restore the per-output camera/zoom first if the destroyed window
        // was fullscreen. Keyed by surface, not the window lookup above: on
        // the crash path `Space::refresh` may already have dropped the dead
        // window, and skipping this would leak the fullscreen entry and leave
        // the camera parked forever. (The focus chooser below also evaluates
        // visibility against the home output's camera, which stays parked
        // until this runs.)
        let fs_output = self.find_fullscreen_output_for_surface(&wl_surface);
        // Captured before the teardown drops the entry: a markless
        // (suspend_on_close) conversion of a fullscreen self-close must seat
        // the stand-in at the pre-fullscreen rect, not the fullscreen-sized
        // buffer parked at the camera origin.
        let fullscreen_restore_rect = fs_output.as_ref().and_then(|output| {
            self.stage.fullscreen_on(&output.name()).map(|entry| {
                driftwm::canvas::CanvasRect::new(entry.saved_location, entry.saved_size)
            })
        });
        // Also captured before the teardown: the close fade is placed in screen
        // space and has to start where the picture was drawn, which for a window
        // that under-filled the output is its centred offset, not the corner.
        let fullscreen_centre = self.fullscreen_centre_of(fs_output.as_ref());
        if let Some(ref output) = fs_output {
            self.stage.take_fullscreen(&output.name());
            // Two statements, not one `if let`: the scrutinee's MutexGuard
            // lives to the end of the body, deadlocking the re-lock inside.
            let ret = output_state(output).fullscreen_return.take();
            if let Some(ret) = ret {
                self.restore_fullscreen_view(output, ret.camera, ret.zoom);
            }
        }
        // Belt and suspenders: a dead window whose surface no longer resolves
        // can't match above; sweep any fullscreen entry it left behind.
        self.reap_dead_fullscreen();

        // A young window that adopted a stand-in's slot gives it back, in place
        // of the conversion below; a fullscreen one does not.
        if let Some(window) = &window
            && fs_output.is_none()
            && self.give_back_slot(window, &wl_surface)
        {
            self.cleanup_surface_state(&wl_surface);
            self.forget_young_window(&wl_surface);
            self.forget_front_window(&wl_surface);
            return;
        }

        // A live suspend mark, or an eligible client-initiated close under
        // `suspend_on_close`, converts the window into a compositor-drawn
        // stand-in in place instead of destroying it. Runs before the
        // focus-follow / unmap path below and before `cleanup_surface_state`,
        // which the conversion relies on to purge the surface-keyed state.
        if let Some(window) = &window
            && let Some(mut conv) =
                self.resolve_suspend_conversion(&wl_surface, window, fullscreen_restore_rect)
        {
            // Crossfade the dying window over the stand-in that takes its rect
            // (fade in place, scale 1). Capture precedes the stage surgery.
            self.snapshot_closing_window(
                window,
                &wl_surface,
                fs_output.as_ref(),
                fullscreen_centre,
                true,
            );
            // A toggle ends with the window: the stand-in takes the opened frame
            // and neighbours follow back. A window with no canvas frame (a pin
            // closing itself) can't carry the follow out, nor can one closing
            // under a move or resize grab, so either is captured as worn.
            if !self.move_or_resize_grab_is_live()
                && self
                    .snap_rect_for(&StageWindow::Client(window.clone()))
                    .is_some()
                && let Some(undo) = self.decoration_undo_plan(window, conv.rect)
            {
                // The follow re-maps what it moves, which raises it; a close
                // leaves the stack as it was.
                let stack: Vec<StageWindow> = self.stage.windows().cloned().collect();
                self.shift_fit_cluster(window, undo.worn, undo.opened, None);
                for element in &stack {
                    self.stage.raise(element);
                }
                conv.csd = undo.csd;
            }
            self.convert_to_suspended(window, &wl_surface, conv);
            self.cleanup_surface_state(&wl_surface);
            self.forget_young_window(&wl_surface);
            self.forget_front_window(&wl_surface);
            return;
        }

        if let Some(ref window) = window {
            // Flatten the dying window into a fade-out snapshot before it leaves
            // the stage (fullscreen closes fade screen-space on the home output),
            // and before focus moves on, so its ring keeps the colour it was
            // drawn in. Skip when the surface is already dead — `destroyed`
            // (which fires first on a client disconnect) then owns the snapshot,
            // so this can't stack a second double-alpha fade for the same window.
            if wl_surface.alive() {
                self.snapshot_closing_window(
                    window,
                    &wl_surface,
                    fs_output.as_ref(),
                    fullscreen_centre,
                    false,
                );
            }
            // Pick a window to follow when the destroyed one was focused.
            // Priority: explicit parent (xdg_toplevel.set_parent), then the
            // MRU history entry that's spatially related (cluster member or
            // overlap), then plain MRU. Spatial fallback covers transient/
            // OAuth windows that auto-placement snapped near the launcher
            // but don't carry a parent_surface relation.
            let follow = window
                .parent_surface()
                .and_then(|ps| {
                    let parent = self.window_for_surface(&ps)?;
                    Some(
                        self.topmost_modal_child(&parent)
                            .filter(|mc| mc != window)
                            .unwrap_or(parent),
                    )
                })
                .or_else(|| {
                    self.first_spatially_related_in_history(&StageWindow::Client(window.clone()))
                });

            // After the pick above, which reads the cluster around the fit, and
            // before the visibility check below, which has to see where the
            // members land.
            self.release_fit_push(window);

            // When auto-navigation is off, dropping an off-screen follow target
            // guarantees focus never lands somewhere the user can't see. A
            // window hidden for a deferred adopt is dropped either way: it reads
            // as off screen, so with auto-navigation on it would be kept as a
            // target that can neither be focused nor panned to — suppressing the
            // fallback tiers that would have found a real one.
            let follow = follow.filter(|t| {
                !self.hidden_by_deferred_adopt(t)
                    && (self.config.auto_navigate_on_close || self.window_fully_in_viewport(t))
            });

            let keyboard = self.seat.get_keyboard().unwrap();
            let current_focus = keyboard.current_focus();
            let no_keyboard_focus = current_focus.is_none();
            let focus_on_this_toplevel = current_focus
                .as_ref()
                .is_some_and(|f| focus_belongs_to_toplevel(&f.0, &wl_surface));
            let was_last_focused = self
                .stage
                .focus_history()
                .first()
                .is_some_and(|last_focused| last_focused == window);
            // A focused suspended window holds no seat focus and isn't in
            // history, so `no_keyboard_focus`/`was_last_focused` would otherwise
            // fire and steal focus from it when any unrelated window is
            // destroyed. The user is looking at the suspended window — leave it.
            let focus_is_suspended = matches!(
                self.window_focus,
                Some(crate::state::FocusIntent::Suspended(_))
            );
            if let Some(place) = self.visible_place_behind(window) {
                // A splash or sign-in window leaves the focus it has to what it
                // stood in front of, and the view where it is.
                let has_focus = self
                    .window_focus_surface()
                    .is_some_and(|t| focus_belongs_to_toplevel(&t.0, &wl_surface));
                if has_focus {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    match place {
                        StageWindow::Client(target) => self.raise_and_focus(&target, serial),
                        StageWindow::Suspended(s) => self.set_suspended_focus(s.id, serial),
                    }
                    // As in `navigate_to_window_on`.
                    self.hover_follows_camera = false;
                }
            } else if !focus_is_suspended
                && (focus_on_this_toplevel || was_last_focused || no_keyboard_focus)
            {
                if let Some(target) = follow {
                    // Pan only if the follow target isn't already fully on
                    // screen — set_focus alone is enough when the user can
                    // already see where focus is going.
                    if self.window_fully_in_viewport(&target) {
                        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                        self.raise_and_focus(&target, serial);
                        // As in `navigate_to_window_on`.
                        self.hover_follows_camera = false;
                    } else {
                        self.navigate_to_window(&target, NavZoom::Keep);
                    }
                } else {
                    // No follow target. Pick first MRU entry; if it's
                    // completely off the destroyed window's home output, fall
                    // back to the nearest visible window (by canvas distance
                    // from the destroyed window's center). If nothing is
                    // visible, clear focus rather than focus the void.
                    //
                    // Prefer the fullscreen output when the destroyed window
                    // was fullscreen: after the camera restore above, the
                    // window's location is still pinned to the old fullscreen
                    // camera, so output_for_window may misroute to the
                    // cursor's monitor.
                    let home = fs_output
                        .clone()
                        .or_else(|| self.output_for_window(window))
                        .or_else(|| self.active_output());
                    let mru = self
                        .stage
                        .focus_history()
                        .iter()
                        .filter_map(|w| w.client())
                        .find(|w| *w != window)
                        .cloned();
                    let target = match (home.as_ref(), mru) {
                        (Some(out), Some(m)) if self.window_intersects_viewport_on(&m, out) => {
                            Some(m)
                        }
                        (Some(out), _) => {
                            let from = self.window_visual_center(window).unwrap_or_else(|| {
                                let loc = self.stage.position_of(window).unwrap_or_default();
                                let size = window.geometry().size;
                                Point::from((
                                    loc.x() + size.w as f64 / 2.0,
                                    loc.y() + size.h as f64 / 2.0,
                                ))
                            });
                            self.nearest_visible_window_on(from, out, Some(window))
                        }
                        (None, _) => None,
                    };

                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    if let Some(target) = target {
                        self.raise_and_focus(&target, serial);
                        self.hover_follows_camera = false;
                    } else {
                        self.set_window_focus(None, serial);
                    }
                }
            }
            self.unmap_window(window);
            // The window left the stage; the durable record must follow, or a
            // stale flush could re-save a window the user closed minutes ago.
            self.session_store_mark_dirty();
        }
        // Must run after the focus-follow block above: that derives the dying
        // window's snap rect from stable_snap_rects (and, on a cache miss, live
        // geometry reading its decorations/pinned entries), so clear last.
        self.cleanup_surface_state(&wl_surface);
        self.forget_young_window(&wl_surface);
        self.forget_front_window(&wl_surface);
    }

    fn move_request(&mut self, surface: ToplevelSurface, _seat: wl_seat::WlSeat, serial: Serial) {
        let wl_surface = surface.wl_surface().clone();
        if driftwm::config::applied_rule(&wl_surface).is_some_and(|r| r.widget_is_immovable()) {
            return;
        }
        let Some(window) = self.window_for_surface(&wl_surface) else {
            return;
        };

        // Client-initiated xdg move_request: the client asked to move itself,
        // not its cluster neighbors. Clients don't know about clusters, so
        // always single-window.
        let pointer = self.seat.get_pointer().unwrap();
        if let Some(start_data) = check_grab(&pointer, &wl_surface) {
            if pointer_moves_or_resizes(&pointer) {
                return;
            }
            // Pinned windows move in screen space. A canvas grab would only
            // shuffle the loc-synced canvas position while the window keeps
            // rendering at its fixed `screen_pos` — i.e. the drag would do nothing.
            if self.stage.is_pinned(&window) {
                self.start_pinned_move(
                    &pointer,
                    &window,
                    start_data.location,
                    start_data.button,
                    serial,
                );
                return;
            }
            let Some(initial_window_location) = self.stage.position_of(&window) else {
                return;
            };
            let Some(output) = self.active_output() else {
                return;
            };
            // Moving re-anchors the window, invalidating any fill restore point.
            self.stage.clear_fill(&window);
            self.arm_interactive_move(&window);
            let grab = MoveGrab::new(
                start_data,
                window,
                initial_window_location,
                output,
                Vec::new(),
            );
            pointer.set_grab(self, grab, serial, Focus::Clear);
            return;
        }

        // Touch-initiated move: a CSD client dragging its own titlebar requests
        // the move off a touch grab, not a pointer grab. (SSD titlebars are moved
        // by the compositor's own hit-test in `input/touch.rs`, never via here.)
        if let Some(touch) = self.seat.get_touch()
            && let Some(touch_start) = check_touch_grab(&touch, &wl_surface)
        {
            // A repeated request, as `pointer_moves_or_resizes` describes.
            if touch
                .with_grab(|_, grab| grab.is::<MoveGrab>() || grab.is::<ResizeGrab>())
                .unwrap_or(false)
            {
                return;
            }
            // Stop any camera coast before building the grab — the offset
            // converts the down-time canvas point with the live camera, so a
            // coast between down and this request would skew it.
            if self.stage.is_pinned(&window) {
                self.cancel_animations();
                let Some(grab) = self.build_touch_pinned_move_grab(&window, touch_start, 1) else {
                    return;
                };
                // Revoke the client's in-flight touch sequence (see the canvas branch below).
                self.cancel_unframed_touch();
                self.arm_interactive_move(&window);
                touch.set_grab(self, grab, serial);
                return;
            }
            let Some(initial_window_location) = self.stage.position_of(&window) else {
                return;
            };
            // The finger's own panel: other input can move the focused output
            // between the touch-down and this request.
            let Some(output) = self
                .touch_state
                .output_of_seat_slot(touch_start.slot)
                .cloned()
                .or_else(|| self.active_output())
            else {
                return;
            };
            // The finger's `down` was forwarded to the client (Forward mode), and
            // smithay routes touch motion/up to the slot's stored focus regardless
            // of the grab — so revoke what the client holds before the compositor
            // takes over the drag. What a frame already settled stays with the
            // client (`dev/docs/todo.md`).
            self.cancel_unframed_touch();
            // Moving re-anchors the window, invalidating any fill restore point.
            self.stage.clear_fill(&window);
            self.arm_interactive_move(&window);
            let grab = MoveGrab::new_touch(
                touch_start,
                window,
                initial_window_location,
                output,
                1,
                Vec::new(),
            );
            touch.set_grab(self, grab, serial);
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        let wl_surface = surface.wl_surface().clone();
        if driftwm::config::applied_rule(&wl_surface).is_some_and(|r| r.widget_is_immovable()) {
            return;
        }
        let Some(window) = self.window_for_surface(&wl_surface) else {
            return;
        };

        let pointer = self.seat.get_pointer().unwrap();
        let Some(start_data) = check_grab(&pointer, &wl_surface) else {
            return;
        };
        if pointer_moves_or_resizes(&pointer) {
            return;
        }

        let Some(initial_window_location) = self.stage.position_of(&window) else {
            return;
        };
        let initial_window_size = window.geometry().size;

        // Bail before any side effects — leaving ResizeState, the toplevel's
        // Resizing flag, and the cursor in "resize" mode without an active
        // grab would desync the client and the visual cursor.
        let Some(output) = self.active_output() else {
            return;
        };

        // Pinned windows resize in screen space (see start_compositor_resize_with_edge).
        let pinned_site = self.stage.pin_of(&window).cloned();
        let pinned_initial_screen_pos = pinned_site.as_ref().map(|s| s.screen_pos);
        let pinned_output = pinned_site
            .as_ref()
            .and_then(|s| self.output_by_name(&s.output));

        self.begin_client_resize(
            &window,
            &wl_surface,
            edges,
            initial_window_size,
            pinned_initial_screen_pos,
        );

        self.cursor.grab_cursor = true;
        self.cursor.cursor_status = CursorImageStatus::Named(resize_cursor(edges));

        // CSD windows trigger resize through xdg_toplevel.resize() when
        // the user drags the client-drawn border. Honor the config flag so
        // edge-drag propagation behaves identically for SSD and CSD windows.
        let cluster_resize =
            if self.config.decoration_resize_snapped && pinned_initial_screen_pos.is_none() {
                self.cluster_snapshot_for_resize(&StageWindow::Client(window.clone()), edges)
            } else {
                crate::state::ClusterResizeSnapshot::empty()
            };
        let constraints = crate::grabs::SizeConstraints::for_window(&window);
        let locked_ratio = crate::grabs::locked_ratio_for(&window, initial_window_size);
        let grab_output = pinned_output.unwrap_or(output);
        let grab = ResizeGrab::new(
            start_data,
            window,
            edges,
            initial_window_location,
            initial_window_size,
            grab_output,
            constraints,
            cluster_resize,
            pinned_initial_screen_pos,
            locked_ratio,
        );
        pointer.set_grab(self, grab, serial, Focus::Clear);
    }
}

/// Validate that the pointer has an active grab starting on the given surface.
/// Returns the `GrabStartData` if the button click that started the grab
/// originated on this surface (preventing a client from stealing another's grab).
fn check_grab(
    pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> Option<GrabStartData<DriftWm>> {
    let start_data = pointer.grab_start_data()?;
    let (focus, _) = start_data.focus.as_ref()?;

    // The button press must have been on this surface (or a child of it)
    if !focus.same_client_as(&surface.id()) {
        return None;
    }

    Some(start_data)
}

/// A move or resize grab already holds the pointer. A repeated request passes
/// `check_grab` on that grab's own start data, and a second grab built from it
/// would start over from the window's moved position and size, counting the
/// drag so far twice.
fn pointer_moves_or_resizes(pointer: &smithay::input::pointer::PointerHandle<DriftWm>) -> bool {
    pointer
        .with_grab(|_, grab| grab.is::<MoveGrab>() || grab.is::<ResizeGrab>())
        .unwrap_or(false)
}

/// Touch analogue of `check_grab`: validate that the active touch grab started
/// on (a child of) the given surface, returning its start data.
fn check_touch_grab(
    touch: &smithay::input::touch::TouchHandle<DriftWm>,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> Option<smithay::input::touch::GrabStartData<DriftWm>> {
    let start_data = touch.grab_start_data()?;
    let (focus, _) = start_data.focus.as_ref()?;

    if !focus.same_client_as(&surface.id()) {
        return None;
    }

    Some(start_data)
}

impl DriftWm {
    /// Make `popup` findable by a grab dismissal. A layer's popup joins its
    /// root's popup tree on its first commit, and a grab sent before that is
    /// answered inside it, so until then a dismissal finds nothing.
    fn track_popup_for_dismissal(
        &mut self,
        popup: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        self.popups.commit(popup);
    }

    /// Decide whether a popup grab on `root` should be honored.
    ///
    /// Rules:
    ///   - When the session is locked, only the active lock surface(s) may grab.
    ///   - When `root` is a regular xdg-toplevel, keyboard focus must be on it or
    ///     its popups. Otherwise a hidden / unfocused client could steal input.
    ///   - Layer-shell and canvas-layer parents pass while they can be seen —
    ///     they grab as part of normal panel/menu behavior and aren't governed
    ///     by window focus. One with no buffer, or a screen layer behind a
    ///     fullscreen window, would take input for a menu nobody can see. Only
    ///     screen layers are checked against fullscreen: a canvas layer under a
    ///     fullscreen window still passes.
    ///   - Any other root passes.
    pub(crate) fn popup_grab_allowed(
        &self,
        root: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> bool {
        if self.session_lock.is_locked() {
            return self
                .lock_surfaces
                .values()
                .any(|ls| ls.wl_surface() == root);
        }

        let is_window = self
            .stage
            .windows()
            .any(|w| w.wl_surface().as_deref() == Some(root));
        if !is_window {
            // Applied state: a grab in the same flush as a re-map commit held
            // by a buffer-readiness blocker is refused; rare enough to accept.
            return self.find_layer(root).is_none_or(|layer| {
                crate::state::layer_is_mapped(&layer) && !self.layer_hidden_by_fullscreen(root)
            });
        }

        // A menu's first key moves the focus onto its grabbed popup, and a
        // submenu can grab after that.
        let keyboard = self.seat.get_keyboard().unwrap();
        keyboard
            .current_focus()
            .is_some_and(|f| focus_belongs_to_toplevel(&f.0, root))
    }

    /// Output a popup parent at `point` should be constrained against: the
    /// active output when it shows the point, else any output that does, else
    /// the active one. Popups are overwhelmingly pointer-triggered, and default
    /// cameras make every viewport show the same canvas region, so preferring
    /// the pointer's output avoids resolving by output registration order.
    fn output_showing_parent(&self, point: Point<f64, Logical>) -> Option<Output> {
        let active = self.active_output();
        if let Some(output) = &active
            && self.output_shows_canvas_point(output, point)
        {
            return active;
        }
        self.output_showing_canvas_point(point).or(active)
    }

    /// Canvas region currently shown by the output that displays a parent
    /// centered at `center`, relative to the parent's `origin`. `None` when
    /// there are no outputs at all: nothing to constrain against, so callers
    /// leave the popup's geometry alone.
    ///
    /// Not the culling rect: its margin past the right and bottom edges would
    /// let a popup end off screen. The origin is the camera rounded as outputs
    /// are synced; the size counts only canvas pixels wholly inside the view.
    fn parent_visible_canvas_rect(
        &self,
        center: Point<f64, Logical>,
        origin: driftwm::canvas::CanvasLoc,
    ) -> Option<Rectangle<i32, Logical>> {
        let output = self.output_showing_parent(center)?;
        let (camera, zoom) = {
            let os = output_state(&output);
            (os.camera, os.zoom)
        };
        let viewport = output_logical_size(&output);
        let rel = Point::from((camera.x.round(), camera.y.round())) - origin.to_f64();
        Some(Rectangle::new(
            Point::from((
                driftwm::canvas::rel_i32(rel.x),
                driftwm::canvas::rel_i32(rel.y),
            )),
            (
                (f64::from(viewport.w) / zoom).floor() as i32,
                (f64::from(viewport.h) / zoom).floor() as i32,
            )
                .into(),
        ))
    }

    /// Apply xdg positioner constraint adjustments so the popup stays within
    /// the output bounds. Works for both xdg-toplevel and layer-shell parents.
    pub(crate) fn unconstrain_popup(&self, popup: &PopupKind) {
        let PopupKind::Xdg(surface) = popup else {
            return;
        };

        let Ok(root) = find_popup_root_surface(popup) else {
            return;
        };

        // The target rect for constraining, in parent-surface-relative coordinates.
        // We need to figure out where the root surface is on the output and express
        // the output bounds relative to the popup's toplevel.
        let target = if let Some(window) = self
            .stage
            .windows()
            .find(|w| w.wl_surface().as_deref() == Some(&root))
        {
            let mut target = if let Some(site) = self.stage.pin_of(window)
                && let Some(pin_output) = self.output_by_name(&site.output)
            {
                // A pinned window is fixed to its output's screen space and
                // renders at scale 1.0, so the target is the plain output rect
                // relative to the pin site — no camera, no zoom. If the pin
                // target is gone, fall through to the canvas path below.
                let mut screen = Rectangle::from_size(output_logical_size(&pin_output));
                screen.loc -= site.screen_pos;
                screen
            } else {
                // Parent is an xdg window — target is the *visible canvas area* in
                // window-relative coords, not the raw output_geo, because the screen
                // is a (camera, zoom) viewport onto the canvas: when zoomed/panned,
                // output_geo translated by window_loc describes a phantom screen far
                // from the popup's anchor, and the positioner mis-flips the popup to
                // "fit" it.
                let window_loc = self.stage.position_of(window).unwrap_or_default();
                let size = window.geometry().size;
                let center = Point::from((
                    window_loc.x() + size.w as f64 / 2.0,
                    window_loc.y() + size.h as f64 / 2.0,
                ));
                let Some(visible) = self.parent_visible_canvas_rect(center, window_loc) else {
                    return;
                };
                visible
            };
            target.loc -= get_popup_toplevel_coords(popup);
            target
        } else if let Some(cl) = self
            .canvas_layers
            .iter()
            .find(|cl| cl.surface.wl_surface() == &root)
            && let Some(pos) = cl.position
        {
            // Parent is a canvas-positioned layer surface. Resolve its output from
            // the widget's centre, not its origin, so a widget whose top-left has
            // scrolled off every viewport still resolves to the output showing it.
            // Uses bbox() rather than bbox_with_popups(): the latter would fold this
            // popup (and any open sibling) into the point deciding its own output.
            let mut widget_bbox = cl.surface.bbox().to_f64();
            widget_bbox.loc += pos.to_f64();
            let center = Point::from((
                widget_bbox.loc.x + widget_bbox.size.w / 2.0,
                widget_bbox.loc.y + widget_bbox.size.h / 2.0,
            ));
            // Constrain to the visible canvas area (accounts for zoom), in
            // layer-surface-relative coordinates.
            let Some(mut target) = self.parent_visible_canvas_rect(center, pos) else {
                return;
            };
            target.loc -= get_popup_toplevel_coords(popup);
            target
        } else {
            // Parent is a layer surface — find the output whose map holds it.
            // The search takes one guard per output and drops it before the
            // next; re-locking the *same* output's map (as the lookup below
            // does) while a guard is still alive would deadlock.
            let output = self
                .space
                .outputs()
                .find(|o| {
                    layer_map_for_output(o)
                        .layers()
                        .any(|l| l.wl_surface() == &root)
                })
                .cloned()
                .or_else(|| self.active_output());
            let output = match output {
                Some(o) => o,
                None => return,
            };
            let output_geo = self.space.output_geometry(&output).unwrap_or_default();
            let map = layer_map_for_output(&output);
            let layer_geo = map
                .layers()
                .find(|l| l.wl_surface() == &root)
                .and_then(|l| map.layer_geometry(l))
                .unwrap_or_default();
            drop(map);

            let mut target = Rectangle::from_size(output_geo.size);
            // Translate into layer-surface-relative coordinates
            target.loc -= layer_geo.loc;
            target.loc -= get_popup_toplevel_coords(popup);
            target
        };

        surface.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
        surface.send_configure().ok();
    }
}

/// Map resize edge to the appropriate directional cursor icon.
pub(crate) fn resize_cursor(edges: xdg_toplevel::ResizeEdge) -> CursorIcon {
    match edges {
        xdg_toplevel::ResizeEdge::Top => CursorIcon::NResize,
        xdg_toplevel::ResizeEdge::Bottom => CursorIcon::SResize,
        xdg_toplevel::ResizeEdge::Left => CursorIcon::WResize,
        xdg_toplevel::ResizeEdge::Right => CursorIcon::EResize,
        xdg_toplevel::ResizeEdge::TopLeft => CursorIcon::NwResize,
        xdg_toplevel::ResizeEdge::TopRight => CursorIcon::NeResize,
        xdg_toplevel::ResizeEdge::BottomLeft => CursorIcon::SwResize,
        xdg_toplevel::ResizeEdge::BottomRight => CursorIcon::SeResize,
        _ => CursorIcon::Default,
    }
}
