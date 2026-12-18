---
title: Inbound Agent Policies
status: Draft
last_updated: 2026-07-10
---

# Inbound Agent Policies

## Summary

Agent Harbor agents are present in communication systems — chat rooms,
private messages, email, issue trackers, voice — and inbound messages
can create or steer agent sessions
([External-Conversation-Routing.md](External-Conversation-Routing.md)).
Today the _launch parameters_ of those sessions are implicit: nothing
lets an operator say "an agent triggered by inbound **email** runs in
a VM with no repository access and reply-only delivery, while a
mention from a bound teammate in our engineering Slack room runs in
the project workspace with the standard local sandbox."

This spec defines **inbound agent policies**: tenant-configurable
rules that map an inbound message's provenance to the exact execution
posture of the session it may create — workspace, filesystem starting
point, sandbox profile (up to full VM isolation), egress policy,
credential scope, autonomy/consent boundary, runtime and budget caps,
and delivery rights. It covers the configuration surfaces in the
WebUI, the persistent data model, and the wiring from inbound events
to properly configured agent sessions.

The division of labor with neighboring specs:

- [External-Conversation-Routing.md](External-Conversation-Routing.md)
  resolves **who** sent the message (identity bindings) and which
  workspace the conversation belongs to.
- [Organizational-Context.md](Organizational-Context.md) resolves
  **what that person may request** (request-category grants,
  escalation).
- **This spec** resolves **how and where the resulting session runs**
  — and what happens when the sender is unbound or under-granted.

## Threat Model

1. **Prompt-injected inbound content.** An email, issue comment, or
   forwarded document contains instructions crafted to make the
   handling agent exfiltrate data, push code, or dispatch further
   work. The message body is _always_ untrusted input, even from
   bound senders (their account may be compromised, or they may be
   forwarding attacker-controlled content).
2. **Unbound senders.** Anyone can email a published address or
   mention a bot in a public room. Without policy, the handling
   session would inherit whatever defaults the workspace has.
3. **Confused deputy.** The handling agent holds capabilities (org
   credentials, repo write access, channel send rights) that the
   sender does not. Authorization must attach to the _sender's_
   authority (org-context grants), never to the agent's ambient
   capability.
4. **Resource abuse.** Inbound floods creating unbounded sessions or
   compute spend.

Design consequence: inbound-triggered sessions run under
**deny-by-default** postures that the operator loosens per source —
never a permissive default the operator must remember to tighten.

## Policy Model

### The policy object

An inbound agent policy is a tenant-scoped rule:
**match conditions → session template**.

Match dimensions (all optional; unspecified = wildcard):

| Dimension           | Values                                                                                                | Source                                                                |
| ------------------- | ----------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- |
| `channel_type`      | `email`, `slack`, `telegram`, `github`, `voice`, ...                                                  | AMPA adapter class                                                    |
| `install_id`        | a specific `chat_org_installs` row                                                                    | routing layer                                                         |
| `conversation_kind` | `private`, `room`, `project_feed`                                                                     | routing mode                                                          |
| `binding_state`     | `bound_user`, `bound_room`, `unbound`                                                                 | binding resolution                                                    |
| `grant_tier`        | highest matching org-context request category of the sender, e.g. `task.create`, `task.steer`, `none` | [Organizational-Context.md](Organizational-Context.md)                |
| `message_kind`      | `new_task`, `follow_up`, `feedback_answer`, `conversation`                                            | inbound classifier                                                    |
| `input_mode`        | `explicit`, `ambient`                                                                                 | [Voice-Apps.md](Voice-Apps.md#ambient-and-explicit-input); voice only |
| `speaker_state`     | `verified:<speaker>`, `unverified`                                                                    | the [speaker gate](Voice-Apps.md#speaker-gating); voice only          |
| `endpoint`          | a paired voice endpoint's id                                                                          | the [endpoint registry](Voice-Apps.md#voice-endpoints); voice only    |

A voice event always carries `input_mode`. A policy that leaves `input_mode` unset never matches an
`ambient` voice event, and `speaker_state` never selects a policy weaker than `voice-ambient`: a
matched voice is a signal, not authentication
([Voice-Apps.md → Authority levels and escalation](Voice-Apps.md#authority-levels-and-escalation)).
_Approved 2026-12-16 by ZK (VA-S4 voice dimensions and built-in policies)._

Session template fields:

| Field                 | Meaning                                                                                                                                                                                |
| --------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `workspace`           | target workspace/repo, or `none` (conversation-only session with no project mount)                                                                                                     |
| `starting_point`      | snapshot/starting point per [Session-Starting-Points.md](Session-Starting-Points.md)                                                                                                   |
| `sandbox_profile`     | named profile per [Sandbox-Profiles.md](Sandbox-Profiles.md) — `vm`, `container`, `local`, or a named conformance-gated profile; `disabled` is rejected for inbound-triggered sessions |
| `executor_selector`   | executor pool/tags the session may run on (e.g. quarantine pool for untrusted inbound)                                                                                                 |
| `egress_policy`       | network allowlist for the session (e.g. model-provider endpoints only; no internal network)                                                                                            |
| `credential_scope`    | which credential-store entries are injectable — default **empty** for inbound sessions; repo tokens are scoped per-workspace and per-action                                            |
| `consent_boundary`    | the `--auto-answer` categories permitted, intersected with the sender's org-context grants ([Manager-Agent.md](Manager-Agent.md))                                                      |
| `delivery_rights`     | `reply_only` (respond in-channel), `report` (post summaries/links), `push` (branches/PRs), `merge` — monotonic ladder                                                                  |
| `caps`                | max wall-clock, max concurrent sessions per source, compute budget, AHR-volume budget                                                                                                  |
| `manager_involvement` | whether the Manager Agent triages the message first (recommended for `unbound`) or the session launches directly                                                                       |

### Built-in policies (shipped defaults)

1. **`quarantine` (global default for `unbound` senders):**
   `workspace: none`, `sandbox_profile: vm` (or the platform's
   strongest available conformance-gated profile), empty
   `credential_scope`, egress limited to the model provider via the
   session's LLM proxy, `delivery_rights: reply_only`,
   `manager_involvement: triage`, tight caps. An unbound email can
   get a helpful _answer_; it cannot touch code, credentials, or
   internal networks. This mirrors the posture of
   `third_party_native_minimal_v1`
   ([Sandbox-Profiles.md](Sandbox-Profiles.md)) applied to the
   inbound-message domain.
2. **`bound-conversation`:** bound sender without `task.create` —
   conversation session in the workspace's _read-only_ starting
   point, reply-only, no credentials. Their input on open questions
   is recorded as a suggestion per
   [Organizational-Context.md](Organizational-Context.md).
3. **`trusted-task`:** bound sender with `task.create` in a bound
   room/project — the workspace's configured default sandbox profile
   and starting point, `delivery_rights` up to `push` per workspace
   settings, standard caps.

4. **`voice-ambient`:** the default for `channel_type = voice` with
   `input_mode = ambient`, the authority levels V0 and V1 of
   [Voice-Apps.md](Voice-Apps.md#authority-levels-and-escalation):
   `workspace: none` unless the voice app's execution profile names a
   read-only one, `credential_scope` limited to the app's install
   grant, `delivery_rights: reply_only`, no `task.create` or
   `task.steer`, and tight caps. A request for fleet work becomes a
   V1 proposal that runs only when the user taps it on a trusted
   device; at V0, and for a child-audience app, there is none.
5. **`voice-explicit`:** `input_mode = explicit` from a trusted
   device, the level V2: the signed-in user's own posture, as
   `trusted-task` gives a bound user, after the read-back of
   [Voice-Activation.md](Voice-Activation.md#activation-modes).

_Approved 2026-12-16 by ZK (VA-S4 voice dimensions and built-in policies)._

Operators refine from these; they cannot delete the `quarantine`
or `voice-ambient` fallbacks, only strengthen them.

### Resolution

At most one policy applies per inbound event. Resolution order:
most-specific match wins — specificity is the count of non-wildcard
dimensions, with `install_id` > `channel_type` and explicit
`priority` as the tiebreaker. Resolution is deterministic and
logged; if nothing matches, `quarantine` applies. Policies are
**versioned**: every session records the policy id + version that
launched it, so "why did this session have repo access" is a query.

Policy _changes_ are `org.change`-gated
([Organizational-Context.md](Organizational-Context.md)): agents
never edit inbound policies on instruction from chat, and an inbound
message can never select a weaker policy than the one that matched
it (no in-band escalation).

## Data Model

```sql
CREATE TABLE inbound_agent_policies (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    name TEXT NOT NULL,
    -- match dimensions (NULL = wildcard)
    channel_type TEXT,
    install_id TEXT REFERENCES chat_org_installs(id),
    conversation_kind TEXT,
    binding_state TEXT,
    grant_tier TEXT,
    message_kind TEXT,
    input_mode TEXT,      -- voice only: 'explicit' | 'ambient'
    speaker_state TEXT,   -- voice only: 'verified:<speaker>' | 'unverified'
    endpoint_id TEXT,     -- voice only: a paired voice endpoint
    priority INTEGER NOT NULL DEFAULT 0,
    -- session template (validated against the JSON schema below)
    template JSONB NOT NULL,
    version INTEGER NOT NULL DEFAULT 1,
    built_in BOOLEAN NOT NULL DEFAULT FALSE,
    created_by TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, name)
);

-- Every inbound-triggered session records its provenance:
CREATE TABLE inbound_session_audit (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    inbound_event_id TEXT NOT NULL,      -- AMPA inbound envelope id
    policy_id TEXT NOT NULL,
    policy_version INTEGER NOT NULL,
    resolved_binding TEXT,               -- binding row or 'unbound'
    resolved_grant_tier TEXT,
    session_id TEXT,                     -- NULL if triage declined
    decision TEXT NOT NULL,              -- launched|declined|deferred_to_manager
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
```

The `template` JSON schema is published under `specs/Schemas/`
(`inbound-agent-policy-template.schema.json`) and versioned with the
config schema. Template contents follow
[Configuration.md](Configuration.md) conventions so the same shape
works in TOML for self-hosted/single-user deployments
(`[[inbound_policy]]` entries) and in the platform database for
hosted tenants; the DB is authoritative in hosted mode.

## Enforcement Wiring

1. **Inbound pipeline** (extends the resolution flow in
   [External-Conversation-Routing.md](External-Conversation-Routing.md)):
   adapter delivers the envelope → binding resolution → org-context
   grant lookup → **policy resolution (new step)** → either (a)
   Manager triage with the policy attached, or (b) direct session
   creation from the policy's template.
2. **Session creation** carries `inbound_policy_id/version`. The
   REST layer **clamps** every launch parameter to the template: a
   session created from an inbound event cannot request a weaker
   sandbox, broader credential scope, wider egress, or higher
   delivery rights than the policy allows — including via follow-up
   prompts into the same session (the clamp is a session attribute,
   not a creation-time check).
3. **Executor enforcement:** the executor validates the sandbox
   profile as usual ([Sandbox-Profiles.md](Sandbox-Profiles.md));
   for inbound-triggered sessions it additionally refuses profile
   downgrades at runtime and applies the egress policy at the proxy
   layer. Credential injection honors `credential_scope` — an empty
   scope means the broker declines all fetches.
4. **Delivery enforcement:** `delivery_rights` gates the outbound
   side — `reply_only` sessions get channel-reply tools but no git
   push, no PR creation, no cross-channel sends
   ([Outbound-Secret-Shielding.md](Outbound-Secret-Shielding.md)
   scrubbing applies to replies as usual).
5. **Caps** are enforced by the session scheduler (wall-clock,
   concurrency per source address, budget) with over-cap events
   logged to `inbound_session_audit`.

## WebUI Configuration Surfaces

Org settings gain an **Inbound Agents** section
(`/portal/settings/inbound-agents`, platform mode; the same model
renders read-only from TOML in local mode):

1. **Policy list** — table of policies ordered by resolution
   specificity: match summary → template summary (workspace, sandbox,
   delivery rights, caps), with built-ins pinned and marked. Create /
   edit / disable; edits bump `version`.
2. **Policy editor** — the match-dimension picker plus the template
   form: workspace selector, starting-point picker, sandbox-profile
   dropdown (profiles from [Sandbox-Profiles.md](Sandbox-Profiles.md)
   with their conformance status shown), egress-policy editor,
   credential-scope multi-select (default empty, warning banner when
   non-empty), delivery-rights ladder, caps, manager-triage toggle.
3. **Simulator** ("test fire") — paste or pick a sample inbound
   message, choose channel/sender; the UI shows the full resolution
   trace: binding → grant tier → matched policy (+ why) → the exact
   session parameters that would launch. No session is created.
4. **Audit view** — `inbound_session_audit` browsing: every inbound
   event, its resolution, and the session it produced, linkable from
   the session's detail page ("launched by inbound email X under
   policy Y v3").

REST endpoints (`/api/v1/orgs/:orgId/inbound-policies` CRUD +
`/simulate`) follow [REST-Service/API.md](REST-Service/API.md)
conventions; policy mutation requires an org-admin role and is
audit-logged.

## Cross-References

- [Agent-Messaging-and-Presence-Adapters.md](Agent-Messaging-and-Presence-Adapters.md)
  — the inbound envelope this spec consumes.
- [External-Conversation-Routing.md](External-Conversation-Routing.md)
  — binding resolution preceding policy resolution.
- [Organizational-Context.md](Organizational-Context.md) — sender
  authority; the grant tier consumed by matching; `org.change`
  gating of policy edits.
- [Sandbox-Profiles.md](Sandbox-Profiles.md) — profile vocabulary and
  conformance gating, including VM isolation.
- [Session-Starting-Points.md](Session-Starting-Points.md),
  [Session-Lifecycle.md](Session-Lifecycle.md) — session creation and
  the clamp attribute.
- [Manager-Agent.md](Manager-Agent.md) — triage involvement and the
  consent boundary intersection.
- [Interactive-Login-Requests.md](Interactive-Login-Requests.md),
  [Credentials-Management.md](Credentials-Management.md) — credential
  broker semantics behind `credential_scope`.
- Implementation plan:
  [Inbound-Agent-Policies.milestones.org](../milestones/Inbound-Agent-Policies.milestones.org).
