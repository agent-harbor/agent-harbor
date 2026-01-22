// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! P5: test-long-running - A test program that runs for a configurable duration
//!
//! This program runs for a specified duration, printing periodic tick messages with
//! elapsed time. It optionally creates a signal file for test synchronization.
//! Used for testing hero card elapsed time display and stop button functionality.
//!
//! # Usage
//!
//! ```bash
//! test-long-running [--duration-ms N] [--interval-ms N] [--signal-file PATH]
//! ```
//!
//! # Arguments
//!
//! - `--duration-ms N`: Run for N milliseconds (default: 5000 = 5 seconds)
//! - `--interval-ms N`: Print tick message every N milliseconds (default: 1000 = 1 second)
//! - `--signal-file PATH`: Create file at PATH on start, delete on exit
//!   - Useful for test synchronization: wait for file to appear before assertions
//!
//! # Output
//!
//! Prints periodic tick messages with elapsed time:
//! ```
//! [0ms] started
//! [1000ms] tick
//! [2000ms] tick
//! ...
//! [5000ms] finished
//! ```

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use clap::Parser;

/// A test program that runs for a configurable duration with periodic output.
///
/// Used for testing:
/// - Hero card elapsed time display
/// - Stop button functionality
/// - Long-running command handling
#[derive(Parser, Debug)]
#[command(name = "test-long-running")]
#[command(about = "Run for a duration with periodic tick messages")]
struct Args {
    /// Duration to run in milliseconds (default: 5000 = 5 seconds)
    #[arg(long, default_value = "5000")]
    duration_ms: u64,

    /// Interval between tick messages in milliseconds (default: 1000 = 1 second)
    #[arg(long, default_value = "1000")]
    interval_ms: u64,

    /// Signal file path: created on start, deleted on exit
    /// Used for test synchronization
    #[arg(long)]
    signal_file: Option<PathBuf>,
}

/// Write a timestamped message to stdout with immediate flush
fn write_message(stdout: &mut impl Write, elapsed_ms: u64, message: &str) -> io::Result<()> {
    writeln!(stdout, "[{}ms] {}", elapsed_ms, message)?;
    stdout.flush()
}

fn main() -> ExitCode {
    let args = Args::parse();

    let stdout = io::stdout();
    let mut stdout_handle = stdout.lock();
    let stderr = io::stderr();
    let mut stderr_handle = stderr.lock();

    // Create signal file if specified (indicates process has started)
    if let Some(ref signal_path) = args.signal_file {
        if let Err(e) = fs::write(signal_path, "") {
            let _ = writeln!(
                stderr_handle,
                "test-long-running: failed to create signal file {:?}: {}",
                signal_path, e
            );
            return ExitCode::from(1);
        }
    }

    // Set up cleanup for signal file on exit
    // We use a guard pattern to ensure cleanup happens even on early return
    struct SignalFileGuard {
        path: Option<PathBuf>,
    }
    impl Drop for SignalFileGuard {
        fn drop(&mut self) {
            if let Some(ref path) = self.path {
                let _ = fs::remove_file(path);
            }
        }
    }
    let _guard = SignalFileGuard {
        path: args.signal_file.clone(),
    };

    let duration = Duration::from_millis(args.duration_ms);
    let interval = Duration::from_millis(args.interval_ms);
    let start = Instant::now();

    // Print started message
    if let Err(e) = write_message(&mut stdout_handle, 0, "started") {
        let _ = writeln!(stderr_handle, "test-long-running: write failed: {}", e);
        return ExitCode::from(1);
    }

    // Main loop: sleep in intervals and print tick messages
    let mut next_tick = interval;
    while start.elapsed() < duration {
        let remaining = duration.saturating_sub(start.elapsed());
        let sleep_time = interval.min(remaining);

        if sleep_time.is_zero() {
            break;
        }

        thread::sleep(sleep_time);

        let elapsed = start.elapsed();
        let elapsed_ms = elapsed.as_millis() as u64;

        // Check if we've passed the next tick threshold
        // (we might overshoot slightly due to sleep granularity)
        if elapsed >= next_tick && elapsed < duration {
            if let Err(e) = write_message(&mut stdout_handle, elapsed_ms, "tick") {
                let _ = writeln!(stderr_handle, "test-long-running: write failed: {}", e);
                return ExitCode::from(1);
            }
            next_tick += interval;
        }
    }

    // Print finished message with final elapsed time
    let final_elapsed_ms = start.elapsed().as_millis() as u64;
    if let Err(e) = write_message(&mut stdout_handle, final_elapsed_ms, "finished") {
        let _ = writeln!(stderr_handle, "test-long-running: write failed: {}", e);
        return ExitCode::from(1);
    }

    // Signal file is cleaned up automatically by the guard's Drop

    ExitCode::from(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_args_default_values() {
        let args = Args::parse_from(["test-long-running"]);
        assert_eq!(args.duration_ms, 5000);
        assert_eq!(args.interval_ms, 1000);
        assert!(args.signal_file.is_none());
    }

    #[test]
    fn test_args_custom_values() {
        let args = Args::parse_from([
            "test-long-running",
            "--duration-ms",
            "2000",
            "--interval-ms",
            "500",
            "--signal-file",
            "/tmp/test-signal",
        ]);
        assert_eq!(args.duration_ms, 2000);
        assert_eq!(args.interval_ms, 500);
        assert_eq!(args.signal_file, Some(PathBuf::from("/tmp/test-signal")));
    }

    #[test]
    fn test_write_message() {
        let mut buffer = Vec::new();
        write_message(&mut buffer, 1234, "test message").unwrap();
        assert_eq!(buffer, b"[1234ms] test message\n");
    }
}
