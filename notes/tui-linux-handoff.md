# TUI Linux Handoff (tmux workflow)

**Last Updated**: February 10, 2026  
**Branch**: `tui-linux-dashboard`  
**Validation baseline**: 5x live-loop scenario evidence remains green; full `just test-rust` and `just lint-rust` pass under isolated build settings (`CARGO_TARGET_DIR=/tmp/ah-target-full` / `/tmp/ah-target-lint`), while `prek run --all-files` is still blocked by existing cspell findings in historical trace artifacts/status notes.

## Latest updates (2026-02-10)

- full-sweep status refresh:
  - `specs/Public/TUI-Dashboard-Test-Scenarios.md` and `specs/Public/TUI-Dashboard-Live-Scenario-Loop.status.org` now reflect the current state: all dashboard scenarios closed with live 5x evidence, explicit skip set unchanged, and targeted validation rows updated.
- integration failure triage closure (targeted reruns):
  - `just test-rust-package acp-client-runs-scenario e2e_translation_streaming_fidelity` passed after initialize-flake retry hardening.
  - `just test-rust-package cargo-test-catalog ext::agentfs_` passed with explicit precondition/platform skip handling in external harness.
  - `just test-rust-package agent-activity-integration` passed (`214/214`).
- command-trace e2e stability hardening:
  - increased shim connect retry budget in `crates/ah-command-trace-shim/src/posix.rs` (`50x10ms -> 200x20ms`) to tolerate transient socket readiness/backpressure under heavy workspace load.
  - added dedicated nextest scheduling/timeout override for `ah-command-trace-e2e-tests` in `.config/nextest.toml` (test-group cap + longer slow-timeout in default profile).
  - added `nested-cargo` nextest group/overrides in `.config/nextest.toml` for `mock-agent::run_smoke_via_just` and `tui-testing::test_cli_client_help` to avoid lock contention during full workspace runs.
  - repeated default-profile stress replay of the formerly flaky test cluster (`bridge_handles_multiple_commands`, shim smoke/socket, shim stress, shell+interpreter, mixed output) passed 3 consecutive runs (`5/5` each run).
- additional flake hardening:
  - added one-retry wrappers for transient ACP initialize shutdowns in `tests/e2e-tests/acp-client-runs-scenario/tests/live_translation.rs` and `tests/e2e-tests/acp-client-runs-scenario/tests/live_api_styles.rs`.
  - hardened `libah-expected-events-notifier` FFI/Rust socket loops for scheduler stalls (`100ms` -> `1s` read timeout + short idle backoff).
  - reduced nested Cargo invocation pressure in `crates/tui-testing/src/integration_tests.rs` by preferring direct `tui-testing-cmd` binary execution.
- validation gate reruns:
  - full `just test-rust --hide-progress-bar --status-level fail` passed (`5169 passed, 92 skipped`) under `CARGO_TARGET_DIR=/tmp/ah-target-full`.
  - `just lint-rust` passed with clean clippy artifact dir (`CARGO_TARGET_DIR=/tmp/ah-target-lint`).
  - strict targeted clippy rerun passed for `agent-activity-integration` after fixing `needless_return` in `e2e_tracing_scenarios.rs`.
  - `prek run --all-files` currently fails only on pre-existing cspell findings in generated trace artifacts and status notes; code-path clippy blockers from this fix batch are resolved.
- startup smoke re-check:
  - `./target/debug/ah tui --multiplexer tmux` succeeds.
  - `env PATH=/opt/homebrew/bin:/usr/bin:/bin ./target/debug/ah tui --multiplexer tmux` succeeds (socket-aware attach hint path).

## Latest updates (2026-02-09)

- tmux startup hardening (DS-097):
  - `ah tui` now prefers a healthy tmux binary when PATH-leading tmux fails with `server exited unexpectedly` on default socket.
  - If all discovered tmux binaries fail on default socket but can start on isolated sockets, `ah tui` now falls back to a dedicated tmux socket (`AH_TMUX_SOCKET`, internally `tmux -L ...`).
  - Attach/help output now prints the correct socket-aware command when fallback is active.
- full scenario loop refresh (sections A..K):
  - Re-ran live baseline + baseline/fuzz loops for all runnable non-superseded dashboard scenarios with fresh 2026-02-09 trace bundles.
  - User-directed skips applied for branch/options scenarios (`DS-010`, `DS-038`, `DS-039`, `DS-040`, `DS-077`).
  - Linux-only AgentFS scenario (`DS-078`) was explicitly recorded as platform-skipped on this macOS host.
  - Global audit summary: `artifacts/tui-dashboard-trace-loops/AUDIT/2026-02-09T05-59-27Z/SUMMARY.md` (`90 PASS / 7 SKIPPED / 0 FAIL`).
- environment note for test execution on this host:
  - `ah-tui` integration test binaries can deadlock in startup/list mode unless `STACKABLE_PROPAGATION_HOOKS=0` is set; loop runs used this env override consistently.
  - even with `STACKABLE_PROPAGATION_HOOKS=0`, long `cargo-nextest` list/enumeration phases can still hang for workspace/package runs on this host (`just test-rust`, `just test-rust-package ah-tui ...`), and `just lint-rust` can stall in long-lived sleeping build scripts (`cargo-clippy -> cargo check`).
- Repro/verification:
  - `env PATH=/opt/homebrew/bin:/usr/bin:/bin /opt/homebrew/bin/tmux list-sessions` still reproduces `server exited unexpectedly`.
  - `env PATH=/opt/homebrew/bin:/usr/bin:/bin ./target/debug/ah tui` now succeeds (in non-TTY env it prints socket-aware attach hint).

## What is complete in this branch

- Dashboard grid behavior:
  - Dense grid uses up to 2 columns and up to 4 rows (dynamic card height; up to 8 visible cards) when space allows.
  - Fallback to 1 column on narrow terminals.
  - Draft card stays visible until row scroll is actually needed.
- Draft input + click context hardening:
  - `Ctrl+J` aliases `Shift+Enter` for multiline task text in terminals that drop Shift on Enter.
  - Draft-only mouse actions (repo/branch/model/launch-options/launch/arena toggle) are ignored when focus is on existing task cards.
- Task titles:
  - Card titles now use a one-line heuristic summary (skips generic openers and strips markdown/list prefixes).
- Repository selector UX:
  - Typed path prefixes and directory-level input now show child directory suggestions.
  - Suggestions intentionally filter out files.
- tmux ergonomics:
  - Session viewer disables crossterm mouse capture in tmux so scrollback selection and copy-mode work reliably.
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
just test-rust-single dashboard_grid_uses_two_columns_when_width_allows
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
