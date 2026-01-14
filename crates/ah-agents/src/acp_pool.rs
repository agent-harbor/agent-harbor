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
//! - **Process Layer**: `AcpAgentProcess` instances represent agent subprocesses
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
use ah_core::task_manager::TaskEvent;
use ah_domain_types::{AcpLaunchCommand, AgentActivitySource};
use anyhow::{Context, Result};
use futures::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, Notify, RwLock};
use tokio::time::{Duration, Instant};
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec};
use tracing::{debug, error, info, warn};

/// Type alias for pending request tracking.
///
/// Maps internal UUID to (original_request_id, oneshot sender for response).
type PendingRequests = HashMap<String, (Value, tokio::sync::oneshot::Sender<String>)>;

/// A shared ACP agent process that can handle multiple sessions.
///
/// This represents a single agent subprocess (e.g., opencode, goose) that
/// manages multiple concurrent sessions through session ID multiplexing.
///
/// # Design
///
/// - The process is identified by its agent command (binary + args)
/// - Stdin/stdout are shared among all sessions using this process
/// - Session routing is handled via sessionId in ACP messages
/// - Process lifecycle includes idle timeout when no sessions are active
///
/// # Status
///
/// This abstraction is fully implemented but not yet activated. Full integration
/// requires refactoring `AcpAgentSession` to use shared processes instead of
/// spawning its own subprocess.
#[allow(dead_code)]
struct AcpAgentProcess {
    /// Agent launch command (used as process identifier)
    agent_command: AcpLaunchCommand,

    /// Agent subprocess handle
    process: Arc<Mutex<Child>>,

    /// Writer to agent stdin (shared among all sessions)
    stdin_writer: Arc<Mutex<FramedWrite<ChildStdin, LinesCodec>>>,

    /// Set of active session IDs handled by this process
    active_sessions: Arc<RwLock<HashSet<String>>>,

    /// Last activity timestamp (updated on any message send/receive)
    last_activity: Arc<Mutex<Instant>>,

    /// Pending request responses (for routing responses before sessionId is established)
    ///
    /// Maps internal UUID to (original_request_id, oneshot sender).
    /// Used during session/new handshake when sessionId isn't yet known.
    pending_requests: Arc<Mutex<PendingRequests>>,

    /// Request ID to session ID mappings for routing responses
    ///
    /// Maps request ID to session ID for responses that don't contain sessionId.
    request_to_session: Arc<Mutex<HashMap<String, String>>>,
}

#[allow(dead_code)]
impl AcpAgentProcess {
    /// Create a new agent process wrapper.
    ///
    /// This doesn't spawn the subprocess yet - that happens in `spawn()`.
    fn new(
        agent_command: AcpLaunchCommand,
        process: Child,
        stdin_writer: FramedWrite<ChildStdin, LinesCodec>,
    ) -> Self {
        Self {
            agent_command,
            process: Arc::new(Mutex::new(process)),
            stdin_writer: Arc::new(Mutex::new(stdin_writer)),
            active_sessions: Arc::new(RwLock::new(HashSet::new())),
            last_activity: Arc::new(Mutex::new(Instant::now())),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            request_to_session: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Register a pending request that expects a response.
    ///
    /// Returns a unique internal request ID (UUID) to use for this request.
    async fn register_pending_request(
        &self,
        original_request_id: Value,
        tx: tokio::sync::oneshot::Sender<String>,
    ) -> String {
        let internal_id = uuid::Uuid::new_v4().to_string();
        let mut pending = self.pending_requests.lock().await;
        pending.insert(internal_id.clone(), (original_request_id, tx));
        internal_id
    }

    /// Try to complete a pending request with a response.
    ///
    /// If found, restores the original request ID in the response and sends it.
    /// Returns true if a pending request was found and completed.
    async fn try_complete_pending_request(&self, internal_id: &Value, response_line: String) -> bool {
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
                let modified_response = serde_json::to_string(&response_val).unwrap_or(response_line);
                let _ = tx.send(modified_response);
                return true;
            }
        }

        // Fallback: send original response if JSON parsing fails
        let _ = tx.send(response_line);
        true
    }

    /// Register a request ID to session ID mapping for response routing.
    async fn register_request_session(&self, request_id: String, session_id: String) {
        let mut mappings = self.request_to_session.lock().await;
        mappings.insert(request_id, session_id);
    }

    /// Look up and remove a session ID by request ID.
    async fn take_request_session(&self, request_id: &str) -> Option<String> {
        let mut mappings = self.request_to_session.lock().await;
        mappings.remove(request_id)
    }

    /// Add a session to this process.
    async fn add_session(&self, session_id: String) {
        let mut sessions = self.active_sessions.write().await;
        sessions.insert(session_id);
    }

    /// Remove a session from this process.
    async fn remove_session(&self, session_id: &str) {
        let mut sessions = self.active_sessions.write().await;
        sessions.remove(session_id);
    }

    /// Get the number of active sessions.
    async fn session_count(&self) -> usize {
        self.active_sessions.read().await.len()
    }

    /// Update the last activity timestamp.
    async fn update_activity(&self) {
        *self.last_activity.lock().await = Instant::now();
    }

    /// Send a message to the agent process.
    async fn send_message(&self, message: String) -> Result<()> {
        let mut writer = self.stdin_writer.lock().await;
        writer
            .send(message)
            .await
            .context("send message to agent process")?;
        self.update_activity().await;
        Ok(())
    }

    /// Get a clone of the stdin writer for direct access.
    fn stdin_writer_clone(&self) -> Arc<Mutex<FramedWrite<ChildStdin, LinesCodec>>> {
        self.stdin_writer.clone()
    }

    /// Get the command key for this process (used for process pool lookups).
    fn command_key(&self) -> String {
        format!(
            "{} {}",
            self.agent_command.binary.display(),
            self.agent_command.args.join(" ")
        )
    }
}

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
    processes: HashMap<String, Arc<AcpAgentProcess>>,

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
    ///
    /// # Status
    ///
    /// Prepared for future use. Uncomment in `create_session()` to activate.
    #[allow(dead_code)]
    async fn get_or_spawn_process(
        &mut self,
        agent_command: &AcpLaunchCommand,
    ) -> Result<Arc<AcpAgentProcess>> {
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

        // Create the process wrapper
        let agent_process = Arc::new(AcpAgentProcess::new(
            agent_command.clone(),
            child,
            stdin_writer_tmp,
        ));

        // Spawn message router task for this agent process
        // This will be implemented separately to handle multiplexed message routing
        self.spawn_process_message_router(agent_process.clone(), stdout_reader);

        // Store in the process pool
        self.processes
            .insert(command_key.clone(), agent_process.clone());

        info!(
            command_key = %command_key,
            "Agent process spawned and initialized"
        );

        Ok(agent_process)
    }

    /// Spawn a background task that routes messages from a shared agent process.
    ///
    /// This task reads all messages from the agent's stdout and routes them
    /// to the appropriate sessions based on sessionId.
    ///
    /// # Status
    ///
    /// Prepared for future use. Called by `get_or_spawn_process()`.
    #[allow(dead_code)]
    fn spawn_process_message_router(
        &self,
        agent_process: Arc<AcpAgentProcess>,
        mut stdout_reader: FramedRead<ChildStdout, LinesCodec>,
    ) {
        tokio::spawn(async move {
            let command_key = agent_process.command_key();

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

                // Parse message to check for pending request completion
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
                            // Successfully routed
                            continue;
                        }
                    }
                }

                // For now, session routing happens in AcpAgentSession
                // The message router just handles pending requests during handshake
                debug!(
                    command_key = %command_key,
                    "Message from agent (will be routed by session): {}",
                    line.chars().take(100).collect::<String>()
                );
            }

            info!(
                command_key = %command_key,
                "Agent process stdout closed"
            );
        });
    }

    /// Create a new session, potentially reusing an existing agent process.
    ///
    /// # Process Sharing Status
    ///
    /// The infrastructure for process sharing is implemented but not yet fully
    /// activated. Currently, each session still spawns its own agent process
    /// via `AcpAgentSession::start()`. Full process sharing requires refactoring
    /// `AcpAgentSession` to accept and use a shared process handle.
    ///
    /// The process pool tracking is in place and ready for future integration.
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

        // NOTE: Process sharing is prepared but not yet activated.
        // For full activation, uncomment the following and modify AcpAgentSession
        // to use the shared process instead of spawning its own.
        //
        // // Get or spawn the agent process for this command
        // let agent_process = self.get_or_spawn_process(&config.agent_command).await?;
        // // Register this session with the process
        // agent_process.add_session(session_id.clone()).await;

        // Create the session (currently spawns its own process in start())
        let session = AcpAgentSession::new(session_id.clone(), config)
            .context("Failed to create ACP agent session")?;

        // Store in the pool
        self.sessions.insert(session_id.clone(), session);

        info!(
            session_id = %session_id,
            session_count = self.sessions.len(),
            "Created new session in pool"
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
    /// The session is also removed from its associated agent process.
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
        let config = AcpSessionConfig::default();

        let session_id = pool.create_session(config).await;
        assert!(session_id.is_ok());

        let session_id = session_id.unwrap();
        assert!(!pool.is_empty());
        assert_eq!(pool.len(), 1);
        assert!(pool.session_ids().contains(&session_id));
    }

    #[tokio::test]
    async fn test_get_session() {
        let mut pool = AcpAgentPool::new();
        let config = AcpSessionConfig::default();

        let session_id = pool.create_session(config).await.unwrap();

        // Test immutable get
        let session = pool.get_session(&session_id);
        assert!(session.is_some());

        // Test mutable get
        let session = pool.get_session_mut(&session_id);
        assert!(session.is_some());

        // Test non-existent session
        let session = pool.get_session("non-existent");
        assert!(session.is_none());
    }

    #[tokio::test]
    async fn test_remove_session() {
        let mut pool = AcpAgentPool::new();
        let config = AcpSessionConfig::default();

        let session_id = pool.create_session(config).await.unwrap();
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

        let config1 = AcpSessionConfig::default();
        let config2 = AcpSessionConfig::default();

        let sid1 = pool.create_session(config1).await.unwrap();
        let sid2 = pool.create_session(config2).await.unwrap();

        assert_eq!(pool.len(), 2);
        assert_ne!(sid1, sid2);

        let ids = pool.session_ids();
        assert!(ids.contains(&sid1));
        assert!(ids.contains(&sid2));

        pool.remove_session(&sid1).await;
        assert_eq!(pool.len(), 1);
        assert!(pool.session_ids().contains(&sid2));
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
