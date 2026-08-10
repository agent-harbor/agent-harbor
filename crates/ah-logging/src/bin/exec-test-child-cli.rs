// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Child process for exec() logging test - mimics the real CLI main.rs flow.
//!
//! This binary simulates what happens when `ah tui acp-client` is exec'd from
//! `ah agent start`. It follows the same pattern as main.rs:
//! 1. Parse CLI args (simulated)
//! 2. Load config (simulated)
//! 3. Initialize logging via CliLoggingArgs
//! 4. Run command (log some markers)

use ah_logging::{CliLogLevel, CliLoggingArgs};
use tracing::{debug, info};

fn main() {
    // Simulate: let cli = Cli::from_arg_matches(&matches)
    // (we skip actual CLI parsing for this test)

    // Simulate: config::load_config(...)
    // This might fail before logging is initialized!
    // For now, we skip this and assume it succeeds.

    // Simulate: let should_log_to_file = match &cli.command { Commands::Tui(_) => true, ... }
    let should_log_to_file = true; // Commands::Tui always logs to file

    // Simulate: let default_level = if cfg!(debug_assertions) { Debug } else { Info }
    let default_level = CliLogLevel::Debug;

    // Simulate: let mut logging_args = config_result.config.logging().to_cli_logging_args();
    // In the real code, this comes from config. We simulate an empty config (default).
    let logging_args = CliLoggingArgs::default();

    // Simulate: logging_args.init_with_default_level("agent-harbor", should_log_to_file, default_level)?;
    // This is the key call that should initialize logging to the standard file.
    match logging_args.init_with_default_level("agent-harbor", should_log_to_file, default_level) {
        Ok(_logging_guard) => {
            // Logging initialized successfully - now we can log
            info!("CHILD_CLI_AFTER_EXEC - Child process (CLI simulation) initialized logging");
            debug!("CHILD_CLI_DEBUG - Debug message from CLI-style child");

            // Log some extra info to help debug
            let log_path = ah_logging::get_standard_log_path_for_component("agent-harbor");
            info!(
                "CHILD_CLI_LOG_PATH - Expected log file: {}",
                log_path.display()
            );
        }
        Err(e) => {
            // Logging failed to initialize - this could be the bug!
            // Write to a file to leave evidence since we can't use tracing
            let evidence_path = std::env::temp_dir().join("exec-test-logging-error.txt");
            let evidence_path =
                evidence_path.to_str().unwrap_or("/tmp/exec-test-logging-error.txt");
            if let Ok(mut f) = std::fs::File::create(evidence_path) {
                use std::io::Write;
                let _ = writeln!(f, "CHILD_CLI_ERROR - Failed to initialize logging: {}", e);
                let _ = writeln!(f, "This might be why logs are missing after exec()!");
                let _ = writeln!(f, "should_log_to_file: {}", should_log_to_file);
                let _ = writeln!(f, "default_level: {:?}", default_level);
            }
            // Panic to report error - can't use tracing since logging init failed
            panic!(
                "CHILD_CLI_ERROR - Failed to initialize logging: {}. Evidence written to {}",
                e, evidence_path
            );
        }
    }
}
