# WorkspaceBench: CoW vs Git Worktrees - Results (macOS)

## Snapshot priming status

AgentFS snapshot priming was NOT enabled (AH_WS_BENCH_AGENTFS_PRIME_SNAPSHOT=1 was not set).
The results below are based on host base priming only.

## Environment

- Host: macOS 15.1, Apple M4 Pro (14 cores), 24 GB RAM, APFS
- Commit: 8b727df5e85dd6fdc289d783536483f33ec6f2aa
- Instances: 5
- Prime: enabled, fraction 0.5 (selected 48/96 packages)
- Env: AH_ENABLE_AGENTFS_PROVIDER=1, AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1
- Command:
  - bash -lc cargo build --locked -p ah-cli --bin ah --features agentfs -j 1 && cargo build --locked -p llm-api-proxy -j 1 && cargo test --locked -p ah-cli --lib -j 1 -- --test-threads=1

## Results (prime-base, 5 instances)

- AgentFS (CoW overlay, in-workspace target):
  - first_test_ms: ~363,500
  - exit_ms: ~379,500
  - fs_used_bytes_delta_before_cleanup: 13,228,552,192 bytes (~12.3 GiB)
- Git worktrees:
  - first_test_ms: ~555,000
  - exit_ms: ~570,000
  - fs_used_bytes_delta_before_cleanup: 38,406,250,496 bytes (~35.8 GiB)

## Relative results

- Timing: ~1.53x faster to first test, ~1.50x faster to exit
- Disk: ~2.9x lower used-bytes delta before cleanup

## Artifacts

- AgentFS: /tmp/wsbench-macos-fair-20260102-042123/agentfs-i5
- Git: /tmp/wsbench-macos-fair-20260102-042123/git-i5

## Notes

- Disk deltas use statvfs "used bytes" on APFS and can be noisy; treat as directional.
- Enabling snapshot priming should further increase the AgentFS advantage by seeding build artifacts into the base snapshot.
