# TUI Profiling Guide

<!-- cspell:words samply -->

This guide documents the profiling and benchmarking infrastructure for the
Agent Harbor TUI rendering path. Use these tools to measure CPU, memory,
allocation counts, and rendering responsiveness before and after optimization
work.

For the research that motivated this infrastructure, see
[TUI-Rendering-Optimization-Research.md](TUI-Rendering-Optimization-Research.md).

## Quick Reference

| Command                                                    | What it does                         | Output                                             |
| ---------------------------------------------------------- | ------------------------------------ | -------------------------------------------------- |
| `just bench-tui`                                           | Criterion benchmarks (render timing) | `target/criterion/` HTML reports                   |
| `just bench-tui-macro-latency`                             | Repeated tmux macro suite            | `.checkpoint/logs/tmux-macro-latency/*/suite.json` |
| `just bench-tui-macro-latency-competitors`                 | Fixed 3-tool macro suite             | `.checkpoint/logs/tmux-macro-latency/*/suite.json` |
| `just bench-tui-macro-latency-regression`                  | DS-147 regression gate (AH preset)   | suite summary + baseline check result              |
| `just profile-tui-heap`                                    | DHAT heap profiling (100 frames)     | `dhat-heap.json`                                   |
| `just profile-tui-alloc`                                   | Per-frame allocation counter         | stdout table                                       |
| `just flamegraph-tui`                                      | CPU flamegraph via `perf`            | `target/flamegraph-tui.svg`                        |
| `python3 crates/ah-tui/scripts/live_profile_proc.py <PID>` | Live /proc sampling                  | TSV file + summary                                 |

## 0. Macro Latency Suite (`just bench-tui-macro-latency*`)

Use this for end-to-end responsiveness in tmux (keypress->visible and idle-resume).

```bash
# Full 3-tool suite (Agent Harbor + Codex CLI + Claude Code), idle fixed to 5 minutes.
just bench-tui-macro-latency-competitors --runs 5 --samples 50

# Agent Harbor only, fail if thresholds in baseline file are exceeded.
just bench-tui-macro-latency-regression --runs 5 --samples 50

# Refresh baseline thresholds from the current suite medians.
just bench-tui-macro-latency-regression --runs 5 --samples 50 --write-baseline
```

Baseline file:

- `crates/ah-tui/scripts/baselines/tmux_macro_latency_baseline.json`

## 1. Criterion Benchmarks (`just bench-tui`)

### What It Measures

End-to-end render timing across five benchmark groups:

- **full_render** — `render()` with varying card counts (0/1/4/8), activity
  entries (0/3/6), and viewport sizes (80×24 through 188×45).
- **multi_frame_diff** — Steady-state differential rendering cost (frame 2+)
  using ratatui's persistent terminal double-buffer.
- **text_processing** — Hot-path text sanitization functions
  (`sanitize_display_text`, `sanitize_single_line`) with clean text, ANSI-heavy
  text, and truncation scenarios.
- **event_to_render** — Full responsiveness cycle: `handle_key_event()` +
  `render()` for character input, Tab focus cycling, and scroll with many cards.
- **scaling** — Card count regression curve (1→32 cards at 160×40) to detect
  superlinear scaling in layout or rendering.

### Running

```bash
# Run all benchmark groups
just bench-tui

# Run a single group
just bench-tui -- scaling

# Run with a filter
just bench-tui -- "full_render/cards=4"
```

### Interpreting Results

Criterion produces HTML reports in `target/criterion/`. Open
`target/criterion/report/index.html` in a browser for an overview with
violin plots and regression analysis.

Key things to check:

- **Mean and median** should be close (no outlier skew).
- **Comparison** against the baseline — Criterion auto-detects regressions
  between runs.
- **scaling** group — plot card count vs render time. Linear is expected;
  superlinear suggests O(n²) algorithms.

### Saving a Baseline

```bash
# Save the current results as a named baseline
just bench-tui -- --save-baseline before-optimization

# Compare against the baseline after making changes
just bench-tui -- --baseline before-optimization
```

## 2. DHAT Heap Profiling (`just profile-tui-heap`)

### What It Measures

Every heap allocation (malloc/free) with full call stacks across 100 render
frames at 160×40 with 4 task cards. Activity entries are mutated between frames
to exercise the differential rendering path.

### Running

```bash
just profile-tui-heap
# Produces: dhat-heap.json in the current directory
```

### Interpreting Results

Open `dhat-heap.json` at <https://nnethercote.github.io/dh_view/dh_view.html>.

Key views:

- **Total (bytes)** — sort by this to find the largest allocators.
- **Total (blocks)** — sort to find the most frequent allocators.
- **Max simultaneous** — peak live heap at any point.
- **Call tree** — drill into specific hot paths to see which functions allocate.

The research document estimates 50–150 transient allocations per frame. DHAT
validates this and identifies the exact functions responsible.

## 3. Allocation Counter (`just profile-tui-alloc`)

### What It Measures

Per-frame allocation count and total bytes, using a lightweight
`#[global_allocator]` wrapper that only counts during the render call.

### Running

```bash
just profile-tui-alloc
```

### Output

```
Config       Frame Cards  Viewport     Allocs      Bytes       Note
---------------------------------------------------------------------------
empty            0     0  160x40          142     18432  cold start
empty            1     0  160x40           87     11264        diff
4 cards          0     4  160x40          312     45678  cold start
4 cards          1     4  160x40          198     28901        diff
...
```

### Interpreting Results

- **Cold start** (frame 0) is always more expensive — ViewCache is empty,
  theme/layout computed for the first time.
- **Diff frames** (frame 1+) show steady-state cost — this is what matters
  for the event loop.
- Compare across configurations to see how card count and viewport size
  affect allocations.
- After optimization, run again and compare numbers.

## 4. CPU Flamegraph (`just flamegraph-tui`)

### Prerequisites

Requires Linux with `perf` access:

```bash
# Check current setting
cat /proc/sys/kernel/perf_event_paranoid
# If > 1, lower it (requires sudo):
sudo sysctl kernel.perf_event_paranoid=1
```

The `cargo-flamegraph`, `perf`, and `samply` tools are provided by the Nix
devshell.

### Running

```bash
just flamegraph-tui
# Produces: target/flamegraph-tui.svg
```

Open the SVG in a browser — it's interactive (click to zoom into call stacks).

### Alternative: Samply

[Samply](https://github.com/mstange/samply) provides a richer profiling
experience with a web UI:

```bash
# Build with profiling symbols
cargo build --profile profiling -p ah-tui --bench render_benchmarks

# Profile with samply (opens browser)
samply record target/profiling/render_benchmarks --bench
```

### Interpreting Results

- Look for **wide bars** at the top of the flamegraph — these are the most
  expensive functions.
- The `render()` stack should dominate. Drill into it to find hot functions.
- Compare before/after optimization to confirm improvement.

## 5. Live `/proc` Sampling

### What It Measures

Samples a running TUI dashboard process via `/proc/<PID>/` to capture:

- RSS over time (memory growth during interaction bursts)
- CPU ticks per second (identifies CPU spikes)
- Thread CPU distribution (confirms main thread dominance)
- Context switches (voluntary vs involuntary)
- File descriptor count (detects leaks)

### Running

```bash
# Find the TUI dashboard PID
pgrep -f "ah-tui"

# Sample for 60 seconds at 1-second intervals
python3 crates/ah-tui/scripts/live_profile_proc.py <PID>

# Custom duration and interval
python3 crates/ah-tui/scripts/live_profile_proc.py <PID> --duration 120 --interval 0.5

# Specify output file
python3 crates/ah-tui/scripts/live_profile_proc.py <PID> --output my_profile.tsv
```

### Interaction Burst Test

While the sampling script runs:

1. Switch to the dashboard tmux window.
2. Rapidly scroll through task cards (10+ scroll events).
3. Type a task description (20+ keystrokes).
4. Open and close the model selector modal.
5. Return to idle.

Check the TSV output for:

- **RSS spike** during interaction (expected) and whether it returns to baseline
  (if not: memory leak).
- **CPU tick delta** spike during burst (expected).
- **FD count** stability (growth indicates pipe/socket leaks).

## 6. Strace Syscall Snapshot (Manual)

For quick syscall-level bottleneck identification on a running dashboard:

```bash
# 5-second syscall summary (non-destructive)
sudo strace -c -p <PID> -e trace=write,read,futex,clock_gettime -f 2>&1 &
sleep 5 && kill %1

# Terminal write rate (main thread only — TID = PID)
sudo strace -e write -p <PID> -c 2>&1 &
sleep 5 && kill %1
```

Look for:

- **write()** frequency → terminal output rate per second
- **futex()** calls → mutex contention (flagged in research doc for
  `process_pending_task_events`)
- **clock_gettime()** → timing overhead

## Mapping to Optimization Opportunities

The research document identified 10 optimization opportunities. Here's how
each profiling tool validates them:

| #   | Optimization                           | Validated by                                          |
| --- | -------------------------------------- | ----------------------------------------------------- |
| 1   | Event batching                         | `bench-tui` event_to_render, strace write() frequency |
| 2   | Async autocomplete                     | Live `/proc` CPU during autocomplete interaction      |
| 3   | Single-pass task events                | `profile-tui-heap` mutex lock stacks, strace futex()  |
| 4   | Footer caching                         | `bench-tui` full_render with/without footer changes   |
| 5   | Hero card format-once                  | `profile-tui-alloc` allocation delta analysis         |
| 6   | String allocation reduction            | `profile-tui-heap` + `profile-tui-alloc` totals       |
| 7   | Double geometry calculation            | `flamegraph-tui` layout function stack depth          |
| 8   | Dead `update_active_task_activities()` | Live `/proc` CPU on idle dashboard                    |
| 9   | Background loading per-tick            | `bench-tui` multi_frame_diff idle cost                |
