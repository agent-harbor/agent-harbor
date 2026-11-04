#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Remove stale temporary directories that are known to be created by Agent
# Harbor tests. This intentionally does not clean arbitrary .tmp* directories:
# only directories with Agent Harbor markers are eligible.
#
# Windows note: the sandbox / AgentHarborFS tests on Windows create thousands of
# top-level temp dirs (`agentharborfs_fork_probe_<pid>`, `agentharborfs-interpose-
# backstore-<rand>`, `agentharborfs-interpose-exec-<pid>` and friends — see
# `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs:2557` and the
# agentharborfs interpose runtime). Before this script learned those patterns
# they accumulated indefinitely; in one observed case ~16 800 dirs
# (several GiB each for the backstores) wedged the cleanup itself because
# the per-dir `mount | grep` + `ps` checks went quadratic. Patterns plus
# a Windows-fast-path below keep that from recurring.

tmp_root="${AH_TEST_TEMP_ROOT:-${TMPDIR:-/tmp}}"
min_age_minutes="${AH_TEST_TEMP_CLEANUP_MINUTES:-120}"

if [[ ! -d "$tmp_root" ]]; then
  exit 0
fi

# Detect the host OS once: Git Bash / MSYS2 report `MINGW*` / `MSYS*`
# from `uname -s`, native macOS reports `Darwin`, Linux reports `Linux`.
case "$(uname -s 2>/dev/null || echo unknown)" in
MINGW* | MSYS* | CYGWIN* | Windows_NT) is_windows=1 ;;
*) is_windows=0 ;;
esac

# The mount table and the process list, read once per run on the first
# candidate rather than once per directory. Each `ps -A` plus the scan of its
# ~2 000 lines in Bash took several seconds on hms at load ~270 (2026-10-29),
# so three stale directories cost 48s, and the
# `stale_temp_cleanup_removes_only_agent_harbor_owned_dirs` check timed out at
# 60s. A process that starts using a 2h-old directory after this snapshot was
# equally missed by the per-directory `ps`, which also ran before the removal.
reference_snapshot=""

take_reference_snapshot() {
  [[ -n "$reference_snapshot" ]] && return 0
  # A file, not a variable: the process list is ~10 MB of argv on a busy
  # build host, and a here-string would rewrite it to a temp file for every
  # directory checked.
  reference_snapshot="$(mktemp "${TMPDIR:-/tmp}/ah-tempdir-sweep-refs.XXXXXX")"
  trap 'rm -f -- "$reference_snapshot"' EXIT
  {
    mount 2>/dev/null || true
    # `-A` (all processes) is portable across BusyBox, GNU procps, and
    # macOS; the historical `-axo` form is BSD-only and fails on Git
    # Bash's procps build. This script's own row is dropped; its argv names
    # no candidate directory anyway.
    ps -A -o pid=,args= 2>/dev/null | awk -v self="$$" '$1 != self' || true
  } >"$reference_snapshot"
}

path_is_referenced() {
  local path="$1"

  # Skip the mount/ps probe on Windows: there are no path-based FUSE
  # mounts (drive letters are managed by WinFsp/FSKit out-of-band) and
  # `ps -axo` is not available in the Git Bash procps build, so the
  # original probe both produced no signal AND threw `unknown option`
  # noise into the test-run log. The age filter (min_age_minutes,
  # default 2 h) is the actual safety net here — a 2 h-old tmp dir
  # belongs to a crashed test, not a live one.
  if ((is_windows)); then
    return 1
  fi

  take_reference_snapshot
  grep -F -q -- "$path" "$reference_snapshot"
}

is_agent_harbor_tempdir() {
  local dir="$1"

  [[ -e "$dir/.agent-harbor" ]] && return 0
  [[ -e "$dir/agent-requests" ]] && return 0
  [[ -e "$dir/workspace/.opencode" ]] && return 0
  [[ -e "$dir/workspace/.git/opencode" ]] && return 0
  # Test the recording glob with shell expansion instead of `compgen`. Some
  # minimal Bash builds (including the one in the project Nix shell) omit that
  # optional builtin. This remains fork-free, which matters because the
  # predicate runs once for every `.tmp*` directory in the temp root.
  local recording
  for recording in "$dir"/ah-recording-*.ahr; do
    [[ -e "$recording" ]] && return 0
  done
  return 1
}

find_stale_dirs() {
  local name="$1"
  if ((min_age_minutes > 0)); then
    find "$tmp_root" -maxdepth 1 -type d -name "$name" -mmin "+$min_age_minutes" -print0 2>/dev/null
  else
    find "$tmp_root" -maxdepth 1 -type d -name "$name" -print0 2>/dev/null
  fi
}

removed=0
reclaimed_kib=0

remove_dir() {
  local dir="$1"
  local size

  if path_is_referenced "$dir"; then
    return 0
  fi

  size=$(du -sk "$dir" 2>/dev/null | awk '{print $1}' || echo 0)
  rm -rf -- "$dir"
  removed=$((removed + 1))
  reclaimed_kib=$((reclaimed_kib + size))
}

# Patterns that are unambiguously ours: name-prefix is sufficient, no
# per-dir marker probe needed. Keep this list in sync with the temp-dir
# prefixes spawned by AgentHarborFS / sandbox-interpose tests.
unambiguous_patterns=(
  'agentharborfs-fuse-*'
  'agentharborfs_fork_probe_*'
  'agentharborfs-interpose-backstore-*'
  'agentharborfs-interpose-exec-*'
  'agentharborfs-shared-test-*'
  'agentharborfs-winfsp-*'
)

for pat in "${unambiguous_patterns[@]}"; do
  while IFS= read -r -d '' dir; do
    remove_dir "$dir"
  done < <(find_stale_dirs "$pat")
done

while IFS= read -r -d '' dir; do
  if is_agent_harbor_tempdir "$dir"; then
    remove_dir "$dir"
  fi
done < <(find_stale_dirs '.tmp*')

if ((removed > 0)); then
  echo "Removed $removed stale Agent Harbor temp dir(s) from $tmp_root (${reclaimed_kib} KiB reclaimed)"
fi
