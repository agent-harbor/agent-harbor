# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Flake-parts module for all Agent Harbor packages.
#
# This module defines all packages using perSystem, following flake-parts conventions.
# Package lists (like aiCodingAgents) are imported from package-sets.nix via legacyPackages.

{ inputs, lib, ... }:
{
  perSystem =
    {
      pkgs,
      inputs',
      self',
      config,
      ...
    }:
    let
      inherit (pkgs.stdenv.hostPlatform) isLinux isDarwin isx86_64;
      # The cargo flags that link the Secret Service into `ah` and
      # `llm-api-proxy` on Linux (`ah-cli`'s `vault-os-keychain` feature,
      # `ah-vault`'s `os-keychain-native`): the vault's `os-keychain` unlock
      # and the proxy CA keys of RLP-AREQ3 use it where a Secret Service runs
      # (specs/Remote-LLM-Proxy-Trust.md § CA trust and key custody, decision
      # Q52). macOS and Windows link their keystore unconditionally.
      linuxSecretServiceFeatures = pkgs.lib.optionals isLinux [
        "--features"
        "ah-cli/vault-os-keychain"
      ];
      # APR-AREQ14/15 (specs/Interactive-Login-Requests.md): the key-custody
      # broker (`ah server key-custody --decision-keys`) holds approval
      # front-ends' decision keys in the TPM through tpm2-tss
      # (`ah-cli`'s `key-custody-tpm` feature). Linux only; tpm2-tss is a
      # build input of the derivations that pass these flags.
      linuxKeyCustodyTpmFeatures = pkgs.lib.optionals isLinux [
        "--features"
        "ah-cli/key-custody-tpm"
      ];
      portableLinuxDynamicLinker =
        if pkgs.stdenv.hostPlatform.system == "aarch64-linux" then
          "/lib/ld-linux-aarch64.so.1"
        else
          "/lib64/ld-linux-x86-64.so.2";
      remoteSessionDaemonArtifact = "ah-remote-session-daemon-${pkgs.stdenv.hostPlatform.system}";
      # The static musl Rust target for the package's own architecture. Every
      # `*-musl` package below builds for it, so the aarch64 portable release
      # job (build-portable-linux-aarch64) gets aarch64 binaries instead of a
      # hardcoded x86_64 target that cannot even be evaluated on aarch64.
      muslRustTarget =
        if pkgs.stdenv.hostPlatform.system == "aarch64-linux" then
          "aarch64-unknown-linux-musl"
        else
          "x86_64-unknown-linux-musl";
      remoteSessionDaemonRustTarget = muslRustTarget;

      # doc2dash: Python tool for converting Sphinx/intersphinx docs to Dash/Zeal docsets
      # Not available in nixpkgs; packaged from PyPI for Local-Docs milestone M1.
      doc2dash = pkgs.python3Packages.buildPythonApplication rec {
        pname = "doc2dash";
        version = "3.1.0";
        pyproject = true;

        src = pkgs.fetchPypi {
          inherit pname version;
          hash = "sha256-N/YcjY9qlV0kZrnAc+sr/0TMVDUr+BevtIo6yK721ZQ=";
        };

        build-system = with pkgs.python3Packages; [
          hatchling
          hatch-vcs
          hatch-fancy-pypi-readme
        ];

        dependencies = with pkgs.python3Packages; [
          attrs
          beautifulsoup4
          click
          rich
        ];

        # Tests require network access and optional test dependencies
        doCheck = false;

        meta = with pkgs.lib; {
          description = "Create docsets for Dash.app-compatible API browsers";
          homepage = "https://doc2dash.hynek.me/";
          license = licenses.mit;
          maintainers = [ ];
        };
      };

      # Fixed-output hashes for the workspace's git dependencies, each beside
      # the revision it was computed for.
      #
      # The revision is not decoration. A fixed-output path is named by its
      # hash, so a Cargo.lock bump that leaves the hash behind does not fail
      # wherever the old path is already in the store or a binary cache: it
      # quietly builds the *previous* source and passes. It fails only on the
      # first host that has to fetch, and reports a hash mismatch rather than a
      # stale pin. That is how 7255edc553 shipped, and then 8dfc372d3b on top
      # of it: both moved the vt100 fork and neither touched this file.
      # `Build package | x86_64-linux` built the *old* vt100 from the cache and
      # went green on the change that was supposed to fix a recorder bug, while
      # `Build package | aarch64-darwin` had to fetch and failed with a hash
      # mismatch. `gitDepHashes` below checks every revision against
      # Cargo.lock, so the next such bump stops evaluation, everywhere, naming
      # the entry that was left behind instead of hiding behind a cache hit.
      gitDeps = {
        "fuser-0.16.0" = {
          rev = "342cb464cb9a66453467207d46593b26fd3bd8e8";
          hash = "sha256-zZplfN9wwBaxrwhrUmDR8RarW7fFpopvMdyv5GCowNY=";
        };
        "tui-textarea-0.7.0" = {
          rev = "26b6dfdd733e7e585513a908cd7e1c5261da95fc";
          hash = "sha256-2FQHtQ35Mgw8tMTUNq8rEBgPzIUYLhxx6wZGG0zjvdc=";
        };
        "vt100-0.16.2" = {
          rev = "7f8e9d61d4eb64f7e676505f66f99fd95751977d";
          hash = "sha256-o4DcrnAk8XYQgdqB+Z5r8YvQax+EnFtwV36tzqwQ5sY=";
        };
        "agent-client-protocol-0.4.7" = {
          rev = "ec9818e93ec9421709c178bbb8cd0526c96d7d3c";
          hash = "sha256-KL9+U1xbyfPHu7yrTi5KrCu/dLwZdqg/N27tpeFndVE=";
        };
        "winfsp-sys-0.12.1+winfsp-2.1" = {
          rev = "17d756ae434957738b5c72cfe20091a3120fdaf3";
          hash = "sha256-VOLbODev2ccxklcip7uWycs9Uaqr7D/tXl45ipUliH0=";
        };
        "detours-rs-0.2.0" = {
          rev = "d2551ceb4dc734f3f4fb36e3e6a0a533cdabd014";
          hash = "sha256-q3imMpjXKVRw17mzYB4s0lBtZpFwfoU5GobQdGNZJRs=";
        };
        "sqlx-core-0.8.0" = {
          rev = "9227e4d9665a4975121b578a5ed4cb981a1e2c04";
          hash = "sha256-DmsUTGfKKF4rSQEJwfGQriKRT+0Lh8vlS6w/hGBJlcM=";
        };
        "openssl-src-300.6.1+3.6.3" = {
          rev = "9c8c9216e3341085a5337b6faea4e960ff4af9ca";
          hash = "sha256-4rlVPEyeCtziEJbVMlpxSaKrCh2J90a4C8dT508Zs5Y=";
        };
        "org-query-0.1.0" = {
          rev = "e6c2c57710ef913763614c1070a932de73ea91ab";
          hash = "sha256-L45E6qTCkkpa9xYeIinO32PYW9oawb5cGUA5RWRorC8=";
        };
        "tokio-1.52.3" = {
          rev = "15756c882a7b9ab8e0a7bb51972e708a45e5afb1";
          hash = "sha256-Jhr5NX4ZrTr0w+WZy5HlM8vQC9fmPtoS8YMnrz6Uj8M=";
        };
      };

      # Every git-sourced package in the workspace lock, keyed the way
      # `importCargoLock` keys `outputHashes`: `<name>-<version>`. A lock
      # source reads `git+<url>?<ref>#<rev>`.
      lockGitRevs = lib.listToAttrs (
        map
          (package: {
            name = "${package.name}-${package.version}";
            value = lib.last (lib.splitString "#" package.source);
          })
          (
            lib.filter (package: package ? source && lib.hasPrefix "git+" package.source)
              (builtins.fromTOML (builtins.readFile ../Cargo.lock)).package
          )
      );

      # Common hashes for git dependencies (used by all workspace builds),
      # checked against the lock on every evaluation.
      gitDepHashes =
        let
          declared = lib.attrNames gitDeps;
          locked = lib.attrNames lockGitRevs;
          stale = lib.filter (name: lockGitRevs.${name} != gitDeps.${name}.rev) (
            lib.intersectLists declared locked
          );
        in
        assert lib.assertMsg (declared == locked) ''
          nix/packages.nix: `gitDeps` and Cargo.lock disagree about which
          dependencies come from git.
            only in gitDeps:    ${toString (lib.subtractLists locked declared)}
            only in Cargo.lock: ${toString (lib.subtractLists declared locked)}
        '';
        assert lib.assertMsg (stale == [ ]) ''
          nix/packages.nix: `gitDeps` is stale against Cargo.lock.
          ${lib.concatMapStringsSep "\n" (
            name: "  ${name}: gitDeps says ${gitDeps.${name}.rev}, Cargo.lock says ${lockGitRevs.${name}}"
          ) stale}
          Bump the rev and the hash together. `importCargoLock` fetches these
          with plain `fetchgit`, so the hash is the hash of the checkout with
          its `.git` removed:
            git clone <url> t && git -C t checkout <rev> \
              && git -C t submodule update --init --recursive \
              && rm -rf t/.git && nix hash path --sri --type sha256 t
        '';
        lib.mapAttrs (_name: dep: dep.hash) gitDeps;

      # Keep all workspace Rust packages on the same registry and git-source
      # policy. In particular, crates.io archives come from its static CDN
      # instead of the rate-limited API endpoint.
      workspaceCargoLock = import ./workspace-cargo-lock.nix {
        lockFile = ../Cargo.lock;
        outputHashes = gitDepHashes;
      };

      # The aarch64 release guests cannot compile the big crates (ah-rest-server)
      # with the release profile's codegen-units = 1; see
      # workspace-rust-platform.nix. x86_64 keeps the profile's value.
      releaseCodegenUnits =
        if pkgs.stdenv.hostPlatform.isAarch64 && pkgs.stdenv.hostPlatform.isLinux then 16 else null;

      workspaceRustPlatform = import ./workspace-rust-platform.nix {
        inherit lib;
        inherit (pkgs) rustPlatform fetchurl;
        inherit (pkgs.buildPackages) perl;
        inherit releaseCodegenUnits;
      };

      # The `oq` CLI (https://github.com/agent-harbor/oq), which the TypeScript
      # packages run as a subprocess (`js-libs/milestones-file`,
      # `packages/workflow-sdk/src/manager-journal.ts`; operator decision
      # 2026-11-08, ah-lib/specs/Milestones-Files.md § "Declarative
      # Org-Document Schema & oq").
      #
      # Both builds below take oq's own repository at the revision this
      # workspace's Cargo.lock pins for `org-query`, the library `ah` links
      # (operator decision OQ1, 2026-11-23, revisiting the 2026-11-19 one that
      # built them from the workspace source). The workspace source changes on
      # every commit, so building `oq` from it rebuilt `oq` in every dev shell
      # and release job; from the pinned revision its output is reused until
      # the pin moves. The CLI and the library cannot drift apart: both come
      # from that one revision.
      #
      # They stay under the shared registry policy: the workspace builder
      # (static-CDN crates.io archives) and the same lock policy module,
      # imported for oq's own Cargo.lock (`oqCargoLock`), so
      # tests/cargo_registry_contract.py inventories them like every other
      # consumer; vendoring through a cargo hash stays refused. nix/oq-Cargo.lock is that
      # lock, checked in so evaluation needs no import-from-derivation;
      # cargoSetupHook refuses the build when it differs from the fetched
      # source's Cargo.lock, so a pin move cannot leave it behind. A pin move
      # is the Cargo.lock change, the `gitDeps` revision and hash, and a copy
      # of oq's Cargo.lock at the new revision. scripts/build-oq-from-cargo-lock.py
      # (the Windows and cargo-built payloads) builds the same revision with
      # the same lock (`cargo install --locked`).
      #
      # Every packaged `ah` runtime ships this `oq` beside the `ah` executable
      # (operator decision 2026-11-15): `ahPostInstall` installs it into
      # `ah-binary`/`ah-release`, `oq-portable` (static musl) feeds the native
      # Linux packages and the Electron Linux payload, and nix/macos-app.nix
      # copies it into the app's CLI payload. `ah` exports `AH_OQ_BIN` naming
      # it at start (crates/ah-cli/src/bundled_oq.rs), so the TypeScript
      # readers find it outside the dev shell.
      #
      # The pin is read exactly as scripts/build-oq-from-cargo-lock.py reads it,
      # and refused in the same cases: anything but one git-sourced
      # `org-query` entry whose requested `?rev=` is the resolved full commit
      # `#<rev>` is an evaluation error, never a guess.
      oqLockEntry =
        let
          entries = lib.filter (
            package: package.name == "org-query" && lib.hasPrefix "git+" (package.source or "")
          ) (builtins.fromTOML (builtins.readFile ../Cargo.lock)).package;
          entry =
            if lib.length entries == 1 then
              lib.head entries
            else
              throw "nix/packages.nix: Cargo.lock must have exactly one git-sourced org-query entry, found ${toString (lib.length entries)}";
          resolved = lib.last (lib.splitString "#" entry.source);
          pinned = builtins.match "git\\+[^?#]+\\?rev=([0-9a-f]{40})#([0-9a-f]{40})" entry.source;
        in
        if
          pinned != null && lib.elemAt pinned 0 == lib.elemAt pinned 1 && lib.elemAt pinned 1 == resolved
        then
          entry
        else
          throw "nix/packages.nix: org-query is not pinned to one full commit revision: ${entry.source}";
      oqSource = pkgs.fetchgit {
        # `git+<url>?rev=<rev>#<rev>`
        url = lib.removePrefix "git+" (lib.head (lib.splitString "?" oqLockEntry.source));
        rev = lockGitRevs."org-query-${oqLockEntry.version}";
        inherit (gitDeps."org-query-${oqLockEntry.version}") hash;
      };
      # oq's own lock, through the same policy module as the workspace lock.
      # It has no git dependencies, so it needs no output hashes
      # (tests/cargo_registry_contract.py refuses one that does).
      oqCargoLock = import ./workspace-cargo-lock.nix {
        lockFile = ./oq-Cargo.lock;
      };
      oqBuildFlags = [
        "--package"
        "org-query-cli"
        "--bin"
        "oq"
      ];
      oqMeta = {
        description = "Query, edit and validate Org documents (jq for Org)";
        homepage = "https://github.com/agent-harbor/oq";
        license = lib.licenses.asl20;
        mainProgram = "oq";
      };
      oq = workspaceRustPlatform.buildRustPackage {
        pname = "oq";
        inherit (oqLockEntry) version;
        src = oqSource;
        cargoLock = oqCargoLock;
        cargoBuildFlags = oqBuildFlags;
        # oq's own suite runs in its repository's CI; here it would only
        # re-test a reviewed, published revision on every dev-shell build.
        doCheck = false;
        passthru.orgQuerySource = oqLockEntry.source;
        meta = oqMeta;
      };
      # The same pinned `oq`, linked fully statically against musl, for the
      # packages that run on a stock (non-Nix) Linux: the nfpm packages
      # (scripts/build-lightweight-packages.sh) and the Electron Linux CLI
      # payload (scripts/stage-electron-linux-portable-cli.sh). oq is pure
      # Rust, so no static C libraries are needed. Built for this host's
      # architecture, like `llm-api-proxy-musl`.
      oq-musl = workspaceStaticRustPlatform.buildRustPackage {
        pname = "oq-musl";
        inherit (oqLockEntry) version;
        src = oqSource;
        cargoLock = oqCargoLock;
        cargoBuildFlags = oqBuildFlags;
        doCheck = false;
        CARGO_BUILD_TARGET = muslRustTarget;
        CARGO_BUILD_RUSTFLAGS = "-C target-feature=+crt-static -C link-arg=-static";
        meta = oqMeta // {
          description = "Query, edit and validate Org documents (musl static build)";
          platforms = [
            "x86_64-linux"
            "aarch64-linux"
          ];
        };
      };
      # `oq` links no Agent Harbor crate, so it has no build channel
      # (specs/Local-State-Channels.md § Build channels) and one portable
      # output serves both the dev and the release packages.
      oq-portable = pkgs.runCommand "oq-portable" { } ''
        mkdir -p $out/bin
        cp ${oq-musl}/bin/oq $out/bin/oq
      '';

      # Musl-based static `ah-mcp-connector`, the built-in Department SaaS
      # connector server, for the packages that run on a stock (non-Nix)
      # Linux: the nfpm packages (scripts/build-lightweight-packages.sh), the
      # portable tarballs and the Electron Linux payload
      # (scripts/stage-electron-linux-portable-cli.sh). Each ships it beside
      # `ah`, the only place the Connector Tool Gateway starts it from
      # (operator decision S, specs/Department-SaaS-Connectors.md § The
      # connector server). Its HTTP client uses rustls, so no OpenSSL is
      # linked, and the crate's test-only `test-hooks` feature is never
      # enabled here. Built for this host's architecture, like `oq-musl`.
      ah-mcp-connector-musl = workspaceStaticRustPlatform.buildRustPackage {
        pname = "ah-mcp-connector-musl";
        version = agentHarborVersion;
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        cargoBuildFlags = [
          "--package"
          "ah-mcp-connector"
          "--bin"
          "ah-mcp-connector"
        ];
        doCheck = false;
        CARGO_BUILD_TARGET = muslRustTarget;
        CARGO_BUILD_RUSTFLAGS = "-C target-feature=+crt-static -C link-arg=-static";
        meta = with pkgs.lib; {
          description = "Agent Harbor built-in SaaS connector server (musl static build)";
          license = licenses.agpl3Only;
          mainProgram = "ah-mcp-connector";
          platforms = [
            "x86_64-linux"
            "aarch64-linux"
          ];
        };
      };
      # `ah-mcp-connector` links no crate that carries a build channel
      # (specs/Local-State-Channels.md § Build channels), so, like `oq`, one
      # portable output serves both the dev and the release packages.
      ah-mcp-connector-portable = pkgs.runCommand "ah-mcp-connector-portable" { } ''
        mkdir -p $out/bin
        cp ${ah-mcp-connector-musl}/bin/ah-mcp-connector $out/bin/ah-mcp-connector
      '';

      # LC_RPATH to the Nix ONNX Runtime for every darwin binary that links it.
      #
      # With ORT_PREFER_DYNAMIC_LINK=1 the `ort` crate links against
      # `@rpath/libonnxruntime.<ver>.dylib` (that is the dylib's install name)
      # but emits no rpath, so on macOS `@rpath` resolves to nothing and the
      # binary aborts at load with `Library not loaded: @rpath/...`. Linux is
      # unaffected: the ELF NEEDED entry is a bare soname and nixpkgs' fixup
      # (patchelf --shrink-rpath) keeps the onnxruntime lib dir in RUNPATH.
      #
      # The flag goes to the linker through rustc, in
      # `CARGO_TARGET_<TRIPLE>_RUSTFLAGS` rather than `RUSTFLAGS`. Cargo uses
      # the first of `RUSTFLAGS`, `[target.<triple>].rustflags`,
      # `[build].rustflags` (https://doc.rust-lang.org/cargo/reference/config.html#buildrustflags),
      # and nixpkgs' cargoSetupHook already writes a
      # `[target.<host triple>].rustflags` (`-Cforce-frame-pointers=yes`) into
      # the build's .cargo/config.toml. `RUSTFLAGS` would silently drop it;
      # the environment variable is appended to that config list instead.
      # buildRustPackage passes `--target`, so the flag reaches only target
      # artifacts (the final binaries), not build scripts or proc macros.
      # nix/devshell.nix bakes the same rpath into dev builds.
      #
      # An attribute set merged into a `buildRustPackage` derivation's `env`;
      # empty off darwin so the Linux derivations are unchanged. Consumers:
      # `ah-binary`, `ah-binary-unwrapped` (and through it the macOS app's CLI
      # payload, nix/macos-app.nix). The other onnxruntime-linking packages are
      # Linux-only. The `macos-app-darwin-eval` check asserts the wiring.
      onnxruntimeLibDir = "${pkgs.onnxruntime}/lib";
      onnxruntimeDarwinRpathEnv = lib.optionalAttrs isDarwin {
        "CARGO_TARGET_${pkgs.stdenv.hostPlatform.rust.cargoEnvVarTarget}_RUSTFLAGS" =
          "-C link-arg=-Wl,-rpath,${onnxruntimeLibDir}";
      };

      workspaceStaticRustPlatform = import ./workspace-rust-platform.nix {
        inherit lib;
        inherit (pkgs.pkgsStatic) rustPlatform;
        inherit (pkgs.pkgsStatic.buildPackages) fetchurl;
        inherit (pkgs.pkgsStatic.buildPackages) perl;
        inherit releaseCodegenUnits;
      };

      # The upstream claude-agent-acp npm package, as nix/package-sets/tools.nix
      # selects it (the overlay's newer nixpkgs, either name). Only the
      # portable build reads it directly: it repackages the npm content for a
      # system Node.js. Everything that runs the adapter from the Nix store
      # uses `claude-code-acp-bin` below, which wraps the pinned Claude Code.
      claude-code-acp-upstream = config.legacyPackages.claude-code-acp-upstream;

      # Rust workspace source files
      # NOTE: Must include ALL workspace.members from Cargo.toml
      # workspace.exclude does NOT exclude explicitly listed members!
      fs = pkgs.lib.fileset;

      # When webui CSR assets have been pre-built (e.g. by CI before `nix build`),
      # include them in the Rust source so rust-embed picks them up at compile time.
      # The assets directory must be `git add`-ed for flakes to see it (flakes only
      # see git-tracked files). When absent, `allow_missing = true` in the
      # rust-embed derive macro makes the embed empty — the binary still compiles
      # but serves a "not available" page at the webui endpoint.
      # See: crates/ah-rest-server/src/webui_assets.rs
      webuiCsrExists = builtins.pathExists ../webui/app/dist/client;

      cargoToml = builtins.fromTOML (builtins.readFile ../Cargo.toml);

      # The Agent Harbor release version: the Cargo workspace version, which
      # the release bump ("chore(release): Bump version to X") moves together
      # with electron-app/package.json, and which `ah --version` reports
      # (CARGO_PKG_VERSION). The CLI derivations and the macOS app are named
      # from this one value; nix/macos-app.nix fails evaluation if
      # electron-app/package.json ever disagrees with it.
      agentHarborVersion = cargoToml.workspace.package.version;

      # Build channel and checkout id (specs/Local-State-Channels.md § Build
      # channels, DBISO-M1). The `ah-domain-types` build script compiles them
      # into the binary from `AH_BUILD_CHANNEL` and
      # `AH_BUILD_CHECKOUT_REVISION`. The default outputs are `dev` builds whose
      # checkout id is derived from the flake revision (`self.rev`, else
      # `self.dirtyRev`). A source without git metadata has neither, and nor
      # does a clean tree evaluated with an `--override-input` that changes
      # the lock without writing it (the Justfile's `platform` override,
      # scripts/nix-override-shim.sh); those fall back to the NAR hash, which
      # still names exactly one source tree.
      # `ah-release` (below) is the release-channel output. Setting the
      # revision makes these derivations differ per commit, by design.
      flakeRevision = inputs.self.rev or inputs.self.dirtyRev or inputs.self.narHash;
      # The commit a dev build's `ah_build_info` and `ah_hub_build_info`
      # series name (specs/Versioning-Strategy.md § Build info metric):
      # `self.rev` of a committed tree. Dev outputs only: a dev derivation
      # already differs per commit (the checkout id above). A packaged
      # (release-channel) build embeds no commit, by the operator's decision
      # of 2026-11-04 (fleet builds bump the version instead;
      # issues/2026-11-04-a-release-build-embeds-no-commit-so-a-hub-cannot-tell-fleet-pins-apart.org),
      # so `withReleaseChannel` drops it.
      sourceRevisionEnv = pkgs.lib.optionalAttrs (inputs.self ? rev) {
        AH_BUILD_SOURCE_REVISION = inputs.self.rev;
      };
      devChannelEnv = {
        AH_BUILD_CHANNEL = "dev";
        AH_BUILD_CHECKOUT_REVISION = flakeRevision;
      }
      // sourceRevisionEnv;

      # The release channel, shared by every release-channel output
      # (`ah-release`, `agent-harbor-release`, `agent-harbor-macos-app-release`)
      # and by each channel-bearing component inside them, so they all refuse
      # a dirty tree (`self.dirtyRev`) the same way: an uncommitted tree is
      # never a release (DBISO-AREQ11). A source with no `self.rev` at all is
      # refused too: a `path:` flake, a tarball or a git repository without
      # commits has neither `rev` nor `dirtyRev`, so it would otherwise pass
      # as clean although nothing says it is a committed revision. (A pinner's
      # flake locks this one by revision, so it always has `self.rev`.)
      # `what` names the output, or the component of one, in the refusal. The
      # refusal sits in the variable, not around the derivation, so
      # `nix flake show` still lists the outputs while building or
      # instantiating them fails.
      releaseChannelEnv = what: {
        AH_BUILD_CHANNEL =
          if inputs.self ? dirtyRev then
            throw "${what} refuses a dirty tree (${inputs.self.dirtyRev}): a release-channel build comes only from a committed revision on a release ref (specs/Local-State-Channels.md § Build channels). Commit first, or build the default output without `-release`, which is a dev build."
          else if !(inputs.self ? rev) then
            throw "${what} refuses a source without a committed revision (no `self.rev`: a `path:` flake, a tarball, a repository without commits, or a lock file changed by an unwritten `--override-input`): a release-channel build comes only from a committed revision on a release ref (specs/Local-State-Channels.md § Build channels). Build it from a `git+` or `github:` reference to a commit, or build the default output without `-release`, which is a dev build."
          else
            "release";
      };
      # `drv` (a workspace Rust derivation) built for the release channel. A
      # release build has no checkout id and embeds no commit, so a dev
      # derivation's `AH_BUILD_CHECKOUT_REVISION` and
      # `AH_BUILD_SOURCE_REVISION` are dropped.
      withReleaseChannel =
        what: drv:
        drv.overrideAttrs (old: {
          env =
            (builtins.removeAttrs (old.env or { }) [
              "AH_BUILD_CHECKOUT_REVISION"
              "AH_BUILD_SOURCE_REVISION"
            ])
            // releaseChannelEnv what;
        });

      # Convert member paths (e.g., "crates/ah-cli") to fileset paths
      memberToPath = member: ../. + "/${member}";
      workspaceMemberPaths = map memberToPath cargoToml.workspace.members;

      # Root-level files and directories always needed for the build
      # NOTE: ../src is NOT in workspace.members (it's the root workspace lib)
      rootFiles = [
        ../Cargo.toml
        ../Cargo.lock
        # FIXME: uncomment when we bring it back
        # ../rust-toolchain.toml
        ../clippy.toml
        ../rustfmt.toml
        ../nix/sway-headless.conf
        ../src
        ../assets
        ../resources
        # ah-lib-loader's rust-embed fallback is part of the CLI runtime
        # contract. Release source filtering must not silently compile it out.
        ../ah-lib
        ../specs
        ../vendor/agent-client-protocol-schema
        # The workspace patches crossterm to this patched copy
        # (`[patch.crates-io]` in Cargo.toml); every crate that depends on
        # crossterm fails to resolve without it.
        ../vendor/crossterm
        ../ide-plugins/vscode/package.json
        # ah-cli's server installer embeds this launchd unit at compile time.
        # Select the file, not the entire packaging tree.
        ../packaging/macos/com.agent-harbor.server.plist
        # ah-fs-snapshots-daemon's installer embeds the LaunchDaemon plist the
        # bundles ship and installs only a bundle copy equal to it
        # (crates/ah-fs-snapshots-daemon/src/install.rs, DAEMON_PLIST).
        ../electron-app/build-resources/daemons/com.agentharbor.daemon.plist
        # ah-cloud-bootstrap embeds the launchers' hub volume-mount script and
        # unit with `include_str!` (crates/ah-cloud-bootstrap/src/launcher.rs).
        ../packaging/cloud-launchers/common
        # ah-credentials embeds the credential-switching strategy table with
        # `include_str!` (crates/ah-credentials/src/switch_strategy.rs). Select
        # only the table: the per-agent measurement logs beside it are not
        # build inputs.
        ../agent-credential-switching/strategy.toml
        # ah-named-starting-points embeds the files that turn a plain machine
        # into a session guest with `include_bytes!`
        # (crates/ah-named-starting-points/src/session_guest.rs,
        # PROVISIONING_FILES). Select the four files: the rest of the
        # sc27-base-images tree and of infra/packer is not a build input, and
        # without them the source filter drops the files and rustc fails with
        # "couldn't read ...".
        ../infra/packer/scripts/install-ah.sh
        ../packaging/sc27-base-images/ubuntu/install-ah-session-services.sh
        ../packaging/sc27-base-images/ubuntu/ah-server-enrollment-agent.service
        ../packaging/sc27-base-images/ubuntu/ah-bootstrap-from-carrier.service
        # ah-search-query embeds the session-search catalogue it shares with
        # the WebUI with `include_str!` (crates/ah-search-query/src/catalogue.rs).
        # Select only that file: the rest of webui/ is not a Rust build input,
        # and without it rustc fails with "couldn't read ...".
        ../webui/shared/src/lib/session-search-catalogue.json
      ];

      # Hermetic in-Nix build of the WebUI CSR bundle (webui/app/dist/client),
      # used to make `nix build .#ah` / `.#ah-rest-server` self-contained. See
      # nix/webui-csr.nix. It is overlaid into `rustWorkspaceSource` below.
      webuiCsr = import ./webui-csr.nix { inherit pkgs lib inputs; };

      # The directory rust-embed compiles into `ah`. Two sources, chosen at
      # EVAL time so the (heavy) Nix webui build is NOT pulled into unrelated
      # rust builds when a CSR bundle has already been provided:
      #   - Fast path: when CI ran `build-webui-csr-embed` (git-adding
      #     webui/app/dist/client), use that tree directly — no webui rebuild.
      #   - Hermetic path: otherwise build the bundle in Nix so a from-source
      #     `nix build` (including the infra production build of ah-rest-server)
      #     still embeds the WebUI instead of the "not available" page.
      webuiClientDir = if webuiCsrExists then ../webui/app/dist/client else webuiCsr.webui-csr;

      # NOTE: the CSR bundle is overlaid into the workspace source by
      # `rustWorkspaceSource` (below), NOT included via this fileset — the
      # hermetic build output lives in the Nix store, outside the flake source.
      rustWorkspaceFiles = fs.unions (rootFiles ++ workspaceMemberPaths);

      rustWorkspaceFilesetSource = fs.toSource {
        root = ../.;
        fileset = rustWorkspaceFiles;
      };

      # Minimal source for the one-shot migrator. Keep this independent from the
      # embedded WebUI overlay: a database release blocker must remain buildable
      # even when frontend assets are unavailable or being rebuilt.
      #
      # `ah-migrate-hosted` is the crate that owns the shipped `ah-migrate`
      # executable. The product's `ah-migrate` library holds all sequencing and
      # validation, but the PROCESS must also name the commercial implementation
      # of `ah_hosted_catalog::HostedPlatformMigrator`, which only `platform/`
      # can provide — so the binary crate lives there and is overlaid here as a
      # generated-only workspace member, exactly as
      # `ah-platform-access-point` is below.
      ahMigrateWorkspaceSource = pkgs.runCommandLocal "ah-migrate-workspace-src" { } ''
                cp -a ${rustWorkspaceFilesetSource} "$out"
                chmod -R u+w "$out"
                mkdir -p "$out/platform/crates"
                for crate in ah-platform-api ah-auth ah-vault-sync ah-billing ah-migrate-hosted; do
                  cp -a "${inputs.platform}/crates/$crate" "$out/platform/crates/$crate"
                done

                if ! grep -Fq '"platform/crates/ah-migrate-hosted"' "$out/Cargo.toml"; then
                  substituteInPlace "$out/Cargo.toml" \
                    --replace-fail '  "crates/ah-migrate",' \
                    '  "crates/ah-migrate",
        "platform/crates/ah-migrate-hosted",'
                fi
      '';

      # Overlay the `platform` submodule's path-dependency crates into the
      # workspace source at platform/crates/ so cargo can resolve M0d's
      # `ah-rest-server -> ah-platform-api -> {ah-auth, ah-vault-sync}` deps.
      # `inputs.platform` is a locked flake input rather than the root flake's
      # submodule directory. The root flake source can omit submodule contents,
      # but production packages still need these path dependencies when
      # compiling ah-cli via ah-rest-server.
      # The workspace source without the WebUI bundle: the platform crates
      # overlaid as below, nothing else. `rustWorkspaceSource` adds the
      # bundle to it, and every workspace Rust package takes that.
      rustWorkspaceSourceWithoutWebui = pkgs.runCommandLocal "ah-rust-workspace-src-no-webui" { } ''
              cp -a ${rustWorkspaceFilesetSource} "$out"
              chmod -R u+w "$out"
              mkdir -p "$out/platform/crates"
              for crate in ah-platform-api ah-auth ah-vault-sync ah-billing ah-platform-access-point ah-admin-api; do
                if [ -d "${inputs.platform}/crates/$crate" ]; then
                  cp -a "${inputs.platform}/crates/$crate" "$out/platform/crates/$crate"
                else
                  echo "note: platform crate '$crate' absent from inputs.platform; skipping overlay" >&2
                fi
              done

              # The hosted commercial access point lives in the platform workspace,
              # but this generated source is built from the product workspace root so
              # it can share the product lock file and cross-workspace ah-local-db
              # dependency. Add the overlaid platform binary crate as a generated-only
              # workspace member without requiring the checked-in product Cargo.toml to
              # point at an uninitialized submodule path.
              if ! grep -Fq '"platform/crates/ah-platform-access-point"' "$out/Cargo.toml"; then
                substituteInPlace "$out/Cargo.toml" \
                  --replace-fail '  "crates/ah-rest-server",' \
                  '  "crates/ah-rest-server",
        "platform/crates/ah-platform-access-point",'
              fi

              # Same treatment for the commercial admin/tenant-portal control
              # plane, which moved to the platform workspace in phase 3 of the
              # parent -> platform dependency inversion. `ah-admin-api` ships a
              # NixOS module, a Docker image and the WebUI e2e server launcher,
              # all of which resolve `pkgs.ah-admin-api` / the `ah-admin-api`
              # binary name — unchanged by the move. Only the crate that carries
              # it moved, so the generated-only member below is what keeps
              # `cargoBuildFlags = [ "-p" "ah-admin-api" ]` resolvable from this
              # product-workspace root.
              #
              # Guarded on the overlay actually having happened: `inputs.platform`
              # is pinned to the submodule's `dev` branch, so until this crate is
              # promoted there the loop above prints its skip note and this
              # substitution must not add a member path that does not exist —
              # cargo refuses the whole workspace for a missing member, which
              # would break every derivation sharing this source, not just this
              # one.
              if [ -d "$out/platform/crates/ah-admin-api" ] \
                && ! grep -Fq '"platform/crates/ah-admin-api"' "$out/Cargo.toml"; then
                substituteInPlace "$out/Cargo.toml" \
                  --replace-fail '  "crates/ah-rest-server",' \
                  '  "crates/ah-rest-server",
        "platform/crates/ah-admin-api",'
              fi
      '';
      rustWorkspaceSource = pkgs.runCommandLocal "ah-rust-workspace-src" { } ''
        cp -a ${rustWorkspaceSourceWithoutWebui} "$out"
        chmod -R u+w "$out"

        # Overlay the WebUI CSR bundle at the exact path rust-embed reads
        # (webui/app/dist/client). `webuiClientDir` is either the git-tracked
        # tree (CI fast path) or the hermetic Nix build (from-source path), so
        # every rust derivation that uses this source embeds the WebUI.
        mkdir -p "$out/webui/app/dist/client"
        cp -a ${webuiClientDir}/. "$out/webui/app/dist/client/"
        chmod -R u+w "$out/webui/app/dist/client"
      '';

      # The scheduled cleanup of the shared cargo-target root (#692;
      # specs/Cargo-Target-Lifetime.md CTL-AREQ6..9): scripts/prune-cargo-target-root.sh
      # and the two scripts and three libraries it runs, wrapped so that a
      # systemd user timer or a launchd agent can call `ah-cargo-target-prune`
      # with no checkout and no dev shell. The scripts need GNU coreutils,
      # findutils, grep, sed and awk (`stat -c`, `find -printf`, `mv -T`,
      # `rm --one-file-system`, `date -d`, `timeout`) and util-linux's
      # flock(1) on both systems. Holders are read from /proc on Linux; procps
      # and lsof are there too for the lsof backend (AH_CARGO_TARGET_HOLDERS=lsof). On macOS
      # the lsof backend uses the system's lsof, ps and mount, which the
      # wrapper appends to PATH: they are the ones written against its
      # kernel (and the ones the backend's ps flags were chosen for).
      cargoTargetPruneScripts = pkgs.runCommand "cargo-target-prune-scripts" { } ''
        dir=$out/libexec/ah-cargo-target-prune
        mkdir -p $dir/lib
        cp ${../scripts/prune-cargo-target-root.sh} $dir/prune-cargo-target-root.sh
        cp ${../scripts/sweep-cargo-target-lru.sh} $dir/sweep-cargo-target-lru.sh
        cp ${../scripts/prune-cargo-target-units.sh} $dir/prune-cargo-target-units.sh
        cp ${../scripts/lib/cargo-target-holders.sh} $dir/lib/cargo-target-holders.sh
        cp ${../scripts/lib/cargo-target-root.sh} $dir/lib/cargo-target-root.sh
        cp ${../scripts/lib/cargo-target-run-bound.sh} $dir/lib/cargo-target-run-bound.sh
        chmod +x $dir/*.sh
      '';
      cargo-target-prune = pkgs.writeShellApplication {
        name = "ah-cargo-target-prune";
        runtimeInputs = [
          pkgs.bash
          pkgs.coreutils
          pkgs.findutils
          pkgs.gnugrep
          pkgs.gnused
          pkgs.gawk
          (import ./flock-only.nix { inherit pkgs; })
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.procps
          pkgs.lsof
        ];
        text = ''
          ${pkgs.lib.optionalString isDarwin ''export PATH="$PATH:/usr/sbin:/usr/bin:/sbin:/bin"''}
          exec bash ${cargoTargetPruneScripts}/libexec/ah-cargo-target-prune/prune-cargo-target-root.sh "$@"
        '';
        meta = {
          description = "Scheduled cleanup of Agent Harbor's shared cargo-target root: evict idle target dirs, prune unused Cargo units";
          license = pkgs.lib.licenses.agpl3Only;
          mainProgram = "ah-cargo-target-prune";
          platforms = pkgs.lib.platforms.linux ++ pkgs.lib.platforms.darwin;
        };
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
          description = "Non-SIP toolchain for AgentHarborFS sandbox (bash/coreutils/findutils/grep/sed/tar/git)";
          license = licenses.gpl3Plus;
        };
      };

      # Portable sandbox-tools for macOS app bundle distribution.
      # The standard sandbox-tools is a symlinkJoin pointing into /nix/store,
      # which only works on machines with Nix installed. For the Electron app
      # bundle, we need self-contained binaries with no /nix/store references.
      #
      # Approach: Copy binaries and rewrite their dylib paths using
      # install_name_tool (macOS equivalent of patchelf on Linux). This produces
      # a fully portable directory that can be embedded in the .app bundle at
      # Contents/Resources/sandbox-tools/.
      #
      # See: specs/Packaging.md §Binary Portability Requirements
      sandbox-tools-portable =
        pkgs.runCommand "sandbox-tools-portable"
          {
            nativeBuildInputs = [ pkgs.darwin.cctools ]; # provides install_name_tool
          }
          ''
            mkdir -p $out/bin $out/lib

            # Copy all binaries from sandbox-tools, resolving symlinks
            for bin in ${sandbox-tools}/bin/*; do
              real=$(readlink -f "$bin")
              cp "$real" "$out/bin/$(basename "$bin")"
              chmod +w "$out/bin/$(basename "$bin")"
            done

            # For each binary, find and bundle its non-system dylibs, then rewrite paths
            for bin in $out/bin/*; do
              if ! file "$bin" | grep -q "Mach-O"; then
                continue
              fi

              # Find all non-system dylib dependencies
              otool -L "$bin" 2>/dev/null | tail -n +2 | awk '{print $1}' | while read -r dylib; do
                # Skip system libraries (they exist on all macOS machines)
                case "$dylib" in
                  /usr/lib/*|/System/*|@rpath/*|@executable_path/*|@loader_path/*)
                    continue
                    ;;
                esac

                # Copy the dylib if we haven't already
                dylib_name=$(basename "$dylib")
                if [ ! -f "$out/lib/$dylib_name" ]; then
                  if [ -f "$dylib" ]; then
                    cp "$dylib" "$out/lib/$dylib_name"
                    chmod +w "$out/lib/$dylib_name"

                    # Recursively handle dylib's own dependencies
                    otool -L "$out/lib/$dylib_name" 2>/dev/null | tail -n +2 | awk '{print $1}' | while read -r subdylib; do
                      case "$subdylib" in
                        /usr/lib/*|/System/*|@rpath/*|@executable_path/*|@loader_path/*)
                          continue
                          ;;
                      esac
                      sub_name=$(basename "$subdylib")
                      if [ ! -f "$out/lib/$sub_name" ] && [ -f "$subdylib" ]; then
                        cp "$subdylib" "$out/lib/$sub_name"
                        chmod +w "$out/lib/$sub_name"
                      fi
                      # Rewrite the sub-dependency in the dylib
                      install_name_tool -change "$subdylib" "@loader_path/../lib/$sub_name" "$out/lib/$dylib_name" 2>/dev/null || true
                    done
                  fi
                fi

                # Rewrite the dylib reference in the binary
                install_name_tool -change "$dylib" "@executable_path/../lib/$dylib_name" "$bin" 2>/dev/null || true
              done
            done

            # Rewrite install names of all bundled dylibs so they don't reference /nix/store.
            # The install name is the dylib's own identity (first entry in otool -L after
            # the binary path line). Without this, the verification step would flag them.
            for lib in $out/lib/*; do
              if file "$lib" | grep -q "Mach-O"; then
                lib_name=$(basename "$lib")
                install_name_tool -id "@loader_path/$lib_name" "$lib" 2>/dev/null || true
              fi
            done

            # Verify no /nix/store references remain in linked dylibs.
            # Note: tail -n +2 skips the first line of otool -L output which is
            # the binary's own identity (a /nix/store path since $out is in the store).
            echo "Verifying portability..."
            for bin in $out/bin/*; do
              if file "$bin" | grep -q "Mach-O"; then
                if otool -L "$bin" 2>/dev/null | tail -n +2 | grep -q "/nix/store"; then
                  echo "ERROR: $bin still references /nix/store:"
                  otool -L "$bin" | tail -n +2 | grep "/nix/store"
                  exit 1
                fi
              fi
            done
            for lib in $out/lib/*; do
              if file "$lib" | grep -q "Mach-O"; then
                if otool -L "$lib" 2>/dev/null | tail -n +2 | grep -q "/nix/store"; then
                  echo "ERROR: $lib still references /nix/store:"
                  otool -L "$lib" | tail -n +2 | grep "/nix/store"
                  exit 1
                fi
              fi
            done
            echo "All sandbox-tools binaries are portable (no /nix/store references)"
          '';

      # Portable ONNX Runtime dylib closure for the macOS app bundle.
      #
      # `ah` links ONNX Runtime dynamically — unconditionally via
      # fastembed -> ah-semantic-index, and additionally via the voice
      # `neural-vad-onnx` feature — as a load-time @rpath/libonnxruntime.<ver>.dylib
      # dependency (ORT_PREFER_DYNAMIC_LINK=1 + ORT_LIB_LOCATION point the `ort`
      # crate at the Nix onnxruntime). The Nix onnxruntime dylib drags a large
      # transitive /nix/store closure (protobuf-lite + ~78 abseil dylibs), so on a
      # machine without Nix the binary aborts at load: `dyld: Library not loaded:
      # @rpath/libonnxruntime.<ver>.dylib`.
      #
      # This derivation collects the FULL transitive closure of non-system dylibs
      # into one flat directory and rewrites every install name (both each dylib's
      # own id and its inter-dylib references) to @loader_path/<name>, so the whole
      # set is relocatable with no /nix/store references. The bundle step
      # (electron-builder extraResources -> Contents/Resources/cli/lib, then
      # afterPack.cjs) copies these next to `ah`, adds a @loader_path/lib rpath to
      # `ah`, and code-signs each dylib with the app's Team ID (hardened-runtime
      # Library Validation requires same-Team signatures).
      #
      # NOTE: unlike sandbox-tools-portable above (a shallow 2-level rewrite), this
      # walks the closure to a fixpoint — abseil dylibs reference each other several
      # levels deep, so a fixed depth would miss transitive nodes.
      #
      # See: specs/Packaging.md §Binary Portability Requirements
      onnxruntime-portable =
        pkgs.runCommand "onnxruntime-portable"
          {
            nativeBuildInputs = [ pkgs.darwin.cctools ]; # provides otool + install_name_tool
          }
          ''
            set -euo pipefail
            mkdir -p $out/lib

            root=$(readlink -f ${pkgs.onnxruntime}/lib/libonnxruntime.dylib)
            echo "ONNX Runtime root dylib: $root"
            cp "$root" "$out/lib/$(basename "$root")"
            chmod +w "$out/lib/$(basename "$root")"

            # Collect the transitive closure of non-system dylibs to a fixpoint.
            # /nix/store paths contain no spaces, so word-splitting $(...) is safe.
            while :; do
              before=$(ls -1 "$out/lib" | wc -l)
              for lib in "$out/lib"/*.dylib; do
                for dep in $(otool -L "$lib" | tail -n +2 | awk '{print $1}'); do
                  case "$dep" in
                    /usr/lib/*|/System/*|@*) continue ;;
                  esac
                  name=$(basename "$dep")
                  if [ ! -f "$out/lib/$name" ]; then
                    echo "  + bundling $name"
                    cp "$dep" "$out/lib/$name"
                    chmod +w "$out/lib/$name"
                  fi
                done
              done
              after=$(ls -1 "$out/lib" | wc -l)
              [ "$before" = "$after" ] && break
            done
            echo "Closure size: $(ls -1 "$out/lib" | wc -l) dylibs"

            # Rewrite install names: each dylib's own id and every non-system
            # reference become @loader_path/<name> (flat, same-directory layout).
            for lib in "$out/lib"/*.dylib; do
              name=$(basename "$lib")
              install_name_tool -id "@loader_path/$name" "$lib"
              for dep in $(otool -L "$lib" | tail -n +2 | awk '{print $1}'); do
                case "$dep" in
                  /usr/lib/*|/System/*|@*) continue ;;
                esac
                install_name_tool -change "$dep" "@loader_path/$(basename "$dep")" "$lib"
              done
            done

            # Verify no /nix/store references remain anywhere in the closure.
            echo "Verifying portability..."
            fail=0
            for lib in "$out/lib"/*.dylib; do
              if otool -L "$lib" | tail -n +2 | grep -q "/nix/store"; then
                echo "ERROR: $lib still references /nix/store:"
                otool -L "$lib" | tail -n +2 | grep "/nix/store"
                fail=1
              fi
            done
            [ "$fail" = 0 ] || exit 1
            echo "onnxruntime closure is portable (no /nix/store references)"
          '';

      # The command-trace shim (`ah-command-trace-shim`, a cdylib). Transparent
      # request capture injects it into the agent to redirect provider
      # connects, so it ships beside `llm-api-proxy` in `ah-binary`.
      ah-command-trace-shim-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "ah-command-trace-shim";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals isLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "--package"
          "ah-command-trace-shim"
        ];
        doCheck = false; # Skip tests for faster builds
        postInstall = ''
          mkdir -p "$out/lib"
          shim="$(find target -type f \( -name 'libah_command_trace_shim.so' -o -name 'libah_command_trace_shim.dylib' \) | head -n1)"
          if [ -z "$shim" ]; then
            echo "ah-command-trace-shim shared library not found after cargo build" >&2
            exit 1
          fi
          install -m 0644 "$shim" "$out/lib/$(basename "$shim")"
        '';
        meta = with pkgs.lib; {
          description = "Agent Harbor command-trace and connect-redirect preload shim";
          license = licenses.agpl3Only;
        };
      };

      # Build the ah binary from the workspace (unwrapped version for portable builds)
      # This version does not include the wrapper script, making it suitable for
      # portable distributions where the sandbox-tools path is not known at build time.
      ah-binary-unwrapped = workspaceRustPlatform.buildRustPackage rec {
        pname = "agent-harbor-cli";
        version = agentHarborVersion;
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [
          # rookie 0.5.6 runs `git rev-parse --short HEAD` in build.rs. The
          # Nix source has no .git directory, but providing git lets the build
          # script complete instead of panicking before it can inspect status.
          pkgs.gitMinimal
          pkgs.pkg-config
        ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
          pkgs.onnxruntime
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.libseccomp
          pkgs.alsa-lib
          # The TPM backend of the key-custody broker's decision keys
          # (`linuxKeyCustodyTpmFeatures`).
          pkgs.tpm2-tss
        ];
        env = {
          ORT_LIB_LOCATION = "${pkgs.onnxruntime}/lib";
          ORT_PREFER_DYNAMIC_LINK = "1";
        }
        // devChannelEnv
        // onnxruntimeDarwinRpathEnv;
        cargoBuildFlags = [
          # `--bin` alone resolves only within the workspace's default members
          # (`default-members = ["crates/ah-cli"]`), so each binary names its
          # own package the way every other derivation here does.
          "--package"
          "ah-cli"
          "--bin"
          "ah"
          # The `auto_background` takeover transport (Agent Notification
          # Channel M11 phase 2b). The recorder runs an agent's commands under
          # this binary and looks for it beside its own executable, so it has
          # to land in the same `bin/`; without it a session degrades to
          # delivering hung-command stalls on its notification queue.
          "--package"
          "ah-command-relay"
          "--bin"
          "ah-command-relay"
          # The built-in Department SaaS connector server (operator decision
          # S, specs/Department-SaaS-Connectors.md § The connector server).
          # The Connector Tool Gateway starts a built-in connector's
          # `ah-mcp-connector` only from beside its own executable, never from
          # PATH, so it lands in the same `bin/`; without it every built-in
          # connector launch is refused. Built without the crate's test-only
          # `test-hooks` feature (only its own tests enable it).
          "--package"
          "ah-mcp-connector"
          "--bin"
          "ah-mcp-connector"
        ]
        # The Secret Service on Linux, as in `ah-binary` below.
        ++ linuxSecretServiceFeatures
        ++ linuxKeyCustodyTpmFeatures;
        doCheck = false; # Skip tests for faster builds
        meta = with pkgs.lib; {
          description = "Agent Harbor CLI (unwrapped)";
          license = licenses.mit;
          mainProgram = "ah";
        };
      };

      # The mock REST server (`crates/ah-rest-server/src/bin/mock_server.rs`)
      # as a package of its own (FES-M1 of
      # milestones/2026-11-03-Front-End-Surfaces.milestones.org), so a
      # front-end repository's tests run it, fleet scenarios included
      # (specs/Scenario-Format.md § Fleet scenarios), without building Agent
      # Harbor: `nix build github:agent-harbor/agent-harbor#ah-mock-server`.
      # The inference node and its cpu image (specs/Inference-Node.md, IN3).
      inferenceNode = import ./inference-node.nix {
        inherit (inputs) pyproject-nix uv2nix pyproject-build-systems;
        inherit
          pkgs
          lib
          workspaceRustPlatform
          rustWorkspaceSource
          workspaceCargoLock
          agentHarborVersion
          ;
      };

      ah-mock-server = workspaceRustPlatform.buildRustPackage {
        pname = "agent-harbor-mock-server";
        version = agentHarborVersion;
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        # As `ah-binary-unwrapped`: the server's dependency graph is the CLI's.
        nativeBuildInputs = [
          pkgs.gitMinimal
          pkgs.pkg-config
        ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
          pkgs.onnxruntime
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.libseccomp
          pkgs.alsa-lib
        ];
        env = {
          ORT_LIB_LOCATION = "${pkgs.onnxruntime}/lib";
          ORT_PREFER_DYNAMIC_LINK = "1";
        }
        // devChannelEnv
        // onnxruntimeDarwinRpathEnv;
        cargoBuildFlags = [
          "--package"
          "ah-rest-server"
          "--bin"
          "mock_server"
        ];
        doCheck = false;
        meta = with pkgs.lib; {
          description = "Agent Harbor mock REST server, which plays scenario and fleet-scenario files";
          license = licenses.agpl3Only;
          mainProgram = "mock_server";
        };
      };

      linuxBackground = import ./linux-background.nix {
        inherit pkgs lib;
        binaryBase = ah-binary-unwrapped;
      };
      # The AppImage runtime we build (type2-runtime with the teardown fix) and
      # the electron-builder AppImage toolset that carries it
      # (specs/Packaging.md § "The AppImage runtime and the electron-builder
      # toolset").
      appimageRuntime = import ./appimage-runtime.nix { inherit pkgs lib; };

      linuxBackgroundRelease = withReleaseChannel (releaseOutputName "ah-background-release") linuxBackground.binary;

      # The postInstall of an `ah` package (see `ah-binary`), bundling the
      # static-musl remote-session daemon `daemon`, and the passthru naming
      # that daemon. Linux packages ship the daemon built for their own host
      # architecture. The daemon derivation supports both x86_64 and aarch64,
      # so every Linux image can provision remote sessions without an
      # architecture-specific download fallback. Shared by `ah-binary` and
      # `ah-release`, each of which bundles the daemon of its own channel.
      # ("Selectors above" in the script means `ah-binary`'s cargoBuildFlags;
      # the script text is kept as it was so that `ah` stays the same
      # derivation.)
      ahPostInstall =
        daemon:
        ''
          wrapProgram $out/bin/ah --set-default AH_SANDBOX_TOOLS_DIR ${sandbox-tools}

          # The command-trace shim, beside the capture proxy's `../lib`,
          # where `ah` and the proxy look for it. It is built on its own
          # because cargo's `--bin` selectors above would skip its cdylib.
          mkdir -p "$out/lib"
          install -m 0644 ${ah-command-trace-shim-binary}/lib/libah_command_trace_shim.* "$out/lib/"
          test -x "$out/bin/llm-api-proxy"
          # The built-in connector server, beside `ah` (decision S; see the
          # cargoBuildFlags above).
          test -x "$out/bin/ah-mcp-connector"

          # `oq`, at the revision Cargo.lock pins for `org-query`, beside the
          # `ah` executable (`.ah-wrapped` after the wrapProgram above). `ah`
          # names it in AH_OQ_BIN for the processes it starts, so the
          # TypeScript plan readers find it without the dev shell
          # (crates/ah-cli/src/bundled_oq.rs).
          install -m 0755 ${oq}/bin/oq "$out/bin/oq"
        ''
        + pkgs.lib.optionalString isLinux ''
          mkdir -p $out/libexec/agent-harbor
          cp ${daemon}/bin/ah-remote-session-daemon \
            $out/libexec/agent-harbor/${remoteSessionDaemonArtifact}
          chmod 0755 $out/libexec/agent-harbor/${remoteSessionDaemonArtifact}
        '';
      remoteSessionDaemonPassthru =
        daemon:
        pkgs.lib.optionalAttrs isLinux {
          remoteSessionDaemon = daemon;
          inherit remoteSessionDaemonArtifact;
        };

      # Build the ah binary from the workspace (wrapped with sandbox-tools path)
      # This version includes a wrapper script that sets AH_SANDBOX_TOOLS_DIR
      # for the default Nix-based installation.
      ah-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "agent-harbor-cli";
        version = agentHarborVersion;
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [
          # rookie 0.5.6 runs `git rev-parse --short HEAD` in build.rs. The
          # Nix source has no .git directory, but providing git lets the build
          # script complete instead of panicking before it can inspect status.
          pkgs.gitMinimal
          pkgs.pkg-config
          pkgs.makeWrapper
        ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
          pkgs.onnxruntime
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.libseccomp
          pkgs.alsa-lib
          # The TPM backend of the key-custody broker's decision keys
          # (`linuxKeyCustodyTpmFeatures`).
          pkgs.tpm2-tss
        ];
        cargoBuildFlags = [
          # `--bin` alone resolves only within the workspace's default members
          # (`default-members = ["crates/ah-cli"]`), so each binary names its
          # own package the way every other derivation here does.
          "--package"
          "ah-cli"
          "--bin"
          "ah"
          # The `auto_background` takeover transport (Agent Notification
          # Channel M11 phase 2b). The recorder runs an agent's commands under
          # this binary and looks for it beside its own executable, so it has
          # to land in the same `bin/`; without it a session degrades to
          # delivering hung-command stalls on its notification queue.
          "--package"
          "ah-command-relay"
          "--bin"
          "ah-command-relay"
          # The built-in Department SaaS connector server (operator decision
          # S, specs/Department-SaaS-Connectors.md § The connector server).
          # The Connector Tool Gateway starts a built-in connector's
          # `ah-mcp-connector` only from beside its own executable, never from
          # PATH, so it lands in the same `bin/`; without it every built-in
          # connector launch is refused. Built without the crate's test-only
          # `test-hooks` feature (only its own tests enable it).
          "--package"
          "ah-mcp-connector"
          "--bin"
          "ah-mcp-connector"
          # Transparent request capture is on by default
          # (specs/LLM-Request-Capture.md § "When capture runs"). `ah agent
          # start` looks for the capture proxy beside its own executable, and
          # for the command-trace shim beside the proxy and in `../lib`, so
          # both ship in this derivation's `bin/` and `lib/`. Without them an
          # installed `ah` launches every agent uncaptured.
          "--package"
          "llm-api-proxy"
          "--bin"
          "llm-api-proxy"
        ]
        # Link the Secret Service on Linux (macOS and Windows always link
        # their OS keystore). Built in this one cargo invocation, the feature
        # also reaches `llm-api-proxy`, whose proxy CA keys then go to the
        # Secret Service where one runs instead of a `ca-key.pem` file
        # (specs/Remote-LLM-Proxy-Trust.md § CA trust and key custody,
        # decision Q52). The store's libdbus is vendored (built from source
        # by `libdbus-sys`), so no system library is added.
        ++ linuxSecretServiceFeatures
        ++ linuxKeyCustodyTpmFeatures;
        doCheck = false; # Skip tests for faster builds
        # Provide default sandbox tools dir to the binary and wrap to set env for runtime discovery
        env = {
          AH_SANDBOX_TOOLS_DIR_DEFAULT = "${sandbox-tools}";
          ORT_LIB_LOCATION = "${pkgs.onnxruntime}/lib";
          ORT_PREFER_DYNAMIC_LINK = "1";
        }
        // devChannelEnv
        // onnxruntimeDarwinRpathEnv;
        # Wrap for sandbox-tool discovery, and bundle the portable static-musl
        # remote-session daemon into a discoverable libexec location so
        # `ah ssh <user@host>` can provision a daemon that actually execs on a
        # stock (non-Nix) remote. The bundled artifact is named by the target
        # triple the remote probe selects (`ah-remote-session-daemon-<arch>-<os>`,
        # see crates/ah-remote-session/src/probe.rs). Each Linux package bundles
        # the daemon built for its own host platform, so an aarch64 image never
        # carries or advertises the x86_64 artifact. The default (glibc) daemon
        # build is dynamically linked against the Nix ld-linux and cannot exec
        # on a stock remote, which is exactly the gap this closes.
        postInstall = ahPostInstall ah-remote-session-daemon-musl;
        passthru = remoteSessionDaemonPassthru ah-remote-session-daemon-musl;
        meta = with pkgs.lib; {
          description = "Agent Harbor CLI";
          license = licenses.mit;
          mainProgram = "ah";
        };
      };

      # The release-channel `ah` (specs/Local-State-Channels.md § Build
      # channels): `ah-binary` built with AH_BUILD_CHANNEL=release, so it uses
      # the release state roots and carries no checkout id. A Nix build cannot
      # see git history, so selecting this output is the pinner's statement
      # that the revision is on a release ref (release-refs.toml); fleets pin
      # it. It refuses to evaluate for a dirty tree (`releaseChannelEnv`).
      # On Linux it bundles the remote-session daemon built for the release
      # channel too, so no binary in it is a dev build. `agent-harbor-release`
      # and the macOS app's `agent-harbor-macos-app-release` are built on this
      # very derivation.
      releaseOutputName = output: "packages.${pkgs.stdenv.hostPlatform.system}.${output}";
      ah-remote-session-daemon-musl-release = withReleaseChannel "${releaseOutputName "ah-release"} (its bundled ah-remote-session-daemon)" ah-remote-session-daemon-musl;
      ah-release = (withReleaseChannel (releaseOutputName "ah-release") ah-binary).overrideAttrs (old: {
        postInstall = ahPostInstall ah-remote-session-daemon-musl-release;
        passthru =
          (old.passthru or { }) // remoteSessionDaemonPassthru ah-remote-session-daemon-musl-release;
        meta = old.meta // {
          description = "Agent Harbor CLI (release channel)";
        };
      });

      # Build the ah-fs-snapshot-daemon binary from the workspace
      ah-fs-snapshot-daemon-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "agent-harbor-daemon";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals isLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "--package"
          "ah-fs-snapshots-daemon"
          "--bin"
          "ah-fs-snapshots-daemon"
        ];
        doCheck = false; # Skip tests for faster builds
        # Ship both helpers the daemon spawns *beside* it: the FUSE host
        # (`agentharborfs-fuse` mounts) and the interpose daemon
        # (`agentharborfs-interpose` sessions). The daemon resolves each one
        # relative to its own `current_exe()` (`helper_bin::HelperBinary`),
        # which on Linux is the real binary behind `/proc/self/exe` even when
        # the daemon is reached through a `symlinkJoin` bundle — so the
        # helpers have to live in this derivation's own `bin/`, not merely be
        # symlinked next to the daemon in a bundle. Without them a packaged /
        # fleet daemon can never launch either helper
        # (specs/FS-Snapshots/FS-Snapshots-Overview.md § "How the daemon
        # resolves its helper binaries"; issues
        # 2026-11-17-ah-branch-create-agentharborfs-fuse-on-linux-... and
        # 2026-12-01-the-fleet-snapshot-daemon-cannot-start-an-interpose-branch-...).
        postInstall = pkgs.lib.optionalString isLinux ''
          install -m 0755 ${agentharborfs-fuse-host-binary}/bin/agentharborfs-fuse-host \
            "$out/bin/agentharborfs-fuse-host"
          install -m 0755 ${agentharborfs-daemon-binary}/bin/agentharborfs-daemon \
            "$out/bin/agentharborfs-daemon"
        '';
        meta = with pkgs.lib; {
          description = "Agent Harbor Filesystem Snapshot Daemon";
          license = licenses.mit;
        };
      };

      # SC31: Build the agentharborfs-daemon binary from the workspace.
      # This is the in-VM AgentHarborFS control-plane daemon (companion to
      # `agentharborfs-fuse-binary`); each Layer-2 base image bakes it in so the
      # in-VM agent process can be launched under an AgentHarborFS branch with
      # copy-on-write isolation + snapshot triggering driven by the
      # SC17 command-trace shim.
      agentharborfs-daemon-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "agentharborfs-daemon";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals isLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "--package"
          "agentharborfs-daemon"
          "--bin"
          "agentharborfs-daemon"
        ];
        doCheck = false; # Skip tests for faster builds
        meta = with pkgs.lib; {
          description = "AgentHarborFS control-plane daemon (in-VM and host)";
          license = licenses.agpl3Only;
          mainProgram = "agentharborfs-daemon";
        };
      };

      # SC31: build the AgentHarborFS interpose preload shim as an installable
      # shared library. VM/devcontainer images install it at
      # /usr/local/lib/libagentharborfs_interpose_shim.so; Nix packages expose the
      # same file under $out/lib for the CLI's package-relative lookup.
      agentharborfs-interpose-shim-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "agentharborfs-interpose-shim";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals isLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "--package"
          "agentharborfs-interpose-shim"
        ];
        doCheck = false; # Skip tests for faster builds
        postInstall = ''
          mkdir -p "$out/lib"
          shim="$(find target -type f \( -name 'libagentharborfs_interpose_shim.so' -o -name 'libagentharborfs_interpose_shim.dylib' -o -name 'agentharborfs_interpose_shim.dll' \) | head -n1)"
          if [ -z "$shim" ]; then
            echo "agentharborfs-interpose-shim shared library not found after cargo build" >&2
            exit 1
          fi
          install -m 0644 "$shim" "$out/lib/$(basename "$shim")"
        '';
        meta = with pkgs.lib; {
          description = "AgentHarborFS interpose preload shim";
          license = licenses.agpl3Only;
        };
      };

      # Native Linux packages cannot ship a shared library with a Nix RPATH:
      # the shim is loaded by arbitrary target-system processes through
      # LD_PRELOAD, so it must resolve only target-system libraries.
      agentharborfs-interpose-shim-portable =
        pkgs.runCommand "agentharborfs-interpose-shim-portable"
          {
            nativeBuildInputs = [ pkgs.patchelf ];
          }
          ''
            mkdir -p "$out/lib"
            shim="$(find ${agentharborfs-interpose-shim-binary}/lib -maxdepth 1 -type f -name 'libagentharborfs_interpose_shim.so' | head -n1)"
            if [ -z "$shim" ]; then
              echo "agentharborfs-interpose-shim shared library not found in ${agentharborfs-interpose-shim-binary}/lib" >&2
              exit 1
            fi
            cp "$shim" "$out/lib/libagentharborfs_interpose_shim.so"
            chmod +w "$out/lib/libagentharborfs_interpose_shim.so"
            patchelf --remove-rpath "$out/lib/libagentharborfs_interpose_shim.so" || true
            if patchelf --print-rpath "$out/lib/libagentharborfs_interpose_shim.so" | grep -q /nix/store; then
              echo "agentharborfs-interpose-shim still has a Nix store RPATH" >&2
              exit 1
            fi
            chmod -w "$out/lib/libagentharborfs_interpose_shim.so"
          '';

      # ==========================================================================
      # M13: Linux Package Split (updated by M2: CLI/GUI merge)
      # ==========================================================================
      # These packages enable modular installation of Agent Harbor components:
      # - agent-harbor-fs: FUSE filesystem host (agentharborfs-fuse binary)
      # - agent-harbor: Unified package (CLI + Electron + fs + daemon + ah-lib)
      #
      # M2: agent-harbor-cli and agent-harbor-gui have been merged into
      # agent-harbor. Browser-use and computer-use depend on Electron and
      # Playwright, making the CLI-only package insufficient for full
      # functionality. agent-harbor-cli-internal remains as an internal
      # build artifact only.
      #
      # Dependency chain:
      #   agent-harbor -> agent-harbor-fs -> fuse3
      # ==========================================================================

      # Build the agentharborfs-fuse binary from the workspace (Linux-only)
      # This is the standalone FUSE filesystem host for mounting agent workspaces.
      agentharborfs-fuse-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "agentharborfs-fuse";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals isLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "--package"
          "agentharborfs-fuse"
          "--bin"
          "agentharborfs-fuse"
        ];
        doCheck = false; # Skip tests for faster builds
        meta = with pkgs.lib; {
          description = "AgentHarborFS FUSE filesystem host for mounting agent workspaces";
          license = licenses.agpl3Only;
          mainProgram = "agentharborfs-fuse";
          # Only available on Linux (FUSE) and potentially macOS (macFUSE)
          platforms = platforms.linux ++ platforms.darwin;
        };
      };

      # Build the `agentharborfs-fuse-host` binary from the workspace. This is
      # the FUSE *host* process the `ah-fs-snapshots-daemon` spawns on demand to
      # serve a branch (distinct from the `agentharborfs-fuse` CLI above). It is
      # a separate binary in its own package, and FUSE support is opt-in via the
      # `fuse` feature (its `default = []`), so the feature is enabled here
      # exactly as `just`/`scripts` build it (`--features fuse`). Mirrors
      # `agentharborfs-fuse-binary`'s inputs.
      #
      # It MUST ship beside `ah-fs-snapshots-daemon` (see the daemon's
      # `postInstall`): the daemon resolves the host relative to its own
      # `current_exe()` and never through the ambient `PATH`, so a packaged /
      # fleet daemon that did not carry this binary could never launch the FUSE
      # host (issue
      # 2026-11-17-ah-branch-create-agentharborfs-fuse-on-linux-never-launches-the-host-...).
      agentharborfs-fuse-host-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "agentharborfs-fuse-host";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals isLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "--package"
          "agentharborfs-fuse-host"
          "--bin"
          "agentharborfs-fuse-host"
          "--features"
          "fuse"
        ];
        doCheck = false; # Skip tests for faster builds
        meta = with pkgs.lib; {
          description = "AgentHarborFS FUSE host helper spawned by ah-fs-snapshots-daemon";
          license = licenses.agpl3Only;
          mainProgram = "agentharborfs-fuse-host";
          platforms = platforms.linux ++ platforms.darwin;
        };
      };

      # agent-harbor-fs: Minimal package containing just the FUSE filesystem host.
      # This is the base layer that agent-harbor-cli depends on.
      # Runtime dependency: fuse3 (Linux) or macFUSE (macOS)
      #
      # The fuse3 runtime dependency is expressed via propagatedBuildInputs so that:
      # 1. Nix-based consumers automatically get fuse3 in their environment
      # 2. The dependency relationship is visible for packaging tools
      # 3. The .deb/.rpm bundlers can detect and declare the system package dependency
      agent-harbor-fs = pkgs.symlinkJoin {
        name = "agent-harbor-fs";
        # SC31: bundle the in-VM AgentHarborFS control-plane daemon
        # alongside the FUSE host so a single `apt install
        # agent-harbor-fs` (or Nix `agent-harbor-fs` derivation)
        # provides everything the in-VM image needs to mount and
        # serve AgentHarborFS branches.
        paths = [
          agentharborfs-fuse-binary
          agentharborfs-daemon-binary
          agentharborfs-interpose-shim-binary
        ];
        # Note: symlinkJoin doesn't natively support propagatedBuildInputs,
        # but we can add it via passthru for introspection by packaging tools.
        # The actual fuse3 library is a runtime dependency that must be present
        # on the system for agentharborfs-fuse to function.
        passthru = {
          # Runtime dependencies that must be present for the package to function.
          # fuse3 provides libfuse3 and the fusermount3 helper binary.
          runtimeDependencies = [ pkgs.fuse3 ];
        };
        meta = with pkgs.lib; {
          description = "Agent Harbor FUSE filesystem host + AgentHarborFS daemon";
          license = licenses.agpl3Only;
          mainProgram = "agentharborfs-fuse";
        };
      };

      # Internal build artifact: symlinkJoin with all CLI components.
      # M2: This is no longer exposed as a separate package. It is used internally
      # by the unified agent-harbor derivation below.
      # `mkAgentHarborCliInternal`, `mkAgentHarborCli` and `mkAgentHarbor` take
      # the channel-bearing binaries as arguments, so the dev `agent-harbor` and
      # the release-channel `agent-harbor-release` are assembled by the same
      # code from the binaries of their own channel; `nameSuffix` tells the two
      # apart in the store.
      mkAgentHarborCliInternal =
        {
          nameSuffix ? "",
          ah,
          fsSnapshotsDaemon,
          background,
        }:
        pkgs.symlinkJoin {
          name = "agent-harbor-cli-internal${nameSuffix}";
          paths = [
            ah
            fsSnapshotsDaemon
            background
            agentharborfs-interpose-shim-binary
            sandbox-tools
            # M20: AI tools moved to agent-harbor-ai-tools package
          ];
        };
      agent-harbor-cli-internal = mkAgentHarborCliInternal {
        ah = ah-binary;
        fsSnapshotsDaemon = ah-fs-snapshot-daemon-binary;
        background = linuxBackground.native;
      };

      # M2: agent-harbor-cli is retained as an internal build artifact for backward
      # compatibility but is no longer exposed as a separate installable package.
      # Users should install agent-harbor (unified) instead.
      agent-harbor-cli = mkAgentHarborCli { cliInternal = agent-harbor-cli-internal; };
      mkAgentHarborCli =
        {
          nameSuffix ? "",
          cliInternal,
        }:
        let
          # The build script below names its inputs as before the split.
          agent-harbor-cli-internal = cliInternal;
        in
        pkgs.runCommand "agent-harbor-cli${nameSuffix}"
          {
            nativeBuildInputs = [ pkgs.makeWrapper ];
            passthru = {
              propagatedPackages = [ agent-harbor-fs ];
              runtimeDependencies = agent-harbor-fs.passthru.runtimeDependencies;
              # Export the important binaries for bundler detection
              binaries = [
                "ah"
                "ah-background"
                "ah-fs-snapshots-daemon"
                "llm-api-proxy"
                "oq"
              ];
            };
            meta = with pkgs.lib; {
              description = "Agent Harbor command-line interface";
              license = licenses.agpl3Only;
              mainProgram = "ah";
            };
          }
          ''
            mkdir -p $out/bin

            # Create wrapper scripts for each important binary
            # This ensures the NixOS bundler creates proper /usr/bin entries

            # ah - main CLI (with sandbox tools path)
            makeWrapper ${agent-harbor-cli-internal}/bin/ah $out/bin/ah \
              --set AH_SANDBOX_TOOLS_DIR ${agent-harbor-cli-internal}

            # ah-fs-snapshots-daemon - snapshot management daemon
            ln -s ${agent-harbor-cli-internal}/bin/ah-fs-snapshots-daemon $out/bin/ah-fs-snapshots-daemon
            ln -s ${agent-harbor-cli-internal}/bin/ah-background $out/bin/ah-background

            # Transparent request capture helpers (on by default): the
            # capture proxy and the command-trace shim it injects. `ah` finds
            # them beside its own executable inside ah-binary; these links
            # expose them from the installed package as well.
            ln -s ${agent-harbor-cli-internal}/bin/llm-api-proxy $out/bin/llm-api-proxy
            # The bundled `oq` (see `ahPostInstall`); `ah` finds it beside its
            # own executable, and the link puts it on the package's PATH too.
            ln -s ${agent-harbor-cli-internal}/bin/oq $out/bin/oq
            mkdir -p $out/lib
            for shim in ${agent-harbor-cli-internal}/lib/libah_command_trace_shim.*; do
              ln -s "$shim" "$out/lib/$(basename "$shim")"
            done

            # M20: AI tools moved to agent-harbor-ai-tools package
          '';

      # ==========================================================================
      # M20: Separate AI Coding Agents Package
      # ==========================================================================
      # agent-harbor-ai-tools: Standalone package containing AI coding assistants.
      # This package extracts codex, codex-acp, and claude-code-acp into a separate
      # installable unit, allowing users to install AI tools independently.
      #
      # Note: This uses the portable AI tools for lightweight packaging.
      # For Nix-native installations, use the ai-coding-agents package directly.
      # ==========================================================================
      agent-harbor-ai-tools =
        pkgs.runCommand "agent-harbor-ai-tools"
          {
            passthru = {
              # Export the binaries for bundler detection
              binaries = [
                "codex"
                "codex-acp"
                "claude-code-acp"
              ];
            };
            meta = with pkgs.lib; {
              description = "AI coding agents for Agent Harbor (codex, codex-acp, claude-code-acp)";
              license = licenses.mit;
            };
          }
          ''
            mkdir -p $out/bin $out/lib

            # AI coding agents (M20)
            ln -s ${ai-coding-agents}/bin/codex $out/bin/codex
            ln -s ${ai-coding-agents}/bin/codex-acp $out/bin/codex-acp
            ln -s ${ai-coding-agents}/bin/claude-code-acp $out/bin/claude-code-acp
          '';

      # agent-harbor: Unified package combining CLI + Electron + fs + daemon + ah-lib.
      # M2: This merges the former agent-harbor-cli and agent-harbor-gui into a
      # single package. Browser-use and computer-use features depend on Electron
      # and Playwright, making the CLI-only package insufficient.
      #
      # Components included:
      # - agentharborfs-fuse (from agent-harbor-fs)
      # - ah, ah-fs-snapshots-daemon, llm-api-proxy (from agent-harbor-cli)
      # - sandbox-tools (bundled toolchain for sandbox environments)
      # - AI coding agents (from agent-harbor-ai-tools) - M20
      # - ah-lib standard library (review agents, skills, agent prompts)
      #
      # M3: Hard runtime dependencies for computer-use features:
      # - sway, cage, wayland-utils — Wayland compositors (headless desktop sessions)
      # - at-spi2-core, at-spi2-atk — accessibility bus (desktop automation)
      # - rustdesk — remote desktop intervention (--allow-desktop-sharing)
      # - ffmpeg-full — video recording (session recording in desktop mode)
      # - tesseract — OCR (ah desktop ocr)
      # - appium wrapper — automation server (desktop automation)
      #
      # For lightweight installations, use agent-harbor-fs (FUSE only)
      # or agent-harbor-ai-tools (AI agents only).
      agent-harbor = mkAgentHarbor {
        cli = agent-harbor-cli;
        cliInternal = agent-harbor-cli-internal;
      };
      mkAgentHarbor =
        {
          nameSuffix ? "",
          descriptionSuffix ? "",
          # Extra derivation attributes: the release output's channel marker.
          extraAttrs ? { },
          cli,
          cliInternal,
        }:
        let
          # The build script below names its inputs as before the split.
          agent-harbor-cli = cli;
          agent-harbor-cli-internal = cliInternal;
          ah-lib-path = ../ah-lib;

          # M3: Hard runtime dependencies for computer-use features. Keep this
          # aligned with the devshell and devcontainer base so `ah desktop`
          # works from the production package without ad hoc host installs.
          computerUseHardDeps = config.legacyPackages.computerUseRuntimes or [ ];

          # Linux VM session runtime tools. The QEMU backend shells out to these
          # programs when importing images, creating NoCloud seeds, and moving
          # files in/out of guests.
          #
          # `vm-harness` (gosti) is the binary the Rust `GostiOrchestrator`
          # drives. Linking it here puts it in `$out/bin`, which the `ah`
          # wrapper prepends to PATH, so the bare `vm-harness` name that
          # `ah_vm::backends::gosti::DEFAULT_GOSTI_BINARY` resolves is satisfied
          # from the pinned store path — no manual host install. This is purely
          # additive: gosti remains opt-in (`--orchestrator gosti` /
          # `AH_VM_ORCHESTRATOR=gosti`), and `AH_VM_HARNESS_BIN` still overrides.
          vmSessionHardDeps = pkgs.lib.optionals isLinux [
            pkgs.qemu # qemu-system-*, qemu-img
            pkgs.cloud-utils # cloud-localds
            pkgs.openssh # ssh, scp, ssh-keygen
            inputs'.vm-harness.packages.default # gosti `vm-harness` CLI
          ];

          # Linux sandbox runtime tools. A sandboxed agent that may reach the
          # network (every LLM-backed agent) gets user-mode networking from
          # slirp4netns; without it on PATH the launch is refused outright
          # ("slirp4netns, needed for the requested internet access not found
          # on PATH"), so a stock host cannot run a sandboxed session at all.
          sandboxHardDeps = pkgs.lib.optionals isLinux [ pkgs.slirp4netns ];

          # GuiAssert — the desktop substrate `ah desktop` drives through
          # `crates/ah-desktop-guiassert` (the default on Linux since GA5a,
          # `--substrate guiassert` elsewhere)
          # (specs/Computer-Use/GuiAssert-Substrate.md § Packaging). Linking
          # it into `$out/bin` puts the pinned `guiassert` on the `ah`
          # wrapper's PATH, so the bare name the binding resolves by default
          # (`ah_desktop_guiassert::config::DEFAULT_BINARY`) needs no host
          # install: on Linux a missing `guiassert` is the default failing
          # (an error naming this package, the dev shell, `AH_GUIASSERT_BIN`
          # and `--substrate native`, never a native fallback), so the
          # package must carry it. `AH_GUIASSERT_BIN` still overrides. GuiAssert builds for every
          # system this flake declares, so unlike `vmSessionHardDeps` this is
          # not Linux-gated. The fixture build is a test tool and stays in the
          # dev shell only.
          guiassertHardDeps = [ inputs'.guiassert.packages.guiassert ];
        in
        pkgs.runCommand "agent-harbor${nameSuffix}"
          (
            extraAttrs
            // {
              passthru = {
                # All component packages that make up this unified package
                components = {
                  fs = agent-harbor-fs;
                  cli = agent-harbor-cli;
                  ai-tools = agent-harbor-ai-tools; # M20
                };
                # Inherit runtime dependencies (fuse3 from agent-harbor-fs)
                runtimeDependencies =
                  agent-harbor-fs.passthru.runtimeDependencies
                  ++ computerUseHardDeps
                  ++ vmSessionHardDeps
                  ++ sandboxHardDeps
                  ++ guiassertHardDeps;
              };
              meta = with pkgs.lib; {
                description = "Agent Harbor - Unified AI agent runtime suite (CLI + Electron + FUSE + daemon)${descriptionSuffix}";
                license = licenses.agpl3Only;
                mainProgram = "ah";
              };
            }
          )
          ''
            mkdir -p $out/bin $out/share/agent-harbor

            # Link all binaries from sub-packages
            for pkg in ${agent-harbor-fs} ${agent-harbor-cli} ${agent-harbor-ai-tools}; do
              if [ -d "$pkg/bin" ]; then
                for bin in "$pkg"/bin/*; do
                  [ -e "$bin" ] && ln -sf "$bin" "$out/bin/$(basename "$bin")"
                done
              fi
              if [ -d "$pkg/lib" ]; then
                mkdir -p "$out/lib"
                for lib in "$pkg"/lib/*; do
                  [ -e "$lib" ] && ln -sf "$lib" "$out/lib/$(basename "$lib")"
                done
              fi
            done

            # Replace the symlinked CLI with a Nix-aware wrapper. The Rust
            # binary only understands generic runtime-root metadata; this
            # wrapper supplies the Nix store path, AH_BIN for self re-exec, and
            # per-runner indirect roots for long-lived `ah agent record`
            # processes.
            rm -f "$out/bin/ah"
            ${import ./lib/agent-harbor-wrapper.nix {
              inherit pkgs;
              ahExecutable = "${agent-harbor-cli}/bin/ah";
              sandboxToolsDir = "${agent-harbor-cli-internal}";
            }}

            # M3: Link hard runtime dependency binaries into $out/bin
            ${pkgs.lib.concatMapStringsSep "\n" (dep: ''
              if [ -d "${dep}/bin" ]; then
                for bin in "${dep}"/bin/*; do
                  local_name="$(basename "$bin")"
                  # Don't overwrite core binaries
                  [ ! -e "$out/bin/$local_name" ] && ln -sf "$bin" "$out/bin/$local_name" || true
                done
              fi
            '') (computerUseHardDeps ++ vmSessionHardDeps ++ sandboxHardDeps ++ guiassertHardDeps)}

            # M2: Install ah-lib standard library
            cp -r ${ah-lib-path} $out/share/agent-harbor/ah-lib
            ${pkgs.lib.optionalString pkgs.stdenv.isLinux ''
              # APR-AREQ6: the polkit action through which the daemon asks the
              # person to confirm it is them deciding an approval request
              # (ah_user_presence::polkit). polkit reads the actions of the
              # packages in a NixOS system's environment.systemPackages.
              install -Dm0644 ${../packaging/linux/polkit/org.agentharbor.approval.policy} \
                $out/share/polkit-1/actions/org.agentharbor.approval.policy
              # APR-AREQ14/15: the polkit action the key-custody broker
              # authenticates the person with before it signs an approval
              # front-end's decision (ah_key_custody::decision).
              install -Dm0644 ${../packaging/linux/polkit/dev.agentharbor.approvals.decide.policy} \
                $out/share/polkit-1/actions/dev.agentharbor.approvals.decide.policy
            ''}
          '';

      # The release-channel `agent-harbor` (specs/Local-State-Channels.md
      # § Rollout order): what the NixOS modules that run `ah` (the
      # fleet hub's `services.agent-harbor.fleet-hub.package`, `ah server start`) of a fleet that pins
      # `ah-release` run. Assembled by `mkAgentHarbor` like `agent-harbor`, from
      # the release-channel builds of its channel-bearing binaries (those
      # linking `ah-domain-types`): `ah`, `llm-api-proxy`, `ah-command-relay`
      # and the bundled remote-session daemon come from `ah-release` itself,
      # the very derivation a fleet installs as its home CLI, and
      # `ah-fs-snapshots-daemon` is rebuilt for the release channel. The
      # AgentHarborFS binaries, the interpose shim, sandbox-tools and the AI
      # tools link no channel and are shared with `agent-harbor`
      # (tests/nix-package-channel-test checks both halves of that against
      # the dependency graph). The derivation carries `AH_BUILD_CHANNEL` as a
      # marker, which also refuses a dirty tree.
      agent-harbor-release =
        let
          what = releaseOutputName "agent-harbor-release";
          cliInternal = mkAgentHarborCliInternal {
            nameSuffix = "-release";
            ah = ah-release;
            fsSnapshotsDaemon = withReleaseChannel "${what} (its ah-fs-snapshots-daemon)" ah-fs-snapshot-daemon-binary;
            background = linuxBackground.mkNative linuxBackgroundRelease;
          };
        in
        mkAgentHarbor {
          nameSuffix = "-release";
          descriptionSuffix = " (release channel)";
          extraAttrs = releaseChannelEnv what;
          inherit cliInternal;
          cli = mkAgentHarborCli {
            nameSuffix = "-release";
            inherit cliInternal;
          };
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

      # YAML automation runner for GUI automation via VNC + OCR.
      # This package is provided by nixos-modules for reusable VM infrastructure.
      # Linux-only for now because it depends on Tesseract OCR.
      nixosModulesPackages = inputs'.nixos-modules.packages or { };
      yaml-automation-runner =
        if isLinux && nixosModulesPackages ? yaml-automation-runner then
          nixosModulesPackages.yaml-automation-runner
        else
          null;

      # Build ah-followerd binary from the workspace
      # This is the follower daemon for multi-OS fleet testing
      # We wrap it with patchelf to make it use the system dynamic linker
      # so it can run in Ubuntu VMs without Nix store dependencies
      ah-followerd-binary-unwrapped = workspaceRustPlatform.buildRustPackage rec {
        pname = "ah-followerd";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals isLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "-p"
          "ah-followerd"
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

      # Portable agentharborfs-fuse binary for non-Nix Linux systems
      # This patches the binary to use the standard system dynamic linker (/lib64/ld-linux-x86-64.so.2)
      # and removes Nix store rpath references, allowing it to run on any x86_64 Linux distribution
      # (e.g., Ubuntu, Debian, Fedora) without requiring the Nix store.
      #
      # Uses the musl static build for maximum portability - no glibc version dependencies.
      # Note: FUSE binaries still require libfuse3 to be installed on the target system.
      agentharborfs-fuse-portable = pkgs.runCommand "agentharborfs-fuse-portable" { } ''
        mkdir -p $out/bin
        # Use the musl static build - fully self-contained, no glibc dependency
        cp ${agentharborfs-fuse-musl}/bin/agentharborfs-fuse $out/bin/agentharborfs-fuse
      '';

      # Portable ah CLI binary for non-Nix Linux systems
      # Uses the musl static build for maximum portability - no glibc version dependencies.
      # The binary is fully self-contained with libseccomp statically linked.
      #
      # Stripped (BPP-M2p size follow-up, specs/Packaging.md § 2. Native
      # Packages via nfpm): every package that ships this `ah` (the nFPM
      # packages, the Electron app's resources/cli/, the portable tarball)
      # carried its symbol table, 26 MB of v0.6.17's 251 MB, which nothing
      # reads at run time; the release profile writes no DWARF, so the symbol
      # table is all a strip removes. Panic backtraces then show addresses
      # only. The unstripped binary of the same source stays buildable as
      # `ah-musl` / `ah-musl-release`. scripts/check_nfpm_packages.py
      # --stripped-ah refuses a release package whose `ah` has a symbol table.
      stripPortableAh =
        name: ah:
        pkgs.runCommand name { } ''
          mkdir -p $out/bin
          cp ${ah}/bin/ah $out/bin/ah
          chmod +w $out/bin/ah
          ${pkgs.stdenv.cc.bintools.bintools}/bin/strip --strip-all $out/bin/ah
          chmod -w $out/bin/ah
        '';

      # Use the musl static build - fully self-contained, no external dependencies
      ah-portable = stripPortableAh "ah-portable" ah-musl;

      ah-portable-release = stripPortableAh "ah-portable-release" (
        withReleaseChannel (releaseOutputName "ah-portable-release") ah-musl
      );

      # The CodeTracer test kit (codetracer-pm spec/GUI/Agent-Harbor-Front-End.md,
      # "Running the Agent Harbor suites in CI"): `mock-agent` and the e2e
      # scenarios in one byte-reproducible tarball, which CodeTracer's CI
      # fetches by sha256 without reading this repository. It carries no `ah`:
      # CodeTracer takes `ah` from the published release tarball, because the
      # dev-channel `ah` built here embeds internal host names and notes
      # (agent-harbor-pm issue, 2026-12-12). `mock-agent` is a static musl
      # build, so it runs without the Nix store.
      # It links libseccomp through ah-core's sandbox, so it takes the same
      # static inputs as `ah-musl` below.
      mock-agent-musl = workspaceStaticRustPlatform.buildRustPackage {
        pname = "mock-agent-musl";
        version = agentHarborVersion;
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        cargoBuildFlags = [
          "--package"
          "mock-agent"
          "--bin"
          "mock-agent"
        ];
        doCheck = false;
        CARGO_BUILD_TARGET = muslRustTarget;
        CARGO_BUILD_RUSTFLAGS = "-C target-feature=+crt-static -C link-arg=-static";
        nativeBuildInputs = [ pkgs.pkgsStatic.pkg-config ];
        buildInputs = with pkgs.pkgsStatic; [
          libseccomp.dev
          libseccomp.lib
          openssl.dev
          openssl.out
        ];
        PKG_CONFIG_ALL_STATIC = "1";
        OPENSSL_STATIC = "1";
        LIBSECCOMP_STATIC = "1";
        OPENSSL_NO_VENDOR = "1";
        meta = with pkgs.lib; {
          description = "Agent Harbor's scenario-driven mock ACP agent (musl static build)";
          license = licenses.agpl3Only;
          mainProgram = "mock-agent";
          platforms = [
            "x86_64-linux"
            "aarch64-linux"
          ];
        };
      };
      mock-agent-portable = pkgs.runCommand "mock-agent-portable" { } ''
        mkdir -p $out/bin
        cp ${mock-agent-musl}/bin/mock-agent $out/bin/mock-agent
        chmod +w $out/bin/mock-agent
        ${pkgs.stdenv.cc.bintools.bintools}/bin/strip --strip-all $out/bin/mock-agent
        chmod -w $out/bin/mock-agent
      '';
      e2e-scenarios = pkgs.runCommand "agent-harbor-e2e-scenarios" { } ''
        mkdir -p $out/share/e2e-scenarios
        cp ${../tests/scenarios/e2e}/*.yaml $out/share/e2e-scenarios/
      '';
      ah-test-kit = pkgs.runCommand "ah-test-kit" { } ''
        mkdir -p $out/bin $out/share
        cp ${mock-agent-portable}/bin/mock-agent $out/bin/mock-agent
        cp -r ${e2e-scenarios}/share/e2e-scenarios $out/share/e2e-scenarios
        echo ${pkgs.lib.escapeShellArg flakeRevision} > $out/REVISION
      '';
      # Byte-reproducible from its commit (sorted names, mtime 0, owner 0,
      # gzip -n), so a rebuild publishes the same sha256.
      ah-test-kit-tarball =
        pkgs.runCommand "ah-test-kit-tarball"
          {
            nativeBuildInputs = [
              pkgs.gnutar
              pkgs.gzip
            ];
          }
          ''
            mkdir -p $out work/ah-test-kit
            cp -r ${ah-test-kit}/. work/ah-test-kit/
            chmod -R u+w work
            name=ah-test-kit-${pkgs.stdenv.hostPlatform.system}.tar.gz
            tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner \
              --format=gnu -C work -cf - ah-test-kit | gzip -n -9 > $out/$name
            (cd $out && sha256sum $name > $name.sha256)
          '';

      # Portable ah-fs-snapshots-daemon binary for non-Nix Linux systems
      # Uses the musl static build for maximum portability - no glibc version dependencies.
      ah-fs-snapshots-daemon-portable = pkgs.runCommand "ah-fs-snapshots-daemon-portable" { } ''
        mkdir -p $out/bin
        # Use the musl static build - fully self-contained, no external dependencies
        cp ${ah-fs-snapshots-daemon-musl}/bin/ah-fs-snapshots-daemon $out/bin/ah-fs-snapshots-daemon
      '';

      ah-fs-snapshots-daemon-portable-release =
        pkgs.runCommand "ah-fs-snapshots-daemon-portable-release" { }
          ''
            mkdir -p $out/bin
            cp ${withReleaseChannel (releaseOutputName "ah-fs-snapshots-daemon-portable-release") ah-fs-snapshots-daemon-musl}/bin/ah-fs-snapshots-daemon $out/bin/ah-fs-snapshots-daemon
          '';

      # Portable agentharborfs-daemon for native Linux packages and SC27 Ubuntu
      # base images. The daemon has no Nix-only runtime dependencies; strip
      # the RPATH and point the ELF interpreter at the standard glibc loader.
      agentharborfs-daemon-portable =
        pkgs.runCommand "agentharborfs-daemon-portable"
          {
            nativeBuildInputs = [ pkgs.patchelf ];
          }
          ''
            mkdir -p "$out/bin"
            cp ${agentharborfs-daemon-binary}/bin/agentharborfs-daemon "$out/bin/agentharborfs-daemon"
            chmod +w "$out/bin/agentharborfs-daemon"
            patchelf --set-interpreter ${portableLinuxDynamicLinker} "$out/bin/agentharborfs-daemon"
            patchelf --remove-rpath "$out/bin/agentharborfs-daemon" || true
            if patchelf --print-rpath "$out/bin/agentharborfs-daemon" | grep -q /nix/store; then
              echo "agentharborfs-daemon still has a Nix store RPATH" >&2
              exit 1
            fi
            chmod -w "$out/bin/agentharborfs-daemon"
          '';

      # Portable llm-api-proxy binary for non-Nix Linux systems
      # Uses the musl static build for maximum portability.
      llm-api-proxy-portable = pkgs.runCommand "llm-api-proxy-portable" { } ''
        mkdir -p $out/bin
        cp ${llm-api-proxy-musl}/bin/llm-api-proxy $out/bin/llm-api-proxy
      '';

      llm-api-proxy-portable-release = pkgs.runCommand "llm-api-proxy-portable-release" { } ''
        mkdir -p $out/bin
        cp ${withReleaseChannel (releaseOutputName "llm-api-proxy-portable-release") llm-api-proxy-musl}/bin/llm-api-proxy $out/bin/llm-api-proxy
      '';

      # ==========================================================================
      # M16: Third-Party AI Coding Agents for Bundled Packages
      # ==========================================================================
      # This package bundles third-party AI coding assistants for inclusion in
      # agent-harbor-cli and agent-harbor packages. These tools enable AI-assisted
      # development workflows directly from the Agent Harbor installation.
      #
      # Included tools:
      #   - codex: OpenAI's Codex CLI for AI-assisted coding
      #   - codex-acp: Codex with Agent Client Protocol support
      #   - claude-code-acp: Claude Code with Agent Client Protocol support
      #
      # codex-acp is sourced from nixpkgs so flake input bumps can reuse the
      # official binary cache instead of compiling pinned upstream agent flakes
      # locally. codex is not: see the comment on `ai-coding-agents` below.
      # ==========================================================================
      # The adapter and its `claude-code-acp` alias are the ones
      # nix/package-sets/tools.nix defines for the dev shell (`aiCodingAgents`):
      # one definition, wrapped with `--set CLAUDE_CODE_EXECUTABLE` pointing at
      # the pinned `claude-code-default` (nix/agent-versions.nix). A second
      # wrapper here used to point at nixpkgs' own `claude-code`, so the
      # installed packages ran a different, older Claude Code than the dev
      # shell. The `claude-agent-acp-pinned-claude-code` check holds every
      # packaged adapter to the pin.
      claude-code-acp-bin = config.legacyPackages.claude-code-acp-package;
      claude-code-acp-alias = config.legacyPackages.claude-code-acp-alias;

      # codex is upstream's prebuilt release at `codex-default`
      # (nix/agent-versions.nix), packaged by `mkCodexVersionEntry` in
      # nix/package-sets/tools.nix, not nixpkgs' `pkgs.codex`. The nixpkgs
      # derivation (0.128.0 at the locked revision) is not on cache.nixos.org,
      # release jobs cannot push to Attic, and building it from source took
      # one to more than three hours on the macOS release runners, which ran
      # `build-macos` past GitHub's six-hour limit in dry run 44565465437.
      # Operator decision C1 (a), Zahary Karadjov, 2026-11-20
      # (resolved issue, in git history:
      # issues/2026-11-20-the-release-macos-job-hits-the-six-hour-default-limit-while-it-builds-codex-from-source.org).
      # The bundle and the dev shell now also run the same codex. One
      # derivation serves every system, so Linux Nix consumers of this
      # package (`agent-harbor-ai-tools`, the `ai-tools` component) get the
      # same prebuilt codex. `codex-portable` below, used by the lightweight
      # Linux packages, still repackages `pkgs.codex`.
      # tests/macos_release_codex_contract.py pins this wiring.
      ai-coding-agents = pkgs.symlinkJoin {
        name = "ai-coding-agents";
        paths = [
          config.legacyPackages.codex-default-package
          pkgs.codex-acp
          claude-code-acp-bin
          claude-code-acp-alias
        ];
        meta = with pkgs.lib; {
          description = "AI coding assistants bundled with Agent Harbor (codex, codex-acp, claude-code-acp)";
          license = licenses.mit;
        };
      };

      # ==========================================================================
      # M17: Portable AI Tool Binaries for Lightweight Packaging
      # ==========================================================================
      # These derivations create portable versions of AI coding tools that can run
      # on standard Linux distributions without requiring the Nix store.
      #
      # For codex and codex-acp, we use musl static builds for maximum portability.
      # These binaries are fully statically linked and work on any Linux distribution
      # regardless of glibc version (Ubuntu, Debian, Fedora, RockyLinux, AlmaLinux, etc.)
      # ==========================================================================

      # Portable codex binary.
      #
      # `pkgs.codex` is a makeCWrapper: a small wrapper that execs the real
      # `.codex-wrapped` ELF (with `--prefix PATH` for ripgrep + bubblewrap). Both
      # the wrapper's exec target and the inner ELF's interpreter/RPATH point at
      # /nix/store, so neither runs on a stock Debian/RPM box (M25 flags it).
      # Repackage portably: take the real `.codex-wrapped`, patchelf it to the
      # system dynamic linker and drop the Nix RPATH, and install it directly as
      # `codex` (argv0 is then naturally `codex`). ripgrep + bubblewrap come from
      # the ai-tools package's declared Depends instead of the wrapper's PATH.
      codex-portable = pkgs.runCommand "codex-portable" { nativeBuildInputs = [ pkgs.patchelf ]; } ''
        mkdir -p $out/bin
        cp ${pkgs.codex}/bin/.codex-wrapped $out/bin/codex
        chmod +w $out/bin/codex
        patchelf --set-interpreter /lib64/ld-linux-x86-64.so.2 $out/bin/codex
        patchelf --remove-rpath $out/bin/codex || true
        chmod -w $out/bin/codex
      '';

      # Portable codex-acp binary (single ELF, no wrapper — just patchelf it).
      codex-acp-portable =
        pkgs.runCommand "codex-acp-portable" { nativeBuildInputs = [ pkgs.patchelf ]; }
          ''
            mkdir -p $out/bin
            cp ${pkgs.codex-acp}/bin/codex-acp $out/bin/codex-acp
            chmod +w $out/bin/codex-acp
            patchelf --set-interpreter /lib64/ld-linux-x86-64.so.2 $out/bin/codex-acp
            patchelf --remove-rpath $out/bin/codex-acp || true
            chmod -w $out/bin/codex-acp
          '';

      # claude-code-acp portable package for lightweight Linux packaging.
      # Unlike codex and codex-acp (which are ELF binaries), claude-code-acp is a
      # Node.js application. This package:
      #   1. Bundles the npm package content (dist/ and node_modules/)
      #   2. Creates a wrapper script using /usr/bin/env node (system Node.js)
      #
      # The nfpm packages should declare nodejs as a dependency.
      # Total size: ~65MB (mostly npm dependencies)
      claude-code-acp-portable =
        let
          claude-code-acp = claude-code-acp-upstream;
        in
        pkgs.runCommand "claude-code-acp-portable"
          {
            nativeBuildInputs = [ ];
          }
          ''
            mkdir -p $out/bin $out/lib/claude-code-acp

            # Copy the npm package contents (without the Nix wrapper).
            # Upstream renamed the npm package from @zed-industries/claude-code-acp
            # to @agentclientprotocol/claude-agent-acp (both the scope and the name
            # changed). Match any scope + either name instead of hard-coding the old
            # path (which made the glob expand to nothing and `cp` fail with
            # "missing destination file operand").
            acp_src=$(ls -d ${claude-code-acp}/lib/node_modules/*/claude-*-acp 2>/dev/null | head -1)
            if [ -z "$acp_src" ]; then
              echo "ERROR: no */claude-*-acp npm dir under ${claude-code-acp}/lib/node_modules" >&2
              ls -R ${claude-code-acp}/lib/node_modules >&2 || true
              exit 1
            fi
            cp -r "$acp_src"/* $out/lib/claude-code-acp/

            # Create a wrapper script that uses system Node.js
            cat > $out/bin/claude-code-acp << 'WRAPPER'
            #!/usr/bin/env node
            // claude-code-acp wrapper for system Node.js
            // This wrapper loads the claude-code-acp npm package from /usr/lib/agent-harbor/claude-code-acp

            const path = require('path');
            const libPath = '/usr/lib/agent-harbor/claude-code-acp';
            require(path.join(libPath, 'dist', 'index.js'));
            WRAPPER

            chmod +x $out/bin/claude-code-acp
          '';

      # Combined portable AI tools package for lightweight packaging
      # Includes ELF binaries (patchelf'd) and Node.js packages (wrapper scripts).
      ai-coding-agents-portable = pkgs.symlinkJoin {
        name = "ai-coding-agents-portable";
        paths = [
          codex-portable
          codex-acp-portable
          claude-code-acp-portable
        ];
        meta = with pkgs.lib; {
          description = "Portable AI coding assistants for lightweight Linux packages (codex, codex-acp, claude-code-acp)";
          license = licenses.mit;
        };
      };

      # ==========================================================================
      # Musl Static Builds (Experimental)
      # ==========================================================================
      # Fully static binaries built with musl libc. These have no runtime
      # dependencies and work on any Linux distribution regardless of glibc version.
      #
      # Pros:
      #   - Works on any Linux distribution (no glibc version requirements)
      #   - Truly portable - single binary, no dependencies
      #   - Works in minimal containers (Alpine, scratch)
      #
      # Cons:
      #   - Larger binary sizes (statically linked C library)
      #   - Some features may not work (e.g., NSS for DNS resolution)
      #   - Longer build times
      #
      # These are built using pkgsCross.musl64 which cross-compiles to the
      # x86_64-unknown-linux-musl target.
      # ==========================================================================

      # Musl-based static agentharborfs-fuse binary
      # Note: Uses pkgsStatic for static linking but libfuse3 is dynamically linked
      # because FUSE requires runtime kernel interaction.
      agentharborfs-fuse-musl =
        let
          # pkgsStatic provides static musl libraries
          staticPkgs = pkgs.pkgsStatic;
        in
        workspaceStaticRustPlatform.buildRustPackage rec {
          pname = "agentharborfs-fuse-musl";
          version = "0.1.0";
          src = rustWorkspaceSource;
          cargoLock = workspaceCargoLock;
          cargoBuildFlags = [
            "-p"
            "agentharborfs-fuse"
          ];
          doCheck = false;

          # Force static linking where possible
          CARGO_BUILD_TARGET = muslRustTarget;
          CARGO_BUILD_RUSTFLAGS = "-C target-feature=+crt-static";

          nativeBuildInputs = with staticPkgs; [
            pkg-config
          ];
          buildInputs = with staticPkgs; [
            fuse3.dev
            fuse3.out
          ];

          # Static linking flags (fuse3 may still be dynamic due to kernel interaction)
          PKG_CONFIG_ALL_STATIC = "1";

          meta = with pkgs.lib; {
            description = "AgentHarborFS FUSE filesystem host (musl static build)";
            license = licenses.agpl3Only;
            platforms = [
              "x86_64-linux"
              "aarch64-linux"
            ];
          };
        };

      # Musl-based static ah CLI binary
      # Note: Uses pkgsStatic for fully static linking. This produces a single
      # binary with no external dependencies that works on any Linux system.
      ah-musl =
        let
          # pkgsStatic provides fully static linking with musl
          staticPkgs = pkgs.pkgsStatic;
        in
        workspaceStaticRustPlatform.buildRustPackage rec {
          pname = "ah-musl";
          version = "0.1.0";
          src = rustWorkspaceSource;
          cargoLock = workspaceCargoLock;
          cargoBuildFlags = [
            "-p"
            "ah-cli"
            "--no-default-features"
            "--features"
            "zfs,btrfs"
          ];
          doCheck = false;

          # Force static linking
          CARGO_BUILD_TARGET = muslRustTarget;
          # -C target-feature=+crt-static: Link CRT statically
          # -C link-arg=-static: Tell linker to produce static binary
          CARGO_BUILD_RUSTFLAGS = "-C target-feature=+crt-static -C link-arg=-static";

          nativeBuildInputs = with staticPkgs; [
            pkgs.git
            pkg-config
          ];
          buildInputs = with staticPkgs; [
            # libseccomp for sandbox functionality
            libseccomp.dev
            libseccomp.lib
            # openssl for TLS (if needed)
            openssl.dev
            openssl.out
            # alsa-sys is pulled in by voice/audio support and requires alsa.pc
            # during the musl build, matching the glibc CLI derivation above.
            alsa-lib.dev
            alsa-lib.out
          ];

          # A dev-channel build, like the default `ah` (see devChannelEnv).
          env = devChannelEnv;

          # Static linking flags
          PKG_CONFIG_ALL_STATIC = "1";
          OPENSSL_STATIC = "1";
          LIBSECCOMP_STATIC = "1";
          OPENSSL_NO_VENDOR = "1";

          # NOTE: the embedded WebUI is NOT controlled by any env var. rust-embed
          # (crates/ah-rest-server/src/webui_assets.rs) embeds webui/app/dist/client/
          # at compile time iff that directory is present in `src` — which here is
          # `rustWorkspaceSource`, gated by `webuiCsrExists`/`webuiAssets` above.
          # So this musl/portable `ah` ships the WebUI exactly when the release
          # pipeline ran `build-webui-csr-embed` first (see the build-linux job).
          # A previous `AH_WEBUI_DIST = ""` here was a no-op (read nowhere in the
          # Rust sources) and was removed to avoid implying the webui is disabled.

          meta = with pkgs.lib; {
            description = "Agent Harbor CLI (musl static build)";
            license = licenses.agpl3Only;
            platforms = [
              "x86_64-linux"
              "aarch64-linux"
            ];
          };
        };

      # The release-channel musl `ah` of the static tarball, built by
      # `just build-musl-ah` when AH_BUILD_CHANNEL=release
      # (scripts/build-channel-output.sh). The same derivation as the `ah` in
      # `ah-portable-release`; `withReleaseChannel` refuses a dirty tree.
      ah-musl-release = withReleaseChannel (releaseOutputName "ah-musl-release") ah-musl;

      # Build ah-rest-server binary from the workspace
      # This is the REST API server for agent-harbor with multi-tenant support
      ah-rest-server-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "ah-rest-server";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
          pkgs.onnxruntime
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.libseccomp
          pkgs.alsa-lib
        ];
        env = {
          ORT_LIB_LOCATION = "${pkgs.onnxruntime}/lib";
          ORT_PREFER_DYNAMIC_LINK = "1";
        };
        cargoBuildFlags = [
          "-p"
          "ah-rest-server"
          "--bin"
          "ah-rest-server"
        ];
        doCheck = false; # Skip tests for faster builds
        meta = with pkgs.lib; {
          description = "Agent Harbor REST API server with multi-tenant support";
          license = licenses.agpl3Only;
          mainProgram = "ah-rest-server";
          platforms = platforms.linux;
        };
      };

      # Dedicated one-shot hosted migrator and credential-file preflight. This
      # package is separate from the serving binary so a systemd unit can receive
      # the owner credential without adding it to the serving process boundary.
      #
      # The executable, its name, and its `run --phase` / `preflight` contract
      # are unchanged; only the crate that links it moved. `-p ah-migrate`
      # selected a product crate that had to name the commercial hosted
      # migration directly; `-p ah-migrate-hosted` selects the platform crate
      # that composes the product's generic `ah_migrate::run_migration` with the
      # commercial `HostedPlatformMigrator` implementation. `mainProgram`, the
      # `$out/bin/ah-migrate` path and the `pkgs.ah-migrate` attribute below are
      # all deliberately untouched, so every systemd unit, NixOS module and
      # packaging check keeps resolving the same thing.
      ah-migrate-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "ah-migrate";
        version = "0.1.0";
        src = ahMigrateWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ];
        cargoBuildFlags = [
          "-p"
          "ah-migrate-hosted"
          "--bin"
          "ah-migrate"
        ];
        doCheck = false;
        meta = with pkgs.lib; {
          description = "Agent Harbor one-shot hosted database migrator";
          license = licenses.agpl3Only;
          mainProgram = "ah-migrate";
          platforms = platforms.linux;
        };
      };

      ahpr-m01-legacy-signed-context-bridge = import ./legacy-signed-context-bridge.nix {
        inherit pkgs;
        legacyProductSource = inputs.ahpr-legacy-product;
        legacyPlatformSource = inputs.ahpr-legacy-platform;
        currentMigrator = ah-migrate-binary;
      };

      # Build the hosted commercial access-point binary from the platform crate
      # overlaid into the generated product workspace at
      # platform/crates/ah-platform-access-point. This is the production hosted
      # plane entry point; ah-rest-server remains the OSS/readiness harness.
      ah-platform-access-point-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "ah-platform-access-point";
        version = "0.0.1";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals isLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "-p"
          "ah-platform-access-point"
          "--bin"
          "ah-platform-access-point"
        ];
        doCheck = false;
        meta = with pkgs.lib; {
          description = "Agent Harbor hosted commercial access-point server";
          license = licenses.agpl3Only;
          mainProgram = "ah-platform-access-point";
          platforms = platforms.linux;
        };
      };

      # ==========================================================================
      # M14: Admin Dashboard Backend API
      # ==========================================================================
      # Builds the `ah-admin-api` binary from the platform crate that is
      # overlaid into the workspace at platform/crates/ah-admin-api (see
      # rustWorkspaceSource above) — the same seam `ah-billing` and
      # `ah-platform-access-point` use. The crate moved there in phase 3 of the
      # parent -> platform dependency inversion; the package attribute, the
      # binary name, `mainProgram` and the Docker image below are all unchanged,
      # so the NixOS module and every deployment check resolve the same thing.
      # This is the Admin Dashboard Backend API for managing tenants, quotas,
      # API keys, usage statistics, and audit logs in multi-tenant deployments.
      #
      # ── KNOWN BLOCKER, measured, not an oversight ────────────────────────────
      # The shared `workspaceCargoLock` vendors exactly the crates the PRODUCT
      # lock names, and `ah-admin-api` is the first overlaid platform crate that
      # needs registry dependencies the product lock no longer carries. When the
      # crate left `crates/`, `Cargo.lock` lost `utoipa`, `utoipa-gen`,
      # `utoipa-swagger-ui` and `zip` with it (measured: the parent lock's
      # removed-package set is exactly those four plus `ah-admin-api`), because
      # no remaining `crates/*` member uses them. They are in
      # `platform/Cargo.lock` instead. So this derivation cannot build offline
      # as written; `ah-platform-access-point` and `ah-migrate-hosted` share this
      # structure only because neither introduced a dependency the product lock
      # was missing.
      #
      # It is NOT fixed here because it cannot be verified here: `inputs.platform`
      # is `github:agent-harbor/platform?ref=dev` and this crate is on `agents`,
      # so every `nix build` of it fails before reaching the vendor directory.
      # The order is: land the submodule on `dev` -> bump `flake.lock` -> then
      # switch this derivation to vendor from the commercial lock
      # (`import ./workspace-cargo-lock.nix { lockFile = "${inputs.platform}/Cargo.lock"; … }`)
      # and build through the commercial manifest, and verify that the install
      # hook still finds the binary (cargo's target directory follows the
      # manifest, which is the part that needs a real run rather than a reading).
      # Hand-adding the four crates back to the product lock is NOT the fix: they
      # have no product-workspace consumer, so the next lock refresh drops them
      # again.
      # ==========================================================================
      ah-admin-api-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "ah-admin-api";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals isLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "-p"
          "ah-admin-api"
        ];
        doCheck = false; # Skip tests for faster builds
        meta = with pkgs.lib; {
          description = "Agent Harbor Admin Dashboard Backend API for tenant management";
          license = licenses.agpl3Only;
          mainProgram = "ah-admin-api";
          platforms = platforms.linux;
        };
      };

      # ==========================================================================
      # Platform billing service (Stripe integration)
      # ==========================================================================
      # Builds the `ah-billing` binary from the platform crate that is overlaid
      # into the workspace at platform/crates/ah-billing (see rustWorkspaceSource
      # above). This is the sibling service the access-point's billing client
      # forwards usage/checkout/meter events to. It reads BILLING_PORT (default
      # 4100), BILLING_DATABASE_URL, STRIPE_SECRET_KEY, STRIPE_API_URL, and
      # STRIPE_WEBHOOK_SECRET from the environment.
      # ==========================================================================
      ah-billing-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "ah-billing";
        version = "0.0.1";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals isLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "-p"
          "ah-billing"
          "--bin"
          "ah-billing"
        ];
        doCheck = false; # Skip tests for faster builds
        meta = with pkgs.lib; {
          description = "Agent Harbor billing service (Stripe integration) for hosted deployments";
          license = licenses.agpl3Only;
          mainProgram = "ah-billing";
          platforms = platforms.linux;
        };
      };

      # Durable-Execution-State-and-HA M5 system-test harness binary. Drives the
      # real M5 stores against a shared Postgres so the
      # `nixos_test_sharded_two_replicas_failover` VM test can assert two
      # replicas + shared Postgres behind a balancer with owner-kill failover.
      ah-m5-failover-check-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "ah-m5-failover-check";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
        ]
        ++ pkgs.lib.optionals isLinux [ pkgs.libseccomp ];
        cargoBuildFlags = [
          "-p"
          "ah-m5-failover-check"
        ];
        doCheck = false;
        meta = with pkgs.lib; {
          description = "Agent Harbor M5 two-replica failover system-test harness";
          license = licenses.agpl3Only;
          mainProgram = "ah-m5-failover-check";
          platforms = platforms.linux;
        };
      };

      # Durable-Execution-State-and-HA M8 fault-injection gate harness binary.
      # Drives the REAL durable-HA stores/operations-worker/reconciler against a
      # shared Postgres so the multi-node NixOS cell harness can inject
      # deterministic faults (kill -9, nftables partition, DB failover/PITR,
      # clock-step, connection-budget saturation, rolling mixed-schema upgrade)
      # and assert each M8 gate's real property end to end.
      ah-m8-faults-check-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "ah-m8-faults-check";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [
          # ah-cli pulls in rookie, whose build.rs shells out to git.
          pkgs.gitMinimal
          pkgs.pkg-config
        ];
        # The harness depends on the full `ah-cli` (real operations worker +
        # reconciler), which transitively pulls onnxruntime + alsa — so mirror
        # the `ah` binary's system deps.
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
          pkgs.onnxruntime
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.libseccomp
          pkgs.alsa-lib
        ];
        env = {
          ORT_LIB_LOCATION = "${pkgs.onnxruntime}/lib";
          ORT_PREFER_DYNAMIC_LINK = "1";
        };
        cargoBuildFlags = [
          "-p"
          "ah-m8-faults-check"
        ];
        doCheck = false;
        meta = with pkgs.lib; {
          description = "Agent Harbor M8 fault-injection gate harness";
          license = licenses.agpl3Only;
          mainProgram = "ah-m8-faults-check";
          platforms = platforms.linux;
        };
      };

      # Platform M0 minimal-hosted-cell multi-node harness binary. Drives the
      # REAL hosted-cell boot (forced-RLS Postgres + one API replica), the
      # executor gateway on the separate L4 (UDP/QUIC) exec ingress, a genuine
      # per-session microVM, and the Postgres failover smoke for the
      # ah-m0-hosted-cell-test NixOS VM test (minimal_hosted_cell_incus_harness).
      # It depends on the full `ah-cli` (real command-dispatch worker) and on
      # `ah-platform-api` (the hosted-cell boot path), so it mirrors the M8
      # harness's system deps (onnxruntime + alsa via ah-cli).
      ah-m0-hosted-cell-check-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "ah-m0-hosted-cell-check";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [
          # ah-cli pulls in rookie, whose build.rs shells out to git.
          pkgs.gitMinimal
          pkgs.pkg-config
        ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
          pkgs.onnxruntime
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.libseccomp
          pkgs.alsa-lib
        ];
        env = {
          ORT_LIB_LOCATION = "${pkgs.onnxruntime}/lib";
          ORT_PREFER_DYNAMIC_LINK = "1";
        };
        cargoBuildFlags = [
          "-p"
          "ah-m0-hosted-cell-check"
        ];
        doCheck = false;
        meta = with pkgs.lib; {
          description = "Agent Harbor M0 minimal hosted-cell multi-node harness";
          license = licenses.agpl3Only;
          mainProgram = "ah-m0-hosted-cell-check";
          platforms = platforms.linux;
        };
      };

      # Platform M16 local hosted-cell adversarial-pen-test harness binary. Drives
      # the REAL hosted-cell boot (forced-RLS Postgres), the red-team runner +
      # independent verifier over the attack-brief catalog (cross-tenant data
      # planes, privilege escalation, admin-plane reachability, billing
      # replay/reorder, machine-identity exfiltration, .dev→.com, RLS bypass), and
      # the release gate for the ah-m16-hosted-cell-test NixOS VM test
      # (nixos_test_hosted_cell_boots_in_hosted_mode). It depends on the full
      # `ah-cli` (per-session isolation decision) + `ah-platform-api` (the
      # hosted-cell boot path + admin plane) + `ah-billing` (the projection /
      # entitlement guards), so it mirrors the M0/M8 harness system deps
      # (onnxruntime + alsa via ah-cli).
      ah-m16-redteam-check-binary = workspaceRustPlatform.buildRustPackage rec {
        pname = "ah-m16-redteam-check";
        version = "0.1.0";
        src = rustWorkspaceSource;
        cargoLock = workspaceCargoLock;
        nativeBuildInputs = [
          # ah-cli pulls in rookie, whose build.rs shells out to git.
          pkgs.gitMinimal
          pkgs.pkg-config
        ];
        buildInputs = [
          pkgs.openssl
          pkgs.zlib
          pkgs.onnxruntime
        ]
        ++ pkgs.lib.optionals isLinux [
          pkgs.libseccomp
          pkgs.alsa-lib
        ];
        env = {
          ORT_LIB_LOCATION = "${pkgs.onnxruntime}/lib";
          ORT_PREFER_DYNAMIC_LINK = "1";
        };
        cargoBuildFlags = [
          "-p"
          "ah-m16-redteam-check"
        ];
        doCheck = false;
        meta = with pkgs.lib; {
          description = "Agent Harbor M16 hosted-cell adversarial penetration-test harness";
          license = licenses.agpl3Only;
          mainProgram = "ah-m16-redteam-check";
          platforms = platforms.linux;
        };
      };

      # Musl-based static ah-fs-snapshots-daemon binary
      # Fully static binary with no external dependencies.
      ah-fs-snapshots-daemon-musl =
        let
          staticPkgs = pkgs.pkgsStatic;
        in
        workspaceStaticRustPlatform.buildRustPackage rec {
          pname = "ah-fs-snapshots-daemon-musl";
          version = "0.1.0";
          src = rustWorkspaceSource;
          cargoLock = workspaceCargoLock;
          cargoBuildFlags = [
            "-p"
            "ah-fs-snapshots-daemon"
          ];
          doCheck = false;

          # Force static linking
          CARGO_BUILD_TARGET = muslRustTarget;
          CARGO_BUILD_RUSTFLAGS = "-C target-feature=+crt-static -C link-arg=-static";

          nativeBuildInputs = with staticPkgs; [
            pkg-config
          ];
          buildInputs = with staticPkgs; [
            libseccomp.dev
            libseccomp.lib
          ];

          PKG_CONFIG_ALL_STATIC = "1";
          LIBSECCOMP_STATIC = "1";

          meta = with pkgs.lib; {
            description = "Agent Harbor filesystem snapshots daemon (musl static build)";
            license = licenses.agpl3Only;
            platforms = [
              "x86_64-linux"
              "aarch64-linux"
            ];
          };
        };

      # Musl-based static ah-remote-session-daemon binary
      # Fully static binary with no external dependencies. This is the portable
      # daemon SCP-uploaded and exec'd on a non-Nix remote host by `ah ssh`
      # (SSH-Remote-Sessions.md). The default (glibc) build is dynamically linked
      # against the Nix store's ld-linux, which does not exist on a stock Ubuntu
      # remote, so this static variant is required for real remote sessions.
      ah-remote-session-daemon-musl =
        let
          staticPkgs = pkgs.pkgsStatic;
        in
        workspaceStaticRustPlatform.buildRustPackage rec {
          pname = "ah-remote-session-daemon-musl";
          version = "0.1.0";
          src = rustWorkspaceSource;
          cargoLock = workspaceCargoLock;
          cargoBuildFlags = [
            "-p"
            "ah-remote-session-daemon"
          ];
          doCheck = false;

          # Keep this mapping evaluation-time only. Reading rustcTarget from
          # pkgsStatic's platform can introduce a dynamic-derivation context,
          # making ordinary image evaluation require an unrelated experimental
          # Nix feature.
          CARGO_BUILD_TARGET = remoteSessionDaemonRustTarget;
          CARGO_BUILD_RUSTFLAGS = "-C target-feature=+crt-static -C link-arg=-static";

          nativeBuildInputs = with staticPkgs; [
            pkg-config
          ];
          buildInputs = with staticPkgs; [
            libseccomp.dev
            libseccomp.lib
          ];

          PKG_CONFIG_ALL_STATIC = "1";
          # ah-core reaches sandbox-core's default `seccomp` feature (through
          # ah-execution-profiles -> ah-project-materializer), so libseccomp-sys
          # emits `-lseccomp` and a static link needs libseccomp.a. The crate
          # reads only these two variables (libseccomp-sys 0.2 build.rs); the
          # buildInputs entry puts the same library on the cc-wrapper's path.
          LIBSECCOMP_LINK_TYPE = "static";
          LIBSECCOMP_LIB_PATH = "${staticPkgs.libseccomp.lib}/lib";

          meta = with pkgs.lib; {
            description = "Agent Harbor remote-session daemon (musl static build)";
            license = licenses.agpl3Only;
            platforms = [
              "x86_64-linux"
              "aarch64-linux"
            ];
          };
        };

      # Musl-based static llm-api-proxy binary
      # Fully static binary with no external dependencies.
      llm-api-proxy-musl =
        let
          staticPkgs = pkgs.pkgsStatic;
        in
        workspaceStaticRustPlatform.buildRustPackage rec {
          pname = "llm-api-proxy-musl";
          version = "0.1.0";
          src = rustWorkspaceSource;
          cargoLock = workspaceCargoLock;
          # The one binary its outputs ship; the crate's other binaries are
          # test and fixture tools.
          cargoBuildFlags = [
            "-p"
            "llm-api-proxy"
            "--bin"
            "llm-api-proxy"
          ];
          doCheck = false;

          # Force static linking
          CARGO_BUILD_TARGET = muslRustTarget;
          CARGO_BUILD_RUSTFLAGS = "-C target-feature=+crt-static -C link-arg=-static";

          nativeBuildInputs = with staticPkgs; [
            pkg-config
          ];
          buildInputs = with staticPkgs; [
            openssl.dev
            openssl.out
            libseccomp.dev
            libseccomp.lib
            # alsa-sys needs alsa.pc: llm-api-proxy reaches ah-voice (cpal)
            # through ah-server -> ah-rest-server since e5d11e52fab, as the
            # ah-musl derivation above does.
            alsa-lib.dev
            alsa-lib.out
          ];

          PKG_CONFIG_ALL_STATIC = "1";
          OPENSSL_STATIC = "1";
          OPENSSL_NO_VENDOR = "1";
          # ah-core reaches sandbox-core's default `seccomp` feature (through
          # ah-execution-profiles -> ah-project-materializer), so libseccomp-sys
          # emits `-lseccomp` and a static link needs libseccomp.a. The crate
          # reads only these two variables (libseccomp-sys 0.2 build.rs); the
          # buildInputs entry puts the same library on the cc-wrapper's path.
          LIBSECCOMP_LINK_TYPE = "static";
          LIBSECCOMP_LIB_PATH = "${staticPkgs.libseccomp.lib}/lib";

          meta = with pkgs.lib; {
            description = "LLM API proxy (musl static build)";
            license = licenses.agpl3Only;
            platforms = [
              "x86_64-linux"
              "aarch64-linux"
            ];
          };
        };

      # Docker image for the Admin API server.
      # Contains the ah-admin-api binary for tenant management, quotas, API keys,
      # usage statistics, and audit logs in multi-tenant deployments.
      #
      # It was deployed alongside the end-user agent-harbor image, which is
      # discontinued (specs/Packaging.md, "Discontinued: the Docker image"); it
      # can run on a separate host (doesn't require Kubernetes autoscaling).
      #
      # Build: nix build .#docker-image-admin-api
      # Load: docker load < result-docker-image-admin-api
      # Run: docker run -e DATABASE_URL=... -p 3001:3001 ghcr.io/agent-harbor/ah-admin-api
      docker-image-admin-api = pkgs.dockerTools.buildImage {
        name = "ghcr.io/agent-harbor/ah-admin-api";
        tag = "latest";

        extraCommands = ''
          mkdir -m 1777 -p tmp
          chmod 1777 tmp
        '';

        copyToRoot = pkgs.buildEnv {
          name = "admin-api-image-root";
          paths = [
            ah-admin-api-binary
            # Provide TLS/SSL certificate authority bundle for outbound HTTPS
            pkgs.cacert
          ];
          pathsToLink = [
            "/bin"
            "/etc"
          ];
        };

        config = {
          Cmd = [ "/bin/ah-admin-api" ];
          ExposedPorts = {
            "3001/tcp" = { };
          };
          Env = [
            "PATH=/bin"
            "SSL_CERT_FILE=/etc/ssl/certs/ca-bundle.crt"
            # Default bind address (can be overridden via CLI args or env vars)
            "BIND_ADDRESS=0.0.0.0"
            "PORT=3001"
          ];
        };
      };

      # `Agent Harbor.app` built from this flake (aarch64-darwin only), so a
      # host that pins the flake by revision gets the GUI from the same pin as
      # `ah`. See nix/macos-app.nix and specs/Packaging.md § "Nix-Built macOS
      # App". Lazily evaluated: only the aarch64-darwin outputs below force it.
      macosApp = import ./macos-app.nix {
        inherit
          pkgs
          lib
          inputs
          webuiCsr
          agentHarborVersion
          ah-binary
          ah-binary-unwrapped
          ah-command-trace-shim-binary
          sandbox-tools-portable
          oq
          ;
      };
      # The release-channel app (specs/Local-State-Channels.md § Rollout
      # order), the one a fleet pins beside `ah-release`. Its same-build CLI is
      # `ah-release` of this system, the very derivation a fleet installs as its
      # home CLI. Its bundled CLI (`cliBinaries`) is `ah-binary-unwrapped` with
      # the same `withReleaseChannel` that makes `ah-release` from `ah-binary`:
      # one source, one cargo profile, AH_BUILD_CHANNEL=release and no checkout
      # revision, so both report `channel release` with no checkout id. It
      # cannot be the `ah-release` derivation itself: that one is wrapped and
      # compiles in a /nix/store sandbox-tools default, and the bundle needs a
      # relocatable CLI (nix/macos-app.nix). tests/nix-package-channel-test
      # checks this at evaluation.
      macosAppRelease = import ./macos-app.nix {
        inherit
          pkgs
          lib
          inputs
          webuiCsr
          agentHarborVersion
          ah-command-trace-shim-binary
          sandbox-tools-portable
          oq
          ;
        ah-binary = ah-release;
        ah-binary-unwrapped = withReleaseChannel "${releaseOutputName "agent-harbor-macos-app-release"} (its bundled CLI)" ah-binary-unwrapped;
        variant = {
          nameSuffix = "-release";
          descriptionSuffix = " (release channel)";
          extraAttrs = releaseChannelEnv (releaseOutputName "agent-harbor-macos-app-release");
        };
      };
      isAarch64Darwin = pkgs.stdenv.hostPlatform.system == "aarch64-darwin";

    in
    {
      # Expose ah-followerd via legacyPackages so it can be consumed by other modules
      # (e.g., ubuntu-vms.nix) without causing infinite recursion through config.packages
      legacyPackages = {
        ah-followerd = ah-followerd-binary;
        # SC28: surface `ah-binary` for the devcontainer-nixos-base image
        # in `nix/sc28-devcontainer-images.nix`. Same anti-recursion
        # rationale as `ah-followerd` above.
        ah-binary = ah-binary;
        # SC31: surface the in-VM AgentHarborFS daemon for the same image so
        # the entrypoint shim can `command -v agentharborfs-daemon` and fork
        # it into the background at container start.
        agentharborfs-daemon-binary = agentharborfs-daemon-binary;
        agentharborfs-interpose-shim-binary = agentharborfs-interpose-shim-binary;
        agentharborfs-interpose-shim-portable = agentharborfs-interpose-shim-portable;
        agentharborfs-daemon-portable = agentharborfs-daemon-portable;
        # The WebUI dependency fingerprint and its pins, evaluated without the
        # assertion in nix/webui-csr.nix (see `dependencyPins` there).
        webuiDependencyPins = webuiCsr.dependencyPins;
      };

      checks = {
        ai-coding-agents-binaries = pkgs.runCommand "ai-coding-agents-binaries-check" { } ''
          for bin in codex codex-acp claude-code-acp; do
            test -x "${ai-coding-agents}/bin/$bin"
          done
          touch "$out"
        '';

        # Every packaged `claude-agent-acp` adapter runs the repository's
        # pinned Claude Code (`claude-code-default` in nix/agent-versions.nix),
        # not whichever `claude-code` nixpkgs happens to ship. An adapter that
        # wraps another Claude Code runs a version nobody measured, and one
        # below the current models' floor fails every session on them
        # (issues/2026-11-02-the-pinned-claude-code-is-below-current-models-floor-and-the-release-acp-adapters-wrap-older-ones.org).
        #
        # The adapters checked are the ones each consumer installs:
        #   - the `aiCodingAgents` entries that carry an adapter (the dev
        #     shell, `ah-agents` and the SC28 devcontainer images take that
        #     list as is);
        #   - `ai-coding-agents`, and the `ai-tools` component of
        #     `agent-harbor` and `agent-harbor-release` (read from passthru, so
        #     the check builds the AI tools only, not the Rust workspace).
        # `claude-code-acp-portable` is out of scope: it runs on a
        # distribution's own Node.js outside the Nix store and wraps no
        # `claude` at all.
        #
        # The adapter is a chain of makeWrapper scripts ending in the Node
        # entry point; the check follows it the way the shell would: an
        # unconditional `export VAR='x'` (`--set`) replaces the value, a
        # `${VAR-'x'}` default (`--set-default`, what nixpkgs' own wrapper
        # writes) applies only while it is unset. Any other mention of the
        # variable in a wrapper layer fails the check rather than being
        # guessed at.
        claude-agent-acp-pinned-claude-code =
          let
            expected = "${config.legacyPackages.claude-code-default-package}/bin/claude";
            # Only entries that can carry an adapter, so the check does not
            # realise every agent in the list (windsurf, crush, ...). The
            # adapter's derivations are named after it (`claude-agent-acp-*`,
            # `claude-code-acp-bin-alias`).
            devShellAdapters = lib.filter (
              p: lib.hasInfix "acp" (p.name or "")
            ) config.legacyPackages.aiCodingAgents;
            adapterRoots = [
              {
                label = "ai-coding-agents";
                path = ai-coding-agents;
                required = true;
              }
              {
                label = "agent-harbor ai-tools";
                path = agent-harbor.passthru.components.ai-tools;
                required = true;
              }
              {
                label = "agent-harbor-release ai-tools";
                path = agent-harbor-release.passthru.components.ai-tools;
                required = true;
              }
            ]
            # codex-acp matches the filter too and carries no Claude adapter.
            ++ map (p: {
              label = "aiCodingAgents ${p.name}";
              path = p;
              required = false;
            }) devShellAdapters;
          in
          pkgs.runCommand "claude-agent-acp-pinned-claude-code-check" { } ''
            set -euo pipefail
            expected='${expected}'
            failures=0
            checked=0

            # Prints the CLAUDE_CODE_EXECUTABLE the adapter at $1 ends up
            # with, or `<unset>`; returns 1 on a wrapper layer it cannot read.
            effective_claude_code_executable() {
              local layer value="" set=0 next line
              local q="'"
              local re_set="^export CLAUDE_CODE_EXECUTABLE=$q([^$q]*)$q\$"
              local re_default="^export CLAUDE_CODE_EXECUTABLE=[$][{]CLAUDE_CODE_EXECUTABLE-$q([^$q]*)$q[}]\$"
              layer="$(readlink -f "$1")"
              while [ -f "$layer" ] && head -n1 "$layer" | grep -q '^#!.*/bash'; do
                while IFS= read -r line; do
                  if [[ $line =~ $re_set ]]; then
                    value="''${BASH_REMATCH[1]}"
                    set=1
                  elif [[ $line =~ $re_default ]]; then
                    if [ "$set" = 0 ]; then
                      value="''${BASH_REMATCH[1]}"
                      set=1
                    fi
                  elif [[ $line == *CLAUDE_CODE_EXECUTABLE* ]]; then
                    echo "unrecognised CLAUDE_CODE_EXECUTABLE line in $layer: $line" >&2
                    return 1
                  fi
                done < "$layer"
                next="$(sed -n 's|^exec .*"\(/nix/store/[^"]*\)".*|\1|p' "$layer" | tail -n1)"
                [ -n "$next" ] || break
                layer="$(readlink -f "$next")"
              done
              if [ "$set" = 1 ]; then printf '%s\n' "$value"; else echo '<unset>'; fi
            }

            # $3 = 1 when the root must carry an adapter.
            check_root() {
              local label="$1" root="$2" required="$3" prog actual found=0
              for prog in claude-agent-acp claude-code-acp; do
                [ -e "$root/bin/$prog" ] || continue
                found=1
                checked=$((checked + 1))
                if ! actual="$(effective_claude_code_executable "$root/bin/$prog")"; then
                  failures=$((failures + 1))
                  continue
                fi
                if [ "$actual" != "$expected" ]; then
                  echo "FAIL $label: bin/$prog runs CLAUDE_CODE_EXECUTABLE=$actual" >&2
                  failures=$((failures + 1))
                else
                  echo "ok   $label: bin/$prog"
                fi
              done
              if [ "$found" = 0 ] && [ "$required" = 1 ]; then
                echo "FAIL $label: $root carries neither claude-agent-acp nor claude-code-acp" >&2
                failures=$((failures + 1))
              fi
            }

            ${lib.concatMapStringsSep "\n" (
              r: "check_root ${lib.escapeShellArg r.label} ${r.path} ${if r.required then "1" else "0"}"
            ) adapterRoots}

            if [ "$failures" != 0 ]; then
              echo "$failures of $checked packaged claude-agent-acp adapters do not run the pinned claude-code-default ($expected)" >&2
              exit 1
            fi
            echo "$checked adapters run $expected" > "$out"
          '';

        # Keep the hermetic production WebUI path in the check matrix. This
        # catches stale fixed-output Yarn caches whenever workspace
        # dependencies change, before a downstream NixOS closure build does.
        webui-csr-offline = webuiCsr.webui-csr;
      }
      // lib.optionalAttrs isLinux {
        # Both runtimes and the toolset: static PIEs of the right machine with
        # no interpreter, NEEDED or RUNPATH, the magic bytes, the four
        # zero-filled sections, the fork's commit as the version (run for the
        # host's architecture), and the manifest's hashes
        # (scripts/appimage-toolset.py verify-toolset).
        appimage-toolset =
          pkgs.runCommand "appimage-toolset-check" { nativeBuildInputs = [ pkgs.python3 ]; }
            ''
              python3 -I ${../scripts/appimage-toolset.py} verify-toolset --run-version ${appimageRuntime.toolset}
              touch "$out"
            '';

        # Compile the production custody crate against musl's ancillary-header
        # field widths and execute the real recvmsg/SCM_RIGHTS kernel tests.
        # The rest of the crate's integration suite runs natively via just;
        # its external keyring/Nix-store fixtures do not belong in this sandbox.
        key-custody-musl = workspaceStaticRustPlatform.buildRustPackage {
          pname = "ah-key-custody-musl-check";
          version = agentHarborVersion;
          src = rustWorkspaceSource;
          cargoLock = workspaceCargoLock;
          cargoBuildFlags = [
            "--package"
            "ah-key-custody"
          ];
          cargoTestFlags = [
            "--package"
            "ah-key-custody"
            "--test"
            "ancillary_messages"
          ];
          doCheck = true;
        };

        # Use the production daemon crate, not a copy of its socket-opening
        # code: Rust's musl OpenOptions masks O_PATH differently from glibc.
        # Only the lifecycle tests run, covering cleanup and the actual daemon
        # bind_paths entry point in this focused cross-libc gate.
        server-socket-cleanup-musl = workspaceStaticRustPlatform.buildRustPackage {
          pname = "ah-server-socket-cleanup-musl-check";
          version = agentHarborVersion;
          src = rustWorkspaceSource;
          cargoLock = workspaceCargoLock;
          cargoBuildFlags = [
            "--package"
            "ah-server"
          ];
          cargoTestFlags = [
            "--package"
            "ah-server"
            "--lib"
            "lifecycle::tests::"
          ];
          nativeBuildInputs = [ pkgs.pkgsStatic.pkg-config ];
          buildInputs = with pkgs.pkgsStatic; [
            libseccomp.dev
            libseccomp.lib
            openssl.dev
            openssl.out
            alsa-lib.dev
            alsa-lib.out
          ];
          PKG_CONFIG_ALL_STATIC = "1";
          OPENSSL_STATIC = "1";
          LIBSECCOMP_STATIC = "1";
          OPENSSL_NO_VENDOR = "1";
          doCheck = true;
        };

        # The sandbox crates for the static musl target the release builds
        # (`ah-musl-static`, `ah-portable-release`): sandbox-fs,
        # sandbox-cgroups, sandbox-core with every default feature, and
        # sbx-helper, the binary over sandbox-core. They call the kernel
        # through `libc` (mount_setattr, openat2, statx, cgroup files),
        # where glibc and musl differ in what the libc crate defines: a call
        # that compiles against glibc can fail to compile for musl, which
        # only the release build used to find. The unit tests of sandbox-fs
        # and sandbox-cgroups then run against musl too. Gated before a push
        # by the `sandbox-crates-musl` hook (scripts/hooks/check-sandbox-musl.sh).
        sandbox-crates-musl = workspaceStaticRustPlatform.buildRustPackage {
          pname = "ah-sandbox-crates-musl-check";
          version = agentHarborVersion;
          # Without the WebUI bundle: none of these crates embeds it, and
          # with it every WebUI landing rebuilt the check behind a hermetic
          # Yarn and Vite build (specs/Agents-Branch-Gates.md AGG-AREQ1;
          # scripts/hooks/test_sandbox_musl_trigger.py SandboxMuslSourceTest).
          src = rustWorkspaceSourceWithoutWebui;
          cargoLock = workspaceCargoLock;
          cargoBuildFlags = [
            "--package"
            "sandbox-fs"
            "--package"
            "sandbox-cgroups"
            "--package"
            "sandbox-core"
            "--package"
            "sbx-helper"
          ];
          cargoTestFlags = [
            "--package"
            "sandbox-fs"
            "--package"
            "sandbox-cgroups"
            "--lib"
          ];
          # Built and linked exactly as `ah-musl` is: for the release's musl
          # target, fully static.
          CARGO_BUILD_TARGET = muslRustTarget;
          CARGO_BUILD_RUSTFLAGS = "-C target-feature=+crt-static -C link-arg=-static";
          nativeBuildInputs = [ pkgs.pkgsStatic.pkg-config ];
          buildInputs = with pkgs.pkgsStatic; [
            libseccomp.dev
            libseccomp.lib
            openssl.dev
            openssl.out
          ];
          PKG_CONFIG_ALL_STATIC = "1";
          OPENSSL_STATIC = "1";
          # Link libseccomp as a static library, after the objects that
          # use it; as a plain `-lseccomp` it lands after `-lc` and its libc
          # references (fdopen, fclose) stay unresolved.
          LIBSECCOMP_LINK_TYPE = "static";
          LIBSECCOMP_LIB_PATH = "${pkgs.pkgsStatic.libseccomp.lib}/lib";
          LIBSECCOMP_STATIC = "1";
          OPENSSL_NO_VENDOR = "1";
          doCheck = true;
          # A check: nothing to install beyond proof that it built and passed.
          installPhase = ''
            runHook preInstall
            mkdir -p "$out"
            touch "$out/passed"
            runHook postInstall
          '';
        };

        agent-harbor-ah-lib-runtime =
          pkgs.runCommand "agent-harbor-ah-lib-runtime-check"
            {
              nativeBuildInputs = [ pkgs.gitMinimal ];
            }
            ''
              set -eu

              test_root="$(mktemp -d "$TMPDIR/agent-harbor-ah-lib-runtime.XXXXXX")"
              runtime_root="$test_root/runtime"
              explicit_root="$test_root/explicit-ah-lib"
              overlay_root="$test_root/overlay"
              repo_root="$test_root/repo"
              state_root="$test_root/state"
              default_log="$test_root/default-package.log"
              runtime_log="$test_root/runtime-overlay.log"
              activated_log="$test_root/activated-runtime.log"
              explicit_cli_log="$test_root/explicit-cli-base.log"
              explicit_config_log="$test_root/explicit-config-base.log"
              corrupt_log="$test_root/corrupt-ah-lib-dir.log"
              corrupt_root="$test_root/missing-ah-lib"
              config_file="$test_root/explicit-ah-lib.toml"

              fail_with_log() {
                failed_log="$1"
                size="$(wc -c < "$failed_log" 2>/dev/null || printf 0)"
                printf 'agent-harbor ah-lib runtime check failed; full log: %s (%s bytes)\n' "$failed_log" "$size" >&2
                exit 1
              }

              mkdir -p \
                "$runtime_root/share/agent-harbor" \
                "$overlay_root/review-agents/fragments" \
                "$repo_root" \
                "$state_root/home" \
                "$state_root/config" \
                "$state_root/state"
              cp -r ${../ah-lib} "$runtime_root/share/agent-harbor/ah-lib"
              cp -r ${../ah-lib} "$explicit_root"
              chmod -R u+w "$runtime_root" "$explicit_root"
              printf '\nPACKAGED_RUNTIME_HARNESS_SENTINEL\n' >> \
                "$runtime_root/share/agent-harbor/ah-lib/review-agents/Shared-Review-Harness.md"
              printf '\nEXPLICIT_BASE_HARNESS_SENTINEL\n' >> \
                "$explicit_root/review-agents/Shared-Review-Harness.md"
              printf 'PROJECT_OVERLAY_SENTINEL\n' > \
                "$overlay_root/review-agents/fragments/Project-Instructions.md"
              printf '[ah-lib]\npath = "%s"\n' "$explicit_root" > "$config_file"
              printf 'tracked review fixture\n' > "$repo_root/README.md"
              git -C "$repo_root" init -q
              git -C "$repo_root" add README.md

              # Reproduce the production invocation through the actual package
              # wrapper before exercising activation-root and override cases.
              unset AH_LIB_DIR AH_LIB_DIR_PACKAGE_DEFAULT AH_RUNTIME_ROOT
              if ! (
                cd "$repo_root"
                HOME="$state_root/home" \
                XDG_CONFIG_HOME="$state_root/config" \
                XDG_STATE_HOME="$state_root/state" \
                  ${agent-harbor}/bin/ah \
                    --ah-lib-overlay "$overlay_root" \
                    review codebase --security --dry-run --print-prompts \
                    --output-dir "$test_root/default-output"
              ) >"$default_log" 2>&1; then
                fail_with_log "$default_log"
              fi
              grep -Fq 'Defensive security work only' "$default_log" || fail_with_log "$default_log"
              grep -Fq PROJECT_OVERLAY_SENTINEL "$default_log" || fail_with_log "$default_log"

              if ! (
                cd "$repo_root"
                HOME="$state_root/home" \
                XDG_CONFIG_HOME="$state_root/config" \
                XDG_STATE_HOME="$state_root/state" \
                AH_RUNTIME_ROOT="$runtime_root" \
                  ${agent-harbor}/bin/ah \
                    --ah-lib-overlay "$overlay_root" \
                    review codebase --security --dry-run --print-prompts \
                    --output-dir "$test_root/runtime-output"
              ) >"$runtime_log" 2>&1; then
                fail_with_log "$runtime_log"
              fi
              grep -Fq PACKAGED_RUNTIME_HARNESS_SENTINEL "$runtime_log" || fail_with_log "$runtime_log"
              grep -Fq PROJECT_OVERLAY_SENTINEL "$runtime_log" || fail_with_log "$runtime_log"

              # A successor wrapper inherits the previous wrapper's defaulted
              # AH_LIB_DIR. It must move that generated default with the newly
              # selected runtime instead of pinning prompts to the old package.
              if ! (
                cd "$repo_root"
                HOME="$state_root/home" \
                XDG_CONFIG_HOME="$state_root/config" \
                XDG_STATE_HOME="$state_root/state" \
                AH_RUNTIME_ROOT="$runtime_root" \
                AH_LIB_DIR="${agent-harbor}/share/agent-harbor/ah-lib" \
                AH_LIB_DIR_PACKAGE_DEFAULT="${agent-harbor}/share/agent-harbor/ah-lib" \
                  ${agent-harbor}/bin/ah \
                    --ah-lib-overlay "$overlay_root" \
                    review codebase --security --dry-run --print-prompts \
                    --output-dir "$test_root/activated-output"
              ) >"$activated_log" 2>&1; then
                fail_with_log "$activated_log"
              fi
              grep -Fq PACKAGED_RUNTIME_HARNESS_SENTINEL "$activated_log" || \
                fail_with_log "$activated_log"
              grep -Fq PROJECT_OVERLAY_SENTINEL "$activated_log" || fail_with_log "$activated_log"

              if ! (
                cd "$repo_root"
                HOME="$state_root/home" \
                XDG_CONFIG_HOME="$state_root/config" \
                XDG_STATE_HOME="$state_root/state" \
                AH_RUNTIME_ROOT="$runtime_root" \
                  ${agent-harbor}/bin/ah \
                    --ah-lib "$explicit_root" \
                    --ah-lib-overlay "$overlay_root" \
                    review codebase --security --dry-run --print-prompts \
                    --output-dir "$test_root/explicit-output"
              ) >"$explicit_cli_log" 2>&1; then
                fail_with_log "$explicit_cli_log"
              fi
              grep -Fq EXPLICIT_BASE_HARNESS_SENTINEL "$explicit_cli_log" || \
                fail_with_log "$explicit_cli_log"
              grep -Fq PROJECT_OVERLAY_SENTINEL "$explicit_cli_log" || \
                fail_with_log "$explicit_cli_log"
              if grep -Fq PACKAGED_RUNTIME_HARNESS_SENTINEL "$explicit_cli_log"; then
                fail_with_log "$explicit_cli_log"
              fi

              if ! (
                cd "$repo_root"
                HOME="$state_root/home" \
                XDG_CONFIG_HOME="$state_root/config" \
                XDG_STATE_HOME="$state_root/state" \
                AH_RUNTIME_ROOT="$runtime_root" \
                  ${agent-harbor}/bin/ah \
                    --config "$config_file" \
                    --ah-lib-overlay "$overlay_root" \
                    review codebase --security --dry-run --print-prompts \
                    --output-dir "$test_root/explicit-config-output"
              ) >"$explicit_config_log" 2>&1; then
                fail_with_log "$explicit_config_log"
              fi
              grep -Fq EXPLICIT_BASE_HARNESS_SENTINEL "$explicit_config_log" || \
                fail_with_log "$explicit_config_log"
              grep -Fq PROJECT_OVERLAY_SENTINEL "$explicit_config_log" || \
                fail_with_log "$explicit_config_log"
              if grep -Fq PACKAGED_RUNTIME_HARNESS_SENTINEL "$explicit_config_log"; then
                fail_with_log "$explicit_config_log"
              fi

              # An explicit launcher/operator contract must fail closed when
              # its package payload is corrupt; embedded assets must not mask
              # the bad path.
              if (
                cd "$repo_root"
                HOME="$state_root/home" \
                XDG_CONFIG_HOME="$state_root/config" \
                XDG_STATE_HOME="$state_root/state" \
                AH_LIB_DIR="$corrupt_root" \
                AH_RUNTIME_ROOT="$runtime_root" \
                  ${agent-harbor}/bin/ah \
                    --ah-lib-overlay "$overlay_root" \
                    review codebase --security --dry-run --print-prompts \
                    --output-dir "$test_root/corrupt-output"
              ) >"$corrupt_log" 2>&1; then
                fail_with_log "$corrupt_log"
              fi
              grep -Fq 'asset not found: review-agents/Shared-Review-Harness.md' "$corrupt_log" || \
                fail_with_log "$corrupt_log"
              grep -Fq "$corrupt_root" "$corrupt_log" || fail_with_log "$corrupt_log"
              if grep -Fq PACKAGED_RUNTIME_HARNESS_SENTINEL "$corrupt_log" || \
                 grep -Fq EXPLICIT_BASE_HARNESS_SENTINEL "$corrupt_log"; then
                fail_with_log "$corrupt_log"
              fi

              mkdir -p "$out/test-logs"
              cp "$default_log" "$out/test-logs/default-package.log"
              cp "$runtime_log" "$out/test-logs/runtime-overlay.log"
              cp "$activated_log" "$out/test-logs/activated-runtime.log"
              cp "$explicit_cli_log" "$out/test-logs/explicit-cli-base.log"
              cp "$explicit_config_log" "$out/test-logs/explicit-config-base.log"
              cp "$corrupt_log" "$out/test-logs/corrupt-ah-lib-dir.log"
              printf 'agent-harbor packaged ah-lib runtime check passed\n'
            '';
        ah-platform-access-point-package = pkgs.runCommand "ah-platform-access-point-package-check" { } ''
          test -x "${ah-platform-access-point-binary}/bin/ah-platform-access-point"
          touch "$out"
        '';
        ah-migrate-package = pkgs.runCommand "ah-migrate-package-check" { } ''
          test -x "${ah-migrate-binary}/bin/ah-migrate"
          touch "$out"
        '';
        ahpr-m01-legacy-signed-context-bridge = ahpr-m01-legacy-signed-context-bridge.check;

        # The macOS app cannot be built on Linux, but its two Linux-testable
        # halves are checked here: the bundle assembly and dylib-closure
        # scripts (unit tests against synthetic bundles and stub Mach-O
        # tools), and evaluation of the aarch64-darwin derivation, which
        # catches a stale Electron hash or electron-builder.yml drift.
        macos-app-scripts =
          pkgs.runCommand "macos-app-scripts-check"
            {
              nativeBuildInputs = [
                pkgs.python3
                pkgs.bash
                # Cross-checks the same-build CLI cdhash parser against an
                # independent code-signing implementation.
                pkgs.rcodesign
              ];
              AH_REQUIRE_RCODESIGN = "1";
            }
            ''
              mkdir -p scripts/lib
              cp ${../scripts/assemble-macos-app.py} scripts/assemble-macos-app.py
              cp ${../scripts/bundle-macos-dylib-closure.sh} scripts/bundle-macos-dylib-closure.sh
              cp ${../scripts/lib/macos-binary-utils.sh} scripts/lib/macos-binary-utils.sh
              cp ${../scripts/test_assemble_macos_app.py} scripts/test_assemble_macos_app.py
              export TMPDIR="$PWD/tmp"
              mkdir -p "$TMPDIR"
              python3 -I -m unittest discover -s scripts -p test_assemble_macos_app.py
              touch "$out"
            '';
        #
        # The eval check also asserts, without building anything, that the
        # darwin `ah` and the app's CLI payload link with an LC_RPATH to the
        # ONNX Runtime the `ort` crate links against (ORT_LIB_LOCATION). Without
        # it `@rpath/libonnxruntime.<ver>.dylib` is unresolvable: the standalone
        # `ah` aborts at load and the bundle's dylib-closure step fails.
        #
        # It also asserts that the app records the standalone `ah` of the same
        # revision as its same-build CLI (the exact `.ah-wrapped` store path of
        # `packages.aarch64-darwin.ah`, passed to assemble-macos-app.py), and
        # that the app and both CLI derivations carry the one release version.
        macos-app-darwin-eval =
          let
            darwinPackages = inputs.self.packages.aarch64-darwin;
            darwinApp = darwinPackages.agent-harbor-macos-app;
            # builtins.match (under lib.hasInfix) rejects strings that carry
            # store-path context; only the text is compared with it.
            text = builtins.unsafeDiscardStringContext;
            expectedSameBuildCli = "${text darwinPackages.ah.outPath}/bin/.ah-wrapped";
            recordsSameBuildCli =
              text darwinApp.sameBuildCliExecutable == expectedSameBuildCli
              && lib.hasInfix "--same-build-cli ${expectedSameBuildCli} " (text darwinApp.drvAttrs.buildPhase)
              # The app build depends on that very derivation, so the cdhash
              # is computed from the file that is installed.
              && builtins.hasContext darwinApp.sameBuildCliExecutable
              && builtins.hasAttr (text darwinPackages.ah.drvPath) (
                builtins.getContext darwinApp.sameBuildCliExecutable
              );
            versions = map (drv: drv.version) [
              darwinApp
              darwinPackages.ah
              darwinApp.cliBinaries
              inputs.self.packages.${pkgs.stdenv.hostPlatform.system}.ah
            ];
            onnxruntimeRpathMissing =
              builtins.filter
                (
                  drv:
                  let
                    attrs = drv.drvAttrs;
                  in
                  # A `RUSTFLAGS` would make cargo ignore the target flags.
                  attrs ? RUSTFLAGS
                  || !(lib.hasInfix "link-arg=-Wl,-rpath,${
                    text (attrs.ORT_LIB_LOCATION or "<no ORT_LIB_LOCATION>")
                  }" (text (attrs."CARGO_TARGET_${drv.stdenv.hostPlatform.rust.cargoEnvVarTarget}_RUSTFLAGS" or "")))
                )
                [
                  darwinPackages.ah
                  darwinApp.cliBinaries
                ];
            # The app ships `oq` beside `ah` in Contents/Resources/cli, built
            # from the org-query pin of Cargo.lock (`packages.aarch64-darwin.oq`,
            # the dev shell's `oq`); `ah` names it in AH_OQ_BIN at start. The
            # release app is the same nix/macos-app.nix given the same `oq`;
            # it is not evaluated here because the release channel refuses a
            # dirty tree.
            appsWithoutBundledOq = builtins.filter (
              app:
              !(lib.hasInfix "${text darwinPackages.oq.outPath}/bin/oq cli/oq" (
                text app.cliPortable.buildCommand
              ))
            ) [ darwinApp ];
            oqPinned = darwinPackages.oq.orgQuerySource == oqLockEntry.source;
          in
          assert lib.assertMsg recordsSameBuildCli
            "the aarch64-darwin app does not record ${expectedSameBuildCli} (packages.aarch64-darwin.ah of this revision) as its same-build CLI (--same-build-cli in nix/macos-app.nix)";
          assert lib.assertMsg (lib.unique versions == [ agentHarborVersion ])
            "the macOS app and the CLI derivations must all carry the workspace version ${agentHarborVersion}; found ${builtins.concatStringsSep ", " versions}";
          assert lib.assertMsg (onnxruntimeRpathMissing == [ ])
            "aarch64-darwin ${
              lib.concatMapStringsSep ", " (drv: drv.name) onnxruntimeRpathMissing
            } link ONNX Runtime without an LC_RPATH to ORT_LIB_LOCATION, or set a RUSTFLAGS that cargo would use instead (see onnxruntimeDarwinRpathEnv in nix/packages.nix)";
          assert lib.assertMsg (appsWithoutBundledOq == [ ])
            "aarch64-darwin ${
              lib.concatMapStringsSep ", " (app: app.name) appsWithoutBundledOq
            } do not install packages.aarch64-darwin.oq as cli/oq (nix/macos-app.nix cliPortable)";
          assert lib.assertMsg oqPinned
            "packages.aarch64-darwin.oq is not built from the org-query revision Cargo.lock pins";
          pkgs.writeText "agent-harbor-macos-app-darwin-drv-path" (
            builtins.unsafeDiscardStringContext (
              lib.concatMapStringsSep "\n" (drv: drv.drvPath) [
                darwinApp
                darwinPackages.ah
              ]
            )
          );
      };

      packages = {
        # Hermetic in-Nix WebUI CSR build (see nix/webui-csr.nix). Exposed for
        # building/caching independently; overlaid into the rust source so
        # `nix build .#ah` embeds the WebUI without an out-of-band CSR build.
        webui-csr = webuiCsr.webui-csr;
        webui-csr-deps = webuiCsr.webui-csr-deps;

        # Cross-platform binaries (available on Linux and macOS)
        # `ah` (and `default`) is a dev-channel build; `ah-release` is the
        # release-channel build fleets pin (DBISO-M1). Likewise
        # `agent-harbor-release` (Linux) and `agent-harbor-macos-app-release`
        # (aarch64-darwin) below.
        ah = ah-binary;
        inherit ah-release;
        # FES-M1: the mock REST server, for front-end repositories' tests.
        inherit ah-mock-server;
        # The inference node (specs/Inference-Node.md); its images are Linux-only, below.
        inherit (inferenceNode) ah-inference-node;
        ah-fs-snapshot-daemon = ah-fs-snapshot-daemon-binary;
        # SC31: in-VM AgentHarborFS control-plane daemon, baked into Layer-2
        # base images alongside `ah` so an in-VM agent process can be
        # launched under a CoW AgentHarborFS branch with snapshot triggering.
        agentharborfs-daemon = agentharborfs-daemon-binary;
        agentharborfs-interpose-shim = agentharborfs-interpose-shim-binary;
        ah-followerd = ah-followerd-binary;

        # Supporting packages (cross-platform)
        sandbox-tools = sandbox-tools;
        # #692: `nix build .#cargo-target-prune`; what a host timer runs.
        inherit cargo-target-prune;
        pjdfstest = pjdfstest;
        # The `oq` Org query/validation CLI at the revision Cargo.lock pins for
        # `org-query`; on the dev shell's PATH for the TypeScript oq consumers.
        inherit oq;
        sosumi-docs-downloader = inputs'.sosumi-docs-downloader.packages.sosumi-docs-downloader;
        doc2dash = doc2dash;
        # M16: AI coding agents package for bundling (codex, codex-acp, claude-code-acp)
        # Cross-platform: all inputs provide both Linux and macOS builds.
        ai-coding-agents = ai-coding-agents;
        # AI coding agents link farm for standalone installation via `nix profile add`.
        # Bundles all agents from legacyPackages.aiCodingAgents into a single installable
        # unit so that `nix profile add .#ah-agents` puts every agent binary on PATH.
        ah-agents = pkgs.symlinkJoin {
          name = "ah-agents";
          paths = config.legacyPackages.aiCodingAgents;
          meta = with pkgs.lib; {
            description = "AI coding agents bundle for Agent Harbor (link farm)";
            license = licenses.mit;
          };
        };
        default = ah-binary;
      }
      # M13: Linux-only split packages for modular installation
      # M2: agent-harbor-cli is no longer exposed; use agent-harbor (unified) instead.
      # Dependency chain: agent-harbor -> agent-harbor-fs -> fuse3
      # M20: agent-harbor-ai-tools is a separate package for AI coding agents
      # On macOS, Agent Harbor uses FSKit in the app bundle instead of FUSE packages.
      // lib.optionalAttrs isLinux {
        # The inference node's cpu image (IN3; specs/Inference-Node.md).
        inherit (inferenceNode)
          inference-node-image-cpu
          inference-node-image-llm
          inference-node-image-llm-closure-check
          ;
        inherit (inferenceNode)
          speaches-env
          ah-speaches
          kokoro-env
          ah-kokoro-fastapi
          talker-env
          ah-voice-talker
          inference-node-image-voice
          voice-engines-check
          voice-closure-check
          vllm-env
          ah-vllm
          sglang-env
          ah-sglang
          driver-nvml-check
          llm-engines-check
          sglang-jit-check
          ;
        # `nix build .#appimage-runtime-x86_64.unpatched` is the runtime
        # teardown test's negative control.
        appimage-runtime-x86_64 = appimageRuntime.runtimes.x86_64;
        appimage-runtime-aarch64 = appimageRuntime.runtimes.aarch64;
        appimage-toolset = appimageRuntime.toolset;
        # `.readBackCandidate` (never shipped, not built by any workflow) is
        # ah-background with GNOME Shell put on the notification read-back
        # allowlist, which ships empty (finding 138): the opt-in nixosTest
        # ah-voice-read-back-desktop-test checks that candidate's action path
        # with it, and only that run may justify a non-empty allowlist.
        ah-background = linuxBackground.native // {
          readBackCandidate = linuxBackground.mkNative (
            linuxBackground.binary.overrideAttrs (old: {
              pname = "agent-harbor-background-read-back-candidate";
              doCheck = false;
              postPatch = (old.postPatch or "") + ''
                substituteInPlace crates/ah-background/src/notifications.rs \
                  --replace-fail \
                    'const ALLOWLISTED_SERVERS: &[(&str, &str)] = &[];' \
                    'const ALLOWLISTED_SERVERS: &[(&str, &str)] = &[("gnome-shell", "GNOME")];'
              '';
            })
          );
        };
        ah-background-portable = linuxBackground.portable;
        ah-background-release = linuxBackground.mkNative linuxBackgroundRelease;
        ah-background-portable-release = linuxBackground.mkPortable linuxBackgroundRelease;
        agentharborfs-fuse = agentharborfs-fuse-binary;
        agentharborfs-fuse-portable = agentharborfs-fuse-portable;
        agentharborfs-daemon-portable = agentharborfs-daemon-portable;
        agentharborfs-interpose-shim-portable = agentharborfs-interpose-shim-portable;
        ah-portable = ah-portable;
        inherit ah-portable-release;
        inherit
          mock-agent-portable
          e2e-scenarios
          ah-test-kit
          ah-test-kit-tarball
          ;
        ah-fs-snapshots-daemon-portable = ah-fs-snapshots-daemon-portable;
        inherit ah-fs-snapshots-daemon-portable-release;
        agent-harbor-fs = agent-harbor-fs;
        # M2: agent-harbor-cli removed from public outputs (merged into agent-harbor)
        agent-harbor-ai-tools = agent-harbor-ai-tools; # M20: Standalone AI tools package
        agent-harbor = agent-harbor;
        inherit agent-harbor-release;
        # M18: Admin API Docker image for multi-tenant deployments
        docker-image-admin-api = docker-image-admin-api;
        # M17: Portable AI tool binaries for lightweight packaging
        codex-portable = codex-portable;
        codex-acp-portable = codex-acp-portable;
        # claude-code-acp-portable bundles the npm package with a system Node.js wrapper
        claude-code-acp-portable = claude-code-acp-portable;
        ai-coding-agents-portable = ai-coding-agents-portable;
        # Musl static builds - fully static, no glibc dependency
        agentharborfs-fuse-musl = agentharborfs-fuse-musl;
        ah-musl = ah-musl;
        inherit ah-musl-release;
        # M8: REST API server for production deployments
        ah-rest-server = ah-rest-server-binary;
        ah-migrate = ah-migrate-binary;
        ahpr-m01-legacy-signed-context-bridge = ahpr-m01-legacy-signed-context-bridge.package;
        # Hosted commercial access point for managed Agent Harbor deployments
        ah-platform-access-point = ah-platform-access-point-binary;
        # M14: Admin Dashboard Backend API for tenant management
        ah-admin-api = ah-admin-api-binary;
        # Platform billing service (Stripe integration) for hosted deployments
        ah-billing = ah-billing-binary;
        # Durable-Execution-State-and-HA M5: two-replica failover system-test harness
        ah-m5-failover-check = ah-m5-failover-check-binary;
        # Durable-Execution-State-and-HA M8: fault-injection gate harness
        ah-m8-faults-check = ah-m8-faults-check-binary;
        # Platform M0: minimal hosted-cell multi-node harness
        ah-m0-hosted-cell-check = ah-m0-hosted-cell-check-binary;
        # Platform M16: hosted-cell adversarial penetration-test harness
        ah-m16-redteam-check = ah-m16-redteam-check-binary;
        ah-fs-snapshots-daemon-musl = ah-fs-snapshots-daemon-musl;
        ah-remote-session-daemon-musl = ah-remote-session-daemon-musl;
        llm-api-proxy-musl = llm-api-proxy-musl;
        llm-api-proxy-portable = llm-api-proxy-portable;
        inherit llm-api-proxy-portable-release;
        # The bundled `oq` (static musl) for the non-Nix Linux packages; it has
        # no build channel, so the release packages use this output too.
        inherit oq-portable;
        # The built-in connector server (static musl) for the same packages,
        # beside `ah` (decision S); no build channel either.
        inherit ah-mcp-connector-portable;
      }
      // lib.optionalAttrs (isLinux && yaml-automation-runner != null) {
        yaml-automation-runner = yaml-automation-runner;
      }
      # M23: macOS-only portable sandbox-tools for Electron app bundle distribution.
      # These are self-contained binaries with no /nix/store references, suitable
      # for embedding in the .app bundle at Contents/Resources/sandbox-tools/.
      // lib.optionalAttrs isDarwin {
        sandbox-tools-portable = sandbox-tools-portable;
        # Full relocatable ONNX Runtime dylib closure embedded next to `ah` in the
        # macOS app bundle (Contents/Resources/cli/lib). See build-onnxruntime-portable-darwin.
        onnxruntime-portable = onnxruntime-portable;
      }
      # The Electron app bundle, `$out/Applications/Agent Harbor.app`. Apple
      # Silicon only, like the DMG (scripts/build-macos-electron-app.sh).
      // lib.optionalAttrs isAarch64Darwin {
        inherit (macosApp) agent-harbor-macos-app;
        agent-harbor-macos-app-release = macosAppRelease.agent-harbor-macos-app;
      };

    };
}
