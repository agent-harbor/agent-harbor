# Hosted executor inventory endpoints read the unsigned request pool and answer nothing

|             |                                                                           |
| ----------- | ------------------------------------------------------------------------- |
| Status      | open                                                                      |
| Recorded    | 2026-09-30                                                                |
| Observed in | agent-harbor @ e3726eb6a                                                  |
| Area        | REST executor inventory, hosted tenant isolation (RLS Batch 8d follow-up) |

## Observed

In hosted mode, `executor_features` is forced-RLS on the org of each
executor's SVID. So are `issued_svids` and the gateway presence resolver.
Placement, the placement dry run, BYO executor selection and
`GET /api/v1/executors/summary` read them inside the requesting org's signed
transaction (`Database::begin_tenant_tx`), and they work.

These inventory endpoints still build their store on the bare request pool
(`ExecutorFeaturesStore::new(state.db.pool())` in
`crates/ah-rest-server/src/handlers/executor_features.rs`) with no signed org
context:

- `GET /api/v1/executors?features=` (`list_executors_by_features`)
- `GET /api/v1/executors/{id}` (`get_executor_detail`)
- `GET /api/v1/executors/{id}/features` (`get_executor_features`)
- `GET /api/v1/executor-features/by-name/{name}` (`list_executors_by_feature_name`)
- `POST /api/v1/executors/{id}/features/reannounce` (`trigger_features_reannounce`)

The chat-install placement info and the cross-agent directory have the same
shape.

Under forced RLS an unsigned read sees no row. On hosted, these endpoints
answer an empty list or 404 for the caller's own executors. The failure is
closed: the Batch 8d review verified that no other org's rows are returned.

## Expected

[Executor-Enrollment.md §6.8](../specs/Executor-Enrollment.md#rest-endpoints)
requires every hosted inventory read to run in the requesting org's signed
transaction. An endpoint returns the caller's org's executors and never
another org's executor with the same id.

## Evidence

1. Converge a hosted database (`ah-migrate run --phase full-current`). Boot the
   real-hosted server with the request login.
2. Enroll a BYO executor for org A, and let its gateway announce features.
3. As an org A member, call `GET /api/v1/executors?features=<name>` and
   `GET /api/v1/executors/<id>/features`. Both are empty or 404. The same org's
   `POST …/placement-dryrun` finds the executor.

## Suggested direction (optional)

Batch 8d ported placement only. Each handler needs the same
`begin_tenant_tx(tenant_ctx.org_id())` plus the `_on` store variants that
placement uses (`find_candidates_on`, `list_for_executor_on`).

## Related

Tracked as Hosted-Tenant-Isolation.milestones.org M6. Searched `issues/` and
`milestones/` for these handler names and for "unsigned inventory"; no existing
record.
