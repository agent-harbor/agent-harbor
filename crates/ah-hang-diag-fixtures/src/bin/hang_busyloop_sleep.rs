// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Loop with small sleep (simulates polling).
//!
//! This fixture simulates a polling loop that checks a condition repeatedly
//! with small sleeps between checks. This pattern is common in code that
//! busy-waits for a condition that will never become true.
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::WaitingForEvent`:
//! it sleeps between checks and uses no CPU, so it is not a busy loop
//! (`specs/Agent-Anti-Halting.md` § "What a busy loop is").
//!
//! # Indicators
//!
//! - Process state: alternates between `R` (running) and `S` (sleeping)
//! - Low-to-moderate CPU usage (periodic spikes)
//! - Syscall: `nanosleep` or `clock_nanosleep`
//! - Stack traces show sleep-related functions

use ah_hang_diag_fixtures::signal_ready;
use std::hint::black_box;
use std::thread;
use std::time::Duration;

fn main() {
    // Signal ready before entering the polling loop
    signal_ready();

    // Simulated condition that will never become true
    let condition_met = false;

    // Polling loop with small sleeps
    // This pattern simulates code like:
    //   while !condition { std::thread::sleep(...); }
    loop {
        // Check condition (which will never be true)
        if condition_met {
            break;
        }

        // Do some "work" between sleeps
        let mut x = 0u32;
        for i in 0..1000 {
            x = x.wrapping_add(i);
        }
        black_box(x);

        // Small sleep to avoid pure busy-wait
        // 10ms is a common polling interval
        thread::sleep(Duration::from_millis(10));
    }
}
