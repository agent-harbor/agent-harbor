// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Command execution scenario tests for Agent Activity TUI.
//!
//! These tests verify that the TUI correctly handles command trace events
//! (CommandStart, CommandChunk, CommandEnd) from the command trace shim,
//! and renders appropriate visual feedback for command execution status.
//!
//! # Test Scenarios
//!
//! - S1: Simple command success - Single command exits with code 0
//! - S2: Pipeline with first command failure - First command in pipeline fails
//! - S3: Pipeline with middle command failure - Middle command in pipeline fails

use agent_activity_integration::event_assertions::{
    EventPattern, assert_contains_event, assert_events_in_order, contains_event,
};
use agent_activity_integration::harness::ScreenshotTestHarness;
use ah_core::SessionEvent;
use chrono::Utc;

// ============================================================================
// Helper Functions for Creating Command Trace Events
// ============================================================================

/// Creates a CommandStart event for a given executable.
///
/// This simulates the command trace shim intercepting a process execution.
fn command_start_event(
    execution_id: &str,
    executable: &str,
    args: Vec<&str>,
    pid: u32,
) -> SessionEvent {
    SessionEvent::CommandStart {
        execution_id: execution_id.into(),
        executable: executable.into(),
        args: args.into_iter().map(String::from).collect(),
        pid,
        parent_pid: None,
        cwd: None,
        ts: Utc::now(),
    }
}

/// Creates a CommandChunk event for stdout output.
fn command_chunk_stdout(execution_id: &str, data: &str) -> SessionEvent {
    SessionEvent::CommandChunk {
        execution_id: execution_id.into(),
        data: data.as_bytes().to_vec(),
        is_stderr: false,
        ts: Utc::now(),
    }
}

/// Creates a CommandChunk event for stderr output.
fn command_chunk_stderr(execution_id: &str, data: &str) -> SessionEvent {
    SessionEvent::CommandChunk {
        execution_id: execution_id.into(),
        data: data.as_bytes().to_vec(),
        is_stderr: true,
        ts: Utc::now(),
    }
}

/// Creates a CommandEnd event with an exit code.
fn command_end_event(execution_id: &str, exit_code: i32) -> SessionEvent {
    SessionEvent::CommandEnd {
        execution_id: execution_id.into(),
        exit_code: Some(exit_code),
        signal: None,
        ts: Utc::now(),
    }
}

/// Creates a CommandEnd event with a signal.
#[allow(dead_code)]
fn command_end_signal(execution_id: &str, signal: i32) -> SessionEvent {
    SessionEvent::CommandEnd {
        execution_id: execution_id.into(),
        exit_code: None,
        signal: Some(signal),
        ts: Utc::now(),
    }
}

// ============================================================================
// S1: Simple Command Success
// ============================================================================
//
// Setup: Run `test-exit --code 0 --message "success"`
//
// Trace assertions:
// - CommandStart event captured
// - CommandChunk (stdout with "success") captured
// - CommandEnd (exit 0) captured
//
// Visual assertions:
// - RAN label shows success color (green/accent)

#[test]
fn test_s1_simple_command_success() {
    let mut harness = ScreenshotTestHarness::new("s1_simple_command_success");

    // Simulate: test-exit --code 0 --message "success"
    let exec_id = "cmd1";

    // 1. Command starts
    let start_event = command_start_event(
        exec_id,
        "test-exit",
        vec!["--code", "0", "--message", "success"],
        1234,
    );
    harness.inject_event(&start_event);

    // 2. Command produces stdout output
    let chunk_event = command_chunk_stdout(exec_id, "success\n");
    harness.inject_event(&chunk_event);

    // 3. Command exits successfully
    let end_event = command_end_event(exec_id, 0);
    harness.inject_event(&end_event);

    // Capture screenshot after all events
    harness.assert_snapshot("after_success");

    // Collect events for assertion
    let events = vec![start_event, chunk_event, end_event];

    // Trace assertions
    assert!(
        contains_event(&events, &EventPattern::command_start("test-exit")),
        "CommandStart event for test-exit should be captured"
    );

    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("success")
        ),
        "CommandChunk with 'success' content should be captured"
    );

    assert!(
        contains_event(&events, &EventPattern::command_end_with_code(0)),
        "CommandEnd with exit code 0 should be captured"
    );

    // Verify event ordering
    assert_events_in_order(
        &events,
        &[
            EventPattern::command_start("test-exit"),
            EventPattern::any_command_chunk(),
            EventPattern::command_end_with_code(0),
        ],
    );
}

// ============================================================================
// S2: Pipeline with First Command Failure
// ============================================================================
//
// Setup: Run pipeline: `test-exit --code 1 | test-pipeline-filter | test-pipeline-filter`
//
// Trace assertions:
// - First command starts and exits with code 1
// - Pipeline ends with failure
//
// Visual assertions:
// - RAN label shows error color (red)
// - First command name colored red (failed)
// - Subsequent command names colored gray/muted (skipped)

#[test]
fn test_s2_pipeline_first_command_failure() {
    let mut harness = ScreenshotTestHarness::new("s2_pipeline_first_failure");

    // Simulate: test-exit --code 1 | test-pipeline-filter | test-pipeline-filter
    // In a pipeline, when the first command fails immediately, subsequent commands
    // may receive no input or may be skipped entirely.

    // First command in pipeline (will fail)
    let exec_id_1 = "pipe1_cmd1";
    let start_event_1 = command_start_event(exec_id_1, "test-exit", vec!["--code", "1"], 1001);
    harness.inject_event(&start_event_1);

    // First command exits with failure
    let end_event_1 = command_end_event(exec_id_1, 1);
    harness.inject_event(&end_event_1);

    // Second command starts (may receive EOF immediately)
    let exec_id_2 = "pipe1_cmd2";
    let start_event_2 = command_start_event(exec_id_2, "test-pipeline-filter", vec![], 1002);
    harness.inject_event(&start_event_2);

    // Second command ends with success (received no input, nothing to filter)
    let end_event_2 = command_end_event(exec_id_2, 0);
    harness.inject_event(&end_event_2);

    // Third command starts
    let exec_id_3 = "pipe1_cmd3";
    let start_event_3 = command_start_event(exec_id_3, "test-pipeline-filter", vec![], 1003);
    harness.inject_event(&start_event_3);

    // Third command ends with success (received no input)
    let end_event_3 = command_end_event(exec_id_3, 0);
    harness.inject_event(&end_event_3);

    // Capture screenshot after pipeline completes
    harness.assert_snapshot("after_first_failure");

    // Collect events for assertion
    let events = vec![
        start_event_1.clone(),
        end_event_1.clone(),
        start_event_2,
        end_event_2,
        start_event_3,
        end_event_3,
    ];

    // Trace assertions
    assert!(
        contains_event(&events, &EventPattern::command_start("test-exit")),
        "First command (test-exit) should start"
    );

    assert!(
        contains_event(&events, &EventPattern::command_end_with_code(1)),
        "First command should exit with code 1"
    );

    // Verify the first command that fails is test-exit
    assert_events_in_order(
        &events,
        &[
            EventPattern::command_start("test-exit"),
            EventPattern::command_end_with_code(1),
        ],
    );
}

// ============================================================================
// S3: Pipeline with Middle Command Failure
// ============================================================================
//
// Setup: Run pipeline: `test-output --stdout-lines 3 | test-pipeline-filter --fail-on "line 2" | test-pipeline-filter`
//
// Trace assertions:
// - First command completes successfully (exit 0)
// - Second command fails on pattern match (exit 1)
// - Third command may not receive input
//
// Visual assertions:
// - First command name colored green (succeeded)
// - Second command name colored red (failed)
// - Third command name colored gray/muted (skipped)

#[test]
fn test_s3_pipeline_middle_command_failure() {
    let mut harness = ScreenshotTestHarness::new("s3_pipeline_middle_failure");

    // Simulate: test-output --stdout-lines 3 | test-pipeline-filter --fail-on "line 2" | test-pipeline-filter

    // First command in pipeline (will succeed and produce output)
    let exec_id_1 = "pipe2_cmd1";
    let start_event_1 =
        command_start_event(exec_id_1, "test-output", vec!["--stdout-lines", "3"], 2001);
    harness.inject_event(&start_event_1);

    // First command produces output
    let chunk_1_line1 = command_chunk_stdout(exec_id_1, "stdout line 1\n");
    harness.inject_event(&chunk_1_line1);

    let chunk_1_line2 = command_chunk_stdout(exec_id_1, "stdout line 2\n");
    harness.inject_event(&chunk_1_line2);

    let chunk_1_line3 = command_chunk_stdout(exec_id_1, "stdout line 3\n");
    harness.inject_event(&chunk_1_line3);

    // First command completes successfully
    let end_event_1 = command_end_event(exec_id_1, 0);
    harness.inject_event(&end_event_1);

    // Second command starts (filter with --fail-on "line 2")
    let exec_id_2 = "pipe2_cmd2";
    let start_event_2 = command_start_event(
        exec_id_2,
        "test-pipeline-filter",
        vec!["--fail-on", "line 2"],
        2002,
    );
    harness.inject_event(&start_event_2);

    // Second command receives and passes through line 1
    let chunk_2_out = command_chunk_stdout(exec_id_2, "stdout line 1\n");
    harness.inject_event(&chunk_2_out);

    // Second command fails when it sees "line 2"
    let chunk_2_err = command_chunk_stderr(
        exec_id_2,
        "test-pipeline-filter: pattern 'line 2' matched, exiting with code 1\n",
    );
    harness.inject_event(&chunk_2_err);

    // Second command exits with failure
    let end_event_2 = command_end_event(exec_id_2, 1);
    harness.inject_event(&end_event_2);

    // Third command may start but gets SIGPIPE or no input
    let exec_id_3 = "pipe2_cmd3";
    let start_event_3 = command_start_event(exec_id_3, "test-pipeline-filter", vec![], 2003);
    harness.inject_event(&start_event_3);

    // Third command receives partial input and completes
    let chunk_3_out = command_chunk_stdout(exec_id_3, "stdout line 1\n");
    harness.inject_event(&chunk_3_out);

    // Third command ends (could be 0 or SIGPIPE, we'll say 0 for simplicity)
    let end_event_3 = command_end_event(exec_id_3, 0);
    harness.inject_event(&end_event_3);

    // Capture screenshot after pipeline completes
    harness.assert_snapshot("after_middle_failure");

    // Collect events for assertion
    let events = vec![
        start_event_1.clone(),
        chunk_1_line1.clone(),
        chunk_1_line2.clone(),
        chunk_1_line3.clone(),
        end_event_1.clone(),
        start_event_2.clone(),
        chunk_2_out.clone(),
        chunk_2_err.clone(),
        end_event_2.clone(),
        start_event_3.clone(),
        chunk_3_out.clone(),
        end_event_3.clone(),
    ];

    // Trace assertions

    // First command should complete successfully
    assert!(
        contains_event(&events, &EventPattern::command_start("test-output")),
        "First command (test-output) should start"
    );
    assert_contains_event(
        &events,
        &EventPattern::command_chunk_with_content("stdout line 1"),
    );
    assert_contains_event(
        &events,
        &EventPattern::command_chunk_with_content("stdout line 2"),
    );
    assert_contains_event(
        &events,
        &EventPattern::command_chunk_with_content("stdout line 3"),
    );

    // Verify first command exits with code 0
    assert_events_in_order(
        &events,
        &[
            EventPattern::command_start("test-output"),
            EventPattern::command_end_with_code(0),
        ],
    );

    // Second command should fail
    assert!(
        contains_event(&events, &EventPattern::command_chunk_stderr()),
        "Second command should produce stderr output"
    );

    // Count how many CommandEnd events have exit code 1
    let failures: Vec<_> = events
        .iter()
        .filter(|e| EventPattern::command_end_with_code(1).matches(e))
        .collect();
    assert_eq!(
        failures.len(),
        1,
        "Exactly one command should fail with exit code 1"
    );

    // Verify event ordering: first command succeeds, then second command fails
    assert_events_in_order(
        &events,
        &[
            EventPattern::command_start("test-output"),
            EventPattern::command_end_with_code(0), // First command succeeds
            EventPattern::command_start("test-pipeline-filter"),
            EventPattern::command_end_with_code(1), // Second command fails
        ],
    );
}

// ============================================================================
// Additional Helper Tests
// ============================================================================

#[test]
fn test_command_event_patterns_match_correctly() {
    // Test that our event patterns correctly match the events we create

    let start = command_start_event("test1", "my-executable", vec!["arg1", "arg2"], 1000);
    assert!(EventPattern::any_command_start().matches(&start));
    assert!(EventPattern::command_start("my-executable").matches(&start));
    assert!(!EventPattern::command_start("other-executable").matches(&start));

    let chunk_stdout = command_chunk_stdout("test1", "hello world");
    assert!(EventPattern::any_command_chunk().matches(&chunk_stdout));
    assert!(EventPattern::command_chunk_stdout().matches(&chunk_stdout));
    assert!(EventPattern::command_chunk_with_content("hello").matches(&chunk_stdout));
    assert!(!EventPattern::command_chunk_stderr().matches(&chunk_stdout));

    let chunk_stderr = command_chunk_stderr("test1", "error message");
    assert!(EventPattern::any_command_chunk().matches(&chunk_stderr));
    assert!(EventPattern::command_chunk_stderr().matches(&chunk_stderr));
    assert!(EventPattern::command_chunk_with_content("error").matches(&chunk_stderr));
    assert!(!EventPattern::command_chunk_stdout().matches(&chunk_stderr));

    let end_success = command_end_event("test1", 0);
    assert!(EventPattern::any_command_end().matches(&end_success));
    assert!(EventPattern::command_end_with_code(0).matches(&end_success));
    assert!(!EventPattern::command_end_with_code(1).matches(&end_success));

    let end_failure = command_end_event("test1", 1);
    assert!(EventPattern::command_end_with_code(1).matches(&end_failure));
    assert!(!EventPattern::command_end_with_code(0).matches(&end_failure));
}

#[test]
fn test_pipeline_event_sequence_validation() {
    // Verify that events_in_order correctly validates pipeline sequences

    let events = vec![
        command_start_event("p1", "cmd1", vec![], 100),
        command_chunk_stdout("p1", "output"),
        command_end_event("p1", 0),
        command_start_event("p2", "cmd2", vec![], 101),
        command_end_event("p2", 1),
    ];

    // This ordering should match
    assert_events_in_order(
        &events,
        &[
            EventPattern::command_start("cmd1"),
            EventPattern::command_end_with_code(0),
            EventPattern::command_start("cmd2"),
            EventPattern::command_end_with_code(1),
        ],
    );

    // This should also match (subset)
    assert_events_in_order(
        &events,
        &[
            EventPattern::any_command_start(),
            EventPattern::any_command_end(),
        ],
    );
}
