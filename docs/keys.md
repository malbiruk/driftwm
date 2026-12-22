# Default keys

<!-- description: Every default key, trackpad gesture, mouse button and touchscreen gesture of driftwm. -->

Every key, gesture and mouse button that driftwm sets by default. `driftwm msg bindings`
prints the ones in effect, and [Keys and gestures](bindings.md) says how to change them. A
cluster is a [group of snapped windows](snapping.md).

`Mod` is the Super key, or `Alt` when driftwm runs in a window on another desktop. With `Alt` as
`Mod`, some of the bindings here would be the same, and the ones over a window win: `Alt` + left
button there moves the window, and `Alt` + 3-finger swipe resizes it. No key is set for
`send-to-output` then, and no button for `fill-window`.

## Keyboard

<!-- settings: keybindings.defaults -->

In `[keybindings]`:

Programs and session:

| Keys | Action | Name in the config |
| --- | --- | --- |
| `Mod+Return` | Open a terminal | `exec-terminal` |
| `Mod+D` | Open the launcher | `exec-launcher` |
| `Mod+L` | Lock the screen | `spawn swaylock -f -c 000000 -kl` |
| `Print` | Copy the screen to the clipboard | `spawn grim - \| wl-copy` |
| `Shift+Print` | Copy a region to the clipboard | `spawn grim -g \"$(slurp -d)\" - \| wl-copy` |
| `Ctrl+Print` | Copy the focused window with its shadow, without what is behind it | `spawn driftwm msg screenshot window -o - \| wl-copy` |
| `Mod+Ctrl+Shift+Q` | Quit driftwm | `quit` |

Windows:

| Keys | Action | Name in the config |
| --- | --- | --- |
| `Mod+Q` | Close the focused window | `close-window` |
| `Mod+Shift+Q` | Suspend it: the app closes and leaves a stand-in | `suspend-window` |
| `Mod+M` | Maximize or restore, its cluster moves along | `maximize-window-snapped` |
| `Mod+Shift+M` | Maximize or restore the window alone | `maximize-window` |
| `Mod+F` | Fullscreen on or off | `toggle-fullscreen` |
| `Mod+T` | Pin to the screen, or unpin | `toggle-pin-to-screen` |
| `Mod+Shift` + arrow | Move to the next place where it snaps | `move-to-snap <dir>` |
| `Mod+Ctrl` + arrow | Resize to the next snap stop: right and down grow, left and up shrink | `resize-to-snap <dir>` |
| `Mod+Alt` + arrow | Send into the view of the monitor in that direction | `send-to-output <dir>` |

View:

| Keys | Action | Name in the config |
| --- | --- | --- |
| `Mod` + arrow | Go to the nearest window in that direction | `focus-nearest <dir>` |
| `Alt+Tab` | Go through the windows, the last used first | `cycle-windows forward` |
| `Alt+Shift+Tab` | Go through the windows the other way | `cycle-windows backward` |
| `Mod+C` | Go to the focused window | `center-window` |
| `Mod+X` | Focus the window under the pointer and go to it | `focus-center` |
| `Mod+A` | Go home, the middle of the canvas, and back | `home-toggle` |
| `Mod+W` | Show all windows, and back | `zoom-to-fit` |
| `Mod+Shift+W` | Show the cluster of the focused window, and back | `zoom-to-fit-snapped` |
| `Mod+1` to `Mod+4` | Go to bookmark 1 to 4 | `go-to-bookmark 1` to `4` |
| `Mod+Shift+1` to `Mod+Shift+4` | Save the view as bookmark 1 to 4 | `set-bookmark 1` to `4` |
| `Mod+=` | Zoom in | `zoom-in` |
| `Mod+-` | Zoom out | `zoom-out` |
| `Mod+0` | Zoom to 100% | `zoom-reset` |
| `Mod+Ctrl+Shift` + arrow | Move the view | `pan-viewport <dir>` |

Volume, brightness and media keys. They also work while the screen is locked:

| Keys | Action | Name in the config |
| --- | --- | --- |
| `XF86AudioRaiseVolume` | Louder | `spawn-locked wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%+` |
| `XF86AudioLowerVolume` | Quieter | `spawn-locked wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%-` |
| `XF86AudioMute` | Sound off or on | `spawn-locked wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle` |
| `XF86MonBrightnessUp` | Brighter | `spawn-locked brightnessctl set +5%` |
| `XF86MonBrightnessDown` | Darker | `spawn-locked brightnessctl set 5%-` |
| `XF86AudioPlay` | Play or pause | `spawn-locked playerctl play-pause` |
| `XF86AudioPause` | Play or pause | `spawn-locked playerctl play-pause` |
| `XF86AudioNext` | Next track | `spawn-locked playerctl next` |
| `XF86AudioPrev` | Previous track | `spawn-locked playerctl previous` |
| `XF86AudioStop` | Stop | `spawn-locked playerctl stop` |

<!-- /settings -->

`Ctrl+Alt+F1` to `F12` switch to another text console. These are fixed and not in the config.

## Trackpad

### Over a window

<!-- settings: gestures.on-window.defaults -->

In `[gestures.on-window]`:

| Gesture | Action | Name in the config |
| --- | --- | --- |
| 3-finger doubletap swipe | Move the window: tap with 3 fingers, then swipe with 3 | `move-window` |
| `Alt` + 3-finger swipe | Resize the window, its cluster gives way | `resize-window-snapped` |
| `Alt+Shift` + 3-finger swipe | Resize the window alone | `resize-window` |

<!-- /settings -->

### Over the empty canvas

<!-- settings: gestures.on-canvas.defaults -->

In `[gestures.on-canvas]`:

| Gesture | Action | Name in the config |
| --- | --- | --- |
| 2-finger pinch | Zoom | `zoom` |

<!-- /settings -->

### Anywhere

<!-- settings: gestures.anywhere.defaults -->

In `[gestures.anywhere]`:

| Gesture | Action | Name in the config |
| --- | --- | --- |
| 3-finger swipe | Move the view | `pan-viewport` |
| 3-finger pinch | Zoom | `zoom` |
| `Mod` + 2-finger pinch | Zoom | `zoom` |
| 4-finger swipe | Go to the nearest window, to the right for a swipe to the left | `focus-nearest` |
| 4-finger pinch in | Show all windows, and back | `zoom-to-fit` |
| 4-finger pinch out | Go home, the middle of the canvas, and back | `home-toggle` |
| 4-finger hold | Focus the window under the pointer and go to it | `focus-center` |
| `Mod` + 4-finger pinch in | Show the cluster of the focused window, and back | `zoom-to-fit-snapped` |

For a small trackpad, Mod and 3 fingers do the same as 4 fingers:

| Gesture | Action | Name in the config |
| --- | --- | --- |
| `Mod` + 3-finger swipe | Go to the nearest window | `focus-nearest` |
| `Mod` + 3-finger pinch in | Show all windows, and back | `zoom-to-fit` |
| `Mod` + 3-finger pinch out | Go home, and back | `home-toggle` |
| `Mod` + 3-finger hold | Focus the window under the pointer and go to it | `focus-center` |

<!-- /settings -->

A scroll with 2 fingers over the empty canvas moves the view, and with `Mod` it does so anywhere.
Gestures that are not listed,
such as a pinch with 2 fingers over a window, go to the app.

## Mouse

### Over a window

<!-- settings: mouse.on-window.defaults -->

In `[mouse.on-window]`:

| Button | Action | Name in the config |
| --- | --- | --- |
| `Alt` + left button | Move the window | `move-window` |
| `Alt+Shift` + left button | Move the window and its cluster | `move-snapped-windows` |
| `Alt` + right button | Resize the window, its cluster gives way | `resize-window-snapped` |
| `Alt+Shift` + right button | Resize the window alone | `resize-window` |
| `Alt` + middle button | Maximize or restore, its cluster moves along | `maximize-window-snapped` |
| `Alt+Shift` + middle button | Maximize or restore the window alone | `maximize-window` |
| `Mod` + middle button | Fill the free space around the window, and back. Not when Mod is Alt | `fill-window` |

<!-- /settings -->

### Over the empty canvas

<!-- settings: mouse.on-canvas.defaults -->

In `[mouse.on-canvas]`:

| Button | Action | Name in the config |
| --- | --- | --- |
| Left button | Move the view | `pan-viewport` |
| 2-finger scroll | Move the view | `pan-viewport` |
| Wheel | Zoom | `zoom` |

<!-- /settings -->

### Anywhere

<!-- settings: mouse.anywhere.defaults -->

In `[mouse.anywhere]`:

| Button | Action | Name in the config |
| --- | --- | --- |
| `Mod` + left button | Move the view | `pan-viewport` |
| `Mod+Ctrl` + left button | Go to the nearest window, to the right for a drag to the left | `focus-nearest` |
| `Mod` + 2-finger scroll | Move the view | `pan-viewport` |
| `Mod` + wheel | Zoom | `zoom` |

<!-- /settings -->

Dragging the edge or a corner of a window resizes it too.

## Touchscreen

### Over a window

<!-- settings: touch.on-window.defaults -->

In `[touch.on-window]`:

| Gesture | Action | Name in the config |
| --- | --- | --- |
| 3-finger doubletap | Maximize or restore, its cluster moves along | `maximize-window-snapped` |
| 3-finger doubletap swipe | Move the window: tap with 3 fingers, then swipe with 3 | `move-window` |
| 3-finger doubletap hold swipe | Move the window and its cluster: tap, then hold and swipe | `move-snapped-windows` |
| 3-finger hold swipe | Resize the window, its cluster gives way: hold, then swipe | `resize-window-snapped` |

<!-- /settings -->

### Over the empty canvas

<!-- settings: touch.on-canvas.defaults -->

In `[touch.on-canvas]`:

| Gesture | Action | Name in the config |
| --- | --- | --- |
| 1-finger swipe | Move the view | `pan-viewport` |
| 2-finger swipe | Move the view | `pan-viewport` |
| 2-finger pinch | Zoom | `zoom` |

<!-- /settings -->

### Anywhere

<!-- settings: touch.anywhere.defaults -->

In `[touch.anywhere]`:

| Gesture | Action | Name in the config |
| --- | --- | --- |
| 3-finger swipe | Move the view | `pan-viewport` |
| 3-finger pinch | Zoom | `zoom` |
| 3-finger tap | Go to the window under the fingers | `center-window` |
| 4-finger swipe | Go to the nearest window, to the right for a swipe to the left | `focus-nearest` |
| 4-finger pinch in | Show all windows, and back | `zoom-to-fit` |
| 4-finger pinch out | Go home, the middle of the canvas, and back | `home-toggle` |
| 5-finger swipe | The same as with 4 fingers | `focus-nearest` |
| 5-finger pinch in | The same as with 4 fingers | `zoom-to-fit` |
| 5-finger pinch out | The same as with 4 fingers | `home-toggle` |

<!-- /settings -->

One or two fingers over a window use the app itself.
