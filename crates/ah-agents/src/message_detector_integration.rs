// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration of AgentMessageDetector with RecordingSession
//!
//! This module provides utilities for integrating the [`AgentMessageDetector`] with
//! the [`RecordingSession`](ah_recorder::RecordingSession) to enable real-time agent
//! message detection during PTY recording.
//!
//! # Architecture
//!
//! The integration sits between the PTY event stream and the consumers (AHR file, SSE):
//!
//! ```text
//! PTY Master
//!      │
//!      ▼
//! RecordingSession.next_event()
//!      │
//!      ▼
//! ┌────────────────────────┐
//! │ MessageAwareRecording  │
//! │   - RecordingSession   │
//! │   - AgentMessageDetector│
//! └────────┬───────────────┘
//!          │
//!     ┌────┴────┐
//!     │         │
//!     ▼         ▼
//! AHR file   SessionEvent::AgentMessage
//! ```
//!
//! # Usage
//!
//! ```rust,ignore
//! use ah_agents::message_detector_integration::MessageAwareRecording;
//! use ah_core::observed_events::AgentType;
//! use ah_recorder::RecordingSession;
//!
//! // Create a recording session (from ah-recorder)
//! let session: RecordingSession = /* ... */;
//!
//! // Wrap it with message detection
//! let mut aware_session = MessageAwareRecording::new(session, AgentType::ClaudeCode);
//!
//! // Process events - messages are automatically detected
//! while let Some((event, messages)) = aware_session.next_event_with_messages().await {
//!     // Handle PTY event as usual
//!     aware_session.process_pty_event(event)?;
//!
//!     // Process any detected messages
//!     for msg in messages {
//!         // Emit SessionEvent::AgentMessage, update timeline, etc.
//!     }
//! }
//! ```

use ah_core::observed_events::AgentType;
use ah_recorder::{PtyEvent, RecordingSession};
use tokio::sync::broadcast;
use tracing::debug;

use crate::message_detector::{AgentMessageDetector, DetectedAgentMessage};

/// Callback type for message detection events.
///
/// This callback is invoked whenever a complete agent message is detected.
/// The callback receives the detected message and can emit events, update
/// timelines, or perform other processing.
pub type MessageCallback = Box<dyn FnMut(DetectedAgentMessage) + Send>;

/// Configuration for message-aware recording.
#[derive(Debug, Clone)]
pub struct MessageAwareConfig {
    /// The type of agent to detect messages from
    pub agent_type: AgentType,
    /// Whether to enable message detection (can be disabled for performance)
    pub detection_enabled: bool,
}

impl Default for MessageAwareConfig {
    fn default() -> Self {
        Self {
            agent_type: AgentType::Unknown("default".to_string()),
            detection_enabled: true,
        }
    }
}

impl MessageAwareConfig {
    /// Create a new config for the specified agent type.
    pub fn new(agent_type: AgentType) -> Self {
        Self {
            agent_type,
            detection_enabled: true,
        }
    }

    /// Disable message detection.
    pub fn with_detection_disabled(mut self) -> Self {
        self.detection_enabled = false;
        self
    }
}

/// A recording session wrapper that adds real-time agent message detection.
///
/// This wrapper processes PTY data through both the normal recording pipeline
/// and the [`AgentMessageDetector`] to identify agent messages in real-time.
pub struct MessageAwareRecording {
    /// The underlying recording session
    session: RecordingSession,
    /// The agent message detector
    detector: Option<AgentMessageDetector>,
    /// Configuration
    config: MessageAwareConfig,
    /// Broadcast channel for detected messages
    message_tx: broadcast::Sender<DetectedAgentMessage>,
}

impl MessageAwareRecording {
    /// Create a new message-aware recording wrapper.
    ///
    /// # Arguments
    ///
    /// * `session` - The underlying recording session
    /// * `agent_type` - The type of agent to detect messages from
    pub fn new(session: RecordingSession, agent_type: AgentType) -> Self {
        Self::with_config(session, MessageAwareConfig::new(agent_type))
    }

    /// Create a new message-aware recording with configuration.
    ///
    /// # Arguments
    ///
    /// * `session` - The underlying recording session
    /// * `config` - Configuration for message detection
    pub fn with_config(session: RecordingSession, config: MessageAwareConfig) -> Self {
        let detector = if config.detection_enabled {
            Some(AgentMessageDetector::new(config.agent_type.clone()))
        } else {
            None
        };

        // Create a broadcast channel with reasonable capacity
        // Messages are small, so 256 should be more than enough
        let (message_tx, _) = broadcast::channel(256);

        Self {
            session,
            detector,
            config,
            message_tx,
        }
    }

    /// Get a receiver for detected messages.
    ///
    /// This allows other components to subscribe to message events
    /// without being directly coupled to the recording loop.
    pub fn message_receiver(&self) -> broadcast::Receiver<DetectedAgentMessage> {
        self.message_tx.subscribe()
    }

    /// Get the agent type being detected.
    pub fn agent_type(&self) -> &AgentType {
        &self.config.agent_type
    }

    /// Check if message detection is enabled.
    pub fn is_detection_enabled(&self) -> bool {
        self.config.detection_enabled
    }

    /// Get the current byte offset from the underlying session.
    pub fn current_byte_offset(&self) -> u64 {
        self.session.current_byte_offset()
    }

    /// Get the next PTY event along with any detected messages.
    ///
    /// This is the main processing method. It receives the next PTY event
    /// from the channel and, if it's a data event, runs it through the
    /// message detector to identify agent messages.
    ///
    /// # Returns
    ///
    /// - `Some((event, messages))` - The PTY event and any detected messages
    /// - `None` - The PTY event channel has closed (child exited)
    pub async fn next_event_with_messages(
        &mut self,
    ) -> Option<(PtyEvent, Vec<DetectedAgentMessage>)> {
        let event = self.session.next_event().await?;

        // Process data through detector if enabled
        let messages = if let Some(ref mut detector) = self.detector {
            if let PtyEvent::Data(ref data) = event {
                // Sync byte offset with the recording session
                detector.set_byte_offset(self.session.current_byte_offset());

                // Detect messages in this data chunk
                let detected = detector.process_data(data);

                // Broadcast any detected messages
                for msg in &detected {
                    let _ = self.message_tx.send(msg.clone());
                }

                detected
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        Some((event, messages))
    }

    /// Process a PTY event through the underlying recording session.
    ///
    /// This delegates to [`RecordingSession::process_pty_event`].
    pub fn process_pty_event(&mut self, event: PtyEvent) -> anyhow::Result<()> {
        self.session.process_pty_event(event)
    }

    /// Process a snapshot event through the underlying session.
    pub fn process_snapshot_event(
        &mut self,
        snapshot_id: u64,
        label: Option<&str>,
        ts_ns: u64,
    ) -> anyhow::Result<()> {
        self.session.process_snapshot_event(snapshot_id, label, ts_ns)
    }

    /// Process a snapshot event with tool_use_id correlation.
    ///
    /// This delegates to [`RecordingSession::process_snapshot_event_with_correlation`].
    pub fn process_snapshot_event_with_correlation(
        &mut self,
        snapshot_id: u64,
        label: Option<&str>,
        ts_ns: u64,
        tool_use_id: Option<&str>,
        observed_event_idx: u32,
    ) -> anyhow::Result<()> {
        self.session.process_snapshot_event_with_correlation(
            snapshot_id,
            label,
            ts_ns,
            tool_use_id,
            observed_event_idx,
        )
    }

    /// Flush the detector and get any pending messages.
    ///
    /// Call this when the PTY stream ends to ensure any buffered message
    /// content is emitted.
    pub fn flush_detector(&mut self) -> Option<DetectedAgentMessage> {
        if let Some(ref mut detector) = self.detector {
            let msg = detector.flush();
            if let Some(ref m) = msg {
                let _ = self.message_tx.send(m.clone());
            }
            msg
        } else {
            None
        }
    }

    /// Get a mutable reference to the underlying session.
    ///
    /// Use this for operations that need direct access to the session,
    /// such as killing the child or writing input.
    pub fn session_mut(&mut self) -> &mut RecordingSession {
        &mut self.session
    }

    /// Get a reference to the underlying session.
    pub fn session(&self) -> &RecordingSession {
        &self.session
    }

    /// Consume this wrapper and return the underlying session.
    ///
    /// Before calling this, you should call `flush_detector()` to ensure
    /// any pending messages are emitted.
    pub fn into_session(self) -> RecordingSession {
        self.session
    }

    /// Finalize the recording session.
    ///
    /// This flushes the detector and then finalizes the underlying session.
    pub async fn finalize(mut self) -> anyhow::Result<()> {
        // Flush any pending messages
        if let Some(msg) = self.flush_detector() {
            debug!(content = %msg.content, "Flushed pending message during finalization");
        }

        // Finalize the underlying session
        self.session.finalize().await
    }
}

/// Convert a detected message to a SessionEvent::AgentMessage.
///
/// This is a convenience function for converting detected messages to the
/// event type used in the task manager event stream.
pub fn to_session_event(msg: &DetectedAgentMessage) -> ah_core::task_manager::SessionEvent {
    ah_core::task_manager::SessionEvent::AgentMessage {
        message_id: msg.message_id.clone(),
        content: msg.content.clone(),
        is_thinking: msg.is_thinking,
        pty_byte_offset: msg.start_byte_offset,
        ts: msg.detected_at,
    }
}

/// Convert a detected message to an ObservedEventKind::AgentMessage.
///
/// This creates the event kind for adding to an ObservedEventTimeline.
pub fn to_observed_event_kind(
    msg: &DetectedAgentMessage,
) -> ah_core::observed_events::ObservedEventKind {
    ah_core::observed_events::ObservedEventKind::AgentMessage {
        content: msg.content.clone(),
        is_thinking: msg.is_thinking,
    }
}

/// Create an ObservedEvent from a detected message.
///
/// This creates a complete ObservedEvent for adding to an ObservedEventTimeline.
pub fn to_observed_event(msg: &DetectedAgentMessage) -> ah_core::observed_events::ObservedEvent {
    ah_core::observed_events::ObservedEvent::with_timestamps(
        msg.message_id.clone(),
        to_observed_event_kind(msg),
        msg.detected_at,
        Some(msg.detected_at), // Completed immediately (not a long-running operation)
        msg.start_byte_offset,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test MessageAwareConfig creation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_creation() {
        let config = MessageAwareConfig::new(AgentType::ClaudeCode);
        assert!(config.detection_enabled);
        assert_eq!(config.agent_type, AgentType::ClaudeCode);

        let config = config.with_detection_disabled();
        assert!(!config.detection_enabled);
    }

    /// Test conversion functions.
    #[test]
    #[serial_test::parallel(env)]
    fn test_to_session_event() {
        let msg = DetectedAgentMessage::new("Test message".to_string(), 100, 200);

        let event = to_session_event(&msg);
        match event {
            ah_core::task_manager::SessionEvent::AgentMessage {
                content,
                is_thinking,
                pty_byte_offset,
                ..
            } => {
                assert_eq!(content, "Test message");
                assert!(!is_thinking);
                assert_eq!(pty_byte_offset, 100);
            }
            _ => panic!("Expected AgentMessage event"),
        }
    }

    /// Test observed event kind conversion.
    #[test]
    #[serial_test::parallel(env)]
    fn test_to_observed_event_kind() {
        let msg = DetectedAgentMessage::new("Test".to_string(), 0, 10).with_thinking(true);

        let kind = to_observed_event_kind(&msg);
        match kind {
            ah_core::observed_events::ObservedEventKind::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "Test");
                assert!(is_thinking);
            }
            _ => panic!("Expected AgentMessage kind"),
        }
    }

    /// Test full observed event creation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_to_observed_event() {
        let msg = DetectedAgentMessage::new("Content".to_string(), 50, 100);

        let event = to_observed_event(&msg);
        assert_eq!(event.id, msg.message_id);
        assert_eq!(event.pty_byte_offset, 50);
        assert!(event.completed_at.is_some());
    }
}
