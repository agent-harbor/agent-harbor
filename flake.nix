{
  description = "Agent Harbor";

  nixConfig = {
    extra-substituters = [
      "https://agent-harbor.cachix.org"
      "https://mcl-public-cache.cachix.org"
    ];
    extra-trusted-public-keys = [
      "agent-harbor.cachix.org-1:2x123W9OUoHUzXoSvPv2CRXPo7rjLKAOd6/MkaHFNRA="
      "mcl-public-cache.cachix.org-1:OcUzMeoSAwNEd3YCaEbNjLV5/Gd+U5VFxdN2WGHfpCI="
    ];
  };

  # IMPORTANT: Do NOT use `git+file:./vendor/<submodule>` style URLs for flake inputs!
  # Submodule-based subflakes cause `narHash` mismatch errors in CI because the hash
  # of the submodule content differs between local checkouts and CI environments.
  # Always reference the upstream GitHub URL directly (e.g., `github:owner/repo`).
  inputs = {
    nixos-modules.url = "github:metacraft-labs/nixos-modules";

    nixpkgs.follows = "nixos-modules/nixpkgs-unstable";
    # TODO: Replace with fenix
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    git-hooks.follows = "nixos-modules/git-hooks-nix";
    flake-parts.follows = "nixos-modules/flake-parts";

    nix-ai-tools = {
      url = "github:numtide/nix-ai-tools";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.treefmt-nix.follows = "nixos-modules/treefmt-nix";
    };
    codex = {
      url = "github:blocksense-network/codex";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    sosumi-docs-downloader = {
      url = "git+https://github.com/blocksense-network/sosumi-docs-downloader.git";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.git-hooks.follows = "git-hooks";
      inputs.rust-overlay.follows = "rust-overlay";
    };
    pjdfstest-src = {
      url = "github:pjd/pjdfstest";
      flake = false;
    };
    codetracer-python-recorder = {
      url = "github:metacraft-labs/codetracer-python-recorder?dir=nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    opencode = {
      # WARN: `rev` should be kept in sync with <./.git/modules/vendor/opencode/HEAD>
      url = "github:anomalyco/opencode?rev=6ddced4c35f2692055eab051f1b2f9b9dfb78d2e";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    goose = {
      # WARN: `rev` should be kept in sync with <./.git/modules/vendor/goose/HEAD>
      # Using blocksense-network fork which has the crunchy outputHash fix
      # For local development with the vendor submodule, use NIX_FLAKE_OVERRIDE_INPUTS
      # in your .env file. See .env.example for details.
      url = "github:blocksense-network/goose?rev=24d79724742ff893ae1ed33356547d6dd98f6cbb";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs@{
      self,
      nixpkgs,
      rust-overlay,
      git-hooks,
      nix-ai-tools,
      codex,
      sosumi-docs-downloader,
      pjdfstest-src,
      codetracer-python-recorder,
      opencode,
      goose,
      flake-parts,
      ...
    }:
    flake-parts.lib.mkFlake { inherit inputs; } (
      { config, lib, ... }:
      rec {
        systems = [
          "x86_64-linux"
          "aarch64-linux"
          "x86_64-darwin"
          "aarch64-darwin"
        ];

        imports = [
          ./nix/pre-commit.nix
          ./nix/rust-toolchain.nix
          ./nix/ah-status-lint.nix
        ];

        flake =
          let
            forAllSystems = nixpkgs.lib.genAttrs systems;

            # CodeTracer Python recorder package (available for both packages and devShells)
            codetracerPythonRecorderForSystem =
              system: codetracer-python-recorder.packages.${system}.codetracer-python-recorder;

            # AI coding agent packages (shared between packages and devShells)
            aiCodingAgentsForSystem =
              system:
              let
                pkgs = import nixpkgs {
                  inherit system;
                  overlays = [ rust-overlay.overlays.default ];
                  config.allowUnfree = true;
                };
                # Wrapper for opencode from flake input (provides `opencode-local` binary)
                opencode-local-wrapper = pkgs.writeShellScriptBin "opencode-local" ''
                  exec ${lib.getExe opencode.packages.${system}.default} "$@"
                '';
                # Wrapper for goose from flake input (provides `goose-local` binary)
                # Note: goose uses legacy `defaultPackage` output instead of `packages`
                goose-local-wrapper = pkgs.writeShellScriptBin "goose-local" ''
                  exec ${goose.defaultPackage.${system}}/bin/goose "$@"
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
              in
              [
                pkgs.goose-cli
                pkgs.claude-code
                pkgs.gemini-cli
                pkgs.opencode
                pkgs.qwen-code
                pkgs.cursor-cli
                pkgs.windsurf
                codex.packages.${system}.codex-rs
                opencode-local-wrapper
                goose-local-wrapper
                claude-with-playwright
                nix-ai-tools.packages.${system}.copilot-cli
                nix-ai-tools.packages.${system}.crush
                # nix-ai-tools.packages.${system}.groq-code-cli
                nix-ai-tools.packages.${system}.amp
                nix-ai-tools.packages.${system}.claude-code-acp
                nix-ai-tools.packages.${system}.codex-acp
                nix-ai-tools.packages.${system}.ccusage
                nix-ai-tools.packages.${system}.ccusage-codex
              ];

          in
          {
            packages = forAllSystems (
              system:
              let
                pkgs = import nixpkgs {
                  inherit system;
                  overlays = [ rust-overlay.overlays.default ];
                  config.allowUnfree = true; # Allow unfree packages like claude-code
                };
                legacyAgentTask = pkgs.stdenv.mkDerivation {
                  pname = "agent-task-scripts";
                  version = "0.1.0";
                  src = null;
                  dontUnpack = true;
                  installPhase = ''
                    runHook preInstall

                    mkdir -p "$out/bin"
                    cp -r ${./bin}/. "$out/bin/"
                    chmod -R +x "$out/bin"

                    mkdir -p "$out/legacy"
                    cp -r ${./legacy}/. "$out/legacy/"

                    runHook postInstall
                  '';
                  meta = with pkgs.lib; {
                    description = "Legacy Ruby agent-task scripts bundled with their relative library files";
                    license = licenses.mit;
                  };
                };
                ah-script = pkgs.writeShellScriptBin "ah" ''
                  PATH=${
                    pkgs.lib.makeBinPath (
                      (aiCodingAgentsForSystem system)
                      ++ [
                        pkgs.asciinema
                      ]
                    )
                  }:$PATH
                  exec ${pkgs.ruby}/bin/ruby ${legacyAgentTask}/bin/agent-task "$@"
                '';
                get-task = pkgs.writeShellScriptBin "get-task" ''
                  exec ${pkgs.ruby}/bin/ruby ${legacyAgentTask}/bin/get-task "$@"
                '';
                start-work = pkgs.writeShellScriptBin "start-work" ''
                  exec ${pkgs.ruby}/bin/ruby ${legacyAgentTask}/bin/start-work "$@"
                '';
                legacy-cloud-agent-utils = pkgs.symlinkJoin {
                  name = "agent-utils";
                  paths = [
                    get-task
                    start-work
                  ];
                };
                fs = lib.fileset;
                rustWorkspaceFiles = fs.unions [
                  ./Cargo.toml
                  ./Cargo.lock
                  # FIXME: uncomment when we bring it back
                  # ./rust-toolchain.toml
                  ./clippy.toml
                  ./rustfmt.toml
                  ./src
                  ./crates
                  ./bins
                  ./tests
                  ./assets
                  ./resources
                  ./specs
                ];
                rustWorkspaceSource = fs.toSource {
                  root = ./.;
                  fileset = rustWorkspaceFiles;
                };
                hostIsLinux = pkgs.stdenv.hostPlatform.isLinux;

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

                # Build the ah and ah-fs-snapshot-daemon binaries from the workspace
                ah-binary = pkgs.rustPlatform.buildRustPackage rec {
                  pname = "agent-harbor-cli";
                  version = "0.1.0";
                  src = rustWorkspaceSource;
                  cargoLock = {
                    lockFile = ./Cargo.lock;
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
                ah-fs-snapshot-daemon-binary = pkgs.rustPlatform.buildRustPackage rec {
                  pname = "agent-harbor-daemon";
                  version = "0.1.0";
                  src = rustWorkspaceSource;
                  cargoLock = {
                    lockFile = ./Cargo.lock;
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
                # Build ah-followerd binary from the workspace
                # This is the follower daemon for multi-OS fleet testing
                # We wrap it with patchelf to make it use the system dynamic linker
                # so it can run in Ubuntu VMs without Nix store dependencies
                ah-followerd-binary-unwrapped = pkgs.rustPlatform.buildRustPackage rec {
                  pname = "ah-followerd";
                  version = "0.1.0";
                  src = rustWorkspaceSource;
                  cargoLock = {
                    lockFile = ./Cargo.lock;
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
                # Combine both binaries into the agent-harbor package
                agent-harbor = pkgs.symlinkJoin {
                  name = "agent-harbor";
                  paths = [
                    ah-binary
                    ah-fs-snapshot-daemon-binary
                    sandbox-tools
                  ];
                };
                pjdfstest = pkgs.stdenv.mkDerivation {
                  pname = "pjdfstest";
                  version = "master";
                  src = pjdfstest-src;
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

                # VM image fetchers for multi-OS testing
                isoFetchers = import ./nix/vm-recipes/lib/iso-fetchers.nix { inherit pkgs; };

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
                  if hostIsLinux then import ./nix/vm-recipes/builders/linux { inherit pkgs lib; } else null;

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
                ah = ah-binary;
                ah-fs-snapshot-daemon = ah-fs-snapshot-daemon-binary;
                ah-followerd = ah-followerd-binary;
                agent-harbor = agent-harbor;
                sandbox-tools = sandbox-tools;
                legacy-cloud-agent-utils = legacy-cloud-agent-utils;
                pjdfstest = pjdfstest;
                sosumi-docs-downloader = sosumi-docs-downloader.packages.${system}.sosumi-docs-downloader;
                codetracer-python-recorder = codetracerPythonRecorderForSystem system;
                # Claude with Playwright wrapper - reference from aiCodingAgentsForSystem
                # This extracts the wrapper from the list for standalone package export
                claude-with-playwright =
                  let
                    agents = aiCodingAgentsForSystem system;
                    # Find the claude-with-playwright wrapper in the list
                    findByName = name: list: lib.findFirst (x: x.pname or x.name or "" == name) null list;
                  in
                  findByName "claude-with-playwright" agents;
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
              )
            );

            devShells = forAllSystems (
              system:
              let
                pkgs = import nixpkgs {
                  inherit system;
                  overlays = [ rust-overlay.overlays.default ];
                  config.allowUnfree = true; # Allow unfree packages like claude-code
                };
                hostIsDarwin = pkgs.stdenv.hostPlatform.isDarwin;
                hostIsLinux = pkgs.stdenv.hostPlatform.isLinux;

                # CodeTracer Python recorder
                codetracerPythonRecorder = codetracer-python-recorder.packages.${system}.codetracer-python-recorder;

                # Yarn plugins
                yarnOutdated = pkgs.fetchurl {
                  # mskelton's redirect for Yarn v4 bundle
                  url = "https://go.mskelton.dev/yarn-outdated/v4";
                  sha256 = "1bhcl1sb8y7x29iy40v2gs23jkw6hyhqc3a3wbcq559jzmfqh49y";
                };

                # Common packages for all systems
                commonPackages = (aiCodingAgentsForSystem system) ++ [
                  config.allSystems.${system}.legacyPackages.rustToolchain
                  config.allSystems.${system}.legacyPackages.rustToolchainNightly
                  pkgs.just
                  pkgs.ruby
                  (pkgs.python3.withPackages (ps: [
                    ps.pyyaml
                    ps.pexpect
                    ps.ptyprocess
                    ps.pytest
                    ps.pyzmq
                    codetracerPythonRecorder
                  ]))
                  pkgs.ruby
                  pkgs.bundler
                  pkgs.rubocop
                  pkgs.git
                  pkgs.lazygit
                  pkgs.fossil
                  pkgs.mercurial
                  pkgs.jujutsu
                  pkgs.nodejs # for npx-based docson helper
                  pkgs.yarn-berry # Yarn PnP package manager
                  # Mermaid validation (diagram syntax)
                  (pkgs.nodePackages."@mermaid-js/mermaid-cli")
                  pkgs.noto-fonts

                  # Markdown linting & link/prose checking
                  pkgs.nodePackages.markdownlint-cli2
                  pkgs.lychee
                  pkgs.vale
                  pkgs.nodePackages.cspell
                  pkgs.nodePackages.prettier
                  # Commit message linting
                  pkgs.nodePackages."@commitlint/cli"
                  pkgs.shfmt
                  pkgs.taplo
                  pkgs.addlicense

                  # Autotools for building C projects (pjdfstest, etc.)
                  pkgs.autoconf
                  pkgs.automake
                  pkgs.libtool

                  # pkgs.nodePackages."ajv-cli" # JSON Schema validator

                  # WebUI testing
                  # Playwright driver and browsers (bundled system libs for headless testing)
                  pkgs.playwright-driver # The driver itself
                  pkgs.playwright-driver.browsers # Bundled browsers with required libs
                  # Server management utilities for test orchestration
                  pkgs.netcat # For port checking (nc command)
                  pkgs.procps # For process management (pgrep, kill, etc.)
                  pkgs.which # For command lookup (used by cargo-test-catalog Y004 rule)
                  pkgs.process-compose # Process orchestration for API testing

                  # Terminal recording and sharing
                  pkgs.asciinema # Terminal session recorder
                  pkgs.fzf
                  pkgs.sqlite # For examining the databases of Cursor and VS Code

                  # ASCII art tools for logo conversion
                  pkgs.chafa

                  # Cargo tools
                  pkgs.cargo-outdated
                  pkgs.cargo-nextest
                  pkgs.cargo-insta

                  # Pre-commit tool for manual hook execution
                  pkgs.pre-commit

                  # OpenSSL for Rust crates that require it
                  pkgs.openssl

                  # Network utilities for proxy setup
                  pkgs.netcat
                  # Additional compression libraries for mitmproxy addon
                  pkgs.python3Packages.brotli
                  pkgs.python3Packages.zstandard

                  # Filesystem testing
                  (self.packages.${system}.pjdfstest) # POSIX filesystem test suite for FUSE testing

                  # Native build tooling for Rust crates needing system libs
                  pkgs.pkg-config
                  pkgs.openssl.dev
                  pkgs.zlib.dev

                  # CodeTracer Python recorder
                  codetracerPythonRecorder

                  # Python package manager for benchmark harnesses
                  pkgs.uv # Fast Python package installer (used by Terminal-Bench, Harbor)
                ];

                ah-mux-test-tools = [
                  pkgs.ncurses
                  pkgs.tmux
                  pkgs.screen
                  pkgs.zellij
                  pkgs.kitty
                  pkgs.wezterm
                  pkgs.neovim
                  pkgs.vim
                  pkgs.emacs
                ]
                ++ pkgs.lib.optionals hostIsLinux [
                  pkgs.tilix
                  pkgs.ghostty
                ]
                ++ pkgs.lib.optionals hostIsDarwin [
                  pkgs.iterm2
                ];

                # Patched wf-recorder for headless Wayland recording
                # The upstream wf-recorder has a bug where headless wlroots compositors produce
                # frames with inconsistent colorspace metadata, causing FFmpeg's buffersrc filter
                # to reject frames after the first one. This patch normalizes colorspace metadata
                # on every frame before passing to FFmpeg.
                # See: nix/patches/wf-recorder-headless-colorspace.patch
                wf-recorder-patched = pkgs.wf-recorder.overrideAttrs (old: {
                  patches = (old.patches or [ ]) ++ [
                    ./nix/patches/wf-recorder-headless-colorspace.patch
                  ];
                });

                # Cross-platform video tools for testing and recording
                videoTools = [
                  pkgs.ffmpeg-full # Video recording/streaming (includes x11grab for X11 capture)
                  pkgs.mpv # Video player for live streaming
                ];

                # GUI testing tools for headless environments (Linux-only)
                # These packages require Linux-specific features: X11 server, Wayland compositors, VAAPI
                gui-test-tools = pkgs.lib.optionals hostIsLinux [
                  pkgs.xorg.xorgserver # Xvfb for virtual display
                  pkgs.xorg.xdpyinfo # Display info for verifying X11 is working
                  pkgs.weston # Wayland compositor for headless testing
                  pkgs.cage # Wlroots-based kiosk Wayland compositor (passive headless - no render loop)
                  pkgs.sway # Sway compositor with proper headless output management and active render loop
                  pkgs.wayland-utils # wayland-info for verifying Wayland is working
                  wf-recorder-patched # Patched Wayland video recording (fixes headless colorspace bug)
                  pkgs.wl-screenrec # Alternative Wayland recorder with hardware encoding (requires VAAPI)
                  # VAAPI support for hardware-accelerated video encoding (required for wl-screenrec)
                  pkgs.libva # VA-API library
                  pkgs.libva-utils # vainfo and other VA-API utilities
                  pkgs.intel-media-driver # Intel VAAPI driver for newer Intel GPUs (Broadwell+)
                ];

                # Linux-specific packages
                linuxPackages = (
                  pkgs.lib.optionals hostIsLinux [
                    # Use Chromium on Linux for mermaid-cli's Puppeteer
                    pkgs.chromium
                    # Linux-only filesystem utilities for snapshot functionality
                    pkgs.btrfs-progs # Btrfs utilities for subvolume snapshots
                    # Container runtimes for testing container workloads in sandbox
                    pkgs.docker
                    pkgs.podman
                    pkgs.docker-compose
                    pkgs.incus
                    # System monitoring tools for performance tests
                    pkgs.procps # ps, top, etc. for memory monitoring
                    # TODO: it should be possible to enable mitmproxy on macOS, but there
                    #       is a wrong definition in the upstream derivations at the moment
                    #      (this was broken in a flake update in December 2025; Recheck on the next update)
                    # MITM proxy for inspecting HTTPS traffic
                    pkgs.mitmproxy
                    # Seccomp library for sandboxing functionality
                    pkgs.libseccomp # Required for seccomp-based sandboxing
                    pkgs.pkg-config # Required for libseccomp-sys to find libseccomp
                    # User-mode networking for sandboxed processes
                    pkgs.slirp4netns # Required for --allow-network in sandbox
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
                darwinPackages = pkgs.lib.optionals hostIsDarwin [
                  # Xcode environment wrapper
                  (pkgs.xcodeenv.composeXcodeWrapper {
                    versions = [ "16.0" ]; # Match your installed Xcode version
                  })
                  # Apple SDK frameworks
                  # pkgs.darwin.apple_sdk.frameworks.CoreFoundation
                  # pkgs.darwin.apple_sdk.frameworks.Security
                  # macOS-specific tools
                  pkgs.lima # Linux virtual machines on macOS
                  # Xcode project generation
                  pkgs.xcodegen
                  # Provide a reproducible Chrome for Puppeteer on macOS (unfree)
                  pkgs.google-chrome
                ];

                # All packages combined
                allPackages =
                  commonPackages
                  ++ linuxPackages
                  ++ darwinPackages
                  ++ config.allSystems.${system}.pre-commit.settings.enabledPackages
                  ++ ah-mux-test-tools
                  ++ videoTools
                  ++ gui-test-tools;

                # Platform-specific shell hook additions
                exportLinuxEnvVars =
                  if hostIsLinux then
                    ''
                      export PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH="${pkgs.playwright-driver.browsers}/chromium-1181/chrome-linux/chrome"
                      export PLAYWRIGHT_CHROMIUM_EXECUTABLE="${pkgs.playwright-driver.browsers}/chromium-1181/chrome-linux/chrome"
                      export PUPPETEER_EXECUTABLE_PATH="${pkgs.chromium}/bin/chromium"
                      # VAAPI driver path for hardware video encoding (used by wl-screenrec and other tools)
                      export LIBVA_DRIVERS_PATH="${pkgs.intel-media-driver}/lib/dri"
                    ''
                  else
                    "";

                exportDarwinEnvVars =
                  if hostIsDarwin then
                    ''
                      # Clean up environment variables that might point to wrong tools
                      unset DEVELOPER_DIR
                      unset SDKROOT
                      export PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH="${pkgs.playwright-driver.browsers}/chromium-1181/chrome-mac/Chromium.app/Contents/MacOS/Chromium"
                      export PLAYWRIGHT_CHROMIUM_EXECUTABLE="${pkgs.playwright-driver.browsers}/chromium-1181/chrome-mac/Chromium.app/Contents/MacOS/Chromium"
                      export PUPPETEER_EXECUTABLE_PATH="${pkgs.google-chrome}/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"

                      # SIP-safe sandbox tools for DYLD_INSERT_LIBRARIES injection
                      # macOS SIP (System Integrity Protection) strips DYLD_INSERT_LIBRARIES from
                      # binaries under /bin, /usr/bin, etc. This directory provides Nix-compiled
                      # equivalents that don't have this limitation.
                      export AH_SANDBOX_TOOLS_DIR="${config.flake.packages.${system}.sandbox-tools}"

                      # Include macFUSE's pkg-config path for FUSE host builds
                      # macFUSE is an external dependency (kernel extension) that can't be nix-managed
                      # Note: nix's pkg-config wrapper uses PKG_CONFIG_PATH_FOR_TARGET, not PKG_CONFIG_PATH
                      export PKG_CONFIG_PATH="/usr/local/lib/pkgconfig''${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
                      export PKG_CONFIG_PATH_FOR_TARGET="/usr/local/lib/pkgconfig''${PKG_CONFIG_PATH_FOR_TARGET:+:$PKG_CONFIG_PATH_FOR_TARGET}"
                    ''
                  else
                    "";

              in
              {
                default = pkgs.mkShell {
                  buildInputs = allPackages;

                  shellHook = ''
                    export PATH="$PATH:$PWD/target/debug"

                    # Make GCC runtime libraries available for pip-installed packages with native extensions
                    # (e.g., numpy, pyarrow). These packages have pre-compiled binaries that expect libstdc++.so.6
                    # to be available in standard FHS paths, but NixOS doesn't use FHS.
                    export LD_LIBRARY_PATH="${pkgs.stdenv.cc.cc.lib}/lib:''${LD_LIBRARY_PATH:-}"
                    # Install git pre-commit hook invoking our Nix-defined hooks
                    ${config.allSystems.${system}.pre-commit.settings.installationScript}

                    # Set default license for addlicense tool
                    export ADDLICENSE_LICENSE="AGPL-3.0-only"

                    # Load Yarn plugins
                    export YARN_PLUGINS="${yarnOutdated}"
                    echo "Loaded yarn-outdated plugin from Nix: $YARN_PLUGINS"

                    echo "Agent harbor development environment loaded${
                      if hostIsDarwin then
                        " (macOS)"
                      else if hostIsLinux then
                        " (Linux)"
                      else
                        ""
                    }"

                    # Playwright setup (use Nix-provided browsers, skip runtime downloads)
                    export PLAYWRIGHT_BROWSERS_PATH="${pkgs.playwright-driver.browsers}"
                    export PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1
                    export PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS=true
                    export PLAYWRIGHT_NODEJS_PATH="${pkgs.nodejs}/bin/node"

                    ${exportLinuxEnvVars}
                    ${exportDarwinEnvVars}

                    export PUPPETEER_PRODUCT=chrome
                    # Use the Nix-provided browser path (fully reproducible)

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
                };
              }
            );
          };
      }
    );
}
