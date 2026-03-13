// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Simulated compile - writes to file periodically.
//!
//! This fixture simulates a compilation process that makes progress by writing
//! to files periodically. Unlike the hang fixtures, this one shows activity
//! and should be classified as "making progress".
//!
//! # Expected Classification
//!
//! This fixture should NOT be classified as any hang category. The progress
//! monitor should detect file I/O activity and determine that the process
//! is making progress.
//!
//! # Indicators
//!
//! - File descriptor changes (new files being opened/closed)
//! - Write syscalls to regular files
//! - Periodic activity in strace/procfs
//! - CPU usage varies (not stuck at 0% or 100%)
//!
//! # Output
//!
//! Creates temporary files in a temp directory, writing "compilation progress"
//! messages to simulate object file generation.

use ah_hang_diag_fixtures::signal_ready;
use std::fs::{self, File};
use std::io::Write;
use std::thread;
use std::time::Duration;

/// Write an error message to stderr without using eprintln! macro.
fn write_error(msg: &str) {
    let _ = std::io::stderr().write_all(msg.as_bytes());
    let _ = std::io::stderr().write_all(b"\n");
}

fn main() {
    // Create a temporary directory for our "compilation output"
    let temp_dir = std::env::temp_dir().join(format!("compile_fixture_{}", std::process::id()));

    if let Err(e) = fs::create_dir_all(&temp_dir) {
        write_error(&format!("Failed to create temp directory: {e}"));
        std::process::exit(1);
    }

    // Signal that we're ready and starting the simulated compilation
    signal_ready();

    // Simulate compilation by writing "object files" periodically
    let files_to_compile = [
        "main.o",
        "utils.o",
        "parser.o",
        "lexer.o",
        "codegen.o",
        "optimizer.o",
        "linker.o",
        "runtime.o",
        "stdlib.o",
        "memory.o",
    ];

    for (i, filename) in files_to_compile.iter().enumerate() {
        // Simulate some CPU work (compilation)
        let mut sum = 0u64;
        for j in 0..1_000_000 {
            sum = sum.wrapping_add(j);
            // Prevent optimization
            std::hint::black_box(sum);
        }

        // Write the "object file"
        let file_path = temp_dir.join(filename);
        if let Ok(mut file) = File::create(&file_path) {
            // Write some content to make it look like a real object file
            let content = format!(
                "// Compiled object file: {filename}\n\
                 // Module {i} of {}\n\
                 // Size: {} bytes\n\
                 // Checksum: {:016x}\n",
                files_to_compile.len(),
                sum % 10000 + 1000,
                sum
            );
            let _ = file.write_all(content.as_bytes());
            let _ = file.sync_all();
        }

        // Small delay between files (simulates I/O + CPU work pattern)
        thread::sleep(Duration::from_millis(200));
    }

    // Clean up temporary files
    let _ = fs::remove_dir_all(&temp_dir);

    // Compilation complete - exit normally
    std::process::exit(0);
}
