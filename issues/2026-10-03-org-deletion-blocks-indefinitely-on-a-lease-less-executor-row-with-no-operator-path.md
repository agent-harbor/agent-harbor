# Organization deletion blocks indefinitely on a lease-less executor row, with no operator path

|             |                                                                                  |
| ----------- | -------------------------------------------------------------------------------- |
| Status      | open                                                                             |
| Recorded    | 2026-10-03                                                                       |
| Observed in | platform @ 7925e7a with Batch 10 applied (agent-harbor @ c9ce42dfa)              |
| Area        | platform organization-deletion saga (`org_deletion.rs`) and provisioning handler |

## Observed

Since Hosted-Tenant-Isolation Batch 10, organization deletion fails closed.
An executor whose host lease the organization's signed context cannot see
keeps the job at `terminating_executors` and records an operator-action
failure. The sweeper re-drives the job on every pass. That is deliberate:
under forced RLS a missing lease and another organization's lease look the
same (Hosted-Tenant-Isolation design rule 9).

A `managed_executors` row with no host lease at all can still exist, and
nothing ever resolves it:

1. `provision_executor` commits the `provisioning` row in its own transaction
   before `Orchestrator::provision_host` commits the lease intent. A process
   death between the two commits, or an `intend` that fails (a database error
   or a `LeaseError::TenantContext` refusal), leaves the row with no lease.
   Batch 10 closed only the credential-scan case, by moving that check ahead
   of the row insert.
2. The organization cannot clear the row itself.
   `DELETE /api/v1/orgs/:orgId/executors/:executorId` calls
   `terminate_host`, whose first statement (`mark_desired_terminated`) fails
   with `LeaseError::NotFound`, and the handler answers 409.
3. No hosted reconciler repairs the row. The durable-HA reconciler runs in
   the local daemon against its SQLite database.
4. No operator procedure exists. The maintenance context is SELECT-only, and
   `platform/specs/Platform-Support-Runbook.md` forbids connecting as a
   superuser. The Batch 10 test unblocks a hidden lease by re-homing it with a
   schema-owner `UPDATE`; no runbook step describes that, or describes
   resolving a row that has no lease at all.

The job therefore stays at `terminating_executors` indefinitely. The
organization stays `active`, and billing is not closed.

## Expected

Not specified. Proposed:

- Close the window: insert the executor row and the lease intent in one
  transaction, or record the lease intent first.
- Give operators an audited path to resolve a blocked deletion job. For
  example, confirm with the substrate (by the lease's `ah-owner` / lease-id
  tags, Durable-Execution-State-and-HA §3) that nothing exists for the
  executor, then record that confirmation for the job. Document it in
  `Platform-Support-Runbook.md`.

## Evidence

Inferred from the code. No crash was injected.

- `provision_executor` (`platform/crates/ah-platform-api/src/executor_handlers.rs`):
  `tx.commit()` of the `INSERT INTO managed_executors` runs before
  `state.executor_orchestrator.provision_host(..)`.
- `org_deletion::terminate_executors`
  (`platform/crates/ah-platform-api/src/org_deletion.rs`) maps
  `OrchestratorError::Lease(LeaseError::NotFound(_))` to the failure "no host
  lease of this organization is visible" and returns `false`, so `run`
  returns `SagaProgress::Blocked(TerminatingExecutors)` on every pass.
- `test_org_deletion_fails_closed_on_hidden_or_live_lease_pg`
  (`platform/crates/ah-platform-api/tests/m13_org_settings_pg.rs`) shows the
  blocked job, and shows it completing only after a schema-owner `UPDATE`
  re-homes the lease.

## Related

`milestones/Hosted-Tenant-Isolation.milestones.org` M3 (Batch 10) and M7.
`platform/specs/Platform-Commercial.md`, "Organization deletion is a saga".
[Managed-executor terminate trusts a missing substrate id](2026-10-03-managed-executor-terminate-trusts-a-missing-substrate-id-and-stamps-unconfirmed-hosts-terminated.md).
