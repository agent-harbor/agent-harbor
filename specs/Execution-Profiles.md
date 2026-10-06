# Shared Execution Profiles

> **Status:** ☐ Proposed shared task-launch configuration and caller migration.

## Overview

An execution profile describes how a workflow or agent runs. Webhooks, schedules,
persistent agents, and incoming conversations reference the same profile schema.
Their source, cadence, condition, attention policy, and input mapping remain
separate. Profiles reuse ordinary task creation, sandbox profiles, placement,
workspace preparation, credential mediation, and policy enforcement.

## Goals [status:proposed]

- Configure sandbox, repositories, capabilities, credentials, and budgets once.
- Use one resolver and editor across manual and automated task launches.
- Preserve trigger-specific lifecycle and conversation identity semantics.
- Record the effective execution contract and enforce current authorization.

## Planned Changes

### Configuration and revisions

Add `[execution-profiles.<name>]` to the existing configuration schema. Bindings
select `execution-profile` and may declare schema-validated execution overrides.
A profile requests resources; it is not an authorization grant. Existing scope
precedence, pins, and the security policy floor apply.

```toml
[execution-profiles.issue-triage]
workspace = "product-workspace"
projects = ["frontend"]
repositories = ["frontend", "shared"]
sandbox-profile = "restricted-container"
starting-point = "clean-build"
capabilities = ["issues.read", "issues.comment"]
credential-refs = ["issue-service"]
agent = "triage-agent"
max-concurrency = 2
max-cost = "5 USD"
max-runtime = "30m"

[triggers.new-issue]
source = "issue-service"
workflow = "triage"
revision = "published-revision-id"
execution-profile = "issue-triage"
enabled = true
```

Names select effective configuration; publication stores an immutable normalized
profile revision and resolved sandbox/workspace/workflow asset references.
Durable bindings pin that revision. Edits create drafts; activating an update
records a new binding revision. Graph nodes may narrow the run's resources but
cannot widen its envelope. Budget accounting includes child operations/sessions.

### Shared launch contract

| Fields                                               | Contract                                                                                                                                                                                  |
| ---------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Workspace, projects, repositories                    | Explicit membership and access modes; resolve materializer dependency closure and starting-point selection. Workspace may be omitted for workflows needing only tools or accounting data. |
| Sandbox profile, starting point, working-copy mode   | Reuse the existing catalogs and filesystem providers; never downgrade silently when placement fails.                                                                                      |
| Agent, model, prompt/policy resources                | Versioned references using normal prompt assembly and enabled practices.                                                                                                                  |
| Capabilities, credentials references, network policy | Requested tools, data resources, operations, and egress; credentials references carry no secret values.                                                                                   |
| Executor requirements, fleet, resource limits        | Existing placement matcher and execution isolation envelope.                                                                                                                              |
| Runtime/cost/concurrency limits                      | Per-run and binding-level limits with shared child accounting; exhausted budgets leave unfinished obligations visible.                                                                    |
| Delivery and approvals                               | Existing branch/PR/artifact delivery and action-specific approval policies; no grant implied by delivery settings.                                                                        |

Projects describe materialization; repository grants bound what is visible and
writable. Compute the dependency closure before admission and show added repos
with their reason. A dependency outside the grant is a refusal requiring an
explicit configuration change, not a silently widened grant.

Resolve profile + permitted binding overrides once through the normal configuration
engine, then authorize the resulting contract. Collection fields have schema-defined
replace/narrow semantics; security grants are intersected, never accumulated by
merging configuration lists. Check tenant/workspace ownership, current principal
permissions, connector grants, credential release, policy pins, executor features,
and spending authorization. Return field-level diagnostics and origins.

Persist a `ResolvedExecutionContract` with profile/binding revisions, normalized
fields, repository commits, capability/credential grant references, policy revision,
and launch idempotency key before dispatch. Retries recover it rather than reading
new defaults. Current revocation/policy restrictions govern dispatch and privileged
operations; a historical snapshot cannot revive a grant. A paused invocation may
explicitly migrate at a safe checkpoint with changed evidence recorded.

### Caller adapters

| Caller                        | Owns outside the execution profile                                                                      |
| ----------------------------- | ------------------------------------------------------------------------------------------------------- |
| Webhook/event binding         | Connection, source authentication, filter/mapping, delivery identity and backlog.                       |
| Scheduled task                | Calendar, timezone, misfire and occurrence identity.                                                    |
| Persistent agent/controller   | Feed/condition, context/checkpoint policy, ownership lease, restart and convergence rules.              |
| Messaging/email/issue handler | Install, sender identity binding, attention rules, thread context, reply destination and session reuse. |
| Manual task/workflow          | Explicit invocation input and user-selected per-run overrides.                                          |

A message sender's authenticated network identity is resolved through existing
conversation bindings before execution; it cannot supply a profile, tenant,
credential, or permission in message text. Human commands may alter configuration
only through the authenticated configuration API and its existing permissions.
A webhook can feed a conversation adapter; route it through the same event receipt,
not a second independent launcher. Preserve conversation output ordering, draft
approval, and outbound effect receipts.

Fresh runs use the activated contract. A persistent agent or reused conversation
session retains its pinned contract until explicit restart/migration; revocation
immediately restricts further privileged actions. Resume does not create a new
periodic run or reset spend. Profile changes do not reset feed cursors or duplicate
messages. Coordinator profiles retain their messaging-only role; using this schema
does not grant file-editing authority. Accounting agents select their own declared
data/tools and need not materialize source repositories.

### API and WebUI

Use scoped configuration fragments for profile CRUD, with schema versions, ETags,
origins, and immutable publication references. Add a shared pure preview endpoint
that returns resolved fields, policy constraints, dependency closure, required
connections/executor features, and diagnostics without cloning, scripts, token
release, subscriptions, or task launch. Live connection tests are explicit actions.

Every caller editor embeds the same execution panel: workspace/projects/repos,
sandbox, agent/model, capabilities/connections, budgets, and delivery. Show inherited
values, overrides, origins, required authorization, and availability. Linking a
profile and copying it into an independent draft are distinct operations. Show
which bindings use a profile before activating a revision.

### Compatibility and implementation

Factor the existing task-create launch fields into one versioned contract rather
than adding another launch engine. Adapt scheduled-task launch settings,
delegated-agent templates, conversation dispatch, persistent controllers, workflow
operations, and manual CLI/REST creation. Preserve existing APIs: old inline fields
normalize into an anonymous resolved profile. Ambiguous inline/profile duplicates
are rejected unless the command explicitly defines them as overrides.

Existing bindings retain behavior and grants during migration; do not activate
new automations or convert personal credentials to organizational credentials.
Advertise capability support; clients reject unsupported profile references before
resources are created. The product owns schema/resolution/admission; the platform
owns hosted connections, delegation, managed ingress, and its editor integration.

## Acceptance Criteria

- Equivalent launch settings from all caller types resolve to the same contract.
- Pins, scope conflicts, unauthorized dependency closure, placement, and revocation
  fail consistently across CLI, REST, WebUI, and child workflow operations.
- Profile edits preserve active-run evidence, message ordering, persistent cursors,
  schedule occurrence IDs, and budgets across restart.
- Existing inline task/schedule/delegated-agent APIs retain their launch behavior.

## Related Specifications

- [Configuration](Configuration.md)
- [Workspace Repositories](Workspace-Repositories.md)
- [Graph Workflows](Graph-Workflows.md)
- [Trigger Bindings](Trigger-Bindings.md)
- [Scheduled Tasks](Scheduled-Tasks.md)
- [External Conversation Routing](External-Conversation-Routing.md)
- [Delegated Agent Layer](Delegated-Agent-Layer.md)
- [Server-Initiated Workflows](Server-Initiated-Workflows.md)
- [Implementation campaign](../milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org)
