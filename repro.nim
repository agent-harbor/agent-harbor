## Agent Harbor project file — the Reprobuild dev environment.
##
## This file is the first landing of
## ``specs/Public/Reprobuild-Dev-Environment.milestones.org`` M0. Its job is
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
## at versions this repo already agrees with:
##
##   | selector | stdlib pin | ``toolchain-versions.env`` |
##   |----------|------------|----------------------------|
##   | rustc / cargo / rustfmt | 1.92.0 | ``RUST_VERSION=1.92.0`` |
##   | python3  | 3.12.10    | ``PYTHON_VERSION=3.12.10`` |
##   | just     | 1.51.0     | ``JUST_VERSION=1.46.0`` (catalog ahead) |
##   | node     | 20.18.0    | ``DIY_NODE_VERSION`` (catalog behind) |
##
## The remaining floor — ``clippy``, ``cargo-nextest``, the MSVC link half,
## ``yarn``, ``uv`` at the pinned version, the lint tier, PostgreSQL, WinFsp,
## and the ten coding-agent CLIs — is M1 through M7 of the campaign. Until
## those land this file does NOT claim to build the repo; ``env.ps1`` and the
## flake remain the supported paths and are untouched.
##
## **No ``build:`` block yet, deliberately.** Agent Harbor's build is a
## Cargo workspace plus a yarn PnP tree plus an Electron packaging step, all
## driven from a 7142-line ``Justfile``. Modelling that as engine edges is a
## separate question from provisioning the tools it needs, and doing both at
## once would make the provisioning change impossible to review. M0 provides
## the environment; the Justfile keeps driving the work inside it.

import std/os
import repro_project_dsl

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
    ## The Rust floor. ``rustc`` / ``cargo`` / ``rustfmt`` are one upstream
    ## distribution (``rust-1.92.0-x86_64-pc-windows-msvc.tar.xz``) split
    ## into three package interfaces, so naming all three costs one fetch.
    ##
    ## ``clippy`` and ``cargo-nextest`` are deliberately ABSENT: the stdlib
    ## carries no Windows realization for either, and naming a selector the
    ## resolver cannot satisfy fails the whole activation rather than
    ## degrading. They are M1's first deliverable.
    "rustc >=1.92"
    "cargo >=1.92"
    "rustfmt >=1.92"

    ## ``scripts/parse-test-results.py`` and ``bench/ah_bench.py`` are
    ## invoked directly by Justfile recipes.
    "python3 >=3.12"

    ## The Justfile itself. Recipes run inside the activated environment,
    ## so ``just`` has to come from it too.
    "just >=1"

  devEnv:
    ## ``AH_DEV_MODE`` selects the worktree-isolated daemon paths. The nix
    ## dev shell exports it from its ``shellHook`` and ``scripts/nix-env.sh``
    ## re-exports it for direnv caches that predate that hook; the dev env is
    ## the single place it belongs.
    setEnv "AH_DEV_MODE", "1"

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
