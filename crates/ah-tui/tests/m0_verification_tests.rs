// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M0 ViewModel Foundation Verification Tests
//!
//! These tests verify the core wiring requirements for the M0 milestone:
//! - Pipeline status from SandboxCommandCompleted populates ToolUse.pipeline
//! - CommandEnd updates ToolUse.status based on exit_code/signal
//! - CommandChunk data updates ToolUse.last_line
//! - ToolResult with metrics is correctly forwarded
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
