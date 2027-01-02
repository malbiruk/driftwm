# The nested driver

`dev/scripts/nested` starts driftwm with the winit backend as a window inside
the Wayland session you are in, and drives it over its IPC socket: it opens
terminals with a chosen app_id, runs actions, reads the camera, zoom and
windows, and takes canvas screenshots. It is the quick step between the
in-process fixture and the VM rig ([rig.md](rig.md)): no VM, no root.

Its `mod` is Alt, as in any nested window, so the host desktop keeps its Super
combos. It has one output and no input devices of its own, so there is no second
output, touch, gestures or tablet, and `msg` cannot move the pointer. For
those, use the rig.

## Infinite WM preview

`dev/scripts/infinite-wm` builds a separately named executable under the
checkout's ignored `target/` directory, then runs it only as a nested winit
window. Its persistent config is
`$XDG_CONFIG_HOME/infinitewm/config.toml` (or `~/.config/infinitewm/config.toml`
when `XDG_CONFIG_HOME` is unset or relative). The starter config has corner-only
borders and no autostart; it does not read or write the host compositor's config.
The nested Wayland display gets its own IPC socket. This is a removable preview,
not a bare-metal installation or a full rename of DriftWM's internal protocol
names.

```sh
dev/scripts/infinite-wm build
dev/scripts/infinite-wm up
dev/scripts/infinite-wm client preview
dev/scripts/infinite-wm shot target/infinite-wm-preview.png
dev/scripts/infinite-wm down
dev/scripts/infinite-wm uninstall
```

Open `target/infinite-wm-preview.png` in VS Code to inspect the screenshot.
`uninstall` asks before stopping the nested preview and removing its binary and
config file. It leaves the source checkout in place; delete that folder
separately if desired.

## Requirements

- A running Wayland session (`WAYLAND_DISPLAY` set).
- `jq`, and `foot` or `alacritty` (`NESTED_TERM` picks one).
- A build of this tree: `cargo build --bin driftwm`. The script runs
  `target/debug/driftwm` of its checkout; `NESTED_BIN` names another binary.

## Commands

```sh
dev/scripts/nested up                    # start it; prints "up on wayland-N"
dev/scripts/nested client fillA          # a terminal with app_id fillA, once it maps
dev/scripts/nested wins                  # id, app_id, position, size, focus per window
dev/scripts/nested win 0                 # one window's position and size
dev/scripts/nested id fillA              # the id of an app_id
dev/scripts/nested view                  # camera x, camera y, zoom
dev/scripts/nested settle                # the same, once it holds still
dev/scripts/nested act fill-window       # any config action
dev/scripts/nested setview -700 -450 0.6 # zoom, then camera
dev/scripts/nested focus 0
dev/scripts/nested shot /tmp/canvas.png  # driftwm msg screenshot
dev/scripts/nested msg state --json      # any driftwm msg command, not settled
dev/scripts/nested down                  # stop it and the clients it started
```

Positions and the camera are canvas coordinates, Y up, as in
[the IPC docs](../../docs/ipc.md). One instance runs per user; its files live
in `$XDG_RUNTIME_DIR/driftwm-nested/` until `down`. Its config holds only
`autostart = []`, so neither your config nor its autostart reaches it. Stop
it with `down`, not `pkill`: a `pkill` pattern also matches a driftwm desktop.

## The pin

An unpinned `driftwm msg` targets `$WAYLAND_DISPLAY`: in a terminal on your
desktop, that is your own session. Every command the script sends exports
`DRIFTWM_SOCKET` for the nested instance, and refuses when the instance is
gone or is the session you are in. A `driftwm msg` typed by hand needs the
same pin:

```sh
D=$(cat "$XDG_RUNTIME_DIR/driftwm-nested/display")
DRIFTWM_SOCKET=$XDG_RUNTIME_DIR/driftwm/ipc-$D.sock driftwm msg state
```

## Gotchas

- The view and the windows animate. Every command that changes something
  returns once two reads 0.25 s apart agree on the camera, the zoom and
  every window, and fails when they still differ after 20 s. `msg` is the
  one command that does not settle: follow it with `settle`, not a `sleep`.
- `focus` pans the camera to a window that is not fully visible, and then also
  zooms to 1.0 (`[zoom] reset_on_activation`, on by default). Focus first, then `setview`, which
  zooms before it sets the camera: a zoom holds an anchor point still and
  drags the camera with it.
- `fill-window` on a window that already has the geometry a fill would give it
  changes no geometry: it marks the window filled and saves the view. The next
  press unfills only if that would change something, else it fills again from
  the current view. A fit window, one its own maximum holds back, and one
  outside the usable area stay unchanged.
