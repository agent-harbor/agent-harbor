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

#### The built-ins' values

Each built-in names every field of its template ([The template's fields](#the-templates-fields)).
`"workspace_default"` takes the workspace's own setting for that launch parameter, so the clamp
is never wider than the workspace itself allows.

| Policy               | Match                                                    | Template                                                                                                                                                                                                                                                                                                               |
| -------------------- | -------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `quarantine`         | `binding_state = unbound`; and no match                  | `workspace: "none"`, `sandbox_profile: "vm"`, `executor_selector: {}`, egress the model provider only, `credential_scope: []`, `consent_boundary: []`, `delivery_rights: "reply_only"`, `manager_involvement: "triage"`, caps 15 minutes, 1 per source, $0.50, 64 MB                                                   |
| `bound-conversation` | `binding_state = bound_user`                             | `workspace: "bound"`, `workspace_access: "read_only"`, `starting_point`, `sandbox_profile`, `executor_selector` and `egress_policy` `"workspace_default"`, `credential_scope: []`, `consent_boundary: []`, `delivery_rights: "reply_only"`, `manager_involvement: "direct"`, caps 30 minutes, 2 per source, $2, 256 MB |
| `trusted-task`       | `binding_state = bound_user`, `grant_tier = task.create` | as `bound-conversation`, with `workspace_access: "read_write"`, `credential_scope: "workspace_default"`, `delivery_rights: "push"`, caps 240 minutes, 3 per source, $20, 2048 MB                                                                                                                                       |
| `voice-ambient`      | `channel_type = voice`, `input_mode = ambient`           | `workspace: "none"`, `sandbox_profile: "local"`, `executor_selector: {}`, egress the model provider only, `credential_scope: "install_grant"`, `consent_boundary: []`, `delivery_rights: "reply_only"`, `manager_involvement: "direct"`, the caps of `quarantine`                                                      |
| `voice-explicit`     | `channel_type = voice`, `input_mode = explicit`          | the template of `trusted-task`                                                                                                                                                                                                                                                                                         |

All have `priority` 0, so the more specific match wins ([Resolution](#resolution)). A template
field left out of an organization's own policy takes the value of that organization's current
`quarantine` policy, and a field left out of `quarantine` itself takes the value above.
`workspace_access` left out is `"read_only"`.

**Strengthening.** An edit of `quarantine` or `voice-ambient` keeps its match and `priority`, and
is refused unless each template field is no weaker than before:

- `workspace`: `"none"`, or unchanged; `workspace_access`: `"read_only"`, or unchanged;
- `sandbox_profile`: unchanged, or `vm` in place of any other (the order is `vm`, `devcontainer`,
  `local`; a named confinement profile equals only itself); `starting_point` and
  `executor_selector`: unchanged;
- `egress_policy`: `model_provider` unchanged or turned off, `hosts` a subset;
- `credential_scope` and `consent_boundary`: a subset (`"install_grant"` and
  `"workspace_default"` only unchanged, or replaced by `[]`);
- `delivery_rights`: no higher on the ladder; `manager_involvement`: unchanged, or `"triage"`;
- each cap: no larger, and a cap left out of the new template only where it was left out before.

The other built-ins may be edited freely; every edit of a policy bumps its `version`.

**Which layers define policies.** `inbound_policy` is a `host`-scoped key
([Configuration.md § Key scopes](Configuration.md#key-scopes-daemon-wide-and-task-scoped-keys)): it
is read only from the system, managed and user files, never from a workspace file, a database
layer or a repository, and a value in another layer is dropped and reported like any host key's.
A policy sets the posture of the sessions inbound messages start, which no repository chooses for
itself. The hub's own policies are the organization's rows in `inbound_agent_policies`, not a
configuration layer.

_Approved 2026-12-17 by ZK (Inbound-Agent-Policies M0 built-in values)._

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

#### Resolving one event

- **Matching.** A policy matches an event when every dimension it sets equals the event's value.
  `grant_tier` is the exception: request categories are not ordered
  ([Organizational-Context.md § Request categories](Organizational-Context.md#request-categories)),
  so it matches when the sender holds that category for the event's workspace, and `none` matches
  a sender who holds none there. An event that lacks a dimension, such as a `message_kind` the
  classifier has not set, matches no policy that sets it.
- **Order.** Of the policies that match, the first by these keys applies: more dimensions set;
  then one that sets `install_id` before one that does not; then one that sets `channel_type`
  before one that does not; then the higher `priority`; then the name, in byte order. When none
  matches, the organization's `quarantine` applies.
- **The voice floor.** A policy whose match sets `speaker_state` is passed over unless its
  template, filled from `quarantine`, is no weaker than the organization's `voice-ambient` by the
  strengthening rule ([The built-ins' values](#the-built-ins-values)), and resolution goes on to
  the next match. A recognized voice can lift no session above `voice-ambient`; only an explicit
  input reaches `voice-explicit`.
- **The trace.** Every resolution keeps a trace: each policy considered, with its id and version,
  whether it matched and, if not, the first dimension that failed; each passed over by the voice
  floor, with the field that was weaker; and the policy chosen, with the key that decided it
  (`specificity`, `install_id`, `channel_type`, `priority`, `name` or `fallback`). It is stored as
  the audit row's `resolution_trace`.
- **The audit row.** Each inbound event writes one `inbound_session_audit` row when it is
  resolved: `deferred_to_manager` when the template's `manager_involvement` is `triage`, and
  `launched`, with the session id, when the session starts directly. A launch that does not start
  is `declined`. The Manager's later decision on a deferred event is another row for the same
  `inbound_event_id`.
- **Configured policies on a hub.** A hub that serves one organization writes that organization
  its host configuration's `[[inbound_policy]]` entries when it starts: an entry whose name has
  no row is created, one whose row differs is edited, both under the rules of any edit, with
  `created_by` `config`; an edit of a protected built-in that is not a strengthening is refused
  and logged, and the row stays. Removing an entry from the configuration deletes only the row
  that configuration created, one whose `created_by` is `config`; a row created through the UI or
  API is never deleted by a configuration change. Resolution reads only the rows. A multi-tenant
  hub reads no entries.

_Approved 2026-12-17 by ZK (Inbound-Agent-Policies M1 resolution)._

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
    decision TEXT NOT NULL,              -- launched|declined|deferred_to_manager|over_cap|refused
    resolution_trace JSONB NOT NULL,     -- the trace of Resolving one event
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

### The template's fields

The schema gives each template field this shape. Every field is optional; a field left out takes
the value of the `quarantine` policy, so an incomplete template is never weaker than quarantine.

| Field                 | Shape                                                                                                                                                                                     |
| --------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `workspace`           | a workspace id, `"none"`, or `"bound"`: the workspace the conversation is bound to (for voice, the one the voice app's execution profile names); with none bound, it resolves as `"none"` |
| `workspace_access`    | `"read_only"` or `"read_write"`                                                                                                                                                           |
| `starting_point`      | a starting point's name ([Session-Starting-Points.md](Session-Starting-Points.md)), or `"workspace_default"`; with `workspace: "none"`, refused                                           |
| `sandbox_profile`     | a profile name from [Sandbox-Profiles.md](Sandbox-Profiles.md), or `"workspace_default"`; `"disabled"` is refused                                                                         |
| `executor_selector`   | `{ "pool": "<name>", "tags": ["<tag>", ...] }`, both optional, or `"workspace_default"`                                                                                                   |
| `egress_policy`       | `{ "model_provider": true \| false, "hosts": ["<host or *.domain>", ...] }`, or `"workspace_default"`; the default is the model provider only                                             |
| `credential_scope`    | a list of credential-store entry names, `"workspace_default"`, or (voice only) `"install_grant"`: the entries the voice app's install grant lists; default `[]`                           |
| `consent_boundary`    | a list of `--auto-answer` category names; default `[]`                                                                                                                                    |
| `delivery_rights`     | `"reply_only"`, `"report"`, `"push"` or `"merge"`                                                                                                                                         |
| `caps`                | `{ "max_wall_clock_minutes": n, "max_concurrent_per_source": n, "max_budget_usd": x, "max_ahr_mb": n }`, each optional                                                                    |
| `manager_involvement` | `"triage"` or `"direct"`                                                                                                                                                                  |

An unknown field, or a value outside its shape, refuses the template.

**Where policies live.** In a single-operator deployment a policy is an `[[inbound_policy]]`
entry in the configuration (`name`, `priority`, a `match` table of the dimensions above, a
`template` table of these fields), merged per [Configuration.md](Configuration.md); the hub
also keeps them in the `inbound_agent_policies` table, keyed by the organization (`org_id`,
the key every hub table uses, in place of `tenant_id` above), and the routes below read and
write that table. The built-in policies are written for an organization the first time its
policies are read, marked `built_in`, and cannot be deleted; strengthening one bumps its
`version` like any edit.
_Approved 2026-12-17 by ZK (Inbound-Agent-Policies M0)._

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
   downgrades at runtime and applies the egress policy in the
   sandbox's egress enforcement. Credential injection honors
   `credential_scope` — an empty scope means the broker declines all
   fetches except the model credential
   ([The clamp in detail](#the-clamp-in-detail)).
4. **Delivery enforcement:** `delivery_rights` gates the outbound
   side — `reply_only` sessions get channel-reply tools but no git
   push, no PR creation, no cross-channel sends
   ([Outbound-Secret-Shielding.md](Outbound-Secret-Shielding.md)
   scrubbing applies to replies as usual).
5. **Caps** are enforced by the session scheduler (wall-clock,
   concurrency per source address, budget) with over-cap events
   logged to `inbound_session_audit`.
6. ☐ **Revocation.** A session records the sender that started it. Revoking that
   sender's membership, grant or binding pauses the session and withdraws the
   credentials released to it, and an `inbound_session_audit` row names the reason. The
   workspace's own people can read the paused session, end it, or resume it as theirs under
   the same contract. A follow-up is resolved against the sender's current grants and
   refused when they no longer admit it. An edit to a policy applies to the sessions
   created after it. (Revoking a whole install is a different case:
   [External-Conversation-Routing.md](External-Conversation-Routing.md).) _Design choice, 2026-12-27._

### The clamp in detail

- **Admission.** A session an inbound event starts, directly or through the Manager after
  `triage`, is admitted through the one admission path
  ([Execution-Profiles.md § Admission](Execution-Profiles.md#admission)). The policy's template,
  filled from `quarantine`, is one more contributor under
  [the merge and narrowing rules](Execution-Profiles.md#merge-and-narrowing-rules): it can narrow
  what the channel registration or the Manager asks for, never widen it. A launch parameter wider
  than the template is refused, not lowered: `422 admission_refused` with an
  `inbound-policy-exceeded` diagnostic that names the template field. `"workspace_default"`
  values resolve at admission from the bound workspace's own configuration and are frozen into
  the sealed contract. The contract record carries the policy's id and version as caller-owned
  facts beside its binding, outside the contract's digest.
- **No workspace.** `workspace: "none"` admits a session with no repository: nothing is cloned or
  mounted, no repository credential is released, and the session's working directory is an
  empty directory of its own.
- **The clamp is the sealed contract.** Every route that can change a running session's
  posture checks the session's contract before it acts: `PATCH /sessions/{id}`, an account
  switch, domain and sudo approvals, branching, continuations, sub-sessions and relaunch
  ([REST-Service/API.md](REST-Service/API.md)). A child is narrowed from it as any child is. For an
  inbound-triggered session, a domain approval is refused for a host outside the template's
  `egress_policy.hosts`, and a sudo approval is refused.
- **Follow-ups.** A message delivered into a running session never changes its contract. A
  follow-up is resolved like any event. When its own policy is weaker than the session's
  contract in any field, by the strengthening rule, it is not delivered into that session.
  Instead it starts its own session under its own policy, so a less trusted sender cannot steer
  a more trusted session.
- **The sandbox.** The template's `sandbox_profile` is pinned at admission. Inbound-triggered
  sessions refuse a branch, continuation, relaunch or migration onto a profile lower on the
  ladder `vm`, `devcontainer`, `local`, and they refuse `allow_escape`. When the pinned profile
  cannot run on any executor the session may use, the launch is refused, with no fallback down
  the ladder. Its audit row is `declined`, naming the profile.
- **Egress.** `egress_policy` sets the session's network allowlist in the sandbox's own egress
  enforcement ([Egress-Broker.md](Sandboxing/Egress-Broker.md)). `model_provider: true` is the
  base allowlist's model endpoint; `hosts` are added to it; and dynamic domain grants are off
  unless the host is already in `hosts`. `"workspace_default"` takes the workspace profile's
  `network`.
- **Credentials.** `credential_scope` intersects the contract's `credential-refs`. `[]` releases none,
  and the broker declines every other fetch with `credential-not-released`. The model
  credential that the LLM proxy injects is not a credential-store entry, and no scope withholds
  it.
- **Delivery rights.** Each rung is a set of contract capabilities, enforced by the forge and
  channel clients when the tool is called, not only by an agent's tool list:

  | Rung         | Capabilities                                                                                                          |
  | ------------ | --------------------------------------------------------------------------------------------------------------------- |
  | `reply_only` | `messages.send` to the origin conversation only; delivery `notify-only`; no `branches.write`, `pulls.*`               |
  | `report`     | `reply_only`, plus `messages.send` to the workspace's report destinations and `attention.request`; still no git write |
  | `push`       | `report`, plus `branches.write` and `pulls.create`; delivery `branch`, `pr` or `patch`                                |
  | `merge`      | `push`, plus `pulls.merge`                                                                                            |

  A send to any conversation other than the origin is a cross-channel send.

- **Caps.** The source is the resolved sender: the bound identity, an unbound sender's
  normalized address, or a voice event's endpoint.
  - `max_concurrent_per_source`: a launch at the limit is refused.
  - `max_wall_clock_minutes`: the session is cancelled at the limit, as a scheduled task's
    timeout cancels it.
  - `max_budget_usd`: metered by the spend gate per session; the session pauses at the limit
    (`PausedByBudget`).
  - `max_ahr_mb`: measured on the session's recording; the session pauses at the limit.

  A cap that a running session reaches writes an `inbound_session_audit` row with the decision
  `over_cap`, the cap and the session. A launch refused at `max_concurrent_per_source` does not
  start, so its row is `declined`.

- **Refusals in the audit.** In a session that already runs, a refused widening, a refused domain
  or sudo approval and a declined credential fetch each write a row with the decision `refused`,
  the field and the route. A declined fetch writes at most one row per credential per session. A
  widening refused at admission is a launch that does not start: its row is `declined`.

_Approved 2026-12-27 by the principles council (Inbound-Agent-Policies M2 enforcement)._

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
