// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Allow eprintln! for error messages - this is a CLI test program whose purpose is to
// produce output. Error messages on stderr are expected behavior.
#![allow(clippy::disallowed_methods)]

//! P4: test-binary - A test program that produces binary (non-UTF8) output
//!
//! This program generates binary output for testing hex/ASCII view mode in the TUI.
//! It supports various deterministic patterns and can route specific byte ranges
//! to stderr for testing stderr highlighting in the binary view.
//!
//! # Usage
//!
//! ```bash
//! test-binary [--bytes N] [--pattern PATTERN] [--stderr-range START-END]
//! ```
//!
//! # Arguments
//!
//! - `--bytes N`: Generate N bytes of output (default: 256)
//! - `--pattern PATTERN`: Output pattern (default: sequential)
//!   - `sequential`: 0x00, 0x01, 0x02, ... 0xFF, repeating
//!   - `random`: Deterministic pseudo-random bytes (seeded for reproducibility)
//!   - `mixed`: Alternating printable ASCII and control characters
//! - `--stderr-range START-END`: Route bytes in range [START, END) to stderr
//!   - Example: `--stderr-range 16-32` sends bytes 16-31 to stderr, rest to stdout

use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;

/// A test program that produces binary (non-UTF8) output for testing hex/ASCII view.
///
/// Used for testing:
/// - Binary output detection and hex/ASCII view mode
/// - Stderr byte highlighting in binary view
/// - Non-UTF8 output handling
#[derive(Parser, Debug)]
#[command(name = "test-binary")]
#[command(about = "Generate binary output for testing hex/ASCII view")]
struct Args {
    /// Number of bytes to generate (default: 256)
    #[arg(long, default_value = "256")]
    bytes: usize,

    /// Output pattern: sequential (0x00-0xFF repeating), random (deterministic), mixed
    #[arg(long, default_value = "sequential")]
    pattern: String,

    /// Route bytes in range [START, END) to stderr instead of stdout
    /// Format: START-END (e.g., "16-32" routes bytes 16-31 to stderr)
    #[arg(long, value_name = "START-END")]
    stderr_range: Option<String>,

    /// Seed for random pattern (default: 42 for reproducibility)
    #[arg(long, default_value = "42")]
    seed: u64,
}

/// Represents a range of byte positions to route to stderr
#[derive(Debug, Clone, Copy)]
struct StderrRange {
    start: usize,
    end: usize,
}

impl StderrRange {
    /// Parse a range specification like "16-32"
    fn parse(s: &str) -> Result<Self, String> {
        let parts: Vec<&str> = s.split('-').collect();
        if parts.len() != 2 {
            return Err(format!(
                "Invalid range format '{}': expected START-END (e.g., '16-32')",
                s
            ));
        }

        let start: usize = parts[0]
            .parse()
            .map_err(|_| format!("Invalid start position '{}': expected number", parts[0]))?;
        let end: usize = parts[1]
            .parse()
            .map_err(|_| format!("Invalid end position '{}': expected number", parts[1]))?;

        if start >= end {
            return Err(format!(
                "Invalid range [{}, {}): start must be less than end",
                start, end
            ));
        }

        Ok(StderrRange { start, end })
    }

    /// Check if a byte position falls within this range
    fn contains(&self, pos: usize) -> bool {
        pos >= self.start && pos < self.end
    }
}

/// Simple linear congruential generator for deterministic pseudo-random bytes
/// Uses parameters from Numerical Recipes for portability
struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_byte(&mut self) -> u8 {
        // LCG parameters from Numerical Recipes
        const A: u64 = 1664525;
        const C: u64 = 1013904223;
        const M: u64 = 1 << 32;

        self.state = (A.wrapping_mul(self.state).wrapping_add(C)) % M;
        (self.state >> 16) as u8
    }
}

/// Generate bytes according to the specified pattern
fn generate_bytes(count: usize, pattern: &str, seed: u64) -> Result<Vec<u8>, String> {
    match pattern {
        "sequential" => {
            // Repeating sequence: 0x00, 0x01, ..., 0xFF, 0x00, ...
            Ok((0..count).map(|i| (i % 256) as u8).collect())
        }
        "random" => {
            // Deterministic pseudo-random bytes
            let mut rng = DeterministicRng::new(seed);
            Ok((0..count).map(|_| rng.next_byte()).collect())
        }
        "mixed" => {
            // Alternating printable ASCII and control/binary characters
            // Useful for testing hex view with mixed content
            Ok((0..count)
                .map(|i| {
                    if i % 2 == 0 {
                        // Printable ASCII: 'A' + (i/2 % 26)
                        b'A' + ((i / 2) % 26) as u8
                    } else {
                        // Control/binary: (i/2) % 32 covers control codes and some binary
                        ((i / 2) % 32) as u8
                    }
                })
                .collect())
        }
        _ => Err(format!(
            "Unknown pattern '{}': expected 'sequential', 'random', or 'mixed'",
            pattern
        )),
    }
}

fn main() -> ExitCode {
    let args = Args::parse();

    // Parse stderr range if provided
    let stderr_range = match &args.stderr_range {
        Some(range_str) => match StderrRange::parse(range_str) {
            Ok(range) => Some(range),
            Err(e) => {
                eprintln!("test-binary: {}", e);
                return ExitCode::from(1);
            }
        },
        None => None,
    };

    // Generate the byte sequence
    let bytes = match generate_bytes(args.bytes, &args.pattern, args.seed) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("test-binary: {}", e);
            return ExitCode::from(1);
        }
    };

    let stdout = io::stdout();
    let mut stdout_handle = stdout.lock();
    let stderr = io::stderr();
    let mut stderr_handle = stderr.lock();

    // Collect bytes for stdout and stderr separately to minimize syscalls
    // while still maintaining the correct byte positions
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();

    for (i, &byte) in bytes.iter().enumerate() {
        match &stderr_range {
            Some(range) if range.contains(i) => stderr_bytes.push(byte),
            _ => stdout_bytes.push(byte),
        }
    }

    // Write stdout bytes
    if !stdout_bytes.is_empty() {
        if let Err(e) = stdout_handle.write_all(&stdout_bytes) {
            let _ = writeln!(
                stderr_handle,
                "test-binary: failed to write to stdout: {}",
                e
            );
            return ExitCode::from(1);
        }
        if let Err(e) = stdout_handle.flush() {
            let _ = writeln!(stderr_handle, "test-binary: failed to flush stdout: {}", e);
            return ExitCode::from(1);
        }
    }

    // Write stderr bytes
    if !stderr_bytes.is_empty() {
        if stderr_handle.write_all(&stderr_bytes).is_err() {
            // Can't report to stderr since stderr itself failed
            return ExitCode::from(1);
        }
        if stderr_handle.flush().is_err() {
            return ExitCode::from(1);
        }
    }

    ExitCode::from(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_stderr_range_parse_valid() {
        let range = StderrRange::parse("16-32").unwrap();
        assert_eq!(range.start, 16);
        assert_eq!(range.end, 32);

        let range = StderrRange::parse("0-1").unwrap();
        assert_eq!(range.start, 0);
        assert_eq!(range.end, 1);

        let range = StderrRange::parse("100-200").unwrap();
        assert_eq!(range.start, 100);
        assert_eq!(range.end, 200);
    }

    #[test]
    fn test_stderr_range_parse_invalid() {
        // Invalid format
        assert!(StderrRange::parse("16").is_err());
        assert!(StderrRange::parse("16-32-48").is_err());
        assert!(StderrRange::parse("-32").is_err());
        assert!(StderrRange::parse("16-").is_err());

        // Non-numeric
        assert!(StderrRange::parse("abc-def").is_err());

        // Start >= end
        assert!(StderrRange::parse("32-16").is_err());
        assert!(StderrRange::parse("16-16").is_err());
    }

    #[test]
    fn test_stderr_range_contains() {
        let range = StderrRange { start: 16, end: 32 };
        assert!(!range.contains(15));
        assert!(range.contains(16));
        assert!(range.contains(20));
        assert!(range.contains(31));
        assert!(!range.contains(32));
    }

    #[test]
    fn test_generate_sequential() {
        let bytes = generate_bytes(10, "sequential", 0).unwrap();
        assert_eq!(bytes, vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);

        // Test wraparound
        let bytes = generate_bytes(260, "sequential", 0).unwrap();
        assert_eq!(bytes[255], 255);
        assert_eq!(bytes[256], 0);
        assert_eq!(bytes[257], 1);
    }

    #[test]
    fn test_generate_random_deterministic() {
        // Same seed should produce same output
        let bytes1 = generate_bytes(100, "random", 42).unwrap();
        let bytes2 = generate_bytes(100, "random", 42).unwrap();
        assert_eq!(bytes1, bytes2);

        // Different seed should produce different output
        let bytes3 = generate_bytes(100, "random", 43).unwrap();
        assert_ne!(bytes1, bytes3);
    }

    #[test]
    fn test_generate_mixed() {
        let bytes = generate_bytes(10, "mixed", 0).unwrap();
        // Even indices: A, B, C, D, E
        // Odd indices: 0, 1, 2, 3, 4
        assert_eq!(bytes[0], b'A');
        assert_eq!(bytes[1], 0);
        assert_eq!(bytes[2], b'B');
        assert_eq!(bytes[3], 1);
        assert_eq!(bytes[4], b'C');
    }

    #[test]
    fn test_generate_unknown_pattern() {
        assert!(generate_bytes(10, "unknown", 0).is_err());
    }

    #[test]
    fn test_args_default_values() {
        let args = Args::parse_from(["test-binary"]);
        assert_eq!(args.bytes, 256);
        assert_eq!(args.pattern, "sequential");
        assert!(args.stderr_range.is_none());
        assert_eq!(args.seed, 42);
    }

    #[test]
    fn test_args_custom_values() {
        let args = Args::parse_from([
            "test-binary",
            "--bytes",
            "1024",
            "--pattern",
            "random",
            "--stderr-range",
            "16-32",
            "--seed",
            "12345",
        ]);
        assert_eq!(args.bytes, 1024);
        assert_eq!(args.pattern, "random");
        assert_eq!(args.stderr_range.as_deref(), Some("16-32"));
        assert_eq!(args.seed, 12345);
    }
}
