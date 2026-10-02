# A fan-out is visible only by listing every session and filtering client-side, and a descendant's state never reaches the event the parent already receives

|             |                                                                                                                                       |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                  |
| Recorded    | 2026-09-30                                                                                                                            |
| Narrowed    | 2026-10-02, after M1 and M2 of `milestones/2026-10-01-agentic-ux-improvements.milestones.org`                                         |
| Observed in | agent-harbor @ dd404966fa, re-measured after M2                                                                                       |
| Area        | `FilterQuery` (`crates/ah-rest-api-contract/src/types.rs`); `crates/ah-cli/src/session_cmd.rs`; `specs/Agent-Notification-Channel.md` |

## What this file no longer records

Most of what was filed here is fixed, and the fixed parts have been removed
rather than left to pollute a search. For the record of what they were, see this
file's history and the two milestones that closed them:

- **"No command exposes the parentage."** `ah session children <id>` and
  `ah session tree <id>` now read the session DAG, both take `--json`, and
  `ah session show` reports a child count (M2).
- **`ah session branches` describing itself as the session DAG.** Its help now
  names the branch DAG and points at `children`; `specs/CLI.md` states the
  distinction (M2).
- **"Parentage stops at depth 1."** `runSession` and `runSessionsConcurrently`
  set `parentSessionIds` from the enclosing session, a grandchild is parented to
  _its_ spawner, and the encoding lives in one place
  (`ah_local_db::SpawnParentage`) rather than in each registrar (M1).
- **"There is no generic register-this-session-under-that-parent API."**
  `SpawnParentage` is that API, and `ah review`'s registrar calls it — on every
  execution path, not only the prepared-workspaces one (M1, M2).
- **An agent's own sub-agents being silently absent from the count.** They are
  still absent — nothing in that path touches `ah`, so no edge can be recorded —
  but the command no longer implies otherwise: `specs/CLI/session.md`
  § "ah session children / ah session tree" now states that the session DAG
  records what Agent Harbor spawned and that an internally-spawned worker is not
  a node in it, citing the measurement that found it. A limitation that is
  written down where the command is documented is not an open defect.

Two things survive, and they are what this file is now about.

## Observed

### 1. The inverse direction is not served, so `children` lists everything

Established rather than inferred. `FilterQuery`
(`crates/ah-rest-api-contract/src/types.rs`) is the only filter
`GET /api/v1/sessions` accepts, and its fields are `status`, `agent`,
`projectId`, `orgId`, `taskId`, `page` and `perPage`. There is no parent field.

```sh
$ grep -A16 'pub struct FilterQuery' crates/ah-rest-api-contract/src/types.rs | grep 'pub '
#   status agent project_id org_id task_id page per_page   <- no parent
```

So `ah session children` answers by fetching **every session the caller can
see** with `perPage: 0` and filtering in memory
(`fetch_all_sessions` / `resolve_session_children`,
`crates/ah-cli/src/session_cmd.rs`). That is correct and it is what the original
issue called "the one piece of work beyond a CLI filter" if the inverse query
turned out not to exist. It does not exist.

The cost is not cosmetic at scale: the question "what did this one session
spawn?" transfers the whole table over the wire, and a server-side filter is the
difference between a constant-size answer and one that grows with every session
the installation has ever recorded. It also means the same walk cannot be served
to the WebUI or the SDK without each of them re-implementing it.

### 2. A descendant's state never reaches the event the parent already receives

`FinishedRun` (`crates/ah-notification-routing/src/agent_session_producers.rs`)
carries `workers: Vec<WorkerVerdict>` — the run's **direct** children — and
nothing about generations below them. `session.slow` likewise reports the run.

```sh
$ grep -n 'descendant' crates/ah-notification-routing/src/   # no matches
```

A parent therefore still cannot distinguish "one slow session" from "twelve
sessions thrashing" from an event; it has to go and ask. Pulling the structure
is now possible (that is what M2 added) but the reader has to know to pull.

## Expected

`specs/Agent-Notification-Channel.md` § "2. Progress from sessions this agent
spawned" states why a parent is entitled to know anything at all:

> `session.finished` … the session reaching a terminal state … **The parent is
> otherwise polling, or worse acting on the assumption that work is still running**

For (1), the specification is silent and the expectation is an engineering one:
**Not specified. Proposed** — a parent filter on `GET /api/v1/sessions`, so the
walk M2 implements client-side has a server-side query under it and the CLI, the
WebUI and the SDK share one answer rather than three.

For (2), the spec is deliberately hostile to volume — § "Keeping the bar high"
exists to stop a channel that floods its reader, and this project has already
paid for violating it, with a coalescing defect that delivered seventeen
`session.slow` lines for one unchanged condition. Propagating grandchild events
upward would reproduce that at fan-out scale. **Not specified. Proposed**: where a
descendant's state belongs on the channel it is **aggregated into the event the
parent already receives** rather than added as new events — "12 descendants, 1
slow" as a field on an existing event rather than twelve of them. `FanOutParent`
already derives over the child set, so it is the natural place.

## Evidence

```sh
# (1) no parent filter on the only filter the endpoint accepts
grep -A16 'pub struct FilterQuery' crates/ah-rest-api-contract/src/types.rs

# ... so the CLI fetches the full list and filters in memory
grep -n 'fn fetch_all_sessions' -A12 crates/ah-cli/src/session_cmd.rs

# (2) the event carries direct workers and no descendant roll-up
grep -n 'pub struct FinishedRun' -A22 crates/ah-notification-routing/src/agent_session_producers.rs
grep -rn 'descendant' crates/ah-notification-routing/src/
```

## Suggested direction (optional)

The two are independent and differently sized. The parent filter is a contract
addition plus a `WHERE` clause and could ride with whatever next touches
`GET /sessions`; it also makes `resolve_session_children` a thin client of a
server-side answer rather than the implementation. The aggregate is a field on
two existing event kinds and a derivation on `FanOutParent`, and is worth doing
with M3, which already changes how a parent's state is derived from its
children.

## Related

- `specs/Agent-Notification-Channel.md` § "2. Progress from sessions this agent spawned", § "Keeping the bar high"
- `milestones/2026-10-01-agentic-ux-improvements.milestones.org` § M1, § M2 — what closed the rest of this file
- `crates/ah-notification-routing/src/fan_out_parent.rs` — `FanOutParent`, which already reasons over the child set
- `issues/2026-09-30-a-session-status-cannot-say-the-work-ended-but-the-resources-live.md` — why a child's row is not real-time, which M3 addresses
