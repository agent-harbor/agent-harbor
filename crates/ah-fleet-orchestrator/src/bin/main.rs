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
use std::time::Duration;

use ah_fleet_orchestrator::selector::TestSelector;
use ah_fleet_orchestrator::table::{TableStyle, format_summary, format_table};
use ah_fleet_orchestrator::{FleetConfig, FleetOrchestratorBuilder};
use ah_logging::{CliLogLevel, CliLoggingArgs};
use clap::{Parser, Subcommand};
use tracing::{error, info};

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

    /// The standard `--log-level`, `--log-format`, `--log-dir` and
    /// `--log-file` flags (specs/Logging-Guidelines.md § Required CLI
    /// Parameters). Like the flags above they precede the subcommand.
    #[command(flatten)]
    logging: CliLoggingArgs,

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

    /// Run tests on selected VMs.
    ///
    /// Execute a test command across fleet VMs and aggregate results.
    /// Use --all for all VMs, --host for specific hosts, or --tag for tag filtering.
    ///
    /// Example: ah-fleet-orchestrator test --all -- cargo test
    Test {
        /// Run tests on all VMs in the fleet.
        #[arg(long, group = "selector")]
        all: bool,

        /// Run tests on a specific host (can be repeated).
        #[arg(long = "host", value_name = "NAME", group = "selector")]
        hosts: Vec<String>,

        /// Run tests on VMs matching a tag (format: key=value or just value).
        #[arg(long = "tag", value_name = "TAG", group = "selector")]
        tags: Vec<String>,

        /// Timeout for each test execution in seconds.
        #[arg(long, default_value = "300")]
        timeout: u64,

        /// Directory to store test result logs.
        #[arg(long, value_name = "DIR")]
        results_dir: Option<PathBuf>,

        /// Use Unicode box-drawing characters for the results table.
        #[arg(long)]
        unicode: bool,

        /// The test command to execute (everything after --).
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
}

// Allow println!/eprintln! for CLI user interface output per Logging Guidelines.
// The orchestrator binary produces structured output for both human consumption
// and JSON harness parsing, not diagnostic logging.
#[allow(clippy::disallowed_methods)]
#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    // Logging goes through ah_logging, whose writer scrubs credentials from
    // every record (FOBS-AREQ4), to stderr unless `--log-file`/`--log-dir`
    // name a file, so stdout carries only the summary (`--json`). `-v`
    // lowers the default level (INFO, then DEBUG, then TRACE); `--log-level`
    // and `RUST_LOG` win.
    let default_level = match cli.verbose {
        0 => CliLogLevel::Info,
        1 | 2 => CliLogLevel::Debug,
        _ => CliLogLevel::Trace,
    };
    let _logging_guard = match cli.logging.clone().init_with_default_level(
        "ah-fleet-orchestrator",
        false,
        default_level,
    ) {
        Ok(guard) => guard,
        Err(err) => {
            eprintln!("Error: cannot initialise logging: {err:#}");
            return ExitCode::FAILURE;
        }
    };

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
        Command::Test {
            all,
            hosts,
            tags,
            timeout,
            results_dir,
            unicode,
            command,
        } => {
            // Build the selector based on CLI arguments
            let selector = if all {
                TestSelector::all()
            } else if !hosts.is_empty() {
                TestSelector::hosts(hosts)
            } else if !tags.is_empty() {
                TestSelector::tags(tags)
            } else {
                // Default to all if nothing specified
                TestSelector::all()
            };

            // Join command parts into a single string
            let test_command = command.join(" ");

            info!(
                "Running tests with selector: {}, command: {}",
                selector.description(),
                test_command
            );

            let timeout_duration = Duration::from_secs(timeout);

            let test_result = orchestrator
                .run_tests(selector, &test_command, timeout_duration, results_dir)
                .await;

            // Handle test result separately since it returns FleetTestResult
            match test_result {
                Ok(fleet_test_result) => {
                    let table_style = if unicode {
                        TableStyle::Unicode
                    } else {
                        TableStyle::Ascii
                    };

                    if cli.json {
                        // Output JSON result
                        match fleet_test_result.to_json() {
                            Ok(json) => println!("{}", json),
                            Err(e) => {
                                error!("Failed to serialize test result: {}", e);
                                return ExitCode::FAILURE;
                            }
                        }
                    } else {
                        // Output human-readable summary with table
                        println!();
                        println!("=== Test Results ===");
                        println!("Command: {}", fleet_test_result.command);
                        println!();
                        println!("{}", format_table(&fleet_test_result, table_style));
                        println!();
                        println!("{}", format_summary(&fleet_test_result));

                        if let Some(ref dir) = fleet_test_result.results_dir {
                            println!();
                            println!("Results directory: {}", dir.display());
                        }
                    }

                    if fleet_test_result.is_success() {
                        info!("All tests passed");
                        return ExitCode::SUCCESS;
                    } else {
                        error!(
                            "Tests failed on {} host(s): {:?}",
                            fleet_test_result.failure_count,
                            fleet_test_result.failed_hosts()
                        );
                        return ExitCode::FAILURE;
                    }
                }
                Err(e) => {
                    error!("Test execution failed: {}", e);
                    return ExitCode::FAILURE;
                }
            }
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
