# Examples of window rules

<!-- description: Window rules to copy: drop-down terminal, games, picture-in-picture, clocks and pictures on the canvas. -->

Rules to copy into the config. `driftwm msg state` shows the `app_id` and `title` of an open
window, and [How they work](window-rules.md) explains the rest.

## Terminal

### Transparent, with blur

```toml
[[window_rules]]
app_id  = "kitty"
opacity = 0.85
blur    = true
```

### Drop-down terminal on one key

```toml
[keybindings]
"mod+grave" = "spawn driftwm-summon dropdown-term foot --app-id dropdown-term"

[[window_rules]]
app_id           = "dropdown-term"
pinned_to_screen = true
position         = [0, 150]
size             = [1000, 400]
```

The first press starts the terminal, pinned to the screen. The next one sends it to the middle
of the canvas, where it is an ordinary window, and the one after that brings it back.

The script is [`extras/scripts/driftwm-summon`](../extras/scripts/driftwm-summon) and needs
python3. Copy it to a folder on the `PATH`, or write its full path in the binding.
`--home X Y` sets another point on the canvas. The script is a few calls of
[`driftwm msg`](ipc.md), so it is a start for others like it.

`extras/install.sh` puts it into `~/.config/driftwm/scripts/`, but together with a whole
[example setup](desktop.md#the-setup-in-extras) that also installs its own config and
fuzzel theme. A file with the same name moves to a `.bak` first.

## Games

### All keys to the game

```toml
[[window_rules]]
app_id    = "/^steam_app_\\d+$/"
pass_keys = true
```

### Only some keys

`Mod+Q` and the other keys of driftwm keep working:

```toml
[[window_rules]]
app_id    = "factorio"
pass_keys = ["mod+return", "mod+f"]
```

### The pointer stays in the game

```toml
[[window_rules]]
app_id          = "steam_app_*"
confine_pointer = "fullscreen"
```

There is [a key for the other monitor](rules-input.md#getting-out).

### Always on one monitor

```toml
[[window_rules]]
app_id     = "steam_app_*"
fullscreen = true
output     = "DP-1"
```

## `Alt` + drag in Blender

```toml
[[window_rules]]
app_id     = "blender"
pass_mouse = ["alt+left", "alt+middle", "alt+right"]
```

## Video in a corner of the screen

```toml
[[window_rules]]
title                 = "Picture-in-Picture"
pinned_to_screen      = "bottom-right"
position              = [20, 20]
size                  = [570, 320]
preserve_aspect_ratio = true
decoration            = "none"
```

## Overlay that doesn't take the focus

```toml
[[window_rules]]
title            = "my-hud"
pinned_to_screen = true
focus_on_open    = false
```

## Widgets

### Clock on the canvas

```toml
[[window_rules]]
app_id     = "my-clock"
position   = [0, 0]
widget     = true
decoration = "none"
```

### With a border and shadow

`"minimal"` keeps the border, the corners and the shadow. `"none"` has none of them.

```toml
[[window_rules]]
app_id               = "my-clock"
widget               = true
decoration           = "minimal"
border_width         = 2
border_color         = "#5c5c5c"
border_color_focused = "#7aa2f7"
corner_radius        = 8
shadow               = true
```

### Panel at a fixed place

```toml
[[window_rules]]
app_id   = "myapp-panel"
size     = [400, 800]
position = [960, 0]
widget   = true
```

### Pictures and text

[`extras/scripts/driftwm-decal`](../extras/scripts/driftwm-decal) shows a PNG or SVG as a
window without a frame: a list of keys, a logo, a name for a part of the canvas. The
background shows through where the picture is transparent. The script needs python-gobject and
gtk4. Each run opens one picture, and the rule finds it by its title:

```toml
autostart = [
    "driftwm-decal ~/decals/shortcuts.svg --title shortcuts",
    "driftwm-decal ~/decals/logo.png      --title logo",
]

[[window_rules]]
title      = "shortcuts"
widget     = true
decoration = "none"
position   = [1200, -400]
size       = [420, 130]

[[window_rules]]
title      = "logo"
widget     = true
decoration = "none"
position   = [-800, 600]
size       = [256, 256]
```

Copy the script to a folder on the `PATH`, or write its full path in `autostart`.

## No shadow for one app

```toml
[[window_rules]]
app_id = "firefox"
shadow = false
```

## Empty window titled "winit window"

Some iced and libcosmic apps, such as cosmic-term, open a small helper window with this
title. As a widget it is out of the way:

```toml
[[window_rules]]
title  = "winit window"
widget = true
```
