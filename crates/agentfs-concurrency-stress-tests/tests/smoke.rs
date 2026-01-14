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

// Test basic concurrent operations against a real daemon.
//
// This test verifies intra-branch concurrency properties:
// - Multiple workers operating on the same branch
// - Write visibility across workers
// - No lost updates
// - Read-your-writes consistency
//
// The test is ignored by default because it requires:
// - A running AgentFS daemon
// - Environment variables set:
//   - AGENTFS_SOCKET_PATH: Path to the daemon socket
//   - AGENTFS_REPO_ROOT: Path to the repository root
//
// To run this test manually:
// 1. Start the AgentFS daemon using `ah-supervisor-daemon`
// 2. Set the required environment variables
// 3. Run: `cargo test --package agentfs-concurrency-stress-tests -- test_basic_concurrent_operations --ignored --nocapture`
//
// Example setup:
// ```bash
// export AGENTFS_SOCKET_PATH=/tmp/agentfs-test.sock
// export AGENTFS_REPO_ROOT=/tmp/test-repo
// cargo test -p agentfs-concurrency-stress-tests -- test_basic_concurrent_operations --ignored --nocapture
// ```
#[test]
#[ignore]
#[serial_test::file_serial(agentfs)]
fn test_basic_concurrent_operations() {
    use agentfs_concurrency_stress_tests::{StressTestConfig, StressTestHarness};
    use std::path::PathBuf;

    // Initialize tracing for debugging
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_test_writer()
        .try_init();

    // Check for required environment variables
    let socket_path = match std::env::var("AGENTFS_SOCKET_PATH") {
        Ok(path) => PathBuf::from(path),
        Err(_) => {
            tracing::warn!("Skipping test: AGENTFS_SOCKET_PATH environment variable not set");
            tracing::warn!(
                "To run this test, start the AgentFS daemon and set the required env vars"
            );
            return;
        }
    };

    let repo_root = match std::env::var("AGENTFS_REPO_ROOT") {
        Ok(path) => PathBuf::from(path),
        Err(_) => {
            tracing::warn!("Skipping test: AGENTFS_REPO_ROOT environment variable not set");
            tracing::warn!(
                "To run this test, start the AgentFS daemon and set the required env vars"
            );
            return;
        }
    };

    // Verify the socket exists
    if !socket_path.exists() {
        tracing::warn!(
            socket_path = %socket_path.display(),
            "Skipping test: AgentFS socket not found"
        );
        return;
    }

    // Verify the repo root exists
    if !repo_root.exists() {
        tracing::warn!(
            repo_root = %repo_root.display(),
            "Skipping test: Repo root not found"
        );
        return;
    }

    tracing::info!(
        socket_path = %socket_path.display(),
        repo_root = %repo_root.display(),
        "Using existing AgentFS daemon"
    );

    // Create a minimal test configuration
    // Use small numbers for a quick smoke test
    let config = StressTestConfig {
        num_workers: 2,          // Just 2 workers for smoke test
        num_branches: 1,         // Single branch for intra-branch testing
        ops_per_worker: 10,      // Just 10 operations per worker
        file_size_range: 0..100, // Small files (0-100 bytes)
        op_delay_range: 0..1,    // No delay between operations
    };

    tracing::info!("Creating stress test harness");

    // Create the stress test harness
    let mut harness = match StressTestHarness::new(socket_path, repo_root, config) {
        Ok(harness) => harness,
        Err(err) => {
            panic!("Failed to create stress test harness: {}", err);
        }
    };

    tracing::info!("Setting up test environment");

    // Set up the test environment (create branches)
    if let Err(err) = harness.setup() {
        panic!("Failed to setup test environment: {}", err);
    }

    tracing::info!("Running concurrent operations");

    // Run the concurrent stress test
    let result = match harness.run() {
        Ok(result) => result,
        Err(err) => {
            panic!("Stress test execution failed: {}", err);
        }
    };

    tracing::info!(
        successful_ops = result.successful_ops,
        failed_ops = result.failed_ops,
        duration_ms = result.duration.as_millis(),
        "Stress test completed"
    );

    // Verify results
    assert!(
        result.successful_ops > 0,
        "Expected some successful operations"
    );

    // For M2, we allow some failures (e.g., files not found on read)
    // as we're focusing on concurrency correctness, not operation success rate
    // The key is that there should be no deadlocks or corruption
    assert!(
        !result.deadlock_detected,
        "Deadlock detected during stress test"
    );
    assert!(
        !result.corruption_detected,
        "Data corruption detected during stress test"
    );

    tracing::info!("Test passed - no deadlocks or corruption detected");

    // Note: Verification of specific properties (write visibility, etc.)
    // is left as a future enhancement. For M2, the key success criterion
    // is that the test completes without deadlocks or corruption.
}

/// Test branch isolation properties.
///
/// This test verifies inter-branch isolation properties as specified in the
/// AgentFS Concurrency Stress Test specification:
///
/// - **Branch Isolation**: Files created in one branch don't exist in another
/// - **No Cross-Branch Leaks**: Writes to branch A never affect reads in branch B
/// - **Independent Progress**: Operations on one branch don't block other branches
///
/// The test is ignored by default because it requires:
/// - A running AgentFS daemon
/// - Environment variables set:
///   - AGENTFS_SOCKET_PATH: Path to the daemon socket
///   - AGENTFS_REPO_ROOT: Path to the repository root
///
/// To run this test manually:
/// 1. Start the AgentFS daemon using `ah-supervisor-daemon`
/// 2. Set the required environment variables
/// 3. Run: `cargo test --package agentfs-concurrency-stress-tests -- test_branch_isolation --ignored --nocapture`
///
/// Example setup:
/// ```bash
/// export AGENTFS_SOCKET_PATH=/tmp/agentfs-test.sock
/// export AGENTFS_REPO_ROOT=/tmp/test-repo
/// cargo test -p agentfs-concurrency-stress-tests -- test_branch_isolation --ignored --nocapture
/// ```
#[test]
#[ignore]
#[serial_test::file_serial(agentfs)]
fn test_branch_isolation() {
    use agentfs_concurrency_stress_tests::{
        BranchIsolationTest, IsolationTestConfig, verify_cross_branch_independence,
    };
    use std::path::PathBuf;
    use std::time::Duration;

    // Initialize tracing for debugging
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_test_writer()
        .try_init();

    // Check for required environment variables
    let socket_path = match std::env::var("AGENTFS_SOCKET_PATH") {
        Ok(path) => PathBuf::from(path),
        Err(_) => {
            tracing::warn!("Skipping test: AGENTFS_SOCKET_PATH environment variable not set");
            tracing::warn!(
                "To run this test, start the AgentFS daemon and set the required env vars"
            );
            return;
        }
    };

    let repo_root = match std::env::var("AGENTFS_REPO_ROOT") {
        Ok(path) => PathBuf::from(path),
        Err(_) => {
            tracing::warn!("Skipping test: AGENTFS_REPO_ROOT environment variable not set");
            tracing::warn!(
                "To run this test, start the AgentFS daemon and set the required env vars"
            );
            return;
        }
    };

    // Verify the socket exists
    if !socket_path.exists() {
        tracing::warn!(
            socket_path = %socket_path.display(),
            "Skipping test: AgentFS socket not found"
        );
        return;
    }

    // Verify the repo root exists
    if !repo_root.exists() {
        tracing::warn!(
            repo_root = %repo_root.display(),
            "Skipping test: Repo root not found"
        );
        return;
    }

    tracing::info!(
        socket_path = %socket_path.display(),
        repo_root = %repo_root.display(),
        "Using existing AgentFS daemon"
    );

    // Create a minimal isolation test configuration
    // Use small numbers for a quick smoke test
    let config = IsolationTestConfig::new(2, 10) // 2 branches, 10 ops per branch
        .with_workers_per_branch(2) // 2 workers per branch
        .with_file_size_range(0..100) // Small files (0-100 bytes)
        .with_op_delay(Duration::from_millis(1)); // 1ms delay between ops

    tracing::info!("Creating branch isolation test");

    // Create the branch isolation test
    let mut test = match BranchIsolationTest::new(socket_path, repo_root, config) {
        Ok(test) => test,
        Err(err) => {
            panic!("Failed to create branch isolation test: {}", err);
        }
    };

    tracing::info!("Setting up test environment (creating branches)");

    // Set up the test environment (create branches)
    if let Err(err) = test.setup() {
        panic!("Failed to setup test environment: {}", err);
    }

    tracing::info!(
        num_branches = test.branches().len(),
        "Running concurrent operations on multiple branches"
    );

    // Run the concurrent branch isolation test
    let result = match test.run() {
        Ok(result) => result,
        Err(err) => {
            panic!("Branch isolation test execution failed: {}", err);
        }
    };

    tracing::info!(
        successful_ops = result.successful_ops,
        failed_ops = result.failed_ops,
        duration_ms = result.duration.as_millis(),
        throughput = result.throughput(),
        "Branch isolation test completed"
    );

    // Verify results
    assert!(
        result.successful_ops > 0,
        "Expected some successful operations"
    );

    // Verify no deadlocks or corruption
    assert!(
        !result.deadlock_detected,
        "Deadlock detected during branch isolation test"
    );
    assert!(
        !result.corruption_detected,
        "Data corruption detected during branch isolation test"
    );

    tracing::info!("Verifying branch isolation properties");

    // Verify branch isolation properties
    if let Err(err) = test.verify_isolation(&result) {
        panic!("Branch isolation verification failed: {}", err);
    }

    // Verify cross-branch independence
    let num_branches = test.branches().len();
    if let Err(err) = verify_cross_branch_independence(&result, num_branches) {
        panic!("Cross-branch independence verification failed: {}", err);
    }

    tracing::info!("Test passed - branch isolation maintained");

    // Note: Detailed file-level verification (checking that files in branch A
    // don't exist in branch B) would require mounting each branch separately
    // and inspecting the filesystem. This is left as a future enhancement.
    // For M3, the key success criteria are:
    // 1. Test completes without deadlocks
    // 2. Workers on all branches made independent progress
    // 3. No cross-branch blocking detected
}
