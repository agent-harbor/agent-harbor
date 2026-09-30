# Executor presence and three inventory functions are keyed by executor id alone

|             |                                                                         |
| ----------- | ----------------------------------------------------------------------- |
| Status      | open                                                                    |
| Recorded    | 2026-09-30                                                              |
| Observed in | agent-harbor @ e3726eb6a                                                |
| Area        | executor gateway presence, executor inventory (RLS Batch 11b follow-up) |

## Observed

An attested executor id is the cloud instance id. It is not namespaced by
organization, and `issued_svids` does not make `vm_id` unique. So two orgs can
each hold a live connection under the same executor id. Batch 11b keyed
command claims and the `executor_features` primary key by
`(executor_id, org_id)`. These paths still use the executor id alone:

- `ExecutorPresenceRegistry.connections`
  (`crates/ah-rest-server/src/executor_presence.rs`) is a
  `HashMap<String, ExecutorConnectionBinding>` keyed by executor id. When two
  orgs' same-id executors connect to **one** gateway, the second binding
  overwrites the first. The first org's executor becomes unreachable through
  that gateway. The dispatch tenant re-check keeps commands from crossing
  orgs, and a mismatch requeues, but delivery to the displaced org stalls
  until its executor reconnects elsewhere. The presence state machine's
  `rows` map is keyed the same way.
- `ExecutorFeaturesStore::apply_health_diff`, `get_feature_set_hash` and
  `list_for_executor` (`crates/ah-local-db/src/executor_features.rs`) filter by
  executor id only. With the org-keyed primary key they would span both orgs'
  rows. `apply_health_diff` and `get_feature_set_hash` have no production
  caller yet (the M8.e health-diff writer is not wired). `list_for_executor` is
  called by the inventory handlers and the cross-agent directory on the
  unsigned pool (see the unsigned-inventory issue); on hosted it sees no rows,
  and once moved into the signed transaction RLS scopes it to the org.
- The reaper's `IssuedSvidStore::revoke_by_vm(vm_id)` takes a vm id alone and
  runs unsigned. On hosted it matches nothing; on SQLite it would revoke every
  org's SVIDs for that vm id.

## Expected

Every runtime structure and query that identifies an executor across a hosted
cell uses `(executor_id, org_id)`, with the org taken from the SVID the
connection presented
([Durable-Execution-State-and-HA.md §4](../specs/Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways),
[Executor-Enrollment.md §6.8](../specs/Executor-Enrollment.md#feature-set-storage)).

## Evidence

1. On one gateway, connect executor `i-123` with an SVID for org A.
2. Then connect executor `i-123` with an SVID for org B.
3. `ExecutorPresenceRegistry::owned_executors` now reports only org B's
   binding. Org A's queued commands for `i-123` are not claimed through this
   gateway.

The reproduction is derived from the registry code; it has not been executed
as a test.

## Suggested direction (optional)

Re-key `connections` and every lookup that takes a bare executor id
(`connection_with_tenant`, `forget_connection`,
`forget_connection_if_matches`, `checkpoint_presence`). The store functions
should take an org, or be removed until they gain a caller.

## Related

Found in the Batch 11b review (product `e3726eb6a`). Tracked as
Hosted-Tenant-Isolation.milestones.org M6. See also the unsigned-inventory
issue (`2026-09-30-hosted-executor-inventory-endpoints-read-unsigned-and-fail-closed.md`).
No existing record found in `issues/` or `milestones/`.
