# Screenshots and screen sharing

<!-- description: Take screenshots of the screen or of the whole canvas, and share or record the screen. -->

## Screenshots

`Print` copies the whole screen to the clipboard, `Shift+Print` a region, and `Ctrl+Print` the
focused window with its shadow. The keys use `grim`, `slurp` and `wl-clipboard`, and save no
file. This saves one:

```toml
[keybindings]
"Print" = "spawn grim ~/Pictures/$(date +%Y%m%d-%H%M%S).png"
```

## Screenshots of the canvas

`driftwm msg screenshot` draws the canvas anew instead of copying the screen. So it can take
what isn't in view, and in a higher resolution:

```bash
driftwm msg screenshot all -o canvas.png               # all windows
driftwm msg screenshot window -o window.png            # the focused window with its shadow
driftwm msg screenshot window -o - | wl-copy           # the same, to the clipboard, as Ctrl+Print does
```

[CLI](cli.md#driftwm-msg-screenshot) lists all it can do. On a
[canvas with a border](canvas.md#a-canvas-with-a-border), a picture of the view, of all
windows or of a region is black beyond the border, unless `void = false`. The line along the
border isn't in it.

## Screen sharing and recording

Browsers, OBS and chat programs record the screen through a portal, a small service between the
app and the compositor. It needs:

- `xdg-desktop-portal-wlr`, which driftwm selects by itself,
- `slurp`, to click the monitor to share,
- a menu program, to choose a window: wofi with every version of the portal, wmenu, rofi and
  bemenu from 0.8.0, mew and fuzzel from 0.8.2.

Install them, then log out and in. Sharing a single window needs version 0.8.0 of the portal or
newer. Debian 13 and Ubuntu 24.04 have 0.7.1, which shares whole monitors.

Screenshot programs such as Flameshot use the same portal. `xdg-desktop-portal-cosmic` works
for screen sharing too and has its own menu.

<!-- settings: backend.max_capture_fps -->

In `[backend]`:

### `max_capture_fps`

Default: `0`

Frames per second for screen sharing and recording. 0 is no limit, and 30 or 60 save work during a game. Screenshots have no limit.

<!-- /settings -->

## The rule for a window

<!-- settings: window_rules.capture -->

In each `[[window_rules]]` entry:

### `capture`

`true` or `false`, without effect.

<!-- /settings -->
