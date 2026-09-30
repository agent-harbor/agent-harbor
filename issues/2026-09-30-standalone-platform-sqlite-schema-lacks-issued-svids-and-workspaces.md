# The standalone platform SQLite schema has no `issued_svids` or `workspaces`

|             |                                                       |
| ----------- | ----------------------------------------------------- |
| Status      | open                                                  |
| Recorded    | 2026-09-30                                            |
| Observed in | platform @ eb97ce7 (agent-harbor @ e3726eb6a)         |
| Area        | platform ah-platform-api standalone SQLite deployment |

## Observed

Two sets of platform team-management handlers read product-owned relations:

- The workspace list and move read `workspaces`.
- Team executor enrollment calls `require_org_executor`, which reads
  `managed_executors` or `issued_svids`.

In the hosted and co-located deployments these relations come from the product
genesis schema. The platform's own standalone SQLite schema
(`platform/crates/ah-platform-api/src/schema/sqlite.sql`) creates neither
`workspaces` nor `issued_svids`; it mentions both only in comments.
A standalone platform on SQLite would therefore fail these endpoints with a
missing-table error rather than a 404 or an empty list.

## Expected

Not specified. Proposed: either the standalone platform schema carries the
relations its handlers read, or those endpoints are unavailable in the
standalone mode, with an explicit capability flag, and do not fail with an
internal error.

## Evidence

1. Run the platform router on a SQLite database created only by
   `ah_platform_api::schema::run_migrations`.
2. `POST /api/v1/orgs/:org_id/teams/:team_id/executors/:executor_id` for any
   executor id, or `GET /api/v1/orgs/:org_id/workspaces`.
3. The handler's query names a relation the schema never created. This is
   derived from the schema and the handler SQL; it has not been executed.

## Related

Found in the Batch 8c review (platform `1d53feb`) and noted again for
`workspaces` in Batch 8. Tracked in
Hosted-Tenant-Isolation.milestones.org M9. No existing record found.
