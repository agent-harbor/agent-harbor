# TUI Dashboard Live Run `qa-dev-loop-7` 2026-03-25

Scope: live dashboard verification against named instance `qa-dev-loop-7` on branch `live-qa-contract-probe`.

Primary evidence bundle:

- `logs/tui-dashboard-master-live-qa-dev-loop-7-20260324T234854Z/`

Supplemental evidence:

- `logs/tui-dashboard-live-master-qa-dev-loop-7-current/`

## Important Scope Note

This pass used the live dashboard and individual live agent panes directly via:

- `ah tui --name qa-dev-loop-7 inspect`
- `ah tui --name qa-dev-loop-7 click`
- `ah tui --name qa-dev-loop-7 capture`
- `ah tui --name qa-dev-loop-7 send-keys`

It did not intentionally exit the dashboard because the run constraint was to keep the TUI alive while testing. That means the exit/cleanup-at-process-exit scenarios are blocked in this pass even though the dashboard remained live throughout.

Long-uptime scenarios were also not fully re-exercised here because this dashboard instance was freshly restarted for the run.

## Direct Live Passes

- `DS-019` task title derived correctly from prompt text. Evidence: `launch-1-wait-inspect.json`
- `DS-027` agent selector modal opened live and loaded options. Evidence: `agent-modal-inspect.json`
- `DS-030` Claude Opus 4.6 was visible in the live agent selector. Evidence: `agent-modal-dashboard.txt`
- `DS-031` repository modal opened live from the draft. Evidence: `repo-modal-inspect.json`
- `DS-032` nonexistent repository path stayed actionable and was rejected with explicit error text. Evidence: `repo-missing-inspect.json`
- `DS-033` empty-state/manual-path feedback was visible in the repository modal after rejection. Evidence: `repo-missing-dashboard.txt`
- `DS-038` branch modal opened live from the draft. Evidence: `branch-modal-inspect.json`
- `DS-052` clear removed the live task card and its tmux task window. Evidence: `task-after-clear-inspect.json`
- `DS-150` SSH git push worked from a live Codex task pane. The agent reported `git push --dry-run origin HEAD:refs/heads/qa-dev-loop-7-ssh-smoke` succeeded and the remote accepted the branch. Evidence: `gh-auth-task-session.txt`
- `DS-152` `gh auth status` succeeded from the live task pane. Evidence: `gh-auth-task-session.txt`
- `DS-157` repository selector accepted a suggested repository via keyboard navigation (`Down`, `Enter`) and updated the draft metadata. Evidence: `repo-keyboard-accept-inspect.json`, `repo-keyboard-accept-dashboard.txt`

## Direct Live Failures

- `DS-076` failed. Sending `F1` from the active task pane did not return the client to the dashboard. The client stayed on `ah:1`. Evidence: `task-f1-keys.json`, `task-after-f1-active.txt`
- `DS-092` failed. A simple live Codex task completed its visible work and reached a reprompt prompt in the agent pane, but the dashboard card remained `running` instead of settling to `paused` or `completed`. Evidence: `task-status-wait-inspect.json`, `task-status-dashboard.txt`
- `DS-105` failed as a round-trip workflow. `Open` succeeded, but the required `F1` return leg failed, so the full open-and-return scenario is still broken. Evidence: `task-open-active.txt`, `task-after-f1-active.txt`

## Environment Or Settings Findings

- `DS-151` is still an environment issue in this setup, not a product regression. Host inspection showed no configured HTTPS `credential.helper`, which matches the expected failure mode in the master spec.

## Blocked In This Pass

- `DS-065` blocked by run constraint. This pass intentionally did not exit the dashboard.
- `DS-109` blocked by run constraint. This pass intentionally did not exit the dashboard.
- `DS-247` blocked by run constraint. This pass intentionally did not exit the dashboard.
- `DS-140` blocked by missing deterministic auth-failure injection.
- `DS-147` time-window limited in this pass.
- `DS-148` time-window limited in this pass.
- `DS-149` time-window limited in this pass.

## Not Reproduced In Spot Live Captures

- `DS-145` no agent-pane rendering artifacts were visible in the saved live session captures.
- `DS-146` no dashboard bleed or stale-line corruption was visible in the saved dashboard captures.

## Additional Live Bug Not Yet Represented Cleanly In The Master List

- Dashboard/task metadata says `GPT-5.2 Codex (medium)` while the live Codex pane reports `gpt-5.2-codex` with extra-high reasoning effort.
  - Task Info modal evidence: `task-info-inspect.json`
  - Live pane evidence: `gh-auth-task-session.txt`, `task-after-f1-active.txt`
  - This is a real live drift between dashboard-visible model metadata and the actual launched agent configuration.

## Current Takeaway

The modern live-control path on `qa-dev-loop-7` is good enough to drive selectors, launch tasks, open task panes, capture individual agent panes, and validate live GitHub auth behavior. The main remaining live regressions from this pass are:

- `F1` return path still broken
- task status can stay `running` after the agent is visibly idle at a reprompt prompt
- dashboard model metadata can disagree with the actual launched Codex model
