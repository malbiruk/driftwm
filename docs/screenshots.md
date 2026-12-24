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

- The rule counts for windows that [open after it](window-rules.md#when-a-rule-counts). An open
  window has to be closed and opened again.
- Match a window by `app_id`, not by `title`, which many apps set too late. A dialog or X11 menu
  with another `app_id` needs a rule of its own.
- `driftwm msg state` shows `no-capture` at every hidden window and panel.
- Menus and popups of a hidden window are left out, and so is what is dragged out of it.
- The pointer image that an app draws itself is left out while the app has something hidden open,
  and then until the app sets another. While a button is held or a pen is used, it stays left out
  until the pointer goes to another window.
- All X11 apps count as one app. Beside a hidden X11 window, the menus, the pointer images and the
  windows without an `app_id` of every X11 app are hidden too. Such menus and windows stay hidden
  when the hidden window closes. While that window isn't open, the tray menu of its app is in the
  picture.
- The [stand-in](suspend.md) of a hidden window is black too. After a restart, a rule hides it by
  its `app_id` alone, even if the rule also has a `title`.
- A blurred window or panel has no blur in the picture while something hidden is behind or close
  to it. One hidden panel on the layer Bottom or Background can take the blur out of every window.
- The title, place and size are not hidden. Panels and other programs list the title, and a
  program that records can tell when something in the box changes.
- A program that reads the picture straight from the graphics card still records the window, and
  any X11 program can read an X11 window.
