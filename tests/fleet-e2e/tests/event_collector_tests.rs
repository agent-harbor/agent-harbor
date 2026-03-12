// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event collector tests for fleet E2E test infrastructure.
//!
//! These tests verify the SSE event collection and pattern matching
//! functionality of the FleetEventCollector and FleetEventMatcher.

use fleet_e2e::{
    CollectedEvent, EventPattern, FleetEventCollector, FleetEventMatcher, MockScenarioExecutor,
    ScenarioCommand, ScenarioResponse,
};
use serde_json::json;

// =============================================================================
// Unit Tests: CollectedEvent
// =============================================================================

#[test]
fn test_collected_event_creation() {
    let payload = json!({
        "host": "linux-1",
        "status": "started",
        "timestamp": "2025-01-01T00:00:00Z"
    });

    let event = CollectedEvent::new("host.started", payload.clone());

    assert_eq!(event.event_type, "host.started");
    assert_eq!(event.payload, payload);
    assert!(!event.received_at.to_string().is_empty());
}

#[test]
fn test_collected_event_type_matching() {
    let event = CollectedEvent::new("host.started", json!({}));

    // Exact match
    assert!(event.is_type("host.started"));

    // Partial match
    assert!(event.is_type("started"));
    assert!(event.is_type("host"));

    // No match
    assert!(!event.is_type("stopped"));
    assert!(!event.is_type("finished"));
}

#[test]
fn test_collected_event_field_access() {
    let event = CollectedEvent::new(
        "host.exited",
        json!({
            "host": "linux-1",
            "code": 0,
            "signal": null,
            "message": "Success"
        }),
    );

    // String field
    assert_eq!(event.get_str("host"), Some("linux-1"));
    assert_eq!(event.get_str("message"), Some("Success"));
    assert_eq!(event.get_str("missing"), None);

    // Integer field
    assert_eq!(event.get_i64("code"), Some(0));
    assert_eq!(event.get_i64("missing"), None);

    // Null field
    assert!(event.get("signal").is_some());
    assert!(event.get("signal").unwrap().is_null());
}

// =============================================================================
// Unit Tests: FleetEventCollector (Synchronous Operations)
// =============================================================================

#[test]
fn test_event_collector_find_by_type() {
    let mut collector = FleetEventCollector::new("http://localhost/events");

    // Add events directly for testing
    collector.events_mut().push(CollectedEvent::new(
        "host.started",
        json!({"host": "linux-1"}),
    ));
    collector.events_mut().push(CollectedEvent::new(
        "host.output",
        json!({"host": "linux-1", "data": "hello"}),
    ));
    collector.events_mut().push(CollectedEvent::new(
        "host.started",
        json!({"host": "macos-1"}),
    ));
    collector.events_mut().push(CollectedEvent::new(
        "host.exited",
        json!({"host": "linux-1", "code": 0}),
    ));

    // Find by type
    let started_events = collector.find_by_type("started");
    assert_eq!(started_events.len(), 2);

    let output_events = collector.find_by_type("output");
    assert_eq!(output_events.len(), 1);

    let exited_events = collector.find_by_type("exited");
    assert_eq!(exited_events.len(), 1);
}

#[test]
fn test_event_collector_find_first() {
    let mut collector = FleetEventCollector::new("http://localhost/events");

    collector.events_mut().push(CollectedEvent::new(
        "host.started",
        json!({"host": "linux-1"}),
    ));
    collector.events_mut().push(CollectedEvent::new(
        "host.started",
        json!({"host": "macos-1"}),
    ));

    let first = collector.find_first("started");
    assert!(first.is_some());
    assert_eq!(first.unwrap().get_str("host"), Some("linux-1"));

    let not_found = collector.find_first("finished");
    assert!(not_found.is_none());
}

#[test]
fn test_event_collector_has_event() {
    let mut collector = FleetEventCollector::new("http://localhost/events");

    collector.events_mut().push(CollectedEvent::new("host.started", json!({})));

    assert!(collector.has_event("started"));
    assert!(!collector.has_event("finished"));
}

#[test]
fn test_event_collector_count_and_clear() {
    let mut collector = FleetEventCollector::new("http://localhost/events");

    assert_eq!(collector.count(), 0);

    collector.events_mut().push(CollectedEvent::new("a", json!({})));
    collector.events_mut().push(CollectedEvent::new("b", json!({})));
    collector.events_mut().push(CollectedEvent::new("c", json!({})));

    assert_eq!(collector.count(), 3);

    collector.clear();
    assert_eq!(collector.count(), 0);
}

// =============================================================================
// Unit Tests: EventPattern
// =============================================================================

#[test]
fn test_event_pattern_type() {
    let pattern = EventPattern::event_type("host.started");

    // Matches
    let event1 = CollectedEvent::new("host.started", json!({}));
    assert!(matches_pattern(&pattern, &event1));

    // Does not match
    let event2 = CollectedEvent::new("host.stopped", json!({}));
    assert!(!matches_pattern(&pattern, &event2));
}

#[test]
fn test_event_pattern_field() {
    let pattern = EventPattern::field("host.exited", "code", 0);

    // Matches
    let event1 = CollectedEvent::new("host.exited", json!({"code": 0}));
    assert!(matches_pattern(&pattern, &event1));

    // Wrong value
    let event2 = CollectedEvent::new("host.exited", json!({"code": 1}));
    assert!(!matches_pattern(&pattern, &event2));

    // Wrong type
    let event3 = CollectedEvent::new("host.started", json!({"code": 0}));
    assert!(!matches_pattern(&pattern, &event3));
}

// Helper function to check if a pattern matches an event
fn matches_pattern(pattern: &EventPattern, event: &CollectedEvent) -> bool {
    match pattern {
        EventPattern::Type(t) => event.is_type(t),
        EventPattern::Field {
            event_type,
            field,
            value,
        } => event.is_type(event_type) && event.get(field).map(|v| v == value).unwrap_or(false),
        _ => false, // Other patterns need full event list
    }
}

// =============================================================================
// Unit Tests: FleetEventMatcher
// =============================================================================

#[test]
fn test_event_matcher_type_pattern() {
    let events = vec![
        CollectedEvent::new("host.started", json!({"host": "linux-1"})),
        CollectedEvent::new("host.output", json!({"host": "linux-1"})),
        CollectedEvent::new("host.exited", json!({"host": "linux-1"})),
    ];

    let matcher = FleetEventMatcher::new()
        .expect_type("host.started")
        .expect_type("host.output")
        .expect_type("host.exited");

    let result = matcher.verify(&events).expect("Verification failed");
    assert!(result.is_success(), "All patterns should match");
    assert_eq!(result.matched.len(), 3);
    assert!(result.unmatched.is_empty());
}

#[test]
fn test_event_matcher_type_pattern_failure() {
    let events = vec![CollectedEvent::new("host.started", json!({}))];

    let matcher = FleetEventMatcher::new()
        .expect_type("host.started")
        .expect_type("host.finished"); // This will fail

    let result = matcher.verify(&events).expect("Verification failed");
    assert!(!result.is_success(), "Pattern should not match");
    assert!(!result.unmatched.is_empty());
    assert!(!result.failures.is_empty());
}

#[test]
fn test_event_matcher_field_pattern() {
    let events = vec![
        CollectedEvent::new("host.exited", json!({"host": "linux-1", "code": 0})),
        CollectedEvent::new("host.exited", json!({"host": "macos-1", "code": 0})),
    ];

    let matcher = FleetEventMatcher::new().expect(EventPattern::field("host.exited", "code", 0));

    let result = matcher.verify(&events).expect("Verification failed");
    assert!(result.is_success());
}

#[test]
fn test_event_matcher_sequence_pattern() {
    let events = vec![
        CollectedEvent::new("fence.started", json!({})),
        CollectedEvent::new("host.started", json!({})),
        CollectedEvent::new("host.output", json!({})),
        CollectedEvent::new("host.exited", json!({})),
        CollectedEvent::new("summary", json!({})),
    ];

    let matcher = FleetEventMatcher::new().expect_sequence(vec![
        EventPattern::event_type("fence.started"),
        EventPattern::event_type("host.started"),
        EventPattern::event_type("summary"),
    ]);

    let result = matcher.verify(&events).expect("Verification failed");
    assert!(result.is_success(), "Sequence should match in order");
}

#[test]
fn test_event_matcher_sequence_pattern_wrong_order() {
    let events = vec![
        CollectedEvent::new("summary", json!({})),
        CollectedEvent::new("host.started", json!({})),
        CollectedEvent::new("fence.started", json!({})),
    ];

    let matcher = FleetEventMatcher::new().expect_sequence(vec![
        EventPattern::event_type("fence.started"),
        EventPattern::event_type("host.started"),
        EventPattern::event_type("summary"),
    ]);

    let result = matcher.verify(&events).expect("Verification failed");
    assert!(
        !result.is_success(),
        "Sequence should fail when out of order"
    );
}

#[test]
fn test_event_matcher_count_pattern() {
    let events = vec![
        CollectedEvent::new("host.started", json!({"host": "linux-1"})),
        CollectedEvent::new("host.started", json!({"host": "macos-1"})),
        CollectedEvent::new("host.started", json!({"host": "windows-1"})),
    ];

    // Correct count
    let matcher1 = FleetEventMatcher::new().expect(EventPattern::count("host.started", 3));

    let result1 = matcher1.verify(&events).expect("Verification failed");
    assert!(result1.is_success());

    // Wrong count
    let matcher2 = FleetEventMatcher::new().expect(EventPattern::count("host.started", 2));

    let result2 = matcher2.verify(&events).expect("Verification failed");
    assert!(!result2.is_success());
}

#[test]
fn test_event_matcher_for_each_host_pattern() {
    let events = vec![
        CollectedEvent::new("host.started", json!({"host": "linux-1"})),
        CollectedEvent::new("host.started", json!({"host": "macos-1"})),
    ];

    let matcher = FleetEventMatcher::new().expect(EventPattern::for_each_host(
        vec!["linux-1".to_string(), "macos-1".to_string()],
        EventPattern::event_type("host.started"),
    ));

    let result = matcher.verify(&events).expect("Verification failed");
    assert!(result.is_success());
}

#[test]
fn test_event_matcher_for_each_host_missing() {
    let events = vec![
        CollectedEvent::new("host.started", json!({"host": "linux-1"})),
        // macos-1 is missing
    ];

    let matcher = FleetEventMatcher::new().expect(EventPattern::for_each_host(
        vec!["linux-1".to_string(), "macos-1".to_string()],
        EventPattern::event_type("host.started"),
    ));

    let result = matcher.verify(&events).expect("Verification failed");
    assert!(!result.is_success(), "Should fail when host is missing");
}

#[test]
fn test_event_matcher_one_of_pattern() {
    let events = vec![CollectedEvent::new("host.exited", json!({"code": 0}))];

    let matcher = FleetEventMatcher::new().expect(EventPattern::one_of(vec![
        EventPattern::event_type("host.failed"),
        EventPattern::event_type("host.exited"),
    ]));

    let result = matcher.verify(&events).expect("Verification failed");
    assert!(result.is_success());
}

#[test]
fn test_event_matcher_not_pattern() {
    let events = vec![
        CollectedEvent::new("host.started", json!({})),
        CollectedEvent::new("host.exited", json!({})),
    ];

    // No error events - should pass
    let matcher1 =
        FleetEventMatcher::new().expect(EventPattern::not(EventPattern::event_type("error")));

    let result1 = matcher1.verify(&events).expect("Verification failed");
    assert!(result1.is_success());

    // Has host.started - NOT should fail
    let matcher2 = FleetEventMatcher::new()
        .expect(EventPattern::not(EventPattern::event_type("host.started")));

    let result2 = matcher2.verify(&events).expect("Verification failed");
    assert!(!result2.is_success());
}

// =============================================================================
// Unit Tests: MockScenarioExecutor
// =============================================================================

#[test]
fn test_mock_executor_basic() {
    let mut executor = MockScenarioExecutor::new();

    executor.expect(
        ScenarioCommand::new("echo hello"),
        ScenarioResponse::success("hello\n"),
    );

    let response = executor.execute("echo hello").expect("Execute failed");
    assert_eq!(response.exit_code, 0);
    assert_eq!(response.stdout, "hello\n");
    assert!(executor.all_expectations_met());
}

#[test]
fn test_mock_executor_failure_response() {
    let mut executor = MockScenarioExecutor::new();

    executor.expect(
        ScenarioCommand::new("fail"),
        ScenarioResponse::failure(1, "command failed"),
    );

    let response = executor.execute("fail").expect("Execute failed");
    assert_eq!(response.exit_code, 1);
    assert_eq!(response.stderr, "command failed");
}

#[test]
fn test_mock_executor_unexpected_command() {
    let executor = MockScenarioExecutor::new();

    let result = executor.execute("unexpected");
    assert!(result.is_err(), "Unexpected command should error");
}

#[test]
fn test_mock_executor_with_fallback() {
    let executor =
        MockScenarioExecutor::new().with_fallback(ScenarioResponse::success("fallback output"));

    let response = executor.execute("any command").expect("Execute failed");
    assert_eq!(response.stdout, "fallback output");
}

#[test]
fn test_mock_executor_loose_ordering() {
    let mut executor = MockScenarioExecutor::new().with_loose_ordering();

    executor.expect_all(vec![
        (
            ScenarioCommand::new("cmd1"),
            ScenarioResponse::success("out1"),
        ),
        (
            ScenarioCommand::new("cmd2"),
            ScenarioResponse::success("out2"),
        ),
        (
            ScenarioCommand::new("cmd3"),
            ScenarioResponse::success("out3"),
        ),
    ]);

    // Execute in different order
    let r2 = executor.execute("cmd2").expect("cmd2 failed");
    assert_eq!(r2.stdout, "out2");

    let r3 = executor.execute("cmd3").expect("cmd3 failed");
    assert_eq!(r3.stdout, "out3");

    let r1 = executor.execute("cmd1").expect("cmd1 failed");
    assert_eq!(r1.stdout, "out1");

    assert!(executor.all_expectations_met());
}

#[test]
fn test_mock_executor_history() {
    let executor = MockScenarioExecutor::new().with_fallback(ScenarioResponse::success("ok"));

    executor.execute("cmd1").expect("cmd1 failed");
    executor.execute("cmd2").expect("cmd2 failed");
    executor.execute("cmd3").expect("cmd3 failed");

    let history = executor.history();
    assert_eq!(history, vec!["cmd1", "cmd2", "cmd3"]);
}

#[test]
fn test_mock_executor_verify() {
    let mut executor = MockScenarioExecutor::new();

    executor.expect(ScenarioCommand::new("cmd"), ScenarioResponse::success("ok"));

    // Before execution
    assert!(executor.verify().is_err());

    // After execution
    executor.execute("cmd").expect("execute failed");
    assert!(executor.verify().is_ok());
}

#[test]
fn test_mock_executor_reset() {
    let mut executor = MockScenarioExecutor::new().with_fallback(ScenarioResponse::success("ok"));

    executor.expect(
        ScenarioCommand::new("cmd"),
        ScenarioResponse::success("specific"),
    );

    executor.execute("any").expect("execute failed");

    // Verify history
    assert_eq!(executor.history().len(), 1);

    // Reset
    executor.reset();

    assert!(executor.all_expectations_met());
    assert!(executor.history().is_empty());
}
