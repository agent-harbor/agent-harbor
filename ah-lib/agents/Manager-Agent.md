---
title: Manager Agent
status: Draft
last_updated: 2026-05-19
---

# Manager Agent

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
}
```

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
- [Workspaces](Workspaces.md) — workspace model that scopes the Manager Agent
- [Repository Layout](Repository-Layout.md) — crate placement within the workspace
