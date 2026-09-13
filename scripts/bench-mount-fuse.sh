#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Ensure the persistent AgentHarborFS-FUSE test mount the bench harness expects
# (~/.cache/agent-harbor/fuse_mount) is mounted via the daemon.
#
# The bench's `_find_fuse_mount` falls back to that path when the daemon's
# default mount point doesn't have a `.agentharborfs/control` shim, so without
# this step the `ah-agentharborfs-fuse` config can't probe the FUSE host and
# fails with EACCES on the workspace's chdir.  Idempotent: a no-op if
# the mount is already healthy at that path.
#
# Unsets `AH_DEV_MODE` for daemonctl calls so the socket resolves to the
# un-suffixed path the daemon actually binds when launched via
# `start-ah-fs-snapshots-daemon.sh` (sudo strips `AH_DEV_MODE` from the
# daemon's env unless the sudoers drop-in lists it in `env_keep`).

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
DAEMONCTL="$TARGET_ROOT/release/ah-fs-snapshots-daemonctl"

if ! [ -x "$DAEMONCTL" ]; then
  echo "ERROR: $DAEMONCTL not found.  Build with: cargo build --release -p ah-fs-snapshots-daemon" >&2
  exit 1
fi

if ! env -u AH_DEV_MODE "$DAEMONCTL" ping >/dev/null 2>&1; then
  echo "ERROR: ah-fs-snapshots-daemon not running.  Start with: just start-ah-fs-snapshots-daemon" >&2
  exit 1
fi

WANTED="$HOME/.cache/agent-harbor/fuse_mount"
mkdir -p "$WANTED"

# `fuse status` exits with code 1 when unmounted (which is fine here).
CURRENT="$({ env -u AH_DEV_MODE "$DAEMONCTL" fuse status --json 2>/dev/null || true; } |
  grep -oE '"mount_point": *"[^"]*"' |
  sed 's/.*"\([^"]*\)"/\1/')"

if [ "$CURRENT" = "$WANTED" ]; then
  echo "Daemon already mounted at $WANTED"
  exit 0
fi

# Unmount whatever is there now, then mount at the bench-expected path.
env -u AH_DEV_MODE "$DAEMONCTL" fuse unmount 2>/dev/null || true
sleep 0.5
env -u AH_DEV_MODE "$DAEMONCTL" fuse mount \
  --mount-point "$WANTED" \
  --allow-other \
  --backstore in-memory

echo "Mounted at $WANTED"
