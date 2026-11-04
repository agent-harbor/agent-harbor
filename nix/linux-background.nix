# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Linux Tier 1 keeps its GTK tray and Slint renderer in both native Nix and
# portable GUI packages. The renderer's upstream archive is a fixed input;
# Cargo must not download Skia from inside the sandbox.
{
  pkgs,
  lib,
  binaryBase,
}:
let
  target = pkgs.stdenv.hostPlatform.rust.rustcTarget;
  skiaHashes = {
    x86_64-linux = "81529709edeff5b09663c2d7f93e88137dacd200e0bbad73ef4fe58e27479c5c";
    aarch64-linux = "7e0725dd090bf71577c48b275b22ce72496f2536d29412e189b4ec81362dad0f";
  };
  skiaBinaries = pkgs.fetchurl {
    url = "https://github.com/rust-skia/skia-binaries/releases/download/0.87.0/skia-binaries-e551f334ad5cbdf43abf-${target}-gl-pdf-textlayout-vulkan.tar.gz";
    sha256 = skiaHashes.${pkgs.stdenv.hostPlatform.system};
  };
  # Winit/Skia load these through dlopen, so they are not all discoverable from
  # DT_NEEDED. Native and portable packaging share the same explicit roots.
  runtimeLibraries = with pkgs; [
    libappindicator-gtk3
    libxkbcommon
    wayland
    libx11
    libxcursor
    libxi
    libxrandr
    libglvnd
    vulkan-loader
  ];
  binary = binaryBase.overrideAttrs (old: {
    pname = "agent-harbor-background";
    cargoBuildFlags = [
      "--package"
      "ah-background"
      "--bin"
      "ah-background"
    ];
    nativeBuildInputs = old.nativeBuildInputs ++ [ pkgs.python3 ];
    buildInputs = old.buildInputs ++ [
      pkgs.gtk3
      pkgs.libappindicator-gtk3
      pkgs.fontconfig
      pkgs.freetype
    ];
    env = old.env // {
      SKIA_BINARIES_URL = "file://${skiaBinaries}";
    };
    doInstallCheck = true;
    installCheckPhase = ''
      runHook preInstallCheck
      python3 ${../tests/verify_background_tray_gallery.py} "$out/bin/ah-background"
      runHook postInstallCheck
    '';
    meta = old.meta // {
      description = "Agent Harbor Background Process (tray and launcher)";
      mainProgram = "ah-background";
      license = lib.licenses.agpl3Only;
      platforms = lib.platforms.linux;
    };
  });
  mkNative =
    backgroundBinary:
    pkgs.symlinkJoin {
      name = backgroundBinary.name;
      paths = [ backgroundBinary ];
      nativeBuildInputs = [
        pkgs.makeWrapper
        pkgs.python3
      ];
      postBuild = ''
        rm "$out/bin/ah-background"
        makeWrapper ${backgroundBinary}/bin/ah-background "$out/bin/.ah-background-env" \
          --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath runtimeLibraries}
        cat > "$out/bin/ah-background" <<EOF
        #!${pkgs.runtimeShell}
        # current_exe() resolves past a Nix wrapper. Login must re-enter it so
        # the renderer's dlopen libraries are available after a fresh login.
        if [ "\$#" -eq 1 ] && [ "\$1" = install ]; then
          set -- install --binary "$out/bin/ah-background"
        fi
        exec "$out/bin/.ah-background-env" "\$@"
        EOF
        chmod +x "$out/bin/ah-background"
        python3 ${../tests/verify_background_tray_gallery.py} "$out/bin/ah-background"
      '';
      passthru = { inherit backgroundBinary; };
      meta = backgroundBinary.meta;
    };
  mkPortable =
    backgroundBinary:
    pkgs.runCommand "agent-harbor-background-portable"
      {
        nativeBuildInputs = [
          pkgs.python3
          pkgs.patchelf
        ];
        # Keep the /bin/sh launcher and relative ELF paths; standard Nix fixup
        # would replace them with the build host's store paths again.
        dontFixup = true;
        meta = backgroundBinary.meta;
      }
      ''
        python3 ${../scripts/bundle-linux-background.py} \
          --binary ${backgroundBinary}/bin/ah-background --output "$out" \
          --font ${pkgs.dejavu_fonts}/share/fonts/truetype/DejaVuSans.ttf \
          --xkb-root ${pkgs.xkeyboard-config}/share/X11/xkb \
          ${lib.concatMapStringsSep " " (dep: "--library-dir ${lib.getLib dep}/lib") runtimeLibraries}
        python3 ${../scripts/linux-background-package.py} verify --package "$out" \
          --arch ${if pkgs.stdenv.hostPlatform.isAarch64 then "arm64" else "x64"}
        python3 ${../tests/verify_background_tray_gallery.py} "$out/bin/ah-background"
      '';
in
{
  inherit
    binary
    mkNative
    mkPortable
    runtimeLibraries
    ;
  native = mkNative binary;
  portable = mkPortable binary;
}
