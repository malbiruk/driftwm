# Actions

<!-- description: Every action that a key, mouse button or gesture can run in driftwm, with what it does. -->

What a [key, mouse button or gesture](bindings.md) can do. `driftwm msg action` runs one from
a script:

```bash
driftwm msg action zoom-to-fit
```

A cluster is a [group of snapped windows](snapping.md). `<dir>` is `up`, `down`, `left`,
`right`, `up-left`, `up-right`, `down-left` or `down-right`. `move-to-snap` and
`resize-to-snap` take only the first four.

Every action ends [fullscreen](windows.md#fullscreen) on the monitor that has the pointer, except
`spawn`, `spawn-locked`, `reload-config`, `switch-layout`, `toggle-cursor-pan`, `set-trackpad`,
`send-to-output`, `send-cursor-to-output`, `toggle-click-through`, `toggle-decoration` and
`quit`.

## Programs

<!-- settings: keybindings.program-actions -->

| Action | What it does |
| --- | --- |
| `exec <cmd>` | Start an app. The pointer shows that it loads, and fullscreen ends. |
| `exec-terminal` | Open `$TERMINAL`, or the first of foot, alacritty, ptyxis, kitty, wezterm, gnome-terminal and konsole that is installed. |
| `exec-launcher` | Open `$LAUNCHER`, or the first of fuzzel, wofi, rofi, bemenu-run, wmenu-run, tofi-drun and mew-run that is installed. |
| `spawn <cmd>` | Run a command that opens no window. Fullscreen stays. |
| `spawn-locked <cmd>` | Like spawn, and as a key it also works while the screen is locked. Anyone at the keyboard can use it then, so keep it to commands such as volume. A window would open behind the lock. |

<!-- /settings -->

## Windows

<!-- settings: keybindings.window-actions -->

| Action | What it does |
| --- | --- |
| `close-window` | Close the focused window. |
| `suspend-window` | Close it and leave a stand-in that starts the app again. The app needs a .desktop entry or a relaunch command. On a stand-in, remove the stand-in. |
| `toggle-fullscreen` | Fullscreen on or off. |
| `maximize-window` | Maximize the focused window, again to restore it. |
| `maximize-window-snapped` | The same, and its cluster moves along. |
| `fill-window` | Grow the focused window into the free space around it, again to restore it. |
| `toggle-pin-to-screen` | Pin the focused window to the screen, so that it stays while the canvas moves, or unpin it. |
| `toggle-click-through` | Let the mouse, touch and pen through the focused window to what is behind it, or stop that. With a click-through window under the pointer, turn it off there and focus that window. |
| `toggle-decoration <mode>` | Switch the focused window to server, minimal or none, the modes of the decoration rule. Again to go back to the mode it opened with. Windows in the mode client, and windows that are maximized, filled, fullscreen, pinned or widgets, stay as they are. |
| `move-to-snap <dir>` | Move the focused window to the next place where it snaps, or by `nudge_step` if there is none. Never onto another window. |
| `nudge-window <dir>` | Move the focused window by `nudge_step`. |
| `resize-to-snap <dir>` | Right and down grow the right and bottom edge to the next snap stop, never over a window. Left and up pull it back to the stop before, or by `resize_step` if there is none. Beside a longer window it also stops half a gap before the middle of that one, so two windows can share its length. |
| `grow-window <dir>` | Push that edge of the focused window out by `resize_step`. |
| `shrink-window <dir>` | Pull that edge of the focused window in by `resize_step`. |
| `move-to-bookmark <name>` | Move the focused window to a bookmark. |
| `send-to-output <dir>` | Move the focused window into the view of the monitor in that direction. |

<!-- /settings -->

## View

<!-- settings: keybindings.view-actions -->

| Action | What it does |
| --- | --- |
| `focus-nearest <dir>` | Focus the nearest window in that direction. |
| `center-nearest <dir>` | The same, and always move the view so that the window is at `focus_placement`. |
| `cycle-windows forward` | Go through the windows, the last used first. |
| `cycle-windows backward` | The other way. |
| `center-window` | Go to the focused window, at 100% zoom. With none, to the one nearest to the middle of the screen. |
| `focus-center` | Focus the window under the pointer and go to it. A pinned window only takes the focus. With no window there it is `center-window`. |
| `home-toggle` | Go home, and back. |
| `go-to-bookmark <name>` | Go to a bookmark. |
| `set-bookmark <name>` | Save the middle of the view as a bookmark. |
| `zoom-to-fit` | Zoom out until every window is in view, and back. |
| `zoom-to-fit-snapped` | Show the cluster of the focused window, and back. |
| `zoom-in` | Zoom in by one step. |
| `zoom-out` | Zoom out by one step. |
| `zoom-reset` | Zoom to 100%. |
| `pan-viewport <dir>` | Move the view by `pan_step`. |

<!-- /settings -->

## Other

<!-- settings: keybindings.other-actions -->

| Action | What it does |
| --- | --- |
| `send-cursor-to-output <dir>` | Move the pointer to the monitor in that direction. |
| `toggle-cursor-pan` | Turn the edge pan of the pointer on or off, see `[navigation.edge_pan]`. |
| `set-trackpad on\|off\|toggle` | Turn every trackpad on or off, until driftwm quits. |
| `switch-layout <target>` | Change the keyboard layout: next, prev, or its number, where 0 is the first. As a key or a tap it also works while the screen is locked. |
| `reload-config` | Read the config file again. |
| `quit` | Quit driftwm. |
| `none` | Remove this binding. |

<!-- /settings -->

## Mouse

These are only for the tables below `[mouse]`. Buttons, `wheel-up` and `wheel-down` also take
the actions above.

<!-- settings: mouse.mouse-actions -->

| Action | What it does |
| --- | --- |
| `move-window` | Move the window. |
| `move-snapped-windows` | Move the window and its cluster. |
| `resize-window` | Resize the window. |
| `resize-window-snapped` | Resize the window, its cluster gives way. |
| `pan-viewport` | Move the view, with a drag or by scrolling. |
| `zoom` | Zoom, by scrolling. |
| `focus-nearest` | Focus the nearest window. It goes the way the canvas would move: drag to the left, focus to the right. |
| `center-nearest` | The same, and always go to the window. |
| `adaptive-pan focus <ms>` | A drag shorter than this time is `focus-nearest`, a longer one moves the view. |
| `adaptive-pan center <ms>` | A drag shorter than this time is `center-nearest`, a longer one moves the view. |

<!-- /settings -->

## Gestures

These follow the fingers, on the trackpad and on the touchscreen. A gesture that runs once
takes the actions above.

<!-- settings: gestures.continuous-actions -->

| Action | What it does |
| --- | --- |
| `pan-viewport` | Move the view, with a plain swipe. |
| `zoom` | Zoom, with a pinch. |
| `move-window` | Move the window, with a swipe, also one that begins with a tap or a hold. |
| `move-snapped-windows` | Move the window and its cluster, with the same swipes. |
| `resize-window` | Resize the window, with the same swipes. |
| `resize-window-snapped` | Resize the window, its cluster gives way, with the same swipes. |
| `adaptive-pan focus <ms>` | A swipe shorter than this time is `focus-nearest`, a longer one moves the view. |
| `adaptive-pan center <ms>` | A swipe shorter than this time is `center-nearest`, a longer one moves the view. |

<!-- /settings -->
