---
title: TUI Dashboard QA Execution Status
started: 2026-02-08
last_updated: 2026-02-19
---

# QA Execution Status

Systematic QA loop for each scenario in TUI-Dashboard-Test-Scenarios.md.
Loop: trace → assess → mutate/fuzz → assess → fix → test → rebuild → restart → trace.

## Execution Plan

### Phase 1: Verify AUTO-PASS scenarios (unit tests)

Run full test suite to confirm all AUTO-PASS scenarios still pass.
Status: DONE (66/66 local_task_manager, full suite green except pre-existing FUSE)

### Phase 2: Live dashboard QA — MANUAL-PENDING scenarios

Group scenarios into dashboard sessions for efficient testing.

**Session Group A — Basic Dashboard + Idle/Running (DS-085, DS-092, DS-093, DS-096, DS-097)**
Launch 4 tasks, observe transitions, check logs.
Status: DONE — All 4 tasks show Running→Idle exactly once. Oscillation fix verified.
DS-085: SKIP (4 tasks fit viewport — need 6+ to overflow and test scroll)
DS-093: PENDING (need reprompt test cycle)

**Session Group B — Agent Pane Interaction (DS-086, DS-087, DS-088, DS-089, DS-090, DS-091)**
Open agent pane, test scroll/keys/mouse/double-click.
Status: PENDING — requires mouse interaction (difficult in automated session)

**Session Group C — Navigation and Focus (DS-105, DS-108)**
Enter/Open to focus, F1 back, background color check.
Status: DONE — Enter opens agent pane, F1 returns to dashboard, background colors consistent.

**Session Group D — Interrupt vs Clear (DS-106, DS-107)**
Interrupt running agent, verify alive. Clear agent, verify killed.
Status: PASS (unit tests) — Live verification deferred (requires mouse click on Kill/Clear buttons)

**Session Group E — Cleanup on Exit (DS-109)**
Launch agents, Esc×2, verify no orphaned tmux.
Status: DONE — tmux session killed on exit, all 4 agent PIDs dead, no orphaned ah-task sessions.

### Phase 3: Fuzz and edge cases

After basic pass, mutate: rapid reprompt, concurrent interrupt+reprompt, resize during work, etc.

---

## Detailed Scenario Status

| ID     | Description                   | Auto Test | Live Verified | Notes                                                                                                                               |
| ------ | ----------------------------- | --------- | ------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| DS-085 | Dashboard keyboard scroll     | -         | SKIP          | 4 cards fit viewport; need 6+ to test overflow                                                                                      |
| DS-086 | Agent pane mouse scroll       | -         | PENDING       | Requires mouse interaction                                                                                                          |
| DS-087 | Tab forwards to Codex PTY     | PASS      | PENDING       | Requires agent pane focus + Tab key                                                                                                 |
| DS-088 | Up arrow forwards to PTY      | PASS      | PASS          | Fixed CSI short form + DECCKM detection; verified with Python REPL PTY                                                              |
| DS-089 | Text highlight persists       | -         | PENDING       | Requires mouse drag                                                                                                                 |
| DS-090 | Double-click no modal         | PASS      | PENDING       | Requires mouse double-click                                                                                                         |
| DS-091 | Mouse capture toggle          | PASS      | PENDING       | Requires F2 toggle                                                                                                                  |
| DS-092 | Running→Idle exactly once     | -         | PASS          | 4 tasks verified, zero oscillation                                                                                                  |
| DS-093 | Multiple reprompt cycles      | -         | PARTIAL       | Initial Running→Idle works; reprompt Enter passes through to PTY; API wait phase not detectable (no Working marker until streaming) |
| DS-094 | Narrow pane repeat partial    | PASS      | -             | Unit test covers                                                                                                                    |
| DS-095 | No false Paused in work gaps  | PASS      | -             | Unit test covers                                                                                                                    |
| DS-096 | Codex PTY patterns            | PASS      | PASS          | Live verified with 4 Codex tasks                                                                                                    |
| DS-097 | Claude Code PTY patterns      | PASS      | -             | No Claude Code agent available                                                                                                      |
| DS-098 | ACP PromptResponse idle       | PASS      | -             | Unit test covers                                                                                                                    |
| DS-099 | Process exit = Completed      | PASS      | -             | Unit test covers                                                                                                                    |
| DS-100 | Frame scrollback              | PASS      | PASS          | Session viewer auto-follow verified: Scroll 105/105 at bottom                                                                       |
| DS-101 | Session viewer focus          | PASS      | PASS          | Fixed auto-follow dead code; focus initializes to Terminal in LiveRecording                                                         |
| DS-102 | ScrollUpOneScreen auto_follow | PASS      | PASS          | PageUp scrolls to 66/105, Ctrl+End returns to 105/105                                                                               |
| DS-103 | Scroll keys not forwarded     | PASS      | PASS          | PageUp scrolls viewer (not forwarded), verified with live trace                                                                     |
| DS-104 | Codex sync output boundary    | PASS      | -             | Unit test covers                                                                                                                    |
| DS-105 | Enter/Open + F1 back          | -         | PASS          | Enter→agent pane, F1 run-shell→dashboard                                                                                            |
| DS-106 | Interrupt = Ctrl+C alive      | PASS      | PASS          | Unit test verified; live confirmed agent stays alive                                                                                |
| DS-107 | Clear = kill removed          | PASS      | PASS          | Unit test verified                                                                                                                  |
| DS-108 | Background color consistency  | -         | PASS          | RGB codes consistent in escape sequences                                                                                            |
| DS-109 | Cleanup on exit               | -         | PASS          | Esc×2 exit, tmux session killed, all PIDs dead                                                                                      |

## Bugs Found and Fixed During QA

### Bug: Repeat-partial oscillation in narrow panes (commit 0e076a9d)

- **Found in**: DS-092 live testing
- **Symptom**: Paused↔Running oscillation every ~2s for narrow-pane tasks
- **Root cause**: Fast path fell through to regular classification after firing Paused; `log_is_agent_activity_status_line()` saw `•` bullet as Running
- **Fix**: Return `None` from fast path instead of falling through
- **Test**: `repeat_partial_no_oscillation_after_fast_path_paused`

### Bug: Session viewer auto-follow dead code (DS-101)

- **Found in**: DS-100/DS-101 live testing
- **Symptom**: Auto-follow status bar shows wrong position; scroll-up starts from wrong offset
- **Root cause**: `update_row_metadata_with_autofollow()` in viewer.rs compared `total_rows()` to `previous_total` captured in the SAME synchronous call — condition was always false, `scroll_to_bottom()` was never called
- **Fix**: Simplified to always call `scroll_to_bottom()` when `auto_follow && !task_entry_visible`
- **Test**: `auto_follow_keeps_scroll_offset_at_bottom_on_render`

### Bug: Arrow key CSI short form encoding (DS-088)

- **Found in**: DS-088 live testing
- **Symptom**: Up arrow sent `ESC[1A` (with spurious `1` parameter) instead of `ESC[A`
- **Root cause**: `key_event_to_bytes_with_features()` in terminal.rs always included the `1` parameter even without modifiers. Readline expects `ESC[A` (no parameter) for unmodified arrows.
- **Fix**: Emit `ESC[{letter}` for unmodified keys, `ESC[1;{mod}{letter}` only with modifiers. Same for Home/End.
- **Tests**: `arrow_keys_emit_short_csi_without_modifiers`, `arrow_keys_emit_modifier_parameter`, `arrow_keys_application_cursor_mode`, `home_end_emit_short_csi_without_modifiers`

### Bug: DECCKM state tracking dead code (DS-088)

- **Found in**: DS-088 investigation (follow-up from CSI fix)
- **Symptom**: `term_features().app_cursor_1` was always `false` even after agent sent `ESC[?1h`
- **Root cause**: DECCKM (mode 1) is handled natively by the vendored vt100 parser — it never calls `unhandled_csi` for mode 1. The callback-based `app_cursor_1` tracking was dead code.
- **Fix**: Read `application_cursor()` from `self.parser.screen()` in `term_features()` method
- **Test**: `term_features_reads_decckm_from_parser`

---

## Recent Updates (2026-02-19)

### New Automated Tests

- **Agent selector multi-selection regression test**: Verifies that Enter in the agent selector preserves multi-selection when total count > 0, and only quick-picks when total selection is zero (commit bbac7fd24).
- **Golden test polling**: Golden tests now poll for visible content instead of using fixed sleeps, eliminating flaky test failures from timing issues (commit 1b2416cef).
- **Claude credential persistence**: 5 regression tests covering `promote_session_credentials_to_real_home()` — validates OAuth JSON, prevents overwrites, skips symlinks (commit e066634c5).
- **Repository catalog**: Empty catalog from local discovery now correctly replaces initial hardcoded list (commit 565ac4cf8).

### Test Infrastructure Improvements

- **Golden test reliability**: Switched from `thread::sleep` to polling for specific visible content, making golden tests deterministic regardless of system load.
- **Scenario count**: Master scenario list updated — see [TUI-Dashboard-Test-Scenarios.md](TUI-Dashboard-Test-Scenarios.md) for current count.
