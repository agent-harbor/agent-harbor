## Agent Harbor project file — the Reprobuild dev environment.
##
## This file is the first landing of
## ``milestones/Reprobuild-Dev-Environment.milestones.org`` M0. Its job is
## to replace two hand-maintained provisioning systems with one declaration:
##
##   * ``env.ps1`` + ``scripts/windows-devenv/toolchain-versions.env`` on
##     Windows, which drives a "Windows DIY" install root out of 58 pinned
##     tools and several hundred pinned SHA-256 digests.
##   * ``flake.nix`` + ``scripts/nix-env.sh`` on Linux and macOS, where every
##     ``just`` recipe re-enters ``nix develop``.
##
## Neither of those is consumable by any other repository in the workspace,
## and both encode the same bill of materials. What replaces them is a
## ``uses:`` list naming PACKAGES and a ``devEnv:`` block shaping the shell.
## No URL, no digest, and no install root appears in this file: those live in
## the package catalogs (``reprobuild-packages`` for canonical interfaces and
## from-source realizations, ``reprobuild-scoop-packages`` /
## ``reprobuild-nix-packages`` for alternative realizations), where every
## other project in the workspace can share them.
##
## **Why not ``defaultToolProvisioning "path"``.** Every other ``repro.nim``
## in this workspace declares ``path``, which resolves each ``uses:``
## selector against the caller's ``$PATH``. That is exactly the property this
## migration removes — under ``path`` the build is a function of whatever the
## developer happened to install, which is what ``env.ps1`` exists to
## normalise and what makes it impossible to delete. The default here is
## ``tarball``: each selector resolves to a pinned, content-addressed
## realization in the Reprobuild store, so the toolchain is substituted from
## the shared binary cache rather than discovered on the host.
##
## **Scope of this landing.** M0 establishes activation, not coverage. The
## ``uses:`` list below is the subset of Agent Harbor's toolchain floor that
## already has a Windows realization in Reprobuild's package stdlib, pinned
## at versions this repo already agrees with (the pins AS OF M0 -- see the
## note under the table for where they stand now):
##
##   | selector | stdlib pin | ``toolchain-versions.env`` |
##   |----------|------------|----------------------------|
##   | rustc / cargo / rustfmt | 1.92.0 | ``RUST_VERSION=1.92.0`` |
##   | python3  | 3.12.10    | ``PYTHON_VERSION=3.12.10`` |
##   | just     | 1.51.0     | ``JUST_VERSION=1.46.0`` (catalog ahead) |
##   | node     | 20.18.0    | ``DIY_NODE_VERSION`` (catalog behind) |
##
## Those numbers are history, not the current pins. In particular the Rust
## row has moved: the stdlib catalog now pins exactly one Rust release,
## **1.94.0**, and ``rustc`` / ``cargo`` / ``rustfmt`` / ``clippy`` are all
## realized from that one archive, so ``rustc --version`` in this environment
## reports 1.94.0 and ``clippy`` 0.1.94. ``toolchain-versions.env`` no longer
## carries a ``RUST_VERSION``. The Rust selectors below say ``>=1.94`` so the
## floor this file states is the toolchain it actually provisions.
##
## That floor has since grown to the whole toolchain: the Rust tier, the
## Node stack, the contributor gate, the native toolchain, the servers the
## suites run against, and all ten coding agents. ``env.ps1`` and its
## provisioning scripts are DELETED; this file and the package catalogs are
## what provision a Windows checkout now. The nix flake remains the
## supported path on Linux and macOS and is untouched.
##
## The local CLI has a producing ``build:`` edge below. The wider Cargo,
## WebUI and Electron workflows remain in the Justfile. The CLI graph edge
## reuses that producer policy and exports its artifact for sibling consumers.


import std/[os, osproc, strutils]
import repro_project_dsl
import repro_dsl_stdlib/foreign_env

# Every package this recipe names in ``uses:`` is imported here, one module
# per package, BEFORE the ``package`` macro fires below.
#
# This is load-bearing rather than tidy. Provisioning metadata reaches a
# ``uses:`` entry through ``toInterfaceToolUse``, which walks the packages
# registered IN THIS PROVIDER's process — so a package whose module was never
# imported resolves as a bare selector with no realization, and the dev-env
# activation degrades to the ambient PATH with a warning. That degradation is
# deliberate (one unprovisionable tool must not cost you a shell), which is
# exactly what makes a missing import hard to spot: the environment still
# works, it just silently stops being the one the recipe describes.
#
# Catalog packages (``prek``, ``shfmt``, ``oq``) are not imported: they live
# in ``reprobuild-packages`` and a ``uses:`` entry resolves them from there.
#
# Imported individually rather than through
# ``repro_dsl_stdlib/catalog_registry`` so this provider compiles the six-odd
# modules it actually uses instead of the whole catalog — the same rule
# ``reprobuild-packages`` states as "do not add aggregate imports that make
# every package part of every provider compile".
import repro_dsl_stdlib/packages/rustc
import repro_dsl_stdlib/packages/cargo
import repro_dsl_stdlib/packages/rustfmt
import repro_dsl_stdlib/packages/clippy
import repro_dsl_stdlib/packages/cargo_nextest
import repro_dsl_stdlib/packages/python3
import repro_dsl_stdlib/packages/just
import repro_dsl_stdlib/packages/node
import repro_dsl_stdlib/packages/uv
import repro_dsl_stdlib/packages/addlicense
import repro_dsl_stdlib/packages/jq
import repro_dsl_stdlib/packages/clang
import repro_dsl_stdlib/packages/go
import repro_dsl_stdlib/packages/dotnet_sdk
import repro_dsl_stdlib/packages/ninja
import repro_dsl_stdlib/packages/mingw_gcc
import repro_dsl_stdlib/packages/neovim
import repro_dsl_stdlib/packages/windows_terminal
import repro_dsl_stdlib/packages/mailpit
import repro_dsl_stdlib/packages/ergo
import repro_dsl_stdlib/packages/postgresql
import repro_dsl_stdlib/packages/piper
import repro_dsl_stdlib/packages/whisper_ggml_base
import repro_dsl_stdlib/packages/piper_voice_lessac_medium
import repro_dsl_stdlib/packages/piper_voice_lessac_medium_config
import repro_dsl_stdlib/packages/taplo
import repro_dsl_stdlib/packages/cargo_sort
import repro_dsl_stdlib/packages/wix
import repro_dsl_stdlib/packages/electron_builder_win_code_sign
import repro_dsl_stdlib/packages/tmux
import repro_dsl_stdlib/packages/msys2_libevent
import repro_dsl_stdlib/packages/msys2_ncurses

# The coding-agent interfaces and their realizations live in a separate
# federated catalog, `reprobuild-llm-agent-packages`, checked out as a
# sibling of this repository by the workspace manifest.
#
# Imported by a path RELATIVE TO THIS FILE, and a `config.nims` adding the
# sibling to the search path would not work: the interface extractor
# generates its runner in a temp directory and compiles THAT, so Nim reads a
# `config.nims` from the temp dir rather than from this repository. A
# relative import resolves against the importing file, which is this one, so
# it is unaffected.
#
# Hyphenated directory names need the quoted form; the directory name is the
# public package name and renaming it to suit Nim would make the selector a
# developer types differ from the directory it resolves to.
#
# A missing sibling is refused here, before the first import, because the
# import's own failure ("cannot open file: ../reprobuild-llm-agent-packages/
# ...") names the path but not the cause or the remedy — and on Windows,
# where every `just` recipe runs through `repro exec`, it is what EVERY
# recipe prints. The sibling is absent when the workspace metadata does not
# declare it for the enabled project (the root cause the first time), or
# when it is declared but was never synced. The Agent Harbor workspace
# metadata (`agent-harbor/workspace`) guards the declaration side with
# `tools/check-sibling-imports.sh`.
const llmAgentPackagesRoot =
  currentSourcePath().parentDir.parentDir / "reprobuild-llm-agent-packages"
when not dirExists(llmAgentPackagesRoot):
  {.error: "the sibling checkout `reprobuild-llm-agent-packages` is " &
    "missing (expected at " & llmAgentPackagesRoot & "). This repro.nim " &
    "imports its coding-agent packages from it. From the workspace root, " &
    "run `repro sync --only=reprobuild-llm-agent-packages`; if that " &
    "reports no such repo, the workspace metadata does not declare it for " &
    "this project (see `repro ws repos list --project=agent-harbor`).".}
import "../reprobuild-llm-agent-packages/packages/interfaces/claude-code/repro" as claudeCodeInterface
import "../reprobuild-llm-agent-packages/packages/interfaces/codex/repro" as codexInterface
import "../reprobuild-llm-agent-packages/packages/interfaces/goose/repro" as gooseInterface
import "../reprobuild-llm-agent-packages/packages/interfaces/opencode/repro" as opencodeInterface
import "../reprobuild-llm-agent-packages/packages/vendor/claude-code/repro" as claudeCodeVendor
import "../reprobuild-llm-agent-packages/packages/vendor/codex/repro" as codexVendor
import "../reprobuild-llm-agent-packages/packages/vendor/goose/repro" as gooseVendor
import "../reprobuild-llm-agent-packages/packages/interfaces/copilot/repro" as copilotInterface
import "../reprobuild-llm-agent-packages/packages/interfaces/codex-acp/repro" as codexAcpInterface
import "../reprobuild-llm-agent-packages/packages/vendor/opencode/repro" as opencodeVendor
import "../reprobuild-llm-agent-packages/packages/vendor/copilot/repro" as copilotVendor
import "../reprobuild-llm-agent-packages/packages/vendor/codex-acp/repro" as codexAcpVendor

# A typed invocation keeps the CLI build on the existing python3 realization
# without changing provisioning for the rest of Harbor's development tools.
defineCliInterface harborBuildPython, "python3":
  call:
    pos script is string, position = 0, role = input, required = true

package agentHarbor:
  ## Pinned, content-addressed realizations out of the Reprobuild store.
  ##
  ## ``tarball`` rather than ``from-source`` for this first landing because
  ## the from-source resolver maps each selector onto a sibling recipe at
  ## ``recipes/packages/source/<name>/`` and hard-fails when one is missing —
  ## and the Windows-capable source corpus does not yet contain a Rust or
  ## Node toolchain (``From-Source-DSL-Realignment`` M9.R.5's 84-recipe sweep
  ## is still pending). Campaign M2 adds the genuine from-source tier for the
  ## tools where building from source is tractable — the small Rust and Go
  ## CLIs — and re-points those selectors. The distinction that matters for
  ## THIS file is that neither mode consults ``$PATH``.
  defaultToolProvisioning "tarball"

  uses:
    ## The Rust floor. ``rustc`` / ``cargo`` / ``rustfmt`` / ``clippy`` are
    ## one upstream distribution (``rust-1.94.0-<triple>.tar.xz``, the one
    ## Rust release the stdlib catalog pins) split into four package
    ## interfaces, so naming all four costs one fetch.
    ##
    ## ``cargo-nextest`` is the pinned nextest release. It and ``clippy``
    ## gained a direct-download realization as part of this campaign's M1:
    ## before that they were Nix-only, so naming either here resolved on a
    ## Nix host and nowhere else.
    ##
    ## Providing these on PATH is not by itself enough for ``cargo clippy``,
    ## ``cargo fmt`` or ``cargo nextest`` to run them: cargo looks for
    ## external subcommands in ``$CARGO_HOME/bin`` BEFORE PATH. See "Rust
    ## home directories" in ``devEnv:`` and ``dev-bin/cargo``, which is what
    ## makes the lookup follow PATH.
    "rustc >=1.94"
    "cargo >=1.94"
    "rustfmt >=1.94"
    "clippy >=1.94"
    "cargo-nextest >=0.9"

    ## ``scripts/parse-test-results.py`` and ``bench/ah_bench.py`` are
    ## invoked directly by Justfile recipes.
    "python3 >=3.12"

    ## The Justfile itself. Recipes run inside the activated environment,
    ## so ``just`` has to come from it too.
    "just >=1"

    ## The Node stack. ``yarn`` is PnP here, and the WebUI and Electron
    ## builds both run through it.
    "node >=24"

    ## ``uv`` drives the bench and script Python closure. The catalog pin
    ## was behind this repo's; bumping it was part of this campaign, and
    ## both Windows digests now match the ones
    ## ``toolchain-versions.env`` had harvested independently.
    "uv >=0.9"

    ## The contributor gate: ``prek run`` reads the same
    ## ``.pre-commit-config.yaml`` as pre-commit but needs no Python
    ## environment of its own, ``shfmt`` and ``addlicense`` are hooks in
    ## it, and ``jq`` is used by several scripts the recipes call.
    "prek >=0.3"
    "shfmt >=3.12"
    "addlicense >=1.2"
    "jq >=1.7"

    ## ``oq``, the Org-mode query CLI. ``js-libs/milestones-file`` and the
    ## ah-lib loops built on it run it to read and validate milestone files,
    ## and look for it after the ``oqPath`` option and ``AH_OQ_BIN``, on
    ## PATH. A ``reprobuild-packages`` interface realizes it from upstream's
    ## release archives, Windows (x64, arm64) included.
    "oq >=0.1"

    ## The native toolchain beside MSVC. ``clang`` brings the whole LLVM
    ## bin dir, which several build scripts reach into for ``llvm-ar`` and
    ## friends; ``mingw-gcc`` is the GNU ABI some sources need and goes
    ## FIRST on PATH, as it did under the retired env.ps1.
    "clang >=21"
    "mingw-gcc"
    "ninja >=1.13"
    "go >=1.25"

    ## The .NET SDK, for the WPF computer-use fixture
    ## (``fixtures/computer-use/wpf``), which is the application every
    ## Computer-Use M4 milestone asserts against.
    ##
    ## It is here rather than installed on the runner because a toolchain
    ## that is not declared is a toolchain nobody can reproduce — the same
    ## argument this repository already makes for refusing ``appium driver
    ## install mac2``. Measured on the win-arm64 guest: the catalog's
    ## ``dotnet-sdk`` archive carries an arm64
    ## ``shared\Microsoft.WindowsDesktop.App`` and the matching
    ## ``packs\Microsoft.WindowsDesktop.App.Ref``, which is the part that
    ## actually decides whether WPF builds and runs on ARM64 — the base
    ## runtime alone does not. With those present the fixture builds with
    ## ``--source`` pointed at a nonexistent directory, so the build needs no
    ## NuGet fetch.
    ##
    ## ``>=10`` and not ``>=8``: the catalog's realization ships exactly one
    ## runtime band, a framework-dependent app does not roll forward across a
    ## major version, and the fixture used to target ``net8.0-windows`` — so
    ## it compiled and then refused to start against this SDK. The fixture now
    ## targets the band the SDK provides; see the comment in
    ## ``fixtures/computer-use/wpf/Fixture.csproj``.
    "dotnet-sdk >=10"

    ## Servers the suites run against rather than mock. Each one exists
    ## here because its absence turns a test into a silent skip:
    ## ``postgresql`` for the platform workspace's forced-RLS cases,
    ## ``mailpit`` for the email channel, ``ergo`` for the IRC channel.
    "postgresql >=16"
    "mailpit >=1.30"
    "ergo >=2.18"

    ## The terminal, editor and speech engine the TUI, PTY and voice
    ## suites drive.
    "neovim >=0.11"
    "windows-terminal"
    "piper"

    ## The weights the Windows installer BUNDLES, so that building it
    ## needs no network. `provision-voice-models-windows` used to download
    ## these as a build step, which is a fetch that succeeds on any machine
    ## with a network and therefore fails at PACKAGING time — not at
    ## dependency-resolution time — on one without. Declared, they are
    ## resolved before the build starts and substituted from the shared
    ## cache on a second machine.
    ##
    ## The two Piper entries are one voice: an ONNX graph and the JSON
    ## config describing its sample rate and phoneme inventory. The runtime
    ## needs both, so both are declared; `piper` above is the engine that
    ## reads them.
    "whisper-ggml-base"
    "piper-voice-lessac-medium"
    "piper-voice-lessac-medium-config"

    ## The remaining two contributor-gate hooks. ``nixpkgs-fmt-rnix`` is
    ## deliberately NOT here: the retired env.ps1 cargo-installed it, but
    ## nothing in the
    ## repository runs it — the Windows hook config has no nix formatting
    ## hook at all and the root one uses ``nixfmt``, which short-circuits on
    ## Windows. It is a residual of the old system rather than a capability
    ## this one has to reproduce.
    "taplo >=0.10"
    "cargo-sort >=2"

    ## The archives electron-builder's MSI target and Windows signing would
    ## otherwise download at build time, pinned to the byte-identical
    ## artifacts. electron-builder does not look at PATH for them:
    ## electron-builder 26 takes signtool from SIGNTOOL_PATH, which
    ## `scripts/electron-builder-windows-toolsets.sh` sets from the realized
    ## prefix (`REPRO_PREFIX_*`) for the `build-electron-windows-*` recipes.
    ## The MSI is the only Windows installer (MSI1 (b), 2026-11-25), so the
    ## NSIS toolset (`electron-builder-nsis`, `-nsis-resources`) is gone.
    ##
    ## `wix` has no such variable in electron-builder 26.18.1: its MSI target
    ## downloads `wix-4.0.0.5512.2.7z` into ELECTRON_BUILDER_CACHE (below) and
    ## checks it against the SHA-256 built into it. It stays declared for the
    ## Windows verification of specs/Packaging.md § "The AppImage runtime and
    ## the electron-builder toolset" (Other platforms), which settles each
    ## package's variable.
    "wix"
    "electron-builder-win-code-sign"

    ## tmux, and the two MSYS2 runtime packages it links. Windows has no
    ## native tmux, so all three come from MSYS2 and all three have to be on
    ## PATH for the ah-mux tmux backend's suite to exercise a real
    ## multiplexer instead of skipping.
    "tmux >=3.6"
    "msys2-libevent"
    "msys2-ncurses"

    ## The coding agents this project drives. env.ps1 hard-fails when any of
    ## its shims is missing, because the acp-client-runs-scenario and
    ## launcher-commands suites exec them by name.
    "claude-code >=2.1"
    "codex >=0.154"
    "goose >=1.50"
    "opencode >=1.18"
    "copilot >=1.0"

    ## The ACP adapter the acp-client-runs-scenario suite drives. Its
    ## sibling ``claude-code-acp`` is not here: it is published only to npm,
    ## and an npm package needs its dependency closure — a provisioning
    ## channel the catalog does not have yet. Same for ``gemini-cli``,
    ## ``qwen-code`` and ``amp``, which publish no Windows release binary at
    ## the versions this repo pins.
    "codex-acp >=0.14"

  devEnv:
    when not defined(windows):
      useFlakeDevShell()

    ## ---------------------------------------------------------------
    ## Repository-local PATH entries.
    ## ---------------------------------------------------------------
    ##
    ## These are not packages and never will be — they are directories
    ## inside this checkout, and their contents are produced by this
    ## repository's own build. env.ps1 puts them on PATH in this order and
    ## the order is load-bearing.
    ##
    ## ``dev-bin`` holds the cargo intercept shims and must come FIRST. A
    ## bare ``cargo test`` typed into the shell has to hit the guard in
    ## ``dev-bin/cargo.cmd`` rather than the real cargo, because the guard
    ## is what routes the run through ``scripts/run-test-suite.sh`` and its
    ## per-worktree tmux socket. Native ``CreateProcess`` callers — rustup,
    ## IDEs, build scripts — still reach ``cargo.exe`` directly, because
    ## PATHEXT resolution is a shell-only behaviour.
    ##
    ## The root ``node_modules/.bin`` is needed because the workspace uses
    ## ``nodeLinker: node-modules`` with hoisting, so a workspace whose deps
    ## are all hoisted has no package-local ``.bin`` and its scripts resolve
    ## their binaries off PATH instead.
    ##
    ## The dev-env body runs with the project root as its working directory,
    ## which is what makes ``getCurrentDir()`` the right anchor here — the
    ## same way codetracer's recipe derives it. A ``currentSourcePath()``
    ## anchor would bake the AUTHORING checkout's path into the compiled
    ## provider and point every other worktree at this one.
    let projectRoot = getCurrentDir()

    prependPath "PATH", projectRoot / "node_modules" / ".bin"
    prependPath "PATH", projectRoot / "dev-bin"

    ## ---------------------------------------------------------------
    ## Rust home directories: deliberately NOT set.
    ## ---------------------------------------------------------------
    ##
    ## env.ps1 points CARGO_HOME and RUSTUP_HOME at its DIY install root.
    ## Neither is reproduced, and both are worth saying out loud rather than
    ## quietly dropping.
    ##
    ## CARGO_HOME is where cargo keeps its registry cache, its git checkouts
    ## and the binaries ``cargo install`` produces. The third of those is why
    ## the DIY environment owned it — that is where its ``just``, ``taplo``,
    ## ``cargo-sort`` and ``cargo-nextest`` lived. Those are packages now, so
    ## nothing is installed into it any more, and what remains is a pure
    ## content-addressed cache that cargo validates against ``Cargo.lock``.
    ## Sharing it is safe, and REDIRECTING it is actively costly: a
    ## per-checkout CARGO_HOME makes every worktree re-download the whole
    ## registry. Cargo's default (``~/.cargo``) is already shared, already
    ## correct, and is what a developer who never sourced env.ps1 would get.
    ##
    ## RUSTUP_HOME is moot: this environment provisions ``rustc`` and
    ## ``cargo`` as packages and never invokes rustup, so pointing the
    ## variable anywhere would describe a toolchain that is not in play.
    ##
    ## Leaving CARGO_HOME alone has one consequence that is NOT moot. cargo
    ## resolves ``cargo clippy`` / ``cargo fmt`` / ``cargo nextest`` by
    ## searching ``$CARGO_HOME/bin`` IN FRONT of PATH unless PATH already
    ## lists that exact directory (``search_directories``,
    ## https://github.com/rust-lang/cargo/blob/0.95.0/src/bin/cargo/main.rs).
    ## On a host that also has rustup, that directory holds proxies for
    ## rustup's default toolchain: with scoop's rustup, PATH names it through
    ## the ``apps\rustup-msvc\current`` junction while CARGO_HOME names
    ## ``persist\rustup-msvc\.cargo``, the plain path comparison misses, and
    ## ``cargo clippy`` ran clippy 0.1.98 against this 1.94 toolchain. It is
    ## fixed where every shell-level ``cargo`` goes through, the ``dev-bin``
    ## shims prepended above: they append the exact ``$CARGO_HOME/bin`` spelling to the
    ## END of PATH, which cargo honours, so the toolchain here wins and the
    ## registry cache stays shared. It is not done here because it depends on
    ## the caller's CARGO_HOME at run time, which a cached dev env cannot
    ## track. ``scripts/check-cargo-subcommand-toolchain.sh`` guards
    ## ``just lint-rust``, ``just fmt-rust-check`` and the clippy hook.

    ## Playwright resolves its browser downloads here. env.ps1 puts it under
    ## the worktree; the same choice holds, since a browser set is large,
    ## version-coupled to the Playwright package, and cheap to re-fetch.
    setEnv "PLAYWRIGHT_BROWSERS_PATH",
      projectRoot / ".repro" / "playwright-browsers"

    ## ---------------------------------------------------------------
    ## electron-builder's binary cache.
    ## ---------------------------------------------------------------
    ##
    ## What electron-builder still downloads lands here: the WiX archive
    ## and any toolset whose package is not realized (see the `uses:` entries
    ## above). electron-builder 26 keeps each download as
    ## `<cache>/<release>/<archive>` plus an extracted
    ## `<cache>/<release>/<file stem>-<URL hash>/` with a state file of its
    ## own, and checks every archive against a SHA-256 built into it. (The
    ## `<cache>/<name>/<name>-<version>/` layout that a task here used to
    ## populate with junctions to the realized prefixes was electron-builder
    ## 25's, and 26 no longer reads it.)
    ##
    ## Pointed under `.repro/` rather than at the user-global default so a
    ## `repro clean` takes it, and so nothing a previous ad-hoc build
    ## downloaded elsewhere is reused.
    setEnv "ELECTRON_BUILDER_CACHE",
      projectRoot / ".repro" / "electron-builder-cache"

    ## ---------------------------------------------------------------
    ## The locked Python tool environment.
    ## ---------------------------------------------------------------
    ##
    ## Several repository scripts ``import yaml``, and the ``python3`` this
    ## environment provisions on Windows is upstream's EMBEDDABLE build — no
    ## pip, and a deliberately restricted import path. So a third-party
    ## module needs somewhere to live, and
    ## ``scripts/windows-devenv/python-tools/requirements.lock`` is where the
    ## repository already says which ones and at which hashes.
    ##
    ## Materialized by a task rather than at activation. A dev env must not
    ## do network I/O every time a shell opens, and a hash-locked install is
    ## a one-time step whose result is reused — the same shape env.ps1 has,
    ## where the venv is created by ``windows-diy-sync.ps1`` and the shell
    ## only puts it on PATH. What changes is that ``uv`` is provisioned and
    ## the install is ``--require-hashes``, so the result is pinned rather
    ## than whatever resolution happened to produce.
    ##
    ## The PATH entry is conditional and the absence is DIAGNOSED rather than
    ## ignored, because the failure it prevents is a hook dying with
    ## ``ModuleNotFoundError: No module named 'yaml'`` — a message that names
    ## the symptom and not the cause.
    let pythonToolsVenv = projectRoot / ".repro" / "python-tools" / ".venv"
    let pythonToolsBin =
      when defined(windows): pythonToolsVenv / "Scripts"
      else: pythonToolsVenv / "bin"
    if dirExists(pythonToolsBin):
      prependPath "PATH", pythonToolsBin
    else:
      diagnostic(
        "the locked Python tool environment is not materialized, so scripts " &
        "that import third-party modules (PyYAML, and anything else in " &
        "scripts/windows-devenv/python-tools/requirements.lock) will fail " &
        "with ModuleNotFoundError. Run `repro run setup-python-tools` once.",
        dedsInfo)

    task("setup-python-tools",
      "uv venv --python python3 .repro/python-tools/.venv && " &
      "uv pip install --python .repro/python-tools/.venv " &
      "--require-hashes -r scripts/windows-devenv/python-tools/requirements.lock",
      description =
        "Materialize the hash-locked Python tool environment (one-time)")

    ## ---------------------------------------------------------------
    ## The npm-distributed coding agents.
    ## ---------------------------------------------------------------
    ##
    ## Four agents have no packaged realization: gemini-cli, qwen-code,
    ## claude-code-acp and amp publish no standalone binary for Windows at
    ## the versions this repository pins, so npm is their only channel — and
    ## an npm package is not one artifact, it is a package plus a dependency
    ## closure. The catalog has no provisioning channel for that shape.
    ##
    ## What IS reproducible about an npm install is its lockfile, so that is
    ## what this uses: `scripts/agent-tools/` carries a pinned package.json
    ## and a committed package-lock.json, and `npm ci` installs exactly the
    ## closure the lock names. That is the same guarantee the DIY
    ## environment got from its generated package.json, with the lock
    ## committed and reviewable instead of synthesised at install time.
    ##
    ## `--ignore-scripts` on purpose: a postinstall is arbitrary code from
    ## the network, and the one agent that depends on one (amp, whose
    ## published bin is an error stub until its postinstall drops a native
    ## binary) is handled by naming the platform package's executable
    ## directly rather than by letting scripts run.
    let agentToolsBin =
      projectRoot / ".repro" / "agent-tools" / "node_modules" / ".bin"
    if dirExists(agentToolsBin):
      prependPath "PATH", agentToolsBin
      # amp's published bin is a loader stub; its real executable ships in a
      # per-platform package that a postinstall would normally place.
      let ampNative = projectRoot / ".repro" / "agent-tools" / "node_modules" /
        "@ampcode" / "cli-win32-x64"
      if dirExists(ampNative):
        prependPath "PATH", ampNative
    else:
      diagnostic(
        "the npm-distributed agents (gemini, qwen, claude-code-acp, amp) " &
        "are not installed, so suites that exec them will fail rather than " &
        "skip. Run `repro run setup-agent-tools` once. They are not " &
        "packages because none of them publishes a standalone Windows " &
        "binary at the pinned version.",
        dedsInfo)

    ## `npm ci` insists the lockfile sit beside the tree it installs into,
    ## so the pinned pair is copied next to the install root rather than
    ## installed from `scripts/agent-tools/` directly — which also keeps the
    ## generated `node_modules` out of the source tree.
    task("setup-agent-tools",
      "mkdir -p .repro/agent-tools && " &
      "cp scripts/agent-tools/package.json " &
      "scripts/agent-tools/package-lock.json .repro/agent-tools/ && " &
      "cd .repro/agent-tools && " &
      "npm ci --ignore-scripts --no-audit --no-fund",
      description =
        "Install the npm-distributed coding agents from their lockfile")

    ## ---------------------------------------------------------------
    ## The Windows Appium path (Computer-Use M4.a deliverable 1).
    ## ---------------------------------------------------------------
    ##
    ## On macOS and Linux the Appium runtime is a Nix derivation
    ## (`nix/package-sets/computer-use.nix`): `buildNpmPackage` over
    ## `nix/npm/appium/`, which vendors the Mac2 driver as an ordinary
    ## dependency of that lockfile and registers it into Appium's extension
    ## manifest during the build. Windows has no Nix, so that derivation is
    ## unreachable here -- but the thing it actually pins is the LOCKFILE, and
    ## a lockfile is platform-neutral. So Windows reuses the artifact and
    ## swaps the materializer: `scripts/appium-windows/` is the same shape of
    ## committed package.json + package-lock.json pair, installed with
    ## `npm ci` exactly like the coding agents above.
    ##
    ## **Why not a catalog package.** The catalog has no provisioning channel
    ## for an npm dependency closure -- the same reason gemini/qwen/amp are a
    ## lockfile here rather than `uses:` entries. Appium is worse than those:
    ## it is a server plus out-of-tree driver packages, and Appium's own
    ## mechanism for getting a driver (`appium driver install windows`)
    ## resolves and downloads on first use. M3.a rejected that on macOS
    ## because it pins nothing and puts the network on the path of every
    ## desktop session; nothing about Windows changes that argument.
    ##
    ## **Why a second lockfile and not the Nix one.** Adding the Windows
    ## drivers to `nix/npm/appium/` would make every Darwin and Linux build
    ## fetch their closure -- koffi's per-platform natives and an aliased
    ## `ffmpeg-static` among them -- and would register two Windows drivers
    ## into the macOS extension manifest. The cost of the split is that the
    ## Appium version is now written twice, so it is asserted equal in
    ## `crates/ah-cli/src/use_cmd/desktop/appium_manager.rs`
    ## (`windows_and_nix_lockfiles_pin_the_same_appium`) rather than trusted.
    ##
    ## **`--ignore-scripts` is load-bearing here, not hygiene.** Six packages
    ## in this closure declare an install script, and three of them reach the
    ## network or a compiler: the two aliased `ffmpeg-static` 4.1.0 optional
    ## deps download an unhashed binary from
    ## `github.com/eugeneware/ffmpeg-static/releases`, `sharp` 0.34.5 falls
    ## back to a source build (`node install/check.js || npm run build`), and
    ## koffi's `cnoke --prebuild` configures a CMake build whenever it finds no
    ## prebuilt binary. Those are the runtime fetches this pin exists to
    ## prevent. `appium`'s own postinstall,
    ## `scripts/autoinstall-extras.js`, is NOT among them, despite being
    ## the obvious suspect: read from the pinned tarball, it installs
    ## extensions only when npm is given `--drivers=`/`--plugins=`, and with
    ## neither set it prints "No drivers or plugins to automatically install"
    ## and returns. It is skipped with the rest, not because it would fetch.
    ## The drivers survive without their install
    ## scripts because the native code they need ships inside the npm
    ## tarballs: `appium-novawindows-driver` uses koffi 2.16.3, whose tarball
    ## carries prebuilt `win32_x64`/`win32_arm64` `koffi.node` binaries, and
    ## the koffi 3.x that `appium-windows-driver` optionally uses resolves its
    ## native half through integrity-pinned `@koromix/koffi-win32-*` packages.
    ## Measured on this lockfile: 705 entries, every one of which carries an
    ## sha512 or is `inBundle` inside a parent that does.
    ##
    ## **APPIUM_HOME.** Having a driver on disk is not enough; Appium only
    ## loads what its extension manifest names, and with the postinstall
    ## skipped no manifest is written. Appium auto-discovers extensions from
    ## APPIUM_HOME the first time it runs without one, so the setup task ends
    ## by running `appium driver list --installed` against the freshly
    ## installed tree -- offline, from the tree itself -- which writes the
    ## manifest. APPIUM_HOME is then SET rather than defaulted: an inherited
    ## APPIUM_HOME would silently replace the pinned driver set with whatever
    ## `appium driver install` last wrote into the user's profile. This is the
    ## same reasoning as the launcher in `nix/package-sets/appium-launcher.sh`,
    ## minus the store-path projection, because `.repro/` is already writable.
    ##
    ## **The legacy driver is pinned by half, and that is deliberate rather
    ## than hidden.** `appium-windows-driver` is a bridge to Microsoft's
    ## WinAppDriver; the npm package contains no automation binary. Its
    ## `getWADExecutablePath` (build/lib/installer.js) checks
    ## `APPIUM_WAD_PATH` first, then two Program Files locations, then the
    ## MSI uninstall registry -- and the package's `install-wad` script, which
    ## downloads the installer from the GitHub API, is an Appium driver script
    ## (`appium driver run windows install-wad`), NOT an npm lifecycle hook.
    ## So the pin above does not cause a download and no session path will
    ## start one; the legacy driver simply fails with WADNotFoundError until
    ## a WinAppDriver exists. `agentHarbor.winAppDriver` in
    ## `scripts/appium-windows/package.json` records exactly which release
    ## that must be (tag, per-arch URL, sha256), but does not fetch it: see
    ## the M4.a Implementation Details for why that step cannot be written
    ## honestly from a non-Windows host.
    ##
    ## Windows-only, and not merely as an optimisation: on macOS and Linux an
    ## APPIUM_HOME set here would be inherited by the Nix-pinned launcher's
    ## child processes, and that launcher sets the variable precisely so the
    ## store-resident manifest wins over anything ambient. The tree this block
    ## points at holds the Windows drivers, so exporting it on a Mac would
    ## offer Appium a driver set that cannot run there.
    when defined(windows):
      setEnv "APPIUM_HOME", projectRoot / ".repro" / "appium-windows"

      let appiumWindowsBin =
        projectRoot / ".repro" / "appium-windows" / "node_modules" / ".bin"
      if dirExists(appiumWindowsBin):
        prependPath "PATH", appiumWindowsBin
      else:
        diagnostic(
          "the pinned Appium runtime and its Windows drivers (NovaWindows by " &
          "default, appium-windows-driver for compatibility) are not " &
          "installed, so `ah desktop` suites that drive a real Appium " &
          "session will fail rather than skip. Run " &
          "`repro run setup-appium-windows` once. Appium is not a package " &
          "because the catalog has no channel for an npm dependency closure.",
          dedsInfo)

    ## `npm ci` insists the lockfile sit beside the tree it installs into, so
    ## the pinned pair is copied next to the install root, exactly as the
    ## agent tools are. The trailing `driver list` is the manifest-generation
    ## step described above; `--json` keeps its output machine-readable so a
    ## failure to register the drivers is visible in the task log.
    task("setup-appium-windows",
      "mkdir -p .repro/appium-windows && " &
      "cp scripts/appium-windows/package.json " &
      "scripts/appium-windows/package-lock.json .repro/appium-windows/ && " &
      "cd .repro/appium-windows && " &
      "npm ci --ignore-scripts --no-audit --no-fund && " &
      "APPIUM_HOME=\"$PWD\" node node_modules/appium/index.js " &
      "driver list --installed --json",
      description =
        "Install the pinned Appium runtime and Windows drivers from their " &
        "lockfile, and register them in Appium's extension manifest offline")

    ## ---------------------------------------------------------------
    ## Dendrite — the Matrix-channel test fixture.
    ## ---------------------------------------------------------------
    ##
    ## element-hq publishes no Windows release binaries, so there is no
    ## artifact to pin and dendrite has to be BUILT. Three programs, all of
    ## which ``crates/ah-rest-server/tests/matrix_fixtures/mod.rs`` calls:
    ## the server, ``generate-keys`` and ``generate-config``. If any is
    ## absent the matrix_m* tests panic rather than skip.
    ##
    ## Built by a task for the same reason the Python tools are: it is a
    ## one-time, network-touching step whose result is reused, and a dev env
    ## must not do that at every shell. The environment this replaces builds
    ## it the same way, from ``windows-diy-sync.ps1``.
    ##
    ## CGO is required — dendrite vendors a sqlite driver that pulls in
    ## ``runtime/cgo`` — and the compiler has to be the MinGW gcc this
    ## environment provisions rather than MSVC. Go's cgo driver passes
    ## gcc-style flags, and ``cl.exe`` rejects ``-Werror`` with
    ## ``Command line error D8021``, aborting before the link. CC is set to
    ## the MSVC driver further down for the Rust side, so the task pins its
    ## own CC rather than inheriting it.
    let dendriteBin = projectRoot / ".repro" / "dendrite" / "bin"
    if dirExists(dendriteBin):
      prependPath "PATH", dendriteBin
    else:
      diagnostic(
        "dendrite is not built, so the Matrix-channel fixtures will fail " &
        "rather than skip. Run `repro run setup-dendrite` once. Upstream " &
        "publishes no Windows binaries, which is why this is a build and " &
        "not a pinned package.",
        dedsInfo)

    ## One spelling for every platform. Dev-env tasks run under bash, which
    ## is what makes a single POSIX form correct here rather than a
    ## per-shell pair.
    ##
    ## CC is pinned to gcc for this command alone. The Rust side needs CC to
    ## be the MSVC driver, and go's cgo passes gcc-style flags that cl.exe
    ## rejects (``Command line error D8021: invalid numeric argument``),
    ## aborting before the link - so the two cannot share one value and the
    ## task overrides it rather than inheriting.
    const DendriteVersion = "0.15.2"
    const DendriteCmds = [
      "github.com/element-hq/dendrite/cmd/dendrite",
      "github.com/element-hq/dendrite/cmd/generate-keys",
      "github.com/element-hq/dendrite/cmd/generate-config"]
    var dendriteModules = ""
    for cmdPath in DendriteCmds:
      dendriteModules.add(" " & cmdPath & "@v" & DendriteVersion)
    task("setup-dendrite",
      "CC=gcc GOBIN=$PWD/.repro/dendrite/bin " &
      "go install -buildvcs=false" & dendriteModules,
      description =
        "Build the dendrite Matrix-channel test fixture (one-time)")

    ## ---------------------------------------------------------------
    ## WinFsp — located, for the same reason MSVC is.
    ## ---------------------------------------------------------------
    ##
    ## WinFsp is a KERNEL-MODE filesystem driver. A driver is loaded by the
    ## OS from a signed, machine-wide install; it cannot run out of a
    ## content-addressed prefix in a user's store, so there is nothing for a
    ## package to realize. This is a genuine platform constraint rather than
    ## an unpackaged dependency, and the difference matters for coverage
    ## reporting: no future milestone will "finish" WinFsp by pinning a
    ## tarball.
    ##
    ## What the dev env can do is find the user-mode half — ``winfsp-x64.dll``
    ## and the launcher live in the install's ``bin`` — put it on PATH, and
    ## say precisely what is missing when it is not installed. Without that,
    ## the AgentHarborFS WinFSP transport cases SKIP, and a skipped test
    ## reports green while proving nothing.
    ##
    ## Both roots are probed because the installer's target depends on the
    ## host architecture: x64 installs under Program Files (x86), arm64 under
    ## Program Files.
    when defined(windows):
      block winfspProbe:
        var winfspBin = ""
        for programFiles in ["C:/Program Files (x86)", "C:/Program Files"]:
          let candidate = programFiles / "WinFsp" / "bin"
          if dirExists(candidate):
            winfspBin = candidate
            break
        if winfspBin.len > 0:
          prependPath "PATH", winfspBin
        else:
          diagnostic(
            "WinFsp is not installed, so AgentHarborFS cannot mount and the " &
            "WinFSP transport cases will skip rather than run. It is a " &
            "kernel-mode driver, so it cannot be provisioned into the " &
            "Reprobuild store — install it machine-wide from " &
            "https://github.com/winfsp/winfsp/releases (the version this " &
            "repository targets is in scripts/windows-devenv/" &
            "toolchain-versions.env as DIY_WINFSP_VERSION).",
            dedsWarning)

    ## ---------------------------------------------------------------
    ## Strawberry Perl — the native perl `openssl-src`'s `Configure` needs.
    ## ---------------------------------------------------------------
    ##
    ## SDS2 (specs/Encrypted-Chat-History-Database.md, "Build consequences")
    ## made `ah-local-db` link SQLCipher through `libsqlite3-sys`'s
    ## `bundled-sqlcipher-vendored-openssl` feature on every non-macOS
    ## target, so a Windows build that reaches `ah-local-db` compiles
    ## OpenSSL from source via the `openssl-src` crate. `openssl-src`'s
    ## `Configure` is a perl script, and OpenSSL's own Windows build notes
    ## say it needs a NATIVE Windows perl, not the MSYS one Git for Windows
    ## puts on PATH first here, which it refuses outright ("This perl
    ## implementation doesn't produce Windows like paths"):
    ## https://github.com/openssl/openssl/blob/master/NOTES-WINDOWS.md
    ## In practice the ambient MSYS perl fails even earlier, before that
    ## check: `Can't locate Locale/Maketext/Simple.pm in @INC`, because it
    ## lacks a module `Configure` needs.
    ##
    ## `.github/actions/setup-strawberry-perl/` already pins a native,
    ## hash-checked Strawberry Perl for CI and exports it as
    ## `OPENSSL_SRC_PERL` — the variable `openssl-src` reads first, before
    ## falling back to `PERL` then bare `perl` on PATH (its `src/lib.rs`:
    ## ``env::var("OPENSSL_SRC_PERL").unwrap_or(env::var("PERL")...)``).
    ## Reprobuild's own stdlib `perl` package cannot stand in for it on
    ## Windows yet: its Windows realization is a source tree, not a built
    ## perl (reprobuild-specs
    ## issues/2026-10-20-stdlib-perl-tarball-realization-is-a-source-tree-not-a-perl.md),
    ## so naming `perl` in the `uses:` block above would not resolve here.
    ## Until that lands, this dev env fetches the SAME pinned release the CI
    ## action does, the same way WinFsp above is LOCATED (machine-wide, not
    ## packaged) but Dendrite and the Windows Appium driver set above are
    ## FETCHED: a one-time task whose result later activations just probe.
    ##
    ## Deliberately NOT put on PATH, for the same reason the CI action
    ## gives: `Configure` records the perl that ran it as an absolute path
    ## (`$^X`) in the generated makefile, so nothing in the build needs
    ## `perl` on PATH, and prepending Strawberry's `perl\bin` would shadow
    ## Git's MSYS perl in every later bash step and put its MinGW runtime
    ## DLLs on the DLL search path of every later process; its `c\bin`
    ## would also shadow this dev env's own MinGW gcc and gmake.
    ##
    ## Updating the pin: the SAME release must be pinned here and in
    ## `.github/actions/setup-strawberry-perl/action.yml` — if the two
    ## diverge, CI and this dev env build the vendored OpenSSL under
    ## different perls.
    const StrawberryPerlVersion = "5.42.3.1"
    const StrawberryPerlUrl =
      "https://github.com/StrawberryPerl/Perl-Dist-Strawberry/releases/" &
      "download/SP_54231_64bit/strawberry-perl-5.42.3.1-64bit-portable.zip"
    const StrawberryPerlSha256 =
      "6a081a811781c30aca51dbc036afd93092af91e3297901f02c17043795a10690"
    const StrawberryPerlRoot = ".repro/diy-strawberry-perl"

    when defined(windows):
      block strawberryPerlProbe:
        let perlExe =
          projectRoot / StrawberryPerlRoot / "perl" / "bin" / "perl.exe"
        if fileExists(perlExe):
          setEnv "OPENSSL_SRC_PERL", perlExe
        else:
          diagnostic(
            "Strawberry Perl is not installed, so a Windows build that " &
            "reaches ah-local-db (e.g. `ah-cli`) will fail compiling " &
            "openssl-src's vendored OpenSSL: either immediately, " &
            "`Configure` under the ambient MSYS perl " &
            "(Can't locate Locale/Maketext/Simple.pm), or later under the " &
            "wrong perl. Run `repro run setup-strawberry-perl` once.",
            dedsWarning)

    ## One-time fetch, same reasoning as `setup-dendrite` /
    ## `setup-appium-windows` above: a network-touching step whose result is
    ## reused, which a dev env must not repeat at every shell. Uses the
    ## Windows-shipped bsdtar (`System32/tar.exe`) to extract the zip, same
    ## as `.github/actions/setup-strawberry-perl/action.yml` — Git's own
    ## GNU tar on PATH does not read zip archives.
    task("setup-strawberry-perl",
      "set -eu; " &
      "root='" & StrawberryPerlRoot & "'; " &
      "perl_exe=\"$root/perl/bin/perl.exe\"; " &
      "stamp=\"$root/.sha256\"; " &
      "sha='" & StrawberryPerlSha256 & "'; " &
      "if [ -f \"$perl_exe\" ] && [ -f \"$stamp\" ] && " &
      "[ \"$(cat \"$stamp\")\" = \"$sha\" ]; then " &
      "echo \"reusing Strawberry Perl at $root\"; " &
      "else " &
      "rm -rf \"$root\"; mkdir -p \"$root\"; " &
      "zip=\"$root/strawberry-perl.zip\"; " &
      "curl -fsSL --retry 3 -o \"$zip\" '" & StrawberryPerlUrl & "'; " &
      "echo \"$sha  $zip\" | sha256sum -c -; " &
      "tar_exe=/c/Windows/System32/tar.exe; " &
      "[ -x \"$tar_exe\" ] || tar_exe=tar; " &
      "\"$tar_exe\" -xf \"$zip\" -C \"$root\"; " &
      "rm -f \"$zip\"; " &
      "test -f \"$perl_exe\" || { echo 'Strawberry Perl zip did not " &
      "contain perl/bin/perl.exe' >&2; exit 1; }; " &
      "echo \"$sha\" > \"$stamp\"; " &
      "echo \"installed Strawberry Perl " & StrawberryPerlVersion &
      " into $root\"; " &
      "fi",
      description =
        "Install the pinned, hash-checked Strawberry Perl, exported as " &
        "OPENSSL_SRC_PERL for the vendored OpenSSL (SQLCipher) build")

    ## ``AH_DEV_MODE`` is deliberately not set here. It selects the
    ## checkout's per-worktree snapshots daemon, a test daemon, and every
    ## ``ah`` started from the dev env that is not a test must reach the
    ## production daemon. The test entry points select it themselves
    ## (``scripts/run-test-suite.sh``, the nextest resource-guard setup
    ## script, ``dev-bin/cargo``); see the note in ``nix/devshell.nix``.

    ## Disable Claude Code's self-updater inside the dev environment. The
    ## agents are provisioned at PINNED versions (their store realizations,
    ## and `.repro/agent-tools` for the npm ones); an agent that reaches out
    ## to upgrade itself out from under that pin defeats the reproducibility
    ## the pin exists for — upgrades belong to a catalog/lockfile refresh, not
    ## to the agent at run time. A store-realized `claude` prefix is read-only
    ## so the binary cannot overwrite itself anyway, but this stops the
    ## ATTEMPT (the network check and the writes into a user dir) rather than
    ## letting it fail quietly. `scripts/probe_agent_credential_reload.py`
    ## already sets this per-invocation; the dev env is where it belongs once.
    ## (Codex, Goose, OpenCode and Copilot each disable via their own
    ## mechanism or not at all; this variable is Claude Code's and is a no-op
    ## for an agent that does not read it.)
    setEnv "DISABLE_AUTOUPDATER", "1"

    ## ---------------------------------------------------------------
    ## The MSVC link half.
    ## ---------------------------------------------------------------
    ##
    ## Rust's ``x86_64-pc-windows-msvc`` target links with ``link.exe``, and
    ## a dev env that provisions rustc without it produces a failure that
    ## names the wrong thing. Git for Windows ships a POSIX ``link`` (the
    ## coreutils hard-link utility) in its ``usr/bin``, so on a host whose
    ## PATH carries msys ahead of Visual Studio, every crate's build script
    ## dies with::
    ##
    ##   /usr/bin/link: extra operand '...rcgu.o'
    ##
    ## — a coreutils usage error, from a program that is not a linker, about
    ## an object file. Putting the MSVC tools on PATH HERE, ahead of whatever
    ## the host had, is what stops that; leaving it to the ambient PATH makes
    ## the toolchain work or not depending on the order two unrelated
    ## installers happened to write.
    ##
    ## **Why this is located rather than fetched.** Every other entry in this
    ## file names a package and lets the catalog fetch it. The MSVC tools and
    ## the Windows SDK cannot work that way: Microsoft's licence does not
    ## permit redistribution, so there is no artifact to pin and nothing to
    ## publish to a shared cache. The dev env's job for this one component is
    ## therefore to LOCATE and VERIFY what the host was licensed to install,
    ## and to say so precisely when it is absent. The campaign's M1 carries
    ## this as an explicit exception rather than an omission.
    ##
    ## **Why the pins are read rather than copied.** The versions come from
    ## ``scripts/windows-devenv/toolchain-versions.env`` — the file this
    ## migration is retiring — through ``readDevEnvFile``, which registers
    ## the read as an evaluation input so the dev env re-derives when the pin
    ## changes. Copying the two numbers here would create a second place for
    ## them to be wrong while the first place still exists. When M9 reduces
    ## that file to its irreducible residue, these two pins are the residue.
    when defined(windows):
      const ToolchainPins = "scripts/windows-devenv/toolchain-versions.env"

      proc pinnedVersion(pins, key: string): string =
        ## The value of ``key`` in a ``KEY=VALUE`` pin file, or "" when the
        ## key is absent. Comment and blank lines are skipped, matching the
        ## reader the retired ``msvc-env.ps1`` used.
        for rawLine in pins.splitLines():
          let line = rawLine.strip()
          if line.len == 0 or line.startsWith("#"):
            continue
          let eq = line.find('=')
          if eq <= 0:
            continue
          if line[0 ..< eq].strip() == key:
            return line[eq + 1 .. ^1].strip()
        ""

      if not fileExists(ToolchainPins):
        diagnostic(
          "missing " & ToolchainPins & ", so the MSVC toolchain was not " &
          "resolved and linking Rust code will fail.", dedsWarning)
      else:
        let pins = readDevEnvFile(ToolchainPins)
        let vcToolsVersion = pinnedVersion(pins, "WINDOWS_VCTOOLS_VERSION")
        let sdkVersion = pinnedVersion(pins, "WINDOWS_SDK_VERSION")

        # The x64 host/target slice only. arm64 Windows is a real target for
        # this repo, but a cross slice that is declared and never exercised
        # is worse than one that is absent: it reports success on a host
        # where nothing verified it. Campaign M1 adds it with a runner.
        const TargetArch = "x64"

        # Visual Studio's install root is not discoverable from a registry
        # value that survives side-by-side installs, which is why Microsoft
        # ships `vswhere.exe` — and why the retired `msvc-env.ps1` shelled
        # out to it. A
        # dev-env provider deliberately does NOT spawn a process to find out
        # about its own environment: that is ambient execution, it is
        # unmonitored, and it would make every activation pay for it. The
        # default install layout is stable and the pinned toolset version
        # discriminates it, so probing the documented locations answers the
        # same question without running anything.
        var vcRoot = ""
        for programFiles in ["C:/Program Files", "C:/Program Files (x86)",
                            "D:/Program Files", "D:/Program Files (x86)"]:
          let vsBase = programFiles / "Microsoft Visual Studio"
          if dirExists(vsBase):
            for kindYear, yearPath in walkDir(vsBase):
              if kindYear == pcDir:
                for kindEdition, editionPath in walkDir(yearPath):
                  if kindEdition == pcDir:
                    let candidate = editionPath / "VC" / "Tools" / "MSVC" / vcToolsVersion
                    if dirExists(candidate / "bin" / ("Host" & TargetArch) / TargetArch):
                      vcRoot = candidate
                      break
                if vcRoot.len > 0:
                  break
          if vcRoot.len > 0:
            break

        if vcRoot.len == 0:
          # If the exact pinned version is not found (e.g. runner image has an
          # updated patch version of MSVC Tools, or VS 2026 / other VS release),
          # probe for the newest MSVC toolset installed under any Visual Studio.
          var bestCandidate = ""
          for programFiles in ["C:/Program Files", "C:/Program Files (x86)",
                              "D:/Program Files", "D:/Program Files (x86)"]:
            let vsBase = programFiles / "Microsoft Visual Studio"
            if dirExists(vsBase):
              for kindYear, yearPath in walkDir(vsBase):
                if kindYear == pcDir:
                  for kindEdition, editionPath in walkDir(yearPath):
                    if kindEdition == pcDir:
                      let msvcBase = editionPath / "VC" / "Tools" / "MSVC"
                      if dirExists(msvcBase):
                        for kindTool, toolsetPath in walkDir(msvcBase):
                          if kindTool == pcDir and dirExists(toolsetPath / "bin" / ("Host" & TargetArch) / TargetArch):
                            let candidateVer = splitPath(toolsetPath).tail
                            if bestCandidate.len == 0 or cmp(candidateVer, splitPath(bestCandidate).tail) > 0:
                              bestCandidate = toolsetPath
          if bestCandidate.len > 0:
            vcRoot = bestCandidate

        if vcRoot.len == 0:
          # As an ultimate fallback, query vswhere if present to find any non-standard install root.
          for vswhereExe in [
            "C:/Program Files (x86)/Microsoft Visual Studio/Installer/vswhere.exe",
            "C:/Program Files/Microsoft Visual Studio/Installer/vswhere.exe",
            "D:/Program Files (x86)/Microsoft Visual Studio/Installer/vswhere.exe",
            "D:/Program Files/Microsoft Visual Studio/Installer/vswhere.exe"
          ]:
            if fileExists(vswhereExe):
              try:
                let (output, exitCode) = execCmdEx(quoteShell(vswhereExe) &
                  " -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath")
                if exitCode == 0 and output.strip.len > 0:
                  let vsInstall = output.strip
                  let msvcBase = vsInstall / "VC" / "Tools" / "MSVC"
                  if dirExists(msvcBase):
                    var bestCandidate = ""
                    for kindTool, toolsetPath in walkDir(msvcBase):
                      if kindTool == pcDir and dirExists(toolsetPath / "bin" / ("Host" & TargetArch) / TargetArch):
                        let candidateVer = splitPath(toolsetPath).tail
                        if bestCandidate.len == 0 or cmp(candidateVer, splitPath(bestCandidate).tail) > 0:
                          bestCandidate = toolsetPath
                    if bestCandidate.len > 0:
                      vcRoot = bestCandidate
                      break
              except CatchableError:
                discard

        var sdkRoot = "C:/Program Files (x86)" / "Windows Kits" / "10"
        if not dirExists(sdkRoot):
          for pf in ["C:/Program Files (x86)", "C:/Program Files", "D:/Program Files (x86)", "D:/Program Files"]:
            for kitVer in ["10", "11"]:
              if dirExists(pf / "Windows Kits" / kitVer):
                sdkRoot = pf / "Windows Kits" / kitVer
                break
            if dirExists(sdkRoot):
              break

        var sdkInclude = sdkRoot / "Include" / sdkVersion
        var sdkLib = sdkRoot / "Lib" / sdkVersion

        if not dirExists(sdkInclude) or not dirExists(sdkLib):
          # If the exact pinned SDK version is not installed, probe for the
          # highest installed Windows 10/11 SDK version.
          let includeBase = sdkRoot / "Include"
          if dirExists(includeBase):
            var bestVer = ""
            for kind, path in walkDir(includeBase):
              let ver = splitPath(path).tail
              if kind == pcDir and dirExists(sdkRoot / "Lib" / ver / "ucrt" / TargetArch):
                if bestVer.len == 0 or cmp(ver, bestVer) > 0:
                  bestVer = ver
            if bestVer.len > 0:
              sdkInclude = sdkRoot / "Include" / bestVer
              sdkLib = sdkRoot / "Lib" / bestVer

        if vcRoot.len == 0:
          diagnostic(
            "no Visual Studio installation carries MSVC tools (looked for " &
            vcToolsVersion & " or any valid MSVC toolset), so `cargo build` will fail at the link " &
            "step. Install the \"Desktop development with C++\" workload " &
            "(or the standalone Build Tools). " &
            "This is the one component the dev env locates instead of " &
            "fetching: Microsoft does not permit redistributing it.",
            dedsWarning)
        elif not dirExists(sdkInclude) or not dirExists(sdkLib):
          diagnostic(
            "Windows SDK (looked for " & sdkVersion & " or any valid SDK) is not installed under " &
            sdkRoot & ", so `cargo build` will fail at the link step even " &
            "though MSVC was found. Add the SDK " &
            "component to the Visual Studio installation.", dedsWarning)
        else:
          if splitPath(vcRoot).tail != vcToolsVersion:
            diagnostic(
              "exact MSVC tools version " & vcToolsVersion & " not found; using installed toolset " &
              splitPath(vcRoot).tail, dedsInfo)
          if splitPath(sdkInclude).tail != sdkVersion:
            diagnostic(
              "exact Windows SDK version " & sdkVersion & " not found; using installed SDK " &
              splitPath(sdkInclude).tail, dedsInfo)
          # PATH: the host/target toolset bin dir carries cl.exe, link.exe
          # and the toolset DLLs they load. Prepended, so it wins over the
          # msys `link` described above.
          prependPath "PATH", vcRoot / "bin" / ("Host" & TargetArch) /
            TargetArch

          # INCLUDE / LIB are how cl.exe and link.exe find the CRT and the
          # SDK; `cc`-style `-I` / `-L` flags do not reach them, because the
          # crates that need these are driven by rustc's own linker
          # invocation rather than by a build system this file can flag.
          setPathList "INCLUDE", [
            vcRoot / "include",
            sdkInclude / "ucrt",
            sdkInclude / "um",
            sdkInclude / "shared",
            sdkInclude / "winrt",
            sdkInclude / "cppwinrt"
          ]
          setPathList "LIB", [
            vcRoot / "lib" / TargetArch,
            sdkLib / "ucrt" / TargetArch,
            sdkLib / "um" / TargetArch
          ]

          # CC / CXX name the compiler that `cc`-style build scripts invoke.
          # Set to the bare program name rather than an absolute path,
          # because the MSVC driver must be spawned with the INCLUDE and LIB
          # above in its environment — resolving it off PATH keeps the two
          # halves together, and PATH already carries the toolset bin dir.
          #
          # On x64 that is `cl.exe`. env.ps1 selects `clang-cl.exe` for the
          # arm64 slice instead, because aws-lc-sys needs clang to build its
          # ARM assembly sources; that arm64 branch is not reproduced here
          # for the same reason the arm64 toolchain slice is not — nothing
          # exercises it yet, and an unexercised cross branch reports success
          # on a host where nothing verified it.
          setEnv "CC", "cl.exe"
          setEnv "CXX", "cl.exe"

    ## The commercial platform workspace is a SEPARATE Cargo workspace inside
    ## the ``platform/`` submodule — invisible to ``--workspace``, so
    ## ``just test-platform`` has to be told where it is.
    ## ``scripts/nix-env.sh`` probes for ``platform/crates`` and exports this;
    ## the probe belongs here, where a missing submodule is reported once
    ## rather than silently skipping the second test leg.
    if fileExists("platform/Cargo.toml"):
      setEnv "AH_PLATFORM_DIR", "platform"
    else:
      diagnostic(
        "platform/ submodule is not checked out, so `just test-platform` " &
        "will skip the commercial workspace. Run " &
        "`git submodule update --init --remote platform` to populate it.",
        dedsWarning)


  # The local CLI is a source-built executable export. The producer owns Cargo
  # flags, its pinned development environment, and the published artifact.
  executable ah:
    name: "ah"

  build:
    # Nix activation and Cargo's mutable registry/target caches cross the
    # monitor boundary. Do not assert complete cache evidence for this opaque
    # action. Cargo still validates every input and reuses unchanged crates.
    let cli = harborBuildPython(
      script = "scripts/build-cli-repro.py",
      actionId = "agent-harbor.cli",
      extraInputs = @["Cargo.toml", "Cargo.lock", "Justfile", "flake.nix", "flake.lock"],
      extraOutputs = @[(when defined(windows): "build/bin/ah.exe" else: "build/bin/ah")],
      cacheable = false)
    discard collect("cli", @[cli])
