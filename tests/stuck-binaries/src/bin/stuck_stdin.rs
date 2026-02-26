// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Process waiting for stdin input.
//!
//! This binary simulates a command that blocks waiting for user input on stdin.
//! It's the most basic form of interactive hang.
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::Interactive`.
//!
//! # Expected Anti-Halting Behavior
//!
//! When detected:
//! 1. Process should be moved to background (not terminated immediately)
//! 2. Agent should receive feedback with interaction commands
//! 3. Feedback should mention the process is waiting for input
//!
//! # Indicators
//!
//! - Process state: `S` (interruptible sleep)
//! - Syscall: `read(0, ...)` - reading from stdin (fd 0)
//! - FD 0 is a TTY or pipe

use ah_hang_diag_fixtures::signal_ready;
use std::io::{self, Read, Write};

fn main() {
    // Print a prompt to simulate an interactive command
    let _ = io::stdout().write_all(b"Enter your name: ");
    let _ = io::stdout().flush();

    // Signal that we're about to enter the blocked state
    signal_ready();

    // Block indefinitely on stdin read
    // This will block until input is available
    let mut buffer = [0u8; 1024];
    let _ = io::stdin().read(&mut buffer);
}
