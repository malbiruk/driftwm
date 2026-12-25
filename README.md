<h1 align="center"><img alt="driftwm" src="website/logo.svg" width="500"></h1>
<p align="center">A trackpad-first infinite canvas Wayland compositor.</p>
<p align="center">
    <a href="https://github.com/malbiruk/driftwm/blob/main/LICENSE"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue"></a>
    <a href="https://github.com/malbiruk/driftwm/releases"><img alt="GitHub Release" src="https://img.shields.io/github/v/release/malbiruk/driftwm?logo=github"></a>
    <a href="https://repology.org/project/driftwm/versions"><img alt="Packaging status" src="https://img.shields.io/repology/repositories/driftwm"></a>
</p>
<p align="center"><sub>Primary repository: <a href="https://github.com/malbiruk/driftwm">GitHub</a> · Mirrors: <a href="https://radicle.network/nodes/oak.radicle.garden/rad%3Az3thbkTvNKX7KHVperByrPk3tcKBz">Radicle</a>, <a href="https://codeberg.org/malbiruk/driftwm">Codeberg</a></sub></p>

https://github.com/user-attachments/assets/6063bcb1-1ba6-4092-b2fd-bcb3f59ad9da

Traditional window managers fit windows to the screen. Stacking ones pile them on top of each other. Tiling ones squeeze them in and spread the rest over workspaces.

`driftwm` does neither: windows lie on an endless canvas, and the screen is a camera over it. Windows keep their own size and stay where you put them. When two come close, they snap together into a group that can be moved, resized and viewed as one.

It is built around trackpad gestures, but every gesture also has a mouse or keyboard version, and touchscreens have their own. So it works the same on a laptop and at a desk.

Built on [smithay](https://github.com/Smithay/smithay), inspired by
[vxwm](https://codeberg.org/wh1tepearl/vxwm), with implementation details from
[niri](https://github.com/niri-wm/niri) and
[cosmic-comp](https://github.com/pop-os/cosmic-comp).

> [!WARNING]
> This is experimental software, primarily built with AI.

## Install

| Distro         | How                                                                                                    |
| -------------- | ------------------------------------------------------------------------------------------------------ |
| Arch Linux     | `yay -S driftwm`                                                                                       |
| NixOS          | `programs.driftwm.enable = true;` with the [module from the flake](docs/nixos.md)                        |
| Fedora         | `dnf install driftwm` from the [Terra repository](docs/install.md#fedora)                              |
| openSUSE       | `zypper install driftwm` from the [driftwm repository](docs/install.md#opensuse)                       |
| Ubuntu         | `apt install driftwm` from the [PPA](docs/install.md#ubuntu)                                           |
| Debian         | `apt install driftwm` from the [driftwm repository](docs/install.md#debian)                            |
| Other distros  | [build from source](docs/install.md#other-distros)                                                     |

driftwm also needs a terminal and a launcher, for example `foot` and `fuzzel`.
[Install](docs/install.md) has the commands for each distro and the other programs that
the default keys use.

## Quick start

Choose **driftwm** in the session menu of the login screen. Without a login screen, run
`driftwm-session` in a text console. To have a quick look first, run `driftwm` in a
terminal: it opens in a window, without the trackpad gestures.

`Mod` is the Super key, or `Alt` in that window.

| Action                                       | Trackpad                              | Mouse                       | Keyboard                 |
| -------------------------------------------- | ------------------------------------- | --------------------------- | ------------------------ |
| Open a terminal                              |                                       |                             | `Mod+Return`             |
| Open the launcher                            |                                       |                             | `Mod+D`                  |
| Move the view                                | swipe with 3 fingers                  | drag the empty canvas       | `Mod+Ctrl+Shift` + arrow |
| Zoom                                         | pinch with 3 fingers                  | wheel over the empty canvas | `Mod+-`, `Mod+=`         |
| Go to the next window                        | swipe with 4 fingers                  | `Mod+Ctrl` + drag           | `Mod` + arrow            |
| See all windows                              | pinch in with 4 fingers               |                             | `Mod+W`                  |
| Go home (the middle of the canvas), and back | pinch out with 4 fingers              |                             | `Mod+A`                  |
| Move a window                                | tap with 3 fingers, then swipe with 3 | `Alt` + drag                | `Mod+Shift` + arrow      |
| Maximize, restore                            |                                       | `Alt` + middle click        | `Mod+M`                  |
| Close a window                               |                                       |                             | `Mod+Q`                  |
| Quit driftwm                                 |                                       |                             | `Mod+Ctrl+Shift+Q`       |

[Getting started](docs/getting-started.md) goes through this step by step. It also covers the
keyboard layout and the screen scale.

## Features

- **[Groups](docs/snapping.md#using-a-group):** snapped windows can be moved, resized and maximized together.
- **[Navigation](docs/navigation.md):** jump to the next window, to a [bookmark](docs/bookmarks.md#bookmarks), or [home](docs/bookmarks.md#home).
- **[Edge panning](docs/navigation.md#edge-panning):** drag a window to the edge of the screen and the view moves along.
- **[Backgrounds](docs/background.md):** shaders, images and gigapixel maps that move with the canvas.
- **[Window rules](docs/window-rules.md):** place, size and style an app, pin it to the canvas or to the screen.
- **[Suspend and restore](docs/suspend.md):** close an app, keep its place, and start it there again, also after a restart.
- **[Several monitors](docs/several-monitors.md):** each one is its own camera on the same canvas.
- **[Bars and shells](docs/desktop.md):** panels, docks and complete shells that use layer-shell.
- **Compatibility:** X11 apps, screen sharing and screen lockers work.
- **[IPC](docs/ipc.md):** scripts can run any action, read and change windows and the view, follow changes, and take a screenshot of any part of the canvas.

## Documentation

Read it at [docs.driftwm.dev](https://docs.driftwm.dev/), or as Markdown files in [`docs/`](docs/).

A ready setup to start from, with a config, scripts and wallpapers, is in [`extras/`](extras/).

## Community

- [driftwm-desktop](https://github.com/C10udburst/driftwm-desktop): the files in `~/Desktop` as draggable icons on the canvas
- [Driftmap](https://github.com/rywby-dot/driftwm-minimap): an interactive minimap over the screen
- [driftwm-settings](https://github.com/wwmaxik/driftwm-settings): a graphical config editor
- [DriftGlide](https://github.com/wwmaxik/driftglide): a gesture bar, and Circle to Search with Gemini
- [driftwm-noctalia](https://github.com/youssefvdel/driftwm-noctalia): the Noctalia shell, adapted for driftwm
- [Just Enough Shell](https://github.com/ORFLEM/just_enough_shell): a small Quickshell desktop shell made for driftwm
- [mzb](https://github.com/MRAOFeb/menyazaebalibari): a side panel with a live minimap and keyboard navigation by direction or letter
- [Gallery](https://github.com/malbiruk/driftwm/discussions/143): shaders and setups from the community. Share yours

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

Open an issue before you start on anything bigger than a small change. Keep each pull request small and about one thing.

## Merch

To support the project, or if you just want the shirt:

<p align="left"><img src="assets/tshirt.webp" width="400"></p>

40 USD

Ships worldwide from Tbilisi.

Order via [Telegram](https://t.me/fiyefiyefiye), [Instagram](https://instagram.com/flwrs_in_ur_eyes), or email [2601074@gmail.com](mailto:2601074@gmail.com).

Revenue goes to me as driftwm's primary maintainer.

## License

GPL-3.0-or-later
