<!-- cspell:ignore syncfs -->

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

This repo has a few environment-dependent / flaky tests, so we track two workloads:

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
  -p agentfs-core -p ah-agents -p agent-browser-profiles \
  --lib --tests --bins \
  -- --test-threads=1
```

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
  -- cargo test -j 1 -p agentfs-core -p ah-agents -p agent-browser-profiles --lib --tests --bins -- --test-threads=1
```

Measured run (warm base already primed; no priming during the run):

```bash
cargo run -p ah-cli --bin workspace_bench -- \
  --instances 5 \
  -- cargo test -j 1 -p agentfs-core -p ah-agents -p agent-browser-profiles --lib --tests --bins -- --test-threads=1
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

Example: AgentFS (CoW overlay), 2 instances:

```bash
cargo run -p ah-cli --features agentfs --bin workspace_bench -- \
  --strategy ah \
  --fs-snapshots agentfs \
  --working-copy cow-overlay \
  --instances 2 \
  --prime-base \
  -- cargo test -j 1 -p agentfs-core -p ah-agents -p agent-browser-profiles --lib --tests --bins -- --test-threads=1
```

Example: Git worktrees baseline, 2 instances:

```bash
cargo run -p ah-cli --bin workspace_bench -- \
  --strategy git-worktree \
  --instances 2 \
  --prime-base \
  -- cargo test -j 1 -p agentfs-core -p ah-agents -p agent-browser-profiles --lib --tests --bins -- --test-threads=1
```

### Full run (5 instances)

Repeat the same commands with `--instances 5` to match the headline benchmark.

### Repro script (ZFS “real disk” proof)

If you are on a ZFS-backed Linux host and already have an AgentFS mount running, use:

```bash
bench/workspacebench/repro_zfs_cow_vs_git_worktree.sh
```

This runs (in order): prime-only (`--prime-fraction 0.5`) → AgentFS CoW `i=5` → git worktrees `i=5`, and prints the ZFS `used` deltas plus the output directories containing `run.json` and `summary.txt`.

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
