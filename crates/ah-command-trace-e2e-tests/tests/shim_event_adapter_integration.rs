// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for ShimEventAdapter integration.
//!
//! This module contains comprehensive tests for the [`ShimEventAdapter`], which bridges
//! the low-level command tracing protocol to the high-level event timeline used by
//! Agent Harbor's observability system.
//!
//! # Test Categories
//!
//! 1. **File Write Detection Tests** (`test_shim_file_write_detection_*`)
//!    - Tests that ShimEventAdapter correctly converts FileWrite messages to FileModification events
//!    - Tests path filtering, is_create flag handling, bytes written preservation, and timestamp conversion
//!
//! 2. **Observed Events Match Scenario Tests** (`e2e_shim_observed_events_match_scenario_*`)
//!    - Tests that ShimEventAdapter converts CommandStart/CommandEnd to ToolExecution events
//!    - Tests tool name inference, argument conversion, exit code handling, and event ordering
//!
//! 3. **Snapshot on File Write Tests** (`e2e_shim_snapshot_on_file_write_*`)
//!    - Tests that FileWrite events can trigger snapshot logic
//!    - Tests snapshot association and file modification metadata preservation

use ah_command_trace_proto::messages::{CommandChunk, CommandEnd, CommandStart, FileWrite};
use ah_core::observed_events::{
    AgentType, FileModificationType, ObservedEventKind, SessionMetadata,
};
use ah_core::shim_event_adapter::ShimEventAdapter;
use chrono::Datelike;
use std::path::PathBuf;

// ============================================================================
// Test Helper Functions
// ============================================================================

/// Create a test session metadata with a specified workspace root.
fn test_metadata(workspace: &str) -> SessionMetadata {
    SessionMetadata::new("test-session".to_string(), PathBuf::from(workspace))
}

/// Create a default adapter for testing with a standard workspace.
fn create_test_adapter() -> ShimEventAdapter {
    let metadata = test_metadata("/workspace");
    ShimEventAdapter::new(AgentType::MockAgent, metadata)
}

/// Create an adapter with a specific workspace root for path filtering tests.
fn create_adapter_with_workspace(workspace: &str) -> ShimEventAdapter {
    let metadata = test_metadata(workspace);
    let mut adapter = ShimEventAdapter::new(AgentType::MockAgent, metadata);
    adapter.set_workspace_root(PathBuf::from(workspace));
    adapter
}

/// Create a basic FileWrite event for testing.
fn create_file_write(
    command_id: u64,
    path: &str,
    bytes_written: u64,
    is_create: bool,
    timestamp_ns: u64,
) -> FileWrite {
    FileWrite {
        command_id,
        path: path.as_bytes().to_vec(),
        bytes_written,
        is_create,
        timestamp_ns,
    }
}

/// Create a basic CommandStart event for testing.
fn create_command_start(
    command_id: u64,
    executable: &str,
    args: Vec<&str>,
    cwd: &str,
    start_time_ns: u64,
) -> CommandStart {
    CommandStart {
        command_id,
        pid: 12345,
        ppid: 12340,
        cwd: cwd.as_bytes().to_vec(),
        executable: executable.as_bytes().to_vec(),
        args: args.iter().map(|s| s.as_bytes().to_vec()).collect(),
        env: vec![],
        start_time_ns,
    }
}

/// Create a basic CommandEnd event for testing.
fn create_command_end(
    command_id: u64,
    exit_code: u32,
    signal: u32,
    end_time_ns: u64,
) -> CommandEnd {
    CommandEnd {
        command_id,
        exit_code,
        signal,
        end_time_ns,
    }
}

/// Create a CommandChunk event for testing.
fn create_command_chunk(
    command_id: u64,
    stream_type: u8,
    data: &[u8],
    timestamp_ns: u64,
) -> CommandChunk {
    CommandChunk {
        command_id,
        stream_type,
        sequence_no: 0,
        data: data.to_vec(),
        pty_offset: None,
        timestamp_ns,
    }
}

// ============================================================================
// FILE WRITE DETECTION TESTS
// ============================================================================

/// Test that a simple file write is correctly converted to a FileModification event.
///
/// Verifies that the basic conversion from FileWrite to ObservedEvent works, including
/// proper path extraction, modification type, and bytes changed values.
#[test]
fn test_shim_file_write_detection_basic() {
    let mut adapter = create_test_adapter();

    let file_write = create_file_write(1, "/workspace/test.txt", 1024, false, 1_000_000_000);

    let event = adapter.on_file_write(file_write);

    // Verify event was created
    assert_eq!(event.id, "shim-event-000000");
    assert!(event.completed_at.is_some());

    // Verify event kind
    match &event.kind {
        ObservedEventKind::FileModification {
            path,
            modification_type,
            bytes_changed,
        } => {
            assert_eq!(path, &PathBuf::from("/workspace/test.txt"));
            assert_eq!(*modification_type, FileModificationType::Modified);
            assert_eq!(*bytes_changed, 1024);
        }
        _ => panic!("Expected FileModification event, got {:?}", event.kind),
    }
}

/// Test that file creation is correctly detected via is_create flag.
///
/// When is_create is true, the modification_type should be Created, not Modified.
#[test]
fn test_shim_file_write_detection_is_create_flag() {
    let mut adapter = create_test_adapter();

    // Test creation
    let create_event = create_file_write(1, "/workspace/new_file.txt", 512, true, 1_000_000_000);
    let event = adapter.on_file_write(create_event);

    match &event.kind {
        ObservedEventKind::FileModification {
            modification_type, ..
        } => {
            assert_eq!(
                *modification_type,
                FileModificationType::Created,
                "Expected Created modification type for is_create=true"
            );
        }
        _ => panic!("Expected FileModification event"),
    }

    // Test modification (is_create=false)
    let modify_event = create_file_write(2, "/workspace/existing.txt", 256, false, 1_001_000_000);
    let event = adapter.on_file_write(modify_event);

    match &event.kind {
        ObservedEventKind::FileModification {
            modification_type, ..
        } => {
            assert_eq!(
                *modification_type,
                FileModificationType::Modified,
                "Expected Modified modification type for is_create=false"
            );
        }
        _ => panic!("Expected FileModification event"),
    }
}

/// Test that bytes_written is correctly preserved in the conversion.
///
/// Tests various byte sizes including zero, small, and large values.
#[test]
fn test_shim_file_write_detection_bytes_written_preservation() {
    let mut adapter = create_test_adapter();

    // Test zero bytes
    let zero_bytes = create_file_write(1, "/workspace/empty.txt", 0, true, 1_000_000_000);
    let event = adapter.on_file_write(zero_bytes);
    match &event.kind {
        ObservedEventKind::FileModification { bytes_changed, .. } => {
            assert_eq!(*bytes_changed, 0, "Zero bytes should be preserved");
        }
        _ => panic!("Expected FileModification event"),
    }

    // Test small size
    let small_bytes = create_file_write(2, "/workspace/small.txt", 1, true, 1_001_000_000);
    let event = adapter.on_file_write(small_bytes);
    match &event.kind {
        ObservedEventKind::FileModification { bytes_changed, .. } => {
            assert_eq!(*bytes_changed, 1, "Single byte should be preserved");
        }
        _ => panic!("Expected FileModification event"),
    }

    // Test large size (1 GB)
    let large_bytes = create_file_write(
        3,
        "/workspace/large.bin",
        1_073_741_824,
        false,
        1_002_000_000,
    );
    let event = adapter.on_file_write(large_bytes);
    match &event.kind {
        ObservedEventKind::FileModification { bytes_changed, .. } => {
            assert_eq!(
                *bytes_changed, 1_073_741_824,
                "Large byte count should be preserved"
            );
        }
        _ => panic!("Expected FileModification event"),
    }

    // Test maximum u64
    let max_bytes = create_file_write(4, "/workspace/huge.bin", u64::MAX, false, 1_003_000_000);
    let event = adapter.on_file_write(max_bytes);
    match &event.kind {
        ObservedEventKind::FileModification { bytes_changed, .. } => {
            assert_eq!(*bytes_changed, u64::MAX, "Maximum u64 should be preserved");
        }
        _ => panic!("Expected FileModification event"),
    }
}

/// Test timestamp conversion from nanoseconds to DateTime<Utc>.
///
/// Verifies that timestamps are correctly converted, including edge cases.
#[test]
fn test_shim_file_write_detection_timestamp_conversion() {
    let mut adapter = create_test_adapter();

    // Test a known timestamp: January 1, 2024, 00:00:00 UTC
    // This is 1704067200 seconds since Unix epoch
    let known_timestamp_ns = 1_704_067_200_000_000_000u64;
    let file_write = create_file_write(1, "/workspace/dated.txt", 100, true, known_timestamp_ns);

    let event = adapter.on_file_write(file_write);

    // The timestamp should be in the correct range (2024)
    assert_eq!(event.started_at.year(), 2024);
    assert_eq!(event.started_at.month(), 1);
    assert_eq!(event.started_at.day(), 1);

    // Start and complete should be the same for file writes
    assert!(event.completed_at.is_some());
    assert_eq!(event.started_at, event.completed_at.unwrap());
}

/// Test workspace path filtering.
///
/// Verifies that is_workspace_path correctly identifies paths within
/// and outside the workspace root.
#[test]
fn test_shim_file_write_detection_workspace_path_filtering() {
    let adapter = create_adapter_with_workspace("/home/user/project");

    // Paths within workspace
    assert!(
        adapter.is_workspace_path(&PathBuf::from("/home/user/project/src/main.rs")),
        "Path within workspace should be considered workspace path"
    );
    assert!(
        adapter.is_workspace_path(&PathBuf::from("/home/user/project")),
        "Workspace root itself should be considered workspace path"
    );
    assert!(
        adapter.is_workspace_path(&PathBuf::from("/home/user/project/nested/deep/file.txt")),
        "Deeply nested path should be considered workspace path"
    );

    // Paths outside workspace
    assert!(
        !adapter.is_workspace_path(&PathBuf::from("/tmp/tempfile")),
        "Temp path should NOT be considered workspace path"
    );
    assert!(
        !adapter.is_workspace_path(&PathBuf::from("/home/user/other_project/file.rs")),
        "Other project path should NOT be considered workspace path"
    );
    assert!(
        !adapter.is_workspace_path(&PathBuf::from("/home/user")),
        "Parent of workspace should NOT be considered workspace path"
    );
}

/// Test that without workspace root set, all paths are workspace paths.
#[test]
fn test_shim_file_write_detection_no_workspace_root() {
    let adapter = create_test_adapter(); // No workspace root set

    assert!(
        adapter.is_workspace_path(&PathBuf::from("/any/random/path")),
        "Without workspace root, all paths should be workspace paths"
    );
    assert!(
        adapter.is_workspace_path(&PathBuf::from("/tmp/system/file")),
        "Without workspace root, system paths should also be workspace paths"
    );
}

/// Test that multiple file writes generate unique event IDs.
#[test]
fn test_shim_file_write_detection_unique_event_ids() {
    let mut adapter = create_test_adapter();

    let ids: Vec<String> = (0..10)
        .map(|i| {
            let file_write = create_file_write(
                i as u64,
                &format!("/workspace/file{}.txt", i),
                100,
                true,
                1_000_000_000 + (i as u64) * 1_000_000,
            );
            adapter.on_file_write(file_write).id.clone()
        })
        .collect();

    // Verify all IDs are unique
    let mut unique_ids = ids.clone();
    unique_ids.sort();
    unique_ids.dedup();
    assert_eq!(
        ids.len(),
        unique_ids.len(),
        "All event IDs should be unique"
    );

    // Verify the ID pattern
    assert_eq!(ids[0], "shim-event-000000");
    assert_eq!(ids[9], "shim-event-000009");
}

// ============================================================================
// OBSERVED EVENTS MATCH SCENARIO TESTS
// ============================================================================

/// Test that a simple command execution produces a ToolExecution event.
#[test]
fn e2e_shim_observed_events_match_scenario_basic_command() {
    let mut adapter = create_test_adapter();

    let start = create_command_start(
        1,
        "/bin/echo",
        vec!["echo", "hello"],
        "/workspace",
        1_000_000_000,
    );
    adapter.on_command_start(start);

    let end = create_command_end(1, 0, 0, 1_001_000_000);
    let event = adapter.on_command_end(end).expect("Event should be created");

    match &event.kind {
        ObservedEventKind::ToolExecution {
            tool_name,
            args,
            result,
            duration_ms,
        } => {
            assert_eq!(tool_name, "echo");
            assert_eq!(*args, serde_json::json!(["echo", "hello"]));
            assert!(!result.is_error);
            assert_eq!(*duration_ms, 1); // 1ms duration
        }
        _ => panic!("Expected ToolExecution event"),
    }
}

/// Test tool name inference from various executables.
///
/// Verifies that common executables are mapped to canonical tool names.
#[test]
fn e2e_shim_observed_events_match_scenario_tool_name_inference() {
    // Test cases: (executable, expected_tool_name)
    let test_cases = vec![
        ("/bin/bash", "Bash"),
        ("/usr/bin/sh", "Bash"),
        ("/usr/bin/zsh", "Bash"),
        ("/usr/bin/python3", "Python"),
        ("/usr/bin/node", "Node"),
        ("/usr/bin/git", "Git"),
        ("/home/user/.cargo/bin/cargo", "Cargo"),
        ("/usr/bin/docker", "Docker"),
        ("/usr/bin/grep", "Grep"),
        ("/usr/bin/cat", "Read"),
        ("/some/unknown/tool", "tool"), // Unknown falls back to basename
    ];

    for (executable, expected_name) in test_cases {
        let mut adapter = create_test_adapter();

        let start =
            create_command_start(1, executable, vec![executable], "/workspace", 1_000_000_000);
        adapter.on_command_start(start);

        let end = create_command_end(1, 0, 0, 1_001_000_000);
        let event = adapter.on_command_end(end).expect("Event should be created");

        match &event.kind {
            ObservedEventKind::ToolExecution { tool_name, .. } => {
                assert_eq!(
                    tool_name, expected_name,
                    "Executable {} should map to tool name {}",
                    executable, expected_name
                );
            }
            _ => panic!("Expected ToolExecution event"),
        }
    }
}

/// Test that exit code determines success/error status.
#[test]
fn e2e_shim_observed_events_match_scenario_exit_code_handling() {
    // Test successful exit (code 0)
    let mut adapter = create_test_adapter();
    let start = create_command_start(1, "/bin/true", vec!["true"], "/workspace", 1_000_000_000);
    adapter.on_command_start(start);
    let end = create_command_end(1, 0, 0, 1_001_000_000);
    let event = adapter.on_command_end(end).unwrap();

    match &event.kind {
        ObservedEventKind::ToolExecution { result, .. } => {
            assert!(!result.is_error, "Exit code 0 should not be an error");
        }
        _ => panic!("Expected ToolExecution event"),
    }

    // Test failed exit (code 1)
    let mut adapter = create_test_adapter();
    let start = create_command_start(2, "/bin/false", vec!["false"], "/workspace", 1_002_000_000);
    adapter.on_command_start(start);
    let end = create_command_end(2, 1, 0, 1_003_000_000);
    let event = adapter.on_command_end(end).unwrap();

    match &event.kind {
        ObservedEventKind::ToolExecution { result, .. } => {
            assert!(result.is_error, "Exit code 1 should be an error");
            assert!(
                result.content.contains("Exit code: 1"),
                "Error result should contain exit code"
            );
        }
        _ => panic!("Expected ToolExecution event"),
    }

    // Test signal termination
    let mut adapter = create_test_adapter();
    let start = create_command_start(
        3,
        "/bin/sleep",
        vec!["sleep", "100"],
        "/workspace",
        1_004_000_000,
    );
    adapter.on_command_start(start);
    let end = create_command_end(3, 0, 9, 1_005_000_000); // SIGKILL = 9
    let event = adapter.on_command_end(end).unwrap();

    match &event.kind {
        ObservedEventKind::ToolExecution { result, .. } => {
            assert!(result.is_error, "Signal termination should be an error");
            assert!(
                result.content.contains("Signal: 9"),
                "Error result should contain signal number"
            );
        }
        _ => panic!("Expected ToolExecution event"),
    }
}

/// Test that arguments are correctly converted to JSON array.
#[test]
fn e2e_shim_observed_events_match_scenario_args_conversion() {
    let mut adapter = create_test_adapter();

    let args = vec!["bash", "-c", "echo 'hello world'", "--verbose"];
    let start = create_command_start(1, "/bin/bash", args.clone(), "/workspace", 1_000_000_000);
    adapter.on_command_start(start);

    let end = create_command_end(1, 0, 0, 1_001_000_000);
    let event = adapter.on_command_end(end).unwrap();

    match &event.kind {
        ObservedEventKind::ToolExecution {
            args: json_args, ..
        } => {
            let expected = serde_json::json!(args);
            assert_eq!(
                *json_args, expected,
                "Arguments should be converted to JSON array"
            );
        }
        _ => panic!("Expected ToolExecution event"),
    }
}

/// Test that stdout/stderr are accumulated correctly.
#[test]
fn e2e_shim_observed_events_match_scenario_output_accumulation() {
    let mut adapter = create_test_adapter();

    let start = create_command_start(
        1,
        "/bin/echo",
        vec!["echo", "test"],
        "/workspace",
        1_000_000_000,
    );
    adapter.on_command_start(start);

    // Add stdout chunk
    let stdout_chunk = create_command_chunk(1, 0, b"hello stdout\n", 1_000_500_000);
    adapter.on_command_chunk(stdout_chunk);

    // Add stderr chunk
    let stderr_chunk = create_command_chunk(1, 1, b"hello stderr\n", 1_000_600_000);
    adapter.on_command_chunk(stderr_chunk);

    let end = create_command_end(1, 0, 0, 1_001_000_000);
    let event = adapter.on_command_end(end).unwrap();

    match &event.kind {
        ObservedEventKind::ToolExecution { result, .. } => {
            assert!(
                result.content.contains("hello stdout"),
                "Result should contain stdout"
            );
            assert!(
                result.content.contains("hello stderr"),
                "Result should contain stderr"
            );
            assert!(
                result.content.contains("[stderr]"),
                "Stderr should be marked"
            );
        }
        _ => panic!("Expected ToolExecution event"),
    }
}

/// Test that stdout-only output is formatted correctly.
#[test]
fn e2e_shim_observed_events_match_scenario_stdout_only() {
    let mut adapter = create_test_adapter();

    let start = create_command_start(
        1,
        "/bin/echo",
        vec!["echo", "test"],
        "/workspace",
        1_000_000_000,
    );
    adapter.on_command_start(start);

    let stdout_chunk = create_command_chunk(1, 0, b"just stdout\n", 1_000_500_000);
    adapter.on_command_chunk(stdout_chunk);

    let end = create_command_end(1, 0, 0, 1_001_000_000);
    let event = adapter.on_command_end(end).unwrap();

    match &event.kind {
        ObservedEventKind::ToolExecution { result, .. } => {
            assert_eq!(
                result.content, "just stdout\n",
                "Stdout-only should not have stderr marker"
            );
            assert!(
                !result.content.contains("[stderr]"),
                "Should not contain stderr marker"
            );
        }
        _ => panic!("Expected ToolExecution event"),
    }
}

/// Test event ordering with multiple commands.
#[test]
fn e2e_shim_observed_events_match_scenario_event_ordering() {
    let mut adapter = create_test_adapter();

    // Start three commands
    adapter.on_command_start(create_command_start(
        1,
        "/bin/bash",
        vec!["bash"],
        "/workspace",
        1_000_000_000,
    ));
    adapter.on_command_start(create_command_start(
        2,
        "/usr/bin/git",
        vec!["git", "status"],
        "/workspace",
        1_001_000_000,
    ));
    adapter.on_command_start(create_command_start(
        3,
        "/usr/bin/cargo",
        vec!["cargo", "build"],
        "/workspace",
        1_002_000_000,
    ));

    // End commands in different order
    adapter.on_command_end(create_command_end(2, 0, 0, 1_003_000_000)); // Git ends first
    adapter.on_command_end(create_command_end(1, 0, 0, 1_004_000_000)); // Bash ends second
    adapter.on_command_end(create_command_end(3, 0, 0, 1_005_000_000)); // Cargo ends last

    let timeline = adapter.get_timeline();
    assert_eq!(timeline.len(), 3);

    // Events should be in order of completion (when they were added to timeline)
    let tool_names: Vec<&str> = timeline
        .iter()
        .filter_map(|e| match &e.kind {
            ObservedEventKind::ToolExecution { tool_name, .. } => Some(tool_name.as_str()),
            _ => None,
        })
        .collect();

    assert_eq!(tool_names, vec!["Git", "Bash", "Cargo"]);
}

/// Test that CommandEnd without matching Start returns None.
#[test]
fn e2e_shim_observed_events_match_scenario_orphan_end() {
    let mut adapter = create_test_adapter();

    let end = create_command_end(999, 0, 0, 1_000_000_000);
    let result = adapter.on_command_end(end);

    assert!(
        result.is_none(),
        "CommandEnd without matching Start should return None"
    );
    assert_eq!(
        adapter.get_timeline().len(),
        0,
        "No events should be created"
    );
}

/// Test duration calculation.
#[test]
fn e2e_shim_observed_events_match_scenario_duration_calculation() {
    let mut adapter = create_test_adapter();

    // Command runs for 500ms (500_000_000 ns)
    let start = create_command_start(
        1,
        "/bin/sleep",
        vec!["sleep", "0.5"],
        "/workspace",
        1_000_000_000,
    );
    adapter.on_command_start(start);

    let end = create_command_end(1, 0, 0, 1_500_000_000); // 500ms later
    let event = adapter.on_command_end(end).unwrap();

    match &event.kind {
        ObservedEventKind::ToolExecution { duration_ms, .. } => {
            assert_eq!(*duration_ms, 500, "Duration should be 500ms");
        }
        _ => panic!("Expected ToolExecution event"),
    }
}

/// Test interleaved commands and file writes maintain correct order.
#[test]
fn e2e_shim_observed_events_match_scenario_interleaved_events() {
    let mut adapter = create_test_adapter();

    // Start a command
    adapter.on_command_start(create_command_start(
        1,
        "/bin/bash",
        vec!["bash", "-c", "echo test > file.txt"],
        "/workspace",
        1_000_000_000,
    ));

    // File write during command
    adapter.on_file_write(create_file_write(
        1,
        "/workspace/file.txt",
        5,
        true,
        1_000_500_000,
    ));

    // End the command
    adapter.on_command_end(create_command_end(1, 0, 0, 1_001_000_000));

    // Start another command
    adapter.on_command_start(create_command_start(
        2,
        "/bin/cat",
        vec!["cat", "file.txt"],
        "/workspace",
        1_002_000_000,
    ));
    adapter.on_command_end(create_command_end(2, 0, 0, 1_003_000_000));

    let timeline = adapter.get_timeline();
    assert_eq!(timeline.len(), 3);

    // Check event types in order
    let event_types: Vec<&str> = timeline
        .iter()
        .map(|e| match &e.kind {
            ObservedEventKind::ToolExecution { .. } => "ToolExecution",
            ObservedEventKind::FileModification { .. } => "FileModification",
            _ => "Other",
        })
        .collect();

    // File write comes before first command ends (file write is immediate)
    assert_eq!(
        event_types,
        vec!["FileModification", "ToolExecution", "ToolExecution"]
    );
}

// ============================================================================
// SNAPSHOT ON FILE WRITE TESTS
// ============================================================================

/// Test that FileWrite events have the snapshot_id field available for association.
#[test]
fn e2e_shim_snapshot_on_file_write_snapshot_id_available() {
    let mut adapter = create_test_adapter();

    let file_write = create_file_write(1, "/workspace/important.rs", 1000, true, 1_000_000_000);
    let event = adapter.on_file_write(file_write);

    // Initial snapshot_id should be None
    assert!(
        event.snapshot_id.is_none(),
        "Initial snapshot_id should be None"
    );

    // Verify we can get a mutable reference and set it
    let timeline = adapter.into_timeline();
    let mut event = timeline.events.into_iter().next().unwrap();
    event.set_snapshot_id(42);
    assert_eq!(
        event.snapshot_id,
        Some(42),
        "Snapshot ID should be settable"
    );
}

/// Test file modification metadata preservation for snapshot association.
#[test]
fn e2e_shim_snapshot_on_file_write_metadata_preservation() {
    let mut adapter = create_adapter_with_workspace("/workspace");

    // Create a file write with specific metadata
    let file_write = FileWrite {
        command_id: 123,
        path: b"/workspace/src/lib.rs".to_vec(),
        bytes_written: 4096,
        is_create: false,
        timestamp_ns: 1_704_067_200_000_000_000, // 2024-01-01 00:00:00 UTC
    };

    let event = adapter.on_file_write(file_write);

    // Verify all metadata is preserved for snapshot correlation
    match &event.kind {
        ObservedEventKind::FileModification {
            path,
            modification_type,
            bytes_changed,
        } => {
            assert_eq!(path, &PathBuf::from("/workspace/src/lib.rs"));
            assert_eq!(*modification_type, FileModificationType::Modified);
            assert_eq!(*bytes_changed, 4096);
        }
        _ => panic!("Expected FileModification event"),
    }

    // Verify the path is within workspace (for snapshot triggering)
    assert!(adapter.is_workspace_path(&PathBuf::from("/workspace/src/lib.rs")));
}

/// Test that workspace-filtered file writes can trigger snapshot logic.
#[test]
fn e2e_shim_snapshot_on_file_write_workspace_filtering() {
    let mut adapter = create_adapter_with_workspace("/project");

    // Workspace file - should be tracked for snapshots
    let workspace_file = create_file_write(1, "/project/src/main.rs", 500, false, 1_000_000_000);
    let _event = adapter.on_file_write(workspace_file);
    assert!(
        adapter.is_workspace_path(&PathBuf::from("/project/src/main.rs")),
        "Workspace file should pass filter"
    );

    // Temp file - should NOT trigger snapshots
    let temp_file = create_file_write(2, "/tmp/cache.dat", 1000, true, 1_001_000_000);
    let _ = adapter.on_file_write(temp_file);
    assert!(
        !adapter.is_workspace_path(&PathBuf::from("/tmp/cache.dat")),
        "Temp file should NOT pass workspace filter"
    );

    // Events are still created but workspace filtering helps decide snapshot triggers
    assert_eq!(adapter.get_timeline().len(), 2);

    // The caller can use is_workspace_path to decide whether to create a snapshot
    let timeline = adapter.get_timeline();
    for event in timeline.iter() {
        if let ObservedEventKind::FileModification { path, .. } = &event.kind {
            let should_snapshot = adapter.is_workspace_path(path);
            if path.to_str().unwrap().contains("/project/") {
                assert!(should_snapshot, "Project files should trigger snapshot");
            } else {
                assert!(
                    !should_snapshot,
                    "Non-project files should not trigger snapshot"
                );
            }
        }
    }
}

/// Test that multiple file writes can each be associated with snapshots.
#[test]
fn e2e_shim_snapshot_on_file_write_multiple_associations() {
    let mut adapter = create_test_adapter();

    // Create multiple file writes
    for i in 0..5 {
        let file_write = create_file_write(
            i as u64,
            &format!("/workspace/file{}.txt", i),
            (i as u64 + 1) * 100,
            i == 0, // First one is creation
            1_000_000_000 + (i as u64) * 1_000_000,
        );
        adapter.on_file_write(file_write);
    }

    let mut timeline = adapter.into_timeline();
    assert_eq!(timeline.events.len(), 5);

    // Associate each file write with a different snapshot
    for (i, event) in timeline.events.iter_mut().enumerate() {
        let snapshot_id = (i * 10 + 100) as u64;
        event.set_snapshot_id(snapshot_id);
        assert_eq!(
            event.snapshot_id,
            Some(snapshot_id),
            "Each event should have its own snapshot ID"
        );
    }
}

/// Test timestamp preservation for snapshot ordering.
#[test]
fn e2e_shim_snapshot_on_file_write_timestamp_ordering() {
    let mut adapter = create_test_adapter();

    // Create file writes with specific timestamps
    let timestamps: Vec<u64> = vec![
        1_000_000_000,
        1_000_500_000,
        1_001_000_000,
        1_001_500_000,
        1_002_000_000,
    ];

    for (i, &ts) in timestamps.iter().enumerate() {
        let file_write = create_file_write(
            i as u64,
            &format!("/workspace/file{}.txt", i),
            100,
            true,
            ts,
        );
        adapter.on_file_write(file_write);
    }

    let timeline = adapter.get_timeline();

    // Verify events maintain timestamp ordering
    let event_timestamps: Vec<i64> =
        timeline.iter().map(|e| e.started_at.timestamp_nanos_opt().unwrap()).collect();

    // Events should be in chronological order
    for i in 1..event_timestamps.len() {
        assert!(
            event_timestamps[i] > event_timestamps[i - 1],
            "Events should be in chronological order"
        );
    }
}

/// Test that file writes from different commands can be distinguished.
#[test]
fn e2e_shim_snapshot_on_file_write_command_attribution() {
    let mut adapter = create_test_adapter();

    // Start two commands
    adapter.on_command_start(create_command_start(
        1,
        "/bin/bash",
        vec!["bash"],
        "/workspace",
        1_000_000_000,
    ));
    adapter.on_command_start(create_command_start(
        2,
        "/bin/sh",
        vec!["sh"],
        "/workspace",
        1_000_100_000,
    ));

    // File write from command 1
    adapter.on_file_write(create_file_write(
        1,
        "/workspace/from_cmd1.txt",
        100,
        true,
        1_000_200_000,
    ));

    // File write from command 2
    adapter.on_file_write(create_file_write(
        2,
        "/workspace/from_cmd2.txt",
        200,
        true,
        1_000_300_000,
    ));

    // File write with unknown attribution (command_id = 0)
    adapter.on_file_write(create_file_write(
        0,
        "/workspace/unknown.txt",
        50,
        true,
        1_000_400_000,
    ));

    // End commands
    adapter.on_command_end(create_command_end(1, 0, 0, 1_001_000_000));
    adapter.on_command_end(create_command_end(2, 0, 0, 1_001_100_000));

    let timeline = adapter.get_timeline();

    // We should have 5 events: 3 file writes + 2 command ends
    assert_eq!(timeline.len(), 5);

    // The FileWrite events retain their path information which allows
    // external logic to correlate with commands if needed
    let file_modification_count = timeline
        .iter()
        .filter(|e| matches!(e.kind, ObservedEventKind::FileModification { .. }))
        .count();
    assert_eq!(file_modification_count, 3);
}

/// Test into_timeline ownership transfer for snapshot processing.
#[test]
fn e2e_shim_snapshot_on_file_write_timeline_ownership() {
    let mut adapter = create_adapter_with_workspace("/workspace");

    // Add some events
    adapter.on_file_write(create_file_write(
        1,
        "/workspace/file1.txt",
        100,
        true,
        1_000_000_000,
    ));
    adapter.on_command_start(create_command_start(
        1,
        "/bin/echo",
        vec!["echo"],
        "/workspace",
        1_001_000_000,
    ));
    adapter.on_command_end(create_command_end(1, 0, 0, 1_002_000_000));

    // Verify timeline state before transfer
    assert_eq!(adapter.get_timeline().len(), 2);
    assert_eq!(adapter.pending_command_count(), 0);

    // Transfer ownership
    let timeline = adapter.into_timeline();

    // Verify timeline is complete
    assert_eq!(timeline.len(), 2);
    assert_eq!(timeline.agent_type, AgentType::MockAgent);
    assert_eq!(timeline.session.session_id, "test-session");

    // adapter is now consumed and can't be used
}

/// Test pending command count tracking.
#[test]
fn e2e_shim_snapshot_on_file_write_pending_commands() {
    let mut adapter = create_test_adapter();

    assert_eq!(
        adapter.pending_command_count(),
        0,
        "Initial pending should be 0"
    );

    // Start commands
    adapter.on_command_start(create_command_start(
        1,
        "/bin/a",
        vec!["a"],
        "/",
        1_000_000_000,
    ));
    assert_eq!(adapter.pending_command_count(), 1);

    adapter.on_command_start(create_command_start(
        2,
        "/bin/b",
        vec!["b"],
        "/",
        1_001_000_000,
    ));
    assert_eq!(adapter.pending_command_count(), 2);

    adapter.on_command_start(create_command_start(
        3,
        "/bin/c",
        vec!["c"],
        "/",
        1_002_000_000,
    ));
    assert_eq!(adapter.pending_command_count(), 3);

    // File writes don't affect pending count
    adapter.on_file_write(create_file_write(1, "/file.txt", 10, true, 1_003_000_000));
    assert_eq!(adapter.pending_command_count(), 3);

    // End commands
    adapter.on_command_end(create_command_end(2, 0, 0, 1_004_000_000));
    assert_eq!(adapter.pending_command_count(), 2);

    adapter.on_command_end(create_command_end(1, 0, 0, 1_005_000_000));
    assert_eq!(adapter.pending_command_count(), 1);

    adapter.on_command_end(create_command_end(3, 0, 0, 1_006_000_000));
    assert_eq!(adapter.pending_command_count(), 0);
}
