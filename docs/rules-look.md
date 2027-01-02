# Look of one app

<!-- description: Window rules for title bar, transparency, blur, border, corners and shadow of one app. -->

Window rules for title bar, transparency, border, corners and shadow. The same settings for
all windows are on [Look of windows](appearance.md).
[How they work](window-rules.md) explains rules in general.

```toml
[[window_rules]]
app_id  = "Alacritty"
opacity = 0.85
blur    = true
```

## Title bar

<!-- settings: window_rules.decoration -->

In each `[[window_rules]]` entry:

### `decoration`

Who draws the title bar (default: `default_mode` of `[decorations]`).

- `"client"`: the app.
- `"server"`: driftwm.
- `"minimal"`: nobody. Shadow, corners and border stay.
- `"none"`: nobody, and no shadow, corners or border, also if a rule sets them.

<!-- /settings -->

The action `toggle-decoration` changes it for an open window, until the window closes.

## Transparency and blur

<!-- settings: window_rules.opacity, window_rules.blur -->

In each `[[window_rules]]` entry:

### `opacity`

From 0.0 to 1.0. It stays the same with and without the focus (default: `opacity` and `opacity_focused` of `[decorations]`).

### `blur`

`true` blurs what is behind the window. It costs GPU time, less when zoomed out. `false` doesn't undo `blur` of `[decorations]`.

<!-- /settings -->

`opacity = 1.0` keeps a video or a picture solid when `[decorations]` makes the other windows
transparent. `driftwm msg opacity` changes an open window.

### In fullscreen

A window with `opacity` from a rule or from `driftwm msg opacity` shows the canvas behind it in
fullscreen too, and not black. One that is transparent only through `[decorations]` gets solid in
fullscreen. What shows is the
[`[background]`](background.md) of driftwm and
[layer surfaces placed on the canvas](window-rules.md#panels-and-other-layer-surfaces).
Other windows, stand-ins and panels don't show through, and neither does a wallpaper program
such as `swaybg`: with `type = "none"` the window is on black. To see a wallpaper there, set it
in `[background]`. Only layer surfaces on the layer Overlay come on top of a fullscreen window.

Leave games solid. With a transparent fullscreen window, driftwm draws the canvas below it in
every frame and can't hand the picture of the app straight to the monitor.

## Border, corners and shadow

<!-- settings: window_rules.border_width, window_rules.border_type, window_rules.border_color, window_rules.border_color_focused, window_rules.corner_radius, window_rules.shadow -->

In each `[[window_rules]]` entry:

### `border_width`

In pixels. 0 is no border. Not with the decoration "none".

### `border_type`

"window" around the full frame, or "corners" around the rounded corners.

### `border_color`

"#rrggbb" or "#rrggbbaa", without the focus.

### `border_color_focused`

"#rrggbb" or "#rrggbbaa", with the focus.

### `corner_radius`

In pixels. Not with the decoration "none".

### `shadow`

`true` or `false`. Not with the decoration "none".

<!-- /settings -->
