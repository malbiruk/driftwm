# NixOS and Home Manager

<!-- description: Set up driftwm on NixOS with the flake, the NixOS module or the Home Manager module. -->

driftwm's `flake.nix` has a NixOS module, a Home Manager module and a package, for
`x86_64-linux` and `aarch64-linux`. On NixOS, use one of the modules: they build driftwm
against the nixpkgs of the system, not the one driftwm pins, so it can load the system's Mesa
driver.

## NixOS module

With flakes:

```nix
# flake.nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    driftwm = {
      url = "github:malbiruk/driftwm";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { nixpkgs, driftwm, ... }: {
    nixosConfigurations.myHost = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        driftwm.nixosModules.default
        ./configuration.nix
      ];
    };
  };
}
```

Then enable it:

```nix
# configuration.nix
{
  programs.driftwm.enable = true;
}
```

Without flakes, import the flake's output directly (this needs the `flakes`
experimental feature):

```nix
let
  driftwm-flake = builtins.getFlake "github:malbiruk/driftwm";
in
{
  imports = [ driftwm-flake.nixosModules.default ];
  programs.driftwm.enable = true;
}
```

Both forms follow `main`. For a release, put its tag at the end of the address:
`github:malbiruk/driftwm/<tag>`. More in [Updating and rolling back](#updating-and-rolling-back).

The module adds driftwm to the session menu of the login screen. It also turns on XWayland
through `xwayland-satellite`, the portals for screen sharing and file dialogs, gnome-keyring,
polkit, and the PAM entry that `swaylock` needs. A terminal, a launcher and `swaylock` itself
aren't included:

```nix
{ pkgs, ... }:
{
  environment.systemPackages = with pkgs; [
    foot fuzzel swaylock grim slurp wl-clipboard brightnessctl playerctl
  ];
}
```

Set `programs.xwayland.enable = false;` to leave XWayland out.

`programs.driftwm.package` selects the package. By default it is built from source
against the nixpkgs of the system (NixOS 26.05 or newer), so it shares glibc with the
Mesa driver and is built again when that nixpkgs changes. If `hardware.graphics.package`
comes from another nixpkgs, build driftwm from that one too, in a module where both
that nixpkgs (`pkgs-unstable` here) and the `driftwm` input are in scope:

```nix
programs.driftwm.package = pkgs-unstable.callPackage "${driftwm}/nix/package.nix" { };
```

`driftwm.packages.<system>.default` uses driftwm's own `flake.lock`, unless the `driftwm`
input follows `nixpkgs` as above.

## Home Manager module

With flakes:

```nix
# flake.nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    driftwm = {
      url = "github:malbiruk/driftwm";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { nixpkgs, home-manager, driftwm, ... }: {
    homeConfigurations.myUser = home-manager.lib.homeManagerConfiguration {
      pkgs = nixpkgs.legacyPackages.x86_64-linux;
      modules = [
        driftwm.homeModules.default
        ./home.nix
      ];
    };
  };
}
```

Then enable it in the Home Manager configuration. `settings` becomes
`~/.config/driftwm/config.toml`:

```nix
# home.nix
{
  wayland.windowManager.driftwm = {
    enable = true;
    settings = {
      input.keyboard.layout = "us";
      outputs = [ { name = "eDP-1"; scale = 1.5; } ];
    };
  };
}
```

Without flakes, import the flake's output directly:

```nix
let
  driftwm-flake = builtins.getFlake "github:malbiruk/driftwm";
in
{
  imports = [ driftwm-flake.homeModules.default ];
  wayland.windowManager.driftwm.enable = true;
}
```

The module can't add driftwm to the session menu of the login screen. Start it with
`driftwm-session` from a text console, or on NixOS enable the NixOS module too.

`wayland.windowManager.driftwm.package` selects the package. By default it is built
from source against the nixpkgs of Home Manager (26.05 or newer). With standalone Home
Manager on NixOS, keep that nixpkgs at or ahead of the system's, whose Mesa driver
driftwm loads. On other distros, set `targets.genericLinux.enable = true;` and run
the `sudo` command Home Manager prints, so the Mesa driver comes from that nixpkgs
too.

XWayland through `xwayland-satellite` is on by default. Set
`wayland.windowManager.driftwm.settings.xwayland.enabled = false;` to turn it off,
and `wayland.windowManager.driftwm.xwaylandSatellitePackage = null;` to skip
installing the package.

## Updating and rolling back

The flake follows `main`. There is no release branch: `main` is kept stable enough to use, and
each [release](https://github.com/malbiruk/driftwm/releases) is a tag on it. To stay on a
release, put its tag at the end of the address. A commit works the same way:

```nix
url = "github:malbiruk/driftwm/<tag>";
```

With flakes, `flake.lock` holds the commit. To update, in the folder of the `flake.nix`:

```bash
nix flake update driftwm
sudo nixos-rebuild switch --flake .#myHost      # or: home-manager switch --flake .#myUser
```

To go back, put the old `flake.lock` back, from git for example, and rebuild.

Without flakes, a rebuild takes the newest commit of `main`, unless the address has a tag.

## Building and developing with the flake

```bash
nix build      # build the package
nix develop    # a shell with the native dependencies, cargo, rustc and rustfmt
```

`nix build`, `nix run` and `nix develop` use the nixpkgs pinned in driftwm's
`flake.lock`. A build from an older nixpkgs than the one of the system can fail to load
the system's Mesa driver (`version 'GLIBC_2.xx' not found`). Add
`--override-input nixpkgs nixpkgs` to these commands to build from the `nixpkgs` in the
flake registry, which on a flake-based system is the system's own.
