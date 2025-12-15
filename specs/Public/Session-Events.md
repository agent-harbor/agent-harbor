# Session Events Architecture

## Overview

This document describes the shared event bus architecture for agent session management
in Agent Harbor. The core insight is that **all agents produce the same kinds of
activity events** regardless of whether they:

1. **Natively support ACP** (opencode, goose) - events extracted from ACP protocol
2. **Output structured data** (codex with --json) - events parsed from JSON output
3. **Output unstructured text** (claude, other CLIs) - events detected by output parsing

The unified event bus allows all consumers (TUI, access point, REST API, recorders)
to work identically regardless of agent type.

## Architecture

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                        Event Producers (per agent type)                      │
│  ┌─────────────────┐  ┌─────────────────┐  ┌─────────────────────────────┐  │
│  │  ACP Protocol   │  │  JSON Output    │  │  Text Output Parser         │  │
│  │  Extractor      │  │  Parser         │  │  (pattern matching)         │  │
│  │  (opencode,     │  │  (codex --json) │  │  (claude, generic agents)   │  │
│  │   goose)        │  │                 │  │                             │  │
│  └────────┬────────┘  └────────┬────────┘  └─────────────┬───────────────┘  │
│           │                    │                         │                   │
│           └────────────────────┼─────────────────────────┘                   │
│                                │                                             │
│                                ▼                                             │
│  ┌──────────────────────────────────────────────────────────────────────┐   │
│  │                         TaskEvent (enum)                              │   │
│  │                      [Defined in ah-core]                             │   │
│  │                                                                       │   │
│  │  Status, Log, Thought, ToolUse, ToolResult, FileEdit, UserInput,     │   │
│  │  SandboxCommandStarted, SandboxCommandCompleted, RawAcpMessage...    │   │
│  └──────────────────────────────────────────────────────────────────────┘   │
└─────────────────────────────────────────────────────────────────────────────┘
                                    │
                                    │  impl AgentActivitySink
                                    ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│                           Event Consumers                                    │
│  ┌──────────────────────┐  ┌───────────────────┐  ┌──────────────────────┐  │
│  │  Access Point        │  │  ACP Client TUI   │  │  REST API / WebUI    │  │
│  │  (broadcast to       │  │  (convert to      │  │  (SSE stream to      │  │
│  │   followers with     │  │   AgentActivity-  │  │   browser)           │  │
│  │   raw ACP pass-thru) │  │   Row for render) │  │                      │  │
│  └──────────────────────┘  └───────────────────┘  └──────────────────────┘  │
└─────────────────────────────────────────────────────────────────────────────┘
```

## Crate Organization

| Component                   | Location                           | Notes                                  |
| --------------------------- | ---------------------------------- | -------------------------------------- |
| `AgentActivitySource` trait | `ah-domain-types`                  | Producer interface                     |
| `AgentActivitySink` trait   | `ah-domain-types`                  | Consumer interface                     |
| `TaskEvent` enum            | `ah-core`                          | Existing event type (extend if needed) |
| ACP client implementation   | `ah-agents/src/acp.rs`             | Shared by access point and TUI         |
| Access point server         | `ah-cli/src/agent/access_point.rs` | Uses `ah-agents`                       |
| ACP TUI client              | `ah-tui/src/acp_client.rs`         | Add dependency on `ah-agents`          |

### Dependency Graph

```
ah-cli → ah-agents → ah-core → ah-domain-types
ah-tui → ah-agents → ah-core → ah-domain-types  (add ah-agents dependency)
```

No circular dependencies: `ah-agents` does not depend on `ah-cli` or `ah-tui`.

## Core Traits (in ah-domain-types)

### AgentActivitySource

The trait that event producers implement. This allows different agent types
to be abstracted behind a common interface.

The source supports two consumption modes:

1. **Pull mode**: Call `wait_for_events()` to await until events are available,
   then call `poll_event()` repeatedly to consume buffered events.

2. **Push mode**: Attach one or more `AgentActivitySink`s via `attach_sink()`.
   Events are forwarded to sinks immediately and are not buffered.

```rust
/// Trait for producing agent activity events.
///
/// Implementors wrap different agent types (ACP, JSON-output, text-output)
/// and expose a unified interface for event consumption.
pub trait AgentActivitySource {
    /// Get the session ID for this source.
    fn session_id(&self) -> &str;

    /// Get current session state.
    fn state(&self) -> SessionState;

    /// Wait until one or more events are available for consumption.
    /// Returns immediately if events are already buffered.
    /// Returns `false` if the source has ended.
    async fn wait_for_events(&self) -> bool;

    /// Poll for the next buffered event (non-blocking).
    /// Returns `None` when no buffered events remain.
    /// Use `wait_for_events()` first to ensure events are available.
    fn poll_event(&mut self) -> Option<TaskEvent>;

    /// Attach a sink to receive events immediately (push mode).
    /// When sinks are attached, events are forwarded to them and not buffered.
    /// Multiple sinks can be attached; events are sent to all of them.
    fn attach_sink(&mut self, sink: Box<dyn AgentActivitySink>);

    /// Detach all sinks, returning to pull mode with buffering.
    fn detach_sinks(&mut self);

    /// Check if the source has ended (agent process exited).
    fn is_ended(&self) -> bool;
}

/// Session lifecycle states.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SessionState {
    /// Not yet started.
    Created,
    /// Initializing (ACP handshake, etc.).
    Initializing,
    /// Agent is active and processing.
    Active,
    /// Waiting for user input (permission request, etc.).
    WaitingForInput,
    /// Session completed successfully.
    Completed,
    /// Session failed.
    Failed,
}
```

### AgentActivitySink

The trait that event consumers implement. This is the abstraction point
where different modes diverge.

```rust
/// Trait for consuming agent activity events.
///
/// Implementors receive events from agent sessions and process them according
/// to their specific needs (TUI display, network broadcast, persistence, etc.).
///
/// Sinks can be attached to an `AgentActivitySource` for immediate event
/// forwarding (push mode), or events can be polled manually (pull mode).
pub trait AgentActivitySink {
    /// Process an agent activity event.
    ///
    /// The session_id identifies which agent session produced the event.
    /// Returns `true` to continue receiving events, `false` to detach this sink.
    fn on_event(&mut self, session_id: &str, event: &TaskEvent) -> bool;

    /// Called when a session ends (agent process exited).
    fn on_session_ended(&mut self, session_id: &str, exit_code: Option<i32>);
}
```

## TaskEvent Extensions

The existing `TaskEvent` in `ah-core` may need additional variants. Note that
**terminal/create handling is internal** to the ACP client - it intercepts these
requests, executes commands in the sandbox, and emits abstract events about
command execution.

### Event Flow for Terminal Commands

1. Agent sends `terminal/create` via ACP protocol
2. ACP client intercepts and executes command in sandbox via `PassthroughRecorder`
3. ACP client emits `SandboxCommandStarted` event (abstract, no ACP details)
4. Consumers handle differently:
   - **Access Point**: Translates to `show-sandbox-execution` terminal/create for downstream ACP clients
   - **TUI/REST**: Displays command execution status, streams output via refined Log events
5. As output arrives, ACP client emits `Log` events with output content
6. When command exits, ACP client emits `SandboxCommandCompleted` with exit status

```rust
// Potential additions to TaskEvent in ah-core/src/task_manager.rs

pub enum TaskEvent {
    // ... existing variants (Status, Log, Thought, ToolUse, ToolResult, FileEdit, UserInput) ...

    /// A command or pipeline was started in the sandbox.
    /// This is an abstract event - the underlying ACP terminal/create is handled
    /// internally by the ACP client.
    SandboxCommandStarted {
        /// Unique execution ID for correlating output and completion.
        execution_id: String,
        /// The command being executed (for display).
        command: String,
        /// Working directory.
        cwd: Option<PathBuf>,
        /// Session socket path for followers to connect (access point mode).
        /// Only populated when the consumer needs to provide follower access.
        session_socket_path: Option<PathBuf>,
        ts: DateTime<Utc>,
    },

    /// A sandbox command completed.
    SandboxCommandCompleted {
        /// Execution ID matching the SandboxCommandStarted event.
        execution_id: String,
        /// Exit code (None if killed by signal).
        exit_code: Option<u32>,
        /// Signal number if killed.
        signal: Option<i32>,
        /// Final output statistics.
        stats: OutputStats,
        /// Per-pipeline-segment status (for commands like `cmd1 | cmd2`).
        pipeline_status: Option<Vec<PipelineSegmentStatus>>,
        ts: DateTime<Utc>,
    },

    /// Raw ACP message (for passthrough in access point mode).
    /// Preserves original JSON for zero-loss forwarding.
    /// Note: terminal/create messages are NOT passed through - they are
    /// intercepted and handled locally.
    RawAcpMessage {
        /// Original JSON-RPC message as received from agent.
        raw_json: String,
        /// Parsed method name (for routing decisions).
        method: Option<String>,
        /// Extracted session ID (if present).
        session_id: Option<String>,
        ts: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputStats {
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
    pub total_lines: usize,
    /// Estimated token count (for context budget display).
    pub estimated_tokens: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineSegmentStatus {
    pub command: String,
    pub exit_code: Option<u32>,
    pub output_bytes: usize,
}
```

### Output Streaming

Command output is delivered via the existing `Log` event with refinements:

```rust
TaskEvent::Log {
    level: LogLevel::Info,  // or Debug for verbose output
    message: "<output line>",
    tool_execution_id: Some("<execution_id>"),  // Links to SandboxCommandStarted
    ts: DateTime<Utc>,
}
```

This reuses the existing `Log` infrastructure while providing correlation
via `tool_execution_id`.

## Shared Components (in ah-agents)

### AcpAgentSession

Manages an ACP-speaking agent subprocess. Implements `AgentActivitySource`.

```rust
/// Configuration for an ACP agent session.
pub struct AcpSessionConfig {
    /// Command to spawn the ACP agent.
    pub agent_command: AcpLaunchCommand,
    /// Working directory for agent and terminal commands.
    pub workspace_dir: Option<PathBuf>,
    /// Directory for session socket files.
    pub session_socket_dir: PathBuf,
    /// Sandbox configuration for terminal commands.
    pub sandbox_config: Option<SandboxConfig>,
    /// Initial prompt to send after session creation.
    pub initial_prompt: Option<String>,
}

/// An ACP agent session.
///
/// This type is `!Send` - designed for single-threaded async contexts.
pub struct AcpAgentSession {
    session_id: String,
    state: SessionState,
    // ... internal state
}

impl AcpAgentSession {
    pub fn new(config: AcpSessionConfig) -> Self;

    /// Start the agent subprocess and perform ACP initialization.
    pub async fn start(&mut self) -> Result<()>;

    /// Send a prompt to the agent.
    pub async fn send_prompt(&mut self, prompt: &str) -> Result<()>;

    /// Send a response to a permission request.
    pub async fn respond_to_permission(&mut self, request_id: &str, allowed: bool) -> Result<()>;

    /// Gracefully stop the session.
    pub async fn stop(&mut self) -> Result<()>;
}

impl AgentActivitySource for AcpAgentSession {
    fn session_id(&self) -> &str { &self.session_id }
    fn state(&self) -> SessionState { self.state }
    fn poll_event(&mut self) -> Option<TaskEvent> { /* ... */ }
    fn is_ended(&self) -> bool { /* ... */ }
}
```

### AcpAgentPool

Manages multiple sessions that can share agent processes (for access point mode).

```rust
/// Pool of ACP agent processes that can handle multiple sessions.
///
/// ACP agents like opencode/goose support multiple sessions per process.
/// This pool manages process lifecycle and session multiplexing.
pub struct AcpAgentPool {
    // ... internal state
}

impl AcpAgentPool {
    pub fn new() -> Self;

    /// Create a new session, potentially reusing an existing agent process.
    pub async fn create_session(&mut self, config: AcpSessionConfig) -> Result<AcpAgentSession>;

    /// Get a session by ID.
    pub fn get_session(&mut self, session_id: &str) -> Option<&mut AcpAgentSession>;

    /// Remove a session from the pool.
    pub async fn remove_session(&mut self, session_id: &str);

    /// Poll all sessions for events.
    /// Returns (session_id, event) pairs.
    pub fn poll_all(&mut self) -> Vec<(String, TaskEvent)>;
}
```

### SessionIdRewriter

Handles session ID and request ID rewriting for multi-tenant isolation.

```rust
/// Rewrites session IDs and request IDs for multi-tenant isolation.
///
/// In access point mode, multiple clients may connect with overlapping
/// IDs. This component maintains mappings to ensure isolation.
pub struct SessionIdRewriter {
    // Maps client session ID -> internal session ID
    session_mappings: HashMap<String, String>,
    // Maps internal request ID -> (original request ID, session ID)
    request_mappings: HashMap<String, (serde_json::Value, String)>,
}

impl SessionIdRewriter {
    pub fn new() -> Self;

    /// Generate internal session ID for a client session.
    pub fn map_session(&mut self, client_session_id: &str) -> String;

    /// Rewrite a client request, returning the internal request ID.
    pub fn rewrite_request(
        &mut self,
        session_id: &str,
        request: &mut serde_json::Value,
    ) -> String;

    /// Restore original IDs in a response.
    pub fn restore_response(&mut self, response: &mut serde_json::Value);

    /// Rewrite session ID in a message (params.sessionId or result.sessionId).
    pub fn rewrite_session_id(&self, message: &mut serde_json::Value, internal_id: &str);
}
```

### TerminalCommandExecutor

Handles terminal command execution with sandbox and output capture.

```rust
/// Executes terminal commands with sandbox enforcement and output capture.
///
/// This is the unified terminal execution layer used by all modes.
pub struct TerminalCommandExecutor {
    config: TerminalExecConfig,
    active_terminals: HashMap<String, TerminalHandle>,
}

pub struct TerminalExecConfig {
    /// Session socket directory.
    pub session_socket_dir: PathBuf,
    /// Sandbox configuration (None = no sandbox).
    pub sandbox_config: Option<SandboxConfig>,
    /// Default working directory.
    pub default_cwd: Option<PathBuf>,
    /// Output byte limit for truncation.
    pub output_byte_limit: Option<u64>,
    /// Grace period for session socket after command exits.
    pub session_socket_grace_period: Duration,
}

impl TerminalCommandExecutor {
    pub fn new(config: TerminalExecConfig) -> Self;

    /// Execute a terminal command.
    /// Returns terminal ID and session socket path for followers.
    pub async fn create_terminal(
        &mut self,
        command: &str,
        args: &[String],
        cwd: Option<&Path>,
        env: &[(String, String)],
    ) -> Result<(String, PathBuf)>;

    /// Get current terminal state.
    pub fn get_terminal(&self, terminal_id: &str) -> Option<&TerminalHandle>;

    /// Poll terminal for output updates.
    /// Returns TerminalOutput event if new output available.
    pub fn poll_output(&mut self, terminal_id: &str) -> Option<TaskEvent>;

    /// Wait for terminal to exit (async).
    pub async fn wait_for_exit(&mut self, terminal_id: &str) -> Option<TaskEvent>;

    /// Release terminal (kill if running).
    pub async fn release(&mut self, terminal_id: &str);
}
```

## Usage Patterns

### Access Point Mode (Passthrough with Enrichment)

```rust
let mut pool = AcpAgentPool::new();
let mut rewriter = SessionIdRewriter::new();

// Create session for incoming client
let session = pool.create_session(config).await?;
let internal_id = rewriter.map_session(&client_session_id);

// Main event loop using await + poll pattern
loop {
    // Wait for events to be available (async)
    if !pool.wait_for_events().await {
        break; // All sessions ended
    }

    // Consume buffered events (non-blocking)
    while let Some((sid, event)) = pool.poll_event() {
        match &event {
            TaskEvent::RawAcpMessage { raw_json, method, .. } => {
                // Passthrough: forward raw message (with ID rewriting)
                let mut msg: serde_json::Value = serde_json::from_str(raw_json)?;
                rewriter.restore_response(&mut msg);
                session_registry.broadcast(&sid, &serde_json::to_string(&msg)?);
            }
            TaskEvent::SandboxCommandStarted { execution_id, command, session_socket_path, .. } => {
                // Translate to show-sandbox-execution terminal/create for downstream clients
                let follower_cmd = build_follower_command(execution_id, command, session_socket_path);
                session_registry.broadcast(&sid, &follower_cmd);
            }
            TaskEvent::Log { tool_execution_id: Some(exec_id), message, .. } => {
                // Command output - forward as session/update
                session_registry.broadcast(&sid, &format_output_event(exec_id, message));
            }
            TaskEvent::SandboxCommandCompleted { execution_id, exit_code, .. } => {
                // Command finished - notify downstream
                session_registry.broadcast(&sid, &format_completion_event(execution_id, exit_code));
            }
            _ => {
                // Convert other events to broadcast format
                // ...
            }
        }
    }
}
```

### ACP Client Mode (TUI) - Pull Mode

```rust
let mut session = AcpAgentSession::new(config);
session.start().await?;

if let Some(prompt) = initial_prompt {
    session.send_prompt(&prompt).await?;
}

// Event loop using await + poll pattern
loop {
    // Wait for events to be available
    if !session.wait_for_events().await {
        break; // Session ended
    }

    // Consume buffered events
    while let Some(event) = session.poll_event() {
        let row = convert_to_activity_row(&event);
        activity_tx.send(row)?;
    }
}
```

### ACP Client Mode (TUI) - Push Mode with Sink

```rust
// Alternatively, attach a sink for immediate event forwarding
struct TuiActivitySink {
    activity_tx: mpsc::UnboundedSender<AgentActivityRow>,
}

impl AgentActivitySink for TuiActivitySink {
    fn on_event(&mut self, session_id: &str, event: &TaskEvent) -> bool {
        let row = convert_to_activity_row(event);
        self.activity_tx.send(row).is_ok()
    }

    fn on_session_ended(&mut self, _session_id: &str, _exit_code: Option<i32>) {
        // Notify TUI that session ended
    }
}

let mut session = AcpAgentSession::new(config);
session.attach_sink(Box::new(TuiActivitySink { activity_tx }));
session.start().await?;

// Events are automatically forwarded to the sink - no polling needed
session.run_until_ended().await?;
```

### Non-ACP Agent (Future: Output Parser)

```rust
// Same event model, different producer
struct ClaudeOutputParser {
    session_id: String,
    // ... regex patterns, state machine
}

impl AgentActivitySource for ClaudeOutputParser {
    fn session_id(&self) -> &str { &self.session_id }

    fn poll_event(&mut self) -> Option<TaskEvent> {
        // Parse stdout/stderr to detect:
        // - "Thinking..." → TaskEvent::Thought
        // - "Running: <cmd>" → TaskEvent::ToolUse
        // - File edit markers → TaskEvent::FileEdit
        // etc.
    }
}

// Consumer code is identical:
while let Some(event) = parser.poll_event() {
    let row = convert_to_activity_row(&event);
    activity_tx.send(row)?;
}
```

## Migration Path

### Phase 1: Define Traits in ah-domain-types

1. Add `session` module to `ah-domain-types`
2. Define `AgentActivitySource` and `AgentActivitySink` traits
3. Define `SessionState` enum

### Phase 2: Extend TaskEvent in ah-core

**Existing code:** `crates/ah-core/src/task_manager.rs` defines `TaskEvent` enum.

1. Add `SandboxCommandStarted` and `SandboxCommandCompleted` variants
2. Add `RawAcpMessage` variant for passthrough
3. Add `OutputStats` and `PipelineSegmentStatus` types
4. Extend `Log` variant with `tool_execution_id` for output correlation

### Phase 3: Implement Shared Components in ah-agents

**Existing code to refactor/migrate:**

_ACP Protocol Handling:_

- `crates/ah-acp-bridge/src/lib.rs` - ACP message parsing, event extraction, JSON-RPC handling
- `crates/ah-acp-bridge/src/acp_types.rs` - ACP protocol types

_Terminal Execution:_

- `crates/ah-recorder/src/passthrough_recorder.rs` - Terminal command execution with PTY and output capture

_ID Rewriting (4 types in `access_point.rs`):_

1. **Request ID rewriting** (lines 716-738, 968-986):
   - `register_request_id()` - maps original request ID to UUID for agent→client requests
   - `try_restore_request_id()` - restores original ID in responses
   - Purpose: prevent ID collisions when multiple sessions trigger similar requests
2. **Session ID rewriting** (lines 694-713):
   - `agent_session_id` field tracks agent's original sessionId
   - Rewrites `params.sessionId` and `result.sessionId` to our generated session ID
3. **Terminal/create rewriting** (lines 454-687):
   - Intercepts `terminal/create` requests from agent
   - Starts PassthroughRecorder to execute command
   - Rewrites terminal/create to use `show-sandbox-execution` follower command
   - Tracks active executions in `terminal_executions` HashMap (line 918-920)
4. **Request-to-session mapping** (lines 89-91, 163-173):
   - `request_to_session` HashMap maps request ID to session ID
   - Used for routing responses that lack sessionId

_Implementation tasks:_

1. Implement `AcpAgentSession` with `AgentActivitySource`
   - Migrate ACP protocol handling from `ah-acp-bridge`
   - Integrate terminal execution from `PassthroughRecorder`
2. Implement `AcpAgentPool` for session multiplexing
3. Extract `MessageRewriter` from existing inline code in `access_point.rs`
   - Consolidate all 4 types of rewriting into reusable component
4. Implement `TerminalCommandExecutor` with sandbox support
   - Refactor from `PassthroughRecorder` in `ah-recorder`
5. Unit tests with mock-agent scenarios

### Phase 4: Integrate Access Point

**Existing code to refactor:**

- `crates/ah-cli/src/agent/access_point.rs` - Current access point with inline ACP handling
- `crates/ah-cli/src/agent/acp_hybrid_server.rs` - Hybrid server mode coordination

**Existing tests to migrate/update:**

- `crates/ah-cli/tests/acp_session_joining.rs` - Session joining, backlog delivery, multi-follower support
- `crates/ah-cli/tests/acp_full_relay.rs` - Full relay flow including terminal/create rewriting
- `crates/ah-cli/tests/acp_round_trip_e2e.rs` - E2E validation with mock-agent
- `crates/ah-cli/tests/show_sandbox_execution.rs` - show-sandbox-execution follower command
- `crates/ah-cli/tests/passthrough_recorder_multi_follower.rs` - Multi-follower socket support
- `crates/ah-cli/tests/acp_daemon_auto.rs` - Daemon auto-start behavior
- `crates/ah-cli/tests/acp_models_merge.rs` - Model catalog merging

_Integration tasks:_

1. Refactor `access_point.rs` to use `AcpAgentPool` instead of inline session management
2. Use `MessageRewriter` for all ID rewriting (currently handled inline)
3. Use shared `TerminalCommandExecutor` (currently uses `PassthroughRecorder` directly)
4. Verify raw ACP passthrough preserves all data
5. Update tests to use shared components

### Phase 5: Wire Events to Local TaskManager and REST SSE

A key goal of this refactor is connecting the richer event model to the local task manager,
which feeds the REST server's SSE event stream. This enables consistent event delivery
regardless of consumption mode:

```
AcpAgentSession → TaskEvents → Local TaskManager → REST Server → SSE Events
                                      ↓
                              Dashboard TUI (local)

                              Dashboard TUI (remote) ← SSE Events ← REST Server
```

**Existing code to refactor:**

- `crates/ah-core/src/task_manager.rs` - TaskManager trait and TaskEvent enum
- `crates/ah-rest-server/src/` - REST server SSE event streaming
- `crates/ah-tui/src/acp_client.rs` - TUI-side ACP client with inline protocol handling
- `crates/ah-tui/src/view_model/task_execution.rs` - `AgentActivityRow` rendering

**Existing tests to update:**

- `crates/ah-tui/tests/event_processing_tests.rs` - TaskEvent processing and activity line generation
- `crates/ah-tui/tests/prd_input_tests.rs` - Input handling tests

_Integration tasks:_

1. Implement `AgentActivitySink` for local TaskManager to receive events from `AcpAgentSession`
2. Update REST server SSE endpoints to stream the new TaskEvent variants
3. Add `ah-agents` dependency to `ah-tui`
4. Refactor `acp_client.rs` to use `AcpAgentSession` instead of inline ACP handling
5. Dashboard TUI consumes TaskEvents from local TaskManager or remote REST SSE
6. Convert `TaskEvent` → `AgentActivityRow` for TUI rendering
7. TUI only consumes events - terminal execution happens in `AcpAgentSession`

### Phase 6: Add Non-ACP Agent Support (Future)

**Existing code for reference:**

- `crates/ah-tui/src/view_model/task_execution.rs` - Output parsing patterns

1. Implement output parsers for claude, codex, etc.
2. Each implements `AgentActivitySource`
3. TUI works identically for all agent types

## References

- [`Agent-Activity-TUI-PRD.md`](Agent-Activity-TUI-PRD.md) - Agent Activity TUI requirements
- [`Sandboxing/Agent-Harbor-Sandboxing-Strategies.md`](Sandboxing/Agent-Harbor-Sandboxing-Strategies.md) - Sandbox requirements
- `crates/ah-cli/src/agent/access_point.rs` - Current access point implementation
- `crates/ah-tui/src/acp_client.rs` - Current ACP client implementation
- `crates/ah-tui/src/view_model/task_execution.rs` - Current `AgentActivityRow`
- `crates/ah-core/src/task_manager.rs` - `TaskEvent` and `TaskManager` trait
- `crates/ah-recorder/src/passthrough_recorder.rs` - PassthroughRecorder for terminal execution
- `crates/ah-acp-bridge/src/lib.rs` - Existing event translation utilities
