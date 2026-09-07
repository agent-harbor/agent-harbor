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
# - computerUseRuntimes: Node, Electron, Appium 3, AT-SPI, RustDesk,
#   Wayland desktop/session/input tools, FFmpeg, wf-recorder, Tesseract

{ ... }:
{
  perSystem =
    {
      config,
      pkgs,
      ...
    }:
    let
      inherit (pkgs.stdenv.hostPlatform) isLinux;
      inherit (config.legacyPackages) wf-recorder-patched;

      atSpi2Core = pkgs.at-spi2-core;

      # Nixpkgs may be configured on NixOS to build at-spi2-core with
      # /run/current-system D-Bus launchers. That makes an otherwise
      # reproducible dev shell call the host dbus-daemon, which can be ABI-
      # incompatible with the Nix libraries in this shell. Rebuilding
      # at-spi2-core changes its generated typelibs enough to break GTK3
      # imports against the cached GTK package, so use the override only for
      # the libexec launchers and D-Bus service file.
      atSpi2CoreWithStoreDbus = pkgs.at-spi2-core.overrideAttrs (old: {
        mesonFlags =
          builtins.filter (
            flag: !(pkgs.lib.hasPrefix "-Ddbus_daemon=" flag) && !(pkgs.lib.hasPrefix "-Ddbus_broker=" flag)
          ) (old.mesonFlags or [ ])
          ++ [
            "-Ddbus_daemon=${pkgs.dbus}/bin/dbus-daemon"
            "-Ddbus_broker=${pkgs.dbus-broker}/bin/dbus-broker-launch"
          ];
      });

      seleniumWebdriverAtSpiPython = pkgs.python313.withPackages (
        ps: with ps; [
          flask
          lxml
          numpy
          pyatspi
          pygobject3
        ]
      );

      # Upstream wlrctl creates one virtual pointer per invocation. Separate
      # move + click processes therefore do not preserve device position in a
      # headless compositor, while swaymsg reports success without injecting
      # anything when the managed seat has no physical pointer. Keep the
      # protocol client pinned by nixpkgs and add atomic positioned actions for
      # Agent Harbor's isolated Sway sessions.
      wlrctlAh = pkgs.wlrctl.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ [ ../patches/wlrctl-ah-managed-pointer.patch ];
      });

      # Appium 3 — cross-platform desktop/mobile automation server.
      # The lockfile under nix/npm/appium keeps the runtime offline and
      # reproducible instead of asking npx to resolve packages at runtime.
      appium = pkgs.buildNpmPackage rec {
        pname = "appium";
        version = "3.3.0";

        src = ../npm/appium;
        npmDepsHash = "sha256-PKVsBoBk8l8/Nia0pwPWM2t8k7BS/u3cY6WqS+6YjSE=";

        dontNpmBuild = true;

        installPhase = ''
          runHook preInstall
          mkdir -p "$out/lib/appium" "$out/bin"
          cp -R node_modules package.json package-lock.json "$out/lib/appium/"
          ln -s "$out/lib/appium/node_modules/.bin/appium" "$out/bin/appium"
          runHook postInstall
        '';
      };

      # KDE's Linux AT-SPI WebDriver runtime. This exposes a WebDriver/Appium-
      # compatible endpoint backed by AT-SPI and helper binaries for input,
      # screenshot, app discovery, and recording.
      seleniumWebdriverAtSpi = pkgs.stdenv.mkDerivation rec {
        pname = "selenium-webdriver-at-spi";
        version = "unstable-2026-06-19";

        src = pkgs.fetchFromGitHub {
          owner = "KDE";
          repo = "selenium-webdriver-at-spi";
          rev = "6e64f164819284007a1aae9e0f9dc31da91d5f9d";
          hash = "sha256-kPEFm1r6OGDCGPfeB66fyBdxJ3k3Zhg4LQ5yJiPkqH4=";
        };

        # The driver retains the bus-qualified pyatspi object in
        # session.elements. Focus that exact object before its process-global
        # keyboard fallback instead of reconstructing an ambiguous object path.
        patches = [
          ../patches/selenium-webdriver-at-spi-exact-element-focus.patch
          ../patches/selenium-webdriver-at-spi-managed-window-geometry.patch
        ];

        nativeBuildInputs = [
          pkgs.cmake
          pkgs.kdePackages.extra-cmake-modules
          pkgs.makeWrapper
          pkgs.pkg-config
          pkgs.qt6.wrapQtAppsHook
          seleniumWebdriverAtSpiPython
        ];

        buildInputs = [
          pkgs.gobject-introspection
          pkgs.gtk3
          pkgs.kdePackages.kcoreaddons
          pkgs.kdePackages.kpipewire
          pkgs.kdePackages.kwayland
          pkgs.kdePackages.kwindowsystem
          pkgs.kdePackages.plasma-wayland-protocols
          pkgs.libxkbcommon
          pkgs.qt6.qtbase
          pkgs.qt6.qtwayland
          pkgs.wayland
        ];

        postPatch = ''
          substituteInPlace run.rb \
            --replace-fail "@atspi_paths ||= [" "@atspi_paths ||= ENV.fetch('PATH', %q{}).split(':') + ["
          substituteInPlace selenium-webdriver-at-spi.py \
            --replace-fail \
              '    # A bit of aggressive filtering to not introspect chromium and firefox and the likes when using the desktop root.' \
              '    # Agent Harbor keeps all AT-SPI toolkits visible; AH applies target/depth filtering.'
          substituteInPlace selenium-webdriver-at-spi.py \
            --replace-fail \
              '    if accessible.toolkitName != "Qt" and accessible.toolkitName != "at-spi-registry":' \
              '    if False and accessible.toolkitName != "Qt" and accessible.toolkitName != "at-spi-registry":'
          substituteInPlace selenium-webdriver-at-spi.py \
            --replace-fail \
              '    e.set("name", accessible.name)' \
              '    e.set("name", accessible.name or "")'
          substituteInPlace selenium-webdriver-at-spi.py \
            --replace-fail \
              '    e.set("description", accessible.description)' \
              '    e.set("description", accessible.description or "")'
        '';

        postInstall = ''
          rm -f "$out/share/selenium-webdriver-at-spi/requirements.txt"
        '';

        postFixup = ''
          wrapProgram "$out/bin/selenium-webdriver-at-spi-run" \
            --unset GTK_A11Y \
            --unset NO_AT_BRIDGE \
            --unset PYTHONHOME \
            --unset PYTHONPATH \
            --set PYTHONNOUSERSITE 1 \
            --prefix PATH : "$out/bin:${atSpi2CoreWithStoreDbus}/libexec:${
              pkgs.lib.makeBinPath [
                seleniumWebdriverAtSpiPython
                atSpi2Core
                pkgs.coreutils
                pkgs.dbus
                pkgs.pipewire
                pkgs.procps
                pkgs.ruby
                pkgs.systemd
                pkgs.wtype
                pkgs.wireplumber
              ]
            }" \
            --set XDG_DATA_DIRS "${atSpi2CoreWithStoreDbus}/share" \
            --set GI_TYPELIB_PATH "${
              pkgs.lib.makeSearchPath "lib/girepository-1.0" [
                atSpi2Core
                pkgs.gdk-pixbuf
                pkgs.gobject-introspection
                pkgs.graphene
                pkgs.gtk3
                pkgs.gtk4
                pkgs.harfbuzz
                pkgs.pango.out
              ]
            }"
        '';
      };
    in
    {
      legacyPackages = {
        inherit
          appium
          atSpi2Core
          atSpi2CoreWithStoreDbus
          seleniumWebdriverAtSpi
          wlrctlAh
          ;

        # Computer-use pinned runtimes
        # All version pins live here so the Nix flake is the single source of truth.
        computerUseRuntimes = pkgs.lib.unique (
          [
            pkgs.nodejs # Node.js runtime (pinned by nixpkgs)
            pkgs.electron # Electron shell (pinned by nixpkgs)
            appium # Appium 3 automation server (3.3.0, via npx)
            # Keep Darwin cache-friendly, but use ffmpeg-full on Linux so the
            # x11grab input device required by `ah desktop screenshot` is on the
            # first ffmpeg found in PATH.
            (if isLinux then pkgs.ffmpeg-full else pkgs.ffmpeg) # Video recording / streaming
          ]
          ++ pkgs.lib.optionals isLinux [
            pkgs.rustdesk # Remote desktop (pinned by nixpkgs; badPlatforms on darwin)
            pkgs.rustdesk-server # Self-hosted RustDesk relay (hbbs/hbbr) for remote-view
            pkgs.wayvnc # VNC server for wlroots/sway (Linux diagnostic-fallback remote-view)
            pkgs.novnc # Browser-based VNC client served for the wayvnc fallback
            pkgs.python3Packages.websockify # WebSocket proxy bridging noVNC to wayvnc
            pkgs.sway # Headless Wayland compositor for desktop sessions
            pkgs.cage # Fallback wlroots compositor for desktop sessions
            pkgs.wayland-utils # wayland-info for diagnostics
            pkgs.wtype # Wayland virtual keyboard input for managed sway sessions
            wlrctlAh # wlroots virtual pointer input for managed sway sessions
            pkgs.dbus # dbus-send for managed AT-SPI bus discovery during desktop launch
            atSpi2Core # AT-SPI2 accessibility bus (Linux)
            pkgs.at-spi2-atk # ATK bridge for AT-SPI2 (Linux)
            pkgs.grim # Wayland-native screenshots for ah desktop screenshot/ocr
            wf-recorder-patched # Wayland recording for ah desktop record*
            seleniumWebdriverAtSpi # KDE AT-SPI WebDriver runtime (Linux)
            pkgs.tesseract # OCR engine (Linux)
          ]
        );
      };
    };
}
