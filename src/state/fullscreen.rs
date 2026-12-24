use smithay::{
    desktop::Window,
    output::Output,
    utils::{Logical, Point, Rectangle, Size},
    wayland::seat::WaylandFocus,
};

use super::window_animation::{AnimSpace, ContentPolicy, GeometryRole};
use super::{DriftWm, FocusTarget, NavZoom, StageWindow};
use crate::input::constraint::{deactivate_constraint, find_constraint};
use crate::surface_tree::focus_belongs_to_toplevel;
use driftwm::canvas::CanvasLoc;
use driftwm::window_ext::WindowExt;

impl DriftWm {
    pub fn is_fullscreen(&self) -> bool {
        self.active_output()
            .is_some_and(|o| self.is_output_fullscreen(&o))
    }

    pub fn is_output_fullscreen(&self, output: &Output) -> bool {
        self.stage.fullscreen_on(&output.name()).is_some()
    }

    /// True if `window` is currently fullscreen on some output.
    pub fn is_window_fullscreen<Q>(&self, window: &Q) -> bool
    where
        StageWindow: PartialEq<Q>,
    {
        self.stage.is_fullscreen(window)
    }

    /// The fullscreen window on `output`, if any.
    pub fn fullscreen_window_on(&self, output: &Output) -> Option<Window> {
        self.stage
            .fullscreen_on(&output.name())
            .and_then(|fs| fs.window.client())
            .cloned()
    }

    /// The fullscreen window on the active output, if any.
    pub fn active_fullscreen_window(&self) -> Option<Window> {
        self.active_output()
            .and_then(|o| self.fullscreen_window_on(&o))
    }

    /// Resolve which output a window should fullscreen onto. An already-fullscreen
    /// window re-asserting with no requested output stays on its current output;
    /// otherwise a window-rule `output` wins, then the client-requested output,
    /// then the window's pin site output, then the active output. Unknown output
    /// names fall through to the next choice.
    ///
    /// Fullscreen exit re-pins a pinned window to its pin output, so resolving
    /// there on entry keeps enter/exit symmetric.
    pub fn resolve_fullscreen_output(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        client_output: Option<smithay::output::Output>,
    ) -> Option<smithay::output::Output> {
        // Toolkits re-assert fullscreen (no requested output) on focus changes;
        // an already-fullscreen window must stay put. Falling through would
        // re-resolve down the chain and yank it to the pin or active (cursor)
        // output, undoing a send-to-output move.
        if client_output.is_none()
            && let Some(current) = self.find_fullscreen_output_for_surface(surface)
        {
            return Some(current);
        }

        driftwm::config::applied_rule(surface)
            .and_then(|r| r.output)
            .and_then(|name| self.space.outputs().find(|o| o.name() == name).cloned())
            .or(client_output)
            .or_else(|| {
                self.window_for_surface(surface)
                    .and_then(|w| self.stage.pin_of(&w).map(|site| site.output.clone()))
                    .and_then(|name| self.output_by_name(&name))
            })
            .or_else(|| self.active_output())
    }

    /// Enter fullscreen for the given window on `target_output` (falling back to
    /// the active output): lock that output's viewport, expand window to fill it.
    pub fn enter_fullscreen(
        &mut self,
        window: &Window,
        target_output: Option<smithay::output::Output>,
    ) {
        self.enter_fullscreen_as(window, target_output, false);
    }

    /// [`Self::enter_fullscreen`]. `navigates` is for a window that opens straight
    /// into fullscreen, where without the fullscreen the view would go to it.
    pub(crate) fn enter_fullscreen_as(
        &mut self,
        window: &Window,
        target_output: Option<smithay::output::Output>,
        navigates: bool,
    ) {
        // Widgets, movable or not, never fullscreen. Pinned windows
        // do: they temporarily unpin into a normal fullscreen and re-pin on
        // exit (saved_pinned), so a PiP video can fill the screen and snap back.
        if window
            .wl_surface()
            .as_ref()
            .and_then(|s| driftwm::config::applied_rule(s))
            .is_some_and(|r| r.is_widget())
        {
            return;
        }
        // A stale requested output (disconnected between request and now) falls
        // back to the active output.
        let Some(output) = target_output
            .filter(|o| self.space.outputs().any(|x| x == o))
            .or_else(|| self.active_output())
        else {
            return;
        };

        // Re-asserting fullscreen while already fullscreen (some toolkits do
        // this on focus changes) must be idempotent. Falling through to the
        // exit+re-enter path would recapture `saved_size` from the window's
        // current geometry — the fullscreen viewport size, since the windowed
        // buffer was never committed in between — so a later exit "restores" to
        // full size and toggling can never recover. Keep the existing saved_*.
        if self
            .stage
            .fullscreen_on(&output.name())
            .is_some_and(|fs| &fs.window == window)
        {
            window.enter_fullscreen_configure(super::output_logical_size(&output));
            return;
        }

        // This window is already fullscreen on a *different* output: tear that
        // down first, so `saved_size` below is captured from its windowed
        // geometry (preferring the stored own size) rather than the
        // fullscreen viewport — same best-effort basis as the idempotent guard.
        if let Some(other) = window
            .wl_surface()
            .and_then(|s| self.find_fullscreen_output_for_surface(&s))
            && other != output
        {
            self.exit_fullscreen_on(&other);
        }

        // A different window is taking over this output's fullscreen: exit first.
        // Must target `output`, not the active output — they can differ when
        // fullscreen is requested on a specific monitor.
        if self.is_output_fullscreen(&output) {
            // Same reasoning: the displaced window's strip rides its exit
            // configure instead of arriving as a second back-to-back configure
            // once `activate_riding_batch` deactivates it below.
            if let Some(displaced) = self
                .stage
                .fullscreen_on(&output.name())
                .map(|fs| fs.window.clone())
            {
                displaced.set_activated(false);
            }
            self.exit_fullscreen_on(&output);
        }

        self.record_drawn_size(window);
        // The exit this supersedes can be the same-window cross-output one just
        // above, not only a prior fullscreen/fit/fill exit.
        self.drop_owed_recenter(window);

        let viewport_size = super::output_logical_size(&output);
        let saved_location = self.stage.position_of(window).unwrap_or_default();
        // The pre-fullscreen visual footprint, and the pin site if any, so the
        // entry animation can grow from where the window actually was.
        let windowed_size = window.geometry().size;
        let pre_pin_site = self.stage.pin_of(window).cloned();

        // Fit and fill membership both survive fullscreen, so the exit has to
        // hand the window back the rect the stage still believes it holds:
        // capture a size from the same era as the `saved_location` above, not
        // the window's own size, which a fit leaves at the pre-fit size: a stale
        // size with a current position. Both read the size last *configured*,
        // since both map to their new position without waiting for the ack: a
        // fullscreen pressed into that gap still finds committed geometry at
        // the pre-fit/pre-fill size, at the fitted/filled position. Otherwise
        // prefer the own size over geometry to dodge Chromium's CSD shrink
        // spiral.
        let saved_size = if self.stage.is_fill(window) || self.stage.is_fit(window) {
            super::configured_window_size(window)
        } else {
            self.own_size(window)
        };

        let (saved_camera, saved_zoom) = {
            let os = super::output_state(&output);
            (os.camera, os.zoom)
        };
        // Stage Activated before the fullscreen configure so it rides that send
        // — map/raise below don't carry activation, so a window that fullscreens
        // straight from a background placement (deferred fullscreen request)
        // would otherwise never receive the hint. Any displaced peer is
        // deactivated on the wire here. The navigation below would send it alone.
        self.activate_riding_batch(window);
        // A new window is placed in the view on the screen, which a flight leaves
        // behind. The navigation it skipped says where to come back to instead.
        if navigates
            && self.active_output().as_ref() == Some(&output)
            && (self.landing_view_on(&output) != (saved_camera, saved_zoom)
                || !self.window_intersects_viewport_on(window, &output))
        {
            let zoom = NavZoom::from_reset(self.config.zoom_reset_on_new_window);
            self.navigate_to_window_on(window, &output, zoom);
        }
        let (landing_camera, landing_zoom) = self.landing_view_on(&output);

        // A game that maps straight into fullscreen commits its first buffer at
        // a throwaway default before it learns it's fullscreen, and that size is
        // frozen into its own size (X11 clients via xwayland-satellite often map
        // 1x1 first). Restoring it verbatim on exit would shrink the window to
        // nothing, so a captured size below the client's min — or a floor, since
        // many clients declare none — falls back to a half-viewport default.
        const MIN_RESTORE_FLOOR: i32 = 100;
        let cons = crate::grabs::SizeConstraints::for_window(window);
        let (saved_size, saved_location) = if saved_size.w < cons.min.w.max(MIN_RESTORE_FLOOR)
            || saved_size.h < cons.min.h.max(MIN_RESTORE_FLOOR)
        {
            let size = Size::from((
                (viewport_size.w / 2).max(cons.min.w),
                (viewport_size.h / 2).max(cons.min.h),
            ));
            let loc = CanvasLoc::truncated(Point::from((
                landing_camera.x + viewport_size.w as f64 / 2.0 / landing_zoom,
                landing_camera.y + viewport_size.h as f64 / 2.0 / landing_zoom,
            ))) - Point::from((size.w / 2, size.h / 2));
            self.stage.set_drawn_size(window, None);
            (size, loc)
        } else {
            (saved_size, saved_location)
        };

        // Unpin into the fullscreen viewport; exit_fullscreen_on re-pins.
        let saved_pinned = self.stage.take_pin(window);

        self.stage
            .set_fullscreen(&output.name(), window.clone(), saved_location, saved_size);
        if window.geometry().size != viewport_size {
            self.stage
                .set_fullscreen_awaiting_size(&output.name(), Some(window.geometry().size));
        }
        super::output_state(&output).fullscreen_return = Some(super::FullscreenReturn {
            camera: landing_camera,
            zoom: landing_zoom,
            entry_view: (saved_camera, saved_zoom),
            pinned: saved_pinned,
        });

        window.enter_fullscreen_configure(viewport_size);

        // Lock the target output's viewport: stop all animations and momentum
        {
            let mut os = super::output_state(&output);
            os.zoom = 1.0;
            os.zoom_target = None;
            os.zoom_animation_anchor = None;
            os.camera_target = None;
            os.momentum.stop();
            os.overview_return = None;
        }

        // Snap camera to integer for pixel-perfect alignment. Write the
        // output's state directly: `set_camera` refuses to move a fullscreen
        // output (the window is pinned to its camera-origin), and this output's
        // stage fullscreen entry is already set above.
        let park = CanvasLoc::rounded(super::output_state(&output).camera);
        super::output_state(&output).camera = park.to_f64();

        // Place window at viewport origin and raise; activation already rode
        // the fullscreen configure staged above.
        self.map_window(window.clone(), park, false);

        // Grow from the pre-fullscreen visual rect, expressed in the now-locked
        // viewport (camera = park, zoom 1). Entering fullscreen unpins, so
        // the entry is Canvas and chases the camera-origin target.
        let (from_loc, from_size): (CanvasLoc, Size<i32, Logical>) =
            if let Some(site) = pre_pin_site.as_ref() {
                (
                    park + site.screen_pos,
                    Size::from((windowed_size.w.max(1), windowed_size.h.max(1))),
                )
            } else {
                (
                    park.moved_by(Point::from((
                        ((saved_location.x() - saved_camera.x) * saved_zoom).round(),
                        ((saved_location.y() - saved_camera.y) * saved_zoom).round(),
                    ))),
                    Size::from((
                        (windowed_size.w as f64 * saved_zoom).round().max(1.0) as i32,
                        (windowed_size.h as f64 * saved_zoom).round().max(1.0) as i32,
                    )),
                )
            };
        self.begin_geometry_animation_seeded(
            window,
            Rectangle::new(from_loc.to_f64(), from_size.to_f64()),
            AnimSpace::Canvas,
            Some(viewport_size),
            GeometryRole::FullscreenEntry {
                was_pinned: pre_pin_site.is_some(),
            },
            ContentPolicy::Cap,
            // Where this chase lands, for a window fullscreened in the same
            // commit that mapped it: it fades in already fullscreen rather than
            // showing the placement rect it was never meant to have.
            Some(park),
        );

        self.raise_window(window, false);
        self.enforce_below_windows();
        self.update_output_from_camera();

        // Make the fullscreen window the keyboard-focus intent (the recompute
        // still yields to an exclusive layer the fullscreen leaves visible:
        // an Overlay on this output, or any on another) and force
        // pointer focus below. Without pointer focus, pointer constraints (e.g.
        // game cursor lock) activate on whatever surface had focus before.
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        let focus = window.wl_surface().map(|s| FocusTarget(s.into_owned()));
        self.set_window_focus(focus, serial);

        // Pointer focus + constraint (game cursor-lock) only apply when the
        // cursor is on the fullscreen output. For a fullscreen on a different
        // monitor, don't lock the pointer to a surface it isn't over — the
        // constraint activates naturally when the pointer arrives there.
        //
        // Never while locked: the locked input path sends `button` and `axis`
        // straight at `current_focus()`, so pointing it at the fullscreening app
        // here would hand that app every click and scroll until the next
        // physical motion, and activate its cursor lock under the lock screen.
        let on_active_output = self.active_output().as_ref() == Some(&output);
        if on_active_output
            && !self.session_lock.is_locked()
            && let Some(wl_surface) = window.wl_surface()
        {
            let pointer = self.seat.get_pointer().unwrap();
            // Keep the cursor at the same on-screen spot across the zoom park:
            // canvas position alone would land elsewhere (or off-output) once
            // zoom != 1. Same geometric-visibility check as
            // `restore_fullscreen_view` on the exit side.
            let canvas_pos = pointer.current_location();
            let in_saved_view = canvas_pos.x >= saved_camera.x
                && canvas_pos.x < saved_camera.x + viewport_size.w as f64 / saved_zoom
                && canvas_pos.y >= saved_camera.y
                && canvas_pos.y < saved_camera.y + viewport_size.h as f64 / saved_zoom;
            let new_pos = if in_saved_view {
                Point::from((
                    (canvas_pos.x - saved_camera.x) * saved_zoom + park.x(),
                    (canvas_pos.y - saved_camera.y) * saved_zoom + park.y(),
                ))
            } else {
                canvas_pos
            };

            // A client that locked the cursor before fullscreening already holds
            // pointer focus, so there is nothing to re-seat. Take the relocation
            // silently and leave the lock standing: dropping it to send the
            // motion below would hand the client an absolute jump it never made,
            // which a game reads as camera movement. A confine falls through and
            // takes the motion instead — that cursor really moves, and nothing
            // re-seats it afterwards. `warp_pointer` stays silent for a confine as
            // well and leaves the delivery to the pull, so this is the only site that
            // separates the two.
            if self.locked_to(&wl_surface) {
                pointer.set_location(new_pos);
                return;
            }

            // Deactivate any constraint on the old focused surface
            if let Some(old) = pointer.current_focus()
                && let Some((constraining, _)) = find_constraint(&old.0, &pointer)
            {
                deactivate_constraint(&constraining, &pointer);
            }
            // Surface origin, not the geometry origin the stage positions by:
            // smithay subtracts it to get surface-local coordinates.
            //
            // Best-effort coordinate: the client has not acked the fullscreen
            // configure yet, so a client that drops a CSD shadow inset on
            // fullscreen still has its old origin here. This dispatch exists to
            // move *focus* onto the fullscreen surface so a cursor lock can arm;
            // the pull corrects the coordinate once the client's geometry lands,
            // holding off the transient rect until then. Keep both.
            let origin =
                crate::input::window_origin_for_surface(self, &wl_surface).unwrap_or_default();
            let time = crate::input::monotonic_time();
            self.dispatch_compositor_pointer_motion(
                Some((FocusTarget(wl_surface.into_owned()), origin)),
                new_pos,
                serial,
                time,
            );
            pointer.frame(self);
            self.maybe_activate_pointer_constraint();
        }
    }

    /// Exit fullscreen on the active output: restore window position, camera, and zoom.
    pub fn exit_fullscreen(&mut self) {
        let Some(output) = self.active_output() else {
            return;
        };
        self.exit_fullscreen_on(&output);
    }

    /// Exit fullscreen on a specific output.
    pub fn exit_fullscreen_on(&mut self, output: &smithay::output::Output) {
        // Take both halves unconditionally before bailing — a one-sided take
        // would strand the other half if they ever diverged.
        let ret = super::output_state(output).fullscreen_return.take();
        let entry = self.stage.take_fullscreen(&output.name());
        debug_assert_eq!(
            ret.is_some(),
            entry.is_some(),
            "fullscreen halves diverged for {}",
            output.name()
        );
        let (Some(ret), Some(entry)) = (ret, entry) else {
            return;
        };

        // Capture the currently presented rect before the stage/camera change,
        // so reversing a still-running entry starts from the visual rather than
        // the fullscreen target. The viewport is locked (zoom 1) here.
        let parked_camera = super::output_state(output).camera;
        let parked_zoom = super::output_state(output).zoom;
        let parked_loc = self
            .stage
            .position_of(&entry.window)
            .unwrap_or_else(|| CanvasLoc::rounded(parked_camera));
        let cur_screen: Option<(Point<f64, Logical>, Size<f64, Logical>)> =
            self.stage.id_of(&entry.window).map(|id| {
                // The chase rect, never the drawn one: an open fade's shrink is
                // carried onto the exit's chase and re-applied when it is drawn,
                // so seeding from the drawn rect would scale the picture twice.
                let v = self.geometry_seed(id, parked_loc, entry.window.geometry().size);
                (
                    Point::from((
                        (v.loc.x - parked_camera.x) * parked_zoom,
                        (v.loc.y - parked_camera.y) * parked_zoom,
                    )),
                    Size::from((v.size.w * parked_zoom, v.size.h * parked_zoom)),
                )
            });

        entry.window.exit_fullscreen_configure(entry.saved_size);

        // Restore the window's position; the camera and zoom follow below.
        let bar = self.window_ssd_bar(&entry.window) as f64;
        // A fit or filled window keeps its corner, where the fit or fill placed
        // it: a centre re-derived from a smaller committed size would shift it,
        // and lose a fill its view.
        let keeps_corner = self.stage.is_fill(&entry.window) || self.stage.is_fit(&entry.window);
        let target_center = (!keeps_corner)
            .then(|| super::visual_frame_center(entry.saved_location, entry.saved_size, bar));
        self.establish_exit_placement(
            &entry.window,
            entry.saved_location,
            entry.saved_size,
            target_center,
            false,
        );

        // Re-pin if it was pinned before fullscreen, then snap its Space loc
        // back to screen_pos (update_output_from_camera's sync only fires on a
        // camera change, which restoring the saved camera may not be).
        let was_pinned = ret.pinned.is_some();
        if let Some(site) = ret.pinned {
            // The window may have entered the MRU history while fullscreen
            // (it wasn't pinned then); re-pinning takes it back out.
            self.stage.drop_from_focus_history(&entry.window);
            self.stage.set_pin(&entry.window, site);
            if let Some(window) = entry.window.client() {
                self.seat_pin(window);
            }
        }
        self.restore_fullscreen_view(output, ret.camera, ret.zoom);
        if was_pinned {
            self.sync_pinned_locs();
        }

        // Shrink from the (locked) fullscreen visual back toward the restored
        // window. A re-pinned window renders in screen space, so its entry is
        // Screen; a normal one converts the screen rect into restored canvas.
        if let Some((screen_loc, screen_size)) = cur_screen {
            let (seed, space) = if let Some(site) = self.stage.pin_of(&entry.window) {
                (
                    Rectangle::new(screen_loc, screen_size),
                    AnimSpace::Screen(site.output.clone()),
                )
            } else {
                let seed_loc = Point::from((
                    ret.camera.x + screen_loc.x / ret.zoom,
                    ret.camera.y + screen_loc.y / ret.zoom,
                ));
                let seed_size = Size::from((screen_size.w / ret.zoom, screen_size.h / ret.zoom));
                (Rectangle::new(seed_loc, seed_size), AnimSpace::Canvas)
            };
            if let Some(client) = entry.window.client() {
                self.begin_geometry_animation_seeded(
                    client,
                    seed,
                    space,
                    Some(entry.saved_size),
                    GeometryRole::FullscreenExit {
                        output: output.name(),
                    },
                    ContentPolicy::Cap,
                    None,
                );
            }
        }

        // The exit uncovers this output's layers, and an exclusive one among
        // them takes the keyboard it could not hold while hidden.
        self.update_keyboard_focus(smithay::utils::SERIAL_COUNTER.next_serial());
    }

    /// The output whose fullscreen hides `window`, a dialog, from view: its
    /// parent's, or when no other output shows the parent, an ancestor's. Also
    /// whether the keyboard intent is on the parent or an ancestor.
    pub(crate) fn fullscreen_hiding_dialog(&self, window: &Window) -> Option<(Output, bool)> {
        let chain = self.ancestors(window);
        let parent = chain.first()?;
        let fullscreen_of = |w: &Window| {
            w.wl_surface()
                .and_then(|s| self.find_fullscreen_output_for_surface(&s))
        };
        let shown_elsewhere = || {
            self.space.outputs().any(|o| {
                !self.is_output_fullscreen(o)
                    && (self.window_intersects_viewport_on(parent, o)
                        || self
                            .stage
                            .pin_of(parent)
                            .is_some_and(|pin| pin.output == o.name()))
            })
        };
        let output = fullscreen_of(parent).or_else(|| {
            (!shown_elsewhere())
                .then(|| chain.iter().find_map(fullscreen_of))
                .flatten()
        })?;
        let intent = self.window_focus_surface();
        let on_chain = chain.iter().any(|w| {
            w.wl_surface()
                .zip(intent)
                .is_some_and(|(s, t)| focus_belongs_to_toplevel(&t.0, &s))
        });
        Some((output, on_chain))
    }

    /// End the fullscreen on `output` that hides a dialog. One that takes the
    /// keyboard deactivates the fullscreen window first, so its exit configure
    /// carries that too instead of a second configure behind it.
    pub(crate) fn end_fullscreen_for_dialog(
        &mut self,
        output: &Output,
        dialog_takes_keyboard: bool,
    ) {
        if dialog_takes_keyboard && let Some(window) = self.fullscreen_window_on(output) {
            window.set_activated(false);
        }
        self.exit_fullscreen_on(output);
    }

    /// Restore an output's camera/zoom after fullscreen ends. Drops any
    /// animation targets set while the camera was locked (e.g. an activation
    /// aimed at this output) — the per-tick fullscreen clear stops once the
    /// stage entry is gone, and a stale target would animate a spurious jump.
    ///
    /// Keeps the cursor at the same on-screen spot when it was visible in the
    /// parked view: its canvas position alone lands on a different screen
    /// point whenever the restored zoom isn't the parked 1.0. Visibility is
    /// judged geometrically (cursor inside the parked viewport) rather than by
    /// pointer routing — touch flips `focused_output` while the mouse cursor
    /// may sit on another output. Must not run inside a pointer-grab callback
    /// (the warp's pointer calls would deadlock); every caller is plain
    /// dispatch (NavigateGrab defers its action for this).
    pub(crate) fn restore_fullscreen_view(
        &mut self,
        output: &smithay::output::Output,
        camera: Point<f64, Logical>,
        zoom: f64,
    ) {
        let (parked_camera, parked_zoom) = {
            let os = super::output_state(output);
            (os.camera, os.zoom)
        };
        {
            let mut os = super::output_state(output);
            os.camera = camera;
            os.zoom = zoom;
            // The view the fullscreen parked is back, at rest: the windows
            // behind are told only what this zoom asks.
            os.sharp_rest = driftwm::sharp_zoom::ZoomRest::seeded(zoom);
        }
        // The seed's factor is the restored zoom's, which the fullscreen may
        // have entered before any rest saw it. Redrawn as at a rest: not every
        // exit comes with input or a request that asks for a frame.
        self.recompute_canvas_density();
        // A coast's delta was measured against the parked viewport; carrying it
        // onto the restored one flings the camera off a throw the user never
        // made. This also drops the samples of a pan still in flight, so a
        // gesture straddling the exit loses its fling rather than launching one
        // into a viewport it never touched.
        self.cancel_animations_on(output);
        self.update_output_from_camera();

        let pointer = self.seat.get_pointer().unwrap();
        let canvas_pos = pointer.current_location();
        let size = super::output_logical_size(output);
        let in_parked_view = canvas_pos.x >= parked_camera.x
            && canvas_pos.x < parked_camera.x + size.w as f64 / parked_zoom
            && canvas_pos.y >= parked_camera.y
            && canvas_pos.y < parked_camera.y + size.h as f64 / parked_zoom;
        if in_parked_view {
            let new_pos = Point::from((
                (canvas_pos.x - parked_camera.x) * parked_zoom / zoom + camera.x,
                (canvas_pos.y - parked_camera.y) * parked_zoom / zoom + camera.y,
            ));
            if new_pos != canvas_pos {
                self.warp_pointer(new_pos);
            }
        }
    }

    /// Tear down any fullscreen entry whose window is dead, restoring that
    /// output's camera/zoom. The exit paths handle live windows; this covers
    /// a client that crashed while fullscreen, whose entry would otherwise
    /// keep the camera parked forever.
    pub fn reap_dead_fullscreen(&mut self) {
        use smithay::utils::IsAlive;
        let dead: Vec<String> = self
            .stage
            .fullscreen_entries()
            .filter(|(_, fs)| !fs.window.alive())
            .map(|(name, _)| name.clone())
            .collect();
        for name in &dead {
            self.stage.take_fullscreen(name);
            let Some(output) = self.output_by_name(name) else {
                continue;
            };
            // Two statements, not a let-chain: a chain scrutinee's MutexGuard
            // lives to the end of the whole `if`, deadlocking the re-lock.
            let ret = super::output_state(&output).fullscreen_return.take();
            if let Some(ret) = ret {
                self.restore_fullscreen_view(&output, ret.camera, ret.zoom);
            }
        }
    }

    /// Re-configure the fullscreen window (if any) on this output to the new
    /// viewport size after a mode change. Without this, a fullscreen game
    /// keeps rendering at the old resolution and leaves a stale strip until
    /// the client redraws on its own.
    pub fn resize_fullscreen_for_output(
        &mut self,
        output: &smithay::output::Output,
        new_size: smithay::utils::Size<i32, smithay::utils::Logical>,
    ) {
        let Some(fs) = self.stage.fullscreen_on(&output.name()) else {
            return;
        };
        fs.window.enter_fullscreen_configure(new_size);
    }

    /// Re-configure the output's lock surface (if any) to its new logical size:
    /// it is sized once at creation, and a lock screen left at the old size
    /// covers part of the output or reaches past it. smithay sends nothing when
    /// the size is the one last configured.
    pub fn resize_lock_surface_for_output(
        &self,
        output: &smithay::output::Output,
        new_size: smithay::utils::Size<i32, smithay::utils::Logical>,
    ) {
        let Some(surface) = self.lock_surfaces.get(output) else {
            return;
        };
        // A configure written into a destroyed role's state survives into the
        // role the client takes on that surface next, whose own first configure
        // then compares equal and is never sent.
        let destroyed = smithay::wayland::compositor::with_states(surface.wl_surface(), |states| {
            let marker = states.data_map.get::<crate::handlers::LockRoleMarker>();
            let attributes = states
                .data_map
                .get::<smithay::wayland::session_lock::LockSurfaceData>();
            // `new_surface` put both there before the surface entered the map.
            marker
                .unwrap()
                .role_destroyed(&attributes.unwrap().lock().unwrap())
        });
        if destroyed {
            return;
        }
        surface.with_pending_state(|state| {
            state.size = Some((new_size.w as u32, new_size.h as u32).into());
        });
        surface.send_configure();
    }

    /// Sit a fullscreen window that committed smaller than its output in the
    /// middle of it, instead of in the top-left corner the park mapped it at:
    /// unshifted, the remainder it leaves uncovered is an L down the right edge
    /// and along the bottom rather than even bars.
    ///
    /// Moves the *mapped* position, not a render offset: every hit test,
    /// pointer-constraint origin and cursor hint in the tree derives from
    /// `stage.position_of`, so moving where the window is drawn without moving
    /// where it is would leave a fullscreen game's clicks landing an offset away
    /// from its picture. `set_position` rather than `map_window` — the window is
    /// already topmost and a re-map is a restack.
    ///
    /// Gated on the fullscreen configure no longer being in flight: until the
    /// client acks, its geometry is still the windowed one, and centring *that*
    /// would fling a small window to the middle of the output and slide it back
    /// a frame later, on every fullscreen entry. An early-acking client (GTK4
    /// acks in its own round trip, then commits its old buffer once more) slips
    /// one commit through and takes a wrong offset for a frame — bounded, and
    /// the next commit recomputes. Not gated on the entry animation's
    /// outstanding request, the tighter witness: a fixed-size client answers the
    /// fullscreen offer by re-committing the size it already had, which that
    /// chase reads as no answer at all, so the gate would never open for exactly
    /// the clients this is for.
    pub fn recentre_fullscreen_window(&mut self, window: &Window) {
        let Some(surface) = window.wl_surface() else {
            return;
        };
        let Some(output) = self.find_fullscreen_output_for_surface(&surface) else {
            return;
        };
        let Some(entry) = self.stage.fullscreen_on(&output.name()) else {
            return;
        };
        let stored = entry.centre_offset;
        let viewport = super::output_logical_size(&output);
        let size = window.geometry().size;
        let offset = Point::from((
            ((viewport.w - size.w) / 2).max(0),
            ((viewport.h - size.h) / 2).max(0),
        ));
        // `offset == stored` first: every commit of a fullscreen game reaches
        // here, and this settles all but the handful that move anything without
        // paying for the pending-configure walk — unless the entry is still
        // waiting for the client's answer, which is what the walk tells.
        let awaiting = entry.awaiting_size.is_some();
        if offset == stored && !awaiting {
            return;
        }
        let owes = super::owes_a_configured_size(window);
        // Answered, at whatever size: the pull may hit-test the window again.
        if awaiting && !owes {
            self.stage
                .set_fullscreen_awaiting_size(&output.name(), None);
        }
        if offset == stored || owes {
            return;
        }
        let element = StageWindow::Client(window.clone());
        let Some(position) = self.stage.position_of(&element) else {
            return;
        };
        // Back out the offset the position already carries to recover the park,
        // the same way the parked-camera predicate does.
        let centred = position - stored + offset;
        self.stage.set_position(&element, centred);
        self.stage
            .set_fullscreen_centre_offset(&output.name(), offset);

        // A constrained cursor travels with the picture it is pinned to. It
        // cannot follow on its own — a lock freezes it outright, and a confine
        // only holds it against a region that has just slid out from under it —
        // so a cursor left behind in the vacated band is a state nothing can
        // repair: the re-pick below finds no surface there, and the leave it
        // sends takes the constraint with it, on exactly the fullscreen games
        // this is for. Clamped into the window as well as shifted, because the
        // commit that earns an offset usually shrinks the window too, and a
        // surface-local point past the new edge is no longer over the surface.
        let pointer = self.seat.get_pointer().unwrap();
        let constrained_here = pointer
            .current_focus()
            .is_some_and(|focus| self.window_for_surface_root(&focus.0).as_ref() == Some(window))
            && self.pointer_constraint_active();
        if constrained_here {
            let moved = pointer.current_location() + (offset - stored).to_f64();
            let origin = centred.to_f64();
            let far = origin
                + Point::from((
                    (size.w as f64 - 1.0).max(0.0),
                    (size.h as f64 - 1.0).max(0.0),
                ));
            pointer.set_location(Point::from((
                moved.x.clamp(origin.x, far.x),
                moved.y.clamp(origin.y, far.y),
            )));
        }
    }

    /// How far the fullscreen window on `output` sits from the origin its park
    /// put it at. Read it *before* tearing the entry down — the close paths need
    /// it after they have, which is why they thread it through as a parameter.
    pub fn fullscreen_centre_of(&self, output: Option<&Output>) -> Point<i32, Logical> {
        output
            .and_then(|o| self.stage.fullscreen_on(&o.name()))
            .map(|entry| entry.centre_offset)
            .unwrap_or_default()
    }

    /// Find which output holds a fullscreen window by its surface.
    pub fn find_fullscreen_output_for_surface(
        &self,
        wl_surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> Option<smithay::output::Output> {
        let name = self
            .stage
            .fullscreen_entries()
            .find(|(_, fs)| fs.window.wl_surface().as_deref() == Some(wl_surface))
            .map(|(name, _)| name.clone())?;
        self.output_by_name(&name)
    }
}
