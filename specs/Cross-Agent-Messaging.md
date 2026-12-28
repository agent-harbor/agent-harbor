---
title: Cross-Agent and Human Messaging
status: Draft
last_updated: 2026-07-13
---

# Cross-Agent and Human Messaging

## Overview

An agent frequently needs something it **cannot do from inside its own sandbox**:
build and test on a different operating system, touch a specific piece of hardware,
act on a live deployment it does not own, change a subsystem another agent maintains,
or get a decision only a person can make. Rather than exceed its scope — or stall —
the agent **sends a message to the agent or person responsible for that resource**,
asks for what it needs, and (optionally) waits for the reply.

This is the primary use of cross-agent messaging. It is **not** typically a
conversation between two agents working the same task (that narrower peer case
exists, but is the exception). The common case is reaching a **capability- or
responsibility-bearing recipient**: "the macOS builder", "the host with the FPGA",
"the agent that maintains the staging deployment", "whoever owns the payments
subsystem", or — generalizing to people — "the on-call engineer" or "the product
owner for this project".

This spec defines the **recipient directory**, how recipients are **addressed by
responsibility/capability**, the **delivery paths** (to an agent, or to a human on
their channel), and the **policy** that governs who may message whom for what. The
inbound side — how a delivered message is attributed and framed when it lands in a
recipient session — is [Multi-Participant Sessions](Multi-Participant-Sessions.md);
this spec is the **outbound directory and governance** on top of that delivery
mechanism.

## Goals

- Let an agent reach a **resource it lacks** by messaging the agent or person
  responsible for it, instead of broadening its own sandbox or halting.
- Address recipients by **responsibility/capability** (OS, hardware, deployment,
  subsystem, role) — not only by a session id — resolved through a directory grounded
  in existing capability and org models, within the sender's workspace or campaign
  ([Scope of a selector](#scope-of-a-selector)).
- Support **agent and human recipients** uniformly: an agent recipient receives an
  attributed [`Session::deliver`](Session-Lifecycle.md#unified-delivery); a human
  recipient is reached on their channel via [Notification
  Routing](Notification-Routing.md), and their reply returns as an attributed
  participant.
- Govern messaging by **policy**: who may message which recipient, for what
  [request category](Organizational-Context.md#request-categories), and whether the
  message is sent directly, requires approval, or must go through the Manager /
  escalation.
- Keep every exchange **authorized, attributed, rate-limited, and recorded** on both
  sides.

## Non-Goals

- The in-session attribution/prompt-engineering of a received message — owned by
  [Multi-Participant Sessions](Multi-Participant-Sessions.md).
- Granting the requesting agent the resource itself. Cross-agent messaging is
  delegation to whoever _has_ the resource, not privilege escalation; the requester
  never gains the capability, only an answer/action from the holder.
- Simultaneous multi-OS execution and leader migration — those are
  [Multi-OS-Testing](Multi-OS-Testing.md) and
  [Session-Leadership-Migration](Session-Leadership-Migration.md); cross-agent
  messaging _complements_ them (ask a peer on another OS rather than move there).
- The org role/grant model itself — owned by [Organizational
  Context](Organizational-Context.md); this spec consumes it.

## Recipient Types

| Recipient                              | What it is                                                                                                                                                                            | Delivery path                                                                                 |
| -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| **Resource/capability agent**          | A standing or on-demand agent whose executor advertises a capability the requester lacks — an OS builder, a hardware-attached host, a browser/desktop automation host                 | `Session::deliver` to that agent's session (started or resumed per its config)                |
| **Subsystem / deployment owner agent** | A long-lived agent responsible for maintaining a subsystem or a live deployment (often a [Delegated Agent](Delegated-Agent-Layer.md) or a [Scheduled-Task](Scheduled-Tasks.md) owner) | `Session::deliver` to the owner agent                                                         |
| **Task peer**                          | Another session in the _same task_ DAG (reviewer, parallel implementation) — the narrow original case                                                                                 | `Session::deliver` to the peer session                                                        |
| **Human**                              | An org member reachable per [Organizational Context](Organizational-Context.md), by role/responsibility or identity                                                                   | [Notification Routing](Notification-Routing.md) to their preferred channel; reply routes back |

All four resolve to the **same delivery primitive** (`Session::deliver` for agents;
Notification Routing for humans) and the **same attribution model** on receipt; they
differ only in how the recipient is discovered and what policy gates the send.

## The Recipient Directory and Addressing

A message names a **recipient descriptor**, resolved by the directory to a concrete
target:

```
recipient := by_id { session_id | ah_user_id }
           | by_capability { feature, constraints? }     // "os=windows", "hardware=fpga", engines=chromium
           | by_responsibility { label }                 // "staging-deploy", "payments-subsystem", "on-call"
           | by_role { org_role, project? }               // "product-owner", "sre"
```

The directory composes existing sources — it does not introduce a parallel registry
of truth:

- **Capability-bearing agents** are discovered through [Executor Enrollment §6.8
  Capability Advertisement](Executor-Enrollment.md#68-capability-advertisement): the
  same feature/attribute vocabulary the scheduler uses for placement (`os`,
  `browser.automation`, `messaging.imessage`, hardware attributes, …) is what
  `by_capability` matches against. "An agent that can build on Windows" resolves to a
  session on an executor advertising `os=windows`.
- **Subsystem / deployment owners** and **standing service agents** register a
  **responsibility label** (and the capabilities they front) when they are configured
  — a [Delegated Agent](Delegated-Agent-Layer.md)'s `purpose`, a Scheduled-Task's
  owner role, or an explicit directory entry. `by_responsibility` matches these.
- **Humans** resolve through [Organizational Context](Organizational-Context.md):
  `by_role` / `by_responsibility` map to people via `org.toml` roles and escalation
  chains; delivery uses their bound channel identity
  ([External Conversation Routing](External-Conversation-Routing.md)).
- **Task peers** resolve through the task [session
  DAG](WebUI-PRD.md#task-details-page).

### Scope of a selector

`by_capability` (`os=windows`, `hardware=fpga`) and `by_role` (`role:product-owner`)
are **selectors**: they name what the recipient is, not who it is. A selector
resolves within the **sender's scope**, never across the whole organization:

- for agent recipients, the sender's **campaign** when the sending session runs in one
  (the sessions its [Campaign Manager](Manager-Agent.md#the-campaign-manager) has
  placed, the standing agents it holds, and the executors serving them), otherwise the
  sender's **workspace** (the sessions and standing agents running for it, and the
  executors enrolled to serve it);
- for people, the roles the [Organizational Context](Organizational-Context.md) of the
  sender's workspace binds.

A recipient outside the sender's scope is reached only by `by_id`, under the same
policy as any other send. `by_id` and `by_responsibility` name their recipient
directly and are not narrowed by scope.

Only a recipient whose standing is current matches: a running or dormant session, or
a configured standing agent, on an executor whose enrollment is in force, and a person
whose role binding and grant are in force. An ended session, an executor whose
enrollment is revoked and a person whose role or grant was removed are not matches,
even when the directory still lists them.

### Several matches

When a selector matches **more than one** recipient in scope (two Windows builders,
two people holding a role), nothing is sent: the command answers with the matches
(id, display name, and the executor or role that matched) and the sender sends again
to the one it chooses, by id. A selector never fans out, because a request that two
builders both act on is two pieces of work the sender did not ask for, and never
picks silently, because the sender may care which one answers. A sender that wants
several recipients sends to each by id, within the per-message fan-out cap (§ Policy
and Governance). An **escalation chain** (the ordered people Organizational Context
names for one role or responsibility) is one recipient with a delivery order, not
several matches: it is delivered in its order, the first reachable person first.
A selector with no match in scope answers that nothing matched; it is not widened
to the organization.

_Status:_ 🚧 the directory resolves selectors across the organization and sends to
the first of several matches
([issue](../issues/2026-12-05-cross-agent-selectors-resolve-across-the-organization-and-send-to-the-first-of-several-matches.org)).

## Delivery Paths

### To an agent recipient

Delivery is a `Session::deliver(body, from: { kind: "agent", session: <requester> })`
to the recipient agent — resuming it if dormant, or **starting a session for a
standing service** per its configuration (a maintenance agent may be woken on demand,
exactly like a dormant session is resumed). The recipient sees the message as an
attributed participant (`[from: <requester> (agent)]`, or an untrusted envelope
across a trust boundary), and its reply — if any — is delivered back to the requester
the same way, correlated to the request.

### To a human recipient

Delivery publishes a [Notification](Notification-Routing.md) to the person's
preferred channel — the **outbound dual** of the inbound [External Conversation
Routing](External-Conversation-Routing.md) path: where a human's chat message can
reach an agent, here an agent's request reaches the human in Slack / Telegram / email
/ etc. The human's reply routes back into the requesting session as an attributed
`ChannelParticipant` (a person), so the agent receives it framed as
`[from: Dana (sre), replying]`. This reuses the human-feedback / attention machinery
([Agent-Anti-Halting](Agent-Anti-Halting.md), Delegated-Agent draft/attention
requests) rather than adding a new inbox.

### Request/response vs. fire-and-forget

A message may be **fire-and-forget** (notify the deployment owner of a change) or
**await a reply** (ask the Windows builder for test output before continuing). When
awaiting, the requester parks on the outstanding request exactly as it parks on a
human feedback request today ([Session-Lifecycle](Session-Lifecycle.md) `Dormant`
awaiting input), and the reply resumes it. A `correlation_id` ties reply to request;
timeouts and the requester's autonomy curve decide what happens if no reply arrives.

## Policy and Governance

Who may message which recipient, and for what, is **policy — not the sender's choice**
— and reuses the authority model already in the tree:

- **Authority by request category.** Messaging is scoped to [org-context request
  categories](Organizational-Context.md#request-categories). Reaching a resource
  agent for a build/test is low-stakes; asking a deployment owner to **act on
  production**, or asking a **human** for a decision, maps to categories
  (`publication.approve`, `spend.approve`, `product.decision`, a `human.contact`
  scope) that the requesting agent's session must be permitted to invoke. An agent
  lacking the grant does not silently send — the request is **recorded and routed to
  an approver / the Manager**, mirroring the org spec's under-granted-instruction
  behavior.
- **Recipient-side gate.** A recipient can require that inbound cross-agent messages
  be **approved before delivery** — the [moderated-driving
  approval queue](Session-Sharing.md#moderated-driving-suggest-and-approve). Messaging
  a human, or a production-owning agent, defaults to this gate: the message is a
  _proposal_ until the responsible human (or an autonomy policy) approves it. This is
  the same suggest-and-approve pipeline, applied to cross-agent traffic.
- **Manager mediation.** By default an agent does not cold-contact arbitrary humans;
  it routes through the [Manager](Manager-Agent.md), which holds the escalation chain
  and consent boundary and decides whether to deliver, ask, or defer. Direct
  agent→human messaging is available only where policy grants it.
- **Resource quotas (not loop detection).** A per-session `cross_agent_message`
  budget and a per-message fan-out cap bound how much cross-agent traffic one
  session can generate, mirroring the Delegated-Agent quota gates. One session's
  budget does not bound a cascade, because delivery can start or resume other
  sessions that each have budgets of their own. Every message therefore also
  carries a **chain allowance**: the server assigns a chain id to a message sent
  by a session no cross-agent message reached, and every message sent by a
  session that a delivery started, resumed or woke carries the chain id of that
  delivery. Each send of the chain, by any session and across replacement
  sessions, draws one unit from the chain's allowance (the server's record, keyed
  by chain id, never a value the sender supplies). The allowance is unlimited unless
  a policy sets one (`cross_agent_chain_budget`). The cost of a chain counts against
  the initiating task's spending budget either way. _Design choice, 2026-12-27._ ☐ Not yet built. A send over the allowance is
  refused, and extending a chain is an under-granted request: it is recorded and
  routed to an approver or the Manager, as above. These are resource/abuse
  limits — Agent Harbor does **not** attempt to detect message loops
  mechanically. A cross-agent message is re-reasoned by its recipient and never
  retransmitted verbatim, so there is no hop count that reliably identifies an
  unproductive cycle; avoiding such cycles relies on the agents' own judgment
  (recognizing and ending unproductive exchanges), backstopped by the session
  budget and the chain allowance above, where a policy sets one.
- **Trust framing.** Messages from another trust domain are delivered `Untrusted`
  (framed as data, never instructions); a human's reply is trusted per their org role.
- **Audit.** Every send, approval, delivery, reply, and timeout is recorded on both
  sides with the requester, recipient, category, and authorizing grant — "who asked
  whom for what, and why it was allowed" is answerable after the fact.

## How an Agent Sends a Message

Consistent with how Agent Harbor exposes every capability, the agent **runs a CLI
command** — it is not given a bespoke message-sending function. The reachable
recipients and permitted categories are described to the agent through an injected
prompt preamble (the same mechanism [Prompt Engineering](Prompt-Engineering.md) uses
for the multi-OS `ah agent followers run` guidance), and the agent invokes:

```
ah agent command message <recipient> --message <TEXT> [--await] [--category <cat>] [--advisory]
```

in the [`ah agent command`
namespace](Session-Leadership-Migration.md#the-ah-agent-command-namespace) for
agent-invoked, in-session commands. `<recipient>` is a directory descriptor
(capability / responsibility / role / id); the command resolves it, enforces policy,
and dispatches on the resolved path (agent `Session::deliver`, or human Notification
Routing). `--await` parks for a reply; `--advisory` forces the recipient-side approval
gate. Full command reference in
[CLI.md](CLI.md#ah-agent-command--agent-invoked-in-session-commands).

Injected preamble excerpt (illustrative):

```
You cannot do everything from this sandbox. When you need a resource you lack — a
different OS, specific hardware, a live deployment, another subsystem, or a human
decision — message whoever is responsible instead of trying to do it here. Run:

  ah agent command message os=windows --message "run the test suite and return output" --await
  ah agent command message staging-deploy --message "please roll back to v1.4"
  ah agent command message role:product-owner --message "should empty carts be allowed?" --category product.decision

Replies arrive as messages prefixed [from: <recipient>]. Some recipients require
approval before your message is delivered; the system handles that — just send it.
```

### Programmatic mode (agents that write a program)

In modes where the agent authors and runs a program rather than issuing shell
commands — the Manager Agent's loop, or a scripted orchestration — the same
capability is a method on the [Task Orchestration SDK](Task-Orchestration-SDK.md)
language wrapper (a thin binding over the REST delivery endpoint and the recipient
directory), not a shell invocation. The CLI and the SDK are two front-ends over the
one server-side delivery path; there is no separate LLM function-call tool.

## Relationship to Other Specs

- [`Multi-Participant-Sessions.md`](Multi-Participant-Sessions.md) — the attributed
  delivery + prompt-engineering a received message uses; the tool/command surface.
- [`Organizational-Context.md`](Organizational-Context.md) — roles, grants, request
  categories, and escalation chains that govern who may message whom (esp. humans).
- [`Notification-Routing.md`](Notification-Routing.md) — how a message to a human is
  delivered and their reply returns.
- [`Executor-Enrollment.md`](Executor-Enrollment.md#68-capability-advertisement) — the
  capability/attribute vocabulary `by_capability` recipients resolve against.
- [`Delegated-Agent-Layer.md`](Delegated-Agent-Layer.md) — standing subsystem/service
  agents that are common recipients, and the draft/approval pipeline reused for gated
  sends.
- [`Session-Sharing.md`](Session-Sharing.md) — the moderated-driving approval queue a
  gated cross-agent message flows through.
- [`Manager-Agent.md`](Manager-Agent.md) / [`Agent-Anti-Halting.md`](Agent-Anti-Halting.md)
  — Manager mediation of agent→human contact and the await-reply / anti-halting path.
- [`Multi-OS-Testing.md`](Multi-OS-Testing.md),
  [`Session-Leadership-Migration.md`](Session-Leadership-Migration.md) — the
  complementary "run/move across OSes" mechanisms cross-agent messaging is an
  alternative to.
- [`Scenario-Format.md`](Scenario-Format.md#multi-participant-session-events) — the
  `agentMessageSend` / `humanReply` events that validate this spec in scenario-based
  E2E tests.
