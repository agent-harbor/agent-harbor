// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::io::Write as _;
use std::path::PathBuf;

use ah_migrate::{MigrationConfig, MigrationPhase, preflight_credential_files, run_migration};
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(author, version, about)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Apply product preparation/current migrations followed by platform schema.
    Run {
        /// Explicit OT8 phase; there is intentionally no default.
        #[arg(long)]
        phase: String,
    },
    /// Validate disjoint migration/serving environment files without values.
    Preflight {
        #[arg(long)]
        migration_environment_file: PathBuf,
        #[arg(long)]
        serving_environment_file: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    match Args::parse().command {
        Command::Run { phase } => {
            let phase: MigrationPhase = phase.parse()?;
            let config = MigrationConfig::from_lookup(phase, |name| std::env::var(name).ok())?;
            run_migration(config).await?;
        }
        Command::Preflight {
            migration_environment_file,
            serving_environment_file,
        } => {
            let report =
                preflight_credential_files(&migration_environment_file, &serving_environment_file)?;
            let mut stdout = std::io::stdout().lock();
            serde_json::to_writer(&mut stdout, &report)?;
            stdout.write_all(b"\n")?;
        }
    }
    Ok(())
}
