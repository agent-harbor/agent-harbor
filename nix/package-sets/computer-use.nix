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

      # Version of the macOS Mac2 (XCTest/WebDriverAgentMac) Appium driver
      # vendored by nix/npm/appium.  Declared here so the flake stays the single
      # source of truth for the version; the build below asserts that the
      # lockfile actually resolved to it, so the two cannot drift silently.
      appiumMac2DriverVersion = "4.3.5";

      # Appium 3 — cross-platform desktop/mobile automation server.
      # The lockfile under nix/npm/appium keeps the runtime offline and
      # reproducible instead of asking npx to resolve packages at runtime.
      #
      # Appium drivers are normally added at run time with
      # `appium driver install <name>`, which downloads from npm on first use
      # and pins nothing.  That is incompatible with a hermetic runtime, so the
      # macOS Mac2 driver is vendored as an ordinary dependency of the same
      # lockfile and registered into Appium's extension manifest during the
      # build.  The built package therefore already contains the driver, and no
      # invocation ever performs a network install.
      appium = pkgs.buildNpmPackage {
        pname = "appium";
        version = "3.3.0";

        src = ../npm/appium;
        npmDepsHash = "sha256-OZVhlLQBGNmLsO9Fp95uxvhlypppZj8+ZSLEgCvhamw=";

        dontNpmBuild = true;

        installPhase = ''
          runHook preInstall
          mkdir -p "$out/lib/appium" "$out/bin"
          cp -R node_modules package.json package-lock.json "$out/lib/appium/"

          mac2Root="$out/lib/appium/node_modules/appium-mac2-driver"
          if [ ! -d "$mac2Root" ]; then
            echo "appium-mac2-driver is missing from the vendored lockfile" >&2
            exit 1
          fi
          mac2Version=$(
            ${pkgs.nodejs}/bin/node -e \
              'process.stdout.write(require(process.argv[1] + "/package.json").version)' \
              "$mac2Root"
          )
          if [ "$mac2Version" != "${appiumMac2DriverVersion}" ]; then
            echo "appium-mac2-driver version drift: the lockfile resolved" \
                 "$mac2Version but nix pins ${appiumMac2DriverVersion}" >&2
            exit 1
          fi

          # SEC-828: the Mac2 driver builds WebDriverAgentMac from these
          # sources at session start, so the server's request handling is
          # patched here: it sends no CORS headers and answers 403 to any
          # request carrying an Origin header, a cross-site/same-site
          # Sec-Fetch-Site header, or a Host other than 127.0.0.1:<port> /
          # localhost:<port>.  The patch is written against
          # appium-mac2-driver ${appiumMac2DriverVersion} (the pin checked
          # above); a driver bump must refresh it, and the build stops here
          # if it no longer applies exactly or no longer has its effect.
          mac2Routing="$mac2Root/WebDriverAgentMac/WebDriverAgentLib/Routing"
          if ! patch -p1 --batch --forward --fuzz=0 --no-backup-if-mismatch \
               -d "$mac2Root" <${../patches/webdriveragentmac-sec828-origin-host.patch}; then
            echo "SEC-828: webdriveragentmac-sec828-origin-host.patch does not apply" \
                 "to appium-mac2-driver $mac2Version" >&2
            exit 1
          fi
          if grep -rq 'Access-Control-Allow-' "$mac2Root/WebDriverAgentMac"; then
            echo "SEC-828: WebDriverAgentMac still sets Access-Control-Allow-* headers" >&2
            exit 1
          fi
          if ! grep -q 'isAllowedLoopbackRequestWithHeaderFields:requestHeaders' \
               "$mac2Routing/AMHTTPServer.m"; then
            echo "SEC-828: AMHTTPServer.m lacks the Origin/Host check" >&2
            exit 1
          fi

          # Generate Appium's extension manifest while the store path is still
          # writable.  Appium auto-discovers extensions from APPIUM_HOME the
          # first time it runs without one, so pointing it at the freshly
          # installed tree registers the vendored driver with no network access.
          # On a sandboxing builder (the Linux default, and CI) a driver that
          # needed a download would fail the build here rather than silently
          # succeed.  That is a useful backstop but not the guarantee itself:
          # `sandbox` is off by default on Darwin, so the offline property is
          # asserted at run time instead, by
          # tests/computer-use/smoke_macos_appium_mac2_driver_is_pinned_and_launches_offline.sh,
          # which denies outbound network with `sandbox-exec` and first proves
          # that profile really blocks the npm registry.
          export HOME="$TMPDIR"
          APPIUM_HOME="$out/lib/appium" \
            "$out/lib/appium/node_modules/appium/index.js" \
            driver list --installed --json >"$TMPDIR/installed-drivers.json"
          ${pkgs.nodejs}/bin/node -e '
            const drivers = require(process.argv[1]);
            const mac2 = drivers.mac2;
            if (!mac2) {
              throw new Error(
                "Appium does not report mac2 as installed: " + JSON.stringify(drivers)
              );
            }
            if (mac2.version !== process.argv[2]) {
              throw new Error(
                "the manifest registered mac2 " + mac2.version +
                ", expected " + process.argv[2]
              );
            }
          ' "$TMPDIR/installed-drivers.json" "${appiumMac2DriverVersion}"

          substitute ${./appium-launcher.sh} "$out/bin/appium" \
            --subst-var-by appiumRoot "$out" \
            --subst-var-by shell "${pkgs.runtimeShell}" \
            --subst-var-by coreutils "${pkgs.coreutils}"
          chmod +x "$out/bin/appium"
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
            appium # Appium 3 automation server (3.3.0) with the pinned Mac2 driver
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
