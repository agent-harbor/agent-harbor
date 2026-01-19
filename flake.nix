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
    inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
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
        ./nix/package-sets.nix
        ./nix/packages.nix
        ./nix/devshell.nix
      ];
    };
}
