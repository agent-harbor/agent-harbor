# AgentHarborFS Benchmark Suite

Benchmarks comparing AgentHarborFS's NILFS-inspired DeviceAllocator against real
NILFS2 and other Linux filesystems.

## Quick Start (Linux)

```bash
cd crates/agentharborfs-bench

# 1. Set up NILFS2, ext4, and tmpfs test filesystems
./scripts/setup-nilfs2-bench.sh

# 2. Run all benchmarks
./scripts/run-bench.sh

# 3. Run fio workloads (requires: apt install fio)
./scripts/run-fio-bench.sh

# 4. Clean up
./scripts/teardown-nilfs2-bench.sh
```

## What Gets Compared

| Component                  | What it tests                                                             | Platform        |
| -------------------------- | ------------------------------------------------------------------------- | --------------- |
| **DeviceAllocator** (Rust) | Pure metadata operations: extent allocation, COW clone, extent resolution | Any (no kernel) |
| **NILFS2** (kernel)        | Full filesystem: log-structured writes, checkpoints, GC                   | Linux only      |
| **ext4** (kernel)          | Baseline: conventional journaling filesystem                              | Linux only      |
| **tmpfs** (kernel)         | Memory-speed baseline: shows kernel VFS overhead                          | Linux only      |

## Benchmark Components

### 1. `nilfs2-vs-agentharborfs` binary

Runs equivalent workloads on the Rust DeviceAllocator (user-space) and
mounted filesystems. Outputs wall-clock times for direct comparison.

```bash
cargo run -p agentharborfs-bench --release --bin nilfs2-vs-agentharborfs -- \
  --nilfs-dir /tmp/agentharborfs-bench/mnt-nilfs2 \
  --tmpdir /tmp/agentharborfs-bench/mnt-tmpfs
```

### 2. Criterion micro-benchmarks

Precise measurement of individual operations at various scales.

```bash
cargo bench -p agentharborfs-bench
# HTML reports: target/criterion/
```

Benchmarks:

- **extent_lookup**: `ExtentMap.resolve()` at 1/10/100/1000 extents per file
- **allocator_throughput**: file creation, random reads, COW snapshots,
  write-after-snapshot

### 3. fio workloads

Standard I/O benchmarks using `fio` for metrics comparable to published
filesystem benchmarks.

```bash
./scripts/run-fio-bench.sh        # human-readable
./scripts/run-fio-bench.sh --json # JSON for automated analysis
```

## TODO items for Linux developer

The following items are marked as TODO in the scripts and need to be
completed on a Linux machine:

### In `run-bench.sh`

- [ ] Extend `nilfs2-vs-agentharborfs` binary to accept `--ext4-dir` for
      side-by-side ext4 comparison
- [ ] Add btree-ondisk criterion benchmark (`benches/btree_comparison.rs`)
      comparing NILFS2-derived B-tree against our ExtentMap sorted Vec

### In `run-fio-bench.sh`

- [ ] Workload 5: Large sequential write (128K blocks, 500MB)
- [ ] Workload 6: Append-only write pattern (models bump allocator I/O)
- [ ] Workload 7: Snapshot overhead — measure read latency before/after
      NILFS2 checkpoint vs our COW
- [ ] Workload 8: Write amplification — measure actual vs logical bytes
      using `/sys/block/loopN/stat`
- [ ] Workload 9: Concurrent branch simulation (two writers, separate dirs)

### In `src/nilfs2_vs_agentharborfs.rs`

- [ ] Add ext4 and btrfs filesystem benchmark paths
- [ ] Measure NILFS2 checkpoint listing and restore time (`lscp`, `mount -o cp=`)
- [ ] Measure read-after-snapshot and write-after-snapshot latency
- [ ] Add `--output json` flag for machine-readable results

### In `setup-nilfs2-bench.sh`

- [ ] Add btrfs test filesystem (native snapshots, good comparison for COW)
- [ ] Add ZFS test filesystem (if available)
- [ ] Add option to use RAM-backed loop devices for removing disk variance

### New benchmark: `benches/btree_comparison.rs`

- [ ] Create btree-ondisk B-tree with N entries (file_offset → device_offset)
- [ ] Benchmark point lookups and range queries against ExtentMap.resolve()
- [ ] Find the crossover point where B-tree overtakes sorted Vec
- [ ] Test with N = 1, 10, 100, 1000, 10000, 100000

## Architecture Context

Our DeviceAllocator is a NILFS2-inspired design that trades generality for
speed in our specific use case:

- **No DAT** (Disk Address Translation): NILFS2 has an extra indirection
  layer so blocks can be relocated by the GC. We don't need GC (per-task
  bulk discard), so we store physical addresses directly → one fewer
  B-tree traversal per read.

- **Sorted Vec instead of B-tree**: For files with few extents (typical for
  source code files), binary search on a Vec is faster than B-tree traversal
  due to cache locality. The btree_comparison benchmark quantifies the
  crossover point.

- **O(1) COW snapshots**: Our `clone_cow` creates a Cow descriptor without
  copying data. NILFS2 checkpoints also avoid data copying but require
  writing a super-root block. Our approach should be faster for the
  snapshot operation itself.
