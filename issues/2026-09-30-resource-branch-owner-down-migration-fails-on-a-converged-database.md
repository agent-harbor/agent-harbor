# The `20260926000001_resource_branch_owner` PostgreSQL down migration fails on a converged database

|             |                                                           |
| ----------- | --------------------------------------------------------- |
| Status      | open                                                      |
| Recorded    | 2026-09-30                                                |
| Observed in | agent-harbor @ e3726eb6a                                  |
| Area        | ah-local-db PostgreSQL migrations, ah-migrate convergence |

## Observed

On a database converged by `ah-migrate run --phase full-current`, applying
`crates/ah-local-db/migrations/postgres/20260926000001_resource_branch_owner.down.sql`
as the migration login fails:

```text
ERROR:  cannot drop column owner_org_id of table resource_branches because other objects depend on it
DETAIL:  policy ah_tenant_isolation on table resource_branches depends on column owner_org_id of table resource_branches
HINT:  Use DROP ... CASCADE to drop the dependent objects too.
```

Convergence creates the `ah_tenant_isolation` policy on `owner_org_id`, and the
down migration drops the column without dropping the policy first. The other
three post-genesis PostgreSQL down migrations (`20260926000002`,
`20260928000001`, `20260929000001`) each succeed on a converged database.

## Expected

Not specified. Proposed: a down migration either succeeds on the catalog that
production actually runs, converged, or refuses with a clear message that names
the convergence step to undo first.

## Evidence

1. `scripts/with-ephemeral-postgres.sh`; create the production-shaped
   CREATEROLE, non-superuser migration login and bootstrap a database.
2. `ah-migrate run --phase full-current`.
3. `psql -1 -v ON_ERROR_STOP=1 -f 20260926000001_resource_branch_owner.down.sql`
   as the migration login. It exits 3 with the error above. Reproduced
   2026-09-30 against the four down migrations, one freshly converged database
   each.

## Suggested direction (optional)

Migrations are append-only
([docs/Database-Migrations.md](../docs/Database-Migrations.md)), so the
committed down file may only gain a comment: rule 1 and the
`migrations-append-only` hook forbid adding a `DROP POLICY`. The operational
fix is a documented pre-step (drop `ah_tenant_isolation` on
`resource_branches`) or an ah-migrate down hook.

## Related

Known since Batch 12b (product `331b8897f`). Tracked in
Hosted-Tenant-Isolation.milestones.org M9. No existing record found.
