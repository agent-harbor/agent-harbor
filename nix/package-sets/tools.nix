# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Development tools and package sets.
#
# This module defines reusable package lists via legacyPackages, following flake-parts
# conventions. These sets can be consumed by other modules (packages.nix, devshell.nix)
# to avoid duplication and provide a single source of truth for package groupings.
#
# Package sets defined here:
# - aiCodingAgents: AI-powered coding assistants and related tools
# - terminalMultiplexers: Terminal multiplexer applications (tmux, screen, zellij)
# - terminalEmulators: Terminal emulator applications (kitty, wezterm, etc.)
# - textEditorsWithTerminal: Text editors with integrated terminal/multiplexing support
# - videoTools: Cross-platform video recording and playback tools
# - guiTestTools: GUI testing tools for headless environments (Linux-only)
# - containerRuntimes: Container runtime and orchestration tools (Linux-only)
# - vaapiSupport: VA-API hardware video encoding support (Linux-only)

{ inputs, lib, ... }:
{
  perSystem =
    {
      pkgs,
      inputs',
      system,
      ...
    }:
    let
      inherit (pkgs.stdenv.hostPlatform) isDarwin isLinux;

      # Creates a wrapper script that provides a `-local` suffixed binary for a flake input.
      # This is useful for testing local/pinned versions of tools alongside nixpkgs versions.
      #
      # Arguments:
      #   name: The name of the wrapper binary (e.g., "opencode-local")
      #   executable: The path to the executable to wrap (use lib.getExe or explicit path)
      #
      # Example:
      #   mkLocalWrapper "opencode-local" (lib.getExe inputs'.opencode.packages.default)
      mkLocalWrapper =
        name: executable:
        pkgs.writeShellScriptBin name ''
          exec ${executable} "$@"
        '';

      # Creates a wrapper for a flake input's default package, automatically resolving
      # the executable path. Handles both modern `packages.default` and legacy
      # `defaultPackage` outputs.
      #
      # Arguments:
      #   name: The name of the wrapper binary (e.g., "opencode-local")
      #   flakeInput: The flake input (from inputs, not inputs')
      #
      # Example:
      #   mkFlakeInputWrapper "opencode-local" inputs.opencode
      #   mkFlakeInputWrapper "goose-local" inputs.goose
      mkFlakeInputWrapper =
        name: flakeInput:
        let
          # Prefer packages.${system}.default, fall back to defaultPackage.${system}
          pkg =
            if flakeInput ? packages.${system}.default then
              flakeInput.packages.${system}.default
            else if flakeInput ? defaultPackage.${system} then
              flakeInput.defaultPackage.${system}
            else
              throw "Flake input has neither packages.${system}.default nor defaultPackage.${system}";
        in
        mkLocalWrapper name (lib.getExe pkg);

      # Wrapper for opencode from flake input (provides `opencode-local` binary)
      opencode-local-wrapper = mkFlakeInputWrapper "opencode-local" inputs.opencode;

      # Wrapper for goose from flake input (provides `goose-local` binary)
      goose-local-wrapper = mkFlakeInputWrapper "goose-local" inputs.goose;

      # numtide/nix-ai-tools renamed this package from `claude-code-acp`
      # to `claude-agent-acp`. Keep accepting the old name so older lock files
      # remain evaluable while newer lock files pick up the renamed package.
      claude-code-acp-package =
        inputs'.nix-ai-tools.packages.claude-code-acp or inputs'.nix-ai-tools.packages.claude-agent-acp;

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
        exec ${pkgs.claude-code}/bin/claude --mcp-config "$CONFIG_FILE" "$@"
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

    in
    {
      legacyPackages = {
        # Utility functions for creating local wrapper scripts
        # Exposed for reuse by other modules
        inherit mkLocalWrapper mkFlakeInputWrapper;

        # AI-powered coding assistants and related tools
        # Includes both nixpkgs packages and external flake inputs
        aiCodingAgents =
          lib.optional (pkgs ? goose-cli) pkgs.goose-cli
          ++ [
            pkgs.claude-code
            pkgs.gemini-cli
            pkgs.opencode
            pkgs.qwen-code
            pkgs.cursor-cli
            inputs'.nix-ai-tools.packages.codex
            opencode-local-wrapper
            goose-local-wrapper
            claude-with-playwright
            inputs'.nix-ai-tools.packages.copilot-cli
            inputs'.nix-ai-tools.packages.crush
            # inputs'.nix-ai-tools.packages.groq-code-cli
            inputs'.nix-ai-tools.packages.amp
            claude-code-acp-package
            inputs'.nix-ai-tools.packages.codex-acp
            inputs'.nix-ai-tools.packages.ccusage
            inputs'.nix-ai-tools.packages.ccusage-codex
          ]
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
          pkgs.emacs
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
          pkgs.emacs
        ];

        # Cross-platform video tools for testing and recording
        videoTools = [
          pkgs.ffmpeg-full # Video recording/streaming (includes x11grab for X11 capture)
          pkgs.mpv # Video player for live streaming
        ];

        # VA-API support for hardware-accelerated video encoding (Linux-only)
        # Required for wl-screenrec and other hardware-accelerated video tools
        vaapiSupport = pkgs.lib.optionals isLinux [
          pkgs.libva # VA-API library
          pkgs.libva-utils # vainfo and other VA-API utilities
          pkgs.intel-media-driver # Intel VAAPI driver for newer Intel GPUs (Broadwell+)
        ];

        # GUI testing tools for headless environments (Linux-only)
        # These packages require Linux-specific features: X11 server, Wayland compositors, VAAPI
        guiTestTools = pkgs.lib.optionals isLinux [
          pkgs.xorg.xorgserver # Xvfb for virtual display
          pkgs.xorg.xdpyinfo # Display info for verifying X11 is working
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
        ];

        # Version control systems
        versionControlSystems = [
          pkgs.git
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
          pkgs.commitlint # Commit message linting
          pkgs.cargo-sort # Cargo.toml dependency sorting
          pkgs.ripgrep # Used by check-merge-conflict hook
        ];

        # Cargo/Rust development tools
        cargoTools = [
          pkgs.cargo-outdated
          pkgs.cargo-nextest
          pkgs.cargo-insta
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

        # Data processing and query tools
        # JSON, YAML, and other structured data manipulation utilities
        dataProcessingTools = [
          pkgs.jq
        ];

        # Native build tooling for Rust crates needing system libs
        nativeBuildTools = [
          pkgs.pkg-config
          pkgs.openssl
          pkgs.openssl.dev
          pkgs.zlib.dev
        ];
      };
    };
}
