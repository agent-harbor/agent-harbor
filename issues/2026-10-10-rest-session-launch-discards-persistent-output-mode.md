# REST session launch discards persistent output mode

|             |                                                                                                                       |
| ----------- | --------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                  |
| Recorded    | 2026-10-10                                                                                                            |
| Observed in | agent-harbor `f4252c9512028aad4d5fd88d2f79bdde1e0e9240` (`agents`); IsoNim `1782fe37c04aa8c9a3e1ae455b3a036d47a0f401` |
| Area        | REST session creation, cached and durable configuration, agent launch                                                 |

## Observed

IsoNim creates a REST session through nim-agents with
`output.nonInteractive: false`. The first prompt runs in the official scenario
provider, but that actual provider exits before the unchanged integration test
can establish its live process identity:

```text
AssertionError: 0 != 1 : each chat needs its own actual playback process
Ran 1 test in 187.201s
FAILED (failures=1)
```

Only one backend and one initial prompt were reached. Follow-up turns, the second
conversation, reverse reuse, refreshed context and isolated session closure were
unreached. The editor native process subsequently exited0 with owned processes
reaped and reader EOF; that separate cleanup result does not establish continuity.

## Expected

[Output Modes](../specs/Output-Modes.md), **`nonInteractive` — single-turn execution**,
defines `false` as the default: the same agent remains running after its first
turn and accepts follow-up prompts, including
`POST /api/v1/sessions/{id}/prompt`. `true` ends after the first turn.
[REST Service API](../specs/REST-Service/API.md), **Create Task / Session**, exposes the
same `output.nonInteractive` setting and false default.

A REST-created persistent session must retain its requested output configuration
and keep the same agent process available for later prompts. Explicit true and
existing task-specific single-turn behavior must continue to work.

## Evidence

The build used Harbor's own Reprobuild entry point. IsoNim's optional sibling
selection loaded that same workspace build: actual service kernel image SHA256
`b193ef460ecd6cf6a4b3603dfd576fbdcaa89a5ad789c0b4748785d910e19d79`.
The official provider's actual loaded image SHA256 was
`66a9253f1c74674e8a455e913f843ba6357d0902481064c9d7b376f1cf8edd9e`;
kernel observations captured its running start identity and subsequent absence.
The provider counter and prompt trace both recorded one initial prompt. No
application source, assertion, predicate or timeout was changed for the check.

Reproduction with the built same-workspace Harbor and official scenario provider.
Build the editor native CLI with its declared Reprobuild recipe before running
the original test below:

```sh
cd <editor-checkout>
python3 tests/test_editor_harbor_scenario.py \
  EditorHarborScenario.test_production_routes_keep_isolated_provider_sessions_alive_until_close -v
```

At the observed Harbor revision:

- `create_session` in `crates/ah-rest-server/src/handlers/sessions.rs` does not
  retain `CreateSessionRequest.output` in its session or durable launch inputs.
- `InternalSession`, `PersistedSessionRuntimeParts`,
  `persisted_runtime_config_json` and `parse_persisted_runtime_config` in
  `crates/ah-rest-server/src/models.rs` omit output configuration. An actual
  read-only SQLite inspection confirmed no output field in the persisted runtime
  envelope or agent configuration for this test session.
- The agent launch path in `crates/ah-rest-server/src/executor.rs` unconditionally
  appends `--non-interactive`; the actual service launch log contains this flag.
- `crates/ah-tui/src/acp_client.rs` uses that flag to select its bounded one-turn
  path. The resulting lifetime failure is observed; the configuration-loss and
  launch flow provide the source explanation.

Before filing, `origin/dev` was freshly fetched at `4cd27fe47dfe4871fd0fe8e400f486dd14b19b21`.
Its relevant creation/cache/persistence code still omits output, and its launch
path still appends the flag unconditionally; no upstream repair was found.
Open issues, issue history including deletions, status files and milestone
records were searched for output mode, non-interactive, persistent sessions,
first turn and follow-up delivery. No `upstream-bugs/` directory or deleted issue
entries exists on that mainline. No existing record owns this mode-retention defect.

## Suggested direction

Carry the existing typed output configuration through direct REST creation,
hidden/cache state, the existing durable runtime envelope, reload and launch.
Choose the single-turn flag from that retained configuration. Preserve explicit
true, legacy/task launch compatibility and task-specific defaults rather than
removing the flag globally. Test false/default and true behavior against real
REST/store/provider boundaries and retain the original same-process integration
assertions.

## Related

`2026-09-30-rest-launched-live-sessions-cannot-be-answered.md` records the resolved
live feedback-delivery defect. Its PTY fallback can acknowledge terminal delivery;
it does not retain output configuration or keep a provider alive after turn one.
`2026-09-30-rest-dormant-session-resume-rejects-git-provider.md` concerns dormant
resume, rather than the specified persistent process lifetime reported here.
