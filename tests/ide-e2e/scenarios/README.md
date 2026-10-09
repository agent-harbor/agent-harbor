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

## Loop-driver output contract

Every scenario here is replayed through the production loop driver, so each
scripted phase has to write the output file the driver reads. The driver takes
nothing from the transcript: a missing or schema-invalid file is silently
replaced by a default, and a missing supervisor decision defaults to
`CONTINUE_DEVELOPMENT`, which runs the loop to `maxIterations` and then fails
the task with "Max iterations reached".

Each loop phase writes one JSON file under
`.ah/loop-state/agent-outputs/`, named for the synthesized milestone `M1`:

- coordinator: `m1_coordinator_output.json`, with a `selectedReviewers` string
  array.
- reviewer T: `m1_reviewer_<T>_output.json`, where `<T>` is `T` lowercased with
  every run of non-alphanumeric characters replaced by `_`. It must repeat `T`
  verbatim in `reviewerType` and carry `fixesApplied`, `blockingIssues` and
  `warnings` string arrays.
- supervisor: `m1_supervisor_decision.json`, a strict object over `decision`,
  `reasoning` and an optional `statusUpdates`. Any other key invalidates the
  whole decision.

`test_scenario_honors_loop_driver_output_contract` in
`tests/ide-e2e/harness/tests/m2_scenarios.rs` checks all three for every
fixture, routing each file through the same role filter mock-agent applies.

A `writeFile` tool use is the normal way to produce one of these files. Note
that mock-agent replays every `writeFile` before any `runCmd`, whatever their
order in the timeline, so a phase that must observe a side effect before it
may decide cannot use one: `feedback-request-delayed-response.yaml` would
otherwise report `DEVELOPMENT_COMPLETE` before its own request was answered.
Such a phase writes the file from the command that does the observing, and the
lint reads the document out of that command.

The `--role` the driver passes is `<phase>_m1_iter<N>`, and mock-agent falls
back through `<phase>_m1` to `<phase>`, so a plain `coordinator` tag is enough.
One exact `*_m1_iter0` tag anywhere in a file disables that fallback for the
whole file, so never mix exact and generic tags in one scenario.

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
