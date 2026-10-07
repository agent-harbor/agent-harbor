# A delivered prompt to a CLI-launched session is never projected, and recovery retries it for ever

|             |                                                                                         |
| ----------- | --------------------------------------------------------------------------------------- |
| Status      | open                                                                                    |
| Recorded    | 2026-10-07                                                                              |
| Observed in | agent-harbor @ 5488d9243 plus branch `claude/session-cli-fixes` (which first made such a prompt deliverable) |
| Area        | `crates/ah-rest-server/src/ahr_events.rs` (`write_delivery_event_once`), `crates/ah-server/src/recorder.rs` |

## Observed

With the per-user daemon's `task_manager_sock` accepting prompt subscribers, a
prompt to a session launched by `ah session new --branch … --non-interactive
--detach` is delivered — the durable operation reads

```text
('4048775c-148e-4389-85e7-f16445a64845', 'delivered', 1, '2026-10-07T15:39:59.577Z', '', None)
```

(`operation_id, state, attempt, transport_acked_at, last_error,
projection_completed_at`) — but its projection into the session's history never
completes, and the daemon logs, every five seconds for as long as it runs:

```text
WARN ah_rest_server::dependencies: Durable session delivery projection recovery will retry
error=transport error: AHR event index 0 for session 86eb6712-… contains data outside
delivery identity 4048775c-…
```

A second prompt was delivered as well (`deliveryState: delivered`), so ordering is
not blocked; what is lost is the user's turns in the session's recorded history,
and the log is flooded.

## Expected

`specs/REST-Service/API.md` (`POST /api/v1/sessions/{id}/prompt`): "`delivered`
means the message reached the transport the session offered", and the delivered
message is part of the session's history that `ah session timeline` and the
recording expose. A finalized operation should project once, not retry without
end.

## Evidence

Two writers own one file. The recording aggregator writes the recorder's events
into `<recordings>/<session>/events.ahr` under the AHR-only policy, assigning its
own event indices from 0. The REST session store projects a delivered operation
into the **same** file under an indexed policy, which requires the SQL delivery
sequence to equal the AHR index; `write_delivery_event_once` finds the preferred
index already occupied by the recorder's event and refuses
(`!self.policy.writes_to_sqlite()` fails), so the projection can never succeed.

Not observed before this branch only because no CLI-launched session could be
prompted at all.

## Suggested direction (optional)

Either project deliveries for aggregator-recorded sessions under the AHR-only
rule (next free index, with the delivery identity as the recovery key — the rule
the function already applies for `AhrOnly`), or give the projection a stream of
its own. The first keeps one file per session; the second keeps the indexed
policy's cursor equality. Either needs a cell that prompts a recorder-attached
session and asserts the turn appears in `ah session timeline`.

## Related

- `issues/2026-10-07-a-detached-empty-start-hands-back-an-id-no-agent-listens-on.md`
