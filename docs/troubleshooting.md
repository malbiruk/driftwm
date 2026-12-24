# Troubleshooting

<!-- description: What to do when a key, a window, a monitor or an app in driftwm doesn't work as expected, and where the log is. -->

`driftwm --check-config` prints what is wrong in the config. The log of the running session:

```bash
journalctl --user -u driftwm.service -b
```

If `driftwm` was started by hand, the log is in that terminal.

Questions go to [Discussions](https://github.com/malbiruk/driftwm/discussions), bugs to
[Issues](https://github.com/malbiruk/driftwm/issues).

## Install and start

### driftwm isn't in the session menu

On GNOME's login screen the menu is the gear in the corner, shown once the user is picked.

`make install` puts driftwm under `/usr/local`, and some login screens look only under
`/usr`. Move the install there:

```bash
sudo make uninstall
sudo make install PREFIX=/usr
```

The first line removes the copy under `/usr/local`, which would otherwise start first.

### `Mod+Return` or `Mod+D` opens nothing

Only the pointer spins for a moment. No terminal or launcher is installed, or `$TERMINAL` or
`$LAUNCHER` names one that isn't there.

`Mod+Ctrl+Shift+Q` quits, and after a login to the old desktop they can be
[installed](install.md#programs-for-the-default-keys). `Ctrl+Alt+F3` instead opens a text
console to log in and install them. `Ctrl+Alt+F1` or `Ctrl+Alt+F2` goes back, depending on the
distro.

### dnf prints "Failed to enqueue some jobs"

An update of the Fedora package prints this twice:

```text
Failed to start jobs: Failed to enqueue some jobs, see logs for details: Invalid argument
```

The update asks systemd to restart driftwm, which would close every app. `driftwm.service`
refuses that, and the update itself goes through. `systemctl --user stop` and `restart` of it are
refused too. To end the session from a script, use `driftwm msg action quit`.

### The background is the dot grid, not the chosen one

The file wasn't found, or the shader has a mistake. The message at the bottom of the screen says
which.

## Windows

### A window is gone

It is somewhere else on the canvas. `Mod+W` shows all windows, and `Alt+Tab` goes through them.
Windows can't be minimized.

### A window doesn't react to the mouse

It may let clicks through to what is behind it. `driftwm msg --json state` then has
`"click_through":true` for it, and `driftwm msg click-through off --id 5` with its `id` ends that. See
[Letting clicks through](windows.md#letting-clicks-through).

### An app doesn't come back after a restart

It has no `.desktop` file that fits, see
[Which windows can be suspended](suspend.md#which-windows-can-be-suspended).

### A window rule does nothing

See [When a rule doesn't work](window-rules.md#when-a-rule-doesnt-work). A panel or a launcher
needs a [layer rule](layer-rules.md).

## Keys and input

### A binding from the config does nothing

`driftwm msg bindings` prints the bindings in effect. If it is missing there, the message at the
bottom of the screen says why, and `driftwm --check-config` prints it. When Mod is Alt, a binding
that names both `mod` and `alt` is skipped, such as `mod+alt+x`. Where Mod is Alt only because
driftwm runs in a window on another desktop, there is no message, just a line in the log.

### The keyboard types the wrong letters

With no layout in the config, driftwm uses the system's keyboard settings, the ones
`localectl status` shows, and US if there are none. A layout that another desktop keeps in
its own settings is not among them. Set it in the config:

```toml
[input.keyboard]
layout = "de"
```

For a second layout and the key that switches between them, see
[Several layouts](input.md#several-layouts).

### `Mod+1` does nothing on a French keyboard

On an AZERTY layout the number row types `&`, `é`, `"` and `'`, so the default `Mod+1` to
`Mod+4` don't match. `Mod+Shift+1` to `Mod+Shift+4` do, since Shift types the digits. Bind
the bookmarks to the characters the keys type:

```toml
[keybindings]
"mod+ampersand" = "go-to-bookmark 1"
"mod+eacute" = "go-to-bookmark 2"
"mod+quotedbl" = "go-to-bookmark 3"
"mod+apostrophe" = "go-to-bookmark 4"
```

### Print, volume or brightness keys do nothing

The program behind the key is missing, see
[the list](install.md#programs-for-the-default-keys).

### `Alt` + drag doesn't work in Blender or GIMP

driftwm uses it to move windows. A window rule
[gives it to one app](rules-input.md#mouse-buttons).

### Bindings with `Alt+Shift` do nothing

The keyboard option `grp:alt_shift_toggle` in the config takes them. Use
[a binding](input.md#several-layouts) to switch the layout instead.

## Picture

### Everything is too small or too big

With no `scale` in the config, a monitor gets its scale from the size it reports. Some TVs
and projectors report a wrong size. [Set the scale for the monitor](monitors.md).

### The pointer doesn't reach the other monitor

Monitors with a `position` in the config have to touch, and a position counts in scaled
pixels: at scale 1.5 a monitor 2880 wide takes 1920. When an automatic scale opened the gap,
the message at the bottom of the screen names the two monitors. Set `scale` or new positions
for them.

The window rule [`confine_pointer`](rules-input.md#pointer) also stops the pointer, at the edge of
its window.

### Flicker or crashes, mostly on NVIDIA

Try the settings in [Flicker and crashes](monitors.md#flicker-and-crashes).

### An old picture in a window, on NVIDIA

With an NVIDIA card, driftwm in a window on another desktop can show a closed window or an out of
date picture. Starting it this way draws it on the processor with Mesa, which is slower:

```bash
__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json LIBGL_ALWAYS_SOFTWARE=1 driftwm
```

### A monitor stays black

A wrong `mode` can do that, or `gpus = "render"` with a monitor on the other graphics card. See
[Monitors](monitors.md).

## Apps

### An X11 app doesn't start

`xwayland-satellite` wasn't there when driftwm started.
[Install it](install.md#programs-for-the-default-keys), then log out and in.

### Screen sharing shows no monitors or windows

The portal or its menu program is missing, see
[Screen sharing](screenshots.md#screen-sharing-and-recording).
