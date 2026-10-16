#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Run a command inside a cgroup it may subdivide.
#
# `crates/ah-cli/tests/sandbox_repository_boundary.rs` creates a child cgroup
# below the one the test runs in and moves its sandboxed child there, instead
# of asking systemd for a scope (inside an AH workload the user bus is hidden).
# That needs the current cgroup to be writable: true inside an AH sandbox
# (`sbx-*`) or a delegated scope, false under a CI runner's service cgroup.
# When it is not writable, enter a transient `systemd-run --user --scope
# -p Delegate=yes` scope, which scripts/check-sandbox-isolation-prereqs.sh
# verifies. Fail rather than degrade: outside a delegated cgroup every test of
# the suite fails on "create child cgroup", which reads as a product
# regression. Used by `just test-sandboxed-session-suites-linux` and
# `just test-sandbox-repository-boundary-zfs`.
#
# AH_CGROUP_FS: where the cgroup2 hierarchy is mounted (default
# /sys/fs/cgroup). tests/agents_branch_ci_contract.py points it at a scratch
# tree to drive each branch below with a stub systemd-run.
set -euo pipefail

if [[ $# -eq 0 ]]; then
  echo "usage: in-delegated-cgroup.sh <command> [args...]" >&2
  exit 2
fi

if [[ "$(uname -s)" != Linux ]]; then
  exec "$@"
fi

cgroup_fs="${AH_CGROUP_FS:-/sys/fs/cgroup}"
own="$(sed -n 's/^0:://p' /proc/self/cgroup)"
if [[ -n "$own" && -w "${cgroup_fs}${own}" ]]; then
  exec "$@"
fi

if command -v systemd-run >/dev/null 2>&1 &&
  systemd-run --user --scope --quiet -p Delegate=yes true >/dev/null 2>&1; then
  exec systemd-run --user --scope --quiet -p Delegate=yes -- "$@"
fi

cat >&2 <<MSG
in-delegated-cgroup.sh: the current cgroup (${cgroup_fs}${own}) is not
writable and no systemd user manager can delegate a scope. The sandboxed
session suites need a delegated cgroup; see docs/Sandbox-Isolation-Testing.md
(scripts/check-sandbox-isolation-prereqs.sh --provision on a runner with sudo).
MSG
exit 1
