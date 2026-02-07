# Checkpoint Status (2026-02-07)

## Goal

- Stabilize Codex task card lifecycle in dashboard so cards reliably switch:
  - `Running -> Idle` after answer
  - `Idle -> Running` on reprompt
  - `Running -> Idle` again after follow-up answer
- Capture regressions with event-processing and visual tests.

## Completed in this checkpoint

- Extended PTY live-status extraction in local task manager:
  - Emits partial status lines without requiring newline.
  - Deduplicates repeated partial lines and resets dedup after newline flush.
  - File: `crates/ah-core/src/local_task_manager.rs`

- Expanded task lifecycle heuristics in task execution view model:
  - Running-marker handling for log-driven resume from idle.
  - Raw ACP turn-active detection (`session/update` running-like updates).
  - Same-signature reprompt support: merged `Working(...)/shortcuts` lines now resume after an idle prompt line.
  - Guard retained: stale merged running line immediately after assistant answer stays idle.
  - File: `crates/ah-tui/src/view_model/task_execution.rs`

- Added broad regression tests for lifecycle heuristics:
  - Event tests cover idle completion, stale markers, spinner/warning running markers, and same-signature reprompt resume.
  - File: `crates/ah-tui/tests/event_processing_tests.rs`

- Added/expanded dashboard visual regressions:
  - Verifies action label transitions (`Interrupt` vs `Kill`) across idle/running states under Codex-style logs.
  - File: `crates/ah-tui/tests/dashboard_grid_render.rs`

- Added async visual event-stream regression for full reprompt cycle:
  - Test: `codex_reprompt_cycle_event_stream_renders_kill_interrupt_kill_visual`
  - Covers idle -> running -> idle cycle with Codex merged line behavior.
  - File: `crates/ah-tui/tests/task_launch_defaults_tests.rs`

## Validation run

- `nix develop -c bash -lc 'cargo fmt --all && cargo test -p ah-tui --test event_processing_tests && cargo test -p ah-tui --test task_launch_defaults_tests codex_reprompt_cycle_event_stream_renders_kill_interrupt_kill_visual'`
  - Result: pass
  - Highlights:
    - `event_processing_tests`: 51 passed, 0 failed
    - targeted visual cycle test: 1 passed, 0 failed

- `nix develop -c cargo build -p ah-cli --bin ah`
  - Result: pass

## Known caveats

- Live dashboard/tmux behavior should be re-verified after restart; this checkpoint validates the core lifecycle logic and visual paths in tests.

## Next steps

1. Run a live dashboard cycle (`hi` -> idle -> reprompt -> running -> idle) and confirm it matches test behavior.
2. If lag still appears live, instrument event timestamps at ingestion/render boundary to isolate delivery vs heuristic timing.
