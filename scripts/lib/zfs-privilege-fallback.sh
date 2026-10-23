#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Run a `zfs` command unprivileged when the caller already holds the delegation
# for it, and only fall back to `sudo` when that genuinely fails.
#
# Native-dataset mode used to escalate unconditionally. That is wrong in two
# situations we now support. A developer whose parent dataset is already
# delegated (`zfs allow`) does not need `sudo` to create a child dataset, and a
# container holding a dataset delegated with `zfs zone` may have no `sudo` at
# all. See docs/research/Unprivileged-ZFS-Branching-And-Namespace-Delegation.md
# for what delegation does and does not cover — notably that it does NOT cover
# mounting outside a zone, which is why the privileged daemon still exists.
#
# Callers run under `set -euo pipefail` and usually invoke this as a bare
# statement, where errexit stays active inside the function. The unprivileged
# attempt is therefore captured with `|| rc=$?`: a plain
# `out="$(zfs ...)"` assignment would abort the caller on the first
# "permission denied" before either fallback below could run.
# https://www.gnu.org/software/bash/manual/html_node/The-Set-Builtin.html
#
# Returns 0 on success, otherwise the status of the last attempt (`sudo zfs`
# when sudo exists, the unprivileged `zfs` when it does not).
ah_zfs() {
  local out
  local rc=0
  out="$(zfs "$@" 2>&1)" || rc=$?
  if [ "$rc" -eq 0 ]; then
    return 0
  fi
  # A delegated `zfs create`/`clone` CREATES the dataset and still exits
  # non-zero, because ZFS on Linux will not let a non-root user mount it:
  #   "filesystem successfully created, but it may only be mounted by root"
  # That is success for our purposes — the daemon does the mounting. Escalating
  # here would re-run the command and fail with "dataset already exists".
  if printf '%s' "$out" | grep -q 'may only be mounted by root'; then
    return 0
  fi
  if ! command -v sudo >/dev/null 2>&1; then
    printf '%s\n' "$out" >&2
    return "$rc"
  fi
  rc=0
  sudo zfs "$@" || rc=$?
  return "$rc"
}
