# Starting programs

<!-- description: Start programs together with driftwm, skip autostart entries and set environment variables. -->

```toml
autostart = [
    "waybar",
    "mako",
    "swayidle -w timeout 600 'swaylock -f' before-sleep 'swaylock -f'",
]
```

`autostart` goes to the top of the config, before the first `[section]`. Saving the config doesn't
run the commands.

<!-- settings: autostart -->

At the top of the file, before any section:

### `autostart`

Default: `[]`

Commands that run when driftwm starts, each through `sh -c`. With systemd, a session started from the login screen or with `driftwm-session` also starts the programs in `/etc/xdg/autostart` and `~/.config/autostart`, except those with `Hidden=true`.

**Example:**

```toml
autostart = ["waybar", "swaync"]
```

<!-- /settings -->

To bring back the windows of the last session instead, with their places, see
[Restore after a restart](session.md).

## Programs that start by themselves

The entries in the two autostart folders come from the programs themselves. To skip one, copy
its `.desktop` file to `~/.config/autostart` and add this line:

```ini
Hidden=true
```

To skip all of them, for every user and every desktop on the computer:

```bash
sudo mkdir -p /etc/systemd/user-generators
sudo ln -s /dev/null /etc/systemd/user-generators/systemd-xdg-autostart-generator
systemctl --user daemon-reload
```

## Environment variables

Programs started by driftwm, from `autostart`, a key or the launcher, get the variables from
`[env]`.

<!-- settings: env -->

In `[env]`:

Environment variables for every program that driftwm starts. They win over the ones driftwm sets itself: `MOZ_ENABLE_WAYLAND`, `QT_QPA_PLATFORM`, `SDL_VIDEO_DRIVER`, `GDK_BACKEND` and `ELECTRON_OZONE_PLATFORM_HINT`.

**Example:**

```toml
QT_WAYLAND_DISABLE_WINDOWDECORATION = "1"
MOZ_ENABLE_WAYLAND = "1"
```

<!-- /settings -->
