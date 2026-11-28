# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Shared resolver for the relocated Cargo target ROOT.
#
# Source this file (`. scripts/lib/cargo-target-root.sh`) to get:
#
#   ah_cargo_target_root [override]   print the cargo-target root, or fail
#   ah_cargo_target_root_is_sane DIR  true when DIR is shaped like that root
#   ah_workspace_id PATH              the <workspace-id> the dev shell gives PATH
#   target_dir_is_idle DIR DAYS       nothing Cargo writes in DIR is < DAYS old
#   ah_target_dir_last_write DIR      epoch of the newest write Cargo left in DIR
#
# WHY THIS IS SHARED
# ------------------
# `nix/devshell.nix` moves Cargo's build output out of the worktree to
# `${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<workspace-id>`, where
# <workspace-id> is the first 16 hex of the sha256 of the canonical checkout
# path. Three tools resolve that ROOT — the directory holding every workspace's
# target dir — and they must agree EXACTLY, because two delete recursively
# inside it and the third decides from it whether a process is a stray test
# binary:
#
#   * scripts/sweep-cargo-target.sh      (prunes incremental sessions)
#   * scripts/sweep-cargo-target-lru.sh  (evicts whole target dirs, LRU)
#   * scripts/reap-orphan-test-binaries.sh (reports/kills stray test binaries)
#
# A copy of this resolution that drifts between them is not a cosmetic bug:
# a root resolved one directory too high turns `--orphans` into a sweep of
# `~/.cache/ah`, and a root resolved too narrowly makes the reaper blind to
# every checkout but one. Hence one definition, sourced.
#
# `scripts/prune-cargo-target-units.sh` deletes inside ONE target dir and does
# not resolve the root; it uses `ah_cargo_target_root_is_sane` on the target
# dir's parent, so it refuses exactly the trees the sweeps above refuse.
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

# First 16 hex of the sha256 of a string, matching the workspace-id scheme in
# nix/devshell.nix. macOS ships `shasum`; the Nix dev shell and Linux hosts
# ship `sha256sum`. Accept either so the scripts also work outside the shell.
ah_workspace_id() {
  local value="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s' "$value" | sha256sum | cut -c1-16
  else
    printf '%s' "$value" | shasum -a 256 | cut -c1-16
  fi
}

# How recently a target dir was BUILT, which is not its own mtime.
#
# The target dir's OWN mtime is not a usable idle signal, and that is measured
# rather than assumed: on the host this was written for, the actively built
# `f29b3676d3d00311` target dir had an mtime two days stale while its
# `debug/deps` had been written eight minutes earlier. A directory's mtime only
# moves when an entry is added or removed directly inside it, and a target
# dir's top-level entries (`debug/`, `release/`, `CACHEDIR.TAG`,
# `.rustc_info.json`, ...) stop changing after the first few builds. Trusting
# it would classify a checkout that is built every day as idle and delete
# hundreds of GB of live artifacts.
#
# Depth 2 reaches the paths Cargo rewrites on every build (`.rustc_info.json`,
# `<profile>/deps`, `<profile>/.fingerprint`, `<profile>/incremental`, and
# their `<target-triple>/<profile>/...` equivalents) while stopping before
# their contents, so it costs a few hundred stat calls rather than a walk of
# millions of files (measured: 301 entries, 6 ms, on a 20 GB target dir).
#
# Both functions below read the same set; they differ only in the question.
AH_TARGET_DIR_RECENCY_DEPTH=2

# True when nothing at or just below $1 has been written within the last $2 days.
target_dir_is_idle() {
  local dir="$1" days="$2"
  [[ -z "$(find "$dir" -maxdepth "$AH_TARGET_DIR_RECENCY_DEPTH" -mtime "-$days" -print 2>/dev/null)" ]]
}

# Print the epoch second of the newest write in that same set, or 0 when
# nothing could be read. The LRU sweep ranks target dirs by this. GNU find's
# -printf; the only caller is Linux-only.
ah_target_dir_last_write() {
  find "$1" -maxdepth "$AH_TARGET_DIR_RECENCY_DEPTH" -printf '%T@\n' 2>/dev/null |
    awk 'BEGIN { newest = 0 } { t = int($1); if (t > newest) newest = t } END { printf "%d\n", newest }'
}
