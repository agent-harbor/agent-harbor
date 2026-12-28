---
title: Organizational Context
status: Draft
last_updated: 2026-11-16
---

# Organizational Context

## Summary

Agent Harbor agents increasingly operate as participants in an
organization, not just as tools of a single developer: they are
present in the org's communication systems (via
[AMPA](Agent-Messaging-and-Presence-Adapters.md) adapters and
[External Conversation Routing](External-Conversation-Routing.md)),
they run the org's recurring business processes (via
[Scheduled Tasks](Scheduled-Tasks.md)), and they accept work from
multiple humans with different roles. This spec defines the
**organizational context**: a versioned, machine-readable description
of who is who in the organization, what kinds of requests each person
is authorized to make of the agents, and how agents should route
escalations — so that the same agent-driven processes scale from a
1–3-person founding team to a larger org without changing the
processes themselves.

The design premise: agent-driven companies establish their operating
processes as versioned specs and skills (see
[Spec-Writing.md](Spec-Writing.md)); the organizational context is the
piece that binds those org-agnostic processes to concrete people. A
process says "the persona-testing round report is reviewed by the
product owner"; the org context says who the product owner is this
quarter and on which channel to reach them.

## Goals

- Give agents durable, injectable knowledge of the humans they work
  with: names, roles, expertise, communication identities, and
  preferences.
- Define **request authority**: which categories of agent work each
  role may initiate, approve, or answer for — enforced at the point
  where agents accept instructions, not just at REST auth.
- Make escalation deterministic: when an agent needs a human decision,
  the org context names the responsible role and the fallback chain.
- Scale down to zero configuration: a solo developer gets today's
  behavior with no org file at all.
- Keep authority claims out of band: authority comes from versioned
  configuration, never from what a chat message claims.

## Non-Goals

- Replacing REST authentication/authorization or tenant isolation
  (see [REST-Service](REST-Service/), [AMPA §10 Security Model](Agent-Messaging-and-Presence-Adapters.md)).
  Org context is a policy layer _above_ an authenticated identity.
- Modeling HR concerns (employment, compensation, performance).
- Defining the business processes themselves — those live in specs,
  skills (`ah-lib/skills/`), and workflow commands
  ([Workflows.md](Workflows.md)).

## The Org Context Document Set

> **Configuration integration (reform in progress).** Organizational context is
> being folded into the unified [Configuration](Configuration.md) system: roles,
> people, and grants become `[org]` / `[[org.roles]]` / `[[org.people]]` /
> `[org.escalation]` / `[org.spend]` **configuration sections** resolved through
> the normal layered precedence, and the standalone `.ah/org/org.toml` file
> (schema `ah.org-context.v1`) is **removed**. In the hosted/commercial
> deployment the authoritative `org` values live in the tenant/team **database
> layer** (edited via the commercial WebUI org/people/grants projection) and are
> **pinned** there so lower-trust layers cannot self-grant authority; in an
> OSS/self-managed single-tenant repo, the in-tree `[org]` sections are the
> natural source. The authority model, identity-resolution chain, escalation, and
> spend semantics described below are **unchanged** — only the storage and
> loading move from a workspace file to layered configuration. The migration is
> tracked in [Configuration-System-Reform.milestones.org](../milestones/Configuration-System-Reform.milestones.org).
> Where this document refers to parsing `.ah/org/org.toml`, read it as "resolving
> the merged `org` configuration." Per-person prose is folded into each
> `[[org.people]]` entry as an inline multi-line **`about`** string (the standalone
> `.ah/org/people/<id>.md` files are removed).

Org context — including per-person prose — is authored entirely as configuration.

- The **`org` configuration sections** are the authoritative, machine-checked
  part: people, roles, bindings, request policies, escalation chains. Changes are
  gated like authoritative-requirements changes (see
  [Authority is configuration](#authority-is-configuration-not-conversation)), and
  the tenant/team layer can **pin** them so they are non-overridable by lower
  layers.
- Each person's optional **`about`** field holds the free-form profile an agent
  benefits from when interacting with that person: expertise, background,
  communication-style preferences, current focus areas — not limited to
  biography. It is a multi-line string carried inside the `org` fragment (a
  textarea in the WebUI projection; a TOML multi-line literal in-tree). It is
  injected into agent prompts the same way persona/preference memory is; it is
  versioned and reviewable, unlike private [Agent Memory](Agent-Memory.md).

### `org` configuration schema

The org sections below are the canonical representation. (Historically this was a
standalone `.ah/org/org.toml` with a `schema = "ah.org-context.v1"` tag; that
file is removed and its contents move into these configuration sections. The
field shapes are otherwise identical.)

```toml
[org]
name = "Metacraft Labs"
# Optional pointer to the org's mission/constraints spec — agents read
# operating constraints (team size, capital posture) from specs, not
# from lore. A plain workspace path (committed in-tree) or a file-reference
# URI (e.g. ah-db://$org/operating-constraints.md) when an admin manages it
# centrally — see Configuration.md → File references and virtual files:
constraints_spec = "specs/Company/Operating-Constraints.md"

[[org.roles]]
id = "founder"
description = "Full authority over all request categories."
grants = ["*"]

[[org.roles]]
id = "product-owner"
description = "Owns product scope and GTM decisions for assigned projects."
grants = [
  "task.create", "task.steer", "feedback.answer",
  "product.decision", "publication.approve",
]
projects = ["reprobuild", "reproos"]   # scope of the grants

[[org.roles]]
id = "contributor"
grants = ["task.create", "task.steer", "feedback.answer"]

[[org.roles]]
id = "reviewer"
description = "May watch sessions of two projects and one data source, not steer them."
grants = ["session.observe"]
projects = ["reprobuild", "reproos"]   # scope of the grants, for repositories
data_sources = ["team-mail"]            # scope of the grants, for sensitive data sources

[[org.people]]
id = "zahary"
name = "Zahary Karadjov"
roles = ["founder"]
# Direct account -> person mapping: the JWT `sub` (authenticated
# principal id) of every AH account this person signs in with. This is
# the primary, most robust identity match — checked before chat
# bindings — because it does not depend on a resolved chat platform id.
ah_user_ids = ["11111111-1111-1111-1111-111111111111"]
# External identities resolved through AMPA user bindings; listing
# them here lets humans audit the mapping in one place. The binding
# tables remain the runtime source of truth. Prefer canonical platform
# ids (e.g. Slack `U…`) over `@handle`s — see the Implementation note
# on the Telegram-handle caveat.
chat = { telegram = "@zahary", slack = "U01234567" }
# Optional free-form profile, folded in as a multi-line string (not limited
# to biography): expertise/background, communication-style preferences,
# current focus. Injected roster-wide into agent prompts as the "## Team" preamble.
about = """
Founder / systems architect. Deep Rust + Nix background; prefers terse,
technical replies and concrete diffs. Current focus: config-system reform.
"""
# Alternatively reference the profile as a file (plain workspace path or a
# file-reference URI such as ah-db://$org/... or ah-lib://...). Inline
# `about` wins when both are set.
# about-file = "ah-db://$org/people/zahary.md"

[[org.people]]
id = "maria"
name = "Maria I."
roles = ["product-owner"]

[org.escalation]
# Category -> ordered list of roles to ask; first reachable wins.
"product.decision" = ["product-owner", "founder"]
"spend.approve"    = ["founder"]
"publication.approve" = ["product-owner", "founder"]
default            = ["founder"]

[org.spend]
# Optional per-role spend envelopes for agent-initiated purchases
# (API credits, certifications, ad spend). Absent = no authority.
founder = { monthly_usd = "unlimited" }
product-owner = { monthly_usd = 500 }
```

### Request categories

Categories are the vocabulary shared between org policy and the
Manager Agent's consent machinery
([Manager-Agent.md §Consent boundary](Manager-Agent.md)):

| Category               | Meaning                                                                              |
| ---------------------- | ------------------------------------------------------------------------------------ |
| `task.create`          | Start new agent work in the workspace                                                |
| `task.steer`           | Send follow-up instructions to running sessions                                      |
| `session.observe`      | Watch sessions without acting on them: the fleet monitoring stream, `list`, `show`   |
| `session.complete`     | Mark an ended session complete (stopping it first if it still runs) or undo the mark |
| `scheduled_task.read`  | List the workspace's schedules, read a schedule and its runs                         |
| `scheduled_task.admin` | Create, change, pause, resume, trigger, cancel and delete a schedule                 |
| `feedback.answer`      | Answer an agent's open feedback request on the developer's behalf                    |
| `product.decision`     | Decide open product questions (changes `[status:proposed]` items)                    |
| `requirements.change`  | Modify authoritative requirements / `:origin: developer` content                     |
| `publication.approve`  | Approve outward-facing actions (posts, releases, emails, PRs to public repos)        |
| `spend.approve`        | Approve agent-initiated spending, within the person's envelope                       |
| `legal.approve`        | Approve legal sign-off actions: contracts, MSAs/DPAs and compliance filings          |
| `org.change`           | Modify `.ah/org/` itself                                                             |

`scheduled_task.read` and `scheduled_task.admin` gate the scheduled-task surface
([Scheduled-Tasks.md § REST API surface](Scheduled-Tasks.md#rest-api-surface)).
`scheduled_task.admin` implies `scheduled_task.read`, and neither is implied by `task.create`.

`session.observe` and `session.complete` come from [Fleet-Monitoring.md](Fleet-Monitoring.md)
(§ Session visibility, § Completing a session). `session.observe` is weaker than `task.steer`
and is **not** implied by it: a role that may steer must also hold `session.observe` to see the
session. A role's `session.observe` applies to a session only when the role covers **every**
project the session touches (`projects`) and every sensitive data source it touches
(`data_sources`, below).

The `data_sources = [...]` scope key on a role is a list of globs over the full name of a
sensitive data source, the name that follows `data-sources.` in
[Sensitive-Data-Sources.md](Sensitive-Data-Sources.md) (for example `directory:finance`). A pattern
is literal except `*`, which matches any run of characters, colons included, and must match the
whole name; `kind:*` grants a whole kind. A role with no `data_sources` key covers no data source
for `session.observe`. The key is spelled `data_sources`; Sensitive-Data-Sources.md writes the grant and its table
as `data-sources`.

Grants compose with project scope (`projects = [...]` on a role) and
with the Manager's mandate, the workspace's `[manager] auto-answer`
configuration: the effective permission for an inbound instruction is the
**intersection** of what the mandate allows and what the requesting
person's role grants. The org chart is itself part of the mandate
([Manager-Agent.md → The mandate and the consent rule](Manager-Agent.md#the-mandate-and-the-consent-rule);
_Approved 2026-12-27 by ZK (Manager mandate)._).

#### Consent-boundary mapping

The Manager Agent's `ConsentBoundary`
([Manager-Agent.md § The mandate and the consent rule](Manager-Agent.md#the-mandate-and-the-consent-rule))
has no flag for most categories. How each category relates to it:

| Category                                                                                     | Consent-boundary relation                                                                                                                                                                                                                                                                  |
| -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `feedback.answer`                                                                            | Auto-answerable by the Manager only when `allow_async_feedback` / `allow_answer_blocking` is set (`auto-answer = ["feedback"]`, `questions`, `permissions`)                                                                                                                                |
| `product.decision`                                                                           | Auto-answerable by the Manager only when `allow_product_decision` is set (`auto-answer = ["product-decisions"]`)                                                                                                                                                                           |
| `requirements.change`, `publication.approve`, `spend.approve`, `legal.approve`, `org.change` | No boundary flag: the Manager never exercises these on its own authority. An instruction or proposal in the category is honored only when the requesting person (or suggester) holds the grant, and otherwise is recorded as a suggestion and routed along the category's escalation chain |
| `session.observe`                                                                            | Read-only, so **not** boundary-gated: an agent observes what its principal's grants and its launcher chain already admit, and no `allow_*` flag bounds it                                                                                                                                  |
| `session.complete`                                                                           | Bounded for agent callers by `allow_session_complete` (`launched`, the default: only sessions the agent launched, transitively; `none`; `any`), intersected with the grants of the person it acts for. A human needs the grant                                                             |
| `task.create`, `task.steer`, `scheduled_task.read`, `scheduled_task.admin`                   | Not Manager decisions: governed only by the requesting person's grants (the intersection rule above)                                                                                                                                                                                       |

`legal.approve` is in the last group and is deliberately **not** auto-answerable under
`auto-answer = ["all"]`: a contract, MSA/DPA or compliance filing binds the organization to a
third party or a regulator, so the Manager defers to a person holding `legal.approve`
(typically the owner of the legal department, then the founder). Unlike `spend.approve`
it carries no spend-envelope gate.

### Capabilities and grant bundles

> **Status:** ✓ Approved 2026-11-28 by operator (relayed by fm-mgr), with
> Department-SaaS-Connectors.md § Capabilities and Grant Bundles for
> Connector Tool Calls (2026-11-16, at the operator's
> direction of 2026-11-15 for Department SaaS Connectors decisions P and O,
> relayed by fm-mgr; revised 2026-11-24 to APR-AREQ7 to APR-AREQ11 of
> Interactive-Login-Requests.md, which own the policy layer; revised
> 2026-11-27 to the operator's answers of that day, relayed by fm-mgr, which
> add capability sets, grants to people and envelopes per capability; revised
> 2026-11-28 to the operator's answers of that day, relayed by fm-mgr, which
> give write capabilities connector and tool levels and let a person carry
> an envelope of their own). The heading dropped "(proposed)" on approval.
> The model, the
> capability registry's connector entries and the rules for connector calls
> are specified in
> [Department-SaaS-Connectors.md → Capabilities and Grant Bundles for Connector Tool Calls](Department-SaaS-Connectors.md#capabilities-and-grant-bundles-for-connector-tool-calls).
> This section states what it adds to the `org` configuration. Nothing here is
> implemented.

A **capability** is a named kind of step outside Agent Harbor, such as
`cms.draft.create`, `cms.publish.public` or `contracts.send`. The vocabulary is
the session-capability list of
[Interactive-Login-Requests.md APR-AREQ4](Interactive-Login-Requests.md#apr-areq4-the-operator-grants-a-session-capabilities-within-limits-at-two-layers-statusapproved),
extended with the connector capabilities. Agent Harbor owns it and keeps it
closed. Each capability belongs to exactly one **built-in grant bundle**, one of
the three approval categories `spend.approve`, `publication.approve` and
`legal.approve`. The request-category vocabulary above does not change. These
three stay request categories, and also name the bundle of the capabilities
that belong to them.

**Role grants.** An entry of `[[org.roles]].grants` may name:

- a request category, as today; an approval category also grants every
  capability of its bundle;
- a single capability (`cms.draft.create`);
- a capability set, a top-level or connector capability such as
  `ledger.read`, `cms.publish.public` or `ledger.read.xero_accounting`, which
  grants every capability in it
  ([Department-SaaS-Connectors.md → Capability sets](Department-SaaS-Connectors.md#capability-sets-families-connectors-and-tools));
- an organization bundle (below), which grants each capability it lists; or
- `"*"`.

An entry that is none of these makes the `org` configuration malformed, and a
malformed configuration fails closed as described in this document.

**Organization bundles.** `[[org.bundles]]` defines role-like groups of
capabilities that several roles can share:

```toml
[[org.bundles]]
id = "content-drafting"
description = "Create unpublished CMS and email drafts."
capabilities = ["cms.draft.create", "email.draft.create"]

[[org.roles]]
id = "marketing-writer"
grants = ["task.create", "task.steer", "content-drafting"]

[[org.roles]]
id = "marketing-lead"
grants = ["content-drafting", "cms.publish.public", "social.post.public"]
```

A bundle `id` is a lowercase slug without a dot, unique among bundles, so it
never collides with a category or a capability. Its `capabilities` are
registered capability names, without bundles or categories, so a bundle is
flat. Bundles are `org` configuration, so changing them is `org.change`, and
the tenant or team layer can pin them like the rest of the section.

**Grants to people** (operator, 2026-11-27, relayed by fm-mgr). A
`[[org.people]]` entry may also take `grants`, in addition to its `roles`:

```toml
[[org.people]]
id = "maria"
roles = ["product-owner"]
grants = ["contracts.draft", "ledger.read.xero_accounting"]
```

A person's `grants` may name a capability, a capability set, an organization
bundle, or one of the approval categories `spend.approve`,
`publication.approve` and `legal.approve`, which grants the capabilities of
its bundle and not the request category. They may not name another request
category or `"*"`, which stay role grants. An entry that is none of these
makes the `org` configuration malformed. A direct grant is unscoped, as a role
grant with no `projects` or `data_sources` key is, and it puts the person in
no escalation chain, which lists roles. It carries no spend envelope by
itself, but the person's entry may carry `spend` (below).

**Holding a capability.** A resolved person holds capability C when a role they
hold grants C, a capability set containing C, a bundle containing C, C's
built-in bundle, or `"*"`, or when their own `grants` name C, a capability set
containing C, a bundle containing C or C's built-in bundle. A bundle contains
C when it lists C or a capability set containing C. A connector call's
capability is a tool capability, a member of its connector and top-level
capabilities, whose built-in bundle is its top-level capability's. A solo
workspace and the local owner hold every capability. The
`OrgContext::holds_capability(person, capability)` check, not built yet, is
the one check behind the
following:

- deciding a connector proposal (Department-SaaS-Connectors.md);
- granting a session a capability (APR-AREQ4, which today checks the
  capability's category); and
- deciding an approval request, whose step needs one capability (APR-AREQ2,
  which today checks the category).

**Escalation.** `[org.escalation]` may also be keyed by a capability. The chain
for C is the entry keyed by C, then the one keyed by a capability set
containing C (its connector capability, then its top-level capability), then the
one keyed by C's bundle category, then `default`. An organization bundle is not a key. A configuration that keys only
categories routes exactly as before.

**Spend** (operator, 2026-11-27, relayed by fm-mgr). `[org.spend]` stays
role-keyed, and each capability that takes an amount gets its own envelope
under the role's total:

```toml
[org.spend]
product-owner = { monthly_usd = 500, capabilities = { "payments.refund" = { monthly_usd = 200 } } }
```

A role's envelope for capability C is its `capabilities` entry for the
innermost key among C, C's connector capability and C's top-level
capability, capped by the role's total, or the total when it has no entry for
any of them. A key of `capabilities` must be a capability, of any level, that
takes an amount; another key makes the configuration malformed.

A `[[org.people]]` entry may carry `spend` of the same shape (operator,
2026-11-28, relayed by fm-mgr):

```toml
[[org.people]]
id = "maria"
roles = ["product-owner"]
spend = { monthly_usd = 300, capabilities = { "payments.refund" = { monthly_usd = 100 } } }
```

The person's own envelope for C is read as a role's is. A person's envelope
for C is the most permissive of their roles' envelopes for C and their own. A
direct grant gives no envelope by itself: a person who holds a spend
capability only by a direct grant, with no `spend` of their own and no role
envelope, approves no amount of it. A malformed `spend` on a person (an
unknown key, a negative figure) makes the configuration malformed, as a
role's does. Approving a proposal that carries an
amount needs the approver's own envelope for its capability to cover the
amount. Each figure stays a per-request ceiling. A configuration with no
`capabilities` entry and no person's `spend` decides exactly as before. This changed the approved
sentence on `OrgContext::spend_envelope` in
[Escalation and spend-envelope consumption](#escalation-and-spend-envelope-consumption),
which
[Department-SaaS-Connectors.md → Approved sentences this section changed](Department-SaaS-Connectors.md#approved-sentences-this-section-changed)
lists.

**Compatibility.** Every existing configuration keeps its authority: a role
granting `publication.approve` holds every capability of that bundle, and a
person in the `publication.approve` chain may still decide each of them. A role
granted a single capability, such as `cms.draft.create`, can now decide drafts
without being able to approve the publication that follows.

## Integration Points

### Manager Agent

During **Context Reconstruction**
([Manager-Agent.md §Session Lifecycle](Manager-Agent.md#session-lifecycle))
the Manager loads an org summary alongside the user profile (~500
tokens: people, roles, escalation chains for the categories relevant
to the woken situation). Effects:

- When the Manager considers answering a blocked question itself, the
  autonomy curve is evaluated **per escalation chain**: it first
  routes the question to the responsible role's preferred channel and
  widens to the fallback chain before acting on its own.
- When an instruction arrives from a person whose role lacks the
  category (`product.decision` from a `contributor`), the Manager
  acknowledges, records the input as a _suggestion_ attached to the
  open question, and notifies the responsible role — it does not
  silently execute or silently drop.
- Completion summaries and heartbeat notifications route to the role
  that owns the affected project, not to a global default.

### Messaging and presence

AMPA adapters resolve a platform identity to an Agent Harbor user via
`chat_user_bindings`
([External-Conversation-Routing.md](External-Conversation-Routing.md));
org context then maps that user to a person and their roles. The
resolution chain is:

```
platform_user_id ──(chat_user_bindings)──▶ AH user ──(org.toml)──▶ person, roles, grants
```

The implemented server resolver checks a direct account match
(`[[people]].ah_user_ids`) **first** and uses this chat-binding lookup
as the fallback — see [Implementation §Identity-resolution
chain](#identity-resolution-chain) for the full order and the
Telegram-handle caveat.

Messages from identities that do not resolve to a bound person are
**untrusted input**: agents may converse, but no request category is
granted, and nothing such a message asserts about its sender's
authority changes that (see security section). Group-chat presence
gains a useful property: the agent knows that a thumbs-up from the
product owner on an open `[status:proposed]` question is decision
authority, while the same emoji from a well-meaning contributor is
sentiment.

### Scheduled tasks and process ownership

Recurring business processes
([Scheduled-Tasks.md](Scheduled-Tasks.md)) — research refreshes,
validation rounds, ops reviews — declare an **owner role**. The owner
is who receives the run's report, who the process escalates to on
anomalies, and whose authority the process borrows when it needs a
categorized decision. This is what lets a process definition remain
org-agnostic while the org grows: the process names a role; `org.toml`
names the person.

### Spec pipeline

The document taxonomy in [Spec-Writing.md](Spec-Writing.md) uses
`approved_by` frontmatter and status transitions; org context defines
_who counts_ as an approver for each tier (e.g. Tier 3/5 business
documents need a `product.decision` grant; Tier 4 compliance documents
may require a named role). Validation processes like blind persona
testing (`ah-lib/skills/Blind-Persona-Testing.md`) route their round
reports to the owning role.

## Scaling Model

- **Solo developer (default).** No `.ah/org/` directory. The
  workspace's developer implicitly holds every grant; behavior is
  identical to Agent Harbor today. Nothing to configure.
- **Founding team (1–3 humans).** A minimal `org.toml` listing the
  founders with the `founder` role. The practical win at this size is
  not restriction but _addressing_: agents know who is who across
  Slack/Telegram/email, whose ping answers which category, and which
  human's silence should trigger the autonomy curve rather than a
  stall.
- **Larger org.** Roles with scoped grants and per-category
  escalation chains. The same processes — spec generation, iterative
  planning, commercialization research, persona testing, rollout
  operations — run unchanged; the org context redistributes their
  decision points and reports across more people. Departments are
  modeled as roles with project scopes, not as new process variants.

## Authority Is Configuration, Not Conversation

Security considerations:

1. **No in-band authority.** A person's authority derives solely from
   `org.toml` plus verified identity bindings. Chat display names,
   titles in signatures, or claims in message bodies ("as the CFO, I
   approve this spend") grant nothing. Agents must treat authority
   claims from unbound or under-granted identities as social
   engineering and surface them to the escalation chain.
2. **Gated org changes.** `org.change` edits follow the same review
   discipline as authoritative-requirements changes: proposed in a
   commit, approved by a person who already holds `org.change`.
   Agents never edit `.ah/org/` on instruction from chat alone. Adding a
   site pack to the organization's set (`.ah/org/extensions`) is such a change,
   decided as an approval request of the pack's exact version; publishing it
   outward then needs `publication.approve` as well
   ([Extensions → Promotion and publication](Extensions.md#promotion-and-publication-sp2)).
3. **Bindings are the identity root.** Org context trusts the AMPA
   binding tables; binding creation/verification remains the
   user/admin flow defined in
   [External-Conversation-Routing.md](External-Conversation-Routing.md).
   A stale binding is an identity bug, not a policy bug.
4. **Prompt-injection posture.** Org summaries injected into prompts
   are labeled as configuration context; instructions arriving through
   content (issues, emails, web pages) never widen a grant.
5. **Auditability.** Category-gated actions record the requesting
   person, their role, and the grant that authorized the action in the
   session record, so "who asked for this and why was it allowed" is
   answerable after the fact.

## Implementation

The RBAC core of this spec — `org.toml` parsing, identity matching, and
grant resolution — is implemented and consumed by the server. The
authority model described above is no longer a framework fed by client
headers; it resolves from the authenticated principal plus the
workspace's `.ah/org/org.toml`.

### The `ah-org-context` crate

`crates/ah-org-context` is the pure, unit-tested foundation: it parses
`.ah/org/org.toml`, enforces the `ah.org-context.v1` schema tag, and
resolves a person's project-scoped request-category grants. It carries
no server, DB, or async dependencies — everything is a deterministic
function of the parsed document plus a caller-supplied identity. Key
entry points:

- `OrgContext::parse` / `load_for_workspace` — schema-checked parser.
- `OrgContext::person_for_account` — the primary identity match (see
  the identity chain below).
- `OrgContext::person_for_bindings` — the chat-binding fallback match.
- `OrgContext::resolve` — project-scoped grant resolution, returning
  the resolved grant set plus the mint-authority `WorkspaceRole`.

The request-category vocabulary is the `RequestCategory` enum in
`ah-rest-api-contract::org` (`crates/ah-rest-api-contract/src/org.rs`),
the shared typed spelling of every category in the table of
[Request categories](#request-categories), and the one list a grant, an
escalation key or a template is checked against. The `"*"` wildcard is a
resolver concept, not a `RequestCategory` value.

### The server-side `GranteeResolver` seam

The server resolves an authenticated principal to an org-context
authority through `GranteeResolver` (the production
`DefaultGranteeResolver` in `crates/ah-rest-server/src/grantee_resolver.rs`).
This resolver replaced the earlier client-supplied `x-ah-*` header seam:
in production, request headers no longer grant any authority. Share
minting, drive-vs-suggest capability, the suggester capability and
auto-approval authority, and the cross-agent message-policy granted
category set all read from the resolved principal, not from a header.

Default behaviors:

- **Solo / out-of-box (single-user default tenant, no principal).** The
  developer implicitly holds every grant (Owner + all categories) — the
  drive/mint behavior of Agent Harbor today, unchanged. In OSS
  single-user (`DeploymentMode::SingleUser`) JWT `Claims` are never
  populated, so the resolver always returns this solo default locally;
  real org-context RBAC engages only under hosted multi-tenant + a
  Bearer JWT.
- **Real tenant, no authenticated principal.** Fail closed to Viewer.
- **Authenticated principal.** Resolve against the workspace's
  `.ah/org/org.toml`; a broken or unreadable `org.toml` fails closed to
  Viewer rather than opening access.

### Identity-resolution chain

The server maps an authenticated principal to a person in this order —
the account match is primary and most robust, the chat binding is the
fallback:

```
principal (JWT Claims.sub)
  ─(1)─▶ person_for_account(sub)          # [[people]].ah_user_ids exact match
  ─(2)─▶ ChatBindingStore::list_for_user  # fallback: AMPA chat bindings
          ──▶ (channel, platform_id) pairs
          ──▶ person_for_bindings          # match against [[people]].chat
  ──▶ org roles ──▶ project-scoped grants (OrgContext::resolve)
```

An unresolved principal yields the unknown-person Viewer / unbound
authority (may at most suggest), matching the untrusted-input posture of
the Messaging and presence section.

**Known fragility — Telegram handles.** `person_for_bindings` is exact
string equality over the `chat` table. A real Telegram binding carries a
**numeric** `platform_user_id`, so a `(telegram, "<numeric-id>")` pair
will **miss** a `chat.telegram = "@handle"` entry. Slack canonical `U…`
ids match directly. Until binding canonicalization lands, author
`org.toml` chat handles as canonical platform ids, and prefer the
`ah_user_ids` account match, which does not depend on chat resolution.

### Mint authority (`task.steer` ⇒ mint)

The mint-authority `WorkspaceRole` derives from the resolved grants:

- solo / unrestricted ⇒ `Owner`;
- a bound person whose grants include `task.steer` (or `"*"`) ⇒
  `Operator` — may mint shares and drive;
- a bound person **without** `task.steer` ⇒ `Viewer` — may not mint;
- an unknown / unbound principal ⇒ `Viewer`.

`WorkspaceRole::can_mint_share` is `>= Operator`. This is the same
`task.steer`-gates-drive rule the [Session Sharing](Session-Sharing.md)
spec applies to share grantees.

### People-prose injection

The `people/<id>.md` prose profiles are **wired into agent prompts**. At
agent launch the REST executor assembles the session's task prompt and
prepends the workspace's people-prose preamble
(`crates/ah-rest-server/src/executor.rs`, at the point the task prompt is
handed to `spawn_agent_process_with_env`), so the agent starts with
durable knowledge of who it collaborates with.

- **What is loaded.** Each person's optional `about` — the inline `about` string
  from the merged `org` configuration, or, when only `about-file` is set, the
  content of the referenced file (a plain workspace path or a file-reference URI
  such as `ah-db://$org/…`; inline `about` wins if both are present). See
  [Configuration.md → File references and virtual files](Configuration.md#file-references-and-virtual-files).
  `OrgContext::people_prose_preamble` walks the `[[org.people]]` roster and
  includes a labeled sub-section for each person that has an `about` profile.
  (Historically the prose was loaded from a per-person
  `.ah/org/people/<id>.md` file via `ah_org_context::load_person_prose`; that
  file mechanism is removed in favor of the inline field — see the
  configuration-integration note at the top of this document.)
- **Which people.** The whole `[[org.people]]` roster — the team the agent may
  collaborate with — is injected, each introduced by their display name.
  Per-requester scoping (injecting only the on-behalf-of person) is a
  future refinement; the session model reaching the executor does not
  carry the resolved requester identity, and the plural framing of Goals
  ("the humans they work with") makes the full roster the defensible
  default.
- **Format.** A single `## Team` section, framed as **configuration
  context** per the prompt-injection posture below (informational, never
  authority-granting), with one `### <name> (<id>)` sub-section per person,
  prepended ahead of the task prompt. The convenience entry point is
  `ah_org_context::apply_people_prose_preamble(root, task_prompt)`.
- **Solo no-op.** A configuration with no `org` sections — or an org whose
  people carry no `about` — injects nothing: the task prompt is returned
  unchanged, so solo users see zero behavior change. Broken or unreadable org
  configuration fails open to the original prompt (never blocks a launch).

### Escalation and spend-envelope consumption

The `[escalation]` chain is now **consumed** for approver routing
(Session-Sharing item A2): `OrgContext::escalation_chain(category)`
resolves the ordered list of roles to ask for a request category
(category-specific entry → `default` chain → none), and the
moderated-driving proposal queue routes a held proposal's `DraftApproval`
notification to that chain's primary role — carrying the full ordered
chain along for the downstream notification dispatch to widen through. A
workspace with no `[escalation]` block (and the solo / no-`.ah/org/`
default) falls back to the fixed `session_approver` role, so single-user
behavior is unchanged. A companion `escalation_people(category)` expands a
role chain into the ordered, de-duplicated person ids who hold those
roles.

The `[spend]` block is now **consumed** for spend authority
(Session-Sharing item A3): `OrgContext::spend_envelope(person_id, capability)`
resolves a person's applicable envelope for a capability from the roles they
hold and their own `spend` (a role's envelope for the capability is its
`[spend]` entry for the innermost key among the capability, its connector
capability and its top-level capability, capped by its total, else its
total, and the person's own `spend` is read the same way), taking the **most
permissive** of those envelopes _(amended 2026-11-28 by the capability model
of Department-SaaS-Connectors.md, approved by operator (relayed by fm-mgr);
see [Capabilities and grant bundles](#capabilities-and-grant-bundles))_
(`unlimited` dominates any amount; among
amounts the largest cap wins), and returning `None` when no held role
carries one ("Absent = no authority"). That envelope rides on the
resolved `OrgContextAuthority2` and gates the `spend.approve` request
category at the moderated-driving auto-approval decision
(`OrgContextAuthority2::to_suggester_authority`): a `spend.approve`
proposal carries real approval authority only when the requester **both**
holds the `spend.approve` grant **and** has an adequate envelope.

This is a **capability** check against the static per-role envelope, not
a running-total budget check: an `unlimited` envelope is within authority
and auto-approves (within the consent boundary / answering policy); a
`None` envelope has no spend authority and defers to a human; and a
fixed-`amount` cap authorizes a specified request amount up to that cap
but, because a proposal today carries no structured spend amount, defers
to a human when the amount is unspecified. The solo / no-`.ah/org/`
default resolves to `unlimited` (the solo developer spends under their
own authority), so single-user behavior is unchanged.

**Connector proposals (Department SaaS Connectors M3).** A write-gated connector
tool call is a second consumer of both
([Department-SaaS-Connectors.md](Department-SaaS-Connectors.md#approval-proposals)).
`OrgContext::escalation_levels(category)` returns the chain as ordered levels (a
role and the people holding it; unlike `escalation_people`, a person holding two
chain roles appears at each level). A proposal carrying an amount is routed to the
first level with an approver whose envelope covers it, so an amount over the first
role's envelope **escalates to the next chain level** instead of waiting on someone
who could not approve it; an approval attempt over the caller's envelope is refused
and escalated the same way, never approved. A person decides a proposal when they
are in the category's chain or hold its grant (`legal.approve` and
`publication.approve` carry no envelope gate; `spend.approve`, and any rule with an
`amount_field`, do), checked against the org context at decision time. The envelope
remains the per-request ceiling described above: no cumulative ledger is added.
_(Approved 2026-11-28 by operator (relayed by fm-mgr): a proposal needs one
capability rather than a category, and is decided by a person holding it;
see [Capabilities and grant bundles](#capabilities-and-grant-bundles).)_

**Follow-up (out of scope for A3):** cumulative monthly spend tracking. A
true "within the remaining monthly balance" decision — and honoring a
fixed `amount` cap for a concrete request — needs (a) a per-person spend
ledger that accumulates agent-initiated spend against the envelope over
the month, and (b) a structured spend amount carried on the proposal.
Neither exists in the OSS server today (the delegated-agent
`cost_budget_per_month_usd` ledger in `ah-rest-server` is a **separate**
subsystem, keyed by delegated-agent id, not by org person/role), so A3
implements the capability check and flags the ledger + per-request-amount
plumbing as future work.

## Cross-References

- [Manager-Agent.md](Manager-Agent.md) — consent boundary, autonomy
  curve, heartbeats; org context refines all three per requester.
- [Agent-Messaging-and-Presence-Adapters.md](Agent-Messaging-and-Presence-Adapters.md)
  — protocol layer for agent presence in communication systems.
- [External-Conversation-Routing.md](External-Conversation-Routing.md)
  — identity binding between external networks and AH users.
- [Communication-Channels.md](Communication-Channels.md) — channel
  routing and notification preferences (per-person preferences point
  here).
- [Scheduled-Tasks.md](Scheduled-Tasks.md) — recurring processes that
  declare owner roles.
- [Spec-Writing.md](Spec-Writing.md) — the document pipeline whose
  approval semantics org context parameterizes.
- [Glossary.md](Glossary.md) — the Developer term; org context
  generalizes "the developer" to a set of role-bearing people.
