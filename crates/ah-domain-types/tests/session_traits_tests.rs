// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for session event architecture traits
//!
//! These tests verify that the AgentActivitySource and AgentActivitySink traits
//! can be implemented correctly and work with different event types.

use ah_domain_types::{AgentActivitySink, AgentActivitySource, SessionState};
use std::future::Future;
use tracing::debug;

/// Simple event type for testing
#[derive(Debug, Clone, PartialEq)]
enum TestEvent {
    Started,
    Message(String),
    Completed,
}

/// Mock implementation of AgentActivitySource for testing
struct MockSource {
    session_id: String,
    state: SessionState,
    events: Vec<TestEvent>,
    sinks: Vec<Box<dyn AgentActivitySink<TestEvent>>>,
    ended: bool,
}

impl MockSource {
    fn new(session_id: String) -> Self {
        Self {
            session_id,
            state: SessionState::Created,
            events: Vec::new(),
            sinks: Vec::new(),
            ended: false,
        }
    }

    fn add_event(&mut self, event: TestEvent) {
        if self.sinks.is_empty() {
            debug!(?event, "buffering event (no sinks attached)");
            self.events.push(event);
        } else {
            debug!(?event, "forwarding event to sinks");
            // Forward to sinks in push mode
            self.sinks.retain_mut(|sink| sink.on_event(&self.session_id, &event));
        }
    }

    fn set_state(&mut self, state: SessionState) {
        debug!(?state, "setting session state");
        self.state = state;
    }

    fn end(&mut self) {
        debug!(session_id = %self.session_id, "ending session");
        self.ended = true;
        let session_id = self.session_id.clone();
        for sink in &mut self.sinks {
            sink.on_session_ended(&session_id, Some(0));
        }
    }
}

impl AgentActivitySource<TestEvent> for MockSource {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn state(&self) -> SessionState {
        self.state
    }

    fn wait_for_events(&self) -> impl Future<Output = bool> + Send {
        // In real implementation, this would block until events arrive
        // For testing, we just check if there are buffered events or not ended
        let result = !self.events.is_empty() || !self.ended;
        async move { result }
    }

    fn poll_event(&mut self) -> Option<TestEvent> {
        if self.events.is_empty() {
            None
        } else {
            let event = self.events.remove(0);
            debug!(?event, "polled event from buffer");
            Some(event)
        }
    }

    fn attach_sink(&mut self, sink: Box<dyn AgentActivitySink<TestEvent>>) {
        debug!("attaching sink");
        self.sinks.push(sink);
    }

    fn detach_sinks(&mut self) {
        debug!(count = self.sinks.len(), "detaching all sinks");
        self.sinks.clear();
    }

    fn is_ended(&self) -> bool {
        self.ended
    }
}

/// Mock implementation of AgentActivitySink for testing
struct MockSink {
    events: Vec<(String, TestEvent)>,
    ended_sessions: Vec<(String, Option<i32>)>,
}

impl MockSink {
    fn new() -> Self {
        Self {
            events: Vec::new(),
            ended_sessions: Vec::new(),
        }
    }
}

impl AgentActivitySink<TestEvent> for MockSink {
    fn on_event(&mut self, session_id: &str, event: &TestEvent) -> bool {
        debug!(%session_id, ?event, "sink received event");
        self.events.push((session_id.to_string(), event.clone()));
        true // Continue receiving events
    }

    fn on_session_ended(&mut self, session_id: &str, exit_code: Option<i32>) {
        debug!(%session_id, ?exit_code, "sink received session ended");
        self.ended_sessions.push((session_id.to_string(), exit_code));
    }
}

/// Verifies that all `SessionState` enum variants are distinct from each other
/// and that equality comparison works correctly.
#[test]
fn session_state_values() {
    // Test that all session states are distinct
    let states = [
        SessionState::Created,
        SessionState::Initializing,
        SessionState::Active,
        SessionState::WaitingForInput,
        SessionState::Completed,
        SessionState::Failed,
    ];

    debug!("testing {} distinct session states", states.len());

    for (i, state1) in states.iter().enumerate() {
        for (j, state2) in states.iter().enumerate() {
            if i == j {
                debug!(?state1, "verifying state equals itself");
                assert_eq!(state1, state2);
            } else {
                debug!(?state1, ?state2, "verifying states are distinct");
                assert_ne!(state1, state2);
            }
        }
    }
}

/// Verifies that `AgentActivitySource` buffers events in pull mode and allows
/// consumers to retrieve them via `poll_event()` in FIFO order.
#[test]
fn source_pull_mode_basic() {
    let mut source = MockSource::new("test-session".to_string());
    source.set_state(SessionState::Active);

    debug!("adding test events to source");
    source.add_event(TestEvent::Started);
    source.add_event(TestEvent::Message("Hello".to_string()));
    source.add_event(TestEvent::Completed);

    // Verify session ID and state
    debug!(session_id = %source.session_id(), "verifying session ID");
    assert_eq!(source.session_id(), "test-session");
    assert_eq!(source.state(), SessionState::Active);

    // Poll events
    debug!("polling events from source");
    assert_eq!(source.poll_event(), Some(TestEvent::Started));
    assert_eq!(
        source.poll_event(),
        Some(TestEvent::Message("Hello".to_string()))
    );
    assert_eq!(source.poll_event(), Some(TestEvent::Completed));
    assert_eq!(source.poll_event(), None);
}

/// Verifies that `AgentActivitySource` forwards events directly to attached sinks
/// in push mode instead of buffering them.
#[test]
fn source_push_mode_basic() {
    let mut source = MockSource::new("test-session".to_string());
    source.set_state(SessionState::Active);

    debug!("attaching sink to enter push mode");
    let sink = Box::new(MockSink::new());
    source.attach_sink(sink);

    // Add events - they should go to sink, not buffer
    debug!("adding events (should go to sink, not buffer)");
    source.add_event(TestEvent::Started);
    source.add_event(TestEvent::Message("Hello".to_string()));

    // Verify events are not buffered
    debug!("verifying events are not buffered");
    assert_eq!(source.poll_event(), None);

    // End the session
    source.end();
    assert!(source.is_ended());
}

/// Verifies that `AgentActivitySink` receives events and session-ended notifications
/// through its callback methods with correct session IDs and event data.
#[test]
fn sink_receives_events() {
    let _source = MockSource::new("test-session".to_string());
    let mut sink = MockSink::new();

    // Manually send events to sink
    debug!("sending events directly to sink");
    assert!(sink.on_event("test-session", &TestEvent::Started));
    assert!(sink.on_event("test-session", &TestEvent::Message("Test".to_string())));

    // Verify events were received
    debug!(event_count = sink.events.len(), "verifying received events");
    assert_eq!(sink.events.len(), 2);
    assert_eq!(sink.events[0].0, "test-session");
    assert_eq!(sink.events[0].1, TestEvent::Started);
    assert_eq!(sink.events[1].0, "test-session");
    assert_eq!(sink.events[1].1, TestEvent::Message("Test".to_string()));

    // Test session ended callback
    debug!("testing session ended callback");
    sink.on_session_ended("test-session", Some(0));
    assert_eq!(sink.ended_sessions.len(), 1);
    assert_eq!(sink.ended_sessions[0].0, "test-session");
    assert_eq!(sink.ended_sessions[0].1, Some(0));
}

/// Verifies that an `AgentActivitySource` can switch between pull mode and push mode
/// by attaching and detaching sinks, with events routed correctly in each mode.
#[test]
fn mode_switching() {
    let mut source = MockSource::new("test-session".to_string());

    // Start in pull mode
    debug!("starting in pull mode");
    source.add_event(TestEvent::Message("Pull mode".to_string()));
    assert_eq!(
        source.poll_event(),
        Some(TestEvent::Message("Pull mode".to_string()))
    );

    // Switch to push mode
    debug!("switching to push mode");
    let sink = Box::new(MockSink::new());
    source.attach_sink(sink);
    source.add_event(TestEvent::Message("Push mode".to_string()));
    assert_eq!(source.poll_event(), None); // Events go to sink, not buffer

    // Switch back to pull mode
    debug!("switching back to pull mode");
    source.detach_sinks();
    source.add_event(TestEvent::Message("Pull mode again".to_string()));
    assert_eq!(
        source.poll_event(),
        Some(TestEvent::Message("Pull mode again".to_string()))
    );
}
