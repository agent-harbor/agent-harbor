# A detached run's failure reason is only in its log; `session report` points at itself

|             |                                                     |
| ----------- | --------------------------------------------------- |
| Status      | in-progress (branch `claude/session-cli-fixes`)     |
| Recorded    | 2026-10-07                                          |
| Observed in | agent-harbor @ 038405d69                            |
| Area        | `crates/ah-cli/src/review_detach.rs`, `crates/ah-cli/src/session_report.rs` |

## Observed

A detached `ah session new` whose agent could not start (session
`8b960b57-a4a2-4adb-93ac-d95f6d3dc90f`):

```text
$ ah session show 8b960b57-…         # Status: failed, nothing else
$ ah session logs 8b960b57-… --tail 40   # empty
$ ah session report 8b960b57-…
claude 8b960b57-… failed after 4s
next: ah session report 8b960b57-… --detail
$ ah session report 8b960b57-… --detail
…
(no worker left an account)
```

The cause existed only in
`~/.local/share/agent-harbor/detached-runs/8b960b57-…/detached-run.log`:

```text
Error: Failed to execute agent in sandbox; …
Caused by:
    Process execution failed: sandbox network setup cannot be honoured: slirp4netns, needed for the requested internet access not found on PATH; …
```

The stored report (`session-reports/8b960b57-….json`) had `"artifacts":[]`,
although the launcher's `start_report` registered the detached log as an
artifact.

## Expected

`ah-lib/skills/Agentic-Development-With-Agent-Harbor.md` § "Driving a session":

> Prefer `ah session report` over reading logs: the report is written for a
> reader, logs for a debugger.

and the report module's own rule that a run's report is "the single advertised
report for a finished run". A report that says `failed` and then sends the
reader to a `--detail` that has nothing does not answer the one question a
failed run raises.

## Evidence

- `assemble_report` writes only the artifacts passed at finish time; the
  detached path finishes with `&[]`, discarding the started report's
  `("detached log", …)` artifact.
- `DetachedChildSettlement::settle` receives the run's `Result` and records only
  `Succeeded`/`Failed`; the error is dropped.
- `next_action`'s fallback for a failed run with no workers is
  `next: ah session report <id> --detail`.

## Related

- `issues/2026-10-07-sandbox-failures-are-all-blamed-on-disabled-network-egress.md`
