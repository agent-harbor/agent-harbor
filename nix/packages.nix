# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Flake-parts module for all Agent Harbor packages.
#
# This module defines all packages using perSystem, following flake-parts conventions.
# It also exposes helper values via legacyPackages for use by other modules (e.g., devshell.nix).

{ inputs, lib, ... }:
{
  perSystem =
    {
      pkgs,
      self',
      inputs',
      system,
      ...
    }:
    let
      hostIsLinux = pkgs.stdenv.hostPlatform.isLinux;

      # CodeTracer Python recorder package
      codetracerPythonRecorder = inputs'.codetracer-python-recorder.packages.codetracer-python-recorder;

      # AI coding agent packages (shared between packages and devShells)
      # Wrapper for opencode from flake input (provides `opencode-local` binary)
      opencode-local-wrapper = pkgs.writeShellScriptBin "opencode-local" ''
        exec ${lib.getExe inputs'.opencode.packages.default} "$@"
      '';

      # Wrapper for goose from flake input (provides `goose-local` binary)
      # Note: goose uses legacy `defaultPackage` output instead of `packages`,
      # so we need to access it via raw inputs with system, not inputs'
      goose-local-wrapper = pkgs.writeShellScriptBin "goose-local" ''
        exec ${inputs.goose.defaultPackage.${system}}/bin/goose "$@"
      '';

      # Claude Code with Playwright MCP pre-configured for browser automation
      # This wrapper sets up the Playwright MCP with nix-provided chromium browser
      # Usage: claude-with-playwright [claude-args...]
      # Example: claude-with-playwright -p "Navigate to example.com and take a snapshot"
      claude-with-playwright = pkgs.writeShellScriptBin "claude-with-playwright" ''
        # Determine platform-specific chromium executable path
        ${
          if pkgs.stdenv.hostPlatform.isLinux then
            ''CHROMIUM_EXECUTABLE="${pkgs.chromium}/bin/chromium"''
          else
            ''CHROMIUM_EXECUTABLE="${pkgs.playwright-driver.browsers}/chromium-1181/chrome-mac/Chromium.app/Contents/MacOS/Chromium"''
        }

        # Default profile directory for browser automation
        PROFILE_DIR="''${PLAYWRIGHT_USER_DATA_DIR:-$HOME/.local/share/agent-browser-profiles/default/browsers/chromium}"

        # Ensure profile directory exists
        mkdir -p "$PROFILE_DIR"

        # Set Playwright browsers path for the MCP server
        export PLAYWRIGHT_BROWSERS_PATH="${pkgs.playwright-driver.browsers}"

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
        exec ${pkgs.claude-code}/bin/claude --mcp-config "$CONFIG_FILE" "$@"
      '';

      aiCodingAgents = [
        pkgs.goose-cli
        pkgs.claude-code
        pkgs.gemini-cli
        pkgs.opencode
        pkgs.qwen-code
        pkgs.cursor-cli
        pkgs.windsurf
        inputs'.codex.packages.codex-rs
        opencode-local-wrapper
        goose-local-wrapper
        claude-with-playwright
        inputs'.nix-ai-tools.packages.copilot-cli
        inputs'.nix-ai-tools.packages.crush
        # inputs'.nix-ai-tools.packages.groq-code-cli
        inputs'.nix-ai-tools.packages.amp
        inputs'.nix-ai-tools.packages.claude-code-acp
        inputs'.nix-ai-tools.packages.codex-acp
        inputs'.nix-ai-tools.packages.ccusage
        inputs'.nix-ai-tools.packages.ccusage-codex
      ];

      # Rust workspace source files
      fs = lib.fileset;
      rustWorkspaceFiles = fs.unions [
        ../Cargo.toml
        ../Cargo.lock
        # FIXME: uncomment when we bring it back
        # ../rust-toolchain.toml
        ../clippy.toml
        ../rustfmt.toml
        ../src
        ../crates
        ../bins
        ../tests
        ../assets
        ../resources
        ../specs
      ];
      rustWorkspaceSource = fs.toSource {
        root = ../.;
        fileset = rustWorkspaceFiles;
      };

      # SIP-safe sandbox toolchain bundle (non-SIP binaries for PATH override in mac sandbox)
      sandbox-tools = pkgs.symlinkJoin {
        name = "sandbox-tools";
        paths = with pkgs; [
          bashInteractive
          coreutils
          findutils
          gnugrep
          gawk
          gnused
          gnutar
          gzip
          xz
          which
          gitMinimal
        ];
        meta = with pkgs.lib; {
          description = "Non-SIP toolchain for AgentFS sandbox (bash/coreutils/findutils/grep/sed/tar/git)";
          license = licenses.gpl3Plus;
        };
      };

      # Build the ah binary from the workspace
      ah-binary = pkgs.rustPlatform.buildRustPackage rec {
        pname = "agent-harbor-cli";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = {
          lockFile = ../Cargo.lock;
          outputHashes = {
            "fuser-0.16.0" = "sha256-bBfrLExanTcggqipyyY70hEyBroa4gW9y9wWTJAe1M4=";
            "tui-textarea-0.7.0" = "sha256-2FQHtQ35Mgw8tMTUNq8rEBgPzIUYLhxx6wZGG0zjvdc=";
            "vt100-0.16.2" = "sha256-BjcSXGw2Xc1QTB1uU9a2IsWdpoQBSjGt2dJLkm4t2ZE=";
            "agent-client-protocol-0.4.7" = "sha256-KL9+U1xbyfPHu7yrTi5KrCu/dLwZdqg/N27tpeFndVE=";
          };
        };
        nativeBuildInputs = [
          pkgs.pkg-config
          pkgs.makeWrapper
        ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals hostIsLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "--bin"
          "ah"
        ];
        doCheck = false; # Skip tests for faster builds
        # Provide default sandbox tools dir to the binary and wrap to set env for runtime discovery
        env = {
          AH_SANDBOX_TOOLS_DIR_DEFAULT = "${sandbox-tools}";
        };
        postInstall = ''
          wrapProgram $out/bin/ah --set-default AH_SANDBOX_TOOLS_DIR ${sandbox-tools}
        '';
        meta = with pkgs.lib; {
          description = "Agent Harbor CLI";
          license = licenses.mit;
          mainProgram = "ah";
        };
      };

      # Build the ah-fs-snapshot-daemon binary from the workspace
      ah-fs-snapshot-daemon-binary = pkgs.rustPlatform.buildRustPackage rec {
        pname = "agent-harbor-daemon";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = {
          lockFile = ../Cargo.lock;
          outputHashes = {
            "fuser-0.16.0" = "sha256-bBfrLExanTcggqipyyY70hEyBroa4gW9y9wWTJAe1M4=";
            "tui-textarea-0.7.0" = "sha256-2FQHtQ35Mgw8tMTUNq8rEBgPzIUYLhxx6wZGG0zjvdc=";
            "vt100-0.16.2" = "sha256-BjcSXGw2Xc1QTB1uU9a2IsWdpoQBSjGt2dJLkm4t2ZE=";
            "agent-client-protocol-0.4.7" = "sha256-KL9+U1xbyfPHu7yrTi5KrCu/dLwZdqg/N27tpeFndVE=";
          };
        };
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals hostIsLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "--bin"
          "ah-fs-snapshots-daemon"
        ];
        doCheck = false; # Skip tests for faster builds
        meta = with pkgs.lib; {
          description = "Agent Harbor Filesystem Snapshot Daemon";
          license = licenses.mit;
        };
      };

      # Combine both binaries into the agent-harbor package
      agent-harbor = pkgs.symlinkJoin {
        name = "agent-harbor";
        paths = [
          ah-binary
          ah-fs-snapshot-daemon-binary
          sandbox-tools
        ];
      };

      # POSIX filesystem test suite
      pjdfstest = pkgs.stdenv.mkDerivation {
        pname = "pjdfstest";
        version = "master";
        src = inputs.pjdfstest-src;
        nativeBuildInputs = [ pkgs.autoreconfHook ];
        buildInputs = [ pkgs.perl ];
        installPhase = ''
          mkdir -p $out/bin
          cp pjdfstest $out/bin/
          chmod +x $out/bin/pjdfstest
        '';
        meta = with pkgs.lib; {
          description = "POSIX filesystem test suite";
          license = licenses.bsd3;
          platforms = platforms.all;
        };
      };

      # Build ah-followerd binary from the workspace
      # This is the follower daemon for multi-OS fleet testing
      # We wrap it with patchelf to make it use the system dynamic linker
      # so it can run in Ubuntu VMs without Nix store dependencies
      ah-followerd-binary-unwrapped = pkgs.rustPlatform.buildRustPackage rec {
        pname = "ah-followerd";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = {
          lockFile = ../Cargo.lock;
          outputHashes = {
            "fuser-0.16.0" = "sha256-bBfrLExanTcggqipyyY70hEyBroa4gW9y9wWTJAe1M4=";
            "tui-textarea-0.7.0" = "sha256-2FQHtQ35Mgw8tMTUNq8rEBgPzIUYLhxx6wZGG0zjvdc=";
            "vt100-0.16.2" = "sha256-BjcSXGw2Xc1QTB1uU9a2IsWdpoQBSjGt2dJLkm4t2ZE=";
            "agent-client-protocol-0.4.7" = "sha256-KL9+U1xbyfPHu7yrTi5KrCu/dLwZdqg/N27tpeFndVE=";
          };
        };
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals hostIsLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "--bin"
          "ah-followerd"
        ];
        doCheck = false; # Skip tests for faster builds
        meta = with pkgs.lib; {
          description = "Agent Harbor Follower Daemon for multi-OS testing";
          license = licenses.mit;
          mainProgram = "ah-followerd";
        };
      };

      # Patch ah-followerd to use the system dynamic linker
      # This allows it to run in Ubuntu VMs without requiring the Nix store
      # We use patchelf to change the interpreter to /lib64/ld-linux-x86-64.so.2
      # which is the standard dynamic linker location on most Linux distributions
      ah-followerd-binary =
        pkgs.runCommand "ah-followerd-patched"
          {
            nativeBuildInputs = [ pkgs.patchelf ];
          }
          ''
            mkdir -p $out/bin
            cp ${ah-followerd-binary-unwrapped}/bin/ah-followerd $out/bin/ah-followerd
            chmod +w $out/bin/ah-followerd

            # Patch the interpreter to use the standard system dynamic linker
            # Ubuntu 24.04 uses /lib64/ld-linux-x86-64.so.2 as the dynamic linker
            patchelf --set-interpreter /lib64/ld-linux-x86-64.so.2 $out/bin/ah-followerd

            # Remove rpath references to Nix store (not needed since Ubuntu has the libs)
            patchelf --remove-rpath $out/bin/ah-followerd || true

            chmod -w $out/bin/ah-followerd
          '';

      # VM image fetchers for multi-OS testing
      isoFetchers = import ./vm-recipes/lib/iso-fetchers.nix { inherit pkgs; };

      # Ubuntu 24.04 (Noble Numbat) cloud image
      # URL: https://cloud-images.ubuntu.com/releases/noble/release/
      # SHA256 verified on 2025-01-21
      ubuntu-cloud-image-2404 = isoFetchers.fetchUbuntuCloudImage {
        version = "24.04";
        codename = "noble";
        sha256 = "2b5f90ffe8180def601c021c874e55d8303e8bcbfc66fee2b94414f43ac5eb1f";
      };

      # Ubuntu 22.04 (Jammy Jellyfish) cloud image
      # URL: https://cloud-images.ubuntu.com/releases/jammy/release/
      # SHA256 verified on 2025-01-21
      ubuntu-cloud-image-2204 = isoFetchers.fetchUbuntuCloudImage {
        version = "22.04";
        codename = "jammy";
        sha256 = "2cbbe814d84c9dc7d749ea0afda924d9e26f771a3f824b48f33cf3a438a21f4b";
      };

      # Linux VM builders for multi-OS testing (Linux only)
      linuxVMBuilder =
        if hostIsLinux then import ./vm-recipes/builders/linux { inherit pkgs lib; } else null;

      # Ubuntu 24.04 VM with cloud-init for testing
      # This VM boots Ubuntu 24.04 with SSH access on port 2224
      # User: agent (key-based auth only)
      # Boot time: <60 seconds
      ubuntu-2404-vm =
        if hostIsLinux then
          linuxVMBuilder.makeLinuxVM {
            name = "ubuntu-2404-vm";
            cloudImage = ubuntu-cloud-image-2404;
            hostname = "ubuntu-follower";
            username = "agent";
            sshPort = 2224;
            memory = 2048;
            cpus = 2;
            diskSize = "20G";
          }
        else
          null;

      # Ubuntu 24.04 VM with Nix pre-installed via cloud-init
      # This VM extends ubuntu-2404-vm with automatic Nix installation
      # during first boot via cloud-init. Nix is installed in multi-user
      # mode with nix-daemon service running.
      # User: agent (key-based auth only)
      # Boot time: <90 seconds (includes Nix installation)
      ubuntu-2404-vm-with-nix =
        if hostIsLinux then
          linuxVMBuilder.makeLinuxVM {
            name = "ubuntu-2404-vm-with-nix";
            cloudImage = ubuntu-cloud-image-2404;
            hostname = "ubuntu-follower";
            username = "agent";
            sshPort = 2224;
            memory = 2048;
            cpus = 2;
            diskSize = "20G";
            installNix = true;
          }
        else
          null;

      # Ubuntu 24.04 VM with Nix and ah-followerd pre-installed
      # This VM extends ubuntu-2404-vm-with-nix with the ah-followerd binary
      # deployed to /usr/local/bin/ah-followerd during cloud-init.
      # The binary is installed with correct permissions (755) and ownership (root:root).
      # User: agent (key-based auth only)
      # Boot time: <90 seconds (includes Nix installation + binary deployment)
      ubuntu-2404-vm-with-followerd =
        if hostIsLinux then
          linuxVMBuilder.makeLinuxVM {
            name = "ubuntu-2404-vm-with-followerd";
            cloudImage = ubuntu-cloud-image-2404;
            hostname = "ubuntu-follower";
            username = "agent";
            sshPort = 2224;
            memory = 2048;
            cpus = 2;
            diskSize = "20G";
            installNix = true;
            ahFollowerdPath = "${ah-followerd-binary}/bin/ah-followerd";
          }
        else
          null;

    in
    {
      # Expose AI coding agents list for devshell.nix
      legacyPackages = {
        inherit aiCodingAgents;
        inherit codetracerPythonRecorder;
      };

      packages =
        {
          ah = ah-binary;
          ah-fs-snapshot-daemon = ah-fs-snapshot-daemon-binary;
          ah-followerd = ah-followerd-binary;
          agent-harbor = agent-harbor;
          sandbox-tools = sandbox-tools;
          pjdfstest = pjdfstest;
          sosumi-docs-downloader = inputs'.sosumi-docs-downloader.packages.sosumi-docs-downloader;
          codetracer-python-recorder = codetracerPythonRecorder;
          claude-with-playwright = claude-with-playwright;
          ubuntu-cloud-image-2404 = ubuntu-cloud-image-2404;
          ubuntu-cloud-image-2204 = ubuntu-cloud-image-2204;
          default = ah-binary;
        }
        // (if hostIsLinux && ubuntu-2404-vm != null then { ubuntu-2404-vm = ubuntu-2404-vm; } else { })
        // (
          if hostIsLinux && ubuntu-2404-vm-with-nix != null then
            { ubuntu-2404-vm-with-nix = ubuntu-2404-vm-with-nix; }
          else
            { }
        )
        // (
          if hostIsLinux && ubuntu-2404-vm-with-followerd != null then
            { ubuntu-2404-vm-with-followerd = ubuntu-2404-vm-with-followerd; }
          else
            { }
        );
    };
}
