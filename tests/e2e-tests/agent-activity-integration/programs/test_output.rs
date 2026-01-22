// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! P2: test-output - A test program that produces configurable stdout/stderr output
//!
//! This program generates known output patterns for testing output capture, size indicators,
//! stderr gutter highlighting, and large output handling.
//!
//! # Usage
//!
//! ```bash
//! test-output [--stdout TEXT] [--stderr TEXT] [--stdout-lines N] [--stderr-lines N]
//!             [--stdout-bytes N] [--stderr-bytes N] [--exit-code N]
//! ```
//!
//! # Arguments
//!
//! - `--stdout TEXT`: Print literal TEXT to stdout
//! - `--stderr TEXT`: Print literal TEXT to stderr
//! - `--stdout-lines N`: Generate N numbered lines to stdout (e.g., "stdout line 1")
//! - `--stderr-lines N`: Generate N numbered lines to stderr (e.g., "stderr line 1")
//! - `--stdout-bytes N`: Generate exactly N bytes to stdout
//! - `--stderr-bytes N`: Generate exactly N bytes to stderr
//! - `--exit-code N`: Exit with code N (default: 0)

use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;

/// A test program that produces configurable stdout/stderr output.
///
/// Used for testing:
/// - Output size indicator display (e.g., "15K")
/// - Stderr gutter highlighting in output modal
/// - Large output handling and truncation
/// - Output capture accuracy
#[derive(Parser, Debug)]
#[command(name = "test-output")]
#[command(about = "Generate configurable stdout/stderr output with known patterns")]
struct Args {
    /// Print literal text to stdout
    #[arg(long)]
    stdout: Option<String>,

    /// Print literal text to stderr
    #[arg(long)]
    stderr: Option<String>,

    /// Generate N numbered lines to stdout (e.g., "stdout line 1\nstdout line 2\n...")
    #[arg(long, value_name = "N")]
    stdout_lines: Option<usize>,

    /// Generate N numbered lines to stderr (e.g., "stderr line 1\nstderr line 2\n...")
    #[arg(long, value_name = "N")]
    stderr_lines: Option<usize>,

    /// Generate exactly N bytes to stdout (repeating pattern: "0123456789")
    #[arg(long, value_name = "N")]
    stdout_bytes: Option<usize>,

    /// Generate exactly N bytes to stderr (repeating pattern: "ABCDEFGHIJ")
    #[arg(long, value_name = "N")]
    stderr_bytes: Option<usize>,

    /// Exit code to return (default: 0 = success)
    #[arg(long, default_value = "0")]
    exit_code: u8,
}

/// Generates exactly `n` bytes using a deterministic repeating pattern.
///
/// The pattern ensures reproducible output for testing. Different patterns
/// are used for stdout vs stderr to distinguish them in captured output.
fn generate_bytes(n: usize, pattern: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(n);
    let mut pattern_iter = pattern.iter().cycle();
    for _ in 0..n {
        result.push(*pattern_iter.next().unwrap());
    }
    result
}

fn main() -> ExitCode {
    let args = Args::parse();

    let stdout = io::stdout();
    let mut stdout_handle = stdout.lock();
    let stderr = io::stderr();
    let mut stderr_handle = stderr.lock();

    // 1. Print literal text to stdout if provided
    if let Some(text) = &args.stdout {
        if let Err(e) = writeln!(stdout_handle, "{}", text) {
            let _ = writeln!(
                stderr_handle,
                "test-output: failed to write to stdout: {}",
                e
            );
        }
    }

    // 2. Print literal text to stderr if provided
    if let Some(text) = &args.stderr {
        if writeln!(stderr_handle, "{}", text).is_err() {
            // Can't write to stderr either, just exit
            return ExitCode::from(1);
        }
    }

    // 3. Generate numbered lines to stdout if requested
    if let Some(n) = args.stdout_lines {
        for i in 1..=n {
            if let Err(e) = writeln!(stdout_handle, "stdout line {}", i) {
                let _ = writeln!(
                    stderr_handle,
                    "test-output: failed to write stdout line {}: {}",
                    i, e
                );
                break;
            }
        }
    }

    // 4. Generate numbered lines to stderr if requested
    if let Some(n) = args.stderr_lines {
        for i in 1..=n {
            if writeln!(stderr_handle, "stderr line {}", i).is_err() {
                // Can't report error to stderr, just exit
                return ExitCode::from(1);
            }
        }
    }

    // 5. Generate exact byte count to stdout if requested
    // Uses pattern "0123456789" (digits) for easy verification
    if let Some(n) = args.stdout_bytes {
        let pattern = b"0123456789";
        let bytes = generate_bytes(n, pattern);
        if let Err(e) = stdout_handle.write_all(&bytes) {
            let _ = writeln!(
                stderr_handle,
                "test-output: failed to write {} bytes to stdout: {}",
                n, e
            );
        }
    }

    // 6. Generate exact byte count to stderr if requested
    // Uses pattern "ABCDEFGHIJ" (letters) to distinguish from stdout pattern
    if let Some(n) = args.stderr_bytes {
        let pattern = b"ABCDEFGHIJ";
        let bytes = generate_bytes(n, pattern);
        if stderr_handle.write_all(&bytes).is_err() {
            // Can't report error to stderr, just exit
            return ExitCode::from(1);
        }
    }

    // Flush both streams to ensure all output is captured
    let _ = stdout_handle.flush();
    let _ = stderr_handle.flush();

    ExitCode::from(args.exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_bytes_exact_count() {
        let pattern = b"0123456789";

        // Test exact pattern length
        let result = generate_bytes(10, pattern);
        assert_eq!(result.len(), 10);
        assert_eq!(result, b"0123456789");

        // Test partial pattern
        let result = generate_bytes(5, pattern);
        assert_eq!(result.len(), 5);
        assert_eq!(result, b"01234");

        // Test multiple pattern repetitions
        let result = generate_bytes(25, pattern);
        assert_eq!(result.len(), 25);
        assert_eq!(result, b"0123456789012345678901234");

        // Test zero bytes
        let result = generate_bytes(0, pattern);
        assert_eq!(result.len(), 0);
    }

    #[test]
    fn test_args_default_values() {
        let args = Args::parse_from(["test-output"]);
        assert!(args.stdout.is_none());
        assert!(args.stderr.is_none());
        assert!(args.stdout_lines.is_none());
        assert!(args.stderr_lines.is_none());
        assert!(args.stdout_bytes.is_none());
        assert!(args.stderr_bytes.is_none());
        assert_eq!(args.exit_code, 0);
    }

    #[test]
    fn test_args_custom_values() {
        let args = Args::parse_from([
            "test-output",
            "--stdout",
            "hello",
            "--stderr",
            "error",
            "--stdout-lines",
            "10",
            "--stderr-lines",
            "5",
            "--stdout-bytes",
            "1024",
            "--stderr-bytes",
            "512",
            "--exit-code",
            "42",
        ]);
        assert_eq!(args.stdout.as_deref(), Some("hello"));
        assert_eq!(args.stderr.as_deref(), Some("error"));
        assert_eq!(args.stdout_lines, Some(10));
        assert_eq!(args.stderr_lines, Some(5));
        assert_eq!(args.stdout_bytes, Some(1024));
        assert_eq!(args.stderr_bytes, Some(512));
        assert_eq!(args.exit_code, 42);
    }
}
