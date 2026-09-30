# The executor-gateway ownership lease is keyed by executor id alone

|             |                                                                          |
| ----------- | ------------------------------------------------------------------------ |
| Status      | open (needs an owner decision)                                           |
| Recorded    | 2026-09-30                                                               |
| Observed in | agent-harbor @ 4996fce11                                                 |
| Area        | executor gateway ownership (`executor_gateways`, `ExecutorGatewayStore`) |

## Observed

An attested executor id is the cloud instance id. It is not unique across
organizations, and `issued_svids` does not make `vm_id` unique. Batch 11c keyed
the gateway's presence rows and live connections by `(executor_id, org_id)`,
so two organizations' executors under one id are independent inside a
gateway. The connection-ownership lease is not. `executor_gateways` has one row
per `(cell_id, executor_id)`, and `ExecutorGatewayStore::claim` re-takes a row
its own node already owns at a higher epoch.

So when org B's executor connects under an id that org A's executor holds:

- on the **same** gateway, org B's claim succeeds and bumps the epoch. Org A's
  next renewal (`GATEWAY_LEASE_RENEW_INTERVAL`, 5 s) is fenced out, and
  `handle_executor_connection` closes org A's connection ("lost
  executor-gateway lease; closing connection"). Org A's executor reconnects and
  does the same to org B's;
- on **another** gateway, org B's claim is refused ("executor connection is
  owned by another gateway") until org A's lease lapses.

Measured against the store at 4996fce11 (SQLite, one gateway node):

```
REPRO gateway lease: A claimed=true epoch=1; B claimed=true epoch=2; A's renewal at its epoch succeeds=false
```

## Expected

Not specified. Proposed: two organizations' executors under one attested id
can both hold a gateway connection, as they can both hold presence, inventory
and command claims
([Durable-Execution-State-and-HA.md §4](../specs/Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways),
"Connection ownership is still keyed by `executor_id` alone";
[Hosted-Tenant-Isolation.md](../specs/Hosted-Tenant-Isolation.md#open-decisions)).
The HA spec's DDL keys the row by `(cell_id, executor_id)`, and the owner
decided on 2026-09-24 that `executor_gateways` stays pure control plane with no
organization column, so this needs a decision rather than a fix.

## Evidence

The measurement above is a temporary store-level test (`ExecutorGatewayStore`
`claim` twice from one node, then `renew` at the first epoch). The consequence
for a live connection is read from `handle_executor_connection`'s renewal arm,
not executed.

## Suggested direction (optional)

Two options, each with a cost:

- Key the lease by `(cell_id, executor_id, svid tenant)`: add the tenant of the
  SVID the connection presented to the row and the primary key (append-only
  migrations on both backends). Each organization's executor then has its own
  lease and epoch. The relation gains an organization column, which reverses
  the 2026-09-24 decision and makes it a tenant-column relation for the catalog
  guardrail (a control-plane class with a gateway-only policy).
- Keep the row per executor id and refuse the second organization's `Hello`
  with a structured conflict (no epoch bump on a same-node claim whose SVID
  tenant differs from the holder's `svid_serial` tenant). No schema change,
  but only one organization can use an instance id at a time, and the first
  to connect wins.

## Related

Batch 11c (Hosted-Tenant-Isolation milestone M6) closed the other
executor-id-only paths. The fleet registry of the access point
(`ExecutorRegistry`, used by the HTTP CONNECT relay) and
`StaticExecutorRouter::forget_routes_for_executor` are also keyed by the
executor id; they only matter once two organizations' same-id executors can be
connected to one gateway at once, which this lease prevents today (apart from
the up-to-5 s window before the fenced renewal closes the first connection).
The reconciler's lease liveness (`PresenceLiveness::is_live`) deliberately
counts an instance live while any organization's presence row under its
executor id is live, so it never under-reports; the lease carries `org_id`, so
once the lease is per organization it can read only the lease's own
organization's row (the REST heartbeat endpoint lets any org member create a
row of its own org under any executor id). Searched
`issues/` (open and deleted) and `milestones/` for `executor_gateways` and
"ownership lease"; no existing record.
