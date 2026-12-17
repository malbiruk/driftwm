{ config
, lib
, pkgs
, driftwm-module
, ...
}:

pkgs.testers.runNixOSTest {
  name = "driftwm-test";

  nodes.machine = { config, pkgs, ... }: {
    imports = [ driftwm-module ];

    programs.driftwm.enable = true;

    # Set up a test user
    users.users.alice = {
      isNormalUser = true;
      uid = 1000;
      extraGroups = [ "wheel" "video" "input" ];
      initialPassword = "alice";
    };

    # Autologin on tty1
    services.getty.autologinUser = "alice";

    # Ensure seatd is running for libseat/udev backend
    services.seatd.enable = true;

    # Need virtual GPU support in QEMU
    virtualisation.qemu.options = [ "-vga none -device virtio-gpu-pci" ];
  };

  testScript = ''
    start_all()
    # Wait for the system to boot to multi-user target
    machine.wait_for_unit("multi-user.target")

    # Verify that the driftwm binary is present and runnable
    print(machine.succeed("driftwm --version"))

    # Verify that the portals driftwm-portals.conf names are installed, beside
    # the one gnome-keyring's module adds to the same list.
    for portal in ["gtk", "wlr", "gnome-keyring"]:
        machine.succeed(f"test -e /run/current-system/sw/share/xdg-desktop-portal/portals/{portal}.portal")

    # Verify that the package's systemd user units are installed; only the
    # package ships driftwm-shutdown.target, the module itself adds a drop-in
    # driftwm.service. Retried because the autologin user manager starts late,
    # and `su -` doesn't set up the environment the user bus needs.
    machine.wait_until_succeeds("su - alice -c 'XDG_RUNTIME_DIR=/run/user/1000 systemctl --user list-unit-files | grep driftwm-shutdown.target'")
  '';
}
