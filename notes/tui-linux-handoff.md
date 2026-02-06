# TUI Linux Handoff (tmux workflow)

**Last Updated**: February 6, 2026  
**Branch**: `tui-linux-dashboard`  
**Validation baseline**: New/updated targeted tests are passing; run full suite before next handoff (`just test-rust`, `just lint-rust`, `prek run`).

## What is complete in this branch

- Dashboard grid behavior:
  - 2 rows x up to 3 columns where width permits.
  - Fallback to 2 columns on narrower terminals.
  - Draft card stays visible until row scroll is actually needed.
- Draft input + click context hardening:
  - `Ctrl+J` aliases `Shift+Enter` for multiline task text in terminals that drop Shift on Enter.
  - Draft-only mouse actions (repo/branch/model/launch-options/launch/arena toggle) are ignored when focus is on existing task cards.
- Task titles:
  - Card titles now use a one-line heuristic summary (skips generic openers and strips markdown/list prefixes).
- Repository selector UX:
  - Typed path prefixes and directory-level input now show child directory suggestions.
  - Suggestions intentionally filter out files.
- Task lifecycle/tmux cleanup hardening:
  - Added regression coverage for Running -> Completed transitions when terminal status events arrive.
  - Added regression coverage for closed event streams falling back to Failed.
  - Clearing tasks now cleans AH windows via name matching and pane metadata tags.
  - Clearing last task and exiting dashboard now also kills `ah-task-*` tmux sessions.

## Known open issues (needs live manual reproduction)

1. Claude OAuth/login flow:

- Some Claude launches still fail with OAuth expiry (`Please run /login`) despite local login state.
- Need explicit UX decision: surface as actionable auth status in card, and/or add auth refresh guidance in dashboard status line.

2. Live successful runs occasionally staying "Running":

- Synthetic event-stream completion tests pass.
- In real runs, some GPT/Codex tasks reportedly remain Running and never flip to Completed/Clear.
- Need instrumentation around incoming `SessionEvent::Status` and any provider-specific terminal-state mapping gaps.

## Repro + debug checklist for next agent

- tmux hygiene inspection:

```bash
tmux list-sessions -F '#S'
tmux list-windows -a -F '#S:#I:#W'
tmux list-panes -a -F '#{session_name}:#{window_index}\t#{pane_title}\t#{@ah_task_id}\t#{@ah_session_id}'
```

- Focused targeted regressions:

```bash
just test-rust-single ctrl_j_alias_inserts_newline_without_launching
just test-rust-single draft_modal_mouse_actions_are_ignored_when_existing_task_is_focused
just test-rust-single repository_modal_suggests_directories_for_typed_path_prefix
just test-rust-single repository_modal_lists_child_directories_when_typing_directory_level
just test-rust-single task_transitions_to_completed_when_event_stream_reports_terminal_status
just test-rust-single delete_current_task_kills_window_discovered_from_pane_metadata
just test-rust-single delete_current_task_kills_ah_task_sessions_when_last_task_removed
```

- Full branch validation before commit:

```bash
just test-rust
just lint-rust
prek run
```

## Suggested continuation plan

1. Add temporary debug logging around task status event ingestion and task-card state transitions in `ViewModel` for live runs.
2. Reproduce one successful Codex run that remains Running; capture event trace and identify missing terminal transition.
3. Reproduce Claude expired-token flow and decide expected UX (inline card state, status bar message, retry/login affordance).
4. Add regression tests for any new event-mapping/auth-handling behavior.

## Primary files touched in this phase

- `crates/ah-tui/src/view_model/agents_selector_model.rs`
- `crates/ah-tui/src/view_model/task_title.rs`
- `crates/ah-tui/tests/prd_input_tests.rs`
- `crates/ah-tui/tests/task_launch_defaults_tests.rs`
- `crates/ah-tui/tests/repository_path_entry_tests.rs`
- `crates/ah-tui/tests/dashboard_mouse_context_tests.rs`
- `specs/Public/TUI-Dashboard-MVP.md`
- `specs/Public/TUI-Dashboard-UX.status.org`
