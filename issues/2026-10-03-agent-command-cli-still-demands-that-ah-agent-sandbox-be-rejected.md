# A stale test demands that `ah agent sandbox` be rejected, which the CLI deliberately accepts

|             |                                                      |
| ----------- | ---------------------------------------------------- |
| Status      | open                                                 |
| Recorded    | 2026-10-03                                           |
| Observed in | agent-harbor @ d576f3b4e2                            |
| Area        | `crates/ah-cli/tests/agent_command_cli.rs`           |

## Observed

`cargo nextest run -p ah-cli --test agent_command_cli` fails one cell:

```
FAIL [   0.024s] ah-cli::agent_command_cli test_agent_sandbox_rejected_canonical_ah_sandbox_accepted
thread 'test_agent_sandbox_rejected_canonical_ah_sandbox_accepted' panicked at
crates/ah-cli/tests/agent_command_cli.rs:195:5:
`ah agent sandbox` must be rejected as an unrecognized subcommand
```

`test_agent_sandbox_rejected_canonical_ah_sandbox_accepted` asserts that
`Cli::try_parse_from(["ah", "agent", "sandbox", "--", "echo", "hi"])` is an
error. It is not an error: `AgentCommands::Sandbox(sandbox::SandboxRunArgs)`
exists in `crates/ah-cli/src/lib.rs`, with a doc comment that states the intent
in so many words — "The same command as top-level `ah sandbox`, under the
spelling the specifications use … Both spellings dispatch to the same
implementation."

The test's second half, that canonical `ah sandbox` parses, still holds. Only
the rejection half is wrong.

## Expected

The test should assert what the CLI is specified to do, which is to accept both
spellings. `specs/CLI/server.md` documents the command as `ah agent sandbox`,
and so do `specs/CLI/snapshot.md` ("Stacking with `ah agent sandbox`"),
`specs/Composable-Branch-Agent-Workflow.md`, `specs/Configuration.md`
("These options apply to `ah agent sandbox` commands"),
`specs/Agent-Harbor-Benchmarks.md`, `specs/Sandboxing/Sudo-Broker.md` and
`specs/REST-Service/Direct-Sandbox-Launch.md`. The CLI is conformant and the
test is not.

This is therefore a **stale test**, not a behavioural regression. Recording it
rather than fixing it in passing because the cell's name, its summary and its
two halves all have to change together, and renaming an existing cell is an edit
a reader should be able to find a reason for.

## Evidence

The history is unambiguous and was read rather than remembered:

- `675965fd21` promoted the command to top-level `ah sandbox` and kept
  `AgentCommands::Sandbox` as a hidden legacy spelling.
- `af473ca23b` ("clean remove legacy ah agent sandbox") deleted that variant.
  The test was correct at this point.
- `051cf9020f` ("feat(cli): accept `ah extensions` and `ah agent sandbox`, the
  documented names", 2026-09-30) re-added the variant on purpose, with the
  "Both spellings dispatch to the same implementation" doc comment, and did not
  update the test.

So the cell has been failing since 2026-09-30. Measured:

```
$ git log --oneline -S "Both spellings dispatch to the same implementation" \
    -- crates/ah-cli/src/lib.rs
051cf9020f feat(cli): accept `ah extensions` and `ah agent sandbox`, the documented names
```

The failure is independent of the working tree it was found in: the cell is a
pure `clap` parse over `Cli`, it touches no binary and no environment, and
`crates/ah-cli/src/lib.rs` — where `AgentCommands` is declared — was not
modified by the change under review when this was observed.

## Suggested direction (optional)

Rewrite the cell as `both_spellings_of_the_sandbox_command_resolve`, asserting
that `ah agent sandbox` and `ah sandbox` both parse and reach the same
`SandboxRunArgs`, which is what `051cf9020f` made true and what the seven
specifications above rely on. `cli_doc_flag_parity`'s
`both_spellings_of_the_resident_mode_switches_resolve` is the shape to copy —
same claim, same vocabulary, already green.

The alternative — removing `AgentCommands::Sandbox` again and making the test
right — would contradict `051cf9020f`'s stated reason and would have to edit
seven specifications first, so it is not a smaller change.

## Related

- `crates/ah-cli/src/lib.rs`, `AgentCommands::Sandbox`
- `crates/ah-cli/tests/cli_doc_flag_parity.rs`,
  `every_command_the_specs_document_is_a_command_the_binary_accepts` — the cell
  that would fail if the variant were removed without touching the specs, and
  which is green today
