# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# `Agent Harbor.app` (the macOS Electron app) as a Nix derivation.
#
# A fleet host's `ah` comes from this flake, pinned by revision, while the app
# was only ever produced from a checkout by electron-builder; bumping the pinned
# revision therefore could not update the app. This file builds the app bundle
# from the same pinned sources, without electron-builder, so
#
#   nix build github:agent-harbor/agent-harbor/<rev>#agent-harbor-macos-app
#
# yields `$out/Applications/Agent Harbor.app`. The design, what the bundle
# contains and what it leaves out are specified in specs/Packaging.md
# § "Nix-Built macOS App"; the summary:
#
#   - Electron is the exact version electron-app/package.json pins, fetched as
#     the upstream release zip (fixed-output, hash below), so this app and the
#     electron-builder DMG run the same Electron. It is 41.10.7 (Node.js 24),
#     whose Node.js can require() ES modules, so the app's binary runs the
#     ah-lib workflows itself (PKG-AREQ5 in specs/Packaging.md). The pinned
#     nixpkgs carries an older 41 (41.3.0); the Agent Harbor nixpkgs fork
#     carries this exact release, with the same hash.
#   - `electronAppDist` builds the main/preload/renderer bundles with the same
#     `yarn build:dev` the release pipeline runs, offline from the existing
#     fixed-output yarn cache (nix/webui-csr.nix); it is plain JavaScript.
#   - `cliPortable` is the flake's own `ah` build plus the binaries the DMG
#     ships beside it, made relocatable (no /nix/store references) so the
#     bundle keeps working when copied to /Applications.
#   - scripts/assemble-macos-app.py rebrands Electron.app the way
#     electron-builder does, then `rcodesign` ad-hoc signs the whole bundle.
#   - The bundle records the exact identity (store path and cdhash) of the
#     standalone `ah` package built from the same revision, the one other
#     CLI its ad-hoc-signed daemon accepts on the control socket
#     (`same-build-cli`, specs/Sensitive-Data-Sources.md § SDS5).
#   - `backgroundApp` is the Tier-1 Background Process (`ah-background`) in
#     its own bundle at Contents/Library/LoginItems, made relocatable the
#     same way and signed with its own entitlements.
#   - The FSKit extension is not built here; see the spec for why, and
#     `fskitExtension` below for supplying a separately built and signed
#     extension.

{
  pkgs,
  lib,
  inputs,
  webuiCsr,
  # The release version (Cargo workspace version, nix/packages.nix).
  agentHarborVersion,
  # The standalone `ah` package of this revision: `packages.<system>.ah`, or
  # `ah-release` for the release-channel app (see `variant`).
  ah-binary,
  ah-binary-unwrapped,
  ah-command-trace-shim-binary,
  sandbox-tools-portable,
  # `oq` at the revision Cargo.lock pins for `org-query` (nix/packages.nix),
  # shipped beside `ah` in the CLI payload. It links no Agent Harbor crate,
  # so the dev and release apps ship the same build.
  oq,
  # The app's build channel. The default is the dev app,
  # `packages.aarch64-darwin.agent-harbor-macos-app`; nix/packages.nix
  # passes the release-channel `ah-binary` (`ah-release`) and
  # `ah-binary-unwrapped` with this `variant` for
  # `agent-harbor-macos-app-release` (specs/Local-State-Channels.md
  # § Rollout order). `nameSuffix` tells the two apart in the store, and
  # `extraAttrs` carries the release app's channel marker, which also refuses
  # a dirty tree.
  variant ? {
    nameSuffix = "";
    descriptionSuffix = "";
    extraAttrs = { };
  },
}:
let
  electronAppPackageJson = builtins.fromJSON (builtins.readFile ../electron-app/package.json);
  builderConfigText = builtins.readFile ../electron-app/electron-builder.yml;

  # One version for the app and the CLI. electron-builder stamps the DMG from
  # package.json, so it must agree with the workspace version the CLI
  # derivations use; the release bump moves both.
  appVersion =
    assert lib.assertMsg (electronAppPackageJson.version == agentHarborVersion)
      "electron-app/package.json version ${electronAppPackageJson.version} differs from the Cargo workspace version ${agentHarborVersion}; bump both together";
    agentHarborVersion;
  electronVersion = electronAppPackageJson.devDependencies.electron;

  # Identity and Info.plist values from electron-app/electron-builder.yml.
  # Nix cannot parse YAML, so each value is restated here and the assertion
  # below fails evaluation if the YAML no longer contains it verbatim; the two
  # packaging paths therefore cannot drift apart silently.
  builderConfig = {
    appId = "com.agentharbor.AgentHarbor";
    productName = "Agent Harbor";
    copyright = "Copyright © 2025 Schelling Point Labs Inc";
    category = "public.app-category.developer-tools";
    systemExtensionUsage = "Agent Harbor uses a filesystem extension to provide snapshot-based isolated workspaces";
    protocolName = "agent-harbor";
    protocolScheme = "agent-harbor";
  };
  builderConfigLines = [
    "appId: ${builderConfig.appId}"
    "productName: ${builderConfig.productName}"
    "copyright: ${builderConfig.copyright}"
    "category: ${builderConfig.category}"
    "NSSystemExtensionUsageDescription: '${builderConfig.systemExtensionUsage}'"
    "name: ${builderConfig.protocolName}"
    "- ${builderConfig.protocolScheme}"
  ];
  builderConfigChecked =
    let
      # Compare whole lines (leading/trailing whitespace ignored), not
      # substrings: `appId: com.agentharbor.AgentHarbor2` must not satisfy
      # `appId: com.agentharbor.AgentHarbor`.
      yamlLines = map lib.trim (lib.splitString "\n" builderConfigText);
      missing = builtins.filter (line: !builtins.elem line yamlLines) builderConfigLines;
    in
    lib.assertMsg (missing == [ ])
      "nix/macos-app.nix restates electron-app/electron-builder.yml, which no longer contains: ${builtins.concatStringsSep "; " missing}. Update builderConfig to match.";

  # Upstream Electron release archives, keyed by the exact `electron` version
  # in electron-app/package.json. The hashes are the SHA-256 values Electron
  # publishes in the release's SHASUMS256.txt, converted to SRI. Bumping
  # Electron in package.json fails evaluation here until the new version's
  # hash is added — the same version electron-builder downloads for the DMG.
  # https://github.com/electron/electron/releases
  #
  # 41.10.7: SHA-256 7497a1f3…cc4bbc, as in the release's SHASUMS256.txt and in
  # the Agent Harbor nixpkgs fork's pkgs/development/tools/electron/binary/info.json.
  electronDarwinZipHashes = {
    "41.10.7" = {
      arm64 = "sha256-dJeh85jHvKwgj86Wxz0pex1jkkYkNhoaIZMM1mbMS7w=";
    };
  };

  # The DMG is Apple-Silicon-only (scripts/build-macos-electron-app.sh), and
  # so is this output: flake.nix exposes it for aarch64-darwin only.
  electronArch = "arm64";

  electronZip =
    assert lib.assertMsg (electronDarwinZipHashes ? ${electronVersion})
      "nix/macos-app.nix has no hash for Electron ${electronVersion} (electron-app/package.json); add electron-v${electronVersion}-darwin-${electronArch}.zip from the release's SHASUMS256.txt";
    pkgs.fetchurl {
      url = "https://github.com/electron/electron/releases/download/v${electronVersion}/electron-v${electronVersion}-darwin-${electronArch}.zip";
      hash = electronDarwinZipHashes.${electronVersion}.${electronArch};
    };

  # The real executable of the standalone `ah` of this revision: `bin/ah` is a
  # makeWrapper script that execs it, so it is the process the daemon sees
  # as its peer. Recorded in the bundle (with its cdhash, computed at build
  # time) as the one CLI besides its own that the bundled, ad-hoc-signed
  # daemon accepts. It is an exact store path, never a store-wide rule: any
  # local user can add other paths to the store.
  sameBuildCliExecutable = "${ah-binary}/bin/.ah-wrapped";

  # The source revision is stamped into the bundle's Info.plist
  # (AgentHarborSourceRevision) so a fleet host can tell which pinned
  # revision its app was built from.
  sourceRevision = inputs.self.rev or inputs.self.dirtyRev or "unknown";
  # The packaged package.json carries the revision only for a clean commit
  # (`inputs.self.rev`); a dirty or unknown tree is a development build, which
  # reports `unknown` (specs/Packaging.md § "Version and revision stamp").
  sourceRevisionStamp = inputs.self.rev or null;

  # ---- Electron main/preload/renderer bundles (platform-independent JS) ----
  electronAppDist = pkgs.stdenv.mkDerivation {
    pname = "agent-harbor-electron-app-dist";
    version = appVersion;
    src = webuiCsr.webuiBuildSrc;
    nativeBuildInputs = [
      webuiCsr.yarn
      webuiCsr.nodejs
      pkgs.python3
    ];
    # No source revision goes into this derivation, so it is rebuilt only when
    # its sources change. The revision is stamped into the final bundle
    # instead: Info.plist's AgentHarborSourceRevision, and agentHarbor.revision
    # in Contents/Resources/app/package.json, which the main process reports
    # (specs/Packaging.md § "Version and revision stamp").
    dontConfigure = true;
    buildPhase = ''
      runHook preBuild
      export HOME="$(mktemp -d)"
      export YARN_ENABLE_TELEMETRY=0
      export YARN_ENABLE_GLOBAL_CACHE=false
      cp -r ${webuiCsr.webui-csr-deps} ./.yarn-cache
      chmod -R u+w ./.yarn-cache
      export YARN_CACHE_FOLDER="$PWD/.yarn-cache"
      export YARN_ENABLE_NETWORK=false
      # skip-build: no package install scripts. Electron's postinstall would
      # download the Electron binary; the bundle gets it from `electronZip`.
      yarn install --immutable --mode=skip-build

      # The exact build the release pipeline runs before electron-builder
      # (scripts/build-macos-electron-app.sh).
      ( cd electron-app && yarn run build:dev )
      # Every file the main process loads relative to dist-electron/ (its
      # preloads and renderers), as electron-app/bundle-files.json lists them.
      # An app without one still starts, so only this check catches it: the
      # app of 2026-11-05 shipped without its preloads.
      python3 -I ${../scripts/check-electron-app-payload.py} \
        --manifest ${../electron-app/bundle-files.json} \
        --dist-electron electron-app/dist-electron

      # Reduce node_modules to the app's production dependency closure: what
      # the main process requires at run time (the externals in
      # electron-app/vite.config.ts, notably playwright). electron-builder
      # performs the same pruning when it packs the app.
      YARN_ENABLE_SCRIPTS=false yarn workspaces focus --production agent-harbor-gui
      runHook postBuild
    '';
    installPhase = ''
      runHook preInstall
      mkdir -p "$out/node_modules"
      cp electron-app/package.json "$out/package.json"
      cp -r electron-app/dist-electron "$out/dist-electron"
      cp -a node_modules/. "$out/node_modules/"
      if [ -d electron-app/node_modules ]; then
        cp -a electron-app/node_modules/. "$out/node_modules/"
      fi
      # Linker bookkeeping and command shims are not part of the app, and
      # workspace links (node_modules/<workspace> -> ../<dir>) would dangle.
      rm -f "$out/node_modules/.yarn-state.yml"
      find "$out/node_modules" -name .bin -prune -exec rm -rf {} +
      find "$out/node_modules" -type l | while IFS= read -r link; do
        target="$(readlink -f "$link" || true)"
        case "$target" in
          "$out/node_modules"/*) ;;
          *) rm "$link" ;;
        esac
      done
      if [ ! -f "$out/node_modules/playwright/package.json" ]; then
        echo "ERROR: production node_modules lacks playwright" >&2
        exit 1
      fi
      runHook postInstall
    '';
    dontFixup = true;
    meta = {
      description = "Agent Harbor Electron app payload (Contents/Resources/app)";
      license = lib.licenses.agpl3Only;
    };
  };

  # ---- Relocatable CLI payload (Contents/Resources/cli) -------------------
  # The flake's `ah` (unwrapped: the wrapped `packages.ah` bakes a /nix/store
  # AH_SANDBOX_TOOLS_DIR default that would override the bundle's own
  # sandbox-tools) built together with the binaries electron-builder.yml puts
  # beside it. One cargo invocation, as `just build-cli-darwin-arm64` does.
  # It inherits the LC_RPATH to the Nix ONNX Runtime that `ah-binary-unwrapped`
  # links with (onnxruntimeDarwinRpathEnv in nix/packages.nix); `cliPortable`
  # resolves `@rpath/libonnxruntime.<ver>.dylib` through it and then replaces
  # that store rpath with the bundle's own `@loader_path/lib`.
  cliBinaries = ah-binary-unwrapped.overrideAttrs (old: {
    pname = "agent-harbor-macos-app-cli${variant.nameSuffix}";
    cargoBuildFlags = old.cargoBuildFlags ++ [
      "--package"
      "llm-api-proxy"
      "--bin"
      "llm-api-proxy"
      "--package"
      "ah-fs-snapshots-daemon"
      "--bin"
      "ah-fs-snapshots-daemon"
    ];
  });

  cliPortable =
    pkgs.runCommand "agent-harbor-macos-app-cli-portable${variant.nameSuffix}"
      {
        nativeBuildInputs = [
          pkgs.darwin.cctools # otool + install_name_tool
          pkgs.file
        ];
      }
      ''
        set -euo pipefail
        mkdir -p tools/lib cli
        cp ${../scripts/bundle-macos-dylib-closure.sh} tools/bundle-macos-dylib-closure.sh
        cp ${../scripts/lib/macos-binary-utils.sh} tools/lib/macos-binary-utils.sh
        # `ah-mcp-connector` (built by `ah-binary-unwrapped`) is the built-in
        # SaaS connector server, which the Connector Tool Gateway starts only
        # from beside `ah` (decision S, specs/Department-SaaS-Connectors.md).
        for bin in ah ah-command-relay ah-mcp-connector llm-api-proxy ah-fs-snapshots-daemon; do
          install -m 0755 "${cliBinaries}/bin/$bin" "cli/$bin"
        done
        # `ah agent start` looks for the command-trace shim beside the capture
        # proxy (crates/ah-cli; see `ah-binary` in nix/packages.nix).
        install -m 0644 ${ah-command-trace-shim-binary}/lib/libah_command_trace_shim.dylib cli/
        # `oq` beside `ah`: `ah` names it in AH_OQ_BIN for the processes it
        # starts (crates/ah-cli/src/bundled_oq.rs), so the TypeScript plan
        # readers find it although Contents/Resources/cli is not on PATH.
        install -m 0755 ${oq}/bin/oq cli/oq
        bash tools/bundle-macos-dylib-closure.sh cli
        mkdir -p "$out"
        cp -R cli "$out/cli"
      '';

  # ---- The Background Process (Contents/Library/LoginItems) ---------------
  # `ah-background` owns the tray icon, the global launcher and hold-to-talk
  # shortcuts and voice entry; the app only starts it (specs/Auto-Daemonization.md
  # § "Tier 1", specs/Agent-Harbor-GUI.md § "Native OS Integration"). On macOS it
  # runs from its own bundle, which gives it a notification identity and its own
  # microphone prompt; electron-builder's afterPack.cjs assembles the same
  # bundle for the DMG, and electron-app/src/main/background-process.ts starts
  # it from there. Without it the app has no tray and no global shortcuts.
  #
  # Slint draws with Skia, and skia-bindings' build script downloads a prebuilt
  # Skia library, which the sandbox forbids; this is the exact archive it asks
  # for (skia-bindings 0.87.0 with Slint's features). A skia-bindings upgrade
  # changes the name, and the build then fails asking for the new one.
  skiaBinaries = pkgs.fetchurl {
    url = "https://github.com/rust-skia/skia-binaries/releases/download/0.87.0/skia-binaries-e551f334ad5cbdf43abf-aarch64-apple-darwin-gl-metal-pdf-textlayout.tar.gz";
    hash = "sha256-ZkT/SK/h5qgB2H00DdwbANyYZoL9eFuP8yg6CJGmRwM=";
  };

  backgroundBinary = ah-binary-unwrapped.overrideAttrs (old: {
    pname = "agent-harbor-background${variant.nameSuffix}";
    cargoBuildFlags = [
      "--package"
      "ah-background"
      "--bin"
      "ah-background"
    ];
    env = old.env // {
      SKIA_BINARIES_URL = "file://${skiaBinaries}";
    };
    meta = old.meta // {
      description = "Agent Harbor Background Process (tray, global shortcuts, voice entry)";
      mainProgram = "ah-background";
    };
  });

  backgroundAppName = "Agent Harbor Background Process.app";
  backgroundAppRel = "Contents/Library/LoginItems/${backgroundAppName}";

  # The bundle crates/ah-background/macos/make-app-bundle.sh describes, with the
  # binary made relocatable the way `cliPortable` is.
  backgroundApp =
    pkgs.runCommand "agent-harbor-background-app${variant.nameSuffix}"
      {
        nativeBuildInputs = [
          pkgs.darwin.cctools # otool + install_name_tool
          pkgs.file
        ];
      }
      ''
        set -euo pipefail
        app="$out/${backgroundAppName}"
        mkdir -p tools/lib "$app/Contents/MacOS" "$app/Contents/Resources"
        cp ${../scripts/bundle-macos-dylib-closure.sh} tools/bundle-macos-dylib-closure.sh
        cp ${../scripts/lib/macos-binary-utils.sh} tools/lib/macos-binary-utils.sh
        install -m 0755 ${backgroundBinary}/bin/ah-background "$app/Contents/MacOS/ah-background"
        bash tools/bundle-macos-dylib-closure.sh "$app/Contents/MacOS"
        sed 's/@VERSION@/${appVersion}/g' ${../crates/ah-background/macos/Info.plist.in} \
          > "$app/Contents/Info.plist"
        printf 'APPL????' > "$app/Contents/PkgInfo"
        cp ${../electron-app/assets/icon.icns} "$app/Contents/Resources/icon.icns"
      '';

  # Entitlements for ad-hoc signing: only the unrestricted Hardened Runtime
  # exceptions Electron's V8 needs. The app-group entitlement of
  # entitlements.mac.plist is left out too: it belongs to a Developer ID
  # signature. (entitlements.mac.plist claims no restricted entitlement; AMFI
  # refuses to launch a binary claiming one that no profile authorizes.)
  adHocEntitlements = ../electron-app/build-resources/entitlements.mac.inherit.plist;
  helperSuffixes = [
    ""
    " (GPU)"
    " (Plugin)"
    " (Renderer)"
  ];
  fskitExtensionRel = "Contents/Extensions/AgentHarborFSKitExtension.appex";

  mkMacosApp = lib.makeOverridable (
    {
      # Optional prebuilt `AgentHarborFSKitExtension.appex`, signed by the
      # caller with its own entitlements and provisioning profile (see
      # `just build-agentharborfs-extension-release` and afterPack.cjs). It is
      # placed at Contents/Extensions/ and excluded from the ad-hoc signing
      # pass so its signature survives. Activating it additionally needs the
      # host re-signed with Developer ID (§ Nix-Built macOS App, "Signing").
      fskitExtension ? null,
    }:
    assert builderConfigChecked;
    pkgs.stdenvNoCC.mkDerivation (
      variant.extraAttrs
      // {
        pname = "agent-harbor-macos-app${variant.nameSuffix}";
        version = appVersion;
        dontUnpack = true;
        nativeBuildInputs = [
          pkgs.python3
          pkgs.unzip
          pkgs.rcodesign
        ];
        buildPhase = ''
          runHook preBuild
          unzip -q ${electronZip} -d electron
          app="$PWD/stage/${builderConfig.productName}.app"
          python3 -I ${../scripts/assemble-macos-app.py} \
            --electron-app electron/Electron.app \
            --output "$app" \
            --product-name ${lib.escapeShellArg builderConfig.productName} \
            --bundle-id ${builderConfig.appId} \
            --version ${appVersion} \
            --icon ${../electron-app/assets/icon.icns} \
            --category ${builderConfig.category} \
            --copyright ${lib.escapeShellArg builderConfig.copyright} \
            --url-scheme ${builderConfig.protocolName}=${builderConfig.protocolScheme} \
            --info ${lib.escapeShellArg "NSSystemExtensionUsageDescription=${builderConfig.systemExtensionUsage}"} \
            --info AgentHarborSourceRevision=${sourceRevision} \
            ${lib.optionalString (sourceRevisionStamp != null) "--source-revision ${sourceRevision}"} \
            --same-build-cli ${sameBuildCliExecutable} \
            --app-dir ${electronAppDist} \
            --resource ${cliPortable}/cli=cli \
            --resource ${../electron-app/build-resources/ah-macos-launcher.sh}=cli/ah-launcher \
            --resource ${../ah-lib}=ah-lib \
            --resource ${sandbox-tools-portable}/bin=sandbox-tools/bin \
            --resource ${sandbox-tools-portable}/lib=sandbox-tools/lib \
            --contents-file ${../electron-app/build-resources/daemons/com.agentharbor.daemon.plist}=Resources/daemons/com.agentharbor.daemon.plist \
            --contents-file ${lib.escapeShellArg "${backgroundApp}/${backgroundAppName}=Library/LoginItems/${backgroundAppName}"} \
            ${lib.optionalString (
              fskitExtension != null
            ) "--contents-file ${fskitExtension}=Extensions/AgentHarborFSKitExtension.appex"}

          # The finished bundle's payload, as it will ship (the same check as
          # in electronAppDist, through Contents/Resources/app).
          python3 -I ${../scripts/check-electron-app-payload.py} \
            --manifest ${../electron-app/bundle-files.json} \
            --app "$app"

          # Ad-hoc signature over the whole bundle, inside out: every nested
          # framework, helper app and loose Mach-O (cli/, sandbox-tools/) first,
          # then the main executable and the resource seal. Required on Apple
          # Silicon after the renames and install_name_tool edits above, and
          # replaces Electron's own Developer ID signature, which those edits
          # invalidated. No certificate is involved, so nothing is contacted.
          rcodesign sign \
            --entitlements-xml-file ${adHocEntitlements} \
            ${
              lib.concatMapStringsSep " " (
                suffix:
                lib.escapeShellArg "--entitlements-xml-file=Contents/Frameworks/${builderConfig.productName} Helper${suffix}.app:${adHocEntitlements}"
              ) helperSuffixes
            } \
            ${lib.escapeShellArg "--entitlements-xml-file=${backgroundAppRel}:${../crates/ah-background/macos/entitlements.plist}"} \
            ${lib.optionalString (fskitExtension != null) "--exclude ${fskitExtensionRel}"} \
            "$app"
          runHook postBuild
        '';
        installPhase = ''
          runHook preInstall
          mkdir -p "$out/Applications"
          mv "stage/${builderConfig.productName}.app" "$out/Applications/"
          runHook postInstall
        '';
        # The bundle is finished and signed; stripping or patching any Mach-O
        # in it would invalidate the signature.
        dontFixup = true;
        passthru = {
          inherit
            electronAppDist
            electronZip
            cliBinaries
            cliPortable
            backgroundBinary
            backgroundApp
            sourceRevision
            sameBuildCliExecutable
            ;
        };
        meta = {
          description = "Agent Harbor macOS app bundle (Electron GUI with bundled ah CLI), ad-hoc signed${variant.descriptionSuffix}";
          license = lib.licenses.agpl3Only;
          platforms = [ "aarch64-darwin" ];
        };
      }
    )
  );
in
{
  inherit
    electronAppDist
    cliBinaries
    cliPortable
    backgroundBinary
    backgroundApp
    electronZip
    ;
  agent-harbor-macos-app = mkMacosApp { };
}
