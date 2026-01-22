// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! P8: test-pipeline-filter - A filter program for use in pipelines
//!
//! This program reads lines from stdin, optionally transforms them, and writes
//! to stdout. It supports prefix addition, uppercase conversion, and pattern-based
//! failure for testing pipeline segment execution and failure propagation.
//!
//! # Usage
//!
//! ```bash
//! test-pipeline-filter [--prefix TEXT] [--uppercase] [--exit-code N] [--fail-on PATTERN]
//! ```
//!
//! # Arguments
//!
//! - `--prefix TEXT`: Prefix each output line with TEXT
//! - `--uppercase`: Convert output to uppercase
//! - `--exit-code N`: Exit with code N after processing all input (default: 0)
//! - `--fail-on PATTERN`: Exit with code 1 when a line contains PATTERN
//!   - Used for testing mid-pipeline failures
//!
//! # Transformation Order
//!
//! Transformations are applied in this order:
//! 1. Uppercase (if --uppercase)
//! 2. Prefix (if --prefix)
//!
//! # Examples
//!
//! ```bash
//! echo "hello\nworld" | test-pipeline-filter --prefix ">> " --uppercase
//! # Output:
//! # >> HELLO
//! # >> WORLD
//!
//! echo "line 1\nline 2\nline 3" | test-pipeline-filter --fail-on "line 2"
//! # Output:
//! # line 1
//! # (exits with code 1)
//! ```

use std::io::{self, BufRead, Write};
use std::process::ExitCode;

use clap::Parser;

/// A filter program for use in pipelines, supporting transformations and failure conditions.
///
/// Used for testing:
/// - Pipeline segment execution
/// - Mid-pipeline failure propagation
/// - Per-command exit code coloring
#[derive(Parser, Debug)]
#[command(name = "test-pipeline-filter")]
#[command(about = "Filter stdin to stdout with optional transformations")]
struct Args {
    /// Prefix to add to each output line
    #[arg(long)]
    prefix: Option<String>,

    /// Convert output to uppercase
    #[arg(long, default_value = "false")]
    uppercase: bool,

    /// Exit code after processing all input (default: 0)
    #[arg(long, default_value = "0")]
    exit_code: u8,

    /// Exit with code 1 when a line contains this pattern (for testing mid-pipeline failures)
    #[arg(long)]
    fail_on: Option<String>,
}

/// Transform a line according to the specified options
fn transform_line(line: &str, uppercase: bool, prefix: Option<&str>) -> String {
    let mut result = if uppercase {
        line.to_uppercase()
    } else {
        line.to_string()
    };

    if let Some(p) = prefix {
        result = format!("{}{}", p, result);
    }

    result
}

fn main() -> ExitCode {
    let args = Args::parse();

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut stdout_handle = stdout.lock();
    let stderr = io::stderr();
    let mut stderr_handle = stderr.lock();

    // Process stdin line by line
    for line_result in stdin.lock().lines() {
        let line = match line_result {
            Ok(l) => l,
            Err(e) => {
                let _ = writeln!(
                    stderr_handle,
                    "test-pipeline-filter: failed to read line: {}",
                    e
                );
                return ExitCode::from(1);
            }
        };

        // Check for fail-on pattern before transformation
        // This allows matching on the original input
        if let Some(ref pattern) = args.fail_on {
            if line.contains(pattern) {
                // Fail without outputting the matching line
                // This simulates a filter that rejects certain content
                let _ = writeln!(
                    stderr_handle,
                    "test-pipeline-filter: pattern '{}' matched, exiting with code 1",
                    pattern
                );
                return ExitCode::from(1);
            }
        }

        // Transform the line
        let transformed = transform_line(&line, args.uppercase, args.prefix.as_deref());

        // Write to stdout
        if let Err(e) = writeln!(stdout_handle, "{}", transformed) {
            // Broken pipe is common when downstream consumer closes early
            // This is not an error condition for a filter
            if e.kind() == io::ErrorKind::BrokenPipe {
                return ExitCode::from(0);
            }
            let _ = writeln!(
                stderr_handle,
                "test-pipeline-filter: failed to write line: {}",
                e
            );
            return ExitCode::from(1);
        }

        // Flush to ensure output is captured in order
        if let Err(e) = stdout_handle.flush() {
            if e.kind() == io::ErrorKind::BrokenPipe {
                return ExitCode::from(0);
            }
            let _ = writeln!(
                stderr_handle,
                "test-pipeline-filter: failed to flush: {}",
                e
            );
            return ExitCode::from(1);
        }
    }

    ExitCode::from(args.exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_transform_line_no_transform() {
        assert_eq!(transform_line("hello world", false, None), "hello world");
    }

    #[test]
    fn test_transform_line_uppercase() {
        assert_eq!(transform_line("hello world", true, None), "HELLO WORLD");
    }

    #[test]
    fn test_transform_line_prefix() {
        assert_eq!(
            transform_line("hello world", false, Some(">> ")),
            ">> hello world"
        );
    }

    #[test]
    fn test_transform_line_both() {
        // Uppercase first, then prefix
        assert_eq!(
            transform_line("hello world", true, Some(">> ")),
            ">> HELLO WORLD"
        );
    }

    #[test]
    fn test_transform_line_empty() {
        assert_eq!(transform_line("", false, None), "");
        assert_eq!(transform_line("", true, None), "");
        assert_eq!(transform_line("", false, Some(">> ")), ">> ");
        assert_eq!(transform_line("", true, Some(">> ")), ">> ");
    }

    #[test]
    fn test_args_default_values() {
        let args = Args::parse_from(["test-pipeline-filter"]);
        assert!(args.prefix.is_none());
        assert!(!args.uppercase);
        assert_eq!(args.exit_code, 0);
        assert!(args.fail_on.is_none());
    }

    #[test]
    fn test_args_custom_values() {
        let args = Args::parse_from([
            "test-pipeline-filter",
            "--prefix",
            ">> ",
            "--uppercase",
            "--exit-code",
            "42",
            "--fail-on",
            "error",
        ]);
        assert_eq!(args.prefix.as_deref(), Some(">> "));
        assert!(args.uppercase);
        assert_eq!(args.exit_code, 42);
        assert_eq!(args.fail_on.as_deref(), Some("error"));
    }
}
