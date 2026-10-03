# Executors send no feature inventory, no Heartbeat frames and no re-announce replies

|             |                                                                                                 |
| ----------- | ----------------------------------------------------------------------------------------------- |
| Status      | open                                                                                            |
| Recorded    | 2026-10-02                                                                                      |
| Observed in | agent-harbor, Hosted-Tenant-Isolation Batch 11d review                                          |
| Area        | executor side of Executor-Enrollment M8.d/M8.e (`ah-cli` enrollment daemon and enrollment pool) |

## Observed

Executor-Enrollment M8.e is wired on the access point (Batch 11d): a follow-up
`Heartbeat` frame's `feature_health_diff` is applied to the connection's own
organization's inventory, and a diverging `feature_set_hash` is answered on the
heartbeat's own stream with a `FeaturesReannounceRequest`, whose
`FeaturesReannounceResponse` the access point persists when the executor sends
it on a stream of its own.

No production executor exercises any of it:

- The enrollment daemon's `Hello` carries no features
  (`crates/ah-cli/src/agent/enroll.rs`, `Hello::new(&host.name, ...)`; and
  `crates/ah-cli/src/server/enrollment_pool.rs`, `Hello::new(ident.executor_id, ...)`).
  Neither calls `Hello::with_features`, so the server persists no inventory.
- The daemon's connection loop heartbeats with a marker on a unidirectional
  stream (`run_connection_loop` in `enroll.rs` still has
  `TODO: Send actual heartbeat message over control stream`). Nothing outside
  tests constructs `Heartbeat::new`, so no `feature_set_hash` or
  `feature_health_diff` ever reaches the access point.
- Nothing on the executor reads a reply on its heartbeat stream or answers a
  `FeaturesReannounceRequest` with a `FeaturesReannounceResponse`.

Only test executors (`crates/ah-cli/tests/executor_gateway_org_lease.rs`) drive
the path today.

## Expected

The executor side of the M8.d/M8.e protocol
([Executor-Enrollment.md §6.8](../specs/Executor-Enrollment.md), "Feature
health updates"):

1. `Hello::with_features(merged_manifest.features())` during enrollment (M8.b
   probe plus M8.c manifest merge).
2. A `Heartbeat` frame on its own bidirectional stream, carrying the current
   `feature_set_hash` and a `feature_health_diff` of the features whose health
   changed since the last heartbeat.
3. After writing a heartbeat, read the stream to its end: an empty stream means
   the hashes agree; a `FeaturesReannounceRequest` is answered with a
   `FeaturesReannounceResponse` (the full fresh inventory and its hash) on a
   new bidirectional stream.

## Related

Tracked as the open executor-side deliverable of M8.d in
`milestones/Executor-Enrollment.plan.org` (M8 stays `partially_completed`
until it lands).
