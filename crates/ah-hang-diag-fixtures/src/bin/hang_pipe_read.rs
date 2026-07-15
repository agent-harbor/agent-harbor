// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Read on empty pipe.
//!
//! This fixture creates a pipe, keeps only the reader end, and blocks on reading
//! from it. Since there's no writer (and the write end is dropped), the read
//! will block forever waiting for data that will never arrive.
//!
//! Note: We keep the write end open but never write to it, so the read blocks
//! instead of returning EOF.
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::FileIO` or
//! `BlockedCategory::WaitingForEvent` depending on the classifier's logic.
//!
//! # Indicators
//!
//! - Process state: `S` (interruptible sleep)
//! - Syscall: `read`
//! - wchan: `pipe_read` or `pipe_wait`
//! - File descriptor type: pipe

use ah_hang_diag_fixtures::signal_ready;
#[cfg(unix)]
use std::io::Read;
use std::io::Write;
use std::thread;

#[cfg(unix)]
use std::os::unix::io::FromRawFd;

/// Write an error message to stderr without using eprintln! macro.
fn write_error(msg: &str) {
    let _ = std::io::stderr().write_all(msg.as_bytes());
    let _ = std::io::stderr().write_all(b"\n");
}

fn main() {
    // Create a pipe
    // pipe() returns (read_fd, write_fd)
    #[cfg(unix)]
    let mut fds = [0i32; 2];

    // SAFETY: We're calling pipe() with a valid array of two i32s
    #[cfg(unix)]
    let result = unsafe { libc::pipe(fds.as_mut_ptr()) };

    #[cfg(unix)]
    if result != 0 {
        write_error("Failed to create pipe");
        std::process::exit(1);
    }

    #[cfg(unix)]
    let read_fd = fds[0];
    #[cfg(unix)]
    let _write_fd = fds[1]; // Keep write end open so read blocks instead of returning EOF

    // Keep the write end open in a background thread that does nothing
    // This ensures the pipe stays open and read() blocks
    thread::spawn(move || {
        // Hold the write fd open forever
        loop {
            thread::sleep(std::time::Duration::from_secs(3600));
        }
    });

    // SAFETY: We own the read_fd and it's a valid file descriptor from pipe()
    #[cfg(unix)]
    let mut reader = unsafe { std::fs::File::from_raw_fd(read_fd) };

    // Signal that we're about to block on pipe read
    signal_ready();

    // Block forever reading from the pipe
    // Since nothing is writing to it, this will never return
    #[cfg(unix)]
    {
        let mut buffer = [0u8; 1024];
        let _ = reader.read(&mut buffer);
    }

    // Non-Unix platforms: just signal ready and exit
    // (pipes work differently on Windows)
    #[cfg(not(unix))]
    {
        write_error("Pipe fixtures only work on Unix systems");
        std::process::exit(1);
    }
}
