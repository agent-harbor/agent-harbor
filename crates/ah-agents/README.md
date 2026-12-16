# ah-agents

Unified agent abstraction for Agent Harbor. This crate provides multiple integration paths for working with ACP-compliant agents.

## Table of Contents

- [Overview](#overview)
- [Architecture Guide](#architecture-guide)
- [Integration Decision Tree](#integration-decision-tree)
- [Component Reference](#component-reference)
- [Usage Examples](#usage-examples)
- [Migration Guide](#migration-guide)

## Overview

The `ah-agents` crate provides three distinct integration paths for ACP agents, each optimized for different use cases:

1. **Access Point** - Socket-based server for IDE extensions and remote clients
2. **ACP Pool/Session** - Programmatic library for internal components
3. **TUI Session** - Simple wrapper for TUI applications

All three paths share common infrastructure for session management, message routing, and terminal execution, minimizing duplication while maintaining architectural flexibility.

## Architecture Guide

### High-Level Architecture

```
┌─────────────────────────────────────────────────────────────────┐
│                      External Clients                           │
│  (IDE Extensions, Remote Clients, TUI, REST API)                │
└──┬──────────────────────────────────────────┬───────────────────┘
   │ Socket (JSON-RPC)                        │ Programmatic
   │                                          │
   ▼                                          ▼
┌──────────────────────────┐      ┌──────────────────────────┐
│   Access Point           │      │   ACP Agent Pool         │
│  (access_point.rs)       │      │  (acp_pool.rs)           │
│  Socket-based server     │      │  Programmatic library    │
│                          │      │                          │
│ Multi-client isolation   │      │ Type-safe TaskEvent      │
│ Message backlog          │      │ Push/pull modes          │
│ Late-joining clients     │      │ Process pooling          │
└─────────┬────────────────┘      └─────────┬────────────────┘
          │                                 │
          │         ┌───────────────────────┘
          │         │
          ▼         ▼
    ┌──────────────────────────────────────────────────┐
    │   Shared Infrastructure (ah-agents crate)        │
    │                                                  │
    │  UnifiedSessionEntry   MessageRoutingContext     │
    │  AgentInit            MessageRewriter            │
    │  TerminalExecutor     PendingRequestTracker      │
    │  terminal_interceptor ah-acp-bridge              │
    └──────────────────────────────────────────────────┘
                          │
                          ▼
                ┌──────────────────┐
                │ Agent Subprocess │
                │ (opencode, etc)  │
                └──────────────────┘
```

### Component Relationships

```
Access Point (ah-cli/src/agent/access_point.rs)
├── AgentProcessPool - Manages agent process reuse
│   └── AgentProcess - Single agent subprocess with stdin/stdout
│       └── SharedAgentProcess traits
├── SessionRegistry - Session ID → SessionEntry mapping
│   └── SessionEntry - Wraps UnifiedSessionEntry + agent process info
│       ├── UnifiedSessionEntry - Shared session state
│       ├── MessageRewriter - ID translation
│       ├── TerminalExecutor - Command execution
│       └── Backlog/Broadcast - Multi-client support
└── MessageRouter (via MessageRoutingContext trait)

ACP Pool/Session (ah-agents/src/)
├── AcpAgentPool - Multi-session management
│   ├── Process pooling by agent command
│   └── MessageRouter (via MessageRoutingContext trait)
└── AcpAgentSession - Single session lifecycle
    ├── UnifiedSessionEntry - Shared session state
    ├── Event buffering - Pull/push modes
    └── AgentActivitySource<TaskEvent> trait

TUI Session (ah-agents/src/tui_session.rs)
└── TuiAcpSession - Wraps AcpAgentSession
    ├── Simplified API for TUI use case
    ├── Event polling for TUI integration
    └── Single-session focus
```

## Integration Decision Tree

```
Which ACP Integration Should You Use?

Is it a socket-based external client?
├── Yes → Access Point (ah-cli/src/agent/access_point.rs)
│         ├── Use cases: IDE extensions, remote clients, REST API
│         ├── Features:
│         │   ├── Unix domain socket server
│         │   ├── Multi-client isolation
│         │   ├── Message backlog for late joiners
│         │   └── Proven in production
│         └── Example: VSCode extension connecting via socket
│
└── No → Is it a programmatic internal integration?
         ├── Yes → ACP Pool/Session (ah-agents/src/acp_pool.rs, acp_session.rs)
         │         ├── Use cases: Internal components, embedded agents, task managers
         │         ├── Features:
         │         │   ├── Type-safe TaskEvent handling
         │         │   ├── Push/pull event consumption modes
         │         │   ├── Process pooling for multi-session
         │         │   └── Async-first API
         │         └── Example: Task manager spawning agent sessions
         │
         └── No → Is it a TUI application?
                  └── Yes → TuiAcpSession (ah-agents/src/tui_session.rs)
                            ├── Use cases: Command-line TUI interfaces
                            ├── Features:
                            │   ├── Simplified lifecycle API
                            │   ├── Event polling for TUI event loops
                            │   ├── Single-session focus
                            │   └── Wraps AcpAgentSession
                            └── Example: ah-tui interactive terminal interface
```

## Component Reference

### Shared Infrastructure

All three integration paths build on these shared components:

#### UnifiedSessionEntry (`session_entry.rs`)

Central abstraction for session state management.

**Purpose**: Consolidates common session management functionality across architectures.

**Responsibilities**:

- Session state tracking (Created, Initializing, Active, Stopping, etc.)
- Message rewriting for ID isolation (prevents ID collisions across sessions)
- Terminal command execution via PassthroughRecorder
- Message backlog for late joiners (bounded VecDeque)
- Translated events cache for semantic querying
- Broadcast channel for multi-client support

**Thread Safety**: All mutable state protected by `Arc<Mutex<>>`.

**Key Methods**:

- `state()` - Get current session state
- `push_message()` - Add message to backlog
- `get_backlog()` - Retrieve message history
- `rewrite_message()` - Translate IDs in messages
- `execute_terminal_command()` - Handle terminal/create requests

**Usage**:

```rust
use ah_agents::session_entry::UnifiedSessionEntry;

let entry = UnifiedSessionEntry::builder()
    .session_id("session-123")
    .workspace_dir(PathBuf::from("/workspace"))
    .max_backlog_messages(1000)
    .enable_broadcast()
    .build()?;

// Update state
entry.set_state(SessionState::Active).await;

// Store messages
entry.push_message(&json_message).await?;

// Retrieve backlog
let backlog = entry.get_backlog().await;
```

#### MessageRoutingContext (`message_router.rs`)

Trait abstracting message routing between architectures.

**Purpose**: Extract shared routing logic while allowing architecture-specific processing.

**Responsibilities**:

- Read messages from agent stdout
- Parse JSON and extract sessionId
- Route responses by request ID when sessionId not present
- Route messages to sessions by sessionId
- Handle unknown sessions

**Design Pattern**: Strategy pattern - different implementations for Access Point vs ACP Pool.

**Implementations**:

- `AccessPointRoutingContext` - Complex: terminal interception, message rewriting, backlog, broadcast
- `PoolMessageRoutingContext` - Simple: direct mpsc channel routing

**Key Methods**:

- `update_activity()` - Update activity timestamp
- `try_complete_pending_request()` - Check pending request tracker
- `take_request_session()` - Get session for request ID
- `route_to_session()` - Deliver message to session
- `on_unknown_session()` - Handle unknown session IDs

**Usage**:

```rust
use ah_agents::message_router::{MessageRoutingContext, route_message};

// In your message router task:
while let Some(line_result) = stdout_reader.next().await {
    let line = line_result?;
    if let Err(e) = route_message(&context, &line).await {
        warn!("Routing error: {}", e);
    }
}
```

#### AgentInit (`agent_init.rs`)

Shared agent initialization handshake.

**Purpose**: Extract common subprocess spawn + initialize pattern.

**Responsibilities**:

- Spawn agent subprocess with proper configuration
- Set up stdin/stdout framing (line-delimited JSON)
- Send initialize request with client capabilities
- Read and validate initialize response

**Configuration Options**:

- Protocol version (typically 1)
- Client capabilities (promptCapabilities, mcpCapabilities, loadSession)
- Custom request ID

**Returns**: `AgentInitResult` containing stdin, stdout, child process, and initialize response.

**Usage**:

```rust
use ah_agents::agent_init::{AgentInitConfig, spawn_and_initialize};
use ah_domain_types::AcpLaunchCommand;

let command = AcpLaunchCommand::from_command_string("opencode")?;
let config = AgentInitConfig::new()
    .protocol_version(1)
    // Client capabilities are `fs` and `terminal` only; advertise them only
    // when this client actually serves those requests. `loadSession`,
    // `promptCapabilities` and `mcpCapabilities` are AGENT capabilities, read
    // from the response (see `AcpAgentCapabilities`).
    .client_capabilities(json!({
        "fs": {"readTextFile": true, "writeTextFile": true},
        "terminal": true
    }));

let result = spawn_and_initialize(&command, &config).await?;
// Use result.stdin_writer, result.stdout_reader, result.child
```

#### MessageRewriter (`message_rewriter.rs`)

Bidirectional message ID and sessionId translation.

**Purpose**: Prevent ID collisions when multiplexing multiple sessions through single agent process.

**Responsibilities**:

- Rewrite request IDs to prevent collisions (client IDs → internal IDs)
- Rewrite response IDs back to original (internal IDs → client IDs)
- Rewrite sessionId fields for session isolation
- Track ID mappings for bidirectional translation

**Key Methods**:

- `rewrite_client_to_internal()` - Translate client request to internal format
- `rewrite_internal_to_client()` - Translate agent response to client format
- `register_agent_session_id()` - Record agent's session ID for rewriting

**Usage**:

```rust
use ah_agents::message_rewriter::MessageRewriter;

let mut rewriter = MessageRewriter::new("session-123");

// Outgoing: client → agent
let client_msg = json!({"id": 1, "method": "prompt/start"});
let internal_msg = rewriter.rewrite_client_to_internal(&client_msg)?;

// Incoming: agent → client
let agent_msg = json!({"id": 100001, "result": {...}});
let client_response = rewriter.rewrite_internal_to_client(&agent_msg)?;
```

#### TerminalExecutor (`terminal_executor.rs`)

Unified terminal command execution.

**Purpose**: Handle terminal/create requests by spawning PassthroughRecorder instances.

**Responsibilities**:

- Spawn terminal sessions with proper PTY configuration
- Execute commands via PassthroughRecorder
- Track running terminal processes by terminal ID
- Clean up zombie processes

**Configuration Options**:

- PTY dimensions (cols/rows)
- Working directory
- Sandboxing (optional)
- Session socket directory

**Key Methods**:

- `execute_terminal_command()` - Spawn new terminal session
- `get_terminal_status()` - Check if terminal is running
- `cleanup_zombies()` - Remove finished terminal processes

**Usage**:

```rust
use ah_agents::terminal_executor::TerminalCommandExecutor;

let executor = TerminalCommandExecutor::new(
    Some(PathBuf::from("/workspace")),
    PathBuf::from("/tmp/sessions"),
    None, // no sandbox
    80,   // cols
    24,   // rows
);

let result = executor.execute_terminal_command(
    "terminal-1",
    vec!["npm", "install"],
).await?;
```

#### terminal_interceptor (`terminal_interceptor.rs`)

Request interception layer for terminal/create messages.

**Purpose**: Intercept terminal/create requests before they reach the agent, handling them locally.

**Responsibilities**:

- Detect terminal/create messages from client
- Execute commands via TerminalExecutor
- Generate success/error responses
- Allow architectures to customize response handling

**Handler Trait**: `AccessPointHandler` - Allows custom response routing.

**Key Function**:

- `intercept_terminal_create()` - Check and handle terminal/create
- `intercept_terminal_create_with_handler()` - Custom response handling

**Usage**:

```rust
use ah_agents::terminal_interceptor::intercept_terminal_create;

if let Some(response) = intercept_terminal_create(
    &message,
    &executor,
    &rewriter,
).await? {
    // Terminal/create was intercepted, send response
    send_response(response).await?;
} else {
    // Not a terminal/create, forward to agent
    forward_to_agent(message).await?;
}
```

#### PendingRequestTracker (`pending_request.rs`)

Request ID tracking for session routing.

**Purpose**: Route responses before sessionId is established (during session/new handshake).

**Responsibilities**:

- Track pending requests by internal request ID
- Map request IDs to session IDs
- Complete pending requests when responses arrive
- Handle timeouts and cleanup

**Key Methods**:

- `track_request()` - Register new pending request
- `complete_request()` - Match response with request
- `cleanup_expired()` - Remove stale requests

**Usage**:

```rust
use ah_agents::pending_request::PendingRequestTracker;

let tracker = PendingRequestTracker::new();

// Track outgoing request
tracker.track_request(internal_id, session_id).await;

// When response arrives
if let Some(session_id) = tracker.complete_request(response_id).await {
    route_to_session(session_id, response).await?;
}
```

### Integration Paths

#### 1. Access Point (`ah-cli/src/agent/access_point.rs`)

**Use When**:

- Building IDE extensions (VSCode, IntelliJ, etc.)
- Creating remote client access
- Implementing REST API integration
- Need battle-tested production path

**Architecture**:

- Unix domain socket server
- Multi-client isolation at socket level
- Process pooling by agent command
- Message backlog for late-joining clients
- Session registry for active sessions

**Key Components**:

- `AgentProcessPool` - Manages agent process reuse
- `AgentProcess` - Single agent subprocess with stdin/stdout
- `SessionRegistry` - Session ID → SessionEntry mapping
- `SessionEntry` - Wraps UnifiedSessionEntry + agent process info
- `spawn_agent_message_router()` - Routes messages from agent stdout

**Capabilities**:

- Multiple clients can connect to same session via socket
- Late-joining clients receive message backlog
- Automatic cleanup of idle sessions
- Terminal interception for local command execution
- Message rewriting for ID isolation

**Example Launch**:

```bash
ah agent access-point \
  --acp-uds /tmp/ah-acp.sock \
  --acp-agent-cmd "opencode" \
  --acp-standard-agents true
```

**Client Connection**:

```rust
// Connect via Unix socket
let stream = UnixStream::connect("/tmp/ah-acp.sock").await?;
let (reader, writer) = stream.into_split();

// Send ACP JSON-RPC messages
let session_new = json!({
    "jsonrpc": "2.0",
    "id": 1,
    "method": "session/new",
    "params": {"workingDirectory": "/workspace"}
});
writer.write_all(session_new.to_string().as_bytes()).await?;

// Read responses
while let Some(line) = reader.next().await {
    let message: Value = serde_json::from_str(&line?)?;
    // Process message
}
```

**Strengths**:

- Proven in production
- Multi-client isolation
- Handles late-joining clients
- Process reuse for efficiency

**Limitations**:

- Socket-based (requires Unix domain sockets)
- More complex than programmatic API
- Socket file management overhead

#### 2. ACP Pool/Session (`ah-agents/src/acp_pool.rs`, `acp_session.rs`)

**Use When**:

- Building internal components that need agent access
- Embedding agents in application logic
- Creating task managers or orchestrators
- Need type-safe TaskEvent handling

**Architecture**:

- Programmatic async API (no sockets)
- Process pooling for multi-session management
- Type-safe `TaskEvent` translation
- Push/pull event consumption modes

**Key Components**:

- `AcpAgentPool` - Multi-session management with process pooling
- `AcpAgentSession` - Single session lifecycle, wraps UnifiedSessionEntry
- `TaskEvent` - Type-safe event representation
- `AgentActivitySource<TaskEvent>` - Pull-mode event source trait

**Capabilities**:

- Create and manage multiple concurrent sessions
- Subscribe to session events (push mode)
- Poll for events (pull mode)
- Type-safe event handling via TaskEvent
- Process pooling by agent command
- Automatic session cleanup

**Example - Single Session**:

```rust
use ah_agents::{AcpAgentSession, AcpSessionConfig};
use ah_domain_types::AcpLaunchCommand;

let config = AcpSessionConfig::builder()
    .agent_command(AcpLaunchCommand::from_command_string("opencode")?)
    .workspace_dir(PathBuf::from("/workspace"))
    .pty_cols(120)
    .pty_rows(40)
    .build();

let mut session = AcpAgentSession::new("session-1".to_string(), config)?;
session.start().await?;

// Send prompt
let prompt_json = json!({
    "jsonrpc": "2.0",
    "id": 1,
    "method": "prompt/start",
    "params": {"text": "Fix the bug in main.rs"}
});
session.send_raw(&prompt_json.to_string()).await?;

// Pull mode: poll for events
while let Some(event) = session.poll_next_event() {
    match event {
        TaskEvent::StatusUpdate { status } => {
            println!("Status: {:?}", status);
        }
        TaskEvent::ToolUse { tool_name, input } => {
            println!("Tool: {}, Input: {}", tool_name, input);
        }
        // ... handle other events
    }
}

session.stop().await?;
```

**Example - Multiple Sessions with Pool**:

```rust
use ah_agents::AcpAgentPool;
use ah_domain_types::AcpLaunchCommand;

let mut pool = AcpAgentPool::new();
let command = AcpLaunchCommand::from_command_string("opencode")?;

// Create multiple sessions (reuses processes)
let session1 = pool.get_or_create_session(
    "session-1",
    command.clone(),
    Some(PathBuf::from("/workspace1")),
).await?;

let session2 = pool.get_or_create_session(
    "session-2",
    command.clone(),
    Some(PathBuf::from("/workspace2")),
).await?;

// Use sessions independently
session1.send_raw(&prompt1).await?;
session2.send_raw(&prompt2).await?;

// Process events from all sessions
for session_id in pool.list_sessions().await {
    if let Some(session) = pool.get_session(&session_id).await {
        while let Some(event) = session.poll_next_event() {
            println!("[{}] Event: {:?}", session_id, event);
        }
    }
}
```

**Push Mode (Event Subscriptions)**:

```rust
use tokio::sync::mpsc;

let (tx, mut rx) = mpsc::unbounded_channel();
session.subscribe_events(tx.clone());

// Subscribe to raw JSON as well
session.subscribe_raw(tx.clone());

// Receive events
while let Some(event) = rx.recv().await {
    match event {
        TaskEvent::StatusUpdate { .. } => { /* ... */ }
        TaskEvent::Complete { .. } => break,
        _ => {}
    }
}
```

**Strengths**:

- Type-safe API with TaskEvent
- No socket overhead
- Clean async/await interface
- Process pooling for efficiency
- Flexible event consumption (push/pull)

**Limitations**:

- Programmatic only (not for external clients)
- Requires Rust integration
- More complex than TUI wrapper

#### 3. TUI Session (`ah-agents/src/tui_session.rs`)

**Use When**:

- Building command-line TUI applications
- Need simple single-session wrapper
- Want event polling for TUI event loops
- Don't need multi-session complexity

**Architecture**:

- Wraps `AcpAgentSession` for simplicity
- Single-session focus
- Event polling for TUI integration
- Simplified lifecycle API

**Key Components**:

- `TuiAcpSession` - Simplified wrapper around AcpAgentSession
- `TuiSessionConfig` - TUI-specific configuration
- Event polling methods for TUI event loops

**Capabilities**:

- Simple lifecycle (new, start, send_prompt, poll_event, stop)
- Event polling for non-blocking TUI loops
- Blocking wait for events (wait_for_events)
- Permission request handling
- PTY dimension configuration

**Example Usage**:

```rust
use ah_agents::{TuiAcpSession, TuiSessionConfig};
use ah_domain_types::AcpLaunchCommand;

let config = TuiSessionConfig::builder()
    .agent_command(AcpLaunchCommand::from_command_string("opencode")?)
    .workspace_dir(PathBuf::from("/workspace"))
    .initial_prompt("Fix the bug in main.rs")
    .pty_cols(120)
    .pty_rows(40)
    .build();

let mut session = TuiAcpSession::new("tui-session-1".to_string(), config)?;
session.start().await?;

// TUI event loop
loop {
    // Check for TUI input events
    if let Some(key_event) = tui_poll_event() {
        handle_key(key_event);
    }

    // Check for agent events (non-blocking)
    while let Some(event) = session.poll_event() {
        match event {
            TaskEvent::StatusUpdate { status } => {
                update_status_line(status);
            }
            TaskEvent::UserOutput { text } => {
                append_to_output(text);
            }
            TaskEvent::Complete { .. } => {
                session.stop().await?;
                return Ok(());
            }
            // ... handle other events
        }
    }

    // Render TUI
    render_frame()?;

    // Small delay to prevent busy loop
    tokio::time::sleep(Duration::from_millis(50)).await;
}
```

**Blocking Wait Pattern**:

```rust
// Wait until events are available (blocking)
while session.wait_for_events().await {
    // Process all available events
    while let Some(event) = session.poll_event() {
        println!("Event: {:?}", event);
    }
}
```

**Permission Handling**:

```rust
// Agent requests permission
while let Some(event) = session.poll_event() {
    if let TaskEvent::PermissionRequest { request_id, .. } = event {
        // Show dialog to user
        let approved = show_permission_dialog()?;

        // Respond to agent
        session.respond_to_permission(&request_id, approved).await?;
    }
}
```

**Strengths**:

- Simplest API of the three paths
- Perfect for TUI event loops
- No unnecessary complexity
- Wraps battle-tested AcpAgentSession

**Limitations**:

- Single-session only
- Not suitable for multi-session use cases
- Less flexible than direct AcpAgentSession

## Usage Examples

### Example 1: Socket-Based IDE Extension

Use Access Point for external clients connecting via Unix sockets.

```rust
// Server (Access Point)
// Launch via CLI:
// ah agent access-point --acp-uds /tmp/ide-agent.sock

// Client (IDE Extension)
use tokio::net::UnixStream;
use serde_json::json;

async fn connect_to_agent() -> Result<()> {
    let stream = UnixStream::connect("/tmp/ide-agent.sock").await?;
    let (reader, mut writer) = stream.into_split();

    // Create new session
    let session_new = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "session/new",
        "params": {"workingDirectory": "/workspace"}
    });
    writer.write_all(session_new.to_string().as_bytes()).await?;
    writer.write_all(b"\n").await?;

    // Read session/new response
    let mut reader = FramedRead::new(reader, LinesCodec::new());
    if let Some(line) = reader.next().await {
        let response: Value = serde_json::from_str(&line?)?;
        let session_id = response["result"]["sessionId"].as_str().unwrap();

        // Send prompt
        let prompt = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "prompt/start",
            "params": {
                "sessionId": session_id,
                "text": "Add error handling to main.rs"
            }
        });
        writer.write_all(prompt.to_string().as_bytes()).await?;
        writer.write_all(b"\n").await?;

        // Process responses
        while let Some(line) = reader.next().await {
            let message: Value = serde_json::from_str(&line?)?;
            println!("Agent: {:?}", message);
        }
    }

    Ok(())
}
```

### Example 2: Task Manager with Multiple Sessions

Use ACP Pool for internal components managing multiple concurrent sessions.

```rust
use ah_agents::{AcpAgentPool, TaskEvent};
use ah_domain_types::AcpLaunchCommand;
use tokio::sync::mpsc;

async fn run_task_manager() -> Result<()> {
    let mut pool = AcpAgentPool::new();
    let command = AcpLaunchCommand::from_command_string("opencode")?;

    // Create multiple task sessions
    let tasks = vec![
        ("task-1", "/workspace/project1", "Fix authentication bug"),
        ("task-2", "/workspace/project2", "Add unit tests"),
        ("task-3", "/workspace/project3", "Update documentation"),
    ];

    for (task_id, workspace, prompt) in tasks {
        let session = pool.get_or_create_session(
            task_id,
            command.clone(),
            Some(PathBuf::from(workspace)),
        ).await?;

        // Send initial prompt
        let prompt_msg = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "prompt/start",
            "params": {"text": prompt}
        });
        session.send_raw(&prompt_msg.to_string()).await?;
    }

    // Monitor all sessions
    let (tx, mut rx) = mpsc::unbounded_channel();

    for session_id in pool.list_sessions().await {
        if let Some(session) = pool.get_session(&session_id).await {
            session.subscribe_events(tx.clone());
        }
    }

    // Process events from all sessions
    while let Some(event) = rx.recv().await {
        match event {
            TaskEvent::StatusUpdate { status } => {
                println!("Status update: {:?}", status);
            }
            TaskEvent::Complete { session_id, .. } => {
                println!("Task {} completed", session_id);
                pool.remove_session(&session_id).await;
            }
            TaskEvent::Error { message, .. } => {
                eprintln!("Error: {}", message);
            }
            _ => {}
        }
    }

    Ok(())
}
```

### Example 3: Simple TUI Application

Use TUI Session for command-line TUI applications.

```rust
use ah_agents::{TuiAcpSession, TuiSessionConfig, TaskEvent};
use ah_domain_types::AcpLaunchCommand;

async fn run_tui() -> Result<()> {
    let config = TuiSessionConfig::builder()
        .agent_command(AcpLaunchCommand::from_command_string("opencode")?)
        .workspace_dir(PathBuf::from("/workspace"))
        .initial_prompt("Analyze the codebase and suggest improvements")
        .pty_cols(120)
        .pty_rows(40)
        .build();

    let mut session = TuiAcpSession::new("tui-1".to_string(), config)?;
    session.start().await?;

    // Simple blocking event loop
    while session.wait_for_events().await {
        while let Some(event) = session.poll_event() {
            match event {
                TaskEvent::StatusUpdate { status } => {
                    println!("Status: {:?}", status);
                }
                TaskEvent::UserOutput { text } => {
                    println!("Agent: {}", text);
                }
                TaskEvent::ToolUse { tool_name, input } => {
                    println!("Using tool: {} with input: {:?}", tool_name, input);
                }
                TaskEvent::Complete { success, .. } => {
                    println!("Task completed: {}", if success { "success" } else { "failed" });
                    break;
                }
                _ => {}
            }
        }
    }

    session.stop().await?;
    Ok(())
}
```

## Migration Guide

### From SDK-Based Client to ACP Pool/Session

If you're currently using the vendored `agent_client_protocol` SDK, migrate to the unified infrastructure:

**Before (SDK-based)**:

```rust
use agent_client_protocol::{ClientSideConnection, SessionUpdate};

let connection = ClientSideConnection::connect(/* ... */).await?;
while let Some(update) = connection.next_update().await? {
    match update {
        SessionUpdate::AgentMessage { content } => { /* ... */ }
        // ... other variants
    }
}
```

**After (Unified infrastructure)**:

```rust
use ah_agents::{AcpAgentSession, AcpSessionConfig, TaskEvent};

let config = AcpSessionConfig::builder()
    .agent_command(command)
    .workspace_dir(workspace)
    .build();

let mut session = AcpAgentSession::new(session_id, config)?;
session.start().await?;

while let Some(event) = session.poll_next_event() {
    match event {
        TaskEvent::UserOutput { text } => { /* ... */ }
        // ... other variants
    }
}
```

**Benefits of Migration**:

- Shared infrastructure (fewer bugs, better maintenance)
- Type-safe TaskEvent instead of raw JSON
- Better integration with other components
- Access to UnifiedSessionEntry features (backlog, broadcast)

### From Legacy Agent Backend to ACP

If you're adding ACP support to a new agent backend:

1. **Implement AgentExecutor trait** in your agent module
2. **Use spawn_and_initialize()** for subprocess management
3. **Use UnifiedSessionEntry** for session state
4. **Use MessageRouter** for stdout routing
5. **Use TerminalExecutor** for terminal/create handling

**Example skeleton**:

```rust
use ah_agents::{
    AgentExecutor, AgentLaunchConfig,
    agent_init::{AgentInitConfig, spawn_and_initialize},
    session_entry::UnifiedSessionEntry,
};

pub struct MyAgent {
    // ... fields
}

#[async_trait::async_trait]
impl AgentExecutor for MyAgent {
    async fn launch(&self, config: AgentLaunchConfig) -> Result<Child> {
        let command = self.resolve_command()?;
        let init_config = AgentInitConfig::new()
            .protocol_version(1)
            .client_capabilities(/* ... */);

        let result = spawn_and_initialize(&command, &init_config).await?;

        // Set up session entry
        let entry = UnifiedSessionEntry::builder()
            .session_id(&config.session_id)
            .workspace_dir(config.working_directory)
            .build()?;

        // Spawn message router
        spawn_message_router(result.stdout_reader, entry, /* ... */);

        Ok(result.child)
    }
}
```

### Adding New Integration Path

If you need a new integration path (not Access Point, Pool, or TUI):

1. **Determine your requirements**:
   - Socket-based or programmatic?
   - Multi-session or single-session?
   - Event-driven or polling?

2. **Choose base infrastructure**:
   - Use `UnifiedSessionEntry` for session state
   - Use `MessageRoutingContext` trait for message routing
   - Use `spawn_and_initialize()` for agent startup
   - Use `TerminalExecutor` for terminal/create handling

3. **Implement your wrapper**:
   - Create a struct wrapping `UnifiedSessionEntry` (or `AcpAgentSession`)
   - Implement your public API
   - Reuse as much shared infrastructure as possible

4. **Add tests**:
   - Unit tests for your wrapper
   - Integration tests with mock-agent
   - Document your use case in this README

**Example pattern**:

```rust
pub struct MyCustomIntegration {
    session: AcpAgentSession,
    // ... your custom fields
}

impl MyCustomIntegration {
    pub async fn new(config: MyConfig) -> Result<Self> {
        let session_config = AcpSessionConfig::builder()
            .agent_command(config.command)
            .workspace_dir(config.workspace)
            .build();

        let session = AcpAgentSession::new(
            config.session_id,
            session_config,
        )?;

        Ok(Self {
            session,
            // ... initialize custom fields
        })
    }

    // Add your custom methods here
    pub async fn my_custom_method(&mut self) -> Result<()> {
        // Use session methods
        self.session.send_raw(&message).await?;

        // Add custom logic
        // ...

        Ok(())
    }
}
```

## Additional Resources

- **ACP Specification**: See `specs/ACP.md` for ACP protocol details
- **Session Events**: See `specs/Session-Events.md` for TaskEvent specification
- **Status File**: See `docs/archive/milestone-status/ACP-Unification.md` for architecture evolution history
- **Examples**: See `crates/ah-agents/examples/` for complete working examples
- **Tests**: See `crates/ah-agents/tests/` for integration test examples

## ACP Client (Legacy Documentation)

### Basic ACP Backend

- Agent type `acp` wraps any ACP-compliant binary over stdio.
- Launch command resolution: `--acp-agent-cmd` → `AH_ACP_AGENT_CMD` → PATH search for `acp-agent` or `mock-agent` → fallback to `acp-agent`. Provide subcommand-style binaries directly (e.g., `--acp-agent-cmd "opencode acp"` or `"mock-agent --scenario ..."`).
- Version detection runs `<binary> <args> --version` and accepts noisy output (`mock-agent version v0.2.3` is parsed as `0.2.3`). Clear errors are surfaced when the binary is missing or not executable.
- Launch env passed through: `ACP_LLM_API`, `ACP_LLM_API_KEY`, `ACP_INITIAL_PROMPT`, `ACP_OUTPUT=json` (when `--output json*`), and `ACP_SNAPSHOT_CMD` (pre-wired to `ah agent fs snapshot`).
- Output parsing is intentionally minimal for now (text/log/error lines only); full ACP event translation will land with the transport milestone.
- Focused tests: `just test-acp-client` (or `cargo nextest run -p ah-agents -E 'test("^acp_client_")'`).
