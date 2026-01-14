// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP Agent Pool Management
//!
//! This module implements the `AcpAgentPool` component, which manages multiple
//! ACP agent sessions that can share agent processes.
//!
//! # Architecture
//!
//! The pool maintains two layers:
//! - **Process Layer**: `SharedAgentProcess` instances represent agent subprocesses
//! - **Session Layer**: `AcpAgentSession` instances represent individual sessions
//!
//! Multiple sessions can share a single agent process, with multiplexing based
//! on the agent command. The pool provides:
//! - Process lifecycle management and reuse
//! - Session lifecycle management (create, access, remove)
//! - Cross-session event polling (poll events from all sessions at once)
//! - Wait-for-events across all sessions
//!
//! # Process Sharing Strategy
//!
//! Sessions are mapped to processes based on the agent command (binary + args).
//! Sessions with identical agent commands share a process, while different
//! commands spawn separate processes.
//!
//! # Usage Example
//!
//! ```rust,ignore
//! use ah_agents::acp_pool::{AcpAgentPool};
//! use ah_agents::acp_session::AcpSessionConfig;
//!
//! let mut pool = AcpAgentPool::new();
//!
//! // Create a session
//! let config = AcpSessionConfig::default();
//! let session_id = pool.create_session(config).await?;
//!
//! // Main event loop
//! loop {
//!     // Wait for events from any session
//!     if !pool.wait_for_events().await {
//!         break; // All sessions ended
//!     }
//!
//!     // Poll events from all sessions
//!     for (sid, event) in pool.poll_all_events() {
//!         println!("Session {}: {:?}", sid, event);
//!     }
//! }
//! ```

use crate::acp_session::{AcpAgentSession, AcpSessionConfig};
use crate::shared_process::SharedAgentProcess;
use ah_acp_bridge::parsing::extract_session_id;
use ah_core::task_manager::TaskEvent;
use ah_domain_types::{AcpLaunchCommand, AgentActivitySource};
use anyhow::{Context, Result};
use futures::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::process::{ChildStdout, Command};
use tokio::sync::{Mutex, Notify, mpsc};
use tokio::time::Duration;
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec};
use tracing::{debug, error, info, warn};

/// Pool of ACP agent processes that can handle multiple sessions.
///
/// ACP agents like opencode/goose support multiple sessions per process.
/// This pool manages process lifecycle and session multiplexing.
///
/// # Process Reuse
///
/// Sessions with the same agent command share a process. Different commands
/// spawn separate processes. This enables efficient resource usage while
/// maintaining isolation between different agent types.
pub struct AcpAgentPool {
    /// Map of session ID to session instance
    sessions: HashMap<String, AcpAgentSession>,

    /// Map of agent command key to shared process
    ///
    /// The key is formatted as "binary args..." for lookup.
    processes: HashMap<String, Arc<SharedAgentProcess>>,

    /// Map of session ID to message channel sender
    ///
    /// This is used by the message router to forward messages to sessions.
    /// Wrapped in Arc<Mutex<>> to share with router tasks.
    session_channels: Arc<Mutex<HashMap<String, mpsc::Sender<String>>>>,

    /// Notifier for wait_for_events across all sessions
    ///
    /// This is notified whenever any session has events available or ends.
    notify: Arc<Notify>,

    /// Idle timeout for processes with no active sessions
    ///
    /// Currently not enforced, but reserved for future implementation.
    #[allow(dead_code)]
    idle_timeout: Duration,
}

impl AcpAgentPool {
    /// Create a new empty agent pool with default idle timeout.
    pub fn new() -> Self {
        Self::with_idle_timeout(Duration::from_secs(300)) // 5 minutes default
    }

    /// Create a new empty agent pool with custom idle timeout.
    ///
    /// # Arguments
    ///
    /// * `idle_timeout` - Duration after which idle processes are cleaned up
    pub fn with_idle_timeout(idle_timeout: Duration) -> Self {
        Self {
            sessions: HashMap::new(),
            processes: HashMap::new(),
            session_channels: Arc::new(Mutex::new(HashMap::new())),
            notify: Arc::new(Notify::new()),
            idle_timeout,
        }
    }

    /// Get or spawn an agent process for the given command.
    ///
    /// This method implements process reuse: if a process already exists for
    /// the given agent command, it returns that process. Otherwise, it spawns
    /// a new process.
    ///
    /// # Arguments
    ///
    /// * `agent_command` - The agent launch command
    ///
    /// # Returns
    ///
    /// An Arc to the agent process (new or existing).
    ///
    /// # Errors
    ///
    /// Returns an error if spawning a new process fails.
    async fn get_or_spawn_process(
        &mut self,
        agent_command: &AcpLaunchCommand,
    ) -> Result<Arc<SharedAgentProcess>> {
        let command_key = format!(
            "{} {}",
            agent_command.binary.display(),
            agent_command.args.join(" ")
        );

        // Check if process already exists
        if let Some(process) = self.processes.get(&command_key) {
            debug!(
                command_key = %command_key,
                session_count = process.session_count().await,
                "Reusing existing agent process"
            );
            return Ok(process.clone());
        }

        // Spawn new agent process
        info!(command_key = %command_key, "Spawning new agent process");

        let mut child = Command::new(&agent_command.binary)
            .args(&agent_command.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .context("Failed to spawn agent process")?;

        let stdin = child.stdin.take().context("Failed to get agent stdin")?;
        let stdout = child.stdout.take().context("Failed to get agent stdout")?;

        let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
        let mut stdout_reader = FramedRead::new(stdout, LinesCodec::new());

        // Send initialize to the agent
        let mut stdin_writer_tmp = stdin_writer;
        let init_request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 99999,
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

        stdin_writer_tmp
            .send(init_request.to_string())
            .await
            .context("Failed to send initialize to agent")?;

        // Read and validate initialize response
        if let Some(response) = stdout_reader.next().await {
            match response {
                Ok(line) => {
                    debug!(command_key = %command_key, "Agent initialized: {}", line);
                }
                Err(err) => {
                    anyhow::bail!("Failed to read initialize response: {}", err);
                }
            }
        } else {
            anyhow::bail!("Agent process closed before sending initialize response");
        }

        // Create the shared process wrapper
        // Note: We don't pass stdout to SharedAgentProcess because we've already
        // consumed it for reading the initialize response. The router will use
        // the stdout_reader we created above.
        let agent_process = Arc::new(SharedAgentProcess::new(
            child,
            stdin_writer_tmp.into_inner(),
            command_key.clone(),
        ));

        // Spawn message router task for this agent process
        // We pass stdout_reader directly since we've already consumed the initialize response
        Self::spawn_process_message_router(
            agent_process.clone(),
            stdout_reader,
            self.session_channels.clone(),
        );

        // Store in the process pool
        self.processes.insert(command_key.clone(), agent_process.clone());

        info!(
            command_key = %command_key,
            "Agent process spawned and initialized"
        );

        Ok(agent_process)
    }

    /// Spawn a background task that routes messages from a shared agent process.
    ///
    /// This task reads all messages from the agent's stdout and routes them
    /// to the appropriate sessions based on sessionId extracted from the message.
    ///
    /// # Arguments
    ///
    /// * `agent_process` - The shared agent process
    /// * `stdout_reader` - The stdout reader from the agent process
    /// * `session_channels` - Shared map of session IDs to their message channels
    fn spawn_process_message_router(
        agent_process: Arc<SharedAgentProcess>,
        mut stdout_reader: FramedRead<ChildStdout, LinesCodec>,
        session_channels: Arc<Mutex<HashMap<String, mpsc::Sender<String>>>>,
    ) {
        tokio::spawn(async move {
            let command_key = agent_process.command_key().to_string();

            while let Some(line_result) = stdout_reader.next().await {
                let line = match line_result {
                    Ok(line) => line,
                    Err(err) => {
                        error!(
                            command_key = %command_key,
                            error = %err,
                            "Error reading from agent stdout"
                        );
                        break;
                    }
                };

                // Update activity timestamp
                agent_process.update_activity().await;

                // Parse message to extract sessionId
                let val: Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => {
                        warn!(
                            command_key = %command_key,
                            "Received non-JSON message from agent: {}", line
                        );
                        continue;
                    }
                };

                // Check if this is a response to a pending request (has "id" but no "method")
                if let Some(response_id) = val.get("id") {
                    if val.get("method").is_none() {
                        // This is a response - try to route to pending request handler
                        if agent_process
                            .try_complete_pending_request(response_id, line.clone())
                            .await
                        {
                            // Successfully routed to pending request handler
                            continue;
                        }

                        // Not a pending request, try to look up session by request ID
                        if let Some(request_id_str) = response_id.as_str() {
                            if let Some(session_id) =
                                agent_process.take_request_session(request_id_str).await
                            {
                                // Route to this session
                                let channels = session_channels.lock().await;
                                if let Some(tx) = channels.get(&session_id) {
                                    if let Err(err) = tx.send(line.clone()).await {
                                        warn!(
                                            command_key = %command_key,
                                            session_id = %session_id,
                                            error = %err,
                                            "Failed to route response to session"
                                        );
                                    } else {
                                        debug!(
                                            command_key = %command_key,
                                            session_id = %session_id,
                                            "Routed response to session via request ID"
                                        );
                                    }
                                    continue;
                                }
                            }
                        }
                    }
                }

                // Extract sessionId from the message
                if let Some(session_id) = extract_session_id(&val) {
                    // Route message to the appropriate session channel
                    let channels = session_channels.lock().await;
                    if let Some(tx) = channels.get(&session_id) {
                        if let Err(err) = tx.send(line.clone()).await {
                            warn!(
                                command_key = %command_key,
                                session_id = %session_id,
                                error = %err,
                                "Failed to route message to session"
                            );
                        } else {
                            debug!(
                                command_key = %command_key,
                                session_id = %session_id,
                                "Routed message to session via sessionId"
                            );
                        }
                    } else {
                        warn!(
                            command_key = %command_key,
                            session_id = %session_id,
                            "No channel found for session ID"
                        );
                    }
                } else {
                    // No sessionId found in message
                    debug!(
                        command_key = %command_key,
                        "Message without sessionId: {}",
                        line.chars().take(100).collect::<String>()
                    );
                }
            }

            info!(
                command_key = %command_key,
                "Agent process stdout closed"
            );
        });
    }

    /// Create a new session, potentially reusing an existing agent process.
    ///
    /// This method implements the full process sharing strategy. It:
    /// 1. Gets or spawns a shared agent process for the agent command
    /// 2. Creates a message channel for routing messages to the session
    /// 3. Creates the session using the shared process
    /// 4. Registers the session with the process and routing infrastructure
    ///
    /// # Arguments
    ///
    /// * `config` - Session configuration
    ///
    /// # Returns
    ///
    /// The session ID for the newly created session.
    ///
    /// # Errors
    ///
    /// Returns an error if session creation fails.
    pub async fn create_session(&mut self, config: AcpSessionConfig) -> Result<String> {
        // Generate a unique session ID
        let session_id = format!("session-{}", uuid::Uuid::new_v4());

        debug!(
            session_id = %session_id,
            agent_command = ?config.agent_command,
            "Creating new ACP agent session in pool"
        );

        // Get or spawn the agent process for this command
        let agent_process = self.get_or_spawn_process(&config.agent_command).await?;

        // Register this session with the process
        agent_process.add_session(session_id.clone()).await;

        // Create a channel for routing messages to this session
        // Use a bounded channel with reasonable capacity (100 messages)
        let (tx, rx) = mpsc::channel::<String>(100);

        // Register the channel in the session_channels map
        {
            let mut channels = self.session_channels.lock().await;
            channels.insert(session_id.clone(), tx);
        }

        // Create the session using the shared process
        let session =
            AcpAgentSession::new_with_shared_process(session_id.clone(), config, agent_process, rx)
                .context("Failed to create ACP agent session with shared process")?;

        // Store in the pool
        self.sessions.insert(session_id.clone(), session);

        info!(
            session_id = %session_id,
            session_count = self.sessions.len(),
            "Created new session in pool with shared process"
        );

        Ok(session_id)
    }

    /// Get a mutable reference to a session by ID.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The ID of the session to retrieve
    ///
    /// # Returns
    ///
    /// A mutable reference to the session, or `None` if not found.
    pub fn get_session_mut(&mut self, session_id: &str) -> Option<&mut AcpAgentSession> {
        self.sessions.get_mut(session_id)
    }

    /// Get an immutable reference to a session by ID.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The ID of the session to retrieve
    ///
    /// # Returns
    ///
    /// An immutable reference to the session, or `None` if not found.
    pub fn get_session(&self, session_id: &str) -> Option<&AcpAgentSession> {
        self.sessions.get(session_id)
    }

    /// Remove a session from the pool (stops it if running).
    ///
    /// # Arguments
    ///
    /// * `session_id` - The ID of the session to remove
    ///
    /// # Behavior
    ///
    /// If the session is running, it will be stopped gracefully before removal.
    /// The session is also removed from its associated agent process and the
    /// session channel map.
    /// If the session doesn't exist, this is a no-op.
    pub async fn remove_session(&mut self, session_id: &str) {
        if let Some(mut session) = self.sessions.remove(session_id) {
            debug!(session_id = %session_id, "Removing session from pool");

            // Stop the session if it's running
            if !session.is_ended() {
                if let Err(err) = session.stop().await {
                    warn!(
                        session_id = %session_id,
                        error = %err,
                        "Error stopping session during removal"
                    );
                }
            }

            // Remove session from its agent process
            // Find which process has this session
            for process in self.processes.values() {
                process.remove_session(session_id).await;
            }

            // Remove session channel from routing map
            {
                let mut channels = self.session_channels.lock().await;
                channels.remove(session_id);
            }

            info!(
                session_id = %session_id,
                remaining_sessions = self.sessions.len(),
                "Removed session from pool"
            );

            // Notify waiters
            self.notify.notify_waiters();
        }
    }

    /// Get all active session IDs.
    ///
    /// # Returns
    ///
    /// A vector of session IDs currently in the pool.
    pub fn session_ids(&self) -> Vec<String> {
        self.sessions.keys().cloned().collect()
    }

    /// Check if pool has any active sessions.
    ///
    /// # Returns
    ///
    /// `true` if the pool has no sessions, `false` otherwise.
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// Number of sessions in the pool.
    ///
    /// # Returns
    ///
    /// The number of sessions currently managed by the pool.
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// Wait for events from any session.
    ///
    /// This waits until at least one session has events available,
    /// or until all sessions have ended.
    ///
    /// # Returns
    ///
    /// `true` if events are available from at least one session.
    /// `false` if all sessions have ended.
    ///
    /// # Usage
    ///
    /// Call this in a loop with `poll_all_events()`:
    ///
    /// ```rust,ignore
    /// loop {
    ///     if !pool.wait_for_events().await {
    ///         break; // All sessions ended
    ///     }
    ///     for (sid, event) in pool.poll_all_events() {
    ///         // Process event
    ///     }
    /// }
    /// ```
    pub async fn wait_for_events(&self) -> bool {
        if self.sessions.is_empty() {
            return false;
        }

        // Collect futures from all sessions
        // We'll use futures::future::select_all to wait for any to complete
        use futures::future::{FutureExt, select_all};

        loop {
            // Check if all sessions have ended
            let mut active_sessions = Vec::new();

            for (sid, session) in &self.sessions {
                if !session.is_ended() {
                    active_sessions.push((sid.clone(), session));
                }
            }

            if active_sessions.is_empty() {
                return false;
            }

            // Create futures for each session's wait_for_events
            let futures: Vec<_> = active_sessions
                .iter()
                .map(|(sid, session)| {
                    let sid = sid.clone();
                    session.wait_for_events().map(move |result| (sid, result)).boxed()
                })
                .collect();

            // Wait for any session to have events
            let ((sid, has_events), _index, _remaining) = select_all(futures).await;

            debug!(
                session_id = %sid,
                has_events = has_events,
                "Session signaled event availability"
            );

            if has_events {
                return true;
            }

            // If the session ended but didn't have events, continue the loop
            // to check other sessions
        }
    }

    /// Poll events from all sessions.
    ///
    /// Returns (session_id, event) pairs for all available events across
    /// all sessions. This is non-blocking and returns immediately.
    ///
    /// # Returns
    ///
    /// A vector of (session_id, event) tuples, one for each available event.
    ///
    /// # Usage
    ///
    /// Call this after `wait_for_events()` returns `true`:
    ///
    /// ```rust,ignore
    /// if pool.wait_for_events().await {
    ///     for (sid, event) in pool.poll_all_events() {
    ///         println!("Session {}: {:?}", sid, event);
    ///     }
    /// }
    /// ```
    pub fn poll_all_events(&mut self) -> Vec<(String, TaskEvent)> {
        let mut events = Vec::new();

        for (session_id, session) in &mut self.sessions {
            // Poll all events from this session
            while let Some(event) = session.poll_event() {
                events.push((session_id.clone(), event));
            }
        }

        debug!(
            event_count = events.len(),
            session_count = self.sessions.len(),
            "Polled events from all sessions"
        );

        events
    }
}

impl Default for AcpAgentPool {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Helper function to create a test configuration using the mock-agent binary.
    ///
    /// This configuration uses the mock-agent binary with a minimal scenario
    /// to enable testing of pool management logic without requiring a full
    /// agent implementation.
    fn create_test_config() -> AcpSessionConfig {
        // Find the workspace root by looking for Cargo.toml
        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
        let manifest_path = PathBuf::from(&manifest_dir);
        let workspace_root = manifest_path
            .parent()
            .and_then(|p| p.parent())
            .expect("Failed to find workspace root")
            .to_path_buf();

        // Path to the mock-agent binary (built by cargo)
        let mock_agent_binary = workspace_root.join("target").join("debug").join("mock-agent");

        // Path to a minimal test scenario
        let scenario_path = workspace_root
            .join("tests")
            .join("scenarios")
            .join("session")
            .join("prompt_turn_basic.yaml");

        // Create a temporary directory for session sockets
        let temp_dir = std::env::temp_dir().join(format!("ah-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).expect("Failed to create temp dir");

        AcpSessionConfig {
            agent_command: AcpLaunchCommand {
                binary: mock_agent_binary,
                args: vec![
                    "--scenario".to_string(),
                    scenario_path.display().to_string(),
                ],
            },
            workspace_dir: Some(temp_dir.clone()),
            session_socket_dir: temp_dir,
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

    #[test]
    fn test_pool_creation() {
        let pool = AcpAgentPool::new();
        assert!(pool.is_empty());
        assert_eq!(pool.len(), 0);
        assert!(pool.session_ids().is_empty());
    }

    #[test]
    fn test_pool_default() {
        let pool = AcpAgentPool::default();
        assert!(pool.is_empty());
    }

    #[tokio::test]
    async fn test_create_session() {
        let mut pool = AcpAgentPool::new();
        let config = create_test_config();

        let session_id = pool.create_session(config).await;
        assert!(
            session_id.is_ok(),
            "Failed to create session: {:?}",
            session_id.err()
        );

        let session_id = session_id.unwrap();
        assert!(!pool.is_empty());
        assert_eq!(pool.len(), 1);
        assert!(pool.session_ids().contains(&session_id));

        // Clean up
        pool.remove_session(&session_id).await;
    }

    #[tokio::test]
    async fn test_get_session() {
        let mut pool = AcpAgentPool::new();
        let config = create_test_config();

        let session_id = pool.create_session(config).await.expect("Failed to create session");

        // Test immutable get
        let session = pool.get_session(&session_id);
        assert!(session.is_some());

        // Test mutable get
        let session = pool.get_session_mut(&session_id);
        assert!(session.is_some());

        // Test non-existent session
        let session = pool.get_session("non-existent");
        assert!(session.is_none());

        // Clean up
        pool.remove_session(&session_id).await;
    }

    #[tokio::test]
    async fn test_remove_session() {
        let mut pool = AcpAgentPool::new();
        let config = create_test_config();

        let session_id = pool.create_session(config).await.expect("Failed to create session");
        assert_eq!(pool.len(), 1);

        pool.remove_session(&session_id).await;
        assert!(pool.is_empty());
        assert_eq!(pool.len(), 0);

        // Removing non-existent session is a no-op
        pool.remove_session("non-existent").await;
    }

    #[tokio::test]
    async fn test_multiple_sessions() {
        let mut pool = AcpAgentPool::new();

        let config1 = create_test_config();
        let config2 = create_test_config();

        let sid1 = pool.create_session(config1).await.expect("Failed to create first session");
        let sid2 = pool.create_session(config2).await.expect("Failed to create second session");

        assert_eq!(pool.len(), 2);
        assert_ne!(sid1, sid2);

        let ids = pool.session_ids();
        assert!(ids.contains(&sid1));
        assert!(ids.contains(&sid2));

        pool.remove_session(&sid1).await;
        assert_eq!(pool.len(), 1);
        assert!(pool.session_ids().contains(&sid2));

        // Clean up
        pool.remove_session(&sid2).await;
    }

    #[tokio::test]
    async fn test_poll_all_events_empty() {
        let mut pool = AcpAgentPool::new();
        let events = pool.poll_all_events();
        assert!(events.is_empty());
    }

    #[tokio::test]
    async fn test_wait_for_events_empty_pool() {
        let pool = AcpAgentPool::new();
        let result = pool.wait_for_events().await;
        assert!(!result);
    }
}
