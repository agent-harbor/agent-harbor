// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared agent process wrapper for multi-session process sharing.
//!
//! This module provides `SharedAgentProcess` which wraps a spawned ACP agent
//! subprocess and allows multiple sessions to share the same process.
//!
//! # Design
//!
//! The `SharedAgentProcess` manages:
//! - A single agent subprocess that can handle multiple sessions
//! - Stdin writing (shared among all sessions)
//! - Active session tracking (for lifecycle management)
//! - Activity tracking (for idle timeout)
//! - Pending request tracking (for response routing before sessionId is established)
//!
//! # Usage Pattern
//!
//! This module is designed to be used by two different contexts:
//!
//! ## Access Point (access_point.rs)
//! The access point spawns shared agent processes and routes client connections
//! to them. Each agent binary (e.g., opencode, goose) has at most one running
//! process, and multiple client connections can share the same process.
//!
//! ## ACP Agent Pool (acp_pool.rs)
//! The agent pool manages multiple `SharedAgentProcess` instances for different
//! agent binaries or configurations. It provides process lifecycle management
//! and idle timeout cleanup.
//!
//! # Thread Safety
//!
//! All public methods are async and use Arc<Mutex<...>> or Arc<RwLock<...>>
//! internally for thread-safe access. The struct itself is designed to be
//! wrapped in Arc for shared ownership.

use crate::pending_request::PendingRequestTracker;
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{Mutex, RwLock};
use tokio::time::Instant;
use tokio_util::codec::{FramedWrite, LinesCodec};

/// Shared agent process wrapper for multi-session process sharing.
///
/// This struct wraps a spawned ACP agent subprocess and provides infrastructure
/// for multiple sessions to share the same process. It handles:
/// - Stdin writing (serialized across sessions)
/// - Active session tracking (for lifecycle decisions)
/// - Activity tracking (for idle timeout)
/// - Pending request routing (for responses before sessionId is established)
///
/// # Design Notes
///
/// The stdout reader is NOT stored in this struct. Instead, it is taken via
/// `take_stdout()` and consumed by a message router task. This design ensures:
/// - Only one reader task per process (prevents race conditions)
/// - Clear ownership of the stdout stream
/// - Separation of concerns (routing logic lives outside this struct)
///
/// # Example
///
/// ```rust,ignore
/// use ah_agents::shared_process::SharedAgentProcess;
/// use tokio::process::Command;
///
/// // Spawn an agent process
/// let mut child = Command::new("opencode")
///     .arg("acp")
///     .stdin(std::process::Stdio::piped())
///     .stdout(std::process::Stdio::piped())
///     .spawn()?;
///
/// let stdin = child.stdin.take().expect("stdin");
/// let stdout = child.stdout.take().expect("stdout");
///
/// // Create shared process wrapper
/// let command_key = "opencode-acp".to_string();
/// let shared_process = Arc::new(SharedAgentProcess::new(child, stdin, command_key));
///
/// // Take stdout and spawn message router
/// let stdout = shared_process.take_stdout().expect("stdout not already taken");
/// spawn_message_router(shared_process.clone(), stdout);
///
/// // Register sessions
/// shared_process.add_session("session-1".to_string()).await;
/// shared_process.add_session("session-2".to_string()).await;
///
/// // Send messages
/// shared_process.send_message(r#"{"jsonrpc":"2.0","method":"ping"}"#).await?;
/// ```
pub struct SharedAgentProcess {
    /// Agent process handle (for cleanup and exit monitoring)
    ///
    /// The Child handle allows waiting for process termination and retrieving
    /// the exit status. It's stored in a Mutex to allow async wait() calls.
    child_handle: Arc<Mutex<Option<Child>>>,

    /// Writer to agent stdin (shared among all sessions)
    ///
    /// This framed writer sends newline-delimited JSON messages to the agent.
    /// It's serialized through a Mutex to ensure message atomicity across sessions.
    /// `None` once [`Self::close_input`] closed the agent's input.
    stdin_writer: Arc<Mutex<Option<FramedWrite<ChildStdin, LinesCodec>>>>,

    /// Set of active session IDs handled by this agent
    ///
    /// This tracks which sessions are currently using this process. When the
    /// set becomes empty, the process may be eligible for shutdown (depending
    /// on idle timeout policy).
    ///
    /// This field is public to allow direct access for complex routing logic
    /// (e.g., notifying all sessions of process exit).
    pub active_sessions: Arc<RwLock<HashSet<String>>>,

    /// Last activity timestamp (any message from any session)
    ///
    /// This is updated whenever a message is sent or received. It's used for
    /// idle timeout calculations.
    last_activity: Arc<Mutex<Instant>>,

    /// Pending request tracker for routing responses before sessionId is established
    ///
    /// This handles request ID rewriting and response routing for requests that
    /// are sent before the agent establishes a sessionId (e.g., session/new).
    /// It prevents ID collisions when multiple sessions use the same process.
    pending_request_tracker: PendingRequestTracker,

    /// Command identifier for process reuse (binary + args hash)
    ///
    /// This string uniquely identifies the agent command configuration. It's used
    /// by the agent pool to determine whether an existing process can be reused
    /// for a new session request.
    command_key: String,

    /// Channel for notifying when agent process exits
    ///
    /// This broadcast sender allows multiple listeners to be notified when the
    /// agent process terminates. This is useful for cleanup tasks and detecting
    /// unexpected process exits.
    exit_notifier: tokio::sync::broadcast::Sender<()>,
}

impl SharedAgentProcess {
    /// Create a new shared agent process wrapper.
    ///
    /// This constructor initializes the shared process wrapper with the given
    /// subprocess handle and stdin writer. The stdout reader should be taken
    /// separately via `take_stdout()` and consumed by a message router task.
    ///
    /// # Arguments
    ///
    /// * `child` - The spawned agent subprocess
    /// * `stdin_writer` - The framed stdin writer for sending messages to the agent
    /// * `command_key` - Unique identifier for this agent command configuration
    ///
    /// # Design Note
    ///
    /// The stdout is not passed to this constructor because it should be
    /// extracted from the child process and owned by a message router task.
    /// Use `take_stdout()` to extract it after construction.
    ///
    /// This method accepts a framed writer directly rather than raw stdin to
    /// match the initialization pattern where stdin is already framed.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let mut child = Command::new("opencode").arg("acp").spawn()?;
    /// let stdin = child.stdin.take().expect("stdin");
    /// let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
    /// let process = SharedAgentProcess::new(child, stdin_writer, "opencode-acp".to_string());
    /// ```
    pub fn new(
        child: Child,
        stdin_writer: FramedWrite<ChildStdin, LinesCodec>,
        command_key: String,
    ) -> Self {
        let (exit_tx, _) = tokio::sync::broadcast::channel(16);

        Self {
            child_handle: Arc::new(Mutex::new(Some(child))),
            stdin_writer: Arc::new(Mutex::new(Some(stdin_writer))),
            active_sessions: Arc::new(RwLock::new(HashSet::new())),
            last_activity: Arc::new(Mutex::new(Instant::now())),
            pending_request_tracker: PendingRequestTracker::new(),
            command_key,
            exit_notifier: exit_tx,
        }
    }

    /// Send a message to the agent process.
    ///
    /// This method sends a newline-delimited JSON message to the agent's stdin.
    /// It automatically updates the activity timestamp.
    ///
    /// # Arguments
    ///
    /// * `message` - The message to send (typically a JSON-RPC message)
    ///
    /// # Errors
    ///
    /// Returns an error if the write operation fails or the stdin pipe is closed.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let message = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    /// process.send_message(message).await?;
    /// ```
    pub async fn send_message(&self, message: &str) -> Result<()> {
        use futures::SinkExt;

        let mut writer = self.stdin_writer.lock().await;
        writer
            .as_mut()
            .context("the agent's input is closed")?
            .send(message.to_string())
            .await
            .context("send message to agent stdin")?;
        drop(writer);

        // Update activity timestamp after successful send
        self.update_activity().await;

        Ok(())
    }

    /// Close the agent's standard input: the end of input an ACP agent may
    /// take as the client's goodbye. Every later [`Self::send_message`]
    /// fails. Idempotent.
    pub async fn close_input(&self) {
        drop(self.stdin_writer.lock().await.take());
    }

    /// Add a session to the active sessions set.
    ///
    /// This registers a session ID as actively using this process. The session
    /// should be removed via `remove_session()` when it's no longer active.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The session identifier to register
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// process.add_session("session-123".to_string()).await;
    /// ```
    pub async fn add_session(&self, session_id: String) {
        let mut sessions = self.active_sessions.write().await;
        sessions.insert(session_id);
    }

    /// Remove a session from the active sessions set.
    ///
    /// This unregisters a session ID from this process. Returns `true` if this
    /// was the last active session, indicating the process may be eligible for
    /// shutdown.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The session identifier to unregister
    ///
    /// # Returns
    ///
    /// `true` if this was the last session (set is now empty), `false` otherwise.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let is_last = process.remove_session("session-123").await;
    /// if is_last {
    ///     // Consider shutting down the process
    /// }
    /// ```
    pub async fn remove_session(&self, session_id: &str) -> bool {
        let mut sessions = self.active_sessions.write().await;
        sessions.remove(session_id);
        sessions.is_empty()
    }

    /// Get the current number of active sessions.
    ///
    /// This returns the count of sessions currently registered with this process.
    ///
    /// # Returns
    ///
    /// The number of active sessions.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let count = process.session_count().await;
    /// println!("Process has {} active sessions", count);
    /// ```
    pub async fn session_count(&self) -> usize {
        self.active_sessions.read().await.len()
    }

    /// Update the last activity timestamp to now.
    ///
    /// This should be called whenever the process is actively used (e.g., when
    /// sending or receiving messages). It's used for idle timeout calculations.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// process.update_activity().await;
    /// ```
    pub async fn update_activity(&self) {
        *self.last_activity.lock().await = Instant::now();
    }

    /// Get the last activity timestamp.
    ///
    /// This returns the time of the last activity on this process. It can be
    /// used to calculate idle duration for timeout decisions.
    ///
    /// # Returns
    ///
    /// The instant of the last activity.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let last_activity = process.last_activity().await;
    /// let idle_duration = Instant::now().duration_since(last_activity);
    /// ```
    pub async fn last_activity(&self) -> Instant {
        *self.last_activity.lock().await
    }

    /// Get the command key for this process.
    ///
    /// The command key uniquely identifies the agent command configuration.
    /// It's used by the agent pool to determine process reuse eligibility.
    ///
    /// # Returns
    ///
    /// A reference to the command key string.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// if process.command_key() == "opencode-acp" {
    ///     // This is an opencode ACP process
    /// }
    /// ```
    pub fn command_key(&self) -> &str {
        &self.command_key
    }

    /// Register a pending request that expects a response.
    ///
    /// This delegates to the internal `PendingRequestTracker`. It returns a
    /// unique internal request ID (UUID) that should be used in place of the
    /// original request ID to prevent collisions.
    ///
    /// # Arguments
    ///
    /// * `original_request_id` - The original request ID from the client message
    /// * `tx` - A oneshot channel to send the response back when it arrives
    ///
    /// # Returns
    ///
    /// A UUID string to use as the request ID in the outgoing message.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let (tx, rx) = tokio::sync::oneshot::channel();
    /// let internal_id = process.register_pending_request(json!(123), tx).await;
    /// // Use internal_id in the request, wait for response on rx
    /// ```
    pub async fn register_pending_request(
        &self,
        original_request_id: serde_json::Value,
        tx: tokio::sync::oneshot::Sender<String>,
    ) -> String {
        self.pending_request_tracker
            .register_pending_request(original_request_id, tx)
            .await
    }

    /// Try to complete a pending request with a response.
    ///
    /// If a pending request is found with the given internal ID, this method
    /// restores the original request ID in the response and sends it through
    /// the registered channel.
    ///
    /// # Arguments
    ///
    /// * `internal_id` - The internal UUID returned by `register_pending_request()`
    /// * `response_line` - The full response message as a JSON string
    ///
    /// # Returns
    ///
    /// `true` if a pending request was found and completed, `false` otherwise.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let response_line = r#"{"jsonrpc":"2.0","id":"uuid-here","result":{}}"#;
    /// let completed = process.try_complete_pending_request(
    ///     &json!("uuid-here"),
    ///     response_line.to_string()
    /// ).await;
    /// ```
    pub async fn try_complete_pending_request(
        &self,
        internal_id: &serde_json::Value,
        response_line: String,
    ) -> bool {
        self.pending_request_tracker
            .try_complete_pending_request(internal_id, response_line)
            .await
    }

    /// Register a request ID to session ID mapping for response routing.
    ///
    /// This delegates to the internal `PendingRequestTracker`. It's used when
    /// responses may not include sessionId in their payload.
    ///
    /// # Arguments
    ///
    /// * `request_id` - The request ID to map
    /// * `session_id` - The session ID that originated the request
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// process.register_request_session(
    ///     "uuid-abc123".to_string(),
    ///     "session-xyz789".to_string()
    /// ).await;
    /// ```
    pub async fn register_request_session(&self, request_id: String, session_id: String) {
        self.pending_request_tracker
            .register_request_session(request_id, session_id)
            .await
    }

    /// Look up and remove a session ID by request ID.
    ///
    /// This delegates to the internal `PendingRequestTracker`. It's used when
    /// routing responses that don't include sessionId.
    ///
    /// # Arguments
    ///
    /// * `request_id` - The request ID to look up
    ///
    /// # Returns
    ///
    /// The session ID if found, or `None` if no mapping exists.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// if let Some(session_id) = process.take_request_session("uuid-abc123").await {
    ///     // Route response to this session
    /// }
    /// ```
    pub async fn take_request_session(&self, request_id: &str) -> Option<String> {
        self.pending_request_tracker.take_request_session(request_id).await
    }

    /// Take the stdout reader from the child process.
    ///
    /// This method extracts the stdout stream from the child process. It can
    /// only be called once - subsequent calls will return `None`.
    ///
    /// # Returns
    ///
    /// `Some(ChildStdout)` if stdout hasn't been taken yet, `None` otherwise.
    ///
    /// # Design Note
    ///
    /// This method is designed to be called once during initialization, before
    /// spawning a message router task. The stdout ownership is transferred to
    /// the router task, which is responsible for reading messages.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let stdout = process.take_stdout().expect("stdout not already taken");
    /// spawn_message_router(process.clone(), stdout);
    /// ```
    pub async fn take_stdout(&self) -> Option<ChildStdout> {
        let mut child = self.child_handle.lock().await;
        child.as_mut()?.stdout.take()
    }

    /// Get a reference to the exit notifier broadcast channel.
    ///
    /// This can be used to subscribe to process exit notifications. When the
    /// process terminates, a message will be sent on this channel.
    ///
    /// # Returns
    ///
    /// A reference to the broadcast sender.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let mut exit_rx = process.exit_notifier().subscribe();
    /// tokio::spawn(async move {
    ///     let _ = exit_rx.recv().await;
    ///     println!("Agent process exited");
    /// });
    /// ```
    pub fn exit_notifier(&self) -> &tokio::sync::broadcast::Sender<()> {
        &self.exit_notifier
    }

    /// Get a mutable reference to the child process handle.
    ///
    /// This provides access to the underlying Child process for operations
    /// like waiting for exit or sending signals.
    ///
    /// # Returns
    ///
    /// A reference to the Arc<Mutex<Option<Child>>>.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let mut child = process.child_handle().lock().await;
    /// if let Some(child) = child.as_mut() {
    ///     let status = child.wait().await?;
    /// }
    /// ```
    pub fn child_handle(&self) -> &Arc<Mutex<Option<Child>>> {
        &self.child_handle
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::process::Command;

    /// Spawn a short-lived child process for tests that just need a valid
    /// `Child` + stdin handle.
    ///
    /// `kill_on_drop(true)` is critical: nextest flags any child process that
    /// outlives the test as a LEAK. On Windows we use `ping` directly (not
    /// via `cmd /C`) so the direct child is the only process — `cmd /C ping`
    /// would leave `ping.exe` as a grandchild that `kill_on_drop`
    /// (TerminateProcess on the direct child only) cannot reap.
    fn spawn_short_sleep() -> tokio::process::Child {
        #[cfg(unix)]
        {
            Command::new("sleep")
                .arg("1")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .expect("spawn sleep")
        }
        #[cfg(windows)]
        {
            // `-w 1` sets a 1 ms per-ping timeout and `-n 60` ensures the
            // process lives long enough to complete the test even on a slow
            // box.  `kill_on_drop(true)` reaps it when the wrapper is dropped.
            Command::new("ping")
                .args(["-n", "60", "-w", "1", "127.0.0.1"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .expect("spawn ping")
        }
    }

    /// Verifies session add/remove and count tracking.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_session_management() {
        let mut child = spawn_short_sleep();

        let stdin = child.stdin.take().expect("stdin");
        let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
        let process = SharedAgentProcess::new(child, stdin_writer, "test".to_string());

        // Initially no sessions
        assert_eq!(process.session_count().await, 0);

        // Add sessions
        process.add_session("session-1".to_string()).await;
        assert_eq!(process.session_count().await, 1);

        process.add_session("session-2".to_string()).await;
        assert_eq!(process.session_count().await, 2);

        // Remove session (not last)
        let is_last = process.remove_session("session-1").await;
        assert!(!is_last);
        assert_eq!(process.session_count().await, 1);

        // Remove last session
        let is_last = process.remove_session("session-2").await;
        assert!(is_last);
        assert_eq!(process.session_count().await, 0);
    }

    /// Verifies that closing the agent's input is idempotent and fails every
    /// later send.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn closing_the_input_fails_every_later_send() {
        let mut child = spawn_short_sleep();

        let stdin = child.stdin.take().expect("stdin");
        let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
        let process = SharedAgentProcess::new(child, stdin_writer, "test".to_string());

        process.close_input().await;
        process.close_input().await;
        let error = process.send_message("{}").await.expect_err("a send after close");
        assert!(
            format!("{error:#}").contains("input is closed"),
            "unexpected error: {error:#}"
        );
    }

    /// Verifies activity timestamp updates correctly.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_activity_tracking() {
        let mut child = spawn_short_sleep();

        let stdin = child.stdin.take().expect("stdin");
        let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
        let process = SharedAgentProcess::new(child, stdin_writer, "test".to_string());

        let first_activity = process.last_activity().await;

        // Sleep a bit to ensure timestamp difference
        tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;

        process.update_activity().await;
        let second_activity = process.last_activity().await;

        assert!(second_activity > first_activity);
    }

    /// Verifies pending request registration and completion.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_pending_request_tracking() {
        let mut child = spawn_short_sleep();

        let stdin = child.stdin.take().expect("stdin");
        let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
        let process = SharedAgentProcess::new(child, stdin_writer, "test".to_string());

        // Register a pending request
        let (tx, rx) = tokio::sync::oneshot::channel();
        let original_id = json!(123);
        let internal_id = process.register_pending_request(original_id.clone(), tx).await;

        // Simulate a response with the internal ID
        let response = json!({
            "jsonrpc": "2.0",
            "id": internal_id,
            "result": {"status": "ok"}
        });

        let completed = process
            .try_complete_pending_request(response.get("id").unwrap(), response.to_string())
            .await;

        assert!(completed);

        // Verify the response was sent with restored ID
        let received = rx.await.expect("receive response");
        let received_json: serde_json::Value = serde_json::from_str(&received).expect("parse");
        assert_eq!(received_json.get("id").unwrap(), &original_id);
    }

    /// Verifies request-to-session mapping registration and retrieval.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_request_session_mapping() {
        let mut child = spawn_short_sleep();

        let stdin = child.stdin.take().expect("stdin");
        let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
        let process = SharedAgentProcess::new(child, stdin_writer, "test".to_string());

        let request_id = "req-123".to_string();
        let session_id = "session-456".to_string();

        // Register mapping
        process.register_request_session(request_id.clone(), session_id.clone()).await;

        // Retrieve mapping
        let retrieved = process.take_request_session(&request_id).await;
        assert_eq!(retrieved, Some(session_id));

        // Verify it was removed
        let retrieved_again = process.take_request_session(&request_id).await;
        assert_eq!(retrieved_again, None);
    }

    /// Verifies command key stored and retrieved correctly.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_command_key() {
        let mut child = spawn_short_sleep();

        let stdin = child.stdin.take().expect("stdin");
        let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
        let command_key = "opencode-acp".to_string();
        let process = SharedAgentProcess::new(child, stdin_writer, command_key.clone());

        assert_eq!(process.command_key(), command_key);
    }

    /// Verifies stdout can be taken once and returns None after.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_take_stdout() {
        let mut child = spawn_short_sleep();

        let stdin = child.stdin.take().expect("stdin");
        let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
        let process = SharedAgentProcess::new(child, stdin_writer, "test".to_string());

        // First take should succeed
        let stdout = process.take_stdout().await;
        assert!(stdout.is_some());

        // Second take should return None
        let stdout_again = process.take_stdout().await;
        assert!(stdout_again.is_none());
    }
}
