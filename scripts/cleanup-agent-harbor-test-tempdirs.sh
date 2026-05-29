#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Remove stale temporary directories that are known to be created by Agent
# Harbor tests. This intentionally does not clean arbitrary .tmp* directories:
# only directories with Agent Harbor markers are eligible.

tmp_root="${AH_TEST_TEMP_ROOT:-${TMPDIR:-/tmp}}"
min_age_minutes="${AH_TEST_TEMP_CLEANUP_MINUTES:-120}"

if [[ ! -d "$tmp_root" ]]; then
  exit 0
fi

path_is_referenced() {
  local path="$1"
  local pid args

  if mount | grep -F -- "$path" >/dev/null 2>&1; then
    return 0
  fi

  while read -r pid args; do
    [[ -z "${pid:-}" ]] && continue
    [[ "$pid" == "$$" || "$pid" == "${BASHPID:-}" ]] && continue
    if [[ "$args" == *"$path"* ]]; then
      return 0
    fi
  done < <(ps -axo pid=,args=)

  return 1
}

is_agent_harbor_tempdir() {
  local dir="$1"

  [[ -e "$dir/.agent-harbor" ]] && return 0
  [[ -e "$dir/agent-requests" ]] && return 0
  [[ -e "$dir/workspace/.opencode" ]] && return 0
  [[ -e "$dir/workspace/.git/opencode" ]] && return 0
  find "$dir" -maxdepth 1 -name 'ah-recording-*.ahr' -print -quit 2>/dev/null | grep -q .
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

while IFS= read -r -d '' dir; do
  remove_dir "$dir"
done < <(find_stale_dirs 'agentfs-fuse-*')

while IFS= read -r -d '' dir; do
  if is_agent_harbor_tempdir "$dir"; then
    remove_dir "$dir"
  fi
done < <(find_stale_dirs '.tmp*')

if ((removed > 0)); then
  echo "Removed $removed stale Agent Harbor temp dir(s) from $tmp_root (${reclaimed_kib} KiB reclaimed)"
fi
