# Dashboard Performance Codex Plan

## Scope

Improve dashboard performance across:

- CPU usage under interaction and idle load
- RAM pressure (steady-state and burst)
- Render throughput (frame cost and allocations)
- Responsiveness (input-to-render latency, especially after idle)

This plan assumes current baseline and tooling in:

- `docs/TUI-Profiling-Guide.md`
- `docs/TUI-Profiling-Results.md`
- `docs/TUI-Competitor-Baselines.md`
- `docs/TUI-Rendering-Optimization-Research.md`

## Targets

- Keep steady-state diff-frame render time under 0.25 ms at `160x40` with 4 cards (stretch: under 0.20 ms).
- Keep steady-state diff-frame allocations for 4 cards at `160x40` to <= 15 allocs/frame and <= 1.0 KB/frame (stretch: <= 10 allocs/frame).
  - Baseline source of truth: latest "Reprofile" section in `docs/TUI-Profiling-Results.md`.
- Keep `bench-tui -- event_to_render` median under 0.30 ms for "Character input" at `160x40` with 4 cards.
- Eliminate known synchronous UI-thread stalls in autocomplete path.
- Resolve or narrow `DS-147` (post-idle 10-20s input delay) to reproducible root cause and fix.
- Establish end-to-end (tmux + terminal) responsiveness baselines and keep them regression-tested.

## Baseline Metrics (What We Track)

Agent Harbor has good microbenchmark + allocation instrumentation, but user-perceived performance
also depends on tmux/terminal IO and long-idle behavior. Use both:

- Render microbenchmark suite: `just bench-tui` (especially `event_to_render`, `multi_frame_diff`)
- Render allocations: `just profile-tui-alloc` (steady-state diff frames are the main KPI)
- Heap attribution: `just profile-tui-heap` (call-tree root cause, not a KPI)
- End-to-end macro baselines (to add):
  - Keypress -> visible update latency (p50/p95/p99) in a real tmux pane
  - CPU%, RSS, context switches, FD count over time (idle + interaction)
  - Idle-resume latency (DS-147): time to first key processed/rendered after 5-10 min idle
  - Startup -> first visible frame (cold start) in a real tmux pane (optional, but comparable)

Notes:

- For `profile-tui-alloc`, treat **steady-state diff frames** (frame 1+) as the KPI; cold-start numbers
  (frame 0) are useful for debugging but not stable enough for goals/comparisons.
- When the profiling harness changes (e.g. how hit-testing registries or caches are reused across frames),
  record it explicitly in `docs/TUI-Profiling-Results.md` so older numbers are not compared incorrectly.

Baseline sources of truth:

- Committed baselines live in `docs/TUI-Profiling-Results.md` (numbers + methodology pointer).
- Competitor and end-to-end (tmux/terminal) baselines live in `docs/TUI-Competitor-Baselines.md`.
- For future changes, treat the latest "Reprofile" section as the baseline to beat.

Cross-tool comparisons (Codex CLI / Claude Code) should be done using the _macro_ baselines,
not Criterion numbers, since their architectures and rendering paths differ.

For competitor comparisons:

- Measure the same macro baselines (keypress->visible latency, idle-resume, CPU/RSS/ctx switches/FDs)
  in the same tmux pane size and on the same host.
- Store competitor results as deltas vs the Agent Harbor macro baseline (not vs `bench-tui`).
- Use `python3 crates/ah-tui/scripts/live_profile_proc.py <PID>` for `/proc` sampling (RSS, CPU ticks,
  context switches, FDs) for both Agent Harbor and competitor processes.
- Use a tmux-driven latency harness (see `docs/TUI-Competitor-Baselines.md`) for keypress->visible and
  idle-resume latency; do not rely on Criterion for cross-tool comparisons.

## Phase 0: Baseline Lock + Repro Harness

1. Capture fresh baseline artifacts on rebased branch:

- `just bench-tui`
- `just profile-tui-alloc`
- `just profile-tui-heap`
- Flamegraph (when perf permissions allow):
  - Prefer a _targeted_ flamegraph of a single benchmark case (run-to-completion) over
    `just flamegraph-tui`, which can generate a very large `perf.data` if killed mid-run.

2. Store run metadata (git commit, terminal size, CPU model, timestamp).
3. Add a small reproducible script for `DS-147` so idle-latency checks are repeatable.
4. Add an end-to-end baseline harness for tmux/terminal latency:
   - Record keypress -> visible update latency distribution (p50/p95/p99)
   - Record idle-resume latency after 5-10 min idle
   - Record process metrics (CPU/RSS/ctx switches/FDs) during the run
   - Optionally record syscall-level terminal IO rates using `strace -c` (write/read/futex)
5. Capture competitor baselines using the same harness + same pane size/workload:
   - Codex CLI
   - Claude Code

Deliverables:

- Baseline numbers committed to `docs/TUI-Profiling-Results.md`.
- Repro steps for `DS-147` documented with exact timings and environment.
- A short "Competitor Baselines" section documenting measurement setup + results deltas in
  `docs/TUI-Competitor-Baselines.md`.

## Phase 1: Remove UI-Thread Blocking Hotspots (Responsiveness First)

1. Make absolute-path completion async:

- Move `read_dir` work off the UI thread in `crates/ah-tui/src/view_model/autocomplete.rs`.

2. Make fuzzy scoring async:

- Replace synchronous `search()` scoring path with background worker flow.

3. Make shell contextual completions async:

- Run `collect_shell_contextual_completions` off-thread and surface a loading state.

Verification:

- `just bench-tui -- event_to_render`
- Live checks for typing latency during autocomplete in large directories.
- Confirm no regressions in autocomplete tests and behavior.

## Phase 2: Cut Per-Frame Allocations in Rendering Path

1. Cache rendered task-card text structures (`Text`/`Line`/`Span`) and rebuild only on mutations.
2. Prefer direct buffer writes for simple single-line regions (avoids `Text`/`Line` allocations).
3. Cache draft-card render fragments and invalidate only on draft state changes.
4. Audit repeated short-lived string creation in card/filter/footer rendering and replace with cached or borrowed forms where safe.

Verification:

- `just profile-tui-alloc` should show measurable drop in 4-card and 8-card diff frames.
- `just profile-tui-heap` should show lower totals in `render_tasks_grid` and `render_draft_card_with_visibility`.

## Phase 3: Investigate Idle-Resume Latency (`DS-147`)

1. Instrument resume path:

- Event backlog depth
- Tick cadence recovery time
- Time to first processed key after idle

2. Validate tmux/session interaction:

- Compare dashboard behavior with/without focus changes and mouse handoff states.

3. Fix identified bottleneck, then run long-idle scenario repeatedly.

Verification:

- Add/upgrade regression scenario tied to `DS-147` in `specs/Public/TUI-Dashboard-Test-Scenarios.md`.
- Run targeted and full rust tests.

## Phase 4: Guardrails and CI-Facing Performance Checks

1. Define perf budgets for key benchmark groups:

- `event_to_render`
- `multi_frame_diff`
- allocation counter thresholds

2. Add lightweight check script that fails only on significant regressions (not noise).
3. Document accepted variance and hardware notes.

Verification:

- Budgets tested locally and tuned to avoid flaky failures.
- `just test-rust`, `just lint-rust`, `prek run` all pass after integration.

## Execution Order

1. Phase 0
2. Phase 1
3. Phase 2
4. Phase 3
5. Phase 4

Rationale:

- Responsiveness issues from synchronous work can dominate perceived slowness even when render cost is low.
- Allocation reductions then improve CPU/RAM and reduce tail latency.
- Idle-latency work follows with better instrumentation in place.

## Definition of Done

- Documented before/after metrics for CPU, RAM/allocs, render speed, and responsiveness.
- `DS-147` has either a fix with regression coverage or a tightly scoped root-cause report with next actionable step.
- No functional regressions in dashboard behavior and QA scenarios.
