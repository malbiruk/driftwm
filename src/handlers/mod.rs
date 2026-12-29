pub mod background_effect;
pub mod compositor;
pub mod layer_shell;
pub mod xdg_shell;

use crate::decorations::DecorationKey;
use crate::state::{DriftWm, FocusIntent, FocusTarget};
use crate::surface_tree::focus_belongs_to_toplevel;
use driftwm::window_ext::WindowExt;
use smithay::wayland::seat::WaylandFocus;
use smithay::{
    backend::input::InputTime,
    backend::renderer::{ImportDma, multigpu::ApiDevice},
    input::{
        Seat, SeatHandler, SeatState,
        dnd::{self, DnDGrab},
        keyboard,
        pointer::{CursorIcon, CursorImageStatus, Focus, PointerHandle},
        tablet::TabletSeatHandler,
    },
    reexports::input::DeviceCapability as LibinputCapability,
    reexports::wayland_server::{
        Resource,
        protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    },
    utils::Serial,
    utils::{Logical, Point},
    wayland::{
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        drm_syncobj::{DrmSyncobjHandler, DrmSyncobjState},
        fractional_scale::FractionalScaleHandler,
        idle_inhibit::IdleInhibitHandler,
        input_method::{InputMethodHandler, PopupSurface},
        keyboard_shortcuts_inhibit::{KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitor},
        output::OutputHandler,
        pointer_constraints::PointerConstraintsHandler,
        security_context::{
            SecurityContext, SecurityContextHandler, SecurityContextListenerSource,
        },
        selection::{
            SelectionHandler,
            data_device::{
                DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler, set_data_device_focus,
            },
            ext_data_control::{
                DataControlHandler as ExtDataControlHandler,
                DataControlState as ExtDataControlState,
            },
            primary_selection::{
                PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
            },
            wlr_data_control::{DataControlHandler, DataControlState},
        },
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
    },
};

smithay::delegate_dispatch2!(DriftWm);

impl SeatHandler for DriftWm {
    type KeyboardFocus = FocusTarget;
    type PointerFocus = FocusTarget;
    type TouchFocus = FocusTarget;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        // During a compositor grab (pan, resize) or decoration hover,
        // we control the cursor. Ignore client updates.
        if self.cursor.grab_cursor || self.cursor.decoration_cursor {
            return;
        }
        // During exec loading (after grace period), replace default cursor with
        // Wait but let client surface cursors through (they take priority).
        if self.cursor.exec_cursor_deadline.is_some()
            && self
                .cursor
                .exec_cursor_show_at
                .is_none_or(|t| std::time::Instant::now() >= t)
            && matches!(&image, CursorImageStatus::Named(icon) if *icon == CursorIcon::Default)
        {
            self.cursor.cursor_status = CursorImageStatus::Named(CursorIcon::Wait);
        } else {
            self.show_client_image(image);
        }
        // A wp_cursor_shape change (set_shape) commits no buffer, so nothing
        // else marks the scene dirty; without this the new cursor isn't
        // composited until the next unrelated damage. Surface cursors dodge
        // this via their own buffer commit.
        self.mark_all_dirty();
    }

    fn led_state_changed(&mut self, _seat: &Seat<Self>, led_state: keyboard::LedState) {
        for device in self
            .input_devices
            .iter_mut()
            .filter(|d| d.has_capability(LibinputCapability::Keyboard))
        {
            device.led_update(led_state.into());
        }
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&Self::KeyboardFocus>) {
        let dh = &self.display_handle;
        let client = focused.and_then(|f| dh.get_client(f.0.id()).ok());
        set_data_device_focus(dh, seat, client.clone());
        set_primary_focus(dh, seat, client);

        if let Some(focus) = focused {
            // A non-cycle focus change during a session (a click, a newly mapped
            // window, an IPC focus, …) ends it first — committing the stale
            // selection — then the newly focused window promotes normally on top.
            // A cycle step's own navigate is exempt so it keeps the history frozen.
            if self.stage.cycle_state().is_some() && !self.cycle_navigating {
                self.end_cycle();
            }
            // Skip during Alt-Tab cycling — history is frozen until the session ends.
            if self.stage.cycle_state().is_none() {
                self.update_focus_history(&focus.0);
            }
        }

        // Track the last window that actually held focus so the recompute can
        // restore it after a layer surface (launcher) or lock screen goes away.
        // Layer / lock surfaces aren't windows, so they never overwrite it.
        if let Some(focus) = focused
            && self.window_for_surface(&focus.0).is_some()
        {
            self.set_focus_intent(Some(FocusIntent::Surface(focus.clone())));
        }
    }
}

impl SelectionHandler for DriftWm {
    type SelectionUserData = ();
}

impl DataDeviceHandler for DriftWm {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.data_device_state
    }
}

impl WaylandDndGrabHandler for DriftWm {
    fn dnd_requested<S: dnd::Source>(
        &mut self,
        source: S,
        icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        type_: dnd::GrabType,
    ) {
        let origin;
        let touch_slot = match type_ {
            dnd::GrabType::Pointer => {
                let pointer = seat.get_pointer().unwrap();
                let start_data = pointer.grab_start_data().unwrap();
                origin = start_data.focus.as_ref().map(|(focus, _)| focus.0.clone());
                let grab = DnDGrab::new_pointer(&self.display_handle, start_data, source, seat);
                pointer.set_grab(self, grab, serial, Focus::Keep);
                None
            }
            dnd::GrabType::Touch => {
                let touch = seat.get_touch().unwrap();
                let start_data = touch.grab_start_data().unwrap();
                origin = start_data.focus.as_ref().map(|(focus, _)| focus.0.clone());
                let slot = start_data.slot;
                // smithay admits a touch drag on the serial alone, but a touch
                // grab keeps its serial after its finger is gone, its slot
                // reused or its sequence claimed by a gesture. So the grab's
                // own start finger must be the one finger down, and that
                // finger's down must have reached a client under this serial.
                // The serial alone does not name the finger: an xdg move takes
                // whatever serial its client cites but keeps the start finger
                // of the grab it replaces. A locked session passes both but
                // must not look for drop targets.
                if self.session_lock.is_locked()
                    || self.touch_state.only_seat_slot() != Some(slot)
                    || self.touch_state.down_serial(slot) != Some(serial)
                {
                    source.cancel();
                    return;
                }
                let grab = DnDGrab::new_touch(&self.display_handle, start_data, source, seat);
                touch.set_grab(self, grab, serial);
                Some(slot)
            }
        };
        let hidden = self.drag_hidden(origin.as_ref());
        // set_grab tears down any grab already in place, and a DnD grab going
        // down that way reports cancelled() — which clears dnd_icon. Publish
        // the new icon after that, or a restarted drag drops its own icon.
        self.dnd_icon = icon.map(|surface| crate::state::DndIcon {
            surface,
            offset: (0, 0).into(),
            hidden,
            touch_slot,
        });
    }
}
impl dnd::DndGrabHandler for DriftWm {
    fn dropped(
        &mut self,
        _target: Option<dnd::DndTarget<'_, Self>>,
        _validated: bool,
        seat: Seat<Self>,
        _location: Point<f64, Logical>,
    ) {
        self.drag_ended(&seat);
    }

    fn cancelled(&mut self, seat: Seat<Self>, _location: Point<f64, Logical>) {
        self.drag_ended(&seat);
    }
}

impl DriftWm {
    fn drag_ended(&mut self, seat: &Seat<Self>) {
        self.dnd_icon = None;
        // What the source set for the drag stays until a surface is entered. The
        // image of a pen's tool belongs to the window under it.
        let tool_has_window = self
            .last_pointer_under
            .as_ref()
            .is_some_and(|(under, _)| self.pen_mutes(under));
        if !tool_has_window && seat.get_pointer().unwrap().current_focus().is_none() {
            self.cursor_image(seat, CursorImageStatus::default_named());
        }
    }
}

impl OutputHandler for DriftWm {
    fn output_bound(&mut self, output: smithay::output::Output, wl_output: WlOutput) {
        // A retired global can still be bound for a few seconds.
        if self.output_is_live(&output) {
            driftwm::protocols::foreign_toplevel::send_output_enter(
                &mut self.foreign_toplevel_state,
                &wl_output,
            );
        }
    }
}

impl TabletSeatHandler for DriftWm {
    type ToolFocus = FocusTarget;

    fn tablet_tool_image(
        &mut self,
        _tool: &smithay::backend::input::TabletToolDescriptor,
        image: CursorImageStatus,
    ) {
        // The locked dispatch forwards no tablet event, so no tool can reach
        // a lock surface: any image set while locked comes from a client behind
        // the lock, and the lock frame would draw it over the lock screen.
        if self.session_lock.is_locked() {
            return;
        }
        self.show_client_image(image);
    }
}

impl DrmSyncobjHandler for DriftWm {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.syncobj_state.as_mut()
    }
}

impl DmabufHandler for DriftWm {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: smithay::backend::allocator::dmabuf::Dmabuf,
        notifier: ImportNotifier,
    ) {
        let Some(backend) = self.backend.as_mut() else {
            notifier.failed();
            return;
        };
        let Some(Ok(software)) =
            backend.with_renderer(|r| r.import_dmabuf(&dmabuf, None).map(|_| r.is_software()))
        else {
            notifier.failed();
            return;
        };
        // At render time smithay imports a client buffer on the device its node
        // names: with no node it passes over a software renderer, and a node no
        // device has fails the import. Either way the window would never show.
        if let crate::backend::Backend::Udev(udev) = backend {
            let adopt = match dmabuf.node() {
                None => software,
                Some(node) => udev
                    .gpu_manager
                    .devices()
                    .is_ok_and(|mut devices| devices.all(|d| *d.node() != node)),
            };
            if adopt {
                dmabuf.set_node(udev.primary_render_node);
            }
        }
        let _ = notifier.successful::<DriftWm>();
    }
}

impl FractionalScaleHandler for DriftWm {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let scale = self
            .active_output()
            .map(|o| o.current_scale().fractional_scale())
            .unwrap_or(1.0);
        smithay::wayland::compositor::with_states(&surface, |data| {
            smithay::wayland::fractional_scale::with_fractional_scale(data, |fractional| {
                // smithay already sent a stored scale to the new object; the
                // active output's guess would only flicker over the right one.
                if fractional.preferred_scale().is_none() {
                    fractional.set_preferred_scale(scale);
                }
            });
        });
    }
}

/// How long a client-minted activation token stays valid. A relaunch token
/// keeps its own deadline instead.
const ACTIVATION_TOKEN_TTL: std::time::Duration = std::time::Duration::from_secs(10);
/// Most client-minted activation tokens held at once; the oldest go first.
const MAX_ACTIVATION_TOKENS: usize = 256;

fn is_relaunch_token(data: &XdgActivationTokenData) -> bool {
    data.user_data
        .get::<crate::state::RelaunchMarker>()
        .is_some()
}

fn activation_token_expired(data: &XdgActivationTokenData) -> bool {
    !is_relaunch_token(data) && data.timestamp.elapsed() >= ACTIVATION_TOKEN_TTL
}

/// Drop expired client tokens, then the oldest past the cap. Leaves room for
/// the token being created, which smithay inserts after `token_created`.
fn prune_activation_tokens(state: &mut XdgActivationState) {
    state.retain_tokens(|_, data| !activation_token_expired(data));
    let mut held: Vec<(XdgActivationToken, std::time::Instant)> = state
        .tokens()
        .filter(|(_, data)| !is_relaunch_token(data))
        .map(|(token, data)| (token.clone(), data.timestamp))
        .collect();
    if held.len() < MAX_ACTIVATION_TOKENS {
        return;
    }
    held.sort_unstable_by_key(|(_, minted)| *minted);
    for (token, _) in &held[..=held.len() - MAX_ACTIVATION_TOKENS] {
        state.remove_token(token);
    }
}

impl DriftWm {
    fn hide_launch_cursor(&mut self) {
        // Wait is the launch cursor's shape. Any other status belongs to a
        // client, a grab or a decoration hover.
        if self.cursor.cursor_status == CursorImageStatus::Named(CursorIcon::Wait) {
            self.cursor.cursor_status = CursorImageStatus::default_named();
            self.mark_all_dirty();
        }
    }
}

impl XdgActivationHandler for DriftWm {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        prune_activation_tokens(&mut self.xdg_activation_state);
        if data.serial.is_some() {
            let now = std::time::Instant::now();
            self.cursor.exec_cursor_show_at = Some(now + std::time::Duration::from_millis(150));
            self.cursor.exec_cursor_deadline = Some(now + std::time::Duration::from_secs(5));
        }
        true
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        let self_activation = token_data.surface.as_ref().is_some_and(|req_surface| {
            let req_client = self.display_handle.get_client(req_surface.id()).ok();
            let act_client = self.display_handle.get_client(surface.id()).ok();
            req_client.is_some() && req_client == act_client
        });

        // Same client activating itself (e.g. Telegram switching chats) — cancel loading cursor
        if self_activation {
            self.cursor.exec_cursor_show_at = None;
            self.cursor.exec_cursor_deadline = None;
        }

        // A compositor-minted relaunch token adopts its target suspended window
        // instead of following the normal activation path. Honored before the
        // serial gate (our tokens carry no serial) and before the zero-size
        // early return (a pre-first-commit adopt is stashed for the placement
        // arm). A stale marker (target dismissed/expired) falls through to the
        // normal path.
        if let Some(sid) = token_data
            .user_data
            .get::<crate::state::RelaunchMarker>()
            .map(|m| m.0)
            && self.relaunch_target_live(sid)
        {
            let window = self.window_for_surface(&surface);
            let root = window
                .as_ref()
                .and_then(|w| w.wl_surface().map(|s| s.into_owned()))
                .unwrap_or_else(|| surface.clone());
            if let Some(pending) = self.map_pending.get_mut(&root) {
                // Not yet placed: the first-commit placement arm adopts it.
                pending.adoption = Some(sid);
                return;
            }
            // Already placed. Any window presenting our token is the app's own
            // answer to this relaunch: the token traveled from the spawn through
            // the child env into the app, so a single-instance app forwarding it
            // to its running window is fulfilling the press, not being hijacked.
            // The press expressed placement intent at the stand-in's slot, so
            // adopt the window into it.
            if let Some(window) = window {
                self.resolve_placed_adopt(
                    &window,
                    &root,
                    sid,
                    crate::state::AdoptOrigin::Activation,
                );
                return;
            }
        }

        // smithay never expires a token itself.
        if activation_token_expired(&token_data) {
            self.xdg_activation_state.remove_token(&token);
            return;
        }

        // Only honor tokens created from user input (has a serial).
        // Tokens without a serial are spontaneous attention requests from
        // background apps — ignore those to prevent focus stealing.
        if token_data.serial.is_none() {
            return;
        }
        let window = self.window_for_surface(&surface);
        if let Some(window) = window {
            // Skip windows that haven't rendered yet — navigate_to_window on a
            // zero-sized window sets a fractional camera that breaks cascade.
            if window.geometry().size.w == 0 || window.geometry().size.h == 0 {
                return;
            }
            // Chromium mints its activation token from the enter serial it was
            // just handed, so under focus-follows-mouse a mere hover could
            // self-activate and pan the camera onto a clipped window. Tokens
            // from another client (e.g. a notification daemon) still navigate.
            if self_activation && self.window_already_active(&window) {
                return;
            }
            // The token answered a click on an already-open window: nothing is starting.
            if self.cursor.exec_cursor_deadline.take().is_some() {
                self.cursor.exec_cursor_show_at = None;
                self.hide_launch_cursor();
            }
            // By the client that made the token, not by the surface it names:
            // some apps name none.
            let own_request = token_data.client_id.is_some()
                && token_data.client_id == surface.client().map(|client| client.id());
            if own_request
                && driftwm::config::applied_rule(&surface)
                    .is_some_and(|rule| rule.focus_on_request == Some(false))
            {
                tracing::debug!(
                    "{:?} asked for the focus for its own window, which a window rule refuses: not followed",
                    window.app_id_or_class()
                );
                // A token that names a surface has lost its deadline above, so
                // nothing else would take a shown one away.
                self.hide_launch_cursor();
                self.xdg_activation_state.remove_token(&token);
                return;
            }
            if own_request && crate::state::just_arrived(&window) {
                tracing::debug!(
                    "{:?} asked for the focus for its own window, which has just arrived: not followed",
                    window.app_id_or_class()
                );
                return;
            }
            self.activate_window_output_local(&window);
            self.xdg_activation_state.remove_token(&token);
        }
    }
}

impl PrimarySelectionHandler for DriftWm {
    fn primary_selection_state(&mut self) -> &mut PrimarySelectionState {
        &mut self.primary_selection_state
    }
}

impl DataControlHandler for DriftWm {
    fn data_control_state(&mut self) -> &mut DataControlState {
        &mut self.data_control_state
    }
}

impl ExtDataControlHandler for DriftWm {
    fn data_control_state(&mut self) -> &mut ExtDataControlState {
        &mut self.ext_data_control_state
    }
}

impl PointerConstraintsHandler for DriftWm {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        // Constraints arm against pointer focus, so a re-created oneshot
        // constraint needs it current — but only when it is actually stale. The
        // refresh dispatches an absolute motion, and the client already holding
        // focus never moved: its cursor is frozen and it moved that itself with
        // a position hint, so the motion reads as a jump it never made.
        //
        // Stale covers the cursor having left the surface, not just focus
        // pointing elsewhere: a pan warps the cursor off the window and drops
        // the constraint before the pull re-seats focus, and a constraint created
        // inside that gap would otherwise arm on a window the cursor is no
        // longer over — freezing it there with no path back.
        let already_focused = pointer.current_focus().is_some_and(|f| {
            if f.0 == *surface {
                return true;
            }
            let mut curr = f.0.clone();
            while let Some(parent) = smithay::wayland::compositor::get_parent(&curr) {
                if parent == *surface {
                    return true;
                }
                curr = parent;
            }
            false
        });
        if !already_focused || !self.cursor_over_surface(surface) {
            self.refresh_pointer_focus();
        }
        self.maybe_activate_pointer_constraint();
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        // Focus, not just the active flag: a lock held over a subsurface stays
        // active until the next pull sees the cursor gone from its window, and
        // its hints must not drag back a cursor it no longer holds.
        let is_active = crate::input::constraint::find_constraint(surface, pointer)
            .is_some_and(|(_, s)| s.active);
        if !is_active || !self.focus_within_constraint(surface) {
            return;
        }

        // The pointer's internal canvas location must track the game's expected
        // cursor position; otherwise, when the client briefly destroys and
        // recreates its lock (Wine/Proton does this constantly), motion events
        // delivered during the gap reach the surface with stale surface-local
        // coordinates and the game snaps the camera back.
        if let Some(origin) = crate::input::window_origin_for_surface(self, surface) {
            pointer.set_location(origin + location);
        }
    }
}

impl KeyboardShortcutsInhibitHandler for DriftWm {
    fn keyboard_shortcuts_inhibit_state(
        &mut self,
    ) -> &mut smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState {
        &mut self.keyboard_shortcuts_inhibit_state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        // Smithay 0.7 has no per-client filter for this protocol, and the
        // inhibitor is already registered before this callback fires. Refusing
        // means leaving it inactive — the client gets a dead inhibitor resource
        // and shortcuts continue to flow to the compositor.
        let allowed = inhibitor
            .wl_surface()
            .client()
            .as_ref()
            .map(crate::state::client_is_unrestricted)
            .unwrap_or(true);
        if allowed {
            inhibitor.activate();
        }
    }

    fn inhibitor_destroyed(&mut self, _inhibitor: KeyboardShortcutsInhibitor) {}
}

impl SecurityContextHandler for DriftWm {
    fn context_created(&mut self, source: SecurityContextListenerSource, context: SecurityContext) {
        let result = self
            .loop_handle
            .insert_source(source, move |client, _, state| {
                tracing::debug!("inserting restricted client from security context: {context:?}");
                let data = std::sync::Arc::new(crate::state::ClientState {
                    compositor_state: Default::default(),
                    is_restricted: true,
                    is_x_bridge: false,
                });
                if let Err(err) = state.display_handle.insert_client(client, data) {
                    tracing::warn!("failed to insert restricted client: {err}");
                }
            });
        if let Err(err) = result {
            tracing::warn!("failed to register security context listener: {err}");
        }
    }
}

// Replaces smithay's virtual-keyboard delegate so OSK key presses run through
// compositor bindings first (see `protocols::virtual_keyboard`).
impl driftwm::protocols::virtual_keyboard::VirtualKeyboardBindingHandler for DriftWm {
    fn virtual_keyboard_bindings(
        &mut self,
    ) -> &mut driftwm::protocols::virtual_keyboard::VirtualKeyboardBindings {
        &mut self.virtual_kb_bindings
    }

    fn virtual_key_binding(
        &mut self,
        modifiers: &keyboard::ModifiersState,
        sym: keyboard::Keysym,
    ) -> bool {
        // While locked, the lock surface owns all input (an OSK may well be
        // typing the password); bindings stay off, everything forwards.
        if self.session_lock.is_locked() {
            return false;
        }
        // Respect the focused window's pass_keys rule, as the physical path
        // does: a combo the window claims forwards even when bound. Skipped
        // when a suspended window holds the gated focus — no client to claim.
        if self.gated_suspended_focus().is_none() {
            let pass_keys = self
                .focused_window()
                .and_then(|w| self.live_rule_for(&w))
                .map(|r| r.pass_keys);
            if pass_keys.is_some_and(|pk| pk.allows_raw(modifiers, sym)) {
                return false;
            }
        }
        let Some(action) = self.config.lookup(modifiers, sym) else {
            return false;
        };
        let action = action.clone();
        self.execute_action(&action);
        true
    }
}

impl InputMethodHandler for DriftWm {
    fn new_popup(&mut self, surface: PopupSurface) {
        if let Err(err) = self
            .popups
            .track_popup(smithay::desktop::PopupKind::from(surface))
        {
            tracing::warn!("Failed to track input-method popup: {err}");
        }
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        if let Some(parent) = surface.get_parent().map(|parent| parent.surface.clone()) {
            let _ = smithay::desktop::PopupManager::dismiss_popup(
                &parent,
                &smithay::desktop::PopupKind::from(surface),
            );
        }
    }

    fn popup_repositioned(&mut self, _surface: PopupSurface) {}

    fn parent_geometry(&self, parent: &WlSurface) -> smithay::utils::Rectangle<i32, Logical> {
        self.stage
            .windows()
            .find_map(|window| {
                (window.wl_surface().as_deref() == Some(parent)).then(|| window.geometry())
            })
            .unwrap_or_default()
    }
}

impl smithay::wayland::text_input::TextInputActivation for DriftWm {}

impl IdleInhibitHandler for DriftWm {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle_inhibiting_surfaces.insert(surface);
    }
    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_inhibiting_surfaces.remove(&surface);
    }
}

impl DriftWm {
    /// Drop dead inhibitors and tell idle-notifier whether any *visible*
    /// inhibitor surface is scanning out. Hidden inhibitors don't count —
    /// otherwise a backgrounded browser tab would keep the screen awake.
    pub fn refresh_idle_inhibit(&mut self) {
        use smithay::desktop::utils::surface_primary_scanout_output;
        use smithay::wayland::compositor::with_states;

        self.idle_inhibiting_surfaces.retain(|s| s.is_alive());

        let is_inhibited = self.idle_inhibiting_surfaces.iter().any(|surface| {
            with_states(surface, |states| {
                surface_primary_scanout_output(surface, states).is_some()
            })
        });
        self.idle_notifier_state.set_is_inhibited(is_inhibited);
    }
}

use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};

impl IdleNotifierHandler for DriftWm {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle_notifier_state
    }
}

use smithay::wayland::xdg_foreign::{XdgForeignHandler, XdgForeignState};

impl XdgForeignHandler for DriftWm {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.xdg_foreign_state
    }
}

use smithay::wayland::shell::xdg::dialog::XdgDialogHandler;

impl XdgDialogHandler for DriftWm {
    fn dialog_hint_changed(
        &mut self,
        toplevel: ToplevelSurface,
        hint: smithay::wayland::shell::xdg::dialog::ToplevelDialogHint,
    ) {
        if hint != smithay::wayland::shell::xdg::dialog::ToplevelDialogHint::Modal {
            return;
        }
        // Any app can flag a window modal at any time, so the hint only moves
        // the keyboard off a parent whose app already holds it; otherwise the
        // dialog is reached by focusing its parent.
        let Some(parent_surface) = toplevel.parent() else {
            return;
        };
        let (Some(parent), Some(parent_client)) = (
            self.window_for_surface(&parent_surface),
            parent_surface.client(),
        ) else {
            return;
        };
        let keyboard_on_parent_app = self
            .seat
            .get_keyboard()
            .unwrap()
            .current_focus()
            .is_some_and(|focus| focus.0.client().as_ref() == Some(&parent_client));
        // Another window of the same app holding the keyboard is not the parent
        // being worked in; a map-time focus is refused to a plain dialog there too.
        let intent_on_parent = self
            .window_focus_surface()
            .is_some_and(|t| focus_belongs_to_toplevel(&t.0, &parent_surface));
        if !keyboard_on_parent_app || !intent_on_parent {
            return;
        }
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        // Redirects to the topmost modal child, this dialog included.
        self.raise_and_focus(&parent, serial);
    }
}

use smithay::wayland::shell::xdg::ToplevelSurface;
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;

use driftwm::window_ext::{decoration_mode_to_kde, decoration_mode_to_wire};

impl XdgDecorationHandler for DriftWm {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        // Advertise the global default mode. Per-window rules override this in the
        // commit handler once app_id is known.
        let mode = decoration_mode_to_wire(&self.config.decorations.default_mode);
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(mode);
        });
        // Pre-initial-configure: state is folded into the upcoming initial configure.
        // Sending one now would race the initial configure — SDL2/SCTK desync on this.
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }

    fn request_mode(
        &mut self,
        toplevel: ToplevelSurface,
        mode: smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode,
    ) {
        use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;

        // Always honor the client's wire-mode request
        // (SDL2 has a bug where overriding leaves windows hidden).
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(mode);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }

        // Decide whether this client gets a driftwm title bar:
        //   - Explicit rule decoration → only `Server` gets a bar.
        //   - No explicit rule → defer to default_mode, but fall back to
        //     creating a bar when default is `Client` and the client itself
        //     asked for SSD (Alacritty / no-CSD apps need *some* chrome).
        let wl_surface = toplevel.wl_surface().clone();
        let applied = driftwm::config::applied_rule(&wl_surface);
        let rule_explicit = applied
            .as_ref()
            .and_then(|a| a.decoration.as_ref())
            .cloned();
        let create_titlebar = match rule_explicit {
            Some(driftwm::config::DecorationMode::Server) => true,
            Some(_) => false,
            None => matches!(
                (&mode, &self.config.decorations.default_mode),
                (Mode::ServerSide, driftwm::config::DecorationMode::Client)
                    | (_, driftwm::config::DecorationMode::Server)
            ),
        };

        if create_titlebar {
            self.pending_ssd.insert(wl_surface.id());
            let window = self.window_for_surface(&wl_surface);
            if let Some(window) = window {
                let geo = window.geometry();
                if geo.size.w > 0
                    && !self
                        .decorations
                        .contains_key(&DecorationKey::Surface(wl_surface.id()))
                {
                    let deco = crate::decorations::WindowDecoration::new(
                        geo.size.w,
                        true,
                        &self.config.decorations,
                    );
                    self.decorations
                        .insert(DecorationKey::Surface(wl_surface.id()), deco);
                }
            }
        } else if mode == Mode::ClientSide {
            // Client switching back to CSD: drop any stale SSD chrome.
            self.pending_ssd.remove(&wl_surface.id());
            self.decorations
                .remove(&DecorationKey::Surface(wl_surface.id()));
            self.render
                .shadow_cache
                .remove(&DecorationKey::Surface(wl_surface.id()));
            self.render
                .border_cache
                .remove(&DecorationKey::Surface(wl_surface.id()));
        }
        if let Some(window) = self.window_for_surface(&wl_surface) {
            self.seat_pin(&window);
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        let mode = decoration_mode_to_wire(&self.config.decorations.default_mode);
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(mode);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }

    fn decoration_destroyed(&mut self, _toplevel: ToplevelSurface) {}
}

use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::OrgKdeKwinServerDecoration;
use smithay::wayland::shell::kde::decoration::{KdeDecorationHandler, KdeDecorationState};

impl KdeDecorationHandler for DriftWm {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.kde_decoration_state
    }

    fn new_decoration(&mut self, _surface: &WlSurface, decoration: &OrgKdeKwinServerDecoration) {
        let mode = decoration_mode_to_kde(&self.config.decorations.default_mode);
        decoration.mode(mode);
    }
}

use driftwm::protocols::foreign_toplevel::{ForeignToplevelHandler, ForeignToplevelManagerState};

impl ForeignToplevelHandler for DriftWm {
    fn foreign_toplevel_manager_state(&mut self) -> &mut ForeignToplevelManagerState {
        &mut self.foreign_toplevel_state
    }

    fn foreign_toplevel_outputs(&self) -> Vec<smithay::output::Output> {
        self.space
            .outputs()
            .filter(|o| self.output_is_live(o))
            .cloned()
            .collect()
    }

    fn activate(&mut self, wl_surface: WlSurface) {
        let window = self.window_for_surface(&wl_surface);
        if let Some(window) = window {
            self.touch_young_window(&window);
            self.activate_window_output_local(&window);
        }
    }

    fn close(&mut self, wl_surface: WlSurface) {
        let window = self.window_for_surface(&wl_surface);
        if let Some(window) = window {
            self.touch_young_window(&window);
            // A taskbar close is explicit user intent to close for real — mark
            // it so `suspend_on_close` doesn't leave a ghost the taskbar can't
            // see.
            self.mark_real_close(&window);
            window.send_close();
        }
    }

    fn set_fullscreen(&mut self, wl_surface: WlSurface, wl_output: Option<WlOutput>) {
        let client_output = wl_output.and_then(|wo| smithay::output::Output::from_resource(&wo));
        self.request_fullscreen(&wl_surface, client_output);
    }

    fn unset_fullscreen(&mut self, wl_surface: WlSurface) {
        self.request_unfullscreen(&wl_surface);
    }

    fn set_maximized(&mut self, wl_surface: WlSurface) {
        self.request_maximize(&wl_surface);
    }

    fn unset_maximized(&mut self, wl_surface: WlSurface) {
        self.request_unmaximize(&wl_surface);
    }
}

driftwm::delegate_foreign_toplevel!(DriftWm);

use driftwm::protocols::ext_workspace::{ExtWorkspaceHandler, ExtWorkspaceManagerState};

impl ExtWorkspaceHandler for DriftWm {
    fn ext_workspace_state(&mut self) -> &mut ExtWorkspaceManagerState {
        &mut self.ext_workspace_state
    }

    fn ext_workspace_outputs(&self) -> Vec<smithay::output::Output> {
        // Skip virtual placeholders for disconnected monitors — their wl_output
        // global is gone, so advertising them to a late-binding client would
        // enter an output the client can't resolve.
        self.space
            .outputs()
            .filter(|o| !self.disconnected_outputs.contains(&o.name()))
            .cloned()
            .collect()
    }

    fn workspace_activate(&mut self, name: String) {
        self.execute_action(&driftwm::config::Action::GoToBookmark(name));
    }

    fn workspace_create(&mut self, name: String) {
        if name.is_empty() {
            tracing::info!("ext-workspace create_workspace: ignoring empty name");
            return;
        }
        // Capture the focused viewport center under this name — set-bookmark
        // semantics (overwrites an existing bookmark; registry keys are unique).
        self.execute_action(&driftwm::config::Action::SetBookmark(name));
        // The registry change reaches clients only through the per-frame
        // refresh, so poke a render (nothing else self-schedules one at idle).
        self.mark_all_dirty();
    }

    fn workspace_remove(&mut self, name: String) {
        if self.bookmarks.remove(&name).is_some() {
            self.session_store_mark_dirty();
            self.mark_all_dirty();
        }
    }
}

driftwm::delegate_ext_workspace!(DriftWm);

impl smithay::wayland::foreign_toplevel_list::ForeignToplevelListHandler for DriftWm {
    fn foreign_toplevel_list_state(
        &mut self,
    ) -> &mut smithay::wayland::foreign_toplevel_list::ForeignToplevelListState {
        &mut self.foreign_toplevel_list_state
    }
}

use driftwm::protocols::screencopy::{Screencopy, ScreencopyHandler, ScreencopyManagerState};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1;

impl ScreencopyHandler for DriftWm {
    fn frame(&mut self, screencopy: Screencopy) {
        // Dropping it sends `failed`: its output may have gone after the client
        // asked for the frame.
        if !self.output_is_live(screencopy.output()) {
            return;
        }
        // A plain `copy` (e.g. grim) wants the current frame now, so kick a
        // redraw: render_if_needed bails when redraws_needed is empty, and an
        // idle-system capture would otherwise stall until unrelated damage.
        //
        // For copy_with_damage, forcing a render per pull would re-composite a
        // static scene every frame, keeping the GPU busy and defeating direct
        // scanout of a fullscreen client behind it; let real damage drive it.
        // Damage already drawn since the client's last copy does need a render,
        // or it would wait for the next damage.
        if !self.screencopy_state.waits_for_change(&screencopy) {
            self.redraws_needed.insert(screencopy.output().clone());
        }
        self.pending_screencopies.push(screencopy);
    }

    fn frame_destroyed(&mut self, frame: &ZwlrScreencopyFrameV1) {
        self.pending_screencopies.retain(|s| s.frame() != frame);
    }

    fn screencopy_state(&mut self) -> &mut ScreencopyManagerState {
        &mut self.screencopy_state
    }

    fn dmabuf_capture_allowed(&self, output: &smithay::output::Output) -> bool {
        let Some(crate::backend::Backend::Udev(udev)) = self.backend.as_ref() else {
            return true;
        };
        let primary = udev.primary_render_node;
        self.udev_devices
            .values()
            .any(|device| device.render_node_of_output(output) == Some(primary))
    }
}

driftwm::delegate_screencopy!(DriftWm);

use driftwm::protocols::output_power::{OutputPowerHandler, OutputPowerState};

impl OutputPowerHandler for DriftWm {
    fn output_power_state(&mut self) -> &mut OutputPowerState {
        &mut self.output_power_state
    }

    fn get_dpms(&mut self, output: &smithay::output::Output) -> Option<bool> {
        // Winit (nested) doesn't have DPMS — reply `failed` to the client.
        self.session.as_ref()?;
        self.output_is_live(output)
            .then(|| !self.dpms_off_outputs.contains(output))
    }

    fn set_dpms(&mut self, output: &smithay::output::Output, on: bool) {
        // A gone output's mark would never be cleared.
        if self.session.is_none() || !self.output_is_live(output) {
            return;
        }
        let already = !self.dpms_off_outputs.contains(output);
        // The pending check is what keeps this early return honest: only the
        // drain's `compositor.clear()` darkens a panel, so a queued transition
        // the backend hasn't applied yet still has to run. Returning on the
        // bookkeeping alone would drop it — leaving the output recorded as off
        // while it is still lit, and `confirmed_dark` vouching for a panel that
        // is showing the desktop.
        if already == on
            && self
                .pending_dpms
                .get(output)
                .is_none_or(|&queued| queued == on)
        {
            return;
        }
        // Reflect the new state immediately so the inline `mode` event the
        // protocol sends after this call reports the requested state. The
        // backend transition (compositor.clear / re-schedule render) happens
        // when the udev render loop drains `pending_dpms`.
        if on {
            self.dpms_off_outputs.remove(output);
        } else {
            self.dpms_off_outputs.insert(output.clone());
            self.keep_lock_frames_while_pending();
        }
        self.pending_dpms.insert(output.clone(), on);
    }
}

driftwm::delegate_output_power!(DriftWm);

use smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle;
use smithay::wayland::image_capture_source::{
    ImageCaptureSource, ImageCaptureSourceHandler, OutputCaptureSourceHandler,
    OutputCaptureSourceState, ToplevelCaptureSourceHandler, ToplevelCaptureSourceState,
};

impl ImageCaptureSourceHandler for DriftWm {
    fn source_destroyed(&mut self, _source: ImageCaptureSource) {}
}

impl OutputCaptureSourceHandler for DriftWm {
    fn output_capture_source_state(&mut self) -> &mut OutputCaptureSourceState {
        &mut self.output_capture_source_state
    }

    fn output_source_created(
        &mut self,
        source: ImageCaptureSource,
        output: &smithay::output::Output,
    ) {
        source.user_data().insert_if_missing(|| {
            driftwm::protocols::image_capture_source::SourceKind::Output(output.clone())
        });
    }
}

impl ToplevelCaptureSourceHandler for DriftWm {
    fn toplevel_capture_source_state(&mut self) -> &mut ToplevelCaptureSourceState {
        &mut self.toplevel_capture_source_state
    }

    fn toplevel_source_created(
        &mut self,
        source: ImageCaptureSource,
        toplevel: ForeignToplevelHandle,
    ) {
        let kind = match driftwm::protocols::foreign_toplevel::surface_for_ext_handle(&toplevel) {
            Some(surface) => {
                let initial_size = self
                    .stage
                    .windows()
                    .find(|w| w.wl_surface().as_deref() == Some(&surface))
                    .map(|w| {
                        let geo = w.geometry().size;
                        smithay::utils::Size::from((geo.w.max(1), geo.h.max(1)))
                    })
                    .unwrap_or_else(|| (1, 1).into());
                driftwm::protocols::image_capture_source::SourceKind::Toplevel {
                    surface,
                    initial_size,
                }
            }
            None => driftwm::protocols::image_capture_source::SourceKind::Destroyed,
        };
        source.user_data().insert_if_missing(|| kind);
    }
}

use driftwm::protocols::image_copy_capture::{
    ImageCopyCaptureHandler, ImageCopyCaptureState, PendingCapture,
};

impl ImageCopyCaptureHandler for DriftWm {
    fn image_copy_capture_state(&mut self) -> &mut ImageCopyCaptureState {
        &mut self.image_copy_capture_state
    }

    fn capture_frame(&mut self, capture: PendingCapture) {
        wake_capture_output(self, &capture.kind);
        self.pending_captures.push(capture);
    }

    fn wake_capture(&mut self, kind: &driftwm::protocols::image_copy_capture::PendingCaptureKind) {
        wake_capture_output(self, kind);
    }

    fn output_capturable(&self, output: &smithay::output::Output) -> bool {
        self.output_is_live(output)
    }

    fn dmabuf_constraints(&self) -> Option<(u64, smithay::backend::allocator::format::FormatSet)> {
        Some((self.render_device?, self.render_dmabuf_formats.clone()?))
    }
}

/// Kick a redraw so a capture's frame is delivered, or judged if parked, on an
/// idle system. An output capture turns the next pass on that output into a
/// capture pass; a toplevel capture drains from any output's pass, so the
/// active output suffices.
fn wake_capture_output(
    data: &mut DriftWm,
    kind: &driftwm::protocols::image_copy_capture::PendingCaptureKind,
) {
    use driftwm::protocols::image_copy_capture::PendingCaptureKind;
    match kind {
        PendingCaptureKind::Output(output) => {
            data.redraws_needed.insert(output.clone());
        }
        PendingCaptureKind::Toplevel(surface) => {
            // Any output's pass drains toplevel captures; prefer the one the
            // window is actually shown on so a dark/idle output can't starve it.
            let output = data
                .window_for_surface(surface)
                .and_then(|window| data.output_for_window(&window))
                .or_else(|| data.active_output());
            match output {
                Some(output) => {
                    data.redraws_needed.insert(output);
                }
                None => data.mark_all_dirty(),
            }
        }
    }
}

driftwm::delegate_image_copy_capture!(DriftWm);

use driftwm::protocols::output_management::{
    OutputManagementHandler, OutputManagementState, RequestedHeadConfig,
};

impl OutputManagementHandler for DriftWm {
    fn output_management_state(&mut self) -> &mut OutputManagementState {
        &mut self.output_management_state
    }

    fn apply_output_config(&mut self, configs: Vec<RequestedHeadConfig>) -> bool {
        let is_udev = match self.backend {
            Some(crate::backend::Backend::Udev(_)) => true,
            #[cfg(test)]
            Some(crate::backend::Backend::Headless(_)) => true,
            _ => false,
        };

        // Phase 1: validate everything and stage results. wlr-output-management
        // Apply is supposed to be all-or-nothing — if any head fails, we
        // commit nothing.
        struct Staged {
            output: smithay::output::Output,
            output_name: String,
            enabled: bool,
            mode_intent: Option<crate::state::ModeIntent>,
            new_transform: Option<smithay::utils::Transform>,
            new_scale: Option<smithay::output::Scale>,
            new_position: Option<smithay::utils::Point<i32, smithay::utils::Logical>>,
            tested_mode: Option<smithay::output::Mode>,
        }
        let mut staged: Vec<Staged> = Vec::with_capacity(configs.len());

        for cfg in &configs {
            let output = self
                .space
                .outputs()
                .find(|o| o.name() == cfg.output_name)
                .cloned()
                .or_else(|| self.disabled_outputs.get(&cfg.output_name).cloned());

            let Some(output) = output else {
                tracing::warn!("apply_output_config: unknown output '{}'", cfg.output_name);
                return false;
            };

            if cfg.enabled && !is_udev && (cfg.mode_index.is_some() || cfg.custom_mode.is_some()) {
                tracing::warn!(
                    "Mode change for '{}' ignored: not supported on winit backend",
                    cfg.output_name
                );
                return false;
            }

            let mut mode_intent: Option<crate::state::ModeIntent> = None;
            if cfg.enabled {
                if let Some(idx) = cfg.mode_index {
                    let modes_len = self
                        .output_management_state
                        .current_state_for(&cfg.output_name)
                        .map(|s| s.modes.len())
                        .unwrap_or(0);
                    if idx >= modes_len {
                        tracing::warn!(
                            "Mode index {idx} out of range for '{}' ({modes_len} modes known)",
                            cfg.output_name
                        );
                        return false;
                    }
                    mode_intent = Some(crate::state::ModeIntent::EdidIndex(idx));
                }
                if let Some((w, h, refresh_mhz)) = cfg.custom_mode {
                    let ok = (320..=16384).contains(&w)
                        && (200..=16384).contains(&h)
                        && (1000..=500_000).contains(&refresh_mhz);
                    if !ok {
                        tracing::warn!(
                            "Custom mode {w}x{h}@{refresh_mhz}mHz for '{}' out of bounds",
                            cfg.output_name
                        );
                        return false;
                    }
                    mode_intent = Some(crate::state::ModeIntent::Custom { w, h, refresh_mhz });
                }
            }

            let new_transform = cfg.transform;
            // Tools send every head's scale back on every apply, so only a
            // different one is set: a head turned back on in another mode takes
            // the automatic scale for that mode, which an echo would undo. The
            // echo is what `wl_fixed` made of the current scale, so that is
            // what it is compared with.
            let sent_scale = (output.current_scale().fractional_scale() * 256.0).trunc() / 256.0;
            let new_scale = cfg
                .scale
                .filter(|&scale| scale != sent_scale)
                .map(smithay::output::Scale::Fractional);
            let new_position = cfg.position.map(|(x, y)| (x, y).into());

            staged.push(Staged {
                output,
                output_name: cfg.output_name.clone(),
                enabled: cfg.enabled,
                mode_intent,
                new_transform,
                new_scale,
                new_position,
                tested_mode: None,
            });
        }

        // Heads turned on before heads turned off, so a head going off is
        // never the last one when another comes on in the same request.
        staged.sort_by(|a, b| (!a.enabled, &a.output_name).cmp(&(!b.enabled, &b.output_name)));

        // A head coming on must light: test-commit it first, so a refused one
        // leaves the whole request unapplied.
        let mut tested = Vec::new();
        for s in &mut staged {
            if !s.enabled || !self.disabled_outputs.contains_key(&s.output_name) {
                continue;
            }
            let Some(device) = self
                .udev_devices
                .values()
                .find(|device| device.crtc_for_output(&s.output).is_some())
                .cloned()
            else {
                continue;
            };
            // A mode a reload left waiting gives way to the request's own.
            let asked = s.mode_intent.take();
            let waiting = self.pending_mode_changes.remove(&s.output_name);
            match device.test_mode(&s.output, asked.as_ref().or(waiting.as_ref())) {
                Ok((previous, mode)) => {
                    s.tested_mode = Some(mode);
                    tested.push((device, s.output.clone(), previous, waiting));
                }
                Err(e) => {
                    tracing::warn!(
                        "apply_output_config: '{}' cannot come on: {e}",
                        s.output_name
                    );
                    // Refused itself, a waiting mode is dropped, or it would keep
                    // the head from ever coming on without a mode of its own.
                    if asked.is_some()
                        && let Some(waiting) = waiting
                    {
                        self.pending_mode_changes
                            .insert(s.output_name.clone(), waiting);
                    }
                    for (device, output, previous, waiting) in tested {
                        device.restore_mode(&output, previous);
                        if let Some(waiting) = waiting {
                            self.pending_mode_changes.insert(output.name(), waiting);
                        }
                    }
                    return false;
                }
            }
        }

        // Phase 2: commit. Validation already succeeded for every head.
        let mut failed = false;
        let (mut turned_on, mut given_a_place) = (Vec::new(), Vec::new());
        for s in staged {
            let was_disabled = self.disabled_outputs.contains_key(&s.output_name);
            let was_enabled = self.space.outputs().any(|o| o.name() == s.output_name);

            if !s.enabled {
                // The last output's placeholder stays mapped, so `was_enabled`
                // alone would disable a disabled head twice.
                if was_enabled
                    && !was_disabled
                    && let Err(e) = self.disable_output(&s.output)
                {
                    tracing::error!(
                        "apply_output_config: disabling output '{}' failed: {e:?}; earlier heads \
                         in this config were applied and output-management clients are being \
                         re-notified with the actual state (the Apply reply is failed())",
                        s.output_name
                    );
                    failed = true;
                    break;
                }
                continue;
            }

            let output = if was_disabled {
                self.enable_output(&s.output, s.tested_mode)
            } else {
                s.output
            };
            if let Some(intent) = s.mode_intent {
                self.pending_mode_changes
                    .insert(s.output_name.clone(), intent);
            }

            if let Some(pos) = s.new_position {
                let mut os = crate::state::output_state(&output);
                os.layout_position = pos;
                given_a_place.push(output.clone());
            }

            let new_transform = s.new_transform.or_else(|| Some(output.current_transform()));
            output.change_current_state(
                output.current_mode(),
                new_transform,
                s.new_scale,
                s.new_position,
            );

            self.output_geometry_changed(&output);
            // One that the client puts somewhere moves no other.
            if was_disabled && s.new_position.is_none() {
                turned_on.push(output);
            }
        }
        // Only here are all sizes and places those of the request.
        self.make_room_for(&turned_on, &given_a_place);
        // Phase 3: notify. A head only switched off skips output_geometry_changed,
        // and a phase 2 failure can leave earlier heads applied.
        self.mark_all_dirty();
        self.output_config_dirty = true;
        !failed
    }
}

driftwm::delegate_output_management!(DriftWm);

use crate::state::SessionLock;
use smithay::wayland::session_lock::{
    LockSurface, LockSurfaceAttributes, LockSurfaceData, SessionLockHandler,
    SessionLockManagerState, SessionLocker,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

/// Tracks the lock role on a `wl_surface` for the pre-commit hook in
/// `handlers::compositor`, which has to recognise an orphaned lock surface from
/// state shape alone — `ext_session_lock_surface_v1` has no destroy seam a
/// handler could hook.
pub(crate) struct LockRoleMarker {
    /// driftwm answered this role's creation with a configure. Rules out a role
    /// `new_surface` returned early on: that one stays live and unconfigured
    /// forever, and must keep getting smithay's real error on a live proxy.
    pub configured: AtomicBool,
    /// The hook has already found this role orphaned. A latch, because the
    /// repair writes the very `last_acked` whose absence identified the orphan
    /// — without it the second orphaned commit reads as a live role again.
    pub orphaned: AtomicBool,
}

impl LockRoleMarker {
    /// The role on this surface is gone, read from state shape alone: for a
    /// role driftwm configured, a configure in flight or an ack is always
    /// there, and smithay's `destroyed` clears both.
    pub(crate) fn role_destroyed(&self, attributes: &LockSurfaceAttributes) -> bool {
        self.orphaned.load(Ordering::Relaxed)
            || (attributes.pending_configures.is_empty() && attributes.last_acked.is_none())
    }
}

/// Tell a lock surface the scale of `output`, its own. `new_fractional_scale`
/// can only offer the active output's, and leaves a stored scale alone, so a
/// scale object the client asks for afterwards hears this one.
pub(crate) fn send_lock_preferred_scale(surface: &LockSurface, output: &smithay::output::Output) {
    let scale = output.current_scale().fractional_scale();
    smithay::desktop::utils::with_surfaces_surface_tree(surface.wl_surface(), |_, states| {
        smithay::wayland::fractional_scale::with_fractional_scale(states, |fractional| {
            fractional.set_preferred_scale(scale);
        });
    });
}

impl SessionLockHandler for DriftWm {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_manager_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        match self.session_lock.incumbent() {
            // Refusing is what keeps the incumbent's lock in place. Unguarded,
            // any unrestricted client — the global is offered to all of them —
            // could lock a locked session: its locker would displace the
            // incumbent's while `lock_surfaces` still holds the incumbent's
            // surfaces, and the real lock screen's next commit would confirm the
            // *newcomer's* lock. Dropping the locker sends `finished`, the
            // protocol's answer to a lock already held.
            //
            // The refused client keeps its `ext_session_lock_v1`, but smithay
            // answers `unlock_and_destroy` from any lock other than the one
            // that locked with `invalid_unlock`, so it cannot unlock either.
            Some(lock) if lock.is_alive() => {
                tracing::info!("Refusing session lock: the session is already locked");
                return;
            }
            // A dead lock object says nothing about its client. The client may
            // have died, taking its surfaces with it and leaving the outputs
            // blanked with nothing drawing on them and no way back short of a
            // VT switch; or it may still be connected, having merely destroyed
            // its lock, in which case its surfaces are still painting (see the
            // clear below). Either way the newcomer may take the session over.
            // Most of the teardown below already ran for the lock being
            // replaced and must not run again — the canvas→screen conversion in
            // particular would re-convert an already-screen-space pointer.
            // Going through `Pending` rather than confirming here is what hands
            // the new lock surface the keyboard on its first commit.
            Some(_) => {
                tracing::info!("Replacing a session lock whose client died");
                self.cancel_pending_deadline();
                self.cancel_lock_confirm_timer();
                // A dead lock object doesn't imply a dead client: smithay posts
                // `invalid_destroy` only once the locker is consumed, and a
                // `Pending` lock never consumes it, so a client can destroy its
                // lock cleanly while every lock surface it made stays alive
                // (`destroyed` fires on surface death, not role death). Left
                // uncleared, those surfaces would keep painting on any output
                // the newcomer hasn't reached, taking locked input and holding
                // the keyboard — stalling `all_ready` for good.
                self.lock_surfaces.clear();
                // A live grab on either seat swallows the focus clear below — a
                // `PopupKeyboardGrab` silently at that, since its `set_focus`
                // ignores changes until the grab ends rather than refusing
                // them. Only the keyboard can still acquire one mid-lock:
                // smithay answers `zwp_input_method_v2.grab_keyboard` by
                // installing the grab with no hook to refuse it, and the fresh
                // path's own unset does not stop an input method asking again.
                // The pointer cannot — the locked dispatch runs no compositor
                // grab or gesture path, and every client request that installs
                // one either needs a pointer grab already in place to cite
                // (`check_grab` for move and resize, smithay's own `has_grab`
                // for drag) or is refused outright (`popup_grab_allowed`). Its
                // unset is kept anyway, since that whole bar lives in other
                // files, and it is not free: smithay restores focus
                // unconditionally, so with nothing installed it still re-motions
                // to the stored focus — one last redundant `wl_pointer.motion`
                // to the evicted surface, at coordinates it already had, before
                // the clear below leaves it.
                let pointer = self.seat.get_pointer().unwrap();
                pointer.unset_grab(
                    self,
                    smithay::utils::SERIAL_COUNTER.next_serial(),
                    InputTime::from_millis(0),
                );
                self.seat.get_keyboard().unwrap().unset_grab(self);
                // The lock being replaced ran these clears when it was
                // installed; they have to repeat because a takeover from
                // `Locked` finds pointer, touch and keyboard focus all aimed
                // back at the surface being evicted. From a `Pending` there is
                // usually nothing aimed anywhere yet, save for a pointer or a
                // finger that reached a lock surface created but never committed
                // — `new_surface` inserts at creation, not at first commit.
                // Either way `is_locked()` holds true through `Pending`, so
                // nothing stops input reaching that surface until the newcomer's
                // own commit re-targets it.
                self.clear_seat_focus();
                let token = self.arm_pending_deadline();
                self.session_lock = SessionLock::Pending {
                    locker: confirmation,
                    ready_outputs: HashSet::new(),
                    // Reached from either `Locked` or a `Pending` still showing
                    // the desktop; either way letting it through here would leak
                    // unlocked content onto a locked session's screen.
                    keep_lock_frames: true,
                    deadline_token: token,
                };
                // The flag only decides what the *next* frame paints, and a
                // `Pending` that was showing a static desktop has no redraw
                // coming to apply it to.
                self.mark_all_dirty();
                return;
            }
            None => {}
        }
        tracing::info!("Session lock requested");
        let token = self.arm_pending_deadline();
        // A dark panel has no desktop to flash, and is the case most needing
        // this: the standard idle setup blanks it minutes before locking, and
        // the next stray input re-lights it onto whatever `Pending` paints
        // (`wake_dpms_off_outputs` runs ahead of the locked-input gate).
        //
        // `dpms_off_outputs`, not `confirmed_dark`: an output whose off is
        // still queued needs the guard just as much — that same input would
        // cancel the queued off and leave the panel lit.
        let any_output_dark = !self.dpms_off_outputs.is_empty();
        self.session_lock = SessionLock::Pending {
            locker: confirmation,
            ready_outputs: HashSet::new(),
            // With no deadline, nothing bounds how long `Pending` could leave
            // the desktop up with input dead — degrade to blanking instead.
            keep_lock_frames: token.is_none() || any_output_dark,
            deadline_token: token,
        };

        // Kill all transient input/animation state so nothing fires during lock
        self.gesture_state = None;
        self.held_action = None;
        self.cursor.grab_cursor = false;
        // Pick mode makes decoration_cursor true over whole window bodies, so
        // locking while hovering a pick target would leave it set through the
        // lock and until the next motion after unlock.
        self.cursor.decoration_cursor = false;
        // Tears down the withheld events, the touch grab, and any armed close a
        // live sequence owns — see its own doc for why `cancel()` alone can't.
        self.cancel_touch_sequence();
        // Not part of the sequence — the timer outlives the fingers — and it
        // fires `navigate_to_window`, which would arm `camera_target` mid-lock,
        // after the clear below has had its last word.
        self.cancel_pending_center();
        // Lock may swallow key releases and prevents focus history updates while
        // mid-cycle; reset these so none survive the locked window.
        self.stage.cancel_cycle();
        self.suppressed_keys.clear();
        self.tap.reset();
        if let Some(pending) = self.pending_middle_click.take() {
            self.loop_handle.remove(pending.timer_token);
        }
        // The client never saw the press, so its release must not reach it.
        if let Some(held) = self.held_back_press.take()
            && self.held_buttons.contains(&held.button)
        {
            self.unsent_buttons.insert(held.button);
        }
        // Ending the pointer grab leaves a menu's grab chain live, and that
        // would refuse every other root's popup grab until the menu closed.
        self.tear_down_popup_grab();
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        let pointer = self.seat.get_pointer().unwrap();
        pointer.unset_grab(self, serial, InputTime::from_millis(0));
        // A live `zwp_input_method_v2` keyboard grab forwards every key to the
        // IME client and never passes it on to the focused surface — so the
        // password would be typed into that client and never reach the lock
        // screen, a leak and a lockout at once. This also drops a
        // `PopupKeyboardGrab`, which would swallow the focus clear below; the
        // pointer teardown above covers that one, but only while the two stay
        // paired.
        //
        // The IME grab does not come back: smithay only installs it on the
        // client's `grab_keyboard` request and only clears its bookkeeping when
        // the grab object is destroyed, and exposes no way to re-install it. So
        // after an unlock the IME sees no keys until it recreates the grab, and
        // `InputMethodHandle::keyboard_grabbed` keeps reporting `true`, which
        // costs xdg popups their keyboard grab for the rest of the session.
        // Accepted: the alternative is a lock screen that cannot be typed into.
        self.seat.get_keyboard().unwrap().unset_grab(self);

        // Has to be the last word on the per-output animation state: a grab's
        // `unset` re-arms some of it on the way out — `disarm_interactive_move`
        // lands a deferred view straight into `camera_target` — so clearing
        // before the teardowns above would leave a camera flying while locked.
        // `cancel_animations_on` over a bare `momentum.stop()` because it also
        // drops a momentum auto-launch still pending on its timer.
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            self.cancel_animations_on(&output);
            self.clear_edge_pan(&output);
            // `set_panning` would only reach the active output.
            crate::state::output_state(&output).panning = false;
        }

        // Established here and undone in `unlock`: for the whole lock,
        // `pointer.current_location()` holds *screen* coords. The locked motion
        // handlers hand the lock surface screen-space positions, and the
        // relative one integrates `old + delta` on top of whatever is stored —
        // so canvas coords left in place would reach the lock surface as-is
        // until some absolute motion happened to overwrite them.
        //
        // Not a total invariant: mid-lock readers that want canvas coords have
        // to gate themselves, and the round trip only returns the original
        // position while the camera and zoom it was taken against hold still.
        // An output disconnect re-aims both, and a client's own `set_fullscreen`
        // still parks them mid-lock — the gate there stops the pointer hand-off,
        // not the camera move. The cursor still lands where it appears on
        // screen, since `unlock` reads the camera as it is then.
        let screen_pos = driftwm::canvas::canvas_to_screen(
            driftwm::canvas::CanvasPos(pointer.current_location()),
            self.camera(),
            self.zoom(),
        )
        .0;
        pointer.set_location(screen_pos);

        self.cursor.exec_cursor_show_at = None;
        self.cursor.exec_cursor_deadline = None;
        // Only physical pointer motion lifts the touch hide, so locking any
        // time after a touch — including from a touch gesture — would leave the
        // lock screen with no cursor at all.
        self.cursor.hidden_by_touch = false;
        self.cursor.cursor_status = smithay::input::pointer::CursorImageStatus::default_named();
        // `unset_grab` above restores pointer focus to the window under the
        // cursor, and nothing re-targets it until the first locked motion — so a
        // click or scroll before then would reach the app behind the lock
        // screen, and no window should be keyboard-interactable either. `None`,
        // not the lock surface: the guard above means we only get here from
        // `Unlocked`, and `unlock` empties `lock_surfaces`, so none exist yet.
        // The `leave` the synthetic motion sends is also what releases a pointer
        // constraint (a Wine game's cursor lock would otherwise pin the cursor
        // straight through unlock) — smithay deactivates unconditionally there.
        // Must run after the cursor fields above: this re-enters `cursor_image`,
        // which writes `cursor_status`.
        self.clear_seat_focus();
        self.mark_all_dirty();
    }

    fn unlock(&mut self) {
        // smithay routes `unlock_and_destroy` here only from the lock holding
        // the session — anyone else's gets `invalid_unlock`, nothing more — so
        // this cannot run on an unlocked session; the guard only backstops the
        // conversion below against running twice on an already-canvas location.
        if !self.session_lock.is_locked() {
            return;
        }
        tracing::info!("Session unlocked");
        // A no-op from `Locked`, which is the only state smithay reaches this
        // from (`enter_locked` leaves `Pending` before it grants the lock);
        // kept so a direct call from `Pending` never leaves the deadline armed.
        self.cancel_pending_deadline();
        self.cancel_lock_confirm_timer();
        // Undo the canvas→screen conversion `lock` established, before anything
        // hit-tests with the stored location again.
        let pointer = self.seat.get_pointer().unwrap();
        let canvas_pos = driftwm::canvas::screen_to_canvas(
            driftwm::canvas::ScreenPos(pointer.current_location()),
            self.camera(),
            self.zoom(),
        )
        .0;
        pointer.set_location(canvas_pos);
        self.session_lock = SessionLock::Unlocked;
        self.lock_surfaces.clear();
        // A finger still down at unlock would otherwise leave its slot
        // allowlisted — the unlocked `on_touch_up` branch never removes one.
        self.touch_state.lock_slots.clear();
        // Restore focus to the window (or layer) that owned it before locking.
        self.update_keyboard_focus(smithay::utils::SERIAL_COUNTER.next_serial());
        // An unlock that came through no input path — a fingerprint reader, a
        // remote `loginctl unlock-session` — would otherwise leave a blanked
        // panel dark and the idle timer running into the desktop it revealed.
        self.idle_notifier_state.notify_activity(&self.seat);
        self.wake_dpms_off_outputs();
        self.mark_all_dirty();
    }

    fn new_surface(&mut self, surface: LockSurface, wl_output: WlOutput) {
        // Before the early returns below: a `wl_surface` whose previous lock role
        // was neutralised must not carry that verdict, nor the synthetic
        // `last_acked` the hook wrote, into the role being taken now — the
        // synthetic would tell the new role's first commit it had already acked,
        // masking a genuine violation. `None` is what a role starts on either
        // way — first-ever or after smithay's `destroyed` reset.
        smithay::wayland::compositor::with_states(surface.wl_surface(), |states| {
            states
                .data_map
                .insert_if_missing_threadsafe(|| LockRoleMarker {
                    configured: AtomicBool::new(false),
                    orphaned: AtomicBool::new(false),
                });
            let marker = states.data_map.get::<LockRoleMarker>().unwrap();
            marker.configured.store(false, Ordering::Relaxed);
            marker.orphaned.store(false, Ordering::Relaxed);
            if let Some(attributes) = states.data_map.get::<LockSurfaceData>() {
                attributes.lock().unwrap().last_acked = None;
            }
        });

        // smithay already stops calling `new_surface` for a lock it has
        // finished; matching the lock instance rather than its client also
        // covers one client holding two lock objects, and keeps the invariant
        // next to the one insertion into `lock_surfaces`.
        if self.session_lock.incumbent() != Some(surface.ext_session_lock()) {
            tracing::warn!("Ignoring lock surface from a client that does not hold the lock");
            return;
        }

        // A removed output's `wl_output` still resolves while its global
        // lingers, and the last one stays mapped as a placeholder, so
        // resolution is not the test. A surface keyed on a dead output would
        // sit in `lock_surfaces`, painted by nothing, until unlock.
        let Some(output) = smithay::output::Output::from_resource(&wl_output)
            .filter(|output| self.output_is_live(output))
        else {
            return;
        };

        let output_size = crate::state::output_logical_size(&output);

        // Before the configure, so the first frame is drawn at the right
        // density.
        send_lock_preferred_scale(&surface, &output);
        surface.with_pending_state(|state| {
            state.size = Some((output_size.w as u32, output_size.h as u32).into());
        });
        surface.send_configure();
        smithay::wayland::compositor::with_states(surface.wl_surface(), |states| {
            states
                .data_map
                .get::<LockRoleMarker>()
                .unwrap()
                .configured
                .store(true, Ordering::Relaxed);
        });
        self.lock_surfaces.insert(output, surface);
    }
}

use driftwm::protocols::gamma_control::{GammaControlHandler, GammaControlManagerState};

impl GammaControlHandler for DriftWm {
    fn gamma_control_manager_state(&mut self) -> &mut GammaControlManagerState {
        &mut self.gamma_control_manager_state
    }

    fn get_gamma_size(&mut self, output: &smithay::output::Output) -> Option<u32> {
        if !self.output_is_live(output) {
            return None;
        }
        self.udev_devices
            .values()
            .find_map(|d| d.get_gamma_size(output))
    }

    fn set_gamma(
        &mut self,
        output: &smithay::output::Output,
        ramp: Option<Vec<u16>>,
    ) -> Option<()> {
        self.udev_devices
            .values()
            .find_map(|d| d.set_gamma(output, ramp.clone()))
    }
}

driftwm::delegate_gamma_control!(DriftWm);
