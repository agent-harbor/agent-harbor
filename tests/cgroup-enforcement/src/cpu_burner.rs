// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CPU burner program to test CPU limit enforcement
//! This program performs CPU-intensive computations
//! to trigger cgroup CPU throttling.
//!
//! SAFETY: This program only performs the CPU attack when run inside
//! the sandbox with the SANDBOX_TEST_MODE environment variable set.

use cgroup_enforcement_tests::{
    CPU_BURNER_CEILING_ENV, CPU_BURNER_HARD_CEILING_MILLIS, HELPER_ERROR_EXIT_CODE,
    SAFETY_CEILING_EXIT_CODE, downward_only_ceiling,
};
use std::time::{Duration, Instant};
use tracing::{error, info, warn};

const SANDBOX_TEST_ENV: &str = "SANDBOX_TEST_MODE";

fn main() {
    // Safety check: only run the attack if we're in a sandboxed test environment
    if std::env::var(SANDBOX_TEST_ENV).is_err() {
        warn!("Safety: cpu_burner should only be run inside the sandbox for testing.");
        warn!(
            "Set {} environment variable to enable the attack.",
            SANDBOX_TEST_ENV
        );
        warn!("This prevents accidental CPU exhaustion during development.");
        std::process::exit(1);
    }

    let _ = tracing_subscriber::fmt::try_init();
    let safety_ceiling =
        match downward_only_ceiling(CPU_BURNER_CEILING_ENV, CPU_BURNER_HARD_CEILING_MILLIS) {
            Ok(milliseconds) => Duration::from_millis(milliseconds),
            Err(message) => {
                error!(%message, "invalid CPU burner safety configuration");
                std::process::exit(HELPER_ERROR_EXIT_CODE);
            }
        };
    info!(
        safety_ceiling_millis = safety_ceiling.as_millis(),
        "running in sandbox test mode - proceeding with bounded CPU pressure"
    );

    let start_time = Instant::now();
    let mut iterations = 0u64;

    loop {
        // Perform CPU-intensive work
        let mut result = 0u64;
        for i in 0..100000 {
            result = result.wrapping_add(i * i);
            result = result.wrapping_mul(31);
            result = result.wrapping_add(0x123456789ABCDEF);
        }

        iterations += 1;

        // Report progress every 100 iterations
        if iterations.is_multiple_of(100) {
            let elapsed = start_time.elapsed();
            info!(
                "Completed {} iterations in {:.2}s (avg: {:.0} iter/s)",
                iterations,
                elapsed.as_secs_f64(),
                iterations as f64 / elapsed.as_secs_f64()
            );
        }

        if start_time.elapsed() >= safety_ceiling {
            error!(
                safety_ceiling_millis = safety_ceiling.as_millis(),
                iterations,
                "CPU_BURNER_SAFETY_CEILING_REACHED: configured cgroup was not proven before the deadline"
            );
            std::process::exit(SAFETY_CEILING_EXIT_CODE);
        }
    }
}
