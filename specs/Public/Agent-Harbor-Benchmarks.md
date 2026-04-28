# Agent Harbor Benchmarks

## Overview

This document specifies the Agent Harbor end-to-end benchmark suite. The
benchmarks measure the overhead that Agent Harbor adds — sandbox isolation,
AgentFS filesystem snapshots, session recording — compared to a vanilla
git-worktree workflow, using real open-source projects as test subjects.

The harness drives the `ah` CLI exactly as a real user would — through
`ah agent sandbox`. It does **not** instantiate internal library components
directly, ensuring measurements reflect production behaviour.

## Goals

1. **Quantify overhead** of each Agent Harbor layer (sandbox, snapshot
   provisioning, cleanup) relative to vanilla git worktree isolation.
2. **Compare snapshot engines** — ZFS, Btrfs, AgentFS FUSE, AgentFS
   interpose, git shadow-commits — on both time and disk usage.
3. **Demonstrate CoW advantage** — show that copy-on-write overlays
   eliminate the dependency-installation tax that worktree-based
   approaches incur.
4. **Catch regressions** — track results over time in CI so that
   performance regressions are detected early.

## What We Measure

### 1. Wall-clock time

Total time from "I want an isolated workspace" to "the command finished and
everything is cleaned up." This includes workspace provisioning, dependency
installation, command execution, and cleanup.

### 2. Phase breakdown

Each run is decomposed into phases so developers can see **where** time is
spent:

| Phase                   | Vanilla (git worktree) | AH sandbox (CoW)     | AH sandbox (git)   |
| ----------------------- | ---------------------- | -------------------- | ------------------ |
| **workspace_provision** | `git worktree add`     | Snapshot/clone       | Shadow worktree    |
| **dep_setup**           | pip/npm install        | (shared via CoW — 0) | pip/npm install    |
| **sandbox_setup**       | —                      | Namespace, cgroups   | Namespace, cgroups |
| **command**             | build/test             | build/test           | build/test         |
| **cleanup**             | `git worktree remove`  | Provider cleanup     | Shadow cleanup     |

**Important**: The `ah-git` provider creates a git worktree (not a CoW
overlay), so it incurs the same dependency-installation tax as vanilla.
The benchmark harness prepends `worktree_setup_command` to the sandbox
command for this provider.

For AH runs, phases are extracted from structured `tracing::info!` log
lines emitted by `ah agent sandbox` (target: `ah::sandbox::phases`). For
vanilla runs, phases are measured by timing each step in the Python harness.

### 3. Filesystem cost

Disk usage of each workspace after the command completes, before cleanup:

- **Vanilla worktree**: Full working-tree copy + installed dependencies.
  Git shares object storage via alternates, but the working tree is a
  full copy. `du -sb` captures this accurately.
- **AH with CoW overlay (ZFS, AgentFS FUSE/interpose)**: `du` on the
  overlay mount reflects only modified/added files (the "delta").
  The base is shared via CoW.
- **AH with git provider**: Shadow worktree — similar to vanilla in terms
  of working-tree copy cost.

### 4. Comparison axes

The report presents results along two independent axes:

**Axis 1 — Sandbox overhead** (snapshot engine held constant or disabled):

| Config        | Sandbox | Snapshots          | Shows                 |
| ------------- | ------- | ------------------ | --------------------- |
| `in-place`    | No      | No                 | Absolute baseline     |
| `vanilla`     | No      | N/A (git worktree) | Traditional isolation |
| `ah-in-place` | Yes     | Disabled           | Pure sandbox overhead |

**Axis 2 — Snapshot engine comparison** (sandbox always enabled):

| Config                 | Engine             | Type                        |
| ---------------------- | ------------------ | --------------------------- |
| `ah-git`               | Git shadow commits | Worktree (not CoW)          |
| `ah-zfs`               | ZFS                | CoW (snapshot + clone)      |
| `ah-btrfs`             | Btrfs              | CoW (subvolume snapshot)    |
| `ah-agentfs-fuse`      | AgentFS FUSE       | CoW (user-space overlay)    |
| `ah-agentfs-interpose` | AgentFS interpose  | CoW (library interposition) |

For each engine, the report shows both the **time overhead** and the
**disk usage cost** compared to vanilla and to other engines.

### 5. Outcome validation

Every benchmark run validates that the test command succeeded (exit
code 0). Runs with non-zero exit codes are excluded from aggregate
statistics and flagged in the report. This prevents silent failures
from producing misleading results (e.g., a command that fails
immediately appearing artificially fast).

### 6. Workspace integrity

For all non-in-place configurations, the harness verifies that the
original workspace was not modified after the sandbox run. This is a
correctness check — Agent Harbor should never write to the base repo
when using snapshot isolation.

## Configuration Matrix

| Config                 | How it runs                                         | What it measures                 |
| ---------------------- | --------------------------------------------------- | -------------------------------- |
| `in-place`             | Test command directly in base repo                  | Absolute baseline (no isolation) |
| `vanilla`              | `git worktree add` + dep setup + test + cleanup     | Traditional isolation baseline   |
| `ah-in-place`          | `ah agent sandbox --fs-snapshots disable`           | Pure sandbox overhead            |
| `ah-git`               | `ah agent sandbox --fs-snapshots git`               | Git shadow-commit provider       |
| `ah-zfs`               | `ah agent sandbox --fs-snapshots zfs`               | ZFS snapshot + clone             |
| `ah-btrfs`             | `ah agent sandbox --fs-snapshots btrfs`             | Btrfs subvolume snapshot         |
| `ah-agentfs-fuse`      | `ah agent sandbox --fs-snapshots agentfs-fuse`      | AgentFS FUSE overlay             |
| `ah-agentfs-interpose` | `ah agent sandbox --fs-snapshots agentfs-interpose` | AgentFS interpose overlay        |

Not all configs are available on all platforms or for all repo locations.
The harness probes availability per-repo (via `ah agent fs status`) and
skips unavailable configs with a clear message.

## Test Infrastructure

### Test filesystem (development)

By default, the benchmark clones projects into the test filesystem created
by `just create-test-filesystems`. This is a file-backed filesystem (ZFS
pool `AH_test_zfs`, Btrfs loop mount, AgentFS FUSE mount) that provides
all snapshot providers in a controlled environment.

The test filesystem introduces a small performance penalty because it
resides on a file within the host filesystem, but this penalty is
consistent across all configurations and does not affect relative
comparisons.

The benchmark uses the test instance of `ah-fs-snapshots-daemon` started
via `just start-ah-fs-snapshots-daemon`, which isolates snapshot
operations to the test datasets (`AH_test_zfs/test_dataset`,
`btrfs_mount/test_subvol`).

### System-wide mode (production)

With `--system-wide`, the benchmark clones projects into a user-specified
directory on the real filesystem and uses the system-wide Agent Harbor
daemon. This mode produces results representative of actual end-user
performance but requires a running system daemon and appropriate
filesystem setup.

```bash
# Development mode (default) — uses test filesystems
just bench-ah

# System-wide mode — uses real filesystem + system daemon
just bench-ah -- --system-wide --repo-cache /path/on/zfs/volume
```

## Project Selection

### Selection Criteria

1. **Open-source** with a stable tagged release (pinned commit).
2. **Reliable test suite** — tests must pass consistently (exit code 0).
   Projects with flaky tests are unsuitable.
3. **Meaningful build/test time** — target 5-60 seconds so benchmark
   noise is small relative to signal.
4. **Diverse language/ecosystem mix** — interpreted with dependencies
   (Python, Node.js), compiled (Rust, C), standalone.
5. **Dependency patterns** — some projects have heavy dependency trees
   (the "worktree tax" for pip/npm), others have none.
6. **Non-trivial project size** — small toy projects don't represent
   real-world workloads. Projects should have enough files and build
   complexity to exercise filesystem operations meaningfully.

### Project Catalog

Defined in `bench/projects.toml`. Each project specifies:

| Field                     | Purpose                                               |
| ------------------------- | ----------------------------------------------------- |
| `repo_url` / `commit_sha` | Reproducible clone target                             |
| `setup_command`           | One-time setup in base repo (install deps, configure) |
| `test_command`            | Build/test command to benchmark                       |
| `worktree_setup_command`  | Dep setup for fresh worktrees/git-shadows             |

The `worktree_setup_command` is the "worktree tax" — for CoW overlays,
this cost is zero because the base deps are shared via the overlay. For
vanilla worktrees and the `ah-git` provider (which also creates worktrees),
this cost is significant.

## Warmup Strategy

Before benchmark runs, the base repo is warmed in two steps:

1. **Warm deps**: Run `setup_command` (pip install, npm install, configure)
2. **Warm build**: Run `test_command` once (primes target/, \_\_pycache\_\_,
   .o files)

This ensures CoW snapshot providers share a warm base. Vanilla worktrees
and `ah-git` start from scratch — which is the real-world penalty we
measure.

The warmup steps are logged in the benchmark output so the report shows
that they were executed.

## Benchmark Scenarios

For future full-agent E2E benchmarks, scenario YAML files in
`bench/scenarios/` script multi-step coding sessions driven through the
`llm-api-proxy` mock server. Each scenario simulates a realistic agent
workflow:

1. Read project structure and source files
2. Modify code (add a function, fix a bug)
3. Run build / compile
4. Run test suite
5. Iterate on failures

These scenarios exercise the full Agent Harbor pipeline including session
recording, command tracing, and auto-snapshots. The mock server's
nanosecond-precision timestamps allow measuring time-to-first-thought,
inter-tool gaps, and build wait times.

## Phase Instrumentation

### AH sandbox phases (Rust)

`ah agent sandbox` emits structured log lines at INFO level with
target `ah::sandbox::phases`:

```
INFO ah::sandbox::phases: phase="workspace_ready" elapsed_ms=142 provider="Zfs" working_copy="CowOverlay" Sandbox workspace prepared
```

The benchmark harness sets `RUST_LOG=warn,ah::sandbox::phases=info` to
capture only these lines without impacting performance with verbose
debug logging.

Phase boundaries:

- `start` — entry to sandbox run
- `workspace_ready` — snapshot/workspace provisioned
- `sandbox_ready` — namespace/cgroups configured
- `command_start` — child process about to spawn
- `command_end` — child process exited
- `cleanup_done` — workspace cleanup complete

### Vanilla phases (Python)

The Python harness times each step with `time.time_ns()`:
`git worktree add` → `worktree_setup_command` → `test_command` →
`du -sb` → `git worktree remove`.

## Output Format

### 1. `bench-results.json` — CI tracking

Compatible with `github-action-benchmark` (`customSmallerIsBetter`).
Includes wall-clock medians, per-phase medians, and disk usage per
config/project combination.

### 2. `bench-results-detailed.json` — Full data

Nested structure with per-run details including phases, disk usage,
exit codes, errors, and workspace integrity results.

### 3. `bench-results.html` — Human-readable report

Self-contained HTML page with:

- **Stacked bar chart**: Phase breakdown per config (workspace=blue,
  deps=yellow, sandbox=orange, command=green, cleanup=gray)
- **Phase columns**: Individual phase durations in the comparison table
- **Disk usage section**: Per-config disk cost with bar chart
- **vs-vanilla ratios**: Color-coded (green ≤1.05x, yellow ≤1.20x,
  red >1.20x)
- **Workspace integrity**: Pass/fail indicator
- **Failure counts**: Number of runs excluded due to non-zero exit codes

## CI Integration

GitHub Actions workflow (`.github/workflows/benchmarks.yml`):

- Runs on `[self-hosted, nixos, x86-64-v3, bare-metal]`
- Triggered on pushes to `main` that touch relevant crates, or manual
  dispatch
- Sets up test filesystems and daemon before running benchmarks
- Builds release binaries, runs benchmarks with 5 measured runs
- Stores results via `benchmark-action/github-action-benchmark` to
  `gh-pages` at `dev/bench/`
- 115% alert threshold for regressions

## Running Locally

```bash
# Prerequisites: start the daemon and create test filesystems
just clean-restart-ah-fs-snapshots-daemon

# Quick run with one project
just bench-ah -- --projects lua --configs in-place,vanilla --runs 2

# Full run with HTML report
just bench-ah-report

# System-wide mode (real filesystem, system daemon)
just bench-ah -- --system-wide --repo-cache /path/on/zfs
```

The harness auto-builds required binaries (`ah`) if they are not found.

## License

Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
