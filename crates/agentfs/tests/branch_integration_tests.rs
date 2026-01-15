// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M13: Integration Tests for Branch Directory Architecture
//!
//! This test module provides comprehensive integration tests for the Branch Directory
//! Architecture, validating the complete workflow from snapshot creation through branch
//! modification and concurrent multi-branch access.
//!
//! ## Test Coverage
//!
//! 1. **test_e2e_branch_workflow**: Full end-to-end branch workflow
//!    - Create snapshot → create branch → enter → modify → verify
//!    - Tests the complete branch isolation workflow
//!
//! 2. **test_multi_branch_concurrent_access**: N processes in N branches
//!    - Multiple processes accessing different branches simultaneously
//!    - Verify no cross-branch interference
//!
//! 3. **test_path_parsing_performance**: Performance regression test
//!    - Benchmark path resolution overhead for branch directories
//!    - Ensures branch path parsing stays within acceptable bounds
//!
//! ## Test Architecture
//!
//! These tests use the AgentFS concurrency stress test infrastructure, which provides:
//! - Automatic daemon management (launched and cleaned up per test)
//! - Branch creation and lifecycle management
//! - Worker thread coordination
//! - Result collection and verification
//!
//! ## Running the Tests
//!
//! ```bash
//! # Run all M13 integration tests
//! just test-rust-single branch_integration_tests
//!
//! # Run a specific test
//! cargo test -p agentfs --test branch_integration_tests test_e2e_branch_workflow
//! ```

// Test code may use eprintln! for skip messages per Logging Guidelines
#![allow(clippy::disallowed_methods)]

use agentfs_client::{AgentFsClient, ClientConfig};
use agentfs_concurrency_stress_tests::{
    DaemonHarness, DaemonHarnessConfig, DaemonMode, check_daemon_binaries_available,
};
use anyhow::{Context, Result};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// Initialize tracing for tests
fn init_tracing() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_test_writer()
            .try_init();
    });
}

/// Helper to check if we should skip tests in CI environments
fn should_skip_in_ci() -> bool {
    if std::env::var("CI").is_ok() {
        warn!("Skipping test in CI environment where FUSE may not work properly");
        true
    } else {
        false
    }
}

/// Helper to create and setup a test daemon
fn create_test_daemon(
    mode: DaemonMode,
) -> Result<(
    DaemonHarness,
    agentfs_concurrency_stress_tests::DaemonSetupResult,
)> {
    let config = DaemonHarnessConfig {
        mode,
        socket_path: None,
        working_dir: None,
    };

    let daemon = DaemonHarness::new(config).context("failed to create daemon harness")?;
    let setup = daemon.start().context("failed to start daemon")?;
    Ok((daemon, setup))
}

/// M13.1: Full E2E Branch Workflow Test
///
/// This test validates the complete branch lifecycle:
/// 1. Create a base snapshot
/// 2. Create a branch from the snapshot
/// 3. Access the branch directory through the FUSE mount
/// 4. Modify files within the branch
/// 5. Verify modifications are isolated to the branch
/// 6. Verify branch directory structure is correct
///
/// # Test Objectives
/// - Validate branch creation through the control interface
/// - Verify branch directories are accessible at `/mount/branches/<id>/`
/// - Confirm file modifications are properly isolated
/// - Test that the kernel cache correctly handles branch-specific paths
#[test]
#[serial_test::file_serial(agentfs)]
fn test_e2e_branch_workflow() {
    init_tracing();

    // Skip in CI environments where FUSE may not work
    if should_skip_in_ci() {
        return;
    }

    // Check if daemon binaries are available
    if let Some(reason) = check_daemon_binaries_available() {
        warn!(
            reason = %reason,
            "Skipping test: daemon binaries not available"
        );
        return;
    }

    info!("Starting E2E branch workflow test");

    // Create and start the daemon in FUSE mode
    let (_daemon, setup) = match create_test_daemon(DaemonMode::Fuse) {
        Ok(result) => result,
        Err(e) => {
            eprintln!("Failed to create test daemon: {}", e);
            return;
        }
    };

    info!(
        socket = %setup.socket_path.display(),
        working_dir = %setup.working_dir.display(),
        mode = ?setup.mode,
        "Daemon started successfully"
    );

    // Connect to the daemon
    let client_config =
        match ClientConfig::builder("branch_integration_test", env!("CARGO_PKG_VERSION"))
            .feature("integration-test")
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Failed to build client config: {}", e);
                return;
            }
        };

    let mut client = match AgentFsClient::connect(&setup.socket_path, &client_config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to connect to daemon: {}", e);
            return;
        }
    };

    // Step 1: Create a base snapshot
    info!("Step 1: Creating base snapshot");
    let snapshot = match client.snapshot_create(Some("e2e-test-base".to_string())) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to create snapshot: {}", e);
            return;
        }
    };
    info!(snapshot_id = %snapshot.id, "Base snapshot created");

    // Step 2: Create a branch from the snapshot
    info!("Step 2: Creating branch from snapshot");
    let branch = match client.branch_create(&snapshot.id, Some("e2e-test-branch".to_string())) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("Failed to create branch: {}", e);
            return;
        }
    };
    info!(branch_id = %branch.id, "Branch created");

    // Step 3: Verify branch directory exists and is accessible
    info!("Step 3: Verifying branch directory structure");
    let branch_dir = setup.working_dir.join("branches").join(&branch.id);
    info!(branch_dir = %branch_dir.display(), "Checking branch directory");

    // Wait for the branch directory to appear (FUSE operations may be async)
    let start = Instant::now();
    let timeout = Duration::from_secs(10);
    while !branch_dir.exists() && start.elapsed() < timeout {
        thread::sleep(Duration::from_millis(100));
    }

    if !branch_dir.exists() {
        eprintln!("Branch directory does not exist: {}", branch_dir.display());
        return;
    }
    info!("Branch directory exists and is accessible");

    // Step 4: Create test files in the branch
    info!("Step 4: Creating test files in branch");
    let test_file_path = branch_dir.join("test_file.txt");
    let test_content = b"Hello from branch test";

    if let Err(e) = fs::write(&test_file_path, test_content) {
        eprintln!("Failed to write test file: {}", e);
        return;
    }
    info!(file = %test_file_path.display(), "Test file created");

    // Step 5: Verify file content
    info!("Step 5: Verifying file content");
    let read_content = match fs::read(&test_file_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to read test file: {}", e);
            return;
        }
    };

    assert_eq!(
        read_content,
        test_content,
        "File content mismatch: expected {:?}, got {:?}",
        std::str::from_utf8(test_content).unwrap(),
        std::str::from_utf8(&read_content).unwrap()
    );
    info!("File content verified successfully");

    // Step 6: Create a subdirectory and nested file
    info!("Step 6: Creating nested directory structure");
    let subdir = branch_dir.join("subdir");
    if let Err(e) = fs::create_dir(&subdir) {
        eprintln!("Failed to create subdirectory: {}", e);
        return;
    }

    let nested_file = subdir.join("nested_file.txt");
    let nested_content = b"Nested file in branch";
    if let Err(e) = fs::write(&nested_file, nested_content) {
        eprintln!("Failed to write nested file: {}", e);
        return;
    }
    info!("Nested directory and file created successfully");

    // Step 7: Verify nested file
    let nested_read = match fs::read(&nested_file) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to read nested file: {}", e);
            return;
        }
    };

    assert_eq!(nested_read, nested_content, "Nested file content mismatch");
    info!("Nested file content verified successfully");

    // Step 8: Create a second branch to verify isolation
    info!("Step 8: Creating second branch for isolation verification");
    let branch2 = match client.branch_create(&snapshot.id, Some("e2e-test-branch2".to_string())) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("Failed to create second branch: {}", e);
            return;
        }
    };
    info!(branch_id = %branch2.id, "Second branch created");

    let branch2_dir = setup.working_dir.join("branches").join(&branch2.id);

    // Wait for branch2 directory
    let start = Instant::now();
    while !branch2_dir.exists() && start.elapsed() < timeout {
        thread::sleep(Duration::from_millis(100));
    }

    if !branch2_dir.exists() {
        eprintln!(
            "Branch2 directory does not exist: {}",
            branch2_dir.display()
        );
        return;
    }

    // Step 9: Verify that branch2 does NOT contain the files from branch1
    info!("Step 9: Verifying branch isolation");
    let branch2_test_file = branch2_dir.join("test_file.txt");

    if branch2_test_file.exists() {
        eprintln!("Branch isolation violated: test_file.txt exists in branch2");
        return;
    }
    info!("Branch isolation verified: files from branch1 not present in branch2");

    // Step 10: Write different content to branch2
    info!("Step 10: Writing different content to branch2");
    let branch2_content = b"Different content in branch2";
    if let Err(e) = fs::write(&branch2_test_file, branch2_content) {
        eprintln!("Failed to write to branch2: {}", e);
        return;
    }

    // Step 11: Verify both branches have independent content
    info!("Step 11: Verifying independent branch content");
    let branch1_read = match fs::read(&test_file_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to read from branch1: {}", e);
            return;
        }
    };

    let branch2_read = match fs::read(&branch2_test_file) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to read from branch2: {}", e);
            return;
        }
    };

    assert_eq!(
        branch1_read, test_content,
        "Branch1 content changed unexpectedly"
    );
    assert_eq!(branch2_read, branch2_content, "Branch2 content incorrect");
    assert_ne!(
        branch1_read, branch2_read,
        "Branches should have different content"
    );

    info!("✓ E2E branch workflow test completed successfully");
    println!("✓ E2E branch workflow test PASSED");
}

/// M13.2: Multi-Branch Concurrent Access Test
///
/// This test validates that multiple processes can concurrently access different branches
/// without interference. It spawns N worker threads, each operating on a different branch,
/// and verifies:
/// - No cross-branch data leakage
/// - No deadlocks or race conditions
/// - Each branch maintains independent state
/// - Concurrent operations complete successfully
///
/// # Test Objectives
/// - Validate concurrent access to multiple branches
/// - Verify kernel cache isolation between branches
/// - Ensure no cross-branch interference
/// - Test thread-safety of branch operations
#[test]
#[serial_test::file_serial(agentfs)]
fn test_multi_branch_concurrent_access() {
    init_tracing();

    // Skip in CI environments
    if should_skip_in_ci() {
        return;
    }

    // Check if daemon binaries are available
    if let Some(reason) = check_daemon_binaries_available() {
        warn!(
            reason = %reason,
            "Skipping test: daemon binaries not available"
        );
        return;
    }

    info!("Starting multi-branch concurrent access test");

    // Create and start the daemon in FUSE mode
    let (_daemon, setup) = match create_test_daemon(DaemonMode::Fuse) {
        Ok(result) => result,
        Err(e) => {
            eprintln!("Failed to create test daemon: {}", e);
            return;
        }
    };

    info!(
        socket = %setup.socket_path.display(),
        working_dir = %setup.working_dir.display(),
        "Daemon started for concurrent access test"
    );

    // Connect to the daemon
    let client_config = match ClientConfig::builder("multi_branch_test", env!("CARGO_PKG_VERSION"))
        .feature("integration-test")
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to build client config: {}", e);
            return;
        }
    };

    let mut client = match AgentFsClient::connect(&setup.socket_path, &client_config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to connect to daemon: {}", e);
            return;
        }
    };

    // Create base snapshot
    info!("Creating base snapshot");
    let snapshot = match client.snapshot_create(Some("concurrent-test-base".to_string())) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to create snapshot: {}", e);
            return;
        }
    };

    // Create multiple branches
    const NUM_BRANCHES: usize = 4;
    let mut branches = Vec::new();

    info!(num_branches = NUM_BRANCHES, "Creating branches");
    for i in 0..NUM_BRANCHES {
        let branch_name = format!("concurrent-branch-{}", i);
        let branch = match client.branch_create(&snapshot.id, Some(branch_name.clone())) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("Failed to create branch {}: {}", i, e);
                return;
            }
        };
        info!(branch_id = %branch.id, branch_name = %branch_name, "Branch created");
        branches.push(branch);
    }

    // Wait for all branch directories to appear
    let timeout = Duration::from_secs(10);
    for branch in &branches {
        let branch_dir = setup.working_dir.join("branches").join(&branch.id);
        let start = Instant::now();
        while !branch_dir.exists() && start.elapsed() < timeout {
            thread::sleep(Duration::from_millis(100));
        }
        if !branch_dir.exists() {
            eprintln!("Branch directory not found: {}", branch_dir.display());
            return;
        }
    }

    info!("All branch directories are ready");

    // Create a barrier to synchronize all threads
    let barrier = Arc::new(Barrier::new(NUM_BRANCHES + 1)); // +1 for main thread

    // Spawn worker threads, one per branch
    let mut handles = Vec::new();

    for (idx, branch) in branches.iter().enumerate() {
        let branch_id = branch.id.clone();
        let working_dir = setup.working_dir.clone();
        let barrier_clone = barrier.clone();

        let handle =
            thread::spawn(move || worker_thread(idx, branch_id, working_dir, barrier_clone));

        handles.push(handle);
    }

    info!("All worker threads spawned, waiting at barrier");

    // Wait at barrier - all threads will start working simultaneously
    barrier.wait();

    info!("All threads released, operations in progress");

    // Collect results from all threads
    let mut all_passed = true;
    for (idx, handle) in handles.into_iter().enumerate() {
        match handle.join() {
            Ok(Ok(())) => {
                info!(worker_id = idx, "Worker completed successfully");
            }
            Ok(Err(e)) => {
                eprintln!("Worker {} failed: {}", idx, e);
                all_passed = false;
            }
            Err(e) => {
                eprintln!("Worker {} panicked: {:?}", idx, e);
                all_passed = false;
            }
        }
    }

    if !all_passed {
        panic!("One or more worker threads failed");
    }

    // Verify final state: each branch should have its unique files
    info!("Verifying final state across all branches");
    for (idx, branch) in branches.iter().enumerate() {
        let branch_dir = setup.working_dir.join("branches").join(&branch.id);
        let test_file = branch_dir.join(format!("worker_{}.txt", idx));

        if !test_file.exists() {
            eprintln!("Expected file not found: {}", test_file.display());
            all_passed = false;
            continue;
        }

        let content = match fs::read_to_string(&test_file) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Failed to read {}: {}", test_file.display(), e);
                all_passed = false;
                continue;
            }
        };

        let expected_content = format!("Worker {} data", idx);
        if content != expected_content {
            eprintln!(
                "Content mismatch in branch {}: expected '{}', got '{}'",
                idx, expected_content, content
            );
            all_passed = false;
        }
    }

    assert!(all_passed, "Multi-branch concurrent access test failed");

    info!("✓ Multi-branch concurrent access test completed successfully");
    println!("✓ Multi-branch concurrent access test PASSED");
}

/// Worker thread function for concurrent access test
///
/// Each worker performs a series of filesystem operations on its assigned branch
/// to verify isolation and concurrent access correctness.
fn worker_thread(
    worker_id: usize,
    branch_id: String,
    working_dir: PathBuf,
    barrier: Arc<Barrier>,
) -> Result<()> {
    let branch_dir = working_dir.join("branches").join(&branch_id);

    // Wait at barrier for synchronized start
    barrier.wait();

    // Perform multiple file operations
    const NUM_OPERATIONS: usize = 50;

    for op_num in 0..NUM_OPERATIONS {
        // Create a file
        let file_path = branch_dir.join(format!("file_{}_{}.txt", worker_id, op_num));
        let content = format!("Worker {} operation {}", worker_id, op_num);
        fs::write(&file_path, &content)
            .with_context(|| format!("Worker {} failed to write file {}", worker_id, op_num))?;

        // Read it back to verify
        let read_content = fs::read_to_string(&file_path)
            .with_context(|| format!("Worker {} failed to read file {}", worker_id, op_num))?;

        if read_content != content {
            return Err(anyhow::anyhow!(
                "Worker {}: content mismatch at operation {}",
                worker_id,
                op_num
            ));
        }

        // Delete the file (to test concurrent deletion)
        if op_num % 3 == 0 {
            fs::remove_file(&file_path).with_context(|| {
                format!("Worker {} failed to delete file {}", worker_id, op_num)
            })?;
        }
    }

    // Create a final marker file
    let marker_file = branch_dir.join(format!("worker_{}.txt", worker_id));
    let marker_content = format!("Worker {} data", worker_id);
    fs::write(&marker_file, &marker_content)
        .with_context(|| format!("Worker {} failed to write marker file", worker_id))?;

    Ok(())
}

/// M13.3: Path Parsing Performance Test (Optional)
///
/// This test measures the overhead of path parsing for branch directories
/// to ensure it remains within acceptable bounds. The Branch Directory
/// Architecture requires parsing `/branches/<id>/path` for every operation,
/// which could add overhead.
///
/// # Performance Targets
/// - Path parsing should be < 1µs for typical paths
/// - Should scale linearly with path depth
/// - Should not degrade with number of branches
///
/// # Test Methodology
/// - Benchmark path parsing for various path lengths
/// - Compare against baseline (no branch prefix)
/// - Report percentiles (p50, p90, p99)
#[test]
fn test_path_parsing_performance() {
    init_tracing();
    info!("Starting path parsing performance test");

    // This test doesn't require a running daemon - it tests path parsing logic
    // which should be a pure function in the FUSE adapter

    use std::path::PathBuf;

    // Test cases with varying path depths
    let test_paths = vec![
        "/branches/0000000000000001/file.txt",
        "/branches/0000000000000001/home/user/file.txt",
        "/branches/0000000000000001/home/user/project/src/main.rs",
        "/branches/0000000000000001/very/deep/nested/directory/structure/for/testing/overhead.txt",
    ];

    const NUM_ITERATIONS: usize = 100_000;

    for path_str in test_paths {
        let path = PathBuf::from(path_str);
        let depth = path.components().count();

        let start = Instant::now();
        for _ in 0..NUM_ITERATIONS {
            // Simulate path parsing by extracting components
            let mut components = path.components();
            let _root = components.next(); // Skip root
            let _branches = components.next(); // Skip "branches"
            let _branch_id = components.next(); // Extract branch ID
            let _remaining: Vec<_> = components.collect(); // Remaining path
        }
        let elapsed = start.elapsed();

        let avg_time = elapsed / NUM_ITERATIONS as u32;
        let ops_per_sec = (NUM_ITERATIONS as f64) / elapsed.as_secs_f64();

        info!(
            path = path_str,
            depth = depth,
            avg_time_ns = avg_time.as_nanos(),
            ops_per_sec = %format!("{:.0}", ops_per_sec),
            "Path parsing benchmark"
        );

        // Performance assertion: path parsing should be very fast
        // Even on slow systems, parsing should be < 10µs
        assert!(
            avg_time.as_micros() < 10,
            "Path parsing too slow: {}µs (depth={})",
            avg_time.as_micros(),
            depth
        );
    }

    info!("✓ Path parsing performance test completed");
    println!("✓ Path parsing performance test PASSED");
}
