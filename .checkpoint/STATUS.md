# Checkpoint Status (2026-02-15)

## Goal

- Improve TUI dashboard performance baselines (allocs/bytes per diff frame, render timing, event-to-render latency).
- Add macro baselines for later comparisons vs Codex CLI / Claude Code (tmux capture-pane + /proc sampler).

## Current Branch / Commit

- Branch (local): `tui-linux-dashboard-optimization`
- Branch HEAD: `62699bcd4` (based on `origin/tui-linux-dashboard@6c4a2d78c`)
- Remote rebased branch: `origin/tui-linux-dashboard-optimization-rebased`
  - Note: force-push is blocked, so `origin/tui-linux-dashboard-optimization` remains at the pre-rebase history.

## Findings (Biggest Bottlenecks)

- Steady-state dashboard diff frames are now **13 allocs / 727 bytes** across all card-count and viewport configs
  (0/1/4/8 cards, 4K, minimal).
- DHAT heap totals improved materially after draft-card render-path allocation removal:
  - Total: **1,758,798 bytes / 4,257 blocks**
  - Peak live: **1,206,889 bytes / 624 blocks**
  - End residual: **0 bytes / 0 blocks**
  - Versus prior baseline (2026-02-14): total bytes -36.78%, total blocks -2.85%, peak bytes -2.69%, peak blocks
    -11.11%.
- Microbenchmark responsiveness is now ~0.23-0.25 ms per key for `event_to_render`; next perf work should prioritize
  macro baselines (tmux keypress->visible, idle-resume DS-147) and then CPU flame graphs if macro latency is still
  high.
- Macro tmux baselines (160x40 pane, key `a`, 50 samples, idle=5min):
  - Repeat suite (n=4 runs; run-level p50 mean/median):
    - Keypress->visible p50:
      - Agent Harbor: mean 10.55ms, median 10.48ms (bimodal due to capture-pane overhead variation)
      - Codex CLI: mean 23.55ms, median 23.98ms
      - Claude Code: mean 23.89ms, median 23.22ms
    - Idle-resume first key:
      - Agent Harbor: mean 18.54ms, median 18.56ms
      - Codex CLI: mean 32.83ms, median 31.97ms
      - Claude Code: mean 22.74ms, median 21.58ms
  - Earlier single-run baseline captured a Claude Code idle-resume timeout at 30s; this did not reproduce in the
    4-run repeat suite, but should be treated as a potential reliability issue.

## Changes Implemented

- Profiling harness correctness:
  - Reuse `HitTestRegistry` across frames in `alloc_count` + `dhat_profile` so "steady-state diff" matches the real
    dashboard event loop.
- Dashboard rendering:
  - Avoid `Layout::split` Vec allocations in hot layout paths via manual `Rect` math.
  - Draw compact task-card titles directly into the top border (avoid `Block::title` allocations) while preserving
    card background styling.
- Draft card render-path optimization:
  - Replace heap-backed control-segment vectors with stack-backed segment lists.
  - Reuse draft-card segment-label scratch strings via `ViewCache` across frames.
  - Route dashboard draft rendering through cached draft-card scratch buffers.
- Profiling harness cleanup:
  - Use no-op workspace-terms enumerators in `alloc_count`, `dhat_profile`, and benches to remove unrelated
    background indexing allocations from heap profiles.
- Post-rebase fixups:
  - Fix arena-side recent-output rendering to use `ViewCache` scratch buffers (no missing `truncate_to_width` helper).
  - Update profiling bins/benches for `TaskExecutionViewModel::battle_complete`.
  - Isolate settings-save integration test to a temp Project scope (avoid writing to real user config under nextest).
- Prior work on this branch (see commit history + `docs/TUI-Profiling-Results.md`):
  - Extensive direct-buffer rendering of filter/footer/title/draft/task regions and ViewCache reuse to eliminate
    per-frame String/Vec churn.

Key files:

- `crates/ah-tui/src/view/dashboard_view.rs`
- `crates/ah-tui/src/bin/alloc_count.rs`
- `crates/ah-tui/src/bin/dhat_profile.rs`
- `docs/TUI-Profiling-Results.md`
- `docs/TUI-Competitor-Baselines.md`
- `docs/dashboard-performance-codex-plan.md`
- `.checkpoint/STATUS.md`
- `.checkpoint/MANIFEST.yml`

## Performance Results (Reprofile)

Source of truth: `docs/TUI-Profiling-Results.md` (latest "Reprofile" section).

- `just profile-tui-alloc` steady-state diff (160x40, 4 cards): **13 allocs / 727 bytes**
  - Note: includes a profiling-harness fix (hit-testing registry reuse across frames), so older `profile-tui-alloc`
    numbers from before that change are not directly comparable.
- `just profile-tui-heap` DHAT total: **1,758,798 bytes / 4,257 blocks**
  - Peak live: **1,206,889 bytes / 624 blocks**
  - End residual: **0 bytes / 0 blocks**
  - Stability: 5/5 runs identical (median equals single-run values).

## Macro Baselines (Record Idle CPU/RSS)

Using `/proc` sampling for 20s @ 1Hz in a tmux pane at 160x40:

- Agent Harbor (record viewer, release):
  - Before redraw gating (git:9d3c37142): RSS ~21.3 MB, CPU ~3.3% avg (5% max)
  - After redraw gating (git:0cb187db9): RSS ~29.1 MB, CPU ~0.3% avg (1% max)
- Codex CLI (idle UI): RSS ~21.7 MB, CPU ~0.0% avg
- Claude Code (idle UI): RSS ~262 MB mean (309.6 MB max), CPU ~1.1% avg (21% max)

Notes:

- Debug builds materially distort idle CPU. `target/debug/ah agent record ...` measured ~23.7% avg CPU idle.
- Record mode previously redrew on a 16ms tick and always rendered after select-loop wakeups
  (`crates/ah-tui/src/record.rs`), which explained the idle CPU floor. Redraw gating now skips tick-only renders.

## Macro Baselines (tmux keypress->visible + idle-resume)

Harness:

- `python3 crates/ah-tui/scripts/tmux_latency_harness.py --pane 160x40 --action-keys a --samples 50 --idle-minutes 5`

Artifacts (JSON + TSVs):

- Agent Harbor: `.checkpoint/logs/tmux-latency/2026-02-14-1771044944-2940480/agent-harbor-dashboard/`
  - Keypress->visible: p50 14.99ms, p95 19.05ms, p99 20.11ms
  - Idle-resume (5min): 16.25ms
- Codex CLI: `.checkpoint/logs/tmux-latency/2026-02-14-1771060234-2074386/codex-cli/`
  - Keypress->visible: p50 26.40ms, p95 30.96ms, p99 31.94ms
  - Idle-resume (5min): 29.37ms
- Claude Code: `.checkpoint/logs/tmux-latency/2026-02-14-1771060546-2196799/claude-code/`
  - Keypress->visible: p50 14.41ms, p95 18.62ms, p99 19.01ms
  - Idle-resume (5min): 30000ms (timed out at 30s cap)

Notes:

- The earlier "all presets" suite run was interrupted and left a leaked tmux server for Codex; killed manually.
- Claude Code did not exit cleanly on PTY close; harness now explicitly SIGTERM/SIGKILLs the tool PID after tmux teardown.

## Macro Baselines (Repeat Suite, n=4)

Suite root (ignored by git, but present in this workspace):

- `.checkpoint/logs/tmux-latency-repeats/2026-02-14-repeats-4x-5min-tmux-1771063462/`
- Log: `.checkpoint/logs/tmux-latency-repeats/2026-02-14-repeats-4x-5min-tmux-1771063462/suite.log`

This suite ran 4 repeats of:

- Agent Harbor dashboard
- Codex CLI
- Claude Code

each with:

- `--pane 160x40`
- `--action-keys a`
- `--samples 50`
- `--idle-minutes 5`

Run-level summary across the 4 repeats (metrics are computed over the _per-run_ p50/p95/p99, not pooled samples):

- Agent Harbor:
  - Keypress->visible p50 mean/median: 10.55ms / 10.48ms (values: 15.97, 16.82, 4.41, 4.99)
  - Idle-resume mean/median: 18.54ms / 18.56ms (values: 16.63, 18.86, 18.25, 20.42)
  - capture-pane p50 mean/median: 5.57ms / 5.73ms (values: 8.00, 8.64, 2.19, 3.46)
- Codex CLI:
  - Keypress->visible p50 mean/median: 23.55ms / 23.98ms (values: 17.24, 28.99, 26.58, 21.37)
  - Idle-resume mean/median: 32.83ms / 31.97ms (values: 32.97, 30.97, 24.68, 42.71)
  - capture-pane p50 mean/median: 5.62ms / 5.89ms (values: 8.43, 6.70, 2.26, 5.09)
- Claude Code:
  - Keypress->visible p50 mean/median: 23.89ms / 23.22ms (values: 26.04, 23.14, 23.30, 23.09)
  - Idle-resume mean/median: 22.74ms / 21.58ms (values: 15.64, 24.58, 32.17, 18.58)
  - capture-pane p50 mean/median: 2.22ms / 2.22ms (values: 2.21, 2.18, 2.24, 2.23)

Notes:

- `tmux capture-pane` overhead can dominate small latencies; capture-pane p50 varied from ~2ms to ~9ms between runs.
  This shows up as a bimodal distribution for Agent Harbor keypress p50 because the harness detects diffs via polling.
- Claude Code idle-resume was flaky once (30s cap hit in the earlier single-run baseline) but was fast in the 4-run suite.

## Macro Baselines (Recorder Stdout Stress, 10x1 GiB)

Benchmark harness:

- `just bench-record-stdout --runs 5 --iterations 10 --chunk-mb 1024 --timeout-s 1800`

Purpose:

- Establish an apples-to-apples stdout-path baseline for `ah agent record --headless` before copy/allocation
  optimizations in the PTY/event pipeline.
- Capture both peak RSS and last observed RSS (closest to a `ps -o rss` snapshot near process completion).

Latest baseline (2026-02-15, git:`62699bcd4`):

- Artifact root:
  - `.checkpoint/logs/record-stdout-bench/2026-02-15-2026-02-15-082637-1594498/`
- Workload:
  - 5 runs total
  - Per run command payload: 10 iterations of `dd if=/dev/zero bs=1M count=1024 status=none`
  - 1 run = 10 iterations x 1 GiB = 10 GiB total stdout
- Summary (n=5):
  - Elapsed mean/median: 12.15s / 12.05s
  - Throughput mean/median: 0.82 GiB/s / 0.83 GiB/s
  - Peak RSS mean/median: 18.8 MB / 18.6 MB
  - Last RSS mean/median: 18.8 MB / 18.6 MB

## Validation

- Commands run (post-merge baseline refresh + stdout benchmark baseline):
  - `just lint-rust`
  - `just test-rust`
  - `just bench-record-stdout --runs 5 --iterations 10 --chunk-mb 1024 --timeout-s 1800`
  - `just profile-tui-alloc`
  - `just bench-tui -- multi_frame_diff`
  - `just bench-tui -- event_to_render`
  - `just profile-tui-heap`
  - `prek run`

## Next Steps

1. Optimize worst macro metric for Agent Harbor:
   - Reduce unnecessary wakeups/ticks and terminal write volume.
   - Add focused syscall/IO profiling (e.g. `strace -c` write/futex) if needed to explain keypress->visible tail.
2. Extend macro profiling scenarios:
   - Add a "no-op key" scenario to detect background autonomous redraw.
   - Add a "scroll" or "focus toggle" scenario (still local, no network IO).
3. If micro improvements are still needed:
   - Use DHAT call stacks + targeted flame graphs to see if `ratatui::Buffer::diff` or text sanitization dominates.
4. Add lightweight perf guardrails (non-flaky) once macro baselines stabilize:
   - Fail only on significant regressions in allocs/bytes per diff frame and event-to-render medians.
