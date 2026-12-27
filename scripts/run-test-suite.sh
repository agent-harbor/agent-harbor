#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# run-test-suite.sh - Shared test-suite wrapper for resource isolation
#
# Sets up concerns common to ALL test modes (Xvfb, Wayland, direct) before
# delegating to the actual command.  Keeps display-server scripts focused on
# their own job.
#
# What this script does:
#   1. Derives a worktree-specific TMUX_TEST_SOCKET to prevent cross-fire
#      between parallel test runs in different git worktrees.
#   2. Runs the command under one RunQuota `jobserver` lease (through
#      scripts/runquota-bridge.sh), so the build and the tests take their
#      CPU slots and memory from the host's shared budget, and hands the
#      grant to nextest and libtest as their thread count. Without RunQuota
#      the command runs as before. See the lease block at the end.
#
# ── Why the resource guard exists (read this if you hit it) ─────────────────
#
# A nextest setup script, scripts/check-test-resource-guard.sh, HARD-FAILS any
# `cargo nextest`/`cargo test` invocation that did NOT come through this
# wrapper. That is intentional, and it exists because of #1 above:
#
#   PTY/TUI/recorder tests drive `tmux`. Without the per-worktree
#   TMUX_TEST_SOCKET this script sets, two checkouts (or a leftover wedged
#   worktree) running tests at once share ONE tmux server and CROSS-FIRE —
#   panes, windows, and agent processes from one worktree leak into another's
#   captures. The classic symptom is a test that passes in isolation but
#   "flakes" under load. Running bare `cargo nextest` skips this isolation
#   (plus the RunQuota lease and the xvfb/env setup), so it reintroduces exactly
#   that class of phantom failure.
#
# THE FIX WHEN YOU HIT THE GUARD is to run through a `just test-*` target
# (they all call this wrapper): `just test-rust`, or narrow with
# `just test-rust-package <crate>` / `just test-rust-single <name>`. Do NOT
# drop down to bare cargo. If `just test-rust` is too broad or fills the disk,
# that is a reason to narrow the `just` target, not to bypass the wrapper.
#
# ── How it CAN be bypassed (and why you usually shouldn't) ──────────────────
#
# The guard honours AH_TEST_RESOURCE_GUARD=1 as an escape hatch, so
# `AH_TEST_RESOURCE_GUARD=1 cargo nextest run ...` will run. It is only safe
# when you KNOW no other worktree is running tests and you are not running
# PTY/TUI/recorder tests concurrently (e.g. a one-off already inside a
# wrapped shell). Reaching for it just to "run cargo directly" is how you
# manufacture cross-worktree flakes and then waste hours chasing phantom
# bugs — prefer the `just` targets in essentially all cases.
#
# Usage:
#   ./scripts/run-test-suite.sh <command> [args...]
#   ./scripts/run-test-suite.sh ./scripts/xvfb-run-test.sh cargo nextest run ...
#   ./scripts/run-test-suite.sh ./scripts/wayland-run-test.sh just test-live-all
#
# Environment variables:
#   AH_TEST_MEMORY_LIMIT    Memory the RunQuota lease reserves (`--mem`), as
#                           "16G", "512M", "64K", a byte count, or RunQuota's
#                           own "16GiB" (default: none, RunQuota's estimate).
#                           A RESERVATION, NOT A CAP: nothing stops a test that
#                           outgrows it (see the lease block at the end).
#   AH_TEST_RUNQUOTA_WIDTH  The lease's width, `N` or `MIN:PREF` slots
#                           (default: `1:<host CPUs>`).
#   AH_TEST_RUNQUOTA        `off` runs the command without a lease. `RQ=`
#                           (set and empty) does the same, as for every bridge.
#   TMUX_TEST_SOCKET        Override worktree-specific tmux test socket name
#   AGENTHARBORFS_BUMP_BACKING_DIR
#                           Set by this wrapper to a worktree-local scratch
#                           directory for FSKit capacity-mode BumpAllocator
#                           sparse files.
#   AH_TEST_TEMP_CLEANUP_MINUTES
#                           Minimum age, in minutes, for Agent Harbor-owned
#                           stale temp directories removed during startup
#                           cleanup (default: 120).
#   AH_TEST_TMPDIR_BASE     Explicit parent directory for the per-worktree temp
#                           root. Overrides the per-platform default chosen
#                           below: `<volume>/ah-temp/<hash>` on Windows,
#                           `$HOME/.aht-<hash>` elsewhere (`/var/tmp/.aht-<hash>`
#                           on Linux when HOME is too long for AF_UNIX
#                           socket paths). Accepts a
#                           Windows-native or an MSYS-style path on Windows; it
#                           is normalized.
#   TMPDIR / TEMP / TMP     Exported to the per-run temp root. All three are
#                           needed on Windows — see the block that sets them.
#   AH_TEST_LOG_FILE        The log file every `ah` a test starts writes to
#                           (exported as AH_LOG_FILE; default: `ah-logs/
#                           agent-harbor.log` in the per-run temp root). An
#                           inherited AH_LOG_FILE is never kept.
#   AH_MANAGED_CONFIG       Exported, when unset, to `no-managed-config.toml`
#                           in the per-run temp root, a file that does not
#                           exist, so no test loads the host's managed
#                           configuration layer. A caller's value is kept.
#   AH_TEST_MIN_FREE_DISK_GB
#                           Minimum free space, in GiB, required on the volumes
#                           holding the Cargo target directory and the test temp
#                           root before the suite is allowed to start (default:
#                           20). Set to "0" or "none" to disable the check. See
#                           the disk-space pre-flight block below for why this
#                           is a hard error rather than a tracked skip, and
#                           docs/contributors/Cargo-Target-Disk-Policy.md for
#                           what to reclaim, in what order, when it fires --
#                           the override buys a run, it does not buy space.

set -euo pipefail

if [[ $# -eq 0 ]]; then
  echo "Usage: $0 <command> [args...]" >&2
  exit 1
fi

_wt_root=$(git rev-parse --show-toplevel 2>/dev/null || true)
if [[ -n "$_wt_root" ]]; then
  _wt_hash=$(printf '%s' "$_wt_root" | md5sum | cut -c1-8)
  _wt_name=$(basename "$_wt_root")
fi

# Windows hosts run this script under MSYS / Git Bash. Detect that once: the
# temp-root handling below has to export the Windows-native TEMP/TMP variables
# in addition to POSIX TMPDIR, and has to hand out Windows-native paths.
case "$(uname -s 2>/dev/null || echo unknown)" in
MINGW* | MSYS* | CYGWIN* | Windows_NT) _is_windows=1 ;;
*) _is_windows=0 ;;
esac

# ── Windows: a PATH cmd.exe can still search ──────────────────────────────
# Past 8191 characters cmd.exe resolves no bare command name at all, so every
# `cmd /c` a test runs — directly or inside `ah sandbox` — fails with "'ping'
# is not recognized". The user's PATH, the dev env and nextest's per-test
# prefix together exceeded that on the Windows dev host, mostly through
# entries naming directories that no longer exist. Drop duplicate and missing
# entries (keeping missing ones inside this checkout, which a step of the run
# may create); lookups are unchanged. See scripts/lib/windows-search-path.sh.
if ((_is_windows)); then
  # shellcheck source=lib/windows-search-path.sh
  source "$(dirname "${BASH_SOURCE[0]}")/lib/windows-search-path.sh"
  _path_dropped_log="$(mktemp)"
  PATH="$(ah_windows_search_path_normalize "$PATH" "${_wt_root:-$PWD}" 2>"$_path_dropped_log")"
  export PATH
  echo "PATH: removed $(grep -c '^dropped duplicate ' "$_path_dropped_log") duplicate and $(grep -c '^dropped missing ' "$_path_dropped_log") missing entries (cmd.exe searches at most ${AH_CMD_EXE_MAX_SEARCHABLE_PATH_CHARS} characters)"
  rm -f "$_path_dropped_log"
fi

# Some `just test-*` recipes use a shebang body and therefore bypass Just's
# configured scripts/nix-env.sh shell. Establish the same Cargo boundary here
# so every wrapped Unix test build gets checkout-local workspace-member
# artifacts, even when callers deliberately share CARGO_TARGET_DIR across
# worktrees. This intentionally replaces an inherited workspace wrapper; user
# compiler caches belong in RUSTC_WRAPPER, which Cargo nests around this one.
#
# Native Windows Cargo cannot execute a Bash compiler wrapper. The supported
# DIY entrypoint does not configure a shared CARGO_TARGET_DIR, so Cargo's
# target/ remains checkout-local; preserve that boundary and any intentional
# native wrapper.
if ((!_is_windows)); then
  _runner_script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
  _runner_workspace_wrapper="${_runner_script_dir}/rustc-workspace-wrapper.sh"
  if [[ ! -x "${_runner_workspace_wrapper}" ]]; then
    echo "ERROR: missing executable workspace compiler wrapper: ${_runner_workspace_wrapper}" >&2
    exit 1
  fi
  export RUSTC_WORKSPACE_WRAPPER="${_runner_workspace_wrapper}"
fi

# Normalize a path into the form the host's *native* tooling understands.
#
# On Windows that is the drive-qualified, forward-slash "mixed" form
# (`D:/ah/dev`). Win32, rustc and Rust's `std::path` all accept it verbatim,
# and so do the MSYS tools (`find`, `mktemp`, `rm`) this script and its
# children use — so one value can serve TMPDIR, TEMP and TMP alike. The
# MSYS-only form (`/d/ah/dev`) must NOT be handed to a Windows-native process:
# it is not absolute to Win32, so it silently resolves against the current
# drive root. Everywhere else this is the identity function.
native_path() {
  if ((_is_windows)) && command -v cygpath >/dev/null 2>&1; then
    cygpath -m "$1"
  else
    printf '%s\n' "$1"
  fi
}

# Volume prefix (`D:`) of a path, or the empty string when it has none (a UNC
# share, or a non-Windows host). Callers always append `/<name>` to it, so the
# drive-relative meaning of a bare `D:` is never exercised.
windows_volume_root() {
  local path
  path="$(native_path "$1")"
  case "$path" in
  [A-Za-z]:*) printf '%s\n' "${path:0:2}" ;;
  *) printf '%s\n' "" ;;
  esac
}

TARGET_ROOT="${CARGO_TARGET_DIR:-${_wt_root:-$PWD}/target}"
_inherited_suite_run_id="${AH_TEST_SUITE_RUN_ID:-}"
_inherited_test_tmpdir="${AH_TEST_TMPDIR:-}"
_inherited_ah_home="${AH_HOME:-}"
_inherited_daemon_pid_file="${AH_DAEMON_PID_FILE:-}"
_inherited_daemon_control_sock="${AH_DAEMON_CONTROL_SOCK:-}"
_inherited_webui_pid_file="${AH_WEBUI_PID_FILE:-}"
_inherited_socket_dir="${AH_SOCKET_DIR:-}"
_inherited_chroot_staging="${AH_SANDBOX_CHROOT_STAGING:-}"
_inherited_managed_config="${AH_MANAGED_CONFIG:-}"

# ── Ambient Agent Harbor identity the suite must not inherit ─────────────
# Two classes of `AH_*` variable reach a developer's shell without naming the
# build under test, and every `ah` a test starts would act on them: an
# installed Agent Harbor's identity (`AH_BIN` and its deployment paths) and
# the session of an agent `ah` launched. The lists, and why each variable is
# on them, are in scripts/lib/ambient-ah-vars.sh, which the nextest guard
# shares to refuse a run that skipped this script and kept them.
# shellcheck source=lib/ambient-ah-vars.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/ambient-ah-vars.sh"
unset "${AH_INSTALLED_AH_VARS[@]}" "${AH_SESSION_AH_VARS[@]}"

# ── The test snapshots daemon ─────────────────────────────────────────────
# Select this checkout's per-worktree snapshots daemon (the test daemon
# `scripts/start-ah-fs-snapshots-daemon.sh` starts, which serves only the test
# pool's dataset) and the worktree-isolated state paths. The dev shell does not
# select it: every `ah` started there that is not a test reaches the production
# daemon, so each test entry point selects it itself
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode"; guarded by
# scripts/check_test_daemon_selection.py). Exported before anything below runs,
# so the cleanup and leak checks this script performs see the same daemon.
export AH_DEV_MODE=1

# Tests see Agent Harbor's interface in English whatever the developer's own
# locale, so golden output never depends on the host (specs/Localization.md
# § Tests, "Pinned test locales"). A test about negotiation injects its own
# environment view instead of reading this.
export AH_LOCALE=en

# ── Worktree-specific tmux test socket ────────────────────────────────────
# Derive a unique TMUX_TEST_SOCKET per git worktree to prevent cross-fire
# between parallel test runs.  The Rust code in ah-mux/src/tmux.rs already
# respects TMUX_TEST_SOCKET as highest-priority socket override.
#
# Mirrors the workspace_identifier() pattern from ah-domain-types: {dirname}-{hash}
if [[ -z "${TMUX_TEST_SOCKET:-}" ]]; then
  if [[ -n "$_wt_root" ]]; then
    export TMUX_TEST_SOCKET="ah-test-${_wt_name}-${_wt_hash}"
  else
    export TMUX_TEST_SOCKET="ah-test-guard"
  fi
fi
echo "TMUX_TEST_SOCKET=$TMUX_TEST_SOCKET"

if [[ -n "${_wt_root:-}" ]]; then
  export AH_TEST_WORKTREE_ROOT="$_wt_root"
fi

# Every wrapper invocation owns only the processes that inherit this identity.
# This is deliberately regenerated by nested wrappers: test binaries sometimes
# invoke another `just test-*` target while the outer nextest process is still
# running, and worktree identity alone cannot distinguish those live suites.
#
# An `ah` daemon started under this wrapper inherits the identity too and is
# bound to it: it shuts itself down once this process is gone or its start
# time no longer matches, even after a SIGKILL of the whole run
# (crates/ah-cli/src/daemon/test_run_binding.rs, specs/Auto-Daemonization.md
# § "Test-run binding"). AH_TEST_SUITE_RUN_ID is what check-test-daemons.sh
# finds this run's survivors by when the suite command ends.
suite_owner_start_identity() {
  local stat fields_after_comm
  if [[ -r "/proc/$$/stat" ]]; then
    stat="$(<"/proc/$$/stat")" || return 1
    fields_after_comm=${stat##*) }
    [[ "$fields_after_comm" != "$stat" ]] || return 1
    set -- $fields_after_comm
    [[ "$#" -ge 20 ]] || return 1
    printf '%s\n' "${20}"
  else
    # No /proc (macOS): the start second as `lstart` in the C locale and in
    # UTC, marked ` UTC`, e.g. `Tue Nov  3 09:14:05 2026 UTC`. The daemon
    # compares it with the owner's kernel start second, so neither the locale
    # nor the time zone of the process that reads it may change its spelling
    # (test_run_binding::parse_utc_lstart).
    local lstart
    lstart="$(LC_ALL=C TZ=UTC0 ps -o lstart= -p "$$" 2>/dev/null | awk '{$1 = $1; print}')"
    [[ -n "$lstart" ]] || return 1
    printf '%s UTC\n' "$lstart"
  fi
}

export AH_TEST_SUITE_RUN_ID
AH_TEST_SUITE_RUN_ID="$({
  printf '%s\0%s\0%s\0%s\0' "$$" "$RANDOM" "$RANDOM" "$(date +%s)"
} | md5sum | cut -c1-32)"
export AH_TEST_SUITE_OWNER_PID="$$"
export AH_TEST_SUITE_OWNER_START_TIME
AH_TEST_SUITE_OWNER_START_TIME="$(suite_owner_start_identity)"
if [[ -z "$AH_TEST_SUITE_OWNER_START_TIME" ]]; then
  echo "ERROR: could not determine test-suite wrapper process start identity" >&2
  exit 1
fi

# The registry is the conservative fallback on platforms such as macOS where
# another process's inherited environment cannot be read exactly. As long as a
# different live wrapper is registered, broad worktree cleanup is suppressed;
# the last wrapper to exit can still reclaim unmarked legacy children.
export AH_TEST_SUITE_REGISTRY_DIR="$TARGET_ROOT/test-runtime/test-suite-owners"
mkdir -p "$AH_TEST_SUITE_REGISTRY_DIR"
AH_TEST_SUITE_REGISTRY_DIR="$(cd "$AH_TEST_SUITE_REGISTRY_DIR" && pwd -P)"
_suite_owner_file="$AH_TEST_SUITE_REGISTRY_DIR/$AH_TEST_SUITE_RUN_ID"
_suite_owner_file_tmp="$_suite_owner_file.tmp-$$"
printf '%s\n%s\n' "$AH_TEST_SUITE_OWNER_PID" "$AH_TEST_SUITE_OWNER_START_TIME" \
  >"$_suite_owner_file_tmp"
mv "$_suite_owner_file_tmp" "$_suite_owner_file"
echo "AH_TEST_SUITE_RUN_ID=$AH_TEST_SUITE_RUN_ID"

# ── Pruning inside the shared target dir ──────────────────────────────────
# Several sessions build into one $CARGO_TARGET_DIR at different revisions,
# and each new checkout adds a full set of workspace-member units to it.
# scripts/prune-cargo-target-units.sh keeps it within a per-profile cap, least
# recently used first (docs/contributors/Cargo-Target-Disk-Policy.md § 7). It
# runs here, before and after the suite, because only this wrapper knows when
# a suite starts and ends: the use-stamp written at the start keeps this
# suite's units from every other session's pruning while it runs, and the
# record written at the end is how a unit Cargo found fresh (and so never
# rewrote) still counts as used.
#
# The stamp and the record are written even when pruning is off, so that
# sessions which do prune still see this one. Pruning itself is skipped with
# AH_CARGO_TARGET_LRU=0 (the switch the dev-shell sweep honours) and on GitHub
# Actions (runners sweep from their workflows). A wrapper nested inside
# another suite does neither: its tests are time-bound, recording costs a walk
# of every fingerprint, and the outer suite's stamp already covers every unit
# written while it runs, which its record then names. Nor does a host that is
# neither Linux nor macOS, where the pruner cannot see holders and refuses. On
# macOS (lsof backend) the stamp matters as much as on Linux: the scheduled
# prune (scripts/prune-cargo-target-root.sh) runs there too, and without it a
# running suite's units that are fresh but days old would look unused.
#
# It never blocks or fails the suite: it is time-bounded
# (AH_CARGO_TARGET_PRUNE_TIMEOUT_SECONDS, default 120), rate-limited per target
# dir (AH_CARGO_TARGET_PRUNE_INTERVAL_MINUTES, default 10), skipped when
# another run holds the dir's lock, and its status is ignored. Its full output
# goes to <target>/.unit-prune/prune.log; one summary line is printed.
#
# Only for a target dir under the shared `cargo-target` root: an in-tree
# `target/` is one checkout's, and the pruner refuses any other.
cargo_target_prune() {
  local phase="$1" out args=()
  ((_is_windows)) && return 0
  case "$(uname -s)" in Linux | Darwin) ;; *) return 0 ;; esac
  [[ -z "$_inherited_suite_run_id" ]] || return 0
  [[ "$(basename "$(dirname "$TARGET_ROOT")")" == cargo-target ]] || return 0
  args=("--target=$TARGET_ROOT" "--run-id=$AH_TEST_SUITE_RUN_ID" "--checkout=${_wt_root:-$PWD}")
  if [[ "$phase" == start ]]; then
    args+=(--suite-start "--owner-pid=$$")
  else
    args+=(--suite-end)
  fi
  if [[ "${AH_CARGO_TARGET_LRU:-1}" == 0 || -n "${GITHUB_ACTIONS:-}" ]]; then
    args+=(--no-prune)
  else
    args+=("--min-interval-minutes=${AH_CARGO_TARGET_PRUNE_INTERVAL_MINUTES:-10}")
  fi
  local bound=()
  command -v timeout >/dev/null 2>&1 && bound=(timeout "${AH_CARGO_TARGET_PRUNE_TIMEOUT_SECONDS:-120}")
  out="$("${bound[@]}" "$(dirname "$0")/prune-cargo-target-units.sh" "${args[@]}" </dev/null 2>&1)" || true
  if [[ -n "$out" ]]; then
    if [[ -d "$TARGET_ROOT/.unit-prune" ]]; then
      printf '%s\n' "$out" >>"$TARGET_ROOT/.unit-prune/prune.log" 2>/dev/null || true
    fi
    echo "cargo-target prune ($phase): ${out##*$'\n'}"
  fi
  return 0
}
cargo_target_prune start

cleanup_test_processes() {
  local phase="${1:-cleanup}"
  if [[ -n "${_wt_root:-}" ]]; then
    if [[ "$phase" == "startup" ]]; then
      # A nested wrapper inherits the outer suite's temp root. Startup cleanup
      # is a stale-process scan, not a claim on that live outer namespace.
      AH_TEST_TMPDIR="" AH_TEST_WORKTREE_ROOT="$_wt_root" \
        bash "$(dirname "$0")/cleanup-test-processes.sh" "$phase" || true
    else
      AH_TEST_WORKTREE_ROOT="$_wt_root" bash "$(dirname "$0")/cleanup-test-processes.sh" "$phase" || true
    fi
  fi
}

cleanup_test_processes startup

# ── Test tmux servers whose test is gone ──────────────────────────────────
# A private tmux server daemonizes out of its test's process group, so a test
# killed by a timeout runs no `Drop` to stop it. Reclaim any such leftover
# now (from a previous run, or from a test without the owner watchdog);
# `cleanup_test_suite` fails the run if one is found when it ends. See
# scripts/check-test-tmux-servers.sh.
"$(dirname "$0")/check-test-tmux-servers.sh" startup || true

# ── Stale temp-dir sweep: platform temp root only ─────────────────────────
# cleanup-agent-harbor-test-tempdirs.sh reclaims Agent Harbor-marked directories
# that a CRASHED run left in the PLATFORM temp root (the AgentHarborFS/sandbox
# prefixes and `.tmp*` marker dirs it lists). It defaults its root to TMPDIR,
# and it must never be handed a suite's per-run temp root: that root is a LIVE
# namespace holding the `tempfile::TempDir` fixtures of every test currently
# executing, and the sweep's age gate (AH_TEST_TEMP_CLEANUP_MINUTES, 2h by
# default) stops protecting them as soon as the run itself outlives the gate.
#
# A nested wrapper inherits exactly that: test binaries invoke this script while
# the outer nextest process is still running, so TMPDIR points at the ENCLOSING
# suite's `run-<pid>` root. Sweeping it deleted the outer run's live fixtures —
# one observed nested invocation removed 169 directories out from under the
# suite that spawned it — and paid a `mount` + `ps -A` + `du -sk` probe per
# directory, which stretched a single wrapper invocation from ~3s to over a
# minute late in a long run and timed out every `run_test_suite_*` case in
# crates/cargo-test-catalog/tests/nextest_resource_config_tests.rs. The
# per-worktree block below already prunes its own aged `run-*` roots, so
# declining them here reclaims nothing less.
#
# Two independent recognizers, because neither alone is complete. The inherited
# AH_TEST_TMPDIR names the outer run root exactly, whatever it is called — but
# tests that probe this wrapper's own defaults clear that variable while TMPDIR
# still points into the live root. The name shape catches those, and it is the
# shape this very script hands out a few blocks below.
_tempdir_sweep_root="${AH_TEST_TEMP_ROOT:-${TMPDIR:-/tmp}}"
_tempdir_sweep_declined=""
if [[ -n "$_inherited_test_tmpdir" ]] &&
  [[ "$_tempdir_sweep_root" == "$_inherited_test_tmpdir" ||
    "$_tempdir_sweep_root" == "$_inherited_test_tmpdir"/* ]]; then
  _tempdir_sweep_declined="inherited AH_TEST_TMPDIR"
else
  case "$_tempdir_sweep_root" in
  # `<base>/.aht-<hash>/run-<pid>` everywhere, `<volume>/ah-temp/<hash>/run-<pid>`
  # on Windows. `case` globs span `/`, so a path deeper inside a run root matches.
  */.aht-*/run-* | */ah-temp/*/run-*)
    _tempdir_sweep_declined="per-run temp root name shape"
    ;;
  esac
fi
if [[ -n "$_tempdir_sweep_declined" ]]; then
  echo "Skipping stale temp sweep: $_tempdir_sweep_root is a live suite run root ($_tempdir_sweep_declined)" >&2
else
  AH_TEST_TEMP_ROOT="$_tempdir_sweep_root" \
    "$(dirname "$0")/cleanup-agent-harbor-test-tempdirs.sh" || true
fi
cleanup_test_suite() {
  local status=$?
  rm -f "$_suite_owner_file"
  # Daemons of THIS run that outlived their tests fail the run, even when the
  # tests passed: found by this run's AH_TEST_SUITE_RUN_ID in their
  # environment, reported and stopped (scripts/check-test-daemons.sh). Before
  # the cleanup below, which would stop them silently; that cleanup stays for
  # daemons the identity does not reach (older binaries, scrubbed env).
  if ! "$(dirname "$0")/check-test-daemons.sh" && [[ "$status" -eq 0 ]]; then
    status=1
  fi
  # Unregister before cleanup so simultaneous exits cannot each observe the
  # other as live, suppress broad cleanup, and then both disappear. Once every
  # exiting wrapper has unregistered, at least one cleanup pass can reclaim
  # unmarked legacy children; suite-tagged Linux children remain attributable
  # through their inherited environment and owner start identity.
  cleanup_test_processes exit
  if ! "$(dirname "$0")/check-test-tmux-servers.sh" exit && [[ "$status" -eq 0 ]]; then
    status=1
  fi
  if [[ -n "${_owned_off_drive_tmpdir:-}" ]]; then
    rm -rf "$(cygpath -u "$_owned_off_drive_tmpdir")" 2>/dev/null || true
  fi
  if [[ -n "${_real_agent_homes_state+set}" ]]; then
    if ! printf '%s\n' "$_real_agent_homes_state" |
      "$(dirname "$0")/check-real-agent-homes.sh" verify &&
      [[ "$status" -eq 0 ]]; then
      status=1
    fi
  fi
  if [[ -n "${_real_git_worktrees_state+set}" ]]; then
    if ! printf '%s\n' "$_real_git_worktrees_state" |
      "$(dirname "$0")/check-real-git-worktrees.sh" verify &&
      [[ "$status" -eq 0 ]]; then
      status=1
    fi
  fi
  cargo_target_prune end
  exit "$status"
}
trap cleanup_test_suite EXIT

# ── Worktree-local AgentHarborFS scratch files ──────────────────────────────────
# Capacity-mode FSKit BumpAllocator mounts create sparse `.raw` files via
# agentharborfs-core. When the FSKit extension creates them with the platform temp
# default, macOS places them under the app-extension container's Data/tmp.
# Crashed or interrupted test runs can leave many large files there, eventually
# exhausting the host filesystem. Keep new files under the current worktree and
# delete stale worktree-local plus legacy container files at the start of each
# test run. Startup cleanup is intentional: it also handles SIGKILL/crash cases
# where exit traps cannot run.
cleanup_agentharborfs_bump_backing_files() {
  if [[ -n "${AGENTHARBORFS_BUMP_BACKING_DIR:-}" ]]; then
    case "$AGENTHARBORFS_BUMP_BACKING_DIR" in
    "$_wt_root"/target/*)
      rm -rf "$AGENTHARBORFS_BUMP_BACKING_DIR"
      mkdir -p "$AGENTHARBORFS_BUMP_BACKING_DIR"
      ;;
    *)
      echo "WARNING: refusing to clean non-worktree AGENTHARBORFS_BUMP_BACKING_DIR=$AGENTHARBORFS_BUMP_BACKING_DIR" >&2
      ;;
    esac
  fi

  if [[ "$(uname -s)" == "Darwin" ]]; then
    local legacy_tmp="$HOME/Library/Containers/com.agentharbor.AgentHarbor.AgentHarborFS/Data/tmp"
    if [[ -d "$legacy_tmp" ]]; then
      find "$legacy_tmp" -maxdepth 1 -name 'agentharborfs-bump-*.raw' -type f -delete 2>/dev/null || true
    fi
  fi
}

if [[ -n "${_wt_root:-}" ]]; then
  export AGENTHARBORFS_BUMP_BACKING_DIR="$_wt_root/target/agentharborfs-bump-backstores"
  cleanup_agentharborfs_bump_backing_files
  echo "AGENTHARBORFS_BUMP_BACKING_DIR=$AGENTHARBORFS_BUMP_BACKING_DIR"
fi

# ── File-creation mode ────────────────────────────────────────────────────
# Tests that create files and then assert their mode bits (e.g. that a stat
# through AgentHarborFS preserves a lower file's 0644, or that a tracked
# archive keeps 0755) assume the conventional 022 umask. Service accounts
# often run with 077 (the persistent CI runners do), which turns those into
# 0600/0711 and fails the assertion without exercising anything. Tests that
# care about a restrictive or permissive umask set their own.
umask 022

# ── Interactive shell ─────────────────────────────────────────────────────
# tmux panes, terminal executors and other PTY fixtures launch `$SHELL`. A
# service account's login shell is often nologin/false (the persistent NixOS
# CI runners are system users, and systemd exports their passwd shell as
# SHELL), so every such pane exits at once and, e.g., the tmux server dies
# before the first split-window. Substitute bash only in that case.
if ((!_is_windows)); then
  case "${SHELL:-}" in
  "" | */nologin | */false)
    if _ah_bash="$(command -v bash)"; then
      export SHELL="$_ah_bash"
    fi
    ;;
  esac
fi

# ── Worktree-local test temp files ────────────────────────────────────────
# Several e2e suites create large recordings, imported snapshots, databases,
# and dev-server state through tempfile APIs. On Linux, the default /tmp is
# often rootfs-sized and can fill during a full nextest run even when the
# worktree filesystem has ample space. On Windows the equivalent hazard is the
# system volume: the OS temp dir lives on it, it is usually the smallest volume
# on a dev box, and a full-suite run writes gigabytes. Keep test temp files
# outside the repository and short enough for Unix-domain socket tests by
# default; repository discovery tests intentionally assert that temp dirs are
# not inside the current repo.
if [[ -n "${_wt_root:-}" ]]; then
  _default_test_tmpdir=""
  if [[ -z "${AH_TEST_TMPDIR:-}" || -n "$_inherited_suite_run_id" ]]; then
    if [[ -n "${AH_TEST_TMPDIR_BASE:-}" ]]; then
      _test_tmp_base="$AH_TEST_TMPDIR_BASE"
    elif ((_is_windows)); then
      # Windows: root the temp tree on the volume that holds the worktree —
      # the dev drive — instead of on $HOME. $HOME is `C:/Users/<user>` here,
      # so the "keep test temp off the crowded volume" intent of this block was
      # inverted on Windows: every run piled onto the system drive, which is
      # also where the un-redirected OS temp dir lives and is the volume that
      # actually runs out of space.
      #
      # The volume ROOT is preferred over the worktree's parent directory
      # because of path length. Windows' default MAX_PATH is 260 characters,
      # and a tempfile path plus a nested fixture tree plus a long test name
      # burns through that quickly; `D:/ah-temp/<hash>/run-<pid>/…` leaves the
      # most headroom and, unlike the worktree's parent, does not grow with how
      # deeply the checkout itself is nested. This follows the same reasoning
      # as the macOS branch below, which picks a short root because of the
      # ~104-byte `sockaddr_un` limit.
      #
      # Deriving the volume from the worktree keeps this host-agnostic: no
      # drive letter is hardcoded, and the temp tree always lands on the same
      # volume as the checkout and its `target/` directory.
      #
      # One named `ah-temp/` container holds every worktree's tree, rather than
      # scattering a `.aht-<hash>` directory per worktree across the volume
      # root: a hidden dot-directory is a unix convention that reads as clutter
      # at the root of a Windows drive, and a single well-known parent is what
      # makes the whole footprint obvious to a human and trivial to reclaim.
      _test_tmp_base="$(windows_volume_root "$_wt_root")"
      if [[ -n "$_test_tmp_base" ]]; then
        _test_tmp_base="${_test_tmp_base%/}/ah-temp"
      fi
      if [[ -z "$_test_tmp_base" ]] ||
        ! mkdir -p "$_test_tmp_base/${_wt_hash}" 2>/dev/null; then
        # No usable volume root (a UNC worktree, or a restrictive ACL on the
        # drive root). The worktree's parent is still on the dev volume and
        # still outside the repository, so it is the right fallback.
        _test_tmp_base="$(dirname "$_wt_root")/ah-temp"
      fi
      # The leaf is the bare hash: the `.aht-` prefix exists to keep the
      # directory recognisable and hidden when it sits directly in `$HOME`,
      # which is not where it lives here.
      _test_tmp_leaf="${_wt_hash}"
    elif [[ "$(uname -s)" == "Darwin" ]]; then
      # macOS sockaddr_un paths are limited to roughly 104 bytes. Persistent
      # runners commonly have a long HOME path, so tempfile-created sockets
      # fail before the test can exercise product behavior. /Users/Shared is
      # short and writable on standard macOS installations without placing the
      # whole suite below /tmp; AgentHarborFS deliberately routes conventional temp
      # roots outside its logical workspace. Linux keeps using HOME because its
      # full suite can outgrow a rootfs-sized /tmp.
      _test_tmp_base="/Users/Shared"
    else
      _test_tmp_base="${HOME:-$(dirname "$_wt_root")}"
      # Linux sockaddr_un paths stop at 108 bytes, and the deepest socket the
      # suite binds sits about 66 bytes below this base
      # (`/.aht-<hash>/run-<pid>/.tmpXXXXXX/public-sessions/session.sock`).
      # A service-account HOME such as a persistent CI runner's
      # `/var/lib/github-runner-work/<runner>` (44 bytes) overflows that, and
      # every such test fails with "path must be shorter than SUN_LEN" before
      # it reaches product code. Fall back to /var/tmp, which is disk-backed
      # (unlike a tmpfs /tmp), when HOME leaves too little headroom.
      if ((${#_test_tmp_base} > 32)) && [[ -d /var/tmp && -w /var/tmp ]]; then
        _test_tmp_base="/var/tmp"
      fi
    fi
    _test_tmp_base="${_test_tmp_base%/}"
    # `.aht-<hash>` everywhere the root sits in a shared home directory; the
    # Windows branch above overrides this with the bare hash because it already
    # nests under a named `ah-temp/` container.
    _test_tmp_root="$_test_tmp_base/${_test_tmp_leaf:-.aht-${_wt_hash}}"
    # Normalize once, so an operator-supplied AH_TEST_TMPDIR_BASE in MSYS
    # (`/d/scratch`) or backslash (`D:\scratch`) form still yields a root that
    # Windows-native children can resolve. Identity off Windows.
    _test_tmp_root="$(native_path "$_test_tmp_root")"
    mkdir -p "$_test_tmp_root"
    # The /var/tmp fallback is shared with other accounts; keep the tree private.
    if [[ "$_test_tmp_base" == /var/tmp ]]; then
      chmod 700 "$_test_tmp_root"
    fi
    find "$_test_tmp_root" -mindepth 1 -maxdepth 1 -type d -mmin +240 -exec rm -rf {} + \
      2>/dev/null || true
    _default_test_tmpdir="$_test_tmp_root/run-$$"
    export AH_TEST_TMPDIR="$_default_test_tmpdir"
  fi

  if [[ -n "$_default_test_tmpdir" ]]; then
    rm -rf "$AH_TEST_TMPDIR" 2>/dev/null || true
  fi
  mkdir -p "$AH_TEST_TMPDIR"

  export TMPDIR="$AH_TEST_TMPDIR"
  echo "TMPDIR=$TMPDIR"
  if ((_is_windows)); then
    # TMPDIR alone is a no-op for every Windows-native process in the suite.
    # Rust's `std::env::temp_dir()` consults TMP, then TEMP, then USERPROFILE,
    # then `GetTempPath()` — never TMPDIR (see library/std/src/sys/pal/windows/
    # os.rs). So with only TMPDIR exported, every `tempfile::TempDir`, every
    # `ah` child process and rustc's own scratch files silently landed in
    # `C:\Users\<user>\AppData\Local\Temp` instead of the per-run root: the
    # redirection above looked correct and reclaimed nothing, because the
    # age-based prune only ever walks the root we chose.
    #
    # All three are needed, not one instead of the other: MSYS tools invoked
    # further down the wrapper chain (`mktemp` in
    # scripts/with-ephemeral-postgres.sh, the xvfb wrapper's runtime dir) read
    # TMPDIR, while Windows-native children read TMP/TEMP.
    export TEMP="$AH_TEST_TMPDIR"
    export TMP="$AH_TEST_TMPDIR"
    echo "TEMP=$TEMP"
    echo "TMP=$TMP"
  fi

  # Keep daemon auto-start/discovery tests away from the developer's real
  # Agent Harbor daemon. Individual tests can still override these paths on
  # the child processes they launch, but the suite itself must not inherit a
  # developer daemon database: AH_DAEMON_DB_PATH takes precedence over
  # AH_HOME in the daemon and an inherited value would mix test migrations
  # with persistent host state.
  if [[ -z "${AH_HOME:-}" ||
    (-n "$_inherited_suite_run_id" && -n "$_inherited_test_tmpdir" &&
    "${AH_HOME:-}" == "$_inherited_test_tmpdir/ah-home") ]]; then
    export AH_HOME="$AH_TEST_TMPDIR/ah-home"
  fi
  if [[ -z "${AH_DAEMON_PID_FILE:-}" ||
    (-n "$_inherited_suite_run_id" && -n "$_inherited_ah_home" &&
    "$_inherited_daemon_pid_file" == "$_inherited_ah_home/server.pid") ]]; then
    export AH_DAEMON_PID_FILE="$AH_HOME/server.pid"
  fi
  if [[ -z "${AH_DAEMON_CONTROL_SOCK:-}" ||
    (-n "$_inherited_suite_run_id" && -n "$_inherited_test_tmpdir" &&
    "$_inherited_daemon_control_sock" == "$_inherited_test_tmpdir/agentharbor/daemon.sock") ]]; then
    export AH_DAEMON_CONTROL_SOCK="$AH_TEST_TMPDIR/agentharbor/daemon.sock"
  fi
  export AH_DAEMON_DB_PATH="$AH_HOME/daemon.sqlite"
  # A backstop, not a budget. The product bounds opening a session or daemon
  # database at five seconds (`run_sessions::LAUNCH_DATABASE_LOCK_WAIT`), which
  # is a decision about a person at a terminal: a launch that cannot reach the
  # database in that time goes on without it rather than appear to hang. The
  # suite is not a person at a terminal. Thousands of tests run in parallel,
  # each creating and migrating a database of its own in a temp directory of
  # its own, and on a loaded runner a first open crosses five seconds for
  # reasons that have nothing to do with the behaviour under test: fourteen
  # `ah-cli` cases failed that way on gpu-server-001, unwrapping the `None` an
  # exhausted bound returns. Raising it here moves the suite's bound only.
  export AH_LAUNCH_DB_WAIT_SECS="${AH_LAUNCH_DB_WAIT_SECS:-120}"
  if [[ -z "${AH_WEBUI_PID_FILE:-}" ||
    (-n "$_inherited_suite_run_id" && -n "$_inherited_ah_home" &&
    "$_inherited_webui_pid_file" == "$_inherited_ah_home/webui.pid") ]]; then
    export AH_WEBUI_PID_FILE="$AH_HOME/webui.pid"
  fi
  if [[ -z "${AH_SOCKET_DIR:-}" ||
    (-n "$_inherited_suite_run_id" && -n "$_inherited_test_tmpdir" &&
    "$_inherited_socket_dir" == "$_inherited_test_tmpdir/sockets") ]]; then
    export AH_SOCKET_DIR="$AH_TEST_TMPDIR/sockets"
  fi
  if [[ -z "${AH_SANDBOX_CHROOT_STAGING:-}" ||
    (-n "$_inherited_suite_run_id" && -n "$_inherited_test_tmpdir" &&
    "$_inherited_chroot_staging" == "$_inherited_test_tmpdir/ah-sandbox-chroot") ]]; then
    export AH_SANDBOX_CHROOT_STAGING="$AH_TEST_TMPDIR/ah-sandbox-chroot"
  fi
  # Every `ah` a test starts (the CLI, the daemon it auto-starts, a recorder)
  # and the mock agent log to `AH_LOG_FILE` when it is set, and otherwise to
  # their standard per-user path, which `AH_HOME` does not move:
  # `%APPDATA%\agent-harbor\{agent-harbor,daemon}.log` on Windows,
  # `~/.local/share/agent-harbor/` on Linux, `~/Library/Logs/` on macOS. Test
  # runs appended to the developer's real logs that way. Tests that need a
  # log of their own still set `AH_LOG_FILE` on the child.
  #
  # An inherited `AH_LOG_FILE` is never kept (it is dropped with the session
  # variables above): in the shell of an agent Agent Harbor launched it is
  # that session's log, the developer's real one. A run that wants its logs
  # elsewhere names the file for the suite with `AH_TEST_LOG_FILE`.
  export AH_LOG_FILE="${AH_TEST_LOG_FILE:-$AH_TEST_TMPDIR/ah-logs/agent-harbor.log}"
  # The per-user cache, data and state roots, which `AH_HOME` does not move
  # either: the VM image cache (`vm-images/index.json`) and build work dirs
  # (`vm-work/`) live under `$XDG_CACHE_HOME/agent-harbor`, and other stores
  # under `$XDG_DATA_HOME` / `$XDG_STATE_HOME` (falling back to `~/.cache`,
  # `~/.local/share`, `~/.local/state`). An inherited value is not kept: on a
  # Windows host with a user-wide `XDG_CACHE_HOME=%LOCALAPPDATA%` that inherited
  # value is the developer's real profile, which the VM build tests filled
  # with `ah-macos-tahoe-smoke` index entries. A run that wants other roots
  # names them for the suite explicitly with `AH_TEST_XDG_CACHE_HOME`,
  # `AH_TEST_XDG_DATA_HOME` or `AH_TEST_XDG_STATE_HOME`.
  #
  # `XDG_CONFIG_HOME` is left alone: Agent Harbor's own configuration is
  # already isolated by `AH_HOME` (the first step of the user-config
  # resolution), while git, gh and nix read their configuration there, and
  # tests that commit or fetch need the developer's.
  export XDG_CACHE_HOME="${AH_TEST_XDG_CACHE_HOME:-$AH_TEST_TMPDIR/xdg-cache}"
  export XDG_DATA_HOME="${AH_TEST_XDG_DATA_HOME:-$AH_TEST_TMPDIR/xdg-data}"
  export XDG_STATE_HOME="${AH_TEST_XDG_STATE_HOME:-$AH_TEST_TMPDIR/xdg-state}"
  # The root of the launches' capture directories. A launch removes closed
  # sessions' directories under it, and on macOS its default follows `HOME`,
  # which stays the developer's: without this, a test that builds a launch
  # could remove the developer's own captures. An inherited value is not kept.
  export AH_REQUEST_CAPTURE_ROOT="$XDG_CACHE_HOME/agent-harbor/request-capture"
  # The managed configuration layer (specs/Configuration.md § "The managed
  # layer"), which neither `AH_HOME` nor `HOME` moves either: with
  # `AH_MANAGED_CONFIG` unset, every `ah` a test starts loads the host's
  # per-account file beside the system file (`/etc/agent-harbor/users/
  # <account>.toml`). A NixOS fleet host's file declares a real server with an
  # API key and `enroll = true`, and test daemons signed in to it and asked to
  # enroll. A named file that does not exist is no layer and no error, so the
  # run names one in its own temp root that nothing creates. A value the
  # caller set is kept (a test that wants a managed layer names its own file
  # on the child it starts); one an enclosing run exported is replaced, like
  # the paths above. A test of the default per-account derivation unsets the
  # variable itself and points the system file into a temporary tree.
  if [[ -z "${AH_MANAGED_CONFIG:-}" ||
    (-n "$_inherited_suite_run_id" && -n "$_inherited_test_tmpdir" &&
    "$_inherited_managed_config" == "$_inherited_test_tmpdir/no-managed-config.toml") ]]; then
    export AH_MANAGED_CONFIG="$AH_TEST_TMPDIR/no-managed-config.toml"
  fi
  # Windows keeps per-user state under `%LOCALAPPDATA%` and `%APPDATA%`, which
  # `AH_HOME` and the XDG variables do not move: the shared AgentHarborFS mount
  # (`%LOCALAPPDATA%\AgentHarbor\agentharborfs`, served by a host that outlives
  # the test that started it), browser profiles, agent package caches
  # (`copilot`, `amp`), `ah\git-worktrees`. A suite run on the developer's
  # environment mounted their worktree there and left the host running. Both
  # are pointed into the run's temp dir, unless the caller names them for the
  # suite with `AH_TEST_LOCALAPPDATA` / `AH_TEST_APPDATA`.
  #
  # The toolchain's own caches stay where they are, pinned through each tool's
  # documented override when the caller has not set one: npm, Yarn, pip, uv and
  # Go keep their package caches, repro its tool store, Playwright its
  # browsers. Without the pins a run re-downloads them (and cannot, offline).
  # Nothing from the real `%APPDATA%` is pinned: no test runs the gh CLI,
  # and pinning `GH_CONFIG_DIR` only handed tests its writable login.
  # `CARGO_HOME` and `RUSTUP_HOME` default under `%USERPROFILE%`, which is
  # not moved.
  if ((_is_windows)); then
    _real_localappdata="${LOCALAPPDATA:-}"
    _pin_tool_dir() { # <variable> <directory>: export the variable when unset and the directory exists
      if [[ -z "${!1:-}" && -n "$2" && -d "$(cygpath -u "$2")" ]]; then
        export "$1=$2"
      fi
    }
    if [[ -n "$_real_localappdata" ]]; then
      _pin_tool_dir npm_config_cache "$_real_localappdata\\npm-cache"
      _pin_tool_dir YARN_CACHE_FOLDER "$_real_localappdata\\Yarn\\Cache"
      _pin_tool_dir PIP_CACHE_DIR "$_real_localappdata\\pip\\cache"
      _pin_tool_dir UV_CACHE_DIR "$_real_localappdata\\uv\\cache"
      _pin_tool_dir GOCACHE "$_real_localappdata\\go-build"
      _pin_tool_dir PLAYWRIGHT_BROWSERS_PATH "$_real_localappdata\\ms-playwright"
      _pin_tool_dir REPRO_STORE_ROOT "$_real_localappdata\\repro\\store"
    fi
    # Tests that need a second drive (the Windows sandbox's shim logs must not
    # sit on the drive it redirects) used to find one as `%LOCALAPPDATA%\Temp`,
    # i.e. in the developer's profile, and left their logs and fixtures there.
    # Give them a scratch directory of this run on the profile's drive instead,
    # outside the profile, when that drive differs from the run's; it is
    # removed when the run ends. A caller can name another one with
    # `AH_TEST_OFF_DRIVE_TMPDIR`.
    _run_drive="$(cygpath -w "$AH_TEST_TMPDIR" | cut -c1 | tr '[:lower:]' '[:upper:]')"
    _profile_drive="$(printf '%s' "$_real_localappdata" | cut -c1 | tr '[:lower:]' '[:upper:]')"
    if [[ -z "${AH_TEST_OFF_DRIVE_TMPDIR:-}" && -n "$_profile_drive" && "$_profile_drive" != "$_run_drive" ]]; then
      _owned_off_drive_tmpdir="$_profile_drive:\\ah-temp-offdrive\\$(basename "$AH_TEST_TMPDIR")"
      if mkdir -p "$(cygpath -u "$_owned_off_drive_tmpdir")" 2>/dev/null; then
        export AH_TEST_OFF_DRIVE_TMPDIR="$_owned_off_drive_tmpdir"
      else
        unset _owned_off_drive_tmpdir
      fi
    fi
    export LOCALAPPDATA="${AH_TEST_LOCALAPPDATA:-$(cygpath -w "$AH_TEST_TMPDIR/localappdata")}"
    export APPDATA="${AH_TEST_APPDATA:-$(cygpath -w "$AH_TEST_TMPDIR/appdata")}"
    mkdir -p "$(cygpath -u "$LOCALAPPDATA")" "$(cygpath -u "$APPDATA")"
  fi
  mkdir -p \
    "$AH_HOME" \
    "$(dirname "$AH_DAEMON_CONTROL_SOCK")" \
    "$AH_SOCKET_DIR" \
    "$AH_SANDBOX_CHROOT_STAGING" \
    "$(dirname "$AH_LOG_FILE")" \
    "$XDG_CACHE_HOME" \
    "$XDG_DATA_HOME" \
    "$XDG_STATE_HOME"
  echo "AH_HOME=$AH_HOME"
  echo "AH_DAEMON_PID_FILE=$AH_DAEMON_PID_FILE"
  echo "AH_DAEMON_CONTROL_SOCK=$AH_DAEMON_CONTROL_SOCK"
  echo "AH_DAEMON_DB_PATH=$AH_DAEMON_DB_PATH"
  echo "AH_SOCKET_DIR=$AH_SOCKET_DIR"
  echo "AH_SANDBOX_CHROOT_STAGING=$AH_SANDBOX_CHROOT_STAGING"
  echo "AH_LOG_FILE=$AH_LOG_FILE"
  echo "XDG_CACHE_HOME=$XDG_CACHE_HOME"
  echo "XDG_DATA_HOME=$XDG_DATA_HOME"
  echo "XDG_STATE_HOME=$XDG_STATE_HOME"
  echo "AH_REQUEST_CAPTURE_ROOT=$AH_REQUEST_CAPTURE_ROOT"
  echo "AH_MANAGED_CONFIG=$AH_MANAGED_CONFIG"
  if ((_is_windows)); then
    echo "LOCALAPPDATA=$LOCALAPPDATA"
    echo "APPDATA=$APPDATA"
  fi
fi

# ── Guard env var ─────────────────────────────────────────────────────────
# Signals to the nextest setup script that resource limits are in place.
# Bare `cargo nextest run` without this wrapper will fail early with a
# helpful error message (see .config/nextest.toml [script.resource-guard]).
export AH_TEST_RESOURCE_GUARD=1

# Forbid the cached-devshell installer from touching system paths. Stage tests
# run installer code with faked HOME/devshell dirs, but on machines with
# passwordless sudo the installer otherwise writes the exec wrapper to
# /usr/local/bin, breaking every later starting-point test in the run.
export AH_TEST_NO_SYSTEM_DEVSHELL_INSTALL=1

# Mark every process of the run as running under the test harness. A ZFS
# mutation such a process issues outside the ZFS test pool, or through the
# machine-wide snapshots daemon, fails loudly before it is sent
# (`ah_domain_types::test_harness`; nextest's own `NEXTEST` marks Rust test
# processes too, this also covers the non-Rust harnesses).
export AH_TEST_HARNESS=1

# Enable verbose logging in interpose shims so test failures capture full
# traces. These are only read at runtime by loaded shims — inert otherwise.
export AGENTHARBORFS_INTERPOSE_LOG=1
export STACKABLE_HOOKS_LOG=1

# ── Pre-flight: third-party agent CLI executability probes ────────────────
# Some third-party agent CLIs we drive in E2E tests ship as machine-code
# binaries that assume a specific CPU baseline (e.g. AVX2). When the host
# CPU lacks those instructions the binary SIGILLs the moment it runs,
# even for `--version` — and tests that spawn it surface as opaque
# initialize failures or hangs.
#
# We probe each binary once here, before any test starts, and on failure
# export a well-known env variable that the test code consults via
# `ci_skip_tracker::skip_if_env_set!`. Tests that depend on the binary
# then record a *tracked* skip (with reason) instead of failing or
# hanging — keeping the skip visible to the collect-skipped-tests
# reporter rather than silently green.
#
# The probe runs under `timeout` so a hang or coredump bounds quickly,
# and we never let the probe's exit status abort the suite (the explicit
# `|| rc=$?` capture absorbs `set -e`).
probe_agent_binary() {
  local bin=$1 env_var=$2 description=$3
  if ! command -v "$bin" >/dev/null 2>&1; then
    # Not on PATH at all — leave the existing `skip_if_binary_unavailable!`
    # checks to handle it. Don't set the incompat env var.
    return 0
  fi
  local rc=0
  timeout 5 "$bin" --version >/dev/null 2>&1 || rc=$?
  if [[ $rc -ne 0 ]]; then
    local reason
    case $rc in
    124) reason="--version timed out after 5s" ;;
    132) reason="--version crashed with SIGILL (probable CPU mismatch — e.g. needs AVX2)" ;;
    134) reason="--version crashed with SIGABRT" ;;
    139) reason="--version segfaulted" ;;
    *) reason="--version exited $rc" ;;
    esac
    export "$env_var=$reason"
    echo "WARN: $description: $reason; tests depending on $bin will skip (tracked)" >&2
  fi
}

# A wrapper started from inside a run (the cargo-test-catalog checks start
# dozens) inherits the outer run's results: each incompatibility variable the
# outer probe set, and this marker that it probed. `opencode-local --version`
# alone took 3s of a bare 7.4s wrapper run on hms (2026-10-29, load ~65), and
# up to its 5s bound under load. Measured on the ten wrapper-spawning checks in
# nextest_resource_config_tests at load 60-68: without this, three of them hit
# their 60s budget; with it, the slowest took 41s.
if [[ -z "${AH_TEST_AGENT_BINARY_PROBES_DONE:-}" ]]; then
  probe_agent_binary opencode-local AH_TEST_OPENCODE_INCOMPATIBLE \
    "OpenCode binary pre-flight"

  probe_agent_binary grok AH_TEST_GROK_INCOMPATIBLE \
    "Grok Build CLI binary pre-flight"
  export AH_TEST_AGENT_BINARY_PROBES_DONE=1
fi

# ── Pre-flight: FUSE runtime availability ────────────────────────────────
# Most macOS developers do NOT have macFUSE installed (it needs a system
# extension that requires user approval through System Settings and a
# reboot).  On those hosts, any test that mounts a FUSE filesystem fails
# with `dyld: Library not loaded: /usr/local/lib/libfuse.2.dylib`, or
# (worse) loads but immediately errors out from the mount syscall.
#
# Tests that exercise FUSE check `AH_TEST_FUSE_UNAVAILABLE` via
# `skip_if_env_set!` so a missing macFUSE produces a tracked, transparent
# skip instead of a panic or hang.
#
# Detection lives in scripts/lib/detect-fuse.sh (the shared source of truth,
# also sourced by the dev shell and the FUSE dev-workflow scripts). Sourcing it
# populates AH_TEST_FUSE_UNAVAILABLE via the same macFUSE-bundle probe. It
# honors an already-set value, so a reason cached by the dev shell survives.
# On Linux the richer probe below (ah health --fuse-preflight) refines this.
probe_macfuse_runtime() {
  local prev="${AH_TEST_FUSE_UNAVAILABLE:-}"
  source "$(dirname "$0")/lib/detect-fuse.sh"
  if [[ "$(uname -s)" == "Darwin" && -z "$prev" && -n "${AH_TEST_FUSE_UNAVAILABLE:-}" ]]; then
    echo "WARN: macFUSE runtime pre-flight: not installed; FUSE-dependent tests will skip (tracked)" >&2
  fi
}

probe_macfuse_runtime

# ── Pre-flight: Linux FUSE allow_other availability ───────────────────────
# AgentHarborFS mounts its FUSE filesystem with `allow_other` so sandboxed agent
# processes (which may run under a different uid) can see the mount. On Linux
# `allow_other` is only honored when the caller is root or `/etc/fuse.conf`
# enables `user_allow_other`; otherwise `fusermount` refuses the mount with:
#   "option allow_other only allowed if 'user_allow_other' is set in /etc/fuse.conf"
#
# We delegate the actual decision to the in-product probe
# (`ah health --fuse-preflight`, backed by `agentharborfs::fuse_preflight`) so the
# runner, `ah health`, and the test skip-guards all share one source of truth.
# If the `ah` binary isn't built yet we fall back to an equivalent bash check.
# On failure we export AH_TEST_FUSE_UNAVAILABLE so FUSE-dependent tests record
# a tracked skip via `ci_skip_tracker::skip_*_if_env_set!` instead of failing.
probe_fuse_allow_other_linux() {
  if [[ "$(uname -s)" != "Linux" ]]; then
    return 0
  fi
  # Don't clobber a reason already set (e.g. by another probe).
  if [[ -n "${AH_TEST_FUSE_UNAVAILABLE:-}" ]]; then
    return 0
  fi

  local ah_bin="$TARGET_ROOT/debug/ah"
  if [[ -x "$ah_bin" ]]; then
    local out rc=0
    out=$(timeout 15 "$ah_bin" health --fuse-preflight 2>/dev/null) || rc=$?
    if [[ $rc -ne 0 ]]; then
      local reason="${out#FUSE_PREFLIGHT_UNAVAILABLE }"
      [[ -z "$reason" || "$reason" == "$out" ]] && reason="FUSE preflight failed (rc=$rc)"
      export AH_TEST_FUSE_UNAVAILABLE="$reason"
      echo "WARN: FUSE pre-flight (ah health --fuse-preflight): $reason; FUSE-dependent tests will skip (tracked)" >&2
    fi
    return 0
  fi

  # Fallback bash-native check mirroring agentharborfs::fuse_preflight::probe().
  if [[ ! -e /dev/fuse ]]; then
    export AH_TEST_FUSE_UNAVAILABLE="/dev/fuse is missing (FUSE kernel module not available)"
    echo "WARN: FUSE pre-flight: /dev/fuse missing; FUSE-dependent tests will skip (tracked)" >&2
    return 0
  fi
  if [[ "$(id -u)" != "0" ]] && ! grep -Eq '^[[:space:]]*user_allow_other\b' /etc/fuse.conf 2>/dev/null; then
    export AH_TEST_FUSE_UNAVAILABLE="AgentHarborFS mounts use 'allow_other', but 'user_allow_other' is not enabled in /etc/fuse.conf and this process is not root. Remediation: uncomment 'user_allow_other' in /etc/fuse.conf (NixOS: programs.fuse.userAllowOther = true) and rebuild."
    echo "WARN: FUSE pre-flight: user_allow_other not enabled in /etc/fuse.conf; FUSE-dependent tests will skip (tracked)" >&2
  fi
}

probe_fuse_allow_other_linux

# Purpose-built Linux guests promise real FUSE coverage. Their harness sets
# this opt-in after independently proving that the non-root SSH user can open
# /dev/fuse and that exactly one user_allow_other directive is active. Preserve
# the general host wrapper's tracked-skip behavior unless that explicit guest
# contract is present.
ah_require_fuse_if_requested || exit $?

# ── Pre-flight: free disk space ───────────────────────────────────────────
# A full Rust suite writes tens of GB into $CARGO_TARGET_DIR and the per-run
# temp root before a single assertion executes. When the volume fills part-way
# through, the failure does NOT announce itself as a disk problem:
#   * rustc aborts with `LLVM ERROR: IO failure on output stream`, and the
#     truncated object file it leaves behind surfaces later as an unrelated
#     link error — one real occurrence was misread as `Permission denied` and
#     nearly attributed to a genuine defect;
#   * the run's own log files and JUnit report are themselves writes, so the
#     evidence needed to diagnose it is among the first things lost.
# Checking up front converts an afternoon of misattribution into one line.
#
# This is a hard error, not a tracked skip like the FUSE and agent-CLI probes
# above. Those degrade the suite to a smaller trustworthy subset; a full volume
# leaves no subset that can be trusted, because any test may be the one whose
# artifact was silently truncated.
#
# The threshold is a floor, not a prediction of the run's footprint. It only has
# to be large enough that the run fails on this message instead of on a corrupt
# object file, so err on the small side and let hosts that deliberately run
# close to the line opt out.
_min_free_disk_gb="${AH_TEST_MIN_FREE_DISK_GB:-20}"

# Free space, in whole MiB, on the volume holding $1. Prints nothing and
# returns non-zero when it cannot be determined, so callers can degrade to a
# warning rather than blocking a run over an unreadable `df`.
free_space_mib() {
  local probe="$1"
  # The path may not exist yet (the target dir is created lazily by some
  # callers), and `df` on a missing path is an error rather than a lookup of
  # its future volume. Walk up to the nearest existing ancestor, which is on
  # the same filesystem in every layout this script supports.
  while [[ -n "$probe" && "$probe" != "/" && "$probe" != "." && ! -e "$probe" ]]; do
    probe="$(dirname "$probe")"
  done
  [[ -e "$probe" ]] || return 1
  # POSIX `df -P` guarantees a single-line, six-field record per operand whose
  # fourth field is the available space in 1024-byte units. That holds on
  # macOS, GNU coreutils and MSYS alike, which is why the portable `-P` form is
  # used instead of `--output=avail`.
  # https://pubs.opengroup.org/onlinepubs/9699919799/utilities/df.html
  df -Pk "$probe" 2>/dev/null | awk 'NR == 2 && $4 ~ /^[0-9]+$/ { printf "%d\n", $4 / 1024; found = 1 }
                                     END { exit !found }'
}

# Filesystem identifier for $1, used only to avoid reporting the same volume
# twice when the target dir and the temp root live together (the common case).
filesystem_of() {
  local probe="$1"
  while [[ -n "$probe" && "$probe" != "/" && "$probe" != "." && ! -e "$probe" ]]; do
    probe="$(dirname "$probe")"
  done
  [[ -e "$probe" ]] || return 1
  df -Pk "$probe" 2>/dev/null | awk 'NR == 2 { print $1; found = 1 } END { exit !found }'
}

require_free_disk_space() {
  local label="$1" path="$2" min_mib="$3"
  local avail_mib=""
  avail_mib="$(free_space_mib "$path")" || avail_mib=""
  if [[ -z "$avail_mib" ]]; then
    echo "WARN: disk-space pre-flight: could not determine free space for $label ($path); proceeding unchecked" >&2
    return 0
  fi
  echo "disk-preflight: $label=$path free=$((avail_mib / 1024))GiB required=$((min_mib / 1024))GiB"
  if ((avail_mib >= min_mib)); then
    return 0
  fi
  cat >&2 <<EOF
ERROR: refusing to start the test suite — not enough free disk space.

  $label
    path:      $path
    free:      $((avail_mib / 1024)) GiB
    required:  $((min_mib / 1024)) GiB  (AH_TEST_MIN_FREE_DISK_GB=$_min_free_disk_gb)

  A suite started here would not fail with this message. It would fail with a
  truncated rustc object file, an opaque linker error, or a missing log — see
  the disk-space pre-flight comment in scripts/run-test-suite.sh.

  To reclaim space — in this order, because it is the order of payoff. The
  policy behind these, and the measurements behind the numbers, are in
  docs/contributors/Cargo-Target-Disk-Policy.md.

    1. Strays first. A test binary that outlived its run pins the \`deps/\`
       artifact it was exec'd from and can hold an incremental session open, so
       the two sweeps below silently reclaim less than they report. Reports
       only; it never kills without --kill.

         just reap-orphan-test-binaries

    2. \`deps/\` is where the space actually is — measured at 239 GB of a 289 GB
       target dir, against 47 GB for incremental/. Reports only until --apply.

         just sweep-cargo-deps --dry-run
         just sweep-cargo-deps --apply

    3. Incremental sessions. Note the default: it prunes sessions older than
       24h, which spares exactly the ones a just-finished run wrote — so on a
       full disk the plain form often reclaims nothing. --free-floor-gb drops
       the age gate automatically when free space is below the floor, which is
       the form you want here.

         just sweep-cargo-target --dry-run              # report only
         just sweep-cargo-target --free-floor-gb=100    # sweep under pressure

    4. Last resort, and only for THIS checkout: \`cargo clean\` wipes its whole
       target dir and costs a full rebuild.

         just free-disk-space

  \`just sweep-cargo-target --orphans\` is deliberately NOT listed above. It can
  only see worktrees of the repository you are standing in, so a sibling clone
  elsewhere on the host is classified as unowned and is protected by nothing
  but a 14-day timestamp. Read the policy document before reaching for it.

  To proceed anyway (the suite may still fail opaquely):
    AH_TEST_MIN_FREE_DISK_GB=none just <target>
EOF
  # 78 (EX_CONFIG) is already this repo's "the host cannot supply a resource
  # this run needs" status — see the host-starvation guard in
  # crates/ah-harness-vm/src/test_isolation.rs, which exits 78 for the same
  # class of condition. Reusing it keeps callers from having to learn a second
  # code for the same meaning.
  exit 78
}

if [[ "$_min_free_disk_gb" == "none" || "$_min_free_disk_gb" == "0" ]]; then
  echo "disk-preflight: disabled (AH_TEST_MIN_FREE_DISK_GB=$_min_free_disk_gb)"
elif [[ ! "$_min_free_disk_gb" =~ ^[0-9]+$ ]]; then
  echo "ERROR: AH_TEST_MIN_FREE_DISK_GB must be a whole number of GiB, \"0\", or \"none\"; got \"$_min_free_disk_gb\"" >&2
  exit 78
elif ! command -v df >/dev/null 2>&1; then
  echo "WARN: disk-space pre-flight: \`df\` is unavailable; proceeding unchecked" >&2
else
  # `10#` forces base 10. Without it bash reads a leading-zero literal as octal,
  # so `AH_TEST_MIN_FREE_DISK_GB=0020` would quietly mean 16 GiB — a silently
  # wrong threshold, which is the same failure the malformed-value branch above
  # exists to rule out.
  _min_free_disk_mib=$((10#$_min_free_disk_gb * 1024))
  # Check each distinct volume once. Both paths usually resolve to the same
  # filesystem, and repeating one number under two labels reads like two
  # separate findings.
  _checked_filesystems=""
  for _disk_check in "Cargo target directory|$TARGET_ROOT" "test temp root|${AH_TEST_TMPDIR:-${TMPDIR:-/tmp}}"; do
    _disk_label="${_disk_check%%|*}"
    _disk_path="${_disk_check#*|}"
    [[ -n "$_disk_path" ]] || continue
    _disk_fs="$(filesystem_of "$_disk_path" || true)"
    if [[ -n "$_disk_fs" && " $_checked_filesystems " == *" $_disk_fs "* ]]; then
      continue
    fi
    _checked_filesystems="$_checked_filesystems $_disk_fs"
    require_free_disk_space "$_disk_label" "$_disk_path" "$_min_free_disk_mib"
  done
fi

# ── Real agent homes ──────────────────────────────────────────────────────
# Record the developer's real agent configuration (`~/.grok/config.toml`)
# before the suite; `cleanup_test_suite` fails the run if a test wrote it.
# See scripts/check-real-agent-homes.sh for why this is checked here, around
# the whole run, rather than inside individual tests.
_real_agent_homes_state="$("$(dirname "$0")/check-real-agent-homes.sh" snapshot)"

# ── Real Git worktree cache ───────────────────────────────────────────────
# Record the entries of the developer's real `~/.cache/ah/git-worktrees`
# before the suite; `cleanup_test_suite` fails the run if a test of this run
# left a new one there. See scripts/check-real-git-worktrees.sh.
_real_git_worktrees_state="$("$(dirname "$0")/check-real-git-worktrees.sh" snapshot)"

# ── One RunQuota lease for the whole run ──────────────────────────────────
# The command (the build that `cargo nextest run` starts, then the tests) runs
# under ONE `runquota jobserver` lease, taken through
# scripts/runquota-bridge.sh. The lease is the run's only CPU and memory
# authority (reprobuild-pm spec/Build-Engine-And-Scheduler.md, "The T1/T2
# Justfile idiom"; the public idiom is reprobuild's
# docs/user-guide/runquota-in-justfiles.md):
#
#   * CPU: the daemon grants N slots out of the host's shared budget, waiting
#     while other sessions hold it. cargo and the rustc it starts follow the
#     jobserver the bridge serves (N tokens), and the tests run N at a time:
#     the grant (RUNQUOTA_RUN_WIDTH) becomes NEXTEST_TEST_THREADS and
#     RUST_TEST_THREADS, unless the caller already chose a smaller value.
#   * NEXTEST_TEST_THREADS is NOT exported when the selected nextest profile
#     sets `test-threads` itself (`--profile single`, test-threads = 1): the
#     variable outranks the profile's setting, so exporting it turned the
#     serial profile parallel (https://nexte.st/docs/configuration/#hierarchical-configuration).
#   * Memory: AH_TEST_MEMORY_LIMIT is the memory the lease reserves (`--mem`).
#     A reservation is ADMISSION, NOT ENFORCEMENT: the daemon does not grant
#     other leases against memory this one reserved, but it does not stop a
#     test that outgrows it. The systemd `--user --scope` cgroup this script
#     used to wrap the run in (MemoryMax=AH_TEST_MEMORY_LIMIT) did; it was a
#     second memory authority, it compiled outside its own cap, and nothing set
#     the variable that enabled it. Hard enforcement waits for
#     `runquota run --cap` growing a memory ceiling (RunQuota milestone RQE-M4);
#     it is deliberately not reimplemented here.
#
# Without RunQuota (no `runquota` with the `jobserver` verb, no daemon, `RQ=`,
# or AH_TEST_RUNQUOTA=off) the command runs exactly as before, with the
# runners' own default widths. The command stays a child of this script, so
# the cleanup trap above still runs after it.

_lease_repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"

host_cpu_count() {
  nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 1
}

# AH_TEST_MEMORY_LIMIT in the form `runquota --mem` takes (bytes, or a KiB,
# MiB or GiB suffix). The variable used to be a systemd MemoryMax= value, whose
# K, M, G and T suffixes are powers of 1024
# (https://www.freedesktop.org/software/systemd/man/latest/systemd.resource-control.html#MemoryMax=bytes),
# so `16G` keeps meaning 16 GiB.
runquota_mem_size() {
  local value="$1"
  if [[ "$value" =~ ^[0-9]+$ ]]; then
    printf '%s\n' "$value"
  elif [[ "$value" =~ ^([0-9]+)([KkMmGgTt])(iB)?$ ]]; then
    case "${BASH_REMATCH[2]}" in
    [Kk]) printf '%sKiB\n' "${BASH_REMATCH[1]}" ;;
    [Mm]) printf '%sMiB\n' "${BASH_REMATCH[1]}" ;;
    [Gg]) printf '%sGiB\n' "${BASH_REMATCH[1]}" ;;
    [Tt]) printf '%sGiB\n' "$((10#${BASH_REMATCH[1]} * 1024))" ;;
    esac
  else
    return 1
  fi
}

# Whether the nextest profile the command selects (`--profile NAME`, `-P NAME`
# or NEXTEST_PROFILE; `default` otherwise) sets `test-threads` in this
# repository's nextest configurations. The command is matched as text, so a
# selection inside a `bash -c '...'` string is found too.
nextest_profile_pins_test_threads() {
  local profile="${NEXTEST_PROFILE:-default}" config
  local selection='(^|[[:space:]])(--profile|-P)(=|[[:space:]]+)([A-Za-z0-9_.-]+)'
  if [[ "$*" =~ $selection ]]; then
    profile="${BASH_REMATCH[4]}"
  fi
  for config in "$_lease_repo_root/.config/nextest.toml" "$_lease_repo_root/.config/nextest-platform.toml"; do
    [[ -f "$config" ]] || continue
    if awk -v header="[profile.$profile]" '
      $0 == header { inside = 1; next }
      /^[[:space:]]*\[/ { inside = 0 }
      inside && /^[[:space:]]*test-threads[[:space:]]*=/ { found = 1 }
      END { exit !found }' "$config"; then
      return 0
    fi
  done
  return 1
}

# Runs inside the lease, as the bridge's command: turns the grant into the
# runners' thread counts, then becomes the test command.
# shellcheck disable=SC2016 # expanded by the inner bash, inside the lease
_lease_apply_grant='
grant="${RUNQUOTA_RUN_WIDTH:-}"
within_grant() {
  if [[ "$1" =~ ^[1-9][0-9]*$ ]] && (($1 < grant)); then printf "%s\n" "$1"; else printf "%s\n" "$grant"; fi
}
if [[ "$grant" =~ ^[1-9][0-9]*$ ]]; then
  RUST_TEST_THREADS="$(within_grant "${RUST_TEST_THREADS:-}")"
  export RUST_TEST_THREADS
  if [[ "${_AH_TEST_LEASE_SETS_NEXTEST_THREADS:-1}" == 1 ]]; then
    NEXTEST_TEST_THREADS="$(within_grant "${NEXTEST_TEST_THREADS:-}")"
    export NEXTEST_TEST_THREADS
    echo "RunQuota lease: $grant slot(s); NEXTEST_TEST_THREADS=$NEXTEST_TEST_THREADS RUST_TEST_THREADS=$RUST_TEST_THREADS" >&2
  else
    echo "RunQuota lease: $grant slot(s); RUST_TEST_THREADS=$RUST_TEST_THREADS (NEXTEST_TEST_THREADS left unset: the nextest profile sets test-threads)" >&2
  fi
else
  echo "RunQuota: no lease (no runquota with the jobserver verb, no daemon, or RQ=); the runners pick their own widths" >&2
fi
unset _AH_TEST_LEASE_SETS_NEXTEST_THREADS
exec "$@"
'

_lease_mode="${AH_TEST_RUNQUOTA:-auto}"
case "$_lease_mode" in
auto | on | off) ;;
*)
  echo "ERROR: AH_TEST_RUNQUOTA must be \"auto\" (or \"on\", the same) or \"off\"; got \"$_lease_mode\"" >&2
  exit 2
  ;;
esac

_lease_flags=(--width "${AH_TEST_RUNQUOTA_WIDTH:-1:$(host_cpu_count)}")
_lease_mem_limit="${AH_TEST_MEMORY_LIMIT:-none}"
_lease_mem=""
if [[ "$_lease_mem_limit" != "none" ]]; then
  if ! _lease_mem="$(runquota_mem_size "$_lease_mem_limit")"; then
    echo "ERROR: AH_TEST_MEMORY_LIMIT must be a size such as 16G, 512M or 16GiB, or \"none\"; got \"$_lease_mem_limit\"" >&2
    exit 2
  fi
  _lease_flags+=(--mem "$_lease_mem")
fi

if [[ "$_lease_mode" == "off" ]]; then
  echo "RunQuota lease disabled (AH_TEST_RUNQUOTA=off)" >&2
  if [[ -n "$_lease_mem" ]]; then
    echo "note: AH_TEST_MEMORY_LIMIT=$_lease_mem_limit is the memory a lease reserves; without a lease it does nothing" >&2
  fi
  "$@"
else
  if [[ -n "$_lease_mem" ]]; then
    echo "AH_TEST_MEMORY_LIMIT=$_lease_mem_limit: the RunQuota lease reserves $_lease_mem. That is a reservation (admission), not a memory cap: a test that outgrows it is not stopped." >&2
  fi
  if nextest_profile_pins_test_threads "$@"; then
    export _AH_TEST_LEASE_SETS_NEXTEST_THREADS=0
  else
    export _AH_TEST_LEASE_SETS_NEXTEST_THREADS=1
  fi
  "$(dirname "${BASH_SOURCE[0]}")/runquota-bridge.sh" jobserver "${_lease_flags[@]}" -- \
    bash -c "$_lease_apply_grant" run-test-suite-lease "$@"
fi
