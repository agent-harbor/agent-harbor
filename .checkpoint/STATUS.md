# Status

<!-- cspell:ignore georgizlatarev workspacebench wsbench WSBENCH deleteq -->

## Goal

Prepare a PR for WorkspaceBench comparing AH (ZFS + cow-overlay) vs git worktrees with:

- Rust-test-dominated workload.
- Live agent-dominated workload.

## Current State (2026-02-16)

- Done:
  - Rebases completed and branch pushed: `workspacebench-latest` @ `d10ef6db4d4f18208e66cbfaee95b686bf01d4cf`.
  - WorkspaceBench disk-accounting hardening WIP is staged in this branch (ZFS settle polling/deleteq wait + non-negative deltas).
  - Rust-test-dominated benchmark rerun 5 times with aggregated medians.
  - Live Codex-only benchmark rerun 5 times with aggregated medians.
- Not done:
  - 5x mixed Codex+Claude reruns (blocked by current Claude auth state).

## Latest Benchmarks

### A) Rust-test-dominated (5 trials)

- Run root:
  - `/AH_test_zfs/test_dataset/wsbench-pr-rust-5x-fast-0p001-20260216-154814`
- Summary:
  - `/AH_test_zfs/test_dataset/wsbench-pr-rust-5x-fast-0p001-20260216-154814/summary-5trials.txt`
- Config:
  - `WSBENCH_INSTANCES=5`
  - `WSBENCH_PRIME_FRACTION=0.001`
  - target: `just wsbench-zfs-rust-cow`
- Median of trial medians:
  - AH: `first_test_ms=1556`, `exit_ms=3810`, `zfs_delta_before=84,765,184`
  - Git: `first_test_ms=48,462`, `exit_ms=49,702`, `zfs_delta_before=1,171,141,120`
  - Ratio (git/AH): `first_test=30.516x`, `exit=12.797x`, `zfs_delta_before=13.816x`

### B) Live agent-dominated (Codex-only, 5 trials)

- Run root:
  - `/AH_test_zfs/test_dataset/wsbench-pr-live-codex-only-5x-20260216-161533`
- Summary:
  - `/AH_test_zfs/test_dataset/wsbench-pr-live-codex-only-5x-20260216-161533/summary-5trials.txt`
- Config:
  - `WSBENCH_LLM_AGENT=codex`
  - `WSBENCH_LLM_MODEL=gpt-5`
  - `WSBENCH_INSTANCES=10`
  - `WSBENCH_SKIP_AGENT_SMOKE=1`
  - target: `just wsbench-zfs-real-llm-agent`
- Median of trial medians:
  - AH: `first_output_ms=1479`, `exit_ms=32628.5`, `zfs_delta_before=2,339,840`
  - Git: `first_output_ms=3641.5`, `exit_ms=30900.5`, `zfs_delta_before=1,666,521,088`
  - Ratio (git/AH): `first_output=2.320x`, `exit=0.947x`, `zfs_delta_before=708.586x`

## Validation Status

- `just lint-rust`: passing.
- `just test-rust`: failing in this host environment (multiple non-benchmark suites, including AgentFS/FUSE/cargo-test-catalog and other integration tests).
- `prek run`: passing.

## Next Step

Commit staged branch changes + updated checkpoint artifacts, push, and open PR with benchmark summary.
