// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Password prompt simulation.
//!
//! This binary simulates a command that prompts for a password, such as:
//! - `sudo` commands
//! - SSH connections
//! - Database clients (mysql, psql)
//! - Git operations requiring credentials
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::Interactive`.
//!
//! # Expected Anti-Halting Behavior
//!
//! When detected:
//! 1. Process should be moved to background
//! 2. Agent should receive feedback mentioning password prompt
//! 3. Recommendations should include:
//!    - Using credential helpers
//!    - SSH keys instead of passwords
//!    - Environment variables for secrets
//!
//! # Indicators
//!
//! - Process state: `S` (interruptible sleep)
//! - Syscall: `read(0, ...)` - reading from stdin
//! - Last output contains "password" or similar prompt patterns

use ah_hang_diag_fixtures::signal_ready;
use std::io::{self, Read, Write};

fn main() {
    // Simulate a typical password prompt
    // This pattern is recognized by the anti-halting system's output analysis
    let _ = io::stderr().write_all(b"Password: ");
    let _ = io::stderr().flush();

    // Signal that we're about to enter the blocked state
    signal_ready();

    // Block indefinitely waiting for password input
    // Real password prompts typically disable echo, but we just read stdin
    let mut buffer = [0u8; 256];
    let _ = io::stdin().read(&mut buffer);
}
