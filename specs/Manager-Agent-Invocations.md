---
title: Manager Agent Invocations & Prompts
status: Draft
last_updated: 2026-06-30
---

# Manager Agent Invocations & Prompts

## Summary

The Manager Agent is **relatively stateless** ([`Manager-Agent.md`](Manager-Agent.md)): it is
woken in a specific situation, the system assembles the relevant context, and a **prompt
template** tells it what to accomplish. This spec is the **specification** of that mechanism —
it does not contain the prompts themselves. It enumerates every situation the Manager is
invoked in, the **context the system must inject**, the **desired outcome**, and **which
overridable prompt template in `ah-lib/` is used**. The prompt templates are authored
separately as "textual functions" (see [Prompt Templates as Textual Functions](#prompt-templates-as-textual-functions)).

This separation is deliberate: the **spec** (behavior, system fit, context contracts) lives
here in `specs/`; the **prompts** are overridable assets under `ah-lib/agents/manager/` that
ship with the binary and can be replaced via `--ah-lib-overlay` (see `ah-lib/README.md`).

## Goals

- Enumerate **all** Manager invocation situations with their triggers, injected context, and
  desired outcomes.
- For each, name the `ah-lib` prompt template used, and verify **from first principles** that
  the injected context is _sufficient_ for the Manager to achieve the outcome.
- Define the prompt-template conventions (textual functions, template variables, and the
  cache-efficiency layout).

## Non-Goals

- The Manager's decision logic and autonomy model — specified in
  [`Manager-Agent.md`](Manager-Agent.md) §Manager Decision-Making and Autonomy. This spec maps
  those behaviors onto concrete invocations + prompts.
- The communication-channel routing internals — see
  [`External-Conversation-Routing.md`](External-Conversation-Routing.md).

## Prompt Templates as Textual Functions

A Manager prompt template is a **textual function**: a fixed instruction body that tells the
Manager what to accomplish, plus a set of **injected variables** (the "arguments") that the
system fills with the situation's context. Conventions:

- **Templates live in `ah-lib/agents/manager/<Situation>.md`** and are overridable.
- **Variables** use `{{UPPER_SNAKE}}` placeholders, filled by the system from assembled
  context. Each template documents its variables and who computes them.
- **Cache-efficiency layout** (per [`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md)
  §Start-Up Agent Prompt): put **static instruction content first** (identical across
  invocations of that situation → cache hits) and **injected, situation-specific context
  last** (only those tokens are charged at full price). Templates are written prefix-stable:
  the instruction body does not interpolate variables into its middle.
- **The Manager acts through the provided CLI tools** named in the template; the prompt is
  instructions to achieve a goal, not a hard-coded automation.
- **Authoritative requirements are read from files, never injected as content.** The
  [developer](Glossary.md)'s authoritative intent lives in the project's spec files
  (`Authoritative-Requirements.md` and the `:origin: developer` features — see
  [Spec-Writing.md](Spec-Writing.md) §Provenance and [Feature-Catalog.md](Feature-Catalog.md)).
  Templates inject only the project **spec root** (`{{SPEC_ROOT}}`) and instruct the Manager to
  read the authoritative requirements there. This is spec-driven and keeps the goals authoritative
  and versioned. ("developer" = the Agent Harbor user who drives the project; not the end
  users of the software being built.)

## Invocation Situations

| Situation                        | Trigger                                                                                                                            | Prompt template                                                                                               | Desired outcome                                                                                                                             |
| -------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| New-task triage                  | A user creates a new task                                                                                                          | `manager/New-Task-Triage.md` (with the existing `workflows/manager-{transparent,opaque}-mode.md` mode prompt) | Select an execution strategy and kick off the campaign                                                                                      |
| Heartbeat decision               | Scheduled/triggered heartbeat over a running campaign                                                                              | `manager/Heartbeat-Decision.md`                                                                               | Review the implementer and choose + carry out: continue, continue-while-asking-async, answer a blocked question, or make a product decision |
| Answer implementer question      | A session parked on a feedback request (`SessionAwaitingInput`)                                                                    | `manager/Answer-Implementer-Question.md`                                                                      | Decide whether/what to answer within the autonomy/consent boundary; deliver it (or defer to the human)                                      |
| Workspace-pinned channel message | An inbound message on a channel **pinned to one workspace** — a group/room chat, an issue-tracker/PR/MR thread, or an email thread | `manager/Channel-Message.md` (parametric)                                                                     | Interpret intent and act: reply on-channel/thread, adjust the plan, and/or deliver an instruction to the relevant session(s)                |
| Personal-assistant DM            | An inbound **private 1:1 DM** that is **not** pinned to a workspace (the user may reach several)                                   | `manager/Personal-Assistant-Message.md`                                                                       | Disambiguate which workspace/project (ask if needed), then act/dispatch into it                                                             |
| Voice call turn                  | A spoken turn on a live voice call                                                                                                 | (voice live-responder prompt — see [`Voice-Channel.md`](Voice-Channel.md))                                    | Answer briefly in real time; delegate deeper work to background thinking assistants                                                         |
| Feedback recommendation          | Recommendation due (immediately / on UI gesture / after elapsed time)                                                              | `manager/Feedback-Recommendation.md`                                                                          | Conduct heavy web research and record a recommendation for an outstanding question (without acting unless configured)                       |

### New-task triage

- **Injected context.** User prompt; workspace + project summary; user preferences;
  the **authoritative requirements** (read from the project spec files via `{{SPEC_ROOT}}`); relevant specs/memory (Semantic
  Index + Agent Memory); available strategies and CLI commands.
- **Desired outcome.** Choose ONE-OFF / PLANNING / RESEARCH / SPEC_WRITING / CUSTOM and launch
  it (the existing mode prompts encode the strategy menu).
- **Context sufficiency.** Strategy choice needs the task text + project context + the
  strategy menu — all injected. ✔

### Heartbeat decision

- **Injected context.** The implementer agent's **recent messages** (and whether it parked or
  ended its turn); the **current plan/milestone**; the list of **outstanding feedback
  requests** with, for each, **elapsed time since creation** and the **system-computed
  autonomy bias** (`{{AUTONOMY_BIAS}}`) for that request and whether a **recommendation already
  exists**; the **authoritative requirements**; the **instructions inbox**; the available CLI tools.
- **Desired outcome.** Pick an action per [`Manager-Agent.md`](Manager-Agent.md) and carry it
  out (deliver a continue/steer; answer; open an async feedback request and steer; or make a
  product decision) — preferring not to stop progress.
- **Context sufficiency.** The decision needs the implementer's state, the plan, the autonomy
  bias + elapsed time + recommendation state, and the goals — all injected; the action is
  executed via the named CLI tools. ✔

### Answer implementer question

- **Injected context.** The question text + options; the asking agent's surrounding messages;
  the plan; the **autonomy bias** for this request and **elapsed time**; the **recommendation**
  if one exists; authoritative requirements; the consent/safety boundary.
- **Desired outcome.** Decide, within the boundary, whether to answer and with what; deliver
  via [`Session::deliver`](Session-Lifecycle.md) (a Manager continuation → prevented halt) or
  leave it for the human.
- **Context sufficiency.** Answering needs the question + options + the goals/bias + any prior
  recommendation — all injected. If it must research and none exists, the prompt directs it to
  the recommendation procedure first. ✔

### Channel prompts — why one parametric core, not one per platform

[`External-Conversation-Routing.md`](External-Conversation-Routing.md) normalizes everything
**below** the Manager: the dispatcher classifier resolves platform, mention/attention model
(`SlidingWindow` ambient-buffer vs `BoundedThread` full-thread; invoke-on-mention vs
event-driven) and binds the conversation to a tenant/workspace **before** the Manager is
invoked, and the adapter renders outbound messages from the agent's canonical Markdown
(`BodyFormat`). So "which platform" and "was I addressed / how is history shaped" are already
decided. What survives to the prompt is a small set of injectable variables — hence **one
parametric `Channel-Message.md`** covers group chat, issue-tracker/PR threads, and email
(all workspace-pinned). The specs force exactly **two** carve-outs, below.

### Workspace-pinned channel message

- **Injected context.** `{{INBOUND_MESSAGE}}`; `{{CONVERSATION_UNIT}}` (`SlidingWindow` |
  `BoundedThread`) and `{{CONVERSATION_CONTEXT}}` (recent window, or full thread body+comments,
  or email thread); `{{PLATFORM}}`/`{{CHANNEL_TYPE}}` (tone/affordance hint only);
  `{{SENDER_IDENTITY}}` + `{{AUTHORIZATION_SCOPE}}` (resolved RBAC; `deny` short-circuits);
  the pinned `{{TENANT_ID}}`/`{{WORKSPACE_ID}}` + `{{WORKSPACE_PROJECT_SUMMARY}}`;
  `{{RELATED_TASKS_SESSIONS}}` with state; `{{OUTBOUND_AFFORDANCE}}` (reply-in-room |
  post-comment-on-thread | email-reply, + the tool); user preferences; authoritative requirements.
- **Desired outcome.** Interpret intent and act: reply on the channel/thread, adjust the plan,
  append to the instructions inbox, and/or deliver an instruction to the relevant session via
  [`Session::deliver`](Session-Lifecycle.md).
- **Context sufficiency.** Routing is unambiguous (the room/project IS the routing context);
  the prompt has the message, the shaped history, the workspace + sessions, and the outbound
  affordance — all injected. ✔

### Personal-assistant DM

- **Why separate.** A private 1:1 DM is **not** workspace-pinned; per
  [`External-Conversation-Routing.md`](External-Conversation-Routing.md) (personal-assistant
  agent role) this "can't be the same handler" — the Manager may have to **disambiguate which
  workspace** and then dispatch a sub-prompt into it.
- **Injected context.** Everything above, **minus** the single pinned workspace, **plus**
  `{{USER_TENANTS_WORKSPACES}}` (all reachable workspaces + recent activity) and
  `{{PINNED_WORKSPACE}}` (the DM's session-pinned workspace, may be empty), and the
  list-workspaces + dispatch-sub-prompt tools.
- **Desired outcome.** Resolve/ask which workspace, pin it for the DM session, then act or
  dispatch into it.
- **Context sufficiency.** Disambiguation needs the reachable-workspaces list + the (possibly
  empty) pin — both injected; everything else matches the pinned case. ✔

### Voice call turn

- Handled by the **voice live-responder** prompt (its own latency-first contract — brief
  spoken reply, delegate deep work to background thinking assistants), specified in
  [`Voice-Channel.md`](Voice-Channel.md) §Live Responder Prompt Contract and
  [`Manager-Agent.md`](Manager-Agent.md) §Voice Call Mode. It is intentionally **not** the
  text-channel prompt.

### Feedback recommendation

- **Injected context.** The question + options; authoritative requirements; the web-research tools
  and budget; the recommendation timing/config.
- **Desired outcome.** Conduct heavy web research and **record a recommendation** for the
  question (so that, if the Manager later acts, it follows its own recommendation). Does not
  act unless configured to.
- **Context sufficiency.** A recommendation needs the question + goals + research tools — all
  injected. ✔

## Relationship to Other Specs

- [`Manager-Agent.md`](Manager-Agent.md) — the Manager behavior/autonomy spec these
  invocations realize.
- [`Manager-Decision-Making.milestones.org`](../milestones/Manager-Decision-Making.milestones.org) — the
  implementation plan (the prompt templates + the autonomy/recommendation machinery).
- [`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md) — the loop driver that
  wakes the Manager and the cache-efficient prompt layout this spec adopts.
- [`Session-Lifecycle.md`](Session-Lifecycle.md) — `Session::deliver`, the path the Manager
  acts through.
- [`External-Conversation-Routing.md`](External-Conversation-Routing.md) — channel-message
  routing.
- [`Multi-Participant-Sessions.md`](Multi-Participant-Sessions.md) — a Manager
  continuation is delivered as a `Manager` participant (`[from: Manager]`), and the
  resolved `{{SENDER_IDENTITY}}` of an upstream channel message may be relayed through
  as a nested attribution.

## Planned Changes: Server-Initiated Campaigns

☐ A server controller may invoke a Manager/supervisor for a durable condition,
including agents-to-dev promotion. Inject scope, observed revisions, checkpoint,
and completion predicate; resume the existing campaign instead of creating one
per notification. A workspace Coordinator, when enabled, can seed the Manager
by starting it with `--seed-from @coordinator`
([Persistent Agents → Seeding a session](Persistent-Agents.md#seeding-a-session)). See
[Server-Initiated Workflows](Server-Initiated-Workflows.md).

## Planned Changes: Relevant Specs from `ah spec ask`

☐ Fill the New-task triage prompt's `{{RELEVANT_CONTEXT}}` slot — currently always
empty — with the answer of [`ah spec ask`](Spec-Index-Agent.md#ah-spec-ask) for
the task text, through whichever backend configuration selects (the `@spec-index`
session when the `spec-index` practice is effective, the Semantic Index otherwise).
The Manager prompt also instructs the Manager to run `ah spec ask` itself when it
starts work on a task whose scope changed after triage. A failing backend leaves the
slot with an explicit "relevant specs unavailable: <reason>" rather than empty text.
