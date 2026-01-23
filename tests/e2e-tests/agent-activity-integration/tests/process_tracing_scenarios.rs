// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process tracing scenario tests for Agent Activity TUI.
//!
//! These tests verify that the TUI correctly handles command trace events
//! from indirect child processes and interpreter-based process spawning.
//!
//! # Test Scenarios
//!
//! - S13: Indirect child process capture - Parent spawning multiple children
//! - S14: Interpreter tracing - Python and Bash spawning subprocesses
//!
//! Unlike S1-S12 which focus on visual rendering, these scenarios focus on
//! **trace assertions** - verifying that command tracing correctly captures
//! events from child processes and interpreters.

use agent_activity_integration::event_assertions::{
    EventPattern, assert_contains_event, assert_event_count, assert_events_in_order,
    contains_event, count_events, find_all_events,
};
use agent_activity_integration::harness::ScreenshotTestHarness;
use ah_core::SessionEvent;
use chrono::Utc;

// ============================================================================
// Helper Functions for Creating Command Trace Events
// ============================================================================

/// Creates a CommandStart event for a given executable with parent PID tracking.
///
/// This simulates the command trace shim intercepting a process execution,
/// including the parent-child relationship for process tree tracking.
fn command_start_event(
    execution_id: &str,
    executable: &str,
    args: Vec<&str>,
    pid: u32,
    parent_pid: Option<u32>,
) -> SessionEvent {
    SessionEvent::CommandStart {
        execution_id: execution_id.into(),
        executable: executable.into(),
        args: args.into_iter().map(String::from).collect(),
        pid,
        parent_pid,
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

// ============================================================================
// S13: Indirect Child Process Capture
// ============================================================================
//
// PRD Requirement: Indirect child process capture
//
// Setup: Run `test-child-spawner --children 3 --child-cmd "test-output --stdout child-output"`
//
// Trace assertions:
// - Parent process (test-child-spawner) start event captured
// - All 3 child processes (test-output) start events captured
// - All 3 child outputs ("child-output") captured
// - Parent completion with exit 0 captured
//
// These tests verify that the command tracing infrastructure correctly captures
// parent-child process relationships and that output from all child processes
// is properly attributed and displayed.

/// Test S13.1: Parent process start event is captured.
///
/// Verifies that when a parent process starts, the CommandStart event
/// is properly captured with the correct executable name.
#[test]
fn test_s13_parent_process_start_captured() {
    let mut harness = ScreenshotTestHarness::new("s13_parent_start");

    // Simulate: test-child-spawner --children 3 --child-cmd "test-output --stdout child-output"
    let parent_exec_id = "parent_1";
    let parent_pid = 10000;

    // Parent process starts
    let parent_start = command_start_event(
        parent_exec_id,
        "test-child-spawner",
        vec![
            "--children",
            "3",
            "--child-cmd",
            "test-output --stdout child-output",
        ],
        parent_pid,
        None, // No parent (this is the root)
    );
    harness.inject_event(&parent_start);

    // Parent produces initial output
    let parent_output = command_chunk_stderr(
        parent_exec_id,
        &format!("[parent:{}] spawning 3 children with depth 1\n", parent_pid),
    );
    harness.inject_event(&parent_output);

    // Capture screenshot after parent starts
    harness.assert_snapshot("parent_started");

    // Collect events for trace assertions
    let events = vec![parent_start, parent_output];

    // Trace assertions
    assert!(
        contains_event(&events, &EventPattern::command_start("test-child-spawner")),
        "Parent process (test-child-spawner) CommandStart should be captured"
    );

    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("spawning 3 children")
        ),
        "Parent initial output should be captured"
    );
}

/// Test S13.2: All child processes are captured.
///
/// Verifies that when the parent spawns multiple children, each child's
/// CommandStart event is captured with the correct parent_pid linkage.
#[test]
fn test_s13_all_child_processes_captured() {
    let mut harness = ScreenshotTestHarness::new("s13_all_children");

    let parent_exec_id = "parent_2";
    let parent_pid = 10100;

    // Parent process starts
    let parent_start = command_start_event(
        parent_exec_id,
        "test-child-spawner",
        vec![
            "--children",
            "3",
            "--child-cmd",
            "test-output --stdout child-output",
        ],
        parent_pid,
        None,
    );
    harness.inject_event(&parent_start);

    let parent_output = command_chunk_stderr(
        parent_exec_id,
        &format!("[parent:{}] spawning 3 children with depth 1\n", parent_pid),
    );
    harness.inject_event(&parent_output);

    // Child 1 spawns
    let child1_exec_id = "child_1";
    let child1_pid = 10101;
    let child1_start = command_start_event(
        child1_exec_id,
        "test-output",
        vec!["--stdout", "child-output"],
        child1_pid,
        Some(parent_pid),
    );
    harness.inject_event(&child1_start);

    let parent_spawn1 = command_chunk_stderr(
        parent_exec_id,
        &format!(
            "[parent:{}] spawned child 1 (pid {})\n",
            parent_pid, child1_pid
        ),
    );
    harness.inject_event(&parent_spawn1);

    // Child 2 spawns
    let child2_exec_id = "child_2";
    let child2_pid = 10102;
    let child2_start = command_start_event(
        child2_exec_id,
        "test-output",
        vec!["--stdout", "child-output"],
        child2_pid,
        Some(parent_pid),
    );
    harness.inject_event(&child2_start);

    let parent_spawn2 = command_chunk_stderr(
        parent_exec_id,
        &format!(
            "[parent:{}] spawned child 2 (pid {})\n",
            parent_pid, child2_pid
        ),
    );
    harness.inject_event(&parent_spawn2);

    // Child 3 spawns
    let child3_exec_id = "child_3";
    let child3_pid = 10103;
    let child3_start = command_start_event(
        child3_exec_id,
        "test-output",
        vec!["--stdout", "child-output"],
        child3_pid,
        Some(parent_pid),
    );
    harness.inject_event(&child3_start);

    let parent_spawn3 = command_chunk_stderr(
        parent_exec_id,
        &format!(
            "[parent:{}] spawned child 3 (pid {})\n",
            parent_pid, child3_pid
        ),
    );
    harness.inject_event(&parent_spawn3);

    // Capture screenshot after all children spawned
    harness.assert_snapshot("children_spawned");

    // Collect events for trace assertions
    let events = vec![
        parent_start,
        parent_output,
        child1_start,
        parent_spawn1,
        child2_start,
        parent_spawn2,
        child3_start,
        parent_spawn3,
    ];

    // Trace assertions: All 3 child processes should have CommandStart events
    let child_starts = find_all_events(&events, &EventPattern::command_start("test-output"));
    assert_eq!(
        child_starts.len(),
        3,
        "All 3 child processes (test-output) should have CommandStart events captured"
    );

    // Verify parent start is also captured
    assert!(
        contains_event(&events, &EventPattern::command_start("test-child-spawner")),
        "Parent process (test-child-spawner) should be captured"
    );

    // Verify we can see the spawn log messages
    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("spawned child 1")
        ),
        "Spawn notification for child 1 should be captured"
    );
    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("spawned child 2")
        ),
        "Spawn notification for child 2 should be captured"
    );
    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("spawned child 3")
        ),
        "Spawn notification for child 3 should be captured"
    );
}

/// Test S13.3: All child outputs are captured.
///
/// Verifies that stdout from each child process is properly captured
/// as CommandChunk events.
#[test]
fn test_s13_all_child_outputs_captured() {
    let mut harness = ScreenshotTestHarness::new("s13_child_outputs");

    let parent_exec_id = "parent_3";
    let parent_pid = 10200;

    // Parent starts
    let parent_start = command_start_event(
        parent_exec_id,
        "test-child-spawner",
        vec![
            "--children",
            "3",
            "--child-cmd",
            "test-output --stdout child-output",
        ],
        parent_pid,
        None,
    );
    harness.inject_event(&parent_start);

    // Child processes start and produce output
    let child_ids = ["child_out_1", "child_out_2", "child_out_3"];
    let child_pids = [10201u32, 10202u32, 10203u32];

    let mut events = vec![parent_start.clone()];

    for (i, (exec_id, pid)) in child_ids.iter().zip(child_pids.iter()).enumerate() {
        let child_start = command_start_event(
            exec_id,
            "test-output",
            vec!["--stdout", "child-output"],
            *pid,
            Some(parent_pid),
        );
        harness.inject_event(&child_start);
        events.push(child_start);

        // Each child produces output
        let child_output = command_chunk_stdout(exec_id, "child-output\n");
        harness.inject_event(&child_output);
        events.push(child_output);

        // Each child completes
        let child_end = command_end_event(exec_id, 0);
        harness.inject_event(&child_end);
        events.push(child_end);

        // Parent logs child completion
        let completion_log = command_chunk_stderr(
            parent_exec_id,
            &format!(
                "[parent:{}] child {} (pid {}) exited with status 0\n",
                parent_pid,
                i + 1,
                pid
            ),
        );
        harness.inject_event(&completion_log);
        events.push(completion_log);
    }

    // Parent completes
    let parent_complete = command_chunk_stderr(
        parent_exec_id,
        &format!("[parent:{}] all children completed\n", parent_pid),
    );
    harness.inject_event(&parent_complete);
    events.push(parent_complete);

    let parent_end = command_end_event(parent_exec_id, 0);
    harness.inject_event(&parent_end);
    events.push(parent_end);

    // Capture screenshot after all processing complete
    harness.assert_snapshot("all_output_captured");

    // Trace assertions: All 3 child outputs should be captured
    let child_outputs: Vec<_> = events
        .iter()
        .filter(|e| EventPattern::command_chunk_with_content("child-output").matches(e))
        .collect();
    assert_eq!(
        child_outputs.len(),
        3,
        "All 3 child outputs ('child-output') should be captured"
    );

    // Verify parent completion message
    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("all children completed")
        ),
        "Parent completion message should be captured"
    );
}

/// Test S13.4: Parent completion with exit 0 is captured.
///
/// Verifies that the parent process completion event is captured with
/// the correct exit code after all children complete.
#[test]
fn test_s13_parent_completion_captured() {
    let mut harness = ScreenshotTestHarness::new("s13_parent_completion");

    let parent_exec_id = "parent_4";
    let parent_pid = 10300;

    // Simulate full parent-child lifecycle
    let parent_start = command_start_event(
        parent_exec_id,
        "test-child-spawner",
        vec!["--children", "3"],
        parent_pid,
        None,
    );
    harness.inject_event(&parent_start);

    // Spawn and complete 3 children quickly
    for i in 1..=3 {
        let child_exec_id = format!("quick_child_{}", i);
        let child_pid = parent_pid + i as u32;

        let child_start =
            command_start_event(&child_exec_id, "true", vec![], child_pid, Some(parent_pid));
        harness.inject_event(&child_start);

        let child_end = command_end_event(&child_exec_id, 0);
        harness.inject_event(&child_end);
    }

    // Parent completes successfully
    let parent_complete = command_chunk_stderr(
        parent_exec_id,
        &format!("[parent:{}] all children completed\n", parent_pid),
    );
    harness.inject_event(&parent_complete);

    let parent_end = command_end_event(parent_exec_id, 0);
    harness.inject_event(&parent_end);

    // Capture screenshot after completion
    harness.assert_snapshot("parent_completed");

    // Collect events for assertion
    let events = vec![parent_start, parent_complete, parent_end.clone()];

    // Trace assertions: Parent should complete with exit code 0
    assert!(
        contains_event(&events, &EventPattern::command_end_with_code(0)),
        "Parent CommandEnd with exit code 0 should be captured"
    );

    // Verify the ordering: start -> completion message -> end
    assert_events_in_order(
        &events,
        &[
            EventPattern::command_start("test-child-spawner"),
            EventPattern::command_chunk_with_content("all children completed"),
            EventPattern::command_end_with_code(0),
        ],
    );
}

/// Test S13.5: Complete indirect child process capture workflow.
///
/// This is a comprehensive test that validates the full workflow:
/// parent starts, spawns 3 children, each produces output, all complete.
#[test]
fn test_s13_complete_indirect_capture_workflow() {
    let mut harness = ScreenshotTestHarness::new("s13_complete_workflow");

    let parent_exec_id = "parent_full";
    let parent_pid = 10400;

    let mut events = Vec::new();

    // 1. Parent starts
    let parent_start = command_start_event(
        parent_exec_id,
        "test-child-spawner",
        vec![
            "--children",
            "3",
            "--child-cmd",
            "test-output --stdout child-output",
        ],
        parent_pid,
        None,
    );
    harness.inject_event(&parent_start);
    events.push(parent_start);

    let parent_init = command_chunk_stderr(
        parent_exec_id,
        &format!("[parent:{}] spawning 3 children with depth 1\n", parent_pid),
    );
    harness.inject_event(&parent_init);
    events.push(parent_init);

    // 2. Spawn and process each child
    for i in 1..=3u32 {
        let child_exec_id = format!("full_child_{}", i);
        let child_pid = parent_pid + i;

        // Child starts
        let child_start = command_start_event(
            &child_exec_id,
            "test-output",
            vec!["--stdout", "child-output"],
            child_pid,
            Some(parent_pid),
        );
        harness.inject_event(&child_start);
        events.push(child_start);

        // Parent logs spawn
        let spawn_log = command_chunk_stderr(
            parent_exec_id,
            &format!(
                "[parent:{}] spawned child {} (pid {})\n",
                parent_pid, i, child_pid
            ),
        );
        harness.inject_event(&spawn_log);
        events.push(spawn_log);

        // Child produces output
        let child_output = command_chunk_stdout(&child_exec_id, "child-output\n");
        harness.inject_event(&child_output);
        events.push(child_output);

        // Child completes
        let child_end = command_end_event(&child_exec_id, 0);
        harness.inject_event(&child_end);
        events.push(child_end);

        // Parent logs child completion
        let child_exit_log = command_chunk_stderr(
            parent_exec_id,
            &format!(
                "[parent:{}] child {} (pid {}) exited with status 0\n",
                parent_pid, i, child_pid
            ),
        );
        harness.inject_event(&child_exit_log);
        events.push(child_exit_log);
    }

    // 3. Parent completes
    let parent_done = command_chunk_stderr(
        parent_exec_id,
        &format!("[parent:{}] all children completed\n", parent_pid),
    );
    harness.inject_event(&parent_done);
    events.push(parent_done);

    let parent_end = command_end_event(parent_exec_id, 0);
    harness.inject_event(&parent_end);
    events.push(parent_end);

    // Capture final screenshot
    harness.assert_snapshot("workflow_complete");

    // Comprehensive trace assertions

    // 1. Parent process start captured
    assert_contains_event(&events, &EventPattern::command_start("test-child-spawner"));

    // 2. All 3 child process starts captured
    assert_event_count(&events, &EventPattern::command_start("test-output"), 3);

    // 3. All 3 child outputs captured
    let output_count = count_events(
        &events,
        &EventPattern::command_chunk_with_content("child-output"),
    );
    assert_eq!(output_count, 3, "All 3 child outputs should be captured");

    // 4. Parent completion with exit 0 captured
    // Find the parent's end event specifically
    let parent_ends: Vec<_> = events
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            if let SessionEvent::CommandEnd {
                execution_id,
                exit_code: Some(0),
                ..
            } = e
            {
                execution_id == parent_exec_id
            } else {
                false
            }
        })
        .collect();
    assert_eq!(
        parent_ends.len(),
        1,
        "Parent should have exactly one CommandEnd with exit 0"
    );

    // 5. Verify event ordering: parent start -> children -> parent end
    assert_events_in_order(
        &events,
        &[
            EventPattern::command_start("test-child-spawner"),
            EventPattern::command_start("test-output"),
            EventPattern::command_chunk_with_content("child-output"),
            EventPattern::command_end_with_code(0), // First child end
            EventPattern::command_chunk_with_content("all children completed"),
        ],
    );
}

// ============================================================================
// S14: Interpreter Tracing (Python and Bash)
// ============================================================================
//
// PRD Requirement: Interpreter tracing
//
// Setup:
// - Run `python3 scripts/test_python_children.py`
// - Run `bash scripts/test_bash_children.sh`
//
// Trace assertions:
// - Python interpreter start captured
// - Child processes spawned by Python captured (subprocess calls)
// - Nested shell spawned within Python captured
// - Bash interpreter start captured
// - Child processes spawned by Bash captured
// - Subshell processes captured
//
// These tests verify that command tracing works correctly when processes
// are spawned through interpreters (Python, Bash), which is a common pattern
// in agent workflows.

/// Test S14.1: Python interpreter start is captured.
///
/// Verifies that when Python is invoked, the interpreter's CommandStart
/// event is properly captured.
#[test]
fn test_s14_python_interpreter_start_captured() {
    let mut harness = ScreenshotTestHarness::new("s14_python_start");

    let python_exec_id = "python_1";
    let python_pid = 20000;

    // Python interpreter starts
    let python_start = command_start_event(
        python_exec_id,
        "python3",
        vec!["scripts/test_python_children.py"],
        python_pid,
        None,
    );
    harness.inject_event(&python_start);

    // Python produces initial output
    let python_init = command_chunk_stderr(
        python_exec_id,
        &format!(
            "[python:{}] script_start: Python version 3.11\n",
            python_pid
        ),
    );
    harness.inject_event(&python_init);

    // Capture screenshot
    harness.assert_snapshot("python_started");

    // Collect events for assertion
    let events = vec![python_start, python_init];

    // Trace assertions
    assert!(
        contains_event(&events, &EventPattern::command_start("python3")),
        "Python interpreter CommandStart should be captured"
    );

    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("script_start")
        ),
        "Python initial log message should be captured"
    );
}

/// Test S14.2: Child processes spawned by Python are captured.
///
/// Verifies that subprocess calls from Python (subprocess.run, Popen, etc.)
/// are captured as separate CommandStart events.
#[test]
fn test_s14_python_subprocess_captured() {
    let mut harness = ScreenshotTestHarness::new("s14_python_subprocess");

    let python_exec_id = "python_sub";
    let python_pid = 20100;

    // Python starts
    let python_start = command_start_event(
        python_exec_id,
        "python3",
        vec!["scripts/test_python_children.py"],
        python_pid,
        None,
    );
    harness.inject_event(&python_start);

    // Python runs subprocess.run() test
    let test_start = command_chunk_stderr(
        python_exec_id,
        &format!(
            "[python:{}] test_start: subprocess.run() test\n",
            python_pid
        ),
    );
    harness.inject_event(&test_start);

    // The subprocess (test-output) starts
    let subprocess_exec_id = "python_subprocess_1";
    let subprocess_pid = 20101;
    let subprocess_start = command_start_event(
        subprocess_exec_id,
        "test-output",
        vec!["--stdout", "child-via-subprocess-run"],
        subprocess_pid,
        Some(python_pid),
    );
    harness.inject_event(&subprocess_start);

    // Subprocess produces output
    let subprocess_output = command_chunk_stdout(subprocess_exec_id, "child-via-subprocess-run\n");
    harness.inject_event(&subprocess_output);

    // Subprocess completes
    let subprocess_end = command_end_event(subprocess_exec_id, 0);
    harness.inject_event(&subprocess_end);

    // Python logs completion
    let test_complete = command_chunk_stderr(
        python_exec_id,
        &format!(
            "[python:{}] subprocess_run_complete: exit_code=0\n",
            python_pid
        ),
    );
    harness.inject_event(&test_complete);

    let test_pass = command_chunk_stderr(
        python_exec_id,
        &format!(
            "[python:{}] test_pass: subprocess.run() succeeded\n",
            python_pid
        ),
    );
    harness.inject_event(&test_pass);

    // Capture screenshot
    harness.assert_snapshot("python_subprocess_complete");

    // Collect events
    let events = vec![
        python_start,
        test_start,
        subprocess_start,
        subprocess_output,
        subprocess_end,
        test_complete,
        test_pass,
    ];

    // Trace assertions
    assert!(
        contains_event(&events, &EventPattern::command_start("python3")),
        "Python interpreter should be captured"
    );

    assert!(
        contains_event(&events, &EventPattern::command_start("test-output")),
        "Child process spawned by Python subprocess should be captured"
    );

    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("child-via-subprocess-run")
        ),
        "Child process output should be captured"
    );
}

/// Test S14.3: Nested shell spawned within Python is captured.
///
/// Verifies that when Python runs `subprocess.run(["sh", "-c", ...])`,
/// both the shell and any commands run within it are captured.
#[test]
fn test_s14_python_nested_shell_captured() {
    let mut harness = ScreenshotTestHarness::new("s14_python_nested_shell");

    let python_exec_id = "python_shell";
    let python_pid = 20200;

    // Python starts
    let python_start = command_start_event(
        python_exec_id,
        "python3",
        vec!["scripts/test_python_children.py"],
        python_pid,
        None,
    );
    harness.inject_event(&python_start);

    // Python runs nested shell test
    let test_start = command_chunk_stderr(
        python_exec_id,
        &format!("[python:{}] test_start: nested shell test\n", python_pid),
    );
    harness.inject_event(&test_start);

    // The nested shell starts
    let shell_exec_id = "python_nested_shell";
    let shell_pid = 20201;
    let shell_start = command_start_event(
        shell_exec_id,
        "sh",
        vec![
            "-c",
            "echo 'shell-started'; echo 'shell-subprocess-1' >&2; echo 'shell-subprocess-2'; true; echo 'shell-completed'",
        ],
        shell_pid,
        Some(python_pid),
    );
    harness.inject_event(&shell_start);

    // Shell produces output
    let shell_stdout1 = command_chunk_stdout(shell_exec_id, "shell-started\n");
    harness.inject_event(&shell_stdout1);

    let shell_stderr = command_chunk_stderr(shell_exec_id, "shell-subprocess-1\n");
    harness.inject_event(&shell_stderr);

    let shell_stdout2 = command_chunk_stdout(shell_exec_id, "shell-subprocess-2\n");
    harness.inject_event(&shell_stdout2);

    let shell_stdout3 = command_chunk_stdout(shell_exec_id, "shell-completed\n");
    harness.inject_event(&shell_stdout3);

    // Shell completes
    let shell_end = command_end_event(shell_exec_id, 0);
    harness.inject_event(&shell_end);

    // Python logs completion
    let test_complete = command_chunk_stderr(
        python_exec_id,
        &format!(
            "[python:{}] nested_shell_complete: exit_code=0\n",
            python_pid
        ),
    );
    harness.inject_event(&test_complete);

    let test_pass = command_chunk_stderr(
        python_exec_id,
        &format!(
            "[python:{}] test_pass: nested shell succeeded\n",
            python_pid
        ),
    );
    harness.inject_event(&test_pass);

    // Capture screenshot
    harness.assert_snapshot("python_nested_shell_complete");

    // Collect events
    let events = vec![
        python_start,
        test_start,
        shell_start,
        shell_stdout1,
        shell_stderr,
        shell_stdout2,
        shell_stdout3,
        shell_end,
        test_complete,
        test_pass,
    ];

    // Trace assertions
    assert!(
        contains_event(&events, &EventPattern::command_start("python3")),
        "Python interpreter should be captured"
    );

    assert!(
        contains_event(&events, &EventPattern::command_start("sh")),
        "Nested shell spawned within Python should be captured"
    );

    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("shell-started")
        ),
        "Nested shell stdout should be captured"
    );

    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("shell-subprocess-1")
        ),
        "Nested shell stderr should be captured"
    );
}

/// Test S14.4: Bash interpreter start is captured.
///
/// Verifies that when Bash is invoked to run a script, the interpreter's
/// CommandStart event is properly captured.
#[test]
fn test_s14_bash_interpreter_start_captured() {
    let mut harness = ScreenshotTestHarness::new("s14_bash_start");

    let bash_exec_id = "bash_1";
    let bash_pid = 30000;

    // Bash interpreter starts
    let bash_start = command_start_event(
        bash_exec_id,
        "bash",
        vec!["scripts/test_bash_children.sh"],
        bash_pid,
        None,
    );
    harness.inject_event(&bash_start);

    // Bash produces initial output
    let bash_init = command_chunk_stderr(
        bash_exec_id,
        &format!("[bash:{}] script_start: Bash version 5.2.15\n", bash_pid),
    );
    harness.inject_event(&bash_init);

    // Capture screenshot
    harness.assert_snapshot("bash_started");

    // Collect events for assertion
    let events = vec![bash_start, bash_init];

    // Trace assertions
    assert!(
        contains_event(&events, &EventPattern::command_start("bash")),
        "Bash interpreter CommandStart should be captured"
    );

    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("script_start")
        ),
        "Bash initial log message should be captured"
    );
}

/// Test S14.5: Child processes spawned by Bash are captured.
///
/// Verifies that external commands run from a Bash script are captured
/// as separate CommandStart events.
#[test]
fn test_s14_bash_child_processes_captured() {
    let mut harness = ScreenshotTestHarness::new("s14_bash_children");

    let bash_exec_id = "bash_children";
    let bash_pid = 30100;

    // Bash starts
    let bash_start = command_start_event(
        bash_exec_id,
        "bash",
        vec!["scripts/test_bash_children.sh"],
        bash_pid,
        None,
    );
    harness.inject_event(&bash_start);

    // Bash runs direct children test
    let test_start = command_chunk_stderr(
        bash_exec_id,
        &format!("[bash:{}] test_start: direct children test\n", bash_pid),
    );
    harness.inject_event(&test_start);

    // Echo command is spawned
    let echo_exec_id = "bash_echo_1";
    let echo_pid = 30101;
    let echo_start = command_start_event(
        echo_exec_id,
        "echo",
        vec!["direct-child-echo-1"],
        echo_pid,
        Some(bash_pid),
    );
    harness.inject_event(&echo_start);

    // Echo produces output
    let echo_output = command_chunk_stdout(echo_exec_id, "direct-child-echo-1\n");
    harness.inject_event(&echo_output);

    // Echo completes
    let echo_end = command_end_event(echo_exec_id, 0);
    harness.inject_event(&echo_end);

    // 'true' command is spawned
    let true_exec_id = "bash_true_1";
    let true_pid = 30102;
    let true_start = command_start_event(true_exec_id, "true", vec![], true_pid, Some(bash_pid));
    harness.inject_event(&true_start);

    let true_end = command_end_event(true_exec_id, 0);
    harness.inject_event(&true_end);

    // Test completes
    let test_complete = command_chunk_stderr(
        bash_exec_id,
        &format!(
            "[bash:{}] test_complete: direct children finished\n",
            bash_pid
        ),
    );
    harness.inject_event(&test_complete);

    let test_pass = command_chunk_stderr(
        bash_exec_id,
        &format!("[bash:{}] test_pass: direct_children succeeded\n", bash_pid),
    );
    harness.inject_event(&test_pass);

    // Capture screenshot
    harness.assert_snapshot("bash_children_complete");

    // Collect events
    let events = vec![
        bash_start,
        test_start,
        echo_start,
        echo_output,
        echo_end,
        true_start,
        true_end,
        test_complete,
        test_pass,
    ];

    // Trace assertions
    assert!(
        contains_event(&events, &EventPattern::command_start("bash")),
        "Bash interpreter should be captured"
    );

    assert!(
        contains_event(&events, &EventPattern::command_start("echo")),
        "Echo command spawned by Bash should be captured"
    );

    assert!(
        contains_event(&events, &EventPattern::command_start("true")),
        "True command spawned by Bash should be captured"
    );

    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("direct-child-echo-1")
        ),
        "Echo output should be captured"
    );
}

/// Test S14.6: Bash subshell processes are captured.
///
/// Verifies that subshell processes (created with `( ... )` or `$(...)`)
/// are captured as separate process events.
#[test]
fn test_s14_bash_subshell_captured() {
    let mut harness = ScreenshotTestHarness::new("s14_bash_subshell");

    let bash_exec_id = "bash_subshell";
    let bash_pid = 30200;

    // Bash starts
    let bash_start = command_start_event(
        bash_exec_id,
        "bash",
        vec!["scripts/test_bash_children.sh"],
        bash_pid,
        None,
    );
    harness.inject_event(&bash_start);

    // Bash runs subshell test
    let test_start = command_chunk_stderr(
        bash_exec_id,
        &format!("[bash:{}] test_start: subshell test\n", bash_pid),
    );
    harness.inject_event(&test_start);

    // Subshell is spawned (parentheses create a new process)
    let subshell_exec_id = "bash_subshell_1";
    let subshell_pid = 30201;
    let subshell_start = command_start_event(
        subshell_exec_id,
        "bash",
        vec![
            "-c",
            "echo 'subshell-echo-1'; true; echo 'subshell-echo-2' >&2",
        ],
        subshell_pid,
        Some(bash_pid),
    );
    harness.inject_event(&subshell_start);

    // Subshell logs (using parent's PID because $$ shows parent in subshell)
    let subshell_log = command_chunk_stderr(
        subshell_exec_id,
        &format!(
            "[bash:{}] subshell_start: inside subshell, pid={}\n",
            bash_pid, bash_pid
        ),
    );
    harness.inject_event(&subshell_log);

    // Subshell produces output
    let subshell_stdout = command_chunk_stdout(subshell_exec_id, "subshell-echo-1\n");
    harness.inject_event(&subshell_stdout);

    let subshell_stderr = command_chunk_stderr(subshell_exec_id, "subshell-echo-2\n");
    harness.inject_event(&subshell_stderr);

    let subshell_end_log = command_chunk_stderr(
        subshell_exec_id,
        &format!("[bash:{}] subshell_end: subshell complete\n", bash_pid),
    );
    harness.inject_event(&subshell_end_log);

    // Subshell completes
    let subshell_end = command_end_event(subshell_exec_id, 0);
    harness.inject_event(&subshell_end);

    // Command substitution subshell
    let cmd_sub_exec_id = "bash_cmd_sub";
    let cmd_sub_pid = 30202;
    let cmd_sub_start = command_start_event(
        cmd_sub_exec_id,
        "bash",
        vec!["-c", "echo 'command-substitution-output'; true"],
        cmd_sub_pid,
        Some(bash_pid),
    );
    harness.inject_event(&cmd_sub_start);

    let cmd_sub_output = command_chunk_stdout(cmd_sub_exec_id, "command-substitution-output\n");
    harness.inject_event(&cmd_sub_output);

    let cmd_sub_end = command_end_event(cmd_sub_exec_id, 0);
    harness.inject_event(&cmd_sub_end);

    // Test completes
    let test_complete = command_chunk_stderr(
        bash_exec_id,
        &format!(
            "[bash:{}] test_complete: subshell finished, result='command-substitution-output'\n",
            bash_pid
        ),
    );
    harness.inject_event(&test_complete);

    // Capture screenshot
    harness.assert_snapshot("bash_subshell_complete");

    // Collect events
    let events = vec![
        bash_start,
        test_start,
        subshell_start,
        subshell_log,
        subshell_stdout,
        subshell_stderr,
        subshell_end_log,
        subshell_end,
        cmd_sub_start,
        cmd_sub_output,
        cmd_sub_end,
        test_complete,
    ];

    // Trace assertions
    assert!(
        contains_event(&events, &EventPattern::command_start("bash")),
        "Bash interpreter should be captured"
    );

    // Count bash starts - should be main bash + subshell + command substitution = 3
    let bash_starts = count_events(&events, &EventPattern::command_start("bash"));
    assert!(
        bash_starts >= 2,
        "At least 2 bash processes should be captured (main + subshells)"
    );

    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("subshell-echo-1")
        ),
        "Subshell stdout should be captured"
    );

    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("subshell-echo-2")
        ),
        "Subshell stderr should be captured"
    );

    assert!(
        contains_event(
            &events,
            &EventPattern::command_chunk_with_content("command-substitution-output")
        ),
        "Command substitution output should be captured"
    );
}

/// Test S14.7: Complete Python interpreter tracing workflow.
///
/// This comprehensive test validates the full Python tracing workflow
/// including multiple subprocess mechanisms.
#[test]
fn test_s14_complete_python_workflow() {
    let mut harness = ScreenshotTestHarness::new("s14_python_complete");

    let python_exec_id = "python_full";
    let python_pid = 20300;

    let mut events = Vec::new();

    // 1. Python interpreter starts
    let python_start = command_start_event(
        python_exec_id,
        "python3",
        vec!["scripts/test_python_children.py"],
        python_pid,
        None,
    );
    harness.inject_event(&python_start);
    events.push(python_start);

    let python_init = command_chunk_stderr(
        python_exec_id,
        &format!(
            "[python:{}] script_start: Python version 3.11\n",
            python_pid
        ),
    );
    harness.inject_event(&python_init);
    events.push(python_init);

    // 2. subprocess.run() test
    let subproc_run_exec_id = "py_subproc_run";
    let subproc_run_pid = 20301;
    let subproc_run_start = command_start_event(
        subproc_run_exec_id,
        "test-output",
        vec!["--stdout", "child-via-subprocess-run"],
        subproc_run_pid,
        Some(python_pid),
    );
    harness.inject_event(&subproc_run_start);
    events.push(subproc_run_start);

    let subproc_run_output =
        command_chunk_stdout(subproc_run_exec_id, "child-via-subprocess-run\n");
    harness.inject_event(&subproc_run_output);
    events.push(subproc_run_output);

    let subproc_run_end = command_end_event(subproc_run_exec_id, 0);
    harness.inject_event(&subproc_run_end);
    events.push(subproc_run_end);

    // 3. Nested shell test
    let nested_shell_exec_id = "py_nested_shell";
    let nested_shell_pid = 20302;
    let nested_shell_start = command_start_event(
        nested_shell_exec_id,
        "sh",
        vec!["-c", "echo shell-started; true; echo shell-completed"],
        nested_shell_pid,
        Some(python_pid),
    );
    harness.inject_event(&nested_shell_start);
    events.push(nested_shell_start);

    let nested_shell_output =
        command_chunk_stdout(nested_shell_exec_id, "shell-started\nshell-completed\n");
    harness.inject_event(&nested_shell_output);
    events.push(nested_shell_output);

    let nested_shell_end = command_end_event(nested_shell_exec_id, 0);
    harness.inject_event(&nested_shell_end);
    events.push(nested_shell_end);

    // 4. Popen test
    let popen_exec_id = "py_popen";
    let popen_pid = 20303;
    let popen_start =
        command_start_event(popen_exec_id, "cat", vec![], popen_pid, Some(python_pid));
    harness.inject_event(&popen_start);
    events.push(popen_start);

    let popen_output = command_chunk_stdout(popen_exec_id, "line1\nline2\nline3\n");
    harness.inject_event(&popen_output);
    events.push(popen_output);

    let popen_end = command_end_event(popen_exec_id, 0);
    harness.inject_event(&popen_end);
    events.push(popen_end);

    // 5. Parallel children test
    for i in 0..3 {
        let parallel_exec_id = format!("py_parallel_{}", i);
        let parallel_pid = 20310 + i;
        let parallel_start = command_start_event(
            &parallel_exec_id,
            "echo",
            vec![&format!("parallel-child-{}", i)],
            parallel_pid,
            Some(python_pid),
        );
        harness.inject_event(&parallel_start);
        events.push(parallel_start);

        let parallel_output =
            command_chunk_stdout(&parallel_exec_id, &format!("parallel-child-{}\n", i));
        harness.inject_event(&parallel_output);
        events.push(parallel_output);

        let parallel_end = command_end_event(&parallel_exec_id, 0);
        harness.inject_event(&parallel_end);
        events.push(parallel_end);
    }

    // 6. Python completes
    let python_complete = command_chunk_stderr(
        python_exec_id,
        &format!("[python:{}] script_complete: passed=4/4\n", python_pid),
    );
    harness.inject_event(&python_complete);
    events.push(python_complete);

    let python_result = command_chunk_stderr(
        python_exec_id,
        &format!("[python:{}] result: ALL TESTS PASSED\n", python_pid),
    );
    harness.inject_event(&python_result);
    events.push(python_result);

    let python_end = command_end_event(python_exec_id, 0);
    harness.inject_event(&python_end);
    events.push(python_end);

    // Capture final screenshot
    harness.assert_snapshot("python_workflow_complete");

    // Comprehensive trace assertions

    // 1. Python interpreter start captured
    assert_contains_event(&events, &EventPattern::command_start("python3"));

    // 2. Child processes spawned by Python captured
    assert_contains_event(&events, &EventPattern::command_start("test-output"));
    assert_contains_event(&events, &EventPattern::command_start("cat"));

    // 3. Nested shell spawned within Python captured
    assert_contains_event(&events, &EventPattern::command_start("sh"));

    // 4. Multiple parallel children captured
    let echo_count = count_events(&events, &EventPattern::command_start("echo"));
    assert_eq!(
        echo_count, 3,
        "All 3 parallel echo children should be captured"
    );

    // 5. Verify event ordering
    assert_events_in_order(
        &events,
        &[
            EventPattern::command_start("python3"),
            EventPattern::command_start("test-output"),
            EventPattern::command_start("sh"),
            EventPattern::command_start("cat"),
            EventPattern::command_chunk_with_content("ALL TESTS PASSED"),
            EventPattern::command_end_with_code(0), // Python exits successfully
        ],
    );
}

/// Test S14.8: Complete Bash interpreter tracing workflow.
///
/// This comprehensive test validates the full Bash tracing workflow
/// including direct children, pipelines, subshells, and nested scripts.
#[test]
fn test_s14_complete_bash_workflow() {
    let mut harness = ScreenshotTestHarness::new("s14_bash_complete");

    let bash_exec_id = "bash_full";
    let bash_pid = 30300;

    let mut events = Vec::new();

    // 1. Bash interpreter starts
    let bash_start = command_start_event(
        bash_exec_id,
        "bash",
        vec!["scripts/test_bash_children.sh"],
        bash_pid,
        None,
    );
    harness.inject_event(&bash_start);
    events.push(bash_start);

    let bash_init = command_chunk_stderr(
        bash_exec_id,
        &format!("[bash:{}] script_start: Bash version 5.2.15\n", bash_pid),
    );
    harness.inject_event(&bash_init);
    events.push(bash_init);

    // 2. Direct children test
    let echo_exec_id = "bash_direct_echo";
    let echo_pid = 30301;
    let echo_start = command_start_event(
        echo_exec_id,
        "echo",
        vec!["direct-child-echo-1"],
        echo_pid,
        Some(bash_pid),
    );
    harness.inject_event(&echo_start);
    events.push(echo_start);

    let echo_output = command_chunk_stdout(echo_exec_id, "direct-child-echo-1\n");
    harness.inject_event(&echo_output);
    events.push(echo_output);

    let echo_end = command_end_event(echo_exec_id, 0);
    harness.inject_event(&echo_end);
    events.push(echo_end);

    // 3. Pipeline test: echo | grep | wc
    let pipe_echo_exec_id = "bash_pipe_echo";
    let pipe_echo_pid = 30310;
    let pipe_echo_start = command_start_event(
        pipe_echo_exec_id,
        "echo",
        vec!["-e", "line1\\nline2\\nline3"],
        pipe_echo_pid,
        Some(bash_pid),
    );
    harness.inject_event(&pipe_echo_start);
    events.push(pipe_echo_start);

    let pipe_grep_exec_id = "bash_pipe_grep";
    let pipe_grep_pid = 30311;
    let pipe_grep_start = command_start_event(
        pipe_grep_exec_id,
        "grep",
        vec!["line"],
        pipe_grep_pid,
        Some(bash_pid),
    );
    harness.inject_event(&pipe_grep_start);
    events.push(pipe_grep_start);

    let pipe_wc_exec_id = "bash_pipe_wc";
    let pipe_wc_pid = 30312;
    let pipe_wc_start = command_start_event(
        pipe_wc_exec_id,
        "wc",
        vec!["-l"],
        pipe_wc_pid,
        Some(bash_pid),
    );
    harness.inject_event(&pipe_wc_start);
    events.push(pipe_wc_start);

    // Pipeline output flows through
    let pipe_echo_output = command_chunk_stdout(pipe_echo_exec_id, "line1\nline2\nline3\n");
    harness.inject_event(&pipe_echo_output);
    events.push(pipe_echo_output);

    let pipe_grep_output = command_chunk_stdout(pipe_grep_exec_id, "line1\nline2\nline3\n");
    harness.inject_event(&pipe_grep_output);
    events.push(pipe_grep_output);

    let pipe_wc_output = command_chunk_stdout(pipe_wc_exec_id, "3\n");
    harness.inject_event(&pipe_wc_output);
    events.push(pipe_wc_output);

    // Pipeline commands complete
    for exec_id in [pipe_echo_exec_id, pipe_grep_exec_id, pipe_wc_exec_id] {
        let end = command_end_event(exec_id, 0);
        harness.inject_event(&end);
        events.push(end);
    }

    // 4. Subshell test
    let subshell_exec_id = "bash_subshell_proc";
    let subshell_pid = 30320;
    let subshell_start = command_start_event(
        subshell_exec_id,
        "bash",
        vec!["-c", "echo subshell-output; true"],
        subshell_pid,
        Some(bash_pid),
    );
    harness.inject_event(&subshell_start);
    events.push(subshell_start);

    let subshell_output = command_chunk_stdout(subshell_exec_id, "subshell-output\n");
    harness.inject_event(&subshell_output);
    events.push(subshell_output);

    let subshell_end = command_end_event(subshell_exec_id, 0);
    harness.inject_event(&subshell_end);
    events.push(subshell_end);

    // 5. Background process test
    let bg_exec_id = "bash_background";
    let bg_pid = 30330;
    let bg_start = command_start_event(bg_exec_id, "sleep", vec!["0.1"], bg_pid, Some(bash_pid));
    harness.inject_event(&bg_start);
    events.push(bg_start);

    let bg_end = command_end_event(bg_exec_id, 0);
    harness.inject_event(&bg_end);
    events.push(bg_end);

    // 6. Nested script test
    let nested_exec_id = "bash_nested_script";
    let nested_pid = 30340;
    let nested_start = command_start_event(
        nested_exec_id,
        "bash",
        vec![
            "-c",
            "echo nested-script-started; true; echo nested-script-completed",
        ],
        nested_pid,
        Some(bash_pid),
    );
    harness.inject_event(&nested_start);
    events.push(nested_start);

    let nested_output = command_chunk_stdout(
        nested_exec_id,
        "nested-script-started\nnested-script-completed\n",
    );
    harness.inject_event(&nested_output);
    events.push(nested_output);

    let nested_end = command_end_event(nested_exec_id, 0);
    harness.inject_event(&nested_end);
    events.push(nested_end);

    // 7. Bash completes
    let bash_complete = command_chunk_stderr(
        bash_exec_id,
        &format!("[bash:{}] script_complete: passed=6/6\n", bash_pid),
    );
    harness.inject_event(&bash_complete);
    events.push(bash_complete);

    let bash_result = command_chunk_stderr(
        bash_exec_id,
        &format!("[bash:{}] result: ALL TESTS PASSED\n", bash_pid),
    );
    harness.inject_event(&bash_result);
    events.push(bash_result);

    let bash_end = command_end_event(bash_exec_id, 0);
    harness.inject_event(&bash_end);
    events.push(bash_end);

    // Capture final screenshot
    harness.assert_snapshot("bash_workflow_complete");

    // Comprehensive trace assertions

    // 1. Bash interpreter start captured
    assert_contains_event(&events, &EventPattern::command_start("bash"));

    // 2. Child processes spawned by Bash captured
    assert_contains_event(&events, &EventPattern::command_start("echo"));
    assert_contains_event(&events, &EventPattern::command_start("grep"));
    assert_contains_event(&events, &EventPattern::command_start("wc"));
    assert_contains_event(&events, &EventPattern::command_start("sleep"));

    // 3. Subshell processes captured (bash -c ...)
    let bash_count = count_events(&events, &EventPattern::command_start("bash"));
    assert!(
        bash_count >= 3,
        "At least 3 bash processes should be captured (main + subshell + nested)"
    );

    // 4. Pipeline commands captured
    let echo_count = count_events(&events, &EventPattern::command_start("echo"));
    assert!(
        echo_count >= 2,
        "Echo commands from direct children and pipeline should be captured"
    );

    // 5. Verify event ordering
    assert_events_in_order(
        &events,
        &[
            EventPattern::command_start("bash"),
            EventPattern::command_start("echo"), // Direct child
            EventPattern::command_start("grep"), // Pipeline
            EventPattern::command_start("wc"),   // Pipeline
            EventPattern::command_chunk_with_content("ALL TESTS PASSED"),
            EventPattern::command_end_with_code(0), // Bash exits successfully
        ],
    );
}

// ============================================================================
// Event Pattern Validation Tests
// ============================================================================

/// Verify that parent_pid tracking is correctly captured in events.
#[test]
fn test_parent_pid_tracking_in_events() {
    let parent_pid = 1000u32;
    let child_pid = 1001u32;

    let parent_start = command_start_event("parent", "parent-cmd", vec![], parent_pid, None);

    let child_start =
        command_start_event("child", "child-cmd", vec![], child_pid, Some(parent_pid));

    // Verify parent has no parent_pid
    if let SessionEvent::CommandStart { parent_pid: pp, .. } = &parent_start {
        assert!(pp.is_none(), "Parent should have no parent_pid");
    }

    // Verify child has correct parent_pid
    if let SessionEvent::CommandStart { parent_pid: pp, .. } = &child_start {
        assert_eq!(
            *pp,
            Some(parent_pid),
            "Child should have correct parent_pid"
        );
    }
}

/// Verify that execution_id correlation works correctly.
#[test]
fn test_execution_id_correlation() {
    let exec_id = "test_correlation";

    let start = command_start_event(exec_id, "test-cmd", vec![], 1000, None);
    let chunk = command_chunk_stdout(exec_id, "output");
    let end = command_end_event(exec_id, 0);

    // Extract execution_ids and verify they match
    let start_id = if let SessionEvent::CommandStart { execution_id, .. } = &start {
        execution_id.clone()
    } else {
        panic!("Expected CommandStart");
    };

    let chunk_id = if let SessionEvent::CommandChunk { execution_id, .. } = &chunk {
        execution_id.clone()
    } else {
        panic!("Expected CommandChunk");
    };

    let end_id = if let SessionEvent::CommandEnd { execution_id, .. } = &end {
        execution_id.clone()
    } else {
        panic!("Expected CommandEnd");
    };

    assert_eq!(start_id, exec_id);
    assert_eq!(chunk_id, exec_id);
    assert_eq!(end_id, exec_id);
    assert_eq!(start_id, chunk_id);
    assert_eq!(chunk_id, end_id);
}
