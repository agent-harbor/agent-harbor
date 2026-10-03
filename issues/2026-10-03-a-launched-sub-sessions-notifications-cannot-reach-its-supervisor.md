# A launched sub-session's notifications cannot reach its supervisor: the launcher gives it its own session id and its own daemon database

|             |                                                                                                                                                     |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                                |
| Recorded    | 2026-10-03                                                                                                                                          |
| Observed in | agent-harbor @ d5bb1517ba                                                                                                                           |
| Area        | `crates/ah-cli/src/agent_launchers.rs` (`recording_infrastructure_env_vars_for_session`); `crates/ah-cli/src/review.rs` (`review_recording_daemon_reviewer_env`); `crates/ah-cli/src/session_progress.rs` (`ProgressChannel::attach`, `resolve_recipient_session`) |

## Observed

`specs/Agent-Notification-Channel.md` § "Whose queue a producer publishes to" gives
`AH_SESSION_ID` one meaning on the producer side:

> `AH_SESSION_ID`, exported by the session bootstrap into every process it launches. A
> child publishes to the agent that is waiting on it

`resolve_recipient_session` implements exactly that, and makes the variable the
winning source. But two things the launcher does mean a *recorded sub-session* never
has the enclosing agent's coordinates:

1. **The id names the child, not the waiter.**
   `recording_infrastructure_env_vars_for_session(&session_id)` pushes
   `AH_SESSION_ID=<the launched session's own recording id>`, where `session_id` is
   the `uuid::Uuid::new_v4()` generated for that launch a few lines above. An
   existing cell pins this deliberately
   (`recording_infrastructure_env_for_session_forwards_recorder_session_id`):

   > ambient AH_SESSION_ID must not override the recorder-owned session id

2. **The database names the run, not the machine.**
   `review_recording_daemon_reviewer_env` sets `AH_HOME` and `AH_DAEMON_DB_PATH` to
   the review run's own `daemon.sqlite`, and both keys are in the launcher's
   `PASSTHROUGH_KEYS`, so the recorded child inherits them.
   `Database::default_daemon_path` honours `AH_DAEMON_DB_PATH` first, so
   `ProgressChannel::attach` inside a reviewer opens the run-local database rather
   than the one the supervisor's `ah agent monitor` is reading.

So a reviewer sub-session that runs a producer publishes into a queue keyed by *its
own* id, inside a database *no supervisor monitor has open*. Two independent reasons,
either of which alone is sufficient.

This was invisible while every class-2 producer ran in the **coordinator** process:
`ah review`'s own `session.finished` is published by the process the supervising agent
launched, which inherits the supervisor's `AH_SESSION_ID` and the default daemon
database, and so lands correctly. M6's `issue.confirmed` is the first kind whose whole
purpose is to be published *mid-run, from inside the child*, and it is the first to hit
this.

## Expected

`specs/Agent-Notification-Channel.md` § "An issue was confirmed" states the point of
the kind:

> The parent may be duplicating the work, or building on the defect, right now

and § "Whose queue a producer publishes to" states that a child publishes to the agent
waiting on it. A reviewer launched by `ah review` that runs
`ah agent issue confirmed` should therefore reach the agent that launched the run. It
reaches nobody.

## Evidence

Read, not inferred, at `d5bb1517ba`:

- `crates/ah-cli/src/agent_launchers.rs:480-484` — `AH_SESSION_ID={session_id}`, where
  the caller at `:1670` is `let session_id = uuid::Uuid::new_v4().to_string();`.
- `crates/ah-cli/src/agent_launchers.rs:2504-2524` — the cell that asserts the ambient
  (supervisor's) value must lose to the recorder-owned one.
- `crates/ah-cli/src/review.rs:3603-3637` — `AH_HOME` and `AH_DAEMON_DB_PATH` set to
  the run's own daemon home; applied to the reviewer command by
  `apply_review_recording_daemon_reviewer_env`.
- `crates/ah-local-db/src/connection.rs:1000-1006` — `AH_DAEMON_DB_PATH` wins.
- `crates/ah-cli/tests/agent_monitor.rs`,
  `test_a_child_can_report_a_confirmation_mid_run` — the end-to-end cell sets
  `AH_SESSION_ID` to the supervisor explicitly, because nothing in production does.

## Suggested direction (optional)

Not specified which way this should resolve, and the trade-offs differ:

- **Export the enclosing session alongside the owned one.** The launcher already knows
  the ambient value it is overriding; carrying it as a second variable (an
  `AH_PARENT_SESSION_ID`, say) lets a producer that wants the *waiter* ask for it
  without changing what `AH_SESSION_ID` means for the twelve launching commands or for
  `ah-lib/loops/spawn-parentage.ts`, which reads it as "which session am I".
  Cost: a second variable for one subsystem, which is the thing `spawn-parentage.ts`
  explicitly argues against.
- **Resolve the parent out of the ledger.** M1 records parentage at the spawn point, so
  `AgentSessionRecords` can answer "who is waiting on this session". Cost: it makes the
  recipient depend on a row, which is the asymmetry
  `2026-09-28-producer-publishes-to-a-session-queue-no-monitor-can-open.md` is about,
  and it would change the recipient of every producer, not just this kind.
- **Give the publishing commands an explicit recipient.** A `--notify <SESSION>` on
  `ah agent issue confirmed|withdrawn` leaves every other producer alone. Cost: it
  works only where something sets it, so it is a mechanism rather than a fix.

The database half has to be answered either way: whichever session is named, the event
must be appended to a database the reader has open.

## Related

- `issues/2026-09-28-producer-publishes-to-a-session-queue-no-monitor-can-open.md` —
  the other half of the same asymmetry: the producer does not resolve the id it
  publishes to, while `ah agent monitor` requires a row.
- `milestones/2026-10-01-agentic-ux-improvements.milestones.org` § M6, whose third
  deliverable is un-ticked because of this, and § M5, which settled the precedence
  this issue does not propose reopening.
- `specs/Agent-Notification-Channel.md` § "Whose queue a producer publishes to".
