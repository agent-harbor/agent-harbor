// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal helper binary that prints each command-line argument on its own line.
//!
//! This is used by integration tests (e.g., `test_execute_with_special_chars_in_args`)
//! to verify that arguments with special characters are passed verbatim to the
//! subprocess without shell interpretation.
//!
//! Unlike `printf`, this helper has identical behavior on all platforms (Linux,
//! macOS, Windows) because it's a native Rust binary.

fn main() {
    // Skip argv[0] (the program name) and print each remaining argument on its own line.
    for arg in std::env::args().skip(1) {
        println!("{}", arg);
    }
}
