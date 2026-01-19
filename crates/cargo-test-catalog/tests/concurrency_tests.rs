// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for concurrency controls.
//!
//! These tests verify that the concurrency control system works correctly
//! when coordinating across multiple threads and processes.
//!
//! # Test Categories
//!
//! - Serial group tests: Verify that tests in the same serial group run sequentially
//! - Exclusive tests: Verify that exclusive tests block all other tests
//! - Max parallel tests: Verify that max_parallel limits concurrent execution
//! - Lock cleanup tests: Verify that locks are properly released on drop

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use cargo_test_catalog::execution::concurrency::{
    LockConfig, LockErrorKind, acquire_exclusive_lock, acquire_locks_for_test,
    acquire_parallel_lock, acquire_serial_lock,
};
use cargo_test_catalog::yaml::ExternalTestDefinition;

/// Create a unique lock config for a test to avoid interference between tests.
fn create_test_config(test_name: &str) -> LockConfig {
    let lock_dir = std::env::temp_dir().join("cargo-test-catalog-integration-tests").join(format!(
        "{}-{}",
        test_name,
        std::process::id()
    ));
    LockConfig::with_lock_dir(lock_dir)
}

/// Clean up the lock directory after a test.
fn cleanup_config(config: &LockConfig) {
    let _ = fs::remove_dir_all(&config.lock_dir);
}

// =============================================================================
// Serial Group Tests
// =============================================================================

/// Verify that tests in the same serial group run sequentially, not in parallel.
///
/// This test spawns multiple threads that all try to acquire the same serial
/// group lock. Each thread increments a counter while holding the lock and
/// tracks the maximum concurrent holders. With proper serialization, the
/// maximum should always be 1.
#[test]
fn test_serial_group_runs_sequentially() {
    let config = create_test_config("serial_sequential");
    let config = Arc::new(config);

    // Counter for currently active lock holders
    let active_count = Arc::new(AtomicUsize::new(0));
    // Track the maximum number of concurrent lock holders observed
    let max_concurrent = Arc::new(AtomicUsize::new(0));
    // Track total number of successful lock acquisitions
    let total_acquisitions = Arc::new(AtomicUsize::new(0));

    const NUM_THREADS: usize = 8;
    const HOLD_TIME_MS: u64 = 20;

    let handles: Vec<_> = (0..NUM_THREADS)
        .map(|i| {
            let config = Arc::clone(&config);
            let active_count = Arc::clone(&active_count);
            let max_concurrent = Arc::clone(&max_concurrent);
            let total_acquisitions = Arc::clone(&total_acquisitions);

            thread::spawn(move || {
                // Small random delay to mix up acquisition order
                thread::sleep(Duration::from_millis((i as u64 * 3) % 10));

                let _lock =
                    acquire_serial_lock("test_group", &config).expect("should acquire serial lock");

                // Increment active count and update max
                let current = active_count.fetch_add(1, Ordering::SeqCst) + 1;
                max_concurrent.fetch_max(current, Ordering::SeqCst);

                // Hold the lock for a bit to allow overlap if serialization fails
                thread::sleep(Duration::from_millis(HOLD_TIME_MS));

                // Decrement active count
                active_count.fetch_sub(1, Ordering::SeqCst);
                total_acquisitions.fetch_add(1, Ordering::SeqCst);
            })
        })
        .collect();

    // Wait for all threads to complete
    for handle in handles {
        handle.join().expect("thread should complete successfully");
    }

    // Verify results
    let max = max_concurrent.load(Ordering::SeqCst);
    let total = total_acquisitions.load(Ordering::SeqCst);

    assert_eq!(
        max, 1,
        "serial group should allow only 1 concurrent holder, but saw {}",
        max
    );
    assert_eq!(
        total, NUM_THREADS,
        "all threads should have acquired the lock"
    );

    cleanup_config(&config);
}

/// Verify that different serial groups do not block each other.
///
/// This test spawns threads that acquire locks in different serial groups.
/// These should be able to run concurrently since they don't share a group.
#[test]
fn test_different_serial_groups_run_concurrently() {
    let config = create_test_config("serial_different_groups");
    let config = Arc::new(config);

    let concurrent_count = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));
    let barrier_count = Arc::new(AtomicUsize::new(0));

    const NUM_GROUPS: usize = 4;
    const HOLD_TIME_MS: u64 = 50;

    let handles: Vec<_> = (0..NUM_GROUPS)
        .map(|i| {
            let config = Arc::clone(&config);
            let concurrent_count = Arc::clone(&concurrent_count);
            let max_concurrent = Arc::clone(&max_concurrent);
            let barrier_count = Arc::clone(&barrier_count);
            let group_name = format!("group_{}", i);

            thread::spawn(move || {
                let _lock =
                    acquire_serial_lock(&group_name, &config).expect("should acquire serial lock");

                // Increment counter
                let current = concurrent_count.fetch_add(1, Ordering::SeqCst) + 1;
                max_concurrent.fetch_max(current, Ordering::SeqCst);

                // Signal we've acquired the lock
                barrier_count.fetch_add(1, Ordering::SeqCst);

                // Wait a bit to allow other groups to also acquire their locks
                thread::sleep(Duration::from_millis(HOLD_TIME_MS));

                concurrent_count.fetch_sub(1, Ordering::SeqCst);
            })
        })
        .collect();

    for handle in handles {
        handle.join().expect("thread should complete");
    }

    // Different groups should be able to run concurrently
    // We expect max_concurrent to be > 1 (ideally close to NUM_GROUPS)
    let max = max_concurrent.load(Ordering::SeqCst);
    assert!(
        max > 1,
        "different serial groups should run concurrently, but max concurrent was {}",
        max
    );

    cleanup_config(&config);
}

// =============================================================================
// Exclusive Lock Tests
// =============================================================================

/// Verify that exclusive locks block all other locks (serial and exclusive).
///
/// When an exclusive lock is held, no other exclusive or serial group locks
/// should be acquirable.
#[test]
fn test_exclusive_blocks_all_others() {
    let config = create_test_config("exclusive_blocks");
    let config = Arc::new(config);

    let active_count = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));

    const NUM_THREADS: usize = 6;
    const HOLD_TIME_MS: u64 = 30;

    let handles: Vec<_> = (0..NUM_THREADS)
        .map(|i| {
            let config = Arc::clone(&config);
            let active_count = Arc::clone(&active_count);
            let max_concurrent = Arc::clone(&max_concurrent);

            thread::spawn(move || {
                // Small delay to stagger starts
                thread::sleep(Duration::from_millis((i as u64 * 5) % 15));

                let _lock = acquire_exclusive_lock(&config).expect("should acquire exclusive lock");

                // Increment active count and update max
                let current = active_count.fetch_add(1, Ordering::SeqCst) + 1;
                max_concurrent.fetch_max(current, Ordering::SeqCst);

                // Hold the lock
                thread::sleep(Duration::from_millis(HOLD_TIME_MS));

                active_count.fetch_sub(1, Ordering::SeqCst);
            })
        })
        .collect();

    for handle in handles {
        handle.join().expect("thread should complete");
    }

    // Exclusive should allow only 1 at a time
    let max = max_concurrent.load(Ordering::SeqCst);
    assert_eq!(
        max, 1,
        "exclusive lock should allow only 1 concurrent holder, but saw {}",
        max
    );

    cleanup_config(&config);
}

/// Verify that exclusive lock also blocks serial group locks.
#[test]
fn test_exclusive_blocks_serial_groups() {
    let config = create_test_config("exclusive_blocks_serial");
    let config = Arc::new(config);

    let active_count = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));
    let completed = Arc::new(AtomicUsize::new(0));

    const HOLD_TIME_MS: u64 = 50;

    // First acquire an exclusive lock in main thread
    let _exclusive = acquire_exclusive_lock(&config).expect("should acquire exclusive lock");
    active_count.fetch_add(1, Ordering::SeqCst);
    max_concurrent.fetch_max(1, Ordering::SeqCst);

    // Try to acquire serial locks from other threads - they should block
    let handles: Vec<_> = (0..3)
        .map(|i| {
            let config = Arc::clone(&config);
            let active_count = Arc::clone(&active_count);
            let max_concurrent = Arc::clone(&max_concurrent);
            let completed = Arc::clone(&completed);
            let group = format!("serial_group_{}", i);

            thread::spawn(move || {
                // This should block until exclusive is released
                let _lock = acquire_serial_lock(&group, &config).expect("should acquire serial");

                let current = active_count.fetch_add(1, Ordering::SeqCst) + 1;
                max_concurrent.fetch_max(current, Ordering::SeqCst);

                thread::sleep(Duration::from_millis(HOLD_TIME_MS));

                active_count.fetch_sub(1, Ordering::SeqCst);
                completed.fetch_add(1, Ordering::SeqCst);
            })
        })
        .collect();

    // Give threads time to try acquiring locks
    thread::sleep(Duration::from_millis(30));

    // While exclusive is held, completed should still be 0
    assert_eq!(
        completed.load(Ordering::SeqCst),
        0,
        "serial locks should block while exclusive is held"
    );

    // Release exclusive lock
    active_count.fetch_sub(1, Ordering::SeqCst);
    drop(_exclusive);

    // Now threads should complete
    for handle in handles {
        handle.join().expect("thread should complete");
    }

    assert_eq!(
        completed.load(Ordering::SeqCst),
        3,
        "all threads should complete"
    );

    cleanup_config(&config);
}

// =============================================================================
// Max Parallel Tests
// =============================================================================

/// Verify that max_parallel limits concurrency to the specified value.
#[test]
fn test_max_parallel_limits_concurrency() {
    let config = create_test_config("max_parallel_limit");
    let config = Arc::new(config);

    let active_count = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));

    const MAX_PARALLEL: u32 = 3;
    const NUM_THREADS: usize = 10;
    const HOLD_TIME_MS: u64 = 30;

    let handles: Vec<_> = (0..NUM_THREADS)
        .map(|i| {
            let config = Arc::clone(&config);
            let active_count = Arc::clone(&active_count);
            let max_concurrent = Arc::clone(&max_concurrent);

            thread::spawn(move || {
                // Small delay to stagger starts
                thread::sleep(Duration::from_millis((i as u64 * 3) % 10));

                let _lock = acquire_parallel_lock("parallel_test", MAX_PARALLEL, &config)
                    .expect("should acquire parallel lock");

                // Increment active count and update max
                let current = active_count.fetch_add(1, Ordering::SeqCst) + 1;
                max_concurrent.fetch_max(current, Ordering::SeqCst);

                // Hold the lock
                thread::sleep(Duration::from_millis(HOLD_TIME_MS));

                active_count.fetch_sub(1, Ordering::SeqCst);
            })
        })
        .collect();

    for handle in handles {
        handle.join().expect("thread should complete");
    }

    // Max concurrent should be at most MAX_PARALLEL
    let max = max_concurrent.load(Ordering::SeqCst);
    assert!(
        max <= MAX_PARALLEL as usize,
        "max_parallel should limit to {}, but saw {}",
        MAX_PARALLEL,
        max
    );

    // But we should also see some parallelism (not just 1)
    // This might occasionally fail due to timing, but with 10 threads and 30ms hold,
    // we should see at least 2 concurrent
    assert!(
        max >= 2,
        "should have seen some parallel execution, but max was {}",
        max
    );

    cleanup_config(&config);
}

/// Verify that max_parallel=1 is effectively a serial lock.
#[test]
fn test_max_parallel_one_is_serial() {
    let config = create_test_config("max_parallel_one");
    let config = Arc::new(config);

    let active_count = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));

    const NUM_THREADS: usize = 5;
    const HOLD_TIME_MS: u64 = 20;

    let handles: Vec<_> = (0..NUM_THREADS)
        .map(|i| {
            let config = Arc::clone(&config);
            let active_count = Arc::clone(&active_count);
            let max_concurrent = Arc::clone(&max_concurrent);

            thread::spawn(move || {
                thread::sleep(Duration::from_millis((i as u64 * 2) % 8));

                let _lock = acquire_parallel_lock("serial_parallel_test", 1, &config)
                    .expect("should acquire lock");

                let current = active_count.fetch_add(1, Ordering::SeqCst) + 1;
                max_concurrent.fetch_max(current, Ordering::SeqCst);

                thread::sleep(Duration::from_millis(HOLD_TIME_MS));

                active_count.fetch_sub(1, Ordering::SeqCst);
            })
        })
        .collect();

    for handle in handles {
        handle.join().expect("thread should complete");
    }

    // With max_parallel=1, max concurrent should be 1
    let max = max_concurrent.load(Ordering::SeqCst);
    assert_eq!(
        max, 1,
        "max_parallel=1 should allow only 1 concurrent, but saw {}",
        max
    );

    cleanup_config(&config);
}

// =============================================================================
// Lock Cleanup Tests
// =============================================================================

/// Verify that locks are released when the guard is dropped.
#[test]
fn test_lock_cleanup_on_drop() {
    let config = create_test_config("lock_cleanup");

    // Acquire and immediately release a serial lock
    {
        let _lock = acquire_serial_lock("cleanup_group", &config).expect("should acquire lock");
        // Lock file should exist
        let lock_file = config.lock_dir.join("serial-cleanup_group.lock");
        assert!(lock_file.exists(), "lock file should exist while held");
    }
    // Guard dropped, lock released

    // Should be able to acquire again immediately
    let _lock2 = acquire_serial_lock("cleanup_group", &config).expect("should acquire lock again");

    cleanup_config(&config);
}

/// Verify that locks are released even when the test panics (through Drop trait).
#[test]
fn test_lock_cleanup_on_panic() {
    let config = create_test_config("panic_cleanup");
    let config_clone = config.clone();

    // Spawn a thread that will panic while holding a lock
    let handle = thread::spawn(move || {
        let _lock = acquire_serial_lock("panic_group", &config_clone).expect("should acquire lock");

        panic!("intentional panic for testing");
    });

    // Wait for the panic
    let result = handle.join();
    assert!(result.is_err(), "thread should have panicked");

    // The lock should have been released when the thread panicked
    // (because the guard was dropped during unwinding)
    // We should be able to acquire the lock now
    let _lock2 =
        acquire_serial_lock("panic_group", &config).expect("should acquire lock after panic");

    cleanup_config(&config);
}

/// Verify that TestLocks releases all locks when dropped.
#[test]
fn test_test_locks_releases_all_on_drop() {
    let config = create_test_config("test_locks_cleanup");

    {
        let test = ExternalTestDefinition {
            id: "multi_lock_test".to_string(),
            description: "Test with multiple constraints".to_string(),
            command: "echo".to_string(),
            serial_group: Some("multi_group".to_string()),
            max_parallel: Some(2),
            ..Default::default()
        };

        let locks = acquire_locks_for_test(&test, &config).expect("should acquire locks");

        // Should have acquired 2 locks (serial + parallel)
        assert_eq!(locks.len(), 2, "should have acquired 2 locks");
    }
    // All locks released

    // Should be able to acquire both again
    let test = ExternalTestDefinition {
        id: "multi_lock_test".to_string(),
        description: "Test with multiple constraints".to_string(),
        command: "echo".to_string(),
        serial_group: Some("multi_group".to_string()),
        max_parallel: Some(2),
        ..Default::default()
    };

    let locks2 = acquire_locks_for_test(&test, &config).expect("should acquire locks again");
    assert_eq!(locks2.len(), 2);

    cleanup_config(&config);
}

// =============================================================================
// acquire_locks_for_test Integration Tests
// =============================================================================

/// Verify that acquire_locks_for_test works correctly with various test definitions.
#[test]
fn test_acquire_locks_for_test_combinations() {
    let config = create_test_config("locks_for_test");

    // Test with no constraints - should acquire no locks
    let test_no_constraints = ExternalTestDefinition {
        id: "no_constraints".to_string(),
        description: "Test without constraints".to_string(),
        command: "echo".to_string(),
        ..Default::default()
    };
    let locks = acquire_locks_for_test(&test_no_constraints, &config).expect("should succeed");
    assert!(locks.is_empty(), "no constraints should acquire no locks");

    // Test with serial_group only
    let test_serial = ExternalTestDefinition {
        id: "serial_only".to_string(),
        description: "Test with serial group".to_string(),
        command: "echo".to_string(),
        serial_group: Some("serial_test".to_string()),
        ..Default::default()
    };
    let locks = acquire_locks_for_test(&test_serial, &config).expect("should succeed");
    assert_eq!(locks.len(), 1, "serial_group should acquire 1 lock");

    // Test with exclusive - should ignore serial_group
    let test_exclusive = ExternalTestDefinition {
        id: "exclusive_test".to_string(),
        description: "Test with exclusive".to_string(),
        command: "echo".to_string(),
        exclusive: true,
        serial_group: Some("ignored".to_string()),
        max_parallel: Some(2),
        ..Default::default()
    };
    let locks = acquire_locks_for_test(&test_exclusive, &config).expect("should succeed");
    assert_eq!(
        locks.len(),
        1,
        "exclusive should acquire only 1 lock (ignoring others)"
    );

    // Test with max_parallel only
    let test_parallel = ExternalTestDefinition {
        id: "parallel_only".to_string(),
        description: "Test with max_parallel".to_string(),
        command: "echo".to_string(),
        max_parallel: Some(3),
        ..Default::default()
    };
    let locks = acquire_locks_for_test(&test_parallel, &config).expect("should succeed");
    assert_eq!(locks.len(), 1, "max_parallel should acquire 1 lock");

    // Test with both serial_group and max_parallel
    let test_both = ExternalTestDefinition {
        id: "both_constraints".to_string(),
        description: "Test with both constraints".to_string(),
        command: "echo".to_string(),
        serial_group: Some("both_group".to_string()),
        max_parallel: Some(2),
        ..Default::default()
    };
    let locks = acquire_locks_for_test(&test_both, &config).expect("should succeed");
    assert_eq!(locks.len(), 2, "both constraints should acquire 2 locks");

    cleanup_config(&config);
}

// =============================================================================
// Timeout Tests
// =============================================================================

/// Verify that lock acquisition times out after the configured duration.
#[test]
fn test_lock_acquisition_timeout() {
    let mut config = create_test_config("timeout_test");
    config.timeout = Duration::from_millis(200);
    config.poll_interval = Duration::from_millis(20);

    // Hold a lock in the main thread
    let _held_lock = acquire_serial_lock("timeout_group", &config).expect("should acquire lock");

    // Try to acquire the same lock with a short timeout - should fail
    let start = Instant::now();
    let result = acquire_serial_lock("timeout_group", &config);
    let elapsed = start.elapsed();

    assert!(result.is_err(), "should timeout");
    if let Err(e) = result {
        assert_eq!(e.kind, LockErrorKind::Timeout, "should be timeout error");
        assert!(
            e.message.contains("timed out"),
            "message should mention timeout"
        );
    }

    // Should have waited approximately the timeout duration
    assert!(
        elapsed >= Duration::from_millis(150),
        "should have waited for timeout"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "should not have waited too long"
    );

    cleanup_config(&config);
}

// =============================================================================
// Edge Cases
// =============================================================================

/// Verify that max_parallel=0 acquires no lock (edge case).
#[test]
fn test_max_parallel_zero_no_lock() {
    let config = create_test_config("max_parallel_zero");

    let test = ExternalTestDefinition {
        id: "zero_parallel".to_string(),
        description: "Test with max_parallel=0".to_string(),
        command: "echo".to_string(),
        max_parallel: Some(0), // Edge case: 0 means no limit
        ..Default::default()
    };

    let locks = acquire_locks_for_test(&test, &config).expect("should succeed");
    assert!(
        locks.is_empty(),
        "max_parallel=0 should not acquire any lock"
    );

    cleanup_config(&config);
}

/// Verify that special characters in group names are handled correctly.
#[test]
fn test_special_characters_in_group_name() {
    let config = create_test_config("special_chars");

    // Group name with special characters
    let _lock = acquire_serial_lock("path/with/slashes", &config).expect("should handle slashes");
    drop(_lock);

    let _lock = acquire_serial_lock("name:with:colons", &config).expect("should handle colons");
    drop(_lock);

    let _lock = acquire_serial_lock("spaces and symbols!@#", &config)
        .expect("should handle spaces and symbols");

    cleanup_config(&config);
}

/// Verify that very long group names are handled correctly.
#[test]
fn test_long_group_name() {
    let config = create_test_config("long_name");

    let long_name = "a".repeat(200);
    let _lock = acquire_serial_lock(&long_name, &config).expect("should handle long name");

    cleanup_config(&config);
}
