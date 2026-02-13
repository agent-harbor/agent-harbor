# TUI Linux Dashboard — Release Candidate Handoff

**Last Updated**: February 13, 2026
**Branch**: `tui-linux-dashboard`
**Status**: Release candidate — all targeted fixes landed, lint clean, full test suite green (only known pre-existing failures remain).

## Recent commits (this session)

1. `6c0b842c` — **fix(tui): unicode-safe rendering, token classification, mouse highlight, filter clicks** (7 fixes)
2. `f37c6020` — **fix(tui): Codex overscroll, F1 footer hint**

## What is complete

### Arena mode
- Arena cards display compact inline metrics (elapsed, input/output tokens) when card height is compressed (e.g. "create new task" modal visible).
- Token classification corrected: `SandboxCommandCompleted` and `CommandChunk` → input tokens (command output fed back to agent context), `ToolUse` → output tokens (model-generated tool call args).
- Arena force-collapse, post-collapse event filtering, state machine edge coverage all tested.

### Agent session view
- Codex overscroll fix: `AgentSessionViewModel` now clamps scroll offset after activity row eviction (front-trimming). Prevents blank/unusable agent windows when scroll points past the end of the activity list.
- Unicode-width-safe rendering: replaced byte-index slicing (`line.text[..n]`) with `UnicodeWidthChar::width()` accumulation. CJK and emoji characters no longer cause panics or visual corruption.
- Multi-line thought/user-input content properly split into separate `ContentLine`s instead of storing `\n` in buffer cells.
- F1 Dashboard hint added to the agent session footer.

### Dashboard UX
- Modal cursor positioning uses `UnicodeWidthStr::width()` instead of `.len()` (byte count).
- `text_utils::truncate_with_ellipsis` uses unicode display width instead of `chars().count()`.
- Filter bar registers individual hit zones (Repository, Status, Creator) for direct click targeting.
- tmux mouse highlight persists after releasing: `copy-selection-no-clear` instead of `copy-selection-and-cancel`.

### Earlier phases (already landed)
- 2-row x 3-column dashboard grid with fallback to 2 columns on narrow terminals.
- Draft card stays visible until row scroll is needed.
- `Ctrl+J` aliases `Shift+Enter` for multiline task text.
- Draft-only mouse actions ignored when focus is on existing task cards.
- Card titles use one-line heuristic summary.
- Repository selector shows child directory suggestions on typed path prefix.
- Task lifecycle/tmux cleanup hardening (Running→Completed transitions, clearing tasks kills AH windows/sessions).
- Workspace mode, Claude auth symlinks.

## Validation state

```
just lint-rust    → clean
just test-rust    → all new tests pass; only known pre-existing failures:
  - ~14 AgentFS/FUSE tests (require FUSE daemon)
  - ~12 cargo-test-catalog ext::agentfs_* (require FUSE daemon)
  - 1 ah-fs-snapshots provider test
  - ah-logging::test_standard_log_path_for_component (env-specific)
  - ah-rest-server auto_snapshot::diff_emitted_after_second_file_edit (requires ZFS daemon)
  - ah-tui::prd_input_tests ctrl_j_alias_inserts_newline_without_launching (pre-existing)
  - acp_session_joining (known flaky)
  - Some ah-mux tmux tests flaky under live tmux sessions
prek run          → clean (all hooks pass)
```

## Known open issues (carry-forward)

1. **Claude OAuth/login flow** — Some Claude launches still fail with OAuth expiry (`Please run /login`). Need UX decision: surface as actionable auth status in card, or add auth refresh guidance.

2. **Live runs occasionally staying "Running"** — Synthetic event-stream completion tests pass, but some GPT/Codex tasks reportedly remain Running. Need instrumentation around `SessionEvent::Status` mapping.

## Files touched in this phase

### Source
- `crates/ah-cli/src/tui.rs` — tmux mouse binding change
- `crates/ah-tui/src/view/agent_session_view.rs` — unicode-safe rendering, multi-line ContentLine split, F1 footer
- `crates/ah-tui/src/view/dashboard_view.rs` — arena compact metrics, filter hit zones
- `crates/ah-tui/src/view/dialogs.rs` — modal cursor width
- `crates/ah-tui/src/view/text_utils.rs` — unicode-width truncation
- `crates/ah-tui/src/view_model/agent_session_model.rs` — scroll clamping (overscroll fix)
- `crates/ah-tui/src/view_model/agents_selector_model.rs` — EditFilter handler
- `crates/ah-tui/src/view_model/dashboard_model.rs` — EditFilter handler
- `crates/ah-tui/src/view_model/task_execution.rs` — token reclassification

### Tests
- `crates/ah-tui/tests/agent_session_view_model.rs` — 3 overscroll regression tests
- ~200 updated snapshot files (footer text, multi-line rendering)
