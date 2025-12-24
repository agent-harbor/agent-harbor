<!-- cspell:ignore logicalused undercount worktree worktrees syncfs -->

# Handoff: WorkspaceBench on Linux (ZFS “real disk” CoW proof)

## Goal

Produce a reproducible, publishable comparison of:

- **AgentFS + cow-overlay** (warm base; clone/snapshot CoW)
- **git worktrees** baseline

Primary metrics:

- Disk usage deltas using **filesystem-native accounting** (`zfs list` / “used” bytes)
- Time-to-first-test (from `workspace_bench` instance logs)

## Current state (branch `workspace-bench`)

- Status/spec:
  - `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.status.md`
  - `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.spec.md`
- “Real disk” proof is already captured in the status doc via ZFS `used` deltas (physical bytes) showing AgentFS warm-base adds ~KiB while git worktrees add ~GiB for the same workload/commit.

## Recommended reproducer (publishable trials)

Run multiple trials on a **dedicated ZFS dataset** (isolates unrelated host writes, and ensures the measured dataset matches the backstore/output):

1. Build binaries (outside any AgentFS mount):

```bash
cargo build -p ah-cli --features agentfs --bin workspace_bench
cargo build -p agentfs-fuse-host --features fuse --bin agentfs-fuse-host
```

2. Run the publishable script (creates a temporary dataset + mountpoint):

```bash
WSBENCH_TRIALS=5 WSBENCH_INSTANCES=5 WSBENCH_PRIME_FRACTION=0.5 \
  bench/workspacebench/repro_zfs_publishable_trials.sh
```

3. Collect artifacts from the printed dataset mountpoint:

- `meta.txt` (host + rustc/cargo + dataset props)
- `agentfs-fuse-host.log` (AgentFS mount log)
- `agentfs-prime0.5/run.json` (prime-only accounting)
- `trials/trial-*/{agentfs-iN,git-iN}/run.json`
- `results.jsonl` + `summary.txt` (rolled-up table)

Interpretation tips:

- Use `zfs_used_bytes_delta_before_cleanup` to report “N live workspaces” footprint.
- `zfs_used_bytes_delta_after_cleanup` can lag (ZFS delayed frees); use it for “post-cleanup” but don’t treat it as the live-footprint headline.

## Quick smoke (provider matrix)

Runs multiple providers in one dataset and prints a summary table:

```bash
WSBENCH_INSTANCES=1 bench/workspacebench/repro_zfs_provider_matrix.sh
```

Useful for validating wiring (AgentFS mount + daemon + ZFS provider + git worktree) before running multi-trial publishable runs.

## Common pitfalls / gotchas

- **Dataset mismatch**: `workspace_bench`’s ZFS stats are keyed off `--out-dir`’s dataset. If the AgentFS HostFS backstore lives on a different dataset, you can undercount. The `repro_zfs_publishable_trials.sh` script avoids this by placing the backstore + outputs on the same dedicated dataset.
- **`cargo run` inside mount**: running `cargo run -p ah-cli --features agentfs --bin workspace_bench` inside an AgentFS mount has been flaky on this host (see `bench/workspacebench/AgentFS-CoW-Perf-Refactor.status.md`). Prefer running the built binary (`target/debug/workspace_bench`) from the host repo.
- **Priming semantics**: git worktrees do not inherit the base repo’s untracked `target/`, so priming mainly warms `~/.cargo`. The “warm base compiled artifacts” story is primarily about snapshot/clone strategies.

## Next tasks to keep results publishable

- Run ≥5 trials and report variance (median/p95 for `first_test_ms` and ZFS `used` deltas).
- Run the provider matrix beyond ZFS (Btrfs host, etc.) and extend provider-native disk accounting where available.
