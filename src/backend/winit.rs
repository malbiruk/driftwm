use smithay::{
    backend::{
        renderer::{ImportDma, damage::OutputDamageTracker, gles::GlesRenderer},
        winit::{self, WinitEvent},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::calloop::{
        EventLoop,
        timer::{TimeoutAction, Timer},
    },
    utils::Transform,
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
    let size = backend.window_size();

    // Store backend on state so protocol handlers can access the renderer
    data.backend = Some(Backend::Winit(Box::new(backend)));
    let output = Output::new(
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
    let formats = data.backend.as_mut().unwrap().renderer().dmabuf_formats();
    let dmabuf_global = data
        .dmabuf_state
        .create_global::<crate::state::DriftWm>(&data.display_handle, formats);
    data.dmabuf_global = Some(dmabuf_global);

    {
        let mut backend = data.backend.take().unwrap();
        crate::render::init_background(data, backend.renderer(), size.to_logical(1), "winit");
        data.render.compile_shaders(backend.renderer());
        data.backend = Some(backend);
    }

    // Position (auto-summed to (0, 0) as the sole output, unless a config
    // [[outputs]] rule for "winit" overrides it), per-output viewport state,
    // focus + pointer bootstrap, and Space mapping. Shared with the real
    // backends.
    data.output_connected(&output, &std::collections::HashMap::new());
    // Mode and scale follow the host window's resizes, and the transform above
    // is the renderer's Y-flip compensation — none of the three is
    // config-derived, so config reload must leave them alone, and
    // render_only_transform keeps input from reading it as a rotation.
    {
        let mut os = crate::state::output_state(&output);
        os.backend_owned_mode = true;
        os.render_only_transform = true;
    }

    // Notify output management clients about the winit output
    {
        use driftwm::protocols::output_management::{ModeInfo, OutputHeadState};
        let layout_position = {
            let os = crate::state::output_state(&output);
            (os.layout_position.x, os.layout_position.y)
        };
        let mut heads = std::collections::HashMap::new();
        heads.insert(
            "winit".to_string(),
            OutputHeadState {
                name: "winit".to_string(),
                description: "driftwm winit virtual output".to_string(),
                make: "driftwm".to_string(),
                model: "winit".to_string(),
                serial_number: String::new(),
                physical_size: (0, 0),
                modes: vec![ModeInfo {
                    width: size.w,
                    height: size.h,
                    refresh: 60_000,
                    preferred: true,
                }],
                enabled: true,
                current_mode_index: Some(0),
                position: layout_position,
                transform: output.current_transform(),
                scale: 1.0,
            },
        );
        driftwm::protocols::output_management::notify_changes::<crate::state::DriftWm>(
            &mut data.output_management_state,
            heads,
        );
    }

    let mut damage_tracker = OutputDamageTracker::from_output(&output);

    // Render loop: fires immediately, then re-arms at ~60fps
    let mut head_was_disabled = false;
    let timer = Timer::immediate();
    event_loop
        .handle()
        .insert_source(timer, move |_, _, data| {
            // --- Dispatch winit events ---
            let mut stop = false;
            winit_evt.dispatch_new_events(|event| match event {
                WinitEvent::Resized { size, scale_factor } => {
                    let new_mode = Mode {
                        size,
                        refresh: 60_000,
                    };
                    output.change_current_state(
                        Some(new_mode),
                        None,
                        Some(smithay::output::Scale::Fractional(scale_factor)),
                        None,
                    );
                    // The usable area and layer surfaces keep the old window
                    // size until the map is arranged again.
                    smithay::desktop::layer_map_for_output(&output).arrange();
                    data.recompute_decoration_scale();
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
                let mut age = if head_was_disabled {
                    0
                } else {
                    backend.buffer_age().unwrap_or(0)
                };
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
                let submit_damage = match backend.bind() {
                    Ok((renderer, mut framebuffer)) => {
                        let all_elements =
                            crate::render::compose_frame(data, renderer, &output, cursor_elements);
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
                        crate::render::render_screencopy(data, renderer, &output, &all_elements);
                        crate::render::render_capture_frames(
                            data,
                            renderer,
                            &output,
                            &all_elements,
                        );
                        crate::render::render_toplevel_captures(data, renderer);
                        damage
                    }
                    Err(err) => {
                        tracing::warn!("Backend bind error: {err:?}");
                        None
                    }
                };
                // `None` skips the buffer swap so the host compositor isn't forced
                // to recomposite at 60fps while nothing on screen moves.
                if let Some(damage) = submit_damage
                    && let Err(err) = backend.submit(Some(&damage))
                {
                    tracing::warn!("Submit error: {err:?}");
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

            if data.output_config_dirty {
                data.output_config_dirty = false;
                use driftwm::protocols::output_management::{ModeInfo, OutputHeadState};
                let layout_position = {
                    let os = crate::state::output_state(&output);
                    (os.layout_position.x, os.layout_position.y)
                };
                let mut heads = std::collections::HashMap::new();
                let is_winit_enabled = !data.disabled_outputs.contains_key("winit");
                heads.insert(
                    "winit".to_string(),
                    OutputHeadState {
                        name: "winit".to_string(),
                        description: "driftwm winit virtual output".to_string(),
                        make: "driftwm".to_string(),
                        model: "winit".to_string(),
                        serial_number: String::new(),
                        physical_size: (0, 0),
                        modes: vec![ModeInfo {
                            width: output.current_mode().map(|m| m.size.w).unwrap_or(1280),
                            height: output.current_mode().map(|m| m.size.h).unwrap_or(720),
                            refresh: 60_000,
                            preferred: true,
                        }],
                        enabled: is_winit_enabled,
                        current_mode_index: if is_winit_enabled { Some(0) } else { None },
                        position: layout_position,
                        transform: output.current_transform(),
                        scale: output.current_scale().fractional_scale(),
                    },
                );
                driftwm::protocols::output_management::notify_changes::<crate::state::DriftWm>(
                    &mut data.output_management_state,
                    heads,
                );
            }

            // --- Post-render ---
            crate::render::refresh_foreign_toplevels(data);
            crate::render::refresh_ext_workspaces(data);
            crate::render::post_render(data, &output);
            data.render
                .evict_idle_capture_state(crate::state::monotonic_now());
            data.display_handle.flush_clients().ok();

            #[cfg(feature = "profile-with-tracy")]
            {
                drop(_frame_span);
                tracy_client::Client::running().map(|c| c.frame_mark());
            }

            head_was_disabled = head_disabled;
            TimeoutAction::ToDuration(Duration::from_millis(16))
        })?;

    Ok(())
}
