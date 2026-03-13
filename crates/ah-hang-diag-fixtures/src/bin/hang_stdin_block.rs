// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Blocks on TTY/stdin read.
//!
//! This fixture enters a blocked state by reading from stdin, which causes
//! the process to wait for input that will never arrive (when stdin is a pipe
//! with no writer).
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::Interactive` when
//! stdin is connected to a TTY, or `BlockedCategory::FileIO` when stdin is a pipe.
//!
//! # Indicators
//!
//! - Process state: `S` (interruptible sleep)
//! - Syscall: `read`
//! - File descriptor: `/dev/pts/*` (TTY) or `pipe:*`

use ah_hang_diag_fixtures::signal_ready;
use std::io::{self, Read};

fn main() {
    // Signal that we're about to enter the blocked state
    signal_ready();

    // Block indefinitely on stdin read
    // This will block until input is available, which won't happen
    // when stdin is a pipe with no writer
    let mut buffer = [0u8; 1024];
    let _ = io::stdin().read(&mut buffer);
}
