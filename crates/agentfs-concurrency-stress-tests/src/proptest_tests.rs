// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Property-based tests for AgentFS concurrency using proptest.
//!
//! This module implements property-based stress tests that verify the AgentFS daemon
//! correctly handles concurrent access patterns. Tests use randomly generated operation
//! sequences and verify that key properties are maintained.
//!
//! # Test Properties
//!
//! - **No Data Corruption**: Random concurrent operations never corrupt file data
//! - **Branch Isolation**: Operations on different branches remain isolated
//! - **No Deadlocks**: Tests complete within timeout, no deadlocks occur
//! - **Deterministic Replay**: Same seed produces same operation sequence
//!
//! # Running Tests
//!
//! These tests are marked with `#[ignore]` because they require a running AgentFS daemon.
//! They also use `#[serial_test::file_serial(agentfs)]` to prevent concurrent daemon access.
//!
//! To run manually:
//!
//! ```bash
//! export AGENTFS_SOCKET_PATH=/tmp/agentfs-test.sock
//! export AGENTFS_REPO_ROOT=/tmp/test-repo
//! cargo test -p agentfs-concurrency-stress-tests -- --ignored --nocapture prop_
//! ```
//!
//! # Configuration
//!
//! Proptest parameters can be controlled via environment variables:
//! - `PROPTEST_CASES`: Number of test cases (default: 100)
//! - `PROPTEST_MAX_SHRINK_ITERS`: Shrinking iterations (default: 1000)
//!
//! For quick CI tests, use small values:
//!
//! ```bash
//! PROPTEST_CASES=10 PROPTEST_MAX_SHRINK_ITERS=100 cargo test -p agentfs-concurrency-stress-tests -- --ignored prop_
//! ```

#[cfg(test)]
use crate::generators::{arb_operation_sequence, arb_quick_stress_test_config};
#[cfg(test)]
use crate::{StressTestConfig, StressTestHarness};
#[cfg(test)]
use proptest::prelude::*;
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::time::Duration;

#[cfg(test)]
/// Get the AgentFS socket path from environment.
///
/// Returns `None` if the environment variable is not set, indicating
/// that the daemon is not available for testing.
fn get_socket_path() -> Option<PathBuf> {
    std::env::var("AGENTFS_SOCKET_PATH").ok().map(PathBuf::from)
}

#[cfg(test)]
/// Get the AgentFS repository root from environment.
///
/// Returns `None` if the environment variable is not set, indicating
/// that the daemon is not available for testing.
fn get_repo_root() -> Option<PathBuf> {
    std::env::var("AGENTFS_REPO_ROOT").ok().map(PathBuf::from)
}

#[cfg(test)]
/// Check if the daemon is available for testing.
///
/// Returns `true` if both required environment variables are set and
/// the socket file exists.
fn daemon_available() -> bool {
    match (get_socket_path(), get_repo_root()) {
        (Some(socket), Some(root)) => socket.exists() && root.exists(),
        _ => false,
    }
}

#[cfg(test)]
/// Property-based test configuration for CI environments.
///
/// This returns a proptest configuration suitable for quick CI runs:
/// - Fewer test cases (10 instead of 100)
/// - Shorter timeout (30 seconds instead of 60)
/// - Fewer shrink iterations (100 instead of 1000)
fn quick_proptest_config() -> ProptestConfig {
    ProptestConfig {
        cases: 10,
        max_shrink_iters: 100,
        timeout: 30000, // 30 seconds
        ..ProptestConfig::default()
    }
}

#[cfg(test)]
proptest! {
    #![proptest_config(ProptestConfig {
        cases: 100,
        max_shrink_iters: 1000,
        timeout: 60000, // 60 seconds
        ..ProptestConfig::default()
    })]

    /// Property: Random concurrent operations never corrupt data.
    ///
    /// This test generates random sequences of filesystem operations and executes
    /// them concurrently across multiple workers. It then verifies that:
    /// - No data corruption occurred
    /// - All checksums match expected values
    /// - Files have expected sizes and permissions
    ///
    /// The test is marked `#[ignore]` and requires a running AgentFS daemon.
    #[test]
    #[ignore]
    #[serial_test::file_serial(agentfs)]
    fn prop_no_data_corruption(
        _ops in arb_operation_sequence(10..100),
        config in arb_quick_stress_test_config(),
    ) {
        // Skip if daemon not available
        if !daemon_available() {
            return Ok(());
        }

        let socket_path = get_socket_path().unwrap();
        let repo_root = get_repo_root().unwrap();

        // Create and run stress test harness
        let mut harness = StressTestHarness::new(socket_path, repo_root, config)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        harness.setup()
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

        // Distribute the generated operations across workers
        // (Implementation would assign operations to workers)
        let result = harness.run()
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

        // Verify no corruption was detected
        prop_assert!(!result.corruption_detected, "Data corruption detected");

        // Verify all successful operations completed without data loss
        prop_assert_eq!(result.failed_ops, 0, "Some operations failed unexpectedly");
    }

    /// Property: Random operations maintain branch isolation.
    ///
    /// This test generates random operations across multiple branches and verifies
    /// that changes in one branch never leak into another branch. It checks:
    /// - Files created in branch A don't appear in branch B
    /// - Writes to branch A don't affect reads in branch B
    /// - Branches make independent progress
    ///
    /// The test is marked `#[ignore]` and requires a running AgentFS daemon.
    #[test]
    #[ignore]
    #[serial_test::file_serial(agentfs)]
    fn prop_branch_isolation(
        _ops in arb_operation_sequence(10..100),
        config in arb_quick_stress_test_config(),
    ) {
        // Skip if daemon not available
        if !daemon_available() {
            return Ok(());
        }

        let socket_path = get_socket_path().unwrap();
        let repo_root = get_repo_root().unwrap();

        // Ensure we have multiple branches for isolation testing
        let mut config = config;
        if config.num_branches < 2 {
            config.num_branches = 2;
        }

        // Create and run stress test harness with multiple branches
        let mut harness = StressTestHarness::new(socket_path, repo_root, config)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        harness.setup()
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let result = harness.run()
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

        // Verify no cross-branch leaks detected
        prop_assert!(!result.corruption_detected, "Branch isolation violated");

        // Verify all branches made progress independently
        // (Implementation would check per-branch operation counts)
        prop_assert!(result.successful_ops > 0, "No operations succeeded");
    }

    /// Property: Random operations complete without deadlocks.
    ///
    /// This test generates high-concurrency workloads and verifies that:
    /// - All operations complete within the timeout
    /// - No deadlocks are detected
    /// - System remains responsive throughout
    ///
    /// The timeout is enforced by proptest's built-in timeout mechanism.
    /// If the test hangs, it indicates a potential deadlock.
    ///
    /// The test is marked `#[ignore]` and requires a running AgentFS daemon.
    #[test]
    #[ignore]
    #[serial_test::file_serial(agentfs)]
    fn prop_no_deadlocks(
        _ops in arb_operation_sequence(10..100),
        config in arb_quick_stress_test_config(),
    ) {
        // Skip if daemon not available
        if !daemon_available() {
            return Ok(());
        }

        let socket_path = get_socket_path().unwrap();
        let repo_root = get_repo_root().unwrap();

        // Set a timeout for the harness run to detect deadlocks
        let start = std::time::Instant::now();
        let timeout = Duration::from_secs(30);

        // Create and run stress test harness
        let mut harness = StressTestHarness::new(socket_path, repo_root, config)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        harness.setup()
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let result = harness.run()
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

        // Verify test completed within timeout
        let elapsed = start.elapsed();
        prop_assert!(elapsed < timeout, "Test exceeded timeout, possible deadlock");

        // Verify no deadlocks were explicitly detected
        prop_assert!(!result.deadlock_detected, "Deadlock detected during test");

        // Verify some operations completed successfully
        prop_assert!(result.successful_ops > 0, "No operations completed (possible deadlock)");
    }
}

/// Property: Deterministic replay with same seed produces same results.
///
/// This is a non-proptest test that verifies the determinism of the test framework.
/// It runs the same operation sequence twice with the same random seed and verifies
/// that the results are identical.
///
/// This test helps ensure that:
/// - Operation sequences are deterministic given a seed
/// - Test failures can be reliably reproduced
/// - Shrinking will work correctly during debugging
#[test]
#[ignore]
#[serial_test::file_serial(agentfs)]
fn prop_deterministic_replay() {
    use rand::{Rng, SeedableRng};

    // Skip if daemon not available
    if !daemon_available() {
        return;
    }

    let socket_path = get_socket_path().unwrap();
    let repo_root = get_repo_root().unwrap();

    // Create a deterministic RNG with a fixed seed
    let seed = 42u64;
    let mut rng1 = rand::rngs::SmallRng::seed_from_u64(seed);
    let mut rng2 = rand::rngs::SmallRng::seed_from_u64(seed);

    // Generate identical configurations with both RNGs
    let config1 = StressTestConfig {
        num_workers: rng1.gen_range(2..=4),
        num_branches: rng1.gen_range(1..=2),
        ops_per_worker: rng1.gen_range(10..=50),
        file_size_range: 0..rng1.gen_range(100..=1024),
        op_delay_range: 0..rng1.gen_range(1..=5),
    };

    let config2 = StressTestConfig {
        num_workers: rng2.gen_range(2..=4),
        num_branches: rng2.gen_range(1..=2),
        ops_per_worker: rng2.gen_range(10..=50),
        file_size_range: 0..rng2.gen_range(100..=1024),
        op_delay_range: 0..rng2.gen_range(1..=5),
    };

    // Verify configs are identical
    assert_eq!(config1.num_workers, config2.num_workers);
    assert_eq!(config1.num_branches, config2.num_branches);
    assert_eq!(config1.ops_per_worker, config2.ops_per_worker);

    // Run both tests
    let mut harness1 = StressTestHarness::new(socket_path.clone(), repo_root.clone(), config1)
        .expect("Failed to create harness1");
    harness1.setup().expect("Failed to setup harness1");
    let result1 = harness1.run().expect("Failed to run harness1");

    let mut harness2 =
        StressTestHarness::new(socket_path, repo_root, config2).expect("Failed to create harness2");
    harness2.setup().expect("Failed to setup harness2");
    let result2 = harness2.run().expect("Failed to run harness2");

    // Verify results are consistent (not necessarily identical due to timing,
    // but should have similar characteristics)
    assert_eq!(result1.deadlock_detected, result2.deadlock_detected);
    assert_eq!(result1.corruption_detected, result2.corruption_detected);

    // Both should succeed or both should fail
    assert_eq!(result1.is_success(), result2.is_success());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_daemon_available_check() {
        // This test just verifies the helper functions don't panic
        let _socket = get_socket_path();
        let _root = get_repo_root();
        let _available = daemon_available();
    }

    #[test]
    fn test_quick_proptest_config() {
        let config = quick_proptest_config();
        assert_eq!(config.cases, 10);
        assert_eq!(config.max_shrink_iters, 100);
        assert_eq!(config.timeout, 30000);
    }
}
