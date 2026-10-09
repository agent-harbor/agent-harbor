# Server-Initiated Workflows

<!-- cspell:words fixpoint -->

> **Status:** ☐ Proposed `agents` → `dev` promotion workflow and persistent-agent
> lifecycle. A generic level-triggered controller framework is deferred.

## Overview

The server starts agent work on its own in two ways, both owned by an
[enabled practice](Enabled-Practices.md) delivered as an Extension:

- a **practice-owned schedule** periodically runs an idempotent workflow — the
  [agents-to-dev promotion](#agents-to-dev-promotion) is the first;
- a **persistent agent** is a durable session the server keeps alive and wakes
  when it has unread events — the [Coordinator](Coordinator-Agent.md) is the
  first.

Both are materialized and retired by owned-resource reconciliation
([Enabled Practices → Practice-owned server resources](Enabled-Practices.md#practice-owned-server-resources)).
They reuse ordinary task creation, [Session Lifecycle](Session-Lifecycle.md),
[Session Supervision](Agent-Session-Supervision.md), and the
[Task-Orchestration SDK](Task-Orchestration-SDK.md).

Periodic re-evaluation by a schedule plus an idempotent workflow gives the
level-triggered property this needs — a lost or duplicated notification cannot
lose or duplicate work — without a separate controller framework. Such a
framework is deferred (see [below](#deferred-generic-level-triggered-controllers)).

## Goals [status:proposed]

- Drive `agents` → `dev` promotions to completion automatically when the agents
  branch workflow practice is enabled, without duplicate campaigns.
- Keep persistent agents alive with exactly one session per instantiation scope,
  waking them on events and never losing an unprocessed event.
- Preserve identity, authority and checkpoints across server restart, retirement
  and re-enablement.

## Rules for Server-Initiated Work

These apply to every scheduled workflow run and persistent-agent turn started by
the server.

- **Authority.** Work runs as the execution principal configured for the owning
  Extension, within that principal's permissions and budgets. Enabling the
  practice authorizes its declared automation; it does not bypass repository
  approvals, required checks, or security gates. Repository configuration cannot
  enlarge the principal's permissions. Effective configuration is re-read at each
  dispatch and before each external write.
- **Recover before create.** A run first discovers and adopts unfinished work
  from durable state and from external state (remote branches, open pull
  requests) before creating anything new.
- **Idempotent effects.** Each external write — branch creation, pull-request
  creation, merge, cleanup — is preceded by a persisted intent and an idempotency
  key, and an ambiguous outcome is resolved by looking the result up before
  retrying.
- **Unknown is not done.** An observation that fails (fetch error, forge outage)
  is `unknown` and blocks the affected action; it is never treated as
  convergence.
- **Waiting is not failing.** CI queues, missing credentials, permission changes
  and exhausted budgets put the run in a visible waiting or blocked state with a
  reason and next-retry time. The next scheduled fire re-evaluates; no LLM session
  is relaunched while an external result is pending.
- **Deliberate stops stick.** An authorised stop is recorded separately from
  completion; a still-true condition does not silently restart deliberately
  stopped work.
- **Observability.** The owning practice, configuration origin, principal,
  task/session IDs, current state, blocker and completion evidence are visible
  through ordinary task observability.

## Agents-to-dev Promotion

The `agents-branch-workflow` practice, for a repository whose
`repository-class` is `product`, owns a schedule that runs this workflow every
`promotion-check-interval` with the `Forbid` concurrency policy. The workflow
returns immediately unless:

```text
commits reachable from origin/agents but not origin/dev > 0
OR an unfinished promotion, back-merge or cleanup exists
```

It uses remote refs after a fetch, never a workstation's local branches, and
follows the Metacraft
[promotion procedure](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/how-to-promote-agents-to-dev.md):

1. Adopt the existing unlanded `agents-to-dev-*` branch and its pull request. If
   none exists, create `agents-to-dev-<YYYY-MM-DD>` (UTC creation date) from the
   observed `agents` tip and publish it before any stabilization. On a creation
   race, rediscover and adopt the winner. More than one unlanded promotion branch
   is an anomaly to report, not permission to create another.
2. Record the cut SHA and keep it fixed. Features that land on `agents` meanwhile
   belong to the next promotion; promotion commits are stabilization fixes only.
3. Iterate local verification, review and fixes until the promotion gates pass,
   using the existing agentic implementation loop under a Manager. Merge current
   `dev` into the promotion branch and reverify as needed. Push ordinary commits;
   never rebase or force-push.
4. Open or reuse one pull request into `dev`. Wait for required checks and
   approvals; repair failures and reverify. Merge only with a merge commit on an
   up-to-date branch. A pull request closed without merging does not discharge the
   promotion.
5. Confirm the merge on the remote, merge `dev` back into the current `agents`
   (preserving features landed since the cut), verify containment, and delete the
   landed promotion branch.
6. Re-evaluate. If `agents` still has commits `dev` lacks, the next fire starts
   the next cut. With finite incoming work and available gates the sequence
   reaches zero divergence; continuous feature arrival does not starve the current
   cut, because the cut is fixed.

The workflow persists the cut SHA, branch, pull request, tested heads and
back-merge and cleanup progress, so a restart resumes the same promotion. Because
it coordinates through remote branch and pull-request state, a promotion started
by hand is adopted rather than duplicated.

**Prerequisite:** a forge client able to create pull requests, read required
check and approval status, and merge with a merge commit. The current Rust GitHub
client reads issues and pull requests and posts comments only.

## Persistent Agents

A `[[persistent_agents]]` part is maintained by the server as exactly one durable
session per instantiation scope: created idempotently, owned by one server under the
session-supervision lease, woken with unread feed events, checkpointed, suspended on
retirement and resumed on re-enablement, and answering questions in short-lived
forks. The type, its lifecycle and its instances are specified in
[Persistent Agents](Persistent-Agents.md); the rules for server-initiated work above
apply to every turn and fork it runs.

**Prerequisite:** a workspace-wide event feed with durable per-subscriber
consumption checkpoints, for accumulating agents. Events are currently exposed per
session and per task only.

## Acceptance Criteria

- Real Git remotes verify fixed promotion cuts, adoption of existing branches and
  pull requests, moving `dev`, features arriving mid-promotion, merge and
  back-merge recovery after interruption at each external write, and final zero
  divergence.
- Duplicate, missed and concurrent schedule fires never create a second
  promotion; gate failures and external waits keep the same promotion without
  relaunching sessions.
- Persistent-agent acceptance criteria are those of
  [Persistent Agents](Persistent-Agents.md#acceptance-criteria).

## Deferred: Generic Level-Triggered Controllers

☐ A general controller — declared condition, durable binding, fenced lease,
generation, launch intent — would let any Extension maintain an arbitrary
condition reactively instead of periodically. It is deferred until a use case
needs lower latency than a schedule provides. [Trigger Bindings](Trigger-Bindings.md)
and [Graph Workflows](Graph-Workflows.md) are the expected home for it: bind
conditions and actions to pinned graph or program workflow revisions, with the
shared operation API supplying observations, durable waits and effect receipts.
The promotion and persistent-agent rules above remain authoritative if that
happens; per-event and scheduled runs keep separate identities.

## Planned Changes: Shared Execution Profile

☐ Scheduled workflow runs and persistent agents reference
[Execution Profiles](Execution-Profiles.md) for sandbox, workspace and repository
scope, capabilities, credentials, placement and budgets. Feed subscription,
fencing, context, checkpoints and verified convergence stay here. Profile changes
require an explicit restart or migration; revocation governs further privileged
operations. The Coordinator keeps its messaging-only authority.

## Related Specifications

- [Enabled Practices](Enabled-Practices.md)
- [Extensions](Extensions.md)
- [Scheduled Tasks](Scheduled-Tasks.md)
- [Manager invocations](Manager-Agent-Invocations.md)
- [Persistent Agents](Persistent-Agents.md)
- [Coordinator](Coordinator-Agent.md)
- [Implementation plan](../milestones/2026-10-06-Enabled-Practices.milestones.org)
