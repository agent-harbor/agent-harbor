# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Flake-parts module for the Agent Harbor development shell.
#
# This module defines the devShell using perSystem, following flake-parts conventions.
# Package sets are imported from package-sets/ via config.legacyPackages.

{ inputs, ... }:
{
  perSystem =
    {
      pkgs,
      self',
      inputs',
      config,
      system,
      ...
    }:
    let
      inherit (pkgs.stdenv.hostPlatform) isDarwin isLinux;

      # util-linux's flock(1) alone, for the hook installer's lock (see the
      # file for why not all of util-linux).
      flockOnly = import ./flock-only.nix { inherit pkgs; };

      # Pester 5 for the Windows install script's unit tests under pwsh
      # (tests/install-script-windows); exported as AH_PESTER_MODULE below.
      pester = import ./pester.nix { inherit pkgs; };

      # Use the regular nixpkgs input from nixos-modules for packages that require Swift
      # The current pkgs comes from nixpkgs-unstable which may have versions not in cache
      # See: https://github.com/NixOS/nixpkgs/pull/350674 (mpv Swift requirement)
      nixpkgs-cached = import inputs.nixos-modules.inputs.nixpkgs {
        inherit system;
        config.allowUnfree = true;
      };

      # Override packages to use cached versions
      xcodegen-cached = if isDarwin then nixpkgs-cached.xcodegen else pkgs.xcodegen;
      mpv-cached = if isDarwin then nixpkgs-cached.mpv else pkgs.mpv;

      # Two reviewed upstream nFPM fixes, pinned until the nFPM release that
      # nixpkgs provides carries them:
      # - nFPM <= 2.47.0 leaks Go's directory type bit into APK tar mode
      #   fields for `type: tree` contents, and apk-tools rejects the resulting
      #   GNU/base-256 headers (https://github.com/goreleaser/nfpm/pull/1113);
      # - nFPM < 2.48.0 writes no Arch `optdepend` for `recommends:` or
      #   `suggests:` (https://github.com/goreleaser/nfpm/pull/1131).
      nfpmWithUpstreamFixes = pkgs.nfpm.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ [
          (pkgs.fetchpatch {
            url = "https://github.com/goreleaser/nfpm/commit/0bd3097c0a3c81921c7cbb49527420ebbe8d2612.patch";
            hash = "sha256-jw0RsvNY5TOKVptv2YxUL7ueA3JDJccw3wu+dmdxqc8=";
          })
          # Arch packages carry `recommends:` and `suggests:` as `optdepend`
          # (upstream #1131, released in v2.48.0; nixpkgs has 2.46.3). Every
          # soft dependency is then an Arch optional dependency
          # (specs/Packaging.md § System Dependencies, approved 2026-12-10).
          (pkgs.fetchpatch {
            url = "https://github.com/goreleaser/nfpm/commit/c2b09957b40d5f4391d46b05263b199ad0370dca.patch";
            hash = "sha256-FZSz8yrZFV1QcyDfTBS82CtqZTyJ7vehSl9yo4HHlKE=";
          })
        ];
      });

      # Import package sets from package-sets/
      inherit (config.legacyPackages)
        # From rust-toolchain.nix
        rustToolchain
        rustToolchainNightly # For rustdoc JSON generation (cargo-test-catalog)
        # From python-env.nix
        pythonEnv
        pythonUv
        pythonCompressionLibs
        # From computer-use.nix
        atSpi2Core
        atSpi2CoreWithStoreDbus
        computerUseRuntimes
        # From tools.nix
        aiCodingAgents
        reviewCodingAgents
        terminalTestTools
        videoTools
        guiTestTools
        vaapiSupport
        containerRuntimes
        versionControlSystems
        markdownTools
        formattingTools
        copyPasteDetectors
        cargoTools
        autotoolsBuildDeps
        playwrightTools
        nativeBuildTools
        dataProcessingTools
        metricsValidators
        cloudLauncherValidators
        # Multi-Version-Agent-Compatibility M3: per-version claude-code /
        # codex derivations, keyed by version string, plus a symlinkJoin
        # that exposes bin/{claude,codex}-<ver> alongside the pinned
        # default `claude` / `codex`.
        agentVersions
        claude-code-versions
        codex-versions
        agentVersionSymlinks
        ;

      # Multi-Version-Agent-Compatibility M3: publish the same env vars M2
      # exports on Windows so the M4 test matrix has one source of truth per
      # host. Each value is the semicolon-joined list of Nix store paths for
      # the installed versions; on Linux/macOS the natural shape is the
      # per-version derivation out path (bin/{claude,codex} at its pinned
      # version). Explicit `claude-<ver>` / `codex-<ver>` binaries are also
      # on $PATH via `agentVersionSymlinks` above.
      mkAgentVersionsPathList =
        versionAttrset: versions:
        builtins.concatStringsSep ";" (map (version: "${versionAttrset.${version}}") versions);

      # Interactive shell exports only the claude/codex install lists (as
      # before). The additional rolling-window agents (goose/opencode/gemini/
      # qwen) are NOT force-built at shell entry — realize them on demand via
      # `nix build .#agentVersionMatrix` (or `.#<slug>-versions.<ver>`) and the
      # M4x test-matrix harness will export their AH_INSTALLED_<AGENT>_VERSIONS
      # from that build. Emitting them here would download gigabytes of agent
      # binaries on every `nix develop`.
      agentVersionsEnv = ''
        export AH_INSTALLED_CLAUDE_CODE_VERSIONS="${mkAgentVersionsPathList claude-code-versions agentVersions.claude-code}"
        export AH_INSTALLED_CODEX_VERSIONS="${mkAgentVersionsPathList codex-versions agentVersions.codex}"
      '';

      # Shell function the dev-shell hooks call to install prek's git hook.
      #
      # When Reprobuild owns this checkout's git hooks (`repro hooks ensure
      # --vcs`), its dispatcher is `pre-commit` and prek runs through it as the
      # preserved user hook `pre-commit.repro-local`. Running `prek install`
      # again would shadow the dispatcher — prek moves it aside to
      # `pre-commit.legacy` and runs it in migration mode — so every shell
      # entry would silently undo the managed hook set, and prek would run
      # twice per commit (once directly, once through the moved dispatcher).
      # With the dispatcher present AND prek chained behind it, only prepare
      # the hook environments.
      #
      # "AND prek chained behind it" is load-bearing: `repro hooks ensure`
      # builds the `.repro-local` half by PRESERVING a hook it finds, so in a
      # repository where it ran first there is a dispatcher with nothing
      # chained, and that dispatcher runs no configured hook at all. The
      # `platform` submodule was in exactly that state. The installer tells the
      # two apart (`ah_hooks_manager_is_chained`); this function must not, since
      # the bare branch below cannot.
      #
      # Otherwise `scripts/install-git-hooks.sh` installs prek's shims wrapped
      # so that a hook run outside the dev shell (a terminal without direnv,
      # an IDE) re-enters it: every hook is `language: system` and needs this
      # shell's PATH. The script handles the dispatcher case itself, and it
      # also installs the hooks of every declared submodule that carries its own
      # `.pre-commit-config.yaml` — `platform` — so entering this shell from the
      # repository root covers both. The bare `prek` branches below are only for
      # checkouts that predate the script.
      #
      # A hook that re-entered the shell sets AH_GIT_HOOK_IN_DEV_SHELL. Hooks
      # are not reinstalled from inside a running hook: git is mid-commit or
      # mid-push, and the wrapper being run is one of the files written.
      #
      # The installer also keeps a Reprobuild dispatcher that ANOTHER hook
      # manager displaced (python `pre-commit install` moves it to
      # `pre-commit.legacy`, where prek's install would overwrite it); see
      # "Keeping Reprobuild's dispatchers" in the script. Its stderr is left
      # visible so that a restore, or a hook it refused to touch, is reported.
      prekHookInstaller = ''
        ah_install_prek_hooks() {
          local hook top dir installer
          [ -z "''${AH_GIT_HOOK_IN_DEV_SHELL:-}" ] || return 0
          # A shell without prek (`editor-plugins`, entered by CI) has no hooks
          # to install, so the CI failure below must not fire for it.
          command -v prek >/dev/null 2>&1 || return 0
          top="$(git rev-parse --show-toplevel 2>/dev/null || true)"
          # Walk upward from the work tree for the installer, the same way the
          # shell walks upward for its own root: entered inside the `platform`
          # submodule, the work tree root is the submodule's and the installer
          # lives in the parent checkout. Run from here it installs THIS work
          # tree's hooks, because prek reads the configuration from the working
          # directory.
          installer=
          dir="$top"
          while [ -n "$dir" ] && [ "$dir" != / ]; do
            if [ -x "$dir/scripts/install-git-hooks.sh" ]; then
              installer="$dir/scripts/install-git-hooks.sh"
              break
            fi
            dir="$(dirname "$dir")"
          done
          if [ -n "$installer" ]; then
            # A developer's shell opens whatever the install did; the installer
            # has said what failed on stderr. In CI (GITHUB_ACTIONS: the shell
            # exports CI=1 for everyone) the failure is passed on, and the call
            # sites below end the shell entry with it, so that no job runs
            # without the hooks it is meant to have.
            if [ -n "''${GITHUB_ACTIONS:-}" ]; then
              "$installer" --install-hooks >/dev/null || return
            else
              "$installer" --install-hooks >/dev/null || true
            fi
            return 0
          fi
          hook="$(git rev-parse --git-path hooks/pre-commit 2>/dev/null || true)"
          if [ -n "$hook" ] && grep -q 'reprobuild hook dispatcher' "$hook" 2>/dev/null; then
            prek prepare-hooks >/dev/null 2>&1 || true
          else
            prek install --install-hooks 2>/dev/null || true
          fi
        }
      '';

      # Yarn plugins
      yarnOutdated = pkgs.fetchurl {
        # mskelton's redirect for Yarn v4 bundle
        url = "https://go.mskelton.dev/yarn-outdated/v4";
        sha256 = "1bhcl1sb8y7x29iy40v2gs23jkw6hyhqc3a3wbcq559jzmfqh49y";
      };

      # TLA+ Tools jar for the Agent Session Supervision formal model
      # suite (crates/ah-session-supervision). Pinned to the exact
      # release the model runner hash-verifies before use: keep the
      # version and hash in sync with TLA2TOOLS_VERSION /
      # TLA2TOOLS_SHA256 in
      # crates/ah-session-supervision/src/model_check.rs. The pin is
      # asserted by test_session_supervision_tlc_model_and_negative_controls.
      tla2toolsJar = pkgs.fetchurl {
        url = "https://github.com/tlaplus/tlaplus/releases/download/v1.7.2/tla2tools.jar";
        hash = "sha256-+hhUPkTtWXSoW9LGDA3BZiCuEXaA6o5pPSaRmZ7ZCyI=";
      };

      # Common packages for all systems
      commonPackages =
        computerUseRuntimes
        ++ reviewCodingAgents
        ++ (pkgs.lib.subtractLists reviewCodingAgents aiCodingAgents)
        ++ versionControlSystems
        ++ markdownTools
        ++ formattingTools
        ++ copyPasteDetectors
        ++ cargoTools
        ++ autotoolsBuildDeps
        ++ playwrightTools
        ++ nativeBuildTools
        ++ dataProcessingTools
        ++ metricsValidators
        ++ cloudLauncherValidators
        ++ pythonCompressionLibs
        ++ [
          rustToolchain
          rustToolchainNightly
          pythonEnv
          pythonUv
          pkgs.just
          pkgs.nodejs # for npx-based docson helper
          pkgs.yarn-berry # Yarn PnP package manager
          pkgs.noto-fonts
          pkgs.cacert

          # Headless JRE for the TLA+ model checker (TLC) run by the
          # session-supervision TLC test. The pinned tools
          # jar itself is `tla2toolsJar` above, exported as
          # AH_TLA2TOOLS_JAR by the shell hook below.
          pkgs.jre_headless

          # gosti (`vm-harness`) — the VM backend library the Rust
          # `GostiOrchestrator` binding drives. Its package also ships
          # `vm-harness-fixture` (the real CLI on gosti's deterministic mock
          # backend), which the hermetic `t_ah_creates_vm_via_gosti` gate
          # runs against. Pinned by the `vm-harness` flake input.
          inputs'.vm-harness.packages.default

          # GuiAssert — the desktop substrate the Rust binding
          # `crates/ah-desktop-guiassert` drives (the `ah desktop` default on
          # Linux; `--substrate guiassert` elsewhere). `guiassert` is the
          # production CLI; `guiassert-fixture` is the same CLI on GuiAssert's
          # deterministic fixture backend, which `just test-guiassert-binding`
          # runs against. Pinned by the `guiassert` flake input.
          inputs'.guiassert.packages.guiassert
          inputs'.guiassert.packages.guiassert-fixture

          # `repro` — Reprobuild, at the organisation's pin
          # (metacraft-github-actions `pins/reprobuild.json`; see the
          # `metacraft-github-actions` input). The Reprobuild project
          # materializer (`crates/ah-reprobuild-materializer`, WA2b) runs it,
          # and its tests use this one: `ws projects resolve --at`, `ws
          # restore` and the clone-object policies need 0.2.13 or newer, and
          # the `repro` on a developer's PATH is whatever they installed.
          (builtins.getFlake inputs.metacraft-github-actions.pins.reprobuild.flakeRef)
          .packages.${system}.${inputs.metacraft-github-actions.pins.reprobuild.attrs.repro}

          # Server management utilities for test orchestration
          pkgs.netcat # For port checking (nc command)
          pkgs.procps # For process management (pgrep, kill, etc.)
          pkgs.which # For command lookup (cargo-test-catalog Y004 rule)
          pkgs.process-compose # Process orchestration for API testing
          pkgs.gawk # For awk in CI scripts (collect-size-metrics.sh)
          # `ah-background-proc`'s takeover tests build a three-level process
          # tree out of `perl` -- its helper reads "macOS ships
          # /usr/bin/perl; the dev shell's is on PATH first", which assumed a
          # `perl` here that was never added. macOS passed on its system one
          # and the NixOS runners failed five tests with
          # `spawn the perl tree: ... NotFound`. In `commonPackages` rather
          # than `linuxPackages` so both platforms run the same interpreter,
          # which is what that comment describes.
          pkgs.perl

          # Terminal recording and sharing
          pkgs.asciinema # Terminal session recorder
          pkgs.fzf
          pkgs.sqlite # For examining the databases of Cursor and VS Code

          # Multi-Version-Agent-Compatibility M3: per-version binary
          # symlinks (bin/{claude,codex}-<ver>) so the M4 test matrix can
          # invoke each pinned version explicitly, in addition to the
          # unversioned `claude` / `codex` provided by `reviewCodingAgents`
          # (pinned to the "current" default version for interactive use).
          agentVersionSymlinks

          # Local-Docs: docset generation and querying tools (M0)
          pkgs.dasht # CLI docset query tool (queries Dash/Zeal docsets via SQLite)
          pkgs.cargo-docset # Rust docset generator (wraps cargo doc)
          pkgs.dashing # Universal HTML-to-docset converter (CSS selector-based, Go)
          pkgs.w3m # Terminal HTML viewer (used by dasht for formatted output)
          pkgs.pandoc # Document converter (man pages → HTML for docset generation)
          self'.packages.doc2dash # Sphinx/intersphinx to Dash docset converter (PyPI, M1)

          # Google Repo tool for managing vendored dependencies
          # Used by `just sync-vendor-deps` to clone repos from .repo-manifest.xml
          pkgs.git-repo

          # PostgreSQL for multi-tenant development mode
          pkgs.postgresql_16 # PostgreSQL server and client tools

          # Email-Channel M1: Mailpit is a single Go binary that
          # provides a real SMTP listener + HTTP API for the
          # Email-Channel integration tests in
          # `crates/ah-rest-server/tests/email_m1.rs`.  The fixture
          # spawns it as a subprocess; tests panic with a clear
          # install hint if the binary is missing from PATH.
          pkgs.mailpit
          ergochatForDevShell

          # Matrix-Channel M1: dendrite is a Go-based Matrix homeserver
          # used by the DendriteFixture test helper in
          # `crates/ah-rest-server/tests/matrix_fixtures/`.  The fixture
          # spawns it as a subprocess (real Matrix in tests — no
          # MockMatrixApiClient); tests panic with a clear install hint
          # if the binary is missing from PATH.  generate-keys +
          # generate-config from the same package are used by the
          # fixture to seed the per-test tempdir.
          #
          # Attribute is `pkgs.dendrite` (the binary the test fixture
          # invokes is `dendrite`); the package's pname is
          # `matrix-dendrite` but that is NOT a top-level attribute.
          pkgs.dendrite

          # Identity provider testing services (M3: Vault, M6: SPIRE)
          pkgs.spire # SPIFFE Runtime Environment for SVID provisioning

          # ASCII art tools for logo conversion
          pkgs.chafa

          # Prek: Rust-based pre-commit alternative for fast hook execution
          # https://github.com/j178/prek
          pkgs.prek
          # flock(1), which scripts/install-git-hooks.sh prefers for its install
          # lock; macOS has none of its own.
          flockOnly

          # Filesystem testing
          self'.packages.pjdfstest # POSIX filesystem test suite for FUSE testing

          # oq, the Org query/schema CLI. The TypeScript milestone parser
          # (`js-libs/milestones-file`) and the Manager Journal helpers
          # (`packages/workflow-sdk/src/manager-journal.ts`) run it as a
          # subprocess and resolve it from PATH (or `AH_OQ_BIN`); built from
          # the revision Cargo.lock pins for `org-query` (nix/packages.nix).
          self'.packages.oq

          # libclang for whisper-rs-sys (ah-voice local-whisper feature)
          # The whisper-rs crate uses bindgen which needs libclang to generate
          # Rust FFI bindings from whisper.cpp C headers.
          pkgs.llvmPackages.libclang
          # And cmake, which the same crate shells out to for whisper.cpp
          # itself -- `ah-cli/Cargo.toml` says so ("whisper.cpp via whisper-rs
          # needs CMake + libclang") and only half of that was ever declared
          # here. The missing half was invisible on a developer machine,
          # because `cmake` is a common thing to have in a user profile
          # (`~/.nix-profile/bin/cmake` on the author's Mac), and invisible in
          # CI for as long as the bindgen step failed first and never reached
          # it. With `8d1fa25a85` fixing bindgen, the clippy hook's
          # `--all-features` build got one step further and stopped on
          # `failed to execute command: No such file or directory ... is
          # `cmake` not installed?` -- 2026-10-30, run 41032450004.
          pkgs.cmake
          pkgs.onnxruntime
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.vault # HashiCorp Vault for PKI secrets engine tests
          # lsof(8), so the cargo-target tests can run the lsof holder backend
          # of scripts/lib/cargo-target-holders.sh -- the one macOS uses --
          # on Linux too (AH_CARGO_TARGET_HOLDERS=lsof). macOS has its own
          # /usr/sbin/lsof, which is the one the backend is written against.
          pkgs.lsof
        ];

      # IRC-Channel M1: ergo is a modern Go-based IRC server used by the
      # ErgoFixture test helper in
      # `crates/ah-rest-server/tests/irc_fixtures/`.  Mirrors the Mailpit
      # pattern: the fixture spawns ergo as a subprocess; tests panic
      # with a clear install hint if the binary is missing from PATH.
      #
      # nixpkgs declares `meta.platforms = [ *-linux ]` for ergochat and
      # one of its history tests fails when run during the build phase on
      # darwin, but the resulting binary works fine. Override with
      # `doCheck = false` so we ship it in the macOS shell too — the IRC
      # tests need the binary at runtime, not the upstream test suite.
      ergochatForDevShell =
        if isDarwin then
          pkgs.ergochat.overrideAttrs (old: {
            doCheck = false;
            meta = old.meta // {
              platforms = pkgs.lib.platforms.unix;
            };
          })
        else
          pkgs.ergochat;

      # Linux-specific packages
      linuxPackages = pkgs.lib.optionals isLinux (
        containerRuntimes
        ++ vaapiSupport
        ++ [
          # Use Chromium on Linux for mermaid-cli's Puppeteer
          pkgs.chromium
          # OCR engine for YAML automation
          pkgs.tesseract
          # Linux-only filesystem utilities for snapshot functionality
          pkgs.btrfs-progs # Btrfs utilities for subvolume snapshots
          # QEMU VM sessions create NoCloud seed ISOs for cloud-init.
          pkgs.cloud-utils # cloud-localds
          pkgs.patchelf # Verify the packaged Background Process ELF closure.
          # Isolated AppImage acceptance: a private headless Sway session uses
          # Waybar's real StatusNotifier host, with no operator desktop involved.
          pkgs.waybar
          pkgs.appimage-run
          pkgs.xkeyboard-config # Data used by the portable GTK/Winit keymap check.
          pkgs.libxkbcommon
          pkgs.libxkbcommon.dev
          # Only expose the static multi-call binary for empty-root tests.
          # BusyBox's applet links must not shadow real dpkg-deb/coreutils in
          # the build environment (notably electron-builder's package tools).
          # dash: Debian's and Ubuntu's /bin/sh, under which the served install
          # script must run (`curl ... | sh`, tests/install-script-*-test).
          pkgs.dash
          (pkgs.runCommand "ah-background-test-shell" { } ''
            mkdir -p "$out/bin"
            ln -s ${pkgs.pkgsStatic.busybox}/bin/busybox "$out/bin/busybox"
          '')
          pkgs.qemu # qemu-system-*, qemu-img
          # The guest-session runtime (Batch K2c-2) runs each guest's QEMU in
          # a network namespace of its own made by `pasta`.
          pkgs.passt
          pkgs.openssh # ssh, scp, ssh-keygen
          # System monitoring tools for performance tests
          pkgs.procps # ps, top, etc. for memory monitoring
          # `ip`, for the loopback interface inside a sandbox's network
          # namespace. `ah-delegated-agent-session`'s native sandbox refuses
          # to run a command when it cannot honour the requested network
          # setup -- "ip (iproute2), needed to bring up the sandbox's
          # loopback interface not found on PATH" -- which is the right
          # behaviour and failed all seven `sandbox::linux_native_tests` on
          # the CI runners, where nothing else put `ip` on PATH.
          pkgs.iproute2
          # TODO: it should be possible to enable mitmproxy on macOS, but there
          #       is a wrong definition in the upstream derivations at the moment
          #      (this was broken in a flake update in December 2025; Recheck on the next update)
          # MITM proxy for inspecting HTTPS traffic
          pkgs.mitmproxy
          # ALSA audio library (required by alsa-sys crate for whisper/voice features)
          pkgs.alsa-lib
          # Piper CLI for local TTS integration tests and NixOS-compatible runtime use.
          pkgs.piper-tts
          # Native libraries linked by Slint's Skia renderer for the Tier-1 launcher.
          pkgs.fontconfig
          pkgs.fontconfig.dev
          pkgs.freetype
          pkgs.freetype.dev
          # Native libraries required when the reserved Tier-1 tray feature is
          # built by all-features lint hooks.
          pkgs.gobject-introspection
          pkgs.gtk3
          pkgs.gtk3.dev
          pkgs.gtk4
          pkgs.gtk4.dev
          pkgs.libappindicator-gtk3
          pkgs.libappindicator-gtk3.dev
          # Seccomp library for sandboxing functionality
          pkgs.libseccomp # Required for seccomp-based sandboxing
          pkgs.pkg-config # Required for libseccomp-sys to find libseccomp
          # TPM 2.0 sealing unlock backend (ah-vault `tpm` feature).
          # tss-esapi-sys links the tss2-sys/tss2-esys system libraries via
          # pkg-config; the pre-commit `clippy --all-features` hook activates the
          # `tpm` feature, so these must be present for every Rust commit. swtpm +
          # tpm2-tools provide a software TPM for the seal/unseal integration test.
          pkgs.tpm2-tss # tss2-sys.pc / tss2-esys.pc for tss-esapi-sys
          pkgs.swtpm # software TPM 2.0 for headless seal/unseal tests
          pkgs.tpm2-tools # tpm2_* CLI utilities for TPM test setup
          # User-mode networking for sandboxed processes
          pkgs.slirp4netns # Required for --allow-network in sandbox
          # Sandbox runtime for workspace isolation tests
          pkgs.firejail # firejail binary for firejail sandbox mode
          # Linux package repository tools (for build-*-repo.sh scripts)
          pkgs.reprepro # APT repository management
          pkgs.createrepo_c # YUM/DNF repository management
          pkgs.apk-tools # Alpine APK repository management (apk index command)
          pkgs.pacman # Arch Linux repository management (repo-add command)
          pkgs.rclone # Cloud storage sync (for Cloudflare R2 uploads)
          # osslsigncode verifies the Windows MSIs' Authenticode signatures on
          # Linux before the release publishes them, and openssl makes the test
          # certificates of its test (scripts/verify-windows-msi-authenticode.sh)
          pkgs.osslsigncode
          pkgs.openssl.bin
          pkgs.p7zip # 7za for electron-builder (ELECTRON_BUILDER_7ZIP_PATH in the Linux recipes; its own 7-Zip is dynamically linked)
          pkgs.fpm # Ruby-based packaging tool for electron-builder (USE_SYSTEM_FPM=true avoids dynamically linked fpm)
          pkgs.rpm # rpmbuild for creating .rpm packages (required by fpm when building RPMs)
          pkgs.cpio # For extracting .rpm packages (rpm2cpio | cpio)
          pkgs.libarchive # Provides bsdtar for reliable RPM/tar extraction (used by verify-package-deps.sh)
          pkgs.zstd # For extracting Arch .pkg.tar.zst packages
          pkgs.squashfsTools # unsquashfs/mksquashfs for the AppImage tests (electron-builder takes mksquashfs from our toolset, nix/appimage-runtime.nix)
          # M17: nfpm for lightweight deb/rpm packaging from portable binaries
          nfpmWithUpstreamFixes # Packaging tool for creating .deb/.rpm/.apk files
          # dpkg for post-processing bundled .deb packages (adding symlinks)
          pkgs.dpkg # Provides dpkg-deb for extracting/repacking .deb files
          # pwsh runs the Windows release scripts' regression tests on Linux
          # (tests/assert-webui-ps1-test)
          pkgs.powershell
          # Local-Docs: Linux-only docset tools (M0)
          pkgs.zeal # Offline documentation browser (Qt-based, requires GUI)
          pkgs.man-pages # Linux man pages source (sections 2, 3, 7 for syscall docs)
        ]
      );

      # macOS-specific packages
      #
      # EXTERNAL DEPENDENCY: macFUSE (not nix-managed)
      # For FUSE host builds on macOS, macFUSE must be installed separately:
      #   - Install from: https://osxfuse.github.io/
      #   - Or via Homebrew: brew install macfuse
      # macFUSE requires a kernel extension which cannot be managed through nix
      # due to macOS security requirements (kext approval in System Settings).
      #
      darwinPackages = pkgs.lib.optionals isDarwin [
        # Nix-managed Apple SDK 15 (Sequoia). Adding this to the shell
        # gives `cc -isysroot ...` a working sysroot AND — combined
        # with the `DEVELOPER_DIR` export in `exportDarwinEnvVars` —
        # lets `xcrun --sdk macosx --show-sdk-path` succeed without
        # depending on `/Applications/Xcode.app` being installed.
        # cc-rs probes xcrun on every build script; without the SDK
        # being discoverable cargo prints a noisy
        # "failed running xcrun … to find MacOSX.sdk" warning on
        # every compilation.  SC23 B4.
        pkgs.apple-sdk_15
        # Note: We still rely on system-installed Xcode tooling
        # (swift, xcodebuild) for the Electron / FSKit signing flow.
        # The DEVELOPER_DIR export below resolves to the Nix SDK for
        # `xcrun --sdk macosx --show-sdk-path` while the system tools
        # remain visible via /usr/bin in PATH.

        # macOS 15 ships no `/usr/lib/libbz2` stub -- the library lives in
        # the dyld shared cache -- and `apple-sdk_15` above carries no
        # `libbz2.tbd` either, so `-lbz2` cannot be resolved from the SDK.
        # `sherpa-onnx-sys`'s build script links the `bzip2` crate (it
        # unpacks a `.tar.bz2`), so every build or lint whose package
        # selection reaches `ah-voice` with `--all-features` -- which the
        # pre-commit clippy hook uses on a macOS host that has macFUSE --
        # died in `ld: library not found for -lbz2` while compiling that
        # build script, before any of the crate's own code. With the library
        # here the build script links, runs and needs no download (the Nix
        # `onnxruntime` it finds is already on the rpath), and
        # `cargo check -p ah-voice --features sherpa-onnx-runtime` is clean.
        pkgs.bzip2

        # macOS-specific tools
        pkgs.lima # Linux virtual machines on macOS
        # Xcode project generation (uses cached version to avoid building Swift)
        xcodegen-cached
        # Provide a reproducible Chrome for Puppeteer on macOS (unfree)
        pkgs.google-chrome
        # rcodesign: Rust-based Apple code signing tool that works without the
        # macOS keychain. Used on CI (nix-darwin self-hosted runners) where the
        # Security framework's codesign binary cannot reliably access keychain
        # identities due to missing GUI session context.
        # Reference: https://gregoryszorc.com/docs/apple-codesign/stable/
        pkgs.rcodesign
        # The tart guest drivers log into the VM over ssh with a password,
        # because a freshly built guest has no key installed yet. Both
        # `nix/vm-recipes/macos-executor/ci-macos-executor-suites.sh` and
        # `build-macos-executor-image.sh` refuse to start without it, and
        # that recipe's README names it as something the dev shell supplies.
        # It never was: `Live guest suites` failed with "sshpass is not
        # installed (it is in the dev shell)" after `just` and `tart` had
        # both resolved, so the shell was active and only this was missing.
        pkgs.sshpass
      ];

      # Override videoTools to use cached mpv on Darwin
      videoToolsOverride =
        if isDarwin then
          # Use cached mpv on Darwin to avoid building Swift
          [
            pkgs.ffmpeg
            mpv-cached
          ]
        else
          videoTools;

      # Core development packages — used by the lean devShell (.#lean).
      # Excludes terminal emulators, text editors, video tools, and GUI test
      # tools for faster shell startup. Some tests may fail in this environment.
      corePackages = commonPackages ++ linuxPackages ++ darwinPackages;

      # All packages combined — used by the default devShell.
      # Includes terminal test tools (editors, emulators, multiplexers),
      # video recording tools, and GUI test tools needed to run the full test suite.
      allPackages = corePackages ++ terminalTestTools ++ videoToolsOverride ++ guiTestTools;

      # CI/test-capable devShell used by project VM and devcontainer
      # starting-points. It intentionally matches the default package set for
      # now: review agents are expected to create regression tests for any
      # confirmed issue, so this shell must be able to run every project test.
      # Keeping a named .#ci shell gives us a stable selector if we later prove
      # that a smaller package set still preserves full test coverage.
      ciPackages = allPackages;

      # Dynamically detect Chromium revision from playwright-driver.browsers
      # This prevents hardcoded revision numbers from going stale when nixpkgs is updated.
      # The playwright-driver.browsers package contains symlinks like "chromium-1169/" where
      # 1169 is the browser revision. We extract this at runtime to set the correct paths.
      detectChromiumRevision = ''
        # Detect chromium revision dynamically from playwright-driver.browsers directory
        CHROMIUM_DIR=$(ls -d ${pkgs.playwright-driver.browsers}/chromium-* 2>/dev/null | head -1)
        if [ -z "$CHROMIUM_DIR" ]; then
          echo "WARNING: Could not detect Chromium revision in playwright-driver.browsers" >&2
          return 1
        fi
        CHROMIUM_REV=$(basename "$CHROMIUM_DIR" | sed 's/chromium-//')
        export PLAYWRIGHT_CHROMIUM_REVISION="$CHROMIUM_REV"
      '';

      # Minimal shell for hook installation only.
      # This intentionally avoids heavy platform-specific runtime deps from the default shell.
      # Uses prek (Rust-based pre-commit alternative) for fast hook execution.
      hooksPackages = [
        pkgs.git
        pkgs.prek
      ];

      # Runtime libraries needed by npm-installed Electron binary on NixOS.
      # Electron bundles Chromium which expects these in standard FHS paths.
      electronRuntimeLibs = pkgs.lib.makeLibraryPath [
        pkgs.glib
        pkgs.nss
        pkgs.nspr
        pkgs.dbus
        pkgs.atk
        pkgs.at-spi2-atk
        pkgs.cups
        pkgs.libdrm
        pkgs.gtk3
        pkgs.pango
        pkgs.cairo
        pkgs.xorg.libX11
        pkgs.xorg.libXcomposite
        pkgs.xorg.libXdamage
        pkgs.xorg.libXext
        pkgs.xorg.libXfixes
        pkgs.xorg.libXcursor
        pkgs.xorg.libXi
        pkgs.xorg.libXrandr
        pkgs.mesa
        pkgs.libgbm
        pkgs.expat
        pkgs.xorg.libxcb
        pkgs.libxkbcommon
        pkgs.alsa-lib
        atSpi2Core
        pkgs.systemd
      ];

      # Platform-specific shell hook additions
      exportLinuxEnvVars =
        if isLinux then
          ''
            ${detectChromiumRevision}
            # The Pester module the Windows install script's unit tests
            # import (just test-install-script-windows-unit; nix/pester.nix).
            export AH_PESTER_MODULE="${pester}/Pester.psd1"
            export PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH="${pkgs.playwright-driver.browsers}/chromium-$CHROMIUM_REV/chrome-linux64/chrome"
            export PLAYWRIGHT_CHROMIUM_EXECUTABLE="${pkgs.playwright-driver.browsers}/chromium-$CHROMIUM_REV/chrome-linux64/chrome"
            export PUPPETEER_EXECUTABLE_PATH="${pkgs.chromium}/bin/chromium"
            unset GTK_A11Y
            unset NO_AT_BRIDGE
            export PATH="${atSpi2CoreWithStoreDbus}/libexec:$PATH"
            export XDG_DATA_DIRS="${atSpi2CoreWithStoreDbus}/share:''${XDG_DATA_DIRS:-}"
            # VAAPI driver path for hardware video encoding (used by wl-screenrec and other tools).
            # Intel driver is x86_64-only; the `if` keeps `intel-media-driver` unevaluated on aarch64.
            ${
              if pkgs.stdenv.hostPlatform.isx86_64 then
                "export LIBVA_DRIVERS_PATH=\"${pkgs.intel-media-driver}/lib/dri\""
              else
                ""
            }
            # Mesa + libglvnd for software OpenGL (llvmpipe) in headless Xvfb testing.
            # Kitty requires OpenGL 3.1 with GLX — mesa provides this via LIBGL_ALWAYS_SOFTWARE=1.
            export LIBGL_DRIVERS_PATH="${pkgs.mesa.drivers}/lib/dri"
            export GI_TYPELIB_PATH="${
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
            if [ -e /etc/NIXOS ]; then
              export LD_LIBRARY_PATH="${electronRuntimeLibs}:${pkgs.mesa.drivers}/lib:${pkgs.libglvnd}/lib:''${LD_LIBRARY_PATH:-}"
            fi
          ''
        else
          "";

      exportDarwinEnvVars =
        if isDarwin then
          ''
            # SC23 B4: point `xcrun --sdk macosx` at the Nix-managed
            # apple-sdk_15 derivation included in darwinPackages.  The
            # SDK ships with the standard Xcode-style layout
            # (Platforms/MacOSX.platform/Developer/SDKs/MacOSX*.sdk),
            # so setting DEVELOPER_DIR to its prefix is enough for
            # `xcrun` to resolve `--sdk macosx`.  cc-rs uses this on
            # every build to embed an SDK version into the linked
            # binary; without it cargo prints "unable to find sdk:
            # 'macosx'" on every compile.
            #
            # DEVELOPER_DIR is load-bearing for far more than `xcrun`,
            # and SDKROOT cannot stand in for it.  The Nix cc-wrapper's
            # nix-support/darwin-sdk-setup.bash *derives* SDKROOT from
            # DEVELOPER_DIR on every `cc`/`clang` invocation
            # (SDKROOT="$DEVELOPER_DIR/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk"),
            # overwriting whatever the caller set.  So this variable —
            # not SDKROOT — decides the sysroot of every compile and
            # link in the workspace.  Measured with cc-rs 1.2.63,
            # reading the SDK the linker stamps into the Mach-O
            # (LC_BUILD_VERSION sdk):
            #
            #   DEVELOPER_DIR=<nix>,  SDKROOT=<nix>    -> 15.5  (this)
            #   DEVELOPER_DIR=<Xcode>,SDKROOT=<nix>    -> 26.2
            #   DEVELOPER_DIR unset,  SDKROOT=<nix>    -> 14.4
            #   both unset                             -> 14.4 + the
            #                                             "unable to
            #                                             find sdk"
            #                                             message
            #
            # 14.4 is the wrapper's own hardcoded default, so dropping
            # DEVELOPER_DIR loses the pin just as surely as repointing
            # it at Xcode does.  It therefore stays on the Nix SDK, and
            # Xcode tooling is given the real toolchain per-invocation
            # instead (below).  nixpkgs' own apple-sdk_15 setup hook
            # already exports the same two values; these lines keep the
            # intent explicit.
            export DEVELOPER_DIR="${pkgs.apple-sdk_15}"
            export SDKROOT="${pkgs.apple-sdk_15}/Platforms/MacOSX.platform/Developer/SDKs/MacOSX${pkgs.apple-sdk_15.version}.sdk"

            # Ensure macOS system tools (swift, codesign, xcodebuild,
            # etc.) are still available. The devshell uses
            # system-installed Xcode (see comment in darwinPackages
            # above), but nix-darwin shells don't include /usr/bin in
            # PATH by default. This is critical for CI runners where
            # the daemon user has a minimal PATH.
            if [[ ":$PATH:" != *":/usr/bin:"* ]]; then
              export PATH="$PATH:/usr/bin"
            fi

            # Xcode-driven tooling needs a DEVELOPER_DIR that holds a
            # *toolchain*, which the SDK-only apple-sdk_15 does not.
            # /usr/bin/xcodebuild is just an `xcode-select` shim, so
            # with the Nix SDK selected it reports "tool 'xcodebuild'
            # not found" and every Xcode recipe — plus Appium's Mac2
            # driver, which builds and runs the WebDriverAgentMac
            # XCTest bundle through `xcodebuild` — is unusable.
            #
            # Resolve the system Xcode once here and publish it as
            # AH_XCODE_DEVELOPER_DIR, the same shell-entry-cached
            # pattern as AH_TEST_FUSE_UNAVAILABLE.  dev-bin/xcodebuild
            # and nix/package-sets/appium-launcher.sh consume it and
            # apply it to their own process only, so the ambient
            # DEVELOPER_DIR/SDKROOT above keep cargo on the Nix SDK.
            # Note `xcode-select -p` echoes $DEVELOPER_DIR, so the
            # probe must run with it unset — see
            # scripts/lib/system-xcode.sh.
            if [ -f "$_ah_repo_root/scripts/lib/system-xcode.sh" ]; then
              . "$_ah_repo_root/scripts/lib/system-xcode.sh"
              if ! ah_detect_system_xcode; then
                echo "ℹ️  No Xcode toolchain found (Command Line Tools ship no xcodebuild)."
                echo "    Xcode recipes and Appium Mac2 sessions will fail; install Xcode or set"
                echo "    AH_XCODE_DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer."
              fi
            fi
            ${detectChromiumRevision}

            # Detect the platform-specific chrome directory (chrome-mac-arm64, chrome-mac, chrome-mac-x64)
            # NOTE: We do NOT set PLAYWRIGHT_CHROMIUM_EXECUTABLE on macOS because
            # the full "Google Chrome for Testing" binary crashes with SIGBUS on
            # Apple Silicon (BUS_ADRALN at 0xbad4007). Instead, we let Playwright
            # discover and use chrome-headless-shell from PLAYWRIGHT_BROWSERS_PATH,
            # which works correctly. The headless shell is the default for headless
            # mode since Playwright 1.49+ anyway.
            # See: https://github.com/microsoft/playwright/issues/33566
            CHROME_MAC_DIR=$(ls -d ${pkgs.playwright-driver.browsers}/chromium-$CHROMIUM_REV/chrome-mac* 2>/dev/null | head -1)
            if [ -z "$CHROME_MAC_DIR" ]; then
              echo "WARNING: Could not detect chrome-mac directory in playwright-driver.browsers" >&2
            fi
            export PUPPETEER_EXECUTABLE_PATH="${pkgs.google-chrome}/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"

            # SIP-safe sandbox tools for DYLD_INSERT_LIBRARIES injection
            # macOS SIP (System Integrity Protection) strips DYLD_INSERT_LIBRARIES from
            # binaries under /bin, /usr/bin, etc. This directory provides Nix-compiled
            # equivalents that don't have this limitation.
            export AH_SANDBOX_TOOLS_DIR="${self'.packages.sandbox-tools}"

            # Point CMake at the Nix-provided Apple SDK so FindThreads and other
            # platform checks link against the same SDK the Nix clang uses.
            # Without this, CMake auto-detects the Xcode SDK (e.g. MacOSX26.4.sdk)
            # but the Nix linker only knows the Nix SDK paths, causing "Could NOT
            # find Threads" and similar link failures in crates like whisper-rs-sys.
            NIX_SYSROOT=$(clang -### -x c /dev/null 2>&1 | tr ' ' '\n' | grep -A1 '^"-isysroot"$' | tail -1 | tr -d '"')
            if [ -n "$NIX_SYSROOT" ] && [ -d "$NIX_SYSROOT" ]; then
              export CMAKE_OSX_SYSROOT="$NIX_SYSROOT"
            fi

            # Include macFUSE's pkg-config path for FUSE host builds
            # macFUSE is an external dependency (kernel extension) that can't be nix-managed
            # Note: nix's pkg-config wrapper uses PKG_CONFIG_PATH_FOR_TARGET, not PKG_CONFIG_PATH
            export PKG_CONFIG_PATH="/usr/local/lib/pkgconfig''${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
            export PKG_CONFIG_PATH_FOR_TARGET="/usr/local/lib/pkgconfig''${PKG_CONFIG_PATH_FOR_TARGET:+:$PKG_CONFIG_PATH_FOR_TARGET}"
          ''
        else
          "";

      # Shell hook builder for development shells.
      # Takes a variant name (e.g., "development environment", "full development
      # environment") for the startup message. All devShells share the same
      # environment configuration — only the package set differs.
      mkDevShellHook = variant: ''
        ${prekHookInstaller}
        # Keep Cargo's build output and registry cache OUT of the worktree.
        # A 186 GB in-tree target/ (plus a 55k-file .cargo-home) makes
        # file-scanning agents (e.g. `agy`) choke on startup and makes
        # concurrent worktrees fight over one target/. So:
        #   * CARGO_TARGET_DIR defaults to per-worktree, keyed by the same
        #     scheme as ah's workspace_id (first 16 hex of sha256 of the
        #     canonical path).
        #   * CARGO_HOME is a single shared cache (cargo file-locks it safely),
        #     which also saves disk and avoids re-downloading crates per tree.
        # Both honor a pre-set value (e.g. from .env) so contributors can opt out.
        # Walk upward instead of treating $PWD as the root: `nix develop` may be
        # entered from a nested directory, including inside the platform
        # submodule. Canonicalization also gives one salt for symlinked paths.
        _ah_repo_root="$(pwd -P)"
        while [[ "$_ah_repo_root" != / && ! -x "$_ah_repo_root/scripts/rustc-workspace-wrapper.sh" ]]; do
          _ah_repo_root="$(dirname "$_ah_repo_root")"
        done
        if [[ ! -x "$_ah_repo_root/scripts/rustc-workspace-wrapper.sh" ]]; then
          echo "ERROR: enter the Agent Harbor dev shell from inside its checkout; workspace compiler wrapper not found from $PWD" >&2
          exit 1
        fi

        # Mark WHICH checkout's dev shell this is, so the `dev-bin/just` and
        # `scripts/nix-env.sh` launchers can tell "this project's shell is
        # already active" (stay out of `nix develop`) from "some OTHER
        # workspace's Nix shell leaked in" (IN_NIX_SHELL is set but this
        # checkout's CARGO_TARGET_DIR/PATH are not, so they must re-enter).
        # Keying those launchers on a bare IN_NIX_SHELL made a host-home launch
        # from a foreign Nix shell build cold -- see
        # issues/2026-10-29-dev-shell-launchers-trust-any-in-nix-shell-...
        export AH_DEV_SHELL_ROOT="$_ah_repo_root"

        _ah_ws_id="$(printf '%s' "$_ah_repo_root" | sha256sum | cut -c1-16)"
        export CARGO_TARGET_DIR="''${CARGO_TARGET_DIR:-''${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/$_ah_ws_id}"
        export CARGO_HOME="''${CARGO_HOME:-''${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-home}"
        mkdir -p "$CARGO_TARGET_DIR" "$CARGO_HOME"
        # Record which checkout this target dir belongs to, so the LRU sweep
        # can hold it while the checkout's git is in use (CTL-AREQ10): an
        # agent session between two commands has no process in its target
        # dir. Only for a dir named after this checkout's id (`<id>`,
        # `<id>-*`; the sweep checks the hash), and written only when it
        # changes, since a new file counts as a write to the dir.
        case "$(basename "$CARGO_TARGET_DIR")" in
        "$_ah_ws_id" | "$_ah_ws_id"-*)
          if [[ "$(cat "$CARGO_TARGET_DIR/.ah-checkout" 2>/dev/null)" != "$_ah_repo_root" ]]; then
            { printf '%s\n' "$_ah_repo_root" >"$CARGO_TARGET_DIR/.ah-checkout"; } 2>/dev/null || true
          fi
          ;;
        esac

        # Bound the shared cargo-target root: evict whole target dirs, least
        # recently built first, until the root is under its cap and /home has
        # its free-space floor, never one a live process holds and never this
        # shell's own. Detached, niced, at most hourly (5 min below the floor),
        # one at a time; it logs to <root>/.lru-sweep/sweep.log and never
        # delays the shell. Without it the root reached 2.5 TB of a 2.9 TB
        # /home in 74 dirs. CI runners sweep from their workflows instead, and
        # AH_CARGO_TARGET_LRU=0 opts out. See
        # docs/contributors/Cargo-Target-Disk-Policy.md § 6.
        # The CI test is GITHUB_ACTIONS, not CI: a package setup hook in this
        # shell (hypothesis's) exports CI=1 into every dev shell, so `CI` is
        # set here on every host and a CI-gated sweep would never run.
        # The same gate prunes this shell's own target dir inside: LRU Cargo
        # units down to a per-profile cap, never one used within the hour, by
        # a running suite, or held (§ 7; detached, at most hourly, logs to
        # <target>/.unit-prune/prune.log). scripts/run-test-suite.sh runs it
        # around every suite as well. The sweep also evicts every dir nobody
        # has built in 3 days (--max-idle-days, CTL-AREQ6), the same rule the
        # scheduled scripts/prune-cargo-target-root.sh applies, so a host
        # without the timer still loses its dead dirs whenever a shell opens.
        if [[ -z "''${GITHUB_ACTIONS:-}" && "''${AH_CARGO_TARGET_LRU:-1}" != 0 ]]; then
          "$_ah_repo_root/scripts/sweep-cargo-target-lru.sh" --background --max-idle-days=3 --keep="$CARGO_TARGET_DIR" >/dev/null 2>&1 || true
          "$_ah_repo_root/scripts/prune-cargo-target-units.sh" --background --target="$CARGO_TARGET_DIR" >/dev/null 2>&1 || true
        fi

        # A caller may deliberately point several worktrees at one target
        # directory. Isolate workspace-member artifacts because they can embed
        # checkout-absolute CARGO_MANIFEST_DIR/include_* data. Cargo includes
        # this checkout-local wrapper path in member artifact hashes, but does
        # not apply RUSTC_WORKSPACE_WRAPPER to shareable dependencies. This
        # intentionally replaces inherited workspace wrappers; put user tools
        # such as sccache in RUSTC_WRAPPER, which Cargo nests outside this one.
        export RUSTC_WORKSPACE_WRAPPER="$_ah_repo_root/scripts/rustc-workspace-wrapper.sh"

        # The cargo shim (reprobuild `repro-cargo-shim`, installed as
        # libexec/repro-cargo-shim/cargo beside the `repro` that ships it)
        # records which units of the target directory a build keeps live, so
        # `repro cargo gc` (the daily timer) can free the rest. Without a
        # recorded live set gc never touches a target directory. See
        # reprobuild docs/cargo-gc.md.
        #
        # It goes AFTER dev-bin, not before: dev-bin/cargo finds the real cargo
        # by taking the first `cargo` on PATH that is not itself, so with the
        # shim first it would pick the shim, and the shim would pick dev-bin/cargo
        # again. dev-bin/cargo -> shim -> the toolchain's cargo is the only order
        # that terminates.
        #
        # Only where the shim exists (a `repro` older than the one that ships
        # it leaves the shell unchanged), and only on Linux until the shim is
        # verified byte-identical on macOS (the same condition as dotfiles
        # scripts/cargo-shim-path.sh). REPRO_CARGO_SHIM_DIR names the directory
        # explicitly and opts in on any host; REPRO_CARGO_RECORD=0 switches
        # recording off at run time.
        _ah_cargo_shim_dir="''${REPRO_CARGO_SHIM_DIR:-}"
        if [[ -z "$_ah_cargo_shim_dir" && "$(uname -s)" == Linux ]]; then
          if _ah_repro_bin="$(command -v repro 2>/dev/null)" \
             && _ah_repro_bin="$(readlink -f "$_ah_repro_bin" 2>/dev/null)"; then
            _ah_cargo_shim_dir="$(dirname "$(dirname "$_ah_repro_bin")")/libexec/repro-cargo-shim"
          fi
        fi
        [[ -x "$_ah_cargo_shim_dir/cargo" ]] || _ah_cargo_shim_dir=""

        export PATH="$_ah_repo_root/dev-bin''${_ah_cargo_shim_dir:+:$_ah_cargo_shim_dir}:$PATH:$CARGO_TARGET_DIR/debug"
        unset _ah_cargo_shim_dir _ah_repro_bin

        # Put NixOS's setuid wrappers ahead of everything. On NixOS `sudo`,
        # `mount`, `umount` and `fusermount3` exist twice — the plain store
        # binary and the setuid wrapper in /run/wrappers/bin — and only the
        # wrapper can escalate. A host whose login PATH lacks that directory
        # (our self-hosted CI runners) inherits the ordering into this shell and
        # into every `just` recipe, and the failures are opaque:
        #   fusermount3: mount failed: Permission denied
        #   sudo: /run/current-system/sw/bin/sudo must be owned by uid 0 ...
        # That is what made the `fuse-harness` CI job fail while the same
        # harness passed in a developer shell. Nineteen fuse/pjdfstest scripts
        # shell out to `sudo`, so fix it once here rather than in each.
        # Idempotent, and a no-op off NixOS where the directory is absent.
        source "$_ah_repo_root/scripts/lib/suid-wrappers-path.sh"

        # libclang for bindgen (used by whisper-rs-sys in ah-voice)
        export LIBCLANG_PATH="${pkgs.llvmPackages.libclang.lib}/lib"

        # bindgen drives libclang DIRECTLY, so it inherits none of the include
        # paths the cc wrapper passes to a normal compile. On Nix there is no
        # /usr/include to fall back on, so a bare `clang -include stdio.h` in
        # this shell fails -- and so does whisper-rs-sys's build script, with
        #
        #   Unable to generate bindings: clang diagnosed error:
        #   ./whisper.cpp/ggml/include/ggml.h:214:10: fatal error:
        #   'stdio.h' file not found
        #
        # That is what turned `lint` red in `Run Lint` on 2026-10-30
        # (41006370744, runner gpu-server-002-agent-harbor-002). It had passed
        # twice on gpu-server-001, which is the tell: nothing about the hosts
        # differs except whether `whisper-rs-sys` was already built in the
        # persistent CARGO_TARGET_DIR. A build that only works from a warm
        # cache is a build that fails on whichever runner draws the cold one.
        #
        # The flags come from the cc wrapper's own `nix-support` files rather
        # than from hardcoded store paths, so this carries no compiler or libc
        # version to keep in sync, and `-idirafter` for clang's builtin headers
        # keeps them BEHIND libc's -- the ordering the wrapper itself uses.
        export BINDGEN_EXTRA_CLANG_ARGS="$(cat ${pkgs.stdenv.cc}/nix-support/libc-cflags 2>/dev/null || true) $(cat ${pkgs.stdenv.cc}/nix-support/cc-cflags 2>/dev/null || true) -idirafter ${pkgs.llvmPackages.libclang.lib}/lib/clang/${pkgs.lib.versions.major pkgs.llvmPackages.libclang.version}/include''${BINDGEN_EXTRA_CLANG_ARGS:+ $BINDGEN_EXTRA_CLANG_ARGS}"
        export ORT_LIB_LOCATION="${pkgs.onnxruntime}/lib"
        export ORT_PREFER_DYNAMIC_LINK=1
        ${pkgs.lib.optionalString isDarwin ''
          # ORT_PREFER_DYNAMIC_LINK makes the `ort` crate link `ah` against
          # `@rpath/libonnxruntime.<ver>.dylib`, but the produced binary carries no
          # LC_RPATH, so `@rpath` resolves to nothing at load time. Point the macOS
          # dynamic loader at the Nix onnxruntime lib dir so `cargo run`-launched
          # binaries (e.g. `just deploy-fskit-extension` → `ah system
          # enable-extensions`) can find it. (Linux relies on LD_LIBRARY_PATH.)
          # Preserve macOS's built-in fallback defaults ($HOME/lib:/usr/local/lib:/usr/lib),
          # which are dropped once this var is set explicitly.
          export DYLD_FALLBACK_LIBRARY_PATH="${pkgs.onnxruntime}/lib''${DYLD_FALLBACK_LIBRARY_PATH:+:$DYLD_FALLBACK_LIBRARY_PATH}:$HOME/lib:/usr/local/lib:/usr/lib"

          # DYLD_* alone is not enough on macOS: SIP strips DYLD_* environment
          # variables when a process is spawned through a SIP-protected binary
          # (e.g. the system /bin/bash that git / pre-commit hooks and many tools
          # use), so the fallback path above never reaches `ah` in those contexts
          # and it aborts at load. Durable fix: bake an LC_RPATH to the Nix
          # onnxruntime into every binary built here, so @rpath/libonnxruntime.<ver>.dylib
          # resolves with no env var at all. This makes the raw dev/release `ah`
          # load on Nix hosts — local tooling (the `milestone-lint` git hook runs
          # `target/debug/ah lint`) and the CI "Verify macOS ah serves the embedded
          # WebUI" step. (End-user tarball / Homebrew on non-Nix machines still need
          # the dylib closure bundled next to the binary — see the Electron .app.)
          #
          # NOTE: setting RUSTFLAGS *replaces* .cargo/config.toml's [build].rustflags
          # (cargo does not merge the two), so its --check-cfg flag is repeated here.
          # Keep these in sync with .cargo/config.toml.
          export RUSTFLAGS="--check-cfg=cfg(stackable_hooks_internal_export) -C link-arg=-Wl,-rpath,${pkgs.onnxruntime}/lib''${RUSTFLAGS:+ $RUSTFLAGS}"
        ''}

        # Multi-Version-Agent-Compatibility M3: publish the semicolon-joined
        # per-version install paths so the M4 test matrix
        # (tests/e2e-tests/acp-client-runs-scenario/tests/
        # session_file_ahr_agreement.rs) iterates every version listed in
        # nix/agent-versions.nix, symmetric to the AH_INSTALLED_*_VERSIONS
        # values env.ps1 publishes on Windows (M2).
        ${agentVersionsEnv}

        # AH_DEV_MODE is deliberately NOT exported here. It selects this
        # checkout's per-worktree snapshots daemon, which is a test daemon (it
        # serves only the test pool's dataset), and the worktree-isolated state
        # paths. Every other `ah` started from this shell (an agent session,
        # `ah branch create`, `ah branch exec`) must reach the user's production
        # daemon. The test entry points select it themselves:
        # scripts/run-test-suite.sh, the nextest resource-guard setup script,
        # dev-bin/cargo's `cargo test` path and the test-daemon scripts
        # (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode";
        # guarded by scripts/check_test_daemon_selection.py).
        export SSL_CERT_FILE="${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
        export NIX_SSL_CERT_FILE="${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"

        # Local-Docs: canonical docsets directory shared by Zeal and dasht
        export DASHT_DOCSETS_DIR="$HOME/.local/share/Zeal/Zeal/docsets"
        mkdir -p "$DASHT_DOCSETS_DIR"

        # Make GCC runtime libraries available for pip-installed packages with native extensions
        # (e.g., numpy, pyarrow). These packages have pre-compiled binaries that expect libstdc++.so.6
        # to be available in standard FHS paths, but NixOS doesn't use FHS.
        # Only set this on NixOS (/etc/NIXOS exists) to avoid contaminating non-NixOS Linux host
        # dynamic linkers where standard FHS paths already exist.
        if [ -e /etc/NIXOS ]; then
          export LD_LIBRARY_PATH="${pkgs.stdenv.cc.cc.lib}/lib:''${LD_LIBRARY_PATH:-}"
        fi

        # `nix print-dev-env` serializes and evaluates shellHook when its output
        # is sourced. Agent Harbor's VM starting-point command wrapper marks the
        # exact Bash process doing that evaluation, so mutable workspace setup
        # remains exclusive to ordinary shell entry. Matching BASHPID prevents
        # a caller's inherited marker from suppressing interactive setup.
        if [[ "''${AH_DEVSHELL_SKIP_WORKSPACE_SETUP:-}" != "$BASHPID" ]]; then
          # Install git pre-commit hooks using prek (Rust-based pre-commit alternative)
          # The .pre-commit-config.yaml is manually maintained for cross-platform compatibility.
          # This uses `language: system` hooks that rely on tools being in PATH.
          ah_install_prek_hooks || exit "$?"
        fi

        # Set default license for addlicense tool
        export ADDLICENSE_LICENSE="AGPL-3.0-only"

        # Load Yarn plugins
        export YARN_PLUGINS="${yarnOutdated}"
        echo "Loaded yarn-outdated plugin from Nix: $YARN_PLUGINS"

        # Pinned TLA+ Tools jar for the session-supervision formal
        # model suite. Interpolating the fetchurl output keeps the jar
        # in the shell closure; the model runner hash-verifies it
        # against TLA2TOOLS_SHA256 before every run.
        export AH_TLA2TOOLS_JAR="${tla2toolsJar}"

        echo "Agent harbor ${variant} loaded${
          if isDarwin then
            " (macOS)"
          else if isLinux then
            " (Linux)"
          else
            ""
        }"

        if [[ "''${AH_DEVSHELL_SKIP_WORKSPACE_SETUP:-}" != "$BASHPID" ]]; then
          # Spell config
          just setup-git-spell

          # Seed lychee link checker cache with known-good URLs.
          # The .lycheecache file cannot be committed to git because:
          # 1. The pre-commit hook runs lychee with --cache, which updates the cache file
          # 2. Pre-commit detects this modification and fails with "files were modified by this hook"
          # 3. Cache entries include timestamps that change on every run, causing constant diffs
          # Instead, we maintain .lychee-known-good-urls (committed) and seed the local cache on setup.
          # Run `just md-links` after this to fully populate the cache (~20s).
          just lychee-seed-cache
        fi

        # Playwright setup (use Nix-provided browsers, skip runtime downloads)
        export PLAYWRIGHT_BROWSERS_PATH="${pkgs.playwright-driver.browsers}"
        export PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1
        export PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS=true
        export PLAYWRIGHT_NODEJS_PATH="${pkgs.nodejs}/bin/node"

        ${exportLinuxEnvVars}
        ${exportDarwinEnvVars}

        # Detect FUSE availability once, at shell entry, and cache the result in
        # AH_TEST_FUSE_UNAVAILABLE. This single env var is inherited by every
        # `just` recipe / script child, gating all FUSE work (daemon start,
        # test-filesystem creation, mounts) and the Rust test skip-guards from
        # one source of truth. Most notably it prevents `just
        # clean-restart-ah-fs-snapshots-daemon` from trying to build a FUSE host
        # and mount on a macOS box without macFUSE installed. The probe is cheap
        # (no builds) — see scripts/lib/detect-fuse.sh.
        if [ -f scripts/lib/detect-fuse.sh ]; then
          . scripts/lib/detect-fuse.sh
          if [ -n "''${AH_TEST_FUSE_UNAVAILABLE:-}" ]; then
            echo "ℹ️  FUSE unavailable: ''${AH_TEST_FUSE_UNAVAILABLE}"
            echo "    FUSE-dependent recipes and tests will skip (tracked)."
          fi
        fi

        # Playwright version validation
        # This checks that yarn package.json files use the same Playwright version as Nix.
        # Version mismatches cause "browser not found" errors because Playwright's JS code
        # expects specific browser revisions that may not match the nix-provided browsers.
        #
        # CRITICAL: When updating nixpkgs (which may update playwright-driver), you MUST
        # also update the @playwright/test version in all package.json files to match.
        # The validation below will warn you if versions drift out of sync.
        export PLAYWRIGHT_NIX_VERSION="${pkgs.playwright-driver.version}"

        validate_playwright_version() {
          local pkg_json="$1"
          local pkg_name="$2"

          if [ ! -f "$pkg_json" ]; then
            return 0
          fi

          # Extract @playwright/test version from package.json (handles both exact and semver)
          local yarn_version=$(grep -o '"@playwright/test":[[:space:]]*"[^^~]*[0-9.]*"' "$pkg_json" | grep -o '[0-9][0-9.]*' | head -1)

          if [ -n "$yarn_version" ] && [ "$yarn_version" != "$PLAYWRIGHT_NIX_VERSION" ]; then
            echo "⚠️  WARNING: Playwright version mismatch detected in $pkg_name!" >&2
            echo "   Nix playwright-driver version: $PLAYWRIGHT_NIX_VERSION" >&2
            echo "   $pkg_name @playwright/test version: $yarn_version" >&2
            echo "   This WILL cause 'browser not found' errors!" >&2
            echo "   Fix: Update $pkg_json to use @playwright/test version $PLAYWRIGHT_NIX_VERSION" >&2
            echo "" >&2
            return 1
          fi
        }

        # Check all package.json files that use Playwright
        playwright_validation_failed=0
        validate_playwright_version "webui/e2e-tests/package.json" "webui/e2e-tests" || playwright_validation_failed=1
        validate_playwright_version "electron-app/package.json" "electron-app" || playwright_validation_failed=1

        if [ $playwright_validation_failed -eq 0 ]; then
          echo "✅ Playwright version $PLAYWRIGHT_NIX_VERSION (chromium revision: $PLAYWRIGHT_CHROMIUM_REVISION)"
        fi

        export PUPPETEER_PRODUCT=chrome
        # Use the Nix-provided browser path (fully reproducible)

        # Set AH_ELECTRON_PATH for `ah ask`, `ah research`, `ah agent ask-expert`.
        # On NixOS, the npm-installed Electron binary in node_modules cannot run
        # because it expects FHS dynamic library paths. We use the nix-managed
        # electron package instead. The electron-app code uses standard APIs that
        # are compatible across Electron major versions.
        export AH_ELECTRON_PATH="${pkgs.electron}/bin/electron"

        # Set AH_AGENT_BROWSER_EXECUTABLE for headless standalone browser mode.
        # When no display server is available (SSH, CI, headless), `ah ask` and
        # `ah research` bypass Electron's BrowserWindow and use Playwright directly
        # with this browser. The nix-managed chromium works reliably on NixOS.
        # Chromium is not packaged for aarch64-darwin, so only set this on Linux.
        ${pkgs.lib.optionalString isLinux ''export AH_AGENT_BROWSER_EXECUTABLE="${pkgs.chromium}/bin/chromium"''}

        # util-linux (unshare, setpriv, mount, umount, pivot_root) for the
        # guest-root harness of crates/ah-vm-recipe/tests/agent_harbor_recipe.rs,
        # which builds private mount namespaces for the VM bootstrap fixtures.
        # Exported as a directory instead of added to PATH: util-linux's mount
        # and umount would shadow the setuid wrappers NixOS puts on PATH.
        ${pkgs.lib.optionalString isLinux ''export AH_TEST_UTIL_LINUX_BIN="${pkgs.util-linux.bin}/bin"''}

        # Convenience function for Docson
        docson () {
          if command -v docson >/dev/null 2>&1; then
            command docson "$@"
            return
          fi
          if [ -n "''${IN_NIX_SHELL:-}" ]; then
            echo "Docson is not available in this Nix dev shell. Add it to flake.nix (or choose an alternative) — no fallbacks allowed." >&2
            return 127
          fi
          if command -v npx >/dev/null 2>&1; then
            npx -y docson "$@"
          else
            echo "Docson not found and npx unavailable. Install Docson or enter nix develop with it provisioned." >&2
            return 127
          fi
        }
        echo "Tip: run: docson -d ./specs/schemas  # then open http://localhost:3000"
        echo "🧪 Use: just mitm <program> [args...]  # to run programs behind mitmproxy with full HTTP(S) dumps"
        echo "📊 AI Agent Benchmarks: just evals-install-deps && just evals-list"
      '';

      ciShell = pkgs.mkShell {
        buildInputs = ciPackages;
        shellHook = mkDevShellHook "CI/test environment";
      };

    in
    {
      # Default devShell: complete development environment with all tools
      # needed to run the full test suite, including terminal emulators,
      # video tools, and GUI test tools.
      devShells.default = pkgs.mkShell {
        buildInputs = allPackages;
        shellHook = mkDevShellHook "development environment";
      };

      # Lean devShell: minimal environment without editors, terminal emulators,
      # video recorders, or GUI test tools. Use this for faster shell startup
      # when you don't need the full test infrastructure.
      # Note: Some tests may fail in this environment due to missing tools.
      devShells.lean = pkgs.mkShell {
        buildInputs = corePackages;
        shellHook = mkDevShellHook "lean development environment";
      };

      # Editor-plugin devShell: exactly what
      # `just ide-check-editor-mirrors` and `just ide-publish-editor-mirrors`
      # need, and nothing else.
      #
      # This exists because the mirror check used `devShells.default`, whose
      # closure is the whole test infrastructure -- Electron, GTK, systemd,
      # cryptsetup, terminal emulators, video tools. Realising that to
      # byte-compile nineteen Elisp files took eight to twelve minutes and
      # failed four times in two days on `cache.nixos.org` substituter
      # timeouts, including the v0.6.10 release publish. `lean` is not an
      # option: it deliberately drops the editors, which are the point here.
      devShells.editor-plugins = pkgs.mkShell {
        buildInputs = [
          pkgs.just
          pkgs.nodejs
          pkgs.git
          pkgs.rsync
          pkgs.neovim
          # `pkgs.emacs` directly rather than `textEditorsWithTerminal`: that
          # set also carries vim and is reached through a `let` binding in
          # nix/package-sets/tools.nix that legacyPackages does not export.
          # Its `emacsWithEditorSupportPackages` is `pkgs.emacs` today, so this
          # is the same Emacs the test suite uses.
          pkgs.emacs
          pkgs.cacert
        ];
        shellHook = mkDevShellHook "editor plugin environment";
      };

      devShells.ci = ciShell;

      devShells.vm-review = ciShell;

      # Minimal devShell for release builds and packaging.
      # Contains only the compiler and packaging tools needed to build release
      # artifacts without the heavy test infrastructure (Playwright browsers,
      # AI coding agents, video tools, terminal emulators, docsets).
      devShells.release = pkgs.mkShell {
        buildInputs = [
          rustToolchain
          pkgs.just
          pkgs.nodejs
          pkgs.yarn-berry
          pkgs.git
          pkgs.p7zip
          pkgs.fpm
          pkgs.rpm
          pkgs.squashfsTools
          pkgs.reprepro
          pkgs.createrepo_c
          pkgs.apk-tools
          pkgs.pacman
          pkgs.rclone
          nfpmWithUpstreamFixes
          pkgs.pkg-config
          pkgs.python3
          pkgs.cacert
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.patchelf # Linux afterPack checks every Background Process ELF.
          pkgs.fontconfig
          pkgs.fontconfig.dev
          pkgs.freetype
          pkgs.freetype.dev
          # Native libraries the glibc CLI build (`just build-cli-linux-*`)
          # links, found only through pkg-config: the same set
          # nix/packages.nix's `ah-binary` builds against. Without them the
          # release jobs fail before producing the Linux packages and the
          # Electron app (the 0.6.1 release run and the 0.6.2 dry run failed
          # in openssl-sys; alsa-sys was next).
          pkgs.openssl
          pkgs.zlib
          pkgs.libseccomp
          pkgs.alsa-lib
          # The same build compiles a vendored, static OpenSSL for SQLCipher
          # (ah-local-db's libsqlite3-sys `bundled-sqlcipher-vendored-openssl`),
          # whose Configure is a perl script. The 0.6.15 release failed both
          # Linux jobs with "Command 'perl' not found" on runner hosts that do
          # not install perl system-wide. (Windows gets Strawberry Perl from
          # .github/actions/setup-strawberry-perl; macOS links CommonCrypto.)
          pkgs.perl
          # What scripts/verify-package-deps.sh unpacks the Linux packages
          # with (`just verify-lightweight-packages-m25`, run in this shell by
          # the Linux packages job): dpkg-deb for .deb, bsdtar or
          # rpm2cpio (from pkgs.rpm above) + cpio for .rpm, zstd or bsdtar for
          # Arch .pkg.tar.zst. Without them the check found these tools only
          # on runner hosts that install them system-wide, and the 0.6.6
          # dry run (on a host that does not) failed after six hours of
          # building. tests/release-shell-tools-test checks the set.
          pkgs.dpkg
          pkgs.libarchive
          pkgs.cpio
          pkgs.zstd
        ];
        shellHook = ''
          export SSL_CERT_FILE="${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
          export NIX_SSL_CERT_FILE="${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
          export CARGO_HOME="''${CARGO_HOME:-''${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-home}"
          mkdir -p "$CARGO_HOME"
        '';
      };

      # Azure devShell: default environment plus the Azure CLI.
      # Used by release engineers for one-time Azure Artifact Signing setup
      # (see docs/contributors/how-to-set-up-production-code-signing.md, Part 2).
      # Usage: nix develop .#azure
      devShells.azure = pkgs.mkShell {
        buildInputs = allPackages ++ [ pkgs.azure-cli ];
        shellHook = mkDevShellHook "development environment (with Azure CLI)";
      };

      devShells.hooks = pkgs.mkShell {
        buildInputs = hooksPackages;

        shellHook = ''
          ${prekHookInstaller}
          # Install git pre-commit hooks using prek (Rust-based pre-commit alternative)
          ah_install_prek_hooks || exit "$?"
          echo "Agent harbor hooks shell loaded."
        '';
      };
    };
}
