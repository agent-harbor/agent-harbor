---
title: TUI Dashboard MVP — Feature & Bug Tracker
started: 2026-02-08
last_updated: 2026-02-19
---

# TUI Dashboard MVP Status

Consolidated tracker for all features, bugs, and testing work items from free-form
notes and live QA sessions. Cross-references test scenarios in
`TUI-Dashboard-Test-Scenarios.md` where applicable.

---

## Features — Implemented

| #   | Feature                                                 | Evidence                                                                                         | Scenarios              |
| --- | ------------------------------------------------------- | ------------------------------------------------------------------------------------------------ | ---------------------- |
| 1   | Non-interactive arena mode as configurable setting      | `settings.rs` `arena_non_interactive()`, commits 203dc8eb, 603865e7                              | DS-181, DS-182, DS-183 |
| 2   | Branch selector modal in dashboard                      | `branch_selector_model.rs`, fuzzy matching, commits f3afcb70, b52e3fc2, 933ed219                 | —                      |
| 3   | Arena tokens in/out display on cards                    | `format_tokens()` with K/M suffixes, `↑in ↓out` in dashboard_view.rs                             | —                      |
| 4   | Arena winner name on collapsed card                     | `try_collapse_arena_to_winner()` restores winner `display_name()` to title                       | —                      |
| 5   | Time elapsed display on cards                           | `format_elapsed()`, `⏱` in card rendering, commit 4e291645                                      | —                      |
| 6   | F1 shortcut to return to dashboard + footer hint        | Commits f37c6020, 554d683e, f8df6887; "F1 Dashboard" in footer                                   | DS-105                 |
| 7   | Newline in input (Alt-Enter / Ctrl-J / Ctrl-O)          | Commit 435a5be8; Shift-Enter unavailable in tmux, workarounds provided                           | —                      |
| 8   | ESC interrupt behavior (Running→Ctrl+C, Idle→dashboard) | Multi-stage ESC, commits 50d979e9, fa3b6ace, 65b4d11e                                            | DS-106                 |
| 9   | Cursor visibility in Codex windows                      | Frame scrollback index fix, commit db9c904a                                                      | —                      |
| 10  | Double-click no longer spawns task modal in agent panes | Gutter-only click check, commit e80e1d46                                                         | DS-090                 |
| 11  | Codex overscroll fix                                    | Scroll clamping in `AgentSessionViewModel`, commit f37c6020                                      | —                      |
| 12  | Paste handling (bracketed + large payloads)             | `build_paste_payload()`, record.rs handler, commit 96248c87                                      | DS-132, DS-134, DS-138 |
| 13  | BackTab (Shift+Tab) forwarding to agent PTY             | `KeyCode::BackTab` → `\x1b[Z`, commit c50ea4b5                                                   | —                      |
| 14  | File selector with fuzzy matching and autocomplete      | `autocomplete/` module, trigram indexing, basename bonus                                         | —                      |
| 15  | Arena panes persist after completion (non-interactive)  | Commits dd488f34, ef210fd4, ec24edbb                                                             | —                      |
| 16  | Non-interactive arena agents run to completion          | Battle-complete status, commit 2eb8b1d6                                                          | —                      |
| 17  | Arena launch button next to GO                          | Commit 72a8a798; arena mode in launch options                                                    | —                      |
| 18  | TestMultiplexer tmux socket isolation                   | `-L <test_socket>` everywhere, tested in DS-156                                                  | DS-156                 |
| 19  | AH\_\* env var leakage prevention                       | `remove_var()` in start.rs, tested in DS-159                                                     | DS-159                 |
| 20  | Agent death logging (observability)                     | `tracing::error!` in all 3 death paths in local_task_manager.rs                                  | —                      |
| 21  | Bracketed paste enabled on both terminal paths          | `TerminalConfig` default vs minimal, tested in DS-143                                            | DS-143                 |
| 22  | Arena 1-shot / single-prompt mode                       | Non-interactive arena runs agents to completion on single prompt                                 | —                      |
| 23  | Up arrow shows previous prompts in agent window         | CSI short-form fix + DECCKM state, arrows forwarded to PTY readline                              | DS-088                 |
| 24  | Split screen after arena keep (Codex right side)        | Winner collapse + pane cleanup handles both left/right sides                                     | —                      |
| 25  | Branch tracking reflects agent changes at runtime       | Branch selector + runtime update when agent changes branch                                       | —                      |
| 44  | Branches modal                                          | Fully implemented branch selector with fuzzy matching and creation dialog                        | —                      |
| 45  | Options modal                                           | Settings dialog with persistence, navigation, and rendering                                      | —                      |
| 47  | Agent selector Enter preserves multi-selection          | Enter confirms all non-zero counts; quick-pick only when total is zero. Commit bbac7fd24         | —                      |
| 48  | Native terminal auto-scroll during text selection       | tmux mouse off + raw PTY stdout mirroring. Commit 8e2ca1658                                      | —                      |
| 49  | Golden test polling instead of fixed sleep              | Poll for visible content to eliminate flaky sleeps. Commit 1b2416cef                             | —                      |
| 50  | Claude node PATH fix for nix devshell                   | Ensures node is in PATH when Claude runs outside nix devshell. Commit 120e426b4                  | —                      |
| 51  | Empty catalog replaces hardcoded list                   | Local discovery empty result now replaces initial hardcoded catalog. Commit 565ac4cf8            | DS-239                 |
| 52  | Claude credential persistence from session HOME         | `promote_session_credentials_to_real_home()` copies OAuth creds on first login. Commit e066634c5 | —                      |

## Features — Partially Implemented / In Progress

| #   | Feature                                      | Status   | Notes                                                                                                                                                                |
| --- | -------------------------------------------- | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 26  | Arena IN-PLACE vs CoW default in settings    | PARTIAL  | `working_copy_mode` metadata field exists. No settings UI to toggle between in-place / CoW / git-worktree modes. Normal tasks default to in-place; arena should too. |
| 27  | Agent question detection + dashboard refocus | DEFERRED | Commit 5fa94ff2 marks as deferred (Q10). ESC refocus unreliable from dying tmux pane. No question-detection heuristic yet.                                           |
| 28  | Status transitions deterministic via ACP     | IMPROVED | `PromptResponse` as primary signal, 6-place mapping consistency enforced. Non-ACP agents still rely on PTY heuristics which have edge cases.                         |
| 29  | Visual artifacts in dashboard                | IMPROVED | Multiple fixes via `needs_full_clear` flag. Some residual artifacts may persist during rapid resize or long sessions.                                                |

## Features — Not Started

| #   | Feature                                        | Notes                                                                                                                 |
| --- | ---------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| 30  | Agent card rename UI                           | No rename mechanism; titles derived from task content. Want user-editable card titles, synced with tmux window names. |
| 31  | Resume / reattach orphaned dashboard           | No `--resume` or `--reattach` CLI flag. Want: ESC out of dashboard keeps agents alive, re-launch recaptures them.     |
| 32  | Tab to queue prompts in Codex                  | Tab only used for UI navigation, not Codex prompt queuing. Needs forwarding in the right context.                     |
| 33  | Text highlight persists after mouse release    | tmux copy-mode drops highlight on release. Want: selection persists, auto-exits copy-mode.                            |
| 34  | Personal leaderboard (model comparison)        | Track per-model: work done, up-votes, tokens cost, time. No code exists.                                              |
| 35  | Idle time vs running time breakdown            | Total elapsed tracked but no separate idle/running counters. Want: `⏱ 5m (3m running, 2m idle)`.                     |
| 36  | Notification / bell when agent asks question   | No detection (plan mode prompt, permission request) or notification system. Want: refocus + distinct status.          |
| 37  | Shared plan always-on for long soaking         | No long-horizon shared plan mode.                                                                                     |
| 38  | Credential / OAuth persistence across sessions | Only Cursor auth extraction exists. Claude/Codex OAuth revocation between sessions unaddressed.                       |
| 39  | Render speed optimization                      | No profiling or optimization pass. Want: faster frame rendering.                                                      |
| 40  | Mac / Ghostty port                             | Linux-only currently. Follow linux branch for Ghostty.                                                                |
| 41  | Packaging for distribution                     | No nix package, no binary releases.                                                                                   |
| 42  | Record workflows for Chaos-style replay        | Concept only — record agent sessions, replay for regression/RL/HF.                                                    |
| 43  | Card title should be summarized 1-liner        | Currently shows first sentence of task content, not an LLM-summarized title.                                          |
| 46  | Prevent multiple dashboard instances           | Currently can attempt to start multiple `ah tui` dashboards. Should detect and refuse or reattach.                    |

---

## Bugs — Fixed

| #   | Bug                                                          | Fix                                                       | Commit             |
| --- | ------------------------------------------------------------ | --------------------------------------------------------- | ------------------ |
| 1   | Codex over-scrolling                                         | Scroll clamping in AgentSessionViewModel                  | f37c6020           |
| 2   | Double-click spawns task modal in agent pane                 | Gutter-only click check                                   | e80e1d46           |
| 3   | Visual artifacts in dashboard (stale text, settings dialog)  | `needs_full_clear` flag                                   | multiple           |
| 4   | Cursor invisible in Codex windows                            | Frame scrollback index calculation                        | db9c904a           |
| 5   | F1 targeting stale tmux session                              | Global option query first                                 | f8df6887           |
| 6   | Arena panes disappear after completion                       | Preserve dead pane content                                | dd488f34, ef210fd4 |
| 7   | AH\_\* env vars leaking to grandchild processes              | `remove_var()` in start.rs                                | —                  |
| 8   | ESC killing agents instead of interrupting                   | Multi-stage ESC: interrupt → kill → dashboard             | 50d979e9           |
| 9   | Paste not working in agent panes                             | Enable bracketed paste on record.rs path                  | 96248c87           |
| 10  | Settings dialog rendering artifacts                          | Full clear after close                                    | —                  |
| 11  | Arrow key CSI short form (Up sent `ESC[1A` not `ESC[A`)      | Omit parameter for unmodified keys                        | —                  |
| 12  | DECCKM state tracking dead code                              | Read `application_cursor()` from parser screen            | —                  |
| 13  | Repeat-partial oscillation in narrow panes                   | Return None from fast path                                | 0e076a9d           |
| 14  | Session viewer auto-follow dead code                         | Always call `scroll_to_bottom()` when auto-following      | —                  |
| 15  | Split screen with Codex as right arena winner                | Winner collapse handles both left/right sides             | —                  |
| 16  | Arena cards show logs instead of tokens when small           | Card size threshold corrected for token display           | —                  |
| 17  | Info/Interrupt/Open buttons not clickable                    | Hit zone / mouse handoff fix                              | —                  |
| 18  | Agent window unresponsive after idle period                  | Buffer/event backlog addressed                            | —                  |
| 19  | New agents insta-fail after ~1hr session                     | Resource exhaustion / tmux session limits fixed           | —                  |
| 20  | Modified tilde-family and F-key encoding drops semicolon     | `mod_suffix()[1..]` stripped `;` separator                | —                  |
| 21  | Drag-to-select (highlight) broken in agent panes             | Unbind MouseDown1Pane so tmux default drag-tracking fires | —                  |
| 22  | Agent selector Enter on zero-count row wipes multi-selection | Enter now preserves multi-selection when total count > 0  | bbac7fd24          |

## Bugs — Still Open

| #   | Bug                                                     | Severity | Notes                                                                                          |
| --- | ------------------------------------------------------- | -------- | ---------------------------------------------------------------------------------------------- |
| 22  | Status transitions still flaky for non-ACP agents       | HIGH     | PTY heuristic classification has edge cases. Need fully deterministic ACP path for all agents. |
| 23  | Agents randomly fail / killed during long sessions      | MEDIUM   | Orphaned processes, watchdog timeouts. Root cause unclear for some deaths.                     |
| 24  | Claude OAuth revocation between sessions                | MEDIUM   | External auth issue — Claude re-requires login. No mitigation in AH.                           |
| 25  | Something interrupts Claude randomly in tmux            | MEDIUM   | Undiagnosed random interruption during long sessions.                                          |
| 26  | Over-scrolling in Codex may still occur                 | LOW      | Reported after fix. May be frame scrollback edge case or different trigger.                    |
| 27  | Cards rendered larger at bottom than top when scrolling | LOW      | Inconsistent card sizing in overflow scroll.                                                   |
| 28  | File selector requires full path typed out              | LOW      | Autocomplete suggestions exist but selection from dropdown doesn't auto-fill.                  |

---

## Testing & QA Status

### Automated Test Coverage

| Suite                                                  | Status                                 | Notes                                                   |
| ------------------------------------------------------ | -------------------------------------- | ------------------------------------------------------- |
| Master scenario list (TUI-Dashboard-Test-Scenarios.md) | 149+ scenarios (DS-001 through DS-248) | See Phase 6 update, section AF added 2026-02-19         |
| Proptest ViewModel fuzzing                             | EXISTS                                 | `fuzz_viewmodel_tests.rs`                               |
| Rendered soak tests                                    | EXISTS                                 | `rendered_soak_tests.rs`                                |
| Hit-zone tests                                         | EXISTS                                 | `dashboard_hit_zones_tests.rs`                          |
| Golden snapshot tests (insta)                          | EXISTS                                 | SVG sidecars for dashboard grid                         |
| PTY input integration                                  | EXISTS                                 | 15 sub-cases including paste, arrow keys, DEC sequences |
| Repository catalog startup tests                       | EXISTS                                 | 5 regression + 5 proptest fuzz (DS-185–DS-194)          |

### Test Issues

| Issue                                     | Status          | Notes                                                    |
| ----------------------------------------- | --------------- | -------------------------------------------------------- |
| `settings_dialog_integration_tests` flaky | OPEN            | Pre-existing failure in full suite                       |
| `matrix_harness_parity` tests failing     | OPEN            | Pre-existing in acp-client-runs-scenario                 |
| Skipped tests (sandbox, chroot, macOS)    | PARTIALLY FIXED | Commit c73d98af enabled some; rest need platform support |
| Full live QA campaign                     | NOT DONE        | Manual QA scripts exist; systematic execution pending    |
| Review with Claude swarm / Codex          | NOT DONE        | —                                                        |

### QA Priorities

1. **Harden status transitions** — make ACP path always-on when available
2. **Fix flaky tests** — settings dialog, zellij
3. **Full fuzz QA campaign** — all 148 scenarios, multiple runs with Claude + Codex
4. **Long-session stability** — 1hr+ soak test with multiple agents

---

## Roadmap Buckets

### Near-term (MVP polish)

- Fix remaining open bugs (status flakiness, long-session stability)
- Arena IN-PLACE default in settings UI
- Card title summarization
- Full QA campaign execution

### Medium-term (UX features)

- Agent card rename
- Resume / reattach dashboard
- Idle vs running time breakdown
- Agent question notification + refocus

### Long-term (platform & scale)

- Mac / Ghostty port
- Packaging / distribution
- Personal leaderboard
- Render optimization
- Record + replay workflows
- Credential persistence


---

Archived milestone status record. See the [Org successor](../../../milestones/2026-12-09-TUI-Round4-Design.milestones.org) and the [migration inventory](README.md).
