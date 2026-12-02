{
  description = "driftwm — a trackpad-first infinite canvas Wayland compositor";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
      pkgsFor = system: nixpkgs.legacyPackages.${system};
    in
    {
      packages = forAllSystems (system:
        let pkgs = pkgsFor system;
        in {
          default = pkgs.callPackage ./nix/package.nix { };
        });

      devShells = forAllSystems (system:
        let pkgs = pkgsFor system;
        in {
          default = pkgs.mkShell {
            inputsFrom = [ self.packages.${system}.default ];
            packages = [ pkgs.rustfmt ];

            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath self.packages.${system}.default.runtimeLibs;
          };
        });

      checks = forAllSystems (system:
        let pkgs = pkgsFor system;
        in {
          default = pkgs.callPackage ./nix/test.nix {
            driftwm-module = self.nixosModules.default;
          };
        });

      nixosModules.driftwm = { config, lib, pkgs, ... }: {
        imports = [ ./nix/nixos-module.nix ];
        # System nixpkgs, so driftwm shares glibc with the Mesa driver it loads.
        programs.driftwm.package = lib.mkDefault (pkgs.callPackage ./nix/package.nix { });
      };

      nixosModules.default = self.nixosModules.driftwm;

      homeModules.driftwm =
        {
          config,
          lib,
          pkgs,
          ...
        }:
        {
          imports = [ ./nix/home-module.nix ];
          # Home Manager's nixpkgs, not driftwm's pin; it must not lag the system's Mesa.
          wayland.windowManager.driftwm.package =
            lib.mkDefault (pkgs.callPackage ./nix/package.nix { });
        };

      homeModules.default = self.homeModules.driftwm;

      homeManagerModules = self.homeModules;
    };
}
