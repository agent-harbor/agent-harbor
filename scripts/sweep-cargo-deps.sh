#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Evict stale compilation artifacts from the shared Cargo target root's
# `deps/`, `build/` and `.fingerprint/` directories, using cargo-sweep.
#
# WHY THIS EXISTS, AND WHY IT IS NOT scripts/sweep-cargo-target.sh
# ----------------------------------------------------------------
# `deps/` is the bulk of the relocated target root — 290 GiB of a measured
# 371 GiB at the time this was written — and until now nothing pruned it.
# Its companion `scripts/sweep-cargo-target.sh` deliberately does not touch it,
# for a good reason: staleness in `deps/` cannot be inferred from mtime. A
# dependency that has not changed in months has a months-old `.rlib` that every
# build still links, so an mtime sweep would delete live artifacts, and the
# `.d` files and fingerprints that reference them make the true liveness
# relation a graph rather than a timestamp.
#
# It grows without bound because `nix/devshell.nix` derives a per-worktree
# target dir but honours an inherited `CARGO_TARGET_DIR`, so in practice many
# checkouts share ONE root. Each deposits its own workspace-member artifacts
# there, and nothing evicts the ones whose checkout no longer exists.
#
# cargo-sweep is the right tool because it reads Cargo's own bookkeeping rather
# than guessing (see src/fingerprint.rs upstream,
# https://github.com/holmgr/cargo-sweep):
#
#   * it enumerates `.fingerprint/<pkg>-<hash>/` directories and takes each
#     one's MOST RECENT access time as that build unit's "last used";
#   * that produces a set of live hashes, and only files whose name carries a
#     hash outside that set are removed, from `build/`, `deps/`,
#     `.fingerprint/` and the profile dir;
#   * files with no hash in their name — the final `debug/ah` binary, for
#     instance — are never candidates at all;
#   * `incremental/` is skipped outright, because it is not fingerprint-tracked.
#
# That last point means this script and sweep-cargo-target.sh have DISJOINT
# blast radii: this one cannot touch an incremental session, and that one
# cannot touch a dep artifact. They stay separate recipes for that reason, and
# because their costs differ — losing an incremental session costs a cold
# incremental start, losing a dep artifact costs recompiling that crate.
#
# The liveness signal is atime, so a filesystem mounted `noatime` would make
# everything look stale. macOS (APFS) and typical Linux `relatime` mounts both
# update atime on read, and Cargo reads every fingerprint it considers on every
# build, which is what keeps the current graph alive.
#
# DO NOT RUN `cargo sweep --installed` OR `--toolchains` ON THIS ROOT
# -------------------------------------------------------------------
# Those two modes call `Fingerprint::load`, which OPENS AND READS every
# `.fingerprint/*/*.json` to recover the rustc version that built it. Reading
# them sets their atime to now, and `last_used_time` takes the most recent
# atime in each fingerprint directory — so one such run marks the entire tree
# as "used today" and destroys the age signal `--days` depends on for the next
# N days. This is not hypothetical: it happened while this script was being
# written, and collapsed a real 93.01 GiB of reclaimable space to 83.97 MiB.
# Neither mode is reachable through this script's flags, and that omission is
# deliberate — do not add them. They would also find nothing here: the
# toolchain is Nix-pinned, so there is only ever one, and `--installed`
# measured exactly zero before it did the damage.
#
# CHOOSING --days
# ---------------
# Measured on the 371 GiB root this was written against, with --dry-run, and
# before the contamination described above:
#
#   --days 60, 30, 21   nothing
#   --days 14, 10       93.01 GiB
#   --days 5            93.61 GiB
#   --days 3           118.76 GiB
#   --days 2           138.21 GiB
#   --days 1           220.46 GiB
#
# 14 is the default because it sits exactly on that plateau: it is the
# shortest window that still reclaims nothing which has been read in the last
# fortnight, and the longest window that reclaims anything at all. Below about
# five days the figures climb because the sweep starts evicting the active
# working set, which costs real rebuild time.
#
# A low figure on a root that is obviously too large means the signal has been
# contaminated — by the modes above, or by anything else that reads the tree
# in bulk (a backup pass, a `grep -r`). Wait it out rather than shortening
# --days to compensate: a shorter window does not recover the lost
# information, it just evicts the live working set instead.
#
# SAFETY
# ------
# Reporting is the default. This script never deletes unless --apply is passed,
# because unlike an incremental session a dep artifact can be expensive to
# recreate. Do not pass --apply while a build is running: cargo-sweep takes no
# lock, and an artifact whose fingerprint has not yet been read by the
# in-flight build is indistinguishable from a dead one.

set -euo pipefail

days=14
maxsize=""
apply=0

usage() {
  cat <<'EOF'
Evict stale `deps/` artifacts from the shared Cargo target root (cargo-sweep).

Usage: scripts/sweep-cargo-deps.sh [options]

  --days=N       Evict build units not read in more than N days (default 14).
  --maxsize=SIZE Instead of an age rule, evict oldest-first until the target
                 root is under SIZE. Unit defaults to MB; `10GB` also works.
  --apply        Actually delete. Without it this only reports, which is the
                 default on purpose.
  -h, --help     Show this help.

Reports only, unless --apply. Do not use --apply while a build is running.

See the comment block at the top of this script for how cargo-sweep decides
what is stale, why this is separate from sweep-cargo-target.sh, and the
measurements behind the default.
EOF
}

for arg in "$@"; do
  case "$arg" in
  --days=*) days="${arg#*=}" ;;
  --maxsize=*) maxsize="${arg#*=}" ;;
  --apply) apply=1 ;;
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

if [[ ! "$days" =~ ^[0-9]+$ ]]; then
  echo "ERROR: --days must be a whole number of days; got \"$days\"" >&2
  exit 2
fi
# A zero-day window keeps only what the very last build read, which on a shared
# root means discarding every other checkout's artifacts. That is `cargo clean`
# with extra steps, and never what someone reaching for a sweep wants.
if ((days == 0)) && [[ -z "$maxsize" ]]; then
  echo "ERROR: --days=0 would evict everything not read in this instant." >&2
  echo "       Use \`just free-disk-space\` if you really want a clean slate." >&2
  exit 2
fi

if ! command -v cargo-sweep >/dev/null 2>&1; then
  cat >&2 <<'EOF'
ERROR: cargo-sweep is not on PATH.

It is declared in nix/package-sets/tools.nix (cargoTools). Enter the Nix dev
shell — `direnv reload`, or `nix develop` — and try again. If you have just
added it, the shell you are in predates the change.
EOF
  exit 127
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"

# Resolve the target root the same way the dev shell set it, so the report
# names the directory the caller actually builds into.
#
# The fallback is anchored at $repo_root, NOT at the caller's cwd. cargo-sweep
# locates the target dir from the manifest it is pointed at, so a bare `target`
# here would describe a different directory than the one actually swept
# whenever this is invoked from outside the checkout — and the existence check
# below would then report "nothing to do" and exit 0 without sweeping
# anything, which is the worst outcome for a cleanup tool: it looks like it ran.
target_dir="${CARGO_TARGET_DIR:-$repo_root/target}"
if [[ ! -d "$target_dir" ]]; then
  echo "sweep-cargo-deps: nothing to do; $target_dir does not exist"
  exit 0
fi

sweep_args=(sweep)
((apply)) || sweep_args+=(--dry-run)
if [[ -n "$maxsize" ]]; then
  sweep_args+=(--maxsize "$maxsize")
  rule="maxsize $maxsize"
else
  sweep_args+=(--time "$days")
  rule="not read in ${days}d"
fi

if ((apply)); then
  echo "sweep-cargo-deps: REMOVING build units $rule from $target_dir"
else
  echo "sweep-cargo-deps: reporting build units $rule in $target_dir (pass --apply to remove)"
fi

# cargo-sweep locates the target dir from the manifest, so run it against the
# repo root rather than the caller's cwd, which may be a nested crate.
cargo-sweep "${sweep_args[@]}" "$repo_root"
