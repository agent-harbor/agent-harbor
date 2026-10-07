# `ah session prompt` exits 0 when the prompt is rejected, and drops the reason

|             |                                                                    |
| ----------- | ------------------------------------------------------------------ |
| Status      | in-progress (branch `claude/session-cli-fixes`)                    |
| Recorded    | 2026-10-07                                                         |
| Observed in | agent-harbor @ 038405d69                                           |
| Area        | `crates/ah-cli/src/session_cmd.rs`, `crates/ah-rest-server/src/handlers/sessions.rs` |

## Observed

```text
$ ah session prompt e651f77b-737c-4960-94ac-e426e241e5bf "Edit greet.py …"; echo "exit $?"
rejected: structured_prompt_unavailable
exit 0
```

and, for another session, `rejected: delivery_uncertain` with exit 0. A script
or agent caller that checks the exit status believes the prompt was delivered.

The server knew why: `map_delivery_error` carries the reason as
`ServerError::StructuredPromptUnavailable(reason)` and the durable operation
stores `last_error`, but `session_prompt_delivery_response` receives only a
boolean, so the response — and therefore the CLI — carries the code alone.
Finding the cause required reading the daemon source.

## Expected

`specs/CLI/README.md` § "General Exit Codes":

> 0 success; non-zero on validation, environment, or network errors (with
> descriptive stderr messages).

A prompt that was not delivered is not a success. `specs/REST-Service/API.md`
(`POST /api/v1/sessions/{id}/prompt`) already distinguishes `accepted: false`
with a `stopReason`; it does not carry the human-readable cause, which is what a
caller needs to act on.

## Evidence

`SessionCommands::Prompt` in `session_cmd.rs` formats `rejected: {reason}` and
returns `Ok(())` regardless of `response.accepted`.

## Related

- `issues/2026-10-07-a-detached-empty-start-hands-back-an-id-no-agent-listens-on.md`
