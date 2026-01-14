// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP Agent Session Management
//!
//! This module implements the `AcpAgentSession` component, which manages an
//! ACP-speaking agent subprocess and implements the `AgentActivitySource` trait
//! to provide a unified event interface.
//!
//! # Architecture
//!
//! The `AcpAgentSession` orchestrates several components:
//! - **Agent Process**: Spawns and manages the ACP agent subprocess
//! - **Message Rewriter**: Handles ID rewriting for multi-tenant isolation
//! - **Terminal Executor**: Intercepts terminal/create and executes via PassthroughRecorder
//! - **Event Translation**: Converts ACP messages to TaskEvents using ah-acp-bridge
//!
//! # Event Flow
//!
//! 1. Agent stdout → Parse ACP messages
//! 2. Detect terminal/create → Intercept and execute via TerminalExecutor
//! 3. Other ACP messages → Translate to TaskEvents via ah-acp-bridge
//! 4. TaskEvents → Either buffer (pull mode) or forward to sinks (push mode)
//!
//! # Consumption Modes
//!
//! ## Pull Mode (default)
//! ```rust,ignore
//! let mut session = AcpAgentSession::new(session_id, config)?;
//! session.start().await?;
//!
//! loop {
//!     if !session.wait_for_events().await {
//!         break; // Session ended
//!     }
//!     while let Some(event) = session.poll_event() {
//!         // Process event
//!     }
//! }
//! ```
//!
//! ## Push Mode (with sinks)
//! ```rust,ignore
//! let mut session = AcpAgentSession::new(session_id, config)?;
//! session.attach_sink(Box::new(my_sink));
//! session.start().await?;
//! session.run_until_ended().await?;
//! ```

use ah_config_types::sandbox::SandboxConfig;
use ah_core::task_manager::{OutputStats, TaskEvent};
use ah_domain_types::{AcpLaunchCommand, AgentActivitySink, AgentActivitySource, SessionState};
use anyhow::{Context, Result};
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, Notify, broadcast};
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec};
use tracing::{debug, error, info, warn};

use crate::message_rewriter::MessageRewriter;
use crate::terminal_executor::{TerminalCommandExecutor, TerminalExecConfig};
use crate::terminal_interceptor::intercept_terminal_create;

// Import translation functions from ah-acp-bridge
use ah_acp_bridge::{acp_message_to_task_events, parse_acp_message};

/// Type alias for the collection of event sinks.
/// This simplifies the complex nested type used for push-mode event delivery.
type SinkList = Arc<Mutex<Vec<Box<dyn AgentActivitySink<TaskEvent>>>>>;

/// Configuration for an ACP agent session.
#[derive(Debug, Clone)]
pub struct AcpSessionConfig {
    /// Command + args to spawn the ACP agent subprocess
    pub agent_command: AcpLaunchCommand,

    /// Working directory for the agent and terminal commands
    pub workspace_dir: Option<PathBuf>,

    /// Directory for session socket files (for terminal/create interception)
    pub session_socket_dir: PathBuf,

    /// Sandbox configuration for terminal commands (None = no sandbox)
    pub sandbox_config: Option<SandboxConfig>,

    /// Initial prompt to send after session creation (optional)
    pub initial_prompt: Option<String>,

    /// Protocol version to use for ACP initialization
    pub protocol_version: u64,

    /// PTY configuration for terminal commands
    pub pty_cols: u16,
    pub pty_rows: u16,

    /// Grace period for session sockets after command completion
    pub session_socket_grace_period_ms: u64,

    /// Maximum messages to keep in backlog for late joiners (0 = disabled)
    pub backlog_size: usize,

    /// Maximum translated events to cache (0 = disabled)
    pub event_cache_size: usize,
}

impl Default for AcpSessionConfig {
    fn default() -> Self {
        Self {
            agent_command: AcpLaunchCommand::from_command_string("mock-agent")
                .expect("default command"),
            workspace_dir: None,
            session_socket_dir: PathBuf::from("/tmp/ah-sessions"),
            sandbox_config: None,
            initial_prompt: None,
            protocol_version: 1,
            pty_cols: 120,
            pty_rows: 40,
            session_socket_grace_period_ms: 5000,
            backlog_size: 0,
            event_cache_size: 0,
        }
    }
}

/// Handle to the agent subprocess and its stdin/stdout.
struct AgentProcessHandle {
    child: Child,
    stdin_writer: FramedWrite<tokio::process::ChildStdin, LinesCodec>,
}

/// An ACP agent session.
///
/// This type manages an ACP-speaking agent subprocess and implements
/// `AgentActivitySource` to provide a unified event interface.
///
/// # Internal Architecture
///
/// - Event buffering for pull mode (when no sinks attached)
/// - Event forwarding for push mode (when sinks are attached)
/// - Message rewriting for ID isolation
/// - Terminal command interception and execution
/// - ACP protocol handling and event translation
/// - Broadcast mode for multi-client access point scenarios
pub struct AcpAgentSession {
    /// Unique session identifier
    session_id: String,

    /// Session configuration
    config: AcpSessionConfig,

    /// Current session state
    state: Arc<Mutex<SessionState>>,

    /// Message rewriter for ID isolation
    message_rewriter: Arc<Mutex<MessageRewriter>>,

    /// Terminal command executor for terminal/create interception
    terminal_executor: Arc<Mutex<TerminalCommandExecutor>>,

    /// Event buffer for pull mode (when no sinks attached)
    event_buffer: Arc<Mutex<VecDeque<TaskEvent>>>,

    /// Attached sinks for push mode
    sinks: SinkList,

    /// Agent subprocess handle (Some when running)
    agent_process: Arc<Mutex<Option<AgentProcessHandle>>>,

    /// Notifier for wait_for_events()
    event_notify: Arc<Notify>,

    /// Whether the session has ended
    ended: Arc<Mutex<bool>>,

    /// Agent's original session ID (if different from ours)
    agent_session_id: Arc<Mutex<Option<String>>>,

    /// Broadcast channel for raw JSON messages (for access point mode)
    /// When Some, raw JSON messages are broadcast to all subscribers
    raw_message_broadcast: Option<broadcast::Sender<String>>,

    /// Message backlog for late joiners (bounded)
    message_backlog: Arc<Mutex<VecDeque<String>>>,

    /// Maximum backlog messages to keep
    max_backlog_messages: usize,

    /// Translated events cache for semantic querying
    translated_events_cache: Arc<Mutex<Vec<TaskEvent>>>,

    /// Maximum translated events to cache
    max_translated_events: usize,
}

impl AcpAgentSession {
    /// Create a new ACP agent session.
    ///
    /// The session is created in the `Created` state. Call `start()` to spawn
    /// the agent subprocess and perform ACP initialization.
    ///
    /// # Arguments
    ///
    /// * `session_id` - Unique identifier for this session
    /// * `config` - Session configuration
    ///
    /// # Returns
    ///
    /// A new `AcpAgentSession` instance ready to be started.
    pub fn new(session_id: String, config: AcpSessionConfig) -> Result<Self> {
        // Create message rewriter (agent_session_id will be set during handshake)
        let message_rewriter = MessageRewriter::new(session_id.clone(), None);

        // Create terminal executor
        let terminal_config = TerminalExecConfig {
            session_socket_dir: config.session_socket_dir.clone(),
            sandbox_config: config.sandbox_config.clone(),
            default_cwd: config.workspace_dir.clone(),
            output_byte_limit: Some(4 * 1024 * 1024), // 4 MiB
            session_socket_grace_period: std::time::Duration::from_millis(
                config.session_socket_grace_period_ms,
            ),
            pty_cols: config.pty_cols,
            pty_rows: config.pty_rows,
        };
        let terminal_executor = TerminalCommandExecutor::new(terminal_config);

        // Initialize broadcast mode based on config
        let (raw_message_broadcast, max_backlog_messages, max_translated_events) =
            if config.backlog_size > 0 || config.event_cache_size > 0 {
                // Create broadcast channel with reasonable capacity (16 messages)
                // Lagging receivers will miss messages if they fall behind
                let (tx, _rx) = broadcast::channel(16);
                (Some(tx), config.backlog_size, config.event_cache_size)
            } else {
                (None, 0, 0)
            };

        Ok(Self {
            session_id,
            config,
            state: Arc::new(Mutex::new(SessionState::Created)),
            message_rewriter: Arc::new(Mutex::new(message_rewriter)),
            terminal_executor: Arc::new(Mutex::new(terminal_executor)),
            event_buffer: Arc::new(Mutex::new(VecDeque::new())),
            sinks: Arc::new(Mutex::new(Vec::new())),
            agent_process: Arc::new(Mutex::new(None)),
            event_notify: Arc::new(Notify::new()),
            ended: Arc::new(Mutex::new(false)),
            agent_session_id: Arc::new(Mutex::new(None)),
            raw_message_broadcast,
            message_backlog: Arc::new(Mutex::new(VecDeque::new())),
            max_backlog_messages,
            translated_events_cache: Arc::new(Mutex::new(Vec::new())),
            max_translated_events,
        })
    }

    /// Start the agent subprocess and perform ACP initialization.
    ///
    /// This spawns the agent process, sends the initialize and session/new
    /// requests, and starts processing agent output in the background.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The agent subprocess fails to spawn
    /// - The ACP initialization handshake fails
    /// - The session/new request fails
    pub async fn start(&mut self) -> Result<()> {
        // Update state to Initializing
        *self.state.lock().await = SessionState::Initializing;
        self.emit_event(TaskEvent::Status {
            status: ah_domain_types::TaskState::Running,
            ts: Utc::now(),
        })
        .await;

        // Spawn agent subprocess
        let mut child = Command::new(&self.config.agent_command.binary)
            .args(&self.config.agent_command.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .context("Failed to spawn ACP agent subprocess")?;

        let stdin = child.stdin.take().context("Failed to get agent stdin")?;
        let stdout = child.stdout.take().context("Failed to get agent stdout")?;

        let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
        let mut stdout_reader = FramedRead::new(stdout, LinesCodec::new());

        debug!(
            session_id = %self.session_id,
            command = ?self.config.agent_command,
            "Spawned ACP agent subprocess"
        );

        // Send initialize request
        let init_request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": self.config.protocol_version,
                "clientCapabilities": {
                    "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
                    "mcpCapabilities": {"http": false, "sse": false},
                    "loadSession": false
                }
            }
        });

        // Store process handle temporarily
        let mut process_handle = AgentProcessHandle {
            child,
            stdin_writer,
        };

        // Send initialize
        process_handle
            .stdin_writer
            .send(init_request.to_string())
            .await
            .context("Failed to send initialize request")?;

        // Read initialize response
        let init_response = stdout_reader
            .next()
            .await
            .ok_or_else(|| anyhow::anyhow!("Agent closed before sending initialize response"))?
            .context("Failed to read initialize response")?;

        debug!(
            session_id = %self.session_id,
            response = %init_response,
            "Received initialize response"
        );

        // Send session/new request
        let session_new_request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {
                "cwd": self.config.workspace_dir.as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| std::env::current_dir()
                        .unwrap_or_else(|_| PathBuf::from("/"))
                        .display()
                        .to_string()),
                "mcpServers": [],
                "_meta": {
                    "sessionId": &self.session_id
                }
            }
        });

        process_handle
            .stdin_writer
            .send(session_new_request.to_string())
            .await
            .context("Failed to send session/new request")?;

        // Read session/new response
        let session_new_response = stdout_reader
            .next()
            .await
            .ok_or_else(|| anyhow::anyhow!("Agent closed before sending session/new response"))?
            .context("Failed to read session/new response")?;

        debug!(
            session_id = %self.session_id,
            response = %session_new_response,
            "Received session/new response"
        );

        // Parse session/new response to extract agent's session ID
        if let Ok(response_val) = serde_json::from_str::<Value>(&session_new_response) {
            if let Some(result) = response_val.get("result") {
                if let Some(agent_sid) = result.get("sessionId").and_then(|s| s.as_str()) {
                    if agent_sid != self.session_id {
                        // Agent is using a different session ID
                        *self.agent_session_id.lock().await = Some(agent_sid.to_string());
                        debug!(
                            session_id = %self.session_id,
                            agent_session_id = %agent_sid,
                            "Agent returned different session ID, will rewrite"
                        );

                        // Update message rewriter with agent session ID
                        let mut rewriter = self.message_rewriter.lock().await;
                        *rewriter = MessageRewriter::new(
                            self.session_id.clone(),
                            Some(agent_sid.to_string()),
                        );
                    }
                }
            }
        }

        // Store process handle
        *self.agent_process.lock().await = Some(process_handle);

        // Update state to Active
        *self.state.lock().await = SessionState::Active;

        // Spawn background task to process agent output
        self.spawn_output_processor(stdout_reader).await;

        // Send initial prompt if provided
        let initial_prompt = self.config.initial_prompt.clone();
        if let Some(prompt) = initial_prompt {
            self.send_prompt(&prompt).await?;
        }

        info!(session_id = %self.session_id, "ACP agent session started");

        Ok(())
    }

    /// Send a prompt to the agent.
    ///
    /// # Arguments
    ///
    /// * `prompt` - The prompt text to send
    ///
    /// # Errors
    ///
    /// Returns an error if the agent subprocess is not running or if sending fails.
    pub async fn send_prompt(&mut self, prompt: &str) -> Result<()> {
        let prompt_request = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/prompt",
            "params": {
                "sessionId": &self.session_id,
                "prompt": [prompt]
            }
        });

        let mut process_guard = self.agent_process.lock().await;
        let process = process_guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Agent subprocess not running"))?;

        process
            .stdin_writer
            .send(prompt_request.to_string())
            .await
            .context("Failed to send prompt to agent")?;

        debug!(
            session_id = %self.session_id,
            prompt_len = prompt.len(),
            "Sent prompt to agent"
        );

        Ok(())
    }

    /// Send a response to a permission request.
    ///
    /// # Arguments
    ///
    /// * `request_id` - The ID of the permission request
    /// * `allowed` - Whether to allow the requested permission
    ///
    /// # Errors
    ///
    /// Returns an error if the agent subprocess is not running or if sending fails.
    pub async fn respond_to_permission(&mut self, request_id: &str, allowed: bool) -> Result<()> {
        let response = serde_json::json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {
                "outcome": if allowed { "allow" } else { "deny" }
            }
        });

        let mut process_guard = self.agent_process.lock().await;
        let process = process_guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Agent subprocess not running"))?;

        process
            .stdin_writer
            .send(response.to_string())
            .await
            .context("Failed to send permission response to agent")?;

        debug!(
            session_id = %self.session_id,
            request_id = %request_id,
            allowed = allowed,
            "Sent permission response to agent"
        );

        Ok(())
    }

    /// Gracefully stop the session.
    ///
    /// This sends a cancel notification to the agent and waits for it to exit.
    ///
    /// # Errors
    ///
    /// Returns an error if the agent fails to stop gracefully.
    pub async fn stop(&mut self) -> Result<()> {
        debug!(session_id = %self.session_id, "Stopping ACP agent session");

        // Send cancel notification
        let cancel_notification = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {
                "sessionId": &self.session_id
            }
        });

        if let Some(ref mut process) = *self.agent_process.lock().await {
            let _ = process.stdin_writer.send(cancel_notification.to_string()).await;
        }

        // Wait for process to exit (with timeout)
        let timeout_duration = tokio::time::Duration::from_secs(5);
        let wait_result = tokio::time::timeout(timeout_duration, async {
            if let Some(mut process) = self.agent_process.lock().await.take() {
                let _ = process.child.wait().await;
            }
        })
        .await;

        if wait_result.is_err() {
            warn!(
                session_id = %self.session_id,
                "Agent did not exit gracefully, killing"
            );
            if let Some(mut process) = self.agent_process.lock().await.take() {
                let _ = process.child.kill().await;
                let _ = process.child.wait().await;
            }
        }

        *self.ended.lock().await = true;
        *self.state.lock().await = SessionState::Completed;
        self.event_notify.notify_waiters();

        info!(session_id = %self.session_id, "ACP agent session stopped");

        Ok(())
    }

    /// Run until the session ends (for push mode with sinks).
    ///
    /// This is a convenience method that waits until the session ends.
    /// Use this when you have attached sinks and want to keep the session alive.
    ///
    /// # Errors
    ///
    /// Returns an error if the session fails during execution.
    pub async fn run_until_ended(&mut self) -> Result<()> {
        loop {
            if *self.ended.lock().await {
                break;
            }
            self.event_notify.notified().await;
        }
        Ok(())
    }

    /// Subscribe to raw JSON message broadcast (for access point clients).
    ///
    /// Returns None if broadcast mode is not enabled (backlog_size and event_cache_size both 0).
    /// When broadcast mode is enabled, subscribers receive raw ACP JSON messages in real-time.
    ///
    /// # Returns
    ///
    /// * `Some(Receiver<String>)` - A receiver for raw JSON messages if broadcast is enabled
    /// * `None` - If broadcast mode is not enabled
    pub fn subscribe_raw(&self) -> Option<broadcast::Receiver<String>> {
        self.raw_message_broadcast.as_ref().map(|tx| tx.subscribe())
    }

    /// Get message backlog for late joiners.
    ///
    /// Returns a copy of all messages currently in the backlog. The backlog contains
    /// raw ACP JSON messages, bounded by the configured backlog_size.
    ///
    /// # Returns
    ///
    /// A vector of raw JSON message strings in chronological order.
    pub async fn get_backlog(&self) -> Vec<String> {
        self.message_backlog.lock().await.iter().cloned().collect()
    }

    /// Get translated events cache for semantic queries.
    ///
    /// Returns a copy of all translated TaskEvents currently in the cache.
    /// The cache contains TaskEvents translated from ACP messages, bounded by
    /// the configured event_cache_size.
    ///
    /// # Returns
    ///
    /// A vector of TaskEvents in chronological order.
    pub async fn get_translated_events(&self) -> Vec<TaskEvent> {
        self.translated_events_cache.lock().await.clone()
    }

    /// Enable broadcast mode with specified backlog size.
    ///
    /// This method allows dynamically enabling broadcast mode after session creation.
    /// If broadcast mode is already enabled, this will update the backlog and cache sizes.
    ///
    /// # Arguments
    ///
    /// * `max_backlog` - Maximum number of raw JSON messages to keep in backlog
    /// * `max_events` - Maximum number of translated TaskEvents to cache
    ///
    /// # Note
    ///
    /// This method is idempotent. If broadcast is already enabled, it updates the limits.
    /// Existing backlog/cache will be trimmed if the new limits are smaller.
    pub fn enable_broadcast_mode(&mut self, max_backlog: usize, max_events: usize) {
        // Create broadcast channel if not already present
        if self.raw_message_broadcast.is_none() {
            let (tx, _rx) = broadcast::channel(16);
            self.raw_message_broadcast = Some(tx);
        }

        // Update limits
        self.max_backlog_messages = max_backlog;
        self.max_translated_events = max_events;

        debug!(
            session_id = %self.session_id,
            max_backlog = max_backlog,
            max_events = max_events,
            "Broadcast mode enabled"
        );
    }

    /// Spawn a background task to process agent output.
    ///
    /// This task reads lines from the agent's stdout, parses ACP messages,
    /// intercepts terminal/create requests, and emits TaskEvents.
    async fn spawn_output_processor(
        &self,
        mut stdout_reader: FramedRead<tokio::process::ChildStdout, LinesCodec>,
    ) {
        let session_id = self.session_id.clone();
        let state = self.state.clone();
        let message_rewriter = self.message_rewriter.clone();
        let terminal_executor = self.terminal_executor.clone();
        let event_buffer = self.event_buffer.clone();
        let sinks = self.sinks.clone();
        let event_notify = self.event_notify.clone();
        let ended = self.ended.clone();
        let agent_process = self.agent_process.clone();
        let workspace_dir = self.config.workspace_dir.clone();
        let raw_message_broadcast = self.raw_message_broadcast.clone();
        let message_backlog = self.message_backlog.clone();
        let max_backlog_messages = self.max_backlog_messages;
        let translated_events_cache = self.translated_events_cache.clone();
        let max_translated_events = self.max_translated_events;

        tokio::spawn(async move {
            while let Some(line_result) = stdout_reader.next().await {
                let line = match line_result {
                    Ok(line) => line,
                    Err(err) => {
                        error!(
                            session_id = %session_id,
                            error = %err,
                            "Error reading from agent stdout"
                        );
                        break;
                    }
                };

                // Process the line
                Self::process_agent_line_static(
                    &session_id,
                    &line,
                    &state,
                    &message_rewriter,
                    &terminal_executor,
                    &workspace_dir,
                    &event_buffer,
                    &sinks,
                    &event_notify,
                    &raw_message_broadcast,
                    &message_backlog,
                    max_backlog_messages,
                    &translated_events_cache,
                    max_translated_events,
                )
                .await;
            }

            // Agent stdout closed - process has exited
            info!(session_id = %session_id, "Agent process stdout closed");

            // Wait for process to fully exit
            let exit_code = {
                let mut process_guard = agent_process.lock().await;
                if let Some(mut process) = process_guard.take() {
                    match process.child.wait().await {
                        Ok(status) => status.code(),
                        Err(err) => {
                            error!(
                                session_id = %session_id,
                                error = %err,
                                "Error waiting for agent process"
                            );
                            None
                        }
                    }
                } else {
                    None
                }
            };

            // Update state and notify
            let final_state = if exit_code == Some(0) {
                SessionState::Completed
            } else {
                SessionState::Failed
            };
            *state.lock().await = final_state;
            *ended.lock().await = true;

            // Notify sinks
            let mut sinks_guard = sinks.lock().await;
            for sink in sinks_guard.iter_mut() {
                sink.on_session_ended(&session_id, exit_code);
            }

            event_notify.notify_waiters();

            debug!(
                session_id = %session_id,
                exit_code = ?exit_code,
                "Agent output processor terminated"
            );
        });
    }

    /// Process a line from agent stdout (static version for spawn).
    ///
    /// This parses the line as a JSON-RPC message, checks for terminal/create
    /// interception, rewrites IDs, and emits TaskEvents.
    ///
    /// When broadcast mode is enabled, this also:
    /// - Stores raw JSON in backlog BEFORE transformation
    /// - Broadcasts raw JSON to subscribers
    /// - Stores translated events in cache
    #[allow(clippy::too_many_arguments)]
    async fn process_agent_line_static(
        session_id: &str,
        line: &str,
        state: &Arc<Mutex<SessionState>>,
        message_rewriter: &Arc<Mutex<MessageRewriter>>,
        terminal_executor: &Arc<Mutex<TerminalCommandExecutor>>,
        workspace_dir: &Option<PathBuf>,
        event_buffer: &Arc<Mutex<VecDeque<TaskEvent>>>,
        sinks: &SinkList,
        event_notify: &Arc<Notify>,
        raw_message_broadcast: &Option<broadcast::Sender<String>>,
        message_backlog: &Arc<Mutex<VecDeque<String>>>,
        max_backlog_messages: usize,
        translated_events_cache: &Arc<Mutex<Vec<TaskEvent>>>,
        max_translated_events: usize,
    ) {
        // Store raw JSON in backlog BEFORE any transformation (when broadcast enabled)
        if max_backlog_messages > 0 {
            let mut backlog = message_backlog.lock().await;
            backlog.push_back(line.to_string());
            // Trim backlog to max size
            while backlog.len() > max_backlog_messages {
                backlog.pop_front();
            }
        }

        // Broadcast raw JSON to subscribers (when broadcast enabled)
        if let Some(tx) = raw_message_broadcast {
            // Ignore send errors (no active receivers or lagging receivers)
            let _ = tx.send(line.to_string());
        }
        // Parse as JSON-RPC message
        let mut val: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => {
                warn!(session_id = %session_id, "Received non-JSON line from agent: {}", line);
                return;
            }
        };

        // Check for terminal/create interception using the shared module
        // Use the workspace_dir from session config, or fallback to current directory
        let working_dir = workspace_dir
            .as_ref()
            .cloned()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));

        let mut executor = terminal_executor.lock().await;
        if let Some(intercept_result) =
            intercept_terminal_create(&val, &mut executor, session_id, &working_dir).await
        {
            match intercept_result {
                Ok(result) => {
                    // Parse the handler_data (which contains TaskEvent as JSON from SessionHandler)
                    // and convert it back to a TaskEvent
                    if let Some(event_json) = result.handler_data {
                        // Convert JSON to TaskEvent::SandboxCommandStarted
                        let event = TaskEvent::SandboxCommandStarted {
                            execution_id: result.execution_id.clone(),
                            command: event_json
                                .get("command")
                                .and_then(|c| c.as_str())
                                .unwrap_or("")
                                .to_string(),
                            cwd: event_json.get("cwd").and_then(|c| c.as_str()).map(PathBuf::from),
                            session_socket_path: event_json
                                .get("session_socket_path")
                                .and_then(|s| s.as_str())
                                .map(PathBuf::from),
                            ts: Utc::now(),
                        };

                        // Emit the SandboxCommandStarted event
                        Self::emit_event_static(
                            event,
                            event_buffer,
                            sinks,
                            event_notify,
                            session_id,
                        )
                        .await;
                    }

                    // Monitor terminal for completion (spawn a task)
                    let execution_id = result.execution_id;
                    let executor_clone = terminal_executor.clone();
                    let event_buffer_clone = event_buffer.clone();
                    let sinks_clone = sinks.clone();
                    let event_notify_clone = event_notify.clone();
                    let session_id_clone = session_id.to_string();
                    tokio::spawn(async move {
                        // Wait for terminal to exit
                        loop {
                            tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                            let executor = executor_clone.lock().await;
                            if !executor.is_running(&execution_id).await {
                                break;
                            }
                        }

                        // Get actual exit status and stats from terminal executor
                        let executor = executor_clone.lock().await;
                        let exit_status = executor.get_exit_status(&execution_id).await;
                        let exit_code = exit_status.as_ref().and_then(|s| s.code);

                        // Get output stats (currently None until PassthroughRecorder implements tracking)
                        let stats =
                            executor.get_output_stats(&execution_id).await.unwrap_or(OutputStats {
                                stdout_bytes: 0,
                                stderr_bytes: 0,
                                total_lines: 0,
                                estimated_tokens: None,
                            });

                        // Emit SandboxCommandCompleted event
                        let event = TaskEvent::SandboxCommandCompleted {
                            execution_id: execution_id.clone(),
                            exit_code,
                            signal: None,
                            stats,
                            pipeline_status: None,
                            ts: Utc::now(),
                        };

                        Self::emit_event_static(
                            event,
                            &event_buffer_clone,
                            &sinks_clone,
                            &event_notify_clone,
                            &session_id_clone,
                        )
                        .await;

                        // Cleanup
                        let mut executor = executor_clone.lock().await;
                        executor.release(&execution_id).await;
                    });
                }
                Err(err) => {
                    error!(
                        session_id = %session_id,
                        error = %err,
                        "Terminal interceptor failed"
                    );
                }
            }

            // Release the lock before returning
            drop(executor);

            // Don't process this message further (it's been intercepted)
            return;
        }

        // Release the executor lock if we didn't intercept
        drop(executor);

        // Rewrite message IDs
        let mut rewriter = message_rewriter.lock().await;
        let modified = rewriter.rewrite_agent_message(&mut val);
        drop(rewriter);

        // Check for state changes
        if let Some(method) = val.get("method").and_then(|m| m.as_str()) {
            if method == "session/request_permission" {
                *state.lock().await = SessionState::WaitingForInput;
            }
        }

        // Emit RawAcpMessage event for passthrough (always preserved for consumers)
        let raw_event = TaskEvent::RawAcpMessage {
            raw_json: if modified {
                serde_json::to_string(&val).unwrap_or_else(|_| line.to_string())
            } else {
                line.to_string()
            },
            method: val.get("method").and_then(|m| m.as_str()).map(|s| s.to_string()),
            session_id: Some(session_id.to_string()),
            ts: Utc::now(),
        };

        Self::emit_event_static(raw_event, event_buffer, sinks, event_notify, session_id).await;

        // Translate ACP message to rich TaskEvents using ah-acp-bridge
        // Parse the JSON value into a typed AcpMessage, then translate to TaskEvents
        match parse_acp_message(&val) {
            Ok(acp_msg) => {
                // Get all translated events from this ACP message
                let events = acp_message_to_task_events(&acp_msg);

                // Emit each translated event
                for event in events {
                    // Store translated event in cache (when enabled)
                    if max_translated_events > 0 {
                        let mut cache = translated_events_cache.lock().await;
                        cache.push(event.clone());
                        // Trim cache to max size
                        let cache_len = cache.len();
                        if cache_len > max_translated_events {
                            // Remove from the front to keep most recent events
                            cache.drain(0..(cache_len - max_translated_events));
                        }
                    }

                    Self::emit_event_static(event, event_buffer, sinks, event_notify, session_id)
                        .await;
                }
            }
            Err(parse_err) => {
                // If parsing fails, log the error but don't fail the session
                // The RawAcpMessage event above ensures the message is still available
                debug!(
                    session_id = %session_id,
                    error = %parse_err,
                    "Failed to parse ACP message for translation"
                );
            }
        }
    }

    /// Emit an event (either buffer or push to sinks).
    async fn emit_event(&self, event: TaskEvent) {
        Self::emit_event_static(
            event,
            &self.event_buffer,
            &self.sinks,
            &self.event_notify,
            &self.session_id,
        )
        .await;
    }

    /// Emit an event (static version for spawn).
    async fn emit_event_static(
        event: TaskEvent,
        event_buffer: &Arc<Mutex<VecDeque<TaskEvent>>>,
        sinks: &SinkList,
        event_notify: &Arc<Notify>,
        session_id: &str,
    ) {
        let mut sinks_guard = sinks.lock().await;

        if sinks_guard.is_empty() {
            // Pull mode: buffer the event
            event_buffer.lock().await.push_back(event);
            event_notify.notify_waiters();
        } else {
            // Push mode: forward to sinks
            let mut i = 0;
            while i < sinks_guard.len() {
                if !sinks_guard[i].on_event(session_id, &event) {
                    // Sink returned false - detach it
                    sinks_guard.remove(i);
                } else {
                    i += 1;
                }
            }
        }
    }
}

impl AgentActivitySource<TaskEvent> for AcpAgentSession {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn state(&self) -> SessionState {
        // Use try_lock for non-async context
        // This is safe because state is only updated from the output processor task
        self.state.try_lock().map(|g| *g).unwrap_or(SessionState::Created)
    }

    fn wait_for_events(&self) -> impl std::future::Future<Output = bool> + Send {
        let ended = self.ended.clone();
        let event_buffer = self.event_buffer.clone();
        let event_notify = self.event_notify.clone();

        async move {
            loop {
                // Check if ended
                if *ended.lock().await {
                    return false;
                }

                // Check if events are available
                if !event_buffer.lock().await.is_empty() {
                    return true;
                }

                // Wait for notification
                event_notify.notified().await;
            }
        }
    }

    fn poll_event(&mut self) -> Option<TaskEvent> {
        // Non-async poll - use try_lock
        self.event_buffer.try_lock().ok()?.pop_front()
    }

    fn attach_sink(&mut self, sink: Box<dyn AgentActivitySink<TaskEvent>>) {
        // Use try_lock for non-async context
        if let Ok(mut sinks) = self.sinks.try_lock() {
            sinks.push(sink);
        }
    }

    fn detach_sinks(&mut self) {
        // Use try_lock for non-async context
        if let Ok(mut sinks) = self.sinks.try_lock() {
            sinks.clear();
        }
    }

    fn is_ended(&self) -> bool {
        // Use try_lock for non-async context
        self.ended.try_lock().map(|g| *g).unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_default() {
        let config = AcpSessionConfig::default();
        assert_eq!(config.protocol_version, 1);
        assert_eq!(config.pty_cols, 120);
        assert_eq!(config.pty_rows, 40);
    }

    #[tokio::test]
    async fn test_session_creation() {
        let config = AcpSessionConfig::default();
        let session = AcpAgentSession::new("test-session".to_string(), config);
        assert!(session.is_ok());

        let session = session.unwrap();
        assert_eq!(session.session_id(), "test-session");
        assert_eq!(session.state(), SessionState::Created);
        assert!(!session.is_ended());
    }

    #[tokio::test]
    async fn test_event_buffering() {
        let config = AcpSessionConfig::default();
        let session = AcpAgentSession::new("test-session".to_string(), config).unwrap();

        // Emit an event
        session
            .emit_event(TaskEvent::Log {
                level: ah_domain_types::LogLevel::Info,
                message: "test message".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            })
            .await;

        // Check that event is buffered
        let buffer_len = session.event_buffer.lock().await.len();
        assert_eq!(buffer_len, 1);
    }
}
