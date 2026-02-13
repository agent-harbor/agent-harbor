// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Two-thread mutex deadlock.
//!
//! This fixture creates a classic deadlock scenario with two threads and two mutexes:
//! - Thread A holds mutex1 and waits for mutex2
//! - Thread B holds mutex2 and waits for mutex1
//!
//! This is a deterministic deadlock that will never resolve.
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::DeadlockOrContention`.
//!
//! # Indicators
//!
//! - Process state: Multiple threads in `S` (interruptible sleep)
//! - Syscall: `futex` with FUTEX_WAIT operation
//! - wchan: `futex_wait_queue` or similar
//! - Stack traces show both threads waiting on mutex locks

use ah_hang_diag_fixtures::signal_ready;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

fn main() {
    // Create two mutexes that will be used in the deadlock
    let mutex1 = Arc::new(Mutex::new(()));
    let mutex2 = Arc::new(Mutex::new(()));

    // Clone references for the threads
    let mutex1_clone = Arc::clone(&mutex1);
    let mutex2_clone = Arc::clone(&mutex2);

    // Barrier to synchronize the threads for deterministic deadlock
    // We use a simple approach: each thread acquires its first lock,
    // then sleeps briefly, then tries to acquire the second lock.

    // Thread A: acquire mutex1, then try to acquire mutex2
    let thread_a = thread::spawn(move || {
        let _guard1 = mutex1_clone.lock();
        // Small sleep to ensure thread B has acquired mutex2
        thread::sleep(Duration::from_millis(50));
        // This will block forever - mutex2 is held by thread B
        let _guard2 = mutex2_clone.lock();
    });

    // Thread B: acquire mutex2, then try to acquire mutex1
    let thread_b = thread::spawn(move || {
        let _guard2 = mutex2.lock();
        // Small sleep to ensure thread A has acquired mutex1
        thread::sleep(Duration::from_millis(50));
        // This will block forever - mutex1 is held by thread A
        let _guard1 = mutex1.lock();
    });

    // Wait for both threads to enter their first lock
    // This ensures the deadlock is established before signaling ready
    thread::sleep(Duration::from_millis(100));

    // Signal that the deadlock is now established
    signal_ready();

    // Wait forever - the threads will never complete due to deadlock
    let _ = thread_a.join();
    let _ = thread_b.join();
}
