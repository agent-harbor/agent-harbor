// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parent process for exec() logging test - mimics the real CLI main.rs flow.
//!
//! This binary simulates `ah agent start` which:
//! 1. Initializes logging to the standard file via CliLoggingArgs
//! 2. Does some work (logs messages)
//! 3. exec()s into the child binary
//!
//! Test modes:
//! - TEST_CHANGE_HOME=0 (default): Don't change HOME for child
//! - TEST_CHANGE_HOME=1: Change HOME for child (simulates ACP agent launch)

use ah_logging::{CliLogLevel, CliLoggingArgs};
use std::env;
// Only the `#[cfg(unix)]` exec-failure `writeln!` needs this; the Windows arm
// spawns and forwards the exit status without writing to stderr.
#[cfg(unix)]
use std::io::Write;
use std::process::Command;
use tracing::{debug, info};

fn main() {
    let child_binary = env::var("TEST_CHILD_BINARY").expect("TEST_CHILD_BINARY env var required");
    let change_home = env::var("TEST_CHANGE_HOME").unwrap_or_else(|_| "0".to_string()) == "1";

    // Simulate: let should_log_to_file = match &cli.command { Commands::Agent { ... } => true, ... }
    // Commands::Agent with Start subcommand logs to file
    let should_log_to_file = true;

    // Simulate: let default_level = if cfg!(debug_assertions) { Debug } else { Info }
    let default_level = CliLogLevel::Debug;

    // Simulate: let mut logging_args = config_result.config.logging().to_cli_logging_args();
    let logging_args = CliLoggingArgs::default();

    // Initialize logging to the standard file (same as real main.rs)
    let logging_guard = logging_args
        .init_with_default_level("agent-harbor", should_log_to_file, default_level)
        .expect("Failed to initialize logging");

    // Log our markers (simulating what ah_agents does)
    info!(
        "PARENT_CLI_BEFORE_EXEC - Parent process starting, change_home={}",
        change_home
    );
    debug!("PARENT_CLI_DEBUG - Debug message from CLI-style parent");

    // Now exec into the child binary
    // In the real code, this happens in AgentTrait::exec()
    let mut cmd = Command::new(&child_binary);

    if change_home {
        // THIS IS THE KEY DIFFERENCE!
        // ACP agent launch changes HOME to a session-specific directory.
        // This causes the child to look for logs in a DIFFERENT location.
        let tmp_home = env::var("TEST_SESSION_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir().join("exec-test-session"));
        std::fs::create_dir_all(&tmp_home).ok();
        info!(
            "PARENT_CLI_CHANGING_HOME - Setting child HOME to {}",
            tmp_home.display()
        );
        cmd.env("HOME", &tmp_home);

        // THE FIX: Pass the current log file path to the child via env var.
        // This mimics what the real agent exec() function does.
        let log_path = ah_logging::get_standard_log_path_for_component("agent-harbor");
        cmd.env(ah_logging::AH_LOG_FILE_ENV, &log_path);
        info!(
            "PARENT_CLI_LOG_PATH_OVERRIDE - Setting {} to {}",
            ah_logging::AH_LOG_FILE_ENV,
            log_path.display()
        );
    }

    info!("PARENT_CLI_EXEC - About to exec into child");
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
