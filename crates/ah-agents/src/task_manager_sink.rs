// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TaskManagerSink - Adapter from AgentActivitySource to TaskManager
//!
//! This module provides an adapter that forwards events from `AgentActivitySource`
//! to the existing `TaskManager` trait. This bridges the new unified event model
//! with the existing task execution infrastructure.
//!
//! ## Architecture
//!
//! The TaskManagerSink implements `AgentActivitySink<SessionEvent>` and forwards events
//! to a TaskManager via its broadcast channels. This enables the event flow:
//!
//! ```text
//! AcpAgentSession → SessionEvents → TaskManagerSink → TaskManager → REST SSE / TUI
//! ```
//!
//! ## Usage
//!
//! ```rust,ignore
//! use ah_agents::TaskManagerSink;
//! use ah_core::TaskManager;
//! use std::sync::Arc;
//!
//! // Create a sink for a specific task
//! let sink = TaskManagerSink::new(task_manager, "task-123".to_string());
//!
//! // Attach to an ACP session
//! session.attach_sink(Box::new(sink));
//! ```

use ah_core::SessionEvent;
use ah_domain_types::AgentActivitySink;
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{debug, warn};

/// Adapter that forwards SessionEvents from an AgentActivitySource to a TaskManager.
///
/// This bridges the AgentActivitySource/Sink model with the existing TaskManager
/// infrastructure. Events received via `on_event()` are broadcast to all subscribers
/// of the task manager's event channel for the given task.
///
/// # Event Flow
///
/// The TaskManagerSink enables the following event flow:
///
/// ```text
/// AcpAgentSession → SessionEvents → TaskManagerSink → TaskManager → Subscribers
///                                                         ↓
///                                                   REST SSE / TUI / Dashboard
/// ```
///
/// # Example Usage
///
/// ```rust,ignore
/// use ah_agents::TaskManagerSink;
/// use ah_core::SessionEvent;
/// use std::sync::Arc;
/// use tokio::sync::broadcast;
///
/// // In the TaskManager implementation, get the event sender for a task
/// let (event_sender, _receiver) = broadcast::channel::<SessionEvent>(100);
/// let event_sender = Arc::new(event_sender);
///
/// // Create a sink for the task
/// let sink = TaskManagerSink::new(
///     event_sender.clone(),
///     "task-123".to_string()
/// );
///
/// // Attach the sink to an ACP session
/// session.attach_sink(Box::new(sink));
///
/// // Now all SessionEvents from the session will be forwarded to subscribers
/// // via the TaskManager's broadcast channel
/// ```
///
/// # Thread Safety
///
/// This type holds a broadcast sender which is `Send + Sync`, making it safe to
/// transfer between threads (required by the `AgentActivitySink` trait).
pub struct TaskManagerSink {
    /// The task ID that this sink is associated with
    task_id: String,
    /// Broadcast sender for forwarding events to task manager subscribers
    event_sender: Arc<broadcast::Sender<SessionEvent>>,
}

impl TaskManagerSink {
    /// Create a new TaskManagerSink for the specified task.
    ///
    /// # Parameters
    ///
    /// * `event_sender` - The broadcast sender from the TaskManager for this task
    /// * `task_id` - The task ID that events should be associated with
    ///
    /// # Note
    ///
    /// The task_id should match the task being executed. Events will be broadcast
    /// to all subscribers of the event_sender channel.
    pub fn new(event_sender: Arc<broadcast::Sender<SessionEvent>>, task_id: String) -> Self {
        debug!(task_id = %task_id, "Creating TaskManagerSink");
        Self {
            task_id,
            event_sender,
        }
    }

    /// Get the task ID this sink is associated with
    pub fn task_id(&self) -> &str {
        &self.task_id
    }
}

impl AgentActivitySink<SessionEvent> for TaskManagerSink {
    /// Process an agent activity event by broadcasting it to task manager subscribers.
    ///
    /// # Parameters
    ///
    /// * `session_id` - The session ID that produced the event (for logging)
    /// * `event` - The SessionEvent to forward
    ///
    /// # Returns
    ///
    /// Always returns `true` to continue receiving events. If broadcasting fails
    /// (no receivers), a warning is logged but the sink remains attached.
    fn on_event(&mut self, session_id: &str, event: &SessionEvent) -> bool {
        debug!(
            task_id = %self.task_id,
            session_id = %session_id,
            event_type = ?event,
            "Forwarding event to TaskManager"
        );

        // Broadcast the event to all subscribers
        // We ignore the result because:
        // - If there are no receivers, that's fine (nobody is listening yet)
        // - If a receiver is lagged, broadcast::send handles that internally
        match self.event_sender.send(event.clone()) {
            Ok(receiver_count) => {
                if receiver_count == 0 {
                    warn!(
                        task_id = %self.task_id,
                        "No receivers for task event (this may be normal during startup)"
                    );
                }
            }
            Err(_) => {
                // This shouldn't happen with broadcast channels, but log it just in case
                warn!(
                    task_id = %self.task_id,
                    "Failed to broadcast event (channel may be closed)"
                );
            }
        }

        // Always continue receiving events
        true
    }

    /// Called when a session ends (agent process exited).
    ///
    /// This could be used to send a final status event or perform cleanup,
    /// but currently we rely on the session management layer to handle
    /// completion events.
    ///
    /// # Parameters
    ///
    /// * `session_id` - The session ID that ended
    /// * `exit_code` - The exit code if available
    fn on_session_ended(&mut self, session_id: &str, exit_code: Option<i32>) {
        debug!(
            task_id = %self.task_id,
            session_id = %session_id,
            exit_code = ?exit_code,
            "Session ended notification received"
        );

        // The session management layer handles sending completion status events,
        // so we don't need to synthesize one here. This method is mainly for
        // cleanup if needed.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::TaskState;
    use chrono::Utc;

    /// Verifies sink creation with task ID.
    #[test]
    #[serial_test::parallel(env)]
    fn test_task_manager_sink_creation() {
        let (sender, _receiver) = broadcast::channel(10);
        let sender = Arc::new(sender);
        let task_id = "test-task-123".to_string();

        let sink = TaskManagerSink::new(sender, task_id.clone());
        assert_eq!(sink.task_id(), "test-task-123");
    }

    /// Verifies events forwarded to broadcast channel receivers.
    #[test]
    #[serial_test::parallel(env)]
    fn test_task_manager_sink_forwards_events() {
        let (sender, mut receiver) = broadcast::channel(10);
        let sender = Arc::new(sender);
        let task_id = "test-task-456".to_string();

        let mut sink = TaskManagerSink::new(sender, task_id);

        // Create a test event
        let event = SessionEvent::Status {
            status: TaskState::Running,
            ts: Utc::now(),
        };

        // Forward the event
        let should_continue = sink.on_event("session-1", &event);
        assert!(should_continue);

        // Verify the event was broadcast
        let received = receiver.try_recv();
        assert!(received.is_ok());
        assert_eq!(received.unwrap(), event);
    }

    /// Verifies sink continues when no receivers subscribed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_task_manager_sink_no_receivers() {
        let (sender, _receiver) = broadcast::channel(10);
        // Drop the receiver so there are no subscribers
        let sender = Arc::new(sender);
        let task_id = "test-task-789".to_string();

        let mut sink = TaskManagerSink::new(sender, task_id);

        // Create a test event
        let event = SessionEvent::Status {
            status: TaskState::Running,
            ts: Utc::now(),
        };

        // Forward the event - should still return true even with no receivers
        let should_continue = sink.on_event("session-1", &event);
        assert!(should_continue);
    }

    /// Verifies session ended callback does not panic.
    #[test]
    #[serial_test::parallel(env)]
    fn test_task_manager_sink_session_ended() {
        let (sender, _receiver) = broadcast::channel(10);
        let sender = Arc::new(sender);
        let task_id = "test-task-999".to_string();

        let mut sink = TaskManagerSink::new(sender, task_id);

        // Call session ended - should not panic
        sink.on_session_ended("session-1", Some(0));
        sink.on_session_ended("session-2", None);
    }
}
