// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Infinite CPU-bound loop.
//!
//! This binary enters an infinite loop that consumes 100% of one CPU core.
//! It represents a busy-wait or infinite loop bug that makes no progress.
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::BusyLoop`.
//!
//! # Expected Anti-Halting Behavior
//!
//! When detected:
//! 1. Process should be terminated (busy loops waste resources)
//! 2. Agent should receive feedback about the busy loop
//! 3. Recommendations should include:
//!    - Adding proper termination conditions
//!    - Using proper wait/sleep primitives
//!    - Reviewing loop logic for bugs
//!
//! # Real-World Context
//!
//! Busy loops can occur from:
//! - Infinite loops due to logic errors
//! - Polling without sleep
//! - Accidental removal of break conditions
//! - Pathological input causing non-terminating algorithms
//!
//! # Indicators
//!
//! - Process state: `R` (running)
//! - High CPU usage (near 100% on one core)
//! - No syscalls being made (process is not blocked)
//! - Stack samples show same instruction pointer region

use ah_hang_diag_fixtures::signal_ready;
use std::hint::black_box;

fn main() {
    // Signal ready before entering the busy loop
    signal_ready();

    // Infinite CPU-bound loop
    // We use black_box to prevent the compiler from optimizing this away
    let mut counter: u64 = 0;
    loop {
        counter = counter.wrapping_add(1);
        black_box(counter);
    }
}
