---
title: Organizational Context
status: Draft
last_updated: 2026-07-09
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

Org context lives in the workspace at `.ah/org/`:

```
.ah/org/
├── org.toml            # authoritative structure and authority policy
└── people/
    ├── zahary.md       # optional prose profile per person
    └── maria.md
```

- **`org.toml`** is the authoritative, machine-checked part: people,
  roles, bindings, request policies, escalation chains. Changes to it
  are gated like authoritative-requirements changes (see
  [Authority is configuration](#authority-is-configuration-not-conversation)).
- **`people/<id>.md`** holds the prose an agent benefits from when
  interacting with that person: expertise, background,
  communication-style preferences, current focus areas. These files
  are injected into agent prompts the same way persona/preference
  memory is; they are versioned and reviewable, unlike private
  [Agent Memory](Agent-Memory.md).

### `org.toml` schema

```toml
schema = "ah.org-context.v1"

[org]
name = "Metacraft Labs"
# Optional pointer to the org's mission/constraints spec — agents read
# operating constraints (team size, capital posture) from specs, not
# from lore:
constraints_spec = "specs/Company/Operating-Constraints.md"

[[roles]]
id = "founder"
description = "Full authority over all request categories."
grants = ["*"]

[[roles]]
id = "product-owner"
description = "Owns product scope and GTM decisions for assigned projects."
grants = [
  "task.create", "task.steer", "feedback.answer",
  "product.decision", "publication.approve",
]
projects = ["reprobuild", "reproos"]   # scope of the grants

[[roles]]
id = "contributor"
grants = ["task.create", "task.steer", "feedback.answer"]

[[people]]
id = "zahary"
name = "Zahary Karadjov"
roles = ["founder"]
# External identities resolved through AMPA user bindings; listing
# them here lets humans audit the mapping in one place. The binding
# tables remain the runtime source of truth.
chat = { telegram = "@zahary", slack = "U01234567" }

[[people]]
id = "maria"
name = "Maria I."
roles = ["product-owner"]

[escalation]
# Category -> ordered list of roles to ask; first reachable wins.
"product.decision" = ["product-owner", "founder"]
"spend.approve"    = ["founder"]
"publication.approve" = ["product-owner", "founder"]
default            = ["founder"]

[spend]
# Optional per-role spend envelopes for agent-initiated purchases
# (API credits, certifications, ad spend). Absent = no authority.
founder = { monthly_usd = "unlimited" }
product-owner = { monthly_usd = 500 }
```

### Request categories

Categories are the vocabulary shared between org policy and the
Manager Agent's consent machinery
([Manager-Agent.md §Consent boundary](Manager-Agent.md)):

| Category              | Meaning                                                                       |
| --------------------- | ----------------------------------------------------------------------------- |
| `task.create`         | Start new agent work in the workspace                                         |
| `task.steer`          | Send follow-up instructions to running sessions                               |
| `feedback.answer`     | Answer an agent's open feedback request on the developer's behalf             |
| `product.decision`    | Decide open product questions (changes `[status:proposed]` items)             |
| `requirements.change` | Modify authoritative requirements / `:origin: developer` content              |
| `publication.approve` | Approve outward-facing actions (posts, releases, emails, PRs to public repos) |
| `spend.approve`       | Approve agent-initiated spending, within the person's envelope                |
| `org.change`          | Modify `.ah/org/` itself                                                      |

Grants compose with project scope (`projects = [...]` on a role) and
with the workspace's `--auto-answer` configuration: the effective
permission for an inbound instruction is the **intersection** of what
the session's consent boundary allows and what the requesting person's
role grants.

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
   Agents never edit `.ah/org/` on instruction from chat alone.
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
