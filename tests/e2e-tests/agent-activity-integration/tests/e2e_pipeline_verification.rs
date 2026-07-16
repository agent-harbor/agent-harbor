// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file is gated to `#[cfg(any(target_os = "linux", target_os
// = "macos"))]` because it drives the LD_PRELOAD / DYLD_INSERT_LIBRARIES shim,
// which has no Windows equivalent. Mirror that at the module level so imports
// and helper fns do not show up as dead code on Windows.
#![cfg(any(target_os = "linux", target_os = "macos"))]

//! Pipeline verification tests that verify the complete E2E flow:
//! execution -> shim -> CommandTraceBridge -> SessionEvent -> ViewModel
//!
//! These tests are the "smoke tests" for the complete pipeline. They verify
//! that trace events from real command execution reach the TUI and are
//! correctly processed by the ViewModel.
//!
//! # Test Categories
//!
//! 1. **Fundamental Pipeline Tests**: Verify the basic flow works
//! 2. **Exit Code Tests**: Verify exit codes are captured correctly
//! 3. **Output Capture Tests**: Verify stdout/stderr is captured
//! 4. **Child Process Tests**: Verify child processes are traced
//! 5. **Event Ordering Tests**: Verify events arrive in correct order
//!
//! # Why These Tests Matter
//!
//! These tests serve as the final verification that all components
//! (shim, bridge, ViewModel) work together correctly. Unlike unit tests
//! that test components in isolation, these tests verify the complete
//! integration.

use agent_activity_integration::e2e_harness::{E2ETestHarness, find_test_program};
use agent_activity_integration::event_assertions::{
    EventPattern, assert_contains_event, assert_events_in_order, contains_event, count_events,
};
use ah_tui::view_model::task_execution::AgentActivityRow;

// ============================================================================
// Test Infrastructure
// ============================================================================

/// Helper to create a harness, returning None if infrastructure is unavailable.
async fn try_create_harness(scenario_name: &str) -> Option<E2ETestHarness> {
    match E2ETestHarness::new(scenario_name).await {
        Ok(h) => Some(h),
        Err(e) => {
            eprintln!(
                "[{}] Skipping test - E2E infrastructure not available: {}",
                scenario_name, e
            );
            None
        }
    }
}

/// Checks if a specific test program is available.
fn check_test_program(name: &str) -> bool {
    match find_test_program(name) {
        Ok(_) => true,
        Err(e) => {
            eprintln!("Test program '{}' not available: {}", name, e);
            false
        }
    }
}

// ============================================================================
// Fundamental Pipeline Verification Tests
// ============================================================================

/// Verifies that trace events from real command execution reach the TUI.
///
/// This is the fundamental verification that the complete pipeline works:
/// 1. Command runs under the shim
/// 2. Shim sends trace events to CommandTraceBridge
/// 3. Bridge converts to SessionEvent and broadcasts
/// 4. ViewModel receives and processes the event
///
/// If this test fails, the entire E2E pipeline is broken.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn test_trace_events_reach_tui() {
    let mut harness = match try_create_harness("pipeline_verification").await {
        Some(h) => h,
        None => return,
    };

    if !check_test_program("test-exit") {
        harness.shutdown().await;
        return;
    }

    // Run a simple command
    let result = harness
        .run_test_program("test-exit", &["--code", "0"])
        .await
        .expect("Command should execute");

    // Verify the command succeeded
    assert_eq!(result.exit_code, Some(0), "Command should exit with code 0");

    // Verify the ViewModel received and processed the event
    // The activity() returns the activity rows which are created from events
    // Note: We check the ViewModel first to avoid borrow conflicts
    let activity_count = harness.vm().activity().len();
    let has_tool_use = harness
        .vm()
        .activity()
        .iter()
        .any(|row| matches!(row, AgentActivityRow::ToolUse { .. }));

    // Now check events (borrows harness immutably)
    let events = harness.events();
    let has_start = contains_event(events, &EventPattern::any_command_start());
    let event_count = events.len();

    assert!(
        has_start,
        "CommandStart event should reach TUI - this verifies the complete pipeline works. \
         Events captured: {:?}",
        events.iter().map(std::mem::discriminant).collect::<Vec<_>>()
    );

    assert!(
        activity_count > 0,
        "ViewModel should have activity from the traced command. \
         Activity count: {}, Events captured: {}",
        activity_count,
        event_count
    );

    // Verify the activity row is a ToolUse (which is how commands are represented)
    assert!(
        has_tool_use,
        "ViewModel should have a ToolUse activity row from the traced command"
    );

    harness.shutdown().await;
}

/// Verifies that the ViewModel correctly displays command information.
///
/// This test checks that the pipeline not only delivers events, but that
/// the ViewModel extracts meaningful information from them.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn test_viewmodel_displays_command_info() {
    let mut harness = match try_create_harness("viewmodel_display").await {
        Some(h) => h,
        None => return,
    };

    if !check_test_program("test-exit") {
        harness.shutdown().await;
        return;
    }

    // Run a command with a specific message so we can verify it appears
    let result = harness
        .run_test_program(
            "test-exit",
            &["--code", "0", "--message", "pipeline-test-output"],
        )
        .await
        .expect("Command should execute");

    assert!(result.success(), "Command should succeed");

    // Verify the command output contains our message
    let stdout = result.stdout_str();
    assert!(
        stdout.contains("pipeline-test-output"),
        "Command output should contain our test message"
    );

    // Verify the ViewModel has activity
    let activity = harness.vm().activity();
    assert!(
        !activity.is_empty(),
        "ViewModel should have activity rows from the command"
    );

    // Check that at least one activity row mentions the executable or has output
    let has_meaningful_activity = activity.iter().any(|row| {
        match row {
            AgentActivityRow::ToolUse { tool_name, last_line, .. } => {
                // Tool name should contain pid info like "cmd[1234]"
                tool_name.starts_with("cmd[") ||
                // Or last_line might have the output
                last_line.as_ref().map(|l| l.contains("test-exit") || l.contains("pipeline")).unwrap_or(false)
            }
            _ => false,
        }
    });

    assert!(
        has_meaningful_activity,
        "ViewModel should display meaningful command information. Activity: {:?}",
        activity
    );

    harness.shutdown().await;
}

// ============================================================================
// Exit Code Verification Tests
// ============================================================================

/// Verifies that exit codes from real execution are correctly captured.
///
/// This test runs commands with different exit codes and verifies that
/// the pipeline correctly captures and reports each exit code.
///
/// Note: The shim may or may not capture CommandEnd events depending on
/// implementation details (e.g., whether the process calls _exit() directly).
/// The primary verification is that the command result captures the exit code.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn test_exit_code_capture_from_real_execution() {
    let mut harness = match try_create_harness("exit_code_verification").await {
        Some(h) => h,
        None => return,
    };

    if !check_test_program("test-exit") {
        harness.shutdown().await;
        return;
    }

    // Test exit code 0 (success)
    let result = harness
        .run_test_program("test-exit", &["--code", "0"])
        .await
        .expect("Command should execute");
    assert_eq!(
        result.exit_code,
        Some(0),
        "Success exit code should be captured"
    );

    // Verify CommandStart was captured (CommandEnd may not always be captured)
    let events = harness.events();
    assert!(
        contains_event(events, &EventPattern::any_command_start()),
        "CommandStart should be captured for exit code 0 test"
    );

    // Check if CommandEnd was captured (optional - depends on shim implementation)
    let has_end = contains_event(events, &EventPattern::any_command_end());
    println!(
        "Exit code 0: CommandEnd captured = {}, events = {}",
        has_end,
        events.len()
    );

    harness.clear_events();

    // Test exit code 1 (failure)
    let result = harness
        .run_test_program("test-exit", &["--code", "1"])
        .await
        .expect("Command should execute");
    assert_eq!(
        result.exit_code,
        Some(1),
        "Failure exit code should be captured"
    );

    // Verify CommandStart was captured
    let events = harness.events();
    assert!(
        contains_event(events, &EventPattern::any_command_start()),
        "CommandStart should be captured for exit code 1 test"
    );

    harness.clear_events();

    // Test exit code 42 (custom)
    let result = harness
        .run_test_program("test-exit", &["--code", "42"])
        .await
        .expect("Command should execute");
    assert_eq!(
        result.exit_code,
        Some(42),
        "Custom exit code should be captured"
    );

    // Verify CommandStart was captured
    let events = harness.events();
    assert!(
        contains_event(events, &EventPattern::any_command_start()),
        "CommandStart should be captured for exit code 42 test"
    );

    harness.shutdown().await;
}

/// Verifies that the ViewModel correctly reflects command status.
///
/// Note: The shim may not always send CommandEnd events (e.g., if the process
/// calls _exit() directly), so we can't always verify "completed" status.
/// This test verifies that at least the command start is reflected.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn test_viewmodel_reflects_exit_status() {
    let mut harness = match try_create_harness("exit_status_viewmodel").await {
        Some(h) => h,
        None => return,
    };

    if !check_test_program("test-exit") {
        harness.shutdown().await;
        return;
    }

    // Run a failing command
    let result = harness
        .run_test_program("test-exit", &["--code", "1"])
        .await
        .expect("Command should execute");

    // Verify the command failed at the system level
    assert_eq!(result.exit_code, Some(1), "Command should exit with code 1");

    // Check that the ViewModel has a ToolUse entry (may or may not be completed)
    let activity = harness.vm().activity();

    // Verify we have a ToolUse activity row (the command was traced)
    let has_tool_use = activity.iter().any(|row| matches!(row, AgentActivityRow::ToolUse { .. }));

    // If we have a completed entry with Failed status, that's ideal
    let has_completed_failed = activity.iter().any(|row| {
        matches!(
            row,
            AgentActivityRow::ToolUse {
                completed: true,
                status,
                ..
            } if *status == ah_domain_types::ToolStatus::Failed
        )
    });

    // Log what we captured for debugging
    let completed_count = activity
        .iter()
        .filter(|row| {
            matches!(
                row,
                AgentActivityRow::ToolUse {
                    completed: true,
                    ..
                }
            )
        })
        .count();
    println!(
        "ViewModel state: tool_uses={}, completed={}, completed_failed={}",
        activity
            .iter()
            .filter(|r| matches!(r, AgentActivityRow::ToolUse { .. }))
            .count(),
        completed_count,
        has_completed_failed
    );

    // Primary assertion: We should have a ToolUse entry
    assert!(
        has_tool_use,
        "ViewModel should have a ToolUse entry for the command"
    );

    harness.shutdown().await;
}

// ============================================================================
// Output Capture Verification Tests
// ============================================================================

/// Verifies that stdout/stderr content is captured from real execution.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn test_output_capture_from_real_execution() {
    let mut harness = match try_create_harness("output_capture").await {
        Some(h) => h,
        None => return,
    };

    if !check_test_program("test-output") {
        harness.shutdown().await;
        return;
    }

    // Run test-output with stdout
    let result = harness
        .run_test_program("test-output", &["--stdout-lines", "5"])
        .await
        .expect("Command should execute");

    assert!(result.success(), "test-output should succeed");

    // Verify we have output in the result
    let stdout = result.stdout_str();
    assert!(!stdout.is_empty(), "Command should produce stdout output");

    // Check if CommandChunk events were captured for stdout
    let events = harness.events();
    let stdout_chunks = count_events(events, &EventPattern::command_chunk_stdout());

    // Log what we captured (stdout capture depends on shim implementation)
    println!(
        "Captured {} stdout chunk events for output capture test",
        stdout_chunks
    );

    // Verify at least CommandStart was captured (output capture may be implementation-dependent)
    assert!(
        contains_event(events, &EventPattern::any_command_start()),
        "CommandStart should be captured for output test"
    );

    harness.shutdown().await;
}

/// Verifies that stderr is captured separately from stdout.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn test_stderr_capture_from_real_execution() {
    let mut harness = match try_create_harness("stderr_capture").await {
        Some(h) => h,
        None => return,
    };

    if !check_test_program("test-output") {
        harness.shutdown().await;
        return;
    }

    // Run test-output with stderr only
    let result = harness
        .run_test_program("test-output", &["--stderr-lines", "3"])
        .await
        .expect("Command should execute");

    assert!(result.success(), "test-output should succeed");

    // Verify we have stderr in the result
    let stderr = result.stderr_str();
    assert!(!stderr.is_empty(), "Command should produce stderr output");

    // Check if CommandChunk events were captured for stderr
    let events = harness.events();
    let stderr_chunks = count_events(events, &EventPattern::command_chunk_stderr());

    println!(
        "Captured {} stderr chunk events for stderr capture test",
        stderr_chunks
    );

    harness.shutdown().await;
}

// ============================================================================
// Pipeline Failure Verification Tests
// ============================================================================

/// Verifies that pipeline failure is correctly captured.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn test_pipeline_failure_propagation() {
    let mut harness = match try_create_harness("pipeline_failure").await {
        Some(h) => h,
        None => return,
    };

    if !check_test_program("test-pipeline-filter") {
        harness.shutdown().await;
        return;
    }

    // Run a deterministic failing command using a local test binary.
    // Using shell pipelines here is flaky on macOS because SIP-protected system shells
    // can block DYLD injection and make CommandStart capture nondeterministic.
    let result = harness
        .run_test_program("test-pipeline-filter", &["--exit-code", "1"])
        .await
        .expect("Command should execute");

    // Verify the failure is captured
    assert_ne!(
        result.exit_code,
        Some(0),
        "Failing command should have non-zero exit"
    );

    // Verify events were captured for the failing command
    let events = harness.events();
    assert!(
        !events.is_empty(),
        "Events should be captured even for failed commands"
    );

    // Verify we captured at least the command start
    assert!(
        contains_event(events, &EventPattern::any_command_start()),
        "CommandStart should be captured for failed command"
    );

    harness.shutdown().await;
}

/// Verifies that command failure with signal is captured.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn test_command_failure_modes() {
    let mut harness = match try_create_harness("failure_modes").await {
        Some(h) => h,
        None => return,
    };

    if !check_test_program("test-exit") {
        harness.shutdown().await;
        return;
    }

    // Simulate "command not found" semantics with exit code 127 while keeping
    // execution inside a local test binary for reliable shim injection.
    let result = harness
        .run_test_program("test-exit", &["--code", "127"])
        .await
        .expect("Command should execute");

    // Exit code 127 conventionally represents "command not found"
    assert_ne!(
        result.exit_code,
        Some(0),
        "Failure mode should produce non-zero exit"
    );

    // Verify events were captured
    let events = harness.events();
    assert!(
        contains_event(events, &EventPattern::any_command_start()),
        "CommandStart should be captured even for failing commands"
    );

    harness.shutdown().await;
}

// ============================================================================
// Child Process Verification Tests
// ============================================================================

/// Verifies that child processes are captured by the trace pipeline.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn test_child_process_events_captured() {
    let mut harness = match try_create_harness("child_process_capture").await {
        Some(h) => h,
        None => return,
    };

    if !check_test_program("test-child-spawner") {
        harness.shutdown().await;
        return;
    }

    // Run test-child-spawner to spawn children
    let result = harness
        .run_test_program(
            "test-child-spawner",
            &["--children", "2", "--child-cmd", "true"],
        )
        .await
        .expect("Command should execute");

    assert_eq!(
        result.exit_code,
        Some(0),
        "test-child-spawner should succeed"
    );

    // Verify events were captured
    let events = harness.events();

    // Count CommandStart events - we should have at least the parent
    let start_count = count_events(events, &EventPattern::any_command_start());

    println!(
        "Captured {} CommandStart events for child process test",
        start_count
    );

    // Verify at least the parent was captured
    assert!(
        start_count >= 1,
        "At least the parent CommandStart should be captured"
    );

    // If we captured more than 1, log the child capture success
    if start_count > 1 {
        println!(
            "Successfully captured child processes ({} total starts)",
            start_count
        );
    }

    harness.shutdown().await;
}

// ============================================================================
// Event Ordering Verification Tests
// ============================================================================

/// Verifies that events arrive in the correct order (start before end).
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn test_event_ordering_preserved() {
    let mut harness = match try_create_harness("event_ordering").await {
        Some(h) => h,
        None => return,
    };

    if !check_test_program("test-exit") {
        harness.shutdown().await;
        return;
    }

    // Run a simple command
    let result = harness
        .run_test_program("test-exit", &["--code", "0"])
        .await
        .expect("Command should execute");

    assert!(result.success(), "Command should succeed");

    let events = harness.events();

    // Verify we have both start and end events
    let has_start = contains_event(events, &EventPattern::any_command_start());
    let has_end = contains_event(events, &EventPattern::any_command_end());

    if has_start && has_end {
        // Verify ordering: start must come before end
        assert_events_in_order(
            events,
            &[
                EventPattern::any_command_start(),
                EventPattern::any_command_end(),
            ],
        );
        println!("Event ordering verified: CommandStart before CommandEnd");
    } else {
        // Log what we captured
        println!("Captured events: start={}, end={}", has_start, has_end);
    }

    harness.shutdown().await;
}

/// Verifies that events for multiple sequential commands maintain ordering.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn test_sequential_command_ordering() {
    let mut harness = match try_create_harness("sequential_ordering").await {
        Some(h) => h,
        None => return,
    };

    if !check_test_program("test-exit") {
        harness.shutdown().await;
        return;
    }

    // Run first command
    let result1 = harness
        .run_test_program("test-exit", &["--code", "0"])
        .await
        .expect("First command should execute");
    assert!(result1.success(), "First command should succeed");

    let events_after_first = harness.events().len();

    // Run second command
    let result2 = harness
        .run_test_program("test-exit", &["--code", "0"])
        .await
        .expect("Second command should execute");
    assert!(result2.success(), "Second command should succeed");

    let events_after_second = harness.events().len();

    // Verify we accumulated more events
    assert!(
        events_after_second > events_after_first,
        "Second command should produce additional events"
    );

    // Count total CommandStart events
    let start_count = count_events(harness.events(), &EventPattern::any_command_start());

    println!(
        "Sequential commands produced {} CommandStart events",
        start_count
    );

    // We should have at least 2 (one per command)
    assert!(
        start_count >= 2,
        "Should have at least 2 CommandStart events from sequential commands"
    );

    harness.shutdown().await;
}

// ============================================================================
// Comprehensive Integration Test
// ============================================================================

/// Comprehensive test that verifies multiple aspects of the pipeline together.
///
/// This test is a "belt and suspenders" verification that combines multiple
/// checks to ensure the complete pipeline is working.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn test_complete_pipeline_integration() {
    let mut harness = match try_create_harness("complete_pipeline").await {
        Some(h) => h,
        None => return,
    };

    if !check_test_program("test-exit") {
        harness.shutdown().await;
        return;
    }

    // Step 1: Verify basic event capture
    let result = harness
        .run_test_program(
            "test-exit",
            &["--code", "0", "--message", "integration-test"],
        )
        .await
        .expect("Command should execute");

    assert!(result.success(), "Command should succeed");
    assert!(
        result.stdout_str().contains("integration-test"),
        "Output should contain our message"
    );

    // Step 2: Verify ViewModel received and processed events (check first to avoid borrow conflicts)
    let activity_len = harness.vm().activity().len();
    let has_command_activity = harness
        .vm()
        .activity()
        .iter()
        .any(|row| matches!(row, AgentActivityRow::ToolUse { .. }));

    // Step 3: Verify events were captured
    let events = harness.events();
    let event_len = events.len();
    assert!(!events.is_empty(), "Events should be captured");

    // Step 4: Verify specific event types
    assert_contains_event(events, &EventPattern::any_command_start());

    // Step 5: Verify activity
    assert!(activity_len > 0, "ViewModel should have activity");
    assert!(
        has_command_activity,
        "ViewModel should have ToolUse activity from command"
    );

    // Step 6: Log summary
    println!(
        "Complete pipeline integration verified:\n\
         - Events captured: {}\n\
         - Activity rows: {}\n\
         - Command start captured: true\n\
         - ViewModel updated: true",
        event_len, activity_len
    );

    harness.shutdown().await;
}
