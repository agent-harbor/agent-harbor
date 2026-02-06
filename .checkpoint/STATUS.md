# Checkpoint Status (2026-02-06)

## Goal

- Finish dashboard lifecycle hardening for stop/clear behavior, enforce regression-test policy, and improve tmux task-window scrolling reliability.

## Completed in this checkpoint

- `Stop` semantics changed to interrupt-only (Ctrl+C) without kill escalation:
  - `crates/ah-core/src/local_task_manager.rs`
  - `crates/ah-tui/src/view_model/agents_selector_model.rs`
- `Clear` semantics changed to force-terminate task sessions:
  - Added `TaskManager::clear_task()` default API:
    - `crates/ah-core/src/task_manager.rs`
  - Local implementation sends SIGTERM then SIGKILL escalation:
    - `crates/ah-core/src/local_task_manager.rs`
  - Dashboard delete/clear action now calls clear flow before card removal:
    - `crates/ah-tui/src/view_model/agents_selector_model.rs`
  - Arena keep now clears the losing session (not interrupt-only):
    - `crates/ah-tui/src/view_model/agents_selector_model.rs`
- tmux mouse/scroll setup fixed to target session scope (not window scope):
  - `crates/ah-core/src/local_task_manager.rs`
- Team workflow rule added:
  - Every bug/regression/issue fix must ship with at least one automated regression test.
  - `AGENTS.md`
- Status/spec updated for these behaviors:
  - `specs/Public/TUI-Dashboard-UX.status.org`
  - `specs/Public/TUI-Dashboard-MVP.md`

## Tests added/updated

- `crates/ah-core/src/local_task_manager.rs`
  - `stop_task_sends_interrupt_only`
  - `clear_task_sends_terminate_then_kill`
  - `tmux_mouse_enable_targets_session_instead_of_window`
- `crates/ah-tui/tests/stop_task_tests.rs`
  - `clear_button_targets_session_ids_from_mapping`
  - Updated stop/clear/arena-keep tests to assert split semantics.

## Validation run

- Passed targeted:
  - `just test-rust-single stop_button_invokes_task_manager_stop`
  - `just test-rust-single stop_button_targets_session_ids_from_mapping`
  - `just test-rust-single clear_button_targets_session_ids_from_mapping`
  - `just test-rust-single arena_keep_stops_losing_session_only`
  - `just test-rust-single delete_button_removes_completed_task`
  - `just test-rust-single delete_button_removes_terminal_task_states`
  - `just test-rust-single stop_task_sends_interrupt_only`
  - `just test-rust-single clear_task_sends_terminate_then_kill`
  - `just test-rust-single tmux_mouse_enable_targets_session_instead_of_window`

## Remaining manual checks

- Validate real tmux wheel scrolling behavior in launched agent windows on target terminal emulator(s).
- Validate live Codex/Claude behavior:
  - Stop interrupts answer only.
  - Clear terminates session/window.
- Validate Claude OAuth-expired login refresh flow (`/login`) in end-to-end runs.
