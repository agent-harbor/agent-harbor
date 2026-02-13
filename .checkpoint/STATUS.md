# Checkpoint Status (2026-02-13)

## Goal

- Improve TUI dashboard performance baselines (allocs/bytes per diff frame, render timing, event-to-render latency).
- Keep baselines reproducible and comparable; plan includes later macro baseline harness and competitor comparisons (Codex CLI / Claude Code).

## Current Branch / Commit

- Branch: `tui-linux-dashboard-optimization`
- Latest perf commit: `9a31464de` (`perf(tui): remove draft-card Paragraph allocations via direct Buffer writes`)

## Findings (Biggest Bottlenecks)

- After the task-card direct-draw work, the next dominant per-frame allocator was the draft card:
  - `build_control_box` built `String` borders via `.repeat(...)` and allocated padded button labels via `format!(...)`.
  - The bottom control-box stack used `Paragraph::new(Text::from(Vec<Line/Span>))` every frame.
  - Wide-grapheme rendering (emoji) is error-prone; using Ratatui `Buffer::set_stringn` correctly resets continuation cells.

## Changes Implemented

- Rewrite draft-card control-box rendering to draw directly into the Ratatui buffer:
  - Remove per-frame `Paragraph`/`Text`/`Line`/`Span` construction for the button stack.
  - Remove per-frame `" ".repeat(...)` / `"─".repeat(...)` churn in the draft-card border regions.
  - Use `Buffer::set_stringn` for text writes to preserve wide-grapheme continuation correctness.

Key files:

- `crates/ah-tui/src/view/draft_card.rs`
- (previous) `crates/ah-tui/src/view/dashboard_view.rs`
- (previous) `crates/ah-tui/src/view_model/task_execution.rs`
- (previous) `crates/ah-tui/tests/dashboard_grid_render.rs`

## Performance Results (Reprofile)

Source of truth: `docs/TUI-Profiling-Results.md` ("Reprofile (Direct-Draw Draft Card Controls)").

- `just profile-tui-alloc` steady-state diff (160x40, 4 cards): **134 allocs / 38,249 bytes**
  - Previous baseline (direct-draw task cards): 210 allocs / 62,249 bytes
- `just profile-tui-alloc` steady-state diff (160x40, empty): **124 allocs / 34,889 bytes**
  - Previous baseline (direct-draw task cards): 200 allocs / 58,889 bytes
- `just bench-tui -- multi_frame_diff` (160x40): ~155 µs median (previous ~160 µs)
- `just bench-tui -- event_to_render` char input: ~255 µs median (previous ~263 µs)
- `just profile-tui-heap` DHAT total: 6,613,617 bytes / 16,950 blocks
  - Previous baseline (direct-draw task cards): 9,016,761 bytes / 24,559 blocks

## Validation

- Targeted tests:
  - `just test-rust-single -p ah-tui -E '\"test(/dashboard_grid/)\"'`
  - `just test-rust-single -p ah-tui -E '\"test(/dashboard_logs_view_preserves_wide_char_continuations/)\"'`

## Next Steps

1. Run the full suite: `just test-rust`, then `prek run`.
2. Continue reducing the base "empty" diff allocations (currently ~124 allocs/frame): likely filter
   bar + footer + `tui_textarea` render path (use DHAT call tree to pick targets).
3. Implement the macro baseline harness for tmux/terminal latency + process metrics to compare vs
   Codex CLI / Claude Code (see `docs/dashboard-performance-codex-plan.md` and
   `docs/TUI-Competitor-Baselines.md`).
