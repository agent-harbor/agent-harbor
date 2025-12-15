// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP Agent Pool Management
//!
//! This module implements the `AcpAgentPool` component, which manages multiple
//! ACP agent sessions that can share agent processes.
//!
//! # Architecture
//!
//! The pool maintains a collection of `AcpAgentSession` instances, providing:
//! - Session lifecycle management (create, access, remove)
//! - Cross-session event polling (poll events from all sessions at once)
//! - Wait-for-events across all sessions
//!
//! # Design Notes
//!
//! For now, each session gets its own agent process. Process sharing and
//! multiplexing can be added later as an optimization.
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
use ah_domain_types::AgentActivitySource;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Notify;
use tracing::{debug, info, warn};

/// Pool of ACP agent processes that can handle multiple sessions.
///
/// ACP agents like opencode/goose support multiple sessions per process.
/// This pool manages process lifecycle and session multiplexing.
///
/// # Implementation Notes
///
/// Currently, each session gets its own agent process. Process sharing
/// can be added later as an optimization without changing the public API.
pub struct AcpAgentPool {
    /// Map of session ID to session instance
    sessions: HashMap<String, AcpAgentSession>,

    /// Notifier for wait_for_events across all sessions
    ///
    /// This is notified whenever any session has events available or ends.
    notify: Arc<Notify>,
}

impl AcpAgentPool {
    /// Create a new empty agent pool.
    pub fn new() -> Self {
        Self {
            sessions: HashMap::new(),
            notify: Arc::new(Notify::new()),
        }
    }

    /// Create a new session, potentially reusing an existing agent process.
    ///
    /// For now, each session gets its own process (can be optimized later).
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
            "Creating new ACP agent session in pool"
        );

        // Create the session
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
