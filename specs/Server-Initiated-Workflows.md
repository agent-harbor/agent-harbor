# Server-Initiated Workflows

<!-- cspell:words fixpoint -->

> **Status:** ☐ Proposed level-triggered task creation and reconciliation.

## Overview

A server controller maintains a declared condition by creating or resuming ordinary
Agent Harbor tasks. Events prompt reconciliation; durable state determines whether
work is needed. This is **level-triggered**, not one session per event or cron tick.
Reuse [Session Lifecycle](Session-Lifecycle.md),
[Session Supervision](Agent-Session-Supervision.md), and the
[Task-Orchestration SDK](Task-Orchestration-SDK.md).

## Goals [status:proposed]

- Reconcile custom conditions without duplicate campaigns or lost wakeups.
- Preserve task/session identity, authority, and checkpoints across server failure.
- Drive agents-to-dev promotions automatically when the branching practice is enabled.
- Maintain the optional workspace Coordinator independently of promotion workers.

## Planned Changes

### Controller contract

A versioned definition declares `scope`, `condition`, `workflow`,
`completion_predicate`, and resource/budget policy. Conditions return `true`,
`false`, or `unknown` from authoritative observations; observation failure is
`unknown`, not convergence. Definitions are trusted runtime assets, resolved through
ah-lib; repository text supplies data, not executable launch authority.

Persist a binding with:

| Field       | Purpose                                                                                  |
| ----------- | ---------------------------------------------------------------------------------------- |
| Identity    | Tenant, practice/contribution, canonical repository or workspace, controller type.       |
| Authority   | Enabling actor, execution principal, permissions, credentials references, budget policy. |
| Generation  | Effective configuration and asset versions; rejects obsolete owners.                     |
| Observation | Condition inputs, source revisions, timestamp, pending reconciliation.                   |
| Campaign    | Task/session IDs, workflow checkpoint, external branch/PR IDs, completion evidence.      |
| Ownership   | Lease and fencing epoch for one active controller.                                       |
| State       | Idle, running, waiting, blocked, paused; retry deadline and reason.                      |

Reconcile at configuration changes, startup, relevant events, and periodic repair.
The repair timer rechecks conditions; it does not create scheduled occurrences.

1. Resolve current configuration and authority; acquire the binding's fenced lease.
2. Recover unfinished campaigns before creating work, even if the initiating
   condition has since become false. Unknown observations block affected actions.
3. If the condition is true and no unfinished campaign exists, persist launch
   intent and a stable idempotency key before creating a task through the ordinary
   task-creation/placement path. Recover ambiguous creation by key lookup.
4. Drive the same task through the declared fixpoint loop. Reuse normal session
   delivery and supervision; a dormant or crashed process is not completion.
5. Verify durable outputs, checkpoint, and re-evaluate authoritative state.
   Close only completed campaigns. Continue while work remains; otherwise go idle.

At most one unfinished campaign exists per binding, including dormant, waiting,
blocked, and paused tasks. Coalesce notifications; preserve a pending revision
when events arrive during reconciliation. Recheck before sleeping and after each
completion. A lease replacement fences the old executor before takeover, following
session supervision. Never infer exclusive ownership from a worker heartbeat alone.

Failures retain obligations with bounded backoff and visible blockers. CI queues,
missing credentials, permission changes, and exhausted budgets are waiting/blocked
states, not successful convergence. Retry when the relevant condition changes;
avoid repeated LLM launches while awaiting external results. An authorised stop
records a pause/cancellation separately from completion; a still-true condition
cannot silently recreate deliberately stopped work.

Evaluate persisted effective configuration at each dispatch and external write.
Repository configuration cannot enlarge the execution principal's permissions.
Disable/revocation fences new actions and pauses owned work at a safe checkpoint;
retain artifacts for recovery. Resume under current policy after re-enable.

Expose binding state, observed condition, enabling actor, configuration origin,
principal, task/session IDs, next retry, and completion evidence through ordinary
server task observability. Server origin does not bypass required gates or approvals.

### Agents-to-dev promotion

Selecting `agents-branch-workflow` for an enrolled product repository installs a
promotion binding keyed by canonical repository and branch pair, shared across
workspace views. Its condition is:

```text
commits reachable from agents but not dev > 0
OR an unfinished promotion/back-merge/cleanup obligation exists
```

Use remote refs after fetch, not a workstation's stale local branches. Track all
enrolled eligible repositories; pushes/webhooks only wake their controllers.
Startup and periodic reconciliation detect divergence even when notifications are lost.

The campaign uses a Manager/supervisor and the existing agentic fixpoint runtime:

1. Recover the existing unlanded `agents-to-dev-*` branch and its PR. If absent,
   create `agents-to-dev-<YYYY-MM-DD>` from the observed `agents` tip atomically
   and publish it before starting stabilization. Use the UTC creation date and
   a numeric suffix for a landed same-day predecessor whose name remains occupied.
   On a creation race, rediscover and adopt the winner. Multiple unlanded branches
   are an anomaly to report and reconcile, not permission to create another.
2. Record the cut SHA. Keep the cut fixed: new features continue landing on
   `agents` for the next campaign. Promotion changes are stabilization fixes;
   do not repeatedly pull moving feature work into the cut.
3. Iterate local verification, review, and fixes until the promotion gates pass.
   Merge current `dev` into the promotion branch and reverify as needed. Push
   ordinary commits; never rebase or force-push shared history.
4. Open/reuse one PR into `dev` after local gates pass. Wait for required checks
   and approvals; repair failures and reverify the updated branch. Merge only
   through the repository's required merge-commit flow on an up-to-date branch.
   A PR closed without merge does not satisfy the promotion obligation.
5. Confirm the remote merge. Merge `dev` back into current `agents`, preserving
   features landed since the cut. Verify containment, then remove the landed
   promotion branch under the declared cleanup policy.
6. Checkpoint completion and refetch. If `agents` still has commits absent from
   `dev`, start the next cut. Stop at verified zero divergence with no unfinished
   promotion/back-merge/cleanup obligation.

Persist cut SHA, branch, PR, tested heads, and back-merge/cleanup progress. Restart
recovers the same campaign; branch creation, PR creation, merge, and cleanup each
reconcile their external result before retry. Coordinate through remote branch/PR
state as well as the server lease so manually started promotions can be adopted.
With finite incoming work and available gates/resources the loop reaches a fixpoint;
continuous feature arrivals do not starve completion of an existing cut.

No Coordinator is required for promotion. If enabled, it observes the campaign,
can be consulted or forked to seed its Manager, and retains its messaging-only role.

### Persistent Coordinator

The [Coordinator practice](ah-lib/Enabled-Practices.md#coordinator-practice)
maintains one durable session per workspace. Its conditions are enabled presence
and unread feed events: absence creates a session; new events resume that session,
not a fresh task. A caught-up Coordinator becomes dormant rather than completed.
Acknowledge feed progress only with its durable consumption checkpoint; restart
replays unacknowledged events and deduplicates interventions by event/recipient.

## Acceptance Criteria

- Real task/session infrastructure verifies idempotent launch, two-server races,
  stale-owner fencing, crash recovery, missed/duplicate events, and disable/re-enable.
- Real Git remotes verify fixed promotion cuts, adopted branches/PRs, moving
  `dev`, new feature arrivals, merge/back-merge recovery, and final convergence.
- Gate failures and external waits preserve the same campaign without hot loops.
- Coordinator replay preserves session identity, feed cursor, and bounded context;
  enabling/disabling it does not change Auditor or promotion behavior.

## Planned Changes: Generalized Workflow Bindings

☐ Bind conditions and actions to pinned graph/program workflow revisions through
[Trigger Bindings](Trigger-Bindings.md). The shared operation API supplies script
observations, durable waits, and effect receipts. Shipped promotion control may
use a graph; retain this spec's fixed cuts, fenced ownership, and recovery rules.
Per-event and scheduled runs keep their separate identities.

## Related Specifications

- [Enabled Practices](ah-lib/Enabled-Practices.md)
- [Scheduled Tasks](Scheduled-Tasks.md) — time-triggered runs.
- [Manager invocations](Manager-Agent-Invocations.md)
- [Coordinator](Coordinator-Agent.md)
- [Implementation plan](../milestones/2026-10-06-Enabled-Practices.milestones.org)

## Planned Changes: Shared Execution Profile

☐ Controllers and persistent agents reference [Execution Profiles](Execution-Profiles.md)
for sandbox, workspace/repo scope, capabilities, credentials, placement, and budgets.
Retain feed/condition, fencing, context, checkpoints, and verified convergence here.
Profile changes require explicit restart/migration; revocation governs further
privileged operations. Coordinator use retains its messaging-only authority.
