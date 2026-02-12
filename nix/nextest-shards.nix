# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Nextest archive and sharded test derivations using Crane.
#
# This module implements a compile-once-run-many approach for Rust tests:
# 1. Build test binaries and create a nextest archive (heavy compilation step)
# 2. Generate N shard derivations that each run a partition of the tests
#
# The archive is built once and cached, while shard derivations only run tests
# without recompilation. This is efficient for CI parallelization.
#
# Usage in CI:
#   # Build the archive once (cached)
#   nix build .#nextest-archive
#
#   # Run a specific shard (archive is a dependency, pulled from cache)
#   nix build .#rust-tests-shard-1
#   nix build .#rust-tests-shard-2
#   ...
#
#   # Or run all shards locally
#   nix build .#rust-tests-all
#
# Reference: https://nexte.st/book/reusing-builds.html

{
  inputs,
  lib,
  ...
}:
{
  perSystem =
    {
      pkgs,
      self',
      ...
    }:
    let
      inherit (pkgs.stdenv.hostPlatform) isLinux isDarwin;

      # Import crane and configure with our Rust toolchain
      craneLib = (inputs.crane.mkLib pkgs).overrideToolchain self'.legacyPackages.rustToolchain;

      # Rust workspace source files (same as packages.nix)
      fs = lib.fileset;
      rustWorkspaceFiles = fs.unions [
        ../Cargo.toml
        ../Cargo.lock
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

      # Common args for crane derivations
      commonArgs = {
        pname = "agent-harbor";
        version = "0.1.0";
        src = rustWorkspaceSource;
        strictDeps = true;

        nativeBuildInputs = [
          pkgs.pkg-config
        ];

        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ lib.optionals isLinux [ pkgs.libseccomp ]
        ++ lib.optionals isDarwin [
          pkgs.darwin.apple_sdk.frameworks.Security
          pkgs.darwin.apple_sdk.frameworks.SystemConfiguration
        ];
      };

      # Build dependencies only (cached separately for faster rebuilds)
      cargoArtifacts = craneLib.buildDepsOnly commonArgs;

      # Build the nextest archive containing all test binaries
      # This is the "compile once" step - expensive but cached
      nextestArchive = craneLib.mkCargoDerivation (
        commonArgs
        // {
          inherit cargoArtifacts;
          pnameSuffix = "-nextest-archive";

          nativeBuildInputs = commonArgs.nativeBuildInputs ++ [
            pkgs.cargo-nextest
          ];

          # Build all test binaries and create the archive, then build helper
          # binaries and cdylibs that tests invoke at runtime.
          #
          # The nextest archive only contains test binaries (executables produced
          # by `cargo test --no-run`). It does NOT include:
          # - cdylib shared libraries (e.g. libah_command_trace_shim.so)
          # - Helper/tool binaries (e.g. test-exit, tui-testing-cmd, ah-fleetctl)
          #
          # These are built by the non-nix CI via `just build-rust-test-binaries`
          # before running tests. We replicate that here so shard derivations can
          # make them available at the paths tests expect.
          #
          # The list mirrors CARGO_BUILD_RUST_TEST_BINARIES from the Justfile.
          buildPhaseCargoCommand = ''
            cargo nextest archive \
              --workspace \
              --archive-file nextest-archive.tar.zst \
              --cargo-profile test

            cargo build \
              -p fs-snapshots-test-harness \
              -p sbx-helper \
              -p agentfs-daemon \
              -p agentfs-e2e-tests \
              -p debugging-enforcement \
              -p tui-testing \
              -p agent-activity-integration \
              -p agentfs-interpose-shim \
              -p e2e-call-real-shim \
              -p e2e-shim-a \
              -p e2e-shim-b \
              -p e2e-auto-propagation-shim \
              -p e2e-stackable-hooks \
              -p e2e-stackable-hooks-b \
              -p ah-command-trace-shim \
              -p ah-fleetctl \
              -p ah-followerd \
              -p ah-access-pointd \
              -p cgroup-enforcement-tests \
              -p overlay-enforcement-tests
          '';

          # Move the archive and helper artifacts to $out
          installPhaseCommand = ''
            mkdir -p $out
            mv nextest-archive.tar.zst $out/

            # Copy helper binaries and cdylibs that tests need at runtime.
            # Preserve the target/debug/ directory structure so tests can find
            # artifacts via their env!("CARGO_MANIFEST_DIR")-based path resolution
            # (e.g. <workspace_root>/target/debug/deps/libah_command_trace_shim.so).
            mkdir -p $out/target-artifacts/debug/deps

            # Copy ONLY shared libraries from deps/, not all the .rlib/.rmeta junk.
            # The .rlib and .rmeta files are intermediate artifacts that bloat
            # the archive from ~3GB to ~40GB - we only need .so/.dylib cdylibs.
            for f in target/debug/deps/*.{so,dylib}; do
              [ -f "$f" ] && cp "$f" $out/target-artifacts/debug/deps/
            done
            # Also copy any versioned .so files (e.g., libfoo.so.1.2.3)
            for f in target/debug/deps/*.so.*; do
              [ -f "$f" ] && cp "$f" $out/target-artifacts/debug/deps/
            done

            # Copy top-level binaries (test helpers, CLI tools, etc.)
            for f in target/debug/*; do
              [ -f "$f" ] && [ -x "$f" ] && cp "$f" $out/target-artifacts/debug/
            done

            # Strip debug symbols from helper binaries and cdylibs to reduce size.
            # Test binaries in the nextest archive keep their symbols for backtraces,
            # but helpers only need to execute - they don't need debug info.
            for f in $out/target-artifacts/debug/*; do
              [ -f "$f" ] && [ -x "$f" ] && ${pkgs.stdenv.cc.bintools.targetPrefix}strip --strip-debug "$f" 2>/dev/null || true
            done
            for f in $out/target-artifacts/debug/deps/*.{so,dylib}; do
              [ -f "$f" ] && ${pkgs.stdenv.cc.bintools.targetPrefix}strip --strip-debug "$f" 2>/dev/null || true
            done
          '';
          doInstallCargoArtifacts = false;

          # Don't run tests in the archive build step
          doCheck = false;
        }
      );

      # Generate a test shard derivation
      # shard: which partition to run (1-indexed)
      # total: total number of partitions
      mkTestShard =
        { shard, total }:
        pkgs.stdenv.mkDerivation {
          name = "rust-tests-shard-${toString shard}-of-${toString total}";

          # No source needed - we use the pre-built archive
          dontUnpack = true;

          nativeBuildInputs = [
            pkgs.cargo-nextest
            # Needed for running the test binaries
            self'.legacyPackages.rustToolchain
            # Needed to create a dummy git repo so tests that call VcsRepo::new(".")
            # (e.g. ah-tui, agent-activity-integration) don't panic.
            pkgs.git
          ]
          ++ lib.optionals isLinux [ pkgs.libseccomp ];

          # Provide runtime deps and the AH binary on PATH so integration tests
          # can invoke `ah` directly from the packaged build.
          buildInputs = [
            pkgs.openssl
            pkgs.zlib
            self'.packages.default
          ]
          ++ lib.optionals isDarwin [
            pkgs.darwin.apple_sdk.frameworks.Security
            pkgs.darwin.apple_sdk.frameworks.SystemConfiguration
          ];

          # Tests run in checkPhase
          dontBuild = true;
          doCheck = true;

          checkPhase = ''
            runHook preCheck

            # Signal to tests that we're in a CI environment.
            # Many tests use the `skip_in_ci!` macro (from crate ci-skip-tracker) which
            # checks for the CI env var to early-return when infrastructure like FUSE
            # daemons, tmux, zellij, network, Docker, etc. is unavailable.
            # The Nix build sandbox is even more restrictive than a regular CI runner,
            # so all CI-skipped tests should be skipped here too.
            export CI=true
            # Tell ci-skip-tracker where to write skip records.
            export CI_SKIP_TRACKER_WORKSPACE_ROOT="$(pwd)"

            # Copy archive to writable location (nextest needs to extract it)
            cp ${nextestArchive}/nextest-archive.tar.zst archive.tar.zst

            # Nextest's store.dir defaults to <workspace>/target/nextest which is read-only
            # in the Nix store. Create a config file to redirect it to a writable location.
            mkdir -p .config
            cat > .config/nextest.toml << EOF
            [store]
            dir = "$(pwd)/target/nextest"
            EOF

            # WORKAROUND: Some tests (e.g. ah-tui, agent-activity-integration) call
            # VcsRepo::new(".") to create autocomplete dependencies. In the Nix sandbox,
            # the CWD is not a git repo, and the fallback VcsRepo::new("/tmp") also fails
            # because /tmp has no git repo either. Initialize a dummy git repo so these
            # tests don't panic with "Failed to create fallback VcsRepo".
            export HOME="$(mktemp -d)"
            export GIT_CONFIG_NOSYSTEM=1
            git init -q .
            git -c user.name=nix -c user.email=nix@localhost commit -q --allow-empty -m init

            # WORKAROUND: Some tests use env!("CARGO_MANIFEST_DIR") which bakes the
            # build-time path (/build/source/...) into the binary at compile time.
            # Nextest's --workspace-remap only sets CARGO_MANIFEST_DIR as a runtime
            # environment variable, which env!() doesn't read (it's a compile-time macro).
            # See: https://nexte.st/book/reusing-builds.html#making-tests-relocatable
            #
            # The proper fix is to change tests to use std::env::var("CARGO_MANIFEST_DIR"),
            # but as a pragmatic workaround we create /build/source/ as a writable
            # directory with symlinks to the Nix store source, plus a real target/
            # directory containing pre-built helper binaries and cdylibs.
            mkdir -p /build/source
            # Symlink all top-level source entries so crate paths resolve correctly
            for entry in ${rustWorkspaceSource}/*; do
              ln -sfn "$entry" /build/source/"$(basename "$entry")"
            done

            # Make pre-built helper binaries and cdylibs available at the path
            # tests expect: <workspace_root>/target/debug/.
            # The nextest archive only contains test executables. Other artifacts
            # like cdylibs (libah_command_trace_shim.so) and helper binaries
            # (test-exit, tui-testing-cmd, ah-fleetctl, etc.) are built alongside
            # the archive and shipped in target-artifacts/.
            # Tests locate them via env!("CARGO_MANIFEST_DIR")-relative paths,
            # which resolve to /build/source/target/debug/ at runtime.
            if [ -d ${nextestArchive}/target-artifacts ]; then
              mkdir -p /build/source/target
              cp -a ${nextestArchive}/target-artifacts/debug /build/source/target/debug
              chmod -R u+w /build/source/target/debug
            fi

            # Run this shard's partition of tests
            # --workspace-remap handles path differences between build and run environments
            # --config-file points to our custom config with writable store.dir
            # --color never + --show-progress=none disable all TUI rendering
            # (progress bar, cursor movement, \r) for clean CI log output.
            cargo-nextest nextest run \
              --archive-file archive.tar.zst \
              --workspace-remap ${rustWorkspaceSource} \
              --config-file "$(pwd)/.config/nextest.toml" \
              --partition count:${toString shard}/${toString total} \
              --no-fail-fast \
              --color never \
              --no-input-handler \
              --show-progress=none

            runHook postCheck
          '';

          installPhase = ''
            runHook preInstall
            # Create a marker file to indicate success
            mkdir -p $out
            echo "Shard ${toString shard}/${toString total} passed" > $out/result.txt
            runHook postInstall
          '';
        };

      # Shard configuration per platform
      # CI reads these values via `nix eval` to generate the matrix dynamically
      shardConfig = {
        x86_64-linux = 4;
        aarch64-linux = 4;
        x86_64-darwin = 2;
        aarch64-darwin = 2;
      };

      # Shard count for the current system
      shardCount = shardConfig.${pkgs.stdenv.hostPlatform.system} or 4;

      # Width for zero-padded shard numbers (e.g., "1" for shardCount < 10, "01" for < 100)
      shardNumWidth = builtins.stringLength (toString shardCount);

      # Zero-pad a shard number to match the width of the largest shard
      padShardNum = n: lib.fixedWidthNumber shardNumWidth n;

      # Generate all shard derivations (fixed set, not dynamically configurable at build time)
      # The shard count is fixed at evaluation time. CI reads it via `nix eval`.
      # Shards are nested under `testShards` attrset with zero-padded names.
      testShards = builtins.listToAttrs (
        builtins.map (n: {
          name = "shard-${padShardNum n}";
          value = mkTestShard {
            shard = n;
            total = shardCount;
          };
        }) (lib.range 1 shardCount)
      );

      # A derivation that runs all shards (for local testing)
      allTestShards = pkgs.symlinkJoin {
        name = "rust-tests-all-shards";
        paths = builtins.attrValues testShards;
      };

    in
    {
      # Expose the archive and deps via packages (flat derivations only)
      packages = {
        nextest-archive = nextestArchive;
        nextest-deps = cargoArtifacts;
        rust-tests-all = allTestShards;
      };

      # Expose shards and helper functions via legacyPackages (supports nested attrsets)
      # Access shards via: .#legacyPackages.<system>.testShards.shard-1, etc.
      # CI reads shardCount via: nix eval .#legacyPackages.<system>.shardCount
      legacyPackages = {
        inherit
          mkTestShard
          nextestArchive
          shardCount
          shardConfig
          padShardNum
          ;
        # Nest shards under testShards attrset with zero-padded names
        testShards = testShards;
      };
    };
}
