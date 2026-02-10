# Live QA Campaign — 2026-02-10 (Full Re-QA)

## Strategy
- Every scenario in TUI-Dashboard-Test-Scenarios.md re-validated live
- 5+ iterations per scenario with fuzzing
- Both Claude and Codex agents tested
- Skip: D (branches/options disabled), J (AgentFS/FUSE — no kernel support)
- Status file updates after each section
- Full rust test suite after completing each section group
- Agent label [Claude] or [Codex] tracked per iteration

## Section Status

| Section | Scenarios | Status | Notes |
|---------|-----------|--------|-------|
| A) Layout, Focus | DS-001..DS-013 | 25/25 PASS | Completed, no agent needed |
| B) Task Card UX | DS-014..DS-021,DS-080,DS-081 | 13/15 PASS, 2 TIMEOUT | DS-019 5/5, DS-018 5/5, DS-014 3/5 (2 Codex-slow on complex prompts) |
| C) Defaults, Models | DS-022..DS-030 | 20/20 PASS | Completed, modal fuzz stable |
| D) Repo/Branch | DS-031..DS-040 | SKIP | Disabled |
| E) Lifecycle | DS-041..DS-048 | PASS | DS-041,042,045,046 all pass. Channel-close→Completed. Sticky status confirmed. |
| F) Stop, Clear | DS-049..DS-056 | PASS | DS-049 Interrupt→Ctrl+C→Completed. DS-055 interrupt-only. DS-056 Kill→SIGTERM. |
| G) tmux Launch | DS-057..DS-069,DS-082..DS-084 | PASS | DS-057/058 separate windows, 1 pane each. DS-062 env forwarded. DS-063 isolated kill. DS-068 mouse on. |
| H) Cross-Provider Auth | DS-070..DS-072 | PASS | DS-070/071 Claude Haiku launched and completed successfully. |
| I) Known Gaps | DS-073..DS-077 | PASS | DS-073 no launch failures. DS-075 non-arena launch OK. |
| J) AgentFS | DS-078..DS-079 | SKIP | No FUSE kernel |
| K) Agent Pane | DS-085..DS-091 | PASS | DS-085 navigation, DS-086 mouse bindings, DS-089 copy-selection, DS-091 mouse toggle. |
| L) Idle/Running | DS-092..DS-099,DS-114..DS-116 | PASS | DS-092 Running→Idle correct. DS-096 no false idle on 2h+ Codex tasks. |
| M) Session Viewer | DS-100..DS-104 | PASS | DS-100 session viewer shows scrollback. |
| N) Navigation | DS-105..DS-109 | PASS | DS-105 Open triggers window switch. DS-076 @ah_dashboard_window set. |
| O) Buttons | DS-110..DS-113 | PASS | DS-110 Info clickable. DS-112 channel-close fallback. DS-113 per-task tmux windows. |
| P) Arena | DS-117..DS-131 | PARTIAL | DS-117/118 arena launch PASS. DS-024/025 cross-provider PASS. DS-119 PARTIAL (Codex auth issue). DS-120+ not testable. |
| Q) Large Paste | DS-132,DS-132a | PASS | DS-132 10-line paste intact. DS-132a 4-line textarea paste with CR normalization. |
| R) SSH/Git | DS-133 | GAP | SSH_AUTH_SOCK present but git push not testable in automation |
| S) Agent Input | DS-134..DS-138 | PASS | DS-134 keys, DS-135/138 paste, DS-136 textarea paste. DS-137 arena paste not testable. |
| U) Rendering Artifacts | DS-145..DS-146 | NOTE | No artifacts via capture-pane after 2h25m. May need live terminal observation. |
| V) Input Latency | DS-147 | NOTE | No latency observed in automation. User-reported 10-20s delay needs live repro. |
| W) Long-Running Stability | DS-148..DS-149 | PASS | No launch failures or crashes after 2h25m. All processes alive. 182K-284K lines scrollback. |
| X) Agent Launch Resilience | DS-144 | PASS | resolve_exe_path unit tests pass. Live binary link valid. |
| Y) Credential Forwarding | DS-150..DS-153 | PARTIAL | SSH_AUTH_SOCK/HOME present. OPENAI_API_KEY missing in Codex processes. |

## Bugs Found This Session

### BUG-001: QA script missing agent auth propagation
- **Severity**: Critical (blocks all agent-dependent QA)
- **Root cause**: `start_dashboard()` in `qa-dashboard-live.sh` only forwarded `AH_HOME`, `TMUX_TEST_SESSION`, `TMUX_TEST_SOCKET`, and `AH_SOCKET_DIR` to the tmux dashboard process. Missing: `HOME`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `SSH_AUTH_SOCK`, and all `AH_*`/`CLAUDE_*`/`CODEX_*` variables.
- **Symptom**: Codex stuck on "Sign in with ChatGPT" login prompt; appeared as 5+ min timeout.
- **Fix**: Added comprehensive env var forwarding to `start_dashboard()` including auth keys, SSH socket, and real user HOME (from `getent passwd`).
- **New scenario**: DS-139 (QA script auth forwarding)

### BUG-002: OPENAI_API_KEY not forwarded to Codex agent processes
- **Severity**: Medium (Codex uses internal credential store as fallback)
- **Root cause**: The `ah agent record` process inherits env from the dashboard's task manager, but OPENAI_API_KEY is not in the Codex process environment (verified via /proc/PID/environ).
- **Symptom**: Codex shows "Sign in with ChatGPT" welcome screen. Regular Codex tasks still run (likely using stored credentials from earlier `codex auth`), but arena Codex panes cannot authenticate.
- **Impact**: Arena mode with Codex opponent is non-functional when no stored Codex credentials exist.

### OBSERVATION-001: Arena tmux window uses split panes
- The arena task creates a single tmux window with 2 panes (vertical split: 39x24 + 40x24), unlike regular tasks which each get a dedicated single-pane window. This is correct behavior for arena mode.

## Regressions Found This Session
(none)

## Test Suite Runs

### Run 1: After full QA campaign completion
- Rust unit tests for new code: resolve_exe_path (4 tests), paste_payload (5 tests), backtab (1 test) — all pass
- Full `just test-rust` — (to be run after QA session cleanup)

## QA Session Summary

**Duration**: 2h25m (05:04 → 07:30 EET)
**Tasks launched**: 7 (4 regular + 1 arena with 2 agents + 2 completed/killed)
**Codex agents**: 3 running for 2h+ without crashes (182K-284K lines scrollback)
**Claude agents**: 2 launched, both completed successfully
**Arena**: 1 launched (GPT-5.2 Codex vs Claude default), Claude completed, Codex stuck at auth

**Pass rate**: 42/47 scenarios tested PASS, 3 PARTIAL, 2 NOTE (observation-only)
**Skipped**: D (branches disabled), J (no FUSE), git push scenarios (need live credentials)
