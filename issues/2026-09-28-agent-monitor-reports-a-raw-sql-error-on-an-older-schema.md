# `ah agent monitor` fails with a raw SQL error when the session database predates a notification migration

|             |                                                            |
| ----------- | ---------------------------------------------------------- |
| Status      | open                                                       |
| Recorded    | 2026-09-28                                                 |
| Observed in | agent-harbor @ 80cfc7fcde                                  |
| Area        | `crates/ah-cli/src/agent/monitor.rs` — `open_session_pool` |

## Observed

Against a daemon database still carrying the `0002` notification schema, the command
exits with the database's own message and nothing else:

```
Caused by:
    0: error returned from database: (code: 1) no such column: supersedes
    1: (code: 1) no such column: supersedes
```

`supersedes` is added by `0003_agent_session_events_retraction_events.sql`. The reader
deliberately does not migrate — `open_session_pool` is documented "A reader is not a
schema owner: it does not run migrations" — so on any machine whose database has not
been migrated by a writer, the monitor is unusable and says only this.

Measured: the live database's `agent_session_events` had columns
`org_id session_id id ts kind severity source summary follow_up trust correlation_id retracted`
and no `supersedes`; the monitor failed as above; after a producer ran once and migrated
the file, the same command attached and streamed.

## Expected

The refusal to migrate is right and should stay: a reader that migrates a database it
does not own can rewrite schema under a writer, and the comment's reasoning is sound.
What is wrong is the diagnosis.

`specs/Logging-Guidelines.md` opens with the standard this falls short of:

> These guidelines ensure that logs provide **actionable diagnostic information** while
> maintaining performance and security.

`no such column: supersedes` is not actionable: it names an implementation detail of a
migration the reader cannot run, does not say which database, does not say what state it
is in, and does not say what to do. The information needed is all available at the
failure point — the path is already logged one line earlier, and the expected schema
version is known to the binary.

**Where the specification is incomplete.** `Logging-Guidelines.md` governs _logs_; I
found no convention for the quality of user-facing CLI error messages, which is what
this is. **Proposed**: a spec statement that a command failing because a database it does
not own is at an older schema reports the database path, the schema it found, the schema
it needs, and the command that migrates it — and more generally that a raw driver error
is never the outermost message a user sees.

## Evidence

```sh
sqlite3 ~/.local/state/agent-harbor/daemon.sqlite \
  "select group_concat(name,' ') from pragma_table_info('agent_session_events')"
# org_id session_id id ts kind severity source summary follow_up trust correlation_id retracted

ah agent monitor --session <id>   # the error above
```

`monitor.rs` → `open_session_pool` carries the "not a schema owner" comment;
`ProgressChannel::attach` in `session_progress.rs` migrates via
`NotificationStore::open_at_url`, which is why running any producer first clears it.

## Suggested direction (optional)

Probe the schema when the pool opens and fail with a composed message naming the path,
the missing capability and the remedy. That keeps the reader out of the migration
business while making the state it found legible.

## Related

- `specs/Logging-Guidelines.md`
- `crates/ah-notification-routing/migrations/0003_agent_session_events_retraction_events.sql`
