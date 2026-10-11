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
credential-refs = ["issue-tracker-bot"]
agent = "triage-agent"
budget = { unit = "usd", total = 5.0 }
max-runtime = "30m"

[triggers.new-issue]
enabled = true
source = "http-webhook"
mode = "per-event"
workflow = "triage"
revision = "published-revision-id"
execution-profile = "issue-triage"
credential = "issue-tracker-webhook"
concurrency = "queue"
```

`workspace` names an enrolled workspace by its ID or by its name within the team;
the stored revision records the ID. `budget` has the shape of the existing
`TaskBudget` (`unit` is `tokens` or `usd`, default `tokens`). `max-runtime`
subsumes the scheduled-task `timeout_secs` and the task timeout. The trigger's
`credential` authenticates the event source and belongs to the binding
([Trigger Bindings](Trigger-Bindings.md#definition-and-configuration)); the
profile's `credential-refs` are released to the run. The two are never
interchangeable.

**Concurrency is owned by the caller, not the profile.** A profile describes one
run; how many runs may overlap depends on what starts them. Trigger bindings keep
`concurrency`, schedules keep `concurrency_policy`, delegated agents keep
`session_max_concurrent`, and persistent agents have exactly one session by
definition ([Persistent Agents](Persistent-Agents.md#lifecycle)).

The capability vocabulary (`issues.read`, …) does not exist yet. WA4 defines it,
scoped to the operations that connectors and integration bridges already expose,
and rejects unknown capability names.

Names select effective configuration; publication stores an immutable normalized
profile revision and resolved sandbox/workspace/workflow asset references.
Durable bindings pin that revision. Edits create drafts; activating an update
records a new binding revision. Graph nodes and child sessions may narrow the run's resources but
cannot widen its envelope: repositories, capabilities, credential references and
network allowances must be subsets of the parent's; executor requirements may only
be added; a child budget is carved out of the parent's remaining budget, and
`max-runtime` cannot exceed the parent's remaining runtime. Budget accounting
includes child operations/sessions. Today only per-task budgets exist
(`ah-rest-server/src/budget.rs`); binding-level and cross-run budgets are new.

### Shared launch contract

| Fields                                               | Contract                                                                                                                                                                                  |
| ---------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Workspace, projects, repositories                    | Explicit membership and access modes; resolve materializer dependency closure and starting-point selection. Workspace may be omitted for workflows needing only tools or accounting data. |
| Sandbox profile, starting point, working-copy mode   | Reuse the sandbox-profile catalog ([Sandbox Profiles](Sandbox-Profiles.md), SBP-M2) and filesystem providers; never downgrade silently when placement fails.                              |
| Agent, model, prompt/policy resources                | Versioned references using normal prompt assembly and enabled practices.                                                                                                                  |
| Capabilities, credentials references, network policy | Requested tools, data resources, operations, and egress; credentials references carry no secret values.                                                                                   |
| Executor requirements, fleet, resource limits        | Existing placement matcher and execution isolation envelope.                                                                                                                              |
| Runtime and cost limits                              | Per-run `max-runtime` and `budget`, with shared child accounting; exhausted budgets leave unfinished obligations visible. Concurrency stays with the caller (above).                      |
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
| Manual task/workflow          | Explicit invocation input and user-selected per-run overrides.                                          |
| Scheduled task                | Calendar, timezone, misfire and occurrence identity; includes practice-owned schedules.                 |
| Delegated agent               | Template, owner, monthly cost budget and session concurrency.                                           |
| Messaging/email/issue handler | Install, sender identity binding, attention rules, thread context, reply destination and session reuse. |
| Webhook/event binding         | Connection, source authentication, filter/mapping, delivery identity and backlog.                       |
| Persistent agent              | Feed, consumption checkpoint, ownership lease, aliases, fork mode and retirement.                       |

The first four exist today and are adapted first (WA5), together with the session
operations of [Graph Workflows](Graph-Workflows.md) GW1, which already admit
through the SDK's sub-session creation. Graph workflow operations (GW2), webhook
bindings ([Trigger Bindings](Trigger-Bindings.md), GW8) and persistent agents
([Persistent Agents](Persistent-Agents.md), EP11) are themselves planned; each
adopts the profile when it lands (WA5b). Until then a practice-owned
schedule or persistent agent launches with its Extension's principal and the
default task profile, as [Enabled Practices](Enabled-Practices.md) states.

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

Unify the existing launch paths into one versioned contract rather than adding
another launch engine. Today there are at least six, with different field sets:
`CreateTaskRequest` (REST), `CreateSessionRequest` and the SDK's sub-session
creation, the CLI's `TaskCreateArgs` and the local `CreateTaskParams`, scheduled
tasks (which store a `CreateTaskRequest` as opaque JSON), delegated-agent templates,
and conversation dispatch. Conversation dispatch (`RealAgentHandler` behind
`MessageHandler` in `ah-rest-server/src/channel_inbound.rs`) starts an agent process
directly and never creates a task, so adapting it means moving it onto ordinary
task creation, not adding a field. Adapt manual CLI/REST creation, scheduled-task
launch settings, delegated-agent templates, conversation dispatch and the existing
session operations first; adapt graph workflow operations, trigger bindings and
persistent agents as those land. Preserve existing APIs: old inline fields
normalize into an anonymous resolved profile. Ambiguous inline/profile duplicates
are rejected unless the command explicitly defines them as overrides.

Existing bindings retain behavior and grants during migration; do not activate
new automations or convert personal credentials to organizational credentials.
Advertise capability support; clients reject unsupported profile references before
resources are created. The product owns schema/resolution/admission; the platform
owns hosted connections, delegation, managed ingress, and its editor integration.

## Key Integration Tests

Planned; no coverage is claimed. The campaign file lists each test with its
assurance fields.

- Property tests over the resolver: security grants (repositories, capabilities,
  credential references) are intersected and never accumulated by merging layers;
  collection fields follow their declared replace/narrow rule.
- Inline-field normalization: every existing `CreateTaskRequest`, scheduled-task
  payload and delegated-agent template in the test corpus normalizes to an
  anonymous profile whose resolved contract launches identically.
- Preview purity: preview against a server with counters on cloning, script
  execution, token release, subscriptions and task creation leaves every counter
  at zero (and a control call that does launch moves them).
- One admission-parity test per caller, comparing its resolved contract with the
  manual launch of the same settings.
- Negative tests: message text naming a profile, tenant or credential; a child
  requesting a wider repository or capability set; a grant revoked while a launch
  waits.

## Open Questions

- Is the capability vocabulary owned by the product, or contributed per connector
  by Extensions with the product owning only the namespace rules?
- Should a binding-level budget reset per period (like delegated agents' monthly
  budget) or be a lifetime ceiling with explicit top-ups?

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
- [Persistent Agents](Persistent-Agents.md)
- [Sandbox Profiles](Sandbox-Profiles.md)
- [Implementation campaign](../milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org)
