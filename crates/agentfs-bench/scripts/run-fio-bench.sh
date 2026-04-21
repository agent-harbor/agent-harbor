#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# run-fio-bench.sh — Run fio benchmarks against NILFS2, ext4, and tmpfs
#
# Runs standardized fio workloads that model AI agent file I/O patterns.
# These produce metrics (IOPS, bandwidth, latency) directly comparable
# to published filesystem benchmarks.
#
# Prerequisites:
#   1. Run ./scripts/setup-nilfs2-bench.sh first
#   2. fio installed: apt install fio / dnf install fio
#
# Usage:
#   ./scripts/run-fio-bench.sh
#   ./scripts/run-fio-bench.sh --json   # output JSON for automated analysis

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
CRATE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
BENCH_DIR="/tmp/agentfs-bench"
RESULTS_DIR="$CRATE_DIR/results/fio"

NILFS_MNT="$BENCH_DIR/mnt-nilfs2"
EXT4_MNT="$BENCH_DIR/mnt-ext4"
TMPFS_MNT="$BENCH_DIR/mnt-tmpfs"

JSON_FLAG=""
if [ "${1:-}" = "--json" ]; then
    JSON_FLAG="--output-format=json"
fi

if ! command -v fio &>/dev/null; then
    echo "ERROR: fio not found. Install it:"
    echo "  Debian/Ubuntu: sudo apt install fio"
    echo "  Fedora:        sudo dnf install fio"
    echo "  Arch:          sudo pacman -S fio"
    exit 1
fi

mkdir -p "$RESULTS_DIR"
TIMESTAMP=$(date +%Y%m%d_%H%M%S)

echo "=== fio Benchmark Suite for NILFS2 vs ext4 vs tmpfs ==="
echo ""

# Collect all mount points that are available
declare -A MOUNTS
for name_mnt in "nilfs2:$NILFS_MNT" "ext4:$EXT4_MNT" "tmpfs:$TMPFS_MNT"; do
    name="${name_mnt%%:*}"
    mnt="${name_mnt#*:}"
    if mountpoint -q "$mnt" 2>/dev/null; then
        MOUNTS["$name"]="$mnt"
        echo "  $name: $mnt (available)"
    else
        echo "  $name: $mnt (NOT MOUNTED - skipping)"
    fi
done
echo ""

if [ ${#MOUNTS[@]} -eq 0 ]; then
    echo "ERROR: No test filesystems mounted. Run setup-nilfs2-bench.sh first."
    exit 1
fi

# ─────────────────────────────────────────────────────────────────────
# Workload 1: Sequential write — many small source files
# Models: AI agent writing generated code files
# ─────────────────────────────────────────────────────────────────────
run_workload() {
    local workload_name="$1"
    local fio_args="$2"

    echo "────────────────────────────────────────────────────────"
    echo "Workload: $workload_name"
    echo "────────────────────────────────────────────────────────"

    for name in "${!MOUNTS[@]}"; do
        local mnt="${MOUNTS[$name]}"
        local jobdir="$mnt/fio_bench"
        rm -rf "$jobdir"
        mkdir -p "$jobdir"

        local outfile="$RESULTS_DIR/${TIMESTAMP}_${workload_name}_${name}"
        echo -n "  $name: "

        # shellcheck disable=SC2086
        fio --name="$workload_name" \
            --directory="$jobdir" \
            $fio_args \
            $JSON_FLAG \
            2>/dev/null | tee "${outfile}.txt" | \
            grep -E 'IOPS|BW|lat.*avg' | head -3

        rm -rf "$jobdir"
    done
    echo ""
}

# Workload 1: Sequential writes of many small files (agent writes source)
run_workload "seq-write-small-files" \
    "--rw=write --bs=4k --filesize=64k --nrfiles=500 --numjobs=1 --runtime=10 --time_based --group_reporting"

# Workload 2: Random read (build tools reading project files)
# First populate, then read
for name in "${!MOUNTS[@]}"; do
    mnt="${MOUNTS[$name]}"
    fio --name=populate --directory="$mnt/fio_bench_read" \
        --rw=write --bs=4k --size=100M --numjobs=1 \
        >/dev/null 2>&1 || true
done

run_workload "rand-read-4k" \
    "--rw=randread --bs=4k --size=100M --numjobs=4 --runtime=10 --time_based --group_reporting"

# Workload 3: Mixed read/write (agent modifying + build system reading)
run_workload "mixed-rw-4k" \
    "--rw=randrw --rwmixread=70 --bs=4k --size=50M --numjobs=2 --runtime=10 --time_based --group_reporting"

# Workload 4: Many small files creation + fsync (git-like pattern)
run_workload "small-file-create-fsync" \
    "--rw=write --bs=256 --filesize=1k --nrfiles=10000 --numjobs=1 --fsync=1 --group_reporting"

# TODO: Workload 5: Large sequential write (agent downloading/extracting dependencies)
# run_workload "seq-write-large" \
#     "--rw=write --bs=128k --size=500M --numjobs=1 --runtime=10 --time_based --group_reporting"

# TODO: Workload 6: Append-only write (log-structured, models our bump allocator)
# This would simulate the actual I/O pattern our DeviceAllocator produces:
# sequential appends to the block device, never overwriting.
# run_workload "append-only" \
#     "--rw=write --bs=4k --size=200M --numjobs=1 --offset_increment=4k --group_reporting"

# TODO: Workload 7: Snapshot overhead measurement
# For NILFS2: create checkpoint, then measure read latency of files
# that were written BEFORE the checkpoint vs AFTER.
# For ext4: baseline (no snapshots).
# For btrfs: btrfs subvolume snapshot, then same latency measurement.
# This directly measures the cost of NILFS2's checkpoint mechanism
# vs our O(1) COW clone.

# TODO: Workload 8: Post-snapshot write amplification
# After creating a checkpoint/snapshot:
#   - NILFS2: writes go to a new segment (log-structured, no CoW overhead)
#   - btrfs: CoW B-tree updates (write amplification ~2-3x)
#   - Our DeviceAllocator: append to bump segment (zero amplification)
# Measure actual bytes written vs logical bytes written using
# /sys/block/loopN/stat or similar.

# TODO: Workload 9: Concurrent branch simulation
# Simulate two AI agents working on different branches simultaneously.
# For NILFS2: two processes writing to different subdirectories
# (NILFS2 doesn't have native branches, but log-structure handles concurrent writes).
# For our DeviceAllocator: two branches with separate BumpSegments.
# Measure whether per-branch isolation reduces contention.

echo "════════════════════════════════════════════════════════════"
echo "Results saved to: $RESULTS_DIR/"
echo ""
echo "To compare results across runs:"
echo "  diff <(cat $RESULTS_DIR/*_nilfs2.txt) <(cat $RESULTS_DIR/*_ext4.txt)"
