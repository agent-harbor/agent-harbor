# Checkpoint Status (2026-02-13)

## Goal

- Improve TUI dashboard performance baselines (allocs/bytes per diff frame, render timing, event-to-render latency).
- Keep baselines reproducible and comparable; plan includes later macro baseline harness and competitor comparisons (Codex CLI / Claude Code).

## Current Branch / Commit

- Branch: `tui-linux-dashboard-optimization`
- Latest perf commit: `973b2258d` (`perf(tui): cut dashboard render allocations with direct buffer writes`)

## Findings (Biggest Bottlenecks)

- Task cards were allocating heavily per frame due to:
  - per-line `format!`/`String` churn (title/status/metrics/activity lines)
  - Ratatui `Paragraph` conversions that allocate `Text`/`Line`/`Span` structures
- Wide-grapheme rendering is easy to get wrong (emoji/CJK). Using Ratatui's `Buffer` string writer
  correctly handles wide graphemes and continuation cells.

## Changes Implemented

- Replace task-card one-line text rendering with direct Ratatui `Buffer` writes, using a reusable
  `ViewCache` scratch buffer to assemble strings without per-frame heap churn.
- Add `format_elapsed_into` / `format_tokens_into` helpers so elapsed/token formatting can reuse
  existing `String` capacity instead of allocating intermediates.
- Add a regression test that renders logs view (emoji prefixes) and asserts wide-char continuation
  cell consistency.

Key files:

- `crates/ah-tui/src/view/dashboard_view.rs`
- `crates/ah-tui/src/view/mod.rs`
- `crates/ah-tui/src/view_model/task_execution.rs`
- `crates/ah-tui/tests/dashboard_grid_render.rs`

## Performance Results (Reprofile)

Source of truth: `docs/TUI-Profiling-Results.md` ("Reprofile (Direct-Draw Task Cards)").

- `just profile-tui-alloc` steady-state diff (160x40, 4 cards): **210 allocs / 62,249 bytes**
  - Previous baseline (post-rebase): 397 allocs / 96,253 bytes
- `just bench-tui -- multi_frame_diff` (160x40): ~160 µs median (previous ~166 µs)
- `just bench-tui -- event_to_render` char input: ~263 µs median (previous ~272 µs)
- `just profile-tui-heap` DHAT total: 9,016,761 bytes / 24,559 blocks
  - Previous baseline (post-rebase): 12,421,018 bytes / 43,263 blocks

## Validation

- `just lint-rust`: pass
- Targeted tests:
  - `just test-rust-single -p ah-tui -E "test(/dashboard_grid/)"`
  - `just test-rust-single -p ah-tui -E "test(/dashboard_logs_view_preserves_wide_char_continuations/)"`

## Next Steps

1. Run the full suite: `just test-rust`, then `prek run`.
2. Continue reducing the base "empty" diff allocations (currently ~200 allocs/frame): likely draft
   card + filter bar + header/footer (use DHAT call tree to pick targets).
3. Implement the macro baseline harness for tmux/terminal latency + process metrics to compare vs
   Codex CLI / Claude Code (see `docs/dashboard-performance-codex-plan.md` and
   `docs/TUI-Competitor-Baselines.md`).
