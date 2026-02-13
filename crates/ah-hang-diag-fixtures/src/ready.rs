// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ready signaling protocol for fixture binaries.
//!
//! Each fixture binary must signal when it has reached the stuck state by calling
//! [`signal_ready()`]. This allows the test harness to know when the fixture is
//! ready to be diagnosed.
//!
//! The ready signal is sent in two ways:
//! 1. Print "READY\n" to stdout (always)
//! 2. Write "READY\n" to a file specified by the `READY_FILE` environment variable (if set)
//!
//! # Example
//!
//! ```no_run
//! use ah_hang_diag_fixtures::signal_ready;
//!
//! // ... setup code ...
//!
//! // Signal ready before entering the stuck state
//! signal_ready();
//!
//! // ... enter stuck state (e.g., blocking read) ...
//! ```

use std::fs;
use std::io::{self, Write};

/// The ready signal string that fixtures print to indicate they've reached the stuck state.
pub const READY_SIGNAL: &str = "READY\n";

/// Environment variable name for the optional ready file path.
pub const READY_FILE_ENV: &str = "READY_FILE";

/// Signals that the fixture has reached its stuck state and is ready for diagnosis.
///
/// This function performs two operations:
/// 1. Prints "READY\n" to stdout and flushes the output.
/// 2. If the `READY_FILE` environment variable is set, writes "READY\n" to that file.
///
/// The function is designed to be resilient - it ignores errors from file writes
/// since the stdout signal is the primary communication channel.
///
/// # Panics
///
/// This function does not panic. All I/O errors are silently ignored to ensure
/// the fixture continues to its stuck state even if signaling fails.
pub fn signal_ready() {
    // Write to stdout directly (primary signal)
    //
    // We use write_all instead of print! because the clippy config disallows
    // print!/println! macros. This is intentional output for the fixture protocol,
    // not debugging output.
    {
        let mut stdout = io::stdout();
        // Write the ready signal
        let _ = stdout.write_all(READY_SIGNAL.as_bytes());
        // Flush stdout to ensure the signal is sent immediately
        let _ = stdout.flush();
    }

    // Optionally write to a file (secondary signal for test harness)
    if let Ok(path) = std::env::var(READY_FILE_ENV) {
        // Ignore write errors - the file signal is optional
        let _ = fs::write(&path, READY_SIGNAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use tempfile::tempdir;

    /// Tests that signal_ready writes to the ready file when READY_FILE is set.
    #[test]
    fn test_signal_ready_writes_to_file() {
        let dir = tempdir().expect("Failed to create temp dir");
        let ready_file = dir.path().join("ready");

        // Set the environment variable
        env::set_var(READY_FILE_ENV, ready_file.as_os_str());

        // Call signal_ready
        signal_ready();

        // Verify the file was written
        let contents = fs::read_to_string(&ready_file).expect("Failed to read ready file");
        assert_eq!(contents, READY_SIGNAL);

        // Clean up environment variable
        env::remove_var(READY_FILE_ENV);
    }

    /// Tests that the ready signal constant is correct.
    #[test]
    fn test_ready_signal_constant() {
        assert_eq!(READY_SIGNAL, "READY\n");
    }

    /// Tests that the environment variable name is correct.
    #[test]
    fn test_ready_file_env_constant() {
        assert_eq!(READY_FILE_ENV, "READY_FILE");
    }
}
