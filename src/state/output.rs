use std::collections::HashMap;
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use smithay::backend::drm::DrmError;
use smithay::desktop::Window;
use smithay::output::{Mode, Output, Scale};
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::seat::WaylandFocus;

use driftwm::canvas::{CanvasLoc, ScreenPos, clamp_to_output};
use driftwm::config::OutputPosition;
use driftwm::output_scale::{LayoutRect, OutputRects, guess_scale, scale_gap};
use driftwm::protocols::output_management::{ModeInfo, OutputHeadState};
use driftwm::sharp_zoom::{ZoomRest, sharp_scale};
use driftwm::stage::StageElement;

#[cfg(test)]
use super::OutputState;
use super::{
    CameraSeed, DriftWm, ErrorSource, SessionLock, StageWindow, canvas_render_loc,
    init_output_state, output_logical_size, output_state,
};

impl DriftWm {
    /// Resolve an output name (the stage's fullscreen key) back to the live
    /// `Output`. `None` if the output was disconnected in the meantime.
    pub fn output_by_name(&self, name: &str) -> Option<Output> {
        self.space.outputs().find(|o| o.name() == name).cloned()
    }

    /// `output` is this very mapped output, not a placeholder. Identity, never
    /// the name: a handle a client kept from before an output went off and on
    /// again carries the name of the output that replaced it.
    pub fn output_is_live(&self, output: &Output) -> bool {
        self.space.outputs().any(|o| o == output)
            && !self.disconnected_outputs.contains(&output.name())
    }

    /// The output the pointer is currently on; falls back to the first output.
    pub fn active_output(&self) -> Option<Output> {
        self.focused_output
            .clone()
            .or_else(|| self.space.outputs().next().cloned())
    }

    /// The output an element is on: its pin's, the one it is fullscreen on, the
    /// active output if no fullscreen window covers it and its viewport contains
    /// the element's center, else the first uncovered output whose viewport
    /// does, else the first output whose viewport does, else the active output.
    /// Viewports overlap by default, so the pointer's output has to win over
    /// registration order or every per-output decision about the element would
    /// follow the first-plugged monitor. A covered output's parked view shows
    /// nothing the user sees, so it is the answer only when no uncovered
    /// output shows the element: otherwise an activation would exit a
    /// fullscreen window for an element in plain view elsewhere.
    /// Element-generic: a stand-in resolves by center containment like a client.
    pub fn output_for_window<Q>(&self, window: &Q) -> Option<Output>
    where
        StageWindow: PartialEq<Q>,
        Q: StageElement,
    {
        // A pinned window is fixed to one output regardless of canvas geometry.
        if let Some(site) = self.stage.pin_of(window) {
            return self.output_by_name(&site.output);
        }
        // A fullscreen window is parked at its output's camera origin, which
        // another output with an overlapping view can show too.
        if let Some(name) = self.stage.fullscreen_output_of(window) {
            return self.output_by_name(name);
        }
        let loc = self.stage.position_of(window)?;
        let size = window.size();
        let center: Point<f64, Logical> =
            Point::from((loc.x() + size.w as f64 / 2.0, loc.y() + size.h as f64 / 2.0));
        self.active_output()
            .filter(|active| {
                !self.is_output_fullscreen(active) && self.output_shows_canvas_point(active, center)
            })
            .or_else(|| self.uncovered_output_showing_canvas_point(center))
            .or_else(|| self.output_showing_canvas_point(center))
            .or_else(|| self.active_output())
    }

    /// `output_showing_canvas_point`, skipping outputs a fullscreen window covers.
    fn uncovered_output_showing_canvas_point(&self, point: Point<f64, Logical>) -> Option<Output> {
        self.space
            .outputs()
            .find(|output| {
                !self.is_output_fullscreen(output) && self.output_shows_canvas_point(output, point)
            })
            .cloned()
    }

    /// True if `output`'s viewport currently shows the canvas point.
    pub fn output_shows_canvas_point(&self, output: &Output, point: Point<f64, Logical>) -> bool {
        let (camera, zoom) = {
            let os = output_state(output);
            (os.camera, os.zoom)
        };
        let visible =
            driftwm::canvas::visible_canvas_rect(camera, output_logical_size(output), zoom);
        visible.contains(CanvasLoc::truncated(point).to_f64())
    }

    /// First output whose viewport shows the canvas point. Callers that have a
    /// preferred output (the pointer's, say) should test it with
    /// `output_shows_canvas_point` first, as `output_for_window` does: viewports
    /// overlap by default — every output starts centered on `[navigation] home`
    /// — so the first match is registration order, not proximity.
    pub fn output_showing_canvas_point(&self, point: Point<f64, Logical>) -> Option<Output> {
        self.space
            .outputs()
            .find(|output| self.output_shows_canvas_point(output, point))
            .cloned()
    }

    /// Retire every virtual placeholder output (the ones held while all physical
    /// monitors were unplugged): exit any fullscreen entered on them, drain their
    /// enters, unmap them from the [`Space`], and drop their render state. Clears
    /// the placeholder set and focus so the next connected output bootstraps as a
    /// fresh first output.
    ///
    /// Empty set is a no-op — importantly it leaves `focused_output` untouched, so
    /// a second real monitor connecting doesn't reset focus.
    pub fn retire_placeholders(&mut self) {
        if self.disconnected_outputs.is_empty() {
            return;
        }
        let placeholders: Vec<Output> = self
            .space
            .outputs()
            .filter(|o| self.disconnected_outputs.contains(&o.name()))
            .cloned()
            .collect();
        for old in &placeholders {
            // A window can have entered fullscreen while headless (the
            // placeholder is a normal space output); exit it or the stage entry
            // outlives its output.
            self.exit_fullscreen_on(old);
            // Windows never enter placeholder outputs (membership refresh excludes
            // them) and a screen-anchored layer surface created while headless is
            // closed at once, but one closed at the unplug stays in the
            // placeholder's layer map until its client destroys it, and the map's
            // arrange enters it there; drain those enters so clients see the old
            // output's leave before the new output's enter.
            old.leave_all();
            // Its view may have moved since the unplug held it: a window mapped
            // while headless flies the camera to it.
            self.hold_view_for_reconnect(old);
            self.space.unmap_output(old);
            self.render.remove_output(&old.name());
        }
        self.disconnected_outputs.clear();
        self.focused_output = None;
    }

    /// Hold `output`'s view for its reconnect, as the view a flight under way
    /// lands on, and keep it in the session file, which keeps every output not
    /// mapped.
    fn hold_view_for_reconnect(&mut self, output: &Output) {
        let (camera, zoom) = self.landing_view_on(output);
        let (x, y) = driftwm::canvas::viewport_center(camera, zoom, output_logical_size(output));
        self.unplugged_cameras
            .insert(output.name(), (CameraSeed::Center { x, y }, zoom));
        self.session_store
            .durable_cameras
            .insert(output.name(), (camera, zoom));
    }

    /// Backend-independent connect policy for a freshly created output. The
    /// backend has already set its mode and transform (and scale, where it has
    /// one) and created the `wl_output` global, but NOT its layout position —
    /// this owns that plus the per-output viewport state, focus bootstrap,
    /// [`Space`] mapping, and re-anchoring of orphaned pinned windows.
    ///
    /// `saved` holds any persisted `(viewport seed, zoom)` per output name to
    /// restore. `asked` is the layout position a client turns the output on at,
    /// if it gave one: the layout is then the client's, and no other moves.
    pub fn output_connected(
        &mut self,
        output: &Output,
        saved: &HashMap<String, (CameraSeed, f64)>,
        asked: Option<Point<i32, Logical>>,
    ) {
        // Retire first: a placeholder would hold a place in the layout below.
        self.retire_placeholders();

        let taken: Vec<_> = self.space.outputs().map(layout_rect).collect();
        let position = asked.unwrap_or_else(|| self.wanted_position(output, &taken));
        tracing::info!(
            "output {}: layout position ({}, {})",
            output.name(),
            position.x,
            position.y
        );
        output.change_current_state(None, None, None, Some(position));

        // Each new output gets its own camera, its viewport centered on home,
        // or on the canvas point nearest it so a fresh monitor does not open
        // on the void.
        let logical = output_logical_size(output);
        let home = match self.canvas_bounds_connecting(Some(logical)) {
            Some(rect) => rect.nearest_inside(self.config.home),
            None => self.config.home,
        };
        let camera = Point::from((
            home.x - logical.w as f64 / 2.0,
            home.y - logical.h as f64 / 2.0,
        ));
        init_output_state(output, camera, self.config.drift, position);

        // Restore per-output camera/zoom from the state file if available. The
        // seed is resolved to an internal camera first, so the bounds check
        // guards the value actually assigned: a seed outside sane bounds (a
        // hand-edit / corruption reaching here via the runtime file, which has
        // no validation of its own) is ignored so the output keeps its default
        // camera instead of an inf/NaN viewport.
        // The view held since this output was unplugged wins over `saved`,
        // whose state-file entry can predate the unplug; for a placeholder's
        // output the retire above has just refreshed it.
        let held = self.unplugged_cameras.get(&output.name()).copied();
        if let Some((seed, saved_zoom)) = held.or_else(|| saved.get(&output.name()).copied()) {
            // A zoom outside the configured range is clamped on the view's
            // centre, not discarded; only one no config could allow is.
            let zoom = if (driftwm::canvas::MIN_ZOOM_FLOOR..=driftwm::canvas::ZOOM_MAX_LIMIT)
                .contains(&saved_zoom)
            {
                let lower = self
                    .config
                    .zoom_min
                    .fixed_floor()
                    .unwrap_or(driftwm::canvas::MIN_ZOOM_FLOOR);
                saved_zoom.clamp(lower, self.config.zoom_max)
            } else {
                saved_zoom
            };
            let saved_cam = seed.resolve_rezoomed(saved_zoom, zoom, logical);
            if super::session_store::valid_camera_seed(saved_cam, zoom) {
                let mut os = output_state(output);
                os.camera = saved_cam;
                os.zoom = zoom;
                tracing::info!(
                    "output {}: restored camera ({:.1}, {:.1}) zoom {zoom:.2}",
                    output.name(),
                    saved_cam.x,
                    saved_cam.y,
                );
            } else {
                tracing::warn!(
                    "output {}: ignoring out-of-range saved camera/zoom (zoom {saved_zoom})",
                    output.name()
                );
            }
        }
        // Mapped below, so the state file lists this output's view again.
        self.unplugged_cameras.remove(&output.name());

        // The first output created takes focus and the pointer.
        if self.focused_output.is_none() {
            self.focused_output = Some(output.clone());
            let size = output_logical_size(output);
            let (cam, zoom) = {
                let os = output_state(output);
                (os.camera, os.zoom)
            };
            let center = Point::from((
                cam.x + size.w as f64 / (2.0 * zoom),
                cam.y + size.h as f64 / (2.0 * zoom),
            ));
            self.warp_pointer(center);
        }

        // Map at the potentially-restored camera.
        let effective_camera = {
            let mut os = output_state(output);
            os.synced_camera = CanvasLoc::rounded(os.camera);
            os.synced_zoom = os.zoom;
            // A restored view is at rest: windows that kept a sharp scale
            // across the unplug are not told plain, then sharp again.
            os.sharp_rest = ZoomRest::seeded(os.zoom);
            os.camera
        };
        self.space
            .map_output(output, effective_camera.to_i32_round());
        self.recompute_canvas_density();

        // A no-op when no windows exist, so this is safe at boot too.
        self.reassign_orphaned_pinned(output);
        // A monitor back under its name can have another size.
        self.reseat_pins_on(output);
        if asked.is_none() {
            self.make_room_for(output);
        }
        self.update_scale_gap_error();
        // No client has bound the new wl_output global yet: none may be
        // dispatched between its creation and here. Foreign-toplevel
        // output_enter follows each bind (`OutputHandler::output_bound`), and
        // only for an output already mapped; ext-workspace output_enter is
        // reconciled per frame in `refresh`.
    }

    /// Backend-independent disconnect policy for an output. Runs whether the
    /// output is the last surviving one or not: the "last output" path keeps the
    /// [`Output`] mapped as a virtual placeholder (so `active_output()` stays
    /// `Some` while a monitor is replugged) but still needs the grab/gesture/
    /// focus cleanup.
    ///
    /// Every client-facing leave (`wl_surface.leave`, foreign-toplevel
    /// `output_leave`) is sent here, i.e. before the caller disables the
    /// `wl_output` global — a leave sent after global removal arrives with a NULL
    /// `wl_output` and segfaults clients that don't null-check it. The caller owns
    /// the `wl_output` global teardown and must run it *after* this returns.
    /// `active_outputs` bookkeeping likewise stays with the caller, symmetric with
    /// where it was inserted.
    pub fn output_disconnected(&mut self, output: &Output, is_last: bool) {
        // Send wl_surface.leave while clients' wl_output proxies are still valid.
        // Once the global is disabled, clients destroy their proxy on
        // global_remove — a leave sent after that (normally by the next
        // Space::refresh) arrives in libwayland with a NULL wl_output argument and
        // segfaults clients that don't null-check it. leave_all also clears
        // smithay's enter tracking, so the later refresh-driven leave is a no-op.
        output.leave_all();

        driftwm::protocols::foreign_toplevel::send_output_leave_all(
            &mut self.foreign_toplevel_state,
            output,
        );
        driftwm::protocols::ext_workspace::send_output_leave(&mut self.ext_workspace_state, output);
        self.image_copy_capture_state.remove_output(output);
        self.screencopy_state.remove_output(output);
        self.gamma_control_manager_state.output_removed(output);

        // Fail + drop pending captures that can no longer render — a stranded entry
        // hangs the client and leaks its buffer fd. Toplevel captures drain on any
        // output's render path, but when this was the *last* output no CRTC remains
        // to run them (the virtual placeholder is never rendered), so they're dead.
        // Screencopy's Drop sends failed() itself; ext-image-copy frames must be
        // failed explicitly.
        self.pending_screencopies.retain(|s| s.output() != output);
        {
            use driftwm::protocols::image_copy_capture::PendingCaptureKind;
            use smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_frame_v1::FailureReason;
            let mut i = 0;
            while i < self.pending_captures.len() {
                let dead = match &self.pending_captures[i].kind {
                    PendingCaptureKind::Output(o) => o == output,
                    PendingCaptureKind::Toplevel(_) => is_last,
                };
                if dead {
                    self.pending_captures
                        .swap_remove(i)
                        .frame
                        .failed(FailureReason::Unknown);
                } else {
                    i += 1;
                }
            }
        }

        // Close layer surfaces hosted on this output. They'll re-anchor against
        // remaining outputs on their next configure round-trip.
        for layer in smithay::desktop::layer_map_for_output(output).layers() {
            layer.layer_surface().send_close();
        }

        // The pointer unset below would end a menu's grab without dismissing the
        // menu or clearing its record, on whichever output the menu is open.
        let menu_dismissed = self.popup_grab.is_some();
        if menu_dismissed {
            self.tear_down_popup_grab();
        }

        // Grabs (move/resize/pan/navigate) clone the Output and keep mutating its
        // per-output state on every motion. Cancel before the output goes away.
        if let Some(pointer) = self.seat.get_pointer() {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            pointer.unset_grab(
                self,
                serial,
                smithay::backend::input::InputTime::from_millis(0),
            );
        }
        if self.gesture_output.as_ref().is_some_and(|go| go == output) {
            self.gesture_output = None;
            self.gesture_state = None;
        }

        self.exit_fullscreen_on(output);
        // After the fullscreen exit, which puts back the view from before the
        // fullscreen. A last monitor's placeholder writes its live view to the
        // session file until it is retired.
        self.hold_view_for_reconnect(output);
        self.render.remove_output(&output.name());
        self.lock_surfaces.remove(output);
        self.redraws_needed.remove(output);
        self.stop_awaiting_lock_frame(output);
        self.dpms_off_outputs.remove(output);
        self.pending_dpms.remove(output);

        if is_last {
            // Keep the Output mapped as a virtual placeholder so active_output()
            // and other queries stay Some while no monitor is attached. It has no
            // DRM surface and its wl_output global is retired, so it's purely an
            // input-routing/coordinate-system anchor.
            tracing::warn!(
                "Last output disconnected — keeping virtual output '{}'",
                output.name()
            );
            self.disconnected_outputs.insert(output.name());
        } else {
            self.space.unmap_output(output);
            // Reassign screen-pinned windows on the gone output to a survivor.
            let pin_target = self.space.outputs().next().cloned();
            if let Some(target) = pin_target {
                self.reassign_orphaned_pinned(&target);
            }
            self.recompute_decoration_scale();
            output_state(output).fullscreen_return = None;
            self.stage.take_fullscreen(&output.name());
            self.hot_corner_latch.take_if(|(o, _)| o == output);

            if self.focused_output.as_ref().is_some_and(|fo| fo == output) {
                self.focused_output = self.space.outputs().next().cloned();
                if let Some(ref new_out) = self.focused_output {
                    let (cam, zoom, size) = {
                        let os = output_state(new_out);
                        let sz = output_logical_size(new_out);
                        (os.camera, os.zoom, sz)
                    };
                    if self.session_lock.is_locked() {
                        // `warp_pointer` declines under a lock, and the stored
                        // location is screen-space against the output that just
                        // left — on a smaller survivor it would render outside
                        // the framebuffer until some relative motion clamped it
                        // back. Nothing to re-center on here: the lock surface
                        // is screen-fixed.
                        let pointer = self.seat.get_pointer().unwrap();
                        let clamped = clamp_to_output(ScreenPos(pointer.current_location()), size);
                        pointer.set_location(clamped.0);
                    } else {
                        let center = Point::from((
                            cam.x + size.w as f64 / (2.0 * zoom),
                            cam.y + size.h as f64 / (2.0 * zoom),
                        ));
                        self.warp_pointer(center);
                    }
                }
            }
        }
        self.update_scale_gap_error();
        // Its output-power objects fail once it is unmapped or a placeholder.
        driftwm::protocols::output_power::OutputPowerState::refresh(self);

        // Last, so neither this output's lock surface nor the active output
        // still naming this one can steer the pick.
        match self.session_lock {
            // The keyboard may be on the lock surface just dropped.
            SessionLock::Locked { .. } => self.focus_lock_surface(),
            // Hands out no keyboard, as a lock-surface commit before `Locked`
            // does not: entering `Locked` hands it out.
            SessionLock::Pending { .. } => {}
            SessionLock::Unlocked => {
                if menu_dismissed {
                    // The torn-down grab left the keyboard where it was, so the
                    // pointer unset had none to hand back.
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    self.update_keyboard_focus(serial);
                }
            }
        }
    }

    /// Disable and schedule removal of a `wl_output` global.
    pub fn remove_output_global(
        &mut self,
        global: smithay::reexports::wayland_server::backend::GlobalId,
    ) {
        self.display_handle
            .disable_global::<DriftWm>(global.clone());
        let dh = self.display_handle.clone();
        let timer = Timer::from_duration(Duration::from_secs(10));
        if let Err(e) = self
            .loop_handle
            .insert_source(timer, move |_, _, _: &mut DriftWm| {
                dh.remove_global::<DriftWm>(global.clone());
                TimeoutAction::Drop
            })
        {
            tracing::warn!("Failed to schedule wl_output global removal: {e:?}");
        }
    }

    /// Disables an output at runtime through the disconnect machinery.
    /// `Err` if the DRM surface could not be cleared; the head stays enabled.
    pub fn disable_output(&mut self, output: &Output) -> Result<(), DrmError> {
        let name = output.name();
        // A placeholder is a mapped output too.
        let is_last = self.space.outputs().count() <= 1;

        // Stop scanout before the policy can keep this output as a placeholder,
        // which has no DRM surface. The global's teardown stays after
        // output_disconnected so the client-facing leaves reach a valid global.
        if let Some(device) = self
            .udev_devices
            .values()
            .find(|device| device.crtc_for_output(output).is_some())
            .cloned()
        {
            match device.clear_surface_for_output(output) {
                // Only a successful clear drops smithay's pending_frame; after a
                // failed one a flip is still in the air, and forgetting the
                // CRTC's frame state would miscount the next VBlank.
                Ok(Some(crtc)) => {
                    self.frames_pending.remove(&crtc);
                    self.rejected_flip_retried.remove(&crtc);
                    self.fence_failures.remove(&crtc);
                    self.forget_lock_frame(crtc);
                    if let Some(token) = self.estimated_vblank_timers.remove(&crtc) {
                        self.loop_handle.remove(token);
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    // Nothing is unmapped yet; keep rendering and let Apply report it.
                    self.redraws_needed.insert(output.clone());
                    return Err(e);
                }
            }
        }

        self.output_disconnected(output, is_last);
        self.active_outputs.remove(output);
        self.disabled_outputs.insert(name.clone(), output.clone());
        self.redraws_needed.remove(output);
        self.pending_mode_changes.remove(&name);
        if let Some(global) = self.output_globals.remove(&name) {
            self.remove_output_global(global);
        }
        Ok(())
    }

    /// Turns `off` back on as a new `Output`, the way a replug comes back: a
    /// client that kept a `wl_output` of the old one, which it cannot release
    /// below version 3, must hear no `wl_surface.enter` on it.
    /// Returns the new output, in `mode` and at `position` if given, and at the
    /// scale for that mode if `off`'s scale follows its mode.
    pub fn enable_output(
        &mut self,
        off: &Output,
        mode: Option<Mode>,
        position: Option<Point<i32, Logical>>,
    ) -> Output {
        let name = off.name();
        let mode = mode.or(off.current_mode());
        let scale = mode
            .and_then(|mode| self.scale_for_new_mode(off, mode))
            .unwrap_or(off.current_scale());
        let fresh = Output::new(name.clone(), off.physical_properties());
        fresh.change_current_state(mode, Some(off.current_transform()), Some(scale), None);
        if let Some(mode) = mode {
            fresh.set_preferred(mode);
        }
        let device = self
            .udev_devices
            .values()
            .find(|device| device.crtc_for_output(off).is_some())
            .cloned();
        if let Some(device) = &device {
            device.replace_output(off, &fresh);
        }
        self.disabled_outputs.remove(&name);
        self.redraws_needed.remove(off);

        // The view comes from `unplugged_cameras`, which the off filled.
        self.output_connected(&fresh, &HashMap::new(), position);
        {
            let (backend_owned_mode, render_only_transform) = {
                let os = output_state(off);
                (os.backend_owned_mode, os.render_only_transform)
            };
            let mut os = output_state(&fresh);
            os.backend_owned_mode = backend_owned_mode;
            os.render_only_transform = render_only_transform;
        }

        let global = fresh.create_global::<DriftWm>(&self.display_handle);
        self.output_globals.insert(name, global);
        // Only the udev backend reports the lock frames a member is awaited for.
        if device.is_some() {
            self.active_outputs.insert(fresh.clone());
        }
        self.redraws_needed.insert(fresh.clone());
        fresh
    }

    /// The scale `output`, just made in `mode`, connects at: its config
    /// entry's, else the one its physical size and `mode` call for.
    pub fn connect_scale(&self, output: &Output, mode: Mode) -> f64 {
        let (scale, automatic) = self.wanted_scale(output, Some(mode));
        if automatic {
            log_auto_scale(output, mode, scale);
        }
        scale
    }

    /// The scale `output` takes in `mode`: its config entry's, else the one its
    /// physical size and `mode` call for (1 with no mode), with `true` for the
    /// latter.
    pub(super) fn wanted_scale(&self, output: &Output, mode: Option<Mode>) -> (f64, bool) {
        match self
            .config
            .output_config(&output.name())
            .and_then(|c| c.scale)
        {
            Some(scale) => (scale, false),
            None => (mode.map_or(1.0, |mode| auto_scale(output, mode)), true),
        }
    }

    /// The position `output`'s config entry fixes, if it does.
    pub(super) fn fixed_position(&self, output: &Output) -> Option<Point<i32, Logical>> {
        match self.config.output_config(&output.name())?.position {
            OutputPosition::Fixed(x, y) => Some((x, y).into()),
            OutputPosition::Auto => None,
        }
    }

    /// Where `output` goes in the layout, at the size it has: its fixed
    /// position, else the leftmost one from 0 on that overlaps none of `taken`.
    pub(super) fn wanted_position(
        &self,
        output: &Output,
        taken: &[Rectangle<i32, Logical>],
    ) -> Point<i32, Logical> {
        self.fixed_position(output).unwrap_or_else(|| {
            let size = output_logical_size(output);
            let fits = |x: &i32| {
                let rect = Rectangle::new((*x, 0).into(), size);
                *x >= 0 && !taken.iter().any(|other| other.overlaps(rect))
            };
            let ends = taken.iter().map(|r| r.loc.x.saturating_add(r.size.w));
            let x = ends.chain([0]).filter(fits).min().unwrap_or(0);
            (x, 0).into()
        })
    }

    /// Puts `output` where [`Self::wanted_position`] says among `taken`, and adds
    /// it there. `resized` says that its size has changed already.
    pub(super) fn place_output(
        &mut self,
        output: &Output,
        resized: bool,
        taken: &mut Vec<Rectangle<i32, Logical>>,
    ) {
        let position = self.wanted_position(output, taken);
        let moved = output_state(output).layout_position != position;
        if moved {
            output_state(output).layout_position = position;
            output.change_current_state(None, None, None, Some(position));
        }
        if moved || resized {
            self.output_geometry_changed(output);
        }
        taken.push(layout_rect(output));
    }

    /// Moves the automatic outputs that `placed` covers to free places. The
    /// others stay where they are until a reload.
    fn make_room_for(&mut self, placed: &Output) {
        let place = layout_rect(placed);
        let (mut covered, others): (Vec<_>, Vec<_>) =
            self.space.outputs().cloned().partition(|o| {
                o != placed && self.fixed_position(o).is_none() && layout_rect(o).overlaps(place)
            });
        covered.sort_by_key(|o| layout_rect(o).loc.x);
        let mut taken = others.iter().map(layout_rect).collect();
        for output in covered {
            self.place_output(&output, false, &mut taken);
        }
    }

    /// `output`'s scale is automatic, so a new mode brings the scale for it:
    /// the backend does not own its mode, its config entry gives no scale, and
    /// its scale is the one its current mode calls for. A scale a client set
    /// to that same value counts, as the rule picks it anyway.
    fn scale_follows_mode(&self, output: &Output) -> bool {
        let backend_owned = output_state(output).backend_owned_mode;
        !backend_owned
            && self
                .config
                .output_config(&output.name())
                .and_then(|c| c.scale)
                .is_none()
            && output.current_scale().fractional_scale() == current_auto_scale(output)
    }

    /// The scale `output` takes with `mode`, where its scale follows its mode
    /// and `mode` calls for another one. Reads the old mode, so callers ask
    /// before writing the new one.
    fn scale_for_new_mode(&self, output: &Output, mode: Mode) -> Option<Scale> {
        if !self.scale_follows_mode(output) {
            return None;
        }
        let scale = auto_scale(output, mode);
        if scale == output.current_scale().fractional_scale() {
            return None;
        }
        log_auto_scale(output, mode, scale);
        Some(Scale::Fractional(scale))
    }

    /// Writes `mode`, which the backend has just staged, into `output`, with
    /// the scale for it where the scale follows the mode.
    pub fn mode_landed(&mut self, output: &Output, mode: Mode) {
        let scale = self.scale_for_new_mode(output, mode);
        output.change_current_state(Some(mode), None, scale, None);
        output.set_preferred(mode);
        self.output_geometry_changed(output);
    }

    /// The head an output-management client sees for `output`. An enabled
    /// head's current mode is appended when `modes` lacks it (a CVT mode this
    /// compositor made), so something is marked current.
    pub fn output_head_state(&self, output: &Output, mut modes: Vec<ModeInfo>) -> OutputHeadState {
        let name = output.name();
        let enabled = !self.disabled_outputs.contains_key(&name);
        let current_mode_index = output.current_mode().filter(|_| enabled).map(|mode| {
            modes
                .iter()
                .position(|m| {
                    m.width == mode.size.w && m.height == mode.size.h && m.refresh == mode.refresh
                })
                .unwrap_or_else(|| {
                    modes.push(ModeInfo {
                        width: mode.size.w,
                        height: mode.size.h,
                        refresh: mode.refresh,
                        preferred: false,
                    });
                    modes.len() - 1
                })
        });
        let physical = output.physical_properties();
        let position = output_state(output).layout_position;
        OutputHeadState {
            description: format!("{} {} ({name})", physical.make, physical.model),
            name,
            make: physical.make,
            model: physical.model,
            serial_number: physical.serial_number,
            physical_size: (physical.size.w, physical.size.h),
            modes,
            enabled,
            current_mode_index,
            position: (position.x, position.y),
            transform: output.current_transform(),
            scale: output.current_scale().fractional_scale(),
        }
    }

    /// Effective render transform for `window` in one pass: the pre-zoom,
    /// output-relative logical origin of its surface tree (geometry top-left
    /// minus `geometry().loc`) and the scale to render at. The single
    /// canvas↔screen chokepoint — every render/capture consumer routes through
    /// it so a pinned window is decided once, not re-inlined per site.
    ///
    /// - Normal window: `loc - geom_loc - camera`, scaled by `zoom`.
    /// - Pinned window on its output: `screen_pos - geom_loc`, scale `1.0`
    ///   (identity — no camera, no zoom).
    /// - Pinned window on any other output: `None` (don't render here).
    /// - `output = None` (off-screen canvas capture): pinned → `None` by
    ///   construction, so captures never include screen-pinned windows.
    pub fn window_render_transform(
        &self,
        window: &Window,
        output: Option<&Output>,
        camera: Point<f64, Logical>,
        zoom: f64,
    ) -> Option<(Point<f64, Logical>, f64)> {
        let loc = self.stage.position_of(window)?;
        let geom_loc = window.geometry().loc;
        // A fullscreen window is visible only on its own output. For any other
        // output — and for the off-screen capture pass (`output == None`) — it
        // must not render: it keeps a real canvas coord at its output's
        // camera origin, so another monitor's camera would otherwise pan over
        // it. On its own output it falls through to the canvas branch below,
        // which yields (0,0) at zoom 1 thanks to the camera-park.
        if self.stage.has_fullscreen()
            && let Some(fs_output) = window
                .wl_surface()
                .and_then(|s| self.find_fullscreen_output_for_surface(&s))
            && output != Some(&fs_output)
        {
            return None;
        }
        match self.stage.pin_of(window) {
            Some(site) => match output {
                Some(o) if o.name() == site.output => Some((
                    Point::from((
                        site.screen_pos.x as f64 - geom_loc.x as f64,
                        site.screen_pos.y as f64 - geom_loc.y as f64,
                    )),
                    1.0,
                )),
                _ => None,
            },
            None => Some((canvas_render_loc(loc, geom_loc, camera), zoom)),
        }
    }

    pub fn output_in_direction(
        &self,
        from: &Output,
        dir: &driftwm::config::Direction,
    ) -> Option<Output> {
        let from_center: Point<f64, Logical> = {
            let os = output_state(from);
            let size = output_logical_size(from);
            Point::from((
                os.layout_position.x as f64 + size.w as f64 / 2.0,
                os.layout_position.y as f64 + size.h as f64 / 2.0,
            ))
        };
        let (dx, dy) = dir.to_unit_vec();

        self.space
            .outputs()
            .filter(|o| *o != from)
            .filter_map(|o| {
                let os = output_state(o);
                let size = output_logical_size(o);
                let center: Point<f64, Logical> = Point::from((
                    os.layout_position.x as f64 + size.w as f64 / 2.0,
                    os.layout_position.y as f64 + size.h as f64 / 2.0,
                ));
                drop(os);
                let to_x = center.x - from_center.x;
                let to_y = center.y - from_center.y;
                let dist = (to_x * to_x + to_y * to_y).sqrt();
                if dist < 1.0 {
                    return None;
                }
                // dot > 0.5 ≈ alignment within ~60° of `dir`.
                let dot = (to_x * dx + to_y * dy) / dist;
                if dot > 0.5 {
                    Some((o.clone(), dist))
                } else {
                    None
                }
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(o, _)| o)
    }

    /// Output whose layout rectangle contains `pos`. Uses `layout_position` +
    /// mode size (NOT `space.output_geometry()`, which is zoom-cached).
    pub fn output_at_layout_pos(&self, pos: Point<f64, Logical>) -> Option<Output> {
        self.space
            .outputs()
            .find(|output| {
                let os = output_state(output);
                let lp = os.layout_position;
                drop(os);
                let size = output_logical_size(output);
                pos.x >= lp.x as f64
                    && pos.x < (lp.x + size.w) as f64
                    && pos.y >= lp.y as f64
                    && pos.y < (lp.y + size.h) as f64
            })
            .cloned()
    }

    /// layout_pos = (canvas - camera) * zoom + layout_position.
    #[cfg(test)]
    pub fn canvas_to_layout_pos(
        canvas_pos: Point<f64, Logical>,
        os: &OutputState,
    ) -> Point<f64, Logical> {
        let screen = driftwm::canvas::canvas_to_screen(
            driftwm::canvas::CanvasPos(canvas_pos),
            os.camera,
            os.zoom,
        )
        .0;
        Point::from((
            screen.x + os.layout_position.x as f64,
            screen.y + os.layout_position.y as f64,
        ))
    }

    /// canvas = (layout_pos - layout_position) / zoom + camera.
    #[cfg(test)]
    pub fn layout_to_canvas_pos(
        layout_pos: Point<f64, Logical>,
        os: &OutputState,
    ) -> Point<f64, Logical> {
        let screen = Point::from((
            layout_pos.x - os.layout_position.x as f64,
            layout_pos.y - os.layout_position.y as f64,
        ));
        driftwm::canvas::screen_to_canvas(driftwm::canvas::ScreenPos(screen), os.camera, os.zoom).0
    }

    /// Sync each output's position to its camera so render_output
    /// applies the canvas→screen transform.
    pub fn update_output_from_camera(&mut self) {
        let mut changed = false;
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            // An output with no mode has no geometry, and counts as changed on
            // every sync.
            let has_geometry = self.space.output_geometry(&output).is_some();
            let camera = {
                let mut os = output_state(&output);
                let synced = CanvasLoc::rounded(os.camera);
                if !has_geometry || os.synced_camera != synced || os.synced_zoom != os.zoom {
                    changed = true;
                }
                os.synced_camera = synced;
                os.synced_zoom = os.zoom;
                os.camera
            };
            self.space.map_output(&output, camera.to_i32_round());
        }
        if changed {
            self.sync_pinned_locs();
        }
    }

    /// Recompute `decoration_scale` and `canvas_decoration_scale` from current
    /// outputs. Call after output add/remove/scale change, and whenever an
    /// output's sharp factor changes, so SSD buffers re-render at the right
    /// density. With every factor at 1 the two are equal.
    ///
    /// An output holding a fullscreen return view counts with the factor it
    /// rested at, which its settle keeps: entering and leaving a fullscreen
    /// that restores the same zoom redraws no bar.
    pub fn recompute_decoration_scale(&mut self) {
        let (mut plain, mut canvas) = (1.0_f64, 1.0_f64);
        for output in self.space.outputs() {
            let scale = output.current_scale().fractional_scale();
            let factor = output_state(output).sharp_rest.factor();
            plain = plain.max(scale);
            canvas = canvas.max(sharp_scale(scale, factor));
        }
        self.decoration_scale = plain.ceil() as i32;
        self.canvas_decoration_scale = canvas.ceil() as i32;
    }

    /// Everything that follows a change of `output`'s mode, scale, transform or
    /// layout position. Call after the `change_current_state` that made it.
    pub fn output_geometry_changed(&mut self, output: &Output) {
        // First: the usable area is the old one until the layers are arranged.
        smithay::desktop::layer_map_for_output(output).arrange();
        self.recompute_decoration_scale();
        self.tell_output_scale(output);
        let size = output_logical_size(output);
        self.resize_fullscreen_for_output(output, size);
        self.resize_lock_surface_for_output(output, size);
        self.reseat_pins_on(output);
        self.render
            .output_geometry_changed(&output.name(), output.current_scale().fractional_scale());
        // Every output: the decoration scale is shared, and the others draw an
        // outline of this one's viewport.
        self.mark_all_dirty();
        self.output_config_dirty = true;
        self.update_scale_gap_error();
    }

    /// Shows in the error bar when an automatic scale has cut two outputs
    /// apart: they would touch with those outputs at scale 1, and are not
    /// connected now. Run wherever the outputs, their positions, their scales
    /// or the config's say over them change, never per frame.
    pub fn update_scale_gap_error(&mut self) {
        let rects: Vec<_> = self
            .space
            .outputs()
            .filter(|o| !self.disconnected_outputs.contains(&o.name()))
            .map(|o| {
                let position = output_state(o).layout_position;
                let size = output_logical_size(o);
                let now = LayoutRect {
                    x: position.x,
                    y: position.y,
                    w: size.w,
                    h: size.h,
                };
                let at_one = match o.current_mode() {
                    Some(mode) if self.scale_follows_mode(o) => {
                        let size = o.current_transform().transform_size(mode.size);
                        LayoutRect {
                            w: size.w,
                            h: size.h,
                            ..now
                        }
                    }
                    _ => now,
                };
                (o.name(), o.current_scale().fractional_scale(), now, at_one)
            })
            .collect();
        let outputs: Vec<_> = rects
            .iter()
            .map(|(name, _, now, at_one)| OutputRects {
                name,
                now: *now,
                at_one: *at_one,
            })
            .collect();
        match scale_gap(&outputs) {
            Some((scaled, other)) => {
                let scale = rects
                    .iter()
                    .find(|(name, ..)| name == scaled)
                    .map_or(1.0, |(_, scale, ..)| *scale);
                self.set_error(
                    ErrorSource::Outputs,
                    format!(
                        "outputs: {scaled} at scale {scale} leaves a gap to {other}, \
                         the pointer cannot cross. Set scale or position in [[outputs]]"
                    ),
                );
            }
            None => self.clear_error(ErrorSource::Outputs),
        }
    }

    /// Tell `output`'s screen-anchored layers and its lock surface the output's
    /// scale. Call after the scale may have changed: they hear it otherwise
    /// only at creation or on a commit, and a layer whose size the change
    /// leaves alone makes none. Windows and canvas layers follow through the
    /// membership pass, which reads the scale anew each time.
    pub fn tell_output_scale(&self, output: &Output) {
        for layer in smithay::desktop::layer_map_for_output(output).layers() {
            crate::handlers::layer_shell::send_layer_preferred_scale(layer, output);
        }
        if let Some(lock) = self.lock_surfaces.get(output) {
            crate::handlers::send_lock_preferred_scale(lock, output);
        }
    }
}

/// What `output` covers in the layout of all monitors.
pub(super) fn layout_rect(output: &Output) -> Rectangle<i32, Logical> {
    Rectangle::new(
        output_state(output).layout_position,
        output_logical_size(output),
    )
}

/// The scale `output`'s physical size calls for in `mode`.
fn auto_scale(output: &Output, mode: Mode) -> f64 {
    let size_mm = output.physical_properties().size;
    guess_scale((size_mm.w, size_mm.h), (mode.size.w, mode.size.h))
}

/// [`auto_scale`] in `output`'s current mode, 1 with none.
fn current_auto_scale(output: &Output) -> f64 {
    output
        .current_mode()
        .map_or(1.0, |mode| auto_scale(output, mode))
}

pub(super) fn log_auto_scale(output: &Output, mode: Mode, scale: f64) {
    let size_mm = output.physical_properties().size;
    tracing::info!(
        "output {}: scale {scale} from {}x{} mm at {}x{} px",
        output.name(),
        size_mm.w,
        size_mm.h,
        mode.size.w,
        mode.size.h,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use driftwm::canvas::{MomentumState, ViewVelocity};

    fn mock_output_state(
        camera: (f64, f64),
        zoom: f64,
        layout_position: (i32, i32),
    ) -> OutputState {
        OutputState {
            camera: Point::from(camera),
            zoom,
            zoom_target: None,
            zoom_animation_anchor: None,
            last_rendered_zoom: zoom,
            overview_return: None,
            camera_target: None,
            last_scroll_pan: None,
            zoom_step_detent: None,
            wheel_zoom_msec: None,
            wheel_zoom_flight: None,
            momentum: MomentumState::new(0.96),
            panning: false,
            edge_pan_velocity: None,
            edge_pan_screen_pos: None,
            edge_pan_delay: None,
            last_rendered_camera: Point::from(camera),
            synced_camera: CanvasLoc::default(),
            synced_zoom: 1.0,
            layout_position: Point::from(layout_position),
            home_return: None,
            fullscreen_return: None,
            active_bookmark: None,
            backend_owned_mode: false,
            render_only_transform: false,
            view_velocity: ViewVelocity::default(),
            sharp_rest: ZoomRest::seeded(zoom),
            touch_hand_on: false,
        }
    }

    #[test]
    fn canvas_to_layout_round_trip_zoom_1() {
        let os = mock_output_state((100.0, 200.0), 1.0, (0, 0));
        let canvas = Point::from((150.0, 250.0));
        let layout = DriftWm::canvas_to_layout_pos(canvas, &os);
        let back = DriftWm::layout_to_canvas_pos(layout, &os);
        assert!((back.x - canvas.x).abs() < 0.001);
        assert!((back.y - canvas.y).abs() < 0.001);
    }

    #[test]
    fn canvas_to_layout_round_trip_with_zoom() {
        let os = mock_output_state((50.0, 75.0), 2.0, (1920, 0));
        let canvas = Point::from((80.0, 100.0));
        let layout = DriftWm::canvas_to_layout_pos(canvas, &os);
        let back = DriftWm::layout_to_canvas_pos(layout, &os);
        assert!((back.x - canvas.x).abs() < 0.001);
        assert!((back.y - canvas.y).abs() < 0.001);
    }

    #[test]
    fn canvas_to_layout_known_values() {
        // camera=(100,200), zoom=2, layout_position=(1920,0)
        // screen = (canvas - camera) * zoom = (50-100)*2 = -100, (50-200)*2 = -300
        // layout = screen + layout_position = -100+1920 = 1820, -300+0 = -300
        let os = mock_output_state((100.0, 200.0), 2.0, (1920, 0));
        let canvas = Point::from((50.0, 50.0));
        let layout = DriftWm::canvas_to_layout_pos(canvas, &os);
        assert!((layout.x - 1820.0).abs() < 0.001);
        assert!((layout.y - (-300.0)).abs() < 0.001);
    }

    #[test]
    fn layout_to_canvas_known_values() {
        // layout=(1920,0), layout_position=(1920,0), zoom=1, camera=(500,300)
        // screen = layout - layout_position = (0, 0)
        // canvas = screen / zoom + camera = 0 + 500 = 500, 0 + 300 = 300
        let os = mock_output_state((500.0, 300.0), 1.0, (1920, 0));
        let layout = Point::from((1920.0, 0.0));
        let canvas = DriftWm::layout_to_canvas_pos(layout, &os);
        assert!((canvas.x - 500.0).abs() < 0.001);
        assert!((canvas.y - 300.0).abs() < 0.001);
    }

    #[test]
    fn round_trip_two_outputs_different_cameras() {
        let os_a = mock_output_state((0.0, 0.0), 1.0, (0, 0));
        let os_b = mock_output_state((500.0, 200.0), 0.5, (1920, 0));

        let canvas = Point::from((600.0, 300.0));
        // Through output A
        let layout_a = DriftWm::canvas_to_layout_pos(canvas, &os_a);
        let back_a = DriftWm::layout_to_canvas_pos(layout_a, &os_a);
        assert!((back_a.x - canvas.x).abs() < 0.001);
        assert!((back_a.y - canvas.y).abs() < 0.001);

        // Through output B
        let layout_b = DriftWm::canvas_to_layout_pos(canvas, &os_b);
        let back_b = DriftWm::layout_to_canvas_pos(layout_b, &os_b);
        assert!((back_b.x - canvas.x).abs() < 0.001);
        assert!((back_b.y - canvas.y).abs() < 0.001);
    }
}
