# Feature map

What a user can do in driftwm, how to do it in a running driftwm, and what shows
that it works. It is for checking a feature by hand without knowing the app, and
for seeing what no test checks. Each feature links to its page in `docs/`, which
explains it. The keys, gestures and buttons are on [Default keys](../../docs/keys.md),
and every action also runs with `driftwm msg action`.

## How to use it

Everything runs in the VM of [the rig](rig.md), with real input. Read its rules
first: nothing here may run against your own session. `dev/rig/rig doctor` must
be happy, and `jq` is needed on the host.

```sh
dev/rig/rig up --heads 2 --bin "$PWD/target/debug/driftwm"
```

It is ready when it prints `driftwm answering`. Two displays, `Virtual-1` and
`Virtual-2`, are side by side, 1920x1080 at scale 1. Then paste these into a bash
shell at the root of the checkout. Every entry uses them:

```sh
R=dev/rig/rig
conf()  { $R sh 'mkdir -p ~/.config/driftwm; cat > ~/.config/driftwm/config.toml; sleep 1; driftwm --check-config'; }  # stdin is the new config, loaded live
fresh() { conf; $R restart; }                 # stdin is the config of a new session with nothing saved
win()   { $R sh "setsid -f foot --app-id $1 >/dev/null 2>&1"; sleep 1.5; }  # a terminal, 700x525
inp()   { $R input "$@" >/dev/null; sleep 1.5; }
chord() { local o= k; for k in "${@:1:$#-1}"; do o+="key-down $k , "; done; o+="key ${@: -1}"
          for k in "${@:1:$#-1}"; do o+=" , key-up $k"; done; echo "$o"; }
keys()  { inp $(chord "$@"); }                # keys leftmeta m
cam()   { $R msg camera -- "$1" "$2" >/dev/null; sleep 1; }
state() { $R msg --json state | jq -c ".Ok.State | $1"; }
view()  { state '[.camera[], .zoom]'; }       # x, y (up is positive), zoom
wins()  { state '.windows[] | [.id, .app_id, .position, .size, .is_focused, .mode, .suspended]'; }
px()    { $R sh "grim -g '$1,$2 1x1' -t ppm - | tail -c 3 | od -An -tu1"; }  # colour of a screen point
```

An entry starts with `fresh`, so it runs alone and in any order. `dev/rig/rig down`
ends it all.

**Checked by** names the tests that fail when the feature breaks:

- a file of `src/tests/` or `tests/`: runs in CI ([testing.md](testing.md)). Those
  with `pixels` in the name, and a few more, skip where there is no EGL.
- any other `.rs` file: unit tests inside that file of `src/`. They run in CI too.
- `test_*.py`: a scenario of `dev/rig/scenarios/`. Someone has to run it:
  `dev/rig/rig test -k NAME`. `test_app_*` also wants the disk of real apps, and
  `test_hw_*` real hardware.
- **by hand only**: no test. This entry is the only check.
- **nothing**: no test, and the rig can't do it either. The entry says what it takes.

Many entries mix them: the first tests cover the feature, and a last sentence
names the part they leave out. This lists every gap:

```sh
grep -n 'Checked by:.*\(nothing\|by hand only\)' dev/docs/feature-map.md
```

Every block of commands was run as it is written. **To check** describes what the
rig can't do, so those steps were not run. **Fails** marks a proof that the app
does not give, which is a bug in the app and not in the entry.

### Traps for every entry

- The view and the windows move with animations. The helpers wait, but a slow
  guest needs longer: read twice, and trust two equal answers.
- `rig input` knows no Print, volume or brightness key. Bind the same command to
  another key.
- The pad is 100 by 70 mm. A swipe with 4 fingers can go 20 mm sideways from the
  middle, one with 3 fingers 25 mm.
- An action works on the display with the pointer, and `rig input` leaves the
  pointer where it was. `rig restart` puts it in the middle of `Virtual-1`.
- Most terminals here have made-up app ids. They have no `.desktop` file, so they
  can't be suspended or restored. `win foot` can.
- A client that keeps the output of `rig sh` open hangs the command.
- The rig's mouse is no USB or Bluetooth device, and there is no GPU.

## Start, stop and session

### Start driftwm

From the login screen, with `driftwm-session`, or with `driftwm` in a text console
([Starting](../../docs/getting-started.md#1-starting)).

```sh
conf </dev/null
for mode in --login --tty; do $R restart $mode; win a; wins; done
```

- **Proof:** each start answers, and lists window `a`, 700x525 and focused.
- **Checked by:** `test_relogin.py`, `test_session_unit.py`, `test_app_flatpak.py`. A real login screen: nothing.

### Quit

`Mod+Ctrl+Shift+Q` ends the session ([Locking and quitting](../../docs/getting-started.md#5-locking-and-quitting)).

```sh
fresh </dev/null
keys leftmeta leftctrl leftshift q; $R sh 'pgrep -x driftwm || echo gone'
```

- **Proof:** `gone`.
- **Checked by:** `getting_started.rs` for the key, `session_restore.rs` for what a quit saves. That the process ends: by hand only.

### Run driftwm in a window on another desktop

`driftwm` in a terminal opens it as a window, with `Mod` as `Alt`, and saves nothing
([Overview](../../docs/README.md#first-steps)). To look at it, use [the nested driver](nested.md).

```sh
fresh </dev/null
$R sh 'setsid -f driftwm --backend winit >/tmp/nest.log 2>&1'; sleep 3; wins
$R sh 'S=$(ls -t $XDG_RUNTIME_DIR/driftwm/ipc-*.sock | head -1); DRIFTWM_SOCKET=$S driftwm msg bindings | sed -n 1p'
```

- **Proof:** a window of 1280x825 with an empty app id in the list, and `mod alt` from the inner one.
- **Checked by:** `test_nested.py`, `nested_mod_key.rs`, `nested_state_file.rs`. With NVIDIA: nothing.

### Autostart and environment variables

`autostart` and `[env]` ([Starting programs](../../docs/autostart.md)).

```sh
printf 'autostart = ["foot --app-id auto"]\n[env]\nRIG_MARK = "yes"\n' | fresh; sleep 2; wins
$R sh "tr '\0' '\n' </proc/$(state '.windows[0].pid')/environ | grep -E 'RIG_MARK|QT_QPA'"
```

- **Proof:** window `auto`, `RIG_MARK=yes` and `QT_QPA_PLATFORM=wayland;xcb`.
- **Checked by:** `test_session_env.py`, `spawn.rs`.

### Programs of the autostart folders

A login also starts the `.desktop` files in `/etc/xdg/autostart` and
`~/.config/autostart`, except those with `Hidden=true`
([Programs that start by themselves](../../docs/autostart.md#programs-that-start-by-themselves)).

```sh
conf </dev/null
$R sh 'mkdir -p ~/.config/autostart; cd ~/.config/autostart
printf "[Desktop Entry]\nType=Application\nName=Yes\nExec=foot --app-id xdg-yes\n" >yes.desktop
printf "[Desktop Entry]\nType=Application\nName=No\nExec=foot --app-id xdg-no\nHidden=true\n" >no.desktop
systemctl --user daemon-reload'
$R restart --login; sleep 4; wins; $R sh 'rm -r ~/.config/autostart; systemctl --user daemon-reload'
```

- **Proof:** `xdg-yes` is there, `xdg-no` is not.
- **Checked by:** by hand only.
- **Traps:** only a session with systemd does this. The rig's normal start does not.
  systemd reads the folders when it starts or reloads, so a new file waits for one of the two.

### Open a terminal and the launcher

`Mod+Return` and `Mod+D` ([Programs](../../docs/actions.md#programs)). They take `$TERMINAL`
and `$LAUNCHER`, or the first installed program of a list.

```sh
printf '[env]\nLAUNCHER = "foot --app-id launcher"\n' | fresh
keys leftmeta enter; keys leftmeta d; wins
```

- **Proof:** a window `foot` and a window `launcher`.
- **Checked by:** `getting_started.rs`, `exec_detect.rs`, `test_launcher_typeahead.py`.
- **Traps:** the guest has no launcher of its own.

### Lock the screen

`Mod+L` starts swaylock. Under it only `spawn-locked` and `switch-layout` keys work
([Keys](../../docs/bindings.md#keys)).

```sh
printf '[keybindings]\n"mod+y" = "spawn-locked touch /tmp/locked-ran"\n"mod+u" = "spawn touch /tmp/plain-ran"\n' | fresh
$R sh 'rm -f /tmp/*-ran'; win a; keys leftmeta l; sleep 2
keys leftmeta y; keys leftmeta u; keys leftmeta q; $R shot lock.png
$R sh 'ls /tmp/*-ran; pkill -USR1 swaylock'; sleep 1; wins
```

- **Proof:** only `/tmp/locked-ran`, a black picture with no window, and window `a` still there afterwards.
- **Checked by:** `test_lock_bindings.py`, `lock_bindings.rs`, `session_lock.rs`.

### Switch to a text console

`Ctrl+Alt+F1` to `F12`, and back ([Default keys](../../docs/keys.md#keyboard)).

```sh
fresh </dev/null; win a
keys leftctrl leftalt f3; $R sh --root fgconsole; $R sh --root 'chvt 1'; sleep 2; $R sh --root fgconsole
wins; keys leftmeta minus; view
```

- **Proof:** 3, then 1. The window is still there and the zoom is 0.909.
- **Checked by:** `test_vt_switch.py`, `test_output_off.py`. A real GPU: by hand only.

### Lock or sleep when idle, and night light

swayidle, and programs such as wlsunset, get what they need from driftwm
([Single programs](../../docs/desktop.md#single-programs)).

- **Checked by:** `session_lock.rs` for one idle notice, `gamma.rs` for the colour tables. That a player keeps the screen on, that an idle program runs its command, and that the colours change on a monitor: nothing.
- **To check:** neither program is in the guest. On a real session: `swayidle timeout 5 'notify-send idle'`, once with a video playing, and `wlsunset -T 4000 -t 3000`.

## Moving around

### Pan

3 fingers anywhere, a drag or 2 fingers over the empty canvas, `Mod` + drag, or
`Mod+Ctrl+Shift` + arrow ([Pan](../../docs/navigation.md#pan)).

```sh
fresh </dev/null; view
keys leftmeta leftctrl leftshift right; view                              # key
inp goto 960 540 , pad-swipe 3 25 0; cam 0 0; view                        # swipe
inp pad-scroll 20 0; view; cam 0 0                                        # 2 fingers
inp goto 960 540 , down left , move 200 0 , sleep 0.3 , up left; view     # drag
```

- **Proof:** the key goes to x 100, 2 fingers to about -310, the drag to -200.
- **Checked by:** `test_default_keys.py`, `test_touchpad.py`, `test_pointer.py`, `back_pan.rs`, `getting_started.rs`.
- **Traps:** a drag that is let go while moving glides on. The rest before `up` stops that.

### Glide after a flick

After a quick flick the view goes on and comes to rest. `drift` sets how far
([Speed](../../docs/navigation.md#speed)).

```sh
fresh </dev/null; inp pad-scroll 20 0 --flick --ms 120; sleep 2; view
printf '[navigation]\ndrift = 0\n' | fresh; inp pad-scroll 20 0 --flick --ms 120; sleep 2; view
```

- **Proof:** the first x is more than twice the second.
- **Checked by:** `test_touchpad.py`, `canvas_transforms_test.rs`, `far_robustness.rs`. Two scenarios are `xfail`: a slow stroke still glides about 40 pixels, and `drift = 0` still moves one frame.

### Zoom

Pinch with 3 fingers anywhere or with 2 over the empty canvas, the wheel there,
`Mod` + wheel, `Mod+-`, `Mod+=` and `Mod+0` ([Zoom](../../docs/navigation.md#zoom)).

```sh
fresh </dev/null
keys leftmeta minus; view; keys leftmeta equal; view
inp scroll 3; view; keys leftmeta 0; view
inp pad-pinch 3 0.6; view; inp pad-pinch 2 1.8; view
```

- **Proof:** 0.909, 1, below 0.9, 1, about 0.65, and back up to 1 at most.
- **Checked by:** `getting_started.rs`, `test_touchpad.py`, `test_zoom_range.py`, `zoom_stop.rs`.

### Zoom past 100%

`[zoom] max` allows it, and apps draw sharp up to 200%
([Closer than 100%](../../docs/canvas.md#closer-than-100)).

```sh
printf '[zoom]\nmax = 4.0\n' | fresh; win a
$R msg zoom 9; sleep 1; view; $R msg zoom 0.8 >/dev/null; sleep 1
inp goto 100 1000 , scroll -20; view; inp scroll -20; view
```

- **Proof:** the reply is 4 and the zoom 4. The first run of the wheel stops at 1, the next one goes past it.
- **Checked by:** `zoom_range.rs`, `zoom_stop.rs`, `sharp_zoom.rs`, `test_sharp_zoom.py`, `test_hw_sharp.py`.

### See all windows, and go back

`Mod+W` or a pinch in with 4 fingers. `Mod+Shift+W` shows the group of the focused
window ([Viewing all windows](../../docs/navigation.md#viewing-all-windows)).

```sh
fresh </dev/null; win a; $R msg move 0 0; win b; $R msg move 1500 0; cam 0 0
keys leftmeta w; view; keys leftmeta w; view
inp pad-pinch 4 0.5; view
```

- **Proof:** x 750 at zoom 0.8, back to 0 at zoom 1, and 0.8 again.
- **Checked by:** `zoom_to_fit.rs`, `canvas_zoom_test.rs`, `getting_started.rs`.

### Go home, and go back

`Mod+A` or a pinch out with 4 fingers. `[navigation] home` moves it
([Home](../../docs/bookmarks.md#home)).

```sh
printf '[navigation]\nhome = [1000, 500]\n' | fresh; view
cam 5000 3000; keys leftmeta a; view; keys leftmeta a; view
inp pad-pinch 4 1.5; view
```

- **Proof:** the session starts at 1000, 500. The key goes there, back to 5000, 3000, and the pinch goes home again.
- **Checked by:** `home.rs`, `getting_started.rs`.
- **Traps:** any view at 100% that shows the home point counts as home, so a short move first makes the key go back instead.

### Bookmarks

`Mod+Shift+1` saves the view, `Mod+1` goes there, and `move-to-bookmark` sends the
focused window ([Bookmarks](../../docs/bookmarks.md#bookmarks)).

```sh
fresh </dev/null; win a; cam 5000 3000; keys leftmeta leftshift 1; $R msg bookmark 1
cam 0 0; keys leftmeta 1; view
$R msg action move-to-bookmark 2; sleep 1; wins
```

- **Proof:** the bookmark and the view are 5000, 3000. The window is at 1750, 1750.
- **Checked by:** `bookmarks.rs`, `canvas_camera.rs`.

### Go to the next window in a direction

`Mod` + arrow, a swipe with 4 fingers, or `Mod+Ctrl` + drag. `anchors` are stops
without a window ([Going to a window](../../docs/navigation.md#going-to-a-window)).

```sh
printf '[navigation]\nanchors = [[-3000, 0]]\n' | fresh
win a; $R msg move 0 0; win b; $R msg move 1500 0; $R msg focus a; sleep 1
keys leftmeta right; view; wins; keys leftmeta left; wins
inp goto 960 540 , pad-swipe 4 -20 0; wins; $R msg focus a; sleep 1
keys leftmeta left; view
```

- **Proof:** `b` gets the focus and comes to x 1500. Left focuses `a`, the swipe to the left goes right to `b`. The last key goes to the anchor at -3000.
- **Checked by:** `focus_nearest.rs`, `canvas_navigation_test.rs`, `getting_started.rs`, `adaptive_pan.rs`.
- **Traps:** the search starts at the focused window only when all of it is in view, else at the middle of the screen.

### Alt+Tab

The last used window first, `Alt+Shift+Tab` the other way
([Going to a window](../../docs/navigation.md#going-to-a-window)).

```sh
fresh </dev/null; win a; win b; win c
keys leftalt tab; wins
inp key-down leftalt , key tab , key tab , key-up leftalt; wins
```

- **Proof:** the focus goes from `c` to `b`, then with two presses past `c` to `a`.
- **Checked by:** `cycle_windows.rs`, `getting_started.rs`, `output_for_window.rs`.

### Go to the focused window or the one under the pointer

`Mod+C`, and `Mod+X` or 4 fingers at rest
([Going to a window](../../docs/navigation.md#going-to-a-window)).

```sh
fresh </dev/null; win a; $R msg move 0 0; win b; $R msg move 1500 0; cam 5000 3000
keys leftmeta c; view; keys leftmeta w
inp goto-window 0; keys leftmeta x; view; wins
```

- **Proof:** the view goes to 1500, 0, and then to `a` at 0, 0 with zoom 1 and the focus on `a`.
- **Checked by:** `focus_center.rs`, `focus_placement.rs`, `getting_started.rs`.

### Where a window lands on the screen

`focus_placement`, also for one monitor ([`focus_placement`](../../docs/navigation.md#focus_placement)).

```sh
printf 'focus_placement = "left"\n' | fresh; win a; $R msg move 0 0; keys leftmeta c; view
```

- **Proof:** x 598, which puts the left edge 12 pixels from the screen's.
- **Checked by:** `focus_placement.rs`, `outer_gap.rs`, `self_resized.rs`.

### Work on whole windows when zoomed out

Below 50% a click goes to the window, a drag moves it, a middle click closes it
([Viewing all windows](../../docs/navigation.md#viewing-all-windows)).

```sh
printf '[zoom]\nmin = 0.1\n' | fresh; win a; $R msg move 0 0; win b; $R msg move 3000 0
cam 1500 0; $R msg zoom 0.4; sleep 1
inp goto-window 0 , down left , move 100 0 , up left; wins
inp goto-window 0 , click middle; wins; inp goto-window 1 , click left; view
```

- **Proof:** `a` moves about 235 to the right, then closes. The click goes to `b` at 3000, 0 with zoom 1.
- **Checked by:** `interact_min.rs`, `test_pick_mode.py`.

### Edge panning

Drag a window to the edge, and the view follows. With `cursor_pan` the pointer alone does it
([Edge panning](../../docs/navigation.md#edge-panning)).

```sh
fresh </dev/null; win a; $R msg move 0 0; cam 0 0
inp goto-window 0 , key-down leftalt , down left , goto 5 540 , sleep 1 , up left , key-up leftalt; view; wins
cam 0 0; $R msg action toggle-cursor-pan; inp goto 0 540 , sleep 1 , goto 900 500; view
```

- **Proof:** the view goes left by more than 1000 both times, and the first time the window comes along.
- **Checked by:** `test_motion.py`, `test_edge_pan.py`, `test_edge_ramp.py`, `edge_pan_snap.rs`, `camera_animation.rs`.
- **Traps:** use an edge that no other monitor shares, or the pointer crosses.

### Take a window along

A key that moves the view also works during a drag
([Taking a window along](../../docs/navigation.md#taking-a-window-along)).

```sh
fresh </dev/null; win a; $R msg move 0 0; cam 0 0
inp goto-window 0 , key-down leftalt , down left , move 20 0 , key-up leftalt , key-down leftmeta , key 2 , key-up leftmeta , sleep 1.5 , up left; view; wins
```

- **Proof:** the view is at 1750, 1750 and the window 20 to the right of it.
- **Checked by:** `camera_animation.rs`.

### A canvas with a border

`[canvas] size`, as a number or `"windows"`, with a line and black outside
([A canvas with a border](../../docs/canvas.md#a-canvas-with-a-border)).

```sh
printf '[canvas]\nsize = [2000, 1200]\n' | fresh; win a; $R msg move 5000 0; state .canvas; cam 0 0
inp goto 1850 1000 , key-down leftmeta , down left , move -1800 0 , sleep 0.3 , up left , key-up leftmeta; view; px 1700 900
printf '[canvas]\nsize = "windows"\n' | conf; sleep 1; state .canvas
```

- **Proof:** the window stops at x 650, the view at 1000, and the point outside is 0 0 0. The last line has the mode `Windows`.
- **Checked by:** `canvas_fence.rs`, `canvas_camera.rs`, `canvas_windows.rs`, `canvas_edge_pixels.rs`, `test_canvas.py`.

## Windows

### Where a new window opens

In the middle of the view, beside a window that is there, or as `window_placement` says
([Where a new window opens](../../docs/windows.md#where-a-new-window-opens)).

```sh
fresh </dev/null; win a; win b; wins; view
fresh </dev/null; win a; inp goto 960 1000 , click left; win b; wins; view
fresh </dev/null; win a; $R msg move -800 -400; cam 0 0; $R msg zoom 0.5; sleep 1; win b; wins; view
printf 'window_placement = "cursor"\n' | fresh; inp goto 700 600; win a; wins; view
```

- **Proof:** `b` is 537 from `a`, 12 pixels between them, focused, with the view on it. After a click on the empty canvas it is the same. Zoomed out, with `a` in view but away from the middle, `b` is at 0, 0, not beside `a`, and the view stays. With `cursor` the middle of `a` is at -260, -59 and the view stays at 0, 0.
- **Checked by:** `auto_placement.rs`, `canvas_fence.rs`, `window_opening.rs`, `test_window_rules.py`.

### Focus by click and by pointer

A click focuses, a click on the empty canvas takes it away, and
`focus_follows_mouse` needs no click ([Focus](../../docs/windows.md#focus)).

```sh
fresh </dev/null; win a; $R msg move -400 0; win b; $R msg move 400 0; cam 0 0
inp goto-window 0 , click left; wins; inp goto 960 1000 , click left; $R msg focus
printf 'focus_follows_mouse = true\n' | conf; inp goto-window 1; wins
```

- **Proof:** `a` has it, then no window, then `b` without a click.
- **Checked by:** `hover_focus.rs`, `input_dispatch.rs`, `test_middle_button.py`.

### An app asks for the focus

An app can call the focus and the view to one of its windows, but not in the first 10 seconds after
the window opened or took the place of a stand-in. A request that another program made is followed
at any age ([Focus](../../docs/windows.md#focus)). With several monitors the view that has to
move the least goes ([When an app asks for the focus](../../docs/several-monitors.md#when-an-app-asks-for-the-focus)).

```sh
fresh </dev/null; $R msg action send-cursor-to-output right; cam 9000 0; $R msg action send-cursor-to-output left; $R sh 'setsid -f kitty -o allow_remote_control=yes --listen-on unix:@rig >/dev/null 2>&1'; sleep 3
win a; cam 5000 0; $R sh 'kitty @ --to unix:@rig focus-window'; sleep 1; wins; view
sleep 10; $R sh 'kitty @ --to unix:@rig focus-window'; sleep 1; wins; view
outs() { state '.outputs[] | [.name, .camera, .zoom]'; }
fresh </dev/null; win ide; $R msg move 0 0; $R msg action send-cursor-to-output right; cam 5000 0
win chat; $R msg move 6000 0; cam 5000 0; $R msg action send-cursor-to-output left; cam 0 0
$R msg focus ide; $R msg focus chat; sleep 1; wins; outs
$R msg focus ide; sleep 1; outs; $R msg zoom 0.4; sleep 1; $R msg focus ide; sleep 1; outs
keys leftalt tab; wins; outs
$R msg move 20000 0; cam 0 0; $R msg focus chat; sleep 1; outs
```

- **Proof:** `a` keeps the focus and the view stays at 5000, 0. After the 10 seconds the same request gives `kitty` the focus, with the view on it. `chat`, half out of view on `Virtual-2`, brings that view to 6000, 0, while `Virtual-1` with the pointer stays at 0, 0. `ide` is whole there, so nothing moves, but from zoom 0.4 the view goes back to 0, 0 and zoom 1. `Alt+Tab` gives `chat` the focus, and both views stay. With `chat` at 20000, far from both, `Virtual-1` goes there.
- **Checked by:** `output_for_window.rs`, `nearest_view.rs`, `popups.rs`, `relaunch.rs`.

### Move a window

`Alt` + drag, the title bar, a tap and a swipe with 3 fingers, `Mod+Shift` + arrow
([Moving and resizing](../../docs/windows.md#moving-and-resizing)).

```sh
fresh </dev/null; win a; $R msg move 0 0; cam 0 0
inp goto-window 0 , key-down leftalt , down left , move 300 0 , up left , key-up leftalt; wins
keys leftmeta leftshift right; wins; $R msg action nudge-window up; sleep 1; wins
```

- **Proof:** x 300, then 320, then y 20.
- **Checked by:** `test_mouse_bindings.py`, `move_starts.rs`, `gesture_move.rs`, `snap_actions.rs`, `test_widget.py` for the swipe.
- **Traps:** `Mod+Shift` + arrow moves by 20 only with nothing to snap to.

### Resize a window

An edge or corner, `Alt` + right button drag, `Alt` + 3 fingers, `Mod+Ctrl` + arrow
([Moving and resizing](../../docs/windows.md#moving-and-resizing)).

```sh
fresh </dev/null; win a; $R msg move 0 0; cam 0 0
inp goto-window 0 0.9 0.9 , key-down leftalt , down right , move 100 50 , up right , key-up leftalt; wins
inp goto-window 0 0.9 0.5 , key-down leftalt , pad-swipe 3 20 0 , key-up leftalt; wins
keys leftmeta leftctrl right; wins
```

- **Proof:** 800 by 575, wider after the swipe, and the last key takes the right edge to 948, 12 from the screen's.
- **Checked by:** `test_mouse_bindings.py`, `test_chrome.py`, `test_resize_band.py`, `resize_parity.rs`, `gesture_resize.rs`, `resize_actions.rs`, `test_default_keys.py`.

### Snap windows together

A dragged window snaps to one that is near, and lets go after `break_force`
([Snapping and groups](../../docs/snapping.md)).

```sh
fresh </dev/null; win a; $R msg move -400 0; win b; $R msg move 600 0; cam 0 0
inp goto-window 1 , key-down leftalt , down left , move -280 0 , up left , key-up leftalt; wins
```

- **Proof:** `b` is at 312, not 320: the gap to `a` is 12.
- **Checked by:** `snap_test.rs`, `translation.rs`, `getting_started.rs`, `edge_pan_snap.rs`.

### Move, resize and maximize a group

`Alt+Shift` + drag, `Alt` + right button drag, `Mod+M`
([Using a group](../../docs/snapping.md#using-a-group)).

```sh
fresh </dev/null; win a; $R msg move -400 0; win b; $R msg move 312 0; cam 0 0
inp goto-window 1 , key-down leftalt , key-down leftshift , down left , move 0 -150 , up left , key-up leftshift , key-up leftalt; wins
inp goto-window 0 0.9 0.5 , key-down leftalt , down right , move 100 0 , up right , key-up leftalt; wins
keys leftmeta m; wins; keys leftmeta m; wins
```

- **Proof:** both go up by 150. Making `a` 100 wider moves `b` 100. `Mod+M` moves `b` to 972 and back to 412.
- **Checked by:** `suspended.rs`, `translation.rs`, `resize_parity.rs`, `fit_close.rs`, `cluster.rs`, `getting_started.rs`.

### Maximize and fill

`Mod+M`, `Alt` + middle click or the app's button; `Mod` + middle click fills
([Maximizing and filling](../../docs/windows.md#maximizing-and-filling)).

```sh
fresh </dev/null; win a; $R msg move 0 0
keys leftmeta m; wins; keys leftmeta m; wins
inp goto-window 0 , key-down leftmeta , click middle , key-up leftmeta; wins
inp key-down leftmeta , click middle , key-up leftmeta; wins
```

- **Proof:** 1920x1080 with the mode `Fit`, 700x525, 1896x1056 with `Fill`, 700x525.
- **Checked by:** `window_mode.rs`, `configure_sequences.rs`, `fill_in_place.rs`, `outer_gap.rs`, `test_middle_button.py`.

### Fullscreen

`Mod+F`. Most actions end it, and a dialog of the app does too
([Fullscreen](../../docs/windows.md#fullscreen)).

```sh
fresh </dev/null; win a; $R msg move 0 0
keys leftmeta f; state '[.fullscreen[].app_id, .windows]'; px 5 5; keys leftmeta f; wins
keys leftmeta f; keys leftmeta minus; state '[.fullscreen, .zoom]'
```

- **Proof:** `a` moves to the list `fullscreen` and covers the corner. It comes back 700x525 at 0, 0. The zoom key ends fullscreen too.
- **Checked by:** `configure_sequences.rs`, `fullscreen_centering.rs`, `dialog_ends_fullscreen.rs`, `docs_values_test.rs`, `test_middle_button.py`, `test_hw_fullscreen.py`.

### Direct scan-out in fullscreen

The app's picture goes to the monitor without a copy, which matters for games
([Flicker and crashes](../../docs/monitors.md#flicker-and-crashes)).

- **Checked by:** `test_scanout.py` with `rig --hw`, `udev/frame.rs` for the decision. `disable_hardware_cursor` and `wait_for_frame_completion`: nothing.
- **To check:** a fullscreen game on real hardware, with `direct_scanout_outputs` in `driftwm msg debug-counters` at 1. The rig has no GPU.

### Pin to the screen

`Mod+T` ([Pinning to the screen](../../docs/windows.md#pinning-to-the-screen)).

```sh
fresh </dev/null; win a; $R msg move 0 0; cam 0 0
keys leftmeta t; cam 900 0; state '.pinned[] | [.app_id, .position]'; keys leftmeta t; wins
pin()  { sleep 1; state '.pinned[] | [.position, .size]'; }
mode() { $R sh "wlr-randr --output Virtual-1 --custom-mode $1@60"; pin; }
$R msg move 1500 -270; keys leftmeta t; mode 1280x720; mode 1920x1080
printf '[[outputs]]\nname = "Virtual-1"\nscale = 1.5\n' | conf; pin; conf </dev/null; pin
```

- **Proof:** the pin stays at 0, 0 from the middle of the screen. Unpinned, the window is at x 900. Pinned again at 600, -270, it is whole on the smaller monitor, at 290, -97 give or take 1, and back at 600, -270 on the larger one, with 700x525 each time. A `scale` in the config file does the same.
- **Checked by:** `pin_ipc.rs`, `pinned_edge.rs`, `pinned_phantom.rs`, `test_window_rules.py`, `test_chrome.py`.

### Let clicks through a window

`toggle-click-through`, without a default key, and `driftwm msg click-through`
([Letting clicks through](../../docs/windows.md#letting-clicks-through)).

```sh
printf '[keybindings]\n"mod+c" = "toggle-click-through"\n' | fresh; win a; win b; $R msg move --id 0 0 0; $R msg move --id 1 0 0; cam 0 0
$R msg pin on --id 1; $R msg click-through on --id 1; inp goto-window 0 , click left; wins
state '.pinned[] | .click_through'; keys leftmeta c; state '.pinned[] | .click_through'
```

- **Proof:** `a` has the focus after the click, though `b` is drawn over it. Then `true`, and `false` after the key.
- **Checked by:** `click_through.rs`, `state_events.rs`.

### Close a window, and where the focus goes

`Mod+Q`. The view goes to the parent or a neighbor, unless `auto_navigate_on_close` is off
([Closing](../../docs/windows.md#closing)).

```sh
fresh </dev/null; win a; win b; keys leftmeta q; wins; view
```

- **Proof:** only `a`, focused, and fully in view.
- **Checked by:** `focus_timing.rs`, `window_animation.rs`, `dialog_focus.rs`, `getting_started.rs`.

### Dialogs and menus

A dialog opens on its window. A menu stays inside the screen, and a click beside it closes it.

```sh
fresh </dev/null; $R sh 'setsid -f gtk4-demo --run=dialog >/dev/null 2>&1'; sleep 4; wins; $R shot dialog.png
```

- **Proof:** the demo's window has the focus and draws whole. Its buttons open dialogs over it.
- **Checked by:** `dialog_focus.rs`, `layer_popup_focus.rs`, `popups.rs`, `popup_membership.rs`, `test_dialog_focus.py`, `test_popup_scale.py`, `test_app_chromium.py`.

### Copy, paste, and drag and drop

Between windows, with the mouse, a finger and a pen.

```sh
fresh </dev/null; $R sh 'printf hello | setsid -f wl-copy >/dev/null 2>&1'; sleep 1; $R sh 'timeout 5 wl-paste'
```

- **Proof:** `hello`.
- **Checked by:** `test_middle_button.py` for the middle click paste, `touch_drag.rs`, `tablet.rs`, `test_touch_dnd.py`, `test_pen.py`. Copy and paste with `Ctrl+C` between two apps, and dragging with a mouse: by hand only.

## Suspend and restore

### Suspend a window and start it again

`Mod+Shift+Q` leaves a stand-in. `Enter` or a click on its name starts the app
([Suspend](../../docs/suspend.md)).

```sh
fresh </dev/null; win foot; $R msg move 100 50; cam 0 0
keys leftmeta leftshift q; wins; $R sh 'pgrep -c -x foot'; keys enter; sleep 1; wins
```

- **Proof:** the entry turns to suspended with no foot process left. Then the same id is a window again, at 100, 50 with 700x525.
- **Checked by:** `suspend_flows.rs`, `relaunch.rs`, `suspended.rs`, `test_standin.py`.
- **Traps:** `win a` just closes: it has no `.desktop` file.

### Suspend on every close

`suspend_on_close` ([Suspending on every close](../../docs/suspend.md#suspending-on-every-close)).

```sh
printf '[session]\nsuspend_on_close = true\n' | fresh; win foot
inp goto-window 0 , click left , key a , key backspace , key-down leftctrl , key d , key-up leftctrl; sleep 1; wins
keys leftmeta q; win foot; keys leftmeta q; wins
```

- **Proof:** the shell that ended leaves a stand-in. `Mod+Q` leaves none.
- **Checked by:** `suspend_flows.rs`, `test_splash_handoff.py`.
- **Traps:** a window that closes within 30 seconds and was never touched leaves none.

### Relaunch commands

`driftwm msg relaunch-command` ([Relaunch commands](../../docs/suspend.md#relaunch-commands)).

```sh
fresh </dev/null; win foot; $R msg relaunch-command --id 0 --label notes -- foot --app-id foot -T notes
$R msg relaunch-command foot; keys leftmeta leftshift q; inp goto 100 100; $R shot standin.png; keys enter; sleep 1; state '.windows[].title'
```

- **Proof:** the command is printed back, the stand-in shows `notes` below the name, and the new window has the title `notes`.
- **Checked by:** `relaunch_line.rs`, `test_standin.py`, `session_restore.rs`.

### Splash screens and slow apps

The main window takes the stand-in's place, and a splash opens in front of it
([How a new window finds its stand-in](../../docs/suspend.md#how-a-new-window-finds-its-stand-in)).

- **Checked by:** `front_window.rs`, `splash_handoff.rs`, `test_splash_handoff.py`, `test_app_reaper.py`.
- **To check by hand:** suspend LibreOffice or a launcher with a sign-in window on a real session, and start it again.

### Restore windows, view and bookmarks

They come back at the next start ([Restore after a restart](../../docs/session.md)).

```sh
fresh </dev/null; win foot; $R msg move 100 50; $R msg bookmark work 500 300; cam 200 0; sleep 6
$R restart --keep-state; sleep 1; wins; view; $R msg bookmark work
printf '[session]\nrestore_windows = "relaunch"\n' | conf; $R restart --keep-state; sleep 3; wins
```

- **Proof:** a stand-in at 100, 50, the view at 200, 0 and the bookmark. With `relaunch` it is a window by itself.
- **Checked by:** `session_restore.rs`, `restore_relaunch.rs`, `test_session_restore.py`, `test_relogin.py`, `test_hw_restore.py`.
- **Traps:** the view is saved 5 seconds after it moves.

## Monitors

### Several monitors

Each has a view of its own on one canvas, and the pointer crosses
([Several monitors](../../docs/several-monitors.md)).

```sh
fresh </dev/null; inp goto 1900 500 , move 100 0; $R msg cursor
keys leftmeta leftctrl leftshift right; state '.outputs[] | [.name, .camera]'
```

- **Proof:** the pointer is on `Virtual-2`, and only its view moved, to x 100.
- **Checked by:** `test_motion.py`, `test_touchscreen.py`, `output_for_window.rs`, `ipc_cursor.rs`, `test_hw_second_output.py`.

### Send a window to another monitor

`Mod+Alt` + arrow, or a drag across the edge
([Several monitors](../../docs/several-monitors.md)).

```sh
fresh </dev/null; $R msg action send-cursor-to-output right; cam 5000 0; $R msg action send-cursor-to-output left
win a; keys leftmeta leftalt right; wins
inp goto-window 0 , key-down leftalt , down left , move -1100 0 , up left , key-up leftalt; wins
```

- **Proof:** the window is at x 5000, in the other view, and the drag brings it back into the first one, to an x below 960.
- **Checked by:** `send_to_output.rs`, `translation.rs`, `canvas_fence.rs`.

### Plug and unplug a monitor

Its view comes back, and no window is lost ([Several monitors](../../docs/several-monitors.md)).

```sh
fresh </dev/null; $R msg action send-cursor-to-output right; cam 5000 0; win a
$R head 1 off; sleep 2; state '[.outputs[].name], .windows[].position'
$R head 1 1920x1080; sleep 2; state '.outputs[] | [.name, .camera]'
$R head 1 off; sleep 2; printf '[[outputs]]\nname = "Virtual-2"\nposition = [0, 0]\n' | conf
$R head 1 1920x1080; sleep 2; $R sh 'wlr-randr' | grep -E '^Virtual|Position'
```

- **Proof:** one output and the window still at x 5000. Then two, with `Virtual-2` at 5000. With a fixed position `Virtual-2` is at 0,0, and `Virtual-1` has made room at 1920,0.
- **Checked by:** `hotplug.rs`, `output_management.rs`, `test_two_displays.py`, `test_output_off.py`. Real cables, and unplugging during sleep: nothing.

### Resolution, scale, position and rotation

`[[outputs]]` ([Settings of a monitor](../../docs/monitors.md#settings-of-a-monitor)).

```sh
fresh </dev/null
printf '[[outputs]]\nname = "Virtual-1"\nscale = 1.5\n[[outputs]]\nname = "Virtual-2"\nmode = "1280x720"\ntransform = "90"\nposition = [1280, 0]\n' | conf
sleep 1; state '.outputs[] | [.name, .size]'; $R sh 'wlr-randr' | grep -E '^Virtual|Position|Transform|Scale|current'
```

- **Proof:** 1280x720 and 720x1280, position 1280,0, transform 90, scale 1.5.
- **Checked by:** `config_reload.rs`, `auto_scale.rs`, `output_geometry.rs`, `layer_lock_scale.rs`, `test_scale_change.py`, `test_mode_change.py`.

### Turn a monitor off, and other display tools

`wlr-randr` and `wdisplays` ([Settings of a monitor](../../docs/monitors.md#settings-of-a-monitor)).

```sh
fresh </dev/null; $R sh 'wlr-randr --output Virtual-2 --off'; sleep 1; state '[.outputs[].name]'
$R sh 'wlr-randr --output Virtual-2 --on'; sleep 1; state '[.outputs[].name]'
$R sh 'wlr-randr --output Virtual-1 --off; sleep 1; wlr-randr --output Virtual-1 --on; sleep 1; wlr-randr' | grep -E '^Virtual|Position'
```

- **Proof:** one output, then two. `Virtual-1` is back at 0,0, and `Virtual-2` is still at 1920,0.
- **Checked by:** `output_management.rs`, `test_output_off.py`, `test_hw_output_off.py`.

### Hot corners

`[outputs.hot_corners]` ([Hot corners](../../docs/monitors.md#hot-corners)).

```sh
printf '[[outputs]]\nname = "Virtual-1"\n[outputs.hot_corners]\ntop_left = "zoom-out"\n' | fresh
inp goto 500 500 , goto 0 0; view; inp move 1 1; view; inp goto 500 500 , goto 0 0; view
```

- **Proof:** 0.909, the same inside the corner, and 0.826 after leaving and coming back.
- **Checked by:** `hot_corners.rs`, `tablet.rs`.

### Two graphics cards

`render_gpu` and `gpus` ([Two graphics cards](../../docs/monitors.md#two-graphics-cards)).

- **Checked by:** `gpu_select.rs` for the choice, `test_app_wallpapers.py` for a named card. A picture copied from one card to a monitor on the other: nothing.
- **To check:** a laptop whose HDMI port hangs on the second card, and [multi-gpu.md](multi-gpu.md).

### Explicit sync

An app tells driftwm when the graphics card has finished a picture, over the protocol
`linux-drm-syncobj-v1`, and driftwm shows the picture only then. The app gets the memory
of a picture back when the graphics card has read it for the last time. driftwm offers
the protocol where the primary card's driver can export a fence and the kernel can wait
on a syncobj through an eventfd. `[backend] disable_explicit_sync = true` turns it off
from the next start.

- **Checked by:** `udev/init.rs` for when it is offered. `held_buffers.rs` for the wait for the app's picture and for when one goes back, `configure_sequences.rs` and `session_lock.rs` for one that is thrown away, all three only on a machine with a graphics card. A real app: by hand only, on an AMD card. A second card: nothing.
- **To check:** with `rig --hw`, `wayland-info` lists `wp_linux_drm_syncobj_manager_v1`. Where it does not, the line `Explicit sync not offered` in driftwm's log says why. `dev/rig/early_release.py` counts the pictures that go back too early ([rig.md](rig.md#buffers-given-back-too-early)).

### Outline and pointer of the other monitors

Lines where another monitor looks, and its pointer
([Outline of the other monitors](../../docs/several-monitors.md#outline-of-the-other-monitors)).

```sh
printf '[output.outline]\ncolor = "#ff0000"\nthickness = 4\n' | fresh
$R msg action send-cursor-to-output right; cam 500 0; $R msg action send-cursor-to-output left; sleep 1
inp goto 960 300; $R shot outline.png --head 1; $R shot outline0.png
```

- **Proof:** in `outline0.png` a red line stands 500 pixels from the left edge. In `outline.png` one stands 500 from the right, with a faint pointer at 460, 300.
- **Checked by:** `canvas_edge_pixels.rs` for the line. The pointer and `inactive_opacity`: by hand only.

## Keys and input devices

### Change a key, a button or a gesture

`[keybindings]`, `[mouse.*]`, `[gestures.*]`, `[touch.*]`, `[bindings]` and `mod_key`
([Keys and gestures](../../docs/bindings.md)).

```sh
printf '[keybindings]\n"mod+g" = "zoom-out"\n"mod+minus" = "none"\n[mouse.on-canvas]\n"back" = "zoom-reset"\n[gestures.anywhere]\n"3-finger-swipe" = "none"\n"3-finger-swipe-up" = "zoom-out"\n' | fresh
keys leftmeta minus; view; keys leftmeta g; view; inp click back; view; inp goto 960 540 , pad-swipe 3 0 -20; view
$R msg bindings | grep -i 'g = '
```

- **Proof:** 1, 0.909, 1, 0.909, and the new key in the list.
- **Checked by:** `config_bindings_test.rs`, `config_toml_test.rs`, `button_actions.rs`, `test_touchpad.py`, `test_mouse_bindings.py`, `ipc_bindings.rs`.

### Keyboard layouts

`layout`, `switch-layout`, and bindings that work in any layout
([Several layouts](../../docs/input.md#several-layouts)).

```sh
printf '[input.keyboard]\nlayout = "us,ru"\n[keybindings]\n"alt+shift" = "switch-layout next"\n' | fresh; win a
$R msg layout; inp key-down leftalt , key-down leftshift , key-up leftshift , key-up leftalt; $R msg layout
keys leftmeta minus; view
printf '[input.keyboard]\nlayout = "fr"\n' | fresh; cam 500 300; keys leftmeta leftshift 1; cam 0 0; keys leftmeta 1; view
```

- **Proof:** `English (US)`, `Russian`, and `Mod+-` still zooms to 0.909. On the French layout `Mod+1` goes back to 500, 300.
- **Checked by:** `system_keyboard.rs`, `digit_bindings.rs`, `lock_bindings.rs`, `test_lock_bindings.py`, `config/tests.rs`.

### Key repeat, Num Lock and Caps Lock

`repeat_rate`, `repeat_delay`, `num_lock` and `caps_lock` ([Keyboard](../../docs/input.md#keyboard)).

```sh
printf '[input.keyboard]\ncaps_lock = true\nnum_lock = false\nrepeat_delay = 200\nrepeat_rate = 20\n' | fresh
state '[.caps_lock, .num_lock]'; keys capslock; state .caps_lock
inp key-down leftmeta , key-down minus , sleep 0.7 , key-up minus , key-up leftmeta; view
```

- **Proof:** `[true,false]`, then `false`. The held key zooms out several steps, to 0.5.
- **Checked by:** `lock_state.rs`, `lock_modifiers.rs`, `input_dispatch.rs`, `zoom_stop.rs`, `test_lock_keys.py`. The rate an app gets: by hand only.

### Trackpad settings

`[input.trackpad]` ([Trackpad](../../docs/input.md#trackpad)).

```sh
printf '[input.trackpad]\nnatural_scroll = false\n' | fresh
inp goto 100 1000 , pad-scroll 20 0; view
cam 0 0; $R msg action set-trackpad off; inp pad-scroll 20 0; view; $R msg action set-trackpad on; inp pad-scroll 20 0; view
```

- **Proof:** the view goes right, about +310. With the trackpad off it stays, and moves again when it is on.
- **Checked by:** `trackpad_send_events.rs`, `scroll_liftoff.rs`, `test_pick_mode.py` for taps. `accel_*`, `click_method`, `tap_and_drag`, `disable_while_typing`, and that the settings reach the device: by hand only.
- **Traps:** `disable_on_external_mouse` does nothing here, since the rig's mouse counts as no external one. A real USB mouse and a laptop show it.

### Mouse settings

`[input.mouse]` ([Mouse](../../docs/input.md#mouse)).

```sh
printf '[input.mouse]\nleft_handed = true\nnatural_scroll = true\n' | fresh
$R sh 'setsid -f sh -c "exec stdbuf -oL wev" >/tmp/wev.log 2>&1'; sleep 2
inp goto-window 0 , click left , scroll 1; $R sh 'grep -E "button: [0-9]|value120" /tmp/wev.log'
```

- **Proof:** the app gets `273 (right)` and `-120`. Without the settings it gets `272 (left)` and `120`.
- **Checked by:** by hand only. `accel_speed` and `accel_profile`: nothing.

### Touchscreen

Pan with one finger over the canvas, 3 and 4 fingers as on a trackpad, taps and holds of
its own ([Touchscreen](../../docs/keys.md#touchscreen)).

```sh
fresh </dev/null; win a; $R msg move 0 0; cam 0 0
inp touch-drag 100 900 400 900; view; inp touch-tap 3 960 540; view
inp touch-tap 3 960 540 , sleep 0.1 , touch-tap 3 960 540; wins
```

- **Proof:** x about -335, back to 0 after the tap, and a double tap maximizes to 1920x1080.
- **Checked by:** `touch_recognizer/tests.rs`, `test_touchscreen.py`, `touch_output.rs`, `gesture_move.rs`, `gesture_resize.rs`, `canvas_camera.rs`, `test_touch_dnd.py`. Swipes and pinches with 3 to 5 fingers on a real panel: nothing.

### Drawing tablet

Hover, tap and stroke with pressure ([Drawing tablet](../../docs/input.md#drawing-tablet)).

```sh
fresh </dev/null; $R sh 'python3 /mnt/scripts/fake-pen tap 0.5,0.5' >/dev/null; $R msg cursor
```

- **Proof:** the pointer is in the middle of the display the pen goes to.
- **Checked by:** `tablet.rs`, `test_pen.py`, `test_krita_pen.py`.

### Gestures and keys that go to the app

A pinch with 2 fingers over a window, and every gesture without a binding
([Trackpad gestures](../../docs/bindings.md#trackpad-gestures)).

- **Checked by:** nothing.
- **To check:** the guest has no program that shows it. On a real session, pinch over a map or a picture in a browser: the page zooms and the canvas does not.

### Games that hold the pointer

A game locks the pointer, and driftwm does not move it ([Fullscreen](../../docs/windows.md#fullscreen)).

- **Checked by:** `pointer_constraints.rs`, `zero_relative_motion.rs`, `dialog_ends_fullscreen.rs`, `test_x11_relative_mouse.py`. A real game: nothing.
- **To check:** turn the camera in a game, open its menu, and leave fullscreen.

### Pointer theme

`[cursor]` ([Pointer](../../docs/input.md#pointer)).

```sh
printf '[cursor]\ntheme = "Adwaita"\nsize = 96\n' | fresh; inp goto 960 540; $R shot cursor.png
$R sh 'driftwm msg action spawn "env >/tmp/cursor.env"'; sleep 1; $R sh 'grep XCURSOR /tmp/cursor.env'
```

- **Proof:** an arrow about 96 pixels high in the picture, and both `XCURSOR` variables.
- **Checked by:** by hand only.

### On-screen keyboard

A program that types ([Order of panels](../../docs/layer-rules.md#order-of-panels)).

- **Checked by:** `virtual_keyboard.rs`. A real keyboard program: nothing, as the guest has none.

## Window rules

### Position, size, focus and fullscreen

[Placement and widgets](../../docs/rules-placement.md).

```sh
printf '[[window_rules]]\napp_id = "r*"\nposition = [200, 100]\nsize = [600, 400]\n[[window_rules]]\ntitle = "/^quiet$/"\nfocus_on_open = false\n[[window_rules]]\napp_id = "fs"\nfullscreen = true\noutput = "Virtual-2"\n' | fresh
win r1; wins; $R sh 'setsid -f foot -T quiet >/dev/null 2>&1'; sleep 1.5; wins; win fs; state '.fullscreen[] | [.app_id, .output]'
```

- **Proof:** `r1` is at 200, 100 with 600x400 and keeps the focus. `fs` is fullscreen on `Virtual-2`.
- **Checked by:** `window_rules.rs`, `window_rules_test.rs`, `window_opening.rs`, `test_window_rules.py`.

### Rule that refuses an app's requests for the focus

`focus_on_request` ([Focus and fullscreen](../../docs/rules-placement.md#focus-and-fullscreen)).

```sh
printf '[[window_rules]]\napp_id = "kitty"\nfocus_on_request = false\n' | fresh
$R sh 'setsid -f kitty -o allow_remote_control=yes --listen-on unix:@rig >/dev/null 2>&1'; sleep 3; $R msg move 0 0
win a; $R msg move 5000 0; cam 5000 0; sleep 10
$R sh 'kitty @ --to unix:@rig focus-window'; sleep 1; wins; view; $R msg focus kitty; sleep 1; wins; view
```

- **Proof:** `a` keeps the focus and the view stays at 5000, 0. `msg focus` then gives `kitty` the focus, with the view at 0, 0. Without the rule the request does that by itself.
- **Checked by:** `focus_on_request.rs`, `window_rules_test.rs`, `test_app_chromium.py`.

### Pinned windows and widgets

[Pinning to the screen](../../docs/rules-placement.md#pinning-to-the-screen) and [Widgets](../../docs/rules-placement.md#widgets).

```sh
printf '[[window_rules]]\napp_id = "p"\npinned_to_screen = "bottom-right"\nposition = [20, 20]\nsize = [570, 320]\n[[window_rules]]\napp_id = "w"\nwidget = true\nposition = [-600, 300]\n[[window_rules]]\napp_id = "m"\nwidget = "movable"\nposition = [-600, -300]\n' | fresh
win p; win w; win m; state '(.pinned[] | [.edge, .position]), (.windows[] | [.app_id, .position, .is_widget, .is_focused])'; cam 0 0
for id in 1 2; do inp goto-window $id , key-down leftalt , down left , move 100 0 , up left , key-up leftalt; done; wins
$R msg resize --id 0 400 300; $R sh 'wlr-randr --output Virtual-1 --scale 1.5'; sleep 1; state '(.pinned[] | [.edge, .position, .size]), (.outputs[] | [.name, .size])'
```

- **Proof:** the pin is at `bottom-right`, 20, 20, also at the end, with 400x300 on `Virtual-1` of 1280x720. `w` stays at -600, and `m` moves to -500.
- **Checked by:** `window_rules.rs`, `pinned_edge.rs`, `widget_stacking.rs`, `widget_snap.rs`, `test_widget.py`, `test_widget_tiled.py`, `test_window_rules.py`.

### Rules for snapping and for the edge drag

`snap` and `resize_on_border` ([Snapping and edges](../../docs/rules-placement.md#snapping-and-edges)).

```sh
printf '[[window_rules]]\napp_id = "foot"\nsnap = false\n' | fresh
win a; $R msg move -400 0; win foot; $R msg move 600 0; cam 0 0
left() { inp goto-window 1 , key-down leftalt , down left , move -280 0 , up left , key-up leftalt; wins; }
left; keys leftmeta leftshift q; $R msg move 600 0; sleep 1; left
printf '[[window_rules]]\ntitle = "wev"\nresize_on_border = false\n' | fresh
$R sh 'setsid -f wev >/dev/null 2>&1'; sleep 1.5; $R msg move 0 0; cam 0 0; wins
inp goto-window 0 $(state '.windows[0] | 1 + 4 / .size[0]') 0.5 , down left , move 100 0 , up left; wins
```

- **Proof:** `foot` is at 320, not 312, first as a window and then as a stand-in. `wev` has the same size before and after the drag 4 px beside its edge.
- **Checked by:** `snap_rule.rs`, `snap_actions.rs`, `widget_snap.rs`, `toggle_decoration.rs`, `border_ring.rs`, `interact_min.rs`, `window_rules_test.rs`.

### Keys that go to the app

`pass_keys` ([Keys](../../docs/rules-input.md#keys)).

```sh
printf '[[window_rules]]\napp_id = "game"\npass_keys = ["mod+w"]\n' | fresh
win other; win game; $R msg move 1500 0; sleep 1; view
keys leftmeta w; view; keys leftmeta minus; view; $R msg focus other; sleep 1; keys leftmeta w; view
```

- **Proof:** `Mod+W` changes nothing over `game`, `Mod+-` still zooms, and with the focus on `other` `Mod+W` works.
- **Checked by:** `digit_bindings.rs` for a list, `window_rules_test.rs`, `config_toml_test.rs`. `pass_keys = true`: by hand only.

### Mouse buttons that go to the app

`pass_mouse` ([Mouse buttons](../../docs/rules-input.md#mouse-buttons)).

```sh
printf '[[window_rules]]\napp_id = "draw"\npass_mouse = ["alt+left"]\n' | fresh; win draw; win b; $R msg move 720 0; cam 0 0
for id in 0 1; do inp goto-window $id 0.5 0.9 , key-down leftalt , down left , move 100 0 , up left , key-up leftalt; done; wins
```

- **Proof:** `draw` stays at 0, 0 and `b` moves to 820, 0.
- **Checked by:** `pass_mouse.rs`, `layer_bindings.rs`.

### Rule that keeps the pointer in the window

`confine_pointer` ([Pointer](../../docs/rules-input.md#pointer)), and `send-cursor-to-output` as the way out.

```sh
printf '[[window_rules]]\napp_id = "game"\nconfine_pointer = "fullscreen"\n' | fresh
win game; inp goto 1800 500 , move 300 0; $R msg cursor; inp goto 960 500; keys leftmeta f; inp goto 1800 500 , move 300 0; $R msg cursor
$R msg action send-cursor-to-output right; $R msg cursor; state .fullscreen
```

- **Proof:** the pointer is on `Virtual-2`, then at x 1919 and a hair (1/1024) of `Virtual-1`, then on `Virtual-2` with `game` still in the list `fullscreen`.
- **Checked by:** `confine_rule.rs`, `window_rules_test.rs`. A real game on two monitors: nothing.
- **Traps:** `goto` steers by `msg cursor`, so the push is a `move`. driftwm in a window has an absolute pointer, which the rule doesn't hold.

### Rule for how far a window scrolls

`scroll_factor` ([Scrolling](../../docs/rules-input.md#scrolling)).

```sh
printf '[[window_rules]]\ntitle = "wev"\nscroll_factor = 0.5\n' | fresh
$R sh 'setsid -f sh -c "exec stdbuf -oL wev" >/tmp/wev.log 2>&1'; sleep 2
inp goto-window 0 , scroll 1; view; $R sh 'grep value120 /tmp/wev.log'
inp key-down leftmeta , scroll 1 , key-up leftmeta; view; $R sh 'grep -c value120 /tmp/wev.log'
```

- **Proof:** `wev` gets a `value120` of 60, half a notch. With `Mod` the wheel zooms, and `wev` gets no second one.
- **Checked by:** `scroll_factor.rs`, `window_rules_test.rs`. How it feels in a real app with a real wheel or trackpad: nothing.

### Rules for panels

Look, `position` on the canvas, `layer_order`, and the message about a window rule for a panel
([Rules for panels](../../docs/layer-rules.md)).

```sh
$R sh 'cat > /tmp/bar.json' <<< '{"output": "Virtual-1", "modules-center": ["clock"]}'
bar() { $R sh 'setsid -f waybar -c /tmp/bar.json >/dev/null 2>&1'; sleep 3; state '[.layers, .canvas_layers]'; }
printf '[[layer_rules]]\nnamespace = "waybar"\nposition = [0, 300]\n' | fresh; bar
printf '[[layer_rules]]\nnamespace = "waybar"\nposition = [500, 0]\nborder_width = 10\n' | conf; state .canvas_layers
old='[[window_rules]]\napp_id = "waybar"\nposition = [0, 300]\n'
printf "$old" | fresh; bar; $R shot misplaced.png; $R logs | grep "count for panels"
printf "$old"'[[layer_rules]]\nnamespace = "waybar"\n' | conf; $R shot named.png
```

- **Proof:** waybar is in `canvas_layers` at 0, 300 and not in `layers`. The next config leaves it there and makes it 20 wider and higher. With the old rule it is in `layers`, the check finds no mistake, and `misplaced.png` and the log have the message. `named.png` has none.
- **Checked by:** `layer_rules.rs`, `layer_rules_test.rs`, `canvas_layer_membership.rs`, `frame_space.rs`, `chrome_pixels.rs`, `blur_pixels.rs`. That the message shows: by hand only.

### Let clicks through a panel

`click_through` ([Letting clicks through](../../docs/layer-rules.md#letting-clicks-through)).

```sh
$R sh 'cat > /tmp/bar.json; echo "* { all: unset; } #clock { background: #00ff00; }" >/tmp/bar.css' <<< '{"output": "Virtual-1", "layer": "top", "height": 30, "modules-center": ["clock"]}'
at() { $R msg focus b; sleep 1; cam 0 0; inp goto $1 20 , click left; wins; }
rule='[[layer_rules]]\nnamespace = "waybar"\n'
printf "$rule"'click_through = "transparent"\n' | fresh; $R sh 'setsid -f waybar -c /tmp/bar.json -s /tmp/bar.css >/dev/null 2>&1'; sleep 3
win a; win b; $R msg move --id 0 0 270; $R msg move --id 1 0 -270; at 700; at 960; printf "$rule" | conf; at 700
```

- **Proof:** `a`, which is behind the bar, has the focus after the first click, beside the clock. After the second, on the clock, and the third, without the rule, `b` has it.
- **Checked by:** `layer_see_through.rs`, `layer_rules_test.rs`. waybar itself: by hand only.
- **Traps:** waybar's own style has a faint background, which counts as drawn. Without `"layer": "top"` it is below the windows.

## Look

### Title bars

Who draws them, their size, colors and font, and `toggle-decoration`
([Title bars](../../docs/appearance.md#title-bars)).

```sh
printf '[decorations]\ntitle_bar_height = 40\nbg_color = "#00ff00"\n[[window_rules]]\napp_id = "s"\ndecoration = "server"\n' | fresh
win s; $R msg move 0 0; cam 0 0; wins; px 700 290; $R shot titlebar.png
$R msg action toggle-decoration minimal; sleep 1; wins; $R msg action toggle-decoration minimal; sleep 1; wins
```

- **Proof:** 0 255 0 in the bar, and a readable title in the picture. The window loses 40 pixels of height and gets them back.
- **Checked by:** `decorations.rs`, `toggle_decoration.rs`, `test_decoration_toggle.py`, `window_opening.rs`, `chrome_pixels.rs`. How the font looks: by hand only.

### Border, corners and shadow

[Corners and shadow](../../docs/appearance.md#corners-and-shadow) and [Borders](../../docs/appearance.md#borders).

```sh
printf '[decorations]\nborder_width = 6\nborder_color_focused = "#ff0000"\nborder_color = "#0000ff"\n' | fresh
win a; $R msg move -400 0; win b; $R msg move 400 0; cam 0 0; wins; px 207 540; px 1007 540; $R shot border.png
```

- **Proof:** 712x537. The border of `a` is 0 0 255, the one of `b` 255 0 0. The picture shows round corners and a shadow.
- **Checked by:** `chrome_pixels.rs`, `border_ring.rs`, `render_pixels.rs`, `chrome.rs`.

### Transparency and blur

[Transparency and blur](../../docs/appearance.md#transparency-and-blur).

```sh
printf '[background]\ntype = "none"\n[decorations]\nopacity_focused = 0.5\n' | fresh
win a; $R msg opacity; $R msg opacity 1 --id 0; $R msg opacity 0.5 --id 0
printf '[effects]\nblur_radius = 5\n[decorations]\nopacity = 0.6\nopacity_focused = 0.6\nblur = true\n' | fresh; win a; $R shot blur.png
```

- **Proof:** 0.5, 1, 0.5. In the picture the dots are blurred behind the window and sharp beside it.
- **Checked by:** `opacity.rs`, `blur_pixels.rs`, `translucent_fullscreen.rs`, `zoomed_damage.rs`.

### Animations

Windows grow in and fade out ([Animations](../../docs/appearance.md#animations)).

```sh
fresh </dev/null; $R record start anim; win a; keys leftmeta m; keys leftmeta m; keys leftmeta q; $R record stop
```

- **Proof:** the video shows the window grow in, change its size smoothly and fade out, with no flash.
- **Checked by:** `window_animation.rs`, `chrome_pixels.rs`, `zoom_bakes.rs`, `far_pixels.rs`. How smooth it feels on a GPU: nothing.

## Background

### Dot grid, shader and images

[Background](../../docs/background.md).

```sh
fresh </dev/null; px 300 900
$R sh 'printf "precision mediump float;\nvoid main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }\n" >~/red.glsl
python3 -c "
import struct,zlib
c=lambda k,d: struct.pack(\">I\",len(d))+k+d+struct.pack(\">I\",zlib.crc32(k+d))
open(\"/tmp/g.png\",\"wb\").write(b\"\\x89PNG\\r\\n\\x1a\\n\"+c(b\"IHDR\",struct.pack(\">IIBBBBB\",64,64,8,2,0,0,0))+c(b\"IDAT\",zlib.compress((b\"\\0\"+bytes([0,200,0])*64)*64))+c(b\"IEND\",b\"\"))"'
printf '[background]\ntype = "shader"\npath = "~/red.glsl"\n' | conf; sleep 1; px 300 900
for t in tile wallpaper; do printf "[background]\ntype = \"$t\"\npath = \"/tmp/g.png\"\n" | conf; sleep 1; px 300 900; done
```

- **Proof:** 235 235 237, then 255 0 0, then 0 200 0 twice.
- **Checked by:** `shader_docs.rs`, `render/background.rs`, `far_background_pixels.rs`, `output_geometry.rs`, `view_velocity.rs`, `test_glow.py`, `test_canvas_rect_shader.py`, `test_hw_shaders.py`. `animate_fps`: nothing.

### A mistake in the background

The dot grid shows, with a message at the bottom ([Reloading after an edit](../../docs/shaders.md#reloading-after-an-edit)).

```sh
fresh </dev/null; printf '[background]\ntype = "shader"\npath = "~/nope.glsl"\n' | conf; sleep 1; px 300 900; $R shot badbg.png
```

- **Proof:** 235 235 237, and a black bar with the reason at the bottom of the picture.
- **Checked by:** `shader_docs.rs`, and `test_hw_shaders.py` for the bar. The bar without real hardware: by hand only.

### Huge wallpapers

A tiled TIFF of any size ([Huge wallpapers](../../docs/gigapixel-wallpapers.md)).

- **Checked by:** `tile_chunks_tiff.rs`, `tile_chunks.rs` for the reading and the choice of squares. A whole picture on the screen, panned and zoomed: nothing.
- **To check:** the guest has no vips. Make the TIFF with the command on the page elsewhere, copy it in, set it as `tile`, pan and zoom, and look for squares that stay blurry.

### Another program's wallpaper

`type = "none"`, and a program such as swaybg draws
([Another program's wallpaper](../../docs/background.md#another-programs-wallpaper)).

```sh
printf '[background]\ntype = "none"\n' | fresh; px 300 900
```

- **Proof:** 0 0 0.
- **Checked by:** `test_app_wallpapers.py`, `wallpaper_canvas.rs` for clicks, taps and gestures on a wallpaper that takes input. swww, mpvpaper and `transparent_shader` over them: nothing.

## Desktop

### Panels, notifications and launchers

Layer surfaces take their space and the keyboard ([Bars and shells](../../docs/desktop.md)).

```sh
fresh </dev/null; $R sh 'setsid -f waybar >/dev/null 2>&1'; sleep 3; state .layers
win a; keys leftmeta m; wins
```

- **Proof:** `waybar` in the list, and the maximized window is 1050 high, not 1080.
- **Checked by:** `layer_map_focus.rs`, `layer_popup_focus.rs`, `layer_hide_focus.rs`, `layer_resize.rs`, `layer_bindings.rs` and `layer_gestures.rs` for the bindings over them, `test_layer_shell.py`, `test_launcher_typeahead.py`, `test_app_noctalia.py`, `test_app_wallpapers.py`. mako, swaync, fuzzel and wofi: nothing.

### Window list and bookmarks in a panel

[Windows and bookmarks in a panel](../../docs/desktop.md#windows-and-bookmarks-in-a-panel).

- **Checked by:** `foreign_toplevel.rs`, `ext_workspace.rs`, `test_taskbar.py`. A click on a bookmark in a real panel: nothing.

### Screenshots

`Print`, `Shift+Print` and `Ctrl+Print` copy to the clipboard ([Screenshots](../../docs/screenshots.md)).

```sh
printf '[keybindings]\n"mod+p" = "spawn grim - | wl-copy"\n"mod+shift+p" = "spawn driftwm msg screenshot window -o - | wl-copy"\n' | fresh
win a; keys leftmeta p; $R sh 'timeout 5 wl-paste -t image/png | file -'
keys leftmeta leftshift p; $R sh 'timeout 5 wl-paste -t image/png | file -'
```

- **Proof:** 3840 x 1080, both displays, and then 728 x 553, the window with its shadow.
- **Checked by:** `capture_pixels.rs`, `test_capture.py`, `config_bindings_test.rs` for `Ctrl+Print`. The whole way to the clipboard: by hand only. `Shift+Print`: nothing, as the guest has no slurp.

### Screenshots of the canvas

`driftwm msg screenshot`, also of what is off the screen
([Screenshots of the canvas](../../docs/screenshots.md#screenshots-of-the-canvas)).

```sh
fresh </dev/null; win a; $R msg move 0 0; cam 5000 5000
$R msg screenshot all -o /tmp/all.png; $R msg screenshot --scale 2 -o /tmp/w.png window
$R msg screenshot -o /tmp/r.png region 0 0 400 300; $R sh 'file /tmp/all.png /tmp/w.png /tmp/r.png'
```

- **Proof:** 888 x 713, 1456 x 1106 and 400 x 300.
- **Checked by:** `screenshot_write.rs`, `render_pixels.rs`, `far_pixels.rs`, `msg_screenshot_stdout_test.rs`, `test_screenshot_stream.py`.

### Hide a window from captures

`capture = false` in a window or layer rule ([Hiding a window](../../docs/screenshots.md#hiding-a-window)).

```sh
printf '[[window_rules]]\napp_id = "a"\ncapture = false\n' | fresh
win a; $R msg move 0 0; cam 0 0; $R msg state | grep no-capture; px 960 540; $R shot hidden.png
$R msg screenshot window -o /tmp/w.png; $R sh 'cat /tmp/w.png' >/tmp/w.png
$R record start hidden; keys leftmeta m; sleep 3; keys leftmeta m; $R record stop
```

- **Proof:** the line of the window, and `0 0 0` from grim. The terminal shows in `hidden.png`, which is taken from outside the guest. It is a black box in `/tmp/w.png` and in the video, also while it grows.
- **Checked by:** `capture_rule.rs`, `capture_rule_random.rs`. OBS through the portal, an output and a window, a recorder that takes dmabufs, and the menus, tooltips and dialogs of a hidden X11 app: by hand only. A browser through the portal, and the menu or the pointer image of a real X11 app beside a hidden one: nothing.

### Screen sharing and recording

[Screen sharing and recording](../../docs/screenshots.md#screen-sharing-and-recording).

```sh
fresh </dev/null; win a; $R record start share; keys leftmeta m; sleep 3
keys leftmeta m; $R record stop
```

- **Proof:** the video shows the window grow, and it covers the whole width of the screen while it is maximized.
- **Checked by:** `capture_pixels.rs`, `test_recording.py` for the last frame of a change and none after it, `test_app_obs.py`, `test_hw_share.py`. A browser call, and one shared window through the portal: nothing.

### X11 apps

Through xwayland-satellite ([X11 apps](../../docs/x11.md)).

```sh
fresh </dev/null; sleep 2; $R sh 'DISPLAY=:0 setsid -f xev >/tmp/xev.log 2>&1'; sleep 3; wins
inp goto-window 0 , click left , key a; $R sh 'grep -c -E "KeyPress|ButtonPress" /tmp/xev.log'
```

- **Proof:** a window in the list, and at least 2.
- **Checked by:** `test_session_env.py`, `test_dialog_focus.py`, `test_x11_relative_mouse.py`, `test_sharp_zoom.py`, `test_app_reaper.py`. Copy and paste between X11 and Wayland, and Steam: nothing.

## Config and scripts

### Reload the config, and see mistakes

Saving the file is enough ([How the config works](../../docs/config-file.md)).

```sh
fresh </dev/null; printf '[decorations]\nopacity = 3\nborder_width = 6\n' | conf; $R shot mistake.png; win a; wins
printf 'nonsense = 1\n' | conf; win b; wins; $R shot broken.png; conf </dev/null; $R shot fixed.png
```

- **Proof:** the first check warns, names the opacity, and the border still counts (712x537). The second is an error, and the settings from before stay (`b` is 712x537 too). Both pictures have the bar at the bottom, the last has none.
- **Checked by:** `config_reload.rs`, `config/tests.rs`, `config_robustness_test.rs`, `config_parse_test.rs`. That the bar shows: by hand only.

### Read and follow the state

`driftwm msg state`, `subscribe`, `bindings`, `layout`, `cursor` and the socket ([IPC](../../docs/ipc.md)).

```sh
fresh </dev/null; win a
$R sh '(timeout 4 driftwm msg --json subscribe >/tmp/sub.log &) ; sleep 1; driftwm msg zoom 0.5; sleep 2; tail -1 /tmp/sub.log' | tail -1 | jq .State.zoom
$R sh 'printf "\"State\"\n" | python3 -c "
import os,socket,sys
s=socket.socket(socket.AF_UNIX); s.connect(os.environ[\"XDG_RUNTIME_DIR\"]+\"/driftwm/ipc-\"+os.environ[\"WAYLAND_DISPLAY\"]+\".sock\")
s.sendall(sys.stdin.buffer.read()); print(s.recv(12))"'
```

- **Proof:** 0.5, and an answer that starts with `{"Ok":`.
- **Checked by:** `canvas_state.rs`, `state_events.rs`, `state_file_text.rs`, `ipc_docs.rs`, `ipc_bindings.rs`, `ipc_cursor.rs`, `ipc_socket.rs`, `lock_state.rs`, `test_state_file.py`, `real_clients.rs`.

### Control windows from a script

`move`, `resize`, `opacity`, `pin`, `click-through`, `focus`, `close`, `camera`, `zoom` and `action` ([CLI](../../docs/cli.md)).

```sh
fresh </dev/null; win a; cam 0 0; $R msg move --id 0 300 200; $R msg resize --id 0 800 600; sleep 1; wins
$R msg pin on --id 0; $R msg resize --id 0 600 400; sleep 1; state '.pinned[] | [.position, .size]'; $R msg pin off --id 0; $R msg close a; $R msg close nope; echo "exit $?"
```

- **Proof:** at 300, 200 give or take 1, 800x600. `true`, `600 400`, pinned at 200, 300 with 600x400 because the top left corner stays, `false`, and the last command fails with exit 1 and `no window matching`.
- **Checked by:** `resize_ipc.rs`, `pin_ipc.rs`, `pinned_edge.rs`, `click_through.rs`, `ipc_focus.rs`, `ipc_bounds.rs`, `camera_zoom_ipc.rs`, `ipc_placed_only.rs`, `ipc/client.rs`.
- **Traps:** a terminal takes whole letters, so its middle can be off by half a letter.

## Installation and extras

### Install

Packages, `make install` and the Nix modules ([Install](../../docs/install.md)).

- **Checked by:** `docs_setup_test.rs` for what the pages say, `nix/test.nix` for the NixOS module. Installing on Arch, Debian or Fedora and logging in from there: nothing.
- **To check:** a fresh VM of the distribution, the commands of its section, and a login.

### The set-up in extras

`extras/install.sh`, and its scripts ([The setup in extras](../../docs/desktop.md#the-setup-in-extras)).

- **Checked by:** `extras_test.rs` for the installer and the config. The scripts `lock.sh`, `idle.sh`, `spotlight.sh`, `battery_notify.sh`, `caffeine.sh` and `driftwm-decal`: nothing.
- **To check:** [its README](../../extras/README.md) has the programs they need, which the guest lacks. On a real session press `Super+L` for the lock screen and `Super+D` for the launcher.

### Drop-down terminal

`driftwm-summon` ([Drop-down terminal on one key](../../docs/rules-examples.md#drop-down-terminal-on-one-key)).

```sh
$R sh 'cat >/tmp/driftwm-summon; chmod +x /tmp/driftwm-summon' <extras/scripts/driftwm-summon
printf '[keybindings]\n"mod+g" = "spawn /tmp/driftwm-summon dropdown-term foot --app-id dropdown-term"\n[[window_rules]]\napp_id = "dropdown-term"\npinned_to_screen = "top"\nposition = [0, 40]\nsize = [1000, 400]\n' | fresh
for i in 1 2 3; do keys leftmeta g; state '[.pinned[] | .edge, .position], [.windows[].position]'; done
```

- **Proof:** pinned at `top`, 0, 40, then a window at 0, 0, then pinned at `top`, 0, 40 again, give or take 1.
- **Checked by:** by hand only.
