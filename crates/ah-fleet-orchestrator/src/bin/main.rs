// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI binary for fleet orchestration.
//!
//! This binary provides a command-line interface to the fleet orchestrator,
//! supporting various orchestration subcommands for setup, sync, build, and
//! verification operations.
//!
//! # Usage
//!
//! ```bash
//! # Verify all VMs are reachable
//! ah-fleet-orchestrator verify --config fleet.toml
//!
//! # Setup/provision VMs
//! ah-fleet-orchestrator setup --config fleet.toml
//!
//! # Sync files to VMs
//! ah-fleet-orchestrator sync --config fleet.toml
//!
//! # Build on all VMs
//! ah-fleet-orchestrator build --config fleet.toml
//!
//! # Run full orchestration
//! ah-fleet-orchestrator full --config fleet.toml
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

use ah_fleet_orchestrator::{FleetConfig, FleetOrchestratorBuilder};
use clap::{Parser, Subcommand};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

/// Fleet orchestration CLI for multi-OS VM testing.
#[derive(Parser, Debug)]
#[command(name = "ah-fleet-orchestrator")]
#[command(author, version, about, long_about = None)]
struct Cli {
    /// Path to the fleet configuration file.
    #[arg(short, long, default_value = "fleet.toml")]
    config: PathBuf,

    /// Override concurrency limit (0 = unlimited).
    #[arg(long)]
    concurrency: Option<usize>,

    /// Enable JSON output for harness consumption.
    #[arg(long)]
    json: bool,

    /// Verbosity level (-v, -vv, -vvv).
    #[arg(short, long, action = clap::ArgAction::Count)]
    verbose: u8,

    /// Subcommand to execute.
    #[command(subcommand)]
    command: Command,
}

/// Available subcommands.
#[derive(Subcommand, Debug)]
enum Command {
    /// Setup/provision VMs (connect + provision).
    Setup,

    /// Start/flush Mutagen sync (connect + sync).
    Sync,

    /// Build on all VMs (connect + sync + build).
    Build,

    /// Run all stages (connect + provision + sync + build).
    Full,

    /// Verify all VMs are reachable (connect only).
    Verify,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    // Initialize logging
    let filter = match cli.verbose {
        0 => "warn,ah_fleet_orchestrator=info",
        1 => "info,ah_fleet_orchestrator=debug",
        2 => "debug",
        _ => "trace",
    };

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            EnvFilter::new(filter)
        }))
        .with_target(false)
        .init();

    // Load configuration
    info!("Loading configuration from {:?}", cli.config);
    let config = match FleetConfig::from_file(&cli.config) {
        Ok(c) => c,
        Err(e) => {
            error!("Failed to load configuration: {}", e);
            return ExitCode::FAILURE;
        }
    };

    info!(
        "Loaded fleet '{}' with {} VMs",
        config.fleet.name,
        config.vms.len()
    );

    // Create orchestrator
    let mut builder = FleetOrchestratorBuilder::new(config);
    if let Some(concurrency) = cli.concurrency {
        builder = builder.with_concurrency(concurrency);
    }
    let orchestrator = builder.build();

    // Execute the requested command
    let result = match cli.command {
        Command::Setup => {
            info!("Running setup (connect + provision)");
            orchestrator.execute_setup().await
        }
        Command::Sync => {
            info!("Running sync (connect + sync)");
            orchestrator.execute_sync().await
        }
        Command::Build => {
            info!("Running build (connect + sync + build)");
            orchestrator.execute_build().await
        }
        Command::Full => {
            info!("Running full orchestration (all stages)");
            orchestrator.execute_full().await
        }
        Command::Verify => {
            info!("Running verify (connect only)");
            orchestrator.execute_verify().await
        }
    };

    // Handle result
    match result {
        Ok(orchestration_result) => {
            if cli.json {
                // Output JSON result
                match serde_json::to_string_pretty(&orchestration_result) {
                    Ok(json) => println!("{}", json),
                    Err(e) => {
                        error!("Failed to serialize result: {}", e);
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                // Output human-readable summary
                println!();
                println!("=== Orchestration Summary ===");
                println!("Fleet: {}", orchestration_result.fleet_name);
                println!("Stages: {:?}", orchestration_result.stages_executed);
                println!(
                    "Duration: {:.2}s",
                    orchestration_result.total_duration.as_secs_f64()
                );
                println!();
                println!("Results:");

                for vm_result in &orchestration_result.vm_results {
                    let status_symbol = if vm_result.is_success() { "+" } else { "x" };
                    println!(
                        "  [{}] {} ({:?}) - {:?} in {:.2}s",
                        status_symbol,
                        vm_result.vm_name,
                        vm_result.os,
                        vm_result.status,
                        vm_result.total_duration.as_secs_f64()
                    );

                    if let Some(ref log_path) = vm_result.build_log_path {
                        println!("      Build log: {}", log_path.display());
                    }

                    if let Some(error) = vm_result.last_error() {
                        println!("      Error: {}", error);
                    }
                }

                println!();
                println!(
                    "Total: {} succeeded, {} failed",
                    orchestration_result.success_count, orchestration_result.failure_count
                );
            }

            if orchestration_result.success {
                info!("Orchestration completed successfully");
                ExitCode::SUCCESS
            } else {
                error!(
                    "Orchestration completed with failures: {:?}",
                    orchestration_result.failed_vms()
                );
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            error!("Orchestration failed: {}", e);
            ExitCode::FAILURE
        }
    }
}
