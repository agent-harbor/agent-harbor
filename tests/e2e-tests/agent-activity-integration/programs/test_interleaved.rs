// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Allow eprintln! for error messages - this is a CLI test program whose purpose is to
// produce output. Error messages on stderr are expected behavior.
#![allow(clippy::disallowed_methods)]

//! P3: test-interleaved - A test program that produces interleaved stdout/stderr output
//!
//! This program generates deterministically interleaved stdout and stderr output with
//! explicit flushes to ensure ordering is preserved. Used for verifying that command
//! tracing correctly preserves the order of interleaved output streams.
//!
//! # Usage
//!
//! ```bash
//! test-interleaved [--pattern SPEC] [--delay-ms N]
//! ```
//!
//! # Arguments
//!
//! - `--pattern SPEC`: Pattern string specifying output sequence
//!   - 'o' = write to stdout
//!   - 'e' = write to stderr
//!   - Example: "oeoeo" produces: stdout-1, stderr-2, stdout-3, stderr-4, stdout-5
//! - `--delay-ms N`: Delay in milliseconds between each write (default: 0)
//!
//! # Output Format
//!
//! Each output line is numbered sequentially regardless of stream:
//! - stdout: "stdout-N" where N is the sequence number
//! - stderr: "stderr-N" where N is the sequence number

use std::io::{self, Write};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use clap::Parser;

/// A test program that produces interleaved stdout/stderr output with deterministic ordering.
///
/// Used for testing:
/// - stdout/stderr ordering preservation in command tracing
/// - Stderr gutter highlighting in output modal
/// - Interleaved output display in TUI
#[derive(Parser, Debug)]
#[command(name = "test-interleaved")]
#[command(about = "Generate interleaved stdout/stderr output with deterministic ordering")]
struct Args {
    /// Pattern string specifying output sequence:
    /// - 'o' = write to stdout
    /// - 'e' = write to stderr
    ///
    /// Example: "oeoeo" produces stdout-1, stderr-2, stdout-3, stderr-4, stdout-5
    #[arg(long, default_value = "oeoeo")]
    pattern: String,

    /// Delay in milliseconds between each write (default: 0 = no delay)
    /// Useful for timing-sensitive tests to ensure clear ordering
    #[arg(long, default_value = "0")]
    delay_ms: u64,
}

/// Represents the target stream for output
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stream {
    Stdout,
    Stderr,
}

/// Parse a pattern string into a sequence of stream targets
fn parse_pattern(pattern: &str) -> Result<Vec<Stream>, String> {
    let mut streams = Vec::new();
    for (i, c) in pattern.chars().enumerate() {
        match c {
            'o' | 'O' => streams.push(Stream::Stdout),
            'e' | 'E' => streams.push(Stream::Stderr),
            _ => {
                return Err(format!(
                    "Invalid pattern character '{}' at position {}: expected 'o' (stdout) or 'e' (stderr)",
                    c, i
                ));
            }
        }
    }
    Ok(streams)
}

fn main() -> ExitCode {
    let args = Args::parse();

    // Parse the pattern string
    let streams = match parse_pattern(&args.pattern) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("test-interleaved: {}", e);
            return ExitCode::from(1);
        }
    };

    // Handle empty pattern
    if streams.is_empty() {
        eprintln!("test-interleaved: pattern must not be empty");
        return ExitCode::from(1);
    }

    let stdout = io::stdout();
    let mut stdout_handle = stdout.lock();
    let stderr = io::stderr();
    let mut stderr_handle = stderr.lock();

    let delay = Duration::from_millis(args.delay_ms);

    // Write output according to the pattern, numbering sequentially
    for (seq_num, stream) in streams.iter().enumerate() {
        let line_num = seq_num + 1; // 1-indexed for human readability

        // Write to the appropriate stream and flush immediately
        // Flushing after each write is critical for preserving order in captured output
        let result =
            match stream {
                Stream::Stdout => writeln!(stdout_handle, "stdout-{}", line_num)
                    .and_then(|_| stdout_handle.flush()),
                Stream::Stderr => writeln!(stderr_handle, "stderr-{}", line_num)
                    .and_then(|_| stderr_handle.flush()),
            };

        if let Err(e) = result {
            // Try to report error; if we can't write to stderr either, just exit
            let _ = writeln!(
                stderr_handle,
                "test-interleaved: write failed at position {}: {}",
                line_num, e
            );
            return ExitCode::from(1);
        }

        // Apply delay between writes (if configured)
        // Skip delay after the last write
        if args.delay_ms > 0 && seq_num < streams.len() - 1 {
            thread::sleep(delay);
        }
    }

    ExitCode::from(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_pattern_valid() {
        // Basic patterns
        assert_eq!(parse_pattern("o").unwrap(), vec![Stream::Stdout]);
        assert_eq!(parse_pattern("e").unwrap(), vec![Stream::Stderr]);
        assert_eq!(
            parse_pattern("oeoeo").unwrap(),
            vec![
                Stream::Stdout,
                Stream::Stderr,
                Stream::Stdout,
                Stream::Stderr,
                Stream::Stdout
            ]
        );

        // Case insensitive
        assert_eq!(
            parse_pattern("OeOeO").unwrap(),
            vec![
                Stream::Stdout,
                Stream::Stderr,
                Stream::Stdout,
                Stream::Stderr,
                Stream::Stdout
            ]
        );

        // All stdout
        assert_eq!(
            parse_pattern("ooo").unwrap(),
            vec![Stream::Stdout, Stream::Stdout, Stream::Stdout]
        );

        // All stderr
        assert_eq!(
            parse_pattern("eee").unwrap(),
            vec![Stream::Stderr, Stream::Stderr, Stream::Stderr]
        );
    }

    #[test]
    fn test_parse_pattern_invalid() {
        // Invalid character
        assert!(parse_pattern("x").is_err());
        assert!(parse_pattern("oex").is_err());
        assert!(parse_pattern("123").is_err());
        assert!(parse_pattern("o e o").is_err()); // spaces not allowed
    }

    #[test]
    fn test_parse_pattern_empty() {
        // Empty pattern is valid at parse level but rejected by main()
        assert_eq!(parse_pattern("").unwrap(), vec![]);
    }

    #[test]
    fn test_args_default_values() {
        let args = Args::parse_from(["test-interleaved"]);
        assert_eq!(args.pattern, "oeoeo");
        assert_eq!(args.delay_ms, 0);
    }

    #[test]
    fn test_args_custom_values() {
        let args = Args::parse_from([
            "test-interleaved",
            "--pattern",
            "oeoeoeoe",
            "--delay-ms",
            "100",
        ]);
        assert_eq!(args.pattern, "oeoeoeoe");
        assert_eq!(args.delay_ms, 100);
    }
}
