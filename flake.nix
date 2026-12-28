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
  # - docs/research/Using-Playwright-with-Nix.md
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
        ./nix/package-sets
        ./nix/packages.nix
        ./nix/vm-recipes
        ./nix/devshell.nix
        ./nix/editor-plugins.nix
        ./nix/git-hook-install-checks.nix
        ./nix/nixos-modules.nix
        ./nix/sc27-base-images.nix
        ./nix/sc28-devcontainer-images.nix
        ./nix/sc15-role-images.nix
        ./nix/ah-oss-hub-images.nix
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
        in
        # The release bundles only agent-harbor-fs (toDEB/toRPM). The
        # nix-appimage `toAppImageNS` bundler is gone with the Linux AppImage
        # activation channel (BPP-M2n, specs/Packaging.md "1. Nix Bundler
        # Packages").
        inputs.nixpkgs.lib.genAttrs linuxSystems (system: inputs.bundlers.bundlers.${system} or { });
    };

  # IMPORTANT: Do NOT use `git+file:./vendor/<submodule>` style URLs for flake inputs!
  # Submodule-based subflakes cause `narHash` mismatch errors in CI because the hash
  # of the submodule content differs between local checkouts and CI environments.
  # Always reference the upstream GitHub URL directly (e.g., `github:owner/repo`).
  inputs = {
    nixos-modules = {
      url = "github:metacraft-labs/devops-modules";
      # See `metacraft-github-actions` below: Reprobuild comes from the pin.
      inputs.reprobuild.follows = "";
    };

    # The `repro` the dev shell and the tests run is the organisation's
    # single Reprobuild pin, metacraft-github-actions `pins/reprobuild.json`
    # (nix/devshell.nix reads it with `builtins.getFlake pins.reprobuild.flakeRef`,
    # which is pure: the reference carries `rev` and `narHash`). This
    # repository names no Reprobuild revision of its own. The pin must stay at
    # or past what the tests need: `ws projects resolve --at`, `ws restore`
    # and the clone-object policies (WA2b, 0.2.13), `repro cache key`,
    # `explain` and `sharing` (NSP8, RBC4/RBC5), `ad5041e85e` (NSP7's
    # restored bundles hit the cache) and `c7daf6781` (`repro hooks ensure`
    # bakes the Nix wrapper into the managed hooks); the pin has carried all
    # of them since it was introduced (0.2.34). It is read directly rather
    # than through `nixos-modules`, whose older revision this flake keeps for
    # the rest of the build: moving it would rebuild the dev shell's world.
    # That revision's own `reprobuild` input is not evaluated here, so
    # `nixos-modules` above points it at this flake (`follows = ""`) instead
    # of fetching it, and the lock holds no Reprobuild node.
    metacraft-github-actions.url = "github:metacraft-labs/metacraft-github-actions/dev";

    nixpkgs.follows = "nixos-modules/nixpkgs-unstable";

    # Newer nixpkgs-unstable used ONLY to source up-to-date third-party ACP
    # agents (codex-acp, claude-agent-acp, goose-cli, opencode). nixos-modules
    # pins nixpkgs-unstable at an old rev (549bd84d, 2026-05) that carries stale
    # agents (claude-agent-acp 0.32.0, codex-acp 0.12.0). Moving the whole
    # `nixpkgs` off that pin would rebuild the world (devshell, VM images, rust
    # toolchain). Instead we thread this newer nixpkgs through a targeted overlay
    # in nix/package-sets/rust-toolchain.nix that overrides ONLY those four agent
    # attrs, so the rest of the build stays on the nixos-modules pin.
    nixpkgs-agents.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

    # xAI's Grok Build CLI (`grok`) is packaged by numtide's `llm-agents.nix`.
    # `nixos-modules` already pulls this flake transitively, but at a rev that
    # predates the `grok` package, so pin it as a direct input new enough to
    # expose `grok` (consumed in nix/package-sets/tools.nix). It deliberately does
    # NOT follow our nixpkgs: numtide's HEAD packages target a newer nixpkgs than
    # our nixos-modules pin (e.g. they need `pnpm_11`), so forcing our older
    # nixpkgs breaks evaluation of their package set. `grok` itself is a static
    # prebuilt binary (fetchurl), so the extra nixpkgs is only eval overhead.
    llm-agents.url = "github:numtide/llm-agents.nix";

    # MiniMax Code (`mcode`) is packaged by `llm-agents.nix` from a revision
    # newer than the `llm-agents` pin above. Moving that pin would also move the
    # dev shell's `grok` (0.2.82 -> 1.0.77), so this input takes the newer
    # revision's source only (`flake = false`, no transitive inputs) and
    # nix/package-sets/tools.nix builds its `packages/minimax-code/package.nix`
    # with our nixpkgs. That expression rebuilds the native `better-sqlite3`
    # addon, which a plain `--ignore-scripts` npm install leaves unbuilt.
    llm-agents-minimax-code = {
      url = "github:numtide/llm-agents.nix/3c4f3e7ccf54c7279659536160f9c58de38073c1";
      flake = false;
    };

    # uv2nix builds the inference node's Python engines (Speaches,
    # Kokoro-FastAPI, the MiniCPM-o talker) from their own `uv.lock`s, so each
    # gets exactly the versions its upstream tested, pinned by hash
    # (specs/Inference-Node.md IN-AREQ10; the operator chose this on
    # 2026-11-29, inference-node question 7 (a)). See
    # nix/inference-node-python.nix and https://pyproject-nix.github.io/uv2nix/.
    pyproject-nix = {
      url = "github:pyproject-nix/pyproject.nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    uv2nix = {
      url = "github:pyproject-nix/uv2nix";
      inputs.pyproject-nix.follows = "pyproject-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    pyproject-build-systems = {
      url = "github:pyproject-nix/build-system-pkgs";
      inputs.pyproject-nix.follows = "pyproject-nix";
      inputs.uv2nix.follows = "uv2nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    # TODO: Replace with fenix
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    git-hooks.follows = "nixos-modules/git-hooks-nix";
    flake-parts.follows = "nixos-modules/flake-parts";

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
    # The RustSec advisory database `just check-cargo-deny` reads offline
    # (specs/Dependency-Advisories.md, DAD-AREQ6). Pinned at a full sha and
    # moved only by a commit of its own: `just bump-advisory-db`.
    rustsec-advisory-db = {
      url = "github:rustsec/advisory-db/068bac9e95e91bee1954a626d600301380d8cbe2";
      flake = false;
    };
    osx-kvm = {
      url = "github:kholia/OSX-KVM";
      flake = false;
    };

    # The `platform` git submodule, exposed so the Rust Nix builds can reach its
    # crates (M0d: ah-rest-server -> ah-platform-api, a cross-workspace path dep
    # in platform/crates). Use a separate locked input instead of relying on the
    # root flake source to include submodule contents; otherwise production
    # package builds can produce an empty `platform/` directory and fail while
    # compiling ah-rest-server's platform path dependencies.
    platform = {
      url = "github:agent-harbor/platform?ref=dev";
      flake = false;
    };

    # AHPR-M01's rollback bridge is deliberately built by the exact historical
    # flake rather than rebuilding historical sources with today's dependency
    # graph.  Keep it as a source input so its already-reviewed internal
    # flake.lock remains the build graph instead of copying that entire graph
    # into the current lock.  A second, independently locked platform source
    # cross-checks the historical flake's own platform lock, so both repository
    # identities and NAR contents are visible to the outer rollout contract.
    ahpr-legacy-product = {
      url = "github:agent-harbor/agent-harbor/61d73a7ae69438890930731ffc0bfa55bd196d15";
      flake = false;
    };
    ahpr-legacy-platform = {
      url = "github:agent-harbor/platform/3536c2efdbb97a6530ec2e6a2b127303c17a6bd3";
      flake = false;
    };

    # Linux package bundlers (`toDEB`/`toRPM`) for the `agent-harbor-fs`
    # Nix-bundler packages. Used via `nix bundle --bundler` CLI commands.
    # See: https://github.com/NixOS/bundlers
    bundlers = {
      url = "github:NixOS/bundlers";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    # gosti — the Nim `vm-harness` VM-backend library. GOSTI2/AH1 make it the
    # single VM-backend implementation; the Rust `GostiOrchestrator`
    # (`crates/ah-vm/src/backends/gosti.rs`) drives its `vm-harness crud … --json`
    # CLI as a subprocess or forwards the same argv to a `vm-harness serve`
    # daemon. The package is wired onto the `ah` runtime PATH (see
    # nix/packages.nix `vmSessionHardDeps`) and into the dev shell, where its
    # `vm-harness-fixture` (the real CLI on gosti's deterministic mock backend)
    # backs the hermetic `t_ah_creates_vm_via_gosti` gate. gosti stays OPT-IN
    # (`--orchestrator gosti` / `AH_VM_ORCHESTRATOR=gosti` /
    # `AH_SANDBOX_VM_ORCHESTRATOR=gosti`) until the parity conditions in
    # specs/VM-Orchestration/VM-Orchestration-Overview.md hold.
    #
    # Locked to gosti `dev` at or after 9544c28 (crud store + mock fixture).
    vm-harness = {
      url = "github:metacraft-labs/gosti/dev";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.nixos-modules.follows = "nixos-modules";
    };

    # GuiAssert — the desktop substrate (capture, OCR, accessibility tree,
    # input, off-screen sessions) behind its frozen `guiassert-desktop/1` JSON
    # contract. specs/Computer-Use/GuiAssert-Substrate.md makes it the desktop
    # counterpart of gosti above: the thin Rust binding
    # (`crates/ah-desktop-guiassert`) runs the `guiassert` CLI per verb or
    # forwards the same argv to `guiassert serve`, and never links GuiAssert.
    # Its packages are `guiassert` (every backend for the host OS) and
    # `guiassert-fixture` (the same CLI on GuiAssert's deterministic fixture
    # backend), which the hermetic `just test-guiassert-binding` gate runs
    # against. `guiassert` is wired onto the `ah` runtime PATH (nix/packages.nix
    # `guiassertHardDeps`) and both are in the dev shell. GuiAssert stays OPT-IN
    # (`ah desktop --substrate guiassert` / `AH_DESKTOP_SUBSTRATE=guiassert`).
    #
    # Locked to GuiAssert `agents` at or after 85b2dc3 (contract
    # guiassert-desktop/1.0 frozen, with the fixture's failure injection, the
    # vision verbs and the `type --stdin` / `--value-stdin` secret inputs the
    # binding relies on); GA4's X11 scroll test needs the `linux-xtest` input
    # backend, so the lock is at dfff95f or later; the consumer leg's form row
    # (element-action focus on GTK 4, the keyboard focus kept between verbs on
    # linux-sway) needs 09ce0ce or later.
    guiassert = {
      url = "github:metacraft-labs/GuiAssert/agents";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };
}
