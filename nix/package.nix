{ lib
, rustPlatform
, pkg-config
, wayland
, wayland-protocols
, seatd
, libdisplay-info
  # libdisplay-info-sys caps the native library below 0.4; older channels that
  # ship 0.3 as `libdisplay-info` have no `_0_3` attr.
, libdisplay-info_0_3 ? libdisplay-info
, libinput
, libgbm
, libxkbcommon
, libdrm
, systemd
, libglvnd
, libx11
, libxcursor
, libxrandr
, libxi
, libxcb
, pixman
}:

let
  runtimeLibs = [
    wayland
    seatd # libseat
    libdisplay-info_0_3
    libinput
    libgbm
    libxkbcommon
    libdrm
    systemd # libudev
    libglvnd
    libx11
    libxcursor
    libxrandr
    libxi
    libxcb
    pixman
  ];
in
rustPlatform.buildRustPackage {
  pname = "driftwm";
  version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).package.version;

  src = lib.cleanSourceWith {
    src = ../.;
    filter = path: type:
      let baseName = builtins.baseNameOf path;
      in baseName != "target" && baseName != ".git" && baseName != ".direnv";
  };

  cargoLock = {
    lockFile = ../Cargo.lock;
    allowBuiltinFetchGit = true;
  };

  # Running the suite is CI's job — don't make every user's rebuild pay for it.
  doCheck = false;

  nativeBuildInputs = [ pkg-config ];
  buildInputs = [ wayland-protocols ] ++ runtimeLibs;

  # Make sure the binary can find shared libraries at runtime
  postFixup = ''
    patchelf --add-rpath "${lib.makeLibraryPath runtimeLibs}" $out/bin/driftwm
  '';

  postInstall = ''
    install -Dm755 resources/driftwm-session $out/bin/driftwm-session
    install -Dm644 resources/driftwm.desktop $out/share/wayland-sessions/driftwm.desktop
    install -Dm644 resources/driftwm-portals.conf $out/share/xdg-desktop-portal/driftwm-portals.conf
    install -Dm644 resources/driftwm.service $out/lib/systemd/user/driftwm.service
    install -Dm644 resources/driftwm-shutdown.target $out/lib/systemd/user/driftwm-shutdown.target
    install -Dm644 config.reference.toml $out/etc/driftwm/config.reference.toml
    for f in extras/wallpapers/*.glsl; do
      install -Dm644 "$f" "$out/share/driftwm/wallpapers/$(basename "$f")"
    done

    substituteInPlace $out/share/wayland-sessions/driftwm.desktop --replace-fail "Exec=driftwm-session" "Exec=$out/bin/driftwm-session"

    substituteInPlace $out/lib/systemd/user/driftwm.service --replace-fail "ExecStart=driftwm" "ExecStart=$out/bin/driftwm"
  '';

  passthru = {
    providedSessions = [ "driftwm" ];
    inherit runtimeLibs;
  };

  meta = with lib; {
    description = "A trackpad-first infinite canvas Wayland compositor";
    license = licenses.gpl3Plus;
    platforms = [ "x86_64-linux" "aarch64-linux" ];
    mainProgram = "driftwm";
  };
}
