# Checkpoint Status (2026-02-13)

## Goal

- Improve TUI dashboard performance baselines (allocs/bytes per diff frame, render timing, event-to-render latency).
- Keep baselines reproducible and comparable; plan includes later macro baseline harness and competitor comparisons (Codex CLI / Claude Code).

## Current Branch / Commit

- Branch: `tui-linux-dashboard-optimization`
- Latest perf commit: `bf9ec8d98` (`perf(tui): direct-draw filter bar/footer and avoid key-display allocs`)

## Findings (Biggest Bottlenecks)

- After the task-card + draft-card direct-draw work, the remaining large per-frame allocators were:
  - Filter bar rendering (`Paragraph`/`Text`/`Span` construction + border strings).
  - Footer shortcut rendering (`Vec<Span>` construction + key formatting via `Vec/join/to_string`).
- For full-suite stability, tmux-backed tests can fail intermittently when many test binaries
  share a single nextest tmux socket (server-start races).

## Changes Implemented

- Render the dashboard filter bar + footer directly into the Ratatui buffer:
  - Remove per-frame `Paragraph`/`Text`/`Line`/`Span` construction in these single-line regions.
  - Use `Buffer::set_stringn` for text writes to preserve wide-grapheme continuation correctness.
- Make key-display formatting allocation-free:
  - `KeyMatcher` / `KeyBinding` `Display` impls write directly to the formatter (no `Vec/join`).
  - Footer rendering uses `ViewCache::scratch_line` to format the first binding per shortcut.
- Fix nextest tmux flake:
  - Use a per-process `ah-test-guard-<pid>` socket when `TMUX_TEST_SOCKET` is unset under nextest.

Key files:

- `crates/ah-tui/src/view/dashboard_view.rs`
- `crates/ah-tui/src/settings.rs`
- `crates/ah-mux/src/tmux.rs`
- `crates/ah-tui/src/view/draft_card.rs`
- `crates/ah-tui/src/view_model/agents_selector_model.rs`

## Performance Results (Reprofile)

Source of truth: `docs/TUI-Profiling-Results.md` ("Reprofile (Direct-Draw Filter Bar + Footer)").

- `just profile-tui-alloc` steady-state diff (160x40, 4 cards): **62 allocs / 9,796 bytes**
  - Previous baseline (draft-card direct draw): 134 allocs / 38,249 bytes
- `just profile-tui-alloc` steady-state diff (160x40, empty): **52 allocs / 6,436 bytes**
  - Previous baseline (draft-card direct draw): 124 allocs / 34,889 bytes
- `just bench-tui -- multi_frame_diff` (160x40): ~151 µs median (previous ~155 µs)
- `just bench-tui -- event_to_render` char input: ~253 µs median (previous ~255 µs)
- `just profile-tui-heap` DHAT total: 3,768,875 bytes / 9,746 blocks
  - Previous baseline (draft-card direct draw): 6,613,617 bytes / 16,950 blocks

## Validation

- Commands run:
  - `just lint-rust`
  - `just test-rust-single -p ah-tui -E '\"test(/dashboard_grid/)\"'`
  - `just test-rust-single -p ah-tui -E '\"test(/dashboard_logs_view_preserves_wide_char_continuations/)\"'`
  - `just test-rust`
  - `prek run`

## Next Steps

1. Continue reducing the base "empty" diff allocations (currently ~52 allocs/frame): likely `tui_textarea`
   and any remaining `Paragraph` render paths (use DHAT call tree to pick targets).
2. Update plan targets to reflect the new alloc baseline (previous targets assumed ~134 allocs/frame).
3. Implement the macro baseline harness for tmux/terminal latency + process metrics to compare vs
   Codex CLI / Claude Code (see `docs/dashboard-performance-codex-plan.md` and
   `docs/TUI-Competitor-Baselines.md`).
