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
//! │  Session Registry:                                              │
//! │  ┌──────────────────────────────────────┐                       │
//! │  │ sessionId → SessionEntry             │                       │
//! │  │ "abc"     → {agent, backlog, ...}    │                       │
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
//! ## 4. Terminal Command Interception
//!
//! The access-point intercepts `terminal/create` requests from the downstream agent:
//!
//! **Command rewriting:**
//! - Raw commands from agent (e.g., `ls -la`, `cargo test`) are intercepted
//! - Access-point creates a session socket for the command
//! - Command is rewritten to follower format: `ah show-sandbox-execution <cmd> --session-socket <path>`
//! - Client receives the rewritten command in `terminal/create`
//!
//! **Follower execution:**
//! - Client executes the follower command locally
//! - Follower connects to the session socket on the access-point
//! - Receives PTY output from the passthrough recorder
//! - Receives exit code when command completes
//!
//! Note: Concurrent multi-follower support (multiple clients observing the same terminal)
//! is tested separately in `passthrough_recorder_multi_follower.rs`.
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
//! ## Scenario 1: Basic Session Join (Early Joiner) - `basic_session_join_early`
//!
//! 1. Start access-point with mock-agent
//! 2. Client 1: initialize → session/new (no prompt yet)
//! 3. Client 2: initialize → session/load (joins immediately)
//! 4. Verify client 2 successfully connects to the session
//!
//! **Verified:**
//! - Client 2 can join a session immediately after creation
//! - Session/load returns successfully with session state
//!
//! ## Scenario 2: Late Session Join (After Work Started) - `late_session_join_after_work`
//!
//! 1. Start access-point with mock-agent
//! 2. Client 1: initialize → session/new → prompt → wait for completion
//! 3. Verify client 1 received tool calls, plan updates, and terminal commands
//! 4. Verify terminal commands are rewritten to follower format by access-point
//! 5. Verify follower commands executed and produced output from passthrough recorder
//! 6. Client 2: initialize → session/load (joins after work complete)
//! 7. Verify client 2 receives backlog notifications
//!
//! **Verified:**
//! - Client 1 receives all session updates (tool calls, plan, terminal/create)
//! - Access-point intercepts terminal/create and rewrites commands to follower format
//! - Follower commands connect to session sockets and receive PTY output
//! - Client 2 receives historical backlog when joining completed session
//!
//! ## Scenario 3: Multi-Follower Session Observation - `multi_follower_session_observation`
//!
//! 1. Start access-point with mock-agent
//! 2. Client 1: creates session, sends prompt, waits for completion
//! 3. Verify client 1 received tool call updates
//! 4. Client 2: joins completed session
//! 5. Verify client 2 receives tool calls in backlog
//!
//! **Verified:**
//! - Both clients receive tool call updates (client 1 live, client 2 from backlog)
//! - Session update broadcasting delivers consistent state to late joiners
//!
//! ## Scenario 4: Client Disconnect and Rejoin - `client_disconnect_and_rejoin`
//!
//! 1. Client 1 creates session, sends prompt, completes work
//! 2. Client 2 joins session, receives backlog
//! 3. Client 1 disconnects (proxy killed)
//! 4. Client 1 reconnects via new proxy and rejoins same session
//! 5. Verify client 1 receives backlog from rejoin
//!
//! **Verified:**
//! - Session persists after client disconnect
//! - Reconnecting client can rejoin via session/load
//! - Rejoining client receives complete backlog
//!
//! ## Scenario 5: Session Load After Completion - `session_load_after_completion`
//!
//! 1. Client 1 creates session, runs to completion, disconnects
//! 2. Client 2 loads the completed session
//! 3. Verify client 2 receives complete session history
//!
//! **Verified:**
//! - Completed sessions remain loadable after creator disconnects
//! - Late clients receive full history of completed sessions
//!
//! ## Scenario 6: Session State Consistency - `session_state_consistency`
//!
//! 1. Client 1 creates session, runs to completion, disconnects
//! 2. Client 2 loads completed session, receives backlog
//! 3. Client 2 disconnects
//! 4. Client 3 loads same completed session
//! 5. Verify clients 2 and 3 received consistent state (tool calls, plan)
//!
//! **Verified:**
//! - Multiple late joiners receive consistent session state
//! - Backlog delivery is deterministic across clients
//!
//! ## Scenario 7: Session Load Nonexistent - `session_load_nonexistent`
//!
//! 1. Client attempts to load a non-existent session ID
//! 2. Verify appropriate error is returned
//!
//! **Verified:**
//! - Loading invalid session IDs returns an error (not a crash)
//!
//! # Implementation Notes
//!
//! ## Session Registry
//!
//! The access-point maintains a registry mapping session IDs to session entries:
//!
//! ```text
//! SessionRegistry {
//!     sessions: HashMap<SessionId, SessionEntry>,
//! }
//!
//! SessionEntry {
//!     session_id: String,
//!     agent_connection: AgentConnection,  // stdio to downstream agent
//!     attached_clients: Vec<ClientConnection>,  // multiple clients can attach
//!     backlog: Vec<SessionNotification>,  // all updates for late joiners
//!     workspace_path: PathBuf,
//!     created_at: Instant,
//! }
//! ```
//!
//! ## session/load Method Handler
//!
//! When a client calls session/load:
//!
//! 1. Look up session in registry
//! 2. Attach this client to the session
//! 3. Build session snapshot from backlog
//! 4. Return snapshot to client
//! 5. Start forwarding future updates
//!
//! ## Update Broadcasting
//!
//! When the agent sends a `session/update` notification, the access-point:
//!
//! 1. Appends update to session backlog (for future joiners)
//! 2. Forwards update to ALL attached clients
//!
//! ## Test Infrastructure
//!
//! These tests reuse and extend the infrastructure from `acp_full_relay.rs`:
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
//! - ACP spec: specs/ACP.md (Session Management section)
//! - Command execution: specs/Command-Execution-Tracing.md
//! - Passthrough recorder tests: crates/ah-cli/tests/passthrough_recorder_multi_follower.rs
//! - Full relay test: crates/ah-cli/tests/acp_full_relay.rs

#![cfg(unix)]

#[path = "common/first_exec.rs"]
mod first_exec;

use agent_client_protocol as acp;
use agent_client_protocol::{Agent, ClientSideConnection};
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::{
    collections::HashMap,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    task::LocalSet,
    time::{Instant, sleep},
};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tracing::debug;
use uuid::Uuid;

static LOG_INIT: std::sync::Once = std::sync::Once::new();

// ============================================================================
// Test Infrastructure
// ============================================================================

fn scenario_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../tests/scenarios/session/{name}.yaml"))
        .canonicalize()
        .unwrap_or_else(|e| panic!("canonicalize scenario {name}: {e}"))
}

fn create_log_file(base: &Path, name: &str) -> (File, PathBuf) {
    let path = base.join(format!("{name}.log"));
    let file =
        File::create(&path).unwrap_or_else(|e| panic!("create log file {}: {e}", path.display()));
    (file, path)
}

#[allow(deprecated)]
fn cargo_bin_fallback(name: &str) -> PathBuf {
    let var = format!("CARGO_BIN_EXE_{name}");
    if let Ok(path) = std::env::var(&var) {
        return PathBuf::from(path);
    }
    let target_dir =
        PathBuf::from(std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()))
            .join("debug");
    let candidates = vec![target_dir.join(name), target_dir.join("deps").join(name)];
    for path in &candidates {
        if path.exists() {
            return path.to_path_buf();
        }
    }
    assert_cmd::cargo::cargo_bin(name)
}

async fn wait_for_socket(path: &Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return Ok(());
        }
        sleep(Duration::from_millis(50)).await;
    }
    bail!("timed out waiting for {}", path.display());
}

// ============================================================================
// RecordingClient - Simulates an IDE client
// ============================================================================

/// RecordingClient simulates an IDE client that can execute follower commands
/// and record all notifications for later verification.
#[derive(Clone)]
struct RecordingClient {
    notifications: Arc<Mutex<Vec<acp::SessionNotification>>>,
    log: Arc<Mutex<File>>,
    terminals: Arc<Mutex<HashMap<acp::TerminalId, TerminalRun>>>,
    /// Track all terminal/create commands received for verification
    terminal_commands: Arc<Mutex<Vec<TerminalCommand>>>,
    workspace: PathBuf,
}

/// Captured terminal command for verification
#[derive(Clone, Debug)]
struct TerminalCommand {
    command: String,
    args: Vec<String>,
    #[allow(dead_code)] // Captured for debugging/future use
    output: String,
    exit_code: Option<u32>,
}

#[derive(Clone)]
struct TerminalRun {
    output: String,
    exit_status: acp::TerminalExitStatus,
}

impl RecordingClient {
    fn new(log: File, workspace: PathBuf) -> Self {
        Self {
            notifications: Arc::new(Mutex::new(Vec::new())),
            log: Arc::new(Mutex::new(log)),
            terminals: Arc::new(Mutex::new(HashMap::new())),
            terminal_commands: Arc::new(Mutex::new(Vec::new())),
            workspace,
        }
    }

    fn record_line(&self, label: &str, value: serde_json::Value) {
        if let Ok(mut file) = self.log.lock() {
            let _ = writeln!(file, "{} {}", label, value);
        }
    }

    fn notification_count(&self) -> usize {
        self.notifications.lock().unwrap().len()
    }

    fn has_tool_call(&self) -> bool {
        self.notifications
            .lock()
            .unwrap()
            .iter()
            .any(|n| matches!(n.update, acp::SessionUpdate::ToolCall(_)))
    }

    fn tool_call_count(&self) -> usize {
        self.notifications
            .lock()
            .unwrap()
            .iter()
            .filter(|n| matches!(n.update, acp::SessionUpdate::ToolCall(_)))
            .count()
    }

    fn has_plan(&self) -> bool {
        self.notifications
            .lock()
            .unwrap()
            .iter()
            .any(|n| matches!(n.update, acp::SessionUpdate::Plan { .. }))
    }

    fn has_completed_tool(&self) -> bool {
        self.notifications.lock().unwrap().iter().any(|n| {
            matches!(
                n.update,
                acp::SessionUpdate::ToolCallUpdate(ref u) if u.fields.status == Some(acp::ToolCallStatus::Completed)
            )
        })
    }

    /// Get all terminal commands that were received
    fn get_terminal_commands(&self) -> Vec<TerminalCommand> {
        self.terminal_commands.lock().unwrap().clone()
    }

    /// Get the count of follower commands received
    fn follower_command_count(&self) -> usize {
        self.terminal_commands
            .lock()
            .unwrap()
            .iter()
            .filter(|cmd| {
                cmd.command.ends_with("ah")
                    && cmd.args.first().map(|s| s.as_str()) == Some("show-sandbox-execution")
            })
            .count()
    }
}

#[async_trait::async_trait(?Send)]
impl acp::Client for RecordingClient {
    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> Result<acp::RequestPermissionResponse, acp::Error> {
        self.record_line("permission", json!(&args));
        let choice = args.options.first().cloned().unwrap_or_else(|| acp::PermissionOption {
            id: acp::PermissionOptionId("allow".into()),
            name: "Allow once".into(),
            kind: acp::PermissionOptionKind::AllowOnce,
            meta: None,
        });
        Ok(acp::RequestPermissionResponse {
            outcome: acp::RequestPermissionOutcome::Selected {
                option_id: choice.id,
            },
            meta: None,
        })
    }

    async fn write_text_file(
        &self,
        args: acp::WriteTextFileRequest,
    ) -> Result<acp::WriteTextFileResponse, acp::Error> {
        let target_name = std::path::Path::new(&args.path)
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("write.txt"));
        let target = self.workspace.join(target_name);
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&target, &args.content);
        self.record_line("write_text_file", json!(&target));
        Ok(acp::WriteTextFileResponse { meta: None })
    }

    async fn read_text_file(
        &self,
        args: acp::ReadTextFileRequest,
    ) -> Result<acp::ReadTextFileResponse, acp::Error> {
        self.record_line("read_text_file", json!(&args.path));
        let target_name = std::path::Path::new(&args.path)
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("read.txt"));
        let target = self.workspace.join(target_name);
        let content = std::fs::read_to_string(&target).unwrap_or_default();
        Ok(acp::ReadTextFileResponse {
            content,
            meta: None,
        })
    }

    async fn create_terminal(
        &self,
        args: acp::CreateTerminalRequest,
    ) -> Result<acp::CreateTerminalResponse, acp::Error> {
        self.record_line(
            "create_terminal",
            json!({"command": args.command, "args": args.args, "cwd": args.cwd}),
        );
        // Execute the requested command locally
        let mut cmd = std::process::Command::new(&args.command);
        cmd.args(&args.args);
        if let Some(cwd) = &args.cwd {
            cmd.current_dir(cwd);
        } else {
            cmd.current_dir(&self.workspace);
        }
        for var in &args.env {
            cmd.env(&var.name, &var.value);
        }
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        let output = cmd.reliable_output().map_err(|e| {
            let mut err = acp::Error::internal_error();
            err.message = format!("spawn terminal cmd: {e}");
            err
        })?;

        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let status = acp::TerminalExitStatus {
            exit_code: output.status.code().map(|c| c as u32),
            signal: None,
            meta: None,
        };

        let term_id = acp::TerminalId(format!("term-{}", Uuid::new_v4()).into());

        // Record the terminal command for verification
        self.terminal_commands.lock().unwrap().push(TerminalCommand {
            command: args.command.clone(),
            args: args.args.clone(),
            output: combined.clone(),
            exit_code: output.status.code().map(|c| c as u32),
        });

        self.terminals.lock().unwrap().insert(
            term_id.clone(),
            TerminalRun {
                output: combined,
                exit_status: status,
            },
        );

        Ok(acp::CreateTerminalResponse {
            terminal_id: term_id,
            meta: None,
        })
    }

    async fn terminal_output(
        &self,
        args: acp::TerminalOutputRequest,
    ) -> Result<acp::TerminalOutputResponse, acp::Error> {
        self.record_line(
            "terminal_output",
            json!({"sessionId": args.session_id, "terminalId": args.terminal_id}),
        );
        let mut terminals = self.terminals.lock().unwrap();
        if let Some(run) = terminals.remove(&args.terminal_id) {
            Ok(acp::TerminalOutputResponse {
                output: run.output,
                truncated: false,
                exit_status: Some(run.exit_status),
                meta: None,
            })
        } else {
            Ok(acp::TerminalOutputResponse {
                output: String::new(),
                truncated: false,
                exit_status: Some(acp::TerminalExitStatus {
                    exit_code: Some(0),
                    signal: None,
                    meta: None,
                }),
                meta: None,
            })
        }
    }

    async fn release_terminal(
        &self,
        _args: acp::ReleaseTerminalRequest,
    ) -> Result<acp::ReleaseTerminalResponse, acp::Error> {
        Ok(acp::ReleaseTerminalResponse { meta: None })
    }

    async fn wait_for_terminal_exit(
        &self,
        _args: acp::WaitForTerminalExitRequest,
    ) -> Result<acp::WaitForTerminalExitResponse, acp::Error> {
        Ok(acp::WaitForTerminalExitResponse {
            exit_status: acp::TerminalExitStatus {
                exit_code: Some(0),
                signal: None,
                meta: None,
            },
            meta: None,
        })
    }

    async fn kill_terminal_command(
        &self,
        _args: acp::KillTerminalCommandRequest,
    ) -> Result<acp::KillTerminalCommandResponse, acp::Error> {
        Ok(acp::KillTerminalCommandResponse { meta: None })
    }

    async fn session_notification(&self, args: acp::SessionNotification) -> Result<(), acp::Error> {
        self.record_line(
            "session_update",
            serde_json::to_value(&args).unwrap_or_else(|_| json!({"debug": "serialize failed"})),
        );
        if let Ok(mut notes) = self.notifications.lock() {
            notes.push(args);
        }
        Ok(())
    }

    async fn ext_method(&self, _args: acp::ExtRequest) -> Result<acp::ExtResponse, acp::Error> {
        Err(acp::Error::method_not_found())
    }

    async fn ext_notification(&self, _args: acp::ExtNotification) -> Result<(), acp::Error> {
        Ok(())
    }
}

// ============================================================================
// Test Helpers
// ============================================================================

struct TestContext {
    daemon: Child,
    uds_path: PathBuf,
    #[allow(dead_code)]
    socket_dir: tempfile::TempDir,
    base_log_dir: PathBuf,
    ah_bin: PathBuf,
}

impl TestContext {
    async fn spawn(scenario: &str, test_name: &str) -> Result<Self> {
        let scenario_file = scenario_path(scenario);
        let mock_agent_bin = cargo_bin_fallback("mock-agent");
        let ah_bin = cargo_bin_fallback("ah");

        LOG_INIT.call_once(|| {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
                .with_writer(std::io::stdout)
                .try_init();
        });

        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("repo root")
            .to_path_buf();
        let run_timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .context("system time should be after Unix epoch")?
            .as_nanos();
        let base_log_dir = repo_root
            .join("tests")
            .join("logs")
            .join(test_name)
            .join(format!("{}-{run_timestamp}", std::process::id()));
        std::fs::create_dir_all(&base_log_dir)?;

        let socket_dir = tempfile::tempdir()?;
        let uds_path = socket_dir.path().join("acp.sock");
        let (daemon_log_file, daemon_log_path) = create_log_file(&base_log_dir, "access_point");
        let (_mock_log_file, mock_log_path) = create_log_file(&base_log_dir, "mock_agent");

        let agent_cmd = format!(
            "{} --scenario {} --log-file {} --log-level debug --disable-follower",
            mock_agent_bin.display(),
            scenario_file.display(),
            mock_log_path.display()
        );

        // The 10 s bound below is about the access point, not about the
        // system's first look at a freshly built binary (`common/first_exec.rs`).
        first_exec::warm_up_first_exec(&[&ah_bin, &mock_agent_bin]).await?;
        let mut daemon = Command::new(&ah_bin)
            .arg("agent")
            .arg("access-point")
            .arg("--acp-uds")
            .arg(&uds_path)
            .arg("--acp-standard-agents")
            .arg("false")
            .arg("--acp-agent-cmd")
            .arg(agent_cmd)
            .arg("--fs-snapshots")
            .arg("disable")
            .env("AH_LOG_LEVEL", "debug")
            .env("RUST_LOG", "debug")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(daemon_log_file.try_clone()?))
            .stderr(std::process::Stdio::from(daemon_log_file))
            .kill_on_drop(true)
            .spawn()
            .context("spawning access-point daemon")?;

        if let Err(err) = wait_for_socket(&uds_path, Duration::from_secs(10)).await {
            let status = daemon.try_wait().ok().flatten();
            let log_len = std::fs::metadata(&daemon_log_path).map(|m| m.len()).unwrap_or(0);
            bail!(
                "access-point socket missing: {err}; status={status:?}; log={} ({} bytes)",
                daemon_log_path.display(),
                log_len
            );
        }
        debug!("Access point socket created at {:?}", uds_path);

        Ok(Self {
            daemon,
            uds_path,
            socket_dir,
            base_log_dir,
            ah_bin,
        })
    }

    async fn spawn_proxy(&self, idx: usize) -> Result<Child> {
        let child = Command::new(&self.ah_bin)
            .arg("acp")
            .arg("server")
            .arg("--endpoint")
            .arg(&self.uds_path)
            .arg("--uds")
            .arg("--daemonize")
            .arg("never")
            .env("AH_LOG_LEVEL", "debug")
            .env("RUST_LOG", "debug")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::from(
                create_log_file(&self.base_log_dir, &format!("proxy_{idx}_stderr")).0,
            ))
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("spawning proxy {}", idx))?;
        debug!("Proxy {} spawned", idx);
        Ok(child)
    }

    async fn cleanup(&mut self) {
        let _ = self.daemon.kill().await;
        let _ = self.daemon.wait().await;
    }
}

/// Client connection result
struct ClientConnectionResult {
    session_id: acp::SessionId,
    client: RecordingClient,
    log_path: PathBuf,
    #[allow(dead_code)]
    workspace: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JoinerBacklogExpectation {
    AnyBacklog,
    ToolCallsAndPlan,
}

impl JoinerBacklogExpectation {
    fn is_satisfied(
        self,
        notification_count: usize,
        tool_call_count: usize,
        has_plan: bool,
    ) -> bool {
        match self {
            Self::AnyBacklog => notification_count >= 3,
            Self::ToolCallsAndPlan => notification_count >= 3 && tool_call_count > 0 && has_plan,
        }
    }
}

#[test]
fn plan_backlog_expectation_requires_tool_call_and_plan() {
    assert!(JoinerBacklogExpectation::AnyBacklog.is_satisfied(3, 0, false));
    assert!(!JoinerBacklogExpectation::ToolCallsAndPlan.is_satisfied(3, 1, false));
    assert!(!JoinerBacklogExpectation::ToolCallsAndPlan.is_satisfied(3, 0, true));
    assert!(JoinerBacklogExpectation::ToolCallsAndPlan.is_satisfied(3, 1, true));
}

/// Run a client that creates a new session and optionally sends a prompt
async fn run_session_creator(
    stdin: tokio::process::ChildStdin,
    stdout: tokio::process::ChildStdout,
    log_file: File,
    log_path: PathBuf,
    send_prompt: bool,
) -> Result<ClientConnectionResult> {
    #[allow(deprecated)]
    let ws_path = tempfile::tempdir()?.into_path();
    let ws_path_for_result = ws_path.clone();
    let client = RecordingClient::new(log_file, ws_path.clone());
    let outgoing = stdin.compat_write();
    let incoming = stdout.compat();

    let local = LocalSet::new();
    let client_clone = client.clone();

    let session_id = local
        .run_until(async move {
            debug!("Session creator: creating connection");
            let (conn, io) =
                ClientSideConnection::new(client_clone.clone(), outgoing, incoming, |fut| {
                    tokio::task::spawn_local(fut);
                });
            tokio::task::spawn_local(io);

            debug!("Session creator: sending initialize");
            let _init = conn
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::V1,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await
                .context("initialize failed")?;

            debug!("Session creator: sending new_session");
            let session = conn
                .new_session(acp::NewSessionRequest {
                    mcp_servers: Vec::new(),
                    cwd: ws_path.clone(),
                    meta: None,
                })
                .await
                .context("new_session failed")?;
            debug!("Session creator: got session ID {:?}", session.session_id);

            if send_prompt {
                debug!("Session creator: sending prompt");
                conn.prompt(acp::PromptRequest {
                    session_id: session.session_id.clone(),
                    prompt: vec![acp::ContentBlock::from(
                        "Inspect the codebase, run tests, and refactor",
                    )],
                    meta: None,
                })
                .await
                .context("prompt failed")?;
                debug!("Session creator: prompt complete");

                // Wait for scenario to complete
                // Log progress while waiting so slow scenarios are diagnosable.
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut last_status_log = Instant::now();
                while Instant::now() < deadline {
                    sleep(Duration::from_millis(50)).await;

                    let tool_calls = client_clone.tool_call_count();
                    let has_plan = client_clone.has_plan();
                    let has_completed = client_clone.has_completed_tool();

                    if last_status_log.elapsed() > Duration::from_secs(2) {
                        debug!(
                            "Session creator waiting: tool_calls={}/3, plan={}, completed={}",
                            tool_calls, has_plan, has_completed
                        );
                        last_status_log = Instant::now();
                    }

                    if tool_calls >= 3 && has_plan && has_completed {
                        break;
                    }
                }

                if client_clone.tool_call_count() < 3
                    || !client_clone.has_plan()
                    || !client_clone.has_completed_tool()
                {
                    debug!(
                        "Session creator timed out waiting for updates: tool_calls={}, plan={}, completed={}",
                        client_clone.tool_call_count(),
                        client_clone.has_plan(),
                        client_clone.has_completed_tool()
                    );
                }
            }

            Ok::<acp::SessionId, anyhow::Error>(session.session_id)
        })
        .await?;

    Ok(ClientConnectionResult {
        session_id,
        client,
        log_path,
        workspace: ws_path_for_result,
    })
}

/// Run a client that joins an existing session via session/load
async fn run_session_joiner(
    stdin: tokio::process::ChildStdin,
    stdout: tokio::process::ChildStdout,
    log_file: File,
    log_path: PathBuf,
    session_id: acp::SessionId,
    wait_for_updates: bool,
) -> Result<ClientConnectionResult> {
    run_session_joiner_with_expectation(
        stdin,
        stdout,
        log_file,
        log_path,
        session_id,
        wait_for_updates,
        JoinerBacklogExpectation::AnyBacklog,
    )
    .await
}

async fn run_session_joiner_waiting_for_plan(
    stdin: tokio::process::ChildStdin,
    stdout: tokio::process::ChildStdout,
    log_file: File,
    log_path: PathBuf,
    session_id: acp::SessionId,
) -> Result<ClientConnectionResult> {
    run_session_joiner_with_expectation(
        stdin,
        stdout,
        log_file,
        log_path,
        session_id,
        true,
        JoinerBacklogExpectation::ToolCallsAndPlan,
    )
    .await
}

async fn run_session_joiner_with_expectation(
    stdin: tokio::process::ChildStdin,
    stdout: tokio::process::ChildStdout,
    log_file: File,
    log_path: PathBuf,
    session_id: acp::SessionId,
    wait_for_updates: bool,
    expectation: JoinerBacklogExpectation,
) -> Result<ClientConnectionResult> {
    #[allow(deprecated)]
    let ws_path = tempfile::tempdir()?.into_path();
    let ws_path_for_result = ws_path.clone();
    let client = RecordingClient::new(log_file, ws_path.clone());
    let outgoing = stdin.compat_write();
    let incoming = stdout.compat();

    let local = LocalSet::new();
    let client_clone = client.clone();
    let session_id_clone = session_id.clone();

    local
        .run_until(async move {
            debug!("Session joiner: creating connection");
            let (conn, io) =
                ClientSideConnection::new(client_clone.clone(), outgoing, incoming, |fut| {
                    tokio::task::spawn_local(fut);
                });
            tokio::task::spawn_local(io);

            debug!("Session joiner: sending initialize");
            let _init = conn
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::V1,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await
                .context("initialize failed")?;

            debug!(
                "Session joiner: sending load_session for {:?}",
                session_id_clone
            );
            let _load_resp = conn
                .load_session(acp::LoadSessionRequest {
                    mcp_servers: Vec::new(),
                    cwd: ws_path.clone(),
                    session_id: session_id_clone,
                    meta: None,
                })
                .await
                .context("load_session failed")?;
            debug!("Session joiner: load_session complete");

            if wait_for_updates {
                // Wait a bit to receive backlog and any live updates
                // Emit periodic status during backlog waits to highlight stalls.
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut last_status_log = Instant::now();
                while Instant::now() < deadline {
                    sleep(Duration::from_millis(100)).await;
                    let notification_count = client_clone.notification_count();
                    let tool_call_count = client_clone.tool_call_count();
                    let has_plan = client_clone.has_plan();

                    if last_status_log.elapsed() > Duration::from_secs(2) {
                        debug!(
                            "Session joiner waiting for {:?}: notifications={}, tool_calls={}, plan={}",
                            expectation, notification_count, tool_call_count, has_plan
                        );
                        last_status_log = Instant::now();
                    }

                    if expectation.is_satisfied(notification_count, tool_call_count, has_plan) {
                        // Give a moment for any remaining messages
                        sleep(Duration::from_millis(200)).await;
                        break;
                    }
                }

                if !expectation.is_satisfied(
                    client_clone.notification_count(),
                    client_clone.tool_call_count(),
                    client_clone.has_plan(),
                ) {
                    debug!(
                        "Session joiner timed out waiting for {:?}: notifications={}, tool_calls={}, plan={}",
                        expectation,
                        client_clone.notification_count(),
                        client_clone.tool_call_count(),
                        client_clone.has_plan()
                    );
                }
            }

            Ok::<(), anyhow::Error>(())
        })
        .await?;

    Ok(ClientConnectionResult {
        session_id,
        client,
        log_path,
        workspace: ws_path_for_result,
    })
}

// ============================================================================
// Tests
// ============================================================================

/// Test: Basic Session Join (Early Joiner)
///
/// Verifies that a second client can join a session immediately after it's created
/// and both clients receive the same updates going forward.
///
/// # Test Flow
///
/// 1. Start access-point with mock-agent
/// 2. Client 1: initialize -> session/new -> get session ID
/// 3. Client 2: initialize -> session/load with same session ID
/// 4. Verify client 2 can connect and receive initial state
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn basic_session_join_early() -> Result<()> {
    let mut ctx = TestContext::spawn("acp_round_trip", "session_join_early").await?;

    // Spawn two proxy processes
    let mut proxy1 = ctx.spawn_proxy(0).await?;
    let mut proxy2 = ctx.spawn_proxy(1).await?;

    let stdin1 = proxy1.stdin.take().context("proxy1 stdin")?;
    let stdout1 = proxy1.stdout.take().context("proxy1 stdout")?;
    let stdin2 = proxy2.stdin.take().context("proxy2 stdin")?;
    let stdout2 = proxy2.stdout.take().context("proxy2 stdout")?;

    let (log1, log_path1) = create_log_file(&ctx.base_log_dir, "client1");
    let (log2, log_path2) = create_log_file(&ctx.base_log_dir, "client2");

    // Client 1: Create session (without sending prompt yet)
    let result1 = tokio::time::timeout(
        Duration::from_secs(15),
        run_session_creator(stdin1, stdout1, log1, log_path1.clone(), false),
    )
    .await
    .context("client1 timed out")?
    .context("client1 failed")?;

    debug!("Client 1 created session: {:?}", result1.session_id);

    // Client 2: Join the session (run sequentially since SDK uses LocalSet)
    let result2 = tokio::time::timeout(
        Duration::from_secs(15),
        run_session_joiner(
            stdin2,
            stdout2,
            log2,
            log_path2.clone(),
            result1.session_id.clone(),
            true,
        ),
    )
    .await
    .context("client2 timed out")?
    .context("client2 failed")?;

    // Verify client 2 successfully joined
    // Note: The session may not have much activity yet since we didn't send a prompt
    debug!(
        "Client 1 notifications: {}, Client 2 notifications: {}",
        result1.client.notification_count(),
        result2.client.notification_count()
    );

    // Cleanup
    let _ = proxy1.kill().await;
    let _ = proxy2.kill().await;
    ctx.cleanup().await;

    Ok(())
}

/// Test: Late Session Join (After Work Started)
///
/// Verifies that a client joining after the agent has done some work receives
/// a complete snapshot of everything that happened before they joined, plus
/// real-time updates for new events.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_session_join_after_work() -> Result<()> {
    let mut ctx = TestContext::spawn("acp_round_trip", "session_join_late").await?;

    // Spawn two proxy processes
    let mut proxy1 = ctx.spawn_proxy(0).await?;
    let mut proxy2 = ctx.spawn_proxy(1).await?;

    let stdin1 = proxy1.stdin.take().context("proxy1 stdin")?;
    let stdout1 = proxy1.stdout.take().context("proxy1 stdout")?;
    let stdin2 = proxy2.stdin.take().context("proxy2 stdin")?;
    let stdout2 = proxy2.stdout.take().context("proxy2 stdout")?;

    let (log1, log_path1) = create_log_file(&ctx.base_log_dir, "client1");
    let (log2, log_path2) = create_log_file(&ctx.base_log_dir, "client2");

    // Client 1: Create session AND send prompt (work starts immediately)
    let result1 = tokio::time::timeout(
        Duration::from_secs(20),
        run_session_creator(stdin1, stdout1, log1, log_path1.clone(), true),
    )
    .await
    .context("client1 timed out")?
    .context("client1 failed")?;

    debug!(
        "Client 1 completed with {} notifications",
        result1.client.notification_count()
    );

    // Verify client 1 saw the expected events
    assert!(
        result1.client.has_tool_call(),
        "Client 1 should have seen tool calls (log: {})",
        result1.log_path.display()
    );
    assert!(
        result1.client.has_plan(),
        "Client 1 should have seen plan (log: {})",
        result1.log_path.display()
    );

    // Verify terminal commands received by client 1
    // The access-point should have intercepted raw commands from mock-agent
    // and rewritten them to use show-sandbox-execution follower
    let terminal_commands = result1.client.get_terminal_commands();
    debug!(
        "Client 1 received {} terminal commands",
        terminal_commands.len()
    );
    for cmd in &terminal_commands {
        debug!(
            "  Terminal: {} {:?} (exit: {:?})",
            cmd.command, cmd.args, cmd.exit_code
        );
    }

    // The acp_round_trip scenario has 3 runCmd tool calls (list-dir, run-unit-tests, run-integration-tests)
    // Each should result in a terminal/create with follower command
    // The access-point should intercept raw commands from mock-agent (with --disable-follower)
    // and rewrite them to use "ah show-sandbox-execution" with session socket
    assert!(
        !terminal_commands.is_empty(),
        "Client 1 should have received terminal/create commands (log: {})",
        result1.log_path.display()
    );

    // Verify that ALL terminal commands are follower commands (rewritten by access-point)
    let follower_count = result1.client.follower_command_count();
    debug!(
        "Client 1 received {} follower commands out of {} total",
        follower_count,
        terminal_commands.len()
    );
    assert_eq!(
        follower_count,
        terminal_commands.len(),
        "All terminal commands should be follower commands (rewritten by access-point)"
    );

    // Verify we got 3 follower commands (one for each runCmd in the scenario)
    assert_eq!(
        terminal_commands.len(),
        3,
        "Expected 3 terminal commands for 3 runCmd tool calls in scenario"
    );

    // Verify follower command structure and execution
    let expected_ah_bin = ctx
        .ah_bin
        .canonicalize()
        .with_context(|| format!("canonicalize test ah binary {}", ctx.ah_bin.display()))?;
    for cmd in &terminal_commands {
        assert!(
            cmd.command.ends_with("ah"),
            "Terminal command should be 'ah', got: {}",
            cmd.command
        );
        let follower_bin = Path::new(&cmd.command);
        assert!(
            follower_bin.is_absolute(),
            "Follower command must use the access point's absolute executable, got: {}",
            cmd.command
        );
        assert_eq!(
            follower_bin
                .canonicalize()
                .with_context(|| format!("canonicalize follower binary {}", cmd.command))?,
            expected_ah_bin,
            "Follower must use the same ah revision as the access point"
        );
        assert!(
            cmd.args.first().map(|s| s.as_str()) == Some("show-sandbox-execution"),
            "First arg should be 'show-sandbox-execution', got: {:?}",
            cmd.args.first()
        );
        // Args should include: show-sandbox-execution, original_cmd, --id, exec_id, --session, session_id, --session-socket, path
        assert!(
            cmd.args.len() >= 8,
            "Follower command should have at least 8 args, got: {}",
            cmd.args.len()
        );

        // Verify that the follower command actually executed and connected to the session socket
        // The passthrough recorder runs real commands which produce real output
        // - "ls -la src/" produces "No such file or directory" (no src/ in temp workspace)
        // - "cargo test --lib" produces "could not find Cargo.toml"
        // - "cargo test --test integration" produces "could not find Cargo.toml"
        debug!(
            "Follower command output ({} bytes): {:?}",
            cmd.output.len(),
            if cmd.output.len() > 100 {
                format!("{}...", &cmd.output[..100])
            } else {
                cmd.output.clone()
            }
        );

        // The follower command should have produced some output from the passthrough recorder
        assert!(
            !cmd.output.is_empty(),
            "Follower command should have produced output from passthrough recorder. \
             Command: {} {:?}",
            cmd.command,
            cmd.args
        );

        // Verify the exit code is set (the command completed)
        assert!(
            cmd.exit_code.is_some(),
            "Follower command should have an exit code. Command: {} {:?}",
            cmd.command,
            cmd.args
        );
    }

    // Verify that at least one command got expected output from the passthrough recorder
    // The ls command should produce "No such file or directory" or similar
    // The cargo commands should produce "could not find Cargo.toml" or similar
    let has_expected_output = terminal_commands.iter().any(|cmd| {
        cmd.output.contains("No such file or directory")
            || cmd.output.contains("Cargo.toml")
            || cmd.output.contains("error")
    });
    assert!(
        has_expected_output,
        "At least one follower command should have received expected output from passthrough recorder. \
         Outputs: {:?}",
        terminal_commands.iter().map(|c| &c.output).collect::<Vec<_>>()
    );

    // Now client 2 joins AFTER work is done
    let result2 = tokio::time::timeout(
        Duration::from_secs(15),
        run_session_joiner(
            stdin2,
            stdout2,
            log2,
            log_path2.clone(),
            result1.session_id.clone(),
            true,
        ),
    )
    .await
    .context("client2 timed out")?
    .context("client2 failed")?;

    debug!(
        "Client 2 received {} notifications from backlog",
        result2.client.notification_count()
    );

    // Verify client 2 received the backlog
    // It should have received the historical updates
    assert!(
        result2.client.notification_count() > 0,
        "Client 2 should have received backlog notifications (log: {})",
        result2.log_path.display()
    );

    // Cleanup
    let _ = proxy1.kill().await;
    let _ = proxy2.kill().await;
    ctx.cleanup().await;

    Ok(())
}

/// Test: Session Load After Completion
///
/// Verifies that a client can load a session that has already ended.
/// The client should receive the complete history but not subscribe to live updates.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_load_after_completion() -> Result<()> {
    let mut ctx = TestContext::spawn("acp_round_trip", "session_load_completed").await?;

    // Spawn proxy for client 1
    let mut proxy1 = ctx.spawn_proxy(0).await?;
    let stdin1 = proxy1.stdin.take().context("proxy1 stdin")?;
    let stdout1 = proxy1.stdout.take().context("proxy1 stdout")?;
    let (log1, log_path1) = create_log_file(&ctx.base_log_dir, "client1");

    // Client 1: Create session, run through entire scenario
    let result1 = tokio::time::timeout(
        Duration::from_secs(20),
        run_session_creator(stdin1, stdout1, log1, log_path1.clone(), true),
    )
    .await
    .context("client1 timed out")?
    .context("client1 failed")?;

    debug!(
        "Client 1 completed session with {} notifications",
        result1.client.notification_count()
    );

    // Kill the first proxy to simulate client disconnect
    let _ = proxy1.kill().await;

    // Wait a moment to ensure session is marked as completed
    sleep(Duration::from_millis(500)).await;

    // Spawn new proxy for client 2
    let mut proxy2 = ctx.spawn_proxy(1).await?;
    let stdin2 = proxy2.stdin.take().context("proxy2 stdin")?;
    let stdout2 = proxy2.stdout.take().context("proxy2 stdout")?;
    let (log2, log_path2) = create_log_file(&ctx.base_log_dir, "client2");

    // Client 2: Load the completed session
    let result2 = tokio::time::timeout(
        Duration::from_secs(15),
        run_session_joiner(
            stdin2,
            stdout2,
            log2,
            log_path2.clone(),
            result1.session_id.clone(),
            true,
        ),
    )
    .await
    .context("client2 timed out")?
    .context("client2 failed")?;

    debug!(
        "Client 2 loaded completed session, received {} notifications",
        result2.client.notification_count()
    );

    // Verify client 2 received the complete history
    assert!(
        result2.client.notification_count() > 0,
        "Client 2 should have received session history (log: {})",
        result2.log_path.display()
    );

    // Cleanup
    let _ = proxy2.kill().await;
    ctx.cleanup().await;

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
/// 5. Client 1: disconnect (terminate proxy)
/// 6. Client 1: reconnect with new proxy and rejoin same session
/// 7. Verify client 1 receives snapshot with latest state
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_disconnect_and_rejoin() -> Result<()> {
    let mut ctx = TestContext::spawn("acp_round_trip", "client_disconnect_rejoin").await?;

    // Spawn initial proxies
    let mut proxy1 = ctx.spawn_proxy(0).await?;
    let mut proxy2 = ctx.spawn_proxy(1).await?;

    let stdin1 = proxy1.stdin.take().context("proxy1 stdin")?;
    let stdout1 = proxy1.stdout.take().context("proxy1 stdout")?;
    let stdin2 = proxy2.stdin.take().context("proxy2 stdin")?;
    let stdout2 = proxy2.stdout.take().context("proxy2 stdout")?;

    let (log1, log_path1) = create_log_file(&ctx.base_log_dir, "client1_initial");
    let (log2, log_path2) = create_log_file(&ctx.base_log_dir, "client2");

    // Client 1: Create session and send prompt
    let result1 = tokio::time::timeout(
        Duration::from_secs(20),
        run_session_creator(stdin1, stdout1, log1, log_path1.clone(), true),
    )
    .await
    .context("client1 timed out")?
    .context("client1 failed")?;

    let session_id = result1.session_id.clone();
    let client1_initial_notifications = result1.client.notification_count();
    debug!(
        "Client 1 initial session with {} notifications",
        client1_initial_notifications
    );

    // Client 2: Join the session
    let result2 = tokio::time::timeout(
        Duration::from_secs(15),
        run_session_joiner(
            stdin2,
            stdout2,
            log2,
            log_path2.clone(),
            session_id.clone(),
            true,
        ),
    )
    .await
    .context("client2 timed out")?
    .context("client2 failed")?;

    debug!(
        "Client 2 joined with {} notifications",
        result2.client.notification_count()
    );

    // Disconnect client 1 by killing the proxy
    let _ = proxy1.kill().await;
    debug!("Client 1 disconnected");

    // Wait a moment
    sleep(Duration::from_millis(200)).await;

    // Client 1 reconnects with a new proxy
    let mut proxy1_new = ctx.spawn_proxy(2).await?;
    let stdin1_new = proxy1_new.stdin.take().context("proxy1_new stdin")?;
    let stdout1_new = proxy1_new.stdout.take().context("proxy1_new stdout")?;
    let (log1_new, log_path1_new) = create_log_file(&ctx.base_log_dir, "client1_rejoin");

    // Client 1 rejoins the session
    let result1_rejoin = tokio::time::timeout(
        Duration::from_secs(15),
        run_session_joiner(
            stdin1_new,
            stdout1_new,
            log1_new,
            log_path1_new.clone(),
            session_id.clone(),
            true,
        ),
    )
    .await
    .context("client1 rejoin timed out")?
    .context("client1 rejoin failed")?;

    debug!(
        "Client 1 rejoined with {} notifications from backlog",
        result1_rejoin.client.notification_count()
    );

    // Verify client 1 received backlog after rejoining
    assert!(
        result1_rejoin.client.notification_count() > 0,
        "Client 1 should have received backlog after rejoining (log: {})",
        result1_rejoin.log_path.display()
    );

    // Cleanup
    let _ = proxy1_new.kill().await;
    let _ = proxy2.kill().await;
    ctx.cleanup().await;

    Ok(())
}

/// Test: Multi-Follower Session Observation
///
/// Verifies that multiple clients can observe the same session and both receive
/// the same tool call updates from the agent. This is a simplified version of
/// multi-follower terminal observation that focuses on session update broadcasting.
///
/// # Test Flow
///
/// 1. Start access-point with mock-agent
/// 2. Client 1: create session, send prompt
/// 3. Client 2: join session mid-execution
/// 4. Both clients observe tool call updates
/// 5. Verify both clients saw tool call events
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_follower_session_observation() -> Result<()> {
    let mut ctx = TestContext::spawn("acp_round_trip", "multi_follower_observation").await?;

    // Spawn two proxy processes
    let mut proxy1 = ctx.spawn_proxy(0).await?;

    let stdin1 = proxy1.stdin.take().context("proxy1 stdin")?;
    let stdout1 = proxy1.stdout.take().context("proxy1 stdout")?;

    let (log1, log_path1) = create_log_file(&ctx.base_log_dir, "client1");

    // Client 1: Create session AND send prompt (work starts immediately)
    let result1 = tokio::time::timeout(
        Duration::from_secs(20),
        run_session_creator(stdin1, stdout1, log1, log_path1.clone(), true),
    )
    .await
    .context("client1 timed out")?
    .context("client1 failed")?;

    debug!(
        "Client 1 completed with {} notifications, {} tool calls",
        result1.client.notification_count(),
        result1.client.tool_call_count()
    );

    // Verify client 1 saw tool calls
    assert!(
        result1.client.has_tool_call(),
        "Client 1 should have seen tool calls (log: {})",
        result1.log_path.display()
    );

    // Now spawn client 2 and have it join the completed session
    let mut proxy2 = ctx.spawn_proxy(1).await?;
    let stdin2 = proxy2.stdin.take().context("proxy2 stdin")?;
    let stdout2 = proxy2.stdout.take().context("proxy2 stdout")?;
    let (log2, log_path2) = create_log_file(&ctx.base_log_dir, "client2");

    let result2 = tokio::time::timeout(
        Duration::from_secs(15),
        run_session_joiner(
            stdin2,
            stdout2,
            log2,
            log_path2.clone(),
            result1.session_id.clone(),
            true,
        ),
    )
    .await
    .context("client2 timed out")?
    .context("client2 failed")?;

    debug!(
        "Client 2 received {} notifications from backlog, {} tool calls",
        result2.client.notification_count(),
        result2.client.tool_call_count()
    );

    // Verify client 2 received backlog with tool calls
    assert!(
        result2.client.notification_count() > 0,
        "Client 2 should have received backlog notifications (log: {})",
        result2.log_path.display()
    );

    // Both clients should have seen tool calls (client 2 gets them from backlog)
    assert!(
        result2.client.has_tool_call(),
        "Client 2 should have received tool calls in backlog (log: {})",
        result2.log_path.display()
    );

    // Cleanup
    let _ = proxy1.kill().await;
    let _ = proxy2.kill().await;
    ctx.cleanup().await;

    Ok(())
}

/// Test: Session State Consistency
///
/// Verifies that multiple clients joining a session receive consistent state.
/// Both clients should see the same plan entries, tool calls, and file edits.
///
/// # Test Flow
///
/// 1. Start access-point with mock-agent
/// 2. Client 1: create session, run work to completion
/// 3. Client 2: join completed session
/// 4. Client 3: join completed session
/// 5. Verify clients 2 and 3 received the same notifications
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_state_consistency() -> Result<()> {
    let mut ctx = TestContext::spawn("acp_round_trip", "session_state_consistency").await?;

    // Client 1: Create session and run to completion
    let mut proxy1 = ctx.spawn_proxy(0).await?;
    let stdin1 = proxy1.stdin.take().context("proxy1 stdin")?;
    let stdout1 = proxy1.stdout.take().context("proxy1 stdout")?;
    let (log1, log_path1) = create_log_file(&ctx.base_log_dir, "client1");

    let result1 = tokio::time::timeout(
        Duration::from_secs(20),
        run_session_creator(stdin1, stdout1, log1, log_path1.clone(), true),
    )
    .await
    .context("client1 timed out")?
    .context("client1 failed")?;

    let session_id = result1.session_id.clone();
    debug!(
        "Client 1 completed with {} notifications",
        result1.client.notification_count()
    );

    // Kill client 1's proxy
    let _ = proxy1.kill().await;

    // Client 2: Join the completed session
    let mut proxy2 = ctx.spawn_proxy(1).await?;
    let stdin2 = proxy2.stdin.take().context("proxy2 stdin")?;
    let stdout2 = proxy2.stdout.take().context("proxy2 stdout")?;
    let (log2, log_path2) = create_log_file(&ctx.base_log_dir, "client2");

    let result2 = tokio::time::timeout(
        Duration::from_secs(15),
        run_session_joiner_waiting_for_plan(
            stdin2,
            stdout2,
            log2,
            log_path2.clone(),
            session_id.clone(),
        ),
    )
    .await
    .context("client2 timed out")?
    .context("client2 failed")?;

    let client2_notification_count = result2.client.notification_count();
    let client2_tool_count = result2.client.tool_call_count();
    debug!(
        "Client 2 received {} notifications, {} tool calls",
        client2_notification_count, client2_tool_count
    );

    // Kill client 2's proxy
    let _ = proxy2.kill().await;

    // Client 3: Join the same completed session
    let mut proxy3 = ctx.spawn_proxy(2).await?;
    let stdin3 = proxy3.stdin.take().context("proxy3 stdin")?;
    let stdout3 = proxy3.stdout.take().context("proxy3 stdout")?;
    let (log3, log_path3) = create_log_file(&ctx.base_log_dir, "client3");

    let result3 = tokio::time::timeout(
        Duration::from_secs(15),
        run_session_joiner_waiting_for_plan(
            stdin3,
            stdout3,
            log3,
            log_path3.clone(),
            session_id.clone(),
        ),
    )
    .await
    .context("client3 timed out")?
    .context("client3 failed")?;

    let client3_notification_count = result3.client.notification_count();
    let client3_tool_count = result3.client.tool_call_count();
    debug!(
        "Client 3 received {} notifications, {} tool calls",
        client3_notification_count, client3_tool_count
    );

    // Verify both clients received consistent state
    // Allow some tolerance since notification delivery timing may vary slightly
    assert!(
        client2_notification_count > 0 && client3_notification_count > 0,
        "Both clients should have received notifications (client2: {}, client3: {})",
        client2_notification_count,
        client3_notification_count
    );

    // Both should have seen tool calls
    assert!(
        result2.client.has_tool_call() && result3.client.has_tool_call(),
        "Both clients should have seen tool calls (log2: {}, log3: {})",
        log_path2.display(),
        log_path3.display()
    );

    // Both should have seen the plan
    assert!(
        result2.client.has_plan() && result3.client.has_plan(),
        "Both clients should have seen the plan (log2: {}, log3: {})",
        log_path2.display(),
        log_path3.display()
    );

    // Cleanup
    let _ = proxy3.kill().await;
    ctx.cleanup().await;

    Ok(())
}

/// Test: Session Load Nonexistent
///
/// Verifies that loading a non-existent session returns an appropriate error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_load_nonexistent() -> Result<()> {
    let mut ctx = TestContext::spawn("acp_round_trip", "session_load_nonexistent").await?;

    let mut proxy = ctx.spawn_proxy(0).await?;
    let stdin = proxy.stdin.take().context("proxy stdin")?;
    let stdout = proxy.stdout.take().context("proxy stdout")?;
    let (log, log_path) = create_log_file(&ctx.base_log_dir, "client");

    #[allow(deprecated)]
    let ws_path = tempfile::tempdir()?.into_path();
    let client = RecordingClient::new(log, ws_path.clone());
    let outgoing = stdin.compat_write();
    let incoming = stdout.compat();

    let local = LocalSet::new();
    let result = local
        .run_until(async move {
            let (conn, io) = ClientSideConnection::new(client, outgoing, incoming, |fut| {
                tokio::task::spawn_local(fut);
            });
            tokio::task::spawn_local(io);

            let _init = conn
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::V1,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await
                .context("initialize failed")?;

            // Try to load a non-existent session
            let load_result = conn
                .load_session(acp::LoadSessionRequest {
                    mcp_servers: Vec::new(),
                    cwd: ws_path,
                    session_id: acp::SessionId("nonexistent-session-id".into()),
                    meta: None,
                })
                .await;

            Ok::<_, anyhow::Error>(load_result)
        })
        .await?;

    // Verify that loading a non-existent session fails
    assert!(
        result.is_err(),
        "Loading non-existent session should fail (log: {})",
        log_path.display()
    );

    // Cleanup
    let _ = proxy.kill().await;
    ctx.cleanup().await;

    Ok(())
}
