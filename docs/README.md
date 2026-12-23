# Overview

<!-- description: What the driftwm documentation covers, from the first start to settings, window rules and scripts. -->

driftwm is a Wayland compositor. Windows lie on an endless canvas, and the screen is a
camera over it. Windows keep their own size and stay where they are put. When two come
close, they snap together into a group that can be moved, resized and viewed as one.

[A short video of driftwm in use](https://driftwm.dev/video/driftwm.webm)

> [!WARNING]
> This is experimental software, primarily built with AI.

## First steps

1. [Installation](install.md) of driftwm, a terminal and a launcher.
2. [Getting started](getting-started.md): starting it, moving around, finding the way back and quitting.
3. Settings: [input devices](input.md), [keys and gestures](bindings.md),
   a [background](background.md) and [a panel or a shell](desktop.md).

To try it without logging out, run `driftwm` in a terminal. It opens as a window on the
current desktop, and `Mod` is `Alt` there.

## Quick links

- What a key or a gesture does: [Default keys](keys.md)
- Another key for something: [Keys and gestures](bindings.md) and [Actions](actions.md)
- A setting, its default and its page: [All settings](config.md)
- How to place, pin or style one app: [Window rules](window-rules.md)
- How to control driftwm from a script: [IPC](ipc.md)

## Help

[Troubleshooting](troubleshooting.md) has the common problems and says where the log is.

Questions go to [Discussions](https://github.com/malbiruk/driftwm/discussions), bugs to
[Issues](https://github.com/malbiruk/driftwm/issues).

## All pages

**Start:**
[Install](install.md) ·
[NixOS](nixos.md) ·
[Getting started](getting-started.md) ·
[Troubleshooting](troubleshooting.md)

**Using driftwm:**
[Moving around](navigation.md) ·
[Home and bookmarks](bookmarks.md) ·
[Windows](windows.md) ·
[Snapping and groups](snapping.md) ·
[Suspend](suspend.md) ·
[Restore after a restart](session.md) ·
[Several monitors](several-monitors.md)

**Settings:**
[How the config works](config-file.md) ·
[Keys and gestures](bindings.md) ·
[Input devices](input.md) ·
[Monitors](monitors.md) ·
[Canvas and zoom](canvas.md) ·
[Look of windows](appearance.md) ·
[Background](background.md)

**Window rules:**
[How they work](window-rules.md) ·
[Placement and widgets](rules-placement.md) ·
[Look](rules-look.md) ·
[Keys and mouse](rules-input.md) ·
[Examples](rules-examples.md) ·
[Panels](layer-rules.md)

**Desktop:**
[Bars and shells](desktop.md) ·
[Screenshots and sharing](screenshots.md) ·
[Starting programs](autostart.md) ·
[X11 apps](x11.md)

**Reference:**
[Default keys](keys.md) ·
[Actions](actions.md) ·
[All settings](config.md) ·
[CLI](cli.md) ·
[IPC](ipc.md) ·
[IPC protocol](ipc-protocol.md) ·
[Writing shaders](shaders.md) ·
[Huge wallpapers](gigapixel-wallpapers.md)
