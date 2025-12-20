# Handoff: WorkspaceBench on macOS (CoW vs Git Worktrees)

## Goal

Run the WorkspaceBench benchmark on macOS and record comparable results to the Linux run(s):

- **Git worktrees baseline** (competitor-style isolation)
- **AH AgentFS + CoW overlay** (if available on this Mac)

Metrics:

- Workspace setup time (“time to first thought”)
- Time to first test (“time to first test output”)
- Disk usage deltas (see caveats below)

The benchmark runner writes machine-readable artifacts under `test-runs/workspacebench/<timestamp>/` (gitignored).

## Before You Start (record these)

- macOS version + build
- Hardware: CPU model, core count, RAM
- Disk type + filesystem (APFS, etc.)
- `rustc -V` and `cargo -V`

## Build / Runner

The runner is `crates/ah-cli/src/bin/workspace_bench.rs`.

Smoke build:

```bash
cargo run -p ah-cli --bin workspace_bench -- --help
```

If you will exercise AgentFS provider selection:

```bash
cargo build -p ah-cli --features agentfs --bin workspace_bench
```

## Test Command (important for determinism)

Use single-threaded Rust tests to avoid known flakiness in `agent-browser-profiles` (tests mutate process-global env vars).

On the Linux host, running the full workspace test suite was not stable (host-dependent tests + historically-broken doctests), so we used this stable subset and also skipped doctests:

```bash
cargo test -j 1 \
  -p agentfs-core -p ah-agents -p agent-browser-profiles \
  --lib --tests --bins \
  -- --test-threads=1
```

If this host is headless (or terminal GUI dependencies aren’t available), set `CI=1` for the benchmark runs so terminal/kitty integration tests skip appropriately.

Interpretation note (priming):

- The runner’s `--prime-base` is intended to simulate “warm `target/`”. This is meaningful for CoW/snapshot strategies that branch from the primed base.
- When the benchmark command includes `-p/--package`, the prime step always includes those packages even if `--prime-fraction` is below 1.0.
- For `--strategy git-worktree`, `git worktree add` does not copy the untracked `target/` directory from the base checkout, so priming mostly warms shared `~/.cargo` downloads. If you want a “shared compiled artifacts” baseline, you need an explicit shared cache setup (e.g. `CARGO_TARGET_DIR` or `sccache`), which is a different benchmark.

Optional: split priming from measured runs:

- Run a single `--prime-only` pass to warm the base repo.
- Then run the 2- and 5-instance benchmarks without `--prime-base` so the measured deltas reflect only post-prime work.

Also ensure you’re on `workspace-bench` branch and reasonably up to date, so `workspace_bench` uses a short per-run temp root under `/tmp` (avoids Unix socket path length failures).

## Recommended runner invocation (avoid “hangs”)

Prefer running the built binary directly and logging to a file:

```bash
OUT_DIR="test-runs/workspacebench/<name>-$(date -u +%Y%m%d-%H%M%S)"
mkdir -p "$OUT_DIR"
CI=1 CARGO_TERM_COLOR=never \
  target/debug/workspace_bench <args...> \
  >"$OUT_DIR/runner.log" 2>&1 &
echo $! >"$OUT_DIR/runner.pid"
tail -n 50 "$OUT_DIR/runner.log"
```

If this host is headless (or terminal GUI dependencies aren’t available), set `CI=1` for the benchmark runs so terminal/kitty integration tests skip appropriately.

Also ensure you’re on `workspace-bench` branch (commit `0945eb6a` or newer) so `workspace_bench` uses a short per-run temp root under `/tmp` (avoids Unix socket path length failures).

## Recommended runner invocation (avoid “hangs”)

Prefer running the built binary directly and logging to a file:

```bash
OUT_DIR="test-runs/workspacebench/<name>-$(date -u +%Y%m%d-%H%M%S)"
mkdir -p "$OUT_DIR"
CI=1 CARGO_TERM_COLOR=never \
  target/debug/workspace_bench <args...> \
  >"$OUT_DIR/runner.log" 2>&1 &
echo $! >"$OUT_DIR/runner.pid"
tail -n 50 "$OUT_DIR/runner.log"
```

## Run: Git Worktrees (baseline)

### 2-instance smoke

```bash
CI=1 CARGO_TERM_COLOR=never \
  target/debug/workspace_bench \
  --strategy git-worktree \
  --instances 2 \
  --prime-base \
  --prime-fraction 0.5 \
  -- cargo test -j 1 -p agentfs-core -p ah-agents -p agent-browser-profiles --lib --tests --bins -- --test-threads=1
```

### 5-instance headline

```bash
CI=1 CARGO_TERM_COLOR=never \
  target/debug/workspace_bench \
  --strategy git-worktree \
  --instances 5 \
  --prime-base \
  --prime-fraction 0.5 \
  -- cargo test -j 1 -p agentfs-core -p ah-agents -p agent-browser-profiles --lib --tests --bins -- --test-threads=1
```

## Run: Agent Harbor (AgentFS + CoW overlay)

### Prerequisite

Ensure an AgentFS-capable FS snapshots provider is available on this Mac (see `specs/Public/CLI.md` “ah agent start” options for `--fs-snapshots agentfs`).

If a daemon is required on this host, start it the same way as on Linux:

```bash
just start-ah-fs-snapshots-daemon
```

If you hit FUSE permission errors, consult the Linux notes in:

- `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.spec.md`

### 2-instance smoke

```bash
CI=1 CARGO_TERM_COLOR=never \
  target/debug/workspace_bench \
  --strategy ah \
  --fs-snapshots agentfs \
  --working-copy cow-overlay \
  --instances 2 \
  --prime-base \
  --prime-fraction 0.5 \
  -- cargo test -j 1 -p agentfs-core -p ah-agents -p agent-browser-profiles --lib --tests --bins -- --test-threads=1
```

### 5-instance headline

Same command with `--instances 5`.

## Disk usage caveat (AgentFS)

On the Linux host, `statvfs()` deltas on the AgentFS mount reported `0`. To still get meaningful disk deltas, `workspace_bench` also measures the underlying HostFS backing store root via `du` when `AGENTFS_FUSE_HOSTFS_ROOT` is set.

If this happens on macOS too, set `AGENTFS_FUSE_HOSTFS_ROOT` to the HostFS root you configured for the daemon (example: `$REPO/tmp/agentfs-hostfs`) and include the `hostfs_*` deltas from `summary.txt`. If you still need manual verification, also record:

```bash
du -sk <backing-store-root>
df -k <backing-store-root>
```

## Known multi-instance pitfalls (AgentFS)

If you hit failures or suspicious slowdowns, include the relevant `instances/instance-*.log` excerpts.

Two Linux issues we had to address on `workspace-bench`:

- Cargo build locking: cargo uses `target/.cargo-lock` for build directory exclusion. Inheriting it from a primed base snapshot can serialize “parallel” runs; `workspace_bench` mitigates by removing `target/.cargo-lock` after priming.
- Artifact corruption: concurrent builds in different branches can corrupt artifacts if `target/` inode mappings are shared (rustc error: `memory map must have a non-zero length`). The AgentFS FUSE adapter mitigates by making inode mappings under `target/` branch-scoped.

If you see either of these on macOS, include:

- The `summary.txt`
- The relevant `instances/instance-*.log` excerpt(s)

## What to send back

For each run directory under `test-runs/workspacebench/<timestamp>/`:

- `summary.txt`
- `run.json`
- `prime.log` (if priming enabled)
- `instances/instance-*.log` (only if failures/oddities; otherwise just note the path)
