//! A toplevel between `new_toplevel` and the commit that places it: what it
//! gathers meanwhile ([`MapPending`]) and the placement pass that spends it.
//! One entry per surface, so the "not placed yet" flag and the state it guards
//! can't drift apart.

use smithay::desktop::Window;
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Size};
use smithay::wayland::compositor::with_states;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgToplevelSurfaceData};

use driftwm::canvas::Chrome;
use driftwm::config::{AppliedWindowRule, DecorationMode};
use driftwm::window_ext::WindowExt;

use crate::decorations::DecorationKey;
use crate::state::{DriftWm, FocusTarget, NavZoom, StageWindow, SuspendedId};

/// What a toplevel gathers before its placement pass, keyed by its root surface
/// in [`DriftWm::map_pending`]. The entry's presence is what marks the window
/// as still awaiting placement.
#[derive(Debug, Default)]
pub struct MapPending {
    /// The focus at `new_toplevel` time — the live window or stand-in the user
    /// was working with — which auto placement docks beside and
    /// behind-fullscreen placement takes its output from. `None` when nothing
    /// was focused (e.g. empty canvas was clicked) or once the anchor's surface
    /// has died.
    pub anchor: Option<StageWindow>,
    /// A `size` rule has configured its size, so the follow-up pass doesn't
    /// force it again and the user can still resize.
    pub size_forced: bool,
    /// The suspended window this surface's relaunch token named, presented
    /// before placement; consumed by the first sized pass.
    pub adoption: Option<SuspendedId>,
}

/// Which arm of a placement pass handled the window.
enum Placement {
    /// Took the slot of the relaunched stand-in it adopted.
    Adopted,
    /// A `size` rule configured its size; the rest waits for the follow-up
    /// commit.
    SizeForced,
    /// Pinned to an output's screen space by rule.
    Pinned,
    /// Placed on the canvas — at the cursor, or tucked beside a fullscreen
    /// window's saved home off its viewport, when the flags say so.
    Canvas {
        at_cursor: bool,
        behind_fullscreen: bool,
    },
    /// Left where it was: zero size, already fullscreen or fit, or no toplevel.
    Unmoved,
}

impl DriftWm {
    /// Place a toplevel on a commit that finds it awaiting placement: resolve
    /// its window rules, adopt a relaunched stand-in's slot or pick its spawn
    /// position, and send the configure that carries it all. Takes the
    /// window's [`MapPending`] entry, and puts it back when this pass can't
    /// finish the placement.
    pub(crate) fn place_new_window(
        &mut self,
        window: &Window,
        root: &WlSurface,
        mut pending: MapPending,
    ) {
        let geo = window.geometry();
        let has_size = geo.size.w > 0 && geo.size.h > 0;
        let is_fullscreen = self.stage.is_fullscreen(window);

        // A relaunched app's first sized commit adopts a pending
        // suspended window: it takes that window's slot instead of
        // being placed fresh. Resolved (and the token stash
        // consumed) here so it precedes all placement below.
        let mut adopted_sid = if has_size {
            self.adoption_target(pending.adoption.take(), window)
        } else {
            None
        };
        // Taking a stand-in the user is dragging would destroy it
        // under the grab driving it. Place the window normally
        // instead — a coherent state it can sit in indefinitely —
        // and move it into the slot once the grab lets go.
        if let Some(sid) = adopted_sid
            && self.adopt_fights_a_grab(window, sid)
        {
            self.defer_adoption(root, sid, crate::state::AdoptOrigin::FirstCommit);
            // Asymmetric on purpose: clearing `adopted_sid` lets the
            // chain below place the window, while `hidden_for_adopt`
            // below keeps the arms that establish a *membership*
            // off — pinning it or sending it fullscreen for the
            // duration is exactly what the flush's carve-outs would
            // then dismiss the stand-in for.
            adopted_sid = None;
        }
        // Read off the stash rather than off the branch above: a
        // rule that forces a size configures and runs this whole
        // block again on the follow-up commit, and by then the
        // token stash is spent and the identity fallback may have
        // lapsed. A pass that re-derived the deferral from the
        // match would miss it and run the whole non-adopted tail:
        // the membership arms, and `navigate_to_window`'s camera
        // flight — the exact flight the deferral exists to avoid,
        // warping the pointer into the grab that is still live, and
        // the focus and activation a window nobody can see must not
        // hold. The rest of that route runs on every pass either
        // way, since it keys off `Placement::Adopted` alone: the snap-rect
        // refresh at the normal placement (which finds no rect to
        // write while the window is hidden, and which the adopt
        // clears in any case) and a second open animation, replayed
        // at the reveal.
        let hidden_for_adopt = self.root_hidden_by_deferred_adopt(root);
        if hidden_for_adopt {
            // The client's own startup fullscreen/fit goes too, on
            // every pass: `map_pending` holds it again between
            // passes, so a request arriving there queues rather than
            // applying. Unlike the immediate adopt's drop
            // (which trades the request for the slot the window does
            // end up in), a deferred adopt may never land — a client
            // that asked before its first buffer then keeps the plain
            // window it was given. The suppressed
            // `pinned_to_screen`/`fullscreen` *rules* share that
            // fate: this is the last placement pass they get, so a
            // deferral the flush discards (relaunch TTL swept under
            // the grab) leaves the window plain with nothing left to
            // re-apply them. What survives is a request the client
            // makes *after* the last pass, once it is a running app
            // rather than a starting one: nothing here can reach that
            // one, and the reveal hands it over.
            self.pending_fullscreen.remove(root);
            self.pending_fit.remove(root);
        }

        // Capture preferred size once; later updated only on
        // user resize-grab completion. Adoption sets its own
        // restore size (the body rect).
        if has_size && !self.stage.is_fit(window) && !is_fullscreen && adopted_sid.is_none() {
            self.stage.set_restore_size_if_missing(window, geo.size);
        }

        let (applied, already_applied) = self.resolve_and_store_rule(root);

        // Resolved before positioning so centering math accounts
        // for the SSD title bar (decorations map gets populated
        // later in the same commit).
        let rule_explicit = applied
            .as_ref()
            .and_then(|a| a.decoration.as_ref())
            .cloned();
        let effective = self.map_decoration_mode(window, rule_explicit.as_ref());

        let focuses = focuses_on_map(applied.as_ref());

        let placement = if let Some(sid) = adopted_sid {
            // The body-size configure rides the decoration tail's
            // `send_configure` below; placement, cursor/auto/background
            // positioning, and the fullscreen-background check are
            // all skipped for an adopted window.
            self.adopt_relaunched(window, root, sid);
            // An adopted window keeps the stand-in's canvas rect;
            // drop any fullscreen/fit intent the client queued
            // before its first commit so it can't apply against the
            // adopted slot later (the rule-driven insert below is
            // skipped for the adopted case too).
            self.pending_fullscreen.remove(root);
            self.pending_fit.remove(root);
            Placement::Adopted
        } else if let Some(ref applied) = applied
            && let Some((w, h)) = applied.size
            && !pending.size_forced
        {
            // One-shot: when a rule forces a size, first commit
            // arrives at the client's preferred size; configure with
            // the rule size and defer positioning/decoration/nav to
            // the follow-up commit. `size_forced` gate prevents
            // re-forcing later, so the user can still resize.
            if let Some(toplevel) = window.toplevel() {
                // The rule names a visual frame; configure the content
                // inside it. The 1px floor matters: xdg-shell reads a
                // zero dimension as "client picks its own", so a frame
                // smaller than its own chrome would drop the rule.
                let content = self
                    .mapping_chrome(root, &effective)
                    .content_size(smithay::utils::Size::from((w, h)));
                toplevel.with_pending_state(|state| {
                    state.size = Some(content);
                });
                toplevel.send_configure();
                pending.size_forced = true;
                Placement::SizeForced
            } else {
                Placement::Unmoved
            }
        } else if !hidden_for_adopt
            && applied.as_ref().is_some_and(|a| a.pinned_to_screen)
            && has_size
            && !is_fullscreen
            && let Some(output) = applied
                .as_ref()
                .and_then(|a| a.output.as_deref())
                .and_then(|name| self.output_by_name(name))
                .or_else(|| self.active_output())
        {
            // Screen-pinned: live in the chosen output's screen
            // space, not the canvas. A rule `output` picks the
            // display (else the active one); `position` (if any) is
            // that output's center, Y-up (output center = origin).
            let rule_position = applied.as_ref().and_then(|a| a.position);
            let chrome = self.mapping_chrome(root, &effective);
            self.pin_new_window(window, &output, rule_position, geo.size, chrome, focuses);
            Placement::Pinned
        } else if has_size && !is_fullscreen && !self.stage.is_fit(window) {
            // Fullscreen / fit windows already sit at their final
            // location — skip positioning so bar-shifted
            // centering doesn't override that.
            let chrome = self.mapping_chrome(root, &effective);
            let (pos, at_cursor, behind_fullscreen) = self.canvas_spawn(
                window,
                applied.as_ref(),
                pending.anchor.as_ref(),
                geo.size,
                chrome,
            );
            // Background-placed windows never activate: keep the
            // fullscreen window focused and on top. Activation rides
            // the batched configure below instead of a standalone hint.
            // A deferred adopt is not on screen yet, so it takes the
            // hint at its reveal instead — same shape as
            // `focus_on_open = false`.
            let activate = focuses && !behind_fullscreen && !hidden_for_adopt;
            self.map_window(window.clone(), pos.into(), false);
            if activate {
                self.activate_riding_batch(window);
            }
            Placement::Canvas {
                at_cursor,
                behind_fullscreen,
            }
        } else {
            Placement::Unmoved
        };

        let is_widget = applied.as_ref().is_some_and(|a| a.widget);
        if let Some(toplevel) = window.toplevel() {
            self.send_map_configure(
                toplevel,
                &effective,
                rule_explicit.is_some(),
                is_widget,
                geo.size,
            );
        }
        if effective != driftwm::config::DecorationMode::Client {
            self.pending_ssd.insert(root.id());
        }

        // Widget side-effects fire only on first apply.
        if let Some(ref applied) = applied
            && !already_applied
        {
            if applied.widget {
                self.enforce_below_windows();
            }

            if applied.widget {
                self.stage.drop_from_focus_history(window);
                if let Some(prev) = self.stage.focus_history().first().cloned() {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    let focus = prev.wl_surface().map(|s| FocusTarget(s.into_owned()));
                    self.set_window_focus(focus, serial);
                }
            }
        }

        if has_size && !matches!(placement, Placement::SizeForced) {
            // Create the title bar widget BEFORE navigate_to_window
            // so window_ssd_bar() returns the right height;
            // otherwise camera target drifts by bar/2.
            // Minimal gets shadow + corner clip in the render path;
            // None gets nothing; Client never has a widget.
            if effective == driftwm::config::DecorationMode::Server
                && !self
                    .decorations
                    .contains_key(&DecorationKey::Surface(root.id()))
            {
                let deco = crate::decorations::WindowDecoration::new(
                    geo.size.w,
                    true,
                    &self.config.decorations,
                );
                self.decorations
                    .insert(DecorationKey::Surface(root.id()), deco);
            }
            if !matches!(placement, Placement::Adopted)
                && !hidden_for_adopt
                && applied.as_ref().is_some_and(|a| a.fullscreen == Some(true))
            {
                self.pending_fullscreen.entry(root.clone()).or_insert(None);
            }

            let (at_cursor, behind_fullscreen) = match placement {
                Placement::Canvas {
                    at_cursor,
                    behind_fullscreen,
                } => (at_cursor, behind_fullscreen),
                _ => (false, false),
            };
            // Deferred fit/fullscreen will override camera/zoom/raise
            // /focus — skip navigate_to_window then. Pinned windows
            // have no canvas position to navigate the camera to.
            let deferred_fit_or_fs =
                self.pending_fit.contains(root) || self.pending_fullscreen.contains_key(root);
            // Adopted windows keep the suspended rect and z-slot —
            // never navigate the camera or raise on adopt. A window
            // still waiting on a deferred adopt needs no term of its
            // own: the primitives below refuse to pan, raise or
            // focus one whatever route reaches them.
            if focuses
                && !is_fullscreen
                && !behind_fullscreen
                && !deferred_fit_or_fs
                && !matches!(placement, Placement::Adopted)
            {
                let reset = self.config.zoom_reset_on_new_window;
                // Cursor mode is "stay put" by default; only
                // override in the overview-rescue case (user is
                // zoomed out and asked for reset).
                let cursor_overview_rescue = at_cursor && reset && self.zoom() < 1.0 - 1e-9;
                if self.stage.is_pinned(window) || at_cursor && !cursor_overview_rescue {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    self.raise_and_focus(window, serial);
                } else {
                    self.navigate_to_window(window, NavZoom::from_reset(reset));
                }
            }

            // Clear loading cursor on new window arrival.
            if self.cursor.exec_cursor_deadline.take().is_some() {
                self.cursor.exec_cursor_show_at = None;
                self.cursor.cursor_status =
                    smithay::input::pointer::CursorImageStatus::default_named();
            }
            if !matches!(placement, Placement::Adopted) {
                // Cache the auto-placed (pre-fit/-fullscreen) rect.
                // `fit_window_snapped` overwrites with the post-fit
                // rect; non-snapped fit and fullscreen keep this.
                // Skipped for an adopted window: its settled rect is
                // the body size the client hasn't acked yet, so it
                // establishes a stable rect on its next settle.
                self.refresh_stable_snap_rect(&StageWindow::Client(window.clone()));
                // The resize settled: its size — and any top/left reposition above
                // — is durable, so persist it on the session-store debounce.
                self.session_store_mark_dirty();
                // Scale+fade the window in. A window opening straight
                // into fullscreen/fit runs both in this same commit,
                // so this entry is never drawn: the geometry entry
                // below takes its fade over and plays it at the
                // destination rect instead.
                self.start_window_open_animation(window);

                self.apply_queued_geometry_request(root);
            }
        }

        // A pass the tail above didn't finish keeps the window awaiting
        // placement: a zero-size commit, or a `size` rule's roundtrip. Not keyed
        // on `size_forced`, which stays set through the follow-up pass that does
        // finish.
        if !has_size || matches!(placement, Placement::SizeForced) {
            self.map_pending.insert(root.clone(), pending);
        }
    }

    /// Resolve `root`'s window rules from its app_id and title, storing a match
    /// on the surface. Also reports whether an earlier pass had already stored
    /// one.
    fn resolve_and_store_rule(&self, root: &WlSurface) -> (Option<AppliedWindowRule>, bool) {
        let (app_id, title) = with_states(root, |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|d| d.lock().ok())
                .map(|guard| (guard.app_id.clone(), guard.title.clone()))
                .unwrap_or_default()
        });

        let applied = self.config.resolve_window_rules(
            app_id.as_deref().unwrap_or(""),
            title.as_deref().unwrap_or(""),
        );

        // Rule side-effects may already have run on a previous
        // commit (first commit had zero size; retried).
        let already_applied = with_states(root, |states| {
            states
                .data_map
                .get::<std::sync::Mutex<driftwm::config::AppliedWindowRule>>()
                .is_some()
        });

        if let Some(ref a) = applied {
            let stored = a.clone();
            with_states(root, |states| {
                states
                    .data_map
                    .insert_if_missing_threadsafe(|| std::sync::Mutex::new(stored.clone()));
                *states
                    .data_map
                    .get::<std::sync::Mutex<driftwm::config::AppliedWindowRule>>()
                    .unwrap()
                    .lock()
                    .unwrap() = stored;
            });
        }
        (applied, already_applied)
    }

    /// The decoration mode a mapping window resolves to:
    ///   1. Explicit window rule wins.
    ///   2. Otherwise honor xdg-decoration negotiation.
    ///   3. If client never bound xdg-decoration, default_mode.
    fn map_decoration_mode(
        &self,
        window: &Window,
        rule_explicit: Option<&DecorationMode>,
    ) -> DecorationMode {
        if let Some(m) = rule_explicit {
            m.clone()
        } else if let Some(toplevel) = window.toplevel() {
            use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
            let negotiated = toplevel.with_pending_state(|s| s.decoration_mode);
            let default = &self.config.decorations.default_mode;
            let default_wire = crate::handlers::decoration_mode_to_wire(default);
            // Client accepted what we advertised: keep full
            // DecorationMode (Minimal / None both map to
            // ServerSide on the wire and would otherwise be
            // lost in a round-trip).
            match negotiated {
                None => default.clone(),
                Some(w) if w == default_wire => default.clone(),
                Some(Mode::ServerSide) => driftwm::config::DecorationMode::Server,
                Some(Mode::ClientSide) => driftwm::config::DecorationMode::Client,
                _ => default.clone(),
            }
        } else {
            self.config.decorations.default_mode.clone()
        }
    }

    /// Map `window` pinned to `output`'s screen space, its frame centered on
    /// `rule_position` (relative to the output's center, Y-up; the center
    /// itself when `None`).
    fn pin_new_window(
        &mut self,
        window: &Window,
        output: &Output,
        rule_position: Option<(i32, i32)>,
        size: Size<i32, Logical>,
        chrome: Chrome,
        activate: bool,
    ) {
        let (rx, ry) = rule_position.unwrap_or((0, 0));
        let out_size = crate::state::output_logical_size(output);
        // Clamp the top-left into the output so an off-screen rule
        // `position` (e.g. [1000, 1000] on a 1080p monitor) still
        // lands fully visible. The rule's rect is the visual
        // frame, so that is what gets clamped — clamping the
        // content instead pushes an SSD title bar off the top.
        let frame_top_left =
            driftwm::canvas::rule_to_screen_top_left(rx, ry, chrome.frame_size(size), out_size);
        let screen_pos = crate::state::clamp_pin_frame(
            chrome.content_loc(frame_top_left),
            size,
            out_size,
            chrome,
        );
        // Seed the Space loc to the canvas point this screen
        // position currently maps to; the per-frame loc-sync
        // keeps it correct as the camera moves.
        let (camera, zoom) = {
            let os = crate::state::output_state(output);
            (os.camera, os.zoom)
        };
        let canvas = driftwm::canvas::screen_to_canvas(
            driftwm::canvas::ScreenPos(screen_pos.to_f64()),
            camera,
            zoom,
        )
        .0
        .to_i32_round();
        self.map_window(window.clone(), canvas, false);
        if activate {
            self.activate_riding_batch(window);
        }
        self.stage.set_pin(
            window,
            driftwm::stage::PinnedSite {
                output: output.name(),
                screen_pos,
            },
        );
    }

    /// Where the canvas arm spawns a window, as a content top-left: its rule
    /// `position`, else centered on its parent, else beside a fullscreen window
    /// it would land on, else at the cursor, auto-placed, or the center seed
    /// (per `window_placement`), cascaded off any window already there. Also
    /// returns whether the cursor placed it and whether it went behind a
    /// fullscreen window.
    fn canvas_spawn(
        &self,
        window: &Window,
        rule: Option<&AppliedWindowRule>,
        anchor: Option<&StageWindow>,
        size: Size<i32, Logical>,
        chrome: Chrome,
    ) -> ((i32, i32), bool, bool) {
        let mut at_cursor = false;
        let mut behind_fullscreen = false;
        let pos = if let Some(rule) = rule
            && let Some((x, y)) = rule.position
        {
            let p = driftwm::canvas::rule_to_content(x, y, size, chrome);
            (p.x, p.y)
        } else if let Some(parent_surface) = window.parent_surface()
            && let Some(parent_win) = self.window_for_surface(&parent_surface)
            && let Some(parent_loc) = self.stage.position_of(&parent_win)
        {
            let parent_size = parent_win.geometry().size;
            (
                parent_loc.x + parent_size.w / 2 - size.w / 2,
                parent_loc.y + parent_size.h / 2 - size.h / 2,
            )
        } else {
            // Fullscreen takes precedence over the auto/cursor/
            // center placement handled here: a new window must
            // never land on top of a fullscreen window on its own
            // output.
            let bg_pos = self.fullscreen_background_pos(window, anchor, size, chrome);
            behind_fullscreen = bg_pos.is_some();
            let cursor_pos = if bg_pos.is_none()
                && matches!(
                    self.config.window_placement,
                    driftwm::config::WindowPlacement::Cursor
                ) {
                self.cursor_placement_pos(size, chrome)
            } else {
                None
            };
            at_cursor = cursor_pos.is_some();
            let auto_pos = if bg_pos.is_none()
                && cursor_pos.is_none()
                && matches!(
                    self.config.window_placement,
                    driftwm::config::WindowPlacement::Auto
                ) {
                self.auto_placement_pos(window, anchor, size, chrome)
            } else {
                None
            };
            let placed = bg_pos
                .or(cursor_pos)
                .or(auto_pos)
                .unwrap_or_else(|| self.centre_spawn_pos(size, chrome));
            if behind_fullscreen {
                // Already anchored to the fullscreen window's
                // saved home; cascade would only fight that.
                placed
            } else {
                self.cascade_position(placed, window)
            }
        };
        (pos, at_cursor, behind_fullscreen)
    }

    /// Spawn pos for `placement = "center"`, and where cursor and auto
    /// placement fall back to: center the visual frame on the active output's
    /// align point. Returns a content top-left.
    fn centre_spawn_pos(&self, size: Size<i32, Logical>, chrome: Chrome) -> (i32, i32) {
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
            let cx = (cam.x + align.x / z).round() as i32 - size.w / 2;
            let cy = (cam.y + bar_f / 2.0 + align.y / z).round() as i32 - size.h / 2;
            (cx, cy)
        } else {
            (0, 0)
        }
    }

    /// The configure a placement pass ends on, carrying everything it resolved
    /// for the client in one batch.
    fn send_map_configure(
        &self,
        toplevel: &ToplevelSurface,
        effective: &DecorationMode,
        rule_forces_mode: bool,
        is_widget: bool,
        size: Size<i32, Logical>,
    ) {
        // Only overwrite wire mode when a rule forces it;
        // otherwise the client's negotiated choice stands.
        if rule_forces_mode {
            let wire = crate::handlers::decoration_mode_to_wire(effective);
            toplevel.with_pending_state(|state| {
                state.decoration_mode = Some(wire);
            });
        }

        // Sync Tiled hint. Skip for widgets (explicit
        // pos/size) and `None` mode (truly bare); otherwise
        // Tiled tells GTK et al. to drop their own shadow /
        // rounded corners since we draw uniform chrome.
        let skip_tiled = is_widget || matches!(effective, driftwm::config::DecorationMode::None);
        if skip_tiled {
            crate::handlers::unset_tiled_states(toplevel);
        } else {
            crate::handlers::set_tiled_states(toplevel);
            // Send size alongside Tiled. SCTK (Alacritty)
            // reads "Tiled + size=None" as "stay at current
            // tile size" rather than "pick preferred";
            // libadwaita can desync geometry from buffer size
            // across the flip. Skip if already sized to
            // avoid clobbering a rule-forced size or an
            // ack'd configure.
            let already_sized = toplevel.with_pending_state(|s| s.size.is_some());
            if !already_sized {
                let current_size = size;
                toplevel.with_pending_state(|state| {
                    state.size = Some(current_size);
                });
            }
        }

        toplevel.send_configure();
    }
}

/// Whether a window's map hands it the focus: its activation, the raise or
/// camera flight onto it, and the reveal of a deferred adopt. Never a widget's;
/// `focus_on_open = false` maps the window without focus or camera movement,
/// and it still takes focus later through normal interaction (hover with
/// focus-follows-mouse, or a click). A queued fullscreen or maximize, and an
/// adopt into a focused stand-in's slot, take the focus regardless.
pub(super) fn focuses_on_map(rule: Option<&AppliedWindowRule>) -> bool {
    rule.is_none_or(|r| !r.widget && r.focus_on_open != Some(false))
}
