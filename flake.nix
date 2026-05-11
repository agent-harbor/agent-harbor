{
  description = "Agent Harbor";

  # ============================================================================
  # Playwright Version Management
  # ============================================================================
  #
  # This project uses Playwright for browser automation testing. To ensure
  # reliability and prevent "browser not found" errors, we maintain strict
  # version alignment between:
  #
  # 1. Nix package: pkgs.playwright-driver (from nixpkgs)
  # 2. Yarn packages: @playwright/test in package.json files
  #
  # WHY IS THIS CRITICAL?
  # ---------------------
  # Playwright's JavaScript code expects specific browser binary revisions.
  # If the @playwright/test version doesn't match playwright-driver.browsers,
  # Playwright will look for browser binaries that don't exist, causing errors.
  #
  # WHEN UPDATING DEPENDENCIES:
  # ---------------------------
  # 1. When running `nix flake update` (which may update nixpkgs):
  #    a) Run the automated synchronization script:
  #       $ just sync-playwright-install
  #
  #    Or manually:
  #    a) Check the new playwright-driver version:
  #       $ nix eval nixpkgs#playwright-driver.version
  #    b) Update ALL package.json files to use the exact same version:
  #       - webui/e2e-tests/package.json
  #       - electron-app/package.json
  #
  # 2. When updating yarn packages:
  #    - Do NOT use semver ranges (^, ~) for @playwright/test
  #    - Always use exact versions matching nix (e.g., "1.52.0")
  #
  # AUTOMATED VALIDATION:
  # ---------------------
  # The devShell automatically validates version alignment on entry.
  # If versions don't match, you'll see a warning with instructions.
  #
  # BROWSER REVISION DETECTION:
  # ---------------------------
  # Chromium browser revisions are detected dynamically at runtime by scanning
  # the playwright-driver.browsers directory. This eliminates hardcoded revision
  # numbers that become stale during nixpkgs updates.
  #
  # For more details, see:
  # - specs/Research/Using-Playwright-with-Nix.md
  # - nix/devshell.nix (validation logic)
  # ============================================================================

  outputs =
    inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];

      imports = [
        # Note: pre-commit hooks are configured via the manually-maintained
        # .pre-commit-config.yaml file (cross-platform, uses prek).
        ./nix/ah-status-lint.nix
        ./nix/package-sets
        ./nix/filesets.nix # must come before packages.nix (provides legacyPackages.filesets)
        ./nix/packages.nix
        ./nix/vm-recipes
        ./nix/devshell.nix
        ./nix/nixos-modules.nix
      ];

      # Re-export bundler functions directly on the flake output.
      # We intentionally bypass flake-parts' perSystem bundlers option because
      # its `types.functionTo` wraps plain lambdas into functors (attrsets with
      # __functor), which `nix flake check` rejects ("bundler must be a function").
      # Setting them here preserves the raw lambdas from the upstream inputs.
      flake.bundlers =
        let
          linuxSystems = [
            "x86_64-linux"
            "aarch64-linux"
          ];
          mkBundlers =
            system:
            (inputs.bundlers.bundlers.${system} or { })
            // (
              let
                appimage = inputs.nix-appimage.bundlers.${system} or { };
              in
              if appimage ? default then { toAppImageNS = appimage.default; } else { }
            );
        in
        builtins.listToAttrs (
          map (system: {
            name = system;
            value = mkBundlers system;
          }) linuxSystems
        );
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
    # Codex is now sourced from numtide/nix-ai-tools (binary cache)
    # instead of our fork. The --rollout-hook patch is no longer needed
    # since snapshots are triggered by the command trace shim.
    # See: specs/Public/AHR-Event-Fusion.md § Snapshot Trigger Policy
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
      # Pin to a known-working revision. Latest requires bun >= 1.3.13 but
      # nixpkgs provides 1.3.10. OpenCode from nixpkgs (pkgs.opencode)
      # provides the user-facing binary at the nixpkgs-compatible version.
      url = "github:anomalyco/opencode?rev=6ddced4c35f2692055eab051f1b2f9b9dfb78d2e";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    goose = {
      # Pin to a known-working revision. Unpinning to latest causes nix build
      # failures due to missing outputHashes for opentelemetry-0.31.0 git dep.
      # Goose from nixpkgs (pkgs.goose-cli v1.28.0) provides the user-facing binary.
      # This input is only used for the goose-local wrapper.
      url = "github:blocksense-network/goose?rev=24d79724742ff893ae1ed33356547d6dd98f6cbb";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    osx-kvm = {
      url = "github:kholia/OSX-KVM";
      flake = false;
    };

    # Linux package bundlers for generating .deb, .rpm, and AppImage packages
    # from Nix derivations. Used via `nix bundle --bundler` CLI commands.
    # See: https://github.com/NixOS/bundlers
    bundlers = {
      url = "github:NixOS/bundlers";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    # Alternative AppImage bundler with User Namespace support.
    # Produces self-contained AppImage executables for Linux.
    # See: https://github.com/ralismark/nix-appimage
    nix-appimage = {
      url = "github:ralismark/nix-appimage";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  nixConfig = {
    extra-substituters = [ "https://agent-harbor.cachix.org" ];
    extra-trusted-public-keys = [
      "agent-harbor.cachix.org-1:2x123W9OUoHUzXoSvPv2CRXPo7rjLKAOd6/MkaHFNRA="
    ];
  };
}
