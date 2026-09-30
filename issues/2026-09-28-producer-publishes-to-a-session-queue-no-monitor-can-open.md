# A producer publishes to a session queue that `ah agent monitor` refuses to open, so events accumulate unread

|             |                                                                                                                                              |
| ----------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                         |
| Recorded    | 2026-09-28                                                                                                                                   |
| Observed in | agent-harbor @ 80cfc7fcde                                                                                                                    |
| Area        | `crates/ah-cli/src/session_progress.rs`; `crates/ah-cli/src/agent/monitor.rs`; `crates/ah-notification-routing/src/agent_session_records.rs` |

## Observed

`ProgressChannel::attach` publishes whenever `AH_SESSION_ID` is set and the daemon
database exists. It requires no `sessions` row: the recipient id is taken from the
environment and used directly as the queue key.

`ah agent monitor` requires one. It resolves the id through
`AgentSessionRecords::resolve_within_org`, and with no row it exits:

```
Error: no session `ses_campaign_s17` in this organization: an id that belongs to
another organization is not readable from this one
```

So with `AH_SESSION_ID` set to anything that is not a real session — which is exactly
what happens when `ah review` is run from a shell rather than inside a managed session
— producers write events that no monitor can ever read. The events are not dropped and
no warning is emitted; they accumulate in a queue whose key nothing resolves.

Measured: after setting `AH_SESSION_ID=ses_campaign_s17` with no such row, the monitor
refused to attach while the producer path was willing to publish. Inserting a
`sessions` row for that id made the same queue readable and 19 events were delivered.

## Expected

`specs/Agent-Notification-Channel.md` § "Lifecycle" states the intended arrangement:

> One monitor per agent session, started when the session starts so no early event is
> missed. The session bootstrap owns this

The queue is session-scoped on both sides, so producer and consumer must agree on what
makes a session addressable. Today they disagree: one treats an environment variable as
sufficient, the other requires a record. Whichever rule is right, both ends must apply
it, because the failure is silent on the side that writes.

The monitor's strictness is the correct half — it is what makes a cross-organization id
indistinguishable from an unknown one, which the tenancy criterion requires. So the
producer is the side to change.

**Where the specification is incomplete.** § "Lifecycle" says the bootstrap starts a
monitor per session but never says what a producer must do when it is _not_ inside a
managed session. `ProgressChannel::attach`'s own comment treats that case as ordinary
("running `ah review` outside a session is ordinary"), and it is — but it then resolves
it by publishing anyway. **Proposed**: a producer publishes only to a session it can
resolve by the same rule the reader uses; an unresolvable `AH_SESSION_ID` is a warning
and no publication, so "nobody is listening" is visible rather than inferred from a
queue nobody reads.

## Evidence

```sh
# No sessions row for the id:
sqlite3 ~/.local/state/agent-harbor/daemon.sqlite \
  "select count(*) from sessions where id='ses_campaign_s17'"     # 0
ah agent monitor --session ses_campaign_s17                       # refuses, exits non-zero
# …while a review run with AH_SESSION_ID=ses_campaign_s17 published into that queue.
```

The asymmetry is in the code, not inferred: `attach` reads `ENV_SESSION_ID` and checks
only that the database file exists; `monitor.rs` calls `resolve_within_org` first.

## Suggested direction (optional)

Have `ProgressChannel::attach` resolve the recipient through the same
`AgentSessionRecords` path the monitor uses, and log at `warn` when it cannot. That
keeps the tenancy guarantee in one place instead of two, and turns a silent
accumulation into a line an operator can see.

## Related

- `specs/Agent-Notification-Channel.md` § "Lifecycle"
- `issues/2026-09-28-agent-monitor-reports-a-raw-sql-error-on-an-older-schema.md`
