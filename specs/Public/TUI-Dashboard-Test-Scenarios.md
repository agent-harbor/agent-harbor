---
title: TUI Dashboard Test Scenarios Master List
status: active
last_updated: 2026-02-08
---

# TUI Dashboard Test Scenarios Master List

This is the canonical running list of dashboard-related test scenarios discovered while working on branch `tui-linux-dashboard`.

Maintenance rule:
- For every bug/regression/issue fix, add at least one scenario entry here.
- If automated, include test name + file.
- If manual/pending, include exact repro expectations and why it is still manual.

Legend:
- `AUTO-PASS`: automated test exists and is currently passing.
- `MANUAL-PENDING`: scenario is defined but still needs manual environment validation.
- `GAP`: known scenario without a dedicated reliable automated test yet.

## A) Dashboard Layout, Focus, and Interaction

- `DS-001` Grid renders as 2x2 fallback on narrow terminals. `AUTO-PASS`  
  Test: `test_dashboard_grid_renders_as_2x2` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
- `DS-002` Grid uses 3 columns when width allows (2 rows x 3 columns intent). `AUTO-PASS`  
  Test: `dashboard_grid_uses_three_columns_when_width_allows` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
- `DS-003` Grid row scrolling remains stable on 80x24. `AUTO-PASS`  
  Test: `dashboard_grid_scrolls_down_by_one_row_on_80x24` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
- `DS-004` Moving from New Task to tasks does not prematurely scroll draft off-screen. `AUTO-PASS`  
  Test: `dashboard_keeps_new_task_visible_until_task_grid_scrolls` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
- `DS-005` Task cards register mouse select actions correctly. `AUTO-PASS`  
  Test: `task_cards_register_select_card_actions` (`crates/ah-tui/tests/dashboard_hit_zones_tests.rs`)
- `DS-006` Task cards register task-info actions correctly. `AUTO-PASS`  
  Test: `task_cards_register_open_task_info_actions` (`crates/ah-tui/tests/dashboard_hit_zones_tests.rs`)
- `DS-007` Task cards register open-task-window actions correctly. `AUTO-PASS`  
  Test: `task_cards_register_open_task_window_actions` (`crates/ah-tui/tests/dashboard_hit_zones_tests.rs`)
- `DS-008` Arena cards register keep-left/keep-right hit zones correctly. `AUTO-PASS`  
  Test: `arena_task_cards_register_keep_actions` (`crates/ah-tui/tests/dashboard_hit_zones_tests.rs`)
- `DS-009` Draft-only modal mouse actions are ignored when existing task is focused (click leakage guard). `AUTO-PASS`  
  Test: `draft_modal_mouse_actions_are_ignored_when_existing_task_is_focused` (`crates/ah-tui/tests/dashboard_mouse_context_tests.rs`)
- `DS-010` Draft-only modal mouse actions still work when draft is focused. `AUTO-PASS`  
  Test: `draft_modal_mouse_actions_work_when_draft_is_focused` (`crates/ah-tui/tests/dashboard_mouse_context_tests.rs`)
- `DS-011` Shift+Enter inserts newline (no accidental launch). `AUTO-PASS`  
  Test: `shift_enter_inserts_newline_without_launching` (`crates/ah-tui/tests/prd_input_tests.rs`)
- `DS-012` Ctrl+J alias inserts newline for terminals that emit it instead of Shift+Enter. `AUTO-PASS`  
  Test: `ctrl_j_alias_inserts_newline_without_launching` (`crates/ah-tui/tests/prd_input_tests.rs`)
- `DS-013` Open task window from dashboard keeps arena unzoomed so both panes remain visible. `AUTO-PASS`  
  Test: `open_task_window_keeps_arena_unzoomed_so_both_panes_stay_visible` (`crates/ah-tui/tests/prd_input_tests.rs`)

## B) Task Card UX and Naming

- `DS-014` Reprompt/login-complete task has visible completion cue. `AUTO-PASS`  
  Test: `test_dashboard_completed_task_has_done_visual_cue` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
- `DS-015` Reprompt/login-complete cue uses success/green styling. `AUTO-PASS`  
  Test: `completed_task_uses_success_color` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
- `DS-016` Reprompt/login-complete card shows `Clear` action, not `Stop`. `AUTO-PASS`  
  Test: `completed_task_renders_clear_action` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
- `DS-017` Completed card shows `Clear` action. `AUTO-PASS`  
  Test: `test_dashboard_completed_task_renders_clear_action` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
- `DS-018` Running card shows `Stop`, and completion transitions action to `Clear`. `AUTO-PASS`  
  Test: `stop_action_transitions_to_clear_on_completion` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
- `DS-019` Non-arena task title derives from meaningful one-line summary. `AUTO-PASS`  
  Test: `test_task_title_derived_from_activity_prompt` (`crates/ah-tui/src/view_model/task_title.rs`)
- `DS-020` Title summary skips generic opener lines. `AUTO-PASS`  
  Test: `test_summarize_description_skips_generic_openers` (`crates/ah-tui/src/view_model/task_title.rs`)
- `DS-021` Title summary strips markdown/list prefixes before scoring. `AUTO-PASS`  
  Test: `test_summarize_description_strips_markdown_prefixes` (`crates/ah-tui/src/view_model/task_title.rs`)
- `DS-080` Title summary prefers actionable sentence over meta sentence text. `AUTO-PASS`  
  Test: `test_summarize_description_prefers_actionable_sentence_over_meta_sentence` (`crates/ah-tui/src/view_model/task_title.rs`)
- `DS-081` Title summary strips leading request phrases before scoring. `AUTO-PASS`  
  Test: `test_summarize_description_strips_leading_request_phrase` (`crates/ah-tui/src/view_model/task_title.rs`)

## C) Defaults, Models, and Agent Loading

- `DS-022` New draft defaults to non-arena single Codex. `AUTO-PASS`  
  Test: `test_dashboard_default_draft_is_single_codex` (`crates/ah-tui/tests/dashboard_defaults_tests.rs`)
- `DS-023` Default draft sanitizes cross-provider defaults and effort suffixes. `AUTO-PASS`  
  Test: `test_dashboard_default_draft_sanitizes_cross_provider_defaults_and_effort_suffixes` (`crates/ah-tui/tests/dashboard_defaults_tests.rs`)
- `DS-024` Arena opponent defaults prefer Claude Opus for Codex primary. `AUTO-PASS`  
  Test: `arena_opponent_prefers_claude_opus_when_available` (`crates/ah-tui/tests/arena_opponent_defaults_tests.rs`)
- `DS-025` Arena opponent defaults prefer GPT-5.2 Codex for Claude primary. `AUTO-PASS`  
  Test: `arena_opponent_prefers_gpt_5_2_codex_for_claude_primary` (`crates/ah-tui/tests/arena_opponent_defaults_tests.rs`)
- `DS-026` Arena opponent selection rejects same-provider pairings. `AUTO-PASS`  
  Test: `arena_opponent_selection_rejects_same_provider_as_primary` (`crates/ah-tui/tests/arena_opponent_defaults_tests.rs`)
- `DS-027` Agent catalog loads asynchronously into selector UI. `AUTO-PASS`  
  Test: `test_agent_background_loading` (`crates/ah-tui/tests/agent_loading_tests.rs`)
- `DS-028` Agent modal refreshes options after background load. `AUTO-PASS`  
  Test: `test_modal_refresh_on_agent_loading` (`crates/ah-tui/tests/agent_loading_tests.rs`)
- `DS-029` Model list auto-refreshes without restarting dashboard. `AUTO-PASS`  
  Test: `test_models_auto_refresh_without_restart` (`crates/ah-tui/tests/agent_loading_tests.rs`)
- `DS-030` Claude Opus 4.6 appears in defaults/fallback labeling. `AUTO-PASS`  
  Coverage: defaults + opponent tests (`crates/ah-tui/tests/dashboard_defaults_tests.rs`, `crates/ah-tui/tests/arena_opponent_defaults_tests.rs`)

## D) Repository and Branch Selector UX

- `DS-031` Repository modal accepts existing typed directory path. `AUTO-PASS`  
  Test: `test_repository_modal_accepts_existing_directory_path` (`crates/ah-tui/tests/dashboard_selectors_tests.rs`)
- `DS-032` Repository modal rejects missing/nonexistent typed directory path. `AUTO-PASS`  
  Test: `test_repository_modal_rejects_missing_directory_path` (`crates/ah-tui/tests/dashboard_selectors_tests.rs`)
- `DS-033` Repository modal shows manual path hint when list is empty. `AUTO-PASS`  
  Test: `repository_modal_shows_manual_path_hint_and_selected_value_when_list_is_empty` (`crates/ah-tui/tests/repository_path_entry_tests.rs`)
- `DS-034` Repository loader filters `/tmp` noise, missing paths, and duplicates. `AUTO-PASS`  
  Test: `repository_loader_filters_tmp_missing_and_duplicate_entries` (`crates/ah-tui/tests/repository_path_entry_tests.rs`)
- `DS-035` Repository modal suggests directories for typed path prefix. `AUTO-PASS`  
  Test: `repository_modal_suggests_directories_for_typed_path_prefix` (`crates/ah-tui/tests/repository_path_entry_tests.rs`)
- `DS-036` Repository modal lists child directories for typed path level. `AUTO-PASS`  
  Test: `repository_modal_lists_child_directories_when_typing_directory_level` (`crates/ah-tui/tests/repository_path_entry_tests.rs`)
- `DS-037` Repository modal populates after async background load. `AUTO-PASS`  
  Test: `test_repository_modal_populates_after_background_load` (`crates/ah-tui/tests/dashboard_selectors_tests.rs`)
- `DS-038` Branch modal accepts typed branch names. `AUTO-PASS`  
  Test: `test_branch_modal_accepts_typed_branch_name` (`crates/ah-tui/tests/dashboard_selectors_tests.rs`)
- `DS-039` Branch modal populates after async background load. `AUTO-PASS`  
  Test: `test_branch_modal_populates_after_background_load` (`crates/ah-tui/tests/dashboard_selectors_tests.rs`)
- `DS-040` Branch loader uses current draft repository. `AUTO-PASS`  
  Test: `start_background_loading_loads_branches_for_current_repository` (`crates/ah-tui/tests/branch_loading_tests.rs`)

## E) Lifecycle, Event Processing, and Completion

- `DS-041` Event stream terminal status transitions task to Completed. `AUTO-PASS`  
  Test: `task_transitions_to_completed_when_event_stream_reports_terminal_status` (`crates/ah-tui/tests/task_launch_defaults_tests.rs`)
- `DS-042` Closed stream without terminal status transitions task to Completed (defensive fallback). `AUTO-PASS`
  Test: `task_marks_failed_when_event_stream_closes_without_terminal_status` (`crates/ah-tui/tests/task_launch_defaults_tests.rs`)
  Note: Test name retained for history; assertion updated to expect Completed (not Failed). The agent may still be running in tmux — only the event connection was lost. If the agent truly failed, the PTY exit-code handler will report the failure separately.
- `DS-043` Raw ACP `end_turn` marks task completed. `AUTO-PASS`  
  Test: `raw_acp_end_turn_marks_task_completed` (`crates/ah-tui/tests/event_processing_tests.rs`)
- `DS-044` Raw ACP non-terminal stop reason does not complete task. `AUTO-PASS`  
  Test: `raw_acp_non_terminal_stop_reason_keeps_task_running` (`crates/ah-tui/tests/event_processing_tests.rs`)
- `DS-045` Completed status remains sticky against later non-final statuses. `AUTO-PASS`  
  Test: `completed_status_is_sticky_against_later_non_final_statuses` (`crates/ah-tui/tests/event_processing_tests.rs`)
- `DS-046` Stopped status is not collapsed back to Running. `AUTO-PASS`  
  Test: `stopped_status_is_not_collapsed_to_running` (`crates/ah-tui/tests/event_processing_tests.rs`)
- `DS-047` Login prompt logs transition task to Completed/Clear for reprompt handling (Claude). `AUTO-PASS`  
  Test: `login_prompt_log_marks_task_completed_for_reprompt` (`crates/ah-tui/tests/event_processing_tests.rs`)
- `DS-048` Login prompt logs transition task to Completed/Clear for reprompt handling (Codex). `AUTO-PASS`  
  Test: `codex_login_prompt_log_marks_task_completed_for_reprompt` (`crates/ah-tui/tests/event_processing_tests.rs`)

## F) Stop, Clear, Arena Keep Semantics

- `DS-049` Stop button routes to stop API for selected task. `AUTO-PASS`  
  Test: `stop_button_invokes_task_manager_stop` (`crates/ah-tui/tests/stop_task_tests.rs`)
- `DS-050` Stop routes to mapped session IDs (multi-session card). `AUTO-PASS`  
  Test: `stop_button_targets_session_ids_from_mapping` (`crates/ah-tui/tests/stop_task_tests.rs`)
- `DS-051` Arena keep terminates only losing session. `AUTO-PASS`  
  Test: `arena_keep_stops_losing_session_only` (`crates/ah-tui/tests/stop_task_tests.rs`)
- `DS-052` Delete/Clear removes completed task cards. `AUTO-PASS`  
  Test: `delete_button_removes_completed_task` (`crates/ah-tui/tests/stop_task_tests.rs`)
- `DS-053` Delete/Clear removes terminal-state task cards. `AUTO-PASS`  
  Test: `delete_button_removes_terminal_task_states` (`crates/ah-tui/tests/stop_task_tests.rs`)
- `DS-054` Clear routes to mapped session IDs before card removal. `AUTO-PASS`  
  Test: `clear_button_targets_session_ids_from_mapping` (`crates/ah-tui/tests/stop_task_tests.rs`)
- `DS-055` Local stop is interrupt-only (`Ctrl+C`) with no kill escalation. `AUTO-PASS`  
  Test: `stop_task_sends_interrupt_only` (`crates/ah-core/src/local_task_manager.rs`)
- `DS-056` Local clear sends SIGTERM then SIGKILL escalation. `AUTO-PASS`  
  Test: `clear_task_sends_terminate_then_kill` (`crates/ah-core/src/local_task_manager.rs`)

## G) tmux Launch, Focus, and Cleanup Reliability

- `DS-057` Per-task tmux windows: each agent gets a dedicated window (no shared split panes). `AUTO-PASS`
  Test: `tmux_per_task_windows_avoid_stale_split_targets` (`crates/ah-core/src/local_task_manager.rs`)
  Note: Renamed from shared-window test. Shared window mode disabled (`use_shared_tasks_window = false`).
- `DS-058` Per-task tmux windows: no shared rotation needed (dormant shared code path). `AUTO-PASS`
  Test: `tmux_per_task_windows_no_shared_rotation_needed` (`crates/ah-core/src/local_task_manager.rs`)
  Note: Renamed from shared-window test. Each task gets its own `ah-task-*` tmux window.
- `DS-059` Single launch succeeds after arena launch sequence. `AUTO-PASS`  
  Tests: `tmux_single_launch_succeeds_after_arena_launch` (`crates/ah-core/src/local_task_manager.rs`) and core regression commit `16713951`
- `DS-060` Multi-session tmux launch uses dedicated task window. `AUTO-PASS`  
  Test: `tmux_multi_session_launch_uses_dedicated_task_window` (`crates/ah-core/src/local_task_manager.rs`)
- `DS-061` Arena-like launch fails clearly when second session cannot start. `AUTO-PASS`  
  Test: `arena_like_launch_fails_when_second_session_does_not_start` (`crates/ah-core/src/local_task_manager.rs`)
- `DS-062` tmux launch injects selected env/auth variables into panes. `AUTO-PASS`  
  Test: `tmux_launch_injects_selected_env_vars_into_panes` (`crates/ah-core/src/local_task_manager.rs`)
- `DS-063` Deleting one task kills only that task tmux window while others remain. `AUTO-PASS`  
  Test: `delete_current_task_kills_only_deleted_task_tmux_window_when_tasks_remain` (`crates/ah-tui/tests/prd_input_tests.rs`)
- `DS-064` Deleting last task kills all AH tmux windows. `AUTO-PASS`  
  Test: `delete_current_task_kills_all_ah_tmux_windows_when_last_task_removed` (`crates/ah-tui/tests/prd_input_tests.rs`)
- `DS-065` Exiting dashboard triggers AH tmux window cleanup. `AUTO-PASS`  
  Test: `take_exit_request_kills_all_ah_tmux_windows` (`crates/ah-tui/tests/prd_input_tests.rs`)
- `DS-066` tmux cleanup falls back to pane metadata when AH windows are renamed. `AUTO-PASS`  
  Test: `delete_current_task_kills_window_discovered_from_pane_metadata` (`crates/ah-tui/tests/prd_input_tests.rs`)
- `DS-067` Deleting last task also kills AH task tmux sessions. `AUTO-PASS`  
  Test: `delete_current_task_kills_ah_task_sessions_when_last_task_removed` (`crates/ah-tui/tests/prd_input_tests.rs`)
- `DS-068` tmux mouse enable command targets session scope instead of window scope. `AUTO-PASS`  
  Test: `tmux_mouse_enable_targets_session_instead_of_window` (`crates/ah-core/src/local_task_manager.rs`)
- `DS-069` tmux wheel bindings + dashboard mouse handoff preserve scrollback/copy-mode control in agent panes. `AUTO-PASS`  
  Tests: `install_tmux_mouse_bindings_prevent_click_forwarding` (`crates/ah-cli/src/tui.rs`) and `open_task_window_keeps_arena_unzoomed_so_both_panes_stay_visible` (`crates/ah-tui/tests/prd_input_tests.rs`)
- `DS-082` Opening a task window suspends dashboard mouse input so tmux keeps scroll/click control. `AUTO-PASS`  
  Test: `open_task_window_keeps_arena_unzoomed_so_both_panes_stay_visible` (`crates/ah-tui/tests/prd_input_tests.rs`)
- `DS-083` tmux task windows keep a consistent background style so blank rows do not render darker than text rows. `AUTO-PASS`  
  Test: `tmux_multi_session_launch_uses_dedicated_task_window` (`crates/ah-core/src/local_task_manager.rs`)
- `DS-084` Per-task tmux windows keep consistent background style across repeated single-task launches. `AUTO-PASS`
  Test: `tmux_repeated_single_launches_succeed_without_arena` (`crates/ah-core/src/local_task_manager.rs`)
  Note: Test updated to expect 6 separate `open_window` calls with `ah-task-*` naming and 0 `split_pane` calls.

## H) Cross-Provider Auth and Live Reliability

- `DS-070` Auth/login prompt text from Codex and Claude is surfaced as terminal completion/clear state for actionable recovery. `AUTO-PASS`  
  Tests: `login_prompt_log_marks_task_completed_for_reprompt` and `codex_login_prompt_log_marks_task_completed_for_reprompt` (`crates/ah-tui/tests/event_processing_tests.rs`)
- `DS-071` Successful task answers transition `Running -> Completed -> Clear` without error-path dependence. `AUTO-PASS`  
  Tests: `task_transitions_to_completed_when_event_stream_reports_terminal_status` (`crates/ah-tui/tests/task_launch_defaults_tests.rs`) and `raw_acp_end_turn_marks_task_completed` (`crates/ah-tui/tests/event_processing_tests.rs`)
- `DS-072` Claude OAuth-expiry log prompt is detected and converted into clearable completion state. `AUTO-PASS`  
  Test: `login_prompt_log_marks_task_completed_for_reprompt` (`crates/ah-tui/tests/event_processing_tests.rs`)

## I) Known Scenario Gaps from Session History

- `DS-073` Intermittent pattern: every second single-task launch fails after prior runs. `AUTO-PASS`  
  Test: `tmux_repeated_single_launches_succeed_without_arena` (`crates/ah-core/src/local_task_manager.rs`)
- `DS-074` Individual tasks fail after arena was launched first in same dashboard session. `AUTO-PASS`  
  Test: `tmux_single_launch_succeeds_after_arena_launch` (`crates/ah-core/src/local_task_manager.rs`)
- `DS-075` Individual tasks fail even without arena usage in some environments. `AUTO-PASS`  
  Test: `tmux_repeated_single_launches_succeed_without_arena` (`crates/ah-core/src/local_task_manager.rs`)
- `DS-076` F1 return from task window to dashboard uses robust fallback target selection. `AUTO-PASS`  
  Test: `install_tmux_dashboard_shortcut_sets_global_fallback_and_f1_binding` (`crates/ah-cli/src/tui.rs`)
- `DS-077` In-place launch uses selected draft branch as source branch starting point. `AUTO-PASS`  
  Test: `in_place_launch_uses_selected_draft_branch_as_starting_point` (`crates/ah-tui/tests/task_launch_defaults_tests.rs`)

## J) Branch History Regression Scenarios (AgentFS Blocker Workstream)

- `DS-078` AgentFS orphan cleanup on restart mount readiness. `AUTO-PASS`  
  Test: `agentfs_orphan_cleanup_on_restart`
- `DS-079` AgentFS mount/unmount stub host restart path. `AUTO-PASS`  
  Test: `mount_and_unmount_stub_host`

## K) Agent Pane Interaction and Mouse/Keyboard UX

- `DS-085` Scrolling in dashboard works by default (keyboard scroll keys navigate task grid and session viewer). `MANUAL-PENDING`
  Repro: Launch dashboard, create 5+ tasks to overflow grid. Arrow keys / PgUp / PgDn scroll the task list.
- `DS-086` Scrolling in individual agent panes works by default (mouse wheel enters tmux copy-mode and scrolls). `MANUAL-PENDING`
  Repro: Open an agent pane via "Open" button, use mouse wheel to scroll up through agent output. Content should scroll, not be swallowed.
  Related: DS-069 (tmux wheel bindings), commit `2a4988e0` (crossterm mouse capture disabled during agent focus).
- `DS-087` Pressing Tab in Codex agent window queues prompts (key forwarded to PTY, not consumed by dashboard). `AUTO-PASS`
  Test: `key_forwarding_in_live_recording_mode` (`crates/ah-tui/tests/session_viewer_tests.rs`)
  Related: commit `5d3eebd0` (forward Up/Down/Tab to agent PTY in LiveRecording mode).
- `DS-088` Up arrow in agent window shows previous prompts (key forwarded to PTY, not consumed by dashboard). `AUTO-PASS`
  Test: `key_forwarding_in_live_recording_mode` (`crates/ah-tui/tests/session_viewer_tests.rs`)
  Related: commit `5d3eebd0`.
- `DS-089` Text highlight in agent pane persists after mouse button release. User can click-drag to select, release, then copy. `MANUAL-PENDING`
  Repro: Open agent pane, click and drag over text. Release button. Selection should remain highlighted (tmux copy-mode). Previously, crossterm mouse capture intercepted the release event and cleared selection.
  Related: commit `2a4988e0` (disable crossterm mouse capture in session viewer for tmux text selection).
- `DS-090` Double-click in Codex agent panes does not spawn "create new task" modal. `AUTO-PASS`
  Test: `double_click_in_agent_pane_does_not_spawn_modal` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Related: commit `e80e1d46`, DS-009.
- `DS-091` Mouse capture toggled off when entering agent pane, toggled back on when returning to dashboard via F2/F1. `AUTO-PASS`
  Test: `open_task_window_disables_dashboard_mouse` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Related: DS-082.

## L) Idle/Running Status Transitions

- `DS-092` Running→Idle transition fires exactly once per prompt. For every prompt/reprompt, the agent card should transition to Running first, then to Idle exactly once. No oscillation. `MANUAL-PENDING`
  Repro: Launch 4 tasks simultaneously (mix of short "hi"/"hello" and long "what is opencode"/"explain the borrow checker"). All 4 should show Running during work, then Idle when done — exactly one Running→Idle transition each.
  Related: commit `4a6b9b0f` (repeat-partial stability threshold), PTY classifier in `local_task_manager.rs`.
- `DS-093` Multiple prompt/reprompt cycles observed without accumulating spurious transitions. `MANUAL-PENDING`
  Repro: After DS-092, reprompt an idle agent. Card should transition Idle→Running→Idle exactly once per reprompt.
- `DS-094` Narrow tmux panes (4-task layout, ~23 columns) still detect idle correctly via repeat-partial mechanism. `AUTO-PASS`
  Test: `repeat_partial_bypasses_stale_prompt_rule3_in_narrow_pane` (`crates/ah-core/src/local_task_manager.rs`)
  Related: commit `4a6b9b0f`.
- `DS-095` Repeat partial fast path does not fire during active work (no false Paused from brief work gaps). `AUTO-PASS`
  Test: `repeat_partial_does_not_bypass_activity_marker_suppression` (`crates/ah-core/src/local_task_manager.rs`)
  Related: REPEAT_STABLE_THRESHOLD (1.5s) in `local_task_manager.rs`.
- `DS-096` PTY classifier recognizes Codex idle patterns (› prompt, "for shortcuts", "context left"). `AUTO-PASS`
  Tests: `codex_idle_prompt_triggers_paused`, `codex_working_spinner_triggers_running` (`crates/ah-core/src/local_task_manager.rs`)
  Related: commit `f603d14e`.
- `DS-097` PTY classifier recognizes Claude Code idle patterns (❯ prompt, ● indicator, ─── separator). `AUTO-PASS`
  Tests: `claude_code_idle_prompt_triggers_paused`, `claude_code_separator_line_triggers_paused` (`crates/ah-core/src/local_task_manager.rs`)
  Related: commit `f603d14e`.
- `DS-098` ACP agents use JSON-RPC PromptResponse for deterministic idle detection (stop_reason → Paused, not Completed). `AUTO-PASS`
  Tests: `initial_prompt_emits_paused`, `mixed_partial_with_different_prompt_emits_paused` (`crates/ah-core/src/local_task_manager.rs`)
  Related: commits `cbbdad48`, `736a6b6b`. Six status mapping locations must stay consistent.
- `DS-099` Process exit is the only source of Completed status (Paused = idle-repromptable, Completed = sticky final). `AUTO-PASS`
  Test: `completed_status_is_sticky_against_later_non_final_statuses` (`crates/ah-tui/tests/event_processing_tests.rs`)
  Related: DS-045.

## M) Session Viewer (Live Recording Mode)

- `DS-100` Session viewer shows frame scrollback for cursor-addressed TUI agents (Codex, Claude Code) that never produce vt100 scrollback. `AUTO-PASS`
  Test: `frame_scrollback_captures_screen_before_redraw` (`crates/ah-tui/tests/session_viewer_tests.rs`)
  Related: commit `f7ad6fb8`.
- `DS-101` Session viewer focus defaults to Terminal (not TaskEntry) in LiveRecording mode, so scroll keys work immediately. `AUTO-PASS`
  Test: `session_viewer_initial_focus_is_terminal_in_live_recording` (`crates/ah-tui/tests/session_viewer_tests.rs`)
  Related: commit `f7ad6fb8`.
- `DS-102` ScrollUpOneScreen works correctly even when auto_follow is active (computes current position from total rows, not scroll_offset which is 0). `AUTO-PASS`
  Test: `scroll_up_one_screen_when_auto_follow_is_on` (`crates/ah-tui/tests/session_viewer_tests.rs`)
  Related: commit `f7ad6fb8`.
- `DS-103` Viewer scroll keys (PgUp, PgDn, Home, End) are not forwarded to agent PTY — they're handled by the viewer itself. `AUTO-PASS`
  Test: `scroll_keys_not_forwarded_to_pty` (`crates/ah-tui/tests/session_viewer_tests.rs`)
  Related: commit `5d3eebd0`.
- `DS-104` Codex synchronized output marker (ESC[?2026h) detected as frame boundary for scrollback capture. `AUTO-PASS`
  Test: `codex_synchronized_output_detected_as_frame_boundary` (`crates/ah-tui/tests/session_viewer_tests.rs`)
  Related: commit `f7ad6fb8`.

## N) Navigation and Focus Management

- `DS-105` Focus on agent with Enter key or "Open" button from dashboard, then return to dashboard with F1. `MANUAL-PENDING`
  Repro: Select a task card on dashboard, press Enter (or click "Open"). Agent pane should appear. Press F1 to return to dashboard view.
  Related: DS-076 (F1 binding), DS-082 (opening task window).
- `DS-106` Interrupt button interrupts the agent (sends Ctrl+C) but does not kill it — agent remains alive for reprompt. `AUTO-PASS`
  Test: `stop_task_sends_interrupt_only` (`crates/ah-core/src/local_task_manager.rs`)
  Related: DS-055.
- `DS-107` Clear button kills the agent (SIGTERM then SIGKILL escalation) and removes the card. `AUTO-PASS`
  Test: `clear_task_sends_terminate_then_kill` (`crates/ah-core/src/local_task_manager.rs`)
  Related: DS-056, DS-052.
- `DS-108` Empty space in agent panes renders with the same background color as text area (no dark/light stripe artifacts). `MANUAL-PENDING`
  Repro: Open an agent pane. Blank rows below agent output should match the background color of text rows.
  Related: DS-083/DS-084 (tmux background consistency).
- `DS-109` Agents and tmux windows/sessions are cleaned up when closing agent harbor (Ctrl+C or quit). No orphaned tmux processes remain. `MANUAL-PENDING`
  Repro: Launch dashboard with 3+ agents. Close with Ctrl+C. Run `tmux list-sessions` — no `ah-task-*` or agent-harbor sessions should remain.
  Related: DS-065, DS-067, plan file Issue 4 (orphaned tmux processes).

## O) Button Clickability After Mouse Handoff

- `DS-110` Allowed mouse actions (Info/Open/Stop) auto-clear handoff suspension on click. `LIVE-QA-PASS`
  Live QA: Clicked "Open" (triggers suspension) → clicked "Info" → Info dialog opened.
  Code: `dashboard_loop.rs` checks `mouse_action_allowed_when_suspended()` BEFORE
  the `!mouse_enabled` guard. If the action is allowed, suspension is auto-cleared.
  Related: DS-082, DS-091.
- `DS-111` Key events auto-clear mouse handoff suspension when returning to dashboard. `CODE-REVIEW-PASS`
  Code: `dashboard_loop.rs` checks `is_dashboard_mouse_handoff_suspended()` on every
  key event and calls `clear_dashboard_mouse_handoff_suspension()` + re-enables crossterm
  mouse capture if the user has returned to the dashboard via F1 (tmux `run-shell` binding).
  Related: DS-091.
- `DS-112` Channel-close fallback emits Completed (not Failed) when broadcast stream closes. `AUTO-PASS`
  Test: `task_marks_failed_when_event_stream_closes_without_terminal_status` (`crates/ah-tui/tests/task_launch_defaults_tests.rs`)
  Note: Test name retained for history; assertion updated to expect `TaskState::Completed`.
  Related: DS-042.
- `DS-113` Per-task tmux windows: single-session agents each get a dedicated window (no split screen). `AUTO-PASS`
  Tests: `tmux_per_task_windows_avoid_stale_split_targets`, `tmux_per_task_windows_no_shared_rotation_needed`, `tmux_repeated_single_launches_succeed_without_arena` (`crates/ah-core/src/local_task_manager.rs`)
  Live QA: Launched 2-4 tasks → each in own `ah-task-*` tmux window, 1 pane each, no splits.
  Related: DS-057, DS-058, DS-084.

---

Update protocol:
- Append new scenario IDs at the end of the relevant section.
- Do not delete prior scenarios; mark superseded entries in-place.
- Keep this file aligned with `specs/Public/TUI-Dashboard-UX.status.org` verification items.
