# Chat org installs have no hosted PostgreSQL store, so hosted placement-info fails

|             |                                                                                  |
| ----------- | -------------------------------------------------------------------------------- |
| Status      | open                                                                             |
| Recorded    | 2026-09-30                                                                       |
| Observed in | agent-harbor @ 4996fce11                                                         |
| Area        | `ah-bot-manager` `ChatOrgInstallStore`; `GET /chat-installs/{id}/placement-info` |

## Observed

On the served hosted server (restricted request login, converged catalog),
`GET /api/v1/chat-installs/1/placement-info` for an authenticated org member
answers:

```
500 {"error":"placement_evaluation_failed","detail":"manifest load failed: chat_org_installs.get_by_id(1): error returned from database: syntax error at end of input"}
```

`ChatOrgInstallStore` binds its statements with `?` placeholders and runs them
without the dialect rewrite (`ah_local_db::dialect::portable`), which
PostgreSQL rejects. The relation itself exists only in the SQLite genesis
migration (`crates/ah-local-db/migrations/20260921000001_genesis.up.sql`); no
PostgreSQL migration and no platform schema creates `chat_org_installs`. So on
hosted every caller of the store fails, and placement-info fails before it
reads any executor inventory.

## Expected

Not specified. Proposed: either chat org installs get a hosted store (a
PostgreSQL relation keyed and forced on `org_id`, registered in
[Hosted-Tenant-Isolation.md](../specs/Hosted-Tenant-Isolation.md), with
portable statements run in the org's signed transaction), or the hosted server
does not mount the chat-install routes and says so in the spec that owns them.

## Evidence

A temporary repro test against `hosted_boot_pg`'s served hosted server at
4996fce11 (the Batch 11c reproduction). After Batch 11c the executor inventory
half of placement-info reads in the caller's signed org transaction
(`InstallPlacementService::evaluate_resolved_on`, covered by
`hosted_inventory_readers_stay_within_one_org_under_a_shared_executor_id`);
the install lookup that precedes it is unchanged and still fails as above.

## Related

Found in Hosted-Tenant-Isolation Batch 11c (milestone M6). Searched `issues/`
(open and deleted) and `milestones/` for `chat_org_installs` and
`placement-info`; the channel milestones assume a SQLite store and name no
hosted one.
