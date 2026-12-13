use std::time::Duration;

use smithay::{
    backend::input::{
        Axis, AxisSource, ButtonState, Device, DeviceCapability, Event, InputBackend, InputTime,
        PointerAxisEvent, PointerButtonEvent,
    },
    input::pointer::{AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, Focus, GrabStartData},
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_protocols::xdg::shell::server::xdg_toplevel,
    },
    utils::{IsAlive, Point, SERIAL_COUNTER, Serial},
};

use smithay::wayland::seat::WaylandFocus;

use std::rc::Rc;

use crate::decorations::DecorationHit;
use crate::grabs::{AdaptivePanGrab, MoveGrab, NavigateGrab, PanGrab, PanGrabState, ResizeGrab};
use crate::input::actions::ZoomStepKind;
use crate::input::{DecoTarget, HitKind, PinnedChrome};
use crate::state::{
    BindingDrag, CLICK_NAVIGATE_SLOP, ClusterResizeSnapshot, DriftWm, FocusTarget, HeldBackPress,
    PendingMiddleClick, PickTarget, PressOrigin, StageWindow, SuspendedWindow, ZoomAnimationAnchor,
};
use driftwm::canvas::{
    CanvasPos, ScreenPos, canvas_to_screen, screen_to_canvas, zoom_anchor_camera,
};
use driftwm::config::{self, Action, AdaptivePanAction, BindingContext, Direction, MouseAction};
use driftwm::window_ext::WindowExt;
use smithay::reexports::wayland_server::Resource;

impl DriftWm {
    /// Determine the binding context for the current pointer position.
    pub(crate) fn pointer_context(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
    ) -> BindingContext {
        // Every canvas-space walk below skips pinned windows, so a real one under
        // the pointer needs its own screen-space arm — without it a click on a
        // pinned window resolves OnCanvas. This is a plain "is anything here"
        // disjunction, not a cascade: the arms are independent and none of them
        // outranks another, so their order carries no meaning.
        //
        // `has_pinned` gates the conversion because it costs two output-state
        // locks and this runs per scroll notch and per gesture begin.
        let over_pinned = self.stage.has_pinned() && {
            let screen_pos = canvas_to_screen(CanvasPos(pos), self.camera(), self.zoom()).0;
            self.pinned_window_under(screen_pos, pos).is_some()
                || !matches!(self.pinned_decoration_under(screen_pos), PinnedChrome::Miss)
        };
        // SSD chrome, the drawn border and the resize band sit outside the surface
        // bbox, so `element_under` misses them; count them as OnWindow so on-window
        // bindings apply over the chrome, not just the client surface.
        let over_window = over_pinned
            || self.element_under(pos).is_some()
            || self.canvas_layer_under(pos).is_some()
            || self.decoration_under(pos).is_some();
        if over_window {
            BindingContext::OnWindow
        } else {
            BindingContext::OnCanvas
        }
    }

    /// Look up the mouse-button binding for `mods`/`button`/`context`, paired with
    /// whether it's a *held-modifier* binding. The bool gates SSD chrome: a chrome
    /// margin's context is OnCanvas where bare LMB is also bound (pan), so "a binding
    /// matched" can't suppress chrome on its own — only a held modifier should. That
    /// keeps Mod+LMB panning over a border while a plain click still drives the chrome.
    fn modifier_button_binding(
        &self,
        mods: &smithay::input::keyboard::ModifiersState,
        button: u32,
        context: BindingContext,
    ) -> (Option<MouseAction>, bool) {
        let binding = self.press_binding(mods, button, context);
        let has_modifier = binding.is_some() && !config::Modifiers::from_state(mods).is_empty();
        (binding, has_modifier)
    }

    /// The binding a press runs, which every lookup on the press path goes
    /// through. A held-back press replays as a click with nothing bound.
    ///
    /// A bare drag binding over something counts as unbound where a drag
    /// could not start, or a held-back press would break what the client
    /// relies on: a pointer already grabbed or with another button down, and
    /// a locked pointer. Empty canvas is exempt, since a press there starts
    /// its drag at once.
    fn press_binding(
        &self,
        mods: &smithay::input::keyboard::ModifiersState,
        button: u32,
        context: BindingContext,
    ) -> Option<MouseAction> {
        if self.replaying_press {
            return None;
        }
        let binding = self.config.mouse_button_lookup_ctx(mods, button, context)?;
        let counts_as_unbound = context != BindingContext::OnCanvas
            && binding.is_drag()
            && config::Modifiers::from_state(mods).is_empty()
            && (self.seat.get_pointer().unwrap().is_grabbed()
                || self.held_buttons.iter().any(|&held| held != button)
                || self.pointer_constraint_locked());
        (!counts_as_unbound).then(|| binding.clone())
    }

    /// Whether `window`'s `pass_mouse` rule claims this trigger, so the binding
    /// is discarded and the event takes the ordinary unbound path to the client.
    fn pass_mouse_claims(
        &self,
        window: &smithay::desktop::Window,
        mods: &smithay::input::keyboard::ModifiersState,
        trigger: config::MouseTrigger,
    ) -> bool {
        self.live_rule_for(window)
            .is_some_and(|r| r.pass_mouse.allows(mods, trigger))
    }

    /// The toplevel whose content is under `pos`, and so can claim a binding
    /// there. A hit on the compositor's own chrome (title bar, close button,
    /// drawn border, resize band) answers `None` — chrome is never
    /// `pass_mouse`'s to give.
    ///
    /// Pinned windows are skipped by the ordinary canvas-space walk, so they
    /// get their own screen-space check first, ahead of the canvas window
    /// their rect covers.
    ///
    /// Called only once a binding has matched, since `pointer_context`'s own
    /// hit-tests return none of them — this keeps the walk off every unbound
    /// event.
    fn pass_mouse_target_under(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<smithay::desktop::Window> {
        if self.stage.has_pinned() {
            let screen_pos = canvas_to_screen(CanvasPos(pos), self.camera(), self.zoom()).0;
            match self.pinned_decoration_under(screen_pos) {
                PinnedChrome::Hit(..) => return None,
                PinnedChrome::Covered => return self.pinned_element_under(screen_pos),
                PinnedChrome::Miss => {}
            }
        }
        match self.topmost_under(pos, |_, _| true)? {
            (StageWindow::Client(w), HitKind::Content) => Some(w),
            _ => None,
        }
    }

    /// Whether the fullscreen window on the active output claims `trigger`.
    fn fullscreen_claims(
        &self,
        mods: &smithay::input::keyboard::ModifiersState,
        trigger: config::MouseTrigger,
    ) -> bool {
        self.active_fullscreen_window()
            .is_some_and(|w| self.pass_mouse_claims(&w, mods, trigger))
    }

    /// Whether the toplevel whose content is under `pos` claims `trigger`.
    /// Callers own the pick-mode gate; `try_pinned_button` is the one caller
    /// that leaves it off.
    fn target_claims(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
        mods: &smithay::input::keyboard::ModifiersState,
        trigger: config::MouseTrigger,
    ) -> bool {
        self.pass_mouse_target_under(pos)
            .is_some_and(|w| self.pass_mouse_claims(&w, mods, trigger))
    }

    /// Whether the subject of a wheel notch at `pos` claims it via `pass_mouse`.
    /// On a fullscreen output the subject is the fullscreen window, since the
    /// parked canvas bbox there is not what the notch acts over.
    ///
    /// A canvas subject is skipped in pick mode: below `interact_min` a
    /// canvas window has no pointer focus to forward to.
    fn pass_mouse_claims_notch(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
        mods: &smithay::input::keyboard::ModifiersState,
        up: bool,
        context: BindingContext,
    ) -> bool {
        let trigger = config::MouseTrigger::for_wheel_step(up);
        if self.is_fullscreen() {
            self.fullscreen_claims(mods, trigger)
        } else if context == BindingContext::OnWindow && !self.pick_mode() {
            self.target_claims(pos, mods, trigger)
        } else {
            false
        }
    }

    /// Keep `held_buttons` in sync with a button event, and drain the
    /// swallowed and unsent sets on release (a press clears the button's
    /// stale entries). Must run for every button event
    /// on every dispatch path (including the locked-session one), or a release
    /// missed while locked leaves a stuck entry that suppresses hot corners
    /// until the button is pressed and released again — and, for the other two
    /// sets, suppresses a later real release. Reports which set this release
    /// was drained from, so the caller suppresses the client forward too.
    pub(super) fn track_held_button(
        &mut self,
        button: u32,
        state: ButtonState,
    ) -> ReleaseSuppression {
        if state == ButtonState::Pressed {
            self.held_buttons.insert(button);
            // A press follows a release, so an entry still here outlived a
            // release some path lost, and would take this press's release.
            self.swallowed_buttons.remove(&button);
            self.unsent_buttons.remove(&button);
            ReleaseSuppression::default()
        } else {
            self.held_buttons.remove(&button);
            ReleaseSuppression {
                swallowed: self.swallowed_buttons.remove(&button),
                unsent: self.unsent_buttons.remove(&button),
            }
        }
    }

    /// Priority order when button pressed:
    /// 1. Configured mouse bindings (move, resize, pan, etc.)
    /// 2. Normal click on window → focus + raise + forward to client
    /// 3. Left-click on empty canvas → pan canvas
    ///
    /// `forward_serial` is the serial another stream already announced this
    /// press with. Only a press forwarded to a client, and the implicit grab it
    /// installs, carries it: a binding's grab gets its own, or a client holding
    /// the other stream's serial could cite it to replace that grab.
    pub(super) fn on_pointer_button<I: InputBackend, E: PointerButtonEvent<I>>(
        &mut self,
        event: E,
        forward_serial: Option<Serial>,
    ) {
        let button = event.button_code();
        let button_state = event.state();
        // Only a middle press reads it: that is the button a touchpad tap emits.
        // The nested backend's one virtual device claims gestures too, but it
        // never sends a swipe, so holding its press back would only delay it.
        let gesture_device = button == config::BTN_MIDDLE
            && button_state == ButtonState::Pressed
            && event.device().has_capability(DeviceCapability::Gesture)
            && !self.nested_input();
        let origin = PressOrigin {
            gesture_device,
            forward_serial,
        };
        let suppression = self.track_held_button(button, button_state);
        self.pointer_button(
            button,
            button_state,
            Event::time(&event),
            origin,
            suppression,
        );
    }

    /// [`Self::on_pointer_button`] on plain values, so a held-back press can
    /// replay through it as a click. Runs after `track_held_button`, which a
    /// replay does not repeat.
    fn pointer_button(
        &mut self,
        button: u32,
        button_state: ButtonState,
        time: InputTime,
        origin: PressOrigin,
        mut suppression: ReleaseSuppression,
    ) {
        // Outputs can transiently disappear (cable unplug, GPU resume race);
        // bail out so downstream active_output() / position lookups can't panic.
        if self.space.outputs().next().is_none() {
            return;
        }
        // A scene change and this press can share one dispatch — a bar unmaps,
        // the finger lands — and the routing below reads `pointer_over` and
        // focus, which are only as fresh as the last pull.
        self.refresh_pointer_focus();
        self.resolve_held_back_press(button, button_state, time, &mut suppression);
        let serial = SERIAL_COUNTER.next_serial();
        let forward_serial = origin.forward_serial.unwrap_or(serial);
        let pointer = self.seat.get_pointer().unwrap();

        // Buffer BTN_MIDDLE release while a pending click is waiting
        if button == config::BTN_MIDDLE
            && button_state == ButtonState::Released
            && let Some(ref mut pending) = self.pending_middle_click
        {
            pending.release_time = Some(time);
            return;
        }

        if button_state == ButtonState::Pressed {
            // Ahead of the early returns below: a press on the window's close
            // button, a binding drag and a three-finger tap all act on it.
            self.touch_young_window_under_pointer();
            // A new press is a fresh interaction, so drop any armed/deferred
            // navigate unconditionally — unlike resolve's button-mismatch branch,
            // which keeps the pending because another held button lifting isn't
            // a new interaction.
            self.cancel_click_navigate();
            // A new press is a fresh interaction: drop any armed pick so it
            // can't fire after an unrelated click (mirrors the line above).
            self.cancel_pick();
            self.set_last_scroll_pan(None);
            self.with_output_state(|os| os.momentum.stop());

            // A 3-finger tap (LRM button map) generates BTN_MIDDLE.
            // Buffer it — if a 3-finger swipe follows within 300ms, suppress
            // the click and enter window-move mode. Otherwise flush to client (paste).
            // Gate buffering to gesture-capable devices — only touchpads emit the
            // 3-finger swipe; a real mouse's middle click must not be delayed.
            // Skip too when a modifier binding matches (e.g. alt+middle).
            if button == config::BTN_MIDDLE && origin.gesture_device && {
                let kb = self.seat.get_keyboard().unwrap();
                let ctx = self.pointer_context(pointer.current_location());
                self.press_binding(&kb.modifier_state(), button, ctx)
                    .is_none()
            } {
                // Cancel any existing pending click first
                if let Some(old) = self.pending_middle_click.take() {
                    self.loop_handle.remove(old.timer_token);
                    self.flush_middle_click(old, false);
                }
                let pick = self.middle_click_pick_target();
                let timer = Timer::from_duration(Duration::from_millis(
                    super::gestures::DOUBLE_TAP_WINDOW_MS,
                ));
                if let Ok(token) =
                    self.loop_handle
                        .insert_source(timer, |_, _, data: &mut DriftWm| {
                            data.flush_pending_middle_click();
                            TimeoutAction::Drop
                        })
                {
                    self.pending_middle_click = Some(PendingMiddleClick {
                        press_time: time,
                        release_time: None,
                        pick,
                        timer_token: token,
                    });
                    return;
                }
            }
            let mut pos = pointer.current_location();
            let keyboard = self.seat.get_keyboard().unwrap();
            let mods = keyboard.modifier_state();

            // During fullscreen the window fills the screen, so bindings resolve
            // in the OnWindow context. Modifier grab bindings exit fullscreen up
            // front and dispatch on the restored canvas; a bare one holds its
            // press and leaves only on a drag; discrete actions dispatch like
            // keybindings (execute_action's guard exits when needed); unbound
            // clicks forward to the app.
            if self.is_fullscreen() {
                // An Overlay layer still renders over the window, and only what
                // the layer branch below runs applies over it.
                let mut fs_lookup = if self.pointer_over.is_layer() {
                    self.layer_button_binding(&pointer, &mods, button)
                } else {
                    self.press_binding(&mods, button, BindingContext::OnWindow)
                };
                // A `pass_mouse` claim becomes "no binding", so the `None` arm
                // below reclaims keyboard focus and forwards to the client. It
                // needs its own gate here: the `Action(_)` arm falls through
                // without returning.
                if fs_lookup.is_some()
                    && !self.pointer_over.is_layer()
                    && self.fullscreen_claims(&mods, config::MouseTrigger::for_button(button))
                {
                    fs_lookup = None;
                }
                match fs_lookup {
                    Some(MouseAction::Action(_)) => {
                        // Deferring to execute_action keeps its was_fullscreen
                        // snapshot live — no pre-exit stash that could strand
                        // if the post-exit dispatch lookup missed.
                    }
                    Some(action)
                        if action.is_drag() && config::Modifiers::from_state(&mods).is_empty() =>
                    {
                        // Over a layer, the layer branch below holds it.
                        if !self.pointer_over.is_layer()
                            && let Some(window) = self.active_fullscreen_window()
                        {
                            let drag = BindingDrag::Unresolved { action, window };
                            self.start_or_hold_binding_drag(
                                &pointer, drag, pos, button, serial, true, origin,
                            );
                            return;
                        }
                    }
                    Some(_) => {
                        // The exit warps the pointer to keep its screen spot.
                        self.exit_fullscreen();
                        pos = pointer.current_location();
                    }
                    None => {
                        // A press on an `OnDemand` layer gives it the claim; a press
                        // on any other layer, or on the window, drops it. A press
                        // that leaves no layer the claim gives the fullscreen window
                        // the keyboard back before forwarding — hover on another
                        // output may have moved focus to its window, and a plain
                        // forward wouldn't restore it. Skip when it already holds
                        // focus so a click doesn't re-emit a keyboard enter (and a
                        // popup grab keeps its focus). A layer's claim leaves the
                        // intent on the window, so the intent alone does not say it
                        // holds focus.
                        let over_layer = self.pointer_over.is_layer();
                        if over_layer {
                            let layer = pointer.current_focus().map(|f| f.0);
                            self.focus_layer_if_on_demand(layer, serial);
                        }
                        if (!over_layer || self.on_demand_layer.is_none())
                            && let Some(surface) = self
                                .active_fullscreen_window()
                                .and_then(|w| w.wl_surface().map(|s| FocusTarget(s.into_owned())))
                        {
                            let holds = self.on_demand_layer.is_none()
                                && self
                                    .window_focus_surface()
                                    .is_some_and(|f| f.0 == surface.0);
                            if !holds {
                                let focus_serial = SERIAL_COUNTER.next_serial();
                                self.set_window_focus(Some(surface), focus_serial);
                            }
                        }
                        pointer.button(
                            self,
                            &ButtonEvent {
                                button,
                                state: button_state,
                                serial: forward_serial,
                                time,
                            },
                        );
                        pointer.frame(self);
                        return;
                    }
                }
            }

            // A press grants keyboard focus to an `OnDemand` layer under the
            // pointer.
            if self.pointer_over.is_layer() {
                if self.try_layer_button(&pointer, pos, button, serial, &mods, origin) {
                    return;
                }
                if button_state == ButtonState::Pressed {
                    let layer = pointer.current_focus().map(|f| f.0);
                    self.focus_layer_if_on_demand(layer, serial);
                    self.maybe_grab_screen_space_click(&pointer, button, forward_serial);
                }
                pointer.button(
                    self,
                    &ButtonEvent {
                        button,
                        state: button_state,
                        serial: forward_serial,
                        time,
                    },
                );
                pointer.frame(self);
                return;
            }

            // Screen-pinned windows live above normal windows in screen space;
            // decoration_under / element_under are canvas-space and miss them at
            // zoom != 1, so dispatch their clicks separately.
            if self.try_pinned_button(
                &pointer,
                pos,
                button,
                button_state,
                serial,
                forward_serial,
                mods,
                time,
                origin,
            ) {
                return;
            }

            // Pick mode (below `zoom_interact_min`): a canvas window or stand-in
            // is one uniform target — swallow the press and arm a center / drag
            // move. Sits before try_suspended_button so the stand-in chrome (×,
            // relaunch label, resize border) is bypassed below the threshold.
            if self.try_pick_button(&pointer, pos, button, serial, mods) {
                return;
            }

            // Suspended windows are opaque: any button over one is consumed here
            // (chrome interactions, window move/resize, else focus + swallow),
            // never leaking to a window/layer beneath. Modifier bindings that
            // aren't window move/resize pass through (bindings beat chrome).
            if self.try_suspended_button(&pointer, pos, button, serial, mods) {
                // Any grab it started is focus-less on this button, so the
                // release still ends it.
                self.swallowed_buttons.insert(button);
                return;
            }

            // `modifier_binding` gates the chrome paths below.
            let context = self.pointer_context(pos);
            let (mut binding, mut modifier_binding) =
                self.modifier_button_binding(&mods, button, context);

            // `pass_mouse`: clearing `modifier_binding` too keeps the decoration
            // branch below live, so chrome always stays compositor-owned. Off in
            // pick mode: there a canvas window has no pointer focus to forward to.
            if binding.is_some()
                && context == BindingContext::OnWindow
                && !self.pick_mode()
                && self.target_claims(pos, &mods, config::MouseTrigger::for_button(button))
            {
                binding = None;
                modifier_binding = false;
            }

            // SSD decoration clicks: title bar → move, close button → close, resize border → resize
            if !modifier_binding
                && let Some((DecoTarget::Client(window), hit)) = self.decoration_under(pos)
            {
                // Decoration interactions must only apply to the topmost window.
                // Otherwise a lower SSD title bar/border can steal clicks through
                // an overlapping window.
                if self
                    .surface_under(pos, None)
                    .and_then(|(target, _)| self.window_for_surface_root(&target.0))
                    .is_some_and(|top| top != window)
                {
                    // Occluded decoration hit; continue normal dispatch.
                } else {
                    let Some(wl_surface) = window.wl_surface().map(|s| s.into_owned()) else {
                        return;
                    };
                    let applied = config::applied_rule(&wl_surface);
                    let is_widget = applied.as_ref().is_some_and(|r| r.is_widget());
                    let immovable = applied.as_ref().is_some_and(|r| r.widget_is_immovable());

                    // Every arm that returns consumed the press, so no client
                    // gets its release either; the grabs they start are
                    // focus-less on this button, so the release still ends them.
                    if button == config::BTN_LEFT {
                        match hit {
                            DecorationHit::CloseButton => {
                                self.swallowed_buttons.insert(button);
                                window.send_close();
                                return;
                            }
                            DecorationHit::TitleBar if !immovable => {
                                // Double-click → toggle fit
                                let now = std::time::Instant::now();
                                let surface_id = wl_surface.id();
                                if let Some((prev_time, prev_id)) = self.last_titlebar_click.take()
                                    && prev_id == surface_id
                                    && now.duration_since(prev_time) < Duration::from_millis(300)
                                {
                                    self.swallowed_buttons.insert(button);
                                    self.raise_and_focus(&window, serial);
                                    self.decoration_toggle_fit(&window);
                                    return;
                                }
                                self.last_titlebar_click = Some((now, surface_id));
                                self.swallowed_buttons.insert(button);

                                // Focus + raise (with modal redirect) + start move grab.
                                // Alt+drag on the titlebar moves a single window;
                                // cluster drag is a separate explicit action
                                // (`MoveSnappedWindows`, default Alt+Shift+Left).
                                self.raise_and_focus(&window, serial);
                                // A clean press-release here is still a focus click
                                // (a bottom-clipped SSD window may show only its
                                // title bar); a real title-bar drag exceeds the slop.
                                // Defer: the title bar's own double-click-fit must
                                // beat the pan. A widget never arms it at all — a
                                // widget click stays out of navigation even when
                                // `widget = "movable"` lets the same click drag it.
                                if !is_widget {
                                    self.arm_click_navigate(&window, pos, button, true);
                                }
                                let Some(initial_window_location) = self.stage.position_of(&window)
                                else {
                                    return;
                                };
                                let Some(output) = self.active_output() else {
                                    return;
                                };
                                let start_data = GrabStartData {
                                    focus: None,
                                    button,
                                    location: pos,
                                };
                                // Moving re-anchors the window, so a fill restore
                                // point (which includes position) no longer applies.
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
                            DecorationHit::ResizeBorder(edge)
                            | DecorationHit::Border(Some(edge))
                                if !immovable =>
                            {
                                self.swallowed_buttons.insert(button);
                                self.raise_and_focus(&window, serial);
                                // Edge-drag on the SSD border has no modifier
                                // context, so it follows the config flag.
                                let want_cluster = self.config.decoration_resize_snapped;
                                self.start_compositor_resize_with_edge(
                                    &pointer,
                                    &window,
                                    pos,
                                    button,
                                    serial,
                                    Some(edge),
                                    want_cluster,
                                );
                                return;
                            }
                            // The border press without the resize; a widget
                            // takes focus without a raise, as on its content.
                            // It starts no grab to replace a menu's, so it ends
                            // the menu itself, as a press anywhere else would.
                            DecorationHit::Border(None) if !immovable => {
                                self.swallowed_buttons.insert(button);
                                self.tear_down_popup_grab();
                                if is_widget {
                                    self.set_window_focus(Some(FocusTarget(wl_surface)), serial);
                                } else {
                                    self.raise_and_focus(&window, serial);
                                    // No defer: the border has no double-click
                                    // of its own for the pan to wait out.
                                    self.arm_click_navigate(&window, pos, button, false);
                                }
                                return;
                            }
                            _ => {
                                // Immovable widget title bar or other — just focus
                                self.set_window_focus(Some(FocusTarget(wl_surface)), serial);
                            }
                        }
                    }
                }
            }

            // Dispatch the matched mouse binding (move, resize, pan, etc.)
            if let Some(action) = binding {
                // A bare drag binding over something leaves a click to the app.
                let hold = !modifier_binding && context != BindingContext::OnCanvas;
                match action {
                    MouseAction::Action(ref action) => {
                        // Raise what the press is over, chrome, border and
                        // band included, so the action acts on it rather than
                        // on whatever held focus.
                        if let Some((element, _)) = self.topmost_under(pos, |_, _| true) {
                            self.raise_and_focus_element(&element, serial);
                        }
                        // No grab is left to take the release.
                        self.swallowed_buttons.insert(button);
                        self.execute_action(action);
                        return;
                    }
                    _ => {
                        if let Some(drag) = self.binding_drag_at(&action, pos, context) {
                            self.start_or_hold_binding_drag(
                                &pointer, drag, pos, button, serial, hold, origin,
                            );
                            return;
                        }
                        // Empty canvas or an immovable widget — fall through to
                        // normal click
                    }
                }
            }

            // Hardcoded fallbacks: click-to-focus, empty-canvas-pan
            let element_under = self.element_under(pos).map(|(w, _)| w.clone());

            if let Some(ref window) = element_under {
                let is_widget = window
                    .wl_surface()
                    .and_then(|s| config::applied_rule(&s))
                    .is_some_and(|r| r.is_widget());
                if !is_widget {
                    // Normal window: raise + focus (with modal redirect)
                    self.raise_and_focus(window, serial);
                    // Arm auto-navigate; resolved on this button's release so a
                    // click-drag inside the client never slides the canvas. No
                    // defer: content clicks pan immediately (protecting a client's
                    // double-click isn't the compositor's job).
                    self.arm_click_navigate(window, pos, button, false);
                } else if let Some((focus, _)) = self.canvas_layer_under(pos) {
                    // Widget window but a canvas layer is above it: grant the
                    // layer keyboard focus only if it requests it (on-demand).
                    self.focus_layer_if_on_demand(Some(focus.0), serial);
                } else {
                    // Widget window with no canvas layer above: focus the widget
                    self.set_window_focus(
                        window.wl_surface().map(|s| FocusTarget(s.into_owned())),
                        serial,
                    );
                }
            } else if let Some((focus, _)) = self.canvas_layer_under(pos) {
                self.focus_layer_if_on_demand(Some(focus.0), serial);
            }
        }

        // A swallowed press has its release swallowed too (never forwarded to a
        // client that never saw the press), and a pick-mode release resolves
        // the pick. Resolve *before* the forward below, because that forward tears
        // down any active grab and resolve's is_grabbed() guard must still see a
        // gesture/edge-pan grab. Only a grab this button started must still
        // receive the release to end; any other grab would hand it to a client
        // that never saw the press, or end on it. Swallowed presses start only
        // focus-less grabs, so a client-forwarding grab of this button belongs
        // to an earlier forwarded press. A dropped held-back press owns no
        // grab, so its release goes nowhere.
        let released = button_state == ButtonState::Released;
        let own_grab = released
            && suppression.swallowed
            && pointer
                .grab_start_data()
                .is_some_and(|start| start.button == button && start.focus.is_none());
        let suppress_forward =
            released && (suppression.unsent || (suppression.swallowed && !own_grab));
        if released {
            self.resolve_pick(button);
        }

        if !suppress_forward {
            pointer.button(
                self,
                &ButtonEvent {
                    button,
                    state: button_state,
                    serial: forward_serial,
                    time,
                },
            );
            pointer.frame(self);
        }

        // Resolve only after the release forwards to the client, so the app
        // still sees the click. (Inert in pick mode: the press was consumed
        // before arm_click_navigate could run.)
        if released {
            self.resolve_click_navigate(button, pointer.current_location());
        }
    }

    /// Keep a click-drag on the screen-space target under the pointer (wlr
    /// layer or pinned window) in screen coordinates: smithay's default click
    /// grab would freeze the canvas-adjusted focus offset for the whole drag,
    /// scaling the motion the client sees at zoom != 1. No-op while another
    /// grab is live — e.g. a layer's own popup grab must keep routing the
    /// click, since replacing it only releases its keyboard half and the popup
    /// would linger with no dismiss-on-click-outside.
    fn maybe_grab_screen_space_click(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        button: u32,
        serial: smithay::utils::Serial,
    ) {
        if pointer.is_grabbed() {
            return;
        }
        let Some(target) = pointer.current_focus() else {
            return;
        };
        let canvas_pos_0 = pointer.current_location();
        let screen_pos_0 = canvas_to_screen(CanvasPos(canvas_pos_0), self.camera(), self.zoom()).0;
        // Pick variant: in pick mode a canvas window yields None here, so
        // `focus != target` bails — the intended outcome, since this grab is
        // only for screen-space (layer / pinned) content, never a pick target.
        let Some((focus, adjusted_0)) = self.pointer_focus_under_pick(screen_pos_0, canvas_pos_0)
        else {
            return;
        };
        if focus != target {
            return;
        }
        let screen_loc = driftwm::canvas::screen_space_origin(
            adjusted_0,
            CanvasPos(canvas_pos_0),
            driftwm::canvas::ScreenPos(screen_pos_0),
        )
        .0;
        let start_data = GrabStartData {
            focus: Some((focus, adjusted_0)),
            button,
            location: canvas_pos_0,
        };
        let grab = crate::grabs::ScreenSpaceClickGrab {
            start_data,
            screen_loc,
        };
        pointer.set_grab(self, grab, serial, smithay::input::pointer::Focus::Keep);
    }

    /// The binding a press over a screen-space layer surface runs: an
    /// `anywhere` one, since on-window and on-canvas bindings never apply there
    /// (`pointer_context` would read the canvas beneath the layer). A window
    /// binding has no window to act on over a layer, so it counts as unbound.
    /// So does everything while a grab owns the pointer: a layer's open popup
    /// or a click held on it keeps routing the press, and a binding's grab
    /// would replace it, orphaning the popup.
    fn layer_button_binding(
        &self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        mods: &smithay::input::keyboard::ModifiersState,
        button: u32,
    ) -> Option<MouseAction> {
        if pointer.is_grabbed() {
            return None;
        }
        self.press_binding(mods, button, BindingContext::Anywhere)
            .filter(|b| {
                matches!(
                    b,
                    MouseAction::PanViewport
                        | MouseAction::AdaptivePan(_)
                        | MouseAction::CenterNearest
                        | MouseAction::FocusNearest
                        | MouseAction::Action(_)
                )
            })
    }

    /// Run [`Self::layer_button_binding`] for a press over a layer. Returns
    /// `true` when the press is consumed; the layer then sees neither it nor
    /// its release.
    fn try_layer_button(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        serial: Serial,
        mods: &smithay::input::keyboard::ModifiersState,
        origin: PressOrigin,
    ) -> bool {
        let hold = config::Modifiers::from_state(mods).is_empty();
        let drag = match self.layer_button_binding(pointer, mods, button) {
            Some(MouseAction::PanViewport) => BindingDrag::Pan {
                from_empty_canvas: false,
            },
            Some(MouseAction::CenterNearest) => BindingDrag::Navigate(Action::CenterNearest),
            Some(MouseAction::FocusNearest) => BindingDrag::Navigate(Action::FocusNearest),
            Some(MouseAction::AdaptivePan(action)) => BindingDrag::AdaptivePan {
                from_empty_canvas: false,
                action,
            },
            Some(MouseAction::Action(action)) => {
                // No grab is left to take the release.
                self.swallowed_buttons.insert(button);
                self.execute_action(&action);
                return true;
            }
            _ => return false,
        };
        self.start_or_hold_binding_drag(pointer, drag, pos, button, serial, hold, origin);
        true
    }

    /// Dispatch a button press over a suspended window. Suspended windows are
    /// opaque, so this consumes every button over one (returning `true`) unless
    /// a non-move/resize modifier binding should beat the chrome, or a bare
    /// viewport drag pans over it, in which case it defers to normal dispatch.
    pub(crate) fn try_suspended_button(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        serial: smithay::utils::Serial,
        mods: smithay::input::keyboard::ModifiersState,
    ) -> bool {
        let Some((DecoTarget::Suspended(s), hit)) = self.decoration_under(pos) else {
            return false;
        };
        let id = s.id;

        // A held-modifier move/resize binding grabs the stand-in; other modifier
        // bindings defer to normal dispatch. A bare binding does NOT beat chrome —
        // the opaque frame acts like a title bar — save a viewport drag, which
        // defers too.
        let (binding, modifier_binding) =
            self.modifier_button_binding(&mods, button, BindingContext::OnWindow);
        match binding {
            Some(action @ (MouseAction::MoveWindow | MouseAction::MoveSnappedWindows))
                if modifier_binding =>
            {
                // Only `MoveSnappedWindows` carries the cluster; plain
                // `MoveWindow` stays single-window — same as the client path.
                let want_cluster = matches!(action, MouseAction::MoveSnappedWindows);
                self.focus_and_raise_suspended(id);
                self.start_suspended_move(pointer, &s, pos, button, serial, want_cluster);
                return true;
            }
            Some(action @ (MouseAction::ResizeWindow | MouseAction::ResizeWindowSnapped))
                if modifier_binding =>
            {
                // Derive cluster participation from the binding variant, like a
                // client's modifier resize — not from the SSD-border config flag.
                let want_cluster = matches!(action, MouseAction::ResizeWindowSnapped);
                self.focus_and_raise_suspended(id);
                self.start_suspended_resize(pointer, &s, pos, button, serial, None, want_cluster);
                return true;
            }
            Some(_) if modifier_binding => return false,
            _ if viewport_drag_passes_through(binding.as_ref(), button) => return false,
            _ => {}
        }

        if button == config::BTN_LEFT {
            match hit {
                DecorationHit::CloseButton => self.dismiss_suspended(id),
                DecorationHit::Label => {
                    self.focus_and_raise_suspended(id);
                    self.relaunch_suspended(id);
                }
                DecorationHit::TitleBar => {
                    self.focus_and_raise_suspended(id);
                    self.start_suspended_move(pointer, &s, pos, button, serial, false);
                }
                DecorationHit::ResizeBorder(edge) | DecorationHit::Border(Some(edge)) => {
                    self.focus_and_raise_suspended(id);
                    // A border drag has no modifier context, so it follows the
                    // config flag — same as a client's SSD-border resize.
                    let want_cluster = self.config.decoration_resize_snapped;
                    self.start_suspended_resize(
                        pointer,
                        &s,
                        pos,
                        button,
                        serial,
                        Some(edge),
                        want_cluster,
                    );
                }
                DecorationHit::Body | DecorationHit::Border(None) => {
                    // The body is focus-only for every stand-in — the bar drags.
                    // No grab replaces a menu's here, so the press ends it.
                    self.tear_down_popup_grab();
                    self.focus_and_raise_suspended(id);
                }
            }
            return true;
        }

        // Any other button over the opaque frame: focus + swallow so nothing
        // beneath receives it.
        self.focus_and_raise_suspended(id);
        true
    }

    /// Dispatch a button press in pick mode (below `zoom_interact_min`), where a
    /// canvas window or stand-in is one uniform target: the whole body picks,
    /// drag-moves or middle-click closes it, chrome and all. Returns `true`
    /// when consumed. Bypassed above the threshold, and empty canvas falls
    /// through to on-canvas bindings.
    pub(crate) fn try_pick_button(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        serial: smithay::utils::Serial,
        mods: smithay::input::keyboard::ModifiersState,
    ) -> bool {
        if !self.pick_mode() {
            return false;
        }
        // A live popup grab must keep routing the press or the popup can never
        // dismiss on click-outside (PopupPointerGrab::button ungrabs only on a
        // Pressed event), same hazard guarded in maybe_grab_screen_space_click.
        if pointer.is_grabbed() {
            return false;
        }
        // Configured held-modifier bindings win, so e.g. alt+drag still moves a
        // single window, and so does a bare viewport drag, so panning works
        // zoomed out. Hardcode OnWindow rather than calling pointer_context
        // (which runs three hit-tests the target lookup below repeats);
        // try_suspended_button re-runs this same lookup harmlessly on the
        // fall-through.
        let (binding, modifier_binding) =
            self.modifier_button_binding(&mods, button, BindingContext::OnWindow);
        if modifier_binding || viewport_drag_passes_through(binding.as_ref(), button) {
            return false;
        }

        // Resolve the target through the shared helper so the swallowed press,
        // the hover affordance and the scroll fallback can't disagree on what a
        // click hits — chrome included, which an element_under (surface-bbox)
        // lookup would miss, leaving the SSD title bar / close / borders live.
        let Some((target, edge)) = self.pick_target_under(pos) else {
            // Empty canvas (or a widget / canvas layer, which stay interactive):
            // fall through to the normal on-canvas dispatch.
            return false;
        };

        // Record the swallowed press so its release is swallowed too (drained in
        // track_held_button). Focus + raise like the suspended-tail precedent; a
        // left press also arms the center and a middle press the close, both to
        // fire on release, the band's edge kept for a left drag to resize. Not
        // right: that is a two-finger tap on a trackpad.
        self.swallowed_buttons.insert(button);
        match &target {
            PickTarget::Client(window) => self.raise_and_focus(window, serial),
            PickTarget::Suspended(id) => self.focus_and_raise_suspended(*id),
        }
        if button == config::BTN_LEFT || button == config::BTN_MIDDLE {
            self.arm_pick(target, pos, button, edge);
        }
        true
    }

    /// Once a pick-mode press has dragged past the click slop, cancel it, and
    /// for a left press promote it to a move grab (drag anywhere moves the
    /// target), or from the band to a resize of that edge.
    /// Called from both motion handlers before `pointer.motion` so the grab sees
    /// the triggering event. Returns `true` when it installed a grab.
    pub(crate) fn maybe_promote_pick(
        &mut self,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> bool {
        let Some(pending) = self.pending_pick.as_ref() else {
            return false;
        };
        let button = pending.button;
        let output = pending.output.clone();
        let press_screen_pos = pending.press_screen_pos;
        let target = pending.target.clone();
        let edge = pending.edge;

        // A release lost while locked or after an output drop never reaches the
        // resolve tail, leaving the pick armed. Without this, the first drag
        // afterwards would install a move grab with no button held — the window
        // glued to the cursor. held_buttons is kept in sync on every path.
        if !self.held_buttons.contains(&button) {
            self.cancel_pick();
            return false;
        }
        let pointer = self.seat.get_pointer().unwrap();
        // set_grab would overwrite a live grab (e.g. a concurrent popup).
        if pointer.is_grabbed() {
            return false;
        }
        // Cross-output travel makes the press screen coords incomparable, same
        // guard as PendingClickNavigate::output.
        if self.active_output().as_ref() != Some(&output) {
            return false;
        }
        let cur_screen = canvas_to_screen(CanvasPos(canvas_pos), self.camera(), self.zoom()).0;
        let dx = cur_screen.x - press_screen_pos.x;
        let dy = cur_screen.y - press_screen_pos.y;
        if dx * dx + dy * dy <= CLICK_NAVIGATE_SLOP * CLICK_NAVIGATE_SLOP {
            return false;
        }

        let serial = SERIAL_COUNTER.next_serial();
        // A drag, not a click: drop the center (else dragging past the slop and
        // back within it would move *and* center).
        self.cancel_pick();
        // Only a left drag moves: a middle press closes on a click or does
        // nothing.
        if button != config::BTN_LEFT {
            return false;
        }
        if let Some(edge) = edge {
            // From the press point, so the edge follows the whole drag, the
            // slop included. The border drag follows the config flag, as above
            // the threshold.
            let start = screen_to_canvas(ScreenPos(press_screen_pos), self.camera(), self.zoom()).0;
            let want_cluster = self.config.decoration_resize_snapped;
            return match target {
                PickTarget::Client(window) => self.start_compositor_resize_with_edge(
                    &pointer,
                    &window,
                    start,
                    button,
                    serial,
                    Some(edge),
                    want_cluster,
                ),
                PickTarget::Suspended(id) => self.find_suspended(id).is_some_and(|s| {
                    self.start_suspended_resize(
                        &pointer,
                        &s,
                        start,
                        button,
                        serial,
                        Some(edge),
                        want_cluster,
                    )
                }),
            };
        }
        match target {
            PickTarget::Client(window) => {
                let Some(initial_window_location) = self.stage.position_of(&window) else {
                    return false;
                };
                let Some(output) = self.active_output() else {
                    return false;
                };
                // The fill restore point references the pre-drag position.
                self.stage.clear_fill(&window);
                self.arm_interactive_move(&window);
                let start_data = GrabStartData {
                    focus: None,
                    button,
                    location: canvas_pos,
                };
                let grab = MoveGrab::new(
                    start_data,
                    window,
                    initial_window_location,
                    output,
                    Vec::new(),
                );
                // Own the cursor for the drag; the grab's unset restores it only
                // because grab_cursor is set here.
                self.cursor.grab_cursor = true;
                self.cursor.cursor_status = CursorImageStatus::Named(CursorIcon::Grabbing);
                pointer.set_grab(self, grab, serial, Focus::Clear);
            }
            PickTarget::Suspended(id) => {
                let Some(s) = self.find_suspended(id) else {
                    return false;
                };
                // Take the cursor only once the grab is certain — start_suspended_move
                // has its own silent bails, and a stale grab_cursor would latch
                // the Grabbing icon forever (update_decoration_cursor early-returns
                // on it). start_suspended_move clears fill and installs the grab.
                if !self.start_suspended_move(&pointer, &s, canvas_pos, button, serial, false) {
                    return false;
                }
                self.cursor.grab_cursor = true;
                self.cursor.cursor_status = CursorImageStatus::Named(CursorIcon::Grabbing);
            }
        }
        true
    }

    /// Start a drag binding's grab, or with `hold` keep the press back as a
    /// [`HeldBackPress`] until it drags or clicks. Nothing is raised, focused,
    /// forwarded or grabbed while it is held.
    #[allow(clippy::too_many_arguments)]
    fn start_or_hold_binding_drag(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        mut drag: BindingDrag,
        pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        serial: Serial,
        hold: bool,
        origin: PressOrigin,
    ) {
        if hold && let Some(output) = self.active_output() {
            // The edge is the one pressed on: the grab starts from the press
            // point as the camera shows it at promotion, which a flight during
            // the hold can carry into another cell of the window.
            if let BindingDrag::Resize { window, edge, .. } = &mut drag {
                *edge = self.resize_edge_at(window, pos);
            }
            self.held_back_press = Some(HeldBackPress {
                button,
                screen_pos: canvas_to_screen(CanvasPos(pos), self.camera(), self.zoom()).0,
                output,
                drag,
                origin,
            });
            return;
        }
        // Consumed even when the grab bails: no client sees this press.
        self.swallowed_buttons.insert(button);
        self.start_binding_drag(pointer, drag, pos, button, serial);
    }

    /// The drag `action` runs from canvas `pos`, its target resolved there.
    /// `None` for an action that is not a drag, and for a move or resize with
    /// no window under `pos` to take (empty canvas, an immovable widget).
    fn binding_drag_at(
        &self,
        action: &MouseAction,
        pos: Point<f64, smithay::utils::Logical>,
        context: BindingContext,
    ) -> Option<BindingDrag> {
        let moves = match action {
            MouseAction::MoveWindow | MouseAction::MoveSnappedWindows => true,
            MouseAction::ResizeWindow | MouseAction::ResizeWindowSnapped => false,
            MouseAction::PanViewport => {
                return Some(BindingDrag::Pan {
                    from_empty_canvas: context == BindingContext::OnCanvas,
                });
            }
            MouseAction::CenterNearest => {
                return Some(BindingDrag::Navigate(Action::CenterNearest));
            }
            MouseAction::FocusNearest => return Some(BindingDrag::Navigate(Action::FocusNearest)),
            MouseAction::AdaptivePan(action) => {
                return Some(BindingDrag::AdaptivePan {
                    from_empty_canvas: context == BindingContext::OnCanvas,
                    action: action.clone(),
                });
            }
            MouseAction::Action(_) | MouseAction::Zoom => return None,
        };
        // The walk below skips pins and would take the canvas window drawn
        // under one. A held drag over a fullscreen window meets a pin when the
        // window was pinned before it went fullscreen: the exit pins it again.
        if self.stage.has_pinned()
            && let Some(window) = self
                .pinned_owner_under(canvas_to_screen(CanvasPos(pos), self.camera(), self.zoom()).0)
        {
            if window.widget_is_immovable() {
                return None;
            }
            return Some(if moves {
                BindingDrag::PinnedMove(window)
            } else {
                // Pins never cluster.
                BindingDrag::Resize {
                    window,
                    cluster: false,
                    edge: None,
                }
            });
        }
        // Chrome counts: a modifier binding skips the decoration branch, so a
        // title-bar press must still resolve to its window.
        let window = self
            .topmost_client_under(pos)
            .filter(|w| !w.widget_is_immovable())?;
        let cluster = matches!(
            action,
            MouseAction::MoveSnappedWindows | MouseAction::ResizeWindowSnapped
        );
        Some(if moves {
            BindingDrag::Move { window, cluster }
        } else {
            BindingDrag::Resize {
                window,
                cluster,
                edge: None,
            }
        })
    }

    /// Start the grab a drag binding runs, from canvas `pos`. Returns whether a
    /// grab was installed.
    fn start_binding_drag(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        drag: BindingDrag,
        pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        serial: Serial,
    ) -> bool {
        match drag {
            BindingDrag::Move {
                window,
                cluster: want_cluster,
            } => {
                self.raise_and_focus(&window, serial);

                let Some(initial_window_location) = self.stage.position_of(&window) else {
                    return false;
                };
                let Some(output) = self.active_output() else {
                    return false;
                };
                let start_data = GrabStartData {
                    focus: None,
                    button,
                    location: pos,
                };
                // Only MoveSnappedWindows captures the cluster;
                // plain MoveWindow stays strictly single-window.
                let cluster_members = if want_cluster {
                    self.cluster_snapshot_for_drag(
                        &StageWindow::Client(window.clone()),
                        initial_window_location,
                    )
                } else {
                    Vec::new()
                };
                // Re-anchoring invalidates any fill restore point —
                // for the primary and every member dragged along.
                self.stage.clear_fill(&window);
                for (member, _) in &cluster_members {
                    self.stage.clear_fill(member);
                }
                self.arm_interactive_move(&window);
                let grab = MoveGrab::new(
                    start_data,
                    window,
                    initial_window_location,
                    output,
                    cluster_members,
                );
                pointer.set_grab(self, grab, serial, Focus::Clear);
                true
            }
            BindingDrag::Resize {
                window,
                cluster,
                edge,
            } => {
                self.raise_and_focus(&window, serial);
                self.start_compositor_resize_with_edge(
                    pointer, &window, pos, button, serial, edge, cluster,
                )
            }
            BindingDrag::PinnedMove(window) => {
                self.raise_and_focus(&window, serial);
                self.start_pinned_move(pointer, &window, pos, button, serial)
            }
            BindingDrag::Pan { from_empty_canvas } => {
                self.start_pan_grab(pointer, pos, button, serial, from_empty_canvas)
            }
            BindingDrag::Navigate(action) => {
                self.start_navigate_grab(pointer, pos, button, serial, action)
            }
            BindingDrag::AdaptivePan {
                from_empty_canvas,
                action,
            } => self.start_adaptive_pan_grab(
                pointer,
                pos,
                button,
                serial,
                from_empty_canvas,
                action,
            ),
            // OnWindow, as the fullscreen press looked its binding up: a pan
            // from there is never from empty canvas.
            BindingDrag::Unresolved { action, .. } => {
                match self.binding_drag_at(&action, pos, BindingContext::OnWindow) {
                    Some(drag) => self.start_binding_drag(pointer, drag, pos, button, serial),
                    None => false,
                }
            }
        }
    }

    /// Resolve a held-back press as a click when this button event ends its
    /// hold: the press's own release, or another button going down while it
    /// is still held. A fresh press of the same button means its release was
    /// lost, so the stale press goes with nothing delivered.
    fn resolve_held_back_press(
        &mut self,
        button: u32,
        button_state: ButtonState,
        time: InputTime,
        suppression: &mut ReleaseSuppression,
    ) {
        let Some(held_button) = self.held_back_press.as_ref().map(|held| held.button) else {
            return;
        };
        match button_state {
            ButtonState::Released if button == held_button => {
                self.deliver_held_press(time);
                // `track_held_button` drained this release before the replay,
                // which can swallow the press (pick mode) or leave it unsent.
                suppression.swallowed |= self.swallowed_buttons.remove(&button);
                suppression.unsent |= self.unsent_buttons.remove(&button);
            }
            ButtonState::Pressed if button == held_button => self.held_back_press = None,
            ButtonState::Pressed if self.held_buttons.contains(&held_button) => {
                self.deliver_held_press(time);
            }
            ButtonState::Pressed => self.held_back_press = None,
            ButtonState::Released => {}
        }
    }

    /// Replay the held-back press as though nothing were bound to it, at
    /// `time` and with a fresh serial (or the one its other stream announced,
    /// while the pointer is still where that stream pressed). A press that can
    /// no longer reach what it landed on — a grab arrived meanwhile, or the
    /// pointer is on another output — is dropped instead, and its release
    /// with it.
    fn deliver_held_press(&mut self, time: InputTime) {
        let Some(held) = self.held_back_press.take() else {
            return;
        };
        let grabbed = self.seat.get_pointer().unwrap().is_grabbed();
        if grabbed || self.active_output().as_ref() != Some(&held.output) {
            self.unsent_buttons.insert(held.button);
            return;
        }
        // As on the tip itself, its serial goes only where the tool is: the
        // mouse may have moved the pointer onto another client meanwhile.
        let origin = PressOrigin {
            forward_serial: held.origin.forward_serial.filter(|_| self.pointer_at_pen()),
            ..held.origin
        };
        self.replaying_press = true;
        self.pointer_button(
            held.button,
            ButtonState::Pressed,
            time,
            origin,
            ReleaseSuppression::default(),
        );
        self.replaying_press = false;
    }

    /// Once a held-back press has dragged past the click slop, start the grab
    /// its binding resolved at the press, from the press point, so the
    /// triggering motion carries the whole distance travelled. Called from
    /// both motion handlers before `pointer.motion` so the grab sees that
    /// motion.
    ///
    /// Returns `true` once the press passed the slop and was taken, whether
    /// or not a grab started. The drag may have left fullscreen, which moves
    /// the camera under the triggering motion, so the caller re-reads that
    /// motion's canvas position.
    pub(crate) fn maybe_promote_held_press(
        &mut self,
        canvas_pos: Point<f64, smithay::utils::Logical>,
    ) -> bool {
        let Some(held) = self.held_back_press.as_ref() else {
            return false;
        };
        // A release lost while locked or after an output drop leaves the
        // press held with no button down; a drag from it would glue the grab
        // to the cursor.
        if !self.held_buttons.contains(&held.button) {
            self.held_back_press = None;
            return false;
        }
        let pointer = self.seat.get_pointer().unwrap();
        // The release resolves the press in each of these. A pointer lock can
        // arrive while the press is held, and the binding counts as unbound
        // under one.
        if pointer.is_grabbed()
            || self.active_output().as_ref() != Some(&held.output)
            || self.pointer_constraint_locked()
        {
            return false;
        }
        let cur_screen = canvas_to_screen(CanvasPos(canvas_pos), self.camera(), self.zoom()).0;
        let dx = cur_screen.x - held.screen_pos.x;
        let dy = cur_screen.y - held.screen_pos.y;
        if dx * dx + dy * dy <= CLICK_NAVIGATE_SLOP * CLICK_NAVIGATE_SLOP {
            return false;
        }

        let Some(held) = self.held_back_press.take() else {
            return false;
        };
        // A drag leaves fullscreen as a modifier drag binding's press does, so
        // what it acts on is read off the restored canvas. Ahead of the checks
        // below: only the exit pins again a window pinned before it went
        // fullscreen.
        if self.is_fullscreen() {
            self.exit_fullscreen();
        }
        // Checked before anything raises: the window may have closed or been
        // suspended while the press was held, or been pinned or unpinned,
        // which takes it out of the space its move was resolved for. A resize
        // starts in either space.
        let gone = held
            .drag
            .window()
            .is_some_and(|w| !w.alive() || self.stage.position_of(w).is_none());
        let pin_flipped = match &held.drag {
            BindingDrag::Move { window, .. } => self.stage.pin_of(window).is_some(),
            BindingDrag::PinnedMove(window) => self.stage.pin_of(window).is_none(),
            _ => false,
        };
        if gone || pin_flipped {
            self.unsent_buttons.insert(held.button);
            return true;
        }
        let start = screen_to_canvas(ScreenPos(held.screen_pos), self.camera(), self.zoom()).0;
        let serial = SERIAL_COUNTER.next_serial();
        if self.start_binding_drag(&pointer, held.drag, start, held.button, serial) {
            self.swallowed_buttons.insert(held.button);
        } else {
            self.unsent_buttons.insert(held.button);
        }
        true
    }

    /// Returns `true` when the grab was installed; `false` on a silent bail
    /// (no position or no active output), so callers that own the cursor can
    /// avoid latching a grab icon on a move that never started.
    pub(super) fn start_suspended_move(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        s: &Rc<SuspendedWindow>,
        pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        serial: smithay::utils::Serial,
        want_cluster: bool,
    ) -> bool {
        let element = StageWindow::Suspended(s.clone());
        let Some(origin) = self.stage.position_of(&element) else {
            return false;
        };
        let Some(output) = self.active_output() else {
            return false;
        };
        // Only a cluster-move binding (`MoveSnappedWindows`) carries the
        // cluster; a plain move / title-bar / body drag stays single-window,
        // mirroring the client move dispatch.
        let cluster_members = if want_cluster {
            self.cluster_snapshot_for_drag(&element, origin)
        } else {
            Vec::new()
        };
        // Re-anchoring the primary and every member invalidates their fill
        // restore points.
        self.stage.clear_fill(&element);
        for (member, _) in &cluster_members {
            self.stage.clear_fill(member);
        }
        let start_data = GrabStartData {
            focus: None,
            button,
            location: pos,
        };
        self.arm_interactive_move(&s.id);
        let grab = MoveGrab::new(start_data, s.id, origin, output, cluster_members);
        pointer.set_grab(self, grab, serial, Focus::Clear);
        true
    }

    /// Returns `true` when the grab was installed, as `start_suspended_move`.
    #[allow(clippy::too_many_arguments)]
    fn start_suspended_resize(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        s: &Rc<SuspendedWindow>,
        pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        serial: smithay::utils::Serial,
        explicit_edge: Option<xdg_toplevel::ResizeEdge>,
        want_cluster: bool,
    ) -> bool {
        let element = StageWindow::Suspended(s.clone());
        let Some(origin) = self.stage.position_of(&element) else {
            return false;
        };
        let Some(output) = self.active_output() else {
            return false;
        };
        let size = s.size.get();
        let edges =
            explicit_edge.unwrap_or_else(|| edges_from_position(pos, origin.to_f64(), size));
        self.cursor.grab_cursor = true;
        self.cursor.cursor_status = CursorImageStatus::Named(resize_cursor(edges));
        let start_data = GrabStartData {
            focus: None,
            button,
            location: pos,
        };
        // Snapshot the cluster only when the caller opted in — the binding
        // variant (`ResizeWindowSnapped`) for a modifier resize, the config flag
        // for an SSD-border drag — mirroring the client resize path.
        let cluster_resize = if want_cluster {
            self.cluster_snapshot_for_resize(&element, edges)
        } else {
            ClusterResizeSnapshot::empty()
        };
        // Before the anchor is taken, as at every other resize seed site: the
        // cancel is what stops a flight from moving the camera the anchor is
        // projected through.
        self.arm_interactive_move(&s.id);
        let suspended_constraints =
            crate::grabs::SizeConstraints::for_suspended(self.suspended_chrome());
        let grab = ResizeGrab::new(
            start_data,
            s.id,
            edges,
            origin,
            size,
            output,
            suspended_constraints,
            cluster_resize,
            None,
            None,
        );
        pointer.set_grab(self, grab, serial, Focus::Clear);
        true
    }

    /// Dispatch a left/other button press over a screen-pinned window in screen
    /// coords: SSD decoration (close / title-bar move / resize border), then
    /// mouse-binding move/resize/viewport drag, else focus + forward the click to
    /// the client.
    /// Returns `true` if the press was consumed (caller should stop dispatching).
    #[allow(clippy::too_many_arguments)]
    fn try_pinned_button(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        button_state: ButtonState,
        serial: smithay::utils::Serial,
        forward_serial: smithay::utils::Serial,
        mods: smithay::input::keyboard::ModifiersState,
        time: InputTime,
        origin: PressOrigin,
    ) -> bool {
        if !self.stage.has_pinned() {
            return false;
        }
        let screen_pos = canvas_to_screen(CanvasPos(pos), self.camera(), self.zoom()).0;

        // `modifier_binding` gates the pinned chrome path below, as on the canvas path.
        let (mut binding, mut modifier_binding) =
            self.modifier_button_binding(&mods, button, BindingContext::OnWindow);

        // `pass_mouse` resolves its subject here rather than reusing the owner
        // lookup below: the chrome arm in between deliberately hits outside the
        // surface, and clearing `modifier_binding` has to reach it.
        if binding.is_some()
            && self.target_claims(pos, &mods, config::MouseTrigger::for_button(button))
        {
            binding = None;
            modifier_binding = false;
        }

        if !modifier_binding
            && button == config::BTN_LEFT
            && let PinnedChrome::Hit(window, hit) = self.pinned_decoration_under(screen_pos)
        {
            let immovable = window
                .wl_surface()
                .and_then(|s| config::applied_rule(&s))
                .is_some_and(|r| r.widget_is_immovable());
            // Chrome consumes the press, so no client gets its release; the
            // grabs below are focus-less on this button, so it still ends them.
            self.swallowed_buttons.insert(button);
            match hit {
                DecorationHit::CloseButton => window.send_close(),
                DecorationHit::TitleBar if !immovable => {
                    self.raise_and_focus(&window, serial);
                    self.start_pinned_move(pointer, &window, pos, button, serial);
                }
                DecorationHit::ResizeBorder(edge) | DecorationHit::Border(Some(edge))
                    if !immovable =>
                {
                    self.raise_and_focus(&window, serial);
                    self.start_compositor_resize_with_edge(
                        pointer,
                        &window,
                        pos,
                        button,
                        serial,
                        Some(edge),
                        false,
                    );
                }
                // The border press without the resize; a widget takes focus
                // without a raise, as on its content. It starts no grab to
                // replace a menu's, so it ends the menu itself.
                DecorationHit::Border(None) if !immovable => {
                    self.tear_down_popup_grab();
                    if window.is_widget() {
                        self.set_window_focus(
                            window.wl_surface().map(|s| FocusTarget(s.into_owned())),
                            serial,
                        );
                    } else {
                        self.raise_and_focus(&window, serial);
                    }
                }
                _ => {
                    if let Some(s) = window.wl_surface() {
                        self.set_window_focus(Some(FocusTarget(s.into_owned())), serial);
                    }
                }
            }
            return true;
        }

        // Any press the bare-left chrome arm above did not consume is still the
        // pin's over its chrome or resize margin: a bound action acts on it, an
        // unbound press focuses it. Neither band gives pointer focus, so the
        // forward below reaches no client, but it still installs the implicit
        // grab that keeps focus off a client until release.
        let Some(window) = self.pinned_owner_under(screen_pos) else {
            return false;
        };
        // A viewport drag starts here, even over an immovable widget, since it
        // never moves the pin. The canvas dispatch's walks skip pins, so there
        // chrome or a stand-in drawn behind this one would take the press.
        if let Some(
            action @ (MouseAction::PanViewport
            | MouseAction::CenterNearest
            | MouseAction::FocusNearest
            | MouseAction::AdaptivePan(_)),
        ) = &binding
            && let Some(drag) = self.binding_drag_at(action, pos, BindingContext::OnWindow)
        {
            let hold = !modifier_binding;
            self.start_or_hold_binding_drag(pointer, drag, pos, button, serial, hold, origin);
            return true;
        }
        if let Some(action) = binding
            && !window.widget_is_immovable()
        {
            match action {
                MouseAction::MoveWindow | MouseAction::MoveSnappedWindows => {
                    let drag = BindingDrag::PinnedMove(window);
                    let hold = !modifier_binding;
                    self.start_or_hold_binding_drag(
                        pointer, drag, pos, button, serial, hold, origin,
                    );
                    return true;
                }
                MouseAction::ResizeWindow | MouseAction::ResizeWindowSnapped => {
                    // Pins never cluster; the resize infers the edge in screen
                    // space against the pinned rect.
                    let drag = BindingDrag::Resize {
                        window,
                        cluster: false,
                        edge: None,
                    };
                    let hold = !modifier_binding;
                    self.start_or_hold_binding_drag(
                        pointer, drag, pos, button, serial, hold, origin,
                    );
                    return true;
                }
                MouseAction::Action(ref a) => {
                    self.raise_and_focus(&window, serial);
                    let a = a.clone();
                    // No grab is left to take the release.
                    self.swallowed_buttons.insert(button);
                    self.execute_action(&a);
                    return true;
                }
                _ => {}
            }
        }
        // Same policy as the unpinned click branch: a widget takes keyboard
        // focus without a raise (or MRU entry).
        if window.is_widget() {
            self.set_window_focus(
                window.wl_surface().map(|s| FocusTarget(s.into_owned())),
                serial,
            );
        } else {
            self.raise_and_focus(&window, serial);
        }
        if button_state == ButtonState::Pressed {
            self.maybe_grab_screen_space_click(pointer, button, forward_serial);
        }
        pointer.button(
            self,
            &ButtonEvent {
                button,
                state: button_state,
                serial: forward_serial,
                time,
            },
        );
        pointer.frame(self);
        true
    }

    /// Start a screen-space move grab for a pinned window. The grab tracks the
    /// cursor with the fixed screen-offset captured here.
    ///
    /// Returns `true` when the grab was installed; `false` on a silent bail (the
    /// window isn't pinned, or its pin output is gone), so callers that raise or
    /// focus around the drag can hold that back until the grab is certain.
    pub(crate) fn start_pinned_move(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        window: &smithay::desktop::Window,
        pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        serial: smithay::utils::Serial,
    ) -> bool {
        let Some(site) = self.stage.pin_of(window).cloned() else {
            return false;
        };
        let Some(output) = self.output_by_name(&site.output) else {
            return false;
        };
        let screen_pos = site.screen_pos;
        let (camera, zoom) = {
            let os = crate::state::output_state(&output);
            (os.camera, os.zoom)
        };
        let cursor_screen = canvas_to_screen(CanvasPos(pos), camera, zoom).0;
        let grab_offset = screen_pos.to_f64() - cursor_screen;
        let start_data = GrabStartData {
            focus: None,
            button,
            location: pos,
        };
        self.arm_interactive_move(window);
        let grab = MoveGrab::new_pinned(start_data, window.clone(), output, grab_offset);
        pointer.set_grab(self, grab, serial, Focus::Clear);
        true
    }

    /// Start a compositor-side resize grab. If `explicit_edge` is provided, use it;
    /// otherwise infer edges from pointer position within the window.
    ///
    /// `want_cluster = true` snapshots the focused window's snap cluster so
    /// neighbors are translated along with the resize (opt-in). `false` keeps
    /// resize strictly single-window — the grab still runs the cluster code
    /// path, but over an empty snapshot that short-circuits to no-op.
    ///
    /// Returns `true` when the grab was installed. Every bail comes before the
    /// first side effect, so `false` means nothing was touched — no fit/fill
    /// clear, no `ResizeState`, no `Resizing` on the toplevel, no grab cursor —
    /// so a caller that raised or focused for this resize can hold that back
    /// instead of stranding a half-started resize. The gesture arms do exactly
    /// that; the press-time pointer callers raise first and ignore the result,
    /// since their own pickers already rule every bail out. A held-press
    /// promotion returns it as its own.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_compositor_resize_with_edge(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        window: &smithay::desktop::Window,
        pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        serial: smithay::utils::Serial,
        explicit_edge: Option<xdg_toplevel::ResizeEdge>,
        want_cluster: bool,
    ) -> bool {
        let Some(initial_window_location) = self.stage.position_of(window) else {
            return false;
        };
        let initial_window_size = window.geometry().size;

        let Some(wl_surface) = window.wl_surface().map(|s| s.into_owned()) else {
            return false;
        };

        // Pinned windows resize in screen space; capture their `screen_pos` and
        // fixed output so the grab and the commit-time reposition use the right
        // anchor. `None` for normal canvas windows.
        let pinned_site = self.stage.pin_of(window).cloned();
        let pinned_initial_screen_pos = pinned_site.as_ref().map(|s| s.screen_pos);
        let pinned_output = pinned_site
            .as_ref()
            .and_then(|s| self.output_by_name(&s.output));
        let Some(output) = pinned_output.or_else(|| self.active_output()) else {
            return false;
        };

        let Some(edges) = explicit_edge.or_else(|| self.resize_edge_at(window, pos)) else {
            return false;
        };

        self.begin_client_resize(
            window,
            &wl_surface,
            edges,
            initial_window_size,
            pinned_initial_screen_pos,
        );

        self.cursor.grab_cursor = true;
        self.cursor.cursor_status = CursorImageStatus::Named(resize_cursor(edges));

        let start_data = GrabStartData {
            focus: None,
            button,
            location: pos,
        };
        // Only snapshot the cluster when the caller opted in. Pinned windows
        // never cluster (they're off-canvas), so force the empty snapshot.
        // For single-window resize (`want_cluster = false`) we hand the grab an
        // empty snapshot so `cluster_resize.members.is_empty()` short-circuits
        // the motion-time cascade and `snap_targets` sees no exclusions —
        // exactly the pre-slice-2 behavior.
        let cluster_resize = if want_cluster && pinned_initial_screen_pos.is_none() {
            self.cluster_snapshot_for_resize(&StageWindow::Client(window.clone()), edges)
        } else {
            ClusterResizeSnapshot::empty()
        };
        let constraints = crate::grabs::SizeConstraints::for_window(window);
        let locked_ratio = crate::grabs::locked_ratio_for(window, initial_window_size);
        let grab = ResizeGrab::new(
            start_data,
            window.clone(),
            edges,
            initial_window_location,
            initial_window_size,
            output,
            constraints,
            cluster_resize,
            pinned_initial_screen_pos,
            locked_ratio,
        );
        pointer.set_grab(self, grab, serial, Focus::Clear);
        true
    }

    /// The edge a resize from canvas `pos` drags: the cell of the window's
    /// 3×3 grid the point falls in. `None` when the window is not staged.
    fn resize_edge_at(
        &self,
        window: &smithay::desktop::Window,
        pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<xdg_toplevel::ResizeEdge> {
        let size = window.geometry().size;
        // Pinned windows live in screen space — infer the edge against their
        // screen rect, since the canvas-space inference is wrong at zoom != 1.
        if let Some((sp, output)) = self.stage.pin_of(window).and_then(|site| {
            self.output_by_name(&site.output)
                .map(|o| (site.screen_pos, o))
        }) {
            let (camera, zoom) = {
                let os = crate::state::output_state(&output);
                (os.camera, os.zoom)
            };
            let screen_pos = canvas_to_screen(CanvasPos(pos), camera, zoom).0;
            return Some(edges_from_position(screen_pos, sp.to_f64(), size));
        }
        let location = self.stage.position_of(window)?;
        Some(edges_from_position(pos, location.to_f64(), size))
    }

    /// Whether input comes from the nested backend, whose one virtual device
    /// stands for mouse and touchpad together.
    fn nested_input(&self) -> bool {
        matches!(self.backend, Some(crate::backend::Backend::Winit(_)))
    }

    /// The scroll source driftwm acts on and forwards. On the nested backend
    /// it follows the delta kind, a line delta being a wheel and a pixel delta
    /// continuous: the virtual device's finger scrolls report both axes on
    /// every event, which the finger paths read as one axis stopping, and may
    /// never report a lift.
    pub(super) fn axis_source<I: InputBackend>(&self, event: &I::PointerAxisEvent) -> AxisSource {
        if !self.nested_input() {
            return event.source();
        }
        if event.amount_v120(Axis::Vertical).is_some() {
            AxisSource::Wheel
        } else {
            AxisSource::Continuous
        }
    }

    pub(super) fn on_pointer_axis<I: InputBackend>(&mut self, event: I::PointerAxisEvent) {
        if self.space.outputs().next().is_none() {
            return;
        }
        // A scene change and this scroll can share one dispatch, and the
        // routing below is only as fresh as the last pull.
        self.refresh_pointer_focus();
        // Over a layer surface only `anywhere` bindings apply, and what they
        // leave unbound is the layer's scroll. The canvas-space hit tests below
        // read what lies beneath the layer, so each one skips it.
        let over_layer = self.pointer_over.is_layer();

        let keyboard = self.seat.get_keyboard().unwrap();
        let mods = keyboard.modifier_state();
        let pointer = self.seat.get_pointer().unwrap();
        let mut pos = pointer.current_location();
        let source = self.axis_source::<I>(&event);

        // Capped once above every branch below, so whichever of them owns
        // this scroll — a client, `drift_pan`, or nothing — sees the same
        // amounts.
        let amounts = self.damp_axis_amounts::<I>(&event, source);

        // Discrete wheel-notch bindings (wheel-up / wheel-down) run any
        // action once per notch — volume on mod+shift+scroll and the like.
        // Wheel sources only: finger and continuous scrolling have no
        // notches. Checked before the fullscreen block so a notch action
        // fires like a keybinding, without exiting fullscreen.
        if matches!(source, AxisSource::Wheel | AxisSource::WheelTilt) {
            let v = event
                .amount_v120(Axis::Vertical)
                .map(|v| v / 120.0)
                .or_else(|| event.amount(Axis::Vertical).map(|v| v / 15.0))
                .unwrap_or(0.0);
            let notch_context = if over_layer {
                BindingContext::Anywhere
            } else if self.is_fullscreen() {
                // The fullscreen window fills the screen.
                BindingContext::OnWindow
            } else {
                self.pointer_context(pos)
            };
            if v != 0.0
                && let Some(MouseAction::Action(act)) = self
                    .config
                    .mouse_wheel_step_lookup_ctx(&mods, v < 0.0, notch_context)
                    .cloned()
                && (over_layer || !self.pass_mouse_claims_notch(pos, &mods, v < 0.0, notch_context))
            {
                // Every event counts toward a zoom run, sub-notch ones too: a
                // slow spin's whole notches can be further apart than the pause
                // that ends the run, and a new spin's first event often fires
                // no notch at all.
                if matches!(act, Action::ZoomIn | Action::ZoomOut) {
                    self.note_wheel_zoom_event(Event::time(&event).millis());
                }
                // High-resolution wheels emit sub-notch v120 deltas;
                // accumulate to whole notches so a flick fires the action
                // once per notch, not once per event.
                if self.wheel_notch_accum != 0.0 && self.wheel_notch_accum.signum() != v.signum() {
                    self.wheel_notch_accum = 0.0;
                }
                self.wheel_notch_accum += v;
                let whole = self.wheel_notch_accum.abs().floor();
                self.wheel_notch_accum -= self.wheel_notch_accum.signum() * whole;
                let notches = (whole as u32).min(10);
                for _ in 0..notches {
                    self.execute_action_as(&act, ZoomStepKind::Continued);
                }
                // Consume sub-notch events too — the binding owns this
                // scroll; forwarding the fractions would double-handle it.
                self.reset_scroll_window();
                let frame = AxisFrame::new(Event::time(&event));
                pointer.axis(self, frame);
                pointer.frame(self);
                return;
            }
        }

        // During fullscreen the window fills the screen. Scroll dispatch only
        // implements continuous pan/zoom, so exit fullscreen for those and run
        // them on the restored canvas; any other bound scroll falls through
        // unexited (a no-op below); unbound scroll forwards to the app.
        if self.is_fullscreen() {
            // An Overlay layer still renders over the window.
            let fs_context = if over_layer {
                BindingContext::Anywhere
            } else {
                BindingContext::OnWindow
            };
            let mut fs_scroll = self
                .config
                .mouse_scroll_lookup_ctx(&mods, source, fs_context)
                .cloned();
            if fs_scroll.is_some()
                && !over_layer
                && self.fullscreen_claims(&mods, config::MouseTrigger::for_axis_source(source))
            {
                fs_scroll = None;
            }
            match fs_scroll {
                Some(MouseAction::PanViewport | MouseAction::Zoom) => {
                    // Dispatch below anchors pan/zoom on `pos`, so it must be
                    // the post-exit position (the exit warps the pointer).
                    self.exit_fullscreen();
                    pos = pointer.current_location();
                }
                Some(_) => {}
                None => {
                    let frame = build_client_axis_frame::<I>(&event, source, amounts);
                    self.forward_client_axis(frame, amounts);
                    return;
                }
            }
        }

        // Compute context — recent_pan stickiness forces OnCanvas to prevent
        // jitter when a window slides under the pointer during a pan gesture.
        let recent_pan = self.last_scroll_pan().is_some_and(|t: std::time::Instant| {
            t.elapsed() < std::time::Duration::from_millis(150)
        });
        let context = if over_layer {
            BindingContext::Anywhere
        } else if recent_pan {
            BindingContext::OnCanvas
        } else {
            self.pointer_context(pos)
        };
        if context == BindingContext::OnWindow {
            self.touch_young_window_under_pointer();
        }

        // Single lookup: context-aware
        let mut action = self
            .config
            .mouse_scroll_lookup_ctx(&mods, source, context)
            .cloned();

        // `pass_mouse`: the `recent_pan` override above already resolves
        // OnCanvas, so a claim here can't fire mid-pan.
        if action.is_some()
            && context == BindingContext::OnWindow
            && !self.pick_mode()
            && self.target_claims(pos, &mods, config::MouseTrigger::for_axis_source(source))
        {
            action = None;
        }

        // Pick mode cuts a canvas window off from pointer focus, so a bare
        // scroll over one finds no binding (OnWindow is empty and the `anywhere`
        // scroll defaults are all mod-qualified) and would dispatch to a client
        // that can't receive it — dying silently. Retry against OnCanvas so it
        // pans instead. Gated on a non-widget canvas window actually being under
        // the pointer (the same surface-tree test pick mode suppresses on), so
        // widget / canvas-layer scroll stays interactive and still reaches the
        // client. Something drawn in screen space over that window (a pin) owns
        // the scroll, so the retry declines there too.
        if action.is_none()
            && !self.pointer_over.is_screen_space()
            && self.pick_mode()
            && self.pick_target_under(pos).is_some()
        {
            action = self
                .config
                .mouse_scroll_lookup_ctx(&mods, source, BindingContext::OnCanvas)
                .cloned();
        }

        if let Some(action) = action {
            // Set by the pan branch, so the tail below keeps the window it
            // just recorded into.
            let mut panned = false;
            match action {
                MouseAction::PanViewport => {
                    // Damped, like a client gets: `drift_pan` feeds the
                    // velocity tracker the canvas flings from.
                    let h = amounts.0.unwrap_or(0.0);
                    let v = amounts.1.unwrap_or(0.0);
                    if h != 0.0 || v != 0.0 {
                        if source == AxisSource::Finger {
                            self.set_last_scroll_pan(Some(std::time::Instant::now()));
                        }
                        panned = true;
                        // A delivered finger scroll counts toward the speed the
                        // next cap measures against; a wheel is no part of that
                        // gesture.
                        if source == AxisSource::Finger
                            && self.config.trackpad.scroll_liftoff_damping
                        {
                            self.record_scroll_sample(amounts, Event::time(&event).millis());
                        }
                        let s = self.config.trackpad_speed;
                        let canvas_delta: Point<f64, smithay::utils::Logical> =
                            Point::from((h * s / self.zoom(), v * s / self.zoom()));
                        let canvas_delta =
                            self.drift_pan(canvas_delta, Event::time(&event).millis());
                        // Zero means the camera did not move: a fullscreen output
                        // refusing the pan, a `trackpad_speed` of 0, or no active
                        // output to pan. The cursor is where it already was, so
                        // dispatching would only flush a same-position event and
                        // re-run the hit test — in the fullscreen case, over a
                        // scene the cull has already removed.
                        if canvas_delta.x != 0.0 || canvas_delta.y != 0.0 {
                            let new_pos = pos + canvas_delta;
                            // A locked client must get no motion: move the
                            // cursor silently, releasing the lock if the pan
                            // carried it off the locked surface.
                            if self.pointer_constraint_locked() {
                                self.warp_pointer(new_pos);
                            } else {
                                let serial = SERIAL_COUNTER.next_serial();
                                // Suspended-aware cascade: a stand-in under the
                                // panned cursor yields no focus, matching a real
                                // motion. Uses the pick variant — routing only the
                                // obvious motion sites would let this re-dispatch
                                // restore client focus on every scroll event,
                                // undoing the pick guard.
                                let screen_pos = canvas_to_screen(
                                    CanvasPos(new_pos),
                                    self.camera(),
                                    self.zoom(),
                                )
                                .0;
                                let under = self.pointer_focus_under_pick(screen_pos, new_pos);
                                self.dispatch_compositor_pointer_motion(
                                    under,
                                    new_pos,
                                    serial,
                                    Event::time(&event),
                                );
                            }
                        }
                    } else if source == AxisSource::Finger {
                        // amount(axis) == Some(0.0) or None → finger lifted, launch momentum
                        self.launch_momentum();
                    }
                }
                MouseAction::Zoom => {
                    let v = event
                        .amount(Axis::Vertical)
                        .or_else(|| event.amount_v120(Axis::Vertical).map(|v| v * 15.0 / 120.0))
                        .unwrap_or(0.0);
                    if v != 0.0 {
                        self.note_wheel_zoom_event(Event::time(&event).millis());
                        let steps = -v / 30.0 * self.config.zoom_mouse_speed;
                        let factor = self.config.zoom_step.powf(steps);
                        let cur_zoom = self.zoom();
                        let base_zoom = self.zoom_target().unwrap_or(cur_zoom);
                        let clamped =
                            (base_zoom * factor).clamp(self.min_zoom(), self.config.zoom_max);
                        let target_zoom =
                            self.stepped_zoom(ZoomStepKind::Continued, base_zoom, clamped);

                        if target_zoom != base_zoom {
                            self.user_moved_camera();
                            let camera = self.camera();
                            let screen_pos = canvas_to_screen(CanvasPos(pos), camera, cur_zoom).0;
                            // The rule judges where the flight lands, from the
                            // live view and from where the flight of a notch
                            // before was heading: a zoom in toward a wall
                            // overshoots it on the way, and notches judged from
                            // the live view alone would land out by the
                            // overshoot. A navigation the notch replaces was
                            // never judged, so its destination judges nothing.
                            // The anchor moved by the cut moves the landing by
                            // as much.
                            let own_flight = self
                                .with_output_state(|os| {
                                    os.wheel_zoom_flight
                                        .filter(|&flight| {
                                            Some(flight)
                                                == os.zoom_animation_anchor.zip(os.zoom_target)
                                        })
                                        .map(|(anchor, _)| anchor)
                                })
                                .flatten();
                            let zoom_flying = own_flight.is_some();
                            // Its own flight still owes the point under its
                            // anchor the rest of the way, a pan key's step
                            // included: a pivot on the live point alone would
                            // drop what is left.
                            let pivot = match own_flight {
                                Some(flight) => {
                                    pos + (zoom_anchor_camera(
                                        flight.canvas,
                                        flight.screen,
                                        cur_zoom,
                                    ) - camera)
                                }
                                None => pos,
                            };
                            let landing = zoom_anchor_camera(pivot, screen_pos, target_zoom);
                            let heading = self.landing_view();
                            let mut allowed =
                                self.hand_camera((camera, cur_zoom), landing, target_zoom);
                            if zoom_flying {
                                allowed = self.hand_camera(heading, allowed, target_zoom);
                            }
                            let anchor = if allowed == landing {
                                pivot
                            } else {
                                pivot + (allowed - landing)
                            };
                            self.with_output_state(|os| {
                                let flight = ZoomAnimationAnchor {
                                    canvas: anchor,
                                    screen: screen_pos,
                                };
                                os.zoom_target = Some(target_zoom);
                                os.zoom_animation_anchor = Some(flight);
                                os.wheel_zoom_flight = Some((flight, target_zoom));
                                os.camera_target = None;
                                os.overview_return = None;
                                os.momentum.stop();
                            });
                            // No resync here: zoom is unchanged until the
                            // animation ticks, which warp through the guarded
                            // focus path.
                        }
                    } else if source == AxisSource::Finger
                        && event.amount(Axis::Horizontal).unwrap_or(0.0) == 0.0
                    {
                        // Fingers leaving the pad end the run at once, not
                        // after the pause.
                        self.with_output_state(|os| {
                            os.zoom_step_detent = None;
                            os.wheel_zoom_msec = None;
                        });
                    }
                }
                _ => {} // other mouse actions don't apply to scroll
            }
            if !panned {
                self.reset_scroll_window();
            }
            let frame = AxisFrame::new(Event::time(&event));
            pointer.axis(self, frame);
            pointer.frame(self);
            return;
        }

        // No binding matched — forward scroll to the client, unless the pointer
        // sits on an opaque suspended window: there's no client to forward to,
        // and an unbound scroll must not pan/zoom the canvas beneath. The
        // swallow lives at the tail, not ahead of the binding lookup, so a
        // bound scroll (an `anywhere` alt+wheel zoom, mod+wheel pan) still
        // fires over a stand-in like over any window. A screen-space window drawn
        // over the stand-in owns the scroll: this test is canvas-space and would
        // see only the stand-in beneath it.
        if !over_layer
            && !self.pointer_over.is_screen_space()
            && matches!(
                self.decoration_under(pos),
                Some((DecoTarget::Suspended(_), _))
            )
        {
            self.reset_scroll_window();
            let frame = AxisFrame::new(Event::time(&event));
            pointer.axis(self, frame);
            pointer.frame(self);
            return;
        }
        let frame = build_client_axis_frame::<I>(&event, source, amounts);
        self.forward_client_axis(frame, amounts);
    }

    /// Note a wheel zoom event at `time` on the active output. One that starts
    /// a run (the first, or the first after a pause) drops the stepped gesture
    /// left from before, so the run's next step starts its own. Event time, so
    /// a backlog of events delivered late still reads as the spin it was.
    fn note_wheel_zoom_event(&mut self, time: u32) {
        self.with_output_state(|os| {
            let continues = os
                .wheel_zoom_msec
                .is_some_and(|last| time.wrapping_sub(last) <= WHEEL_ZOOM_RUN_GAP_MS);
            if !continues {
                os.zoom_step_detent = None;
            }
            os.wheel_zoom_msec = Some(time);
        });
    }

    /// Drop the sliding window. Called wherever a scroll is consumed rather
    /// than delivered: nobody saw those deltas, so they are not this gesture.
    fn reset_scroll_window(&mut self) {
        self.scroll_window.clear();
        self.scroll_window_time = None;
        self.scroll_last_frame = None;
    }

    /// Cap this event's finger amounts at [`SCROLL_CLAMP`] times the speed of
    /// the gesture so far, and hand back what everything downstream must use.
    ///
    /// **Why this exists.** As fingers leave a pad the contact centroid shifts,
    /// and some pads report that as a run of accelerating deltas — measured at
    /// 2-5x the gesture's median on the pad this was written for. A client reads
    /// the run as a fast flick and scrolls on after the gesture ended, and
    /// `drift_pan`'s velocity tracker banks it as canvas momentum, so the cap
    /// sits above the fork between the two. Nothing is delayed, dropped or
    /// re-stamped: holding frames back to cancel them later releases them in
    /// batches, which a client times as an even bigger flick.
    ///
    /// Read-only against the window; recording is
    /// [`Self::record_scroll_sample`], which only the paths that deliver the
    /// scroll call. Non-finger sources and damping off pass through untouched.
    fn damp_axis_amounts<I: InputBackend>(
        &mut self,
        event: &I::PointerAxisEvent,
        source: AxisSource,
    ) -> (Option<f64>, Option<f64>) {
        let raw = (event.amount(Axis::Horizontal), event.amount(Axis::Vertical));
        if source != AxisSource::Finger || !self.config.trackpad.scroll_liftoff_damping {
            self.reset_scroll_window();
            return raw;
        }

        // Motionless fingers produce no events, so a window from before a
        // pause describes a gesture that is already over.
        let time = Event::time(event).millis();
        if self
            .scroll_window_time
            .is_some_and(|t| time.wrapping_sub(t) > SCROLL_IDLE_MS)
        {
            self.reset_scroll_window();
        }

        // An axis with too few samples of its own borrows the other's speed:
        // the centroid shifts in two dimensions, so the sideways half of the
        // burst lands on an axis a vertical gesture never touched.
        let (mean_h, mean_v) = self.scroll_window_mean_abs();
        let mut damped = raw;
        cap_axis(&mut damped.0, mean_h.or(mean_v).map(|m| m * SCROLL_CLAMP));
        cap_axis(&mut damped.1, mean_v.or(mean_h).map(|m| m * SCROLL_CLAMP));
        damped
    }

    /// Record a delivered finger-scroll sample in the sliding window.
    fn record_scroll_sample(&mut self, amounts: (Option<f64>, Option<f64>), time: u32) {
        if self.scroll_window.len() == SCROLL_WINDOW_LEN {
            self.scroll_window.pop_front();
        }
        self.scroll_window.push_back(amounts);
        self.scroll_window_time = Some(time);
    }

    /// Forward a scroll frame to the client, recording `amounts` — the damped
    /// values it was built from — as this gesture's latest sample, and the
    /// frame with the pointer focus it went to as the last delivery. A
    /// finger-lift parts with a delta of its own ahead of the stop; see
    /// [`Self::damp_axis_amounts`] for why.
    fn forward_client_axis(&mut self, frame: AxisFrame, amounts: (Option<f64>, Option<f64>)) {
        let is_finger = frame.source == Some(AxisSource::Finger);
        if !is_finger || !self.config.trackpad.scroll_liftoff_damping {
            self.reset_scroll_window();
            self.send_axis_frame(frame);
            return;
        }

        // A lift stops both axes. A stop on one while the other still moves
        // is the gesture carrying on along the other.
        if frame.stop.0 && frame.stop.1 {
            self.send_parting_delta(frame.time);
            self.reset_scroll_window();
            self.send_axis_frame(frame);
            return;
        }

        self.record_scroll_sample(amounts, frame.time.millis());
        let focus = self.seat.get_pointer().unwrap().current_focus();
        self.scroll_last_frame = Some((frame, focus));
        self.send_axis_frame(frame);
    }

    /// Mean absolute delta per axis, each axis counting only the events that
    /// carried it — counting an untouched axis as zero would dilute it.
    /// `None` below [`SCROLL_WINDOW_MIN`] samples, where the average is still
    /// the opening of the gesture rather than its speed.
    fn scroll_window_mean_abs(&self) -> (Option<f64>, Option<f64>) {
        let mut sum = (0.0, 0.0);
        let mut count = (0usize, 0usize);
        for (h, v) in &self.scroll_window {
            if let Some(h) = h {
                sum.0 += h.abs();
                count.0 += 1;
            }
            if let Some(v) = v {
                sum.1 += v.abs();
                count.1 += 1;
            }
        }
        let mean =
            |sum: f64, count: usize| (count >= SCROLL_WINDOW_MIN).then(|| sum / count as f64);
        (mean(sum.0, count.0), mean(sum.1, count.1))
    }

    /// Send the parting delta a finger-lift gets instead of the pad's own
    /// burst: the window's signed mean scaled by [`SCROLL_FLING`], on the
    /// source and in the direction of the frames before it. Only to the
    /// surface those frames went to: focus is re-picked on every scroll, and a
    /// surface that came under the cursor since never saw the gesture.
    fn send_parting_delta(&mut self, time: InputTime) {
        let Some((template, focus)) = self.scroll_last_frame.clone() else {
            return;
        };
        if self.seat.get_pointer().unwrap().current_focus() != focus {
            return;
        }
        if self.scroll_window.is_empty() {
            return;
        }
        // Per axis over its own samples, like the cap. No minimum, unlike the
        // cap: a short flick is exactly the gesture to report.
        let mut sum = (0.0, 0.0);
        let mut count = (0usize, 0usize);
        for (dh, dv) in &self.scroll_window {
            if let Some(dh) = dh {
                sum.0 += dh;
                count.0 += 1;
            }
            if let Some(dv) = dv {
                sum.1 += dv;
                count.1 += 1;
            }
        }
        let mean = |sum: f64, count: usize| {
            if count == 0 {
                0.0
            } else {
                sum / count as f64 * SCROLL_FLING
            }
        };
        let (h, v) = (mean(sum.0, count.0), mean(sum.1, count.1));
        if h == 0.0 && v == 0.0 {
            return;
        }
        let mut parting = template;
        parting.time = time;
        parting.axis = (h, v);
        parting.v120 = None;
        parting.stop = (false, false);
        self.send_axis_frame(parting);
    }

    fn send_axis_frame(&mut self, frame: AxisFrame) {
        let pointer = self.seat.get_pointer().unwrap();
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    /// Start a PanGrab for click-drag viewport panning.
    fn start_pan_grab(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        serial: Serial,
        from_empty_canvas: bool,
    ) -> bool {
        let Some(output) = self.active_output() else {
            return false;
        };
        let screen_pos = canvas_to_screen(CanvasPos(canvas_pos), self.camera(), self.zoom()).0;
        let grab = PanGrab {
            start_data: GrabStartData {
                focus: None,
                button,
                location: canvas_pos,
            },
            pan: PanGrabState {
                last_screen_pos: screen_pos,
                start_screen_pos: screen_pos,
                from_empty_canvas,
                dragged: false,
                output,
                last_clamped_location: canvas_pos,
            },
        };
        // The grab ignores the warps a flight sends it, so a
        // flight left running would fly on under the hand.
        self.cancel_animations_on(&grab.pan.output);
        pointer.set_grab(self, grab, serial, Focus::Clear);
        // After the install, since a pan grab it replaces clears the flag on
        // its way out.
        self.set_panning(true);
        true
    }

    fn start_navigate_grab(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        serial: Serial,
        action: fn(Direction) -> Action,
    ) -> bool {
        let Some(output) = self.active_output() else {
            return false;
        };
        let screen_pos = canvas_to_screen(CanvasPos(canvas_pos), self.camera(), self.zoom()).0;
        let start_data = GrabStartData {
            focus: None,
            button,
            location: canvas_pos,
        };
        let grab = NavigateGrab::new(start_data, screen_pos, output, action);
        pointer.set_grab(self, grab, serial, Focus::Clear);
        true
    }

    /// Start an AdaptivePanGrab for click-drag viewport panning with adaptive behavior.
    fn start_adaptive_pan_grab(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<DriftWm>,
        canvas_pos: Point<f64, smithay::utils::Logical>,
        button: u32,
        serial: Serial,
        from_empty_canvas: bool,
        action: AdaptivePanAction,
    ) -> bool {
        let Some(output) = self.active_output() else {
            return false;
        };
        let screen_pos = canvas_to_screen(CanvasPos(canvas_pos), self.camera(), self.zoom()).0;
        let grab = AdaptivePanGrab {
            start_data: GrabStartData {
                focus: None,
                button,
                location: canvas_pos,
            },
            pan: PanGrabState {
                last_screen_pos: screen_pos,
                start_screen_pos: screen_pos,
                from_empty_canvas,
                dragged: false,
                output,
                last_clamped_location: canvas_pos,
            },
            start_time: std::time::Instant::now(),
            cumulative: Point::from((0.0, 0.0)),
            action,
        };
        // The grab ignores the warps a flight sends it, so a
        // flight left running would fly on under the hand.
        self.cancel_animations_on(&grab.pan.output);
        pointer.set_grab(self, grab, serial, Focus::Clear);
        // After the install, since a pan grab it replaces clears the flag on
        // its way out.
        self.set_panning(true);
        true
    }

    /// What a middle press at the pointer would close: the pick target under
    /// it in pick mode, unless a grab, a fullscreen window, a layer or a pin
    /// takes the press before the pick does. Reads `pointer_over` as the last
    /// pick left it.
    fn middle_click_pick_target(&self) -> Option<PickTarget> {
        let pointer = self.seat.get_pointer().unwrap();
        if !self.pick_mode()
            || pointer.is_grabbed()
            || self.is_fullscreen()
            || self.pointer_over.is_screen_space()
        {
            return None;
        }
        self.pick_target_under(pointer.current_location())
            .map(|(target, _)| target)
    }

    /// Give up waiting on a buffered three-finger tap. A tap that landed on a
    /// pick target closes that target if it is still what a press would
    /// close, and is dropped otherwise, never pasted; any other tap is pasted.
    /// `swipe_follows`: a swipe began instead of the timer running out, so
    /// the tap was most likely its hesitant start and closes nothing.
    pub fn flush_middle_click(&mut self, pending: PendingMiddleClick, swipe_follows: bool) {
        let PendingMiddleClick {
            press_time,
            release_time,
            pick,
            ..
        } = pending;
        if let Some(target) = pick {
            let unchanged = !swipe_follows && {
                self.refresh_pointer_focus();
                self.middle_click_pick_target() == Some(target)
            };
            if !unchanged {
                if release_time.is_none() {
                    // No client saw the press, so the release still to come
                    // must not reach one either.
                    self.unsent_buttons.insert(config::BTN_MIDDLE);
                }
                return;
            }
            // Not marked as a gesture device's, so the press is not buffered
            // again.
            let origin = PressOrigin {
                gesture_device: false,
                forward_serial: None,
            };
            self.pointer_button(
                config::BTN_MIDDLE,
                ButtonState::Pressed,
                press_time,
                origin,
                ReleaseSuppression::default(),
            );
            if let Some(time) = release_time {
                // The release's own `track_held_button` ran when it was
                // buffered, before the press above could swallow it.
                let suppression = ReleaseSuppression {
                    swallowed: self.swallowed_buttons.remove(&config::BTN_MIDDLE),
                    ..Default::default()
                };
                self.pointer_button(
                    config::BTN_MIDDLE,
                    ButtonState::Released,
                    time,
                    origin,
                    suppression,
                );
            }
            return;
        }
        let pointer = self.seat.get_pointer().unwrap();
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        pointer.button(
            self,
            &smithay::input::pointer::ButtonEvent {
                button: driftwm::config::BTN_MIDDLE,
                state: smithay::backend::input::ButtonState::Pressed,
                serial,
                time: press_time,
            },
        );
        pointer.frame(self);
        if let Some(rt) = release_time {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            pointer.button(
                self,
                &smithay::input::pointer::ButtonEvent {
                    button: driftwm::config::BTN_MIDDLE,
                    state: smithay::backend::input::ButtonState::Released,
                    serial,
                    time: rt,
                },
            );
            pointer.frame(self);
        }
    }

    /// Called by the calloop timer when no swipe followed the 3-finger tap.
    pub fn flush_pending_middle_click(&mut self) {
        let Some(pending) = self.pending_middle_click.take() else {
            return;
        };
        self.flush_middle_click(pending, false);
    }
}

/// Why a release goes nowhere, as `track_held_button` drained it.
#[derive(Clone, Copy, Default)]
pub(super) struct ReleaseSuppression {
    /// The press was swallowed, so no client saw it; only a grab the press
    /// started takes the release.
    swallowed: bool,
    /// The press was held back and dropped, so it never reached smithay.
    unsent: bool,
}

/// Whether a bare press over a pick target or a stand-in goes on to the main
/// dispatch rather than being swallowed there: a viewport drag on any button
/// but left, so panning still works while zoomed out. Left keeps its pick
/// and chrome meaning, and a bare move or resize binding stays unapplied.
fn viewport_drag_passes_through(binding: Option<&MouseAction>, button: u32) -> bool {
    button != config::BTN_LEFT
        && matches!(
            binding,
            Some(
                MouseAction::PanViewport
                    | MouseAction::CenterNearest
                    | MouseAction::FocusNearest
                    | MouseAction::AdaptivePan(_)
            )
        )
}

/// Determine resize edges from pointer position within a 3×3 grid on the window.
/// Corners → diagonal resize, edge strips → cardinal resize, center → BottomRight fallback.
pub(super) fn edges_from_position(
    pos: Point<f64, smithay::utils::Logical>,
    window_loc: Point<f64, smithay::utils::Logical>,
    window_size: smithay::utils::Size<i32, smithay::utils::Logical>,
) -> xdg_toplevel::ResizeEdge {
    let rel_x = pos.x - window_loc.x;
    let rel_y = pos.y - window_loc.y;
    let w = window_size.w as f64;
    let h = window_size.h as f64;
    let in_left = rel_x < w / 3.0;
    let in_right = rel_x > w * 2.0 / 3.0;
    let in_top = rel_y < h / 3.0;
    let in_bottom = rel_y > h * 2.0 / 3.0;
    match (in_left, in_right, in_top, in_bottom) {
        (true, _, true, _) => xdg_toplevel::ResizeEdge::TopLeft,
        (_, true, true, _) => xdg_toplevel::ResizeEdge::TopRight,
        (true, _, _, true) => xdg_toplevel::ResizeEdge::BottomLeft,
        (_, true, _, true) => xdg_toplevel::ResizeEdge::BottomRight,
        (true, _, _, _) => xdg_toplevel::ResizeEdge::Left,
        (_, true, _, _) => xdg_toplevel::ResizeEdge::Right,
        (_, _, true, _) => xdg_toplevel::ResizeEdge::Top,
        (_, _, _, true) => xdg_toplevel::ResizeEdge::Bottom,
        _ => xdg_toplevel::ResizeEdge::BottomRight,
    }
}

/// Cap on a finger delta, as a multiple of the sliding average of the deltas
/// before it. The burst runs 2-5x the gesture's median, a deliberate flick
/// ramps up far more gently, and the average is itself built from capped
/// deltas — so the useful range is narrow and just above 1.
const SCROLL_CLAMP: f64 = 1.1;

/// The parting delta at a finger-lift, as a fraction of that average.
const SCROLL_FLING: f64 = 0.3;

/// How many deltas the sliding average spans — at the ~4 ms a pad reports in,
/// the last ~30 ms of the gesture.
const SCROLL_WINDOW_LEN: usize = 8;

/// Samples an axis needs before it caps anything.
const SCROLL_WINDOW_MIN: usize = 3;

/// How much silence ends a gesture, in event-time milliseconds. The same delay
/// the canvas takes as the fingers having stopped, so the two halves agree.
const SCROLL_IDLE_MS: u32 =
    crate::state::viewport_animation::MOMENTUM_LAUNCH_DELAY.as_millis() as u32;

/// The pause, in event-time milliseconds, that ends a wheel zoom run: the
/// next event is a new gesture, free to zoom past native zoom.
const WHEEL_ZOOM_RUN_GAP_MS: u32 = 250;

/// Cap `value` at `limit`, in whichever direction it points. `None` is an axis
/// with no measured speed yet and `Some(0.0)` a measured standstill; neither
/// caps anything, since a cap of zero would stop the scroll dead.
fn cap_axis(value: &mut Option<f64>, limit: Option<f64>) {
    let (Some(v), Some(limit)) = (value.as_mut(), limit) else {
        return;
    };
    if limit > 0.0 && v.abs() > limit {
        *v = v.signum() * limit;
    }
}

/// Build an `AxisFrame` that faithfully forwards a scroll event to a client,
/// including `axis_stop` when the user lifts fingers from the trackpad.
///
/// libinput finger-lift semantics: `amount(axis) == Some(0.0)` means the
/// gesture ended for this axis (send `axis_stop`). `amount(axis) == None`
/// means the axis wasn't part of this event at all (send nothing).
fn build_client_axis_frame<I: InputBackend>(
    event: &I::PointerAxisEvent,
    source: AxisSource,
    amounts: (Option<f64>, Option<f64>),
) -> AxisFrame {
    let mut frame = AxisFrame::new(Event::time(event)).source(source);
    let is_finger = source == AxisSource::Finger;
    // Finger-lift: no axis carries non-zero data. Covers both Some(0.0)
    // (newer libinput) and None-for-all-axes (older libinput). Read from
    // `amounts` so the frame has one source for its values.
    let is_stop =
        is_finger && !amounts.0.is_some_and(|a| a != 0.0) && !amounts.1.is_some_and(|a| a != 0.0);
    for axis in [Axis::Horizontal, Axis::Vertical] {
        let amount = match axis {
            Axis::Horizontal => amounts.0,
            _ => amounts.1,
        };
        if let Some(amount) = amount {
            if amount != 0.0 {
                frame = frame
                    .value(axis, amount)
                    .relative_direction(axis, event.relative_direction(axis));
            } else if is_finger {
                frame = frame.stop(axis);
            }
        } else if is_stop {
            // Axis absent from a finger-lift event — still send stop
            frame = frame.stop(axis);
        }
        if let Some(v120) = event.amount_v120(axis) {
            frame = frame.v120(axis, v120 as i32);
        }
    }
    frame
}

/// Map resize edge to the appropriate directional cursor icon.
pub(super) fn resize_cursor(edges: xdg_toplevel::ResizeEdge) -> CursorIcon {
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
