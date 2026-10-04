# Managed-executor terminate trusts a missing substrate id and stamps unconfirmed hosts terminated

|             |                                                                                                                  |
| ----------- | ---------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                             |
| Recorded    | 2026-10-03                                                                                                       |
| Observed in | platform @ 7925e7a with Batch 10 applied (agent-harbor @ c9ce42dfa)                                              |
| Area        | platform managed-executor orchestrator (`executor_orchestrator.rs`) and its API handler (`executor_handlers.rs`) |

## Observed

Batch 10 made organization deletion fail closed on a host lease the
organization cannot see and on a host the substrate has not confirmed gone.
Two older shortcuts in the same terminate flow remain, outside tenant
isolation:

1. `Orchestrator::terminate_lease` treats a lease with no recorded substrate
   identity (`vm_id` NULL) as confirmed gone and marks it `terminated`. The
   lease intent commits before the substrate create (I1), and the substrate id
   is recorded only after the create returns. A process that dies between the
   two leaves a `creating` lease with no `vm_id` while a tagged VM may exist
   (I2). Only a tag-matching reconciler can tell, and no reconciler runs against
   the hosted database: the durable-HA reconciler runs in the local daemon.
2. `DELETE /api/v1/orgs/:orgId/executors/:executorId` stamps the
   `managed_executors` row `terminated` (and `terminated_at`, which stops
   accrual) even when the substrate has not confirmed the host gone
   (`HostTermination::AwaitingConfirmation`; the handler now only logs it). The
   host lease stays live with `desired=terminated`. Organization deletion
   re-drives such a lease, but an organization that is not being deleted has
   nothing that re-drives it.

## Expected

- A `creating` lease without a substrate identity is unconfirmed until the
  substrate is listed by the lease's tag (Durable-Execution-State-and-HA §3,
  "lease in `creating` past a TTL, no matching resource"), not trivially gone.
- An unconfirmed terminate leaves the executor in a non-terminal state (for
  example `terminating`), and something re-drives it: a hosted lease reaper
  with its own worker principal (Hosted-Tenant-Isolation M7) or the
  organization's next request.

## Evidence

Inferred from the code, not measured against a real substrate:

- `Orchestrator::terminate_lease`
  (`platform/crates/ah-platform-api/src/executor_orchestrator.rs`) maps a
  lease whose `vm_id` is `None` to `confirmed = true` and then calls
  `mark_terminated(lease_id, true)`.
- `Orchestrator::provision_host` commits `LeaseStore::intend` before
  `ProvisioningBackend::create` and calls `record_substrate_id` only after the
  create returns.
- `terminate_executor` (`platform/crates/ah-platform-api/src/executor_handlers.rs`)
  logs `HostTermination::AwaitingConfirmation` and then calls
  `set_status(.., "terminated", true)` unconditionally.
- `test_terminate_without_confirm_gone_leaves_lease_for_reaper`
  (`platform/crates/ah-platform-api/tests/m10_executor_pg.rs`) shows the lease
  left live with `desired=terminated`. Outside organization deletion nothing
  re-drives it: besides the one-shot API terminate,
  `org_deletion::terminate_executors` is the only caller of
  `Orchestrator::terminate_host` / `Orchestrator::terminate_lease`.

## Related

`milestones/Hosted-Tenant-Isolation.milestones.org` M3 (Batch 10) and M7;
`platform/specs/Platform-Commercial.md` "Organization deletion is a saga".
