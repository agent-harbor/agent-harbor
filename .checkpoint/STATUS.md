# Checkpoint Status (2026-02-13)

## Goal

- Improve TUI dashboard performance baselines (allocs/bytes per diff frame, render timing, event-to-render latency).
- Keep baselines reproducible and comparable; plan includes later macro baseline harness and competitor comparisons (Codex CLI / Claude Code).

## Current Branch / Commit

- Branch: `tui-linux-dashboard-optimization`
- Latest perf commit: `f2444226c` (`perf(tui): avoid truncation allocs in task/arena render path`)

## Findings (Biggest Bottlenecks)

- After cutting draft-card control-label churn, the remaining steady-state alloc spike on narrow
  terminals (80x24) came from per-frame `truncate_to_width(..)` owned ellipsis strings in task-card
  and arena rendering.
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
- Cut draft-card control segment churn:
  - Store static control segment labels without per-frame String allocations.
  - Build repository/branch/model labels without `join` or `AgentChoice::display_name()` clones.
- Remove per-frame truncation allocations in task cards (and arena panes):
  - Truncate in the `ViewCache::scratch_line` buffer in-place (no `Cow::Owned` allocations).
  - Render arena header/metrics via direct buffer writes and avoid `AgentChoice::display_name()` clones.

Key files:

- `crates/ah-tui/src/view/dashboard_view.rs`
- `crates/ah-tui/src/settings.rs`
- `crates/ah-mux/src/tmux.rs`
- `crates/ah-tui/src/view/draft_card.rs`
- `crates/ah-tui/src/view_model/agents_selector_model.rs`

## Performance Results (Reprofile)

Source of truth: `docs/TUI-Profiling-Results.md` ("Reprofile (In-Place Truncation)").

- `just profile-tui-alloc` steady-state diff (160x40, 4 cards): **43 allocs / 5,546 bytes**
  - Previous baseline (draft control labels borrowed): 43 allocs / 5,546 bytes
- `just profile-tui-alloc` steady-state diff (160x40, empty): **33 allocs / 2,186 bytes**
  - Previous baseline (draft control labels borrowed): 33 allocs / 2,186 bytes
- `just profile-tui-alloc` steady-state diff (80x24, 4 cards): **43 allocs / 5,546 bytes**
  - Previous baseline (draft control labels borrowed): 55 allocs / 5,770 bytes
- `just bench-tui -- multi_frame_diff` (160x40): ~147 µs median (previous ~151 µs)
- `just bench-tui -- event_to_render` char input: ~250 µs median (previous ~250 µs)
- `just profile-tui-heap` DHAT total: 3,341,379 bytes / 7,840 blocks
  - Previous baseline (draft control labels borrowed): 3,339,699 bytes / 7,835 blocks

## Validation

- Commands run:
  - `just lint-rust`
  - `just test-rust`
  - `prek run`
  - `just profile-tui-alloc`
  - `just bench-tui -- multi_frame_diff`
  - `just bench-tui -- event_to_render`
  - `just profile-tui-heap`

## Next Steps

1. Add macro baseline harness runs and fill the committed tables; then capture competitor numbers:
   Codex CLI / Claude Code (see `docs/dashboard-performance-codex-plan.md` and
   `docs/TUI-Competitor-Baselines.md`).
2. Investigate the `tui_textarea` render path when the draft is non-empty (still uses Paragraph/Text/Span).
3. Generate a targeted flamegraph for `event_to_render/char_input` and optimize remaining CPU hotspots.
