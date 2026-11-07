# Approved connector proposals are not recorded in the durable operation effect log

|             |                                                                                                                         |
| ----------- | ----------------------------------------------------------------------------------------------------------------------- |
| Status      | open: needs a human decision                                                                                            |
| Recorded    | 2026-11-06                                                                                                              |
| Observed in | agent-harbor @ templates-saas working tree (Department-SaaS-Connectors M3, uncommitted at filing)                       |
| Area        | `crates/ah-rest-server/src/handlers/proposals.rs`, `crates/ah-extensions/src/proposal/ledger.rs`, `crates/ah-local-db/` |

## Observed

The M3 milestone text (`milestones/2026-10-22-Department-SaaS-Connectors.milestones.org`,
"Implementation Details") says the write-gated proposal queue integrates with
"the durable operation effect log (`crates/ah-local-db/`)". An approved proposal
is performed through the GW2 integration-effect executor
(`operation_effects::send` and `lookup`, with the operator's
`[operations.integration-actions]` registry), but nothing is written to
`task_operations`. The durable record of a proposal and its execution receipt is
one JSON file per proposal in the proposal ledger directory beside the daemon
database, plus the receipt appended to the Markdown artifact.

## Expected

`specs/Department-SaaS-Connectors.md` §"Approval Proposals" > "Scope" (as
amended by the M3 work) states the ledger is the record and that the
`task_operations` row is not written. `specs/Graph-Workflows.md` GW2 owns the
operation log. Which store should be authoritative is not specified. Proposed:
decide it.

## Evidence

`rg task_operations crates/ah-rest-server/src/handlers/proposals.rs` finds
nothing. A direct launch (`ah claude --with stripe-finance`) has no task, so no
`integration` task operation can own the effect there.

## Suggested direction

Options with their costs: (a) keep the ledger file (single-operator only, no
migration, not queryable with SQL, not covered by hosted RLS); (b) add a
`connector_proposals` table (a migration for both SQL dialects and a hosted
row-level-security decision, which also brings backups and querying); (c) bind
each proposal to a task-bound `integration` operation, which does not fit a
direct launch without a task. Whichever is chosen, the ledger's locked
claim-then-record state machine must be preserved.

## Related

Department-SaaS-Connectors M3 scope judgments; `specs/Graph-Workflows.md` GW2.
