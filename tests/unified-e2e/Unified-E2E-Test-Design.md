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
                                       │     LlmMockServer                │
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

## Scenario Format: Single Timeline with Role Tags

The existing [Scenario Format](../../specs/Public/Scenario-Format.md) defines a single
`timeline[]` array of events. The multi-role extension preserves this — there is still
**one timeline** that reads top-to-bottom like a screenplay. The only addition is an
optional `role` field on any event, telling the `LlmMockServer` which agent session
consumes that event.

### Design Principle: One Timeline, Role-Tagged Events

Events without a `role` field behave exactly as today (test harness actions, user
inputs, assertions). Events with a `role` field are consumed by the `LlmMockServer`
only when the corresponding agent session makes a request. The mock server maintains a
per-role cursor into the shared timeline, advancing past events tagged for other roles.

This means:

- **Temporal ordering is explicit.** The manager agent's events appear before the
  implementation agent's events because that's the execution order.
- **Channel events and role events interleave naturally.** A presence change appears
  between the implementation phase and the review phase, exactly where it happens.
- **No parallel timeline synchronization problem.** The orchestrator drives one
  phase at a time; the single timeline reflects this.

```yaml
# The ONLY new constructs added to the scenario format:
#   role: <id>             Optional field on any timeline event
#   channelInbound: {...}  New event type for simulated user messages
#   presenceChange: {...}  New event type for channel switching
#   fleet: {...}           Top-level fleet shape configuration
#   server.roles: {...}    Per-role LlmMockServer configuration
```

### Extended Schema

```yaml
# tests/unified-e2e/scenarios/full-loop-with-fleet-and-channels.yaml

name: unified-e2e-full-loop
tags: ['e2e', 'unified', 'fleet', 'channels']

repo:
  init: true
  files:
    - path: 'README.md'
      contents: '# Test Project'

fleet:
  shape:
    linux: { min: 2, max: 2 }
  mode: coordinated
  workspace_fixture: fixtures/sample-workspace

# Per-role LlmMockServer configuration.
# Role identification: mock server extracts role from API key pattern (test-key-<role>)
# or initial prompt content ("You are an Implementation Agent").
# No custom headers required — works with unmodified third-party agents.
server:
  mode: mock
  roles:
    manager_agent:
      llmApiStyle: anthropic
      # Identified by: API key test-key-manager_agent OR prompt "You are the Start-Up Agent"
    implementation:
      llmApiStyle: anthropic
      # Identified by: API key test-key-implementation OR prompt "You are an Implementation Agent"
    coordinator:
      llmApiStyle: anthropic
      # Identified by: API key test-key-coordinator OR prompt "You are a Coordinator Agent"
    reviewer_code_quality:
      llmApiStyle: anthropic
      # Identified by: API key test-key-reviewer_code_quality OR prompt "You are a Review Agent"
    supervisor:
      llmApiStyle: anthropic
      # Identified by: API key test-key-supervisor OR prompt "You are the Supervisor Agent"

# ── Single unified timeline ───────────────────────────────────
#
# Reads top-to-bottom like a screenplay. Each event is a standard
# Scenario-Format event, optionally tagged with `role` to indicate
# which agent session consumes the LLM response.
#
timeline:
  # ════════════════════════════════════════════════════════════
  # ACT 1: User sends task via Slack
  # ════════════════════════════════════════════════════════════
  - channelInbound:
      channel: slack
      content: 'Implement a hello.py file with a greet() function and run tests on all machines'
      sender: 'U12345'
      thread_id: '1700000001.000100'

  # ════════════════════════════════════════════════════════════
  # ACT 2: Manager Agent analyzes and selects strategy
  # ════════════════════════════════════════════════════════════
  - role: manager_agent
    llmResponse:
      - assistant:
          - - 100
            - >-
              Based on the project context, this is a straightforward task.
              I'll delegate with the ONE-OFF strategy.
  - role: manager_agent
    complete:
      structured_output:
        strategy: ONE_OFF
        reasoning: 'Simple single-file task'

  # Status update goes to Slack (user's current active channel)
  - assert:
      channel_outbound:
        channel: slack
        category: task_progress

  # ════════════════════════════════════════════════════════════
  # ACT 3: Implementation Agent creates file and runs fleet tests
  # ════════════════════════════════════════════════════════════
  - role: implementation
    llmResponse:
      - assistant:
          - - 100
            - "I'll create the hello.py file with the greet function."
  - role: implementation
    writeFile:
      path: 'src/hello.py'
      content: |
        def greet(name: str) -> str:
            return f"Hello, {name}!"

        if __name__ == "__main__":
            print(greet("World"))

  - role: implementation
    llmResponse:
      - assistant:
          - - 100
            - 'File created. Running tests on all fleet machines.'
  - role: implementation
    runCmd:
      cmd: 'python3 -c "from src.hello import greet; assert greet(\"Test\") == \"Hello, Test!\""'
      cwd: '.'
      result: ''
      status: 'ok'

  - role: implementation
    llmResponse:
      - assistant:
          - - 100
            - 'Tests pass on all machines. Task complete.'
  - role: implementation
    complete: {}

  # ════════════════════════════════════════════════════════════
  # ACT 4: User switches to Telegram
  # ════════════════════════════════════════════════════════════
  - presenceChange:
      active_channel: telegram

  # ════════════════════════════════════════════════════════════
  # ACT 5: Coordinator selects reviewers
  # ════════════════════════════════════════════════════════════
  - role: coordinator
    llmResponse:
      - assistant:
          - - 100
            - 'Simple implementation. Requesting a basic code quality review.'
  - role: coordinator
    complete:
      structured_output:
        outcome: request_reviews
        reviewers:
          - { type: code_quality, priority: low }

  # Status update now goes to Telegram (user switched)
  - assert:
      channel_outbound:
        channel: telegram
        category: task_progress

  # ════════════════════════════════════════════════════════════
  # ACT 6: Code quality review
  # ════════════════════════════════════════════════════════════
  - role: reviewer_code_quality
    llmResponse:
      - assistant:
          - - 100
            - 'Code is clean, follows conventions. Approved.'
  - role: reviewer_code_quality
    complete:
      structured_output:
        verdict: approved

  # ════════════════════════════════════════════════════════════
  # ACT 7: Supervisor approves
  # ════════════════════════════════════════════════════════════
  - role: supervisor
    llmResponse:
      - assistant:
          - - 100
            - 'All deliverables complete. Tests pass across fleet. Approved.'
  - role: supervisor
    complete:
      structured_output:
        decision: DEVELOPMENT_COMPLETE

  # Completion notification delivered to Telegram
  - assert:
      channel_outbound:
        channel: telegram
        category: task_completed
        content_contains: 'completed'

  # ════════════════════════════════════════════════════════════
  # Final workspace assertions
  # ════════════════════════════════════════════════════════════
  - assert:
      fs:
        exists: ['src/hello.py']
      file_contains:
        path: 'src/hello.py'
        text: 'def greet'

expect:
  exitCode: 0
```

### What Changed vs the Standard Format

| Aspect                    | Change             | Details                                                                    |
| ------------------------- | ------------------ | -------------------------------------------------------------------------- |
| `timeline[]` event types  | **Unchanged**      | `llmResponse`, `writeFile`, `runCmd`, `complete`, `assert` — all identical |
| `role` field on events    | **New (optional)** | Tags an event to a specific agent role for `LlmMockServer` routing         |
| `channelInbound` event    | **New**            | Simulates a user message arriving on a channel                             |
| `presenceChange` event    | **New**            | Simulates the user switching their active channel                          |
| `assert.channel_outbound` | **New**            | Asserts a message was delivered to a specific channel                      |
| `server.roles`            | **New**            | Per-role `LlmMockServer` config (replaces single `server.llmApiStyle`)     |
| `fleet`                   | **New**            | Fleet shape for executor provisioning                                      |

The `role` field is the key innovation. It's a single optional string field added to
any existing timeline event. The `LlmMockServer` uses it to route: when the implementation
agent makes an LLM request, the mock server scans the timeline for the next event tagged
`role: implementation` and returns that response.

### How the LlmMockServer Consumes the Timeline

```
Timeline (single array):
  [channel_inbound]                    ← harness injects, mock server ignores
  [role:manager,    llmResponse]       ← mock server serves to manager session
  [role:manager,    complete]          ← mock server serves to manager session
  [assert]                             ← harness checks, mock server ignores
  [role:impl,       llmResponse]       ← mock server serves to implementation session
  [role:impl,       writeFile]         ← agent executes, mock server ignores (tool use)
  [role:impl,       llmResponse]       ← mock server serves to implementation session
  [role:impl,       runCmd]            ← agent executes, mock server ignores (tool use)
  [role:impl,       llmResponse]       ← mock server serves to implementation session
  [role:impl,       complete]          ← mock server serves to implementation session
  [presenceChange]                     ← harness processes, mock server ignores
  [role:coordinator, llmResponse]      ← mock server serves to coordinator session
  ...
```

Each role has a cursor. When the manager agent's session makes its first LLM request,
the mock server scans forward from cursor=0, skips events not tagged `role: manager_agent`,
and returns the first matching `llmResponse`. The cursor advances past it. Non-LLM
events (tool use, assertions, channel events) are consumed by the harness or the
agent itself — the mock server never sees them.

This is exactly how the existing single-role `ScenarioPlayer` works, with one
additional filter: skip events whose `role` doesn't match the requesting session.

### How the LlmMockServer Identifies Roles (No Custom Headers Required)

The mock server must identify which role an LLM request belongs to **without** requiring
the agent (Claude Code, Codex, etc.) to send custom headers. Three mechanisms are
used, in priority order:

1. **API key pattern** (primary for E2E tests): The agent wrapper script sets
   `ANTHROPIC_API_KEY=test-key-implementation`. The mock server extracts "implementation"
   from the key prefix. This works because the REST server passes the API key through
   to the agent process, and the agent includes it in LLM requests.

2. **Initial prompt content** (fallback): The loop driver's prompt templates have
   distinctive role identifiers: "You are an Implementation Agent", "You are a
   Coordinator Agent", etc. The mock server matches these against the first user message
   to identify the role. This works with any agent without wrapper changes.

3. **Explicit header** (test infrastructure only): `X-AH-E2E-Role` header for
   direct testing of the mock server without a real agent.

The real execution flow:

```
1. Loop driver calls createTask() with labels: {role: "implementation", ...}
2. REST server spawns agent process with ANTHROPIC_API_KEY=test-key-implementation
   and ANTHROPIC_BASE_URL pointing to the LlmMockServer
3. Agent (Claude Code) sends LLM request with Authorization: Bearer test-key-implementation
4. Mock server extracts "implementation" from API key → routes to implementation timeline
5. Mock server returns the next llmResponse tagged role: implementation
6. Agent processes response, executes tools, sends next request
7. Mock server advances the implementation cursor, returns next response
```

This design means:

- **No changes to third-party agents** — they use standard LLM API auth
- **No custom headers** — agents don't need to know about roles
- **Agent wrappers are minimal** — just set API key and base URL
- **The loop driver controls the flow** — it decides when to create each role's session

## Test Orchestrator Architecture

### UnifiedTestOrchestrator

The orchestrator manages the complete lifecycle:

```
┌─────────────────────────────────────────────────────────────────────────────────┐
│                      UnifiedTestOrchestrator                                     │
│                                                                                  │
│  Setup Phase:                                                                    │
│  ┌───────────────┐  ┌────────────────┐  ┌──────────────┐  ┌────────────────┐  │
│  │ Parse scenario│→ │ Start           │→ │ Start Server │→ │ Enroll fleet   │  │
│  │ (multi-stream)│  │ LlmMockServer  │  │ + channels   │  │ executors      │  │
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
    proxy_handle: ProxyHandle,           // LlmMockServer (multi-role mode)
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

**2. Role identification in the `LlmMockServer`:**

When the loop driver spawns agent sessions, agent wrapper scripts set the
`X-AH-E2E-Role` header (or use role-specific API keys). The mock server's coordinated
mode routes each request to the correct role's turn sequence:

```
Agent Wrapper (role=implementation) → LlmMockServer → roles.implementation.turns[N]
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
├── proxy-logs.jsonl                # LlmMockServer request/response log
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

Extend `ah-scenario-format` with the single-timeline role-tag model:

- Add optional `role: <id>` field to the `TimelineEvent` enum/struct
- Add `channelInbound` event type (channel, content, sender, thread_id)
- Add `presenceChange` event type (active_channel)
- Add `server.roles` config map (role_id → llmApiStyle + matchHeader)
- Add `fleet` top-level config block (shape, mode, workspace_fixture)
- Add `assert.channel_outbound` assertion (channel, category, content_contains)
- Parse and validate the extended format; existing single-role scenarios unchanged

### Phase 2: LlmMockServer Multi-Role Mode

Extend the mock server's `ScenarioPlayer` to support role-filtered playback:

- Load `server.roles` config from the scenario
- When a request arrives, read the role from `X-AH-E2E-Role` header
- Maintain a per-role cursor into the shared timeline
- Skip events tagged for other roles when advancing a cursor
- Events without a `role` field are ignored by the mock server (harness-only)

### Phase 3: Channel Test Infrastructure

Build the channel simulation layer that processes `channelInbound` and
`presenceChange` events from the timeline:

- `ChannelTestHarness`: starts wiremock servers for Slack/Telegram, creates
  channels pointing at them, wires into ChannelRouter
- `InboundInjector`: processes `channelInbound` events by pushing messages
  into the ChannelRouter's inbound stream
- `OutboundCollector`: captures wiremock received_requests as channel outbound
  evidence for `assert.channel_outbound` verification
- `PresenceTracker`: processes `presenceChange` events by updating the
  ChannelRouter's active channel preference

### Phase 4: Unified Orchestrator & Full E2E Test

Wire everything together into a running test:

- `UnifiedTestOrchestrator`: lifecycle management (proxy, server, fleet, channels)
- Fleet setup with real mock executors on temp workspaces
- Agent wrapper installation with role routing environment variables
- Loop driver execution collecting SSE events
- Three-layer verification: SSE events, channel delivery, workspace file state
- The actual test function that loads the scenario and runs end-to-end

### Phase 5: Evidence Capture & CI Integration

- Dump directory structure for debugging failed tests
- Auto-generated SUMMARY.md with pass/fail per verification layer
- Justfile target and CI workflow snippet

## Relationship to Existing Test Infrastructure

This unified test **builds on** and **reuses** existing infrastructure:

| Component           | From                                   | Extended How                                  |
| ------------------- | -------------------------------------- | --------------------------------------------- |
| Scenario format     | `ah-scenario-format`                   | Add `roles`, `channel_events`, `fleet` blocks |
| `LlmMockServer`     | `llm-api-proxy`                        | Add multi-role coordinated mode               |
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
