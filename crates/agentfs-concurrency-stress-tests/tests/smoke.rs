// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Smoke tests for the concurrency stress test infrastructure.
//!
//! These tests verify that the basic test infrastructure compiles and works
//! without requiring a running AgentFS daemon.

use agentfs_concurrency_stress_tests::{
    ExpectedState, FileState, FsOperation, StressTestConfig, StressTestResult, WorkerResult,
};
use std::path::PathBuf;
use std::time::Duration;

#[test]
fn test_stress_config_default() {
    let config = StressTestConfig::default();
    assert_eq!(config.num_workers, 4);
    assert_eq!(config.num_branches, 1);
    assert_eq!(config.ops_per_worker, 100);
    assert!(config.validate().is_ok());
}

#[test]
fn test_stress_config_presets() {
    // Test standard config
    let standard = StressTestConfig::standard();
    assert_eq!(standard.num_workers, 8);
    assert_eq!(standard.num_branches, 2);
    assert_eq!(standard.ops_per_worker, 1000);
    assert!(standard.validate().is_ok());

    // Test extended config
    let extended = StressTestConfig::extended();
    assert_eq!(extended.num_workers, 32);
    assert_eq!(extended.num_branches, 4);
    assert_eq!(extended.ops_per_worker, 10000);
    assert!(extended.validate().is_ok());

    // Test chaos config
    let chaos = StressTestConfig::chaos();
    assert!(chaos.validate().is_ok());
    assert!(chaos.num_workers >= 8 && chaos.num_workers <= 32);
    assert!(chaos.num_branches >= 2 && chaos.num_branches <= 8);
}

#[test]
fn test_stress_config_validation() {
    let mut config = StressTestConfig::default();

    // Valid config
    assert!(config.validate().is_ok());

    // Invalid num_workers (too low)
    config.num_workers = 1;
    assert!(config.validate().is_err());

    // Invalid num_workers (too high)
    config.num_workers = 100;
    assert!(config.validate().is_err());

    // Reset to valid
    config.num_workers = 4;
    assert!(config.validate().is_ok());

    // Invalid num_branches
    config.num_branches = 0;
    assert!(config.validate().is_err());
    config.num_branches = 10;
    assert!(config.validate().is_err());

    // Reset to valid
    config.num_branches = 1;
    assert!(config.validate().is_ok());

    // Invalid ops_per_worker
    config.ops_per_worker = 0;
    assert!(config.validate().is_err());
    config.ops_per_worker = 20000;
    assert!(config.validate().is_err());

    // Reset to valid
    config.ops_per_worker = 100;
    assert!(config.validate().is_ok());

    // Invalid file_size_range (exceeds 10MB)
    config.file_size_range = 0..20_000_000;
    assert!(config.validate().is_err());

    // Reset to valid
    config.file_size_range = 0..1024;
    assert!(config.validate().is_ok());
}

#[test]
fn test_fs_operation_variants() {
    // Test that we can create all operation variants
    let ops = vec![
        FsOperation::CreateFile {
            path: PathBuf::from("/test/file.txt"),
            size: 1024,
        },
        FsOperation::WriteFile {
            path: PathBuf::from("/test/file.txt"),
            offset: 0,
            data: vec![0u8; 100],
        },
        FsOperation::ReadFile {
            path: PathBuf::from("/test/file.txt"),
            offset: 0,
            len: 100,
        },
        FsOperation::DeleteFile {
            path: PathBuf::from("/test/file.txt"),
        },
        FsOperation::Rename {
            from: PathBuf::from("/test/old.txt"),
            to: PathBuf::from("/test/new.txt"),
        },
        FsOperation::Mkdir {
            path: PathBuf::from("/test/dir"),
        },
        FsOperation::Rmdir {
            path: PathBuf::from("/test/dir"),
        },
        FsOperation::Readdir {
            path: PathBuf::from("/test"),
        },
        FsOperation::Stat {
            path: PathBuf::from("/test/file.txt"),
        },
        FsOperation::Chmod {
            path: PathBuf::from("/test/file.txt"),
            mode: 0o644,
        },
        FsOperation::Truncate {
            path: PathBuf::from("/test/file.txt"),
            size: 512,
        },
        FsOperation::Symlink {
            target: PathBuf::from("/test/target"),
            link: PathBuf::from("/test/link"),
        },
        FsOperation::Hardlink {
            target: PathBuf::from("/test/target"),
            link: PathBuf::from("/test/link"),
        },
    ];

    // Verify all operations are cloneable
    for op in &ops {
        let _cloned = op.clone();
    }

    // Verify we have all 13 operation types
    assert_eq!(ops.len(), 13);
}

#[test]
fn test_stress_test_result() {
    let mut result = StressTestResult::new();

    // Initial state
    assert_eq!(result.successful_ops, 0);
    assert_eq!(result.failed_ops, 0);
    assert!(result.is_success());

    // Add worker results
    let worker1 = WorkerResult {
        worker_id: 0,
        successful_ops: 50,
        failed_ops: 0,
        duration: Duration::from_secs(5),
    };
    let worker2 = WorkerResult {
        worker_id: 1,
        successful_ops: 75,
        failed_ops: 0,
        duration: Duration::from_secs(7),
    };

    result.add_worker_result(worker1);
    result.add_worker_result(worker2);

    assert_eq!(result.successful_ops, 125);
    assert_eq!(result.failed_ops, 0);
    assert_eq!(result.worker_ops.len(), 2);

    // Test throughput calculation
    result.duration = Duration::from_secs(10);
    let throughput = result.throughput();
    assert!((throughput - 12.5).abs() < 0.001);

    // Test error recording
    result.record_error("ENOENT".to_string());
    result.record_error("ENOENT".to_string());
    result.record_error("EEXIST".to_string());

    assert_eq!(result.errors.get("ENOENT"), Some(&2));
    assert_eq!(result.errors.get("EEXIST"), Some(&1));

    // Test failure conditions
    result.deadlock_detected = true;
    assert!(!result.is_success());

    result.deadlock_detected = false;
    result.corruption_detected = true;
    assert!(!result.is_success());

    result.corruption_detected = false;
    result.failed_ops = 1;
    assert!(!result.is_success());
}

#[test]
fn test_expected_state() {
    let mut state = ExpectedState::new();

    // Create a branch
    let branch = state.get_or_create_branch("test_branch".to_string());
    assert_eq!(branch.files.len(), 0);
    assert_eq!(branch.directories.len(), 0);

    // Add a file
    let file_path = PathBuf::from("/test/file.txt");
    let file_state = FileState::new([1; 32], 1024, 0o644);
    branch.set_file(file_path.clone(), file_state);
    assert!(branch.has_file(&file_path));
    assert_eq!(branch.files.len(), 1);

    // Delete the file
    branch.delete_file(&file_path);
    assert!(!branch.has_file(&file_path));
    assert_eq!(branch.files.len(), 0);

    // Add a directory
    let dir_path = PathBuf::from("/test/dir");
    branch.create_directory(dir_path.clone());
    assert!(branch.has_directory(&dir_path));
    assert_eq!(branch.directories.len(), 1);

    // Remove the directory
    branch.remove_directory(&dir_path);
    assert!(!branch.has_directory(&dir_path));
    assert_eq!(branch.directories.len(), 0);
}

#[test]
fn test_branch_state_independence() {
    let mut state = ExpectedState::new();

    // Create two branches
    let branch1 = state.get_or_create_branch("branch1".to_string());
    let file_path = PathBuf::from("/test/file.txt");
    let file_state = FileState::new([1; 32], 1024, 0o644);
    branch1.set_file(file_path.clone(), file_state);

    let branch2 = state.get_or_create_branch("branch2".to_string());
    assert!(!branch2.has_file(&file_path));

    // Verify branches are independent
    assert_eq!(state.branches.len(), 2);
    assert!(state.branches.get("branch1").unwrap().has_file(&file_path));
    assert!(!state.branches.get("branch2").unwrap().has_file(&file_path));
}

#[test]
fn test_file_state() {
    let hash = [42u8; 32];
    let size = 2048;
    let mode = 0o755;

    let file_state = FileState::new(hash, size, mode);

    assert_eq!(file_state.content_hash, hash);
    assert_eq!(file_state.size, size);
    assert_eq!(file_state.mode, mode);

    // Test cloning
    let cloned = file_state.clone();
    assert_eq!(cloned.content_hash, hash);
    assert_eq!(cloned.size, size);
    assert_eq!(cloned.mode, mode);
}

#[test]
fn test_worker_result() {
    let worker = WorkerResult {
        worker_id: 5,
        successful_ops: 100,
        failed_ops: 10,
        duration: Duration::from_secs(30),
    };

    assert_eq!(worker.worker_id, 5);
    assert_eq!(worker.successful_ops, 100);
    assert_eq!(worker.failed_ops, 10);
    assert_eq!(worker.duration, Duration::from_secs(30));

    // Test cloning
    let cloned = worker.clone();
    assert_eq!(cloned.worker_id, 5);
}

// This test is ignored by default because it requires a running AgentFS daemon.
// It will be implemented in later milestones when the actual stress testing
// infrastructure is built out.
#[test]
#[ignore]
#[serial_test::file_serial(agentfs)]
fn test_basic_concurrent_operations() {
    // TODO: Implement in Milestone 2
    // This will test basic concurrent operations against a real daemon:
    // 1. Start AgentFS daemon
    // 2. Create a test branch
    // 3. Spawn multiple workers
    // 4. Execute concurrent file operations
    // 5. Verify no data corruption or lost updates
    // 6. Clean up
}

// This test is ignored by default because it requires a running AgentFS daemon.
// It will be implemented in later milestones when multi-branch testing is added.
#[test]
#[ignore]
#[serial_test::file_serial(agentfs)]
fn test_branch_isolation() {
    // TODO: Implement in Milestone 3
    // This will test branch isolation:
    // 1. Start AgentFS daemon
    // 2. Create multiple branches
    // 3. Spawn workers on different branches
    // 4. Execute operations on each branch
    // 5. Verify branch isolation is maintained
    // 6. Clean up
}
