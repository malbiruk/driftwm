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

## Requirements

- A running Wayland session (`WAYLAND_DISPLAY` set).
- `jq`, and `foot` or `alacritty` (`NESTED_TERM` picks one).
- A build of this tree: `cargo build --bin driftwm`. The script runs
  `target/debug/driftwm` of its checkout; `NESTED_BIN` names another binary.
- `NESTED_CONFIG` can point to a config file copied into the nested instance.

## Commands

```sh
dev/scripts/nested up                    # start it; prints "up on wayland-N"
dev/scripts/nested client fillA          # a terminal with app_id fillA, once it maps
dev/scripts/nested client demo -- sh -lc 'printf "Demo\\n"; exec sleep infinity'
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

To try the pinned-window fullscreen rule, start the nested compositor with the
checked-in test config and open two terminal clients:

```sh
NESTED_CONFIG="$PWD/dev/config/pin-over-fullscreen.toml" dev/scripts/nested up
dev/scripts/nested client pin-demo -- sh -lc 'printf "Pinned over fullscreen\\n"; exec sleep infinity'
dev/scripts/nested client fullscreen-demo -- sh -lc 'clear; exec sleep infinity'
```

Focus `fullscreen-demo` and press `Alt+F` or `Super+F` inside the nested window.
The `pin-demo` terminal should remain visible and clickable above it. In a
nested session the usual `Mod` is Alt; Super may be captured by the host desktop.
Stop the test with `dev/scripts/nested down`.

Positions and the camera are canvas coordinates, Y up, as in
[the IPC docs](../../docs/ipc.md). One instance runs per user; its files live
in `$XDG_RUNTIME_DIR/driftwm-nested/` until `down`. By default its config holds
only `autostart = []`; with `NESTED_CONFIG`, it copies that file instead. Your
normal config and autostart don't reach it. Stop it with `down`, not `pkill`:
a `pkill` pattern also matches a driftwm desktop.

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
