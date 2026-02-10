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
| E) Lifecycle | DS-041..DS-048 | IN PROGRESS | |
| F) Stop, Clear | DS-049..DS-056 | PENDING | |
| G) tmux Launch | DS-057..DS-069,DS-082..DS-084 | PENDING | |
| H) Cross-Provider Auth | DS-070..DS-072 | PENDING | |
| I) Known Gaps | DS-073..DS-077 | PENDING | |
| J) AgentFS | DS-078..DS-079 | SKIP | No FUSE kernel |
| K) Agent Pane | DS-085..DS-091 | PENDING | |
| L) Idle/Running | DS-092..DS-099,DS-114..DS-116 | PENDING | |
| M) Session Viewer | DS-100..DS-104 | PENDING | |
| N) Navigation | DS-105..DS-109 | PENDING | |
| O) Buttons | DS-110..DS-113 | PENDING | |
| P) Arena | DS-117..DS-131 | PENDING | |
| Q) Large Paste | DS-132,DS-132a | PENDING | |
| R) SSH/Git | DS-133 | GAP | SSH_AUTH_SOCK fix in qa-dashboard-live.sh |
| S) Agent Input | DS-134..DS-138 | PENDING | DS-136/137/138 LIVE-QA-PENDING |

## Bugs Found This Session

### BUG-001: QA script missing agent auth propagation
- **Severity**: Critical (blocks all agent-dependent QA)
- **Root cause**: `start_dashboard()` in `qa-dashboard-live.sh` only forwarded `AH_HOME`, `TMUX_TEST_SESSION`, `TMUX_TEST_SOCKET`, and `AH_SOCKET_DIR` to the tmux dashboard process. Missing: `HOME`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `SSH_AUTH_SOCK`, and all `AH_*`/`CLAUDE_*`/`CODEX_*` variables.
- **Symptom**: Codex stuck on "Sign in with ChatGPT" login prompt; appeared as 5+ min timeout.
- **Fix**: Added comprehensive env var forwarding to `start_dashboard()` including auth keys, SSH socket, and real user HOME (from `getent passwd`).
- **New scenario**: DS-139 (QA script auth forwarding)

## Regressions Found This Session
(none)

## Test Suite Runs
(after completing section E)
