// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Repeated failing command simulation.
//!
//! This binary simulates a command that repeatedly fails with the same error,
//! which is used to test the agent loop detection mechanism. The loop detector
//! identifies when an agent keeps retrying the same failing command.
//!
//! # Expected Detection Mechanism
//!
//! Unlike other stuck binaries, this one is NOT detected by hang diagnosis
//! (the process exits quickly with an error). Instead, it's detected by the
//! loop detector when the agent repeatedly invokes it.
//!
//! # Expected Anti-Halting Behavior
//!
//! When the loop detector identifies repeated failures:
//! 1. Feedback should explain the repeated failure pattern
//! 2. Recommendations should suggest:
//!    - Different approach to solve the problem
//!    - Debugging the root cause
//!    - Stopping the retry loop
//!
//! # Real-World Context
//!
//! Agent loops can occur when:
//! - A command fails due to missing dependencies
//! - The agent keeps trying the same fix that doesn't work
//! - Permission issues that require different approaches
//! - Version incompatibilities
//!
//! # Usage
//!
//! Run with optional arguments:
//! - No args: fails with exit code 1
//! - `--error <msg>`: customizes the error message
//! - `--exit-code <N>`: customizes the exit code
//!
//! # Indicators (for loop detector, not hang diagnosis)
//!
//! - Same command executed multiple times
//! - Same error output each time
//! - Short execution time before failure

use std::io::{self, Write};

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // Parse optional arguments
    let mut error_msg = "Error: Operation failed - cannot find required resource".to_string();
    let mut exit_code = 1;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--error" => {
                if i + 1 < args.len() {
                    error_msg = args[i + 1].clone();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--exit-code" => {
                if i + 1 < args.len() {
                    if let Ok(code) = args[i + 1].parse() {
                        exit_code = code;
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    // Write the error message to stderr (consistent with real failing commands)
    let _ = io::stderr().write_all(error_msg.as_bytes());
    let _ = io::stderr().write_all(b"\n");
    let _ = io::stderr().flush();

    // Exit with the specified error code
    std::process::exit(exit_code);
}
