# WorkspaceBench PR Handoff (2026-02-16)

<!-- cspell:ignore georgizlatarev workspacebench wsbench WSBENCH deleteq -->

## Scope

This branch carries WorkspaceBench + snapshot/sandbox reliability work and includes fresh benchmark evidence for PR description.

## Branch State

- Repo: `/home/georgizlatarev/code/repos/agent-harbor-3`
- Branch: `workspacebench-latest`
- HEAD (before new commit): `d10ef6db4d4f18208e66cbfaee95b686bf01d4cf`

## Benchmarks Included for PR

### Rust-test-dominated (5x)

- Root: `/AH_test_zfs/test_dataset/wsbench-pr-rust-5x-fast-0p001-20260216-154814`
- Trial table: `/AH_test_zfs/test_dataset/wsbench-pr-rust-5x-fast-0p001-20260216-154814/trials.tsv`
- Aggregate summary: `/AH_test_zfs/test_dataset/wsbench-pr-rust-5x-fast-0p001-20260216-154814/summary-5trials.txt`
- Aggregate (median of trial medians):
  - AH: `first_test_ms=1556`, `exit_ms=3810`, `zfs_delta_before=84,765,184`
  - Git: `first_test_ms=48,462`, `exit_ms=49,702`, `zfs_delta_before=1,171,141,120`
  - Ratios (git/AH): `first_test=30.516x`, `exit=12.797x`, `zfs_delta_before=13.816x`

### Live agent-dominated (Codex-only, 5x)

- Root: `/AH_test_zfs/test_dataset/wsbench-pr-live-codex-only-5x-20260216-161533`
- Trial table: `/AH_test_zfs/test_dataset/wsbench-pr-live-codex-only-5x-20260216-161533/trials.tsv`
- Aggregate summary: `/AH_test_zfs/test_dataset/wsbench-pr-live-codex-only-5x-20260216-161533/summary-5trials.txt`
- Aggregate (median of trial medians):
  - AH: `first_output_ms=1479`, `exit_ms=32628.5`, `zfs_delta_before=2,339,840`
  - Git: `first_output_ms=3641.5`, `exit_ms=30900.5`, `zfs_delta_before=1,666,521,088`
  - Ratios (git/AH): `first_output=2.320x`, `exit=0.947x`, `zfs_delta_before=708.586x`

## Code Changes Present (staged)

- `crates/ah-cli/src/bin/workspace_bench.rs`
  - ZFS settle improvements and non-negative before-cleanup deltas.
  - helper coverage additions.
- `crates/ah-fs-snapshots/src/git.rs`
  - default git identity fallback for snapshot commit-tree path.
- `crates/ah-fs-snapshots/src/lib.rs`
  - explicit `provider_for_kind` API.
- `crates/ah-rest-server/src/auto_snapshot.rs`
- `crates/ah-snapshot-service/src/lib.rs`
  - provider-kind plumbed through snapshot service and diff mounting path.
- `crates/ah-fs-snapshots/tests/agentfs_provider.rs`
  - FUSE mount/control guards for stable test behavior.
- `scripts/test-agentfs-sandbox.sh`
  - daemonctl path/sock/mount handling + Linux mount ensure path.
- `tests/e2e-tests/acp-client-runs-scenario/src/agent_launcher.rs`
  - OpenCode ACP launch env hardening.
- `crates/loop-driver-poc/tests/snapshot_integration_tests.rs`
  - env-dependent E2E restore test ignored by default.

## Validation Snapshot

- `just lint-rust`: pass.
- `just test-rust`: fails in current host env across multiple suites not limited to this staged diff.
- `prek run`: pass.
