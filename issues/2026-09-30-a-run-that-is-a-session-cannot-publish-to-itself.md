# A review run registers its own session but cannot publish notifications to it without an external `AH_SESSION_ID`

|             |                                                    |
| ----------- | -------------------------------------------------- |
| Status      | open                                               |
| Recorded    | 2026-09-30                                         |
| Observed in | agent-harbor @ b319fc9f6d |
| Area        | `crates/ah-cli/src/session_progress.rs` — `ProgressChannel::attach` |

## Observed

A detached three-reviewer review run (`88759081-48a8-4518-8bdd-6fd7c18b9aa5`) passed
its one-hour soft threshold and published **no** `session.slow`. Its own session row
existed and was `running` the whole time:

```sh
$ sqlite3 …/daemon.sqlite "select id,status from sessions where id='88759081-…'"
88759081-48a8-4518-8bdd-6fd7c18b9aa5|running
```

The producer never attached — no "publishing notifications to the enclosing session's
queue" line, no `recipient_session`, at debug level. The cause is that
`ProgressChannel::attach` resolves its recipient from the environment alone:

```rust
let recipient_session = non_empty(std::env::var(ENV_SESSION_ID).ok())?;
```

The invocation had not set `AH_SESSION_ID` — operator error on my part, and the code
did exactly what it says. But the run **is** a session: since M8 it calls
`ReviewRunSessions::register_run` and writes its own row before the reviewers start.
So a command that has just created a session of its own, and knows its id, still
publishes nothing about itself unless some *other* process happens to have named a
session in its environment.

Grepping `session_progress.rs` for any fallback to the run's own registered session
returns nothing.

## Expected

`specs/Agent-Notification-Channel.md` § "2. Progress from sessions this agent spawned"
justifies the channel by what it prevents: "The parent is otherwise polling, or worse
acting on the assumption that work is still running". A detached run is the case where
that matters most — the caller has exited, and the notification is the *only* thing
that will tell it the run finished or went slow. It is also the case most likely to
have no ambient `AH_SESSION_ID`, because there is no enclosing agent session: the run
was launched from a shell.

So the arrangement inverts where it is needed most. A foreground run inside an agent
session publishes fine; a detached run launched from a terminal publishes nothing,
silently.

**Where the specification is incomplete.** § "Lifecycle" says "One monitor per agent
session, started when the session starts so no early event is missed. The session
bootstrap owns this", which describes the *consumer* side and assumes an enclosing
session exists. It does not say what a command that creates a session should publish
to, and before M8 the question could not arise for `ah review` because a run was not a
session. **Proposed**: a command that registers a session publishes to that session by
default, with `AH_SESSION_ID` naming a *different* recipient (an enclosing supervisor)
when set. That preserves today's behaviour wherever it works and closes the case where
it silently does not.

Note the interaction with an already-filed asymmetry: `attach` publishes whenever
`AH_SESSION_ID` is set *without* requiring a session record, while the monitor requires
one. Whatever resolves the recipient should apply one rule to both ends.

## Evidence

```sh
# the run's own session row, live, for the whole hour
sqlite3 …/daemon.sqlite "select id,status from sessions where id='<run-id>'"   # running

# the producer's attach line, at AH_LOG_LEVEL=debug: absent
grep -c 'publishing notifications to the enclosing session' <log-dir>/*.log     # 0

# the child's environment: everything but the session id
tr '\0' '\n' < /proc/<child-pid>/environ | grep '^AH_'
#   AH_LOG_DIR=…  AH_LOG_LEVEL=debug  AH_REVIEW_DETACHED_CHILD=1  AH_REVIEW_DETACHED_RUN_DIR=…
#   (no AH_SESSION_ID)

# and the resolution itself
grep -n 'let recipient_session' crates/ah-cli/src/session_progress.rs
#   102:  let recipient_session = non_empty(std::env::var(ENV_SESSION_ID).ok())?;
```

Not established: whether `ah implement` and the other session-registering commands
have the same gap. The resolution is shared (`ProgressChannel::attach`), so they
plausibly do, but I only exercised `ah review`.

## Suggested direction (optional)

The run already threads a `ReviewRunSessions` handle through the code that publishes
(`run_prepared_reviewers` has both), so the id is in hand at the call site; the change
is which id `attach` is given rather than new plumbing. Deciding the precedence
deliberately matters more than the wiring: an enclosing supervisor's id should win over
a self-registered one, because the supervisor is the reader that cannot poll.

## Related

- `specs/Agent-Notification-Channel.md` § "2. Progress from sessions this agent spawned", § "Lifecycle"
- `milestones/2026-09-26-Agent-Notification-Channel.milestones.org` § M8 — which made a run a session, and so made this fixable
- `issues/2026-09-28-producer-publishes-to-a-session-queue-no-monitor-can-open.md` — the other half of the recipient-resolution asymmetry
