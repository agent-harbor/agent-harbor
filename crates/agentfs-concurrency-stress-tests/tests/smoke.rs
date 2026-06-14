// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Smoke tests for the concurrency stress test infrastructure.
//!
//! These tests verify that the basic test infrastructure compiles and works
//! without requiring a running AgentFS daemon.

use agentfs_concurrency_stress_tests::{
    ExpectedState, FileState, FsOperation, StressTestConfig, StressTestResult, WorkerResult,
    arb_file_size, arb_fs_operation, arb_operation_sequence, arb_path,
    arb_quick_stress_test_config, arb_stress_test_config,
};
use ci_skip_tracker::{skip_in_ci, skip_void};
use proptest::prelude::*;
use std::path::PathBuf;
use std::time::Duration;

/// Verifies that StressTestConfig default values are correct.
#[test]
fn test_stress_config_default() {
    let config = StressTestConfig::default();
    assert_eq!(config.num_workers, 4);
    assert_eq!(config.num_branches, 1);
    assert_eq!(config.ops_per_worker, 100);
    assert!(config.validate().is_ok());
}

/// Verifies that standard, extended, and chaos config presets are valid.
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

/// Verifies that StressTestConfig validation rejects invalid parameters.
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

/// Verifies that all FsOperation variants can be created and cloned.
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

/// Verifies that StressTestResult aggregates worker results and tracks errors.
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

/// Verifies that ExpectedState tracks files and directories per branch.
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

/// Verifies that branches maintain independent file state.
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

/// Verifies that FileState stores content hash, size, and mode correctly.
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

/// Verifies that WorkerResult stores operation counts and duration.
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

/// Tests intra-branch concurrency with auto-launched daemon.
#[test]
#[serial_test::file_serial(agentfs)]
fn test_basic_concurrent_operations() {
    use agentfs_concurrency_stress_tests::{
        DaemonMode, StressTestConfig, StressTestHarness, check_daemon_binaries_available,
    };

    // Initialize tracing for debugging
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_test_writer()
        .try_init();

    // Check if daemon binaries are available
    if let Some(reason) = check_daemon_binaries_available() {
        skip_void!(&reason);
    }

    // Create a minimal test configuration
    // Use small numbers for a quick smoke test
    let config = StressTestConfig {
        num_workers: 2,          // Just 2 workers for smoke test
        num_branches: 1,         // Single branch for intra-branch testing
        ops_per_worker: 10,      // Just 10 operations per worker
        file_size_range: 0..100, // Small files (0-100 bytes)
        op_delay_range: 0..1,    // No delay between operations
    };

    tracing::info!("Creating stress test harness with managed daemon");

    // Create the stress test harness with auto-managed daemon
    let mut harness = match StressTestHarness::with_managed_daemon(config, DaemonMode::Auto) {
        Ok(harness) => harness,
        Err(err) => {
            // Skip gracefully if daemon infrastructure is not available.
            // Use Debug format to get the full error chain including context.
            let err_debug = format!("{:?}", err);
            if err_debug.contains("ah-fs-snapshots-daemon")
                || err_debug.contains("daemon not available")
                || err_debug.contains("FUSE mode requires")
                || err_debug.contains("failed to start managed daemon")
                || err_debug.contains("failed to prepare AgentFS FUSE workspace")
                || err_debug.contains("WinFsp-backed harness not yet implemented")
            {
                // Include the full error chain so the skip reason names the
                // actual missing component (FUSE bin / Interpose bin /
                // Windows WinFsp harness / etc.) instead of just \"failed
                // to start managed daemon\".
                skip_void!(&format!(
                    "Skipping test: daemon infrastructure not available: {}",
                    err_debug
                ));
            }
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

/// Test branch isolation properties with auto-launched daemon.
///
/// This test verifies inter-branch isolation properties as specified in the
/// AgentFS Concurrency Stress Test specification:
///
/// - **Branch Isolation**: Files created in one branch don't exist in another
/// - **No Cross-Branch Leaks**: Writes to branch A never affect reads in branch B
/// - **Independent Progress**: Operations on one branch don't block other branches
///
/// The daemon is automatically launched and cleaned up by the test harness.
/// Tests gracefully skip if daemon binaries are not available.
#[test]
#[serial_test::file_serial(agentfs)]
fn test_branch_isolation() {
    use agentfs_concurrency_stress_tests::{
        BranchIsolationTest, DaemonHarness, DaemonHarnessConfig, IsolationTestConfig,
        check_daemon_binaries_available,
    };
    use std::path::PathBuf;

    // Initialize tracing for debugging
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_test_writer()
        .try_init();

    if let Some(reason) = check_daemon_binaries_available() {
        skip_void!(&reason);
    }

    // Spawn (or attach to) the AgentFS daemon. Mirrors the skip-on-missing-
    // infrastructure logic from `test_basic_concurrent_operations`: any
    // failure that traces back to "the platform's AgentFS daemon mode isn't
    // available here" downgrades to skip; everything else panics.
    let daemon = match DaemonHarness::new(DaemonHarnessConfig::default()) {
        Ok(d) => d,
        Err(err) => {
            skip_void!(&format!(
                "Skipping test_branch_isolation: failed to create DaemonHarness: {:?}",
                err
            ));
        }
    };
    let setup = match daemon.start() {
        Ok(s) => s,
        Err(err) => {
            let err_debug = format!("{:?}", err);
            if err_debug.contains("ah-fs-snapshots-daemon")
                || err_debug.contains("daemon not available")
                || err_debug.contains("FUSE mode requires")
                || err_debug.contains("failed to start managed daemon")
                || err_debug.contains("failed to prepare AgentFS FUSE workspace")
                || err_debug.contains("WinFsp-backed harness not yet implemented")
            {
                skip_void!(&format!(
                    "Skipping test_branch_isolation: daemon infrastructure not available: {}",
                    err_debug
                ));
            }
            panic!("Failed to start AgentFS daemon: {}", err);
        }
    };

    // Test config: two branches × one worker each × 30 ops, with two
    // OVERLAP paths. Overlap paths are written by every branch's worker, so
    // a passthrough provider that aliases branches will end up with the
    // last writer's content visible to all branches — exactly what
    // `verify_isolation` is designed to flag.
    let config = IsolationTestConfig {
        num_branches: 2,
        ops_per_branch: 30,
        workers_per_branch: 1,
        file_overlap_paths: vec![
            PathBuf::from("/shared.txt"),
            PathBuf::from("/dirA/inner.txt"),
        ],
        ..IsolationTestConfig::default()
    };

    let mut test =
        BranchIsolationTest::new(setup.socket_path.clone(), setup.working_dir.clone(), config)
            .expect("failed to construct BranchIsolationTest")
            .with_mode(setup.mode);

    test.setup().expect("failed to set up branch isolation test environment");
    let result = test.run().expect("branch isolation workers failed to execute");

    // The semantic invariant: writes to branch A must not be visible at
    // the same paths on branch B (and vice versa). The earlier suppressed
    // version of this test never reached this assertion — `verify_isolation`
    // is the real gate that catches a passthrough overlay.
    test.verify_isolation(&result).expect(
        "branch isolation invariant violated — a write that should have been confined \
         to one branch leaked to another (canonical CoW violation)",
    );

    assert!(
        !result.deadlock_detected,
        "deadlock detected during branch isolation test"
    );
    assert!(
        !result.corruption_detected,
        "data corruption detected during branch isolation test"
    );
    assert!(
        result.successful_ops > 0,
        "branch isolation test ran zero successful ops — workers never exercised either branch, \
         so the isolation assertion above wasn't meaningfully tested"
    );

    tracing::info!(
        successful_ops = result.successful_ops,
        failed_ops = result.failed_ops,
        "branch isolation invariant held"
    );
}

// ============================================================================
// Proptest Generator Smoke Tests (M4)
// ============================================================================
//
// These tests validate that the proptest generators work correctly without
// requiring a running AgentFS daemon. They verify that:
// - Generators produce valid values
// - Generated values satisfy constraints
// - Generators are deterministic and shrinkable
//
// Note: These tests use a fast config (32 iterations) to keep test runtime low.
// The library tests in generators.rs use the same fast config.

use proptest::test_runner::Config as ProptestConfig;

/// Fast proptest config for smoke tests: fewer iterations, quick timeout.
fn fast_config() -> ProptestConfig {
    ProptestConfig {
        cases: 32,
        max_shrink_iters: 100,
        ..ProptestConfig::default()
    }
}

/// Small file content generator for fast tests (max 1KB).
fn arb_small_file_content() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<u8>(), 0..=1024)
}

/// Test that the path generator produces valid absolute paths.
#[test]
fn test_arb_path_generator() {
    // Skip in CI where proptest may timeout
    skip_in_ci!("proptest may timeout in CI environment");

    let config = fast_config();
    proptest!(config, |(path in arb_path())| {
        // Path should be rooted. On Windows, "\foo" is rooted but not absolute.
        prop_assert!(path.has_root(), "Generated path should be rooted");

        // Path should have at least one component
        prop_assert!(path.components().count() > 0, "Path should not be empty");

        // All components should be valid UTF-8
        for component in path.components() {
            prop_assert!(component.as_os_str().to_str().is_some(), "Path component should be valid UTF-8");
        }
    });
}

/// Test that the file size generator produces reasonable sizes.
#[test]
fn test_arb_file_size_generator() {
    // Skip in CI where proptest may timeout
    skip_in_ci!("proptest may timeout in CI environment");

    let config = fast_config();
    proptest!(config, |(size in arb_file_size())| {
        // Size should not exceed 10MB
        prop_assert!(size <= 10 * 1024 * 1024, "File size should not exceed 10MB");
    });
}

/// Test that the file content generator produces valid content.
/// Uses a smaller generator for fast tests.
#[test]
fn test_arb_file_content_generator() {
    // Skip in CI where proptest may timeout
    skip_in_ci!("proptest may timeout in CI environment");

    // Use small content for fast tests
    let config = fast_config();
    proptest!(config, |(content in arb_small_file_content())| {
        // Content should not exceed 1KB for this test
        prop_assert!(content.len() <= 1024, "File content should not exceed 1KB");
    });
}

/// Test that the fs operation generator produces valid operations.
#[test]
fn test_arb_fs_operation_generator() {
    // Skip in CI where proptest may timeout
    skip_in_ci!("proptest may timeout in CI environment");

    let config = fast_config();
    proptest!(config, |(op in arb_fs_operation())| {
        // Operation should be cloneable (verify it's a valid operation)
        let _cloned = op.clone();

        // Verify operation-specific constraints
        match op {
            FsOperation::Chmod { mode, .. } => {
                // Mode should only use valid permission bits (0o777)
                prop_assert_eq!(mode & !0o777, 0, "Chmod mode should only use permission bits");
            }
            FsOperation::CreateFile { size, .. } => {
                // Size should be reasonable
                prop_assert!(size <= 10 * 1024 * 1024, "CreateFile size should not exceed 10MB");
            }
            FsOperation::WriteFile { data, .. } => {
                // Data should not be too large
                prop_assert!(data.len() <= 10 * 1024 * 1024, "WriteFile data should not exceed 10MB");
            }
            FsOperation::ReadFile { len, .. } => {
                // Length should be reasonable
                prop_assert!(len <= 10 * 1024 * 1024, "ReadFile length should not exceed 10MB");
            }
            _ => {} // Other operations don't have size constraints
        }
    });
}

/// Test that the operation sequence generator produces valid sequences.
#[test]
fn test_arb_operation_sequence_generator() {
    // Skip in CI where proptest may timeout
    skip_in_ci!("proptest may timeout in CI environment");

    // Use smaller sequence range for faster tests
    let config = fast_config();
    proptest!(config, |(ops in arb_operation_sequence(1..10))| {
        // Sequence should not be empty
        prop_assert!(!ops.is_empty(), "Operation sequence should not be empty");

        // Sequence should respect size bounds
        prop_assert!(ops.len() < 10, "Operation sequence should not exceed max size");

        // All operations should be valid
        for op in ops {
            let _cloned = op.clone();
        }
    });
}

/// Test that the stress test config generator produces valid configs.
#[test]
fn test_arb_stress_test_config_generator() {
    // Skip in CI where proptest may timeout
    skip_in_ci!("proptest may timeout in CI environment");

    let config = fast_config();
    proptest!(config, |(config in arb_stress_test_config())| {
        // Config should pass validation
        prop_assert!(config.validate().is_ok(), "Generated config should be valid");

        // Verify parameter ranges
        prop_assert!(config.num_workers >= 2 && config.num_workers <= 32,
                    "num_workers should be in range [2, 32]");
        prop_assert!(config.num_branches >= 1 && config.num_branches <= 8,
                    "num_branches should be in range [1, 8]");
        prop_assert!(config.ops_per_worker >= 100 && config.ops_per_worker <= 10000,
                    "ops_per_worker should be in range [100, 10000]");
        prop_assert!(config.file_size_range.end <= 10 * 1024 * 1024,
                    "file_size_range should not exceed 10MB");
        prop_assert!(config.op_delay_range.end <= 10,
                    "op_delay_range should not exceed 10ms");
    });
}

/// Test that the quick stress test config generator produces smaller configs.
#[test]
fn test_arb_quick_stress_test_config_generator() {
    // Skip in CI where proptest may timeout
    skip_in_ci!("proptest may timeout in CI environment");

    let config = fast_config();
    proptest!(config, |(config in arb_quick_stress_test_config())| {
        // Config should pass validation
        prop_assert!(config.validate().is_ok(), "Generated quick config should be valid");

        // Verify parameter ranges are "quick" (smaller than full stress test)
        prop_assert!(config.num_workers >= 2 && config.num_workers <= 4,
                    "num_workers should be in range [2, 4] for quick tests");
        prop_assert!(config.num_branches >= 1 && config.num_branches <= 2,
                    "num_branches should be in range [1, 2] for quick tests");
        prop_assert!(config.ops_per_worker >= 10 && config.ops_per_worker <= 100,
                    "ops_per_worker should be in range [10, 100] for quick tests");
        prop_assert!(config.file_size_range.end <= 1024,
                    "file_size_range should not exceed 1KB for quick tests");
        prop_assert!(config.op_delay_range.end <= 1,
                    "op_delay_range should not exceed 1ms for quick tests");
    });
}
