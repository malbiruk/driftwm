# The VM rig

`dev/rig/` runs driftwm on its real udev, libinput and DRM path inside a
QEMU/KVM guest. It drives the guest with injected input and `driftwm msg`
and checks what the compositor does. It is local only: no CI job runs it.
Use it for changes whose truth lives on the real input or display path.
`dev/rig/rig --hw` runs the same verbs on the machine's own GPU
([Real hardware](#real-hardware)).

## Rules

1. The input rule. `dev/rig/input.py` and `dev/scripts/fake-pen` create
   devices through `/dev/uinput`. Started on your machine, they type into
   your session, and so does an unpinned `driftwm msg`. Never run them
   outside the guest: everything a scenario does goes through `dev/rig/rig`.
   `input.py` refuses to create devices unless the machine reports the DMI
   product name `driftwm-rig` and the CPU's `hypervisor` flag. `fake-pen` has
   no guard.
2. The guest has no network after `provision`: only ssh and Tracy's port,
   forwarded from the host's `127.0.0.1`, reach it. Keep it that way.
3. One VM at a time. Run `rig down` when you stop. `up`, `down`, `provision`,
   `test` and `profile` take a lock, so a second one fails at once. A guest
   left running powers itself off after 30 minutes with no rig command.
4. `rig --hw` runs only after the machine's owner has said it is free.
5. Assert on `driftwm msg state` wherever a number exists, on pixels last.

## Requirements and setup

- x86_64 Linux with KVM (`/dev/kvm` read-write for you).
- The host tools, which `rig doctor` checks and names the package for, and a
  few GB under `~/.cache/driftwm-rig/`.
- A driftwm binary built against Fedora 43's libraries, which the guest
  uses. On another distribution, build in a Fedora 43 container:

  ```sh
  distrobox create --name driftwm --image registry.fedoraproject.org/fedora:43
  distrobox enter driftwm
  sudo dnf install gcc pkgconf-pkg-config wayland-devel libxkbcommon-devel \
      libseat-devel libdisplay-info-devel libinput-devel mesa-libgbm-devel \
      mesa-libEGL-devel systemd-devel
  ```

```sh
dev/rig/rig doctor
dev/rig/rig provision     # a few minutes, longer with the first image download
```

`provision` is the only step with network. It bakes
`dev/rig/cloud-init.yaml` into an image, and guest packages live there; after
that file changes, `rig up` refuses the stale image until you provision again.
Files in `dev/rig/guest/` are installed on every boot. `provision --apps` adds
the optional disk of [real apps](#real-apps).

## Daily commands

```sh
dev/rig/rig up [--heads N] [--bin PATH]  # boot, install target/debug/driftwm, start it
dev/rig/rig msg state                    # driftwm msg in the guest
dev/rig/rig sh 'setsid -f foot >/dev/null 2>&1'   # any command, as the session user
dev/rig/rig sh --root CMD                # ... or as root
dev/rig/rig logs -n 50                   # the compositor's journal
dev/rig/rig restart [--login|--tty]      # a fresh compositor; saved session state cleared
dev/rig/rig input goto 400 300 , click left , key a
dev/rig/rig input --serve                # one op list per line, JSON answers
dev/rig/rig test [--bin PATH] [-k EXPR]  # the scenarios; boots a VM if none is up
dev/rig/rig shot NAME.png [--head N]     # QEMU's screendump, from outside the guest
dev/rig/rig record start NAME            # a video from the guest; `record stop` copies it out
dev/rig/rig head 1 1920x1080             # plug the second display (index 1); `off` unplugs it
dev/rig/rig profile camera-flights       # a Tracy capture under a load: profiling.md
dev/rig/rig down
```

`rig help` lists every flag and its sizing and timeout variables. Screenshots and videos
land in `$RIG_ARTIFACTS` (`target/rig/manual/`), test runs in
`target/rig/<run>/`: pytest's log and junit file, the journal, and per
failure the state, driftwm's journal tail, the guest's journal of the last five
minutes and a screenshot.

- `rig sh` runs one command line as the session user, with its Wayland and
  D-Bus environment. Start long-lived programs with `setsid -f` and redirect
  their output: a client that holds the output open holds the command.
- `shot` shows what the virtual display scans out, not what driftwm
  re-renders for a capture client. Read speeds from a `trace`, not a video.
- `rig input` runs `dev/rig/input.py`; its docstring lists the ops. It makes
  a mouse, a keyboard, one touchscreen per output and a clickpad. For a pen,
  run `rig sh 'python3 /mnt/scripts/fake-pen tap 0.5,0.5'`; for what libinput
  makes of a device, `rig sh --root 'libinput debug-events'`.
- With a VM already up, `rig test` reinstalls the build when the session
  started from another one, and stops only a VM it booted. A VM booted from
  another checkout is refused: run `rig down` from that one first.
- A full run takes about 20 minutes, three of them for the real apps, so
  split long runs with `-k`.

## Writing a scenario

Scenarios are pytest files in `dev/rig/scenarios/`, run on the host. Each
test gets a fresh compositor on `BASE_CONFIG` (`conftest.py`) merged with its
own `@pytest.mark.config({...})`. The config must pass
`driftwm --check-config` without a warning, because a warning silently drops
a binding.

Markers: `config`, `session_mode` (`direct`, `login` or `tty`), `heads` (n
displays), `seconds` (the time limit, 180 by default), `hw` (hardware only)
and `vm_only` (skipped on hardware, with a reason).

The `rig` fixture gives `state()`, `windows()`, `window(id)`, `camera()`,
`zoom()`, `cursor()`, `msg(...)`, `sh(...)`, `settle(read)` (two equal reads
in a row), `wait_for(read, what)`, `wait_window(app_id=..., pid=...)`,
`client(app_id)` (a foot window), `wev()` (a wev window with its event log),
`inp(ops)` (the input tool's long-lived mode), `need(program)` (fail in the
VM when a guest package is missing) and `trace(...)`. A trace records the
compositor's state per rendered frame with guest-side timestamps
(`dev/rig/probe.py`); take timings from it, not from host clocks.

- A scenario that pins a known bug is `xfail(strict=True,
  raises=AssertionError)` with the reason. Everything else must fail some
  other way: a plumbing wait passes `error=WaitTimeout` to `wait_for` or
  `settle`, and a precondition uses `pytest.fail(...)`.
- A check that a client saw nothing ends with a positive one, so a dead
  client cannot pass it.
- X11 scenarios (`test_x11_*.py`) turn Xwayland on with a `config` marker
  (`BASE_CONFIG` has it off) and run clients through `xwayland-satellite`;
  `dev/rig/lockprobe.py` stands in for a game that captures the mouse.

## Real apps

The `test_app_*` scenarios run programs people use, each around something that
broke for a user once. Their programs sit on a second disk, which `rig up`
attaches when it is there; without it they skip.

```sh
dev/rig/rig down
dev/rig/rig provision --apps    # about 6 minutes; a 2.1 GB image
dev/rig/rig test -k 'test_app_ or first-event'    # only what needs it
```

- `dev/rig/apps.yaml` bakes the disk: an Arch Linux root from one day's
  snapshot of the package archive, plus pinned downloads. To move to newer
  versions, change the snapshot's date; `/opt/rig-apps/etc/rig-apps` in the
  guest lists what is on it. After the file changes, `rig up` leaves the stale
  disk out and says so.
- In the guest, `rig-app CMD` runs a program from that disk in the session,
  under that root's own libraries: `rig sh 'setsid -f rig-app chromium
  >/dev/null 2>&1'`. Its D-Bus services do not start by themselves, since the
  guest's bus knows only the guest's; `test_app_obs.py` starts a bus of its own.
- Flatpak is the exception: `test_app_flatpak.py` installs Fedora's packages of
  it from the disk into the guest, where it runs its app as for any user. They
  stay until `rig down`.
- `realapps.py` has the helpers. An `App` runs in an empty home under
  `/tmp/rig-apps/` with `WAYLAND_DEBUG` on, so a scenario can wait for what
  the program said or got; a failed run keeps the log.
- Places on the screen are the program's own layout. They hold as long as its
  version does, so check them after changing the snapshot.
- REAPER is proprietary: download its archive yourself and name it in
  `RIG_REAPER_TARBALL`. The scenario's skip says which.
- The snapshot's packages are signed with keys that expire one day. When a bake
  fails over a signature, move the snapshot's date. Flathub drops old commits:
  when one is gone, pin the app's and its runtime's current ones.

The VM has no GPU, so its programs draw in software and nothing here shows a
driver's bug. Two fixtures stand in for what a program needs of one.
`shared_buffers` lets clients hand the compositor dmabufs, through the virtual
display's own node; `virtual_gpu` runs the compositor on the kernel's virtual
display driver (vkms), for a program that wants more than 32 bits a pixel.

What stays unseen, per program:

- **Chromium:** video decoded on the GPU, and its windows' dmabufs: it hands
  over shared memory here.
- **OBS, wf-recorder:** a GPU's buffer formats and modifiers, and hardware
  encoders. The sound comes from a silent null device, so only where the two
  streams start is judged, not whether they drift apart.
- **REAPER:** audio devices and plugin windows.
- **noctalia, DankMaterialShell:** the parts about hardware the guest lacks, such
  as Wi-Fi, Bluetooth, a battery and a backlight.
- **hyprpaper:** a real display; vkms has one 1024x768 output that only a
  capture shows.
- **Flatpak:** portals, and an app that draws on the GPU.
- **The old SDL3:** a game. `lockprobe.py` reads the mouse the way one does.

## How it is built

State lives in `${XDG_CACHE_HOME:-~/.cache}/driftwm-rig/` (mode 0700): the
images, a throwaway ssh key and, in `run/`, the running VM, one per state
directory. Every boot gets a fresh overlay disk, so nothing survives `down`.
Direct mode (the default) starts `driftwm --backend udev` from a unit on tty1;
login mode (`rig restart --login`) starts `driftwm-session`, as a display
manager would; tty mode (`rig restart --tty`) logs in on the console and types
`exec driftwm` into the shell, with its output sent to the journal. The binary
is copied into the guest; `dev/rig/`, `dev/scripts/` and `resources/` are shared
read-only.

## The sandbox and limits

- The GPU is virtual: llvmpipe on virtio-gpu. Driver bugs, real scan-out and
  panel behaviour do not show.
- Frame times follow the host's load. A timing scenario fails when the guest
  is too slow to judge.
- `rig relogin` is a logout and login through logind, not a display manager.
- `journalctl -u` finds nothing in the guest, because the compositor moves
  into its session scope. Use `rig logs`.
- "Unable to become drm master", "failed to create signaled syncobj" and
  "Failed to destroy old mode property blob" in the guest's log mean nothing.
- `rig input --serve` prints a ready line before the first reply, so a driver
  reads it first.

## Real hardware

`dev/rig/rig --hw` runs a build on this machine's own GPU and displays, with
the verbs of the VM rig: a real driver, real KMS page flips, a fullscreen
window's buffer scanned out directly, and the GPU's share of a frame's cost.
The machine needs systemd 258 or newer with logind and virtual terminals (the
setup checks the installed version, so reboot after a systemd upgrade before
the first run), a `login` PAM service that runs `pam_systemd`, sudo (the
original implementation) and a merged `/usr`. The setup has been run on
Fedora.

The build runs as the system user `driftrig`, from a unit on a spare virtual
terminal (`tty8` by default).

### What it protects, and what it does not

- Its windows, input and crashes cannot touch the desktop session, and its
  user cannot read the owner's home.
- It is not a sandbox for whoever runs it, who already runs as the owner's
  user.
- While the rig's VT is on screen, `driftrig` has the rights of a logged-in
  local user: the GPU and input devices. Everything typed there goes to the
  build under test, and no lock screen guards it.
- Run nothing secret through `rig --hw sh`: it shares the build's uid.

### The rule

Before the first run, save your work and switch VTs once by hand
(Ctrl+Alt+Fn and back), so the way out is known. Nothing enforces rule 4: a
run asks for no password.

### One-time setup

`dev/rig/hw-setup` runs as root, and a checkout is writable by its user. So
copy it, read the copy, run the copy by its full path (a sudo without
`secure_path` would otherwise look the name up on your own `PATH`); `plan`
needs no root:

```sh
sudo install -o root -g root -m 0755 dev/rig/hw-setup /usr/local/sbin/driftwm-rig-setup
less /usr/local/sbin/driftwm-rig-setup
/usr/local/sbin/driftwm-rig-setup plan --for "$USER"
sudo /usr/local/sbin/driftwm-rig-setup install --for "$USER" [--vt N] [--max-run SPAN]
dev/rig/rig --hw doctor
```

`--for` names the one user who drives the rig. `--vt` defaults to 8 and must
be free and above logind's `NAutoVTs`; `--max-run` defaults to `3h`. `install`
creates the user `driftrig`, the unit, a watch unit that stops the run when the
foreground VT leaves the rig's, and a sudoers file for the `--for` user.
A machine set up from an earlier copy keeps working, and takes up a newer
copy's changes at its next `install`, which rewrites only what differs.
`plan` and `install` first check the commands the setup runs, the paths its
files name, the merged `/usr` and systemd's version, and list on one line
whatever is missing; `install` stops there. On a system other than Fedora
they say so on one line. `rig --hw doctor` checks grim, alacritty, foot,
kitty, jq, pytest and ss; a scenario that needs another program skips when it
is missing, naming it. `sudo /usr/local/sbin/driftwm-rig-setup remove` stops
the units and removes all of it, reporting `gone` or `LEFT` per item; with
anything `LEFT` it exits non-zero, so run it again.

### Daily commands

```sh
dev/rig/rig --hw up [--bin PATH]   # start target/debug/driftwm on the rig's VT
dev/rig/rig --hw msg state         # also `sh`, `status`
dev/rig/rig --hw shot NAME.png     # grim in the session; --output NAME
dev/rig/rig --hw logs -n 50        # this run's log; --prev, the run before
dev/rig/rig --hw restart           # clears saved session state; --keep-state
dev/rig/rig --hw test              # the scenarios; starts a run if none is up
dev/rig/rig --hw profile camera-flights   # profiling.md
dev/rig/rig --hw down
```

`input`, `head`, `relogin`, `record` and `provision` refuse on this target.
`up` refuses while a run is up. Nothing survives from one run to the next.
`sh`, `msg`, `shot` and `restart` need the run up and its VT in front; with
another VT in front they abort the run. `test` keeps a run that is up
and refuses one of another build than `--bin`.

### Scenarios on hardware

Each start costs two VT switches, so with `--hw` the scenarios share one
compositor. Each reloads it onto `BASE_CONFIG_HW` plus its `config` marker.
Each scenario's log is held to a deny-list (`DENY` in `conftest.py`) of
failed frames, modesets, shaders, captures and panics. Assert on the log
first, `msg state` second, pixels third. The `test_hw_*.py` scenarios, and
any other marked `hw`, run only with `--hw`. The others run when they need no
injected input, virtual heads, relogin, recording or QEMU's screenshot; the
rest skip with their reason.
The scan-out scenarios run kitty, which hides the pointer resting over it: a
pointer drawn into the frame, as where the display controller has no cursor
plane, keeps the window off the primary plane, so scan-out under a pointer
that shows is not asserted: they fail with their own message, "the pointer
still shows", when the client does not hide it. Where the pointer is drawn
into the frame, the shared-memory scenario's count of 0 proves nothing: the
pointer alone keeps it there.
`RIG_SOURCES` names a checkout's root for the scenarios that read `extras/`
and `docs/`, so `--hw test` can run from a copied tree.

### Buffers given back too early

`dev/rig/early_release.py` is a client with explicit sync that counts the buffers
it gets back while a GPU job that reads them still runs. Its docstring says what
the numbers mean. The VM has no GPU for it.

```sh
tar -C dev/rig -c early_release.py screencopy.py | dev/rig/rig --hw sh \
    'mkdir -p /tmp/early && tar -xC /tmp/early && python3 /tmp/early/early_release.py --size 3840x2160'
```

`"early"` has to be 0. To prove that it measures anything on this machine, run it
against a build with the hold taken out, where `read_fences` in
`src/state/held_buffers.rs` returns `Vec::new()`: that one has to give more than 0.
If it gives 0 as well, the 0 of the real build says nothing. The client exits with
3 where driftwm offers no explicit sync, and driftwm's log says why.

### The screen, and the ways back

| Event | The run | The screen |
| --- | --- | --- |
| `rig --hw down` | stops | back to the VT the run started from |
| Someone presses Ctrl+Alt+Fn | the watch unit stops it within about a second | stays where they put it |
| The build crashes or is killed | ends | back by itself |
| The build ignores SIGTERM | killed after the stop timeout | back |
| The time limit (`--max-run`) | stops | back |
| `driftwm-rig-setup remove` | stops | back |

When the build cannot handle keys, use `rig --hw down` or `sudo systemctl
stop driftwm-rig.service` from another machine over ssh.

### Limits

- No injected input: an injected device reaches whichever session is on
  screen. Scenarios and loads that need it skip or refuse.
- A grim shot is a re-render for a capture client, not what the panel scans
  out; a trace with `flips=True` shows what the panel got.
- Plug every monitor in before `up`, never during a run.
