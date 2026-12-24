# Install

<!-- description: Install driftwm on Arch Linux, NixOS, Fedora, openSUSE, Ubuntu or Debian, or build it from source. -->

driftwm draws the windows and takes the input. The terminal, the app launcher, the lock
screen and the panel are separate programs. So there are two steps: install driftwm, then the
[programs for the default keys](#programs-for-the-default-keys).

| Distro           | How                                              |
| ---------------- | ------------------------------------------------ |
| Arch Linux       | [one command, from the AUR](#arch-linux)         |
| NixOS            | [a module, from the flake](nixos.md)               |
| Fedora           | [from the Terra repository](#fedora)             |
| openSUSE         | [from the driftwm repository](#opensuse)         |
| Ubuntu           | [from the PPA](#ubuntu)                          |
| Debian           | [from the driftwm repository](#debian)           |
| Any other distro | [build from source](#other-distros)              |

## Arch Linux

```bash
yay -S driftwm
```

The package `driftwm-git` builds the latest commit instead of the latest release.

To build from source, install the dependencies, then
[build and install](#building-and-installing):

```bash
sudo pacman -S --needed git base-devel rust libdisplay-info libinput seatd mesa libxkbcommon
```

## NixOS and Home Manager

See [NixOS and Home Manager](nixos.md).

## Fedora

driftwm is in [Terra](https://terrapkg.com), a package repository for Fedora. The Terra project
makes the package, not driftwm. Add Terra once, then install driftwm:

```bash
sudo dnf install --nogpgcheck --repofrompath 'terra,https://repos.fyralabs.com/terra$releasever' terra-release terra-gpg-keys
sudo dnf install driftwm
```

`--nogpgcheck` is only for the package that holds Terra's key. After that, dnf checks every
package from Terra against that key. A new release of driftwm is usually in Terra on the same
day, and comes with the other system updates. dnf then prints a warning twice, which
[does no harm](troubleshooting.md#dnf-prints-failed-to-enqueue-some-jobs).

The package installs only driftwm, so install the
[programs for the default keys](#programs-for-the-default-keys) too.

On Silverblue, Kinoite and the other atomic editions, add Terra as
[Terra's instructions](https://docs.terrapkg.com/usage/installing) say, then run
`rpm-ostree install driftwm` and restart. Bazzite and Aurora have Terra already, turned off.

To build from source instead, install the dependencies, then [build and install](#building-and-installing):

```bash
sudo dnf install git make gcc cargo libseat-devel libdisplay-info-devel libinput-devel mesa-libgbm-devel libxkbcommon-devel wayland-devel
```

Fedora's Rust is new enough.

## openSUSE

For Tumbleweed and Leap 16.1, on a 64-bit Intel, AMD or ARM processor. Add the repository once,
then install driftwm:

```bash
sudo zypper addrepo --refresh https://download.opensuse.org/repositories/home:/malbiruk:/driftwm/openSUSE_Tumbleweed/home:malbiruk:driftwm.repo
sudo zypper install driftwm
```

On Leap, write `16.1` in place of `openSUSE_Tumbleweed`.

zypper asks whether to trust the key of the repository. The answer `a` trusts it for good.

This also installs the [programs for the default keys](#programs-for-the-default-keys) and
`xwayland-satellite` for X11 apps. For driftwm alone, add `--no-recommends`. New releases come
with the other system updates.

On Leap, use the package and not a build from source: a bug in Leap's GTK makes GTK 4 apps crash
on start in driftwm, and the package works around it.

## Ubuntu

For Ubuntu 24.04, 26.04 and 26.10 on a 64-bit Intel, AMD or ARM processor:

```bash
sudo add-apt-repository ppa:driftwm/driftwm
sudo apt install driftwm
```

This also installs the [programs for the default keys](#programs-for-the-default-keys) and
`xwayland-satellite` for X11 apps. For driftwm alone, add `--no-install-recommends`. New releases
come with the other system updates.

On another processor, or for the latest commit, [build from source](#building-on-debian-and-ubuntu).

## Debian

For Debian 13, testing and unstable, on a 64-bit Intel, AMD or ARM processor. Add the repository
once, then install driftwm:

```bash
sudo wget -O /etc/apt/keyrings/driftwm.asc https://download.opensuse.org/repositories/home:/malbiruk:/driftwm/Debian_13/Release.key
sudo tee /etc/apt/sources.list.d/driftwm.sources << EOF
Types: deb
URIs: https://download.opensuse.org/repositories/home:/malbiruk:/driftwm/Debian_13/
Suites: ./
Signed-By: /etc/apt/keyrings/driftwm.asc
EOF
sudo apt update
sudo apt install driftwm
```

On Debian testing, write `Debian_Testing` in place of `Debian_13`, and on unstable
`Debian_Unstable`.

This also installs the [programs for the default keys](#programs-for-the-default-keys) and
`xwayland-satellite` for X11 apps. For driftwm alone, add `--no-install-recommends`. New releases
come with the other system updates.

On Debian 13, use the package and not a build from source: a bug in Debian 13's GTK makes GTK 4
apps crash on start in driftwm, and the package works around it.

## Building on Debian and Ubuntu

For Ubuntu 24.04, Debian 13, and newer:

```bash
sudo apt install git make gcc pkg-config curl libseat-dev libdisplay-info-dev libinput-dev libudev-dev libgbm-dev libxkbcommon-dev libwayland-dev
```

driftwm needs Rust 1.88 or newer:

- **Ubuntu 26.04 and newer:** `sudo apt install cargo`
- **Ubuntu 24.04:** its `cargo` is too old, so install version 1.91 beside it.

  ```bash
  sudo apt install cargo-1.91 rustc-1.91
  export PATH=/usr/lib/rust-1.91/bin:$PATH
  ```

- **Debian 13:** use [rustup](https://rustup.rs/).

  ```bash
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
  . "$HOME/.cargo/env"
  ```

Then [build and install](#building-and-installing).

## Other distros

The build needs Rust 1.88 or newer, a C compiler, `pkg-config`, `make`, `git`, and the
development files of libseat, libdisplay-info (0.1 to 0.4), libinput, libudev,
libgbm (Mesa), libxkbcommon and libwayland. Then
[build and install](#building-and-installing).

## Building and installing

```bash
git clone https://github.com/malbiruk/driftwm.git
cd driftwm
make build
sudo make install
```

This builds the latest commit. For the latest
[release](https://github.com/malbiruk/driftwm/releases) instead, run this before
`make build`:

```bash
git checkout $(git describe --tags --abbrev=0)
```

`make install` puts driftwm under `/usr/local`, adds it to the session menu of the login
screen, and puts the reference config at `/etc/driftwm/config.reference.toml`. If the entry
is missing from the menu, see
[Troubleshooting](troubleshooting.md#driftwm-isnt-in-the-session-menu).

The build takes a few minutes.

To update, run this in the same folder:

```bash
git checkout main
git pull
git checkout $(git describe --tags --abbrev=0)   # only for the latest release
make build
sudo make install
```

To uninstall, run `sudo make uninstall`, with `PREFIX=/usr` if it was installed with it.
Installing and uninstalling leave `~/.config/driftwm` alone.

## Programs for the default keys

driftwm's default keys start these programs. Without a terminal and a launcher nothing can be
opened, so install at least the first two in each command below.

| Program                                | Use                                       |
| -------------------------------------- | ------------------------------------------------------------- |
| `foot`, or another terminal            | `Mod+Return` opens it                                         |
| `fuzzel`, or another launcher          | `Mod+D` opens it                                              |
| `swaylock`                             | `Mod+L` locks the screen                                      |
| `xwayland-satellite` (0.7 or newer)    | runs X11 apps                                                 |
| `grim`, `slurp`, `wl-clipboard`        | `Print` copies the screen, `Shift+Print` a region, `Ctrl+Print` the focused window |
| `brightnessctl`, `playerctl`           | brightness and media keys                                     |
| `wpctl`, part of WirePlumber           | volume keys; most distros have it already                     |
| `xdg-desktop-portal-wlr` and `-gtk`    | [screen sharing](screenshots.md#screen-sharing-and-recording), file dialogs |
| Adwaita fonts                          | the font of driftwm's own title bars; without them it takes another |

```bash
# Arch Linux
sudo pacman -S foot fuzzel swaylock xwayland-satellite grim slurp wl-clipboard brightnessctl playerctl xdg-desktop-portal-wlr xdg-desktop-portal-gtk adwaita-fonts

# Fedora
sudo dnf install foot fuzzel swaylock xwayland-satellite grim slurp wl-clipboard brightnessctl playerctl xdg-desktop-portal-wlr xdg-desktop-portal-gtk adwaita-sans-fonts

# Debian, Ubuntu
sudo apt install foot fuzzel swaylock grim slurp wl-clipboard brightnessctl playerctl xdg-desktop-portal-wlr xdg-desktop-portal-gtk
```

On Ubuntu and Debian, driftwm's package installs `xwayland-satellite` too. After a build from
source there, X11 apps need it built:

```bash
sudo apt install gcc pkg-config libxcb-cursor-dev libclang-dev xwayland
cargo install --locked --git https://github.com/Supreeeme/xwayland-satellite
sudo install ~/.cargo/bin/xwayland-satellite /usr/local/bin/
```

driftwm looks for a terminal in this order: `$TERMINAL`, foot, alacritty, ptyxis,
kitty, wezterm, gnome-terminal, konsole. For a launcher: `$LAUNCHER`, fuzzel,
wofi, rofi, bemenu-run, wmenu-run, tofi-drun, mew-run. To use another one, [change the key](bindings.md).

A panel, notifications and the rest are on [Bars and shells](desktop.md), for later.

Next: [Getting started](getting-started.md). driftwm also runs in a window, to try it before
logging out.

## Offline build

Every release has a `driftwm-<version>-vendor.tar.xz` with all Rust dependencies,
for a build without network access. From the
[releases page](https://github.com/malbiruk/driftwm/releases) download that file,
its `.sha256`, and "Source code (tar.gz)" into one directory, then run there:

```bash
sha256sum -c driftwm-<version>-vendor.tar.xz.sha256 &&
  tar xf driftwm-<version>.tar.gz &&
  tar xf driftwm-<version>-vendor.tar.xz -C driftwm-<version> &&
  cd driftwm-<version> &&
  cargo build --offline --locked --release &&
  sudo make install
```

Rust and the system libraries still come from the distro.

> [!IMPORTANT]
> The vendor tarball has no top-level directory: it unpacks `vendor/` and
> `.cargo/` into whatever directory it is extracted in, hence the `-C`. Don't
> remove anything from `vendor/`: cargo checks it against `Cargo.lock`, so a missing crate or file
> breaks `--offline`.
