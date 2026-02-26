// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Resource exhaustion / limit hit simulation.
//!
//! This binary simulates a process that gets stuck waiting for system resources.
//! It creates a semaphore-like scenario where the process waits on a resource
//! that will never become available.
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::ResourceWait`.
//!
//! # Expected Anti-Halting Behavior
//!
//! When detected:
//! 1. Process should be terminated after timeout
//! 2. Agent should receive feedback about resource exhaustion
//! 3. Recommendations should include:
//!    - Checking system resource limits (ulimit)
//!    - Monitoring resource usage
//!    - Using resource pools with timeouts
//!
//! # Real-World Context
//!
//! This simulates scenarios like:
//! - File descriptor limit exhaustion
//! - Thread pool exhaustion
//! - Semaphore wait with no signaler
//! - Memory allocation failure with retry loop
//!
//! # Implementation Note
//!
//! We simulate this using a condvar wait that will never be signaled,
//! which is similar to semaphore-based resource waiting.
//!
//! # Indicators
//!
//! - Process state: `S` (interruptible sleep)
//! - Syscall: `futex` (for condvar/mutex)
//! - wchan: related to condition variable wait

use ah_hang_diag_fixtures::signal_ready;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

fn main() {
    // Create a condition variable to simulate resource waiting
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let pair_clone = Arc::clone(&pair);

    // Spawn a thread that will wait on the condition variable
    // (simulating waiting for a resource that never becomes available)
    let waiter_thread = thread::spawn(move || {
        let (lock, cvar) = &*pair_clone;

        // Acquire the mutex
        let guard = match lock.lock() {
            Ok(g) => g,
            Err(_) => return,
        };

        // Wait on the condition variable
        // This will block forever since no one will signal it
        let _result = cvar.wait(guard);
    });

    // Give the waiter thread time to start waiting
    thread::sleep(Duration::from_millis(50));

    // Signal that we're now in the stuck state
    signal_ready();

    // Wait for the waiter thread (which will never complete)
    let _ = waiter_thread.join();
}
