//! Config hot-reload. On parse failure the old config is kept and an error
//! is logged — a bad edit never crashes the compositor.

use std::ffi::OsStr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use inotify::{Event, EventMask, Inotify, WatchMask, Watches};
use smithay::input::keyboard::XkbConfig;

use super::output::{current_auto_scale, log_auto_scale};
use super::{DriftWm, ErrorSource, output_state};

impl DriftWm {
    /// Reloads the config at `path` when it is saved or replaced, and when it
    /// or a folder on its way appears. inotify rather than an mtime poll, so an
    /// idle session never wakes the CPU.
    pub fn watch_config(&mut self, path: PathBuf) {
        use smithay::reexports::calloop::{Interest, Mode, PostAction, generic::Generic};
        use std::os::fd::AsFd;

        // A relative `--config` still has the start folder above it.
        let path = std::path::absolute(&path).unwrap_or(path);
        let mut inotify = match Inotify::init() {
            Ok(inotify) => inotify,
            Err(e) => {
                tracing::warn!("Config hot-reload disabled: inotify init failed: {e}");
                return;
            }
        };
        let mut stamp = config_stamp(&path);
        let mut target = match arm_config_watches(&mut inotify.watches(), &path) {
            Ok(target) => target,
            Err(e) => {
                tracing::warn!("Config hot-reload disabled: {e}");
                return;
            }
        };
        // calloop only hands the callback a shared ref to the Generic's
        // payload, but read_events needs &mut. Poll a dup'd fd (same inotify
        // description) and keep the instance in the closure, where it can be
        // read mutably.
        let watch_fd = match inotify.as_fd().try_clone_to_owned() {
            Ok(fd) => fd,
            Err(e) => {
                tracing::warn!("Config hot-reload disabled: fd clone failed: {e}");
                return;
            }
        };
        let source = Generic::new(watch_fd, Interest::READ, Mode::Level);
        let registered = self
            .loop_handle
            .insert_source(source, move |_, _, data: &mut DriftWm| {
                let mut buffer = [0u8; 1024];
                let counts = match inotify.read_events(&mut buffer) {
                    Ok(mut events) => events.any(|e| event_counts(&e, &path, target.as_deref())),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => false,
                    Err(e) => {
                        tracing::warn!("inotify read error: {e}");
                        false
                    }
                };
                if counts {
                    match arm_config_watches(&mut inotify.watches(), &path) {
                        Ok(armed) => target = armed,
                        Err(e) => tracing::warn!("Config hot-reload: {e}"),
                    }
                    // One save can send several events, and a folder moving away
                    // sends one too: reload only when the file changed.
                    let now = config_stamp(&path);
                    if now.is_some() && now != stamp {
                        stamp = now;
                        data.reload_config_from(&path);
                    }
                }
                Ok(PostAction::Continue)
            });
        if let Err(e) = registered {
            tracing::warn!("Config hot-reload disabled: {e}");
        }
    }

    pub fn reload_config(&mut self) {
        self.reload_config_from(&driftwm::config::config_path());
    }

    pub fn reload_config_from(&mut self, config_path: &Path) {
        let contents = match std::fs::read_to_string(config_path) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(
                    "Config reload: failed to read {}: {e}",
                    config_path.display()
                );
                self.set_error(
                    ErrorSource::Config,
                    format!("config: failed to read {}: {e}", config_path.display()),
                );
                return;
            }
        };
        self.reload_config_from_contents(&contents);
    }

    /// Apply a config from raw TOML text, bypassing disk I/O so tests can
    /// drive reload without a config file.
    pub fn reload_config_from_contents(&mut self, contents: &str) {
        let (mut new_config, config_errors) =
            match driftwm::config::Config::from_toml_collect_for(contents, self.nested) {
                Ok((c, errs)) => (c, errs),
                Err(e) => {
                    tracing::error!("Config reload: parse error: {e}");
                    self.set_error(ErrorSource::Config, format!("config error: {e}"));
                    return;
                }
            };

        // Before the comparison, so that an edit elsewhere leaves the system's
        // layout as it is.
        let from_system = self
            .system_keyboard
            .as_ref()
            .and_then(|system| new_config.use_system_keyboard(system))
            .is_some();
        self.clear_error(ErrorSource::Keyboard);
        if new_config.keyboard_layout != self.config.keyboard_layout {
            let kb = &new_config.keyboard_layout;
            let xkb = XkbConfig {
                layout: &kb.layout,
                variant: &kb.variant,
                options: kb.options.clone(),
                model: &kb.model,
                ..Default::default()
            };
            let keyboard = self.seat.get_keyboard().unwrap();
            let num_lock = keyboard.modifier_state().num_lock;
            let applied = if kb.contains_nul() {
                Err(smithay::input::keyboard::Error::BadKeymap)
            } else {
                keyboard.set_xkb_config(self, xkb)
            };
            if let Err(err) = applied {
                tracing::warn!("Config reload: error updating keyboard layout: {err:?}");
                let message = if from_system {
                    super::errors::system_layout_error(&self.config.keyboard_layout.layout)
                } else {
                    "keyboard: invalid layout config — keeping previous".to_string()
                };
                self.set_error(ErrorSource::Keyboard, message);
                new_config.keep_keyboard_of(&self.config);
            } else {
                tracing::info!("Config reload: keyboard layout updated");
                driftwm::protocols::virtual_keyboard::seat_keymap_changed(self, &keyboard);
                let mut mods = keyboard.modifier_state();
                if mods.num_lock != num_lock {
                    mods.num_lock = num_lock;
                    keyboard.set_modifier_state(mods);
                }
                // smithay sends the reset modifiers only with a keymap whose
                // text changed, and before Num Lock is restored above. A
                // virtual keyboard's keymap survives an unchanged one, so put
                // the seat's back first or its modifiers land on the wrong keymap.
                let seat = self.seat.clone();
                driftwm::protocols::virtual_keyboard::restore_seat_keymap(self, &seat);
                keyboard.advertise_modifier_state(self);
            }
        }
        if new_config.autostart != self.config.autostart {
            tracing::info!("Config reload: autostart changes only apply at startup");
        }

        if new_config.repeat_rate != self.config.repeat_rate
            || new_config.repeat_delay != self.config.repeat_delay
        {
            let keyboard = self.seat.get_keyboard().unwrap();
            keyboard.change_repeat_info(new_config.repeat_rate, new_config.repeat_delay);
        }

        if new_config.drift != self.config.drift {
            for output in self.space.outputs() {
                output_state(output).momentum.drift = new_config.drift;
            }
        }

        // Always clear background cache so shader-file edits take effect
        // after `touch`ing config, and type swaps (shader/tile/wallpaper)
        // are clean. Reset usage flags so stale `true`s from a prior shader
        // can't force per-frame redraws or push unused uniforms.
        self.render.background_shader = None;
        self.render.background_shader_period = None;
        self.render.background_is_animated = false;
        self.render.background_uses_camera = false;
        self.render.background_uses_zoom = false;
        self.render.background_uses_velocity = false;
        self.render.background_uses_canvas = false;
        self.render.cached_bg.clear();
        // The shared backdrop is a blur of the background that just changed, at
        // radius/strength settings that may have changed with it.
        self.render.shared_blur.clear();
        // Per-window frost is only recomputed when something marks it dirty,
        // and `blur_radius`/`blur_strength` edits mark nothing: the padding
        // they feed is clamped, so the cache usually keeps its size and holds
        // the old frost. Drop the caches so the new settings take effect.
        self.render.blur_cache.clear();
        // Sized off that same padding, so the extents it pooled are the old
        // ones.
        self.render.blur_scratch.clear();
        self.render.tile_shader = None;
        self.render.tile_mirror_shader = None;
        self.render.wallpaper_shader = None;
        self.render.chunk_bg_shader = None;
        self.render.cached_tile_chunks.clear();
        self.render.cached_shader_chunks.clear();

        // Border + shadow caches key on phys-only — color and corner_radius
        // live in uniforms. Drop both so edits to those config fields apply.
        self.render.border_cache.clear();
        self.render.shadow_cache.clear();
        // Outline strips bake the configured colour into their pixels, so a
        // colour edit must not keep sampling the old buffers.
        self.render.cached_outlines.clear();
        // Kept ids would keep a recoloured canvas line looking as it was.
        self.render.canvas_edge_ids = None;

        // Validate cursor theme before committing. XCURSOR_* reaches
        // children via child_env (rebuilt by `Config::from_raw`); cursor
        // loader reads `self.config` directly.
        let theme_changed = new_config.cursor_theme != self.config.cursor_theme;
        let size_changed = new_config.cursor_size != self.config.cursor_size;
        if theme_changed || size_changed {
            let theme_ok = if theme_changed {
                if let Some(ref theme_name) = new_config.cursor_theme {
                    let theme = xcursor::CursorTheme::load(theme_name);
                    if theme.load_icon("default").is_some() {
                        true
                    } else {
                        tracing::warn!(
                            "Cursor theme '{theme_name}' not found, keeping current theme"
                        );
                        new_config.cursor_theme = self.config.cursor_theme.clone();
                        match &self.config.cursor_theme {
                            Some(t) => {
                                new_config
                                    .child_env
                                    .insert("XCURSOR_THEME".into(), t.clone());
                            }
                            None => {
                                new_config.child_env.remove("XCURSOR_THEME");
                            }
                        }
                        false
                    }
                } else {
                    true
                }
            } else {
                false
            };

            if theme_ok || size_changed {
                self.cursor.cursor_buffers.clear();
            }
        }

        // Decided here because the diff needs the old config.
        let devices_need_config = new_config.trackpad != self.config.trackpad
            || new_config.mouse_device != self.config.mouse_device;

        // Config is a seed, same rule as the bookmarks below, and like them
        // this diffs resolved values: an edit that changes the on/off outcome
        // re-asserts over a runtime `set-trackpad` override, while any other
        // trackpad edit leaves it alone. Without the second half, saving an
        // unrelated line would silently re-enable a trackpad the user turned
        // off. An edit that resolves to the same mode — say spelling out the
        // default `enable = true` — is not a change and won't clear it.
        if new_config.trackpad.send_events != self.config.trackpad.send_events {
            self.trackpad_send_events = None;
        }

        // child_env auto-rebuilds via `Config::from_raw`; process env
        // untouched. Re-apply the session variables, and forward the display
        // `xwayland::setup` added at startup.
        super::layer_session_env(&mut new_config.child_env, &self.session_env);
        if let Some(display) = self.config.child_env.get("DISPLAY").cloned() {
            new_config.child_env.insert("DISPLAY".into(), display);
        }

        // Reconcile the live bookmark registry with the config seed diff. Config
        // is a seed, so a name added or changed in config re-asserts into the
        // registry, a name removed from config drops from it, and names config
        // didn't touch keep any runtime set-bookmark value. Comparing the two
        // defaults-applied tables handles a whole section being added/removed.
        let bookmark_ops: Vec<(String, Option<[f64; 2]>)> = {
            let old = &self.config.navigation_bookmarks;
            let new = &new_config.navigation_bookmarks;
            let mut ops = Vec::new();
            for (name, value) in new {
                if old.get(name) != Some(value) {
                    ops.push((name.clone(), Some(*value)));
                }
            }
            for name in old.keys() {
                if !new.contains_key(name) {
                    ops.push((name.clone(), None));
                }
            }
            ops
        };
        if !bookmark_ops.is_empty() {
            for (name, value) in bookmark_ops {
                match value {
                    Some(v) => self.bookmarks.insert(name, v),
                    None => self.bookmarks.remove(&name),
                };
            }
            self.session_store_mark_dirty();
        }

        let cursor_pan_changed = new_config.edge_pan_cursor != self.config.edge_pan_cursor;

        self.widest_border = self.widest_border.max(new_config.widest_border());
        self.config = new_config;

        if cursor_pan_changed {
            self.set_cursor_edge_pan(self.config.edge_pan_cursor);
        }

        let kde_mode = driftwm::window_ext::decoration_mode_to_kde_manager(
            &self.config.decorations.default_mode,
        );
        self.kde_decoration_state.set_default_mode(kde_mode);

        // Must stay below the swap: `configure_mouse` and `configure_trackpad`
        // read `self.config`, so running this any earlier applies the settings
        // being replaced.
        if devices_need_config {
            let devices = self.input_devices.clone();
            for mut device in devices {
                self.configure_libinput_device(&mut device);
            }
            tracing::info!("Config reload: input settings applied to all devices");
        }

        // Invalidate every SSD title bar's cached width so `update()`
        // rebuilds with the new font/height/colors.
        for deco in self.decorations.values_mut() {
            deco.width = -1;
        }

        // A suspended stand-in's centered label lives on its `Rc`, outside the
        // decoration map, and caches on size/scale — reset its key so a
        // font/size/weight/color edit re-rasters it like every other
        // decoration. (Its body keys on the colour and radius it is drawn with.)
        for element in self.stage.windows() {
            if let Some(s) = element.suspended() {
                s.chrome.borrow_mut().label_key = None;
            }
        }

        self.apply_output_rules_after_reload();
        self.reset_canvas_boxes();

        if let Some(msg) = super::errors::summarize_config_errors(&config_errors) {
            self.set_error(ErrorSource::Config, msg);
        } else {
            self.clear_error(ErrorSource::Config);
        }
        self.mark_all_dirty();
        tracing::info!("Config reloaded");
    }

    /// Re-apply per-output rules (mode/scale/transform/position). Mode
    /// changes go through `pending_mode_changes`; everything else applies
    /// in-place via `Output::change_current_state`. Same position lookup as
    /// `output_connected` so reload and startup place outputs identically.
    fn apply_output_rules_after_reload(&mut self) {
        use driftwm::config::{OutputMode as ConfigOutputMode, OutputPosition};
        use smithay::utils::Transform;

        let mut outputs: Vec<smithay::output::Output> = self.space.outputs().cloned().collect();
        // A head that is off comes back on as the reload left it. Last, so the
        // others keep their auto positions.
        let mut off: Vec<_> = self
            .disabled_outputs
            .values()
            .filter(|o| !outputs.contains(o))
            .cloned()
            .collect();
        off.sort_by_key(|o| o.name());
        outputs.extend(off);
        // Cumulative width for auto-positioning, mirroring `output_connected`.
        // Widths read post-change_current_state so a scale change affects
        // subsequent outputs' auto positions.
        let mut auto_x: i32 = 0;
        for output in outputs {
            let name = output.name();
            let cfg = self.config.output_config(&name);

            // On a backend-owned output the mode, scale and transform come from
            // the backend, not the config: recomputing them would revert the
            // nested output's Y-flip transform and the host window's size and
            // HiDPI scale. Position still applies, as it does at startup.
            let backend_owned = crate::state::output_state(&output).backend_owned_mode;
            if backend_owned
                && cfg.is_some_and(|c| {
                    c.scale.is_some()
                        || c.transform.is_some()
                        || c.mode != ConfigOutputMode::default()
                })
            {
                tracing::info!(
                    "output {name}: ignoring mode/scale/transform from [[outputs]] — \
                     the backend owns them for this output"
                );
            }

            let want_mode = cfg.map(|c| &c.mode).cloned().unwrap_or_default();
            if !backend_owned && let Some(current) = output.current_mode() {
                let (cur_w, cur_h) = (current.size.w, current.size.h);
                let cur_hz_milli = current.refresh;
                let intent = match &want_mode {
                    ConfigOutputMode::Size(w, h) if (cur_w, cur_h) != (*w, *h) => {
                        Some(crate::state::ModeIntent::Custom {
                            w: *w,
                            h: *h,
                            refresh_mhz: cur_hz_milli,
                        })
                    }
                    ConfigOutputMode::SizeRefresh(w, h, hz)
                        if (cur_w, cur_h) != (*w, *h) || cur_hz_milli != *hz as i32 * 1000 =>
                    {
                        Some(crate::state::ModeIntent::Custom {
                            w: *w,
                            h: *h,
                            refresh_mhz: *hz as i32 * 1000,
                        })
                    }
                    // The state layer has no EDID/connector knowledge, so it
                    // can't resolve "preferred"/"max" or tell whether the
                    // current mode already satisfies the rule. Queue
                    // unconditionally; the backend skips no-op modesets.
                    ConfigOutputMode::Preferred | ConfigOutputMode::Max => Some(match &want_mode {
                        ConfigOutputMode::Max => crate::state::ModeIntent::Max,
                        _ => crate::state::ModeIntent::Preferred,
                    }),
                    _ => None,
                };
                if let Some(intent) = intent {
                    self.pending_mode_changes.insert(name.clone(), intent);
                }
            }

            // Missing field is automatic, for the mode in use. Written here,
            // not left to the mode landing, which skips a queued mode that is
            // already in use.
            let configured = cfg.and_then(|c| c.scale);
            let want_scale = configured.unwrap_or_else(|| current_auto_scale(&output));
            let cur_scale = output.current_scale().fractional_scale();
            let new_scale = if !backend_owned && (cur_scale - want_scale).abs() > f64::EPSILON {
                if configured.is_none()
                    && let Some(mode) = output.current_mode()
                {
                    log_auto_scale(&output, mode, want_scale);
                }
                Some(smithay::output::Scale::Fractional(want_scale))
            } else {
                None
            };

            // Missing field reverts to Normal.
            let want_transform = cfg.and_then(|c| c.transform).unwrap_or(Transform::Normal);
            let new_transform = if !backend_owned && output.current_transform() != want_transform {
                Some(want_transform)
            } else {
                None
            };

            // Missing/`Auto` = auto-place by accumulated width.
            let want_position: smithay::utils::Point<i32, smithay::utils::Logical> =
                match cfg.map(|c| &c.position) {
                    Some(OutputPosition::Fixed(x, y)) => (*x, *y).into(),
                    _ => (auto_x, 0).into(),
                };
            let cur_position = crate::state::output_state(&output).layout_position;
            let new_position = if cur_position != want_position {
                let mut os = crate::state::output_state(&output);
                os.layout_position = want_position;
                Some(want_position)
            } else {
                None
            };

            if new_scale.is_some() || new_transform.is_some() || new_position.is_some() {
                output.change_current_state(None, new_transform, new_scale, new_position);
                self.output_geometry_changed(&output);
            }

            // Use *post-change* width so a scale change cascades to next.
            auto_x += crate::state::output_logical_size(&output).w;
        }
        // A `scale` added to the config changes no output, but ends the
        // automatic scale the gap came from.
        self.update_scale_gap_error();
    }
}

/// Watches the nearest folder above `path` that exists, for the config or a
/// folder on its way appearing and for that folder moving away, and the folder
/// of the file `path` resolves to, for edits through a link. Folders, not files:
/// an atomic save replaces the file, and a watch on it would go with it.
/// Returns the resolved file.
fn arm_config_watches(watches: &mut Watches, path: &Path) -> Result<Option<PathBuf>, String> {
    let mut armed = None;
    // Looking again after each add catches a folder made in between.
    while let Some(dir) = path.ancestors().skip(1).find(|dir| dir.is_dir())
        && armed != Some(dir)
    {
        // MASK_ADD, so that a folder in both roles keeps both masks.
        let mask = WatchMask::CREATE
            | WatchMask::CLOSE_WRITE
            | WatchMask::MOVED_TO
            | WatchMask::MOVE_SELF
            | WatchMask::MASK_ADD;
        watches
            .add(dir, mask)
            .map_err(|e| format!("cannot watch {dir:?}: {e}"))?;
        armed = Some(dir);
    }
    if armed.is_none() {
        return Err("config path has no parent directory".into());
    }
    // No CREATE: a save of the resolved file ends in a CLOSE_WRITE or a
    // MOVED_TO, and with the link's name its CREATE would read as the link's.
    let target = std::fs::canonicalize(path).ok();
    if let Some(dir) = target.as_deref().and_then(Path::parent)
        && let Err(e) = watches.add(
            dir,
            WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO | WatchMask::MASK_ADD,
        )
    {
        tracing::warn!("Config hot-reload: cannot watch {dir:?}, edits there are missed: {e}");
    }
    Ok(target)
}

/// Whether `event` can change what `path` leads to. One without a name says a
/// watched folder moved or went away, or that events were lost.
fn event_counts(event: &Event<&OsStr>, path: &Path, target: Option<&Path>) -> bool {
    let Some(name) = event.name else {
        return true;
    };
    let file = [Some(path), target]
        .into_iter()
        .flatten()
        .find(|file| file.file_name() == Some(name));
    // A new plain file may still be written to: its CLOSE_WRITE follows. (Not
    // if it was closed under a temporary name, linked in here and that name
    // removed: such a file waits for its next save.) A link or another hard
    // link is whole as it appears.
    if event.mask.contains(EventMask::CREATE)
        && file.is_some_and(|file| {
            std::fs::symlink_metadata(file).is_ok_and(|m| m.is_file() && m.nlink() == 1)
        })
    {
        return false;
    }
    // A file made without a name and linked in later closes under "#<inode>",
    // the only sign that it is complete.
    if event.mask.contains(EventMask::CLOSE_WRITE) && name.as_encoded_bytes().starts_with(b"#") {
        return true;
    }
    file.is_some() || path.components().any(|c| c.as_os_str() == name)
}

/// Device and inode tell a link pointed at a file of the same mtime and size;
/// the size tells a save within one mtime tick.
fn config_stamp(path: &Path) -> Option<(u64, u64, SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino(), meta.modified().ok()?, meta.len()))
}
