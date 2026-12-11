// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unified Session Entry
//!
//! This module provides a shared abstraction for session state management used
//! by both the Access Point and ACP Pool architectures.
//!
//! # Purpose
//!
//! The `UnifiedSessionEntry` consolidates common session management functionality:
//! - Session state tracking (Created, Initializing, Active, etc.)
//! - Message rewriting for ID isolation
//! - Terminal command execution
//! - Message backlog for late joiners
//! - Translated events cache for semantic querying
//! - Broadcast channel for multi-client support
//!
//! # Architecture
//!
//! Both architectures wrap this unified entry:
//! - **Access Point**: `SessionEntry` wraps `UnifiedSessionEntry` + agent process info
//! - **ACP Pool**: `AcpAgentSession` wraps `UnifiedSessionEntry` + event handling
//!
//! This reduces code duplication by ~300 LOC while maintaining architectural flexibility.

use ah_config_types::sandbox::SandboxConfig;
use ah_core::task_manager::SessionEvent;
use ah_domain_types::SessionState;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, broadcast};

use crate::message_rewriter::MessageRewriter;
use crate::paths::default_session_socket_dir;
use crate::terminal_executor::{TerminalCommandExecutor, TerminalExecConfig};

/// Unified session state shared between Access Point and ACP Pool architectures.
///
/// This struct encapsulates the common state management for ACP sessions:
/// - Session state tracking (Created, Initializing, Active, etc.)
/// - Message rewriting for ID isolation
/// - Terminal command execution
/// - Message backlog for late joiners
/// - Translated events cache for semantic querying
/// - Broadcast channel for multi-client support
///
/// # Thread Safety
///
/// All mutable state is protected by `Arc<Mutex<>>` for safe concurrent access
/// from async tasks and multiple clients.
/// The ACP `session/request_permission` requests a session holds for a
/// person's answer instead of approving them itself
/// (`specs/REST-Service/API.md` § Answer a held question, the proposed
/// amendment of 2026-12-01). Off by default: a session approves the gate
/// itself, as before, unless its client turns holding on.
#[derive(Clone, Default)]
pub struct HeldPermissions {
    holding: Arc<std::sync::atomic::AtomicBool>,
    pending: Arc<std::sync::Mutex<VecDeque<HeldPermission>>>,
}

/// One held `session/request_permission`.
#[derive(Clone, Debug)]
pub struct HeldPermission {
    /// The request the session's events name it by (`agent_question.request`).
    pub key: String,
    /// The agent's JSON-RPC id of the request, to answer it with.
    pub request_id: serde_json::Value,
    /// The options the agent offered (`optionId`, `name`, `kind`).
    pub options: Vec<serde_json::Value>,
}

impl HeldPermissions {
    /// Hold permission requests from now on (`true`), or approve them as
    /// before (`false`).
    pub fn set_holding(&self, holding: bool) {
        self.holding.store(holding, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether permission requests are held.
    #[must_use]
    pub fn holding(&self) -> bool {
        self.holding.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Hold `held` until it is answered.
    pub fn hold(&self, held: HeldPermission) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.push_back(held);
        }
    }

    /// The oldest held request, removed: the one an answer is for (the agent
    /// blocks on it, so it is the only one in practice).
    #[must_use]
    pub fn take_oldest(&self) -> Option<HeldPermission> {
        self.pending.lock().ok().and_then(|mut pending| pending.pop_front())
    }
}

#[derive(Clone)]
pub struct UnifiedSessionEntry {
    /// Unique session identifier
    session_id: String,

    /// Current session state
    state: Arc<Mutex<SessionState>>,

    /// Message rewriter for ID translation
    /// Handles request ID rewriting and session ID rewriting for multi-tenant isolation
    message_rewriter: Arc<Mutex<MessageRewriter>>,

    /// Terminal command executor for handling terminal/create requests
    /// Spawns PassthroughRecorder instances for command execution
    terminal_executor: Arc<Mutex<TerminalCommandExecutor>>,

    /// Message backlog for late joiners (bounded)
    /// Stores raw ACP JSON messages in chronological order
    message_backlog: Arc<Mutex<VecDeque<String>>>,

    /// Maximum number of messages to keep in backlog
    max_backlog_messages: usize,

    /// Translated events cache for semantic querying
    /// Each message in the backlog can be optionally translated to SessionEvent(s)
    /// for richer querying capabilities
    translated_events: Arc<Mutex<Vec<SessionEvent>>>,

    /// Maximum number of translated events to cache
    max_translated_events: usize,

    /// Broadcast channel for raw JSON messages (optional)
    /// When Some, raw JSON messages are broadcast to all subscribers
    raw_broadcast: Option<broadcast::Sender<String>>,

    /// Last activity timestamp (for cleanup and idle detection)
    last_activity: Arc<Mutex<Instant>>,

    /// Working directory for terminal commands
    workspace_dir: Option<PathBuf>,

    /// Session socket directory for terminal/create interception.
    /// Used to create per-session IPC endpoints across platforms.
    session_socket_dir: PathBuf,

    /// Agent's original session ID (if different from ours)
    /// Used for message rewriting when agent uses different session ID
    agent_session_id: Arc<Mutex<Option<String>>>,

    /// The permission requests the session holds for a person's answer.
    held_permissions: HeldPermissions,
}

impl UnifiedSessionEntry {
    /// The permission requests the session holds for a person's answer.
    #[must_use]
    pub fn held_permissions(&self) -> &HeldPermissions {
        &self.held_permissions
    }

    /// Create a new unified session entry with builder pattern.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let entry = UnifiedSessionEntry::builder("session-123")
    ///     .workspace_dir(Some(PathBuf::from("/tmp/workspace")))
    ///     .max_backlog(1000)
    ///     .max_events(1000)
    ///     .build()?;
    /// ```
    pub fn builder(session_id: impl Into<String>) -> UnifiedSessionEntryBuilder {
        UnifiedSessionEntryBuilder::new(session_id)
    }

    /// Create a new unified session entry with default settings.
    ///
    /// # Arguments
    ///
    /// * `session_id` - Unique session identifier
    /// * `session_socket_dir` - Directory for session socket files
    ///
    /// # Returns
    ///
    /// A new `UnifiedSessionEntry` instance with default configuration.
    pub fn new(session_id: impl Into<String>, session_socket_dir: PathBuf) -> Self {
        Self::builder(session_id).session_socket_dir(session_socket_dir).build()
    }

    /// Get the session ID.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Get the current session state.
    pub async fn state(&self) -> SessionState {
        *self.state.lock().await
    }

    /// Set the session state.
    pub async fn set_state(&self, new_state: SessionState) {
        *self.state.lock().await = new_state;
    }

    /// Get a reference to the message rewriter.
    pub fn rewriter(&self) -> Arc<Mutex<MessageRewriter>> {
        self.message_rewriter.clone()
    }

    /// Get a reference to the terminal executor.
    pub fn executor(&self) -> Arc<Mutex<TerminalCommandExecutor>> {
        self.terminal_executor.clone()
    }

    /// Get a reference to the state Arc for background tasks.
    pub fn state_handle(&self) -> Arc<Mutex<SessionState>> {
        self.state.clone()
    }

    /// Get a reference to the message backlog Arc for background tasks.
    pub fn backlog_handle(&self) -> Arc<Mutex<VecDeque<String>>> {
        self.message_backlog.clone()
    }

    /// Get a reference to the translated events Arc for background tasks.
    pub fn events_handle(&self) -> Arc<Mutex<Vec<SessionEvent>>> {
        self.translated_events.clone()
    }

    /// Get a clone of the broadcast sender (if enabled).
    pub fn broadcast_sender(&self) -> Option<broadcast::Sender<String>> {
        self.raw_broadcast.clone()
    }

    /// Add a message to the backlog.
    ///
    /// The backlog is bounded by `max_backlog_messages`. When full, the oldest
    /// message is removed to make room for the new one.
    ///
    /// # Arguments
    ///
    /// * `message` - Raw JSON message to add to the backlog
    pub async fn add_to_backlog(&self, message: String) {
        if self.max_backlog_messages == 0 {
            return;
        }

        let mut backlog = self.message_backlog.lock().await;
        backlog.push_back(message);

        // Trim to max size
        while backlog.len() > self.max_backlog_messages {
            backlog.pop_front();
        }
    }

    /// Get a copy of the message backlog.
    ///
    /// Returns all messages currently in the backlog in chronological order.
    pub async fn get_backlog(&self) -> Vec<String> {
        self.message_backlog.lock().await.iter().cloned().collect()
    }

    /// Add a translated event to the cache.
    ///
    /// The cache is bounded by `max_translated_events`. When full, the oldest
    /// events are removed to make room for new ones.
    ///
    /// # Arguments
    ///
    /// * `event` - SessionEvent to add to the cache
    pub async fn add_event(&self, event: SessionEvent) {
        if self.max_translated_events == 0 {
            return;
        }

        let mut cache = self.translated_events.lock().await;
        cache.push(event);

        // Trim to max size (remove from front to keep most recent)
        let cache_len = cache.len();
        if cache_len > self.max_translated_events {
            cache.drain(0..(cache_len - self.max_translated_events));
        }
    }

    /// Get a copy of the translated events cache.
    ///
    /// Returns all SessionEvents currently in the cache in chronological order.
    pub async fn get_events(&self) -> Vec<SessionEvent> {
        self.translated_events.lock().await.clone()
    }

    /// Subscribe to the raw message broadcast channel.
    ///
    /// Returns `None` if broadcast mode is not enabled.
    ///
    /// # Returns
    ///
    /// * `Some(Receiver<String>)` - A receiver for raw JSON messages
    /// * `None` - If broadcast mode is not enabled
    pub fn subscribe(&self) -> Option<broadcast::Receiver<String>> {
        self.raw_broadcast.as_ref().map(|tx| tx.subscribe())
    }

    /// Broadcast a raw JSON message to all subscribers.
    ///
    /// This is a no-op if broadcast mode is not enabled.
    /// Send errors (no receivers or lagging receivers) are silently ignored.
    ///
    /// # Arguments
    ///
    /// * `message` - Raw JSON message to broadcast
    pub fn broadcast(&self, message: &str) {
        if let Some(tx) = &self.raw_broadcast {
            let _ = tx.send(message.to_string());
        }
    }

    /// Update the last activity timestamp to now.
    pub async fn update_activity(&self) {
        *self.last_activity.lock().await = Instant::now();
    }

    /// Get the last activity timestamp.
    pub async fn last_activity(&self) -> Instant {
        *self.last_activity.lock().await
    }

    /// Get the workspace directory.
    pub fn workspace_dir(&self) -> Option<&PathBuf> {
        self.workspace_dir.as_ref()
    }

    /// Get the session socket directory.
    pub fn session_socket_dir(&self) -> &PathBuf {
        &self.session_socket_dir
    }

    /// Get the agent's session ID (if different from ours).
    ///
    /// Returns `None` if the agent is using the same session ID as ours.
    pub async fn get_agent_session_id(&self) -> Option<String> {
        self.agent_session_id.lock().await.clone()
    }

    /// Set the agent's session ID.
    ///
    /// This should be called during session initialization if the agent
    /// returns a different session ID than the one we requested.
    ///
    /// # Arguments
    ///
    /// * `agent_sid` - The agent's session ID
    pub async fn set_agent_session_id(&self, agent_sid: Option<String>) {
        *self.agent_session_id.lock().await = agent_sid;
    }

    /// Check if broadcast mode is enabled.
    pub fn has_broadcast(&self) -> bool {
        self.raw_broadcast.is_some()
    }

    /// Get the maximum backlog size.
    pub fn max_backlog_messages(&self) -> usize {
        self.max_backlog_messages
    }

    /// Get the maximum events cache size.
    pub fn max_translated_events(&self) -> usize {
        self.max_translated_events
    }

    /// Adds a raw ACP message to the backlog and translates it to SessionEvents.
    ///
    /// This is a convenience method that:
    /// 1. Adds the raw JSON string to the message backlog
    /// 2. Parses it as an ACP message
    /// 3. Translates to SessionEvent(s)
    /// 4. Adds each SessionEvent to the translated events cache
    ///
    /// # Arguments
    /// * `raw_json` - The raw JSON-RPC message string from the agent
    ///
    /// # Returns
    /// The list of SessionEvents that were extracted (may be empty if parsing failed)
    pub async fn add_message_with_translation(&self, raw_json: &str) -> Vec<SessionEvent> {
        // Add to backlog first
        self.add_to_backlog(raw_json.to_string()).await;

        // Try to parse and translate
        let events = if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) {
            match ah_acp_bridge::parsing::parse_acp_message(&val) {
                Ok(acp_msg) => {
                    let events = ah_acp_bridge::acp_message_to_session_events(&acp_msg);
                    if !events.is_empty() {
                        tracing::debug!(
                            event_count = events.len(),
                            acp_msg = ?std::mem::discriminant(&acp_msg),
                            "Translated ACP message to {} SessionEvents",
                            events.len()
                        );
                    }
                    events
                }
                Err(e) => {
                    // Log parsing failures for session/update notifications that might contain ToolCallUpdate
                    if let Some(method) = val.get("method").and_then(|m| m.as_str()) {
                        if method == "session/update" {
                            tracing::warn!(
                                method = %method,
                                error = %e,
                                raw_json_preview = %&raw_json[..raw_json.len().min(500)],
                                "Failed to parse session/update notification"
                            );
                        }
                    }
                    Vec::new()
                }
            }
        } else {
            tracing::warn!(
                raw_json_preview = %&raw_json[..raw_json.len().min(200)],
                "Failed to parse raw JSON"
            );
            Vec::new()
        };

        // Add events to cache
        for event in &events {
            self.add_event(event.clone()).await;
        }

        events
    }
}

/// Builder for `UnifiedSessionEntry`.
///
/// Provides a fluent interface for constructing session entries with custom configuration.
pub struct UnifiedSessionEntryBuilder {
    session_id: String,
    workspace_dir: Option<PathBuf>,
    session_socket_dir: Option<PathBuf>,
    sandbox_config: Option<SandboxConfig>,
    max_backlog: usize,
    max_events: usize,
    enable_broadcast: bool,
    pty_cols: u16,
    pty_rows: u16,
    session_socket_grace_period: Duration,
    initial_state: SessionState,
    agent_session_id: Option<String>,
}

impl UnifiedSessionEntryBuilder {
    /// Create a new builder with default settings.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            workspace_dir: None,
            session_socket_dir: None,
            sandbox_config: None,
            max_backlog: 0,
            max_events: 0,
            enable_broadcast: false,
            pty_cols: 120,
            pty_rows: 40,
            session_socket_grace_period: Duration::from_secs(5),
            initial_state: SessionState::Created,
            agent_session_id: None,
        }
    }

    /// Set the workspace directory.
    pub fn workspace_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.workspace_dir = dir;
        self
    }

    /// Set the session socket directory.
    pub fn session_socket_dir(mut self, dir: PathBuf) -> Self {
        self.session_socket_dir = Some(dir);
        self
    }

    /// Set the sandbox configuration.
    pub fn sandbox_config(mut self, config: Option<SandboxConfig>) -> Self {
        self.sandbox_config = config;
        self
    }

    /// Set the maximum backlog size.
    pub fn max_backlog(mut self, max: usize) -> Self {
        self.max_backlog = max;
        self
    }

    /// Set the maximum events cache size.
    pub fn max_events(mut self, max: usize) -> Self {
        self.max_events = max;
        self
    }

    /// Enable broadcast mode with the specified backlog and events cache sizes.
    pub fn with_broadcast(mut self, max_backlog: usize, max_events: usize) -> Self {
        self.max_backlog = max_backlog;
        self.max_events = max_events;
        self.enable_broadcast = true;
        self
    }

    /// Set the PTY columns for terminal commands.
    pub fn pty_cols(mut self, cols: u16) -> Self {
        self.pty_cols = cols;
        self
    }

    /// Set the PTY rows for terminal commands.
    pub fn pty_rows(mut self, rows: u16) -> Self {
        self.pty_rows = rows;
        self
    }

    /// Set how long a completed terminal's session socket remains available.
    ///
    /// The grace window lets follower commands attach after a short-lived
    /// command has exited and replay the recorder backlog.
    pub fn session_socket_grace_period(mut self, grace_period: Duration) -> Self {
        self.session_socket_grace_period = grace_period;
        self
    }

    /// Set the initial session state.
    pub fn initial_state(mut self, state: SessionState) -> Self {
        self.initial_state = state;
        self
    }

    /// Set the agent's session ID (if different from ours).
    pub fn agent_session_id(mut self, agent_sid: Option<String>) -> Self {
        self.agent_session_id = agent_sid;
        self
    }

    /// Build the `UnifiedSessionEntry`.
    ///
    /// # Panics
    ///
    /// Panics if `session_socket_dir` is not set. Use `session_socket_dir()` to set it.
    pub fn build(self) -> UnifiedSessionEntry {
        let session_socket_dir = self.session_socket_dir.unwrap_or_else(default_session_socket_dir);

        // Create message rewriter
        let message_rewriter =
            MessageRewriter::new(self.session_id.clone(), self.agent_session_id.clone());

        // Create terminal executor
        let terminal_config = TerminalExecConfig {
            session_socket_dir: session_socket_dir.clone(),
            sandbox_config: self.sandbox_config,
            default_cwd: self.workspace_dir.clone(),
            output_byte_limit: Some(4 * 1024 * 1024), // 4 MiB
            session_socket_grace_period: self.session_socket_grace_period,
            pty_cols: self.pty_cols,
            pty_rows: self.pty_rows,
            ah_binary: None,
        };
        let terminal_executor = TerminalCommandExecutor::new(terminal_config);

        // Create broadcast channel if enabled
        let raw_broadcast = if self.enable_broadcast || self.max_backlog > 0 || self.max_events > 0
        {
            let (tx, _rx) = broadcast::channel(16);
            Some(tx)
        } else {
            None
        };

        UnifiedSessionEntry {
            session_id: self.session_id,
            state: Arc::new(Mutex::new(self.initial_state)),
            message_rewriter: Arc::new(Mutex::new(message_rewriter)),
            terminal_executor: Arc::new(Mutex::new(terminal_executor)),
            message_backlog: Arc::new(Mutex::new(VecDeque::new())),
            max_backlog_messages: self.max_backlog,
            translated_events: Arc::new(Mutex::new(Vec::new())),
            max_translated_events: self.max_events,
            raw_broadcast,
            last_activity: Arc::new(Mutex::new(Instant::now())),
            workspace_dir: self.workspace_dir,
            session_socket_dir,
            agent_session_id: Arc::new(Mutex::new(self.agent_session_id)),
            held_permissions: HeldPermissions::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies session entry creation with ID and initial state.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_basic_creation() {
        let entry = UnifiedSessionEntry::new("test-session", PathBuf::from("/tmp"));
        assert_eq!(entry.session_id(), "test-session");
        assert_eq!(entry.state().await, SessionState::Created);
    }

    /// Verifies builder pattern configures all session options.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_builder() {
        let entry = UnifiedSessionEntry::builder("test-session")
            .workspace_dir(Some(PathBuf::from("/workspace")))
            .max_backlog(100)
            .max_events(100)
            .pty_cols(80)
            .pty_rows(24)
            .build();

        assert_eq!(entry.session_id(), "test-session");
        assert_eq!(entry.max_backlog_messages(), 100);
        assert_eq!(entry.max_translated_events(), 100);
        assert!(entry.has_broadcast());
    }

    /// Verifies session state transitions work correctly.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_state_management() {
        let entry = UnifiedSessionEntry::new("test", PathBuf::from("/tmp"));
        assert_eq!(entry.state().await, SessionState::Created);

        entry.set_state(SessionState::Active).await;
        assert_eq!(entry.state().await, SessionState::Active);
    }

    /// Verifies backlog respects maximum size limit.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_backlog_bounded() {
        let entry = UnifiedSessionEntry::builder("test").max_backlog(3).build();

        entry.add_to_backlog("msg1".to_string()).await;
        entry.add_to_backlog("msg2".to_string()).await;
        entry.add_to_backlog("msg3".to_string()).await;
        entry.add_to_backlog("msg4".to_string()).await;

        let backlog = entry.get_backlog().await;
        assert_eq!(backlog.len(), 3);
        assert_eq!(backlog[0], "msg2");
        assert_eq!(backlog[2], "msg4");
    }

    /// Verifies broadcast channel sends messages to subscribers.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_broadcast_mode() {
        let entry = UnifiedSessionEntry::builder("test").with_broadcast(10, 10).build();

        assert!(entry.has_broadcast());

        let mut rx = entry.subscribe().expect("broadcast should be enabled");

        entry.broadcast("test message");

        let received = rx.recv().await.expect("should receive message");
        assert_eq!(received, "test message");
    }

    /// Verifies activity timestamp updates on update_activity call.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_activity_tracking() {
        let entry = UnifiedSessionEntry::new("test", PathBuf::from("/tmp"));

        let t1 = entry.last_activity().await;
        tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;

        entry.update_activity().await;
        let t2 = entry.last_activity().await;

        assert!(t2 > t1);
    }

    /// Verifies agent session ID get/set operations.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agent_session_id() {
        let entry = UnifiedSessionEntry::builder("test")
            .agent_session_id(Some("agent-123".to_string()))
            .build();

        let agent_sid = entry.get_agent_session_id().await;
        assert_eq!(agent_sid, Some("agent-123".to_string()));

        entry.set_agent_session_id(Some("agent-456".to_string())).await;
        let agent_sid = entry.get_agent_session_id().await;
        assert_eq!(agent_sid, Some("agent-456".to_string()));
    }

    /// Verifies ACP message translation and backlog addition.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_add_message_with_translation() {
        let entry = UnifiedSessionEntry::builder("test").max_backlog(10).max_events(10).build();

        // Test with a real ACP message that is known to translate
        // (session/update with agent_thought_chunk)
        let acp_message = r#"{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "test",
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {
                        "type": "text",
                        "text": "Test thought"
                    }
                }
            }
        }"#;

        let events = entry.add_message_with_translation(acp_message).await;

        // The parser may or may not extract events depending on the exact schema
        // The important thing is that the helper doesn't crash and adds to backlog

        // Check backlog contains the message (this always happens)
        let backlog = entry.get_backlog().await;
        assert_eq!(backlog.len(), 1);
        assert!(backlog[0].contains("thought"));

        // Check translated events cache matches what was returned
        let translated = entry.get_events().await;
        assert_eq!(
            translated.len(),
            events.len(),
            "Cache should match returned events"
        );
    }

    /// Verifies invalid JSON returns empty events but added to backlog.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_add_message_with_translation_invalid_json() {
        let entry = UnifiedSessionEntry::builder("test").max_backlog(10).max_events(10).build();

        // Test with invalid JSON
        let invalid_json = "not valid json";
        let events = entry.add_message_with_translation(invalid_json).await;

        // Should return empty vec for invalid JSON
        assert!(
            events.is_empty(),
            "Should return empty vec for invalid JSON"
        );

        // Backlog should still contain the message (added before parsing)
        let backlog = entry.get_backlog().await;
        assert_eq!(backlog.len(), 1);
        assert_eq!(backlog[0], invalid_json);

        // Events cache should be empty
        let translated = entry.get_events().await;
        assert!(
            translated.is_empty(),
            "Events cache should be empty for invalid JSON"
        );
    }

    /// Verifies non-ACP JSON translated to RawAcpMessage event.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_add_message_with_translation_valid_json_but_not_acp() {
        let entry = UnifiedSessionEntry::builder("test").max_backlog(10).max_events(10).build();

        // Test with valid JSON but not a valid ACP message
        // parse_acp_message will return Ok(AcpMessage::Unknown) for unrecognized messages,
        // which translates to a RawAcpMessage event (preserving the original message)
        let non_acp_json = r#"{"foo": "bar"}"#;
        let events = entry.add_message_with_translation(non_acp_json).await;

        // Unknown messages translate to exactly one RawAcpMessage event
        assert_eq!(
            events.len(),
            1,
            "Unknown messages should translate to RawAcpMessage"
        );

        // Verify it's a RawAcpMessage event
        match &events[0] {
            SessionEvent::RawAcpMessage { .. } => {
                // Expected
            }
            other => panic!("Expected RawAcpMessage, got {:?}", other),
        }

        // Backlog should contain the message
        let backlog = entry.get_backlog().await;
        assert_eq!(backlog.len(), 1);

        // Events cache should have the RawAcpMessage event
        let translated = entry.get_events().await;
        assert_eq!(
            translated.len(),
            1,
            "Events cache should contain RawAcpMessage"
        );
    }
}
