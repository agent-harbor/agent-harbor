// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Output flood simulation (equivalent to `find /`).
//!
//! This binary produces excessive output to stdout, simulating commands like:
//! - `find /` (lists entire filesystem)
//! - `cat` on a very large file
//! - Debug logging without proper filtering
//!
//! # Expected Classification
//!
//! This should trigger the OutputGuard mechanism before hang diagnosis,
//! but if it reaches hang diagnosis, it may be classified as `BusyLoop`
//! due to continuous CPU activity with no blocking syscalls.
//!
//! # Expected Anti-Halting Behavior
//!
//! When detected (by OutputGuard):
//! 1. Output should be truncated after reaching limit
//! 2. Process should be terminated or warned
//! 3. Agent should receive feedback about output overflow
//! 4. Recommendations should include:
//!    - Using filters (grep, head, etc.)
//!    - Redirecting to file
//!    - Using more specific paths/patterns
//!
//! # Real-World Context
//!
//! Output floods are problematic because:
//! - They consume memory in buffers
//! - They flood agent context windows
//! - They make it hard to find useful information
//! - They can cause UI/terminal hangs
//!
//! # Indicators
//!
//! - Continuous stdout output
//! - Output rate exceeding configured threshold
//! - Total output size exceeding configured limit

use ah_hang_diag_fixtures::signal_ready;
use std::io::{self, Write};

fn main() {
    // Signal ready before starting the output flood
    signal_ready();

    // Generate continuous output simulating `find /` or similar
    // Each line simulates a file path being listed
    let mut stdout = io::stdout();
    let mut counter: u64 = 0;

    loop {
        // Generate a simulated file path
        let path = format!(
            "/usr/lib/python3.11/site-packages/module_{}/submodule_{}/file_{}.py\n",
            counter / 10000,
            (counter / 100) % 100,
            counter % 100
        );

        // Write to stdout, exit if we can't write (pipe closed)
        if stdout.write_all(path.as_bytes()).is_err() {
            break;
        }

        // Occasional flush to ensure output is visible
        if counter.is_multiple_of(1000) {
            let _ = stdout.flush();
        }

        counter = counter.wrapping_add(1);
    }
}
