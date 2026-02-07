# Checkpoint Status (2026-02-07)

## Goal

- Complete dashboard reliability fixes for task lifecycle and interaction regressions, especially: auto-transition to completed when an agent has answered, stable mouse/hit-zone behavior after entering/leaving agent windows, temporary disabling of branch/options modals, and removal of black rendering artifacts.

## Completed in this checkpoint

- Completion-state detection expanded across ACP event paths so dashboard cards transition from `Stop` to `Clear` when the agent has actually answered:
  - Raw ACP `sessionUpdate` signals (`session_complete`, terminal `session_ended`) now map to terminal task status.
  - Prompt-answer responses without explicit `stopReason` are treated as completed when they contain assistant output.
  - Files:
    - `crates/ah-cli/src/agent/start.rs`
    - `crates/ah-tui/src/acp_client.rs`
    - `crates/ah-tui/src/view_model/task_execution.rs`
    - `crates/ah-tui/tests/event_processing_tests.rs`
    - `crates/ah-tui/tests/task_launch_defaults_tests.rs`

- Dashboard interaction reliability hardened for mouse-driven flows:
  - Double-click/create-task modal conflicts reduced by tightening mouse action gating and hit-zone context.
  - Branch/options modal activations are temporarily disabled in dashboard flows where they steal focus from active cards.
  - Stop/Clear button hit-zones remain actionable after entering an agent and returning to the dashboard.
  - Files:
    - `crates/ah-tui/src/dashboard_loop.rs`
    - `crates/ah-tui/src/view/dashboard_view.rs`
    - `crates/ah-tui/src/view_model/agents_selector_model.rs`
    - `crates/ah-tui/tests/dashboard_hit_zones_tests.rs`
    - `crates/ah-tui/tests/dashboard_mouse_context_tests.rs`
    - `crates/ah-tui/tests/settings_dialog_integration_tests.rs`

- Card-title generation improved so titles are summarized one-liners rather than blindly using first sentence fragments:
  - `crates/ah-tui/src/view_model/task_title.rs`

- Background rendering regressions addressed and snapshot coverage extended to catch black-area artifacts in task windows/cards:
  - `crates/ah-tui/tests/agent_session_view_render.rs`
  - `crates/ah-tui/tests/dashboard_grid_render.rs`
  - `crates/ah-tui/tests/task_launch_defaults_tests.rs`
  - Snapshots under:
    - `crates/ah-tui/tests/dashboard_grid_render/`
    - `crates/ah-tui/tests/task_launch_defaults_tests/`

- ACP translation/session plumbing and fixture updates aligned with above lifecycle behavior:
  - `crates/ah-acp-bridge/src/translation.rs`
  - `crates/ah-acp-bridge/tests/translation_tests.rs`
  - `crates/ah-agents/src/acp_session.rs`
  - `crates/ah-agents/src/message_router.rs`
  - `tests/e2e-tests/acp-client-runs-scenario/agent-requests/claude-code/unknown/request.json`
  - `tests/e2e-tests/acp-client-runs-scenario/agent-requests/codex/unknown/request.json`

## Tests added/updated

- Lifecycle/completion parsing and terminal-state propagation:
  - `crates/ah-cli/src/agent/start.rs`
  - `crates/ah-tui/src/acp_client.rs`
  - `crates/ah-tui/tests/event_processing_tests.rs`

- Visual stop-to-clear regression coverage for answered/completed streams:
  - `crates/ah-tui/tests/task_launch_defaults_tests.rs`
  - `crates/ah-tui/tests/dashboard_grid_render.rs`
  - New snapshots:
    - `crates/ah-tui/tests/task_launch_defaults_tests/task_launch_defaults_tests__prompt_answer_event_stream_renders_stop_to_clear_visual.snap`
    - `crates/ah-tui/tests/task_launch_defaults_tests/task_launch_defaults_tests__session_complete_update_event_stream_renders_stop_to_clear_visual.snap`
    - `crates/ah-tui/tests/dashboard_grid_render/dashboard_grid_render__answered_prompt_transitions_stop_to_clear_visual.snap`

## Validation run

- Passed targeted:
  - `nix develop -c cargo test -p ah-cli raw_acp_session_update_session_complete_maps_to_status_completed -- --nocapture`
  - `nix develop -c cargo test -p ah-cli raw_acp_session_update_session_ended_failure_maps_to_status_failed -- --nocapture`
  - `nix develop -c cargo test -p ah-tui raw_acp_session_update_session_complete_maps_to_status_completed -- --nocapture`
  - `nix develop -c cargo test -p ah-tui raw_acp_session_update_session_ended_failure_maps_to_status_failed -- --nocapture`
  - `nix develop -c cargo test -p ah-tui --test event_processing_tests raw_acp_session_update_session_complete_marks_task_completed -- --nocapture`
  - `nix develop -c cargo test -p ah-tui --test task_launch_defaults_tests stop_to_clear_visual -- --nocapture`
  - `nix develop -c cargo test -p ah-tui --test dashboard_grid_render answered_prompt_transitions_stop_to_clear_visual -- --nocapture`

## Remaining manual checks

- Validate tmux copy-mode and scroll behavior end-to-end in a live session (`Ctrl+b [` and wheel scroll) on target terminals.
- Validate dashboard behavior manually after opening an agent window and returning:
  - `Stop` remains clickable while running.
  - Task auto-transitions to completed card state after answer.
  - Completed card exposes `Clear` and hides `Stop`.
- Validate that branch/options modal re-enable strategy is acceptable for final UX (currently intentionally constrained to avoid focus theft regressions).
