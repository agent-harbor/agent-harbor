// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP Bridge for spawning and managing agent processes.
//!
//! This module enables the REST Server to spawn real ACP-compatible agents
//! (like mock-agent) when `acp_stdio_launch_command` is provided in the
//! task request, instead of using ScenarioPlayback mode.
//!
//! # Architecture
//!
//! When a session is created with `acp_stdio_launch_command`:
//!
//! 1. The bridge spawns the agent process with piped stdin/stdout
//! 2. Sets up JSON-RPC over stdio communication using line-delimited JSON
//! 3. Sends the ACP `initialize` request to establish the session
//! 4. Routes agent requests (file read/write, terminal, permissions) to `RestAcpClient`
//! 5. Forwards agent notifications to the session store for SSE broadcast
//!
//! # Protocol Flow
//!
//! ```text
//! REST Server                              Agent Process
//!     │                                         │
//!     │──────── initialize request ────────────▶│
//!     │◀─────── initialize response ────────────│
//!     │                                         │
//!     │──────── session/new notification ──────▶│
//!     │                                         │
//!     │◀─────── session/update (tool calls) ───│
//!     │◀─────── file read/write requests ──────│
//!     │──────── file read/write responses ────▶│
//!     │                                         │
//!     │◀─────── session/update (complete) ─────│
//! ```
//!
//! # References
//!
//! - ACP Protocol: `resources/acp-specs/docs/protocol/overview.mdx`
//! - Agent initialization: `crates/ah-agents/src/agent_init.rs`
//! - TestAcpClient patterns: `tests/e2e-tests/acp-client-runs-scenario/src/client.rs`

use crate::acp_bridge_terminals::BridgeTerminals;
use crate::acp_client::{RestAcpClient, RestAcpClientConfig, SessionNotificationHandler};
use crate::models::SessionStore;
use agent_client_protocol as acp;
use ah_domain_types::AcpLaunchCommand;
use ah_domain_types::session_supervision::{ProcessTermination, TerminalObservation};
use ah_recovery_capability::{SupervisedExecutionEnd, judge_execution_end};
use ah_rest_api_contract::{
    AwaitingInputKind, SessionEvent, SessionFileEditEvent, SessionLogLevel, SessionStatus,
    SessionToolStatus,
};
use anyhow::{Context, Result};
use futures::SinkExt;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, broadcast, mpsc, oneshot};
use tokio_util::codec::{FramedWrite, LinesCodec};
use tracing::{debug, error, info, warn};

/// The request under which the bridge parks a session whose ACP prompt turn
/// ended (`SessionEvent::awaiting_input_pair`): the response to the task's
/// `session/prompt`.
pub const ACP_TURN_END_REQUEST: &str = "acp:session/prompt";

/// Configuration for spawning an ACP agent.
#[derive(Debug, Clone)]
pub struct AcpAgentSpawnConfig {
    /// The command to spawn (binary + args)
    pub launch_command: AcpLaunchCommand,

    /// Working directory for the agent
    pub working_dir: PathBuf,

    /// Session ID for tracking
    pub session_id: String,

    /// Initial prompt to send to the agent
    pub prompt: String,

    /// Protocol version to use (typically 1)
    pub protocol_version: u32,

    /// The session's supervision, when it has a managed obligation. `None`
    /// for an unsupervised session, whose end is classified for its status
    /// only.
    pub supervision: Option<AcpSupervision>,
}

/// What the bridge needs to judge the end of a supervised session's
/// execution (Agent Session Supervision §8): the capability revision its
/// obligation recorded, resolved against the production registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpSupervision {
    pub capability_revision: String,
}

/// How the bridge classified the end of one ACP agent execution.
///
/// The two axes are kept apart (Agent Session Supervision §2.1, SS-6): the
/// `wire_status` is the session status the bridge publishes, while a
/// supervised session's obligation may close only on an observation its
/// capability revision accepts (`supervised`). An ACP `stopReason` ends one
/// prompt turn (`TurnEnded`), and a process exit, whatever its status, is an
/// observation of the execution: neither is ever completion, so neither
/// closes the obligation.
///
/// A turn end is a wait for the operator, never the end of the session
/// (Agent Session Supervision SS-11, operator decision 2026-11-21;
/// Session-Activity-States.md § States, kind (b)): the bridge parks the
/// session with the awaiting-input pair when the turn ends and keeps the
/// agent running, and the turn end has no part in `wire_status`.
///
/// A supervised session's exit 0 is a wait for the manager too (SS-15,
/// operator decision 2026-11-23): `waits_for_manager` is set, and the bridge
/// parks the session awaiting input with the reason
/// [`ZERO_EXIT_WITHOUT_PROOF_REASON`](ah_domain_types::session_supervision::ZERO_EXIT_WITHOUT_PROOF_REASON)
/// ([`SessionEvent::zero_exit_without_proof_wait`]) and publishes it `interrupted`, never
/// `completed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpExecutionEnd {
    /// The status published for the session.
    pub wire_status: SessionStatus,
    /// Whether the end is a supervised session's exit 0 without a completion
    /// proof, which waits for the manager or the operator (SS-15): the
    /// bridge publishes the awaiting-input pair under
    /// [`ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST`](ah_domain_types::session_supervision::ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST)
    /// before `wire_status`.
    pub waits_for_manager: bool,
    /// The exit code reported through [`AcpAgentHandle::wait_for_exit`]
    /// (`-1` when none was observed).
    pub exit_code: i32,
    /// What the bridge observed, in order: the turn end, then the process's
    /// termination when it was reaped.
    pub observations: Vec<TerminalObservation>,
    /// One judgement per observation, for a supervised session; empty for an
    /// unsupervised one.
    pub supervised: Vec<SupervisedExecutionEnd>,
}

impl AcpExecutionEnd {
    /// Whether any observation may close a supervised session's obligation.
    /// Always `false` for an unsupervised session, which has none.
    pub fn obligation_may_close(&self) -> bool {
        self.supervised.iter().any(SupervisedExecutionEnd::obligation_may_close)
    }
}

/// Classify the end of an ACP agent execution.
///
/// `stop_reason` is the `stopReason` of the response to the task's
/// `session/prompt`, if one arrived; `termination` how the process ended,
/// when the bridge reaped it; `exit_code` the code the bridge reports for it
/// (`-1` when none was observed).
///
/// `stop_requested` is whether the execution ended because the bridge was
/// asked to stop it ([`AcpAgentHandle::kill`], [`AcpAgentHandle::wait_for_exit`],
/// [`AcpBridge::stop_agent`] or the handle's drop).
///
/// The wire status:
///
/// - a requested stop publishes `stopped`: someone decided the session stops
///   (Session-Activity-States.md § A stop or a lost execution does not end a
///   session). It is dormant, so a turn end's wait outlives it;
/// - otherwise exit code 0 of a supervised session is a wait for the
///   manager (SS-15, operator decision 2026-11-23): no ACP session completes
///   by itself (SS-16), so it publishes `interrupted`, the dormant status
///   nobody decided, under which the awaiting-input pair the bridge
///   publishes before it stays open (as SS-11 publishes a turn end's later
///   exit); `waits_for_manager` is set;
/// - exit code 0 of an unsupervised session publishes `completed`, the
///   bridge's long-standing rule for an exit that is not otherwise
///   classified;
/// - a non-zero exit or a death by a signal the bridge reaped (`termination`
///   is set) publishes `interrupted`: a lost execution that nobody decided,
///   which is dormant, so a turn end's wait outlives it, whether or not a
///   turn ended before it (Session-Activity-States.md § How an execution
///   ends, decision 2; SS-11, operator decision 2026-11-21);
/// - an end with no observed status (`termination` is `None` and the code is
///   not 0: the bridge killed the agent after its grace period, or could not
///   wait for it) publishes `failed`, as decision 2 keeps an exit whose code
///   was never seen.
///
/// Whether a prompt turn ended plays no part (SS-11): before 2026-11-21 a
/// turn end published `completed`. For a supervised session each observation
/// is judged against the obligation's capability revision
/// ([`judge_execution_end`]).
pub fn classify_acp_execution_end(
    stop_reason: Option<&str>,
    termination: Option<ProcessTermination>,
    exit_code: i32,
    stop_requested: bool,
    supervision: Option<&AcpSupervision>,
) -> AcpExecutionEnd {
    let waits_for_manager = !stop_requested && exit_code == 0 && supervision.is_some();
    let wire_status = if stop_requested {
        SessionStatus::Stopped
    } else if waits_for_manager {
        // SS-15: never `completed`; dormant, so the wait for the manager the
        // bridge parks the session in outlives the execution's end.
        SessionStatus::Interrupted
    } else if exit_code == 0 {
        SessionStatus::Completed
    } else if termination.is_some() {
        // The bridge reaped a non-zero exit or a death by a signal it did not
        // send, and no stop explains it: a lost execution, `interrupted`, so
        // a turn end's wait outlives it (Session-Activity-States.md § How an
        // execution ends, decision 2; SS-11).
        SessionStatus::Interrupted
    } else {
        // No status was observed (the bridge had to kill the agent, or could
        // not wait for it): nothing to read as a crash, so `failed`, as
        // decision 2 keeps an exit whose code was never seen.
        SessionStatus::Failed
    };
    let mut observations = Vec::new();
    if let Some(stop_reason) = stop_reason {
        observations.push(TerminalObservation::TurnEnded {
            signal: format!("acp:session/prompt stopReason={stop_reason}"),
        });
    }
    if let Some(termination) = termination {
        observations.push(TerminalObservation::ProcessExited { termination });
    }
    let supervised = supervision
        .map(|supervision| {
            let registry = ah_recovery_capability::registry();
            observations
                .iter()
                .cloned()
                .map(|observation| {
                    judge_execution_end(registry, &supervision.capability_revision, observation)
                })
                .collect()
        })
        .unwrap_or_default();
    AcpExecutionEnd {
        wire_status,
        waits_for_manager,
        exit_code,
        observations,
        supervised,
    }
}

/// Publishes an execution's [`AcpExecutionEnd`] once. Dropped without a
/// publication (the IO task ended before the session started), it publishes
/// the classification of an execution with no turn end and no observed exit.
struct ExecutionEndPublisher {
    tx: tokio::sync::watch::Sender<Option<Arc<AcpExecutionEnd>>>,
    supervision: Option<AcpSupervision>,
    /// Set when the bridge was asked to stop the execution.
    stop_requested: Arc<AtomicBool>,
}

impl ExecutionEndPublisher {
    fn publish(&self, end: AcpExecutionEnd) {
        self.tx.send_replace(Some(Arc::new(end)));
    }
}

impl Drop for ExecutionEndPublisher {
    fn drop(&mut self) {
        if self.tx.borrow().is_none() {
            self.publish(classify_acp_execution_end(
                None,
                None,
                -1,
                self.stop_requested.load(Ordering::SeqCst),
                self.supervision.as_ref(),
            ));
        }
    }
}

impl Default for AcpAgentSpawnConfig {
    fn default() -> Self {
        Self {
            launch_command: AcpLaunchCommand {
                binary: PathBuf::from("mock-agent"),
                args: Vec::new(),
            },
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            session_id: String::new(),
            prompt: String::new(),
            protocol_version: 1,
            supervision: None,
        }
    }
}

/// Handle to a running ACP agent process.
///
/// Provides methods to send messages to the agent and receive notifications.
/// The process is automatically killed when this handle is dropped.
pub struct AcpAgentHandle {
    /// The session ID for this agent
    session_id: String,

    /// Channel to send JSON-RPC requests/responses to the agent
    request_tx: mpsc::Sender<Value>,

    /// Channel to receive when the agent process exits (wrapped in Option for take)
    exit_rx: Mutex<Option<oneshot::Receiver<i32>>>,

    /// Shutdown signal sender
    shutdown_tx: Mutex<Option<broadcast::Sender<()>>>,

    /// Join handle for the IO task
    io_task: Mutex<Option<tokio::task::JoinHandle<()>>>,

    /// The underlying child process (kept for kill on drop)
    child: Arc<Mutex<Option<Child>>>,

    /// The classification of the execution's end, once it ended.
    execution_end: tokio::sync::watch::Receiver<Option<Arc<AcpExecutionEnd>>>,

    /// Set by every request to stop the agent, so its end is classified as a
    /// stop and not as a failure ([`classify_acp_execution_end`]).
    stop_requested: Arc<AtomicBool>,
}

impl AcpAgentHandle {
    /// Get the session ID for this agent
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Send a JSON-RPC message to the agent
    pub async fn send(&self, message: Value) -> Result<()> {
        self.request_tx.send(message).await.context("Failed to send message to agent")
    }

    /// Wait for the agent process to exit and return its exit code
    pub async fn wait_for_exit(&self) -> Result<i32> {
        // Signal shutdown
        self.stop_requested.store(true, Ordering::SeqCst);
        if let Some(tx) = self.shutdown_tx.lock().await.take() {
            let _ = tx.send(());
        }

        // Take the exit receiver
        let exit_rx = self.exit_rx.lock().await.take().context("Exit receiver already taken")?;

        // Wait for exit
        exit_rx.await.context("Agent process did not exit cleanly")
    }

    /// Wait until the execution ends by itself (the agent closes its output
    /// or the process exits) and return how the bridge classified that end.
    /// A turn end does not end the execution: the agent waits for input
    /// (SS-11). Unlike [`Self::wait_for_exit`], this does not ask the IO task
    /// to shut down.
    pub async fn execution_end(&self) -> Result<AcpExecutionEnd> {
        let mut rx = self.execution_end.clone();
        let end = rx
            .wait_for(Option::is_some)
            .await
            .context("the ACP IO task ended without classifying the execution's end")?;
        Ok(end.as_deref().cloned().expect("waited for a published end"))
    }

    /// Kill the agent process
    pub async fn kill(&self) -> Result<()> {
        self.stop_requested.store(true, Ordering::SeqCst);
        let mut child_guard = self.child.lock().await;
        if let Some(ref mut child) = *child_guard {
            child.kill().await.context("Failed to kill agent process")?;
        }
        Ok(())
    }

    /// Check if the agent process is still running
    pub async fn is_running(&self) -> bool {
        let mut child_guard = self.child.lock().await;
        if let Some(ref mut child) = *child_guard {
            matches!(child.try_wait(), Ok(None))
        } else {
            false
        }
    }
}

impl Drop for AcpAgentHandle {
    fn drop(&mut self) {
        // Signal shutdown - use try_lock since we're in sync drop context
        self.stop_requested.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.shutdown_tx.try_lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(());
            }
        }

        // Abort IO task
        if let Ok(mut guard) = self.io_task.try_lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
    }
}

/// Bridge between REST Server and ACP agents.
///
/// This struct manages the lifecycle of spawned agent processes and
/// handles the ACP protocol communication.
pub struct AcpBridge {
    /// The ACP client that handles agent requests
    client: Arc<RestAcpClient>,

    /// Session store for broadcasting notifications
    session_store: Arc<dyn SessionStore>,

    /// Active agent handles keyed by session ID
    agents: Arc<Mutex<std::collections::HashMap<String, Arc<AcpAgentHandle>>>>,
}

impl AcpBridge {
    /// Create a new ACP bridge with the given client and session store.
    pub fn new(session_store: Arc<dyn SessionStore>) -> Self {
        let client = RestAcpClient::with_config(RestAcpClientConfig {
            auto_approve_permissions: true,
            ..Default::default()
        });

        Self {
            client,
            session_store,
            agents: Arc::new(Mutex::new(std::collections::HashMap::new())),
        }
    }

    /// Create a new ACP bridge with a custom client.
    pub fn with_client(client: Arc<RestAcpClient>, session_store: Arc<dyn SessionStore>) -> Self {
        Self {
            client,
            session_store,
            agents: Arc::new(Mutex::new(std::collections::HashMap::new())),
        }
    }

    /// Get the ACP client for this bridge.
    pub fn client(&self) -> Arc<RestAcpClient> {
        Arc::clone(&self.client)
    }

    /// Spawn an ACP agent process and return a handle to it.
    ///
    /// This performs the full initialization sequence:
    /// 1. Spawn the process with piped stdin/stdout
    /// 2. Send the initialize request
    /// 3. Start the IO tasks for reading/writing
    /// 4. Register the session working directory with the client
    pub async fn spawn_agent(&self, config: AcpAgentSpawnConfig) -> Result<Arc<AcpAgentHandle>> {
        info!(
            session_id = %config.session_id,
            command = %config.launch_command.to_command_string(),
            working_dir = %config.working_dir.display(),
            "Spawning ACP agent process"
        );

        // Spawn the process. The working directory is pinned as the OS cwd AND
        // as `$PWD`: an ACP agent binary is routinely an npm launcher or a shell
        // wrapper around a Node/Bun CLI, and those resolve their project root
        // from `$PWD`. See `ah_core::child_working_dir`.
        let mut command = acp_agent_command(&config.launch_command.binary);
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut command, &config.working_dir);
        let mut child = command
            .args(&config.launch_command.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| {
                format!(
                    "Failed to spawn agent process: {}",
                    config.launch_command.to_command_string()
                )
            })?;

        // Extract stdin/stdout
        let stdin = child.stdin.take().context("Failed to get agent stdin")?;
        let stdout = child.stdout.take().context("Failed to get agent stdout")?;

        // Register session working directory with the client
        self.client
            .register_session_working_dir(&config.session_id, config.working_dir.clone())
            .await?;

        // Create channels for communication
        let (request_tx, request_rx) = mpsc::channel::<Value>(64);
        let (exit_tx, exit_rx) = oneshot::channel::<i32>();
        let (shutdown_tx, _) = broadcast::channel::<()>(1);
        let (execution_end_tx, execution_end_rx) = tokio::sync::watch::channel(None);
        let stop_requested = Arc::new(AtomicBool::new(false));
        let execution_end = ExecutionEndPublisher {
            tx: execution_end_tx,
            supervision: config.supervision.clone(),
            stop_requested: Arc::clone(&stop_requested),
        };

        // Wrap child in Arc<Mutex> for sharing
        let child = Arc::new(Mutex::new(Some(child)));

        // Create the handle
        let handle = Arc::new(AcpAgentHandle {
            session_id: config.session_id.clone(),
            request_tx,
            exit_rx: Mutex::new(Some(exit_rx)),
            shutdown_tx: Mutex::new(Some(shutdown_tx.clone())),
            io_task: Mutex::new(None),
            child: Arc::clone(&child),
            execution_end: execution_end_rx,
            stop_requested,
        });

        // Start the IO task
        let io_handle = self.start_io_task(
            config.clone(),
            stdin,
            stdout,
            request_rx,
            exit_tx,
            shutdown_tx.subscribe(),
            Arc::clone(&child),
            execution_end,
        );

        // Store the handle
        let mut agents = self.agents.lock().await;
        agents.insert(config.session_id.clone(), Arc::clone(&handle));

        // Update the handle with the IO task (we need to work around the Arc)
        // For now, we'll spawn it separately and not track it directly
        tokio::spawn(io_handle);

        Ok(handle)
    }

    /// Start the IO task that handles communication with the agent.
    #[allow(clippy::too_many_arguments)]
    fn start_io_task(
        &self,
        config: AcpAgentSpawnConfig,
        stdin: tokio::process::ChildStdin,
        stdout: tokio::process::ChildStdout,
        mut request_rx: mpsc::Receiver<Value>,
        exit_tx: oneshot::Sender<i32>,
        mut shutdown_rx: broadcast::Receiver<()>,
        child: Arc<Mutex<Option<Child>>>,
        execution_end: ExecutionEndPublisher,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let session_store = Arc::clone(&self.session_store);
        let client = Arc::clone(&self.client);
        let session_id = config.session_id.clone();
        let working_dir = config.working_dir.clone();

        async move {
            // Publishes the execution's end however this task ends.
            let execution_end = execution_end;
            // The session's ACP terminals; dropped (and their commands killed)
            // when this IO task ends.
            let terminals = BridgeTerminals::new();

            // Create framed writer for stdin
            let mut stdin_writer = FramedWrite::new(stdin, LinesCodec::new());

            // Create reader for stdout
            let stdout_reader = BufReader::new(stdout);
            let mut lines = stdout_reader.lines();

            // Send initialize request
            let init_request = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": config.protocol_version,
                    // The client capabilities the bridge serves in
                    // `handle_agent_request`: the `fs/*` methods and the
                    // `terminal/*` methods. `loadSession`,
                    // `promptCapabilities` and `mcpCapabilities` are AGENT
                    // capabilities (ACP initialization), so they are not
                    // sent here.
                    "clientCapabilities": {
                        "fs": {"readTextFile": true, "writeTextFile": true},
                        "terminal": true
                    }
                }
            });

            if let Err(e) = stdin_writer.send(init_request.to_string()).await {
                error!(session_id = %session_id, error = %e, "Failed to send initialize request");
                let _ = exit_tx.send(-1);
                return;
            }

            debug!(session_id = %session_id, "Sent initialize request");

            // Read initialize response
            let init_response = match lines.next_line().await {
                Ok(Some(line)) => {
                    debug!(session_id = %session_id, response = %line, "Received initialize response");
                    match serde_json::from_str::<Value>(&line) {
                        Ok(v) => v,
                        Err(e) => {
                            error!(session_id = %session_id, error = %e, "Failed to parse initialize response");
                            let _ = exit_tx.send(-1);
                            return;
                        }
                    }
                }
                Ok(None) => {
                    error!(session_id = %session_id, "Agent closed before initialize response");
                    let _ = exit_tx.send(-1);
                    return;
                }
                Err(e) => {
                    error!(session_id = %session_id, error = %e, "Error reading initialize response");
                    let _ = exit_tx.send(-1);
                    return;
                }
            };

            // Check for error in response
            if init_response.get("error").is_some() {
                error!(
                    session_id = %session_id,
                    error = %init_response,
                    "Agent returned error on initialize"
                );
                let _ = exit_tx.send(-1);
                return;
            }

            info!(session_id = %session_id, "Agent initialized successfully");

            // Send session/new request to start the session.
            // Note: session/new is a REQUEST (has id), not a notification.
            // The agent will respond with session ID and configuration.
            // Reference: crates/ah-agents/src/acp_session.rs lines 395-419
            let session_new = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 2,  // Use id=2 (initialize was id=1)
                "method": "session/new",
                "params": {
                    "cwd": config.working_dir.display().to_string(),
                    "mcpServers": [],
                    "meta": {
                        "sessionId": &session_id
                    }
                }
            });

            if let Err(e) = stdin_writer.send(session_new.to_string()).await {
                error!(session_id = %session_id, error = %e, "Failed to send session/new");
                let _ = exit_tx.send(-1);
                return;
            }

            debug!(session_id = %session_id, "Sent session/new request");

            // Read session/new response - agent may send requests while we wait
            // (like terminal/create, file reads, etc.)
            let mut pending_messages: Vec<String> = Vec::new();

            let session_new_response = loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        debug!(session_id = %session_id, line = %line, "Received message during session/new");

                        // Check if this is our session/new response (id=2)
                        if let Ok(val) = serde_json::from_str::<Value>(&line) {
                            // Check for response with id=2
                            if val.get("id") == Some(&serde_json::json!(2))
                                && (val.get("result").is_some() || val.get("error").is_some())
                            {
                                break line;
                            }

                            // Check if it's a request we need to handle
                            if let (Some(method), Some(id)) =
                                (val.get("method").and_then(|m| m.as_str()), val.get("id"))
                            {
                                debug!(session_id = %session_id, method = %method, "Received agent request during session/new");
                                let params = val.get("params").cloned().unwrap_or(Value::Null);

                                // Handle the request
                                let response = Self::handle_agent_request(
                                    &session_id,
                                    method,
                                    params,
                                    &working_dir,
                                    &terminals,
                                )
                                .await;

                                // Send response
                                let response_msg = match response {
                                    Ok(result) => serde_json::json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": result
                                    }),
                                    Err(e) => serde_json::json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": {
                                            "code": -32603,
                                            "message": e.to_string()
                                        }
                                    }),
                                };

                                if let Err(e) = stdin_writer.send(response_msg.to_string()).await {
                                    error!(session_id = %session_id, error = %e, "Failed to send response during session/new");
                                }
                                continue;
                            }

                            // Not a response or request we handle - it's likely a notification
                            // Save it for processing after session/new completes
                            pending_messages.push(line);
                        }
                    }
                    Ok(None) => {
                        error!(session_id = %session_id, "Agent closed before session/new response");
                        let _ = exit_tx.send(-1);
                        return;
                    }
                    Err(e) => {
                        error!(session_id = %session_id, error = %e, "Error reading session/new response");
                        let _ = exit_tx.send(-1);
                        return;
                    }
                }
            };

            debug!(session_id = %session_id, response = %session_new_response, "Received session/new response");

            // Parse session/new response to extract agent's session ID.
            // The agent may use a different session ID internally, so we need to use that
            // when sending subsequent requests like session/prompt.
            // Reference: crates/ah-agents/src/acp_session.rs lines 481-504
            let agent_session_id =
                if let Ok(response_val) = serde_json::from_str::<Value>(&session_new_response) {
                    // Check for error in response
                    if response_val.get("error").is_some() {
                        error!(
                            session_id = %session_id,
                            error = %response_val,
                            "Agent returned error on session/new"
                        );
                        let _ = exit_tx.send(-1);
                        return;
                    }

                    // Extract agent's session ID from result
                    response_val
                        .get("result")
                        .and_then(|r| r.get("sessionId"))
                        .and_then(|s| s.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| session_id.clone())
                } else {
                    session_id.clone()
                };

            if agent_session_id != session_id {
                debug!(
                    session_id = %session_id,
                    agent_session_id = %agent_session_id,
                    "Agent returned different session ID, will use agent's session ID for prompt"
                );
            }

            info!(session_id = %session_id, "Session started successfully");

            // Emit status event
            let _ = session_store
                .add_session_event(
                    &session_id,
                    SessionEvent::status(
                        SessionStatus::Running,
                        chrono::Utc::now().timestamp_millis() as u64,
                    ),
                )
                .await;

            // Process any pending messages that arrived during session/new handshake
            let mut next_id: i64 = 100;
            let mut pending_requests: std::collections::HashMap<i64, String> =
                std::collections::HashMap::new();
            // The `stopReason` of the response to our `session/prompt`, once
            // it arrives: the end of the task's prompt turn.
            let mut stop_reason: Option<String> = None;

            for msg in pending_messages {
                match Self::handle_agent_message(
                    &msg,
                    &session_id,
                    &working_dir,
                    &terminals,
                    &session_store,
                    &mut stdin_writer,
                    &mut next_id,
                    &mut pending_requests,
                    &mut stop_reason,
                )
                .await
                {
                    Ok(_) => {}
                    Err(e) => {
                        warn!(session_id = %session_id, error = %e, "Error handling pending message");
                    }
                }
            }

            // Send session/prompt to start the agent working on the task.
            // For agents with loadSession=true, this is when they actually process the prompt.
            // ACP protocol requires prompt to be Vec<ContentBlock>, not plain strings.
            // ContentBlock::Text format: {"type": "text", "text": "..."}
            // Use the agent's session ID, not our internal session ID.
            // Reference: crates/ah-agents/src/acp_session.rs lines 605-620
            let prompt_request = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 3,  // Use id=3 (initialize=1, session/new=2, prompt=3)
                "method": "session/prompt",
                "params": {
                    "sessionId": &agent_session_id,
                    "prompt": [{
                        "type": "text",
                        "text": config.prompt
                    }]
                }
            });

            if let Err(e) = stdin_writer.send(prompt_request.to_string()).await {
                error!(session_id = %session_id, error = %e, "Failed to send session/prompt");
                let _ = exit_tx.send(-1);
                return;
            }

            if let Err(e) = session_store
                .add_session_event(
                    &session_id,
                    Self::prompt_to_user_input_event(&config.prompt),
                )
                .await
            {
                warn!(
                    session_id = %session_id,
                    error = %e,
                    "Failed to record outbound ACP session/prompt as UserInput event"
                );
            }

            debug!(session_id = %session_id, "Sent session/prompt request");

            // Track the session/prompt request so we can recognize the response with stopReason.
            // When we receive the response, handle_agent_message returns Ok(false): the turn ended.
            pending_requests.insert(3, "session/prompt".to_string());

            // We don't wait for the prompt response immediately - the agent will
            // send notifications (session/update) as it processes the prompt,
            // and eventually respond when done. We handle all of this in the main IO loop.

            // The prompt turn's end (`stop_reason` above) is kept for the
            // supervised judgement of the execution's end. It does not end the
            // execution: an ACP agent waits for its next prompt after a turn,
            // and the session waits for the operator (SS-11).

            // Main IO loop
            loop {
                tokio::select! {
                    // Handle outgoing requests from the handle
                    Some(msg) = request_rx.recv() => {
                        if let Err(e) = stdin_writer.send(msg.to_string()).await {
                            error!(session_id = %session_id, error = %e, "Failed to send message to agent");
                            break;
                        }
                    }

                    // Handle incoming messages from the agent
                    line_result = lines.next_line() => {
                        match line_result {
                            Ok(Some(line)) => {
                                match Self::handle_agent_message(
                                    &line,
                                    &session_id,
                                    &working_dir,
                                    &terminals,
                                    &session_store,
                                    &mut stdin_writer,
                                    &mut next_id,
                                    &mut pending_requests,
                                    &mut stop_reason,
                                ).await {
                                    Ok(true) => {
                                        // Continue processing
                                    }
                                    Ok(false) => {
                                        // The prompt turn ended (received
                                        // stopReason): a wait for the
                                        // operator, never a completion
                                        // (SS-11). The session is parked as
                                        // every recorder parks a turn end
                                        // (Session-Activity-States.md § States,
                                        // kind (b)) and the agent keeps
                                        // running until it exits or is
                                        // stopped.
                                        info!(
                                            session_id = %session_id,
                                            stop_reason = ?stop_reason,
                                            "ACP prompt turn ended; the session awaits input"
                                        );
                                        let now = chrono::Utc::now().timestamp_millis() as u64;
                                        for event in SessionEvent::awaiting_input_pair(
                                            ACP_TURN_END_REQUEST,
                                            AwaitingInputKind::TurnEnded,
                                            now,
                                        ) {
                                            if let Err(e) = session_store
                                                .add_session_event(&session_id, event)
                                                .await
                                            {
                                                warn!(
                                                    session_id = %session_id,
                                                    error = %e,
                                                    "Failed to record the ACP turn end's wait"
                                                );
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        warn!(session_id = %session_id, error = %e, "Error handling agent message");
                                    }
                                }
                            }
                            Ok(None) => {
                                info!(session_id = %session_id, "Agent closed stdout (EOF)");
                                break;
                            }
                            Err(e) => {
                                error!(session_id = %session_id, error = %e, "Error reading from agent");
                                break;
                            }
                        }
                    }

                    // Handle shutdown signal
                    _ = shutdown_rx.recv() => {
                        info!(session_id = %session_id, "Received shutdown signal");
                        execution_end.stop_requested.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            }

            // Clean up and get exit code. The termination is kept only when
            // the process was reaped here: a process the bridge had to kill,
            // or could not wait for, was not observed to end by itself.
            let (exit_code, termination) = {
                let mut child_guard = child.lock().await;
                if let Some(ref mut c) = *child_guard {
                    // Try to wait for exit, or kill if needed
                    match tokio::time::timeout(std::time::Duration::from_secs(5), c.wait()).await {
                        Ok(Ok(status)) => (
                            status.code().unwrap_or(-1),
                            ProcessTermination::from_exit_status(status),
                        ),
                        Ok(Err(e)) => {
                            warn!(session_id = %session_id, error = %e, "Error waiting for agent");
                            (-1, None)
                        }
                        Err(_) => {
                            warn!(session_id = %session_id, "Timeout waiting for agent, killing");
                            let _ = c.kill().await;
                            (-1, None)
                        }
                    }
                } else {
                    (0, None)
                }
            };

            // Unregister session
            client.unregister_session(&session_id).await;

            // Emit the session's status (`classify_acp_execution_end`): a
            // requested stop is `stopped`, an exit 0 `completed` (a
            // supervised session's: a wait for the manager, `interrupted`,
            // SS-15), a reaped non-zero exit or signal death `interrupted`,
            // an end with no observed status `failed`; a turn end plays no
            // part (SS-11). A supervised session's obligation is judged apart
            // from it and stays open on every one of them (§8).
            let end = classify_acp_execution_end(
                stop_reason.as_deref(),
                termination,
                exit_code,
                execution_end.stop_requested.load(Ordering::SeqCst),
                execution_end.supervision.as_ref(),
            );
            for judged in &end.supervised {
                info!(
                    session_id = %session_id,
                    observation = %judged.observation,
                    capability_revision = %judged.capability_revision,
                    obligation_may_close = judged.obligation_may_close(),
                    cause = ?judged.evidence.as_ref().and_then(|e| e.recovery_cause()),
                    "supervised ACP execution end judged"
                );
            }

            if end.waits_for_manager {
                // SS-15: the session waits for the manager or the operator,
                // with an inbox item that says why. The reason is also the
                // `interrupted` session's failure reason.
                let now = chrono::Utc::now().timestamp_millis() as u64;
                for event in SessionEvent::zero_exit_without_proof_wait(now) {
                    if let Err(e) = session_store.add_session_event(&session_id, event).await {
                        warn!(
                            session_id = %session_id,
                            error = %e,
                            "Failed to record the wait of an exit 0 without a completion proof"
                        );
                    }
                }
            }
            let _ = session_store
                .add_session_event(
                    &session_id,
                    SessionEvent::status(
                        end.wire_status.clone(),
                        chrono::Utc::now().timestamp_millis() as u64,
                    ),
                )
                .await;
            execution_end.publish(end);

            let _ = exit_tx.send(exit_code);
            info!(session_id = %session_id, exit_code, "Agent process exited");
        }
    }

    /// Handle an incoming JSON-RPC message from the agent.
    ///
    /// Returns `Ok(true)` to continue processing, `Ok(false)` to signal session completion.
    #[allow(clippy::too_many_arguments)]
    async fn handle_agent_message(
        line: &str,
        session_id: &str,
        working_dir: &PathBuf,
        terminals: &BridgeTerminals,
        session_store: &Arc<dyn SessionStore>,
        stdin_writer: &mut FramedWrite<tokio::process::ChildStdin, LinesCodec>,
        next_id: &mut i64,
        pending_requests: &mut std::collections::HashMap<i64, String>,
        stop_reason_out: &mut Option<String>,
    ) -> Result<bool> {
        let msg: Value = serde_json::from_str(line).context("Failed to parse JSON-RPC message")?;

        debug!(session_id = %session_id, msg = %msg, "Received message from agent");

        // Check if this is a response to a pending request. A message that
        // names a `method` is a request from the agent, never a response: the
        // agent numbers its own requests from 0, so its `terminal/output` poll
        // with id 3 must not be taken for the response to our `session/prompt`
        // (id 3). Taking it swallowed the agent's request (it was never
        // answered) and the real prompt response was then ignored, leaving
        // the session running forever.
        if let (Some(id), None) = (msg.get("id"), msg.get("method")) {
            if let Some(id_num) = id.as_i64() {
                if let Some(method) = pending_requests.remove(&id_num) {
                    // This is a response to a request we sent
                    debug!(session_id = %session_id, id = id_num, method = %method, "Received response");

                    // Check if this is the session/prompt response with stopReason
                    if method == "session/prompt" {
                        if let Some(result) = msg.get("result") {
                            if let Some(stop_reason) = result.get("stopReason") {
                                info!(
                                    session_id = %session_id,
                                    stop_reason = %stop_reason,
                                    "Agent completed with stopReason"
                                );
                                *stop_reason_out = Some(
                                    stop_reason
                                        .as_str()
                                        .map(str::to_string)
                                        .unwrap_or_else(|| stop_reason.to_string()),
                                );
                                // Signal session completion
                                return Ok(false);
                            }
                        }
                    }
                    return Ok(true);
                }
            }
        }

        // Check if this is a request (has method and id)
        if let (Some(method), Some(id)) =
            (msg.get("method").and_then(|m| m.as_str()), msg.get("id"))
        {
            debug!(session_id = %session_id, method = %method, "Received agent request");
            let params = msg.get("params").cloned().unwrap_or(Value::Null);

            // Handle the request based on method
            let response =
                Self::handle_agent_request(session_id, method, params, working_dir, terminals)
                    .await;

            // Send response back to agent
            let response_msg = match response {
                Ok(result) => serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": result
                }),
                Err(e) => serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32603,
                        "message": e.to_string()
                    }
                }),
            };

            stdin_writer
                .send(response_msg.to_string())
                .await
                .context("Failed to send response to agent")?;

            return Ok(true);
        }

        // Check if this is a notification (has method but no id)
        if let Some(method) = msg.get("method").and_then(|m| m.as_str()) {
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            Self::handle_agent_notification(session_id, method, params, session_store, next_id)
                .await?;
            return Ok(true);
        }

        debug!(session_id = %session_id, "Ignoring unrecognized message format");
        Ok(true)
    }

    /// Handle a request from the agent (method with id).
    ///
    /// This method handles file and permission requests directly rather than going
    /// through the RestAcpClient trait, because the trait methods return !Send futures
    /// which cannot be used in tokio::spawn contexts.
    async fn handle_agent_request(
        session_id: &str,
        method: &str,
        params: Value,
        working_dir: &PathBuf,
        terminals: &BridgeTerminals,
    ) -> Result<Value> {
        debug!(session_id = %session_id, method = %method, "Handling agent request");

        match method {
            // Handle both camelCase (legacy) and snake_case (ACP spec) method names
            // ACP spec: https://agentclientprotocol.com/protocol/file-system
            "readTextFile" | "fs/read_text_file" => {
                let path_str = params
                    .get("path")
                    .and_then(|p| p.as_str())
                    .ok_or_else(|| anyhow::anyhow!("Missing path in readTextFile"))?;

                let path = PathBuf::from(path_str);
                let resolved = if path.is_absolute() {
                    path
                } else {
                    working_dir.join(path)
                };

                // Validate path is within working directory
                let canonical = dunce::canonicalize(&resolved).with_context(|| {
                    format!("Failed to canonicalize path: {}", resolved.display())
                })?;
                let canonical_working_dir = dunce::canonicalize(working_dir)?;
                if !canonical.starts_with(&canonical_working_dir) {
                    return Err(anyhow::anyhow!("Path traversal attempt detected"));
                }

                let content = tokio::fs::read_to_string(&canonical)
                    .await
                    .with_context(|| format!("Failed to read file: {}", canonical.display()))?;

                // Apply line offset and limit if specified
                let content = if params.get("line").is_some() || params.get("limit").is_some() {
                    let lines: Vec<&str> = content.lines().collect();
                    let start = params
                        .get("line")
                        .and_then(|l| l.as_u64())
                        .map(|l| l as usize)
                        .unwrap_or(0);
                    let end = params
                        .get("limit")
                        .and_then(|l| l.as_u64())
                        .map(|l| start + l as usize)
                        .unwrap_or(lines.len());

                    lines
                        .get(start..end.min(lines.len()))
                        .map(|slice| slice.join("\n"))
                        .unwrap_or_default()
                } else {
                    content
                };

                Ok(serde_json::json!({
                    "content": content
                }))
            }

            // Handle both camelCase (legacy) and snake_case (ACP spec) method names
            // ACP spec: https://agentclientprotocol.com/protocol/file-system
            "writeTextFile" | "fs/write_text_file" => {
                let path_str = params
                    .get("path")
                    .and_then(|p| p.as_str())
                    .ok_or_else(|| anyhow::anyhow!("Missing path in writeTextFile"))?;
                let content = params
                    .get("content")
                    .and_then(|c| c.as_str())
                    .ok_or_else(|| anyhow::anyhow!("Missing content in writeTextFile"))?;

                let path = PathBuf::from(path_str);
                let resolved = if path.is_absolute() {
                    path
                } else {
                    working_dir.join(path)
                };

                // Ensure parent directory exists
                if let Some(parent) = resolved.parent() {
                    if !parent.exists() {
                        tokio::fs::create_dir_all(parent).await?;
                    }
                }

                // Validate path is within working directory
                let parent = resolved.parent().ok_or_else(|| anyhow::anyhow!("Invalid path"))?;
                let canonical_parent = dunce::canonicalize(parent)?;
                let canonical_working_dir = dunce::canonicalize(working_dir)?;
                if !canonical_parent.starts_with(&canonical_working_dir) {
                    return Err(anyhow::anyhow!("Path traversal attempt detected"));
                }

                tokio::fs::write(&resolved, content)
                    .await
                    .with_context(|| format!("Failed to write file: {}", resolved.display()))?;

                Ok(serde_json::json!({}))
            }

            // ACP terminals (spec method names), run in the session's
            // working directory. See `acp_bridge_terminals`. These are
            // answered inline, so `terminal/wait_for_exit` holds the bridge's
            // read loop until the command exits; agents that need to keep
            // talking while a command runs poll `terminal/output` instead.
            "terminal/create" => terminals.create(session_id, &params, working_dir).await,
            "terminal/output" => terminals.output(&params).await,
            "terminal/wait_for_exit" => terminals.wait_for_exit(&params).await,
            "terminal/kill" => terminals.kill(&params).await,
            "terminal/release" => terminals.release(&params).await,

            "createTerminal" => {
                let command = params
                    .get("command")
                    .and_then(|c| c.as_str())
                    .ok_or_else(|| anyhow::anyhow!("Missing command in createTerminal"))?;
                let args: Vec<String> = params
                    .get("args")
                    .and_then(|a| a.as_array())
                    .map(|arr| {
                        arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()
                    })
                    .unwrap_or_default();

                // For now, we'll execute the command and return output directly
                // A full implementation would manage terminal IDs and async output
                let output = create_terminal_command(command)
                    .args(&args)
                    .current_dir(working_dir)
                    .output()
                    .await
                    .with_context(|| format!("Failed to execute command: {}", command))?;

                // Generate a simple terminal ID
                let terminal_id = format!(
                    "{}-term-{}",
                    session_id,
                    chrono::Utc::now().timestamp_millis()
                );

                info!(
                    session_id = %session_id,
                    terminal_id = %terminal_id,
                    command = %command,
                    exit_code = ?output.status.code(),
                    "Terminal command executed"
                );

                Ok(serde_json::json!({
                    "terminalId": terminal_id,
                    // Include output directly for simple commands
                    "output": String::from_utf8_lossy(&output.stdout).to_string() +
                              String::from_utf8_lossy(&output.stderr).as_ref(),
                    "exitStatus": {
                        "exitCode": output.status.code()
                    }
                }))
            }

            "terminalOutput" => {
                // For simplified implementation, terminal output is returned at creation time
                // A full implementation would track terminals by ID
                let _terminal_id = params
                    .get("terminalId")
                    .and_then(|t| t.as_str())
                    .ok_or_else(|| anyhow::anyhow!("Missing terminalId in terminalOutput"))?;

                Ok(serde_json::json!({
                    "output": "",
                    "truncated": false,
                    "exitStatus": null
                }))
            }

            "waitForTerminalExit" => {
                // For simplified implementation, commands complete synchronously
                let _terminal_id = params
                    .get("terminalId")
                    .and_then(|t| t.as_str())
                    .ok_or_else(|| anyhow::anyhow!("Missing terminalId in waitForTerminalExit"))?;

                Ok(serde_json::json!({
                    "exitStatus": {
                        "exitCode": 0,
                        "signal": null
                    }
                }))
            }

            "killTerminalCommand" | "releaseTerminal" => {
                // For simplified implementation, these are no-ops
                // Commands complete synchronously at creation time
                Ok(serde_json::json!({}))
            }

            "requestPermission" => {
                // For now, auto-approve all permissions by returning the first option
                let options = params.get("options").and_then(|o| o.as_array());

                if let Some(options) = options {
                    if let Some(first_option) = options.first() {
                        if let Some(option_id) = first_option.get("id").and_then(|id| id.as_str()) {
                            return Ok(serde_json::json!({
                                "outcome": {
                                    "selected": {
                                        "optionId": option_id
                                    }
                                }
                            }));
                        }
                    }
                }

                Ok(serde_json::json!({
                    "outcome": {
                        "cancelled": {}
                    }
                }))
            }

            _ => {
                warn!(session_id = %session_id, method = %method, "Unknown agent request method");
                Err(anyhow::anyhow!("Method not found: {}", method))
            }
        }
    }

    /// Handle a notification from the agent (method without id).
    async fn handle_agent_notification(
        session_id: &str,
        method: &str,
        params: Value,
        session_store: &Arc<dyn SessionStore>,
        _next_id: &mut i64,
    ) -> Result<()> {
        debug!(session_id = %session_id, method = %method, "Handling agent notification");

        match method {
            "session/update" | "sessionUpdate" => {
                // Extract the update type and content
                let update = params.get("update").unwrap_or(&params);

                // Convert to session event and broadcast
                let event =
                    Self::session_update_to_event(session_id, update).unwrap_or_else(|| {
                        SessionEvent::log(
                            SessionLogLevel::Debug,
                            format!("session/update: {}", update),
                            None,
                            chrono::Utc::now().timestamp_millis() as u64,
                        )
                    });

                session_store.add_session_event(session_id, event).await?;
            }

            "$/progress" | "progress" => {
                // Progress notifications - convert to log events
                let message =
                    params.get("message").and_then(|m| m.as_str()).unwrap_or("Progress update");

                let event = SessionEvent::log(
                    SessionLogLevel::Info,
                    message.to_string(),
                    None,
                    chrono::Utc::now().timestamp_millis() as u64,
                );

                session_store.add_session_event(session_id, event).await?;
            }

            _ => {
                debug!(session_id = %session_id, method = %method, "Ignoring unknown notification");
            }
        }

        Ok(())
    }

    /// Convert a session/update notification to a SessionEvent.
    fn session_update_to_event(session_id: &str, update: &Value) -> Option<SessionEvent> {
        let ts = chrono::Utc::now().timestamp_millis() as u64;
        Self::session_update_to_event_at(session_id, update, ts)
    }

    /// [`Self::session_update_to_event`] stamped `ts`: the Manager's ACP host
    /// records its forks' tool calls with it, on the server's clock
    /// (`crate::manager_acp_recorder`).
    pub(crate) fn session_update_to_event_at(
        session_id: &str,
        update: &Value,
        ts: u64,
    ) -> Option<SessionEvent> {
        // Check for various update types
        if let Some(session_update) = update.get("sessionUpdate").and_then(|u| u.as_str()) {
            match session_update {
                "agent_message_chunk" => {
                    // Check if this is a file edit (mock-agent marks edits with _meta.is_file_edit)
                    if let Some(content) = update.get("content") {
                        if let Some(meta) = content.get("_meta") {
                            if meta.get("is_file_edit").and_then(|v| v.as_bool()).unwrap_or(false) {
                                let file_path = meta
                                    .get("file_path")
                                    .and_then(|p| p.as_str())
                                    .unwrap_or("")
                                    .as_bytes()
                                    .to_vec();
                                let lines_added =
                                    meta.get("lines_added").and_then(|v| v.as_u64()).unwrap_or(0)
                                        as usize;
                                let lines_removed =
                                    meta.get("lines_removed").and_then(|v| v.as_u64()).unwrap_or(0)
                                        as usize;

                                return Some(SessionEvent::FileEdit(SessionFileEditEvent {
                                    file_path,
                                    lines_added,
                                    lines_removed,
                                    description: None,
                                    timestamp: ts,
                                }));
                            }
                        }

                        // Not a file edit - extract text content as log event
                        if let Some(text) = content.get("text").and_then(|t| t.as_str()) {
                            return Some(SessionEvent::log(
                                SessionLogLevel::Info,
                                format!("assistant: {}", text),
                                None,
                                ts,
                            ));
                        }
                    }
                }

                "tool_call" | "tool_call_start" => {
                    // Extract tool call info from the update
                    // Mock-agent sends: { "title": "Read", "toolCallId": "read-config-1", "rawInput": {...} }
                    let tool_name = update
                        .get("title")
                        .and_then(|t| t.as_str())
                        .or_else(|| {
                            update
                                .get("toolCall")
                                .and_then(|tc| tc.get("name"))
                                .and_then(|n| n.as_str())
                        })
                        .unwrap_or("unknown");

                    let tool_call_id = update
                        .get("toolCallId")
                        .and_then(|id| id.as_str())
                        .or_else(|| {
                            update
                                .get("toolCall")
                                .and_then(|tc| tc.get("id"))
                                .and_then(|id| id.as_str())
                        })
                        .unwrap_or("unknown");

                    // Tool arguments may be in "rawInput" or "toolCall.input"
                    let tool_args = update
                        .get("rawInput")
                        .or_else(|| update.get("toolCall").and_then(|tc| tc.get("input")))
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "{}".to_string());

                    let status = update
                        .get("status")
                        .and_then(|s| s.as_str())
                        .map(|s| match s {
                            "completed" => SessionToolStatus::Completed,
                            "error" | "failed" => SessionToolStatus::Failed,
                            _ => SessionToolStatus::Started,
                        })
                        .unwrap_or(SessionToolStatus::Started);

                    return Some(SessionEvent::tool_use(
                        tool_name.to_string(),
                        tool_args,
                        tool_call_id.to_string(),
                        status,
                        ts,
                    ));
                }

                "tool_call_update" | "tool_call_end" => {
                    // tool_call_update with status=completed indicates tool result
                    let tool_call_id = update
                        .get("toolCallId")
                        .and_then(|id| id.as_str())
                        .or_else(|| {
                            update
                                .get("toolCall")
                                .and_then(|tc| tc.get("id"))
                                .and_then(|id| id.as_str())
                        })
                        .unwrap_or("unknown");

                    let status = update
                        .get("status")
                        .and_then(|s| s.as_str())
                        .map(|s| match s {
                            "completed" => SessionToolStatus::Completed,
                            "error" | "failed" => SessionToolStatus::Failed,
                            _ => SessionToolStatus::Completed,
                        })
                        .unwrap_or(SessionToolStatus::Completed);

                    // Extract output if available. ACP carries a terminal's
                    // output as text `content` blocks (mock-agent streams each
                    // `terminal/output` delta that way), so read those when
                    // there is no legacy `output` field.
                    let output = update
                        .get("output")
                        .map(|v| v.to_string())
                        .or_else(|| {
                            update.get("content").and_then(Value::as_array).map(|blocks| {
                                blocks
                                    .iter()
                                    .filter_map(|block| {
                                        block
                                            .get("content")
                                            .filter(|inner| {
                                                inner.get("type").and_then(Value::as_str)
                                                    == Some("text")
                                            })
                                            .and_then(|inner| inner.get("text"))
                                            .and_then(Value::as_str)
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                        })
                        .unwrap_or_default();

                    return Some(SessionEvent::tool_result(
                        String::new(), // tool_name not always available in update
                        output,
                        tool_call_id.to_string(),
                        status,
                        ts,
                    ));
                }

                "session_complete" => {
                    return Some(SessionEvent::status(SessionStatus::Completed, ts));
                }

                "session_error" => {
                    let error_msg =
                        update.get("error").and_then(|e| e.as_str()).unwrap_or("Unknown error");

                    return Some(SessionEvent::log(
                        SessionLogLevel::Error,
                        error_msg.to_string(),
                        None,
                        ts,
                    ));
                }

                _ => {
                    debug!(session_id = %session_id, update = %session_update, "Unknown session update type");
                }
            }
        }

        None
    }

    fn prompt_to_user_input_event(prompt: &str) -> SessionEvent {
        SessionEvent::user_input(
            prompt.to_string(),
            "text",
            None,
            Some("user".to_string()),
            chrono::Utc::now().timestamp_millis() as u64,
        )
    }

    /// Get the handle for an active agent session.
    pub async fn get_agent(&self, session_id: &str) -> Option<Arc<AcpAgentHandle>> {
        let agents = self.agents.lock().await;
        agents.get(session_id).cloned()
    }

    /// Stop an agent by session ID.
    pub async fn stop_agent(&self, session_id: &str) -> Result<()> {
        let agent = {
            let mut agents = self.agents.lock().await;
            agents.remove(session_id)
        };

        if let Some(agent) = agent {
            agent.kill().await?;
        }

        // Unregister session from client
        self.client.unregister_session(session_id).await;

        Ok(())
    }
}

/// Notification handler that broadcasts to the session store.
pub struct SessionStoreNotificationHandler {
    session_id: String,
    session_store: Arc<dyn SessionStore>,
}

impl SessionStoreNotificationHandler {
    pub fn new(session_id: String, session_store: Arc<dyn SessionStore>) -> Self {
        Self {
            session_id,
            session_store,
        }
    }
}

impl SessionNotificationHandler for SessionStoreNotificationHandler {
    fn handle_notification(&self, notification: &acp::SessionNotification) {
        let session_id = self.session_id.clone();
        let session_store = Arc::clone(&self.session_store);
        let update = notification.update.clone();

        // Spawn a task to handle the notification asynchronously
        tokio::spawn(async move {
            let ts = chrono::Utc::now().timestamp_millis() as u64;

            let event = match update {
                acp::SessionUpdate::AgentMessageChunk { content } => {
                    let text = match content {
                        acp::ContentBlock::Text(t) => t.text,
                        _ => format!("{:?}", content),
                    };
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("assistant: {}", text),
                        None,
                        ts,
                    )
                }
                acp::SessionUpdate::ToolCall(tool_call) => {
                    let tool_name = tool_call.title.clone();
                    let tool_args =
                        tool_call.raw_input.as_ref().map(|v| v.to_string()).unwrap_or_default();
                    let status = match tool_call.status {
                        acp::ToolCallStatus::Completed => SessionToolStatus::Completed,
                        acp::ToolCallStatus::Failed => SessionToolStatus::Failed,
                        _ => SessionToolStatus::Started,
                    };
                    SessionEvent::tool_use(
                        tool_name,
                        tool_args,
                        tool_call.id.0.to_string(),
                        status,
                        ts,
                    )
                }
                acp::SessionUpdate::ToolCallUpdate(update) => {
                    let status = match update.fields.status {
                        Some(acp::ToolCallStatus::Completed) => SessionToolStatus::Completed,
                        Some(acp::ToolCallStatus::Failed) => SessionToolStatus::Failed,
                        _ => SessionToolStatus::Started,
                    };
                    let output = update
                        .fields
                        .raw_output
                        .as_ref()
                        .map(|v| v.to_string())
                        .or_else(|| {
                            update.fields.content.as_ref().map(|contents| {
                                contents
                                    .iter()
                                    .filter_map(|c| match c {
                                        acp::ToolCallContent::Content {
                                            content: acp::ContentBlock::Text(t),
                                        } => Some(t.text.clone()),
                                        _ => None,
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                        })
                        .unwrap_or_default();
                    SessionEvent::tool_result(
                        String::new(),
                        output,
                        update.id.0.to_string(),
                        status,
                        ts,
                    )
                }
                _ => SessionEvent::log(
                    SessionLogLevel::Debug,
                    format!("session_update: {:?}", update),
                    None,
                    ts,
                ),
            };

            let _ = session_store.add_session_event(&session_id, event).await;
        });
    }
}

/// An ACP agent's process: a third party's code, with none of the server's
/// secrets.
fn acp_agent_command(binary: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(binary);
    ah_core::server_secrets::scrub_tokio(&mut command);
    command
}

/// A command an ACP agent asked for through `createTerminal`: the agent's
/// choice, with none of the server's secrets.
fn create_terminal_command(program: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    ah_core::server_secrets::scrub_tokio(&mut command);
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::InMemorySessionStore;

    #[test]
    #[serial_test::parallel(env)]
    fn acp_processes_inherit_no_server_secret() {
        let agent = acp_agent_command("agent");
        assert!(
            ah_core::server_secrets::command_is_scrubbed(agent.as_std()),
            "the agent"
        );
        let terminal = create_terminal_command("sh");
        assert!(
            ah_core::server_secrets::command_is_scrubbed(terminal.as_std()),
            "createTerminal"
        );
    }

    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use ah_rest_api_contract::{
        CreateTaskRequest, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    };
    use tempfile::TempDir;

    /// Helper to create a test session store with a session.
    async fn create_test_session() -> (Arc<InMemorySessionStore>, String, TempDir) {
        let store = Arc::new(InMemorySessionStore::new());
        let temp_dir = TempDir::new().unwrap();

        let request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "Test prompt".into(),
            repo: RepoConfig {
                mode: RepoMode::None,
                url: None,
                branch: None,
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: None,
            workspace_path: None,
            working_copy_mode: None,
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".into(),
                },
                model: "sonnet".into(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: ah_rest_api_contract::OutputConfig::default(),
            task_executor: None, // Uses default (native for API)
            extensions: None,
            manager: None,
            labels: std::collections::HashMap::new(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        };

        let session_ids = store.create_session(&request).await.unwrap();
        let session_id = session_ids.first().unwrap().clone();

        (store, session_id, temp_dir)
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_acp_bridge_creation() {
        let (store, _session_id, _temp_dir) = create_test_session().await;
        let bridge = AcpBridge::new(store as Arc<dyn SessionStore>);

        // Verify bridge was created with a client
        assert!(Arc::strong_count(&bridge.client) >= 1);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_session_update_to_event_agent_message() {
        let update = serde_json::json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {
                "text": "Hello, world!"
            }
        });

        let event = AcpBridge::session_update_to_event("test-session", &update);
        assert!(event.is_some());

        if let Some(SessionEvent::Log(log)) = event {
            let message = String::from_utf8_lossy(&log.message);
            assert!(message.contains("Hello, world!"));
        } else {
            panic!("Expected Log event");
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prompt_to_user_input_event_preserves_outbound_prompt() {
        let event = AcpBridge::prompt_to_user_input_event("Create a utils module");

        if let SessionEvent::UserInput(user_input) = event {
            assert_eq!(
                String::from_utf8(user_input.content).expect("utf8 content"),
                "Create a utils module"
            );
            assert_eq!(
                String::from_utf8(user_input.input_type).expect("utf8 input type"),
                "text"
            );
            assert_eq!(
                user_input
                    .user_name
                    .map(|name| String::from_utf8(name).expect("utf8 user name")),
                Some("user".to_string())
            );
        } else {
            panic!("Expected UserInput event");
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_session_update_to_event_tool_call() {
        let update = serde_json::json!({
            "sessionUpdate": "tool_call_start",
            "toolCall": {
                "id": "tc-123",
                "name": "readTextFile"
            }
        });

        let event = AcpBridge::session_update_to_event("test-session", &update);
        assert!(event.is_some());

        // tool_call_start should emit a ToolUse event, not a Log event
        if let Some(SessionEvent::ToolUse(tool_use)) = event {
            let tool_name = String::from_utf8_lossy(&tool_use.tool_name);
            let tool_execution_id = String::from_utf8_lossy(&tool_use.tool_execution_id);
            assert_eq!(tool_name, "readTextFile");
            assert_eq!(tool_execution_id, "tc-123");
            assert_eq!(tool_use.status, SessionToolStatus::Started);
        } else {
            panic!("Expected ToolUse event, got {:?}", event);
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_session_update_to_event_tool_call_update_keeps_terminal_output_content() {
        let update = serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "run-1",
            "content": [{"type": "content", "content": {"type": "text", "text": "built ok\n"}}]
        });

        let Some(SessionEvent::ToolResult(result)) =
            AcpBridge::session_update_to_event("test-session", &update)
        else {
            panic!("tool_call_update should map to a ToolResult");
        };
        assert_eq!(String::from_utf8_lossy(&result.tool_output), "built ok\n");
        assert_eq!(String::from_utf8_lossy(&result.tool_execution_id), "run-1");
    }

    /// An agent request whose id equals the bridge's `session/prompt` id is a
    /// request to answer, not the prompt's response; only the real response
    /// (no `method`) ends the session.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_agent_message_agent_request_id_does_not_match_prompt_response() {
        let (store, session_id, temp_dir) = create_test_session().await;
        let store: Arc<dyn SessionStore> = store;
        let working_dir = temp_dir.path().to_path_buf();
        let terminals = BridgeTerminals::new();
        let mut sink = Command::new("sh")
            .args(["-c", "cat > /dev/null"])
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn stdin sink");
        let mut stdin_writer =
            FramedWrite::new(sink.stdin.take().expect("sink stdin"), LinesCodec::new());
        let mut next_id = 100;
        let mut pending_requests = std::collections::HashMap::from([(3, "session/prompt".into())]);
        let mut stop_reason = None;

        let agent_request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "fs/read_text_file",
            "params": {"sessionId": "agent", "path": "missing.txt"}
        });
        let keep_going = AcpBridge::handle_agent_message(
            &agent_request.to_string(),
            &session_id,
            &working_dir,
            &terminals,
            &store,
            &mut stdin_writer,
            &mut next_id,
            &mut pending_requests,
            &mut stop_reason,
        )
        .await
        .expect("handle agent request");
        assert!(keep_going, "an agent request must not end the session");
        assert!(
            pending_requests.contains_key(&3),
            "an agent request must not consume the pending session/prompt"
        );

        let prompt_response = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "result": {"stopReason": "end_turn"}
        });
        let keep_going = AcpBridge::handle_agent_message(
            &prompt_response.to_string(),
            &session_id,
            &working_dir,
            &terminals,
            &store,
            &mut stdin_writer,
            &mut next_id,
            &mut pending_requests,
            &mut stop_reason,
        )
        .await
        .expect("handle prompt response");
        assert!(
            !keep_going,
            "the session/prompt response must end the session"
        );
        assert_eq!(
            stop_reason.as_deref(),
            Some("end_turn"),
            "the prompt turn's stopReason is recorded"
        );
    }

    /// The ACP spec terminal methods are served in the session directory, so an
    /// agent's `terminal/create` runs for real rather than failing as an
    /// unknown method.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_agent_request_acp_spec_terminal_methods_run_in_session_dir() {
        let temp_dir = TempDir::new().unwrap();
        let working_dir = temp_dir.path().to_path_buf();
        let terminals = BridgeTerminals::new();

        let created = AcpBridge::handle_agent_request(
            "test-session",
            "terminal/create",
            serde_json::json!({
                "sessionId": "test-session",
                "command": "sh",
                "args": ["-c", "printf 42 > answer.txt; echo done"]
            }),
            &working_dir,
            &terminals,
        )
        .await
        .expect("terminal/create");
        let terminal_id = created["terminalId"].as_str().expect("terminalId").to_string();
        let id = serde_json::json!({ "sessionId": "test-session", "terminalId": terminal_id });

        let exit = AcpBridge::handle_agent_request(
            "test-session",
            "terminal/wait_for_exit",
            id.clone(),
            &working_dir,
            &terminals,
        )
        .await
        .expect("terminal/wait_for_exit");
        assert_eq!(exit["exitCode"], 0);

        let output = AcpBridge::handle_agent_request(
            "test-session",
            "terminal/output",
            id.clone(),
            &working_dir,
            &terminals,
        )
        .await
        .expect("terminal/output");
        assert_eq!(output["output"], "done\n");
        assert_eq!(output["exitStatus"]["exitCode"], 0);
        assert_eq!(
            std::fs::read_to_string(temp_dir.path().join("answer.txt")).unwrap(),
            "42"
        );

        AcpBridge::handle_agent_request(
            "test-session",
            "terminal/release",
            id,
            &working_dir,
            &terminals,
        )
        .await
        .expect("terminal/release");
    }

    /// SS-11 (operator decision 2026-11-21): a turn end is a wait, never a
    /// completion, so whether a prompt turn ended plays no part in the
    /// status; a requested stop is `stopped` (dormant), exit 0 `completed`.
    #[test]
    #[serial_test::parallel(env)]
    fn a_turn_end_plays_no_part_in_the_published_status() {
        let status = |stop_reason: Option<&str>, exit_code: i32, stop_requested: bool| {
            classify_acp_execution_end(stop_reason, None, exit_code, stop_requested, None)
                .wire_status
        };
        for stop_reason in [None, Some("end_turn")] {
            assert_eq!(status(stop_reason, 0, false), SessionStatus::Completed);
            assert_eq!(status(stop_reason, -1, false), SessionStatus::Failed);
            assert_eq!(status(stop_reason, 1, false), SessionStatus::Failed);
            assert_eq!(status(stop_reason, -1, true), SessionStatus::Stopped);
            assert_eq!(status(stop_reason, 0, true), SessionStatus::Stopped);
        }
        // A reaped non-zero exit or signal death that no stop explains is a
        // lost execution, `interrupted` (Session-Activity-States.md § How an
        // execution ends, decision 2), so a turn end's wait outlives it; a
        // requested stop still wins.
        let reaped = |stop_reason: Option<&str>,
                      termination: ProcessTermination,
                      exit_code: i32,
                      stop_requested: bool| {
            classify_acp_execution_end(
                stop_reason,
                Some(termination),
                exit_code,
                stop_requested,
                None,
            )
            .wire_status
        };
        let segv = ProcessTermination::Signaled {
            signal: ah_domain_types::session_supervision::TerminationSignal::Segv,
            core_dumped: false,
        };
        for stop_reason in [None, Some("end_turn")] {
            assert_eq!(
                reaped(
                    stop_reason,
                    ProcessTermination::Exited { code: 3 },
                    3,
                    false
                ),
                SessionStatus::Interrupted
            );
            assert_eq!(
                reaped(stop_reason, segv, -1, false),
                SessionStatus::Interrupted
            );
            assert_eq!(
                reaped(
                    stop_reason,
                    ProcessTermination::Exited { code: 0 },
                    0,
                    false
                ),
                SessionStatus::Completed
            );
            assert_eq!(
                reaped(stop_reason, ProcessTermination::Exited { code: 3 }, 3, true),
                SessionStatus::Stopped
            );
        }
        // The turn end is still observed, for the supervised judgement.
        let end = classify_acp_execution_end(Some("end_turn"), None, -1, true, None);
        assert_eq!(
            end.observations,
            vec![TerminalObservation::TurnEnded {
                signal: "acp:session/prompt stopReason=end_turn".to_string(),
            }]
        );
    }

    /// SS-15 (operator decision 2026-11-23): a supervised session's exit 0
    /// without a completion proof is a wait for the manager. It is published
    /// `interrupted` with `waits_for_manager`, never `completed`, and its
    /// judged evidence keeps the obligation open as a wait for the operator.
    /// An unsupervised session keeps the bridge's `completed`, and a stop,
    /// a non-zero exit and an unobserved end are classified as before.
    #[test]
    #[serial_test::parallel(env)]
    fn a_supervised_exit_0_waits_for_the_manager() {
        let revision = ah_recovery_capability::registry()
            .classification(
                ah_domain_types::AgentSoftware::Claude,
                ah_recovery_capability::Backend::AcpAdapter,
            )
            .expect("the registry classifies the Claude ACP adapter")
            .revision_id();
        let supervision = AcpSupervision {
            capability_revision: revision,
        };
        let exit_0 = Some(ProcessTermination::Exited { code: 0 });
        for stop_reason in [None, Some("end_turn")] {
            let end = classify_acp_execution_end(stop_reason, exit_0, 0, false, Some(&supervision));
            assert_eq!(end.wire_status, SessionStatus::Interrupted);
            assert!(end.waits_for_manager, "{stop_reason:?}");
            assert!(!end.obligation_may_close());
            let exit = end.supervised.last().expect("the exit is judged");
            let class = exit.evidence.as_ref().map(|evidence| evidence.class());
            assert_eq!(
                class,
                Some(ah_domain_types::RecoveryEvidenceClass::ZeroExitWithoutProof)
            );
            assert!(class.is_some_and(|class| class.waits_for_operator()));

            let unsupervised = classify_acp_execution_end(stop_reason, exit_0, 0, false, None);
            assert_eq!(unsupervised.wire_status, SessionStatus::Completed);
            assert!(!unsupervised.waits_for_manager);

            let stopped =
                classify_acp_execution_end(stop_reason, exit_0, 0, true, Some(&supervision));
            assert_eq!(stopped.wire_status, SessionStatus::Stopped);
            assert!(!stopped.waits_for_manager);

            let crashed = classify_acp_execution_end(
                stop_reason,
                Some(ProcessTermination::Exited { code: 3 }),
                3,
                false,
                Some(&supervision),
            );
            assert_eq!(crashed.wire_status, SessionStatus::Interrupted);
            assert!(!crashed.waits_for_manager);

            let unobserved =
                classify_acp_execution_end(stop_reason, None, -1, false, Some(&supervision));
            assert_eq!(unobserved.wire_status, SessionStatus::Failed);
            assert!(!unobserved.waits_for_manager);
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_session_update_to_event_session_complete() {
        let update = serde_json::json!({
            "sessionUpdate": "session_complete"
        });

        let event = AcpBridge::session_update_to_event("test-session", &update);
        assert!(event.is_some());

        if let Some(SessionEvent::Status(status_event)) = event {
            assert_eq!(status_event.status, SessionStatus::Completed);
        } else {
            panic!("Expected Status event");
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_agent_request_read_text_file() {
        let temp_dir = TempDir::new().unwrap();
        let test_file = temp_dir.path().join("test.txt");
        std::fs::write(&test_file, "Hello, world!").unwrap();

        let params = serde_json::json!({
            "path": test_file.to_str().unwrap()
        });

        let result = AcpBridge::handle_agent_request(
            "test-session",
            "readTextFile",
            params,
            &temp_dir.path().to_path_buf(),
            &BridgeTerminals::new(),
        )
        .await;

        assert!(result.is_ok());
        let response = result.unwrap();
        assert_eq!(response["content"], "Hello, world!");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_agent_request_read_text_file_relative_path() {
        let temp_dir = TempDir::new().unwrap();
        let test_file = temp_dir.path().join("subdir/test.txt");
        std::fs::create_dir_all(test_file.parent().unwrap()).unwrap();
        std::fs::write(&test_file, "Relative path content").unwrap();

        let params = serde_json::json!({
            "path": "subdir/test.txt"
        });

        let result = AcpBridge::handle_agent_request(
            "test-session",
            "readTextFile",
            params,
            &temp_dir.path().to_path_buf(),
            &BridgeTerminals::new(),
        )
        .await;

        assert!(result.is_ok());
        let response = result.unwrap();
        assert_eq!(response["content"], "Relative path content");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_agent_request_write_text_file() {
        let temp_dir = TempDir::new().unwrap();
        let test_file = temp_dir.path().join("output.txt");

        let params = serde_json::json!({
            "path": test_file.to_str().unwrap(),
            "content": "Written content"
        });

        let result = AcpBridge::handle_agent_request(
            "test-session",
            "writeTextFile",
            params,
            &temp_dir.path().to_path_buf(),
            &BridgeTerminals::new(),
        )
        .await;

        assert!(result.is_ok());

        // Verify file was created
        let content = std::fs::read_to_string(&test_file).unwrap();
        assert_eq!(content, "Written content");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_agent_request_write_text_file_creates_parent_dirs() {
        let temp_dir = TempDir::new().unwrap();

        let params = serde_json::json!({
            "path": "new_dir/nested/output.txt",
            "content": "Nested content"
        });

        let result = AcpBridge::handle_agent_request(
            "test-session",
            "writeTextFile",
            params,
            &temp_dir.path().to_path_buf(),
            &BridgeTerminals::new(),
        )
        .await;

        assert!(result.is_ok());

        // Verify file was created with parent directories
        let full_path = temp_dir.path().join("new_dir/nested/output.txt");
        let content = std::fs::read_to_string(&full_path).unwrap();
        assert_eq!(content, "Nested content");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_agent_request_create_terminal() {
        let temp_dir = TempDir::new().unwrap();

        let params = serde_json::json!({
            "command": "echo",
            "args": ["Hello from terminal"]
        });

        let result = AcpBridge::handle_agent_request(
            "test-session",
            "createTerminal",
            params,
            &temp_dir.path().to_path_buf(),
            &BridgeTerminals::new(),
        )
        .await;

        assert!(result.is_ok());
        let response = result.unwrap();

        // Verify terminal ID was generated
        assert!(response["terminalId"].as_str().is_some());
        assert!(response["terminalId"].as_str().unwrap().starts_with("test-session-term-"));

        // Verify output contains the echo content
        let output = response["output"].as_str().unwrap_or("");
        assert!(output.contains("Hello from terminal"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_agent_request_permission() {
        let temp_dir = TempDir::new().unwrap();

        let params = serde_json::json!({
            "options": [
                {"id": "allow", "label": "Allow"},
                {"id": "deny", "label": "Deny"}
            ]
        });

        let result = AcpBridge::handle_agent_request(
            "test-session",
            "requestPermission",
            params,
            &temp_dir.path().to_path_buf(),
            &BridgeTerminals::new(),
        )
        .await;

        assert!(result.is_ok());
        let response = result.unwrap();

        // Should auto-approve with first option
        assert_eq!(response["outcome"]["selected"]["optionId"], "allow");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_agent_request_unknown_method() {
        let temp_dir = TempDir::new().unwrap();

        let params = serde_json::json!({});

        let result = AcpBridge::handle_agent_request(
            "test-session",
            "unknownMethod",
            params,
            &temp_dir.path().to_path_buf(),
            &BridgeTerminals::new(),
        )
        .await;

        assert!(result.is_err());
        let error = result.unwrap_err();
        assert!(error.to_string().contains("Method not found"));
    }

    /// Test that the ACP spec method name `fs/read_text_file` (snake_case) works
    /// in addition to the legacy `readTextFile` (camelCase) method name.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_agent_request_fs_read_text_file_acp_spec_method_name() {
        let temp_dir = TempDir::new().unwrap();
        let test_file = temp_dir.path().join("test.txt");
        std::fs::write(&test_file, "ACP spec method test").unwrap();

        let params = serde_json::json!({
            "path": test_file.to_str().unwrap()
        });

        // Use the ACP spec method name (snake_case with fs/ prefix)
        let result = AcpBridge::handle_agent_request(
            "test-session",
            "fs/read_text_file",
            params,
            &temp_dir.path().to_path_buf(),
            &BridgeTerminals::new(),
        )
        .await;

        assert!(result.is_ok());
        let response = result.unwrap();
        assert_eq!(response["content"], "ACP spec method test");
    }

    /// Test that the ACP spec method name `fs/write_text_file` (snake_case) works
    /// in addition to the legacy `writeTextFile` (camelCase) method name.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_agent_request_fs_write_text_file_acp_spec_method_name() {
        let temp_dir = TempDir::new().unwrap();
        let test_file = temp_dir.path().join("output.txt");

        let params = serde_json::json!({
            "path": test_file.to_str().unwrap(),
            "content": "Written via ACP spec method"
        });

        // Use the ACP spec method name (snake_case with fs/ prefix)
        let result = AcpBridge::handle_agent_request(
            "test-session",
            "fs/write_text_file",
            params,
            &temp_dir.path().to_path_buf(),
            &BridgeTerminals::new(),
        )
        .await;

        assert!(result.is_ok());

        // Verify file was created
        let content = std::fs::read_to_string(&test_file).unwrap();
        assert_eq!(content, "Written via ACP spec method");
    }

    /// Test that `fs/write_text_file` creates parent directories when needed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_handle_agent_request_fs_write_text_file_creates_parent_dirs() {
        let temp_dir = TempDir::new().unwrap();

        let params = serde_json::json!({
            "path": "acp_spec_dir/nested/output.txt",
            "content": "Nested content via ACP spec method"
        });

        // Use the ACP spec method name (snake_case with fs/ prefix)
        let result = AcpBridge::handle_agent_request(
            "test-session",
            "fs/write_text_file",
            params,
            &temp_dir.path().to_path_buf(),
            &BridgeTerminals::new(),
        )
        .await;

        assert!(result.is_ok());

        // Verify file was created with parent directories
        let full_path = temp_dir.path().join("acp_spec_dir/nested/output.txt");
        let content = std::fs::read_to_string(&full_path).unwrap();
        assert_eq!(content, "Nested content via ACP spec method");
    }
}
