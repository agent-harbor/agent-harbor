#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# setup-nilfs2-bench.sh — Provision NILFS2, ext4, and tmpfs test filesystems
#
# Run this once on a Linux machine to create the benchmark environments.
# Requires: nilfs-utils (mkfs.nilfs2), sudo for mount/loop devices.
#
# Usage:
#   ./scripts/setup-nilfs2-bench.sh [--size 512]  # size in MB, default 512
#
# After setup, run:
#   ./scripts/run-bench.sh

set -euo pipefail

SIZE_MB="${1:-512}"
BENCH_DIR="/tmp/agentharborfs-bench"
NILFS_IMG="$BENCH_DIR/nilfs2.img"
EXT4_IMG="$BENCH_DIR/ext4.img"
NILFS_MNT="$BENCH_DIR/mnt-nilfs2"
EXT4_MNT="$BENCH_DIR/mnt-ext4"
TMPFS_MNT="$BENCH_DIR/mnt-tmpfs"

echo "=== AgentHarborFS Benchmark Setup ==="
echo "  Image size: ${SIZE_MB}MB"
echo "  Directory:  $BENCH_DIR"
echo ""

mkdir -p "$BENCH_DIR" "$NILFS_MNT" "$EXT4_MNT" "$TMPFS_MNT"

# --- NILFS2 ---
echo "--- Setting up NILFS2 filesystem ---"
if ! command -v mkfs.nilfs2 &>/dev/null; then
  echo "ERROR: mkfs.nilfs2 not found. Install nilfs-utils:"
  echo "  Debian/Ubuntu: sudo apt install nilfs-tools"
  echo "  Fedora:        sudo dnf install nilfs-utils"
  echo "  Arch:          sudo pacman -S nilfs-utils"
  exit 1
fi

if mountpoint -q "$NILFS_MNT" 2>/dev/null; then
  echo "  Already mounted at $NILFS_MNT, unmounting..."
  sudo umount "$NILFS_MNT"
fi

dd if=/dev/zero of="$NILFS_IMG" bs=1M count="$SIZE_MB" status=progress 2>&1
mkfs.nilfs2 -f "$NILFS_IMG"
sudo mount -o loop "$NILFS_IMG" "$NILFS_MNT"
sudo chown "$(id -u):$(id -g)" "$NILFS_MNT"
echo "  NILFS2 mounted at $NILFS_MNT"

# --- ext4 (baseline comparison) ---
echo "--- Setting up ext4 filesystem (baseline) ---"
if mountpoint -q "$EXT4_MNT" 2>/dev/null; then
  sudo umount "$EXT4_MNT"
fi

dd if=/dev/zero of="$EXT4_IMG" bs=1M count="$SIZE_MB" status=progress 2>&1
mkfs.ext4 -F "$EXT4_IMG"
sudo mount -o loop "$EXT4_IMG" "$EXT4_MNT"
sudo chown "$(id -u):$(id -g)" "$EXT4_MNT"
echo "  ext4 mounted at $EXT4_MNT"

# --- tmpfs (memory-speed baseline) ---
echo "--- Setting up tmpfs (memory baseline) ---"
if mountpoint -q "$TMPFS_MNT" 2>/dev/null; then
  sudo umount "$TMPFS_MNT"
fi

sudo mount -t tmpfs -o size="${SIZE_MB}m" tmpfs "$TMPFS_MNT"
sudo chown "$(id -u):$(id -g)" "$TMPFS_MNT"
echo "  tmpfs mounted at $TMPFS_MNT"

# TODO: Also set up a btrfs test filesystem for comparison (btrfs has
# built-in snapshots like NILFS2). This would show whether our COW
# design is competitive with a mature COW filesystem.
#   dd if=/dev/zero of="$BENCH_DIR/btrfs.img" bs=1M count="$SIZE_MB"
#   mkfs.btrfs -f "$BENCH_DIR/btrfs.img"
#   sudo mount -o loop "$BENCH_DIR/btrfs.img" "$BENCH_DIR/mnt-btrfs"

# TODO: Set up a ZFS test filesystem if available. ZFS snapshots are
# instantaneous and would be a good comparison for our COW checkpoint.
#   zpool create -f agentharborfs-bench "$BENCH_DIR/zfs.img"

echo ""
echo "=== Setup complete ==="
echo "  NILFS2: $NILFS_MNT"
echo "  ext4:   $EXT4_MNT"
echo "  tmpfs:  $TMPFS_MNT"
echo ""
echo "Run benchmarks with: ./scripts/run-bench.sh"
