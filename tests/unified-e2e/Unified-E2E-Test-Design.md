# Unified E2E Test Design: The Ultimate Integration Test

## Overview

This is the design for an end-to-end test that exercises **every major Agent Harbor
subsystem** in a single coordinated scenario. The test orchestrator performs only
infrastructure setup and a single REST API call — everything else is the result of
**production code** reacting to scripted LLM responses from the `LlmMockServer`.

The `LlmMockServer` is the **only mocked component**. Every other piece of the
system executes for real: the server, the Manager Agent, the loop driver, the
`AcpScenarioPlaybackAgent`, fleet executors, communication channels, the Semantic
Index, and Agent Memory.

### What the test orchestrator does

1. Start the Agent Harbor server (`ah server`)
2. Start the `LlmMockServer` with the multi-role scenario file
3. Enroll 3 fleet executors (`ah executor enroll`)
4. Verify executor enrollment via `GET /api/v1/executors` (3 executors visible)
5. Seed the workspace with a milestone file, specs, and memory files
6. Send **one prompt** via `POST /api/v1/tasks` with `taskExecutor: "agent-harbor"`
   and `llmProvider` pointing at the `LlmMockServer`
7. **React to feedback requests**: when the supervisor creates a feedback request,
   the orchestrator responds via `POST /api/v1/tasks/{id}/feedback/{fid}/respond`
   - First feedback (M0): respond immediately
   - Second feedback (M1): respond after a 5-second delay
8. Observe and verify everything that happens

### What production code does (driven by the `LlmMockServer`)

1. The server creates a Manager Agent session
2. The Manager Agent queries the **Semantic Index** for relevant specs
3. The Manager Agent loads **Agent Memory** files
4. The `LlmMockServer` instructs the Manager Agent to select the PLANNING strategy
5. The Manager Agent launches the **loop driver** (TypeScript, under Node.js)
6. The loop driver reads the seeded `.milestones.org` file
7. The loop driver creates an **Implementation Agent** session via REST API
8. The server spawns the implementation agent, connected to the `LlmMockServer`
9. The `LlmMockServer` instructs the implementation agent to write files and run
   commands — including **fleet commands** dispatched to the enrolled executors
10. The loop driver creates a **Coordinator** session → reviewer selection
11. The loop driver creates a **Review Agent** session → code review
12. The loop driver creates a **Supervisor** session → approval decision
13. The supervisor issues a **feedback request** ("Approve the M0 implementation?")
    via `POST /api/v1/tasks/{id}/feedback` with HTML content directory
14. The feedback request is **delivered through the active channel** (Slack at this
    point) — the test verifies the channel received it
15. The test orchestrator **simulates the user responding** via
    `POST /api/v1/tasks/{id}/feedback/{fid}/respond` with `{ confirmed: true }`
16. The loop driver detects the response via SSE `feedback_responded` event
17. The supervisor incorporates the feedback and decides `CONTINUE_DEVELOPMENT`
18. Steps 7-12 repeat for milestone M1
19. The user's **presence changes** mid-task (Slack → Telegram)
20. During M1's supervisor phase, a **second feedback request** is issued
21. This time the test orchestrator **delays the response** by several seconds,
    simulating a late user reply. The test verifies:
    - The feedback request is delivered to **Telegram** (current active channel)
    - The loop driver correctly waits/polls for the response
    - The late response is injected into the supervisor's context
22. The supervisor decides `DEVELOPMENT_COMPLETE`
23. **Status events** are delivered through communication channels throughout,
    following the user's active channel (Slack before switch, Telegram after)

## Architecture

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                        TEST ORCHESTRATOR (setup only)                       │
│                                                                             │
│  1. Start server     2. Start LlmMockServer   3. Enroll executors          │
│  4. Seed workspace   5. POST one prompt        6. Observe & verify         │
└──────────┬──────────────────┬──────────────────────┬───────────────────────┘
           │                  │                      │
           ▼                  ▼                      ▼
┌────────────────┐  ┌──────────────────┐  ┌──────────────────────────────┐
│ Agent Harbor   │  │ LlmMockServer    │  │ Fleet Executors (3x)         │
│ Server         │  │ (llm-api-proxy   │  │                              │
│                │  │  mock mode)      │  │ Executor 1: Linux (leader)   │
│ • REST API     │  │                  │  │ Executor 2: Linux (follower) │
│ • SSE events   │  │ • Multi-role     │  │ Executor 3: Linux (follower) │
│ • Agent spawn  │  │   scenario       │  │                              │
│ • Fleet assign │  │ • Role routing   │  │ Connected via QUIC + enrolled│
│ • Session mgmt │  │   by API key     │  │ Execute real commands        │
└───────┬────────┘  └────────┬─────────┘  └──────────────────────────────┘
        │                    │
        │    LLM requests    │
        │  ┌─────────────────┘
        │  │
┌───────▼──▼─────────────────────────────────────────────────────────────────┐
│                     PRODUCTION CODE (everything below is real)              │
│                                                                             │
│  ┌─────────────────────────────────────────────────────────────────────┐   │
│  │ Manager Agent Session                                                │   │
│  │                                                                       │   │
│  │ 1. CONTEXT RECONSTRUCTION                                            │   │
│  │    ├─ Load .ah/memory/preferences.md                                 │   │
│  │    ├─ Load .ah/memory/decisions.md                                   │   │
│  │    ├─ Query Semantic Index for relevant specs (top-5)                │   │
│  │    └─ Check pending feedback requests                                │   │
│  │                                                                       │   │
│  │ 2. TASK ANALYSIS (LlmMockServer provides responses)                  │   │
│  │    ├─ LLM reads workspace files (explore environment)                │   │
│  │    ├─ LLM receives Semantic Index results in context                 │   │
│  │    └─ LLM selects PLANNING strategy                                  │   │
│  │                                                                       │   │
│  │ 3. LOOP DRIVER LAUNCH                                                │   │
│  │    └─ Node.js spawns loop-driver/dist/index.js                       │   │
│  └──────────────────────────┬──────────────────────────────────────────┘   │
│                              │ REST API calls                               │
│                              ▼                                              │
│  ┌──────────────────────────────────────────────────────────────────────┐  │
│  │ Loop Driver (TypeScript)                                              │  │
│  │                                                                        │  │
│  │ FOR EACH MILESTONE (M0, M1):                                          │  │
│  │                                                                        │  │
│  │   Step 1: Implementation Session                                      │  │
│  │   ├─ POST /api/v1/tasks (role: implementation, llmProvider: proxy)    │  │
│  │   ├─ Agent reads .milestones.org, implements deliverables             │  │
│  │   ├─ Agent writes files (greeting.py, tests/, etc.)                   │  │
│  │   ├─ Agent runs fleet commands: ah agent followers run -- pytest      │  │
│  │   ├─ Fleet dispatches to all 3 executors                              │  │
│  │   ├─ Agent marks deliverables [x], updates milestone status           │  │
│  │   └─ SSE events: ToolUse, FileEdit, Status(Completed)                │  │
│  │                                                                        │  │
│  │   Step 2: Coordinator Session                                         │  │
│  │   ├─ POST /api/v1/tasks (role: coordinator)                           │  │
│  │   ├─ Analyzes changes, selects reviewers                              │  │
│  │   └─ Output: {outcome: "request_reviews", reviewers: [...]}           │  │
│  │                                                                        │  │
│  │   Step 3: Review Session(s)                                           │  │
│  │   ├─ POST /api/v1/tasks (role: reviewer_code_quality)                 │  │
│  │   ├─ Reviews implementation, approves or requests fixes               │  │
│  │   └─ Output: {verdict: "approved", fixes: [], issues: []}             │  │
│  │                                                                        │  │
│  │   Step 4: Supervisor Session                                          │  │
│  │   ├─ POST /api/v1/tasks (role: supervisor)                            │  │
│  │   ├─ Evaluates review results, decides next action                    │  │
│  │   ├─ M0: CONTINUE_DEVELOPMENT → loop to Step 1 for M1                │  │
│  │   └─ M1: DEVELOPMENT_COMPLETE → exit loop                            │  │
│  └──────────────────────────────────────────────────────────────────────┘  │
│                                                                             │
│  ┌──────────────────────────────────────────────────────────────────────┐  │
│  │ Communication Channels (throughout execution)                         │  │
│  │                                                                        │  │
│  │ • Status events routed to user's active channel                       │  │
│  │ • User starts on Slack → presence changes to Telegram mid-task        │  │
│  │ • Pre-switch notifications → Slack (wiremock captures)                │  │
│  │ • Post-switch notifications → Telegram (wiremock captures)            │  │
│  │ • Feedback request delivered through active channel                   │  │
│  │ • Heartbeat check-in suppressed (short "all OK" result)              │  │
│  └──────────────────────────────────────────────────────────────────────┘  │
└─────────────────────────────────────────────────────────────────────────────┘
```

## Scenario Format: Single Timeline with Role Tags

The scenario uses the standard [Scenario Format](../../specs/Public/Scenario-Format.md)
with the role-tag extension. There is **one timeline** that reads top-to-bottom.
Each event optionally carries a `role` field. The `LlmMockServer` routes requests
to the correct role's events using per-role cursors.

### Role Identification

The `LlmMockServer` identifies roles through three mechanisms (priority order):

1. **API key pattern**: The server sets `ANTHROPIC_API_KEY=test-key-<role>` per
   session. The `LlmMockServer` extracts the role from the key prefix.
2. **Initial prompt content**: The loop driver's prompt templates have distinctive
   prefixes ("You are an Implementation Agent", etc.). The `LlmMockServer` matches
   these against the first user message.
3. **Explicit header**: `X-AH-E2E-Role` (fallback for direct testing).

No custom headers are required from third-party agents. The loop driver controls
role assignment by setting per-session API keys via `llmProvider` config forwarding
(implemented in Unified-E2E M1).

### Node.js / Electron Interpreter

In production, the loop driver runs under the Electron binary bundled with the
Agent Harbor GUI app (`ELECTRON_RUN_AS_NODE=1`). In development and testing, it
runs under the system `node` binary. The `NodejsInterpreter::Auto` mode handles
this: it tries Electron first, falls back to system `node`.

The test sets `AH_LOOP_DRIVER_SCRIPT` to point at the dev-built TypeScript output
(`packages/loop-driver/dist/index.js`) instead of the production path
(`lib/loop-driver/index.js`).

## Test Infrastructure Setup

### Server Launch

The test starts the Agent Harbor server as a **real subprocess**:

```
ah server --bind 127.0.0.1:0 --db /tmp/test-{uuid}.sqlite \
    --default-llm-provider-url http://127.0.0.1:{proxy_port}
```

The `--default-llm-provider-url` flag forces all spawned agents to use the
`LlmMockServer`. This eliminates the need for agent wrapper scripts.

### `LlmMockServer` Launch

```
llm-api-proxy test-server --port 0 \
    --scenario-file scenarios/ultimate-e2e.yaml \
    --agent-type mock-agent --backend-style anthropic
```

The mock server loads the multi-role scenario and serves role-specific responses
based on the API key pattern or prompt content matching.

### Fleet Executor Enrollment

Three executors enroll with the server:

```
ah executor enroll --remote-server https://127.0.0.1:{server_port} \
    --identity insecure --name executor-1 --labels os=linux
ah executor enroll ... --name executor-2 --labels os=linux
ah executor enroll ... --name executor-3 --labels os=linux
```

### Workspace Seeding

```
workspace/
├── .ah/
│   ├── memory/
│   │   ├── preferences.md     # "User prefers minimal dependencies"
│   │   └── decisions.md       # "Use SQLite for storage"
│   └── semantic-index.db      # Pre-built index of specs + memory
├── specs/
│   └── Public/
│       └── Feature-Spec.md    # Indexed by Semantic Index
├── Feature.milestones.org     # Two milestones: M0, M1
├── src/                       # Empty (populated by implementation)
└── tests/                     # Empty (populated by implementation)
```

### The ONE Prompt

```json
POST /api/v1/tasks
{
  "prompt": "Implement the features described in Feature.milestones.org",
  "taskExecutor": { "engine": "agent-harbor" },
  "llmProvider": {
    "apiStyle": "anthropic",
    "baseUrl": "http://127.0.0.1:{proxy_port}",
    "apiKey": "test-key-manager_agent"
  },
  "workspace_path": "/tmp/workspace-{uuid}",
  "fleet": {
    "shape": { "linux": { "min": 3, "max": 3 } },
    "mode": "coordinated"
  }
}
```

After this call, the test orchestrator does nothing but **observe**.

## Verification: Three Layers

### Layer 1: SSE Event Stream

Subscribe to SSE events from all sessions. Verify:

- Manager Agent session: strategy selection, semantic index query evidence
- Implementation sessions (M0, M1): file writes, command execution, fleet dispatch
- Coordinator sessions: reviewer selection output
- Review sessions: approval verdicts
- Supervisor sessions: CONTINUE_DEVELOPMENT (M0) then DEVELOPMENT_COMPLETE (M1)
- At least 8 distinct sessions created (2 milestones × 4 phases)

### Layer 2: Communication Channel Delivery

Inspect wiremock captured requests:

- Pre-presence-change notifications → Slack mock received them
- Post-presence-change notifications → Telegram mock received them
- Completion notification → Telegram (final active channel)
- Message urgency and category fields correct

### Layer 3: Workspace File State

After scenario completes:

- `src/greeting.py` exists with `greet()` function
- `tests/test_greeting.py` exists
- `src/farewell.py` exists with `farewell()` function
- `Feature.milestones.org` has M0 and M1 marked `completed`
- `.ah/memory/` files were accessed (verified via agent logs)

### Layer 4: Executor Registry

After executor enrollment and during/after task execution:

- `GET /api/v1/executors` returns all 3 enrolled executors with correct:
  - `id` (name matches enrollment `--name` flag)
  - `os` (matches enrollment `--labels os=linux`)
  - `status` ("available" or "connected")
  - `labels` and `tags`
- `GET /api/v1/executors/summary` returns:
  - `total: 3`, `available: 3`
  - `byOs.linux.total: 3`
- `GET /api/v1/executors/fleet-availability` returns availability consistent
  with the enrolled executors (not mock data)
- In multi-tenant mode (future): executors are filtered by tenant — an executor
  enrolled by team A is not visible to team B

This layer validates that the QUIC executor enrollment state is accurately
reflected in the REST API, enabling the WebUI to show a real executor dashboard
with per-OS badge counts and a full executor list popup.

### Layer 5: Feedback Collection Round-Trip

The test exercises the complete feedback lifecycle twice — once with an immediate
response and once with a delayed response:

**Feedback request #1 (during M0 supervisor phase, immediate response):**

- Supervisor issues `POST /api/v1/tasks/{task_id}/feedback` with:
  - `type: "confirmation"`
  - `question: "Approve the M0 implementation?"`
  - `contentDir` pointing to HTML content the agent prepared
- `GET /api/v1/tasks/{task_id}/feedback` lists the pending request
- Feedback request notification delivered to **Slack** (user's active channel)
- Test orchestrator responds immediately via
  `POST /api/v1/tasks/{task_id}/feedback/{fid}/respond` with `{ confirmed: true }`
- SSE stream includes `feedback_responded` event
- Supervisor's next session receives the response (via system message or context)
- Milestone file's Feedback Log section contains the request + response record

**Feedback request #2 (during M1 supervisor phase, delayed response):**

- Supervisor issues another feedback request
- Feedback notification delivered to **Telegram** (user switched channels)
- Test orchestrator **waits 5 seconds** before responding (simulating late reply)
- During the wait: verify the loop driver is polling/waiting, not crashed
- Late response submitted via REST API
- Verify: response still delivered correctly despite delay
- Verify: supervisor incorporates late feedback into decision

**What these two scenarios test together:**

- Feedback request creation via REST API
- HTML content directory created at `.ah/feedback/{task_id}/{feedback_id}/`
- `GET /api/v1/tasks/{task_id}/feedback/{fid}/` serves the HTML content
- Feedback notification routed through the correct channel (presence-aware)
- Immediate response path (feedback.ask blocking style)
- Delayed response path (async, loop driver waits)
- SSE `feedback_responded` event broadcast
- Response injection into agent session context
- Milestone file Feedback Log updated with both request and response
- Feedback audit trail preserved for future sessions

### Layer 6: Milestone Progress API

The test calls `GET /api/v1/tasks/{task_id}/milestones` at multiple points during
execution and verifies the progress advances correctly:

**After M0 implementation completes:**

- `files[0].milestones[0].status` = `"completed"`
- `files[0].milestones[0].deliverables.done` = `files[0].milestones[0].deliverables.total`
- `files[0].summary.completedMilestones` = 1
- `files[0].summary.progressPercent` ≈ 50 (1 of 2 milestones)
- `files[0].summary.currentMilestoneTitle` = M1's title

**After M0 supervisor issues feedback:**

- `pendingFeedback` array contains 1 entry with `status: "pending"`
- `pendingFeedback[0].type` = `"confirmation"`

**After user responds to feedback:**

- `pendingFeedback` is empty (feedback resolved)

**After M1 completes and supervisor approves:**

- `files[0].summary.completedMilestones` = 2
- `files[0].summary.progressPercent` = 100
- Both milestones show `status: "completed"`

**Real-time updates:**

- `GET /api/v1/tasks/{task_id}/milestones/stream` SSE endpoint delivers
  incremental updates when the implementation agent modifies the milestone file
- Each SSE event contains the updated `MilestoneProgressResponse`

**Milestone detail for hover popup:**

The API response includes per-milestone `implementationDetails` (populated by
agents as they work) which the WebUI shows in a hover popup. The test verifies
these fields are non-empty after the implementation agent completes a milestone:

```json
{
  "id": "M0",
  "title": "Greeting Module",
  "status": "completed",
  "implementationDetails": "Created src/greeting.py with greet() function...",
  "keySourceFiles": ["src/greeting.py", "tests/test_greeting.py"],
  "outstandingTasks": []
}
```

### WebUI Integration (design, not tested in E2E)

The task card in the WebUI dashboard shows:

- **Progress bar**: thin horizontal bar (`completedMilestones / totalMilestones`)
- **Current milestone label**: "M1: Core Implementation (2/7 deliverables)"
- **Feedback badge**: amber "⚠ Feedback Required" when `pendingFeedback` is non-empty
- **Hover popup**: mouse-over the progress bar shows a popup with:
  - List of all milestones with status icons (✅ completed, 🔄 in progress, ⬜ planned)
  - Current and previous milestones show their `implementationDetails` text
  - Key source files listed
  - Outstanding tasks if any
- **Feedback response UI**: clicking the badge opens inline confirmation/option/text input

## Evidence Capture

```
dumps/{timestamp}_unified_e2e/
├── scenario.yaml
├── server.log
├── proxy.log
├── executor-{1,2,3}.log
├── loop-driver.log
├── sessions/
│   ├── {id}-manager/
│   ├── {id}-implementation-m0/
│   ├── {id}-coordinator-m0/
│   ├── {id}-reviewer-m0/
│   ├── {id}-supervisor-m0/
│   ├── {id}-implementation-m1/
│   ├── {id}-coordinator-m1/
│   ├── {id}-reviewer-m1/
│   └── {id}-supervisor-m1/
├── channels/
│   ├── slack-outbound.jsonl
│   └── telegram-outbound.jsonl
├── feedback/
│   ├── request-1-m0.json             # Feedback request (confirmation, immediate)
│   ├── response-1-m0.json            # User response (confirmed: true)
│   ├── request-2-m1.json             # Feedback request (delayed)
│   ├── response-2-m1.json            # User response (delayed by 5s)
│   └── milestone-feedback-log.org    # Extracted feedback log from milestone file
├── executors/
│   └── enrolled-executors.json       # GET /api/v1/executors response
├── workspace-before.tar.gz
├── workspace-after.tar.gz
└── SUMMARY.md
```

## Implementation Phases

### Phase 1: Server Default LLM Provider Flag

Add `--default-llm-provider-url` to `ah server`. When set, all agents inherit
this URL. Eliminates need for agent wrapper scripts.

### Phase 2: Workspace Fixture & Pre-Built Semantic Index

Create the seeded workspace with specs, memory, milestone file, and pre-built
Semantic Index database.

### Phase 3: Complete Multi-Role Scenario YAML

Write the full scenario with realistic prompt patterns matching the loop driver's
templates for all 5 roles across 2 milestones.

### Phase 4: Test Orchestrator — Process Management

Start server + proxy + executors as subprocesses. Follow existing patterns from
`FleetTestOrchestrator` and `TestOrchestrator`.

### Phase 5: Verification & Evidence Capture

Three-layer verification + dump directory.

## Test Execution

```bash
just build-loop-driver
cargo build -p llm-api-proxy -p ah-cli
just test-unified-e2e
```

Target: under 60 seconds, no `#[ignore]`, part of `just test-rust`.

## License

Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
