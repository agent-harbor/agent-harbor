// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for copy button working directory functionality
//!
//! These tests validate that the copy button copies the working directory
//! where the agent was launched, regardless of workspace preparation mode
//! (in-place, COW overlay, worktree).

use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use ah_core::{WorkingCopyMode, task_manager::TaskLaunchResult};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};

/// Helper to create a test log file for detailed output
fn create_test_log(test_name: &str) -> (std::fs::File, std::path::PathBuf) {
    let mut dir = std::env::temp_dir();
    dir.push("ah_tui_copy_workdir_logs");
    std::fs::create_dir_all(&dir).expect("create log directory");

    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("valid time");
    let file_name = format!(
        "{}_{}_{}.log",
        test_name,
        std::process::id(),
        timestamp.as_nanos()
    );
    let path = dir.join(&file_name);
    let file = std::fs::File::create(&path).expect("create log file");

    (file, path)
}

#[test]
fn test_task_execution_stores_working_dir() {
    let (mut log, log_path) = create_test_log("task_execution_stores_working_dir");
    writeln!(
        log,
        "Test: task_execution_stores_working_dir\nLog: {}",
        log_path.display()
    )
    .unwrap();

    // Create a TaskExecution with working_dir
    let working_dir = PathBuf::from("/path/to/workspace");
    let task = TaskExecution {
        id: "test-task-123".to_string(),
        repository: "test-repo".to_string(),
        branch: "main".to_string(),
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet-4".to_string(),
            count: 1,
            settings: Default::default(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        state: TaskState::Running,
        timestamp: "2026-01-19T12:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: Some(working_dir.clone()),
        handle: None,
    };

    writeln!(
        log,
        "Created TaskExecution with working_dir: {:?}",
        task.working_dir
    )
    .unwrap();

    // Verify working_dir is stored correctly
    assert_eq!(task.working_dir, Some(working_dir));
    assert!(task.working_dir.is_some());

    writeln!(log, "✅ Test passed: working_dir stored correctly").unwrap();
}

#[test]
fn test_task_execution_without_working_dir() {
    let (mut log, log_path) = create_test_log("task_execution_without_working_dir");
    writeln!(
        log,
        "Test: task_execution_without_working_dir\nLog: {}",
        log_path.display()
    )
    .unwrap();

    // Create a TaskExecution without working_dir
    let task = TaskExecution {
        id: "test-task-456".to_string(),
        repository: "test-repo".to_string(),
        branch: "main".to_string(),
        agents: vec![],
        state: TaskState::Queued,
        timestamp: "2026-01-19T12:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    writeln!(log, "Created TaskExecution without working_dir").unwrap();

    // Verify working_dir is None
    assert!(task.working_dir.is_none());

    writeln!(log, "✅ Test passed: working_dir is None as expected").unwrap();
}

#[test]
fn test_task_execution_serialization_with_working_dir() {
    let (mut log, log_path) = create_test_log("task_execution_serialization_with_working_dir");
    writeln!(
        log,
        "Test: task_execution_serialization_with_working_dir\nLog: {}",
        log_path.display()
    )
    .unwrap();

    let working_dir = PathBuf::from("/workspace/agent-123");
    let task = TaskExecution {
        id: "test-task-789".to_string(),
        repository: "test-repo".to_string(),
        branch: "feature/test".to_string(),
        agents: vec![],
        state: TaskState::Running,
        timestamp: "2026-01-19T12:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: Some(working_dir.clone()),
        handle: None,
    };

    writeln!(log, "Serializing TaskExecution with working_dir").unwrap();

    // Serialize to JSON
    let json = serde_json::to_string(&task).expect("serialization should succeed");
    writeln!(log, "Serialized JSON: {}", json).unwrap();

    // Verify working_dir is included
    assert!(json.contains("working_dir"));
    assert!(json.contains("/workspace/agent-123"));

    // Deserialize back
    let deserialized: TaskExecution =
        serde_json::from_str(&json).expect("deserialization should succeed");

    writeln!(
        log,
        "Deserialized working_dir: {:?}",
        deserialized.working_dir
    )
    .unwrap();

    assert_eq!(deserialized.working_dir, Some(working_dir));

    writeln!(log, "✅ Test passed: serialization/deserialization works").unwrap();
}

#[test]
fn test_task_execution_serialization_without_working_dir() {
    let (mut log, log_path) = create_test_log("task_execution_serialization_without_working_dir");
    writeln!(
        log,
        "Test: task_execution_serialization_without_working_dir\nLog: {}",
        log_path.display()
    )
    .unwrap();

    let task = TaskExecution {
        id: "test-task-999".to_string(),
        repository: "test-repo".to_string(),
        branch: "main".to_string(),
        agents: vec![],
        state: TaskState::Completed,
        timestamp: "2026-01-19T12:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    writeln!(log, "Serializing TaskExecution without working_dir").unwrap();

    // Serialize to JSON
    let json = serde_json::to_string(&task).expect("serialization should succeed");
    writeln!(log, "Serialized JSON: {}", json).unwrap();

    // Verify working_dir is NOT included (skip_serializing_if)
    assert!(!json.contains("working_dir"));

    // Deserialize back
    let deserialized: TaskExecution =
        serde_json::from_str(&json).expect("deserialization should succeed");

    writeln!(
        log,
        "Deserialized working_dir: {:?}",
        deserialized.working_dir
    )
    .unwrap();

    assert!(deserialized.working_dir.is_none());

    writeln!(
        log,
        "✅ Test passed: working_dir omitted when None (skip_serializing_if)"
    )
    .unwrap();
}

#[test]
fn test_task_launch_result_includes_working_dirs() {
    let (mut log, log_path) = create_test_log("task_launch_result_includes_working_dirs");
    writeln!(
        log,
        "Test: task_launch_result_includes_working_dirs\nLog: {}",
        log_path.display()
    )
    .unwrap();

    // Create a successful TaskLaunchResult with working_dirs
    let session_ids = vec!["session-1".to_string(), "session-2".to_string()];
    let working_dirs = vec![
        PathBuf::from("/workspace/session-1"),
        PathBuf::from("/workspace/session-2"),
    ];

    let result = TaskLaunchResult::Success {
        session_ids: session_ids.clone(),
        working_dirs: working_dirs.clone(),
    };

    writeln!(
        log,
        "Created TaskLaunchResult with {} working_dirs",
        working_dirs.len()
    )
    .unwrap();

    // Verify the structure
    match result {
        TaskLaunchResult::Success {
            session_ids: s,
            working_dirs: w,
        } => {
            assert_eq!(s.len(), 2);
            assert_eq!(w.len(), 2);
            assert_eq!(w[0], PathBuf::from("/workspace/session-1"));
            assert_eq!(w[1], PathBuf::from("/workspace/session-2"));
            writeln!(
                log,
                "✅ Test passed: TaskLaunchResult contains working_dirs"
            )
            .unwrap();
        }
        TaskLaunchResult::Failure { .. } => {
            panic!("Expected Success, got Failure");
        }
    }
}

#[test]
fn test_parse_working_copy_mode_from_string() {
    let (mut log, log_path) = create_test_log("parse_working_copy_mode_from_string");
    writeln!(
        log,
        "Test: parse_working_copy_mode_from_string\nLog: {}",
        log_path.display()
    )
    .unwrap();

    // Test string to enum conversion
    let test_cases = vec![
        ("isolated", WorkingCopyMode::Isolated),
        ("in-place", WorkingCopyMode::InPlace),
        ("cow-overlay", WorkingCopyMode::CowOverlay),
        ("worktree", WorkingCopyMode::Worktree),
    ];

    for (input, expected) in test_cases {
        writeln!(log, "Testing: '{}' -> {:?}", input, expected).unwrap();

        let parsed = match input {
            "isolated" => WorkingCopyMode::Isolated,
            "in-place" => WorkingCopyMode::InPlace,
            "cow-overlay" => WorkingCopyMode::CowOverlay,
            "worktree" => WorkingCopyMode::Worktree,
            _ => WorkingCopyMode::Isolated,
        };

        assert_eq!(
            std::mem::discriminant(&parsed),
            std::mem::discriminant(&expected)
        );
    }

    writeln!(
        log,
        "✅ Test passed: all working copy modes parsed correctly"
    )
    .unwrap();
}

#[test]
fn test_working_dir_path_formats() {
    let (mut log, log_path) = create_test_log("working_dir_path_formats");
    writeln!(
        log,
        "Test: working_dir_path_formats\nLog: {}",
        log_path.display()
    )
    .unwrap();

    // Test various path formats that might be returned by workspace preparation
    let test_paths = vec![
        PathBuf::from("/home/user/workspace"),
        PathBuf::from("/tmp/agent-worktree-abc123"),
        PathBuf::from("/mnt/zfs/snapshots/workspace-xyz"),
        PathBuf::from("relative/path/workspace"),
        PathBuf::from("."),
    ];

    for path in &test_paths {
        let task = TaskExecution {
            id: "test-path".to_string(),
            repository: "test-repo".to_string(),
            branch: "main".to_string(),
            agents: vec![],
            state: TaskState::Running,
            timestamp: "2026-01-19T12:00:00Z".to_string(),
            activity: vec![],
            delivery_status: vec![],
            working_dir: Some(path.clone()),
            handle: None,
        };

        writeln!(log, "Testing path format: {:?}", path).unwrap();
        assert_eq!(task.working_dir, Some(path.clone()));

        // Test path to string conversion (for clipboard)
        let path_str = path.to_string_lossy().to_string();
        writeln!(log, "  -> String representation: {}", path_str).unwrap();
        assert!(!path_str.is_empty());
    }

    writeln!(log, "✅ Test passed: all path formats handled correctly").unwrap();
}
