// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Command execution scenario tests.
//!
//! These tests exercise the CommandStart -> CommandChunk -> CommandEnd flow,
//! verifying that the TUI correctly renders command execution cards with
//! elapsed time indicators, output lines, and completion states.

use crate::scenario_runner::{
    ScenarioRunner, command_chunk_event, command_end_event, command_start_event, thought_event,
    user_input_event,
};
use ah_test_scenarios::{ScenarioBuilder, VmAssertion};

/// Test basic command execution flow: start -> chunks -> end.
///
/// This scenario verifies:
/// 1. CommandStart creates a ToolUse activity row
/// 2. CommandChunk updates the last_line of the tool row
/// 3. CommandEnd marks the tool as completed
#[tokio::test(start_paused = true)]
async fn test_command_start_chunk_end_flow() {
    let scenario = ScenarioBuilder::new("command_start_chunk_end")
        .description("Verifies CommandStart -> CommandChunk -> CommandEnd flow")
        .terminal(100, 30)
        .comment("User asks agent to run tests")
        .advance_ms(50)
        .comment("Agent starts command execution")
        .advance_ms(100)
        .comment("Command produces output")
        .advance_ms(500)
        .comment("Command completes successfully")
        .assert(vec![
            VmAssertion::ActivityRowCount(2),
            VmAssertion::ActivityRow {
                index: 1,
                row_type: Some("tool_use".to_string()),
                // The ToolUse row shows the execution_id and last output line
                contains_text: Some("test result".to_string()),
                status: Some("completed".to_string()),
            },
        ])
        .snapshot("command_completed")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);

    // Inject events before running
    runner.inject_event(user_input_event("you", "Run the test suite"));
    runner.inject_event(command_start_event(
        "cmd-001",
        "cargo",
        &["test", "--workspace"],
        1234,
    ));
    runner.inject_event(command_chunk_event(
        "cmd-001",
        b"running 42 tests...\n",
        false,
    ));
    runner.inject_event(command_chunk_event(
        "cmd-001",
        b"test result: ok. 42 passed; 0 failed\n",
        false,
    ));
    runner.inject_event(command_end_event("cmd-001", Some(0), None));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test command failure handling.
///
/// Verifies that failed commands (non-zero exit code) are rendered
/// with the appropriate failure status.
#[tokio::test(start_paused = true)]
async fn test_command_failure() {
    let scenario = ScenarioBuilder::new("command_failure")
        .description("Verifies command failure rendering")
        .terminal(100, 30)
        .advance_ms(100)
        .assert(vec![VmAssertion::ActivityRow {
            index: 0,
            row_type: Some("tool_use".to_string()),
            contains_text: None,
            status: Some("failed".to_string()),
        }])
        .snapshot("command_failed")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);

    runner.inject_event(command_start_event("cmd-fail", "cargo", &["build"], 5678));
    runner.inject_event(command_chunk_event(
        "cmd-fail",
        b"error[E0433]: failed to resolve\n",
        true,
    ));
    runner.inject_event(command_end_event("cmd-fail", Some(1), None));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test command killed by signal.
///
/// Verifies that commands killed by signals (e.g., SIGTERM) are
/// properly rendered with the signal information.
#[tokio::test(start_paused = true)]
async fn test_command_killed_by_signal() {
    let scenario = ScenarioBuilder::new("command_killed")
        .description("Verifies command killed by signal rendering")
        .terminal(100, 30)
        .advance_ms(1000)
        .assert(vec![VmAssertion::ActivityRow {
            index: 0,
            row_type: Some("tool_use".to_string()),
            // The tool name is shown - signal info is in the status/metadata
            contains_text: Some("long_running_process".to_string()),
            status: Some("failed".to_string()),
        }])
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);

    runner.inject_event(command_start_event(
        "cmd-kill",
        "long_running_process",
        &[],
        9999,
    ));
    // Process gets killed by SIGTERM (15)
    runner.inject_event(command_end_event("cmd-kill", None, Some(15)));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test multiple concurrent commands.
///
/// Verifies that multiple commands can be tracked independently
/// with their own execution IDs.
#[tokio::test(start_paused = true)]
async fn test_multiple_commands() {
    let scenario = ScenarioBuilder::new("multiple_commands")
        .description("Verifies multiple concurrent command tracking")
        .terminal(100, 30)
        .advance_ms(200)
        .assert(vec![
            VmAssertion::ActivityRowCount(2),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("tool_use".to_string()),
                contains_text: None,
                status: Some("completed".to_string()),
            },
            VmAssertion::ActivityRow {
                index: 1,
                row_type: Some("tool_use".to_string()),
                contains_text: None,
                status: Some("completed".to_string()),
            },
        ])
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);

    // First command starts
    runner.inject_event(command_start_event("cmd-a", "cargo", &["test"], 1001));
    // Second command starts
    runner.inject_event(command_start_event("cmd-b", "cargo", &["build"], 1002));
    // First command outputs
    runner.inject_event(command_chunk_event("cmd-a", b"running tests...\n", false));
    // Second command completes
    runner.inject_event(command_end_event("cmd-b", Some(0), None));
    // First command completes
    runner.inject_event(command_end_event("cmd-a", Some(0), None));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test command with interleaved thoughts.
///
/// Verifies that thoughts before and after commands render correctly.
#[tokio::test(start_paused = true)]
async fn test_command_with_thoughts() {
    let scenario = ScenarioBuilder::new("command_with_thoughts")
        .description("Verifies command with surrounding thoughts")
        .terminal(100, 30)
        .advance_ms(100)
        .assert(vec![
            VmAssertion::ActivityRowCount(3),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("thought".to_string()),
                contains_text: Some("run the tests".to_string()),
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 1,
                row_type: Some("tool_use".to_string()),
                contains_text: None,
                status: Some("completed".to_string()),
            },
            VmAssertion::ActivityRow {
                index: 2,
                row_type: Some("thought".to_string()),
                contains_text: Some("passed".to_string()),
                status: None,
            },
        ])
        .snapshot("command_with_thoughts")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);

    runner.inject_event(thought_event("I'll run the tests to verify the fix"));
    runner.inject_event(command_start_event("cmd-t", "cargo", &["test"], 2001));
    runner.inject_event(command_end_event("cmd-t", Some(0), None));
    runner.inject_event(thought_event("All tests passed successfully"));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}
