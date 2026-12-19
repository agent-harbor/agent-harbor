# Trigger Bindings and External Event Sources

> **Status:** ☐ Proposed source adapters, workflow bindings, and integration bridges.

## Overview

A trigger binding connects a source to a pinned Agent Harbor workflow revision.
The incoming payload is typed workflow input; it is not the workflow definition.
Sources include external webhooks, polling, internal events, schedules, and
custom observation workflows. Execution uses [Graph Workflows](Graph-Workflows.md)
and the existing task/session runtime.

## Goals [status:proposed]

- React to external stimuli through extensible source adapters and generic webhooks.
- Bind stimuli to graph, program, or registered script-backed workflows.
- Distinguish per-event, scheduled, and level-triggered execution semantics.
- Let agents author bindings that users can inspect and manage in the WebUI.
- Preserve accepted events, authority, and execution identity across interruption.

## Planned Changes

### Definition and configuration

A binding declares its stable ID, source/version, scope, execution mode, pinned
workflow revision, input schema/mapping, filter or condition, execution-profile
revision, delivery/concurrency policy, retention, and enabled state.
[Execution Profiles](Execution-Profiles.md) owns sandbox, workspace/repositories,
capabilities, execution credentials, principal authorization, placement, and budgets.
Source authentication/connection references remain adapter-specific. Resolve
configuration through existing scopes, pins, and origin reporting. Separate
configuration, generated runtime state, and immutable workflow artifacts.

Illustrative repository configuration:

```toml
[triggers.alerts]
enabled = true
source = "http-webhook"
mode = "per-event"
workflow = "investigate-alert"
revision = "published-revision-id"
execution-profile = "alert-investigation"
credential = "alerts-webhook"
input-mapping = { alert = "$.payload" }
concurrency = "queue"
```

✓ The execution keys of a binding — `execution-profile`,
`execution-profile-revision` (a published revision it is pinned to),
`execution-overrides` (merged under the profile rules, grants intersected),
`credential` and `concurrency` — have a schema (`ExecutionBindingBody` in
`ah_config_types::execution_profiles`, WA4) that the `[triggers.<id>]` table
embeds when it lands (GW8). `concurrency` is valid here and refused in a
profile. The binding's source `credential` is never released to a run: a
profile whose `credential-refs` lists it is refused, and a released credential
reference never authenticates the source
([Execution Profiles](Execution-Profiles.md#configuration-and-revisions)).

Persisted bindings in enrolled scopes are reconciled by the server; transient
CLI overrides do not install listeners. Practices may contribute bindings through
stable owned identities. Disable stops acceptance/dispatch as configured and
pauses owned work; retain pending events and checkpoints for explicit replay or
re-enable. Removing a source must not delete its run history or external artifacts.

### Source adapters

An adapter declares configuration/payload schemas, version, supported delivery
semantics, authentication, subscription/poll capabilities, and checkpoint format.
Package adapters through [Extensions](Extensions.md), reusing credential references,
capability grants, option validation, and existing installation/activation authority.

| Source          | Behavior                                                                                                                                                                                                                                                                       |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| HTTP webhook    | Validate sender/credential, normalize an event, persist acceptance, and acknowledge.                                                                                                                                                                                           |
| Internal event  | Subscribe to the durable workspace/server feed with its cursor; includes fleet conditions (below).                                                                                                                                                                             |
| Polling         | Query an external service, emit observations/events, and advance a durable cursor after acceptance.                                                                                                                                                                            |
| Schedule        | Reuse Scheduled Tasks recurrence, timezone, misfire, and run identity.                                                                                                                                                                                                         |
| Custom workflow | Run a bounded graph/program observation workflow through the shared operation API.                                                                                                                                                                                             |
| Voice           | A voice app's triggers ([Voice-Apps.md](Voice-Apps.md#the-trigger-pipeline)): hits from paired voice endpoints, verified before acceptance; the accepted event carries the input mode, the speaker state, the endpoint and the verdict, and its dispatch is the voice session. |

_Approved 2026-12-16 by ZK (VA-S6 voice trigger source)._

First delivery: generic authenticated inbound webhooks and an outbound HTTP
integration action, demonstrated with IFTTT and n8n. Provider-specific adapters
can add subscription setup, payload normalization, or richer authentication.
Neither service is required for native bindings; do not assume their workflow
formats or delivery guarantees match Agent Harbor's.

**Checkpoints of a polled page.** A poll or a custom source returns a page of
entries and a checkpoint. The cursor advances only past the longest prefix of the
page whose every entry has a durable disposition: accepted, or rejected as invalid
with its diagnostic persisted (a rejected entry never blocks the entries after
it). A retryable refusal (intake full) ends the prefix: the cursor stays at the
refused entry and the next poll asks again from there, and deduplication makes the
re-read of accepted entries harmless. The page's own checkpoint is committed only
when the whole page has a disposition. The cursor is written with a
compare-and-swap on its previous value, so two pollers of one binding cannot both
advance it.

A custom source returns validated observations/events and a next checkpoint;
a custom level predicate returns `true`, `false`, or `unknown`, scope key,
observation revision, and supporting references. Observation workflows receive
read-only capabilities and separate bounded budgets; arbitrary scripts remain
usable within those declared capabilities. Evaluation failure is unknown,
never an event to execute or a false convergence result.

#### Fleet conditions as internal events

☐ Proposed 2026-11-25 ([Away-Hours.md](Fleet-Balance/Away-Hours.md)). The
hub publishes some fleet conditions on its durable feed, so a binding with
source `internal-event` can react to them like an alert from outside. The
first is **`fleet.away_spare`**: the operator is away and compute or
inference is spare ([Away-Hours.md → The away condition](Fleet-Balance/Away-Hours.md#the-away-condition-fleetaway_spare)).

- **Events.** One event per change of the condition, `state` `started`,
  `updated` or `cleared`, payload `fleet-away-spare.v1`, deduplicated by
  `(away_window_id, state, at)`. The hub's rate limits (one identity per
  away window, updates at most every 30 minutes, at most three starts per
  window) bound how often a binding fires.
- **Subscribing.** `source = "internal-event"`, `event = "fleet.away_spare"`.
  A filter may read the payload (`spare.sessions >= 2`,
  `quiet_hours == true`); the mapping passes the payload to the workflow as
  typed input. The payload never selects credentials, accounts or
  executors: placement and budget come from the binding's execution profile.
- **Modes.** `level-triggered` keeps one unfinished campaign per binding
  while the condition holds; its authoritative condition is
  `GET /api/v1/fleet/away`, and events only wake reconciliation. `per-event`
  starts one run per accepted event; most bindings filter on
  `state == "started"`.
- **`on-clear`** (level-triggered bindings on a fleet condition): what the
  campaign does when the condition clears. `drain` (default) starts no new
  work and lets each running session finish its item and pause at its next
  checkpoint within `fleet.balance.away.drain`; `pause` pauses at once with
  state kept; `continue` runs to completion. A clear is not an authorised
  stop, so the campaign resumes when the condition starts again.
- **Visibility.** The binding's runs carry the origin `trigger_binding`, which
  the away evidence counts under `worked`.
- **`fleet.backlog_low`** (☐ proposed 2026-11-26,
  [Backlog-Remedies.md → The low-backlog condition](Fleet-Balance/Backlog-Remedies.md#the-low-backlog-condition-fleetbacklog_low)):
  ready work has run quite low after a period of plenty. The same rules
  apply, with payload `fleet-backlog-low.v1`, `state` `started` or
  `cleared`, deduplicated by `(state, at)`, and its authoritative condition
  `GET /api/v1/fleet/backlog-low`. Its hysteresis (a new period of plenty
  before a restart, at most one start per cooldown) bounds how often a
  binding fires. A level-triggered binding on it is the simplest hunting
  trigger: it hunts while the backlog is low and drains when it is
  refilled ([`ah-lib/guides/Issue-Hunting-Triggers.md`](../ah-lib/guides/Issue-Hunting-Triggers.md)).

### Event envelope and mapping

Normalize accepted events with `tenant`, `sourceId`, `sourceVersion`, `eventId`,
`receivedAt`, optional provider occurrence time/sequence, `subject`, `payload`,
and authentication provenance. Large payloads use immutable artifact references.
Treat provider content as external data; authentication does not make its prose
instructions authoritative.

Validate size/schema, source identity, scope, and credentials before acceptance.
Filters and mappings are pure expressions in the versioned operator vocabulary of
[Graph Workflows](Graph-Workflows.md) over the envelope, not shell interpolation or
arbitrary evaluation. A filter that evaluates to `unknown` (a missing path, a type
mismatch) does not accept the event, and the decision is persisted with the
envelope, so preview, dispatch and replay of the same envelope agree. Binding
configuration fixes the workflow and authority; payload fields cannot select
credentials, replace code, or route to another tenant. Persist the envelope,
binding revision, and mapped input before acknowledging accepted delivery.
Invalid delivery receives a diagnostic without task creation.
Bound durable intake with configured quotas/backpressure; return a retryable
refusal before acceptance when full. Do not acknowledge events that cannot be
retained. Adapter guarantees state whether a provider retries such refusals.
Preserve source sequence when available; occurrence timestamps alone do not
establish causal order. Bindings declare ordering/serialization where required.

Deduplicate by `(tenant, sourceId, providerEventId)` when the source provides a
stable ID. Otherwise assign an ingestion ID and declare the adapter's weaker
redelivery guarantees. A configured payload-hash/time-window policy may coalesce
repeats, but identical payloads are not inherently the same event.

### Dispatch semantics

| Mode            | Durable identity and behavior                                                                                               |
| --------------- | --------------------------------------------------------------------------------------------------------------------------- |
| Per-event       | One run per accepted event/binding revision; retries reuse that run.                                                        |
| Scheduled       | One run per schedule occurrence, using the scheduler's existing policies.                                                   |
| Level-triggered | One unfinished campaign per binding/scope while its authoritative condition requires work; events only wake reconciliation. |

For per-event runs, persist launch intent and idempotency key before ordinary task
creation. Source redelivery, server restart, or ambiguous creation must recover
that task. Concurrency is explicit: queue, bounded parallelism, or coalescing
where declared. Never replace an in-flight task merely because another event arrives.

#### Level-triggered campaigns

This section owns the level-triggered mode. A level-triggered binding keeps one
**campaign record** per organization, binding and scope (the binding's declared
scope key, empty when it declares none), unique on those three. The record holds:

- `state`: `idle`, `active`, `clearing` or `stopped`;
- the campaign's task, once one exists, and its launch intent, persisted in the
  record before the task is created, so a restart or an ambiguous creation
  recovers the task as a per-event run's launch intent does;
- `observed_revision`: the revision of the last observation of the
  authoritative condition the record acted on;
- `lease_epoch`: the owner's fencing epoch;
- the authorised stop, when there is one: who stopped the campaign and when.

One server owns a record at a time. It takes the record's lease by raising
`lease_epoch` in the record's row, and every later write is conditional on the
epoch it raised, so a replica that has lost the lease writes nothing.

The owner reconciles the record against an observation of the authoritative
condition. An event only wakes the owner. The owner also observes on server
start and periodically (the binding's repair interval). An observation older
than `observed_revision` is ignored, and an observation that cannot be made
(the condition is unknown) changes nothing. Then:

| Condition | `state`    | Transition                                                                                            |
| --------- | ---------- | ----------------------------------------------------------------------------------------------------- |
| holds     | `idle`     | Create the campaign from its launch intent; `active`.                                                 |
| holds     | `clearing` | Resume the same campaign (a clear is not an authorised stop); `active`.                               |
| holds     | `active`   | Nothing, while the campaign is unfinished. A campaign that finished its work returns to `idle` first. |
| clears    | `active`   | Apply the binding's `on-clear` (`drain`, `pause` or `continue`); `clearing`.                          |
| clears    | `clearing` | Nothing; once the campaign finishes or is drained, `idle`.                                            |
| any       | `stopped`  | Nothing.                                                                                              |

An authorised stop is a cancellation of the campaign by a principal with
authority over the binding. It sets `stopped`; only that principal's lift of the
stop, or disabling and re-enabling the binding, returns the record to `idle`.
Two replicas that observe the condition after a restart while an earlier
campaign drains therefore resume that campaign: the record names it and only
the lease holder writes.

Completion is verified, not assumed: a campaign is finished when its workflow's
own completion check passes, as the promotion workflow and persistent agents of
[Server-Initiated Workflows](Server-Initiated-Workflows.md) verify theirs. A
promotion webhook causes an observation of current remote refs; it does not
create a promotion per push. Conditions and action workflows can both use the
shared SDK; condition evaluation does not grant action authority.

Wait nodes correlate events by binding/run and a declared key. A trigger
delivery is addressed, not matched: its durable record names the organization,
the binding revision, the source event and the run and subscription it is for,
and a wait consumes only a delivery addressed to its own run and subscription,
so two runs of one task waiting on the same name and key never take each
other's events. The server creates deliveries from accepted events after
checking the publisher's authority for the binding; nothing a payload carries
chooses the run. Persist wait registration before checking/delivering buffered
events; consuming one delivery acknowledges its durable receipt. Fan-out
requires explicit subscriptions, each with its own delivery record and its own
outcome (consumed, cancelled with its run, expired, replayed or refused because
its buffer is full), rather than destructive consumption of the only copy. Events arriving before a wait
or while its executor is down remain discoverable within configured retention.
The buffer and its consumption rules exist at the operation level: `wait`
operations consume events delivered to `POST /api/v1/tasks/{taskId}/wait-events`
by name and correlation key, registration first, one event per wait and one
wait per event, within the configured retention ([Graph Workflows](Graph-Workflows.md#shared-operation-api),
GW2). [status:implemented] Delivering accepted trigger events into it, and
correlating by binding and run, arrive with the bindings themselves.

### Authority, revisions, and replay

- Activation resolves the shared execution profile against an existing principal,
  permissions, credentials, and budget envelope. A public endpoint or repository file cannot grant more authority.
- Resolve source credentials through the credential system; redact them in URLs,
  graphs, logs, and history. Validate sender authentication according to adapter
  capabilities and rotate/revoke through ordinary credential management.
  The operation-level `integration` actions that exist today are registered by
  the server's operator and send the operator's credentials, so only
  single-tenant servers perform them; multi-tenant deployments refuse them
  until organization-scoped credential references are released by
  [Execution Profiles](Execution-Profiles.md) (`credential-refs`)
  ([Graph Workflows](Graph-Workflows.md#shared-operation-api)).
  [status:implemented]
- Pin workflow, adapter, and binding revisions at acceptance. New configuration
  applies to future acceptance; pending work keeps its recorded revision unless
  explicitly migrated. Current revocation/disable still governs dispatch/writes.
- Record delivery, acceptance, mapping, dispatch, and effect receipts separately.
  External actions follow shared operation retry/reconciliation rules; no claim
  of exactly-once effects across providers without suitable idempotency/status APIs.
- Replay is explicit: resume an existing run, or create a labelled new run with
  a new invocation key. Do not silently repeat effects when viewing history or
  testing an input mapping. Retention expires payloads only under the configured
  policy; unresolved obligations retain needed references.

### CLI, REST, and WebUI

Use `ah config` for scoped `[triggers]` settings. Add
`ah trigger show <ID>` for effective configuration/state and
`ah trigger test <ID> --input <FILE>` for schema/filter/mapping preview without
network calls, registration, scripts, or dispatch. Executing an observation or
replaying a run is an explicit workflow invocation, not a preview side effect.

Proposed REST contract, using existing authentication and ETags:

| Endpoint                                     | Contract                                                                                            |
| -------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| `POST /api/v1/trigger-sources/{id}/events`   | Adapter-authenticated ingestion; accepted event ID/receipt after durable persistence.               |
| `GET /api/v1/trigger-bindings/{id}`          | Effective binding/revision, source health, backlog, and level-triggered campaign or schedule state. |
| `GET /api/v1/trigger-bindings/{id}/events`   | Scoped delivery history with redacted payload/artifact links and task/run IDs.                      |
| `POST /api/v1/trigger-bindings/{id}/preview` | Pure validation/mapping; no dispatch.                                                               |
| `POST /api/v1/trigger-bindings/{id}/replay`  | Authorized explicit resume/new-run selection with an idempotency key.                               |

Binding mutation uses the normal scoped configuration API. The WebUI shows
source → filter/condition → workflow, effective origins, revisions, credentials
references, delivery guarantees, backlog, waits, blockers, and run links.
Agents can propose workflow/binding drafts; activation is a separate configuration
change governed by existing authority. Preview never enables a draft implicitly.

## Acceptance Criteria

- Real authenticated HTTP delivery survives restart/redelivery without duplicate tasks.
- Real local integration endpoints verify IFTTT/n8n-shaped webhook-to-workflow
  execution and outbound actions without depending on vendor accounts in every test.
- Custom script/graph observation workflows feed typed events/conditions through
  the same operation API and fail unknown without action dispatch.
- Per-event, schedule, and level-triggered identities remain distinct; buffered
  waits, revisions, credential rotation, disable/re-enable, and replay are tested.
- WebUI rendering and agent-authored drafts use the same configuration and
  pinned workflow definitions as CLI/REST execution.

## Related Specifications

- [Graph Workflows](Graph-Workflows.md)
- [Server-Initiated Workflows](Server-Initiated-Workflows.md)
- [Scheduled Tasks](Scheduled-Tasks.md)
- [Enabled Practices](Enabled-Practices.md)
- [Implementation campaign](../milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org)
