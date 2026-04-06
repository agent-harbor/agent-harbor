# Unified E2E Test Design: Manager Agent + Fleet + Communication Channels

## Overview

This document describes the design for the ultimate end-to-end test that exercises
**every major Agent Harbor subsystem together** in a single coordinated scenario.
The test validates that:

1. A **Manager Agent** receives a task through a **communication channel** (Slack/Telegram)
2. The Manager Agent queries the **Semantic Index**, selects a strategy, and delegates to an **Implementation Agent**
3. The Implementation Agent executes commands on a **fleet** of executors (leader + followers)
4. A **Coordinator** selects reviewers, **Review Agents** validate the work
5. A **Supervisor** makes the final decision
6. **Status events** are delivered to the user's active communication channel
7. The user **switches channels** mid-task, and subsequent updates are routed to the new channel
8. All events are verified through the **REST SSE stream** end-to-end

The test mocks **only the LLM** — every other component executes for real.

## Architecture

```
                                       ┌──────────────────────────────────┐
                                       │       LLM API Proxy              │
                                       │  (Multi-Role Coordinated Mode)   │
                                       │                                  │
                                       │  Roles:                          │
                                       │   ├─ manager_agent               │
                                       │   ├─ implementation              │
                                       │   ├─ coordinator                 │
                                       │   ├─ reviewer_code_quality       │
                                       │   └─ supervisor                  │
                                       └───────────┬──────────────────────┘
                                                   │
                     ┌─────────────────────────────┼─────────────────────────────┐
                     │                             │                             │
┌────────────────────▼──────┐   ┌─────────────────▼────────┐   ┌───────────────▼──────────┐
│    Manager Agent Session  │   │ Implementation Session   │   │   Review / Supervisor    │
│                           │   │                          │   │                          │
│ • Receives inbound msg    │   │ • Executes on leader     │   │ • Validates work         │
│ • Queries Semantic Index  │   │ • Dispatches to fleet    │   │ • Makes decision         │
│ • Selects strategy        │   │ • Updates milestone file │   │ • Routes through loop    │
│ • Delegates to impl agent │   │ • Real file operations   │   │                          │
└───────────┬───────────────┘   └──────────┬───────────────┘   └──────────────────────────┘
            │                              │
            │                              │
┌───────────▼───────────────────────────────▼──────────────────────────────────────────────┐
│                              Agent Harbor Server                                         │
│                                                                                          │
│  ┌─────────────┐  ┌──────────────┐  ┌──────────────┐  ┌──────────────┐                 │
│  │ REST API    │  │ Task Manager │  │ Fleet        │  │ Channel      │                 │
│  │ + SSE       │  │              │  │ Assignment   │  │ Router       │                 │
│  └──────┬──────┘  └──────────────┘  └──────┬───────┘  └──────┬───────┘                 │
│         │                                   │                 │                          │
│         │  ┌────────────────────────────────┤                 │                          │
│         │  │                                │                 │                          │
│  ┌──────▼──▼──────┐  ┌─────────────────────▼─┐  ┌───────────▼──────────┐              │
│  │ SSE Event      │  │ Executor 1 (Leader)    │  │ Mock Slack/Telegram  │              │
│  │ Collector      │  │ Linux, real workspace  │  │ (wiremock servers)   │              │
│  │ (test client)  │  │                        │  │                      │              │
│  └────────────────┘  └────────────────────────┘  └──────────────────────┘              │
│                       ┌───────────────────────┐                                         │
│                       │ Executor 2 (Follower) │                                         │
│                       │ Linux, real workspace │                                         │
│                       └───────────────────────┘                                         │
└─────────────────────────────────────────────────────────────────────────────────────────┘
```

## Scenario Format: Minimal Multi-Role Extension

The existing [Scenario Format](../../specs/Public/Scenario-Format.md) already defines a
rich schema for LLM responses (`llmResponse` with `think`/`assistant`/`error`), tool
use (`agentToolUse`, `runCmd`, `writeFile`, etc.), user actions (`userInputs`,
`userEdits`), and assertions (`assert`). Each role's timeline uses **exactly the
same event types** — the only new concept is multiplexing them by role.

### Design Principle: Roles Are Just Named Timelines

A multi-role scenario is a map of `role_id → standard timeline[]`. Each role's
timeline uses the identical event types from `Scenario-Format.md`. The LLM API
Proxy routes requests to the correct role's timeline based on a role identifier
in the HTTP request (header or API key pattern).

```yaml
# The ONLY new top-level keys added to the scenario format:
#   roles:          Map of role_id → {server, timeline[]}
#   channel_events: Timeline of simulated user channel interactions
#   fleet:          Fleet shape for executor provisioning
#   expected_events: Cross-role event ordering assertions
```

Everything inside `roles.<id>.timeline[]` is the standard scenario format.

### Extended Schema

```yaml
# tests/unified-e2e/scenarios/full-loop-with-fleet-and-channels.yaml

name: unified-e2e-full-loop
tags: ['e2e', 'unified', 'fleet', 'channels']

# Standard repo seed (unchanged from existing format)
repo:
  init: true
  files:
    - path: 'README.md'
      contents: '# Test Project'

# ── NEW: Fleet configuration ──────────────────────────────────
fleet:
  shape:
    linux: { min: 2, max: 2 }
  mode: coordinated
  workspace_fixture: fixtures/sample-workspace

# ── NEW: Communication channel event timeline ─────────────────
#
# Simulates user interactions across channels. Each entry has an
# `at` trigger (phase name or relative time) and uses the standard
# InboundMessage / presence types from ah-core/src/communication.rs.
#
channel_events:
  - at: start
    channel: slack
    direction: inbound
    content: 'Implement a hello.py file with a greet() function and run tests on all machines'
    sender: 'U12345'
    thread_id: '1700000001.000100'

  - at: after_role:implementation:started
    direction: presence_change
    active_channel: telegram

  - at: on_feedback_request
    channel: telegram
    direction: inbound
    content: 'Yes, approve the implementation'
    sender: 'user123'

# ── NEW: Role-specific timelines ──────────────────────────────
#
# Each role is a named timeline using EXACTLY the same event types
# as a standard single-role scenario (llmResponse, agentToolUse,
# runCmd, writeFile, assert, etc.). The only addition is the
# `server` block that tells the LLM API Proxy how to identify
# requests belonging to this role.
#
roles:
  manager_agent:
    server:
      llmApiStyle: anthropic
      # How the proxy identifies requests for this role:
      matchHeader: { name: X-AH-E2E-Role, value: manager_agent }
    timeline:
      # Standard llmResponse — identical to any single-role scenario
      - llmResponse:
          - assistant:
              - - 100
                - >-
                  Based on the project context, this is a straightforward task.
                  I'll delegate with the ONE-OFF strategy.
      # Structured output is extracted by the loop driver, not the proxy
      - complete:
          structured_output:
            strategy: ONE_OFF
            reasoning: 'Simple single-file task'

  implementation:
    server:
      llmApiStyle: anthropic
      matchHeader: { name: X-AH-E2E-Role, value: implementation }
    timeline:
      # Turn 1: LLM suggests writing a file
      - llmResponse:
          - assistant:
              - - 100
                - "I'll create the hello.py file with the greet function."
      - writeFile:
          path: 'src/hello.py'
          content: |
            def greet(name: str) -> str:
                return f"Hello, {name}!"

            if __name__ == "__main__":
                print(greet("World"))
      # Turn 2: LLM suggests running tests (fleet-dispatched)
      - llmResponse:
          - assistant:
              - - 100
                - 'File created. Running tests on all fleet machines.'
      - runCmd:
          cmd: 'python3 -c "from src.hello import greet; assert greet(\"Test\") == \"Hello, Test!\""'
          cwd: '.'
          result: ''
          status: 'ok'
      # Turn 3: LLM completes
      - llmResponse:
          - assistant:
              - - 100
                - 'Tests pass on all machines. Task complete.'
      - complete: {}

  coordinator:
    server:
      llmApiStyle: anthropic
      matchHeader: { name: X-AH-E2E-Role, value: coordinator }
    timeline:
      - llmResponse:
          - assistant:
              - - 100
                - 'Simple implementation. Requesting a basic code quality review.'
      - complete:
          structured_output:
            outcome: request_reviews
            reviewers:
              - { type: code_quality, priority: low }

  reviewer_code_quality:
    server:
      llmApiStyle: anthropic
      matchHeader: { name: X-AH-E2E-Role, value: reviewer_code_quality }
    timeline:
      - llmResponse:
          - assistant:
              - - 100
                - 'Code is clean, follows conventions. Approved.'
      - complete:
          structured_output:
            verdict: approved

  supervisor:
    server:
      llmApiStyle: anthropic
      matchHeader: { name: X-AH-E2E-Role, value: supervisor }
    timeline:
      - llmResponse:
          - assistant:
              - - 100
                - 'All deliverables complete. Tests pass across fleet. Approved.'
      - complete:
          structured_output:
            decision: DEVELOPMENT_COMPLETE

# ── Expected cross-role events (verification) ─────────────────
#
# Ordered event assertions verified against the SSE stream.
# Uses the same assert mechanism but at the scenario level.
#
expected_events:
  - type: channel_inbound
    channel: slack
    content_contains: 'hello.py'

  - type: session_started
    role: manager_agent
  - type: session_completed
    role: manager_agent

  - type: channel_outbound
    channel: slack
    category: task_progress

  - type: session_started
    role: implementation
  - type: tool_use
    name: writeFile
  - type: tool_use
    name: runCmd

  - type: session_completed
    role: implementation

  - type: presence_change
    active_channel: telegram

  - type: channel_outbound
    channel: telegram

  - type: session_started
    role: coordinator
  - type: session_completed
    role: reviewer_code_quality

  - type: session_started
    role: supervisor
  - type: decision
    value: DEVELOPMENT_COMPLETE

  - type: channel_outbound
    channel: telegram
    category: task_completed

# ── Standard workspace assertions (unchanged from existing format) ──
expect:
  exitCode: 0
  artifacts:
    - type: file
      path: 'src/hello.py'
      contains: 'def greet'
```

### What's New vs What's Reused

| Aspect                          | Status             | Details                                                                          |
| ------------------------------- | ------------------ | -------------------------------------------------------------------------------- |
| `timeline[]` event types        | **Reused exactly** | `llmResponse`, `agentToolUse`, `runCmd`, `writeFile`, `assert`, `complete`, etc. |
| `server` config per role        | **Reused**         | Same `llmApiStyle`, `coalesceThinkingWithToolUse` fields                         |
| `repo` seed                     | **Reused**         | Standard repo initialization                                                     |
| `expect` assertions             | **Reused**         | Standard exit code and artifact checks                                           |
| `roles` map                     | **New**            | Maps role_id → `{server, timeline[]}`                                            |
| `roles.<id>.server.matchHeader` | **New**            | How the proxy identifies role ownership of a request                             |
| `channel_events`                | **New**            | Simulated user channel interactions with trigger conditions                      |
| `fleet`                         | **New**            | Fleet shape for executor provisioning                                            |
| `expected_events`               | **New**            | Cross-role ordered event assertions                                              |

The `roles` extension is a **pure multiplexer** — it takes the existing single-timeline
format and allows N of them to run concurrently, each served by the LLM API Proxy
based on role identification. No new event types are invented inside the timelines.

### LLM API Proxy: Multi-Role Mode

The proxy already supports per-session scenario playback. The multi-role extension adds:

1. **Role routing**: When a request arrives, check the `X-AH-E2E-Role` header (or API key pattern) to determine which role's timeline to use.
2. **Per-role session state**: Each role maintains independent turn counters, so the manager agent's timeline advances independently of the implementation agent's.
3. **Shared scenario file**: One YAML file contains all roles. The proxy loads `roles.*` and creates a `ScenarioPlayer` per role.

This is a thin routing layer on top of the existing `ScenarioPlayer` — no changes to how individual timeline events are processed.

## Test Orchestrator Architecture

### UnifiedTestOrchestrator

The orchestrator manages the complete lifecycle:

```
┌─────────────────────────────────────────────────────────────────────────────────┐
│                      UnifiedTestOrchestrator                                     │
│                                                                                  │
│  Setup Phase:                                                                    │
│  ┌───────────────┐  ┌────────────────┐  ┌──────────────┐  ┌────────────────┐  │
│  │ Parse scenario│→ │ Start LLM      │→ │ Start Server │→ │ Enroll fleet   │  │
│  │ (multi-stream)│  │ API Proxy      │  │ + channels   │  │ executors      │  │
│  │               │  │ (coordinated)  │  │              │  │                │  │
│  └───────────────┘  └────────────────┘  └──────────────┘  └────────────────┘  │
│                                                                                  │
│  Execution Phase:                                                                │
│  ┌───────────────┐  ┌────────────────┐  ┌──────────────┐  ┌────────────────┐  │
│  │ Install agent │→ │ Inject inbound │→ │ Loop driver  │→ │ Collect SSE    │  │
│  │ wrappers      │  │ channel msgs   │  │ executes     │  │ events         │  │
│  │               │  │ per timeline   │  │              │  │                │  │
│  └───────────────┘  └────────────────┘  └──────────────┘  └────────────────┘  │
│                                                                                  │
│  Verification Phase:                                                             │
│  ┌───────────────┐  ┌────────────────┐  ┌──────────────┐  ┌────────────────┐  │
│  │ Match events  │→ │ Verify channel │→ │ Verify fleet │→ │ Verify         │  │
│  │ against       │  │ delivery       │  │ workspace    │  │ workspace      │  │
│  │ expected_events │  │ routing        │  │ sync state   │  │ file state     │  │
│  └───────────────┘  └────────────────┘  └──────────────┘  └────────────────┘  │
└─────────────────────────────────────────────────────────────────────────────────┘
```

### Component Wiring

```rust
pub struct UnifiedTestOrchestrator {
    // Scenario
    scenario: UnifiedScenario,

    // Infrastructure
    proxy_handle: ProxyHandle,           // LLM API Proxy (multi-role mode)
    server_handle: ServerHandle,         // Agent Harbor Server (REST + SSE + fleet)
    executors: Vec<ExecutorHandle>,      // Fleet executors

    // Communication channels
    mock_slack: wiremock::MockServer,     // Mock Slack webhook + events
    mock_telegram: wiremock::MockServer,  // Mock Telegram Bot API
    channel_router: ChannelRouter,        // Routes notifications
    status_reporter: StatusReporter,      // Maps events to channel messages

    // Test client
    sse_collector: SseEventCollector,     // Collects SSE events from REST API
    channel_outbox: Vec<CapturedChannelMessage>,  // Messages sent to channels

    // Workspace
    workspace_dir: PathBuf,
    follower_workspaces: Vec<PathBuf>,
}
```

### Key Design Decisions

**1. Channel simulation without real external services:**

Mock Slack and Telegram run as wiremock servers. The test:

- Starts wiremock servers for Slack webhook and Telegram Bot API
- Creates `SlackChannel` and `TelegramChannel` pointing at the mock servers
- Injects inbound messages by calling `ChannelRouter::inject_inbound()` directly
  (simulating what a real Socket Mode/getUpdates listener would do)
- Verifies outbound messages by inspecting wiremock received requests

**2. Role identification in the LLM API Proxy:**

When the loop driver spawns agent sessions, agent wrapper scripts set the
`X-AH-E2E-Role` header (or use role-specific API keys). The proxy's coordinated
mode routes each request to the correct role's turn sequence:

```
Agent Wrapper (role=implementation) → LLM API Proxy → roles.implementation.turns[N]
```

**3. Fleet execution on real workspaces:**

Executors enroll with the server and operate on real temp directories. Commands
dispatched by the implementation agent actually execute (`python3 -c "..."` runs).
The test verifies:

- Command output in SSE events (stdout captured)
- Files created on leader workspace exist
- Files synced to follower workspaces

**4. Channel presence tracking:**

The `channel_events` timeline allows the test to simulate user presence changes.
When the user switches from Slack to Telegram, the `StatusReporter` routes
subsequent notifications to Telegram. The test verifies that:

- Pre-switch notifications go to Slack (wiremock received requests)
- Post-switch notifications go to Telegram (wiremock received requests)

## Event Verification Strategy

### Three-Layer Verification

```
Layer 1: SSE Event Stream
─────────────────────────
Collect all events from /api/v1/sessions/{id}/events SSE endpoint.
Match against expected_events in order, with interleaving tolerance.

Layer 2: Channel Delivery
─────────────────────────
Inspect wiremock received_requests() on mock Slack and Telegram.
Verify:
  - Correct messages delivered to correct channels at correct times
  - Thread propagation (thread_ts for Slack, reply_to for Telegram)
  - Urgency mapping (colors for Slack, emoji for Telegram)
  - Presence-aware routing (messages follow the user's active channel)

Layer 3: Workspace State
────────────────────────
After scenario completes, inspect filesystem:
  - Files created by implementation agent exist
  - Content matches expected
  - Fleet followers have synced copies
```

### Event Matcher Extensions

The existing `FleetEventMatcher` and `ScenarioMatcher` handle SSE events and
scenario playback. The unified test adds a `ChannelEventMatcher`:

```rust
pub struct ChannelEventMatcher {
    expected_outbound: Vec<ExpectedChannelMessage>,
}

pub struct ExpectedChannelMessage {
    pub channel: String,          // "slack", "telegram"
    pub category: Option<String>, // "task_progress", "task_completed"
    pub content_contains: Option<String>,
    pub urgency: Option<Urgency>,
    pub thread_id: Option<String>,
}
```

## Evidence Capture

Every test run produces a comprehensive dump directory:

```
dumps/<timestamp>_unified_e2e/
├── test-config.json                # Full test configuration
├── scenario.yaml                   # The scenario file used
├── proxy-logs.jsonl                # LLM API Proxy request/response log
├── server-logs.jsonl               # REST server logs
├── loop-driver-logs.jsonl          # TypeScript loop driver logs
├── sessions/
│   ├── sess-001-manager/
│   │   ├── role.txt                # "manager_agent"
│   │   ├── prompt.txt              # Full prompt including Semantic Index results
│   │   ├── transcript.jsonl        # ACP message log
│   │   └── result.json             # Strategy selection result
│   ├── sess-002-implementation/
│   │   ├── role.txt
│   │   ├── transcript.jsonl
│   │   └── tool-executions.jsonl   # Real command outputs
│   ├── sess-003-coordinator/
│   ├── sess-004-reviewer/
│   └── sess-005-supervisor/
├── fleet/
│   ├── assignment.json             # Fleet assignment (leader + followers)
│   ├── leader-workspace/           # Leader workspace snapshot
│   ├── follower-0-workspace/       # Follower workspace snapshot
│   ├── sync-fence-logs.jsonl       # Mutagen sync events
│   └── host-execution-logs.jsonl   # Per-host command results
├── channels/
│   ├── slack-outbound.jsonl        # Messages sent to Slack (from wiremock)
│   ├── telegram-outbound.jsonl     # Messages sent to Telegram (from wiremock)
│   ├── inbound-timeline.jsonl      # Injected inbound messages
│   └── presence-changes.jsonl      # Channel switching events
├── events/
│   ├── sse-events.jsonl            # All SSE events collected
│   ├── event-match-results.json    # Expected vs actual event matching
│   └── channel-match-results.json  # Expected vs actual channel delivery
├── workspace-before.tar.gz         # Workspace at test start
├── workspace-after.tar.gz          # Workspace at test end
└── SUMMARY.md                      # Auto-generated test summary
```

## Implementation Phases

### Phase 1: Scenario Format Extension

Extend `ah-scenario-format` with:

- `roles` map with `role_identification` metadata
- `channel_events` timeline
- `fleet` configuration block
- `workspace_assertions` block
- `fleet_dispatch` annotation on tool calls
- `expected_events` extended with channel and fleet event types

### Phase 2: LLM API Proxy Multi-Role Mode

Extend the proxy with:

- Role routing via HTTP header or API key pattern
- Per-role turn tracking (independent state machines)
- Coordinated scenario loading from the extended format

### Phase 3: Channel Test Infrastructure

Build channel simulation layer:

- `ChannelTestHarness`: manages mock Slack/Telegram servers
- `InboundInjector`: injects messages into ChannelRouter per timeline
- `OutboundCollector`: captures messages sent to mock servers
- `PresenceTracker`: simulates user channel switching

### Phase 4: Unified Orchestrator

Wire everything together:

- `UnifiedTestOrchestrator`: lifecycle management
- Fleet setup with real executors
- Agent wrapper installation with role routing
- Loop driver execution with SSE collection
- Three-layer verification (events, channels, workspace)

### Phase 5: Evidence Capture & Reporting

- Dump directory structure
- Auto-generated SUMMARY.md with pass/fail for each verification layer
- CI integration with artifact upload on failure

## Relationship to Existing Test Infrastructure

This unified test **builds on** and **reuses** existing infrastructure:

| Component           | From                                   | Extended How                                  |
| ------------------- | -------------------------------------- | --------------------------------------------- |
| Scenario format     | `ah-scenario-format`                   | Add `roles`, `channel_events`, `fleet` blocks |
| LLM API Proxy       | `llm-api-proxy`                        | Add multi-role coordinated mode               |
| Agent wrappers      | `E2E-Long-Horizon-Testing-Design.md`   | Reuse directly                                |
| Fleet orchestration | `Fleet-E2E-Test-Design.md`             | Reuse `FleetTestOrchestrator`                 |
| SSE collection      | `ACP-Scenario-Test-Design.md`          | Reuse `TestHarness` pattern                   |
| Event matching      | `FleetEventMatcher`, `ScenarioMatcher` | Add `ChannelEventMatcher`                     |
| Evidence capture    | `E2E-Long-Horizon-Testing-Design.md`   | Extend with channel dumps                     |

The unified test is **not** a replacement for the focused tests. It is the
**integration test** that validates all subsystems work together. The focused
tests (ACP scenarios, fleet E2E, long-horizon) continue to test individual
subsystems in isolation.

## Test Execution

```bash
# Run the unified E2E test (mock fleet mode)
AH_UNIFIED_E2E=1 just test-rust-single unified_e2e

# Run with container fleet (more realistic)
AH_UNIFIED_E2E=1 AH_FLEET_E2E_MODE=container \
  just test-rust-single unified_e2e

# Run with evidence capture
AH_UNIFIED_E2E=1 AH_E2E_DUMP_DIR=./dumps \
  just test-rust-single unified_e2e
```

## License

Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
