// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP Session Joining Integration Tests
//!
//! # Test Architecture
//!
//! This test suite validates that multiple ACP clients can join and observe the same
//! agent session, with proper backlog delivery, real-time updates, and session socket
//! multi-follower support. This is a higher-level integration test that combines the
//! ACP access-point, session management, and passthrough recorder multi-follower capabilities.
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                     ACP Test Clients (2x)                       │
//! │  (RecordingClient - simulates IDE like VS Code or Cursor)       │
//! │                                                                  │
//! │  Client 1: Session Creator                                      │
//! │  - Calls initialize                                             │
//! │  - Calls session/new, gets session ID "abc"                     │
//! │  - Calls prompt, agent starts working                           │
//! │  - Executes follower commands for terminal/create               │
//! │                                                                  │
//! │  Client 2: Session Joiner (late arrival)                        │
//! │  - Calls initialize                                             │
//! │  - Calls session/load with session ID "abc"                     │
//! │  - Receives session snapshot (backlog of what happened)         │
//! │  - Receives real-time updates for new events                    │
//! │  - Executes follower commands for same terminals                │
//! └────────────────┬────────────────────────────────────────────────┘
//!                  │ ACP over stdio (JSON-RPC)
//!                  ↓
//! ┌─────────────────────────────────────────────────────────────────┐
//! │              ACP Proxy Processes (2x)                           │
//! │  (ah acp --endpoint <uds> --uds)                                │
//! │  - Forwards ACP messages between stdio and UDS                  │
//! │  - Each client gets its own proxy connection                    │
//! └────────────────┬────────────────────────────────────────────────┘
//!                  │ ACP over Unix Domain Socket
//!                  ↓
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                   ACP Access Point                              │
//! │  (ah agent access-point --acp-uds <socket>)                     │
//! │                                                                  │
//! │  Session Registry (NEW - to be implemented):                    │
//! │  ┌──────────────────────────────────────┐                       │
//! │  │ sessionId → AgentConnection          │                       │
//! │  │ "abc"     → {agent, clients[], ...}  │                       │
//! │  └──────────────────────────────────────┘                       │
//! │                                                                  │
//! │  - Routes session/new: creates new agent + session entry        │
//! │  - Routes session/load: attaches client to existing session     │
//! │  - Broadcasts agent updates to all attached clients             │
//! │  - Intercepts terminal/create, creates session sockets          │
//! │  - Rewrites terminal/create with follower commands              │
//! └────────────────┬────────────────────────────────────────────────┘
//!                  │ ACP over stdio (to downstream agent)
//!                  ↓
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                 Mock Agent (single instance)                    │
//! │  - Receives session/new from first client                       │
//! │  - Executes scenario (tool calls, file edits, etc.)             │
//! │  - Sends updates that get broadcast to all clients              │
//! │  - Creates terminal/create for commands                         │
//! └────────────────┬────────────────────────────────────────────────┘
//!                  │ Commands executed via passthrough recorder
//!                  ↓
//! ┌─────────────────────────────────────────────────────────────────┐
//! │              Session Sockets (per terminal)                     │
//! │  - Accept multiple concurrent follower connections              │
//! │  - Serve backlog to late joiners                                │
//! │  - Forward input from all followers to PTY                      │
//! │  - Broadcast output to all connected followers                  │
//! └─────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Key Behaviors Tested
//!
//! ## 1. Session Joining via session/load
//!
//! The second client joins an existing session by calling `session/load` with the
//! session ID from the first client. The access-point must:
//!
//! - Verify the session exists in the session registry
//! - Attach the second client to the existing agent connection
//! - Send a session snapshot (current state) to the joining client
//! - Start broadcasting future updates to both clients
//!
//! **Session Snapshot Contents:**
//! - Current workspace path and snapshot provider
//! - Agent plan (current todo list state)
//! - Tool calls executed so far (with status)
//! - File edits applied
//! - Terminal IDs for active/completed commands
//!
//! ## 2. Backlog Delivery to Joining Client
//!
//! When client 2 joins after client 1 has already started work:
//!
//! **Immediate snapshot delivery:**
//! - Session metadata (workspace, status)
//! - Agent plan updates
//! - All tool calls that have completed
//! - All file edits that have been applied
//! - All terminal/create notifications (with follower commands)
//!
//! **Terminal output backlog:**
//! - When client 2 executes follower commands (ah show-sandbox-execution)
//! - Connects to session socket created by access-point
//! - Receives backlog of all output from that terminal (up to 5s window)
//! - Receives live output if command is still running
//!
//! ## 3. Real-Time Update Broadcasting
//!
//! After the joining client receives the snapshot, both clients receive real-time
//! updates via `session/update` notifications:
//!
//! - New tool calls: both clients see ToolCall updates
//! - Tool progress: both clients see ToolCallUpdate with status changes
//! - File edits: both clients see WriteTextFile requests
//! - Agent messages: both clients see AgentMessageChunk
//! - Terminal creation: both clients receive terminal/create
//!
//! ## 4. Multi-Follower Terminal Support
//!
//! Both clients can execute follower commands for the same terminal:
//!
//! **Concurrent followers:**
//! - Client 1 executes: `ah show-sandbox-execution <cmd> --session-socket <path>`
//! - Client 2 executes: same command, same session socket path
//! - Both connect to the same socket concurrently
//! - Both receive the same output stream
//!
//! **Late follower (client 2):**
//! - Command started before client 2 joined session
//! - Client 2 executes follower command after joining
//! - Receives backlog of output generated before connection
//! - Receives live output for remainder of execution
//! - Receives exit code when command completes
//!
//! ## 5. Workspace Isolation vs Sharing
//!
//! **Isolated client workspaces (current):**
//! - Each client calling session/new gets its own workspace snapshot
//! - File writes from one client don't affect the other
//! - Used for independent development sessions
//!
//! **Shared session workspace (session/load):**
//! - Client 2 joins the same session as client 1
//! - Both observe the same workspace state
//! - Both see file edits applied by the agent
//! - Workspace path is the same (from session snapshot)
//!
//! # Test Scenarios
//!
//! ## Scenario 1: Basic Session Join (Early Joiner)
//!
//! 1. Start access-point with mock-agent
//! 2. Client 1: initialize → session/new → prompt
//! 3. Client 2: initialize → session/load (joins immediately)
//! 4. Both clients observe agent work
//! 5. Verify both receive same updates
//! 6. Verify both can execute follower commands
//!
//! **Expected:**
//! - Client 2 receives session snapshot with initial state
//! - Both clients receive subsequent updates
//! - No duplicate updates (broadcast logic works correctly)
//!
//! ## Scenario 2: Late Session Join (After Work Started)
//!
//! 1. Start access-point with mock-agent
//! 2. Client 1: initialize → session/new → prompt
//! 3. Wait for agent to complete some work (2-3 tool calls)
//! 4. Client 2: initialize → session/load (joins late)
//! 5. Verify client 2 receives backlog in snapshot
//! 6. Verify both receive new updates
//!
//! **Expected:**
//! - Client 2 snapshot includes all previous tool calls
//! - Client 2 snapshot includes all file edits
//! - Client 2 snapshot includes terminal IDs for commands
//! - When client 2 executes follower for old terminal, gets backlog
//! - Both clients receive new updates in real-time
//!
//! ## Scenario 3: Multi-Follower Terminal Observation
//!
//! 1. Start access-point with mock-agent
//! 2. Client 1: creates session, starts work
//! 3. Agent executes long-running command (session socket created)
//! 4. Client 1: executes follower command, starts receiving output
//! 5. Client 2: joins session late
//! 6. Client 2: executes follower command for same terminal
//! 7. Verify both followers receive output
//!
//! **Expected:**
//! - Both followers connect to same session socket
//! - Client 2 receives backlog of output
//! - Both receive live output
//! - Both see same total output
//! - Both see same exit code
//!
//! ## Scenario 4: Client Disconnect and Rejoin
//!
//! 1. Client 1 creates session, starts work
//! 2. Client 2 joins session
//! 3. Client 1 disconnects
//! 4. Agent continues working (updates sent to client 2 only)
//! 5. Client 1 rejoins (new connection, same session ID)
//! 6. Verify client 1 receives snapshot with latest state
//!
//! **Expected:**
//! - Session persists after client 1 disconnect
//! - Client 2 continues receiving updates
//! - Client 1 rejoin gets complete state snapshot
//! - No update loss for client 2
//!
//! ## Scenario 5: Input from Multiple Followers
//!
//! 1. Both clients joined same session
//! 2. Agent starts interactive command (waits for input)
//! 3. Both clients execute follower commands
//! 4. Client 1 sends input (types "yes\n")
//! 5. Verify input forwarded to PTY
//! 6. Verify both followers see echoed response
//!
//! **Expected:**
//! - Input from client 1's follower reaches PTY
//! - Both followers see the echo/response
//! - Command proceeds based on input
//!
//! # Implementation Notes
//!
//! ## Prerequisites (To Be Implemented)
//!
//! The following features need to be implemented in the access-point for these tests to work:
//!
//! ### 1. Session Registry
//!
//! ```rust
//! struct SessionRegistry {
//!     sessions: HashMap<SessionId, SessionEntry>,
//! }
//!
//! struct SessionEntry {
//!     session_id: String,
//!     agent_connection: AgentConnection,  // stdio to downstream agent
//!     attached_clients: Vec<ClientConnection>,  // multiple clients can attach
//!     workspace_path: PathBuf,
//!     snapshot_provider: String,
//!     created_at: Instant,
//! }
//! ```
//!
//! ### 2. session/load Method Handler
//!
//! ```rust
//! async fn handle_session_load(&mut self, session_id: &str) -> Result<SessionLoadResponse> {
//!     // 1. Look up session in registry
//!     let session = self.registry.get(session_id)?;
//!
//!     // 2. Attach this client to the session
//!     session.attached_clients.push(self.client_conn);
//!
//!     // 3. Build session snapshot from current state
//!     let snapshot = build_session_snapshot(session).await?;
//!
//!     // 4. Return snapshot to client
//!     Ok(SessionLoadResponse {
//!         session_id: session_id.to_string(),
//!         workspace: snapshot.workspace,
//!         agent_plan: snapshot.plan,
//!         tool_calls: snapshot.tool_calls,
//!         terminals: snapshot.terminals,
//!         // ...
//!     })
//! }
//! ```
//!
//! ### 3. Update Broadcasting
//!
//! When the agent sends a `session/update` notification, the access-point must forward
//! it to ALL attached clients:
//!
//! ```rust
//! async fn broadcast_update(&self, session_id: &str, update: SessionNotification) {
//!     let session = self.registry.get(session_id)?;
//!     for client in &session.attached_clients {
//!         client.send_notification(update.clone()).await?;
//!     }
//! }
//! ```
//!
//! ### 4. --session Flag Support (Optional Enhancement)
//!
//! Currently, the `--session <id>` flag to `ah acp` only works in REST bridge mode.
//! To support it in UDS mode:
//!
//! ```rust
//! // In ah acp CLI:
//! if let Some(session_id) = args.session {
//!     // After connecting to access-point, automatically call session/load
//!     client.load_session(session_id).await?;
//! } else {
//!     // Normal flow: wait for client to call session/new
//! }
//! ```
//!
//! ## Test Infrastructure
//!
//! These tests will reuse and extend the infrastructure from `acp_full_relay.rs`:
//!
//! - `spawn_access_point()`: Launch access-point daemon
//! - `spawn_acp_proxy()`: Spawn proxy process for a client
//! - `RecordingClient`: ACP client implementation that tracks all updates
//! - Log file management and verification helpers
//!
//! New additions:
//! - `wait_for_session_updates()`: Wait for client to receive specific updates
//! - `compare_client_states()`: Verify two clients saw the same updates
//! - `extract_session_id()`: Get session ID from session/new response
//!
//! ## Test Organization
//!
//! Each test follows this pattern:
//!
//! 1. **Setup**: Start access-point, spawn proxies, create clients
//! 2. **Client 1 Action**: Create session, start work
//! 3. **Client 2 Action**: Join session (with optional delay)
//! 4. **Verification**: Compare what both clients observed
//! 5. **Cleanup**: Terminate processes, check logs
//!
//! ## Debugging Aids
//!
//! - Each test creates unique log files for all components
//! - On success: minimal output to avoid flooding AI context
//! - On failure: print log paths and file sizes
//! - RecordingClient logs all ACP method calls and notifications
//! - Assertions include log file references for easy debugging
//!
//! # References
//!
//! - ACP spec: specs/Public/ACP.md (Session Management section)
//! - Command execution: specs/Public/Command-Execution-Tracing.md
//! - Passthrough recorder tests: crates/ah-cli/tests/passthrough_recorder_multi_follower.rs
//! - Full relay test: crates/ah-cli/tests/acp_full_relay.rs

#![cfg(unix)]

use anyhow::Result;

// TODO: Implement tests once session/load is supported in access-point
//
// The following tests require implementing session registry and session/load in the
// access-point (crates/ah-cli/src/agent/access_point.rs). See "Implementation Notes"
// above for details on what needs to be added.

/// Test: Basic Session Join (Early Joiner)
///
/// Verifies that a second client can join a session immediately after it's created
/// and both clients receive the same updates going forward.
///
/// # Test Flow
///
/// 1. Start access-point with mock-agent
/// 2. Client 1: initialize → session/new → get session ID
/// 3. Client 2: initialize → session/load with same session ID
/// 4. Client 1: send prompt to start agent work
/// 5. Wait for both clients to receive updates
/// 6. Verify both clients saw the same tool calls
/// 7. Verify both clients saw the same file edits
///
/// # Verification
///
/// - Client 2 receives session snapshot with initial workspace info
/// - Both clients receive the same number of session/update notifications
/// - Both clients see the same tool call IDs
/// - Both clients see the same terminal IDs
/// - No duplicate updates (broadcast works correctly)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn basic_session_join_early() -> Result<()> {
    // TODO: Implement test
    // 1. Spawn access-point with mock-agent
    // 2. Create client 1, call session/new
    // 3. Create client 2, call session/load
    // 4. Send prompt from client 1
    // 5. Collect updates from both clients
    // 6. Assert both saw same updates
    Ok(())
}

/// Test: Late Session Join (After Work Started)
///
/// Verifies that a client joining after the agent has done some work receives
/// a complete snapshot of everything that happened before they joined, plus
/// real-time updates for new events.
///
/// # Test Flow
///
/// 1. Start access-point with mock-agent
/// 2. Client 1: initialize → session/new → prompt
/// 3. Wait for agent to complete 2-3 tool calls (partial work)
/// 4. Client 2: initialize → session/load (late join)
/// 5. Verify client 2 snapshot includes previous work
/// 6. Continue agent work, verify both clients see new updates
/// 7. Verify total state is consistent between clients
///
/// # Verification
///
/// - Client 2 snapshot includes all tool calls completed before join
/// - Client 2 snapshot includes all file edits from before join
/// - Client 2 snapshot includes terminal IDs for previous commands
/// - Both clients receive new updates after client 2 joins
/// - Final state is identical between both clients
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_session_join_after_work() -> Result<()> {
    // TODO: Implement test
    // 1. Spawn access-point with mock-agent
    // 2. Client 1 creates session, starts work
    // 3. Wait for partial completion (2 tool calls)
    // 4. Client 2 joins session
    // 5. Verify client 2 snapshot has backlog
    // 6. Continue work, verify both get updates
    // 7. Compare final states
    Ok(())
}

/// Test: Multi-Follower Terminal Observation
///
/// Verifies that both clients can execute follower commands for the same terminal
/// and both receive output via the session socket, with proper backlog delivery
/// for the late-joining follower.
///
/// # Test Flow
///
/// 1. Start access-point with mock-agent
/// 2. Client 1: create session, send prompt
/// 3. Agent executes long-running command (2+ seconds)
/// 4. Client 1: execute follower command, start receiving output
/// 5. Wait for command to produce partial output
/// 6. Client 2: join session via session/load
/// 7. Client 2: execute follower command for same terminal
/// 8. Wait for command completion
/// 9. Verify both followers received same complete output
///
/// # Verification
///
/// - Client 1 follower receives live output from start
/// - Client 2 follower receives backlog + live output
/// - Both followers see all output lines (e.g., "Line 1", "Line 2", ...)
/// - Both followers see same exit code
/// - Session socket accepted both concurrent connections
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_follower_terminal_observation() -> Result<()> {
    // TODO: Implement test
    // 1. Client 1 creates session
    // 2. Agent starts slow command
    // 3. Client 1 executes follower
    // 4. Client 2 joins session
    // 5. Client 2 executes follower for same terminal
    // 6. Verify both got same output
    Ok(())
}

/// Test: Client Disconnect and Rejoin
///
/// Verifies that a session persists after a client disconnects, and that client
/// can rejoin later and receive a complete snapshot of the current state.
///
/// # Test Flow
///
/// 1. Start access-point with mock-agent
/// 2. Client 1: create session, start work
/// 3. Client 2: join session
/// 4. Verify both receiving updates
/// 5. Client 1: disconnect (terminate process)
/// 6. Agent continues working (updates to client 2 only)
/// 7. Client 1: reconnect and rejoin same session
/// 8. Verify client 1 receives snapshot with latest state
/// 9. Verify both clients receive future updates
///
/// # Verification
///
/// - Session ID persists in registry after client 1 disconnect
/// - Agent doesn't terminate when client 1 disconnects
/// - Client 2 continues receiving updates while client 1 is gone
/// - Client 1 rejoin receives complete state snapshot
/// - Client 1 snapshot includes work done while disconnected
/// - Both clients receive updates after client 1 rejoins
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_disconnect_and_rejoin() -> Result<()> {
    // TODO: Implement test
    // 1. Both clients join session
    // 2. Client 1 disconnects
    // 3. Agent continues, client 2 receives updates
    // 4. Client 1 rejoins
    // 5. Verify client 1 gets snapshot
    // 6. Verify both get future updates
    Ok(())
}

/// Test: Input from Multiple Followers
///
/// Verifies that when multiple followers are attached to the same terminal,
/// input from any follower is forwarded to the PTY and the response is
/// broadcast to all followers.
///
/// # Test Flow
///
/// 1. Start access-point with mock-agent
/// 2. Client 1: create session
/// 3. Client 2: join session
/// 4. Agent starts interactive command (e.g., `read -p "Continue? "`)
/// 5. Both clients execute follower commands
/// 6. Client 1 follower sends input: "yes\n"
/// 7. Verify input reaches PTY, command proceeds
/// 8. Verify both followers see echoed response
/// 9. Verify command completes based on input
///
/// # Verification
///
/// - Input from client 1's follower is forwarded to PTY
/// - PTY echoes input or responds to it
/// - Both followers receive the echo/response
/// - Command execution proceeds correctly
/// - Both followers see same final output and exit code
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_from_multiple_followers() -> Result<()> {
    // TODO: Implement test
    // 1. Both clients join session
    // 2. Agent starts interactive command
    // 3. Both execute followers
    // 4. Client 1 sends input
    // 5. Verify both see response
    Ok(())
}

// TODO: Additional test cases to consider:
//
// - session_load_nonexistent: Verify error when loading non-existent session
// - session_load_after_completion: Can you join a session after agent finished?
// - concurrent_session_new: Multiple clients call session/new (separate sessions)
// - workspace_sharing_verification: Verify file edits visible to both clients
// - plan_synchronization: Verify agent plan updates reach both clients
// - permission_request_multi_client: What happens when agent requests permission with 2 clients?
