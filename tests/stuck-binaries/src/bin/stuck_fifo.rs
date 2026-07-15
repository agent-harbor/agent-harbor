// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: FIFO with no writer (file I/O hang).
//!
//! This binary creates a named pipe (FIFO) and attempts to read from it.
//! Since there's no writer, the read blocks indefinitely.
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::FileIO`.
//!
//! # Expected Anti-Halting Behavior
//!
//! When detected:
//! 1. Process should be terminated after timeout
//! 2. Agent should receive feedback about the FIFO/pipe issue
//! 3. Recommendations should include:
//!    - Using non-blocking I/O
//!    - Adding timeouts to file operations
//!    - Checking if the pipe has a writer before blocking
//!
//! # Real-World Context
//!
//! This simulates scenarios like:
//! - Reading from a named pipe before the producer starts
//! - IPC mechanisms where the other process crashed
//! - Log file tailing of non-existent files
//!
//! # Indicators
//!
//! - Process state: `S` (interruptible sleep)
//! - Syscall: `read` or `open` (blocking on FIFO open for reading)
//! - File descriptor type: FIFO/pipe
//! - wchan: `pipe_read` or similar

// FIFO fixtures are Unix-only (mkfifo / blocking-open semantics do not exist
// on Windows). Gate the supporting imports to unix so the Windows build of
// this binary is a simple "not supported" stderr message.
#[cfg(unix)]
use ah_hang_diag_fixtures::signal_ready;
#[cfg(unix)]
use std::fs::{self, OpenOptions};
#[cfg(unix)]
use std::io::Read;
use std::io::Write;

/// Write an error message to stderr
fn write_error(msg: &str) {
    let _ = std::io::stderr().write_all(msg.as_bytes());
    let _ = std::io::stderr().write_all(b"\n");
}

fn main() {
    // Create a unique FIFO path in a temp directory
    #[cfg(unix)]
    let fifo_path = std::env::temp_dir().join(format!("stuck_fifo_{}", std::process::id()));

    // Create the FIFO
    #[cfg(unix)]
    {
        use std::ffi::CString;

        // Remove any existing file at the path
        let _ = fs::remove_file(&fifo_path);

        // Create the FIFO using mkfifo
        let path_cstr = match CString::new(fifo_path.to_string_lossy().as_bytes()) {
            Ok(s) => s,
            Err(_) => {
                write_error("Failed to convert path to CString");
                std::process::exit(1);
            }
        };

        // SAFETY: We're calling mkfifo with a valid C string path and mode 0o600
        let result = unsafe { libc::mkfifo(path_cstr.as_ptr(), 0o600) };
        if result != 0 {
            write_error("Failed to create FIFO");
            std::process::exit(1);
        }

        // Signal ready before blocking on FIFO open
        // Opening a FIFO for reading blocks until a writer opens it
        signal_ready();

        // This open() call will block indefinitely because there's no writer
        // Note: Even just opening a FIFO for reading blocks if no writer exists
        let file_result = OpenOptions::new().read(true).open(&fifo_path);

        match file_result {
            Ok(mut file) => {
                // If we somehow get here (shouldn't happen without a writer),
                // try to read, which will also block
                let mut buffer = [0u8; 1024];
                let _ = file.read(&mut buffer);
            }
            Err(e) => {
                write_error(&format!("Failed to open FIFO: {}", e));
            }
        }

        // Clean up (won't normally reach here)
        let _ = fs::remove_file(&fifo_path);
    }

    #[cfg(not(unix))]
    {
        write_error("FIFO fixtures only work on Unix systems");
        std::process::exit(1);
    }
}
