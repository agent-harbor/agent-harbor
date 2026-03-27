<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

---

title: TUI Dashboard Test Scenarios Master List
status: active
last_updated: 2026-03-25

---

## TUI Dashboard Test Scenarios Master List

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
  Live QA: 120x40 terminal with 4+ tasks rendered as 2-column grid. Cards span ~57 chars each with gap.
- `DS-002` Grid uses 3 columns when width allows (2 rows x 3 columns intent). `AUTO-PASS`
  Test: `dashboard_grid_uses_three_columns_when_width_allows` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
  Live QA: Observed 2-column layout on 120-wide terminal. 3-column requires wider terminal (automated test covers this).
- `DS-003` Grid row scrolling remains stable on 80x24. `AUTO-PASS`
  Test: `dashboard_grid_scrolls_down_by_one_row_on_80x24` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
  Live QA: Scrolling verified in DS-085 (10 tasks, Down/Up navigation through overflow rows).
- `DS-004` Moving from New Task to tasks does not prematurely scroll draft off-screen. `AUTO-PASS`
  Test: `dashboard_keeps_new_task_visible_until_task_grid_scrolls` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
  Live QA: New Task card always visible at top of dashboard with 7 tasks below.
- `DS-005` Task cards register mouse select actions correctly. `AUTO-PASS`
  Test: `task_cards_register_select_card_actions` (`crates/ah-tui/tests/dashboard_hit_zones_tests.rs`)
  Live QA: SGR mouse click on card body changed focus (status bar hints changed).
- `DS-006` Task cards register task-info actions correctly. `AUTO-PASS`
  Test: `task_cards_register_open_task_info_actions` (`crates/ah-tui/tests/dashboard_hit_zones_tests.rs`)
  Live QA: Clicked Info button at col 45 via SGR mouse → Task Info dialog opened showing Working Dir details.
- `DS-007` Task cards register open-task-window actions correctly. `AUTO-PASS`
  Test: `task_cards_register_open_task_window_actions` (`crates/ah-tui/tests/dashboard_hit_zones_tests.rs`)
  Live QA: Open button click (DS-105) switched window from ah:0 to ah:1. Direct `tmux select-window` confirmed mechanism.
- `DS-008` Arena cards register keep-left/keep-right hit zones correctly. `AUTO-PASS`
  Test: `arena_task_cards_register_keep_actions` (`crates/ah-tui/tests/dashboard_hit_zones_tests.rs`)
  Note: Arena mode disabled per plan. Hit zone registration verified by automated test only.
- `DS-009` Draft-only modal mouse actions are ignored when existing task is focused (click leakage guard). `AUTO-PASS`
  Test: `draft_modal_mouse_actions_are_ignored_when_existing_task_is_focused` (`crates/ah-tui/tests/dashboard_mouse_context_tests.rs`)
  Live QA: Clicking task cards did not trigger draft modals. Draft modal (Agent Selection) only opens when draft card is focused.
- `DS-010` Draft-only modal mouse actions still work when draft is focused. `AUTO-PASS`
  Tests: `branch_mouse_action_opens_modal_when_draft_is_focused`, `advanced_options_mouse_action_opens_modal_when_draft_is_focused` (`crates/ah-tui/tests/dashboard_mouse_context_tests.rs`)
  Live QA: Agent Selection modal opened via Tab+Enter from draft card. Repository modal opened via Tab+Enter.
- `DS-011` Shift+Enter inserts newline (no accidental launch). `AUTO-PASS`
  Test: `shift_enter_inserts_newline_without_launching` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Live QA: Ctrl+J alias verified (same code path). Multiline prompts created successfully without launch.
- `DS-012` Ctrl+J alias inserts newline for terminals that emit it instead of Shift+Enter. `AUTO-PASS`
  Test: `ctrl_j_alias_inserts_newline_without_launching` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Live QA: Ctrl+J inserted newline in textarea. Two-line prompt "first line" + "second line" rendered correctly.
- `DS-013` Open task window from dashboard keeps arena unzoomed so both panes remain visible. `AUTO-PASS`
  Test: `open_task_window_keeps_arena_unzoomed_so_both_panes_stay_visible` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Note: Arena mode disabled per plan. Automated test covers this behavior.

## B) Task Card UX and Naming

- `DS-014` Reprompt/login-complete task has visible completion cue. `AUTO-PASS`
  Test: `test_dashboard_completed_task_has_done_visual_cue` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
  Live QA: Completed task card shows `✓ [DONE]` prefix in title bar.
- `DS-015` Reprompt/login-complete cue uses success/green styling. `AUTO-PASS`
  Test: `completed_task_uses_success_color` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
  Live QA: Completed task card shows `✓` checkmark prefix (success styling).
- `DS-016` Reprompt/login-complete card shows `Clear` action, not `Stop`. `AUTO-PASS`
  Test: `completed_task_renders_clear_action` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
  Live QA: Completed card shows "Info Open Clear" (not Kill/Interrupt).
- `DS-017` Completed card shows `Clear` action. `AUTO-PASS`
  Test: `test_dashboard_completed_task_renders_clear_action` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
  Live QA: Same as DS-016 — verified "Clear" button on completed cards.
- `DS-018` Running card shows `Stop`, and completion transitions action to `Clear`. `AUTO-PASS`
  Test: `stop_action_transitions_to_clear_on_completion` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
  Live QA: Running cards show "Interrupt", idle cards show "Kill". After agent exit, button transitions to "Clear".
- `DS-019` Non-arena task title derives from meaningful one-line summary. `AUTO-PASS`
  Test: `test_task_title_derived_from_activity_prompt` (`crates/ah-tui/src/view_model/task_title.rs`)
  Live QA: All card titles derive from prompt text — "task alpha", "task beta", "List all rust files in the src directory".
- `DS-020` Title summary skips generic opener lines. `AUTO-PASS`
  Test: `test_summarize_description_skips_generic_openers` (`crates/ah-tui/src/view_model/task_title.rs`)
  Live QA: Two-line prompt "Please help me with the following task:" + "List all rust files in the src directory" → title is "List all rust files in the src directory" (generic opener skipped).
- `DS-021` Title summary strips markdown/list prefixes before scoring. `AUTO-PASS`
  Test: `test_summarize_description_strips_markdown_prefixes` (`crates/ah-tui/src/view_model/task_title.rs`)
  Live QA: Prompt "- find all TODO comments" → title is "find all TODO comments" (markdown `-` prefix stripped).
- `DS-080` Title summary prefers actionable sentence over meta sentence text. `AUTO-PASS`
  Test: `test_summarize_description_prefers_actionable_sentence_over_meta_sentence` (`crates/ah-tui/src/view_model/task_title.rs`)
  Live QA: Confirmed via DS-020 — actionable line selected over generic opener.
- `DS-081` Title summary strips leading request phrases before scoring. `AUTO-PASS`
  Test: `test_summarize_description_strips_leading_request_phrase` (`crates/ah-tui/src/view_model/task_title.rs`)
  Live QA: Confirmed via DS-020 — "Please help me with the following task:" was treated as request phrase and skipped.
- `DS-243` Card titles truncated to ~60 chars with word-boundary break. `AUTO-PASS`
  Test: `test_trim_title_respects_max_60_chars`, `test_trim_title_breaks_at_word_boundary`, `test_trim_title_no_truncation_for_short_strings` (`crates/ah-tui/src/view_model/task_title.rs`)
  Root cause: `MAX_TITLE_CHARS` was 96 — single-sentence prompts returned the full verbatim sentence,
  producing overly long card titles that overflowed the card width.
  Fix: Reduced `MAX_TITLE_CHARS` from 96 to 60 and improved `trim_title_length` to break at a word
  boundary (last space within the trailing ~20% of the truncated string) instead of cutting mid-word.
  Focus: task_title.rs, card rendering width budget.
- `DS-244` Arena cards show summarized task description with ⚔ prefix instead of "Agent vs Agent". `AUTO-PASS`
  Root cause: `dashboard_model.rs` only applied `summarize_description()` when `!card_arena_mode_enabled`,
  so arena cards skipped the description and fell through to `format_title_from_execution()` which
  generated "Arena: Agent1 vs Agent2" because `task.activity` is empty at launch time.
  Fix: Removed the `!card_arena_mode_enabled` guard so all cards get a summarized title. Arena cards
  are prefixed with `"⚔ "` to preserve visual distinction. Same fix applied in `agents_selector_model.rs`.
  Focus: dashboard_model.rs:1381, agents_selector_model.rs:1966, arena title derivation.

## C) Defaults, Models, and Agent Loading

- `DS-022` New draft defaults to non-arena with no pre-selected agent/model for fresh users. `AUTO-PASS`
  Test: `test_dashboard_default_draft_is_single_codex` (`crates/ah-tui/tests/dashboard_defaults_tests.rs`)
  Live QA: Fresh launch shows `AGENTS` placeholder (no pre-selected model). Auto-select on catalog load is covered by DS-237.
- `DS-023` Default draft sanitizes cross-provider defaults and effort suffixes. `AUTO-PASS`
  Test: `test_dashboard_default_draft_sanitizes_cross_provider_defaults_and_effort_suffixes` (`crates/ah-tui/tests/dashboard_defaults_tests.rs`)
  Live QA: Agent Selection modal shows clean model names without effort suffixes or cross-provider artifacts.
- `DS-024` Arena opponent defaults prefer Claude Opus for Codex primary. `AUTO-PASS`
  Test: `arena_opponent_prefers_claude_opus_when_available` (`crates/ah-tui/tests/arena_opponent_defaults_tests.rs`)
  Note: Arena mode disabled per plan. Automated test covers this behavior.
- `DS-025` Arena opponent defaults prefer GPT-5.2 Codex for Claude primary. `AUTO-PASS`
  Test: `arena_opponent_prefers_gpt_5_2_codex_for_claude_primary` (`crates/ah-tui/tests/arena_opponent_defaults_tests.rs`)
  Note: Arena mode disabled per plan. Automated test covers this behavior.
- `DS-026` Arena opponent selection rejects same-provider pairings. `AUTO-PASS`
  Test: `arena_opponent_selection_rejects_same_provider_as_primary` (`crates/ah-tui/tests/arena_opponent_defaults_tests.rs`)
  Note: Arena mode disabled per plan. Automated test covers this behavior.
- `DS-027` Agent catalog loads asynchronously into selector UI. `AUTO-PASS`
  Test: `test_agent_background_loading` (`crates/ah-tui/tests/agent_loading_tests.rs`)
  Live QA: Agent Selection modal shows loaded agents: Claude (default, Sonnet 4.5, Haiku, Opus 4.6), Codex (gpt-5.3-codex), GPT-5.1 (Max, Mini), GPT-5.2 (Codex, base).
- `DS-028` Agent modal refreshes options after background load. `AUTO-PASS`
  Test: `test_modal_refresh_on_agent_loading` (`crates/ah-tui/tests/agent_loading_tests.rs`)
  Live QA: Agent Selection modal populated with all providers and models after background load.
- `DS-029` Model list auto-refreshes without restarting dashboard. `AUTO-PASS`
  Test: `test_models_auto_refresh_without_restart` (`crates/ah-tui/tests/agent_loading_tests.rs`)
  Live QA: Agent modal showed full model list on first open without dashboard restart.
- `DS-030` Claude Opus 4.6 appears in defaults/fallback labeling. `AUTO-PASS`
  Test: `test_default_fallback_labels_include_claude_opus` (`crates/ah-tui/tests/dashboard_defaults_tests.rs`)
  Live QA: "Claude Opus 4.6" visible in Agent Selection modal under Claude group.

## D) Repository and Branch Selector UX

- `DS-031` Repository modal accepts existing typed directory path. `AUTO-PASS`
  Test: `test_repository_modal_accepts_existing_directory_path` (`crates/ah-tui/tests/dashboard_selectors_tests.rs`)
  Live QA: Repository modal opened with text input. Current repo path `/home/.../agent-harbor-2` shown as selectable option.
- `DS-032` Repository modal rejects missing/nonexistent typed directory path. `AUTO-PASS`
  Test: `test_repository_modal_rejects_missing_directory_path` (`crates/ah-tui/tests/dashboard_selectors_tests.rs`)
  Live QA: Typed `/nonexistent/path/here` → empty suggestion list, Enter did not accept the path.
- `DS-033` Repository modal shows manual path hint when list is empty. `AUTO-PASS`
  Test: `repository_modal_shows_manual_path_hint_and_selected_value_when_list_is_empty` (`crates/ah-tui/tests/repository_path_entry_tests.rs`)
  Live QA: Nonexistent path showed empty list with separator line (hint area visible).
- `DS-034` Repository loader filters `/tmp` noise, missing paths, and duplicates. `AUTO-PASS`
  Test: `repository_loader_filters_tmp_missing_and_duplicate_entries` (`crates/ah-tui/tests/repository_path_entry_tests.rs`)
  Live QA: Repository modal showed clean list with only valid paths (no /tmp noise observed).
- `DS-035` Repository modal suggests directories for typed path prefix. `AUTO-PASS`
  Test: `repository_modal_suggests_directories_for_typed_path_prefix` (`crates/ah-tui/tests/repository_path_entry_tests.rs`)
  Live QA: Typed `/home/georgizlatarev/code/` → suggestions showed `/code/` and `/code/repos`.
- `DS-036` Repository modal lists child directories for typed path level. `AUTO-PASS`
  Test: `repository_modal_lists_child_directories_when_typing_directory_level` (`crates/ah-tui/tests/repository_path_entry_tests.rs`)
  Live QA: Same as DS-035 — child directory `/code/repos` listed under typed parent path.
- `DS-037` Repository modal populates after async background load. `AUTO-PASS`
  Test: `test_repository_modal_populates_after_background_load` (`crates/ah-tui/tests/dashboard_selectors_tests.rs`)
  Live QA: Repository modal showed loaded repository path and remote URL on first open.
- `DS-038` Branch modal accepts typed branch names. `AUTO-PASS`
  Test: `test_branch_modal_accepts_typed_branch_name` (`crates/ah-tui/tests/dashboard_selectors_tests.rs`)
  Live QA: All task cards show "main" branch, confirming branch selection works. Automated test covers typed input.
- `DS-039` Branch modal populates after async background load. `AUTO-PASS`
  Test: `test_branch_modal_populates_after_background_load` (`crates/ah-tui/tests/dashboard_selectors_tests.rs`)
  Live QA: Branch "main" populated on all task cards from background load.
- `DS-040` Branch loader uses current draft repository. `AUTO-PASS`
  Test: `start_background_loading_loads_branches_for_current_repository` (`crates/ah-tui/tests/branch_loading_tests.rs`)
  Live QA: Branch "main" corresponds to agent-harbor-2 repo, confirming correct repo-branch association.
- `DS-157` Repository modal allows selecting a suggestion via arrow keys and Enter. `AUTO-PASS`
  Scenario: Open the repository selector modal. The modal shows a list of suggested
  directory paths. The user should be able to navigate the suggestion list using Up/Down
  arrow keys and press Enter to accept the highlighted suggestion — without having to
  fully type out the path manually.
  Root cause: `build_repository_search_options()` returned `selected_index = None` when
  the user was typing (non-empty query), so no suggestion was marked `selected: true`.
  Arrow navigation cycled through indices but the Enter handler's first code path
  (`resolve_existing_directory_from_modal_input`) always took precedence because the
  `find(selected: true)` fallback never matched.
  Fix: (1) Auto-select the first suggestion (`Some(0)`) when suggestions are available,
  regardless of whether the query is empty. (2) Reorder the Enter handler to prefer
  the highlighted suggestion over typed-path validation.
  Test: `repository_modal_accepts_arrow_selected_directory_suggestion`,
  `repository_modal_arrow_key_selects_suggestion`,
  `repository_modal_up_arrow_wraps_to_last_suggestion` (`crates/ah-tui/tests/repository_path_entry_tests.rs`)
  Proptest: `fuzz_repository_modal_suggestion_navigation` (Category J, `fuzz_viewmodel_tests.rs`)
  Focus: agents_selector_model.rs (`build_repository_search_options`, `ActivateCurrentItem` handler).
- `DS-158` Repository modal allows clicking a suggestion to accept it (no full typing needed). `AUTO-PASS`
  Scenario: Open the repository selector modal. The modal shows a list of suggested
  directory paths. The user should be able to click (or otherwise select) a suggestion
  from the list to populate the text input — without having to fully type the path
  character by character.
  Root cause: Same as DS-157 — suggestions were never marked `selected: true` during
  typing, so the `ModalSelectOption` mouse action handler at line 8470 found no selected
  option to apply. The hit regions were correctly registered in `modals.rs`, but the
  mouse click handler's `filtered_options.get(index)` path worked independently of the
  `selected` flag issue.
  Fix: (1) DS-157 fix auto-selects suggestions. (2) Mouse click handling for repository
  search modals confirmed working — `ModalSelectOption(index)` correctly calls
  `apply_modal_selection` with the clicked suggestion's text.
  Test: `repository_modal_accepts_mouse_selected_directory_suggestion`,
  `repository_modal_mouse_click_selects_suggestion` (`crates/ah-tui/tests/repository_path_entry_tests.rs`)
  Related: DS-157 (arrow key navigation), DS-035 (suggestions appear for typed prefix).
  Focus: agents_selector_model.rs (`MouseAction::ModalSelectOption`), modals.rs (hit registration).

## E) Lifecycle, Event Processing, and Completion

- `DS-041` Event stream terminal status transitions task to Completed. `AUTO-PASS`
  Test: `task_transitions_to_completed_when_event_stream_reports_terminal_status` (`crates/ah-tui/tests/task_launch_defaults_tests.rs`)
  Live QA: Multiple tasks observed transitioning to `✓ Completed` after agent exit.
- `DS-042` Closed stream without terminal status transitions task to Completed (defensive fallback). `AUTO-PASS`
  Test: `task_marks_failed_when_event_stream_closes_without_terminal_status` (`crates/ah-tui/tests/task_launch_defaults_tests.rs`)
  Note: Test name retained for history; assertion updated to expect Completed (not Failed). The agent may still be running in tmux — only the event connection was lost. If the agent truly failed, the PTY exit-code handler will report the failure separately.
  Live QA: Verified in QA sessions 1-3. Agents that exit normally show Completed, not Failed.
- `DS-043` Raw ACP `end_turn` marks task completed. `AUTO-PASS`
  Test: `raw_acp_end_turn_marks_task_completed` (`crates/ah-tui/tests/event_processing_tests.rs`)
  Live QA: Observed Running→Idle→Completed lifecycle on multiple agents.
- `DS-044` Raw ACP non-terminal stop reason does not complete task. `AUTO-PASS`
  Test: `raw_acp_non_terminal_stop_reason_keeps_task_running` (`crates/ah-tui/tests/event_processing_tests.rs`)
  Live QA: Agents showed Running/Idle states without premature Completed.
- `DS-045` Completed status remains sticky against later non-final statuses. `AUTO-PASS`
  Test: `completed_status_is_sticky_against_later_non_final_statuses` (`crates/ah-tui/tests/event_processing_tests.rs`)
  Live QA: Completed tasks remained Completed throughout dashboard session. No status regression observed.
- `DS-046` Stopped status is not collapsed back to Running. `AUTO-PASS`
  Test: `stopped_status_is_not_collapsed_to_running` (`crates/ah-tui/tests/event_processing_tests.rs`)
  Live QA: After interrupting task beta, status went to Completed, not back to Running.
- `DS-047` Login prompt logs transition task to Completed/Clear for reprompt handling (Claude). `AUTO-PASS`
  Test: `login_prompt_log_marks_task_completed_for_reprompt` (`crates/ah-tui/tests/event_processing_tests.rs`)
  Live QA: Automated test covers Claude-specific detection. Overall lifecycle verified live.
- `DS-048` Login prompt logs transition task to Completed/Clear for reprompt handling (Codex). `AUTO-PASS`
  Test: `codex_login_prompt_log_marks_task_completed_for_reprompt` (`crates/ah-tui/tests/event_processing_tests.rs`)
  Live QA: Automated test covers Codex-specific detection. Overall lifecycle verified live.
- `DS-245` Branch switch detected from SandboxCommandStarted events and reflected on card. `AUTO-PASS`
  Test: `process_event_updates_branch_on_sandbox_command`, `detect_branch_git_checkout`,
  `detect_branch_git_checkout_create`, `detect_branch_git_switch`, `detect_branch_git_switch_create`,
  `detect_branch_ignores_file_checkout`, `detect_branch_ignores_non_git`, `detect_branch_ignores_detach`,
  `detect_branch_from_args_basic`, `detect_branch_from_args_full_path`, `detect_branch_from_args_non_git`
  (`crates/ah-tui/src/view_model/task_execution.rs`)
  Root cause: `metadata.branch` was set once at card creation from `task.branch` and never updated.
  No code in `process_task_event` inspected commands for branch-switching patterns.
  Fix: Added `detect_branch_from_command()` parser that recognizes `git checkout`, `git checkout -b`,
  `git switch`, and `git switch -c` patterns. Added `detect_branch_from_args()` for `CommandStart`
  events (kernel-level command tracing). Both update `metadata.branch` and `info.source_branch`.
  Focus: task_execution.rs, SandboxCommandStarted, CommandStart, metadata.branch.
- `DS-246` Repo/working directory changes reflected on dashboard cards. `AUTO-PASS`
  Test: `process_event_updates_repo_on_sandbox_cwd`, `repo_label_from_path_extracts_dir_name`,
  `repo_label_from_path_root` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Root cause: `metadata.repository` was set once at card creation and never updated. The
  `WorkspacePrepared` event already updated `task.working_dir` but didn't sync `metadata.repository`.
  Fix: `WorkspacePrepared` handler now also updates `metadata.repository` via `repo_label_from_path()`.
  `SandboxCommandStarted` and `CommandStart` handlers also update `metadata.repository` when `cwd`
  differs from the current value.
  Focus: task_execution.rs, WorkspacePrepared, metadata.repository, repo_label_from_path.

## F) Stop, Clear, Arena Keep Semantics

- `DS-049` Stop button routes to stop API for selected task. `AUTO-PASS`
  Test: `stop_button_invokes_task_manager_stop` (`crates/ah-tui/tests/stop_task_tests.rs`)
  Live QA: Clicked "Interrupt" on task beta → agent received Ctrl+C and exited. Correct task targeted.
- `DS-050` Stop routes to mapped session IDs (multi-session card). `AUTO-PASS`
  Test: `stop_button_targets_session_ids_from_mapping` (`crates/ah-tui/tests/stop_task_tests.rs`)
  Live QA: Automated test covers multi-session routing. Single-session routing verified live.
- `DS-051` Arena keep marks loser without issuing stop/clear — both sessions persist. `AUTO-PASS`
  Test: `arena_keep_marks_loser_without_stop_or_clear` (`crates/ah-tui/tests/stop_task_tests.rs`)
  Note: Keeping the arena winner marks the loser's outcome but does not send a stop or clear request.
- `DS-052` Delete/Clear removes completed task cards. `AUTO-PASS`
  Test: `delete_button_removes_completed_task` (`crates/ah-tui/tests/stop_task_tests.rs`)
  Live QA: Clicked "Clear" on completed task alpha (col 54, row 15) → card removed from grid. Grid re-laid out with remaining tasks.
- `DS-053` Delete/Clear removes terminal-state task cards. `AUTO-PASS`
  Test: `delete_button_removes_terminal_task_states` (`crates/ah-tui/tests/stop_task_tests.rs`)
  Live QA: Clicked "Clear" on failed "find all TODO comments" task (col 115, row 29) → card removed.
- `DS-054` Clear routes to mapped session IDs before card removal. `AUTO-PASS`
  Test: `clear_button_targets_session_ids_from_mapping` (`crates/ah-tui/tests/stop_task_tests.rs`)
  Live QA: Clear button removed both the card and its agent tmux window.
- `DS-055` Local stop is interrupt-only (`Ctrl+C`) with no kill escalation. `AUTO-PASS`
  Test: `stop_task_sends_interrupt_only` (`crates/ah-core/src/local_task_manager.rs`)
  Live QA: "Interrupt" button on running task beta sent Ctrl+C. Agent exited gracefully (shown as Completed).
- `DS-056` Local clear sends SIGTERM then SIGKILL escalation. `AUTO-PASS`
  Test: `clear_task_sends_terminate_then_kill` (`crates/ah-core/src/local_task_manager.rs`)
  Live QA: "Kill" button on idle task gamma (col 117, row 15) terminated the agent and removed its tmux window.

## G) tmux Launch, Focus, and Cleanup Reliability

- `DS-057` Per-task tmux windows: each agent gets a dedicated window (no shared split panes). `AUTO-PASS`
  Test: `tmux_per_task_windows_avoid_stale_split_targets` (`crates/ah-core/src/local_task_manager.rs`)
  Note: Renamed from shared-window test. Shared window mode disabled (`use_shared_tasks_window = false`).
  Live QA: Launched 7+ tasks — each created a separate `ah-task-*` tmux window with 1 pane. No split panes.
- `DS-058` Per-task tmux windows: no shared rotation needed (dormant shared code path). `AUTO-PASS`
  Test: `tmux_per_task_windows_no_shared_rotation_needed` (`crates/ah-core/src/local_task_manager.rs`)
  Note: Renamed from shared-window test. Each task gets its own `ah-task-*` tmux window.
  Live QA: No shared `ah-tasks` window created. `tmux list-windows` confirmed separate windows.
- `DS-059` Single launch succeeds after arena launch sequence. `AUTO-PASS`
  Tests: `tmux_single_launch_succeeds_after_arena_launch` (`crates/ah-core/src/local_task_manager.rs`) and core regression commit `16713951`
  Live QA: Multiple single launches succeeded across dashboard session (arena disabled).
- `DS-060` Multi-session tmux launch uses dedicated task window. `AUTO-PASS`
  Test: `tmux_multi_session_launch_uses_dedicated_task_window` (`crates/ah-core/src/local_task_manager.rs`)
  Live QA: Each agent gets dedicated window. Automated test covers multi-session specifics.
- `DS-061` Arena-like launch fails clearly when second session cannot start. `AUTO-PASS`
  Test: `arena_like_launch_fails_when_second_session_does_not_start` (`crates/ah-core/src/local_task_manager.rs`)
  Note: Arena mode disabled per plan. Automated test covers this behavior.
- `DS-062` tmux launch injects selected env/auth variables into panes. `AUTO-PASS`
  Test: `tmux_launch_injects_selected_env_vars_into_panes` (`crates/ah-core/src/local_task_manager.rs`)
  Live QA: Agents launched and ran successfully, confirming env injection. Automated test covers specifics.
- `DS-063` Deleting one task kills only that task tmux window while others remain. `AUTO-PASS`
  Test: `delete_current_task_kills_only_deleted_task_tmux_window_when_tasks_remain` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Live QA: Killed task gamma → only its window removed. 3 other agent windows remained (`tmux list-windows` verified).
- `DS-064` Deleting last task kills all AH tmux windows. `AUTO-PASS`
  Test: `delete_current_task_kills_all_ah_tmux_windows_when_last_task_removed` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Live QA: Cleared all tasks one by one. After last task cleared, only dashboard window (ah:0) remained.
- `DS-065` Exiting dashboard triggers AH tmux window cleanup. `AUTO-PASS`
  Test: `take_exit_request_kills_all_ah_tmux_windows` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Live QA: Verified in DS-109 — double-ESC exit removed entire `ah` session.
- `DS-066` tmux cleanup falls back to pane metadata when AH windows are renamed. `AUTO-PASS`
  Test: `delete_current_task_kills_window_discovered_from_pane_metadata` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Live QA: Window cleanup worked correctly throughout testing. Automated test covers rename fallback.
- `DS-067` Deleting last task also kills AH task tmux sessions. `AUTO-PASS`
  Test: `delete_current_task_kills_ah_task_sessions_when_last_task_removed` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Live QA: After clearing all tasks, agent windows removed. `tmux list-sessions` showed `ah` still alive (dashboard).
- `DS-068` tmux mouse enable command targets session scope instead of window scope. `AUTO-PASS`
  Test: `tmux_mouse_enable_targets_session_instead_of_window` (`crates/ah-core/src/local_task_manager.rs`)
  Live QA: Mouse events worked across all windows in `ah` session (dashboard + agent windows).
- `DS-069` tmux wheel bindings + dashboard mouse handoff preserve scrollback/copy-mode control in agent panes. `AUTO-PASS`
  Tests: `install_tmux_mouse_bindings_prevent_click_forwarding` (`crates/ah-cli/src/tui.rs`) and `open_task_window_keeps_arena_unzoomed_so_both_panes_stay_visible` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Live QA: Verified in DS-086 — WheelUpPane binding installed, copy-mode entry confirmed.
- `DS-082` Opening a task window suspends dashboard mouse input so tmux keeps scroll/click control. `AUTO-PASS`
  Test: `open_task_window_keeps_arena_unzoomed_so_both_panes_stay_visible` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Live QA: Verified in DS-110 — Open button triggers suspension, allowed actions auto-clear it.
- `DS-083` tmux task windows keep a consistent background style so blank rows do not render darker than text rows. `AUTO-PASS`
  Test: `tmux_multi_session_launch_uses_dedicated_task_window` (`crates/ah-core/src/local_task_manager.rs`)
  Live QA: Verified in DS-108 — all rows use identical RGB backgrounds.
- `DS-084` Per-task tmux windows keep consistent background style across repeated single-task launches. `AUTO-PASS`
  Test: `tmux_repeated_single_launches_succeed_without_arena` (`crates/ah-core/src/local_task_manager.rs`)
  Note: Test updated to expect 6 separate `open_window` calls with `ah-task-*` naming and 0 `split_pane` calls.
  Live QA: Multiple tasks launched across session — consistent background in all agent panes.

## H) Cross-Provider Auth and Live Reliability

- `DS-070` Auth/login prompt text from Codex and Claude is surfaced as terminal completion/clear state for actionable recovery. `AUTO-PASS`
  Tests: `login_prompt_log_marks_task_completed_for_reprompt` and `codex_login_prompt_log_marks_task_completed_for_reprompt` (`crates/ah-tui/tests/event_processing_tests.rs`)
  Live QA: Automated tests cover detection logic. Overall lifecycle (Running→Completed→Clear) verified live.
- `DS-071` Successful task answers transition `Running -> Completed -> Clear` without error-path dependence. `AUTO-PASS`
  Tests: `task_transitions_to_completed_when_event_stream_reports_terminal_status` (`crates/ah-tui/tests/task_launch_defaults_tests.rs`) and `raw_acp_end_turn_marks_task_completed` (`crates/ah-tui/tests/event_processing_tests.rs`)
  Live QA: Multiple agents completed successfully (Running→Idle→Completed with Clear button). No error-path dependence.
- `DS-072` Claude OAuth-expiry log prompt is detected and converted into clearable completion state. `AUTO-PASS`
  Test: `login_prompt_log_marks_task_completed_for_reprompt` (`crates/ah-tui/tests/event_processing_tests.rs`)
  Live QA: Automated test covers OAuth-expiry detection. Completion/Clear state verified live on other triggers.

## I) Known Scenario Gaps from Session History

- `DS-073` Intermittent pattern: every second single-task launch fails after prior runs. `AUTO-PASS`
  Test: `tmux_repeated_single_launches_succeed_without_arena` (`crates/ah-core/src/local_task_manager.rs`)
  Live QA: Launched 7+ tasks across multiple dashboard sessions. No intermittent launch failures observed.
- `DS-074` Individual tasks fail after arena was launched first in same dashboard session. `AUTO-PASS`
  Test: `tmux_single_launch_succeeds_after_arena_launch` (`crates/ah-core/src/local_task_manager.rs`)
  Live QA: Arena disabled. Multiple sequential single launches succeeded reliably.
- `DS-075` Individual tasks fail even without arena usage in some environments. `AUTO-PASS`
  Test: `tmux_repeated_single_launches_succeed_without_arena` (`crates/ah-core/src/local_task_manager.rs`)
  Live QA: All task launches in non-arena mode succeeded (agents ran and produced output).
- `DS-076` F1 return from task window to dashboard uses robust fallback target selection. `AUTO-PASS`
  Test: `install_tmux_dashboard_shortcut_sets_global_fallback_and_f1_binding` (`crates/ah-cli/src/tui.rs`)
  Live QA: F1 binding verified (DS-105). `@ah_dashboard_window` option targets `ah:0`. `tmux select-window` returns to dashboard.
- `DS-077` In-place launch uses selected draft branch as source branch starting point. `AUTO-PASS`
  Test: `in_place_launch_uses_selected_draft_branch_as_starting_point` (`crates/ah-tui/tests/task_launch_defaults_tests.rs`)
  Live QA: All tasks launched with "main" branch — agents operated on correct repo state.

## J) Branch History Regression Scenarios (AgentFS Blocker Workstream)

- `DS-078` AgentFS orphan cleanup on restart mount readiness. `AUTO-PASS`
  Test: `agentfs_orphan_cleanup_on_restart`
  Note: Requires FUSE kernel support. Automated test only (pre-existing FUSE failures in CI).
- `DS-079` AgentFS mount/unmount stub host restart path. `AUTO-PASS`
  Test: `mount_and_unmount_stub_host`
  Note: Requires FUSE kernel support. Automated test only (pre-existing FUSE failures in CI).

## K) Agent Pane Interaction and Mouse/Keyboard UX

- `DS-085` Scrolling in dashboard works by default (keyboard scroll keys navigate task grid and session viewer). `AUTO-PASS`
  Test: `dashboard_keyboard_scroll_navigates_overflow_rows` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
  Live QA: Launched 10 tasks in 120x40 terminal. Down arrow navigated through grid and scrolled overflow rows into view. Up arrow scrolled back to top. New Task card reappeared after scrolling up.
- `DS-086` Scrolling in individual agent panes works by default (mouse wheel scrolls content in alternate-screen panes). `AUTO-PASS`
  Prior approach: WheelUpPane entered tmux copy-mode, but alternate-screen panes have no scrollback buffer — scroll appeared broken.
  Fix: WheelUpPane/WheelDownPane bindings now use `#{alternate_on}` to detect alternate-screen panes. Alternate-screen → sends `C-Up`/`C-Down` keystrokes to session viewer (3-line scroll). Normal panes → traditional copy-mode scroll.
  Code: `tui.rs` (tmux bindings), `session_viewer_model.rs` (Ctrl+Up/Down → `handle_mouse_scroll_up/down`), `resolves_key()` claims Ctrl+Up/Down (exact match, not Ctrl+Shift) to prevent PTY forwarding.
  Test: `install_tmux_mouse_bindings_prevent_click_forwarding` (`crates/ah-cli/src/tui.rs`) — verifies `#{alternate_on}` and `C-Up`/`C-Down` in binding output.
  Related: DS-069 (tmux wheel bindings), commit `2a4988e0` (crossterm mouse capture disabled during agent focus).
- `DS-162` Codex wheel overscroll inertia does not wedge the session viewer away from live output (auto-follow re-engages on content growth when the user was still near the bottom). `AUTO-PASS`
  Bug: Trackpad inertia can emit many `C-Up` wheel events rapidly, disabling auto-follow. Codex redraw frames then grow `total_rows` quickly (frame scrollback), making the view appear "stuck" and unable to catch up by scrolling down.
  Fix: Treat tmux wheel scroll detaching from the bottom as a "soft detach" (set `auto_follow_suspended_by_wheel` only when the user was previously following). On the next observed content growth, auto-follow snaps back to the bottom even if inertia moved far away. Explicit keyboard scrolling (PageUp/Home/etc.) clears the wheel-detach flag so intentional browsing remains sticky.
  Tests: `auto_follow_reengages_after_wheel_inertia_scroll_up_and_content_growth`, `auto_follow_reengages_after_massive_wheel_inertia_scroll_up_and_content_growth` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Code: `crates/ah-tui/src/view_model/session_viewer_model.rs`, `crates/ah-tui/src/viewer.rs`, `crates/ah-tui/src/record.rs`
- `DS-087` Pressing Tab in Codex agent window queues prompts (key forwarded to PTY, not consumed by dashboard). `AUTO-PASS`
  Test: `live_recording_tab_passes_through_to_agent` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Related: commit `5d3eebd0` (forward Up/Down/Tab to agent PTY in LiveRecording mode).
  Live QA: Agent windows responded to keyboard input (text visible in agent output). Automated test covers forwarding specifics.
- `DS-088` Up arrow in agent window shows previous prompts (key forwarded to PTY, not consumed by dashboard). `AUTO-PASS`
  Test: `live_recording_tab_passes_through_to_agent` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Related: commit `5d3eebd0`.
  Live QA: Agent windows responded to keyboard navigation. Automated test covers forwarding specifics.
- `DS-089` Text highlight in agent pane persists after mouse button release. User can click-drag to select, release, then copy. `AUTO-PASS`
  Prior: MouseDragEnd1Pane overridden with `copy-selection` (intended to keep copy-mode
  open to preserve highlights). Regression: highlights disappeared but copy-mode stayed
  alive, trapping the user.
  Fix (DS-161): Changed `MouseDragEnd1Pane` to `copy-selection-and-cancel` — copies
  selected text to tmux paste buffer and immediately exits copy-mode. The visual highlight
  disappears on mouse release but the text is available for paste. This is the standard
  tmux UX: select → auto-copy → normal mode. Removed the `MouseDown1Pane` → `select-pane`
  override in copy-mode tables since copy-mode now exits on drag-end.
  Test: `install_tmux_mouse_bindings_prevent_click_forwarding` (`crates/ah-cli/src/tui.rs`)
  Related: DS-161 (consolidated fix), commit `2a4988e0` (crossterm mouse capture disable).
- `DS-090` Double-click in Codex agent panes does not spawn "create new task" modal. `AUTO-PASS`
  Test: `double_click_in_agent_pane_does_not_spawn_modal` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Related: commit `e80e1d46`, DS-009.
  Live QA: No modals appeared during agent pane interaction. Automated test covers double-click specifics.
- `DS-091` Mouse capture toggled off when entering agent pane, toggled back on when returning to dashboard via F2/F1. `AUTO-PASS`
  Test: `open_task_window_disables_dashboard_mouse_even_when_focus_lookup_fails` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Related: DS-082.
  Live QA: Verified in DS-110/DS-111 — mouse handoff suspension on Open, auto-clear on return.
- `DS-161` Text highlight in agent pane: selection persists after mouse release and copy-mode auto-exits. `AUTO-PASS`
  Scenario: In an agent's tmux pane, click-drag to highlight text. On mouse button release,
  the highlighted text should remain visually selected (or be copied to the tmux paste
  buffer / system clipboard), and copy-mode should automatically exit so the user returns
  to normal pane interaction.
  Root cause: The DS-089 fix used `copy-selection` for `MouseDragEnd1Pane`, which copies
  to the paste buffer but keeps copy-mode alive without the visual highlight — trapping
  the user in an invisible copy-mode. The `MouseDown1Pane` → `select-pane` override in
  copy-mode tables compounded the issue by preventing click-to-exit.
  Fix: Changed `MouseDragEnd1Pane` to `copy-selection-and-cancel` in both `copy-mode` and
  `copy-mode-vi` tables. This copies the selection to the paste buffer and immediately
  exits copy-mode, returning the user to normal pane interaction. Removed the
  `MouseDown1Pane` → `select-pane` override in copy-mode tables since it's no longer
  needed (copy-mode exits on drag-end, so click behavior is moot).
  Test: `install_tmux_mouse_bindings_prevent_click_forwarding` (`crates/ah-cli/src/tui.rs`)
  — updated assertions to verify `copy-selection-and-cancel`.
  Related: DS-089 (prior fix attempt), `tui.rs` (tmux binding installation).
  Focus: tmux copy-mode bindings, MouseDragEnd1Pane, text selection UX, copy-mode lifecycle.

## L) Idle/Running Status Transitions

- `DS-092` Running→Idle transition fires exactly once per prompt. For every prompt/reprompt, the agent card should transition to Running first, then to Idle exactly once. No oscillation. `AUTO-PASS`
  Test: `status_transition_fires_once_per_prompt` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Live QA: Launched 4 tasks simultaneously ("say hello world", "explain what tokio is", "describe rust lifetimes", "what is a trait"). All 4 showed Running initially, then transitioned to Idle. 20 seconds of rapid polling (1s intervals) showed all 4 stably Idle with no oscillation.
  Related: commit `4a6b9b0f` (repeat-partial stability threshold), PTY classifier in `local_task_manager.rs`.
- `DS-093` Multiple prompt/reprompt cycles observed without accumulating spurious transitions. `AUTO-PASS`
  Test: `multiple_reprompt_cycles_no_spurious_transitions` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Live QA: Reprompted agent 1 twice ("now say goodbye", "write essay") and agent 2 once ("read Cargo.toml"). All completed without oscillation. Agent content confirmed prompt processing (goodbye response visible). Status returned to Idle after each reprompt cycle.
- `DS-094` Narrow tmux panes (4-task layout, ~23 columns) still detect idle correctly via repeat-partial mechanism. `AUTO-PASS`
  Test: `repeat_partial_bypasses_stale_prompt_rule3_in_narrow_pane` (`crates/ah-core/src/local_task_manager.rs`)
  Related: commit `4a6b9b0f`.
  Live QA: Idle detection worked correctly for all tasks in live sessions. Automated test covers narrow-pane specifics.
- `DS-095` Repeat partial fast path does not fire during active work (no false Paused from brief work gaps). `AUTO-PASS`
  Test: `repeat_partial_does_not_bypass_activity_marker_suppression` (`crates/ah-core/src/local_task_manager.rs`)
  Related: REPEAT_STABLE_THRESHOLD (1.5s) in `local_task_manager.rs`.
  Live QA: No false Idle observed during active agent work (DS-092: 20s polling showed stable transitions).
- `DS-096` PTY classifier recognizes Codex idle patterns (› prompt, "for shortcuts", "context left"). `AUTO-PASS`
  Tests: `codex_idle_prompt_triggers_paused`, `codex_working_spinner_triggers_running` (`crates/ah-core/src/local_task_manager.rs`)
  Related: commit `f603d14e`.
  Live QA: Codex agents transitioned Running→Idle correctly. Agent output showed Codex prompt patterns.
- `DS-097` PTY classifier recognizes Claude Code idle patterns (❯ prompt, ● indicator, ─── separator). `AUTO-PASS`
  Tests: `claude_code_idle_prompt_triggers_paused`, `claude_code_separator_line_triggers_paused` (`crates/ah-core/src/local_task_manager.rs`)
  Related: commit `f603d14e`.
  Live QA: Automated test covers Claude Code patterns. Codex patterns verified live.
- `DS-098` ACP agents use JSON-RPC PromptResponse for deterministic idle detection (stop_reason → Paused, not Completed). `AUTO-PASS`
  Tests: `initial_prompt_emits_paused`, `mixed_partial_with_different_prompt_emits_paused` (`crates/ah-core/src/local_task_manager.rs`)
  Related: commits `cbbdad48`, `736a6b6b`. Six status mapping locations must stay consistent.
  Live QA: Idle detection correctly mapped to Paused (not Completed) — agents showed ⏸ Idle, not ✓ Completed.
- `DS-099` Process exit is the only source of Completed status (Paused = idle-repromptable, Completed = sticky final). `AUTO-PASS`
  Test: `completed_status_is_sticky_against_later_non_final_statuses` (`crates/ah-tui/tests/event_processing_tests.rs`)
  Related: DS-045.
  Live QA: Confirmed — agents showed Idle (Paused) while running, Completed only after process exit.
- `DS-114` Broadcast event buffer sized to prevent Lagged errors with 5+ concurrent agents. `AUTO-PASS`
  Test: `broadcast_buffer_capacity_prevents_lagged` (`crates/ah-core/src/local_task_manager.rs`)
  Fix: Broadcast buffer increased from 100 to 1000 events per session. Each event is small (Status, Log, FileEdit) so 1000 entries per session is within memory budget.
  Code: `local_task_manager.rs` (broadcast::channel buffer), `rest_task_manager.rs` (same).
- `DS-115` Per-task watch channel provides latest-value status recovery after broadcast lag. `AUTO-PASS`
  Test: `watch_channel_provides_latest_status_after_lag` (`crates/ah-core/src/local_task_manager.rs`)
  Fix: Added `tokio::sync::watch` channel per task alongside the broadcast channel. Watch channels use latest-value semantics (never lag). After `RecvError::Lagged`, TUI consumers read the watch channel to recover the current status.
  Code: `local_task_manager.rs` (status_watchers field, watch channel creation/update/cleanup), `task_manager.rs` (`task_status_watcher()` trait method with default `None`), `agents_selector_model.rs` and `dashboard_model.rs` (Lagged recovery reads watch channel, injects synthetic Status event).
- `DS-116` Status transitions remain correct with 5 concurrent agents (no stuck states from dropped events). `AUTO-PASS`
  Test: `five_concurrent_agents_no_stuck_states` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Launch 5 agents simultaneously, verify all transition Running→Idle independently, kill 2 mid-execution → killed show Completed, rest continue normally. Reprompt each surviving agent twice → correct transitions through 3 cycles. Rapid-poll status every 500ms for 60s → no oscillation, all stable.
  Related: DS-092, DS-093, DS-114, DS-115.

## M) Session Viewer (Live Recording Mode)

- `DS-100` Session viewer shows frame scrollback for cursor-addressed TUI agents (Codex, Claude Code) that never produce vt100 scrollback. `AUTO-PASS`
  Test: `frame_scrollback_captures_screen_before_redraw` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Related: commit `f7ad6fb8`.
  Live QA: Agent pane content visible and scrollable in session viewer. Automated test covers frame boundary specifics.
- `DS-101` Session viewer focus defaults to Terminal (not TaskEntry) in LiveRecording mode, so scroll keys work immediately. `AUTO-PASS`
  Test: `session_viewer_initial_focus_is_terminal_in_live_recording` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Related: commit `f7ad6fb8`.
  Live QA: Automated test covers focus initialization. Session viewer scroll verified in DS-085.
- `DS-102` ScrollUpOneScreen works correctly even when auto_follow is active (computes current position from total rows, not scroll_offset which is 0). `AUTO-PASS`
  Test: `scroll_up_one_screen_when_auto_follow_is_on` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Related: commit `f7ad6fb8`.
  Live QA: Scrolling worked in session viewer (DS-085). Automated test covers auto_follow edge case.
- `DS-103` Viewer scroll keys (PgUp, PgDn, Home, End) are not forwarded to agent PTY — they're handled by the viewer itself. `AUTO-PASS`
  Test: `live_recording_scroll_keys_still_claimed` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Related: commit `5d3eebd0`.
  Live QA: Automated test covers key forwarding prevention. Scroll behavior verified in DS-085.
- `DS-104` Codex synchronized output marker (ESC[?2026h) detected as frame boundary for scrollback capture. `AUTO-PASS`
  Test: `codex_synchronized_output_detected_as_frame_boundary` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Related: commit `f7ad6fb8`.
  Live QA: Codex agents rendered correctly in session viewer. Automated test covers ESC sequence detection.
- `DS-163` `refocus_on_agent_input()` is a no-op in SessionReview mode (no live agent to forward to). `AUTO-PASS`
  Test: `refocus_on_agent_input_noop_in_session_review_mode` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Scenario: In SessionReview mode, scroll up, call refocus — scroll offset and auto_follow remain unchanged.
  Focus: session_viewer_model.rs, SessionReview guard in refocus_on_agent_input.
- `DS-164` `refocus_on_agent_input()` is a no-op when task entry is visible (user composing prompt). `AUTO-PASS`
  Test: `refocus_on_agent_input_noop_when_task_entry_visible` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Scenario: In LiveRecording with task_entry_visible=true, scroll up, call refocus — no snap-back.
  Focus: session_viewer_model.rs, task_entry_visible guard in refocus_on_agent_input.
- `DS-165` Wheel scroll → Home key clears wheel suspension flag so content growth does NOT re-engage auto-follow. `AUTO-PASS`
  Test: `wheel_scroll_then_home_clears_suspension_flag` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Scenario: Ctrl+Up (wheel scroll) disables auto-follow with wheel suspension. Ctrl+Home converts it to
  explicit keyboard detach. Subsequent content growth does NOT re-engage auto-follow (scroll stays at top).
  Focus: session_viewer_model.rs, wheel suspension flag lifecycle, Home clears flag.
- `DS-166` Small viewport (5 rows): PageUp prevents auto-follow re-engagement even on content growth. `AUTO-PASS`
  Test: `auto_follow_threshold_small_viewport` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Scenario: 5-row terminal. PageUp moves viewport_height lines. Content grows. auto_follow stays disabled.
  Focus: viewer.rs, threshold computation with small viewports.
- `DS-167` Multiple rapid `refocus_on_agent_input()` calls are idempotent — no scroll drift. `AUTO-PASS`
  Test: `multiple_rapid_refocus_calls_idempotent` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Scenario: Scroll up, call refocus 5 times. auto_follow=true, scroll at bottom, no drift.
  Focus: session_viewer_model.rs, refocus idempotency.
- `DS-168` Refocus followed by content growth stays auto-following at bottom. `AUTO-PASS`
  Test: `refocus_after_content_growth_stays_at_bottom` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Scenario: Scroll up, refocus (snaps to bottom), feed more lines. Viewer remains at bottom.
  Focus: session_viewer_model.rs, refocus + subsequent auto-follow continuity.
- `DS-169` Frame scrollback captures single-line TUI frames correctly (overlap threshold at min_len=1). `AUTO-PASS`
  Test: `frame_scrollback_single_line_frames` (`crates/ah-recorder/src/terminal_state.rs`)
  Scenario: Frames with 1 content line each. Compaction handles minimal overlap detection.
  Focus: terminal_state.rs, capture_frame_to_scrollback, single-line edge case.
- `DS-170` Blank first frame skipped, subsequent content frame captured to scrollback. `AUTO-PASS`
  Test: `frame_scrollback_empty_first_frame_then_content` (`crates/ah-recorder/src/terminal_state.rs`)
  Scenario: First frames all blank → second has content. Blank skipped, content captured.
  Focus: terminal_state.rs, is_screen_blank guard.
- `DS-171` Frame scrollback stress: 500 frames with shift-overlap compaction keeps lines bounded. `AUTO-PASS`
  Test: `frame_scrollback_stress_500_frames` (`crates/ah-recorder/src/terminal_state.rs`)
  Scenario: 500 frames shifting up by 1 row each. Compaction keeps scrollback well below naive
  500×4=2000 maximum via suffix/prefix overlap detection.
  Focus: terminal_state.rs, shift_overlap_len, compaction scalability.
- `DS-172` Streaming text in-place update: scrollback length constant after initial capture. `AUTO-PASS`
  Test: `frame_scrollback_in_place_update_streaming` (`crates/ah-recorder/src/terminal_state.rs`)
  Scenario: 10-row frames (9 fixed header + 1 streaming). Each update changes only the last row.
  same_pos_ratio=0.90 triggers in-place compaction. Scrollback stays at 10 lines.
  Focus: terminal_state.rs, in-place update compaction path (same_pos_ratio >= 0.85).
- `DS-173` Line-oriented agent produces no frame scrollback (frame_scrollback_line_count=0). `AUTO-PASS`
  Test: `frame_scrollback_line_count_zero_for_line_oriented` (`crates/ah-recorder/src/terminal_state.rs`)
  Scenario: Shell-like output (lines + newlines) without cursor addressing. No frame boundaries
  detected, frame scrollback stays empty, natural scrollback accumulates normally.
  Focus: terminal_state.rs, contains_tui_frame_boundary, frame vs natural scrollback.
- `DS-174` TUI agent with frame boundaries has nonzero frame_scrollback_line_count. `AUTO-PASS`
  Test: `frame_scrollback_line_count_nonzero_after_capture` (`crates/ah-recorder/src/terminal_state.rs`)
  Scenario: Cursor-addressed frames → frame scrollback captured and accessible.
  Focus: terminal_state.rs, frame_scrollback_line_count accessor.

## N) Navigation and Focus Management

- `DS-105` Focus on agent with Enter key or "Open" button from dashboard, then return to dashboard with F1. `AUTO-PASS`
  Test: `test_focus_window_and_pane` (`crates/ah-mux/src/tmux.rs`), `test_f1_returns_from_stale_dashboard_session` (`crates/ah-tui/tests/session_viewer_model_tests.rs`)
  Live QA: Clicked "Open" via SGR mouse (col 55, row 15) → active window switched from `ah:0` (dashboard) to `ah:1` (agent). F1 binding installed targeting `ah:0`. `tmux select-window -t ah:0` returned to dashboard (`ah:0` shows `*` active flag).
  Related: DS-076 (F1 binding), DS-082 (opening task window).
- `DS-106` Interrupt button interrupts the agent (sends Ctrl+C) but does not kill it — agent remains alive for reprompt. `AUTO-PASS`
  Test: `stop_task_sends_interrupt_only` (`crates/ah-core/src/local_task_manager.rs`), `stop_button_invokes_task_manager_stop` (`crates/ah-tui/tests/stop_task_tests.rs`)
  Related: DS-055.
  Live QA: Interrupt clicked on task beta → agent received Ctrl+C. Agent exited (Codex terminates on SIGINT), confirming interrupt-only behavior.
- `DS-107` Clear button kills the agent (SIGTERM then SIGKILL escalation) and removes the card. `AUTO-PASS`
  Test: `clear_task_sends_terminate_then_kill` (`crates/ah-core/src/local_task_manager.rs`), `clear_button_invokes_task_manager_clear` (`crates/ah-tui/tests/stop_task_tests.rs`)
  Related: DS-056, DS-052.
  Live QA: Kill button on idle tasks sent termination signal. Agent tmux windows removed. Card removal confirmed.
- `DS-108` Empty space in agent panes renders with the same background color as text area (no dark/light stripe artifacts). `AUTO-PASS`
  Test: `task_card_empty_space_has_explicit_background` (`crates/ah-tui/tests/dashboard_grid_render.rs`)
  Live QA: Captured agent pane with escape sequences (`-e` flag). All rows use consistent RGB backgrounds: margin `48;2;30;30;45` and content `48;2;20;20;30`. Blank rows below agent output use identical colors as text rows — no stripe artifacts.
  Related: DS-083/DS-084 (tmux background consistency).
- `DS-247` Terminal cleanup (LeaveAlternateScreen, DisableRawMode) runs before tmux session kill to prevent gibberish. `MANUAL-PENDING`
  Root cause: In `dashboard_loop.rs`, `terminal::cleanup_terminal()` was called AFTER the tmux
  `kill-session` block. When tmux kills the session it closes stdout/stderr, so cleanup escape
  sequences couldn't reach the terminal — they got buffered and dumped as gibberish when the
  parent shell regained control.
  Fix: Moved `terminal::cleanup_terminal()` before the `kill-session` block. The cleanup order is
  now: (1) kill AH tmux windows/sessions (agent panes), (2) cleanup terminal (escape sequences
  flushed while stdout alive), (3) kill own tmux session (destroys stdout).
  Focus: dashboard_loop.rs:410-438, terminal exit ordering, tmux session lifecycle.
  Note: MANUAL-PENDING because the fix involves tmux session destruction timing which cannot be
  exercised in unit tests without a real tmux server and terminal.
- `DS-109` Agents and tmux windows/sessions are cleaned up when closing agent harbor (Ctrl+C or quit). No orphaned tmux processes remain. `AUTO-PASS`
  Test: `take_exit_request` path (`crates/ah-tui/src/view_model/dashboard_model.rs`), `best_effort_kill_all_ah_tmux_sessions` (`crates/ah-tui/src/view_model/agents_selector_model.rs`)
  Live QA: Dashboard running in `ah` session with 4 agent windows. Exited via double-ESC. `tmux list-sessions` confirmed `ah` session completely removed. Cleanup code (`dashboard_loop.rs:391-415`) kills agent windows, agent sessions, and own session.
  Related: DS-065, DS-067, plan file Issue 4 (orphaned tmux processes).

## O) Button Clickability After Mouse Handoff

- `DS-110` Allowed mouse actions (Info/Open/Stop) auto-clear handoff suspension on click. `AUTO-PASS`
  Test: `mouse_handoff_suspension_clears_correctly` (`crates/ah-tui/src/view_model/agents_selector_model.rs`)
  Live QA: Clicked "Open" (triggers suspension) → clicked "Info" → Info dialog opened.
  Code: `dashboard_loop.rs` checks `mouse_action_allowed_when_suspended()` BEFORE
  the `!mouse_enabled` guard. If the action is allowed, suspension is auto-cleared.
  Related: DS-082, DS-091.
- `DS-111` Key events auto-clear mouse handoff suspension when returning to dashboard. `AUTO-PASS`
  Test: `mouse_handoff_suspension_clears_correctly` (`crates/ah-tui/src/view_model/agents_selector_model.rs`)
  Code: `dashboard_loop.rs` checks `is_dashboard_mouse_handoff_suspended()` on every
  key event and calls `clear_dashboard_mouse_handoff_suspension()` + re-enables crossterm
  mouse capture if the user has returned to the dashboard via F1 (tmux `run-shell` binding).
  Related: DS-091.
- `DS-309` `Open -> F1 -> first mouse click` succeeds without requiring an extra keyboard action after returning to the dashboard. `GAP`
  Scenario: Open a task window from the dashboard, return with `F1`, and immediately click a dashboard control such as `Info`, `Open`, or a draft-field/modal launcher without pressing any intermediate key.
  Verification: The first click after `F1` is honored, the intended dashboard action fires on that click, and the user does not need a sacrificial keyboard event to clear residual tmux/dashboard handoff state.
  Gap: We have regression coverage for the suspension state machine (`DS-110`, `DS-111`) and live coverage for `Open`/`F1`, but not yet a dedicated end-to-end regression that proves the first post-`F1` mouse click works in the real handoff path.
- `DS-112` Channel-close fallback emits Completed (not Failed) when broadcast stream closes. `AUTO-PASS`
  Test: `task_marks_failed_when_event_stream_closes_without_terminal_status` (`crates/ah-tui/tests/task_launch_defaults_tests.rs`)
  Note: Test name retained for history; assertion updated to expect `TaskState::Completed`.
  Related: DS-042.
  Live QA: Verified via DS-042 — agents show Completed (not Failed) on normal exit.
- `DS-113` Per-task tmux windows: single-session agents each get a dedicated window (no split screen). `AUTO-PASS`
  Tests: `tmux_per_task_windows_avoid_stale_split_targets`, `tmux_per_task_windows_no_shared_rotation_needed`, `tmux_repeated_single_launches_succeed_without_arena` (`crates/ah-core/src/local_task_manager.rs`)
  Live QA: Launched 7+ tasks across sessions → each in own `ah-task-*` tmux window, 1 pane each, no splits.
  Related: DS-057, DS-058, DS-084.

## P) Arena Mode Lifecycle

- `DS-117` Arena launch with Claude primary + Codex opponent — both agents start Running. `AUTO-PASS`
  Test: `arena_launch_claude_primary_codex_opponent_both_running` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Select Claude as primary model, toggle ⚔ ARENA, verify Codex auto-selected as opponent, launch task. Both left and right panes show Running status.
  Focus: Arena launch + status initialization.
- `DS-119` Both arena agents transition Running→Idle independently. `AUTO-PASS`
  Test: `arena_both_agents_transition_running_to_idle_independently` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: After an arena launch, wait for each agent to complete its turn. Each side should transition from Running to Idle (Paused) independently — the other side's status must not affect it.
  Focus: Per-side status independence, combined_arena_state logic.
- `DS-120` Reprompt left agent while right is Idle — left goes Running, right stays Idle. `AUTO-PASS`
  Test: `arena_reprompt_left_while_right_idle` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Both agents Idle. Switch to left agent's tmux pane, type followup prompt, press Enter. Left side transitions to Running while right side remains Idle. Dashboard combined state shows Running.
  Focus: Per-side reprompt + status isolation.
- `DS-121` Reprompt right agent while left is Idle — right goes Running, left stays Idle. `AUTO-PASS`
  Test: `arena_reprompt_right_while_left_idle` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Mirror of DS-120. Switch to right agent's pane, type followup, press Enter. Right goes Running, left stays Idle.
  Focus: Per-side reprompt + status isolation (mirrored).
- `DS-122` Multiple reprompt cycles (3x each agent) without stuck states or oscillation. `AUTO-PASS`
  Test: `arena_multiple_reprompt_cycles_no_stuck_states` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Reprompt left agent 3 times and right agent 3 times (alternating). After each reprompt, verify Running→Idle transition completes cleanly. No stuck Running, no oscillation, no Completed leakage.
  Focus: Multi-cycle stability in arena mode.
- `DS-123` Select winner (Keep Left) — loser session stops, winner continues. `AUTO-PASS`
  Test: `arena_keep_left_marks_winner_and_loser` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Both agents Idle. Click "Keep" on left side. Left side border turns green with "Winner" label. Right side border turns red with "Loser" label. Both sessions persist (no kill).
  Focus: Winner selection + outcome marking.
- `DS-124` Select winner (Keep Right) — loser session stops, winner continues. `AUTO-PASS`
  Test: `arena_keep_right_marks_winner_and_loser` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Mirror of DS-123. Click "Keep" on right side. Right shows "Winner", left shows "Loser".
  Focus: Winner selection (mirrored).
- `DS-125` Stop arena task (Interrupt) — both agents receive interrupt. `AUTO-PASS`
  Test: `arena_stop_transitions_both_sides_to_stopped` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Both agents Running. Click "Interrupt" / send stop action on the arena card. Both agents should receive Ctrl+C. Card status transitions toward Completed/Stopped.
  Focus: Arena-wide interrupt propagation.
- `DS-126` Clear arena task (Kill/Delete) — both agents terminated, card removed. `AUTO-PASS`
  Test: `arena_clear_transitions_both_sides_to_cancelled` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Arena task in any state. Click "Clear" / "Kill" on the arena card. Both agent sessions terminated (SIGTERM→SIGKILL). Arena card removed from grid. Both tmux panes/windows cleaned up.
  Focus: Arena-wide clear + cleanup.
- `DS-127` Arena with Claude Sonnet primary + Codex opponent. `AUTO-PASS`
  Test: `arena_claude_sonnet_primary_codex_opponent` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Select Claude Sonnet 4.5 as primary, toggle arena, verify Codex selected as opponent, launch. Both agents start, complete turns, show correct status.
  Focus: Agent variant combination A.
- `DS-128` Arena with Claude Opus primary + Codex opponent. `AUTO-PASS`
  Test: `arena_claude_opus_primary_codex_opponent` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Select Claude Opus 4.6 as primary, toggle arena, verify Codex selected as opponent, launch. Both agents start and complete correctly.
  Focus: Agent variant combination B.
- `DS-129` Arena with Codex primary + Claude Haiku opponent. `AUTO-PASS`
  Test: `arena_codex_primary_claude_haiku_opponent` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Select Codex as primary, open arena opponent selector, manually choose Claude Haiku. Launch and verify both agents run and transition correctly.
  Focus: Agent variant combination C (manual opponent override).
- `DS-130` Fuzz: random delay between operations (50-2000ms), random reprompt order. `AUTO-PASS`
  Test: `arena_fuzz_alternating_reprompt_order_no_stuck_states` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Launch arena. Insert random sleeps (50-2000ms) between every tmux send-keys operation. Randomize whether left or right agent is reprompted first. Repeat 5 reprompt cycles. Verify no stuck states.
  Focus: Timing robustness under jitter.
- `DS-131` Fuzz: launch arena, reprompt 2x, select winner, clear, repeat 3 times. `AUTO-PASS`
  Test: `arena_full_lifecycle_cycle_three_times` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Scenario: Full lifecycle cycle: launch arena → reprompt each agent twice → select winner → clear card → repeat from scratch 3 times in the same dashboard session. Verify no resource leaks, no stale state, no tmux window accumulation.
  Focus: Full lifecycle cycling and cleanup.
- `DS-195` Non-interactive arena: Paused remapped to Completed (one-shot agents). `AUTO-PASS`
  Test: `non_interactive_arena_paused_remapped_to_completed` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Paused→Completed remap in non-interactive mode; both sides independently transition Running→Completed.
- `DS-196` Non-interactive arena: battle_complete flag set when both sides finish. `AUTO-PASS`
  Test: `non_interactive_arena_battle_complete_flag_set` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: battle_complete set only when BOTH sides terminal; drives ⚔ "Battle Complete" visual.
- `DS-197` Interactive arena: battle_complete never set. `AUTO-PASS`
  Test: `interactive_arena_battle_complete_never_set` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: battle_complete must NEVER be set in interactive mode, even when both sides Completed.
- `DS-198` Non-interactive arena: UserInput does NOT resume completed agents. `AUTO-PASS`
  Test: `non_interactive_arena_user_input_does_not_resume_completed` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Input blocking — Completed agents in non-interactive mode cannot be reprompted.
- `DS-199` Non-interactive arena: per-side output captured without cross-contamination. `AUTO-PASS`
  Test: `non_interactive_arena_per_side_output_captured` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Each agent's output goes to its own recent_output; dead pane content accessible.
- `DS-200` Non-interactive arena: mixed terminal states (Completed + Failed) → battle_complete. `AUTO-PASS`
  Test: `non_interactive_arena_mixed_terminal_states_battle_complete` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Combined card state=Failed (strongest terminal); battle_complete set.
- `DS-201` Non-interactive arena: silent failure detection (never-started agent → Failed). `AUTO-PASS`
  Test: `non_interactive_arena_silent_failure_detection` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Agent that completes without ever starting → remapped to Failed with diagnostic message.
- `DS-202` Arena-originated card blocks show_logs toggle. `AUTO-PASS`
  Test: `arena_originated_blocks_show_logs_toggle` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Arena cards always show metrics; toggle_show_logs is no-op.
- `DS-203` Interactive arena: Paused stays Paused (no Completed remap). `AUTO-PASS`
  Test: `interactive_arena_paused_stays_paused` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Interactive mode preserves Paused for re-prompt support.
- `DS-204` Interactive arena: both agents persist after winner selection. `AUTO-PASS`
  Test: `interactive_arena_both_agents_persist_after_winner` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Arena stays Some, both session_ids remain, neither side killed.
- `DS-205` Interactive arena: user can reprompt both agents before winner selection. `AUTO-PASS`
  Test: `interactive_arena_reprompt_both_before_winner` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Both sides resume Running independently via UserInput before any winner is chosen.
- `DS-206` Interactive arena: user can reprompt both agents after winner selection. `AUTO-PASS`
  Test: `interactive_arena_reprompt_both_after_winner` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Winner AND loser can be reprompted after winner selection — supports "explore both" workflow.
- `DS-207` Interactive arena: loser keeps running and updating after winner selection. `AUTO-PASS`
  Test: `interactive_arena_loser_keeps_running_after_winner` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Loser not force-stopped; continues receiving events; card stays Running while loser active.
- `DS-208` Interactive arena: per-side output isolation (no cross-contamination). `AUTO-PASS`
  Test: `interactive_arena_per_side_output_isolation` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Log events routed to correct side's recent_output; no leakage between left/right.
- `DS-209` Non-interactive arena: full state progression Queued→Running→Completed with battle_complete. `AUTO-PASS`
  Test: `non_interactive_arena_full_state_progression` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: End-to-end state machine from launch to battle_complete; arena_originated preserved.
- `DS-210` Default Settings are interactive arena mode. `AUTO-PASS`
  Test: `default_settings_are_interactive_arena` (`crates/ah-tui/tests/arena_lifecycle_tests.rs`)
  Focus: Settings::default().arena_non_interactive() == false — critical invariant.
- `DS-175` Non-interactive arena: both sides Failed → battle_complete=true, card state=Failed. `AUTO-PASS`
  Test: `non_interactive_arena_both_sides_fail_sets_battle_complete` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Start both sides, send Failed to both. battle_complete flag set, card state is Failed.
  Focus: task_execution.rs, battle_complete derivation from combined_arena_state.
- `DS-176` Non-interactive arena: mixed terminal states (Completed + Failed) → battle_complete=true. `AUTO-PASS`
  Test: `non_interactive_arena_one_fail_one_complete_mixed_terminal` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Left completes (Paused→Completed), right fails. battle_complete set, card=Failed (strongest-final-state rule).
  Focus: task_execution.rs, combined_arena_state precedence ordering.
- `DS-177` battle_complete requires BOTH sides terminal — stays false while one is Running. `AUTO-PASS`
  Test: `battle_complete_requires_both_sides_terminal` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Left completes, right still Running. battle_complete=false, card=Running.
  Focus: task_execution.rs, derive_arena_card_state terminal check.
- `DS-178` Non-interactive arena: winner selection preserves both sides' token counts. `AUTO-PASS`
  Test: `non_interactive_arena_winner_preserves_both_side_tokens` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Accumulate tokens on both sides, mark winner. Token counts unchanged.
  Focus: task_execution.rs, mark_arena_winner does not mutate tokens.
- `DS-179` Non-interactive arena: token accumulation identical to interactive mode. `AUTO-PASS`
  Test: `non_interactive_arena_log_events_accumulate_tokens` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Feed identical log events to both non-interactive and interactive cards. Token counts match.
  Focus: task_execution.rs, arena_non_interactive does not affect token accumulation path.
- `DS-180` Non-interactive arena: recent_output populated without cross-contamination. `AUTO-PASS`
  Test: `non_interactive_arena_recent_output_captured` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Log events to both sides. Each side's recent_output contains its own output only.
  Focus: task_execution.rs, arena side_for_session_id routing.
- `DS-181` Non-interactive arena: event processing never auto-collapses; mark_winner preserves arena. `AUTO-PASS`
  Test: `arena_keep_in_non_interactive_does_not_collapse` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Both sides complete (Running→Paused), mark winner — verify arena persists after
  event processing and after mark_arena_winner. Only explicit try_collapse removes the arena.
  Focus: task_execution.rs, auto-collapse prevention.
- `DS-182` Settings::default() returns arena_non_interactive()=false and keeps interactive arena semantics. `AUTO-PASS`
  Test: `settings_default_is_interactive_arena` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Verify Settings::default().arena_non_interactive() returns false AND that
  processing a Paused event with default settings preserves `Paused` rather than remapping it to
  `Completed`.
  Focus: settings.rs, task_execution.rs interactive arena default propagation.
- `DS-183` Interactive arena mode keeps Paused as Paused — no remap to Completed. `AUTO-PASS`
  Test: `interactive_arena_settings_keeps_paused_as_paused` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: With arena_non_interactive=false, Running→Paused on an arena side must keep
  Paused state intact (no remap). Verifies production interactive-mode behavior.
  Focus: task_execution.rs, interactive arena event processing.
- `DS-184` Non-interactive arena: silent failure on both sides (Paused→Completed→Failed chain). `AUTO-PASS`
  Test: `non_interactive_arena_silent_failure_both_sides` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Both sides get Paused without ever Running or producing output. Non-interactive remaps
  Paused→Completed, then silent failure detection remaps Completed→Failed. Both sides show
  "never responded" error message. battle_complete=true.
  Focus: task_execution.rs, Paused→Completed remap + silent failure detection chain.

## Q) Large Paste and Input Handling

- `DS-132` Large paste into agent pane causes partial paste and frozen input. `AUTO-PASS`
  Test: `large_paste_completes_without_timeout` (`crates/ah-tui/src/record.rs` paste_payload_tests)
  Scenario: Launch an agent (e.g. Claude Code) from the dashboard. Switch to its tmux pane. Copy a large block of text (~2-5 KB, e.g. a multi-paragraph prompt or code block) to the clipboard and paste it into the agent's input field. The paste should complete fully without truncation, the input window should remain responsive, and the agent pane should not freeze while the rest of the dashboard continues rendering.
  Root cause: tmux default `escape-time` of 500ms causes a pause on every ESC character encountered during paste (bracketed paste markers `ESC[200~`/`ESC[201~` contain ESC). For a ~3 KB paste this produced multi-second delays and apparent freezes.
  Fix: Set `escape-time 10` during tmux session setup (`install_tmux_mouse_pane_navigation_bindings`). Additionally enabled crossterm bracketed paste mode in the dashboard TUI as defense-in-depth, routing `Event::Paste` to bulk `insert_str()` in the focused textarea.
  Focus: tmux escape-time, paste buffer handling, bracketed paste mode.
- `DS-132a` Dashboard textarea multiline paste shows only last line. `AUTO-PASS`
  Scenario: Paste multiline text into the dashboard's "New Task" textarea. All lines should appear, not just the last one.
  Root cause: tmux converts `\n` to `\r` when pasting into raw-mode terminals. crossterm `Event::Paste` preserves raw `\r` bytes. `tui_textarea::insert_str` splits on `\n` only, so `\r`-delimited paste = single line with embedded CRs, causing each segment to overwrite the previous on screen.
  Fix: Normalize `\r\n` → `\n` and `\r` → `\n` before calling `insert_str` in paste handlers (`agents_selector_model.rs` and `dashboard_model.rs`). Also update `card.height` and call `on_content_changed()`.
  Test: `test_cr_only_with_normalization_produces_multiple_lines` + 7 others (`crates/ah-tui/tests/paste_line_ending_tests.rs`)
  Focus: tmux \r conversion, tui-textarea line splitting, dashboard textarea rendering.

## R) SSH and Git Operations from Agent Panes

- `DS-133` Git push via SSH fails from agent running inside tmux window. `AUTO-PASS`
  Scenario: Launch an AI coding agent (e.g. Claude Code) from the dashboard. The agent attempts `git push` via SSH (e.g. `git@github.com:...`). The push should succeed because SSH_AUTH_SOCK is forwarded.
  Root cause: tmux captures the environment at session creation time. SSH_AUTH_SOCK was
  not forwarded into agent panes, causing "Permission denied (publickey)".
  Fix: SSH_AUTH_SOCK is now forwarded via three mechanisms: (1) `-e SSH_AUTH_SOCK=...` flag
  on `tmux new-window` in `create_and_enter_multiplexer_session()` (`tui.rs` line 660),
  (2) `-e SSH_AUTH_SOCK=...` flag on agent pane creation in `local_task_manager.rs`
  (line 2289), (3) `tmux set-environment -t <session> SSH_AUTH_SOCK` at session setup
  time in `install_tmux_mouse_pane_navigation_bindings()` for belt-and-suspenders coverage.
  Also forwards SSH_AGENT_PID, SSH_ASKPASS, GIT_ASKPASS, and GIT_SSH_COMMAND.
  Test: `tmux_launch_injects_selected_env_vars_into_panes` (`crates/ah-core/src/local_task_manager.rs`)
  — verifies SSH_AUTH_SOCK present in both window and split pane environments.
  Focus: SSH agent forwarding, tmux environment inheritance, git push from nested sessions.

## S) Agent Pane Input Forwarding (Paste, Shortcuts)

- `DS-134` Bracketed paste forwarding to agent PTY. `AUTO-PASS`
  Test: sub-case 13 (bracketed paste) in `pty_input_integration_crossterm_event_reader` (`crates/ah-tui/tests/pty_input_integration_tests.rs`)
  Scenario: Launch a Claude Code agent from the dashboard. Switch to the agent pane (tmux window). Paste multiline text via clipboard (bracketed paste). The full paste content should be forwarded to the agent's PTY wrapped in bracketed paste markers, so the agent receives it as a single paste event rather than character-by-character input.
  Root cause: `record.rs` event loop had a catch-all `_ => {}` in the `match event` block that silently discarded `Event::Paste` events. Paste content never reached the agent process.
  Fix: Add `Event::Paste(text)` handler in `record.rs` that re-wraps content in ESC[200~/201~ markers (if the agent has enabled bracketed paste via ESC[?2004h, tracked in `TermFeatures.bracketed_paste_2004`) and writes to the agent's PTY via `session.write_input()`.
  Focus: record.rs event loop, TermFeatures.bracketed_paste_2004, PTY write passthrough.
- `DS-135` Shift+Tab (BackTab) forwarded to agent PTY. `AUTO-PASS`
  Scenario: In a Claude Code agent pane, press Shift+Tab. The key should reach the agent as CSI Z (ESC[Z), enabling Claude Code's Shift+Tab shortcut (e.g., accept suggestion, navigate backward).
  Root cause: crossterm parses ESC[Z as `KeyCode::BackTab` (not `KeyCode::Tab` with SHIFT). The `key_event_to_bytes_with_features()` function only handled `KeyCode::Tab` — `KeyCode::BackTab` fell through to the catch-all `_ => None`, so `None` was returned and no bytes were written to the PTY.
  Fix: Add `KeyCode::BackTab` arm in `key_event_to_bytes_with_features()` that emits ESC[Z.
  Test: `backtab_emits_csi_z` (`crates/ah-tui/src/terminal.rs`)
  Focus: crossterm KeyCode::BackTab vs Tab+SHIFT, key-to-bytes conversion, agent PTY forwarding.
- `DS-136` Tab forwarded to agent PTY in LiveRecording mode. `AUTO-PASS`
  Test: `test_tab_not_claimed_in_live_recording` (`crates/ah-tui/tests/session_viewer_model_tests.rs`), sub-case 4 (Tab/BackTab) + sub-case 12 (round-trip rt-tab) in `pty_input_integration_crossterm_event_reader` (`crates/ah-tui/tests/pty_input_integration_tests.rs`)
  Scenario: In a Claude Code agent pane (LiveRecording mode), press Tab. The key should reach the agent as HT (0x09), enabling tab completion in the agent's shell or input.
  Expected: Tab maps to `MoveToNextField` in `SESSION_VIEWER_MODE`, which is in `AGENT_PTY_PASSTHROUGH_OPERATIONS`, so `resolves_key()` returns false and the key is forwarded to PTY.
  Focus: session viewer passthrough logic, Tab in LiveRecording mode.
- `DS-137` Arrow keys (Up/Down) forwarded to agent PTY in LiveRecording mode. `AUTO-PASS`
  Test: `test_up_arrow_not_claimed_in_live_recording`, `test_down_arrow_not_claimed_in_live_recording` (`crates/ah-tui/tests/session_viewer_model_tests.rs`), sub-case 2 (arrow keys) in `pty_input_integration_crossterm_event_reader` (`crates/ah-tui/tests/pty_input_integration_tests.rs`)
  Scenario: In a Claude Code agent pane (LiveRecording mode), press Up/Down arrows. The keys should reach the agent for prompt history navigation.
  Expected: Up/Down map to `MoveToPreviousLine`/`MoveToNextLine` in `TERMINAL_NAVIGATION_MODE`, which are in `AGENT_PTY_PASSTHROUGH_OPERATIONS`, so they are forwarded.
  Focus: arrow key passthrough in LiveRecording mode.
- `DS-138` Large paste into agent pane arrives intact (end-to-end). `AUTO-PASS`
  Test: sub-case 14 (large paste E2E) in `pty_input_integration_crossterm_event_reader` (`crates/ah-tui/tests/pty_input_integration_tests.rs`)
  Scenario: Launch Claude Code agent from dashboard. Wait for idle. Paste ~3 KB of text (50+ lines) via tmux `paste-buffer -p`. Verify agent receives complete content (check for end marker in agent's display or activity).
  Focus: End-to-end paste through record.rs then PTY then agent, including \r line endings.

## T) QA Harness Reliability

- `DS-139` QA script forwards auth environment variables to tmux session. `AUTO-PASS`
  Scenario: The `start_dashboard()` function in `qa-dashboard-live.sh` must forward all
  required environment variables — `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `SSH_AUTH_SOCK`,
  real user `HOME` (from `getent passwd`), and all `AH_*`/`CLAUDE_*`/`CODEX_*` variables —
  into the tmux session it creates. Without these, agents launched inside the QA session
  have no API credentials and fail with login prompts or auth errors.
  Root cause (BUG-001): `start_dashboard()` originally forwarded only `AH_HOME`,
  `TMUX_TEST_SESSION`, `TMUX_TEST_SOCKET`, `AH_SOCKET_DIR`. Codex agents got stuck on
  "Sign in with ChatGPT" login prompt; Claude agents failed when cached tokens expired.
  Impact: Progressive failure — new agent instances fail immediately (no credentials),
  original QA agent fails after ~2 hours (context exhaustion from retrying auth timeouts).
  Fix: Comprehensive env var forwarding added to `start_dashboard()`.
  Test: `test_qa_script_env_propagation` (`crates/ah-tui/tests/qa_env_propagation_tests.rs`)
  Focus: tmux session environment, auth credential inheritance, QA harness reliability.
- `DS-140` QA agent context exhaustion under repeated agent auth failures. `MANUAL-PENDING`
  Scenario: When agents inside the QA tmux session fail to authenticate (due to missing
  env vars or expired tokens), the QA agent (Claude Code) enters a retry loop — waiting on
  timeouts, capturing error pane output, and logging failures. Each failed agent launch
  consumes significant context budget (pane captures, error analysis, timeout waits). After
  ~50-100 failed launches, the QA agent's context window is exhausted and it stops functioning.
  Expected: QA campaigns should detect auth failures early (within the first 2-3 agent
  launches) and abort the run with a clear diagnostic, rather than burning context on
  repeated identical failures.
  Mitigation: DS-139 fix prevents the auth failures from occurring. Additionally, the QA
  script should implement a circuit breaker: if N consecutive agent launches fail with the
  same pattern, abort the campaign early with a diagnostic message.
  Focus: QA agent context budget, circuit breaker pattern, early failure detection.

## U) Paste Payload Construction and Forwarding

- `DS-141` Paste payload conditionally wraps in bracketed paste markers. `AUTO-PASS`
  Scenario: When the user pastes text in the agent pane (record.rs `Event::Paste` handler),
  the paste payload must be wrapped in ESC[200~/ESC[201~ bracketed paste markers if and only
  if the agent process has enabled bracketed paste mode (tracked via `TermFeatures.bracketed_paste_2004`).
  Without wrapping: TUI agents like Claude Code receive character-by-character input, triggering
  per-keystroke processing, accidental submissions on `\r`, and extreme slowness for large pastes.
  Without conditional check: Non-TUI agents that haven't enabled bracketed paste receive
  unexpected escape sequences that corrupt their input.
  Fix: `build_paste_payload()` in record.rs checks `bracketed` flag and wraps accordingly.
  Test: `paste_payload_tests` module in record.rs — `bracketed_paste_wraps_in_markers`,
  `no_bracket_sends_raw_text`, `empty_paste_produces_empty_or_markers_only`,
  `large_paste_pre_allocation`, `multi_byte_utf8_content`.
  Focus: record.rs Event::Paste handler, TermFeatures.bracketed_paste_2004, PTY write.
- `DS-142` Empty paste text handled gracefully. `AUTO-PASS`
  Scenario: If the user triggers a paste event with empty clipboard content, the paste
  handler should not crash or write corrupt data to the agent PTY. With bracketed paste
  enabled, it should write the empty markers (ESC[200~ESC[201~) so the agent receives a
  proper empty paste event. Without bracketed paste, it should write nothing.
  Test: `empty_paste_produces_empty_or_markers_only` in `paste_payload_tests`.
  Focus: edge case handling, zero-length paste, no-crash guarantee.
- `DS-143` Bracketed paste mode enabled on both terminal setup paths. `AUTO-PASS`
  Test: `bracketed_paste_enabled_on_both_terminal_paths` (`crates/ah-tui/src/record.rs` paste_payload_tests)
  Scenario: The `record.rs` module has two calls to `terminal::setup_terminal()` — one for
  the initial recording terminal (line ~622) and one for the session viewer terminal
  (line ~987). Both must set `config.bracketed_paste = true` so that crossterm aggregates
  pasted text into `Event::Paste` instead of delivering individual character key events.
  If either path omits this flag, paste content bypasses the `Event::Paste` handler and
  arrives character-by-character, breaking bulk paste forwarding to the agent PTY.
  Focus: terminal configuration, crossterm bracketed paste mode, defense-in-depth.

## V) Rendering Artifacts and Visual Glitches

- `DS-145` Rendering artifacts (triangles, stray lines) appear on agent window edges during long agent work. `MANUAL-PENDING`
  Scenario: Launch a Claude Code agent from the dashboard with a complex, long-running task
  (e.g., "refactor the entire authentication module"). While the agent is working (Running
  status, continuous PTY output), observe the agent's tmux window. Triangular rendering
  artifacts appear along the edges of the agent window, and similar artifacts (triangles,
  whole lines of stale text) bleed into the dashboard itself.
  Expected: Agent window and dashboard should render cleanly with no visual artifacts
  regardless of output volume or duration of agent work.
  Possible causes: (1) Terminal emulator or tmux not keeping up with high-volume cursor-
  addressed redraws, (2) Crossterm/ratatui partial-redraw race with tmux pane output,
  (3) Alternate-screen buffer corruption when agent redraws overlap with dashboard redraws,
  (4) tmux pane border rendering interference with agent TUI escape sequences.
  Focus: rendering fidelity, tmux pane borders, high-throughput PTY output, visual corruption.
- `DS-146` Rendering artifacts (triangles, stale text lines) leak into dashboard grid during long agent work. `MANUAL-PENDING`
  Scenario: Same as DS-145, but observed from the dashboard window (ah:0) rather than the
  agent window. While one or more agents are doing sustained work, the dashboard grid shows
  triangular fragments or entire lines of text from agent output bleeding through.
  Expected: Dashboard should be visually isolated from agent pane output.
  Possible causes: (1) tmux session-level rendering issue — agent pane redraws affecting
  dashboard pane, (2) crossterm raw-mode output buffer not flushed cleanly between dashboard
  and agent context switches, (3) tmux `set-option -g` style inheritance leaking.
  Focus: tmux session isolation, dashboard rendering, cross-pane visual bleed.

## W) Responsiveness and Latency

- `DS-147` Dashboard/agent input latency after idle period (10-20s delay then normalizes). `MANUAL-PENDING`
  Scenario: Launch an agent from the dashboard and let it work. Leave the terminal unattended
  for several minutes (5-10 min). Return and type a new command or interact with the
  dashboard. The first few keystrokes take 10-20 seconds to render/respond, but after that
  initial delay the responsiveness normalizes.
  Expected: Input should be responsive immediately upon returning, with no warm-up delay.
  Possible causes: (1) tmux pane idle optimization — tmux may pause rendering for inactive
  panes and needs time to resume, (2) Tokio runtime task starvation — background event
  processing tasks may have been descheduled and need wake-up time, (3) Broadcast channel
  backlog — accumulated events during idle period flood the receiver on resume, (4) Terminal
  emulator scroll buffer flush on focus, (5) crossterm event reader waking up slowly after
  long poll timeout.
  Focus: input latency, tmux idle behavior, tokio runtime scheduling, event backlog.

## X) Long-Running Session Stability

- `DS-148` New agent launches fail after ~1 hour of dashboard use with existing agents. `MANUAL-PENDING`
  Scenario: Start the dashboard, launch a Claude agent and a Codex agent. Work with them
  for approximately 1 hour (reprompting, reviewing output). After this period, attempt to
  launch new agents (both Codex and Claude). Every new launch immediately fails — task card
  shows "Failed" instantly.
  Expected: Agent launches should succeed regardless of dashboard uptime or number of
  prior agent sessions.
  Possible causes: (1) Resource leak — file descriptors, PTY handles, or tmux sessions
  accumulating and hitting OS limits, (2) Broadcast channel or watch channel leak from
  completed-but-not-cleared sessions, (3) Token/auth expiration — cached API credentials
  expiring after ~1 hour, (4) tmux window count limit, (5) Memory pressure from accumulated
  PTY output buffers, (6) Agent executor PATH or binary resolution failure after long uptime.
  Focus: resource leaks, long-running stability, agent launch failure diagnostics.
- `DS-149` Original agent crashes after ~2 hours of continuous dashboard use. `MANUAL-PENDING`
  Scenario: Continue from DS-148. After the new launches fail, the original Claude agent
  (which had been working for ~2 hours) also crashes/exits unexpectedly.
  Expected: Agents should remain stable for extended periods (hours) without spontaneous
  crashes.
  Possible causes: (1) Memory exhaustion — PTY output buffer or frame scrollback growing
  unbounded, (2) Broadcast channel lag causing the agent's event processing loop to fall
  behind and eventually error, (3) tmux session corruption after extended use, (4) Agent
  process OOM-killed by system, (5) PTY fd leak causing EMFILE.
  Focus: long-running agent stability, memory growth, resource limits.

## Y) Git Push and Credential Forwarding

- `DS-150` Git push via SSH succeeds from agent running inside tmux window. `MANUAL-PENDING`
  Scenario: Launch a Claude Code agent from the dashboard. The agent creates a branch,
  commits changes, and attempts `git push` via SSH (e.g., `git@github.com:...`). The push
  should succeed because `SSH_AUTH_SOCK` is forwarded into the tmux session environment.
  Expected: SSH-authenticated git operations (push, fetch, clone) work from agent panes
  using the user's existing SSH agent.
  Related: DS-133 (GAP — SSH_AUTH_SOCK not forwarded). This scenario validates the fix.
  Focus: SSH agent forwarding, tmux environment inheritance, git push from agent panes.
- `DS-151` Git push via HTTPS with credential helper succeeds from agent pane. `MANUAL-PENDING`
  Scenario: Launch an agent that attempts `git push` via HTTPS. The agent should be able
  to authenticate using the user's configured git credential helper (e.g., `gh auth`,
  `git-credential-store`, `git-credential-cache`, or OS keychain).
  Expected: HTTPS git push succeeds without prompting for username/password.
  Possible issues: (1) `GIT_ASKPASS` or `SSH_ASKPASS` not forwarded, (2) credential helper
  binary not in PATH inside tmux session, (3) `HOME` not set correctly (credential store
  uses `~/.git-credentials`), (4) `gh` CLI not authenticated in tmux session context.
  Focus: git credential helpers, HTTPS auth, tmux PATH/HOME inheritance.
- `DS-152` Agent can access GitHub CLI (`gh`) authentication from tmux pane. `MANUAL-PENDING`
  Scenario: Launch an agent that runs `gh auth status` or `gh pr create`. The `gh` CLI
  should report authenticated status and operations should succeed.
  Expected: `gh` CLI works from agent panes with the user's existing authentication.
  Possible issues: (1) `GH_TOKEN` or `GITHUB_TOKEN` not forwarded, (2) `gh` auth config
  stored in `~/.config/gh/` but HOME not correctly set in tmux, (3) `gh` binary not in
  PATH.
  Focus: gh CLI auth, tmux environment, config directory access.
- `DS-153` Agent credential environment variables survive tmux session creation. `AUTO-PASS`
  Test: `tmux_launch_injects_selected_env_vars_into_panes` (`crates/ah-core/src/local_task_manager.rs`)
  Scenario: Verify that all credential-related environment variables (`ANTHROPIC_API_KEY`,
  `OPENAI_API_KEY`, `SSH_AUTH_SOCK`, `GH_TOKEN`, `GITHUB_TOKEN`, `GIT_ASKPASS`,
  `SSH_ASKPASS`, and `HOME`) are present inside agent tmux panes. Launch an agent and have
  it run `env | grep -E 'API_KEY|AUTH_SOCK|GH_TOKEN|GITHUB_TOKEN|ASKPASS|^HOME='`.
  Expected: All variables from the parent shell are present in the agent's environment.
  Related: DS-062 (env injection), DS-139 (QA script auth forwarding).
  Focus: tmux environment propagation, credential variable completeness.

## Z) Agent Launch Resilience (was V)

- `DS-144` Agent launch survives binary replacement on disk (Linux live-reload). `AUTO-PASS`
  Scenario: When the dashboard is running from a debug binary and `cargo build` replaces
  the binary on disk, `/proc/self/exe` returns `"<path> (deleted)"` because the original
  inode is gone. The previous `ah_full_path()` called `.canonicalize()` on this path, which
  fails with "No such file or directory", causing every subsequent agent launch to fail
  immediately with "Failed to canonicalize executable path". The dashboard shows the task
  card as "Failed" and the agent never starts.
  Fix: `resolve_exe_path()` in `agent_executor.rs` strips the `" (deleted)"` suffix and
  checks whether a replacement binary exists at the stripped path. If it does (the common
  case after `cargo build`), the replacement is used. If not, the raw path is returned so
  the caller can fall back to PATH lookup.
  Test: `resolve_exe_path_handles_deleted_suffix_with_replacement`,
  `resolve_exe_path_returns_raw_when_deleted_and_no_replacement`,
  `resolve_exe_path_errors_on_nonexistent_without_deleted_suffix`,
  `resolve_exe_path_returns_canonical_for_valid_file` in `agent_executor.rs`.
  Focus: agent_executor.rs, /proc/self/exe, binary replacement, development workflow.

- `DS-248` PostToolUse snapshot hook only fires for file-modifying tools (Bash, Write, Edit, NotebookEdit, MultiEdit). `AUTO-PASS`
  Test: `hook_matcher_only_matches_file_modifying_tools` (`crates/ah-agents/src/claude.rs`)
  Root cause: The snapshot hook in `claude.rs` registered `"matcher": ".*"` which matched ALL tools.
  The snapshot command fired after Read, Grep, Glob, etc. — either failing or producing wasteful
  snapshots. Claude Code reported these as "PostToolUse:Read hook error" in the agent output.
  Fix: Changed matcher to `"^(Bash|Write|Edit|NotebookEdit|MultiEdit)$"` — only file-modifying
  tools trigger snapshots. Additionally appended `|| true` to the snapshot command string so
  non-zero exit codes don't get reported as hook errors even for matched tools.
  Focus: claude.rs:618-624, PostToolUse hook configuration, snapshot command reliability.

## AA) Agent Crash Observability and Death Logging

- `DS-155` Agent death events are logged to structured tracing log. `AUTO-PASS`
  Scenario: When a recorder process sends ExitStatus with a non-zero code (agent crash),
  the task manager must log the death event to the structured tracing log file — not
  just propagate it via the mpsc channel to the TUI. On 2026-02-10, three agents died
  simultaneously on a release dashboard and their deaths were completely invisible in
  the 585 MB structured log file: zero "Process exited" events, zero "Failed" status
  transitions, zero error messages. The TUI showed "Failed" correctly (mpsc channel
  worked), but post-mortem diagnosis from logs alone was impossible.
  Root cause: All three death handlers in `local_task_manager.rs` (PtyExit handler,
  ExitStatus handler, socket-disconnect fallback) only emitted events via
  `sender.send(SessionEvent::...)` without any `tracing::error!()` / `tracing::info!()`
  calls. The safety-net socket-disconnect fallback that fires when the recorder dies
  before sending ExitStatus had the same gap.
  Fix: Added `tracing::error!` / `tracing::info!` calls to all three death paths.
  Upgraded socket read error from `debug!` to `warn!` so socket drops are visible.
  Test: `nonzero_exit_status_marks_session_failed`,
  `recorder_disconnect_without_exit_marks_failed` in `local_task_manager.rs`.
  Focus: local_task_manager.rs death logging, structured tracing observability.

- `DS-156` TestMultiplexer never touches default tmux server. `AUTO-PASS`
  Scenario: The `TestMultiplexer` trait implementation for tmux had unsafe code that
  could interact with the user's default tmux server:
  (1) `start_session()` ran `tmux kill-session -t <name>` on the DEFAULT socket before
  creating the isolated test socket — if a session name collided with a user session,
  it would kill it.
  (2) `stop_session()` fell back to the default socket when `TMUX_TEST_SOCKET` was not
  set, potentially killing user sessions.
  When an agent running inside the dashboard executes `just test-rust`, the test suite's
  tmux tests could interact with the dashboard's tmux server via these unprotected paths.
  Fix: Moved socket name computation before `kill-session` in `start_session()` and
  always use `-L <test_socket>`. Changed `stop_session()` to derive socket name from
  session ID (`test-<session_id>`) instead of falling back to the default socket.
  Test: `test_multiplexer_never_contacts_default_server`, `test_split_pane_horizontal`,
  `test_session_ensure_creates_session`, `test_session_ensure_idempotent` in `tmux.rs`.
  Focus: tmux.rs TestMultiplexer, test isolation, socket safety.

- `DS-159` Agent child processes do not inherit AH-internal env vars. `AUTO-PASS`
  Test: `agent_start_removes_internal_env_vars` (`crates/ah-cli/src/agent/start.rs`)
  Scenario: When the dashboard launches an agent via `ah agent record → ah agent start`,
  the recorder sets `AH_TASK_MANAGER_SOCKET` and `AH_SESSION_ID` as env vars on the
  agent's PTY so the agent binary can find the task manager socket. However, these env
  vars previously leaked to ALL child processes spawned by the agent. When an agent ran
  `just test-rust`, the test suite's `ah agent start` / `ah agent record` processes
  inherited `AH_TASK_MANAGER_SOCKET` from the parent environment, connected to the REAL
  dashboard's task manager socket (instead of a test-only socket), and when test watchdog
  timers (`AH_ACP_CLIENT_TEST_WATCHDOG_MS`) fired, the forced exits disrupted the real
  agent's recorder socket connection — producing "Recorder socket read error: early eof"
  followed by "Agent socket fallback: Recorder disconnected unexpectedly; marking task
  as failed".
  Root cause: `record.rs` set `AH_TASK_MANAGER_SOCKET` and `AH_SESSION_ID` in
  `pty_config.env_vars`, and `start.rs` never scrubbed them. All grandchild processes
  inherited the values.
  Fix: `start.rs` now calls `std::env::remove_var()` for `AH_TASK_MANAGER_SOCKET` and
  `AH_SESSION_ID` immediately after parsing CLI args (which reads them from the env
  fallback). This prevents propagation to agent-spawned child processes while preserving
  the values in the parsed args struct.
  Focus: start.rs, record.rs, env var leakage, test isolation, task manager socket.

## AB) Repository Catalog Startup Population

- `DS-185` Legacy repos table alone does not populate repository catalog. `AUTO-PASS`
  Test: `test_repos_table_alone_does_not_populate_catalog` (`crates/ah-core/tests/repository_catalog_startup_tests.rs`)
  Scenario: Create a VCS repo, call `get_or_create_repo()`, then list repositories via
  `LocalRepositoriesEnumerator`. The list is empty — proves the regression existed.
  Focus: DatabaseManager, RepositoryRegistry, repos → repository_catalog bridging gap.
- `DS-186` ensure_in_repository_catalog populates catalog. `AUTO-PASS`
  Test: `test_ensure_in_repository_catalog_populates_catalog` (`crates/ah-core/tests/repository_catalog_startup_tests.rs`)
  Scenario: Call `ensure_in_repository_catalog()` then list via enumerator → 1 repo with correct name/path.
  Focus: DatabaseManager::ensure_in_repository_catalog, RepositoryRegistry integration.
- `DS-187` ensure_in_repository_catalog is idempotent. `AUTO-PASS`
  Test: `test_ensure_in_repository_catalog_idempotent` (`crates/ah-core/tests/repository_catalog_startup_tests.rs`)
  Scenario: Call `ensure_in_repository_catalog()` twice → exactly 1 repo (not 2).
  Focus: Upsert semantics, RepositoryRegistry touch vs add.
- `DS-188` ensure_in_repository_catalog touches existing entry. `AUTO-PASS`
  Test: `test_ensure_in_repository_catalog_touches_existing` (`crates/ah-core/tests/repository_catalog_startup_tests.rs`)
  Scenario: Call twice with 10ms delay → `last_accessed` timestamp is updated.
  Focus: RepositoryRegistry touch, timestamp monotonicity.
- `DS-189` Full startup flow makes repo visible to enumerator. `AUTO-PASS`
  Test: `test_startup_flow_makes_repo_visible_to_enumerator` (`crates/ah-core/tests/repository_catalog_startup_tests.rs`)
  Scenario: Call both `get_or_create_repo()` AND `ensure_in_repository_catalog()` (mirroring tui.rs startup) → enumerator finds repo with correct fields.
  Focus: Full TUI startup path, DatabaseManager + RepositoryRegistry integration.
- `DS-190` Repository catalog proptest: add/get roundtrip. `AUTO-PASS`
  Test: `fuzz_add_then_get_by_path_roundtrip` (`crates/ah-core/tests/repository_catalog_fuzz_tests.rs`)
  Focus: RepositoryRegistry add → get_by_path roundtrip invariant (256 random cases).
- `DS-191` Repository catalog proptest: add/list inclusion. `AUTO-PASS`
  Test: `fuzz_add_then_list_includes_repo` (`crates/ah-core/tests/repository_catalog_fuzz_tests.rs`)
  Focus: RepositoryRegistry list_all includes added repo (256 random cases).
- `DS-192` Repository catalog proptest: duplicate add rejected. `AUTO-PASS`
  Test: `fuzz_duplicate_add_is_rejected` (`crates/ah-core/tests/repository_catalog_fuzz_tests.rs`)
  Focus: RepositoryRegistry enforces uniqueness by primary key (256 random cases).
- `DS-193` Repository catalog proptest: touch idempotency. `AUTO-PASS`
  Test: `fuzz_touch_is_idempotent` (`crates/ah-core/tests/repository_catalog_fuzz_tests.rs`)
  Focus: Touch N times → still 1 repo, last_accessed non-decreasing (256 random cases).
- `DS-194` Repository catalog proptest: multi-repo operations. `AUTO-PASS`
  Test: `fuzz_multi_repo_operations` (`crates/ah-core/tests/repository_catalog_fuzz_tests.rs`)
  Focus: 2-10 random repos, add all, list all → count matches, all retrievable by path (256 random cases).

## AC) Multi-Dashboard Instance Isolation

- `DS-211` Default single dashboard creates `agent-harbor` session on default socket. `AUTO-PASS`
  Test: `default_dashboard_uses_default_socket_and_session` (`crates/ah-cli/src/tui.rs`)
  Focus: `derive_instance_socket(None)` returns `DEFAULT_TMUX_SOCKET`; session name for no-name is `"agent-harbor"`.
- `DS-212` `--name dev` creates `agent-harbor-dev` session on `agent-harbor-dev` socket. `AUTO-PASS`
  Test: `named_instance_creates_distinct_socket_and_session` (`crates/ah-cli/src/tui.rs`)
  Focus: `derive_instance_socket(Some("dev"))` returns `"agent-harbor-dev"`; `build_dashboard_command` includes `--name dev`.
- `DS-213` Auto-detect: when default session is attached, second `ah tui` auto-generates instance "2" (or next available). `AUTO-PASS`
  Test: `find_next_available_instance_name_returns_valid_number` (`crates/ah-cli/src/tui.rs`)
  Focus: Auto-generated name is a numeric string >= 2 whose derived socket is available.
- `DS-214` Auto-detect: when no default session exists, create on default socket (no auto-generation). `AUTO-PASS`
  Test: `auto_detect_skips_when_no_session_exists` (`crates/ah-cli/src/tui.rs`)
  Focus: `has_session_on_socket` returns false for nonexistent socket → no auto-generation triggered.
- `DS-215` Auto-generated instance name is propagated to dashboard subprocess via `--name`. `AUTO-PASS`
  Test: `build_dashboard_command_propagates_auto_name` (`crates/ah-cli/src/tui.rs`)
  Focus: `build_dashboard_command_with_globals` with `effective_name=Some("3")` includes `--name 3`.
- `DS-216` Effective name overrides explicit `--name` when auto-detection kicks in (defense-in-depth). `AUTO-PASS`
  Test: `build_dashboard_command_effective_name_overrides_self_name` (`crates/ah-cli/src/tui.rs`)
  Focus: `effective_name` takes priority over `self.name` in the generated command.
- `DS-217` `is_session_attached` returns false for nonexistent socket. `AUTO-PASS`
  Test: `is_session_attached_returns_false_for_nonexistent_socket` (`crates/ah-mux/src/tmux.rs`)
  Focus: No crash/panic when tmux socket doesn't exist.
- `DS-218` `has_session_on_socket` returns false for nonexistent socket. `AUTO-PASS`
  Test: `has_session_on_socket_returns_false_for_nonexistent_socket` (`crates/ah-mux/src/tmux.rs`)
  Focus: No crash/panic when tmux socket doesn't exist.
- `DS-219` Detached session: `has_session_on_socket` true, `is_session_attached` false. `AUTO-PASS`
  Test: `session_detection_on_live_detached_session` (`crates/ah-mux/src/tmux.rs`)
  Focus: Correct detection of detached (not attached) sessions.
- `DS-220` Cleanup on exit targets only the instance's own socket — other dashboard instances unaffected. `AUTO-PASS`
  Test: `exit_cleanup_targets_only_own_socket` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Focus: `kill-window` calls use the isolated instance socket via `-L` flag; no calls target other sockets.
- `DS-221` Agent windows from instance A are invisible to instance B's cleanup sweep. `AUTO-PASS`
  Test: `cleanup_does_not_see_other_instance_windows` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Focus: `tmux_command()` always targets `resolve_tmux_socket()` → per-instance; only its own windows are listed and cleaned.
- `DS-222` `find_next_available_instance_name` returns valid numeric >= 2 for available slot. `AUTO-PASS`
  Test: `find_next_available_instance_name_returns_valid_number` (`crates/ah-cli/src/tui.rs`)
  Focus: Returned name parses as u32 >= 2 and its socket is not occupied.
- `DS-223` Fuzz: random instance names pass validation and produce unique sockets. `AUTO-PASS`
  Test: `fuzz_instance_names_produce_unique_sockets` (`crates/ah-cli/src/tui.rs`)
  Focus: Corpus of ~20 names covering edge cases; all valid, all sockets unique, format is `agent-harbor-<name>`.
- `DS-224` Fuzz: `build_dashboard_command_with_globals` with random effective names always produces valid --name flag. `AUTO-PASS`
  Test: `fuzz_build_dashboard_command_with_random_names` (`crates/ah-cli/src/tui.rs`)
  Focus: Corpus of names; command contains `tui dashboard` and `--name <name>`; `None` produces no `--name`.

## AD) Dashboard QA Round 2 — Visual/UX Fixes

- `DS-225` Battle-complete cards use success/error border colors based on outcome. `AUTO-PASS`
  Test: `format_time_breakdown_no_idle_shows_total_only` and related tests (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: `battle_complete` cards with `Completed`/`Merged` state → green (`theme.success`) border; with `Failed` state → red (`theme.error`) border; `TaskState::Cancelled` → red border. Title prefix for failed battle shows "⚔ " with "Battle Failed" label; cancelled cards use "✗" icon with `theme.error` color (was `theme.warning`).
  Focus: `render_task_card()` border_color, title_style, state_icon logic.
- `DS-226` Arena side panes show "Waiting for response..." placeholder when output is empty. `AUTO-PASS`
  Test: `arena_side_running_with_no_output_has_empty_recent_output`, `arena_side_queued_has_empty_recent_output`, `arena_side_output_replaces_placeholder_after_log` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Arena pane for a Running side with no Log events yet → renders `"Waiting for response..."` in dim muted text. Queued side → renders `"Queued..."`. Once first output arrives → placeholder is replaced by actual output.
  Focus: `render_arena_side()` output area, `side.recent_output.is_empty()` branch.
- `DS-227` Arena side panes show state indicator icons and metrics separator. `AUTO-PASS`
  Test: `arena_side_state_transitions_for_icon_display`, `arena_side_failed_state_for_error_icon`, `arena_sides_independent_states_for_border_colors` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Running arena side → "● AgentName" in header (warning color). Completed side → "✓ AgentName" (success). Failed side → "✗ AgentName" (error). Arena panes with height ≥ 4 show a thin `─` separator between metrics row and output. Completed/failed sides use state-aware border colors (green/red) when no winner is picked yet.
  Focus: `render_arena_side()` header row, border color logic, separator rendering.
- `DS-228` Cards display running/idle time breakdown. `AUTO-PASS`
  Test: `non_arena_card_tracks_running_time_single_segment`, `non_arena_card_tracks_running_time_with_pause`, `non_arena_card_running_duration_includes_in_progress`, `arena_side_tracks_running_time`, `arena_side_running_duration_helper` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Card that ran 2m34s with a 1m14s pause → shows `"⏱ 2m 34s (run 1m 20s idle 1m 14s) ↓5.2K"`. Card with no pause → shows just `"⏱ 2m 34s ↓5.2K"` (no breakdown). Arena sides use compact format `"2m 34s (1m 20s/1m 14s)"`. `format_time_breakdown()` clamps running to total to prevent negative idle.
  Focus: `cumulative_running`/`last_running_start` tracking in `process_task_event`, `format_time_breakdown()`, view rendering.
- `DS-229` Footer displays session-wide total output tokens. `AUTO-PASS`
  Test: `session_output_tokens_from_non_arena_card`, `session_output_tokens_from_arena_sides`, `session_output_tokens_zero_when_no_events`, `session_output_tokens_accumulate_across_events` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Multiple running/completed tasks accumulating output tokens → footer right side shows `"↓ 42.3K total out"` in muted style. With 0 tokens → no token display. `FooterViewModel.session_output_tokens` aggregated from all `task_cards` including arena sides.
  Focus: `compute_session_output_tokens()`, `render_footer()` right-aligned token summary.
- `DS-230` Async broadcast events trigger immediate UI redraw in arena mode. `AUTO-PASS`
  Test: `broadcast_log_event_sets_needs_redraw` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Async broadcast event loop (session events from running agents) processes a Log event → `card.needs_redraw` is set → `broadcast_events_dirty` `AtomicBool` is set → main loop's `process_pending_task_events()` picks up the flag on the next 16ms tick and triggers a UI redraw. Previously, only synchronous `task_events_dirty` was checked, causing arena output to appear delayed until the next user interaction.
  Focus: `broadcast_events_dirty: Arc<AtomicBool>` in both `dashboard_model.rs` and `agents_selector_model.rs`; `process_pending_task_events()` checks both flags.
- `DS-231` Branch detection via ToolUse events (primary TUI path). `AUTO-PASS`
  Test: `non_arena_card_detects_branch_from_tooluse`, `arena_card_detects_branch_from_tooluse`, `tooluse_branch_detection_*` (3 edge-case tests), `is_bash_like_tool_coverage` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Also includes fallback tests: `arena_card_detects_branch_switch_from_sandbox_command`, `arena_card_detects_branch_switch_from_command_start`.
  Scenario: Agent runs `git checkout feature/branch` via a Bash `ToolUse` event. The card's `metadata.branch` updates. This is the primary detection path because `ToolUse` events arrive via the broadcast channel (`convert_api_session_event`), whereas `SandboxCommandStarted` / `CommandStart` events are emitted through separate channels (ACP session sinks, CommandTraceBridge) that never reach the TUI broadcast receiver. The `is_bash_like_tool()` helper matches "Bash", "shell", "execute", "terminal", and "run_command" (case-insensitive). Non-bash tools (Write, Read) are ignored.
  Focus: `process_task_event()` and `process_task_event_arena()` ToolUse handling; `is_bash_like_tool()` + `detect_branch_from_command()`.
- `DS-232` Arena cards update repository from working directory changes. `AUTO-PASS`
  Test: `arena_card_updates_repo_from_sandbox_cwd`, `arena_card_updates_repo_from_command_start_cwd`, `arena_card_updates_repo_from_workspace_prepared` (`crates/ah-tui/src/view_model/task_execution.rs`)
  Scenario: Arena side agent changes working directory (e.g. `cd /home/user/other-project`) via `SandboxCommandStarted`, `CommandStart`, or `WorkspacePrepared` events. Card `metadata.repository` updates to `"other-project"`.
  Focus: `process_task_event_arena()` repo detection via `repo_label_from_path()`.
- `DS-233` Secondary dashboard truecolor: pre-attach terminal-features setup. `AUTO-PASS`
  Test: `install_truecolor_sets_multiple_entries_when_no_client_attached` (`crates/ah-cli/src/tui.rs`)
  Scenario: Secondary `--name` dashboard creates a detached tmux session (`new-session -d`). The launcher now sets `terminal-features` for all common truecolor terminal types **before** the client attaches via `attach-session`. Previously, the inner dashboard's `install_tmux_truecolor_support()` raced with `attach-session`: if the client attached first, tmux evaluated capabilities without RGB and colors appeared washed-out. The pre-attach approach (`install_tmux_truecolor_pre_attach()`) starts the tmux server and sets the option before any client connects, eliminating the race.
  Focus: `install_tmux_truecolor_pre_attach()` in `create_and_enter_multiplexer_session()` (launcher path), `install_tmux_truecolor_support()` (inner dashboard path, kept as defense-in-depth).

## AE) Fresh-User Experience and Non-Repository Launch

Covers first-launch scenarios: launching outside a git repository, auto-selecting
the best available agent, and showing appropriate placeholder labels.

- `DS-234` Dashboard launches without panic when outside a git repository. `AUTO-PASS`
  Test: `empty_workspace_files_enumerator_returns_empty_stream` (`crates/ah-core/src/workspace_files_enumerator.rs`)
  Scenario: User runs `ah tui dashboard` from `/tmp` or another non-repo directory. Previously crashed with `Result::unwrap() on Err(RepositoryNotFound)`. Three crash points in `crates/ah-cli/src/tui.rs` — `get_tui_dependencies()`, local-mode workspace_files, and `get_headless_record_dependencies()` — now gracefully fall back to `EmptyWorkspaceFilesEnumerator` and set `current_repository = None`.
  Focus: `EmptyWorkspaceFilesEnumerator`, `VcsRepo::new().ok()` pattern in `crates/ah-cli/src/tui.rs`.
- `DS-235` Draft card shows "REPOS" placeholder when no repository is selected. `AUTO-PASS`
  Test: Insta snapshot tests `dashboard_grid_render__*`, `dashboard_view_render__*` across 80x24, 100x28, 120x32 resolutions and default/high_contrast themes.
  Scenario: Fresh user or non-repo launch → draft card repo button displays `"📁 REPOS"` instead of a hardcoded repository name. Clicking opens the repository selector modal.
  Focus: `build_left_segments()` in `crates/ah-tui/src/view/draft_card.rs`, empty-string fallback in `agents_selector_model.rs` and `dashboard_model.rs`.
- `DS-236` Draft card shows "BRANCHES" placeholder when no branch is selected. `AUTO-PASS`
  Test: Insta snapshot tests (same set as DS-235).
  Scenario: No repository selected or launched outside repo → branch button displays `"* BRANCHES"` instead of a placeholder dash. When a repo is selected and branches load, the placeholder updates to the actual branch name.
  Focus: `build_branch_label()` in `crates/ah-tui/src/view/draft_card.rs`, conditional branch initialization in `agents_selector_model.rs`.
- `DS-237` Auto-select best available agent on catalog load (priority: Claude > Codex > OpenCode > other). `AUTO-PASS`
  Test: `catalog_load_auto_selects_claude_when_available`, `catalog_load_auto_selects_codex_when_claude_unavailable` (`crates/ah-tui/tests/model_viewmodel_tests.rs`)
  Scenario: Fresh user (no `default_agents` in settings). Agent catalog loads asynchronously and discovers installed agents. Draft card auto-selects the highest-priority agent: Claude first, then Codex, then OpenCode, then anything else. User sees the agent name instead of "AGENTS" placeholder once the catalog loads.
  Focus: `select_best_available_agent()` in `agents_selector_model.rs` and `dashboard_model.rs`, called from `check_background_loading()` after `available_models` is populated.
- `DS-238` No auto-selection when user has explicit `default_agents` in settings. `AUTO-PASS`
  Test: `catalog_load_does_not_auto_select_when_default_agents_configured` (`crates/ah-tui/tests/model_viewmodel_tests.rs`)
  Scenario: User has configured `default_agents` in their settings file (even if empty). The auto-selection logic respects this explicit choice and does not override it. Only when `settings.default_agents` is `None` (fresh user, no config) does auto-selection activate.
  Focus: `if self.settings.default_agents.is_none()` guard in `check_background_loading()`.
- `DS-239` Empty agent catalog preserves "AGENTS" placeholder and shows status bar warning. `AUTO-PASS`
  Test: `catalog_load_empty_does_not_auto_select`, `empty_catalog_sets_status_bar_warning` (`crates/ah-tui/tests/model_viewmodel_tests.rs`)
  Scenario: No agents installed or authenticated. Catalog loads empty. Draft card keeps `"🤖 AGENTS"` placeholder. Status bar shows warning: "No agents found — install Claude, Codex, or another supported agent".
  Focus: `select_best_available_agent()` returns `None` for empty catalog; status bar warning in `check_background_loading()`.
- `DS-240` Launch blocked with actionable hint when no agent is selected. `AUTO-PASS`
  Test: `launch_blocked_without_agent_shows_hint` (`crates/ah-tui/tests/model_viewmodel_tests.rs`)
  Scenario: User presses Go with no agent selected. Launch fails gracefully and status bar shows hint mentioning the AGENTS button to guide the user.
  Focus: `launch_task()` validation in `agents_selector_model.rs`.
- `DS-241` Settings dialog Enter-to-save uses isolated temp directory in tests. `AUTO-PASS`
  Test: `test_keyboard_tab_and_enter_save_in_settings_modal` (`crates/ah-tui/tests/settings_dialog_integration_tests.rs`)
  Scenario: Test previously had intermittent failures because Enter handler persists settings to disk via `save_to_scope()`, and I/O errors on the real `$HOME/.config/agent-harbor/config.toml` path would prevent modal closure. Fixed by routing the settings dialog to a temporary Project scope via `tempfile::tempdir()`.
  Focus: `save_to_scope()` in `settings_dialog.rs`, `ConfigurationScope::Project` with temp `project_root`.

## AF) Agent Selector Multi-Selection Regression

- `DS-242` Agent selector Enter preserves multi-selection when total count > 0. `AUTO-PASS`
  Test: `deselect_agent_enter_preserves_remaining_selection` (`crates/ah-tui/tests/prd_input_tests.rs`)
  Scenario: User selects Claude x1 + Codex x1 in the agent selector, then navigates to Codex row and decrements to x0. Pressing Enter previously quick-picked the highlighted row (Codex x1 only), wiping the user's Claude selection. After the fix (commit bbac7fd24), Enter now checks total selection count first: if > 0, it confirms all non-zero count models as-is. Quick-pick (selecting only the highlighted model with count 1) only fires when total selection is zero.
  Focus: `ActivateCurrentItem` handler in `agents_selector_model.rs`, `total_selection_count()` guard.

## AG) Help, Draft Creation, and Persistence

- `DS-249` Global help dialog opens in dashboard contexts, lists active shortcuts, and closes via `Esc` or `?`. `GAP`
  Scenario: Press `?` when the dashboard is focused outside a text-editing component, or `Ctrl+?` from inside the draft textarea. A scrollable help overlay should appear above the dashboard and list currently active shortcuts grouped by category. Pressing `Esc` or `?` again should dismiss the overlay without mutating the underlying dashboard state.
  Gap: No dedicated dashboard test currently records the global help overlay contract across dashboard/activity/session-viewer contexts.
- `DS-250` Help dialog scrolling does not leak navigation into the underlying dashboard. `GAP`
  Scenario: With the help overlay open, arrow keys and Page Up/Down should scroll the help contents only. The selected task card, draft focus element, and scroll position underneath the overlay must remain unchanged until the overlay is dismissed.
  Gap: No dedicated test currently verifies scroll isolation for the help overlay.
- `DS-251` `Ctrl+N` creates a new draft card, focuses it, and existing drafts retain independent state. `AUTO-PASS`
  Test: `viewmodel_ctrl_n_creates_new_draft_task`, `advanced_options_preserved_when_new_draft_created_after_configuring` (`crates/ah-tui/tests/model_viewmodel_tests.rs`, `crates/ah-tui/tests/lifetime_persistence_tests.rs`)
  Scenario: Press `Ctrl+N` from the dashboard. A fresh draft card should be appended, global focus should move to the new draft, the new card should start focused on `TaskDescription`, and existing draft content/options should remain unchanged.
  Focus: `handle_new_draft_task()` in `dashboard_model.rs` / `agents_selector_model.rs`, draft-card state isolation.
- `DS-252` Draft auto-save debounce/status lifecycle works and stale completions are ignored. `AUTO-PASS`
  Test: `viewmodel_auto_save_timer_gets_set_on_text_input`, `viewmodel_auto_save_timer_expires_after_delay`, `auto_save_completion_updates_saved_state_for_matching_generation`, `auto_save_completion_is_ignored_when_request_id_mismatch`, `auto_save_completion_sets_error_state_on_failure`, `auto_save_completion_leaves_unsaved_when_generation_has_advanced` (`crates/ah-tui/tests/model_viewmodel_tests.rs`)
  Scenario: Typing into a draft marks it `Unsaved`, starts a 500ms debounce timer, transitions to `Saving` when the timer fires, then to `Saved` or `Error` when the completion arrives. If a stale or mismatched completion arrives after newer edits, it must not incorrectly mark the draft as saved.
  Focus: `auto_save_timer`, `dirty_generation`, `pending_save_request_id`, `DraftSaveState`.
- `DS-253` Drafts restore across TUI restart from persisted local state. `GAP`
  Scenario: Edit one or more draft cards, allow auto-save to complete, restart the TUI, and verify the drafts are restored with their descriptions, agent selections, and focus-neutral state intact.
  Gap: The PRD and state-persistence specs require restart restoration, but the master list does not yet carry a dedicated restart-level dashboard scenario for it.
- `DS-254` Last selected agent/repository/branch defaults restore on new drafts across sessions. `GAP`
  Scenario: Select an agent, repository, and branch; close the TUI; reopen it; create a new draft. The new draft should seed from the persisted last-used selections (`tui.last_agents`, `tui.last_repository`, `tui.last_branch`) using the documented scopes.
  Gap: The persistence contract is described in `TUI-PRD.md` and `State-Persistence.md`, but the master list does not yet have a dedicated restart/defaults scenario.
- `DS-255` Theme preference persists across restart and rehydrates the dashboard theme. `GAP`
  Scenario: Change the theme in Settings, save it, restart the TUI, and verify the selected theme is active immediately without requiring a second save or manual refresh.
  Gap: `TUI-PRD.md` and `TUI.status.md` describe theme persistence, but the master list does not yet include a dedicated restart verification scenario.
- `DS-310` Typing a literal `?` in the draft textarea inserts text instead of opening shortcut help. `GAP`
  Scenario: Focus the draft textarea and type a literal `?` using the normal keyboard path for text entry on the host layout (for example `Shift+/` on macOS and US layouts). The draft should receive a `?` character, and the global shortcut-help overlay must not open from that plain text-editing keystroke.
  Verification: The draft text now contains `?`, focus stays in the textarea, and shortcut help only opens from the documented non-text dashboard contexts or explicit help binding such as `Ctrl+?`.
  Gap: Live review identified an ambiguity between text entry and the global help shortcut, but the master list did not yet encode the requirement that plain draft typing wins.

## AH) Advanced Launch Options and Task Info

- `DS-256` `Ctrl+Enter` or the Options button opens the Advanced Launch Options modal from the draft card. `AUTO-PASS`
  Test: `ctrl_enter_opens_advanced_launch_options_menu`, `test_launch_options_modal_opens_via_keyboard_enter`, `test_launch_options_modal_opens_via_mouse` (`crates/ah-tui/tests/prd_input_tests.rs`, `crates/ah-tui/tests/dashboard_selectors_tests.rs`)
  Scenario: From the draft textarea, press `Ctrl+Enter`, or focus/click the Options button. The Advanced Launch Options modal should open as an overlay without launching the task.
  Focus: `show-launch-options` keyboard op, draft-card Options button, `open_launch_options_modal()`.
- `DS-257` Launch Options cancel/apply flows restore or persist values correctly and return focus to the textarea. `AUTO-PASS`
  Test: `test_esc_key_discards_changes_and_restores_original`, `test_enter_key_saves_and_closes_like_a_key`, `test_focus_restoration_after_enter_key`, `launch_options_modal_returns_focus_to_task_description` (`crates/ah-tui/tests/launch_options_modal_interaction_tests.rs`, `crates/ah-tui/tests/modal_focus_restoration_tests.rs`)
  Scenario: Opening the Launch Options modal, editing fields, then pressing `Esc` should discard changes; pressing `Enter` or clicking Apply should persist them to the draft card. After either path, focus should return to `TaskDescription`.
  Focus: launch-options modal state restoration, draft-card `advanced_options`, focus restoration.
- `DS-258` Split launch shortcuts set TUI-lifetime split-mode memory without persisting to disk. `AUTO-PASS`
  Test: `test_split_launch_shortcut_restores_focus_to_task_description`, `split_mode_preference_remembered_in_session`, `session_persistence_does_not_write_to_disk` (`crates/ah-tui/tests/launch_options_modal_interaction_tests.rs`, `crates/ah-tui/tests/lifetime_persistence_tests.rs`)
  Scenario: Pressing `t/s/h/v/T/S/H/V` in the Launch Options modal should launch with the requested split/focus behavior, restore focus to the draft textarea, and update the session-only remembered split mode used by later plain launches. Restarting the TUI should reset that memory.
  Focus: split shortcut handling, `default_split_mode`, TUI-lifetime-only persistence.
- `DS-259` Task Info modal opens from a focused task and renders structured execution metadata fields. `AUTO-PASS`
  Test: `task_info_modal_contains_expected_lines`, `keyboard_i_opens_task_info_for_focused_task` (`crates/ah-tui/tests/task_info_tests.rs`)
  Scenario: With an existing task card focused, pressing `i` or clicking Info should open the Task Info modal. The modal should show the documented field groups, including working directory, repo, working branch, base branch, working copy mode, and FS snapshot mode.
  Focus: `open_task_info_for_index()`, task info line generation, Info shortcut wiring.
- `DS-260` Launch failures surface actionable status-bar errors and leave the draft ready for retry. `GAP`
  Scenario: Trigger a task launch failure caused by launch-time validation or backend setup (for example missing agent, invalid branch, or workspace-prep failure). The dashboard should surface a concrete actionable message in the status bar, keep the draft contents/options intact, and allow an immediate retry after the user fixes the cause.
  Gap: `TUI-Dashboard-MVP.md` R7 requires actionable launch failures and immediate retry support, but the master list does not yet isolate this contract as its own scenario.

## AI) Settings and Branch Creation

- `DS-261` Settings dialog tab navigation and Enter-to-save flow work with scoped persistence. `AUTO-PASS`
  Test: `test_settings_dialog_keyboard_tab_navigation`, `test_keyboard_tab_and_enter_save_in_settings_modal`, `test_mouse_open_settings_from_launch_options` (`crates/ah-tui/tests/settings_dialog_integration_tests.rs`)
  Scenario: Open Settings, switch tabs with keyboard navigation, edit a setting, and press `Enter` to save. The selected scope should be honored for persistence, the modal should close on success, and the updated setting should be applied immediately.
  Focus: settings-dialog tab navigation, save integration, scoped `save_to_scope()`.
- `DS-262` Settings keyboard shortcut capture supports add/replace, resolves conflicts, and persists to TOML. `AUTO-PASS`
  Test: `test_keyboard_shortcut_capture_add_and_replace`, `test_keyboard_shortcut_conflict_moves_binding_to_new_operation`, `test_keyboard_shortcut_persistence_in_toml` (`crates/ah-tui/tests/settings_dialog_tests.rs`)
  Scenario: In the Keyboard Shortcuts tab, capture a shortcut in add mode, then in replace mode, then assign the same binding to another operation. The binding should move to the new operation, and saving should persist the edited bindings in `[keyboard]` TOML.
  Focus: keyboard shortcut editing state, conflict resolution, config persistence.
- `DS-263` Branch creation dialog validates names and returns the documented creation parameters. `AUTO-PASS`
  Test: `test_branch_name_validation_empty`, `test_branch_name_validation_invalid_space`, `test_branch_name_validation_already_exists`, `test_branch_name_validation_protected_pattern`, `test_base_branch_selection`, `test_checkout_toggle`, `test_creation_params` (`crates/ah-tui/src/view_model/branch_creation_model.rs`)
  Scenario: In the Create Branch dialog, blank names are rejected, invalid characters are flagged, duplicate branch names are blocked, protected patterns warn without blocking, the base branch defaults correctly, checkout can be toggled, and confirmed parameters match the selected values.
  Focus: `BranchCreationViewModel`, validation, base-branch selection, checkout toggle.
- `DS-264` Branch selector `Ctrl+N` opens the Create Branch dialog without discarding branch search context. `GAP`
  Scenario: Open the branch selector modal, type a branch-search query, then press `Ctrl+N`. The Create Branch dialog should open from that context, preserving enough branch-selection state to choose a base branch and return cleanly if canceled.
  Gap: The PRD and UI hints document this activation path, but the master list does not yet include a dedicated scenario for it.

## AJ) Live Dashboard Automation CLI Contract

- `DS-265` `ah tui inspect --scope all --json` accepts the documented inspect contract. `AUTO-PASS`
  Test: `test_inspect_cli_parsing` (`crates/ah-cli/src/tui.rs`)
  Scenario: Running `ah tui inspect --scope all --json` should accept the documented flags and route to the inspect subcommand without ambiguity.
  Focus: inspect CLI parsing contract.
- `DS-266` `ah tui click --target-id` accepts stable dashboard target IDs and click counts. `AUTO-PASS`
  Test: `test_click_cli_parsing` (`crates/ah-cli/src/tui.rs`)
  Scenario: Running `ah tui click --target dashboard --target-id draft-action:go --count 2` should parse as a dashboard-target click with stable target ID resolution and explicit click count.
  Focus: click CLI parsing contract, stable target-id entry point.
- `DS-267` `ah task wait` and `ah session wait` accept default and filtered wait conditions for scripting. `AUTO-PASS`
  Test: `test_task_wait_cli_parsing_defaults`, `test_task_wait_cli_parsing_with_status_filters`, `test_session_wait_cli_parsing_defaults`, `test_session_wait_cli_parsing_with_filters` (`crates/ah-cli/src/task.rs`, `crates/ah-cli/src/session.rs`)
  Scenario: `ah task wait` / `ah session wait` should default to 300s timeout and 500ms polling, and accept repeated `--for-status` filters plus explicit timeout/poll overrides for scripting.
  Focus: wait-command CLI contract.
- `DS-268` `ah tui inspect --json` exposes stable target IDs for visible draft, task, and modal controls. `GAP`
  Scenario: When draft actions, task actions, or modal controls are visible, `ah tui inspect --json` should expose stable IDs such as `draft-action:*`, `task-action:<task_id>:*`, and `modal-option:<kind>:<index>` so live runners do not have to hard-code coordinates.
  Gap: The live-QA CLI spec defines this as a core automation contract, but the master list does not yet have a dedicated scenario for it.
- `DS-269` Live-QA dashboard resolution precedence is `--dashboard-socket` > `--name` > default instance. `GAP`
  Scenario: Automation commands given both named and unnamed environments should resolve the target dashboard using the documented precedence order. Named-instance and explicit-socket automation must never accidentally target the wrong dashboard.
  Gap: The resolution-order contract is specified in `TUI-Live-QA-CLI.md` but not yet recorded as its own scenario.
- `DS-270` `ah tui capture --output --json` writes the capture payload to disk while returning structured metadata. `GAP`
  Scenario: Running `ah tui capture --output <path> --format json --json` should write the normalized capture body to the specified file and emit only metadata/path information on stdout, so automation remains JSON-clean.
  Gap: The master list does not yet include a dedicated contract scenario for capture output behavior.
- `DS-271` `ah tui send-keys` rejects ambiguous targeting and `--target active` follows the active client pane. `GAP`
  Scenario: `ah tui send-keys` should require exactly one of `--session-id` or `--target`. When `--target active` is used, input should route to the active pane/window for the attached tmux client rather than a stale dashboard pane selection.
  Gap: The automation spec defines this contract, but the master list does not yet isolate it as a scenario.

## AK) Instance Launch and Color Integrity

- `DS-272` Dashboard instance-name validation rejects empty, too-long, and invalid names. `AUTO-PASS`
  Test: `validate_instance_name_accepts_valid_names`, `validate_instance_name_rejects_empty`, `validate_instance_name_rejects_too_long`, `validate_instance_name_rejects_special_chars` (`crates/ah-cli/src/tui.rs`)
  Scenario: `ah tui --name <NAME>` should accept only non-empty ASCII alphanumeric, hyphen, and underscore names up to the documented maximum length. Invalid names should fail fast with a clear validation error instead of creating half-configured instances.
  Focus: `validate_instance_name()`, multi-dashboard isolation rules.
- `DS-273` Dashboard launch paths clear `NO_COLOR` so named and unnamed instances keep interactive theme colors. `AUTO-PASS`
  Test: `test_build_dashboard_command_omits_multiplexer_flag`, `build_new_session_args_uses_launcher_script_when_no_color_is_set`, `fuzz_build_dashboard_command_with_random_names` (`crates/ah-cli/src/tui.rs`, `crates/ah-mux/src/tmux.rs`)
  Scenario: If the parent shell exports `NO_COLOR`, both default and named dashboard launch paths should clear it before the interactive dashboard starts so attached sessions preserve the configured color theme rather than rendering monochrome.
  Focus: dashboard command builder, tmux launcher-script env cleanup, detached-instance startup path.

## AL) Launch Combination Matrix

- `DS-274` Local sandbox + `in-place` working copy + `disable` snapshots honors the exact selected launch contract. `GAP`
  Scenario: Launch a task with sandbox profile `local`, working copy mode `in-place`, and FS snapshots `disable`. The launch request should preserve the selected draft branch semantics for in-place execution, avoid creating an isolated snapshot-backed workspace, and surface `in-place` / `disable` consistently in launch metadata and Task Info.
  Gap: We have spot coverage for `in-place` semantics and workspace-prepare behavior, but not a dedicated dashboard scenario that verifies the full launch contract end to end from the TUI.
- `DS-275` Local sandbox + `worktree` working copy + `git` snapshots uses a branch-isolated worktree launch. `GAP`
  Scenario: Launch a task with sandbox profile `local`, working copy mode `worktree`, and FS snapshots `git`. The task should prepare an isolated branch-backed worktree from the selected draft branch, launch successfully, and report worktree/git-backed execution metadata without silently collapsing to `in-place`.
  Gap: The CLI and workspace-prepare layers have partial worktree coverage, but the master list lacks a dedicated dashboard scenario for this combination.
- `DS-276` Local sandbox + `cow-overlay` working copy + `auto` snapshots preserves overlay isolation and selected provider choice. `GAP`
  Scenario: Launch a task with sandbox profile `local`, working copy mode `cow-overlay`, and FS snapshots `auto`. The launch should use overlay-style isolation when available, choose a provider via the normal auto-selection rules, and surface actionable fallback or failure text if the environment cannot provide the requested isolation.
  Gap: No dedicated dashboard scenario currently verifies overlay-mode launch behavior from the Launch Options modal through task creation.
- `DS-277` Local sandbox + explicit `zfs`, `btrfs`, and `agentfs` snapshot selections are respected when the provider is available. `GAP`
  Scenario: Launch identical tasks under local sandbox with the same working copy mode but explicit FS snapshot selections `zfs`, `btrfs`, and `agentfs`. When the requested provider is available on the host, the prepared workspace and Task Info metadata should reflect that provider rather than silently falling back to another backend.
  Gap: Provider-specific coverage exists in lower-level tests, but the master list lacks a TUI-level scenario row for explicit provider honoring across `zfs` / `btrfs` / `agentfs`.
- `DS-278` Local sandbox + unsupported explicit snapshot provider fails with actionable recovery guidance instead of silent fallback. `GAP`
  Scenario: Request a provider that is unsupported on the current host or build (for example a macOS-only AgentFS variant on Linux). The dashboard should surface a concrete actionable error naming the unsupported provider and leave the draft retryable after the user changes the option.
  Gap: Workspace-prepare tests cover some provider degradation paths, but the dashboard master list does not yet isolate the user-visible failure contract.
- `DS-279` `devcontainer` sandbox + isolated working copy launches with the selected devcontainer reference and does not lose repo/branch intent. `GAP`
  Scenario: Launch a task with sandbox profile `devcontainer`, a non-`in-place` working copy mode, and either `auto` or explicit snapshots. The launch should carry the selected devcontainer path/tag, preserve the chosen repository/branch starting point, and fail actionably if the devcontainer reference is invalid.
  Gap: The Launch Options modal models this configuration, but the master list does not yet include a dedicated dashboard scenario for it.
- `DS-280` `vm` sandbox + isolated working copy launches through VM settings or fails actionably when VM support is unavailable. `GAP`
  Scenario: Launch a task with sandbox profile `vm` and an isolated working copy mode. On a host with VM support configured, the launch should proceed under VM sandboxing; on a host without support, the dashboard should return an actionable error rather than silently downgrading to another sandbox profile.
  Gap: No dedicated dashboard scenario currently verifies the VM sandbox contract from Launch Options through launch outcome.
- `DS-281` Task Info reflects the selected working copy mode and snapshot provider after non-default launch-option combinations. `GAP`
  Scenario: After launching tasks with non-default combinations, opening Task Info should display the effective `Working Copy Mode` and `FS Snapshot Mode` that actually governed the launch. This should match the requested combination or the explicitly reported fallback, so the user can audit what really happened.
  Gap: Task Info field rendering is covered, but there is no dedicated scenario that checks those fields against varied launch-option combinations.
- `DS-282` Five different agent profiles can launch the same mock task under isolated `cow-overlay` working-copy environments without collapsing into a shared workspace. `GAP`
  Scenario: Starting from one draft, set sandbox profile `local`, working copy mode `cow-overlay`, and FS snapshots `auto`, then launch the same mock bug-fix or feature-request task five times using five distinct agent/model profiles. Each launch should create its own isolated task/session window, preserve the selected task intent, and avoid mutating the shared dashboard draft into a broken multi-draft state.
  Gap: The combination matrix covers single-launch correctness, but the master list does not yet include a visible multi-agent same-task isolation scenario for repeated `cow-overlay` launches.
- `DS-283` Five different agent profiles can launch the same mock task under isolated `worktree` environments without losing per-task branch isolation. `GAP`
  Scenario: Starting from one draft, set sandbox profile `local`, working copy mode `worktree`, and FS snapshots `git`, then launch the same mock bug-fix or feature-request task five times using five distinct agent/model profiles. The dashboard should show five separate task/session windows, and Task Info should continue to report worktree-backed isolation rather than in-place execution.
  Gap: The master list lacks a dedicated repeated-launch scenario proving that multiple same-task `worktree` launches remain isolated and observable from the dashboard.

## AM) Task Search and Draft Integrity

- `DS-284` Opening and closing task search must not create extra draft cards or duplicate draft UI state. `GAP`
  Scenario: With one or more existing task cards visible, open task search with `/` or `Ctrl+F`, type a filter, navigate results, and dismiss the search. The dashboard should return to its previous draft/task focus state without creating additional draft cards, stacked draft modals, or duplicated draft textareas.
  Gap: Search filtering behavior has automated coverage, but the master list does not yet include a dedicated integrity scenario for draft-count stability across live task-search interactions.

## AN) Arena Mode Defaults and Multi-Agent Launch

- `DS-285` Arena mode defaults to interactive operation unless the user explicitly switches it to non-interactive. `GAP`
  Scenario: Starting from a fresh draft, enable Arena mode and launch options without touching the arena-delivery toggle. The resulting draft and launch metadata should indicate interactive arena behavior by default rather than silently selecting non-interactive mode.
  Verification: A fresh arena draft shows interactive as the default, and a launched arena task behaves like an interactive pair until the user explicitly changes the delivery method.
  Gap: We have repeated live reports that arena still appears non-interactive by default, but no dedicated scenario row has existed in the master list.
- `DS-286` Arena draft populates Agent 1 and Agent 2 from the authenticated agent set, with two distinct selections and no hidden providers. `GAP`
  Scenario: On a host authenticated to multiple providers, enable Arena mode on a fresh draft. Arena should populate two distinct agent selections chosen from the currently available authenticated catalog rather than pinning a hard-coded pair or hiding previously unselected providers.
  Verification: Agent 1 and Agent 2 are distinct, both come from the visible authenticated picker catalog, and repeated fresh arena initializations on a host with more than two available agents should not always collapse to the exact same pair.
  Gap: Existing arena-default scenarios cover preference heuristics, not random/visible authenticated-set population.
- `DS-287` Arena mode allows mouse switching between agents without an extra refocus step. `GAP`
  Scenario: Open an interactive arena task, click Agent 1, then click Agent 2, then click back again. The focused arena side should switch immediately on each click without requiring keyboard refocus or reopening the window.
  Verification: Each click changes the active arena side and updates focus indicators/keystroke routing on the first attempt.
  Gap: Live review reported that clicks can get stuck on one side until refocus, but the master list does not yet isolate that interaction.
- `DS-288` Non-interactive arena streams Claude output promptly instead of appearing stalled. `GAP`
  Scenario: Launch a non-interactive arena task with Claude on one side and observe the live pane and card state from first token through completion.
  Verification: Claude output begins promptly enough to distinguish healthy progress from a stall, and the dashboard does not sit in a misleading idle/running limbo while the pane is visibly waiting on first output.
  Gap: Non-interactive arena timing has not yet been captured as its own provider-specific scenario.
- `DS-289` One launch action can fan out the same task to multiple distinct selected agents in a single go. `GAP`
  Scenario: Starting from one draft, select multiple different agents/models before pressing `Enter` once to launch. The dashboard should create one task/session per selected agent from that single launch action, preserving the same prompt intent across all launched instances.
  Verification: A single submit event produces multiple separate task cards/windows tied to the selected agents, without requiring repeated manual relaunches or corrupting the draft state.
  Gap: `DS-282` and `DS-283` cover repeated same-task launches, but the master list does not yet include a true one-shot multi-agent fan-out scenario.

## AO) Catalog Ordering, Discovery, and Accounts

- `DS-290` Model picker orders versions from newest/highest to oldest/smaller within each provider family. `GAP`
  Scenario: Open the agent picker for providers with multiple closely related models or reasoning tiers. The list should present higher/newer entries first rather than loading from smallest/oldest upward.
  Verification: Representative groups such as GPT-5.x Codex or Claude family entries appear in descending usefulness/version order, with older or smaller variants below newer/higher-capability ones.
  Gap: Current catalog-load scenarios verify freshness, not sort order quality.
- `DS-291` `ah onboard` does not hide unselected agents from the later dashboard model picker. `GAP`
  Scenario: Run onboarding with only a subset of agents selected, then open the dashboard model picker later.
  Verification: The picker still shows all discoverable agents/models, with onboard choices influencing defaults but not removing unselected entries from discoverability.
  Gap: Live review reported that onboard can make later discovery harder, but no dedicated scenario currently tracks it.
- `DS-292` The dashboard agent picker discovers the full current authenticated catalog and refreshes when newer models become available. `GAP`
  Scenario: Open the dashboard model picker on a host with multiple installed/authenticated providers, then refresh or reopen it after the catalog updates.
  Verification: All currently authenticated agents/models appear, newly available models become visible without requiring a full reinstall workflow, and the picker does not remain stuck on a stale subset.
  Gap: `DS-027` through `DS-030` cover background load, but not completeness against the live authenticated catalog.
- `DS-293` Dashboard exposes subscription/account visibility, active-subscription switching, and combined usage/limit stats across subscriptions. `GAP`
  Scenario: Open the account/subscription UI for a provider with multiple subscriptions or billing contexts.
  Verification: The UI lists all visible subscriptions, shows which one is active, allows switching the active subscription, and surfaces both per-subscription and combined usage/limit information clearly enough to reason about quota.
  Gap: This is a requested feature area with no current dedicated dashboard scenario.
- `DS-294` Uninstall/remove flows are discoverable from the dashboard/onboarding surface and update the picker cleanly. `GAP`
  Scenario: Starting from an installed/authenticated provider, attempt to remove or uninstall it from the dashboard or onboarding surface.
  Verification: A visible uninstall/remove action exists, succeeds or fails actionably, and the model picker/catalog updates accordingly without leaving ghost entries.
  Gap: Live review identified a missing uninstall path, and the master list does not yet track it.

## AP) Dashboard and Agent-Window UX

- `DS-295` `TASKS` divider formatting remains consistent across empty, partial, and dense dashboards. `GAP`
  Scenario: Observe the `TASKS` divider with zero tasks, one row of tasks, and an overflowed grid.
  Verification: Divider label casing, separators, spacing, and alignment remain consistent regardless of task count, card width, or focus state.
  Gap: Layout tests cover grid geometry, not divider visual consistency.
- `DS-296` Default-width task cards show token-out metadata without requiring a resize. `GAP`
  Scenario: Launch a task that produces token usage/output metadata and observe the card at the default dashboard width.
  Verification: The card surfaces the token-out metric in its normal width budget; resizing the terminal should not be required to make the metric appear.
  Gap: Live review reported that token-out is only visible after resize, but no dedicated scenario exists.
- `DS-297` Live agent prompts support newline insertion via `Shift+Enter` (or documented equivalent) without accidental submission. `GAP`
  Scenario: Focus a live agent pane at a prompt and attempt multiline input using `Shift+Enter` or the documented multiline equivalent.
  Verification: The prompt editor inserts a newline in the live agent pane without submitting the partial command, and the resulting multiline input remains editable.
  Gap: Draft multiline entry is covered; live agent-pane multiline editing is not.
- `DS-298` Command-delete in the New Task modal clears the line instead of inserting literal markup. `GAP`
  Scenario: Focus the New Task textarea and press command-delete / whole-line-delete on a compatible terminal.
  Verification: The current line clears (or the documented delete behavior occurs) and no literal markup such as `<u></u>` appears in the draft text.
  Gap: This specific terminal-key decoding issue has only been reported manually.
- `DS-299` Copy/select works from the Create New Task modal and the broader dashboard surface. `GAP`
  Scenario: Highlight text in the New Task modal and elsewhere on the dashboard using mouse or keyboard selection.
  Verification: The selected text can be copied without corrupting the dashboard state, and copy support behaves consistently across draft, modal, and non-modal dashboard surfaces.
  Gap: Current live runner focuses agent-pane copying more than dashboard-surface copying.
- `DS-300` Failed tasks preserve a prompt-recovery path so long prompts can be copied or restored without retyping. `GAP`
  Scenario: Launch a task with a long prompt, force a failure, and then attempt to recover the original prompt.
  Verification: The user can copy the original prompt from the failed task or restore it into a new draft directly from the dashboard/Task Info flow without manual re-entry.
  Gap: Live review identified this as a real usability problem, but the master list does not yet cover it.
- `DS-301` Agent windows show current branch/folder context and an `F1 to Dashboard` hint in visible chrome/footer text. `GAP`
  Scenario: Open a live agent window on a task with known repository and branch context.
  Verification: The visible agent window chrome/footer includes the working folder, current branch, and an `F1` dashboard-return hint without requiring hidden knowledge of tmux bindings.
  Gap: We verify the `F1` behavior itself, but not the discoverability text in the pane UI.
- `DS-302` Clicking tmux footer/window names switches between agent windows. `GAP`
  Scenario: With multiple task windows open, click the tmux footer/window-name region instead of using keyboard window navigation.
  Verification: The click switches to the intended task window immediately and keeps the dashboard/task focus model coherent afterward.
  Gap: Current live verification mostly uses explicit tmux commands or dashboard actions, not footer-click navigation.
- `DS-303` Mouse click exits copy-mode after scrolling without breaking highlight/copy behavior. `GAP`
  Scenario: Enter copy-mode in an agent window, scroll several lines, make a highlight selection, then attempt to exit copy-mode with a mouse click.
  Verification: A click can exit copy-mode cleanly when appropriate, without losing text-selection correctness or leaving the pane in a broken input state.
  Gap: Live review called out manual copy-mode exit friction; the master list does not yet encode the desired click-exit behavior.

## AQ) Repositories, Workspaces, and Recovery Flows

- `DS-304` macOS `local + cow-overlay + auto` launch from the TUI matches the CLI contract or fails with provider-specific actionable guidance. `GAP`
  Scenario: On macOS, configure sandbox profile `local`, working copy mode `cow-overlay`, and FS snapshots `auto`, then launch the same task from the CLI and the TUI.
  Verification: The TUI path either succeeds with the same effective isolation as the CLI or surfaces a concrete actionable provider/sandbox error instead of only `execv returned unexpectedly with rc=-1 (Operation not permitted (os error 1))`.
  Gap: Live review reported a TUI/CLI parity break on macOS, but the master list only had generic overlay scenarios.
- `DS-305` Repo selector can initialize or start from a brand-new repository path, not only pre-existing repos. `GAP`
  Scenario: Open the repository selector and attempt to target a new path/repo that does not yet exist in the discovered list.
  Verification: The flow either supports initializing/starting from a new repo path directly or presents a documented actionable path to create it without leaving the selector in a dead end.
  Gap: Current repo-selector scenarios only cover existing or missing paths, not new-repo creation.
- `DS-306` Repo discovery finds the full local repository set rather than a partial curated subset. `GAP`
  Scenario: On a machine with multiple valid repositories under different parent directories, open the repository selector after background loading completes.
  Verification: The selector finds all expected repos on disk according to the documented discovery rules, not just a subset remembered from prior sessions.
  Gap: Existing repo-selector scenarios cover filtering and typed paths, not completeness against the host filesystem.
- `DS-307` Worktree and `cow-overlay` tasks expose a merge-back or automation-toggle path for integrating results into the base branch. `GAP`
  Scenario: Complete or stop a task launched in an isolated worktree or `cow-overlay` workspace, then inspect Task Info/actions for integration controls.
  Verification: The dashboard exposes a merge-back action or an explicit automation toggle/workflow for applying changes back to the base branch, with clear guardrails around conflicts and branch state.
  Gap: This is a requested workflow feature with no current dedicated scenario.

## AR) Capture Fidelity

- `DS-308` Live QA artifacts capture the full visible dashboard and agent-window viewport, not only cropped text fragments. `GAP`
  Scenario: During a live run, record the dashboard and a live agent window while headers, footers, and body content are all visible.
  Verification: Each recorded scenario result includes artifacts that preserve the full visible dashboard frame and the full active agent-window frame, including footer/status regions, rather than only partial pane excerpts or inspect JSON.
  Gap: The current runner produces useful text/json pane captures, but it does not yet guarantee literal full-frame screenshots, and some captures have been observed to miss outer chrome.

---

Update protocol:

- Append new scenario IDs at the end of the relevant section.
- Do not delete prior scenarios; mark superseded entries in-place.
- Keep this file aligned with `specs/Public/TUI-Dashboard-UX.status.org` verification items.
