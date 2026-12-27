---
title: Manager Agent Invocations & Prompts
status: Draft
last_updated: 2026-11-26
---

# Manager Agent Invocations & Prompts

## Summary

The Manager Agent keeps its state in files ([`Manager-Agent.md` → Memory Layers](Manager-Agent.md#memory-layers)): it is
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
- **☐ Spawn-from-journal execution (`FM-AREQ25`, `FM-AREQ26`; operator decision, 2026-11-13,
  replacing "Fork-from-Main-Manager execution").** Every invocation situation below spawns a
  fresh Manager session whose seed holds the three file groups in the workspace root
  repository, in a fixed order with the journal last and new entries appended, so each spawn
  reads the previous spawn's prefix from the prompt cache
  ([Manager-Agent.md → The seed](Manager-Agent.md#the-seed-fixed-order-append-only);
  [Three-Part Context](Manager-Agent.md#the-managers-three-part-context-live-monitor-deltas-and-zero-compaction-rollover)):
  **(1) The Workspace Index** (`workspace-index-path`, default `.ah/workspace-index.md`),
  **(2) The Manager Behavior Files** (`AGENTS.md`, `.ah/manager/*.md`, `.ah/autonomy.md`), and
  **(3) The Manager Journal** (`manager-journal-dir`, injected into templates as
  `{{MANAGER_JOURNAL_DIR}}`, defaulting to `.ah/manager-journal`). Each spawned session
  enforces two rules:
  1. **Read before deciding**: The session MUST read all relevant spec files discovered in the
     Workspace Index and all relevant files, commits, milestones, or issues referenced in the
     Manager Journal before deciding or answering.
  2. **Manager Journal exit contract**: When the session takes an action, makes a decision, or
     resolves a blocker, it records at most 1–2 short (2–6 line), pointer-rich Org-mode entries
     in `{{MANAGER_JOURNAL_DIR}}/<YYYY>/<MM>/<YYYY-MM-DDTHH-MM-SSZ>-<slug>.org` (validated by
     `ah lint`), which the next spawn's seed carries, while its intermediate tool calls stay
     in its own history. _Approved 2026-12-20 by ZK (FM27 journal volume and distillation verdict; q-20261220T225628-ed621d)._
     It writes no entry for what a commit message already records, since the commit reaches
     the next session as a commit delta; an entry carries what no commit does: a decision, a
     state transition, a hand-off.

## Invocation Situations

| Situation                           | Trigger                                                                                                                                                                           | Prompt template                                                                                               | Desired outcome                                                                                                                                                                                   |
| ----------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| New-task triage                     | A user creates a new task                                                                                                                                                         | `manager/New-Task-Triage.md` (with the existing `workflows/manager-{transparent,opaque}-mode.md` mode prompt) | Select an execution strategy and kick off the campaign                                                                                                                                            |
| Heartbeat decision                  | Scheduled/triggered heartbeat over a running campaign                                                                                                                             | `manager/Heartbeat-Decision.md`                                                                               | Review the implementer and choose + carry out an action per `Manager-Agent.md` § The decision the Manager is asked to make                                                                        |
| Answer implementer question         | A session parked on a feedback request (`SessionAwaitingInput`)                                                                                                                   | `manager/Answer-Implementer-Question.md`                                                                      | Answer it, reframe it for the operator, or pass it on, within the autonomy/consent boundary (FM-AREQ55)                                                                                           |
| Workspace-pinned channel message    | An inbound message on a channel **pinned to one workspace** — a group/room chat, an issue-tracker/PR/MR thread, or an email thread                                                | `manager/Channel-Message.md` (parametric)                                                                     | Interpret intent and act: reply on-channel/thread, adjust the plan, and/or deliver an instruction to the relevant session(s)                                                                      |
| Personal-assistant DM               | An inbound **private 1:1 DM** that is **not** pinned to a workspace (the user may reach several)                                                                                  | `manager/Personal-Assistant-Message.md`                                                                       | Disambiguate which workspace/project (ask if needed), then act/dispatch into it                                                                                                                   |
| Voice call turn                     | A spoken turn on a live voice call                                                                                                                                                | (voice live-responder prompt — see [`Voice-Channel.md`](Voice-Channel.md))                                    | Answer briefly in real time; delegate deeper work to background thinking assistants                                                                                                               |
| Call request                        | The Manager (or a session) needs the user on one situation                                                                                                                        | (Manager prompt — see [`Voice-Channel.md`](Voice-Channel.md) §The Prepared Call)                              | Write the call brief, publish the call request                                                                                                                                                    |
| Urgent call decision                | An `UrgentCallProposal`, or the Manager's own finding of an urgent reason                                                                                                         | (Manager prompt — see [`Voice-Channel.md`](Voice-Channel.md) §Urgent Calls)                                   | Check the reason and the budget, write the brief with Why now, place the call or downgrade it to a request                                                                                        |
| Feedback recommendation             | Recommendation due (immediately / on UI gesture / after elapsed time)                                                                                                             | `manager/Feedback-Recommendation.md`                                                                          | Conduct heavy web research and record a recommendation for an outstanding question (without acting unless configured)                                                                             |
| ☐ Draft answer                      | A waiting item reaches `time-to-prepare-draft` with no answer ([answering timeline](Agent-Question-Automation.md#the-answering-timeline))                                         | `manager/Draft-Answer.md`                                                                                     | Record a proposal (the draft answer) for one-click Send draft, and reframe or pass on the question (FM-AREQ55); deliver nothing                                                                   |
| ☐ Summary refresh                   | The operator is about to see an item whose session they have not recently interacted with, and its summary is stale                                                               | `manager/Refresh-Executive-Summary.md`                                                                        | Bring the plan's `:executive_summary:` (or the session's summary) up to date from the record                                                                                                      |
| ☐ Turn executive summary            | A turn that needs the user parks while the user's GUI style is Executive ([Executive-Turn-Summary.md → ETS-AREQ4](Executive-Turn-Summary.md#ets-areq4-when-the-manager-is-asked)) | `manager/Write-Executive-Turn-Summary.md`                                                                     | Publish a responsive HTML executive summary of the turn, written for the reader hints, and record whether the plan's `:executive_summary:` was reused                                             |
| ☐ Initiative intake                 | The operator asks the fleet manager for new work                                                                                                                                  | `manager/Initiative-Intake.md`                                                                                | Start the initiative pipeline: a spec-writing session on a branch, the approval request, later the plan and the campaign manager                                                                  |
| ☐ Fleet wake                        | The fleet manager's unread feed events, capacity signals, account events or halts, batched ([Triggers](Manager-Agent.md#triggers))                                                | `manager/Fleet-Wake.md`                                                                                       | Act on what changed: interventions on conflicting work, fix tasks, more work where there is room, reassignments, a report to the operator                                                         |
| ☐ Operator message distillation     | Immediately after any developer/operator message turn (`FM-AREQ28`)                                                                                                               | `manager/Distill-Operator-Message.md`                                                                         | Fork the Manager session to evaluate whether the message states durable `AREQs`, Manager behavior rules, or rare host-specific memory; commit each edit and end with a verdict for the Manager    |
| ☐ Conversation kick-off             | An operator message in a Manager conversation whose live fork cannot take it (`FM-AREQ27`, `FM-AREQ47`)                                                                           | `manager/Conversation-Kickoff.md`                                                                             | Continue the named conversation from the latest journal, reading its history as needed                                                                                                            |
| ☐ Conversation summary              | A settled conversation is about to be hidden and `manager.conversation-summarize-on-expiry` is on (`FM-AREQ48`)                                                                   | `manager/Summarize-Conversation.md`                                                                           | Write the conversation's summary and a journal entry pointing to it                                                                                                                               |
| ☐ Stale conversation resumption     | The operator resumes a Manager conversation after the stickiness window or after a canonical Manager rollover (`FM-AREQ27`)                                                       | `manager/Resume-Stale-Conversation.md` (or header prepended to the channel/chat template)                     | Fork the latest canonical Manager state with a reference and tail excerpt of the old conversation so the thread acts on current workspace state                                                   |
| ☐ Executive / CEO trajectory review | A scheduled graph workflow or external signal batch wakes `@fleet-manager` in executive mode (`FM-AREQ31`)                                                                        | `manager/Executive-Trajectory-Review.md`                                                                      | Judge external events (user feedback, issues, news) against internal development trajectory (Manager Journal, milestones); commit strategy/spec/milestone updates and rewind invalidated branches |

### New-task triage

- **Injected context.** User prompt; workspace + project summary; user preferences;
  the **authoritative requirements** (read from the project spec files via `{{SPEC_ROOT}}`); relevant specs and journal entries (the seed's
  Workspace Index and Manager Journal, with Semantic Index search on demand); available strategies and CLI commands.
- **Desired outcome.** Choose ONE-OFF / PLANNING / RESEARCH / SPEC_WRITING / CUSTOM and launch
  it (the existing mode prompts encode the strategy menu).
- **Context sufficiency.** Strategy choice needs the task text + project context + the
  strategy menu — all injected. ✔

### Heartbeat decision

- **Injected context.** The implementer agent's **recent messages** (and whether it parked or
  ended its turn); the campaign's **lifecycle state** (running, paused, cancelled, finished or
  failed); the **current plan/milestone**; the list of **outstanding feedback
  requests** with, for each, **elapsed time since creation** and the **system-computed
  autonomy bias** (`{{AUTONOMY_BIAS}}`) for that request and whether a **recommendation already
  exists**; the live self-adjusting autonomy telemetry (`{{OPERATOR_RESPONSE_LATENCY}}` and
  `{{CONCURRENT_USER_SESSIONS}}`, interpreted against `.ah/autonomy.md` or
  `ah-lib/roles/default-autonomy.md`, `FM-AREQ30`); the **authoritative requirements**; the
  **instructions inbox**; the available CLI tools.
- **Desired outcome.** First read all relevant specs identified in the in-prefix Workspace
  Index and any related entries/artifacts in the Manager Journal (`FM-AREQ26`), then pick an
  action per [`Manager-Agent.md`](Manager-Agent.md) and carry it out (deliver a continue/steer;
  answer; open an async feedback request and steer; make a product decision; leave it waiting;
  or rewind an invalidated session with `ah session rewind`) — preferring not to stop progress — and write a
  short entry to `.ah/manager-journal/` when a decision or state transition occurred.
- **Context sufficiency.** The decision needs the implementer's state, the plan, the autonomy
  bias + operator response latency + concurrent session count + elapsed time + recommendation
  state, and the goals — all present in the cached prefix or injected; the action is executed
  via the named CLI tools. ✔

### Answer implementer question

- **Injected context.** The question text + options; the asking agent's surrounding messages;
  the plan; the **autonomy bias** for this request, **elapsed time**,
  `{{OPERATOR_RESPONSE_LATENCY}}`, and `{{CONCURRENT_USER_SESSIONS}}` (`FM-AREQ30`); the
  **recommendation** if one exists; authoritative requirements; the consent/safety boundary.
- **Desired outcome.** First read every relevant spec file from the Workspace Index and any
  relevant artifacts referenced in the Manager Journal (`FM-AREQ26`) to check whether the specs
  or prior fleet decisions already settle the question; then decide, within the boundary and
  self-adjusting autonomy posture, which action of FM-AREQ55 to take: answer it, delivered
  via [`Session::deliver`](Session-Lifecycle.md) (a Manager continuation → prevented halt)
  with its spec quotes and the sources it read; reframe it as a feedback request carrying
  only the specs' gaps, each option's implications, links and citations; or pass it on to
  the operator as the sub-agent's own, with an optional note. It researches online when
  the answer turns on facts outside the workspace. It may record the action in
  `.ah/manager-journal/`, as the journal's guidelines say.
- **Context sufficiency.** Answering needs the question + options + the in-prefix Workspace
  Index and Manager Journal + the goals/bias/operator-bandwidth signals + any prior
  recommendation — all present or injected. If it must research and none exists, the prompt
  directs it to the recommendation procedure first. ✔

### The evaluation prompt

☐ Not built yet. The evaluation scheduler
([Manager-Agent.md → The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler))
evaluates a waiting item with the two invocations above: a heartbeat decision for an ended turn,
and an implementer question for a question. Its prompt tells the Manager the following
(operator decision, 2026-11-12):

- **No stalling.** Every tool the Manager runs, runs with an appropriate timeout. The scheduler
  waits for its reply only for `manager.claim-lifetime` and then cancels the evaluation.
- **It may ask the operator instead, or as well.** The Manager may reframe the question for the
  operator and own it until either is answered, or pass it on as the asking agent's own
  ([Manager-Agent.md → FM-AREQ55](Manager-Agent.md#fm-areq55-the-manager-answers-reframes-or-passes-on-a-sub-agents-question-as-the-answering-modes-allow)),
  or ask the operator any number of additional questions. Those questions go to the
  operator's inbox. When the operator answers them, the Manager uses that input to answer the
  question in the original session.
- **What it weighs.**
  - The configured autonomy bias (`{{AUTONOMY_BIAS}}`;
    [Manager-Agent.md → Autonomy bias](Manager-Agent.md#autonomy-bias)).
  - The model of the developer's time: many concurrent sessions mean a busy developer, which
    argues for more autonomy (`{{CONCURRENT_USER_SESSIONS}}`, `FM-AREQ30`;
    [Manager-Agent.md → Self-Adjusting Autonomy](Manager-Agent.md#self-adjusting-autonomy--the-workspace-autonomy-document-ahautonomymd)).
  - The operator's profile: their technical depth, and which kinds of questions they prefer to
    answer and which they would rather not
    ([Agent-Memory.md → Preferences](Agent-Memory.md#preferences-preferencesmd)).
- **Detailed context with each decision.** Whatever the Manager puts to the operator carries the
  context the operator needs, at the depth the operator's memory of the session calls for: a
  session the operator was in recently needs little, one they have not touched for a while needs
  more ([Inbox-Prioritization.md → The Operator's Memory of a Session](Inbox-Prioritization.md#the-operators-memory-of-a-session)).
- **The stakes, as a situation** (operator, 2026-11-30). The context names the personas or
  software components involved and shows what each option does to them.
- **The full power of Agent Harbor's feedback collection.** To frame a decision the Manager may
  use related specs, implementation files, screenshots, videos and mockups, and it may build
  interactive material: **HTML pages and rich forms** that the operator answers in place
  ([Agent-Feedback.md](Agent-Feedback.md): the `custom_form` type and rich attachments of
  [Feedback types](Agent-Feedback.md#feedback-types), [Derived mockups](Agent-Feedback.md#derived-mockups)
  and [Captured screens](Agent-Feedback.md#captured-screens)). The operator's clarification: this
  means the advanced mechanisms Agent Harbor already has for collecting feedback, not only links
  to specs, files, screenshots or videos. The Manager presents a decision through them whenever
  that saves the operator time, above all where the models of the operator's workload and memory
  say it is needed.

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
  `{{USER_TENANTS_WORKSPACES}}` (all reachable workspaces, each with its spec root and recent
  activity) and `{{PINNED_WORKSPACE}}` (the DM's session-pinned workspace, may be empty), and
  the list-workspaces + dispatch-sub-prompt tools. `{{SPEC_ROOT}}` is the pinned workspace's
  spec root, empty when none is pinned; the Manager reads the authoritative requirements of the
  workspace it acts in. The reachable set is loaded on every inbound, and a pin counts only
  while its workspace is in it.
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

### ☐ Draft answer

- **Where it runs.** In the Manager's event fork (FM-AREQ25), which takes the campaign's
  context from the journal and the specs (approved 2026-11-27 by ZK (ah-manager-questions q2), removing `manager.drafter`).
- **Injected context.** The waiting item (question and options, or the ended turn's
  last message, or the feedback request); the asking session's
  `ah session status`; its plan path and milestone; `{{SPEC_ROOT}}` with the
  instruction to read the specs the question touches; the operator's recent
  answers to the same session; the autonomy bias; any recommendation already
  recorded.
- **Desired outcome.** One proposal: the chosen option or the text, a one-paragraph
  rationale that cites the spec passage or record it rests on, and a confidence
  (`settled-by-spec` | `judgment` | `needs-operator`), recorded on the item and never
  delivered by this invocation. With it, the fork reframes the question or passes it on
  ([Manager-Agent.md → FM-AREQ55](Manager-Agent.md#fm-areq55-the-manager-answers-reframes-or-passes-on-a-sub-agents-question-as-the-answering-modes-allow)).
- **Context sufficiency.** The fork reads the plan, the journal and the specs rather
  than guess; a question they do not settle is drafted with `needs-operator`. ✔

### ☐ Summary refresh

- **Injected context.** The session's `ah session status`; its plan path and the
  current `:executive_summary:` with the time it was last changed; the events since
  then (milestone transitions, commits, questions).
- **Desired outcome.** A new `:executive_summary:` written to the plan, under the
  ~120-character rule of [Milestones-Files.md](Milestones-Files.md#document-level-properties),
  or, for a session without a plan, the session's stored summary
  ([CLI/session.md → ah session status](CLI/session.md#ah-session-status)).
  Run as the maintenance turn of
  [Inbox Prioritization → Keeping the cache warm](Inbox-Prioritization.md#keeping-the-cache-warm-experimental)
  when the session's cache is warm, otherwise in a fork of its campaign manager.
- **Context sufficiency.** The summary restates records; everything it needs is
  injected. ✔

### ☐ Turn executive summary

Specified in [Executive-Turn-Summary.md](Executive-Turn-Summary.md)
(operator, 2026-11-23).

- **Where it runs.** Owned by the main manager (the fleet manager); run in
  a short-lived fork of the session's campaign manager when it has one,
  else in a journal-seeded fork of the fleet manager (ETS-AREQ5). When a
  Summary refresh or a Draft answer is due for the same item, they share
  the fork.
- **Injected context.** The turn's Compact rows and last agent message; the
  inbox item's kind, question and options; `ah session status`; the plan
  path, its `:executive_summary:` with the time it last changed and whether
  it is stale; the current milestone; the operator's recent messages to the
  session; `{{READER_HINTS}}` (ETS-AREQ6); the executive kit's reference and
  templates (ETS-AREQ10); the size, cost and latency budgets (ETS-AREQ7,
  ETS-AREQ12).
- **Desired outcome.** One summary published with `ah agent
executive-summary publish` after `ah agent executive-summary check`
  passes, its template chosen by why the turn ended, and the plan-summary
  decision (`reuse` | `adapt` | `context` | `ignored`) recorded with its
  reason (ETS-AREQ11).
- **Context sufficiency.** The lead needs why the turn ended and what is
  needed, both injected; the evidence is in the turn's rows and is read
  further with `ah session` commands; the reader's device and busyness are
  in the hints, and a field the user model lacks is `unknown`, for which the
  writer is told to write phone-first. ✔

### ☐ Initiative intake

- **Injected context.** The operator's request; the workspaces and their plans with
  status and `:manager:`; the specs index answer for the request (`ah spec ask`);
  open initiatives still in specification.
- **Desired outcome.** Either point out an existing initiative or plan that already
  covers the request, or start a spec-writing session on a branch, aliased and
  described after the initiative, with the instruction that nothing lands before
  the operator approves it. Later wakes advance the pipeline: approval → plan →
  campaign manager ([Manager-Agent.md → The fleet manager](Manager-Agent.md#the-fleet-manager)).
- **Context sufficiency.** Duplicate detection needs the existing plans and the
  in-flight initiatives — both injected. ✔

### ☐ Fleet wake

- **Injected context.** The unread [workspace feed](Workspace-Feed.md) events; the
  current [capacity signals](Fleet-Capacity.md); account limit and credential events;
  concluded halts across campaigns; every campaign manager's alias with its plan and
  `ah session status`; the operator's open requests to the fleet manager; live
  operator-bandwidth telemetry (`{{OPERATOR_RESPONSE_LATENCY}}`,
  `{{CONCURRENT_USER_SESSIONS}}`); ☐ (proposed 2026-11-25) the
  [`fleet.away_spare`](Fleet-Balance/Away-Hours.md#the-away-condition-fleetaway_spare)
  event that woke it, if any, with the workspace's away-hours policy
  (`.ah/manager/away-hours.md`) already in the behavior files; ☐ (proposed
  2026-11-26) the
  [`fleet.backlog_low`](Fleet-Balance/Backlog-Remedies.md#the-low-backlog-condition-fleetbacklog_low)
  event that woke it, if any, with the hunting triggers it set up
  (`.ah/manager/issue-hunting.md`).
- **Desired outcome.** Run in a fork of `@fleet-manager` (`FM-AREQ25`). Read any relevant
  specs and referenced files from the Workspace Index and Manager Journal (`FM-AREQ26`), then
  for each change that calls for an action, take the action: a cited intervention between
  campaigns, a `ah session rewind` where a sibling change invalidated a premise (`FM-AREQ31`),
  a fix task for a fleet-wide problem and the notes to the campaigns it affects, more work
  started where there is room and ready work, a reassignment of campaigns between managers, an
  ad-hoc oracle started or retired, or a question to the operator. On
  `fleet.away_spare` `started`, the away-hours policy's work; on `cleared` with
  `operator_returned`, draining it and the morning report
  ([`ah-lib/guides/Away-Hours-Work.md`](../ah-lib/guides/Away-Hours-Work.md)).
  On `fleet.backlog_low` `started`, one Manager conversation with the
  operator (`originEvent.kind: "backlog-low"`) that proposes hunting
  triggers, or changes to the existing ones, and activates none before the
  operator agrees
  ([`ah-lib/guides/Issue-Hunting-Triggers.md`](../ah-lib/guides/Issue-Hunting-Triggers.md)). Write 1–2 short,
  pointer-rich Manager Journal entries summarizing the actions taken, and acknowledge the events.
  No action is a valid outcome and costs one short turn.
- **Context sufficiency.** Every input is a substrate record, present in the cached prefix,
  injected, or reachable with the named CLI; the prompt tells it to delegate deep code/log
  investigation to a sub-fork rather than bloating its own context. ✔

### ☐ Operator message distillation (`Fork-to-Distill`)

- **Where it runs.** A Manager session spawned from the journal seed immediately after an
  operator message turn (`Spawn-to-Distill`, `FM-AREQ28`), reading the seed from the prompt cache.
- **Injected context.** `{{OPERATOR_MESSAGE}}`, its author `{{MESSAGE_AUTHOR}}` (person, role
  and the role's grants per governed project) and `{{CONVERSATION_ID}}`, and
  `{{RECENT_CONVERSATION_TURNS}}`;
  `{{GOVERNED_REPOS}}` and `{{SPEC_ROOT}}`; the workspace Manager behavior paths (`AGENTS.md`,
  `.ah/manager/*.md`, `.ah/autonomy.md`); the current host identifier `{{HOSTNAME}}` and
  `.ah/host-memory/{{HOSTNAME}}.md` path; the distillation governance policy
  (`post-hoc-review` vs. `require-approval`), and, for AREQs, the approval
  policy (`[areq-ledger] approval`), the user's expertise profile
  (`{{EXPERTISE_PROFILE_PATH}}`, default `.ah/memory/expertise.md`) and the org roles, which together decide each
  card's status, provenance and approver
  ([Manager-Agent.md → FM-AREQ50](Manager-Agent.md#fm-areq50-the-approval-policy-decides-which-areqs-land-approved)).
- **Desired outcome.** Evaluate whether the operator's message contains durable statements not
  yet captured in:
  1. **Authoritative Requirements (`AREQs`)** of the involved projects
     (`Authoritative-Requirements.md` or `<NS>-AREQ<n>` in governing specs),
  2. **Manager Agent behavior files** (`AGENTS.md`, `.ah/manager/*.md`, `.ah/autonomy.md`), or
  3. **Host-specific memory** (`.ah/host-memory/{{HOSTNAME}}.md`, strictly for machine-specific
     facts about the current host; never for project or workspace information).
     If none apply, exit immediately with `NO_DISTILLATION_NEEDED`. If updates are needed, read
     the target file, apply the minimal edit as its own commit (or stage a pending approval card
     when `approval = "require-approval"`), and end with the `DISTILLED` verdict, one line per
     edit made or staged: file, AREQ or section, and commit
     ([Manager-Agent.md → Dual Mechanism](Manager-Agent.md#dual-mechanism-system-prompt-guidance--post-message-fork-to-distill-fm-areq28)).
     _Approved 2026-12-20 by ZK (FM27 journal volume and distillation verdict; q-20261220T225628-ed621d)._ The session writes no Manager Journal entry and
     messages no session: its commits reach the Manager as commit deltas
     ([Manager-Agent.md → Commit deltas](Manager-Agent.md#commit-deltas)), and a positive verdict
     becomes a notification to the Manager session serving the conversation. _Approved 2026-12-21 by ZK (FM27 distillation verdict delivery; q-20261220T232342-cf7e44)._
     It is delivered as soon as the distillation finishes, on the agent notification
     channel (`ah agent notifications`), where it may arrive mid-turn. _Manager decision 2026-12-21, open to the operator's veto._
     The server, not the session, publishes it, as the kind `distillation.verdict`. With
     no live serving session, it becomes the first
     notification of the next session that serves the conversation, not part of its kick-off
     ([Manager-Agent.md → Dual Mechanism](Manager-Agent.md#dual-mechanism-system-prompt-guidance--post-message-fork-to-distill-fm-areq28)).
     _Until 2026-12-20 it recorded a short Manager Journal entry citing the file path and
     notified the Manager session (`ah agent command message`)._
- **Context sufficiency.** The session is spawned from the journal seed (Workspace Index,
  behavior files, journal; `FM-AREQ28`), so it holds no conversation of its own: the message,
  its author and grants, and the conversation id arrive injected, and an invocation missing any
  of them is not started. It is given the exact paths for all three destinations. ✔

### ☐ Conversation summary

- **Injected context.** The conversation's id, title, origin, earlier summary, AREQs and turns,
  and the id of the last turn the summary covers.
- **Desired outcome.** A 4–12 line summary (asked, decided, open) of the conversation up to that
  turn. The server stores it only if the conversation is still settled and its last turn is
  still that one; otherwise it discards the summary, and the next settling summarizes again.

### ☐ Stale conversation resumption

- **Where it runs.** When the operator sends a message to a Manager conversation thread that
  has been idle longer than `conversation-stickiness-secs` (or whose parent canonical Manager
  session has since rolled over or accumulated `ah agent notifications` deltas; `FM-AREQ27`).
  _Approved 2026-12-20 by ZK (FM27 journal volume and distillation verdict; q-20261220T225628-ed621d)._ The deltas end stickiness only once they reach
  `conversation-stickiness-journal-tokens`; under that volume the message stays in the
  conversation's session, whose next prompt carries them
  ([Manager-Agent.md → The turn router](Manager-Agent.md#the-turn-router)).
- **Injected context.** Runs as a fresh fork of the **current canonical Manager session** (so
  it holds the latest Workspace Index, Manager Behavior Files, and Manager Journal in its warm
  cache), with `{{PRIOR_SESSION_ID}}`, `{{PRIOR_TRANSCRIPT_PATH}}`, and
  `{{PRIOR_CONVERSATION_TAIL}}` (the last $M$ turns of the old conversation) injected ahead of
  the operator's new message.
- **Desired outcome.** Seamlessly continue the conversation with full awareness of both the
  prior thread (reading earlier turns from `{{PRIOR_TRANSCRIPT_PATH}}` if needed) and the
  latest workspace state.
- **Context sufficiency.** The canonical fork supplies the latest workspace state and warm
  cache; the injected reference and transcript path supply the prior thread history. ✔

### ☐ Executive / CEO trajectory review

- **Where it runs.** Invoked by a [Scheduled Task](Scheduled-Tasks.md) executing a visually
  defined [Graph Workflow](Graph-Workflows.md) (or triggered by an external signal batch) as a
  fork of `@fleet-manager`.
- **Injected context.** `{{EXTERNAL_SIGNALS}}` (new user feedback, issue tracker / support
  inflows, release/telemetry alerts, external/market news digests); the in-prefix Workspace
  Index and Manager Journal; `{{MILESTONE_CAMPAIGN_TRAJECTORIES}}` (velocity, stalled tasks,
  recent completions, capacity bottlenecks); `{{STRATEGY_DIR}}` (`strategy/`, `issues/`,
  `specs/`, `milestones/`).
- **Desired outcome.** Read the referenced specs, issues, and milestone plans (`FM-AREQ26`);
  judge external events against internal development trajectory; and commit auditable Git
  updates: new/re-prioritized issues in `issues/`, strategic memos in `strategy/`, spec/`AREQ`
  proposals, milestone priority updates, or `ah session rewind` / halt commands for work lines
  whose premises were invalidated (`FM-AREQ31`), concluding with a concise Manager Journal entry.
- **Context sufficiency.** Combines external signal feeds with internal Workspace Index,
  Manager Journal, and milestone statuses, and persists all outputs through Git. ✔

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
per notification. A campaign manager may be seeded from a domain oracle with
`--seed-from <SESSION_ID>`, an id or a handle such as `@<name>`
([Persistent Agents → Seeding a session](Persistent-Agents.md#seeding-a-session)):
the alias became the session's handle ([Session-Handles.md](Session-Handles.md) D1),
and `ah session new` accepts a handle wherever a `SESSION_ID` is (approved
2026-11-29 by the operator, relayed by fm-mgr; FM2 Spec Changes record 15). See
[Server-Initiated Workflows](Server-Initiated-Workflows.md).

## Planned Changes: In-Prefix Workspace Index Superseding Separate `@spec-index` Hop

☐ Under `FM-AREQ22` and `FM-AREQ23`, a long-lived Manager session loads the **Workspace
Index** (`.ah/workspace-index.md`, combining the workspace project overview and the
spec-index entries) directly into its cached prefix (Group 1) and receives incremental
diff hunks via `ah agent notifications`. Every Manager fork therefore sees the full spec index
in-context without making an extra `ah spec ask` RPC hop, and is instructed (`FM-AREQ26`)
to read the relevant spec files directly before deciding. For stateless invocations (when
long-lived Manager sessions are disabled) or standalone CLI callers, `{{RELEVANT_CONTEXT}}`
continues to be populated via [`ah spec ask`](Spec-Index-Agent.md#ah-spec-ask) over the
same index artifact (or Semantic Index fallback), leaving an explicit
`"relevant specs unavailable: <reason>"` note if the backend is unavailable.
