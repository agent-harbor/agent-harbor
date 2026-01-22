// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! P7: test-signal-handler - A test program that handles signals gracefully
//!
//! This program runs indefinitely, printing periodic tick messages, and handles
//! SIGTERM/SIGINT gracefully with a configurable cleanup delay. Used for testing
//! stop button functionality and graceful command termination.
//!
//! # Usage
//!
//! ```bash
//! test-signal-handler [--cleanup-delay-ms N] [--interval-ms N]
//! ```
//!
//! # Arguments
//!
//! - `--cleanup-delay-ms N`: Delay in milliseconds during cleanup before exit (default: 100)
//! - `--interval-ms N`: Interval between tick messages in milliseconds (default: 500)
//!
//! # Behavior
//!
//! 1. Run indefinitely, printing tick messages at regular intervals
//! 2. On SIGTERM or SIGINT:
//!    - Print "cleaning up..." to stdout
//!    - Wait for cleanup-delay milliseconds
//!    - Print "cleanup complete" to stdout
//!    - Exit with code 0
//!
//! # Output
//!
//! Normal operation:
//! ```
//! [0ms] started
//! [500ms] tick
//! [1000ms] tick
//! ...
//! ```
//!
//! After receiving signal:
//! ```
//! [1500ms] signal received: SIGTERM
//! [1500ms] cleaning up...
//! [1600ms] cleanup complete
//! ```

use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use clap::Parser;
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::flag;

/// A test program that handles SIGTERM/SIGINT gracefully for testing stop button.
///
/// Used for testing:
/// - Stop button sends signal and command exits gracefully
/// - Cleanup behavior during termination
/// - Signal handling in traced commands
#[derive(Parser, Debug)]
#[command(name = "test-signal-handler")]
#[command(about = "Handle SIGTERM/SIGINT gracefully for testing stop button")]
struct Args {
    /// Delay in milliseconds during cleanup before exit (default: 100)
    #[arg(long, default_value = "100")]
    cleanup_delay_ms: u64,

    /// Interval between tick messages in milliseconds (default: 500)
    #[arg(long, default_value = "500")]
    interval_ms: u64,
}

/// Write a timestamped message to stdout with immediate flush
fn write_message(stdout: &mut impl Write, start: Instant, message: &str) -> io::Result<()> {
    let elapsed_ms = start.elapsed().as_millis() as u64;
    writeln!(stdout, "[{}ms] {}", elapsed_ms, message)?;
    stdout.flush()
}

fn main() -> ExitCode {
    let args = Args::parse();

    let stdout = io::stdout();
    let mut stdout_handle = stdout.lock();
    let stderr = io::stderr();
    let mut stderr_handle = stderr.lock();

    // Set up signal handling using signal-hook
    // We use atomic flags for safe signal handling without async
    let term_flag = Arc::new(AtomicBool::new(false));
    let int_flag = Arc::new(AtomicBool::new(false));

    // Register signal handlers
    // These set the flags when signals are received
    if let Err(e) = flag::register(SIGTERM, Arc::clone(&term_flag)) {
        let _ = writeln!(
            stderr_handle,
            "test-signal-handler: failed to register SIGTERM handler: {}",
            e
        );
        return ExitCode::from(1);
    }

    if let Err(e) = flag::register(SIGINT, Arc::clone(&int_flag)) {
        let _ = writeln!(
            stderr_handle,
            "test-signal-handler: failed to register SIGINT handler: {}",
            e
        );
        return ExitCode::from(1);
    }

    let interval = Duration::from_millis(args.interval_ms);
    let cleanup_delay = Duration::from_millis(args.cleanup_delay_ms);
    let start = Instant::now();

    // Print started message
    if let Err(e) = write_message(&mut stdout_handle, start, "started") {
        let _ = writeln!(stderr_handle, "test-signal-handler: write failed: {}", e);
        return ExitCode::from(1);
    }

    // Main loop: sleep in short intervals and check for signals
    // Using short sleep intervals ensures responsive signal handling
    let sleep_granularity = Duration::from_millis(50);
    let mut last_tick = Instant::now();

    loop {
        // Check for signals
        let received_signal = if term_flag.load(Ordering::Relaxed) {
            Some("SIGTERM")
        } else if int_flag.load(Ordering::Relaxed) {
            Some("SIGINT")
        } else {
            None
        };

        if let Some(signal_name) = received_signal {
            // Signal received - begin cleanup
            if let Err(e) = write_message(
                &mut stdout_handle,
                start,
                &format!("signal received: {}", signal_name),
            ) {
                let _ = writeln!(stderr_handle, "test-signal-handler: write failed: {}", e);
                return ExitCode::from(1);
            }

            if let Err(e) = write_message(&mut stdout_handle, start, "cleaning up...") {
                let _ = writeln!(stderr_handle, "test-signal-handler: write failed: {}", e);
                return ExitCode::from(1);
            }

            // Simulate cleanup work
            thread::sleep(cleanup_delay);

            if let Err(e) = write_message(&mut stdout_handle, start, "cleanup complete") {
                let _ = writeln!(stderr_handle, "test-signal-handler: write failed: {}", e);
                return ExitCode::from(1);
            }

            // Exit gracefully
            return ExitCode::from(0);
        }

        // Check if it's time for a tick message
        if last_tick.elapsed() >= interval {
            if let Err(e) = write_message(&mut stdout_handle, start, "tick") {
                let _ = writeln!(stderr_handle, "test-signal-handler: write failed: {}", e);
                return ExitCode::from(1);
            }
            last_tick = Instant::now();
        }

        // Sleep briefly to avoid busy-waiting while remaining responsive
        thread::sleep(sleep_granularity);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_args_default_values() {
        let args = Args::parse_from(["test-signal-handler"]);
        assert_eq!(args.cleanup_delay_ms, 100);
        assert_eq!(args.interval_ms, 500);
    }

    #[test]
    fn test_args_custom_values() {
        let args = Args::parse_from([
            "test-signal-handler",
            "--cleanup-delay-ms",
            "200",
            "--interval-ms",
            "1000",
        ]);
        assert_eq!(args.cleanup_delay_ms, 200);
        assert_eq!(args.interval_ms, 1000);
    }

    #[test]
    fn test_write_message() {
        let mut buffer = Vec::new();
        let start = Instant::now();
        // Can't test exact timing, but can test format
        thread::sleep(Duration::from_millis(10));
        write_message(&mut buffer, start, "test").unwrap();
        let output = String::from_utf8(buffer).unwrap();
        // Should match pattern like "[10ms] test\n" or similar
        assert!(output.contains("ms] test\n"));
    }
}
