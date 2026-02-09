---
title: TUI Dashboard QA Execution Status
started: 2026-02-08
last_updated: 2026-02-08
---

# QA Execution Status

Systematic QA loop for each scenario in TUI-Dashboard-Test-Scenarios.md.
Loop: trace → assess → mutate/fuzz → assess → fix → test → rebuild → restart → trace.

## Execution Plan

### Phase 1: Verify AUTO-PASS scenarios (unit tests)
Run full test suite to confirm all AUTO-PASS scenarios still pass.
Status: DONE (65/65 local_task_manager, full suite green except pre-existing FUSE)

### Phase 2: Live dashboard QA — MANUAL-PENDING scenarios
Group scenarios into dashboard sessions for efficient testing.

**Session Group A — Basic Dashboard + Idle/Running (DS-085, DS-092, DS-093, DS-096, DS-097)**
Launch 4 tasks, observe transitions, check logs.
Status: PENDING

**Session Group B — Agent Pane Interaction (DS-086, DS-087, DS-088, DS-089, DS-090, DS-091)**
Open agent pane, test scroll/keys/mouse/double-click.
Status: PENDING

**Session Group C — Navigation and Focus (DS-105, DS-108)**
Enter/Open to focus, F1 back, background color check.
Status: PENDING

**Session Group D — Interrupt vs Clear (DS-106, DS-107)**
Interrupt running agent, verify alive. Clear agent, verify killed.
Status: PENDING

**Session Group E — Cleanup on Exit (DS-109)**
Launch agents, Ctrl+C, verify no orphaned tmux.
Status: PENDING

### Phase 3: Fuzz and edge cases
After basic pass, mutate: rapid reprompt, concurrent interrupt+reprompt, resize during work, etc.

---

## Detailed Scenario Status

| ID | Description | Auto Test | Live Verified | Notes |
|----|-------------|-----------|---------------|-------|
| DS-085 | Dashboard keyboard scroll | - | PENDING | |
| DS-086 | Agent pane mouse scroll | - | PENDING | |
| DS-087 | Tab forwards to Codex PTY | PASS | PENDING | |
| DS-088 | Up arrow forwards to PTY | PASS | PENDING | |
| DS-089 | Text highlight persists | - | PENDING | |
| DS-090 | Double-click no modal | PASS | PENDING | |
| DS-091 | Mouse capture toggle | PASS | PENDING | |
| DS-092 | Running→Idle exactly once | - | PENDING | |
| DS-093 | Multiple reprompt cycles | - | PENDING | |
| DS-094 | Narrow pane repeat partial | PASS | - | Unit test covers |
| DS-095 | No false Paused in work gaps | PASS | - | Unit test covers |
| DS-096 | Codex PTY patterns | PASS | PENDING | |
| DS-097 | Claude Code PTY patterns | PASS | - | No Claude Code agent available |
| DS-098 | ACP PromptResponse idle | PASS | - | Unit test covers |
| DS-099 | Process exit = Completed | PASS | - | Unit test covers |
| DS-100 | Frame scrollback | PASS | PENDING | |
| DS-101 | Session viewer focus | PASS | PENDING | |
| DS-102 | ScrollUpOneScreen auto_follow | PASS | - | Unit test covers |
| DS-103 | Scroll keys not forwarded | PASS | PENDING | |
| DS-104 | Codex sync output boundary | PASS | - | Unit test covers |
| DS-105 | Enter/Open + F1 back | - | PENDING | |
| DS-106 | Interrupt = Ctrl+C alive | PASS | PENDING | |
| DS-107 | Clear = kill removed | PASS | PENDING | |
| DS-108 | Background color consistency | - | PENDING | |
| DS-109 | Cleanup on exit | - | PENDING | |
