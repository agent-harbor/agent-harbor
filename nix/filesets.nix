# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Centralized fileset definitions for Agent Harbor.
#
# This module defines all lib.fileset values used across the flake:
#  - Exposes them as legacyPackages.filesets for consumption in other modules
#    (e.g. packages.nix uses filesets.rustWorkspace as the Rust build source).
#  - Exposes ciPatterns at the flake level for the analyze-changes CI job, which
#    uses simple path-prefix patterns derived from the fileset definitions to
#    determine which CI areas are affected by a given PR.
#
# CI area → CI jobs mapping (informational):
#   rustWorkspace  → ci.yml: lint, test, build-linux-packages, verify-*
#                    fs-tests.yml: fuse-harness, pjdfstest
#                    gui-tests.yml: all jobs
#                    backstore-macos.yml: test-backstore-macos
#                    nix-ci.yml: build-package
#   webui          → ci.yml: webui
#                    webui-tests.yml: all jobs
#   electronApp    → electron-tests.yml: all jobs
#   nixConfig      → nix-ci.yml: build-devshell, build-package
#   docs           → nix-ci.yml: build-install-script, deploy-sites.yml
#   scripts        → nix-ci.yml: build-install-script, ci.yml: build-linux-packages
#   tests          → ci.yml: test, nix-ci.yml: test-distro
#   packaging      → ci.yml: build-linux-packages, verify-*

{ lib, ... }:
let
  fs = lib.fileset;

  cargoToml = builtins.fromTOML (builtins.readFile ../Cargo.toml);

  # Top-level source directories that contain workspace members (e.g. "crates/", "bins/").
  # Computed dynamically from Cargo.toml so it stays in sync automatically.
  workspaceMemberTopDirs = lib.unique (
    map (m: lib.head (lib.splitString "/" m) + "/") cargoToml.workspace.members
  );

  # Full repo-relative paths for each workspace member (for the Nix fileset).
  workspaceMemberPaths = map (m: ../. + "/${m}") cargoToml.workspace.members;

  # ---------------------------------------------------------------------------
  # Fileset definitions (using lib.fileset)
  # ---------------------------------------------------------------------------

  # All files required for a Rust workspace build (cargo build / cargo test).
  # Includes the workspace root config, the root library crate, shared assets,
  # all workspace member crates, and optionally the pre-built WebUI CSR bundle.
  #
  # The webui/app/dist/client directory is included via maybeMissing: when
  # pre-built CSR assets exist (built by CI before `nix build`), they are
  # included so rust-embed picks them up at compile time.  The assets must be
  # `git add`-ed for flakes to see them (flakes only see git-tracked files).
  # When absent, `allow_missing = true` in the rust-embed derive macro makes
  # the embed empty — the binary still compiles but serves a "not available"
  # page at the webui endpoint.
  # See: crates/ah-rest-server/src/webui_assets.rs
  rustWorkspace = fs.unions (
    [
      ../Cargo.toml
      ../Cargo.lock
      # FIXME: uncomment when we bring it back
      # ../rust-toolchain.toml
      ../clippy.toml
      ../rustfmt.toml
      ../src # root workspace library crate
      ../assets
      ../resources
      ../specs # may be embedded via include_str! macros
      (fs.maybeMissing ../webui/app/dist/client)
    ]
    ++ workspaceMemberPaths
  );

  # WebUI frontend: TypeScript/React app, mock server, e2e test suite.
  webui = fs.unions [ ../webui ];

  # Electron desktop application and shared JS libraries.
  electronApp = fs.unions [
    ../electron-app
    (fs.maybeMissing ../js-libs)
  ];

  # Nix flake configuration: all modules, package definitions, and lock file.
  nixConfig = fs.unions [
    ../nix
    ../flake.nix
    ../flake.lock
  ];

  # Documentation, specifications, and docs-site application sources.
  docs = fs.unions [
    ../docs
    ../specs
    ../apps
    ../assets
    ../resources
  ];

  # CI scripts, GitHub Actions workflows, and build tooling.
  scripts = fs.unions [
    ../scripts
    ../.github
  ];

  # Integration tests, test fixtures, and test setup scripts.
  # Note: Rust workspace test crates (under tests/) are covered by rustWorkspace.
  tests = fs.unions [
    ../tests
    (fs.maybeMissing ../test-fixtures)
    (fs.maybeMissing ../setup-tests)
    (fs.maybeMissing ../fixtures)
  ];

  # Packaging configs and deployment/infrastructure definitions.
  packaging = fs.unions [
    (fs.maybeMissing ../packaging)
    (fs.maybeMissing ../deploy)
    (fs.maybeMissing ../infra)
  ];

  # Collect all named filesets.
  filesets = {
    inherit
      rustWorkspace
      webui
      electronApp
      nixConfig
      docs
      scripts
      tests
      packaging
      ;
  };

  # ---------------------------------------------------------------------------
  # CI path patterns (derived from the fileset definitions above)
  #
  # Each pattern is either:
  #   - A directory prefix ending in "/" (matches any file inside)
  #   - An exact relative file path (matches only that file)
  #
  # Used by .github/workflows/analyze-changes.yml to detect which CI areas
  # are affected by the files changed in a pull request.
  # ---------------------------------------------------------------------------
  ciPatterns = {
    rustWorkspace = [
      "Cargo.toml"
      "Cargo.lock"
      "clippy.toml"
      "rustfmt.toml"
      "src/"
      "assets/"
      "resources/"
      "specs/"
    ]
    ++ workspaceMemberTopDirs; # e.g. ["bins/" "crates/" "tests/"]

    webui = [ "webui/" ];

    electronApp = [
      "electron-app/"
      "js-libs/"
    ];

    nixConfig = [
      "nix/"
      "flake.nix"
      "flake.lock"
    ];

    docs = [
      "docs/"
      "specs/"
      "apps/"
      "assets/"
      "resources/"
    ];

    scripts = [
      "scripts/"
      ".github/"
    ];

    tests = [
      "tests/"
      "test-fixtures/"
      "setup-tests/"
      "fixtures/"
    ];

    packaging = [
      "packaging/"
      "deploy/"
      "infra/"
    ];
  };

in
{
  # Expose filesets via perSystem legacyPackages so other modules (e.g. packages.nix)
  # can access them without re-computing or duplicating path logic.
  perSystem =
    { ... }:
    {
      legacyPackages.filesets = filesets;
    };

  # Expose CI patterns at the flake level for the analyze-changes workflow.
  # Access via: nix eval --json '.#ciPatterns'
  flake.ciPatterns = ciPatterns;
}
