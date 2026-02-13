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

## Current Status

As of 2026-02-13, this branch has locked micro baselines in `docs/TUI-Profiling-Results.md`.
The macro harness results and the Codex CLI / Claude Code comparison numbers are planned
but not yet recorded in a committed table.
