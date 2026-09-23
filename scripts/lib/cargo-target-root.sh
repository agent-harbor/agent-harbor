# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Shared resolver for the relocated Cargo target ROOT.
#
# Source this file (`. scripts/lib/cargo-target-root.sh`) to get:
#
#   ah_cargo_target_root [override]   print the cargo-target root, or fail
#   ah_cargo_target_root_is_sane DIR  true when DIR is shaped like that root
#
# WHY THIS IS SHARED
# ------------------
# `nix/devshell.nix` moves Cargo's build output out of the worktree to
# `${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<workspace-id>`, where
# <workspace-id> is the first 16 hex of the sha256 of the canonical checkout
# path. Two tools resolve that ROOT — the directory holding every workspace's
# target dir — and they must agree EXACTLY, because one deletes recursively
# inside it and the other decides from it whether a process is a stray test
# binary:
#
#   * scripts/sweep-cargo-target.sh      (prunes incremental sessions)
#   * scripts/reap-orphan-test-binaries.sh (reports/kills stray test binaries)
#
# A copy of this resolution that drifts between them is not a cosmetic bug:
# a root resolved one directory too high turns `--orphans` into a sweep of
# `~/.cache/ah`, and a root resolved too narrowly makes the reaper blind to
# every checkout but one. Hence one definition, sourced.
#
# `scripts/sweep-cargo-deps.sh` also deletes inside this tree, but it is NOT a
# consumer of this library and must not become one by reflex: it works on ONE
# workspace's target dir (`${CARGO_TARGET_DIR:-$repo_root/target}`), a level
# below the root, and has no reason to know the root exists.

# Print the cargo-target root on stdout, or return non-zero with a message on
# stderr. Resolution order:
#
#   1. $1, when non-empty  — an explicit --root, intended for tests.
#   2. The parent of $CARGO_TARGET_DIR, but ONLY when that parent is itself
#      named `cargo-target`. A developer who pointed CARGO_TARGET_DIR at an
#      in-tree `target/` must not have these tools start operating on the
#      tree's parent directory.
#   3. The documented default location.
ah_cargo_target_root() {
  local override="${1:-}"

  if [[ -n "$override" ]]; then
    printf '%s\n' "$override"
    return 0
  fi

  if [[ -n "${CARGO_TARGET_DIR:-}" ]] &&
    [[ "$(basename "$(dirname "$CARGO_TARGET_DIR")")" == "cargo-target" ]]; then
    printf '%s\n' "$(dirname "$CARGO_TARGET_DIR")"
    return 0
  fi

  printf '%s\n' "${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target"
}

# True when $1 is shaped like the root this library documents.
#
# Callers that delete must gate on this. It deliberately applies to an
# explicit --root as well: --root exists so tests can point a sweep at a
# fixture, and a fixture can just as easily be named `cargo-target`. Exempting
# it would make `--root=$HOME --orphans` a one-typo catastrophe for no gain.
ah_cargo_target_root_is_sane() {
  [[ "$(basename "${1:-}")" == "cargo-target" ]]
}
