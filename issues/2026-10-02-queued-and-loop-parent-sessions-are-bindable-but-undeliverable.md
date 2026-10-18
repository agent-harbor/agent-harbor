# Two session states are bindable but undeliverable, so a feedback request against them can never be answered

|             |                                                        |
| ----------- | ------------------------------------------------------ |
| Status      | open                                                   |
| Recorded    | 2026-10-02                                             |
| Observed in | agent-harbor `32b20b43b` (`agents-to-dev-2026-09-30`)  |
| Area        | session delivery, feedback requests, loop-driver tasks |

## Observed

issue `2026-09-30-rest-launched-live-sessions-cannot-be-answered`, closed in `b5b902fa2a` made delivery
liveness-agnostic: a live session is pushed through its structured-prompt
consumer when it has one and otherwise through the PTY wrapping its TUI, and a
session that is not running is resumed. Two session states fall outside all
three routes, yet both can be bound to a feedback request:

1. **A `queued` session that has never run.** It has no process, so there is no
   consumer and no PTY, and there is nothing to resume to — `respond` fails on
   both transports.
2. **The parent session of an `engine: agent-harbor` task.** It runs the loop
   driver, which registers neither delivery route, but it is listed, selectable
   and reported `running`. Answering a request bound to it fails with
   `no live prompt subscriber; terminal delivery also failed: no recorder
connection available`.

The second is what made `scenario_original_m2_saturation_matrix` keep failing
after the liveness-agnostic fix landed. That fix is correct and is not the
cause here: the suite was binding to a session that has no route at all. Two
test-side bugs chose it — `session_for_text` scanned a per-session text map in
which the parent mirrors every child event as `sub_agent`, so it picked the
parent roughly half the time, and the delayed suites took the first listed
session. Both are fixed in `894127c84`; this record is about the product
behaviour they exposed, which is unchanged.

## Expected

**Not decided by any spec.** [Session Lifecycle](../specs/Session-Lifecycle.md)
§ Unified Delivery says delivery is liveness-agnostic _because the durable inbox
is appended before anything is pushed to a process_. Read literally, a `queued`
session should accept a delivery and consume it on its first turn. In practice
the inbox does not survive to that turn and the call 409s.

**Proposed**, two independent decisions:

- **Queued sessions.** Either the durable inbox genuinely survives to the
  session's first turn — which is what the specification already claims — or
  `create_feedback_request` refuses a session that has never run, so the
  request is never created rather than created and unanswerable. The present
  behaviour is the worst of the two: the request exists, the agent blocks on it,
  and no answer can reach it.
- **Loop-driver parent sessions.** Either the parent registers a delivery route,
  or it rejects being bound as a feedback target. Being listed, selectable and
  `running` while being undeliverable is a trap for every client — the editor
  plugins, the WebUI and `ah feedback respond` all let a user pick it.

## Reproduction

For the parent-session case, bind a feedback request to the parent session of an
`engine: agent-harbor` task and answer it:

```
no live prompt subscriber; terminal delivery also failed:
no recorder connection available
```

For the queued case, create a session-bound feedback request against a session
still in `queued` and answer it before it starts.

## Investigation

Found while migrating the ide-e2e scenario fixtures to the authoritative
supervisor decision. The wrong-session selection was confirmed to be
independent of that migration by re-running the failure with the pre-migration
fixture restored: identical failure. With the binding corrected,
`scenario_original_m2_saturation_matrix` passes.

Both cases are the same shape as the defect the liveness-agnostic ruling fixed —
a request that exists and blocks an agent but has no reachable transport — so
they belong with it rather than being separate families.
