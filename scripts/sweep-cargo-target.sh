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
#   3. Finalized incremental sessions of ANY age, plus abandoned `-working`
#      sessions, when --free-floor-gb says the volume is under pressure. See
#      "THE 24-HOUR BLIND SPOT" below for why age has to stop being the gate
#      at exactly that moment.
#
# THE 24-HOUR BLIND SPOT
# ----------------------
# The 24h default spares precisely the sessions a just-finished run wrote --
# which is the case where you most need the space. Measured on this host: a
# `--orphans --dry-run` reported 0 GB reclaimable while the root held 289 GB,
# because every session had been written that day.
#
# Reaching for `--max-age-hours=0` by hand requires knowing that the default is
# the problem, at the moment you are least likely to work it out. So
# `--free-floor-gb=N` makes the escalation automatic: below N GiB free on the
# volume holding the root, the age gate drops to zero and abandoned working
# sessions are collected too. The cost of being wrong is a cold incremental
# start; the cost of the default being right-but-useless is a failed suite.
#
# ABANDONED `-working` SESSIONS
# -----------------------------
# A crate directory holding an `s-*-working` session is skipped entirely,
# because rustc is writing it. But a `-working` session is only removed by the
# rustc that created it, so a killed or crashed build leaves one behind
# forever -- and it then shields that crate's finalized sessions from every
# future sweep, permanently. Measured on this host: three abandoned `-working`
# sessions, 6.5 hours old, with no rustc process alive anywhere.
#
# `--working-age-hours` (default 12) distinguishes the two. A live rustc adds
# entries to its working session throughout a compilation, so the directory's
# mtime tracks the build; no single compilation unit in this workspace runs for
# hours. Only sessions older than that are collected, and collecting one
# un-shields its crate directory for the rest of the same sweep.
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
#   --free-floor-gb=N   When the volume holding the root has fewer than N GiB
#                       free, escalate: --max-age-hours becomes 0 and abandoned
#                       working sessions are collected. Off by default.
#   --working-age-hours=N
#                       Treat an `s-*-working` session older than N hours as
#                       abandoned (default 12). Only consulted when the
#                       --free-floor-gb escalation fires.
#   --owned-only        Touch only the target dirs whose owning checkout this
#                       script can actually see. The inverse of --orphans, and
#                       the flag to use on a host that carries sibling clones:
#                       it makes the sweep unable to reach a directory whose
#                       owner it merely failed to find.
#   --orphans           Also remove target dirs with no reachable owning
#                       checkout (see --orphan-age-days). READ THE WARNING in
#                       docs/contributors/Cargo-Target-Disk-Policy.md first:
#                       a checkout that is not a worktree of THIS repository is
#                       invisible to the ownership test.
#   --orphan-age-days=N Minimum idle age for orphan removal (default 14).
#   --dry-run           Report what would be removed and remove nothing.
#   --root=PATH         Override the cargo-target root. Intended for tests.
#   -h, --help          Show this help.

set -euo pipefail

max_age_hours=24
orphan_age_days=14
working_age_hours=12
free_floor_gb=0
prune_orphans=0
owned_only=0
dry_run=0
root_override=""

usage() {
  cat <<'EOF'
Reclaim disk space in the relocated Cargo target directories.

Usage: scripts/sweep-cargo-target.sh [options]

  --max-age-hours=N   Prune incremental-compilation sessions last written more
                      than N hours ago (default 24). N=0 prunes every finalized
                      session; only do that when no build is running.
  --free-floor-gb=N   Escalate when the volume holding the root has fewer than
                      N GiB free: --max-age-hours becomes 0 and abandoned
                      working sessions are collected. Off (0) by default. This
                      is what makes the sweep useful right after a run, when
                      the 24h default would spare everything.
  --working-age-hours=N
                      An `s-*-working` session older than N hours is treated as
                      abandoned by a killed build rather than live (default
                      12). Only consulted once --free-floor-gb has fired.
  --owned-only        Sweep ONLY target dirs with a reachable owning checkout,
                      skipping every other one instead of judging it. Use this
                      when other clones share the host: it turns "I could not
                      find the owner" into "leave it alone". Mutually exclusive
                      with --orphans.
  --orphans           Also remove whole target dirs with no reachable owning
                      checkout that have been idle for --orphan-age-days.
                      A checkout that is not a worktree of THIS repository
                      cannot be seen by the ownership test; only the age test
                      protects it. See
                      docs/contributors/Cargo-Target-Disk-Policy.md.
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
  --working-age-hours=*) working_age_hours="${arg#*=}" ;;
  --free-floor-gb=*) free_floor_gb="${arg#*=}" ;;
  --orphans) prune_orphans=1 ;;
  --owned-only) owned_only=1 ;;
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
if [[ ! "$working_age_hours" =~ ^[0-9]+$ ]]; then
  echo "ERROR: --working-age-hours must be a whole number of hours; got \"$working_age_hours\"" >&2
  exit 2
fi
if [[ ! "$free_floor_gb" =~ ^[0-9]+$ ]]; then
  echo "ERROR: --free-floor-gb must be a whole number of GiB; got \"$free_floor_gb\"" >&2
  exit 2
fi

# ── Locate the cargo-target root ──────────────────────────────────────────
# Resolution lives in scripts/lib/cargo-target-root.sh because this script and
# the stray-test-binary reaper have to agree on it exactly, and this one deletes
# recursively inside it.
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
# shellcheck source=scripts/lib/cargo-target-root.sh
. "$script_dir/lib/cargo-target-root.sh"
target_root="$(ah_cargo_target_root "$root_override")"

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
if ! ah_cargo_target_root_is_sane "$target_root"; then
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

# Free space, in whole GiB, on the volume holding $1. Prints nothing and
# returns non-zero when it cannot be determined, so the caller can decline to
# escalate rather than escalate on a guess.
#
# POSIX `df -P` guarantees a six-field record whose fourth field is available
# space in 1024-byte units, on macOS and GNU coreutils alike. The same form is
# used by the disk pre-flight in scripts/run-test-suite.sh.
# https://pubs.opengroup.org/onlinepubs/9699919799/utilities/df.html
free_space_gib() {
  df -Pk "$1" 2>/dev/null |
    awk 'NR == 2 && $4 ~ /^[0-9]+$/ { printf "%d\n", $4 / 1048576; found = 1 }
         END { exit !found }'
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
# --owned-only and --orphans are opposite answers to the same question ("what
# do I do with a dir whose owner I cannot find?"), so accepting both would mean
# silently picking one.
if ((prune_orphans)) && ((owned_only)); then
  echo "ERROR: --owned-only and --orphans are mutually exclusive" >&2
  exit 2
fi

# --owned-only needs the ownership set for the opposite reason --orphans does,
# and fails for the same reason: zero owners means the test is broken, and here
# it would silently turn the sweep into a no-op that still reports success.
if ((owned_only)) && [[ -z "${live_ids// /}" ]]; then
  cat >&2 <<'EOF'
ERROR: --owned-only refused: no checkout that could own a target dir was found.

  Zero owners means the ownership test is broken, not that no target dir is
  owned -- the sweep would skip everything and report success. Run this from
  inside a checkout of the repository whose target dirs you mean to sweep.
EOF
  exit 2
fi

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

# ── Pressure escalation ───────────────────────────────────────────────────
# Decided from `df` rather than from the root's own size: what actually breaks
# a build is free space on the volume, and `du` over a root of this size costs
# minutes before anything is reclaimed, which is exactly the wrong thing to
# spend when the disk is already full.
collect_stale_working=0
if ((free_floor_gb > 0)); then
  free_gib="$(free_space_gib "$target_root" || true)"
  if [[ -z "$free_gib" ]]; then
    echo "sweep-cargo-target: WARN could not read free space; not escalating" >&2
  elif ((free_gib < free_floor_gb)); then
    echo "sweep-cargo-target: ${free_gib}GiB free < ${free_floor_gb}GiB floor — escalating"
    echo "sweep-cargo-target:   --max-age-hours ${max_age_hours} -> 0, and abandoned working sessions will be collected"
    max_age_hours=0
    collect_stale_working=1
  else
    echo "sweep-cargo-target: ${free_gib}GiB free >= ${free_floor_gb}GiB floor — no escalation"
  fi
fi

echo "sweep-cargo-target: root=$target_root"
echo "sweep-cargo-target: incremental sessions older than ${max_age_hours}h will be pruned"
if ((prune_orphans)); then
  echo "sweep-cargo-target: orphan target dirs idle for ${orphan_age_days}d will be removed"
fi
if ((owned_only)); then
  echo "sweep-cargo-target: only target dirs with a reachable owning checkout will be touched"
fi
if ((dry_run)); then
  echo "sweep-cargo-target: DRY RUN — nothing will be deleted"
fi

# nullglob makes the `*-working` live-session probe below collapse to an empty
# array instead of a literal unmatched pattern, so it must be set before the
# loop rather than alongside it.
shopt -s nullglob
cutoff_minutes=$((max_age_hours * 60))
working_cutoff_minutes=$((working_age_hours * 60))
for target_dir in "$target_root"/*; do
  [[ -d "$target_dir" ]] || continue
  id="$(basename "$target_dir")"
  # Deliberately NOT `du -sk "$target_dir"` for reporting: these roots reach
  # hundreds of GB across millions of files, and a full walk of one just to
  # print a headline number costs minutes before anything is reclaimed. Sizes
  # are measured only for paths actually being removed.

  if ((owned_only)) && [[ " $live_ids " != *" $id "* ]]; then
    echo "$id: no reachable owning checkout — skipped (--owned-only)"
    continue
  fi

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
      #
      # Unless the session is not in progress at all. Only the rustc that
      # created a `-working` session ever renames or removes it, so a killed
      # build leaves one behind permanently, and this `continue` then shields
      # that crate's finalized sessions from every future sweep. A live rustc
      # adds entries to its working session as it compiles, so the directory's
      # mtime tracks the build and separates the two cases -- but only once the
      # pressure escalation has fired, because the cost of being wrong here is
      # a failed in-flight compilation rather than a cold cache.
      stale_working=()
      fresh_working=0
      for session in "$crate_dir"/*-working; do
        [[ -d "$session" ]] || continue
        if ((collect_stale_working)) &&
          [[ -n "$(find "$session" -maxdepth 0 -mmin "+$working_cutoff_minutes" -print 2>/dev/null)" ]]; then
          stale_working+=("$session")
        else
          fresh_working=1
        fi
      done
      if ((fresh_working)); then
        continue
      fi
      for session in "${stale_working[@]:-}"; do
        [[ -n "$session" ]] || continue
        echo "  abandoned working session (no rustc has touched it for ${working_age_hours}h)"
        remove_path "$session" "abandoned-working-session"
      done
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
