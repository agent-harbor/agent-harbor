---
title: Long-Horizon Task Execution
status: Draft
last_updated: 2026-01-20
---

# Long-Horizon Task Execution

## Summary

Long-Horizon Task Execution enables Agent Harbor to autonomously drive multi-milestone development plans over extended periods (hours to days) with minimal human intervention. The system combines process diagnostics for anti-halting, multi-agent code review, external research integration, and supervisor-driven orchestration to ensure agents complete complex tasks successfully.

This specification defines the architecture and behaviors for:

1. **Start-Up Agent**: A meta-agent that analyzes incoming tasks and selects the appropriate execution strategy (one-off, planning, research, or custom loop).
2. **Task/Session Model**: Tasks are the primary user-facing entity; each task may spawn multiple agent sessions across loop iterations.
3. **Anti-Halting Detection and Mitigation**: Automatically detect stuck or hanging commands, provide diagnostic feedback, and enable agents to interact with backgrounded processes waiting for input.
4. **Supervisor Agent Orchestration**: Drive milestone completion by coordinating implementation agents, reviewers, and researchers.
5. **Automated Code Review**: Deploy specialized review agents at milestone boundaries to validate quality, security, and correctness.
6. **Research Integration**: Leverage external AI agents and web search to overcome blocking difficulties.
7. **Session Forking for Research Injection**: Use [Agent Time-Travel](Agent-Time-Travel.md) to inject research findings at optimal points.
8. **Human Feedback Integration**: Asynchronous feedback mechanism allowing agents to request user input without blocking execution.

## Goals

- Enable agents to work autonomously on multi-day development tasks defined in [`.status.org`](Status-Files.md) files.
- Detect and recover from execution halts (deadlocks, interactive prompts, infinite loops, network timeouts).
- Ensure code quality through multi-perspective automated review before milestone completion.
- Integrate external research capabilities when implementation agents face difficulties.
- Maintain full auditability and reproducibility via [Agent Time-Travel](Agent-Time-Travel.md) and [Session Recording](ah-agent-record.md).

## Non-Goals

- Replacing human judgment on architectural decisions or product direction.
- Fully automated deployment to production without human approval.
- Infinite autonomous operation without periodic human checkpoints.

## Architectural Layers

Long-Horizon Task Execution is built on two distinct architectural layers with clear separation of concerns:

### Agent Harbor Platform (Rust)

The Agent Harbor API provides **general-purpose features** for agentic coding. It is a fixed-function platform that offers stable primitives:

- **Tasks**: The user's unit of work. A task captures what the user wants to achieve, whether large (multi-day refactoring) or small (single bug fix). Tasks track: prompt, workspace path, status, and timestamps. Tasks are agnostic to execution strategy—they simply represent user intent.

- **Sessions**: Individual agent runs that make incremental progress toward the task goal. Sessions are bounded by the agent's context window and execution time. Multiple sessions can belong to a single task.

- **Feedback**: Asynchronous human feedback mechanism. Feedback requests belong to tasks (not sessions) because the user's interaction is with their task, not with implementation details of individual agent runs.

The Rust layer provides these primitives through the REST API and persists them in SQLite. It does **not** contain loop-specific concepts like iteration counts, execution strategies, or phase tracking.

### TypeScript Loop Driver (Orchestration)

The TypeScript layer is **higher-level execution logic** that orchestrates agent sessions using the Agent Harbor platform. It can be modified freely for each task:

- **Start-Up Agent**: Analyzes the incoming task and selects an execution strategy (ONE-OFF, PLANNING, RESEARCH, CUSTOM LOOP, or SPEC_WRITING). For custom strategies, it can modify the loop driver implementation itself.

- **Loop State**: Strategy-specific state (current iteration, phase, custom configuration) is managed by the TypeScript code in **files**, not in the database. The loop driver is given a directory (typically `.ah/loop-state/`) where it can write:
  - `loop-config.json`: Strategy selection and custom loop configuration
  - `loop-state.json`: Current iteration, phase, and progress markers
  - Custom files for strategy-specific needs

- **Flexibility**: Since the TypeScript layer can be customized per task, the JSON/filesystem approach offers full flexibility. Different execution strategies can maintain different state shapes without schema changes.

### Layer Separation Rationale

```
┌─────────────────────────────────────────────────────────────────────────┐
│  TypeScript Loop Driver                                                  │
│  • Execution strategies (ONE-OFF, PLANNING, RESEARCH, CUSTOM, etc.)      │
│  • Loop state in files (.ah/loop-state/*.json)                           │
│  • Customizable per task by Start-Up Agent                               │
│  • Orchestrates sessions via Agent Harbor API                            │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                          REST API / ACP calls
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  Agent Harbor Platform (Rust)                                            │
│  • Tasks (user's unit of work)                                           │
│  • Sessions (individual agent runs)                                      │
│  • Feedback (task-centric human input)                                   │
│  • Snapshots, recordings, multiplexer integration                        │
│  • SQLite persistence (general-purpose entities only)                    │
└─────────────────────────────────────────────────────────────────────────┘
```

This separation ensures:

1. **Platform stability**: The Rust layer provides stable, general-purpose primitives that don't change with execution strategies.
2. **Strategy flexibility**: New execution strategies can be added without database migrations.
3. **Per-task customization**: The Start-Up Agent can tailor the loop driver for specific task patterns.
4. **Clean abstractions**: The database stores what the user cares about (tasks, feedback) without leaking implementation details.

## Task and Session Model

In long-horizon execution, **Tasks** and **Sessions** are distinct entities stored in the Agent Harbor database:

- **Task**: The user's unit of work—something the user wants to achieve. Tasks are general-purpose and strategy-agnostic. The database stores:
  - `id`: Unique task identifier
  - `prompt`: User's original request
  - `workspace_path`: Path to the task's working directory
  - `status`: Current state (pending, running, paused, completed, failed, cancelled)
  - `created_at`, `updated_at`: Timestamps

- **Session**: A single agent execution that contributes to task progress. Sessions are bounded by agent context windows and execution time. The database stores:
  - `id`: Unique session identifier
  - `task_id`: Reference to parent task (sessions belong to tasks)
  - Agent configuration, runtime configuration
  - Status, timestamps, log paths

**Important**: Loop-specific state (execution strategy, iteration count, phase, custom configuration) is **not** stored in the database. This state is managed by the TypeScript loop driver in files (see [Architectural Layers](#architectural-layers)). This separation keeps the database schema general-purpose while allowing unlimited flexibility in execution strategies.

### Session Roles (Loop Driver Concept)

The loop driver assigns roles to sessions it creates. These roles are conceptual tags managed by the TypeScript layer, not database fields:

| Role             | Description                                                  |
| ---------------- | ------------------------------------------------------------ |
| `startup_agent`  | Meta-agent that analyzes task and selects execution strategy |
| `planning`       | Creates status.org file for planning strategy                |
| `research`       | Conducts web research for novel tasks                        |
| `implementation` | Primary coding agent executing milestone work                |
| `coordinator`    | Detects abandonment and selects reviewers                    |
| `reviewer`       | Specialized review agent (security, test integrity, etc.)    |
| `supervisor`     | Merges fixes, verifies integrity, decides next step          |

### Task Lifecycle

```
┌─────────────────────────────────────────────────────────────────┐
│  Task Created (status: queued)                                  │
│  └─> Start-Up Agent session launched                            │
│      └─> Strategy selected (one-off, planning, research, custom)│
└─────────────────────────────────────────────────────────────────┘
                              │
                              ▼
┌─────────────────────────────────────────────────────────────────┐
│  Task Running (status: running)                                 │
│  └─> Loop iterations execute                                    │
│      ├─> Iteration 1: impl → coord → reviews → supervisor       │
│      ├─> Iteration 2: impl → coord → reviews → supervisor       │
│      └─> ...                                                    │
└─────────────────────────────────────────────────────────────────┘
                              │
                              ▼
┌─────────────────────────────────────────────────────────────────┐
│  Task Complete (status: completed | failed | cancelled)         │
│  └─> All sessions archived                                      │
│  └─> Final status file reflects completion                      │
└─────────────────────────────────────────────────────────────────┘
```

## Architecture Overview

```
                         +-------------+
                         | User Prompt |
                         +------+------+
                                |
                    +-----------v-----------+
                    |    Start-Up Agent     |
                    | (Strategy Selection)  |
                    +-----------+-----------+
                                |
           +--------------------+--------------------+
           |                    |                    |
  +--------v--------+  +--------v--------+  +--------v--------+
  | ONE-OFF         |  | PLANNING        |  | RESEARCH        |
  | (Direct exec)   |  | (Create status) |  | (Web search     |
  +-----------------+  +--------+--------+  |  then plan)     |
                                |           +--------+--------+
                                |                    |
                    +-----------v--------------------v--------+
                    |              Development Plan           |
                    |              (.status.org)              |
                    +-------------------+---------------------+
                                        |
                    +-------------------v---------------------+
                    |           Main Execution Loop           |
                    |  ┌──────────────────────────────────┐   |
                    |  │ Implementation → Coordinator →   │   |
                    |  │ Reviews → Supervisor (iterate)   │   |
                    |  └──────────────────────────────────┘   |
                    +-------------------+---------------------+
                                        |
        +-------------------------------+-------------------------------+
        |                               |                               |
+-------v-------+               +-------v-------+               +-------v-------+
| Implementation|               |  Code Review  |               |   Research    |
|    Agent      |               |    Agents     |               |    Agent      |
+-------+-------+               +-------+-------+               +-------+-------+
        |                               |                               |
(Localized Anti-                (Fixes & Reports)               (Forks Session)
 Halting Measures)
```

### Component Relationships

- **Start-Up Agent**: A meta-agent launched first when a task is created. It analyzes the user's prompt and selects the appropriate execution strategy. It can also modify the loop driver implementation for task-specific iteration patterns.
- **Supervisor Agent**: A stateless orchestrator that wakes up to evaluate the state of the workspace (original changes + review improvements). It decides whether to merge changes and trigger the next phase (continue milestone, next milestone, or new reviews), then terminates.
- **Implementation Agent**: The primary coding agent (e.g., Claude Code, Codex) executing milestone tasks.
- **Code Review Agents**: Specialized agents launched in isolated workspaces via the REST API (or `ah acp` for local execution). They validate quality and **proactively fix** confirmed issues (e.g., by reproducing bugs in tests and fixing them) before reporting back.
- **Research Agent**: Activated if the implementation agent is detected to have abandoned goals due to technical difficulties. It uses web search to find solutions and forks the session from the point of divergence.
- **Anti-Halting Measures**: A set of localized measures that ensure agents (implementation, review, etc.) do not get stuck, transparent to the supervisor.

## Execution Strategies

The Start-Up Agent selects one of five execution strategies based on task analysis:

### ONE-OFF Strategy

For simple tasks that can be completed in a single session without iteration. This includes both coding tasks and conversational Q&A.

**Characteristics:**

- No status.org file created
- Single session
- Direct completion or failure
- No review loop (optional single review pass for coding tasks)

**Sub-types:**

| Sub-type      | Description                      | Detection                                                 |
| ------------- | -------------------------------- | --------------------------------------------------------- |
| Simple coding | Small, well-defined code changes | Imperative request: "Add...", "Fix...", "Update..."       |
| Conversation  | Questions about the codebase     | Interrogative: "How does...", "Where is...", "What is..." |

**Example tasks (coding):**

- "Add a logout button to the navbar"
- "Fix the typo in README.md"
- "Update the version number in package.json"

**Example tasks (conversation):**

- "How does the authentication flow work?"
- "Where are the database migrations defined?"
- "What's the purpose of the AgentFS module?"
- "Explain the architecture of the REST API"

### PLANNING Strategy

For complex tasks requiring structured development with milestones and iterative execution.

**Characteristics:**

- Creates a status.org file with milestones, deliverables, and verification criteria
- Full loop execution (implementation → coordinator → reviews → supervisor)
- Multiple iterations until all milestones complete
- Progress tracked via status file updates

**Example tasks:**

- "Implement user authentication with JWT and social login"
- "Add a real-time notification system"
- "Refactor the database layer to support multiple backends"

### RESEARCH Strategy

For novel tasks requiring domain research before planning.

**Characteristics:**

- Research session conducts web search first
- Synthesizes findings into a research report
- Transitions to PLANNING with research context injected
- Useful for unfamiliar technologies or complex integrations

**Example tasks:**

- "Build a real-time collaboration feature like Google Docs"
- "Integrate with the new OpenAI Assistants API"
- "Add support for WebAuthn passwordless authentication"

### CUSTOM LOOP Strategy

For tasks that benefit from specialized iteration patterns. The Start-Up Agent can modify the loop driver implementation.

**Characteristics:**

- Start-Up Agent reviews example loop driver code
- Can define custom `shouldContinue` and `onIterationEnd` logic
- Supports bounded (max iterations) or unbounded loops
- Useful for exploratory or repetitive tasks

**Example custom loops:**

- **Bug Hunt**: Iterate searching for bugs until none found
- **Spec Validation**: Iterate checking spec compliance until all pass
- **Performance Tuning**: Iterate optimizing until benchmark targets met

```typescript
// Example: Bug Hunt Custom Loop
interface CustomLoop {
  maxIterations?: number;
  shouldContinue(iteration: number, result: IterationResult): Promise<boolean>;
  getPrompt?(iteration: number, context: LoopContext): Promise<string>;
}

const bugHuntLoop: CustomLoop = {
  maxIterations: 10,
  async shouldContinue(iteration, result) {
    return result.bugsFound > 0 && result.bugsFixed > 0;
  },
  async getPrompt(iteration, context) {
    return `Iteration ${iteration}: Search for bugs in ${context.targetPath}.
            Previous iteration found ${context.previousBugs} bugs.`;
  },
};
```

### SPEC_WRITING Strategy

For new products or complex features that require comprehensive specification before implementation. This strategy invokes the automated specification writing process described in [Spec-Writing.md](Spec-Writing.md).

**Characteristics:**

- Triggers the `/quickspec` or `/deepspec` workflow based on project complexity
- Performs market research and technical research using external AI services (Perplexity, ChatGPT, Gemini)
- Generates a complete specification suite (PRD, Architecture, API Contracts, etc.)
- Runs specialized **spec review agents** for critical assessment
- Multiple error correction iterations (1 for quickspec, 3-5 for deepspec)
- Upon completion, automatically transitions to PLANNING with the generated spec

**Example tasks:**

- "Build a credential management system for AI agents"
- "Design a new billing and subscription module"
- "Create a mobile app for managing agent tasks"

**Spec Writing Sub-Loop:**

```
┌─────────────────────────────────────────────────────────────────────────┐
│  SPEC_WRITING: Automated Specification Generation                        │
├─────────────────────────────────────────────────────────────────────────┤
│                                                                          │
│  1. Context Gathering                                                    │
│     - Scan existing specs in specs/Public/                               │
│     - Identify project scope (new product, subsystem, or feature)        │
│     - Find related documents and potential conflicts                     │
│                                                                          │
│  2. Research Phase (deepspec only)                                       │
│     - Market research via Perplexity Deep Research                       │
│     - Technical research via web search                                  │
│     - Competitive analysis                                               │
│     - Industry standards identification                                  │
│                                                                          │
│  3. Document Generation (iterative)                                      │
│     - Generate Tier 1-5 documents per Document Taxonomy                  │
│     - Each document informed by all previously generated documents       │
│     - Collect human feedback asynchronously (via Feedback API)           │
│     - Mark all content as [status:proposed]                              │
│                                                                          │
│  4. Spec Review Loop                                                     │
│     - Launch spec review agents (see Spec Review Agents below)           │
│     - Identify gaps, inconsistencies, infeasible designs                 │
│     - Generate correction report                                         │
│     - Apply corrections (repeat 1-5 times based on mode)                 │
│                                                                          │
│  5. Finalization                                                         │
│     - Update document statuses to [status:draft]                         │
│     - Generate Spec-Index.md with document map                           │
│     - Create initial .status.org for implementation                      │
│     - Transition to PLANNING strategy                                    │
│                                                                          │
└─────────────────────────────────────────────────────────────────────────┘
```

**Mode Selection:**

| Criterion        | quickspec                  | deepspec                                         |
| ---------------- | -------------------------- | ------------------------------------------------ |
| Scope            | Feature or small subsystem | New product or major system                      |
| Research depth   | Web search only            | Deep research + competitive analysis             |
| Documents        | Tier 1-2 (5-8 docs)        | Tier 1-5 (15-30+ docs)                           |
| Error correction | 1 iteration                | 3-5 iterations                                   |
| Duration         | 15-30 minutes              | 1-4 hours                                        |
| External AI      | Standard models            | Extended thinking (GPT Pro, Claude max thinking) |

See [Spec-Writing.md](Spec-Writing.md) for the complete specification writing process, document taxonomy, and stage-specific prompts.

**Browser Automation for Deep Research:**

SPEC_WRITING's research phase uses browser automation to access external AI services:

- [Agent Browser Profiles](Agent-Browsers/Agent-Browser-Profiles.md) provide persistent, named browser profiles with authenticated sessions to research platforms (ChatGPT, Perplexity, Gemini, etc.)
- [Browser Automation](Browser-Automation/README.md) describes Playwright-driven automation running inside Electron, bound to a selected profile
- When authentication expires, the automation window surfaces for user intervention, then resumes

This enables the research agent to conduct deep research across multiple platforms without repeatedly prompting for credentials.

## Execution Loop

The long-horizon execution loop is driven by a simple state machine that launches agents via the REST API (or `ah acp` command for local execution). All agents run as **ACP servers** (not just external programs) because the loop driver may need to send **follow-up messages** to agents when they fail to deliver on their goals—for example, when the agent claims tests pass but verification shows they don't, or when output doesn't conform to the required schema.

### Loop Structure

```
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 0: Launch Start-Up Agent (via REST API or `ah acp`)               │
│                                                                         │
│  Prompt: "Analyze this task and select the best execution strategy:     │
│           ONE-OFF, PLANNING, RESEARCH, CUSTOM LOOP, or SPEC_WRITING.    │
│           Task: <user_prompt>                                           │
│           You may review and modify the loop driver implementation."    │
│                                                                         │
│  → Start-Up Agent analyzes task complexity and characteristics          │
│  → Outputs strategy selection with reasoning                            │
│  → For PLANNING/RESEARCH: Creates or instructs on status.org creation   │
│  → For CUSTOM: Outputs modified loop implementation                     │
│  → For ONE-OFF: Proceeds directly to implementation                     │
│  → For SPEC_WRITING: Invokes spec writing sub-loop, then PLANNING       │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                        (If ONE-OFF, skip to Step 1)
                        (If RESEARCH, conduct research first, then PLANNING)
                        (If SPEC_WRITING, run spec sub-loop, then PLANNING)
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 1: Launch Implementation Agent (via REST API or `ah acp`)         │
│                                                                         │
│  Prompt: "Read the status file at <path> and implement the next         │
│           milestone. Update deliverable checkboxes as you complete      │
│           them. Signal completion by updating the milestone status."    │
│                                                                         │
│  → Loop driver monitors session for completion signal (via SSE or ACP)  │
│  → Anti-halting measures run transparently (stall detection, etc.)      │
│  → Agent may request feedback via the Human Feedback API                │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 2: Launch Coordinator Review Agent (via REST API or `ah acp`)     │
│                                                                         │
│  The coordinator examines the implementation agent's changes and logs   │
│  to determine:                                                          │
│    a) Whether abandonment occurred (agent deviated due to blockers)     │
│    b) Which review agents should be invoked for this milestone          │
│                                                                         │
│  Output: JSON with either:                                              │
│    - { "outcome": "deliver-expert-help", ... } → triggers research      │
│    - { "outcome": "request-reviews", "reviewers": [...] }               │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 3: Launch Review Agents (via REST API or `ah acp`)                │
│                                                                         │
│  Execution modes:                                                       │
│    • SEQUENTIAL: Each reviewer runs in the main workspace, seeing       │
│      fixes from previous reviewers. Simpler but slower.                 │
│                                                                         │
│    • PARALLEL: Requires AgentFS workspace branching. Each reviewer      │
│      gets an isolated copy-on-write workspace via:                      │
│        FsSnapshotProvider::branch_from_snapshot()                       │
│      Fixes are merged after all reviewers complete.                     │
│                                                                         │
│  Each reviewer outputs JSON per the Shared Review Harness schema.       │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 4: Launch Supervisor Agent (via REST API or `ah acp`)             │
│                                                                         │
│  The supervisor:                                                        │
│    1. Merges fixes from review agents (resolving conflicts)             │
│    2. Runs the project test suite to verify integrity                   │
│    3. Updates the status file to reflect progress                       │
│    4. Checks for pending feedback responses                             │
│    5. Decides next action:                                              │
│       - CONTINUE_DEVELOPMENT → loop back to Step 1 (same milestone)     │
│       - NEW_REVIEW_ROUND → loop back to Step 3 (re-review merged code)  │
│       - DEVELOPMENT_COMPLETE → exit loop successfully                   │
│       - NOTIFY_MANAGEMENT → pause for human input (blocking feedback)   │
│       - AWAITING_FEEDBACK → continue other work while waiting           │
│       - STOP_DEVELOPMENT → exit loop with failure                       │
└─────────────────────────────────────────────────────────────────────────┘
```

### Why ACP Instead of Simple Subprocess Execution?

The loop driver uses the [Agent Control Protocol (ACP)](ACP.md) for all agent interactions because:

1. **Verification and Correction**: The driver can send follow-up prompts when agents fail to deliver on their claims. For example:
   - Agent claims "all tests pass" but the loop driver runs verification and finds failures → send correction request with actual test output
   - Reviewer outputs malformed JSON → request schema-compliant output
   - Agent marks deliverable complete but verification criteria fail → request fixes

2. **Structured Communication**: ACP provides typed messages for tool calls, terminal commands, and completion signals—enabling reliable detection of agent state and verification of claims.

3. **Unified Infrastructure**: The same `ah acp` command and ACP client infrastructure handles all agent types (implementation, review, supervisor), simplifying the loop driver implementation.

### Workspace Isolation for Parallel Reviews

When `[code_review] parallel = true`, reviewers need isolated workspaces so they can make changes without interfering with each other. The loop driver handles this by:

1. **Creating a base snapshot** before launching reviewers (calling internal snapshot functions)
2. **Launching reviewer sessions via ACP** - using `_ah/branch_create` to spawn sessions that branch from the snapshot

Since the loop driver is part of the same binary, it calls internal functions directly rather than spawning external processes.

**v1 (Sequential)**: Uses existing `AcpAgentSession` infrastructure:

```rust
// Launch reviewer sessions sequentially using AcpAgentSession
for reviewer in selected_reviewers {
    let config = AcpSessionConfig {
        agent_command: reviewer.agent_command(),
        workspace_dir: Some(workspace_path.clone()),
        initial_prompt: Some(reviewer.prompt.clone()),
        ..Default::default()
    };
    let mut session = AcpAgentSession::new(session_id, config)?;
    session.start().await?;

    // Wait for reviewer to complete, collect JSON output
    let result = wait_for_completion(&mut session).await?;
    reviewer_results.push(parse_reviewer_output(result)?);
}
```

**Future (Parallel with branching)**: Uses ACP extension methods once implemented:

```rust
// Create base snapshot (internal function call)
let snapshot = ah_snapshot_service::take_snapshot(SnapshotRequest {
    workspace: &workspace_path,
    label: Some("pre-review-m3".into()),
    ..Default::default()
}).await?;

// Launch reviewer sessions via _ah/branch_create (see ACP.extensions.md)
for reviewer in selected_reviewers {
    let response = acp_client.request("_ah/branch_create", json!({
        "sessionId": impl_session_id,
        "from": { "snapshotId": snapshot.id },
        "branch": {
            "name": format!("review-{}", reviewer.name),
            "prompt": reviewer.prompt,
            "agents": [{ "type": reviewer.agent_type }],
            "agentStartOptions": { "workingCopy": "worktree" }
        }
    })).await?;
    // response.newSessions contains the ACP session IDs
}
```

The `_ah/branch_create` method (documented in [ACP.extensions.md](../ACP.extensions.md)) handles workspace branching and session creation. Each reviewer works in their own branch, and their changes are merged after completion.

Without CoW filesystem support (AgentFS, ZFS, Btrfs), reviews fall back to sequential execution in the shared workspace.

## Human Feedback Integration

Long-horizon tasks need human oversight without blocking agent execution entirely. The Human Feedback API provides an asynchronous mechanism where:

1. **Agents queue questions**: During execution, agents can request user input via the Feedback API
2. **Users respond at leisure**: Pending feedback requests appear in the UI; users respond when convenient
3. **Responses are delivered**: Feedback is incorporated into subsequent sessions via shareholder feedback messaging

This differs from the `NOTIFY_MANAGEMENT` decision which pauses the loop entirely. With feedback integration, agents can continue working on other aspects while awaiting responses, or the loop can intelligently pause only the blocked work item.

### Feedback Request Types

| Type           | Description               | Response              |
| -------------- | ------------------------- | --------------------- |
| `question`     | Free-form text question   | Text response         |
| `options`      | Multiple choice selection | Selected option ID(s) |
| `confirmation` | Yes/no decision           | Boolean               |
| `information`  | Informational message     | Acknowledgment only   |

### Rich Content via HTML

A picture is worth a thousand words. Feedback requests use **HTML** as the universal rich content format. Agents prepare an HTML document with all necessary resources (images, videos, stylesheets, scripts) in a dedicated feedback directory, and the user views it in their browser.

**Feedback Content Directory Structure:**

```
.ah/feedback/{task_id}/{feedback_id}/
├── index.html              # Main feedback content
├── assets/
│   ├── sidebar-layout.png  # Screenshots, mockups
│   ├── topnav-layout.png
│   ├── comparison-chart.svg
│   └── demo.mp4            # Screen recordings
├── previews/               # Optional: live preview builds
│   ├── sidebar/
│   └── topnav/
└── data/
    └── benchmark.json      # Supporting data files
```

**Content Serving:**

The REST API serves feedback content via a static file handler:

- `GET /api/v1/tasks/{task_id}/feedback/{feedback_id}/` → serves `index.html`
- `GET /api/v1/tasks/{task_id}/feedback/{feedback_id}/assets/*` → serves assets

Users open the feedback URL in their browser and see the full rich content.

### Visual Content Preparation Guidelines

Agents requesting feedback should prepare HTML content to maximize clarity:

1. **UI/UX Decisions**: Generate screenshots or mockups of each option
   - Use browser automation to capture live previews
   - Create side-by-side comparison images
   - Embed iframes for live preview deployments

2. **Architecture Decisions**: Generate diagrams
   - Use Mermaid, PlantUML, or similar tools to create diagrams
   - Embed as inline SVG or rendered images
   - Show data flow, component relationships, or sequence diagrams

3. **Implementation Approaches**: Provide code samples with context
   - Use syntax-highlighted code blocks
   - Show before/after diffs for refactoring options
   - Include benchmark results as charts (Chart.js, etc.)

4. **Deployment/Infrastructure**: Spin up temporary environments
   - Embed iframes to staging/preview URLs
   - Include screenshots of monitoring dashboards

**Example: Agent-Generated Feedback HTML**

```html
<!DOCTYPE html>
<html>
  <head>
    <title>Feedback: Dashboard Layout</title>
    <style>
      .options {
        display: grid;
        grid-template-columns: 1fr 1fr;
        gap: 2rem;
      }
      .option {
        border: 1px solid #ccc;
        padding: 1rem;
        border-radius: 8px;
      }
      .option h3 {
        margin-top: 0;
      }
      .preview {
        width: 100%;
        border: 1px solid #eee;
      }
    </style>
  </head>
  <body>
    <h1>Which dashboard layout should we implement?</h1>

    <div class="options">
      <div class="option" data-option-id="sidebar">
        <h3>Option A: Sidebar Navigation</h3>
        <p>Fixed sidebar with collapsible sections</p>
        <h4>Desktop View</h4>
        <img src="assets/sidebar-layout.png" alt="Sidebar layout desktop" />
        <h4>Mobile View</h4>
        <img src="assets/sidebar-mobile.png" alt="Sidebar layout mobile" />
        <h4>Live Preview</h4>
        <iframe src="previews/sidebar/" class="preview" height="400"></iframe>
      </div>

      <div class="option" data-option-id="topnav">
        <h3>Option B: Top Navigation</h3>
        <p>Horizontal nav bar with dropdown menus</p>
        <h4>Desktop View</h4>
        <img src="assets/topnav-layout.png" alt="Top nav layout desktop" />
        <h4>Mobile View</h4>
        <img src="assets/topnav-mobile.png" alt="Top nav layout mobile" />
        <h4>Live Preview</h4>
        <iframe src="previews/topnav/" class="preview" height="400"></iframe>
      </div>
    </div>

    <h2>Comparison</h2>
    <table>
      <tr>
        <th>Aspect</th>
        <th>Sidebar</th>
        <th>Top Nav</th>
      </tr>
      <tr>
        <td>Screen real estate</td>
        <td>Less horizontal</td>
        <td>Less vertical</td>
      </tr>
      <tr>
        <td>Mobile UX</td>
        <td>Hamburger menu</td>
        <td>Bottom tabs possible</td>
      </tr>
    </table>
    <img src="assets/comparison-chart.svg" alt="UX metrics comparison" />
  </body>
</html>
```

### Agent Feedback SDK

Agents use a simple SDK to request feedback. The SDK handles creating the feedback directory and registering the request with the loop driver.

```typescript
interface FeedbackRequest {
  type: 'question' | 'options' | 'confirmation' | 'information';
  question: string;
  // For 'options' type: list of selectable options
  options?: Array<{ id: string; label: string }>;
  // Path to HTML content directory (relative to workspace)
  // If provided, user sees rich content; otherwise just the question text
  contentDir?: string;
  // Max wait time before auto-cancelling
  timeout?: string;
}

// Blocking style (pauses agent until response)
const response = await feedback.ask({
  type: 'options',
  question: 'Which authentication method should we use?',
  options: [
    { id: 'jwt', label: 'JWT Tokens' },
    { id: 'sessions', label: 'Session Cookies' },
  ],
  // Agent has prepared HTML content at this path
  contentDir: '.ah/feedback/current/auth-method',
  timeout: '24h',
});

if (response.selectedOptions.includes('jwt')) {
  // Implement JWT auth
}

// Non-blocking style (continues execution)
const requestId = await feedback.queue({
  type: 'confirmation',
  question: 'Proceed with database migration?',
  contentDir: '.ah/feedback/current/migration-plan',
});

// Agent continues other work...
// Check later or let supervisor handle response
```

**Workflow for preparing feedback content:**

```typescript
// 1. Create feedback content directory
const feedbackDir = '.ah/feedback/current/auth-method';
await fs.mkdir(`${feedbackDir}/assets`, { recursive: true });

// 2. Generate visual assets
await captureScreenshot('http://localhost:3000/jwt-demo', `${feedbackDir}/assets/jwt-flow.png`);
await captureScreenshot(
  'http://localhost:3000/session-demo',
  `${feedbackDir}/assets/session-flow.png`,
);
await renderMermaid(architectureDiagram, `${feedbackDir}/assets/comparison.svg`);

// 3. Write HTML content
await fs.writeFile(
  `${feedbackDir}/index.html`,
  `
  <!DOCTYPE html>
  <html>
  <head><title>Authentication Method</title></head>
  <body>
    <h1>Which authentication method should we use?</h1>
    <div class="options">
      <div data-option-id="jwt">
        <h2>JWT Tokens</h2>
        <img src="assets/jwt-flow.png" alt="JWT auth flow">
        <p>Stateless, good for APIs and mobile apps.</p>
      </div>
      <div data-option-id="sessions">
        <h2>Session Cookies</h2>
        <img src="assets/session-flow.png" alt="Session auth flow">
        <p>Traditional approach, simpler server-side.</p>
      </div>
    </div>
  </body>
  </html>
`,
);

// 4. Request feedback (SDK moves content to permanent location)
const response = await feedback.ask({
  type: 'options',
  question: 'Which authentication method should we use?',
  options: [
    { id: 'jwt', label: 'JWT Tokens' },
    { id: 'sessions', label: 'Session Cookies' },
  ],
  contentDir: feedbackDir,
  timeout: '24h',
});
```

### Feedback Recording

Feedback events are recorded in two places to maintain a complete audit trail:

#### 1. Status File Recording

Feedback requests and responses are appended to the task's status file under a dedicated section:

```org
* Feedback Log

** [2024-01-15 10:23] FEEDBACK_REQUESTED: auth-method-choice
:PROPERTIES:
:FEEDBACK_ID: fb-a1b2c3
:SESSION_ID: sess-xyz789
:ITERATION: 3
:TYPE: options
:STATUS: pending
:END:

Question: Which authentication method should we use?
Options:
- jwt: JWT Tokens
- sessions: Session Cookies

** [2024-01-15 14:45] FEEDBACK_RESPONDED: auth-method-choice
:PROPERTIES:
:FEEDBACK_ID: fb-a1b2c3
:RESPONDED_BY: user@example.com
:END:

Response: jwt
Comment: "JWT is better for our mobile app plans"
```

This ensures:

- Full audit trail of human decisions during development
- Context preservation for future sessions reviewing the task history
- Ability to understand why certain implementation choices were made

#### 2. Session System Messages

When a feedback response is received, it is delivered to relevant sessions as a **system message**:

```typescript
// System message format delivered to sessions
interface FeedbackSystemMessage {
  type: 'feedback_response';
  feedbackId: string;
  originalQuestion: string;
  response: {
    selectedOptions?: string[];
    text?: string;
    confirmed?: boolean;
  };
  respondedBy: string;
  respondedAt: string;
  userComment?: string; // Optional explanation from the user
}
```

The loop driver determines which sessions receive the feedback:

- **Requesting session** (if still active): Receives immediate follow-up message via ACP
- **Supervisor session**: Always receives feedback for decision-making
- **Next implementation session**: Receives feedback in initial context if relevant to current milestone

### Feedback Delivery

When a user responds to a feedback request:

1. Response is persisted to the task's feedback queue
2. **Status file is updated** with the response (see Recording section above)
3. SSE event is broadcast (`feedback_responded`)
4. Loop driver detects response
5. **System message is delivered** to relevant active sessions via ACP
6. Next relevant session receives response in initial context

The existing shareholder feedback mechanism is extended to handle asynchronous feedback responses. Responses can be incorporated by:

- **Supervisor injection**: Supervisor includes feedback in the next implementation session's context
- **Session prompt augmentation**: Loop driver appends feedback to the session's initial prompt
- **Follow-up message**: For active sessions, feedback is sent as a follow-up user message via ACP
- **System message**: Feedback delivered as a structured system message (see above)

### REST API Endpoints

See [REST-Service/API.md](REST-Service/API.md) for the full API specification. Key endpoints:

- `POST /api/v1/tasks/{id}/feedback` - Agent creates feedback request
- `GET /api/v1/tasks/{id}/feedback` - List pending feedback requests
- `POST /api/v1/tasks/{id}/feedback/{fid}/respond` - User submits response
- `DELETE /api/v1/tasks/{id}/feedback/{fid}` - Agent withdraws request
- `GET /api/v1/tasks/{id}/feedback/{fid}/` - Serve feedback HTML content (index.html)
- `GET /api/v1/tasks/{id}/feedback/{fid}/*` - Serve feedback assets (images, videos, etc.)

## Agent Anti-Halting

Anti-halting is a set of localized measures that allow the task implementation agent (and others) to reach completion without halting. The loop driver (not the supervisor agent) applies these measures transparently to all agent sessions. See [Agent Anti-Halting](Agent-Anti-Halting.md).

## Start-Up Agent (Step 0)

The Start-Up Agent is the first agent launched when a task is created. It analyzes the user's prompt and selects the appropriate execution strategy.

### Role and Responsibilities

1. **Task Analysis**: Evaluate task complexity, scope, and characteristics
2. **Strategy Selection**: Choose ONE-OFF, PLANNING, RESEARCH, or CUSTOM LOOP
3. **Loop Customization**: For CUSTOM strategy, modify the loop driver implementation
4. **Initial Setup**: For PLANNING/RESEARCH, initiate status file creation or research session

### Start-Up Agent Prompt

The Start-Up Agent prompt is structured for **LLM API cache efficiency**. Modern LLM APIs (including Anthropic's) cache prompts from the prefix—if the beginning of a prompt matches a previously seen prompt, those tokens get cache hits at reduced cost. Since every Start-Up Agent session reviews the same framework documentation and loop driver code, we structure the prompt with:

1. **Static content first** (strategy docs, loop driver code) — identical across all sessions, maximizes cache hits
2. **Task-specific content last** (user prompt, repo context) — varies per session, only these tokens are charged at full price

```text
# ═══════════════════════════════════════════════════════════════════════════════
# STATIC SECTION (cached across sessions)
# ═══════════════════════════════════════════════════════════════════════════════

You are the Start-Up Agent for Agent Harbor's long-horizon task execution system.

## Execution Strategies

Your role is to analyze the user's task and determine the best execution strategy:

### 1. ONE-OFF
Simple tasks that can be completed in a single session. Includes both coding and conversation.
- No planning document needed
- Direct execution or Q&A
- No review loop (optional single review pass for coding)

Sub-types:
- **Simple coding**: Small code changes ("Add...", "Fix...", "Update...")
- **Conversation**: Questions about the codebase ("How does...", "Where is...", "What is...")

Example coding tasks:
- "Add a logout button to the navbar"
- "Fix the typo in README.md"

Example conversations:
- "How does the authentication flow work?"
- "Where are the database migrations defined?"

### 2. PLANNING
Complex tasks requiring structured development with milestones.
- Creates a status.org file with milestones, deliverables, verification criteria
- Full loop execution (implementation → coordinator → reviews → supervisor)
- Multiple iterations until all milestones complete

Example tasks:
- "Implement user authentication with JWT and social login"
- "Add a real-time notification system"
- "Refactor the database layer to support multiple backends"

### 3. RESEARCH
Novel tasks requiring domain research before planning.
- Research session conducts web search first
- Synthesizes findings into a research report
- Transitions to PLANNING with research context injected

Example tasks:
- "Build a real-time collaboration feature like Google Docs"
- "Integrate with the new OpenAI Assistants API"
- "Add support for WebAuthn passwordless authentication"

### 4. CUSTOM LOOP
Tasks that benefit from specialized iteration patterns.
- You may review and modify the loop driver implementation below
- Define custom `shouldContinue` and `onIterationEnd` logic
- Supports bounded (max iterations) or unbounded loops

Example custom loops:
- Bug Hunt: Iterate searching for bugs until none found
- Spec Validation: Iterate checking spec compliance until all pass
- Performance Tuning: Iterate optimizing until benchmark targets met

### 5. SPEC_WRITING
New products or complex features requiring comprehensive specification before implementation.
- Triggers `/quickspec` or `/deepspec` workflow based on project complexity
- Performs market research and technical research using external AI services
- Generates complete specification suite (PRD, Architecture, API Contracts, etc.)
- Runs specialized spec review agents for critical assessment
- Upon completion, automatically transitions to PLANNING

Example tasks:
- "Build a credential management system for AI agents"
- "Design a new billing and subscription module"
- "Create a mobile app for managing agent tasks"

Triggers for SPEC_WRITING:
- Task describes a "new product", "new system", or "new module"
- Task requires significant architectural decisions not covered by existing specs
- Task involves multiple user types, complex workflows, or compliance requirements
- No existing specification covers the requested functionality

## Loop Driver Framework

Below is the TypeScript loop driver implementation. For CUSTOM LOOP strategy, you may
modify this code to implement task-specific iteration patterns.

${loop_driver_code}

## Repository Context

${repo_context}

## Output Format

Analyze the task and respond with JSON in /tmp/startup_decision.json:

{
  "strategy": "ONE_OFF | PLANNING | RESEARCH | CUSTOM | SPEC_WRITING",
  "reasoning": "Explanation of why this strategy was selected",
  "custom_loop": null | { /* Modified loop implementation for CUSTOM strategy */ },
  "planning_hints": null | {
    "suggested_milestones": ["M1: ...", "M2: ..."],
    "estimated_complexity": "low | medium | high",
    "key_technical_challenges": ["challenge1", "challenge2"]
  },
  "research_questions": null | ["question1", "question2"],
  "spec_writing": null | {
    "mode": "quickspec | deepspec",
    "scope": "product | subsystem | feature",
    "document_tiers": [1, 2] | [1, 2, 3, 4, 5],
    "research_areas": ["market", "technical", "compliance"]
  }
}

# ═══════════════════════════════════════════════════════════════════════════════
# TASK-SPECIFIC SECTION (not cached, varies per session)
# ═══════════════════════════════════════════════════════════════════════════════

## User's Task

${task_prompt}
```

**Variables:**

- `${loop_driver_code}`: Reference loop driver implementation (TypeScript) — **static**, included in cached prefix
- `${repo_context}`: Summary of repository structure, languages, and patterns — **static per repository**, included in cached prefix
- `${task_prompt}`: The user's original task description — **dynamic**, not cached

**Caching Note:** The prompt is structured for maximum cache efficiency:

1. Strategy documentation and loop driver code are identical across all sessions
2. Repository context is identical across all tasks in the same repository
3. Only the user's task prompt varies per session

This means for multiple tasks in the same repository, only the final task prompt incurs full token costs. The substantial framework code and repo context benefit from prompt caching.

### Strategy Selection Criteria

| Criterion          | ONE-OFF                     | PLANNING               | RESEARCH                | CUSTOM                | SPEC_WRITING                  |
| ------------------ | --------------------------- | ---------------------- | ----------------------- | --------------------- | ----------------------------- |
| Request type       | Imperative or interrogative | Imperative             | Imperative              | Imperative            | Imperative                    |
| Task scope         | Single file/feature or Q&A  | Multiple files/systems | Unknown domain          | Iterative/exploratory | New product/major system      |
| Estimated time     | < 1 hour                    | Hours to days          | Needs research first    | Variable              | Days to weeks                 |
| Clear requirements | Yes                         | Yes                    | No                      | Partially             | No (to be defined)            |
| Iteration pattern  | None                        | Standard loop          | Standard after research | Custom logic          | Spec review loop → PLANNING   |
| Status file        | No                          | Yes                    | Yes (after research)    | Optional              | Generated after spec complete |
| Existing specs     | Cover the task              | Cover the task         | Partial coverage        | Partial coverage      | No coverage                   |
| Output             | Code changes or answers     | Code + status updates  | Research report → code  | Variable              | Spec suite → code             |

**Detecting conversation requests**: The Start-Up Agent recognizes questions about the codebase by their interrogative form ("How does...", "Where is...", "What is...", "Why does...", "Can you explain..."). These are handled as ONE-OFF conversations without code review.

## Implementation Agent (Step 1)

The implementation agent is the primary coding agent that executes milestone work. See [Implementation-Agent.md](Implementation-Agent.md) for the full prompt specification.

The implementation agent is launched with a prompt instructing it to:

1. Read the status file and understand the current milestone goals
2. Implement the required deliverables
3. Update deliverable checkboxes as work is completed
4. Run verification criteria to confirm correctness
5. Signal completion by updating the milestone status

### Completion Detection

The loop driver monitors the ACP session for completion signals:

1. **Explicit Signal**: Agent updates milestone status to "completed" in the status file
2. **Session End**: Agent terminates normally (exit code 0)
3. **Implicit Idle**: Agent produces no tool calls for a configured duration (with anti-halting measures having been attempted)

Upon detecting completion, the loop driver proceeds to Step 2 (Coordinator).

## Supervisor Agent (Step 4)

The Supervisor Agent is invoked after all review agents complete. It is **stateless**—each invocation is a fresh session that analyzes the current state and makes a decision.

### Role and Responsibilities

The Supervisor Agent's lifecycle is:

1. **Analyze Context**: It examines:
   - Original changeset from the implementation agent
   - Diffs and JSON reports from Code Review Agents
   - Patches generated by reviewers (files to merge)
   - Current `.status.org` file
2. **Merge Fixes**: Apply reviewer patches, resolving conflicts if multiple reviewers modified the same files
3. **Verify Integrity**: Run the project's full test suite to ensure merged changes don't break the build
4. **Update Status**: Reflect progress in the `.status.org` file
5. **Decide Next Step**:
   - **Continue Current Milestone**: If work is incomplete or needs more iteration
   - **Next Milestone**: If all verification criteria are met
   - **New Review Round**: If merged changes are substantial and need re-verification
   - **Notify Management**: If human input is needed
   - **Stop Development**: If insurmountable blockers are encountered
6. **Terminate**: The supervisor session ends. The loop driver reads its decision and proceeds accordingly.

### Coordinator Review Agent (Step 2)

The coordinator review agent is the first agent launched after the implementation agent completes. Its dual responsibility is to:

1. **Detect abandonment**: Determine if the implementation agent deviated from the plan due to technical blockers (in which case, research intervention is needed)
2. **Select reviewers**: If no abandonment, decide which specialized review agents should examine the changes

This two-in-one design avoids launching expensive review loops when the implementation work needs research intervention first.

### Coordinator Prompt

```text
Your role is Senior Engineering Manager

# CONTEXT

## Initiative Description and Status
${baseline_status_file_content}

## Code Changes for Review (Diff Summary)
${diff_summary}

## Agent Execution Logs
${agent_logs}

# TASK
The above logs and code changes were produced by an AI coding agent (e.g., Claude Code, Codex) working on the cited initiative with the cited status as a starting point.

Analyze the logs and code changes against the initiative description and status. Determine if the implementation agent has DEVIATED from the plan due to a blocking technical challenge.

CRITERIA for ABANDONMENT:
1. The agent is looping on the same error or issue.
2. The agent has explicitly noted a blocker in its logs (e.g., "cannot implement X because...").
3. The agent has explicitly described the milestone goal as too difficult and complicated and has opted for an alternative simpler solution that doesn't meet the milestone goals.
4. The current code drift is unrelated to the milestone goals (tangential refactoring).

If ABANDONMENT is detected, produce a STANDALONE RESEARCH BRIEF for an external expert:
- Describe the specific technical context (files, lines, APIs involved). Be mindful that the external expert won't have access to our codebase, so make sure to provide enough context for understanding the problem.
- Explain *why* the implementation agent failed (the gap between intent and reality).
- Formulate 2-3 precise research questions that, if answered, would unblock development.
- Do NOT include generic instructions like "search the web". Focus on the *problem*.

Pass the research brief as stdin to the `ah agent ask-expert` command. The command will return the expert feedback on stdout.

Branching points in the log represent moments in time where we have taken a complete file system and memory state snapshot of the AI coding agent, allowing us to fork the coding session at that point in time. Pick the best branching point ID from the agent logs to deliver the helpful feedback from the expert, so the coding agent can resume work from the point in time just before deviating from the plan.

If ABANDONMENT is not detected, your task is to decide which of the following code review specialists should perform review of the code changes:

{code_review_agent_names_and_descriptions}

To complete your task, you must create a JSON file `/tmp/task_output.json` with one of the following outcomes:

{
    "outcome": "deliver-expert-help",
    "branch_point_id": "<BRANCH_POINT_ID>",
    "expert_feedback": "<EXPERT_FEEDBACK>"
}

or

{
    "outcome": "request-reviews",
    "reviewers": ["<CODE_REVIEWER_NAME>", ...]
}
```

**Variables:**

- `${baseline_status_file_content}`: Full content of the long-horizon task `.status.org`, as it existed at the beginning of the coding session of the implementation agent (before the code changes).
- `${agent_logs}`: Full session transcript from the implementation agent session, interleaved with branching point IDs.
- `${diff_summary}`: A compressed summary of file changes made in the current session.
- `${code_review_agent_names_and_descriptions}`: A list of code review agents and their descriptions. The list combines the standard code review agents shipped with Agent Harbor with any custom code review agents specified in the repository configuration. This list includes only code review agents that don't use the `always` trigger and the description provides the conditions under which the code review agent should be selected.

If abandonment is detected:

1. **Research Agent** is launched (with web search access).
2. It investigates the technical challenge.
3. It creates a **forked session** via the REST API (using `POST /api/v1/sessions` with `from_snapshot` parameter) from the "best moment" (the branch point) where the implementation agent took a wrong turn.
4. It injects targeted, helpful instructions to unstuck the agent.

### Continuity Artifacts (Domain Memory)

Long-horizon tasks routinely require multiple _revisions_ (restarts, retries, or time-travel forks). Continuity across revisions is one of the highest-leverage reliability improvements: it prevents the implementation agent from repeatedly re-deriving basic “domain facts” (paths, ports, formats, contract constraints) and keeps the context window small by offloading details to files.

This spec therefore standardizes a minimal, supervisor-generated “domain memory” bundle, scoped to a single milestone (or single benchmark trial), that is persisted across revisions and referenced by pointer in the next revision’s prompt.

#### Artifacts

The supervisor SHOULD write the following artifacts in a stable, agent-readable location (e.g. `.ah/supervisor/<session>/<milestone>/...` or the per-trial logs mount):

1. `task_contract.json` (per milestone/trial)
   - Purpose: a compact, machine-readable contract extracted from the public task instruction and/or milestone spec.
   - Inputs MUST be limited to agent-visible sources (e.g. milestone text, repository files, explicit CLI flags).
   - MUST NOT include hidden verifier output, hidden tests, or “answer keys”.

2. `attempt_summary.json` (per revision attempt)
   - Purpose: record what changed, what failed, and what to do next, with file pointers (logs, local verification).
   - SHOULD include a small set of structured fields that are stable across tasks so other tooling can consume it.

#### Minimal Schema (Recommended)

`task_contract.json`:

```json
{
  "schema_version": 1,
  "generated_at": "2026-01-02T00:00:00Z",
  "milestone_or_task": "M3",
  "instruction_sha256": "…",
  "paths": ["/app/result.txt"],
  "ports": [5328],
  "format_tokens": ["jsonl", "csv"]
}
```

`attempt_summary.json`:

```json
{
  "schema_version": 1,
  "attempt": 2,
  "started_at": "2026-01-02T00:00:00Z",
  "finished_at": "2026-01-02T00:10:00Z",
  "outcome": "failed",
  "files": {
    "instruction": "/logs/agent/supervisor/attempt-02/instruction.txt",
    "codex_log": "/logs/agent/supervisor/attempt-02/codex.txt",
    "verify_last": "/logs/agent/supervisor/attempt-02/verify-last.txt"
  },
  "probes": [{ "name": "file exists: /app/result.txt", "required": false, "status": "FAIL" }],
  "next_step": "Create /app/result.txt and rerun local verification."
}
```

#### Prompt Injection Contract

When launching a new revision, the supervisor SHOULD prepend a bounded “DOMAIN MEMORY” block (≤ ~1–2k chars) that:

- Points to `task_contract.json`.
- Points to the prior attempt’s `attempt_summary.json` and `verify-last.txt` (or equivalent verifier-output summary).
- Includes only a _short_ human-readable summary (no large logs inline).

This enables continuity even if the implementation agent must be restarted each revision.

#### Non-Leaky Invariants

To keep the method general and evaluation-safe, supervisors MUST follow these rules:

- `task_contract.json` MUST be derivable from agent-visible inputs (task instruction, repository files, explicit run config).
- `attempt_summary.json` MUST NOT include hidden verifier stdout/stderr or expected outputs from hidden tests.
- If a “black-box verifier” exists, the supervisor MAY surface only sanitized signals (e.g. pass/fail and non-revealing metadata), but MUST NOT expose hidden test content.

### Coordinator Decision Flow (Step 2)

The Coordinator examines the implementation agent's work and decides the next action:

```mermaid
flowchart TD
    start[Coordinator Launch] --> analyze[Analyze Changes & Logs]
    analyze --> abandonment{Abandonment Detected?}

    abandonment -->|Yes| research[Output: deliver-expert-help]
    research --> done_coord[Coordinator Done]

    abandonment -->|No| select[Select Reviewers]
    select --> output[Output: request-reviews]
    output --> done_coord
```

### Supervisor Decision Flow (Step 4)

The Supervisor merges reviewer fixes and decides how to proceed:

```mermaid
flowchart TD
    start[Supervisor Launch] --> merge[Merge Reviewer Fixes]
    merge --> test[Run Test Suite]
    test --> pass{Tests Pass?}

    pass -->|No| fix[Fix or Revert]
    fix --> test

    pass -->|Yes| update[Update Status File]
    update --> decision{Decision?}

    decision -->|Continue Milestone| continue[CONTINUE_DEVELOPMENT]
    decision -->|Next Milestone| next[CONTINUE_DEVELOPMENT]
    decision -->|Re-Review| review[NEW_REVIEW_ROUND]
    decision -->|All Done| complete[DEVELOPMENT_COMPLETE]
    decision -->|Need Help| notify[NOTIFY_MANAGEMENT]
    decision -->|Fatal| stop[STOP_DEVELOPMENT]

    continue --> done_sup[Supervisor Done]
    next --> done_sup
    review --> done_sup
    complete --> done_sup
    notify --> done_sup
    stop --> done_sup
```

### Status File Integration

The loop driver orchestrates work through **status files** (`.status.org`) that track implementation progress. See [Status-Files.md](Status-Files.md) for the complete specification.

#### Implementation Agent Responsibility

Implementation agents are responsible for keeping status files up to date. The loop driver monitors these updates to detect completion and progress.

### Supervisor Prompts

The supervisor uses structured prompts to analyze situations:

# Supervisor Prompt (Team Lead)

```text
You are the **Software Development Team Lead**.

Your objective is to **drive the project forward** by accepting/refining work, incorporating management feedback, and maintaining the development plan (`${status_file_path}`).

# CONTEXT

## Project Status (${status_file_path})
${current_status_file_content}

## Baseline Status (${status_file_path} snapshot)
${baseline_status_file_content}

## Implementation Changes (Diff Summary)
${diff_summary}

## Reviewer Outputs
The reviewers have analyzed the code. For each reviewer, you will see their feedback and any patch they generated.
${reviewer_outputs}
(Format: `Agent Name`: `[Feedback]` -> `[Patch Path]`)

## Feedback from Higher Management
${management_feedback}
(Feedback provided by the user)

# YOUR TASK AND RESPONSIBILITIES

1. **Review & Merge**:
   - Analyze the reviewer reports and their proposed patches.
   - You may use tools (including web search) to verify claims or check best practices if a reviewer's comment is ambiguous.
   - **Apply the patches** that improve quality/correctness. You are the final gatekeeper.
   - **Previous Work**: Some of the patches may already be applied. Distinct check before applying.

2. **Verify Integrity (CRITICAL)**:
   - After merging patches, you **MUST run the project's full test suite**.
   - Do not rely on previous results; the detailed interaction of patches might break the build.
   - If tests fail, you must fix the issues (by editing code or reverting the bad patch) before proceeding.

3. **Update Plan**:
   - Update `${status_file_path}` to reflect verified progress.
   - Based on management feedback, you may need to add new outstanding tasks, revisit completed milestones, or define entirely new deliverables and verification goals.

4. **Decide Next Step**:
   - If you merged significant changes, use `NEW_REVIEW_ROUND` to let the reviewers double-check the integrated result.
   - Otherwise, proceed with the lifecycle.

# DECISION MATRIX

- **NEW_REVIEW_ROUND**:
  - Significant code was merged (patches applied).
  - You want reviewers to re-validate the *integrated* state to ensure no regressions.

- **CONTINUE_DEVELOPMENT**:
  - Verification passed.
  - Plan is clear.
  - Proceed to next milestone or continue current one.

- **DEVELOPMENT_COMPLETE**:
  - All goals in `.status.org` are marked as completed.
  - No blocking issues remain.

- **NOTIFY_MANAGEMENT**:
  - Significant issues exist that make following the plan difficult.
  - You need to raise a flag asynchronously.

- **STOP_DEVELOPMENT**:
  - Unsurmountable technical blocks.
  - Clear contradictions in specifications that prevent any valid progress.
  - Safety/Security failures that cannot be fixed.

# OUTPUT FORMAT (JSON)

Produce a JSON object in `/tmp/supervisor_decision.json`.


{
  "decision": "CONTINUE_DEVELOPMENT | NEW_REVIEW_ROUND | DEVELOPMENT_COMPLETE | NOTIFY_MANAGEMENT | STOP_DEVELOPMENT",
  "reasoning": "Explanation of the decision",
  "notification_message": "Message to management (required if NOTIFY or STOP)",
  "status_file_updated": true
}
```

**Variables:**

- `${status_file_path}`: The absolute path to the status file (usually ending in `.status.org`).
- `${current_status_file_content}`: Current content of the status file (includes recent agent edits).
- `${baseline_status_file_content}`: Content of `.status.org` before the current run.
- `${diff_summary}`: Concise summary of code changes this session.
- `${reviewer_outputs}`: Consolidated list of reviewer name, json output, and path to the generated patch file (if any).
- `${management_feedback}`: A list of messages/interventions from the user.

## Automated Code Review (Step 3)

After the Coordinator (Step 2) determines which reviewers are needed, the loop driver launches those review agents. Each agent focuses on a specific quality aspect. Crucially, following the **"Fix, Don't Just Complain"** philosophy, reviewers are expected to **confirm findings** (e.g., by creating a reproduction test case) and **implement fixes** directly in their workspace. They report back with the specific improvements made.

### Sequential vs Parallel Execution

The loop driver supports two execution modes for review agents:

**Sequential Mode** (`[code_review] parallel = false`):

- Reviewers run one at a time in the main workspace
- Each reviewer sees fixes applied by previous reviewers
- Simpler to implement, no workspace isolation required
- Slower overall execution time

**Parallel Mode** (`[code_review] parallel = true`):

- Requires [FS Snapshot](FS-Snapshots/FS-Snapshots-Overview.md) support (AgentFS, ZFS, or Btrfs)
- Each reviewer gets an isolated copy-on-write workspace branch
- Reviewers run concurrently, reducing wall-clock time
- Fixes must be merged after all reviewers complete (potential conflicts)
- Falls back to sequential if CoW filesystem unavailable

### Execution & Verification Loop

The system "drives" the code review agents via the **Agent Control Protocol (ACP)**. This ensures reliable, structured output that can be mechanically aggregated.

1. **Launch**: The system acts as an ACP client, starting a new session with the reviewing agent. It sends the [Shared Review Harness](Code-Review-Agents/Shared-Review-Harness.md) prompt, injecting a target path for the output file (e.g., `${output_file} = /tmp/ah_review_result.json`).
2. **Verification Loop**:
   - **On Turn End**: The system waits for the agent to signal completion (or pause for input).
   - **Check Output**: The system inspects `${output_file}` in the agent's workspace.
   - **Validate Schema**: The content is parsed against the stricter JSON schema defined in the harness.
   - **Done (Pass)**: If the file exists and is valid JSON, the agent is terminated, and the result is accepted.
   - **Nudge (Fail)**: If the file is missing or invalid, the system sends an automated follow-up user message via ACP:
     > "System Error: The output file `${output_file}` was not found or contains invalid JSON. Please ensure you write the final report to this file matching the required schema. Errors: <ValidationErrors>"
   - **Retry**: The agent is given another turn to correct the output. This repeats up to a configured limit (e.g., 3 retries) before the review is marked as "failed" (infrastructure failure).

Full prompt specifications and design rationale are documented in the [Code-Review-Agents](Code-Review-Agents/Code-Review-Agents-Overview.md) directory. All review agents use the [Shared Review Harness](Code-Review-Agents/Shared-Review-Harness.md) which establishes output schema, evidence requirements, and safety guardrails.

### Team Lead Verification

While the Team Lead orchestrates the process, the system enforces a final integrity check:

- **Decision Verification**: The system verifies the JSON output in `/tmp/supervisor_decision.json`.
- **State Enforcement**: If the Team Lead applied any patches (or modified code), the system **runs the full project test suite**.
  - **On Failure**: The system "nudges" the Team Lead (via ACP) to fix the broken build, providing test logs. It allows a limited number of retries before fully restarting the team lead session.
  - **On Success**: The decision is accepted and executed.

### Review Agent Types

| Agent                                                                           | Focus                        | Blocking    | Prompt Specification                                                   |
| ------------------------------------------------------------------------------- | ---------------------------- | ----------- | ---------------------------------------------------------------------- |
| [Goal Adherence](Code-Review-Agents/Goal-Adherence-Reviewer.md)                 | Milestone requirements match | Yes         | Verify deliverables are actually met, catch "demo shortcuts"           |
| [Test Integrity](Code-Review-Agents/Test-Integrity-Reviewer.md)                 | Anti-cheating                | Yes         | Detect weakened assertions, stubbed tests, CI gaming                   |
| [Security](Code-Review-Agents/Security-Reviewer.md)                             | Vulnerabilities              | Yes         | OWASP Top 10, injection, auth bypass, crypto misuse                    |
| [Dependency Hygiene](Code-Review-Agents/Dependency-Hygiene-Reviewer.md)         | Supply chain                 | Warn        | Version drift, package hallucinations, risky installs                  |
| [Architecture & Layering](Code-Review-Agents/Architecture-Layering-Reviewer.md) | Module boundaries            | Warn        | Layering violations, cycles, cross-platform leaks                      |
| [Duplication & DRY](Code-Review-Agents/Duplication-DRY-Reviewer.md)             | Code clones                  | Warn        | Repeated logic, clone-and-tweak patterns                               |
| [Performance](Code-Review-Agents/Performance-Reviewer.md)                       | Algorithms                   | Conditional | Asymptotic regressions, unbounded growth (blocking only with evidence) |
| [Concurrency](Code-Review-Agents/Concurrency-Reviewer.md)                       | Threading                    | Warn        | Deadlocks, races, unnecessary complexity                               |
| [Idioms & Conventions](Code-Review-Agents/Idioms-Conventions-Reviewer.md)       | Best practices               | No          | Project style, ecosystem patterns                                      |
| [Compatibility Policy](Code-Review-Agents/Compatibility-Policy-Reviewer.md)     | Breaking changes             | Warn        | Unnecessary compat layers, undocumented breaks                         |
| [Corner Cases](Code-Review-Agents/Corner-Cases-Reviewer.md)                     | Real-world assumptions       | Warn        | Time, filesystem, network, encoding assumptions                        |
| [Accessibility](Code-Review-Agents/Accessibility-Reviewer.md)                   | UI/TUI a11y                  | Warn        | Keyboard nav, screen reader, visual accessibility                      |

### Spec Review Agents (SPEC_WRITING Strategy)

During the SPEC_WRITING strategy, a different set of review agents critically assess the generated specifications. These agents focus on specification quality rather than code quality.

| Agent                 | Focus                    | Blocking | Review Criteria                                                                   |
| --------------------- | ------------------------ | -------- | --------------------------------------------------------------------------------- |
| Business Alignment    | Strategic fit            | Yes      | Does the spec align with stated business goals? Are success metrics measurable?   |
| Technical Feasibility | Implementability         | Yes      | Can the proposed architecture meet requirements? Are there hidden dependencies?   |
| Completeness          | Coverage                 | Yes      | Are there requirements without acceptance criteria? Components without ownership? |
| Consistency           | Cross-document coherence | Yes      | Do all documents use consistent terminology? Do references resolve?               |
| Scope Creep           | Complexity management    | Warn     | Is there unnecessary complexity? Are there features that don't serve the goals?   |
| Security Posture      | Threat coverage          | Warn     | Does the threat model cover all attack surfaces? Are mitigations adequate?        |
| User Experience       | UX coherence             | Warn     | Do user flows make sense? Are edge cases handled gracefully?                      |
| Testability           | Verification coverage    | Warn     | Are acceptance criteria objectively verifiable? Is test strategy adequate?        |

**Spec Review vs Code Review:**

| Aspect            | Spec Review (SPEC_WRITING)         | Code Review (PLANNING/Implementation) |
| ----------------- | ---------------------------------- | ------------------------------------- |
| Input             | Generated specification documents  | Implementation code changes           |
| Output            | Consistency report + corrections   | Review JSON + patches                 |
| Iterations        | 1-5 passes until issues resolved   | Per-milestone review rounds           |
| Blocking criteria | High-severity inconsistencies      | Failed tests, security issues         |
| External research | May consult standards, competitors | Limited to technical references       |

### Review Agent Configuration

```yaml
review_agents:
  # Blocking reviews - must pass for milestone to advance
  - name: goal_adherence
    model: sonnet
    blocking: true
    prompt_file: Code-Review-Agents/Goal-Adherence-Reviewer.md
    trigger: 'always'

  - name: test_integrity
    model: sonnet
    blocking: true
    prompt_file: Code-Review-Agents/Test-Integrity-Reviewer.md
    trigger: 'always'

  - name: security
    model: sonnet
    blocking: true
    prompt_file: Code-Review-Agents/Security-Reviewer.md
    trigger: 'always'

  # Warning reviews - should be addressed but don't block
  - name: dependency_hygiene
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Dependency-Hygiene-Reviewer.md
    trigger: 'always'

  - name: architecture
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Architecture-Layering-Reviewer.md
    trigger: 'always'

  - name: duplication
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Duplication-DRY-Reviewer.md
    trigger: 'always'

  # Conditional blocking - depends on evidence
  - name: performance
    model: haiku
    blocking: conditional # Only blocks for unbounded growth or clear O(n²)
    prompt_file: Code-Review-Agents/Performance-Reviewer.md
    trigger: 'always'

  - name: concurrency
    model: sonnet # Use stronger model for concurrency
    blocking: false
    prompt_file: Code-Review-Agents/Concurrency-Reviewer.md
    trigger: 'always'

  # Non-blocking suggestions
  - name: idioms
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Idioms-Conventions-Reviewer.md
    trigger: 'always'

  - name: compatibility
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Compatibility-Policy-Reviewer.md
    trigger: 'always'

  - name: corner_cases
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Corner-Cases-Reviewer.md
    trigger: 'always'

  - name: accessibility
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Accessibility-Reviewer.md
    trigger:
      paths: ['**/*.tsx', '**/*.html', '**/*.css', '**/tui/**/*.rs']
```

### Anti-Halting Commands

```
ah diagnose <PID>

DESCRIPTION
  Analyze a potentially stuck process and generate diagnostic report.

OPTIONS
  --timeout <DUR>              Analysis timeout (default: 30s)
  --output <FILE>              Write report to file
  --json                       Output as JSON
  --include-children           Include child process analysis
```

### Background Process Commands

Commands for interacting with processes that have been moved to the background
due to waiting for user input.

```
ah agent pty-snapshot <COMMAND_ID>

DESCRIPTION
  Display the current PTY state of a backgrounded process. Shows what the
  process would display if it were in the foreground.

OPTIONS
  --json                       Output as JSON with cursor position and attributes
  --rows <N>                   Number of rows to display (default: 24)
  --cols <N>                   Number of columns (default: 80)
```

```
ah agent send-keys <COMMAND_ID> [KEYS]

DESCRIPTION
  Send keystrokes to a backgrounded process's PTY.

OPTIONS
  --enter                      Append Enter key after KEYS
  --ctrl-c                     Send Ctrl+C (SIGINT)
  --ctrl-d                     Send Ctrl+D (EOF)
  --ctrl-z                     Send Ctrl+Z (SIGTSTP)
  --escape                     Send Escape key
  --tab                        Send Tab key

EXAMPLES
  ah agent send-keys cmd-456 "y"          # Send 'y'
  ah agent send-keys cmd-456 "y" --enter  # Send 'y' followed by Enter
  ah agent send-keys cmd-456 --ctrl-c     # Send Ctrl+C to interrupt
  ah agent send-keys cmd-456 --enter      # Just send Enter
```

```
ah agent kill <COMMAND_ID>

DESCRIPTION
  Terminate a backgrounded process immediately.
```

```
ah agent list-background

DESCRIPTION
  List all currently backgrounded processes with their command IDs,
  original commands, and time remaining before auto-termination.

OPTIONS
  --json                       Output as JSON
```

## Configuration

### Full Configuration Schema

```toml
# ah.toml - Long-horizon task execution configuration

[supervisor]
# Enable supervisor agent orchestration
enabled = true

# Model to use for supervisor decisions
model = "sonnet"

# Automatically advance milestones when verification passes
auto_advance = true

# Maximum revision attempts before escalation
max_revisions = 3

# Time before escalating to human
escalation_timeout = "4h"

# Minimum time between supervisor check-ins
check_interval = "5m"

[supervisor.implementation]
# Default agent for implementation work
default_agent = "claude-code"

# Model override for implementation agent
model = "sonnet"

# Maximum session duration before supervisor intervention
max_session_duration = "2h"

[anti_halting]
# Enable anti-halting detection
enabled = true

# Patterns indicating interactive prompts (used for classification)
interactive_patterns = [
  "\\[y/n\\]",
  "\\[Y/n\\]",
  "password:",
  "Password:",
  "passphrase:",
  "Press .* to continue",
  "Are you sure",
  "Enter to continue",
]

[anti_halting.timeouts]
# Base timeout when no progress signals detected
base_timeout = "5m"

# Maximum timeout extension when progress is detected
max_extended_timeout = "30m"

# How much to extend deadline when progress detected
extension_increment = "60s"

# Progress score threshold for extending timeout (0.0-1.0)
progress_threshold = 0.3

# Progress score below which to diagnose early (0.0-1.0)
stuck_threshold = 0.1

# Minimum runtime before checking for stuck state (avoids startup false positives)
min_runtime_before_stuck_check = "30s"

# EWMA smoothing factor (0.0-1.0, higher = more responsive to recent samples)
ewma_alpha = 0.3

# Sample interval for progress signals
sample_interval = "500ms"

# Number of stack samples required for stable-stack detection
stable_stack_samples = 3

[anti_halting.diagnostic_agent]
# Enable diagnostic agent for complex/ambiguous cases
enabled = true
model = "haiku"
timeout = "30s"
# Confidence threshold below which to invoke diagnostic agent
confidence_threshold = 0.7

[code_review]
# Enable automated code review at milestone completion
enabled = true

# Review agents to launch
agents = ["goal_verification", "security_review", "code_quality", "performance_review", "idiom_review"]

# Run review agents in parallel
parallel = true

# Timeout for individual review agent
review_timeout = "10m"

# Verdicts that block milestone advancement
blocking_verdicts = ["fail"]

[code_review.models]
# Model assignments for review agents
goal_verification = "sonnet"
security_review = "sonnet"
code_quality = "haiku"
performance_review = "haiku"
idiom_review = "haiku"

[research]
# Enable research integration
enabled = true

# Trigger research after N failed revision attempts
trigger_after_revisions = 2

# Model for research agent (problem statement preparation)
agent_model = "sonnet"

# External research targets
external_targets = ["web_search", "chatgpt_deep_research"]

# Browser profile for external AI research
browser_profile = "research-agent"

# Maximum research duration
timeout = "30m"
```

## Integration with Existing Components

### Command Execution Tracing

The anti-halting system builds on [Command Execution Tracing](Command-Execution-Tracing.md):

- Process tree visibility from the command trace shim provides the basis for stuck process detection.
- `CommandStart` and `CommandChunk` events enable output pattern analysis.
- The same IPC infrastructure carries diagnostic requests and responses.

### Agent Time-Travel

Research injection leverages [Agent Time-Travel](Agent-Time-Travel.md):

- `SessionMoment` events mark logical boundaries for research injection.
- `FsSnapshot` restoration ensures the workspace matches the injection point.
- `SessionBranch` creation enables non-destructive exploration with research findings.

### Browser Automation

External research uses [Browser Automation](Browser-Automation/README.md):

- Agent Browser Profiles provide persistent authentication state.
- Playwright automation navigates research platforms.
- Response extraction handles dynamic content.

## Example: Executing a Status.org Plan

The following example demonstrates end-to-end long-horizon execution:

```bash
# Start the long-horizon execution loop on a development plan
ah long-horizon run specs/Public/MVP.status.org

# Or with explicit configuration
ah long-horizon run specs/Public/MVP.status.org \
  --impl-agent claude-code \
  --review-mode parallel \
  --max-retries 3
```

The `ah long-horizon run` command:

1. Parses the status file to determine the current milestone
2. Starts the execution loop (Steps 1-4 as described above)
3. Launches agents via `ah acp` sessions
4. Continues until all milestones complete, human intervention is requested, or a fatal error occurs

### Version 1 Limitations

The initial Rust loop driver POC (v1) has the following limitations:

- **No Start-Up Agent**: Tasks go directly to implementation without strategy selection.
- **No Research Agent**: The coordinator will detect abandonment but cannot invoke external research. Instead, it will flag the situation for human intervention.
- **Sequential Reviews Only**: Parallel review execution requires AgentFS integration.
- **Single Implementation Agent**: Multi-agent collaboration on parallel sub-tasks is not supported.
- **No Human Feedback API**: Only synchronous NOTIFY_MANAGEMENT is available.
- **Direct ACP Only**: Must use local ACP sessions; no REST API integration.

### Planned for Next Iteration (TypeScript Loop Driver)

The next iteration addresses these limitations with a TypeScript-based loop driver that implements the [Architectural Layers](#architectural-layers) design:

**Platform Integration (using Agent Harbor API)**:

- **REST API-Based**: Full integration with Agent Harbor REST API for session management.
- **Task/Session Model**: Proper task entity (user's unit of work) with multiple sessions per task.
- **Human Feedback API**: Asynchronous feedback during loop execution (task-centric).

**Orchestration Logic (TypeScript layer)**:

- **Start-Up Agent**: Meta-agent for strategy selection and loop customization. The start-up agent is given a directory where it can write customizations.
- **Execution Strategies**: ONE-OFF, PLANNING, RESEARCH, CUSTOM LOOP, and SPEC_WRITING modes.
- **Loop State in Files**: Strategy-specific state (iteration count, phase, custom config) stored in `.ah/loop-state/` directory as JSON files—not in the database.
- **Loop Customization**: Start-Up Agent can modify loop implementation for task-specific patterns. The JSON/filesystem approach offers full flexibility for arbitrary customizations.

See [Long-Horizon-Loop-Driver.status.org](Long-Horizon-Loop-Driver.status.org) for the detailed implementation plan.

## Security Considerations

- **Research agent isolation**: External research queries are sanitized to avoid leaking sensitive code.
- **Review agent sandboxing**: Review agents work in their own AgentFS branch (an isolated writable workspace).
- **Credential protection**: Research browser profiles use isolated credential stores.
- **Audit logging**: All supervisor decisions and interventions are logged for compliance.

## Performance Considerations

- **Parallel reviews**: Review agents run concurrently to minimize milestone boundary latency.
- **Incremental verification**: Only run changed test suites when possible.
- **Research caching**: Cache external research results to avoid redundant queries.
- **FsSnapshot efficiency**: Use CoW providers (ZFS/Btrfs/AgentFS) for fast session forking.

## Future Work

- **Learning from history**: Train models on successful milestone completions to improve supervisor decisions.
- **Multi-agent collaboration**: Allow multiple implementation agents to work on parallel sub-tasks within a single iteration.
- **Continuous research monitoring**: Background research on trending issues affecting the codebase.
- **Custom review agents**: User-defined review agents for domain-specific quality criteria.
- **Integration with issue trackers**: Automatically create/update issues based on review findings.
- **Feedback analytics**: Track response times and common patterns to improve feedback request design.
- **Conditional feedback**: Only ask questions if certain conditions are met during execution.
- **Batch feedback**: Multiple questions in a single feedback request for related decisions.

## References

- [Status-Files.md](Status-Files.md) - Status file format specification for tracking implementation progress
- [Spec-Writing.md](Spec-Writing.md) - Automated specification writing process for SPEC_WRITING strategy
- [Implementation-Agent.md](Implementation-Agent.md) - Implementation agent prompt specification
- [Agent-Anti-Halting.md](Agent-Anti-Halting.md) - Anti-halting measures applied by infrastructure
- [Code-Review-Agents/](Code-Review-Agents/) - Code review agent specifications
- [Agent-Browsers/Agent-Browser-Profiles.md](Agent-Browsers/Agent-Browser-Profiles.md) - Browser profile convention for authenticated research
- [Browser-Automation/](Browser-Automation/) - Playwright automation for external AI services
- [Long-Horizon-Loop-Driver.status.org](Long-Horizon-Loop-Driver.status.org) - Implementation status tracking
- [REST-Service/API.md](REST-Service/API.md) - REST API specification for session management
