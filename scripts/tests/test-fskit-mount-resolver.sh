#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Self-test for the shell-side FSKit reusable-mount dynamic-path resolver
# (Task-Resource-Management M6; FsKit-Resource-Management.md §3.2). Exercises
# allocate_fskit_mount_point / write_fskit_mount_pointer / resolve_fskit_mount_point
# without needing a live FSKit mount. Mirrors the Rust unit tests in
# crates/ah-fs-snapshots/src/fskit_mount_paths.rs.
#
# Run: bash scripts/tests/test-fskit-mount-resolver.sh

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../test-filesystems-config.sh
source "$SCRIPT_DIR/../test-filesystems-config.sh"

FAILURES=0
check() {
  local desc="$1" got="$2" want="$3"
  if [ "$got" = "$want" ]; then
    echo "  ok   - $desc"
  else
    echo "  FAIL - $desc" >&2
    echo "         got:  '$got'" >&2
    echo "         want: '$want'" >&2
    FAILURES=$((FAILURES + 1))
  fi
}

WORK="$(mktemp -d "${TMPDIR:-/tmp}/fskit-resolver-test.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

base="$WORK/fskit_mounts"
pointer="$WORK/fskit_mount.current"
legacy="$WORK/fskit_mount"

echo "test-fskit-mount-resolver:"

# 1. Unique allocation: two allocations never coincide.
a="$(allocate_fskit_mount_point "$base")"
b="$(allocate_fskit_mount_point "$base")"
if [ "$a" != "$b" ]; then
  echo "  ok   - allocate yields distinct per-mount paths"
else
  echo "  FAIL - allocate returned identical paths: '$a'" >&2
  FAILURES=$((FAILURES + 1))
fi
case "$a" in
"$base"/mount-*) echo "  ok   - allocated path is under the base dir" ;;
*)
  echo "  FAIL - allocated path not under base: '$a'" >&2
  FAILURES=$((FAILURES + 1))
  ;;
esac

# 2. No pointer, no legacy mount -> resolves to the (nonexistent) legacy path.
#    resolve prints the legacy fallback string even when it doesn't exist yet;
#    the fixed path is the historical default, so callers gate on `mount(8)`.
check "missing pointer falls back to legacy path string" \
  "$(resolve_fskit_mount_point "$pointer" "$legacy")" "$legacy"

# 3. Provision: create a unique dir, record the pointer, resolve to it.
current="$(allocate_fskit_mount_point "$base")"
mkdir -p "$current"
write_fskit_mount_pointer "$pointer" "$current"
check "pointer round-trips the recorded path" \
  "$(head -n1 "$pointer")" "$current"
check "resolve returns the current dynamic mount" \
  "$(resolve_fskit_mount_point "$pointer" "$legacy")" "$current"

# 4. Second provisioning updates the pointer; resolve follows it.
current2="$(allocate_fskit_mount_point "$base")"
mkdir -p "$current2"
write_fskit_mount_pointer "$pointer" "$current2"
check "resolve tracks the latest provisioning" \
  "$(resolve_fskit_mount_point "$pointer" "$legacy")" "$current2"

# 5. Stale pointer (target removed) with no live legacy -> legacy fallback string.
rm -rf "$current2"
check "stale pointer does not resolve to a vanished target" \
  "$(resolve_fskit_mount_point "$pointer" "$legacy")" "$legacy"

# 6. Stale pointer but a live legacy mount -> legacy dir (backward compat).
mkdir -p "$legacy"
check "stale pointer falls back to a live legacy mount" \
  "$(resolve_fskit_mount_point "$pointer" "$legacy")" "$legacy"

if [ "$FAILURES" -ne 0 ]; then
  echo "test-fskit-mount-resolver: $FAILURES failure(s)" >&2
  exit 1
fi
echo "test-fskit-mount-resolver: all checks passed"
