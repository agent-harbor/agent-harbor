# AHR Resume Migration E2E Test Design

## Purpose

These tests prove the strongest Agent Harbor session-portability claim:

An AHR recording produced from one supported third-party agent can be converted
into another supported agent's native session format, resumed by that target
agent, and produce the exact first LLM request expected from the migrated
conversation history.

This is stronger than checking that session files are syntactically valid. It
proves that AHR is the canonical replay format for cross-agent session resume.

## Test Model

Each production-grade migration test has two stages.

### Stage 1: record a canonical AHR

1. Start a scenario-driven LLM server.
2. Launch a real third-party agent against the scenario.
3. Record the run through Agent Harbor into an AHR file.
4. Parse the native session file produced by the third-party agent.
5. Parse the AHR file.
6. Normalize scenario expectations, native session events, and AHR events into
   one canonical conversation projection.
7. Assert exact agreement between all three projections.

The canonical projection must include every conversation-bearing event:

- User messages.
- Assistant text and thinking blocks when represented by the agent.
- Tool-call ids, names, arguments, and ordering.
- Tool results, result text, error status, and pairing to tool-call ids.
- LLM request metadata that affects resume behavior, including model when it is
  explicitly selected by the scenario or user.
- Token usage when it is observed in provider responses.

Non-conversation orchestration events may be asserted separately. They must not
be allowed to mask missing conversation events.

### Stage 2: migrate and resume

1. Convert the Stage 1 AHR projection into the target agent's native session
   file format.
2. Place the session file in the exact location used by that target agent.
3. Launch the target agent in its native resume mode.
4. Capture the first inference request sent to the mock LLM server.
5. Normalize that provider-specific request into the same canonical
   conversation projection.
6. Assert exact agreement with the expected resumed request for that target
   agent.

The assertion must compare the first inference request, not merely search the
request log for broad substrings. A passing test must prove that the target
agent actually loaded the migrated native session file and sent the expected
history to the model.

## Capture Mode Matrix

The migration proof must run in both monitoring configurations that Agent Harbor
supports for deterministic tests.

| Capture mode                              | Purpose                                                                                         | Required assertion                                                                  |
| ----------------------------------------- | ----------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------- |
| Explicit mock/proxy override              | Verifies the current deterministic scenario path and native session watchers.                   | Stage 1 and Stage 2 exact canonical agreement.                                      |
| Transparent shim-injected request capture | Verifies production-style monitoring without changing the agent's provider configuration knobs. | Same exact agreement, plus an AHR `LlmRequest` with token usage from the MITM path. |

Transparent capture tests must also prove selective routing:

- Known inference requests may be routed to the local scenario backend.
- Non-inference provider traffic must be forwarded to the provider-shaped
  upstream instead of being forced through the scenario backend.
- The child process must not connect to the original provider socket when a
  redirect rule is active.

## Agent Matrix

The full matrix has two dimensions.

Source agents are agents that can produce a native session file or equivalent
observable session transcript during Stage 1. Target agents are agents for
which Agent Harbor can generate a native session file and launch a native resume
command during Stage 2.

| Agent        | Stage 1 source           | Stage 2 target                                  | Notes                                                                                                               |
| ------------ | ------------------------ | ----------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| Claude Code  | Required                 | Required                                        | JSONL session files under `.claude/projects`.                                                                       |
| Codex        | Required                 | Required                                        | Rollout JSONL session files under `.codex/sessions`.                                                                |
| OpenCode     | Required                 | Required                                        | Current versions use SQLite-backed storage; tests must seed the real database format used by the installed client.  |
| Goose        | Required                 | Required                                        | Current versions persist to SQLite `sessions.db`; the writer synthesizes that database (`goose/session_writer.rs`). |
| Qwen Code    | Required for AHR capture | Required                                        | `parentUuid`-chained JSONL under `~/.qwen/projects/`; writer `qwen_session/`; resume `qwen -r <id>`.                |
| Cursor Agent | Required for AHR capture | Target only after a native resume writer exists | Transparent request capture and snapshot indicator coverage are still required.                                     |
| Gemini CLI   | Required for AHR capture | Target only after a native resume writer exists | Transparent request capture and snapshot indicator coverage are still required.                                     |

Unsupported target cells must not be represented by passing placeholder tests.
If an agent is intentionally out of matrix for a release, the design/status
document must say so and the ordinary test suite must not contain a silently
passing "skipped" test for that cell.

## Required Assertions

### Scenario to AHR exactness

For each scenario, the test must build an expected canonical projection directly
from the scenario file. The AHR projection must equal it for every
conversation-bearing event.

Acceptable differences must be explicit normalizer rules, for example:

- Provider-specific generated ids may be mapped through a stable id table.
- Timestamps may be ignored unless ordering is under test.
- Fields that an agent genuinely cannot represent may be absent only if the
  target capability model marks them as unsupported.

### Native session to AHR agreement

The native session file produced by the source agent must be parsed and
normalized. Its canonical projection must equal the AHR projection. Subsequence
checks are not sufficient for this test family because they can miss dropped
events, duplicated events, or reordered tool results.

### AHR to native session export

For each target agent, the generated native session file must be parsed back
through the same native parser used for recorded sessions. The parsed canonical
projection must equal the source AHR projection before the target agent is
launched.

### Resume request exactness

The first target-agent inference request must be parsed through a
provider-specific request normalizer. Its canonical projection must equal the
expected target resume projection.

The test must fail if:

- The agent binary is missing from a developer or CI environment that declares
  the agent matrix enabled.
- The agent process cannot be spawned.
- The resume scenario is missing.
- No request log is produced.
- The request log contains only broad evidence such as tool names but not the
  exact expected resume request.

### Monitoring capability assertions

Transparent capture variants must assert that the AHR contains a
`monitoring_capabilities` event with:

```json
{
  "enabled": true,
  "llm_request_capture": true,
  "event_fusion": "full"
}
```

`--no-monitoring` variants are useful only as capability-degradation tests. They
must assert the degraded capability metadata and must not be treated as
equivalent migration coverage.

## Current Repository Coverage

The current tests cover useful pieces, but they do not yet prove the full
architecture described above.

| Test file                                                            | Current value                                                                                                                                                                                                                                        | Remaining gap                                                                                                                                                                                                                                                                                   |
| -------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `session_file_ahr_agreement.rs`                                      | Runs real Claude Code, Codex, and OpenCode against scenario-driven mocks and asserts exact native-session/AHR agreement for tool ordering and user messages. Codex sub-agent rollouts are merged into the native projection.                         | Uses explicit provider override, not transparent capture. Goose is not covered. Assistant-message canonical equality is still less exhaustive than the target design.                                                                                                                           |
| `resume_from_ahr_matrix.rs`                                          | Performs a two-stage AHR-to-native-to-resume flow for Claude Code and Codex. Missing scenarios, spawn failures, non-zero exits, and failed first-request verification now fail the test. Placeholder OpenCode/Goose success tests have been removed. | Stage 1 records with `mock-agent`, not the source third-party agent. Resume verification requires exact historical markers in the first inference request, but it is not yet a full provider-request canonical projection equality. OpenCode and Goose target resume cells are not implemented. |
| `resume_cross_client_matrix.rs`                                      | Validates structural session-writer output for several target formats.                                                                                                                                                                               | Does not launch real target agents and does not inspect the first resumed LLM request.                                                                                                                                                                                                          |
| `cross_client_resume.rs`                                             | Converts recorded events into Codex structure and checks generated JSONL.                                                                                                                                                                            | Structural-only; not a full native resume proof.                                                                                                                                                                                                                                                |
| `session_resume_verification.rs`                                     | Seeds Claude Code and verifies historical content reaches the mock request log.                                                                                                                                                                      | Claude-only and uses broad substring evidence; it can return success when the binary cannot be spawned or verification does not pass.                                                                                                                                                           |
| `crates/ah-command-trace-e2e-tests/tests/transparent_capture_ahr.rs` | Proves shim-injected transparent request capture, selective routing, AHR `LlmRequest`, and token usage for provider-shaped Claude/Codex/Cursor/Gemini/OpenCode cases.                                                                                | Uses a synthetic HTTPS origin client, not real third-party agent resume/migration.                                                                                                                                                                                                              |
| `crates/ah-tui/tests/snapshot_indicator_integration.rs`              | Has transparent request-capture snapshot-indicator variants for Claude, Codex, Cursor, Gemini, and OpenCode, including `ah agent start` variants.                                                                                                    | Does not prove AHR-to-native migration/resume exactness. Goose lacks a transparent request-capture variant in the current matrix.                                                                                                                                                               |

## Implementation Direction

The next implementation should avoid adding more one-off tests. Build one
shared migration harness with these reusable pieces:

- `ScenarioProjection`: expected canonical conversation extracted from scenario
  files.
- `AhrProjection`: canonical conversation extracted from AHR `SessionEvent`s.
- `NativeProjection`: canonical conversation extracted from each native session
  parser.
- `ProviderRequestProjection`: canonical conversation extracted from the first
  captured provider request.
- `CaptureMode`: explicit override or transparent shim-injected capture.
- `AgentSource`: launch details, native parser, and session-file discovery for a
  source agent.
- `AgentTarget`: native writer, native parser, resume command, and first-request
  parser for a target agent.

The matrix runner should emit one named test case per meaningful cell so a
failure identifies the exact source agent, target agent, capture mode, and
scenario.

## Relationship to Other Design Documents

- `specs/AHR-Event-Fusion.md` defines why AHR is the canonical fused
  event stream.
- `specs/LLM-Request-Capture.md` defines the transparent request-capture
  and selective-routing architecture.
- `tests/e2e-tests/acp-client-runs-scenario/ACP-Scenario-Test-Design.md`
  describes the broader scenario-driven E2E framework.
