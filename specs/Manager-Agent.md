---
title: Manager Agent
status: Draft
last_updated: 2026-10-20
---

# Manager Agent

> **Spec, not a prompt.** This document specifies the Manager Agent's _behavior_ and how it
> fits the wider Agent Harbor system. The Manager's actual **prompts** are overridable
> templates under `ah-lib/agents/manager/` (one per invocation situation), assembled on a
> shared system-prompt prefix at `ah-lib/agents/Manager-Agent.md`. Which prompt is used in
> each situation — with the context injected and the desired outcome — is enumerated in
> [Manager-Agent-Invocations.md](Manager-Agent-Invocations.md).

## Summary

The Manager Agent is the evolution of the Start-Up Agent defined in [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md). Where the Start-Up Agent wakes up, picks a strategy, and terminates, the Manager Agent maintains rich external state that makes it feel like a persistent collaborator — even though each session is stateless. It uses the [Semantic Index](Semantic-Index.md) to understand the full project landscape, [Agent Memory](Agent-Memory.md) to recall past decisions and user preferences, and [Communication Channels](Communication-Channels.md) to interact with users across multiple interfaces.

## Goals

- Provide continuity across stateless sessions by reconstructing context from external state on every startup.
- Route tasks intelligently by querying the Semantic Index for relevant specs, prior art, and related decisions.
- Proactively surface issues and suggest actions via configurable heartbeat check-ins.
- Maintain a holistic understanding of all projects under its control.
- Remain stateless per-session: no in-memory state survives between invocations.

## Non-Goals

- Becoming a long-running daemon. The Manager Agent is invoked, does its work, and terminates.
- Replacing human architectural judgment. The Manager Agent advises; the user decides.
- Managing infrastructure or deployment (that is the domain of CI/CD and ops tooling).

## Relationship to the Start-Up Agent

The [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) spec defines the Start-Up Agent as a meta-agent that:

1. Analyzes the user's prompt
2. Selects an execution strategy (ONE-OFF, PLANNING, RESEARCH, CUSTOM LOOP, SPEC_WRITING)
3. Terminates

The Manager Agent **subsumes** the Start-Up Agent. It performs all of the above, plus:

- Loads and queries the Semantic Index before strategy selection
- Injects relevant memory (past decisions, user preferences) into context
- Cites specific specs when delegating to implementation agents
- Runs periodic heartbeats to check on in-progress tasks
- Manages multi-project awareness
- Operates within a [Workspace](Workspaces.md) scope — each workspace on a server has one Manager Agent

When the Manager Agent feature is enabled, the Start-Up Agent role in the loop driver is fulfilled by the Manager Agent. When disabled, the existing Start-Up Agent behavior is preserved unchanged.

## Session Lifecycle

Every Manager Agent session follows this reconstruction sequence:

```
┌──────────────────────────────────────────────────────────────────┐
│  1. CONTEXT RECONSTRUCTION (first ~10% of context window)         │
│     ├─ Load user profile and preferences (from Agent Memory)      │
│     ├─ Load org-context summary (.ah/org/ — people, roles,        │
│     │  escalation chains; see Organizational-Context.md)          │
│     ├─ Load workspace project summaries                              │
│     ├─ Load relevant memory files from .ah/memory/   │
│     └─ Load pending feedback requests                             │
├──────────────────────────────────────────────────────────────────┤
│  2. TASK ANALYSIS                                                 │
│     ├─ Parse incoming task/prompt/heartbeat trigger               │
│     ├─ Query Semantic Index for relevant specs and docs           │
│     ├─ Query Agent Memory for related past decisions              │
│     └─ Identify cross-project implications                        │
├──────────────────────────────────────────────────────────────────┤
│  3. DECISION & ACTION                                             │
│     ├─ Select execution strategy (if new task)                    │
│     ├─ Route to implementation agents with cited context          │
│     ├─ Record decision rationale to Agent Memory                  │
│     ├─ Send notifications via Communication Channels              │
│     └─ Schedule next heartbeat (if applicable)                    │
├──────────────────────────────────────────────────────────────────┤
│  4. PERSIST & TERMINATE                                           │
│     ├─ Write any new memory files to .ah/memory/                   │
│     ├─ Update project state summaries                             │
│     └─ Session ends (all state is external)                       │
└──────────────────────────────────────────────────────────────────┘
```

### Context Budget

The Manager Agent is disciplined about context window usage:

| Phase                   | Budget       | Content                                      |
| ----------------------- | ------------ | -------------------------------------------- |
| User profile            | ~500 tokens  | Name, preferences, communication style       |
| Active projects         | ~1000 tokens | Summary per project (max 5 projects)         |
| Recent memory           | ~2000 tokens | Last 10-20 relevant memory files             |
| Semantic search results | ~2000 tokens | Top-ranked specs/docs for current task       |
| Task prompt             | Variable     | The actual user request or heartbeat context |
| Working space           | Remainder    | For reasoning, tool calls, and output        |

## Task Routing

When the Manager Agent receives a task, it does not just pick a strategy — it assembles a rich context package for the implementation agent:

1. **Semantic search**: Query the index with the task description. Retrieve top-5 relevant specs.
2. **Memory recall**: Query Agent Memory for related past decisions ("last time we touched the auth system, we...").
3. **Spec citation**: Include direct quotes and links from relevant specs in the implementation agent's system prompt.
4. **Constraint injection**: Add known constraints from memory (e.g., "user prefers minimal dependencies", "project uses SQLite not Postgres").

```typescript
interface TaskContext {
  task_prompt: string;
  relevant_specs: RankedResult[]; // from Semantic Index
  related_decisions: MemoryEntry[]; // from Agent Memory
  user_preferences: Preference[]; // from Agent Memory
  project_constraints: string[]; // derived from memory + specs
  suggested_strategy: ExecutionStrategy;
  selected_repositories?: string[]; // reduced repository set for implementation agents
}
```

### Workspace Repository Reduction and LLM Account Routing ◐

_Serves: `RAR-AREQ3`, `RAR-AREQ5`_

> **Status (`RAR3`):** the policy side is implemented in
> `ah_execution_profiles::session_policy` and `resolve_contract`: a Manager-role contract
> over a compatible workspace uses the full intersection; over a disjoint one with
> `triage-mode = "manifest-only"` it resolves to manifest-only triage (no remaining
> repository, every member listed in `parked_repositories` for `park_repositories`, account
> from `[manager_agent.llm-policy]`); an implementation sub-session's contract over the
> reduced, parked view binds an account from its remaining repositories. `ah manager run`
> resolves its launch through the same Manager-role policy
> (`ah_cli::agent::repo_llm_policy::resolve_manager_launch`): on a compatible workspace the
> Manager launches on it and `ah agent start` selects its account under the intersection;
> on a disjoint one under `triage-mode = "manifest-only"` it launches in place in a fresh
> triage root holding only `.agents/workspace.toml` / `.agents/projects.toml` (no member
> working tree; the developer's checkout is not touched) with `--account` set to the
> account `[manager_agent.llm-policy]` permits; otherwise it fails closed. The decision
> framework's `HttpManagerLlm` has no production caller and selects no credential (it is
> handed its endpoint and key). Parking excluded members into a prepared session instance
> for a reduced implementation sub-session is `WA3`
> ([Workspace and Execution Profiles](../milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org));
> `ah agent start` already reads a session root's `.ah-parked/` when it resolves the policy.

A [Workspace](Workspaces.md) is a collection of repositories (sometimes governed by a workspace
repository), and across a developer's or organization's workspace those repositories may span
open-source, personal private, and company-governed proprietary projects with distinct LLM
governance policies ([Credentials Management → Repository-Scoped Provider and Account Routing & Restrictions](Credentials-Management.md#repository-scoped-provider-and-account-routing--restrictions)).

When a task starts and is received by the Manager session:

1. **Manager session pre-reduction credential governance (`RAR-AREQ5`)**:
   - **Compatible full-workspace intersection**: When the full workspace repository set has a
     non-empty provider and account intersection, the Manager session launches using an account
     permitted by that intersection.
   - **Disjoint multi-tenant workspace (manifest-only triage mode)**: When a workspace contains
     repositories with disjoint account restrictions (for example, a personal repository allowing
     only `personal` alongside a corporate repository allowing only `company-a`), the full-workspace
     code intersection is empty. In this case, the Manager session launches in **manifest-only
     triage mode**: all member repository worktrees remain parked in `.ah-parked/` (hidden by the
     sandbox so only the workspace manifest, project names/descriptions, and task prompt are
     accessible), and the Manager's credential is selected under `[manager_agent.llm-policy]` (or
     the workspace root repository's `[repo.llm-policy]`). Semantic search and file reads during
     manifest-only triage are restricted to repositories whose policy permits the Manager's account.
2. **Workspace repository reduction**: During **Task Analysis** and **Decision & Action**, the
   Manager Agent determines which repositories in the workspace are needed for the implementation
   work and reduces the workspace for spawned implementation sub-sessions (via sub-session
   `repositories` grants or execution-profile session views; see
   [Workspace Repositories → Full workspace starting points and session views](Workspace-Repositories.md#full-workspace-starting-points-and-session-views)
   and [CLI Repository Selection](CLI-Repository-Selection.md)). Excluded repositories remain parked
   in `<session-root>/.ah-parked/<repo-id>` and hidden by the session sandbox.
3. **Clean-history handoff and remaining-repository credential selection**:
   - Each implementation sub-session starts with a **fresh conversation history**
     ($\text{HistoryExposedRepos}(S_{\text{impl}}) = \emptyset$), and its `TaskContext` prompt is
     filtered so it never embeds raw code or semantic snippets from repositories outside
     $\text{RemainingRepos}(S_{\text{impl}})$.
   - When the implementation agent is ready to start work in that reduced workspace, credential
     selection evaluates the **remaining list of repositories**
     ($\text{GovernedRepos}(S_{\text{impl}}) = \text{RemainingRepos}(S_{\text{impl}})$):
     - Each remaining repository contributes its `allowed-providers` and `allowed-accounts` (from
       trusted routing rules `[[credentials.routing.rules]]`, workspace membership metadata, DB repo
       fragments, and in-repo `[repo.llm-policy]`).
     - The implementation session's effective allowed LLM providers and accounts are the
       **intersection** across the remaining repositories. Because parked repositories are excluded,
       reducing a mixed workspace to a single company's repository subset allows the implementation
       session to select that company's LLM account cleanly.
     - If the Manager selects a subset of repositories whose `allowed-providers` or
       `allowed-accounts` have an empty intersection, sub-session admission fails closed with
       `disjoint-repository-llm-policy` naming the conflicting repositories so the Manager can split
       the work into separate implementation sub-sessions per repository policy boundary.

## Heartbeat System

The Manager Agent can be invoked periodically (not just on user request) to proactively manage ongoing work.

### Triggers

| Trigger           | Description                                     | Default Interval                |
| ----------------- | ----------------------------------------------- | ------------------------------- |
| Periodic          | Timer-based check-in                            | Every 30 minutes (configurable) |
| Task completion   | When an implementation agent finishes           | Immediate                       |
| Feedback received | When user responds to a feedback request        | Immediate                       |
| Error threshold   | When a task accumulates N consecutive failures  | Immediate                       |
| Idle detection    | When no task progress for configurable duration | After 1 hour                    |

### Abstract `HeartbeatPolicy` Trait

```typescript
interface HeartbeatContext {
  active_tasks: TaskSummary[];
  recent_completions: TaskSummary[];
  pending_feedback: FeedbackRequest[];
  time_since_last_heartbeat: Duration;
  error_counts: Map<string, number>;
}

interface HeartbeatAction {
  type: 'notify_user' | 'retry_task' | 'escalate' | 'pause_task' | 'suggest_action' | 'noop';
  target_task?: string;
  message?: string;
  channel?: string; // preferred Communication Channel
  urgency: 'low' | 'medium' | 'high';
}

interface HeartbeatPolicy {
  /** Determine whether a heartbeat should fire now. */
  should_trigger(context: HeartbeatContext): boolean;

  /** Given the current state, decide what actions to take. */
  evaluate(context: HeartbeatContext): Promise<HeartbeatAction[]>;
}
```

### Default Policy

The default heartbeat policy:

1. **Stuck detection**: If a task has not made progress in 2x its expected iteration time, notify the user.
2. **Completion summary**: After a task completes, send a summary to the user's preferred channel.
3. **Error escalation**: After 3 consecutive failures on a task, pause and notify with a diagnosis.
4. **Idle nudge**: If the user has pending feedback requests older than 2 hours, send a gentle reminder.

## Multi-Project Awareness

The Manager Agent maintains awareness across all projects under its control:

```typescript
interface ProjectState {
  project_id: string;
  workspace_id: string; // scoped to the current workspace
  active_tasks: number;
  last_activity: Date;
  key_technologies: string[]; // from Semantic Index
  recent_decisions: string[]; // from Agent Memory
  health: 'healthy' | 'stalled' | 'needs_attention';
}
```

Project state is scoped to the workspace and persisted as memory files in `.ah/memory/`. It is reconstructed on each session startup. The Manager Agent can identify cross-project implications (e.g., "this change to the shared library will affect project B").

## Channel Management

The Manager Agent can join communication channels to interact with users beyond the CLI and WebUI:

```bash
# Join a Slack workspace for the current workspace's manager
ah manager join slack --webhook-url https://hooks.slack.com/... --bot-token xoxb-...

# Join a Telegram channel
ah manager join telegram --bot-token 123456:ABC...

# List active channels for the current workspace
ah manager channels

# Leave a channel
ah manager leave slack
```

Channel registration is workspace-scoped: each workspace's Manager Agent maintains its own set of joined channels. Channel credentials are stored in the workspace's `.ah/` directory and encrypted at rest.

When a Manager Agent joins a channel, it begins routing notifications and feedback requests through that channel according to the user's [notification preferences](Communication-Channels.md).

At runtime, the Manager Agent itself does not receive full REST credentials or
channel-registration knobs. Manager sessions are launched with `AH_SDK_TOKEN`
and `AH_SDK_BASE_URL` only, and communicate through the task-scoped
TaskOrchestrationSDK. The SDK exposes `channels.notify` for outbound messages;
creating, updating, testing, and deleting channels remains a user/admin REST or
CLI operation.

## WebUI Follow-Up Surface

The Manager Agent does not run continuously — it wakes on heartbeats and on user input. The WebUI exposes a dedicated, always-available affordance for the second case so users can steer the Manager between heartbeats without leaving the task they are currently inspecting.

On every task details page, the [Session Breadcrumbs](WebUI-PRD.md#task-details-page) render a live-agents pill that includes one chip for every active Session in the task. The Manager's chip is rendered last, in a purple-bordered group, and paired with a chevron-down. Two entry points open the same popup:

1. **Click the chevron** next to the Manager avatar in the breadcrumb.
2. **Press `Ctrl+M` / `⌘M`** anywhere on the task details page (the shortcut is advertised in the footer and is suppressed when focus is inside an `<input>`, `<textarea>`, or contentEditable region).

The popup hosts an Instructions Card identical to the one used for leaf-session follow-ups — model selector, context-window indicator, attachments, autocomplete — re-pointed at the Manager. Submitting the form appends the message to the task's `instructions` Context File via:

```text
POST /api/v1/tasks/{taskId}/context-files/instructions/append
Content-Type: application/json

{ "text": "Pause the security reviewer; M2 acceptance criteria changed." }
```

The next Manager session reads the inbox during its **Context Reconstruction** phase (see [Session Lifecycle](#session-lifecycle)) alongside user preferences and pending feedback, and incorporates the new instruction when it picks a strategy or routes work. The popup remains open if the append fails (so the user can fix and retry); on success it closes and the bottom Instructions Card continues to target the currently-focused leaf session.

Routing notes:

- The `instructions` file is the canonical inbox; it is registered as a `taskContextFiles` entry at task creation and exposed by the daemon (see [Long-Horizon Task Execution §Context Files API](Long-Horizon-Task-Execution.md#context-files-api)). It is `appendOnly: true` so the daemon enforces the append semantics.
- The WebUI does not poll the Manager directly. Instructions accumulate in the inbox and are picked up on the next scheduled heartbeat, on task-completion triggers, on feedback responses, or on demand when the user manually re-runs the Manager (e.g. via the CLI). The "next iteration" guarantee is the contract.
- For users who prefer chat-style channels over the WebUI, the same inbox can be appended to from Slack, Telegram, voice transcription, or the CLI — the surface differs, the routing does not.

## Manager Decision-Making and Autonomy

Under long-horizon execution the Manager Agent does more than answer questions: each time it
is woken it **reviews the implementer agent's recent messages and decides how to keep the
campaign progressing**. This whole behavior is implemented as **prompts** — the Manager is
relatively stateless (see [Session Lifecycle](#session-lifecycle)); the system assembles its
context automatically and the prompt tells it what to do in the situation it was woken for.
There is only a small amount of durable state (per outstanding feedback request: that feedback
was requested, when, and whether the Manager has already produced a recommendation). The
[Heartbeat System](#heartbeat-system) is what drives the Manager back to revisit outstanding
decisions over time. The design deliberately leans on the Manager's judgment rather than rigid
automation; the Manager carries out its decisions through the provided CLI tools.

The concrete per-situation prompts are **textual-function templates** under
`ah-lib/agents/manager/` (overridable assets). The full set of invocation situations — each
with the context the system injects, the desired outcome, and the template used — is
specified in [`Manager-Agent-Invocations.md`](Manager-Agent-Invocations.md); the templates
follow the cache-efficient layout (static instruction body first, injected context last) from
[`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md) §Start-Up Agent Prompt.

### The decision the Manager is asked to make

On each invocation the Manager's prompt asks it to review the implementer agent's messages and
choose the action that best keeps the campaign moving:

1. **Continue the campaign.** Always appropriate when everything is going to plan and nothing
   must change — e.g. the implementer ended its turn with a normal progress report; the
   Manager simply urges it to continue (a brief "please continue", or a short steer).
2. **Continue while asking the user for async feedback.** The Manager still urges the
   implementer in a direction (and may modify the plan) so work proceeds _now_, while a
   feedback request to the user is left open for the user to answer at their leisure. Progress
   is not blocked on the human.
3. **Answer a question the agent is blocked on.** When an agent has opened a feedback request
   and parked (`SessionAwaitingInput`, see [`Session-Lifecycle.md`](Session-Lifecycle.md)), the
   Manager may answer on the user's behalf so the session resumes. This is the case counted as
   the `manager_reply` prevented halt in [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md)
   and the "Manager-resolved questions keep the session non-idle" rule in
   [`Session-Analytics.md`](Session-Analytics.md).
4. **Make a product decision.** At higher autonomy (below), the Manager may decide an open
   product question itself rather than wait, as long as the decision aligns with the user's
   stated goals.

Cases 1–3 all apply whether the agent **ended its turn with a report** or **parked on a
question**: in either case the session would otherwise **sit awaiting user action** to
continue, which is a halt by [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md)'s
definition. So a Manager "continue"/steer at turn-end is a prevented halt just as much as
answering a blocked question — both keep a session progressing that would otherwise require
the user to act. (The exception is a continuation the loop driver would have made
automatically without any user action — that is not Manager-driven and is the
`dispatcher_restart` source instead.)

### Autonomy bias

How freely the Manager acts is governed by a configurable **autonomy bias**, anchored to the
[developer](Glossary.md)'s **authoritative requirements**. These are _not_ free text handed to
the Manager — they are the authoritative project intent recorded in the project's spec files:
`Authoritative-Requirements.md` and the `:origin: developer` features under the project's spec
folder (see [Spec-Writing.md](Spec-Writing.md) §Provenance and [Feature-Catalog.md](Feature-Catalog.md)).
The Manager **reads them from those files**; the system injects only the spec-root location,
not the content. This keeps the Manager spec-driven and the goals authoritative and versioned.

- **High autonomy.** The Manager may make product decisions on its own, _provided they are
  aligned with the authoritative requirements_. It prefers to keep moving.
- **Low autonomy.** The Manager still prioritizes **not stopping progress**, but it avoids
  **expanding any area that depends on input still awaited from the developer** — it steers
  work toward parts of the plan that don't hinge on the open question, and leaves the dependent
  area for them.
- **Autonomy as a curve over time.** The bias can be configured as a **curve**, so the
  effective autonomy for a given decision changes with the **elapsed time since that feedback
  request was created** (e.g. defer to the user for the first hours, then — if no response by,
  say, 3 hours — become willing to make the product decision and move on).

The curve is evaluated **by the system**, which computes the current effective autonomy bias
for each outstanding decision and **injects it into the Manager's prompt as a template
variable**. The prompt itself describes — with worked examples — how to interpret that bias
when choosing among the actions above. Nothing about the decision is hard-automated; the bias
is an input to the Manager's judgment.

### The consent boundary and the `--auto-answer` knob

Which of the four actions above the Manager is **permitted** to take at all is governed by the
internal `ConsentBoundary` (`crates/ah-manager-agent/src/decision/boundary.rs`), enforced by
`DecisionFramework::decide` after the LLM chooses. Its four flags —
`allow_continue` / `allow_async_feedback` / `allow_answer_blocking` / `allow_product_decision`
— map one-to-one onto the four decision cases.

The **user-facing surface** for this boundary is the single `--auto-answer` knob (a set of
category values: `questions`, `permissions`, `feedback`, `product-decisions`, plus `all` /
`none`). Its **default is engine-derived** (`all` for the `agent-harbor` / `manager-harness`
engines, `none` for `native`), applied after configuration is merged. The knob carries one
further value, `safety-prompts`, that is **not** part of this boundary at all: it permits
answering a third-party agent's own destructive-command confirmation rather than any of the four
actions above, so it maps to no flag, is excluded from `all`, and is specified in
[`Agent-Safety-Prompts.md`](Agent-Safety-Prompts.md#auto-accepting-safety-prompts).

The authoritative documentation of the knob — its values, the mapping to `ConsentBoundary`, its
CLI / env / TOML / REST surfaces, its precedence, and the engine-derived default — lives in
[`Configuration.md`](Configuration.md#manager-section) and
[`Agent-Question-Automation.md`](Agent-Question-Automation.md#answering-policy-the---auto-answer-knob).
The **autonomy curve** above is the orthogonal timing refinement: `--auto-answer` decides
_whether_ a category may be auto-answered; the curve may still defer an enabled category early.

When an [organizational context](Organizational-Context.md) is configured, a third input joins
the intersection: instructions arriving from a specific person are honored only for the request
categories that person's role grants. An under-granted instruction is recorded as a suggestion
and routed to the responsible role rather than executed or dropped.

### Research-backed recommendations

The Manager can be configured to **recommend** an answer for an open user-feedback question,
based on **heavy web research**. Recommendation timing is configurable:

- **immediately** for every question,
- **on request** (triggered by a UI gesture), or
- **after a configured elapsed time**.

If the Manager has already produced a recommendation and later (per the autonomy curve)
decides to **act**, it follows **its own recommendation**. If it decides to act but has not
yet produced one, it performs the **same heavy web research** at that point to make the
decision. The small per-request state records whether a recommendation already exists so the
Manager doesn't redo the work.

### How a decision is delivered

When the Manager acts on a session, it delivers through the [`Session`](Session-Lifecycle.md)
abstraction's single `deliver(message)` entry point — it does **not** need to know whether the
agent's process is still alive:

- if the session is **`Live`**, the message is pushed to the running agent;
- if the session has gone **`Dormant`** while parked, `deliver` **restores and resumes** it,
  and the resumed process consumes the message on startup.

For the unblock-a-parked-session case, the session leaves `Dormant` emitting `SessionResumed`
with the deliverer marked as the **Manager** — which is what lets analytics count it as a
prevented halt and treat the wait as non-idle, and the answer is recorded against the
originating feedback request so its lifecycle (`Answered`) and the session timeline stay
consistent.

This rests on two existing-but-unwired seams: the manager harness's
`sendPrompt(sessionId, text)` and the feedback-response path. Wiring them through
`Session::deliver` (rather than the human-only REST poll path) is what lets the Manager act on
a session; see [`Long-Horizon-Task-Execution.md`](Long-Horizon-Task-Execution.md) for how the
loop driver surfaces awaiting-input sessions and turn-end reports to the Manager.

## Voice Call Mode

Voice call mode is a special live interface to the Manager Agent, not a separate
manager personality. The voice path described in
[Voice Channel](Voice-Channel.md#real-time-manager-call-orchestration) uses a
latency-optimized live responder for spoken turns plus background **manager
thinking assistants** for exploration, context gathering, and safe intervention
planning.

The live responder inherits the Manager Agent's workspace scope, memory model,
communication-channel access, and orchestration boundaries, but its prompt is
optimized for brief real-time speech. It should answer quickly, delegate deeper
work to thinking assistants, and report assistant findings back to the user in
short spoken updates or through the active WebUI/channel surface.

Thinking assistants use the same external-state discipline as normal Manager
sessions: they read Agent Harbor ground truth through REST/MCP-style resources,
update existing context-file and Agent Memory records, and leave durable notes
for later Manager sessions. They may inspect and intervene in active projects,
tasks, and sessions only through the existing orchestration APIs and only within
the user's consent and safety boundaries.

## Configuration

```toml
[manager_agent]
enabled = true
heartbeat_interval_secs = 1800    # 30 minutes
max_memory_entries_per_session = 20
max_semantic_results = 5
context_budget_tokens = 8000

[manager_agent.heartbeat]
stuck_threshold_multiplier = 2.0
error_escalation_count = 3
idle_reminder_secs = 7200          # 2 hours
completion_notify = true

[manager_agent.routing]
always_cite_specs = true
include_past_decisions = true
max_cited_specs = 5
max_past_decisions = 3
```

## Comparison with OpenClaw

The OpenClaw project pioneered the idea of AI agents maintaining persistent knowledge through markdown files (`CLAUDE.md`, memory banks). The Manager Agent takes this further:

| Aspect           | OpenClaw                          | Manager Agent                                        |
| ---------------- | --------------------------------- | ---------------------------------------------------- |
| Knowledge format | Markdown files                    | Structured database + semantic search                |
| Search           | Linear file reading               | Hybrid BM25 + vector search                          |
| Memory           | Append-only markdown              | Typed memories with lifecycle (decay, consolidation) |
| Recall           | Load entire file                  | Semantic query returns only relevant entries         |
| Scale            | ~50 pages before context overflow | Thousands of documents, bounded context injection    |
| Cross-project    | Manual                            | Automatic cross-project awareness                    |

The key insight is that markdown files become unwieldy as projects grow. Semantic search allows the Manager Agent to find relevant information in milliseconds across thousands of documents without loading everything into context.

## Crate Architecture

The Manager Agent is not a separate crate — it is orchestration logic within the TypeScript loop driver layer (see [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) architectural layers). It consumes Rust-side services via the REST API and ACP.

The Rust crates that support the Manager Agent:

| Crate             | Role                                                                 |
| ----------------- | -------------------------------------------------------------------- |
| `semantic-search` | Project-agnostic hybrid BM25+vector search                           |
| `ah-doc-index`    | AH-specific document parsing, link extraction, cross-reference graph |
| `ah-core`         | Agent Memory, Communication Channels, vocabulary export, watcher     |
| `ah-audio`        | Voice processing pipeline (transcription, domain correction, TTS)    |
| `ah-cli`          | User-facing `ah search`, `ah voice`, `ah channels` commands          |

The TypeScript loop driver calls `ah-core` APIs (via REST) for context assembly: "give me the top-5 specs for this task prompt, the relevant memories, and the user's preferences." It then injects that context into the implementation agent's system prompt.

See [Semantic Index](Semantic-Index.md) and [Repository Layout](Repository-Layout.md) for the full crate dependency graph.

## Cross-References

- [Semantic Index](Semantic-Index.md) — the knowledge retrieval layer used for task routing and spec citation
- [Agent Memory](Agent-Memory.md) — the persistence layer for decisions, preferences, and experiential knowledge
- [Communication Channels](Communication-Channels.md) — the multi-channel notification and interaction system
- [Voice Channel](Voice-Channel.md) — voice-specific communication channel
- [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) — the execution framework; Manager Agent subsumes the Start-Up Agent role
- [Organizational Context](Organizational-Context.md) — who is who in the org, per-person request authority, and escalation chains; refines the consent boundary and autonomy curve per requester when configured
- [Workspaces](Workspaces.md) — workspace model that scopes the Manager Agent
- [Repository Layout](Repository-Layout.md) — crate placement within the workspace
