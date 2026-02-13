# Checkpoint Status (2026-02-14)

## Goal

- Improve TUI dashboard performance baselines (allocs/bytes per diff frame, render timing, event-to-render latency).
- Keep baselines reproducible and comparable; plan includes macro baseline harness and competitor comparisons (Codex CLI / Claude Code).

## Current Branch / Commit

- Branch: `tui-linux-dashboard-optimization`
- Latest perf commit: `3a63d3c2b` (`perf(tui): remove title-box and draft-control alloc churn`)

## Findings (Biggest Bottlenecks)

- Title-box and draft-card control rendering were still doing per-frame string construction
  (`"─".repeat(..)` and control segment `String`s), contributing to the steady-state alloc baseline.
- Remaining steady-state allocations (~30 allocs/frame at 160x40, 4 cards) are now likely dominated by
  `tui_textarea` (non-empty draft rendering) and other ratatui widget construction; use DHAT call stacks
  to attribute before further refactors.
- For full-suite stability, tmux-backed tests can fail intermittently when many test binaries share a
  single nextest tmux socket (handled earlier via per-process sockets).

## Changes Implemented

- Title boxes:
  - Replace `"─".repeat(..)` with direct buffer writes (`draw_repeat_at`) to avoid per-frame allocations.
- Draft-card control boxes:
  - Render segment contents into `ViewCache::scratch_line_mut()` and write directly into the buffer.
  - Keep widths/styles in fixed-size arrays to avoid per-frame Vec/String churn.
  - Introduce `DraftCardVisibility` to keep call sites clean.
- ViewCache plumbing:
  - Thread `&mut ViewCache` through dashboard/session viewer/agent-session rendering loops so more render
    paths can be allocation-free.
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

- `crates/ah-tui/src/view/title_box.rs`
- `crates/ah-tui/src/view/dashboard_view.rs`
- `crates/ah-tui/src/view/draft_card.rs`
- `crates/ah-tui/src/view/session_viewer.rs`
- `crates/ah-tui/src/view/agent_session_view.rs`
- `crates/ah-tui/src/viewer.rs`
- `crates/ah-tui/src/record.rs`

## Performance Results (Reprofile)

Source of truth: `docs/TUI-Profiling-Results.md` ("Reprofile (ViewCache Control Boxes + Title Box)").

- `just profile-tui-alloc` steady-state diff (160x40, 4 cards): **30 allocs / 4,903 bytes**
  - Previous baseline (in-place truncation): 43 allocs / 5,546 bytes
- `just profile-tui-alloc` steady-state diff (160x40, empty): **20 allocs / 1,543 bytes**
  - Previous baseline (in-place truncation): 33 allocs / 2,186 bytes
- `just profile-tui-alloc` steady-state diff (80x24, 4 cards): **30 allocs / 4,903 bytes**
  - Previous baseline (in-place truncation): 43 allocs / 5,546 bytes
- `just bench-tui -- multi_frame_diff` (160x40): ~138 µs median (previous ~147 µs)
- `just bench-tui -- event_to_render` char input: ~242 µs median (previous ~250 µs)
- `just profile-tui-heap` DHAT total: 3,280,781 bytes / 6,545 blocks
  - Previous baseline (in-place truncation): 3,341,379 bytes / 7,840 blocks

## Validation

- Commands run:
  - `just lint-rust`
  - `just test-rust -E "package\\(ah-tui\\)"`
  - `just test-rust`
  - `prek run`
  - `just profile-tui-alloc`
  - `just bench-tui -- multi_frame_diff`
  - `just bench-tui -- event_to_render`
  - `just profile-tui-heap`

## Next Steps

1. Attribute the remaining ~30 allocs/frame in steady-state diff frames:
   - Use `just profile-tui-heap` call stacks to identify the top allocating render paths.
2. Add macro baseline harness runs and fill the committed tables; then capture competitor numbers:
   Codex CLI / Claude Code (see `docs/dashboard-performance-codex-plan.md` and
   `docs/TUI-Competitor-Baselines.md`).
3. Investigate the `tui_textarea` render path when the draft is non-empty (still uses Paragraph/Text/Span).
4. Generate a targeted flamegraph for `event_to_render/char_input` and optimize remaining CPU hotspots.
