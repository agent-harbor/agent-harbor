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
#   ah_cargo_target_default_floor_gb VOLUME_KIB [SYSTEM]
#                                     the LRU sweep's default free-space floor
#   ah_target_dir_checkout DIR        the checkout DIR's `.ah-checkout` names,
#                                     when it is the one DIR is named after
#   ah_checkout_git_changed CHECKOUT  epoch of its git's last index/HEAD change
#
# WHY THIS IS SHARED
# ------------------
# `nix/devshell.nix` moves Cargo's build output out of the worktree to
# `${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<workspace-id>`, where
# <workspace-id> is the first 16 hex of the sha256 of the canonical checkout
# path. Four tools resolve that ROOT — the directory holding every workspace's
# target dir — and they must agree EXACTLY, because three delete recursively
# inside it and the fourth decides from it whether a process is a stray test
# binary:
#
#   * scripts/sweep-cargo-target.sh      (prunes incremental sessions)
#   * scripts/sweep-cargo-target-lru.sh  (evicts whole target dirs, LRU)
#   * scripts/prune-cargo-target-root.sh (the scheduled entry point: the LRU
#                                         sweep, then unit pruning in each dir)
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

# The test hooks a deleting sweep runs (shell code it executes mid-sweep, or
# a pause it takes), and the knobs that blind it (AH_CARGO_TARGET_LRU_PROBES,
# which can switch the process-holder scan off; AH_PROCESS_START_IDENTITY,
# which changes how a running suite is recognised), as `NAME=value` lines;
# nothing when none is set.
ah_cargo_target_test_hooks() {
  env | grep -E '^(AH_CARGO_TARGET_[A-Z_]*TEST_[A-Z_]*|AH_CARGO_TARGET_LRU_PROBES|AH_PROCESS_START_IDENTITY)=' || true
}

# With a test hook set, refuse (print why, return 1) a ROOT that is not a
# throwaway: it must lie under $TMPDIR (default /tmp) and outside the
# account's own ~/.cache, where the real root lives. The home is the passwd
# entry's, not $HOME, which a test may point elsewhere. A hook means an
# experiment, and an experiment pointed at the real root deletes the live
# target dirs of every session on the host (#692). Paths are compared
# resolved, so neither a symlink nor `..` gets around it, and nothing is
# created.
ah_cargo_target_root_allowed_under_test_hooks() {
  local root="$1" hooks tmp home resolved
  hooks="$(ah_cargo_target_test_hooks)"
  [[ -n "$hooks" ]] || return 0
  tmp="$(realpath -m -- "${TMPDIR:-/tmp}")"
  home="$(realpath -m -- "$(eval "printf '%s' ~$(id -un)")")"
  resolved="$(realpath -m -- "$root")"
  if [[ "$resolved/" != "$tmp"/?* ]]; then
    echo "refusing $root under test hooks (${hooks%%=*}): not under \$TMPDIR ($tmp)"
    return 1
  fi
  if [[ "$resolved/" == "$home/.cache/"* ]]; then
    echo "refusing $root under test hooks (${hooks%%=*}): it is in $home/.cache, where the real root lives"
    return 1
  fi
  return 0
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
# `<profile>/deps`, `<profile>/.fingerprint`, `<profile>/incremental`) while
# stopping before their contents, so it costs a few hundred stat calls rather
# than a walk of millions of files (measured: 301 entries, 6 ms, on a 20 GB
# target dir). A `--target <triple>` build writes one level deeper, under
# `<triple>/<profile>/`, so the children of every such profile dir (one with a
# `.fingerprint/`) are read too; without them a dir built only that way looks
# idle (#692 review).
#
# `.unit-prune/` is left out but for the suite records in it:
# scripts/prune-cargo-target-units.sh keeps its lock, run stamp and log there,
# and a scheduled prune of a dir nobody builds must not make it look built (it
# puts back the mtimes of the dirs it removes entries from for the same
# reason). What scripts/run-test-suite.sh writes there -- a running suite's
# stamp in `suites/`, a finished suite's use record in `used/` -- is use: a
# checkout whose suites run every day without rebuilding is not idle.
#
# Both functions below read the same set; they differ only in the question.
AH_TARGET_DIR_RECENCY_DEPTH=2

# Run find over the recency set of target dir $1 with the trailing test or
# action $2...: depth 2, without `.unit-prune/` but with its suite records,
# plus the children of every `<triple>/<profile>/` (symlinks not followed).
_ah_target_dir_recency_find() {
  local dir="$1" fp records
  shift
  find "$dir" -maxdepth "$AH_TARGET_DIR_RECENCY_DEPTH" -path "$dir/.unit-prune" -prune -o "$@" 2>/dev/null
  for records in "$dir/.unit-prune/used" "$dir/.unit-prune/suites"; do
    [[ -d "$records" && ! -L "$records" && ! -L "$dir/.unit-prune" ]] || continue
    find "$records" -mindepth 1 -maxdepth 1 "$@" 2>/dev/null
  done
  for fp in "$dir"/*/*/.fingerprint; do
    [[ -d "$fp" && ! -L "$fp" && ! -L "${fp%/.fingerprint}" && ! -L "${fp%/*/.fingerprint}" ]] || continue
    [[ "$fp" != "$dir/.unit-prune/"* ]] || continue
    find "${fp%/.fingerprint}" -mindepth 1 -maxdepth 1 "$@" 2>/dev/null
  done
  return 0
}

# True when nothing at or just below $1 has been written within the last $2 days.
target_dir_is_idle() {
  local dir="$1" days="$2"
  [[ -z "$(_ah_target_dir_recency_find "$dir" -mtime "-$days" -print)" ]]
}

# Print the epoch second of the newest write in that same set, or 0 when
# nothing could be read. The LRU sweep ranks and ages target dirs by this.
# GNU find's -printf (the dev shell and the cargo-target-prune package put GNU
# findutils on PATH on macOS too).
ah_target_dir_last_write() {
  _ah_target_dir_recency_find "$1" -printf '%T@\n' |
    awk 'BEGIN { newest = 0 } { t = int($1); if (t > newest) newest = t } END { printf "%d\n", newest }'
}

# The LRU sweep's default free-space floor, in whole GiB, for a volume of
# VOLUME_KIB KiB: 5% of the volume, at most 100 GiB, but never less than the
# disk guard's floor plus 10 GiB.
#
# A fixed 100 GiB floor (CTL-AREQ1 until #692's m1 dry run) put every host
# with less free than that permanently below it: m1 had 39.4 GiB free and the
# sweep would have evicted every target dir it could, an active session's
# among them. What the floor protects is the next build and push, and the
# level at which those fail is the disk guard's (scripts/hooks/cargo_disk_guard.py:
# Nix's min-free 32 GiB + 10 GiB of build headroom on macOS, 15 GiB on Linux,
# or AH_HOOK_MIN_FREE_DISK_GB); 10 GiB above it leaves room for one build. On
# a large volume 5% (100 GiB at 2 TB) is kept as before. The guard's rules are
# restated here because this runs without Python (the cargo-target-prune
# package); tests/sweep-cargo-target-lru-test checks the two agree. SYSTEM
# defaults to `uname -s`. An AH_HOOK_MIN_FREE_DISK_GB the guard would refuse,
# or one switching it off (`none`, 0), leaves the system's default here: the
# sweep is not the place to report it.
ah_cargo_target_default_floor_gb() {
  local volume_kib="$1" system="${2:-}" guard pct
  [[ -n "$system" ]] || system="$(uname -s 2>/dev/null)"
  guard=""
  # The guard's own parse: surrounding blanks, then digits only.
  [[ "${AH_HOOK_MIN_FREE_DISK_GB:-}" =~ ^[[:space:]]*0*([0-9]{1,9})[[:space:]]*$ ]] && guard="${BASH_REMATCH[1]}"
  if [[ -z "$guard" ]] || ((guard == 0)); then
    if [[ "$system" == Darwin ]]; then guard=42; else guard=15; fi
  fi
  # 5% of the volume in GiB, rounded up.
  pct=$(((volume_kib * 5 + 100 * 1048576 - 1) / (100 * 1048576)))
  ((pct <= 100)) || pct=100
  if ((guard + 10 > pct)); then echo $((guard + 10)); else echo "$pct"; fi
}

# The checkout target dir DIR belongs to, from the `.ah-checkout` file the dev
# shell writes into it (nix/devshell.nix), or nothing (status 1). A dir with a
# suffix (`<id>-push`) is a sibling an agent made by hand, and gets the marker
# of the plain `<id>` dir beside it. The marker is trusted only when the path
# it names exists and hashes to the id the dir is named after: a stale or
# copied marker must not keep a dir alive, and the sweep never needs to trust
# a marker it could not have derived itself.
ah_target_dir_checkout() {
  local dir="${1%/}" name wid marker path=""
  name="${dir##*/}"
  [[ "$name" =~ ^([0-9a-f]{16})(-.*)?$ ]] || return 1
  wid="${BASH_REMATCH[1]}"
  for marker in "$dir/.ah-checkout" "${dir%/*}/$wid/.ah-checkout"; do
    [[ -f "$marker" && ! -L "$marker" ]] || continue
    IFS= read -r path <"$marker" || [[ -n "$path" ]] || continue
    [[ "$path" == /?* && -d "$path" ]] || continue
    [[ "$(ah_workspace_id "$path")" == "$wid" ]] || continue
    printf '%s\n' "$path"
    return 0
  done
  return 1
}

# The epoch second git last changed CHECKOUT's index, HEAD or reflog (any
# commit, checkout, rebase, reset, fetch into HEAD, or index refresh), or 0.
# Read from the files, without git: the scheduled prune runs without one. A
# worktree's `.git` is a file naming its gitdir (`gitdir: PATH`, relative to
# the checkout when not absolute).
ah_checkout_git_changed() {
  local checkout="${1%/}" gitdir="" line newest=0 t f
  if [[ -d "$checkout/.git" ]]; then
    gitdir="$checkout/.git"
  elif [[ -f "$checkout/.git" ]]; then
    IFS= read -r line <"$checkout/.git" || [[ -n "$line" ]] || true
    [[ "$line" == "gitdir: "* ]] && gitdir="${line#gitdir: }"
    [[ -z "$gitdir" || "$gitdir" == /* ]] || gitdir="$checkout/$gitdir"
  fi
  if [[ -n "$gitdir" && -d "$gitdir" ]]; then
    for f in "$gitdir/index" "$gitdir/HEAD" "$gitdir/logs/HEAD"; do
      t="$(stat -c %Y "$f" 2>/dev/null)" || continue
      ((t > newest)) && newest="$t"
    done
  fi
  printf '%s\n' "$newest"
}
