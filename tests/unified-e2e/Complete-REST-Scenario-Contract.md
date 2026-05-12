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

Every run writes an evidence bundle containing the source scenario, generated
LLM scenario copy, request log entries with request IDs, SSE excerpts, workspace
snapshots, workspace listing, proxy logs, component logs, and a summary.
