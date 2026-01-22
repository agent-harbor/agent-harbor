// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Allow eprintln! for error messages - this is a CLI test program whose purpose is to
// produce output. Error messages on stderr are expected behavior.
#![allow(clippy::disallowed_methods)]

//! P1: test-exit - A test program that exits with a configurable exit code
//!
//! This program is used for testing RAN label coloring and pipeline segment exit codes.
//! It optionally prints a message to stdout, sleeps for a specified duration, and then
//! exits with the given exit code.
//!
//! # Usage
//!
//! ```bash
//! test-exit [--code N] [--delay MS] [--message TEXT]
//! ```
//!
//! # Arguments
//!
//! - `--code N`: Exit with code N (default: 0)
//! - `--delay MS`: Sleep for MS milliseconds before exiting (default: 0)
//! - `--message TEXT`: Print TEXT to stdout before exiting

use std::io::{self, Write};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use clap::Parser;

/// A test program that exits with a configurable exit code after optional delay.
///
/// Used for testing:
/// - RAN label success/failure coloring in the TUI
/// - Pipeline segment exit code propagation
/// - Exit code display in tool execution cards
#[derive(Parser, Debug)]
#[command(name = "test-exit")]
#[command(about = "Exit with a configurable exit code after optional delay")]
struct Args {
    /// Exit code to return (default: 0 = success)
    #[arg(long, default_value = "0")]
    code: u8,

    /// Delay in milliseconds before exiting (default: 0 = immediate)
    #[arg(long, default_value = "0")]
    delay: u64,

    /// Message to print to stdout before exiting
    #[arg(long)]
    message: Option<String>,
}

fn main() -> ExitCode {
    let args = Args::parse();

    // Print message to stdout if provided, then flush to ensure it's captured
    if let Some(msg) = &args.message {
        // Use writeln! to avoid clippy::print_stdout warning in test utilities
        let stdout = io::stdout();
        let mut handle = stdout.lock();
        if let Err(e) = writeln!(handle, "{}", msg) {
            // If we can't write to stdout, log to stderr but don't change exit code
            eprintln!("test-exit: failed to write message to stdout: {}", e);
        }
        // Explicitly flush to ensure output is captured by trace systems
        if let Err(e) = handle.flush() {
            eprintln!("test-exit: failed to flush stdout: {}", e);
        }
    }

    // Sleep for the specified delay (if any)
    if args.delay > 0 {
        thread::sleep(Duration::from_millis(args.delay));
    }

    // Exit with the specified code
    ExitCode::from(args.code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_args_default_values() {
        // Verify default argument parsing
        let args = Args::parse_from(["test-exit"]);
        assert_eq!(args.code, 0);
        assert_eq!(args.delay, 0);
        assert!(args.message.is_none());
    }

    #[test]
    fn test_args_custom_values() {
        let args = Args::parse_from([
            "test-exit",
            "--code",
            "42",
            "--delay",
            "100",
            "--message",
            "hello",
        ]);
        assert_eq!(args.code, 42);
        assert_eq!(args.delay, 100);
        assert_eq!(args.message.as_deref(), Some("hello"));
    }
}
