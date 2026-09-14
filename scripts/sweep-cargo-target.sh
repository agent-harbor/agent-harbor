#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Reclaim disk space in the relocated Cargo target directories.
#
# WHY THIS EXISTS
# ---------------
# `nix/devshell.nix` moves Cargo's build output out of the worktree to
# `${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<workspace-id>`, where
# <workspace-id> is the first 16 hex of the sha256 of the canonical checkout
# path. Nothing has ever pruned those directories:
#
#   * `just clean` runs `git clean` inside the worktree, which no longer
#     contains the artifacts;
#   * `just free-disk-space` runs `cargo clean`, which deletes the *entire*
#     target dir for the checkout you happen to be standing in — correct but
#     indiscriminate, and useless for the checkout you are NOT standing in;
#   * nothing at all removes the directory belonging to a checkout that has
#     since been deleted.
#
# The result observed in practice is a target root that grows into the
# hundreds of GB and then fails the host with ENOSPC, which surfaces as
# corrupt build artifacts rather than as a disk error (see the disk-space
# pre-flight in scripts/run-test-suite.sh). Reclaiming it has been an
# improvised `rm -rf`; this script makes it a documented, bounded operation.
#
# WHAT IT REMOVES
# ---------------
#   1. Finalized incremental-compilation session directories older than
#      --max-age-hours (default 24). These are pure cache: Cargo recreates
#      them on the next build, at the cost of a cold incremental start.
#      Sessions still being written (rustc's `-working` suffix) are never
#      touched, so this is safe to run while other builds are in flight.
#   2. With --orphans: whole `<workspace-id>` directories that belong to no
#      checkout this script can see AND have not been written to for
#      --orphan-age-days (default 14). The age requirement is what makes this
#      safe: this script can only enumerate worktrees reachable from the
#      current repository, so an unrelated checkout elsewhere on the host is
#      invisible to it and must be protected by something other than the
#      ownership test. Because that age test is load-bearing, it is measured
#      against paths Cargo actually writes on every build rather than against
#      the target dir's own mtime -- see `target_dir_is_idle`.
#
# It never deletes anything outside the cargo-target root, and never deletes
# the `deps/`, `build/` or `release/` artifacts of a live checkout: staleness
# there cannot be inferred from mtime, because a dependency that has not
# changed in months has a months-old `.rlib` that every build still links.
# `scripts/sweep-cargo-deps.sh` (`just sweep-cargo-deps`) does that job
# properly, by reading Cargo's fingerprints instead of guessing from
# timestamps; `cargo clean` remains the indiscriminate option. The two sweeps
# have disjoint blast radii — cargo-sweep skips `incremental/` entirely,
# and this script touches nothing else.
#
# Usage:
#   scripts/sweep-cargo-target.sh [options]
#
# Options:
#   --max-age-hours=N   Prune incremental sessions last written more than N
#                       hours ago (default 24). N=0 prunes every finalized
#                       session; only do that when no build is running.
#   --orphans           Also remove target dirs with no reachable owning
#                       checkout (see --orphan-age-days).
#   --orphan-age-days=N Minimum idle age for orphan removal (default 14).
#   --dry-run           Report what would be removed and remove nothing.
#   --root=PATH         Override the cargo-target root. Intended for tests.
#   -h, --help          Show this help.

set -euo pipefail

max_age_hours=24
orphan_age_days=14
prune_orphans=0
dry_run=0
root_override=""

usage() {
  cat <<'EOF'
Reclaim disk space in the relocated Cargo target directories.

Usage: scripts/sweep-cargo-target.sh [options]

  --max-age-hours=N   Prune incremental-compilation sessions last written more
                      than N hours ago (default 24). N=0 prunes every finalized
                      session; only do that when no build is running.
  --orphans           Also remove whole target dirs with no reachable owning
                      checkout that have been idle for --orphan-age-days.
  --orphan-age-days=N Minimum idle age for orphan removal (default 14).
  --dry-run           Report what would be removed and remove nothing.
  --root=PATH         Override the cargo-target root. Intended for tests.
  -h, --help          Show this help.

See the comment block at the top of this script for what it deliberately does
NOT remove, and why.
EOF
}

for arg in "$@"; do
  case "$arg" in
  --max-age-hours=*) max_age_hours="${arg#*=}" ;;
  --orphan-age-days=*) orphan_age_days="${arg#*=}" ;;
  --orphans) prune_orphans=1 ;;
  --dry-run) dry_run=1 ;;
  --root=*) root_override="${arg#*=}" ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    echo "ERROR: unknown argument: $arg (try --help)" >&2
    exit 2
    ;;
  esac
done

if [[ ! "$max_age_hours" =~ ^[0-9]+$ ]]; then
  echo "ERROR: --max-age-hours must be a whole number of hours; got \"$max_age_hours\"" >&2
  exit 2
fi
if [[ ! "$orphan_age_days" =~ ^[0-9]+$ ]]; then
  echo "ERROR: --orphan-age-days must be a whole number of days; got \"$orphan_age_days\"" >&2
  exit 2
fi

# ── Locate the cargo-target root ──────────────────────────────────────────
# Prefer the parent of the active CARGO_TARGET_DIR so the script follows a
# relocated or overridden dir rather than assuming the default layout, but
# only when that dir actually sits under a `cargo-target` parent — a developer
# who pointed CARGO_TARGET_DIR at an in-tree `target/` must not have this
# script start sweeping the tree's parent directory.
if [[ -n "$root_override" ]]; then
  target_root="$root_override"
elif [[ -n "${CARGO_TARGET_DIR:-}" && "$(basename "$(dirname "$CARGO_TARGET_DIR")")" == "cargo-target" ]]; then
  target_root="$(dirname "$CARGO_TARGET_DIR")"
else
  target_root="${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target"
fi

if [[ ! -d "$target_root" ]]; then
  echo "sweep-cargo-target: nothing to do; $target_root does not exist"
  exit 0
fi

# Refuse to operate on a root that is not shaped like the one this script
# documents. Everything below removes directories recursively, so a mistyped
# --root must not be able to reach anything else. This check deliberately
# applies to --root as well: --root exists so tests can point the sweep at a
# fixture, and a fixture can just as easily be named `cargo-target`. Exempting
# it would make `--root=$HOME --orphans` a one-typo catastrophe for no gain.
if [[ "$(basename "$target_root")" != "cargo-target" ]]; then
  echo "ERROR: refusing to sweep $target_root: not a cargo-target root" >&2
  exit 2
fi

# ── Helpers ───────────────────────────────────────────────────────────────
# Size of a path in MiB, or 0 when it cannot be read. `du -sk` is portable
# across macOS and GNU coreutils; `du -sm` is not guaranteed to be.
size_mib() {
  # The END block guarantees an integer even when `du` printed nothing, so
  # callers can use the result in arithmetic and in messages unconditionally.
  du -sk "$1" 2>/dev/null |
    awk 'NR == 1 { mib = int($1 / 1024) } END { printf "%d\n", mib }'
}

# First 16 hex of the sha256 of a string, matching the workspace-id scheme in
# nix/devshell.nix. macOS ships `shasum`; the Nix dev shell and Linux hosts
# ship `sha256sum`. Accept either so the script also works outside the shell.
workspace_id() {
  local value="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s' "$value" | sha256sum | cut -c1-16
  else
    printf '%s' "$value" | shasum -a 256 | cut -c1-16
  fi
}

# True when nothing at or just below $1 has been written within the last $2 days.
#
# The target dir's OWN mtime is not a usable idle signal, and that is measured
# rather than assumed: on the host this script was written for, the actively
# built `f29b3676d3d00311` target dir had an mtime two days stale while its
# `debug/deps` had been written eight minutes earlier. A directory's mtime only
# moves when an entry is added or removed directly inside it, and a target
# dir's top-level entries (`debug/`, `release/`, `CACHEDIR.TAG`,
# `.rustc_info.json`, ...) stop changing after the first few builds. Trusting
# it would classify a checkout that is built every day as idle and delete
# hundreds of GB of live artifacts -- the exact destructive outcome
# --orphan-age-days exists to prevent.
#
# Depth 2 reaches the paths Cargo rewrites on every build (`.rustc_info.json`,
# `<profile>/deps`, `<profile>/.fingerprint`, `<profile>/incremental`, and
# their `<target-triple>/<profile>/...` equivalents) while stopping before
# their contents, so it costs a few hundred stat calls rather than a walk of
# millions of files.
target_dir_is_idle() {
  local dir="$1" days="$2"
  [[ -z "$(find "$dir" -maxdepth 2 -mtime "-$days" -print 2>/dev/null)" ]]
}

freed_mib=0
removed_count=0

remove_path() {
  local path="$1" reason="$2" mib
  mib="$(size_mib "$path")"
  if ((dry_run)); then
    echo "  would remove ${mib}MiB  $reason  $path"
  else
    rm -rf "$path"
    echo "  removed ${mib}MiB  $reason  $path"
  fi
  freed_mib=$((freed_mib + mib))
  removed_count=$((removed_count + 1))
}

# ── Enumerate the checkouts that own a target dir ─────────────────────────
live_ids=""
if repo_root="$(git rev-parse --show-toplevel 2>/dev/null)"; then
  # `git worktree list` reports every worktree of this repository, including
  # the main one. Canonicalize each path the same way the devshell hook does
  # (`pwd -P`), because the hash is salted with the resolved path.
  while IFS= read -r worktree; do
    [[ -n "$worktree" ]] || continue
    canonical="$(cd "$worktree" 2>/dev/null && pwd -P)" || continue
    live_ids="$live_ids $(workspace_id "$canonical")"
  done < <(git -C "$repo_root" worktree list --porcelain 2>/dev/null |
    awk '/^worktree /{ print substr($0, 10) }')
fi

# Enumerating zero owners means the ownership test did not work -- the script
# was run outside a checkout, or `git worktree list` failed -- not that every
# target dir on the host is unowned. Without this, running the sweep from `/`
# turns `--orphans` into "delete every target dir", which was reproducible
# before this guard existed.
if ((prune_orphans)) && [[ -z "${live_ids// /}" ]]; then
  cat >&2 <<'EOF'
ERROR: --orphans refused: no checkout that could own a target dir was found.

  Zero owners means the ownership test is broken, not that every target dir is
  an orphan. Run this from inside a checkout of the repository whose target
  dirs you mean to sweep; `git worktree list` there is what supplies the
  ownership set.

  Re-run without --orphans to prune incremental caches only.
EOF
  exit 2
fi

echo "sweep-cargo-target: root=$target_root"
echo "sweep-cargo-target: incremental sessions older than ${max_age_hours}h will be pruned"
if ((prune_orphans)); then
  echo "sweep-cargo-target: orphan target dirs idle for ${orphan_age_days}d will be removed"
fi
if ((dry_run)); then
  echo "sweep-cargo-target: DRY RUN — nothing will be deleted"
fi

# nullglob makes the `*-working` live-session probe below collapse to an empty
# array instead of a literal unmatched pattern, so it must be set before the
# loop rather than alongside it.
shopt -s nullglob
cutoff_minutes=$((max_age_hours * 60))
for target_dir in "$target_root"/*; do
  [[ -d "$target_dir" ]] || continue
  id="$(basename "$target_dir")"
  # Deliberately NOT `du -sk "$target_dir"` for reporting: these roots reach
  # hundreds of GB across millions of files, and a full walk of one just to
  # print a headline number costs minutes before anything is reclaimed. Sizes
  # are measured only for paths actually being removed.

  if ((prune_orphans)) && [[ " $live_ids " != *" $id "* ]]; then
    if target_dir_is_idle "$target_dir" "$orphan_age_days"; then
      echo "$id: orphaned, idle >= ${orphan_age_days}d"
      remove_path "$target_dir" "orphan"
      continue
    fi
    echo "$id: no reachable owning checkout, but written within ${orphan_age_days}d — keeping"
  fi

  echo "$id: pruning incremental sessions"
  for incremental_root in "$target_dir"/debug/incremental "$target_dir"/release/incremental; do
    [[ -d "$incremental_root" ]] || continue
    # Cargo's incremental cache is TWO levels deep, and getting the level wrong
    # is the difference between a cache sweep and a corrupted build:
    #
    #   <profile>/incremental/<crate>-<hash>/         <- per-crate directory
    #       s-<time>-<rand>-working/                  <- session rustc is writing NOW
    #       s-<time>-<rand>-<svh>/                    <- finalized session
    #       s-<time>-<rand>.lock
    #
    # The `-working` suffix that marks a live session therefore only ever
    # appears on a level-2 entry. Testing for it against the level-1 names --
    # which are always `<crate>-<hash>` and can never end in `-working` -- is a
    # guard that cannot fire, and the level-1 directory it would then delete
    # takes the live session down with it. Reproduced before this was fixed:
    # `--max-age-hours=0` (the setting this repo's own disk pre-flight message
    # recommends) removed a crate directory containing a live `-working`
    # session.
    while IFS= read -r crate_dir; do
      [[ -n "$crate_dir" ]] || continue
      # A crate directory holding an in-progress session belongs to a build
      # running right now. Skip the whole directory rather than pruning around
      # the live session: rustc also holds the sibling `.lock`, and the next
      # sweep collects it once that build finishes.
      live_sessions=("$crate_dir"/*-working)
      if ((${#live_sessions[@]} > 0)); then
        continue
      fi
      # Unlike the target root's mtime, a crate directory's mtime IS a faithful
      # "last compiled" stamp: every session creation and every finalizing
      # rename adds or removes an entry directly inside it.
      if [[ -n "$(find "$crate_dir" -maxdepth 0 -mmin "+$cutoff_minutes" -print 2>/dev/null)" ]]; then
        remove_path "$crate_dir" "incremental"
        continue
      fi
      # Recently built, but a crate accumulates one finalized session per
      # distinct compilation, and the older ones will never be read again.
      while IFS= read -r session; do
        [[ -n "$session" ]] || continue
        case "$(basename "$session")" in
        *-working) continue ;;
        esac
        remove_path "$session" "incremental-session"
      done < <(find "$crate_dir" -mindepth 1 -maxdepth 1 -type d \
        -mmin "+$cutoff_minutes" 2>/dev/null)
    done < <(find "$incremental_root" -mindepth 1 -maxdepth 1 -type d 2>/dev/null)
  done
done

if ((dry_run)); then
  outcome="reclaimable"
else
  outcome="reclaimed"
fi
echo "sweep-cargo-target: ${removed_count} path(s), $((freed_mib / 1024))GiB (${freed_mib}MiB) $outcome"
