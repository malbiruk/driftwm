//! Who gets the pointer: the focus cascade, delivery through whatever grab is
//! live, the pull that re-seats focus as the scene changes, and the hover side
//! effects (sloppy focus, pointer constraints, the decoration cursor). Unlike
//! the walks in `hit_test.rs` this writes state: what the pointer is over, and
//! the record of what its client was last told.

use driftwm::canvas::CanvasRect;
use smithay::backend::input::InputTime;
use smithay::desktop::{PopupPointerGrab, Window};
use smithay::input::pointer::{ClickGrab, MotionEvent, PointerHandle, RelativeMotionEvent};
use smithay::input::tablet::TabletSeatTrait;
use smithay::input::tablet::tool::TabletToolHandle;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;

use super::constraint::{activate_constraint, deactivate_constraint, find_constraint};
use super::hit_test::{DecoTarget, HitKind, PinnedChrome};
use super::window_origin_for_surface;
use super::zero_relative_motion_armed;
use crate::decorations::{DecorationHit, DecorationKey};
use crate::state::{DriftWm, FocusTarget, PointerOver, StageWindow};
use crate::surface_tree::root_of;

/// What holds the pointer grab, as far as focus delivery is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PointerGrabKind {
    /// No grab: `under` reaches the client as is.
    Free,
    /// smithay's popup grab, live in driftwm's bookkeeping too: it forwards
    /// `under` to the popup's client and `None` to anyone else.
    Popup,
    /// smithay's implicit click grab: it keeps delivering to the surface the
    /// press landed on, at `under`'s origin while the cursor is still over it.
    Click,
    /// A grab that supplies its own focus and location.
    Other,
}

/// What a hit test landed on: the surface that takes the pointer there, if
/// any, and the kind of thing the point is over.
pub(crate) struct PointerPick {
    pub under: Option<(FocusTarget, Point<f64, Logical>)>,
    pub over: PointerOver,
}

impl DriftWm {
    /// Hit-test the pointer against all surface layers in z-order. Sets
    /// `self.pointer_over` as a side effect. The caller is responsible for
    /// issuing `pointer.motion()` / `pointer.relative_motion()` /
    /// `pointer.frame()` and calling `update_decoration_cursor()` so that
    /// absolute and relative motion events agree on the same target surface.
    pub(crate) fn pointer_focus_under(
        &mut self,
        screen_pos: Point<f64, smithay::utils::Logical>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        let pick = self.focus_cascade(screen_pos, canvas_pos, false);
        self.pointer_over = pick.over;
        pick.under
    }

    /// As `pointer_focus_under`, but suppresses pointer focus on a canvas window
    /// under the pointer while in pick mode: its clicks pick/move it rather than
    /// reaching the client. Route every real-input pointer path through this so
    /// a per-frame resync can't hand the client its enter back. Touch stays on
    /// `pointer_focus_under` (out of scope).
    pub(crate) fn pointer_focus_under_pick(
        &mut self,
        screen_pos: Point<f64, smithay::utils::Logical>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(FocusTarget, Point<f64, smithay::utils::Logical>)> {
        let pick = self.pointer_pick(screen_pos, canvas_pos);
        self.pointer_over = pick.over;
        pick.under
    }

    /// The hit test of [`Self::pointer_focus_under_pick`], recording nothing.
    pub(crate) fn pointer_pick(
        &self,
        screen_pos: Point<f64, Logical>,
        canvas_pos: Point<f64, Logical>,
    ) -> PointerPick {
        // Evaluated before the cascade so no output_state guard is live inside it.
        let pick_guard = self.pick_mode();
        self.focus_cascade(screen_pos, canvas_pos, pick_guard)
    }

    fn focus_cascade(
        &self,
        screen_pos: Point<f64, smithay::utils::Logical>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
        pick_guard: bool,
    ) -> PointerPick {
        if let Some(hit) = self.layer_above_windows_under(screen_pos, canvas_pos) {
            return PointerPick {
                under: Some(hit),
                over: PointerOver::Layer,
            };
        }

        // Screen-pinned windows: above normal canvas windows, below Top/Overlay.
        if let Some(hit) = self.pinned_window_under(screen_pos, canvas_pos) {
            return PointerPick {
                under: Some(hit),
                over: PointerOver::Pinned,
            };
        }
        if !matches!(self.pinned_decoration_under(screen_pos), PinnedChrome::Miss) {
            return PointerPick {
                under: None,
                over: PointerOver::Pinned,
            };
        }

        // A suspended window is an opaque canvas element that sits with normal
        // windows. When one is the topmost element here it terminates the
        // cascade: it owns no surface (no pointer focus), and nothing beneath —
        // wallpaper, canvas layer, widget, or window — is reachable. Its clicks
        // are routed through the decoration channel, not surface focus.
        if self.suspended_occludes(canvas_pos) {
            return PointerPick {
                under: None,
                over: PointerOver::Canvas,
            };
        }

        // Non-widget canvas windows (visually above canvas layers)
        if let Some(hit) = self.surface_under(canvas_pos, Some(false)) {
            // Pick mode: this window receives no pointer input — clicks pick or
            // move it. Return None rather than skipping the branch so the click
            // can't fall through to the canvas layers / widgets / Bottom layers
            // beneath, which must not receive it either. (Stand-ins are handled
            // above.)
            let under = if pick_guard { None } else { Some(hit) };
            return PointerPick {
                under,
                over: PointerOver::Canvas,
            };
        }
        // Compositor chrome on canvas windows (SSD title bar, close button, drawn border,
        // resize band) occludes lower layers (canvas layers, widgets, bottom layers) while
        // yielding no client pointer focus.
        if self.decoration_under(canvas_pos).is_some() || self.resize_margin_under(canvas_pos) {
            return PointerPick {
                under: None,
                over: PointerOver::Canvas,
            };
        }

        // Canvas-positioned layer surfaces
        if let Some(hit) = self.canvas_layer_under(canvas_pos) {
            return PointerPick {
                under: Some(hit),
                over: PointerOver::Canvas,
            };
        }

        // Widget canvas windows (visually below canvas layers)
        if let Some(hit) = self.surface_under(canvas_pos, Some(true)) {
            return PointerPick {
                under: Some(hit),
                over: PointerOver::Canvas,
            };
        }

        // Bottom and Background layers (also occluded by a fullscreen window)
        if !self.is_fullscreen() {
            if let Some(hit) = self.layer_surface_under(screen_pos, canvas_pos, &[WlrLayer::Bottom])
            {
                return PointerPick {
                    under: Some(hit),
                    over: PointerOver::Layer,
                };
            }
            if let Some(hit) =
                self.layer_surface_under(screen_pos, canvas_pos, &[WlrLayer::Background])
            {
                // The program's menu is no wallpaper.
                let on_popup = self.popups.find_popup(&root_of(&hit.0.0)).is_some();
                let over = if on_popup {
                    PointerOver::Layer
                } else {
                    PointerOver::Background
                };
                return PointerPick {
                    under: Some(hit),
                    over,
                };
            }
        }

        PointerPick {
            under: None,
            over: PointerOver::Canvas,
        }
    }

    /// A camera move the user drove: a pan, its fling, a zoom, an edge-pan, a
    /// bookmark or an IPC jump. Brings the sloppy-focus pull back after a
    /// navigation suspended it ([`Self::hover_follows_camera`]), since a
    /// viewport the user is looking around in owes hover the window it lands
    /// on.
    pub(crate) fn user_moved_camera(&mut self) {
        self.hover_follows_camera = true;
    }

    /// Sloppy focus: when enabled, focus the non-widget window under the pointer
    /// without raising it. Skips layers, widgets, and empty canvas.
    ///
    /// Stamps the viewport it answered for, on every path through it — a
    /// decline is an answer too — so [`Self::refresh_pointer_focus`] can tell a
    /// viewport that moved under a resting cursor, which this never sees, from
    /// a scene change that left the camera where it was, which needs no second
    /// pass.
    pub(crate) fn maybe_hover_focus(&mut self, canvas_pos: Point<f64, smithay::utils::Logical>) {
        self.hover_viewport = Some((self.camera(), self.zoom()));
        if !self.config.focus_follows_mouse || self.pointer_over.is_layer() {
            return;
        }
        // A pointer grab (popup menu, window move/resize) owns input. Letting
        // hover change focus under it would tear down a live popup grab.
        if self.seat.get_pointer().unwrap().is_grabbed() {
            return;
        }
        self.focus_moved_since_hover = false;
        // On a fullscreen output the window owns focus; re-assert it rather than
        // hit-testing for a hover target. This reclaims focus that hover moved to
        // another output's window, which nothing else here would restore.
        if let Some(window) = self.active_fullscreen_window() {
            let focus_surface = window.wl_surface().map(|s| FocusTarget(s.into_owned()));
            let already_focused = focus_surface
                .as_ref()
                .is_some_and(|t| self.window_focus_surface().is_some_and(|f| f.0 == t.0));
            if !already_focused {
                let serial = SERIAL_COUNTER.next_serial();
                self.set_window_focus(focus_surface, serial);
                // Reclaim the Activated hint too: hover may have handed it to
                // another output's window while pulling keyboard focus away.
                self.set_activated_exclusive(&window);
            }
            return;
        }
        // Pinned windows render above the canvas and hit-test in screen space,
        // so they take focus priority — mirror the pointer-focus ordering
        // (pinned_window_under sits above the canvas in pointer_focus_under).
        let screen_pos = driftwm::canvas::canvas_to_screen(
            driftwm::canvas::CanvasPos(canvas_pos),
            self.camera(),
            self.zoom(),
        )
        .0;
        // Invisible resize bands are rejected for the same reason as the canvas
        // walk's below, so a pin drawn under another pin's band takes focus
        // there, while a drawn border focuses its pin.
        if let Some(window) = self.pinned_topmost_under(screen_pos, |hit| {
            !matches!(hit, HitKind::Decoration(DecorationHit::ResizeBorder(_)))
        }) {
            self.hover_focus_window(window);
            return;
        }

        let hit = self.topmost_under(canvas_pos, |elem, hit| {
            // A client's resize band is the invisible margin around *every* CSD
            // window, so accepting it would arm hover slightly outside every
            // window on screen. Reject so the walk continues underneath, where
            // an overhanging margin lets the window below take focus. A drawn
            // border is visible, so it is accepted. Written as a rejection
            // because Body and Label must still be accepted; and client-only,
            // because a stand-in's margin belongs to an opaque frame with
            // nothing behind it to fall through to.
            !(matches!(elem, StageWindow::Client(_))
                && matches!(hit, HitKind::Decoration(DecorationHit::ResizeBorder(_))))
        });
        match hit {
            Some((StageWindow::Client(window), _)) => self.hover_focus_window(window),
            // A suspended window holds no seat keyboard focus, so hovering one
            // sets the focus intent instead.
            Some((StageWindow::Suspended(s), _)) => {
                let id = s.id;
                let already = matches!(
                    self.window_focus,
                    Some(crate::state::FocusIntent::Suspended(sid)) if sid == id
                );
                if !already {
                    let serial = SERIAL_COUNTER.next_serial();
                    self.set_suspended_focus(id, serial);
                    // The stand-in has no toplevel to activate, but this still
                    // clears the Activated hint off the previously-focused window.
                    self.set_activated_exclusive(&StageWindow::Suspended(s));
                }
            }
            None => {}
        }
    }

    /// Sloppy-focus a client window under the pointer (skipping widgets),
    /// redirecting to its innermost modal child, without re-running when the
    /// intent already points there.
    fn hover_focus_window(&mut self, window: Window) {
        let is_widget = window
            .wl_surface()
            .and_then(|s| driftwm::config::applied_rule(&s))
            .is_some_and(|r| r.is_widget());
        if is_widget {
            return;
        }

        let target = self.topmost_modal_child(&window).unwrap_or(window);
        let focus_surface = target.wl_surface().map(|s| FocusTarget(s.into_owned()));

        // Compare against the window-focus intent, not the live keyboard focus:
        // while a layer surface owns focus the latter never matches, which would
        // re-run the focus recompute on every motion event.
        let already_focused = focus_surface
            .as_ref()
            .is_some_and(|target| self.window_focus_surface().is_some_and(|f| f.0 == target.0));
        if already_focused {
            return;
        }

        let serial = SERIAL_COUNTER.next_serial();
        self.set_window_focus(focus_surface, serial);
        // Keep the client's Activated hint in step with keyboard focus without raising it.
        self.set_activated_exclusive(&target);
    }

    /// Deactivate the constraint on the previous focus if focus changed away from
    /// the constraining surface, then try to activate one on the new focus.
    pub(super) fn update_pointer_constraint(&mut self, old_focus: Option<FocusTarget>) {
        let pointer = self.seat.get_pointer().unwrap();
        let new_focus = pointer.current_focus();

        let old_c = old_focus
            .as_ref()
            .and_then(|f| find_constraint(&f.0, &pointer));
        let new_c = new_focus
            .as_ref()
            .and_then(|f| find_constraint(&f.0, &pointer));

        let same_constraint = match (&old_c, &new_c) {
            (Some((old_s, _)), Some((new_s, _))) => old_s == new_s,
            _ => false,
        };

        if !same_constraint {
            if let Some((old_s, _)) = old_c {
                deactivate_constraint(&old_s, &pointer);
            } else if let Some(old) = &old_focus {
                deactivate_constraint(&old.0, &pointer);
            }
        }

        self.maybe_activate_pointer_constraint();
    }

    /// Activate a pointer constraint if the pointer is over the constraining surface
    /// and within the constraint region.
    pub(crate) fn maybe_activate_pointer_constraint(&mut self) {
        // Nothing behind the lock screen may capture the pointer, and the region
        // test below reads `current_location` as canvas coords, which a locked
        // session doesn't hold. The pull after `unlock` re-runs this.
        if self.session_lock.is_locked() {
            return;
        }
        let pointer = self.seat.get_pointer().unwrap();
        let Some(focus) = pointer.current_focus() else {
            return;
        };
        // The pen's absolute path ignores constraints, so arming one under a
        // hovering pen would only strand the pull behind a lock.
        if self.pen_mutes(&focus) {
            return;
        }

        // Reading the constraint and `window_origin_for_surface` both lock the
        // surface's mutex, so the region check runs against a snapshot taken
        // first rather than against the live constraint.
        let Some((constraining_surface, snapshot)) = find_constraint(&focus.0, &pointer) else {
            return;
        };
        if snapshot.active {
            return;
        }
        // A lock would keep the pointer from the dialog that has the keyboard.
        if self.keyboard_on_dialog_of(&constraining_surface) {
            return;
        }

        if let Some(region) = snapshot.region {
            let pointer_canvas = pointer.current_location();
            let Some(surface_origin) = window_origin_for_surface(self, &constraining_surface)
            else {
                return;
            };
            let local = pointer_canvas - surface_origin;
            if !region.contains(local.to_i32_round()) {
                return;
            }
        }

        // Nothing between the two calls dispatches or runs client code, so this
        // is still the same, inactive constraint — and `activate` is idempotent
        // regardless.
        activate_constraint(&constraining_surface, &pointer);
        // A window may constrain its toplevel and a subsurface both; only the
        // one nearest the focus applies.
        if let Some(previous) = self.armed_constraint.replace(constraining_surface.clone())
            && previous != constraining_surface
        {
            deactivate_constraint(&previous, &pointer);
        }
    }

    /// Whether pointer focus still lies in the surface tree of the constraint on
    /// `surface`, with the keyboard on no dialog of its window. A held button
    /// pins focus to its press target, and a dead focus waits for the re-pick
    /// that replaces it; both count as inside until the pull after them decides.
    pub(crate) fn focus_within_constraint(&self, surface: &WlSurface) -> bool {
        if self.session_lock.is_locked() || self.keyboard_on_dialog_of(surface) {
            return false;
        }
        let pointer = self.seat.get_pointer().unwrap();
        if self.pointer_grab_kind(&pointer) == PointerGrabKind::Click {
            return true;
        }
        pointer.current_focus().is_some_and(|focus| {
            !focus.0.is_alive()
                || find_constraint(&focus.0, &pointer)
                    .is_some_and(|(constraining, _)| constraining == *surface)
        })
    }

    /// Whether the keyboard is on a dialog, at any depth, of the window holding
    /// the constraint on `surface`. A popup of that window is the window's own.
    fn keyboard_on_dialog_of(&self, surface: &WlSurface) -> bool {
        let Some(focus) = self.seat.get_keyboard().unwrap().current_focus() else {
            return false;
        };
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        // The usual case; skips the stage walk.
        if focus.0 == root {
            return false;
        }
        // Through popups too: a popup's grab moves the keyboard onto it.
        let (Some(window), Some(constrained)) = (
            self.window_for_surface_root(&focus.0),
            self.window_for_surface(&root),
        ) else {
            return false;
        };
        self.ancestors(&window).contains(&constrained)
    }

    /// smithay's leave releases only a constraint on the exact surface the
    /// pointer left, but one set on a window holds over its subsurfaces too.
    /// Checked once focus has settled rather than on leave, which can't tell
    /// whether focus stays in the window.
    fn release_stranded_constraint(&mut self) {
        let Some(armed) = self.armed_constraint.clone() else {
            return;
        };
        if !self.focus_within_constraint(&armed) {
            self.armed_constraint = None;
            let pointer = self.seat.get_pointer().unwrap();
            deactivate_constraint(&armed, &pointer);
        }
    }

    /// Send a `wl_pointer.motion` and record what the client was told, so
    /// [`Self::refresh_pointer_focus`] can recognise a re-seat that would put
    /// nothing new on the wire. Every compositor-initiated dispatch goes through
    /// here — a record kept by only some of them goes stale the moment another
    /// site delivers a different coordinate, and the guard would then skip
    /// forever.
    ///
    /// Not every client-visible motion, though: `unset_grab` with
    /// `restore_focus` re-sends one from inside smithay against its own cached
    /// focus, which this never sees. That direction is safe — the record is left
    /// describing an older delivery, so the guard errs toward sending again —
    /// but it is why the record is a shadow copy and not ground truth.
    ///
    /// A grabbed pointer routes through the grab. Most grabs supply their own
    /// focus and location, so what `under` says was delivered is a guess and
    /// the record is cleared instead of writing a lie into it. A popup grab
    /// and smithay's click grab are the exceptions: what they hand the client
    /// is knowable here, and a cleared record would cost a redundant motion
    /// every iteration a menu is open and one more at every click's release.
    /// The record is written before the dispatch,
    /// which is only safe while no grab sends a motion from its own `motion`
    /// handler — one that did would leave the record describing the inner
    /// delivery while the outer one is what reached the wire.
    ///
    /// Frame handling deliberately stays with the caller. Several callers group
    /// this motion with a later `axis` or `relative_motion` under one frame, and
    /// a frame emitted here would split those groups.
    pub(crate) fn dispatch_pointer_motion(
        &mut self,
        under: Option<(FocusTarget, Point<f64, Logical>)>,
        location: Point<f64, Logical>,
        serial: Serial,
        time: InputTime,
    ) {
        let pointer = self.seat.get_pointer().unwrap();
        let grab = self.pointer_grab_kind(&pointer);
        let delivered = self.delivered_focus(&pointer, grab, under.clone());
        self.last_pointer_delivery = delivered
            .as_ref()
            .map(|(focus, origin)| (focus.clone(), *origin, location - *origin));
        self.last_pointer_under = under.clone();
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location,
                serial,
                time,
            },
        );
    }

    /// [`Self::dispatch_pointer_motion`] for a motion the compositor makes
    /// itself rather than one an input device reports. An X server turns a
    /// motion with no relative motion in its frame into raw motion from its
    /// absolute device, and some X clients fix the device mode from the first
    /// raw event, after which relative deltas read as near zero. The zero
    /// relative motion keeps the frame on the relative device.
    ///
    /// Gated on [`zero_relative_motion_armed`]: with only absolute devices a
    /// relative event first would teach the client the wrong mode. The focus
    /// passed is the record `dispatch_pointer_motion` just wrote, because
    /// smithay's `relative_motion` overwrites `pending_focus`, which a grab
    /// release restores focus from.
    ///
    /// Not folded into `dispatch_pointer_motion`: the relative device path
    /// calls that and sends its own relative motion, so two would share a
    /// frame. Framing stays with the caller.
    pub(crate) fn dispatch_compositor_pointer_motion(
        &mut self,
        under: Option<(FocusTarget, Point<f64, Logical>)>,
        location: Point<f64, Logical>,
        serial: Serial,
        time: InputTime,
    ) {
        self.dispatch_pointer_motion(under, location, serial, time);
        if !zero_relative_motion_armed(self.last_device_motion, self.pointer_devices) {
            return;
        }
        let focus = self.last_pointer_under.clone();
        let pointer = self.seat.get_pointer().unwrap();
        pointer.relative_motion(
            self,
            focus,
            &RelativeMotionEvent {
                delta: (0.0, 0.0).into(),
                delta_unaccel: (0.0, 0.0).into(),
                time,
            },
        );
    }

    pub(crate) fn pointer_grab_kind(&self, pointer: &PointerHandle<DriftWm>) -> PointerGrabKind {
        let kinds = pointer.with_grab(|_, grab| {
            (
                grab.is::<PopupPointerGrab<DriftWm>>(),
                grab.is::<ClickGrab<DriftWm>>(),
            )
        });
        match kinds {
            None => PointerGrabKind::Free,
            Some((true, _)) if self.popup_grab.is_some() => PointerGrabKind::Popup,
            // The pointer grab outlives driftwm's own teardown by one idle
            // (`tear_down_popup_grab` defers the ungrab). Dispatched into, the
            // dead grab unsets itself and restores focus from the `under` it
            // is handed, so it delivers as no grab does.
            Some((true, _)) => PointerGrabKind::Free,
            Some((_, true)) => PointerGrabKind::Click,
            Some(_) => PointerGrabKind::Other,
        }
    }

    /// The tool of the pen that owns the seat pointer, if one does.
    pub(crate) fn pointer_pen_tool(&self) -> Option<TabletToolHandle<DriftWm>> {
        self.seat.tablet_seat().get_tool(self.pointer_pen.as_ref()?)
    }

    /// Whether the pen owns the pointer and `target`'s client has its tool
    /// bound, so `wl_pointer` gets enter and leave only: fed the emulated
    /// pointer as well, a drawing app reads the tip as a second press and
    /// restarts the stroke.
    pub(crate) fn pen_mutes(&self, target: &FocusTarget) -> bool {
        self.pointer_pen_tool()
            .is_some_and(|tool| target.takes_tool(&tool))
    }

    /// Leave, then enter again, a client the pen muted on `wl_pointer`, once
    /// `tool` has left proximity. Its idea of the pointer position is stale
    /// from the muted motion, and some clients drop their pointer focus on
    /// proximity-out and only an enter restores it. The enter comes from the
    /// pull, so it never shares a frame with the leave.
    pub(crate) fn reseat_pointer_after_pen(
        &mut self,
        tool: &TabletToolHandle<DriftWm>,
        time: InputTime,
    ) {
        let pointer = self.seat.get_pointer().unwrap();
        // A leave would drop a lock a mouse-driven client holds.
        if self.pointer_constraint_active() {
            return;
        }
        if !pointer
            .current_focus()
            .is_some_and(|focus| focus.takes_tool(tool))
        {
            return;
        }
        let grab_forwards = match self.pointer_grab_kind(&pointer) {
            PointerGrabKind::Free => true,
            // An ended menu is the pull's to tear down.
            PointerGrabKind::Popup => self
                .popup_grab
                .as_ref()
                .is_some_and(|g| !g.grab.has_ended()),
            PointerGrabKind::Click | PointerGrabKind::Other => false,
        };
        if !grab_forwards {
            // The pull waits the grab out, and the record the muted motions
            // left would read the client's stale spot as current. Forgetting
            // it makes the first pull after the release send the motion.
            self.last_pointer_delivery = None;
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        self.dispatch_pointer_motion(None, pointer.current_location(), serial, time);
        pointer.frame(self);
        self.refresh_pointer_focus();
        // A lock the pull just armed (one held off while the pen hovered)
        // forbids the motion.
        if pointer.current_focus().is_none() || self.pointer_constraint_locked() {
            return;
        }
        // Some toolkits merge a queued leave and enter for one window into a
        // leave of the widget under the pointer; a motion after the enter
        // makes them enter that widget again.
        self.dispatch_compositor_pointer_motion(
            self.last_pointer_under.clone(),
            pointer.current_location(),
            SERIAL_COUNTER.next_serial(),
            crate::input::monotonic_time(),
        );
        pointer.frame(self);
    }

    /// Whether the pointer sits where the pen's tool is.
    pub(crate) fn pointer_at_pen(&self) -> bool {
        self.pointer_pen_tool()
            .and_then(|tool| tool.current_location())
            == Some(self.seat.get_pointer().unwrap().current_location())
    }

    /// `under` as the live grab, if any, will hand it to the client; see
    /// [`PointerGrabKind`].
    fn delivered_focus(
        &self,
        pointer: &PointerHandle<DriftWm>,
        grab: PointerGrabKind,
        under: Option<(FocusTarget, Point<f64, Logical>)>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        match grab {
            PointerGrabKind::Free => under,
            PointerGrabKind::Popup => {
                let popup = self.popup_grab.as_ref()?.grab.current_grab()?;
                let popup_id = popup.wl_surface()?.id();
                under.filter(|(focus, _)| focus.0.id().same_client_as(&popup_id))
            }
            PointerGrabKind::Click => {
                let start = pointer.grab_start_data()?.focus?.0;
                under.filter(|(focus, _)| *focus == start)
            }
            PointerGrabKind::Other => None,
        }
    }

    /// Whether `focus` belongs to a window whose committed rect is transient —
    /// a fullscreen entry the client has not answered, or an owed recenter —
    /// with `canvas_pos` inside the rect it is heading for. Resolved through
    /// the surface's toplevel: pointer focus is often a subsurface.
    fn focus_holds_through_transition(
        &self,
        focus: &FocusTarget,
        canvas_pos: Point<f64, Logical>,
    ) -> bool {
        let Some(window) = self.window_for_surface_root(&focus.0) else {
            return false;
        };
        if self.passes_clicks(&window) {
            return false;
        }
        let Some(root) = window.wl_surface() else {
            return false;
        };
        let element = StageWindow::Client(window.clone());
        let Some(position) = self.stage.position_of(&element) else {
            return false;
        };
        let destination = if let Some(output) = self.find_fullscreen_output_for_surface(&root) {
            let awaiting = self
                .stage
                .fullscreen_on(&output.name())
                .and_then(|entry| entry.awaiting_size);
            if awaiting != Some(window.geometry().size) {
                return false;
            }
            CanvasRect::new(position, crate::state::output_logical_size(&output))
        } else {
            let size = crate::state::configured_window_size(&window);
            let Some(loc) = self.owed_loc(&window, size) else {
                return false;
            };
            CanvasRect::new(loc, size)
        };
        destination.to_f64().contains(canvas_pos)
    }

    /// Re-pick pointer focus at the cursor's current location and deliver what
    /// changed — the pull. Runs once per event-loop iteration and once per
    /// rendered frame after the animation tick, so no scene change has to
    /// remember to call it. A handler about to act on pointer focus may call
    /// it to make focus current at that boundary; nothing calls it *because*
    /// it changed the scene.
    pub(crate) fn refresh_pointer_focus(&mut self) {
        self.repick_pointer_focus();
        self.release_stranded_constraint();
    }

    fn repick_pointer_focus(&mut self) {
        if self.session_lock.is_locked() {
            return;
        }
        let pointer = self.seat.get_pointer().unwrap();
        // Never through a grab that supplies its own focus and does work in
        // `motion` (a move grab's `apply_move` and edge pan): real input and the
        // carried motion in `warp_pointer` drive those, and the first pull after
        // the release repicks. A popup grab forwards what it is handed and does
        // nothing else while live, so a menu keeps its hover state as things
        // move under a stationary cursor. Once ended, driftwm's own teardown
        // runs first — smithay's would unset the keyboard grab and rewrite
        // keyboard focus from inside the pointer dispatch — and the pick then
        // goes through the dead grab, so the focus it restores is this pick,
        // not the one before the scene changed.
        //
        // A menu whose pointer grab something else took (a compositor grab, a
        // drag) or ended is gone for the user too: every accepted menu grab
        // installs its pointer grab at once, and smithay ends neither the menu
        // nor its chain when that grab is replaced, which would leave the menu
        // open with nothing to dismiss it and refuse every other root's menu.
        let mut grab = self.pointer_grab_kind(&pointer);
        let menu_ended = grab == PointerGrabKind::Popup
            && self.popup_grab.as_ref().is_some_and(|g| g.grab.has_ended());
        let menu_lost_the_pointer = self.popup_grab.is_some() && grab != PointerGrabKind::Popup;
        if menu_ended || menu_lost_the_pointer {
            let serial = SERIAL_COUNTER.next_serial();
            self.tear_down_popup_grab();
            // The grab held keyboard focus on the popup, and unsetting it
            // restores nothing; re-derive so keys reach the toplevel again.
            self.update_keyboard_focus(serial);
            grab = self.pointer_grab_kind(&pointer);
        }
        if matches!(grab, PointerGrabKind::Other | PointerGrabKind::Click) {
            return;
        }
        let canvas_pos = pointer.current_location();
        let screen_pos = driftwm::canvas::canvas_to_screen(
            driftwm::canvas::CanvasPos(canvas_pos),
            self.camera(),
            self.zoom(),
        )
        .0;
        let old_focus = pointer.current_focus();
        // A fullscreen entry, or an exit from fullscreen, fit or fill, moves a
        // window before the client commits at the new size, so for a few
        // frames its committed rect is the old size at the new position.
        // Delivering against that would un-seat the surface the move put under
        // the cursor — dropping a game's lock — only to re-seat it a frame
        // later. The pick runs regardless: it writes `pointer_over`, which
        // the press and axis paths read before focus. A screen-space target
        // over the destination rect is real and owes its enter, so it
        // releases the hold. Screen space also covers Bottom/Background layers,
        // which sit beneath windows — safe only because the fullscreen cull
        // keeps them out of the pick on entry, and on exit the still-committed
        // fullscreen rect wins first. The constraint pass needs no fresh
        // delivery.
        let under = self.pointer_focus_under_pick(screen_pos, canvas_pos);
        let holds = !self.pointer_over.is_screen_space()
            && old_focus
                .as_ref()
                .is_some_and(|focus| self.focus_holds_through_transition(focus, canvas_pos));
        if holds {
            self.update_pointer_constraint(old_focus);
            return;
        }
        let delivered = self.delivered_focus(&pointer, grab, under.clone());
        let focus_unchanged = delivered.as_ref().map(|(focus, _)| focus) == old_focus.as_ref();
        let lock_held = self.pointer_constraint_locked()
            && (focus_unchanged || {
                let constraining = |focus: Option<&FocusTarget>| {
                    focus
                        .and_then(|f| find_constraint(&f.0, &pointer))
                        .map(|(s, _)| s)
                };
                let old_constraining = constraining(old_focus.as_ref());
                old_constraining.is_some()
                    && old_constraining == constraining(delivered.as_ref().map(|(f, _)| f))
            });
        // A lock still holding the surface under the cursor has nothing to
        // re-seat, and the motion below would read as a jump the client never
        // made: the lock freezes the cursor while `cursor_position_hint` keeps
        // moving it silently. A scene change that slid something *else* under
        // the cursor strands the lock, so that falls through to clear it.
        // Confines are excluded — that cursor really moves, and suppressing the
        // re-seat would leave it measured against a stale surface origin.
        if lock_held {
            return;
        }
        // Compare the whole basis of the delivery — target, surface origin and
        // the surface-local point all three. The local point alone is not
        // enough: `set_location` advances the cursor with no event, so an
        // unchanged origin does not mean an unchanged delivery, and conversely a
        // window carrying the cursor with it (a fullscreen re-centre) preserves
        // the local point while moving the origin. That case still owes a motion
        // — smithay caches the origin next to the focus and `DefaultGrab` copies
        // it into the grab it installs on the next press, so skipping would let
        // a whole drag arrive measured against a dead origin.
        //
        // Exact float equality on purpose: when both sides shift by the same
        // delta the difference is an ulp, and erring toward a redundant motion
        // is the safe direction, so an epsilon would only buy suppressed sends
        // the client is owed.
        let delivery = delivered
            .as_ref()
            .map(|(focus, origin)| (focus.clone(), *origin, canvas_pos - *origin));
        // `focus_unchanged` is load-bearing, not belt-and-braces. `None` in the
        // record is overloaded — nothing under the cursor, nothing recorded yet,
        // *and* "the last dispatch went through a grab" — so the delivery
        // comparison alone reads as redundant in a case that is anything but: a
        // press-drag-release over a window blanks the record, and if that window
        // then closes with the cursor over bare canvas, both sides are `None`
        // while smithay still holds focus on the dead surface. Skipping there
        // routes the next press into a destroyed surface, which is the whole
        // reason this function exists. Do not drop the conjunct.
        //
        // `under` too: the popup grab filters a foreign surface to `None`, so
        // the delivery stays `None` while that surface moves away, but
        // smithay's `unset_grab` restores focus from `pending_focus` — the raw
        // `under` last given to `pointer.motion` — and would re-enter it for
        // one flush. A `None`-for-`None` dispatch through the grab puts
        // nothing on the wire.
        let redundant = focus_unchanged
            && delivery == self.last_pointer_delivery
            && under == self.last_pointer_under;
        if !redundant {
            let serial = SERIAL_COUNTER.next_serial();
            let time = crate::input::monotonic_time();
            self.dispatch_compositor_pointer_motion(under, canvas_pos, serial, time);
            pointer.frame(self);
        }
        // Cheap, and load-bearing on the skip path: a persistent confine whose
        // region is re-set around the parked cursor becomes armable with no
        // delivery change, and nothing else re-evaluates it.
        self.update_pointer_constraint(old_focus);
        // Sloppy focus has its own pull, for the case the delivery dedup above
        // cannot see: a pan or a zoom slides a different window under a cursor
        // that never moves, so nothing dispatches, yet under
        // `focus_follows_mouse` the keyboard focus owes a move to it. Gated on
        // the viewport, so only a camera that actually moved pays the walk — the
        // pick above has already refreshed `pointer_over`, which this
        // reads. Reached from here rather than from the camera-move sites for
        // the reason this function exists at all: there is no chokepoint a pan
        // has to pass through.
        //
        // The second conjunct keeps a navigation that focused the window it
        // pans to from losing the keyboard on the way there: the camera move
        // that `center-nearest`, `focus-center`, Alt-Tab, an activation or
        // `msg focus` makes is in service of the focus they just set, not a
        // viewport the user is looking around in. A pull it holds back still
        // stamps the view, so a later restore re-checks only what moves after
        // it, never the navigation's own move.
        //
        // The third keeps a hidden cursor out of it: there sloppy focus would
        // *follow* a pointer nobody is steering. Touch hides the cursor and
        // leaves it parked, so a camera move by any device — a finger pan or
        // pinch, the keyboard, IPC, the wheel, the trackpad — slides windows
        // under that stale spot, and the keyboard would chase an invisible
        // cursor. Touch focuses by the touch itself, on any touch on window
        // content. Pointer motion, a pen or the lock clears the hidden flag (a
        // button press does not), and motion hovers at the cursor on the same
        // event.
        let view = Some((self.camera(), self.zoom()));
        // Read before the stamp below: the band is sized in screen px, so a
        // zoom moves it under a cursor that never moved. The view is stamped
        // only beside a cursor update (here and on motion), so its zoom is the
        // one the cursor was last chosen at.
        let zoomed = self.hover_viewport.map(|(_, zoom)| zoom) != Some(self.zoom());
        if self.hover_viewport != view {
            if self.hover_follows_camera && !self.cursor.hidden_by_touch {
                self.maybe_hover_focus(canvas_pos);
            } else {
                self.hover_viewport = view;
            }
        }
        // A second z-order walk that can re-rasterise a title bar, so only when
        // something changed or an affordance is in play: pick mode flips with
        // the zoom and no pointer motion, and a latched affordance has to clear
        // on the frame that steps back above the threshold, which already reads
        // `pick_mode() == false` — hence the bare bool as the second disjunct.
        if !redundant || zoomed || self.pick_mode() || self.cursor.decoration_cursor {
            self.update_decoration_cursor(canvas_pos);
        }
    }

    /// Update cursor icon based on what decoration area the pointer is over.
    /// Called after pointer motion to set resize/pointer cursors for SSD areas.
    /// `pub(crate)` so the pull can refresh the pick affordance on
    /// zoom-driven frames that no pointer motion covers.
    pub(crate) fn update_decoration_cursor(
        &mut self,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) {
        use smithay::input::pointer::{CursorIcon, CursorImageStatus};
        // An active grab (incl. a promoted pick move showing Grabbing) owns the
        // cursor icon.
        if self.cursor.grab_cursor {
            return;
        }
        // Pick mode: the body of a canvas window / stand-in is a click target,
        // so advertise it with a Pointer cursor, and its band with the resize
        // cursor, and suppress the chrome hit-test below, which would
        // otherwise show a close cursor over a target that only picks or
        // moves. Placed before the `pointer_over.is_layer()` return
        // so the clear arm still runs over empty canvas backed by a Background
        // layer, killing the affordance latch (the early return would skip the
        // only code that clears it). Falls through — not returns — with no pick
        // target, so layer-surface and pinned-window cursors served past the
        // returns below keep working.
        if self.pick_mode() {
            if let Some((_, edge)) = self.pick_target_under(canvas_pos) {
                let icon = edge.map_or(CursorIcon::Pointer, crate::input::pointer::resize_cursor);
                self.cursor.decoration_cursor = true;
                self.cursor.cursor_status = CursorImageStatus::Named(icon);
                self.clear_all_close_hovered();
                return;
            }
            if self.cursor.decoration_cursor {
                self.cursor.decoration_cursor = false;
                self.cursor.cursor_status = CursorImageStatus::default_named();
                self.clear_all_close_hovered();
            }
        }
        if self.pointer_over.is_layer() {
            return;
        }
        // Pinned windows are screen-space; check them first (they're above
        // normal windows), then fall back to the canvas decoration hit-test.
        let screen_pos = driftwm::canvas::canvas_to_screen(
            driftwm::canvas::CanvasPos(canvas_pos),
            self.camera(),
            self.zoom(),
        )
        .0;
        // Resolve the decoration key + region from a pinned window (screen
        // space, always a client) or the canvas hit-test (client or suspended).
        let hit: Option<(DecorationKey, DecorationHit)> =
            match self.pinned_decoration_under(screen_pos) {
                PinnedChrome::Hit(window, h) => window
                    .wl_surface()
                    .map(|s| (DecorationKey::Surface(s.id()), h)),
                // The pin owns this point but its chrome doesn't. Answer nothing
                // rather than falling through: the canvas walk skips pins, so it
                // would hand back the chrome of a window drawn *behind* this one.
                PinnedChrome::Covered => None,
                PinnedChrome::Miss => {
                    self.decoration_under(canvas_pos)
                        .and_then(|(target, h)| match target {
                            DecoTarget::Client(w) => {
                                w.wl_surface().map(|s| (DecorationKey::Surface(s.id()), h))
                            }
                            DecoTarget::Suspended(s) => Some((DecorationKey::Suspended(s.id), h)),
                        })
                }
            };
        match hit {
            Some((key, DecorationHit::CloseButton)) => {
                self.cursor.decoration_cursor = true;
                self.cursor.cursor_status = CursorImageStatus::Named(CursorIcon::Pointer);
                self.set_close_hovered_key(&key, true);
            }
            Some((key, DecorationHit::ResizeBorder(edge) | DecorationHit::Border(Some(edge)))) => {
                self.cursor.decoration_cursor = true;
                self.cursor.cursor_status =
                    CursorImageStatus::Named(crate::input::pointer::resize_cursor(edge));
                self.set_close_hovered_key(&key, false);
            }
            // The label relaunches on click — a pointer cursor advertises it.
            Some((key, DecorationHit::Label)) => {
                self.cursor.decoration_cursor = true;
                self.cursor.cursor_status = CursorImageStatus::Named(CursorIcon::Pointer);
                self.set_close_hovered_key(&key, false);
            }
            Some((
                key,
                DecorationHit::TitleBar | DecorationHit::Body | DecorationHit::Border(None),
            )) => {
                self.cursor.decoration_cursor = true;
                self.cursor.cursor_status = CursorImageStatus::default_named();
                self.set_close_hovered_key(&key, false);
            }
            None => {
                if self.cursor.decoration_cursor {
                    self.cursor.decoration_cursor = false;
                    self.cursor.cursor_status = CursorImageStatus::default_named();
                    self.clear_all_close_hovered();
                }
            }
        }
    }

    /// Set the close button hover state for a decoration entry (client surface
    /// or suspended window), re-rendering the title bar if it changed.
    fn set_close_hovered_key(&mut self, key: &DecorationKey, hovered: bool) {
        if let Some(deco) = self.decorations.get_mut(key)
            && deco.close_hovered != hovered
        {
            deco.close_hovered = hovered;
            deco.title_bar = crate::decorations::render_title_bar(
                deco.width,
                deco.focused,
                hovered,
                deco.scale,
                &deco.title,
                deco.pinned,
                deco.corner_radius,
                &self.config.decorations,
            );
        }
    }

    /// Clear close button hover on all decorations (when leaving decoration areas).
    fn clear_all_close_hovered(&mut self) {
        for deco in self.decorations.values_mut() {
            if deco.close_hovered {
                deco.close_hovered = false;
                deco.title_bar = crate::decorations::render_title_bar(
                    deco.width,
                    deco.focused,
                    false,
                    deco.scale,
                    &deco.title,
                    deco.pinned,
                    deco.corner_radius,
                    &self.config.decorations,
                );
            }
        }
    }
}
