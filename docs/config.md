# All settings

<!-- description: Every setting of driftwm with its default value and a link to its description. -->

Every setting and its default. The name of a setting leads to its description. A setting
that isn't in the config file has its default.

The same list with all descriptions is the file
[`config.reference.toml`](../config.reference.toml).
[How the config works](config-file.md) explains where the settings go.

<!-- settings: all -->

## General

| Setting | Default |
| --- | --- |
| <a id="mod_key"></a>[`mod_key`](bindings.md#mod_key) | `"super"` |
| <a id="focus_follows_mouse"></a>[`focus_follows_mouse`](windows.md#focus_follows_mouse) | `false` |
| <a id="focus_placement"></a>[`focus_placement`](navigation.md#focus_placement) | `"center"` |
| <a id="window_placement"></a>[`window_placement`](windows.md#window_placement) | `"auto"` |
| <a id="autostart"></a>[`autostart`](autostart.md#autostart) | `[]` |

## `[session]`

| Setting | Default |
| --- | --- |
| <a id="suspend_on_close"></a>[`suspend_on_close`](suspend.md#suspend_on_close) | `false` |
| <a id="restore_windows"></a>[`restore_windows`](session.md#restore_windows) | `true` |
| <a id="restore_camera"></a>[`restore_camera`](session.md#restore_camera) | `true` |
| <a id="restore_bookmarks"></a>[`restore_bookmarks`](session.md#restore_bookmarks) | `true` |

## `[env]`

See [Starting programs](autostart.md#environment-variables).

## `[input.keyboard]`

| Setting | Default |
| --- | --- |
| <a id="remember_layout_per_window"></a>[`remember_layout_per_window`](input.md#remember_layout_per_window) | `false` |
| <a id="repeat_rate"></a>[`repeat_rate`](input.md#repeat_rate) | `25` |
| <a id="repeat_delay"></a>[`repeat_delay`](input.md#repeat_delay) | `200` |
| <a id="layout_independent"></a>[`layout_independent`](input.md#layout_independent) | `true` |
| <a id="num_lock"></a>[`num_lock`](input.md#num_lock) | `true` |
| <a id="caps_lock"></a>[`caps_lock`](input.md#caps_lock) | `false` |

Fields: [`layout`](input.md#layout), [`variant`](input.md#variant), [`options`](input.md#options), [`model`](input.md#model)

## `[input.trackpad]`

| Setting | Default |
| --- | --- |
| <a id="tap_to_click"></a>[`tap_to_click`](input.md#tap_to_click) | `true` |
| <a id="natural_scroll"></a>[`natural_scroll`](input.md#natural_scroll) | `true` |
| <a id="tap_and_drag"></a>[`tap_and_drag`](input.md#tap_and_drag) | `true` |
| <a id="accel_speed"></a>[`accel_speed`](input.md#accel_speed) | `0.0` |
| <a id="accel_profile"></a>[`accel_profile`](input.md#accel_profile) | `"adaptive"` |
| <a id="click_method"></a>[`click_method`](input.md#click_method) | `"none"` |
| <a id="disable_while_typing"></a>[`disable_while_typing`](input.md#disable_while_typing) | `true` |
| <a id="scroll_liftoff_damping"></a>[`scroll_liftoff_damping`](input.md#scroll_liftoff_damping) | `false` |
| <a id="enable"></a>[`enable`](input.md#enable) | `true` |
| <a id="disable_on_external_mouse"></a>[`disable_on_external_mouse`](input.md#disable_on_external_mouse) | `false` |

## `[input.mouse]`

| Setting | Default |
| --- | --- |
| <a id="accel_speed-1"></a>[`accel_speed`](input.md#accel_speed-1) | `0.0` |
| <a id="accel_profile-1"></a>[`accel_profile`](input.md#accel_profile-1) | `"flat"` |
| <a id="natural_scroll-1"></a>[`natural_scroll`](input.md#natural_scroll-1) | `false` |
| <a id="left_handed"></a>[`left_handed`](input.md#left_handed) | `false` |

## `[input.touch]`

| Setting | Default |
| --- | --- |
| <a id="enable-1"></a>[`enable`](input.md#enable-1) | `true` |
| <a id="map_to_output"></a>[`map_to_output`](input.md#map_to_output) | `"none"` |

## Touchscreen device overrides

Fields: [`name`](input.md#name), [`map_to_output`](input.md#map_to_output-1)

## `[input.tablet]`

| Setting | Default |
| --- | --- |
| <a id="map_to_output-1"></a>[`map_to_output`](input.md#map_to_output-2) | `"none"` |

## `[cursor]`

| Setting | Default |
| --- | --- |
| <a id="theme"></a>[`theme`](input.md#theme) | `"none"` |
| <a id="size"></a>[`size`](input.md#size) | `0` |
| <a id="inactive_opacity"></a>[`inactive_opacity`](input.md#inactive_opacity) | `0.5` |

## `[navigation]`

| Setting | Default |
| --- | --- |
| <a id="trackpad_speed"></a>[`trackpad_speed`](navigation.md#trackpad_speed) | `1.5` |
| <a id="mouse_speed"></a>[`mouse_speed`](navigation.md#mouse_speed) | `1.0` |
| <a id="touch_speed"></a>[`touch_speed`](navigation.md#touch_speed) | `1.0` |
| <a id="drift"></a>[`drift`](navigation.md#drift) | `0.5` |
| <a id="camera_speed"></a>[`camera_speed`](navigation.md#camera_speed) | `0.3` |
| <a id="auto_navigate_on_close"></a>[`auto_navigate_on_close`](navigation.md#auto_navigate_on_close) | `true` |
| <a id="auto_navigate_on_click"></a>[`auto_navigate_on_click`](navigation.md#auto_navigate_on_click) | `false` |
| <a id="nudge_step"></a>[`nudge_step`](windows.md#nudge_step) | `20` |
| <a id="resize_step"></a>[`resize_step`](windows.md#resize_step) | `20` |
| <a id="pan_step"></a>[`pan_step`](navigation.md#pan_step) | `100.0` |
| <a id="home"></a>[`home`](bookmarks.md#home-1) | `[0, 0]` |
| <a id="anchors"></a>[`anchors`](bookmarks.md#anchors) | `[]` |

## `[navigation.bookmarks]`

See [Home and bookmarks](bookmarks.md#bookmarks).

## `[navigation.edge_pan]`

| Setting | Default |
| --- | --- |
| <a id="zone"></a>[`zone`](navigation.md#zone) | `100.0` |
| <a id="speed_min"></a>[`speed_min`](navigation.md#speed_min) | `4.0` |
| <a id="speed_max"></a>[`speed_max`](navigation.md#speed_max) | `10.0` |
| <a id="cursor_pan"></a>[`cursor_pan`](navigation.md#cursor_pan) | `false` |
| <a id="cursor_zone"></a>[`cursor_zone`](navigation.md#cursor_zone) | `20.0` |
| <a id="latency_ms"></a>[`latency_ms`](navigation.md#latency_ms) | `120` |

## `[canvas]`

| Setting | Default |
| --- | --- |
| <a id="size-1"></a>[`size`](canvas.md#size) | `"infinite"` |
| <a id="void"></a>[`void`](canvas.md#void) | `true` |

## `[canvas.outline]`

| Setting | Default |
| --- | --- |
| <a id="color"></a>[`color`](canvas.md#color) | `"#77767b"` |
| <a id="thickness"></a>[`thickness`](canvas.md#thickness) | `1` |
| <a id="opacity"></a>[`opacity`](canvas.md#opacity) | `1.0` |

## `[zoom]`

| Setting | Default |
| --- | --- |
| <a id="min"></a>[`min`](canvas.md#min) | `"fit"` |
| <a id="max"></a>[`max`](canvas.md#max) | `1.0` |
| <a id="step"></a>[`step`](canvas.md#step) | `1.1` |
| <a id="trackpad_speed-1"></a>[`trackpad_speed`](canvas.md#trackpad_speed) | `1.0` |
| <a id="mouse_speed-1"></a>[`mouse_speed`](canvas.md#mouse_speed) | `1.0` |
| <a id="touch_speed-1"></a>[`touch_speed`](canvas.md#touch_speed) | `1.0` |
| <a id="fit_padding"></a>[`fit_padding`](canvas.md#fit_padding) | `80.0` |
| <a id="reset_on_new_window"></a>[`reset_on_new_window`](canvas.md#reset_on_new_window) | `false` |
| <a id="reset_on_activation"></a>[`reset_on_activation`](canvas.md#reset_on_activation) | `true` |
| <a id="interact_min"></a>[`interact_min`](canvas.md#interact_min) | `0.5` |

## `[snap]`

| Setting | Default |
| --- | --- |
| <a id="enabled"></a>[`enabled`](snapping.md#enabled) | `true` |
| <a id="gap"></a>[`gap`](snapping.md#gap) | `12.0` |
| <a id="outer_gap"></a>[`outer_gap`](snapping.md#outer_gap) | `12.0` |
| <a id="distance"></a>[`distance`](snapping.md#distance) | `24.0` |
| <a id="break_force"></a>[`break_force`](snapping.md#break_force) | `32.0` |
| <a id="corners"></a>[`corners`](snapping.md#corners) | `true` |
| <a id="centers"></a>[`centers`](snapping.md#centers) | `false` |

## `[decorations]`

| Setting | Default |
| --- | --- |
| <a id="bg_color"></a>[`bg_color`](appearance.md#bg_color) | `"#ffffff"` |
| <a id="fg_color"></a>[`fg_color`](appearance.md#fg_color) | `"#333333"` |
| <a id="corner_radius"></a>[`corner_radius`](appearance.md#corner_radius) | `10` |
| <a id="shadow"></a>[`shadow`](appearance.md#shadow) | `true` |
| <a id="title_bar_height"></a>[`title_bar_height`](appearance.md#title_bar_height) | `25` |
| <a id="font"></a>[`font`](appearance.md#font) | `"Adwaita Sans"` |
| <a id="font_size"></a>[`font_size`](appearance.md#font_size) | `11` |
| <a id="font_weight"></a>[`font_weight`](appearance.md#font_weight) | `"medium"` |
| <a id="title_align"></a>[`title_align`](appearance.md#title_align) | `"center"` |
| <a id="default_mode"></a>[`default_mode`](appearance.md#default_mode) | `"client"` |
| <a id="border_width"></a>[`border_width`](appearance.md#border_width) | `0` |
| <a id="border_color"></a>[`border_color`](appearance.md#border_color) | `"#333333"` |
| <a id="border_color_focused"></a>[`border_color_focused`](appearance.md#border_color_focused) | `"#333333"` |
| <a id="opacity-1"></a>[`opacity`](appearance.md#opacity) | `1.0` |
| <a id="opacity_focused"></a>[`opacity_focused`](appearance.md#opacity_focused) | `1.0` |
| <a id="blur"></a>[`blur`](appearance.md#blur) | `false` |

## `[effects]`

| Setting | Default |
| --- | --- |
| <a id="blur_radius"></a>[`blur_radius`](appearance.md#blur_radius) | `5` |
| <a id="blur_strength"></a>[`blur_strength`](appearance.md#blur_strength) | `1.5` |
| <a id="animate_blur_fps"></a>[`animate_blur_fps`](appearance.md#animate_blur_fps) | `20` |
| <a id="animation_speed"></a>[`animation_speed`](appearance.md#animation_speed) | `0.5` |
| <a id="animation_scale"></a>[`animation_scale`](appearance.md#animation_scale) | `0.95` |

## `[background]`

| Setting | Default |
| --- | --- |
| <a id="type"></a>[`type`](background.md#type) | `"default"` |
| <a id="mirror_tile"></a>[`mirror_tile`](background.md#mirror_tile) | `false` |
| <a id="cache_shader"></a>[`cache_shader`](background.md#cache_shader) | `false` |
| <a id="transparent_shader"></a>[`transparent_shader`](background.md#transparent_shader) | `false` |
| <a id="cache_budget_mb"></a>[`cache_budget_mb`](background.md#cache_budget_mb) | `128` |
| <a id="animate_fps"></a>[`animate_fps`](background.md#animate_fps) | `0` |

Fields: [`path`](background.md#path), [`texture`](background.md#texture)

## `[bindings]`

| Setting | Default |
| --- | --- |
| <a id="disable_defaults"></a>[`disable_defaults`](bindings.md#disable_defaults) | `[]` |

## `[keybindings]`

See [Actions](actions.md#programs), [Keys and gestures](bindings.md), [Default keys](keys.md#keyboard).

## `[mouse]`

| Setting | Default |
| --- | --- |
| <a id="resize_on_border"></a>[`resize_on_border`](windows.md#resize_on_border) | `true` |
| <a id="decoration_resize_snapped"></a>[`decoration_resize_snapped`](snapping.md#decoration_resize_snapped) | `true` |
| <a id="decoration_maximize_snapped"></a>[`decoration_maximize_snapped`](snapping.md#decoration_maximize_snapped) | `true` |

See [Actions](actions.md#mouse), [Keys and gestures](bindings.md).

## `[mouse.on-window]`

See [Default keys](keys.md#over-a-window-1).

## `[mouse.on-canvas]`

See [Default keys](keys.md#over-the-empty-canvas-1).

## `[mouse.anywhere]`

See [Keys and gestures](bindings.md), [Default keys](keys.md#anywhere-1).

## `[gestures]`

| Setting | Default |
| --- | --- |
| <a id="swipe_threshold"></a>[`swipe_threshold`](bindings.md#swipe_threshold) | `12.0` |
| <a id="pinch_in_threshold"></a>[`pinch_in_threshold`](bindings.md#pinch_in_threshold) | `0.85` |
| <a id="pinch_out_threshold"></a>[`pinch_out_threshold`](bindings.md#pinch_out_threshold) | `1.15` |

See [Actions](actions.md#gestures).

## `[gestures.on-window]`

See [Keys and gestures](bindings.md), [Default keys](keys.md#over-a-window).

## `[gestures.on-canvas]`

See [Default keys](keys.md#over-the-empty-canvas).

## `[gestures.anywhere]`

See [Keys and gestures](bindings.md), [Default keys](keys.md#anywhere).

## `[touch]`

| Setting | Default |
| --- | --- |
| <a id="swipe_threshold-1"></a>[`swipe_threshold`](bindings.md#swipe_threshold-1) | `15.0` |
| <a id="pinch_in_threshold-1"></a>[`pinch_in_threshold`](bindings.md#pinch_in_threshold-1) | `0.85` |
| <a id="pinch_out_threshold-1"></a>[`pinch_out_threshold`](bindings.md#pinch_out_threshold-1) | `1.15` |
| <a id="tap_time"></a>[`tap_time`](bindings.md#tap_time) | `250` |
| <a id="double_tap_time"></a>[`double_tap_time`](bindings.md#double_tap_time) | `300` |
| <a id="hold_time"></a>[`hold_time`](bindings.md#hold_time) | `350` |
| <a id="tap_travel"></a>[`tap_travel`](bindings.md#tap_travel) | `2.0` |

## `[touch.on-window]`

See [Default keys](keys.md#over-a-window-2).

## `[touch.on-canvas]`

See [Default keys](keys.md#over-the-empty-canvas-2).

## `[touch.anywhere]`

See [Keys and gestures](bindings.md), [Default keys](keys.md#anywhere-2).

## `[xwayland]`

| Setting | Default |
| --- | --- |
| <a id="enabled-1"></a>[`enabled`](x11.md#enabled) | `true` |
| <a id="path"></a>[`path`](x11.md#path) | `"xwayland-satellite"` |

## `[backend]`

| Setting | Default |
| --- | --- |
| <a id="render_gpu"></a>[`render_gpu`](monitors.md#render_gpu) | `"auto"` |
| <a id="gpus"></a>[`gpus`](monitors.md#gpus) | `"all"` |
| <a id="wait_for_frame_completion"></a>[`wait_for_frame_completion`](monitors.md#wait_for_frame_completion) | `false` |
| <a id="disable_direct_scanout"></a>[`disable_direct_scanout`](monitors.md#disable_direct_scanout) | `false` |
| <a id="disable_explicit_sync"></a>[`disable_explicit_sync`](monitors.md#disable_explicit_sync) | `false` |
| <a id="disable_hardware_cursor"></a>[`disable_hardware_cursor`](monitors.md#disable_hardware_cursor) | `false` |
| <a id="max_capture_fps"></a>[`max_capture_fps`](screenshots.md#max_capture_fps) | `0` |

## `[output.outline]`

| Setting | Default |
| --- | --- |
| <a id="color-1"></a>[`color`](several-monitors.md#color) | `"#77767b"` |
| <a id="thickness-1"></a>[`thickness`](several-monitors.md#thickness) | `1` |
| <a id="opacity-2"></a>[`opacity`](several-monitors.md#opacity) | `1.0` |

## Outputs

Fields: [`name`](monitors.md#name), [`scale`](monitors.md#scale), [`mode`](monitors.md#mode), [`position`](monitors.md#position), [`transform`](monitors.md#transform), [`focus_placement`](monitors.md#focus_placement), [`outer_gap`](monitors.md#outer_gap), [`hot_corners`](monitors.md#hot_corners)

## Hot corners

Fields: [`top_left`](monitors.md#top_left), [`top_right`](monitors.md#top_right), [`bottom_left`](monitors.md#bottom_left), [`bottom_right`](monitors.md#bottom_right), [`threshold`](monitors.md#threshold), [`disable_when_fullscreen`](monitors.md#disable_when_fullscreen), [`disable_while_dragging`](monitors.md#disable_while_dragging)

## Window rules

Fields: [`app_id`](window-rules.md#app_id), [`title`](window-rules.md#title), [`position`](rules-placement.md#position), [`size`](rules-placement.md#size), [`fullscreen`](rules-placement.md#fullscreen), [`focus_on_open`](rules-placement.md#focus_on_open), [`focus_on_request`](rules-placement.md#focus_on_request), [`snap`](rules-placement.md#snap), [`resize_on_border`](rules-placement.md#resize_on_border), [`output`](rules-placement.md#output), [`pinned_to_screen`](rules-placement.md#pinned_to_screen), [`widget`](rules-placement.md#widget), [`preserve_aspect_ratio`](rules-placement.md#preserve_aspect_ratio), [`decoration`](rules-look.md#decoration), [`opacity`](rules-look.md#opacity), [`blur`](rules-look.md#blur), [`border_width`](rules-look.md#border_width), [`border_color`](rules-look.md#border_color), [`border_color_focused`](rules-look.md#border_color_focused), [`corner_radius`](rules-look.md#corner_radius), [`shadow`](rules-look.md#shadow), [`capture`](screenshots.md#capture), [`confine_pointer`](rules-input.md#confine_pointer), [`scroll_factor`](rules-input.md#scroll_factor), [`pass_keys`](rules-input.md#pass_keys), [`pass_mouse`](rules-input.md#pass_mouse), [`suspend_on_close`](rules-placement.md#suspend_on_close), [`restore_windows`](rules-placement.md#restore_windows)

## Layer rules

Fields: [`namespace`](layer-rules.md#namespace), [`position`](layer-rules.md#position), [`layer_order`](layer-rules.md#layer_order), [`opacity`](layer-rules.md#opacity), [`blur`](layer-rules.md#blur), [`border_width`](layer-rules.md#border_width), [`border_color`](layer-rules.md#border_color), [`corner_radius`](layer-rules.md#corner_radius), [`shadow`](layer-rules.md#shadow), [`capture`](layer-rules.md#capture), [`click_through`](layer-rules.md#click_through)

<!-- /settings -->
