// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Child process for exec() logging test.
//!
//! This binary:
//! 1. Initializes logging to the shared log file
//! 2. Logs a marker message
//! 3. Exits successfully
//!
//! Log file discovery:
//! - If TEST_LOG_FILE is set: use that path directly
//! - If TEST_USE_STANDARD_PATH is set: use standard path discovery (like the real CLI)

use ah_logging::{Level, LogFormat, get_standard_log_path_for_component, init_to_file};
use std::env;
use std::path::PathBuf;
use tracing::{debug, info};

fn main() {
    // Determine log file path - mimics how main.rs discovers the log path
    let log_file: PathBuf = if let Ok(path) = env::var("TEST_LOG_FILE") {
        PathBuf::from(path)
    } else if env::var("TEST_USE_STANDARD_PATH").is_ok() {
        // Use the standard path discovery like the real CLI does
        get_standard_log_path_for_component("agent-harbor")
    } else {
        // Can't use tracing here - logging not yet initialized.
        // Panic with a descriptive message instead.
        panic!("Either TEST_LOG_FILE or TEST_USE_STANDARD_PATH must be set");
    };

    // Initialize logging to the same shared file
    // This is the key test: can a child process after exec() successfully
    // initialize its own tracing subscriber and write to the same log file?
    let _logging_guard = init_to_file(
        "exec-test-child",
        Level::DEBUG,
        LogFormat::Plaintext,
        &log_file,
        None,
    )
    .expect("Failed to initialize logging");

    // Log our markers
    info!(
        "CHILD_AFTER_EXEC - Child process started after exec, log_file={}",
        log_file.display()
    );
    debug!("CHILD_DEBUG - Child debug message");
}
