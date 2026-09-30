# A session's status cannot say "the work ended, the resources have not been released", so a finished child must lie about running

|             |                                                    |
| ----------- | -------------------------------------------------- |
| Status      | open                                               |
| Recorded    | 2026-09-30                                         |
| Observed in | agent-harbor @ e77e63c12d |
| Area        | `SessionStatus` (`crates/ah-rest-api-contract/src/types.rs`); `crates/ah-cli/src/review_session.rs`; `crates/ah-notification-routing/src/agent_session_records.rs` |

## Observed

Measured 30 minutes into a live three-reviewer review run
(`88759081-48a8-4518-8bdd-6fd7c18b9aa5`): the `security-injection` reviewer had
written its status file with exit 0 and its agent process was gone, while its session
row — and both siblings' — still read `running`.

```sh
$ sqlite3 …/daemon.sqlite "select id,status from sessions where parent_session_ids like '%88759081-…%'"
88759081-….security-auth|running
88759081-….security-injection|running      # process gone, .status written, exit 0
88759081-….security-secrets|running
```

This is deliberate. `ReviewRunSessions::finish_reviewer` is called for every child in
one batch immediately before the parent publishes `session.finished`, and the call
site states the invariant it protects: "every child session is terminal before the
parent's single `session.finished` is published, so a reader that follows the event to
the session graph never finds a finished parent over a child still claiming to run."

The invariant is right. The batch is a workaround for a missing status.

## Expected

A session should be able to say *the work ended and its resources are still held*.
Today it cannot. Every terminal value in `SessionStatus` describes **how the work
ended** — `Completed`, `Failed`, `Cancelled`, plus `Stopped` — and none describes
whether the session's substrate has been released:

|                        | work still going | work ended                          |
| ---------------------- | ---------------- | ----------------------------------- |
| resources live         | `Running`        | **no status for this**              |
| resources released     | —                | `Completed` / `Failed` / `Cancelled` |

So a reviewer that has exited while its ZFS clone is deliberately preserved has no
honest status available: `running` is wrong about the agent, and `completed` is wrong
about the clone — and the clone matters, because a preserved workspace is precisely
what the run's teardown and the resource reaper are still reasoning about. Marking the
children in a batch avoids saying the wrong thing by saying nothing until the end.

The cost is that the child rows answer "what did this fan-out consist of" but not "how
far along is it". A supervising agent polling them mid-run sees `running` for a
reviewer that finished twenty minutes earlier.

**The same axis is already modelled one layer down**, which is the strongest argument
that sessions are missing it rather than that it does not belong. `ResourceIntentState`
(`crates/ah-local-db/src/resource_intents.rs`) is `Creating` → `Running` →
`Terminating` → terminal: the resource's own lifecycle, distinct from the work that
created it. Sessions conflate the two.

**Where the specification is incomplete. Proposed**: split the terminal end of
`SessionStatus` along the axis the resource ledger already uses — an outcome
(`Completed`/`Failed`/`Cancelled`) reached when the *work* ends, and a distinct
resources-released state (`Reclaimed`, or `Destroyed`) reached when the substrate is
let go. A child could then be marked the moment it exits, truthfully, and the parent's
"children before parents" ordering would key on the *reclaimed* state rather than on a
batch write — which is stronger than today's guarantee, because it would be enforced
by the state machine rather than by call ordering in one function.

Note that whatever is chosen has to be reflected in
`agent_session_records::TERMINAL_STATUSES`, which currently lists exactly
`["completed", "failed", "cancelled", "stopped"]` and is what makes `ah agent monitor`
exit. A reader must not treat "work ended, resources held" as end-of-stream if events
can still arrive for that session — and must treat "reclaimed" as terminal.

## Evidence

```sh
# the status vocabulary: every terminal value is an outcome, none is a resource state
grep -A14 'enum SessionStatus' crates/ah-rest-api-contract/src/types.rs
#   Queued Provisioning Running Pausing Paused Resuming Stopping Stopped Completed Failed Cancelled

# nothing named for the resource half
grep -iE 'Reclaimed|Destroyed|Released|Reaped' crates/ah-rest-api-contract/src/types.rs   # no status variant

# the ledger, which does model it
grep -A8 'enum ResourceIntentState' crates/ah-local-db/src/resource_intents.rs
#   Creating Running Terminating …
```

Not established: whether any REST or WebUI consumer would mis-render a new terminal
variant. `SessionStatus` is in the published contract, so adding a variant is a
contract change and the compatibility rules in `specs/Remote-Mode.md` apply; I did not
check them.

## Suggested direction (optional)

Adding the variant is small; the consequences are where the care goes. Three things
would need deciding together: the `TERMINAL_STATUSES` membership above; whether the
parent's release ordering keys on the new state (it should, since that is what makes
the ordering structural); and whether existing rows migrate, given that every session
ever recorded used the conflated vocabulary.

Worth doing as its own change rather than inside a feature, because it touches the
published contract, the notification reader's exit condition, and the teardown
ordering at once.

## Related

- `crates/ah-cli/src/review_session.rs` — `finish_reviewer` and the batch it is called in
- `crates/ah-notification-routing/src/fan_out_parent.rs` — `FanOutParent`, which derives a parent's state from its children
- `specs/Task-Resource-Management.md` §6 — "destroy children before parents", the ordering this would make structural
- `issues/2026-09-30-a-parent-cannot-see-that-its-session-fanned-out.md` — the observation that led here
