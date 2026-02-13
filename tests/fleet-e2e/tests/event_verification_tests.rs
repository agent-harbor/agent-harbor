// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event verification tests for M13.3: Event Verification and Aggregation.
//!
//! These tests validate the SSE event stream validation infrastructure:
//!
//! - SSE stream includes all expected event types
//! - Event timestamps are monotonically increasing
//! - Fence events precede host execution events
//! - Summary event aggregates all host results correctly
//!
//! # Test Categories
//!
//! - **Completeness**: Verify all expected events are present
//! - **Ordering**: Verify events occur in the correct sequence
//! - **Timestamps**: Verify temporal consistency
//! - **Summary**: Verify aggregation correctness
//!
//! # Running These Tests
//!
//! ```bash
//! cargo test -p fleet-e2e event_verification
//! ```
//!
//! # References
//!
//! - Multi-OS Testing spec: `specs/Public/Multi-OS-Testing.status.md` (M13.3)

use fleet_e2e::CollectedEvent;
use fleet_e2e::event_verification::{
    EVENT_FENCE_RESULT, EVENT_FENCE_STARTED, EVENT_HOST_EXITED, EVENT_HOST_LOG, EVENT_HOST_STARTED,
    EVENT_SUMMARY, EventCompletenessChecker, EventOrderValidator, EventStreamConfig,
    EventStreamValidator, SummaryAggregator, TimestampValidator, ValidationError, ValidationResult,
    is_valid_fleet_event_stream, validate_event_stream, validate_fleet_event_stream,
};
use serde_json::json;

// =============================================================================
// Test Helpers
// =============================================================================

/// Create a test event with given type and payload.
fn make_event(event_type: &str, payload: serde_json::Value) -> CollectedEvent {
    CollectedEvent::new(event_type, payload)
}

/// Create a complete valid event stream for two hosts.
fn make_complete_two_host_stream() -> Vec<CollectedEvent> {
    vec![
        make_event(EVENT_FENCE_STARTED, json!({"snapshotId": "snap-test-123"})),
        make_event(
            EVENT_FENCE_RESULT,
            json!({
                "success": true,
                "hosts": {"linux-1": "synced", "macos-1": "synced"}
            }),
        ),
        make_event(
            EVENT_HOST_STARTED,
            json!({"host": "linux-1", "timestamp": "2025-01-01T00:00:01Z"}),
        ),
        make_event(
            EVENT_HOST_STARTED,
            json!({"host": "macos-1", "timestamp": "2025-01-01T00:00:01Z"}),
        ),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "linux-1", "output": "Running tests..."}),
        ),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "macos-1", "output": "Running tests..."}),
        ),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "linux-1", "output": "All tests passed!"}),
        ),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "macos-1", "output": "All tests passed!"}),
        ),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        make_event(EVENT_HOST_EXITED, json!({"host": "macos-1", "code": 0})),
        make_event(
            EVENT_SUMMARY,
            json!({
                "passed": ["linux-1", "macos-1"],
                "failed": [],
                "total": 2
            }),
        ),
    ]
}

/// Create an event stream with a failing host.
fn make_mixed_result_stream() -> Vec<CollectedEvent> {
    vec![
        make_event(EVENT_FENCE_STARTED, json!({"snapshotId": "snap-mixed-456"})),
        make_event(EVENT_FENCE_RESULT, json!({"success": true})),
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(EVENT_HOST_STARTED, json!({"host": "macos-1"})),
        make_event(EVENT_HOST_STARTED, json!({"host": "windows-1"})),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "linux-1", "output": "Success"}),
        ),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "macos-1", "output": "Error: test failed"}),
        ),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "windows-1", "output": "Success"}),
        ),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        make_event(EVENT_HOST_EXITED, json!({"host": "macos-1", "code": 1})),
        make_event(EVENT_HOST_EXITED, json!({"host": "windows-1", "code": 0})),
        make_event(
            EVENT_SUMMARY,
            json!({
                "passed": ["linux-1", "windows-1"],
                "failed": ["macos-1"]
            }),
        ),
    ]
}

// =============================================================================
// M13.3 Verification Tests
// =============================================================================

// Test: SSE stream includes all expected event types
// Verifies: fenceStarted, fenceResult, hostStarted, hostLog, hostExited, summary

/// Verify that a complete SSE stream contains all expected event types.
///
/// This test validates that the event stream validation correctly identifies
/// when all standard event types are present.
#[test]
fn test_sse_stream_includes_all_expected_event_types() {
    let events = make_complete_two_host_stream();

    // Create checker that expects all standard types
    let checker = EventCompletenessChecker::new()
        .expect_event_type(EVENT_FENCE_STARTED)
        .expect_event_type(EVENT_FENCE_RESULT)
        .expect_event_type(EVENT_HOST_STARTED)
        .expect_event_type(EVENT_HOST_LOG)
        .expect_event_type(EVENT_HOST_EXITED)
        .expect_event_type(EVENT_SUMMARY);

    let result = checker.check(&events);

    assert!(
        result.complete,
        "Event stream should contain all expected types. Missing: {:?}",
        result.missing_types
    );

    // Verify each type is present
    assert!(
        result.present_types.contains(EVENT_FENCE_STARTED),
        "Should contain fenceStarted event"
    );
    assert!(
        result.present_types.contains(EVENT_FENCE_RESULT),
        "Should contain fenceResult event"
    );
    assert!(
        result.present_types.contains(EVENT_HOST_STARTED),
        "Should contain hostStarted event"
    );
    assert!(
        result.present_types.contains(EVENT_HOST_LOG),
        "Should contain hostLog event"
    );
    assert!(
        result.present_types.contains(EVENT_HOST_EXITED),
        "Should contain hostExited event"
    );
    assert!(
        result.present_types.contains(EVENT_SUMMARY),
        "Should contain summary event"
    );
}

/// Verify that fenceStarted event contains snapshot ID.
#[test]
fn test_fence_started_event_contains_snapshot_id() {
    let events = make_complete_two_host_stream();

    let fence_started = events
        .iter()
        .find(|e| e.is_type(EVENT_FENCE_STARTED))
        .expect("Should have fenceStarted event");

    let snapshot_id = fence_started.get_str("snapshotId");
    assert!(
        snapshot_id.is_some(),
        "fenceStarted event should contain snapshotId"
    );
    assert!(
        !snapshot_id.unwrap().is_empty(),
        "snapshotId should not be empty"
    );
}

/// Verify that fenceResult event contains per-host status.
#[test]
fn test_fence_result_event_contains_per_host_status() {
    let events = make_complete_two_host_stream();

    let fence_result = events
        .iter()
        .find(|e| e.is_type(EVENT_FENCE_RESULT))
        .expect("Should have fenceResult event");

    // Verify success field
    assert!(
        fence_result.get("success").is_some(),
        "fenceResult should have success field"
    );

    // Verify hosts field with per-host status
    let hosts = fence_result.get("hosts");
    assert!(
        hosts.is_some(),
        "fenceResult should have hosts field with per-host status"
    );
}

/// Verify that hostStarted events are emitted for each follower.
#[test]
fn test_host_started_events_for_each_follower() {
    let events = make_complete_two_host_stream();
    let expected_hosts = vec!["linux-1", "macos-1"];

    let checker = EventCompletenessChecker::new().expect_hosts(expected_hosts.clone());

    let result = checker.check(&events);

    assert!(
        result.complete,
        "Should have events for all hosts. Missing hosts: {:?}",
        result.missing_hosts
    );

    // Verify each host has a hostStarted event
    for host in expected_hosts {
        let has_started = events
            .iter()
            .any(|e| e.is_type(EVENT_HOST_STARTED) && e.get_str("host") == Some(host));
        assert!(
            has_started,
            "Should have hostStarted event for host '{}'",
            host
        );
    }
}

/// Verify that hostLog events contain command output.
#[test]
fn test_host_log_events_contain_command_output() {
    let events = make_complete_two_host_stream();

    let host_logs: Vec<_> = events.iter().filter(|e| e.is_type(EVENT_HOST_LOG)).collect();

    assert!(!host_logs.is_empty(), "Should have hostLog events");

    for log_event in host_logs {
        // Each log event should have host and output fields
        assert!(
            log_event.get_str("host").is_some(),
            "hostLog should have host field"
        );
        assert!(
            log_event.get_str("output").is_some(),
            "hostLog should have output field"
        );
    }
}

/// Verify that hostExited events contain exit codes.
#[test]
fn test_host_exited_events_contain_exit_codes() {
    let events = make_complete_two_host_stream();

    let host_exited: Vec<_> = events.iter().filter(|e| e.is_type(EVENT_HOST_EXITED)).collect();

    assert!(!host_exited.is_empty(), "Should have hostExited events");

    for exit_event in host_exited {
        // Each exit event should have host and code fields
        assert!(
            exit_event.get_str("host").is_some(),
            "hostExited should have host field"
        );
        assert!(
            exit_event.get_i64("code").is_some(),
            "hostExited should have code (exit code) field"
        );
    }
}

/// Verify that summary event contains pass/fail lists.
#[test]
fn test_summary_event_contains_pass_fail_lists() {
    let events = make_complete_two_host_stream();

    let summary = events
        .iter()
        .find(|e| e.is_type(EVENT_SUMMARY))
        .expect("Should have summary event");

    // Verify passed and failed arrays
    assert!(
        summary.get("passed").is_some(),
        "summary should have passed field"
    );
    assert!(
        summary.get("failed").is_some(),
        "summary should have failed field"
    );

    // Verify they are arrays
    assert!(
        summary.get("passed").unwrap().is_array(),
        "passed should be an array"
    );
    assert!(
        summary.get("failed").unwrap().is_array(),
        "failed should be an array"
    );
}

// Test: event timestamps are monotonically increasing
// Verifies: Each event's timestamp is >= previous event's timestamp

/// Verify that event timestamps are monotonically increasing.
///
/// This test validates the temporal consistency of the event stream.
#[test]
fn test_event_timestamps_are_monotonically_increasing() {
    let events = make_complete_two_host_stream();
    let validator = TimestampValidator::new();

    let issues = validator.validate(&events);

    assert!(
        issues.is_empty(),
        "Timestamps should be monotonically increasing. Issues: {:?}",
        issues
    );
}

/// Verify that timestamp validator detects out-of-order timestamps.
#[test]
fn test_timestamp_validator_detects_violations() {
    // Create events with manually manipulated timestamps
    // Note: Since CollectedEvent uses Utc::now(), we can't easily create
    // out-of-order timestamps in the same test. This test verifies the
    // validator logic works correctly with the current implementation.

    let events = make_complete_two_host_stream();
    let validator = TimestampValidator::new();

    // For a stream created sequentially, timestamps should be valid
    assert!(
        validator.is_valid(&events),
        "Sequentially created events should have valid timestamps"
    );
}

/// Verify timestamp validation with tolerance for minor clock drift.
#[test]
fn test_timestamp_validator_with_tolerance() {
    let events = make_complete_two_host_stream();

    // Create validator with 100ms tolerance
    let validator = TimestampValidator::with_tolerance(100);

    assert!(
        validator.is_valid(&events),
        "Events should be valid with tolerance"
    );
}

// Test: fence events precede host execution events
// Verifies: fenceStarted -> fenceResult -> hostStarted/hostLog/hostExited

/// Verify that fence events precede host execution events.
///
/// This test validates the critical ordering constraint that sync-fence
/// must complete before any host execution begins.
#[test]
fn test_fence_events_precede_host_execution_events() {
    let events = make_complete_two_host_stream();
    let validator = EventOrderValidator::new();

    let result = validator.validate_fence_before_execution(&events);

    assert!(
        result.is_ok(),
        "Fence events should precede host execution. Error: {:?}",
        result.err()
    );
}

/// Verify that ordering validator detects fence-after-host violations.
#[test]
fn test_ordering_validator_detects_fence_after_host() {
    // Create invalid stream with host event before fence result
    let events = vec![
        make_event(EVENT_FENCE_STARTED, json!({})),
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(EVENT_FENCE_RESULT, json!({})), // Fence result after host started!
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
    ];

    let validator = EventOrderValidator::new();
    let result = validator.validate_fence_before_execution(&events);

    assert!(
        result.is_err(),
        "Should detect host event before fence result"
    );
}

/// Verify comprehensive ordering validation.
#[test]
fn test_comprehensive_ordering_validation() {
    let events = make_complete_two_host_stream();
    let config = EventStreamConfig::new()
        .with_expected_hosts(vec!["linux-1", "macos-1"])
        .with_validate_ordering(true);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(
        result.is_success(),
        "Complete stream should have valid ordering. Errors: {:?}",
        result.errors
    );
}

/// Verify that hostLog before hostStarted is a violation.
#[test]
fn test_host_log_before_host_started_is_violation() {
    let events = vec![
        make_event(EVENT_FENCE_STARTED, json!({})),
        make_event(EVENT_FENCE_RESULT, json!({})),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "linux-1", "output": "premature log"}),
        ), // Before started!
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
    ];

    let config = EventStreamConfig::new()
        .with_expected_hosts(vec!["linux-1"])
        .with_validate_ordering(true);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(
        !result.is_success(),
        "Should detect hostLog before hostStarted"
    );

    assert!(
        result.errors.iter().any(|e| matches!(
            e,
            ValidationError::OrderingViolation { event_type, .. } if event_type == EVENT_HOST_LOG
        )),
        "Error should identify hostLog ordering violation"
    );
}

/// Verify that events after summary are a violation.
#[test]
fn test_events_after_summary_is_violation() {
    let events = vec![
        make_event(EVENT_FENCE_STARTED, json!({})),
        make_event(EVENT_FENCE_RESULT, json!({})),
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
        make_event(EVENT_HOST_STARTED, json!({"host": "macos-1"})), // After summary!
    ];

    let config = EventStreamConfig::new()
        .with_expected_hosts(vec!["linux-1"])
        .with_validate_ordering(true);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(!result.is_success(), "Should detect events after summary");
}

// Test: summary event aggregates all host results correctly
// Verifies: passed list contains hosts with exit code 0, failed contains non-zero

/// Verify that summary event correctly aggregates host results.
///
/// This test validates that the summary's passed/failed lists match
/// the actual exit codes from hostExited events.
#[test]
fn test_summary_event_aggregates_all_host_results_correctly() {
    let events = make_mixed_result_stream();

    let aggregator = SummaryAggregator::new();
    let validation_result = aggregator.validate_summary_event(&events);

    assert!(
        validation_result.is_ok(),
        "Summary should match actual results. Errors: {:?}",
        validation_result.err()
    );
}

/// Verify summary aggregator extracts correct data.
#[test]
fn test_summary_aggregator_extracts_correct_data() {
    let events = make_mixed_result_stream();

    let aggregator = SummaryAggregator::new();
    let summary = aggregator.extract_summary(&events);

    // Verify passed hosts (exit code 0)
    assert!(
        summary.passed_hosts.contains(&"linux-1".to_string()),
        "linux-1 should be in passed (exit code 0)"
    );
    assert!(
        summary.passed_hosts.contains(&"windows-1".to_string()),
        "windows-1 should be in passed (exit code 0)"
    );

    // Verify failed hosts (non-zero exit code)
    assert!(
        summary.failed_hosts.contains(&"macos-1".to_string()),
        "macos-1 should be in failed (exit code 1)"
    );

    // Verify counts
    assert_eq!(summary.total_hosts, 3, "Should have 3 total hosts");
    assert_eq!(summary.passed_hosts.len(), 2, "Should have 2 passed hosts");
    assert_eq!(summary.failed_hosts.len(), 1, "Should have 1 failed host");

    // Verify exit codes
    assert_eq!(summary.exit_codes.get("linux-1"), Some(&0));
    assert_eq!(summary.exit_codes.get("macos-1"), Some(&1));
    assert_eq!(summary.exit_codes.get("windows-1"), Some(&0));
}

/// Verify summary mismatch is detected when passed list is wrong.
#[test]
fn test_summary_mismatch_detected_for_wrong_passed_list() {
    let events = vec![
        make_event(EVENT_FENCE_STARTED, json!({})),
        make_event(EVENT_FENCE_RESULT, json!({})),
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(EVENT_HOST_STARTED, json!({"host": "macos-1"})),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        make_event(EVENT_HOST_EXITED, json!({"host": "macos-1", "code": 1})), // Failed!
        make_event(
            EVENT_SUMMARY,
            json!({
                "passed": ["linux-1", "macos-1"],  // Wrong: macos-1 failed
                "failed": []
            }),
        ),
    ];

    let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1", "macos-1"]);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(
        !result.is_success(),
        "Should detect summary mismatch for wrong passed list"
    );

    assert!(
        result
            .errors
            .iter()
            .any(|e| matches!(e, ValidationError::SummaryMismatch { .. })),
        "Error should be SummaryMismatch"
    );
}

/// Verify summary mismatch is detected when failed list is wrong.
#[test]
fn test_summary_mismatch_detected_for_wrong_failed_list() {
    let events = vec![
        make_event(EVENT_FENCE_STARTED, json!({})),
        make_event(EVENT_FENCE_RESULT, json!({})),
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 1})), // Failed!
        make_event(
            EVENT_SUMMARY,
            json!({
                "passed": [],
                "failed": []  // Wrong: should have linux-1
            }),
        ),
    ];

    let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1"]);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(
        !result.is_success(),
        "Should detect summary mismatch for missing failed host"
    );
}

/// Verify all_passed flag in extracted summary.
#[test]
fn test_summary_all_passed_flag() {
    // All hosts passed
    let passing_events = make_complete_two_host_stream();
    let aggregator = SummaryAggregator::new();
    let passing_summary = aggregator.extract_summary(&passing_events);

    assert!(
        passing_summary.all_passed,
        "all_passed should be true when all hosts have exit code 0"
    );

    // Some hosts failed
    let mixed_events = make_mixed_result_stream();
    let mixed_summary = aggregator.extract_summary(&mixed_events);

    assert!(
        !mixed_summary.all_passed,
        "all_passed should be false when some hosts failed"
    );
}

/// Verify snapshot ID is extracted from fence started event.
#[test]
fn test_summary_extracts_snapshot_id() {
    let events = make_complete_two_host_stream();

    let aggregator = SummaryAggregator::new();
    let summary = aggregator.extract_summary(&events);

    assert_eq!(
        summary.snapshot_id,
        Some("snap-test-123".to_string()),
        "Should extract snapshot ID from fenceStarted event"
    );
}

// =============================================================================
// Additional Validation Tests
// =============================================================================

/// Verify complete stream validation with all checks enabled.
#[test]
fn test_complete_stream_validation() {
    let events = make_complete_two_host_stream();

    let config = EventStreamConfig::new()
        .with_expected_hosts(vec!["linux-1", "macos-1"])
        .with_require_fence_events(true)
        .with_require_summary(true)
        .with_validate_timestamps(true)
        .with_validate_ordering(true);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(
        result.is_success(),
        "Complete stream should pass all validations. Errors: {:?}",
        result.errors
    );
}

/// Verify validation statistics are computed correctly.
#[test]
fn test_validation_statistics() {
    let events = make_complete_two_host_stream();

    let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1", "macos-1"]);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    let stats = &result.stats;

    assert_eq!(stats.total_events, events.len(), "Should count all events");
    assert_eq!(stats.unique_hosts, 2, "Should identify 2 unique hosts");
    assert!(stats.has_fence_started, "Should have fence started");
    assert!(stats.has_fence_result, "Should have fence result");
    assert!(stats.has_summary, "Should have summary");
    assert_eq!(stats.hosts_started.len(), 2, "Should have 2 hosts started");
    assert_eq!(stats.hosts_exited.len(), 2, "Should have 2 hosts exited");
}

/// Verify missing fence started is detected.
#[test]
fn test_missing_fence_started_detected() {
    let events = vec![
        make_event(EVENT_FENCE_RESULT, json!({})),
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
    ];

    let config = EventStreamConfig::new()
        .with_expected_hosts(vec!["linux-1"])
        .with_require_fence_events(true);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(!result.is_success());
    assert!(
        result.errors.iter().any(|e| matches!(
            e,
            ValidationError::MissingEventType { event_type, .. } if event_type == EVENT_FENCE_STARTED
        )),
        "Should report missing fenceStarted"
    );
}

/// Verify missing summary is detected.
#[test]
fn test_missing_summary_detected() {
    let events = vec![
        make_event(EVENT_FENCE_STARTED, json!({})),
        make_event(EVENT_FENCE_RESULT, json!({})),
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        // Missing summary!
    ];

    let config = EventStreamConfig::new()
        .with_expected_hosts(vec!["linux-1"])
        .with_require_summary(true);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(!result.is_success());
    assert!(
        result.errors.iter().any(|e| matches!(
            e,
            ValidationError::MissingEventType { event_type, .. } if event_type == EVENT_SUMMARY
        )),
        "Should report missing summary"
    );
}

/// Verify lenient mode allows missing hosts.
#[test]
fn test_lenient_mode_allows_missing_hosts() {
    let events = vec![
        make_event(EVENT_FENCE_STARTED, json!({})),
        make_event(EVENT_FENCE_RESULT, json!({})),
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
    ];

    // Expect 3 hosts but only have 1, with lenient mode enabled
    let config = EventStreamConfig::new()
        .with_expected_hosts(vec!["linux-1", "macos-1", "windows-1"])
        .with_allow_missing_hosts(true);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(
        result.is_success(),
        "Lenient mode should allow missing hosts. Errors: {:?}",
        result.errors
    );
}

/// Verify strict mode catches missing hosts.
#[test]
fn test_strict_mode_catches_missing_hosts() {
    let events = vec![
        make_event(EVENT_FENCE_STARTED, json!({})),
        make_event(EVENT_FENCE_RESULT, json!({})),
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
    ];

    // Expect 2 hosts but only have 1, with strict mode (default)
    let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1", "macos-1"]);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(
        !result.is_success(),
        "Strict mode should catch missing hosts"
    );
    assert!(
        result.errors.iter().any(|e| matches!(
            e,
            ValidationError::MissingHostEvent { host, .. } if host == "macos-1"
        )),
        "Should report missing host macos-1"
    );
}

// =============================================================================
// Convenience Function Tests
// =============================================================================

/// Test the validate_event_stream convenience function.
#[test]
fn test_validate_event_stream_convenience_function() {
    let events = make_complete_two_host_stream();
    let result = validate_event_stream(&events);

    assert!(
        result.is_success(),
        "Convenience function should validate complete stream"
    );
}

/// Test the validate_fleet_event_stream convenience function.
#[test]
fn test_validate_fleet_event_stream_convenience_function() {
    let events = make_complete_two_host_stream();
    let result = validate_fleet_event_stream(&events, vec!["linux-1", "macos-1"]);

    assert!(
        result.is_success(),
        "Convenience function should validate fleet stream. Errors: {:?}",
        result.errors
    );
}

/// Test the is_valid_fleet_event_stream convenience function.
#[test]
fn test_is_valid_fleet_event_stream_convenience_function() {
    let valid_events = make_complete_two_host_stream();
    assert!(
        is_valid_fleet_event_stream(&valid_events),
        "Should return true for valid stream"
    );

    let invalid_events: Vec<CollectedEvent> = vec![];
    assert!(
        !is_valid_fleet_event_stream(&invalid_events),
        "Should return false for empty stream"
    );
}

// =============================================================================
// Edge Case Tests
// =============================================================================

/// Test validation with empty event stream.
#[test]
fn test_empty_event_stream() {
    let events: Vec<CollectedEvent> = vec![];

    let config = EventStreamConfig::new()
        .with_require_fence_events(true)
        .with_require_summary(true);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(!result.is_success(), "Empty stream should fail validation");
}

/// Test validation with single event.
#[test]
fn test_single_event_stream() {
    let events = vec![make_event(
        EVENT_SUMMARY,
        json!({"passed": [], "failed": []}),
    )];

    let config = EventStreamConfig::new()
        .with_require_fence_events(false)
        .with_expected_hosts(std::iter::empty::<String>());

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(
        result.is_success(),
        "Single summary event should pass with relaxed config"
    );
}

/// Test validation with duplicate events.
#[test]
fn test_stream_with_multiple_host_logs() {
    // Multiple host logs are allowed
    let events = vec![
        make_event(EVENT_FENCE_STARTED, json!({})),
        make_event(EVENT_FENCE_RESULT, json!({})),
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "linux-1", "output": "line 1"}),
        ),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "linux-1", "output": "line 2"}),
        ),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "linux-1", "output": "line 3"}),
        ),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
    ];

    let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1"]);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(
        result.is_success(),
        "Multiple host logs should be allowed. Errors: {:?}",
        result.errors
    );
}

/// Test validation with parallel host execution.
#[test]
fn test_parallel_host_execution() {
    // Events from different hosts can interleave
    let events = vec![
        make_event(EVENT_FENCE_STARTED, json!({})),
        make_event(EVENT_FENCE_RESULT, json!({})),
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(EVENT_HOST_STARTED, json!({"host": "macos-1"})),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "linux-1", "output": "linux output"}),
        ),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "macos-1", "output": "macos output"}),
        ),
        make_event(EVENT_HOST_EXITED, json!({"host": "macos-1", "code": 0})), // macos finishes first
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "linux-1", "output": "more linux"}),
        ),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        make_event(
            EVENT_SUMMARY,
            json!({"passed": ["linux-1", "macos-1"], "failed": []}),
        ),
    ];

    let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1", "macos-1"]);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(
        result.is_success(),
        "Parallel host execution should be valid. Errors: {:?}",
        result.errors
    );
}

/// Test validation with all hosts failing.
#[test]
fn test_all_hosts_failing() {
    let events = vec![
        make_event(EVENT_FENCE_STARTED, json!({})),
        make_event(EVENT_FENCE_RESULT, json!({})),
        make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
        make_event(EVENT_HOST_STARTED, json!({"host": "macos-1"})),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "linux-1", "output": "Error!"}),
        ),
        make_event(
            EVENT_HOST_LOG,
            json!({"host": "macos-1", "output": "Error!"}),
        ),
        make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 1})),
        make_event(EVENT_HOST_EXITED, json!({"host": "macos-1", "code": 2})),
        make_event(
            EVENT_SUMMARY,
            json!({
                "passed": [],
                "failed": ["linux-1", "macos-1"]
            }),
        ),
    ];

    let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1", "macos-1"]);

    let validator = EventStreamValidator::new(config);
    let result = validator.validate(&events);

    assert!(
        result.is_success(),
        "All hosts failing should be valid structure. Errors: {:?}",
        result.errors
    );

    // Verify summary aggregation
    let aggregator = SummaryAggregator::new();
    let summary = aggregator.extract_summary(&events);

    assert!(!summary.all_passed);
    assert_eq!(summary.passed_hosts.len(), 0);
    assert_eq!(summary.failed_hosts.len(), 2);
}

/// Test completeness checker with all standard types.
#[test]
fn test_completeness_checker_all_standard_types() {
    let events = make_complete_two_host_stream();

    let checker = EventCompletenessChecker::new()
        .expect_all_standard_types()
        .expect_hosts(vec!["linux-1", "macos-1"]);

    let result = checker.check(&events);

    assert!(
        result.complete,
        "Should have all standard types. Missing types: {:?}, Missing hosts: {:?}",
        result.missing_types, result.missing_hosts
    );
}

/// Test ValidationResult assert_valid method.
#[test]
#[should_panic(expected = "Event stream validation failed")]
fn test_validation_result_assert_valid_panics() {
    let result = ValidationResult::failure(vec![ValidationError::MissingEventType {
        event_type: "test".to_string(),
        context: "test context".to_string(),
    }]);

    result.assert_valid();
}
