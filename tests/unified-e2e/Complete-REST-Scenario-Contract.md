# Complete REST Focused Scenario Contract

Focused Complete REST scenarios live in `tests/unified-e2e/scenarios/complete-rest-*.yaml`.
They run through the real REST server and the existing unified-e2e process
orchestrator. The LLM API Proxy scenario is the only mocked boundary.

Top-level fields:

- `name`: scenario name used in evidence and coverage.
- `seedFiles`: workspace-relative files written before git initialization.
- `llmScenario`: scenario-format YAML document served by `llm-api-proxy`.
- `restActions`: orchestrator-side HTTP requests with status and optional body assertions.
- `sseAssertions`: short-lived SSE reads with substring assertions and evidence excerpts.
- `filesystemAssertions`: workspace-relative existence/content assertions.
- `webuiAssertions`: optional contract field. M0 records the field and rejects enabled assertions until a browser runner is wired into this focused harness.

Entry fields (a missing required field or a value of the wrong type rejects the
scenario before anything runs):

| List                   | Fields                                                                                         |
| ---------------------- | ---------------------------------------------------------------------------------------------- |
| `seedFiles`            | `path`, `content`                                                                              |
| `restActions`          | `name`, `method`, `path`, optional JSON `body`, `expectStatus`, optional `expectBodyContains`  |
| `sseAssertions`        | `name`, `path`, `contains`, optional `timeoutMs` (default 1000)                                |
| `filesystemAssertions` | `name`, `path`, and any of `exists`, `contains` (substring), `equals` (whole content)          |
| `webuiAssertions`      | `name`, `enabled`                                                                              |

`path` and string values in `body` may use `{{serverUrl}}` and
`{{workspacePath}}`; nothing else is substituted. The format has no captures: a
scenario cannot read a value from one response and use it in a later request.
Flows that need a server-generated ID (create a task, then answer its feedback)
are Rust tests that use the typed REST client.

A run is fail-fast and ordered: every `restActions` entry in order, then every
`sseAssertions` entry, then every `filesystemAssertions` entry. The first
unexpected status, missing substring or SSE timeout stops the run, so no later
request is sent. The workspace snapshot, the summary and the orchestrator's
cleanup run whether the scenario passed or failed. An SSE assertion opens its
stream when its turn comes and passes as soon as the accumulated body contains
`contains`.

Every run writes an evidence bundle containing the source scenario, generated
LLM scenario copy, request log entries with request IDs, SSE excerpts, workspace
snapshots, workspace listing, proxy logs, component logs, and a summary.
