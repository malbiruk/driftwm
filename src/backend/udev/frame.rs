use std::collections::HashMap;
use std::time::Duration;

use smithay::{
    backend::drm::{
        DrmNode,
        compositor::{FrameError, FrameFlags, PrimaryPlaneElement},
    },
    output::Output,
    reexports::calloop::timer::{TimeoutAction, Timer},
};

use crate::backend::Backend;
use crate::state::{CrtcKey, DriftWm};

use super::fence::wait_for_fence;
use super::gpu::is_primary_device;
use super::modes::{apply_pending_mode_changes, collect_all_head_states};
use super::recovery::{flip_rejected, on_frame_failure, rebuild_surface_compositor};
use super::{DeviceData, DeviceGfx, SurfaceData, UdevDevice};

/// Tick animations once for all outputs, mark dirty CRTCs, then render.
///
/// Clones each device's `Rc` handle out of `data.udev_devices` first so a
/// borrow stays independent of mutations on `data`. Global per-frame work
/// (DPMS drain, mode changes, foreign-toplevel + output-management refresh)
/// runs once and is routed to the owning device; dirty-marking and rendering
/// iterate every device.
pub(crate) fn render_if_needed(data: &mut DriftWm) {
    // Fast path: nothing needs attention — skip all work when idle
    // A lock frame composes no background, so its chunks never resolve under it.
    let any_chunked_pending = !data.session_lock.renders_lock_frame()
        && (data
            .render
            .cached_tile_chunks
            .values()
            .any(|c| c.has_pending_loads())
            || data
                .render
                .cached_shader_chunks
                .values()
                .any(|c| c.has_pending_bakes()));
    if data.redraws_needed.is_empty()
        && !data.has_active_animations()
        && !data.background_animation_due_any()
        && !data.output_config_dirty
        && data.pending_dpms.is_empty()
        && !any_chunked_pending
    {
        // A capped animated background still needs a wake-up for its next
        // tick: no event fires on an idle desktop, and without this the
        // animation would only advance alongside other redraws (stutter).
        let fps = data.config.background.animate_fps;
        let eligible: Vec<String> = data.background_render_eligible_output_names().collect();
        if data.render.background_is_animated
            && fps > 0
            && !data.render.background_tick_armed
            && !eligible.is_empty()
        {
            let interval = Duration::from_secs_f64(1.0 / fps as f64);
            // Wake for the soonest-due eligible output; stamps are per-output.
            // The stamp of an output that stopped rendering its background —
            // DPMS-off, or fullscreen with the canvas concealed — goes stale
            // forever; excluding it here keeps a long-dead stamp from
            // collapsing this to the 1ms floor and busy-rescheduling.
            let elapsed = data
                .render
                .background_last_animate
                .iter()
                .filter(|(name, _)| eligible.contains(name))
                .map(|(_, t)| t.elapsed())
                .max()
                .unwrap_or(interval);
            let wait = interval
                .saturating_sub(elapsed)
                .max(Duration::from_millis(1));
            if data
                .loop_handle
                .insert_source(Timer::from_duration(wait), |_, _, data: &mut DriftWm| {
                    data.render.background_tick_armed = false;
                    render_if_needed(data);
                    TimeoutAction::Drop
                })
                .is_ok()
            {
                data.render.background_tick_armed = true;
            }
        }
        return;
    }

    // Free capture textures left by finished screenshot/screencast clients
    // (kept warm while one renders into them). Only fires on render-active
    // cycles, so a fully-idle stop frees on next activity — memory, not battery.
    data.render
        .evict_idle_capture_state(crate::state::monotonic_now());

    // Clone the device handles out so each borrow is independent of `data`.
    let devices: Vec<UdevDevice> = data.udev_devices.values().cloned().collect();
    if devices.is_empty() {
        return;
    }

    // 1. Tick animations once for all outputs (before device borrows)
    data.tick_all_animations();

    // After the tick, so a camera warp's motion and any cursor change it
    // implies go into this frame.
    data.refresh_pointer_focus();

    // Skip all rendering while every device is paused (VT switch away). The
    // drains below would otherwise consume DPMS, mode and output-config
    // requests that only an active device can apply.
    if !devices
        .iter()
        .any(|device| device.0.borrow().drm.is_active())
    {
        return;
    }

    // 2. Drain pending DPMS transitions before animation marking so DPMS-off
    //    outputs don't get re-dirtied below. Each output lives on exactly one
    //    device, so find the surface across all devices.
    if !data.pending_dpms.is_empty() {
        let pending: Vec<(Output, bool)> = data.pending_dpms.drain().collect();
        for (output, on) in &pending {
            let mut handled = false;
            for device in &devices {
                let mut dev = device.0.borrow_mut();
                let kms_node = dev.kms_node;
                let Some((&crtc, surface)) =
                    dev.surfaces.iter_mut().find(|(_, s)| s.output == *output)
                else {
                    continue;
                };
                let key: CrtcKey = (kms_node, crtc);
                handled = true;
                if *on {
                    data.redraws_needed.insert(output.clone());
                } else {
                    let cleared = surface.compositor.clear();
                    match cleared {
                        Ok(()) => {
                            // Only now is the panel dark and idle: smithay drops its
                            // `pending_frame` inside a successful `clear`, so it holds
                            // no flip in flight. The kernel can still deliver the
                            // completion of one it forgot; the VBlank handler's DPMS
                            // gate keeps that from rendering. Forgetting a flight that
                            // is still in the air would let the render gate re-enter
                            // `render_frame` inside the in-flight window and credit
                            // the next VBlank to the wrong frame.
                            surface.direct_scanout = false;
                            data.redraws_needed.remove(output);
                            data.frames_pending.remove(&key);
                            data.rejected_flip_retried.remove(&key);
                            if let Some(token) = data.estimated_vblank_timers.remove(&key) {
                                data.loop_handle.remove(token);
                            }
                            // A dark panel satisfies the lock as well as a lock frame
                            // does, and this output will never render again while it
                            // is off — so an awaited one has to report in here or the
                            // confirmation waits out the whole timeout for a frame
                            // that cannot come.
                            data.forget_lock_frame(key);
                            data.stop_awaiting_lock_frame(output);
                        }
                        // The panel may still be lit on whatever it last scanned
                        // out, which on the backstop path is precisely the frame
                        // that was never a lock frame — confirming here would put
                        // the desktop behind a `locked` event.
                        Err(e) => {
                            tracing::error!(
                                "DPMS off: compositor.clear failed for '{}': {e:?} — leaving it \
                                 lit and awaiting a lock frame",
                                output.name()
                            );
                            // Recording an output as off when its panel is still lit
                            // would freeze it out of the render gate forever. Put the
                            // bookkeeping back on reality so the output keeps
                            // rendering; the `refresh` below then tells the client
                            // the output is still on. Only a lock retries from here —
                            // its backstop asks again next pass (and skips outputs
                            // already marked off, which is the other reason to undo
                            // the mark). An ordinary `wlopm --off` gets this error
                            // and nothing more.
                            data.dpms_off_outputs.remove(output);
                            data.redraws_needed.insert(output.clone());
                        }
                    }
                }
                break;
            }
            if !handled {
                // No surface left to apply the transition to, and no later pass
                // will find one — the request is simply lost. A lock is
                // unaffected: an output goes surface-less by being removed, and
                // removal already drops it from the awaited set.
                tracing::warn!(
                    "DPMS {}: no DRM surface for '{}', dropping the transition",
                    if *on { "on" } else { "off" },
                    output.name()
                );
            }
        }
        // Broadcast mode events for client-initiated changes (already sent
        // inline) plus anything else that drifted; idempotent.
        driftwm::protocols::output_power::OutputPowerState::refresh(data);
    }

    // 3. Mark outputs dirty for per-output animations / pending chunk uploads,
    //    across every active device.
    let renders_lock_frame = data.session_lock.renders_lock_frame();
    for device in &devices {
        let dev = device.0.borrow();
        if !dev.drm.is_active() {
            continue;
        }
        for surface in dev.surfaces.values() {
            if data.dpms_off_outputs.contains(&surface.output)
                || data.disabled_outputs.contains_key(&surface.output.name())
            {
                continue;
            }
            if data.output_has_active_animations(&surface.output) {
                data.redraws_needed.insert(surface.output.clone());
            }
            // Chunked-bg with tiles still to upload: keep firing frames until the
            // visible set fully resolves. Otherwise the loop idles after pan
            // stops and blurry chunks stay covered by the fallback plane until
            // unrelated damage (cursor, animation, client commit) wakes us.
            if !renders_lock_frame
                && let Some(cache) = data.render.cached_tile_chunks.get(&surface.output.name())
                && cache.has_pending_loads()
            {
                data.redraws_needed.insert(surface.output.clone());
            }
            // Same for chunked shader-bake: refine sharp chunks after pan stops.
            if !renders_lock_frame
                && let Some(cache) = data.render.cached_shader_chunks.get(&surface.output.name())
                && cache.has_pending_bakes()
            {
                data.redraws_needed.insert(surface.output.clone());
            }
        }
    }

    // Global animations (key repeat, cursor) → every output.
    if data.held_action.is_some()
        || data.cursor.exec_cursor_show_at.is_some()
        || data.cursor.exec_cursor_deadline.is_some()
        || data.cursor_is_animated()
    {
        data.mark_all_dirty();
    } else if data.render.background_is_animated {
        // An output whose fullscreen window conceals the canvas skips the
        // background entirely, so an animated bg gives it nothing to redraw —
        // marking it just burns battery. A translucent fullscreen window
        // conceals nothing, so its output keeps ticking.
        let dirty: Vec<_> = data
            .background_render_eligible_outputs()
            .filter(|o| data.background_animation_due(&o.name()))
            .cloned()
            .collect();
        data.redraws_needed.extend(dirty);
    }

    // 4. Foreign toplevel refresh (once per frame, not per-output)
    crate::render::refresh_foreign_toplevels(data);
    crate::render::refresh_ext_workspaces(data);

    // 4a. Drain queued mode changes before re-notifying clients so the
    // re-broadcast reflects the new mode state. Mode changes come from
    // wlr-output-management Apply or config reload. Each device claims the
    // entries for outputs it owns and hands the rest back; anything left
    // after every device had a look targets a gone output.
    // A disabled head has no scanout, so its intent waits (reload queues by name
    // without knowing which heads are off) until the drain after re-enable. Only
    // drain when one targets an enabled head, or a waiting intent spins this loop.
    if data
        .pending_mode_changes
        .keys()
        .any(|name| !data.disabled_outputs.contains_key(name))
    {
        let (waiting, mut pending): (HashMap<_, _>, HashMap<_, _>) =
            std::mem::take(&mut data.pending_mode_changes)
                .into_iter()
                .partition(|(name, _)| data.disabled_outputs.contains_key(name));
        data.pending_mode_changes = waiting;
        for device in &devices {
            if pending.is_empty() {
                break;
            }
            let mut dev = device.0.borrow_mut();
            let DeviceData { drm, surfaces, .. } = &mut *dev;
            pending = apply_pending_mode_changes(drm, surfaces, data, pending);
        }
        for (name, _) in pending {
            tracing::warn!("Mode change for '{name}' dropped: output no longer present");
        }
        data.reseat_waiting_pins();
    }

    // 4b. Re-notify output management clients after apply_output_config,
    //     aggregating heads across every device.
    if data.output_config_dirty {
        data.output_config_dirty = false;
        let head_state = collect_all_head_states(data);
        driftwm::protocols::output_management::notify_changes::<DriftWm>(
            &mut data.output_management_state,
            head_state,
        );
    }

    // 5. Render outputs that need it, per device.
    for device in &devices {
        let mut dev = device.0.borrow_mut();
        let DeviceData {
            kms_node,
            drm,
            gfx,
            surfaces,
            ..
        } = &mut *dev;
        if !drm.is_active() {
            continue;
        }
        let Some(DeviceGfx {
            gbm,
            render_node,
            scanout_node,
            render_formats,
        }) = gfx.as_ref()
        else {
            continue;
        };
        let (kms_node, render_node) = (*kms_node, *render_node);
        let own_outputs = surfaces.len();
        for (&crtc, surface) in surfaces.iter_mut() {
            let key: CrtcKey = (kms_node, crtc);
            if data.dpms_off_outputs.contains(&surface.output)
                || data.disabled_outputs.contains_key(&surface.output.name())
            {
                data.redraws_needed.remove(&surface.output);
                continue;
            }
            if surface.rebuild_requested {
                if !data.frames_pending.contains(&key)
                    && rebuild_surface_compositor(
                        data,
                        drm,
                        gbm,
                        render_formats,
                        *scanout_node,
                        kms_node,
                        crtc,
                        surface,
                    )
                {
                    // The rebuild's first commit is the new modeset; let the
                    // next pass render it rather than racing the staged state.
                    continue;
                }
                // Give the rebuild up for now (dead connector, allocation
                // failure); the failure ladder re-arms it after a cool-down.
                surface.rebuild_requested = false;
                surface.frame_failures = 0;
            }
            // An armed estimated-VBlank timer counts as waiting, like frames_pending:
            // re-rendering before either resolves spins render_frame past refresh rate.
            if data.redraws_needed.contains(&surface.output)
                && !data.frames_pending.contains(&key)
                && !data.estimated_vblank_timers.contains_key(&key)
            {
                let shared_staging =
                    shares_staging_buffer(data, kms_node, render_node, own_outputs);
                render_frame(data, surface, key, render_node, shared_staging);
            }
        }
    }
}

/// Whether this frame composites on one GPU and scans out on another.
pub(super) fn cross_gpu_frame(data: &DriftWm, render_node: DrmNode) -> bool {
    matches!(
        data.backend.as_ref(),
        Some(Backend::Udev(udev)) if udev.primary_render_node != render_node
    )
}

/// Whether another output may draw through the staging buffer this frame's
/// PRIME copy reads. The buffer is cached per (render node, target node) pair
/// and nothing orders the next draw after the previous copy's read, so every
/// output on the node counts whatever its size or state: over-counting only adds
/// a wait. A lone output is exempt: its next frame follows its own flip, which
/// waits for the copy's fence. `own_outputs` is the caller's device's surface
/// count, passed in because that device is already borrowed.
pub(super) fn shares_staging_buffer(
    data: &DriftWm,
    kms_node: DrmNode,
    render_node: DrmNode,
    own_outputs: usize,
) -> bool {
    if !cross_gpu_frame(data, render_node) {
        return false;
    }
    let others: usize = data
        .udev_devices
        .iter()
        .filter(|(node, _)| **node != kms_node)
        .map(|(_, device)| {
            let dev = device.0.borrow();
            match dev.gfx.as_ref() {
                Some(gfx) if gfx.render_node == render_node => dev.surfaces.len(),
                _ => 0,
            }
        })
        .sum();
    own_outputs + others > 1
}

/// Render a single frame and queue it to the DRM compositor. `render_node` is
/// the owning device's render node, deciding same-GPU vs cross-GPU rendering.
/// `shared_staging` (see `shares_staging_buffer`) says the frame's PRIME copy
/// shares smithay's staging buffer and must be waited for.
pub(super) fn render_frame(
    data: &mut DriftWm,
    surface: &mut SurfaceData,
    key: CrtcKey,
    render_node: DrmNode,
    shared_staging: bool,
) {
    render_frame_inner(data, surface, key, render_node, shared_staging);
    // Read by the compositing code to skip blur; must not leak into
    // primary-GPU-only renders (IPC screenshots) that run between frames.
    set_frame_cross_gpu(data, false);
}

/// Mark the frame being drawn as cross-GPU or not, for the compositing code
/// (`frame_is_cross_gpu`, blur) and for bridged draws (`CROSS_GPU_FRAME`,
/// their damage quad).
fn set_frame_cross_gpu(data: &mut DriftWm, cross_gpu: bool) {
    data.render.frame_is_cross_gpu = cross_gpu;
    crate::render::CROSS_GPU_FRAME.set(cross_gpu);
}

fn render_frame_inner(
    data: &mut DriftWm,
    surface: &mut SurfaceData,
    key: CrtcKey,
    render_node: DrmNode,
    shared_staging: bool,
) {
    #[cfg(feature = "profile-with-tracy")]
    let _span = tracy_client::span!("udev::render_frame");

    // The output handle is ref-counted; owning a clone keeps the rest of the
    // function free to mutate `surface` (the failure ladder writes
    // `frame_failures` / `rebuild_requested` there).
    let output = surface.output.clone();
    let output = &output;

    #[cfg(feature = "profile-with-tracy")]
    {
        static COMMITS_PLOT: std::sync::OnceLock<tracy_client::PlotName> =
            std::sync::OnceLock::new();
        let commits = COMMITS_PLOT
            .get_or_init(|| tracy_client::PlotName::new_leak("frame.commits".to_string()));
        if let Some(client) = tracy_client::Client::running() {
            client.plot(*commits, data.commits_since_render as f64);
        }
    }
    data.commits_since_render = 0;

    // Chokepoint for queue_frame: smithay treats a queue after clear() as a
    // DPMS re-enable, so a disabled head must not get past this.
    if data.disabled_outputs.contains_key(&output.name()) {
        data.redraws_needed.remove(output);
        return;
    }
    data.redraws_needed.remove(output);

    // Flush Wayland clients
    data.display_handle.flush_clients().ok();

    let (camera_moved, zoom_changed, bg_animated) =
        crate::render::prepare_background_frame(data, output, std::time::Instant::now());

    // Force full redraw when viewport shifts — DrmCompositor's damage tracker
    // doesn't know all elements moved, so without this we get partial-update artifacts.
    if camera_moved || zoom_changed {
        surface.compositor.reset_buffer_ages();
    }

    // Force full redraw when animated background is visible through transparent windows.
    // smithay's buffer-age optimisation skips recompositing windows whose surface content
    // didn't change — but transparent windows show the background through them, so when
    // the background shader advances a frame the stale composited result is reused and
    // the background appears "frozen" inside those windows.
    // Fix: reset buffer ages so every pixel is redrawn from scratch this frame.
    // Only on frames where the animation actually advanced — between capped
    // ticks the composited result is intentionally reused.
    if bg_animated && !data.session_lock.renders_lock_frame() {
        let focused = data.focus_root_window();
        let has_transparent = data
            .stage
            .windows()
            .filter_map(|w| w.client())
            .any(|w| data.effective_opacity_of(w, focused.as_ref()) < 1.0);
        if has_transparent {
            surface.compositor.reset_buffer_ages();
        }
    }

    // Read before the backend is taken out below.
    let on_primary_device = is_primary_device(data, key.0);

    // Take the backend out to split the borrow from state, then grab a
    // MultiRenderer for the whole frame. Same GPU: plain single_renderer.
    // Output on another GPU: render on the primary, copy to the scanout GPU
    // in the compositor's framebuffer format (implicit PRIME).
    let mut backend = data.backend.take().unwrap();
    let Backend::Udev(udev) = &mut backend else {
        data.backend = Some(backend);
        return;
    };
    set_frame_cross_gpu(data, render_node != udev.primary_render_node);
    let renderer = if render_node == udev.primary_render_node {
        udev.gpu_manager.single_renderer(&udev.primary_render_node)
    } else {
        udev.gpu_manager.renderer(
            &udev.primary_render_node,
            &render_node,
            surface.compositor.format(),
        )
    };
    let mut renderer = match renderer {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("Failed to acquire renderer for {render_node}: {e:?}");
            data.backend = Some(backend);
            queue_estimated_vblank_timer(data, output, key);
            return;
        }
    };

    // Build cursor + compose frame
    let cursor_alpha = if data.active_output().as_ref() == Some(output) {
        1.0
    } else if data.is_output_fullscreen(output)
        || data.is_fullscreen()
        || data.session_lock.is_locked()
    {
        // The ghost cursor shows where the pointer sits on the shared canvas,
        // which only applies between canvas viewports. A fullscreen output is
        // not one — don't ghost the pointer onto a fullscreen output's window,
        // nor project a fullscreen output's pointer onto other monitors. Nor is
        // a locked one: the pointer's location is then screen-space on the
        // active output alone, and means nothing on any other.
        0.0
    } else {
        data.config.inactive_cursor_opacity as f32
    };
    #[cfg(feature = "profile-with-tracy")]
    let _cursor_span = tracy_client::span!("udev::build_cursor_elements");
    // The cursor tracks the live camera, not `world_view` — see its doc for why
    // the two can differ during a fullscreen entry.
    let (cursor_camera, cursor_zoom) = {
        let os = crate::state::output_state(output);
        (os.camera, os.zoom)
    };
    let cursor_elements = crate::render::build_cursor_elements(
        data,
        &mut renderer,
        output,
        cursor_camera,
        cursor_zoom,
        output.current_scale().fractional_scale(),
        cursor_alpha,
    );
    #[cfg(feature = "profile-with-tracy")]
    drop(_cursor_span);
    // Read the same predicate `compose_frame` is about to branch on, so the
    // bookkeeping below can never disagree with what was actually painted.
    let lock_frame = data.session_lock.renders_lock_frame();
    let elements = crate::render::compose_frame(data, &mut renderer, output, cursor_elements);

    // Overlay planes are left off — they cause hard-to-diagnose flicker on some
    // hardware. disable_hardware_cursor composites the cursor into the frame instead
    // of using the KMS cursor plane: a workaround for NVIDIA, where a system-memory
    // cursor buffer can't be scanned out (stutter/tearing), while keeping direct
    // scanout for fullscreen apps.
    //
    // Also skip cursor plane scanout when the cursor is dimmed: smithay's cursor plane
    // cache is keyed by element id + commit and ignores alpha, so a 1.0 → <1.0 change
    // reuses the previously-drawn opaque buffer. GPU compositing reapplies alpha.
    let conceals_canvas = data.fullscreen_conceals_canvas(output);
    if !conceals_canvas {
        surface.scanout_refused = false;
    }
    let fullscreen_window_drawn = !data.visually_fullscreen_windows_on(output).is_empty();
    let overlay_layer_mapped = smithay::desktop::layer_map_for_output(output)
        .layers_on(smithay::wayland::shell::wlr_layer::Layer::Overlay)
        .any(crate::state::layer_is_mapped);
    let modeset_pending = surface.compositor.surface().commit_pending();
    let mut frame_flags = primary_plane_flags(
        data.config.backend.disable_direct_scanout,
        conceals_canvas,
        fullscreen_window_drawn,
        overlay_layer_mapped,
        lock_frame,
        surface.scanout_refused,
        modeset_pending,
    );
    if cursor_alpha >= 1.0 && !data.config.backend.disable_hardware_cursor {
        frame_flags |= FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
    }

    // Render via DRM compositor (latency-sensitive — do first)
    #[cfg(feature = "profile-with-tracy")]
    let _composite_span = tracy_client::span!("udev::compositor_render_frame");
    let render_result = surface.compositor.render_frame(
        &mut renderer,
        &elements,
        [0.0f32, 0.0, 0.0, 1.0],
        frame_flags,
    );
    #[cfg(feature = "profile-with-tracy")]
    drop(_composite_span);

    // CPU-wait on the GPU fence when KMS can't gate the flip on it
    // (typical on NVIDIA — EGL fence isn't exportable as IN_FENCE_FD).
    // Config flag forces the wait even when smithay says it's not needed;
    // `shared_staging` needs it because the next output's frame may reuse this
    // one's intermediate copy buffer before the copy finishes reading it.
    if let Ok(ref rr) = render_result
        && (rr.needs_sync() || data.config.backend.wait_for_frame_completion || shared_staging)
        && let PrimaryPlaneElement::Swapchain(ref element) = rr.primary_element
    {
        // `has_fence` distinguishes a real wait from the fenceless case, which
        // reports needs_sync but blocks on nothing — without it a smoke test
        // reads a permanent no-op as "the path is exercised".
        tracing::debug!(
            "Fence wait: needs_sync={}, force={}, shared_staging={}, has_fence={}",
            rr.needs_sync(),
            data.config.backend.wait_for_frame_completion,
            shared_staging,
            element.sync.contains_fence(),
        );
        wait_for_fence(data, key, &element.sync, output);
    }

    // A frame that fails counts too: smithay already took its damage, so no later
    // frame tells of it.
    let mut changed = true;
    match render_result {
        Ok(render_result) => {
            let client_buffer_on_primary = matches!(
                render_result.primary_element,
                PrimaryPlaneElement::Element(_)
            );
            crate::render::update_primary_scanout_output(data, output, &render_result.states);
            // Composited for one modeset frame only; feedback now would reallocate clients twice.
            if !modeset_pending && let Some(surface_feedback) = surface.dmabuf_feedback.as_ref() {
                crate::render::send_dmabuf_feedbacks(
                    data,
                    output,
                    surface_feedback,
                    &render_result.states,
                );
            }
            let feedback =
                crate::render::take_presentation_feedback(data, output, &render_result.states);
            let queue_result = {
                #[cfg(feature = "profile-with-tracy")]
                let _span = tracy_client::span!("udev::queue_frame");
                surface.compositor.queue_frame(feedback)
            };
            match queue_result {
                Ok(()) => {
                    surface.frame_failures = 0;
                    surface.gate_left_open = false;
                    surface.direct_scanout = client_buffer_on_primary;
                    data.frames_pending.insert(key);
                    data.rejected_flip_retried.remove(&key);
                    if lock_frame {
                        data.lock_frame_queued.insert(key);
                    } else {
                        data.lock_frame_queued.remove(&key);
                    }
                }
                Err(FrameError::EmptyFrame) => {
                    // No page flip - no real VBlank to wake us: a timer set after the
                    // captures does.
                    //
                    // Nothing was queued, so whatever is scanned out stays — and
                    // if that was already a lock frame, this output owes nothing
                    // more. Load-bearing, not belt-and-braces: an output with no
                    // lock surface of its own paints black in both lock states,
                    // so the redraw that seeds the wait produces no damage, no
                    // flip and therefore no VBlank, ever. Reading
                    // `lock_frame_on_screen` is only sound because the render
                    // gate keeps `render_frame` out of the in-flight window, so
                    // smithay's `pending_frame` is `None` at every reachable
                    // `EmptyFrame` — an invariant of the gate, not of
                    // `EmptyFrame`, and it stops holding if triple-buffering
                    // relaxes the gate.
                    changed = false;
                    surface.direct_scanout = client_buffer_on_primary;
                    if lock_frame && data.lock_frame_on_screen.contains(&key) {
                        data.stop_awaiting_lock_frame(output);
                    }
                }
                Err(e) => {
                    tracing::warn!("Failed to queue frame: {e:?}");
                    surface.direct_scanout = false;
                    if client_buffer_on_primary {
                        surface.scanout_refused = true;
                        tracing::warn!(
                            "output {}: the kernel refused a client buffer on the primary plane; \
                             its fullscreen window is composited from here on",
                            output.name()
                        );
                        // The composited frame is what unfreezes the output, so it
                        // comes at the next refresh even when the one-retry bound
                        // for rejected flips is already spent.
                        data.redraws_needed.insert(output.clone());
                    }
                    if flip_rejected(&e) {
                        // Smithay advanced its damage and buffer ages before the
                        // commit failed and nothing rewinds them, so this frame's
                        // damage is lost unless the next one repaints everything.
                        //
                        // The result still holds the failed swapchain slot, and a
                        // held slot is evicted rather than reset to age 0, which
                        // would allocate a new buffer on every failure.
                        drop(render_result);
                        surface.compositor.reset_buffer_ages();
                        if data.rejected_flip_retried.insert(key) {
                            data.redraws_needed.insert(output.clone());
                        }
                    }
                    retry_dropped_lock_frame(data, output);
                    queue_estimated_vblank_timer(data, output, key);
                    if !on_primary_device {
                        on_frame_failure(data, surface);
                    }
                }
            }
        }
        Err(e) => {
            tracing::warn!("Render frame error: {e:?}");
            surface.direct_scanout = false;
            retry_dropped_lock_frame(data, output);
            queue_estimated_vblank_timer(data, output, key);
            if !on_primary_device {
                on_frame_failure(data, surface);
            }
        }
    }

    if changed {
        data.screencopy_state.output_changed(output);
    }

    // Fulfill capture requests after main render
    #[cfg(feature = "profile-with-tracy")]
    let _captures_span = tracy_client::span!("udev::captures");
    // Captures always run on the primary GPU: on a cross-GPU MultiRenderer,
    // bind/create_buffer target the scanout GPU, which can't bind client
    // buffers allocated on the render GPU, and cached capture textures would
    // hop between GL contexts.
    let mut filled_change = false;
    if data.render.frame_is_cross_gpu {
        // The elements above are typed to the cross-GPU renderer, whose
        // bind/create_buffer target the scanout GPU — which can't bind client
        // buffers allocated on the render GPU. They still tell what changed,
        // so the parked output captures are judged on them; the output is
        // recomposed on a primary-only renderer only for a capture of it that
        // was promoted or is a session's first, or a wlr copy, and a window
        // capture needs that renderer alone.
        crate::render::promote_output_captures(data, output, &elements);
        drop(elements);
        drop(renderer);
        let work = crate::render::capture_work_pending(data, output);
        if work.output || work.toplevel {
            set_frame_cross_gpu(data, false);
            match udev.gpu_manager.single_renderer(&udev.primary_render_node) {
                Ok(mut primary) => {
                    if work.output {
                        let cursor = crate::render::build_cursor_elements(
                            data,
                            &mut primary,
                            output,
                            cursor_camera,
                            cursor_zoom,
                            output.current_scale().fractional_scale(),
                            cursor_alpha,
                        );
                        let elements =
                            crate::render::compose_frame(data, &mut primary, output, cursor);
                        filled_change =
                            crate::render::render_screencopy(data, &mut primary, output, &elements);
                        crate::render::render_capture_frames(data, &mut primary, output, &elements);
                    }
                    crate::render::render_toplevel_captures(data, &mut primary, output);
                }
                Err(e) => tracing::warn!("Capture skipped, primary renderer unavailable: {e:?}"),
            }
        }
    } else {
        filled_change = run_captures(data, &mut renderer, output, &elements);
        drop(elements);
        drop(renderer);
    }
    #[cfg(feature = "profile-with-tracy")]
    drop(_captures_span);

    // The renderer (borrowing the backend's GPU manager) is gone by now; put
    // the backend back on state.
    data.backend = Some(backend);
    if !changed {
        if filled_change && !surface.gate_left_open {
            // The pass was a recorder's, so a commit that follows needn't wait.
            surface.gate_left_open = true;
            wake_after_refresh(data, output);
        } else {
            // Closes the render gate for a refresh period; otherwise a
            // dirty-but-unchanged output spins render_frame.
            queue_estimated_vblank_timer(data, output, key);
        }
    }
    finish_frame(data, output);

    #[cfg(feature = "profile-with-tracy")]
    {
        drop(_span);
        tracy_client::Client::running().map(|c| c.frame_mark());
    }
}

/// Returns what `render_screencopy` does.
fn run_captures<R: crate::render::DriftRenderer>(
    data: &mut DriftWm,
    renderer: &mut R,
    output: &Output,
    elements: &[crate::render::OutputRenderElements<R>],
) -> bool
where
    crate::render::OutputRenderElements<R>: smithay::backend::renderer::element::RenderElement<R>,
{
    let filled_change = crate::render::render_screencopy(data, renderer, output, elements);
    crate::render::promote_output_captures(data, output, elements);
    crate::render::render_capture_frames(data, renderer, output, elements);
    crate::render::render_toplevel_captures(data, renderer, output);
    filled_change
}

/// Bookkeeping after a frame's GPU work is done and the backend is back on
/// state.
fn finish_frame(data: &mut DriftWm, output: &Output) {
    // Record camera+zoom for next-frame change detection
    {
        let (camera, zoom) = data.world_view(output);
        let mut os = crate::state::output_state(output);
        os.last_rendered_camera = camera;
        os.last_rendered_zoom = zoom;
    }
    data.write_state_file_if_dirty();

    // Post-render
    #[cfg(feature = "profile-with-tracy")]
    let _post_span = tracy_client::span!("udev::post_render");
    crate::render::post_render(data, output);
    data.display_handle.flush_clients().ok();
    #[cfg(feature = "profile-with-tracy")]
    drop(_post_span);
}

/// A frame that never reached the screen leaves `redraws_needed` already drained
/// (`render_frame` removes the entry before compositing), so nothing retries it.
/// While the output still owes a lock frame that would stall the confirmation to
/// the timeout — re-arm it so the post-dispatch `render_if_needed` in `main`
/// composites again (the estimated-VBlank timer only supplies the wake-up; its
/// callback does nothing but drop its own token). Scoped to the awaiting case;
/// outside it only a rejected flip is retried, once per CRTC until a flip lands.
fn retry_dropped_lock_frame(data: &mut DriftWm, output: &Output) {
    if data.is_awaiting_lock_frame(output) {
        data.redraws_needed.insert(output.clone());
    }
}

/// The primary-plane flags of a frame: a client buffer may go on the plane only
/// for a fullscreen window that conceals the canvas, outside a lock frame, while
/// the output has no refusal on record, and never on a frame that carries a
/// pending modeset. smithay tests that frame's plane assignment without allowing
/// the modeset, so the test fails, and it keeps the buffer marked as failed for
/// as long as the buffer's properties stay the same. Both flags or neither:
/// smithay tries no plane unless the set holds one of its `ALLOW_SCANOUT` flags,
/// which `_ANY` is not, and `_ANY` lets a buffer differ from the swapchain format.
///
/// smithay tries whichever element is left last. Under a cover that draws no
/// client window (a suspended stand-in, or a frozen picture whose window is gone)
/// that is an overlay surface or a cursor, and an opaque overlay surface covering
/// the output takes the window's place. So the cover has to be a drawn client
/// window, and no overlay-layer surface may be mapped on the output.
fn primary_plane_flags(
    disabled: bool,
    fullscreen_conceals_canvas: bool,
    fullscreen_window_drawn: bool,
    overlay_layer_mapped: bool,
    lock_frame: bool,
    refused: bool,
    modeset_pending: bool,
) -> FrameFlags {
    if !disabled
        && fullscreen_conceals_canvas
        && fullscreen_window_drawn
        && !overlay_layer_mapped
        && !lock_frame
        && !refused
        && !modeset_pending
    {
        FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY
    } else {
        FrameFlags::empty()
    }
}

/// Wake the VBlank-driven loop at ~one refresh period when queue_frame returned
/// EmptyFrame, so ongoing animations keep ticking. Idempotent per CRTC.
fn queue_estimated_vblank_timer(data: &mut DriftWm, output: &Output, key: CrtcKey) {
    if data.estimated_vblank_timers.contains_key(&key) {
        return;
    }
    let timer = Timer::from_duration(crate::state::output_refresh_interval(output));
    match data
        .loop_handle
        .insert_source(timer, move |_, _, data: &mut DriftWm| {
            data.estimated_vblank_timers.remove(&key);
            TimeoutAction::Drop
        }) {
        Ok(tok) => {
            data.estimated_vblank_timers.insert(key, tok);
        }
        Err(e) => tracing::warn!("Failed to insert estimated VBlank timer: {e:?}"),
    }
}

/// Wake the loop in ~one refresh period so animations keep ticking. Unlike
/// [`queue_estimated_vblank_timer`], leaves the render gate open meanwhile.
fn wake_after_refresh(data: &mut DriftWm, output: &Output) {
    let timer = Timer::from_duration(crate::state::output_refresh_interval(output));
    if let Err(e) = data
        .loop_handle
        .insert_source(timer, |_, _, _| TimeoutAction::Drop)
    {
        tracing::warn!("Failed to insert wake-up timer: {e:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_concealing_fullscreen_window_with_nothing_against_it_may_scan_out() {
        let allowed =
            FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY;
        let none = FrameFlags::empty();
        // (disabled, fullscreen conceals canvas, fullscreen window drawn,
        //  overlay layer mapped, lock frame, refused, modeset pending)
        let table = [
            ((false, true, true, false, false, false, false), allowed),
            ((true, true, true, false, false, false, false), none),
            ((false, false, true, false, false, false, false), none),
            ((false, true, false, false, false, false, false), none),
            ((false, true, true, true, false, false, false), none),
            ((false, true, true, false, true, false, false), none),
            ((false, true, true, false, false, true, false), none),
            ((false, true, true, false, false, false, true), none),
        ];
        for (inputs, flags) in table {
            let (disabled, conceals, drawn, overlay, lock_frame, refused, modeset) = inputs;
            assert_eq!(
                primary_plane_flags(
                    disabled, conceals, drawn, overlay, lock_frame, refused, modeset
                ),
                flags,
                "{inputs:?}"
            );
        }
    }
}
