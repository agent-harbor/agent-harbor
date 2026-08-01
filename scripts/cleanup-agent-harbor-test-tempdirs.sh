#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Remove stale temporary directories that are known to be created by Agent
# Harbor tests. This intentionally does not clean arbitrary .tmp* directories:
# only directories with Agent Harbor markers are eligible.
#
# Windows note: the sandbox / AgentFS tests on Windows create thousands of
# top-level temp dirs (`agentfs_fork_probe_<pid>`, `agentfs-interpose-
# backstore-<rand>`, `agentfs-interpose-exec-<pid>` and friends — see
# `crates/ah-cli/tests/sandbox_workspace_agentfs_windows.rs:2557` and the
# agentfs interpose runtime). Before this script learned those patterns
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

path_is_referenced() {
  local path="$1"
  local pid args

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

  if mount | grep -F -- "$path" >/dev/null 2>&1; then
    return 0
  fi

  # `-A` (all processes) is portable across BusyBox, GNU procps, and
  # macOS; the historical `-axo` form is BSD-only and fails on Git
  # Bash's procps build.
  while read -r pid args; do
    [[ -z "${pid:-}" ]] && continue
    [[ "$pid" == "$$" || "$pid" == "${BASHPID:-}" ]] && continue
    if [[ "$args" == *"$path"* ]]; then
      return 0
    fi
  done < <(ps -A -o pid=,args= 2>/dev/null || true)

  return 1
}

is_agent_harbor_tempdir() {
  local dir="$1"

  [[ -e "$dir/.agent-harbor" ]] && return 0
  [[ -e "$dir/agent-requests" ]] && return 0
  [[ -e "$dir/workspace/.opencode" ]] && return 0
  [[ -e "$dir/workspace/.git/opencode" ]] && return 0
  # `compgen -G` is a bash builtin that answers "does this glob match any
  # existing path?" with the same truth value as the previous
  # `find … -print -quit | grep -q .`, but WITHOUT forking. That matters a
  # lot here: this predicate runs once per candidate `.tmp*` directory, and a
  # developer's temp root routinely accumulates thousands of them (tempfile's
  # `.tmpXXXXXX` naming is shared by every Rust crate in the workspace, and
  # only the small subset carrying an Agent Harbor marker is ever removed, so
  # the non-matching majority is rescanned on every run and grows forever).
  # At two forks per directory and ~40 ms per fork on Windows/MSYS, 6 500
  # leftover directories turned this pre-flight pass into a ~10-minute tax on
  # EVERY `just test-*` invocation — measured at 10 min to reclaim 3.4 MiB.
  compgen -G "$dir/ah-recording-*.ahr" >/dev/null 2>&1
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
# prefixes spawned by AgentFS / sandbox-interpose tests.
unambiguous_patterns=(
  'agentfs-fuse-*'
  'agentfs_fork_probe_*'
  'agentfs-interpose-backstore-*'
  'agentfs-interpose-exec-*'
  'agentfs-shared-test-*'
  'agentfs-winfsp-*'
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
