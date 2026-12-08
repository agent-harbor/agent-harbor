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
5. Seed the workspace with a milestone file, specs, memory files, and a pre-built
   Semantic Index database
6. Send **one prompt** via `POST /api/v1/tasks` with `taskExecutor: "agent-harbor"`
   and `llmProvider` pointing at the `LlmMockServer`
7. **React to feedback requests**: when the supervisor creates a feedback request,
   the orchestrator responds via `POST /api/v1/tasks/{id}/feedback/{fid}/respond`
   - First feedback (M0): respond immediately
   - Second feedback (M1): respond after a 5-second delay
8. Observe and verify everything that happens

### How Agent Harbor executor mode works

When `taskExecutor: "agent-harbor"` is specified, the server launches the
**TypeScript Loop Driver** (under Node.js or Electron). The loop driver is the
orchestration layer that manages the entire multi-phase execution:

```
POST /api/v1/tasks { taskExecutor: "agent-harbor" }
  │
  ▼
Server launches Loop Driver (TypeScript, via Node.js)
  │
  ├─── Loop Driver Startup Phase ──────────────────────────────────────┐
  │    Creates a "Start-Up Agent" session via REST API                  │
  │    The agent runs, receives the startup prompt, and the             │
  │    LlmMockServer feeds it the scenario's manager_agent responses.   │
  │    The agent's output tells the loop driver which strategy to use.  │
  └────────────────────────────────────────────────────────────────────┘
  │
  ├─── FOR EACH MILESTONE ─────────────────────────────────────────────┐
  │    Step 1: Loop Driver creates Implementation Agent session         │
  │            → LlmMockServer serves implementation role responses      │
  │            → Agent writes files, runs commands on fleet              │
  │    Step 2: Loop Driver creates Coordinator session                  │
  │            → LlmMockServer serves coordinator role responses         │
  │    Step 3: Loop Driver creates Review Agent session(s)              │
  │            → LlmMockServer serves reviewer role responses            │
  │    Step 4: Loop Driver creates Supervisor session                   │
  │            → LlmMockServer serves supervisor role responses          │
  │            → Supervisor decides: CONTINUE_DEVELOPMENT or COMPLETE   │
  └────────────────────────────────────────────────────────────────────┘
```

**Cascading control through the scenario file:**

The test controls ALL agent behavior through a single scenario file loaded into
the `LlmMockServer`. The control flows transitively:

1. The scenario defines what the **Manager Agent** "thinks" and does (explore
   workspace, query Semantic Index, select PLANNING strategy)
2. The Manager Agent's strategy selection determines what the **loop driver** does
   next (create implementation sessions)
3. The loop driver's prompt templates produce predictable initial prompts for each
   role (e.g., "You are an Implementation Agent")
4. The `LlmMockServer` identifies each new session's role by matching the initial
   prompt content against the scenario's role-tagged events
5. Each subsequent agent session is fully controlled by the scenario responses

This means: the test sends ONE prompt, and the entire multi-agent multi-milestone
pipeline is driven by the scenario file. The test only observes and verifies.

### Voice Audio Dialogue Variant

The `voice-audio-dialogue` scenario applies the same principle to conversational
audio channels. The mock LLM remains the decision source for assistant replies,
while the harness drives and verifies the persistent audio call edges:

1. Synthesize user speech with the provisioned local Piper voice.
2. Open a REST persistent voice call backed by local Whisper ASR, threshold VAD,
   Piper TTS, and the `LlmMockServer` as the call responder.
3. Push user WAV chunks and silence chunks into the same call id across multiple
   turns.
4. Assert that the call emits `userTurn` events with recognized command text,
   `assistantAudio` events containing synthesized WAV audio, and an `ended`
   event when the scenario-defined assistant completion fires.
5. Transcribe the captured assistant audio with local Whisper and assert both a
   bounded word error rate and required scenario terms.
6. Feed the next synthesized user turn over the same call, preserving the
   conversation history inside the REST call responder.

This is a transport-level HTTP chunk bridge test for the server-side persistent
call primitive. It does not require an OS audio sink, speaker loopback device, or
WebRTC media stack, but it does exercise the production call core, REST bridge,
local ASR/TTS backends, mock-LLM responder path, and assistant-audio capture.
Evidence is written to
`voice-audio-dialogue-evidence.json` and includes captured user/assistant WAV paths,
BLAKE3 hashes, transcripts, and transcript error scores.

The remaining production target is to place real WebRTC and communication-channel
media bridges in front of the same REST/core behavior. Those bridges should stream
microphone audio to the call session and play or forward assistant-audio events
without changing ASR, VAD, TTS, leader stripping, or call end policy.

### What production code does (driven by the `LlmMockServer`)

1. The server receives the task with `taskExecutor: "agent-harbor"` and launches
   the **TypeScript Loop Driver** (under Node.js)
2. The loop driver creates a **Start-Up Agent** (Manager Agent) session via REST API
3. The server spawns an ACP agent for this session, connected to the `LlmMockServer`
4. The Manager Agent queries the **Semantic Index** for relevant specs
5. The Manager Agent loads **Agent Memory** files
6. The `LlmMockServer` instructs the Manager Agent to select the PLANNING strategy
7. The loop driver reads the strategy from the agent's output and begins the
   PLANNING loop, reading the seeded `.milestones.org` file
8. The loop driver creates an **Implementation Agent** session via REST API
9. The server spawns the implementation agent, connected to the `LlmMockServer`
10. The `LlmMockServer` instructs the implementation agent to write files and run
    commands — including **fleet commands** dispatched to the enrolled executors
11. The loop driver creates a **Coordinator** session → reviewer selection
12. The loop driver creates a **Review Agent** session → code review
13. The loop driver creates a **Supervisor** session → approval decision
14. The supervisor issues a **feedback request** ("Approve the M0 implementation?")
    via `POST /api/v1/tasks/{id}/feedback` with HTML content directory
15. The feedback request is **delivered through the active channel** (Slack at this
    point) — the test verifies the channel received it
16. The test orchestrator **simulates the user responding** via
    `POST /api/v1/tasks/{id}/feedback/{fid}/respond` with `{ confirmed: true }`
17. The loop driver detects the response via SSE `feedback_responded` event
18. The supervisor incorporates the feedback and decides `CONTINUE_DEVELOPMENT`
19. Steps 8-13 repeat for milestone M1
20. The user's **presence changes** mid-task (Slack → Telegram)
21. During M1's supervisor phase, a **second feedback request** is issued
22. This time the test orchestrator **delays the response** by several seconds,
    simulating a late user reply. The test verifies:
    - The feedback request is delivered to **Telegram** (current active channel)
    - The loop driver correctly waits/polls for the response
    - The late response is injected into the supervisor's context
23. The supervisor decides `DEVELOPMENT_COMPLETE`
24. **Status events** are delivered through communication channels throughout,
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

The scenario uses the standard [Scenario Format](../../specs/Scenario-Format.md)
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

## Verification Layers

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
- On every enrolled executor, the fleet test run of each milestone passed: the
  milestone's `ah agent followers run --fence` command writes
  `.ah/follower-tests/<executor>-<milestone-test>.passed` only after `pytest`
  exits 0 on that executor, and the test requires both sentinels (greeting and
  farewell) from each of the three executors. A missing sentinel fails the run,
  so a follower whose tests fail, or that never ran them, cannot pass the oracle
  of the seeded Feature-Spec ("All tests must pass on all fleet machines").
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

### Layer 7: Semantic Search

The test verifies that the semantic index is built, queryable via REST, and
used to enrich the manager agent's prompt:

- The workspace fixture includes `specs/Feature-Spec.md`, memory files,
  and `Feature.milestones.org`. The orchestrator builds `.ah/semantic-index.db`
  by indexing these files at test setup time.
- `GET /api/v1/semantic-search/status?workspace_path=...` returns `exists: true`
  and `document_count >= 3` (spec + memory + milestone files)
- `POST /api/v1/semantic-search` with query `"greeting farewell"` returns results
  that include `Feature-Spec.md`
- The task handler's log shows `semantic_hits > 0` in the "Built enriched manager
  prompt" message (verifies the server-side enrichment path was exercised)

### Layer 8: Session Diff

After task execution completes, the test calls `GET /api/v1/sessions/{id}/diff`
for the M0 and M1 implementation sessions. That is the snapshot-backed diff
between each session's starting and ending snapshots (see
[API.md](../../specs/REST-Service/API.md), the conceptual note on diffs before
`GET /api/v1/tasks/{id}/diff`), so it covers what the session wrote whether or
not the agent committed it, and nothing that was in the workspace before the
session started. It verifies:

- the M0 session's diff adds `src/greeting.py` and `tests/test_greeting.py`;
- the M1 session's diff adds `src/farewell.py` and its test, and does not
  repeat M0's files;
- each diff reports added lines (`linesAdded > 0`).

The deprecated `GET /api/v1/tasks/{id}/diff` is not part of the acceptance
oracle.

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
├── scenario.yaml                      # Scenario YAML used for this run
├── proxy.log                          # LLM API Proxy stderr
├── ah-components.log                  # All AH subprocess logs (agent, mock-agent, etc.)
├── sessions/
│   └── {session-id}.sse               # Raw SSE event stream per session
├── channels/
│   ├── slack-captures.json            # Manual Slack mock server captures
│   ├── telegram-captures.json         # Manual Telegram mock server captures
│   ├── timeline-slack.json            # Timeline-driven Slack captures
│   ├── timeline-telegram.json         # Timeline-driven Telegram captures
│   └── timeline-summary.json          # Timeline execution result summary
├── feedback/
│   ├── request-1.json                 # Feedback creation response
│   └── response-1.json               # Feedback after respond (answered state)
├── executors/
│   └── enrolled-executors.json        # GET /api/v1/executors snapshot
├── semantic/
│   ├── status.json                    # GET /api/v1/semantic-search/status
│   └── search-results.json            # POST /api/v1/semantic-search results
├── task-diff.json                     # GET /api/v1/tasks/{id}/diff response
├── task-diff.txt                      # Full unified diff text
├── workspace-before.tar.gz            # Workspace snapshot before task execution
├── workspace-after.tar.gz             # Workspace snapshot after task execution
├── workspace-listing.txt              # Leader workspace file tree after execution
├── executor-{1,2,3}-listing.txt       # Per-follower workspace file listings
└── SUMMARY.md                         # Test results summary
```

## Implementation Phases

### Phase 1: REST API AgentHarbor Executor (CRITICAL)

The REST handler for `taskExecutor: "agent-harbor"` must launch the TypeScript
Loop Driver. Currently, the handler only creates a session record — it does NOT
invoke the `AgentHarborExecutor`. This needs to be wired so that `POST /api/v1/tasks`
with `agent-harbor` engine triggers the full loop driver lifecycle:

1. Launch Node.js with the loop driver script
2. Pass `--server-port`, `--prompt`, `--workspace`, `--agent`, `--llm-*` flags
3. The loop driver connects back to the REST API and creates sessions

This is a production feature, not just a test concern — the WebUI and any REST
client should be able to trigger agent-harbor execution.

### Phase 2: Server Default LLM Provider Flag

Add `--default-llm-provider-url` to `ah server`. When set, all agents inherit
this URL. Eliminates need for agent wrapper scripts.

### Phase 3: Workspace Fixture & Pre-Built Semantic Index

Create the seeded workspace with specs, memory, milestone file, and pre-built
Semantic Index database.

### Phase 4: Complete Multi-Role Scenario YAML

Write the full scenario with realistic prompt patterns matching the loop driver's
templates for all 5 roles across 2 milestones. The `LlmMockServer` identifies
each role by matching the initial prompt content (the loop driver uses distinctive
prompt template prefixes like "You are an Implementation Agent").

### Phase 5: Test Orchestrator — Process Management

Start server + proxy + executors as subprocesses. Follow existing patterns from
`FleetTestOrchestrator` and `TestOrchestrator`.

### Phase 6: Verification & Evidence Capture

Verification layers 1–8 + dump directory.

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
