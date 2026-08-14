// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parent process for exec() logging test.
//!
//! This binary:
//! 1. Initializes logging to a shared log file (from TEST_LOG_FILE env var)
//! 2. Logs a marker message
//! 3. exec()s into the child binary (from TEST_CHILD_BINARY env var)
//!
//! Modes:
//! - TEST_MODE=explicit: Pass log file path to child via env var
//! - TEST_MODE=implicit: Child discovers log file using standard path logic (default)

use ah_logging::{Level, LogFormat, init_to_file};
use std::env;
// Only the `#[cfg(unix)]` exec-failure `writeln!` needs this; the Windows arm
// spawns and forwards the exit status without writing to stderr.
#[cfg(unix)]
use std::io::Write;
use std::path::Path;
use std::process::Command;
use tracing::{debug, info};

fn main() {
    let log_file = env::var("TEST_LOG_FILE").expect("TEST_LOG_FILE env var required");
    let child_binary = env::var("TEST_CHILD_BINARY").expect("TEST_CHILD_BINARY env var required");
    let test_mode = env::var("TEST_MODE").unwrap_or_else(|_| "explicit".to_string());

    // Initialize logging to the shared file
    let logging_guard = init_to_file(
        "exec-test-parent",
        Level::DEBUG,
        LogFormat::Plaintext,
        Path::new(&log_file),
        None,
    )
    .expect("Failed to initialize logging");

    // Log our markers
    info!(
        "PARENT_BEFORE_EXEC - Parent process starting, mode={}",
        test_mode
    );
    debug!("PARENT_DEBUG - Parent debug message");

    // Now exec into the child binary
    let mut cmd = Command::new(&child_binary);

    match test_mode.as_str() {
        "explicit" => {
            // Pass the log file path explicitly to the child
            cmd.env("TEST_LOG_FILE", &log_file);
        }
        "implicit" => {
            // Don't pass log file - child will use standard path discovery
            // This simulates the real `ah agent start` -> `ah tui acp-client` scenario
            // Important: remove TEST_LOG_FILE from env so child doesn't inherit it
            cmd.env_remove("TEST_LOG_FILE");
            cmd.env("TEST_USE_STANDARD_PATH", "1");
        }
        _ => {
            tracing::error!("Unknown TEST_MODE: {}", test_mode);
            std::process::exit(1);
        }
    }

    info!("PARENT_EXEC - About to exec into child");
    drop(logging_guard);

    // On Unix, use exec() to replace the current process with the child.
    // On Windows, there is no exec() syscall, so we spawn the child and
    // forward its exit status instead.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        // exec() should not return on success
        let _ = writeln!(std::io::stderr().lock(), "exec() failed: {err}");
        std::process::exit(1);
    }

    #[cfg(not(unix))]
    {
        let status = cmd.status().expect("Failed to spawn child process");
        std::process::exit(status.code().unwrap_or(1));
    }
}
