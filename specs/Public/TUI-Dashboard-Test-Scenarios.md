---
title: TUI Dashboard Test Scenarios Master List
status: active
last_updated: 2026-02-06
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
- `DS-042` Closed stream without terminal status transitions task to Failed. `AUTO-PASS`  
  Test: `task_marks_failed_when_event_stream_closes_without_terminal_status` (`crates/ah-tui/tests/task_launch_defaults_tests.rs`)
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

- `DS-057` Shared tmux window splits by window target (not stale pane target). `AUTO-PASS`  
  Test: `tmux_shared_window_splits_by_window_target_to_avoid_stale_panes` (`crates/ah-core/src/local_task_manager.rs`)
- `DS-058` Shared tmux window rotates when pane cap reached. `AUTO-PASS`  
  Test: `tmux_shared_window_rotates_when_existing_window_is_at_capacity` (`crates/ah-core/src/local_task_manager.rs`)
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
- `DS-084` Shared tmux task windows also keep consistent background style across repeated single-task launches. `AUTO-PASS`  
  Test: `tmux_repeated_single_launches_succeed_without_arena` (`crates/ah-core/src/local_task_manager.rs`)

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

---

Update protocol:
- Append new scenario IDs at the end of the relevant section.
- Do not delete prior scenarios; mark superseded entries in-place.
- Keep this file aligned with `specs/Public/TUI-Dashboard-UX.status.org` verification items.
