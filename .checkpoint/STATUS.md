# Checkpoint Status (2026-02-13)

## Goal

- Improve TUI dashboard performance baselines (allocs/bytes per diff frame, render timing, event-to-render latency).
- Keep baselines reproducible and comparable; plan includes later macro baseline harness and competitor comparisons (Codex CLI / Claude Code).

## Current Branch / Commit

- Branch: `tui-linux-dashboard-optimization`
- Latest perf commit: `0386a1bd0` (`perf(tui): render empty draft placeholder without tui-textarea allocs`)

## Findings (Biggest Bottlenecks)

- After the task-card + draft-card + filter/footer direct-draw work, the largest remaining steady-state
  allocator for the _empty draft_ state was `tui_textarea` placeholder rendering (Paragraph/Text/Span
  construction) even when no user text is present.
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
- Avoid `tui_textarea` render allocations for the empty draft placeholder state:
  - If the textarea is empty and only the placeholder is visible, write the leading cursor-space and
    placeholder text directly into the ratatui buffer (single-line fast path).

Key files:

- `crates/ah-tui/src/view/dashboard_view.rs`
- `crates/ah-tui/src/settings.rs`
- `crates/ah-mux/src/tmux.rs`
- `crates/ah-tui/src/view/draft_card.rs`
- `crates/ah-tui/src/view_model/agents_selector_model.rs`

## Performance Results (Reprofile)

Source of truth: `docs/TUI-Profiling-Results.md` ("Reprofile (Empty Draft Placeholder Fast Path)").

- `just profile-tui-alloc` steady-state diff (160x40, 4 cards): **55 allocs / 5,700 bytes**
  - Previous baseline (filter/footer direct draw): 62 allocs / 9,796 bytes
- `just profile-tui-alloc` steady-state diff (160x40, empty): **45 allocs / 2,340 bytes**
  - Previous baseline (filter/footer direct draw): 52 allocs / 6,436 bytes
- `just bench-tui -- multi_frame_diff` (160x40): ~148 µs median (previous ~151 µs)
- `just bench-tui -- event_to_render` char input: ~247 µs median (previous ~253 µs)
- `just profile-tui-heap` DHAT total: 3,357,827 bytes / 9,043 blocks
  - Previous baseline (filter/footer direct draw): 3,768,875 bytes / 9,746 blocks

## Validation

- Commands run:
  - `just lint-rust`
  - `just test-rust-single -p ah-tui -E '\"test(/dashboard_grid/)\"'`
  - `just profile-tui-alloc`
  - `just bench-tui -- multi_frame_diff`
  - `just bench-tui -- event_to_render`
  - `just profile-tui-heap`
  - `just test-rust`
  - `prek run`

## Next Steps

1. Continue reducing diff-frame allocations for 4 cards at 160x40 (currently ~55 allocs/frame) toward
   the plan target (<= 50, stretch <= 45). Likely next candidates:
   - `tui_textarea` render path when the draft is non-empty (still uses Paragraph/Text/Span).
   - Remaining `Paragraph` render paths that are single-line and can be direct-drawn.
2. Fill in committed macro baseline tables and capture competitor numbers using the same harness:
   Codex CLI / Claude Code (see `docs/dashboard-performance-codex-plan.md` and
   `docs/TUI-Competitor-Baselines.md`).
