# TUI Competitor Baselines

This document defines the **macro** performance baselines used to compare Agent Harbor's
terminal UI (TUI) against other terminal-first agents, especially:

- Codex CLI
- Claude Code

These baselines are intentionally **end-to-end** (tmux + terminal IO + event loop), so
they reflect what users experience: responsiveness after idle, UI update latency, CPU
and memory footprint, and terminal write behavior.

For microbenchmarks and render-path instrumentation (alloc counters, DHAT, Criterion),
see:

- `docs/TUI-Profiling-Guide.md`
- `docs/TUI-Profiling-Results.md`

## Why Macro Baselines (Not Criterion)

Criterion and render microbenchmarks are great for Agent Harbor internal regressions, but
they are **not comparable across tools** because:

- different rendering stacks (ratatui vs custom, stdout vs alternate-screen),
- different IO strategies (full redraw vs diff writes),
- different workloads (network output, streaming logs, background processing).

For Codex CLI / Claude Code comparisons, treat macro metrics as the source of truth.

## Standard Measurement Setup (Fairness Rules)

Use the same setup for every run:

- Same machine, same power/thermal state, same CPU governor if you can control it.
- Same terminal emulator and font.
- Same tmux version and config (especially escape-time and mouse settings).
- Same pane size (record width x height).
- Record: git commit (for Agent Harbor), tool version, timestamp, kernel version.

If any of these differ, record it explicitly next to the results.

## Standard Scenarios (Cross-Tool)

Macro comparisons only make sense if the action is "local" (no network IO) and the visible
screen change is unambiguous.

Recommended baseline actions (choose what exists in each tool, but keep the spirit identical):

- **Type 1 character in the prompt/input** (should immediately update the input line).
- **Backspace 1 character** (should immediately update the input line).
- **Focus cycle / panel toggle** (a key that changes focus locally without triggering network work).

For `DS-147` (idle-resume), use the _same_ "type 1 character" action after the configured idle
period (e.g. 10 minutes), so the measured latency reflects idle effects rather than workload
differences.

## Metrics (What We Record)

### 1) Keypress -> Visible Update Latency

Goal: measure the distribution of "how long until the screen actually changes after a key".

Record:

- p50 / p95 / p99 (ms)
- number of samples
- action used (e.g. focus cycle, scroll, type character)

Implementation guidance:

- Use tmux-driven input (`tmux send-keys`) to ensure consistent key delivery.
- Detect the first visible update by polling `tmux capture-pane` and comparing content.
- Measure wall-clock time from key injection to first observed pane diff.

Scripts:

```bash
# One-off per-tool run (prints markdown rows + writes per-tool artifacts).
python3 crates/ah-tui/scripts/tmux_latency_harness.py --pane 160x40 --action-keys a --samples 50 --idle-minutes 5

# Canonical repeated suite for cross-tool comparisons (recommended):
just bench-tui-macro-latency-competitors --runs 5 --samples 50

# Agent Harbor regression check against the DS-147 baseline file:
just bench-tui-macro-latency-regression --runs 5 --samples 50

# Refresh the baseline file from a clean suite run:
just bench-tui-macro-latency-regression --runs 5 --samples 50 --write-baseline
```

Canonical suite artifacts are written under `.checkpoint/logs/tmux-macro-latency/<date>-<ts>-<pid>/`,
with aggregate metrics in `suite.json`.
Latest canonical suite in this workspace:
`.checkpoint/logs/tmux-macro-latency/canonical/2026-02-16-2026-02-16-041955-1070632/suite.json`.

Note: `bench-tui -- event_to_render` is a good internal proxy, but does not include tmux
or terminal IO. Use it for internal regressions; do not use it for cross-tool comparisons.

### 2) Idle-Resume Latency (DS-147)

Goal: measure "first key after long idle" latency.

Record:

- Idle duration (e.g. 5 min, 10 min)
- Time to first visible update after the first key (ms)
- Any warm-up effect across the first N keys (optional)

This is the primary macro metric for the DS-147 class of problems.

### 3) Process Metrics Over Time (CPU / RSS / FDs / Context Switches)

Use the existing `/proc` sampler:

```bash
python3 crates/ah-tui/scripts/live_profile_proc.py <PID> --duration 60 --interval 1
```

Record:

- RSS: min/max/mean and growth over the run
- CPU ticks/s (or derived CPU%) and burst peaks
- context switch deltas (voluntary + nonvoluntary)
- FD count (growth indicates leaks)

This is valid for both Agent Harbor and competitor tools (they are just processes).

### 4) Terminal IO Rate (Optional, But High Signal)

When diagnosing "why does it feel slow in tmux", syscall summaries help.

Example (manual):

```bash
sudo strace -c -p <PID> -e trace=write,read,futex,clock_gettime -f 2>&1 &
sleep 5 && kill %1
```

Record:

- write() call rate and time spent in writes
- futex() rate (contention proxy)

## Where Results Live

- Agent Harbor micro baselines: `docs/TUI-Profiling-Results.md`
- Macro + competitor baselines: this file
- Work-in-progress notes and run logs: `.checkpoint/STATUS.md` and `.checkpoint/MANIFEST.yml`

## Results Tables (Macro Baselines)

These tables are intended to be filled in with numbers captured using the standard measurement
setup above (same host, tmux pane size, and scenario).

When recording competitor results (Codex CLI / Claude Code), prefer storing **deltas vs the Agent
Harbor row from the same run setup**, not deltas vs `bench-tui`.

### Keypress -> Visible Update Latency (tmux capture-pane)

| Date       | Tool         | Version                     | Pane (WxH) | Action | Samples | p50 (ms) | p95 (ms) | p99 (ms) | Notes                                                            |
| ---------- | ------------ | --------------------------- | ---------- | ------ | ------: | -------: | -------: | -------: | ---------------------------------------------------------------- |
| 2026-02-16 | Agent Harbor | git:004c04d6c               | 160x40     | a      |      50 |     5.27 |    10.55 |    11.07 | median over 3 runs; idle=5.0min; startup_wait=5s; timeout=2000ms |
| 2026-02-16 | Codex CLI    | codex-cli 0.64.0-alpha.5-ah | 160x40     | a      |      50 |    17.73 |    21.52 |    21.81 | median over 3 runs; idle=5.0min; startup_wait=5s; timeout=2000ms |
| 2026-02-16 | Agent Harbor | git:9da2e8905               | 160x40     | a      |      50 |     4.44 |    18.73 |    20.04 | canonical suite median over 3 runs; idle=5.0min                  |
| 2026-02-16 | Codex CLI    | codex-cli 0.64.0-alpha.5-ah | 160x40     | a      |      50 |    27.98 |    32.40 |    33.60 | canonical suite median over 3 runs; idle=5.0min                  |
| 2026-02-16 | Claude Code  | 2.1.15 (Claude Code)        | 160x40     | a      |      50 |    23.79 |    39.18 |    39.58 | canonical suite median over 3 runs; idle=5.0min                  |
| 2026-02-14 | Agent Harbor | git:62699bcd4               | 160x40     | a      |      50 |    14.99 |    19.05 |    20.11 | isolated AH_HOME/AH_SOCKET_DIR + TMUX_TEST_SOCKET; idle=5.0min   |
| 2026-02-14 | Codex CLI    | codex-cli 0.64.0-alpha.5-ah | 160x40     | a      |      50 |    26.40 |    30.96 |    31.94 | idle=5.0min                                                      |
| 2026-02-14 | Claude Code  | 2.1.15 (Claude Code)        | 160x40     | a      |      50 |    14.41 |    18.62 |    19.01 | idle=5.0min                                                      |

### Idle-Resume Latency (DS-147 class)

| Date       | Tool         | Version                     | Pane (WxH) | Idle (min) | Samples | p50 (ms) | p95 (ms) | p99 (ms) | Notes                                                          |
| ---------- | ------------ | --------------------------- | ---------- | ---------: | ------: | -------: | -------: | -------: | -------------------------------------------------------------- |
| 2026-02-16 | Agent Harbor | git:004c04d6c               | 160x40     |          5 |       1 |     4.25 |     4.25 |     4.25 | median over 3 runs; startup_wait=5s; timeout=2000ms            |
| 2026-02-16 | Codex CLI    | codex-cli 0.64.0-alpha.5-ah | 160x40     |          5 |       1 |    21.31 |    21.31 |    21.31 | median over 3 runs; startup_wait=5s; timeout=2000ms            |
| 2026-02-16 | Agent Harbor | git:9da2e8905               | 160x40     |          5 |       1 |    13.45 |    13.45 |    13.45 | canonical suite median over 3 runs                             |
| 2026-02-16 | Codex CLI    | codex-cli 0.64.0-alpha.5-ah | 160x40     |          5 |       1 |    27.29 |    27.29 |    27.29 | canonical suite median over 3 runs                             |
| 2026-02-16 | Claude Code  | 2.1.15 (Claude Code)        | 160x40     |          5 |       1 |    18.89 |    18.89 |    18.89 | canonical suite median over 3 runs                             |
| 2026-02-14 | Agent Harbor | git:62699bcd4               | 160x40     |          5 |       1 |    16.25 |    16.25 |    16.25 | isolated AH_HOME/AH_SOCKET_DIR + TMUX_TEST_SOCKET; idle=5.0min |
| 2026-02-14 | Codex CLI    | codex-cli 0.64.0-alpha.5-ah | 160x40     |          5 |       1 |    29.37 |    29.37 |    29.37 | idle=5.0min                                                    |
| 2026-02-14 | Claude Code  | 2.1.15 (Claude Code)        | 160x40     |          5 |       1 | 30000.00 | 30000.00 | 30000.00 | idle=5.0min; timed out (30s cap)                               |

### Process Metrics (/proc sampler)

| Date       | Tool         | Version                     | Duration (s) | RSS mean/max (MB) | CPU mean/max (%) | FDs max | Ctx switches/s | Notes                                                                        |
| ---------- | ------------ | --------------------------- | -----------: | ----------------: | ---------------: | ------: | -------------: | ---------------------------------------------------------------------------- |
| 2026-02-16 | Agent Harbor | git:004c04d6c               |           20 |       19.9 / 20.3 |        0.2 / 0.2 |      15 |              6 | headless `ah agent record --cols 160 --rows 40 sleep 600`                    |
| 2026-02-14 | Agent Harbor | git:9d3c37142               |           20 |       21.3 / 21.3 |          3.3 / 5 |      24 |             64 | tmux 160x40; `target/release/ah agent record --cols 160 --rows 40 sleep 600` |
| 2026-02-14 | Agent Harbor | git:0cb187db9               |           20 |       29.1 / 29.1 |          0.3 / 1 |      24 |             59 | tmux 160x40; same scenario, with record-viewer redraw gating                 |
| 2026-02-14 | Codex CLI    | codex-cli 0.64.0-alpha.5-ah |           20 |       21.7 / 21.7 |          0.0 / 0 |     N/A |              0 | tmux 160x40; `codex` launched idle (no input)                                |
| 2026-02-14 | Claude Code  | 2.1.15                      |           20 |     262.0 / 309.6 |         1.1 / 21 |      26 |              3 | tmux 160x40; `claude` launched idle (no input)                               |

## Current Status

As of 2026-02-14, this branch has locked micro baselines in `docs/TUI-Profiling-Results.md`
(latest: git:`ad7b271b8`).
Initial process-level macro baselines (CPU/RSS) have been recorded above; the keypress->visible
and idle-resume latency tables are now recorded (notable: Claude Code idle-resume hit the 30s cap).
