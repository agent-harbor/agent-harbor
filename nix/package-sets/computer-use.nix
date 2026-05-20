# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Computer-use runtime package set.
#
# This module pins all runtime dependencies needed by the Computer Use
# automation feature.  The Nix flake is the single source of truth for
# version pinning — downstream code reads versions from these packages
# rather than maintaining its own version constants.
#
# Package sets defined here:
# - computerUseRuntimes: Node, Electron, Appium 3, AT-SPI, RustDesk, FFmpeg, Tesseract

{ ... }:
{
  perSystem =
    {
      pkgs,
      ...
    }:
    let
      inherit (pkgs.stdenv.hostPlatform) isLinux;

      # Appium 3 — cross-platform desktop/mobile automation server.
      # Not available in nixpkgs.  We pin the npm version and use npx
      # to fetch and cache the package on first invocation, consistent
      # with the jscpd pattern in tools.nix.
      appium = pkgs.writeShellScriptBin "appium" ''
        exec ${pkgs.nodejs}/bin/npx --yes appium@3.3.0 "$@"
      '';
    in
    {
      legacyPackages = {
        # Computer-use pinned runtimes
        # All version pins live here so the Nix flake is the single source of truth.
        computerUseRuntimes = [
          pkgs.nodejs # Node.js runtime (pinned by nixpkgs)
          pkgs.electron # Electron shell (pinned by nixpkgs)
          appium # Appium 3 automation server (3.3.0, via npx)
          # Keep the default shell cache-friendly on Darwin. ffmpeg-full pulls
          # codec libraries that are not consistently substituted there.
          pkgs.ffmpeg # Video recording / streaming
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.rustdesk # Remote desktop (pinned by nixpkgs; badPlatforms on darwin)
          pkgs.at-spi2-core # AT-SPI2 accessibility bus (Linux)
          pkgs.at-spi2-atk # ATK bridge for AT-SPI2 (Linux)
          pkgs.tesseract # OCR engine (Linux)

          # KDE selenium-webdriver-at-spi — the Appium Linux driver
          # that bridges WebDriver to AT-SPI2.
          # Not yet packaged in nixpkgs (C++/Qt project from KDE).
          # Upstream: https://invent.kde.org/nicofee/selenium-webdriver-at-spi
          # TODO(M2.a1): Package or overlay selenium-webdriver-at-spi.
          #   For now the driver is installed via `appium driver install
          #   --source=npm appium-linux-driver` at runtime.
        ];
      };
    };
}
