use smithay::{
    backend::{
        egl::{EGLDevice, ffi},
        renderer::{Frame, ImportDma, Renderer, damage::OutputDamageTracker, gles::GlesRenderer},
        winit::{self, WinitEvent},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::calloop::{
        EventLoop,
        timer::{TimeoutAction, Timer},
    },
    utils::{Physical, Size, Transform},
    wayland::dmabuf::DmabufFeedbackBuilder,
};
use std::time::Duration;

use crate::backend::Backend;
use crate::render::build_cursor_elements;
use crate::state::DriftWm;

/// Initialize the winit backend: create a window, set up the output, and
/// start the render loop timer.
pub fn init_winit(
    event_loop: &mut EventLoop<'static, DriftWm>,
    data: &mut DriftWm,
) -> Result<(), Box<dyn std::error::Error>> {
    let (backend, mut winit_evt) = winit::init::<GlesRenderer>()?;
    // The cursor is drawn into the nested frame; the host's would be a second one.
    backend.window().set_cursor_visible(false);
    let size = backend.window_size();

    // Store backend on state so protocol handlers can access the renderer
    data.backend = Some(Backend::Winit(Box::new(backend)));
    let mut output = Output::new(
        "winit".to_string(),
        PhysicalProperties {
            size: (0, 0).into(), // unknown physical size
            subpixel: Subpixel::Unknown,
            make: "driftwm".to_string(),
            model: "winit".to_string(),
            serial_number: "0".to_string(),
        },
    );
    let mode = Mode {
        size,
        refresh: 60_000, // 60 Hz in mHz
    };
    output.change_current_state(Some(mode), Some(Transform::Flipped180), None, None);
    output.set_preferred(mode);

    // Advertise the output as a wl_output global so clients can see it
    let global = output.create_global::<crate::state::DriftWm>(&data.display_handle);
    data.output_globals.insert(output.name(), global);

    // Create DMA-BUF global — advertise GPU buffer formats to clients
    // Clients' EGL finds the GPU through the feedback's main device; a plain
    // global names none, so GL clients would render in software.
    let (formats, render_node) = data
        .backend
        .as_mut()
        .unwrap()
        .with_renderer(|r| {
            let render_node = EGLDevice::device_for_display(r.egl_context().display())
                .and_then(|device| device.try_get_render_node());
            (r.dmabuf_formats(), render_node)
        })
        .expect("winit renderer is always available");
    let dmabuf_global = match render_node {
        Ok(Some(node)) => {
            let default_feedback = DmabufFeedbackBuilder::new(node.dev_id(), formats)
                .build()
                .expect("failed to build dmabuf feedback");
            data.dmabuf_state
                .create_global_with_default_feedback::<crate::state::DriftWm>(
                    &data.display_handle,
                    &default_feedback,
                )
        }
        other => {
            tracing::warn!(
                "no render node for the host's EGL display, GL clients in the nested session may fall back to software rendering: {other:?}"
            );
            data.dmabuf_state
                .create_global::<crate::state::DriftWm>(&data.display_handle, formats)
        }
    };
    data.dmabuf_global = Some(dmabuf_global);

    {
        let mut backend = data.backend.take().unwrap();
        backend
            .with_renderer(|r| {
                crate::render::init_background(data, r, size.to_logical(1), "winit");
                data.render.compile_shaders(r);
                if let Some(limit) = crate::render::max_texture_size(r) {
                    data.set_texture_limit(limit);
                }
            })
            .expect("winit renderer is always available");
        data.backend = Some(backend);
    }

    // Position (auto-summed to (0, 0) as the sole output, unless a config
    // [[outputs]] rule for "winit" overrides it), per-output viewport state,
    // focus + pointer bootstrap, and Space mapping. Shared with the real
    // backends.
    data.output_connected(&output, &std::collections::HashMap::new(), None);
    // Mode and scale follow the host window's resizes, and the transform above
    // is the renderer's Y-flip compensation — none of the three is
    // config-derived, so config reload must leave them alone, and
    // render_only_transform keeps input from reading it as a rotation.
    {
        let mut os = crate::state::output_state(&output);
        os.backend_owned_mode = true;
        os.render_only_transform = true;
    }

    data.output_config_dirty = true;
    notify_output_head(data, &output);

    let mut damage_tracker = OutputDamageTracker::from_output(&output);

    // Render loop: fires immediately, then re-arms at ~60fps
    let timer = Timer::immediate();
    event_loop
        .handle()
        .insert_source(timer, move |_, _, data| {
            // While the head is off, its placeholder; once it is on again, the
            // new output it came back as.
            if let Some(current) = data.output_by_name(&output.name())
                && current != output
            {
                damage_tracker = OutputDamageTracker::from_output(&current);
                output = current;
            }

            // --- Dispatch winit events ---
            let mut stop = false;
            winit_evt.dispatch_new_events(|event| match event {
                WinitEvent::Resized { size, scale_factor } => {
                    host_resized(data, &output, size, scale_factor);
                }
                WinitEvent::Input(event) => {
                    data.process_input_event(event);
                }
                WinitEvent::CloseRequested => {
                    stop = true;
                }
                _ => {}
            });

            if stop {
                data.session_store_cancel_debounce();
                data.loop_signal.stop();
                return TimeoutAction::Drop;
            }

            notify_output_head(data, &output);

            #[cfg(feature = "profile-with-tracy")]
            let _frame_span = tracy_client::span!("winit::frame");

            // --- Flush Wayland client messages before rendering ---
            data.display_handle.flush_clients().ok();

            data.tick_all_animations();
            data.refresh_pointer_focus();

            // A head disabled via wlr-output-management advertised enabled(0):
            // composing it would keep painting behind the protocol's back.
            let head_disabled = data.disabled_outputs.contains_key("winit");
            if !head_disabled {
                // --- Update cached background element ---
                let (camera_moved, zoom_changed, bg_animated) =
                    crate::render::prepare_background_frame(
                        data,
                        &output,
                        std::time::Instant::now(),
                    );

                // --- Take backend to split borrow from state ---
                let Backend::Winit(mut backend) = data.backend.take().unwrap() else {
                    unreachable!("winit timer with non-winit backend");
                };

                // --- Build cursor + compose frame ---
                // The cursor tracks the live camera, not `world_view` — see its doc
                // for why the two can differ during a fullscreen entry.
                let (cursor_camera, cursor_zoom) = {
                    let os = crate::state::output_state(&output);
                    (os.camera, os.zoom)
                };
                let cursor_elements = build_cursor_elements(
                    data,
                    backend.renderer(),
                    &output,
                    cursor_camera,
                    cursor_zoom,
                    output.current_scale().fractional_scale(),
                    1.0,
                );
                // A capture leaves its own target current, and the window's age then reads as
                // 0: every picture of a recording would redraw all and so bring the next.
                let size = backend.window_size();
                if let Ok((renderer, mut framebuffer)) = backend.bind()
                    && let Ok(frame) = renderer.render(&mut framebuffer, size, Transform::Normal)
                {
                    let _ = frame.finish();
                }
                let mut age = backend.buffer_age().unwrap_or(0);
                if data.render.cached_bg.values().any(|b| b.is_tile())
                    && (camera_moved || zoom_changed)
                {
                    age = 0;
                }
                // Force full redraw when animated background is visible through transparent windows.
                // Without this, buffer-age optimisation reuses the stale composited result for
                // transparent windows — the background appears frozen inside them.
                if age > 0 && bg_animated {
                    let focused = data.focus_root_window();
                    let has_transparent = data
                        .stage
                        .windows()
                        .filter_map(|w| w.client())
                        .any(|w| data.effective_opacity_of(w, focused.as_ref()) < 1.0);
                    if has_transparent {
                        age = 0;
                    }
                }
                let frame = match backend.bind() {
                    Ok((renderer, mut framebuffer)) => {
                        let all_elements =
                            crate::render::compose_frame(data, renderer, &output, cursor_elements);
                        #[allow(clippy::disallowed_methods)] // draws the screen itself
                        let damage = match damage_tracker.render_output(
                            renderer,
                            &mut framebuffer,
                            age,
                            &all_elements,
                            [0.0f32, 0.0, 0.0, 1.0],
                        ) {
                            Ok(res) => res.damage.cloned(),
                            Err(err) => {
                                tracing::warn!("Render error: {err:?}");
                                None
                            }
                        };
                        Some((all_elements, damage))
                    }
                    Err(err) => {
                        tracing::warn!("Backend bind error: {err:?}");
                        None
                    }
                };
                if let Some((all_elements, damage)) = frame {
                    // `None` skips the buffer swap so the host compositor isn't forced
                    // to recomposite at 60fps while nothing on screen moves.
                    if let Some(damage) = damage {
                        // EGL's default interval, 1, makes the swap wait until the host has
                        // shown the previous frame. The host puts that off while the window
                        // is out of sight, and the whole compositor would stall. Applies to
                        // the surface that is current: the window's, once it was rendered to.
                        let display = backend
                            .renderer()
                            .egl_context()
                            .display()
                            .get_display_handle();
                        // SAFETY: the display handle is valid while the renderer lives.
                        unsafe { ffi::egl::SwapInterval(display.handle, 0) };
                        if let Err(err) = backend.submit(Some(&damage)) {
                            tracing::warn!("Submit error: {err:?}");
                        }
                        data.screencopy_state.output_changed(&output);
                    }
                    // After the swap, which needs the window's surface current: a capture
                    // leaves its own target current instead.
                    let renderer = backend.renderer();
                    crate::render::render_screencopy(data, renderer, &output, &all_elements);
                    crate::render::promote_output_captures(data, &output, &all_elements);
                    crate::render::render_capture_frames(data, renderer, &output, &all_elements);
                    crate::render::render_toplevel_captures(data, renderer, &output);
                }

                // --- Record camera+zoom for next-frame change detection ---
                {
                    let (camera, zoom) = data.world_view(&output);
                    let mut os = crate::state::output_state(&output);
                    os.last_rendered_camera = camera;
                    os.last_rendered_zoom = zoom;
                }
                data.write_state_file_if_dirty();

                // --- Put backend back ---
                data.backend = Some(Backend::Winit(backend));
            }

            // --- Post-render ---
            crate::render::refresh_foreign_toplevels(data);
            crate::render::refresh_ext_workspaces(data);
            post_render(data, &output);
            data.render
                .evict_idle_capture_state(crate::state::monotonic_now());
            data.display_handle.flush_clients().ok();

            #[cfg(feature = "profile-with-tracy")]
            {
                drop(_frame_span);
                tracy_client::Client::running().map(|c| c.frame_mark());
            }

            TimeoutAction::ToDuration(Duration::from_millis(16))
        })?;

    Ok(())
}

/// The host resized the nested window, or moved it to a screen of another
/// scale.
pub(crate) fn host_resized(
    data: &mut DriftWm,
    output: &Output,
    size: Size<i32, Physical>,
    scale_factor: f64,
) {
    let new_mode = Mode {
        size,
        refresh: 60_000,
    };
    if output.current_mode() == Some(new_mode)
        && output.current_scale().fractional_scale() == scale_factor
    {
        return;
    }
    output.change_current_state(
        Some(new_mode),
        None,
        Some(smithay::output::Scale::Fractional(scale_factor)),
        None,
    );
    data.output_geometry_changed(output);
}

/// `post_render` for the nested output, skipped while it is off: the udev
/// loop, too, runs it only for outputs it draws, and a frame callback paces a
/// client on a frame nobody shows.
pub(crate) fn post_render(data: &mut DriftWm, output: &Output) {
    if !data.disabled_outputs.contains_key(&output.name()) {
        crate::render::post_render(data, output);
    }
}

/// Report the output's live state to output-management clients if
/// `output_config_dirty` says it changed.
pub(crate) fn notify_output_head(data: &mut DriftWm, output: &Output) {
    if !data.output_config_dirty {
        return;
    }
    data.output_config_dirty = false;

    use driftwm::protocols::output_management::ModeInfo;
    let mode = output.current_mode().unwrap();
    let mut head = data.output_head_state(
        output,
        vec![ModeInfo {
            width: mode.size.w,
            height: mode.size.h,
            refresh: mode.refresh,
            preferred: true,
        }],
    );
    head.description = "driftwm winit virtual output".to_string();
    head.serial_number = String::new();
    let mut heads = std::collections::HashMap::new();
    heads.insert(head.name.clone(), head);
    driftwm::protocols::output_management::notify_changes::<crate::state::DriftWm>(
        &mut data.output_management_state,
        heads,
    );
}
