// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M0 ViewModel Foundation Verification Tests
//!
//! These tests verify the core wiring requirements for the M0 milestone:
//! - Pipeline status from SandboxCommandCompleted populates ToolUse.pipeline
//! - CommandEnd updates ToolUse.status based on exit_code/signal
//! - CommandChunk data updates ToolUse.last_line
//! - ToolResult with metrics is correctly forwarded
//! - Shell/Process correlation via shell_pid and parent_pid fields
//!
//! See `specs/Public/UI-Enhancements.status.org` for milestone details.

use ah_core::SessionEvent;
use ah_core::task_manager::{OutputStats, PipelineSegmentStatus};
use ah_domain_types::task::ToolStatus;
use ah_tui::view_model::task_execution::{
    AgentActivityRow, PipelineMeta, PipelineStatus, process_activity_event,
};
use chrono::Utc;
use std::path::PathBuf;

/// M0 Verification: SandboxCommandCompleted with pipeline_status populates ToolUse.pipeline.
///
/// This test verifies that when a `SandboxCommandCompleted` event arrives with
/// `pipeline_status` data, the corresponding `ToolUse` activity row's `pipeline`
/// field is populated with the correct `PipelineMeta` structure.
///
/// This is the foundation for per-segment coloring in pipeline commands like `cmd1 | cmd2`.
#[test]
fn test_tool_use_pipeline_status_from_sandbox_completed() {
    let mut activity_entries: Vec<AgentActivityRow> = Vec::new();

    // First, create a sandbox command start event
    let start_event = SessionEvent::SandboxCommandStarted {
        execution_id: "exec-001".to_string(),
        command: "cat data.txt | grep pattern | wc -l".to_string(),
        cwd: Some(PathBuf::from("/workspace")),
        session_socket_path: None,
        shell_pid: Some(1000), // Shell PID for correlation with child processes
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &start_event, 1000);

    assert_eq!(
        activity_entries.len(),
        1,
        "Should have one activity entry after start"
    );

    // Verify the ToolUse entry was created without pipeline metadata
    if let AgentActivityRow::ToolUse { pipeline, .. } = &activity_entries[0] {
        assert!(
            pipeline.is_none(),
            "Pipeline should be None before completion"
        );
    } else {
        panic!("Expected ToolUse activity row");
    }

    // Now send completion event with pipeline status
    let pipeline_statuses = vec![
        PipelineSegmentStatus {
            command: "cat".to_string(),
            exit_code: Some(0),
            output_bytes: 1024,
        },
        PipelineSegmentStatus {
            command: "grep".to_string(),
            exit_code: Some(1), // grep found nothing
            output_bytes: 0,
        },
        PipelineSegmentStatus {
            command: "wc".to_string(),
            exit_code: None, // skipped due to grep failure (pipefail)
            output_bytes: 0,
        },
    ];

    let complete_event = SessionEvent::SandboxCommandCompleted {
        execution_id: "exec-001".to_string(),
        exit_code: Some(1),
        signal: None,
        stats: OutputStats {
            stdout_bytes: 0,
            stderr_bytes: 0,
            total_lines: 0,
            estimated_tokens: None,
        },
        pipeline_status: Some(pipeline_statuses),
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &complete_event, 1000);

    // Verify pipeline metadata was populated
    if let AgentActivityRow::ToolUse {
        pipeline,
        status,
        completed,
        ..
    } = &activity_entries[0]
    {
        assert!(
            pipeline.is_some(),
            "Pipeline should be populated after completion"
        );
        let pipe_meta = pipeline.as_ref().unwrap();

        // Verify segment count
        assert_eq!(
            pipe_meta.segments.len(),
            3,
            "Should have 3 pipeline segments"
        );

        // Verify first segment (cat) - success
        assert_eq!(pipe_meta.status_for(0), Some(PipelineStatus::Success));
        assert!(
            pipe_meta.output_for(0).is_some(),
            "cat should have output size"
        );

        // Verify second segment (grep) - failed
        assert_eq!(pipe_meta.status_for(1), Some(PipelineStatus::Failed));

        // Verify third segment (wc) - skipped
        assert_eq!(pipe_meta.status_for(2), Some(PipelineStatus::Skipped));

        // Verify overall status
        assert_eq!(
            *status,
            ToolStatus::Failed,
            "Overall status should be Failed"
        );
        assert!(*completed, "Should be marked as completed");
    } else {
        panic!("Expected ToolUse activity row");
    }
}

/// M0 Verification: CommandEnd updates ToolUse.status based on exit_code.
///
/// This test verifies that when a `CommandEnd` event arrives, the corresponding
/// `ToolUse` activity row's `status` field is updated correctly:
/// - exit_code = 0 → ToolStatus::Completed
/// - exit_code != 0 → ToolStatus::Failed
/// - signal != None → ToolStatus::Failed
#[test]
fn test_command_end_updates_tool_status() {
    // Test 1: Successful command (exit_code = 0)
    {
        let mut entries: Vec<AgentActivityRow> = Vec::new();

        let start = SessionEvent::CommandStart {
            execution_id: "cmd-success".to_string(),
            executable: "cargo".to_string(),
            args: vec!["test".to_string()],
            pid: 1234,
            parent_pid: None,
            cwd: Some("/workspace".to_string()),
            ts: Utc::now(),
        };
        process_activity_event(&mut entries, &start, 1000);

        let end = SessionEvent::CommandEnd {
            execution_id: "cmd-success".to_string(),
            exit_code: Some(0),
            signal: None,
            ts: Utc::now(),
        };
        process_activity_event(&mut entries, &end, 1000);

        if let AgentActivityRow::ToolUse {
            status, completed, ..
        } = &entries[0]
        {
            assert_eq!(
                *status,
                ToolStatus::Completed,
                "exit_code=0 should map to Completed"
            );
            assert!(*completed, "Should be marked as completed");
        } else {
            panic!("Expected ToolUse");
        }
    }

    // Test 2: Failed command (exit_code != 0)
    {
        let mut entries: Vec<AgentActivityRow> = Vec::new();

        let start = SessionEvent::CommandStart {
            execution_id: "cmd-failed".to_string(),
            executable: "cargo".to_string(),
            args: vec!["build".to_string()],
            pid: 1235,
            parent_pid: None,
            cwd: Some("/workspace".to_string()),
            ts: Utc::now(),
        };
        process_activity_event(&mut entries, &start, 1000);

        let end = SessionEvent::CommandEnd {
            execution_id: "cmd-failed".to_string(),
            exit_code: Some(1),
            signal: None,
            ts: Utc::now(),
        };
        process_activity_event(&mut entries, &end, 1000);

        if let AgentActivityRow::ToolUse {
            status,
            completed,
            last_line,
            ..
        } = &entries[0]
        {
            assert_eq!(
                *status,
                ToolStatus::Failed,
                "exit_code=1 should map to Failed"
            );
            assert!(*completed, "Should be marked as completed");
            // last_line retains the original command from CommandStart since no chunks were received
            // The exit code is reflected in the status field, not overwriting last_line
            assert!(
                last_line.is_some(),
                "last_line should be set from CommandStart"
            );
        } else {
            panic!("Expected ToolUse");
        }
    }

    // Test 3: Killed by signal
    {
        let mut entries: Vec<AgentActivityRow> = Vec::new();

        let start = SessionEvent::CommandStart {
            execution_id: "cmd-signal".to_string(),
            executable: "sleep".to_string(),
            args: vec!["infinity".to_string()],
            pid: 1236,
            parent_pid: None,
            cwd: Some("/workspace".to_string()),
            ts: Utc::now(),
        };
        process_activity_event(&mut entries, &start, 1000);

        let end = SessionEvent::CommandEnd {
            execution_id: "cmd-signal".to_string(),
            exit_code: None,
            signal: Some(15), // SIGTERM
            ts: Utc::now(),
        };
        process_activity_event(&mut entries, &end, 1000);

        if let AgentActivityRow::ToolUse {
            status,
            completed,
            last_line,
            ..
        } = &entries[0]
        {
            assert_eq!(
                *status,
                ToolStatus::Failed,
                "Signal termination should map to Failed"
            );
            assert!(*completed, "Should be marked as completed");
            // last_line retains the original command from CommandStart since no chunks were received
            // The signal is only shown if last_line was None, otherwise original command is preserved
            assert!(
                last_line.is_some(),
                "last_line should be set from CommandStart"
            );
        } else {
            panic!("Expected ToolUse");
        }
    }
}

/// M0 Verification: CommandChunk accumulates output into last_line.
///
/// This test verifies that `CommandChunk` events update the corresponding
/// `ToolUse.last_line` field with the most recent output line.
#[test]
fn test_output_metrics_accumulation() {
    let mut entries: Vec<AgentActivityRow> = Vec::new();

    // Start a command
    let start = SessionEvent::CommandStart {
        execution_id: "cmd-chunks".to_string(),
        executable: "cargo".to_string(),
        args: vec!["test".to_string()],
        pid: 2000,
        parent_pid: None,
        cwd: Some("/workspace".to_string()),
        ts: Utc::now(),
    };
    process_activity_event(&mut entries, &start, 1000);

    // Send first chunk
    let chunk1 = SessionEvent::CommandChunk {
        execution_id: "cmd-chunks".to_string(),
        data: b"running 10 tests...\n".to_vec(),
        is_stderr: false,
        ts: Utc::now(),
    };
    process_activity_event(&mut entries, &chunk1, 1000);

    if let AgentActivityRow::ToolUse { last_line, .. } = &entries[0] {
        assert_eq!(
            last_line.as_deref(),
            Some("running 10 tests..."),
            "last_line should be updated with first chunk"
        );
    } else {
        panic!("Expected ToolUse");
    }

    // Send second chunk
    let chunk2 = SessionEvent::CommandChunk {
        execution_id: "cmd-chunks".to_string(),
        data: b"test result: ok. 10 passed\n".to_vec(),
        is_stderr: false,
        ts: Utc::now(),
    };
    process_activity_event(&mut entries, &chunk2, 1000);

    if let AgentActivityRow::ToolUse { last_line, .. } = &entries[0] {
        assert_eq!(
            last_line.as_deref(),
            Some("test result: ok. 10 passed"),
            "last_line should be updated with latest chunk"
        );
    } else {
        panic!("Expected ToolUse");
    }

    // Send stderr chunk (should have prefix)
    let chunk3 = SessionEvent::CommandChunk {
        execution_id: "cmd-chunks".to_string(),
        data: b"warning: unused import\n".to_vec(),
        is_stderr: true,
        ts: Utc::now(),
    };
    process_activity_event(&mut entries, &chunk3, 1000);

    if let AgentActivityRow::ToolUse { last_line, .. } = &entries[0] {
        assert!(
            last_line.as_ref().map(|l| l.starts_with("! ")).unwrap_or(false),
            "stderr chunks should have '! ' prefix"
        );
        assert!(
            last_line.as_ref().map(|l| l.contains("warning")).unwrap_or(false),
            "last_line should contain stderr content"
        );
    } else {
        panic!("Expected ToolUse");
    }
}

/// M0 Verification: ToolResult events update status and can forward metrics.
///
/// This test verifies that `ToolResult` events properly:
/// - Mark the tool as completed
/// - Set the status based on the result status
/// - Populate last_line from tool_output if not already set
#[test]
fn test_shell_execution_forwarded_as_tool_result_with_metrics() {
    let mut entries: Vec<AgentActivityRow> = Vec::new();

    // Start with ToolUse event
    let tool_use = SessionEvent::ToolUse {
        tool_name: "run_terminal_cmd".to_string(),
        tool_args: serde_json::json!({"command": "ls -la"}),
        tool_execution_id: "tool-001".to_string(),
        status: ToolStatus::Started,
        ts: Utc::now(),
    };
    process_activity_event(&mut entries, &tool_use, 1000);

    // Verify initial state
    if let AgentActivityRow::ToolUse {
        status,
        completed,
        last_line,
        ..
    } = &entries[0]
    {
        assert_eq!(*status, ToolStatus::Started);
        assert!(!*completed);
        assert!(last_line.is_none());
    } else {
        panic!("Expected ToolUse");
    }

    // Send ToolResult with output
    let tool_result = SessionEvent::ToolResult {
        tool_name: "run_terminal_cmd".to_string(),
        tool_output: "total 42\ndrwxr-xr-x  5 user  staff  160 Jan  1 12:00 .\n".to_string(),
        tool_execution_id: "tool-001".to_string(),
        status: ToolStatus::Completed,
        ts: Utc::now(),
    };
    process_activity_event(&mut entries, &tool_result, 1000);

    // Verify final state
    if let AgentActivityRow::ToolUse {
        status,
        completed,
        last_line,
        end_time,
        ..
    } = &entries[0]
    {
        assert_eq!(
            *status,
            ToolStatus::Completed,
            "Status should be updated from result"
        );
        assert!(*completed, "Should be marked as completed");
        assert!(end_time.is_some(), "end_time should be set on completion");
        assert_eq!(
            last_line.as_deref(),
            Some("total 42"),
            "last_line should be first line of output when no prior output"
        );
    } else {
        panic!("Expected ToolUse");
    }
}

/// M0 Verification: PipelineMeta correctly converts from PipelineSegmentStatus.
///
/// This test verifies the `PipelineMeta::from_pipeline_status` function:
/// - Converts exit_code=0 to Success
/// - Converts exit_code!=0 to Failed
/// - Marks segments as Skipped when prior segment failed and segment has no exit_code
#[test]
fn test_pipeline_meta_from_segment_status() {
    // Test scenario: cat succeeds, grep fails, wc is skipped
    let statuses = vec![
        PipelineSegmentStatus {
            command: "cat".to_string(),
            exit_code: Some(0),
            output_bytes: 1000,
        },
        PipelineSegmentStatus {
            command: "grep".to_string(),
            exit_code: Some(1),
            output_bytes: 0,
        },
        PipelineSegmentStatus {
            command: "wc".to_string(),
            exit_code: None,
            output_bytes: 0,
        },
    ];

    let meta = PipelineMeta::from_pipeline_status(&statuses);

    assert_eq!(meta.segments.len(), 3);

    // First segment: Success (exit_code=0)
    assert_eq!(meta.status_for(0), Some(PipelineStatus::Success));
    assert!(meta.output_for(0).is_some());
    assert!(!meta.segments[0].is_skipped);

    // Second segment: Failed (exit_code=1)
    assert_eq!(meta.status_for(1), Some(PipelineStatus::Failed));
    assert!(!meta.segments[1].is_skipped);

    // Third segment: Skipped (prior failed, no exit_code)
    assert_eq!(meta.status_for(2), Some(PipelineStatus::Skipped));
    assert!(meta.segments[2].is_skipped);
}

/// M0 Verification: All pipeline segments succeed scenario.
#[test]
fn test_pipeline_all_success() {
    let statuses = vec![
        PipelineSegmentStatus {
            command: "cat".to_string(),
            exit_code: Some(0),
            output_bytes: 100,
        },
        PipelineSegmentStatus {
            command: "grep".to_string(),
            exit_code: Some(0),
            output_bytes: 50,
        },
        PipelineSegmentStatus {
            command: "sort".to_string(),
            exit_code: Some(0),
            output_bytes: 50,
        },
    ];

    let meta = PipelineMeta::from_pipeline_status(&statuses);

    assert_eq!(meta.status_for(0), Some(PipelineStatus::Success));
    assert_eq!(meta.status_for(1), Some(PipelineStatus::Success));
    assert_eq!(meta.status_for(2), Some(PipelineStatus::Success));

    // None should be skipped
    assert!(!meta.segments.iter().any(|s| s.is_skipped));
}

/// M0 Verification: passthrough recorder frames to activity rows.
///
/// This test verifies that the passthrough flow from CommandStart/Chunk/End
/// events correctly creates and updates activity rows, which can then be
/// consumed by the activity timeline.
#[test]
fn test_passthrough_recorder_frames_to_activity_rows() {
    let mut entries: Vec<AgentActivityRow> = Vec::new();

    // Simulate a command execution flow from the command trace shim
    // This is the "passthrough recorder" pattern where raw process events
    // are converted to activity rows

    // 1. CommandStart creates the activity row
    let start = SessionEvent::CommandStart {
        execution_id: "trace-001".to_string(),
        executable: "/usr/bin/cargo".to_string(),
        args: vec!["build".to_string(), "--release".to_string()],
        pid: 3000,
        parent_pid: Some(2999),
        cwd: Some("/home/user/project".to_string()),
        ts: Utc::now(),
    };
    process_activity_event(&mut entries, &start, 1000);

    assert_eq!(
        entries.len(),
        1,
        "CommandStart should create one activity row"
    );

    if let AgentActivityRow::ToolUse {
        tool_name,
        tool_execution_id,
        last_line,
        completed,
        status,
        start_time,
        end_time,
        ..
    } = &entries[0]
    {
        assert!(tool_name.contains("3000"), "tool_name should include PID");
        assert_eq!(tool_execution_id, "trace-001");
        assert!(
            last_line.as_ref().map(|l| l.contains("cargo")).unwrap_or(false),
            "last_line should show the command"
        );
        assert!(!*completed, "Should not be completed yet");
        assert_eq!(*status, ToolStatus::Started);
        assert!(
            start_time.elapsed().as_secs() < 1,
            "start_time should be recent"
        );
        assert!(end_time.is_none(), "end_time should be None initially");
    } else {
        panic!("Expected ToolUse activity row");
    }

    // 2. CommandChunk updates last_line
    let chunk = SessionEvent::CommandChunk {
        execution_id: "trace-001".to_string(),
        data: b"   Compiling myproject v0.1.0\n".to_vec(),
        is_stderr: false,
        ts: Utc::now(),
    };
    process_activity_event(&mut entries, &chunk, 1000);

    if let AgentActivityRow::ToolUse { last_line, .. } = &entries[0] {
        assert!(
            last_line.as_ref().map(|l| l.contains("Compiling")).unwrap_or(false),
            "last_line should be updated with compilation output"
        );
    } else {
        panic!("Expected ToolUse");
    }

    // 3. CommandEnd completes the activity row
    let end = SessionEvent::CommandEnd {
        execution_id: "trace-001".to_string(),
        exit_code: Some(0),
        signal: None,
        ts: Utc::now(),
    };
    process_activity_event(&mut entries, &end, 1000);

    if let AgentActivityRow::ToolUse {
        completed,
        status,
        end_time,
        ..
    } = &entries[0]
    {
        assert!(*completed, "Should be marked as completed");
        assert_eq!(*status, ToolStatus::Completed);
        assert!(end_time.is_some(), "end_time should be set");
    } else {
        panic!("Expected ToolUse");
    }
}

/// M0 Verification: Shell Execution to Process Execution correlation.
///
/// This test verifies that Process Execution events (from the command-trace shim)
/// can be correlated with their parent Shell Execution events (from ACP terminal/create)
/// using the `shell_pid` and `parent_pid` fields.
///
/// The correlation enables:
/// - Attaching child process activity to the parent shell card in the timeline
/// - Linking fine-grained command trace events to the high-level shell execution
/// - Enabling hierarchical display of nested command executions
///
/// ## Event Flow
///
/// ```text
/// SandboxCommandStarted { shell_pid: 1000 }
///    └── CommandStart { parent_pid: 1000, pid: 1001 }  // Direct child
///        └── CommandStart { parent_pid: 1001, pid: 1002 }  // Nested child
/// ```
#[test]
fn test_shell_process_correlation() {
    use std::collections::HashMap;

    // =========================================================================
    // Part 1: Test shell_pid correlation with direct child process
    // =========================================================================

    // Create a Shell Execution event with a known shell_pid
    let shell_pid: u32 = 1000;
    let shell_execution_id = "shell-exec-001";

    let shell_event = SessionEvent::SandboxCommandStarted {
        execution_id: shell_execution_id.to_string(),
        command: "npm install".to_string(),
        cwd: Some(PathBuf::from("/workspace")),
        session_socket_path: None,
        shell_pid: Some(shell_pid),
        ts: Utc::now(),
    };

    // Build a correlation map: shell_pid -> shell_execution_id
    // This simulates what a real correlation engine would maintain
    let mut shell_pid_to_execution: HashMap<u32, String> = HashMap::new();

    // Extract shell_pid from the event and store the correlation
    if let SessionEvent::SandboxCommandStarted {
        shell_pid: Some(pid),
        execution_id,
        ..
    } = &shell_event
    {
        shell_pid_to_execution.insert(*pid, execution_id.clone());
    }

    assert!(
        shell_pid_to_execution.contains_key(&shell_pid),
        "Shell PID should be tracked in correlation map"
    );
    assert_eq!(
        shell_pid_to_execution.get(&shell_pid),
        Some(&shell_execution_id.to_string()),
        "Shell PID should map to correct execution ID"
    );

    // Create a child Process Execution event (from command-trace shim)
    // This simulates the actual npm process spawned by the shell
    let child_event = SessionEvent::CommandStart {
        execution_id: "cmd-trace-001".to_string(),
        executable: "/usr/bin/npm".to_string(),
        args: vec!["install".to_string()],
        pid: 1001,
        parent_pid: Some(shell_pid), // Links back to shell
        cwd: Some("/workspace".to_string()),
        ts: Utc::now(),
    };

    // Verify correlation: child's parent_pid matches tracked shell_pid
    if let SessionEvent::CommandStart {
        parent_pid: Some(ppid),
        execution_id: child_exec_id,
        ..
    } = &child_event
    {
        let parent_shell = shell_pid_to_execution.get(ppid);
        assert!(
            parent_shell.is_some(),
            "Child process parent_pid={} should match a tracked shell execution",
            ppid
        );
        assert_eq!(
            parent_shell,
            Some(&shell_execution_id.to_string()),
            "Child execution {} should correlate to shell execution {}",
            child_exec_id,
            shell_execution_id
        );
    } else {
        panic!("Expected CommandStart with parent_pid");
    }

    // =========================================================================
    // Part 2: Test nested process correlation (grandchild process)
    // =========================================================================

    // Track the direct child's PID for nested correlation
    let mut process_tree: HashMap<u32, (String, Option<u32>)> = HashMap::new();

    if let SessionEvent::CommandStart {
        pid,
        parent_pid,
        execution_id,
        ..
    } = &child_event
    {
        process_tree.insert(*pid, (execution_id.clone(), *parent_pid));
    }

    // Create a grandchild process (e.g., npm spawning node)
    let grandchild_event = SessionEvent::CommandStart {
        execution_id: "cmd-trace-002".to_string(),
        executable: "/usr/bin/node".to_string(),
        args: vec!["scripts/install.js".to_string()],
        pid: 1002,
        parent_pid: Some(1001), // Parent is the npm process
        cwd: Some("/workspace".to_string()),
        ts: Utc::now(),
    };

    // Verify we can trace grandchild back to root shell
    if let SessionEvent::CommandStart {
        parent_pid: Some(ppid),
        execution_id: grandchild_exec_id,
        ..
    } = &grandchild_event
    {
        // Find the direct parent
        let parent_info = process_tree.get(ppid);
        assert!(
            parent_info.is_some(),
            "Grandchild process should have a tracked parent"
        );

        // Trace back to shell: grandchild -> child -> shell
        let (parent_exec_id, grandparent_pid) = parent_info.unwrap();
        assert_eq!(
            parent_exec_id, "cmd-trace-001",
            "Grandchild should link to child execution"
        );

        // Verify we can reach the root shell
        let root_shell = grandparent_pid.and_then(|gp| shell_pid_to_execution.get(&gp));
        assert_eq!(
            root_shell,
            Some(&shell_execution_id.to_string()),
            "Grandchild {} should trace back to root shell execution {}",
            grandchild_exec_id,
            shell_execution_id
        );
    }

    // =========================================================================
    // Part 3: Verify activity row creation with correlation
    // =========================================================================

    let mut activity_entries: Vec<AgentActivityRow> = Vec::new();

    // Process shell event (creates sandbox tool entry)
    process_activity_event(&mut activity_entries, &shell_event, 1000);

    // Process child command event (creates command tool entry)
    process_activity_event(&mut activity_entries, &child_event, 1000);

    // Process grandchild command event
    process_activity_event(&mut activity_entries, &grandchild_event, 1000);

    assert_eq!(
        activity_entries.len(),
        3,
        "Should have 3 activity entries (shell + 2 processes)"
    );

    // Verify the shell entry
    if let AgentActivityRow::ToolUse {
        tool_name,
        tool_execution_id,
        ..
    } = &activity_entries[0]
    {
        assert_eq!(tool_name, "sandbox");
        assert_eq!(tool_execution_id, shell_execution_id);
    } else {
        panic!("First entry should be sandbox ToolUse");
    }

    // Verify the child process entry includes PID in tool_name
    if let AgentActivityRow::ToolUse {
        tool_name,
        tool_execution_id,
        ..
    } = &activity_entries[1]
    {
        assert!(
            tool_name.contains("1001"),
            "Child process tool_name should contain PID 1001"
        );
        assert_eq!(tool_execution_id, "cmd-trace-001");
    } else {
        panic!("Second entry should be command ToolUse");
    }

    // =========================================================================
    // Part 4: Test correlation survives shell completion
    // =========================================================================

    // Complete the shell execution
    let shell_complete = SessionEvent::SandboxCommandCompleted {
        execution_id: shell_execution_id.to_string(),
        exit_code: Some(0),
        signal: None,
        stats: OutputStats {
            stdout_bytes: 1024,
            stderr_bytes: 0,
            total_lines: 10,
            estimated_tokens: None,
        },
        pipeline_status: None,
        ts: Utc::now(),
    };

    process_activity_event(&mut activity_entries, &shell_complete, 1000);

    // Verify shell entry is now completed
    if let AgentActivityRow::ToolUse {
        completed, status, ..
    } = &activity_entries[0]
    {
        assert!(*completed, "Shell entry should be marked completed");
        assert_eq!(
            *status,
            ToolStatus::Completed,
            "Shell status should be Completed"
        );
    }

    // Complete the child processes
    let child_end = SessionEvent::CommandEnd {
        execution_id: "cmd-trace-001".to_string(),
        exit_code: Some(0),
        signal: None,
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &child_end, 1000);

    let grandchild_end = SessionEvent::CommandEnd {
        execution_id: "cmd-trace-002".to_string(),
        exit_code: Some(0),
        signal: None,
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &grandchild_end, 1000);

    // Verify all entries are completed
    for (idx, entry) in activity_entries.iter().enumerate() {
        if let AgentActivityRow::ToolUse { completed, .. } = entry {
            assert!(*completed, "Activity entry {} should be completed", idx);
        }
    }
}

/// M0 Verification: Shell Execution without shell_pid (backward compatibility).
///
/// This test verifies that the system gracefully handles Shell Execution events
/// without the `shell_pid` field set. This ensures backward compatibility with
/// older event sources that don't provide process correlation data.
#[test]
fn test_shell_process_correlation_without_shell_pid() {
    // Create a Shell Execution event without shell_pid
    let shell_event = SessionEvent::SandboxCommandStarted {
        execution_id: "shell-no-pid".to_string(),
        command: "echo hello".to_string(),
        cwd: Some(PathBuf::from("/workspace")),
        session_socket_path: None,
        shell_pid: None, // No shell PID available
        ts: Utc::now(),
    };

    // Process the event - should work without shell_pid
    let mut activity_entries: Vec<AgentActivityRow> = Vec::new();
    process_activity_event(&mut activity_entries, &shell_event, 1000);

    assert_eq!(activity_entries.len(), 1, "Should create activity entry");

    if let AgentActivityRow::ToolUse {
        tool_name,
        tool_execution_id,
        ..
    } = &activity_entries[0]
    {
        assert_eq!(tool_name, "sandbox");
        assert_eq!(tool_execution_id, "shell-no-pid");
    } else {
        panic!("Expected sandbox ToolUse entry");
    }

    // Verify shell_pid extraction returns None
    if let SessionEvent::SandboxCommandStarted { shell_pid, .. } = &shell_event {
        assert!(
            shell_pid.is_none(),
            "shell_pid should be None for backward compatibility test"
        );
    }
}

/// M0 Verification: Process without parent_pid (orphan process).
///
/// This test verifies that Process Execution events without a parent_pid
/// (orphan processes or processes with PPID=0) are handled correctly and
/// don't cause correlation errors.
#[test]
fn test_shell_process_correlation_orphan_process() {
    // Create a CommandStart event without parent_pid (orphan)
    let orphan_event = SessionEvent::CommandStart {
        execution_id: "orphan-cmd".to_string(),
        executable: "/usr/bin/daemon".to_string(),
        args: vec!["--background".to_string()],
        pid: 5000,
        parent_pid: None, // No parent (e.g., init or daemon process)
        cwd: Some("/".to_string()),
        ts: Utc::now(),
    };

    // Process the event - should work without parent_pid
    let mut activity_entries: Vec<AgentActivityRow> = Vec::new();
    process_activity_event(&mut activity_entries, &orphan_event, 1000);

    assert_eq!(
        activity_entries.len(),
        1,
        "Should create activity entry for orphan process"
    );

    // Verify the orphan process entry is created correctly
    if let AgentActivityRow::ToolUse {
        tool_name,
        tool_execution_id,
        last_line,
        ..
    } = &activity_entries[0]
    {
        assert!(
            tool_name.contains("5000"),
            "Orphan process tool_name should contain PID"
        );
        assert_eq!(tool_execution_id, "orphan-cmd");
        assert!(
            last_line.as_ref().map(|l| l.contains("daemon")).unwrap_or(false),
            "last_line should show the daemon command"
        );
    } else {
        panic!("Expected ToolUse entry for orphan process");
    }

    // Verify parent_pid extraction returns None
    if let SessionEvent::CommandStart { parent_pid, .. } = &orphan_event {
        assert!(
            parent_pid.is_none(),
            "Orphan process should have no parent_pid"
        );
    }
}

/// M0 Verification: Stderr flag from sandbox output is preserved for UI gutter/highlight.
///
/// This test verifies that when `CommandChunk` events with `is_stderr: true` are processed,
/// the stderr flag is correctly propagated through the ViewModel for UI rendering. The UI
/// displays stderr output with:
/// - A "! " prefix in the `last_line` field (for the activity card preview)
/// - A red gutter indicator when displayed in expanded card content (via `ContentLine::is_stderr`)
///
/// ## Architecture Notes
///
/// The command trace shim intercepts stdout/stderr separately via the `stream_type` field
/// in the protocol's `CommandChunk` message (stream_type=0 for stdout, 1 for stderr).
/// This is translated to the `is_stderr` field in `SessionEvent::CommandChunk`.
///
/// For PTY-based passthrough recording, stdout/stderr are merged by the terminal, making
/// distinction impossible at that level. However, the command-trace shim captures them
/// separately before the PTY merge, enabling proper stderr attribution.
///
/// ## UI Rendering
///
/// When stderr content is detected:
/// - The card preview (last_line) shows "! " prefix to indicate stderr
/// - The expanded output modal can use `ContentLine::is_stderr` for red gutter styling
/// - The gutter uses `theme.gutter_stderr_bg` and `theme.gutter_stderr_fg` colors
#[test]
fn test_stderr_flag_from_sandbox_output() {
    let mut activity_entries: Vec<AgentActivityRow> = Vec::new();

    // Start a command execution
    let start_event = SessionEvent::CommandStart {
        execution_id: "stderr-test-001".to_string(),
        executable: "cargo".to_string(),
        args: vec!["build".to_string()],
        pid: 3000,
        parent_pid: None,
        cwd: Some("/workspace".to_string()),
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &start_event, 1000);

    assert_eq!(
        activity_entries.len(),
        1,
        "Should have one activity entry after start"
    );

    // Send stdout chunk (is_stderr: false)
    let stdout_chunk = SessionEvent::CommandChunk {
        execution_id: "stderr-test-001".to_string(),
        data: b"   Compiling myproject v0.1.0\n".to_vec(),
        is_stderr: false,
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &stdout_chunk, 1000);

    // Verify stdout is captured without prefix
    if let AgentActivityRow::ToolUse { last_line, .. } = &activity_entries[0] {
        assert!(
            last_line.is_some(),
            "last_line should be set after stdout chunk"
        );
        let line = last_line.as_ref().unwrap();
        assert!(
            !line.starts_with("! "),
            "stdout should NOT have '! ' prefix, got: {}",
            line
        );
        assert!(
            line.contains("Compiling"),
            "stdout content should be present"
        );
    } else {
        panic!("Expected ToolUse activity row");
    }

    // Send stderr chunk (is_stderr: true) - simulating a warning
    let stderr_chunk = SessionEvent::CommandChunk {
        execution_id: "stderr-test-001".to_string(),
        data: b"warning: unused variable `x`\n".to_vec(),
        is_stderr: true,
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &stderr_chunk, 1000);

    // Verify stderr is captured WITH prefix
    if let AgentActivityRow::ToolUse { last_line, .. } = &activity_entries[0] {
        assert!(
            last_line.is_some(),
            "last_line should be set after stderr chunk"
        );
        let line = last_line.as_ref().unwrap();
        assert!(
            line.starts_with("! "),
            "stderr chunk should have '! ' prefix for UI gutter indication, got: {}",
            line
        );
        assert!(line.contains("warning"), "stderr content should be present");
    } else {
        panic!("Expected ToolUse activity row");
    }

    // Send another stdout chunk to verify prefix is NOT sticky
    let stdout_chunk2 = SessionEvent::CommandChunk {
        execution_id: "stderr-test-001".to_string(),
        data: b"    Finished dev target(s)\n".to_vec(),
        is_stderr: false,
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &stdout_chunk2, 1000);

    // Verify new stdout does NOT have prefix
    if let AgentActivityRow::ToolUse { last_line, .. } = &activity_entries[0] {
        let line = last_line.as_ref().unwrap();
        assert!(
            !line.starts_with("! "),
            "subsequent stdout should NOT have '! ' prefix, got: {}",
            line
        );
        assert!(
            line.contains("Finished"),
            "new stdout content should be present"
        );
    } else {
        panic!("Expected ToolUse activity row");
    }

    // Send error message stderr chunk
    let stderr_error = SessionEvent::CommandChunk {
        execution_id: "stderr-test-001".to_string(),
        data: b"error[E0382]: use of moved value\n".to_vec(),
        is_stderr: true,
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &stderr_error, 1000);

    // Verify error stderr also has prefix
    if let AgentActivityRow::ToolUse { last_line, .. } = &activity_entries[0] {
        let line = last_line.as_ref().unwrap();
        assert!(
            line.starts_with("! "),
            "stderr error should have '! ' prefix, got: {}",
            line
        );
        assert!(
            line.contains("E0382"),
            "stderr error content should be present"
        );
    } else {
        panic!("Expected ToolUse activity row");
    }

    // Complete the command
    let end_event = SessionEvent::CommandEnd {
        execution_id: "stderr-test-001".to_string(),
        exit_code: Some(1), // Build failed
        signal: None,
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &end_event, 1000);

    // Verify final state
    if let AgentActivityRow::ToolUse {
        completed,
        status,
        last_line,
        ..
    } = &activity_entries[0]
    {
        assert!(*completed, "Should be marked as completed");
        assert_eq!(
            *status,
            ToolStatus::Failed,
            "Should be Failed due to exit code 1"
        );
        // last_line should preserve the last chunk content (stderr error with prefix)
        assert!(
            last_line.as_ref().map(|l| l.starts_with("! ")).unwrap_or(false),
            "Final last_line should preserve stderr prefix from last chunk"
        );
    } else {
        panic!("Expected ToolUse activity row");
    }
}

/// M0 Verification: Stderr flag is independent per execution.
///
/// This test verifies that the stderr flag is tracked independently for each command
/// execution. Stderr output from one command should not affect the prefix display
/// of another command's output.
#[test]
fn test_stderr_flag_independent_per_execution() {
    let mut activity_entries: Vec<AgentActivityRow> = Vec::new();

    // Start first command
    let start1 = SessionEvent::CommandStart {
        execution_id: "cmd-1".to_string(),
        executable: "test1".to_string(),
        args: vec![],
        pid: 1001,
        parent_pid: None,
        cwd: Some("/workspace".to_string()),
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &start1, 1000);

    // Start second command
    let start2 = SessionEvent::CommandStart {
        execution_id: "cmd-2".to_string(),
        executable: "test2".to_string(),
        args: vec![],
        pid: 1002,
        parent_pid: None,
        cwd: Some("/workspace".to_string()),
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &start2, 1000);

    assert_eq!(
        activity_entries.len(),
        2,
        "Should have two activity entries"
    );

    // Send stderr to first command
    let stderr1 = SessionEvent::CommandChunk {
        execution_id: "cmd-1".to_string(),
        data: b"error from cmd1\n".to_vec(),
        is_stderr: true,
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &stderr1, 1000);

    // Send stdout to second command
    let stdout2 = SessionEvent::CommandChunk {
        execution_id: "cmd-2".to_string(),
        data: b"success from cmd2\n".to_vec(),
        is_stderr: false,
        ts: Utc::now(),
    };
    process_activity_event(&mut activity_entries, &stdout2, 1000);

    // Verify first command has stderr prefix
    if let AgentActivityRow::ToolUse {
        last_line,
        tool_execution_id,
        ..
    } = &activity_entries[0]
    {
        assert_eq!(tool_execution_id, "cmd-1");
        let line = last_line.as_ref().unwrap();
        assert!(
            line.starts_with("! "),
            "cmd-1 stderr should have '! ' prefix, got: {}",
            line
        );
    } else {
        panic!("Expected ToolUse for cmd-1");
    }

    // Verify second command does NOT have stderr prefix
    if let AgentActivityRow::ToolUse {
        last_line,
        tool_execution_id,
        ..
    } = &activity_entries[1]
    {
        assert_eq!(tool_execution_id, "cmd-2");
        let line = last_line.as_ref().unwrap();
        assert!(
            !line.starts_with("! "),
            "cmd-2 stdout should NOT have '! ' prefix, got: {}",
            line
        );
    } else {
        panic!("Expected ToolUse for cmd-2");
    }
}
