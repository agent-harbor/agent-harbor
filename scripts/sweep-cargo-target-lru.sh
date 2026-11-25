#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Keep the shared cargo-target root within a size cap and its volume above a
# free-space floor, by evicting whole per-workspace target dirs, least recently
# built first, never one a live process is using; and, with --max-idle-days,
# evict every dir nobody has built in that many days, whatever the cap.
#
# WHY THIS EXISTS
# ---------------
# `nix/devshell.nix` gives every checkout path its own target dir under
# `${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<workspace-id>`, and agent
# sessions add free-form siblings by setting CARGO_TARGET_DIR by hand
# (`<id>-g17`, `<id>-push`, `uxh-rev23-prek`, ...). Each costs 20-80 GB, and
# nothing removed any of them: on nixos-ci-bare-002 on 2026-11-05 the root held
# 2.5 TB of the 2.9 TB /home in 74 dirs, and free space was falling ~70 GB in
# 20 minutes when an operator deleted 58 idle dirs by hand.
#
# The other sweeps could not have prevented it. scripts/sweep-cargo-target.sh
# prunes incremental sessions and, with --orphans, whole dirs it can prove are
# unowned and 14 days cold -- and it can prove ownership only through
# `git worktree list`, which sees none of the separate clones `repro` creates.
# scripts/sweep-cargo-deps.sh evicts by a 14-day age on artifacts rebuilt
# hourly. Both evict by AGE; the growth is live duplication, not age.
#
# THE RULE (docs/contributors/Cargo-Target-Disk-Policy.md § 6)
# -------------------------------------------------------------
# Eviction is decided by "held" + LRU + cap, NOT by ownership:
#
#   1. Unit: a whole directory directly under the root, suffixed or not.
#   2. Never evicted: a dir some live process holds (below), or the dir of the
#      dev shell that launched the sweep (CARGO_TARGET_DIR, AH_DEV_SHELL_ROOT,
#      --keep).
#   3. Ranking: last write, read from the paths Cargo writes on every build
#      (`ah_target_dir_last_write`, the same set `target_dir_is_idle` reads),
#      not the dir's own mtime.
#   4. Evict oldest-first until the root is within --cap AND the volume has
#      its free-space floor, then stop. A dir written within --min-idle-hours
#      is also kept; below the floor that shortens to
#      --min-idle-hours-below-floor (1h), it does not switch off. The floor is
#      --free-floor-gb, else AH_CARGO_TARGET_FREE_FLOOR_GB, else 5% of the
#      volume capped at 100 GiB but at least the disk guard's floor + 10 GiB
#      (ah_cargo_target_default_floor_gb). A fixed 100 GiB floor with no gate
#      below it would have emptied m1's root (#692: 39.4 GiB free, every
#      unheld dir past 6h planned, an active session's 9h-old one among them).
#   5. Age (--max-idle-days=N, CTL-AREQ6): independently of the cap and the
#      floor, also evict every dir whose last write is N or more days old. The
#      cap and the floor are relative to the volume, so on a large one a dead
#      checkout's dir stayed for good (#692: 125 GB, days after its last
#      build, on a volume under its cap). Rules 2 and 6 apply unchanged: a
#      held or current dir stays at any age. Off by default here; the
#      scheduled entry point (scripts/prune-cargo-target-root.sh) and the dev
#      shell pass 3.
#   6. A dir is re-checked for holders immediately before it is deleted, then
#      renamed out of the namespace (`.evicting-<id>-<pid>`) and removed. A
#      build that starts afterwards creates a fresh dir instead of writing into
#      one being deleted, and a killed sweep's leftovers are removed by the next.
#
# HELD
# ----
# A dir is held when, for some live process other than this sweep and its own
# children:
#   * its cwd, exe, an open fd or a mapped file is inside the dir;
#   * CARGO_TARGET_DIR or CARGO_BUILD_TARGET_DIR in its environment names it;
#   * its argv names a path inside it;
# or when a `.cargo-lock` in it is flock-held (tested with a non-blocking flock
# that is released at once), or a mount point lies below it; or when the
# checkout it belongs to is in use (CTL-AREQ10):
#   * some live process's cwd is in the checkout and the dir was written
#     within --active-checkout-hours: each cwd and every dir above it is
#     hashed with ah_workspace_id and matched to `<id>` and `<id>-*`, so an
#     agent session that is alive but has nothing open in its target dir holds
#     it (m1's ux-hunt9, #692). The time limit is what keeps a leaked process
#     (19-day-old `podman pause` processes parked in a checkout were seen)
#     from holding a dead dir forever;
#   * the checkout's git index, HEAD or reflog changed within
#     --active-checkout-hours (72), the checkout found through the
#     `.ah-checkout` file the dev shell writes into its target dir
#     (ah_target_dir_checkout): a session between two commands has no process
#     there, but it commits, checks out and stages.
# The detector, and
# how it treats a process whose /proc it cannot read, is shared with the
# in-target pruning: scripts/lib/cargo-target-holders.sh.
#
# On Linux the detector reads /proc; on macOS, which has none, it reads lsof(8)
# and ps(1) (the lsof backend). A host with neither cannot prove anything
# unheld, so nothing is evicted there, and the sweep says so rather than report
# a quiet success: it refuses before it locates or launches anything, prints
# why and the sweeps that do work there, and exits 78 (EX_CONFIG, this repo's
# "the host cannot supply what this run needs"; ah_refuse_unsupported_host in
# scripts/lib/cargo-target-holders.sh). The dev shell launches it with its
# output discarded and its status ignored, so shell entry is unaffected. A
# host whose /proc is unreadable or namespaced still exits 0 with "nothing
# evicted": the sweep can run there, it just cannot see every holder. On macOS
# it needs GNU coreutils, findutils, grep, sed and awk and util-linux's
# flock(1) ahead of the system's tools (`stat -c`, `find -printf`, `mv -T`,
# `rm --one-file-system`); the dev shell and the `cargo-target-prune` flake
# package both put them on PATH.
#
# COST
# ----
# Free space comes from `df`. When the volume's whole used space is already
# under the cap and free space is above the floor, the root cannot exceed the
# cap and the run stops before measuring anything (unless --max-idle-days asks
# for the dirs' ages, which it reads from their last write). Otherwise per-dir sizes come
# from `du`, cached in `.lru-sweep/sizes` and re-measured only when the dir's
# last write changed or the entry is a day old (measured: 1.6 s for a 20 GB dir,
# 2.5 s for a 65k-file one). The dev-shell launch runs detached under
# `nice -n 19` and `ionice -c 3`, at most once per --min-interval-minutes, with
# a lock so only one sweep runs per root.
#
# Usage:
#   scripts/sweep-cargo-target-lru.sh [options]
#
# See --help for the options and their defaults.

set -euo pipefail
# No `< <(...)` anywhere in this script. Bash 5.3 (measured on p3, p9 and p15)
# corrupts its heap and aborts, about one run in ten, when a `while read` loop
# fed by a process substitution runs external commands while the substituted
# process is still alive -- `scan_flocks` and scripts/sweep-cargo-target.sh
# both hit it.
#
# And no here-string (`<<<`) or here-document carrying a listing either: a
# loop walks one with ah_split_lines, which does no I/O. Bash writes such a
# text into a pipe that the same process reads only afterwards, so a text
# larger than the kernel lets that pipe hold blocks the writer for ever --
# with this sweep's lock held. That hung a sweep on m3 for six days
# (2026-11-15..21); scripts/lib/cargo-target-holders.sh, at ah_split_lines,
# has the mechanism and the evidence.

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
self="$script_dir/$(basename "${BASH_SOURCE[0]}")"
# The holder detector, and the unsupported-host refusal and alternatives that
# --help prints, so sourced before the arguments are read.
# shellcheck source=scripts/lib/cargo-target-holders.sh
. "$script_dir/lib/cargo-target-holders.sh"
# shellcheck source=scripts/lib/cargo-target-run-bound.sh
. "$script_dir/lib/cargo-target-run-bound.sh"

cap_spec=""
cap_percent=40
free_floor_gb=""
min_idle_hours=6
min_idle_hours_below_floor=1
active_checkout_hours=72
max_idle_days=""
report_file=""
min_interval_minutes=""
max_run_seconds=7200
assume_free_gb=""
dry_run=0
background=0
root_override=""
keep_args=()
forward_args=()

# Below the floor the rate limit shortens to this, because the host this was
# written for lost ~70 GB in 20 minutes; an hourly cadence is too slow there.
BELOW_FLOOR_INTERVAL_MINUTES=5
# Re-measure a cached size at least this often even if its last write is
# unchanged: writes deeper than the recency set (test scratch under `tmp/`) do
# not move it.
SIZE_CACHE_MAX_AGE_SECONDS=86400
# Trim the log when it passes 1 MiB, keeping the last 256 KiB.
LOG_MAX_BYTES=1048576
LOG_KEEP_BYTES=262144
# Below the floor, an eviction batch is expected to raise free space. When the
# next run finds that less than 1/FLOOR_GAIN_DIVISOR of what it evicted came
# back, deleting is not freeing space (ZFS snapshots still reference it, or
# something else is filling the volume as fast), and pursuing the floor would
# only empty the cache 5 minutes at a time. Such a run falls back to the cap
# and the idle gate, and the floor is tried again after FLOOR_RETRY_SECONDS.
FLOOR_GAIN_DIVISOR=4
FLOOR_RETRY_SECONDS=3600

usage() {
  cat <<'EOF'
Evict whole per-workspace target dirs from the shared cargo-target root, least
recently built first, until the root is within a size cap and its volume has a
free-space floor. A dir any live process holds is never evicted.

Usage: scripts/sweep-cargo-target-lru.sh [options]

  --cap=SIZE            Size cap for the whole root, with a K, M, G or T suffix
                        (binary units; a bare number is GiB). Overrides
                        --cap-percent.
  --cap-percent=N       Cap as a percentage of the root's volume (default 40).
  --free-floor-gb=N     Keep at least N GiB free on the volume. Default:
                        AH_CARGO_TARGET_FREE_FLOOR_GB if set, else 5% of the
                        volume up to 100 GiB, but at least the disk guard's
                        floor + 10 GiB (52 GiB on macOS, 25 on Linux).
  --min-idle-hours=N    Above the floor, keep dirs written within N hours
                        (default 6).
  --min-idle-hours-below-floor=N
                        Below the floor, keep dirs written within N hours
                        (default 1; 0 lets only held and current dirs stay).
  --active-checkout-hours=N
                        Hold a dir whose checkout's git index, HEAD or reflog
                        changed within N hours, or one written within N
                        hours whose checkout some live process is in (default
                        72; 0 turns both checkout rules off).
  --max-idle-days=N     Also evict every dir last written N or more days ago,
                        whatever the cap and the floor (default: off; the
                        dev shell and scripts/prune-cargo-target-root.sh
                        pass 3). Held and current dirs still stay.
  --min-interval-minutes=N
                        Skip the run if the last one started under N minutes
                        ago (default 0; 60 with --background). Below the floor
                        the interval is at most 5 minutes.
  --max-run-seconds=N   Stop the run, and every process it started, after N
                        seconds (default 7200; 0 turns the bound off), which
                        releases the lock. Needs timeout(1). A later run that
                        finds the lock held past its holder's bound reports it
                        as stale and exits 75; it never stops the holder.
  --keep=ID|PATH        Never evict this dir. The dirs named by
                        CARGO_TARGET_DIR and AH_DEV_SHELL_ROOT are always kept.
  --background          Launch detached (niced, idle I/O class), log to
                        <root>/.lru-sweep/sweep.log, and return at once. What
                        the dev shell runs on entry.
  --dry-run             Report what would be evicted and evict nothing.
  --root=PATH           Override the cargo-target root. Intended for tests.
  --report=FILE         Append a line "evict TAB <id> TAB <KiB> TAB <last
                        write>" per dir evicted (or, with --dry-run, that
                        would be). For scripts/prune-cargo-target-root.sh.
  --assume-free-gb=N    Use N GiB as the volume's free space. For tests.
  -h, --help            Show this help.

Holders are read from /proc on Linux and from lsof and ps on macOS
(AH_CARGO_TARGET_HOLDERS=proc|lsof overrides the choice). On a host with
neither, nothing can be proved unheld, so the sweep evicts nothing and exits 78
(specs/Cargo-Target-Lifetime.md, "Out of scope").

See the comment block at the top of this script and
docs/contributors/Cargo-Target-Disk-Policy.md § 6.

EOF
  ah_no_proc_alternatives
}

for arg in "$@"; do
  case "$arg" in
  --cap=*) cap_spec="${arg#*=}" ;;
  --cap-percent=*) cap_percent="${arg#*=}" ;;
  --free-floor-gb=*) free_floor_gb="${arg#*=}" ;;
  --min-idle-hours=*) min_idle_hours="${arg#*=}" ;;
  --min-idle-hours-below-floor=*) min_idle_hours_below_floor="${arg#*=}" ;;
  --active-checkout-hours=*) active_checkout_hours="${arg#*=}" ;;
  --max-idle-days=*) max_idle_days="${arg#*=}" ;;
  --report=*) report_file="${arg#*=}" ;;
  --min-interval-minutes=*) min_interval_minutes="${arg#*=}" ;;
  --max-run-seconds=*) max_run_seconds="${arg#*=}" ;;
  --assume-free-gb=*) assume_free_gb="${arg#*=}" ;;
  --keep=*) keep_args+=("${arg#*=}") ;;
  --root=*) root_override="${arg#*=}" ;;
  --dry-run) dry_run=1 ;;
  --background)
    background=1
    continue
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    echo "ERROR: unknown argument: $arg (try --help)" >&2
    exit 2
    ;;
  esac
  forward_args+=("$arg")
done

require_whole() {
  local name="$1" value="$2"
  # No leading zero (bash would read it as octal) and at most 9 digits (more
  # would overflow the arithmetic below).
  if [[ ! "$value" =~ ^(0|[1-9][0-9]{0,8})$ ]]; then
    echo "ERROR: $name must be a whole number under 10^9; got \"$value\"" >&2
    exit 2
  fi
}
require_whole --cap-percent "$cap_percent"
floor_source="--free-floor-gb"
if [[ -z "$free_floor_gb" && -n "${AH_CARGO_TARGET_FREE_FLOOR_GB:-}" ]]; then
  free_floor_gb="$AH_CARGO_TARGET_FREE_FLOOR_GB"
  floor_source="AH_CARGO_TARGET_FREE_FLOOR_GB"
  require_whole AH_CARGO_TARGET_FREE_FLOOR_GB "$free_floor_gb"
fi
[[ -z "$free_floor_gb" ]] || require_whole --free-floor-gb "$free_floor_gb"
require_whole --min-idle-hours "$min_idle_hours"
require_whole --min-idle-hours-below-floor "$min_idle_hours_below_floor"
require_whole --active-checkout-hours "$active_checkout_hours"
[[ -z "$min_interval_minutes" ]] || require_whole --min-interval-minutes "$min_interval_minutes"
require_whole --max-run-seconds "$max_run_seconds"
if [[ -n "$max_idle_days" ]]; then
  require_whole --max-idle-days "$max_idle_days"
  # 0 would evict every dir not held the moment its build ends.
  if ((max_idle_days < 1)); then
    echo "ERROR: --max-idle-days must be at least 1; got $max_idle_days" >&2
    exit 2
  fi
fi
[[ -z "$assume_free_gb" ]] || require_whole --assume-free-gb "$assume_free_gb"
if ((cap_percent > 100)); then
  echo "ERROR: --cap-percent must be at most 100; got $cap_percent" >&2
  exit 2
fi

# SIZE -> KiB. K/M/G/T are binary; a bare number is GiB.
size_to_kib() {
  [[ "$1" =~ ^([0-9]+)([KkMmGgTt]?)$ ]] || return 1
  local n="${BASH_REMATCH[1]}" unit="${BASH_REMATCH[2]^^}"
  case "$unit" in
  K) echo "$n" ;;
  M) echo "$((n * 1024))" ;;
  G | "") echo "$((n * 1024 * 1024))" ;;
  T) echo "$((n * 1024 * 1024 * 1024))" ;;
  esac
}
cap_kib_override=""
if [[ -n "$cap_spec" ]]; then
  cap_kib_override="$(size_to_kib "$cap_spec")" || {
    echo "ERROR: --cap must be a size such as 800G or 1T; got \"$cap_spec\"" >&2
    exit 2
  }
fi

# ── A host where holders can be seen ──────────────────────────────────────
# Before the root is located or a worker launched: without /proc or lsof no
# dir can be proved unheld, and a run that could never evict anything must not
# look like one that found nothing to evict.
ah_refuse_unsupported_host sweep-cargo-target-lru "target dir" \
  "Nothing was evicted." || exit $?

# ── Locate the root ───────────────────────────────────────────────────────
# shellcheck source=scripts/lib/cargo-target-root.sh
. "$script_dir/lib/cargo-target-root.sh"
target_root="$(ah_cargo_target_root "$root_override")"
# A test hook runs shell code mid-sweep: only ever against a throwaway root.
if ! refusal="$(ah_cargo_target_root_allowed_under_test_hooks "$target_root")"; then
  echo "ERROR: sweep-cargo-target-lru: $refusal" >&2
  exit 2
fi

if [[ ! -d "$target_root" ]]; then
  ((background)) || echo "sweep-cargo-target-lru: nothing to do; $target_root does not exist"
  exit 0
fi
# Everything below deletes whole directories inside this root.
if ! ah_cargo_target_root_is_sane "$target_root"; then
  echo "ERROR: refusing to sweep $target_root: not a cargo-target root" >&2
  exit 2
fi
# Absolute, because the sweep later runs from `/` so that it holds no dir open.
# Not canonicalised: argv and CARGO_TARGET_DIR name the root as the user spelled
# it, which may be through a symlink, and both spellings are matched below.
[[ "$target_root" == /* ]] || target_root="$PWD/$target_root"
canonical_root="$(cd "$target_root" && pwd -P)"

if unavailable="$(ah_holders_unavailable)"; then
  # A host with no backend was refused above, so this is one whose /proc is
  # unreadable or namespaced. Quiet from the dev shell.
  ((background)) || echo "sweep-cargo-target-lru: $unavailable; nothing evicted"
  exit 0
fi

# ── The dirs that must stay because the caller is using them ──────────────
declare -A keep_reason=()

# The id of PATH when PATH is a dir directly under the root, else nothing.
id_under_root() {
  local path="$1" parent
  [[ "$path" == /* ]] || return 1
  parent="$(dirname "$path")"
  [[ -d "$parent" ]] || return 1
  [[ "$(cd "$parent" && pwd -P)" == "$canonical_root" ]] || return 1
  basename "$path"
}

if [[ -n "${CARGO_TARGET_DIR:-}" ]] && id="$(id_under_root "${CARGO_TARGET_DIR%/}")"; then
  keep_reason[$id]="current (CARGO_TARGET_DIR)"
fi
if [[ -n "${AH_DEV_SHELL_ROOT:-}" ]] && [[ -d "$AH_DEV_SHELL_ROOT" ]]; then
  id="$(ah_workspace_id "$(cd "$AH_DEV_SHELL_ROOT" && pwd -P)")"
  keep_reason[$id]="${keep_reason[$id]:-current (dev shell checkout)}"
fi
for k in "${keep_args[@]:-}"; do
  [[ -n "$k" ]] || continue
  if [[ "$k" == */* ]]; then
    id="$(id_under_root "${k%/}")" || continue
  else
    id="$k"
  fi
  keep_reason[$id]="${keep_reason[$id]:-current (--keep)}"
done
# From here on, nothing this script starts may look like it holds the
# caller's dir. (/proc/$$/environ still shows the original environment, which
# is why our own process tree is excluded from the holder scan as well.)
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR

# A dry run writes nothing under the root: no state dir, lock, stamp or size
# cache. It reads the cache and the stamp when they exist.
state_dir="$target_root/.lru-sweep"
((dry_run)) || mkdir -p "$state_dir"
log_file="$state_dir/sweep.log"
floor_state="$state_dir/floor-eviction"
stamp_file="$state_dir/last-run"
lock_file="$state_dir/lock"
size_cache="$state_dir/sizes"

# ── Volume ────────────────────────────────────────────────────────────────
# POSIX `df -P`: 1024-byte blocks; fields 2/3/4 are size/used/available.
df_fields=()
ah_split_words df_fields "$(df -Pk "$target_root" | awk 'NR == 2 { print $2, $3, $4 }')"
vol_total_kib="${df_fields[0]:-}" vol_used_kib="${df_fields[1]:-}" vol_free_kib="${df_fields[2]:-}"
if [[ -n "$assume_free_gb" ]]; then
  vol_free_kib=$((assume_free_gb * 1024 * 1024))
fi
if [[ -z "$free_floor_gb" ]]; then
  free_floor_gb="$(ah_cargo_target_default_floor_gb "$vol_total_kib")"
  floor_source="default: 5% of the volume up to 100 GiB, at least the disk guard's + 10"
fi
floor_kib=$((free_floor_gb * 1024 * 1024))
below_floor=0
((vol_free_kib < floor_kib)) && below_floor=1
if [[ -n "$cap_kib_override" ]]; then
  cap_kib="$cap_kib_override"
else
  cap_kib=$((vol_total_kib * cap_percent / 100))
fi

# Did the last below-floor eviction free anything? `floor_state` holds
# "<epoch> <free KiB before it> <KiB it evicted>" (see FLOOR_GAIN_DIVISOR).
floor_futile=""
if ((below_floor)) && [[ -f "$floor_state" ]]; then
  read -r fe_at fe_free_kib fe_kib <"$floor_state" || true
  if [[ "${fe_at:-}" =~ ^[0-9]+$ && "${fe_free_kib:-}" =~ ^[0-9]+$ && "${fe_kib:-}" =~ ^[0-9]+$ ]] &&
    (($(date +%s) - fe_at < FLOOR_RETRY_SECONDS)) &&
    ((vol_free_kib - fe_free_kib < fe_kib / FLOOR_GAIN_DIVISOR)); then
    floor_futile="the last below-floor eviction removed ${fe_kib} KiB at $(date -d "@$fe_at" '+%F %T') but free space rose only $(((vol_free_kib - fe_free_kib) / 1024)) MiB since"
  fi
fi
# Below the floor and evictions do free space: shorten the idle gate to
# --min-idle-hours-below-floor and hurry.
floor_mode=0
((below_floor)) && [[ -z "$floor_futile" ]] && floor_mode=1

gib() { awk -v k="$1" 'BEGIN { if (k >= 1048576) printf "%.1fGiB", k / 1048576; else printf "%.1fMiB", k / 1024 }'; }

# ── Rate limit ────────────────────────────────────────────────────────────
if [[ -z "$min_interval_minutes" ]]; then
  if ((background)); then min_interval_minutes=60; else min_interval_minutes=0; fi
fi
effective_interval="$min_interval_minutes"
if ((floor_mode)) && ((effective_interval > BELOW_FLOOR_INTERVAL_MINUTES)); then
  effective_interval=$BELOW_FLOOR_INTERVAL_MINUTES
fi
minutes_since_last_run() {
  if [[ ! -e "$stamp_file" ]]; then
    echo 999999
    return
  fi
  echo $((($(date +%s) - $(stat -c %Y "$stamp_file")) / 60))
}
run_is_due() {
  ((effective_interval == 0)) || (($(minutes_since_last_run) >= effective_interval))
}

# ── --background: decide cheaply, launch detached, return ─────────────────
if ((background)); then
  run_is_due || exit 0
  mkdir -p "$state_dir"
  worker_args=("${forward_args[@]}" "--min-interval-minutes=$min_interval_minutes")
  for id in "${!keep_reason[@]}"; do worker_args+=("--keep=$id"); done
  launcher=()
  command -v setsid >/dev/null 2>&1 && launcher+=(setsid)
  command -v nice >/dev/null 2>&1 && launcher+=(nice -n 19)
  command -v ionice >/dev/null 2>&1 && launcher+=(ionice -c 3)
  # stdin from /dev/null and stdout/stderr to the log, so the worker holds
  # none of the caller's descriptors: a `$(...)` around the dev shell entry
  # would otherwise wait for the whole sweep.
  ("${launcher[@]}" "$self" "${worker_args[@]}" </dev/null >>"$log_file" 2>&1 &)
  exit 0
fi

# ── One sweep at a time ───────────────────────────────────────────────────
if ! command -v flock >/dev/null 2>&1; then
  echo "sweep-cargo-target-lru: flock(1) not found; cannot take the sweep lock or test .cargo-lock files; nothing evicted"
  exit 0
fi

# ── A bound on the whole run, and the lock (CTL-AREQ11) ───────────────────
# A sweep that hangs must not hold the lock for ever: every later sweep only
# logs "another sweep holds the lock" and the root grows unchecked (m3,
# 2026-11-15..21: six days, until someone killed it by hand). So the run
# proper is this script again under timeout(1), which stops it and every
# process it started after --max-run-seconds; and the holder records itself
# in <root>/.lru-sweep/lock-holder, so that a later run can report a holder
# past its bound -- without ever stopping it. Both are in
# scripts/lib/cargo-target-run-bound.sh, shared with the unit pruner.
lock_for_report=""
((dry_run)) || lock_for_report="$lock_file"
ah_run_bounded sweep-cargo-target-lru "$max_run_seconds" "$lock_for_report" "$BASH" "$self" "$@"
if ((!dry_run)); then
  ah_run_lock_take sweep-cargo-target-lru "$lock_file" "$state_dir/lock-holder" sweep
  trap ah_run_lock_drop_record EXIT
fi
if ! run_is_due; then
  echo "sweep-cargo-target-lru: rate limit: last run $(minutes_since_last_run) min ago (< ${effective_interval} min); skipping"
  exit 0
fi
((dry_run)) || touch "$stamp_file"

if ((!dry_run)) && [[ -f "$log_file" ]] && (($(stat -c %s "$log_file") > LOG_MAX_BYTES)); then
  tail -c "$LOG_KEEP_BYTES" "$log_file" >"$log_file.tmp" && cat "$log_file.tmp" >"$log_file"
  rm -f "$log_file.tmp"
fi

mode=""
((dry_run)) && mode=" DRY RUN"
echo "== sweep-cargo-target-lru $(date '+%F %T %z') pid $$$mode"
sleep "${AH_CARGO_TARGET_LRU_TEST_HOLD_SECONDS:-0}"
# Test hook: hang the way the m3 sweep did (scripts/lib/cargo-target-holders.sh,
# at ah_split_lines). A command substitution's subshell -- which inherits the
# lock fd -- opens both ends of a FIFO and writes more into it than it holds,
# with no children, while this shell waits to read its output. Only under a
# throwaway root (ah_cargo_target_root_allowed_under_test_hooks).
if [[ -n "${AH_CARGO_TARGET_LRU_TEST_SELF_DEADLOCK:-}" ]] && ((!dry_run)); then
  ah_test_self_deadlock "$state_dir/test-self-deadlock.fifo"
fi
cd /

shopt -s nullglob
# Dirs an interrupted sweep renamed out of the namespace but did not finish
# deleting. They are removed below, once the holder scan has shown that nothing
# uses them (a dir restored after a late holder can also end up here).
leftovers=()
for d in "$target_root"/.evicting-*; do
  [[ -d "$d" && ! -L "$d" ]] && leftovers+=("${d##*/}")
done

echo "root=$target_root free=$(gib "$vol_free_kib") floor=$(gib "$floor_kib") ($floor_source) cap=$(gib "$cap_kib")${max_idle_days:+ max idle ${max_idle_days}d}, holders via $(ah_holder_backend)$( ((floor_mode)) && echo " BELOW FLOOR: idle gate ${min_idle_hours_below_floor}h")"
if [[ -n "$floor_futile" ]]; then
  echo "BELOW FLOOR, but evicting is not freeing space: $floor_futile."
  echo "  (ZFS snapshots holding the deleted data?) Enforcing the cap and the idle gate only; the floor is retried after $((FLOOR_RETRY_SECONDS / 60)) min."
fi
((dry_run || below_floor)) || rm -f "$floor_state"

# Every byte the root holds is also counted in the volume's used space, so when
# that is under the cap the root is too, and nothing needs measuring -- unless
# the age rule must look at every dir anyway.
if ((!below_floor)) && ((vol_used_kib <= cap_kib)) && ((${#leftovers[@]} == 0)) && [[ -z "$max_idle_days" ]]; then
  echo "volume used $(gib "$vol_used_kib") <= cap and free space above the floor; nothing to do"
  exit 0
fi

# ── Inventory: recency and (cached) size ──────────────────────────────────
ids=()
for d in "$target_root"/*; do
  [[ -d "$d" && ! -L "$d" ]] || continue
  ids+=("${d##*/}")
done
declare -A is_dir=()
for id in "${ids[@]:-}" "${leftovers[@]:-}"; do [[ -n "$id" ]] && is_dir[$id]=1; done

declare -A cached_write=() cached_kib=() cached_at=()
if [[ -f "$size_cache" ]]; then
  while read -r id lw kib at; do
    [[ -n "${at:-}" ]] || continue
    cached_write[$id]="$lw"
    cached_kib[$id]="$kib"
    cached_at[$id]="$at"
  done <"$size_cache"
fi

now="$(date +%s)"
declare -A last_write=() size_kib=()
total_kib=0
measured=0
for id in "${ids[@]:-}"; do
  [[ -n "$id" ]] || continue
  lw="$(ah_target_dir_last_write "$target_root/$id")"
  if [[ "${cached_write[$id]:-}" == "$lw" ]] && ((now - ${cached_at[$id]:-0} < SIZE_CACHE_MAX_AGE_SECONDS)); then
    kib="${cached_kib[$id]}"
  else
    kib="$(du -skx "$target_root/$id" 2>/dev/null | awk 'NR == 1 { k = $1 } END { printf "%d\n", k }')"
    cached_at[$id]="$now"
    measured=$((measured + 1))
  fi
  last_write[$id]="$lw"
  size_kib[$id]="$kib"
  total_kib=$((total_kib + kib))
done
if ((!dry_run)); then
  for id in "${ids[@]:-}"; do
    if [[ -n "$id" ]]; then
      printf '%s %s %s %s\n' "$id" "${last_write[$id]}" "${size_kib[$id]}" "${cached_at[$id]:-$now}"
    fi
  done >"$size_cache.tmp" && mv "$size_cache.tmp" "$size_cache"
fi

echo "root holds $(gib "$total_kib") in ${#ids[@]} dir(s) ($measured measured, $((${#ids[@]} - measured)) from cache)"

# ── Who holds what ────────────────────────────────────────────────────────
declare -A held_by=()
hold_all=""
probes="${AH_CARGO_TARGET_LRU_PROBES:-proc,flock,mount,checkout}"

# Record that PID holds the dir that PATH lies in, if PATH is inside the root.
note_path() {
  local pid="$1" how="$2" path="$3" prefix rest id
  for prefix in "$canonical_root/" "$target_root/"; do
    [[ "$path" == "$prefix"* ]] || continue
    rest="${path#"$prefix"}"
    id="${rest%%/*}"
    # A link to a deleted dir reads "<path> (deleted)". Strip only that: an id
    # may itself contain spaces.
    id="${id% (deleted)}"
    [[ -n "$id" && -n "${is_dir[$id]:-}" ]] || continue
    [[ -n "${held_by[$id]:-}" ]] ||
      held_by[$id]="pid $pid ($(ah_holder_comm "$pid")) $how"
    return 0
  done
  return 0
}

scan_processes() {
  local entry entries=() _rec_a _rec_b _rec_c
  ah_split_lines entries "$(ah_holder_scan "$canonical_root/" "$target_root/")"
  for entry in "${entries[@]}"; do
    ah_split_record "$entry"
    [[ -n "$_rec_a" ]] || continue
    if [[ "$_rec_a" == ALL ]]; then
      hold_all="$_rec_b"
      continue
    fi
    note_path "$_rec_a" "$_rec_b" "$_rec_c"
  done
  return 0
}

# A mount point at or below a dir (ah_mount_points_under).
scan_mounts() {
  local mp prefix rest id mps=()
  ah_split_lines mps "$(ah_mount_points_under "$canonical_root/" "$target_root/")"
  for mp in "${mps[@]}"; do
    for prefix in "$canonical_root/" "$target_root/"; do
      [[ "$mp" == "$prefix"?* ]] || continue
      rest="${mp#"$prefix"}"
      id="${rest%%/*}"
      [[ -n "${is_dir[$id]:-}" ]] || continue
      [[ -n "${held_by[$id]:-}" ]] || held_by[$id]="mount point ${rest%/}"
      break
    done
  done
  return 0
}

# A `.cargo-lock` someone holds.
scan_flocks() {
  local id lock locks=()
  for id in "${!is_dir[@]}"; do
    [[ -d "$target_root/$id" ]] || continue
    ah_split_lines locks "$(find "$target_root/$id" -xdev -maxdepth 3 -name .cargo-lock -type f 2>/dev/null)"
    for lock in "${locks[@]}"; do
      if ah_flock_is_held "$lock"; then
        [[ -n "${held_by[$id]:-}" ]] || held_by[$id]="flock on ${lock#"$target_root/$id/"}"
        break
      fi
    done
  done
  return 0
}

# A checkout in use (CTL-AREQ10). The dirs are grouped by the workspace id
# they are named after (`<id>`, `<id>-*`); each process cwd and every dir above
# it is hashed once per run (ws_id_of) and looked up there. Only dirs written
# within --active-checkout-hours take part: a process merely parked in a
# checkout nobody builds does not hold its dir past the age rule.
declare -A ws_id_of=() dirs_of_wid=() checkout_git_hold=()
for id in "${!is_dir[@]}"; do
  [[ "$id" =~ ^([0-9a-f]{16})(-.*)?$ ]] || continue
  ((now - ${last_write[$id]:-0} < active_checkout_hours * 3600)) || continue
  dirs_of_wid[${BASH_REMATCH[1]}]+="$id"$'\n'
done
scan_checkout_processes() {
  local pid cwd path wid id entry entries=() ids_of_wid=() _rec_a _rec_b _rec_c
  ((${#dirs_of_wid[@]})) || return 0
  ah_split_lines entries "$(ah_process_cwds)"
  for entry in "${entries[@]}"; do
    # `<pid> TAB <cwd>`: the cwd keeps any tab in it, as `read -r pid cwd` did.
    ah_split_record "$entry"
    pid="$_rec_a"
    cwd="$_rec_b${_rec_c:+$'\t'$_rec_c}"
    [[ -n "$pid" ]] || continue
    if [[ "$pid" == ALL ]]; then
      hold_all="$cwd"
      continue
    fi
    path="$cwd"
    while [[ "$path" == /?* ]]; do
      wid="${ws_id_of[$path]:-}"
      if [[ -z "$wid" ]]; then
        wid="$(ah_workspace_id "$path")"
        # No hasher: nothing can be matched, so nothing is held this way.
        [[ -n "$wid" ]] || return 0
        ws_id_of[$path]="$wid"
      fi
      # The caller's own tree is excluded only on a match: with lsof each
      # check costs a ps per ancestor, and most cwds match nothing.
      if [[ -n "${dirs_of_wid[$wid]:-}" ]] && ! ah_holder_is_ours "$pid"; then
        ah_split_lines ids_of_wid "${dirs_of_wid[$wid]}"
        for id in "${ids_of_wid[@]}"; do
          [[ -z "${held_by[$id]:-}" ]] || continue
          held_by[$id]="checkout $path in use: pid $pid ($(ah_holder_comm "$pid")) cwd"
        done
      fi
      path="${path%/*}"
    done
  done
  return 0
}
# Git activity is read once per run: it moves in hours, not seconds.
if ((active_checkout_hours > 0)); then
  for id in "${!is_dir[@]}"; do
    checkout="$(ah_target_dir_checkout "$target_root/$id")" || continue
    changed="$(ah_checkout_git_changed "$checkout")"
    if ((changed > 0 && now - changed < active_checkout_hours * 3600)); then
      checkout_git_hold[$id]="checkout $checkout changed $(((now - changed) / 3600))h ago (git)"
    fi
  done
fi
scan_checkouts() {
  local id
  scan_checkout_processes
  for id in "${!checkout_git_hold[@]}"; do
    [[ -n "${held_by[$id]:-}" ]] || held_by[$id]="${checkout_git_hold[$id]}"
  done
  return 0
}

scan_holders() {
  held_by=()
  hold_all=""
  [[ ",$probes," == *,proc,* ]] && scan_processes
  [[ ",$probes," == *,flock,* ]] && scan_flocks
  [[ ",$probes," == *,mount,* ]] && scan_mounts
  [[ ",$probes," == *,checkout,* ]] && scan_checkouts
  return 0
}

# Remove DIR (a path under the root) without leaving its filesystem: a mount
# that appears after the scan is skipped rather than emptied.
remove_tree() {
  rm -rf --one-file-system "$1"
}

scan_holders
if [[ -n "$hold_all" ]]; then
  echo "keeping everything: $hold_all"
  exit "$AH_EXIT_HOLDERS_UNKNOWN"
fi
# Set when a later scan could not see the holders: the run stops there and
# exits AH_EXIT_HOLDERS_UNKNOWN.
blind=0

for id in "${leftovers[@]:-}"; do
  [[ -n "$id" ]] || continue
  if [[ -n "${held_by[$id]:-}" ]]; then
    echo "keeping an interrupted eviction, still held: $id -- ${held_by[$id]}"
  elif ((dry_run)); then
    echo "would remove an interrupted eviction: $id"
  else
    echo "removing an interrupted eviction: $id"
    remove_tree "$target_root/$id"
  fi
done

# ── Plan ──────────────────────────────────────────────────────────────────
need_cap_kib=$((total_kib > cap_kib ? total_kib - cap_kib : 0))
need_floor_kib=$((floor_mode ? floor_kib - vol_free_kib : 0))
# The idle gate: --min-idle-hours, shortened below the floor.
gate_hours="$min_idle_hours"
((floor_mode)) && gate_hours="$min_idle_hours_below_floor"
min_idle_seconds=$((gate_hours * 3600))
max_idle_seconds=$((${max_idle_days:-0} * 86400))

planned=()
planned_kib=0
kept_held=0
kept_current=0
kept_recent=0
kept_unneeded=0
planned_stale=0
report=()
ranked=()
ah_split_lines ranked "$(for id in "${ids[@]:-}"; do [[ -n "$id" ]] && printf '%s %s\n' "${last_write[$id]}" "$id"; done | sort -n)"
for entry in "${ranked[@]}"; do
  # `<last write> <id>`; an id may contain spaces.
  lw="${entry%% *}"
  id="${entry#"$lw"}"
  id="${id# }"
  [[ -n "$id" ]] || continue
  kib="${size_kib[$id]}"
  age_h=$(((now - lw) / 3600))
  line="$id  $(gib "$kib")  last write ${age_h}h ago"
  if [[ -n "${keep_reason[$id]:-}" ]]; then
    report+=("keep   $line  -- ${keep_reason[$id]}")
    kept_current=$((kept_current + 1))
  elif [[ -n "${held_by[$id]:-}" ]]; then
    report+=("keep   $line  -- held: ${held_by[$id]}")
    kept_held=$((kept_held + 1))
  elif ((max_idle_seconds > 0 && now - lw >= max_idle_seconds)); then
    # The age rule: idle past --max-idle-days, whatever the cap and floor.
    planned+=("$id")
    planned_kib=$((planned_kib + kib))
    planned_stale=$((planned_stale + 1))
  elif ((planned_kib >= need_cap_kib && planned_kib >= need_floor_kib)); then
    report+=("keep   $line  -- cap and floor already met")
    kept_unneeded=$((kept_unneeded + 1))
  elif ((now - lw < min_idle_seconds)); then
    report+=("keep   $line  -- written within ${gate_hours}h")
    kept_recent=$((kept_recent + 1))
  else
    planned+=("$id")
    planned_kib=$((planned_kib + kib))
  fi
done

printf '%s\n' "${report[@]:-}" | sed '/^$/d'

if [[ -n "${AH_CARGO_TARGET_LRU_TEST_AFTER_PLAN:-}" ]]; then
  bash -c "$AH_CARGO_TARGET_LRU_TEST_AFTER_PLAN" 9>&-
fi

# ── Evict, re-checking each dir at deletion time ──────────────────────────
# One --report line per dir evicted (or that would be).
note_report() {
  [[ -n "$report_file" ]] || return 0
  printf 'evict\t%s\t%s\t%s\n' "$1" "${size_kib[$1]}" "${last_write[$1]}" >>"$report_file"
}
evicted=0
evicted_kib=0
late_held=0
for id in "${planned[@]:-}"; do
  [[ -n "$id" ]] || continue
  line="$id  $(gib "${size_kib[$id]}")  last write $(((now - ${last_write[$id]}) / 3600))h ago"
  if ((dry_run)); then
    echo "would evict  $line"
    evicted=$((evicted + 1))
    evicted_kib=$((evicted_kib + size_kib[$id]))
    note_report "$id"
    continue
  fi
  scan_holders
  if [[ -n "$hold_all" ]]; then
    echo "stopping, keeping everything: $hold_all"
    blind=1
    break
  fi
  if [[ -n "${held_by[$id]:-}" ]]; then
    echo "keep   $line  -- became held before deletion: ${held_by[$id]}"
    late_held=$((late_held + 1))
    continue
  fi
  if [[ -n "${AH_CARGO_TARGET_LRU_TEST_BEFORE_RENAME:-}" ]]; then
    AH_CARGO_TARGET_LRU_TEST_ID="$id" bash -c "$AH_CARGO_TARGET_LRU_TEST_BEFORE_RENAME" 9>&-
  fi
  doomed_id=".evicting-$id-$$"
  doomed="$target_root/$doomed_id"
  if ! mv -T "$target_root/$id" "$doomed" 2>/dev/null; then
    echo "keep   $line  -- could not rename it out of the way"
    continue
  fi
  # The scan above took a moment; a build that started during it now shows
  # the renamed path in its cwd, fds and maps. Look once more, and put the dir
  # back if anything took hold of it. (A process that opens the old name from
  # here on gets a fresh dir, which is the point of renaming first.) A holder
  # seen through its argv or environment still names the dir by its old name,
  # so it is filed under $id, not the renamed one: either counts.
  is_dir[$doomed_id]=1
  scan_holders
  late_holder="${held_by[$doomed_id]:-${held_by[$id]:-$hold_all}}"
  if [[ -n "$late_holder" ]]; then
    if mv -T "$doomed" "$target_root/$id" 2>/dev/null; then
      echo "keep   $line  -- became held while being renamed: $late_holder"
    else
      echo "keep   $line  -- became held while being renamed ($late_holder); left as $doomed_id, removed by a later run once unheld"
    fi
    late_held=$((late_held + 1))
    if [[ -n "$hold_all" ]]; then
      echo "stopping, keeping everything: $hold_all"
      blind=1
      break
    fi
    continue
  fi
  remove_tree "$doomed"
  echo "evicted  $line"
  evicted=$((evicted + 1))
  evicted_kib=$((evicted_kib + size_kib[$id]))
  note_report "$id"
done

# Remember what this run evicted to reach the floor, so the next run can tell
# whether evicting is freeing anything (FLOOR_GAIN_DIVISOR).
if ((!dry_run && floor_mode && evicted_kib > 0)); then
  printf '%s %s %s\n' "$now" "$vol_free_kib" "$evicted_kib" >"$floor_state"
fi

verb="evicted"
((dry_run)) && verb="would evict"
echo "sweep-cargo-target-lru: $verb $evicted dir(s), $(gib "$evicted_kib")${max_idle_days:+ ($planned_stale idle ${max_idle_days}d or more)}; kept $((${#ids[@]} - evicted)) (held $((kept_held + late_held)), current $kept_current, written within ${gate_hours}h $kept_recent, not needed $kept_unneeded)"
((blind == 0)) || exit "$AH_EXIT_HOLDERS_UNKNOWN"
