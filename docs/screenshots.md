# Screenshots and screen sharing

<!-- description: Take screenshots of the screen or of the whole canvas, share or record the screen, and hide a window from all that. -->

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

## Hiding a window

A window or panel with `capture = false` is a black box in every screenshot, recording and
shared screen. On the screen it looks as always. This hides a password manager and
notifications:

```toml
[[window_rules]]
app_id  = "org.keepassxc.KeePassXC"
capture = false

[[layer_rules]]
namespace = "notifications"
capture   = false
```

<!-- settings: window_rules.capture -->

In each `[[window_rules]]` entry:

### `capture`

`false` shows it black in screenshots, recordings and screen sharing (default: true).

<!-- /settings -->

- The rule counts for windows that [open after it](window-rules.md#when-a-rule-counts). One that
  is already open has to be closed and opened again.
- Match a window by `app_id`. Many apps set the title only after the window has opened, and then
  a rule with that `title` hides nothing. A dialog with another `app_id` needs a rule of its own.
- `driftwm msg state` shows `no-capture` at every window and panel that is hidden.
- Menus and popups of a hidden window are left out, and so is what is dragged out of it. A
  recording of only that window is all black.
- Some apps draw their own pointer image. While such an app has something hidden open, its pointer
  image is left out too. All X11 apps count as one here: a hidden X11 window also takes the menus
  and pointer images of the other X11 apps out of the picture.
- The [stand-in](suspend.md) of a hidden window is a black box too. After a restart, a rule hides
  it by its `app_id` alone, even if the rule also has a `title`.
- A blurred window or panel has no blur in the picture while something hidden is behind or close
  to it. One hidden panel on the layer Bottom or Background can take the blur out of every window.
- The title is not hidden: panels and other programs still list it. A recording also shows where
  the box is and how big it is, and the program that records can tell when something in it
  changes.
- A program that reads the picture straight from the graphics card still records the window. An
  X11 window can also be read by any other X11 program.
