#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# run-bench.sh — Run all AgentFS vs NILFS2 benchmarks
#
# Prerequisites:
#   1. Run ./scripts/setup-nilfs2-bench.sh first
#   2. Rust toolchain with cargo installed
#
# Usage:
#   ./scripts/run-bench.sh              # full suite
#   ./scripts/run-bench.sh --quick      # skip criterion, just run comparison binary
#   ./scripts/run-bench.sh --criterion  # only criterion micro-benchmarks

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
CRATE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$CRATE_DIR/../.." && pwd)"
BENCH_DIR="/tmp/agentfs-bench"
RESULTS_DIR="$CRATE_DIR/results"

NILFS_MNT="$BENCH_DIR/mnt-nilfs2"
EXT4_MNT="$BENCH_DIR/mnt-ext4"
TMPFS_MNT="$BENCH_DIR/mnt-tmpfs"

MODE="${1:---full}"

mkdir -p "$RESULTS_DIR"
TIMESTAMP=$(date +%Y%m%d_%H%M%S)
RESULT_FILE="$RESULTS_DIR/bench_${TIMESTAMP}.txt"

echo "=== AgentFS Benchmark Suite ===" | tee "$RESULT_FILE"
echo "  Date: $(date)" | tee -a "$RESULT_FILE"
echo "  Host: $(uname -a)" | tee -a "$RESULT_FILE"
echo "  CPU:  $(lscpu 2>/dev/null | grep 'Model name' | sed 's/.*: *//' || sysctl -n machdep.cpu.brand_string 2>/dev/null || echo unknown)" | tee -a "$RESULT_FILE"
echo "  RAM:  $(free -h 2>/dev/null | awk '/^Mem:/{print $2}' || echo unknown)" | tee -a "$RESULT_FILE"
echo "" | tee -a "$RESULT_FILE"

# ─────────────────────────────────────────────────────────────────────
# Part 1: Rust DeviceAllocator vs NILFS2/ext4/tmpfs comparison
# ─────────────────────────────────────────────────────────────────────
if [ "$MODE" != "--criterion" ]; then
    echo "════════════════════════════════════════════════════════════" | tee -a "$RESULT_FILE"
    echo "Part 1: DeviceAllocator vs Filesystem Comparison" | tee -a "$RESULT_FILE"
    echo "════════════════════════════════════════════════════════════" | tee -a "$RESULT_FILE"

    cd "$REPO_ROOT"

    ARGS=()
    if mountpoint -q "$NILFS_MNT" 2>/dev/null; then
        ARGS+=(--nilfs-dir "$NILFS_MNT")
    else
        echo "  WARNING: NILFS2 not mounted at $NILFS_MNT (run setup-nilfs2-bench.sh first)" | tee -a "$RESULT_FILE"
    fi
    ARGS+=(--tmpdir "$TMPFS_MNT")

    cargo run -p agentfs-bench --release --bin nilfs2-vs-agentfs -- "${ARGS[@]}" 2>&1 | tee -a "$RESULT_FILE"

    # TODO: Run the comparison against ext4 too. The nilfs2-vs-agentfs binary
    # currently only takes one --nilfs-dir. Extend it to accept multiple
    # filesystem directories for side-by-side comparison:
    #   cargo run -p agentfs-bench --release --bin nilfs2-vs-agentfs -- \
    #     --nilfs-dir "$NILFS_MNT" \
    #     --ext4-dir "$EXT4_MNT" \
    #     --tmpdir "$TMPFS_MNT"

    # TODO: Add fio-based benchmarks for more realistic I/O patterns.
    # fio gives us standard metrics (IOPS, bandwidth, latency percentiles)
    # that are directly comparable to published filesystem benchmarks.
    # See run-fio-bench.sh for the fio workload definitions.
    echo ""
fi

# ─────────────────────────────────────────────────────────────────────
# Part 2: Criterion micro-benchmarks (ExtentMap and allocator ops)
# ─────────────────────────────────────────────────────────────────────
if [ "$MODE" != "--quick" ]; then
    echo "════════════════════════════════════════════════════════════" | tee -a "$RESULT_FILE"
    echo "Part 2: Criterion Micro-Benchmarks" | tee -a "$RESULT_FILE"
    echo "════════════════════════════════════════════════════════════" | tee -a "$RESULT_FILE"

    cd "$REPO_ROOT"
    cargo bench -p agentfs-bench 2>&1 | tee -a "$RESULT_FILE"

    # TODO: Add btree-ondisk criterion benchmarks to compare our ExtentMap
    # (sorted Vec) against the NILFS2-derived B-tree for extent lookup.
    # The btree-ondisk crate is already in Cargo.toml as a dependency.
    # Write a benchmark in benches/btree_comparison.rs that:
    #   1. Creates a btree-ondisk B-tree with N entries (file_offset → device_offset)
    #   2. Benchmarks point lookups and range queries
    #   3. Compares against ExtentMap.resolve() at the same N
    # This will quantify the crossover point where B-tree beats sorted Vec.

    echo ""
fi

# ─────────────────────────────────────────────────────────────────────
# Part 3: NILFS2 snapshot benchmark
# ─────────────────────────────────────────────────────────────────────
if mountpoint -q "$NILFS_MNT" 2>/dev/null; then
    echo "════════════════════════════════════════════════════════════" | tee -a "$RESULT_FILE"
    echo "Part 3: NILFS2 Snapshot vs DeviceAllocator COW" | tee -a "$RESULT_FILE"
    echo "════════════════════════════════════════════════════════════" | tee -a "$RESULT_FILE"

    # Populate NILFS2 with test data
    echo "  Populating NILFS2 with 1000 files (64KB each)..." | tee -a "$RESULT_FILE"
    SNAP_DIR="$NILFS_MNT/snap_bench"
    rm -rf "$SNAP_DIR"
    mkdir -p "$SNAP_DIR"
    for i in $(seq 1 1000); do
        dd if=/dev/urandom of="$SNAP_DIR/file_$(printf '%04d' $i)" bs=64K count=1 2>/dev/null
    done
    sync

    # NILFS2 checkpoint (snapshot)
    if command -v mkcp &>/dev/null; then
        echo "  Creating NILFS2 checkpoint..." | tee -a "$RESULT_FILE"
        START=$(date +%s%N)
        sudo mkcp "$NILFS_MNT"
        END=$(date +%s%N)
        ELAPSED=$(( (END - START) / 1000000 ))
        echo "  NILFS2 checkpoint: ${ELAPSED} ms" | tee -a "$RESULT_FILE"
    else
        echo "  mkcp not found, skipping NILFS2 checkpoint benchmark" | tee -a "$RESULT_FILE"
    fi

    # TODO: Measure read-after-snapshot performance on NILFS2.
    # After creating a checkpoint, read all 1000 files and measure
    # throughput. Compare this against:
    #   1. DeviceAllocator COW clone + blockmap_file read resolution
    #   2. ext4 (no snapshot overhead baseline)
    #   3. btrfs snapshot + read (if btrfs is set up)
    # This tests the "current state read performance" priority.

    # TODO: Measure write-after-snapshot on NILFS2.
    # After checkpoint, modify 100 of the 1000 files.
    # Time how long the writes take (NILFS2 appends to log).
    # Compare against DeviceAllocator COW write path.

    # TODO: List and restore NILFS2 checkpoints to measure restore time.
    # Use `lscp` to list checkpoints, then mount a specific checkpoint
    # read-only with `mount -o cp=<cpno>` and read files from it.
    # Compare against DeviceAllocator COW chain resolution.

    echo "" | tee -a "$RESULT_FILE"
fi

echo "════════════════════════════════════════════════════════════" | tee -a "$RESULT_FILE"
echo "Results saved to: $RESULT_FILE" | tee -a "$RESULT_FILE"
echo "" | tee -a "$RESULT_FILE"
echo "HTML reports (criterion): $REPO_ROOT/target/criterion/" | tee -a "$RESULT_FILE"
