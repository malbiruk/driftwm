# Getting started

<!-- description: The first session in driftwm: start it, find the way on the canvas and change the first settings. -->

The session needs driftwm, a terminal and a launcher: see [Install](install.md).

Windows lie on one endless canvas, and the screen is a camera that looks at a part of
it. There are no workspaces, and a window can't be minimized.

`Mod` is the Super key.

> [!TIP]
> To try it without logging out, run `driftwm` in a terminal. It opens as a window
> on the current desktop, and `Mod` is `Alt` there. Only the mouse and the keyboard work:
> gestures with 3 or 4 fingers don't reach it. The desktop may also keep keys such
> as `Alt+Tab` for itself. Nothing in it is saved.

## 1. Starting

driftwm starts from the login screen, where **driftwm** is an entry in the session menu.
Without a login screen, `driftwm-session` in a text console starts it.

The canvas starts empty, without a panel or a menu.

## 2. Opening windows

- `Mod+Return` opens a terminal.
- `Mod+D` opens the launcher, which starts other programs.

If nothing opens, the terminal or the launcher is missing: see
[Troubleshooting](troubleshooting.md#modreturn-or-modd-opens-nothing).

The second window opens beside the first one or below it, and the camera moves to it.
A few more windows make the next steps clearer. `Mod+Q` closes a window.

## 3. Moving around

| Action                | Trackpad                                    | Mouse                         | Keyboard              |
| --------------------- | ------------------------------------------- | ----------------------------- | --------------------- |
| Move the view         | swipe with 3 fingers                        | drag the empty canvas, or `Mod` + drag anywhere | `Mod+Ctrl+Shift+arrow` |
| Zoom                  | pinch with 3 fingers                        | wheel over the empty canvas, or `Mod` + wheel anywhere | `Mod+-`, `Mod+=`      |
| Go to the next window | swipe with 4 fingers                        | `Mod+Ctrl` + drag             | `Mod+arrow`           |
| See all windows       | pinch in with 4 fingers                     |                               | `Mod+W`               |
| Move a window         | tap with 3 fingers, then swipe with 3 at once | `Alt` + drag                  | `Mod+Shift+arrow`     |
| Resize a window       | `Alt` + swipe with 3 fingers                | `Alt` + right button drag     | `Mod+Ctrl+arrow`      |
| Maximize a window     |                                             | `Alt` + middle click          | `Mod+M`, again to undo |

- **Two fingers, a drag and the wheel depend on what is under the pointer.** Over a
  window they go to the app. Over the empty canvas, a drag or a scroll with two
  fingers moves the view, and the wheel or a pinch with two fingers zooms. With
  `Mod` held, they do so over a window too.
- **On a small trackpad, `Mod` + 3 fingers does what 4 fingers do.**
- **100% is the closest zoom.** Zooming in stops when windows have their real size.

A window dragged next to another one, by its title bar or with `Alt`, snaps to it.
Snapped windows are a group, called a cluster in the config. When one is resized,
the others stay attached. `Alt+Shift` + drag moves them all. At the edge of the
screen, the view [moves along](navigation.md#edge-panning) with a dragged window.

## 4. Finding the way back

- **`Mod+A` goes home**, to the middle of the canvas, where the session starts. A second
  press returns to where it was, also after a small move: while the middle is in view at
  100% zoom, the view is still at home. Right after the start there is nowhere to return
  to, and the key does nothing. On a trackpad, a pinch out with 4 fingers does the same.
- **`Mod+W` shows every window** at once. From there, `Mod+X` goes to the one under the
  pointer, or `Mod+W` again returns to the view from before.
- **`Alt+Tab`** goes through the windows, the last used first.
- **`Mod+C`** goes to the window that has the focus, the last one clicked, and
  puts it in the middle of the screen at 100% zoom. After a click on the empty
  canvas no window has it, and `Mod+C` goes to the window nearest to the middle
  of the view.

Pinned and fullscreen windows [belong to the screen](windows.md#on-the-canvas-or-on-the-screen).
A pinned window stays in place while the view moves. Moving the view ends fullscreen.

`Mod+1` to `Mod+4` jump to four bookmarks, which are empty places away from home at
first. `Mod+Shift+1` saves the current view as bookmark 1.

## 5. Locking and quitting

- `Mod+L` locks the screen, if `swaylock` is installed.
- **`Mod+Ctrl+Shift+Q` quits driftwm at once, without asking.** The apps end too, so
  unsaved work is lost.

At the next start the view comes back. In the place of most windows that were open
there is a [stand-in](suspend.md), a box with the app's name. A click on the name starts the
app again there. [Restore after a restart](session.md) describes how to change that.

## A full desktop

driftwm alone is a bare canvas. [`extras/`](../extras/) in the repository is a setup made for
it: a config, a lock screen that also locks before sleep, a launcher that finds open and
suspended windows too, frosted terminals, a photo of the sea as the background, and a sheet of
shortcuts at home. [flotsam](https://github.com/malbiruk/flotsam), an island at the top of the
screen with a control center and notifications, comes with it if wanted.

```bash
git clone https://github.com/malbiruk/driftwm.git
cd driftwm/extras
./install.sh
```

The script copies the files into `~/.config/driftwm/`, with a launcher theme in
`~/.config/fuzzel/` and, when flotsam is installed and has no config yet, one in
`~/.config/flotsam/`. A file of the same name from before moves to a backup,
`<file>.<date>.bak`. At the end it lists the programs still missing, with one command that
installs them. After that, a logout and a login load the new setup. [Its README](../extras/README.md)
lists what else is in it, and how to change or remove each part.

There are other ways to a full desktop: a complete shell such as Noctalia, or single
programs for the panel and the notifications. [Bars and shells](desktop.md) lists them.

## First settings

All settings are in one file, `~/.config/driftwm/config.toml`. At first there is no such
file, and driftwm runs on its defaults. The keyboard layout is the system's, and the scale
of each monitor follows its size and resolution. Both can be set by hand:

```toml
[input.keyboard]
layout = "us,ru"                    # two layouts
options = "grp:win_space_toggle"    # Super+Space switches between them

[[outputs]]
name = "eDP-1"                      # `driftwm msg state` lists the names
scale = 1.5                         # 1.0 is 100%
```

Most changes apply on saving the file. `autostart`, `[xwayland]` and the graphics card
chosen in `[backend]` wait for the next start, and window rules apply to windows opened
after the save. A mistake in the file shows as a message at the bottom of the screen
until it is fixed, and `driftwm --check-config` prints the details.

[All settings](config.md) has every option with its default, and
[How the config works](config-file.md) explains the file. The same list is on the disk as
`/etc/driftwm/config.reference.toml`, except on NixOS.

Where to go next:

- [Moving around](navigation.md) and [Windows](windows.md): what the default
  keys and gestures do.
- [Bars and shells](desktop.md): a panel, notifications, screen
  sharing, or a complete shell.
- [Background](background.md): wallpapers and shaders.
- [Default keys](keys.md): all keys, gestures and mouse buttons.
  `driftwm msg bindings` prints the ones in use.
- [Troubleshooting](troubleshooting.md): common problems, and where the log is.
