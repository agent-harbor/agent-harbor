# Agent Harbor Benchmarks

## Overview

This document specifies the Agent Harbor end-to-end benchmark suite.
The benchmarks answer the question: **how much overhead does Agent Harbor
add when a real coding agent works on a real project?**

The suite drives real third-party agents (Claude Code, Codex) through
scripted coding sessions using the `llm-api-proxy` mock server. Both a
**vanilla** run (agent launched directly) and an **Agent Harbor** run
(agent launched via `ah agent start` with workspace isolation) execute
the same scenario against the same mock server. The mock server's
request log reveals exactly where time is spent.

## Goals

1. **Quantify end-to-end overhead** of Agent Harbor (sandbox, AgentFS,
   session recording, command tracing) vs vanilla agent execution.
2. **Compare snapshot engines** (ZFS, Btrfs, AgentFS FUSE, AgentFS
   interpose, git shadow-commits) on time and disk usage.
3. **Demonstrate CoW advantage** — show that copy-on-write overlays
   eliminate the dependency-installation tax and share build caches.
4. **Measure filesystem performance** through realistic operations:
   file reads, grep, writes, builds, and incremental rebuilds.
5. **Catch regressions** over time via CI tracking.

## Architecture

### Agent benchmark mode (primary)

The primary benchmark mode drives a real agent through a multi-step
coding session:

```
┌──────────────┐     LLM requests     ┌──────────────────┐
│  Agent       │ ──────────────────→   │  llm-api-proxy   │
│  (claude,    │                       │  test-server     │
│   codex)     │ ←──────────────────   │                  │
│              │     Scripted          │  --scenario file │
│              │     responses         │  --request-log   │
└──────────────┘                       └──────────────────┘
       │
       │ Vanilla: launched directly with ANTHROPIC_BASE_URL
       │ AH:     launched via ah agent start --llm-api-proxy-url
       │
       ▼
  Real file operations in the workspace
  (read, write, grep, build, test)
```

Both vanilla and AH runs use the **same agent binary**, the **same
scenario**, and the **same mock server**. The only difference is
whether Agent Harbor wraps the execution.

**Vanilla baseline**: The agent is launched directly in a git worktree
with environment variables pointing to the mock server:

```bash
ANTHROPIC_BASE_URL=http://localhost:$PORT \
ANTHROPIC_API_KEY=bench-session \
claude "Implement the task" --print
```

**AH baseline**: The agent is launched through Agent Harbor:

```bash
ah agent start --agent claude-code \
  --llm-api-proxy-url http://localhost:$PORT \
  --fs-snapshots zfs \
  --prompt "Implement the task"
```

### Sandbox benchmark mode (supplementary)

A faster mode that runs `ah agent sandbox -- <test_command>` without
the mock server. Measures raw provider overhead on build/test
commands. Good for CI regression detection.

```bash
ah agent sandbox --fs-snapshots zfs -- sh -c 'make clean && make'
```

## What We Measure

### Timing metrics (agent mode)

The mock server logs every LLM request with an RFC3339 timestamp.
The gaps between consecutive requests reveal how long the agent spent
executing tools — this is where filesystem overhead shows up.

| Metric            | Definition                      | What it reveals                           |
| ----------------- | ------------------------------- | ----------------------------------------- |
| **T_startup**     | Agent spawn → first LLM request | Agent init + workspace mount overhead     |
| **T_first_tool**  | 1st request → 2nd request       | First tool execution round-trip           |
| **T_build_gap**   | Largest inter-request gap       | Build/test execution time through overlay |
| **T_total**       | First request → last request    | Total agent session time                  |
| **Per-step gaps** | Delta between each request pair | Per-operation filesystem overhead         |

### Phase breakdown (sandbox mode)

Each run is decomposed via `tracing::info!` log lines from
`ah agent sandbox` (target: `ah::sandbox::phases`):

| Phase                   | What it measures                             |
| ----------------------- | -------------------------------------------- |
| **workspace_provision** | Snapshot/clone/worktree creation             |
| **dep_setup**           | pip/npm install in worktree (CoW skips this) |
| **sandbox_setup**       | Namespace, cgroups, network isolation        |
| **command**             | Build/test command execution                 |
| **cleanup**             | Snapshot/worktree teardown                   |

### Filesystem cost

Disk usage of each workspace measured from inside the sandbox before
cleanup. For CoW providers, `du` reflects only the delta (modified
files). For worktrees, `du` reflects the full copy + installed deps.

### Workspace integrity

For all non-in-place configs, the harness verifies the original
workspace was not modified after the run.

### Outcome validation

Every run validates exit code = 0. Runs with non-zero exit codes
are excluded from aggregates and flagged in the report.

## Configuration Matrix

### Overhead comparison (how much does each AH layer cost?)

| Config        | Sandbox | Snapshots    | What it shows         |
| ------------- | ------- | ------------ | --------------------- |
| `in-place`    | No      | No           | Absolute baseline     |
| `vanilla`     | No      | Git worktree | Traditional isolation |
| `ah-in-place` | Yes     | Disabled     | Pure sandbox overhead |

### Snapshot engine comparison (which engine is fastest?)

| Config                 | Engine             | Type                      |
| ---------------------- | ------------------ | ------------------------- |
| `ah-git`               | Git shadow commits | Worktree (not CoW)        |
| `ah-zfs`               | ZFS                | CoW snapshot + clone      |
| `ah-btrfs`             | Btrfs              | CoW subvolume snapshot    |
| `ah-agentfs-fuse`      | AgentFS FUSE       | CoW user-space overlay    |
| `ah-agentfs-interpose` | AgentFS interpose  | CoW library interposition |

## Pre-Warming Levels

The benchmark supports three warmup levels to show how CoW overlays
scale with workspace maturity:

### Level 0: source-only

Just the git clone. No dependencies installed, no build artifacts.
Shows the full cold-start cost. This is the worst case for worktrees
(must install all deps) and the best demonstration of CoW advantage
(deps are shared from the base).

### Level 1: deps-installed

`setup_command` has been run (pip install, npm install, etc.).
Dependencies are in the base workspace. CoW overlays share them
automatically. Worktrees must reinstall.

### Level 2: deps-and-build (default)

Both `setup_command` and `test_command` have been run once. Build
caches (target/, \_\_pycache\_\_, .o files) are warm. CoW overlays
share build artifacts, enabling incremental builds. Worktrees start
from scratch.

The report shows all three levels to demonstrate the scaling advantage
of CoW as the base workspace grows.

## Scenario Design

Each benchmark scenario scripts a realistic multi-step development
session targeting 30-60 seconds of wall-clock time with 8-15 tool
calls. The scenario must exercise:

1. **File reads** — read several source files (tests read throughput)
2. **Grep/search** — search for patterns across files (tests AgentFS
   read performance and metadata operations)
3. **File writes** — modify existing files, create new files (tests
   CoW write behavior)
4. **Build** — compile or prepare the project (tests build performance
   through the overlay, largest single time gap)
5. **Test execution** — run the test suite (tests command execution
   through sandbox)
6. **Iteration** — modify code and rebuild (tests incremental build
   through CoW overlay, exercises write-after-read paths)

The scenario uses `time <command>` wrappers where possible to get
command-level timing visible in the output.

### Scenario format

Scenarios use the standard `llm-api-proxy` test-server YAML format.
The mock server receives LLM requests from the agent and returns
scripted responses that instruct the agent to perform specific
operations.

## Project Selection

### Criteria

1. **Reliable test suite** — tests must pass consistently (exit 0).
2. **Meaningful build time** — target 5-60 seconds for builds.
3. **Non-trivial file count** — enough files that `git worktree add`
   takes measurable time and CoW savings are visible.
4. **Diverse ecosystems** — interpreted (Python), compiled (Rust, C),
   dependency-heavy (pip/npm) and standalone.

### Catalog

Defined in `bench/projects.toml` with per-project:

- `repo_url` / `commit_sha` — reproducible clone target
- `setup_command` — install deps in base repo
- `test_command` — build/test command for sandbox mode
- `worktree_setup_command` — dep setup for fresh worktrees
- `scenario_file` — scenario YAML for agent mode
- `initial_prompt` — prompt for the agent

## Test Infrastructure

### Test filesystem (development)

By default, projects are cloned into the test filesystem created by
`just create-test-filesystems`:

- ZFS: `/AH_test_zfs/test_dataset`
- Btrfs: `~/.cache/agent-harbor/btrfs_mount/test_subvol`
- AgentFS FUSE: worktree-specific mount from `daemonctl print-mount-point`

The `ah-fs-snapshots-daemon` (started via
`just start-ah-fs-snapshots-daemon`) manages snapshot operations.

### System-wide mode

With `--system-wide`, the harness uses the real filesystem and
system daemon. Produces results representative of end-user
performance.

## Output Format

### `bench-results.json` — CI tracking

Compatible with `github-action-benchmark` (`customSmallerIsBetter`).
Includes wall-clock medians, per-phase medians, timing metrics, and
disk usage per config/project/warmup-level combination.

### `bench-results-detailed.json` — Full data

Nested structure with per-run details: phases, disk usage, exit codes,
timing metrics (T_startup, T_first_tool, per-step gaps), errors,
workspace integrity results.

### `bench-results.html` — Human-readable report

Self-contained HTML with:

- **Sandbox benchmarks**: Stacked phase bars, disk usage, vs-vanilla ratios
- **Agent benchmarks**: Request timeline, inter-request gaps, T_startup /
  T_first_tool / T_build_gap comparison
- **Warmup comparison**: Side-by-side results across warmup levels

## CI Integration

GitHub Actions workflow (`.github/workflows/benchmarks.yml`):

- Runs on `[self-hosted, nixos, x86-64-v3, bare-metal]`
- Sets up test filesystems and daemon
- Builds release binaries
- Runs both sandbox and agent benchmarks
- Stores results via `benchmark-action/github-action-benchmark`

## Running Locally

```bash
# Prerequisites
just clean-restart-ah-fs-snapshots-daemon

# Sandbox benchmarks (fast)
just bench-ah -- --mode sandbox --projects lua

# Agent benchmarks (full pipeline)
just bench-ah -- --mode agent --projects lua --agent claude-code

# Full run with all warmup levels
just bench-ah-report -- --warmup-level all

# System-wide mode
just bench-ah -- --system-wide --repo-cache /path/on/zfs
```

## License

Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
