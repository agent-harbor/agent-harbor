# Checkpoint Status (2026-02-14)

## Goal

- Improve TUI dashboard performance baselines (allocs/bytes per diff frame, render timing, event-to-render latency).
- Add macro baselines for later comparisons vs Codex CLI / Claude Code (tmux capture-pane + /proc sampler).

## Current Branch / Commit

- Branch (local): `tui-linux-dashboard-optimization`
- Branch HEAD (reprofile baseline): `ad7b271b8` (based on `origin/tui-linux-dashboard@6c4a2d78c`)
- Remote rebased branch: `origin/tui-linux-dashboard-optimization-rebased`
  - Note: force-push is blocked, so `origin/tui-linux-dashboard-optimization` remains at the pre-rebase history.

## Findings (Biggest Bottlenecks)

- Steady-state dashboard diff frames are now **13 allocs / 727 bytes** across all card-count and viewport configs
  (0/1/4/8 cards, 4K, minimal).
- Remaining steady-state allocations are no longer per-card; they are likely dominated by ratatui diff/terminal
  plumbing. Use DHAT call stacks for attribution if we want to push toward 0 allocs/frame.
- Microbenchmark responsiveness is now ~0.23-0.25 ms per key for `event_to_render`; next perf work should prioritize
  macro baselines (tmux keypress->visible, idle-resume DS-147) and then CPU flame graphs if macro latency is still
  high.

## Changes Implemented

- Profiling harness correctness:
  - Reuse `HitTestRegistry` across frames in `alloc_count` + `dhat_profile` so "steady-state diff" matches the real
    dashboard event loop.
- Dashboard rendering:
  - Avoid `Layout::split` Vec allocations in hot layout paths via manual `Rect` math.
  - Draw compact task-card titles directly into the top border (avoid `Block::title` allocations) while preserving
    card background styling.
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
- `just bench-tui -- multi_frame_diff` (160x40): ~149 µs median
- `just bench-tui -- event_to_render` (160x40, 4 cards):
  - Character input: ~251 µs median
  - Tab focus cycling: ~230 µs median
  - Scroll with 8 cards: ~246 µs median
- `just profile-tui-heap` DHAT total: 2,782,056 bytes / 4,382 blocks
  - Peak live: 1,240,298 bytes / 702 blocks
  - End residual: 23,040 bytes / 65 blocks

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

## Validation

- Commands run (post-merge baseline refresh):
  - `just lint-rust`
  - `just test-rust -E "package\\(ah-tui\\)"`
  - `just profile-tui-alloc`
  - `just bench-tui -- multi_frame_diff`
  - `just bench-tui -- event_to_render`
  - `just profile-tui-heap`
  - `prek run`

## Next Steps

1. Fill macro baseline tables and capture competitor numbers:
   - Implement tmux keypress->visible latency harness (p50/p95/p99) + idle-resume scenario (DS-147).
   - Run the same harness for Codex CLI + Claude Code; store deltas vs Agent Harbor.
   - Process metrics table now has initial idle CPU/RSS numbers; keypress->visible + idle-resume still pending.
2. Extend macro profiling to interaction cases:
   - Measure keypress->visible latency in tmux (p50/p95/p99) for Agent Harbor, Codex CLI, and Claude Code.
   - Measure idle-resume latency (DS-147 class) using the same harness and store deltas.
3. If we still need micro improvements:
   - Use DHAT call stacks + targeted flame graphs to see if `ratatui::Buffer::diff` or text sanitization dominates.
4. Add lightweight perf guardrails (non-flaky) once macro baselines exist:
   - Fail only on significant regressions in allocs/bytes per diff frame and event-to-render medians.
