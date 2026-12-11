# E2E Test Infrastructure - Technical Design

This document describes the technical architecture of the E2E test infrastructure
for validating AI coding agent integration. The tests cover multiple concerns:

- **Agent Protocol Compliance**: ACP (Agent Client Protocol) and native TUI modes
- **REST API Integration**: Full HTTP/SSE event pipeline with real tool execution
- **Sandbox Enforcement**: Network isolation, secrets protection, process containment
- **Filesystem Isolation**: Working copy modes (git_worktree, overlay, ZFS/Btrfs snapshots)
- **Event Capture**: TTY output parsing, command tracing, session file watching
- **Cross-Agent Parity**: Same scenarios tested across OpenCode, Codex, Claude Code, Goose

> **Note:** This document provides architectural overview. For full understanding,
> follow the implementation references linked throughout. Key entry points:
>
> - **ACP Protocol**: `crates/ah-agents/src/acp_session.rs`, `crates/ah-rest-server/src/acp_client.rs`
> - **TTY Capture**: `crates/ah-recorder/src/passthrough_recorder.rs`
> - **Command Tracing**: `crates/ah-command-trace-shim/src/lib.rs`
> - **`LlmMockServer`**: `crates/llm-api-proxy/src/scenario/mod.rs`
> - **Session Watchers**: `crates/ah-agents/src/session_watchers/`
> - **Task Execution**: `crates/ah-core/src/task_executor.rs`
> - **Sandbox/FS Isolation**: `crates/ah-sandbox/`, `crates/ah-fs-snapshots/`
> - **Test Filesystem Setup**: `specs/Test-Filesystem.md`
> - **E2E Test Harnesses**: `tests/e2e-tests/acp-client-runs-scenario/src/`

## Table of Contents

- [Architecture Overview](#architecture-overview)
- [Test Harness Abstraction](#test-harness-abstraction)
- [Four Delivery Mechanisms](#four-delivery-mechanisms)
- [Matrix Testing Infrastructure](#matrix-testing-infrastructure)
- [Debug Logging Infrastructure](#debug-logging-infrastructure)
- [Agent Types and Capabilities](#agent-types-and-capabilities)
- [Event Flow and Conversion](#event-flow-and-conversion)
- [Key Components](#key-components)
- [Source File Organization](#source-file-organization)

## Architecture Overview

The test infrastructure validates agent integration through a unified abstraction
that supports multiple delivery mechanisms and verification dimensions:

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                         UNIFIED TEST HARNESS                                │
│                                                                             │
│  ┌─────────────────────────────────────────────────────────────────────┐   │
│  │                      TestHarness Trait                               │   │
│  │  • send_prompt(prompt) → Vec<TestEvent>                             │   │
│  │  • last_stop_reason() → Option<StopReason>                          │   │
│  │  • cleanup()                                                         │   │
│  └──────────────────────┬──────────────────────────────────────────────┘   │
│                         │                                                   │
│         ┌───────────────┼───────────────┬───────────────┐                  │
│         ▼               ▼               ▼               │                  │
│  ┌─────────────┐ ┌─────────────┐ ┌─────────────┐       │                  │
│  │ AcpClient   │ │ LocalTask   │ │ RestTask    │       │                  │
│  │ Harness     │ │ Harness     │ │ Harness     │       │                  │
│  └──────┬──────┘ └──────┬──────┘ └──────┬──────┘       │                  │
│         │               │               │               │                  │
│         ▼               ▼               ▼               │                  │
│  ┌─────────────────────────────────────────────────────┴────────────────┐ │
│  │                    Shared Test Infrastructure                         │ │
│  │  • Scenario files (tests/scenarios/*.yaml)                           │ │
│  │  • AcpScenarioPlaybackAgent for deterministic responses               │ │
│  │  • LlmMockServer for API translation testing                         │ │
│  │  • TestEvent abstraction for unified assertions                      │ │
│  └──────────────────────────────────────────────────────────────────────┘ │
└─────────────────────────────────────────────────────────────────────────────┘
```

### Design Goals

1. **Protocol-Independent Testing**: Write tests once, run across all delivery mechanisms
2. **Agent-Aware Assertions**: Handle known quirks and behavioral differences per agent
3. **Event Parity Validation**: Verify same scenario produces equivalent events everywhere
4. **Fail-Fast on Misconfiguration**: Unavailable agents/harnesses indicate environment errors that must be addressed
5. **Process Lifecycle Management**: Clean startup and shutdown with timeout handling

### Test Architecture Philosophy: Mock Only the LLM

These integration tests mock **only the LLM Provider** - everything else executes for real.
This applies to both ACP protocol tests and Native TUI tests:

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                    TEST EXECUTION FLOW (Two Paths)                          │
│                                                                             │
│                         ┌──────────────┐                                    │
│                         │ LlmMock      │                                    │
│                         │ Server       │                                    │
│                         │ (MOCKED)     │                                    │
│                         │              │                                    │
│                         │ Returns      │                                    │
│                         │ scripted LLM │                                    │
│                         │ responses    │                                    │
│                         └──────┬───────┘                                    │
│                                │                                            │
│              ┌─────────────────┴─────────────────┐                          │
│              ▼                                   ▼                          │
│  ┌───────────────────────────┐     ┌───────────────────────────┐           │
│  │ ACP PATH                  │     │ NATIVE TUI PATH           │           │
│  │                           │     │                           │           │
│  │ Agent ◀──ACP──▶ ACP Client│     │ Agent runs natively       │           │
│  │                           │     │   ├─▶ Executes tools      │           │
│  │ ACP Client EXECUTES       │     │   ├─▶ Writes session files│           │
│  │ tools on behalf of agent  │     │   └─▶ Produces TTY output │           │
│  │                           │     │                           │           │
│  │ Events via ACP protocol   │     │ Events captured via:      │           │
│  │                           │     │   • Session file watchers │           │
│  │                           │     │   • Command trace shim    │           │
│  │                           │     │   • TTY output parsing    │           │
│  └─────────────┬─────────────┘     └─────────────┬─────────────┘           │
│                │                                 │                          │
│                └─────────────────┬───────────────┘                          │
│                                  ▼                                          │
│                          ┌──────────────┐                                   │
│                          │ Test         │                                   │
│                          │ Filesystem   │                                   │
│                          │ (real files, │                                   │
│                          │ real effects)│                                   │
│                          └──────────────┘                                   │
└─────────────────────────────────────────────────────────────────────────────┘
```

**What is mocked:**

- LLM API responses (via scenario YAML files loaded by `LlmMockServer` for real agents)
- `AcpScenarioPlaybackAgent` can also play scenario files directly without the mock server

**Implementation:** Two scenario playback mechanisms:

1. `LlmMockServer` (`crates/llm-api-proxy/src/scenario/mod.rs`) - converts scenario
   events to OpenAI/Anthropic API responses for real agents
2. `AcpScenarioPlaybackAgent` (`crates/mock-agent/src/executor.rs`) - plays scenarios directly via
   ACP protocol, used for infrastructure testing without real agents

**What runs for real:**

- Agent binary (OpenCode, Codex, Claude Code, Goose, `mock-agent`)
- Tool execution (file reads, writes, terminal commands)
- Filesystem side-effects
- Protocol layer (ACP JSON-RPC for ACP path, native agent protocols for TUI path)
- Event capture infrastructure (session watchers, command trace shim, TTY parsing)

**Why this architecture:**

- Tests complete pipelines: agent → tool execution → filesystem effects
- Catches real integration issues between components
- Only the non-deterministic part (LLM) is scripted
- Assertions can verify actual filesystem state
- Both ACP and native modes exercise real agent behavior

### Understanding ACP Protocol Roles

The ACP (Agent Client Protocol) has a **counterintuitive naming convention** that frequently
causes confusion. The roles are:

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                        ACP PROTOCOL ROLES                                   │
│                                                                             │
│  ┌─────────────────────────────────────────────────────────────────────┐   │
│  │ AGENT (ACP Server Role)                                              │   │
│  │                                                                       │   │
│  │ • The AI coding agent (OpenCode, Codex, Claude Code, playback agent) │   │
│  │ • DECIDES what tools to invoke based on LLM responses                │   │
│  │ • REQUESTS tool execution by calling ACP Client methods:             │   │
│  │   - terminal/create, terminal/output, terminal/waitForExit           │   │
│  │   - readTextFile, writeTextFile                                      │   │
│  │   - requestPermission                                                │   │
│  │ • SENDS notifications about its state (AgentMessageChunk, ToolCall)  │   │
│  └─────────────────────────────────────────────────────────────────────┘   │
│                              │                                              │
│                              │ ACP JSON-RPC (bidirectional)                 │
│                              ▼                                              │
│  ┌─────────────────────────────────────────────────────────────────────┐   │
│  │ ACP CLIENT (ACP Client Role)                                         │   │
│  │                                                                       │   │
│  │ • The host application (TestAcpClient, REST Server, ah-tui)          │   │
│  │ • EXECUTES tools when the agent requests them                        │   │
│  │ • PROVIDES filesystem access, terminal execution, permissions        │   │
│  │ • RECEIVES notifications and forwards them to the user/test          │   │
│  └─────────────────────────────────────────────────────────────────────┘   │
└─────────────────────────────────────────────────────────────────────────────┘
```

**Key insight:** When the playback agent requests `terminal/create` with a command, the **ACP Client**
(not the agent) actually executes that command. The agent just decides WHAT to run; the
client decides HOW to run it and provides the results back.

**In different contexts:**

| Context          | Agent (ACP Server)           | ACP Client (executes tools)                 |
| ---------------- | ---------------------------- | ------------------------------------------- |
| AcpClientHarness | Real agent (OpenCode, Codex) | TestAcpClient in test code                  |
| LocalTaskHarness | playback agent               | `ah agent start --agent acp` infrastructure |
| RestTaskHarness  | playback agent (ideally)     | REST Server's ACP client                    |
| Production       | Real agent                   | `ah-tui` or REST Server                     |

**Common confusion:** The REST server is simultaneously:

- An **HTTP server** for RestTaskManager (serves REST API)
- An **ACP Client** for the playback agent (executes tools the agent requests)

**Implementation:** `AcpAgentSession` in `crates/ah-agents/src/acp_session.rs` manages the
agent subprocess and translates ACP messages to `SessionEvent`. The REST Server's ACP client
is in `crates/ah-rest-server/src/acp_client.rs`. The playback agent's scenario executor is
`ScenarioAgent` in `crates/mock-agent/src/executor.rs`.

## Test Harness Abstraction

### TestHarness Trait

The core abstraction enabling interchangeable harness implementations:

```rust
// src/test_harness.rs

#[async_trait(?Send)]
pub trait TestHarness: Send + Sync {
    /// Send a prompt and collect all resulting events
    async fn send_prompt(&mut self, prompt: &str) -> Result<Vec<TestEvent>>;

    /// Get the stop reason from the last prompt response
    fn last_stop_reason(&self) -> Option<StopReason>;

    /// Clean up resources (processes, connections, temp files)
    async fn cleanup(&mut self) -> Result<()>;
}
```

The `?Send` bound allows harnesses that use `!Send` futures (required for AcpClientHarness
which uses `LocalSet` for its async runtime).

**Note on tool results:** In the "Mock Only the LLM" architecture, tool results come from
real execution - there is no method to inject fake tool results:

- **ACP mode**: The ACP Client (`TestAcpClient`) implements tool handlers that actually
  execute file operations, terminal commands, etc.
- **Playback agent**: Scenario files specify what tool calls the agent makes; the ACP Client
  executes them for real.
- **Native TUI**: Agents execute tools directly.

### TestEvent Enum

Protocol-agnostic event representation for unified assertions:

```rust
pub enum TestEvent {
    /// Agent's text response (from AgentMessageChunk or TaskEvent)
    Text { content: String, ts: DateTime<Utc> },

    /// Tool invocation (from ToolCall or TaskEvent::ToolUse)
    ToolUse {
        name: String,
        args: serde_json::Value,
        execution_id: String,
        ts: DateTime<Utc>,
    },

    /// Tool execution result
    ToolResult {
        name: String,
        output: String,
        execution_id: String,
        ts: DateTime<Utc>,
    },

    /// Internal reasoning (Anthropic thinking blocks)
    Thinking { content: String, ts: DateTime<Utc> },

    /// State transition
    Status { state: TestState, ts: DateTime<Utc> },

    /// File modification
    FileEdit { path: String, description: String, ts: DateTime<Utc> },

    /// File read operation
    FileRead { path: String, ts: DateTime<Utc> },

    /// Log message
    Log { level: String, message: String, ts: DateTime<Utc> },
}
```

### HarnessConfig

Common configuration for all harness types:

```rust
pub struct HarnessConfig {
    /// Path to the scenario YAML file
    pub scenario_path: PathBuf,

    /// Maximum time to wait for operations
    pub timeout: Duration,

    /// Working directory for agent operations
    pub working_dir: PathBuf,
}
```

## Four Delivery Mechanisms

### 1. AcpClientHarness (Direct ACP) - Limited Utility

**File**: `src/acp_harness.rs`

**Status**: This harness has limited utility in its current form. See "Future Direction" below.

The current implementation connects directly to an agent's ACP stdio interface,
bypassing Agent Harbor's infrastructure entirely. While this tests raw ACP protocol
compliance, it doesn't exercise the Agent Harbor stack.

```
┌──────────────┐     ┌──────────────┐     ┌──────────────┐
│ Test Runner  │────▶│ LlmMockServer│◀────│ Real Agent   │
│              │     │              │     │ (OpenCode,   │
│ ACP Client   │────▶│ (mock LLM)   │     │  Codex, etc) │
│ (JSON-RPC)   │     └──────────────┘     └──────────────┘
└──────────────┘
        ↑
   Direct connection bypasses Agent Harbor
```

**Known Limitations**:

- **Bypasses Agent Harbor**: Connects directly to agent, doesn't test `ah acp` bridge
- **Cannot use MockAgent**: Requires real agents that connect to `LlmMockServer`
- **LocalSet constraints**: Builder has issues with `block_in_place` inside LocalSet

**Future Direction**: A more useful test would exercise `ah acp` - Agent Harbor's ACP
bridge mode (see `specs/CLI.md`). In this configuration:

```
┌──────────────┐     ┌──────────────┐     ┌──────────────┐     ┌──────────────┐
│ Test Runner  │────▶│ ah acp       │────▶│ Real Agent   │────▶│ LlmMock      │
│              │     │ (ACP bridge) │     │ (upstream)   │     │ Server       │
│ ACP Client   │     │              │     │              │     │ (mock LLM)   │
│ (downstream) │     │ AH executes  │     │              │     │              │
│              │     │ tools, etc.  │     │              │     │              │
└──────────────┘     └──────────────┘     └──────────────┘     └──────────────┘
```

- `ah acp` acts as ACP **client** towards upstream agent (OpenCode, Codex, etc.)
- `ah acp` acts as ACP **server** towards downstream test client
- Agent Harbor handles tool execution, sandboxing, working copies, snapshots
- This would test the full Agent Harbor ACP integration stack

**Testing Policy - `--daemonize=never`:**

When testing `ah acp` bridge mode, always use `--daemonize=never` to prevent background
daemon spawning. This ensures:

1. Tests have direct control over process lifecycle
2. Clean teardown without orphaned daemon processes
3. Deterministic test behavior (no shared daemon state)
4. Fail-fast on errors (no daemon restart recovery)

```rust
// Correct: daemonize=never for testing
AcpClientBuilder::new()
    .acp_agent_cmd("mock-agent --scenario scenario.yaml")
    .daemonize_never()  // Required for testing
    .spawn()
    .await?;
```

### 2. LocalTaskHarness (Task Manager Socket)

**File**: `src/local_task_harness.rs`

Events flow through the LocalTaskManager via Unix domain socket. Tests the
task manager event forwarding infrastructure.

```
┌──────────────────────────────────────────────────────────────┐
│ Test Runner                                                  │
│                                                              │
│  LocalTaskManager.launch_task(params)                        │
│    params.acp_stdio_launch_command = "mock-agent --scenario" │
│                                                              │
└──────────────────────────┬───────────────────────────────────┘
                           │ spawns
                           ▼
┌──────────────────────────────────────────────────────────────┐
│ ah agent start --agent acp                                   │
│   └─▶ mock-agent --scenario scenario.yaml                    │
│         │ ACP JSON-RPC (stdout)                              │
│         ▼                                                    │
│   AcpAgentSession (direct semantic parsing)                  │
│     └─▶ TaskEvent → SessionEvent → socket                    │
└──────────────────────────┬───────────────────────────────────┘
                           │ Unix socket
                           ▼
┌──────────────────────────────────────────────────────────────┐
│ LocalTaskManager.task_events_receiver()                      │
│   └─▶ TaskEvent stream → TestEvent conversion                │
└──────────────────────────────────────────────────────────────┘
```

**Event Flow**:

1. Test creates `LocalTaskManager` with mock multiplexer
2. Launches task with the playback agent (`mock-agent`) via `acp_stdio_launch_command`
3. Agent events flow through task manager socket to LocalTaskManager
4. Test subscribes via `task_events_receiver()`
5. Converts `TaskEvent` to `TestEvent`

**Key Components**:

- `LocalTaskManager`: Generic task manager from `ah-core`
- `MockMultiplexer`: Mock terminal multiplexer (no X11/tmux needed)
- Task manager socket for event forwarding

**Implementation Notes**:

- Uses the playback agent (`mock-agent`) for deterministic behavior
- Does not require the mock server (the playback agent reads scenarios directly)
- Tests the event recording and forwarding infrastructure

**Known Limitations**:

- **Multi-turn conversations limited**: Prompt injection beyond initial launch
  requires further implementation work.

### 3. RestTaskHarness (REST API + SSE)

**File**: `src/rest_task_harness.rs`

Events flow through the REST server via Server-Sent Events (SSE). The harness uses
`DefaultServerDependencies` which exercises the full production code path including
real agent spawning, tool execution, sandbox enforcement, and working copy isolation.

The REST API supports two agent driving modes:

#### ACP Mode (via `acp_stdio_launch_command`)

Agent communicates via ACP protocol. Agent Harbor's ACP client executes tool operations.

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ RestTaskHarness - ACP Mode                                                  │
│                                                                             │
│  Test Runner ──▶ POST /api/v1/tasks                                        │
│                        │                                                    │
│                        ▼                                                    │
│  ┌──────────────────────────────────────────────────────────────┐          │
│  │ REST Server (TaskExecutor)                                    │          │
│  │   └─▶ spawn: mock-agent --scenario scenario.yaml             │          │
│  │              │                                                │          │
│  │              │ ACP JSON-RPC                                  │          │
│  │              ▼                                                │          │
│  │         ACP Client (EXECUTES operations)                     │          │
│  │           ├─▶ terminal/create → runs command in sandbox      │          │
│  │           ├─▶ writeTextFile → writes to working copy         │          │
│  │           └─▶ readTextFile → reads from working copy         │          │
│  │                       │                                       │          │
│  │                       ▼                                       │          │
│  │               SessionStore.broadcast(SessionEvent)           │          │
│  └──────────────────────────┬───────────────────────────────────┘          │
│                             │ SSE events                                    │
│                             ▼                                               │
│               RestTaskManager.task_events_receiver()                        │
└─────────────────────────────────────────────────────────────────────────────┘
```

#### Native TUI Mode (via `native_launch_command`)

Agent runs in native terminal mode. Agent executes tools directly; events captured
via session file watching and TTY output parsing.

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ RestTaskHarness - Native TUI Mode                                           │
│                                                                             │
│  Test Runner ──▶ POST /api/v1/tasks                                        │
│                        │                                                    │
│                        ▼                                                    │
│  ┌──────────────────────────────────────────────────────────────┐          │
│  │ REST Server (TaskExecutor)                                    │          │
│  │   └─▶ spawn: opencode --api-url $PROXY_URL                   │          │
│  │              │                                                │          │
│  │              │ Agent executes tools DIRECTLY                 │          │
│  │              │ (file ops, shell commands)                    │          │
│  │              │                                                │          │
│  │              ├─▶ Session file watchers capture events        │          │
│  │              ├─▶ Command trace shim captures tool calls      │          │
│  │              └─▶ TTY output parsed for responses             │          │
│  │                       │                                       │          │
│  │                       ▼                                       │          │
│  │               SessionStore.broadcast(SessionEvent)           │          │
│  └──────────────────────────┬───────────────────────────────────┘          │
│                             │ SSE events                                    │
│                             ▼                                               │
│               RestTaskManager.task_events_receiver()                        │
└─────────────────────────────────────────────────────────────────────────────┘
```

**What This Tests:**

- Full REST API + SSE event pipeline
- TaskExecutor workspace provisioning (working copy creation)
- Sandbox enforcement (both modes run inside sandbox when configured)
- Working copy isolation (git_worktree, overlay, snapshot modes)
- ACP mode: Production ACP client implementation
- Native mode: Session watchers, command tracing, TTY parsing
- Real filesystem side-effects (verifiable after test completion)

**Implementation Notes:**

- Uses `DefaultServerDependencies` for production code path
- Unique SQLite database per test cell prevents cross-test interference
- Supports sandbox configuration via `CreateTaskRequest.sandbox`
- Supports working copy modes via `CreateTaskRequest.working_copy_mode`
- Agent type determines which driving mode is used (ACP vs Native TUI)

### 4. NativeTuiHarness (PTY + Session File Watching)

**File**: `src/native_tui_harness.rs`

Tests agents in their native TUI mode, without ACP protocol, using PTY for terminal
interaction and session file watching for event capture.

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ NativeTuiHarness Architecture (Native TUI mode)                              │
│                                                                             │
│  Test Runner                                                                │
│      │                                                                      │
│      └─▶ NativeTuiHarness.send_prompt(text)                                 │
│              │ PTY input (simulates user typing)                            │
│              ▼                                                              │
│  ┌──────────────────────────────────────────────────────────────┐          │
│  │ Agent Binary (native mode)                                    │          │
│  │   • claude (Claude Code)                                      │          │
│  │   • codex (Codex)                                            │          │
│  │   • opencode-local (OpenCode)                                 │          │
│  │   • goose (Goose)                                            │          │
│  │                                                               │          │
│  │   Uses LlmMockServer as backend                               │          │
│  │   Writes session files to ~/.agent/...                       │          │
│  └───────────────────────────┬──────────────────────────────────┘          │
│                              │ Session file writes                          │
│                              ▼                                               │
│  ┌──────────────────────────────────────────────────────────────┐          │
│  │ Session File Watchers                                         │          │
│  │   • ClaudeCodeSessionWatcher                                  │          │
│  │   • CodexSessionWatcher                                       │          │
│  │   • OpenCodeSessionWatcher                                    │          │
│  │   • GooseSessionWatcher                                       │          │
│  │                                                               │          │
│  │   Parses agent-specific JSONL → SessionFileEvent              │          │
│  └───────────────────────────┬──────────────────────────────────┘          │
│                              │                                               │
│                              ▼                                               │
│  ┌──────────────────────────────────────────────────────────────┐          │
│  │ TestEvent conversion                                          │          │
│  └──────────────────────────────────────────────────────────────┘          │
└─────────────────────────────────────────────────────────────────────────────┘
```

**Key Architecture Point - Direct LLM API, No ACP:**

Unlike the other harnesses that use ACP protocol, NativeTuiHarness:

- Runs agents in their native TUI mode (as end users would)
- Captures events by watching session files the agents create
- Uses PTY to simulate terminal interaction
- Connects agents directly to `LlmMockServer` (no ACP wrapper)

**Session File Locations:**

| Agent      | Session Directory Pattern                                        |
| ---------- | ---------------------------------------------------------------- |
| OpenCode   | `~/.local/share/opencode/storage/session/{projectID}/ses_*.json` |
| ClaudeCode | `~/.claude/projects/{encoded-path}/{session-id}.jsonl`           |
| Codex      | `~/.codex/sessions/YYYY/MM/DD/{session-id}.rollout.jsonl`        |
| Goose      | `~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl`            |

**Implementation:** Session watchers in `crates/ah-agents/src/session_watchers/`:
`ClaudeCodeSessionWatcher`, `CodexSessionWatcher`, `OpenCodeSessionWatcher`.
Each uses `IncrementalJsonlParser` to track file offsets and parse new entries.

**Path Encoding for Claude Code:**

Claude Code encodes project paths by replacing `/` with `-`, keeping the leading dash:

- `/tmp/foo` → `-tmp-foo`
- `/home/user/project` → `-home-user-project`

**Event Flow:**

1. Test spawns `LlmMockServer` with scenario file
2. Test creates PTY and spawns agent pointing to proxy
3. Test sends prompt text via PTY
4. Agent creates/updates session files
5. Session watcher detects file changes, parses entries
6. SessionFileEvents converted to TestEvents

**Handling `loadSession` for Native TUI Agents:**

The Scenario-Format spec defines `sessionStart` as a boundary marker: events before
it are "historical" (replayed during ACP `session/load`), events after are "live".

For ACP agents, the playback agent streams historical events via ACP protocol during
session loading. But native TUI agents don't speak ACP - they load sessions from
their own session file formats.

The solution is to **seed session files** before launching native agents:

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ Native TUI LoadSession Flow                                                  │
│                                                                              │
│  1. Parse scenario, find sessionStart boundary                               │
│                                                                              │
│  2. For events BEFORE sessionStart:                                          │
│     └─▶ Use agent-specific SessionWriter to generate session file           │
│         • ClaudeCodeSessionWriter → ~/.claude/projects/{path}/{id}.jsonl    │
│         • CodexSessionWriter → ~/.codex/sessions/YYYY/MM/DD/{id}.jsonl      │
│         • OpenCodeSessionWriter → ~/.local/share/opencode/storage/...       │
│                                                                              │
│  3. Launch native agent with continue/resume flags:                          │
│     • claude --continue (or --resume <session-id>)                          │
│     • codex --resume <session-id>                                           │
│     • opencode --continue                                                    │
│                                                                              │
│  4. Agent loads session file, includes history in initial LLM request        │
│                                                                              │
│  5. LlmMockServer returns responses for events AFTER sessionStart            │
│                                                                              │
│  6. Test verifies agent included historical context in LLM request           │
└─────────────────────────────────────────────────────────────────────────────┘
```

**Verification Parity:**

This approach enables unified testing across both delivery mechanisms:

| Aspect            | ACP Mode                    | Native TUI Mode                 |
| ----------------- | --------------------------- | ------------------------------- |
| Historical events | Streamed via `session/load` | Pre-written to session file     |
| Agent launch      | Normal ACP connection       | `--continue` / `--resume` flags |
| LLM request       | Should include history      | Should include history          |
| Verification      | Check first LLM request     | Check first LLM request         |

The `LlmMockServer` can verify that both ACP agents and native TUI agents correctly
include the loaded session's historical messages in their initial request to the
LLM server. This proves session loading works correctly regardless of protocol.

The stronger AHR portability proof is specified separately in
`AHR-Resume-Migration-Test-Design.md`. That design requires a two-stage
record/migrate/resume test: record a real source agent into AHR, prove exact
agreement between scenario events, native session files, and AHR events, export
the AHR into a target agent's native session format, resume the target agent,
and assert the exact first inference request. It also defines the transparent
shim-injected request-capture matrix required for production monitoring
coverage.

**Current Implementation Status:**

- **OpenCode**: Works for new sessions. Session file seeding for `loadSession`
  scenarios not yet implemented.

- **Claude Code**: Path encoding fixed. Needs:
  1. Session file seeding using `ClaudeCodeSessionWriter`
  2. Launch with `--continue` or `--resume` flag
  3. Proxy to skip ACP `sessionStart` responses in native mode

- **Codex, Goose**: Similar implementation needed.

**Implementation Notes:**

- Uses `portable_pty` crate for cross-platform PTY support
- Session watchers are in `crates/ah-agents/src/session_watchers/`
- Session writers are in `crates/ah-agents/src/` (e.g., `claude_code/session_writer.rs`)
- Output matchers in `crates/ah-agents/src/output_matchers/` provide backup
  event capture from terminal output when session files aren't available

**Future Direction - Using `ah agent record`:**

The current NativeTuiHarness spawns agents directly, bypassing Agent Harbor's recording
infrastructure. A more comprehensive test would use `ah agent record` (see `specs/CLI.md`)
to wrap agent execution:

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ Future: NativeTuiHarness with ah agent record                               │
│                                                                             │
│  Test Runner                                                                │
│      │                                                                      │
│      └─▶ ah agent record -- opencode --api-url $PROXY_URL                  │
│              │                                                              │
│              │ PTY wrapper with session recording                          │
│              ▼                                                              │
│  ┌──────────────────────────────────────────────────────────────┐          │
│  │ ah agent record                                               │          │
│  │   • Captures PTY output with byte-perfect fidelity           │          │
│  │   • Records timing and resize events                         │          │
│  │   • Exposes session socket for followers                     │          │
│  │   • Writes .ahr recording file                               │          │
│  │         │                                                     │          │
│  │         └─▶ Agent Binary (wrapped)                           │          │
│  └──────────────────────────┬───────────────────────────────────┘          │
│                             │                                               │
│                             ▼                                               │
│                   Session socket + .ahr file for verification              │
└─────────────────────────────────────────────────────────────────────────────┘
```

This would test:

- `ah agent record` session recording infrastructure
- Session socket protocol for follower attachment (`ah show-sandbox-execution`)
- Recording file format (.ahr) generation
- PTY wrapper integration with real agents

**Useful Assertions:**

The most valuable assertions would verify consistency across multiple event sources
at each snapshot boundary:

| Source                   | What to Verify                                          |
| ------------------------ | ------------------------------------------------------- |
| Scenario events          | Expected LLM requests/responses from scenario file      |
| AHR recording            | Captured PTY output, timing, and snapshot markers       |
| Agent session files      | Agent-specific JSONL entries at snapshot time           |
| Snapshot indicator lines | Line numbers where `ah agent record` inserts indicators |

**Consistency Checks:**

1. **Event Parity**: Events from scenario file should match events captured in both
   the AHR recording and the agent's session files at each snapshot

2. **Snapshot Line Verification**: The lines where snapshot indicators appear in the
   AHR recording should match expected positions based on scenario structure

3. **Temporal Ordering**: Events across all sources should have consistent ordering
   relative to snapshot boundaries

4. **Content Matching**: Tool calls, responses, and thinking blocks should have
   matching content across scenario expectations, AHR capture, and session files

## Matrix Testing Infrastructure

### Agent Matrix (`matrix_runner.rs`)

Runs the same scenario across multiple agent types:

```rust
pub struct MatrixTestResults {
    /// Agents that passed the test
    pub passed: Vec<AgentType>,

    /// Agents that failed with error messages
    pub failed: Vec<(AgentType, String)>,

    /// Agents that were skipped (unavailable or incompatible)
    pub skipped: Vec<(AgentType, SkipReason)>,
}

pub enum SkipReason {
    /// Agent binary not found in PATH
    AgentNotAvailable,

    /// Scenario requires capabilities agent doesn't have
    ScenarioIncompatible(String),
}
```

**Usage**:

```rust
let results = run_matrix_test(&agents, &scenario_path, |agent, path| async move {
    run_agent_scenario_test(agent, path).await
}).await;

// Every listed agent must pass: a failed cell, a missing binary or an
// incompatible scenario fails the test.
ensure_matrix_results_all_passed(&results, &agents)?;
```

A matrix lists its agents explicitly, and every listed agent is required.
`ensure_matrix_results_all_passed` fails the test on a failed cell, on any
skip, and on fewer passes than listed agents. The one tolerated skip is a host
that cannot run the agent's binary: the runner's pre-flight probe sets the
agent's variable from `matrix_tracked_skip_env_vars` (for example
`AH_TEST_OPENCODE_INCOMPATIBLE`), and the skip is recorded through
`ci_skip_tracker`, so CI reports it rather than counting it as coverage. A
matrix that may run where some agents are not installed (an extension proof
that needs one real cell) instead requires at least one passing cell and
accepts only `AgentNotAvailable` skips. No matrix passes with every cell
skipped.

### Harness Matrix (`harness_matrix.rs`)

Runs the same scenario through multiple delivery mechanisms for parity testing:

```rust
pub enum HarnessType {
    AcpClient,
    LocalTask,
    RestTask,
}

pub struct HarnessMatrixResults {
    pub agent_type: AgentType,
    pub harness_types: Vec<HarnessType>,
    pub harness_events: Vec<(HarnessType, Vec<TestEvent>)>,
    pub skipped: Vec<(HarnessType, String)>,
    pub failed: Vec<(HarnessType, String)>,
}
```

**Parity Checking**:

- Event counts within tolerance: the largest count exceeds the smallest by at
  most half the smallest, or by 4 when that is more, to absorb architectural
  differences between harnesses (`src/harness_matrix.rs`)
- Same event types in similar order
- Same tool calls and execution IDs
- Same final stop reason

**Usage**:

```rust
let results = run_harness_matrix_test(
    AgentType::MockAgent,
    &harnesses,
    &scenario_path
).await?;

assert!(results.has_parity());
```

**Current State**:

- Parity tests pass for **LocalTask** and **RestTask** harnesses with MockAgent
- **AcpClient is skipped** when using MockAgent (requires real agents)

### Sandboxed Matrix Runner (`sandboxed_matrix_runner.rs`)

The sandboxed matrix runner extends matrix testing to support multiple dimensions:

- **Agent types** (MockAgent, OpenCode, Codex, ClaudeCode, Goose)
- **Working copy modes** (in_place, git_worktree, overlay, snapshot)
- **Sandbox profiles** (Disabled, NetworkIsolated, WithNetwork)
- **Execution modes** (DirectAcp, RestApi, NativeTui)

**Implementation:** `SandboxedMatrixConfig` and `ExecutionMode` enum in
`tests/e2e-tests/acp-client-runs-scenario/src/sandboxed_matrix_runner.rs`.
Working copy modes map to `WorkingCopyMode` in `crates/ah-domain-types/src/fs_snapshots.rs`.
Task execution via `TaskExecutor` trait in `crates/ah-core/src/task_executor.rs`.

#### Execution Modes

The runner supports three execution modes that control how scenarios are executed:

**1. DirectAcp Mode**

```
┌──────────────┐     ACP JSON-RPC     ┌──────────────┐
│ Test Runner  │◀────(stdin/stdout)───▶│ mock-agent   │
│              │                       │              │
│ ACP Client   │                       │ Reads        │
│ (direct)     │                       │ scenario.yaml│
└──────────────┘                       └──────────────┘
```

- Test spawns `mock-agent` directly as a child process
- Communication via ACP JSON-RPC over stdin/stdout
- The playback agent reads scenario file directly (no mock server needed)
- **Only supports MockAgent** - real agents need `LlmMockServer` for mock responses

**2. RestApi Mode**

RestApi mode supports two agent driving modes:

**2a. RestApi + ACP Agents (ACP Protocol)**

```
┌──────────────┐   HTTP/SSE   ┌──────────────┐   ACP    ┌──────────────┐
│ Test Runner  │◀────────────▶│ REST Server  │◀────────▶│ ACP Agent    │
│              │              │              │          │ (ACP Server) │
│ RestTask     │              │ TaskExecutor │          │              │
│ Harness      │              │ + ACP Client │          └──────┬───────┘
└──────────────┘              └──────────────┘                 │
                                     │                         ▼ (real agents only)
                                     │                  ┌──────────────┐
                                     ▼                  │ LlmMock      │
                              ┌──────────────┐          │ Server       │
                              │ Real         │          │ (mock LLM)   │
                              │ Filesystem   │          └──────────────┘
                              │ Operations   │
                              └──────────────┘
```

ACP agents implement the ACP protocol as servers. The REST Server acts as ACP client:

- **`mock-agent`**: Reads scenario files directly (no mock server needed)
- **codex-acp, claude-code-acp**: Real agents implementing ACP protocol, driven via `LlmMockServer`
- REST Server's ACP Client executes file/terminal operations requested by the agent
- **This tests the production ACP client code path**

**2b. RestApi + Native TUI Agents (TTY Capture + Command Tracing)**

```
┌──────────────┐   HTTP/SSE   ┌──────────────┐   PTY    ┌──────────────┐
│ Test Runner  │◀────────────▶│ REST Server  │◀────────▶│ Real Agent   │
│              │              │              │          │ (native TUI) │
│ RestTask     │              │ TaskExecutor │          │              │
│ Harness      │              │ + ah agent   │          └──────┬───────┘
└──────────────┘              │   record     │                 │
                              └──────┬───────┘                 ▼
                                     │                  ┌──────────────┐
                                     │                  │ LlmMock      │
               ┌─────────────────────┼─────────────────▶│ Server       │
               │                     │                  │ (mock LLM)   │
               │ Proxy notifications │                  └──────────────┘
               │ (tool calls, etc.)  │
               ▼                     │
        ┌──────────────┐             │
        │ Event        │◀────────────┤
        │ Correlation  │             │
        └──────────────┘             │
               │       ┌─────────────┴─────────────┐
               ▼       ▼                           ▼
        ┌──────────────┐                    ┌──────────────┐
        │ TTY Output   │                    │ Command      │
        │ Parsing      │                    │ Trace Shim   │
        │ (snapshot    │                    │ (exec/spawn  │
        │  markers)    │                    │  interception│
        └──────────────┘                    └──────────────┘
```

Native TUI agents run in their natural terminal mode (not ACP). Multiple monitoring channels:

1. **TTY Output Parsing**: Associate terminal lines with events (tool executions, file edits,
   agent messages) for correct snapshot marker positioning (see ah-agent-record.md)
2. **Command Trace Shim**: `ah-command-trace-shim` injected via `LD_PRELOAD` intercepts
   `exec`/`posix_spawn` and streams process lifecycle + stdout/stderr
3. **`LlmMockServer` Notifications**: Mock server notifies monitor about tool calls, completions, etc.
   (enables correlation even when parsing TTY output alone is ambiguous)
4. **Session Files**: Agent-specific JSONL files (backup/verification channel)

Key architecture points:

- `ah agent record` wraps the agent, captures PTY output with byte-perfect fidelity
- TTY output must be parsed to show snapshot markers at correct positions
- Command trace shim enables subprocess monitoring without modifying agents
- All channels feed into event correlation for unified SSE event stream

**Implementation:**

- PTY capture: `PassthroughRecorder` in `crates/ah-recorder/src/passthrough_recorder.rs`
- Command trace shim: `crates/ah-command-trace-shim/src/lib.rs` (hooks `execve`/`posix_spawn`)
- Proto messages: `CommandStart`, `CommandChunk`, `CommandEnd` in `crates/ah-command-trace-proto/`
- Proxy notifications: `crates/llm-api-proxy/src/notification_socket.rs`
- Session watchers: `crates/ah-agents/src/session_watchers/` (per-agent JSONL parsers)

- Test creates task via REST API (POST /api/v1/tasks)
- Events delivered via SSE (Server-Sent Events)
- Tests the full production code path including sandbox and working copy modes
- **Supports all agent types**

**3. NativeTui Mode**

```
┌──────────────┐   PTY input   ┌──────────────┐   HTTP   ┌──────────────┐
│ Test Runner  │──────────────▶│ Agent        │◀────────▶│ LlmMock      │
│              │               │ (native TUI) │          │ Server       │
│ NativeTui    │               │              │          │ (mock LLM)   │
│ Harness      │               │              │          │              │
└──────────────┘               └──────┬───────┘          └──────────────┘
       ▲                              │
       │                              ▼
       │                       ┌──────────────┐
       └───────────────────────│ Session File │
         file watch (events)   │ (~/.agent/)  │
                               └──────────────┘
```

- Test spawns agent in its native terminal mode (as end users would)
- Agent connects to `LlmMockServer` for mock responses
- Events captured by watching agent's session files
- Tests agent behavior WITHOUT ACP protocol
- **Only supports real agents** - MockAgent has no native TUI mode

#### Agent × Execution Mode Compatibility

| Agent      | DirectAcp | RestApi | NativeTui | Notes                                    |
| ---------- | --------- | ------- | --------- | ---------------------------------------- |
| MockAgent  | ✓         | ✓       | ✗         | No native TUI - reads scenarios via ACP  |
| OpenCode   | ✗         | ✓       | ✓         | Needs `LlmMockServer` for mock responses |
| Codex      | ✗         | ✓       | ✓         | Needs `LlmMockServer` for mock responses |
| ClaudeCode | ✗         | ✓       | ✓         | Needs `LlmMockServer` for mock responses |
| Goose      | ✗         | ✓       | ✓         | Needs `LlmMockServer` for mock responses |

**Why DirectAcp doesn't support real agents:**

DirectAcp mode spawns the agent directly without setting up the mock server.
Real agents would make actual LLM API calls, which is non-deterministic and
expensive. The test infrastructure could be extended to spawn the proxy for
DirectAcp mode, but currently the simpler RestApi mode provides equivalent
coverage with better integration testing.

**Why NativeTui doesn't support MockAgent:**

MockAgent is designed for ACP protocol testing - it reads scenario files and
produces ACP messages. It doesn't have a native terminal interface. NativeTui
mode is specifically for testing real agents in their native mode (as users
experience them).

### Test Matrix Coverage

The sandboxed matrix tests verify specific properties. Different tests focus on
different dimensions based on what they're testing:

#### Current Test Scope Decisions

| Test Category       | Agents Used                  | Execution Modes     | Reasoning                                                       |
| ------------------- | ---------------------------- | ------------------- | --------------------------------------------------------------- |
| FS Isolation        | MockAgent + one native agent | RestApi             | One run per execution authority (see below)                     |
| Sandbox Properties  | MockAgent + one native agent | RestApi             | One run per execution authority (see below)                     |
| Working Copy Modes  | MockAgent                    | RestApi             | Mode provisioning is agent-independent                          |
| TTY + Command Trace | Real agents                  | RestApi             | Tests production capture path (TTY output + command trace shim) |
| Agent Behavior      | Real agents                  | RestApi + NativeTui | Agent-specific behavior requires real agents                    |

**Isolation is tested once per execution authority, not once per agent:**

A tool call is executed by one of two authorities, and each enforces isolation
on its own path:

- **Host-delegated ACP.** In ACP mode the REST server's ACP client executes file
  and terminal operations on the agent's behalf and checks each path against the
  workspace itself (`crates/ah-rest-server/src/acp_client.rs`). MockAgent drives
  this authority.
- **Native process tree.** A native agent executes tools in its own process and
  its children, contained only by `ah-sandbox` and the working-copy layer. One
  real agent in native mode drives this authority; which agent it is does not
  matter, because `ah-sandbox` applies the same restrictions to every agent
  binary.

Each authority runs the same isolation cases, each checking both the denial and
that nothing changed outside the sandbox: a read and a write of a sibling
task's workspace, a symlink inside the workspace that points outside it, access
to secrets the launcher could pass down (environment variables and inherited
file descriptors), and prohibited network egress. Adding agents beyond one per
authority adds no isolation coverage.

**Why MockAgent is sufficient for working-copy tests:**

1. **FS isolation** happens at the filesystem level (git worktrees, overlay mounts,
   ZFS/Btrfs snapshots). The isolation layer doesn't know what process is writing
   files - it isolates writes regardless of source.

2. **Working copy provisioning** happens before the agent starts. The REST server
   creates the worktree/overlay/snapshot, then spawns the agent inside it.

**Why Real Agents are needed for TTY + Command Trace tests:**

The RestApi + Real Agents code path exercises critical production infrastructure:

1. **TTY capture**: REST Server spawns agent in a PTY, captures raw terminal output,
   and translates it to SSE events. This is different from MockAgent's ACP path.

2. **Command trace shim**: The `ah-command-trace-shim` is injected via `LD_PRELOAD`
   into the agent process. It intercepts `exec`/`posix_spawn` calls and streams
   `CommandStart`/`CommandChunk` events back to the recorder. This only happens
   with real agents that spawn subprocesses.

3. **SSE event translation**: Both TTY output and command traces must be correctly
   translated to the SSE event format and delivered to clients.

MockAgent doesn't exercise this path because it uses ACP protocol directly.

#### What IS Tested by Real Agents

Real agent tests (in `matrix_native_tui.rs` and `live_*.rs`) verify:

- TTY output capture and SSE event translation
- Command execution tracing via `ah-command-trace-shim`
- Agent-specific LLM API translation (OpenAI vs Anthropic styles)
- Session file format and event capture (NativeTui mode)
- Native TUI interaction patterns
- Agent-specific quirks and behaviors

#### Combinations NOT Tested (and Why)

| Combination                           | Reason Not Tested                                            |
| ------------------------------------- | ------------------------------------------------------------ |
| DirectAcp + Real Agents               | Would need proxy setup; RestApi provides equivalent coverage |
| NativeTui + MockAgent                 | MockAgent has no native TUI; it's an ACP-only test agent     |
| All agents × All modes × All profiles | Isolation is covered once per execution authority            |

#### Required Test Coverage

The following combinations MUST be tested to ensure production code paths work:

| Code Path                     | Test Configuration     | What It Verifies                            |
| ----------------------------- | ---------------------- | ------------------------------------------- |
| ACP Protocol (playback agent) | RestApi + MockAgent    | ACP client, file ops, terminal ops          |
| TTY Capture                   | RestApi + Real Agent   | PTY spawn, output capture, SSE events       |
| Command Trace Shim            | RestApi + Real Agent   | Shim injection, process tracing, SSE        |
| Session File Capture          | NativeTui + Real Agent | Session watchers, file format parsing       |
| Sandbox + FS Isolation        | RestApi + MockAgent    | ACP client path checks, worktrees, overlays |
| Sandbox + FS Isolation        | RestApi + native agent | ah-sandbox containment of the process tree  |

#### Future Expansion

If agent-specific sandbox or FS behavior is discovered, the test matrix can be
expanded to include real agents for those specific scenarios. The infrastructure
supports it - it's just a configuration change in the test files.

## Debug Logging Infrastructure

Matrix tests generate detailed debug logs to aid in troubleshooting test failures while
keeping console output minimal to preserve AI context windows.

### Logging Policy

Following the project's test writing guidelines:

1. **Minimal console output on success**: Tests print only essential information
2. **Log files for full detail**: Debug-level logs written to files per component
3. **Log paths on failure**: Test failures print the log directory path so developers
   (or AI agents) can open files directly without console flooding

### Log Directory Structure

When `SandboxedMatrixConfig.log_dir` is set, each matrix cell creates a subdirectory
named after its configuration:

```
{log_dir}/
├── MockAgent_in_place_Disabled_RestApi/
│   ├── mock-agent.log                  # Playback agent debug logs
│   └── llm-api-proxy-requests.jsonl    # LlmMockServer request/response logs
├── MockAgent_git_worktree_Disabled_RestApi/
│   ├── mock-agent.log
│   └── llm-api-proxy-requests.jsonl
└── ...
```

### Log Files by Component

| Component       | File                           | Contents                              |
| --------------- | ------------------------------ | ------------------------------------- |
| Playback agent  | `mock-agent.log`               | Debug-level agent logs (--log-level)  |
| `LlmMockServer` | `llm-api-proxy-requests.jsonl` | Request/response logs (--request-log) |
| REST Server     | `rest-server.log`              | Server logs (captured stderr)         |

### Configuration

Enable logging via the builder:

```rust
let config = SandboxedMatrixConfig {
    agents: vec![AgentType::MockAgent],
    working_copy_modes: vec!["in_place".to_string()],
    sandbox_profiles: vec![SandboxProfile::Disabled],
    ..Default::default()
}
.with_log_dir("/tmp/test-logs");
```

**Implementation:** `SandboxedMatrixConfig.log_dir` field and `with_log_dir()` builder
in `src/sandboxed_matrix_runner.rs`. Playback agent logging via `--log-level debug --log-file`
in `RestTaskHarness.build_launch_command()`. `LlmMockServer` logging via
`TestOrchestrator.spawn_proxy_for_agent_with_options()` with `--request-log` parameter.

### Failure Reporting

When a test cell fails, `SandboxedMatrixResults.detailed_report()` includes the log path:

```
Matrix Results: 4 cells
  [MockAgent × in_place × Disabled × RestApi]: FAIL: Assertion failed
    --> Logs available at: /tmp/test-logs/MockAgent_in_place_Disabled_RestApi/
  [MockAgent × git_worktree × Disabled × RestApi]: PASS
  ...
```

This enables quick access to debug information without scrolling through console output.

## Agent Types and Capabilities

### Supported Agents

| Agent       | Binary            | API Style | Auth? | Thinking?          |
| ----------- | ----------------- | --------- | ----- | ------------------ |
| OpenCode    | `opencode-local`  | OpenAI    | No    | No                 |
| Codex       | `codex-acp`       | OpenAI    | Yes   | No                 |
| Claude Code | `claude-code-acp` | Anthropic | No    | Yes                |
| Goose       | `goose-local`     | OpenAI    | No    | No                 |
| MockAgent   | `mock-agent`      | OpenAI    | No    | Yes (configurable) |

### AgentType Enum (`agent_types.rs`)

```rust
pub enum AgentType {
    OpenCode,
    Codex,
    ClaudeCode,
    Goose,
    MockAgent,
}

impl AgentType {
    /// Binary name to execute
    pub fn binary_name(&self) -> &'static str;

    /// Arguments for ACP mode
    pub fn acp_args(&self) -> Vec<&'static str>;

    /// Whether this agent needs LlmMockServer
    pub fn requires_proxy(&self) -> bool;

    /// Whether this agent reads scenario files directly
    pub fn requires_scenario_arg(&self) -> bool;

    /// Preferred API style (OpenAI or Anthropic)
    pub fn preferred_api_style(&self) -> ApiStyle;

    /// Agent capabilities
    pub fn capabilities(&self) -> AgentCapabilities;
}
```

### AgentCapabilities

```rust
pub struct AgentCapabilities {
    /// Supports thinking blocks (Anthropic extended thinking)
    pub supports_thinking: bool,

    /// Requires authentication before use
    pub requires_auth: bool,

    /// Preferred API format
    pub preferred_api_style: ApiStyle,

    /// Supports multimodal content (images, audio)
    pub supports_multimodal: bool,
}
```

### AgentBehavior Trait

Documents agent-specific quirks and deviations from ACP spec:

```rust
pub trait AgentBehavior: Send + Sync {
    /// What stop reason does this agent return on cancellation?
    /// Spec: StopReason::Cancelled
    /// OpenCode quirk: Returns StopReason::EndTurn
    fn expected_cancellation_stop_reason(&self) -> StopReason;

    /// Does this agent emit CurrentModeUpdate notifications?
    /// Spec: Yes
    /// OpenCode quirk: No
    fn emits_mode_updates(&self) -> bool;

    /// Does this agent request permissions proactively?
    /// Spec: Yes (before any action that needs permission)
    /// OpenCode quirk: Only on-demand when about to execute
    fn emits_permission_requests_proactively(&self) -> bool;

    /// Known quirks for documentation
    fn known_quirks(&self) -> Vec<&'static str>;
}
```

**Current Known Quirks**:

| Agent    | Quirk                     | Expected    | Actual        |
| -------- | ------------------------- | ----------- | ------------- |
| OpenCode | Cancellation stop reason  | `Cancelled` | `EndTurn`     |
| OpenCode | Mode update notifications | Emits       | Does NOT emit |
| OpenCode | Permission request timing | Proactive   | On-demand     |

## Event Flow and Conversion

**Implementation:** `SessionEvent` enum in `crates/ah-core/src/task_manager.rs` is the core
event type. `TestEvent` in `tests/e2e-tests/acp-client-runs-scenario/src/test_harness.rs`
provides protocol-agnostic representation for test assertions.

### ACP → TestEvent

```
SessionNotification::AgentMessageChunk { content }
    → TestEvent::Text { content, ts }

SessionNotification::AgentThoughtChunk { content }
    → TestEvent::Thinking { content, ts }

SessionNotification::ToolCall { tool_call_id, title, kind, ... }
    → TestEvent::ToolUse { name: title, execution_id: tool_call_id, ... }

SessionNotification::ToolCallUpdate { status: Completed, raw_output, ... }
    → TestEvent::ToolResult { output: raw_output, ... }

PromptResponse { stop_reason }
    → TestEvent::Status { state: from_stop_reason(stop_reason), ts }
```

### TaskEvent → TestEvent

```
TaskEvent::Status { status }
    → TestEvent::Status { state: from_task_status(status), ts }

TaskEvent::Log { level, message }
    → TestEvent::Log { level, message, ts }

TaskEvent::ToolUse { name, input, execution_id }
    → TestEvent::ToolUse { name, args: input, execution_id, ts }

TaskEvent::ToolResult { name, output, execution_id }
    → TestEvent::ToolResult { name, output, execution_id, ts }

TaskEvent::Thought { content }
    → TestEvent::Thinking { content, ts }

TaskEvent::FileEdit { path, description }
    → TestEvent::FileEdit { path, description, ts }
```

## Key Components

### TestOrchestrator (`orchestrator.rs`)

Manages full test lifecycle for AcpClientHarness:

```rust
impl TestOrchestrator {
    /// Spawn LlmMockServer with scenario file
    pub async fn spawn_proxy_for_agent(&mut self, ...) -> Result<ProxyHandle>;

    /// Spawn agent pointing to proxy
    pub async fn spawn_agent_by_type(&mut self, ...) -> Result<AgentHandle>;

    /// Perform health check on proxy
    pub async fn health_check(&self) -> Result<()>;

    /// Clean up all processes
    pub async fn cleanup(&mut self) -> Result<()>;
}
```

### AgentLauncher (`agent_launcher.rs`)

Detects and spawns agents:

```rust
impl AgentLauncher {
    /// Check if agent binary is available
    pub fn is_agent_available(agent: AgentType) -> bool;

    /// Detect all available agents
    pub fn detect_available_agents() -> Vec<AgentType>;

    /// Spawn agent with configuration
    pub async fn spawn_agent(
        agent: AgentType,
        config: &AgentConfig,
    ) -> Result<AgentHandle>;
}
```

### ConfigGen (`config_gen.rs`)

Generates agent configuration files:

```rust
impl ConfigGen {
    /// Generate OpenCode configuration pointing to test proxy
    pub fn generate_opencode_config(
        proxy_url: &str,
        api_key: &str,
        api_style: ApiStyle,
    ) -> String;
}
```

### Child-owned dynamic ports (`proxy_handle.rs`)

The proxy binds port `0` itself and announces the selected port only after it
owns the listener. Callers consume that port from the returned handle:

```rust
let proxy = orchestrator.spawn_proxy(&scenario_path, 0).await?;
let proxy_port = proxy.port();
```

Never bind a temporary listener, read its port, drop it, and then pass that
number to a child process. The gap between drop and child bind is a TOCTOU race.

### TestAcpClient (`client.rs`)

Implements ACP `Client` trait for testing:

```rust
impl Client for TestAcpClient {
    // File system operations
    async fn read_text_file(&self, params: ReadTextFileParams) -> Result<String>;
    async fn write_text_file(&self, params: WriteTextFileParams) -> Result<()>;

    // Terminal operations
    async fn terminal_create(&self, params: TerminalCreateParams) -> Result<TerminalId>;
    async fn terminal_output(&self, params: TerminalOutputParams) -> Result<TerminalOutput>;
    async fn terminal_wait_for_exit(&self, params: ...) -> Result<TerminalExitStatus>;

    // Permission handling
    async fn request_permission(&self, params: ...) -> Result<PermissionResponse>;

    // Session notifications
    async fn on_session_notification(&mut self, notification: SessionNotification);
}
```

## Test Entry Points

This section explains the main test entry points and how to run them.

### Running Tests

```bash
# Run all E2E tests in this crate
just test-rust-single acp_client_runs_scenario

# Run a specific test by name (partial match)
just test-rust-single test_simple_text_across_working_copy_modes

# Run tests matching a pattern
just test-rust-single sandboxed_matrix
```

### Primary Test Categories

| Category               | Entry Point                              | Description                                                                                                          |
| ---------------------- | ---------------------------------------- | -------------------------------------------------------------------------------------------------------------------- |
| **Sandboxed Matrix**   | `sandboxed_matrix_simple.rs`             | Tests scenarios across working copy modes (in_place, git_worktree, overlay, snapshot) with FS isolation verification |
| **FS Isolation**       | `sandboxed_matrix_fs_isolation.rs`       | Verifies filesystem isolation properties across modes                                                                |
| **Sandbox Properties** | `sandboxed_matrix_sandbox_properties.rs` | Tests sandbox security properties (network isolation, secrets protection)                                            |
| **REST Integration**   | `rest_task_harness_tests.rs`             | Tests REST API + SSE event pipeline with real tool execution                                                         |
| **Local Task**         | `local_task_harness_tests.rs`            | Tests task manager socket event forwarding                                                                           |
| **ACP Direct**         | `acp_harness_tests.rs`                   | Tests direct ACP JSON-RPC communication                                                                              |
| **Native TUI**         | `native_tui_parity.rs`                   | Tests native TUI mode with PTY + session file watching                                                               |
| **Matrix Parity**      | `matrix_harness_parity.rs`               | Verifies event parity across harness types                                                                           |
| **Live E2E**           | `live_*.rs`                              | Full integration tests with real agents                                                                              |

### Key Entry Points by Use Case

**Testing workspace provisioning and isolation:**

```bash
just test-rust-single sandboxed_matrix_simple
```

**Testing sandbox security enforcement:**

```bash
just test-rust-single sandboxed_matrix_sandbox_properties
```

**Testing REST API full stack:**

```bash
just test-rust-single rest_task_harness_tests
```

**Testing native TUI mode (Claude Code, OpenCode):**

```bash
just test-rust-single native_tui_parity
```

## Source File Organization

```
src/
├── lib.rs                      # Crate root, TestContext, TestConfig
├── test_harness.rs            # TestHarness trait, TestEvent, HarnessConfig
│
├── # Harness Implementations
├── acp_harness.rs             # AcpClientHarness (direct ACP)
├── local_task_harness.rs      # LocalTaskHarness (task manager socket)
├── rest_task_harness.rs       # RestTaskHarness (REST API + SSE)
├── native_tui_harness.rs      # NativeTuiHarness (PTY + session file watching)
│
├── # Matrix Testing
├── matrix_runner.rs           # Agent matrix runner
├── harness_matrix.rs          # Harness parity testing
├── sandboxed_matrix_runner.rs # Multi-dimensional matrix (agents x modes x sandbox)
│
├── # Filesystem Verification
├── fs_verification.rs         # FS isolation verification (seed, verify_write_isolation)
├── test_filesystem_detection.rs # Detect available FS capabilities (ZFS, Btrfs, etc.)
│
├── # Agent Support
├── agent_types.rs             # AgentType enum, capabilities, behaviors
├── agent_launcher.rs          # Agent detection and spawning
├── agent_handle.rs            # Agent process handle
│
├── # Infrastructure
├── orchestrator.rs            # Test lifecycle orchestration
├── proxy_handle.rs            # LlmMockServer process handle
├── config_gen.rs              # Configuration generation
├── mock_multiplexer.rs        # Mock terminal multiplexer
├── full_stack_orchestrator.rs # Full stack orchestration
│
├── # ACP Client Implementation
├── client.rs                  # TestAcpClient
├── terminal.rs                # Terminal operation handling
├── filesystem.rs              # Filesystem operation handling
│
├── # Scenario Matching
├── matcher.rs                 # ScenarioAcpMatcher
├── test_event_matcher.rs      # TestEvent validation
│
├── # Assertions
├── assertions.rs              # Common test assertions
├── assertions_matrix.rs       # Matrix-specific assertions
│
└── # Support
    ├── test_template.rs       # Generic test template
    ├── access_point_handle.rs # Access point process management
    └── acp_client_handle.rs   # ACP client process management

tests/
├── # Sandboxed Matrix Tests (PRIMARY ENTRY POINTS for FS/sandbox testing)
├── sandboxed_matrix_simple.rs           # Working copy modes verification
├── sandboxed_matrix_fs_isolation.rs     # FS isolation property tests
├── sandboxed_matrix_sandbox_properties.rs # Sandbox security tests
│
├── # Matrix Tests (agent compatibility)
├── matrix_simple.rs           # Basic prompt/response
├── matrix_tools.rs            # Tool invocation
├── matrix_multi_turn.rs       # Multi-turn conversations
├── matrix_thinking.rs         # Thinking blocks
├── matrix_advanced.rs         # Cancellation, modes, permissions
├── matrix_harness_parity.rs   # Event parity across harnesses
├── matrix_native_tui.rs       # Native TUI mode testing
│
├── # Harness Tests
├── acp_harness_tests.rs       # ACP client harness validation
├── local_task_harness_tests.rs
├── rest_task_harness_tests.rs
├── native_tui_harness_tests.rs
├── native_tui_parity.rs       # Native TUI event parity
│
├── # REST API Tests
├── rest_api_sandbox_matrix.rs  # REST API sandbox matrix
├── rest_sandbox_properties.rs  # REST sandbox property verification
├── rest_workspace_modes.rs     # REST workspace mode tests
├── rest_task_tool_execution.rs # Tool execution via REST
│
├── # Live E2E Tests (require real agents)
├── live_simple.rs             # Basic integration
├── live_tools.rs              # Tool execution
├── live_multi_turn.rs         # Conversation continuity
├── live_advanced.rs           # Cancellation, modes
├── live_api_styles.rs         # OpenAI vs Anthropic API
│
└── # Feature Tests
    ├── simple_text.rs
    ├── thinking.rs
    ├── tool_call.rs
    ├── terminal.rs
    ├── filesystem.rs
    ├── permissions.rs
    └── modes.rs
```

## License

Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
