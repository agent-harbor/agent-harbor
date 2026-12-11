# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# FHS environment for Chromium/Electron's prebuilt host tools (clang, gn, siso,
# node), which expect /lib64/ld-linux-x86-64.so.2 and a glibc userland; NixOS has
# neither. The target libraries come from Chromium's own Debian sysroot.
with import (builtins.getFlake "nixpkgs") { };
buildFHSEnv {
  name = "ahe-electron-fhs";
  targetPkgs =
    p: with p; [
      gcc
      gnumake
      python3
      git
      curl
      gnutar
      xz
      bzip2
      zstd
      unzip
      zip
      zlib
      glibc
      stdenv.cc.cc.lib
      pkg-config
      perl
      gperf
      bison
      flex
      which
      file
      nodejs_22
      yarn
      coreutils
      findutils
      gnused
      gnugrep
      gawk
      diffutils
      patch
      procps
      time
      openssl
      cacert
      glib
      nss
      nspr
      dbus
      atk
      at-spi2-atk
      at-spi2-core
      gtk3
      alsa-lib
      cups
      libdrm
      mesa
      libgbm
      libxkbcommon
      pango
      cairo
      expat
      xorg.libX11
      xorg.libXcomposite
      xorg.libXdamage
      xorg.libXext
      xorg.libXfixes
      xorg.libXrandr
      xorg.libxcb
      xorg.libxshmfence
      libxcrypt-legacy
      ncurses
    ];
  extraOutputsToInstall = [ "dev" ];
  runScript = "bash";
}
