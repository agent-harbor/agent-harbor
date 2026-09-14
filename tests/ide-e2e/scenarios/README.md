# Editor E2E Scenario Library

These scenarios are the M2 kick-off library for VS Code, Emacs, and Vim editor
E2E tests. They use the shared Scenario-Format YAML understood by
`ah_scenario_format` and `llm-api-proxy test-server`.

Each file also contains a top-level `editorAssertions` block. The core scenario
loader ignores that block, but editor page-object tests read it to compare the
rendered UI against daemon truth:

- `tasks[]`: expected task ids, session ids, and branch ids.
- `sessions[]`: expected role/session/branch mapping.
- `activityCards[]`: ordered activity timeline cards the editor should render.
- `branches[].expectedFiles[]`: deterministic SHA-256 hash inputs and hashes for
  file or AgentHarborFS content checks.
- Optional scenario-specific sections such as `feedbackRequests`,
  `presenceChanges`, `changeManifests`, `previews`, `imports`,
  `streamSwitching`, `checkpoints`, and `heartbeat`.

| Scenario                                   | Editor surfaces exercised                                                   |
| ------------------------------------------ | --------------------------------------------------------------------------- |
| `single-task-impl-then-review.yaml`        | Active task row, full activity timeline, modified files                     |
| `feedback-request-immediate-response.yaml` | Reply overlay, feedback request card, immediate response                    |
| `feedback-request-delayed-response.yaml`   | Pending-input state, delayed reply, unblock transition                      |
| `presence-change-mid-task.yaml`            | Notification route indicator, presence-change event                         |
| `two-milestone-with-fleet.yaml`            | Multi-milestone timeline, fleet/executor cards, cross-branch modified files |
| `branch-switch-with-change-manifest.yaml`  | Focus switch, branch ids, daemon change manifest refresh                    |
| `cross-task-preview.yaml`                  | Non-focused task preview via `agentharborfs://` content                     |
| `remote-branch-import.yaml`                | `agent-harbor://fs/branch/...` import and mounted branch open               |
| `multi-agent-task-stream-switching.yaml`   | Multi-session stream picker and per-session timeline filtering              |
| `long-running-task-with-checkpoints.yaml`  | Long-running task checkpoints and phase status cards                        |
| `heartbeat-late-response.yaml`             | Anti-halting heartbeat indicator before a late agent response               |
