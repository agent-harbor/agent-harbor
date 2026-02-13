<!-- cspell:ignore syncfs unittests compileall wsbench workspacebench WSBENCH -->

# WorkspaceBench: CoW vs Git Worktrees

## Goal

Benchmark **5 parallel “agent workspaces”** that each run `cargo test`, comparing:

- **Agent Harbor FS snapshot providers** (AgentFS / ZFS / Btrfs / Git / Auto)
- **Git worktrees** (baseline approximation of Codex / ClaudeCode workspace isolation)

We measure:

- **Workspace setup time** (“time to first thought”): time to provision an isolated workspace directory.
- **Time to first test**: time from workspace provisioning start until tests begin executing (first observed `running N tests` / `Running unittests ...` line).
- **Disk usage**: workspace size before + after `cargo test`, plus overall filesystem delta for the whole experiment.

## What This Benchmark Is (and Isn’t)

- This is a **workspace + build/test** benchmark, not an LLM-quality benchmark.
- We intentionally avoid including model inference time; “agents” here means “parallel sessions that need isolated workspaces and run tests”.

## Workload

This repo has a few environment-dependent / flaky tests, so we track multiple workloads:

### Workload A (full workspace, when it passes)

Default command (overridable by CLI):

```bash
cargo test -j 1 -- --test-threads=1
```

Notes:

- Use `-j 1` (or `CARGO_BUILD_JOBS=1`) to avoid extreme CPU oversubscription when running 5 instances.
- Set `CARGO_TERM_COLOR=never` so output parsing is stable.
- Use `-- --test-threads=1` (or `RUST_TEST_THREADS=1`) to avoid flaky tests that mutate process-global environment variables.

### Workload B (stable subset used for Linux results)

This skips known host-dependent tests and also skips doctests (which have been broken in the past):

```bash
cargo test -j 1 \
  -p agentfs-core -p agent-browser-profiles \
  --lib --tests \
  -- --test-threads=1
```

Rationale:

- Avoid crates/tests that require per-worktree helper binaries under `target/debug` (for example mock-agent spawn paths), which can fail in isolated workspace benchmarks for reasons unrelated to filesystem strategy.

### Workload C (non-Rust, agent-style workflow)

This workload avoids Rust tests entirely and runs a deterministic mock-agent scenario
that performs realistic agent operations:

- read/edit/write files
- run validation commands (`python -m unittest`, `python -m compileall`)
- search (`grep`)
- warm-cache reuse check (`.wsbench_cache`) to simulate prior agent/dev work

Scenario file:

```text
bench/workspacebench/scenarios/mock_agent_real_workload_fast.yaml
```

Repro script:

```bash
bench/workspacebench/repro_zfs_mock_agent_vs_git_worktree.sh
```

Important interpretation difference vs Rust test workloads:

- `t_first_test_ms` is expected to be empty (not a test-runner workload).
- Compare `t_first_output_ms`, `t_exit_ms`, and `zfs_used_bytes_delta_before_cleanup`.

### Workload D (real LLM-backed, agent-style workflow)

This workload executes real non-interactive `ah agent start` runs (for example, Claude/Codex)
inside each workspace while preserving the warm-cache asymmetry:

- base repo seeds `.wsbench_cache` once
- AH/ZFS CoW workspaces inherit that cache
- git worktrees regenerate cache in each workspace

Workload script:

```text
bench/workspacebench/workloads/real_llm_agent_workload.sh
```

Repro script:

```bash
bench/workspacebench/repro_zfs_real_llm_agent_vs_git_worktree.sh
```

Important interpretation differences vs Rust test workloads:

- `t_first_test_ms` is expected to be empty (not a test-runner workload).
- `t_first_output_ms` includes real agent startup/inference/output overhead.
- Compare `t_exit_ms` and `zfs_used_bytes_delta_before_cleanup` for the headline CoW vs worktree delta.

## Variants (Matrix)

### Primary comparisons

- **AH / AgentFS / cow-overlay** (expected best CoW behavior)
- **Git worktrees (manual)** (competitor baseline)

### Additional providers

- **AH / auto**
- **AH / zfs**
- **AH / btrfs**
- **AH / git**
- **AH / disable** (note: in-place has no isolation; only meaningful for `--instances 1`)

## Measurement Definitions

### Base priming (warm-start simulation)

When `--prime-base` is enabled, the runner performs a **single priming build** in the base repo **before** creating per-instance workspaces. This simulates a developer who has already been working in the repo and has a partially-warm `target/`.

Default priming behavior:

- Runs `cargo test --no-run -j 1` for a subset of workspace packages
- Subset size is controlled by `--prime-fraction` (default: `0.5`)
- If the benchmark command includes `-p/--package`, those packages are always included in the prime set; `--prime-fraction` controls the additional packages.
- When `-p/--package` is present, the runner primes those packages in a dedicated `cargo test --no-run` invocation (using the command’s cargo flags, minus `-p`/`--package`) before priming any extra packages. This avoids feature-unified artifacts that would otherwise force rebuilds in warm-base runs.

This is intentionally “build-only” so the priming phase mainly creates build artifacts (instead of spending time running tests).

Interpretation notes:

- **Git worktrees don’t inherit `target/`**: `git worktree add` only checks out tracked files; it does not copy the untracked `target/` directory from the base checkout. So `--prime-base` mostly warms shared `~/.cargo` downloads and _does not_ give new worktrees a prebuilt `target/` unless you explicitly share artifacts (e.g. `CARGO_TARGET_DIR`, `sccache`, or copying `target/`).
- **Priming cost is part of disk deltas**: whole-run disk deltas include bytes written during priming. If you “warm more” inside a single measured run, the reported deltas will usually increase even if the per-instance incremental work decreases. For a clearer “N instances from a warm base” story, record priming separately or add a post-prime baseline measurement (see below).

### Split priming from measured runs (recommended)

Use `--prime-only` to run the priming step once, then run the actual benchmark without `--prime-base`.
This keeps the measured run focused on “N instances from a warm base.”

Prime-only (writes `prime.log`, `run.json`, `summary.txt`):

```bash
cargo run -p ah-cli --bin workspace_bench -- \
  --prime-only \
  --prime-fraction 0.5 \
  -- cargo test -j 1 -p agentfs-core -p agent-browser-profiles --lib --tests -- --test-threads=1
```

Measured run (warm base already primed; no priming during the run):

```bash
cargo run -p ah-cli --bin workspace_bench -- \
  --instances 5 \
  -- cargo test -j 1 -p agentfs-core -p agent-browser-profiles --lib --tests -- --test-threads=1
```

Notes:

- `--prime-only` implies `--prime-base`; the command after `--` is ignored for execution but still used to pick `-p/--package` priming targets.
- Disk deltas in the measured run now reflect post-prime changes only.

Per instance `i`:

- `t_setup_ms`: `prepare_workspace_end - prepare_workspace_start`
- `t_first_output_ms`: first stdout/stderr byte observed from `cargo test`, relative to `prepare_workspace_start`
- `t_first_test_ms`: first detected “tests executing” line, relative to `prepare_workspace_start`
- `t_exit_ms`: process exit time, relative to `prepare_workspace_start`
- `workspace_apparent_bytes_before`: `du -sb` after workspace is prepared (best-effort)
- `workspace_apparent_bytes_after`: `du -sb` after `cargo test` completes (best-effort)

Whole-run:

- `fs_used_bytes_delta_before_cleanup`: `statvfs(repo_fs).used_before_cleanup - used_before` (captures footprint while all workspaces still exist)
- `fs_used_bytes_delta_after_cleanup`: `statvfs(repo_fs).used_after_cleanup - used_before` (captures persistent footprint after cleanup)

## Disk Usage Caveats (Important)

`du` reports **apparent size** and can **misrepresent** physical bytes with CoW/ref-linking.

To make results interpretable:

- Always record the whole-filesystem `statvfs` delta.
- For AgentFS (HostFS backstore), also record the HostFS root disk usage before/after (e.g., `du -s --block-size=1 "$REPO/tmp/agentfs-hostfs"`), since `statvfs` on the mount can report misleading values on some hosts.
- If running on **ZFS**, `workspace_bench` records dataset-level `zfs_*` stats in `run.json` (dataset determined from `--out-dir` via `df -PT`, values from `zfs list -Hp`).
- If running on **Btrfs**, prefer `btrfs filesystem du` (runner support TODO).

## How To Run

This benchmark is implemented as a dedicated runner binary:

```bash
cargo run -p ah-cli --bin workspace_bench -- --help
```

### Smoke test (2 instances)

Example: AH (`zfs + cow-overlay`), 2 instances:

```bash
cargo run -p ah-cli --features "agentfs zfs" --bin workspace_bench -- \
  --strategy ah \
  --fs-snapshots zfs \
  --working-copy cow-overlay \
  --instances 2 \
  --prime-base \
  -- cargo test -j 1 -p agentfs-core -p agent-browser-profiles --lib --tests -- --test-threads=1
```

Example: Git worktrees baseline, 2 instances:

```bash
cargo run -p ah-cli --bin workspace_bench -- \
  --strategy git-worktree \
  --instances 2 \
  --prime-base \
  -- cargo test -j 1 -p agentfs-core -p agent-browser-profiles --lib --tests -- --test-threads=1
```

### Full run (5 instances)

Repeat the same commands with `--instances 5` to match the headline benchmark.

### Repro script (ZFS “real disk” proof)

If you are on a ZFS-backed Linux host with the snapshots daemon running, use:

```bash
bench/workspacebench/repro_zfs_cow_vs_git_worktree.sh
```

Or via Just:

```bash
just wsbench-zfs-rust-cow
```

This runs (in order): prime-only (`--prime-fraction 0.5`) → AH (`zfs + cow-overlay`) `i=5` → git worktrees `i=5`, and prints the ZFS `used` deltas plus the output directories containing `run.json` and `summary.txt`.

Notes:

- The script performs a small zfs-provider preflight probe before the expensive prime step, so missing zfs support fails fast.
- `WSBENCH_PRIME_FRACTION` is configurable; for fast reruns, use a smaller value (for example `0.1`).

### Repro script (ZFS, mock-agent workload; no Rust tests)

For a deterministic non-Rust, agent-style benchmark:

```bash
bench/workspacebench/repro_zfs_mock_agent_vs_git_worktree.sh
```

This runs AH (`zfs + cow-overlay`) and `git-worktree` with the same mock-agent scenario, then prints:

- success counts per variant
- `t_first_output_ms` and `t_exit_ms` min/median/max
- ZFS used-byte deltas and git/AH ratio

By default, the script seeds a warm untracked cache in the base repo (`.wsbench_cache`).
CoW snapshots inherit it immediately; `git worktree` materializations do not, so they
must regenerate it per workspace. This mirrors real agent workflows that benefit from
persisted local build/index caches.

### Repro script (ZFS, real LLM-backed workload; stress >5)

For a real non-interactive LLM-backed benchmark (default `instances=10`):

```bash
WSBENCH_LLM_AGENT=claude WSBENCH_LLM_MODEL=haiku \
  bench/workspacebench/repro_zfs_real_llm_agent_vs_git_worktree.sh
```

Or via Just:

```bash
WSBENCH_INSTANCES=10 \
WSBENCH_LLM_AGENT=claude \
WSBENCH_LLM_MODEL=haiku \
just wsbench-zfs-real-llm-agent
```

This runs `ah agent start --non-interactive` inside each workspace, then prints:

- success counts per variant
- `t_first_output_ms` and `t_exit_ms` min/median/max
- ZFS used-byte deltas and git/AH ratio

Latest validated runs (2026-02-13):

- Rust-dominated (`wsbench-zfs-rust-cow`, `instances=5`, `prime_fraction=0.1`):
  - run root: `/AH_test_zfs/test_dataset/wsbench-pr-rust-20260213-031005`
  - `success_ah=5/5`, `success_git=5/5`
  - `first_test_ms_git/ah_ratio=30.87`
  - `exit_ms_git/ah_ratio=11.31`
  - `zfs_used_bytes_delta_before_cleanup`: `ah=137681408`, `git=1106954240` (`git/ah=8.04x`)

- Mixed real LLM (`wsbench-zfs-real-llm-mixed-20`, `10 codex + 10 claude`):
  - run root: `/AH_test_zfs/test_dataset/wsbench-pr-live-mixed20-20260213-032303`
  - `success_ah=20/20`, `success_git=20/20`
  - `first_output_ms_git/ah_ratio=1.47`
  - `exit_ms_git/ah_ratio=0.96`

If you want **publishable** numbers (minimal host-write noise + variance reporting), use:

```bash
WSBENCH_TRIALS=5 WSBENCH_INSTANCES=5 WSBENCH_PRIME_FRACTION=0.5 \
  just wsbench-zfs-publishable
```

This reproducer (via `just`) runs `bench/workspacebench/repro_zfs_publishable_trials.sh`, which:

- Creates a dedicated ZFS dataset for the entire experiment (isolates `zfs list used` from unrelated writes).
- Starts an AgentFS mount with a HostFS backstore root inside that dataset.
- Runs 5 trials and prints median/p95 for disk + timing metrics.

### Repro script (ZFS provider matrix)

If you want to validate the full provider matrix (AH: AgentFS/ZFS/Git/Auto/Disable + manual git worktrees baseline) and print comparable ZFS `used` deltas and timing medians, use:

```bash
# Fast smoke run:
WSBENCH_INSTANCES=1 just wsbench-zfs-provider-matrix

# More realistic, slower run:
WSBENCH_INSTANCES=5 just wsbench-zfs-provider-matrix
```

Notes:

- On Linux/ZFS, `workspace_bench` flushes primed artifacts with `syncfs()` before creating any snapshot/clone workspaces to avoid corrupted (all-zero) binaries in clones (`Exec format error (os error 8)`).

## Optional: Launch Real Codex / Claude Agents in Git Worktrees

If you want the “5 parallel agents” to be literal LLM agents (instead of just `cargo test` processes), you can:

1. Create 5 worktrees:

```bash
BASE="$(pwd)"
ROOT="$BASE/test-runs/workspacebench/manual-worktrees"
mkdir -p "$ROOT"
for i in 0 1 2 3 4; do
  git -C "$BASE" worktree add --detach "$ROOT/wt-$i" HEAD
done
```

2. Launch Codex in each worktree (non-interactive):

```bash
for i in 0 1 2 3 4; do
  ( codex exec \
      --dangerously-bypass-approvals-and-sandbox \
      -m gpt-5.1-codex \
      -C "$ROOT/wt-$i" \
      "Run cargo test -j 1 and report failures." ) &
done
wait
```

3. Launch Claude Code in each worktree (non-interactive):

```bash
for i in 0 1 2 3 4; do
  ( cd "$ROOT/wt-$i" && claude --print --dangerously-skip-permissions \
      "Run cargo test -j 1 and report failures." ) &
done
wait
```

Notes:

- You may want separate `HOME` per agent process to avoid config/log contention.
- This mode includes model inference time and tool overhead; it’s a different benchmark than the pure workspace+build benchmark above.

## Provider Prerequisites

- **AgentFS**: start the snapshots daemon (e.g., `just start-ah-fs-snapshots-daemon`) and ensure `ah agent fs status` reports `AgentFs`.
- **ZFS**: repo must live on a ZFS dataset; daemon must be available.
- **Btrfs**: repo must live on a Btrfs filesystem/subvolume; appropriate tools available.
- **Git**: works on any normal filesystem.

## Linux Notes (NixOS, AgentFS/FUSE)

On this Linux host, running the snapshots daemon required:

- Disable `allow_other` (system does not enable `user_allow_other` in `/etc/fuse.conf`):
  - `AGENTFS_FUSE_ALLOW_OTHER=0`
- Disable auto-unmount (because `fusermount3` implies `allow_other` when `auto_unmount` is enabled):
  - `AGENTFS_FUSE_AUTO_UNMOUNT=0`
- Use an on-disk HostFS backstore root (avoid `/run/user/<uid>` if it’s a small tmpfs):
  - `AGENTFS_FUSE_BACKSTORE=hostfs`
  - `AGENTFS_FUSE_HOSTFS_ROOT=$REPO/tmp/agentfs-hostfs` (ignored by `.gitignore`)

Example:

```bash
AGENTFS_FUSE_ALLOW_OTHER=0 \
AGENTFS_FUSE_ALLOW_ROOT=0 \
AGENTFS_FUSE_AUTO_UNMOUNT=0 \
AGENTFS_FUSE_BACKSTORE=hostfs \
AGENTFS_FUSE_HOSTFS_ROOT="$PWD/tmp/agentfs-hostfs" \
  just start-ah-fs-snapshots-daemon
```

## Known Limitations (as of 2025-12-21)

- **Disk deltas (AgentFS on some hosts)**: `statvfs()` on the AgentFS mount can report `0`. In that case, `workspace_bench` also measures the underlying HostFS backing store root via `du` when `AGENTFS_FUSE_HOSTFS_ROOT` is set.
- **Avoid heavy `git` ops in an AgentFS mount (this Linux host)**: we observed an uninterruptible `D`-state process that could not be killed when running `git checkout` inside the AgentFS-mounted base repo; recovery required unmounting + daemon restart.
- **Cargo build directory locking**: cargo uses `target/.cargo-lock` to serialize builds. When using overlay/lazy materialization, inheriting this lock file from a primed base snapshot can accidentally serialize “parallel” workspaces. Mitigation implemented in `workspace_bench`: remove `target/.cargo-lock` after priming so each workspace creates its own lock file.
- **Parallel build correctness under `target/`**: AgentFS uses path-stable inode numbers for most paths, but Linux VFS caching is global per inode. Concurrent builds in different branches can corrupt build artifacts if `target/` inode mappings are shared. Mitigation implemented in the AgentFS FUSE adapter: make inode mappings under `target/` branch-scoped.

## Output Artifacts

The runner writes a directory under `test-runs/workspacebench/<timestamp>/` containing:

- `run.json` (machine-readable full results)
- `summary.txt` (human-readable table)
- `prime.log` (base priming output when `--prime-base` is enabled)
- `instances/<i>.log` (combined stdout/stderr for each instance)
