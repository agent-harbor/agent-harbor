// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal ACP access-point that forwards each incoming ACP connection on a
//! Unix-domain socket to a freshly spawned ACP-capable agent process.
//! The agent command can be supplied multiple times via `--acp-agent-cmd`.
//! When `--acp-standard-agents` is enabled (default), the access point will
//! auto-discover well-known ACP agents (`opencode`, `goose`) and add them to
//! the launch list if found on PATH.
//!
//! Usage example:
//! `ah agent access-point --acp-uds /tmp/ah-acp.sock --acp-standard-agents false --acp-agent-cmd "mock-agent --scenario /tmp/foo.yaml"`

#![cfg(unix)]

use ah_acp_bridge::{default_uds_path, ensure_uds_parent};
use ah_domain_types::AcpLaunchCommand;
use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};
use ah_rest_server::acp::recorder::follower_command;
use anyhow::{Context, Result, bail};
use clap::Args;
use futures_util::{SinkExt, future::try_join};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::Arc,
};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::{
    net::UnixListener,
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Mutex, RwLock, broadcast},
    time::{Duration, Instant},
};
use tokio_stream::StreamExt;
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec};
use tracing::{debug, error, info, warn};

use crate::sandbox::prepare_workspace_with_fallback;
use crate::tui::FsSnapshotsType;

/// Type alias for pending request tracking: maps internal UUID to (original_request_id, response channel)
type PendingRequests = HashMap<String, (serde_json::Value, tokio::sync::oneshot::Sender<String>)>;

/// State of an agent session in its lifecycle
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionState {
    /// Agent is active and processing requests
    Active,
    /// Agent is waiting for user input (e.g., permission request response)
    WaitingForInput,
    /// Agent has completed successfully (exit code 0)
    Completed,
    /// Agent has failed (non-zero exit code or crash)
    Failed,
}

/// A shared agent process that can handle multiple sessions
///
/// ACP agents like opencode/goose are designed to manage multiple sessions
/// within a single process. This structure represents one agent process instance.
struct AgentProcess {
    /// Agent descriptor (for identification)
    agent: AgentDescriptor,

    /// Agent process handle
    process: Arc<Mutex<Child>>,

    /// Writer to agent stdin (shared among all sessions on this agent)
    stdin_writer: Arc<Mutex<FramedWrite<ChildStdin, LinesCodec>>>,

    /// Set of active session IDs handled by this agent
    active_sessions: Arc<RwLock<HashSet<String>>>,

    /// Last activity timestamp (any message from any session)
    last_activity: Arc<Mutex<Instant>>,

    /// Channel for notifying when agent process exits
    exit_notifier: tokio::sync::broadcast::Sender<()>,

    /// Pending request responses (for routing responses before sessionId is established)
    /// Maps internal UUID to (original_request_id, oneshot sender)
    /// We use UUIDs to avoid collisions when multiple connections send requests with the same ID
    pending_requests: Arc<Mutex<PendingRequests>>,

    /// Request ID to session ID mappings for routing responses without sessionId
    /// Maps internal request UUID to session ID for response routing
    request_to_session: Arc<Mutex<HashMap<String, String>>>,
}

impl AgentProcess {
    /// Create a new agent process wrapper with separated stdin/stdout
    ///
    /// Note: This doesn't spawn the reader task yet. Call spawn_message_router after creation.
    fn new(
        agent: AgentDescriptor,
        process: Child,
        stdin_writer: FramedWrite<ChildStdin, LinesCodec>,
    ) -> Self {
        let (exit_tx, _) = tokio::sync::broadcast::channel(16);

        Self {
            agent,
            process: Arc::new(Mutex::new(process)),
            stdin_writer: Arc::new(Mutex::new(stdin_writer)),
            active_sessions: Arc::new(RwLock::new(HashSet::new())),
            last_activity: Arc::new(Mutex::new(Instant::now())),
            exit_notifier: exit_tx,
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            request_to_session: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Register a pending request that expects a response
    /// Returns a unique internal request ID (UUID) to use for this request
    async fn register_pending_request(
        &self,
        original_request_id: serde_json::Value,
        tx: tokio::sync::oneshot::Sender<String>,
    ) -> String {
        let internal_id = uuid::Uuid::new_v4().to_string();
        let mut pending = self.pending_requests.lock().await;
        pending.insert(internal_id.clone(), (original_request_id, tx));
        internal_id
    }

    /// Try to complete a pending request with a response
    /// If found, restores the original request ID in the response and sends it through the channel
    /// Returns true if a pending request was found and completed
    async fn try_complete_pending_request(
        &self,
        internal_id: &serde_json::Value,
        response_line: String,
    ) -> bool {
        let Some(internal_id_str) = internal_id.as_str() else {
            return false;
        };

        let mut pending = self.pending_requests.lock().await;
        let Some((original_request_id, tx)) = pending.remove(internal_id_str) else {
            return false;
        };

        // Restore the original request ID in the response
        if let Ok(mut response_val) = serde_json::from_str::<Value>(&response_line) {
            if let Some(obj) = response_val.as_object_mut() {
                obj.insert("id".to_string(), original_request_id);
                let modified_response =
                    serde_json::to_string(&response_val).unwrap_or(response_line);
                let _ = tx.send(modified_response);
                return true;
            }
        }

        // Fallback: send original response if JSON parsing fails
        let _ = tx.send(response_line);
        true
    }

    /// Register a request ID to session ID mapping for response routing
    async fn register_request_session(&self, request_id: String, session_id: String) {
        let mut mappings = self.request_to_session.lock().await;
        mappings.insert(request_id, session_id);
    }

    /// Look up and remove a session ID by request ID
    /// Returns the session ID if found
    async fn take_request_session(&self, request_id: &str) -> Option<String> {
        let mut mappings = self.request_to_session.lock().await;
        mappings.remove(request_id)
    }

    async fn add_session(&self, session_id: String) {
        let mut sessions = self.active_sessions.write().await;
        sessions.insert(session_id);
    }

    async fn remove_session(&self, session_id: &str) {
        let mut sessions = self.active_sessions.write().await;
        sessions.remove(session_id);
    }

    #[allow(dead_code)]
    async fn session_count(&self) -> usize {
        self.active_sessions.read().await.len()
    }

    async fn update_activity(&self) {
        *self.last_activity.lock().await = Instant::now();
    }

    /// Send a message to the agent process
    async fn send_message(&self, message: String) -> Result<()> {
        let mut writer = self.stdin_writer.lock().await;
        writer.send(message).await.context("send message to agent")?;
        self.update_activity().await;
        Ok(())
    }
}

/// Pool of shared agent processes
///
/// Manages agent process instances, allowing multiple sessions to share
/// the same agent process. Each agent binary (e.g., opencode, goose) has
/// at most one running process at a time.
#[derive(Clone)]
struct AgentProcessPool {
    /// Map of agent prefix to shared process
    processes: Arc<RwLock<HashMap<String, Arc<AgentProcess>>>>,

    /// Idle timeout for agent processes with no active sessions
    #[allow(dead_code)]
    idle_timeout: Duration,
}

impl AgentProcessPool {
    fn new(idle_timeout: Duration) -> Self {
        Self {
            processes: Arc::new(RwLock::new(HashMap::new())),
            idle_timeout,
        }
    }

    /// Get or spawn an agent process for the given agent descriptor
    ///
    /// This method ensures only one process per agent binary is running.
    /// The session_registry is used for message routing.
    async fn get_or_spawn(
        &self,
        agent: &AgentDescriptor,
        init_params: &Value,
        session_registry: &SessionRegistry,
    ) -> Result<Arc<AgentProcess>> {
        let prefix = &agent.prefix;

        // Check if agent already exists in pool
        {
            let processes = self.processes.read().await;
            if let Some(agent_proc) = processes.get(prefix) {
                debug!(prefix = %prefix, "reusing existing agent process from pool");
                return Ok(agent_proc.clone());
            }
        }

        // Spawn new agent process
        info!(prefix = %prefix, "spawning new agent process");
        let mut process = spawn_agent_process(agent)?;

        // Separate stdin/stdout from process
        let stdout = process.stdout.take().context("agent stdout")?;
        let stdin = process.stdin.take().context("agent stdin")?;
        let mut stdin_writer = FramedWrite::new(stdin, LinesCodec::new());

        // Send initialize to the new agent
        let upstream_init = json!({
            "jsonrpc": "2.0",
            "id": 99999,
            "method": "initialize",
            "params": init_params,
        });
        stdin_writer
            .send(upstream_init.to_string())
            .await
            .context("send initialize to agent")?;

        // Read and discard initialize response
        let mut stdout_reader = FramedRead::new(stdout, LinesCodec::new());
        if let Some(response) = stdout_reader.next().await {
            match response {
                Ok(line) => {
                    debug!(prefix = %prefix, "agent initialized: {}", line);
                }
                Err(err) => {
                    bail!("failed to read initialize response: {}", err);
                }
            }
        } else {
            bail!("agent process closed before sending initialize response");
        }

        // Create AgentProcess with the separated stdin_writer
        let agent_process = Arc::new(AgentProcess::new(agent.clone(), process, stdin_writer));

        // Spawn message router task for this agent
        spawn_agent_message_router(
            agent_process.clone(),
            stdout_reader,
            session_registry.clone(),
        );

        // Register in pool so subsequent sessions can reuse this agent
        {
            let mut processes = self.processes.write().await;
            processes.insert(prefix.clone(), agent_process.clone());
        }

        Ok(agent_process)
    }

    #[allow(dead_code)]
    async fn remove(&self, prefix: &str) -> Option<Arc<AgentProcess>> {
        let mut processes = self.processes.write().await;
        processes.remove(prefix)
    }
}

/// Spawns a background task that routes agent messages to the appropriate sessions
///
/// This task reads all messages from the shared agent process stdout and demultiplexes
/// them by sessionId, forwarding each message to the correct session's broadcast channel.
/// It also tracks session state transitions based on message content.
fn spawn_agent_message_router(
    agent_process: Arc<AgentProcess>,
    mut agent_reader: FramedRead<ChildStdout, LinesCodec>,
    session_registry: SessionRegistry,
) {
    tokio::spawn(async move {
        let agent_name = &agent_process.agent.agent_name;
        let agent_prefix = &agent_process.agent.prefix;

        while let Some(line_result) = agent_reader.next().await {
            let line = match line_result {
                Ok(line) => line,
                Err(err) => {
                    error!(agent = ?agent_name, prefix = %agent_prefix, "error reading from agent: {}", err);
                    break;
                }
            };

            // Update agent activity timestamp
            agent_process.update_activity().await;

            // Parse message
            let val: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => {
                    warn!(agent = ?agent_name, prefix = %agent_prefix, "received non-JSON message from agent: {}", line);
                    continue;
                }
            };

            // Check if this is a response to a pending request (has "id" but no "method")
            // These are responses to requests like session/new before sessionId is established
            if let Some(response_id) = val.get("id") {
                if val.get("method").is_none() {
                    // This is a response, not a request/notification
                    if agent_process.try_complete_pending_request(response_id, line.clone()).await {
                        // Successfully routed to pending request handler (with ID translation)
                        continue;
                    }
                    // Otherwise fall through to sessionId-based routing
                }
            }

            // Extract sessionId from message (check both params and result)
            // Notifications/requests have sessionId in params
            // Responses have sessionId in result
            let session_id_from_message = val
                .get("params")
                .and_then(|p| p.get("sessionId"))
                .and_then(|s| s.as_str())
                .or_else(|| {
                    val.get("result").and_then(|r| r.get("sessionId")).and_then(|s| s.as_str())
                })
                .map(|s| s.to_string());

            // If no sessionId in message, try to look up by request ID (for responses)
            let session_id: String = if let Some(sid) = session_id_from_message {
                sid
            } else if let Some(response_id) = val.get("id").and_then(|id| id.as_str()) {
                // This is a response without sessionId - look up session by request ID
                if let Some(sid) = agent_process.take_request_session(response_id).await {
                    debug!(
                        agent = ?agent_name,
                        prefix = %agent_prefix,
                        request_id = %response_id,
                        session_id = %sid,
                        "routed response by request ID"
                    );
                    sid
                } else {
                    debug!(agent = ?agent_name, prefix = %agent_prefix, "message without sessionId and unknown request ID: {}", line);
                    continue;
                }
            } else {
                debug!(agent = ?agent_name, prefix = %agent_prefix, "message without sessionId: {}", line);
                continue;
            };

            // Look up session in registry
            // First try with the sessionId as-is
            let mut session_entry = session_registry.get(&session_id).await;

            // If not found, the agent might be using its original sessionId
            // Search ONLY this agent's sessions for one with matching agent_session_id
            if session_entry.is_none() {
                let active_sessions = agent_process.active_sessions.read().await;
                for our_session_id in active_sessions.iter() {
                    if let Some(potential_session) = session_registry.get(our_session_id).await {
                        if let Some(ref agent_sid) = potential_session.agent_session_id {
                            if *agent_sid == session_id {
                                session_entry = Some(potential_session);
                                break;
                            }
                        }
                    }
                }
            }

            let session_entry = match session_entry {
                Some(entry) => entry,
                None => {
                    warn!(
                        agent = ?agent_name,
                        prefix = %agent_prefix,
                        session_id = %session_id,
                        "message for unknown session"
                    );
                    continue;
                }
            };

            // Track state changes based on message content
            let method = val.get("method").and_then(|m| m.as_str()).map(|s| s.to_string());
            let is_terminal_create = method.as_deref() == Some("terminal/create");
            let is_permission_request = method.as_deref() == Some("session/request_permission");

            if is_terminal_create {
                debug!(
                    session_id = %session_id,
                    workspace = ?session_entry.workspace_dir,
                    socket_dir = ?session_entry.session_socket_dir,
                    "Received terminal/create for session"
                );
            }

            if is_permission_request {
                session_entry.set_state(SessionState::WaitingForInput).await;
            } else if let Some(update) = val.get("params").and_then(|p| p.get("update")) {
                if session_entry.get_state().await == SessionState::WaitingForInput {
                    if let Some(session_update) =
                        update.get("sessionUpdate").and_then(|s| s.as_str())
                    {
                        if session_update == "tool_call_update" {
                            session_entry.set_state(SessionState::Active).await;
                        }
                    }
                }
            }

            // Intercept terminal/create requests: execute command via passthrough recorder
            // and rewrite the request to use show-sandbox-execution follower command
            let mut val = val; // Make mutable for potential rewriting
            let mut terminal_create_rewritten = false;
            if is_terminal_create {
                if let Some(params) = val.get("params") {
                    // Extract command and args from the terminal/create request
                    let command = params.get("command").and_then(|c| c.as_str()).unwrap_or("");
                    let args: Vec<String> = params
                        .get("args")
                        .and_then(|a| a.as_array())
                        .map(|arr| {
                            arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()
                        })
                        .unwrap_or_default();

                    // Build full command string for display
                    let full_command = if args.is_empty() {
                        command.to_string()
                    } else {
                        format!("{} {}", command, args.join(" "))
                    };

                    // Generate execution ID
                    let execution_id = uuid::Uuid::new_v4().to_string();

                    // Create session socket path with shortened execution_id to stay under
                    // Unix socket path limit (104 chars on macOS)
                    let short_exec_id = &execution_id[..8.min(execution_id.len())];
                    let session_socket_path = session_entry
                        .session_socket_dir
                        .as_ref()
                        .map(|dir| dir.join(format!("{}.sock", short_exec_id)));

                    // Extract working directory from request or use session workspace
                    let cwd = params
                        .get("cwd")
                        .and_then(|c| c.as_str())
                        .map(PathBuf::from)
                        .or_else(|| session_entry.workspace_dir.clone());

                    // Start passthrough recorder if we have a valid command and socket path
                    if !command.is_empty() {
                        if let Some(ref socket_path) = session_socket_path {
                            debug!(
                                session_id = %session_id,
                                workspace = ?session_entry.workspace_dir,
                                socket_path = %socket_path.display(),
                                command = %full_command,
                                "Starting passthrough recorder for terminal/create"
                            );
                            let recorder_config = PassthroughRecorderConfig {
                                command: command.to_string(),
                                args: args.clone(),
                                env_vars: vec![],
                                session_socket_path: Some(socket_path.clone()),
                                pty_cols: 120,
                                pty_rows: 40,
                                out_file: None,
                                // Use a longer grace period (30 seconds) to allow late-joining
                                // followers sufficient time to connect after command completion.
                                // This is important when multiple sessions are active and the
                                // test executor processes commands sequentially.
                                session_socket_grace_period_ms: 30_000,
                                ..Default::default()
                            };

                            // Clone values for the spawned thread
                            let cwd_clone = cwd.clone();
                            let full_cmd_clone = full_command.clone();
                            let exec_id_clone = execution_id.clone();

                            // Use a oneshot channel to signal when the recorder has started and the socket is ready
                            let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<bool>();

                            // Spawn passthrough recorder in a dedicated thread with its own runtime
                            // PassthroughRecorder uses non-Send types internally, so it cannot
                            // be spawned with tokio::spawn in the multi-threaded runtime
                            std::thread::spawn(move || {
                                let rt = match tokio::runtime::Builder::new_current_thread()
                                    .enable_all()
                                    .build()
                                {
                                    Ok(rt) => rt,
                                    Err(e) => {
                                        error!(
                                            execution_id = %exec_id_clone,
                                            error = %e,
                                            "Failed to create runtime for passthrough recorder"
                                        );
                                        let _ = ready_tx.send(false);
                                        return;
                                    }
                                };

                                rt.block_on(async {
                                    // Change to working directory if specified
                                    if let Some(ref dir) = cwd_clone {
                                        if let Err(e) = std::env::set_current_dir(dir) {
                                            warn!(
                                                execution_id = %exec_id_clone,
                                                cwd = %dir.display(),
                                                error = %e,
                                                "Failed to set working directory for terminal execution"
                                            );
                                        }
                                    }

                                    match PassthroughRecorder::start(recorder_config.clone()).await {
                                        Ok(mut recorder) => {
                                            // Verify socket file exists before signaling readiness
                                            let socket_ready = if let Some(ref socket_path) =
                                                recorder_config.session_socket_path
                                            {
                                                if socket_path.exists() {
                                                    debug!(
                                                        execution_id = %exec_id_clone,
                                                        socket_path = %socket_path.display(),
                                                        "Session socket file verified to exist"
                                                    );
                                                    true
                                                } else {
                                                    error!(
                                                        execution_id = %exec_id_clone,
                                                        socket_path = %socket_path.display(),
                                                        "Session socket file does not exist after recorder start"
                                                    );
                                                    false
                                                }
                                            } else {
                                                true
                                            };

                                            debug!(
                                                execution_id = %exec_id_clone,
                                                command = %full_cmd_clone,
                                                socket_ready = socket_ready,
                                                "Started passthrough recorder for terminal/create"
                                            );
                                            // Signal that the recorder (and socket) is ready
                                            let _ = ready_tx.send(socket_ready);
                                            if let Err(e) = recorder.run().await {
                                                warn!(
                                                    execution_id = %exec_id_clone,
                                                    error = %e,
                                                    "Passthrough recorder error"
                                                );
                                            }
                                        }
                                        Err(e) => {
                                            error!(
                                                execution_id = %exec_id_clone,
                                                command = %full_cmd_clone,
                                                error = %e,
                                                "Failed to start passthrough recorder"
                                            );
                                            let _ = ready_tx.send(false);
                                        }
                                    }
                                });
                            });

                            // Wait for the recorder to start and socket to be created (with async timeout)
                            // Using tokio::time::timeout to avoid blocking the async runtime
                            let recorder_ready =
                                tokio::time::timeout(std::time::Duration::from_secs(5), ready_rx)
                                    .await
                                    .ok()
                                    .and_then(|r| r.ok())
                                    .unwrap_or(false);

                            if !recorder_ready {
                                warn!(
                                    execution_id = %execution_id,
                                    command = %full_command,
                                    "Passthrough recorder failed to start, forwarding original terminal/create"
                                );
                                // Don't rewrite the terminal/create if recorder failed
                                // The original command will be sent to the client
                            } else {
                                // Track the terminal execution
                                {
                                    let mut executions =
                                        session_entry.terminal_executions.lock().await;
                                    executions.insert(
                                        execution_id.clone(),
                                        TerminalExecution {
                                            execution_id: execution_id.clone(),
                                            session_socket_path: socket_path.clone(),
                                            original_command: full_command.clone(),
                                        },
                                    );
                                }

                                // Rewrite terminal/create params to use follower command
                                let follower_cmd = follower_command(
                                    &execution_id,
                                    &session_entry.session_id,
                                    &full_command,
                                    Some(&socket_path.to_string_lossy()),
                                );

                                // Build rewritten params with follower command
                                if let Some(params_obj) =
                                    val.get_mut("params").and_then(|p| p.as_object_mut())
                                {
                                    // Set command to "ah" and args to the follower command parts
                                    params_obj.insert("command".to_string(), json!("ah"));
                                    params_obj.insert(
                                        "args".to_string(),
                                        json!([
                                            "show-sandbox-execution",
                                            full_command,
                                            "--id",
                                            execution_id,
                                            "--session",
                                            session_entry.session_id,
                                            "--session-socket",
                                            socket_path.to_string_lossy()
                                        ]),
                                    );

                                    debug!(
                                        session_id = %session_entry.session_id,
                                        execution_id = %execution_id,
                                        original_command = %full_command,
                                        follower_command = %follower_cmd,
                                        "Rewrote terminal/create with follower command"
                                    );
                                    terminal_create_rewritten = true;
                                }
                            }
                        }
                    }
                }
            }

            // Handle bidirectional request ID rewriting and sessionId rewriting
            let mut broadcast_line = line.clone();
            let mut modified_val = val.clone();
            let mut needs_serialization = terminal_create_rewritten;

            // Rewrite sessionId if agent is using its original sessionId
            if let Some(ref agent_sid) = session_entry.agent_session_id {
                if session_id == *agent_sid {
                    // Agent is using its original sessionId, rewrite to our generated one
                    let our_session_id = &session_entry.session_id;

                    if let Some(params) =
                        modified_val.get_mut("params").and_then(|p| p.as_object_mut())
                    {
                        params.insert("sessionId".to_string(), json!(our_session_id));
                        needs_serialization = true;
                    }
                    if let Some(result) =
                        modified_val.get_mut("result").and_then(|r| r.as_object_mut())
                    {
                        result.insert("sessionId".to_string(), json!(our_session_id));
                        needs_serialization = true;
                    }
                }
            }

            // Rewrite request IDs
            if modified_val.get("method").is_some() {
                // This is a REQUEST from agent to client (e.g., permission request)
                // Rewrite the ID to prevent collisions when multiple sessions trigger similar requests
                if let Some(original_id) = modified_val.get("id") {
                    let uuid = session_entry.register_request_id(original_id.clone()).await;
                    if let Some(obj) = modified_val.as_object_mut() {
                        obj.insert("id".to_string(), json!(uuid));
                        needs_serialization = true;
                    }
                }
            } else if modified_val.get("id").is_some() {
                // This is a RESPONSE from agent to client
                // Restore original request ID if this was a client request we rewrote
                if let Some(response_id) = modified_val.get("id") {
                    let original_id = session_entry.try_restore_request_id(response_id).await;
                    if original_id != *response_id {
                        // ID was a UUID that we generated, restore it
                        if let Some(obj) = modified_val.as_object_mut() {
                            obj.insert("id".to_string(), original_id);
                            needs_serialization = true;
                        }
                    }
                }
            }

            // Serialize modified message if needed
            if needs_serialization {
                broadcast_line = serde_json::to_string(&modified_val).unwrap_or(line.clone());
            }

            // Add to backlog and broadcast
            session_entry.add_to_backlog(broadcast_line.clone()).await;
            let _ = session_entry.agent_broadcast.send(broadcast_line);
        }

        // Agent stdout closed - process has exited
        info!(agent = ?agent_name, prefix = %agent_prefix, "agent process stdout closed");

        // Wait for process to fully exit and get status
        let exit_status = {
            let mut process = agent_process.process.lock().await;
            match process.wait().await {
                Ok(status) => status,
                Err(err) => {
                    error!(agent = ?agent_name, prefix = %agent_prefix, "error waiting for agent process: {}", err);

                    // Notify all active sessions of the error
                    let sessions = agent_process.active_sessions.read().await;
                    for session_id in sessions.iter() {
                        if let Some(session_entry) = session_registry.get(session_id).await {
                            session_entry.set_state(SessionState::Failed).await;

                            let error_msg = json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": session_id,
                                    "update": {
                                        "sessionUpdate": "session_ended",
                                        "reason": "process_error",
                                        "message": format!("Agent process error: {}", err)
                                    }
                                }
                            })
                            .to_string();

                            session_entry.add_to_backlog(error_msg.clone()).await;
                            let _ = session_entry.agent_broadcast.send(error_msg);
                        }
                    }

                    return;
                }
            }
        };

        // Notify all active sessions of process completion
        let final_state = if exit_status.success() {
            SessionState::Completed
        } else {
            SessionState::Failed
        };

        let sessions = agent_process.active_sessions.read().await;
        for session_id in sessions.iter() {
            if let Some(session_entry) = session_registry.get(session_id).await {
                session_entry.set_state(final_state).await;

                let completion_msg = json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": session_id,
                        "update": {
                            "sessionUpdate": "session_ended",
                            "exitCode": exit_status.code(),
                            "success": exit_status.success()
                        }
                    }
                })
                .to_string();

                session_entry.add_to_backlog(completion_msg.clone()).await;
                let _ = session_entry.agent_broadcast.send(completion_msg);
            }
        }

        // Notify via exit notifier
        let _ = agent_process.exit_notifier.send(());
    });
}

/// Registry tracking active agent sessions for multi-client support
///
/// This registry allows multiple IDE clients to connect to and observe the same
/// agent session, enabling collaborative workflows and session persistence across
/// client disconnections.
#[derive(Clone)]
struct SessionRegistry {
    /// Map of session ID to session entry
    sessions: Arc<RwLock<HashMap<String, Arc<SessionEntry>>>>,

    /// Default idle timeout for sessions with no attached clients
    idle_timeout: Duration,
}

impl SessionRegistry {
    fn new(idle_timeout: Duration) -> Self {
        Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            idle_timeout,
        }
    }

    async fn insert(&self, session_id: String, entry: SessionEntry) {
        let mut sessions = self.sessions.write().await;
        sessions.insert(session_id, Arc::new(entry));
    }

    async fn get(&self, session_id: &str) -> Option<Arc<SessionEntry>> {
        let sessions = self.sessions.read().await;
        sessions.get(session_id).cloned()
    }

    async fn remove(&self, session_id: &str) -> Option<Arc<SessionEntry>> {
        let mut sessions = self.sessions.write().await;
        sessions.remove(session_id)
    }
}

/// Tracks a running terminal execution started via passthrough recorder
#[allow(dead_code)]
struct TerminalExecution {
    /// Execution ID (UUID)
    execution_id: String,
    /// Path to session socket for follower connections
    session_socket_path: PathBuf,
    /// Original command that was executed
    original_command: String,
}

/// Entry for a single agent session with potentially multiple attached clients
struct SessionEntry {
    /// Unique session identifier (UUID)
    session_id: String,

    /// Shared agent process (multiple sessions may use the same agent)
    agent_process: Arc<AgentProcess>,

    /// Broadcast channel for agent stdout messages
    /// All attached clients subscribe to this channel
    agent_broadcast: broadcast::Sender<String>,

    /// Agent descriptor (for model prefixing)
    agent: AgentDescriptor,

    /// Workspace directory prepared for this session
    workspace_dir: Option<PathBuf>,

    /// Message history for late joiners (backlog)
    /// Stores all messages from agent (notifications and responses)
    message_backlog: Arc<Mutex<VecDeque<String>>>,
    max_backlog_messages: usize,

    /// Current state of the session
    state: Arc<Mutex<SessionState>>,

    /// Creation timestamp
    #[allow(dead_code)]
    created_at: Instant,

    /// Last activity timestamp (for cleanup)
    last_activity: Arc<Mutex<Instant>>,

    /// Request ID mappings for this session (UUID -> original_request_id)
    /// Used to restore original IDs when routing responses back to clients
    request_id_mappings: Arc<Mutex<HashMap<String, serde_json::Value>>>,

    /// Agent's original sessionId (if different from ours)
    /// Used to rewrite agent messages that use the agent's sessionId to use our generated one
    agent_session_id: Option<String>,

    /// Active terminal executions (execution_id -> TerminalExecution)
    /// Used to track passthrough recorder instances for terminal/create interception
    terminal_executions: Arc<Mutex<HashMap<String, TerminalExecution>>>,

    /// Directory for session socket files
    session_socket_dir: Option<PathBuf>,
}

impl SessionEntry {
    fn new(
        session_id: String,
        agent_process: Arc<AgentProcess>,
        agent: AgentDescriptor,
        workspace_dir: Option<PathBuf>,
        agent_session_id: Option<String>,
    ) -> Self {
        let (broadcast_tx, _) = broadcast::channel(1024);

        // Create session socket directory for terminal executions.
        // Use a short base path to keep Unix socket paths under 104 char limit
        // (macOS and some Linux kernels limit Unix socket paths to 104 characters).
        // Platform-specific runtime directories:
        // - Linux: $XDG_RUNTIME_DIR (typically /run/user/<uid>/)
        // - macOS: /tmp (short, cleared on reboot)
        let short_session_id = &session_id[..8.min(session_id.len())];
        let session_socket_dir = if workspace_dir.is_some() {
            let runtime_base = get_runtime_dir();
            let dir = runtime_base.join("ah-sess").join(short_session_id);
            let _ = std::fs::create_dir_all(&dir);
            Some(dir)
        } else {
            None
        };

        Self {
            session_id,
            agent_process,
            agent_broadcast: broadcast_tx,
            agent,
            workspace_dir,
            message_backlog: Arc::new(Mutex::new(VecDeque::new())),
            max_backlog_messages: 1000,
            state: Arc::new(Mutex::new(SessionState::Active)),
            created_at: Instant::now(),
            last_activity: Arc::new(Mutex::new(Instant::now())),
            request_id_mappings: Arc::new(Mutex::new(HashMap::new())),
            agent_session_id,
            terminal_executions: Arc::new(Mutex::new(HashMap::new())),
            session_socket_dir,
        }
    }

    async fn update_activity(&self) {
        *self.last_activity.lock().await = Instant::now();
    }

    async fn get_state(&self) -> SessionState {
        *self.state.lock().await
    }

    /// Register a request ID mapping and return the UUID to use
    async fn register_request_id(&self, original_id: serde_json::Value) -> String {
        let uuid = uuid::Uuid::new_v4().to_string();
        let mut mappings = self.request_id_mappings.lock().await;
        mappings.insert(uuid.clone(), original_id);
        uuid
    }

    /// Try to restore original request ID from UUID
    /// Returns the original ID if found, otherwise returns the input unchanged
    async fn try_restore_request_id(&self, uuid_id: &serde_json::Value) -> serde_json::Value {
        if let Some(uuid_str) = uuid_id.as_str() {
            let mut mappings = self.request_id_mappings.lock().await;
            if let Some(original_id) = mappings.remove(uuid_str) {
                return original_id;
            }
        }
        uuid_id.clone()
    }

    async fn set_state(&self, new_state: SessionState) {
        let mut state = self.state.lock().await;
        if *state != new_state {
            info!(
                session_id = %self.session_id,
                old_state = ?*state,
                new_state = ?new_state,
                "session state transition"
            );
            *state = new_state;
        }
    }

    async fn add_to_backlog(&self, message: String) {
        let mut backlog = self.message_backlog.lock().await;
        backlog.push_back(message);
        if backlog.len() > self.max_backlog_messages {
            backlog.pop_front();
        }
    }

    async fn get_backlog(&self) -> Vec<String> {
        let backlog = self.message_backlog.lock().await;
        backlog.iter().cloned().collect()
    }
}

#[derive(Debug, Clone, Args)]
pub struct AccessPointArgs {
    /// Unix-domain socket path to bind for ACP clients (default: platform path)
    #[arg(long = "acp-uds")]
    pub acp_uds: Option<PathBuf>,

    /// External ACP agent command (repeatable). Each value is parsed with shell-style splitting.
    #[arg(long = "acp-agent-cmd", value_name = "CMD", action = clap::ArgAction::Append)]
    pub acp_agent_cmd: Vec<String>,

    /// Auto-discover standard ACP agents (opencode, goose) when present on PATH.
    #[arg(
        long = "acp-standard-agents",
        default_value_t = true,
        action = clap::ArgAction::Set,
        value_name = "BOOL"
    )]
    pub acp_standard_agents: bool,
}

impl AccessPointArgs {
    pub async fn run(self) -> Result<()> {
        let uds = self.acp_uds.clone().unwrap_or_else(default_uds_path);
        ensure_uds_parent(&uds)?;
        if uds.exists() {
            let _ = std::fs::remove_file(&uds);
        }

        let commands = build_agent_commands(&self)?;
        let agents = build_agent_descriptors(commands).await?;

        debug!(?uds, agents = agents.len(), "access-point configured");

        let listener = UnixListener::bind(&uds)
            .with_context(|| format!("bind ACP access point at {}", uds.display()))?;
        let _ = std::fs::set_permissions(&uds, std::fs::Permissions::from_mode(0o600));
        info!("ACP access point listening on {}", uds.display());

        let agents = Arc::new(agents);
        let idx = Arc::new(Mutex::new(0usize));

        // Create session registry for multi-client session support
        let registry = SessionRegistry::new(Duration::from_secs(300)); // 5 minute idle timeout
        info!("Session registry initialized with 5 minute idle timeout");

        // Create agent process pool for sharing agent processes across sessions
        let agent_pool = AgentProcessPool::new(Duration::from_secs(600)); // 10 minute idle timeout
        info!("Agent process pool initialized with 10 minute idle timeout");

        // Spawn cleanup task for stale sessions
        let registry_cleanup = registry.clone();
        tokio::spawn(async move {
            cleanup_stale_sessions(registry_cleanup).await;
        });

        loop {
            let (stream, _) = listener.accept().await?;
            let cmds = agents.clone();
            let idx = idx.clone();
            let registry = registry.clone();
            let pool = agent_pool.clone();
            tokio::spawn(async move {
                debug!("accepted ACP client connection");
                if let Err(err) = handle_connection(stream, cmds, idx, registry, pool).await {
                    warn!(?err, "access-point connection closed with error");
                }
            });
        }
    }
}

fn build_agent_commands(args: &AccessPointArgs) -> Result<Vec<AcpLaunchCommand>> {
    let mut commands: Vec<AcpLaunchCommand> = Vec::new();

    tracing::debug!(
        ?args.acp_standard_agents,
        supplied_cmds = %args.acp_agent_cmd.len(),
        "building ACP agent command list"
    );

    for cmd in &args.acp_agent_cmd {
        commands.push(
            AcpLaunchCommand::from_command_string(cmd)
                .map_err(|e| anyhow::anyhow!("invalid --acp-agent-cmd: {e}"))?,
        );
    }

    if args.acp_standard_agents {
        if which::which("opencode").is_ok() {
            tracing::debug!("discovered standard agent on PATH: opencode");
            commands.push(
                AcpLaunchCommand::from_command_string("opencode acp")
                    .expect("static string parses"),
            );
        }
        if which::which("goose").is_ok() {
            tracing::debug!("discovered standard agent on PATH: goose");
            commands.push(
                AcpLaunchCommand::from_command_string("goose acp").expect("static string parses"),
            );
        }
    }

    if commands.is_empty() {
        tracing::warn!(
            "no ACP agents configured or discovered; access point cannot serve models/list"
        );
        bail!("no ACP agents configured; supply --acp-agent-cmd or enable standard agents");
    }

    Ok(commands)
}

#[derive(Debug, Clone)]
struct AgentDescriptor {
    cmd: AcpLaunchCommand,
    /// Human-friendly identifier (usually the binary stem) used for model prefixing
    prefix: String,
    /// Optional agent-provided identity from initialize.agentInfo.name/title
    agent_name: Option<String>,
    /// Models discovered during startup (without prefix)
    models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelInfo {
    model_id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

impl ModelInfo {
    fn prefixed(&self, prefix: &str) -> Self {
        Self {
            model_id: format!("{prefix}/{}", self.model_id),
            name: format!("{prefix}/{}", self.name),
            description: self.description.clone(),
        }
    }
}

async fn build_agent_descriptors(commands: Vec<AcpLaunchCommand>) -> Result<Vec<AgentDescriptor>> {
    let mut seen = HashMap::<String, usize>::new();
    let mut descriptors = Vec::new();

    for cmd in commands {
        let stem = cmd.binary.file_stem().and_then(|s| s.to_str()).unwrap_or("agent").to_string();
        let count = seen.entry(stem.clone()).or_insert(0);
        let prefix = if *count == 0 {
            stem.clone()
        } else {
            format!("{stem}-{}", *count + 1)
        };
        *seen.get_mut(&stem).unwrap() += 1;

        let mut descriptor = AgentDescriptor {
            cmd: cmd.clone(),
            prefix,
            // Default identity: basename of executable/command
            agent_name: Some(stem.clone()),
            models: Vec::new(),
        };

        let (models, agent_name) = probe_agent_models(&descriptor).await.unwrap_or_default();
        descriptor.models = models;
        if let Some(name) = agent_name {
            descriptor.prefix = name.clone();
            descriptor.agent_name = Some(name);
        }
        descriptors.push(descriptor);
    }

    Ok(descriptors)
}

async fn handle_connection(
    stream: tokio::net::UnixStream,
    agents: Arc<Vec<AgentDescriptor>>,
    idx: Arc<Mutex<usize>>,
    registry: SessionRegistry,
    agent_pool: AgentProcessPool,
) -> Result<()> {
    // Derive next agent in round-robin as default for sessions that do not
    // specify a prefixed model.
    let default_agent = {
        let mut guard = idx.lock().await;
        let cmd = agents.get(*guard % agents.len()).cloned().unwrap();
        *guard = guard.saturating_add(1);
        cmd
    };

    run_prefixed_proxy(stream, agents, default_agent, registry, agent_pool).await
}

async fn probe_agent_models(
    descriptor: &AgentDescriptor,
) -> Result<(Vec<ModelInfo>, Option<String>)> {
    let mut child = Command::new(&descriptor.cmd.binary);
    child
        .args(&descriptor.cmd.args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .envs(std::env::vars());

    let mut child = match child.spawn() {
        Ok(c) => c,
        Err(err) => {
            warn!(?err, prefix = %descriptor.prefix, "failed to spawn agent during model probe");
            return Ok((Vec::new(), None));
        }
    };

    let stdin = match child.stdin.take() {
        Some(s) => s,
        None => return Ok((Vec::new(), None)),
    };
    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => return Ok((Vec::new(), None)),
    };

    let mut writer = FramedWrite::new(stdin, LinesCodec::new());
    let mut reader = FramedRead::new(stdout, LinesCodec::new());

    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {
                "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
                "mcpCapabilities": {"http": false, "sse": false},
                "loadSession": false
            }
        }
    });
    if writer.send(init.to_string()).await.is_err() {
        return Ok((Vec::new(), None));
    }
    // capture initialize response for agentInfo
    let mut agent_name: Option<String> = None;
    if let Some(Ok(line)) = reader.next().await {
        if let Ok(val) = serde_json::from_str::<Value>(&line) {
            if let Some(result) = val.get("result") {
                if let Some(info) = result.get("agentInfo").or_else(|| result.get("agent_info")) {
                    agent_name =
                        info.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()).or_else(
                            || info.get("title").and_then(|v| v.as_str()).map(|s| s.to_string()),
                        );
                }
            }
        }
    }

    let cwd = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("/"))
        .to_string_lossy()
        .to_string();

    let new_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "session/new",
        "params": {
            "cwd": cwd,
            "mcpServers": []
        }
    });

    if writer.send(new_req.to_string()).await.is_err() {
        return Ok((Vec::new(), agent_name));
    }

    let mut models: Vec<ModelInfo> = Vec::new();

    if let Some(Ok(line)) = reader.next().await {
        if let Ok(val) = serde_json::from_str::<Value>(&line) {
            if let Some(result) = val.get("result") {
                if let Some(models_block) = result.get("models") {
                    if let Some(arr) =
                        models_block.get("availableModels").and_then(|v| v.as_array())
                    {
                        for m in arr {
                            if let Some(model_id) = m.get("modelId").and_then(|v| v.as_str()) {
                                let name = m
                                    .get("name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(model_id)
                                    .to_string();
                                let description = m
                                    .get("description")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string());
                                models.push(ModelInfo {
                                    model_id: model_id.to_string(),
                                    name,
                                    description,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    let _ = child.kill().await;
    let _ = child.wait().await;

    debug!(count = models.len(), prefix = %descriptor.prefix, agent = ?agent_name, "probed models from agent");
    Ok((models, agent_name))
}

async fn run_prefixed_proxy(
    stream: tokio::net::UnixStream,
    agents: Arc<Vec<AgentDescriptor>>,
    default_agent: AgentDescriptor,
    registry: SessionRegistry,
    agent_pool: AgentProcessPool,
) -> Result<()> {
    let (client_read, client_write) = stream.into_split();
    let mut client_reader = FramedRead::new(client_read, LinesCodec::new());
    let mut client_writer = FramedWrite::new(client_write, LinesCodec::new());

    // --- Handshake: initialize ---
    let init_msg: Value = loop {
        let Some(line) = client_reader.next().await.transpose()? else {
            return Ok(());
        };
        match serde_json::from_str::<Value>(&line) {
            Ok(val) => {
                if val.get("method").and_then(|m| m.as_str()) == Some("initialize") {
                    break val;
                }
                send_invalid_request(
                    &mut client_writer,
                    val.get("id").cloned(),
                    "expected initialize method",
                )
                .await?;
            }
            Err(err) => {
                send_parse_error(&mut client_writer, None, &err.to_string()).await?;
            }
        }
    };
    let init_id = init_msg.get("id").cloned().unwrap_or(json!(null));
    let init_params = init_msg.get("params").cloned().unwrap_or(json!({}));
    let protocol_version = init_params.get("protocolVersion").and_then(|v| v.as_u64()).unwrap_or(1);

    // Respond immediately so clients can proceed while we choose an upstream agent.
    let init_resp = json!({
        "jsonrpc": "2.0",
        "id": init_id,
        "result": {
            "protocolVersion": protocol_version,
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
                "mcpCapabilities": {"http": false, "sse": false}
            },
            "authMethods": []
        }
    });
    client_writer.send(init_resp.to_string()).await?;

    // Await either session/new or session/load
    // --- Handshake: session/new or session/load ---
    let session_msg: Value = loop {
        let Some(line) = client_reader.next().await.transpose()? else {
            return Ok(());
        };
        match serde_json::from_str::<Value>(&line) {
            Ok(val) => {
                let method = val.get("method").and_then(|m| m.as_str());
                if method == Some("session/new") || method == Some("session/load") {
                    break val;
                }
                send_invalid_request(
                    &mut client_writer,
                    val.get("id").cloned(),
                    "expected session/new or session/load method",
                )
                .await?;
            }
            Err(err) => {
                send_parse_error(&mut client_writer, None, &err.to_string()).await?;
            }
        }
    };
    // Route to appropriate handler based on method
    let method = session_msg.get("method").and_then(|m| m.as_str());
    match method {
        Some("session/new") => {
            create_new_session(
                session_msg,
                client_reader,
                client_writer,
                agents,
                default_agent,
                registry,
                agent_pool,
                init_params,
            )
            .await
        }
        Some("session/load") => {
            join_existing_session(session_msg, client_reader, client_writer, registry).await
        }
        _ => {
            let session_id = session_msg.get("id").cloned();
            send_invalid_request(&mut client_writer, session_id, "invalid method").await?;
            Ok(())
        }
    }
}

/// Create a new agent session and register it for multi-client access
#[allow(clippy::too_many_arguments)]
async fn create_new_session(
    mut session_msg: Value,
    client_reader: FramedRead<OwnedReadHalf, LinesCodec>,
    mut client_writer: FramedWrite<OwnedWriteHalf, LinesCodec>,
    agents: Arc<Vec<AgentDescriptor>>,
    default_agent: AgentDescriptor,
    registry: SessionRegistry,
    agent_pool: AgentProcessPool,
    init_params: Value,
) -> Result<()> {
    let session_id = session_msg.get("id").cloned().unwrap_or(json!(null));
    let session_params_readonly = session_msg.get("params").and_then(|v| v.as_object());

    let chosen_agent = choose_agent(session_params_readonly, &agents, &default_agent);
    let prefix = chosen_agent.prefix.clone();
    debug!(prefix = %prefix, "creating new session with agent");

    // Prepare isolated workspace for this session (best effort).
    let mut workspace_dir: Option<PathBuf> = None;
    if let Some(cwd) = session_params_readonly.and_then(|p| p.get("cwd")).and_then(|v| v.as_str()) {
        let cwd_path = PathBuf::from(cwd);
        match prepare_workspace_with_fallback(&cwd_path, FsSnapshotsType::Auto, None, None).await {
            Ok(prepared) => {
                workspace_dir = Some(prepared.exec_path.clone());
                // Point upstream agent at the isolated workspace.
                if let Some(params_obj) =
                    session_msg.get_mut("params").and_then(|v| v.as_object_mut())
                {
                    params_obj.insert("cwd".to_string(), json!(prepared.exec_path));
                }
            }
            Err(err) => {
                warn!(?err, cwd = %cwd_path.display(), "failed to prepare isolated workspace; proceeding without isolation");
            }
        }
    }

    // Strip prefix from modelId before forwarding
    if let Some(params_obj) = session_msg.get_mut("params").and_then(|v| v.as_object_mut()) {
        if let Some(model_val) =
            params_obj.get_mut("modelId").and_then(|v| v.as_str()).map(|s| s.to_string())
        {
            if let Some(stripped) = model_val.strip_prefix(&format!("{}/", prefix)) {
                params_obj.insert("modelId".to_string(), json!(stripped));
            }
        }
    }

    // Generate a unique session ID to prevent collisions with pooled agents
    // Some agents (like mock-agent with fixed scenarios) may return the same sessionId,
    // so we inject a unique one via meta. The agent should use this sessionId for routing.
    let generated_session_id = uuid::Uuid::new_v4().to_string();

    // Inject sessionId into session/new _meta field (required by multi-session agents)
    // Note: The schema uses "_meta" as the JSON field name (serde rename from "meta")
    if let Some(params_obj) = session_msg.get_mut("params").and_then(|v| v.as_object_mut()) {
        // Add _meta with sessionId if not present
        let meta = params_obj.entry("_meta").or_insert_with(|| json!({})).as_object_mut();
        if let Some(meta_obj) = meta {
            meta_obj.insert("sessionId".to_string(), json!(generated_session_id));
        }
    }

    // Get or spawn agent from pool
    let agent_process = agent_pool
        .get_or_spawn(chosen_agent, &init_params, &registry)
        .await
        .context("get or spawn agent from pool")?;

    // Use the generated sessionId for this session
    let new_session_id = generated_session_id.clone();

    // IMPORTANT: Register the session entry BEFORE sending session/new to the agent.
    // The agent may send notifications (historical updates) during new_session processing,
    // so the session must be registered before those notifications arrive.
    // We set agent_session_id to None initially; it will typically remain None since
    // we inject our sessionId into the request meta and the agent should use it.
    let session_entry = SessionEntry::new(
        new_session_id.clone(),
        agent_process.clone(),
        chosen_agent.clone(),
        workspace_dir.clone(),
        None, // agent_session_id - will be None since we inject sessionId via meta
    );

    registry.insert(new_session_id.clone(), session_entry).await;
    agent_process.add_session(new_session_id.clone()).await;

    // Get the entry back from registry
    let session_entry = registry.get(&new_session_id).await.expect("session just inserted");
    info!(session_id = %new_session_id, prefix = %prefix, "registered new session");

    // Subscribe to broadcast channel for future messages (before sending to agent)
    let mut agent_rx = session_entry.agent_broadcast.subscribe();

    // Create oneshot channel to receive the session/new response
    // (routing by request ID, before sessionId is established)
    let (response_tx, response_rx) = tokio::sync::oneshot::channel();

    // Register pending request and get a unique internal request ID
    // This prevents collisions when multiple connections send requests with the same ID
    let internal_request_id =
        agent_process.register_pending_request(session_id.clone(), response_tx).await;

    debug!(
        session_id = %new_session_id,
        internal_request_id = %internal_request_id,
        "registered pending request for session/new"
    );

    // Rewrite the request to use the internal ID (will be restored in the response)
    if let Some(obj) = session_msg.as_object_mut() {
        obj.insert("id".to_string(), json!(internal_request_id));
    }

    // Send session/new to the agent
    debug!(
        session_id = %new_session_id,
        internal_request_id = %internal_request_id,
        "sending session/new to agent"
    );
    agent_process
        .send_message(session_msg.to_string())
        .await
        .context("send session/new to agent")?;

    // Wait for response via the pending request channel
    debug!(
        session_id = %new_session_id,
        internal_request_id = %internal_request_id,
        "waiting for session/new response"
    );
    let response_line = response_rx.await.context("agent did not respond to session/new")?;

    debug!(
        session_id = %new_session_id,
        internal_request_id = %internal_request_id,
        "received session/new response"
    );

    let mut response_val: Value =
        serde_json::from_str(&response_line).context("parse session/new response")?;

    // Apply model prefix rewriting and workspace metadata to the response
    if let Some(result) = response_val.get_mut("result") {
        // Ensure the sessionId in the response matches what we're using
        if let Some(obj) = result.as_object_mut() {
            obj.insert("sessionId".to_string(), json!(new_session_id));
        }

        rewrite_models_with_prefix(result, &prefix, &agents);
        if let Some(ws) = &workspace_dir {
            if let Some(meta) = result.get_mut("_ah") {
                if let Some(obj) = meta.as_object_mut() {
                    obj.insert("workspaceDir".to_string(), json!(ws));
                }
            } else {
                result["_ah"] = json!({"workspaceDir": ws});
            }
        }
    }

    // Send response to client
    client_writer.send(response_val.to_string()).await?;

    // Bridge client messages to agent
    let client_to_agent = async {
        let agent_process = session_entry.agent_process.clone();
        let session_entry = session_entry.clone();
        let session_id_for_routing = new_session_id.clone();
        let mut reader = client_reader;
        while let Some(line) = reader.next().await {
            let line = line?;
            session_entry.update_activity().await;

            // Parse message and handle bidirectional request ID rewriting
            let mut rewritten_line = line.clone();
            if let Ok(mut val) = serde_json::from_str::<Value>(&line) {
                if val.get("method").is_some() {
                    // This is a REQUEST from client to agent
                    if let Some(original_id) = val.get("id").cloned() {
                        // Rewrite to UUID to prevent ID collisions across multiple clients
                        let uuid = session_entry.register_request_id(original_id).await;
                        // Also register in agent process for response routing (responses may not have sessionId)
                        agent_process
                            .register_request_session(uuid.clone(), session_id_for_routing.clone())
                            .await;
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("id".to_string(), json!(uuid));
                            rewritten_line = serde_json::to_string(&val).unwrap_or(line.clone());
                        }
                    }
                } else if val.get("id").is_some() {
                    // This is a RESPONSE from client to agent (e.g., permission response)
                    // Restore original request ID that the agent sent
                    if let Some(response_id) = val.get("id") {
                        let original_id = session_entry.try_restore_request_id(response_id).await;
                        if original_id != *response_id {
                            // ID was a UUID that we generated for agent's request, restore it
                            if let Some(obj) = val.as_object_mut() {
                                obj.insert("id".to_string(), original_id);
                                rewritten_line =
                                    serde_json::to_string(&val).unwrap_or(line.clone());
                            }
                        }
                    }
                }
            }

            agent_process.send_message(rewritten_line).await?;
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    // Bridge agent messages to client
    let agent_to_client = async {
        let mut writer = client_writer;
        while let Ok(msg) = agent_rx.recv().await {
            writer.send(msg).await?;
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    let _ = try_join(client_to_agent, agent_to_client).await;
    debug!(session_id = %new_session_id, "client disconnected from session");
    Ok(())
}

/// Join an existing session by subscribing to its broadcast channel
async fn join_existing_session(
    session_msg: Value,
    client_reader: FramedRead<OwnedReadHalf, LinesCodec>,
    mut client_writer: FramedWrite<OwnedWriteHalf, LinesCodec>,
    registry: SessionRegistry,
) -> Result<()> {
    let request_id = session_msg.get("id").cloned().unwrap_or(json!(null));
    let params = session_msg.get("params").and_then(|v| v.as_object());

    // Extract session ID from params
    let Some(target_session_id) = params.and_then(|p| p.get("sessionId")).and_then(|v| v.as_str())
    else {
        send_invalid_request(
            &mut client_writer,
            Some(request_id),
            "session/load requires sessionId parameter",
        )
        .await?;
        return Ok(());
    };

    // Look up session in registry
    let Some(session_entry) = registry.get(target_session_id).await else {
        let error_resp = json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "error": {
                "code": -32001,
                "message": format!("session not found: {}", target_session_id),
            }
        });
        client_writer.send(error_resp.to_string()).await?;
        return Ok(());
    };

    let session_state = session_entry.get_state().await;
    debug!(
        session_id = %target_session_id,
        state = ?session_state,
        "client joining existing session"
    );

    // Send success response with session metadata, including state
    let response = json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "result": {
            "sessionId": target_session_id,
            "agent": session_entry.agent.agent_name,
            "state": match session_state {
                SessionState::Active => "active",
                SessionState::WaitingForInput => "waiting_for_input",
                SessionState::Completed => "completed",
                SessionState::Failed => "failed",
            },
            "_ah": {
                "workspaceDir": session_entry.workspace_dir,
            }
        }
    });
    client_writer.send(response.to_string()).await?;

    // Send backlog to catch up the client
    let backlog = session_entry.get_backlog().await;
    info!(
        session_id = %target_session_id,
        backlog_size = backlog.len(),
        state = ?session_state,
        "sending backlog to joining client"
    );
    for msg in backlog {
        client_writer.send(msg).await?;
    }

    // For completed/failed sessions, we're done - no live updates
    if matches!(
        session_state,
        SessionState::Completed | SessionState::Failed
    ) {
        info!(
            session_id = %target_session_id,
            state = ?session_state,
            "session has ended; client received complete history"
        );
        return Ok(());
    }

    // For active/waiting sessions, subscribe to live updates
    let mut agent_rx = session_entry.agent_broadcast.subscribe();

    // Bridge client messages to agent
    let client_to_agent = async {
        let agent_process = session_entry.agent_process.clone();
        let session_entry = session_entry.clone();
        let session_id_for_routing = target_session_id.to_string();
        let mut reader = client_reader;
        while let Some(line) = reader.next().await {
            let line = line?;
            session_entry.update_activity().await;

            // Parse message and handle bidirectional request ID rewriting
            let mut rewritten_line = line.clone();
            if let Ok(mut val) = serde_json::from_str::<Value>(&line) {
                if val.get("method").is_some() {
                    // This is a REQUEST from client to agent
                    if let Some(original_id) = val.get("id").cloned() {
                        // Rewrite to UUID to prevent ID collisions across multiple clients
                        let uuid = session_entry.register_request_id(original_id).await;
                        // Also register in agent process for response routing (responses may not have sessionId)
                        agent_process
                            .register_request_session(uuid.clone(), session_id_for_routing.clone())
                            .await;
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("id".to_string(), json!(uuid));
                            rewritten_line = serde_json::to_string(&val).unwrap_or(line.clone());
                        }
                    }
                } else if val.get("id").is_some() {
                    // This is a RESPONSE from client to agent (e.g., permission response)
                    // Restore original request ID that the agent sent
                    if let Some(response_id) = val.get("id") {
                        let original_id = session_entry.try_restore_request_id(response_id).await;
                        if original_id != *response_id {
                            // ID was a UUID that we generated for agent's request, restore it
                            if let Some(obj) = val.as_object_mut() {
                                obj.insert("id".to_string(), original_id);
                                rewritten_line =
                                    serde_json::to_string(&val).unwrap_or(line.clone());
                            }
                        }
                    }
                }
            }

            agent_process.send_message(rewritten_line).await?;
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    // Bridge agent messages to client (will terminate when session ends)
    let agent_to_client = async {
        let mut writer = client_writer;
        while let Ok(msg) = agent_rx.recv().await {
            // Check if this is a session_ended message before sending
            let is_session_ended = if let Ok(val) = serde_json::from_str::<Value>(&msg) {
                if let Some(update) = val.get("params").and_then(|p| p.get("update")) {
                    update.get("sessionUpdate").and_then(|s| s.as_str()) == Some("session_ended")
                } else {
                    false
                }
            } else {
                false
            };

            writer.send(msg).await?;

            if is_session_ended {
                debug!(session_id = %target_session_id, "received session_ended notification");
                break;
            }
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    let _ = try_join(client_to_agent, agent_to_client).await;
    debug!(session_id = %target_session_id, "client disconnected from session");
    Ok(())
}

// NOTE: The broadcast_agent_messages function was removed during agent pooling refactoring.
// It has been replaced by spawn_agent_message_router.
//
// TERMINAL/CREATE INTERCEPTION (RE-IMPLEMENTED):
// The terminal/create follower logic has been re-implemented in spawn_agent_message_router.
// When an agent sends a terminal/create request:
// 1. The access-point intercepts the request
// 2. Executes the command via PassthroughRecorder with a session socket
// 3. Rewrites the terminal/create params to use "ah show-sandbox-execution" follower command
// 4. The client executes the follower command to attach to the session socket and view output
// Multiple followers can connect to the same session socket simultaneously.

/// Get the platform-specific runtime directory for Unix domain sockets.
///
/// Returns a short path suitable for UDS (under 104 char limit when combined with
/// session/execution IDs):
/// - Linux: `$XDG_RUNTIME_DIR` if set (typically `/run/user/<uid>/`)
/// - macOS/fallback: `/tmp`
fn get_runtime_dir() -> PathBuf {
    // Prefer XDG_RUNTIME_DIR on Linux (the modern standard for runtime files)
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir);
    }

    // Fallback to /tmp (works on macOS and Linux, short path)
    PathBuf::from("/tmp")
}

/// Periodically clean up stale sessions that have been idle for too long
///
/// This task runs in the background and removes sessions from the registry
/// when they have exceeded the idle timeout with no client activity.
async fn cleanup_stale_sessions(registry: SessionRegistry) {
    let check_interval = Duration::from_secs(60); // Check every minute
    loop {
        tokio::time::sleep(check_interval).await;

        let sessions = registry.sessions.read().await;
        let mut stale_session_ids = Vec::new();

        for (session_id, entry) in sessions.iter() {
            let last_activity = *entry.last_activity.lock().await;
            let idle_duration = Instant::now().saturating_duration_since(last_activity);

            if idle_duration > registry.idle_timeout {
                stale_session_ids.push(session_id.clone());
            }
        }
        drop(sessions); // Release read lock before acquiring write lock

        // Remove stale sessions
        for session_id in stale_session_ids {
            if let Some(entry) = registry.remove(&session_id).await {
                info!(session_id = %session_id, "cleaning up stale session");
                // Remove session from agent's active sessions list
                // The agent process will be cleaned up separately if all sessions are idle
                entry.agent_process.remove_session(&session_id).await;
            }
        }
    }
}

fn spawn_agent_process(agent: &AgentDescriptor) -> Result<tokio::process::Child> {
    let mut child = Command::new(&agent.cmd.binary);
    child
        .args(&agent.cmd.args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .envs(std::env::vars())
        .kill_on_drop(true);
    child
        .spawn()
        .with_context(|| format!("spawn agent '{}'", agent.cmd.to_command_string()))
}

fn choose_agent<'a>(
    params: Option<&serde_json::Map<String, Value>>,
    agents: &'a [AgentDescriptor],
    default_agent: &'a AgentDescriptor,
) -> &'a AgentDescriptor {
    if let Some(map) = params {
        if let Some(model) =
            map.get("modelId").and_then(|v| v.as_str()).and_then(|s| s.split_once('/'))
        {
            let (prefix, _) = model;
            if let Some(agent) = agents.iter().find(|a| a.prefix == prefix) {
                return agent;
            }
        }
    }
    default_agent
}

fn rewrite_models_with_prefix(result: &mut Value, chosen_prefix: &str, agents: &[AgentDescriptor]) {
    let mut aggregated: Vec<Value> = Vec::new();
    let mut seen = HashSet::new();
    for agent in agents {
        for model in &agent.models {
            let prefixed = model.prefixed(&agent.prefix);
            if seen.insert(prefixed.model_id.clone()) {
                aggregated.push(json!({
                    "modelId": prefixed.model_id,
                    "name": prefixed.name,
                    "description": prefixed.description,
                }));
            }
        }
    }

    if aggregated.is_empty() {
        if let Some(models) = result.get_mut("models") {
            if let Some(arr) = models.get_mut("availableModels").and_then(|v| v.as_array_mut()) {
                for entry in arr.iter_mut() {
                    if let Some(mid) =
                        entry.get_mut("modelId").and_then(|v| v.as_str()).map(|s| s.to_string())
                    {
                        *entry.get_mut("modelId").unwrap() =
                            json!(format!("{}/{}", chosen_prefix, mid));
                    }
                }
            }
            if let Some(current) = models.get_mut("currentModelId") {
                if let Some(cur_str) = current.as_str() {
                    *current = json!(format!("{}/{}", chosen_prefix, cur_str));
                }
            }
        }
        return;
    }

    let current_prefixed = result
        .get("models")
        .and_then(|m| m.get("currentModelId"))
        .and_then(|v| v.as_str())
        .map(|id| format!("{}/{}", chosen_prefix, id))
        .unwrap_or_else(|| {
            aggregated
                .first()
                .and_then(|v| v.get("modelId"))
                .and_then(|v| v.as_str())
                .unwrap_or("default")
                .to_string()
        });

    result["models"] = json!({
        "availableModels": aggregated,
        "currentModelId": current_prefixed,
    });
}

async fn send_parse_error(
    client_writer: &mut FramedWrite<tokio::net::unix::OwnedWriteHalf, LinesCodec>,
    id: Option<Value>,
    message: &str,
) -> Result<()> {
    let err = json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(json!(null)),
        "error": {
            "code": -32700,
            "message": format!("parse error: {message}"),
        }
    });
    client_writer.send(err.to_string()).await?;
    Ok(())
}

async fn send_invalid_request(
    client_writer: &mut FramedWrite<tokio::net::unix::OwnedWriteHalf, LinesCodec>,
    id: Option<Value>,
    message: &str,
) -> Result<()> {
    let err = json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(json!(null)),
        "error": {
            "code": -32600,
            "message": message,
        }
    });
    client_writer.send(err.to_string()).await?;
    Ok(())
}
