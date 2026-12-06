# Forking and Fan-Out

Part of [Agentic Development with Agent Harbor](../Agentic-Development-With-Agent-Harbor.md).

Forking creates a session from a point another one reached; fan-out is the sessions
a run spawned. On a copy-on-write provider each costs tens of kilobytes; on the
`worktree` fallback each is a full checkout
([Sessions § Workspaces](Sessions.md#workspaces) says how to tell which you
got). Fork without hesitation where branches are copy-on-write, and
[clean up](Cleanup-And-Resources.md) on the way out.

## Fork a session you are driving (from outside)

To explore onward from a point a session already reached, fork it rather than
starting fresh:

```sh
ah session moment <session-id>                 # mark the point
ah session branch <session-id> --moment <m> \
  --message "Try the alternative approach instead: …"
```

The fork inherits that session's context, so it needs no re-briefing — exploring
an alternative is cheap in context as well as on disk.

## Fork yourself (from inside a session)

A defect that is not your task goes to a fork, not into your context:

```sh
ah agent command fork --message "fix the off-by-one in the parser"
```

That marks where you are, branches the session from that moment with your message
injected, and prints the child's session id. The fork **inherits your context**, so
it needs no briefing, and your own context stays on your task. Use it freely,
including before any change that might leave the workspace unusable.

**Do not use `ah session moment` / `ah session branch` from inside a session.**
They address the local daemon by name, and a session's environment is deliberately
scrubbed of the coordinates that name it, so from inside they answer
`404 Session Not Found` or reach no daemon at all. `fork` goes through a capability
your launch bound for you, scoped to your own session. If `fork` reports that no
endpoint was bound, your launch has no forkable session (a launch with no
monitoring daemon registers none): record the defect, do not retry with
`ah session branch`.

## Ask what you spawned

The notification channel tells you when a run **you** spawned ends
([Notifications](Notifications.md)). It does not tell you what _that_ run spawned,
and the coordinator's stdout will not either. Ask:

```sh
ah session children <id>          # direct children: id, status, depth
ah session tree <id>              # the whole subtree, indented by depth
ah session children <id> --json
ah session tree <id> --json
```

`tree` is exactly `children --recursive`, so the two cannot disagree;
`--recursive --max-depth <N>` stops the walk at a depth. Read the one `--json`
shape rather than splitting columns:

```json
{
  "session": "<id>",
  "recursive": true,
  "count": 2,
  "children": [
    { "id": "<child>", "status": "finished", "depth": 1, "parents": ["<id>"] },
    { "id": "<grandchild>", "status": "reclaimed", "depth": 2, "parents": ["<child>"] }
  ]
}
```

`ah session show <id>` prints a `Children:` line, with the command to expand it
when the count is non-zero, and `childCount` plus `childSessionIds` under `--json`.
A leaf says `0`; a count that could not be computed says `unknown`, not `0`.

**An unknown id is an error, not an empty list.** "No children" and "no such
session" are different answers; the command names the id and sends you to
`ah session show`. This is also how you notice you reached the wrong server: these
are REST observation commands and resolve the local daemon unless you pass
`--remote-server` or `--api-base-url`. A run has its own recording daemon, so the
daemon reachable from inside a session is not always the one holding the session
you asked about.

**Seven statuses are terminal:** `completed`, `failed`, `cancelled`, `finished`,
`reclaimed`, `stopped` and `interrupted`
([Agent-Session-Supervision.md § 2.1](../../../specs/Agent-Session-Supervision.md#21-the-persisted-status-taxonomy-and-why-the-terminal-end-has-two-axes)
owns the set). A terminal check you write must admit every one, or it waits for
ever on a child that will never change again. Two of them carry no verdict:
`finished` means the work ended and the child's workspace clone is deliberately
kept, `reclaimed` that its resources were released. `stopped` and `interrupted`
are resumable. The verdict itself comes from `ah session report <id>`.

**The count is about the ledger, not about what is running.** Every edge is written
by Agent Harbor's own spawn path. A worker an agent starts through its _own_
tooling — a built-in subagent facility, a process forked inside its workspace — is
not a node. Measured: a reviewer ran a sub-agent inside its own clone while the
ledger held three sessions under the run and four agent processes were alive. When
the question is how many are _running_, count processes
([Liveness and Failure Modes](Liveness-And-Failure-Modes.md)), never children.

**`ah session branches` does not answer this.** It lists the timeline forks taken
from a session, a different graph; its empty output has been read as "nothing was
spawned" by an agent whose run had three reviewers under it.
