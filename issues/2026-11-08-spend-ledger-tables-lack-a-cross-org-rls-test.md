# The spend ledger tables have no cross-org RLS test

|             |                                                                     |
| ----------- | ------------------------------------------------------------------- |
| Status      | open                                                                |
| Recorded    | 2026-11-08                                                          |
| Observed in | agent-harbor `spend-otel` working tree (Spend-Circuit-Breakers M2)  |
| Area        | ah-local-db spend ledger; ah-migrate tenant floor; hosted RLS tests |

## Observed

Migration `20261107000500_spend_ledger` (PostgreSQL half) creates
`spend_ledger_entries`, `spend_window_rollups` and `spend_budget_overrides`,
all keyed by `org_id`. `ah-migrate` puts them under the forced tenant floor
(`UNSERVED_TENANT_TABLES`, `crates/ah-migrate/src/lib.rs`), and the real-hosted
boot check validates each listed table
(`REAL_HOSTED_UNSERVED_TENANT_TABLES`, `crates/ah-rest-server/src/dependencies.rs`).

No test asserts cross-org denial on these tables: a session scoped to org A
reading or writing org B's rows is not exercised. The named ledger test
(`test_spend_ledger_migrations_and_atomic_window_rollups`) runs on PostgreSQL but
as a single org with the table owner's pool, and does not check RLS.

## Expected

`specs/Hosted-Tenant-Isolation.md` requires forced org isolation on every tenant
relation. The spend ledger spec (`specs/Spend-Circuit-Breakers.md`, "Database
Tables", "Hosted posture") says the tables have no serving authority yet. So the
boot posture check is the only required guard until a hosted path serves them.

Not specified for the spend tables in particular: whether a cross-org RLS
test is required before the first hosted path is designed. Proposed: add one
with that path.

## Impact

None on M2: no hosted path reads or writes these tables. Blocks nothing until a
milestone serves them on the hosted plane.
