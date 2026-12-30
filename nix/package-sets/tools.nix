# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Development tools and package sets.
#
# This module defines reusable package lists via legacyPackages, following flake-parts
# conventions. These sets can be consumed by other modules (packages.nix, devshell.nix)
# to avoid duplication and provide a single source of truth for package groupings.
#
# Package sets defined here:
# - reviewCodingAgents: shared agent CLI subset reused by aiCodingAgents
# - aiCodingAgents: AI-powered coding assistants and related tools
# - terminalMultiplexers: Terminal multiplexer applications (tmux, screen, zellij)
# - terminalEmulators: Terminal emulator applications (kitty, wezterm, etc.)
# - textEditorsWithTerminal: Text editors with integrated terminal/multiplexing support
# - videoTools: Cross-platform video recording and playback tools
# - guiTestTools: GUI testing tools for headless environments (Linux-only)
# - containerRuntimes: Container runtime and orchestration tools (Linux-only)
# - vaapiSupport: VA-API hardware video encoding support (Linux-only)

{ lib, ... }:
{
  perSystem =
    {
      pkgs,
      system,
      inputs',
      ...
    }:
    let
      inherit (pkgs.stdenv.hostPlatform) isDarwin isLinux;

      # Rolling multi-version compatibility. The version lists and vendor
      # checksums live together so changing a declared version cannot silently
      # select a different nixpkgs binary.
      agentVersions = import ../agent-versions.nix;
      agentPlatformKey = "${pkgs.stdenv.hostPlatform.node.platform}-${pkgs.stdenv.hostPlatform.node.arch}";

      # nextest 0.9.133 can segfault in `Filterset::matches_test` while applying
      # this repository's overrides to the full 20k+ test inventory. Keep the
      # runner independently pinned so a test-infrastructure fix does not
      # require updating every package supplied by the Nixpkgs input.
      cargoNextestVersion = "0.9.143";
      cargoNextestSource =
        {
          "x86_64-linux" = {
            target = "x86_64-unknown-linux-musl";
            sha256 = "6d891c18105ec2d33f6e441a4f92b7ccab47ba263e22055c8bb66884243f3389";
          };
          "aarch64-linux" = {
            target = "aarch64-unknown-linux-musl";
            sha256 = "0560ce0ce017f368c54b5db86588370fc03b470985490fa81200e62a657dda05";
          };
          "x86_64-darwin" = {
            target = "universal-apple-darwin";
            sha256 = "4830d430411148d17602a75cc880bfb4dc8dac153dea59a48a2ef4cc93577f07";
          };
          "aarch64-darwin" = {
            target = "universal-apple-darwin";
            sha256 = "4830d430411148d17602a75cc880bfb4dc8dac153dea59a48a2ef4cc93577f07";
          };
        }
        .${system} or (throw "cargo-nextest ${cargoNextestVersion} has no artifact for ${system}");
      cargoNextest = pkgs.stdenvNoCC.mkDerivation {
        pname = "cargo-nextest";
        version = cargoNextestVersion;
        src = pkgs.fetchurl {
          url = "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-${cargoNextestVersion}/cargo-nextest-${cargoNextestVersion}-${cargoNextestSource.target}.tar.gz";
          inherit (cargoNextestSource) sha256;
        };
        sourceRoot = ".";
        dontBuild = true;
        dontStrip = true;
        strictDeps = true;
        installPhase = ''
          runHook preInstall
          install -Dm755 cargo-nextest "$out/bin/cargo-nextest"
          runHook postInstall
        '';
        doInstallCheck = true;
        installCheckPhase = ''
          actual="$($out/bin/cargo-nextest --version)"
          case "$actual" in
            *"${cargoNextestVersion}"*) ;;
            *)
              echo "expected cargo-nextest ${cargoNextestVersion}, got: $actual" >&2
              exit 1
              ;;
          esac
        '';
        meta = pkgs.cargo-nextest.meta // {
          sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
        };
      };

      mkClaudeCodeVersionEntry =
        version:
        if version == pkgs.claude-code.version then
          pkgs.claude-code
        else
          let
            checksum =
              agentVersions.claude-code-sha256.${version}.${agentPlatformKey} or (throw ''
                claude-code ${version} has no ${agentPlatformKey} checksum in
                nix/agent-versions.nix
              '');
          in
          pkgs.claude-code.overrideAttrs (previous: {
            inherit version;
            src = pkgs.fetchurl {
              url = "https://downloads.claude.ai/claude-code-releases/${version}/${agentPlatformKey}/claude";
              sha256 = checksum;
            };
            passthru = (previous.passthru or { }) // {
              agentHarborVersionOverride = true;
            };
          });

      mkCodexVersionEntry =
        version:
        if version == pkgs.codex.version then
          pkgs.codex
        else
          let
            source =
              agentVersions.codex-sources.${version}.${agentPlatformKey} or (throw ''
                codex ${version} has no ${agentPlatformKey} source in
                nix/agent-versions.nix
              '');
            # Since 0.143.0 Codex resolves a sibling `codex-code-mode-host`
            # executable next to its own binary to serve Code Mode; without it
            # the CLI fails closed with "Code Mode is unavailable because
            # failed to spawn code-mode host". Upstream ships it as a separate
            # per-target release asset, not inside codex-<triple>.tar.gz, so
            # fetch and install it alongside `codex`. Releases that predate the
            # feature carry no `code-mode-host-sha256` and simply skip this.
            codeModeHostSha = source.code-mode-host-sha256 or null;
            codeModeHostSrc =
              if codeModeHostSha == null then
                null
              else
                pkgs.fetchurl {
                  url = "https://github.com/openai/codex/releases/download/rust-v${version}/codex-code-mode-host-${source.target}.tar.gz";
                  sha256 = codeModeHostSha;
                };
          in
          pkgs.stdenvNoCC.mkDerivation {
            pname = "codex";
            inherit version;
            src = pkgs.fetchurl {
              url = "https://github.com/openai/codex/releases/download/rust-v${version}/codex-${source.target}.tar.gz";
              sha256 = source.sha256;
            };
            sourceRoot = ".";
            dontBuild = true;
            dontStrip = true;
            strictDeps = true;
            nativeBuildInputs = [ pkgs.makeBinaryWrapper ];
            installPhase = ''
              runHook preInstall
              install -Dm755 codex-${source.target} "$out/bin/codex"
              ${lib.optionalString (codeModeHostSrc != null) ''
                # Unpack into a scratch subdirectory: the code-mode-host
                # archive is extracted after `src`, whose contents are already
                # in the build cwd.
                mkdir -p code-mode-host
                tar -xzf ${codeModeHostSrc} -C code-mode-host
                install -Dm755 \
                  code-mode-host/codex-code-mode-host-${source.target} \
                  "$out/bin/codex-code-mode-host"
              ''}
              # `codex` resolves its Code Mode host relative to the *real*
              # executable, and makeBinaryWrapper leaves that at
              # $out/bin/.codex-wrapped, so the sibling lookup still lands in
              # $out/bin. Wrap after installing the host for clarity.
              wrapProgram "$out/bin/codex" --prefix PATH : ${
                lib.makeBinPath ([ pkgs.ripgrep ] ++ lib.optionals isLinux [ pkgs.bubblewrap ])
              }
              runHook postInstall
            '';
            doInstallCheck = true;
            installCheckPhase = ''
              export HOME="$TMPDIR/home"
              mkdir -p "$HOME"
              actual="$($out/bin/codex --version)"
              case "$actual" in
                *"${version}"*) ;;
                *)
                  echo "expected Codex ${version}, got: $actual" >&2
                  exit 1
                  ;;
              esac
              ${lib.optionalString (codeModeHostSrc != null) ''
                # Guard the exact failure this packaging exists to prevent:
                # codex spawns `codex-code-mode-host` from its own bin dir.
                if [ ! -x "$out/bin/codex-code-mode-host" ]; then
                  echo "codex ${version}: codex-code-mode-host missing from $out/bin" >&2
                  exit 1
                fi
              ''}
            '';
            passthru = (pkgs.codex.passthru or { }) // {
              agentHarborVersionOverride = true;
            };
            meta = pkgs.codex.meta;
          };

      # Cursor CLI has no public release feed (vendor CDN); each version is a
      # per-platform `agent-cli-package.tar.gz` under downloads.cursor.com/lab/.
      # Override the base cursor-cli src per version (checksums in
      # nix/agent-versions.nix). The download layout uses `linux/x64`, while
      # agentPlatformKey is `linux-x64`, so map the dash to a slash.
      mkCursorVersionEntry =
        version:
        let
          checksum =
            agentVersions.cursor-sha256.${version}.${agentPlatformKey} or (throw ''
              cursor-cli ${version} has no ${agentPlatformKey} checksum in
              nix/agent-versions.nix
            '');
          urlPath = lib.replaceStrings [ "-" ] [ "/" ] agentPlatformKey;
        in
        pkgs.cursor-cli.overrideAttrs (previous: {
          inherit version;
          src = pkgs.fetchurl {
            url = "https://downloads.cursor.com/lab/${version}/${urlPath}/agent-cli-package.tar.gz";
            sha256 = checksum;
          };
          # Newer cursor builds bundle extra prebuilt native node modules (e.g.
          # `file_service.*.node` needs libz). Extend the base package's inputs so
          # autoPatchelf can satisfy them across the version window.
          buildInputs =
            (previous.buildInputs or [ ]) ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.zlib ];
          passthru = (previous.passthru or { }) // {
            agentHarborVersionOverride = true;
          };
        });

      claude-code-versions = builtins.listToAttrs (
        map (version: {
          name = version;
          value = mkClaudeCodeVersionEntry version;
        }) agentVersions.claude-code
      );

      codex-versions = builtins.listToAttrs (
        map (version: {
          name = version;
          value = mkCodexVersionEntry version;
        }) agentVersions.codex
      );

      # The declared floor (`claude-code-minimum`, nix/agent-versions.nix): the
      # oldest Claude Code the current models accept. `null` when the pin is
      # at or above it, else the message both the assertion below and the
      # `claude-code-default-floor` check report.
      claudeCodeDefaultBelowFloor =
        if
          builtins.compareVersions agentVersions.claude-code-default agentVersions.claude-code-minimum < 0
        then
          "claude-code-default = ${agentVersions.claude-code-default} is below claude-code-minimum = ${agentVersions.claude-code-minimum} in nix/agent-versions.nix: current models reject that Claude Code. Move the default to an in-window release at or above the floor."
        else
          null;

      claude-code-default-package =
        assert builtins.elem agentVersions.claude-code-default agentVersions.claude-code;
        assert lib.assertMsg (claudeCodeDefaultBelowFloor == null) claudeCodeDefaultBelowFloor;
        claude-code-versions.${agentVersions.claude-code-default};
      codex-default-package =
        assert builtins.elem agentVersions.codex-default agentVersions.codex;
        codex-versions.${agentVersions.codex-default};

      cursor-versions = builtins.listToAttrs (
        map (version: {
          name = version;
          value = mkCursorVersionEntry version;
        }) agentVersions.cursor
      );
      cursor-default-package =
        assert builtins.elem agentVersions.cursor-default agentVersions.cursor;
        cursor-versions.${agentVersions.cursor-default};

      # Grok CLI (xAI) has no public release feed AND no per-version publish
      # dates (vendor CDN). Each version is a bare per-platform binary at
      # x.ai/cli/grok-<version>-<os>-<arch> (checksums in nix/agent-versions.nix).
      # Unlike cursor, xAI's download tokens (`linux-x86_64`, `macos-aarch64`, …)
      # are used verbatim as the sha-attr keys and the URL segment. Linux ships an
      # ELF binary → ELF-patch it; macOS ships a Mach-O that runs as-is. This is
      # a separate, richer surface from `grok-build` (the numtide/llm-agents
      # "current" pin used by the interactive dev shell): the matrix builds
      # exact per-version binaries the record/resume arms pin via AH_GROK_BINARY.
      grokPlatformKey =
        if system == "x86_64-linux" then
          "linux-x86_64"
        else if system == "aarch64-linux" then
          "linux-aarch64"
        else if system == "x86_64-darwin" then
          "macos-x86_64"
        else if system == "aarch64-darwin" then
          "macos-aarch64"
        else
          throw "unsupported system for grok packaging: ${system}";

      mkGrokVersionEntry =
        version:
        let
          checksum =
            agentVersions.grok-sha256.${version}.${grokPlatformKey} or (throw ''
              grok ${version} has no ${grokPlatformKey} checksum in
              nix/agent-versions.nix
            '');
        in
        pkgs.stdenv.mkDerivation {
          pname = "grok";
          inherit version;
          src = pkgs.fetchurl {
            url = "https://x.ai/cli/grok-${version}-${grokPlatformKey}";
            sha256 = checksum;
          };
          # `src` is a single bare binary (no archive) — do not try to unpack it.
          dontUnpack = true;
          dontConfigure = true;
          dontBuild = true;
          # Prebuilt vendor binary; never strip/rewrite the payload.
          dontStrip = true;
          # Linux gnu binaries are ELF-patched via autoPatchelfHook (skipped for
          # fully-static binaries); macOS Mach-O needs no patching.
          nativeBuildInputs = lib.optionals isLinux [ pkgs.autoPatchelfHook ];
          buildInputs = lib.optionals isLinux [
            pkgs.stdenv.cc.cc.lib
            pkgs.glibc
          ];
          installPhase = ''
            runHook preInstall
            install -Dm755 "$src" "$out/bin/grok"
            runHook postInstall
          '';
          passthru.agentHarborVersionOverride = true;
          meta = {
            description = "Grok CLI ${version} (xAI vendor CDN, agent-harbor multi-version)";
            mainProgram = "grok";
          };
        };

      grok-versions = builtins.listToAttrs (
        map (version: {
          name = version;
          value = mkGrokVersionEntry version;
        }) agentVersions.grok
      );
      grok-default-package =
        assert builtins.elem agentVersions.grok-default agentVersions.grok;
        grok-versions.${agentVersions.grok-default};

      # AntiGravity's release archives contain one prebuilt binary named
      # `antigravity`. Package it as `agy`, the public CLI name used by Agent
      # Harbor, and patch its Linux runtime dependencies into the Nix store.
      agyAssetPlatform =
        if system == "x86_64-linux" then
          "linux_x64"
        else if system == "aarch64-linux" then
          "linux_arm64"
        else if system == "x86_64-darwin" then
          "mac_x64"
        else if system == "aarch64-darwin" then
          "mac_arm64"
        else
          throw "unsupported system for AntiGravity packaging: ${system}";

      mkAgyVersionEntry =
        version:
        let
          checksum =
            agentVersions.agy-sha256.${version}.${agentPlatformKey} or (throw ''
              AntiGravity CLI ${version} has no ${agentPlatformKey} checksum in
              nix/agent-versions.nix
            '');
        in
        pkgs.stdenv.mkDerivation {
          pname = "google-antigravity-cli";
          inherit version;
          src = pkgs.fetchurl {
            url = "https://github.com/google-antigravity/antigravity-cli/releases/download/${version}/agy_cli_${agyAssetPlatform}.tar.gz";
            sha256 = checksum;
          };
          sourceRoot = ".";
          dontConfigure = true;
          dontBuild = true;
          dontStrip = true;
          strictDeps = true;
          nativeBuildInputs = lib.optionals isLinux [ pkgs.autoPatchelfHook ];
          buildInputs = lib.optionals isLinux [
            pkgs.stdenv.cc.cc.lib
            pkgs.glibc
          ];
          installPhase = ''
            runHook preInstall
            install -Dm755 antigravity "$out/bin/agy"
            runHook postInstall
          '';
          doInstallCheck = true;
          installCheckPhase = ''
            export HOME="$TMPDIR/home"
            mkdir -p "$HOME"
            actual="$($out/bin/agy --version)"
            case "$actual" in
              *"${version}"*) ;;
              *)
                echo "expected AntiGravity ${version}, got: $actual" >&2
                exit 1
                ;;
            esac
          '';
          passthru.agentHarborVersionOverride = true;
          meta = {
            description = "Google AntiGravity coding-agent CLI";
            homepage = "https://github.com/google-antigravity/antigravity-cli";
            license = lib.licenses.unfree;
            mainProgram = "agy";
            platforms = lib.platforms.unix;
          };
        };

      agy-versions = builtins.listToAttrs (
        map (version: {
          name = version;
          value = mkAgyVersionEntry version;
        }) agentVersions.agy
      );
      agy-default-package =
        assert builtins.elem agentVersions.agy-default agentVersions.agy;
        agy-versions.${agentVersions.agy-default};

      # ─────────────────────────────────────────────────────────────────────
      # Rolling multi-version support for additional third-party agents.
      #
      # Two packaging channels beyond claude-code/codex (see
      # scripts/agent_versions_common.py TOOLS + nix/agent-versions.nix):
      #
      #   * npm  — self-contained CLIs published to the npm registry. We
      #     fetchurl the exact published tarball (the SRI integrity from the
      #     packument is the fetch hash, so no lockfile / npmDepsHash dance)
      #     and wrap `node <bin>`. Only works for packages that bundle/vendor
      #     their deps (gemini-cli: bundle/gemini.js; qwen-code: vendored).
      #     `@github/copilot` ships a runtime loader with an external dep and
      #     is NOT self-contained → handled separately (not here).
      #
      #   * github-release — prebuilt binaries. Linux gnu binaries are ELF-
      #     patched with autoPatchelfHook (as opencode-baseline already does);
      #     macOS archives are unpacked as-is. The per-version, per-platform
      #     asset name + sha256 come from `<slug>-sources` in agent-versions.nix.
      #     OpenCode's linux-x64 asset is the AVX2-free `-baseline` variant.
      # ─────────────────────────────────────────────────────────────────────

      # npm: fetch the published tarball and wrap its bin with node. `integrity`
      # is the packument's SRI string (sha512-…), consumed by fetchurl directly.
      mkNpmAgentVersion =
        {
          pname,
          scope,
          npmName,
          binName,
          version,
          integrity,
        }:
        pkgs.stdenvNoCC.mkDerivation {
          inherit pname version;
          src = pkgs.fetchurl {
            # Scoped npm tarball layout:
            #   registry.npmjs.org/<@scope/name>/-/<name>-<version>.tgz
            url = "https://registry.npmjs.org/${scope}/${npmName}/-/${npmName}-${version}.tgz";
            hash = integrity;
          };
          # npm tarballs unpack to a top-level `package/` directory.
          sourceRoot = "package";
          nativeBuildInputs = [
            pkgs.makeWrapper
            pkgs.jq
          ];
          dontBuild = true;
          # Resolve the bin entry from THIS version's package.json rather than
          # hard-coding it: upstreams rename their entry point across releases
          # (e.g. qwen-code cli.js -> cli-entry.js), which would otherwise break
          # older versions in the rolling window.
          installPhase = ''
            runHook preInstall
            binrel="$(jq -r 'if (.bin | type) == "string" then .bin else .bin["${binName}"] end' package.json)"
            if [ -z "$binrel" ] || [ "$binrel" = "null" ]; then
              echo "no bin '${binName}' in ${pname} ${version} package.json" >&2
              exit 1
            fi
            mkdir -p "$out/lib/${pname}" "$out/bin"
            cp -R . "$out/lib/${pname}/"
            makeWrapper ${pkgs.nodejs}/bin/node "$out/bin/${binName}" \
              --add-flags "$out/lib/${pname}/$binrel"
            runHook postInstall
          '';
          passthru.agentHarborVersionOverride = true;
          meta = {
            description = "${pname} ${version} (npm, agent-harbor multi-version)";
            mainProgram = binName;
          };
        };

      # Static per-agent npm metadata (scope/name/bin) that is NOT version-
      # specific; the version + integrity come from agent-versions.nix.
      npmAgentMeta = {
        gemini = {
          pname = "gemini-cli";
          scope = "@google";
          npmName = "gemini-cli";
          binName = "gemini";
        };
        qwen = {
          pname = "qwen-code";
          scope = "@qwen-code";
          npmName = "qwen-code";
          binName = "qwen";
        };
      };

      mkNpmVersions =
        slug:
        let
          meta = npmAgentMeta.${slug};
          integrity = agentVersions."${slug}-npm";
        in
        builtins.listToAttrs (
          map (version: {
            name = version;
            value = mkNpmAgentVersion (
              meta
              // {
                inherit version;
                integrity = integrity.${version};
              }
            );
          }) agentVersions.${slug}
        );

      gemini-versions = mkNpmVersions "gemini";
      qwen-versions = mkNpmVersions "qwen";
      qwen-default-package =
        assert builtins.elem agentVersions.qwen-default agentVersions.qwen;
        qwen-versions.${agentVersions.qwen-default};

      # MiniMax Code's rolling window (MiniMax Code campaign M21), one package
      # per version from nix/package-sets/rust-toolchain.nix's
      # `minimax-code-version`. The dev shell's `mcode` is `pkgs.minimax-code`,
      # the window's default.
      minimax-code-versions = builtins.listToAttrs (
        map (version: {
          name = version;
          value = pkgs.minimax-code-version (
            agentVersions.minimax-code-npm.${version}
            // {
              inherit version;
              lockFile = ../npm/minimax-code + "/${version}/package-lock.json";
            }
          );
        }) agentVersions.minimax-code
      );
      minimax-code-default-package =
        assert builtins.elem agentVersions.minimax-code-default agentVersions.minimax-code;
        assert pkgs.minimax-code.version == agentVersions.minimax-code-default;
        pkgs.minimax-code;

      # github-release prebuilt binary for one (agent, version). Picks the
      # current host platform's asset from `<slug>-sources`.
      githubAgentPlatformKey =
        if system == "x86_64-linux" then
          "linux-x64"
        else if system == "aarch64-linux" then
          "linux-arm64"
        else if system == "x86_64-darwin" then
          "darwin-x64"
        else if system == "aarch64-darwin" then
          "darwin-arm64"
        else
          throw "unsupported system for github agent packaging: ${system}";

      mkGithubAgentVersion =
        {
          pname,
          binName,
          urlTemplate,
          version,
          source, # { asset; sha256; }
        }:
        pkgs.stdenv.mkDerivation {
          inherit pname version;
          src = pkgs.fetchurl {
            url = builtins.replaceStrings [ "{version}" "{asset}" ] [ version source.asset ] urlTemplate;
            sha256 = source.sha256;
          };
          sourceRoot = ".";
          # macOS assets are .zip (need unzip); linux gnu binaries are ELF-
          # patched via autoPatchelfHook.
          nativeBuildInputs = [ pkgs.unzip ] ++ lib.optionals isLinux [ pkgs.autoPatchelfHook ];
          buildInputs = lib.optionals isLinux [
            pkgs.stdenv.cc.cc.lib
            pkgs.glibc
          ];
          dontConfigure = true;
          dontBuild = true;
          # These are prebuilt release binaries (opencode is a Bun single-file
          # executable whose JS payload trails the ELF); never strip/rewrite.
          dontStrip = true;
          dontPatchELF = true;
          installPhase = ''
            runHook preInstall
            # The unpacked tree contains the CLI binary (sometimes nested).
            bin="$(find . -type f -name '${binName}' -perm -u+x 2>/dev/null | head -1)"
            if [ -z "$bin" ]; then
              bin="$(find . -type f -name '${binName}' 2>/dev/null | head -1)"
            fi
            if [ -z "$bin" ]; then
              echo "could not locate '${binName}' in ${pname} ${version} archive" >&2
              find . -maxdepth 3 -type f >&2
              exit 1
            fi
            install -Dm755 "$bin" "$out/bin/${binName}"
            runHook postInstall
          '';
          passthru.agentHarborVersionOverride = true;
          meta = {
            description = "${pname} ${version} (github-release, agent-harbor multi-version)";
            mainProgram = binName;
          };
        };

      githubAgentMeta = {
        goose = {
          pname = "goose";
          binName = "goose";
          urlTemplate = "https://github.com/block/goose/releases/download/v{version}/{asset}";
        };
        opencode = {
          pname = "opencode";
          binName = "opencode";
          urlTemplate = "https://github.com/anomalyco/opencode/releases/download/v{version}/{asset}";
        };
      };

      mkGithubVersions =
        slug:
        let
          meta = githubAgentMeta.${slug};
          sources = agentVersions."${slug}-sources";
        in
        builtins.listToAttrs (
          lib.concatMap (
            version:
            let
              perPlatform = sources.${version} or { };
              source = perPlatform.${githubAgentPlatformKey} or null;
            in
            # Only expose a version whose CURRENT-platform asset is recorded;
            # agent-versions.nix may carry a representative slice per platform.
            lib.optional (source != null) {
              name = version;
              value = mkGithubAgentVersion (meta // { inherit version source; });
            }
          ) agentVersions.${slug}
        );

      goose-versions = mkGithubVersions "goose";
      # The one Goose the interactive dev shell and the live-Goose tests drive.
      # It must come from the rolling window, not from `pkgs.goose-cli`: the
      # pinned nixpkgs carries 1.28.0, which is far outside the declared window
      # (currently 1.46.0+), so every "real goose" assertion was really being
      # made about a build this repo does not pin. Building ONE version at shell
      # entry is cheap; the rest of the window stays in `agentVersionMatrix`,
      # which is why goose is excluded from `agentVersionSymlinks` below.
      goose-default-package =
        assert builtins.elem agentVersions.goose-default agentVersions.goose;
        goose-versions.${agentVersions.goose-default};
      opencode-versions = mkGithubVersions "opencode";

      # copilot: the runnable CLI is a ~140 MB self-contained native binary
      # shipped in a per-platform npm package (@github/copilot-<platform>-<arch>).
      # We fetch that package (SRI integrity from copilot-sources), keep its
      # whole tree (the binary spawns sibling ripgrep/prebuilds relative to its
      # own path), and expose bin/copilot as a symlink to the native binary so
      # its self-path resolution still finds those siblings.
      mkCopilotVersionAgent =
        {
          version,
          source, # { package; integrity; }
        }:
        let
          unscoped = lib.last (lib.splitString "/" source.package);
        in
        pkgs.stdenv.mkDerivation {
          pname = "copilot";
          inherit version;
          src = pkgs.fetchurl {
            url = "https://registry.npmjs.org/${source.package}/-/${unscoped}-${version}.tgz";
            hash = source.integrity;
          };
          sourceRoot = "package";
          # Linux ships an ELF native binary (+ .node prebuilds) → ELF-patch it;
          # macOS ships a Mach-O binary that needs no patching.
          nativeBuildInputs = lib.optionals isLinux [ pkgs.autoPatchelfHook ];
          buildInputs = lib.optionals isLinux [
            pkgs.stdenv.cc.cc.lib
            pkgs.glibc
          ];
          # 1.0.78+ bundles @webviewjs/webview, a native module for the CLI's
          # OPTIONAL desktop webview (the browser-based sign-in window). It
          # links the whole GTK/WebKit stack, which auto-patchelf cannot
          # satisfy from the two libraries above, so every in-window copilot
          # version failed to build. The headless CLI this repo drives never
          # loads that module, and pulling WebKitGTK into thirteen per-version
          # closures to patch a module nothing dlopens is not a trade worth
          # making. Ignore exactly its dependencies, by soname: a NEW missing
          # dependency still fails the build loudly, which is what should
          # happen when upstream links something else.
          autoPatchelfIgnoreMissingDeps = lib.optionals isLinux [
            "libcairo.so.2"
            "libdbus-1.so.3"
            "libgdk-3.so.0"
            "libgdk_pixbuf-2.0.so.0"
            "libgio-2.0.so.0"
            "libglib-2.0.so.0"
            "libgobject-2.0.so.0"
            "libgtk-3.so.0"
            "libjavascriptcoregtk-4.1.so.0"
            "libsoup-3.0.so.0"
            "libwayland-client.so.0"
            "libwebkit2gtk-4.1.so.0"
            "libxdo.so.3"
          ];
          dontConfigure = true;
          dontBuild = true;
          dontStrip = true;
          installPhase = ''
            runHook preInstall
            mkdir -p "$out/lib/copilot" "$out/bin"
            cp -R . "$out/lib/copilot/"
            chmod +x "$out/lib/copilot/copilot"
            ln -s "$out/lib/copilot/copilot" "$out/bin/copilot"
            runHook postInstall
          '';
          passthru.agentHarborVersionOverride = true;
          meta = {
            description = "GitHub Copilot CLI ${version} (npm per-platform native, agent-harbor multi-version)";
            mainProgram = "copilot";
          };
        };

      copilot-versions = builtins.listToAttrs (
        lib.concatMap (
          version:
          let
            source = (agentVersions.copilot-sources.${version} or { }).${githubAgentPlatformKey} or null;
          in
          lib.optional (source != null) {
            name = version;
            value = mkCopilotVersionAgent { inherit version source; };
          }
        ) agentVersions.copilot
      );

      # amp (Sourcegraph Amp): like copilot, the runnable CLI is a self-contained
      # native binary shipped in a per-platform npm package
      # (@ampcode/cli-<os>-<arch>). We fetch that package (SRI integrity from
      # amp-sources), keep its tree, and expose bin/amp as a symlink to the native
      # binary (a single Bun/native `amp` executable at the package root — NO
      # `bin/` subdir, unlike the parent @ampcode/cli wrapper). The nix store-path
      # stem is `amp`, which equals the archive slug, so no nix_stem_for_slug
      # remap is needed on the Rust side.
      mkAmpVersionAgent =
        {
          version,
          source, # { package; integrity; }
        }:
        let
          unscoped = lib.last (lib.splitString "/" source.package);
        in
        pkgs.stdenv.mkDerivation {
          pname = "amp";
          inherit version;
          src = pkgs.fetchurl {
            url = "https://registry.npmjs.org/${source.package}/-/${unscoped}-${version}.tgz";
            hash = source.integrity;
          };
          sourceRoot = "package";
          # Linux ships an ELF native binary → ELF-patch it; macOS ships a Mach-O
          # binary that needs no patching.
          nativeBuildInputs = lib.optionals isLinux [ pkgs.autoPatchelfHook ];
          buildInputs = lib.optionals isLinux [
            pkgs.stdenv.cc.cc.lib
            pkgs.glibc
          ];
          dontConfigure = true;
          dontBuild = true;
          dontStrip = true;
          installPhase = ''
            runHook preInstall
            mkdir -p "$out/lib/amp" "$out/bin"
            cp -R . "$out/lib/amp/"
            chmod +x "$out/lib/amp/amp"
            ln -s "$out/lib/amp/amp" "$out/bin/amp"
            runHook postInstall
          '';
          passthru.agentHarborVersionOverride = true;
          meta = {
            description = "Sourcegraph Amp ${version} (npm per-platform native, agent-harbor multi-version)";
            mainProgram = "amp";
          };
        };

      amp-versions = builtins.listToAttrs (
        lib.concatMap (
          version:
          let
            source = (agentVersions.amp-sources.${version} or { }).${githubAgentPlatformKey} or null;
          in
          lib.optional (source != null) {
            name = version;
            value = mkAmpVersionAgent { inherit version source; };
          }
        ) agentVersions.amp
      );

      # nixpkgs renamed this package from `claude-code-acp` to
      # `claude-agent-acp`. Keep accepting the old name so older nixpkgs
      # revisions remain evaluable while newer revisions pick up the renamed
      # package.
      claude-code-acp-upstream = pkgs.claude-agent-acp or pkgs.claude-code-acp;

      # nixpkgs's claude-agent-acp wrapper has a bug: it tries to inject
      # CLAUDE_CODE_EXECUTABLE via `wrapProgram --prefix VAR VALUE`, but
      # `--prefix` requires three args (VAR SEP VALUE). With only two, the
      # value is silently dropped and the wrapper sets no env var. The Node
      # SDK then falls back to the package-bundled native `claude` binary,
      # whose `.interp` is the generic-Linux `/lib64/ld-linux-x86-64.so.2`.
      # On NixOS that path is the stub-ld which refuses to run dynamically
      # linked executables, so claude exits 127 immediately and every Linux
      # matrix test sees @anthropic-ai/claude-agent-sdk
      # ProcessTransport.write crash with EPIPE during session/new.
      #
      # Re-wrap explicitly with `--set` so the SDK always finds the patched
      # `claude` from the declared default package (whose `.interp` points into the
      # Nix store).
      # Keep the upstream version in the package name so callers that parse
      # the binary path for a version string (e.g. the matrix harness's
      # `detect_agent_version`, which expects `<name>-<version>` in the Nix
      # store path) still see the real version. Without this the wrapped
      # binary would resolve to `claude-agent-acp-fixed/bin/...`, the version
      # detector would read "fixed" as the agent version, and the LLM API
      # proxy's scenario engine would never match a real (version-aware)
      # response set — every matrix-test prompt would block on the proxy's
      # default 120s fallback timeout.
      claude-code-acp-package = pkgs.symlinkJoin {
        name = "${claude-code-acp-upstream.pname or "claude-agent-acp"}-${
          claude-code-acp-upstream.version or "0"
        }";
        paths = [ claude-code-acp-upstream ];
        nativeBuildInputs = [ pkgs.makeWrapper ];
        postBuild = ''
          for prog in claude-agent-acp claude-code-acp; do
            if [ -L "$out/bin/$prog" ]; then
              real=$(readlink -f "$out/bin/$prog")
              rm "$out/bin/$prog"
              makeWrapper "$real" "$out/bin/$prog" \
                --set CLAUDE_CODE_EXECUTABLE ${claude-code-default-package}/bin/claude
            fi
          done
        '';
      };

      claude-code-acp-alias = pkgs.runCommand "claude-code-acp-bin-alias" { } ''
        mkdir -p "$out/bin"
        if [ -x "${claude-code-acp-package}/bin/claude-code-acp" ]; then
          ln -s "${claude-code-acp-package}/bin/claude-code-acp" "$out/bin/claude-code-acp"
        elif [ -x "${claude-code-acp-package}/bin/claude-agent-acp" ]; then
          ln -s "${claude-code-acp-package}/bin/claude-agent-acp" "$out/bin/claude-code-acp"
        else
          echo "missing claude-code-acp or claude-agent-acp in ${claude-code-acp-package}/bin" >&2
          exit 1
        fi
      '';

      emacsWithEditorSupportPackages = pkgs.emacs;

      # Claude Code with Playwright MCP pre-configured for browser automation
      # This wrapper sets up the Playwright MCP with nix-provided chromium browser
      # Usage: AGENT_BROWSER_PROFILE=<name> claude-with-playwright [claude-args...]
      # Examples:
      #   claude-with-playwright -p "Navigate to example.com and take a snapshot"
      #   AGENT_BROWSER_PROFILE=zahary claude-with-playwright
      #   AGENT_BROWSER_PROFILE=metacraft claude-with-playwright -p "Take a snapshot"
      claude-with-playwright = pkgs.writeShellScriptBin "claude-with-playwright" ''
        # Use AGENT_BROWSER_PROFILE environment variable or default to "default"
        PROFILE_NAME="''${AGENT_BROWSER_PROFILE:-default}"

        # Dynamically detect chromium revision from playwright-driver.browsers
        CHROMIUM_DIR=$(ls -d ${pkgs.playwright-driver.browsers}/chromium-* 2>/dev/null | head -1)
        if [ -z "$CHROMIUM_DIR" ]; then
          echo "ERROR: Could not detect Chromium in playwright-driver.browsers" >&2
          exit 1
        fi
        CHROMIUM_REV=$(basename "$CHROMIUM_DIR" | sed 's/chromium-//')

        # Determine platform-specific chromium executable path
        ${
          if isLinux then
            ''CHROMIUM_EXECUTABLE="${pkgs.chromium}/bin/chromium"''
          else
            ''
              # On macOS, prefer system-installed Chrome over the Nix-provided binary.
              # The Nix playwright-driver.browsers Chromium often crashes (SIGBUS) on
              # macOS due to code signing, sandbox, or version incompatibilities.
              SYSTEM_CHROME="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
              if [ -x "$SYSTEM_CHROME" ]; then
                CHROMIUM_EXECUTABLE="$SYSTEM_CHROME"
              else
                # Fall back to Nix-provided Chromium
                CHROME_MAC_DIR=$(ls -d ${pkgs.playwright-driver.browsers}/chromium-$CHROMIUM_REV/chrome-mac* 2>/dev/null | head -1)
                if [ -z "$CHROME_MAC_DIR" ]; then
                  echo "ERROR: Could not detect chrome-mac directory in playwright-driver.browsers" >&2
                  exit 1
                fi
                if [ -d "$CHROME_MAC_DIR/Google Chrome for Testing.app" ]; then
                  CHROMIUM_EXECUTABLE="$CHROME_MAC_DIR/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"
                elif [ -d "$CHROME_MAC_DIR/Chromium.app" ]; then
                  CHROMIUM_EXECUTABLE="$CHROME_MAC_DIR/Chromium.app/Contents/MacOS/Chromium"
                else
                  echo "ERROR: No usable Chrome found. Install Google Chrome or fix Nix playwright-driver." >&2
                  exit 1
                fi
              fi
            ''
        }

        # Determine profile base directory (following Agent Browser Profiles spec)
        if [ -n "$AGENT_BROWSER_PROFILES_DIR" ]; then
          PROFILES_BASE="$AGENT_BROWSER_PROFILES_DIR"
        elif [ "$(uname -s)" = "Darwin" ]; then
          PROFILES_BASE="$HOME/Library/Application Support/agent-browser-profiles"
        elif [ "$(uname -s)" = "Linux" ]; then
          PROFILES_BASE="''${XDG_DATA_HOME:-$HOME/.local/share}/agent-browser-profiles"
        else
          # Windows or other
          PROFILES_BASE="''${APPDATA:-$HOME/.local/share}/agent-browser-profiles"
        fi

        # Construct full profile path
        PROFILE_DIR="$PROFILES_BASE/$PROFILE_NAME/browsers/chromium"

        # Allow PLAYWRIGHT_USER_DATA_DIR to completely override profile path
        if [ -n "$PLAYWRIGHT_USER_DATA_DIR" ]; then
          PROFILE_DIR="$PLAYWRIGHT_USER_DATA_DIR"
        fi

        # Ensure profile directory exists
        mkdir -p "$PROFILE_DIR"

        echo "Using browser profile: $PROFILE_NAME"
        echo "Profile directory: $PROFILE_DIR"
        echo ""

        # Set Playwright browsers path for the MCP server
        export PLAYWRIGHT_BROWSERS_PATH="${pkgs.playwright-driver.browsers}"

        # Clear DYLD_LIBRARY_PATH on macOS — the Nix devshell sets this, but it causes
        # Chrome to crash with SIGBUS ("Mach rendezvous failed") because it interferes
        # with Chrome's Mach IPC child process bootstrapping.
        ${
          if !isLinux then
            ''
              unset DYLD_LIBRARY_PATH
              unset DYLD_FALLBACK_LIBRARY_PATH
            ''
          else
            ""
        }

        # Create MCP configuration JSON
        MCP_CONFIG=$(cat <<EOF
        {
          "mcpServers": {
            "playwright": {
              "command": "${pkgs.nodejs}/bin/npx",
              "args": [
                "@playwright/mcp@latest",
                "--browser", "chromium",
                "--executable-path", "$CHROMIUM_EXECUTABLE",
                "--user-data-dir", "$PROFILE_DIR"
              ],
              "env": {
                "PLAYWRIGHT_BROWSERS_PATH": "${pkgs.playwright-driver.browsers}"
              }
            }
          }
        }
        EOF
        )

        # Write config to a temporary file
        CONFIG_FILE=$(mktemp --suffix=.json)
        echo "$MCP_CONFIG" > "$CONFIG_FILE"
        trap "rm -f $CONFIG_FILE" EXIT

        # Run Claude Code with the MCP configuration
        exec ${claude-code-default-package}/bin/claude --mcp-config "$CONFIG_FILE" "$@"
      '';

      # Patched wf-recorder for headless Wayland recording
      # The upstream wf-recorder has a bug where headless wlroots compositors produce
      # frames with inconsistent colorspace metadata, causing FFmpeg's buffersrc filter
      # to reject frames after the first one. This patch normalizes colorspace metadata
      # on every frame before passing to FFmpeg.
      # See: nix/patches/wf-recorder-headless-colorspace.patch
      wf-recorder-patched = pkgs.wf-recorder.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ [
          ../patches/wf-recorder-headless-colorspace.patch
        ];
      });

      # jscpd — copy/paste detector for 150+ programming languages
      # Uses Rabin-Karp algorithm for finding duplicated code blocks.
      # https://github.com/kucherenko/jscpd
      # https://www.npmjs.com/package/jscpd
      #
      # Not available in nixpkgs. The upstream repo is a pnpm monorepo
      # (no package-lock.json), making buildNpmPackage impractical.
      # We use npx to fetch and cache the package on first invocation,
      # consistent with the project's existing Node.js tool patterns.
      jscpd = pkgs.writeShellScriptBin "jscpd" ''
        exec ${pkgs.nodejs}/bin/npx --yes jscpd@4.0.8 "$@"
      '';

      # AVX2-free (baseline) OpenCode. The default nixpkgs `pkgs.opencode`
      # ships the AVX2 Bun target, which SIGILLs on a BMI2 `shlx` on hosts
      # without AVX2/BMI2 (e.g. Xeon E5-2650). We repackage the OFFICIAL
      # baseline release artifact with autoPatchelfHook so it runs directly.
      #
      # NOTE: `dontStrip = true` is REQUIRED in that derivation — the payload is
      # a Bun single-file executable whose JS bundle is appended after the ELF;
      # strip corrupts it (the binary then reports a stale embedded version like
      # 1.3.13 and misbehaves). See ./opencode-baseline.nix.
      opencode-baseline = pkgs.callPackage ./opencode-baseline.nix { };

      # The baseline artifact is a prebuilt x86_64-linux binary (its meta only
      # lists that platform), so it cannot be evaluated on other systems. Only
      # x86_64-linux hosts risk the AVX2/BMI2 SIGILL that motivates the baseline
      # repackage; on every other platform the nixpkgs `opencode` runs fine and
      # comes from the official binary cache.
      opencode-package = if system == "x86_64-linux" then opencode-baseline else pkgs.opencode;

      # Compatibility alias for E2E harnesses and ACP docs that historically
      # launched the locally-built OpenCode binary as `opencode-local`.
      #
      # The tool itself now comes from nixpkgs so flake input bumps use the
      # official binary cache, but keeping the command name avoids forcing all
      # ACP fixtures to learn about the packaging source.
      opencode-local = pkgs.writeShellScriptBin "opencode-local" ''
        exec ${opencode-package}/bin/opencode "$@"
      '';

      # Compatibility alias for E2E harnesses that historically launched the
      # locally-built Goose binary as `goose-local`. AgentType::Goose prefers
      # this name so the matrix harness can target a specific Goose build
      # without competing with system-installed `goose` shells.
      #
      # Both this alias and the bare `goose` on the dev-shell PATH resolve to
      # `goose-default-package`, so "the Goose the harness drives" and "the
      # Goose this repo pins" are the same binary.
      goose-local = pkgs.writeShellScriptBin "goose-local" ''
        exec ${goose-default-package}/bin/goose "$@"
      '';

      # Grok Build is xAI's coding-agent CLI. nixpkgs does not package it, but
      # numtide's `llm-agents.nix` flake does (a maintained `grok` package that
      # fetches xAI's pinned public static binary). Consume that directly via the
      # per-system-projected flake input rather than hand-rolling a `fetchurl`
      # here, so version bumps + the binary cache come from upstream. `grok` is
      # only published as an x86_64 static binary (numtide exposes it under
      # x86_64-linux); on other systems — incl. aarch64-linux, where the flake
      # still *evaluates* a package that then fails to *build* — fall back to the
      # install-note stub so evaluation AND the devshell build stay non-fatal.
      grok-build =
        if pkgs.stdenv.hostPlatform.isx86_64 then (inputs'.llm-agents.packages.grok or null) else null;

      # Fallback for systems where numtide's `llm-agents.nix` does not provide a
      # `grok` package (e.g. darwin): document the user-level install path
      # instead of failing evaluation.
      grok-install-note = pkgs.writeShellScriptBin "grok-install-note" ''
        cat >&2 <<'EOF'
        Grok Build CLI is not packaged for this system by numtide/llm-agents.nix.
        Install the xAI CLI into your user profile so `grok --version` works
        (curl -fsSL https://x.ai/cli/install.sh | bash) before running Grok
        launcher or sandbox-matrix tests.
        EOF
        exit 1
      '';

      # ─────────────────────────────────────────────────────────────────────
      # Rolling multi-version compatibility (Multi-Version-Agent-Compatibility
      # M3). Version lists mirror DIY_CLAUDE_CODE_VERSIONS /
      # DIY_CODEX_VERSIONS from scripts/windows-devenv/toolchain-versions.env
      # via nix/agent-versions.nix. See the header of that file for the
      # "keep in sync" contract.
      #
      # For each version in the list, the derivation is chosen as follows:
      #   - If the requested version equals the version the pinned nixpkgs
      #     input provides (pkgs.<tool>.version), reuse the upstream pkg
      #     directly. This is the common case and keeps the binary-cache
      #     path fast.
      #   - Claude versions that differ from nixpkgs reuse nixpkgs's package
      #     logic with a vendor URL and checksum from agent-versions.nix.
      #   - Other unmatched tools fail evaluation until an equivalent verified
      #     override is implemented. Silently building the wrong version would
      #     defeat the whole matrix, so this is deliberately loud.
      #
      # This mirrors the Windows DIY side (M2): every version listed there
      # is installed under <InstallRoot>/{tool}/<version>/ and surfaced
      # through AH_INSTALLED_*_VERSIONS.
      # ─────────────────────────────────────────────────────────────────────
      # Per-version binary symlinks: `bin/claude-<ver>` and `bin/codex-<ver>`
      # in a single derivation that the dev shell adds to $PATH alongside
      # the pinned-default `claude` / `codex`. The M4 test matrix consumes
      # these via AH_INSTALLED_*_VERSIONS (below).
      # Per-agent `bin/<binName>-<version>` symlinks. For github agents whose
      # agent-versions.nix currently carries only a representative slice per
      # platform, iterate the actually-built `<slug>-versions` attrset (whose
      # keys are the versions available on THIS platform) rather than the full
      # declared list, so a partially-populated agent doesn't break evaluation.
      mkAgentVersionSymlinkBlock =
        binName: versionsAttr:
        lib.concatMapStringsSep "\n" (version: ''
          if [ -x "${versionsAttr.${version}}/bin/${binName}" ]; then
            ln -s "${versionsAttr.${version}}/bin/${binName}" "$out/bin/${binName}-${version}"
          fi
        '') (builtins.attrNames versionsAttr);

      # Interactive dev-shell symlinks: ONLY the pinned-window agents that were
      # already force-built at `nix develop` before the all-agents extension
      # (claude-code, codex). The additional agents (goose/opencode are large
      # prebuilt binaries — tens of MB each, dozens of versions) are deliberately
      # NOT built at shell entry; they live in `agentVersionMatrix` below, which
      # CI / the test matrix realizes on demand. This keeps `nix develop` from
      # downloading gigabytes of per-version agent binaries.
      agentVersionSymlinks =
        pkgs.runCommand "agent-version-symlinks"
          {
            passthru = {
              claudeCodeVersions = claude-code-versions;
              codexVersions = codex-versions;
            };
          }
          ''
            mkdir -p "$out/bin"
            ${mkAgentVersionSymlinkBlock "claude" claude-code-versions}
            ${mkAgentVersionSymlinkBlock "codex" codex-versions}
          '';

      # On-demand FULL per-version matrix across every rolling-window agent.
      # Not part of the interactive dev shell (see agentVersionSymlinks); CI and
      # the acp-client-runs-scenario matrix build THIS derivation to realize all
      # versions and can read the per-agent version dirs from its passthru.
      agentVersionMatrix =
        pkgs.runCommand "agent-version-matrix"
          {
            passthru = {
              claudeCodeVersions = claude-code-versions;
              codexVersions = codex-versions;
              gooseVersions = goose-versions;
              opencodeVersions = opencode-versions;
              geminiVersions = gemini-versions;
              qwenVersions = qwen-versions;
              copilotVersions = copilot-versions;
              ampVersions = amp-versions;
              cursorVersions = cursor-versions;
              grokVersions = grok-versions;
              agyVersions = agy-versions;
              minimaxCodeVersions = minimax-code-versions;
            };
          }
          ''
            mkdir -p "$out/bin"
            ${mkAgentVersionSymlinkBlock "claude" claude-code-versions}
            ${mkAgentVersionSymlinkBlock "codex" codex-versions}
            ${mkAgentVersionSymlinkBlock "goose" goose-versions}
            ${mkAgentVersionSymlinkBlock "opencode" opencode-versions}
            ${mkAgentVersionSymlinkBlock "gemini" gemini-versions}
            ${mkAgentVersionSymlinkBlock "qwen" qwen-versions}
            ${mkAgentVersionSymlinkBlock "copilot" copilot-versions}
            ${mkAgentVersionSymlinkBlock "amp" amp-versions}
            ${mkAgentVersionSymlinkBlock "cursor-agent" cursor-versions}
            ${mkAgentVersionSymlinkBlock "grok" grok-versions}
            ${mkAgentVersionSymlinkBlock "agy" agy-versions}
            ${mkAgentVersionSymlinkBlock "mcode" minimax-code-versions}
          '';

      # Build-time regression check for the exact failure mode that otherwise
      # makes every dev shell unevaluable: every declared version must resolve
      # to a real package, its versioned shim must target that package, and the
      # packaged executable must report the declared version. Checking the
      # complete lists (rather than only their defaults) also proves that the
      # side-by-side compatibility surface remains usable.
      agentVersionPackagingCheck = pkgs.runCommand "agent-version-packaging-check" { } ''
        export HOME="$TMPDIR/home"
        mkdir -p "$HOME"
        mkdir -p "$out"
        ${lib.concatMapStringsSep "\n" (version: ''
          claude_actual="$(${claude-code-versions.${version}}/bin/claude --version)"
          case "$claude_actual" in
            "${version} "*) ;;
            *)
              echo "expected Claude ${version}, got: $claude_actual" >&2
              exit 1
              ;;
          esac
          test "$(readlink ${agentVersionSymlinks}/bin/claude-${version})" = \
            "${claude-code-versions.${version}}/bin/claude"
          printf '%s\n' "$claude_actual" > "$out/claude-${version}-version"
        '') agentVersions.claude-code}
        ${lib.concatMapStringsSep "\n" (version: ''
          codex_actual="$(${codex-versions.${version}}/bin/codex --version)"
          case "$codex_actual" in
            *"${version}"*) ;;
            *)
              echo "expected Codex ${version}, got: $codex_actual" >&2
              exit 1
              ;;
          esac
          test "$(readlink ${agentVersionSymlinks}/bin/codex-${version})" = \
            "${codex-versions.${version}}/bin/codex"
          printf '%s\n' "$codex_actual" > "$out/codex-${version}-version"
        '') agentVersions.codex}
        ${lib.concatMapStringsSep "\n" (version: ''
          agy_actual="$(${agy-versions.${version}}/bin/agy --version)"
          case "$agy_actual" in
            *"${version}"*) ;;
            *)
              echo "expected AntiGravity ${version}, got: $agy_actual" >&2
              exit 1
              ;;
          esac
          printf '%s\n' "$agy_actual" > "$out/agy-${version}-version"
        '') agentVersions.agy}
        ${lib.concatMapStringsSep "\n" (version: ''
          mcode_actual="$(${minimax-code-versions.${version}}/bin/mcode --version)"
          case "$mcode_actual" in
            *"${version}"*) ;;
            *)
              echo "expected MiniMax Code ${version}, got: $mcode_actual" >&2
              exit 1
              ;;
          esac
          printf '%s\n' "$mcode_actual" > "$out/mcode-${version}-version"
        '') agentVersions.minimax-code}
      '';

    in
    {
      legacyPackages = rec {
        inherit wf-recorder-patched;

        # Multi-Version-Agent-Compatibility M3: see the block above the
        # `legacyPackages` attrset for the semantics of these attributes.
        inherit
          agentVersions
          claude-code-versions
          claude-code-default-package
          # The one claude-agent-acp adapter (and its alias) every package
          # installs; nix/packages.nix reuses these rather than wrapping its own.
          claude-code-acp-upstream
          claude-code-acp-package
          claude-code-acp-alias
          codex-versions
          # The prebuilt upstream codex at `codex-default`; nix/packages.nix
          # bundles it in `ai-coding-agents` (operator decision C1 (a),
          # 2026-11-20).
          codex-default-package
          goose-versions
          goose-default-package
          opencode-versions
          gemini-versions
          qwen-versions
          qwen-default-package
          copilot-versions
          amp-versions
          cursor-versions
          grok-versions
          agy-versions
          agy-default-package
          minimax-code-versions
          minimax-code-default-package
          agentVersionSymlinks
          agentVersionMatrix
          ;

        # AI-powered coding assistants reused by the full developer and CI
        # package sets.
        #
        # Keep this set to tools that are expected to come from binary caches
        # in ordinary Linux VM starting-point builds. The full developer and
        # CI bundles below can include heavier or less-cached interactive tools,
        # but this shared subset keeps the common agent surface consistent.
        reviewCodingAgents = [
          goose-default-package
          goose-local
          claude-code-default-package
          pkgs.gemini-cli
          opencode-package
          opencode-local
          qwen-default-package
          cursor-default-package
          codex-default-package
          agy-default-package
          claude-with-playwright
          pkgs.github-copilot-cli
          # The REAL Sourcegraph coding agent (`bin/amp`), NOT `pkgs.amp` — that
          # is Jordan MacDonald's modal text editor, which shadowed the agent and
          # broke `ah agent start --agent amp` (it resolved `which amp` to the
          # editor). `amp-cli` is sourced from nixpkgs-agents via the overlay in
          # nix/package-sets/rust-toolchain.nix (absent in the pinned nixpkgs).
          pkgs.amp-cli
          claude-code-acp-package
          claude-code-acp-alias
          pkgs.codex-acp
        ]
        ++ lib.optional (grok-build != null) grok-build
        ++ lib.optional (grok-build == null) grok-install-note;

        # AI-powered coding assistants and related tools
        # Prefer nixpkgs packages so flake input bumps reuse the official binary
        # cache instead of compiling pinned upstream agent flakes locally.
        aiCodingAgents =
          reviewCodingAgents
          # MiniMax Code (`mcode`): nix/package-sets/rust-toolchain.nix builds it.
          ++ [ minimax-code-default-package ]
          ++ pkgs.lib.optional (!isDarwin) pkgs.crush
          ++ pkgs.lib.optionals (system != "aarch64-linux") [
            pkgs.windsurf
          ];

        # Terminal multiplexer applications
        # Tools for managing multiple terminal sessions within a single window
        terminalMultiplexers = [
          pkgs.tmux
          pkgs.screen
          pkgs.zellij
        ];

        # Terminal emulator applications
        # GUI applications that provide terminal access
        terminalEmulators = [
          pkgs.kitty
          pkgs.wezterm
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.tilix
          pkgs.ghostty
        ]
        ++ pkgs.lib.optionals isDarwin [
          pkgs.iterm2
        ];

        # Text editors with integrated terminal or multiplexing support
        # Editors commonly used for terminal-based development workflows
        textEditorsWithTerminal = [
          pkgs.neovim
          pkgs.vim
          emacsWithEditorSupportPackages
        ];

        # All terminal/multiplexer testing tools combined
        # Convenience set for devshell that includes all of the above plus ncurses
        terminalTestTools = [
          pkgs.ncurses # Terminal capability library, useful for testing
        ]
        ++ [
          pkgs.tmux
          pkgs.screen
          pkgs.zellij
        ]
        ++ [
          pkgs.kitty
          pkgs.wezterm
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.tilix
          pkgs.ghostty
        ]
        ++ pkgs.lib.optionals isDarwin [
          pkgs.iterm2
        ]
        ++ [
          pkgs.neovim
          pkgs.vim
          emacsWithEditorSupportPackages
        ];

        # Cross-platform video tools for testing and recording
        videoTools = [
          (if isDarwin then pkgs.ffmpeg else pkgs.ffmpeg-full) # Video recording/streaming; Linux keeps x11grab support for X11 capture.
          pkgs.mpv # Video player for live streaming
        ];

        # VA-API support for hardware-accelerated video encoding (Linux-only)
        # Required for wl-screenrec and other hardware-accelerated video tools
        vaapiSupport =
          pkgs.lib.optionals isLinux [
            pkgs.libva # VA-API library
            pkgs.libva-utils # vainfo and other VA-API utilities
          ]
          # Intel VAAPI driver is an x86_64-only package (Intel GPUs); on
          # aarch64-linux it evaluates but fails to build, so gate it by arch.
          ++ pkgs.lib.optional (isLinux && pkgs.stdenv.hostPlatform.isx86_64) pkgs.intel-media-driver;

        # GUI testing tools for headless environments (Linux-only)
        # These packages require Linux-specific features: X11 server, Wayland compositors, VAAPI
        guiTestTools = pkgs.lib.optionals isLinux [
          pkgs.xorg.xorgserver # Xvfb for virtual display
          pkgs.xorg.xdpyinfo # Display info for verifying X11 is working
          pkgs.xwininfo # Assert the real background-launcher window is viewable.
          pkgs.mesa # Software OpenGL (llvmpipe) — provides GLX for kitty in Xvfb
          pkgs.libglvnd # GL vendor-neutral dispatch library
          pkgs.weston # Wayland compositor for headless testing
          # Sway: full-featured wlroots compositor with proper headless output management
          # (has an active render loop, unlike cage which sleeps when no window is mapped)
          pkgs.sway
          pkgs.cage # Alternative wlroots-based Wayland compositor with wlr-screencopy support
          # (Note: cage sleeps when no window is mapped, making video recording timing-sensitive)
          pkgs.wayland-utils # wayland-info for verifying Wayland is working
          wf-recorder-patched # Patched Wayland video recording (fixes headless colorspace bug)
          pkgs.wl-screenrec # Alternative Wayland recorder with hardware encoding (requires VAAPI)
        ];

        # Container runtimes for testing container workloads in sandbox (Linux-only)
        containerRuntimes = pkgs.lib.optionals isLinux [
          pkgs.docker
          pkgs.podman
          pkgs.docker-compose
          pkgs.incus
          # The sandbox the Linux session-boundary tests actually exec, not just
          # a runtime we might want. `ah-cli`'s
          # `agent::start::tests::sub_session_reporting_launch_contract` runs
          # `Command::new("bwrap")` unconditionally under
          # `#[cfg(target_os = "linux")]` -- no availability guard -- to prove a
          # real private-/tmp, read-only-root boundary. Without `bwrap` on PATH
          # that is `Os { code: 2, kind: NotFound }`, which is how the test
          # failed on the x86_64-linux leg of run 40068765958.
          #
          # It was NOT reachable before: this repository ships
          # `pkgs.bubblewrap` only into the codex wrapper's own `makeBinPath`
          # (see the `codex` derivation above), never into the dev shell, so the
          # test could pass only on a host that happened to have bubblewrap
          # installed system-wide. Declaring the prerequisite keeps the
          # filesystem-boundary assertion rather than skipping it, which is
          # what `ci_skip_tracker::skip!` would have cost.
          #
          # Verified on a NixOS host: `bwrap --unshare-user --ro-bind / /
          # --tmpfs /tmp --clearenv` runs, with 513787 user namespaces
          # available, so no sysctl relaxation is needed for this to work.
          pkgs.bubblewrap
        ];

        # Version control systems
        versionControlSystems = [
          pkgs.git-from-nixpkgs-agents
          pkgs.lazygit
          pkgs.fossil
          pkgs.mercurial
          pkgs.jujutsu
        ];

        # Markdown and documentation tools
        markdownTools = [
          pkgs.markdownlint-cli2
          pkgs.lychee
          pkgs.vale
          pkgs.cspell
          pkgs.prettier
          pkgs.mermaid-cli
        ];

        # Copy/paste detection tools
        # CPD (from PMD) supports C/C++, Go, Kotlin, Rust, Swift, Python, Ruby, and many more:
        #   https://pmd.github.io/pmd/pmd_userdocs_cpd.html
        # jscpd supports 150+ formats using Rabin-Karp algorithm:
        #   https://github.com/kucherenko/jscpd
        #
        # NOTE: pmd/cpd requires a working JDK. The Zulu and Temurin JDK builds
        # from nixpkgs crash on macOS 26+ (SIGBUS in CodeHeap::allocate). The
        # package is included so it works on Linux and on macOS once the upstream
        # JDK issue is resolved in nixpkgs.
        copyPasteDetectors = [
          pkgs.pmd
          jscpd
        ];

        # Code formatting and linting tools
        # These tools are used by pre-commit hooks configured in .pre-commit-config.yaml
        formattingTools = [
          pkgs.nixfmt # Nix formatting
          pkgs.shfmt # Shell script formatting
          pkgs.taplo # TOML formatting
          pkgs.addlicense # SPDX license header insertion
          pkgs.cargo-sort # Cargo.toml dependency sorting
          pkgs.ripgrep # Used by check-merge-conflict hook
        ];

        # Cargo/Rust development tools
        cargoTools = [
          pkgs.cargo-outdated
          cargoNextest
          pkgs.cargo-insta
          # Mutation testing of the sandbox isolation modules
          # (`just mutants-sandbox-isolation`, docs/Sandbox-Isolation-Testing.md).
          pkgs.cargo-mutants
          # Evicts stale build artifacts from the shared target root; driven by
          # `just sweep-cargo-deps`. Needed because `deps/` is the bulk of that
          # root and nothing prunes it: the artifacts belong to many checkouts,
          # and staleness there cannot be inferred from mtime, since Cargo's
          # fingerprints and `.d` files reference files whose own timestamps say
          # nothing about whether the current dependency graph still needs them.
          # cargo-sweep reads those fingerprints, so it is the only safe way to
          # do this. The measurements behind the sizing and the `--days` default
          # live in scripts/sweep-cargo-deps.sh, so they are recorded once.
          pkgs.cargo-sweep
        ];

        # Autotools for building C projects
        autotoolsBuildDeps = [
          pkgs.autoconf
          pkgs.automake
          pkgs.libtool
        ];

        # Playwright and browser testing tools
        playwrightTools = [
          pkgs.playwright-driver
          pkgs.playwright-driver.browsers
        ];

        # Offline validators for the one-click cloud launcher templates under
        # packaging/cloud-launchers/ (`just validate-cloud-launchers`, run by
        # packaging/cloud-launchers/validate-offline.sh). None of them touches
        # a cloud or needs credentials; `tofu init` downloads provider plugins
        # from the public registry, nothing else needs the network.
        #   * opentofu  - `tofu validate` is the same HCL + provider-schema
        #                 check as `terraform validate`; chosen over nixpkgs
        #                 `terraform`, which is BUSL-licensed (unfree) and has
        #                 no binary-cache build, so it would compile from
        #                 source on every fresh machine.
        #   * cfn-lint  - CloudFormation template linter (aws/cloudformation.yaml);
        #                 only exposed as a python package at this nixpkgs pin.
        #   * bicep     - Bicep compiler (azure/main.bicep -> azuredeploy.json).
        #                 nixpkgs ships the upstream self-contained binary, which
        #                 the binary cache serves, so there is no dotnet build.
        #   * packer    - `packer validate` for digitalocean/packer.pkr.hcl.
        #                 BUSL-licensed (nixpkgs unfree, allowed by this flake's
        #                 `allowUnfree`); not in the binary cache, so the first
        #                 realisation compiles the Go sources.
        #   * cloud-init - its `schema` checker validates the rendered user-data.
        #                 Linux only: nixpkgs builds it against dmidecode, which
        #                 is unavailable on Darwin, so evaluating the dev shell
        #                 there fails outright. The user-data check reports that
        #                 the tool is absent (`validator("cloud-init")`).
        cloudLauncherValidators = [
          pkgs.opentofu
          (pkgs.python3Packages.toPythonApplication pkgs.python3Packages.cfn-lint)
          pkgs.bicep
          pkgs.packer
        ]
        ++ lib.optionals isLinux [ pkgs.cloud-init ];

        # Data processing and query tools
        # JSON, YAML, and other structured data manipulation utilities
        dataProcessingTools = [
          pkgs.jq
        ];

        # Metrics exposition validators: `promtool check metrics` reads the
        # proxy's Prometheus exposition the way the fleet's scraper does
        # (`specs/Remote-LLM-Proxy-Usage-Metrics.md` RUM-T-7,
        # crates/llm-api-proxy/tests/remote_usage_metrics.rs).
        # https://prometheus.io/docs/prometheus/latest/command-line/promtool/
        metricsValidators = [
          # promtool is in the `cli` output, not the server's `out`.
          pkgs.prometheus.cli
        ];

        # Native build tooling for Rust crates needing system libs
        nativeBuildTools = [
          pkgs.pkg-config
          pkgs.openssl
          pkgs.openssl.dev
          pkgs.zlib.dev
        ];
      };

      checks.agent-version-packaging = agentVersionPackagingCheck;

      # The pinned default is not below the declared floor. Evaluates without
      # building any Claude Code, so it is cheap enough for every check run;
      # the assertion on `claude-code-default-package` stops every consumer
      # of the pin too, but only once something evaluates it.
      checks.claude-code-default-floor =
        pkgs.runCommand "claude-code-default-floor-check"
          { message = if claudeCodeDefaultBelowFloor == null then "" else claudeCodeDefaultBelowFloor; }
          ''
            if [ -n "$message" ]; then
              echo "$message" >&2
              exit 1
            fi
            echo "claude-code-default ${agentVersions.claude-code-default} >= claude-code-minimum ${agentVersions.claude-code-minimum}" > "$out"
          '';
    };
}
