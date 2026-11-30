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
  when it has unread events — the [fleet manager](Manager-Agent.md#the-fleet-manager)
  is the first (it supersedes the [Coordinator](Coordinator-Agent.md), which was
  specified here as the first and is not built).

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

  Until [Execution Profiles](Execution-Profiles.md) replace it (see
  [below](#planned-changes-shared-execution-profile)), an Extension's execution
  principal is a non-human principal of the tenant, `extension:<name>`, created
  on first use and refused while the Extension is uninstalled or in the disabled
  state. It holds no organization membership role, so it never has
  organization-level authority; it may launch tasks only in the workspace and
  repository of the owned resource's instantiation scope, acting in the team that
  owns that workspace; its launches run with
  the Extension's effective capability envelope
  ([Extensions → Capability-bearing parts and grants](Extensions.md#capability-bearing-parts-and-grants))
  and the default task profile and budget. The dispatcher never borrows a
  human's identity or the host credential it uses for its own REST calls. Every
  task it creates records the principal, the owner key and the configuration
  origin of the enablement.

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
`promotion-check-interval` with the `Forbid` concurrency policy. A fire is a
short reconciliation pass, not the promotion: it ends as soon as it has
created, adopted or woken the promotion, so `Forbid` only keeps two passes from
overlapping and never skips a fire that would find a waiting promotion ready.
The pass returns immediately unless:

```text
commits reachable from origin/agents but not origin/dev > 0
OR an unfinished promotion, back-merge or cleanup exists
```

The promotion is a durable task of its own with its own wait state (required
checks, approvals, a stabilization gate). The forge's check and review events
wake it, and so does every pass, so a lost event delays it by at most one
interval. A duplicate or missed fire is harmless.

It uses remote refs after a fetch, never a workstation's local branches, and
follows the Metacraft
[promotion procedure](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/how-to-promote-agents-to-dev.md):

1. Adopt the existing unlanded `agents-to-dev-*` branch and its pull request. A
   branch is unlanded while its tip is not an ancestor of `dev` or it has an open
   pull request into `dev`. More than one unlanded promotion branch is an anomaly:
   contribute to the newest by name order and report the others by name, tip and
   pull request; never create another, and never delete, merge or rename them.
   If none exists, first finish a predecessor: when `agents` does not contain
   `dev`, complete step 5 for the landed predecessor before anything else. Then
   claim the promotion: insert the one unfinished-promotion record allowed per
   (organization, repository, source ref `agents`, destination ref `dev`),
   under a uniqueness constraint, holding the observed `agents` tip as the cut
   and the chosen branch name. A contender that loses the claim adopts the
   winner's record instead. Only the claim's holder creates
   `agents-to-dev-<YYYY-MM-DD>` (UTC date of the claim) at the recorded cut and
   publishes it at once, before any stabilization, with the forge's
   create-only-if-absent ref operation; if the name is held by a landed branch
   from earlier the same day that was never deleted, it uses the suffix `-2`,
   then `-3`, and so on, and records the name it got. A promotion branch found
   on the forge with no claim (one started by hand) is adopted into a new claim
   before any other step.
2. Record the cut SHA and keep it fixed. Features that land on `agents` meanwhile
   belong to the next promotion; promotion commits are stabilization fixes only.
3. Iterate local verification, review and fixes until the promotion gates pass,
   using a stabilization playbook launched through the agentic loop's supervisor
   path under a Manager (a promotion has no milestone file, so the milestone
   campaign driver is not reused as is). Merge current `dev` into the promotion
   branch and reverify as needed. Merge `agents` in only when the stabilization
   cannot do without a specific fix, naming that fix in the merge message, because
   doing so restarts the stabilization. Never reach green by weakening a test.
   Push ordinary commits; never rebase or force-push.
4. Open or reuse one pull request into `dev`, opened only once the local gates
   pass on every reachable platform; no draft pull request is opened as a
   placeholder, since the published branch is what concurrent runs find. Its body
   names the cut SHA and the platforms verified and not verified. Wait for
   required checks and approvals; repair failures and reverify. Merge only with a
   merge commit on an up-to-date branch, naming the head SHA that was verified
   as the merge's expected head. A pull request closed without merging
   does not discharge the promotion: it is reported, and neither reopened nor
   deleted without direction.
5. Confirm the merge on the remote, merge `dev` back into the current `agents`
   (preserving features landed since the cut), verify containment, and delete the
   landed promotion branch only if its tip is still the merged head; then close
   the claim. A ref whose tip differs from the recorded head is reported, never
   merged or deleted.
6. Re-evaluate. If `agents` still has commits `dev` lacks, the next fire starts
   the next cut. With finite incoming work and available gates the sequence
   reaches zero divergence; continuous feature arrival does not starve the current
   cut, because the cut is fixed.

The claim persists the cut SHA, branch, pull request, tested heads and
back-merge and cleanup progress, so a restart resumes the same promotion. Each
promotion is one durable task, found through its claim, that every later pass
adopts. Each external write is a
[durable operation](Graph-Workflows.md#shared-operation-api) of that task, keyed
by its effect within one run scope fixed for the promotion, so intent and
idempotency key are recorded before the write; the operation store executes only
session operations today, so the forge-write effect is a new operation kind.
Because
it coordinates through remote branch and pull-request state, a promotion started
by hand is adopted rather than duplicated.

**Prerequisite:** a forge write client able to create a branch only if it is
absent, list branches by prefix, create and look up pull requests by head branch
in any state, read required check and approval status, merge with a merge commit
and delete branches, with every write resolvable by lookup after an ambiguous
outcome. The current Rust GitHub client reads issues and pull requests and posts
comments only; it makes no ref, pull-request or merge writes.

Forge writes live in a Rust forge write client beside that client in
`ah-bot-manager`, behind a forge-neutral trait with a GitHub implementation and a
fake for tests. The promotion workflow, landing-branch publication and other
server-side writers run in the Rust server, persist intent in the server
database, and share the GitHub adapter's installation tokens, rate limiter and
pause state. The plugin-hosted
[`forge.provider@1`](Forge-CI-Provider-Contracts.md#forgeprovider1) contract is
not extended: it is an experimental read-and-event view for aggregator plugins,
whose only write is an optional review-request acknowledgement, and
server-initiated writes must not depend on plugin hosting.

## Persistent Agents

A `[[persistent_agents]]` part is maintained by the server as exactly one durable
session per instantiation scope: created idempotently, owned by one server under the
session-supervision lease, woken with unread feed events, checkpointed, suspended on
retirement and resumed on re-enablement, and answering questions in short-lived
forks. The type, its lifecycle and its instances are specified in
[Persistent Agents](Persistent-Agents.md); the rules for server-initiated work above
apply to every turn and fork it runs.

**Prerequisite:** a workspace-wide event feed with durable per-subscriber
consumption checkpoints, for accumulating agents. The producer and log are
specified in [Workspace Feed → What the feed carries](Workspace-Feed.md#what-the-feed-carries).
EP17 delivered the log, the checkpoints, the session producer and the commit
producer, and the server runs the commit sweep from its start over the branches
each enrolled workspace's membership tracks
([Workspace Repositories → Tracked branches](Workspace-Repositories.md#project-materializer-protocol)).

**Prerequisite:** a per-agent compaction trigger that carries instructions
([Persistent Agents → Bounding an Accumulating Agent](Persistent-Agents.md#bounding-an-accumulating-agent-compaction)),
which no agent driver has today.

## Acceptance Criteria

- Real Git remotes verify fixed promotion cuts, adoption of existing branches and
  pull requests, moving `dev`, features arriving mid-promotion, merge and
  back-merge recovery after interruption at each external write, and final zero
  divergence.
- Duplicate, missed and concurrent schedule fires never create a second
  promotion; gate failures and external waits keep the same promotion without
  relaunching sessions.
- Several unlanded promotion branches, a same-day landed branch holding the name,
  a predecessor whose back-merge did not finish, and a pull request closed
  without merging are each handled as step 1 and step 4 state: contribute to the
  newest, suffix the name, finish the back-merge first, and report without
  reopening.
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
- [Fleet manager](Manager-Agent.md#the-fleet-manager) (supersedes the [Coordinator](Coordinator-Agent.md))
- [Implementation plan](../milestones/2026-10-06-Enabled-Practices.milestones.org)
