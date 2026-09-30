# A parent cannot ask what sessions its session spawned, so a fan-out is invisible until something goes wrong

|             |                                                    |
| ----------- | -------------------------------------------------- |
| Status      | open                                               |
| Recorded    | 2026-09-30                                         |
| Observed in | agent-harbor @ dd404966fa |
| Area        | `ah session` (no child/tree query); `specs/Agent-Notification-Channel.md` |

## Observed

A supervising agent that spawns an Agent Harbor session has no way to learn that the
session spawned sessions of its own.

Measured during a live three-reviewer review run (`88759081-48a8-4518-8bdd-6fd7c18b9aa5`),
after the run began registering a parent session with its reviewers as children:

```sh
$ sqlite3 …/daemon.sqlite \
    "select id,status from sessions where parent_session_ids like '%88759081-…%'"
88759081-….security-auth|running
88759081-….security-injection|running
88759081-….security-secrets|running
```

So the parentage **is** recorded. No command exposes it. `ah session --help` offers
`branches` — "List child branches in the session DAG" — which is the branch DAG, not
the session one. There is no `ah session children`, no `--tree`, and `ah session show`
prints no child count.

In an earlier run of the same command a reviewer spawned a sub-agent of its own, and
the only reason the supervising agent noticed was an unexpected process count: a
watcher counting `.claude-wrapped` processes with a cwd under `/tmp/ah-zfs-clones`
read 3 where 2 were expected. That is the available method today — counting processes
on the host — and it does not work for a remote executor at all.

**Measured live, and it narrows the defect further.** During this same run a reviewer
spawned a sub-agent *inside its own workspace* — two agent processes sharing one clone:

```sh
pid 523558 elapsed=07:20 clone=branch-a68cc00b     # the reviewer
pid 590917 elapsed=00:56 clone=branch-a68cc00b     # its sub-agent
pid 523596 elapsed=07:20 clone=branch-554a7498     # a second reviewer
```

while the ledger held **three** sessions under the run, not four:

```sh
$ sqlite3 …/daemon.sqlite "select count(*) from sessions where parent_session_ids like '%<run-id>%'"
3
$ sqlite3 …/daemon.sqlite "select id from sessions where parent_session_ids like '%<run-id>.%'"
(no rows)
```

So parentage stops at depth 1: a reviewer's own sub-agents are **not registered as
sessions at all**, and there are therefore no grandchild rows for any query to return.
That means a CLI filter over `parent_session_ids` — the fix this issue first proposed —
would report a fan-out of three and miss the fourth agent entirely. It would be
accurate about what the ledger holds and wrong about what is running, which is worse
than reporting nothing.

The registration gap is the primary defect; the missing query is secondary and
depends on it.

**And the registration gap is a missing capability rather than unwired plumbing.**
There is no generic "register this session under that parent" API to call.
`ReviewRunSessions::register_reviewer` (`crates/ah-cli/src/review_session.rs`) is
private to `ah review`: it composes the id itself as `<run-id>.<reviewer>` and writes
`parent_session_ids` directly. `ah claude` has no equivalent — `create_session`,
`insert_session` and `upsert_session` do not exist anywhere in the agent-start path or
in `ah-local-db`. So M8 gave one command a bespoke mechanism instead of giving the
model a general one, and any agent that spawns another agent is outside it by
construction.

That decides the shape of the fix: the session-registration path has to become
something an arbitrary agent-launching command can call with a parent id, before
either a tree query or a descendant aggregate can be correct.

## Expected

`specs/Agent-Notification-Channel.md` § "2. Progress from sessions this agent
spawned" states why a parent is entitled to know anything at all:

> `session.finished` … the session reaching a terminal state … **The parent is
> otherwise polling, or worse acting on the assumption that work is still running**

The same reasoning applies one level down and is not currently served. A parent that
cannot see a fan-out cannot distinguish "one slow session" from "twelve sessions
thrashing", so it cannot tell whether `session.slow` means *investigate the child* or
*investigate the child's twelve children*. It also cannot attribute cost: twelve
descendants spend twelve budgets against a single visible id.

**Where the specification is incomplete, and why the answer is not "send more
events".** The spec is deliberately and correctly hostile to volume: § "Keeping the
bar high" exists precisely to stop a channel that floods its reader, and this project
has already paid for violating it — a coalescing defect delivered seventeen
`session.slow` lines for one unchanged condition. Propagating grandchild events
upward would reproduce that at fan-out scale: six reviewers each spawning sub-agents
would push dozens of events about work the parent never requested.

So the gap is not a missing event class. It is that the spec says nothing about
**structure**, which is a different kind of fact from progress: it changes rarely, it
is small, and it is only wanted when the reader asks. **Proposed**: structure is
*pulled*, never pushed — a session's children are queryable (`ah session children <id>`,
or a `--tree` on `session show`) — and where a descendant's state does belong on the
channel it is **aggregated into the event the parent already receives** rather than
added as new events. `session.slow` already fires per run, and a run's terminal state
is already derived from its children (`FanOutParent`), so "12 descendants, 1 slow" is
a field on an existing event rather than twelve of them.

## Evidence

```sh
# the rows exist
sqlite3 ~/.local/state/agent-harbor/daemon.sqlite \
  "select id,status from sessions where parent_session_ids like '%<run-id>%'"

# nothing surfaces them
ah session --help | grep -iE 'child|tree|descend'
#   branches             List child branches in the session DAG      <- branch DAG, not sessions
ah session show <run-id>          # no child count
```

This became reportable only once `ah review` registered a parent session (M8 of
`milestones/2026-09-26-Agent-Notification-Channel.milestones.org`, landed
2026-09-30). Before that a run was not a session and had no children to list, so the
gap was structural rather than a missing query — which is why it is filed now and not
earlier.

**Established since filing: this is a CLI gap, not a model gap.** The REST contract's
`Session` type already carries the field — `parent_session_ids`, serialized as
`parentSessionIds` (`crates/ah-rest-api-contract/src/types.rs`) — so a REST client can
already see a session's parentage, and `GET /sessions` can be filtered on it. What is
missing is only the CLI surface over data the contract, the ledger and the API all
already carry. That makes the fix smaller than this issue first suggested: no new
field, no new endpoint, no model change.

What remains genuinely unestablished is whether the *inverse* direction is served —
whether anything answers "which sessions have this one as a parent" without the caller
listing and filtering client-side. If it does not, that is the one piece of work beyond
a CLI filter.

**A second, smaller observation about the child rows that do exist.** Measured in the
same run at t=30min: `security-injection` had written its `.status` file with exit 0,
its agent process was gone, and its session row still read `running` — as did both
siblings'.

That is deliberate, not a defect. `finish_reviewer` is called for every child in one
batch just before the parent publishes `session.finished`, and the comment at the call
site gives the reason: "every child session is terminal before the parent's single
`session.finished` is published, so a reader that follows the event to the session
graph never finds a finished parent over a child still claiming to run." The invariant
is parent-relative and it holds.

The cost is that the invariant is not real-time. A supervising agent that polls child
rows mid-run sees `running` for a reviewer that finished twenty minutes earlier, so the
child rows answer "what did this fan-out consist of" but not "how far along is it".
Any tree view built on them should either say so or mark each child terminal when it
actually exits — which would need the ordering guarantee re-established some other
way, since the batch is currently what provides it.

## Suggested direction (optional)

A query over rows that already exist, which is why this is small: `parent_session_ids`
is populated, so `ah session children <id>` is a filter, and `--tree` is that filter
applied recursively with a depth bound. Worth deciding deliberately: whether the
default depth is 1 (children) or unbounded (descendants), because a supervising agent
usually wants "did this fan out, and how wide", which depth 1 plus a count answers
more cheaply than a full tree.

The aggregate half is a field on `session.slow` / `session.finished`, not a new kind.
`FanOutParent` already computes over the child set, so it is the natural place.

## Related

- `specs/Agent-Notification-Channel.md` § "2. Progress from sessions this agent spawned", § "Keeping the bar high"
- `milestones/2026-09-26-Agent-Notification-Channel.milestones.org` § M8 — the parentage this depends on
- `crates/ah-notification-routing/src/fan_out_parent.rs` — `FanOutParent`, which already reasons over the child set
