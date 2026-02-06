# Status

## Goal

- Land FUSE passthrough/perf improvements while preserving correctness in overlay and async-write paths.
- Raise performance ratios toward the stricter target: all benchmark buckets `> 0.75x` baseline.

## Current state

- Done:
  - Removed create-path passthrough overhead; open-path passthrough remains active.
  - Fixed async-write create regression by restoring `track_handle(...)` in all `create()` success paths.
  - Added async regression test coverage in FUSE kernel-cache suite.
  - Fixed hard-link regression for lower-only overlay inodes by falling back to path-based `core.link(...)`.
  - Latest correctness validation passes for FUSE host package.
- In progress:
  - Performance tuning focused on metadata-heavy workload ratio.
- Broken / failing / blocked:
  - `metadata` benchmark ratio is still below `0.75x` target in recent full runs.

## Key artifacts

- `crates/agentfs-fuse-host/src/adapter.rs` — FUSE behavior changes (`create`, `link`, passthrough, async write handling).
- `crates/agentfs-fuse-host/tests/kernel_cache_tests.rs` — async create+write regression test (`test_async_writes_create_then_write_roundtrip`).
- `bench/workspacebench/AgentFS-CoW-Perf-Refactor.status.md` — running implementation and verification ledger.
- `logs/fuse-performance-20260206-121223/summary.json` — full perf run (sync writes).
- `logs/fuse-performance-20260206-121313/summary.json` — full perf run (async writes).

## How to reproduce / validate

- Setup:
  - `cargo build -p agentfs-fuse-host --features fuse`
- Run:
  - `cargo test -p agentfs-fuse-host --features fuse`
  - `cargo test -p agentfs-core`
  - `AGENTFS_FUSE_PASSTHROUGH=1 FUSE_BUILD_PROFILE=release just test-fuse-performance-release`
  - `AGENTFS_FUSE_ASYNC_WRITES=1 AGENTFS_FUSE_PASSTHROUGH=1 FUSE_BUILD_PROFILE=release SKIP_FUSE_BUILD=1 just test-fuse-performance-release`
- Expected:
  - No `EIO` on create+write async path.
  - No `EIO` on `link(2)` for lower-only overlay source inodes.
  - Seq/concurrent/read ratios near or above target; metadata still below strict target.

## Open questions

- Which metadata-path optimizations should be prioritized next (inode/path map hot path, overlay lower resolution, or branch-scope checks)?

## Next steps

1. Profile metadata benchmark path (`mkdir/create/getattr/link/unlink`) under FUSE host to isolate top CPU consumers.
2. Implement one focused metadata optimization and rerun full perf matrix.
3. Draft PR narrative once metadata is improved or explicitly scoped as a known limitation.
