#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Report (and, only when asked, kill) test binaries that have outlived the run
# that launched them.
#
# WHY THIS EXISTS
# ---------------
# `nix/devshell.nix` relocates Cargo's output to a shared
# `.../ah/cargo-target/<workspace-id>` root, and in practice dozens of
# worktrees share ONE root. A test binary that survives its run therefore is
# not a local nuisance:
#
#   * it pins the `deps/` artifact it was exec'd from, so
#     `scripts/sweep-cargo-deps.sh` cannot reclaim that artifact, and on some
#     hosts the space stays charged even after an unlink;
#   * it may hold a `debug/incremental/<crate>/s-*-working` session open, and
#     `scripts/sweep-cargo-target.sh` deliberately skips any crate directory
#     containing one — so a single straggler shields a whole crate's cache
#     from every future sweep;
#   * because the root is shared, a straggler from ANY worktree is a straggler
#     in ALL of them.
#
# Observed on this host: two `ah_proc_contain` test binaries with an elapsed
# time of 1 day 22:58, from a run that had finished days earlier.
#
# THE DISCRIMINATOR, AND WHY IT IS NOT ELAPSED TIME
# -------------------------------------------------
# Killing a legitimate in-flight test run is far worse than the disk it would
# free. A full `cargo nextest run --workspace` in this repository has been
# observed running 75+ minutes, so "elapsed time exceeds any plausible test
# duration" is not a safe rule on its own: any threshold low enough to catch a
# stray promptly is also low enough to shoot a healthy suite.
#
# So a process is reported as an orphan only when ALL THREE hold:
#
#   1. Its executable resolves to a path under the cargo-target root. This is
#      what makes it a test binary of ours rather than an unrelated process.
#
#   2. It has NO LIVE SUPERVISOR. Walking the parent chain upward, every
#      ancestor is itself a cargo-target binary until the chain reaches PID 1.
#      This is the load-bearing criterion. A legitimate test binary -- however
#      long it has been running -- is a child of `cargo-nextest`, `cargo`,
#      `just` or a shell, none of which live under the cargo-target root, so
#      the walk finds a supervisor and the process is never a candidate. A
#      75-minute suite is safe at minute 75 and at minute 750 for the same
#      reason. Conversely, when the runner is killed its children are
#      reparented to PID 1 immediately, which is exactly the observed shape.
#
#   3. Its elapsed time is at least --min-age-minutes (default 60). This is
#      defence in depth, not the discriminator. It exists for the one case
#      criterion 2 cannot see: a test that DELIBERATELY double-forks a helper
#      meant to outlive its spawner (daemon fixtures do this). Such a helper is
#      reparented to PID 1 by design and would otherwise look identical to an
#      orphan. An hour is longer than any such fixture should live and far
#      shorter than the days a real straggler accumulates.
#
# Criteria 2 and 3 are a conjunction, and it is deliberately asymmetric: the
# failure mode of being too cautious is some disk that is reclaimed tomorrow
# instead of today; the failure mode of being too eager is a destroyed test
# run and a misattributed failure. Every ambiguity below therefore resolves
# towards NOT reaping -- an ancestor whose executable cannot be read counts as
# a live supervisor, and a parent chain that does not terminate counts as
# supervised.
#
# REPORTING IS THE DEFAULT
# ------------------------
# This script never kills anything unless `--kill` is passed explicitly. The
# default output is a report and an exit status, which is what makes it safe to
# wire into a pre-flight or run from a habit.
#
# Usage:
#   scripts/reap-orphan-test-binaries.sh [options]
#
# Exit status:
#   0  no orphans found (or --kill was given and every orphan was signalled)
#   2  usage error, or the host lacks a usable `ps`
#   3  orphans found and NOT killed (report mode). Distinct from 1 so a caller
#      can tell "there are strays" from "this script failed".

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
# shellcheck source=scripts/lib/cargo-target-root.sh
. "$script_dir/lib/cargo-target-root.sh"

min_age_minutes=60
do_kill=0
kill_grace_seconds=10
list_all=0
root_override=""

usage() {
  cat <<'EOF'
Report test binaries that have outlived the run that launched them.

Usage: scripts/reap-orphan-test-binaries.sh [options]

  --min-age-minutes=N  Ignore processes younger than N minutes (default 60).
                       N=0 disables the age gate; the no-live-supervisor test
                       still applies.
  --kill               Actually terminate the orphans: SIGTERM, then SIGKILL
                       for anything still alive after the grace period. Off by
                       default -- this script reports unless told otherwise.
  --grace-seconds=N    Seconds to wait between SIGTERM and SIGKILL (default 10).
  --all                List every process running from under the cargo-target
                       root with its verdict, not just the orphans. Use this to
                       answer "is anything at all running from the target dir".
  --root=PATH          Override the cargo-target root. Intended for tests.
  -h, --help           Show this help.

A process is an orphan only when its executable lives under the cargo-target
root AND its parent chain reaches PID 1 without passing through a live
non-test-binary supervisor AND it is at least --min-age-minutes old. See the
comment block at the top of this script for why all three are required.
EOF
}

for arg in "$@"; do
  case "$arg" in
  --min-age-minutes=*) min_age_minutes="${arg#*=}" ;;
  --grace-seconds=*) kill_grace_seconds="${arg#*=}" ;;
  --kill) do_kill=1 ;;
  --all) list_all=1 ;;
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

# Reject leading zeros for the same reason scripts/run-test-suite.sh does for
# AH_TEST_MIN_FREE_DISK_GB: bash reads `010` as octal 8, so a value that looks
# like ten minutes would silently mean eight.
if [[ ! "$min_age_minutes" =~ ^(0|[1-9][0-9]*)$ ]]; then
  echo "ERROR: --min-age-minutes must be a whole number without leading zeros; got \"$min_age_minutes\"" >&2
  exit 2
fi
if [[ ! "$kill_grace_seconds" =~ ^(0|[1-9][0-9]*)$ ]]; then
  echo "ERROR: --grace-seconds must be a whole number without leading zeros; got \"$kill_grace_seconds\"" >&2
  exit 2
fi

command -v ps >/dev/null 2>&1 || {
  echo "ERROR: \`ps\` is unavailable; cannot identify orphaned test binaries" >&2
  exit 2
}

target_root="$(ah_cargo_target_root "$root_override")"

# ── Root spellings ────────────────────────────────────────────────────────
# `ps` reports the path a process was EXEC'D through, which need not be the
# canonical one, so a single prefix string is not enough to recognise our own
# binaries. Two macOS aliases make this concrete, and the second was a real
# false negative before this existed:
#
#   * /var, /tmp and /etc are symlinks into /private, so a root under $TMPDIR
#     canonicalizes to /private/var/... while `ps` prints /var/...;
#   * the data volume is mounted at /System/Volumes/Data and firmlinked, so
#     /Users/x and /System/Volumes/Data/Users/x name the same file.
#
# Rather than canonicalize every process's executable path -- a stat per
# process, which also fails outright for an unlinked-but-running binary, the
# very case a stray is most likely to be in -- register every spelling of the
# ROOT once and prefix-test against all of them.
root_prefixes=()

add_root_prefix() {
  local candidate="$1" existing
  [[ -n "$candidate" ]] || return 0
  for existing in "${root_prefixes[@]:-}"; do
    [[ "$existing" == "$candidate" ]] && return 0
  done
  root_prefixes+=("$candidate")
}

register_root_variants() {
  local path="$1"
  add_root_prefix "$path"
  case "$path" in
  /private/*) add_root_prefix "${path#/private}" ;;
  /var/* | /tmp/* | /etc/*) add_root_prefix "/private$path" ;;
  esac
  case "$path" in
  /System/Volumes/Data/*) add_root_prefix "${path#/System/Volumes/Data}" ;;
  /*) add_root_prefix "/System/Volumes/Data$path" ;;
  esac
}

register_root_variants "$target_root"
if [[ -d "$target_root" ]]; then
  register_root_variants "$(cd "$target_root" && pwd -P)"
fi

# ── Process helpers ───────────────────────────────────────────────────────

# Absolute path of the executable backing PID $1, or nothing.
#
# Linux exposes it as /proc/<pid>/exe; macOS `ps -o comm=` prints the full
# path (unlike Linux's `comm`, which is only the 15-char accounting name, and
# unlike `args`, which is argv[0] and can be anything the parent chose).
exe_path_of() {
  local pid="$1" link
  if [[ -r "/proc/$pid/exe" ]]; then
    link="$(readlink "/proc/$pid/exe" 2>/dev/null)" || return 0
    # An unlinked-but-running binary reads back as "<path> (deleted)". The
    # path is still the one we want to prefix-test.
    printf '%s\n' "${link% (deleted)}"
    return 0
  fi
  ps -p "$pid" -o comm= 2>/dev/null || true
}

# True when $1 names a path under the cargo-target root, under any of the
# spellings registered above.
under_target_root() {
  local path="$1" prefix
  [[ -n "$path" ]] || return 1
  for prefix in "${root_prefixes[@]}"; do
    [[ "$path" == "$prefix"/* ]] && return 0
  done
  return 1
}

# Convert a POSIX `ps -o etime` field to whole seconds.
#
# The format is [[DD-]HH:]MM:SS. There is no portable `etimes` -- it is a
# procps extension that macOS `ps` rejects outright -- and `etime` is the field
# the milestone's own verification step uses, so parse it rather than
# depending on a field half the hosts lack.
# https://pubs.opengroup.org/onlinepubs/9699919799/utilities/ps.html
etime_to_seconds() {
  printf '%s\n' "$1" | awk -F'[-:]' '
    { d = 0; h = 0; m = 0; s = 0 }
    NF == 2 { m = $1; s = $2 }
    NF == 3 { h = $1; m = $2; s = $3 }
    NF == 4 { d = $1; h = $2; m = $3; s = $4 }
    NF < 2 || NF > 4 { print "0"; next }
    { printf "%d\n", ((d * 24 + h) * 60 + m) * 60 + s }
  '
}

# True when PID $1 has a live supervisor: some ancestor, at or below PID 1,
# whose executable is NOT itself under the cargo-target root.
#
# Every uncertain outcome returns 0 ("supervised"), because a false positive
# here only delays reclamation while a false negative kills a running suite.
has_live_supervisor() {
  local pid="$1" parent exe hops=0

  while :; do
    # A chain longer than this is not a process tree we understand; refuse to
    # draw a conclusion from it.
    if ((++hops > 64)); then
      return 0
    fi

    parent="$(ps -p "$pid" -o ppid= 2>/dev/null | tr -d '[:space:]')"
    if [[ -z "$parent" ]]; then
      # The process vanished while we were walking. Nothing to reap and
      # nothing to conclude.
      return 0
    fi
    if ((parent <= 1)); then
      # Reparented to init/launchd: the run that spawned this is gone.
      return 1
    fi

    exe="$(exe_path_of "$parent")"
    if [[ -z "$exe" ]]; then
      # An ancestor we cannot read -- a root-owned process, or one that exited
      # between the ppid lookup and here. Treat it as a supervisor.
      return 0
    fi
    if ! under_target_root "$exe"; then
      # cargo-nextest, cargo, just, a shell, a CI agent: a real runner.
      return 0
    fi

    # The parent is another of our test binaries; keep climbing.
    pid="$parent"
  done
}

# ── Scan ──────────────────────────────────────────────────────────────────

min_age_seconds=$((min_age_minutes * 60))
self_pid=$$

# The ancestors of THIS script must never be candidates, even in the
# pathological case where the script is somehow exec'd from under the target
# root. Collect them up front.
own_ancestry=" $self_pid "
_walk="$self_pid"
for _ in $(seq 1 64); do
  _walk="$(ps -p "$_walk" -o ppid= 2>/dev/null | tr -d '[:space:]')"
  [[ -n "$_walk" ]] || break
  ((_walk > 1)) || break
  own_ancestry="$own_ancestry$_walk "
done

echo "reap-orphan-test-binaries: root=$target_root"
echo "reap-orphan-test-binaries: orphan = executable under the root, no live supervisor, age >= ${min_age_minutes}m"

orphan_pids=()
orphan_count=0
seen_count=0

# `ps -eo pid=,etime=,args=` with empty headers keeps the output header-free on
# both BSD and GNU `ps`. args= is last because it is the only field that can
# contain spaces.
while read -r pid etime args; do
  [[ -n "$pid" ]] || continue
  exe="$(exe_path_of "$pid")"
  under_target_root "$exe" || continue
  seen_count=$((seen_count + 1))

  age_seconds="$(etime_to_seconds "$etime")"

  verdict=""
  if [[ " $own_ancestry " == *" $pid "* ]]; then
    verdict="self/ancestor of this script"
  elif has_live_supervisor "$pid"; then
    verdict="supervised (a live runner owns it)"
  elif ((age_seconds < min_age_seconds)); then
    verdict="unsupervised but younger than ${min_age_minutes}m"
  else
    verdict="ORPHAN"
    orphan_pids+=("$pid")
    orphan_count=$((orphan_count + 1))
  fi

  if ((list_all)) || [[ "$verdict" == "ORPHAN" ]]; then
    printf '  %-8s %-14s %s\n' "$pid" "$etime" "$verdict"
    printf '           %s\n' "$args"
  fi
done < <(ps -eo pid=,etime=,args= 2>/dev/null)

echo "reap-orphan-test-binaries: ${seen_count} process(es) running from the root, ${orphan_count} orphaned"

if ((orphan_count == 0)); then
  exit 0
fi

if ((do_kill == 0)); then
  cat <<EOF

Nothing was killed. Re-run with --kill to terminate the ${orphan_count} process(es)
above, after confirming none of them is a run you care about:

  scripts/reap-orphan-test-binaries.sh --kill

EOF
  exit 3
fi

# ── Kill ──────────────────────────────────────────────────────────────────
# SIGTERM first so a test binary with a cleanup handler can unlink its temp
# dirs; the mounts and loopback files some of these fixtures leave behind are
# worse to inherit than the process was.
echo "reap-orphan-test-binaries: sending SIGTERM to ${orphan_count} process(es)"
for pid in "${orphan_pids[@]}"; do
  kill -TERM "$pid" 2>/dev/null && echo "  TERM $pid" || echo "  TERM $pid (already gone)"
done

if ((kill_grace_seconds > 0)); then
  sleep "$kill_grace_seconds"
fi

survivors=0
for pid in "${orphan_pids[@]}"; do
  if ps -p "$pid" -o pid= >/dev/null 2>&1; then
    kill -KILL "$pid" 2>/dev/null && echo "  KILL $pid" || echo "  KILL $pid (already gone)"
    survivors=$((survivors + 1))
  fi
done

echo "reap-orphan-test-binaries: reaped ${orphan_count} process(es) (${survivors} needed SIGKILL)"
exit 0
