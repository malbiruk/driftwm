# Extras

An example setup for driftwm, ready to install: a config, the scripts it calls,
a sheet of shortcuts, a lock screen, a launcher theme and wallpapers.
[flotsam](#flotsam), an island at the top of the screen with a control center
and notifications, is optional.

![Home: the sheet of shortcuts over a photo of a windy coast, and flotsam's clock at the top of the screen](../assets/extras/home.webp)

![Zoomed out over a file manager, a text editor, a calculator and two frosted terminals, with the launcher listing open windows and apps](../assets/extras/windows.webp)

- Focus follows the pointer.
- Super+D searches open windows, suspended windows and apps in one list.
- Super+L locks the screen. It also locks before the machine sleeps.
- A notification comes when the battery runs low.
- foot, kitty, Alacritty and the launcher are see-through and frosted.
- A photo of the sea covers the canvas and scrolls with it.
- A sheet of shortcuts lies at home, the canvas origin.

## Install

```sh
./install.sh
```

It copies the files into `~/.config/driftwm/` (fuzzel's into
`~/.config/fuzzel/`). On Fedora and Arch it asks whether to install flotsam.
Then it lists the programs you are missing, with one command that installs them
on Fedora, Arch, Debian, Ubuntu or openSUSE. Log out and back in, and press
Super+A to go home, where the sheet is.

`--island` installs flotsam without the question, `--no-island` leaves it
out.

### Running it again

After a `git pull`, run it again to get the new versions.

- A file you haven't changed gets the new version.
- A file you edited stays. The new version goes next to it, as `config.toml.new`
  for example.
- A file it didn't install, such as a config.toml you had before, moves to
  `config.toml.<date>.bak` first. Your background stays: the new config.toml
  gets the `[background]` of the old one, and counts as a file you edited.
- Other files in `scripts/` and `wallpapers/` stay as they are.

It compares with the copies it keeps in
`~/.local/state/driftwm-extras/installed/`.

If you have the extras with the Quickshell dashboard, its files stay in
`~/.config/driftwm/quickshell/`, and the script prints the command that goes back
to it.

## Home

Super+A or a four-finger pinch out goes home, and again goes back.

config.toml has two rules, commented out, that place your notes app and your
messenger left and right of the sheet, and start them at login if they were open
when you logged out. Put in their app ids and remove the `#`.

To remove the sheet, delete the `driftwm-shortcuts` line in `autostart`. To
close it right away, run `pkill -f driftwm-shortcuts`.

## Wallpaper

The photo is [Seaside during daytime](https://unsplash.com/photos/seaside-during-daytime-Kc7xqFTtcc4)
by [Robert Bye](https://unsplash.com/@robertbye) on Unsplash. It is under the
[Unsplash License](https://unsplash.com/license), not driftwm's GPL.

To use your own picture, one of the shaders or driftwm's own dot grid, change
`[background]` in config.toml. The comments there show how.

## flotsam

[flotsam](https://github.com/malbiruk/flotsam) is a separate project under
GPL-3.0, based on [Tide Island](https://github.com/enhaoswen/Tide-island) by
enhaoswen and [Tide Island Extended](https://github.com/Bimbok/Tide-island-extended)
by Bimbok.

It is a small island at the top of the screen with the clock and the playing
track. Notifications show up in it, and the volume and brightness as you change
them. It slides away while a window covers it and comes back when the spot is
free, or when the pointer touches the top edge. It starts as a user service when
you log in to driftwm from the login screen. When that service is off, the
flotsam line in `autostart` starts it. If you start driftwm from a console,
where the service doesn't start, put `"flotsam",` in place of that line.

| | |
|---|---|
| Super+E, or a click on the island | control center: Wi-Fi, Bluetooth, sound, brightness, battery, power menu |
| Super+N | notifications |
| Super+V | clipboard history, with cliphist installed |

`install.sh` fetches a fixed version of it into
`~/.cache/driftwm-extras/flotsam/` and runs its installer, which uses sudo to
install packages, and itself into `/usr`. It builds from source for several
minutes. Tried on Fedora 45 and Arch. It can't be installed on a system with a
read-only `/usr`, such as Fedora Silverblue or Bazzite.

Its settings go into `~/.config/flotsam/` if that folder doesn't exist yet. If
you used Tide Island, flotsam takes your Tide Island settings instead. To change
them, use flotsam Settings from the app list.

What it sends over the network is in
[its README](https://github.com/malbiruk/flotsam#what-goes-online).

### Removing it

```sh
~/.cache/driftwm-extras/flotsam/install.sh --uninstall
```

It turns off its service and asks whether to remove the Quickshell it built. The
other packages it installed stay: the volume, brightness and screenshot keys use
some of them. Then delete the flotsam line in `autostart` and the Super+E,
Super+N and Super+V bindings in config.toml. Notifications then need mako or
another notification daemon: `./install.sh` lists what is missing.

If that folder is gone, run `./install.sh --uninstall` in a new clone of
flotsam.

### Without it

Super+E, Super+N and Super+V do nothing. Notifications come from mako, swaync or
dunst, whichever is installed: the first notification starts it, so it needs no
line in `autostart`.

### Another shell

To use noctalia, DankMaterialShell or another shell, put its command in place of
the flotsam line in `autostart`, and its own commands on Super+E, Super+N and
Super+V. If flotsam is installed, turn off its service too:
`systemctl --user disable --now flotsam.service`.

## Contents

- `config.toml`: only what differs from the defaults.
  [`config.reference.toml`](../config.reference.toml) lists every option.
- `shortcuts.svg`: the sheet, plain SVG text you can edit.
- `swaylock.conf`: the lock screen, black with a thin ring while you type.
- `scripts/`:
  - `spotlight.sh`: the search on Super+D.
  - `lock.sh`, `idle.sh`: lock on Super+L and before sleep.
  - `battery_notify.sh`: the low-battery notification.
  - `driftwm-decal`: puts a picture on the canvas. The sheet is one, see
    [window rules](../docs/window-rules.md).
  - `driftwm-summon`: a drop-down terminal on one key, see
    [window rules](../docs/window-rules.md).
  - `caffeine.sh`: the island's caffeine button. While it is on, closing the lid
    doesn't suspend the machine.
- `wallpapers/`: the photo `seaside.jpg` and shader backgrounds.
- `fuzzel/`: the launcher's theme.
- `flotsam/`: the island's settings and colors.
- `waybar/`: a bar for touchscreens, with a button for the on-screen keyboard.
  Not installed. The line that starts it is at the top of `touchbar.jsonc`.
