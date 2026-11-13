#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The scheduled entry point that keeps the whole shared cargo-target root
# bounded, on Linux and macOS, whether or not anybody builds: remove the target
# dirs nobody has built in days, then trim the units nobody has used in days
# inside the dirs that remain. What a systemd user timer or a launchd agent
# runs, through the `cargo-target-prune` flake package (`ah-cargo-target-prune`).
#
# WHY THIS EXISTS (#692)
# ----------------------
# On 2026-11-12/13 four hosts ran out of room in
# `~/.cache/ah/cargo-target/<hash>`, and each was cleared by hand:
#
#   * gpu-server-002: 18 GB free, two dirs of 124 GB and 78 GB;
#   * gpu-server-001: 16 GB free, one dead dir of 125 GB, untouched for 6+ h;
#   * m1 (macOS): 35 GB in the dir of a checkout last built on Nov 10, which
#     kept the host under the pre-push disk floor and blocked every push;
#   * nixos-ci-bare-004: out of memory twice under concurrent builds.
#
# The sweeps that existed could not have prevented it. Both deleting ones
# (scripts/sweep-cargo-target-lru.sh, scripts/prune-cargo-target-units.sh)
# refused macOS, because they read "held" from /proc. On Linux the LRU sweep
# evicts only while the root is over its cap (40 % of the volume) or the volume
# under its floor, so on a large volume a dead checkout's dir stays for good.
# And both ran only from a dev shell's entry or a test suite: nothing ran on a
# host where nobody built.
#
# WHAT IT DOES (specs/Cargo-Target-Lifetime.md CTL-AREQ6..9;
# docs/contributors/Cargo-Target-Disk-Policy.md § 8)
# ------------------------------------------------------------------------
#   1. scripts/sweep-cargo-target-lru.sh in the foreground, with
#      --max-idle-days=N (default 3): every dir whose last build is N or more
#      days old goes, whatever the cap, unless it is held or current; and the
#      cap and the floor still apply as always. No rate limit: the scheduler
#      paces the runs.
#   2. scripts/prune-cargo-target-units.sh on every dir that remains directly
#      under the root, with --max-unused-days=M (default 3): every unit whose
#      last use is M or more days old goes, cargo-sweep style, unless it is
#      held, belongs to a running suite or was used within the hour; and the
#      per-profile cap still applies as always.
#   3. A summary: per dir, what was (or, with --dry-run, would be) removed and
#      how much it freed, and the total.
#
# Every protection of the two scripts applies unchanged; this script adds no
# deletion of its own. "Held" comes from /proc on Linux and from lsof and ps on
# macOS (scripts/lib/cargo-target-holders.sh). On a host with neither it
# refuses, exits 78 and removes nothing.
#
# Exit 0 when both steps ran (including "nothing to do"), 78 on a host with no
# holder backend, 75 when holders could not be seen this time and everything
# was kept (AH_EXIT_HOLDERS_UNKNOWN: an lsof or ps listing it cannot trust,
# /proc unreadable or namespaced, no flock(1)), 2 on bad arguments, and
# otherwise the status of the first step that failed (the other still runs).
#
# Usage:
#   scripts/prune-cargo-target-root.sh [options]
#
# See --help for the options and their defaults.

set -euo pipefail
# No `< <(...)` anywhere in this script (see scripts/lib/cargo-target-holders.sh).

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
# shellcheck source=scripts/lib/cargo-target-holders.sh
. "$script_dir/lib/cargo-target-holders.sh"
# shellcheck source=scripts/lib/cargo-target-root.sh
. "$script_dir/lib/cargo-target-root.sh"

max_idle_days=3
max_unused_days=3
dry_run=0
root_override=""
lru_args=()
prune_args=()

usage() {
  cat <<'EOF'
Keep the shared cargo-target root bounded on a schedule: remove the target dirs
nobody has built in N days, then prune the Cargo units nobody has used in M
days inside the dirs that remain. Nothing a live process holds, nothing of a
running suite and nothing used within the hour is removed.

Usage: scripts/prune-cargo-target-root.sh [options]
       ah-cargo-target-prune [options]        (the cargo-target-prune package)

  --dry-run             List what would be removed and how much it would free;
                        write and delete nothing.
  --max-idle-days=N     Remove a whole target dir last built N or more days
                        ago (default 3).
  --max-unused-days=M   Prune a unit last used M or more days ago (default 3).
  --root=DIR            The cargo-target root (default: the dev shell's,
                        ${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target).

Passed to scripts/sweep-cargo-target-lru.sh (see its --help):
  --cap=SIZE  --cap-percent=N  --free-floor-gb=N  --min-idle-hours=N
  --min-idle-hours-below-floor=N  --active-checkout-hours=N
  --assume-free-gb=N (for tests)
  The floor defaults to AH_CARGO_TARGET_FREE_FLOOR_GB, else 5% of the volume
  up to 100 GiB but at least the disk guard's floor + 10 GiB.

Passed to scripts/prune-cargo-target-units.sh (see its --help):
  --profile-cap=SIZE    Its --cap: the per-profile cap (default 120G).
  --min-age-minutes=N   --apparent-size (for tests)

  -h, --help            Show this help.

Run it from a timer: daily is enough for the age rules (the dev shell keeps
running the cap-driven sweeps hourly on entry). Exit 0 when it ran, including
when there was nothing to do; 78 on a host with neither /proc nor lsof, where
nothing can be proved unheld; 75 when it kept everything because it could not
see the holders this time (an lsof or ps listing it cannot trust, /proc
unreadable or namespaced, no flock(1)); another non-zero status when a step
failed.

See the comment block at the top of this script and
docs/contributors/Cargo-Target-Disk-Policy.md § 8.

EOF
}

for arg in "$@"; do
  case "$arg" in
  --dry-run) dry_run=1 ;;
  --max-idle-days=*) max_idle_days="${arg#*=}" ;;
  --max-unused-days=*) max_unused_days="${arg#*=}" ;;
  --root=*) root_override="${arg#*=}" ;;
  --cap=* | --cap-percent=* | --free-floor-gb=* | --min-idle-hours=* | --min-idle-hours-below-floor=* | \
    --active-checkout-hours=* | --assume-free-gb=*)
    lru_args+=("$arg")
    ;;
  --profile-cap=*) prune_args+=("--cap=${arg#*=}") ;;
  --min-age-minutes=* | --apparent-size) prune_args+=("$arg") ;;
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
for pair in "--max-idle-days=$max_idle_days" "--max-unused-days=$max_unused_days"; do
  if [[ ! "${pair#*=}" =~ ^[0-9]+$ ]] || ((${pair#*=} < 1)); then
    echo "ERROR: ${pair%%=*} must be a whole number of days, at least 1; got \"${pair#*=}\"" >&2
    exit 2
  fi
done

# Before the root is located: the two steps would refuse one after the other.
ah_refuse_unsupported_host prune-cargo-target-root "target dir or unit" \
  "Nothing was evicted or pruned." || exit $?

target_root="$(ah_cargo_target_root "$root_override")"
if [[ ! -d "$target_root" ]]; then
  echo "prune-cargo-target-root: nothing to do; $target_root does not exist"
  exit 0
fi
if ! ah_cargo_target_root_is_sane "$target_root"; then
  echo "ERROR: refusing to prune $target_root: not a cargo-target root" >&2
  exit 2
fi
[[ "$target_root" == /* ]] || target_root="$PWD/$target_root"

# A run that cannot see the holders keeps everything. The steps report that
# with status 0 (the dev shell runs them too, quietly); a scheduled run must
# not, or "could not look" reads as "nothing to do".
if unavailable="$(ah_holders_unavailable)"; then
  echo "prune-cargo-target-root: $unavailable; keeping everything" >&2
  exit "$AH_EXIT_HOLDERS_UNKNOWN"
fi
if ! command -v flock >/dev/null 2>&1; then
  echo "prune-cargo-target-root: flock(1) not found, so neither .cargo-lock can be tested nor the profile locks taken; keeping everything" >&2
  exit "$AH_EXIT_HOLDERS_UNKNOWN"
fi

dry_args=()
((dry_run)) && dry_args=(--dry-run)
report="$(mktemp "${TMPDIR:-/tmp}/prune-cargo-target-root.XXXXXX")"
trap 'rm -f "$report"' EXIT

gib() { awk -v k="$1" 'BEGIN { if (k >= 1048576) printf "%.1fGiB", k / 1048576; else printf "%.1fMiB", k / 1024 }'; }

mode=""
((dry_run)) && mode=" DRY RUN"
echo "== prune-cargo-target-root $(date '+%F %T %z') pid $$$mode"
echo "root=$target_root max idle ${max_idle_days}d (whole dirs), max unused ${max_unused_days}d (units), holders via $(ah_holder_backend)"

# Each step's output, indented under its heading; a failed step is reported
# and the other one still runs.
status=0
run_step() {
  local what="$1" step_status=0
  shift
  echo "-- $what"
  "$BASH" "$@" 2>&1 | sed 's/^/  /' || step_status=$?
  if ((step_status != 0)); then
    echo "prune-cargo-target-root: $what exited $step_status"
    ((status != 0)) || status="$step_status"
  fi
  return 0
}

# ── 1. Whole dirs: the age rule, and the cap and floor as always ─────────
run_step "sweep-cargo-target-lru" "$script_dir/sweep-cargo-target-lru.sh" \
  "--root=$target_root" --min-interval-minutes=0 "--max-idle-days=$max_idle_days" \
  "${lru_args[@]}" "${dry_args[@]}" "--report=$report"

declare -A evicted=()
while IFS=$'\t' read -r kind id _; do
  [[ "$kind" == evict ]] && evicted[$id]=1
done <"$report"

# ── 2. Units inside every dir that remains ────────────────────────────────
shopt -s nullglob
for d in "$target_root"/*; do
  [[ -d "$d" && ! -L "$d" ]] || continue
  [[ -z "${evicted[${d##*/}]:-}" ]] || continue
  run_step "prune-cargo-target-units ${d##*/}" "$script_dir/prune-cargo-target-units.sh" \
    "--target=$d" --min-interval-minutes=0 "--max-unused-days=$max_unused_days" \
    "${prune_args[@]}" "${dry_args[@]}" "--report=$report"
done
shopt -u nullglob

# ── 3. Summary ────────────────────────────────────────────────────────────
now="$(date +%s)"
evict_verb=evicted prune_verb=pruned free_verb=freed
((dry_run)) && evict_verb="would evict" prune_verb="would prune" free_verb="would free"
dirs=0 units=0 total_kib=0
echo "== summary"
while IFS=$'\t' read -r kind a b c d; do
  case "$kind" in
  evict)
    # a=id b=KiB c=last write
    printf '%s  %s  %s  (whole dir, last built %sh ago)\n' "$evict_verb" "$a" "$(gib "$b")" "$(((now - c) / 3600))"
    dirs=$((dirs + 1))
    total_kib=$((total_kib + b))
    ;;
  prune)
    # a=target id b=profile c=units d=KiB
    printf '%s  %s/%s  %s unit(s)  %s\n' "$prune_verb" "$a" "$b" "$c" "$(gib "$d")"
    units=$((units + c))
    total_kib=$((total_kib + d))
    ;;
  esac
done <"$report"
echo "prune-cargo-target-root: $free_verb $(gib "$total_kib") ($dirs dir(s) evicted, $units unit(s) pruned)$( ((status == 0)) || echo "; a step failed, exit $status")"
exit "$status"
