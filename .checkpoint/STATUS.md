# Status

## Goal

- Land FUSE passthrough/performance improvements without correctness regressions.
- Keep extended FUSE coverage green and make performance gate semantics explicit for PR review.

## Gate definition (canonical)

- Correctness gate (required):
  - `cargo test -p agentfs-core`
  - `cargo test -p agentfs-fuse-host --features fuse`
  - `just test-fuse-all` (includes full `pjdfstest`, stress, and compat harnesses)
- Performance gate (required unless thresholds are explicitly overridden):
  - Enforced by `scripts/test-fuse-performance.sh`.
  - Per-subtest thresholds only:
    - `seq_write >= MIN_SEQ_WRITE_RATIO` (default `0.75`)
    - `seq_read >= MIN_SEQ_READ_RATIO` (default `0.75`)
    - `metadata >= MIN_METADATA_RATIO` (default `0.35`)
    - `concurrent_write >= MIN_CONCURRENT_RATIO` (default `0.5`)
  - Arithmetic/geometric aggregates are reporting metrics only; they are not acceptance criteria in the harness.
- Metadata-only strict check semantics:
  - `MIN_SEQ_WRITE_RATIO=0 MIN_SEQ_READ_RATIO=0 MIN_CONCURRENT_RATIO=0 MIN_METADATA_RATIO=0.75`
  - This command enforces only the metadata ratio threshold.

## Current state

- Done:
  - Patched blocker: `lookup` now honors whiteouts before lower lookup fallback.
  - Patched blocker: lock conflict check and insert are now atomic under one lock-manager critical section.
  - Patched blocker: snapshot deletion lock ordering changed to avoid `snapshots <-> branches` inversion.
  - Patched blocker: `copy_range` handle locks are acquired in deterministic order.
  - Patched blocker: branch bind/unbind ioctl now uses caller PID default and enforces root-or-owner PID targeting.
  - Patched blocker: `open` error fallback now maps through `errno_from_fs_error(...)` (not generic `EIO`).
  - Local correctness rerun completed on **February 12, 2026**:
    - `cargo test -p agentfs-core` passed (`130` tests).
    - `cargo test -p agentfs-fuse-host --features fuse` passed (unit/integration suites including kernel-cache tests).
- Latest extended FUSE suite evidence:
  - `logs/pjdfstest-full-20260212-072755/summary.json` (`PASS`)
  - `logs/fuse-stress-20260212-072451/summary.json` (all scenarios `passed`)
  - `logs/fuse-compat-20260212-072737/summary.json` (all scenarios `passed`)
- Latest performance evidence:
  - Latest 5 back-to-back full strict runs on current branch (current default `CACHE_NEGATIVE_TTL_MS=0`): `logs/fuse-batch-pid-fast-20260213-011828/aggregate.json`
    - `seq_write`: median `1.0187`, p90 `1.0476`
    - `seq_read`: median `0.9818`, p90 `1.0370`
    - `metadata`: median `0.6349`, p90 `0.7255`
    - `concurrent_write`: median `1.6667`, p90 `2.6667`
  - Latest single-run metadata peak in this pass: `logs/fuse-performance-20260213-011747/summary.json`
    - `seq_write=1.0476`, `seq_read=1.0000`, `metadata=0.7380`, `concurrent_write=2.0714`
  - Current tuning conclusion: metadata improved on some single runs but 5-run median stayed around `~0.63x`; repeatability and the `>0.9x` metadata objective are still blocked.
  - Writeback compatibility check for create-path handles was rerun and now passes:
    - `tmp/agentfs-wb-check-post-20260213-000254/check.out` (`ok`)
- In progress:
  - Metadata-path optimization; sequential/read/concurrent are near/above target bands, metadata remains the gating regression.
- Broken / blocked:
  - No known correctness blocker.
  - Performance repeatability is the only remaining PR risk.

## Key artifacts

- `crates/agentfs-fuse-host/src/adapter.rs` — whiteout lookup, ioctl caller auth/default PID, errno mapping.
- `crates/agentfs-core/src/vfs.rs` — lock race fix and lock-ordering fix.
- `crates/agentfs-core/src/storage.rs` — deterministic lock ordering in `copy_range`.
- `crates/agentfs-control-cli/src/main.rs` — control-plane CLI behavior relevant to branch bind defaults.
- `.checkpoint/MANIFEST.yml` — reproducible command set and canonical artifact index.
- `bench/workspacebench/AgentFS-CoW-Perf-Refactor.status.md` — implementation/perf ledger.
- `logs/fuse-batch-pid-fast-20260213-011828/aggregate.json` — latest 5-run median/p90 evidence.
- `logs/fuse-performance-20260213-011747/summary.json` — latest strong single-run snapshot.
- `logs/pjdfstest-full-20260212-072755/summary.json` — latest full `pjdfstest` pass.
- `logs/fuse-stress-20260212-072451/summary.json` — latest stress pass.
- `logs/fuse-compat-20260212-072737/summary.json` — latest compat pass.

## Repro / validation

- Setup:
  - `cargo build --release -p agentfs-fuse-host --features fuse`
  - `cargo build --release -p agentfs-control-cli --bin agentfs-control-cli`
- Correctness:
  - `cargo test -p agentfs-core`
  - `cargo test -p agentfs-fuse-host --features fuse`
  - `just test-fuse-all`
- Performance (full thresholds):
  - `AGENTFS_FUSE_PASSTHROUGH=1 FUSE_BUILD_PROFILE=release SKIP_FUSE_BUILD=1 just test-fuse-performance-release`
- Performance (metadata-only strict):
  - `AGENTFS_FUSE_PASSTHROUGH=1 FUSE_BUILD_PROFILE=release SKIP_FUSE_BUILD=1 MIN_SEQ_WRITE_RATIO=0 MIN_SEQ_READ_RATIO=0 MIN_CONCURRENT_RATIO=0 MIN_METADATA_RATIO=0.75 just test-fuse-performance-release`
- Async performance:
  - `AGENTFS_FUSE_ASYNC_WRITES=1 AGENTFS_FUSE_PASSTHROUGH=1 FUSE_BUILD_PROFILE=release SKIP_FUSE_BUILD=1 just test-fuse-performance-release`

## Next steps

1. Continue targeted metadata hot-path work in `create`/`mkdir`/small-write paths (current blocker to `>0.9x` objective).
2. Keep validating with 5 back-to-back strict runs and update aggregate evidence after each optimization step.
