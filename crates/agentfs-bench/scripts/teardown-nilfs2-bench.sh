#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# teardown-nilfs2-bench.sh — Unmount and clean up benchmark filesystems
#
# Usage:
#   ./scripts/teardown-nilfs2-bench.sh

set -euo pipefail

BENCH_DIR="/tmp/agentfs-bench"

echo "=== Cleaning up benchmark filesystems ==="

for mnt in "$BENCH_DIR/mnt-nilfs2" "$BENCH_DIR/mnt-ext4" "$BENCH_DIR/mnt-tmpfs" "$BENCH_DIR/mnt-btrfs"; do
    if mountpoint -q "$mnt" 2>/dev/null; then
        echo "  Unmounting $mnt..."
        sudo umount "$mnt"
    fi
done

echo "  Removing $BENCH_DIR..."
rm -rf "$BENCH_DIR"
echo "  Done."
