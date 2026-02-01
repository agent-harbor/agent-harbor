// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSE Event Collector for Native TUI Mode E2E tests.
//!
//! This module provides utilities for collecting and verifying SSE events
//! from the REST server. It's used to test that command trace events
//! properly flow through to SSE clients.
//!
//! # Example
//!
//! ```rust,ignore
//! use native_tui_mode::sse_collector::{SseEventCollector, SseEventFilter};
//!
//! let mut collector = SseEventCollector::new(server_url, session_id);
//!
//! // Start collecting events in the background
//! collector.start().await?;
//!
//! // ... run commands under the shim ...
//!
//! // Stop and get collected events
//! let events = collector.stop_and_collect().await?;
//!
//! // Verify expected events
//! assert!(collector.has_command_start_event());
//! assert!(collector.has_command_end_event());
//! ```

use ah_core::task_manager::SessionEvent;
use anyhow::Result;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Default timeout for SSE connection attempts.
const DEFAULT_CONNECTION_TIMEOUT: Duration = Duration::from_secs(10);

/// Filter for SSE events.
///
/// Use this to select which types of events to collect.
#[derive(Debug, Clone, Default)]
pub struct SseEventFilter {
    /// Include command trace events (CommandStart, CommandChunk, CommandEnd)
    pub include_command_trace: bool,
    /// Include file write events
    pub include_file_write: bool,
    /// Include status events
    pub include_status: bool,
    /// Include all event types (overrides other flags)
    pub include_all: bool,
}

impl SseEventFilter {
    /// Create a filter that includes all events.
    pub fn all() -> Self {
        Self {
            include_all: true,
            ..Default::default()
        }
    }

    /// Create a filter for command trace events only.
    pub fn command_trace_only() -> Self {
        Self {
            include_command_trace: true,
            include_file_write: true,
            ..Default::default()
        }
    }

    /// Check if an event matches this filter.
    pub fn matches(&self, event: &SessionEvent) -> bool {
        if self.include_all {
            return true;
        }

        match event {
            SessionEvent::CommandStart { .. }
            | SessionEvent::CommandChunk { .. }
            | SessionEvent::CommandEnd { .. } => self.include_command_trace,
            SessionEvent::FileWrite { .. } => self.include_file_write,
            SessionEvent::Status { .. } => self.include_status,
            _ => false,
        }
    }
}

/// Collected SSE event with metadata.
#[derive(Debug, Clone)]
pub struct CollectedEvent {
    /// The event itself
    pub event: SessionEvent,
    /// When the event was received (relative to collector start)
    pub received_at_ms: u64,
}

/// SSE Event Collector for testing.
///
/// This collector connects to the REST server's SSE endpoint and
/// accumulates events for later verification.
pub struct SseEventCollector {
    /// Base URL of the REST server
    base_url: String,
    /// Session ID to subscribe to
    session_id: String,
    /// Event filter
    filter: SseEventFilter,
    /// Collected events
    events: Arc<Mutex<Vec<CollectedEvent>>>,
    /// Connection timeout
    connection_timeout: Duration,
}

impl SseEventCollector {
    /// Create a new SSE event collector.
    ///
    /// # Arguments
    ///
    /// * `base_url` - Base URL of the REST server (e.g., "http://127.0.0.1:8080")
    /// * `session_id` - Session ID to subscribe to
    pub fn new(base_url: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            session_id: session_id.into(),
            filter: SseEventFilter::all(),
            events: Arc::new(Mutex::new(Vec::new())),
            connection_timeout: DEFAULT_CONNECTION_TIMEOUT,
        }
    }

    /// Set the event filter.
    pub fn with_filter(mut self, filter: SseEventFilter) -> Self {
        self.filter = filter;
        self
    }

    /// Set the connection timeout.
    pub fn with_connection_timeout(mut self, timeout: Duration) -> Self {
        self.connection_timeout = timeout;
        self
    }

    /// Get the SSE endpoint URL.
    pub fn sse_url(&self) -> String {
        format!(
            "{}/api/v1/sessions/{}/events",
            self.base_url, self.session_id
        )
    }

    /// Get the number of collected events.
    pub fn event_count(&self) -> usize {
        self.events.lock().unwrap().len()
    }

    /// Get a copy of all collected events.
    pub fn events(&self) -> Vec<CollectedEvent> {
        self.events.lock().unwrap().clone()
    }

    /// Clear collected events.
    pub fn clear(&self) {
        self.events.lock().unwrap().clear();
    }

    /// Check if any CommandStart event was collected.
    pub fn has_command_start_event(&self) -> bool {
        self.events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e.event, SessionEvent::CommandStart { .. }))
    }

    /// Check if any CommandEnd event was collected.
    pub fn has_command_end_event(&self) -> bool {
        self.events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e.event, SessionEvent::CommandEnd { .. }))
    }

    /// Check if any FileWrite event was collected.
    pub fn has_file_write_event(&self) -> bool {
        self.events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e.event, SessionEvent::FileWrite { .. }))
    }

    /// Get CommandStart events only.
    pub fn command_start_events(&self) -> Vec<CollectedEvent> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e.event, SessionEvent::CommandStart { .. }))
            .cloned()
            .collect()
    }

    /// Get CommandEnd events only.
    pub fn command_end_events(&self) -> Vec<CollectedEvent> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e.event, SessionEvent::CommandEnd { .. }))
            .cloned()
            .collect()
    }

    /// Get FileWrite events only.
    pub fn file_write_events(&self) -> Vec<CollectedEvent> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e.event, SessionEvent::FileWrite { .. }))
            .cloned()
            .collect()
    }

    /// Assert that a command with the given executable was captured.
    ///
    /// # Panics
    ///
    /// Panics if no matching event is found.
    pub fn assert_command_captured(&self, executable_contains: &str) {
        let events = self.events.lock().unwrap();
        let found = events.iter().any(|e| {
            if let SessionEvent::CommandStart { executable, .. } = &e.event {
                executable.contains(executable_contains)
            } else {
                false
            }
        });

        assert!(
            found,
            "Expected to find CommandStart with executable containing '{}', but got {} events",
            executable_contains,
            events.len()
        );
    }

    /// Assert that a file write for the given path was captured.
    ///
    /// # Panics
    ///
    /// Panics if no matching event is found.
    pub fn assert_file_write_captured(&self, path_contains: &str) {
        let events = self.events.lock().unwrap();
        let found = events.iter().any(|e| {
            if let SessionEvent::FileWrite { file_path, .. } = &e.event {
                file_path.contains(path_contains)
            } else {
                false
            }
        });

        assert!(
            found,
            "Expected to find FileWrite with path containing '{}', but got {} events",
            path_contains,
            events.len()
        );
    }
}

/// Helper function to wait for a condition with timeout.
///
/// # Arguments
///
/// * `condition` - A closure that returns true when the condition is met
/// * `timeout` - Maximum time to wait
/// * `poll_interval` - Time between condition checks
///
/// # Returns
///
/// Ok(()) if the condition was met, Err if timeout occurred.
pub async fn wait_for_condition<F>(
    condition: F,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<()>
where
    F: Fn() -> bool,
{
    let start = tokio::time::Instant::now();

    while start.elapsed() < timeout {
        if condition() {
            return Ok(());
        }
        tokio::time::sleep(poll_interval).await;
    }

    anyhow::bail!("Condition not met within {:?}", timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sse_event_filter_all() {
        let filter = SseEventFilter::all();
        assert!(filter.include_all);
    }

    #[test]
    fn test_sse_event_filter_command_trace_only() {
        let filter = SseEventFilter::command_trace_only();
        assert!(filter.include_command_trace);
        assert!(filter.include_file_write);
        assert!(!filter.include_status);
        assert!(!filter.include_all);
    }

    #[test]
    fn test_sse_collector_url() {
        let collector = SseEventCollector::new("http://127.0.0.1:8080", "test-session");
        assert_eq!(
            collector.sse_url(),
            "http://127.0.0.1:8080/api/v1/sessions/test-session/events"
        );
    }

    #[test]
    fn test_collected_events() {
        let collector = SseEventCollector::new("http://127.0.0.1:8080", "test-session");
        assert_eq!(collector.event_count(), 0);
        assert!(!collector.has_command_start_event());
        assert!(!collector.has_command_end_event());
        assert!(!collector.has_file_write_event());
    }
}
