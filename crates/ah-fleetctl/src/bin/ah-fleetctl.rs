// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_fleetctl::{Cli, run_cli};
use ah_logging::{CliLogLevel, CliLoggingArgs};
use anyhow::Result;
use clap::Parser;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let logging = cli.logging.clone();
    // Logging defaults to console for this non-TUI binary.
    let _logging_guard = CliLoggingArgs {
        log_level: logging.log_level.or(Some(CliLogLevel::Info)),
        log_format: logging.log_format,
        log_dir: logging.log_dir,
        log_file: logging.log_file,
    }
    .init_with_default_level("ah-fleetctl", false, CliLogLevel::Info)?;

    run_cli(cli).await
}
